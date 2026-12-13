//! Tolerant HTML parsing (§8, §23.6).
//!
//! `parse_html` is infallible by contract: malformed markup, a hit resource guard, and an
//! empty body all produce a document that *says so*. Any panic is a bug, and so is a
//! document whose text was never sanitized.
#![no_main]

use libfuzzer_sys::fuzz_target;
use sem_html::{parse_html, HtmlOptions};

fuzz_target!(|data: &[u8]| {
    let html = String::from_utf8_lossy(data);
    let url = url::Url::parse("https://fuzz.example/page").ok();
    let opts = HtmlOptions::default();

    let doc = parse_html(&html, url.as_ref(), &opts);

    // Whatever came out, it is renderable: no escape sequence survived anywhere in the
    // tree, in a title, or in a link label.
    let text = doc.root.plain_text();
    assert!(!text.contains('\u{1b}'), "an escape reached the tree");
    assert!(!doc.title.as_str().contains('\u{1b}'), "an escape reached the title");

    // §8: extraction that narrows must be reversible, so `--raw` and the filter report
    // both have something to show. Parsing the same bytes twice must agree.
    let again = parse_html(&html, url.as_ref(), &opts);
    assert_eq!(
        doc.root.count(),
        again.root.count(),
        "parsing is not deterministic"
    );
});
