//! Harvesting page metadata (§7.1 step 6).
//!
//! ARIA roles, landmark regions, schema.org microdata, JSON-LD, and `OpenGraph` are the
//! highest-quality signals a page offers, because an author wrote them *on purpose* to
//! describe the content. Everything here feeds both classification and label inference,
//! and costs one pass over the head plus a few attribute lookups.

use crate::dom::{Dom, NodeRef, DOCUMENT};
use sem_core::{Direction, SafeText};
use url::Url;

/// Everything we learned about the page as a whole.
#[derive(Debug, Clone, Default)]
pub struct PageMeta {
    pub title: Option<String>,
    pub lang: Option<String>,
    pub direction: Direction,
    pub description: Option<String>,
    pub byline: Option<String>,
    pub published: Option<String>,
    pub canonical: Option<Url>,
    /// `<base href>`, which changes how every relative URL resolves.
    pub base: Option<Url>,
    /// Autodiscovered RSS/Atom feed (§7.3), which powers the `gr` hint.
    pub feed: Option<Url>,
    /// `OpenGraph` `og:type`, e.g. `article`, `product`, `video.other`.
    pub og_type: Option<String>,
    pub og_site_name: Option<String>,
    /// schema.org types found anywhere in the document.
    pub schema_types: Vec<String>,
    /// `isAccessibleForFree: false` — a declared paywall (§14.2).
    pub not_free: bool,
    /// The page declared it needs JavaScript, or looks like it does.
    pub js_hints: JsHints,
    /// Product metadata, when the page declares it.
    pub product: Option<ProductMeta>,
    /// `<meta name="robots">` — recorded, never used to hide content from the user.
    pub robots: Option<String>,
    /// A declared `<meta http-equiv="refresh">`.
    pub refresh: Option<sem_core::document::MetaRefresh>,
}

/// Structured product signals used by the `Product` and `Listing` patterns.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProductMeta {
    pub price: Option<String>,
    pub currency: Option<String>,
    pub availability: Option<String>,
    pub rating: Option<String>,
    pub review_count: Option<String>,
}

impl ProductMeta {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Evidence that a page depends on JavaScript (§18 phase 1).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JsHints {
    /// A `<noscript>` block telling the user to enable JavaScript.
    pub noscript_warning: bool,
    /// An empty root element a framework mounts into: `<div id="root">`, `#app`, etc.
    pub empty_spa_root: bool,
    /// Total bytes of script, inline and referenced.
    pub script_bytes: usize,
    pub script_count: usize,
    /// A sentinel element used for infinite scrolling (§16).
    pub infinite_scroll: bool,
}

impl JsHints {
    /// Combine the signals into a single judgement.
    ///
    /// One signal alone is weak — plenty of static pages carry analytics. The rule fires
    /// on the combination that actually indicates a client-rendered page: a mount point
    /// that is empty, or a `<noscript>` warning, or a large bundle with no prose.
    #[must_use]
    pub fn requires_js(&self, body_text_len: usize) -> bool {
        if self.noscript_warning {
            return true;
        }
        if self.empty_spa_root && body_text_len < 500 {
            return true;
        }
        self.script_bytes > 50_000 && body_text_len < 300
    }

