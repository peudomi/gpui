//! Property tests that compare key context predicates and the keymap with simple models of what
//! the documentation promises.

use super::{tests::keystrokes, *};
use crate::{
    self as gpui, Context, FocusHandle, InteractiveElement as _, IntoElement, NoAction,
    ParentElement as _, Render, SharedString, TestAppContext, Window, div,
    prelude::FluentBuilder as _, window::PENDING_INPUT_TIMEOUT,
};
use KeyBindingContextPredicate::*;
use proptest::{collection::vec, prelude::*, sample::select};
use std::{cell::Cell, collections::BTreeSet, rc::Rc};

/// More than the default, to also reach the rarer combinations.
const CASES: u32 = 1000;

actions!(keymap_property_test, [Alpha, Beta]);

// Few names and values, so that predicates and contexts often have some in common.
fn predicate() -> impl Strategy<Value = KeyBindingContextPredicate> {
    let name = || select(&["a", "b"][..]).prop_map(SharedString::from);
    let value = || select(&["x", ">"][..]).prop_map(SharedString::from);
    let leaf = prop_oneof![
        1 => name().prop_map(Identifier),
        1 => (name(), value()).prop_map(|(name, value)| Equal(name, value)),
    ];
    leaf.prop_recursive(4, 12, 2, |inner| {
        let pair = || (inner.clone(), inner.clone());
        prop_oneof![
            inner.clone().prop_map(|inner| Not(Box::new(inner))),
            pair().prop_map(|(parent, child)| Descendant(Box::new(parent), Box::new(child))),
            pair().prop_map(|(left, right)| and(left, right)),
            pair().prop_map(|(left, right)| or(left, right)),
        ]
    })
}

/// Groups to the left, like the parser does for `a && b && c`.
fn and(
    left: KeyBindingContextPredicate,
    right: KeyBindingContextPredicate,
) -> KeyBindingContextPredicate {
    match right {
        And(middle, right) => And(Box::new(and(left, *middle)), right),
        right => And(Box::new(left), Box::new(right)),
    }
}

/// Groups to the left, like the parser does for `a || b || c`.
fn or(
    left: KeyBindingContextPredicate,
    right: KeyBindingContextPredicate,
) -> KeyBindingContextPredicate {
    match right {
        Or(middle, right) => Or(Box::new(or(left, *middle)), right),
        right => Or(Box::new(left), Box::new(right)),
    }
}

fn context_stack() -> impl Strategy<Value = Vec<KeyContext>> {
    let entry = (
        select(&["a", "b"][..]),
        proptest::option::of(select(&["x", ">"][..])),
    );
    let context = vec(entry, 0..3).prop_map(|entries| {
        let mut context = KeyContext::default();
        for (name, value) in entries {
            match value {
                Some(value) => context.set(name, value),
                None => context.add(name),
            }
        }
        context
    });
    vec(context, 0..5)
}

/// All depths at which `predicate` matches, where the root context has depth 1.
fn matching_depths(
    predicate: &KeyBindingContextPredicate,
    contexts: &[KeyContext],
) -> BTreeSet<usize> {
    let depths_where = |matches: &dyn Fn(&KeyContext) -> bool| {
        (1..=contexts.len())
            .filter(|depth| matches(&contexts[depth - 1]))
            .collect()
    };
    match predicate {
        Identifier(name) => depths_where(&|context| context.contains(name)),
        Equal(name, value) => depths_where(&|context| context.get(name) == Some(value)),
        Not(inner) if matching_depths(inner, contexts).is_empty() => (1..=contexts.len()).collect(),
        Not(_) => BTreeSet::new(),
        And(left, right) => &matching_depths(left, contexts) & &matching_depths(right, contexts),
        Or(left, right) => &matching_depths(left, contexts) | &matching_depths(right, contexts),
        Descendant(parent, child) => matching_depths(parent, contexts)
            .into_iter()
            .flat_map(|parent_depth| {
                matching_depths(child, &contexts[parent_depth..])
                    .into_iter()
                    .map(move |child_depth| parent_depth + child_depth)
            })
            .collect(),
    }
}

