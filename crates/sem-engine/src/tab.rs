//! Tabs, per-tab history, and session persistence (§20).
//!
//! Two decisions worth stating:
//!
//! * **Scroll position is anchored to a `NodeId`, never a line number.** Lines shift when
//!   the terminal is resized or the theme changes the wrapping width; nodes do not. This
//!   is what makes "back" restore the place you were actually reading.
//! * **Tabs are suspended, not kept.** A suspended tab drops its semantic tree and keeps
//!   only its URL, title, and scroll anchor, so twenty open tabs cost twenty small
//!   structs rather than twenty parsed documents.

use sem_core::{Document, NodeId, TabId};
use serde::{Deserialize, Serialize};
use url::Url;

/// One entry in a tab's back/forward history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub url: Url,
    pub title: String,
    /// Where the reader was, as a node id (§20).
    pub scroll_anchor: Option<NodeId>,
    /// Percentage through the document, for the status line on restore.
    #[serde(default)]
    pub percent: u8,
}

impl HistoryEntry {
    #[must_use]
    pub fn new(url: Url, title: String) -> Self {
        Self {
            url,
            title,
            scroll_anchor: None,
            percent: 0,
        }
    }
}

/// A tab's navigation history: a stack with a cursor, exactly like a browser's.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TabHistory {
    entries: Vec<HistoryEntry>,
    /// Index of the current entry.
    cursor: usize,
}

impl TabHistory {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Navigate to a new page, discarding any forward history.
    pub fn push(&mut self, entry: HistoryEntry) {
        if !self.entries.is_empty() {
            self.entries.truncate(self.cursor + 1);
        }
        // Re-navigating to the current URL is a reload, not a new entry.
        if self.current().is_some_and(|c| c.url == entry.url) {
            if let Some(cur) = self.entries.get_mut(self.cursor) {
                cur.title = entry.title;
            }
            return;
        }
        self.entries.push(entry);
        self.cursor = self.entries.len() - 1;

        // Bounded: an infinite history is an unbounded memory leak on a long session.
        const MAX: usize = 200;
        if self.entries.len() > MAX {
            let excess = self.entries.len() - MAX;
            self.entries.drain(..excess);
            self.cursor = self.cursor.saturating_sub(excess);
        }
    }

    #[must_use]
    pub fn current(&self) -> Option<&HistoryEntry> {
        self.entries.get(self.cursor)
    }

    pub fn current_mut(&mut self) -> Option<&mut HistoryEntry> {
        self.entries.get_mut(self.cursor)
    }

    #[must_use]
    pub fn can_go_back(&self) -> bool {
        self.cursor > 0
    }

    #[must_use]
    pub fn can_go_forward(&self) -> bool {
        self.cursor + 1 < self.entries.len()
    }

    /// Step back, returning the entry to load.
    pub fn back(&mut self) -> Option<&HistoryEntry> {
        if !self.can_go_back() {
            return None;
        }
        self.cursor -= 1;
        self.entries.get(self.cursor)
    }

    pub fn forward(&mut self) -> Option<&HistoryEntry> {
        if !self.can_go_forward() {
            return None;
        }
        self.cursor += 1;
        self.entries.get(self.cursor)
    }

    /// Record where the reader is, so back-navigation can restore it.
    pub fn set_anchor(&mut self, node: Option<NodeId>, percent: u8) {
        if let Some(e) = self.entries.get_mut(self.cursor) {
            e.scroll_anchor = node;
            e.percent = percent;
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[must_use]
    pub fn entries(&self) -> &[HistoryEntry] {
        &self.entries
    }
}

/// How a tab is currently occupied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LoadState {
    #[default]
    Idle,
    Fetching,
    Parsing,
    Classifying,
    Rendering,
}

impl LoadState {
    /// The progress text in the status line (§25).
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Idle => "",
            Self::Fetching => "Fetching…",
            Self::Parsing => "Parsing…",
            Self::Classifying => "Extracting…",
            Self::Rendering => "Rendering…",
        }
    }

    #[must_use]
    pub const fn is_loading(self) -> bool {
        !matches!(self, Self::Idle)
    }
}

/// One tab.
#[derive(Debug)]
pub struct Tab {
    pub id: TabId,
    pub url: Option<Url>,
    pub title: String,
    /// `None` while loading, or after suspension.
    pub page: Option<Document>,
    pub load_state: LoadState,
    /// Anchored to a node id, not a line (§20).
    pub scroll_anchor: Option<NodeId>,
    /// Scroll offset in rendered lines, recomputed from the anchor after a resize.
    pub scroll_line: usize,
    pub history: TabHistory,
    /// A suspended tab has dropped its tree to save memory.
    pub suspended: bool,
    /// Last error, kept so the tab can show it without refetching.
    pub error: Option<String>,
    /// In-page search state.
    pub find_query: Option<String>,
    pub find_index: usize,
    /// Whether the user asked to see filtered-out content.
    pub show_all: bool,
    /// Whether the links panel is showing everything (§16's `L`).
    pub links_reveal_all: bool,
}

