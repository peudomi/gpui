use gpui::{Modifiers, ScrollDelta, TouchId, point, px};
use gpui_util::collections::FxHashMap;

#[derive(Default)]
pub(crate) struct TouchIds {
    next: u64,
    active: FxHashMap<i32, TouchId>,
}

impl TouchIds {
    pub(crate) fn start(&mut self, pointer_id: i32) -> Option<TouchId> {
        let next = self.next.checked_add(1)?;
        let touch_id = TouchId(self.next);
        self.next = next;
        self.active.insert(pointer_id, touch_id);
        Some(touch_id)
    }

    pub(crate) fn active(&self, pointer_id: i32) -> Option<TouchId> {
        self.active.get(&pointer_id).copied()
    }

    pub(crate) fn end(&mut self, pointer_id: i32) -> Option<TouchId> {
        self.active.remove(&pointer_id)
    }
}

/// The fields of a DOM `KeyboardEvent` that identify the pressed key.
#[derive(Clone, Copy)]
pub(crate) struct DomKey<'a> {
    /// The typed character, `Dead`, or the name of a key such as `Enter`.
    pub(crate) key: &'a str,
    /// The physical key, named after its position on a US keyboard.
    pub(crate) code: &'a str,
    /// The legacy key code, which browsers take from the active layout for letters.
    pub(crate) key_code: u32,
}

impl DomKey<'_> {
    pub(crate) fn to_gpui_key(self, modifiers: Modifiers, is_mac: bool) -> String {
        if modifiers.alt
            && self.is_changed_by_alt(is_mac)
            && let Some(key) = self.key_without_alt(modifiers.shift)
        {
            return key;
        }

        match self.key {
            "Enter" => "enter".to_string(),
            "Backspace" => "backspace".to_string(),
            "Tab" => "tab".to_string(),
            "Escape" => "escape".to_string(),
            "Delete" => "delete".to_string(),
            " " => "space".to_string(),
            "ArrowLeft" => "left".to_string(),
            "ArrowRight" => "right".to_string(),
            "ArrowUp" => "up".to_string(),
            "ArrowDown" => "down".to_string(),
            "Home" => "home".to_string(),
            "End" => "end".to_string(),
            "PageUp" => "pageup".to_string(),
            "PageDown" => "pagedown".to_string(),
            "Insert" => "insert".to_string(),
            "Control" => "control".to_string(),
            "Alt" => "alt".to_string(),
            "Shift" => "shift".to_string(),
            "Meta" => "platform".to_string(),
            "CapsLock" => "capslock".to_string(),
            other => {
                if let Some(rest) = other.strip_prefix('F') {
                    if let Ok(number) = rest.parse::<u8>() {
                        if (1..=35).contains(&number) {
                            return format!("f{number}");
                        }
                    }
                }
                other.to_lowercase()
            }
        }
    }

    /// Whether holding Alt may have replaced the character in `key`.
    ///
    /// Option composes characters on Apple platforms, including ASCII ones such
    /// as `@` on a German layout. Elsewhere Alt leaves an ASCII key alone.
    fn is_changed_by_alt(self, is_mac: bool) -> bool {
        let mut chars = self.key.chars();
        let is_character = chars.next().is_some() && chars.next().is_none();
        self.key == "Dead" || (is_character && (is_mac || !self.key.is_ascii()))
    }

    /// The key as GPUI names it when Alt is not held. Symbols include Shift.
    ///
    /// Letters follow the active layout. The browser doesn't say which symbols
    /// the layout has, so digits and punctuation assume a US keyboard.
    fn key_without_alt(self, shift: bool) -> Option<String> {
        // Browsers send these when they don't know the key or an input method
        // is handling it.
        const UNIDENTIFIED: u32 = 0;
        const PROCESSED_BY_INPUT_METHOD: u32 = 229;

        if let Ok(letter @ b'A'..=b'Z') = u8::try_from(self.key_code) {
            return Some(char::from(letter.to_ascii_lowercase()).to_string());
        }
        if let Some(letter) = self.code.strip_prefix("Key") {
            // Any other key code means that the layout has a symbol where a US
            // keyboard has this letter, such as `'` for `KeyQ` on Dvorak.
            return matches!(self.key_code, UNIDENTIFIED | PROCESSED_BY_INPUT_METHOD)
                .then(|| letter.to_ascii_lowercase());
        }

        let (unshifted, shifted) = match self.code {
            "Digit0" => ("0", ")"),
            "Digit1" => ("1", "!"),
            "Digit2" => ("2", "@"),
            "Digit3" => ("3", "#"),
            "Digit4" => ("4", "$"),
            "Digit5" => ("5", "%"),
            "Digit6" => ("6", "^"),
            "Digit7" => ("7", "&"),
            "Digit8" => ("8", "*"),
            "Digit9" => ("9", "("),
            "Backquote" => ("`", "~"),
            "Minus" => ("-", "_"),
            "Equal" => ("=", "+"),
            "BracketLeft" => ("[", "{"),
            "BracketRight" => ("]", "}"),
            "Backslash" => ("\\", "|"),
            "Semicolon" => (";", ":"),
            "Quote" => ("'", "\""),
            "Comma" => (",", "<"),
            "Period" => (".", ">"),
            "Slash" => ("/", "?"),
            "Space" => ("space", "space"),
            _ => return None,
        };
        Some(if shift { shifted } else { unshifted }.to_string())
    }
}

