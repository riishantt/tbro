//! Bidirectional reordering (UAX #9).
//!
//! Terminals are inconsistent about bidi: a few implement the UBA themselves, most emit
//! codepoints left to right in the order they receive them. Emitting logical order and
//! hoping is how Arabic and Hebrew pages end up unreadable, so this module runs the
//! reordering pass at render time and hands the terminal visual order.
//!
//! The reordering happens **per level run**, not per line, which is what lets styling and
//! link ids survive it: each run keeps the attributes of the logical text it came from.
//!
//! Terminals that do implement the UBA would double-apply it. `Settings::bidi_reorder`
//! turns this off for those; the default is on because it is right far more often.

use crate::width::display_width;
use crate::wrap::{LineSpan, WrappedLine};
use sem_core::{Direction, SafeText};
use unicode_bidi::{BidiInfo, Level};
use unicode_segmentation::UnicodeSegmentation;

/// Resolve `Direction::Auto` from the first strong character (UAX #9 rules P2–P3).
#[must_use]
pub fn resolve_direction(text: &str, declared: Direction) -> Direction {
    match declared {
        Direction::Ltr => Direction::Ltr,
        Direction::Rtl => Direction::Rtl,
        Direction::Auto => {
            for c in text.chars() {
                match unicode_bidi::bidi_class(c) {
                    unicode_bidi::BidiClass::L => return Direction::Ltr,
                    unicode_bidi::BidiClass::R | unicode_bidi::BidiClass::AL => {
                        return Direction::Rtl
                    }
                    _ => {}
                }
            }
            Direction::Ltr
        }
    }
}

/// True when the text contains any right-to-left character at all. Used to skip the
/// reordering pass entirely for the overwhelmingly common all-LTR case.
#[must_use]
pub fn contains_rtl(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(
            unicode_bidi::bidi_class(c),
            unicode_bidi::BidiClass::R | unicode_bidi::BidiClass::AL | unicode_bidi::BidiClass::AN
        )
    })
}

/// Reorder one laid-out line into visual order.
///
/// A no-op — returning the input unchanged — when the line contains no RTL characters,
/// which is the case for almost every line of almost every page.
#[must_use]
pub fn reorder_line(line: &WrappedLine, base: Direction) -> WrappedLine {
    let text: String = line.spans.iter().map(|s| s.text.as_str()).collect();
    if text.is_empty() || (!contains_rtl(&text) && base != Direction::Rtl) {
        return line.clone();
    }

    let base_level = match base {
        Direction::Rtl => Some(Level::rtl()),
        Direction::Ltr => Some(Level::ltr()),
        Direction::Auto => None,
    };
    let info = BidiInfo::new(&text, base_level);
    let Some(para) = info.paragraphs.first() else {
        return line.clone();
    };
    let (levels, runs) = info.visual_runs(para, para.range.clone());

    // Byte-range -> attribute lookup over the logical text.
    let mut bounds: Vec<(usize, &LineSpan)> = Vec::with_capacity(line.spans.len());
    let mut acc = 0usize;
    for sp in &line.spans {
        acc += sp.text.byte_len();
        bounds.push((acc, sp));
    }
    let attr_at = |byte: usize| -> &LineSpan {
        for (end, sp) in &bounds {
            if byte < *end {
                return sp;
            }
        }
        bounds.last().map_or(&line.spans[0], |(_, sp)| *sp)
    };

    let mut out: Vec<LineSpan> = Vec::new();
    for run in runs {
        if run.start >= text.len() {
            continue;
        }
        let rtl = levels.get(run.start).is_some_and(Level::is_rtl);
        let run_text = &text[run.clone()];

        // Split the run wherever the source styling changes, so a bold word inside an
        // Arabic sentence stays bold after reordering.
        let mut pieces: Vec<(usize, usize)> = Vec::new();
        let mut piece_start = run.start;
        let mut cur = std::ptr::from_ref::<LineSpan>(attr_at(run.start));
        for (gi, g) in run_text.grapheme_indices(true) {
            let abs = run.start + gi;
            let a = std::ptr::from_ref::<LineSpan>(attr_at(abs));
            if !std::ptr::eq(a, cur) {
                pieces.push((piece_start, abs));
                piece_start = abs;
                cur = a;
            }
            let _ = g;
        }
        pieces.push((piece_start, run.end));

        // Within an RTL run the pieces themselves appear right-to-left.
        if rtl {
            pieces.reverse();
        }
        for (s, e) in pieces {
            if s >= e {
                continue;
            }
            let src = attr_at(s);
            let piece = &text[s..e];
            let rendered = if rtl {
                reverse_graphemes_mirrored(piece)
            } else {
                piece.to_string()
            };
            out.push(LineSpan {
                text: SafeText::sanitize(rendered),
                style: src.style,
                link: src.link,
            });
        }
    }

    let width: usize = out.iter().map(|s| display_width(s.text.as_str())).sum();
    WrappedLine {
        spans: out,
        indent: line.indent,
        width: width + line.indent,
    }
}

