//! Observe the edits delivered to a focused text client, not the keyboard
//! events used to produce them. Ranges in this interface count UTF-16 units.
use super::{driver, input_window, test};
use crate::macos::native_view;
use futures::{StreamExt, channel::mpsc};
use gpui::{
    App, AsyncApp, Bounds, FocusHandle, InputHandler, Keystroke, Pixels, Point, UTF16Selection,
    Window, canvas, div, prelude::*,
};
use objc2::{
    msg_send,
    rc::{Retained, Weak, autoreleasepool},
    runtime::AnyObject,
};
use objc2_foundation::{NSAttributedString, NSRange};

use std::{cell::RefCell, ops::Range, rc::Rc};

#[derive(Debug, PartialEq)]
pub(crate) enum Edit {
    Mark {
        replacement: Option<Range<usize>>,
        text: String,
        selection: Option<Range<usize>>,
    },
    Commit(Option<Range<usize>>, String),
    Unmark,
}

#[derive(Clone)]
struct Client {
    edits: mpsc::UnboundedSender<Edit>,
    marked: Rc<RefCell<Option<Range<usize>>>>,
    adjusted_text: Option<(Range<usize>, String)>,
}

impl InputHandler for Client {
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut App,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: 0..0,
            reversed: false,
        })
    }

    fn marked_text_range(&mut self, _: &mut Window, _: &mut App) -> Option<Range<usize>> {
        self.marked.borrow().clone()
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        replacement: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
        _: &mut Window,
        _: &mut App,
    ) {
        let start = replacement.as_ref().map_or(0, |range| range.start);
        self.marked
            .replace(Some(start..start + text.encode_utf16().count()));
        let _ = self.edits.unbounded_send(Edit::Mark {
            replacement,
            text: text.into(),
            selection,
        });
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        _: &mut App,
    ) {
        self.marked.take();
        let _ = self.edits.unbounded_send(Edit::Commit(range, text.into()));
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut App) {
        self.marked.take();
        let _ = self.edits.unbounded_send(Edit::Unmark);
    }

    fn text_for_range(
        &mut self,
        _: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<String> {
        if let Some((adjusted_range, text)) = &self.adjusted_text {
            *adjusted = Some(adjusted_range.clone());
            return Some(text.clone());
        }
        Some("hello".into())
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<Bounds<Pixels>> {
        None
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<usize> {
        None
    }
}

pub(crate) struct TextField {
    focus: FocusHandle,
    client: Client,
    /// The keystroke of the last key down the view received.
    last_keystroke: Rc<RefCell<Option<Keystroke>>>,
    /// A keystroke the view handles itself, as an application shortcut would.
    handled_keystroke: Rc<RefCell<Option<Keystroke>>>,
}

impl Render for TextField {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let focus = self.focus.clone();
        let client = self.client.clone();
        let last_keystroke = self.last_keystroke.clone();
        let handled_keystroke = self.handled_keystroke.clone();
        div()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(move |event: &gpui::KeyDownEvent, _, cx| {
                last_keystroke.replace(Some(event.keystroke.clone()));
                if handled_keystroke.borrow().as_ref() == Some(&event.keystroke) {
                    cx.stop_propagation();
                }
            })
            .child(
                canvas(
                    |_, _, _| (),
                    move |_, _, window, cx| {
                        window.handle_input(&focus, client, cx);
                    },
                )
                .size_full(),
            )
    }
}

pub(crate) async fn field(
    cx: &mut AsyncApp,
) -> (gpui::WindowHandle<TextField>, mpsc::UnboundedReceiver<Edit>) {
    field_with_adjusted_text(cx, None).await
}

async fn field_with_adjusted_text(
    cx: &mut AsyncApp,
    adjusted_text: Option<(Range<usize>, String)>,
) -> (gpui::WindowHandle<TextField>, mpsc::UnboundedReceiver<Edit>) {
    let (edits, received) = mpsc::unbounded();
    let handle = input_window(cx, move |focus| TextField {
        focus,
        client: Client {
            edits,
            marked: Rc::default(),
            adjusted_text,
        },
        last_keystroke: Rc::default(),
        handled_keystroke: Rc::default(),
    })
    .await;
    (handle, received)
}

#[test]
async fn composed_character_reaches_the_focused_text_client(cx: &mut AsyncApp) {
    let (handle, mut edits) = field(cx).await;
    driver::compose_acute_e(handle, cx).await;
    {
        let edit = edits.next().await.unwrap();
        let Edit::Mark {
            text,
            replacement: None,
            ..
        } = edit
        else {
            panic!("expected an acute accent preedit, got {edit:?}");
        };
        assert_eq!(text, "´");
    }
    assert_eq!(edits.next().await, Some(Edit::Commit(None, "é".into())));
    assert!(
        handle
            .update(cx, |field, _, _| field.client.marked.borrow().is_none())
            .unwrap()
    );
}

#[test]
async fn attributed_substring_is_autoreleased(cx: &mut AsyncApp) {
    let (handle, _edits) = field(cx).await;
    let view = handle
        .update(cx, |_, window, _| native_view(window))
        .unwrap();
    let substring = autoreleasepool(|_| {
        let mut actual_range = NSRange::new(0, 0);
        // SAFETY: GPUI's NSView implements this NSTextInputClient method, and
        // `actual_range` outlives the synchronous call.
        let substring: Retained<AnyObject> = unsafe {
            msg_send![&*view, attributedSubstringForProposedRange: NSRange::new(0, 5), actualRange: &mut actual_range]
        };
        Weak::from_retained(&substring)
    });
    assert!(substring.load().is_none(), "the substring leaked");
}

#[test]
async fn attributed_substring_handles_null_actual_range_and_overflow(cx: &mut AsyncApp) {
    let (handle, _edits) = field_with_adjusted_text(cx, Some((1..4, "ell".into()))).await;
    let view = handle
        .update(cx, |_, window, _| native_view(window))
        .unwrap();
    autoreleasepool(|_| {
        // SAFETY: GPUI's NSView implements this NSTextInputClient method, and
        // AppKit documents `actualRange` as nullable.
        let substring: Option<Retained<NSAttributedString>> = unsafe {
            msg_send![
                &*view,
                attributedSubstringForProposedRange: NSRange::new(0, 5),
                actualRange: std::ptr::null_mut::<NSRange>()
            ]
        };
        let substring = substring.expect("expected attributed substring");
        assert_eq!(substring.string().to_string(), "ell");

        let mut actual_range = NSRange::new(0, 0);
        // SAFETY: GPUI's NSView implements this NSTextInputClient method, and
        // `actual_range` outlives the synchronous call.
        let substring: Option<Retained<NSAttributedString>> = unsafe {
            msg_send![
                &*view,
                attributedSubstringForProposedRange: NSRange::new(0, 5),
                actualRange: &mut actual_range
            ]
        };
        let substring = substring.expect("expected attributed substring");
        assert_eq!(substring.string().to_string(), "ell");
        assert_eq!(actual_range, NSRange::new(1, 3));

        let mut untouched_range = NSRange::new(99, 7);
        // SAFETY: GPUI's NSView implements this NSTextInputClient method, and
        // `untouched_range` outlives the synchronous call.
        let overflow: Option<Retained<NSAttributedString>> = unsafe {
            msg_send![
                &*view,
                attributedSubstringForProposedRange: NSRange::new(usize::MAX, 1),
                actualRange: &mut untouched_range
            ]
        };
        assert!(overflow.is_none());
        assert_eq!(untouched_range, NSRange::new(99, 7));
    });
}

/// Some layouts type characters with Control+Option, such as the comma on the
/// Russian and Ukrainian layouts. Native text views insert the characters
/// AppKit reports for a press that no shortcut handles.
#[test]
async fn control_option_character_reaches_the_focused_text_client(cx: &mut AsyncApp) {
    use objc2_app_kit::NSEventModifierFlags;
    // The key labelled `,` on a US keyboard, as the Ukrainian layout reports it.
    const COMMA_KEY: u16 = 43;
    let (handle, mut edits) = field(cx).await;

    let control = NSEventModifierFlags::Control;
    driver::press_key(handle, COMMA_KEY, ",", "б", control, cx).await;
    assert!(
        edits.try_recv().is_err(),
        "a Control press without Option is a shortcut, not text"
    );

    let control_option = NSEventModifierFlags::Control | NSEventModifierFlags::Option;
    driver::press_key(handle, COMMA_KEY, ",", "б", control_option, cx).await;
    assert_eq!(edits.try_recv().ok(), Some(Edit::Commit(None, ",".into())));
    assert!(edits.try_recv().is_err(), "the comma is inserted once");

    // A shortcut the application handles takes the press instead. GPUI names
    // the key after the active layout, so bind the keystroke it reported.
    let shortcut = handle
        .update(cx, |field, _, _| {
            let shortcut = field.last_keystroke.borrow().clone();
            field.handled_keystroke.replace(shortcut.clone());
            shortcut.expect("the view saw the Control+Option press")
        })
        .unwrap();
    driver::press_key(handle, COMMA_KEY, ",", "б", control_option, cx).await;
    assert!(
        edits.try_recv().is_err(),
        "the application handled {shortcut:?}"
    );
}
