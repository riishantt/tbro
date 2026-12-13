//! Internal `tbro://` pages (§7.4).
//!
//! History, bookmarks, downloads, settings, help, and errors are served from an internal
//! scheme and rendered **through the same pipeline as any web page**. This is mandatory
//! dogfooding: if the settings page cannot be built out of the forms machinery, the forms
//! machinery is not good enough.
//!
//! So `tbro://settings` really is a `Document` full of `Form`s, with fields, labels, and
//! inferred intents, submitted through the same `build_request` path a login form uses.
//! Bugs in the forms code show up here first, on every launch.

use sem_config::{SettingKind, Settings};
use sem_core::{
    Cell, ChoiceOption, Document, Field, FieldKind, FieldState, Form, FormIntent, FormMethod,
    IdGen, Inference, InferenceSource, LinkIndex, LinkRef, LinkRole, Node, NodeKind, PagePattern,
    Row, SafeText, SourceKind, Span, StatusLevel, Style, SubmitButton,
};
use sem_store::{Bookmark, DownloadRecord, HistoryEntry, OfflineEntry};
use url::Url;

/// Which internal page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InternalPage {
    Home,
    History,
    Bookmarks,
    Downloads,
    Offline,
    Settings,
    Help,
    Cookies,
    FilterReport,
    /// The zapper's rule list: everything hidden, and where.
    Zaps,
    Chat,
    Error,
    Unknown(String),
}

impl InternalPage {
    /// Parse a `tbro://` URL.
    #[must_use]
    pub fn from_url(url: &Url) -> Option<Self> {
        // `tbro://` is the old spelling and still resolves, because it is written into
        // bookmarks and history that predate the rename.
        if !matches!(url.scheme(), "tbro" | "sem") {
            return None;
        }
        // `tbro://home` puts "home" in the host, `sem:home` puts it in the path.
        let name = url
            .host_str()
            .map(str::to_string)
            .or_else(|| Some(url.path().trim_start_matches('/').to_string()))
            .unwrap_or_default();
        Some(match name.as_str() {
            "" | "home" | "start" => Self::Home,
            "history" => Self::History,
            "bookmarks" => Self::Bookmarks,
            "downloads" => Self::Downloads,
            "offline" | "saved" => Self::Offline,
            "settings" | "config" => Self::Settings,
            "help" => Self::Help,
            "cookies" => Self::Cookies,
            "filter-report" | "filter" => Self::FilterReport,
            "zaps" | "hidden" => Self::Zaps,
            "chat" | "ask" => Self::Chat,
            "error" => Self::Error,
            other => Self::Unknown(other.to_string()),
        })
    }

    #[must_use]
    pub fn url(&self) -> Url {
        let name = match self {
            Self::Home => "home",
            Self::History => "history",
            Self::Bookmarks => "bookmarks",
            Self::Downloads => "downloads",
            Self::Offline => "offline",
            Self::Settings => "settings",
            Self::Help => "help",
            Self::Cookies => "cookies",
            Self::FilterReport => "filter-report",
            Self::Zaps => "zaps",
            Self::Chat => "chat",
            Self::Error => "error",
            Self::Unknown(_) => "unknown",
        };
        Url::parse(&format!("tbro://{name}")).unwrap_or_else(|_| {
            // The literal is always valid; this branch cannot run.
            Url::parse("tbro://home").expect("the tbro://home literal always parses")
        })
    }

    #[must_use]
    pub const fn title(&self) -> &'static str {
        match self {
            Self::Home => "tbro",
            Self::History => "History",
            Self::Bookmarks => "Bookmarks",
            Self::Downloads => "Downloads",
            Self::Offline => "Saved pages",
            Self::Settings => "Settings",
            Self::Help => "Help and keyboard reference",
            Self::Cookies => "Cookies",
            Self::FilterReport => "Filter report",
            Self::Zaps => "Hidden elements",
            Self::Chat => "Chat",
            Self::Error => "Error",
            Self::Unknown(_) => "Unknown internal page",
        }
    }
}

/// A builder that mirrors what an adapter does, so internal pages go through the same
/// shape of construction as parsed ones.
pub struct PageBuilder {
    ids: IdGen,
    blocks: Vec<Node>,
    /// Consecutive [`PageBuilder::item`] calls, waiting to become one list.
    ///
    /// They are gathered rather than emitted one at a time because a numbered list is a
    /// list, and the renderer gives a real list its hanging indent and aligned numbers.
    /// Emitting each entry as a paragraph with a hand-drawn "1. " in front produced
    /// exactly the bug this exists to prevent: a long entry wrapping flush to the margin,
    /// under its own number.
    pending_items: Vec<Node>,
    /// The number the gathered list starts at, taken from its first entry.
    list_start: i64,
    links: Vec<LinkRef>,
    forms: Vec<Form>,
}

impl PageBuilder {
    #[must_use]
    pub fn new() -> Self {
        Self {
            ids: IdGen::new(),
            blocks: Vec::new(),
            pending_items: Vec::new(),
            list_start: 1,
            links: Vec::new(),
            forms: Vec::new(),
        }
    }

    pub fn heading(&mut self, level: u8, text: &str) -> &mut Self {
        let node = Node::new(
            self.ids.node(),
            NodeKind::Heading {
                level,
                spans: vec![Span::text(text)],
            },
        );
        self.push_block(node);
        self
    }

    pub fn para(&mut self, text: &str) -> &mut Self {
        let node = Node::new(
            self.ids.node(),
            NodeKind::Paragraph {
                spans: vec![Span::text(text)],
            },
        );
        self.push_block(node);
        self
    }

    pub fn spans(&mut self, spans: Vec<Span>) -> &mut Self {
        let node = Node::new(self.ids.node(), NodeKind::Paragraph { spans });
        self.push_block(node);
        self
    }

    pub fn status(&mut self, level: StatusLevel, text: &str) -> &mut Self {
        let node = Node::new(
            self.ids.node(),
            NodeKind::Status {
                level,
                message: SafeText::sanitize(text),
            },
        );
        self.push_block(node);
        self
    }

    pub fn divider(&mut self) -> &mut Self {
        let node = Node::new(self.ids.node(), NodeKind::Divider);
        self.push_block(node);
        self
    }

    pub fn code(&mut self, lang: Option<&str>, text: &str) -> &mut Self {
        let node = Node::new(
            self.ids.node(),
            NodeKind::Code {
                lang: lang.map(str::to_string),
                text: SafeText::sanitize(text),
            },
        );
        self.push_block(node);
        self
    }

    /// A link that appears both in the reading stream and in the links panel.
    pub fn link(&mut self, url: Url, text: &str, role: LinkRole) -> &mut Self {
        let id = self.ids.link();
        let mut l = LinkRef::new(id, url, SafeText::sanitize(text));
        l.role = role;
        l.score = if role == LinkRole::Content { 0.8 } else { 0.4 };
        self.links.push(l);
        let node = Node::new(
            self.ids.node(),
            NodeKind::Paragraph {
                spans: vec![Span::text(text).with_link(id)],
            },
        );
        self.push_block(node);
        self
    }

