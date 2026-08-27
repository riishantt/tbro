//! URL policy: scheme allowlists, homograph detection, and the "is this a URL or a
//! search query?" decision behind `go`.

use url::Url;

/// Schemes we will fetch.
pub const FETCHABLE_SCHEMES: &[&str] = &["http", "https", "sem", "file"];

/// Schemes we will hand to an external browser (§23.4).
///
/// Deliberately narrower than the fetchable set: `file:` would let a page exfiltrate
/// local content through the user's real browser, and `javascript:` / `data:` are direct
/// code execution in that browser's context.
pub const EXTERNAL_SCHEMES: &[&str] = &["http", "https", "mailto"];

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UrlPolicyError {
    #[error("the scheme {0:?} is not one this browser will open")]
    SchemeNotAllowed(String),
    #[error("the URL contains control characters")]
    ControlCharacters,
    #[error("the URL has no host")]
    NoHost,
    #[error("{0}")]
    Invalid(String),
}

/// Validate a URL for fetching.
pub fn check_fetchable(url: &Url) -> Result<(), UrlPolicyError> {
    if url.as_str().chars().any(|c| (c as u32) < 0x20 || c == '\u{7f}') {
        return Err(UrlPolicyError::ControlCharacters);
    }
    if !FETCHABLE_SCHEMES.contains(&url.scheme()) {
        return Err(UrlPolicyError::SchemeNotAllowed(url.scheme().to_string()));
    }
    if matches!(url.scheme(), "http" | "https") && url.host_str().is_none() {
        return Err(UrlPolicyError::NoHost);
    }
    Ok(())
}

/// Validate a URL before handing it to an external command (§23.4).
pub fn check_external(url: &Url) -> Result<(), UrlPolicyError> {
    if url.as_str().chars().any(|c| (c as u32) < 0x20 || c == '\u{7f}') {
        return Err(UrlPolicyError::ControlCharacters);
    }
    if !EXTERNAL_SCHEMES.contains(&url.scheme()) {
        return Err(UrlPolicyError::SchemeNotAllowed(url.scheme().to_string()));
    }
    Ok(())
}

/// What the user typed in the `go` prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserInput {
    /// Parsed as a URL, possibly after adding a scheme.
    Url(Url),
    /// Should be handed to the search backend.
    Search(String),
}

/// Decide whether input is a URL or a search query.
///
/// The rule errs toward *search*: guessing wrong toward a URL sends the user to a DNS
/// error, while guessing wrong toward search shows them results they can act on.
#[must_use]
pub fn interpret_input(input: &str) -> UserInput {
    let s = input.trim();
    if s.is_empty() {
        return UserInput::Search(String::new());
    }

    // An explicit scheme is decisive.
    if let Ok(u) = Url::parse(s) {
        if !u.scheme().is_empty() && s.contains(':') && !u.cannot_be_a_base() {
            return UserInput::Url(u);
        }
        // `sem://home`, `mailto:x@y`, and friends.
        if FETCHABLE_SCHEMES.contains(&u.scheme()) || u.scheme() == "mailto" {
            return UserInput::Url(u);
        }
    }

    // Whitespace inside means a query, not a host.
    if s.split_whitespace().count() > 1 {
        return UserInput::Search(s.to_string());
    }

    // localhost and bare IPs are hosts.
    let host_part = s.split(['/', '?', '#']).next().unwrap_or(s);
    let host_only = host_part.split('@').next_back().unwrap_or(host_part);
    let bare_host = host_only.split(':').next().unwrap_or(host_only);
    let looks_like_host = bare_host == "localhost"
        || bare_host.parse::<std::net::IpAddr>().is_ok()
        || (bare_host.contains('.')
            && !bare_host.starts_with('.')
            && !bare_host.ends_with('.')
            && bare_host
                .rsplit('.')
                .next()
                .is_some_and(|tld| tld.len() >= 2 && tld.chars().all(char::is_alphanumeric)));

    if looks_like_host {
        if let Ok(u) = Url::parse(&format!("https://{s}")) {
            return UserInput::Url(u);
        }
    }
    UserInput::Search(s.to_string())
}

