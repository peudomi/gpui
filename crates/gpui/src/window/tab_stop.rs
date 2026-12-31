use std::{collections::hash_map::Entry, fmt::Debug};

use gpui_util::collections::FxHashMap;

use crate::{FocusHandle, FocusId};

/// Represents a collection of focus handles using the tab-index APIs.
///
/// Every focusable element is inserted on every frame, while the tab order is only needed
/// when the user moves focus with tab. Each focus handle keeps one canonical node in `nodes`
/// updated to its most recent insertion, and `nodes` is sorted in place the first time the
/// order is needed after an insertion.
#[derive(Debug, Default)]
pub(super) struct TabStopMap {
    current_path: TabStopPath,
    insertion_history: Vec<TabStopOperation>,
    /// Index into `nodes` of each focus handle's canonical node.
    by_id: FxHashMap<FocusId, usize>,
    nodes: Vec<TabStopNode>,
    sorted: bool,
}

#[derive(Debug, Clone)]
pub(super) enum TabStopOperation {
    Insert(FocusHandle),
    Group(TabIndex),
    GroupEnd,
}

impl TabStopOperation {
    fn focus_handle(&self) -> Option<&FocusHandle> {
        match self {
            TabStopOperation::Insert(focus_handle) => Some(focus_handle),
            TabStopOperation::Group(_) | TabStopOperation::GroupEnd => None,
        }
    }
}

type TabIndex = isize;

#[derive(Debug, Default, PartialEq, Eq, Clone, Ord, PartialOrd)]
struct TabStopPath(smallvec::SmallVec<[TabIndex; 6]>);

#[derive(Clone, Debug, Default)]
struct TabStopNode {
    /// Path to access the node in the tree
    /// The final node in the list is a leaf node corresponding to an actual focus handle,
    /// all other nodes are group nodes
    path: TabStopPath,
    /// Index into `insertion_history` for this focus handle's most recent insertion.
    node_insertion_index: usize,

    /// Whether this node is a tab stop
    tab_stop: bool,
}

impl Ord for TabStopNode {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        let Self {
            path,
            node_insertion_index,
            tab_stop: _,
        } = self;
        path.cmp(&other.path)
            .then(node_insertion_index.cmp(&other.node_insertion_index))
    }
}

impl PartialEq for TabStopNode {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for TabStopNode {}

impl PartialOrd for TabStopNode {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(&other))
    }
}

impl TabStopMap {
    pub(super) fn insert(&mut self, focus_handle: FocusHandle) {
        let node_insertion_index = self.insertion_history.len();
        let tab_index = focus_handle.tab_index;
        let tab_stop = focus_handle.tab_stop;
        match self.by_id.entry(focus_handle.id) {
            Entry::Occupied(entry) => {
                let node = &mut self.nodes[*entry.get()];
                node.path.0.clear();
                node.path.0.extend_from_slice(&self.current_path.0);
                node.path.0.push(tab_index);
                node.node_insertion_index = node_insertion_index;
                node.tab_stop = tab_stop;
            }
            Entry::Vacant(entry) => {
                let mut path = self.current_path.clone();
                path.0.push(tab_index);
                entry.insert(self.nodes.len());
                self.nodes.push(TabStopNode {
                    node_insertion_index,
                    tab_stop,
                    path,
                });
            }
        }
        self.sorted = false;
        self.insertion_history
            .push(TabStopOperation::Insert(focus_handle));
    }

    pub(super) fn begin_group(&mut self, tab_index: isize) {
        self.insertion_history
            .push(TabStopOperation::Group(tab_index));
        self.current_path.0.push(tab_index);
    }

    pub(super) fn end_group(&mut self) {
        self.insertion_history.push(TabStopOperation::GroupEnd);
        self.current_path.0.pop();
    }

    pub(super) fn clear(&mut self) {
        self.current_path.0.clear();
        self.insertion_history.clear();
        self.by_id.clear();
        self.nodes.clear();
        self.sorted = false;
    }

    pub(super) fn next(&mut self, focused_id: Option<&FocusId>) -> Option<FocusHandle> {
        self.ensure_sorted();
        let start = focused_id
            .and_then(|id| self.by_id.get(id))
            .map_or(0, |position| position + 1);
        let node = self.nodes[start..]
            .iter()
            .chain(&self.nodes[..start])
            .find(|node| node.tab_stop)?;
        self.focus_handle_for_order(node)
    }

