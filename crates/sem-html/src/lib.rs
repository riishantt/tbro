//! # sem-html
//!
//! HTML → [`sem_core::Document`].
//!
//! The pipeline, in order (§7.1):
//!
//! 1. Parse tolerantly into an arena DOM ([`dom`]). Malformed markup is the norm.
//! 2. Harvest metadata ([`meta`]) — ARIA, microdata, JSON-LD, OpenGraph, feed discovery.
//! 3. Remove boilerplate ([`readability`]), recording every removal with its reason.
//! 4. Extract links with roles ([`links`]) and forms with inferred labels ([`forms`]).
//! 5. Walk the DOM into a reading-order tree ([`extract`]).
//!
//! Charset detection happens upstream in `sem-net`; this crate takes `&str`. That keeps
//! the adapter testable without a network layer, which is most of why the fixture tests
//! are cheap to write.
//!
//! Pattern classification is deliberately *not* here — it lives in `sem-classify`, which
//! runs on the finished `Document` and needs no DOM.

#![forbid(unsafe_code)]
#![warn(clippy::pedantic)]
#![allow(
    clippy::module_name_repetitions,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::too_many_lines
)]

pub mod dom;
pub mod extract;
pub mod forms;
pub mod labels;
pub mod links;
pub mod meta;
pub mod readability;

use sem_config::Limits;
use sem_core::{
    Document, IdGen, LinkIndex, NoteCode, PageStatus, SourceKind,
};
use url::Url;

/// Knobs the adapter needs from configuration.
#[derive(Debug, Clone, Copy)]
pub struct HtmlOptions {
    pub limits: Limits,
    /// Run boilerplate removal. Off shows the page exactly as delivered.
    pub boilerplate_removal: bool,
    pub homograph_warnings: bool,
}

impl Default for HtmlOptions {
    fn default() -> Self {
        Self {
            limits: Limits::default(),
            boilerplate_removal: true,
            homograph_warnings: true,
        }
    }
}

