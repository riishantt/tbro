//! Key representation and the Vim-style prefix grammar (§19).
//!
//! The keymap is **data**, loaded from config, and validated at startup. `Key` and `Mods`
//! are defined here rather than reused from `crossterm` so that configuration parsing has
//! no terminal dependency; `sem-ui` translates real events into these.

use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

impl Mods {
    pub const NONE: Self = Self {
        ctrl: false,
        alt: false,
        shift: false,
    };
    pub const CTRL: Self = Self {
        ctrl: true,
        alt: false,
        shift: false,
    };
    pub const ALT: Self = Self {
        ctrl: false,
        alt: true,
        shift: false,
    };
    pub const SHIFT: Self = Self {
        ctrl: false,
        alt: false,
        shift: true,
    };

    #[must_use]
    pub const fn is_none(self) -> bool {
        !self.ctrl && !self.alt && !self.shift
    }

    /// True when nothing but Shift is held.
    ///
    /// The distinction that matters for typed text: `A` arrives as Shift+`a` on some
    /// terminals and as a bare `A` on others, and both are a character the reader typed.
    #[must_use]
    pub const fn is_typing(self) -> bool {
        !self.ctrl && !self.alt
    }
}

/// A single key press.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Key {
    Char(char),
    Enter,
    Tab,
    BackTab,
    Backspace,
    Delete,
    Esc,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    F(u8),
}

/// A key with modifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct KeyChord {
    pub key: Key,
    pub mods: Mods,
}

impl KeyChord {
    #[must_use]
    pub const fn plain(key: Key) -> Self {
        Self {
            key,
            mods: Mods::NONE,
        }
    }

    #[must_use]
    pub const fn ctrl(c: char) -> Self {
        Self {
            key: Key::Char(c),
            mods: Mods::CTRL,
        }
    }

    #[must_use]
    pub const fn char(c: char) -> Self {
        Self {
            key: Key::Char(c),
            mods: Mods::NONE,
        }
    }

    /// Parse one chord: `a`, `G`, `<C-d>`, `<Tab>`, `<S-Tab>`, `<Esc>`, `<F5>`.
    ///
    /// Note the deliberate asymmetry for letters: `G` is `Char('G')` with no shift
    /// modifier, matching what terminals actually deliver. Requiring `<S-g>` would make
    /// every uppercase binding in the default keymap wrong.
    pub fn parse(s: &str) -> Result<Self, KeyParseError> {
        let s = s.trim();
        if s.is_empty() {
            return Err(KeyParseError::Empty);
        }
        if !s.starts_with('<') {
            let mut it = s.chars();
            let c = it.next().ok_or(KeyParseError::Empty)?;
            if it.next().is_some() {
                return Err(KeyParseError::Unknown(s.to_string()));
            }
            return Ok(Self::char(c));
        }
        let inner = s
            .strip_prefix('<')
            .and_then(|s| s.strip_suffix('>'))
            .ok_or_else(|| KeyParseError::Unknown(s.to_string()))?;

        let mut mods = Mods::NONE;
        let mut rest = inner;
        loop {
            let lower = rest.to_ascii_lowercase();
            if let Some(r) = lower.strip_prefix("c-").map(|_| &rest[2..]) {
                mods.ctrl = true;
                rest = r;
            } else if let Some(r) = lower
                .strip_prefix("a-")
                .or_else(|| lower.strip_prefix("m-"))
                .map(|_| &rest[2..])
            {
                mods.alt = true;
                rest = r;
            } else if let Some(r) = lower.strip_prefix("s-").map(|_| &rest[2..]) {
                mods.shift = true;
                rest = r;
            } else {
                break;
            }
        }

        let key = match rest.to_ascii_lowercase().as_str() {
            "enter" | "cr" | "return" => Key::Enter,
            "tab" => {
                if mods.shift {
                    mods.shift = false;
                    Key::BackTab
                } else {
                    Key::Tab
                }
            }
            "bs" | "backspace" => Key::Backspace,
            "del" | "delete" => Key::Delete,
            "esc" | "escape" => Key::Esc,
            "left" => Key::Left,
            "right" => Key::Right,
            "up" => Key::Up,
            "down" => Key::Down,
            "home" => Key::Home,
            "end" => Key::End,
            "pageup" | "pgup" => Key::PageUp,
            "pagedown" | "pgdn" => Key::PageDown,
            "insert" | "ins" => Key::Insert,
            "space" => Key::Char(' '),
            "lt" => Key::Char('<'),
            "gt" => Key::Char('>'),
            other => {
                if let Some(n) = other.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) {
                    Key::F(n)
                } else {
                    let mut it = rest.chars();
                    let c = it.next().ok_or(KeyParseError::Empty)?;
                    if it.next().is_some() {
                        return Err(KeyParseError::Unknown(s.to_string()));
                    }
                    Key::Char(c)
                }
            }
        };
        Ok(Self { key, mods })
    }

    /// Parse a whole sequence: `"go"` is two chords, `"<C-d>"` is one, `"g<C-d>"` is two.
    pub fn parse_sequence(s: &str) -> Result<Vec<Self>, KeyParseError> {
        let mut out = Vec::new();
        let mut rest = s.trim();
        while !rest.is_empty() {
            if rest.starts_with('<') {
                let end = rest
                    .find('>')
                    .ok_or_else(|| KeyParseError::Unknown(rest.to_string()))?;
                out.push(Self::parse(&rest[..=end])?);
                rest = &rest[end + 1..];
            } else {
                let c = rest.chars().next().ok_or(KeyParseError::Empty)?;
                out.push(Self::char(c));
                rest = &rest[c.len_utf8()..];
            }
        }
        if out.is_empty() {
            return Err(KeyParseError::Empty);
        }
        Ok(out)
    }
}

