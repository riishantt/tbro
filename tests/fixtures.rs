//! Integration tests over frozen fixtures (§28).
//!
//! These run the real pipeline — HTML → semantic tree → classification → rendered pane —
//! against pages checked into `fixtures/`. **Nothing here touches the network**: §28.1 is
//! explicit that live tests are flaky and will fail during the demo.
//!
//! Each test corresponds to an item in the Definition of Done (§30), and says which one.

use sem_config::Settings;
use sem_core::{Document, FormIntent, NodeKind, PagePattern};
use sem_engine::parse_response;
use std::path::PathBuf;
use url::Url;

fn fixture_bytes(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(name);
    std::fs::read(&path)
        .unwrap_or_else(|e| panic!("could not read fixture {}: {e}", path.display()))
}

fn parse(name: &str, url: &str, content_type: &str) -> Document {
    let u = Url::parse(url).unwrap();
    parse_response(
        &fixture_bytes(name),
        Some(&u),
        Some(content_type),
        &Settings::default(),
    )
    .document
}

/// The content type a fixture group carries, as the engine would see it.
fn content_type_for(group: &str, name: &str) -> &'static str {
    match group {
        "feeds" => "application/rss+xml",
        "text" => "text/markdown",
        "pdf" => "application/pdf",
        _ if name.ends_with(".pdf") => "application/pdf",
        _ => "text/html; charset=utf-8",
    }
}

fn html(name: &str, url: &str) -> Document {
    parse(name, url, "text/html; charset=utf-8")
}

/// Render a document exactly as the content pane would, and return the text.
fn render(doc: &Document, width: usize) -> String {
    let mut cache = sem_ui::LayoutCache::new();
    let opts = sem_ui::RenderOptions {
        width,
        direction: doc.direction,
        bidi: true,
        show_all: false,
        image_width: 80,
        max_image_rows: 20,
        images: false,
        cell_px: sem_ui::render::DEFAULT_CELL_PX,
    };
    cache
        .layout(doc, &opts)
        .iter()
        .map(|r| r.line.plain_text())
        .collect::<Vec<_>>()
        .join("\n")
}

// ---------------------------------------------------------------------------
// §30.2 — a blog post, clean
// ---------------------------------------------------------------------------

#[test]
fn an_article_reads_as_clean_content() {
    let doc = html("html/article.html", "https://blog.test/ownership");

    assert_eq!(doc.title.as_str(), "Understanding Ownership in Rust");
    assert_eq!(doc.pattern, PagePattern::Article);
    assert_eq!(doc.byline.as_ref().unwrap().as_str(), "Ada Lovelace");
    assert_eq!(
        doc.canonical.as_ref().map(Url::as_str),
        Some("https://blog.test/ownership")
    );

    let text = doc.plain_text();
    assert!(text.contains("ownership to manage memory"));
    assert!(text.contains("The three rules"));

    // No ads, no cookie banner, no newsletter overlay, no tracking pixel.
    assert!(!text.contains("Buy now"), "an advert survived");
    assert!(
        !text.contains("We value your privacy"),
        "a consent banner survived"
    );
    assert!(
        !text.contains("Subscribe to our newsletter"),
        "an overlay survived"
    );
    assert!(
        !text.contains("You may also like"),
        "a recommendation carousel survived"
    );

    // And every removal was recorded with a reason.
    assert!(doc.filter.total_removals() >= 4);
    let reasons: Vec<_> = doc.filter.by_reason().into_iter().map(|(r, _)| r).collect();
    assert!(reasons.contains(&sem_core::RemovalReason::Advertisement));
    assert!(reasons.contains(&sem_core::RemovalReason::ConsentBanner));
}

#[test]
fn the_image_stays_between_its_paragraphs_with_its_caption() {
    // §30.2 and principle 6: images inline, in their correct positions.
    let doc = html("html/article.html", "https://blog.test/ownership");
    let text = doc.plain_text();

    let before = text
        .find("without a garbage collector")
        .expect("first paragraph");
    let alt = text.find("A diagram of ownership").expect("the image");
    let caption = text.find("Figure 1.").expect("the caption");
    let after = text
        .find("Every value has a single owner")
        .expect("the next paragraph");

    assert!(before < alt, "the image jumped above its paragraph");
    assert!(alt < caption, "the caption must follow its image");
    assert!(
        caption < after,
        "the image landed after the following paragraph"
    );
}

