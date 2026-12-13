//! The load pipeline: bytes → adapter → semantic document → classification.
//!
//! ```text
//! Raw response → content-type detection → adapter → semantic extraction
//! → normalization → Document → pattern detection → renderer
//! ```
//!
//! This is the single place where a fetched byte string becomes something the renderer
//! can display, and it is deliberately synchronous and pure: give it bytes and a URL and
//! it gives you a `Document`, with no I/O of its own. That makes it trivially testable
//! against frozen fixtures, which is most of why the integration tests are cheap.

use sem_config::Settings;
use sem_core::{Document, NoteCode, PageStatus, SafeText};
use sem_net::{ContentKind, ContentType};
use url::Url;

/// Which adapter handled a response, for the status line and the debug view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdapterUsed {
    Html,
    Markdown,
    PlainText,
    Feed,
    Pdf,
    /// The content type is not one we can represent.
    Unsupported,
}

impl AdapterUsed {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Html => "HTML",
            Self::Markdown => "Markdown",
            Self::PlainText => "text",
            Self::Feed => "feed",
            Self::Pdf => "PDF",
            Self::Unsupported => "unsupported",
        }
    }
}

/// What the pipeline produced.
#[derive(Debug)]
pub struct Parsed {
    pub document: Document,
    pub adapter: AdapterUsed,
    /// The classification report, for `:classify-report`.
    pub classification: sem_classify::ClassificationReport,
}

/// Element-hiding rules to apply while parsing this response.
///
/// Borrowed rather than owned: the ad blocker and the profile database each hold their
/// own rules for the life of the process, and a page load should not copy either.
#[derive(Default, Clone, Copy)]
pub struct PageFilters<'a> {
    /// The ad blocker, for the filter lists' element-hiding rules.
    pub filter: Option<&'a sem_net::ContentFilter>,
    /// The user's zap rules, already narrowed to this page's host.
    pub zaps: Option<&'a [sem_core::ZapRule]>,
}

/// Turn a fetched response into a classified document.
///
/// Infallible: every failure mode produces a document that explains itself, because the
/// caller has to render *something* and a silent blank page is the one outcome §17
/// forbids.
#[must_use]
pub fn parse_response(
    bytes: &[u8],
    url: Option<&Url>,
    declared_content_type: Option<&str>,
    settings: &Settings,
) -> Parsed {
    parse_response_with(
        bytes,
        url,
        declared_content_type,
        settings,
        PageFilters::default(),
    )
}

/// Turn a fetched response into a classified document, hiding what `filters` selects.
#[must_use]
pub fn parse_response_with(
    bytes: &[u8],
    url: Option<&Url>,
    declared_content_type: Option<&str>,
    settings: &Settings,
    filters: PageFilters<'_>,
) -> Parsed {
    let path = url.map_or("", Url::path);
    let kind = sem_net::detect(declared_content_type, bytes, path);
    let charset = declared_content_type.and_then(|ct| ContentType::parse(ct).charset);

    let (mut document, adapter) = match kind {
        ContentKind::Pdf => {
            let opts = sem_pdf::PdfOptions::default();
            let doc = sem_pdf::parse_pdf(bytes, url, &opts).unwrap_or_else(|e| {
                let mut d = Document::empty(sem_core::SourceKind::Pdf);
                d.url = url.cloned();
                d.status = PageStatus::UnsupportedContent;
                d.capabilities.note(NoteCode::Other, e.to_string());
                d
            });
            (doc, AdapterUsed::Pdf)
        }
        ContentKind::Feed => {
            // A feed that fails to parse is probably XML we misidentified; fall through
            // to the HTML adapter rather than showing nothing.
            if let Some(doc) = sem_doc::parse_feed(bytes, url) {
                (doc, AdapterUsed::Feed)
            } else {
                let decoded = sem_net::decode(bytes, charset.as_deref());
                (
                    parse_html_with(&decoded.text, url, settings, &decoded, filters),
                    AdapterUsed::Html,
                )
            }
        }
        ContentKind::Html | ContentKind::Xml => {
            let decoded = sem_net::decode(bytes, charset.as_deref());
            (
                parse_html_with(&decoded.text, url, settings, &decoded, filters),
                AdapterUsed::Html,
            )
        }
        ContentKind::Markdown => {
            let decoded = sem_net::decode(bytes, charset.as_deref());
            let mut doc = sem_doc::parse_markdown(&decoded.text, url);
            note_encoding(&mut doc, &decoded);
            (doc, AdapterUsed::Markdown)
        }
        ContentKind::PlainText | ContentKind::Json => {
            let decoded = sem_net::decode(bytes, charset.as_deref());
            let mut doc = sem_doc::parse_text(&decoded.text, url);
            note_encoding(&mut doc, &decoded);
            (doc, AdapterUsed::PlainText)
        }
        ContentKind::Image
        | ContentKind::Audio
        | ContentKind::Video
        | ContentKind::Archive
        | ContentKind::Binary => (
            unsupported_document(url, kind, bytes.len()),
            AdapterUsed::Unsupported,
        ),
    };

    // Classification runs on every document, whatever produced it — the point of having
    // one internal model.
    let classification = sem_classify::classify_document(&mut document);

    Parsed {
        document,
        adapter,
        classification,
    }
}