impl fmt::Display for KeyChord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self.key {
            Key::Char(' ') => "Space".to_string(),
            Key::Char(c) => {
                if self.mods.is_none() {
                    return write!(f, "{c}");
                }
                c.to_string()
            }
            Key::Enter => "Enter".into(),
            Key::Tab => "Tab".into(),
            Key::BackTab => "S-Tab".into(),
            Key::Backspace => "BS".into(),
            Key::Delete => "Del".into(),
            Key::Esc => "Esc".into(),
            Key::Left => "Left".into(),
            Key::Right => "Right".into(),
            Key::Up => "Up".into(),
            Key::Down => "Down".into(),
            Key::Home => "Home".into(),
            Key::End => "End".into(),
            Key::PageUp => "PgUp".into(),
            Key::PageDown => "PgDn".into(),
            Key::Insert => "Ins".into(),
            Key::F(n) => format!("F{n}"),
        };
        let mut prefix = String::new();
        if self.mods.ctrl {
            prefix.push_str("C-");
        }
        if self.mods.alt {
            prefix.push_str("A-");
        }
        if self.mods.shift && !matches!(self.key, Key::BackTab) {
            prefix.push_str("S-");
        }
        write!(f, "<{prefix}{name}>")
    }
}

/// Render a sequence for the pending-key indicator in the status line.
#[must_use]
pub fn format_sequence(seq: &[KeyChord]) -> String {
    seq.iter().map(ToString::to_string).collect()
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeyParseError {
    #[error("empty key specification")]
    Empty,
    #[error("unrecognised key specification: {0:?}")]
    Unknown(String),
}

#[cfg(test)]
mod tests {
    // Test fixtures are built by string concatenation, where the clarity of `format!`
    // beats a `fold` with `write!`. Naming is looser here too: `d` for a DOM and `f` for
    // a form read better in a twenty-line test than in production code.
    #![allow(
        clippy::format_collect,
        clippy::many_single_char_names,
        clippy::similar_names,
        clippy::cast_possible_wrap,
        clippy::cast_sign_loss
    )]
    use super::*;

    #[test]
    fn parses_plain_characters() {
        assert_eq!(KeyChord::parse("g").unwrap(), KeyChord::char('g'));
        assert_eq!(KeyChord::parse("G").unwrap(), KeyChord::char('G'));
    }

    #[test]
    fn parses_modifiers() {
        assert_eq!(KeyChord::parse("<C-d>").unwrap(), KeyChord::ctrl('d'));
        let alt = KeyChord::parse("<A-x>").unwrap();
        assert!(alt.mods.alt && !alt.mods.ctrl);
    }

    #[test]
    fn shift_tab_is_backtab() {
        assert_eq!(
            KeyChord::parse("<S-Tab>").unwrap(),
            KeyChord::plain(Key::BackTab)
        );
        assert_eq!(KeyChord::parse("<Tab>").unwrap(), KeyChord::plain(Key::Tab));
    }

    #[test]
    fn parses_named_keys_and_function_keys() {
        assert_eq!(KeyChord::parse("<Esc>").unwrap().key, Key::Esc);
        assert_eq!(KeyChord::parse("<F5>").unwrap().key, Key::F(5));
        assert_eq!(KeyChord::parse("<Space>").unwrap().key, Key::Char(' '));
    }

    #[test]
    fn parses_sequences() {
        let s = KeyChord::parse_sequence("go").unwrap();
        assert_eq!(s, vec![KeyChord::char('g'), KeyChord::char('o')]);
        let s = KeyChord::parse_sequence("]]").unwrap();
        assert_eq!(s.len(), 2);
        let s = KeyChord::parse_sequence("g<C-d>").unwrap();
        assert_eq!(s, vec![KeyChord::char('g'), KeyChord::ctrl('d')]);
    }

    #[test]
    fn rejects_garbage() {
        assert!(KeyChord::parse("").is_err());
        assert!(KeyChord::parse("<C-").is_err());
        assert!(KeyChord::parse("abc").is_err());
    }

    #[test]
    fn display_round_trips_through_parse() {
        for s in ["<C-d>", "<Esc>", "<Tab>", "<S-Tab>", "<F12>"] {
            let k = KeyChord::parse(s).unwrap();
            assert_eq!(KeyChord::parse(&k.to_string()).unwrap(), k, "{s}");
        }
    }

    #[test]
    fn pending_indicator_reads_naturally() {
        let seq = KeyChord::parse_sequence("g").unwrap();
        assert_eq!(format_sequence(&seq), "g");
    }
}