impl Tab {
    #[must_use]
    pub fn new() -> Self {
        Self {
            id: sem_core::next_tab_id(),
            url: None,
            title: "New tab".into(),
            page: None,
            load_state: LoadState::Idle,
            scroll_anchor: None,
            scroll_line: 0,
            history: TabHistory::new(),
            suspended: false,
            error: None,
            find_query: None,
            find_index: 0,
            show_all: false,
            links_reveal_all: false,
        }
    }

    /// Title for the tab strip.
    #[must_use]
    pub fn display_title(&self) -> String {
        if self.suspended {
            return format!("{} (suspended)", self.title);
        }
        if let Some(p) = &self.page {
            return p.display_title();
        }
        if self.load_state.is_loading() {
            return format!("{}…", self.title);
        }
        self.title.clone()
    }

    /// Install a freshly loaded document.
    pub fn set_page(&mut self, doc: Document) {
        self.title = doc.display_title();
        self.url.clone_from(&doc.url);
        self.error = None;
        self.suspended = false;
        self.load_state = LoadState::Idle;
        self.find_query = None;
        self.find_index = 0;
        self.page = Some(doc);
    }

    /// Drop the tree, keeping enough to restore the tab on demand (§20).
    pub fn suspend(&mut self) {
        if self.page.is_none() {
            return;
        }
        if let Some(p) = &self.page {
            self.title = p.display_title();
        }
        self.page = None;
        self.suspended = true;
        self.load_state = LoadState::Idle;
    }

    /// Message shown in place of the content for a suspended tab.
    #[must_use]
    pub const fn suspended_message() -> &'static str {
        "Tab suspended — press Enter to restore."
    }

    #[must_use]
    pub fn is_blank(&self) -> bool {
        self.page.is_none() && self.url.is_none() && !self.load_state.is_loading()
    }

    /// Record the current reading position into history.
    pub fn checkpoint(&mut self, anchor: Option<NodeId>, percent: u8) {
        self.scroll_anchor = anchor;
        self.history.set_anchor(anchor, percent);
    }
}

impl Default for Tab {
    fn default() -> Self {
        Self::new()
    }
}

/// A session, for restore after quit or crash (§20).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub version: u16,
    pub tabs: Vec<SessionTab>,
    pub active: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionTab {
    pub url: Option<Url>,
    pub title: String,
    pub history: TabHistory,
}

/// Bumped when the session format changes.
pub const SESSION_VERSION: u16 = 1;

impl Session {
    #[must_use]
    pub fn capture(tabs: &[Tab], active: usize) -> Self {
        Self {
            version: SESSION_VERSION,
            tabs: tabs
                .iter()
                .filter(|t| t.url.is_some())
                .map(|t| SessionTab {
                    url: t.url.clone(),
                    title: t.title.clone(),
                    history: t.history.clone(),
                })
                .collect(),
            active,
        }
    }

    /// Restore tabs. They come back **suspended**: reopening twenty tabs by refetching
    /// twenty pages at startup would be slow and rude to the servers involved.
    #[must_use]
    pub fn restore(&self) -> Vec<Tab> {
        self.tabs
            .iter()
            .map(|s| {
                let mut t = Tab::new();
                t.url.clone_from(&s.url);
                t.title.clone_from(&s.title);
                t.history = s.history.clone();
                t.suspended = s.url.is_some();
                t
            })
            .collect()
    }