/// Parse HTML into a semantic document.
///
/// Infallible by design: every failure mode here — malformed markup, a hit resource
/// guard, an empty body — produces a document that says so rather than an error the
/// caller has to turn into a page anyway.
#[must_use]
pub fn parse_html(html: &str, url: Option<&Url>, opts: &HtmlOptions) -> Document {
    let dom = dom::parse(html, opts.limits.max_dom_nodes, opts.limits.max_dom_depth);
    let meta = meta::harvest(&dom, url);
    let base = meta.base.clone().or_else(|| url.cloned());

    let boilerplate = readability::analyze(&dom, opts.boilerplate_removal);
    let mut ids = IdGen::new();

    let links = links::extract_links(
        &dom,
        base.as_ref(),
        boilerplate.content_root,
        &mut ids,
        opts.limits.max_links,
        opts.homograph_warnings,
    );
    let mut forms = forms::extract_forms(&dom, base.as_ref(), &mut ids, opts.limits.max_forms);
    forms::disambiguate(&mut forms);

    let mut ctx = extract::ExtractCtx::new(
        &dom,
        base.as_ref(),
        &boilerplate,
        &links,
        &forms,
        &mut ids,
        opts.limits.max_dom_nodes,
    );
    let root = extract::extract(&mut ctx);
    let sanitize = ctx.sanitize;
    let rejected = std::mem::take(&mut ctx.rejected);
    let extraction_truncated = ctx.truncated;

    let mut doc = Document::empty(SourceKind::Html);
    doc.url = url.cloned();
    doc.root = root;
    doc.links = LinkIndex::new(links.links);
    doc.forms = forms.into_iter().map(|f| f.form).collect();
    doc.rejected = rejected;
    doc.lang.clone_from(&meta.lang);
    doc.direction = meta.direction;
    doc.canonical.clone_from(&meta.canonical);
    doc.refresh.clone_from(&meta.refresh);
    doc.feed_url.clone_from(&meta.feed);
    doc.byline = meta.byline.as_deref().map(meta::safe);
    doc.published = meta.published.as_deref().map(meta::safe);
    doc.title = meta
        .title
        .as_deref()
        .map(meta::safe)
        .unwrap_or_else(|| first_heading_text(&doc.root));

    boilerplate.write_report(&dom, &mut doc.filter);

    // --- capability reporting (§17): say exactly what we could not do ---
    let body_text = doc.plain_text();
    let body_len = body_text.trim().len();

    doc.capabilities.sanitize = sanitize;
    if !sanitize.is_clean() {
        let detail = sanitize.describe().unwrap_or_default();
        doc.capabilities.note(NoteCode::SanitizerRemoval, detail);
    }

    if meta.js_hints.requires_js(body_len) {
        doc.capabilities.js_required = true;
        doc.capabilities.note(NoteCode::JsDetected, meta.js_hints.explain(body_len));
    }
    if meta.js_hints.infinite_scroll {
        doc.capabilities.content_truncated = true;
        doc.capabilities.note(
            NoteCode::InfiniteScroll,
            "This page loads more content as you scroll, which requires JavaScript. \
             What is shown is everything the server sent.",
        );
    }
    if meta.not_free {
        doc.capabilities.paywall_detected = true;
        doc.capabilities.content_truncated = true;
        doc.capabilities.note(
            NoteCode::ContentTruncated,
            "The page declares its content is not freely accessible. \
             This browser does not circumvent paywalls.",
        );
    }
    if let Some(limit) = dom.limit_hit {
        doc.capabilities.content_truncated = true;
        match limit {
            dom::DomLimit::NodeCount => doc.capabilities.note(
                NoteCode::DomLimitHit,
                format!(
                    "The page has more than {} elements, so parsing stopped there.",
                    opts.limits.max_dom_nodes
                ),
            ),
            dom::DomLimit::Depth => doc.capabilities.note(
                NoteCode::DepthLimitHit,
                format!(
                    "The page nests elements more than {} deep, so parsing stopped there.",
                    opts.limits.max_dom_depth
                ),
            ),
        }
    }
    if extraction_truncated {
        doc.capabilities.content_truncated = true;
        doc.capabilities.note(
            NoteCode::ResponseTruncated,
            "Extraction stopped at the node budget; the rest of the page is not shown.",
        );
    }
    if let Some(refresh) = &doc.refresh {
        if let Some(target) = &refresh.url {
            doc.capabilities.note(
                NoteCode::Other,
                if refresh.is_immediate() {
                    format!("This page redirects to {target}.")
                } else {
                    format!("This page redirects to {target} after {}s.", refresh.seconds)
                },
            );
        }
    }
    if let Some(feed) = &doc.feed_url {
        doc.capabilities.note(
            NoteCode::FeedAvailable,
            format!("This site publishes a feed at {feed} — press gr to read it instead."),
        );
    }

    doc.capabilities.extraction_confidence =
        extraction_confidence(&doc, body_len, boilerplate.root_was_declared);
    doc.status = doc.capabilities.derived_status();
    if doc.capabilities.js_required && body_len < 200 {
        doc.status = PageStatus::JavaScriptRequired;
    }

    doc.derive_outline();
    doc
}

/// Fall back to the first heading when there is no `<title>`.
fn first_heading_text(root: &sem_core::Node) -> sem_core::SafeText {
    let mut found = None;
    root.walk(&mut |n| {
        if found.is_none() {
            if let sem_core::NodeKind::Heading { spans, .. } = &n.kind {
                let t = sem_core::spans_text(spans);
                if !t.trim().is_empty() {
                    found = Some(t);
                }
            }
        }
    });
    found.as_deref().map_or_else(sem_core::SafeText::empty, meta::safe)
}

