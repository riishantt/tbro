//! # sem-html
//!
//! HTML → [`sem_core::Document`].
//!
//! The pipeline, in order (§7.1):
//!
//! 1. Parse tolerantly into an arena DOM ([`dom`]). Malformed markup is the norm.
//! 2. Harvest metadata ([`meta`]) — ARIA, microdata, JSON-LD, `OpenGraph`, feed discovery.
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
#![allow(
    // lint allowances, each with its reason:
    // element dispatch: shared handling is not shared meaning
    clippy::match_same_arms,
    // keyword tables live beside the function that owns them
    clippy::items_after_statements,
    // `JsHints` is a set of independent signals
    clippy::struct_excessive_bools,
)]

pub mod dom;
pub mod extract;
pub mod forms;
pub mod labels;
pub mod links;
pub mod meta;
pub mod readability;

use sem_config::Limits;
use sem_core::{Document, IdGen, LinkIndex, NoteCode, PageStatus, SourceKind};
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

/// Element-hiding rules to apply to this page, on top of the built-in heuristics.
///
/// A borrowed struct rather than fields on [`HtmlOptions`] because the rules are owned
/// elsewhere — the ad blocker holds the cosmetic ones, the profile database holds the
/// user's — and neither should be cloned per page. Default is "no rules", which is what
/// every caller that does not care about hiding gets.
#[derive(Default, Clone, Copy)]
pub struct HidingRules<'a> {
    /// Selectors from the ad-blocking filter lists, already scoped to this page's host.
    pub cosmetic: Option<&'a sem_core::SelectorIndex>,
    /// The user's zap rules for this host.
    pub user: Option<&'a sem_core::SelectorIndex>,
}

/// Every distinct `class` token and `id` value in the source, for the ad blocker.
///
/// Generic element-hiding rules are keyed by class and id, and the blocker will only
/// name the ones a page could actually need — so it has to be told what the page
/// contains before it can answer. This is a flat scan of the source text rather than a
/// DOM walk: the answer is needed *before* the parse that applies the rules, and parsing
/// twice to learn what to hide would double the cost of every page load.
///
/// A scan is allowed to over-report. A class that appears only in a comment or a string
/// costs one selector that matches nothing; the parse is the thing that decides what is
/// really there.
#[must_use]
pub fn scan_class_and_id_attributes(html: &str) -> (Vec<String>, Vec<String>) {
    use std::collections::BTreeSet;

    // A page with tens of thousands of distinct class names is fighting us, not using
    // us; past this the extra names cannot change what is hidden in any useful way.
    const MAX_TOKENS: usize = 20_000;

    let mut classes: BTreeSet<String> = BTreeSet::new();
    let mut ids: BTreeSet<String> = BTreeSet::new();
    let bytes = html.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        // Find the next `class=` or `id=`, requiring a boundary before it so `data-id=`
        // and `superclass=` do not count.
        let Some(found) = next_attribute(html, i) else {
            break;
        };
        let (kind, value, end) = found;
        i = end;
        match kind {
            AttrKind::Class => {
                for t in value.split_whitespace() {
                    if classes.len() < MAX_TOKENS {
                        classes.insert(t.to_string());
                    }
                }
            }
            AttrKind::Id => {
                let t = value.trim();
                if !t.is_empty() && ids.len() < MAX_TOKENS {
                    ids.insert(t.to_string());
                }
            }
        }
        if classes.len() >= MAX_TOKENS && ids.len() >= MAX_TOKENS {
            break;
        }
    }

    (classes.into_iter().collect(), ids.into_iter().collect())
}

enum AttrKind {
    Class,
    Id,
}

