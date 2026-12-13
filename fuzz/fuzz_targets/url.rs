//! URL interpretation and policy (§14, §23.6).
//!
//! Everything typed into the address bar reaches `interpret_input`, which must decide
//! between a URL, a search, and a file path without ever panicking — and the two policy
//! gates below are what stop `file:` and `javascript:` from being navigable at all.
#![no_main]

use libfuzzer_sys::fuzz_target;
use sem_net::urls;

fuzz_target!(|data: &[u8]| {
    let input = String::from_utf8_lossy(data);
    let parsed = urls::interpret_input(&input);

    // The dangerous schemes must stay refused however they are spelled.
    if let Ok(url) = url::Url::parse(&input) {
        let scheme = url.scheme().to_ascii_lowercase();
        if matches!(scheme.as_str(), "javascript" | "data" | "blob") {
            assert!(
                urls::check_fetchable(&url).is_err(),
                "a {scheme} URL was reported as fetchable"
            );
        }

        // Display forms are shown to the reader, so they are sanitizer input too.
        let shown = urls::display_host(&url);
        assert!(!shown.contains('\u{1b}'), "an escape reached a displayed host");
        let _ = urls::idna_display(url.host_str().unwrap_or_default());
        let _ = urls::check_homograph(&url);
        let _ = urls::normalize_for_key(&url);
        let _ = urls::check_external(&url);
    }

    // Interpretation is a pure decision and must be stable.
    let again = urls::interpret_input(&input);
    assert_eq!(
        format!("{parsed:?}"),
        format!("{again:?}"),
        "interpreting the same input twice disagreed"
    );
});