    pub(super) fn prev(&mut self, focused_id: Option<&FocusId>) -> Option<FocusHandle> {
        self.ensure_sorted();
        let end = focused_id
            .and_then(|id| self.by_id.get(id).copied())
            .unwrap_or(self.nodes.len());
        let node = self.nodes[..end]
            .iter()
            .rev()
            .chain(self.nodes[end..].iter().rev())
            .find(|node| node.tab_stop)?;
        self.focus_handle_for_order(node)
    }

    fn ensure_sorted(&mut self) {
        if self.sorted {
            return;
        }
        // Nodes never compare equal, since their insertion indices differ, so an unstable
        // sort gives the same order as a stable one without allocating a scratch buffer.
        self.nodes.sort_unstable();
        self.by_id.clear();
        for (position, node) in self.nodes.iter().enumerate() {
            let Some(focus_handle) = self
                .insertion_history
                .get(node.node_insertion_index)
                .and_then(TabStopOperation::focus_handle)
            else {
                continue;
            };
            let previous = self.by_id.insert(focus_handle.id, position);
            debug_assert!(
                previous.is_none(),
                "TabStopMap should contain at most one node per FocusId"
            );
        }
        self.sorted = true;
    }

    pub(super) fn apply(&mut self, op: &TabStopOperation) {
        match op {
            TabStopOperation::Insert(focus_handle) => self.insert(focus_handle.clone()),
            TabStopOperation::Group(tab_index) => self.begin_group(*tab_index),
            TabStopOperation::GroupEnd => self.end_group(),
        }
    }

    pub(super) fn tab_stop_count(&self) -> usize {
        self.nodes.iter().filter(|node| node.tab_stop).count()
    }

    fn focus_handle_for_order(&self, order: &TabStopNode) -> Option<FocusHandle> {
        let handle = self.insertion_history[order.node_insertion_index].focus_handle();
        debug_assert!(
            handle.is_some(),
            "The order node did not correspond to an element, this is a GPUI bug"
        );
        handle.cloned()
    }

    #[cfg(test)]
    pub(super) fn snapshot(
        &self,
        focus_index: impl Fn(FocusId) -> Option<usize>,
    ) -> Vec<TabStopSnapshot> {
        self.insertion_history
            .iter()
            .map(|op| match op {
                TabStopOperation::Insert(handle) => TabStopSnapshot::Insert(
                    focus_index(handle.id),
                    handle.tab_index,
                    handle.tab_stop,
                ),
                TabStopOperation::Group(index) => TabStopSnapshot::Group(*index),
                TabStopOperation::GroupEnd => TabStopSnapshot::End,
            })
            .collect()
    }
}

#[cfg(test)]
#[derive(Debug, PartialEq)]
pub(crate) enum TabStopSnapshot {
    Group(isize),
    End,
    Insert(Option<usize>, isize, bool),
}

#[cfg(test)]
mod tests {
    use itertools::Itertools as _;

    use super::TabStopMap;
    use crate::{FocusHandle, FocusId, focus::FocusRegistry};

    #[test]
    fn test_tab_handles() {
        let focus_map = FocusRegistry::default();
        let mut tab_index_map = TabStopMap::default();

        let focus_handles = [
            focus_map.allocate().tab_stop(true).tab_index(0),
            focus_map.allocate().tab_stop(true).tab_index(1),
            focus_map.allocate().tab_stop(true).tab_index(1),
            focus_map.allocate(),
            focus_map.allocate().tab_index(2),
            focus_map.allocate().tab_stop(true).tab_index(0),
            focus_map.allocate().tab_stop(true).tab_index(2),
        ];

        for handle in focus_handles.iter() {
            tab_index_map.insert(handle.clone());
        }
        let expected = [
            focus_handles[0].clone(),
            focus_handles[5].clone(),
            focus_handles[1].clone(),
            focus_handles[2].clone(),
            focus_handles[6].clone(),
        ];

        let mut prev = None;
        let mut found = vec![];
        for _ in 0..expected.len() {
            let handle = tab_index_map.next(prev.as_ref()).unwrap();
            prev = Some(handle.id);
            found.push(handle.id);
        }

        assert_eq!(
            found,
            expected.iter().map(|handle| handle.id).collect::<Vec<_>>()
        );

        // Select first tab index if no handle is currently focused.
        assert_eq!(tab_index_map.next(None), Some(expected[0].clone()));
        // Select last tab index if no handle is currently focused.
        assert_eq!(tab_index_map.prev(None), expected.last().cloned(),);

        assert_eq!(
            tab_index_map.next(Some(&expected[0].id)),
            Some(expected[1].clone())
        );
        assert_eq!(
            tab_index_map.next(Some(&expected[1].id)),
            Some(expected[2].clone())
        );
        assert_eq!(
            tab_index_map.next(Some(&expected[2].id)),
            Some(expected[3].clone())
        );
        assert_eq!(
            tab_index_map.next(Some(&expected[3].id)),
            Some(expected[4].clone())
        );
        assert_eq!(
            tab_index_map.next(Some(&expected[4].id)),
            Some(expected[0].clone())
        );

        // prev
        assert_eq!(tab_index_map.prev(None), Some(expected[4].clone()));
        assert_eq!(
            tab_index_map.prev(Some(&expected[0].id)),
            Some(expected[4].clone())
        );
        assert_eq!(
            tab_index_map.prev(Some(&expected[1].id)),
            Some(expected[0].clone())
        );
        assert_eq!(
            tab_index_map.prev(Some(&expected[2].id)),
            Some(expected[1].clone())
        );
        assert_eq!(
            tab_index_map.prev(Some(&expected[3].id)),
            Some(expected[2].clone())
        );
        assert_eq!(
            tab_index_map.prev(Some(&expected[4].id)),
            Some(expected[3].clone())
        );
    }

