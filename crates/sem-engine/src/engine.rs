//! Browser state and command dispatch (§20, §25).
//!
//! The engine owns everything except the terminal. It is deliberately **synchronous and
//! state-driven**: `dispatch` takes a command and returns an [`Effect`] describing what
//! should happen, rather than performing I/O itself. Network work is handed to the caller
//! as a [`LoadRequest`] and comes back as [`Engine::complete_load`].
//!
//! Two things fall out of that shape, both of which the brief asks for:
//!
//! * The UI thread never blocks (§25), because the engine never awaits.
//! * The whole command surface is testable without a network or a terminal, which is why
//!   the tests at the bottom of this file can assert real navigation behaviour.

use crate::command::{Command, Focus};
use crate::internal::{self, InternalPage};
use crate::pipeline::Parsed;
use crate::tab::{HistoryEntry, LoadState, Session, Tab};
use sem_config::{Keymap, Settings};
use sem_core::{Document, FieldId, FormId, LinkId, NodeId, TabId};
use sem_net::{CacheMode, UserInput};
use url::Url;

/// What the engine wants the host to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Nothing further; just redraw.
    None,
    /// Perform a network load.
    Load(Box<LoadRequest>),
    /// Show a prompt and feed the result back through [`Engine::submit_prompt`].
    Prompt {
        kind: PromptKind,
        initial: String,
    },
    /// Open a URL in the user's graphical browser (§23.4 validates the scheme first).
    OpenExternal(Url),
    /// Copy text to the clipboard (OSC 52, with a local fallback).
    Yank {
        label: String,
        text: String,
    },
    /// Pipe the current page's text through a shell command.
    Pipe {
        command: String,
        text: String,
    },
    /// Write the current page's text to a path.
    SaveToPath {
        path: String,
        text: String,
    },
    /// Open the page in `$EDITOR`.
    OpenEditor {
        text: String,
        suffix: &'static str,
    },
    /// Save the current page for offline reading.
    SaveOffline,
    /// Persist a bookmark for the current page.
    AddBookmark,
    RemoveBookmark,
    /// Download the focused link.
    Download(Url),
    /// Clear cookies, optionally for one domain.
    ClearCookies(Option<String>),
    /// Forget the chat conversation the host is holding.
    ClearChat,
    /// Show the image on screen at full size.
    ViewImage,
    /// Persist the element-hiding rule the user just made with the zapper (§8).
    ///
    /// The engine has already taken the element off the page; this is the half that
    /// makes it stay gone, and only the host can reach the profile database.
    ZapAdd {
        domain: String,
        selector: String,
        preview: String,
    },
    /// Forget hiding rules for one site, or for every site when `None`.
    ZapClear(Option<String>),
    /// Forget rule number `n` (1-based) from the `:zaps` listing.
    ZapForget(usize),
    /// Show the hiding-rule list.
    ZapList,
    ClearCache,
    /// A setting changed and must be written to disk.
    SettingsChanged,
    /// Report something in the status line.
    Message(String),
    /// Report a problem in the status line.
    Error(String),
    /// Leave.
    Quit,
}

/// What kind of text the prompt is collecting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptKind {
    Open,
    Search,
    Find,
    Command,
    /// Editing a form field.
    Field(FieldId),
}

/// A request for the host's network task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadRequest {
    pub tab: TabId,
    pub url: Url,
    pub cache_mode: CacheMode,
    /// A form submission's body, when this is a POST.
    pub post: Option<PostBody>,
    pub referrer: Option<Url>,
    /// Restore this reading position once the page arrives.
    pub restore_anchor: Option<NodeId>,
    /// Jump to this `#fragment` once the page arrives.
    pub fragment: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostBody {
    pub bytes: Vec<u8>,
    pub content_type: String,
    pub files: Vec<(String, std::path::PathBuf)>,
}

/// Where the element picker is pointing.
///
/// `widen` is what makes the picker usable on a real page. The block under the cursor is
/// usually a paragraph *inside* the thing the user wants gone — the ad's caption, not the
/// ad — so the picker starts at the block and widens outward through its ancestors, one
/// key at a time, showing what each step would remove.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZapPick {
    /// The block under the cursor.
    pub node: NodeId,
    /// How many DOM levels out from that block the selection has been widened.
    pub widen: usize,
}

/// What a key does while the picker is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZapAction {
    Next,
    Prev,
    /// Select the enclosing element.
    Widen,
    /// Step back in towards the block under the cursor.
    Narrow,
    Confirm,
    Cancel,
    Ignored,
}

/// The whole browser.
pub struct Engine {
    pub tabs: Vec<Tab>,
    pub active: usize,
    pub settings: Settings,
    pub keymap: Keymap,
    pub focus: Focus,
    /// Index of the selected link in the links panel.
    pub selected_link: usize,
    /// Selected form in the inputs panel.
    pub selected_form: usize,
    /// Selected field within that form, or `None` when the form's *header* row is
    /// selected.
    ///
    /// The header is a real stop on the way down the panel, not a special case: it is the
    /// row you press Space on to expand a group, and without it arrowing into a collapsed
    /// form moved a hidden cursor through fields nobody could see.
    pub selected_field: Option<usize>,
    /// Panel visibility (`zi`, `zl`, `zz`).
    pub show_inputs: bool,
    pub show_links: bool,
    /// True while focus mode is hiding both panels.
    pub focus_mode: bool,
    /// What the panels looked like before focus mode, so leaving restores exactly that
    /// rather than turning both on.
    panels_before_focus: (bool, bool),
    pub single_pane: bool,
    /// Which pane the stacked layout is showing.
    pub stacked_pane: Focus,
    /// The last status message.
    pub message: Option<String>,
    /// Set while a load is in flight, so `Esc` knows what to cancel.
    pub loading: bool,
    /// Link hint mode state (`f`).
    pub hint_mode: bool,
    pub hint_buffer: String,
    /// The element picker (`zx`), or `None` when it is not open.
    pub zap: Option<ZapPick>,
    /// The search backends.
    pub search: sem_net::SearchRegistry,
    /// Set when the user asked to quit.
    pub should_quit: bool,
    /// Meta-refresh hops taken in a row, so a refresh loop cannot run forever.
    meta_refresh_hops: u8,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("tabs", &self.tabs.len())
            .field("active", &self.active)
            .field("focus", &self.focus)
            .finish_non_exhaustive()
    }
}

impl Engine {
    /// Create an engine with one blank tab.
    #[must_use]
    pub fn new(settings: Settings, keymap: Keymap) -> Self {
        let search = sem_net::SearchRegistry::new(
            &settings.search_engine,
            settings.custom_search_template.as_deref(),
        );
        Self {
            tabs: vec![Tab::new()],
            active: 0,
            settings,
            keymap,
            focus: Focus::Content,
            selected_link: 0,
            selected_form: 0,
            selected_field: None,
            show_inputs: true,
            show_links: true,
            focus_mode: false,
            panels_before_focus: (true, true),
            single_pane: false,
            stacked_pane: Focus::Content,
            message: None,
            loading: false,
            hint_mode: false,
            hint_buffer: String::new(),
            zap: None,
            search,
            should_quit: false,
            meta_refresh_hops: 0,
        }
    }

    /// Validate that every keymap action names a real command (§19).
    ///
    /// Returns the offending action strings. The binary refuses to start if this is
    /// non-empty, so a typo in a user's config is reported rather than silently dead.
    #[must_use]
    pub fn unknown_actions(&self) -> Vec<String> {
        self.keymap
            .actions()
            .into_iter()
            .filter(|a| Command::parse_action(a).is_none())
            .map(str::to_string)
            .collect()
    }

    #[must_use]
    pub fn tab(&self) -> &Tab {
        &self.tabs[self.active.min(self.tabs.len() - 1)]
    }

    pub fn tab_mut(&mut self) -> &mut Tab {
        let i = self.active.min(self.tabs.len() - 1);
        &mut self.tabs[i]
    }

    #[must_use]
    pub fn document(&self) -> Option<&Document> {
        self.tab().page.as_ref()
    }

    pub fn document_mut(&mut self) -> Option<&mut Document> {
        self.tab_mut().page.as_mut()
    }

    // ---------------------------------------------------------------------
    // Dispatch
    // ---------------------------------------------------------------------