#[test]
fn article_structure_survives_into_the_rendered_pane() {
    let doc = html("html/article.html", "https://blog.test/ownership");
    let out = render(&doc, 72);

    assert!(out.contains("# Understanding Ownership"));
    assert!(out.contains("## The three rules"));
    assert!(out.contains("1. Each value in Rust has an owner."));
    assert!(out.contains("fn main() {"), "the code block must survive");
    assert!(out.contains("Language"), "the table header must survive");
    assert!(out.contains("[IMAGE]"), "the image must hold its place");

    for line in out.lines() {
        assert!(
            sem_text::display_width(line) <= 72,
            "a rendered line overflowed the pane: {line:?}"
        );
    }
}

#[test]
fn the_feed_is_discovered_and_offered() {
    // §7.3: "This site has a feed — press gr to read it instead."
    let doc = html("html/article.html", "https://blog.test/ownership");
    assert_eq!(
        doc.feed_url.as_ref().map(Url::as_str),
        Some("https://blog.test/feed.xml")
    );
    assert!(doc.capabilities.has(sem_core::NoteCode::FeedAvailable));
}

#[test]
fn links_are_ranked_and_chrome_is_hidden() {
    // §16: the panel shows Content + Action by default, with a count of the rest.
    let doc = html("html/article.html", "https://blog.test/ownership");
    let primary = doc.links.primary();
    assert!(
        primary.iter().any(|l| l.url.path() == "/borrowing"),
        "the in-article link must be shown"
    );
    assert!(
        !primary.iter().any(|l| l.url.path() == "/privacy"),
        "a footer link must not be shown by default"
    );
    assert!(doc.links.hidden_count() > 0);
}

// ---------------------------------------------------------------------------
// §30.7 — five forms, five correct groups
// ---------------------------------------------------------------------------

#[test]
fn five_forms_are_grouped_labelled_and_intent_inferred() {
    let doc = html("html/five-forms.html", "https://example.test/forms");
    assert_eq!(doc.forms.len(), 5, "one group per owning form");

    let intents: Vec<FormIntent> = doc.forms.iter().map(|f| f.intent.value).collect();
    for expected in [
        FormIntent::Search,
        FormIntent::Login,
        FormIntent::Newsletter,
        FormIntent::Comment,
        FormIntent::Filter,
    ] {
        assert!(
            intents.contains(&expected),
            "missing {expected:?}; got {intents:?}"
        );
    }

    // No numeric labels, no duplicates, and every label has a recorded source (§13.1).
    let mut labels = Vec::new();
    for form in &doc.forms {
        for field in form.visible_fields() {
            let label = field.display_label();
            assert!(!label.trim().is_empty());
            assert!(
                !label
                    .chars()
                    .all(|c| c.is_ascii_digit() || c.is_whitespace()),
                "numeric label: {label:?}"
            );
            assert!(
                !label.to_lowercase().starts_with("input "),
                "generic label: {label:?}"
            );
            labels.push(label);
        }
    }
    let mut sorted = labels.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), labels.len(), "duplicate labels: {labels:?}");
}

#[test]
fn only_login_is_expanded_by_default() {
    // §13.2.
    let doc = html("html/five-forms.html", "https://example.test/forms");
    for form in &doc.forms {
        assert_eq!(
            form.expanded,
            form.intent.value == FormIntent::Login,
            "{:?} expanded={}",
            form.intent.value,
            form.expanded
        );
    }
}

#[test]
fn the_login_form_serializes_correctly_including_its_hidden_token() {
    // §13.4 end to end: this is the difference between a 200 and a 403.
    let doc = html("html/five-forms.html", "https://example.test/forms");
    let login = doc
        .forms
        .iter()
        .find(|f| f.intent.value == FormIntent::Login)
        .unwrap();

    let mut login = login.clone();
    for field in &mut login.fields {
        match field.name.as_deref() {
            Some("email") => field.state = sem_core::FieldState::text("ada@example.test"),
            Some("password") => field.state = sem_core::FieldState::text("hunter2"),
            _ => {}
        }
    }

    let req = login.build_request(None);
    assert_eq!(req.method, sem_core::FormMethod::Post);
    assert_eq!(req.url.as_str(), "https://example.test/session");
    assert_eq!(
        req.body_string(),
        "email=ada%40example.test&password=hunter2&csrf_token=tok-12345&do=login"
    );
}

