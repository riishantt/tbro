//! Boilerplate removal (§7.1 step 5, §8).
//!
//! Two independent jobs, kept separate because they fail differently:
//!
//! 1. **Removal.** Ads, consent banners, overlays, tracking pixels, hidden content, and
//!    repeated recommendation carousels are marked with a [`RemovalReason`]. Every
//!    removal is recorded so `:filter-report` can list it and a key can toggle it back.
//! 2. **Content-root selection.** Density scoring picks the subtree that is most likely
//!    the article. This is advisory: the extractor still walks the whole document, and
//!    uses the root only to decide what counts as `Content` versus chrome.
//!
//! The **modal exception** in §8 is enforced here: a dialog containing a login form, a
//! confirm/deny choice, or a permissions prompt is never dropped, because dropping it
//! would remove the user's only way to proceed.

use crate::dom::{Dom, DomNodeKind, NodeRef, NodeStats, ZapElement, DOCUMENT};
use sem_core::{FilterReport, RemovalReason, SelectorIndex};
use std::collections::{HashMap, HashSet};

/// The result of analysing a document for boilerplate.
#[derive(Debug, Default)]
pub struct Boilerplate {
    /// Nodes to skip, and why.
    removed: HashMap<NodeRef, RemovalReason>,
    /// The subtree most likely to be the main content.
    pub content_root: Option<NodeRef>,
    /// Score of the winning root, for the debug view.
    pub content_score: f32,
    /// True when we found an explicit landmark and did not have to guess.
    pub root_was_declared: bool,
    /// Whether the extractor may narrow the reading stream to `content_root`.
    ///
    /// False when the user turned boilerplate removal off: they asked to see the page as
    /// delivered, and silently starting at `<main>` would be removing boilerplate under a
    /// different name. The root is still computed either way, because link-role
    /// classification uses it.
    pub may_narrow: bool,
}

impl Boilerplate {
    #[must_use]
    pub fn is_removed(&self, r: NodeRef) -> bool {
        self.removed.contains_key(&r)
    }

    #[must_use]
    pub fn reason(&self, r: NodeRef) -> Option<RemovalReason> {
        self.removed.get(&r).copied()
    }

    #[must_use]
    pub fn removed_count(&self) -> usize {
        self.removed.len()
    }

    /// Record every removal into the document's filter report.
    pub fn write_report(&self, dom: &Dom, report: &mut FilterReport) {
        let mut entries: Vec<(&NodeRef, &RemovalReason)> = self.removed.iter().collect();
        entries.sort_by_key(|(r, _)| **r);
        for (r, reason) in entries {
            let preview = dom.collapsed_text(*r);
            report.record(*reason, dom.path_of(*r), &preview, preview.len() as u32);
        }
    }
}

/// Class and id tokens that mark advertising.
const AD_TOKENS: &[&str] = &[
    "ad",
    "ads",
    "adbox",
    "adslot",
    "ad-slot",
    "ad-unit",
    "adunit",
    "advert",
    "adverts",
    "advertisement",
    "advertising",
    "banner-ad",
    "google-ad",
    "dfp",
    "doubleclick",
    "sponsored",
    "sponsor",
    "promoted",
    "promo-box",
    "taboola",
    "outbrain",
    "adsbygoogle",
];

/// Tokens that mark tracking rather than advertising.
const TRACKING_TOKENS: &[&str] = &["tracking", "analytics", "beacon", "pixel", "telemetry"];

/// Tokens that mark a consent or privacy banner.
const CONSENT_TOKENS: &[&str] = &[
    "cookie-banner",
    "cookie-consent",
    "cookie-notice",
    "cookiebar",
    "cookie-bar",
    "gdpr",
    "gdpr-banner",
    "consent-banner",
    "consent-manager",
    "privacy-banner",
    "cmp-banner",
    "onetrust",
    "truste",
    "cookieconsent",
];

/// Tokens that mark an overlay, interstitial, or chat widget.
const MODAL_TOKENS: &[&str] = &[
    "modal",
    "popup",
    "pop-up",
    "overlay",
    "interstitial",
    "lightbox",
    "paywall-modal",
    "newsletter-modal",
    "subscribe-modal",
    "chat-widget",
    "intercom",
    "drift-widget",
    "zendesk",
    "livechat",
    "back-to-top",
    "scroll-to-top",
    "sticky-header",
];