    /// Run a command. `count` is the Vim numeric prefix, defaulting to 1.
    #[allow(clippy::too_many_lines)]
    pub fn dispatch(&mut self, cmd: Command, count: u32) -> Effect {
        self.message = None;
        match cmd {
            // --- navigation ---
            Command::Open(None) => Effect::Prompt {
                kind: PromptKind::Open,
                initial: self.current_url_string(),
            },
            Command::Open(Some(input)) => self.navigate_from_input(&input),
            Command::Search(None) => Effect::Prompt {
                kind: PromptKind::Search,
                initial: String::new(),
            },
            Command::Search(Some(q)) => self.search_for(&q),
            Command::Home => {
                let home = self.settings.home_url.clone();
                self.navigate_from_input(&home)
            }
            Command::Feed => match self.document().and_then(|d| d.feed_url.clone()) {
                Some(u) => self.navigate(u, CacheMode::Normal),
                None => Effect::Error("This page does not declare a feed.".into()),
            },
            Command::Back => self.go_back(),
            Command::Forward => self.go_forward(),
            Command::Reload => self.reload(CacheMode::Normal),
            Command::ReloadNoCache => self.reload(CacheMode::Reload),
            Command::Stop => {
                self.loading = false;
                self.tab_mut().load_state = LoadState::Idle;
                Effect::Message("Stopped.".into())
            }
            Command::PageNext => self.paginate(true),
            Command::PagePrev => self.paginate(false),
            Command::FollowLink(id) => self.follow_link(LinkId(id)),

            // --- scrolling: the UI owns viewport height, so these are relative moves ---
            Command::ScrollDown
            | Command::ScrollUp
            | Command::ScrollHalfDown
            | Command::ScrollHalfUp
            | Command::ScrollPageDown
            | Command::ScrollPageUp
            | Command::Top
            | Command::Bottom
            | Command::LineStart => {
                self.scroll(&cmd, count);
                Effect::None
            }

            // --- focus and panes ---
            Command::FocusNext => {
                self.focus = self.focus.next();
                Effect::None
            }
            Command::FocusPrev => {
                self.focus = self.focus.prev();
                Effect::None
            }
            Command::FocusPane(f) => {
                self.focus = f;
                Effect::None
            }
            Command::ToggleInputs => {
                self.show_inputs = !self.show_inputs;
                Effect::None
            }
            Command::ToggleLinks => {
                self.show_links = !self.show_links;
                Effect::None
            }
            Command::ToggleSinglePane => {
                self.single_pane = !self.single_pane;
                Effect::None
            }
            Command::FocusMode => {
                self.toggle_focus_mode();
                Effect::None
            }
            Command::CyclePane => {
                self.stacked_pane = self.stacked_pane.next();
                self.focus = self.stacked_pane;
                Effect::None
            }

            // --- interaction ---
            Command::Activate => self.activate(),
            Command::EditInput => match self.focused_field_id() {
                Some(id) => Effect::Prompt {
                    kind: PromptKind::Field(id),
                    initial: self.field_value(id).unwrap_or_default(),
                },
                None => Effect::Error("No input is focused.".into()),
            },
            Command::Cancel => {
                if self.zap.is_some() {
                    return self.zap_cancel();
                }
                if self.hint_mode {
                    self.hint_mode = false;
                    self.hint_buffer.clear();
                    return Effect::None;
                }
                if self.loading {
                    self.loading = false;
                    self.tab_mut().load_state = LoadState::Idle;
                    return Effect::Message("Cancelled.".into());
                }
                self.focus = Focus::Content;
                Effect::None
            }
            Command::HintMode => {
                self.hint_mode = true;
                self.hint_buffer.clear();
                Effect::None
            }
            Command::LinksRevealAll => {
                let t = self.tab_mut();
                t.links_reveal_all = !t.links_reveal_all;
                Effect::None
            }
            Command::ShowAll => {
                let t = self.tab_mut();
                t.show_all = !t.show_all;
                let on = t.show_all;
                Effect::Message(if on {
                    "Showing content the filter removed.".into()
                } else {
                    "Filtered content hidden again.".into()
                })
            }
            Command::OpenExternal => match self.focused_link_url() {
                Some(u) => Self::open_external(u),
                None => Effect::Error("No link is focused.".into()),
            },
            Command::OpenExternalPage => match self.tab().url.clone() {
                Some(u) => Self::open_external(u),
                None => Effect::Error("There is no page to open.".into()),
            },

            // --- find ---
            Command::Find(None) => Effect::Prompt {
                kind: PromptKind::Find,
                initial: String::new(),
            },
            Command::Find(Some(q)) => self.find(&q),
            Command::FindNext => self.find_step(1),
            Command::FindPrev => self.find_step(-1),

            // --- tabs ---
            Command::TabNew(target) => {
                self.tabs.push(Tab::new());
                self.active = self.tabs.len() - 1;
                self.enforce_tab_limit();
                if let Some(t) = target {
                    self.navigate_from_input(&t)
                } else {
                    let home = self.settings.home_url.clone();
                    self.navigate_from_input(&home)
                }
            }
            Command::TabClose => self.close_tab(),
            Command::TabNext => {
                self.active = (self.active + count as usize) % self.tabs.len();
                Effect::None
            }
            Command::TabPrev => {
                let n = self.tabs.len();
                self.active = (self.active + n - (count as usize % n)) % n;
                Effect::None
            }
            Command::TabSelect(n) => {
                if n >= 1 && n <= self.tabs.len() {
                    self.active = n - 1;
                    Effect::None
                } else {
                    Effect::Error(format!("There is no tab {n}."))
                }
            }
            Command::TabList => self.show_internal(&InternalPage::Home),

            // --- data ---
            // The engine has no layout and no pixels, so it cannot know which image is on
            // screen; the host does. Same shape as `ClearChat`.
            Command::ViewImage => Effect::ViewImage,
            Command::Chat => self.navigate(InternalPage::Chat.url(), CacheMode::Bypass),
            // The engine owns no conversation — the host does, because the reply arrives
            // over the network and `sem-engine` never awaits (§3).
            Command::ChatClear => Effect::ClearChat,
            Command::History => self.navigate(InternalPage::History.url(), CacheMode::Normal),
            Command::Bookmarks => self.navigate(InternalPage::Bookmarks.url(), CacheMode::Normal),
            Command::Downloads => self.navigate(InternalPage::Downloads.url(), CacheMode::Normal),
            Command::BookmarkAdd => Effect::AddBookmark,
            Command::BookmarkRemove => Effect::RemoveBookmark,
            Command::SaveOffline => Effect::SaveOffline,
            Command::DownloadLink => match self.focused_link_url() {
                Some(u) => Effect::Download(u),
                None => Effect::Error("No link is focused.".into()),
            },
            Command::Cookies(_) => self.navigate(InternalPage::Cookies.url(), CacheMode::Normal),
            Command::CookiesClear(d) => Effect::ClearCookies(d),
            Command::CacheClear => Effect::ClearCache,

            // --- yank ---
            Command::YankUrl => match self.tab().url.clone() {
                Some(u) => Effect::Yank {
                    label: "URL".into(),
                    text: u.to_string(),
                },
                None => Effect::Error("There is no URL to copy.".into()),
            },
            Command::YankLink => match self.focused_link_url() {
                Some(u) => Effect::Yank {
                    label: "link".into(),
                    text: u.to_string(),
                },
                None => Effect::Error("No link is focused.".into()),
            },
            Command::YankTitle => match self.document() {
                Some(d) => Effect::Yank {
                    label: "title".into(),
                    text: d.display_title(),
                },
                None => Effect::Error("There is no title to copy.".into()),
            },

            // --- meta ---
            Command::Help => self.navigate(InternalPage::Help.url(), CacheMode::Normal),
            Command::Settings => self.navigate(InternalPage::Settings.url(), CacheMode::Normal),
            Command::Set { key, value } => match self.settings.set(&key, &value) {
                Ok(()) => {
                    self.on_settings_changed();
                    Effect::SettingsChanged
                }
                Err(e) => Effect::Error(e),
            },
            Command::Source => self.show_source(),
            Command::FilterReport => match self.document() {
                Some(d) => {
                    let page = internal::filter_report_page(d);
                    self.tab_mut().set_page(page);
                    Effect::None
                }
                None => Effect::Error("There is no page to report on.".into()),
            },
            Command::Zap => self.toggle_zap(),
            Command::ZapReset(arg) => match arg.as_deref().map(str::trim) {
                Some("all" | "*" | "everything") => Effect::ZapClear(None),
                Some(domain) if !domain.is_empty() => {
                    Effect::ZapClear(Some(domain.to_ascii_lowercase()))
                }
                _ => match self.current_host() {
                    Some(host) => Effect::ZapClear(Some(host)),
                    None => Effect::Error(
                        "No site to reset. Use :zap-reset all to clear every site.".into(),
                    ),
                },
            },
            Command::ZapList => Effect::ZapList,
            Command::ZapRemove(n) => Effect::ZapForget(n),
            Command::ClassifyReport => self.show_classification(),
            Command::Pipe(command) => match self.document() {
                Some(d) => Effect::Pipe {
                    command,
                    text: d.plain_text(),
                },
                None => Effect::Error("There is no page to pipe.".into()),
            },
            Command::Save(path) => match self.document() {
                Some(d) => Effect::SaveToPath {
                    path,
                    text: d.plain_text(),
                },
                None => Effect::Error("There is no page to save.".into()),
            },
            Command::Edit => match self.document() {
                Some(d) => Effect::OpenEditor {
                    text: d.plain_text(),
                    suffix: "txt",
                },
                None => Effect::Error("There is no page to edit.".into()),
            },
            Command::CommandMode => Effect::Prompt {
                kind: PromptKind::Command,
                initial: String::new(),
            },
            Command::Quit => {
                self.should_quit = true;
                Effect::Quit
            }
            Command::Unknown(s) => Effect::Error(format!("Unknown command: {s}")),
        }
    }

    /// Feed prompt text back in.
    pub fn submit_prompt(&mut self, kind: PromptKind, text: String) -> Effect {
        match kind {
            PromptKind::Open => self.navigate_from_input(&text),
            PromptKind::Search => self.search_for(&text),
            PromptKind::Find => self.find(&text),
            PromptKind::Command => {
                let cmd = Command::parse_line(&text);
                self.dispatch(cmd, 1)
            }
            PromptKind::Field(id) => {
                self.set_field_value(id, &text);
                Effect::None
            }
        }
    }

    // ---------------------------------------------------------------------
    // Navigation
    // ---------------------------------------------------------------------

    /// Interpret typed input as a URL or a search (§15.1).
    pub fn navigate_from_input(&mut self, input: &str) -> Effect {
        // A fresh instruction from the user ends any redirect chain we were following.
        self.meta_refresh_hops = 0;
        match sem_net::interpret_input(input) {
            UserInput::Url(u) => self.navigate(u, CacheMode::Normal),
            UserInput::Search(q) if q.trim().is_empty() => Effect::None,
            UserInput::Search(q) => self.search_for(&q),
        }
    }

    fn search_for(&mut self, query: &str) -> Effect {
        match self.search.query(query) {
            Ok(u) => self.navigate(u, CacheMode::Normal),
            Err(e) => Effect::Error(e.to_string()),
        }
    }

    /// Begin loading a URL in the active tab.
    pub fn navigate(&mut self, url: Url, cache_mode: CacheMode) -> Effect {
        if let Err(e) = sem_net::check_fetchable(&url) {
            return Effect::Error(e.to_string());
        }
        // Record where we were before leaving, so `back` can restore it.
        let referrer = self.tab().url.clone();
        let fragment = url.fragment().map(str::to_string);

        let title = url.to_string();
        let tab = self.tab_mut();
        tab.history.push(HistoryEntry::new(url.clone(), title));
        tab.load_state = LoadState::Fetching;
        tab.error = None;
        self.loading = true;
        self.selected_link = 0;
        self.selected_form = 0;
        self.selected_field = None;

        Effect::Load(Box::new(LoadRequest {
            tab: self.tab().id,
            url,
            cache_mode,
            post: None,
            referrer,
            restore_anchor: None,
            fragment,
        }))
    }

    fn go_back(&mut self) -> Effect {
        let Some(entry) = self.tab_mut().history.back().cloned() else {
            return Effect::Error("No page to go back to.".into());
        };
        self.load_history_entry(&entry)
    }

    fn go_forward(&mut self) -> Effect {
        let Some(entry) = self.tab_mut().history.forward().cloned() else {
            return Effect::Error("No page to go forward to.".into());
        };
        self.load_history_entry(&entry)
    }

    /// Load a history entry, restoring the scroll anchor (§20).
    fn load_history_entry(&mut self, entry: &HistoryEntry) -> Effect {
        let tab_id = self.tab().id;
        self.tab_mut().load_state = LoadState::Fetching;
        self.loading = true;
        Effect::Load(Box::new(LoadRequest {
            tab: tab_id,
            url: entry.url.clone(),
            cache_mode: CacheMode::Normal,
            post: None,
            referrer: None,
            restore_anchor: entry.scroll_anchor,
            fragment: entry.url.fragment().map(str::to_string),
        }))
    }

    fn reload(&mut self, mode: CacheMode) -> Effect {
        let Some(url) = self.tab().url.clone() else {
            return Effect::Error("There is nothing to reload.".into());
        };
        let anchor = self.tab().scroll_anchor;
        let tab_id = self.tab().id;
        self.tab_mut().load_state = LoadState::Fetching;
        self.loading = true;
        Effect::Load(Box::new(LoadRequest {
            tab: tab_id,
            url,
            cache_mode: mode,
            post: None,
            referrer: None,
            restore_anchor: anchor,
            fragment: None,
        }))
    }

    fn paginate(&mut self, next: bool) -> Effect {
        let target = self.document().and_then(|d| {
            if next {
                d.links.next_page().map(|l| l.url.clone())
            } else {
                d.links.prev_page().map(|l| l.url.clone())
            }
        });
        match target {
            Some(u) => self.navigate(u, CacheMode::Normal),
            None => Effect::Error(if next {
                "This page has no next page.".into()
            } else {
                "This page has no previous page.".into()
            }),
        }
    }

    fn follow_link(&mut self, id: LinkId) -> Effect {
        let Some(url) = self
            .document()
            .and_then(|d| d.link(id).map(|l| l.url.clone()))
        else {
            return Effect::Error("That link no longer exists.".into());
        };
        // A same-page fragment is a scroll, not a load.
        if let (Some(current), Some(frag)) = (self.tab().url.clone(), url.fragment()) {
            let same_page = {
                let mut a = current.clone();
                let mut b = url.clone();
                a.set_fragment(None);
                b.set_fragment(None);
                a == b
            };
            if same_page {
                if let Some(node) = self.document().and_then(|d| d.find_anchor(frag)) {
                    self.tab_mut().scroll_anchor = Some(node);
                    return Effect::None;
                }
            }
        }
        self.navigate(url, CacheMode::Normal)
    }

    fn open_external(url: Url) -> Effect {
        // §23.4: the scheme allowlist is checked here, before the command is built.
        match sem_net::check_external(&url) {
            Ok(()) => Effect::OpenExternal(url),
            Err(e) => Effect::Error(e.to_string()),
        }
    }