    /// A row in a numbered list, with an optional link.
    ///
    /// `index` is accepted for the caller's convenience and to keep the numbering visible
    /// at the call site; the list itself is numbered by the renderer, from the index of
    /// its first entry.
    pub fn item(&mut self, index: usize, title: &str, meta: &str, url: Option<Url>) -> &mut Self {
        let mut spans: Vec<Span> = Vec::new();
        match url {
            Some(u) => {
                let id = self.ids.link();
                let mut l = LinkRef::new(id, u, SafeText::sanitize(title));
                l.role = LinkRole::Content;
                l.score = 0.8;
                self.links.push(l);
                spans.push(Span::text(title).with_link(id));
            }
            None => spans.push(Span::text(title)),
        }
        if !meta.is_empty() {
            spans.push(Span::styled(
                SafeText::sanitize(format!("  ·  {meta}")),
                Style {
                    italic: true,
                    ..Style::plain()
                },
            ));
        }
        if self.pending_items.is_empty() {
            self.list_start = i64::try_from(index).unwrap_or(1);
        }
        let para = Node::new(self.ids.node(), NodeKind::Paragraph { spans });
        self.pending_items.push(Node::new(
            self.ids.node(),
            NodeKind::ListItem {
                children: vec![para],
            },
        ));
        self
    }

    /// Turn any gathered items into a list, before something else is pushed.
    fn flush_items(&mut self) {
        if self.pending_items.is_empty() {
            return;
        }
        let items = std::mem::take(&mut self.pending_items);
        let node = Node::new(
            self.ids.node(),
            NodeKind::List {
                ordered: true,
                start: self.list_start,
                items,
            },
        );
        self.blocks.push(node);
    }

    fn push_block(&mut self, node: Node) {
        self.flush_items();
        self.blocks.push(node);
    }

    pub fn table(&mut self, headers: &[&str], rows: Vec<Vec<String>>) -> &mut Self {
        let head = vec![Row {
            cells: headers
                .iter()
                .map(|h| Cell::header(vec![Span::text(*h)]))
                .collect(),
        }];
        let body = rows
            .into_iter()
            .map(|r| Row {
                cells: r
                    .into_iter()
                    .map(|c| Cell::new(vec![Span::text(c)]))
                    .collect(),
            })
            .collect();
        let node = Node::new(
            self.ids.node(),
            NodeKind::Table {
                caption: None,
                head,
                body,
            },
        );
        self.push_block(node);
        self
    }

    /// Add a form and drop a `FormRef` marker where it sits in reading order.
    pub fn form(&mut self, form: Form) -> &mut Self {
        let node = Node::new(self.ids.node(), NodeKind::FormRef { form_id: form.id });
        self.push_block(node);
        self.forms.push(form);
        self
    }

    #[must_use]
    pub fn ids(&mut self) -> &mut IdGen {
        &mut self.ids
    }

    /// Finish into a `Document` indistinguishable in shape from a parsed one.
    #[must_use]
    pub fn build(mut self, page: &InternalPage, pattern: PagePattern) -> Document {
        self.flush_items();
        let root = Node::new(
            self.ids.node(),
            NodeKind::Article {
                children: std::mem::take(&mut self.blocks),
            },
        );
        let mut doc = Document::empty(SourceKind::Internal);
        doc.url = Some(page.url());
        doc.title = SafeText::sanitize(page.title());
        doc.root = root;
        doc.links = LinkIndex::new(self.links);
        doc.forms = self.forms;
        doc.pattern = pattern;
        doc.capabilities.extraction_confidence = 1.0;
        doc.derive_outline();
        doc
    }
}

impl Default for PageBuilder {
    fn default() -> Self {
        Self::new()
    }
}

/// The start page.
#[must_use]
pub fn home(search_engine: &str) -> Document {
    let mut b = PageBuilder::new();
    b.heading(1, "tbro");
    b.para("A semantic terminal browser. It reads the web for meaning, not for layout.");
    b.divider();

    // A search box, which the primary-action rule promotes into the content pane.
    let mut form = Form::new(
        b.ids().form(),
        Url::parse("tbro://search").unwrap_or_else(|_| {
            Url::parse("tbro://home").expect("the tbro://home literal always parses")
        }),
    );
    form.method = FormMethod::Get;
    let field_id = b.ids().field();
    let mut q = Field::new(
        field_id,
        FieldKind::Search,
        Inference::new("Search the web".into(), InferenceSource::ExplicitLabel),
    );
    q.name = Some("q".into());
    q.placeholder = Some(SafeText::sanitize(format!("search with {search_engine}")));
    form.fields.push(q);
    let btn_id = b.ids().field();
    form.fields.push(Field::new(
        btn_id,
        FieldKind::Submit,
        Inference::new("Search".into(), InferenceSource::ExplicitLabel),
    ));
    form.submits.push(SubmitButton::new(btn_id, "Search"));
    form.intent =
        Inference::with_confidence(FormIntent::Search, InferenceSource::ExplicitLabel, 0.99);
    form.label = Inference::new("Search".into(), InferenceSource::ExplicitLabel);
    form.placement = sem_core::InputPlacement::PrimaryContent;
    form.expanded = true;
    b.form(form);

    b.heading(2, "Getting started");
    b.para("go   open a URL, or search when the input is not a URL");
    b.para("gs   search with the configured engine");
    b.para("hh   history, searchable across everything you have read");
    b.para("bb   bookmarks");
    b.para("?    help and settings");
    b.para("q    quit");
    b.divider();
    b.para(
        "This browser makes no requests you did not ask for. There is no telemetry, no \
         analytics, and no crash reporting. The one exception is the filter-list update, \
         which is off until you turn it on in settings.",
    );

    let mut doc = b.build(&InternalPage::Home, PagePattern::PrimaryAction);
    doc.capabilities.extraction_confidence = 1.0;
    doc
}

/// History, newest first (§21.1).
#[must_use]
pub fn history_page(entries: &[HistoryEntry], query: Option<&str>) -> Document {
    let mut b = PageBuilder::new();
    b.heading(1, "History");
    match query {
        Some(q) if !q.trim().is_empty() => {
            b.para(&format!("{} result(s) for “{q}”", entries.len()));
        }
        _ => {
            b.para(&format!(
                "{} page(s). Type to filter, or use :find to search page text.",
                entries.len()
            ));
        }
    }
    b.divider();

    if entries.is_empty() {
        b.status(StatusLevel::Info, "Nothing here yet.");
    }
    for (i, e) in entries.iter().enumerate() {
        let meta = format!(
            "{} · {} visit{} · {}",
            e.pattern,
            e.visit_count,
            if e.visit_count == 1 { "" } else { "s" },
            relative_time(e.last_visit)
        );
        let title = if e.title.trim().is_empty() {
            e.url.clone()
        } else {
            e.title.clone()
        };
        b.item(i + 1, &title, &meta, Url::parse(&e.url).ok());
    }

    b.build(&InternalPage::History, PagePattern::Listing)
}

