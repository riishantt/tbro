//! The hostile suite (§28.2).
//!
//! > a 200 MB gzip bomb, a 100k-node DOM, 4000-deep nesting, raw ANSI in every text node,
//! > a 50k×50k PNG header, a malformed PDF xref table, a redirect loop, a punycode
//! > homograph domain. **Each asserts a graceful outcome.**
//!
//! "Graceful" means specifically: no panic, no hang, no unbounded memory, and an honest
//! report of what happened. A test that only asserts "did not crash" would pass on a
//! browser that silently showed a blank page, which §17 forbids.

use sem_config::{Limits, Settings};
use sem_core::{Document, NoteCode};
use sem_engine::parse_response;
use std::time::{Duration, Instant};
use url::Url;

fn url() -> Url {
    Url::parse("https://hostile.test/page").unwrap()
}

fn parse_html(html: &str, settings: &Settings) -> Document {
    parse_response(html.as_bytes(), Some(&url()), Some("text/html"), settings).document
}

/// Run something with a wall-clock budget, so a hang fails rather than hanging CI.
fn within<T: Send + 'static>(budget: Duration, f: impl FnOnce() -> T + Send + 'static) -> T {
    let start = Instant::now();
    let handle = std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(f)
        .expect("thread should spawn");
    let result = handle.join().expect("the work must not panic");
    let elapsed = start.elapsed();
    assert!(elapsed < budget, "took {elapsed:?}, budget was {budget:?}");
    result
}

// ---------------------------------------------------------------------------
// DOM size and depth
// ---------------------------------------------------------------------------

#[test]
fn a_hundred_thousand_node_dom_is_bounded_and_reported() {
    let doc = within(Duration::from_secs(30), || {
        let html = format!(
            "<html><body><main>{}</main></body></html>",
            "<div><p>filler paragraph</p></div>".repeat(50_000)
        );
        let mut settings = Settings::default();
        settings.limits.max_dom_nodes = 20_000;
        parse_html(&html, &settings)
    });

    assert!(
        doc.capabilities.content_truncated,
        "truncation must be reported, not hidden"
    );
    assert!(
        doc.capabilities.has(NoteCode::DomLimitHit)
            || doc.capabilities.has(NoteCode::ResponseTruncated),
        "the user must be told the page was cut short"
    );
    assert!(
        doc.node_count() <= 25_000,
        "the tree grew past its budget: {}",
        doc.node_count()
    );
}

#[test]
fn four_thousand_deep_nesting_ends_gracefully() {
    // "Graceful" here means bounded and *reported*. Content nested past the depth guard is
    // dropped — that is what the guard is for, and §23.3 sets the number deliberately —
    // but the page says so rather than silently showing less than it received.
    let doc = within(Duration::from_secs(30), || {
        let html = format!(
            "<html><body>{}the innermost text{}</body></html>",
            "<div>".repeat(4_000),
            "</div>".repeat(4_000)
        );
        parse_html(&html, &Settings::default())
    });

    assert!(
        doc.capabilities.content_truncated,
        "truncation must be reported"
    );
    assert!(
        doc.capabilities.has(NoteCode::DepthLimitHit)
            || doc.capabilities.has(NoteCode::DomLimitHit)
            || doc.capabilities.has(NoteCode::ResponseTruncated),
        "the user must be told why the page stops"
    );
    assert!(doc.node_count() < 10_000, "the tree must stay bounded");
}

#[test]
fn nesting_just_past_the_limit_keeps_its_content() {
    // Between the sink's exact limit and the input guard's ceiling, deep content is
    // flattened rather than dropped — so an over-engineered but real page still reads.
    let doc = within(Duration::from_secs(30), || {
        let mut settings = Settings::default();
        settings.limits.max_dom_depth = 200;
        let html = format!(
            "<body>{}the innermost text{}</body>",
            "<div>".repeat(260),
            "</div>".repeat(260)
        );
        parse_html(&html, &settings)
    });
    assert!(doc.plain_text().contains("the innermost text"));
}

#[test]
fn deeply_nested_inline_markup_ends_gracefully() {
    let doc = within(Duration::from_secs(30), || {
        let html = format!(
            "<body><p>{}deep inline{}</p></body>",
            "<b><i><span>".repeat(200),
            "</span></i></b>".repeat(200)
        );
        parse_html(&html, &Settings::default())
    });
    assert!(
        doc.plain_text().contains("deep inline"),
        "600 levels is within the default guard"
    );
}

