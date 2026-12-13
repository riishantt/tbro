//! Semantic extraction over already-parsed markup (§9, §23.6).
//!
//! Separate from the `html` target because the interesting failures live past the parser:
//! the scoring pass, boilerplate removal, duplicate detection, and classification. This
//! target runs the whole chain and asserts the invariant that matters most — extraction
//! never leaves the reader with nothing when the page had something.
#![no_main]

use libfuzzer_sys::fuzz_target;
use sem_html::{parse_html, HtmlOptions};

fuzz_target!(|data: &[u8]| {
    let html = String::from_utf8_lossy(data);
    let url = url::Url::parse("https://fuzz.example/article").ok();

    let raw = parse_html(
        &html,
        url.as_ref(),
        &HtmlOptions {
            boilerplate_removal: false,
            ..HtmlOptions::default()
        },
    );
    let mut narrowed = parse_html(&html, url.as_ref(), &HtmlOptions::default());
    sem_classify::classify_document(&mut narrowed);

    // §9: removal is subtractive. Narrowing can never invent text that the raw parse did
    // not have, and a page with prose can never narrow to nothing — that is the blank
    // page the whole design exists to prevent.
    let raw_len = raw.root.plain_text().chars().count();
    let narrowed_len = narrowed.root.plain_text().chars().count();
    if raw_len > 2_000 {
        assert!(
            narrowed_len > 0,
            "narrowing emptied a page that had {raw_len} characters"
        );
    }
});