/// Bookmarks (§21.2).
#[must_use]
pub fn bookmarks_page(marks: &[Bookmark]) -> Document {
    let mut b = PageBuilder::new();
    b.heading(1, "Bookmarks");
    b.para(&format!(
        "{} bookmark(s). Press ba to add the current page.",
        marks.len()
    ));
    b.divider();

    if marks.is_empty() {
        b.status(
            StatusLevel::Info,
            "No bookmarks yet. Press ba on any page to add one.",
        );
    }
    for (i, m) in marks.iter().enumerate() {
        let meta = if m.tags.is_empty() {
            relative_time(m.added_at)
        } else {
            format!("{} · {}", m.tags.join(", "), relative_time(m.added_at))
        };
        let title = if m.title.trim().is_empty() {
            m.url.clone()
        } else {
            m.title.clone()
        };
        b.item(i + 1, &title, &meta, Url::parse(&m.url).ok());
    }

    b.build(&InternalPage::Bookmarks, PagePattern::Listing)
}

/// Downloads (§21.3).
#[must_use]
pub fn downloads_page(records: &[DownloadRecord]) -> Document {
    let mut b = PageBuilder::new();
    b.heading(1, "Downloads");
    b.divider();
    if records.is_empty() {
        b.status(
            StatusLevel::Info,
            "Nothing downloaded yet. Press df on a focused link.",
        );
    }
    let rows: Vec<Vec<String>> = records
        .iter()
        .map(|d| {
            vec![
                d.path.rsplit('/').next().unwrap_or(&d.path).to_string(),
                human_bytes(d.bytes),
                d.content_type.clone().unwrap_or_else(|| "unknown".into()),
                relative_time(d.started_at),
            ]
        })
        .collect();
    if !rows.is_empty() {
        b.table(&["File", "Size", "Type", "When"], rows);
    }
    b.build(&InternalPage::Downloads, PagePattern::Table)
}

/// Saved pages (§21.4).
#[must_use]
pub fn offline_page(entries: &[OfflineEntry]) -> Document {
    let mut b = PageBuilder::new();
    b.heading(1, "Saved pages");
    b.para(&format!(
        "{} page(s) saved for offline reading. Press dd on any page to save it.",
        entries.len()
    ));
    b.divider();
    if entries.is_empty() {
        b.status(StatusLevel::Info, "Nothing saved yet.");
    }
    for (i, e) in entries.iter().enumerate() {
        let meta = format!(
            "{} · {} · {}",
            e.source_kind,
            human_bytes(e.bytes),
            relative_time(e.saved_at)
        );
        b.item(i + 1, &e.title, &meta, Url::parse(&e.url).ok());
    }
    b.build(&InternalPage::Offline, PagePattern::Listing)
}

/// The settings page, **built from the forms machinery** (§7.4, §21.5).
///
/// Every row here is a real [`Field`] in a real [`Form`], with an inferred label and a
/// wire name. Submitting goes through `Form::build_request` exactly as a login form does.
#[must_use]
pub fn settings_page(settings: &Settings) -> Document {
    let mut b = PageBuilder::new();
    b.heading(1, "Settings");
    b.para(
        "Every option here is also a line in your config file. Changes are written to \
         config.toml and take effect immediately.",
    );
    b.divider();

    // One form per group, so the inputs panel shows Display, Privacy, Network, and so on
    // as separate collapsible groups.
    let mut groups: Vec<&'static str> = Vec::new();
    for spec in Settings::schema() {
        if !groups.contains(&spec.group) {
            groups.push(spec.group);
        }
    }

    for group in groups {
        let form_id = b.ids().form();
        let mut form = Form::new(
            form_id,
            Url::parse("tbro://settings").unwrap_or_else(|_| {
                Url::parse("tbro://home").expect("the tbro://home literal always parses")
            }),
        );
        form.method = FormMethod::Post;
        form.name = Some(group.to_ascii_lowercase());
        form.label = Inference::new(group.to_string(), InferenceSource::EnclosingHeading);
        form.intent =
            Inference::with_confidence(FormIntent::Filter, InferenceSource::EnclosingHeading, 0.8);

        for spec in Settings::schema().iter().filter(|s| s.group == group) {
            let current = settings.get(spec.key).unwrap_or_default();
            let field_id = b.ids().field();
            let kind = match spec.kind {
                SettingKind::Bool => FieldKind::Checkbox,
                SettingKind::Number => FieldKind::Number,
                SettingKind::Choice(_) => FieldKind::Select,
                SettingKind::Text => FieldKind::Text,
            };
            let mut field = Field::new(
                field_id,
                kind,
                Inference::new(spec.label.to_string(), InferenceSource::ExplicitLabel),
            );
            field.name = Some(spec.key.to_string());
            field.help = Some(SafeText::sanitize(spec.help));
            field.state = match spec.kind {
                SettingKind::Bool => FieldState::Toggle {
                    checked: current == "true",
                    value: "true".into(),
                },
                SettingKind::Choice(options) => {
                    field.options = options.iter().map(|o| ChoiceOption::new(*o, *o)).collect();
                    let selected = field
                        .options
                        .iter()
                        .position(|o| o.value == current)
                        .map(|i| vec![i])
                        .unwrap_or_default();
                    FieldState::Choice { selected }
                }
                _ => FieldState::text(current),
            };
            field.initial = field.state.clone();
            form.fields.push(field);
        }

        let btn_id = b.ids().field();
        let mut btn = Field::new(
            btn_id,
            FieldKind::Submit,
            Inference::new(
                format!("Save {}", group.to_lowercase()),
                InferenceSource::ExplicitLabel,
            ),
        );
        btn.name = Some("save".into());
        form.fields.push(btn);
        let mut submit = SubmitButton::new(btn_id, format!("Save {}", group.to_lowercase()));
        submit.name = Some("save".into());
        submit.value = Some(group.to_ascii_lowercase());
        form.submits.push(submit);

        b.heading(2, group);
        for spec in Settings::schema().iter().filter(|s| s.group == group) {
            let current = settings.get(spec.key).unwrap_or_default();
            b.spans(vec![
                Span::styled(
                    SafeText::sanitize(format!("{}: ", spec.label)),
                    Style {
                        bold: true,
                        ..Style::plain()
                    },
                ),
                Span::text(current),
                Span::styled(
                    SafeText::sanitize(format!("  ({})", spec.key)),
                    Style {
                        italic: true,
                        ..Style::plain()
                    },
                ),
            ]);
        }
        b.form(form);
    }

    b.build(&InternalPage::Settings, PagePattern::Dashboard)
}