fn parse_html_with(
    text: &str,
    url: Option<&Url>,
    settings: &Settings,
    decoded: &sem_net::Decoded,
    filters: PageFilters<'_>,
) -> Document {
    let opts = sem_html::HtmlOptions {
        limits: settings.limits,
        boilerplate_removal: settings.privacy.boilerplate_removal,
        homograph_warnings: settings.privacy.homograph_warnings,
    };

    let host = url.and_then(Url::host_str).unwrap_or_default();
    let user = filters
        .zaps
        .map(|rules| sem_core::SelectorIndex::new(sem_core::active_selectors(rules, host)));

    let cosmetic = cosmetic_index(text, url, settings, filters);

    let mut doc = sem_html::parse_html_with_rules(
        text,
        url,
        &opts,
        sem_html::HidingRules {
            cosmetic: cosmetic.as_ref(),
            user: user.as_ref(),
        },
    );
    note_encoding(&mut doc, decoded);
    doc
}

/// Ask the ad blocker which of its element-hiding rules this page needs.
///
/// The awkward shape here is the cost of doing it properly. Generic hiding rules number
/// in the tens of thousands, and the engine will only name the ones relevant to classes
/// and ids the page actually contains — which means the markup has to be scanned before
/// the rules can be asked for. Scanning it with a regex-ish pass rather than a second
/// full parse keeps that to one cheap sweep over the source text.
fn cosmetic_index(
    text: &str,
    url: Option<&Url>,
    settings: &Settings,
    filters: PageFilters<'_>,
) -> Option<sem_core::SelectorIndex> {
    if !settings.privacy.ad_blocking || !settings.privacy.cosmetic_filtering {
        return None;
    }
    let filter = filters.filter?;
    if !filter.is_enabled() {
        return None;
    }
    let url = url?;
    let (classes, ids) = sem_html::scan_class_and_id_attributes(text);
    let rules = filter.cosmetic(url, &classes, &ids);
    if rules.hide.is_empty() {
        return None;
    }
    Some(sem_core::SelectorIndex::from_text(rules.hide))
}

/// Say so when the character encoding was a guess (§17 — never hide what we inferred).
fn note_encoding(doc: &mut Document, decoded: &sem_net::Decoded) {
    if decoded.guessed || decoded.had_errors {
        let detail = if decoded.had_errors {
            format!(
                "The character encoding was not declared correctly; text was decoded as {} and \
                 some characters could not be represented.",
                decoded.encoding
            )
        } else {
            format!(
                "The character encoding was not declared; text was decoded as {}.",
                decoded.encoding
            )
        };
        doc.capabilities.note(NoteCode::EncodingGuessed, detail);
    }
}

/// A document for content we cannot represent (§17).
fn unsupported_document(url: Option<&Url>, kind: ContentKind, bytes: usize) -> Document {
    use sem_core::{IdGen, Node, NodeKind, PagePattern, SourceKind, Span, StatusLevel, Style};

    let mut ids = IdGen::new();
    let mut children = Vec::new();

    children.push(Node::new(
        ids.node(),
        NodeKind::Heading {
            level: 1,
            spans: vec![Span::text("This content cannot be shown in a terminal.")],
        },
    ));
    children.push(Node::new(
        ids.node(),
        NodeKind::Status {
            level: StatusLevel::Warning,
            message: SafeText::sanitize(format!(
                "The server sent {} ({}), which this browser does not render.",
                kind.label(),
                crate::internal::human_bytes(bytes as u64)
            )),
        },
    ));
    children.push(Node::new(ids.node(), NodeKind::Divider));
    children.push(Node::new(
        ids.node(),
        NodeKind::Heading {
            level: 2,
            spans: vec![Span::text("Options")],
        },
    ));
    for (key, what) in [
        ("d", "Download it"),
        ("o", "Open it in your graphical browser"),
        ("gb", "Back"),
    ] {
        children.push(Node::new(
            ids.node(),
            NodeKind::Paragraph {
                spans: vec![
                    Span::styled(
                        SafeText::sanitize(format!("[{key}]  ")),
                        Style {
                            code: true,
                            bold: true,
                            ..Style::plain()
                        },
                    ),
                    Span::text(what),
                ],
            },
        ));
    }

    let root = Node::new(ids.node(), NodeKind::Article { children });
    let mut doc = Document::empty(SourceKind::Internal);
    doc.url = url.cloned();
    doc.root = root;
    doc.pattern = PagePattern::Error;
    doc.title = url
        .and_then(|u| u.path_segments().and_then(std::iter::Iterator::last))
        .filter(|s| !s.is_empty())
        .map_or_else(
            || SafeText::sanitize(format!("Unsupported: {}", kind.label())),
            |s| SafeText::sanitize(s).collapse_whitespace(),
        );
    doc.status = PageStatus::UnsupportedContent;
    doc.capabilities
        .note(NoteCode::Other, PageStatus::UnsupportedContent.explain());
    doc.capabilities.extraction_confidence = 1.0;
    doc
}