/// Reverse grapheme clusters and mirror paired punctuation.
///
/// Clusters, not chars: reversing an Arabic string codepoint-by-codepoint detaches
/// combining marks from their bases.
fn reverse_graphemes_mirrored(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for g in s.graphemes(true).rev() {
        if g.chars().count() == 1 {
            let c = g.chars().next().unwrap_or(' ');
            out.push(mirror(c));
        } else {
            out.push_str(g);
        }
    }
    out
}

/// The common half of the `Bidi_Mirrored` set. Brackets read backwards otherwise.
const fn mirror(c: char) -> char {
    match c {
        '(' => ')',
        ')' => '(',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        '<' => '>',
        '>' => '<',
        '\u{2039}' => '\u{203a}',
        '\u{203a}' => '\u{2039}',
        '\u{00ab}' => '\u{00bb}',
        '\u{00bb}' => '\u{00ab}',
        other => other,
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
    use crate::wrap::{wrap_spans, WrapOptions};
    use sem_core::Span;

    fn line(text: &str) -> WrappedLine {
        wrap_spans(&[Span::text(text)], WrapOptions::new(200)).remove(0)
    }

    #[test]
    fn ltr_text_is_untouched() {
        let l = line("hello world");
        let r = reorder_line(&l, Direction::Ltr);
        assert_eq!(r.plain_text(), "hello world");
    }

    #[test]
    fn arabic_is_reversed_for_visual_order() {
        let src = "مرحبا";
        let r = reorder_line(&line(src), Direction::Rtl);
        let visual = r.plain_text();
        assert_ne!(visual, src, "RTL text must be reordered");
        // Same characters, opposite order.
        let mut a: Vec<char> = src.chars().collect();
        let mut b: Vec<char> = visual.chars().collect();
        a.sort_unstable();
        b.sort_unstable();
        assert_eq!(a, b);
    }

    #[test]
    fn latin_inside_rtl_keeps_its_own_direction() {
        // A Latin run embedded in Arabic must not be reversed.
        let src = "قال Rust مرحبا";
        let visual = reorder_line(&line(src), Direction::Rtl).plain_text();
        assert!(
            visual.contains("Rust"),
            "embedded LTR run got reversed: {visual:?}"
        );
    }

    #[test]
    fn numbers_inside_rtl_are_not_reversed() {
        let visual = reorder_line(&line("سنة 2024 كانت"), Direction::Rtl).plain_text();
        assert!(visual.contains("2024"), "digits got reversed: {visual:?}");
    }

    #[test]
    fn brackets_are_mirrored() {
        let visual = reorder_line(&line("(مرحبا)"), Direction::Rtl).plain_text();
        assert!(visual.starts_with('(') && visual.ends_with(')'));
    }

    #[test]
    fn styles_survive_reordering() {
        let bold = sem_core::Style {
            bold: true,
            ..sem_core::Style::plain()
        };
        let spans = vec![
            Span::text("مرحبا "),
            Span::styled(SafeText::sanitize("Rust"), bold),
            Span::text(" بالعالم"),
        ];
        let l = wrap_spans(&spans, WrapOptions::new(200)).remove(0);
        let r = reorder_line(&l, Direction::Rtl);
        let bold_text: String = r
            .spans
            .iter()
            .filter(|s| s.style.bold)
            .map(|s| s.text.to_string())
            .collect();
        assert_eq!(bold_text, "Rust");
    }

    #[test]
    fn auto_direction_resolves_from_first_strong_char() {
        assert_eq!(
            resolve_direction("hello مرحبا", Direction::Auto),
            Direction::Ltr
        );
        assert_eq!(
            resolve_direction("مرحبا hello", Direction::Auto),
            Direction::Rtl
        );
        assert_eq!(
            resolve_direction("123 مرحبا", Direction::Auto),
            Direction::Rtl
        );
        assert_eq!(resolve_direction("", Direction::Auto), Direction::Ltr);
    }

    #[test]
    fn width_is_preserved_by_reordering() {
        let l = line("مرحبا Rust بالعالم");
        let r = reorder_line(&l, Direction::Rtl);
        assert_eq!(l.width, r.width);
    }

    #[test]
    fn hebrew_reorders() {
        let src = "שלום עולם";
        let visual = reorder_line(&line(src), Direction::Rtl).plain_text();
        assert_ne!(visual, src);
    }
}
