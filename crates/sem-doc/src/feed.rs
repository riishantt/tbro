//! RSS / Atom / JSON Feed → [`sem_core::Document`] (§7.3).
//!
//! Feeds serve this project's mission better than almost any other feature: full text, no
//! ads, no JavaScript, no engagement engineering. A feed becomes a `Listing` document
//! whose entries are openable, and HTML pages that declare a feed offer `gr` to switch to
//! it.

use feed_rs::parser;
use sem_core::{
    Document, IdGen, Inference, InferenceSource, LinkIndex, LinkRef, LinkRole, Node, NodeKind,
    PagePattern, SafeText, SanitizeReport, SourceKind, Span, Style,
};
use url::Url;

/// Parse a feed from raw bytes.
///
/// Returns `None` when the bytes are not a feed at all, so the caller can fall back to
/// another adapter rather than showing an empty page.
#[must_use]
pub fn parse_feed(bytes: &[u8], base: Option<&Url>) -> Option<Document> {
    let feed = parser::parse(bytes).ok()?;

    let mut ids = IdGen::new();
    let mut blocks: Vec<Node> = Vec::new();
    let mut links: Vec<LinkRef> = Vec::new();
    let mut sanitize = SanitizeReport::default();

    let safe = |s: &str, sanitize: &mut SanitizeReport| -> SafeText {
        let (t, rep) = SafeText::sanitize_reported(s);
        sanitize.merge(rep);
        t.collapse_whitespace()
    };

    let feed_title = feed
        .title
        .as_ref()
        .map_or_else(SafeText::empty, |t| safe(&t.content, &mut sanitize));

    // Feed-level description, when there is one.
    if let Some(desc) = &feed.description {
        let text = safe(&strip_html(&desc.content), &mut sanitize);
        if !text.is_blank() {
            blocks.push(Node::new(
                ids.node(),
                NodeKind::Paragraph {
                    spans: vec![Span::styled(
                        text,
                        Style {
                            italic: true,
                            ..Style::plain()
                        },
                    )],
                },
            ));
            blocks.push(Node::new(ids.node(), NodeKind::Divider));
        }
    }

    for entry in &feed.entries {
        let title_text = entry.title.as_ref().map_or_else(
            || SafeText::sanitize("(untitled entry)"),
            |t| safe(&t.content, &mut sanitize),
        );

        // The entry's own link, resolved and recorded so `Enter` opens it.
        let entry_url = entry
            .links
            .iter()
            .find(|l| l.rel.as_deref().is_none_or(|r| r == "alternate"))
            .or_else(|| entry.links.first())
            .and_then(|l| resolve(base, &l.href));

        let link_id = entry_url.as_ref().map(|u| {
            let id = ids.link();
            let mut l = LinkRef::new(id, u.clone(), title_text.clone());
            l.role = LinkRole::Content;
            l.score = 0.8;
            links.push(l);
            id
        });

        // Title as a heading, so the outline and `Listing` rendering both work.
        let mut title_span = Span::styled(
            title_text,
            Style {
                bold: true,
                ..Style::plain()
            },
        );
        title_span.link = link_id;
        blocks.push(Node::new(
            ids.node(),
            NodeKind::Heading {
                level: 2,
                spans: vec![title_span],
            },
        ));

        // Byline and date on one meta line.
        let mut meta: Vec<String> = Vec::new();
        let authors: Vec<String> = entry
            .authors
            .iter()
            .map(|a| a.name.clone())
            .filter(|n| !n.trim().is_empty())
            .collect();
        if !authors.is_empty() {
            meta.push(authors.join(", "));
        }
        if let Some(published) = entry.published.or(entry.updated) {
            meta.push(published.format("%Y-%m-%d").to_string());
        }
        if !meta.is_empty() {
            let text = safe(&meta.join(" · "), &mut sanitize);
            blocks.push(Node::new(
                ids.node(),
                NodeKind::Paragraph {
                    spans: vec![Span::styled(
                        text,
                        Style {
                            italic: true,
                            ..Style::plain()
                        },
                    )],
                },
            ));
        }

        // Content, preferring the full body over the summary — the whole point of reading
        // a feed instead of the site.
        let body = entry
            .content
            .as_ref()
            .and_then(|c| c.body.clone())
            .or_else(|| entry.summary.as_ref().map(|s| s.content.clone()))
            .unwrap_or_default();
        for para in strip_html(&body).split("\n\n") {
            let text = safe(para, &mut sanitize);
            if !text.is_blank() {
                blocks.push(Node::new(
                    ids.node(),
                    NodeKind::Paragraph {
                        spans: vec![Span::safe(text)],
                    },
                ));
            }
        }

        // A media enclosure — a podcast episode, say — is described, never played.
        for m in &entry.media {
            for content in &m.content {
                if let Some(u) = content.url.as_ref().and_then(|u| resolve(base, u.as_str())) {
                    let title = safe(
                        m.title.as_ref().map_or("enclosure", |t| t.content.as_str()),
                        &mut sanitize,
                    );
                    let kind =
                        content
                            .content_type
                            .as_ref()
                            .map_or(sem_core::MediaKind::Embed, |t| {
                                let ty = t.to_string().to_ascii_lowercase();
                                if ty.starts_with("audio/") {
                                    sem_core::MediaKind::Audio
                                } else if ty.starts_with("video/") {
                                    sem_core::MediaKind::Video
                                } else {
                                    sem_core::MediaKind::Embed
                                }
                            });
                    blocks.push(Node::new(
                        ids.node(),
                        NodeKind::Media {
                            kind,
                            src: Some(u),
                            poster: None,
                            title,
                            duration: content.duration.map(|d| d.as_secs() as u32),
                        },
                    ));
                }
            }
        }

        blocks.push(Node::new(ids.node(), NodeKind::Divider));
    }

    // A trailing divider adds nothing.
    if matches!(blocks.last().map(|b| &b.kind), Some(NodeKind::Divider)) {
        blocks.pop();
    }

    let root = Node::new(ids.node(), NodeKind::Article { children: blocks });

    let mut doc = Document::empty(SourceKind::Feed);
    doc.url = base.cloned();
    doc.title = feed_title;
    doc.root = root;
    doc.links = LinkIndex::new(links);
    // A feed *is* a listing; the classifier is not needed to work that out, and saying so
    // here is more honest than re-deriving it from structure we already know.
    doc.pattern = PagePattern::Feed;
    doc.byline = feed
        .authors
        .first()
        .map(|a| SafeText::sanitize(&a.name).collapse_whitespace());
    doc.published = feed.updated.map(|d| SafeText::sanitize(d.to_rfc3339()));
    doc.feed_url = base.cloned();
    doc.capabilities.sanitize = sanitize;
    if !sanitize.is_clean() {
        let detail = sanitize.describe().unwrap_or_default();
        doc.capabilities
            .note(sem_core::NoteCode::SanitizerRemoval, detail);
    }
    doc.capabilities.extraction_confidence = 0.95;
    doc.derive_outline();
    Some(doc)
}

