//! Scenes about input: elements that move under a pointer that doesn't, and overlays.

use std::time::Duration;

use gpui::{
    AnyElement, AnyView, AppContext as _, Context, Div, Entity, InteractiveElement as _,
    IntoElement, ListAlignment, ListState, ParentElement as _, Pixels, Point, Render, SharedString,
    StatefulInteractiveElement as _, StyleRefinement, Styled, Window, deferred, div, list, point,
    prelude::FluentBuilder as _, px, size, uniform_list,
};

use crate::{
    cells::{label, scene_root},
    render::text_root,
    scene::{Frame, Palette, SceneSpec},
};

const ROW_HEIGHT: f32 = 24.;
const PANEL_TOP: f32 = 64.;
const PANEL_WIDTH: f32 = 160.;
const PANEL_HEIGHT: f32 = 216.;
/// How far below the top of a panel the pointer rests.
const POINTER_IN_PANEL: f32 = 84.;

/// Where the pointer rests in the panel at `index`.
const fn pointer_in_panel(index: usize) -> Point<Pixels> {
    point(
        px(panel_left(index) + 100.),
        px(PANEL_TOP + POINTER_IN_PANEL),
    )
}

const fn panel_left(index: usize) -> f32 {
    24. + index as f32 * (PANEL_WIDTH + 24.)
}

const DIV_PANEL: Point<Pixels> = pointer_in_panel(0);
const UNIFORM_LIST_PANEL: Point<Pixels> = pointer_in_panel(1);
const LIST_PANEL: Point<Pixels> = pointer_in_panel(2);

pub(crate) fn still_pointer() -> SceneSpec {
    SceneSpec::new(
        "still_pointer",
        "Rows moving under a pointer that stays where it is. Each row fills with the accent \
         color and turns its text light while hovered. A red mark left of each panel shows the \
         height at which the pointer rests in it. In every frame except \"covered\", the row next \
         to the mark of the panel with the pointer is the only one highlighted, both fill and \
         text. Frames: \"resting\", on \"Row 3\" of the left panel; \"scrolled\", 50 px further \
         down, \"Row 5\"; \"row_inserted\", with a row \"New\" added at the top, \"Row 4\"; \
         \"covered\", with a dialog and its backdrop over everything, no row; \"uncovered\", \
         \"Row 4\" again; \"uniform_list_scrolled\", \"Row 7\" of the middle panel; and \
         \"list_scrolled\", \"Row 5\" of the right panel, whose rows vary in height.",
        size(px(576.), px(304.)),
        |palette, _, cx| {
            let palette = *palette;
            let panels = cx.new(|_| ScrollPanels {
                palette,
                row_inserted: false,
                list_state: ListState::new(100, ListAlignment::Top, px(100.)),
            });
            cx.new(|_| StillPointer {
                palette,
                panels,
                covered: false,
            })
            .into()
        },
    )
    .with_frames(vec![
        Frame::new("resting", |frame| frame.move_mouse(DIV_PANEL)),
        Frame::new("scrolled", |frame| {
            frame.scroll(DIV_PANEL, point(px(0.), px(-50.)))
        }),
        Frame::new("row_inserted", |frame| {
            frame.update_view(|view: &mut StillPointer, _, cx| {
                view.panels.update(cx, |panels, cx| {
                    panels.row_inserted = true;
                    cx.notify();
                });
            })
        }),
        Frame::new("covered", |frame| {
            frame.update_view(|view: &mut StillPointer, _, cx| {
                view.covered = true;
                cx.notify();
            })
        }),
        Frame::new("uncovered", |frame| {
            frame.update_view(|view: &mut StillPointer, _, cx| {
                view.covered = false;
                cx.notify();
            })
        }),
        Frame::new("uniform_list_scrolled", |frame| {
            frame.move_mouse(UNIFORM_LIST_PANEL)?;
            frame.scroll(UNIFORM_LIST_PANEL, point(px(0.), px(-100.)))
        }),
        Frame::new("list_scrolled", |frame| {
            frame.move_mouse(LIST_PANEL)?;
            frame.scroll(LIST_PANEL, point(px(0.), px(-100.)))
        }),
    ])
}

struct StillPointer {
    palette: Palette,
    /// Drawn as a cached view, so that covering it has to redraw it to clear its hover styles.
    panels: Entity<ScrollPanels>,
    covered: bool,
}

impl Render for StillPointer {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let palette = self.palette;
        div()
            .relative()
            .size_full()
            .child(scene_root(&palette, "still_pointer"))
            .child(div().absolute().inset_0().child(
                AnyView::from(self.panels.clone()).cached(StyleRefinement::default().size_full()),
            ))
            .when(self.covered, |root| {
                root.child(
                    div()
                        .absolute()
                        .inset_0()
                        .occlude()
                        .bg(gpui::black().opacity(0.3))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .p_4()
                                .rounded_md()
                                .bg(palette.raised)
                                .border_1()
                                .border_color(palette.border)
                                .child("Dialog"),
                        ),
                )
            })
    }
}

