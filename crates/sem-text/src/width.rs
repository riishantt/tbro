//! Terminal cell width and grapheme-aware truncation.
//!
//! Everything here operates on grapheme clusters, never on `char` or byte offsets.
//! `"é"` can be two chars; `"👩‍💻"` is five chars and one glyph; a Devanagari syllable is
//! several codepoints. Slicing any of those by `char` produces mojibake, and slicing by
//! byte produces a panic.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Width of one grapheme cluster in terminal cells.
///
/// The cluster's width is the width of its widest base character: combining marks add
/// zero, and a ZWJ emoji sequence renders as one double-width glyph on terminals that
/// support it.
#[must_use]
pub fn grapheme_width(g: &str) -> usize {
    // A ZWJ sequence is a single presentation unit; terminals render it two cells wide.
    if g.contains('\u{200d}') {
        return 2;
    }
    let w = UnicodeWidthStr::width(g);
    // Some clusters (lone combining marks, variation selectors) measure zero. A zero-width
    // cluster still occupies a position in the text, but not a cell.
    w
}

/// Display width of a string in terminal cells.
#[must_use]
pub fn display_width(s: &str) -> usize {
    s.graphemes(true).map(grapheme_width).sum()
}

/// Width of a single character, treating controls as zero.
#[must_use]
pub fn char_width(c: char) -> usize {
    UnicodeWidthChar::width(c).unwrap_or(0)
}

/// Graphemes of `s` paired with their byte offsets.
pub fn graphemes(s: &str) -> impl Iterator<Item = (usize, &str)> {
    s.grapheme_indices(true)
}

#[must_use]
pub fn grapheme_count(s: &str) -> usize {
    s.graphemes(true).count()
}

/// Truncate to at most `max_width` cells, appending `ellipsis` if anything was cut.
///
/// Never splits a grapheme cluster, and never overshoots the budget — a double-width
/// character that would land half-outside is dropped rather than clipped.
#[must_use]
pub fn truncate_to_width(s: &str, max_width: usize, ellipsis: &str) -> String {
    if display_width(s) <= max_width {
        return s.to_string();
    }
    let ell_w = display_width(ellipsis);
    if max_width <= ell_w {
        // No room for content: emit as much of the ellipsis as fits.
        return take_width(ellipsis, max_width);
    }
    let budget = max_width - ell_w;
    let mut out = String::new();
    let mut w = 0;
    for g in s.graphemes(true) {
        let gw = grapheme_width(g);
        if w + gw > budget {
            break;
        }
        out.push_str(g);
        w += gw;
    }
    out.push_str(ellipsis);
    out
}

/// Take the longest prefix fitting in `max_width` cells.
#[must_use]
pub fn take_width(s: &str, max_width: usize) -> String {
    let mut out = String::new();
    let mut w = 0;
    for g in s.graphemes(true) {
        let gw = grapheme_width(g);
        if w + gw > max_width {
            break;
        }
        out.push_str(g);
        w += gw;
    }
    out
}

/// A window onto text too long to fit, offset by `step` columns.
///
/// Used for the selected row of a side panel: a link title or a form label that does not
/// fit is unreadable when it is simply cut off, and the reader has no way to find out what
/// it says. Scrolling the one row under the cursor shows the rest without moving anything
/// else on screen.
///
/// The text is followed by a gap and then repeats, so a long title reads round and round
/// rather than sliding away and leaving the row blank. `step` is clamped by the caller's
/// tick, not here — any value is valid and wraps.
#[must_use]
pub fn scroll_window(s: &str, width: usize, step: usize) -> String {
    /// A gap between the end and the repeat, so the two ends do not read as one word.
    const GAP: &str = "   ";

    if width == 0 {
        return String::new();
    }
    let total = display_width(s);
    if total <= width {
        return pad_to_width(s, width);
    }

    let cycle = total + display_width(GAP);
    let offset = step % cycle;

    // Build from graphemes, skipping `offset` columns and taking `width` of them. Working
    // in columns rather than characters is what keeps CJK and emoji from splitting.
    let doubled = format!("{s}{GAP}{s}{GAP}");
    let mut out = String::new();
    let mut skipped = 0usize;
    let mut taken = 0usize;
    for g in unicode_segmentation::UnicodeSegmentation::graphemes(doubled.as_str(), true) {
        let w = display_width(g);
        if skipped < offset {
            skipped += w;
            continue;
        }
        if taken + w > width {
            break;
        }
        out.push_str(g);
        taken += w;
    }
    pad_to_width(&out, width)
}

/// Pad on the right to exactly `width` cells, truncating if too long.
#[must_use]
pub fn pad_to_width(s: &str, width: usize) -> String {
    let w = display_width(s);
    if w >= width {
        return take_width(s, width);
    }
    let mut out = s.to_string();
    out.push_str(&" ".repeat(width - w));
    out
}

