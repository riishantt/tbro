//! `Set-Cookie` parsing (§23.6).
//!
//! Cookie headers are attacker-controlled by definition, and the parser decides domain
//! scope — the one field where a mistake sends a session cookie to the wrong host.
#![no_main]

use libfuzzer_sys::fuzz_target;
use sem_net::cookies::{parse_http_date, parse_set_cookie};

fuzz_target!(|data: &[u8]| {
    let header = String::from_utf8_lossy(data);
    let url = match url::Url::parse("https://sub.example.com/path/page") {
        Ok(u) => u,
        Err(_) => return,
    };

    if let Ok(cookie) = parse_set_cookie(&header, &url) {
        // The scope rule: a cookie may be set for its own host or a parent domain, never
        // for an unrelated one and never for a public suffix.
        let host = url.host_str().unwrap_or_default();
        assert!(
            host == cookie.domain || host.ends_with(&format!(".{}", cookie.domain)),
            "a cookie for {:?} was accepted from {host:?}",
            cookie.domain
        );
        assert!(
            cookie.domain != "com" && cookie.domain != "example",
            "a cookie was accepted for a public suffix: {:?}",
            cookie.domain
        );
    }

    let _ = parse_http_date(&header);
});