/// Help and the keyboard reference (§19).
#[must_use]
pub fn help_page(keymap: &sem_config::Keymap) -> Document {
    let mut b = PageBuilder::new();
    b.heading(1, "Help");
    b.para(
        "tbro renders what a page means rather than where its elements sat. \
         Content reads on the left; controls live on the right.",
    );

    b.heading(2, "Keyboard");
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut actions: Vec<&str> = keymap.actions();
    actions.sort_unstable();
    for action in actions {
        let keys = keymap.keys_for(action).join("  ");
        rows.push(vec![
            keys,
            action.to_string(),
            describe_action(action).to_string(),
        ]);
    }
    b.table(&["Keys", "Action", "What it does"], rows);

    b.heading(2, "Following links");
    b.para(
        "Two ways. Press f for hints: every link gets a number, type it and press Enter. \
         Or press Tab until the LINKS panel is focused, move with the arrows or j and k, \
         and press Enter. The arrows scroll the article while the content pane has focus, \
         and move the selection while a panel does.",
    );

    b.heading(2, "The inputs panel");
    b.para(
        "Tab moves between panes. Inside the inputs panel, ↑ and ↓ (or k and j) walk the \
         whole list — group headers and fields alike. Space acts on the selected row: it \
         expands or collapses a group, ticks a checkbox, and opens a dropdown. In an open \
         dropdown, type to filter, ↑↓ to move, Enter to choose, Esc to cancel. Press i to \
         type into a text field, and Enter to submit the form.",
    );

    b.heading(2, "Reading at full width");
    b.para(
        "gf hides both side panels and gives the article the whole screen. The text \
         widens with it: the usual line-length cap is there because a very long line is \
         hard to read, and gf is you asking for the opposite. Press it again to put the \
         panels back the way they were. A link title too wide for a panel scrolls while \
         it is selected, so you can read the rest of it without leaving the list.",
    );

    b.heading(2, "Images");
    b.para(
        "Click an image, or press gi, to see it at full size. Any key closes it. Inline, \
         an image fills the width it is given, up to max-image-rows or sixty per cent of \
         the screen, whichever is smaller.",
    );

    b.heading(2, "Chat");
    b.para(
        "gc opens a conversation with a language model. It is a page like any other, so / \
         searches the transcript, y yanks it, and | pipes it. Press i to type a message \
         and Enter to send it. gk forgets the conversation.",
    );
    b.para(
        "The transcript is held in memory only. It is not written to history, not saved \
         offline, and gone when this session ends.",
    );
    b.para(
        "The key lives in chat-key in your config directory, readable only by you, or in \
         OPENAI_API_KEY, which wins. chat-endpoint and chat-model point it at anything \
         speaking the same format, including a model running on this machine.",
    );

    b.heading(2, "Mouse");
    b.para(
        "Click a link to follow it, a field to edit or open it, and a group header to \
         expand it. The wheel scrolls the pane under the pointer. While the mouse is \
         captured your terminal's own click-to-select-text is disabled — turn mouse off \
         in settings to get it back, or hold Shift (Option on macOS) to bypass capture \
         for one drag.",
    );

    b.heading(2, "Command mode");
    b.para("Press : for command mode. Available commands:");
    b.code(
        None,
        &if sem_core::Document::empty(SourceKind::Internal)
            .display_title()
            .is_empty()
        {
            crate::command::Command::command_names().join("  ")
        } else {
            crate::command::Command::command_names().join("  ")
        },
    );

    b.heading(2, "What this browser does not do");
    b.para("It does not run JavaScript. Pages that need it are reported, never faked.");
    b.para("It does not play video or audio. Press o to open media in your graphical browser.");
    b.para("It does not circumvent paywalls. It detects and reports them.");
    b.para("It does not read cookies from your other browsers, and does not export to them.");
    b.para(
        "It sends no telemetry. The only request it makes on its own is the filter-list \
         update, which is off until you enable it.",
    );

    b.heading(2, "Limits of sign-in support");
    b.para(
        "Form-POST login works, and the session is kept in this browser's own cookie jar. \
         OAuth and SSO redirect chains, JavaScript login widgets, CAPTCHA, and two-factor \
         prompts do not work here; when one is detected the browser says so and offers to \
         hand off to your graphical browser. Cookies obtained there are not imported back: \
         that isolation is deliberate.",
    );

    b.build(&InternalPage::Help, PagePattern::Document)
}

/// One-line description per action, for the help table.
#[must_use]
pub fn describe_action(action: &str) -> &'static str {
    match action {
        "open" => "Open a URL, or search when the input is not a URL",
        "search" => "Search with the configured engine",
        "home" => "Go to the start page",
        "feed" => "Open this site's RSS or Atom feed",
        "back" => "Back",
        "forward" => "Forward",
        "reload" => "Reload",
        "reload-nocache" => "Reload, bypassing the cache",
        "stop" => "Stop loading",
        "page-next" => "Next page (pagination)",
        "page-prev" => "Previous page (pagination)",
        "scroll-down" => "Scroll down one line",
        "scroll-up" => "Scroll up one line",
        "scroll-half-down" => "Scroll down half a screen",
        "scroll-half-up" => "Scroll up half a screen",
        "scroll-page-down" => "Scroll down a screen",
        "scroll-page-up" => "Scroll up a screen",
        "top" => "Go to the top",
        "bottom" => "Go to the bottom",
        "line-start" => "Go to the start of the line",
        "focus-next" => "Focus the next pane",
        "focus-prev" => "Focus the previous pane",
        "toggle-inputs" => "Show or hide the inputs panel",
        "toggle-links" => "Show or hide the links panel",
        "toggle-single-pane" => "Switch between two-pane and stacked layout",
        "focus-mode" => "Hide both panels and read at full width",
        "activate" => "Open the focused item, or submit the focused form",
        "edit-input" => "Start editing the focused input",
        "cancel" => "Leave input mode, or cancel the current load",
        "hint-mode" => "Show link hints",
        "links-reveal-all" => "Reveal navigation and footer links too",
        "open-external" => "Open the focused link in your graphical browser",
        "open-external-page" => "Open this page in your graphical browser",
        "show-all" => "Reveal content the filter removed",
        "find" => "Find in page",
        "find-next" => "Next match",
        "find-prev" => "Previous match",
        "tab-list" => "List tabs",
        "tab-new" => "New tab",
        "tab-close" => "Close this tab",
        "tab-next" => "Next tab",
        "tab-prev" => "Previous tab",
        "view-image" => "Show the image on screen at full size",
        "chat" => "Chat with a language model",
        "chat-clear" => "Forget the conversation and start again",
        "history" => "History, searchable full-text",
        "bookmarks" => "Bookmarks",
        "bookmark-add" => "Bookmark this page",
        "bookmark-remove" => "Remove this bookmark",
        "downloads" => "Downloads",
        "save-offline" => "Save this page for offline reading",
        "download-link" => "Download the focused link",
        "cookies" => "Show cookies for this site",
        "cache-clear" => "Clear the HTTP cache",
        "yank-url" => "Copy this page's URL",
        "yank-link" => "Copy the focused link's URL",
        "yank-title" => "Copy this page's title",
        "help" => "Help and settings",
        "settings" => "Settings",
        "source" => "View the page source",
        "filter-report" => "What the content filter removed, and why",
        "zap" => "Pick an element and hide it on this site for good",
        "zap-reset" => "Bring back everything hidden on this site",
        "zap-list" => "List every element you have hidden",
        "classify-report" => "How this page was classified",
        "edit" => "Open the page in $EDITOR",
        "command" => "Command mode",
        "quit" => "Quit",
        _ => "",
    }
}