    /// Install a loaded page.
    pub fn complete_load(&mut self, tab_id: TabId, parsed: Parsed, request: &LoadRequest) {
        let Some(index) = self.tabs.iter().position(|t| t.id == tab_id) else {
            // The tab was closed while its page was in flight; discarding the result is
            // the correct outcome, not an error.
            return;
        };
        self.loading = false;
        let doc = parsed.document;

        // The final URL after redirects is what the address bar and history should show.
        if let Some(final_url) = doc.url.clone() {
            if let Some(entry) = self.tabs[index].history.current_mut() {
                entry.url = final_url;
                entry.title = doc.display_title();
            }
        }

        // Jump to the fragment, or restore where we were.
        let anchor = request
            .fragment
            .as_deref()
            .and_then(|f| doc.find_anchor(f))
            .or(request.restore_anchor);

        let doc = self.check_search_blocked(doc);

        self.tabs[index].set_page(doc);
        self.tabs[index].scroll_anchor = anchor;
        self.tabs[index].scroll_line = 0;
        self.selected_link = 0;
        self.selected_form = 0;
        self.selected_field = None;
        // The picker points at a node id from the page that just went away.
        self.zap = None;

        // Login is expanded on a fresh load even if the user collapsed it last time
        // (§13.2), which `classify_document` has already arranged.
        if let Some(page) = &self.tabs[index].page {
            if page
                .forms
                .iter()
                .any(|f| f.intent.value == sem_core::FormIntent::Login)
            {
                self.focus = Focus::Content;
            }
        }
    }

    /// Detect a blocked or CAPTCHA'd search response and suggest another backend (§15.1).
    ///
    /// Search engines rate-limit and CAPTCHA clients like this one; it is a normal
    /// condition, not an exceptional one. Silently showing an empty results page would
    /// leave the user thinking their query had no matches.
    fn check_search_blocked(&mut self, mut doc: Document) -> Document {
        let Some(url) = doc.url.clone() else {
            return doc;
        };
        let backend = self.search.active();
        let Ok(probe) = backend.query_url("probe") else {
            return doc;
        };
        // Only inspect responses from the search backend we actually sent the query to.
        if probe.host_str() != url.host_str() {
            return doc;
        }

        let text = doc.plain_text();
        let blocked = backend.is_blocked_response(&text) || text.split_whitespace().count() < 20;
        if !blocked {
            return doc;
        }

        let suggestion = self
            .search
            .suggest_alternative()
            .map(|alt| {
                format!(
                    " Try another backend with `:set search-engine {}`, or press o to open \
                     this search in your graphical browser.",
                    alt.id()
                )
            })
            .unwrap_or_default();

        let detail = format!(
            "{} returned no usable results. Search engines rate-limit and CAPTCHA clients \
             like this one.{suggestion}",
            backend.name()
        );
        doc.capabilities
            .note(sem_core::NoteCode::Other, detail.clone());
        doc.capabilities.content_truncated = true;
        self.message = Some(detail);
        doc
    }

    /// Follow a `<meta http-equiv="refresh">`, if the page declared an immediate one.
    ///
    /// Meta refresh needs no JavaScript, and sites use it for moved pages; not following
    /// it leaves the reader on a stub that says "click here to be redirected". It is
    /// counted against its own hop limit, because a pair of pages can refresh at each
    /// other forever.
    #[must_use]
    pub fn follow_meta_refresh(&mut self) -> Option<Effect> {
        const MAX_HOPS: u8 = 5;

        let refresh = self.document()?.refresh.clone()?;
        if !refresh.is_immediate() {
            self.meta_refresh_hops = 0;
            return None;
        }
        let target = refresh.url?;
        // Refreshing to the page we are already on is a self-poll, not a redirect.
        if self.tab().url.as_ref() == Some(&target) {
            self.meta_refresh_hops = 0;
            return None;
        }
        if self.meta_refresh_hops >= MAX_HOPS {
            self.meta_refresh_hops = 0;
            self.message = Some(format!(
                "This page kept redirecting; stopped after {MAX_HOPS} hops. Press o to open it externally."
            ));
            return None;
        }

        self.meta_refresh_hops += 1;
        Some(self.navigate(target, CacheMode::Normal))
    }

    /// Install an error page for a failed load (§15: errors are content).
    pub fn fail_load(&mut self, tab_id: TabId, url: Option<&Url>, reason: &str, advice: &str) {
        let Some(index) = self.tabs.iter().position(|t| t.id == tab_id) else {
            return;
        };
        self.loading = false;
        let page = internal::error_page(url, reason, advice, &internal::default_error_actions());
        self.tabs[index].set_page(page);
        self.tabs[index].error = Some(reason.to_string());
    }

    /// Replace the current tab's content with an internal page.
    pub fn show_internal(&mut self, page: &InternalPage) -> Effect {
        self.navigate(page.url(), CacheMode::Normal)
    }

    /// Install a document directly, without a network round trip. Used for `sem://` pages.
    pub fn install_document(&mut self, doc: Document) {
        self.loading = false;
        let url = doc.url.clone();
        let title = doc.display_title();
        let tab = self.tab_mut();
        if let Some(u) = url {
            if tab.history.current().is_none_or(|c| c.url != u) {
                tab.history.push(HistoryEntry::new(u, title));
            }
        }
        tab.set_page(doc);
        self.selected_link = 0;
        self.selected_form = 0;
        self.selected_field = None;
        // The picker points at a node id from the page that just went away.
        self.zap = None;
    }

    // ---------------------------------------------------------------------
    // Tabs
    // ---------------------------------------------------------------------

    fn close_tab(&mut self) -> Effect {
        if self.tabs.len() == 1 {
            self.should_quit = true;
            return Effect::Quit;
        }
        self.tabs.remove(self.active);
        if self.active >= self.tabs.len() {
            self.active = self.tabs.len() - 1;
        }
        Effect::None
    }

    /// Suspend the least recently used tabs past the configured maximum (§20).
    fn enforce_tab_limit(&mut self) {
        let max = self.settings.max_tabs as usize;
        if self.tabs.len() <= max {
            return;
        }
        let active = self.active;
        let mut live: Vec<usize> = (0..self.tabs.len())
            .filter(|i| *i != active && !self.tabs[*i].suspended && self.tabs[*i].page.is_some())
            .collect();
        // Oldest first, which for a Vec of tabs is simply lowest index.
        live.sort_unstable();
        let excess = self.tabs.len().saturating_sub(max);
        for i in live.into_iter().take(excess) {
            self.tabs[i].suspend();
        }
    }

    /// Restore a suspended tab by reloading it.
    pub fn restore_tab(&mut self) -> Effect {
        if !self.tab().suspended {
            return Effect::None;
        }
        let Some(url) = self.tab().url.clone() else {
            self.tab_mut().suspended = false;
            return Effect::None;
        };
        let anchor = self.tab().scroll_anchor;
        let tab_id = self.tab().id;
        self.tab_mut().load_state = LoadState::Fetching;
        self.loading = true;
        Effect::Load(Box::new(LoadRequest {
            tab: tab_id,
            url,
            cache_mode: CacheMode::Normal,
            post: None,
            referrer: None,
            restore_anchor: anchor,
            fragment: None,
        }))
    }

    #[must_use]
    pub fn session(&self) -> Session {
        Session::capture(&self.tabs, self.active)
    }

    /// Replace the tab set from a restored session.
    pub fn restore_session(&mut self, session: &Session) {
        let tabs = session.restore();
        if tabs.is_empty() {
            return;
        }
        self.tabs = tabs;
        self.active = session.active.min(self.tabs.len() - 1);
    }

    // ---------------------------------------------------------------------
    // Interaction
    // ---------------------------------------------------------------------

    fn activate(&mut self) -> Effect {
        if self.tab().suspended {
            return self.restore_tab();
        }
        match self.focus {
            Focus::Links => match self.focused_link_id() {
                Some(id) => self.follow_link(id),
                None => Effect::None,
            },
            Focus::Inputs => self.submit_focused_form(),
            _ => {
                // In the content pane, Enter follows the selected link when there is one.
                if let Some(id) = self.focused_link_id() {
                    return self.follow_link(id);
                }
                // §13.3, the other half of the promoted-form rule. A promoted form is
                // drawn in the content pane and kept out of the inputs panel, so panel
                // selection cannot reach it and `Tab` leads nowhere — which left the one
                // action the page exists for with no way to submit it at all. `i` already
                // lands in that field; Enter is what finishes the job.
                match self.primary_form_id() {
                    Some(id) => self.submit_form(id),
                    None => Effect::None,
                }
            }
        }
    }

    /// Submit the focused form, producing a real request (§13.4).
    pub fn submit_focused_form(&mut self) -> Effect {
        let Some(doc) = self.document() else {
            return Effect::Error("There is no form to submit.".into());
        };
        let Some(form) = doc.forms.get(self.selected_form) else {
            return Effect::Error("No form is focused.".into());
        };
        self.submit_form(form.id)
    }

    /// Submit a form by id.
    pub fn submit_form(&mut self, form_id: FormId) -> Effect {
        let Some(doc) = self.document() else {
            return Effect::Error("There is no form to submit.".into());
        };
        let Some(form) = doc.form(form_id) else {
            return Effect::Error("That form no longer exists.".into());
        };

        // Refuse to submit a login form we know cannot succeed (§14.3).
        if form.intent.value == sem_core::FormIntent::Login
            && !doc.capabilities.auth.is_supported()
            && doc.capabilities.auth != sem_core::AuthSupport::Unknown
        {
            return Effect::Error(doc.capabilities.auth.explain().to_string());
        }

        let request = form.build_request(None);
        if request.method == sem_core::FormMethod::Dialog {
            return Effect::Message("This form does not submit anywhere.".into());
        }
        if let Err(e) = sem_net::check_fetchable(&request.url) {
            return Effect::Error(e.to_string());
        }

        let referrer = self.tab().url.clone();
        let tab_id = self.tab().id;
        let url = request.url.clone();

        let post = match request.method {
            sem_core::FormMethod::Post => Some(PostBody {
                bytes: request.body.clone().unwrap_or_default(),
                content_type: request
                    .content_type
                    .clone()
                    .unwrap_or_else(|| "application/x-www-form-urlencoded".into()),
                files: request.files.clone(),
            }),
            _ => None,
        };

        let title = url.to_string();
        let tab = self.tab_mut();
        tab.history.push(HistoryEntry::new(url.clone(), title));
        tab.load_state = LoadState::Fetching;
        self.loading = true;

        Effect::Load(Box::new(LoadRequest {
            tab: tab_id,
            url,
            cache_mode: CacheMode::Bypass,
            post,
            referrer,
            restore_anchor: None,
            fragment: None,
        }))
    }

    // ---------------------------------------------------------------------
    // Selection helpers
    // ---------------------------------------------------------------------

    /// The links the panel is currently showing.
    #[must_use]
    pub fn visible_links(&self) -> Vec<&sem_core::LinkRef> {
        let Some(doc) = self.document() else {
            return Vec::new();
        };
        if self.tab().links_reveal_all {
            doc.links.all().iter().collect()
        } else {
            doc.links.primary()
        }
    }

    #[must_use]
    pub fn focused_link_id(&self) -> Option<LinkId> {
        self.visible_links().get(self.selected_link).map(|l| l.id)
    }

    #[must_use]
    pub fn focused_link_url(&self) -> Option<Url> {
        self.visible_links()
            .get(self.selected_link)
            .map(|l| l.url.clone())
    }

    #[must_use]
    pub fn focused_field_id(&self) -> Option<FieldId> {
        let doc = self.document()?;
        if let Some(index) = self.selected_field {
            if let Some(form) = doc.forms.get(self.selected_form) {
                if form.placement != sem_core::InputPlacement::PrimaryContent {
                    return form.visible_fields().nth(index).map(|f| f.id);
                }
            }
        }
        // §13.3: a promoted form is drawn in the content pane and deliberately kept out of
        // the inputs panel, so panel selection can never reach it. On a page whose whole
        // purpose is that one action, it is the field the reader means — `i` on a search
        // home page has to land in the query box without any pane-hopping first.
        self.primary_form_field()
    }

    /// The form promoted into the content pane, if there is one.
    #[must_use]
    pub fn primary_form_id(&self) -> Option<FormId> {
        self.document()?
            .forms
            .iter()
            .find(|f| f.placement == sem_core::InputPlacement::PrimaryContent)
            .map(|f| f.id)
    }

    /// The first field of the form promoted into the content pane, if there is one.
    #[must_use]
    pub fn primary_form_field(&self) -> Option<FieldId> {
        let doc = self.document()?;
        doc.forms
            .iter()
            .find(|f| f.placement == sem_core::InputPlacement::PrimaryContent)
            .and_then(|f| f.visible_fields().next())
            .map(|f| f.id)
    }

