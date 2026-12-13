//! Translating terminal events into the keymap's vocabulary (§19).
//!
//! `sem-config` deliberately defines its own [`KeyChord`] rather than reusing
//! `crossterm`'s, so configuration parsing has no terminal dependency. This module is the
//! one place the two meet.
//!
//! It also owns the rule that makes the whole keyboard model work: **typing inside an
//! input never triggers browser commands** (§10.3). Input mode swallows every printable
//! key, and only `Esc` and `Enter` escape it.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use sem_config::{Key, KeyChord, Mods};
use sem_engine::ZapAction;

/// Translate a `crossterm` key event.
///
/// Returns `None` for events that are not key presses — key *releases* arrive on Windows
/// and on terminals with the kitty protocol, and acting on both would double every
/// keystroke.
#[must_use]
pub fn translate(event: KeyEvent) -> Option<KeyChord> {
    if event.kind != KeyEventKind::Press && event.kind != KeyEventKind::Repeat {
        return None;
    }

    let m = event.modifiers;
    let mut mods = Mods {
        ctrl: m.contains(KeyModifiers::CONTROL),
        alt: m.contains(KeyModifiers::ALT),
        shift: m.contains(KeyModifiers::SHIFT),
    };

    let key = match event.code {
        KeyCode::Char(c) => {
            // Shift is already reflected in the character the terminal sent, so keeping
            // the modifier as well would make `G` fail to match a `G` binding.
            if c.is_uppercase() || !c.is_alphabetic() {
                mods.shift = false;
            }
            Key::Char(c)
        }
        KeyCode::Enter => Key::Enter,
        KeyCode::Tab => Key::Tab,
        KeyCode::BackTab => {
            mods.shift = false;
            Key::BackTab
        }
        KeyCode::Backspace => Key::Backspace,
        KeyCode::Delete => Key::Delete,
        KeyCode::Esc => Key::Esc,
        KeyCode::Left => Key::Left,
        KeyCode::Right => Key::Right,
        KeyCode::Up => Key::Up,
        KeyCode::Down => Key::Down,
        KeyCode::Home => Key::Home,
        KeyCode::End => Key::End,
        KeyCode::PageUp => Key::PageUp,
        KeyCode::PageDown => Key::PageDown,
        KeyCode::Insert => Key::Insert,
        KeyCode::F(n) => Key::F(n),
        _ => return None,
    };

    Some(KeyChord { key, mods })
}

/// What an editing widget should do with a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditAction {
    Insert(char),
    Backspace,
    Delete,
    Left,
    Right,
    Home,
    End,
    WordLeft,
    WordRight,
    DeleteWordBack,
    DeleteToStart,
    DeleteToEnd,
    /// Accept the input.
    Submit,
    /// Abandon it.
    Cancel,
    /// Completion, history, and the like.
    Previous,
    Next,
    /// Not an editing key; ignore it rather than letting it reach the browser.
    Ignored,
}

/// Interpret a key while an input has focus.
///
/// **Every** printable key becomes `Insert`, whatever the keymap says. This is the rule
/// that makes it safe to type a URL containing `q`, or a password containing `:`.
#[must_use]
pub fn edit_action(chord: KeyChord) -> EditAction {
    let m = chord.mods;
    match chord.key {
        Key::Esc => EditAction::Cancel,
        Key::Enter => EditAction::Submit,
        Key::Backspace => {
            if m.ctrl || m.alt {
                EditAction::DeleteWordBack
            } else {
                EditAction::Backspace
            }
        }
        Key::Delete => EditAction::Delete,
        Key::Left => {
            if m.ctrl || m.alt {
                EditAction::WordLeft
            } else {
                EditAction::Left
            }
        }
        Key::Right => {
            if m.ctrl || m.alt {
                EditAction::WordRight
            } else {
                EditAction::Right
            }
        }
        Key::Home => EditAction::Home,
        Key::End => EditAction::End,
        Key::Up => EditAction::Previous,
        Key::Down => EditAction::Next,
        Key::Char(c) if m.ctrl => match c.to_ascii_lowercase() {
            'a' => EditAction::Home,
            'e' => EditAction::End,
            'b' => EditAction::Left,
            'f' => EditAction::Right,
            'w' => EditAction::DeleteWordBack,
            'u' => EditAction::DeleteToStart,
            'k' => EditAction::DeleteToEnd,
            'h' => EditAction::Backspace,
            'd' => EditAction::Delete,
            'c' | 'g' => EditAction::Cancel,
            'p' => EditAction::Previous,
            'n' => EditAction::Next,
            _ => EditAction::Ignored,
        },
        // A plain or shifted printable character always inserts. This is the guarantee
        // that typing in a field never runs a browser command.
        Key::Char(c) if !m.alt => EditAction::Insert(c),
        _ => EditAction::Ignored,
    }
}

