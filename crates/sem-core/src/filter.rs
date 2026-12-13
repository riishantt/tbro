//! What the content filter removed, and why (§8).
//!
//! False positives are inevitable in density-based boilerplate removal, so every removal
//! is recorded with its reason and node path. `:filter-report` lists them and a key
//! toggles the removed content back on. Without that recovery path, aggressive filtering
//! would be a bug rather than a feature.

use crate::safetext::SafeText;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemovalReason {
    Advertisement,
    Tracking,
    /// Purely visual furniture with no semantic content.
    Decorative,
    /// Interstitials, overlays, chat widgets.
    ModalNoise,
    /// `display:none`, `hidden`, `aria-hidden`, zero-size.
    HiddenContent,
    /// Repeated verbatim elsewhere on the page, e.g. duplicated `<noscript>`.
    DuplicateContent,
    /// "You might also like" carousels.
    RecommendationFeed,
    ConsentBanner,
    /// Failed readability density scoring.
    LowDensity,
    /// A menu, language switcher, or link list masquerading as content (§8).
    NavigationNoise,
    /// The user pointed at it with the zapper and asked for it to be gone (§8).
    ///
    /// Distinct from the automatic reasons because it is never a false positive: the
    /// user chose it, and it stays chosen until they reset the rule.
    UserHidden,
}

impl RemovalReason {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Advertisement => "advertisement",
            Self::Tracking => "tracking",
            Self::Decorative => "decorative",
            Self::ModalNoise => "modal/overlay",
            Self::HiddenContent => "hidden",
            Self::DuplicateContent => "duplicate",
            Self::RecommendationFeed => "recommendations",
            Self::ConsentBanner => "cookie banner",
            Self::LowDensity => "low text density",
            Self::NavigationNoise => "navigation menu",
            Self::UserHidden => "hidden by you",
        }
    }
}

/// One removal, with enough context to explain and undo it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Removal {
    pub reason: RemovalReason,
    /// Element path, e.g. `body > div.ad-slot > iframe`.
    pub path: String,
    /// First words of what was removed, so the user can recognise a false positive.
    pub preview: SafeText,
    /// Approximate character count removed.
    pub chars: u32,
}

/// The full filter report for one page.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilterReport {
    pub removals: Vec<Removal>,
    /// Network requests the adblock engine stopped before they were sent.
    pub blocked_requests: Vec<BlockedRequest>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockedRequest {
    pub url: String,
    /// The filter rule that matched, for auditability.
    pub rule: Option<String>,
}

impl FilterReport {
    pub fn record(
        &mut self,
        reason: RemovalReason,
        path: impl Into<String>,
        preview: impl AsRef<str>,
        chars: u32,
    ) {
        let preview = SafeText::sanitize(preview).collapse_whitespace();
        let preview = if preview.char_len() > 80 {
            SafeText::sanitize(format!(
                "{}…",
                preview.as_str().chars().take(79).collect::<String>()
            ))
        } else {
            preview
        };
        self.removals.push(Removal {
            reason,
            path: path.into(),
            preview,
            chars,
        });
    }

    pub fn block(&mut self, url: impl Into<String>, rule: Option<String>) {
        self.blocked_requests.push(BlockedRequest {
            url: url.into(),
            rule,
        });
    }

    #[must_use]
    pub fn total_removals(&self) -> usize {
        self.removals.len()
    }

    #[must_use]
    pub fn total_chars_removed(&self) -> u32 {
        self.removals.iter().map(|r| r.chars).sum()
    }

    /// Counts per reason, for the report header.
    #[must_use]
    pub fn by_reason(&self) -> Vec<(RemovalReason, usize)> {
        let mut counts: Vec<(RemovalReason, usize)> = Vec::new();
        for r in &self.removals {
            if let Some(e) = counts.iter_mut().find(|(reason, _)| *reason == r.reason) {
                e.1 += 1;
            } else {
                counts.push((r.reason, 1));
            }
        }
        counts.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
        counts
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.removals.is_empty() && self.blocked_requests.is_empty()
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
    fn report_groups_and_counts() {
        let mut r = FilterReport::default();
        r.record(RemovalReason::Advertisement, "div.ad", "Buy now", 7);
        r.record(RemovalReason::Advertisement, "div.ad2", "Sponsored", 9);
        r.record(
            RemovalReason::ConsentBanner,
            "div.cookie",
            "We value your privacy",
            21,
        );
        assert_eq!(r.total_removals(), 3);
        assert_eq!(r.total_chars_removed(), 37);
        assert_eq!(r.by_reason()[0], (RemovalReason::Advertisement, 2));
    }

    #[test]
    fn preview_is_sanitized_and_truncated() {
        let mut r = FilterReport::default();
        r.record(
            RemovalReason::Decorative,
            "p",
            format!("\u{1b}[31m{}", "x".repeat(200)),
            200,
        );
        let p = r.removals[0].preview.as_str();
        assert!(!p.contains('\u{1b}'));
        assert!(p.chars().count() <= 80);
    }
}
