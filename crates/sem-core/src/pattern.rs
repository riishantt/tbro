//! Page patterns and the per-pattern render policy table (§9).
//!
//! The policy table exists so that adding a pattern never requires touching the renderer.
//! The renderer asks the policy what to do; it never matches on the pattern itself.

use serde::{Deserialize, Serialize};

/// What kind of page this is, structurally. Never derived from hostname.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum PagePattern {
    /// Long-form prose with a dominant heading/paragraph structure.
    Article,
    /// A structured document: docs page, spec, paper, PDF with an outline.
    Document,
    /// Repeated result items with a query form present.
    SearchResults,
    /// Syndicated entries — RSS/Atom, or an HTML page shaped like one.
    Feed,
    /// Repeated items with metadata: shopping category, directory, index.
    Listing,
    /// A single item with price / rating / availability metadata.
    Product,
    /// Dense controls and links, little prose: webmail, code host, admin panel.
    Dashboard,
    /// The whole page exists to perform one input action (§13.3).
    PrimaryAction,
    Login,
    Registration,
    /// Alternating speaker structure.
    Conversation,
    /// A page dominated by one large table.
    Table,
    /// Repeated items that are predominantly video/audio.
    MediaListing,
    /// Mostly navigation: a site index or link farm.
    Navigation,
    /// An error page — ours or theirs.
    Error,
    /// Several strong patterns with no winner.
    Mixed,
    #[default]
    Unknown,
}

impl PagePattern {
    /// Short badge for the title bar.
    #[must_use]
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Article => "article",
            Self::Document => "document",
            Self::SearchResults => "results",
            Self::Feed => "feed",
            Self::Listing => "listing",
            Self::Product => "product",
            Self::Dashboard => "dashboard",
            Self::PrimaryAction => "action",
            Self::Login => "login",
            Self::Registration => "signup",
            Self::Conversation => "conversation",
            Self::Table => "table",
            Self::MediaListing => "media",
            Self::Navigation => "nav",
            Self::Error => "error",
            Self::Mixed => "mixed",
            Self::Unknown => "unknown",
        }
    }

    /// One-line explanation shown when the user presses `?` on the badge.
    #[must_use]
    pub const fn describe(self) -> &'static str {
        match self {
            Self::Article => "Long-form prose. Rendered as a reading stream.",
            Self::Document => "Structured document. An outline pane is available.",
            Self::SearchResults => "Search results. The query form is in the right pane.",
            Self::Feed => "Syndicated entries. Each entry is openable.",
            Self::Listing => "Repeated items with metadata, shown as a compact numbered list.",
            Self::Product => "A single item with price and availability metadata.",
            Self::Dashboard => "Dense controls with little prose. Actions dominate.",
            Self::PrimaryAction => "This page exists to perform one action, shown as content.",
            Self::Login => "A sign-in page. The login form is expanded.",
            Self::Registration => "A sign-up page.",
            Self::Conversation => "A transcript. The composer is in the right pane.",
            Self::Table => "Dominated by one table. Horizontal scrolling is available.",
            Self::MediaListing => "Repeated video or audio items. Playback opens externally.",
            Self::Navigation => "Mostly navigation links.",
            Self::Error => "The request did not produce a page.",
            Self::Mixed => "Several patterns with no clear winner.",
            Self::Unknown => "Structure did not match a known pattern.",
        }
    }

    /// All patterns, for the confusion-matrix report.
    #[must_use]
    pub const fn all() -> &'static [Self] {
        &[
            Self::Article,
            Self::Document,
            Self::SearchResults,
            Self::Feed,
            Self::Listing,
            Self::Product,
            Self::Dashboard,
            Self::PrimaryAction,
            Self::Login,
            Self::Registration,
            Self::Conversation,
            Self::Table,
            Self::MediaListing,
            Self::Navigation,
            Self::Error,
            Self::Mixed,
            Self::Unknown,
        ]
    }

    /// Parse a label from a fixture manifest.
    #[must_use]
    pub fn from_label(s: &str) -> Option<Self> {
        let s = s.trim().to_ascii_lowercase().replace(['-', ' '], "_");
        Some(match s.as_str() {
            "article" => Self::Article,
            "document" => Self::Document,
            "search_results" | "searchresults" | "results" => Self::SearchResults,
            "feed" => Self::Feed,
            "listing" => Self::Listing,
            "product" => Self::Product,
            "dashboard" => Self::Dashboard,
            "primary_action" | "primaryaction" | "action" => Self::PrimaryAction,
            "login" => Self::Login,
            "registration" | "signup" => Self::Registration,
            "conversation" => Self::Conversation,
            "table" => Self::Table,
            "media_listing" | "medialisting" | "media" => Self::MediaListing,
            "navigation" | "nav" => Self::Navigation,
            "error" => Self::Error,
            "mixed" => Self::Mixed,
            "unknown" => Self::Unknown,
            _ => return None,
        })
    }
}

