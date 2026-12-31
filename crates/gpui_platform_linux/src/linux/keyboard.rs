use gpui::{PlatformKeyboardLayout, SharedString};

#[cfg(any(feature = "wayland", feature = "x11"))]
pub(crate) enum ImeInput {
    InsertText(String),
    CommitOnPointerPress(String),
    SetMarkedText(String, Option<std::ops::Range<usize>>),
    UnmarkText,
    DeleteText,
    /// Empties the marked text, and leaves a field without any alone.
    ClearMarkedText,
}

#[cfg(any(feature = "wayland", feature = "x11"))]
impl ImeInput {
    /// An empty preedit can arrive while nothing is being composed. XIM sends
    /// one after a pointer press has ended the composition, and a Wayland
    /// compositor may send one with every `done`. The field may have a
    /// selection by then, which an empty `SetMarkedText` would delete.
    pub(crate) fn from_preedit(text: String, selection: Option<std::ops::Range<usize>>) -> Self {
        if text.is_empty() {
            Self::ClearMarkedText
        } else {
            Self::SetMarkedText(text, selection)
        }
    }

    pub(crate) fn dispatch(self, handler: &mut gpui::PlatformInputHandler) {
        match self {
            Self::InsertText(text) => handler.replace_text_in_range(None, &text),
            Self::CommitOnPointerPress(text) => handler.commit_text_on_pointer_press(&text),
            Self::SetMarkedText(text, selection) => {
                handler.replace_and_mark_text_in_range(None, &text, selection);
            }
            Self::UnmarkText => handler.unmark_text(),
            Self::DeleteText => {
                if let Some(marked) = handler.marked_text_range() {
                    handler.replace_text_in_range(Some(marked), "");
                }
            }
            Self::ClearMarkedText => {
                if handler.marked_text_range().is_some() {
                    handler.replace_and_mark_text_in_range(None, "", None);
                }
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct LinuxKeyboardLayout {
    name: SharedString,
}

impl PlatformKeyboardLayout for LinuxKeyboardLayout {
    fn id(&self) -> &str {
        &self.name
    }

    fn name(&self) -> &str {
        &self.name
    }
}

impl LinuxKeyboardLayout {
    pub(crate) fn new(name: SharedString) -> Self {
        Self { name }
    }
}

#[cfg(all(test, any(feature = "wayland", feature = "x11")))]
mod tests {
    use super::ImeInput;
    use gpui::{
        App, Bounds, Empty, InputHandler, Pixels, PlatformInputHandler, Point, TestAppContext,
        UTF16Selection, Window,
    };
    use std::{cell::RefCell, ops::Range, rc::Rc};

    /// An ASCII field, so that bytes and UTF-16 units agree.
    #[derive(Clone, Debug, PartialEq)]
    struct Field {
        text: String,
        selected: Range<usize>,
        marked: Option<Range<usize>>,
    }

    #[derive(Debug, PartialEq)]
    enum Edit {
        Replace,
        ReplaceAndMark,
    }

    #[derive(Clone)]
    struct Handler {
        field: Rc<RefCell<Field>>,
        edits: Rc<RefCell<Vec<Edit>>>,
    }

    impl Handler {
        fn replace(&self, range: Option<Range<usize>>, text: &str, mark: bool) {
            let mut field = self.field.borrow_mut();
            let range = range
                .or(field.marked.take())
                .unwrap_or(field.selected.clone());
            field.text.replace_range(range.clone(), text);
            let end = range.start + text.len();
            field.selected = end..end;
            field.marked = (mark && !text.is_empty()).then_some(range.start..end);
        }
    }

    impl InputHandler for Handler {
        fn selected_text_range(
            &mut self,
            _: bool,
            _: &mut Window,
            _: &mut App,
        ) -> Option<UTF16Selection> {
            Some(UTF16Selection {
                range: self.field.borrow().selected.clone(),
                reversed: false,
            })
        }

        fn marked_text_range(&mut self, _: &mut Window, _: &mut App) -> Option<Range<usize>> {
            self.field.borrow().marked.clone()
        }

        fn text_for_range(
            &mut self,
            range: Range<usize>,
            _: &mut Option<Range<usize>>,
            _: &mut Window,
            _: &mut App,
        ) -> Option<String> {
            self.field.borrow().text.get(range).map(Into::into)
        }

        fn replace_text_in_range(
            &mut self,
            range: Option<Range<usize>>,
            text: &str,
            _: &mut Window,
            _: &mut App,
        ) {
            self.edits.borrow_mut().push(Edit::Replace);
            self.replace(range, text, false);
        }

        fn replace_and_mark_text_in_range(
            &mut self,
            range: Option<Range<usize>>,
            text: &str,
            _: Option<Range<usize>>,
            _: &mut Window,
            _: &mut App,
        ) {
            self.edits.borrow_mut().push(Edit::ReplaceAndMark);
            self.replace(range, text, true);
        }

        fn unmark_text(&mut self, _: &mut Window, _: &mut App) {
            self.field.borrow_mut().marked = None;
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

    fn handler(cx: &mut TestAppContext, field: Field) -> (PlatformInputHandler, Handler) {
        let handler = Handler {
            field: Rc::new(RefCell::new(field)),
            edits: Rc::default(),
        };
        let window = cx.add_window(|_, _| Empty);
        let cx = window
            .update(cx, |_, window, cx| window.to_async(cx))
            .unwrap();
        (
            PlatformInputHandler::new(cx, Box::new(handler.clone())),
            handler,
        )
    }

    fn composing() -> Field {
        Field {
            text: "kanaABCDE".into(),
            selected: 4..4,
            marked: Some(0..4),
        }
    }

    #[gpui::test]
    fn clearing_the_preedit_after_a_press_keeps_the_selection(cx: &mut TestAppContext) {
        let (mut platform, handler) = handler(cx, composing());
        // A shift-click while composing: the press unmarks, the click selects,
        // and then the input method's answer to the reset arrives.
        ImeInput::UnmarkText.dispatch(&mut platform);
        handler.field.borrow_mut().selected = 4..9;
        ImeInput::from_preedit(String::new(), None).dispatch(&mut platform);
        let expected = Field {
            text: "kanaABCDE".into(),
            selected: 4..9,
            marked: None,
        };
        assert_eq!(*handler.field.borrow(), expected);
        assert_eq!(*handler.edits.borrow(), []);
    }

    /// Treeland sends `preedit_string("", 0, 0)` with every `done`, and fcitx5
    /// causes one each time the cursor rectangle changes.
    #[gpui::test]
    fn an_empty_preedit_without_a_composition_keeps_the_selection(cx: &mut TestAppContext) {
        let field = Field {
            text: "ABCDE".into(),
            selected: 1..4,
            marked: None,
        };
        let (mut platform, handler) = handler(cx, field.clone());
        ImeInput::from_preedit(String::new(), Some(0..0)).dispatch(&mut platform);
        assert_eq!(*handler.field.borrow(), field);
        assert_eq!(*handler.edits.borrow(), []);
    }

    /// Fields may report `replace_text_in_range` as an edit of the document,
    /// which cancelling a composition is not.
    #[gpui::test]
    fn clearing_the_preedit_removes_the_marked_text(cx: &mut TestAppContext) {
        let (mut platform, handler) = handler(cx, composing());
        ImeInput::from_preedit("kan".into(), None).dispatch(&mut platform);
        assert_eq!(handler.field.borrow().marked, Some(0..3));
        ImeInput::from_preedit(String::new(), None).dispatch(&mut platform);
        let expected = Field {
            text: "ABCDE".into(),
            selected: 0..0,
            marked: None,
        };
        assert_eq!(*handler.field.borrow(), expected);
        assert_eq!(
            *handler.edits.borrow(),
            [Edit::ReplaceAndMark, Edit::ReplaceAndMark]
        );
    }

    #[cfg(feature = "x11")]
    mod xim {
        use super::{Field, Handler, ImeInput, composing, handler};
        use crate::linux::x11::XimComposition;
        use gpui::{PlatformInputHandler, TestAppContext};

        /// The server time wraps around right after the click.
        const PRESSED_AT: u32 = u32::MAX;

        /// Composes "kana" before "ABCDE", then shift-clicks the end.
        fn shift_click_while_composing(
            cx: &mut TestAppContext,
        ) -> (PlatformInputHandler, Handler, XimComposition) {
            let field = Field {
                text: "ABCDE".into(),
                selected: 0..0,
                marked: None,
            };
            let (mut platform, handler) = handler(cx, field);
            let mut composition = XimComposition::default();
            composition.preedit("kana".into()).dispatch(&mut platform);
            assert_eq!(*handler.field.borrow(), composing());
            composition.keep_on_press(PRESSED_AT);
            composition.reset();
            ImeInput::UnmarkText.dispatch(&mut platform);
            handler.field.borrow_mut().selected = 4..9;
            (platform, handler, composition)
        }

        fn commit(
            composition: &mut XimComposition,
            text: &str,
            platform: &mut PlatformInputHandler,
        ) {
            if let Some(input) = composition.commit(text.into()) {
                input.dispatch(platform);
            }
        }

        /// IBus answers the reset with an empty preedit and a commit.
        #[gpui::test]
        fn committing_the_preedit_after_a_press_keeps_the_selection(cx: &mut TestAppContext) {
            let (mut platform, handler, mut composition) = shift_click_while_composing(cx);
            // The Shift of the click can still be on its way back, and a key that
            // the engine makes up has no time.
            composition.key_returned(PRESSED_AT - 1);
            composition.key_returned(x11rb::CURRENT_TIME);
            composition.preedit(String::new()).dispatch(&mut platform);
            commit(&mut composition, "kana", &mut platform);
            let expected = Field {
                text: "kanaABCDE".into(),
                selected: 4..9,
                marked: None,
            };
            assert_eq!(*handler.field.borrow(), expected);

            // Only the answer to the reset is dropped.
            commit(&mut composition, "kana", &mut platform);
            assert_eq!(handler.field.borrow().text, "kanakana");
        }

        /// fcitx5 doesn't commit after a reset, so the next commit is new text.
        #[gpui::test]
        fn text_committed_after_a_press_is_inserted(cx: &mut TestAppContext) {
            type Step = fn(&mut XimComposition, &mut PlatformInputHandler);
            let other_text: Step = |composition, platform| commit(composition, "x", platform);
            let after_key: Step = |composition, platform| {
                composition.key_returned(PRESSED_AT.wrapping_add(2));
                commit(composition, "kana", platform);
            };
            let after_preedit: Step = |composition, platform| {
                composition.preedit("ka".into()).dispatch(platform);
                commit(composition, "kana", platform);
            };
            for (step, expected) in [
                (other_text, "kanax"),
                (after_key, "kanakana"),
                (after_preedit, "kanakana"),
            ] {
                let (mut platform, handler, mut composition) = shift_click_while_composing(cx);
                composition.preedit(String::new()).dispatch(&mut platform);
                step(&mut composition, &mut platform);
                assert_eq!(handler.field.borrow().text, expected);
            }
        }
    }
}