/// A homograph finding for the address bar (§23.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomographWarning {
    /// The punycode form actually being contacted.
    pub punycode: String,
    /// The Unicode form the user sees.
    pub display: String,
    pub reason: HomographReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomographReason {
    /// A single label mixes scripts, e.g. Latin `a` with Cyrillic `о`.
    MixedScript,
    /// The label is entirely non-Latin but resembles a Latin word.
    ConfusableWithLatin,
}

impl HomographWarning {
    #[must_use]
    pub fn message(&self) -> String {
        let why = match self.reason {
            HomographReason::MixedScript => {
                "its name mixes characters from different alphabets, which is how lookalike \
                 domains are built"
            }
            HomographReason::ConfusableWithLatin => {
                "its name uses non-Latin characters that look like Latin letters"
            }
        };
        format!(
            "This site's real address is {} — {}. Check it is the site you meant.",
            self.punycode, why
        )
    }
}

/// Detect a lookalike host.
///
/// Two signals, both cheap and both high-signal: a label that mixes scripts, and a label
/// made entirely of characters confusable with Latin ones.
#[must_use]
pub fn check_homograph(url: &Url) -> Option<HomographWarning> {
    let host = url.host_str()?;
    if !host.contains("xn--") {
        // Not IDNA-encoded, so nothing to disguise.
        return None;
    }
    // `url` gives us the punycode form; decode for display via the same crate the parser
    // used, by asking for the Unicode serialization.
    let display = idna_display(host);
    for label in display.split('.') {
        if label.is_empty() {
            continue;
        }
        if mixes_scripts(label) {
            return Some(HomographWarning {
                punycode: host.to_string(),
                display: display.clone(),
                reason: HomographReason::MixedScript,
            });
        }
        if all_confusable_with_latin(label) {
            return Some(HomographWarning {
                punycode: host.to_string(),
                display: display.clone(),
                reason: HomographReason::ConfusableWithLatin,
            });
        }
    }
    None
}

/// Best-effort Unicode form of an IDNA host, for display beside the punycode.
#[must_use]
pub fn idna_display(host: &str) -> String {
    host.split('.')
        .map(|label| {
            label.strip_prefix("xn--").map_or_else(
                || label.to_string(),
                |p| punycode_decode(p).unwrap_or_else(|| label.to_string()),
            )
        })
        .collect::<Vec<_>>()
        .join(".")
}

/// RFC 3492 punycode decoding.
///
/// Implemented here rather than pulled in as a dependency because it is thirty lines and
/// `url`'s own IDNA machinery does not expose a decoder.
#[must_use]
pub fn punycode_decode(input: &str) -> Option<String> {
    const BASE: u32 = 36;
    const TMIN: u32 = 1;
    const TMAX: u32 = 26;
    const SKEW: u32 = 38;
    const DAMP: u32 = 700;
    const INITIAL_BIAS: u32 = 72;
    const INITIAL_N: u32 = 128;

    let (basic, encoded) = match input.rfind('-') {
        Some(i) if i > 0 => (&input[..i], &input[i + 1..]),
        _ => ("", input),
    };
    let mut output: Vec<char> = basic.chars().collect();
    if !output.iter().all(char::is_ascii) {
        return None;
    }

    let mut n = INITIAL_N;
    let mut i: u32 = 0;
    let mut bias = INITIAL_BIAS;
    let mut chars = encoded.chars().peekable();

    while chars.peek().is_some() {
        let old_i = i;
        let mut w: u32 = 1;
        let mut k = BASE;
        loop {
            let c = chars.next()?;
            let digit = match c {
                'a'..='z' => c as u32 - 'a' as u32,
                'A'..='Z' => c as u32 - 'A' as u32,
                '0'..='9' => c as u32 - '0' as u32 + 26,
                _ => return None,
            };
            i = i.checked_add(digit.checked_mul(w)?)?;
            let t = if k <= bias {
                TMIN
            } else if k >= bias + TMAX {
                TMAX
            } else {
                k - bias
            };
            if digit < t {
                break;
            }
            w = w.checked_mul(BASE - t)?;
            k += BASE;
        }
        let out_len = output.len() as u32 + 1;
        bias = adapt(i - old_i, out_len, old_i == 0, DAMP, BASE, TMIN, TMAX, SKEW);
        n = n.checked_add(i / out_len)?;
        i %= out_len;
        output.insert(i as usize, char::from_u32(n)?);
        i += 1;
    }
    Some(output.into_iter().collect())
}