/// Tokens that mark a recommendation carousel.
const RECOMMENDATION_TOKENS: &[&str] = &[
    "related",
    "related-posts",
    "recommended",
    "recommendations",
    "you-may-like",
    "more-from",
    "trending",
    "most-popular",
    "popular-posts",
    "read-next",
    "up-next",
    "carousel",
    "recirculation",
    "outbrain-widget",
    "content-recommendations",
];

/// Tokens that mark decorative or navigational furniture.
const DECORATIVE_TOKENS: &[&str] = &[
    "social-share",
    "share-buttons",
    "sharing",
    "social-links",
    "breadcrumb",
    "skip-link",
    "skip-to-content",
    "pagination-dots",
    "site-footer-legal",
];

/// Positive tokens for content scoring.
const POSITIVE_TOKENS: &[&str] = &[
    "article", "body", "content", "entry", "main", "page", "post", "story", "text", "blog",
    "column", "prose", "markdown",
];

/// Negative tokens for content scoring.
const NEGATIVE_TOKENS: &[&str] = &[
    "comment",
    "sidebar",
    "footer",
    "header",
    "menu",
    "nav",
    "widget",
    "meta",
    "shoutbox",
    "tags",
    "share",
    "related",
    "promo",
    "masthead",
    "toolbar",
    "banner",
    "subscribe",
];

fn has_token(tokens: &[String], set: &[&str]) -> bool {
    tokens.iter().any(|t| {
        set.iter().any(|s| {
            // Exact match, or the token starts/ends with the marker at a word boundary,
            // so `ad-slot` matches but `adaptive` and `header` do not match `ad`.
            t == s
                || t.starts_with(&format!("{s}-"))
                || t.starts_with(&format!("{s}_"))
                || t.ends_with(&format!("-{s}"))
                || t.ends_with(&format!("_{s}"))
                || (s.len() > 4 && t.contains(s))
        })
    })
}

/// All class and id tokens of a node, lowercased.
fn tokens_of(dom: &Dom, r: NodeRef) -> Vec<String> {
    let node = dom.node(r);
    let mut t = node.attr_tokens("class");
    if let Some(id) = node.attr("id") {
        t.push(id.to_ascii_lowercase());
    }
    if let Some(dt) = node.attr("data-testid") {
        t.push(dt.to_ascii_lowercase());
    }
    t
}

/// Is this element hidden from everyone, including assistive technology?
fn is_hidden(dom: &Dom, r: NodeRef, stats: &[NodeStats]) -> bool {
    let node = dom.node(r);
    if node.has_attr("hidden") {
        return true;
    }
    if node
        .attr("aria-hidden")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
    {
        // An `aria-hidden` decorative wrapper around real text is common enough that we
        // only trust it when there is no substantial text inside.
        return stats[r as usize].text_len < 40;
    }
    if let Some(style) = node.attr("style") {
        let s = style.to_ascii_lowercase().replace(' ', "");
        if s.contains("display:none") || s.contains("visibility:hidden") {
            return true;
        }
        // The classic off-screen hiding trick.
        if s.contains("position:absolute") && (s.contains("left:-") || s.contains("top:-")) {
            return true;
        }
        if s.contains("height:0") && s.contains("overflow:hidden") {
            return true;
        }
    }
    if node.is_element("input")
        && node
            .attr("type")
            .is_some_and(|t| t.eq_ignore_ascii_case("hidden"))
    {
        // Hidden inputs are *not* removed: §13.4 requires them resubmitted verbatim.
        return false;
    }
    false
}

