//! Line breaking (UAX #14) over styled spans.
//!
//! Wrapping by `char` count breaks half the target site set immediately (§11). The rules
//! differ per script: Latin breaks at spaces and hyphens, CJK breaks between almost any
//! two characters, and Arabic breaks at spaces but its clusters are multi-codepoint.
//! `xi-unicode` implements the UAX #14 algorithm, which covers all of those with one
//! pass; this module drives it and slices the styled spans to match.

use crate::width::{display_width, grapheme_width};
use sem_core::{LinkId, SafeText, Span, Style};
use unicode_segmentation::UnicodeSegmentation;
use xi_unicode::LineBreakIterator;

/// One styled run inside a laid-out line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineSpan {
    pub text: SafeText,
    pub style: Style,
    pub link: Option<LinkId>,
}

impl LineSpan {
    #[must_use]
    pub fn width(&self) -> usize {
        display_width(self.text.as_str())
    }
}

/// One laid-out line, ready for the renderer.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WrappedLine {
    pub spans: Vec<LineSpan>,
    /// Cells of leading indent the renderer must emit before the spans.
    pub indent: usize,
    /// Total display width including the indent.
    pub width: usize,
}

impl WrappedLine {
    #[must_use]
    pub fn plain_text(&self) -> String {
        let mut s = " ".repeat(self.indent);
        for sp in &self.spans {
            s.push_str(sp.text.as_str());
        }
        s
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.spans.iter().all(|s| s.text.is_empty())
    }
}

/// How to wrap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WrapOptions {
    /// Total available width in cells, including indents.
    pub width: usize,
    /// Indent applied to the first line — used for list markers and quotes.
    pub first_indent: usize,
    /// Indent applied to every subsequent line, so wrapped list items align under their
    /// text rather than under their bullet.
    pub hanging_indent: usize,
}

impl WrapOptions {
    #[must_use]
    pub const fn new(width: usize) -> Self {
        Self {
            width,
            first_indent: 0,
            hanging_indent: 0,
        }
    }

    #[must_use]
    pub const fn indented(width: usize, first: usize, hanging: usize) -> Self {
        Self {
            width,
            first_indent: first,
            hanging_indent: hanging,
        }
    }
}

/// Flattened text plus a map back to the styling of each byte range.
struct Flattened {
    text: String,
    /// `(end_byte_exclusive, style, link)`, sorted ascending by end.
    attrs: Vec<(usize, Style, Option<LinkId>)>,
}

impl Flattened {
    fn new(spans: &[Span]) -> Self {
        let mut text = String::new();
        let mut attrs = Vec::with_capacity(spans.len());
        for sp in spans {
            text.push_str(sp.text.as_str());
            attrs.push((text.len(), sp.style, sp.link));
        }
        Self { text, attrs }
    }

    /// Slice `range` into `LineSpan`s, splitting wherever the styling changes.
    fn slice(&self, start: usize, end: usize) -> Vec<LineSpan> {
        let mut out: Vec<LineSpan> = Vec::new();
        let mut pos = start;
        let mut attr_start = 0usize;
        for (attr_end, style, link) in &self.attrs {
            let seg_start = pos.max(attr_start);
            let seg_end = end.min(*attr_end);
            if seg_start < seg_end {
                let piece = &self.text[seg_start..seg_end];
                // Merge with the previous run when the styling is identical, so a
                // paragraph of uniform text produces one span rather than dozens.
                if let Some(last) = out.last_mut() {
                    if last.style == *style && last.link == *link {
                        last.text = last.text.concat(&SafeText::sanitize(piece));
                        pos = seg_end;
                        attr_start = *attr_end;
                        continue;
                    }
                }
                out.push(LineSpan {
                    text: SafeText::sanitize(piece),
                    style: *style,
                    link: *link,
                });
                pos = seg_end;
            }
            attr_start = *attr_end;
            if attr_start >= end {
                break;
            }
        }
        out
    }
}

/// Wrap styled spans to `opts.width`.
///
/// Returns an empty vec for blank input: a paragraph with nothing in it should occupy no
/// lines, and the renderer adds spacing between blocks itself.
#[must_use]
pub fn wrap_spans(spans: &[Span], opts: WrapOptions) -> Vec<WrappedLine> {
    let flat = Flattened::new(spans);
    if flat.text.trim().is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for para_range in split_hard_lines(&flat.text) {
        wrap_range(&flat, para_range.0, para_range.1, opts, &mut out);
    }
    out
}

/// Convenience wrapper for plain strings.
#[must_use]
pub fn wrap_str(text: &str, width: usize) -> Vec<String> {
    let spans = vec![Span::text(text)];
    wrap_spans(&spans, WrapOptions::new(width))
        .iter()
        .map(WrappedLine::plain_text)
        .collect()
}

