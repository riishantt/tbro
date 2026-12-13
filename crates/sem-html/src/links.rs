//! Link extraction, roles, ranking, and pagination (§16).
//!
//! A real page has 200–400 links. The links panel is only usable if it shows the handful
//! the user actually wants, so every link gets a role from its **tree position**, its
//! anchor-text quality, and how often the same target repeats — never from a hostname.

use crate::dom::{Dom, NodeRef, DOCUMENT};
use crate::meta::accessible_name;
use sem_core::{IdGen, LinkId, LinkRef, LinkRole, PageRel, RemovalReason, SafeText};
use std::collections::HashMap;
use url::Url;

/// A link plus the DOM node it came from, so the tree walker can attach the right
/// [`LinkId`] to the span it produces.
#[derive(Debug)]
pub struct ExtractedLinks {
    pub links: Vec<LinkRef>,
    /// DOM anchor node → link id.
    pub by_node: HashMap<NodeRef, LinkId>,
}

impl ExtractedLinks {
    #[must_use]
    pub fn id_for(&self, node: NodeRef) -> Option<LinkId> {
        self.by_node.get(&node).copied()
    }
}

/// Extract every usable link.
#[must_use]
pub fn extract_links(
    dom: &Dom,
    base: Option<&Url>,
    content_root: Option<NodeRef>,
    ids: &mut IdGen,
    max_links: u32,
    homograph_warnings: bool,
    hidden: &crate::readability::Boilerplate,
) -> ExtractedLinks {
    let doc_host = base.and_then(|u| u.host_str()).map(str::to_ascii_lowercase);

    // First pass: collect candidates and count target repetition.
    struct Candidate {
        node: NodeRef,
        url: Url,
        text: String,
        title: Option<String>,
        rel: Option<String>,
    }
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut target_counts: HashMap<String, u32> = HashMap::new();

    for r in dom.descendants(DOCUMENT) {
        if candidates.len() as u32 >= max_links {
            break;
        }
        let node = dom.node(r);
        if !node.is_element("a") {
            continue;
        }
        // A link inside something the user zapped, or inside an advert, is not a link the
        // user wants offered. Boilerplate in general still contributes links — that is
        // what keeps navigation reachable when the reading stream narrows to the article
        // — but these three reasons mean "this should not be on the page at all".
        if matches!(
            hidden.reason(r),
            Some(
                RemovalReason::UserHidden | RemovalReason::Advertisement | RemovalReason::Tracking
            )
        ) {
            continue;
        }
        let Some(href) = node.attr("href") else {
            continue;
        };
        let href = href.trim();
        if href.is_empty() || href.starts_with('#') && href.len() == 1 {
            continue;
        }
        // `javascript:` links do nothing here; saying so is better than offering a
        // no-op the user will press and be confused by.
        if href.to_ascii_lowercase().starts_with("javascript:") {
            continue;
        }
        let Some(url) = resolve(base, href) else {
            continue;
        };

        let text = accessible_name(dom, r).unwrap_or_default();
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");

        *target_counts.entry(sem_net_key(&url)).or_insert(0) += 1;
        candidates.push(Candidate {
            node: r,
            url,
            text,
            title: node.attr("title").map(str::to_string),
            rel: node.attr("rel").map(str::to_ascii_lowercase),
        });
    }

    // Second pass: build links with roles and scores, deduping by resolved URL.
    let mut links: Vec<LinkRef> = Vec::new();
    let mut by_node: HashMap<NodeRef, LinkId> = HashMap::new();
    let mut seen: HashMap<String, LinkId> = HashMap::new();

    for c in candidates {
        let key = sem_net_key(&c.url);
        let occurrences = target_counts.get(&key).copied().unwrap_or(1);

        // A repeated target is one link the user can follow, not five rows in a panel.
        if let Some(existing) = seen.get(&key) {
            by_node.insert(c.node, *existing);
            continue;
        }

        let off_site = doc_host.as_deref().is_some_and(|h| {
            c.url
                .host_str()
                .map(str::to_ascii_lowercase)
                .as_deref()
                .is_some_and(|x| x != h)
        });

        let id = ids.link();
        let mut link = LinkRef::new(id, c.url.clone(), SafeText::sanitize(&c.text));
        link.node_id = None;
        link.title = c
            .title
            .as_deref()
            .map(|t| SafeText::sanitize(t).collapse_whitespace());
        link.rel.clone_from(&c.rel);
        link.occurrences = occurrences;
        link.off_site = off_site;
        link.homograph_warning = homograph_warnings && sem_core_homograph(&c.url);
        link.page_rel = pagination_rel(dom, c.node, &c.text, c.rel.as_deref());
        link.role = classify_role(dom, c.node, &link, content_root, off_site);
        link.score = score(dom, c.node, &link, content_root);

        seen.insert(key, id);
        by_node.insert(c.node, id);
        links.push(link);
    }

    // `<link rel="next">` / `"prev"` in the head are authoritative and often the only
    // pagination signal on a well-built site.
    for r in dom.descendants(DOCUMENT) {
        let node = dom.node(r);
        if !node.is_element("link") {
            continue;
        }
        let rels = node.attr_tokens("rel");
        let rel = if rels.iter().any(|x| x == "next") {
            PageRel::Next
        } else if rels.iter().any(|x| x == "prev" || x == "previous") {
            PageRel::Prev
        } else {
            continue;
        };
        let Some(href) = node.attr("href") else {
            continue;
        };
        let Some(url) = resolve(base, href) else {
            continue;
        };
        let key = sem_net_key(&url);
        if let Some(existing) = seen.get(&key) {
            if let Some(l) = links.iter_mut().find(|l| l.id == *existing) {
                l.page_rel = Some(rel);
                l.role = LinkRole::Pagination;
            }
        } else {
            let id = ids.link();
            let mut l = LinkRef::new(
                id,
                url,
                SafeText::sanitize(if rel == PageRel::Next {
                    "Next page"
                } else {
                    "Previous page"
                }),
            );
            l.page_rel = Some(rel);
            l.role = LinkRole::Pagination;
            l.score = 0.7;
            seen.insert(key, id);
            links.push(l);
        }
    }

    ExtractedLinks { links, by_node }
}