    /// A sentence explaining the verdict, for the capability note.
    #[must_use]
    pub fn explain(&self, body_text_len: usize) -> String {
        if self.noscript_warning {
            return "The page includes a <noscript> notice asking for JavaScript.".into();
        }
        if self.empty_spa_root && body_text_len < 500 {
            return "The page body is an empty mount point that JavaScript fills in.".into();
        }
        format!(
            "The page ships {} KB of script and {} characters of text, which is the shape of a \
             client-rendered application.",
            self.script_bytes / 1024,
            body_text_len
        )
    }
}

/// Harvest metadata from a parsed document.
#[must_use]
pub fn harvest(dom: &Dom, request_url: Option<&Url>) -> PageMeta {
    let mut meta = PageMeta::default();

    // `<html lang>` and `<html dir>`.
    if let Some(html) = dom.find_tag(DOCUMENT, "html") {
        let node = dom.node(html);
        meta.lang = node
            .attr("lang")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        meta.direction = match node.attr("dir").map(str::to_ascii_lowercase).as_deref() {
            Some("rtl") => Direction::Rtl,
            Some("ltr") => Direction::Ltr,
            Some("auto") => Direction::Auto,
            _ => Direction::Auto,
        };
    }

    if let Some(t) = dom.find_tag(DOCUMENT, "title") {
        let text = dom.collapsed_text(t);
        if !text.trim().is_empty() {
            meta.title = Some(text);
        }
    }

    // `<base href>` must be resolved before anything else uses relative URLs.
    if let Some(base_el) = dom.find_tag(DOCUMENT, "base") {
        if let Some(href) = dom.node(base_el).attr("href") {
            meta.base = request_url
                .and_then(|u| u.join(href).ok())
                .or_else(|| Url::parse(href).ok());
        }
    }
    let base = meta.base.clone().or_else(|| request_url.cloned());

    // `<meta>` and `<link>` in one pass.
    for r in dom.descendants(DOCUMENT) {
        let node = dom.node(r);
        if node.is_element("meta") {
            // `http-equiv` is a different namespace from `name`; handle it first.
            if node
                .attr("http-equiv")
                .is_some_and(|v| v.eq_ignore_ascii_case("refresh"))
            {
                if let Some(content) = node.attr("content") {
                    meta.refresh = Some(parse_refresh(content, base.as_ref()));
                }
                continue;
            }
            let name = node
                .attr("name")
                .or_else(|| node.attr("property"))
                .or_else(|| node.attr("itemprop"))
                .unwrap_or_default()
                .to_ascii_lowercase();
            let content = node.attr("content").unwrap_or_default().trim().to_string();
            if content.is_empty() {
                continue;
            }
            match name.as_str() {
                "description" | "og:description" | "twitter:description" => {
                    meta.description.get_or_insert(content);
                }
                "author" | "article:author" | "og:article:author" | "twitter:creator" => {
                    meta.byline.get_or_insert(content);
                }
                "article:published_time" | "datepublished" | "date" | "pubdate" => {
                    meta.published.get_or_insert(content);
                }
                "og:title" | "twitter:title" => {
                    if meta.title.is_none() {
                        meta.title = Some(content);
                    }
                }
                "og:type" => meta.og_type = Some(content.to_ascii_lowercase()),
                "og:site_name" => meta.og_site_name = Some(content),
                "robots" => meta.robots = Some(content.to_ascii_lowercase()),
                "product:price:amount" | "og:price:amount" => {
                    meta.product.get_or_insert_with(ProductMeta::default).price = Some(content);
                }
                "product:price:currency" | "og:price:currency" => {
                    meta.product
                        .get_or_insert_with(ProductMeta::default)
                        .currency = Some(content);
                }
                "product:availability" | "og:availability" => {
                    meta.product
                        .get_or_insert_with(ProductMeta::default)
                        .availability = Some(content);
                }
                _ => {}
            }
        } else if node.is_element("link") {
            let rels = node.attr_tokens("rel");
            let Some(href) = node.attr("href") else {
                continue;
            };
            let resolved = base.as_ref().and_then(|b| b.join(href).ok());
            if rels.iter().any(|r| r == "canonical") {
                meta.canonical.clone_from(&resolved);
            }
            if rels.iter().any(|r| r == "alternate") {
                let ty = node.attr("type").unwrap_or_default().to_ascii_lowercase();
                if (ty.contains("rss") || ty.contains("atom") || ty.contains("feed"))
                    && meta.feed.is_none()
                {
                    meta.feed = resolved;
                }
            }
        }
    }

    // Microdata and JSON-LD.
    harvest_structured_data(dom, &mut meta);

    // Byline from a `rel="author"` link or an `.author` region, when nothing declared one.
    if meta.byline.is_none() {
        meta.byline = find_byline(dom);
    }
    if meta.published.is_none() {
        meta.published = find_published(dom);
    }

    meta.js_hints = detect_js(dom);
    meta
}

/// Parse a `<meta http-equiv="refresh">` content attribute.
///
/// The syntax in the wild is `5`, `0; url=/new`, `0;URL='/new'`, and variations on the
/// spacing and quoting of all three.
#[must_use]
pub fn parse_refresh(content: &str, base: Option<&Url>) -> sem_core::document::MetaRefresh {
    let mut parts = content.splitn(2, ';');
    let seconds: u32 = parts
        .next()
        .map(str::trim)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);