/// Is this list a menu rather than content?
///
/// The signature of a navigation menu — a language switcher, a site index, a footer
/// column — is that *every* item is a bare link with a short label. A "See also" list in
/// an article looks the same at a glance, so the thresholds are deliberately strict:
/// enough items that no one wrote them as prose, and no item that carries text of its own
/// outside its link.
///
/// This is §8's "navigation noise", and it is structural: no site is named, and the same
/// rule fires on a Wikipedia language list, a documentation sidebar, and a shop's
/// category menu alike.
fn is_navigation_list(dom: &Dom, r: NodeRef, stats: &[NodeStats]) -> bool {
    const MIN_ITEMS: usize = 8;
    const MAX_MEAN_LABEL: u32 = 40;

    let node = dom.node(r);
    if !(node.is_element("ul") || node.is_element("ol")) {
        return false;
    }

    let items: Vec<NodeRef> = dom
        .children(r)
        .iter()
        .copied()
        .filter(|c| dom.node(*c).is_element("li"))
        .collect();
    if items.len() < MIN_ITEMS {
        return false;
    }

    let mut total_len: u32 = 0;
    for item in &items {
        let s = stats[*item as usize];
        if s.text_len == 0 {
            continue;
        }
        // Any item with real text outside a link means this is prose containing links,
        // not a menu.
        if s.link_text_len + 2 < s.text_len {
            return false;
        }
        total_len += s.text_len;
    }

    total_len / items.len().max(1) as u32 <= MAX_MEAN_LABEL
}

/// A 1×1 image, i.e. a tracking pixel.
fn is_tracking_pixel(dom: &Dom, r: NodeRef) -> bool {
    let node = dom.node(r);
    if !node.is_element("img") {
        return false;
    }
    let small = |name: &str| -> bool {
        node.attr(name)
            .and_then(|v| v.trim().parse::<u32>().ok())
            .is_some_and(|n| n <= 2)
    };
    (small("width") && small("height"))
        || node.attr("src").is_some_and(|s| {
            let s = s.to_ascii_lowercase();
            s.contains("/pixel") || s.contains("1x1.") || s.contains("/beacon")
        })
}

/// The §8 modal exception: a dialog the user may need in order to proceed.
///
/// Returns true when the subtree contains a password field, a login-shaped form, or a
/// confirm/deny pair of buttons. Such a dialog is promoted into the inputs panel rather
/// than dropped.
#[must_use]
pub fn is_essential_dialog(dom: &Dom, r: NodeRef) -> bool {
    let mut has_password = false;
    let mut buttons = 0;
    let mut has_permission_words = false;

    for d in dom.descendants(r) {
        let node = dom.node(d);
        if node.is_element("input") {
            let ty = node.attr("type").unwrap_or("text").to_ascii_lowercase();
            if ty == "password" {
                has_password = true;
            }
            if matches!(ty.as_str(), "submit" | "button") {
                buttons += 1;
            }
        }
        if node.is_element("button") {
            buttons += 1;
        }
    }

    let text = dom.collapsed_text(r).to_ascii_lowercase();
    for w in [
        "sign in",
        "log in",
        "login",
        "allow",
        "deny",
        "confirm",
        "permission",
        "are you sure",
        "continue",
        "अनुमति",
        "登录",
        "允许",
        "确认",
        "iniciar sesión",
        "permitir",
        "تسجيل الدخول",
        "السماح",
    ] {
        if text.contains(w) {
            has_permission_words = true;
            break;
        }
    }

    has_password || (buttons >= 2 && has_permission_words)
}

/// Selector-driven hiding, layered on top of the heuristics.
///
/// Two sources, kept apart because they answer to different rules. Cosmetic rules are
/// the ad blocker's, and defer to the modal exception like every other automatic removal.
/// User rules come from the zapper: the user pointed at the thing and asked for it to be
/// gone, so they are applied last and nothing overrides them.
#[derive(Default, Clone, Copy)]
pub struct HideRules<'a> {
    /// Element-hiding rules from the ad-blocking lists.
    pub cosmetic: Option<&'a SelectorIndex>,
    /// The user's own zap rules for this site.
    pub user: Option<&'a SelectorIndex>,
}

/// Analyse a document.
#[must_use]
pub fn analyze(dom: &Dom, enabled: bool) -> Boilerplate {
    analyze_with(dom, enabled, HideRules::default())
}