#[gpui::property_test(config = ProptestConfig::with_cases(CASES))]
fn predicates_match_at_the_deepest_matching_depth(
    #[strategy = predicate()] predicate: KeyBindingContextPredicate,
    #[strategy = context_stack()] contexts: Vec<KeyContext>,
) {
    let depths = matching_depths(&predicate, &contexts);
    assert_eq!(
        predicate.depth_of(&contexts),
        depths.last().copied(),
        "{predicate}"
    );
    assert_eq!(
        predicate.eval(&contexts),
        depths.contains(&contexts.len()),
        "{predicate}"
    );
}

#[gpui::property_test(config = ProptestConfig::with_cases(CASES))]
fn displayed_predicates_parse_to_the_same_predicate(
    #[strategy = predicate()] predicate: KeyBindingContextPredicate,
) {
    let source = predicate.to_string();
    for source in [source.replace(' ', ""), source] {
        let parsed = KeyBindingContextPredicate::parse(&source);
        assert_eq!(parsed.ok().as_ref(), Some(&predicate), "{source}");
    }
}

#[gpui::property_test(config = ProptestConfig::with_cases(CASES))]
fn supersets_match_wherever_the_other_predicate_does(
    #[strategy = predicate()] predicate: KeyBindingContextPredicate,
    #[strategy = predicate()] other: KeyBindingContextPredicate,
    #[strategy = context_stack()] contexts: Vec<KeyContext>,
) {
    let child = Descendant(Box::new(other.clone()), Box::new(predicate.clone()));
    let narrower = And(Box::new(other.clone()), Box::new(predicate.clone()));
    let wider = Or(Box::new(other.clone()), Box::new(predicate.clone()));

    // `is_superset` may miss a superset, but must not claim one that isn't.
    for (superset, subset) in [
        (&predicate, &other),
        (&predicate, &child),
        (&predicate, &narrower),
        (&wider, &child),
    ] {
        if superset.is_superset(subset) && subset.depth_of(&contexts).is_some() {
            assert!(
                superset.depth_of(&contexts).is_some(),
                "{superset} is not a superset of {subset}"
            );
        }
    }
}

const CONTEXT_STACK: [&str; 3] = ["Workspace", "Pane", "Editor"];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BoundTo {
    Alpha,
    Beta,
    Null,
    UnbindAlpha,
}

#[derive(Clone, Debug)]
struct TestBinding {
    keys: &'static str,
    bound_to: BoundTo,
    context: Option<&'static str>,
    source: u32,
}

const KEYS: [&str; 6] = ["x", "x x", "x y", "x x x", "x x y", "y"];

/// Depth, then position in the keymap. The greatest one wins.
type Rank = (usize, usize);

impl TestBinding {
    /// Labels the binding with its index, so that tests can tell equal bindings apart.
    fn build(&self, index: usize) -> KeyBinding {
        let mut binding = match self.bound_to {
            BoundTo::Alpha => KeyBinding::new(self.keys, Alpha, self.context),
            BoundTo::Beta => KeyBinding::new(self.keys, Beta, self.context),
            BoundTo::Null => KeyBinding::new(self.keys, NoAction, self.context),
            BoundTo::UnbindAlpha => {
                KeyBinding::new(self.keys, Unbind(Alpha.name().into()), self.context)
            }
        }
        .with_meta(KeyBindingMetaIndex(self.source));
        binding.action_input = Some(index.to_string().into());
        binding
    }

    fn disables(&self, other: &Self) -> bool {
        let names_other = match self.bound_to {
            BoundTo::Null => true,
            BoundTo::UnbindAlpha => other.bound_to == BoundTo::Alpha,
            BoundTo::Alpha | BoundTo::Beta => false,
        };
        names_other && self.source <= other.source
    }
}

fn test_bindings() -> impl Strategy<Value = Vec<TestBinding>> {
    let binding = (
        select(&KEYS[..]),
        prop_oneof![
            3 => Just(BoundTo::Alpha),
            3 => Just(BoundTo::Beta),
            1 => Just(BoundTo::Null),
            1 => Just(BoundTo::UnbindAlpha),
        ],
        proptest::option::weighted(
            0.8,
            select(
                &[
                    "Workspace",
                    "Pane",
                    "Editor",
                    "Workspace > Editor",
                    "Workspace || Editor",
                    "Pane > !Editor",
                ][..],
            ),
        ),
        0..3u32,
    )
        .prop_map(|(keys, bound_to, context, source)| TestBinding {
            keys,
            bound_to,
            context,
            source,
        });
    vec(binding, 0..7)
}