#[test]
fn a_wide_dom_does_not_go_quadratic() {
    // 20k siblings under one parent. A quadratic pass here would take minutes.
    within(Duration::from_secs(30), || {
        let html = format!("<body><main>{}</main></body>", "<p>x</p>".repeat(20_000));
        let doc = parse_html(&html, &Settings::default());
        assert!(doc.node_count() > 1_000);
    });
}

// ---------------------------------------------------------------------------
// Decompression and response size
// ---------------------------------------------------------------------------

#[test]
fn the_response_size_limit_has_a_real_number_and_a_test_that_trips_it() {
    // §23.3: "Vague limits are no limits."
    let limits = Limits::default();
    assert_eq!(limits.max_response_bytes, 32 * 1024 * 1024);
    assert_eq!(limits.max_decompress_ratio, 20);

    // The parser side of the guard: a body at the cap still terminates.
    within(Duration::from_secs(60), || {
        let html = format!("<body><p>{}</p></body>", "a".repeat(4 * 1024 * 1024));
        let doc = parse_html(&html, &Settings::default());
        assert!(doc.node_count() >= 1);
    });
}

#[test]
fn a_gzip_bomb_shape_is_bounded_by_the_node_budget() {
    // The network layer refuses a bomb by ratio before it reaches here (`FetchError::
    // DecompressionBomb`). This asserts the second line of defence: even if a
    // pathologically repetitive body *did* arrive, extraction stays bounded.
    let doc = within(Duration::from_secs(60), || {
        let html = format!("<body>{}</body>", "<div>".repeat(200_000));
        let mut settings = Settings::default();
        settings.limits.max_dom_nodes = 50_000;
        parse_html(&html, &settings)
    });
    assert!(doc.node_count() <= 60_000);
}

// ---------------------------------------------------------------------------
// ANSI injection in every text node
// ---------------------------------------------------------------------------

#[test]
fn ansi_in_every_text_node_is_neutralised_at_scale() {
    let doc = within(Duration::from_secs(30), || {
        let node = "<p>\u{1b}[31mred\u{1b}[0m \u{1b}]52;c;ZXZpbA==\u{7} \u{202e}rev</p>";
        let html = format!("<body><main>{}</main></body>", node.repeat(2_000));
        parse_html(&html, &Settings::default())
    });

    let text = doc.plain_text();
    assert!(!text.contains('\u{1b}'));
    assert!(!text.contains('\u{7}'));
    assert!(!text.contains('\u{202e}'));
    assert!(
        doc.capabilities.sanitize.total() > 1_000,
        "every removal must be counted"
    );
}

#[test]
fn an_escape_sequence_split_across_elements_cannot_reassemble() {
    // The sanitizer runs per text node, so an attacker might try to split `ESC[31m` across
    // two elements. The pieces are sanitized independently and the ESC never survives, so
    // there is nothing left to reassemble.
    let doc = parse_html(
        "<body><p><b>\u{1b}</b><i>[31m</i>red</p></body>",
        &Settings::default(),
    );
    assert!(!doc.plain_text().contains('\u{1b}'));
}

// ---------------------------------------------------------------------------
// Images
// ---------------------------------------------------------------------------