/// Analyse a document, also applying element-hiding rules.
#[must_use]
pub fn analyze_with(dom: &Dom, enabled: bool, hide: HideRules<'_>) -> Boilerplate {
    let mut out = Boilerplate {
        may_narrow: enabled,
        ..Boilerplate::default()
    };
    if !enabled {
        out.content_root = pick_declared_root(dom);
        out.root_was_declared = out.content_root.is_some();
        // A zap is not boilerplate removal: the user asked for this element to be gone,
        // and turning the heuristics off is not a request to have it back.
        apply_user_hides(dom, &mut out, hide.user);
        return out;
    }

    // One post-order pass gives every node's text length, link density, and identity.
    // Recomputing those per node is O(n·depth), which on a pathological page is minutes.
    let stats = dom.compute_stats();

    mark_removals(dom, &stats, &mut out, hide.cosmetic);
    apply_user_hides(dom, &mut out, hide.user);

    // Content root: an explicit landmark if the author gave us one, otherwise scoring.
    if let Some(declared) = pick_declared_root(dom) {
        out.content_root = Some(declared);
        out.root_was_declared = true;
    } else {
        let (root, score) = score_for_content(dom, &stats, &out);
        out.content_root = root;
        out.content_score = score;
    }
    out
}

/// `<main>`, `role="main"`, or a lone `<article>` — the author telling us directly.
fn pick_declared_root(dom: &Dom) -> Option<NodeRef> {
    if let Some(m) = dom.find_tag(DOCUMENT, "main") {
        return Some(m);
    }
    for r in dom.descendants(DOCUMENT) {
        if dom
            .node(r)
            .attr("role")
            .is_some_and(|x| x.eq_ignore_ascii_case("main"))
        {
            return Some(r);
        }
    }
    let articles = dom.find_all_tags(DOCUMENT, "article");
    if articles.len() == 1 {
        return Some(articles[0]);
    }
    None
}

/// Remove everything the user's own rules select, and everything under it.
///
/// Runs after the heuristics and after the modal exception, so a zap always wins. If the
/// user hid a cookie dialog on their bank's site, they meant it.
fn apply_user_hides(dom: &Dom, out: &mut Boilerplate, rules: Option<&SelectorIndex>) {
    let Some(rules) = rules.filter(|r| !r.is_empty()) else {
        return;
    };
    for r in dom.descendants(DOCUMENT) {
        if out.reason(r) == Some(RemovalReason::UserHidden) {
            continue;
        }
        let node = dom.node(r);
        if !matches!(node.kind, DomNodeKind::Element { .. }) {
            continue;
        }
        // Hiding `body` would leave a blank page with no way back, which is the one
        // outcome §17 forbids.
        if node.is_element("html") || node.is_element("body") {
            continue;
        }
        if rules.matches(&ZapElement::new(dom, r)) {
            out.removed.insert(r, RemovalReason::UserHidden);
            for d in dom.descendants(r).skip(1) {
                out.removed.insert(d, RemovalReason::UserHidden);
            }
        }
    }
}

