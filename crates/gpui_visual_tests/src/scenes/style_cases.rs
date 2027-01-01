//! Styles that depend on input, each drawn three ways, for a test that compares them.

use std::fmt;

use anyhow::Result;
use gpui::{
    AnyElement, AppContext as _, Context, Div, Empty, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, Point, Render, StatefulInteractiveElement as _,
    Styled, Window, div, point, px, size,
};

use crate::scene::{Frame, FrameContext, Palette, SceneSpec};

/// The name of every group in a case, so that nested groups share it.
const GROUP: &str = "group";

/// Over nothing.
const AWAY: Point<Pixels> = point(px(230.), px(110.));
/// Over the element that contains the subject, but not over the subject.
const BESIDE: Point<Pixels> = point(px(90.), px(30.));
/// Over the subject, and over the child that [`Placement::Parent`] gives it.
const ON: Point<Pixels> = point(px(110.), px(50.));
/// Over a focusable element elsewhere.
const OTHER_FOCUSABLE: Point<Pixels> = point(px(20.), px(100.));
/// Over an element that starts a drag.
const DRAG_SOURCE: Point<Pixels> = point(px(20.), px(20.));

/// One style that depends on input, such as `hover`, on one arrangement of elements.
///
/// All three scenes have the same elements and frames, and get the same input.
pub struct StyleCase {
    /// Names the style and the arrangement.
    pub name: String,
    /// Has the style, which input triggers.
    pub triggered: SceneSpec,
    /// Has the same refinements as part of the element's own style, whatever the input.
    pub applied: SceneSpec,
    /// Doesn't have the style.
    pub plain: SceneSpec,
}

impl StyleCase {
    /// Whether the input before the frame at `index` triggers the style.
    pub fn is_triggered_in(&self, index: usize) -> bool {
        self.triggered.frames[index].name.0 == TRIGGERED_FRAME
    }
}

const TRIGGERED_FRAME: &str = "triggered";

/// Every style that depends on input, on each arrangement of elements that it supports.
pub fn style_cases() -> Vec<StyleCase> {
    let mut cases = Vec::new();
    for trigger in Trigger::ALL {
        for &placement in trigger.placements() {
            for &identity in trigger.identities() {
                let case = Case {
                    trigger,
                    placement,
                    identity,
                };
                cases.push(StyleCase {
                    name: case.to_string(),
                    triggered: case.scene(Application::Triggered),
                    applied: case.scene(Application::Always),
                    plain: case.scene(Application::Never),
                });
            }
        }
    }
    cases
}

/// A method that styles an element depending on input.
#[derive(Clone, Copy, Debug)]
enum Trigger {
    Hover,
    GroupHover,
    Active,
    GroupActive,
    Focus,
    InFocus,
    FocusVisible,
    DragOver,
    GroupDragOver,
}

/// Which element has the style, and where the input goes.
#[derive(Clone, Copy, Debug)]
enum Placement {
    /// The subject has the style and gets the input.
    Element,
    /// The subject has the style and its child gets the input.
    Parent,
    /// The subject gets the input, next to its child, which has the style.
    Child,
    /// The subject has the style and defines the group that the style names.
    OwnGroup,
    /// As [`Self::OwnGroup`], inside another group of the same name.
    OwnGroupInGroup,
    /// The subject defines the group and its child has the style. The input goes to the subject,
    /// next to that child.
    GroupMember,
    /// As [`Self::GroupMember`], inside another group of the same name.
    GroupMemberInGroup,
}

/// Whether the styled element has an ID, which it needs to keep state between frames.
#[derive(Clone, Copy, Debug)]
enum Identity {
    WithId,
    WithoutId,
}

/// When the refinements that a case tests apply.
#[derive(Clone, Copy, Debug)]
enum Application {
    Never,
    Always,
    Triggered,
}

impl Trigger {
    const ALL: [Trigger; 9] = [
        Trigger::Hover,
        Trigger::GroupHover,
        Trigger::Active,
        Trigger::GroupActive,
        Trigger::Focus,
        Trigger::InFocus,
        Trigger::FocusVisible,
        Trigger::DragOver,
        Trigger::GroupDragOver,
    ];