/// Split on explicit newlines, which are mandatory breaks the wrapper must honour.
fn split_hard_lines(text: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, b) in text.bytes().enumerate() {
        if b == b'\n' {
            out.push((start, i));
            start = i + 1;
        }
    }
    out.push((start, text.len()));
    out
}

fn wrap_range(
    flat: &Flattened,
    start: usize,
    end: usize,
    opts: WrapOptions,
    out: &mut Vec<WrappedLine>,
) {
    let slice = &flat.text[start..end];
    if slice.is_empty() {
        out.push(WrappedLine {
            spans: Vec::new(),
            indent: 0,
            width: 0,
        });
        return;
    }

    // Break opportunities from UAX #14, as byte offsets relative to `slice`.
    let mut breaks: Vec<usize> = LineBreakIterator::new(slice)
        .map(|(pos, _hard)| pos)
        .collect();
    if breaks.last() != Some(&slice.len()) {
        breaks.push(slice.len());
    }

    let mut line_start = 0usize; // relative to `slice`
    let mut line_end = 0usize;
    let mut line_w = 0usize;
    let mut seg_start = 0usize;
    let mut first = true;

    let avail = |first: bool| -> usize {
        let indent = if first {
            opts.first_indent
        } else {
            opts.hanging_indent
        };
        opts.width.saturating_sub(indent).max(1)
    };

    let flush =
        |line_start: usize, line_end: usize, first: &mut bool, out: &mut Vec<WrappedLine>| {
            let trimmed_end = trim_end_index(&flat.text[start + line_start..start + line_end])
                + start
                + line_start;
            let indent = if *first {
                opts.first_indent
            } else {
                opts.hanging_indent
            };
            let spans = flat.slice(start + line_start, trimmed_end);
            let w: usize = spans.iter().map(LineSpan::width).sum();
            out.push(WrappedLine {
                spans,
                indent,
                width: w + indent,
            });
            *first = false;
        };

    for &brk in &breaks {
        let seg = &slice[seg_start..brk];
        let seg_w_trimmed = display_width(seg.trim_end());
        let seg_w_full = display_width(seg);

        // Does this segment still fit on the current line?
        if line_w + seg_w_trimmed > avail(first) && line_end > line_start {
            flush(line_start, line_end, &mut first, out);
            // Leading whitespace at the start of a continuation line is dropped, so the
            // new line begins after it. `line_end` is always assigned before it is read
            // again — either by the overlong-run branch below or from the break position.
            line_start = seg_start + leading_space_len(seg);
            line_w = 0;
        }

        // A single unbreakable run wider than the line — a long URL, a CJK run with no
        // opportunities, a hash. Split it at grapheme boundaries so it stays readable
        // rather than overflowing the pane.
        if line_w == 0 && seg_w_trimmed > avail(first) {
            let mut pos = line_start;
            let seg_abs_end = brk;
            while pos < seg_abs_end {
                let budget = avail(first);
                let mut w = 0usize;
                let mut take_end = pos;
                for (gi, g) in slice[pos..seg_abs_end].grapheme_indices(true) {
                    let gw = grapheme_width(g);
                    if w + gw > budget && take_end > pos {
                        break;
                    }
                    w += gw;
                    take_end = pos + gi + g.len();
                    if w >= budget {
                        break;
                    }
                }
                if take_end == pos {
                    take_end = (pos + 1).min(seg_abs_end);
                }
                flush(pos, take_end, &mut first, out);
                pos = take_end;
            }
            line_start = seg_abs_end;
            line_end = seg_abs_end;
            line_w = 0;
            seg_start = brk;
            continue;
        }

        line_end = brk;
        line_w += seg_w_full;
        seg_start = brk;
    }

    if line_end > line_start || out.is_empty() {
        flush(line_start, line_end.max(line_start), &mut first, out);
    }
}

fn trim_end_index(s: &str) -> usize {
    s.trim_end().len()
}

fn leading_space_len(s: &str) -> usize {
    s.len() - s.trim_start().len()
}