/// Apply an edit action to a cursor. Returns true when the buffer changed.
pub fn apply_edit(cursor: &mut sem_text::TextCursor, action: &EditAction) -> bool {
    match action {
        EditAction::Insert(c) => {
            cursor.insert(*c);
            true
        }
        EditAction::Backspace => cursor.backspace(),
        EditAction::Delete => cursor.delete(),
        EditAction::Left => {
            cursor.left();
            false
        }
        EditAction::Right => {
            cursor.right();
            false
        }
        EditAction::Home => {
            cursor.home();
            false
        }
        EditAction::End => {
            cursor.end();
            false
        }
        EditAction::WordLeft => {
            cursor.word_left();
            false
        }
        EditAction::WordRight => {
            cursor.word_right();
            false
        }
        EditAction::DeleteWordBack => cursor.delete_word_back(),
        EditAction::DeleteToStart => cursor.delete_to_start(),
        EditAction::DeleteToEnd => cursor.delete_to_end(),
        EditAction::Submit
        | EditAction::Cancel
        | EditAction::Previous
        | EditAction::Next
        | EditAction::Ignored => false,
    }
}

/// Digits typed in link-hint mode (§19: numbers are counts, hints are their own mode).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HintAction {
    /// Append a digit.
    Digit(char),
    /// Remove the last digit.
    Backspace,
    /// Follow the buffered number.
    Accept,
    Cancel,
    Ignored,
}

#[must_use]
pub fn hint_action(chord: KeyChord) -> HintAction {
    match chord.key {
        Key::Char(c) if c.is_ascii_digit() => HintAction::Digit(c),
        Key::Backspace => HintAction::Backspace,
        Key::Enter => HintAction::Accept,
        Key::Esc => HintAction::Cancel,
        _ => HintAction::Ignored,
    }
}