/// The text a key types, from the `key` of its DOM `KeyboardEvent`.
///
/// Only covers ASCII. The browser enters other characters through input events.
pub(crate) fn compute_key_char(key: &str, modifiers: Modifiers, is_mac: bool) -> Option<String> {
    // AltGr arrives as control+alt with the composed character in `key`;
    // other Command/Control combinations are not text.
    let is_alt_gr = !is_mac && modifiers.control && modifiers.alt;
    if (modifiers.platform || modifiers.control) && !is_alt_gr {
        return None;
    }

    (key.len() == 1).then(|| key.to_string())
}

/// Drops Shift from symbol keystrokes, as GPUI's Linux platform does.
pub(crate) fn keystroke_modifiers(key: &str, mut modifiers: Modifiers) -> Modifiers {
    // Browsers report the shifted character as the key (Shift+1 arrives as `!`),
    // so keeping Shift would produce `shift-!`, which never matches a `!`
    // binding. Shift stays on letters, where it distinguishes case, and on named
    // keys such as `tab` and `enter`.
    if modifiers.shift && key.chars().count() == 1 && key.to_lowercase() == key.to_uppercase() {
        modifiers.shift = false;
    }
    modifiers
}

/// Converts a DOM `WheelEvent`'s deltas, which are positive when scrolling down
/// or right, using its `deltaMode` as the unit.
pub(crate) fn wheel_scroll_delta(delta_mode: u32, delta_x: f32, delta_y: f32) -> ScrollDelta {
    const DOM_DELTA_LINE: u32 = 1;
    const DOM_DELTA_PAGE: u32 = 2;

    match delta_mode {
        DOM_DELTA_LINE => ScrollDelta::Lines(point(-delta_x, -delta_y)),
        DOM_DELTA_PAGE => ScrollDelta::Pages(point(-delta_x, -delta_y)),
        _ => ScrollDelta::Pixels(point(px(-delta_x), px(-delta_y))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Keystroke;

    #[test]
    fn browser_pointer_id_reuse_gets_a_new_touch_id() {
        let mut touch_ids = TouchIds::default();
        let first = touch_ids.start(7).expect("first touch id");
        let concurrent = touch_ids.start(8).expect("concurrent touch id");

        assert_ne!(first, concurrent);
        assert_eq!(touch_ids.active(7), Some(first));
        assert_eq!(touch_ids.end(7), Some(first));
        assert_eq!(touch_ids.active(7), None);

        let reused = touch_ids.start(7).expect("reused pointer touch id");
        assert_ne!(reused, first);
        assert_ne!(reused, concurrent);
    }

    #[test]
    fn wheel_delta_mode_selects_the_scroll_unit() {
        assert!(matches!(
            wheel_scroll_delta(0, 3., -4.),
            ScrollDelta::Pixels(delta) if delta == point(px(-3.), px(4.))
        ));
        assert!(matches!(
            wheel_scroll_delta(1, 3., -4.),
            ScrollDelta::Lines(delta) if delta == point(-3., 4.)
        ));
        assert!(matches!(
            wheel_scroll_delta(2, 0.5, -1.),
            ScrollDelta::Pages(delta) if delta == point(-0.5, 1.)
        ));
    }

    #[test]
    fn shift_is_dropped_only_from_symbol_keys() {
        let shift = Modifiers::shift();
        assert_eq!(keystroke_modifiers("!", shift), Modifiers::none());
        assert_eq!(keystroke_modifiers("?", shift), Modifiers::none());
        assert_eq!(keystroke_modifiers("a", shift), shift);
        assert_eq!(keystroke_modifiers("tab", shift), shift);
        let control_shift = Modifiers::control_shift();
        assert_eq!(
            keystroke_modifiers("!", control_shift),
            Modifiers::control()
        );
    }

    const ALT: Modifiers = Modifiers {
        control: false,
        alt: true,
        shift: false,
        platform: false,
        function: false,
    };
    const ALT_SHIFT: Modifiers = Modifiers { shift: true, ..ALT };
    const CMD_ALT: Modifiers = Modifiers {
        platform: true,
        ..ALT
    };
    const CMD_ALT_SHIFT: Modifiers = Modifiers {
        shift: true,
        ..CMD_ALT
    };
    const CTRL_ALT: Modifiers = Modifiers {
        control: true,
        ..ALT
    };

    /// Asserts which binding a key press matches.
    #[track_caller]
    fn assert_binding(
        is_mac: bool,
        modifiers: Modifiers,
        (key, code, key_code): (&str, &str, u32),
        expected: &'static str,
    ) {
        let dom_key = DomKey {
            key,
            code,
            key_code,
        };
        let key = dom_key.to_gpui_key(modifiers, is_mac);
        let keystroke = Keystroke {
            modifiers: keystroke_modifiers(&key, modifiers),
            key,
            key_char: None,
        };
        assert_eq!(
            keystroke,
            Keystroke::parse(expected).expect("valid keystroke")
        );
    }

    #[test]
    fn option_shortcuts_name_the_key_without_option() {
        for (modifiers, dom_key, expected) in [
            (CMD_ALT_SHIFT, ("˛", "KeyX", 88), "cmd-alt-shift-x"),
            (CMD_ALT_SHIFT, ("Ç", "KeyC", 67), "cmd-alt-shift-c"),
            (CMD_ALT_SHIFT, ("¸", "KeyZ", 90), "cmd-alt-shift-z"),
            (CMD_ALT, ("µ", "KeyM", 77), "cmd-alt-m"),
            (CMD_ALT, ("º", "Digit0", 48), "cmd-alt-0"),
            (CMD_ALT, ("¡", "Digit1", 49), "cmd-alt-1"),
            (CTRL_ALT, ("å", "KeyA", 65), "ctrl-alt-a"),
            (ALT, ("÷", "Slash", 191), "alt-/"),
            (ALT, ("Dead", "KeyN", 78), "alt-n"),
            (ALT, ("Dead", "Backquote", 192), "alt-`"),
            (ALT, ("\u{a0}", "Space", 32), "alt-space"),
            // Shift is part of a symbol, as without Option.
            (ALT_SHIFT, ("ﬁ", "Digit5", 53), "alt-%"),
            (ALT_SHIFT, ("¿", "Slash", 191), "alt-?"),
        ] {
            assert_binding(true, modifiers, dom_key, expected);
        }
    }

    #[test]
    fn option_shortcuts_follow_the_layout_of_letters() {
        // AZERTY, Dvorak and German.
        assert_binding(true, ALT, ("æ", "KeyQ", 65), "alt-a");
        assert_binding(true, ALT, ("ß", "Semicolon", 83), "alt-s");
        assert_binding(true, ALT, ("@", "KeyL", 76), "alt-l");

        // Not `alt-q`: this position types `'` on Dvorak.
        assert_binding(true, ALT, ("æ", "KeyQ", 222), "alt-æ");

        // An input method hides the key code, and synthetic events lack one.
        assert_binding(true, ALT, ("Dead", "KeyE", 229), "alt-e");
        assert_binding(true, ALT, ("µ", "KeyM", 0), "alt-m");
    }

    #[test]
    fn alt_keeps_keys_that_it_does_not_change() {
        for is_mac in [true, false] {
            assert_binding(is_mac, ALT, ("Enter", "Enter", 13), "alt-enter");
            assert_binding(is_mac, ALT, ("ArrowLeft", "ArrowLeft", 37), "alt-left");
            assert_binding(is_mac, ALT, ("F4", "F4", 115), "alt-f4");
            assert_binding(is_mac, ALT, (" ", "Space", 32), "alt-space");
            assert_binding(is_mac, ALT, ("5", "Numpad5", 101), "alt-5");
            assert_binding(is_mac, Modifiers::none(), ("é", "Digit2", 50), "é");
        }
    }

    #[test]
    fn alt_uses_the_physical_key_only_for_non_ascii_characters_off_apple_platforms() {
        assert_binding(false, CTRL_ALT, ("ą", "KeyA", 65), "ctrl-alt-a");
        assert_binding(false, CTRL_ALT, ("Dead", "Digit2", 50), "ctrl-alt-2");
        // The layout's own `/`, on a German keyboard.
        assert_binding(false, ALT_SHIFT, ("/", "Digit7", 55), "alt-/");
        assert_binding(false, CTRL_ALT, ("@", "KeyQ", 81), "ctrl-alt-@");
    }

    #[test]
    fn typed_text_keeps_the_character_composed_by_alt() {
        assert_eq!(compute_key_char("@", ALT, true).as_deref(), Some("@"));
        assert_eq!(compute_key_char("@", CTRL_ALT, false).as_deref(), Some("@"));
        assert_eq!(compute_key_char(" ", ALT, true).as_deref(), Some(" "));
        // The browser enters these.
        assert_eq!(compute_key_char("å", ALT, true), None);
        assert_eq!(compute_key_char("\u{a0}", ALT, true), None);
        assert_eq!(compute_key_char("Dead", ALT, true), None);
        // These are shortcuts, not text.
        assert_eq!(compute_key_char("@", CMD_ALT, true), None);
        assert_eq!(compute_key_char("@", CTRL_ALT, true), None);
    }
}