/// Byte offset of the grapheme boundary at or before `byte`.
#[must_use]
pub fn floor_boundary(s: &str, byte: usize) -> usize {
    if byte >= s.len() {
        return s.len();
    }
    let mut last = 0;
    for (i, _) in s.grapheme_indices(true) {
        if i > byte {
            return last;
        }
        last = i;
    }
    last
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
    fn text_that_fits_is_never_scrolled() {
        // The common case: only the row that overflows should ever move.
        assert_eq!(scroll_window("short", 10, 0), "short     ");
        assert_eq!(scroll_window("short", 10, 7), "short     ");
        assert_eq!(scroll_window("exactly-10", 10, 5), "exactly-10");
    }

    #[test]
    fn a_long_line_scrolls_and_comes_back_round() {
        let text = "A very long link title that will not fit";
        let width = 12;
        let first = scroll_window(text, width, 0);
        assert_eq!(first, "A very long ");
        assert_eq!(display_width(&first), width);

        // Advancing moves the window one column at a time.
        assert_eq!(scroll_window(text, width, 1), " very long l");
        assert_eq!(scroll_window(text, width, 2), "very long li");

        // And a full cycle returns to the start rather than running off the end.
        let cycle = display_width(text) + 3;
        assert_eq!(scroll_window(text, width, cycle), first);
        assert_eq!(scroll_window(text, width, cycle * 4), first);
    }

    #[test]
    fn every_window_is_exactly_the_requested_width() {
        // A row that changes width as it scrolls would make the whole panel jitter.
        let text = "Ünïcödé — a title with wide 日本語 characters and an emoji 👩‍💻 too";
        for step in 0..40 {
            assert_eq!(
                display_width(&scroll_window(text, 20, step)),
                20,
                "step {step}"
            );
        }
    }

    #[test]
    fn a_zero_width_window_is_empty_rather_than_a_panic() {
        assert_eq!(scroll_window("anything", 0, 3), "");
    }

    #[test]
    fn wide_characters_are_never_split_down_the_middle() {
        // Half of a double-width glyph is a broken cell, not a narrower glyph.
        let text = "日本語のとても長いタイトルです";
        for step in 0..20 {
            let out = scroll_window(text, 9, step);
            assert!(display_width(&out) == 9, "step {step}: {out:?}");
        }
    }

    #[test]
    fn cjk_is_double_width() {
        assert_eq!(display_width("中文"), 4);
        assert_eq!(display_width("abc"), 3);
        assert_eq!(display_width("中a"), 3);
    }

    #[test]
    fn combining_marks_are_zero_width() {
        // "e" + combining acute is one cell, not two.
        assert_eq!(display_width("e\u{301}"), 1);
    }

    #[test]
    fn devanagari_cluster_is_one_grapheme() {
        // "क्षि" — a conjunct with a vowel sign.
        let s = "क\u{94d}ष\u{93f}";
        assert_eq!(grapheme_count(s), 1);
    }

    #[test]
    fn zwj_emoji_is_one_glyph_two_cells() {
        let s = "👩\u{200d}💻";
        assert_eq!(grapheme_count(s), 1);
        assert_eq!(display_width(s), 2);
    }

    #[test]
    fn truncate_never_splits_a_grapheme() {
        let s = "中文字符";
        let t = truncate_to_width(s, 5, "…");
        // 5 cells minus 1 for the ellipsis leaves 4 = two CJK chars.
        assert_eq!(t, "中文…");
        assert!(display_width(&t) <= 5);
    }

    #[test]
    fn truncate_does_not_overshoot_on_double_width() {
        // Budget of 3 with a 1-cell ellipsis leaves 2: exactly one CJK char.
        assert_eq!(truncate_to_width("中文字", 3, "…"), "中…");
    }

    #[test]
    fn truncate_is_a_noop_when_it_fits() {
        assert_eq!(truncate_to_width("short", 10, "…"), "short");
    }

    #[test]
    fn arabic_width() {
        // Arabic is single-width per cluster in a terminal.
        assert_eq!(display_width("مرحبا"), 5);
    }

    #[test]
    fn pad_pads_and_clips() {
        assert_eq!(pad_to_width("ab", 5), "ab   ");
        assert_eq!(display_width(&pad_to_width("中文中", 5)), 4);
    }

    #[test]
    fn floor_boundary_lands_on_cluster_starts() {
        let s = "a中b";
        assert_eq!(floor_boundary(s, 0), 0);
        assert_eq!(floor_boundary(s, 2), 1); // mid-CJK byte snaps back
        assert_eq!(floor_boundary(s, 100), s.len());
    }
}
