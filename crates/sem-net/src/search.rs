//! Search backends (§15.1).
//!
//! Google actively blocks non-JS clients, so a Google default would fail on day one. The
//! browser ships several backends that work without JavaScript, detects a blocked or
//! CAPTCHA'd response, and suggests switching.

use url::Url;
// `write!` into a `String` never fails; the results are discarded deliberately.
use std::fmt::Write as _;

/// One result extracted from a search page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchResult {
    pub title: String,
    pub url: Url,
    pub snippet: Option<String>,
}

/// A search engine this browser can actually use.
pub trait SearchBackend: Send + Sync {
    /// Stable identifier used in config.
    fn id(&self) -> &'static str;
    /// Name shown in the UI.
    fn name(&self) -> &'static str;
    /// Build the query URL.
    fn query_url(&self, query: &str) -> Result<Url, SearchError>;
    /// Does this backend work without JavaScript? All shipped ones do; the trait carries
    /// it so a user-added backend can be honest.
    fn works_without_js(&self) -> bool {
        true
    }
    /// Recognise a block or CAPTCHA page from the response body.
    fn is_blocked_response(&self, body_text: &str) -> bool {
        let t = body_text.to_ascii_lowercase();
        t.contains("unusual traffic")
            || t.contains("are you a robot")
            || t.contains("captcha")
            || t.contains("verify you are human")
            || t.contains("access denied")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SearchError {
    #[error("the search query is empty")]
    EmptyQuery,
    #[error("the custom search template must contain {{query}}")]
    TemplateMissingPlaceholder,
    #[error("the search URL is not valid: {0}")]
    BadUrl(String),
    #[error("no search backend named {0:?}")]
    UnknownBackend(String),
}

/// Percent-encode a query for a URL query component.
#[must_use]
pub fn encode_query(q: &str) -> String {
    let mut out = String::with_capacity(q.len() + 8);
    for b in q.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char);
            }
            b' ' => out.push('+'),
            _ => {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
}

/// A backend defined entirely by a URL template. Every shipped backend is one of these,
/// which is what makes "add your own" a config line rather than a code change.
#[derive(Debug, Clone)]
pub struct TemplateBackend {
    id: &'static str,
    name: &'static str,
    template: String,
}

impl TemplateBackend {
    #[must_use]
    pub fn new(id: &'static str, name: &'static str, template: impl Into<String>) -> Self {
        Self {
            id,
            name,
            template: template.into(),
        }
    }
}

impl SearchBackend for TemplateBackend {
    fn id(&self) -> &'static str {
        self.id
    }

    fn name(&self) -> &'static str {
        self.name
    }

    fn query_url(&self, query: &str) -> Result<Url, SearchError> {
        let q = query.trim();
        if q.is_empty() {
            return Err(SearchError::EmptyQuery);
        }
        if !self.template.contains("{query}") {
            return Err(SearchError::TemplateMissingPlaceholder);
        }
        let url = self.template.replace("{query}", &encode_query(q));
        Url::parse(&url).map_err(|e| SearchError::BadUrl(e.to_string()))
    }
}

/// The shipped backends.
///
/// Each one is a no-JavaScript endpoint, verified by hand. Google is absent on purpose:
/// it blocks clients like this one, and shipping a default that fails is worse than not
/// shipping it.
#[must_use]
pub fn builtin_backends() -> Vec<TemplateBackend> {
    vec![
        TemplateBackend::new(
            "duckduckgo",
            "DuckDuckGo",
            "https://html.duckduckgo.com/html/?q={query}",
        ),
        TemplateBackend::new(
            "brave",
            "Brave Search",
            "https://search.brave.com/search?q={query}",
        ),
        TemplateBackend::new(
            "startpage",
            "Startpage",
            "https://www.startpage.com/sp/search?query={query}",
        ),
        TemplateBackend::new(
            "marginalia",
            "Marginalia",
            "https://search.marginalia.nu/search?query={query}",
        ),
        TemplateBackend::new(
            "mojeek",
            "Mojeek",
            "https://www.mojeek.com/search?q={query}",
        ),
        TemplateBackend::new("searxng", "SearXNG", "https://searx.be/search?q={query}"),
        TemplateBackend::new(
            "wikipedia",
            "Wikipedia",
            "https://en.wikipedia.org/w/index.php?search={query}",
        ),
        TemplateBackend::new(
            "lite",
            "DuckDuckGo Lite",
            "https://lite.duckduckgo.com/lite/?q={query}",
        ),
    ]
}

/// The registry the engine holds.
#[derive(Debug)]
pub struct SearchRegistry {
    backends: Vec<TemplateBackend>,
    custom: Option<TemplateBackend>,
    active: String,
}

impl SearchRegistry {
    #[must_use]
    pub fn new(active: &str, custom_template: Option<&str>) -> Self {
        let custom = custom_template
            .filter(|t| !t.trim().is_empty())
            .map(|t| TemplateBackend::new("custom", "Custom", t));
        Self {
            backends: builtin_backends(),
            custom,
            active: active.to_string(),
        }
    }