/// A keymap, the test bindings it was built from, and the contexts to use it in.
#[derive(Debug)]
struct Scenario {
    bindings: Vec<TestBinding>,
    precedence: KeySequencePrecedence,
    contexts: Vec<KeyContext>,
}

fn scenario() -> impl Strategy<Value = Scenario> {
    let contexts = prop_oneof![
        3 => Just(CONTEXT_STACK.to_vec()),
        1 => vec(select(&CONTEXT_STACK[..]), 0..5),
    ];
    let precedence = select(
        &[
            KeySequencePrecedence::DeeperOrLater,
            KeySequencePrecedence::DeepestThenLatest,
        ][..],
    );
    (test_bindings(), precedence, contexts).prop_map(|(bindings, precedence, contexts)| Scenario {
        bindings,
        precedence,
        contexts: contexts
            .into_iter()
            .map(|context| KeyContext::parse(context).unwrap())
            .collect(),
    })
}

impl Scenario {
    fn keymap(&self) -> Keymap {
        let bindings = self.bindings.iter().enumerate();
        let mut keymap = Keymap::new(bindings.map(|(ix, binding)| binding.build(ix)).collect());
        keymap.set_key_sequence_precedence(self.precedence);
        keymap
    }

    fn rank(&self, index: usize) -> Option<Rank> {
        let depth = match self.bindings[index].context {
            None => self.contexts.len(),
            Some(context) => KeyBindingContextPredicate::parse(context)
                .unwrap()
                .depth_of(&self.contexts)?,
        };
        Some((depth, index))
    }

    /// The bindings for exactly `keys` that run, strongest first.
    fn expected_bindings(&self, keys: &str) -> Vec<Rank> {
        let matching = (0..self.bindings.len())
            .filter(|&index| self.bindings[index].keys == keys)
            .filter_map(|index| self.rank(index))
            .collect::<Vec<_>>();
        let mut expected = matching.clone();
        expected.retain(|&rank| {
            let binding = &self.bindings[rank.1];
            matches!(binding.bound_to, BoundTo::Alpha | BoundTo::Beta)
                && !matching
                    .iter()
                    .any(|&other| other > rank && self.bindings[other.1].disables(binding))
        });
        expected.sort_by_key(|&rank| Reverse(rank));
        expected
    }

    fn expected_pending(&self, keys: &str) -> bool {
        let winner = self.expected_bindings(keys).first().copied();
        self.bindings
            .iter()
            .filter(|binding| extends(binding.keys, keys))
            .flat_map(|binding| self.expected_bindings(binding.keys))
            .any(|longer| {
                winner.is_none_or(|shorter| match self.precedence {
                    KeySequencePrecedence::DeeperOrLater => {
                        longer.0 > shorter.0 || longer.1 > shorter.1
                    }
                    KeySequencePrecedence::DeepestThenLatest => longer > shorter,
                })
            })
    }

    /// Types `keys` when the first `typed` are already pending. Returns the bindings that the last
    /// key runs, or nothing if a shorter binding runs first.
    fn type_keys(&self, keymap: &Keymap, keys: &'static str, typed: usize) -> Vec<KeyBinding> {
        let keys = keystrokes(keys);
        let waits = (typed + 1..keys.len())
            .all(|len| keymap.bindings_for_input(&keys[..len], &self.contexts).1);
        if waits {
            keymap
                .bindings_for_input(&keys, &self.contexts)
                .0
                .into_vec()
        } else {
            Vec::new()
        }
    }
}

fn extends(longer: &str, shorter: &str) -> bool {
    longer
        .strip_prefix(shorter)
        .is_some_and(|rest| rest.starts_with(' '))
}

fn index_of(binding: &KeyBinding) -> usize {
    binding.action_input.as_ref().unwrap().parse().unwrap()
}

fn indices(bindings: &[KeyBinding]) -> Vec<usize> {
    bindings.iter().map(index_of).collect()
}

#[gpui::property_test(config = ProptestConfig::with_cases(CASES))]
fn input_resolves_to_enabled_bindings_by_depth_then_order(
    #[strategy = scenario()] scenario: Scenario,
) {
    let keymap = scenario.keymap();
    for keys in KEYS {
        let (resolved, pending) = keymap.bindings_for_input(&keystrokes(keys), &scenario.contexts);
        let expected = scenario.expected_bindings(keys);
        let expected = expected.iter().map(|rank| rank.1).collect::<Vec<_>>();
        assert_eq!(indices(&resolved), expected, "{keys}");
        assert_eq!(
            pending,
            scenario.expected_pending(keys),
            "waits after {keys}"
        );
    }
}