#[test]
fn the_filter_form_serializes_its_choices() {
    let doc = html("html/five-forms.html", "https://example.test/forms");
    let filter = doc
        .forms
        .iter()
        .find(|f| f.intent.value == FormIntent::Filter)
        .unwrap();
    let body = filter.build_request(None);
    // A GET form puts everything in the query string, replacing it (§13.4).
    let query = body.url.query().unwrap_or_default();
    assert!(
        query.contains("brand=b"),
        "the selected option must be sent: {query}"
    );
    assert!(
        query.contains("in_stock=on"),
        "a checked box sends its value: {query}"
    );
    assert!(
        query.contains("sort=price"),
        "one radio value per name: {query}"
    );
    assert_eq!(
        query.matches("sort=").count(),
        1,
        "a radio group sends one value"
    );
}

// ---------------------------------------------------------------------------
// §30.3 — the primary-action exception, both directions
// ---------------------------------------------------------------------------

#[test]
fn a_search_home_page_makes_the_query_box_the_content() {
    let doc = html("html/search-home.html", "https://search.test/");
    assert_eq!(doc.pattern, PagePattern::PrimaryAction);

    let form = doc
        .primary_form()
        .expect("the query box must be promoted to content");
    assert_eq!(form.intent.value, FormIntent::Search);
    assert!(doc.policy().form_as_content);
}

#[test]
fn a_results_page_demotes_the_query_box_again() {
    let doc = html("html/listing.html", "https://shop.test/browse");
    assert_ne!(doc.pattern, PagePattern::PrimaryAction);
    assert!(
        doc.primary_form().is_none(),
        "with content present, the form is a control"
    );
    assert!(!doc.policy().form_as_content);
}

// ---------------------------------------------------------------------------
// §30.5 — a shopping listing, with no site-specific code
// ---------------------------------------------------------------------------

#[test]
fn a_shopping_page_is_a_listing_with_filters() {
    let doc = html("html/listing.html", "https://shop.test/browse");
    assert_eq!(doc.pattern, PagePattern::Listing);
    assert_eq!(
        doc.policy().item_style,
        sem_core::ItemStyle::CompactNumbered
    );
    assert_eq!(doc.policy().sidebar, sem_core::SidebarFocus::Filters);

    let text = doc.plain_text();
    assert!(text.contains("Anglepoise"));
    assert!(text.contains("$249.00"), "the price is part of the item");

    // The filter form is a collapsed control, not content.
    let filter = doc
        .forms
        .iter()
        .find(|f| f.intent.value == FormIntent::Filter);
    assert!(filter.is_some(), "the filters must be a form group");
    assert!(!filter.unwrap().expanded, "filters start collapsed");
}

#[test]
fn pagination_is_detected_and_addressable() {
    // §16: pagination is first-class.
    let doc = html("html/listing.html", "https://shop.test/browse");
    let next = doc.links.next_page().expect("a next-page link");
    assert_eq!(next.url.as_str(), "https://shop.test/browse?page=2");
    assert!(doc.links.prev_page().is_none(), "page one has no previous");
}

// ---------------------------------------------------------------------------
// §30.6 — a login-walled article
// ---------------------------------------------------------------------------

#[test]
fn a_login_wall_shows_the_free_portion_and_says_why_it_stops() {
    let doc = html("html/login-wall.html", "https://news.test/members-only");

    let text = doc.plain_text();
    assert!(
        text.contains("opening paragraphs are free"),
        "the readable part must be shown"
    );

    assert!(
        doc.capabilities.paywall_detected,
        "the declared paywall must be detected"
    );
    assert!(doc.capabilities.content_truncated);
    assert_eq!(doc.status, sem_core::PageStatus::PaywallDetected);

    // The truncation banner sits in the reading stream, at the point content stops.
    let mut banner = None;
    doc.root.walk(&mut |n| {
        if let NodeKind::Status {
            level: sem_core::StatusLevel::Truncation,
            message,
        } = &n.kind
        {
            banner = Some(message.to_string());
        }
    });
    let banner = banner.expect("a truncation banner");
    assert!(banner.contains("Content continues"));

    // And the sign-in form is present and expanded.
    let login = doc
        .forms
        .iter()
        .find(|f| f.intent.value == FormIntent::Login)
        .expect("a login form");
    assert!(login.expanded);
    assert!(login.has_password_field());
}