/// The number of entries in a feed, for the status line.
#[must_use]
pub fn entry_count(doc: &Document) -> usize {
    let mut n = 0;
    doc.root.walk(&mut |node| {
        if matches!(node.kind, NodeKind::Heading { level: 2, .. }) {
            n += 1;
        }
    });
    n
}

/// Inference recording that a feed was recognised, for the confidence display.
#[must_use]
pub fn feed_inference() -> Inference<PagePattern> {
    Inference::with_confidence(PagePattern::Feed, InferenceSource::Microdata, 0.99)
}

fn resolve(base: Option<&Url>, href: &str) -> Option<Url> {
    let href = href.trim();
    if href.is_empty() {
        return None;
    }
    Url::parse(href)
        .ok()
        .or_else(|| base.and_then(|b| b.join(href).ok()))
}

/// Feed bodies are usually escaped HTML. Rather than run a second, divergent HTML path,
/// tags are stripped, entities decoded, and block boundaries turned into blank lines.
#[must_use]
pub fn strip_html(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut chars = html.chars().peekable();
    let mut tag = String::new();

    while let Some(c) = chars.next() {
        match c {
            '<' => {
                tag.clear();
                for t in chars.by_ref() {
                    if t == '>' {
                        break;
                    }
                    if tag.len() < 32 {
                        tag.push(t);
                    }
                }
                let name: String = tag
                    .trim_start_matches('/')
                    .chars()
                    .take_while(char::is_ascii_alphanumeric)
                    .collect::<String>()
                    .to_ascii_lowercase();
                match name.as_str() {
                    "p" | "div" | "br" | "li" | "tr" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
                    | "blockquote" | "pre" => out.push_str("\n\n"),
                    _ => {}
                }
            }
            '&' => {
                let mut entity = String::new();
                while let Some(&e) = chars.peek() {
                    if e == ';' {
                        chars.next();
                        break;
                    }
                    if entity.len() > 12 || e.is_whitespace() {
                        break;
                    }
                    entity.push(e);
                    chars.next();
                }
                out.push_str(&decode_entity(&entity));
            }
            _ => out.push(c),
        }
    }

    // Collapse the runs of blank lines the tag stripping produced.
    let mut cleaned = String::with_capacity(out.len());
    let mut blank_run = 0;
    for line in out.lines() {
        if line.trim().is_empty() {
            blank_run += 1;
            if blank_run <= 1 {
                cleaned.push('\n');
            }
        } else {
            blank_run = 0;
            cleaned.push_str(line.trim());
            cleaned.push('\n');
        }
    }
    cleaned.trim().replace("\n\n\n", "\n\n")
}