/// Apply a network-level status to a parsed document.
///
/// A 404 that returns a real HTML error page should still render that page, but the
/// status line must say 404 rather than "Loaded".
pub fn apply_http_status(doc: &mut Document, http_status: u16) {
    if (200..300).contains(&http_status) {
        return;
    }
    match http_status {
        401 | 403 => {
            doc.capabilities.login_required = true;
            doc.capabilities.note(
                NoteCode::Other,
                format!(
                    "The server returned {http_status}, which means this content requires sign-in."
                ),
            );
            doc.status = PageStatus::LoginRequired;
        }
        402 => {
            doc.capabilities.paywall_detected = true;
            doc.status = PageStatus::PaywallDetected;
        }
        429 => {
            doc.capabilities.note(
                NoteCode::Other,
                "The server asked us to slow down (429). Wait a moment and press r.",
            );
            doc.status = PageStatus::Partial;
        }
        s if (500..600).contains(&s) => {
            doc.capabilities.note(
                NoteCode::Other,
                format!("The server reported an error ({s}). The page below is what it sent."),
            );
            doc.status = PageStatus::Partial;
        }
        s => {
            doc.capabilities.note(
                NoteCode::Other,
                format!("The server returned {s}. The page below is what it sent."),
            );
            if doc.plain_text().trim().is_empty() {
                doc.status = PageStatus::NetworkError;
            }
        }
    }
}

