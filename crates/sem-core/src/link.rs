//! Links, their roles, and pagination (§16).
//!
//! A real page has 200–400 links. Dumping them all into a panel is unusable, so every
//! link gets a role from its tree position, anchor-text quality, and repetition across
//! the page, and the panel shows `Content` + `Action` by default with a visible count of
//! what is hidden.

use crate::ids::{LinkId, NodeId};
use crate::safetext::SafeText;
use serde::{Deserialize, Serialize};
use url::Url;

/// What a link is *for*, structurally.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkRole {
    /// Inside `<main>` / `<article>`: part of what the user came to read.
    #[default]
    Content,
    /// Inside `<nav>` or a repeated site-wide menu.
    Navigation,
    /// Next / previous / numbered page.
    Pagination,
    /// Performs something: "Add to cart", "Reply", "Download".
    Action,
    Footer,
    /// Privacy policy, terms, cookie settings, language switchers.
    Utility,
    /// Points off-site from a content region.
    External,
}

impl LinkRole {
    /// Shown in the links panel without pressing `L`.
    #[must_use]
    pub const fn shown_by_default(self) -> bool {
        matches!(
            self,
            Self::Content | Self::Action | Self::External | Self::Pagination
        )
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Content => "content",
            Self::Navigation => "nav",
            Self::Pagination => "page",
            Self::Action => "action",
            Self::Footer => "footer",
            Self::Utility => "utility",
            Self::External => "external",
        }
    }
}

/// Which direction a pagination link goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageRel {
    Next,
    Prev,
    First,
    Last,
    /// A numbered page link, e.g. "3".
    Numbered(u32),
}

/// One extracted link.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinkRef {
    pub id: LinkId,
    /// Absolute, resolved against the document base.
    pub url: Url,
    /// The accessible name: anchor text, or `aria-label`/`title`/image `alt` when the
    /// anchor text is empty or non-descriptive.
    pub text: SafeText,
    pub role: LinkRole,
    /// Where in reading order the link sits, for `f` hint mode and jump-to-source.
    pub node_id: Option<NodeId>,
    pub title: Option<SafeText>,
    pub rel: Option<String>,
    /// Set when this link is part of a pagination run.
    pub page_rel: Option<PageRel>,
    /// How many times this exact URL appeared. High counts imply chrome, not content.
    pub occurrences: u32,
    /// Ranking score, higher is more likely to be what the user wants.
    pub score: f32,
    /// True when the target host differs from the document host.
    pub off_site: bool,
    /// Punycode/homograph warning for the displayed host (§23.5).
    pub homograph_warning: bool,
}

impl LinkRef {
    #[must_use]
    pub fn new(id: LinkId, url: Url, text: SafeText) -> Self {
        Self {
            id,
            url,
            text,
            role: LinkRole::Content,
            node_id: None,
            title: None,
            rel: None,
            page_rel: None,
            occurrences: 1,
            score: 0.0,
            off_site: false,
            homograph_warning: false,
        }
    }

    /// What the links panel shows for this entry.
    #[must_use]
    pub fn display_text(&self) -> String {
        if self.text.is_blank() {
            // Anchor with no accessible name: fall back to a readable slice of the URL
            // rather than showing an empty row.
            let path = self.url.path().trim_matches('/');
            if path.is_empty() {
                self.url.host_str().unwrap_or(self.url.as_str()).to_string()
            } else {
                path.rsplit('/')
                    .next()
                    .unwrap_or(path)
                    .replace(['-', '_'], " ")
            }
        } else {
            self.text.to_string()
        }
    }

    /// Anchor text that carries no information — a strong signal for down-ranking.
    #[must_use]
    pub fn is_generic_text(&self) -> bool {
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
            "…",
            "...",
            ">",
            ">>",
            "»",
            "और पढ़ें",
            "阅读更多",
            "更多",
            "ver más",
            "leer más",
            "المزيد",
            "اقرأ المزيد",
        ];
        let t = self.text.to_lowercase();
        let t = t.trim();
        t.is_empty() || GENERIC.contains(&t)
    }
}