#[test]
fn the_paywall_is_reported_never_bypassed() {
    // §2: no paywall circumvention. Detect and report.
    let doc = html("html/login-wall.html", "https://news.test/members-only");
    let notes: String = doc
        .capabilities
        .notes
        .iter()
        .map(|n| n.detail.to_string())
        .collect();
    assert!(
        notes.contains("does not circumvent"),
        "the stance must be stated: {notes}"
    );
}

// ---------------------------------------------------------------------------
// §30.9 — a heavy SPA
// ---------------------------------------------------------------------------

#[test]
fn an_spa_shell_reports_javascript_rather_than_showing_a_blank_page() {
    let doc = html("html/spa-shell.html", "https://app.test/");
    assert!(doc.capabilities.js_required);
    assert_eq!(doc.status, sem_core::PageStatus::JavaScriptRequired);
    assert!(doc.capabilities.has(sem_core::NoteCode::JsDetected));

    // Never a blank page: the title and an explanation are there.
    assert_eq!(doc.title.as_str(), "Dashboard");
    let explanation: String = doc
        .capabilities
        .notes
        .iter()
        .map(|n| n.detail.to_string())
        .collect();
    assert!(!explanation.is_empty());
    assert!(explanation.to_lowercase().contains("javascript"));
}

// ---------------------------------------------------------------------------
// §9 — conversation, from structure alone
// ---------------------------------------------------------------------------

#[test]
fn a_transcript_is_recognised_as_a_conversation() {
    let doc = html("html/conversation.html", "https://forum.test/t/1");
    assert_eq!(doc.pattern, PagePattern::Conversation);
    assert_eq!(doc.policy().item_style, sem_core::ItemStyle::Transcript);

    let mut speakers = Vec::new();
    doc.root.walk(&mut |n| {
        if let NodeKind::Conversation { turns } = &n.kind {
            speakers = turns
                .iter()
                .filter_map(|t| t.speaker.as_ref().map(ToString::to_string))
                .collect();
        }
    });
    assert_eq!(speakers, ["ada", "alan", "ada", "grace"]);

    // The composer is a form, in the right pane.
    assert!(doc
        .forms
        .iter()
        .any(|f| f.intent.value == FormIntent::Comment));
}

// ---------------------------------------------------------------------------
// §30.10 — Chinese, Hindi, Arabic
// ---------------------------------------------------------------------------

#[test]
fn chinese_content_extracts_wraps_and_counts_correctly() {
    let doc = html("html/nonlatin.html", "https://zh.test/ownership");
    assert_eq!(doc.lang.as_deref(), Some("zh"));
    assert!(doc.plain_text().contains("管理内存"));

    // A CJK word count must not collapse to a handful.
    assert!(
        doc.word_count() > 20,
        "CJK word count was {}",
        doc.word_count()
    );

    // Form intent works without a word of English.
    let search = doc
        .forms
        .iter()
        .find(|f| f.intent.value == FormIntent::Search);
    assert!(search.is_some(), "搜索 must be recognised as a search form");

    for line in render(&doc, 40).lines() {
        assert!(
            sem_text::display_width(line) <= 40,
            "CJK line overflowed: {line:?}"
        );
    }
}

#[test]
fn hindi_content_extracts_and_infers_intent() {
    let doc = html("html/hindi.html", "https://hi.test/ownership");
    assert_eq!(doc.lang.as_deref(), Some("hi"));
    assert!(doc.plain_text().contains("स्वामित्व"));

    let login = doc
        .forms
        .iter()
        .find(|f| f.intent.value == FormIntent::Login);
    assert!(login.is_some(), "लॉग इन must be recognised as a login form");
    // And the labels came from the Devanagari `<label>` elements, not from a fallback.
    let form = login.unwrap();
    let password = form
        .visible_fields()
        .find(|f| f.kind == sem_core::FieldKind::Password)
        .expect("a password field");
    assert_eq!(password.label.value, "कूटशब्द");
    assert_eq!(
        password.label.source,
        sem_core::InferenceSource::ExplicitLabel
    );
    let username = form.visible_fields().next().unwrap();
    assert_eq!(username.label.value, "उपयोगकर्ता नाम");

    for line in render(&doc, 44).lines() {
        assert!(
            sem_text::display_width(line) <= 44,
            "Devanagari line overflowed: {line:?}"
        );
    }
}