impl std::fmt::Display for PagePattern {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.badge())
    }
}

/// How the reading stream should present repeated items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemStyle {
    /// Full prose flow; items are not treated specially.
    Prose,
    /// Compact numbered list: `1. Title · meta · price`.
    CompactNumbered,
    /// Transcript with speaker attribution.
    Transcript,
}

/// What the right pane's secondary section should prioritise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarFocus {
    Links,
    /// Document outline / PDF table of contents instead of a links list (§7.2).
    Outline,
    /// Filter and facet forms.
    Filters,
}

/// Per-pattern layout decisions. The renderer consults this table and never matches on
/// `PagePattern` directly, so adding a pattern is a data change.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RenderPolicy {
    pub item_style: ItemStyle,
    pub sidebar: SidebarFocus,
    /// Expand the primary form group on load without waiting for focus.
    pub expand_primary_form: bool,
    /// Show the dominant form as centered content rather than in the right pane.
    pub form_as_content: bool,
    /// Show navigation and footer links by default rather than hiding them behind `L`.
    pub show_all_links: bool,
    /// Show estimated read time in the status bar.
    pub show_read_time: bool,
    /// Reserve extra width for the content pane (long prose reads better narrow, but
    /// tables and dashboards need the room).
    pub wide_content: bool,
}

impl RenderPolicy {
    /// The policy table. This is the whole of §9's "per-pattern `RenderPolicy` drives
    /// layout decisions" requirement.
    #[must_use]
    pub const fn for_pattern(p: PagePattern) -> Self {
        const PROSE: RenderPolicy = RenderPolicy {
            item_style: ItemStyle::Prose,
            sidebar: SidebarFocus::Links,
            expand_primary_form: false,
            form_as_content: false,
            show_all_links: false,
            show_read_time: true,
            wide_content: false,
        };
        match p {
            PagePattern::Article => PROSE,
            PagePattern::Document => RenderPolicy {
                sidebar: SidebarFocus::Outline,
                ..PROSE
            },
            PagePattern::SearchResults => RenderPolicy {
                item_style: ItemStyle::CompactNumbered,
                expand_primary_form: true,
                show_read_time: false,
                ..PROSE
            },
            PagePattern::Feed => RenderPolicy {
                item_style: ItemStyle::CompactNumbered,
                show_read_time: false,
                ..PROSE
            },
            PagePattern::Listing | PagePattern::MediaListing => RenderPolicy {
                item_style: ItemStyle::CompactNumbered,
                sidebar: SidebarFocus::Filters,
                show_read_time: false,
                ..PROSE
            },
            PagePattern::Product => RenderPolicy {
                show_read_time: false,
                ..PROSE
            },
            PagePattern::Dashboard => RenderPolicy {
                sidebar: SidebarFocus::Links,
                show_all_links: true,
                show_read_time: false,
                wide_content: true,
                ..PROSE
            },
            PagePattern::PrimaryAction => RenderPolicy {
                expand_primary_form: true,
                form_as_content: true,
                show_read_time: false,
                ..PROSE
            },
            PagePattern::Login | PagePattern::Registration => RenderPolicy {
                expand_primary_form: true,
                show_read_time: false,
                ..PROSE
            },
            PagePattern::Conversation => RenderPolicy {
                item_style: ItemStyle::Transcript,
                expand_primary_form: true,
                show_read_time: false,
                ..PROSE
            },
            PagePattern::Table => RenderPolicy {
                wide_content: true,
                show_read_time: false,
                ..PROSE
            },
            PagePattern::Navigation => RenderPolicy {
                show_all_links: true,
                show_read_time: false,
                ..PROSE
            },
            PagePattern::Error => RenderPolicy {
                show_read_time: false,
                ..PROSE
            },
            PagePattern::Mixed | PagePattern::Unknown => PROSE,
        }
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
    fn every_pattern_has_a_policy_and_a_badge() {
        for &p in PagePattern::all() {
            let policy = RenderPolicy::for_pattern(p);
            assert!(!p.badge().is_empty());
            assert!(!p.describe().is_empty());
            // Sanity: only the primary-action family promotes a form to content.
            if policy.form_as_content {
                assert_eq!(p, PagePattern::PrimaryAction);
            }
        }
    }

    #[test]
    fn listing_patterns_use_compact_numbering() {
        for p in [
            PagePattern::Listing,
            PagePattern::MediaListing,
            PagePattern::SearchResults,
        ] {
            assert_eq!(
                RenderPolicy::for_pattern(p).item_style,
                ItemStyle::CompactNumbered
            );
        }
    }

    #[test]
    fn documents_get_an_outline_pane_not_a_links_list() {
        assert_eq!(
            RenderPolicy::for_pattern(PagePattern::Document).sidebar,
            SidebarFocus::Outline
        );
    }

    #[test]
    fn labels_round_trip() {
        for &p in PagePattern::all() {
            assert_eq!(PagePattern::from_label(p.badge()), Some(p), "{p}");
        }
    }
}