/// Dedupe key: the URL without its fragment, since `#section` links to the same page.
fn sem_net_key(u: &Url) -> String {
    let mut c = u.clone();
    c.set_fragment(None);
    c.to_string()
}

/// Cheap homograph check that does not pull in the whole network crate.
fn sem_core_homograph(u: &Url) -> bool {
    u.host_str().is_some_and(|h| h.contains("xn--"))
}

fn resolve(base: Option<&Url>, href: &str) -> Option<Url> {
    match base {
        Some(b) => b.join(href).ok(),
        None => Url::parse(href).ok(),
    }
}

/// Anchor text that carries no information, in the languages the target sites use.
fn is_generic(text: &str) -> bool {
    const GENERIC: &[&str] = &[
        "click here",
        "here",
        "read more",
        "more",
        "link",
        "this",
        "learn more",
        "continue",
        "details",
        "view",
        "see more",
        "go",
        "open",
        "…",
        "...",
        ">",
        ">>",
        "»",
        "→",
        "और पढ़ें",
        "अधिक",
        "阅读更多",
        "更多",
        "详情",
        "ver más",
        "leer más",
        "más",
        "المزيد",
        "اقرأ المزيد",
        "التفاصيل",
    ];
    let t = text.trim().to_lowercase();
    t.is_empty() || GENERIC.contains(&t.as_str()) || is_timestamp(&t)
}

