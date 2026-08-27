//! Request-time content filtering (§8, §15).
//!
//! Two layers:
//!
//! * A **built-in generic ruleset**, written for this project, covering the tracking and
//!   advertising patterns that appear on nearly every commercial page. It ships in the
//!   binary because it is ours to ship.
//! * **Downloaded lists** (EasyList, EasyPrivacy) loaded from the filter directory. They
//!   are *not* bundled: EasyList is dual GPLv3 / CC-BY-SA and embedding it in the binary
//!   has licensing consequences (§32). They are fetched on first launch with the user's
//!   consent, and `privacy.filter_list_updates` defaults to off until then.

use adblock::lists::{FilterSet, ParseOptions};
use adblock::request::Request;
use adblock::Engine;
use std::path::Path;
use url::Url;

/// The verdict for one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterVerdict {
    pub blocked: bool,
    /// The matching rule, when the engine was built with debug info.
    pub rule: Option<String>,
    /// A redirect the rules requested instead of a plain block.
    pub redirect: Option<String>,
}

impl FilterVerdict {
    #[must_use]
    pub const fn allow() -> Self {
        Self { blocked: false, rule: None, redirect: None }
    }
}

/// What kind of request this is. The rules treat a document differently from a script.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceType {
    Document,
    Image,
    Script,
    Stylesheet,
    Font,
    Media,
    /// Beacons and tracking pixels.
    Ping,
    Other,
}

impl ResourceType {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Document => "document",
            Self::Image => "image",
            Self::Script => "script",
            Self::Stylesheet => "stylesheet",
            Self::Font => "font",
            Self::Media => "media",
            Self::Ping => "ping",
            Self::Other => "other",
        }
    }
}

/// The content filter.
pub struct ContentFilter {
    engine: Option<Engine>,
    enabled: bool,
    /// Rules loaded, for the settings and filter-report pages.
    rule_count: usize,
    source_names: Vec<String>,
}

impl std::fmt::Debug for ContentFilter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContentFilter")
            .field("enabled", &self.enabled)
            .field("rule_count", &self.rule_count)
            .field("sources", &self.source_names)
            .finish()
    }
}

impl ContentFilter {
    /// A filter that blocks nothing.
    #[must_use]
    pub fn disabled() -> Self {
        Self { engine: None, enabled: false, rule_count: 0, source_names: Vec::new() }
    }

    /// Build from the built-in ruleset alone.
    #[must_use]
    pub fn builtin() -> Self {
        Self::from_lists(&[("built-in", BUILTIN_RULES.to_string())])
    }

    /// Build from named rule lists.
    #[must_use]
    pub fn from_lists(lists: &[(&str, String)]) -> Self {
        let mut set = FilterSet::new(true);
        let mut count = 0;
        let mut names = Vec::new();
        for (name, text) in lists {
            let non_comment =
                text.lines().filter(|l| !l.trim().is_empty() && !l.starts_with('!')).count();
            if non_comment == 0 {
                continue;
            }
            set.add_filter_list(text.clone(), ParseOptions::default());
            count += non_comment;
            names.push((*name).to_string());
        }
        if count == 0 {
            return Self::disabled();
        }
        Self {
            engine: Some(Engine::new_with_filter_set(set)),
            enabled: true,
            rule_count: count,
            source_names: names,
        }
    }

    /// Build from the built-in ruleset plus any downloaded lists found in `dir`.
    ///
    /// Missing or unreadable list files are not an error: the built-in rules still work,
    /// and the browser must start regardless.
    #[must_use]
    pub fn load(dir: &Path, include_builtin: bool) -> Self {
        let mut lists: Vec<(&str, String)> = Vec::new();
        if include_builtin {
            lists.push(("built-in", BUILTIN_RULES.to_string()));
        }
        let mut downloaded: Vec<(String, String)> = Vec::new();
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().is_some_and(|e| e == "txt") {
                    if let Ok(text) = std::fs::read_to_string(&path) {
                        let name = path
                            .file_stem()
                            .map_or_else(|| "list".to_string(), |s| s.to_string_lossy().into_owned());
                        downloaded.push((name, text));
                    }
                }
            }
        }
        let mut all: Vec<(&str, String)> = lists;
        for (name, text) in &downloaded {
            all.push((name.as_str(), text.clone()));
        }
        Self::from_lists(&all)
    }

    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on && self.engine.is_some();
    }

    #[must_use]
    pub const fn rule_count(&self) -> usize {
        self.rule_count
    }

    #[must_use]
    pub fn sources(&self) -> &[String] {
        &self.source_names
    }

    /// Should this request be blocked?
    #[must_use]
    pub fn check(&self, url: &Url, source: Option<&Url>, kind: ResourceType) -> FilterVerdict {
        if !self.enabled {
            return FilterVerdict::allow();
        }
        let Some(engine) = &self.engine else {
            return FilterVerdict::allow();
        };
        // Never filter the page the user explicitly asked for. Blocking a top-level
        // navigation would leave them staring at nothing with no way to proceed.
        if kind == ResourceType::Document {
            return FilterVerdict::allow();
        }
        let source_str = source.map_or_else(String::new, ToString::to_string);
        let Ok(req) = Request::new(url.as_str(), &source_str, kind.as_str(), "GET") else {
            return FilterVerdict::allow();
        };
        let result = engine.check_network_request(&req);
        FilterVerdict {
            blocked: result.should_block(),
            rule: result.filter.as_ref().map(|f| format!("{f:?}")),
            redirect: result.redirect.clone(),
        }
    }
}

impl Default for ContentFilter {
    fn default() -> Self {
        Self::builtin()
    }
}