/// The links panel's view of a document's links.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LinkIndex {
    pub links: Vec<LinkRef>,
}

impl LinkIndex {
    #[must_use]
    pub fn new(links: Vec<LinkRef>) -> Self {
        Self { links }
    }

    #[must_use]
    pub fn get(&self, id: LinkId) -> Option<&LinkRef> {
        self.links.iter().find(|l| l.id == id)
    }

    /// Links shown without pressing `L`, best first.
    #[must_use]
    pub fn primary(&self) -> Vec<&LinkRef> {
        let mut v: Vec<&LinkRef> = self
            .links
            .iter()
            .filter(|l| l.role.shown_by_default())
            .collect();
        v.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        v
    }

    /// Everything, in document order — what `L` reveals.
    #[must_use]
    pub fn all(&self) -> &[LinkRef] {
        &self.links
    }

    /// How many links `L` would additionally reveal.
    #[must_use]
    pub fn hidden_count(&self) -> usize {
        self.links
            .iter()
            .filter(|l| !l.role.shown_by_default())
            .count()
    }

    #[must_use]
    pub fn by_role(&self, role: LinkRole) -> Vec<&LinkRef> {
        self.links.iter().filter(|l| l.role == role).collect()
    }

    /// The `]]` target.
    #[must_use]
    pub fn next_page(&self) -> Option<&LinkRef> {
        self.links
            .iter()
            .find(|l| l.page_rel == Some(PageRel::Next))
    }

    /// The `[[` target.
    #[must_use]
    pub fn prev_page(&self) -> Option<&LinkRef> {
        self.links
            .iter()
            .find(|l| l.page_rel == Some(PageRel::Prev))
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.links.is_empty()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.links.len()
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

    fn link(id: u32, url: &str, text: &str, role: LinkRole, score: f32) -> LinkRef {
        LinkRef {
            role,
            score,
            ..LinkRef::new(
                LinkId(id),
                Url::parse(url).unwrap(),
                SafeText::sanitize(text),
            )
        }
    }

    #[test]
    fn primary_hides_nav_and_footer_and_counts_them() {
        let idx = LinkIndex::new(vec![
            link(
                0,
                "https://a.test/article",
                "Real article",
                LinkRole::Content,
                0.9,
            ),
            link(1, "https://a.test/home", "Home", LinkRole::Navigation, 0.1),
            link(2, "https://a.test/tos", "Terms", LinkRole::Footer, 0.05),
            link(
                3,
                "https://a.test/buy",
                "Add to cart",
                LinkRole::Action,
                0.8,
            ),
        ]);
        let primary = idx.primary();
        assert_eq!(primary.len(), 2);
        assert_eq!(primary[0].text.as_str(), "Real article");
        assert_eq!(idx.hidden_count(), 2);
    }

    #[test]
    fn generic_anchor_text_is_recognised_multilingually() {
        for t in ["click here", "Read More", "更多", "المزيد", "  "] {
            let l = link(0, "https://a.test/x", t, LinkRole::Content, 0.0);
            assert!(l.is_generic_text(), "{t:?} should be generic");
        }
        assert!(!link(
            0,
            "https://a.test/x",
            "Rust ownership rules",
            LinkRole::Content,
            0.0
        )
        .is_generic_text());
    }

    #[test]
    fn empty_anchor_text_falls_back_to_the_url_slug() {
        let l = link(
            0,
            "https://a.test/blog/rust-ownership",
            "",
            LinkRole::Content,
            0.0,
        );
        assert_eq!(l.display_text(), "rust ownership");
    }

    #[test]
    fn pagination_links_are_addressable() {
        let mut next = link(0, "https://a.test/p/2", "Next", LinkRole::Pagination, 0.5);
        next.page_rel = Some(PageRel::Next);
        let mut prev = link(1, "https://a.test/p/0", "Prev", LinkRole::Pagination, 0.5);
        prev.page_rel = Some(PageRel::Prev);
        let idx = LinkIndex::new(vec![next, prev]);
        assert_eq!(idx.next_page().unwrap().url.path(), "/p/2");
        assert_eq!(idx.prev_page().unwrap().url.path(), "/p/0");
    }
}
