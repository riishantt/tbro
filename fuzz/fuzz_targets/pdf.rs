//! PDF parsing (§23.6).
//!
//! PDFs are the most hostile format the browser opens: an object graph with cycles, a
//! cross-reference table that can point anywhere, and streams that decompress. The
//! contract is that a merely *bad* PDF yields a document saying so, and only a build
//! without PDF support yields an error.
#![no_main]

use libfuzzer_sys::fuzz_target;
use sem_pdf::{parse_pdf, PdfOptions};

fuzz_target!(|data: &[u8]| {
    let url = url::Url::parse("https://fuzz.example/doc.pdf").ok();
    // A low page cap: the point is to reach the parser often, not to spend the run
    // rendering one adversarially long document.
    let opts = PdfOptions {
        max_pages: 16,
        ocr: false,
    };
    // `Err` means only "this build has no PDF support at all", which is not a finding.
    if let Ok(doc) = parse_pdf(data, url.as_ref(), &opts) {
        assert!(
            !doc.root.plain_text().contains('\u{1b}'),
            "an escape reached the tree"
        );
    }
});