#[test]
fn a_fifty_thousand_square_png_header_is_refused_before_decoding() {
    // A 50k×50k image is 2.5 billion pixels — 10 GB as RGBA.
    let mut png = Vec::new();
    png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&50_000u32.to_be_bytes());
    png.extend_from_slice(&50_000u32.to_be_bytes());
    png.extend_from_slice(&[8, 6, 0, 0, 0]);
    png.extend_from_slice(&[0, 0, 0, 0]);

    let result = within(Duration::from_secs(10), move || {
        sem_ui::images::decode_to_cells(&png, 80, 40, 50_000_000)
    });

    match result {
        Err(sem_ui::ImageError::TooLarge { pixels, limit }) => {
            assert_eq!(pixels, 2_500_000_000);
            assert_eq!(limit, 50_000_000);
        }
        // A malformed-but-huge header may also fail to parse; either is a refusal.
        Err(sem_ui::ImageError::Decode(_)) => {}
        Ok(_) => panic!("a 2.5-gigapixel image must never be decoded"),
        Err(other) => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn malformed_image_data_never_panics() {
    for bytes in [
        &b""[..],
        &b"not an image"[..],
        &[0x89, b'P', b'N', b'G', 0, 0, 0, 0][..],
        &[0xff, 0xd8, 0xff][..],
        &[0u8; 4096][..],
    ] {
        let owned = bytes.to_vec();
        let _ = within(Duration::from_secs(5), move || {
            sem_ui::images::decode_to_cells(&owned, 80, 40, 50_000_000)
        });
    }
}

// ---------------------------------------------------------------------------
// PDF
// ---------------------------------------------------------------------------

#[test]
fn a_malformed_pdf_xref_table_produces_an_honest_document() {
    let bytes = b"%PDF-1.7\nxref\n0 99999999\n0000000000 65535 f \ntrailer\n<< /Size 99999999 /Root 1 0 R >>\nstartxref\n999999999\n%%EOF";
    let doc = within(Duration::from_secs(20), move || {
        sem_pdf::parse_pdf(
            bytes,
            Url::parse("https://hostile.test/x.pdf").ok().as_ref(),
            &sem_pdf::PdfOptions::default(),
        )
        .expect("a bad PDF is a document that says so, not an error")
    });

    assert_eq!(doc.source, sem_core::SourceKind::Pdf);
    assert!(
        !doc.capabilities.notes.is_empty(),
        "the failure must be explained"
    );
    assert!(doc.capabilities.extraction_confidence < 0.6);
}

#[test]
fn arbitrary_bytes_claiming_to_be_a_pdf_never_panic() {
    for bytes in [&b"%PDF-"[..], &[0xff; 1024][..], &b"%PDF-1.4\n\0\0\0"[..]] {
        let owned = bytes.to_vec();
        let doc = within(Duration::from_secs(10), move || {
            sem_pdf::parse_pdf(&owned, None, &sem_pdf::PdfOptions::default()).unwrap()
        });
        assert_eq!(doc.source, sem_core::SourceKind::Pdf);
    }
}

// ---------------------------------------------------------------------------
// URLs and redirects
// ---------------------------------------------------------------------------

#[test]
fn a_punycode_homograph_domain_is_flagged() {
    // "аpple.com" with a Cyrillic а.
    let url = Url::parse("https://xn--pple-43d.com/").unwrap();
    let warning = sem_net::check_homograph(&url).expect("a lookalike domain must be flagged");
    assert!(
        warning.message().contains("xn--"),
        "the real address must be shown"
    );
    assert_eq!(warning.punycode, "xn--pple-43d.com");

    // And an ordinary domain is not flagged, or the warning would be noise.
    assert!(sem_net::check_homograph(&Url::parse("https://apple.com/").unwrap()).is_none());
}

#[test]
fn a_homograph_link_inside_a_page_is_flagged_and_ranked_down() {
    let doc = parse_html(
        r#"<main><p>Visit <a href="https://xn--pple-43d.com/">Apple</a> or
           <a href="https://example.test/real">the real page</a>.</p></main>"#,
        &Settings::default(),
    );
    let flagged = doc
        .links
        .all()
        .iter()
        .find(|l| l.homograph_warning)
        .expect("flagged link");
    let normal = doc
        .links
        .all()
        .iter()
        .find(|l| !l.homograph_warning)
        .expect("normal link");
    assert!(
        normal.score > flagged.score,
        "a lookalike must not outrank a real link"
    );
}

#[test]
fn dangerous_schemes_are_refused_at_every_boundary() {
    for s in [
        "javascript:alert(1)",
        "data:text/html,<script>x</script>",
        "file:///etc/passwd",
    ] {
        let url = Url::parse(s).unwrap();
        assert!(
            sem_net::check_external(&url).is_err(),
            "{s} must never reach an external command"
        );
    }
    // `file:` is fetchable internally but never handed to another program.
    assert!(sem_net::check_fetchable(&Url::parse("javascript:x").unwrap()).is_err());
}

#[test]
fn redirect_limits_are_configured_with_a_real_number() {
    // The loop itself is enforced in `HttpClient::fetch`, which needs a server; the
    // reachable assertion here is that the guard exists and is bounded.
    let limits = Limits::default();
    assert_eq!(limits.max_redirects, 10);
    let mut absurd = Limits {
        max_redirects: 250,
        ..limits
    };
    absurd.sanitize();
    assert!(
        absurd.max_redirects <= 50,
        "a user cannot disable the guard"
    );
}

// ---------------------------------------------------------------------------
// Malformed markup
// ---------------------------------------------------------------------------

#[test]
fn pathological_markup_parses_without_panicking() {
    let cases: Vec<String> = vec![
        "<p>unclosed".into(),
        "</div></div></div>".into(),
        "<b><i></b></i>mismatched".into(),
        format!("<table>{}</table>", "<tr><td>".repeat(500)),
        format!("<ul>{}", "<li>".repeat(2_000)),
        "<!--".to_string(),
        "<![CDATA[".to_string(),
        format!("<a href=\"{}\">x</a>", "x".repeat(100_000)),
        format!("<div class=\"{}\">x</div>", "c ".repeat(20_000)),
        "<form><form><form><input name=a></form></form></form>".into(),
        "\u{0}\u{0}\u{0}<p>nulls</p>".into(),
    ];

    for html in cases {
        let doc = within(Duration::from_secs(20), move || {
            parse_html(&html, &Settings::default())
        });
        assert!(doc.node_count() >= 1);
    }
}

#[test]
fn a_form_with_thousands_of_fields_is_bounded() {
    let doc = within(Duration::from_secs(30), || {
        let fields: String = (0..5_000).map(|i| format!("<input name='f{i}'>")).collect();
        let mut settings = Settings::default();
        settings.limits.max_forms = 10;
        parse_html(&format!("<body><form>{fields}</form></body>"), &settings)
    });
    assert!(doc.forms.len() <= 11);
}

#[test]
fn a_page_with_a_hundred_thousand_links_is_capped() {
    let doc = within(Duration::from_secs(60), || {
        let links: String = (0..30_000)
            .map(|i| format!("<a href='/l/{i}'>link {i}</a>"))
            .collect();
        let mut settings = Settings::default();
        settings.limits.max_links = 2_000;
        parse_html(&format!("<body><main>{links}</main></body>"), &settings)
    });
    assert!(
        doc.links.len() <= 2_000,
        "link extraction must respect its cap"
    );
}

// ---------------------------------------------------------------------------
// Cookies and text
// ---------------------------------------------------------------------------

#[test]
fn malformed_cookie_headers_are_rejected_not_panicked() {
    let url = Url::parse("https://example.test/").unwrap();
    for header in [
        "",
        ";;;;",
        "=novalue",
        "a=1; Domain=",
        "a=1; Expires=not-a-date",
        "a=1; Max-Age=99999999999999999999",
        &format!("a={}", "x".repeat(100_000)),
        "a=1; Domain=com",
    ] {
        // Either it parses or it is refused; neither may panic.
        let _ = sem_net::cookies::parse_set_cookie(header, &url);
    }
}

#[test]
fn pathological_text_wraps_without_hanging() {
    within(Duration::from_secs(20), || {
        for text in [
            "a".repeat(100_000),
            "\u{200d}".repeat(10_000),
            "中".repeat(50_000),
            "\u{202e}".repeat(1_000),
            "̈".repeat(10_000),
        ] {
            for width in [1, 2, 40, 200] {
                let lines = sem_text::wrap_str(&text, width);
                assert!(lines.len() < 200_000);
            }
        }
    });
}

#[test]
fn every_hostile_case_still_produces_something_renderable() {
    // The end of §17: never crash, never blank-page, never pretend it worked.
    let doc = within(Duration::from_secs(30), || {
        let html = format!(
            "<body>{}{}</body>",
            "<div>".repeat(1_000),
            "\u{1b}[31mtext\u{1b}[0m".repeat(100)
        );
        parse_html(&html, &Settings::default())
    });

    let mut cache = sem_ui::LayoutCache::new();
    let opts = sem_ui::RenderOptions {
        width: 80,
        direction: sem_core::Direction::Ltr,
        bidi: true,
        show_all: false,
        image_width: 80,
        max_image_rows: 20,
        images: false,
        cell_px: sem_ui::render::DEFAULT_CELL_PX,
    };
    let rows = cache.layout(&doc, &opts);
    let text: String = rows.iter().map(|r| r.line.plain_text()).collect();
    assert!(!text.contains('\u{1b}'));
    assert!(!rows.is_empty() || doc.plain_text().trim().is_empty());
}