    #[test]
    fn test_tab_non_stop_filtering() {
        let focus_map = FocusRegistry::default();
        let mut tab_index_map = TabStopMap::default();

        // Check that we can query next from a non-stop tab
        let tab_non_stop_1 = focus_map.allocate().tab_stop(false).tab_index(1);
        let tab_stop_2 = focus_map.allocate().tab_stop(true).tab_index(2);
        tab_index_map.insert(tab_non_stop_1.clone());
        tab_index_map.insert(tab_stop_2.clone());
        let result = tab_index_map.next(Some(&tab_non_stop_1.id)).unwrap();
        assert_eq!(result.id, tab_stop_2.id);

        // Check that we skip over non-stop tabs
        let tab_stop_0 = focus_map.allocate().tab_stop(true).tab_index(0);
        let tab_non_stop_0 = focus_map.allocate().tab_stop(false).tab_index(0);
        tab_index_map.insert(tab_stop_0.clone());
        tab_index_map.insert(tab_non_stop_0);
        let result = tab_index_map.next(Some(&tab_stop_0.id)).unwrap();
        assert_eq!(result.id, tab_stop_2.id);
    }

    #[must_use]
    struct TabStopMapTest {
        tab_map: TabStopMap,
        focus_map: FocusRegistry,
        expected: Vec<(usize, FocusId)>,
    }

    impl TabStopMapTest {
        #[must_use]
        fn new() -> Self {
            Self {
                tab_map: TabStopMap::default(),
                focus_map: FocusRegistry::default(),
                expected: Vec::default(),
            }
        }

        #[must_use]
        fn tab_non_stop(mut self, index: isize) -> Self {
            let handle = self.focus_map.allocate().tab_stop(false).tab_index(index);
            self.tab_map.insert(handle);
            self
        }

        #[must_use]
        fn tab_stop(mut self, index: isize, expected: usize) -> Self {
            let handle = self.focus_map.allocate().tab_stop(true).tab_index(index);
            self.expected.push((expected, handle.id));
            self.tab_map.insert(handle);
            self.expected.sort_by_key(|(expected, _)| *expected);
            self
        }

        #[must_use]
        fn tab_group(mut self, tab_index: isize, children: impl FnOnce(Self) -> Self) -> Self {
            self.tab_map.begin_group(tab_index);
            self = children(self);
            self.tab_map.end_group();
            self
        }

        fn traverse_tab_map(
            &mut self,
            traverse: impl Fn(&mut TabStopMap, Option<&FocusId>) -> Option<FocusHandle>,
        ) -> Vec<FocusId> {
            let mut last_focus_id = None;
            let mut found = vec![];
            for _ in 0..self.expected.len() {
                let handle = traverse(&mut self.tab_map, last_focus_id.as_ref()).unwrap();
                last_focus_id = Some(handle.id);
                found.push(handle.id);
            }
            found
        }