    let url = parts.next().and_then(|rest| {
        let rest = rest.trim();
        let value = rest
            .split_once('=')
            .filter(|(key, _)| key.trim().eq_ignore_ascii_case("url"))
            .map_or(rest, |(_, v)| v);
        let value = value.trim().trim_matches(['"', '\'']);
        if value.is_empty() {
            return None;
        }
        match base {
            Some(b) => b.join(value).ok(),
            None => Url::parse(value).ok(),
        }
    });

    sem_core::document::MetaRefresh { seconds, url }
}

/// schema.org via microdata attributes and JSON-LD blocks.
fn harvest_structured_data(dom: &Dom, meta: &mut PageMeta) {
    for r in dom.descendants(DOCUMENT) {
        let node = dom.node(r);
        if let Some(t) = node.attr("itemtype") {
            if let Some(short) = t.rsplit('/').next() {
                let short = short.trim();
                if !short.is_empty() && !meta.schema_types.iter().any(|x| x == short) {
                    meta.schema_types.push(short.to_string());
                }
            }
        }
        if let Some(prop) = node.attr("itemprop") {
            let value = node
                .attr("content")
                .map_or_else(|| dom.collapsed_text(r), str::to_string);
            let value = value.trim().to_string();
            if value.is_empty() {
                continue;
            }
            match prop.to_ascii_lowercase().as_str() {
                "price" => {
                    meta.product.get_or_insert_with(ProductMeta::default).price = Some(value);
                }
                "pricecurrency" => {
                    meta.product
                        .get_or_insert_with(ProductMeta::default)
                        .currency = Some(value);
                }
                "availability" => {
                    meta.product
                        .get_or_insert_with(ProductMeta::default)
                        .availability = Some(value);
                }
                "ratingvalue" => {
                    meta.product.get_or_insert_with(ProductMeta::default).rating = Some(value);
                }
                "reviewcount" | "ratingcount" => {
                    meta.product
                        .get_or_insert_with(ProductMeta::default)
                        .review_count = Some(value);
                }
                "isaccessibleforfree" => {
                    if value.eq_ignore_ascii_case("false") || value == "0" {
                        meta.not_free = true;
                    }
                }
                "author" | "creator" => {
                    if meta.byline.is_none() && value.len() < 120 {
                        meta.byline = Some(value);
                    }
                }
                "datepublished" => {
                    meta.published.get_or_insert(value);
                }
                _ => {}
            }
        }

        // JSON-LD.
        if node.is_element("script")
            && node
                .attr("type")
                .is_some_and(|t| t.eq_ignore_ascii_case("application/ld+json"))
        {
            let raw = dom
                .children(r)
                .iter()
                .map(|c| dom.node(*c).text.as_str())
                .collect::<Vec<_>>()
                .join("");
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(&raw) {
                absorb_json_ld(&json, meta, 0);
            }
        }
    }
}