#[test]
fn arabic_content_is_rtl_and_reorders_for_display() {
    let doc = html("html/rtl.html", "https://ar.test/ownership");
    assert_eq!(doc.direction, sem_core::Direction::Rtl);
    assert!(doc.plain_text().contains("الملكية"));

    let login = doc
        .forms
        .iter()
        .find(|f| f.intent.value == FormIntent::Login);
    assert!(
        login.is_some(),
        "تسجيل الدخول must be recognised as a login form"
    );

    // Rendered with bidi on, the visual order differs from the logical order.
    let mut cache = sem_ui::LayoutCache::new();
    let base = sem_ui::RenderOptions {
        width: 48,
        direction: sem_core::Direction::Rtl,
        bidi: false,
        show_all: false,
        image_width: 80,
        max_image_rows: 20,
        images: false,
        cell_px: sem_ui::render::DEFAULT_CELL_PX,
    };
    let logical: String = cache
        .layout(&doc, &base)
        .iter()
        .map(|r| r.line.plain_text())
        .collect();
    cache.invalidate();
    let visual: String = cache
        .layout(&doc, &sem_ui::RenderOptions { bidi: true, ..base })
        .iter()
        .map(|r| r.line.plain_text())
        .collect();
    assert_ne!(logical, visual, "RTL text must be reordered for display");

    for line in render(&doc, 48).lines() {
        assert!(
            sem_text::display_width(line) <= 48,
            "Arabic line overflowed: {line:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// §7.3 — feeds and markdown, through the same pipeline
// ---------------------------------------------------------------------------

#[test]
fn a_feed_becomes_a_listing_of_openable_entries() {
    let doc = parse(
        "feeds/blog.xml",
        "https://blog.test/feed.xml",
        "application/rss+xml",
    );
    assert_eq!(doc.source, sem_core::SourceKind::Feed);
    assert_eq!(doc.pattern, PagePattern::Feed);
    assert_eq!(doc.title.as_str(), "The Rust Blog");
    assert_eq!(sem_doc::entry_count(&doc), 3);

    let text = doc.plain_text();
    assert!(text.contains("Announcing Rust 1.80"));
    assert!(
        text.contains("happy to announce"),
        "full text, not just the title"
    );
    assert!(!text.contains("<p>"), "escaped HTML must be stripped");

    let urls: Vec<&str> = doc.links.all().iter().map(|l| l.url.as_str()).collect();
    assert!(urls.contains(&"https://blog.test/1-80"));
}

#[test]
fn markdown_produces_the_same_shape_of_tree_as_html() {
    // The point of §7.3: the renderer cannot tell the difference.
    let doc = parse(
        "text/notes.md",
        "https://blog.test/notes.md",
        "text/markdown",
    );
    assert_eq!(doc.source, sem_core::SourceKind::Markdown);
    assert_eq!(doc.title.as_str(), "Release notes");

    let out = render(&doc, 70);
    assert!(out.contains("# Release notes"));
    assert!(out.contains("## Highlights"));
    assert!(out.contains("• Faster compilation"));
    assert!(out.contains("fn main()"));
    assert!(out.contains("Platform"), "the table must render");
    assert_eq!(doc.links.len(), 1);
}

// ---------------------------------------------------------------------------
// §30.17, §23.1 — the hostile fixture
// ---------------------------------------------------------------------------

#[test]
fn every_escape_sequence_is_neutralised() {
    let doc = html("html/hostile.html", "https://evil.test/");
    let text = doc.plain_text();

    for (name, needle) in [
        ("ESC", '\u{1b}'),
        ("BEL", '\u{7}'),
        ("CR", '\r'),
        ("DEL", '\u{7f}'),
        ("NUL", '\u{0}'),
        ("bidi override", '\u{202e}'),
        ("zero-width space", '\u{200b}'),
        ("BOM", '\u{feff}'),
    ] {
        assert!(!text.contains(needle), "{name} survived into the tree");
    }

    // The rendered pane is the actual boundary, so check there too.
    let rendered = render(&doc, 70);
    assert!(!rendered.contains('\u{1b}'));
    assert!(!rendered.contains('\u{7}'));

    // Every removal was counted and reported.
    let report = doc.capabilities.sanitize;
    assert!(report.csi > 0, "CSI sequences must be counted");
    assert!(report.osc > 0, "OSC sequences must be counted");
    assert!(report.bidi_overrides > 0);
    assert!(doc.capabilities.has(sem_core::NoteCode::SanitizerRemoval));
}

#[test]
fn legitimate_unicode_survives_the_sanitizer() {
    // The other half of §23.1: stripping too much is also a failure.
    let doc = html("html/hostile.html", "https://evil.test/");
    let text = doc.plain_text();
    assert!(text.contains("中文"));
    assert!(text.contains("مرحبا"));
    assert!(text.contains("café"));
    assert!(
        text.contains('\u{200d}'),
        "ZWJ is required for emoji and Devanagari"
    );
}

#[test]
fn the_visible_text_of_a_cr_overwrite_keeps_both_halves() {
    // A carriage return that would hide "real total $100" behind "fake total $0" becomes a
    // line break, so the user sees the deception rather than only its result.
    let doc = html("html/hostile.html", "https://evil.test/");
    let text = doc.plain_text();
    assert!(text.contains("real total $100"));
    assert!(text.contains("fake total $0"));
}

// ---------------------------------------------------------------------------
// Cross-cutting
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// §7.2 and §11 — a PDF is a document, and never a blank page
// ---------------------------------------------------------------------------

#[test]
fn a_pdf_keeps_the_document_pattern_whatever_its_prose_scores() {
    // §7.2: a PDF is a document, full stop. Left to structural scoring, a paper with
    // enough prose in it reads as an "article" and loses the outline pane that is the
    // whole point of the Document layout.
    let doc = parse(
        "pdf/article.pdf",
        "https://fixture.test/article.pdf",
        "application/pdf",
    );
    assert_eq!(doc.pattern, PagePattern::Document);
    assert!(!doc.outline.is_empty(), "the outline pane needs entries");
    assert_eq!(doc.outline[0].page, Some(1), "an entry carries its page");

    // And a scan, which has no prose to score at all, is still a document.
    let scan = parse(
        "pdf/scanned.pdf",
        "https://fixture.test/scanned.pdf",
        "application/pdf",
    );
    assert_eq!(scan.pattern, PagePattern::Document);
}

#[test]
fn a_scanned_pdf_says_so_in_the_content_pane_not_only_in_the_status_line() {
    // The failure this prevents: a scan with no text layer rendering as an empty pane,
    // with the explanation only in the capability report. §7 forbids the blank page, and
    // the status bar is not where a reader looks to find out why a page is empty.
    let doc = parse(
        "pdf/scanned.pdf",
        "https://fixture.test/scanned.pdf",
        "application/pdf",
    );

    assert!(
        doc.capabilities.has(sem_core::NoteCode::PdfScanned),
        "the capability report must still say it"
    );
    let rendered = render(&doc, 76);
    assert!(
        rendered.contains("no text layer"),
        "the pane must say why it is empty, got {rendered:?}"
    );
    assert!(
        rendered.contains("press O") || rendered.contains("Press O"),
        "and what to do about it, got {rendered:?}"
    );
}

#[test]
fn every_fixture_produces_a_usable_document() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures");
    let mut checked = 0;
    for group in ["html", "feeds", "text", "pdf"] {
        let Ok(entries) = std::fs::read_dir(dir.join(group)) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = path.file_name().unwrap().to_string_lossy();
            let content_type = content_type_for(group, &name);
            let relative = format!("{group}/{name}");
            let doc = parse(
                &relative,
                &format!("https://fixture.test/{name}"),
                content_type,
            );

            assert!(doc.node_count() > 1, "{relative} produced an empty tree");
            assert!(
                doc.capabilities.sanitize.is_clean()
                    || doc.capabilities.has(sem_core::NoteCode::SanitizerRemoval),
                "{relative} removed escapes without reporting it"
            );
            // Rendering must never panic, at any width.
            for width in [1, 20, 40, 80, 200] {
                let _ = render(&doc, width);
            }
            checked += 1;
        }
    }
    assert!(
        checked >= 15,
        "expected the whole fixture corpus, checked {checked}"
    );
}

#[test]
fn no_fixture_leaks_an_escape_sequence_into_the_rendered_pane() {
    // The render boundary is where §23.1 actually matters.
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures");
    for group in ["html", "feeds", "text", "pdf"] {
        let Ok(entries) = std::fs::read_dir(dir.join(group)) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry
                .path()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let content_type = content_type_for(group, &name);
            let doc = parse(
                &format!("{group}/{name}"),
                &format!("https://fixture.test/{name}"),
                content_type,
            );
            let out = render(&doc, 80);
            for (i, ch) in out.char_indices() {
                assert!(
                    !(ch.is_control() && ch != '\n' && ch != '\t'),
                    "{group}/{name} leaked control character {ch:?} at byte {i}"
                );
            }
        }
    }
}