        fn assert(mut self) {
            let mut expected = self.expected.iter().map(|(_, id)| *id).collect_vec();

            // Check next order
            let forward_found = self.traverse_tab_map(|tab_map, prev| tab_map.next(prev));
            assert_eq!(forward_found, expected);

            // Test overflow. Last to first
            assert_eq!(
                self.tab_map
                    .next(forward_found.last())
                    .map(|handle| handle.id),
                expected.first().cloned()
            );

            // Check previous order
            let reversed_found = self.traverse_tab_map(|tab_map, prev| tab_map.prev(prev));
            expected.reverse();
            assert_eq!(reversed_found, expected);

            // Test overflow. First to last
            assert_eq!(
                self.tab_map
                    .prev(reversed_found.last())
                    .map(|handle| handle.id),
                expected.first().cloned(),
            );
        }
    }

    #[test]
    fn test_node_equality_agrees_with_ordering() {
        let tab_stop = super::TabStopNode {
            path: super::TabStopPath(smallvec::smallvec![0]),
            node_insertion_index: 0,
            tab_stop: true,
        };
        let non_tab_stop = super::TabStopNode {
            tab_stop: false,
            ..tab_stop.clone()
        };

        assert_eq!(tab_stop.cmp(&non_tab_stop), std::cmp::Ordering::Equal);
        assert_eq!(tab_stop, non_tab_stop);
    }

    #[test]
    fn test_insert_after_sorting() {
        let focus_map = FocusRegistry::default();
        let mut tab_index_map = TabStopMap::default();
        let second = focus_map.allocate().tab_stop(true).tab_index(1);
        let first = focus_map.allocate().tab_stop(true).tab_index(0);

        tab_index_map.insert(second.clone());
        assert_eq!(tab_index_map.next(None), Some(second.clone()));

        tab_index_map.insert(first.clone());
        assert_eq!(tab_index_map.next(None), Some(first.clone()));
        assert_eq!(tab_index_map.next(Some(&first.id)), Some(second.clone()));
        assert_eq!(tab_index_map.prev(Some(&first.id)), Some(second));
    }

    #[test]
    fn test_with_disabled_tab_stop() {
        TabStopMapTest::new()
            .tab_stop(0, 0)
            .tab_non_stop(1)
            .tab_stop(2, 1)
            .tab_stop(3, 2)
            .assert();
    }

    #[test]
    fn test_with_multiple_disabled_tab_stops() {
        TabStopMapTest::new()
            .tab_non_stop(0)
            .tab_stop(1, 0)
            .tab_non_stop(3)
            .tab_stop(3, 1)
            .tab_non_stop(4)
            .assert();
    }

    #[test]
    fn test_tab_group_functionality() {
        TabStopMapTest::new()
            .tab_stop(0, 0)
            .tab_stop(0, 1)
            .tab_group(2, |t| t.tab_stop(0, 2).tab_stop(1, 3))
            .tab_stop(3, 4)
            .tab_stop(4, 5)
            .assert()
    }

    #[test]
    fn test_sibling_groups() {
        TabStopMapTest::new()
            .tab_stop(0, 0)
            .tab_stop(1, 1)
            .tab_group(2, |test| test.tab_stop(0, 2).tab_stop(1, 3))
            .tab_stop(3, 4)
            .tab_stop(4, 5)
            .tab_group(6, |test| test.tab_stop(0, 6).tab_stop(1, 7))
            .tab_stop(7, 8)
            .tab_stop(8, 9)
            .assert();
    }

    #[test]
    fn test_nested_group() {
        TabStopMapTest::new()
            .tab_stop(0, 0)
            .tab_stop(1, 1)
            .tab_group(2, |t| {
                t.tab_group(0, |t| t.tab_stop(0, 2).tab_stop(1, 3))
                    .tab_stop(1, 4)
            })
            .tab_stop(3, 5)
            .tab_stop(4, 6)
            .assert();
    }

    #[test]
    fn test_sibling_nested_groups() {
        TabStopMapTest::new()
            .tab_stop(0, 0)
            .tab_stop(1, 1)
            .tab_group(2, |builder| {
                builder
                    .tab_stop(0, 2)
                    .tab_stop(2, 5)
                    .tab_group(1, |builder| builder.tab_stop(0, 3).tab_stop(1, 4))
                    .tab_group(3, |builder| builder.tab_stop(0, 6).tab_stop(1, 7))
            })
            .tab_stop(3, 8)
            .tab_stop(4, 9)
            .assert();
    }