fn mark_removals(
    dom: &Dom,
    stats: &[NodeStats],
    out: &mut Boilerplate,
    cosmetic: Option<&SelectorIndex>,
) {
    // Duplicate detection needs a first pass over block text.
    //
    // The subtlety that makes this correct: a chain of single-child wrappers
    // (`<div><div><div>content</div></div></div>`) has the *same* collapsed text at every
    // level, so a naive count sees three copies of the page's only content and removes all
    // of it. Nodes whose text equals their parent's are pass-through wrappers, not
    // repetitions, and are skipped on both the counting and the removal pass.
    let is_wrapper = |r: NodeRef| -> bool {
        dom.parent(r)
            .is_some_and(|p| stats[p as usize].text_len == stats[r as usize].text_len)
            && dom.parent(r).is_some_and(|p| dom.children(p).len() == 1)
    };

    let mut text_counts: HashMap<u64, usize> = HashMap::new();
    for r in dom.descendants(DOCUMENT) {
        let node = dom.node(r);
        if !matches!(node.kind, DomNodeKind::Element { .. }) {
            continue;
        }
        if matches!(
            node.tag().map(std::string::ToString::to_string).as_deref(),
            Some("div" | "section" | "li" | "aside")
        ) {
            let s = stats[r as usize];
            if s.text_len > 40 && !is_wrapper(r) {
                *text_counts.entry(s.text_hash).or_insert(0) += 1;
            }
        }
    }

    // Which duplicated block we have already kept one copy of. Removing *every* copy
    // would remove the content; the point is to remove the repeats.
    let mut kept_once: HashSet<u64> = HashSet::new();

    let mut protected: HashSet<NodeRef> = HashSet::new();

    for r in dom.descendants(DOCUMENT) {
        if out.is_removed(r) || protected.contains(&r) {
            continue;
        }
        let node = dom.node(r);
        let DomNodeKind::Element { .. } = &node.kind else {
            continue;
        };
        let Some(tag) = node.tag().map(std::string::ToString::to_string) else {
            continue;
        };

        // Never remove structural roots or form machinery.
        if matches!(
            tag.as_str(),
            "html" | "body" | "head" | "form" | "input" | "select" | "textarea"
        ) {
            continue;
        }

        let tokens = tokens_of(dom, r);
        let role = node.attr("role").unwrap_or_default().to_ascii_lowercase();

        // --- the modal exception, checked before any removal rule ---
        let dialog_like = role == "dialog"
            || role == "alertdialog"
            || tag == "dialog"
            || has_token(&tokens, MODAL_TOKENS);
        if dialog_like && is_essential_dialog(dom, r) {
            protected.insert(r);
            for d in dom.descendants(r) {
                protected.insert(d);
            }
            continue;
        }

        let reason =
            if cosmetic.is_some_and(|c| !c.is_empty() && c.matches(&ZapElement::new(dom, r))) {
                // An element-hiding rule from the filter lists. It is an ad by declaration
                // rather than by guess, but it is still an automatic removal, so it lands in
                // the report under the same reason and the same recovery path.
                Some(RemovalReason::Advertisement)
            } else if is_tracking_pixel(dom, r)
                || (has_token(&tokens, TRACKING_TOKENS) && stats[r as usize].text_len == 0)
            {
                Some(RemovalReason::Tracking)
            } else if has_token(&tokens, AD_TOKENS)
                || tag == "ins" && tokens.iter().any(|t| t.contains("adsbygoogle"))
            {
                Some(RemovalReason::Advertisement)
            } else if has_token(&tokens, CONSENT_TOKENS) {
                Some(RemovalReason::ConsentBanner)
            } else if dialog_like {
                Some(RemovalReason::ModalNoise)
            } else if has_token(&tokens, RECOMMENDATION_TOKENS) {
                Some(RemovalReason::RecommendationFeed)
            } else if has_token(&tokens, DECORATIVE_TOKENS) {
                Some(RemovalReason::Decorative)
            } else if is_navigation_list(dom, r, stats) {
                Some(RemovalReason::NavigationNoise)
            } else if is_hidden(dom, r, stats) {
                Some(RemovalReason::HiddenContent)
            } else if tag == "iframe" {
                // An iframe we cannot render is noise unless it declares a useful title.
                let has_title = node.attr("title").is_some_and(|t| t.trim().len() > 3);
                if has_title {
                    None
                } else {
                    Some(RemovalReason::Decorative)
                }
            } else {
                let s = stats[r as usize];
                let repeated = s.text_len > 40
                    && !is_wrapper(r)
                    && text_counts.get(&s.text_hash).copied().unwrap_or(0) >= 3;
                if repeated && !kept_once.insert(s.text_hash) {
                    Some(RemovalReason::DuplicateContent)
                } else {
                    None
                }
            };

        if let Some(reason) = reason {
            // Removing an ancestor removes everything under it; record only the top of
            // each removed subtree so the report reads as one entry, not a hundred.
            out.removed.insert(r, reason);
            for d in dom.descendants(r).skip(1) {
                out.removed.insert(d, reason);
            }
        }
    }

    // Anything protected by the modal exception wins over an ancestor's removal.
    for p in protected {
        out.removed.remove(&p);
    }
}