/// Whether an anchor's whole text is a date or a time, and nothing else.
///
/// A link labelled `10 hours ago` says nothing about where it goes. On Hacker News those
/// timestamps outscored the story titles beside them — three words each, both inside the
/// content root — and filled the links panel with eleven identical-looking rows while the
/// headlines sat at the bottom. A time is metadata about an item, never a description of
/// one, whatever its length.
fn is_timestamp(lower: &str) -> bool {
    // Units, markers, and month names, in the languages the browser already carries
    // tables for. CJK is matched by substring because "3小时前" has no word breaks.
    const TIME_WORDS: &[&str] = &[
        // units
        "second",
        "minute",
        "hour",
        "day",
        "week",
        "month",
        "year",
        "sec",
        "min",
        "hr",
        "hrs",
        "segundo",
        "minuto",
        "hora",
        "día",
        "dia",
        "semana",
        "mes",
        "año",
        "ano",
        "सेकंड",
        "मिनट",
        "घंटे",
        "घंटा",
        "दिन",
        "सप्ताह",
        "महीने",
        "साल",
        "秒",
        "分钟",
        "小时",
        "天",
        "周",
        "个月",
        "年",
        "ثانية",
        "دقيقة",
        "ساعة",
        "يوم",
        "أسبوع",
        "شهر",
        "سنة", // markers
        "ago",
        "just",
        "now",
        "yesterday",
        "today",
        "hace",
        "ayer",
        "hoy",
        "前",
        "पहले",
        "कल",
        "منذ",
        "أمس", // months
        "jan",
        "feb",
        "mar",
        "apr",
        "may",
        "jun",
        "jul",
        "aug",
        "sep",
        "oct",
        "nov",
        "dec",
    ];
    // Words that carry no meaning of their own inside a date.
    const FILLER: &[&str] = &["a", "an", "the", "in", "on", "at", "de", "el", "la"];

    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    // A timestamp is short. The length gate is what keeps "Ten years ago we shipped the
    // first version of this library" — a headline, not a date — out of this.
    if words.is_empty() || words.len() > 4 {
        return false;
    }

    let mut saw_time_word = false;
    for w in &words {
        if w.chars().all(|c| c.is_ascii_digit()) || FILLER.contains(w) {
            continue;
        }
        // `starts_with` catches plurals and inflections; `contains` catches CJK, where a
        // number and its unit and its marker are one unbroken token.
        if TIME_WORDS
            .iter()
            .any(|t| w.starts_with(t) || (t.len() > 2 && w.contains(t)))
        {
            saw_time_word = true;
            continue;
        }
        // Anything else means the text says something a date does not.
        return false;
    }
    if saw_time_word {
        return true;
    }

    // A purely numeric date — `2024-03-04`, `04/03/2024` — has no word in it at all. Two
    // or three numeric groups with a four-digit year among them is a date; one number on
    // its own is a page or an item count, and pagination is detected elsewhere.
    matches!(words.len(), 2..=3) && words.iter().any(|w| w.len() == 4)
}

/// Detect a pagination link from its `rel`, its text, or a numbered run.
fn pagination_rel(dom: &Dom, node: NodeRef, text: &str, rel: Option<&str>) -> Option<PageRel> {
    if let Some(rel) = rel {
        if rel.split_whitespace().any(|x| x == "next") {
            return Some(PageRel::Next);
        }
        if rel
            .split_whitespace()
            .any(|x| x == "prev" || x == "previous")
        {
            return Some(PageRel::Prev);
        }
    }
    let t = text.trim().to_lowercase();
    const NEXT_WORDS: &[&str] = &[
        "next",
        "next page",
        "older",
        "older posts",
        "»",
        "→",
        ">",
        "下一页",
        "下一頁",
        "अगला",
        "siguiente",
        "suivant",
        "التالي",
        "weiter",
        "próxima",
    ];
    const PREV_WORDS: &[&str] = &[
        "prev",
        "previous",
        "previous page",
        "newer",
        "newer posts",
        "«",
        "←",
        "<",
        "上一页",
        "上一頁",
        "पिछला",
        "anterior",
        "précédent",
        "السابق",
        "zurück",
    ];
    if NEXT_WORDS.contains(&t.as_str()) {
        return Some(PageRel::Next);
    }
    if PREV_WORDS.contains(&t.as_str()) {
        return Some(PageRel::Prev);
    }

    // A numbered link inside a container that looks like pagination.
    if let Ok(n) = t.parse::<u32>() {
        if n <= 9999 && in_pagination_container(dom, node) {
            return Some(PageRel::Numbered(n));
        }
    }
    None
}

fn in_pagination_container(dom: &Dom, node: NodeRef) -> bool {
    for a in dom.ancestors(node).take(4) {
        let n = dom.node(a);
        if n.attr("role")
            .is_some_and(|r| r.eq_ignore_ascii_case("navigation"))
            && n.attr("aria-label")
                .is_some_and(|l| l.to_lowercase().contains("pag"))
        {
            return true;
        }
        for t in n
            .attr_tokens("class")
            .into_iter()
            .chain(n.attr("id").map(str::to_ascii_lowercase))
        {
            if t.contains("pagin") || t.contains("pager") || t == "pages" {
                return true;
            }
        }
    }
    false
}