    #[test]
    fn test_sibling_nested_groups_out_of_order() {
        TabStopMapTest::new()
            .tab_stop(9, 9)
            .tab_stop(8, 8)
            .tab_group(7, |builder| {
                builder
                    .tab_stop(0, 2)
                    .tab_stop(2, 5)
                    .tab_group(3, |builder| builder.tab_stop(1, 7).tab_stop(0, 6))
                    .tab_group(1, |builder| builder.tab_stop(0, 3).tab_stop(1, 4))
            })
            .tab_stop(3, 0)
            .tab_stop(4, 1)
            .assert();
    }

    fn assert_tab_cycle(tab_map: &mut TabStopMap, expected: &[FocusId]) {
        assert_eq!(tab_map.tab_stop_count(), expected.len());
        assert_eq!(
            tab_map.next(None).map(|handle| handle.id),
            expected.first().copied()
        );
        assert_eq!(
            tab_map.prev(None).map(|handle| handle.id),
            expected.last().copied()
        );

        let mut forward = Vec::with_capacity(expected.len());
        let mut current = None;
        for _ in 0..expected.len() {
            let handle = tab_map.next(current.as_ref()).unwrap();
            current = Some(handle.id);
            forward.push(handle.id);
        }
        assert_eq!(forward, expected);
        assert_eq!(
            tab_map.next(forward.last()).map(|handle| handle.id),
            expected.first().copied()
        );

        let mut backward = Vec::with_capacity(expected.len());
        let mut current = None;
        for _ in 0..expected.len() {
            let handle = tab_map.prev(current.as_ref()).unwrap();
            current = Some(handle.id);
            backward.push(handle.id);
        }
        let expected_reversed = expected.iter().rev().copied().collect::<Vec<_>>();
        assert_eq!(backward, expected_reversed);
        assert_eq!(
            tab_map.prev(backward.last()).map(|handle| handle.id),
            expected.last().copied()
        );
    }

    #[test]
    fn test_duplicate_focus_handle_escapes_in_both_directions() {
        let focus_map = FocusRegistry::default();
        let mut tab_map = TabStopMap::default();

        let before = focus_map.allocate().tab_stop(true).tab_index(0);
        let shared = focus_map.allocate().tab_stop(true).tab_index(0);
        let after = focus_map.allocate().tab_stop(true).tab_index(0);
        let (before_id, shared_id, after_id) = (before.id, shared.id, after.id);

        tab_map.insert(before);
        tab_map.insert(shared.clone());
        tab_map.insert(shared.clone());
        tab_map.insert(shared);
        tab_map.insert(after);

        assert_tab_cycle(&mut tab_map, &[before_id, shared_id, after_id]);
        assert_eq!(
            tab_map.next(Some(&shared_id)).map(|handle| handle.id),
            Some(after_id)
        );
        assert_eq!(
            tab_map.prev(Some(&shared_id)).map(|handle| handle.id),
            Some(before_id)
        );
    }

    #[test]
    fn test_duplicate_focus_handle_uses_most_recent_insertion_order() {
        let focus_map = FocusRegistry::default();
        let mut tab_map = TabStopMap::default();

        let shared = focus_map.allocate().tab_stop(true).tab_index(0);
        let other = focus_map.allocate().tab_stop(true).tab_index(0);
        let (shared_id, other_id) = (shared.id, other.id);

        tab_map.insert(shared.clone());
        tab_map.insert(other);
        tab_map.insert(shared);

        assert_tab_cycle(&mut tab_map, &[other_id, shared_id]);
    }

