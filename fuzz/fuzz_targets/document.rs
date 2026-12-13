//! The non-HTML adapters (§7, §23.6).
//!
//! Markdown, plain text, and feeds share the contract every adapter has: never fail for
//! bad input, never lose reading order, and never emit text that did not pass the
//! sanitizer. One target covers all three because they take the same shape of input.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    // The first byte chooses the adapter, so one corpus feeds all three without the
    // fuzzer having to rediscover each format's magic from scratch.
    let Some((selector, rest)) = data.split_first() else {
        return;
    };
    let input = String::from_utf8_lossy(rest);
    let url = url::Url::parse("https://fuzz.example/feed").ok();

    let doc = match selector % 3 {
        0 => sem_doc::parse_markdown(&input, url.as_ref()),
        1 => sem_doc::parse_text(&input, url.as_ref()),
        // `None` means "these bytes are not a feed", which is an answer, not a fault.
        _ => match sem_doc::parse_feed(rest, url.as_ref()) {
            Some(doc) => doc,
            None => return,
        },
    };

    assert!(
        !doc.root.plain_text().contains('\u{1b}'),
        "an escape reached the tree"
    );
    assert!(
        !doc.title.as_str().contains('\u{1b}'),
        "an escape reached the title"
    );
});
