//! The `Document`: one page, in the one internal model.
//!
//! Every source format — HTML, PDF, Markdown, plain text, RSS, `sem://` internal pages,
//! and offline copies — becomes exactly this. The renderer knows this type and nothing
//! about where it came from, which is what principle 2 ("one internal model") buys.

use crate::capability::{CapabilityReport, PageStatus};
use crate::filter::FilterReport;
use crate::form::{Form, InputPlacement};
use crate::ids::FormId;
use crate::ids::{next_doc_id, DocId, LinkId, NodeId};
use crate::link::LinkIndex;
use crate::node::{Direction, Node, NodeKind};
use crate::pattern::{PagePattern, RenderPolicy};
use crate::safetext::SafeText;
use serde::{Deserialize, Serialize};
use std::time::SystemTime;
use url::Url;

/// Which adapter produced this document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    #[default]
    Html,
    Pdf,
    Markdown,
    PlainText,
    Feed,
    /// A `sem://` page: history, bookmarks, settings, help, errors.
    Internal,
    /// Rehydrated from the offline store.
    Offline,
}

impl SourceKind {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Html => "HTML",
            Self::Pdf => "PDF",
            Self::Markdown => "Markdown",
            Self::PlainText => "text",
            Self::Feed => "feed",
            Self::Internal => "internal",
            Self::Offline => "offline",
        }
    }
}

/// Bumped whenever the serialized tree changes shape. Offline pages saved with an older
/// version are either migrated or reported honestly as needing a re-fetch (§21.4).
pub const SCHEMA_VERSION: u16 = 1;

/// The URL schemes that address the browser's own pages.
///
/// `tbro` is current; `sem` is the older spelling, kept because it is written into saved
/// bookmarks, history rows, and session files. Both live here, in the one crate every
/// layer depends on, so that "is this one of ours?" cannot be answered two different ways
/// in two different places — which it was, and history filled up with settings pages.
pub const INTERNAL_SCHEMES: &[&str] = &["tbro", "sem"];

/// Whether a scheme addresses one of the browser's own pages.
#[must_use]
pub fn is_internal_scheme(scheme: &str) -> bool {
    INTERNAL_SCHEMES.contains(&scheme)
}

/// One page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Document {
    pub id: DocId,
    pub url: Option<Url>,
    pub title: SafeText,
    pub lang: Option<String>,
    pub direction: Direction,
    pub pattern: PagePattern,
    /// Reading-order tree. Child order is meaningful and never rearranged.
    pub root: Node,
    pub forms: Vec<Form>,
    pub links: LinkIndex,
    pub status: PageStatus,
    pub capabilities: CapabilityReport,
    pub source: SourceKind,
    pub fetched_at: SystemTime,
    pub schema_version: u16,
    /// What the content filter removed, so `:filter-report` can explain and undo it.
    #[serde(default)]
    pub filter: FilterReport,
    /// Subtrees rejected by boilerplate removal, revealed by the "show everything"
    /// toggle (§7.1 step 5). Not serialized to the offline store: it is a debugging
    /// affordance, not content, and doubling the stored tree for it is not worth it.
    #[serde(skip)]
    pub rejected: Vec<Node>,
    /// Author / byline, when the page declared one.
    pub byline: Option<SafeText>,
    /// Publication date as the page stated it, unparsed.
    pub published: Option<SafeText>,
    /// Feed autodiscovery result — powers the `gr` hint (§7.3).
    pub feed_url: Option<Url>,
    /// Canonical URL, when declared.
    pub canonical: Option<Url>,
    /// A `<meta http-equiv="refresh">` the page declared.
    ///
    /// Meta refresh is a redirect that needs no JavaScript, and plenty of sites still use
    /// it for moved pages. Ignoring it leaves the reader on a stub that says "click here
    /// to be redirected" — technically the page they asked for, and useless.
    #[serde(default)]
    pub refresh: Option<MetaRefresh>,
    /// Document outline for the `Document` pattern's sidebar and PDF `ToC`.
    #[serde(default)]
    pub outline: Vec<OutlineEntry>,
}

/// A declared `<meta http-equiv="refresh">`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetaRefresh {
    /// Delay in seconds, as the page declared it.
    pub seconds: u32,
    /// Where it points. `None` means "reload this page", which we never act on: an
    /// auto-reloading page in a terminal browser is a loop with no way out.
    pub url: Option<Url>,
}

impl MetaRefresh {
    /// Should the browser follow this automatically?
    ///
    /// Only an immediate redirect to a *different* page. A long delay is a courtesy
    /// notice the reader may want to interrupt, and a self-refresh is a poll we will not
    /// participate in.
    #[must_use]
    pub fn is_immediate(&self) -> bool {
        self.seconds <= 5 && self.url.is_some()
    }
}

/// One entry in the document outline / PDF table of contents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutlineEntry {
    pub level: u8,
    pub title: SafeText,
    pub node_id: NodeId,
    /// PDF page number, when applicable.
    pub page: Option<u32>,
}