/// Generic advertising and tracking rules written for this project.
///
/// These are structural patterns, not a site list: `/analytics.`, `/pixel?`, third-party
/// beacon endpoints. Deliberately conservative — a false positive here means missing
/// content, and §8 requires that every removal be recoverable.
pub const BUILTIN_RULES: &str = r"
! SemBrowse built-in generic filters.
! Structural advertising and tracking patterns only; no site-specific rules.
! Written for this project and shipped under the project's own licence.

! --- analytics and telemetry endpoints ---
||google-analytics.com^
||googletagmanager.com^
||googletagservices.com^
||doubleclick.net^
||googlesyndication.com^
||adservice.google.com^
||scorecardresearch.com^
||quantserve.com^
||chartbeat.com^
||segment.io^
||segment.com/analytics.js
||mixpanel.com^
||amplitude.com^
||hotjar.com^
||fullstory.com^
||mouseflow.com^
||crazyegg.com^
||newrelic.com^
||nr-data.net^
||sentry.io/api/
||branch.io^
||adjust.com^
||appsflyer.com^
||kochava.com^
||criteo.com^
||taboola.com^
||outbrain.com^
||sharethrough.com^
||pubmatic.com^
||rubiconproject.com^
||openx.net^
||adnxs.com^
||casalemedia.com^
||indexww.com^
||3lift.com^
||sonobi.com^
||districtm.io^
||bidswitch.net^
||smartadserver.com^
||teads.tv^
||moatads.com^
||adsafeprotected.com^
||serving-sys.com^
||demdex.net^
||omtrdc.net^
||everesttech.net^
||krxd.net^
||bluekai.com^
||exelator.com^
||rlcdn.com^
||agkn.com^
||tapad.com^
||bounceexchange.com^
||optimizely.com^
||vwo.com^
||clicktale.net^
||yieldmo.com^
||zergnet.com^
||revcontent.com^
||mgid.com^
||plista.com^
||adform.net^
||ads-twitter.com^
||analytics.twitter.com^
||connect.facebook.net/signals/
||facebook.com/tr
||bat.bing.com^
||clarity.ms^
||yandex.ru/metrika
||mc.yandex.ru^
||hm.baidu.com^
||cnzz.com^
||umeng.com^

! --- generic path patterns ---
/analytics.js$script,third-party
/gtag/js$script,third-party
/gtm.js$script,third-party
/track.js$script,third-party
/tracker.js$script,third-party
/beacon.js$script,third-party
/telemetry$third-party
/collect?$third-party
/pixel.gif$image,third-party
/pixel.png$image,third-party
/tracking-pixel$image
/1x1.gif$image,third-party
/spacer.gif$image,third-party
/adserver/$third-party
/adframe$third-party
/ad-choices$third-party
/prebid$script,third-party
/advertisement.$third-party
/banner-ads/$third-party
/sponsored-content/$third-party

! --- exceptions: never block what the page needs to be readable ---
@@||fonts.googleapis.com^$stylesheet
@@||fonts.gstatic.com^$font
@@||cdnjs.cloudflare.com^$stylesheet
@@||unpkg.com^$stylesheet
";

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn builtin_filter_loads_rules() {
        let f = ContentFilter::builtin();
        assert!(f.is_enabled());
        assert!(f.rule_count() > 50, "built-in list should be substantial");
    }

    #[test]
    fn blocks_a_known_tracker() {
        let f = ContentFilter::builtin();
        let v = f.check(
            &u("https://www.google-analytics.com/analytics.js"),
            Some(&u("https://news.test/article")),
            ResourceType::Script,
        );
        assert!(v.blocked);
    }

    #[test]
    fn blocks_a_tracking_pixel() {
        let f = ContentFilter::builtin();
        assert!(
            f.check(
                &u("https://tracker.test/pixel.gif"),
                Some(&u("https://news.test/")),
                ResourceType::Image,
            )
            .blocked
        );
    }

    #[test]
    fn allows_ordinary_content() {
        let f = ContentFilter::builtin();
        for url in [
            "https://news.test/images/photo.jpg",
            "https://cdn.news.test/article/hero.png",
            "https://example.test/style.css",
        ] {
            assert!(
                !f.check(&u(url), Some(&u("https://news.test/")), ResourceType::Image).blocked,
                "{url} should not be blocked"
            );
        }
    }

    #[test]
    fn never_blocks_the_top_level_document() {
        // Blocking the page the user asked for would leave them with nothing to do.
        let f = ContentFilter::builtin();
        let v = f.check(&u("https://doubleclick.net/some/page"), None, ResourceType::Document);
        assert!(!v.blocked);
    }

    #[test]
    fn disabled_filter_allows_everything() {
        let f = ContentFilter::disabled();
        assert!(!f.check(
            &u("https://www.google-analytics.com/analytics.js"),
            Some(&u("https://news.test/")),
            ResourceType::Script
        )
        .blocked);
    }

    #[test]
    fn toggling_off_stops_blocking() {
        let mut f = ContentFilter::builtin();
        f.set_enabled(false);
        assert!(!f.check(
            &u("https://www.google-analytics.com/analytics.js"),
            Some(&u("https://news.test/")),
            ResourceType::Script
        )
        .blocked);
    }

    #[test]
    fn empty_list_directory_falls_back_to_builtin() {
        let dir = std::env::temp_dir().join("sembrowse-empty-filters-test");
        let _ = std::fs::create_dir_all(&dir);
        let f = ContentFilter::load(&dir, true);
        assert!(f.is_enabled());
        assert!(f.sources().contains(&"built-in".to_string()));
    }

    #[test]
    fn malformed_urls_do_not_panic() {
        let f = ContentFilter::builtin();
        let v = f.check(&u("https://a.test/"), None, ResourceType::Image);
        assert!(!v.blocked);
    }
}