/// The filter report (§8).
#[must_use]
pub fn filter_report_page(doc: &Document) -> Document {
    let mut b = PageBuilder::new();
    b.heading(1, "Filter report");
    b.para(&format!(
        "{} element(s) removed, {} character(s) of content, {} request(s) blocked.",
        doc.filter.total_removals(),
        doc.filter.total_chars_removed(),
        doc.filter.blocked_requests.len()
    ));
    b.para("Press the show-all key to put the removed content back into the reading stream.");
    b.divider();

    if doc.filter.is_empty() {
        b.status(StatusLevel::Info, "Nothing was removed from this page.");
    }

    if !doc.filter.removals.is_empty() {
        b.heading(2, "Removed from the page");
        for (reason, count) in doc.filter.by_reason() {
            b.heading(3, &format!("{} ({count})", reason.label()));
            for r in doc
                .filter
                .removals
                .iter()
                .filter(|r| r.reason == reason)
                .take(50)
            {
                b.spans(vec![
                    Span::styled(
                        SafeText::sanitize(format!("{}  ", r.path)),
                        Style {
                            code: true,
                            ..Style::plain()
                        },
                    ),
                    Span::safe(r.preview.clone()),
                ]);
            }
        }
    }

    if !doc.filter.blocked_requests.is_empty() {
        b.heading(2, "Blocked requests");
        for (i, br) in doc.filter.blocked_requests.iter().take(200).enumerate() {
            let meta = br.rule.clone().unwrap_or_default();
            b.item(i + 1, &br.url, &meta, None);
        }
    }

    b.build(&InternalPage::FilterReport, PagePattern::Listing)
}

/// Put zap rules in the order `:zaps` shows them: this site first, then by site, then
/// newest first within a site.
///
/// The listing and `:zap-remove <n>` must agree on what "rule 3" means, so both go
/// through here rather than each sorting for itself.
pub fn order_zaps(rules: &mut [sem_core::ZapRule], current_host: Option<&str>) {
    rules.sort_by(|a, b| {
        let mine = |r: &sem_core::ZapRule| current_host.is_none_or(|h| h != r.domain);
        mine(a)
            .cmp(&mine(b))
            .then_with(|| a.domain.cmp(&b.domain))
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| a.selector.cmp(&b.selector))
    });
}

/// Everything the zapper is hiding, and how to get it back.
#[must_use]
pub fn zaps_page(rules: &[sem_core::ZapRule], current_host: Option<&str>) -> Document {
    let mut b = PageBuilder::new();
    b.heading(1, "Hidden elements");
    b.para(&format!(
        "{} rule(s). Each one hides an element you zapped, on every visit, until you \
         reset it.",
        rules.len()
    ));
    b.para(
        "Press the zap key to hide something, :zap-reset to bring back everything on \
         this site, :zap-reset all for every site, or :zap-remove <n> for one rule.",
    );
    b.divider();

    if rules.is_empty() {
        b.status(
            StatusLevel::Info,
            "Nothing is hidden. Press the zap key on a page to pick an element.",
        );
        return b.build(&InternalPage::Zaps, PagePattern::Listing);
    }

    // Rendered in the order given, with a heading whenever the site changes. The caller
    // ordered them with `order_zaps`, and `:zap-remove <n>` counts through the same list
    // — the number on screen has to be the number that works.
    let mut current_domain: Option<&str> = None;
    for (i, r) in rules.iter().enumerate() {
        if current_domain != Some(r.domain.as_str()) {
            current_domain = Some(r.domain.as_str());
            let label = if r.domain == sem_core::ALL_SITES {
                "every site".to_string()
            } else if current_host == Some(r.domain.as_str()) {
                format!("{} (this site)", r.domain)
            } else {
                r.domain.clone()
            };
            b.heading(2, &label);
        }
        let mut preview: String = r.preview.chars().take(60).collect();
        if r.preview.chars().count() > 60 {
            preview.push('…');
        }
        b.item(i + 1, &r.selector, preview.trim(), None);
    }

    b.build(&InternalPage::Zaps, PagePattern::Listing)
}

/// Cookies for a host.
#[must_use]
pub fn cookies_page(host: Option<&str>, rows: Vec<(String, String, String, String)>) -> Document {
    let mut b = PageBuilder::new();
    b.heading(1, "Cookies");
    match host {
        Some(h) => b.para(&format!("{} cookie(s) for {h}.", rows.len())),
        None => b.para(&format!("{} cookie(s) in this browser's jar.", rows.len())),
    };
    b.para(
        "These are tbro's own cookies. It never reads cookies from Chrome, Firefox, \
         or Safari, and never writes to them.",
    );
    b.divider();
    if rows.is_empty() {
        b.status(StatusLevel::Info, "No cookies stored.");
    } else {
        // Values are deliberately absent: §27 forbids logging or displaying cookie values.
        b.table(
            &["Name", "Domain", "Path", "Expires"],
            rows.into_iter()
                .map(|(n, d, p, e)| vec![n, d, p, e])
                .collect(),
        );
    }
    b.build(&InternalPage::Cookies, PagePattern::Table)
}

/// The error page (§15, §17). Errors are content, not dialogs.
#[must_use]
pub fn error_page(
    url: Option<&Url>,
    reason: &str,
    advice: &str,
    actions: &[(&str, &str)],
) -> Document {
    let mut b = PageBuilder::new();
    b.heading(1, "This page could not be loaded.");
    if let Some(u) = url {
        b.spans(vec![
            Span::styled(
                SafeText::sanitize("Address: "),
                Style {
                    bold: true,
                    ..Style::plain()
                },
            ),
            Span::styled(
                SafeText::sanitize(u.as_str()),
                Style {
                    code: true,
                    ..Style::plain()
                },
            ),
        ]);
    }
    b.divider();
    b.spans(vec![
        Span::styled(
            SafeText::sanitize("Reason: "),
            Style {
                bold: true,
                ..Style::plain()
            },
        ),
        Span::text(reason),
    ]);
    b.para(advice);
    b.divider();
    b.heading(2, "Options");
    for (key, what) in actions {
        b.spans(vec![
            Span::styled(
                SafeText::sanitize(format!("[{key}]  ")),
                Style {
                    code: true,
                    bold: true,
                    ..Style::plain()
                },
            ),
            Span::text(*what),
        ]);
    }

    let mut doc = b.build(&InternalPage::Error, PagePattern::Error);
    doc.url = url.cloned();
    doc.title = SafeText::sanitize(format!("Error: {reason}"));
    doc.status = sem_core::PageStatus::NetworkError;
    doc.capabilities.extraction_confidence = 1.0;
    doc
}

/// The standard action list for an error page.
#[must_use]
pub fn default_error_actions() -> Vec<(&'static str, &'static str)> {
    vec![
        ("o", "Open in your graphical browser"),
        ("r", "Reload"),
        ("gb", "Back"),
        ("go", "Open a different address"),
    ]
}

/// What the chat page is doing right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatState {
    /// Ready for a message.
    Idle,
    /// A request is in flight.
    Waiting,
    /// The last request failed. Both halves are shown: §7 forbids a page that reports a
    /// failure without saying what to do about it.
    Failed { reason: String, advice: String },
}