/// Record blocked-request counts from the network layer onto the document.
pub fn apply_blocked_count(doc: &mut Document, blocked: u32) {
    doc.capabilities.blocked_requests = blocked;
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

    fn settings() -> Settings {
        Settings::default()
    }

    fn url() -> Url {
        Url::parse("https://example.test/page").unwrap()
    }

    #[test]
    fn html_is_routed_to_the_html_adapter() {
        let p = parse_response(
            b"<html><head><title>T</title></head><body><main><p>Body text here.</p></main></body></html>",
            Some(&url()),
            Some("text/html; charset=utf-8"),
            &settings(),
        );
        assert_eq!(p.adapter, AdapterUsed::Html);
        assert_eq!(p.document.title.as_str(), "T");
    }

    #[test]
    fn markdown_is_routed_by_path() {
        let u = Url::parse("https://a.test/README.md").unwrap();
        let p = parse_response(
            b"# Title\n\nBody.",
            Some(&u),
            Some("text/plain"),
            &settings(),
        );
        assert_eq!(p.adapter, AdapterUsed::Markdown);
        assert_eq!(p.document.title.as_str(), "Title");
    }

    #[test]
    fn a_feed_is_routed_to_the_feed_adapter() {
        let feed = br#"<?xml version="1.0"?><rss version="2.0"><channel><title>F</title>
            <item><title>One</title><link>https://a.test/1</link></item></channel></rss>"#;
        let p = parse_response(feed, Some(&url()), Some("application/rss+xml"), &settings());
        assert_eq!(p.adapter, AdapterUsed::Feed);
        assert_eq!(p.document.pattern, sem_core::PagePattern::Feed);
    }

    #[test]
    fn xml_that_is_not_a_feed_falls_back_rather_than_showing_nothing() {
        let p = parse_response(
            b"<?xml version=\"1.0\"?><rss><malformed",
            Some(&url()),
            Some("application/rss+xml"),
            &settings(),
        );
        // Either it parsed as a feed or it fell through to HTML; what matters is that we
        // got a document rather than an error.
        assert!(matches!(p.adapter, AdapterUsed::Feed | AdapterUsed::Html));
    }

    #[test]
    fn a_pdf_is_routed_by_its_magic_number() {
        let p = parse_response(
            b"%PDF-1.4\nbroken",
            Some(&url()),
            Some("application/octet-stream"),
            &settings(),
        );
        assert_eq!(p.adapter, AdapterUsed::Pdf);
        assert_eq!(p.document.source, sem_core::SourceKind::Pdf);
    }

    #[test]
    fn binary_content_gets_an_honest_page_with_options() {
        let p = parse_response(
            &[0u8, 1, 2, 3, 4, 5, 6, 7],
            Some(&url()),
            Some("application/zip"),
            &settings(),
        );
        assert_eq!(p.adapter, AdapterUsed::Unsupported);
        assert_eq!(p.document.status, PageStatus::UnsupportedContent);
        let text = p.document.plain_text();
        assert!(text.contains("cannot be shown"));
        assert!(
            text.contains("[d]"),
            "the user must be offered a way forward"
        );
    }

    #[test]
    fn every_document_is_classified_whatever_produced_it() {
        // The point of one internal model: classification is source-agnostic.
        let html = parse_response(
            b"<main><p>Some prose.</p><p>More prose that goes on for a while here.</p></main>",
            Some(&url()),
            Some("text/html"),
            &settings(),
        );
        let md = parse_response(
            b"Some prose.\n\nMore prose that goes on for a while here.",
            Some(&Url::parse("https://a.test/x.md").unwrap()),
            Some("text/markdown"),
            &settings(),
        );
        assert!(!html.classification.pattern_scores.entries.is_empty());
        assert!(!md.classification.pattern_scores.entries.is_empty());
    }

    #[test]
    fn a_guessed_encoding_is_reported() {
        // Latin-1 bytes with no declared charset.
        let p = parse_response(
            b"<html><body><p>caf\xe9</p></body></html>",
            Some(&url()),
            Some("text/html"),
            &settings(),
        );
        assert!(p.document.capabilities.has(NoteCode::EncodingGuessed));
        assert!(p.document.plain_text().contains("café"));
    }

    #[test]
    fn a_declared_encoding_is_not_flagged() {
        let p = parse_response(
            "<html><body><p>café</p></body></html>".as_bytes(),
            Some(&url()),
            Some("text/html; charset=utf-8"),
            &settings(),
        );
        assert!(!p.document.capabilities.has(NoteCode::EncodingGuessed));
    }

    #[test]
    fn http_error_statuses_are_reflected_without_discarding_the_page() {
        let mut p = parse_response(
            b"<html><body><h1>Not found</h1><p>The page you wanted is gone.</p></body></html>",
            Some(&url()),
            Some("text/html"),
            &settings(),
        );
        apply_http_status(&mut p.document, 404);
        assert!(
            p.document.plain_text().contains("Not found"),
            "the server's page must survive"
        );
        assert!(p
            .document
            .capabilities
            .notes
            .iter()
            .any(|n| n.detail.as_str().contains("404")));
    }

    #[test]
    fn a_401_marks_the_page_as_needing_sign_in() {
        let mut p = parse_response(
            b"<html><body>Denied</body></html>",
            Some(&url()),
            Some("text/html"),
            &settings(),
        );
        apply_http_status(&mut p.document, 401);
        assert!(p.document.capabilities.login_required);
        assert_eq!(p.document.status, PageStatus::LoginRequired);
    }

    #[test]
    fn blocked_request_counts_reach_the_capability_report() {
        let mut p = parse_response(
            b"<html><body>x</body></html>",
            Some(&url()),
            Some("text/html"),
            &settings(),
        );
        apply_blocked_count(&mut p.document, 34);
        assert_eq!(p.document.capabilities.blocked_requests, 34);
        assert!(p
            .document
            .capabilities
            .status_flags()
            .iter()
            .any(|f| f.contains("34 blocked")));
    }

    #[test]
    fn empty_responses_do_not_panic() {
        for ct in [Some("text/html"), Some("application/pdf"), None] {
            let p = parse_response(b"", Some(&url()), ct, &settings());
            assert!(p.document.node_count() >= 1);
        }
    }

    #[test]
    fn hostile_html_is_sanitized_before_it_reaches_the_document() {
        let p = parse_response(
            "<html><body><p>\u{1b}[31mred\u{1b}]52;c;x\u{7}\u{202e}evil</p></body></html>"
                .as_bytes(),
            Some(&url()),
            Some("text/html"),
            &settings(),
        );
        let text = p.document.plain_text();
        assert!(!text.contains('\u{1b}'));
        assert!(!text.contains('\u{202e}'));
        assert!(!p.document.capabilities.sanitize.is_clean());
    }

    #[test]
    fn boilerplate_removal_follows_the_setting() {
        let html = b"<body><div class='ad-slot'>Buy now</div><main><p>Content.</p></main></body>";
        let mut s = settings();
        s.privacy.boilerplate_removal = false;
        assert!(parse_response(html, Some(&url()), Some("text/html"), &s)
            .document
            .plain_text()
            .contains("Buy now"));

        s.privacy.boilerplate_removal = true;
        assert!(!parse_response(html, Some(&url()), Some("text/html"), &s)
            .document
            .plain_text()
            .contains("Buy now"));
    }
}