#[gpui::property_test(config = ProptestConfig::with_cases(CASES))]
fn shown_bindings_are_the_ones_that_run_when_typed(
    #[strategy = scenario()] scenario: Scenario,
    beta_is_available: bool,
) {
    let keymap = scenario.keymap();
    // Nothing handles `Alpha`. Its shortcuts are still the ones that would run it.
    let is_available = |action: &dyn Action| beta_is_available && action.partial_eq(&Beta);
    let shown = keymap
        .bindings_for_available_action(&Alpha, &scenario.contexts, is_available)
        .map(|binding| scenario.bindings[index_of(binding)].keys)
        .collect::<BTreeSet<_>>();

    let runs = scenario
        .bindings
        .iter()
        .map(|binding| binding.keys)
        .filter(|keys| {
            let typed = scenario.type_keys(&keymap, keys, 0);
            typed
                .iter()
                .map(|binding| binding.action())
                .find(|action| action.partial_eq(&Alpha) || is_available(*action))
                .is_some_and(|action| action.partial_eq(&Alpha))
        })
        .collect::<BTreeSet<_>>();
    assert_eq!(shown, runs);
}

#[gpui::property_test(config = ProptestConfig::with_cases(CASES))]
fn possible_next_bindings_are_the_ones_that_typing_on_can_run(
    #[strategy = scenario()] scenario: Scenario,
) {
    let keymap = scenario.keymap();
    for (input, typed) in [("x", 0), ("x x", 1)] {
        let mut expected = (0..scenario.bindings.len())
            .filter(|&index| {
                let keys = scenario.bindings[index].keys;
                extends(keys, input)
                    && indices(&scenario.type_keys(&keymap, keys, typed)).contains(&index)
            })
            .collect::<Vec<_>>();
        expected.sort_by_key(|&index| Reverse(scenario.rank(index)));

        let next = keymap.possible_next_bindings_for_input(&keystrokes(input), &scenario.contexts);
        assert_eq!(indices(&next), expected, "{input}");
    }
}

struct NestedContextsView {
    focus: FocusHandle,
    contexts: Vec<KeyContext>,
    handles_beta: bool,
    alpha_runs: Rc<Cell<usize>>,
}

impl Render for NestedContextsView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let focused = div().track_focus(&self.focus);
        let nested = self.contexts.iter().rev().fold(focused, |child, context| {
            div().key_context(context.clone()).child(child)
        });
        let alpha_runs = self.alpha_runs.clone();
        div()
            .on_action(move |_: &Alpha, _, _| alpha_runs.set(alpha_runs.get() + 1))
            .when(self.handles_beta, |root| {
                root.on_action(|_: &Beta, _, _| {})
            })
            .child(nested)
    }
}

/// Checks real dispatch, because the properties above only type into a [`Keymap`].
#[gpui::property_test]
fn typing_a_shown_shortcut_runs_its_action(
    cx: &mut TestAppContext,
    #[strategy = scenario()] scenario: Scenario,
    handles_beta: bool,
) {
    cx.update(|cx| {
        cx.set_key_sequence_precedence(scenario.precedence);
        cx.bind_keys(scenario.keymap().bindings().cloned());
    });
    let alpha_runs = Rc::default();
    let (view, ref mut cx) = cx.add_window_view(|_, cx| NestedContextsView {
        focus: cx.focus_handle(),
        contexts: scenario.contexts.clone(),
        handles_beta,
        alpha_runs: Rc::clone(&alpha_runs),
    });
    view.update_in(cx, |view, window, cx| window.focus(&view.focus, cx));
    cx.run_until_parked();

    let shown = cx.update(|window, cx| window.bindings_for_action(&Alpha, cx));
    for index in indices(&shown) {
        let keys = scenario.bindings[index].keys;
        cx.simulate_keystrokes(keys);
        // The last key may also start a longer binding.
        cx.advance_clock(PENDING_INPUT_TIMEOUT);
        cx.run_until_parked();
        assert_eq!(alpha_runs.take(), 1, "{keys}");
    }
}