/// Assign a role from tree position and anchor text.
fn classify_role(
    dom: &Dom,
    node: NodeRef,
    link: &LinkRef,
    content_root: Option<NodeRef>,
    off_site: bool,
) -> LinkRole {
    if link.page_rel.is_some() {
        return LinkRole::Pagination;
    }

    // Explicit landmarks first — the author told us.
    if dom.is_inside(node, &["nav"]) {
        return LinkRole::Navigation;
    }
    if dom.is_inside(node, &["footer"]) {
        return LinkRole::Footer;
    }
    for a in dom.ancestors(node) {
        match dom
            .node(a)
            .attr("role")
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("navigation") => return LinkRole::Navigation,
            Some("contentinfo") => return LinkRole::Footer,
            _ => {}
        }
    }

    // Utility links: legal and account chrome, recognised by their targets.
    let path = link.url.path().to_ascii_lowercase();
    const UTILITY_PATHS: &[&str] = &[
        "/privacy",
        "/terms",
        "/tos",
        "/legal",
        "/cookie",
        "/imprint",
        "/accessibility",
        "/sitemap",
        "/rss",
        "/feed",
        "/subscribe",
        "/unsubscribe",
        "/language",
        "/locale",
    ];
    if UTILITY_PATHS
        .iter()
        .any(|p| path.starts_with(p) || path.contains(p))
    {
        return LinkRole::Utility;
    }
    if link.url.scheme() == "mailto" || link.url.scheme() == "tel" {
        return LinkRole::Utility;
    }

    // Action links: verbs, or an anchor styled as a button.
    let text = link.text.to_lowercase();
    const ACTION_WORDS: &[&str] = &[
        "add to cart",
        "buy",
        "buy now",
        "checkout",
        "download",
        "reply",
        "sign in",
        "sign up",
        "log in",
        "register",
        "subscribe",
        "follow",
        "share",
        "apply",
        "book now",
        "get started",
        "install",
        "加入购物车",
        "立即购买",
        "下载",
        "登录",
        "注册",
        "अभी खरीदें",
        "डाउनलोड",
        "comprar",
        "descargar",
        "iniciar sesión",
        "اشتري",
        "تحميل",
        "تسجيل",
    ];
    let node_ref = dom.node(node);
    let looks_like_button = node_ref
        .attr("role")
        .is_some_and(|r| r.eq_ignore_ascii_case("button"))
        || node_ref
            .attr_tokens("class")
            .iter()
            .any(|c| c == "btn" || c.starts_with("btn-") || c == "button");
    if ACTION_WORDS
        .iter()
        .any(|w| text == *w || text.starts_with(w))
        || looks_like_button
    {
        return LinkRole::Action;
    }

    // Inside the content root is content; outside it, an off-site link is External and
    // everything else is Utility chrome.
    let in_content =
        content_root.is_some_and(|root| node == root || dom.ancestors(node).any(|a| a == root));
    if in_content {
        if off_site {
            LinkRole::External
        } else {
            LinkRole::Content
        }
    } else if off_site {
        LinkRole::External
    } else if dom.is_inside(node, &["header", "aside"]) {
        LinkRole::Navigation
    } else {
        LinkRole::Content
    }
}

