//! The key types the view's state machine takes. Natively they are crossterm's, so the terminal
//! loop passes its events through unchanged. crossterm does not build for `wasm32`, so the
//! browser build defines same-named types here instead, with only the keys, modifiers, and
//! operations `App` uses; the modules that handle keys import them from this module and never from
//! `crossterm`.
//!
//! [`from_dom`] turns a browser key press into these types on both targets, so the mapping the
//! page uses is tested natively against the events crossterm gives the terminal.

#[cfg(not(target_arch = "wasm32"))]
pub use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

#[cfg(target_arch = "wasm32")]
pub use mirror::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

/// The part of crossterm's key types `App` uses, for the browser build. Names, variants, fields,
/// and operations are crossterm's, so `App` compiles unchanged against either.
#[cfg(target_arch = "wasm32")]
mod mirror {
    /// A key, as crossterm names it. Only the keys the view answers to.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum KeyCode {
        Backspace,
        Enter,
        Up,
        Down,
        PageUp,
        PageDown,
        Tab,
        /// Shift+Tab.
        BackTab,
        Esc,
        Char(char),
    }

    /// Whether a key went down or up. The browser view only passes on `keydown`, so a press is
    /// the only kind there is.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum KeyEventKind {
        Press,
    }

    /// The modifiers held with a key, as a set of flags like crossterm's.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    pub struct KeyModifiers(u8);

    impl KeyModifiers {
        pub const NONE: Self = Self(0);
        pub const SHIFT: Self = Self(1);
        pub const CONTROL: Self = Self(1 << 1);
        pub const ALT: Self = Self(1 << 2);

        /// Whether every flag of `other` is set.
        pub fn contains(self, other: Self) -> bool {
            self.0 & other.0 == other.0
        }

        /// Whether any flag of `other` is set.
        pub fn intersects(self, other: Self) -> bool {
            self.0 & other.0 != 0
        }

        pub fn is_empty(self) -> bool {
            self.0 == 0
        }
    }

    impl std::ops::BitOr for KeyModifiers {
        type Output = Self;

        fn bitor(self, other: Self) -> Self {
            Self(self.0 | other.0)
        }
    }

    impl std::ops::BitOrAssign for KeyModifiers {
        fn bitor_assign(&mut self, other: Self) {
            self.0 |= other.0;
        }
    }

    /// A key press, with the fields of crossterm's `KeyEvent` that `App` reads.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct KeyEvent {
        pub code: KeyCode,
        pub modifiers: KeyModifiers,
        pub kind: KeyEventKind,
    }

    impl KeyEvent {
        /// A press of `code` with `modifiers`, as crossterm's constructor builds one.
        pub const fn new(code: KeyCode, modifiers: KeyModifiers) -> Self {
            Self {
                code,
                modifiers,
                kind: KeyEventKind::Press,
            }
        }
    }
}

/// The key press a browser `keydown` event stands for, from its `key` property and its modifier
/// flags, or `None` for a key the view does not answer to, which the page then leaves to the
/// browser.
///
/// `key` is the DOM's key value: the character typed (`"a"`, `"S"`, `"?"`), or a named key
/// (`"Enter"`, `"ArrowUp"`, `"PageDown"`). Shift+Tab arrives as `"Tab"` with `shift`, and becomes
/// crossterm's `BackTab` with `SHIFT`, as a terminal reports it. A press with the Meta (Command)
/// key is the browser's or the system's, so it is never the view's.
// Natively only the tests call it, so they test the mapping the page uses.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub fn from_dom(key: &str, ctrl: bool, alt: bool, shift: bool, meta: bool) -> Option<KeyEvent> {
    if meta {
        return None;
    }
    let mut chars = key.chars();
    let code = match (chars.next(), chars.next()) {
        (Some(c), None) => KeyCode::Char(c),
        _ => match key {
            "Backspace" => KeyCode::Backspace,
            "Enter" => KeyCode::Enter,
            "ArrowUp" => KeyCode::Up,
            "ArrowDown" => KeyCode::Down,
            "PageUp" => KeyCode::PageUp,
            "PageDown" => KeyCode::PageDown,
            "Tab" if shift => KeyCode::BackTab,
            "Tab" => KeyCode::Tab,
            "Escape" => KeyCode::Esc,
            _ => return None,
        },
    };
    let mut modifiers = KeyModifiers::NONE;
    for (held, flag) in [
        (shift, KeyModifiers::SHIFT),
        (ctrl, KeyModifiers::CONTROL),
        (alt, KeyModifiers::ALT),
    ] {
        if held {
            modifiers |= flag;
        }
    }
    Some(KeyEvent::new(code, modifiers))
}