    #[test]
    fn test_duplicate_focus_handle_uses_most_recent_flags_and_index() {
        let focus_map = FocusRegistry::default();

        // Lowering tab_index on a later registration moves the canonical node earlier
        // and prevents forward navigation from revisiting the stale higher index.
        let mut tab_map = TabStopMap::default();
        let first = focus_map.allocate().tab_stop(true).tab_index(0);
        let mid = focus_map.allocate().tab_stop(true).tab_index(2);
        let last = focus_map.allocate().tab_stop(true).tab_index(4);
        let shared = focus_map.allocate().tab_stop(true).tab_index(3);
        let (first_id, mid_id, last_id, shared_id) = (first.id, mid.id, last.id, shared.id);

        tab_map.insert(first);
        tab_map.insert(shared.clone());
        tab_map.insert(mid);
        tab_map.insert(shared.tab_index(1));
        tab_map.insert(last);

        assert_tab_cycle(&mut tab_map, &[first_id, shared_id, mid_id, last_id]);

        // Disabling tab_stop on a later registration removes the handle from tab cycling
        // while keeping its latest position for navigating away from it.
        let mut tab_map = TabStopMap::default();
        let before = focus_map.allocate().tab_stop(true).tab_index(0);
        let after = focus_map.allocate().tab_stop(true).tab_index(2);
        let disabled = focus_map.allocate().tab_stop(true).tab_index(1);
        let (before_id, after_id, disabled_id) = (before.id, after.id, disabled.id);

        tab_map.insert(before);
        tab_map.insert(disabled.clone());
        tab_map.insert(after);
        tab_map.insert(disabled.tab_stop(false));

        assert_tab_cycle(&mut tab_map, &[before_id, after_id]);
        assert_eq!(
            tab_map.next(Some(&disabled_id)).map(|handle| handle.id),
            Some(after_id)
        );
        assert_eq!(
            tab_map.prev(Some(&disabled_id)).map(|handle| handle.id),
            Some(before_id)
        );

        // Enabling tab_stop on a later registration places the handle at its latest tab_index.
        let mut tab_map = TabStopMap::default();
        let a = focus_map.allocate().tab_stop(true).tab_index(0);
        let b = focus_map.allocate().tab_stop(true).tab_index(1);
        let enabled = focus_map.allocate().tab_stop(false).tab_index(0);
        let (a_id, b_id, enabled_id) = (a.id, b.id, enabled.id);

        tab_map.insert(a);
        tab_map.insert(enabled.clone());
        tab_map.insert(b);
        tab_map.insert(enabled.tab_index(2).tab_stop(true));

        assert_tab_cycle(&mut tab_map, &[a_id, b_id, enabled_id]);
    }

    #[test]
    fn test_duplicate_focus_handle_uses_most_recent_group_position() {
        let focus_map = FocusRegistry::default();
        let mut tab_map = TabStopMap::default();

        let group0 = focus_map.allocate().tab_stop(true).tab_index(0);
        let group1 = focus_map.allocate().tab_stop(true).tab_index(0);
        let group2 = focus_map.allocate().tab_stop(true).tab_index(1);
        let moved_later = focus_map.allocate().tab_stop(true).tab_index(0);
        let moved_earlier = focus_map.allocate().tab_stop(true).tab_index(1);
        let (group0_id, group1_id, group2_id, moved_later_id, moved_earlier_id) = (
            group0.id,
            group1.id,
            group2.id,
            moved_later.id,
            moved_earlier.id,
        );

        tab_map.begin_group(0);
        tab_map.insert(group0);
        tab_map.insert(moved_later.clone());
        tab_map.end_group();

        tab_map.begin_group(1);
        tab_map.insert(group1);
        tab_map.end_group();

        tab_map.begin_group(2);
        tab_map.insert(moved_earlier.clone());
        tab_map.insert(moved_later);
        tab_map.insert(group2);
        tab_map.end_group();

        // Re-registering into an earlier group moves the canonical node into that group.
        tab_map.begin_group(0);
        tab_map.insert(moved_earlier);
        tab_map.end_group();

        assert_tab_cycle(
            &mut tab_map,
            &[
                group0_id,
                moved_earlier_id,
                group1_id,
                moved_later_id,
                group2_id,
            ],
        );
    }

    #[test]
    fn test_duplicate_focus_handle_insert_after_sorting() {
        let focus_map = FocusRegistry::default();
        let mut tab_map = TabStopMap::default();

        let third = focus_map.allocate().tab_stop(true).tab_index(2);
        let second = focus_map.allocate().tab_stop(true).tab_index(1);
        let first = focus_map.allocate().tab_stop(true).tab_index(0);
        let (first_id, second_id, third_id) = (first.id, second.id, third.id);

        tab_map.insert(third.clone());
        tab_map.insert(second.clone());
        tab_map.insert(first);

        // Sort nodes so `by_id` indices change from initial insertion order.
        assert_tab_cycle(&mut tab_map, &[first_id, second_id, third_id]);

        // Re-inserting an existing handle after sorting must update its sorted canonical node
        // rather than duplicating it or indexing its pre-sort slot.
        tab_map.insert(third.tab_index(-1));
        assert_tab_cycle(&mut tab_map, &[third_id, first_id, second_id]);

        // Re-inserting again with the same tab_index after another sort must still escape.
        tab_map.insert(second);
        assert_tab_cycle(&mut tab_map, &[third_id, first_id, second_id]);
    }
}