struct ScrollPanels {
    palette: Palette,
    row_inserted: bool,
    list_state: ListState,
}

impl Render for ScrollPanels {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let palette = self.palette;
        let row = move |name: SharedString, height: f32| {
            div()
                .id(name.clone())
                .flex_none()
                .w_full()
                .h(px(height))
                .px_2()
                .flex()
                .items_center()
                .border_b_1()
                .border_color(palette.border)
                .hover(|style| style.bg(palette.accent).text_color(palette.accent_text))
                .child(name)
        };
        let numbered = move |index: usize, height: f32| row(format!("Row {index}").into(), height);
        let rows = div()
            .id("rows")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .when(self.row_inserted, |rows| {
                rows.child(row("New".into(), ROW_HEIGHT))
            })
            .children((0..30).map(|index| numbered(index, ROW_HEIGHT)));
        let uniform = uniform_list("uniform", 100, move |range, _, _| {
            range.map(|index| numbered(index, ROW_HEIGHT)).collect()
        })
        .size_full();
        let variable = list(self.list_state.clone(), move |index, _, _| {
            numbered(index, ROW_HEIGHT + (index % 3) as f32 * 8.).into_any_element()
        })
        .size_full();
        let panels = [
            ("div", rows.into_any_element()),
            ("uniform_list", uniform.into_any_element()),
            ("list", variable.into_any_element()),
        ];
        div()
            .relative()
            .size_full()
            .children(
                panels
                    .into_iter()
                    .enumerate()
                    .flat_map(|(index, (name, rows))| {
                        scroll_panel(&palette, panel_left(index), name, rows)
                    }),
            )
    }
}

/// A panel of `rows` with its name above it, and a mark at the height where the pointer rests.
fn scroll_panel(palette: &Palette, left: f32, name: &'static str, rows: AnyElement) -> [Div; 3] {
    [
        at(left, PANEL_TOP - 20.).child(label(palette, name)),
        at(left - 10., PANEL_TOP + POINTER_IN_PANEL - 1.)
            .w(px(8.))
            .h(px(2.))
            .bg(palette.tick),
        at(left, PANEL_TOP)
            .w(px(PANEL_WIDTH))
            .h(px(PANEL_HEIGHT))
            .overflow_hidden()
            .bg(palette.surface)
            .child(rows),
    ]
}

fn at(left: f32, top: f32) -> Div {
    div().absolute().left(px(left)).top(px(top))
}

/// Longer than a tooltip's default delay.
const TOOLTIP_DELAY: Duration = Duration::from_secs(1);

/// Over a button whose tooltip fits below and right of the pointer.
const TOOLTIP_BUTTON: Point<Pixels> = point(px(60.), px(72.));
/// Over a button in the window's bottom right corner.
const CORNER_BUTTON: Point<Pixels> = point(px(520.), px(336.));
/// Over a button whose tooltip fits on neither side of the pointer.
const WIDE_TOOLTIP_BUTTON: Point<Pixels> = point(px(300.), px(248.));
const DRAG_SOURCE: Point<Pixels> = point(px(60.), px(248.));
const DROP_TARGET: Point<Pixels> = point(px(140.), px(300.));
/// Over a menu item that is over a button.
const MENU_ITEM: Point<Pixels> = point(px(60.), px(108.));

pub(crate) fn overlays() -> SceneSpec {
    SceneSpec::new(
        "overlays",
        "What draws above the rest of the window. In the middle, a panel clips its text at its \
         bottom edge, while the deferred popover inside it reaches past that edge and covers the \
         box that comes after the panel. On the right, a deferred box with priority 1 covers one \
         with priority 0, although it comes first. Both look the same in every frame. Frames: \
         \"normal\"; \"tooltip\", below and right of the pointer on the \"Tooltip\" button, over \
         the popover; \"tooltip_in_corner\", above and left of the pointer on the \"Corner\" \
         button; \"tooltip_too_wide\", which fits on neither side of the pointer on the \"Wide\" \
         button and ends at the window's right edge; \"drag\", with a preview of the dragged item \
         at the pointer over the drop target, whose border turns accent; and \"menu\", a deferred \
         menu over the \"Tooltip\" button and the \"Behind\" button, with its second item \
         hovered, while \"Behind\" keeps its gray border.",
        size(px(560.), px(360.)),
        |palette, _, cx| {
            let palette = *palette;
            cx.new(|_| Overlays {
                palette,
                menu_open: false,
            })
            .into()
        },
    )
    .with_frames(vec![
        Frame::new("normal", |_| Ok(())),
        Frame::new("tooltip", |frame| {
            frame.move_mouse(TOOLTIP_BUTTON)?;
            frame.advance_clock(TOOLTIP_DELAY);
            Ok(())
        }),
        Frame::new("tooltip_in_corner", |frame| {
            frame.move_mouse(CORNER_BUTTON)?;
            frame.advance_clock(TOOLTIP_DELAY);
            Ok(())
        }),
        Frame::new("tooltip_too_wide", |frame| {
            frame.move_mouse(WIDE_TOOLTIP_BUTTON)?;
            frame.advance_clock(TOOLTIP_DELAY);
            Ok(())
        }),
        Frame::new("drag", |frame| {
            frame.move_mouse(DRAG_SOURCE)?;
            frame.mouse_down(DRAG_SOURCE)?;
            frame.drag_mouse(DROP_TARGET)
        }),
        Frame::new("menu", |frame| {
            frame.mouse_up(DROP_TARGET)?;
            frame.update_view(|view: &mut Overlays, _, cx| {
                view.menu_open = true;
                cx.notify();
            })?;
            frame.move_mouse(MENU_ITEM)
        }),
    ])
}