fn decode_entity(name: &str) -> String {
    match name {
        "amp" => "&".into(),
        "lt" => "<".into(),
        "gt" => ">".into(),
        "quot" => "\"".into(),
        "apos" | "#39" => "'".into(),
        "nbsp" | "#160" => " ".into(),
        "hellip" => "…".into(),
        "mdash" => "—".into(),
        "ndash" => "–".into(),
        "rsquo" => "’".into(),
        "lsquo" => "‘".into(),
        "ldquo" => "“".into(),
        "rdquo" => "”".into(),
        other => {
            if let Some(hex) = other
                .strip_prefix("#x")
                .or_else(|| other.strip_prefix("#X"))
            {
                u32::from_str_radix(hex, 16)
                    .ok()
                    .and_then(char::from_u32)
                    .map_or_else(|| format!("&{other};"), |c| c.to_string())
            } else if let Some(dec) = other.strip_prefix('#') {
                dec.parse::<u32>()
                    .ok()
                    .and_then(char::from_u32)
                    .map_or_else(|| format!("&{other};"), |c| c.to_string())
            } else {
                format!("&{other};")
            }
        }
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

    const RSS: &str = r#"<?xml version="1.0"?>
<rss version="2.0"><channel>
  <title>Example Blog</title>
  <link>https://blog.test/</link>
  <description>Notes on systems programming.</description>
  <item>
    <title>Ownership in Rust</title>
    <link>https://blog.test/ownership</link>
    <pubDate>Mon, 04 Mar 2024 10:00:00 GMT</pubDate>
    <author>ada@blog.test (Ada Lovelace)</author>
    <description>&lt;p&gt;Rust uses ownership.&lt;/p&gt;&lt;p&gt;It has three rules.&lt;/p&gt;</description>
  </item>
  <item>
    <title>Borrowing</title>
    <link>https://blog.test/borrowing</link>
    <description>A shorter note.</description>
  </item>
</channel></rss>"#;

    const ATOM: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <title>Atom Example</title>
  <updated>2024-03-04T10:00:00Z</updated>
  <entry>
    <title>First entry</title>
    <link href="/entry/1"/>
    <updated>2024-03-04T10:00:00Z</updated>
    <content type="html">&lt;p&gt;Full text here.&lt;/p&gt;</content>
  </entry>
</feed>"#;

    fn base() -> Url {
        Url::parse("https://blog.test/feed.xml").unwrap()
    }

    #[test]
    fn parses_rss_into_a_feed_document() {
        let doc = parse_feed(RSS.as_bytes(), Some(&base())).unwrap();
        assert_eq!(doc.title.as_str(), "Example Blog");
        assert_eq!(doc.pattern, PagePattern::Feed);
        assert_eq!(doc.source, SourceKind::Feed);
        assert_eq!(entry_count(&doc), 2);
    }

    #[test]
    fn entries_carry_openable_links() {
        let doc = parse_feed(RSS.as_bytes(), Some(&base())).unwrap();
        let urls: Vec<&str> = doc.links.all().iter().map(|l| l.url.as_str()).collect();
        assert!(urls.contains(&"https://blog.test/ownership"));
        assert!(urls.contains(&"https://blog.test/borrowing"));
    }

    #[test]
    fn full_text_is_preferred_and_html_is_stripped() {
        let doc = parse_feed(RSS.as_bytes(), Some(&base())).unwrap();
        let text = doc.plain_text();
        assert!(text.contains("Rust uses ownership"));
        assert!(text.contains("three rules"));
        assert!(!text.contains("<p>"));
        assert!(!text.contains("&lt;"));
    }

    #[test]
    fn author_and_date_appear_as_metadata() {
        let doc = parse_feed(RSS.as_bytes(), Some(&base())).unwrap();
        let text = doc.plain_text();
        assert!(text.contains("2024-03-04"), "date missing from: {text}");
    }

    #[test]
    fn parses_atom_and_resolves_relative_links() {
        let doc = parse_feed(ATOM.as_bytes(), Some(&base())).unwrap();
        assert_eq!(doc.title.as_str(), "Atom Example");
        assert_eq!(doc.links.all()[0].url.as_str(), "https://blog.test/entry/1");
        assert!(doc.plain_text().contains("Full text here"));
    }

    #[test]
    fn reading_order_is_title_then_meta_then_body() {
        let doc = parse_feed(RSS.as_bytes(), Some(&base())).unwrap();
        let text = doc.plain_text();
        let title = text.find("Ownership in Rust").unwrap();
        let body = text.find("Rust uses ownership").unwrap();
        let next = text.find("Borrowing").unwrap();
        assert!(title < body && body < next);
    }

    #[test]
    fn non_feed_input_returns_none() {
        assert!(parse_feed(b"<html><body>not a feed</body></html>", None).is_none());
        assert!(parse_feed(b"", None).is_none());
        assert!(parse_feed(b"\x00\x01\x02garbage", None).is_none());
    }

    #[test]
    fn ansi_injection_in_a_feed_is_neutralised() {
        let hostile = RSS.replace("Ownership in Rust", "\u{1b}[31mOwnership\u{1b}[0m");
        let doc = parse_feed(hostile.as_bytes(), Some(&base())).unwrap();
        assert!(!doc.plain_text().contains('\u{1b}'));
        assert!(!doc.capabilities.sanitize.is_clean());
    }

    #[test]
    fn outline_lists_the_entries() {
        let doc = parse_feed(RSS.as_bytes(), Some(&base())).unwrap();
        assert_eq!(doc.outline.len(), 2);
        assert_eq!(doc.outline[0].title.as_str(), "Ownership in Rust");
    }

    #[test]
    fn html_stripping_handles_entities_and_blocks() {
        let s = strip_html("<p>One &amp; two</p><p>Three &#8212; four</p><br>Five");
        assert!(s.contains("One & two"));
        assert!(s.contains("Three — four"));
        assert!(s.contains("Five"));
        assert!(!s.contains('<'));
    }

    #[test]
    fn html_stripping_does_not_hang_on_unterminated_tags() {
        let s = strip_html("<p>text<unterminated");
        assert!(s.contains("text"));
    }

    #[test]
    fn entries_without_titles_still_appear() {
        let feed = r#"<?xml version="1.0"?><rss version="2.0"><channel><title>T</title>
          <item><link>https://b.test/x</link><description>Body only.</description></item>
        </channel></rss>"#;
        let doc = parse_feed(feed.as_bytes(), Some(&base())).unwrap();
        assert_eq!(entry_count(&doc), 1);
        assert!(doc.plain_text().contains("Body only"));
    }

    #[test]
    fn feed_inference_is_confident() {
        assert!(feed_inference().confidence > 0.9);
    }
}
