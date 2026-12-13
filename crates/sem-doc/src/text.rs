//! Plain text → [`sem_core::Document`] (§7.3).
//!
//! Paragraphs split on blank lines, URLs are auto-linked, and runs of indented or
//! box-drawn lines are kept as preformatted blocks so that `README`s, RFCs, and log
//! output survive intact rather than being reflowed into mush.

use sem_core::{
    Document, IdGen, LinkIndex, LinkRef, LinkRole, Node, NodeKind, SafeText, SourceKind, Span,
};
use url::Url;

/// Parse plain text.
#[must_use]
pub fn parse_text(src: &str, base: Option<&Url>) -> Document {
    let mut ids = IdGen::new();
    let mut blocks: Vec<Node> = Vec::new();
    let mut links: Vec<LinkRef> = Vec::new();
    let mut sanitize = sem_core::SanitizeReport::default();

    for para in split_paragraphs(src) {
        match para {
            Block::Preformatted(text) => {
                let (safe, rep) = SafeText::sanitize_reported(&text);
                sanitize.merge(rep);
                if !safe.is_blank() {
                    blocks.push(Node::new(
                        ids.node(),
                        NodeKind::Code {
                            lang: None,
                            text: safe,
                        },
                    ));
                }
            }
            Block::Paragraph(text) => {
                let spans = autolink(&text, base, &mut ids, &mut links, &mut sanitize);
                if !spans.iter().all(Span::is_blank) {
                    blocks.push(Node::new(ids.node(), NodeKind::Paragraph { spans }));
                }
            }
        }
    }

    let root = Node::new(ids.node(), NodeKind::Article { children: blocks });

    let mut doc = Document::empty(SourceKind::PlainText);
    doc.url = base.cloned();
    doc.root = root;
    doc.links = LinkIndex::new(links);
    doc.title = first_line_title(src);
    doc.capabilities.sanitize = sanitize;
    if !sanitize.is_clean() {
        let detail = sanitize.describe().unwrap_or_default();
        doc.capabilities
            .note(sem_core::NoteCode::SanitizerRemoval, detail);
    }
    doc.capabilities.extraction_confidence = 0.9;
    doc
}

enum Block {
    Paragraph(String),
    Preformatted(String),
}

/// Split into paragraphs on blank lines, keeping indented runs preformatted.
fn split_paragraphs(src: &str) -> Vec<Block> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut current_pre = false;

    let flush = |out: &mut Vec<Block>, buf: &mut String, pre: bool| {
        if buf.trim().is_empty() {
            buf.clear();
            return;
        }
        let text = std::mem::take(buf);
        out.push(if pre {
            Block::Preformatted(text)
        } else {
            Block::Paragraph(text)
        });
    };

    for line in src.lines() {
        if line.trim().is_empty() {
            flush(&mut out, &mut current, current_pre);
            current_pre = false;
            continue;
        }
        // An indented line, or one made of box-drawing characters, is layout the author
        // meant to keep. Reflowing an ASCII table destroys its only meaning.
        let is_pre =
            line.starts_with("    ") || line.starts_with('\t') || looks_like_ascii_art(line);
        if current.is_empty() {
            current_pre = is_pre;
        } else if is_pre != current_pre {
            flush(&mut out, &mut current, current_pre);
            current_pre = is_pre;
        }
        if !current.is_empty() {
            current.push('\n');
        }
        current.push_str(line);
    }
    flush(&mut out, &mut current, current_pre);
    out
}

fn looks_like_ascii_art(line: &str) -> bool {
    let art = line
        .chars()
        .filter(|c| {
            matches!(c, '|' | '+' | '-' | '=' | '_') || ('\u{2500}'..='\u{257f}').contains(c)
        })
        .count();
    art >= 4 && art * 2 >= line.chars().filter(|c| !c.is_whitespace()).count()
}

/// The first non-blank line, if it reads like a title.
fn first_line_title(src: &str) -> SafeText {
    src.lines()
        .find(|l| !l.trim().is_empty())
        .filter(|l| l.trim().chars().count() <= 100)
        .map_or_else(SafeText::empty, |l| {
            SafeText::sanitize(l).collapse_whitespace()
        })
}

/// Split text into spans, turning bare URLs into links.
fn autolink(
    text: &str,
    base: Option<&Url>,
    ids: &mut IdGen,
    links: &mut Vec<LinkRef>,
    sanitize: &mut sem_core::SanitizeReport,
) -> Vec<Span> {
    let mut spans = Vec::new();
    let mut rest = text;

    while let Some(start) = find_url_start(rest) {
        let (before, from) = rest.split_at(start);
        if !before.is_empty() {
            let (safe, rep) = SafeText::sanitize_reported(before);
            sanitize.merge(rep);
            spans.push(Span::safe(safe));
        }
        let end = from.find(|c: char| c.is_whitespace()).unwrap_or(from.len());
        let raw = trim_url_punctuation(&from[..end]);
        rest = &from[raw.len()..];

        if let Some(url) = Url::parse(raw)
            .ok()
            .or_else(|| base.and_then(|b| b.join(raw).ok()))
        {
            let id = ids.link();
            let (safe, rep) = SafeText::sanitize_reported(raw);
            sanitize.merge(rep);
            let mut l = LinkRef::new(id, url, safe.clone());
            l.role = LinkRole::Content;
            l.score = 0.6;
            links.push(l);
            spans.push(Span::safe(safe).with_link(id));
        } else {
            let (safe, rep) = SafeText::sanitize_reported(raw);
            sanitize.merge(rep);
            spans.push(Span::safe(safe));
        }
    }

    if !rest.is_empty() {
        let (safe, rep) = SafeText::sanitize_reported(rest);
        sanitize.merge(rep);
        spans.push(Span::safe(safe));
    }
    spans
}