/// Walk a JSON-LD value, pulling out the fields we care about.
///
/// Depth-limited: JSON-LD is attacker-controlled like everything else on the page.
fn absorb_json_ld(v: &serde_json::Value, meta: &mut PageMeta, depth: u8) {
    if depth > 8 {
        return;
    }
    match v {
        serde_json::Value::Array(items) => {
            for i in items.iter().take(64) {
                absorb_json_ld(i, meta, depth + 1);
            }
        }
        serde_json::Value::Object(map) => {
            if let Some(t) = map.get("@type").and_then(|t| t.as_str()) {
                if !meta.schema_types.iter().any(|x| x == t) {
                    meta.schema_types.push(t.to_string());
                }
            }
            if let Some(free) = map.get("isAccessibleForFree") {
                let blocked = matches!(free.as_bool(), Some(false))
                    || free
                        .as_str()
                        .is_some_and(|s| s.eq_ignore_ascii_case("false"));
                if blocked {
                    meta.not_free = true;
                }
            }
            if meta.byline.is_none() {
                if let Some(a) = map.get("author") {
                    let name = a
                        .get("name")
                        .and_then(|n| n.as_str())
                        .or_else(|| a.as_str())
                        .or_else(|| {
                            a.get(0)
                                .and_then(|x| x.get("name"))
                                .and_then(|n| n.as_str())
                        });
                    if let Some(n) = name {
                        if n.len() < 120 {
                            meta.byline = Some(n.to_string());
                        }
                    }
                }
            }
            if meta.published.is_none() {
                if let Some(d) = map.get("datePublished").and_then(|d| d.as_str()) {
                    meta.published = Some(d.to_string());
                }
            }
            if let Some(offers) = map.get("offers") {
                let p = meta.product.get_or_insert_with(ProductMeta::default);
                let obj = offers.get(0).unwrap_or(offers);
                if p.price.is_none() {
                    p.price = obj.get("price").and_then(|x| {
                        x.as_str()
                            .map(str::to_string)
                            .or_else(|| Some(x.to_string()))
                    });
                }
                if p.currency.is_none() {
                    p.currency = obj
                        .get("priceCurrency")
                        .and_then(|x| x.as_str())
                        .map(str::to_string);
                }
                if p.availability.is_none() {
                    p.availability = obj
                        .get("availability")
                        .and_then(|x| x.as_str())
                        .map(str::to_string);
                }
            }
            if let Some(rating) = map.get("aggregateRating") {
                let p = meta.product.get_or_insert_with(ProductMeta::default);
                if p.rating.is_none() {
                    p.rating = rating.get("ratingValue").and_then(|x| {
                        x.as_str()
                            .map(str::to_string)
                            .or_else(|| Some(x.to_string()))
                    });
                }
                if p.review_count.is_none() {
                    p.review_count = rating.get("reviewCount").and_then(|x| {
                        x.as_str()
                            .map(str::to_string)
                            .or_else(|| Some(x.to_string()))
                    });
                }
            }
            for (k, val) in map.iter().take(64) {
                if k.starts_with('@') {
                    continue;
                }
                absorb_json_ld(val, meta, depth + 1);
            }
        }
        _ => {}
    }
}

/// Byline from `rel="author"` or a class/attribute the author used to mark one.
fn find_byline(dom: &Dom) -> Option<String> {
    for r in dom.descendants(DOCUMENT) {
        let node = dom.node(r);
        let is_author_link =
            node.is_element("a") && node.attr_tokens("rel").iter().any(|x| x == "author");
        let has_author_class = node
            .attr_tokens("class")
            .iter()
            .any(|c| c == "author" || c == "byline" || c == "by-line");
        let rel_class = node
            .attr("rel")
            .is_some_and(|r| r.eq_ignore_ascii_case("author"));
        if is_author_link || has_author_class || rel_class {
            let text = dom.collapsed_text(r);
            let text = text
                .trim()
                .trim_start_matches("By ")
                .trim_start_matches("by ")
                .trim();
            if !text.is_empty() && text.len() < 120 {
                return Some(text.to_string());
            }
        }
    }
    None
}

/// Publication date from `<time datetime>`.
fn find_published(dom: &Dom) -> Option<String> {
    for r in dom.descendants(DOCUMENT) {
        let node = dom.node(r);
        if node.is_element("time") {
            if let Some(dt) = node.attr("datetime") {
                if !dt.trim().is_empty() {
                    return Some(dt.trim().to_string());
                }
            }
            let text = dom.collapsed_text(r);
            if !text.trim().is_empty() && text.len() < 60 {
                return Some(text.trim().to_string());
            }
        }
    }
    None
}