/// How much of the page we believe we represented.
///
/// A number the UI shows and the user can act on, so it is built from things that
/// actually correlate with extraction quality rather than from a constant.
fn extraction_confidence(doc: &Document, body_len: usize, declared_root: bool) -> f32 {
    let mut c: f32 = 0.5;
    if declared_root {
        // The author gave us `<main>` or a lone `<article>`; we did not have to guess.
        c += 0.25;
    }
    if body_len > 1_000 {
        c += 0.15;
    } else if body_len > 200 {
        c += 0.05;
    } else if body_len < 40 {
        c -= 0.3;
    }
    if doc.root.count() > 8 {
        c += 0.1;
    }
    if doc.capabilities.js_required {
        c -= 0.3;
    }
    if doc.capabilities.content_truncated {
        c -= 0.15;
    }
    if !doc.title.is_blank() {
        c += 0.05;
    }
    c.clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sem_core::{NodeKind, Span};

    fn parse(html: &str) -> Document {
        parse_html(html, Url::parse("https://example.test/page").ok().as_ref(), &HtmlOptions::default())
    }

    /// Block kinds in reading order, as short labels.
    fn shape(doc: &Document) -> Vec<&'static str> {
        let mut v = Vec::new();
        doc.root.walk(&mut |n| {
            v.push(match &n.kind {
                NodeKind::Heading { .. } => "h",
                NodeKind::Paragraph { .. } => "p",
                NodeKind::Image { .. } => "img",
                NodeKind::List { .. } => "list",
                NodeKind::Table { .. } => "table",
                NodeKind::Code { .. } => "code",
                NodeKind::Quote { .. } => "quote",
                NodeKind::Media { .. } => "media",
                NodeKind::FormRef { .. } => "form",
                NodeKind::Divider => "hr",
                NodeKind::Conversation { .. } => "conv",
                NodeKind::Navigation { .. } => "nav",
                _ => return,
            });
        });
        v
    }

    #[test]
    fn extracts_a_basic_article() {
        let doc = parse(
            r"<html><head><title>Rust Ownership</title></head>
              <body><main><h1>Rust Ownership</h1>
              <p>Rust uses ownership to manage memory.</p>
              <p>The model has three rules.</p></main></body></html>",
        );
        assert_eq!(doc.title.as_str(), "Rust Ownership");
        assert!(doc.plain_text().contains("three rules"));
        assert_eq!(doc.status, PageStatus::Complete);
    }

    #[test]
    fn image_between_paragraphs_stays_between_them() {
        // Principle 6, and the single most important structural guarantee here.
        let doc = parse(
            r#"<main><p>Before the diagram.</p>
               <img src="/d.png" alt="ownership diagram">
               <p>After the diagram.</p></main>"#,
        );
        assert_eq!(shape(&doc), ["p", "img", "p"]);
    }

    #[test]
    fn figure_and_figcaption_are_paired() {
        let doc = parse(
            r#"<main><figure><img src="/c.png" alt="Chart"><figcaption>Figure 1. Results.</figcaption></figure></main>"#,
        );
        let mut caption = None;
        doc.root.walk(&mut |n| {
            if let NodeKind::Image { caption: c, alt, .. } = &n.kind {
                caption = c.clone();
                assert_eq!(alt.as_str(), "Chart");
            }
        });
        assert_eq!(caption.unwrap().as_str(), "Figure 1. Results.");
    }

    #[test]
    fn headings_build_a_section_hierarchy() {
        let doc = parse(
            r"<main><h1>Top</h1><p>Intro.</p><h2>Sub A</h2><p>A body.</p>
              <h2>Sub B</h2><p>B body.</p></main>",
        );
        let mut top_level = 0;
        let mut nested = 0;
        doc.root.walk(&mut |n| {
            if let NodeKind::Section { level, .. } = &n.kind {
                if *level == 1 {
                    top_level += 1;
                } else if *level == 2 {
                    nested += 1;
                }
            }
        });
        assert_eq!(top_level, 1);
        assert_eq!(nested, 2);
        // Reading order is still exact.
        let text = doc.plain_text();
        let a = text.find("Sub A").unwrap();
        let b = text.find("A body").unwrap();
        let c = text.find("Sub B").unwrap();
        assert!(a < b && b < c);
    }

    #[test]
    fn lists_tables_code_and_quotes_all_survive() {
        let doc = parse(
            r#"<main>
                 <ul><li>One</li><li>Two</li></ul>
                 <ol start="3"><li>Three</li></ol>
                 <table><caption>Data</caption><thead><tr><th>A</th><th>B</th></tr></thead>
                   <tbody><tr><td>1</td><td>2</td></tr></tbody></table>
                 <pre><code class="language-rust">fn main() {}</code></pre>
                 <blockquote cite="https://s.test/"><p>Quoted.</p></blockquote>
               </main>"#,
        );
        let s = shape(&doc);
        assert!(s.contains(&"list") && s.contains(&"table") && s.contains(&"code") && s.contains(&"quote"));

        let mut ol_start = 0;
        let mut lang = None;
        let mut head_cells = 0;
        doc.root.walk(&mut |n| match &n.kind {
            NodeKind::List { ordered: true, start, .. } => ol_start = *start,
            NodeKind::Code { lang: l, .. } => lang.clone_from(l),
            NodeKind::Table { head, .. } => head_cells = head.iter().map(|r| r.cells.len()).sum(),
            _ => {}
        });
        assert_eq!(ol_start, 3);
        assert_eq!(lang.as_deref(), Some("rust"));
        assert_eq!(head_cells, 2);
    }

    #[test]
    fn inline_styles_and_links_become_spans() {
        let doc = parse(
            r#"<main><p>Read the <a href="/book"><strong>Rust Book</strong></a> today.</p></main>"#,
        );
        let mut linked_bold = false;
        doc.root.walk(&mut |n| {
            if let NodeKind::Paragraph { spans } = &n.kind {
                for sp in spans {
                    if sp.link.is_some() && sp.style.bold {
                        linked_bold = true;
                    }
                }
            }
        });
        assert!(linked_bold, "a bold link must keep both properties");
        assert_eq!(doc.links.len(), 1);
    }

    #[test]
    fn forms_leave_a_marker_in_reading_order() {
        let doc = parse(
            r#"<main><p>Before.</p>
               <form action="/login" method="post"><input type="password" name="p"></form>
               <p>After.</p></main>"#,
        );
        assert_eq!(shape(&doc), ["p", "form", "p"]);
        assert_eq!(doc.forms.len(), 1);
    }

    #[test]
    fn video_is_never_played_only_described() {
        let doc = parse(
            r#"<main><video src="/v.mp4" title="A talk" data-duration="724" poster="/p.jpg"></video></main>"#,
        );
        let mut found = false;
        doc.root.walk(&mut |n| {
            if let NodeKind::Media { kind, title, duration, .. } = &n.kind {
                assert_eq!(*kind, sem_core::MediaKind::Video);
                assert_eq!(title.as_str(), "A talk");
                assert_eq!(*duration, Some(724));
                found = true;
            }
        });
        assert!(found);
    }

    #[test]
    fn ansi_injection_never_reaches_the_tree() {
        // The hostile fixture from §23.1.
        let doc = parse(
            "<main><p>\u{1b}[31mred\u{1b}[0m and \u{1b}]52;c;ZXZpbA==\u{7} and \u{202e}reversed</p>\
             <h1>\u{1b}[2Jclear</h1></main>",
        );
        let text = doc.plain_text();
        assert!(!text.contains('\u{1b}'));
        assert!(!text.contains('\u{202e}'));
        assert!(!text.contains('\u{7}'));
        assert!(!doc.capabilities.sanitize.is_clean());
        assert!(doc.capabilities.has(NoteCode::SanitizerRemoval));
    }

    #[test]
    fn boilerplate_is_removed_and_reported() {
        let doc = parse(
            r"<body>
                <div class='ad-slot'>Buy now</div>
                <div id='cookie-consent'>We value your privacy</div>
                <main><p>The actual article content lives here.</p></main>
              </body>",
        );
        let text = doc.plain_text();
        assert!(text.contains("actual article"));
        assert!(!text.contains("Buy now"));
        assert!(!text.contains("value your privacy"));
        assert!(doc.filter.total_removals() >= 2);
        // And the removed content is recoverable.
        assert!(!doc.rejected.is_empty());
    }

    #[test]
    fn a_spa_shell_reports_javascript_required_rather_than_blanking() {
        // §30.9: never a blank page.
        let doc = parse(
            r#"<html><head><title>App</title></head>
               <body><div id="root"></div><script src="/bundle.js"></script>
               <noscript>You need to enable JavaScript to run this app.</noscript></body></html>"#,
        );
        assert!(doc.capabilities.js_required);
        assert_eq!(doc.status, PageStatus::JavaScriptRequired);
        assert!(doc.capabilities.has(NoteCode::JsDetected));
        // The title still came through, so the page is not blank.
        assert_eq!(doc.title.as_str(), "App");
    }

    #[test]
    fn a_declared_paywall_is_reported_never_bypassed() {
        let doc = parse(
            r#"<head><script type="application/ld+json">
                 {"@type":"NewsArticle","isAccessibleForFree":false}
               </script></head>
               <body><main><p>The first two paragraphs are free.</p></main></body>"#,
        );
        assert!(doc.capabilities.paywall_detected);
        assert_eq!(doc.status, PageStatus::PaywallDetected);
        assert!(doc.capabilities.content_truncated);
    }

    #[test]
    fn feed_autodiscovery_becomes_a_capability_note() {
        let doc = parse(
            r#"<head><link rel="alternate" type="application/rss+xml" href="/feed.xml"></head>
               <body><main><p>Post body.</p></main></body>"#,
        );
        assert_eq!(doc.feed_url.as_ref().map(Url::as_str), Some("https://example.test/feed.xml"));
        assert!(doc.capabilities.has(NoteCode::FeedAvailable));
    }

    #[test]
    fn a_conversation_transcript_is_detected_structurally() {
        // §9: this must fall out of structure, with zero site knowledge.
        let doc = parse(
            r#"<main><div class="thread">
                 <div class="message"><span class="author">Ada</span><p>First point.</p></div>
                 <div class="message"><span class="author">Alan</span><p>Second point.</p></div>
                 <div class="message"><span class="author">Ada</span><p>Third point.</p></div>
               </div></main>"#,
        );
        let mut turns = 0;
        let mut speakers = Vec::new();
        doc.root.walk(&mut |n| {
            if let NodeKind::Conversation { turns: t } = &n.kind {
                turns = t.len();
                speakers = t.iter().filter_map(|x| x.speaker.as_ref().map(ToString::to_string)).collect();
            }
        });
        assert_eq!(turns, 3);
        assert_eq!(speakers, ["Ada", "Alan", "Ada"]);
        // The speaker name is not duplicated inside the turn body.
        assert!(!doc.plain_text().contains("AdaFirst"));
    }

    #[test]
    fn ordinary_divs_are_not_mistaken_for_a_conversation() {
        let doc = parse("<main><div><p>a</p></div><div><p>b</p></div><div><p>c</p></div></main>");
        assert!(!shape(&doc).contains(&"conv"));
    }

    #[test]
    fn a_hundred_thousand_node_dom_is_bounded_not_fatal() {
        let html = format!("<body>{}</body>", "<div><p>x</p></div>".repeat(30_000));
        let mut opts = HtmlOptions::default();
        opts.limits.max_dom_nodes = 5_000;
        let doc = parse_html(&html, None, &opts);
        assert!(doc.capabilities.content_truncated);
        assert!(doc.capabilities.has(NoteCode::DomLimitHit) || doc.capabilities.has(NoteCode::ResponseTruncated));
        assert!(doc.node_count() <= 6_000);
    }

    #[test]
    fn four_thousand_deep_nesting_does_not_overflow() {
        let html = format!("<body>{}deep{}</body>", "<div>".repeat(4_000), "</div>".repeat(4_000));
        let doc = parse_html(&html, None, &HtmlOptions::default());
        assert!(doc.capabilities.content_truncated);
    }

    #[test]
    fn empty_input_produces_an_honest_document() {
        let doc = parse_html("", None, &HtmlOptions::default());
        assert!(doc.plain_text().trim().is_empty());
        assert!(doc.capabilities.extraction_confidence < 0.5);
        assert_eq!(doc.display_title(), "(untitled)");
    }

    #[test]
    fn relative_urls_resolve_against_a_base_element() {
        let doc = parse(
            r#"<head><base href="https://cdn.test/v2/"></head><body><main>
               <a href="page">Link</a><img src="i.png" alt="I"></main></body>"#,
        );
        assert_eq!(doc.links.all()[0].url.as_str(), "https://cdn.test/v2/page");
    }

    #[test]
    fn non_latin_content_survives_intact() {
        let doc = parse(
            r#"<html lang="zh"><head><title>所有权</title></head>
               <body><main><h1>所有权</h1><p>Rust 使用所有权来管理内存。</p></main></body></html>"#,
        );
        assert_eq!(doc.lang.as_deref(), Some("zh"));
        assert!(doc.plain_text().contains("管理内存"));
        assert!(doc.word_count() > 3, "CJK word count must not collapse to 1");
    }

    #[test]
    fn rtl_documents_carry_their_direction() {
        let doc = parse(
            r#"<html lang="ar" dir="rtl"><body><main><p>مرحبا بالعالم</p></main></body></html>"#,
        );
        assert_eq!(doc.direction, sem_core::Direction::Rtl);
        assert!(doc.plain_text().contains("مرحبا"));
    }

    #[test]
    fn fragment_anchors_are_addressable() {
        let doc = parse(r#"<main><h2 id="install">Install</h2><p id="p1">Steps.</p></main>"#);
        assert!(doc.find_anchor("install").is_some());
        assert!(doc.find_anchor("p1").is_some());
        assert!(doc.find_anchor("nope").is_none());
    }

    #[test]
    fn outline_is_derived_from_headings() {
        let doc = parse("<main><h1>One</h1><p>x</p><h2>Two</h2><p>y</p></main>");
        assert_eq!(doc.outline.len(), 2);
        assert_eq!(doc.outline[0].title.as_str(), "One");
        assert_eq!(doc.outline[1].level, 2);
    }

    #[test]
    fn extraction_confidence_reflects_reality() {
        let good = parse(&format!(
            "<html><head><title>T</title></head><body><main><h1>T</h1>{}</main></body></html>",
            "<p>A substantial paragraph of real prose.</p>".repeat(40)
        ));
        let bad = parse_html("<div></div>", None, &HtmlOptions::default());
        assert!(good.capabilities.extraction_confidence > 0.8, "{}", good.capabilities.extraction_confidence);
        assert!(bad.capabilities.extraction_confidence < 0.4);
    }

    #[test]
    fn disabling_boilerplate_removal_keeps_everything() {
        let html = "<body><div class='ad-slot'>Buy now</div><main><p>Content.</p></main></body>";
        let opts = HtmlOptions { boilerplate_removal: false, ..HtmlOptions::default() };
        let doc = parse_html(html, None, &opts);
        assert!(doc.plain_text().contains("Buy now"));
        assert_eq!(doc.filter.total_removals(), 0);
    }

    #[test]
    fn definition_lists_pair_terms_with_definitions() {
        let doc = parse("<main><dl><dt>Ownership</dt><dd>Who frees the memory.</dd></dl></main>");
        let text = doc.plain_text();
        let t = text.find("Ownership").unwrap();
        let d = text.find("Who frees").unwrap();
        assert!(t < d);
    }

    #[test]
    fn a_data_url_image_is_decoded_inline() {
        // 1x1 transparent GIF.
        let doc = parse(
            r#"<main><img alt="dot" src="data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7"></main>"#,
        );
        let mut inline = false;
        doc.root.walk(&mut |n| {
            if let NodeKind::Image { src: sem_core::ResourceRef::Inline { bytes, mime }, .. } = &n.kind {
                assert_eq!(mime, "image/gif");
                assert!(!bytes.is_empty());
                inline = true;
            }
        });
        assert!(inline);
    }

    #[test]
    fn noscript_content_is_treated_as_content() {
        // This browser runs no scripts, so noscript is what the author meant for us.
        let doc = parse("<body><main><noscript><p>Static fallback text.</p></noscript></main></body>");
        assert!(doc.plain_text().contains("Static fallback"));
    }

    #[test]
    fn spans_helper_is_reachable() {
        // Guards against the public surface drifting out from under the renderer.
        let s = Span::text("x");
        assert_eq!(sem_core::spans_text(std::slice::from_ref(&s)), "x");
    }
}