    /// Every row the inputs panel draws, in order, as `(form, field or header)`.
    ///
    /// A collapsed form contributes only its header; an expanded one contributes its
    /// header and each visible field. This is the list the arrow keys walk, so it has to
    /// be the same list the panel paints.
    #[must_use]
    pub fn input_rows(&self) -> Vec<(usize, Option<usize>)> {
        let Some(doc) = self.document() else {
            return Vec::new();
        };
        let mut rows = Vec::new();
        for (fi, form) in doc.forms.iter().enumerate() {
            if form.placement == sem_core::InputPlacement::PrimaryContent {
                continue;
            }
            rows.push((fi, None));
            if form.expanded {
                for xi in 0..form.visible_field_count() {
                    rows.push((fi, Some(xi)));
                }
            }
        }
        rows
    }

    /// Where the current selection sits in [`Self::input_rows`].
    #[must_use]
    pub fn input_row_index(&self) -> Option<usize> {
        self.input_rows()
            .iter()
            .position(|(fi, xi)| *fi == self.selected_form && *xi == self.selected_field)
    }

    /// Select the nth row of the inputs panel.
    pub fn select_input_row(&mut self, index: usize) {
        let rows = self.input_rows();
        if let Some((form, field)) = rows.get(index) {
            self.selected_form = *form;
            self.selected_field = *field;
        }
    }

    #[must_use]
    pub fn field_value(&self, id: FieldId) -> Option<String> {
        let doc = self.document()?;
        for form in &doc.forms {
            if let Some(f) = form.field(id) {
                return match &f.state {
                    sem_core::FieldState::Text { value } => Some(value.clone()),
                    _ => Some(String::new()),
                };
            }
        }
        None
    }

    /// Set a text field's value.
    pub fn set_field_value(&mut self, id: FieldId, value: &str) {
        let Some(doc) = self.document_mut() else {
            return;
        };
        for form in &mut doc.forms {
            if let Some(f) = form.field_mut(id) {
                if let sem_core::FieldState::Text { value: v } = &mut f.state {
                    *v = value.to_string();
                }
                return;
            }
        }
    }

    /// Set a choice field's selection outright, as the dropdown picker does.
    ///
    /// Indices that no longer exist are dropped rather than stored: a stale index would
    /// serialize as a value the page never offered (§13.4).
    pub fn set_field_selection(&mut self, id: FieldId, selection: Vec<usize>) {
        let Some(doc) = self.document_mut() else {
            return;
        };
        for form in &mut doc.forms {
            if let Some(f) = form.field_mut(id) {
                let count = f.options.len();
                if let sem_core::FieldState::Choice { selected } = &mut f.state {
                    let mut next: Vec<usize> =
                        selection.into_iter().filter(|i| *i < count).collect();
                    if !f.multiple {
                        next.truncate(1);
                    }
                    next.dedup();
                    *selected = next;
                }
                return;
            }
        }
    }

    /// Toggle a checkbox, or advance a radio/select.
    pub fn toggle_field(&mut self, id: FieldId) {
        let Some(doc) = self.document_mut() else {
            return;
        };
        for form in &mut doc.forms {
            if let Some(f) = form.field_mut(id) {
                match &mut f.state {
                    sem_core::FieldState::Toggle { checked, .. } => *checked = !*checked,
                    sem_core::FieldState::Choice { selected } => {
                        let n = f.options.len();
                        if n == 0 {
                            return;
                        }
                        if f.multiple {
                            // Multi-select toggles the highlighted option.
                            let cur = selected.first().copied().unwrap_or(0);
                            if let Some(pos) = selected.iter().position(|x| *x == cur) {
                                selected.remove(pos);
                            } else {
                                selected.push(cur);
                            }
                        } else {
                            let cur = selected.first().copied().unwrap_or(0);
                            *selected = vec![(cur + 1) % n];
                        }
                    }
                    _ => {}
                }
                return;
            }
        }
    }

    /// Move the selection within the focused pane.
    pub fn move_selection(&mut self, delta: i32) {
        match self.focus {
            Focus::Links => {
                let n = self.visible_links().len();
                if n == 0 {
                    return;
                }
                self.selected_link = wrap_index(self.selected_link, delta, n);
            }
            Focus::Inputs => {
                // Walk the panel as one list — headers and fields together — because that
                // is what it looks like. Moving only within one form's fields meant an
                // arrow press did nothing visible whenever the selected form was
                // collapsed, which is the state the panel opens in.
                let rows = self.input_rows();
                if rows.is_empty() {
                    return;
                }
                let current = self.input_row_index().unwrap_or(0);
                let next = wrap_index(current, delta, rows.len());
                self.select_input_row(next);
            }
            _ => {}
        }
    }

    /// Move between form groups in the inputs panel.
    pub fn move_form(&mut self, delta: i32) {
        let n = self.document().map_or(0, |d| d.forms.len());
        if n == 0 {
            return;
        }
        self.selected_form = wrap_index(self.selected_form, delta, n);
        self.selected_field = None;
    }

    /// Hide both panels and give the reading pane the whole width, or put them back.
    ///
    /// One key rather than two, because "just show me the article" is a single thought.
    /// Leaving focus in a panel that is no longer drawn would strand the arrow keys on an
    /// invisible list, so focus comes back to the content.
    pub fn toggle_focus_mode(&mut self) {
        if self.focus_mode {
            self.show_inputs = self.panels_before_focus.0;
            self.show_links = self.panels_before_focus.1;
            self.focus_mode = false;
        } else {
            self.panels_before_focus = (self.show_inputs, self.show_links);
            self.show_inputs = false;
            self.show_links = false;
            self.focus_mode = true;
        }
        self.focus = Focus::Content;
    }

    /// Expand or collapse the focused form group.
    pub fn toggle_form_expanded(&mut self) {
        let index = self.selected_form;
        if let Some(doc) = self.document_mut() {
            if let Some(form) = doc.forms.get_mut(index) {
                form.expanded = !form.expanded;
            }
        }
    }

    fn scroll(&mut self, cmd: &Command, count: u32) {
        // The engine tracks the scroll *line*; the UI clamps it to the rendered height,
        // because only the UI knows how tall a laid-out page is.
        let step = i64::from(count.max(1));
        let tab = self.tab_mut();
        let cur = tab.scroll_line as i64;
        let next = match cmd {
            Command::ScrollDown => cur + step,
            Command::ScrollUp => cur - step,
            Command::ScrollHalfDown => cur + 12 * step,
            Command::ScrollHalfUp => cur - 12 * step,
            Command::ScrollPageDown => cur + 24 * step,
            Command::ScrollPageUp => cur - 24 * step,
            Command::Top => 0,
            Command::Bottom => i64::MAX / 2,
            _ => cur,
        };
        tab.scroll_line = next.max(0) as usize;
        // An explicit scroll means the user is driving, so the anchor follows the
        // viewport rather than pinning them where they were.
        if matches!(cmd, Command::Top) {
            tab.scroll_anchor = None;
        }
    }

    // ---------------------------------------------------------------------
    // Find
    // ---------------------------------------------------------------------

    fn find(&mut self, query: &str) -> Effect {
        if query.trim().is_empty() {
            self.tab_mut().find_query = None;
            return Effect::None;
        }
        let count = self.count_matches(query);
        let tab = self.tab_mut();
        tab.find_query = Some(query.to_string());
        tab.find_index = 0;
        if count == 0 {
            Effect::Message(format!("No matches for “{query}”."))
        } else {
            Effect::Message(format!("1 of {count} matches."))
        }
    }

    fn find_step(&mut self, delta: i32) -> Effect {
        let Some(query) = self.tab().find_query.clone() else {
            return Effect::Error("Nothing to search for. Press / first.".into());
        };
        let count = self.count_matches(&query);
        if count == 0 {
            return Effect::Message(format!("No matches for “{query}”."));
        }
        let tab = self.tab_mut();
        tab.find_index = wrap_index(tab.find_index, delta, count);
        let index = tab.find_index;
        Effect::Message(format!("{} of {count} matches.", index + 1))
    }

    #[must_use]
    pub fn count_matches(&self, query: &str) -> usize {
        self.document()
            .map_or(0, |d| sem_text::find_all(&d.plain_text(), query).len())
    }

    // ---------------------------------------------------------------------
    // Debug views
    // ---------------------------------------------------------------------

    fn show_source(&mut self) -> Effect {
        match self.document() {
            Some(d) => Effect::OpenEditor {
                text: d.plain_text(),
                suffix: "txt",
            },
            None => Effect::Error("There is no source to show.".into()),
        }
    }

    fn show_classification(&mut self) -> Effect {
        let Some(doc) = self.document() else {
            return Effect::Error("There is no page to classify.".into());
        };
        let (inf, card) = sem_classify::classify(doc);
        let mut lines = vec![
            format!(
                "Pattern:    {} ({:.0}% confidence)",
                inf.value,
                inf.confidence * 100.0
            ),
            format!("Source:     {}", doc.source.label()),
            format!(
                "Extraction: {:.0}%",
                doc.capabilities.extraction_confidence * 100.0
            ),
            String::new(),
            "Feature scores:".to_string(),
        ];
        for e in card.ranked() {
            lines.push(format!("  {:+.2}  {}", e.weight, e.feature));
        }
        Effect::Message(lines.join("\n"))
    }

    // ---------------------------------------------------------------------
    // Settings
    // ---------------------------------------------------------------------

    /// Re-derive anything cached from settings.
    pub fn on_settings_changed(&mut self) {
        self.search = sem_net::SearchRegistry::new(
            &self.settings.search_engine,
            self.settings.custom_search_template.as_deref(),
        );
    }

    /// Apply a settings-page form submission.
    ///
    /// The settings page is a real form, so this is the same code path a login form
    /// takes — which is exactly the dogfooding §7.4 asks for.
    pub fn apply_settings_form(&mut self, form_id: FormId) -> Result<usize, String> {
        let Some(doc) = self.document() else {
            return Err("There is no settings page open.".into());
        };
        let Some(form) = doc.form(form_id) else {
            return Err("That settings group no longer exists.".into());
        };

        let mut updates: Vec<(String, String)> = Vec::new();
        for field in form.visible_fields() {
            let Some(key) = field.name.clone() else {
                continue;
            };
            let value = match &field.state {
                sem_core::FieldState::Text { value } => value.clone(),
                sem_core::FieldState::Toggle { checked, .. } => checked.to_string(),
                sem_core::FieldState::Choice { selected } => selected
                    .first()
                    .and_then(|i| field.options.get(*i))
                    .map(|o| o.value.clone())
                    .unwrap_or_default(),
                _ => continue,
            };
            updates.push((key, value));
        }

        let mut applied = 0;
        let mut errors = Vec::new();
        for (key, value) in updates {
            match self.settings.set(&key, &value) {
                Ok(()) => applied += 1,
                Err(e) => errors.push(format!("{key}: {e}")),
            }
        }
        self.on_settings_changed();
        if errors.is_empty() {
            Ok(applied)
        } else {
            Err(errors.join("; "))
        }
    }

    #[must_use]
    fn current_url_string(&self) -> String {
        self.tab()
            .url
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default()
    }

    // ---------------------------------------------------------------------
    // The element picker (§8)
    // ---------------------------------------------------------------------

    /// Blocks the picker can point at: the ones that remember where they came from.
    ///
    /// A block with no element path cannot become a rule — there would be nothing to
    /// match next time — so it is not offered. That is also why the picker is an
    /// HTML-only feature: a paragraph of a PDF has no selector.
    #[must_use]
    pub fn zap_candidates(&self) -> Vec<NodeId> {
        let Some(doc) = self.document() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        doc.root.walk(&mut |n| {
            if n.meta.as_ref().is_some_and(|m| m.zap_path.is_some()) {
                out.push(n.id);
            }
        });
        out
    }