    fn placements(self) -> &'static [Placement] {
        match self {
            Trigger::Hover | Trigger::Active | Trigger::DragOver => {
                &[Placement::Element, Placement::Parent]
            }
            // This applies inside the focused element, and the others only to that element.
            Trigger::InFocus => &[Placement::Element, Placement::Child],
            Trigger::Focus | Trigger::FocusVisible => &[Placement::Element],
            Trigger::GroupHover | Trigger::GroupActive | Trigger::GroupDragOver => &[
                Placement::OwnGroup,
                Placement::OwnGroupInGroup,
                Placement::GroupMember,
                Placement::GroupMemberInGroup,
            ],
        }
    }

    fn identities(self) -> &'static [Identity] {
        match self {
            // Only elements with an ID have these methods.
            Trigger::Active | Trigger::GroupActive => &[Identity::WithId],
            Trigger::Hover
            | Trigger::GroupHover
            | Trigger::Focus
            | Trigger::InFocus
            | Trigger::FocusVisible
            | Trigger::DragOver
            | Trigger::GroupDragOver => &[Identity::WithId, Identity::WithoutId],
        }
    }

    /// Input that goes elsewhere, then beside the subject, then triggers the style, and then
    /// goes elsewhere again.
    fn frames(self) -> Vec<Frame> {
        let frames: [fn(&mut FrameContext) -> Result<()>; 4] = match self {
            Trigger::Hover | Trigger::GroupHover => [
                |frame| frame.move_mouse(AWAY),
                |frame| frame.move_mouse(BESIDE),
                |frame| frame.move_mouse(ON),
                |frame| frame.move_mouse(AWAY),
            ],
            Trigger::Active | Trigger::GroupActive => [
                |frame| frame.move_mouse(ON),
                |frame| press(frame, BESIDE),
                |frame| {
                    frame.mouse_up(BESIDE)?;
                    press(frame, ON)
                },
                |frame| frame.mouse_up(ON),
            ],
            Trigger::Focus | Trigger::InFocus => [
                |frame| frame.move_mouse(ON),
                |frame| click(frame, OTHER_FOCUSABLE),
                |frame| click(frame, ON),
                |frame| click(frame, OTHER_FOCUSABLE),
            ],
            Trigger::FocusVisible => [
                |frame| click(frame, OTHER_FOCUSABLE),
                // A click focuses the subject without making that visible.
                |frame| click(frame, ON),
                |frame| frame.press_key("a"),
                |frame| click(frame, OTHER_FOCUSABLE),
            ],
            Trigger::DragOver | Trigger::GroupDragOver => [
                |frame| {
                    press(frame, DRAG_SOURCE)?;
                    frame.drag_mouse(AWAY)
                },
                |frame| frame.drag_mouse(BESIDE),
                |frame| frame.drag_mouse(ON),
                |frame| {
                    frame.drag_mouse(AWAY)?;
                    frame.mouse_up(AWAY)
                },
            ],
        };
        ["before", "beside", TRIGGERED_FRAME, "after"]
            .into_iter()
            .zip(frames)
            .map(|(name, prepare)| Frame::new(name, prepare))
            .collect()
    }
}

fn press(frame: &mut FrameContext, position: Point<Pixels>) -> Result<()> {
    frame.move_mouse(position)?;
    frame.mouse_down(position)
}

fn click(frame: &mut FrameContext, position: Point<Pixels>) -> Result<()> {
    press(frame, position)?;
    frame.mouse_up(position)
}

#[derive(Clone, Copy)]
struct Case {
    trigger: Trigger,
    placement: Placement,
    identity: Identity,
}

impl fmt::Display for Case {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Case {
            trigger,
            placement,
            identity,
        } = self;
        write!(f, "{trigger:?}-{placement:?}-{identity:?}")
    }
}

impl Case {
    fn scene(self, application: Application) -> SceneSpec {
        SceneSpec::new(
            "style_case",
            "An element styled by input, drawn for a test and not part of the catalog.",
            size(px(240.), px(120.)),
            move |palette, _, cx| {
                let palette = *palette;
                cx.new(|cx| StyleCaseView {
                    palette,
                    case: self,
                    application,
                    focus: cx.focus_handle(),
                    child_focus: cx.focus_handle(),
                    other_focus: cx.focus_handle(),
                })
                .into()
            },
        )
        .with_frames(self.trigger.frames())
    }

    fn effect(self, palette: Palette) -> Effect {
        let laid_out = match (self.trigger, self.identity) {
            // Layout finds the state of these in the element's state.
            (Trigger::Hover | Trigger::GroupHover, Identity::WithoutId) => false,
            // These need the hit test, which follows layout.
            (Trigger::DragOver | Trigger::GroupDragOver, _) => false,
            (Trigger::Hover | Trigger::GroupHover, Identity::WithId)
            | (
                Trigger::Active
                | Trigger::GroupActive
                | Trigger::Focus
                | Trigger::InFocus
                | Trigger::FocusVisible,
                _,
            ) => true,
        };
        Effect { palette, laid_out }
    }
}