/// Look for the marks of a client-rendered page.
fn detect_js(dom: &Dom) -> JsHints {
    let mut hints = JsHints::default();
    for r in dom.descendants(DOCUMENT) {
        let node = dom.node(r);
        if node.is_element("script") {
            hints.script_count += 1;
            hints.script_bytes += dom
                .children(r)
                .iter()
                .map(|c| dom.node(*c).text.len())
                .sum::<usize>();
            // A referenced bundle contributes an estimate; we have not fetched it, and
            // saying so honestly beats pretending we measured it.
            if node.has_attr("src") {
                hints.script_bytes += 20_000;
            }
        } else if node.is_element("noscript") {
            let text = dom.collapsed_text(r).to_ascii_lowercase();
            if text.contains("javascript")
                || text.contains("enable")
                || text.contains("启用")
                || text.contains("जावास्क्रिप्ट")
                || text.contains("جافا")
            {
                hints.noscript_warning = true;
            }
        }

        // An empty mount point: `<div id="root"></div>` and friends.
        let id = node.attr("id").unwrap_or_default().to_ascii_lowercase();
        if matches!(
            id.as_str(),
            "root" | "app" | "__next" | "___gatsby" | "main-content-root"
        ) && dom.collapsed_text(r).trim().is_empty()
        {
            hints.empty_spa_root = true;
        }

        // Infinite-scroll sentinels (§16).
        let classes = node.attr_tokens("class");
        if classes.iter().any(|c| {
            c.contains("infinite-scroll") || c == "scroll-sentinel" || c.contains("load-more")
        }) || node.has_attr("data-infinite-scroll")
        {
            hints.infinite_scroll = true;
        }
    }
    hints
}