/// Whether the page stops the browser's own action for `key`, which it does for the keys it
/// passes to the view without Ctrl or Alt, and for the two Ctrl keys the view uses: Ctrl+C quits
/// and Ctrl+U clears a field. Without this, Tab moves the focus off the page, `/` opens Firefox's
/// quick find, and Ctrl+U opens the page source. Other Ctrl and Alt presses, such as Ctrl+R, stay
/// the browser's.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub fn takes_from_browser(key: &KeyEvent) -> bool {
    if !key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
    {
        return true;
    }
    key.modifiers.contains(KeyModifiers::CONTROL)
        && !key.modifiers.contains(KeyModifiers::ALT)
        && matches!(key.code, KeyCode::Char('c' | 'u'))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// For a key as the help names it, the browser's `keydown` (its DOM key value, and whether Ctrl
    /// and Shift are held, as on a US layout) and the event the view takes for that key in the
    /// terminal, built with crossterm's types.
    fn browser_and_terminal(name: &str) -> ((&str, bool, bool), KeyEvent) {
        let plain = |code| KeyEvent::new(code, KeyModifiers::NONE);
        match name {
            "Up" => (("ArrowUp", false, false), plain(KeyCode::Up)),
            "Down" => (("ArrowDown", false, false), plain(KeyCode::Down)),
            "PgUp" => (("PageUp", false, false), plain(KeyCode::PageUp)),
            "PgDn" => (("PageDown", false, false), plain(KeyCode::PageDown)),
            "Tab" => (("Tab", false, false), plain(KeyCode::Tab)),
            "Enter" => (("Enter", false, false), plain(KeyCode::Enter)),
            "Esc" => (("Escape", false, false), plain(KeyCode::Esc)),
            "Backspace" => (("Backspace", false, false), plain(KeyCode::Backspace)),
            "Shift+Tab" => (
                ("Tab", false, true),
                KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT),
            ),
            "Ctrl+C" => (
                ("c", true, false),
                KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            ),
            "Ctrl+U" => (
                ("u", true, false),
                KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
            ),
            _ => {
                let mut chars = name.chars();
                let c = chars.next().unwrap();
                assert!(chars.next().is_none(), "an unknown key name: {name}");
                // Shift gives the capitals and `?`.
                let shift = c.is_ascii_uppercase() || c == '?';
                let modifiers = if shift {
                    KeyModifiers::SHIFT
                } else {
                    KeyModifiers::NONE
                };
                (
                    (name, false, shift),
                    KeyEvent::new(KeyCode::Char(c), modifiers),
                )
            }
        }
    }

    /// Every key the help lists, split from its comma-separated key column, and the keys the
    /// forms and prompts take that the help mentions only in its descriptions.
    fn every_key() -> Vec<&'static str> {
        let mut keys: Vec<&str> = crate::tui::ui::HELP_KEYS
            .iter()
            .flat_map(|(names, _)| names.split(", "))
            .collect();
        keys.extend(["Enter", "Backspace", "Shift+Tab", "Ctrl+U"]);
        keys
    }

    #[test]
    fn every_help_key_maps_to_the_event_the_terminal_gives() {
        let keys = every_key();
        assert!(keys.len() > 20, "the help's keys were not found: {keys:?}");
        for name in keys {
            let ((key, ctrl, shift), terminal) = browser_and_terminal(name);
            let mapped = from_dom(key, ctrl, false, shift, false);
            assert_eq!(mapped, Some(terminal), "{name} as {key:?}");
            assert!(
                takes_from_browser(&mapped.unwrap()),
                "{name} would also reach the browser"
            );
        }
    }

    #[test]
    fn keys_the_view_does_not_use_stay_with_the_browser() {
        for key in [
            "F5",
            "F12",
            "ArrowLeft",
            "Home",
            "Shift",
            "Control",
            "Dead",
            "",
        ] {
            assert_eq!(from_dom(key, false, false, false, false), None, "{key:?}");
        }
        // Command+R, and Ctrl+R, reload the page.
        assert_eq!(from_dom("r", false, false, false, true), None);
        let ctrl_r = from_dom("r", true, false, false, false).unwrap();
        assert!(!takes_from_browser(&ctrl_r));
        let alt_q = from_dom("q", false, true, false, false).unwrap();
        assert!(!takes_from_browser(&alt_q));
    }

    #[test]
    fn a_character_outside_ascii_is_typed() {
        assert_eq!(
            from_dom("é", false, false, false, false),
            Some(KeyEvent::new(KeyCode::Char('é'), KeyModifiers::NONE))
        );
    }
}