/// Readability-style density scoring.
fn score_for_content(
    dom: &Dom,
    stats: &[NodeStats],
    removed: &Boilerplate,
) -> (Option<NodeRef>, f32) {
    let mut best: Option<(NodeRef, f32)> = None;

    for r in dom.descendants(DOCUMENT) {
        if removed.is_removed(r) {
            continue;
        }
        let node = dom.node(r);
        let Some(tag) = node.tag().map(std::string::ToString::to_string) else {
            continue;
        };
        if !matches!(
            tag.as_str(),
            "div" | "section" | "article" | "main" | "td" | "body"
        ) {
            continue;
        }

        let s = stats[r as usize];
        let text_len = s.text_len as usize;
        if text_len < 100 {
            continue;
        }

        let mut score = 0.0f32;

        // Classic readability: commas approximate sentence structure across languages
        // that use them, and paragraph count approximates prose.
        score += s.commas as f32;
        score += (text_len as f32 / 100.0).min(30.0);
        score += s.paragraphs as f32 * 3.0;

        // Link density: a block that is mostly links is navigation, not prose.
        let link_density = if text_len == 0 {
            1.0
        } else {
            f32::from(u16::try_from(s.link_text_len).unwrap_or(u16::MAX)) / text_len as f32
        };
        score *= (1.0 - link_density).max(0.05);

        // Tag and token weights.
        score += match tag.as_str() {
            "article" | "main" => 25.0,
            "section" => 8.0,
            "div" => 3.0,
            _ => 0.0,
        };
        let tokens = tokens_of(dom, r);
        if has_token(&tokens, POSITIVE_TOKENS) {
            score += 20.0;
        }
        if has_token(&tokens, NEGATIVE_TOKENS) {
            score -= 25.0;
        }
        if dom.is_inside(r, &["nav", "aside", "footer", "header"]) {
            score -= 30.0;
        }
        if node.attr("role").is_some_and(|x| {
            matches!(
                x.to_ascii_lowercase().as_str(),
                "navigation" | "banner" | "contentinfo"
            )
        }) {
            score -= 30.0;
        }
        if let Some(itemprop) = node.attr("itemprop") {
            if itemprop.eq_ignore_ascii_case("articleBody") {
                score += 40.0;
            }
        }

        if best.is_none_or(|(_, b)| score > b) {
            best = Some((r, score));
        }
    }

    best.map_or((None, 0.0), |(r, s)| (Some(r), s))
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

    fn text_of_root(d: &Dom, b: &Boilerplate) -> String {
        b.content_root
            .map_or_else(String::new, |r| d.collapsed_text(r))
    }

    #[test]
    fn declared_main_wins_without_guessing() {
        let d = dom(
            "<body><nav>Home About</nav><main><p>The real article text goes here.</p></main></body>",
        );
        let b = analyze(&d, true);
        assert!(b.root_was_declared);
        assert!(text_of_root(&d, &b).contains("real article"));
    }

    #[test]
    fn density_scoring_finds_the_article_without_landmarks() {
        let d = dom(
            "<body>
               <div class='sidebar'><a href='/1'>One</a><a href='/2'>Two</a><a href='/3'>Three</a></div>
               <div class='post-content'>
                 <p>Rust uses ownership to manage memory, which is a substantial idea worth several sentences.</p>
                 <p>The ownership model consists of three rules, each of which matters, and together they remove whole classes of bug.</p>
                 <p>Borrowing lets you reference data without taking ownership, which is what makes the model usable in practice.</p>
               </div>
             </body>",
        );
        let b = analyze(&d, true);
        assert!(
            text_of_root(&d, &b).contains("ownership model"),
            "picked the wrong root"
        );
    }

    #[test]
    fn ad_slots_are_removed_with_a_reason() {
        let d = dom("<body><div class='ad-slot'>Buy now!</div><p>Content.</p></body>");
        let b = analyze(&d, true);
        let ad = d.find_all_tags(DOCUMENT, "div")[0];
        assert_eq!(b.reason(ad), Some(RemovalReason::Advertisement));
    }

    #[test]
    fn cookie_banners_are_removed() {
        let d =
            dom("<body><div id='cookie-consent'>We value your privacy</div><p>Content.</p></body>");
        let b = analyze(&d, true);
        let banner = d.find_id("cookie-consent").unwrap();
        assert_eq!(b.reason(banner), Some(RemovalReason::ConsentBanner));
    }

    #[test]
    fn recommendation_carousels_are_removed() {
        let d = dom(
            "<body><aside class='related-posts'><a href='/a'>You may also like</a></aside></body>",
        );
        let b = analyze(&d, true);
        let aside = d.find_tag(DOCUMENT, "aside").unwrap();
        assert_eq!(b.reason(aside), Some(RemovalReason::RecommendationFeed));
    }

    #[test]
    fn hidden_content_is_removed() {
        let d = dom(r#"<body>
                 <div style="display:none">hidden text</div>
                 <div hidden>also hidden</div>
                 <div style="position:absolute;left:-9999px">offscreen</div>
               </body>"#);
        let b = analyze(&d, true);
        let divs = d.find_all_tags(DOCUMENT, "div");
        for div in divs {
            assert_eq!(
                b.reason(div),
                Some(RemovalReason::HiddenContent),
                "{}",
                d.path_of(div)
            );
        }
    }

    #[test]
    fn tracking_pixels_are_removed() {
        let d =
            dom(r#"<body><img src="/t.gif" width="1" height="1"><img src="/photo.jpg"></body>"#);
        let b = analyze(&d, true);
        let imgs = d.find_all_tags(DOCUMENT, "img");
        assert_eq!(b.reason(imgs[0]), Some(RemovalReason::Tracking));
        assert!(b.reason(imgs[1]).is_none(), "a real photo must survive");
    }

    #[test]
    fn a_login_dialog_is_never_dropped() {
        // §8's modal exception. Dropping this removes the user's only way forward.
        let d = dom(r#"<body><div role="dialog" class="modal">
                 <form><input type="email" name="e"><input type="password" name="p">
                 <button type="submit">Sign in</button></form>
               </div></body>"#);
        let b = analyze(&d, true);
        let dialog = d.find_all_tags(DOCUMENT, "div")[0];
        assert!(!b.is_removed(dialog), "a login dialog must be kept");
        let pw = d
            .descendants(DOCUMENT)
            .find(|r| d.node(*r).attr("type") == Some("password"));
        assert!(!b.is_removed(pw.unwrap()));
    }

    #[test]
    fn a_confirm_deny_dialog_is_never_dropped() {
        let d = dom(r#"<body><div role="alertdialog" class="overlay">
                 <p>Allow notifications?</p><button>Allow</button><button>Deny</button>
               </div></body>"#);
        let b = analyze(&d, true);
        assert!(!b.is_removed(d.find_all_tags(DOCUMENT, "div")[0]));
    }

    #[test]
    fn a_newsletter_overlay_with_no_choice_is_dropped() {
        let d = dom(
            r#"<body><div class="newsletter-modal"><p>Subscribe to our newsletter!</p></div></body>"#,
        );
        let b = analyze(&d, true);
        assert_eq!(
            b.reason(d.find_all_tags(DOCUMENT, "div")[0]),
            Some(RemovalReason::ModalNoise)
        );
    }

    #[test]
    fn hidden_form_inputs_are_never_removed() {
        // §13.4: these carry CSRF tokens and must be resubmitted verbatim.
        let d = dom(r#"<body><form><input type="hidden" name="csrf" value="abc"></form></body>"#);
        let b = analyze(&d, true);
        let input = d.find_tag(DOCUMENT, "input").unwrap();
        assert!(!b.is_removed(input));
    }

    #[test]
    fn repeated_blocks_are_flagged_as_duplicates_but_one_copy_survives() {
        let block =
            "<div>This exact paragraph of text is repeated many times over on this page.</div>";
        let d = dom(&format!("<body>{}</body>", block.repeat(4)));
        let b = analyze(&d, true);
        let divs = d.find_all_tags(DOCUMENT, "div");
        let removed = divs
            .iter()
            .filter(|x| b.reason(**x) == Some(RemovalReason::DuplicateContent))
            .count();
        assert_eq!(removed, 3, "three repeats removed, one copy kept");
        assert!(
            divs.iter().any(|x| b.reason(*x).is_none()),
            "the content itself must survive"
        );
    }

    #[test]
    fn nested_wrapper_chains_are_not_mistaken_for_duplicates() {
        // The false positive that removed an entire search-results page: a chain of
        // single-child wrappers has identical text at every level.
        let d = dom("<body><div><div><div><div class='result'>\
             A search result with a substantial snippet of text underneath its title.\
             </div></div></div></div></body>");
        let b = analyze(&d, true);
        for div in d.find_all_tags(DOCUMENT, "div") {
            assert_ne!(
                b.reason(div),
                Some(RemovalReason::DuplicateContent),
                "wrapper chain wrongly removed: {}",
                d.path_of(div)
            );
        }
    }

    #[test]
    fn a_realistic_results_page_keeps_its_results() {
        let results: String = (0..10)
            .map(|i| {
                format!(
                    "<div class='result'><div class='links_main'><a href='/r/{i}'>Result title {i}</a>\
                     <div class='snippet'>A distinct snippet of descriptive text for result number {i}, \
                     long enough to count as content.</div></div></div>"
                )
            })
            .collect();
        let d = dom(&format!("<body><div id='links'>{results}</div></body>"));
        let b = analyze(&d, true);
        let removed = d
            .find_all_tags(DOCUMENT, "div")
            .into_iter()
            .filter(|x| b.reason(*x).is_some())
            .count();
        assert_eq!(removed, 0, "a results page must not be filtered away");
    }

    #[test]
    fn disabling_removal_removes_nothing() {
        let d = dom("<body><div class='ad-slot'>Buy now!</div></body>");
        let b = analyze(&d, false);
        assert_eq!(b.removed_count(), 0);
    }

    #[test]
    fn token_matching_does_not_fire_on_innocent_words() {
        // "header" must not match the "ad" token; "adaptive" must not either.
        let d = dom("<body><div class='adaptive-layout'><p>Some ordinary content here that is long enough to matter for scoring purposes.</p></div></body>");
        let b = analyze(&d, true);
        let div = d.find_all_tags(DOCUMENT, "div")[0];
        assert!(
            b.reason(div).is_none(),
            "false positive on 'adaptive-layout'"
        );
    }

    #[test]
    fn every_removal_reaches_the_filter_report() {
        let d = dom(
            "<body><div class='ad-slot'>Ad</div><div id='gdpr'>Consent</div><p>Real.</p></body>",
        );
        let b = analyze(&d, true);
        let mut report = FilterReport::default();
        b.write_report(&d, &mut report);
        assert!(report.total_removals() >= 2);
        let reasons: Vec<RemovalReason> = report.removals.iter().map(|r| r.reason).collect();
        assert!(reasons.contains(&RemovalReason::Advertisement));
        assert!(reasons.contains(&RemovalReason::ConsentBanner));
        // The report must name where each removal came from.
        assert!(report.removals.iter().all(|r| !r.path.is_empty()));
    }

    #[test]
    fn a_link_menu_is_removed_as_navigation_noise() {
        // A language switcher: many items, every one a bare link with a short label.
        let items: String = (0..20)
            .map(|i| format!("<li><a href=\"/lang/{i}\">Language {i}</a></li>"))
            .collect();
        let d = dom(&format!(
            "<body><main><ul>{items}</ul><p>The article text.</p></main></body>"
        ));
        let b = analyze(&d, true);
        let list = d.find_tag(DOCUMENT, "ul").unwrap();
        assert_eq!(b.reason(list), Some(RemovalReason::NavigationNoise));
    }

    #[test]
    fn a_prose_list_containing_links_is_kept() {
        // The false positive that matters: a real list whose items say something.
        let items: String = (0..20)
            .map(|i| {
                format!(
                    "<li>Item {i} explains something at length and links to \
                     <a href=\"/x/{i}\">a source</a> partway through.</li>"
                )
            })
            .collect();
        let d = dom(&format!("<body><main><ul>{items}</ul></main></body>"));
        let b = analyze(&d, true);
        let list = d.find_tag(DOCUMENT, "ul").unwrap();
        assert!(b.reason(list).is_none(), "a list of prose must survive");
    }

    #[test]
    fn a_short_link_list_is_kept() {
        // Three links is a "see also", not a menu.
        let d = dom(
            "<body><main><ul><li><a href='/a'>A</a></li><li><a href='/b'>B</a></li>\
             <li><a href='/c'>C</a></li></ul></main></body>",
        );
        let b = analyze(&d, true);
        assert!(b.reason(d.find_tag(DOCUMENT, "ul").unwrap()).is_none());
    }

    #[test]
    fn empty_document_does_not_panic() {
        let b = analyze(&dom(""), true);
        assert_eq!(b.removed_count(), 0);
    }

    #[test]
    fn nav_heavy_block_loses_to_prose() {
        let d = dom(
            "<body>
               <div class='menu'><a href='/1'>Products</a><a href='/2'>Pricing</a><a href='/3'>Docs</a><a href='/4'>Blog</a><a href='/5'>Support</a><a href='/6'>Contact</a></div>
               <div><p>A genuine paragraph of prose that carries the actual meaning of this page and runs on for a while.</p><p>And a second paragraph, because articles have more than one.</p></div>
             </body>",
        );
        let b = analyze(&d, true);
        assert!(text_of_root(&d, &b).contains("genuine paragraph"));
    }
}