/// The next `class="…"` or `id="…"` at or after `from`, and where it ends.
fn next_attribute(html: &str, from: usize) -> Option<(AttrKind, &str, usize)> {
    let bytes = html.as_bytes();
    let mut i = from;
    while i < bytes.len() {
        // Stepping a byte at a time lands inside multi-byte characters; those bytes are
        // never the start of an attribute name, so skip them rather than stopping — an
        // early return here would silently drop every class after the page's first
        // non-ASCII character.
        let Some(rest) = html.get(i..) else {
            i += 1;
            continue;
        };
        let lower_start = bytes[i].to_ascii_lowercase();
        let kind = if lower_start == b'c'
            && rest
                .get(..5)
                .is_some_and(|s| s.eq_ignore_ascii_case("class"))
        {
            AttrKind::Class
        } else if lower_start == b'i' && rest.get(..2).is_some_and(|s| s.eq_ignore_ascii_case("id"))
        {
            AttrKind::Id
        } else {
            i += 1;
            continue;
        };
        let name_len = match kind {
            AttrKind::Class => 5,
            AttrKind::Id => 2,
        };
        // Must be preceded by whitespace — inside a tag, an attribute always is — and
        // followed by `=`, allowing spaces around it.
        let preceded_ok = i == 0 || bytes[i - 1].is_ascii_whitespace();
        let after = &rest[name_len..];
        let after_trimmed = after.trim_start();
        if !preceded_ok || !after_trimmed.starts_with('=') {
            i += 1;
            continue;
        }
        let value_part = after_trimmed[1..].trim_start();
        let value_offset = html.len() - value_part.len();
        let (value, consumed) = match value_part.as_bytes().first() {
            Some(q @ (b'"' | b'\'')) => {
                let quote = *q as char;
                match value_part[1..].find(quote) {
                    Some(end) => (&value_part[1..=end], end + 2),
                    // An unterminated quote is malformed markup; stop rather than
                    // swallowing the rest of the document as one attribute value.
                    None => return None,
                }
            }
            Some(_) => {
                let end = value_part
                    .find(|c: char| c.is_whitespace() || c == '>')
                    .unwrap_or(value_part.len());
                (&value_part[..end], end)
            }
            None => return None,
        };
        return Some((kind, value, value_offset + consumed));
    }
    None
}

/// Parse HTML into a semantic document.
///
/// Infallible by design: every failure mode here — malformed markup, a hit resource
/// guard, an empty body — produces a document that says so rather than an error the
/// caller has to turn into a page anyway.
#[must_use]
pub fn parse_html(html: &str, url: Option<&Url>, opts: &HtmlOptions) -> Document {
    parse_html_with_rules(html, url, opts, HidingRules::default())
}

