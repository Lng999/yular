//! What the person at the keyboard did, independent of the terminal library.

/// One thing that came from the terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// A key press or its auto-repeat. Key releases are never reported.
    Key(Key),
    /// Text pasted in one go. It is inserted as text and never read as keys,
    /// so a pasted newline cannot submit the input.
    Paste(String),
    /// The terminal now has this many columns and rows.
    Resize {
        /// Columns.
        width: u16,
        /// Rows.
        height: u16,
    },
}

/// A key together with the modifiers held while it was pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key {
    /// Which key.
    pub code: KeyCode,
    /// Control was held.
    pub ctrl: bool,
    /// Alt (Option on macOS) was held.
    pub alt: bool,
    /// Shift was held. For `KeyCode::Char` the character already carries the
    /// shift (`'A'`, `'?'`), so this is only meaningful for the other keys.
    pub shift: bool,
}

/// The keys the interface distinguishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyCode {
    /// A character key, already shifted if Shift was held.
    Char(char),
    /// The Enter or Return key.
    Enter,
    /// The Tab key.
    Tab,
    /// Shift+Tab.
    BackTab,
    /// The Backspace key.
    Backspace,
    /// The Delete key.
    Delete,
    /// The Escape key.
    Esc,
    /// The left arrow.
    Left,
    /// The right arrow.
    Right,
    /// The up arrow.
    Up,
    /// The down arrow.
    Down,
    /// The Home key.
    Home,
    /// The End key.
    End,
    /// The Page Up key.
    PageUp,
    /// The Page Down key.
    PageDown,
    /// A function key, `F(1)` being F1.
    F(u8),
}

impl Key {
    /// A key with no modifiers held.
    pub const fn plain(code: KeyCode) -> Self {
        Self {
            code,
            ctrl: false,
            alt: false,
            shift: false,
        }
    }

    /// A character key pressed with Control held.
    pub const fn ctrl(c: char) -> Self {
        Self {
            code: KeyCode::Char(c),
            ctrl: true,
            alt: false,
            shift: false,
        }
    }

    /// A key pressed with Alt held.
    pub const fn alt(code: KeyCode) -> Self {
        Self {
            code,
            ctrl: false,
            alt: true,
            shift: false,
        }
    }

    /// A key pressed with Shift held.
    pub const fn shift(code: KeyCode) -> Self {
        Self {
            code,
            ctrl: false,
            alt: false,
            shift: true,
        }
    }

    /// A character key with no modifiers held.
    pub const fn char(c: char) -> Self {
        Self::plain(KeyCode::Char(c))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_key_has_no_modifiers() {
        let key = Key::plain(KeyCode::Enter);
        assert_eq!(key.code, KeyCode::Enter);
        assert!(!key.ctrl && !key.alt && !key.shift);
    }

    #[test]
    fn a_ctrl_key_is_a_char_with_only_ctrl_set() {
        let key = Key::ctrl('c');
        assert_eq!(key.code, KeyCode::Char('c'));
        assert!(key.ctrl && !key.alt && !key.shift);
    }

    #[test]
    fn alt_and_shift_keys_set_only_their_own_modifier() {
        let alt = Key::alt(KeyCode::Left);
        assert!(alt.alt && !alt.ctrl && !alt.shift);
        let shift = Key::shift(KeyCode::Tab);
        assert!(shift.shift && !shift.ctrl && !shift.alt);
    }

    #[test]
    fn a_char_key_equals_a_plain_char_code() {
        assert_eq!(Key::char('x'), Key::plain(KeyCode::Char('x')));
    }
}