/// The refinements that a case tests.
#[derive(Clone, Copy)]
struct Effect {
    palette: Palette,
    /// Whether they include some that affect layout.
    laid_out: bool,
}

impl Effect {
    fn apply<S: Styled>(self, element: S) -> S {
        let Effect { palette, laid_out } = self;
        let element = element
            .bg(palette.accent)
            .border_color(palette.tick)
            .rounded(px(6.));
        if laid_out {
            element.pl(px(12.)).text_color(palette.accent_text)
        } else {
            element
        }
    }
}

struct StyleCaseView {
    palette: Palette,
    case: Case,
    application: Application,
    focus: FocusHandle,
    child_focus: FocusHandle,
    other_focus: FocusHandle,
}

/// The value that the drag cases drag.
struct Dragged;

impl StyleCaseView {
    /// Gives `element` the style that the case tests.
    fn styled(&self, element: Div) -> AnyElement {
        let effect = self.case.effect(self.palette);
        let refine = move |style| effect.apply(style);
        const ID: &str = "styled";
        let element = match self.application {
            Application::Never => element,
            Application::Always => effect.apply(element),
            Application::Triggered => match self.case.trigger {
                Trigger::Hover => element.hover(refine),
                Trigger::GroupHover => element.group_hover(GROUP, refine),
                Trigger::Focus => element.focus(refine),
                Trigger::InFocus => element.in_focus(refine),
                Trigger::FocusVisible => element.focus_visible(refine),
                Trigger::DragOver => {
                    element.drag_over::<Dragged>(move |style, _, _, _| refine(style))
                }
                Trigger::GroupDragOver => element.group_drag_over::<Dragged>(GROUP, refine),
                Trigger::Active => return element.id(ID).active(refine).into_any_element(),
                Trigger::GroupActive => {
                    return element
                        .id(ID)
                        .group_active(GROUP, refine)
                        .into_any_element();
                }
            },
        };
        match self.case.identity {
            Identity::WithId => element.id(ID).into_any_element(),
            Identity::WithoutId => element.into_any_element(),
        }
    }
}

impl Render for StyleCaseView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let palette = self.palette;
        let at = |x: f32, y: f32, width: f32, height: f32| {
            div()
                .absolute()
                .left(px(x))
                .top(px(y))
                .w(px(width))
                .h(px(height))
        };
        let boxed = |element: Div| {
            element
                .bg(palette.surface)
                .border_1()
                .border_color(palette.border)
                .text_color(palette.text)
        };
        // The subject covers (100, 40) to (180, 80) in the window.
        let subject = boxed(at(20., 20., 80., 40.));
        let styled_child = || boxed(at(30., 6., 40., 26.)).child("Aa");
        let subject = match self.case.placement {
            Placement::Element => self.styled(subject.track_focus(&self.focus).child("Element")),
            Placement::Parent => self.styled(
                subject.child(
                    at(0., 0., 40., 30.)
                        .id("child")
                        .on_click(|_, _, _| {})
                        .child("Child"),
                ),
            ),
            Placement::Child => subject
                .track_focus(&self.focus)
                .child(self.styled(styled_child().track_focus(&self.child_focus)))
                .into_any_element(),
            Placement::OwnGroup | Placement::OwnGroupInGroup => {
                self.styled(subject.group(GROUP).child("Group"))
            }
            Placement::GroupMember | Placement::GroupMemberInGroup => subject
                .group(GROUP)
                .child(self.styled(styled_child()))
                .into_any_element(),
        };
        let container = at(80., 20., 140., 80.).bg(palette.raised);
        let container = match self.case.placement {
            Placement::Element
            | Placement::Parent
            | Placement::Child
            | Placement::OwnGroup
            | Placement::GroupMember => container,
            Placement::OwnGroupInGroup | Placement::GroupMemberInGroup => container.group(GROUP),
        };
        div()
            .relative()
            .size_full()
            .child(
                at(10., 10., 20., 20.)
                    .id("drag source")
                    .bg(palette.border)
                    .on_drag(Dragged, |_, _, _, cx| cx.new(|_| Empty)),
            )
            .child(
                at(10., 90., 20., 20.)
                    .track_focus(&self.other_focus)
                    .bg(palette.border),
            )
            .child(container.child(subject))
    }
}