fn find_url_start(s: &str) -> Option<usize> {
    for prefix in ["https://", "http://"] {
        if let Some(i) = s.find(prefix) {
            // Must be at a word boundary, so `xhttps://` is not a link.
            let ok = i == 0
                || s[..i]
                    .chars()
                    .next_back()
                    .is_some_and(|c| !c.is_alphanumeric());
            if ok {
                return Some(i);
            }
        }
    }
    None
}

/// Trailing punctuation is sentence punctuation, not part of the URL.
fn trim_url_punctuation(s: &str) -> &str {
    let mut end = s.len();
    while end > 0 {
        let c = s[..end].chars().next_back().unwrap_or(' ');
        if matches!(
            c,
            '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']' | '}' | '"' | '\'' | '>'
        ) {
            end -= c.len_utf8();
        } else {
            break;
        }
    }
    &s[..end]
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

    fn txt(s: &str) -> Document {
        parse_text(s, Url::parse("https://files.test/notes.txt").ok().as_ref())
    }

    #[test]
    fn paragraphs_split_on_blank_lines() {
        let doc = txt("First paragraph\nsecond line.\n\nSecond paragraph.");
        let mut paras = 0;
        doc.root.walk(&mut |n| {
            if matches!(n.kind, NodeKind::Paragraph { .. }) {
                paras += 1;
            }
        });
        assert_eq!(paras, 2);
    }

    #[test]
    fn urls_are_autolinked() {
        let doc = txt("Visit https://example.test/page for details.");
        assert_eq!(doc.links.len(), 1);
        assert_eq!(doc.links.all()[0].url.as_str(), "https://example.test/page");
    }

    #[test]
    fn trailing_punctuation_is_not_part_of_the_url() {
        let doc = txt("See https://example.test/page.");
        assert_eq!(doc.links.all()[0].url.as_str(), "https://example.test/page");
        assert!(doc.plain_text().contains('.'));
    }

    #[test]
    fn multiple_urls_in_one_paragraph() {
        let doc = txt("One https://a.test/x and two http://b.test/y here.");
        assert_eq!(doc.links.len(), 2);
    }

    #[test]
    fn a_url_inside_a_word_is_not_a_link() {
        let doc = txt("notahttps://example.test thing");
        assert!(doc.links.is_empty());
    }

    #[test]
    fn indented_blocks_stay_preformatted() {
        let doc = txt("Intro paragraph.\n\n    fn main() {\n        println!();\n    }\n\nAfter.");
        let mut code = None;
        doc.root.walk(&mut |n| {
            if let NodeKind::Code { text, .. } = &n.kind {
                code = Some(text.to_string());
            }
        });
        let code = code.expect("indented block must stay preformatted");
        assert!(
            code.contains("        println!()"),
            "indentation must survive: {code:?}"
        );
    }

    #[test]
    fn ascii_tables_are_not_reflowed() {
        let doc = txt("Before.\n\n+-----+-----+\n| a   | b   |\n+-----+-----+\n\nAfter.");
        let mut is_pre = false;
        doc.root.walk(&mut |n| {
            if matches!(n.kind, NodeKind::Code { .. }) {
                is_pre = true;
            }
        });
        assert!(is_pre, "box-drawing layout must be preserved");
    }

    #[test]
    fn the_first_line_becomes_the_title() {
        let doc = txt("Release Notes\n\nSome body text.");
        assert_eq!(doc.title.as_str(), "Release Notes");
    }

    #[test]
    fn a_very_long_first_line_is_not_a_title() {
        let doc = txt(&format!("{}\n\nbody", "x".repeat(300)));
        assert!(doc.title.is_blank());
    }

    #[test]
    fn ansi_injection_is_neutralised() {
        let doc = txt("normal \u{1b}[31mred\u{1b}[0m and \u{202e}reversed");
        let text = doc.plain_text();
        assert!(!text.contains('\u{1b}'));
        assert!(!text.contains('\u{202e}'));
        assert!(!doc.capabilities.sanitize.is_clean());
    }

    #[test]
    fn empty_input_is_valid() {
        let doc = txt("");
        assert!(doc.plain_text().trim().is_empty());
        assert_eq!(doc.source, SourceKind::PlainText);
    }

    #[test]
    fn non_latin_text_survives() {
        let doc = txt("所有权规则\n\nRust 使用所有权来管理内存。");
        assert!(doc.plain_text().contains("管理内存"));
        assert_eq!(doc.title.as_str(), "所有权规则");
    }

    #[test]
    fn crlf_input_does_not_produce_stray_blocks() {
        let doc = txt("one\r\n\r\ntwo");
        let mut paras = 0;
        doc.root.walk(&mut |n| {
            if matches!(n.kind, NodeKind::Paragraph { .. }) {
                paras += 1;
            }
        });
        assert_eq!(paras, 2);
    }
}