impl Document {
    /// An empty document. Adapters build on top of this so no field is ever forgotten.
    #[must_use]
    pub fn empty(source: SourceKind) -> Self {
        Self {
            id: next_doc_id(),
            url: None,
            title: SafeText::empty(),
            lang: None,
            direction: Direction::Ltr,
            pattern: PagePattern::Unknown,
            root: Node::new(
                NodeId(0),
                NodeKind::Article {
                    children: Vec::new(),
                },
            ),
            forms: Vec::new(),
            links: LinkIndex::default(),
            status: PageStatus::Complete,
            capabilities: CapabilityReport::default(),
            source,
            fetched_at: SystemTime::now(),
            schema_version: SCHEMA_VERSION,
            filter: FilterReport::default(),
            rejected: Vec::new(),
            byline: None,
            published: None,
            feed_url: None,
            canonical: None,
            refresh: None,
            outline: Vec::new(),
        }
    }

    /// The host shown in the title bar, IDNA-decoded for display.
    #[must_use]
    pub fn host(&self) -> Option<&str> {
        self.url.as_ref().and_then(Url::host_str)
    }

    /// Title for the tab strip, falling back to the host and then the URL.
    #[must_use]
    pub fn display_title(&self) -> String {
        if !self.title.is_blank() {
            return self.title.to_string();
        }
        if let Some(h) = self.host() {
            return h.to_string();
        }
        self.url
            .as_ref()
            .map_or_else(|| "(untitled)".to_string(), ToString::to_string)
    }

    #[must_use]
    pub fn policy(&self) -> RenderPolicy {
        RenderPolicy::for_pattern(self.pattern)
    }

    #[must_use]
    pub fn form(&self, id: FormId) -> Option<&Form> {
        self.forms.iter().find(|f| f.id == id)
    }

    pub fn form_mut(&mut self, id: FormId) -> Option<&mut Form> {
        self.forms.iter_mut().find(|f| f.id == id)
    }

    /// The form promoted to the left pane under the primary-action exception, if any.
    #[must_use]
    pub fn primary_form(&self) -> Option<&Form> {
        self.forms
            .iter()
            .find(|f| f.placement == InputPlacement::PrimaryContent)
    }

    #[must_use]
    pub fn link(&self, id: LinkId) -> Option<&crate::link::LinkRef> {
        self.links.get(id)
    }

    /// Full extracted text, in reading order. Backs `--dump`, in-page search, the
    /// history index, and read-time estimation.
    #[must_use]
    pub fn plain_text(&self) -> String {
        self.root.plain_text()
    }

    /// Word count, using whitespace segmentation for space-delimited scripts and a
    /// character-based estimate for CJK, which does not use spaces.
    #[must_use]
    pub fn word_count(&self) -> usize {
        count_words(&self.plain_text())
    }

    /// Estimated reading time in minutes, minimum 1 (§22).
    #[must_use]
    pub fn read_time_minutes(&self) -> usize {
        (self.word_count() / 230).max(1)
    }

    #[must_use]
    pub fn node_count(&self) -> usize {
        self.root.count()
    }

    /// The element path recorded for a node, when the adapter knew one.
    #[must_use]
    pub fn zap_path(&self, id: NodeId) -> Option<&str> {
        self.root
            .find(id)
            .and_then(|n| n.meta.as_ref())
            .and_then(|m| m.zap_path.as_deref())
    }

    /// Hide a node now, and record why in the filter report.
    ///
    /// The zapper's immediate half. The persistent half is a [`crate::ZapRule`] the
    /// caller stores; this only makes the current page agree with it. Returns false when
    /// the node is not in the tree, which happens if the page reloaded underneath.
    pub fn hide_node(&mut self, id: NodeId) -> bool {
        let Some(node) = self.root.remove_descendant(id) else {
            return false;
        };
        let path = node
            .meta
            .as_ref()
            .and_then(|m| m.zap_path.clone())
            .unwrap_or_else(|| "element".to_string());
        let preview = node.plain_text();
        let chars = preview.len() as u32;
        self.filter
            .record(crate::RemovalReason::UserHidden, path, &preview, chars);
        // Keep it reachable: "show everything" is the escape hatch for a mis-aimed zap,
        // and §8 requires every removal to be recoverable.
        self.rejected.push(node);
        self.outline.clear();
        self.derive_outline();
        true
    }

    /// Find the node a `#fragment` targets.
    #[must_use]
    pub fn find_anchor(&self, fragment: &str) -> Option<NodeId> {
        let mut found = None;
        self.root.walk(&mut |n| {
            if found.is_none() && n.anchor() == Some(fragment) {
                found = Some(n.id);
            }
        });
        found
    }