/// Parse HTML, hiding everything `rules` selects.
#[must_use]
pub fn parse_html_with_rules(
    html: &str,
    url: Option<&Url>,
    opts: &HtmlOptions,
    rules: HidingRules<'_>,
) -> Document {
    let dom = dom::parse(html, opts.limits.max_dom_nodes, opts.limits.max_dom_depth);
    let meta = meta::harvest(&dom, url);
    let base = meta.base.clone().or_else(|| url.cloned());

    let boilerplate = readability::analyze_with(
        &dom,
        opts.boilerplate_removal,
        readability::HideRules {
            cosmetic: rules.cosmetic,
            user: rules.user,
        },
    );
    let mut ids = IdGen::new();

    let links = links::extract_links(
        &dom,
        base.as_ref(),
        boilerplate.content_root,
        &mut ids,
        opts.limits.max_links,
        opts.homograph_warnings,
        &boilerplate,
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
        .map_or_else(|| first_heading_text(&doc.root), meta::safe);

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
        doc.capabilities
            .note(NoteCode::JsDetected, meta.js_hints.explain(body_len));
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
                    format!(
                        "This page redirects to {target} after {}s.",
                        refresh.seconds
                    )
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
    found
        .as_deref()
        .map_or_else(sem_core::SafeText::empty, meta::safe)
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
    #![allow(
    // the section-nesting stack is a local tuple, not an API
    clippy::type_complexity,
)]
    use super::*;
    use sem_core::{NodeKind, Span};

    fn parse(html: &str) -> Document {
        parse_html(
            html,
            Url::parse("https://example.test/page").ok().as_ref(),
            &HtmlOptions::default(),
        )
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
            if let NodeKind::Image {
                caption: c, alt, ..
            } = &n.kind
            {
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
        assert!(
            s.contains(&"list")
                && s.contains(&"table")
                && s.contains(&"code")
                && s.contains(&"quote")
        );

        let mut ol_start = 0;
        let mut lang = None;
        let mut head_cells = 0;
        doc.root.walk(&mut |n| match &n.kind {
            NodeKind::List {
                ordered: true,
                start,
                ..
            } => ol_start = *start,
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
            if let NodeKind::Media {
                kind,
                title,
                duration,
                ..
            } = &n.kind
            {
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
        assert_eq!(
            doc.feed_url.as_ref().map(Url::as_str),
            Some("https://example.test/feed.xml")
        );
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
                speakers = t
                    .iter()
                    .filter_map(|x| x.speaker.as_ref().map(ToString::to_string))
                    .collect();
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
        assert!(
            doc.capabilities.has(NoteCode::DomLimitHit)
                || doc.capabilities.has(NoteCode::ResponseTruncated)
        );
        assert!(doc.node_count() <= 6_000);
    }

    #[test]
    fn four_thousand_deep_nesting_does_not_overflow() {
        let html = format!(
            "<body>{}deep{}</body>",
            "<div>".repeat(4_000),
            "</div>".repeat(4_000)
        );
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
        assert!(
            doc.word_count() > 3,
            "CJK word count must not collapse to 1"
        );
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
        assert!(
            good.capabilities.extraction_confidence > 0.8,
            "{}",
            good.capabilities.extraction_confidence
        );
        assert!(bad.capabilities.extraction_confidence < 0.4);
    }

    #[test]
    fn disabling_boilerplate_removal_keeps_everything() {
        let html = "<body><div class='ad-slot'>Buy now</div><main><p>Content.</p></main></body>";
        let opts = HtmlOptions {
            boilerplate_removal: false,
            ..HtmlOptions::default()
        };
        let doc = parse_html(html, None, &opts);
        assert!(doc.plain_text().contains("Buy now"));
        assert_eq!(doc.filter.total_removals(), 0);
    }

    /// The zapper's whole promise: the block is gone, and it says who removed it.
    #[test]
    fn the_attribute_scan_finds_what_the_ad_blocker_needs_to_be_asked_about() {
        let (classes, ids) = scan_class_and_id_attributes(
            "<div class='ad-banner promo' id=\"leaderboard\">x</div>\
             <p class=lead data-id='not-an-id'>y</p><span id=bare>z</span>",
        );
        assert_eq!(classes, vec!["ad-banner", "lead", "promo"]);
        assert_eq!(ids, vec!["bare", "leaderboard"]);
    }

    #[test]
    fn the_attribute_scan_survives_malformed_markup() {
        // Each of these used to be an infinite loop, a panic, or the rest of the
        // document swallowed as one attribute value.
        for html in [
            "",
            "class=",
            "<div class=\"unterminated>text",
            "<div class>x</div>",
            "<div superclass='no' data-class='no'>x</div>",
            "id=",
            "<a id='ünïcode-ø'>x</a>",
        ] {
            let _ = scan_class_and_id_attributes(html);
        }
        let (classes, _) = scan_class_and_id_attributes("<div superclass='no'>x</div>");
        assert!(classes.is_empty(), "{classes:?}");
        let (_, ids) = scan_class_and_id_attributes("<a id='ünïcode-ø'>x</a>");
        assert_eq!(ids, vec!["ünïcode-ø"]);
        // Scanning must not stop at the page's first multi-byte character.
        let (classes, _) =
            scan_class_and_id_attributes("<p>Ünïcödé — прose</p><div class='ad-banner'>x</div>");
        assert_eq!(classes, vec!["ad-banner"]);
    }

    #[test]
    fn a_user_rule_hides_the_element_it_selects() {
        let html = "<body><main><p>Keep this.</p>\
                    <div class='newsletter box'><p>Sign up!</p></div></main></body>";
        let user = sem_core::SelectorIndex::from_text([".newsletter"]);
        let doc = parse_html_with_rules(
            html,
            None,
            &HtmlOptions::default(),
            HidingRules {
                user: Some(&user),
                ..HidingRules::default()
            },
        );
        assert!(doc.plain_text().contains("Keep this."));
        assert!(!doc.plain_text().contains("Sign up!"));
        assert!(doc
            .filter
            .removals
            .iter()
            .any(|r| r.reason == sem_core::RemovalReason::UserHidden));
    }

    /// Turning the heuristics off is not a request to un-zap what the user zapped.
    #[test]
    fn a_user_rule_applies_even_with_boilerplate_removal_off() {
        let html = "<body><main><p>Keep this.</p><div id='promo'>Buy!</div></main></body>";
        let user = sem_core::SelectorIndex::from_text(["#promo"]);
        let opts = HtmlOptions {
            boilerplate_removal: false,
            ..HtmlOptions::default()
        };
        let doc = parse_html_with_rules(
            html,
            None,
            &opts,
            HidingRules {
                user: Some(&user),
                ..HidingRules::default()
            },
        );
        assert!(doc.plain_text().contains("Keep this."));
        assert!(!doc.plain_text().contains("Buy!"));
    }

    #[test]
    fn a_cosmetic_rule_hides_an_ad_the_heuristics_would_have_missed() {
        // `banner-top` is not in any of the token lists: only a filter list knows it.
        let html = "<body><main><div class='banner-top'><a href='/x'>Sponsored offer</a></div>\
                    <p>The article.</p></main></body>";
        let plain = parse_html(html, None, &HtmlOptions::default());
        assert!(plain.plain_text().contains("Sponsored offer"));

        let cosmetic = sem_core::SelectorIndex::from_text([".banner-top"]);
        let doc = parse_html_with_rules(
            html,
            None,
            &HtmlOptions::default(),
            HidingRules {
                cosmetic: Some(&cosmetic),
                ..HidingRules::default()
            },
        );
        assert!(!doc.plain_text().contains("Sponsored offer"));
        assert!(doc.plain_text().contains("The article."));
        // And its link does not survive in the links panel either.
        assert!(doc.links.all().iter().all(|l| l.url.path() != "/x"));
    }

    #[test]
    fn hiding_never_empties_the_page() {
        // A rule broad enough to select the document body is refused rather than
        // obeyed: a blank page with no explanation is the one outcome §17 forbids.
        let user = sem_core::SelectorIndex::from_text(["body"]);
        let doc = parse_html_with_rules(
            "<body><main><p>Still here.</p></main></body>",
            None,
            &HtmlOptions::default(),
            HidingRules {
                user: Some(&user),
                ..HidingRules::default()
            },
        );
        assert!(doc.plain_text().contains("Still here."));
    }

    #[test]
    fn every_block_carries_the_path_the_zapper_needs() {
        let doc = parse("<main><div class='promo'><p id='hi'>Text here.</p></div></main>");
        let mut paths = Vec::new();
        doc.root.walk(&mut |n| {
            if let Some(p) = n.meta.as_ref().and_then(|m| m.zap_path.as_deref()) {
                paths.push(p.to_string());
            }
        });
        assert!(
            paths
                .iter()
                .any(|p| p.contains("div.promo") && p.ends_with("p#hi")),
            "{paths:?}"
        );
        // And the path yields a rule that selects it again.
        let path = paths.iter().find(|p| p.ends_with("p#hi")).unwrap();
        assert_eq!(sem_core::zap::rule_for_path(path).as_deref(), Some("#hi"));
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
            if let NodeKind::Image {
                src: sem_core::ResourceRef::Inline { bytes, mime },
                ..
            } = &n.kind
            {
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
        let doc =
            parse("<body><main><noscript><p>Static fallback text.</p></noscript></main></body>");
        assert!(doc.plain_text().contains("Static fallback"));
    }

    /// Pull a document's first table, or fail loudly.
    fn table_of(doc: &Document) -> (Vec<sem_core::Row>, Vec<sem_core::Row>) {
        let mut found = None;
        doc.root.walk(&mut |n| {
            if found.is_none() {
                if let NodeKind::Table { head, body, .. } = &n.kind {
                    found = Some((head.clone(), body.clone()));
                }
            }
        });
        found.unwrap_or_else(|| panic!("no table in {:?}", doc.plain_text()))
    }

    #[test]
    fn a_cms_table_whose_cells_wrap_text_in_p_is_still_a_table() {
        // Astro, Ghost, and WordPress all emit `<td><p>value</p></td>`. Treating one `<p>`
        // as scaffolding classified a real data table as page layout and flattened it into
        // a column of stray words — which is what a Cloudflare benchmark table did.
        let doc = parse(
            r"<body><main>
               <p>Some prose so the page is not just a table.</p>
               <table><tbody>
                 <tr><td><p>Metric</p></td><td><p>Before</p></td><td><p>After</p></td></tr>
                 <tr><td><p>Footprint</p></td><td><p>953 bytes</p></td><td><p>420 bytes</p></td></tr>
                 <tr><td><p>Latency</p></td><td><p>828 ns</p></td><td><p>670 ns</p></td></tr>
               </tbody></table>
               </main></body>",
        );
        let (_, body) = table_of(&doc);
        assert_eq!(body.len(), 3, "every row survives");
        assert_eq!(body[1].cells.len(), 3, "every cell survives");
        assert_eq!(
            sem_core::spans_text(&body[1].cells[1].spans).trim(),
            "953 bytes"
        );
    }

    #[test]
    fn a_table_used_for_page_layout_is_still_flattened() {
        // The other half of the rule. A cell holding a form, a list, or several
        // paragraphs is a column of the page, and rendering it as a grid produces one
        // enormous unreadable cell.
        for markup in [
            // A form in a cell.
            r#"<table><tr><td><form><input name="q"></form></td><td><p>Side</p></td></tr><tr><td><p>A</p></td><td><p>B</p></td></tr></table>"#,
            // A navigation list in a cell.
            r"<table><tr><td><ul><li>One</li><li>Two</li></ul></td><td><p>Side</p></td></tr><tr><td><p>A</p></td><td><p>B</p></td></tr></table>",
            // Two paragraphs of prose in a cell.
            r"<table><tr><td><p>First para.</p><p>Second para.</p></td><td><p>Side</p></td></tr><tr><td><p>A</p></td><td><p>B</p></td></tr></table>",
            // A heading in a cell.
            r"<table><tr><td><h2>Section</h2></td><td><p>Side</p></td></tr><tr><td><p>A</p></td><td><p>B</p></td></tr></table>",
        ] {
            let doc = parse(&format!("<body><main>{markup}</main></body>"));
            let mut has_table = false;
            doc.root.walk(&mut |n| {
                if matches!(n.kind, NodeKind::Table { .. }) {
                    has_table = true;
                }
            });
            assert!(!has_table, "layout table rendered as a grid: {markup}");
        }
    }

    #[test]
    fn a_table_with_real_headers_is_never_second_guessed() {
        // `<th>` is the author saying so outright; no heuristic gets a vote.
        let doc = parse(
            r"<body><main><table>
               <tr><th>Name</th><th>Value</th></tr>
               <tr><td><div><p>Deeply</p></div></td><td><p>1</p></td></tr>
               </table></main></body>",
        );
        let (head, body) = table_of(&doc);
        assert_eq!(head.len() + body.len(), 2);
    }

    #[test]
    fn a_cell_holding_a_screenful_is_layout_not_a_value() {
        let long = "This cell holds an entire column of the page rather than a value. ".repeat(12);
        let doc = parse(&format!(
            "<body><main><table><tr><td><p>{long}</p></td><td><p>Side</p></td></tr>\
             <tr><td><p>A</p></td><td><p>B</p></td></tr></table></main></body>"
        ));
        let mut has_table = false;
        doc.root.walk(&mut |n| {
            if matches!(n.kind, NodeKind::Table { .. }) {
                has_table = true;
            }
        });
        assert!(!has_table, "a cell of that size is a region of page");
    }

    #[test]
    fn a_blur_up_placeholder_does_not_become_a_blank_rectangle() {
        // Astro, Next, and Gatsby all ship the same trick: an 8x8 bitmap carrying the
        // *full* width and height of the picture it stands in for, blurred and scaled up
        // by CSS until the real file arrives. With no CSS and no JS there is no "until",
        // and the declared size means it reserves a full-size blank rectangle above the
        // real image. The author already said not to render it: `aria-hidden`.
        let doc = parse(
            r#"<body><main><article>
            <p>Prose long enough that this reads as an article body and not as a stub.</p>
            <figure class="image"><div class="frame">
              <img class="placeholder" src="data:image/bmp;base64,Qk32BAAAAAAAADYAAAA="
                   alt="" width="715" height="308" aria-hidden="true">
              <img src="https://e.test/real.png" alt="A diagram" width="715" height="308">
            </div><figcaption>The caption</figcaption></figure>
            <p>More prose, so the article does not collapse to a single element.</p>
            </article></main></body>"#,
        );
        let mut images = Vec::new();
        doc.root.walk(&mut |n| {
            if let NodeKind::Image { src, alt, .. } = &n.kind {
                images.push((src.describe(), alt.to_string()));
            }
        });
        assert_eq!(images.len(), 1, "one picture, one image node: {images:?}");
        assert_eq!(images[0].1, "A diagram");
    }

    #[test]
    fn a_figures_image_is_never_emitted_twice() {
        // `figure_node` reaches for the image by tag and then walks the figure's other
        // children. When the image sits inside a wrapper — which is the common case —
        // that walk used to reach it a second time.
        let doc = parse(
            r#"<body><main><article>
            <p>Prose long enough that this reads as an article body and not as a stub.</p>
            <figure><div class="frame"><img src="https://e.test/a.png" alt="Only once"></div></figure>
            <p>More prose, so the article does not collapse to a single element.</p>
            </article></main></body>"#,
        );
        let mut count = 0;
        doc.root.walk(&mut |n| {
            if matches!(n.kind, NodeKind::Image { .. }) {
                count += 1;
            }
        });
        assert_eq!(count, 1, "the figure's image appeared {count} times");
    }

    #[test]
    fn a_table_whose_rows_disagree_on_their_shape_is_layout() {
        // Hacker News: a rank/vote/title row, then a two-cell row of detail beneath it,
        // then an empty spacer row. Nothing lines up into columns, because none of it was
        // ever meant to — and rendering it as a grid puts the points in one column and a
        // truncated headline in the next.
        let doc = parse(
            r#"<body><main><table>
               <tr class="athing"><td><span class="rank">1.</span></td><td><a href="v">^</a></td>
                 <td><a href="https://e.test/a">First story</a></td></tr>
               <tr><td colspan="2"></td><td>281 points by someone</td></tr>
               <tr class="spacer"></tr>
               <tr class="athing"><td><span class="rank">2.</span></td><td><a href="v">^</a></td>
                 <td><a href="https://e.test/b">Second story</a></td></tr>
               <tr><td colspan="2"></td><td>265 points by another</td></tr>
               </table></main></body>"#,
        );
        let mut has_table = false;
        doc.root.walk(&mut |n| {
            if matches!(n.kind, NodeKind::Table { .. }) {
                has_table = true;
            }
        });
        assert!(!has_table, "rows of three shapes are not a grid");
        let text = doc.plain_text();
        assert!(text.contains("First story"), "got {text:?}");
        assert!(text.contains("281 points"), "got {text:?}");
    }

    #[test]
    fn a_headerless_grid_whose_rows_do_agree_survives() {
        // The other side of the rule. Uniform rows with no `<th>` are still a table, and
        // one full-width section-header row inside the body does not cost it its grid.
        let doc = parse(
            r"<body><main><table>
               <tr><td>Alpha</td><td>1</td><td>x</td></tr>
               <tr><td colspan=3>Group</td></tr>
               <tr><td>Beta</td><td>2</td><td>y</td></tr>
               <tr><td>Gamma</td><td>3</td><td>z</td></tr>
               <tr><td>Delta</td><td>4</td><td>w</td></tr>
               </table></main></body>",
        );
        let (_, body) = table_of(&doc);
        assert!(body.len() >= 4, "a uniform grid must survive: {body:?}");
    }

    #[test]
    fn a_single_headerless_row_is_a_masthead_not_a_table() {
        // A site's top bar: logo, navigation, sign-in. One row, no headers, nothing
        // naming the columns — there is no table here, only three boxes in a line.
        let doc = parse(
            r#"<body><main><table><tr>
               <td><a href="/">Logo</a></td>
               <td><a href="/new">new</a></td>
               <td><a href="/login">login</a></td>
               </tr></table></main></body>"#,
        );
        let mut has_table = false;
        doc.root.walk(&mut |n| {
            if matches!(n.kind, NodeKind::Table { .. }) {
                has_table = true;
            }
        });
        assert!(!has_table, "one headerless row is not a grid");
    }

    #[test]
    fn two_adjacent_links_do_not_fuse_into_one_word() {
        // `<b><a>Hacker News</a></b><a>new</a>` has no whitespace between the anchors;
        // the source separates them with a margin, which is CSS. Two destinations are two
        // things to choose between and must not read as `Hacker Newsnew`.
        let doc = parse(
            r#"<body><main><p><b><a href="/news">Hacker News</a></b><a href="/newest">new</a></p></main></body>"#,
        );
        let text = doc.plain_text();
        assert!(text.contains("Hacker News new"), "got {text:?}");
    }

    #[test]
    fn prose_running_into_a_link_is_left_alone() {
        // The rule needs a link on *both* sides, or every sentence gains stray spaces.
        let doc = parse(r#"<body><main><p>See<a href="/x">this</a> for more.</p></main></body>"#);
        let text = doc.plain_text();
        assert!(text.contains("Seethis"), "got {text:?}");
    }

    #[test]
    fn adjacent_cells_of_a_flattened_layout_table_stay_separate_words() {
        // `<td>submit</td><td>login</td>` are two boxes on screen and never one word.
        let doc = parse(
            r"<body><main><table><tr>
               <td><span>submit</span></td><td><span>login</span></td>
               </tr></table></main></body>",
        );
        let text = doc.plain_text();
        assert!(!text.contains("submitlogin"), "got {text:?}");
    }

    #[test]
    fn a_list_rank_is_separated_from_the_title_beside_it() {
        // Hacker News writes `<span class="rank">1.</span><span><a>Title</a></span>` and
        // spaces them with CSS padding. With no CSS the literal reading is `1.Nvidia`.
        let doc = parse(
            r#"<body><main><p><span class="rank">1.</span><span class="titleline"><a href="https://e.test/">Nvidia buys a company</a></span></p></main></body>"#,
        );
        let text = doc.plain_text();
        assert!(text.contains("1. Nvidia"), "got {text:?}");
    }

    #[test]
    fn a_rank_is_separated_from_a_title_that_starts_with_a_number() {
        // "1." + "507 Mechanical Movements" read as "1.507", a decimal. The rank opens
        // its row and the price does not, which is what tells the two cases apart.
        let doc = parse(
            r#"<body><main><p><span class="rank">1.</span><span class="titleline"><a href="https://e.test/">507 Mechanical Movements</a></span></p></main></body>"#,
        );
        assert!(
            doc.plain_text().contains("1. 507"),
            "got {:?}",
            doc.plain_text()
        );
    }

    #[test]
    fn the_rank_rule_does_not_break_prices_or_abbreviations() {
        // The false positives to avoid. Each of these is two inline elements with no
        // whitespace between them, and none of them wants a space inserted.
        for (markup, unwanted) in [
            // A price split across elements.
            (
                r"<body><main><p>Costs <span>12.</span><span>99 dollars in total here now</span></p></main></body>",
                "12. 99",
            ),
            // A word split by emphasis.
            (
                r"<body><main><p>The language is <b>Rust</b><i>ic</i> in places, and that is a long sentence.</p></main></body>",
                "Rust ic",
            ),
            // An initialism.
            (
                r"<body><main><p>Consider <span>e.g.</span><span>this case</span> when reading a long paragraph of prose.</p></main></body>",
                "e.g. this",
            ),
        ] {
            let text = parse(markup).plain_text();
            assert!(
                !text.contains(unwanted),
                "inserted a space that changes the text: {text:?}"
            );
        }
    }

    #[test]
    fn spans_helper_is_reachable() {
        // Guards against the public surface drifting out from under the renderer.
        let s = Span::text("x");
        assert_eq!(sem_core::spans_text(std::slice::from_ref(&s)), "x");
    }
}