    pub fn save(&self, path: &std::path::Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        // Write-then-rename, so a crash mid-write cannot leave a truncated session file
        // that fails to parse on the next start.
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, path)
    }

    /// Load a session, returning `None` when there is none or it is unusable.
    ///
    /// A corrupt session file must never prevent startup: losing the tab list is a small
    /// annoyance, not being able to start the browser is not.
    #[must_use]
    pub fn load(path: &std::path::Path) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        let session: Self = serde_json::from_str(&text).ok()?;
        if session.version != SESSION_VERSION {
            return None;
        }
        Some(session)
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
    use sem_core::SourceKind;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn entry(u: &str) -> HistoryEntry {
        HistoryEntry::new(url(u), u.to_string())
    }

    fn doc(u: &str, title: &str) -> Document {
        let mut d = Document::empty(SourceKind::Html);
        d.url = Some(url(u));
        d.title = sem_core::SafeText::sanitize(title);
        d
    }

    #[test]
    fn history_navigates_back_and_forward() {
        let mut h = TabHistory::new();
        h.push(entry("https://a.test/1"));
        h.push(entry("https://a.test/2"));
        h.push(entry("https://a.test/3"));

        assert!(h.can_go_back());
        assert!(!h.can_go_forward());
        assert_eq!(h.back().unwrap().url.path(), "/2");
        assert_eq!(h.back().unwrap().url.path(), "/1");
        assert!(!h.can_go_back());
        assert_eq!(h.forward().unwrap().url.path(), "/2");
    }

    #[test]
    fn navigating_after_going_back_discards_the_forward_branch() {
        let mut h = TabHistory::new();
        h.push(entry("https://a.test/1"));
        h.push(entry("https://a.test/2"));
        h.back();
        h.push(entry("https://a.test/new"));
        assert!(!h.can_go_forward());
        assert_eq!(h.current().unwrap().url.path(), "/new");
        assert_eq!(h.len(), 2);
    }

    #[test]
    fn reloading_does_not_add_a_history_entry() {
        let mut h = TabHistory::new();
        h.push(entry("https://a.test/1"));
        h.push(entry("https://a.test/1"));
        assert_eq!(h.len(), 1);
    }

    #[test]
    fn scroll_position_is_restored_on_back() {
        // §20: anchored to a node id, because lines shift on resize.
        let mut h = TabHistory::new();
        h.push(entry("https://a.test/article"));
        h.set_anchor(Some(NodeId(42)), 63);
        h.push(entry("https://a.test/other"));

        let restored = h.back().unwrap();
        assert_eq!(restored.scroll_anchor, Some(NodeId(42)));
        assert_eq!(restored.percent, 63);
    }

    #[test]
    fn history_is_bounded() {
        let mut h = TabHistory::new();
        for i in 0..500 {
            h.push(entry(&format!("https://a.test/{i}")));
        }
        assert!(h.len() <= 200);
        // And the cursor still points at the most recent page.
        assert_eq!(h.current().unwrap().url.path(), "/499");
    }

    #[test]
    fn an_empty_history_cannot_move() {
        let mut h = TabHistory::new();
        assert!(h.back().is_none());
        assert!(h.forward().is_none());
        assert!(h.current().is_none());
        assert!(h.is_empty());
    }

    #[test]
    fn a_new_tab_is_blank() {
        let t = Tab::new();
        assert!(t.is_blank());
        assert_eq!(t.display_title(), "New tab");
    }

    #[test]
    fn setting_a_page_updates_title_and_url() {
        let mut t = Tab::new();
        t.set_page(doc("https://a.test/x", "Real Title"));
        assert_eq!(t.display_title(), "Real Title");
        assert_eq!(t.url.as_ref().unwrap().path(), "/x");
        assert!(!t.is_blank());
    }

    #[test]
    fn suspension_drops_the_tree_but_keeps_the_identity() {
        // §20: tabs must not retain full trees indefinitely.
        let mut t = Tab::new();
        t.set_page(doc("https://a.test/x", "Big Article"));
        t.suspend();
        assert!(t.page.is_none(), "the tree must be dropped");
        assert!(t.suspended);
        assert_eq!(t.url.as_ref().unwrap().path(), "/x");
        assert!(t.display_title().contains("Big Article"));
        assert!(t.display_title().contains("suspended"));
        assert!(Tab::suspended_message().contains("Enter"));
    }

    #[test]
    fn suspending_a_blank_tab_is_a_no_op() {
        let mut t = Tab::new();
        t.suspend();
        assert!(!t.suspended);
    }

    #[test]
    fn load_states_have_progress_labels() {
        assert_eq!(LoadState::Fetching.label(), "Fetching…");
        assert!(LoadState::Parsing.is_loading());
        assert!(!LoadState::Idle.is_loading());
        assert!(LoadState::Idle.label().is_empty());
    }

    #[test]
    fn sessions_round_trip_through_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");

        let mut tabs = Vec::new();
        for i in 0..3 {
            let mut t = Tab::new();
            t.set_page(doc(&format!("https://a.test/{i}"), &format!("Page {i}")));
            t.history.push(entry(&format!("https://a.test/{i}")));
            tabs.push(t);
        }
        Session::capture(&tabs, 1).save(&path).unwrap();

        let restored = Session::load(&path).unwrap().restore();
        assert_eq!(restored.len(), 3);
        assert_eq!(restored[1].url.as_ref().unwrap().path(), "/1");
        assert_eq!(restored[1].title, "Page 1");
        // Restored tabs come back suspended rather than refetching everything at startup.
        assert!(restored.iter().all(|t| t.suspended));
    }

    #[test]
    fn blank_tabs_are_not_saved() {
        let tabs = vec![Tab::new(), Tab::new()];
        assert!(Session::capture(&tabs, 0).tabs.is_empty());
    }

    #[test]
    fn a_corrupt_session_file_does_not_prevent_startup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        std::fs::write(&path, "{ this is not json").unwrap();
        assert!(Session::load(&path).is_none());
    }

    #[test]
    fn a_session_from_a_future_version_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        std::fs::write(&path, r#"{"version":9999,"tabs":[],"active":0}"#).unwrap();
        assert!(Session::load(&path).is_none());
    }

    #[test]
    fn a_missing_session_file_is_not_an_error() {
        assert!(Session::load(std::path::Path::new("/nonexistent/session.json")).is_none());
    }

    #[test]
    fn checkpoint_records_the_position_in_history() {
        let mut t = Tab::new();
        t.history.push(entry("https://a.test/x"));
        t.checkpoint(Some(NodeId(7)), 50);
        assert_eq!(t.scroll_anchor, Some(NodeId(7)));
        assert_eq!(t.history.current().unwrap().scroll_anchor, Some(NodeId(7)));
    }
}