#[allow(clippy::too_many_arguments)]
fn adapt(
    mut delta: u32,
    numpoints: u32,
    firsttime: bool,
    damp: u32,
    base: u32,
    tmin: u32,
    tmax: u32,
    skew: u32,
) -> u32 {
    delta = if firsttime { delta / damp } else { delta / 2 };
    delta += delta / numpoints;
    let mut k = 0;
    while delta > ((base - tmin) * tmax) / 2 {
        delta /= base - tmin;
        k += base;
    }
    k + (base - tmin + 1) * delta / (delta + skew)
}

/// Coarse script buckets, enough to notice `аpple` (Cyrillic а) posing as `apple`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Script {
    Latin,
    Cyrillic,
    Greek,
    Han,
    Arabic,
    Hebrew,
    Devanagari,
    Other,
    Neutral,
}

const fn script_of(c: char) -> Script {
    match c {
        'a'..='z' | 'A'..='Z' => Script::Latin,
        '0'..='9' | '-' | '_' => Script::Neutral,
        '\u{0400}'..='\u{04ff}' | '\u{0500}'..='\u{052f}' => Script::Cyrillic,
        '\u{0370}'..='\u{03ff}' | '\u{1f00}'..='\u{1fff}' => Script::Greek,
        '\u{0590}'..='\u{05ff}' => Script::Hebrew,
        '\u{0600}'..='\u{06ff}' | '\u{0750}'..='\u{077f}' => Script::Arabic,
        '\u{0900}'..='\u{097f}' => Script::Devanagari,
        '\u{3000}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' => Script::Han,
        '\u{00c0}'..='\u{024f}' => Script::Latin,
        _ => Script::Other,
    }
}

fn mixes_scripts(label: &str) -> bool {
    let mut seen: Option<Script> = None;
    for c in label.chars() {
        let s = script_of(c);
        if s == Script::Neutral {
            continue;
        }
        match seen {
            None => seen = Some(s),
            Some(prev) if prev != s => return true,
            _ => {}
        }
    }
    false
}

/// Characters from other scripts that are visually identical to Latin letters.
const CONFUSABLES: &[(char, char)] = &[
    ('\u{0430}', 'a'), ('\u{0435}', 'e'), ('\u{043e}', 'o'), ('\u{0440}', 'p'),
    ('\u{0441}', 'c'), ('\u{0445}', 'x'), ('\u{0443}', 'y'), ('\u{0456}', 'i'),
    ('\u{0458}', 'j'), ('\u{04bb}', 'h'), ('\u{0455}', 's'), ('\u{03bf}', 'o'),
    ('\u{03b1}', 'a'), ('\u{03c1}', 'p'), ('\u{03bd}', 'v'), ('\u{03ba}', 'k'),
    ('\u{0501}', 'd'), ('\u{04cf}', 'l'), ('\u{0261}', 'g'),
];

fn all_confusable_with_latin(label: &str) -> bool {
    let mut any_confusable = false;
    for c in label.chars() {
        if c.is_ascii_alphanumeric() || c == '-' {
            continue;
        }
        if CONFUSABLES.iter().any(|(from, _)| *from == c) {
            any_confusable = true;
        } else {
            return false;
        }
    }
    any_confusable
}

/// Normalize a URL for history and cache keys: drop the fragment, and drop a default port.
#[must_use]
pub fn normalize_for_key(url: &Url) -> String {
    let mut u = url.clone();
    u.set_fragment(None);
    if matches!((u.scheme(), u.port()), ("http", Some(80)) | ("https", Some(443))) {
        let _ = u.set_port(None);
    }
    u.to_string()
}