    /// Build the outline from the heading structure. Adapters that have a better source
    /// (PDF bookmarks) set `outline` directly and skip this.
    pub fn derive_outline(&mut self) {
        if !self.outline.is_empty() {
            return;
        }
        let mut entries = Vec::new();
        self.root.walk(&mut |n| match &n.kind {
            NodeKind::Heading { level, spans } => {
                let title =
                    SafeText::sanitize(crate::node::spans_text(spans)).collapse_whitespace();
                if !title.is_blank() {
                    entries.push(OutlineEntry {
                        level: *level,
                        title,
                        node_id: n.id,
                        page: None,
                    });
                }
            }
            NodeKind::Section {
                level,
                heading: Some(h),
                ..
            } => {
                if let NodeKind::Heading { spans, .. } = &h.kind {
                    let title =
                        SafeText::sanitize(crate::node::spans_text(spans)).collapse_whitespace();
                    if !title.is_blank() {
                        entries.push(OutlineEntry {
                            level: *level,
                            title,
                            node_id: h.id,
                            page: None,
                        });
                    }
                }
            }
            _ => {}
        });
        entries.dedup_by(|a, b| a.node_id == b.node_id);
        self.outline = entries;
    }

    /// True when this document was produced by an adapter that had to guess a lot.
    #[must_use]
    pub fn is_low_confidence(&self) -> bool {
        self.capabilities.extraction_confidence < 0.5
    }
}

/// Word counting that does not fall apart on CJK.
///
/// Latin, Devanagari, Arabic and friends are space-delimited, so whitespace splitting
/// works. Chinese and Japanese are not, and splitting them on spaces reports a 4000-word
/// article as 12 words — which would make the read-time estimate nonsense on exactly the
/// non-Latin sites this browser targets. CJK is counted per character and divided by an
/// average characters-per-word factor instead.
#[must_use]
pub fn count_words(text: &str) -> usize {
    let mut cjk_chars = 0usize;
    let mut other = String::with_capacity(text.len());
    for ch in text.chars() {
        if is_cjk(ch) {
            cjk_chars += 1;
            other.push(' ');
        } else {
            other.push(ch);
        }
    }
    let spaced = other
        .split_whitespace()
        .filter(|w| w.chars().any(char::is_alphanumeric))
        .count();
    // ~1.7 characters per word is the commonly used factor for Chinese text.
    spaced + (cjk_chars as f32 / 1.7).round() as usize
}

const fn is_cjk(c: char) -> bool {
    matches!(c,
        '\u{3040}'..='\u{30ff}'   // hiragana + katakana
        | '\u{3400}'..='\u{4dbf}' // CJK ext A
        | '\u{4e00}'..='\u{9fff}' // CJK unified
        | '\u{f900}'..='\u{faff}' // compatibility ideographs
        | '\u{ac00}'..='\u{d7af}' // hangul syllables
    )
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
    use crate::ids::IdGen;
    use crate::node::Span;

    fn doc_with(children: Vec<Node>) -> Document {
        let mut d = Document::empty(SourceKind::Html);
        let mut g = IdGen::new();
        d.root = Node::new(g.node(), NodeKind::Article { children });
        d
    }

    #[test]
    fn empty_document_is_coherent() {
        let d = Document::empty(SourceKind::Html);
        assert_eq!(d.schema_version, SCHEMA_VERSION);
        assert_eq!(d.status, PageStatus::Complete);
        assert_eq!(d.display_title(), "(untitled)");
    }

    #[test]
    fn display_title_falls_back_to_host() {
        let mut d = Document::empty(SourceKind::Html);
        d.url = Some(Url::parse("https://example.test/a/b").unwrap());
        assert_eq!(d.display_title(), "example.test");
        d.title = SafeText::sanitize("Real Title");
        assert_eq!(d.display_title(), "Real Title");
    }

    #[test]
    fn cjk_word_count_is_not_absurd() {
        // Without CJK handling this would count as 1 "word".
        let text = "这是一个关于所有权的段落".repeat(10);
        let n = count_words(&text);
        assert!(n > 50, "expected a realistic CJK word count, got {n}");
    }

    #[test]
    fn latin_word_count_is_exact() {
        assert_eq!(count_words("one two three four"), 4);
        assert_eq!(count_words("  spaced   out  "), 2);
    }

    #[test]
    fn read_time_is_at_least_one_minute() {
        let d = doc_with(vec![]);
        assert_eq!(d.read_time_minutes(), 1);
    }

    #[test]
    fn outline_derives_from_headings() {
        let mut g = IdGen::new();
        let h1 = Node::new(
            g.node(),
            NodeKind::Heading {
                level: 1,
                spans: vec![Span::text("Top")],
            },
        );
        let h2 = Node::new(
            g.node(),
            NodeKind::Heading {
                level: 2,
                spans: vec![Span::text("Sub")],
            },
        );
        let mut d = doc_with(vec![h1, h2]);
        d.derive_outline();
        assert_eq!(d.outline.len(), 2);
        assert_eq!(d.outline[0].title.as_str(), "Top");
        assert_eq!(d.outline[1].level, 2);
    }

    #[test]
    fn fragment_lookup_finds_anchored_nodes() {
        let mut g = IdGen::new();
        let mut n = Node::new(
            g.node(),
            NodeKind::Paragraph {
                spans: vec![Span::text("x")],
            },
        );
        let target = n.id;
        n.meta = Some(Box::new(crate::node::NodeMetadata {
            anchor: Some("install".into()),
            ..Default::default()
        }));
        let d = doc_with(vec![n]);
        assert_eq!(d.find_anchor("install"), Some(target));
        assert_eq!(d.find_anchor("nope"), None);
    }
}