/// A conversation with a chat model.
///
/// The page is a `Document` like any other: turns are headings and paragraphs, and the
/// message box is a real `Form` submitted through the same `build_request` path a login
/// form uses. Nothing here is a special rendering mode — which is the point. The reader
/// scrolls it, searches it with `/`, yanks it with `y`, and pipes it with `|`, because it
/// is made of the same parts as a web page.
///
/// A transcript is prose, so `PagePattern::Conversation` is the honest classification and
/// the reader gets the layout they already know.
#[must_use]
pub fn chat_page(
    turns: &[sem_net::ChatTurn],
    state: &ChatState,
    model: &str,
    host: &str,
    has_key: bool,
) -> Document {
    let mut b = PageBuilder::new();
    b.heading(1, "Chat");

    if has_key {
        b.para(&format!("Talking to {model} at {host}."));
    } else {
        // No key: the page's whole job is to collect one, so nothing else is shown first.
        b.status(
            StatusLevel::Warning,
            "No API key is set, so nothing can be sent yet.",
        );
        b.para(
            "Paste a key below and it is written to chat-key in your config directory, \
             readable only by you. Setting OPENAI_API_KEY in the environment works too, \
             and takes precedence over the file.",
        );
        b.para(&format!(
            "The key is sent to {host} and nowhere else. To talk to a different \
             service — including a model running on this machine — change chat.endpoint \
             on the settings page.",
        ));
        let form = key_form(b.ids(), true);
        b.form(form);
        return finish_chat(b, PagePattern::PrimaryAction);
    }

    b.divider();

    if turns.is_empty() {
        b.para("Nothing has been said yet. Type a message below and press Enter to send.");
    }
    for turn in turns {
        // A system prompt is an instruction to the model, not a turn of the conversation.
        if turn.role == sem_net::ChatRole::System {
            continue;
        }
        b.heading(2, turn.role.label());
        // Blank lines separate paragraphs, the way they do in the prose this is.
        for para in turn.content.split("\n\n") {
            let para = para.trim();
            if !para.is_empty() {
                b.para(para);
            }
        }
    }

    match state {
        ChatState::Idle => {}
        ChatState::Waiting => {
            b.status(StatusLevel::Info, "Waiting for a reply… Esc cancels.");
        }
        ChatState::Failed { reason, advice } => {
            b.status(StatusLevel::Error, &format!("{reason}. {advice}"));
        }
    }

    b.divider();
    let form = message_form(b.ids(), state == &ChatState::Waiting);
    b.form(form);
    b.heading(2, "This conversation");
    b.para(
        "The whole transcript is sent with every message, because the endpoint remembers \
         nothing between calls. It is held in memory only: it is not written to history, \
         it is not saved to disk, and it is gone when this session ends.",
    );
    b.para("Press gk to clear it and start again.");

    finish_chat(b, PagePattern::Conversation)
}

/// Build the document, keeping the id allocation the two forms above assumed.
fn finish_chat(b: PageBuilder, pattern: PagePattern) -> Document {
    let mut doc = b.build(&InternalPage::Chat, pattern);
    doc.capabilities.extraction_confidence = 1.0;
    doc
}

/// The message box.
///
/// A `Textarea` rather than a `Text` field: a question is often several sentences, and the
/// field kind is what tells the editor to accept a newline instead of submitting on one.
fn message_form(ids: &mut IdGen, waiting: bool) -> Form {
    let mut form = Form::new(ids.form(), InternalPage::Chat.url());
    form.method = FormMethod::Post;
    form.name = Some("message".into());
    form.label = Inference::new("Message".into(), InferenceSource::ExplicitLabel);
    form.intent =
        Inference::with_confidence(FormIntent::Search, InferenceSource::ExplicitLabel, 0.9);
    // §13.3: the page exists to do this one thing, so the box belongs in the reading
    // column rather than in a side panel the reader has to go looking for.
    form.placement = sem_core::InputPlacement::PrimaryContent;
    form.expanded = true;

    let field_id = ids.field();
    let mut message = Field::new(
        field_id,
        FieldKind::Textarea,
        Inference::new("Message".into(), InferenceSource::ExplicitLabel),
    );
    message.name = Some("message".into());
    message.placeholder = Some(SafeText::sanitize(if waiting {
        "waiting for a reply…"
    } else {
        "ask anything"
    }));
    message.disabled = waiting;
    form.fields.push(message);

    let btn_id = ids.field();
    form.fields.push(Field::new(
        btn_id,
        FieldKind::Submit,
        Inference::new("Send".into(), InferenceSource::ExplicitLabel),
    ));
    form.submits.push(SubmitButton::new(btn_id, "Send"));
    form
}

/// The key box, shown when there is no key and reachable from the settings page.
fn key_form(ids: &mut IdGen, primary: bool) -> Form {
    let mut form = Form::new(ids.form(), InternalPage::Chat.url());
    form.method = FormMethod::Post;
    form.name = Some("key".into());
    form.label = Inference::new("API key".into(), InferenceSource::ExplicitLabel);
    // Not a login: nothing is being signed in to. `Unknown` keeps the panel heading the
    // explicit label above rather than relabelling the box "Login".
    form.intent =
        Inference::with_confidence(FormIntent::Unknown, InferenceSource::ExplicitLabel, 0.9);
    if primary {
        form.placement = sem_core::InputPlacement::PrimaryContent;
        form.expanded = true;
    }

    let field_id = ids.field();
    let mut key = Field::new(
        field_id,
        // `Password` is what makes the editor mask it and keeps it out of the yank
        // buffer and the field-value display.
        FieldKind::Password,
        Inference::new("API key".into(), InferenceSource::ExplicitLabel),
    );
    key.name = Some("key".into());
    key.placeholder = Some(SafeText::sanitize("sk-…"));
    key.help = Some(SafeText::sanitize(
        "Written to chat-key in your config directory, readable only by you.",
    ));
    form.fields.push(key);

    let btn_id = ids.field();
    form.fields.push(Field::new(
        btn_id,
        FieldKind::Submit,
        Inference::new("Save key".into(), InferenceSource::ExplicitLabel),
    ));
    form.submits.push(SubmitButton::new(btn_id, "Save key"));
    form
}

/// A page for a `tbro://` address that does not exist.
#[must_use]
pub fn unknown_page(name: &str) -> Document {
    let mut b = PageBuilder::new();
    b.heading(1, "Unknown internal page");
    b.para(&format!("There is no internal page called “{name}”."));
    b.divider();
    b.heading(2, "Available");
    for p in [
        "home",
        "history",
        "bookmarks",
        "downloads",
        "offline",
        "settings",
        "help",
        "cookies",
    ] {
        if let Ok(u) = Url::parse(&format!("tbro://{p}")) {
            b.link(u, p, LinkRole::Content);
        }
    }
    b.build(
        &InternalPage::Unknown(name.to_string()),
        PagePattern::Navigation,
    )
}

/// "3 minutes ago", "yesterday", "2024-03-04".
#[must_use]
pub fn relative_time(unix_secs: i64) -> String {
    let now = sem_store::schema::now_secs();
    let delta = now - unix_secs;
    match delta {
        d if d < 0 => "just now".into(),
        d if d < 60 => "just now".into(),
        d if d < 3_600 => format!("{} min ago", d / 60),
        d if d < 86_400 => format!(
            "{} hour{} ago",
            d / 3_600,
            if d / 3_600 == 1 { "" } else { "s" }
        ),
        d if d < 172_800 => "yesterday".into(),
        d if d < 2_592_000 => format!("{} days ago", d / 86_400),
        _ => format_date(unix_secs),
    }
}