/// Translate a key press for the element picker (§8).
///
/// The picker is modal, so this runs before the keymap and deliberately does not consult
/// it: `j` and `k` scroll the page everywhere else, and a user in the middle of aiming at
/// an ad should not have the page move under them. Both vim keys and arrows work, because
/// the picker is the one mode a user may reach without knowing the rest of the keymap.
#[must_use]
pub fn zap_action(chord: KeyChord) -> ZapAction {
    match chord.key {
        Key::Char('j') | Key::Down => ZapAction::Next,
        Key::Char('k') | Key::Up => ZapAction::Prev,
        // Widen selects the enclosing element, so it goes with "out and left".
        Key::Char('h') | Key::Left => ZapAction::Widen,
        Key::Char('l') | Key::Right => ZapAction::Narrow,
        Key::Enter | Key::Char('x') => ZapAction::Confirm,
        Key::Esc | Key::Char('q') => ZapAction::Cancel,
        _ => ZapAction::Ignored,
    }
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
    use crossterm::event::KeyEventState;

    fn press(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
        KeyEvent {
            code,
            modifiers: mods,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        }
    }

    #[test]
    fn plain_characters_translate() {
        let c = translate(press(KeyCode::Char('g'), KeyModifiers::NONE)).unwrap();
        assert_eq!(c, KeyChord::char('g'));
    }

    #[test]
    fn uppercase_does_not_carry_a_shift_modifier() {
        // Otherwise a `G` binding would never fire, because terminals send the shifted
        // character *and* the modifier.
        let c = translate(press(KeyCode::Char('G'), KeyModifiers::SHIFT)).unwrap();
        assert_eq!(c, KeyChord::char('G'));
        assert!(!c.mods.shift);
    }

    #[test]
    fn control_combinations_translate() {
        let c = translate(press(KeyCode::Char('d'), KeyModifiers::CONTROL)).unwrap();
        assert_eq!(c, KeyChord::ctrl('d'));
    }

    #[test]
    fn special_keys_translate() {
        assert_eq!(
            translate(press(KeyCode::Tab, KeyModifiers::NONE))
                .unwrap()
                .key,
            Key::Tab
        );
        assert_eq!(
            translate(press(KeyCode::Esc, KeyModifiers::NONE))
                .unwrap()
                .key,
            Key::Esc
        );
        assert_eq!(
            translate(press(KeyCode::F(5), KeyModifiers::NONE))
                .unwrap()
                .key,
            Key::F(5)
        );
        let bt = translate(press(KeyCode::BackTab, KeyModifiers::SHIFT)).unwrap();
        assert_eq!(bt.key, Key::BackTab);
        assert!(!bt.mods.shift, "BackTab already means shift-tab");
    }

    #[test]
    fn key_releases_are_ignored() {
        // Acting on both press and release would double every keystroke.
        let release = KeyEvent {
            code: KeyCode::Char('j'),
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Release,
            state: KeyEventState::NONE,
        };
        assert!(translate(release).is_none());
    }

    #[test]
    fn key_repeats_are_honoured() {
        let repeat = KeyEvent {
            code: KeyCode::Char('j'),
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Repeat,
            state: KeyEventState::NONE,
        };
        assert!(
            translate(repeat).is_some(),
            "holding a key must keep scrolling"
        );
    }

    #[test]
    fn translated_chords_match_the_default_keymap() {
        // The end-to-end check: a real terminal event reaches a real binding.
        let map = sem_config::Keymap::default_validated();
        let mut seq = sem_config::KeySequence::new();
        let g = translate(press(KeyCode::Char('g'), KeyModifiers::NONE)).unwrap();
        let o = translate(press(KeyCode::Char('o'), KeyModifiers::NONE)).unwrap();
        assert!(matches!(
            seq.feed(&map, g),
            sem_config::KeyOutcome::Pending(_)
        ));
        assert_eq!(
            seq.feed(&map, o),
            sem_config::KeyOutcome::Action("open".into())
        );
    }

    #[test]
    fn typing_in_an_input_never_runs_a_browser_command() {
        // §10.3: this is the rule the whole keyboard model rests on.
        for c in ['q', 'j', 'g', ':', '/', 'G', '5', 'o'] {
            let chord = KeyChord::char(c);
            assert_eq!(
                edit_action(chord),
                EditAction::Insert(c),
                "{c:?} must insert, not dispatch"
            );
        }
    }

    #[test]
    fn esc_always_leaves_input_mode() {
        assert_eq!(edit_action(KeyChord::plain(Key::Esc)), EditAction::Cancel);
    }

    #[test]
    fn enter_submits() {
        assert_eq!(edit_action(KeyChord::plain(Key::Enter)), EditAction::Submit);
    }

    #[test]
    fn readline_bindings_work_in_inputs() {
        assert_eq!(edit_action(KeyChord::ctrl('a')), EditAction::Home);
        assert_eq!(edit_action(KeyChord::ctrl('e')), EditAction::End);
        assert_eq!(edit_action(KeyChord::ctrl('w')), EditAction::DeleteWordBack);
        assert_eq!(edit_action(KeyChord::ctrl('u')), EditAction::DeleteToStart);
        assert_eq!(edit_action(KeyChord::ctrl('k')), EditAction::DeleteToEnd);
    }

    #[test]
    fn editing_applies_to_a_grapheme_cursor() {
        let mut cursor = sem_text::TextCursor::new("");
        for c in "héllo".chars() {
            apply_edit(&mut cursor, &EditAction::Insert(c));
        }
        assert_eq!(cursor.text(), "héllo");

        apply_edit(&mut cursor, &EditAction::Backspace);
        assert_eq!(cursor.text(), "héll");

        apply_edit(&mut cursor, &EditAction::Home);
        apply_edit(&mut cursor, &EditAction::Right);
        apply_edit(&mut cursor, &EditAction::Delete);
        assert_eq!(
            cursor.text(),
            "hll",
            "the accented cluster must delete as one"
        );
    }

    #[test]
    fn word_deletion_works_on_a_url() {
        let mut cursor = sem_text::TextCursor::new("https://example.test/some/path");
        apply_edit(&mut cursor, &EditAction::DeleteWordBack);
        assert!(!cursor.text().ends_with("path"));
    }

    #[test]
    fn non_editing_keys_are_ignored_rather_than_leaking() {
        assert_eq!(edit_action(KeyChord::plain(Key::F(5))), EditAction::Ignored);
        assert_eq!(edit_action(KeyChord::ctrl('z')), EditAction::Ignored);
    }

    #[test]
    fn hint_mode_accepts_digits_and_cancels_on_esc() {
        assert_eq!(hint_action(KeyChord::char('4')), HintAction::Digit('4'));
        assert_eq!(hint_action(KeyChord::plain(Key::Enter)), HintAction::Accept);
        assert_eq!(hint_action(KeyChord::plain(Key::Esc)), HintAction::Cancel);
        assert_eq!(hint_action(KeyChord::char('x')), HintAction::Ignored);
    }

    #[test]
    fn unknown_key_codes_do_not_panic() {
        assert!(translate(press(
            KeyCode::Media(crossterm::event::MediaKeyCode::Play),
            KeyModifiers::NONE
        ))
        .is_none());
        assert!(translate(press(KeyCode::Null, KeyModifiers::NONE)).is_none());
    }
}