struct Overlays {
    palette: Palette,
    menu_open: bool,
}

/// The value dragged in the "overlays" scene.
struct DraggedItem;

impl Render for Overlays {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let palette = self.palette;
        let button = |left: f32, top: f32, name: &'static str| {
            boxed(&palette, at(left, top))
                .id(name)
                .w(px(88.))
                .h(px(28.))
                .flex()
                .items_center()
                .justify_center()
                .hover(|style| style.border_color(palette.accent))
                .child(name)
        };
        let tooltip = move |width: f32, text: &'static str| {
            move |_: &mut Window, cx: &mut gpui::App| {
                cx.new(|_| Tooltip {
                    palette,
                    width: px(width),
                    text,
                })
                .into()
            }
        };
        let clipping_panel = boxed(&palette, at(136., 56.))
            .w(px(200.))
            .h(px(72.))
            .p_2()
            .overflow_hidden()
            .child("A panel that clips its content at its edges, which cut this text off.")
            .child(deferred(
                floating(&palette, at(24., 40.))
                    .w(px(120.))
                    .h(px(72.))
                    .p_2()
                    .child("Deferred popover"),
            ));
        let after_panel = boxed(&palette, at(136., 136.))
            .w(px(200.))
            .h(px(56.))
            .p_2()
            .flex()
            .justify_end()
            .child("After");
        let priorities = [
            (1, 368., 56., palette.accent, "priority 1"),
            (0, 408., 88., palette.surface, "priority 0"),
        ]
        .map(|(priority, left, top, background, name)| {
            deferred(
                boxed(&palette, at(left, top))
                    .w(px(96.))
                    .h(px(64.))
                    .p_1()
                    .flex()
                    .items_end()
                    .justify_end()
                    .bg(background)
                    .when(priority == 1, |element| {
                        element.text_color(palette.accent_text)
                    })
                    .child(name),
            )
            .with_priority(priority)
        });
        let menu = deferred(
            floating(&palette, at(40., 60.))
                .id("menu")
                .occlude()
                .w(px(120.))
                .p_1()
                .children(["First", "Second", "Third"].map(|name| {
                    div()
                        .id(name)
                        .h(px(28.))
                        .px_2()
                        .flex()
                        .items_center()
                        .rounded_sm()
                        .hover(|style| style.bg(palette.accent).text_color(palette.accent_text))
                        .child(name)
                })),
        );
        div()
            .relative()
            .size_full()
            .child(scene_root(&palette, "overlays"))
            .child(button(16., 56., "Tooltip").tooltip(tooltip(120., "Below and right")))
            .child(button(16., 96., "Behind"))
            .child(clipping_panel)
            .child(after_panel)
            .children(priorities)
            .child(button(256., 234., "Wide").tooltip(tooltip(420., "Ends at the right edge")))
            .child(button(464., 324., "Corner").tooltip(tooltip(120., "Above and left")))
            .child(
                button(16., 234., "Drag me").on_drag(DraggedItem, move |_, offset, _, cx| {
                    cx.new(|_| DragPreview { palette, offset })
                }),
            )
            .child(
                boxed(&palette, at(88., 280.))
                    .w(px(120.))
                    .h(px(56.))
                    .p_2()
                    .drag_over::<DraggedItem>(move |style, _, _, _| {
                        style.border_color(palette.accent)
                    })
                    .child("Drop here"),
            )
            .when(self.menu_open, |root| root.child(menu))
    }
}

fn boxed(palette: &Palette, element: Div) -> Div {
    element
        .bg(palette.surface)
        .border_1()
        .border_color(palette.border)
        .rounded_md()
}

fn floating(palette: &Palette, element: Div) -> Div {
    boxed(palette, element).bg(palette.raised).shadow_md()
}

struct Tooltip {
    palette: Palette,
    width: Pixels,
    text: &'static str,
}

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        floating(&self.palette, text_root(&self.palette))
            .w(self.width)
            .p_2()
            .child(self.text)
    }
}

struct DragPreview {
    palette: Palette,
    /// Where the pointer was in the dragged element, which the preview's origin is relative to.
    offset: Point<Pixels>,
}

impl Render for DragPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // Puts the preview's top left corner at the pointer.
        div().pl(self.offset.x).pt(self.offset.y).child(
            floating(&self.palette, text_root(&self.palette))
                .w(px(88.))
                .p_1()
                .child("Dragged"),
        )
    }
}