/// `YYYY-MM-DD` from a Unix timestamp, without a date library.
#[must_use]
pub fn format_date(unix_secs: i64) -> String {
    let days = unix_secs.div_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Howard Hinnant's civil-from-days.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// `1.2 MB`, `340 kB`, `912 bytes`.
#[must_use]
pub fn human_bytes(bytes: u64) -> String {
    const UNITS: &[(&str, u64)] = &[("GB", 1_000_000_000), ("MB", 1_000_000), ("kB", 1_000)];
    for (label, size) in UNITS {
        if bytes >= *size {
            return format!("{:.1} {label}", bytes as f64 / *size as f64);
        }
    }
    format!("{bytes} bytes")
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

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn internal_urls_parse_in_both_forms() {
        assert_eq!(
            InternalPage::from_url(&url("tbro://history")),
            Some(InternalPage::History)
        );
        assert_eq!(
            InternalPage::from_url(&url("tbro://settings")),
            Some(InternalPage::Settings)
        );
        assert_eq!(
            InternalPage::from_url(&url("tbro://home")),
            Some(InternalPage::Home)
        );
        assert!(InternalPage::from_url(&url("https://a.test/")).is_none());
        assert!(matches!(
            InternalPage::from_url(&url("tbro://nonsense")),
            Some(InternalPage::Unknown(_))
        ));
    }

    #[test]
    fn the_old_scheme_still_resolves() {
        // `sem://` predates the rename to tbro and is written into saved bookmarks,
        // history rows, and session files. Dropping it would turn those into errors.
        assert_eq!(
            InternalPage::from_url(&url("sem://history")),
            Some(InternalPage::History)
        );
        assert_eq!(
            InternalPage::from_url(&url("sem://home")),
            Some(InternalPage::Home)
        );
        // Anything else is still not an internal page.
        assert_eq!(InternalPage::from_url(&url("https://a.test/")), None);

        // New URLs are written in the new spelling.
        assert_eq!(InternalPage::History.url().scheme(), "tbro");
    }

    #[test]
    fn page_urls_round_trip() {
        for p in [
            InternalPage::Home,
            InternalPage::History,
            InternalPage::Bookmarks,
            InternalPage::Downloads,
            InternalPage::Offline,
            InternalPage::Settings,
            InternalPage::Help,
            InternalPage::Cookies,
        ] {
            assert_eq!(InternalPage::from_url(&p.url()), Some(p.clone()), "{p:?}");
            assert!(!p.title().is_empty());
        }
    }

    #[test]
    fn the_settings_page_is_built_from_real_forms() {
        // §7.4's dogfooding requirement, asserted directly.
        let doc = settings_page(&Settings::default());
        assert!(
            !doc.forms.is_empty(),
            "settings must be forms, not hand-drawn text"
        );

        let total_fields: usize = doc.forms.iter().map(Form::visible_field_count).sum();
        assert!(
            total_fields >= 10,
            "expected a field per setting, got {total_fields}"
        );

        // Every field has a real label and a wire name, exactly like a web form.
        for form in &doc.forms {
            for field in form.visible_fields() {
                assert!(!field.label.value.is_empty());
                assert!(
                    field.name.is_some(),
                    "a setting with no key cannot be saved"
                );
            }
            // And the form serializes through the same path a login form does.
            let req = form.build_request(None);
            assert!(!req.body_string().is_empty() || form.visible_field_count() == 0);
        }
    }

    #[test]
    fn settings_fields_reflect_current_values() {
        let s = Settings {
            theme: sem_config::Theme::Light,
            images: false,
            ..Settings::default()
        };
        let doc = settings_page(&s);

        let theme = doc
            .forms
            .iter()
            .flat_map(Form::visible_fields)
            .find(|f| f.name.as_deref() == Some("theme"))
            .unwrap();
        assert_eq!(theme.display_value(), "light");

        let images = doc
            .forms
            .iter()
            .flat_map(Form::visible_fields)
            .find(|f| f.name.as_deref() == Some("images"))
            .unwrap();
        assert_eq!(images.display_value(), "[ ]");
    }

    #[test]
    fn every_schema_key_appears_on_the_settings_page() {
        let doc = settings_page(&Settings::default());
        let names: Vec<String> = doc
            .forms
            .iter()
            .flat_map(Form::visible_fields)
            .filter_map(|f| f.name.clone())
            .collect();
        for spec in Settings::schema() {
            assert!(
                names.iter().any(|n| n == spec.key),
                "{} is missing from the page",
                spec.key
            );
        }
    }

    #[test]
    fn the_home_page_promotes_its_search_box_to_content() {
        let doc = home("duckduckgo");
        assert_eq!(doc.pattern, PagePattern::PrimaryAction);
        let form = doc
            .primary_form()
            .expect("the search box must be the content");
        assert_eq!(form.intent.value, FormIntent::Search);
        assert!(form.expanded);
    }

    #[test]
    fn the_chat_page_asks_for_a_key_before_anything_else() {
        // With no key nothing can be sent, so the page's one job is collecting one. The
        // message box would be a control that cannot work.
        let doc = chat_page(&[], &ChatState::Idle, "m", "api.example.test", false);
        assert_eq!(doc.pattern, PagePattern::PrimaryAction);
        assert_eq!(doc.forms.len(), 1, "only the key box");
        let form = &doc.forms[0];
        assert_eq!(form.placement, sem_core::InputPlacement::PrimaryContent);
        assert_eq!(
            form.fields[0].kind,
            FieldKind::Password,
            "a key is a secret"
        );
        assert!(
            doc.plain_text().contains("api.example.test"),
            "name the host"
        );
    }

    #[test]
    fn a_transcript_renders_as_turns_in_order() {
        let turns = [
            sem_net::ChatTurn::new(sem_net::ChatRole::System, "be brief"),
            sem_net::ChatTurn::new(sem_net::ChatRole::User, "hello"),
            sem_net::ChatTurn::new(sem_net::ChatRole::Assistant, "hi there"),
        ];
        let doc = chat_page(&turns, &ChatState::Idle, "m", "h.test", true);
        assert_eq!(doc.pattern, PagePattern::Conversation);
        let text = doc.plain_text();
        let at = |s: &str| text.find(s).unwrap_or(usize::MAX);
        assert!(at("hello") < at("hi there"), "reading order: {text:?}");
        // A system prompt instructs the model; it is not a turn of the conversation and
        // showing it would put words in the reader's mouth.
        assert!(!text.contains("be brief"), "{text:?}");
    }

    #[test]
    fn a_reply_in_flight_says_so_and_disables_the_box() {
        let turns = [sem_net::ChatTurn::new(sem_net::ChatRole::User, "hello")];
        let doc = chat_page(&turns, &ChatState::Waiting, "m", "h.test", true);
        assert!(doc.plain_text().contains("Waiting"), "{}", doc.plain_text());
        let message = doc
            .forms
            .iter()
            .find(|f| f.name.as_deref() == Some("message"));
        assert!(
            message.expect("the message form").fields[0].disabled,
            "a second message while one is in flight interleaves two replies"
        );
    }

    #[test]
    fn a_failed_reply_says_what_to_do_about_it() {
        // §7: a page that reports a failure without an action is the dead end the rule
        // exists to forbid.
        let doc = chat_page(
            &[],
            &ChatState::Failed {
                reason: "the service returned 401".into(),
                advice: "Set a different key on this page.".into(),
            },
            "m",
            "h.test",
            true,
        );
        let text = doc.plain_text();
        assert!(text.contains("401"), "{text:?}");
        assert!(text.contains("Set a different key"), "{text:?}");
        // And the box is still there, so the next attempt costs nothing.
        assert!(doc
            .forms
            .iter()
            .any(|f| f.name.as_deref() == Some("message")));
    }

    #[test]
    fn the_message_box_is_content_not_a_panel_row() {
        // §13.3: the page exists to do this one thing.
        let doc = chat_page(&[], &ChatState::Idle, "m", "h.test", true);
        let form = doc
            .forms
            .iter()
            .find(|f| f.name.as_deref() == Some("message"))
            .expect("the message form");
        assert_eq!(form.placement, sem_core::InputPlacement::PrimaryContent);
        assert!(form.expanded);
        // A textarea, so Enter inside the editor makes a paragraph rather than sending.
        assert_eq!(form.fields[0].kind, FieldKind::Textarea);
    }

    #[test]
    fn chat_resolves_from_both_spellings_and_round_trips() {
        assert_eq!(
            InternalPage::from_url(&url("tbro://chat")),
            Some(InternalPage::Chat)
        );
        assert_eq!(
            InternalPage::from_url(&url("sem://chat")),
            Some(InternalPage::Chat)
        );
        assert_eq!(
            InternalPage::from_url(&InternalPage::Chat.url()),
            Some(InternalPage::Chat)
        );
    }

    #[test]
    fn the_help_page_documents_every_bound_action() {
        let keymap = sem_config::Keymap::default_validated();
        let doc = help_page(&keymap);
        let text = doc.plain_text();
        for action in keymap.actions() {
            assert!(
                !describe_action(action).is_empty(),
                "{action} is bound but has no description"
            );
            assert!(
                text.contains(action),
                "{action} is missing from the help page"
            );
        }
    }

    #[test]
    fn the_help_page_states_the_limits_honestly() {
        let doc = help_page(&sem_config::Keymap::default_validated());
        let text = doc.plain_text().to_lowercase();
        assert!(text.contains("javascript"));
        assert!(text.contains("paywall"));
        assert!(text.contains("telemetry"));
        assert!(text.contains("oauth"));
    }

    #[test]
    fn empty_lists_say_so_rather_than_showing_nothing() {
        for doc in [
            history_page(&[], None),
            bookmarks_page(&[]),
            downloads_page(&[]),
            offline_page(&[]),
        ] {
            let mut has_status = false;
            doc.root.walk(&mut |n| {
                if matches!(n.kind, NodeKind::Status { .. }) {
                    has_status = true;
                }
            });
            assert!(has_status, "{} shows nothing at all when empty", doc.title);
        }
    }

    #[test]
    fn history_entries_become_openable_links() {
        let entries = vec![HistoryEntry {
            id: 1,
            url: "https://a.test/x".into(),
            title: "Page X".into(),
            pattern: "article".into(),
            visit_count: 3,
            last_visit: sem_store::schema::now_secs(),
        }];
        let doc = history_page(&entries, None);
        assert_eq!(doc.links.len(), 1);
        assert_eq!(doc.links.all()[0].url.as_str(), "https://a.test/x");
        assert!(doc.plain_text().contains("3 visits"));
    }

    #[test]
    fn the_cookies_page_never_shows_values() {
        // §27: never log or display cookie values.
        let doc = cookies_page(
            Some("a.test"),
            vec![(
                "session".into(),
                "a.test".into(),
                "/".into(),
                "never".into(),
            )],
        );
        let text = doc.plain_text();
        assert!(text.contains("session"));
        assert!(!text.contains("secret-value"));
        assert!(text.contains("never reads cookies from Chrome"));
    }

    #[test]
    fn the_error_page_states_cause_and_offers_actions() {
        let doc = error_page(
            Some(&url("https://a.test/x")),
            "could not find the server a.test",
            "Check the address for a typo.",
            &default_error_actions(),
        );
        let text = doc.plain_text();
        assert!(text.contains("could not find the server"));
        assert!(text.contains("Check the address"));
        assert!(text.contains("[o]"));
        assert!(text.contains("[r]"));
        assert_eq!(doc.pattern, PagePattern::Error);
        assert_eq!(doc.status, sem_core::PageStatus::NetworkError);
    }

    #[test]
    fn the_filter_report_lists_removals_by_reason() {
        let mut doc = Document::empty(SourceKind::Html);
        doc.filter.record(
            sem_core::RemovalReason::Advertisement,
            "div.ad",
            "Buy now",
            7,
        );
        doc.filter.record(
            sem_core::RemovalReason::ConsentBanner,
            "div.gdpr",
            "We value privacy",
            17,
        );
        doc.filter.block(
            "https://tracker.test/pixel.gif",
            Some("||tracker.test^".into()),
        );

        let report = filter_report_page(&doc);
        let text = report.plain_text();
        assert!(text.contains("advertisement"));
        assert!(text.contains("cookie banner"));
        assert!(text.contains("div.ad"));
        assert!(text.contains("tracker.test"));
        assert!(text.contains("2 element(s) removed"));
    }

    #[test]
    fn an_unknown_internal_page_lists_the_real_ones() {
        let doc = unknown_page("frobnicate");
        assert!(doc.plain_text().contains("frobnicate"));
        assert!(doc.links.len() >= 6);
    }

    #[test]
    fn internal_pages_are_sanitized_like_any_other_content() {
        // A hostile page title reaching an internal listing must not smuggle escapes.
        let entries = vec![HistoryEntry {
            id: 1,
            url: "https://a.test/x".into(),
            title: "\u{1b}[31mred\u{1b}[0m".into(),
            pattern: "article".into(),
            visit_count: 1,
            last_visit: 0,
        }];
        let text = history_page(&entries, None).plain_text();
        assert!(!text.contains('\u{1b}'));
    }

    #[test]
    fn relative_time_reads_naturally() {
        let now = sem_store::schema::now_secs();
        assert_eq!(relative_time(now), "just now");
        assert_eq!(relative_time(now - 120), "2 min ago");
        assert_eq!(relative_time(now - 7_200), "2 hours ago");
        assert_eq!(relative_time(now - 90_000), "yesterday");
        assert!(relative_time(now - 400 * 86_400).starts_with("20"));
    }

    #[test]
    fn date_formatting_is_correct() {
        // 2024-03-04T00:00:00Z
        assert_eq!(format_date(1_709_510_400), "2024-03-04");
        assert_eq!(format_date(0), "1970-01-01");
    }

    #[test]
    fn byte_sizes_read_naturally() {
        assert_eq!(human_bytes(512), "512 bytes");
        assert_eq!(human_bytes(2_048), "2.0 kB");
        assert_eq!(human_bytes(5_500_000), "5.5 MB");
    }

    #[test]
    fn every_internal_page_has_a_title_and_survives_the_pipeline() {
        let pages = vec![
            home("duckduckgo"),
            history_page(&[], None),
            bookmarks_page(&[]),
            downloads_page(&[]),
            offline_page(&[]),
            settings_page(&Settings::default()),
            help_page(&sem_config::Keymap::default_validated()),
            cookies_page(None, vec![]),
        ];
        for doc in pages {
            assert!(!doc.title.is_blank(), "an internal page with no title");
            assert_eq!(doc.source, SourceKind::Internal);
            assert!(doc.node_count() > 1);
            assert!(doc.capabilities.sanitize.is_clean());
        }
    }
}