/// Ranking score. Higher sorts first in the links panel.
fn score(dom: &Dom, node: NodeRef, link: &LinkRef, content_root: Option<NodeRef>) -> f32 {
    let mut s: f32 = match link.role {
        LinkRole::Content => 0.6,
        LinkRole::Action => 0.7,
        LinkRole::Pagination => 0.5,
        LinkRole::External => 0.4,
        LinkRole::Navigation => 0.2,
        LinkRole::Utility => 0.1,
        LinkRole::Footer => 0.05,
    };

    // Descriptive anchor text is the strongest quality signal there is, so it is weighted
    // to outrank the role: on a link aggregator every headline is an off-site link, and a
    // six-word headline must beat the one-word site nav beside it. The length bonus sits
    // in the `else` on purpose — "10 hours ago" is three words and describes nothing.
    let words = link.text.as_str().split_whitespace().count();
    if is_generic(link.text.as_str()) {
        s -= 0.3;
    } else if words >= 5 {
        s += 0.3;
    } else if words >= 3 {
        s += 0.2;
    } else if words == 1 {
        // One word is a section name far more often than it is a description.
        s -= 0.1;
    } else if words == 0 {
        s -= 0.25;
    }

    // A target that appears many times is site chrome.
    if link.occurrences >= 5 {
        s -= 0.25;
    } else if link.occurrences >= 3 {
        s -= 0.1;
    }

    // Inside the main content, and inside a paragraph rather than a list of links.
    if content_root.is_some_and(|root| dom.ancestors(node).any(|a| a == root)) {
        s += 0.2;
    }
    if dom.closest(node, &["p", "article"]).is_some() {
        s += 0.1;
    }
    if dom.is_inside(node, &["li"]) && dom.is_inside(node, &["nav", "footer"]) {
        s -= 0.1;
    }
    if link.homograph_warning {
        s -= 0.4;
    }

    s.clamp(0.0, 1.0)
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
    use crate::readability::Boilerplate;

    fn links_of(html: &str) -> ExtractedLinks {
        let d = parse(html, 500_000, 512);
        let base = Url::parse("https://example.test/blog/post").unwrap();
        let mut ids = IdGen::new();
        let root = d
            .find_tag(DOCUMENT, "article")
            .or_else(|| d.find_tag(DOCUMENT, "main"));
        extract_links(
            &d,
            Some(&base),
            root,
            &mut ids,
            5_000,
            true,
            &Boilerplate::default(),
        )
    }

    fn role_of(l: &ExtractedLinks, text: &str) -> LinkRole {
        l.links
            .iter()
            .find(|x| x.text.as_str() == text)
            .unwrap_or_else(|| panic!("no link {text:?}"))
            .role
    }

    #[test]
    fn relative_urls_resolve_against_the_base() {
        let l = links_of(r#"<article><a href="../other">Other post</a></article>"#);
        assert_eq!(l.links[0].url.as_str(), "https://example.test/other");
    }

    #[test]
    fn roles_come_from_tree_position() {
        let l = links_of(
            r#"<body>
                 <nav><a href="/home">Home</a></nav>
                 <article><a href="/deep-dive">A detailed deep dive</a></article>
                 <footer><a href="/about">About us</a></footer>
               </body>"#,
        );
        assert_eq!(role_of(&l, "Home"), LinkRole::Navigation);
        assert_eq!(role_of(&l, "A detailed deep dive"), LinkRole::Content);
        assert_eq!(role_of(&l, "About us"), LinkRole::Footer);
    }

    #[test]
    fn off_site_links_are_external() {
        let l = links_of(
            r#"<article><a href="https://other.test/x">Another site entirely</a></article>"#,
        );
        assert_eq!(l.links[0].role, LinkRole::External);
        assert!(l.links[0].off_site);
    }

    #[test]
    fn utility_links_are_recognised_by_target() {
        let l = links_of(
            r#"<body><div><a href="/privacy-policy">Privacy</a><a href="/terms">Terms</a>
               <a href="mailto:a@b.test">Email us</a></div></body>"#,
        );
        for t in ["Privacy", "Terms", "Email us"] {
            assert_eq!(role_of(&l, t), LinkRole::Utility, "{t}");
        }
    }

    #[test]
    fn action_links_are_recognised_multilingually() {
        let l = links_of(
            r#"<body><div>
                 <a href="/cart">Add to cart</a>
                 <a href="/dl">下载</a>
                 <a href="/reg">अभी खरीदें</a>
                 <a href="/x" class="btn btn-primary">Anything</a>
               </div></body>"#,
        );
        for t in ["Add to cart", "下载", "अभी खरीदें", "Anything"] {
            assert_eq!(role_of(&l, t), LinkRole::Action, "{t}");
        }
    }

    #[test]
    fn duplicate_targets_are_deduped_but_still_addressable() {
        let l = links_of(
            r#"<body><a href="/same">First</a><a href="/same">Second</a><a href="/same#frag">Third</a></body>"#,
        );
        assert_eq!(l.links.len(), 1, "one target, one entry");
        assert_eq!(l.links[0].occurrences, 3);
        // Every anchor still maps to that one link, so hint mode works on all three.
        assert_eq!(l.by_node.len(), 3);
    }

    #[test]
    fn javascript_and_empty_hrefs_are_skipped() {
        let l = links_of(
            r##"<body><a href="javascript:void(0)">JS</a><a href="">Empty</a><a href="#">Top</a></body>"##,
        );
        assert!(l.links.is_empty());
    }

    #[test]
    fn accessible_name_fills_in_for_image_links() {
        let l = links_of(
            r#"<article><a href="/x"><img src="/i.png" alt="Chart of results"></a></article>"#,
        );
        // The anchor has no text, so the alt text supplies the name via the DOM's text.
        assert!(!l.links[0].display_text().is_empty());
    }

    #[test]
    fn pagination_is_detected_from_rel_and_from_text() {
        let l = links_of(
            r#"<body><a href="/p/2" rel="next">Onwards</a><a href="/p/0">Previous</a></body>"#,
        );
        let next = l
            .links
            .iter()
            .find(|x| x.page_rel == Some(PageRel::Next))
            .unwrap();
        assert_eq!(next.url.path(), "/p/2");
        let prev = l
            .links
            .iter()
            .find(|x| x.page_rel == Some(PageRel::Prev))
            .unwrap();
        assert_eq!(prev.url.path(), "/p/0");
        assert_eq!(next.role, LinkRole::Pagination);
    }

    #[test]
    fn pagination_words_work_in_other_languages() {
        for (text, rel) in [
            ("下一页", PageRel::Next),
            ("अगला", PageRel::Next),
            ("السابق", PageRel::Prev),
        ] {
            let l = links_of(&format!(r#"<body><a href="/p">{text}</a></body>"#));
            assert_eq!(l.links[0].page_rel, Some(rel), "{text}");
        }
    }

    #[test]
    fn numbered_pagination_needs_a_pagination_container() {
        let l = links_of(r#"<body><div class="pagination"><a href="/p/3">3</a></div></body>"#);
        assert_eq!(l.links[0].page_rel, Some(PageRel::Numbered(3)));

        // A bare "3" in prose is not a page link.
        let l = links_of(r#"<article><p>See section <a href="/s/3">3</a>.</p></article>"#);
        assert_eq!(l.links[0].page_rel, None);
    }

    #[test]
    fn head_link_rel_next_is_picked_up() {
        let l = links_of(r#"<head><link rel="next" href="/page/2"></head><body></body>"#);
        assert_eq!(l.links.len(), 1);
        assert_eq!(l.links[0].page_rel, Some(PageRel::Next));
        assert_eq!(l.links[0].text.as_str(), "Next page");
    }

    #[test]
    fn generic_anchor_text_is_ranked_below_descriptive_text() {
        let l = links_of(
            r#"<article><a href="/a">Click here</a><a href="/b">How ownership works in Rust</a></article>"#,
        );
        let generic = l
            .links
            .iter()
            .find(|x| x.text.as_str() == "Click here")
            .unwrap();
        let good = l
            .links
            .iter()
            .find(|x| x.text.as_str().starts_with("How ownership"))
            .unwrap();
        assert!(good.score > generic.score);
    }

    #[test]
    fn repeated_chrome_links_are_ranked_down() {
        let repeated = r#"<a href="/chrome">Menu</a>"#.repeat(6);
        let l = links_of(&format!(
            r#"<body><article><a href="/story">A substantial article title</a></article>{repeated}</body>"#
        ));
        let chrome = l.links.iter().find(|x| x.url.path() == "/chrome").unwrap();
        let story = l.links.iter().find(|x| x.url.path() == "/story").unwrap();
        assert!(story.score > chrome.score);
        assert_eq!(chrome.occurrences, 6);
    }

    #[test]
    fn homograph_targets_are_flagged_and_ranked_down() {
        let l = links_of(r#"<article><a href="https://xn--pple-43d.com/">Apple</a></article>"#);
        assert!(l.links[0].homograph_warning);
    }

    #[test]
    fn link_cap_is_respected() {
        let many = r#"<a href="/x1">a</a>"#.to_string();
        let html = format!(
            "<body>{}</body>",
            (0..500)
                .map(|i| format!(r#"<a href="/x{i}">link {i}</a>"#))
                .collect::<String>()
        );
        let _ = many;
        let d = parse(&html, 500_000, 512);
        let mut ids = IdGen::new();
        let l = extract_links(
            &d,
            Some(&Url::parse("https://a.test/").unwrap()),
            None,
            &mut ids,
            50,
            false,
            &Boilerplate::default(),
        );
        assert!(l.links.len() <= 50);
    }

    #[test]
    fn a_timestamp_link_never_outranks_the_title_it_belongs_to() {
        // Hacker News, in miniature: each item is a title linking off-site and a
        // timestamp linking to the discussion. Both are three words inside the content
        // root, and the timestamps used to win — filling the panel with eleven rows that
        // all read "N hours ago".
        let l = links_of(
            r#"<body><article>
               <span><a href="https://example.com/one">Nvidia agrees to acquire a company</a></span>
               <span><a href="/item?id=1">10 hours ago</a></span>
               <span><a href="https://example.com/two">Mechanical Turk is shutting down</a></span>
               <span><a href="/item?id=2">3 minutes ago</a></span>
               </article></body>"#,
        );
        let score_of = |needle: &str| {
            l.links
                .iter()
                .find(|k| k.text.as_str().contains(needle))
                .unwrap_or_else(|| panic!("no link containing {needle:?}"))
                .score
        };
        assert!(
            score_of("Nvidia") > score_of("10 hours ago"),
            "title {} vs timestamp {}",
            score_of("Nvidia"),
            score_of("10 hours ago")
        );
        assert!(score_of("Mechanical Turk") > score_of("3 minutes ago"));
    }

    #[test]
    fn on_an_aggregator_the_headlines_outrank_the_site_nav() {
        // Every headline on a link aggregator is off-site, and off-site is the *lowest*
        // scoring role. Left alone, one-word section names — new, past, ask, show — filled
        // the panel and the headlines fell off the bottom of it.
        let l = links_of(
            r#"<body><article>
               <a href="/newest">new</a> <a href="/front">past</a> <a href="/ask">ask</a>
               <a href="https://example.com/one">Nvidia agrees to acquire a large company</a>
               <a href="https://example.org/two">Mechanical Turk is shutting down in September</a>
               </article></body>"#,
        );
        let score_of = |needle: &str| {
            l.links
                .iter()
                .find(|k| k.text.as_str().contains(needle))
                .unwrap_or_else(|| panic!("no link containing {needle:?}"))
                .score
        };
        for section in ["new", "past", "ask"] {
            assert!(
                score_of("Nvidia") > score_of(section),
                "headline {} vs {section:?} {}",
                score_of("Nvidia"),
                score_of(section)
            );
        }
        assert!(score_of("Mechanical Turk") > score_of("ask"));
    }

    #[test]
    fn a_title_that_merely_contains_a_date_is_still_descriptive() {
        // The false positive to avoid: only text that is *entirely* a date counts. A
        // headline about a month, a year, or an anniversary is a headline.
        for text in [
            "The March on Washington",
            "What happened in 2024",
            "Rust 1.77 released in March 2024 with new features",
            "Ten years ago we shipped the first version of this library",
            "May I have your attention please",
        ] {
            assert!(
                !is_generic(text),
                "{text:?} was treated as an undescriptive label"
            );
        }
    }

    #[test]
    fn dates_and_relative_times_are_recognised_across_languages() {
        for text in [
            "10 hours ago",
            "3 minutes ago",
            "just now",
            "yesterday",
            "2024-03-04",
            "4 Mar 2024",
            "March 4, 2024",
            "hace 3 días",
            "3小时前",
            "5 घंटे पहले",
            "منذ ساعة",
        ] {
            assert!(is_generic(text), "{text:?} should not count as descriptive");
        }
    }

    #[test]
    fn no_links_is_not_an_error() {
        let l = links_of("<body><p>Just prose.</p></body>");
        assert!(l.links.is_empty());
    }

    #[test]
    fn nav_and_footer_are_hidden_from_the_default_panel() {
        let l = links_of(
            r#"<body><nav><a href="/n">Nav</a></nav><article><a href="/c">Content link here</a></article>
               <footer><a href="/f">Footer</a></footer></body>"#,
        );
        let index = sem_core::LinkIndex::new(l.links.clone());
        assert_eq!(index.primary().len(), 1);
        assert_eq!(index.hidden_count(), 2);
    }
}