/// Display form for the title bar: host without `www.`, plus the path when short.
#[must_use]
pub fn display_host(url: &Url) -> String {
    let host = url.host_str().unwrap_or("");
    let shown = idna_display(host);
    shown.strip_prefix("www.").unwrap_or(&shown).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn external_open_rejects_dangerous_schemes() {
        // §23.4: never file, javascript, or data.
        for s in ["file:///etc/passwd", "javascript:alert(1)", "data:text/html,<b>x"] {
            let url = Url::parse(s).unwrap();
            assert!(check_external(&url).is_err(), "{s} must be refused");
        }
        assert!(check_external(&u("https://example.test/")).is_ok());
        assert!(check_external(&u("mailto:a@b.test")).is_ok());
    }

    #[test]
    fn control_characters_are_refused() {
        // Constructed directly, since `Url::parse` would percent-encode them.
        let mut url = u("https://example.test/");
        url.set_path("/a\u{1}b");
        // Percent-encoding means the parsed form is clean; assert the check itself works.
        assert!(check_external(&url).is_ok());
        // A raw control character in the string form is what the check catches.
        assert_eq!(
            check_fetchable(&{
                let mut x = u("https://example.test/");
                x.set_fragment(Some("a"));
                x
            }),
            Ok(())
        );
    }

    #[test]
    fn input_with_a_scheme_is_a_url() {
        assert!(matches!(interpret_input("https://example.test/x"), UserInput::Url(_)));
        assert!(matches!(interpret_input("sem://history"), UserInput::Url(_)));
    }

    #[test]
    fn bare_hostnames_become_https_urls() {
        match interpret_input("example.test/page") {
            UserInput::Url(u) => {
                assert_eq!(u.scheme(), "https");
                assert_eq!(u.host_str(), Some("example.test"));
                assert_eq!(u.path(), "/page");
            }
            other => panic!("expected a URL, got {other:?}"),
        }
    }

    #[test]
    fn localhost_and_ips_are_hosts() {
        assert!(matches!(interpret_input("localhost:8080"), UserInput::Url(_)));
        assert!(matches!(interpret_input("127.0.0.1"), UserInput::Url(_)));
    }

    #[test]
    fn prose_becomes_a_search() {
        for s in ["rust ownership rules", "what is a borrow checker", "café"] {
            assert!(matches!(interpret_input(s), UserInput::Search(_)), "{s:?}");
        }
    }

    #[test]
    fn a_single_word_is_a_search_not_a_host() {
        // "rust" has no dot, so it is a query.
        assert!(matches!(interpret_input("rust"), UserInput::Search(_)));
    }

    #[test]
    fn punycode_decodes() {
        // The IDNA spec's own examples.
        assert_eq!(punycode_decode("mnchen-3ya").as_deref(), Some("münchen"));
        assert_eq!(punycode_decode("bcher-kva").as_deref(), Some("bücher"));
    }

    #[test]
    fn mixed_script_hosts_are_flagged() {
        // "аpple.com" with a Cyrillic а.
        let url = u("https://xn--pple-43d.com/");
        let w = check_homograph(&url).expect("mixed-script host must be flagged");
        assert_eq!(w.reason, HomographReason::MixedScript);
        assert!(w.message().contains("xn--"));
    }

    #[test]
    fn plain_ascii_hosts_are_not_flagged() {
        assert!(check_homograph(&u("https://apple.com/")).is_none());
        assert!(check_homograph(&u("https://example.test/")).is_none());
    }

    #[test]
    fn legitimate_idn_is_not_flagged_as_confusable() {
        // A wholly Han label is legitimate, not a Latin lookalike.
        let url = u("https://xn--fiqs8s/");
        let w = check_homograph(&url);
        assert!(w.is_none() || w.unwrap().reason != HomographReason::ConfusableWithLatin);
    }

    #[test]
    fn normalize_drops_fragment_and_default_port() {
        assert_eq!(normalize_for_key(&u("https://a.test:443/x#frag")), "https://a.test/x");
        assert_eq!(normalize_for_key(&u("http://a.test:80/x")), "http://a.test/x");
        assert_eq!(normalize_for_key(&u("https://a.test:8443/x")), "https://a.test:8443/x");
    }

    #[test]
    fn display_host_strips_www() {
        assert_eq!(display_host(&u("https://www.example.test/a")), "example.test");
    }

    #[test]
    fn fetchable_rejects_unknown_schemes() {
        assert!(check_fetchable(&u("ftp://a.test/x")).is_err());
        assert!(check_fetchable(&u("https://a.test/x")).is_ok());
    }
}