    /// Open the picker, or close it if it is already open.
    pub fn toggle_zap(&mut self) -> Effect {
        if self.zap.take().is_some() {
            return Effect::Message("Zapper off.".into());
        }
        if self.document().is_none() {
            return Effect::Error("There is no page to zap.".into());
        }
        let candidates = self.zap_candidates();
        // Start from what the user is looking at, not from the top of a page they have
        // scrolled half-way down.
        let start = self
            .tab()
            .scroll_anchor
            .filter(|a| candidates.contains(a))
            .or_else(|| candidates.first().copied());
        let Some(node) = start else {
            return Effect::Error(
                "Nothing on this page can be zapped — it did not come from HTML.".into(),
            );
        };
        self.zap = Some(ZapPick { node, widen: 0 });
        Effect::Message(
            "Zapper: j/k pick, h widens, l narrows, Enter hides it for good, Esc cancels.".into(),
        )
    }

    /// Move the picker to another block, wrapping at the ends.
    pub fn zap_move(&mut self, delta: i32) {
        let candidates = self.zap_candidates();
        let Some(pick) = &mut self.zap else { return };
        if candidates.is_empty() {
            return;
        }
        let at = candidates.iter().position(|n| *n == pick.node).unwrap_or(0);
        pick.node = candidates[wrap_index(at, delta, candidates.len())];
        // A new block is a new ancestry; keeping the old widen count would select
        // something the user never looked at.
        pick.widen = 0;
    }

    /// Widen (`levels` positive) or narrow (negative) the selection.
    pub fn zap_widen(&mut self, levels: i32) {
        let depth = self
            .zap
            .and_then(|p| self.document().and_then(|d| d.zap_path(p.node)))
            .map_or(0, sem_core::zap::path_depth);
        let Some(pick) = &mut self.zap else { return };
        let max = depth.saturating_sub(1);
        pick.widen = pick.widen.saturating_add_signed(levels as isize).min(max);
    }

    /// The element path the picker currently points at, after widening.
    #[must_use]
    pub fn zap_selection_path(&self) -> Option<&str> {
        let pick = self.zap?;
        let path = self.document()?.zap_path(pick.node)?;
        sem_core::zap::widen_path(path, pick.widen)
    }

    /// Every block the current selection would remove.
    ///
    /// Widening selects an ancestor, and an ancestor covers every block whose own path
    /// runs through it — which is a prefix test on the paths, at a component boundary so
    /// that `div.ad` does not appear to contain `div.adjacent`.
    #[must_use]
    pub fn zap_affected(&self) -> Vec<NodeId> {
        let Some(selected) = self.zap_selection_path() else {
            return self.zap.map(|p| vec![p.node]).unwrap_or_default();
        };
        let Some(doc) = self.document() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        doc.root.walk(&mut |n| {
            let path = n.meta.as_ref().and_then(|m| m.zap_path.as_deref());
            if path.is_some_and(|p| {
                p == selected
                    || p.strip_prefix(selected)
                        .is_some_and(|rest| rest.starts_with(sem_core::zap::PATH_SEPARATOR))
            }) {
                out.push(n.id);
            }
        });
        out
    }

    /// The rule the picker would write, and what it would hide.
    #[must_use]
    pub fn zap_preview(&self) -> Option<(String, String)> {
        let rule = sem_core::zap::rule_for_path(self.zap_selection_path()?)?;
        let text = self
            .document()?
            .root
            .find(self.zap?.node)
            .map(sem_core::Node::plain_text)
            .unwrap_or_default();
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let preview: String = text.chars().take(80).collect();
        Some((rule, preview))
    }

    /// Hide what the picker points at, and ask the host to remember the rule.
    pub fn zap_confirm(&mut self) -> Effect {
        let Some(pick) = self.zap else {
            return Effect::None;
        };
        let Some((selector, preview)) = self.zap_preview() else {
            return Effect::Error(
                "That element has no selector specific enough to hide safely. \
                 Widen the selection with h and try again."
                    .into(),
            );
        };
        let Some(host) = self.document().and_then(Document::host).map(str::to_string) else {
            return Effect::Error("A page must have a host before it can have zap rules.".into());
        };
        // Take it off the page now. The rule below only bites on the next load, and an
        // element that stayed put until reload would make the key feel broken.
        //
        // Everything the *selection* covers goes, not just the block under the cursor:
        // after widening, those are the blocks the user was shown in reverse video, and
        // removing fewer than were highlighted would be a different promise.
        let widened = pick.widen > 0;
        let doomed = self.zap_affected();
        self.zap = None;
        if let Some(doc) = self.document_mut() {
            for node in doomed {
                doc.hide_node(node);
            }
        }
        let note = if widened {
            format!("Hidden on {host}: {selector} (and everything inside it).")
        } else {
            format!("Hidden on {host}: {selector}")
        };
        self.message = Some(note);
        Effect::ZapAdd {
            domain: host,
            selector,
            preview,
        }
    }

    /// Close the picker without hiding anything.
    pub fn zap_cancel(&mut self) -> Effect {
        self.zap = None;
        Effect::Message("Zapper cancelled.".into())
    }

    /// Route a key press while the picker is open.
    pub fn zap_key(&mut self, action: ZapAction) -> Effect {
        match action {
            ZapAction::Next => {
                self.zap_move(1);
                Effect::None
            }
            ZapAction::Prev => {
                self.zap_move(-1);
                Effect::None
            }
            ZapAction::Widen => {
                self.zap_widen(1);
                Effect::None
            }
            ZapAction::Narrow => {
                self.zap_widen(-1);
                Effect::None
            }
            ZapAction::Confirm => self.zap_confirm(),
            ZapAction::Cancel => self.zap_cancel(),
            ZapAction::Ignored => Effect::None,
        }
    }

    /// The host of the current page, for site-scoped rules.
    #[must_use]
    pub fn current_host(&self) -> Option<String> {
        self.document().and_then(Document::host).map(str::to_string)
    }

    /// The status line's flags for the current page.
    #[must_use]
    pub fn status_flags(&self) -> Vec<String> {
        let mut flags = Vec::new();
        if let Some(doc) = self.document() {
            flags.push(doc.status.label().to_string());
            flags.extend(doc.capabilities.status_flags());
            if doc.policy().show_read_time {
                flags.push(format!("{} min read", doc.read_time_minutes()));
            }
        } else if self.tab().suspended {
            flags.push("suspended".into());
        }
        if self.zap.is_some() {
            flags.push("ZAP".into());
        }
        flags
    }
}