    #[must_use]
    pub fn active(&self) -> &dyn SearchBackend {
        self.get(&self.active).unwrap_or_else(|| {
            // A config naming a backend we do not have falls back rather than failing.
            self.backends.first().map_or_else(
                || unreachable!("builtin backend list is never empty"),
                |b| b as &dyn SearchBackend,
            )
        })
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<&dyn SearchBackend> {
        if id == "custom" {
            return self.custom.as_ref().map(|b| b as &dyn SearchBackend);
        }
        self.backends
            .iter()
            .find(|b| b.id() == id)
            .map(|b| b as &dyn SearchBackend)
    }

    pub fn set_active(&mut self, id: &str) -> Result<(), SearchError> {
        if self.get(id).is_none() {
            return Err(SearchError::UnknownBackend(id.to_string()));
        }
        self.active = id.to_string();
        Ok(())
    }

    #[must_use]
    pub fn active_id(&self) -> &str {
        &self.active
    }

    /// All selectable backends, for the settings page.
    #[must_use]
    pub fn all(&self) -> Vec<(&str, &str)> {
        let mut v: Vec<(&str, &str)> = self.backends.iter().map(|b| (b.id(), b.name())).collect();
        if let Some(c) = &self.custom {
            v.push((c.id(), c.name()));
        }
        v
    }

    /// The backend to suggest when the current one is blocked.
    #[must_use]
    pub fn suggest_alternative(&self) -> Option<&dyn SearchBackend> {
        self.backends
            .iter()
            .find(|b| b.id() != self.active)
            .map(|b| b as &dyn SearchBackend)
    }

    pub fn query(&self, q: &str) -> Result<Url, SearchError> {
        self.active().query_url(q)
    }
}

impl Default for SearchRegistry {
    fn default() -> Self {
        Self::new("duckduckgo", None)
    }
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
    use super::*;

    #[test]
    fn every_builtin_backend_produces_a_valid_url() {
        for b in builtin_backends() {
            let u = b
                .query_url("rust ownership")
                .unwrap_or_else(|e| panic!("{} failed to build a query URL: {e}", b.id()));
            assert!(u.scheme() == "https", "{} must use https", b.id());
            assert!(u.query().unwrap_or_default().contains("rust"), "{}", b.id());
            assert!(b.works_without_js());
        }
    }

    #[test]
    fn google_is_deliberately_absent() {
        // §15.1: it blocks non-JS clients, so a Google default fails on day one.
        assert!(
            !builtin_backends().iter().any(|b| b.id().contains("google")),
            "shipping a backend that cannot work would be dishonest"
        );
    }

    #[test]
    fn query_encoding_handles_spaces_and_unicode() {
        assert_eq!(encode_query("a b"), "a+b");
        assert_eq!(encode_query("c++"), "c%2B%2B");
        assert_eq!(encode_query("café"), "caf%C3%A9");
        assert_eq!(encode_query("所有权"), "%E6%89%80%E6%9C%89%E6%9D%83");
    }

    #[test]
    fn empty_queries_are_rejected() {
        let b = &builtin_backends()[0];
        assert_eq!(b.query_url("   "), Err(SearchError::EmptyQuery));
    }

    #[test]
    fn custom_template_must_have_a_placeholder() {
        let b = TemplateBackend::new("custom", "Custom", "https://x.test/search");
        assert_eq!(
            b.query_url("q"),
            Err(SearchError::TemplateMissingPlaceholder)
        );
        let ok = TemplateBackend::new("custom", "Custom", "https://x.test/s?q={query}");
        assert_eq!(
            ok.query_url("rust").unwrap().as_str(),
            "https://x.test/s?q=rust"
        );
    }

    #[test]
    fn registry_resolves_the_active_backend() {
        let mut r = SearchRegistry::new("brave", None);
        assert_eq!(r.active().id(), "brave");
        r.set_active("marginalia").unwrap();
        assert_eq!(r.active().id(), "marginalia");
        assert!(r.set_active("nonesuch").is_err());
    }

    #[test]
    fn unknown_active_backend_falls_back_rather_than_failing() {
        let r = SearchRegistry::new("does-not-exist", None);
        assert!(r.query("rust").is_ok());
    }

    #[test]
    fn custom_backend_is_selectable_only_when_configured() {
        let r = SearchRegistry::new("duckduckgo", None);
        assert!(r.get("custom").is_none());
        let r = SearchRegistry::new("custom", Some("https://x.test/?q={query}"));
        assert_eq!(r.active().id(), "custom");
        assert_eq!(r.query("a").unwrap().as_str(), "https://x.test/?q=a");
    }

    #[test]
    fn blocked_responses_are_detected() {
        let b = &builtin_backends()[0];
        for body in [
            "Our systems have detected unusual traffic",
            "Please complete the CAPTCHA to continue",
            "Verify you are human",
        ] {
            assert!(b.is_blocked_response(body), "{body:?}");
        }
        assert!(!b.is_blocked_response("10 results for rust ownership"));
    }

    #[test]
    fn an_alternative_is_always_suggestible() {
        let r = SearchRegistry::new("duckduckgo", None);
        let alt = r.suggest_alternative().unwrap();
        assert_ne!(alt.id(), "duckduckgo");
    }
}