/// Accessible name for an element, per the parts of the ARIA computation that matter
/// here: `aria-label`, then `aria-labelledby`, then the element's own text.
#[must_use]
pub fn accessible_name(dom: &Dom, r: NodeRef) -> Option<String> {
    let node = dom.node(r);
    if let Some(l) = node.attr("aria-label") {
        let l = l.trim();
        if !l.is_empty() {
            return Some(l.to_string());
        }
    }
    if let Some(ids) = node.attr("aria-labelledby") {
        let mut parts = Vec::new();
        for id in ids.split_whitespace().take(8) {
            if let Some(target) = dom.find_id(id) {
                let t = dom.collapsed_text(target);
                if !t.trim().is_empty() {
                    parts.push(t.trim().to_string());
                }
            }
        }
        if !parts.is_empty() {
            return Some(parts.join(" "));
        }
    }
    let text = dom.collapsed_text(r);
    let text = text.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

/// Convert a raw metadata string into `SafeText`, collapsed and trimmed.
#[must_use]
pub fn safe(s: &str) -> SafeText {
    SafeText::sanitize(s).collapse_whitespace()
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
    use crate::dom::parse;

    fn dom(html: &str) -> Dom {
        parse(html, 500_000, 512)
    }

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn harvests_title_lang_and_direction() {
        let d = dom(
            r#"<html lang="ar" dir="rtl"><head><title>مرحبا</title></head><body></body></html>"#,
        );
        let m = harvest(&d, None);
        assert_eq!(m.title.as_deref(), Some("مرحبا"));
        assert_eq!(m.lang.as_deref(), Some("ar"));
        assert_eq!(m.direction, Direction::Rtl);
    }

    #[test]
    fn opengraph_fills_gaps() {
        let d = dom(r#"<head>
                 <meta property="og:title" content="OG Title">
                 <meta property="og:type" content="article">
                 <meta name="description" content="A description.">
                 <meta name="author" content="Ada Lovelace">
               </head>"#);
        let m = harvest(&d, None);
        assert_eq!(m.title.as_deref(), Some("OG Title"));
        assert_eq!(m.og_type.as_deref(), Some("article"));
        assert_eq!(m.description.as_deref(), Some("A description."));
        assert_eq!(m.byline.as_deref(), Some("Ada Lovelace"));
    }

    #[test]
    fn title_element_wins_over_og_title() {
        let d = dom(r#"<head><title>Real</title><meta property="og:title" content="OG"></head>"#);
        assert_eq!(harvest(&d, None).title.as_deref(), Some("Real"));
    }

    #[test]
    fn feed_autodiscovery_finds_rss_and_atom() {
        for ty in ["application/rss+xml", "application/atom+xml"] {
            let html =
                format!(r#"<head><link rel="alternate" type="{ty}" href="/feed.xml"></head>"#);
            let d = dom(&html);
            let m = harvest(&d, Some(&url("https://blog.test/posts/one")));
            assert_eq!(
                m.feed.as_ref().map(Url::as_str),
                Some("https://blog.test/feed.xml"),
                "{ty}"
            );
        }
    }

    #[test]
    fn a_stylesheet_alternate_is_not_a_feed() {
        let d =
            dom(r#"<head><link rel="alternate stylesheet" type="text/css" href="/x.css"></head>"#);
        assert!(harvest(&d, Some(&url("https://a.test/"))).feed.is_none());
    }

    #[test]
    fn base_href_changes_url_resolution() {
        let d = dom(
            r#"<head><base href="https://cdn.test/v2/"><link rel="canonical" href="page"></head>"#,
        );
        let m = harvest(&d, Some(&url("https://a.test/old/")));
        assert_eq!(
            m.canonical.as_ref().map(Url::as_str),
            Some("https://cdn.test/v2/page")
        );
    }

    #[test]
    fn json_ld_paywall_flag_is_detected() {
        // §14.2: schema.org isAccessibleForFree: false.
        let d = dom(r#"<head><script type="application/ld+json">
                 {"@type":"NewsArticle","isAccessibleForFree":false,"author":{"name":"Reporter"}}
               </script></head>"#);
        let m = harvest(&d, None);
        assert!(m.not_free);
        assert_eq!(m.byline.as_deref(), Some("Reporter"));
        assert!(m.schema_types.contains(&"NewsArticle".to_string()));
    }

    #[test]
    fn json_ld_product_offers_are_extracted() {
        let d = dom(r#"<script type="application/ld+json">
                 {"@type":"Product","name":"Thing",
                  "offers":{"price":"29.99","priceCurrency":"USD","availability":"InStock"},
                  "aggregateRating":{"ratingValue":"4.5","reviewCount":"128"}}
               </script>"#);
        let p = harvest(&d, None).product.unwrap();
        assert_eq!(p.price.as_deref(), Some("29.99"));
        assert_eq!(p.currency.as_deref(), Some("USD"));
        assert_eq!(p.rating.as_deref(), Some("4.5"));
        assert_eq!(p.review_count.as_deref(), Some("128"));
    }

    #[test]
    fn microdata_product_is_extracted() {
        let d = dom(r#"<body itemscope itemtype="https://schema.org/Product">
                 <span itemprop="price">19.50</span>
                 <meta itemprop="priceCurrency" content="EUR">
               </body>"#);
        let m = harvest(&d, None);
        assert!(m.schema_types.contains(&"Product".to_string()));
        let p = m.product.unwrap();
        assert_eq!(p.price.as_deref(), Some("19.50"));
        assert_eq!(p.currency.as_deref(), Some("EUR"));
    }

    #[test]
    fn malformed_json_ld_is_ignored_not_fatal() {
        let d = dom(r#"<script type="application/ld+json">{not valid json</script>"#);
        let m = harvest(&d, None);
        assert!(m.schema_types.is_empty());
    }

    #[test]
    fn deeply_nested_json_ld_is_depth_limited() {
        let mut json = String::from(r#"{"a":"#.repeat(200).as_str());
        json.push('1');
        json.push_str(&"}".repeat(200));
        let d = dom(&format!(
            r#"<script type="application/ld+json">{json}</script>"#
        ));
        // Must return rather than recursing without bound.
        let _ = harvest(&d, None);
    }

    #[test]
    fn noscript_warning_marks_the_page_as_js_dependent() {
        let d =
            dom("<body><noscript>Please enable JavaScript to view this site.</noscript></body>");
        let h = harvest(&d, None).js_hints;
        assert!(h.noscript_warning);
        assert!(h.requires_js(10_000), "an explicit notice is decisive");
    }

    #[test]
    fn empty_spa_root_with_no_text_is_js_dependent() {
        let d = dom(r#"<body><div id="root"></div><script src="/bundle.js"></script></body>"#);
        let h = harvest(&d, None).js_hints;
        assert!(h.empty_spa_root);
        assert!(h.requires_js(0));
        assert!(!h.explain(0).is_empty());
    }

    #[test]
    fn a_real_article_with_analytics_is_not_js_dependent() {
        // The false-positive case that matters: plenty of static pages carry scripts.
        let d = dom(r#"<body><article><p>Real prose goes here.</p></article>
               <script src="/analytics.js"></script></body>"#);
        let h = harvest(&d, None).js_hints;
        assert!(!h.requires_js(5_000));
    }

    #[test]
    fn infinite_scroll_sentinel_is_noticed() {
        let d = dom(r#"<body><div class="infinite-scroll-trigger"></div></body>"#);
        assert!(harvest(&d, None).js_hints.infinite_scroll);
    }

    #[test]
    fn accessible_name_follows_the_aria_cascade() {
        let d = dom(r#"<body>
                 <span id="lbl">Email address</span>
                 <input id="a" aria-label="Direct label">
                 <input id="b" aria-labelledby="lbl">
                 <button id="c">Sign in</button>
               </body>"#);
        let a = d.find_id("a").unwrap();
        let b = d.find_id("b").unwrap();
        let c = d.find_id("c").unwrap();
        assert_eq!(accessible_name(&d, a).as_deref(), Some("Direct label"));
        assert_eq!(accessible_name(&d, b).as_deref(), Some("Email address"));
        assert_eq!(accessible_name(&d, c).as_deref(), Some("Sign in"));
    }

    #[test]
    fn byline_falls_back_to_rel_author() {
        let d = dom(r#"<body><a rel="author" href="/u/ada">By Ada Lovelace</a></body>"#);
        assert_eq!(harvest(&d, None).byline.as_deref(), Some("Ada Lovelace"));
    }

    #[test]
    fn published_falls_back_to_time_datetime() {
        let d = dom(r#"<body><time datetime="2024-03-01">March 1st</time></body>"#);
        assert_eq!(harvest(&d, None).published.as_deref(), Some("2024-03-01"));
    }

    #[test]
    fn meta_refresh_is_parsed_in_the_forms_that_occur() {
        let base = url("https://old.test/page");
        for content in [
            "0; url=/new",
            "0;URL=/new",
            "0; URL='/new'",
            "0 ; url = \"/new\"",
        ] {
            let r = parse_refresh(content, Some(&base));
            assert_eq!(r.seconds, 0, "{content:?}");
            assert_eq!(
                r.url.as_ref().map(Url::as_str),
                Some("https://old.test/new"),
                "{content:?}"
            );
            assert!(r.is_immediate());
        }
    }

    #[test]
    fn a_self_refresh_is_never_followed() {
        // A page that refreshes itself is a poll; following it is a loop with no exit.
        let r = parse_refresh("30", Some(&url("https://a.test/")));
        assert_eq!(r.seconds, 30);
        assert!(r.url.is_none());
        assert!(!r.is_immediate());
    }

    #[test]
    fn a_slow_refresh_is_recorded_but_not_followed() {
        let r = parse_refresh("60; url=/elsewhere", Some(&url("https://a.test/")));
        assert!(
            !r.is_immediate(),
            "a minute's delay is a notice, not a redirect"
        );
    }

    #[test]
    fn refresh_is_harvested_from_the_document() {
        let d = dom(r#"<head><meta http-equiv="refresh" content="0; url=/new"></head>"#);
        let m = harvest(&d, Some(&url("https://old.test/page")));
        let r = m.refresh.expect("the refresh must be harvested");
        assert_eq!(
            r.url.as_ref().map(Url::as_str),
            Some("https://old.test/new")
        );
    }

    #[test]
    fn empty_document_yields_empty_metadata() {
        let m = harvest(&dom(""), None);
        assert!(m.title.is_none());
        assert!(m.feed.is_none());
        assert!(!m.not_free);
    }
}
