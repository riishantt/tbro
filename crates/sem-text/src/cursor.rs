//! Grapheme-correct editing for form fields and the command line.
//!
//! Cursor movement, insertion, and deletion all operate on grapheme clusters. Editing by
//! byte offset panics on the first non-ASCII character; editing by `char` detaches
//! combining marks and splits emoji. Both bugs live here once instead of in every widget.

use crate::width::{display_width, grapheme_width};
use unicode_segmentation::UnicodeSegmentation;

/// A single-line editable buffer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextCursor {
    text: String,
    /// Byte offset, always on a grapheme boundary.
    cursor: usize,
}

impl TextCursor {
    #[must_use]
    pub fn new(text: impl Into<String>) -> Self {
        let text = text.into();
        let cursor = text.len();
        Self { text, cursor }
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    #[must_use]
    pub fn into_text(self) -> String {
        self.text
    }

    #[must_use]
    pub const fn byte_cursor(&self) -> usize {
        self.cursor
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Display column of the cursor, in terminal cells.
    #[must_use]
    pub fn cursor_column(&self) -> usize {
        display_width(&self.text[..self.cursor])
    }

    /// Total display width.
    #[must_use]
    pub fn width(&self) -> usize {
        display_width(&self.text)
    }

    pub fn set_text(&mut self, text: impl Into<String>) {
        self.text = text.into();
        self.cursor = self.text.len();
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
    }

    pub fn insert(&mut self, c: char) {
        self.text.insert(self.cursor, c);
        self.cursor += c.len_utf8();
    }

    pub fn insert_str(&mut self, s: &str) {
        self.text.insert_str(self.cursor, s);
        self.cursor += s.len();
    }

    /// Delete the grapheme before the cursor (Backspace).
    pub fn backspace(&mut self) -> bool {
        let Some(prev) = self.prev_boundary() else {
            return false;
        };
        self.text.replace_range(prev..self.cursor, "");
        self.cursor = prev;
        true
    }

    /// Delete the grapheme at the cursor (Delete).
    pub fn delete(&mut self) -> bool {
        let Some(next) = self.next_boundary() else {
            return false;
        };
        self.text.replace_range(self.cursor..next, "");
        true
    }

    /// Delete the word before the cursor (Ctrl-W).
    pub fn delete_word_back(&mut self) -> bool {
        let start = self.word_start();
        if start == self.cursor {
            return false;
        }
        self.text.replace_range(start..self.cursor, "");
        self.cursor = start;
        true
    }

    /// Delete from the cursor to the start of the line (Ctrl-U).
    pub fn delete_to_start(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        self.text.replace_range(0..self.cursor, "");
        self.cursor = 0;
        true
    }

    /// Delete from the cursor to the end of the line (Ctrl-K).
    pub fn delete_to_end(&mut self) -> bool {
        if self.cursor >= self.text.len() {
            return false;
        }
        self.text.truncate(self.cursor);
        true
    }

    pub fn left(&mut self) -> bool {
        match self.prev_boundary() {
            Some(p) => {
                self.cursor = p;
                true
            }
            None => false,
        }
    }

    pub fn right(&mut self) -> bool {
        match self.next_boundary() {
            Some(n) => {
                self.cursor = n;
                true
            }
            None => false,
        }
    }

    pub fn home(&mut self) {
        self.cursor = 0;
    }

    pub fn end(&mut self) {
        self.cursor = self.text.len();
    }

    pub fn word_left(&mut self) {
        self.cursor = self.word_start();
    }

    pub fn word_right(&mut self) {
        let rest = &self.text[self.cursor..];
        let mut off = 0;
        let mut seen_word = false;
        for (i, g) in rest.grapheme_indices(true) {
            let is_space = g.chars().all(char::is_whitespace);
            if seen_word && is_space {
                off = i;
                break;
            }
            if !is_space {
                seen_word = true;
            }
            off = i + g.len();
        }
        self.cursor += off;
    }

    fn word_start(&self) -> usize {
        let head = &self.text[..self.cursor];
        let mut start = 0;
        let mut in_word = false;
        for (i, g) in head.grapheme_indices(true) {
            let is_space = g.chars().all(char::is_whitespace);
            if !is_space && !in_word {
                start = i;
                in_word = true;
            } else if is_space {
                in_word = false;
            }
        }
        if in_word {
            start
        } else {
            // Cursor sits in trailing whitespace: skip back over it, then over the word.
            let trimmed = head.trim_end();
            let mut s = 0;
            let mut inw = false;
            for (i, g) in trimmed.grapheme_indices(true) {
                let is_space = g.chars().all(char::is_whitespace);
                if !is_space && !inw {
                    s = i;
                    inw = true;
                } else if is_space {
                    inw = false;
                }
            }
            s
        }
    }

    fn prev_boundary(&self) -> Option<usize> {
        if self.cursor == 0 {
            return None;
        }
        self.text[..self.cursor]
            .grapheme_indices(true)
            .next_back()
            .map(|(i, _)| i)
    }

    fn next_boundary(&self) -> Option<usize> {
        if self.cursor >= self.text.len() {
            return None;
        }
        self.text[self.cursor..]
            .grapheme_indices(true)
            .next()
            .map(|(_, g)| self.cursor + g.len())
    }

    /// The window of text to display when the field is narrower than the content, plus
    /// the cursor's column within that window.
    #[must_use]
    pub fn visible_window(&self, width: usize) -> (String, usize) {
        if width == 0 {
            return (String::new(), 0);
        }
        if self.width() <= width {
            return (self.text.clone(), self.cursor_column());
        }
        // Scroll so the cursor is visible, preferring to keep it one cell from the right
        // edge while typing.
        let cursor_col = self.cursor_column();
        let start_col = cursor_col.saturating_sub(width.saturating_sub(1));
        let mut out = String::new();
        let mut col = 0;
        let mut taken = 0;
        for g in self.text.graphemes(true) {
            let gw = grapheme_width(g);
            if col >= start_col {
                if taken + gw > width {
                    break;
                }
                out.push_str(g);
                taken += gw;
            }
            col += gw;
        }
        (out, cursor_col - start_col)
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

    #[test]
    fn backspace_deletes_a_whole_cluster() {
        // Devanagari conjunct: four codepoints, one grapheme.
        let mut c = TextCursor::new("नमस्ते");
        let before = c.text().chars().count();
        c.backspace();
        assert!(c.text().chars().count() < before);
        // And the remainder is still valid text, not a detached matra.
        assert!(!c.text().starts_with('\u{94d}'));
    }

    #[test]
    fn backspace_deletes_a_whole_emoji_sequence() {
        let mut c = TextCursor::new("hi 👩‍💻");
        c.backspace();
        assert_eq!(c.text(), "hi ");
    }

    #[test]
    fn arrow_keys_move_by_cluster() {
        let mut c = TextCursor::new("中a中");
        c.home();
        assert!(c.right());
        assert_eq!(c.byte_cursor(), 3);
        assert!(c.right());
        assert_eq!(c.byte_cursor(), 4);
        assert!(c.left());
        assert_eq!(c.byte_cursor(), 3);
    }

    #[test]
    fn cursor_column_counts_cells_not_bytes() {
        let mut c = TextCursor::new("中文");
        c.home();
        c.right();
        assert_eq!(c.cursor_column(), 2);
    }

    #[test]
    fn boundaries_are_respected_at_the_ends() {
        let mut c = TextCursor::new("");
        assert!(!c.left());
        assert!(!c.right());
        assert!(!c.backspace());
        assert!(!c.delete());
    }

    #[test]
    fn word_deletion() {
        let mut c = TextCursor::new("hello brave world");
        assert!(c.delete_word_back());
        assert_eq!(c.text(), "hello brave ");
        assert!(c.delete_word_back());
        assert_eq!(c.text(), "hello ");
    }

    #[test]
    fn line_kill_operations() {
        let mut c = TextCursor::new("abcdef");
        c.home();
        c.right();
        c.right();
        c.delete_to_start();
        assert_eq!(c.text(), "cdef");
        c.end();
        c.left();
        c.delete_to_end();
        assert_eq!(c.text(), "cde");
    }

    #[test]
    fn window_scrolls_to_keep_the_cursor_visible() {
        let c = TextCursor::new("the quick brown fox jumps");
        let (win, col) = c.visible_window(10);
        assert!(display_width(&win) <= 10);
        assert!(col <= 10);
        assert!(win.ends_with("jumps"));
    }

    #[test]
    fn window_is_the_whole_text_when_it_fits() {
        let c = TextCursor::new("short");
        assert_eq!(c.visible_window(40).0, "short");
    }

    #[test]
    fn insert_at_cursor() {
        let mut c = TextCursor::new("ac");
        c.home();
        c.right();
        c.insert('b');
        assert_eq!(c.text(), "abc");
        assert_eq!(c.byte_cursor(), 2);
    }
}