/// Lay out preformatted text: split on newlines and do **not** wrap.
///
/// Code and `<pre>` lose their meaning when reflowed, so the renderer scrolls them
/// horizontally instead (§10.2).
#[must_use]
pub fn preformatted_lines(text: &str) -> Vec<WrappedLine> {
    text.split('\n')
        .map(|line| {
            let st = SafeText::sanitize(line);
            let w = display_width(st.as_str());
            WrappedLine {
                spans: vec![LineSpan {
                    text: st,
                    style: Style {
                        code: true,
                        ..Style::plain()
                    },
                    link: None,
                }],
                indent: 0,
                width: w,
            }
        })
        .collect()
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

    fn plain(lines: &[WrappedLine]) -> Vec<String> {
        lines.iter().map(WrappedLine::plain_text).collect()
    }

    #[test]
    fn wraps_latin_at_spaces() {
        let out = wrap_str("the quick brown fox jumps over the lazy dog", 12);
        for l in &out {
            assert!(display_width(l) <= 12, "line too wide: {l:?}");
        }
        assert_eq!(out[0], "the quick");
        assert!(out.len() > 3);
    }

    #[test]
    fn wraps_cjk_between_characters() {
        // No spaces at all: UAX #14 must still find break opportunities.
        let text = "这是一个关于所有权的段落它没有空格";
        let out = wrap_str(text, 10);
        assert!(out.len() > 1, "CJK must wrap without spaces");
        for l in &out {
            assert!(
                display_width(l) <= 10,
                "{l:?} is {} cells",
                display_width(l)
            );
        }
        // Nothing lost.
        assert_eq!(out.join(""), text);
    }

    #[test]
    fn wraps_devanagari() {
        let text = "रस्ट एक प्रणाली प्रोग्रामिंग भाषा है जो सुरक्षा पर केंद्रित है";
        let out = wrap_str(text, 20);
        assert!(out.len() > 1);
        for l in &out {
            assert!(display_width(l) <= 20);
        }
    }

    #[test]
    fn wraps_arabic() {
        let text = "لغة رست هي لغة برمجة أنظمة تركز على السلامة والأداء";
        let out = wrap_str(text, 18);
        assert!(out.len() > 1);
        for l in &out {
            assert!(display_width(l) <= 18);
        }
    }

    #[test]
    fn breaks_an_unbreakable_run_rather_than_overflowing() {
        let url = "https://example.test/a/very/long/path/that/never/breaks/anywhere/at/all";
        let out = wrap_str(url, 20);
        assert!(out.len() > 2);
        for l in &out {
            assert!(display_width(l) <= 20, "{l:?}");
        }
        assert_eq!(out.join(""), url);
    }

    #[test]
    fn honours_explicit_newlines() {
        let out = wrap_str("alpha\nbeta", 40);
        assert_eq!(out, ["alpha", "beta"]);
    }

    #[test]
    fn hanging_indent_aligns_continuations() {
        let spans = vec![Span::text("one two three four five six seven eight")];
        let out = wrap_spans(&spans, WrapOptions::indented(20, 0, 4));
        assert_eq!(out[0].indent, 0);
        assert_eq!(out[1].indent, 4);
        for l in &out {
            assert!(l.width <= 20, "{:?} is {} cells", l.plain_text(), l.width);
        }
    }

    #[test]
    fn styles_survive_wrapping() {
        let bold = Style {
            bold: true,
            ..Style::plain()
        };
        let spans = vec![
            Span::text("plain text here and "),
            Span::styled(SafeText::sanitize("bold text there"), bold),
        ];
        let out = wrap_spans(&spans, WrapOptions::new(15));
        let any_bold = out.iter().flat_map(|l| &l.spans).any(|s| s.style.bold);
        let any_plain = out.iter().flat_map(|l| &l.spans).any(|s| !s.style.bold);
        assert!(any_bold && any_plain);
        // And no text is lost.
        assert_eq!(
            plain(&out)
                .join(" ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
            "plain text here and bold text there"
        );
    }

    #[test]
    fn links_survive_wrapping() {
        let spans = vec![
            Span::text("see "),
            Span::text("the documentation page").with_link(LinkId(7)),
            Span::text(" for more"),
        ];
        let out = wrap_spans(&spans, WrapOptions::new(12));
        assert!(out
            .iter()
            .flat_map(|l| &l.spans)
            .any(|s| s.link == Some(LinkId(7))));
    }

    #[test]
    fn adjacent_identical_styles_are_merged() {
        let spans = vec![Span::text("aaa "), Span::text("bbb"), Span::text(" ccc")];
        let out = wrap_spans(&spans, WrapOptions::new(80));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].spans.len(), 1, "uniform text should be one span");
    }

    #[test]
    fn blank_input_produces_no_lines() {
        assert!(wrap_spans(&[], WrapOptions::new(40)).is_empty());
        assert!(wrap_spans(&[Span::text("   ")], WrapOptions::new(40)).is_empty());
    }

    #[test]
    fn width_one_terminal_does_not_hang() {
        let out = wrap_str("hello world", 1);
        assert!(!out.is_empty());
        assert!(out.len() < 100);
    }

    #[test]
    fn preformatted_is_not_reflowed() {
        let out = preformatted_lines("fn main() {\n    println!(\"a very long line indeed\");\n}");
        assert_eq!(out.len(), 3);
        assert!(out[1].plain_text().starts_with("    println!"));
    }

    #[test]
    fn mixed_cjk_and_latin_stays_within_budget() {
        let text = "Rust 是一门系统编程语言 focused on safety 和性能表现";
        for w in [10, 20, 33, 47] {
            for l in wrap_str(text, w) {
                assert!(display_width(&l) <= w, "width {w}: {l:?}");
            }
        }
    }
}