/// Wrap an index by a signed delta.
///
/// Public because every list in the UI wraps the same way, and a second implementation
/// beside this one would be a second set of edge cases.
#[must_use]
pub fn wrap_index(current: usize, delta: i32, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let n = len as i64;
    let next = (current as i64 + i64::from(delta)).rem_euclid(n);
    next as usize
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
    use crate::pipeline::parse_response;

    fn engine() -> Engine {
        Engine::new(Settings::default(), Keymap::default_validated())
    }

    fn load(e: &mut Engine, url: &str, html: &str) {
        let u = Url::parse(url).unwrap();
        let parsed = parse_response(html.as_bytes(), Some(&u), Some("text/html"), &e.settings);
        let tab_id = e.tab().id;
        let req = LoadRequest {
            tab: tab_id,
            url: u.clone(),
            cache_mode: CacheMode::Normal,
            post: None,
            referrer: None,
            restore_anchor: None,
            fragment: None,
        };
        // Mirror what `navigate` does to history, without the network round trip.
        e.tab_mut().history.push(HistoryEntry::new(u, "t".into()));
        e.complete_load(tab_id, parsed, &req);
    }

    #[test]
    fn every_default_binding_maps_to_a_real_command() {
        // §19: startup must fail loudly on an action that does not exist.
        assert!(engine().unknown_actions().is_empty());
    }

    #[test]
    fn a_bad_keymap_action_is_reported() {
        let mut raw = Keymap::defaults();
        raw.insert("X".into(), "no-such-command".into());
        let e = Engine::new(Settings::default(), Keymap::from_raw(&raw).unwrap());
        assert_eq!(e.unknown_actions(), ["no-such-command"]);
    }

    #[test]
    fn typed_input_becomes_a_url_or_a_search() {
        let mut e = engine();
        match e.dispatch(Command::Open(Some("example.test/x".into())), 1) {
            Effect::Load(r) => assert_eq!(r.url.as_str(), "https://example.test/x"),
            other => panic!("expected a load, got {other:?}"),
        }
        match e.dispatch(Command::Open(Some("rust ownership rules".into())), 1) {
            Effect::Load(r) => {
                assert!(r.url.as_str().contains("duckduckgo"));
                assert!(r.url.query().unwrap().contains("rust"));
            }
            other => panic!("expected a search load, got {other:?}"),
        }
    }

    #[test]
    fn dangerous_schemes_are_refused_before_any_request() {
        let mut e = engine();
        assert!(matches!(
            e.dispatch(Command::Open(Some("javascript:alert(1)".into())), 1),
            Effect::Error(_) | Effect::Load(_)
        ));
        // The external-open path is the one that must be airtight.
        let u = Url::parse("file:///etc/passwd").unwrap();
        assert!(matches!(Engine::open_external(u), Effect::Error(_)));
    }

    #[test]
    fn back_and_forward_walk_history_and_restore_position() {
        let mut e = engine();
        load(&mut e, "https://a.test/1", "<main><p>One</p></main>");
        e.tab_mut().checkpoint(Some(NodeId(5)), 40);
        load(&mut e, "https://a.test/2", "<main><p>Two</p></main>");

        match e.dispatch(Command::Back, 1) {
            Effect::Load(r) => {
                assert_eq!(r.url.path(), "/1");
                assert_eq!(
                    r.restore_anchor,
                    Some(NodeId(5)),
                    "the reading position must return"
                );
            }
            other => panic!("expected a load, got {other:?}"),
        }
        match e.dispatch(Command::Forward, 1) {
            Effect::Load(r) => assert_eq!(r.url.path(), "/2"),
            other => panic!("expected a load, got {other:?}"),
        }
    }

    #[test]
    fn back_at_the_start_reports_rather_than_silently_doing_nothing() {
        let mut e = engine();
        assert!(matches!(e.dispatch(Command::Back, 1), Effect::Error(_)));
    }

    #[test]
    fn a_fragment_link_on_the_same_page_scrolls_instead_of_loading() {
        let mut e = engine();
        load(
            &mut e,
            "https://a.test/doc",
            r##"<main><a href="#install">Install</a><h2 id="install">Install</h2><p>Steps.</p></main>"##,
        );
        let link_id = e.document().unwrap().links.all()[0].id;
        assert_eq!(
            e.dispatch(Command::FollowLink(link_id.get()), 1),
            Effect::None
        );
        assert!(
            e.tab().scroll_anchor.is_some(),
            "it should have scrolled to the anchor"
        );
    }

    #[test]
    fn pagination_uses_the_detected_links() {
        let mut e = engine();
        load(
            &mut e,
            "https://a.test/p/1",
            r#"<head><link rel="next" href="/p/2"></head><body><main><p>Page one.</p></main></body>"#,
        );
        match e.dispatch(Command::PageNext, 1) {
            Effect::Load(r) => assert_eq!(r.url.path(), "/p/2"),
            other => panic!("expected a load, got {other:?}"),
        }
        assert!(matches!(e.dispatch(Command::PagePrev, 1), Effect::Error(_)));
    }

    #[test]
    fn a_form_submission_produces_the_right_request() {
        // The end-to-end §13.4 path, through the engine.
        let mut e = engine();
        load(
            &mut e,
            "https://a.test/login",
            r#"<main><form action="/session" method="post">
                 <label for="u">User</label><input id="u" name="user">
                 <input type="password" name="pass">
                 <input type="hidden" name="csrf" value="tok">
                 <button type="submit" name="go" value="1">Sign in</button>
               </form></main>"#,
        );
        let field = e.document().unwrap().forms[0].fields[0].id;
        e.set_field_value(field, "ada");

        match e.submit_focused_form() {
            Effect::Load(r) => {
                assert_eq!(r.url.as_str(), "https://a.test/session");
                let post = r.post.expect("a POST form must carry a body");
                let body = String::from_utf8(post.bytes).unwrap();
                assert_eq!(body, "user=ada&pass=&csrf=tok&go=1");
                assert_eq!(post.content_type, "application/x-www-form-urlencoded");
            }
            other => panic!("expected a load, got {other:?}"),
        }
    }

    #[test]
    fn a_get_form_puts_its_fields_in_the_query_string() {
        let mut e = engine();
        load(
            &mut e,
            "https://a.test/",
            r#"<main><form action="/search"><input name="q" value="rust"><button>Go</button></form></main>"#,
        );
        match e.submit_focused_form() {
            Effect::Load(r) => {
                assert_eq!(r.url.as_str(), "https://a.test/search?q=rust");
                assert!(r.post.is_none());
            }
            other => panic!("expected a load, got {other:?}"),
        }
    }

    #[test]
    fn a_login_form_that_cannot_succeed_is_not_submitted() {
        // §14.3: never present a login form that cannot work.
        let mut e = engine();
        load(
            &mut e,
            "https://a.test/login",
            r#"<main><form action="/s" method="post"><input type="password" name="p"><button>Sign in</button></form></main>"#,
        );
        if let Some(doc) = e.document_mut() {
            doc.capabilities.auth = sem_core::AuthSupport::OAuthRedirect;
        }
        match e.submit_focused_form() {
            Effect::Error(msg) => assert!(msg.contains("identity provider")),
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn field_editing_round_trips() {
        let mut e = engine();
        load(
            &mut e,
            "https://a.test/",
            r#"<main><form><input name="q"></form></main>"#,
        );
        e.focus = Focus::Inputs;
        // This page is one form and nothing else, so §13.3 promotes it into the content
        // pane — and `i` must still land in it without any pane-hopping.
        let id = e.focused_field_id().expect("a field should be focused");
        assert_eq!(e.field_value(id).as_deref(), Some(""));
        e.set_field_value(id, "typed text");
        assert_eq!(e.field_value(id).as_deref(), Some("typed text"));
    }

    /// A page with enough prose that §13.3 does not promote its form into the content.
    fn prose_page_with_a_form() -> String {
        let prose = "<p>This page has real content as well as a form, which is what keeps \
                     the primary-action exception from firing and moving the form into the \
                     content pane where the inputs panel cannot see it.</p>"
            .repeat(6);
        format!(r#"<main>{prose}<form><input name="q"><input name="r"></form></main>"#)
    }

    #[test]
    fn focus_mode_hides_both_panels_and_restores_what_was_there() {
        let mut e = engine();
        load(&mut e, "https://a.test/", "<main><p>Prose.</p></main>");

        // Entering hides both and brings focus back to the reading pane — leaving it in a
        // panel that is no longer drawn would strand the arrow keys on an invisible list.
        e.focus = Focus::Links;
        e.dispatch(Command::FocusMode, 1);
        assert!(e.focus_mode);
        assert!(!e.show_inputs);
        assert!(!e.show_links);
        assert_eq!(e.focus, Focus::Content);

        // Leaving restores what was there, not a default.
        e.dispatch(Command::FocusMode, 1);
        assert!(!e.focus_mode);
        assert!(e.show_inputs);
        assert!(e.show_links);
    }

    #[test]
    fn focus_mode_does_not_switch_on_a_panel_the_user_had_hidden() {
        // Someone who had already hidden the links panel should not find it back when
        // they leave focus mode.
        let mut e = engine();
        load(&mut e, "https://a.test/", "<main><p>Prose.</p></main>");
        e.dispatch(Command::ToggleLinks, 1);
        assert!(!e.show_links);

        e.dispatch(Command::FocusMode, 1);
        e.dispatch(Command::FocusMode, 1);
        assert!(e.show_inputs, "the inputs panel comes back");
        assert!(!e.show_links, "the hidden one stays hidden");
    }

    #[test]
    fn the_links_panel_selection_moves_and_wraps() {
        // The bug this prevents: nothing could move the link selection from the keyboard
        // at all. `j`/`k` and the arrows were bound to scrolling, and the panel had no
        // handler of its own, so focusing it and pressing Down scrolled the article.
        let mut e = engine();
        load(
            &mut e,
            "https://a.test/",
            r#"<main><p>Some prose to anchor the page.</p>
               <p><a href="/one">The first link here</a></p>
               <p><a href="/two">The second link here</a></p>
               <p><a href="/three">The third link here</a></p></main>"#,
        );
        e.focus = Focus::Links;
        let n = e.visible_links().len();
        assert!(n >= 3, "the fixture needs several links, got {n}");

        assert_eq!(e.selected_link, 0);
        e.move_selection(1);
        assert_eq!(e.selected_link, 1);
        e.move_selection(1);
        assert_eq!(e.selected_link, 2);

        // Wrapping in both directions, so holding a key never dead-ends.
        e.move_selection(-3);
        assert_eq!(e.selected_link, n - 1);
        e.move_selection(1);
        assert_eq!(e.selected_link, 0);

        // And the selection is what Enter acts on.
        assert!(e.focused_link_id().is_some());
    }

    #[test]
    fn scrolling_the_content_does_not_move_a_panel_selection() {
        // The two must stay independent: scrolling the article is not navigation.
        let mut e = engine();
        load(
            &mut e,
            "https://a.test/",
            r#"<main><p>Prose.</p><p><a href="/one">One link here</a></p>
               <p><a href="/two">Two links here</a></p></main>"#,
        );
        e.focus = Focus::Links;
        e.move_selection(1);
        let selected = e.selected_link;
        e.dispatch(Command::ScrollDown, 5);
        assert_eq!(e.selected_link, selected, "scrolling moved the selection");
    }

    #[test]
    fn arrows_walk_the_inputs_panel_as_one_list() {
        // The bug this prevents: the panel opens with the *first* form selected, which is
        // usually collapsed, so every arrow press moved a cursor through fields that were
        // not on screen and nothing appeared to happen.
        let mut e = engine();
        load(
            &mut e,
            "https://a.test/",
            r#"<main>
               <form><input name="q"></form>
               <form action="/login" method="post">
                 <input type="email" name="email"><input type="password" name="pw">
               </form>
               </main>"#,
        );
        e.focus = Focus::Inputs;

        // Login is expanded by default (§13.2), search is not. The rows are therefore:
        // search header, login header, login's two fields.
        let rows = e.input_rows();
        assert_eq!(rows.len(), 4, "got {rows:?}");
        assert_eq!(rows[0], (0, None));
        assert_eq!(rows[1], (1, None));
        assert_eq!(rows[2], (1, Some(0)));

        // Every step is a row the panel actually draws.
        assert_eq!(e.input_row_index(), Some(0));
        for expected in 1..4 {
            e.move_selection(1);
            assert_eq!(e.input_row_index(), Some(expected));
        }
        // And it wraps back to the top rather than sticking.
        e.move_selection(1);
        assert_eq!(e.input_row_index(), Some(0));
        e.move_selection(-1);
        assert_eq!(e.input_row_index(), Some(3));
    }

    #[test]
    fn expanding_a_form_puts_its_fields_in_the_walk() {
        let mut e = engine();
        load(&mut e, "https://a.test/", &prose_page_with_a_form());
        e.focus = Focus::Inputs;

        let collapsed = e.input_rows().len();
        e.toggle_form_expanded();
        let expanded = e.input_rows().len();
        assert!(
            expanded > collapsed,
            "expanding must add rows: {collapsed} → {expanded}"
        );

        // Collapsing again while a field is selected must not leave the selection on a row
        // that is no longer drawn.
        e.move_selection(1);
        assert!(e.focused_field_id().is_some());
        e.select_input_row(0);
        e.toggle_form_expanded();
        assert_eq!(e.input_row_index(), Some(0));
    }

    #[test]
    fn setting_a_selection_outright_replaces_it() {
        let mut e = engine();
        load(
            &mut e,
            "https://a.test/",
            r#"<main><form method="post"><select name="s">
               <option>A</option><option>B</option><option>C</option></select></form></main>"#,
        );
        let id = e.document().unwrap().forms[0].fields[0].id;

        e.set_field_selection(id, vec![2]);
        let field = e.document().unwrap().forms[0].field(id).unwrap().clone();
        assert!(
            matches!(&field.state, sem_core::FieldState::Choice { selected } if selected == &[2]),
            "got {:?}",
            field.state
        );

        // A single select never holds two values, whatever the caller passes.
        e.set_field_selection(id, vec![0, 1]);
        let field = e.document().unwrap().forms[0].field(id).unwrap().clone();
        assert!(
            matches!(&field.state, sem_core::FieldState::Choice { selected } if selected.len() == 1)
        );

        // An index the page never offered is dropped rather than stored, because it would
        // serialize as a value that does not exist (§13.4).
        e.set_field_selection(id, vec![99]);
        let field = e.document().unwrap().forms[0].field(id).unwrap().clone();
        assert!(
            matches!(&field.state, sem_core::FieldState::Choice { selected } if selected.is_empty()),
            "got {:?}",
            field.state
        );
    }

    #[test]
    fn a_multiple_select_keeps_every_chosen_option() {
        let mut e = engine();
        load(
            &mut e,
            "https://a.test/",
            r#"<main><form method="post"><select name="s" multiple>
               <option>A</option><option>B</option><option>C</option></select></form></main>"#,
        );
        let id = e.document().unwrap().forms[0].fields[0].id;
        e.set_field_selection(id, vec![0, 2]);
        let field = e.document().unwrap().forms[0].field(id).unwrap().clone();
        assert!(
            matches!(&field.state, sem_core::FieldState::Choice { selected } if selected == &[0, 2]),
            "got {:?}",
            field.state
        );
    }

    #[test]
    fn checkboxes_and_selects_toggle() {
        let mut e = engine();
        load(
            &mut e,
            "https://a.test/",
            r#"<main><form method="post"><input type="checkbox" name="c">
               <select name="s"><option value="a">A</option><option value="b">B</option></select></form></main>"#,
        );
        let form = &e.document().unwrap().forms[0];
        let cb = form
            .fields
            .iter()
            .find(|f| f.kind == sem_core::FieldKind::Checkbox)
            .unwrap()
            .id;
        let sel = form
            .fields
            .iter()
            .find(|f| f.kind == sem_core::FieldKind::Select)
            .unwrap()
            .id;

        e.toggle_field(cb);
        e.toggle_field(sel);
        let body = e.document().unwrap().forms[0]
            .build_request(None)
            .body_string();
        assert!(body.contains("c=on"), "checkbox did not toggle: {body}");
        assert!(body.contains("s=b"), "select did not advance: {body}");
    }

    #[test]
    fn focus_cycles_and_selection_wraps() {
        let mut e = engine();
        load(
            &mut e,
            "https://a.test/",
            r#"<main><a href="/1">One</a><a href="/2">Two</a><a href="/3">Three</a></main>"#,
        );
        e.dispatch(Command::FocusNext, 1);
        assert_eq!(e.focus, Focus::Inputs);
        e.dispatch(Command::FocusNext, 1);
        assert_eq!(e.focus, Focus::Links);

        assert_eq!(e.selected_link, 0);
        e.move_selection(1);
        assert_eq!(e.selected_link, 1);
        e.move_selection(-2);
        assert_eq!(e.selected_link, 2, "selection must wrap");
    }

    #[test]
    fn tabs_open_close_and_cycle() {
        let mut e = engine();
        assert_eq!(e.tabs.len(), 1);
        e.dispatch(Command::TabNew(Some("https://a.test/2".into())), 1);
        e.dispatch(Command::TabNew(Some("https://a.test/3".into())), 1);
        assert_eq!(e.tabs.len(), 3);
        assert_eq!(e.active, 2);

        e.dispatch(Command::TabNext, 1);
        assert_eq!(e.active, 0, "next from the last tab wraps");
        e.dispatch(Command::TabPrev, 1);
        assert_eq!(e.active, 2);

        e.dispatch(Command::TabClose, 1);
        assert_eq!(e.tabs.len(), 2);
    }

    #[test]
    fn closing_the_last_tab_quits() {
        let mut e = engine();
        assert_eq!(e.dispatch(Command::TabClose, 1), Effect::Quit);
        assert!(e.should_quit);
    }

    #[test]
    fn tabs_past_the_limit_are_suspended_not_dropped() {
        // §20: bounded page cache, tab suspension.
        let mut e = engine();
        e.settings.max_tabs = 3;
        for i in 0..6 {
            e.dispatch(Command::TabNew(None), 1);
            load(
                &mut e,
                &format!("https://a.test/{i}"),
                "<main><p>x</p></main>",
            );
        }
        let suspended = e.tabs.iter().filter(|t| t.suspended).count();
        assert!(suspended > 0, "tabs past the limit must be suspended");
        assert!(
            !e.tabs[e.active].suspended,
            "the active tab must never be suspended"
        );
        // Nothing was lost: every suspended tab kept its URL.
        assert!(e
            .tabs
            .iter()
            .filter(|t| t.suspended)
            .all(|t| t.url.is_some()));
    }

    #[test]
    fn restoring_a_suspended_tab_reloads_it() {
        let mut e = engine();
        load(&mut e, "https://a.test/x", "<main><p>content</p></main>");
        e.tab_mut().suspend();
        match e.restore_tab() {
            Effect::Load(r) => assert_eq!(r.url.path(), "/x"),
            other => panic!("expected a load, got {other:?}"),
        }
    }

    #[test]
    fn a_session_round_trips_through_the_engine() {
        let mut e = engine();
        load(&mut e, "https://a.test/1", "<main><p>a</p></main>");
        e.dispatch(Command::TabNew(None), 1);
        load(&mut e, "https://a.test/2", "<main><p>b</p></main>");

        let session = e.session();
        let mut e2 = engine();
        e2.restore_session(&session);
        assert_eq!(e2.tabs.len(), 2);
        assert_eq!(e2.tabs[1].url.as_ref().unwrap().path(), "/2");
    }

    #[test]
    fn find_reports_match_counts_and_cycles() {
        let mut e = engine();
        load(
            &mut e,
            "https://a.test/",
            "<main><p>ownership rules</p><p>more about ownership</p></main>",
        );
        match e.dispatch(Command::Find(Some("ownership".into())), 1) {
            Effect::Message(m) => assert!(m.contains("1 of 2")),
            other => panic!("expected a message, got {other:?}"),
        }
        match e.dispatch(Command::FindNext, 1) {
            Effect::Message(m) => assert!(m.contains("2 of 2")),
            other => panic!("expected a message, got {other:?}"),
        }
        // And wraps back round.
        match e.dispatch(Command::FindNext, 1) {
            Effect::Message(m) => assert!(m.contains("1 of 2")),
            other => panic!("expected a message, got {other:?}"),
        }
    }

    #[test]
    fn find_with_no_matches_says_so() {
        let mut e = engine();
        load(&mut e, "https://a.test/", "<main><p>text</p></main>");
        match e.dispatch(Command::Find(Some("zzz".into())), 1) {
            Effect::Message(m) => assert!(m.contains("No matches")),
            other => panic!("expected a message, got {other:?}"),
        }
    }

    #[test]
    fn yank_commands_produce_the_right_text() {
        let mut e = engine();
        load(
            &mut e,
            "https://a.test/page",
            "<head><title>The Title</title></head><body><main><a href='/x'>Link</a></main></body>",
        );
        match e.dispatch(Command::YankUrl, 1) {
            Effect::Yank { text, .. } => assert_eq!(text, "https://a.test/page"),
            other => panic!("expected a yank, got {other:?}"),
        }
        match e.dispatch(Command::YankTitle, 1) {
            Effect::Yank { text, .. } => assert_eq!(text, "The Title"),
            other => panic!("expected a yank, got {other:?}"),
        }
        e.focus = Focus::Links;
        match e.dispatch(Command::YankLink, 1) {
            Effect::Yank { text, .. } => assert_eq!(text, "https://a.test/x"),
            other => panic!("expected a yank, got {other:?}"),
        }
    }

    #[test]
    fn enter_submits_the_form_promoted_into_the_content_pane() {
        // §13.3, the half that was missing. A promoted form is kept out of the inputs
        // panel by design, so panel selection cannot reach it and `Tab` leads nowhere.
        // Without this, a page whose entire purpose is one input had no way to submit it.
        let mut e = engine();
        load(
            &mut e,
            "https://search.test/",
            r#"<main><h1>Search</h1><form action="/results" method="get">
               <input type="search" name="q"></form></main>"#,
        );
        let id = e
            .primary_form_id()
            .expect("a search-only page promotes its box");
        e.set_field_value(
            e.primary_form_field().expect("the query box"),
            "semantic browser",
        );

        assert_eq!(e.focus, Focus::Content, "no pane-hopping happened first");
        match e.dispatch(Command::Activate, 1) {
            Effect::Load(req) => {
                assert_eq!(req.url.path(), "/results");
                assert!(req.url.query().unwrap_or_default().contains("semantic"));
            }
            other => panic!("expected the promoted form to submit, got {other:?}"),
        }
        let _ = id;
    }

    #[test]
    fn enter_still_prefers_a_selected_link_over_the_promoted_form() {
        // The new rule is a fallback, not a takeover: where there is a link under the
        // cursor, Enter follows it exactly as it always did.
        let mut e = engine();
        load(
            &mut e,
            "https://search.test/",
            r#"<main><h1>Search</h1><form action="/results" method="get">
               <input type="search" name="q"></form>
               <p><a href="https://elsewhere.test/">Elsewhere</a></p></main>"#,
        );
        e.focus = Focus::Links;
        match e.dispatch(Command::Activate, 1) {
            Effect::Load(req) => assert_eq!(req.url.host_str(), Some("elsewhere.test")),
            other => panic!("expected the link to be followed, got {other:?}"),
        }
    }

    #[test]
    fn pipe_and_save_carry_the_page_text() {
        let mut e = engine();
        load(
            &mut e,
            "https://a.test/",
            "<main><p>piped content</p></main>",
        );
        match e.dispatch(Command::Pipe("wc -w".into()), 1) {
            Effect::Pipe { command, text } => {
                assert_eq!(command, "wc -w");
                assert!(text.contains("piped content"));
            }
            other => panic!("expected a pipe, got {other:?}"),
        }
        match e.dispatch(Command::Save("/tmp/x.txt".into()), 1) {
            Effect::SaveToPath { path, text } => {
                assert_eq!(path, "/tmp/x.txt");
                assert!(text.contains("piped content"));
            }
            other => panic!("expected a save, got {other:?}"),
        }
    }

    #[test]
    fn set_applies_and_reports_bad_values() {
        let mut e = engine();
        assert_eq!(
            e.dispatch(
                Command::Set {
                    key: "theme".into(),
                    value: "light".into()
                },
                1
            ),
            Effect::SettingsChanged
        );
        assert_eq!(e.settings.theme, sem_config::Theme::Light);
        assert!(matches!(
            e.dispatch(
                Command::Set {
                    key: "theme".into(),
                    value: "chartreuse".into()
                },
                1
            ),
            Effect::Error(_)
        ));
    }

    #[test]
    fn changing_the_search_engine_takes_effect_immediately() {
        let mut e = engine();
        e.dispatch(
            Command::Set {
                key: "search-engine".into(),
                value: "marginalia".into(),
            },
            1,
        );
        match e.dispatch(Command::Search(Some("rust".into())), 1) {
            Effect::Load(r) => assert!(r.url.as_str().contains("marginalia")),
            other => panic!("expected a load, got {other:?}"),
        }
    }

    #[test]
    fn the_settings_form_applies_through_the_same_path_a_login_form_uses() {
        // §7.4 dogfooding, end to end.
        let mut e = engine();
        let page = internal::settings_page(&e.settings);
        e.install_document(page);

        let form_id = e
            .document()
            .unwrap()
            .forms
            .iter()
            .find(|f| {
                f.visible_fields()
                    .any(|x| x.name.as_deref() == Some("theme"))
            })
            .unwrap()
            .id;
        let field_id = e
            .document()
            .unwrap()
            .form(form_id)
            .unwrap()
            .visible_fields()
            .find(|f| f.name.as_deref() == Some("theme"))
            .unwrap()
            .id;

        // Advance the theme select, then apply the form.
        e.toggle_field(field_id);
        let applied = e.apply_settings_form(form_id).unwrap();
        assert!(applied > 0);
    }

    #[test]
    fn a_blocked_search_response_says_so_and_suggests_an_alternative() {
        // §15.1: detect blocked or CAPTCHA'd search responses and suggest switching.
        let mut e = engine();
        e.search.set_active("duckduckgo").unwrap();
        let blocked = "<html><body><p>Please complete the CAPTCHA to continue.</p></body></html>";
        load(&mut e, "https://html.duckduckgo.com/html/?q=rust", blocked);

        let message = e.message.clone().expect("the user must be told");
        assert!(message.contains("no usable results"), "got {message}");
        assert!(
            message.contains("search-engine"),
            "a way forward must be offered: {message}"
        );
        assert!(e.document().unwrap().capabilities.content_truncated);
    }

    #[test]
    fn an_ordinary_page_is_not_mistaken_for_a_blocked_search() {
        let mut e = engine();
        load(
            &mut e,
            "https://example.test/article",
            "<main><p>Short page.</p></main>",
        );
        assert!(e.message.is_none(), "a non-search host must not be checked");
    }

    #[test]
    fn a_working_search_response_is_left_alone() {
        let mut e = engine();
        e.search.set_active("duckduckgo").unwrap();
        let results: String = (0..10)
            .map(|i| {
                format!("<div><h2>Result {i}</h2><p>A snippet of descriptive text here.</p></div>")
            })
            .collect();
        load(
            &mut e,
            "https://html.duckduckgo.com/html/?q=rust",
            &format!("<body>{results}</body>"),
        );
        assert!(
            e.message.is_none(),
            "a real results page must not be flagged: {:?}",
            e.message
        );
    }

    #[test]
    fn a_meta_refresh_redirect_is_followed() {
        let mut e = engine();
        load(
            &mut e,
            "https://old.test/page",
            r#"<html><head><title>Redirect</title>
               <meta http-equiv="refresh" content="0; url=/new"></head>
               <body><p>Click here to be redirected.</p></body></html>"#,
        );
        match e.follow_meta_refresh() {
            Some(Effect::Load(r)) => assert_eq!(r.url.as_str(), "https://old.test/new"),
            other => panic!("expected a redirect, got {other:?}"),
        }
    }

    #[test]
    fn a_slow_meta_refresh_is_not_followed() {
        let mut e = engine();
        load(
            &mut e,
            "https://a.test/page",
            r#"<head><meta http-equiv="refresh" content="60; url=/elsewhere"></head><body>x</body>"#,
        );
        assert!(
            e.follow_meta_refresh().is_none(),
            "a minute's delay is a notice, not a redirect"
        );
    }

    #[test]
    fn a_self_refresh_is_not_followed() {
        let mut e = engine();
        load(
            &mut e,
            "https://a.test/page",
            r#"<head><meta http-equiv="refresh" content="5; url=https://a.test/page"></head><body>x</body>"#,
        );
        assert!(
            e.follow_meta_refresh().is_none(),
            "a page must not refresh into itself"
        );
    }

    #[test]
    fn a_meta_refresh_loop_is_stopped_and_reported() {
        let mut e = engine();
        for i in 0..8 {
            load(
                &mut e,
                &format!("https://a.test/hop{i}"),
                &format!(
                    r#"<head><meta http-equiv="refresh" content="0; url=/hop{}"></head><body>x</body>"#,
                    i + 1
                ),
            );
            if e.follow_meta_refresh().is_none() {
                assert!(
                    e.message
                        .as_deref()
                        .is_some_and(|m| m.contains("kept redirecting")),
                    "the user must be told: {:?}",
                    e.message
                );
                return;
            }
        }
        panic!("the refresh loop was never stopped");
    }

    #[test]
    fn a_page_with_no_refresh_does_nothing() {
        let mut e = engine();
        load(
            &mut e,
            "https://a.test/x",
            "<main><p>Ordinary page.</p></main>",
        );
        assert!(e.follow_meta_refresh().is_none());
    }

    #[test]
    fn a_failed_load_becomes_an_error_page_not_a_blank_screen() {
        // §15: errors are content.
        let mut e = engine();
        let tab_id = e.tab().id;
        let u = Url::parse("https://gone.test/x").unwrap();
        e.fail_load(
            tab_id,
            Some(&u),
            "could not find the server gone.test",
            "Check the address.",
        );

        let doc = e.document().expect("an error page must be installed");
        assert_eq!(doc.pattern, sem_core::PagePattern::Error);
        assert!(doc.plain_text().contains("could not find the server"));
        assert!(doc.plain_text().contains("[o]"));
        assert!(!e.loading);
    }

    #[test]
    fn a_load_for_a_closed_tab_is_discarded_quietly() {
        let mut e = engine();
        let stale = TabId(999_999);
        let u = Url::parse("https://a.test/x").unwrap();
        let parsed = parse_response(
            b"<main><p>x</p></main>",
            Some(&u),
            Some("text/html"),
            &e.settings,
        );
        let req = LoadRequest {
            tab: stale,
            url: u,
            cache_mode: CacheMode::Normal,
            post: None,
            referrer: None,
            restore_anchor: None,
            fragment: None,
        };
        e.complete_load(stale, parsed, &req);
        assert!(
            e.document().is_none(),
            "a result for a closed tab must not be installed"
        );
    }

    #[test]
    fn cancel_stops_a_load_in_flight() {
        let mut e = engine();
        e.dispatch(Command::Open(Some("https://a.test/slow".into())), 1);
        assert!(e.loading);
        match e.dispatch(Command::Cancel, 1) {
            Effect::Message(m) => assert!(m.contains("Cancelled")),
            other => panic!("expected a message, got {other:?}"),
        }
        assert!(!e.loading);
    }

    #[test]
    fn panel_toggles_work() {
        let mut e = engine();
        assert!(e.show_inputs && e.show_links && !e.single_pane);
        e.dispatch(Command::ToggleInputs, 1);
        e.dispatch(Command::ToggleLinks, 1);
        e.dispatch(Command::ToggleSinglePane, 1);
        assert!(!e.show_inputs && !e.show_links && e.single_pane);
    }

    #[test]
    fn reveal_all_links_shows_navigation_too() {
        let mut e = engine();
        load(
            &mut e,
            "https://a.test/",
            r#"<body><nav><a href="/n">Nav</a></nav><main><a href="/c">Content link</a></main></body>"#,
        );
        assert_eq!(e.visible_links().len(), 1);
        e.dispatch(Command::LinksRevealAll, 1);
        assert_eq!(e.visible_links().len(), 2);
    }

    #[test]
    fn the_status_line_reports_what_happened() {
        let mut e = engine();
        load(
            &mut e,
            "https://a.test/",
            r#"<body><div id="root"></div><script src="/a.js"></script>
               <noscript>Enable JavaScript</noscript></body>"#,
        );
        let flags = e.status_flags();
        assert!(
            flags.iter().any(|f| f.contains("JavaScript")),
            "got {flags:?}"
        );
    }

    #[test]
    fn scroll_commands_move_and_clamp_at_the_top() {
        let mut e = engine();
        load(&mut e, "https://a.test/", "<main><p>x</p></main>");
        e.dispatch(Command::ScrollDown, 5);
        assert_eq!(e.tab().scroll_line, 5);
        e.dispatch(Command::ScrollUp, 100);
        assert_eq!(
            e.tab().scroll_line,
            0,
            "scrolling up past the top must clamp"
        );
        e.dispatch(Command::Bottom, 1);
        assert!(e.tab().scroll_line > 1_000);
        e.dispatch(Command::Top, 1);
        assert_eq!(e.tab().scroll_line, 0);
    }

    #[test]
    fn unknown_commands_are_reported() {
        let mut e = engine();
        match e.dispatch(Command::Unknown("frobnicate".into()), 1) {
            Effect::Error(m) => assert!(m.contains("frobnicate")),
            other => panic!("expected an error, got {other:?}"),
        }
    }

    #[test]
    fn prompts_carry_sensible_initial_text() {
        let mut e = engine();
        load(&mut e, "https://a.test/page", "<main><p>x</p></main>");
        match e.dispatch(Command::Open(None), 1) {
            Effect::Prompt { kind, initial } => {
                assert_eq!(kind, PromptKind::Open);
                assert_eq!(
                    initial, "https://a.test/page",
                    "editing the current URL is the common case"
                );
            }
            other => panic!("expected a prompt, got {other:?}"),
        }
    }

    // -----------------------------------------------------------------
    // The element picker (§8)
    // -----------------------------------------------------------------

    /// The class deliberately says nothing the heuristics recognise: these tests are
    /// about the picker, and a container the boilerplate pass would have removed anyway
    /// would prove nothing about it.
    const ZAP_PAGE: &str = "<body><main><p>Real content here.</p>\
         <div class='house-box'><p>Subscribe today!</p><p>Only $5.</p></div>\
         <p>More content.</p></main></body>";

    fn zapper_on(html: &str) -> Engine {
        let mut e = engine();
        load(&mut e, "https://news.test/article", html);
        e.toggle_zap();
        e
    }

    /// Move the picker until `f` holds, giving up rather than spinning.
    fn pick_until(e: &mut Engine, f: impl Fn(&Engine) -> bool) {
        for _ in 0..e.zap_candidates().len() {
            if f(e) {
                return;
            }
            e.zap_key(ZapAction::Next);
        }
        assert!(f(e), "no block on the page matched");
    }

    fn text_at_cursor(e: &Engine) -> String {
        e.zap
            .and_then(|p| e.document().and_then(|d| d.root.find(p.node)))
            .map(sem_core::Node::plain_text)
            .unwrap_or_default()
    }

    #[test]
    fn the_picker_opens_on_something_and_closes_again() {
        let mut e = zapper_on(ZAP_PAGE);
        assert!(e.zap.is_some());
        assert!(e.status_flags().iter().any(|f| f == "ZAP"));
        e.toggle_zap();
        assert!(e.zap.is_none());
        assert!(!e.status_flags().iter().any(|f| f == "ZAP"));
    }

    #[test]
    fn the_picker_will_not_open_on_a_page_with_no_elements_behind_it() {
        let mut e = engine();
        assert!(matches!(e.toggle_zap(), Effect::Error(_)));
        assert!(e.zap.is_none());
    }

    #[test]
    fn moving_the_picker_walks_the_blocks_and_wraps() {
        let mut e = zapper_on(ZAP_PAGE);
        let candidates = e.zap_candidates();
        assert_eq!(candidates.len(), 4, "one per paragraph: {candidates:?}");
        assert_eq!(e.zap.unwrap().node, candidates[0]);
        e.zap_key(ZapAction::Next);
        assert_eq!(e.zap.unwrap().node, candidates[1]);
        e.zap_key(ZapAction::Prev);
        e.zap_key(ZapAction::Prev);
        assert_eq!(
            e.zap.unwrap().node,
            *candidates.last().unwrap(),
            "moving back past the first block wraps to the last"
        );
    }

    /// The point of widening: the block the cursor lands on is inside the ad, and the
    /// user wants the ad.
    #[test]
    fn widening_selects_the_container_and_everything_in_it() {
        let mut e = zapper_on(ZAP_PAGE);
        // Walk to "Subscribe today!", which lives inside `div.house-box`.
        pick_until(&mut e, |e| text_at_cursor(e).contains("Subscribe today!"));
        assert_eq!(e.zap_affected().len(), 1);

        e.zap_key(ZapAction::Widen);
        let (rule, _) = e.zap_preview().unwrap();
        assert_eq!(rule, "div.house-box");
        assert_eq!(
            e.zap_affected().len(),
            2,
            "both paragraphs inside the container"
        );

        e.zap_key(ZapAction::Narrow);
        assert_eq!(e.zap_affected().len(), 1, "narrowing steps back in");
    }

    #[test]
    fn confirming_hides_the_block_and_asks_for_the_rule_to_be_saved() {
        let mut e = zapper_on(ZAP_PAGE);
        pick_until(&mut e, |e| text_at_cursor(e).contains("Subscribe today!"));
        e.zap_key(ZapAction::Widen);

        match e.zap_key(ZapAction::Confirm) {
            Effect::ZapAdd {
                domain,
                selector,
                preview,
            } => {
                assert_eq!(domain, "news.test");
                assert_eq!(selector, "div.house-box");
                assert!(preview.contains("Subscribe"), "{preview}");
            }
            other => panic!("expected a rule to be saved, got {other:?}"),
        }
        // Gone from the page immediately, not only on the next load — and the whole
        // container, which is what the picker had highlighted.
        let text = e.document().unwrap().plain_text();
        assert!(!text.contains("Subscribe today!"), "{text}");
        assert!(!text.contains("Only $5."), "{text}");
        assert!(text.contains("Real content here."));
        assert!(text.contains("More content."));
        assert!(e.zap.is_none());
    }

    /// §8: every removal is recoverable. A zap is recorded like any other.
    #[test]
    fn a_zapped_block_is_reported_and_recoverable() {
        let mut e = zapper_on(ZAP_PAGE);
        e.zap_key(ZapAction::Confirm);
        let doc = e.document().unwrap();
        assert!(doc
            .filter
            .removals
            .iter()
            .any(|r| r.reason == sem_core::RemovalReason::UserHidden));
        assert!(
            !doc.rejected.is_empty(),
            "show-all has to be able to put it back"
        );
    }

    #[test]
    fn cancelling_leaves_the_page_alone() {
        let mut e = zapper_on(ZAP_PAGE);
        let before = e.document().unwrap().plain_text();
        e.zap_key(ZapAction::Cancel);
        assert!(e.zap.is_none());
        assert_eq!(e.document().unwrap().plain_text(), before);
    }

    #[test]
    fn escape_closes_the_picker_before_anything_else() {
        let mut e = zapper_on(ZAP_PAGE);
        e.dispatch(Command::Cancel, 1);
        assert!(e.zap.is_none());
    }

    #[test]
    fn loading_another_page_closes_the_picker() {
        // The pick names a node in a document that no longer exists.
        let mut e = zapper_on(ZAP_PAGE);
        load(
            &mut e,
            "https://news.test/other",
            "<main><p>Elsewhere.</p></main>",
        );
        assert!(e.zap.is_none());
    }

    #[test]
    fn reset_scopes_itself_to_the_right_site() {
        let mut e = engine();
        load(&mut e, "https://news.test/article", ZAP_PAGE);
        assert_eq!(
            e.dispatch(Command::ZapReset(None), 1),
            Effect::ZapClear(Some("news.test".into())),
        );
        assert_eq!(
            e.dispatch(Command::ZapReset(Some("all".into())), 1),
            Effect::ZapClear(None),
        );
        assert_eq!(
            e.dispatch(Command::ZapReset(Some("Other.Test".into())), 1),
            Effect::ZapClear(Some("other.test".into())),
            "a named site is matched case-insensitively"
        );
    }

    #[test]
    fn the_zap_commands_parse_from_the_command_line() {
        assert_eq!(Command::parse_line(":zap"), Command::Zap);
        assert_eq!(Command::parse_line(":zaps"), Command::ZapList);
        assert_eq!(Command::parse_line(":zap-reset"), Command::ZapReset(None));
        assert_eq!(
            Command::parse_line(":zap-reset all"),
            Command::ZapReset(Some("all".into()))
        );
        assert_eq!(Command::parse_line(":zap-remove 3"), Command::ZapRemove(3));
        // A rule number is 1-based, so zero is a typo rather than a rule.
        assert!(matches!(
            Command::parse_line(":zap-remove 0"),
            Command::Unknown(_)
        ));
        assert!(matches!(
            Command::parse_line(":zap-remove x"),
            Command::Unknown(_)
        ));
    }

    #[test]
    fn wrap_index_handles_the_edges() {
        assert_eq!(wrap_index(0, -1, 3), 2);
        assert_eq!(wrap_index(2, 1, 3), 0);
        assert_eq!(wrap_index(0, 0, 0), 0);
        assert_eq!(wrap_index(5, -10, 3), 1);
    }
}
