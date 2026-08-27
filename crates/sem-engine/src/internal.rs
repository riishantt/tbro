//! Internal `sem://` pages (§7.4).
//!
//! History, bookmarks, downloads, settings, help, and errors are served from an internal
//! scheme and rendered **through the same pipeline as any web page**. This is mandatory
//! dogfooding: if the settings page cannot be built out of the forms machinery, the forms
//! machinery is not good enough.
//!
//! So `sem://settings` really is a `Document` full of `Form`s, with fields, labels, and
//! inferred intents, submitted through the same `build_request` path a login form uses.
//! Bugs in the forms code show up here first, on every launch.

use sem_config::{SettingKind, Settings};
use sem_core::{
    Cell, ChoiceOption, Document, Field, FieldKind, FieldState, Form, FormIntent,
    FormMethod, IdGen, Inference, InferenceSource, LinkIndex, LinkRef, LinkRole, Node, NodeKind,
    PagePattern, Row, SafeText, SourceKind, Span, StatusLevel, Style, SubmitButton,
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
    Error,
    Unknown(String),
}

impl InternalPage {
    /// Parse a `sem://` URL.
    #[must_use]
    pub fn from_url(url: &Url) -> Option<Self> {
        if url.scheme() != "sem" {
            return None;
        }
        // `sem://home` puts "home" in the host, `sem:home` puts it in the path.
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
            Self::Error => "error",
            Self::Unknown(_) => "unknown",
        };
        Url::parse(&format!("sem://{name}")).unwrap_or_else(|_| {
            // The literal is always valid; this branch cannot run.
            Url::parse("sem://home").expect("the sem://home literal always parses")
        })
    }

    #[must_use]
    pub const fn title(&self) -> &'static str {
        match self {
            Self::Home => "SemBrowse",
            Self::History => "History",
            Self::Bookmarks => "Bookmarks",
            Self::Downloads => "Downloads",
            Self::Offline => "Saved pages",
            Self::Settings => "Settings",
            Self::Help => "Help and keyboard reference",
            Self::Cookies => "Cookies",
            Self::FilterReport => "Filter report",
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
    links: Vec<LinkRef>,
    forms: Vec<Form>,
}

impl PageBuilder {
    #[must_use]
    pub fn new() -> Self {
        Self { ids: IdGen::new(), blocks: Vec::new(), links: Vec::new(), forms: Vec::new() }
    }

    pub fn heading(&mut self, level: u8, text: &str) -> &mut Self {
        let node = Node::new(
            self.ids.node(),
            NodeKind::Heading { level, spans: vec![Span::text(text)] },
        );
        self.blocks.push(node);
        self
    }

    pub fn para(&mut self, text: &str) -> &mut Self {
        let node = Node::new(
            self.ids.node(),
            NodeKind::Paragraph { spans: vec![Span::text(text)] },
        );
        self.blocks.push(node);
        self
    }

    pub fn spans(&mut self, spans: Vec<Span>) -> &mut Self {
        let node = Node::new(self.ids.node(), NodeKind::Paragraph { spans });
        self.blocks.push(node);
        self
    }

    pub fn status(&mut self, level: StatusLevel, text: &str) -> &mut Self {
        let node = Node::new(
            self.ids.node(),
            NodeKind::Status { level, message: SafeText::sanitize(text) },
        );
        self.blocks.push(node);
        self
    }

    pub fn divider(&mut self) -> &mut Self {
        let node = Node::new(self.ids.node(), NodeKind::Divider);
        self.blocks.push(node);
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
        self.blocks.push(node);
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
            NodeKind::Paragraph { spans: vec![Span::text(text).with_link(id)] },
        );
        self.blocks.push(node);
        self
    }

    /// A row in a numbered list, with an optional link.
    pub fn item(&mut self, index: usize, title: &str, meta: &str, url: Option<Url>) -> &mut Self {
        let mut spans = vec![Span::styled(
            SafeText::sanitize(format!("{index:>3}. ")),
            Style { code: true, ..Style::plain() },
        )];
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
                Style { italic: true, ..Style::plain() },
            ));
        }
        let node = Node::new(self.ids.node(), NodeKind::Paragraph { spans });
        self.blocks.push(node);
        self
    }

    pub fn table(&mut self, headers: &[&str], rows: Vec<Vec<String>>) -> &mut Self {
        let head = vec![Row {
            cells: headers.iter().map(|h| Cell::header(vec![Span::text(*h)])).collect(),
        }];
        let body = rows
            .into_iter()
            .map(|r| Row { cells: r.into_iter().map(|c| Cell::new(vec![Span::text(c)])).collect() })
            .collect();
        let node = Node::new(
            self.ids.node(),
            NodeKind::Table { caption: None, head, body },
        );
        self.blocks.push(node);
        self
    }

    /// Add a form and drop a `FormRef` marker where it sits in reading order.
    pub fn form(&mut self, form: Form) -> &mut Self {
        let node = Node::new(self.ids.node(), NodeKind::FormRef { form_id: form.id });
        self.blocks.push(node);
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
        let root = Node::new(
            self.ids.node(),
            NodeKind::Article { children: std::mem::take(&mut self.blocks) },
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
    b.heading(1, "SemBrowse");
    b.para("A semantic terminal browser. It reads the web for meaning, not for layout.");
    b.divider();

    // A search box, which the primary-action rule promotes into the content pane.
    let mut form = Form::new(b.ids().form(), Url::parse("sem://search").unwrap_or_else(|_| {
        Url::parse("sem://home").expect("the sem://home literal always parses")
    }));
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
    form.intent = Inference::with_confidence(FormIntent::Search, InferenceSource::ExplicitLabel, 0.99);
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
            b.para(&format!("{} page(s). Type to filter, or use :find to search page text.", entries.len()));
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
        let title = if e.title.trim().is_empty() { e.url.clone() } else { e.title.clone() };
        b.item(i + 1, &title, &meta, Url::parse(&e.url).ok());
    }

    b.build(&InternalPage::History, PagePattern::Listing)
}

/// Bookmarks (§21.2).
#[must_use]
pub fn bookmarks_page(marks: &[Bookmark]) -> Document {
    let mut b = PageBuilder::new();
    b.heading(1, "Bookmarks");
    b.para(&format!("{} bookmark(s). Press ba to add the current page.", marks.len()));
    b.divider();

    if marks.is_empty() {
        b.status(StatusLevel::Info, "No bookmarks yet. Press ba on any page to add one.");
    }
    for (i, m) in marks.iter().enumerate() {
        let meta = if m.tags.is_empty() {
            relative_time(m.added_at)
        } else {
            format!("{} · {}", m.tags.join(", "), relative_time(m.added_at))
        };
        let title = if m.title.trim().is_empty() { m.url.clone() } else { m.title.clone() };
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
        b.status(StatusLevel::Info, "Nothing downloaded yet. Press df on a focused link.");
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
        let meta = format!("{} · {} · {}", e.source_kind, human_bytes(e.bytes), relative_time(e.saved_at));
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
            Url::parse("sem://settings").unwrap_or_else(|_| {
                Url::parse("sem://home").expect("the sem://home literal always parses")
            }),
        );
        form.method = FormMethod::Post;
        form.name = Some(group.to_ascii_lowercase());
        form.label = Inference::new(group.to_string(), InferenceSource::EnclosingHeading);
        form.intent = Inference::with_confidence(
            FormIntent::Filter,
            InferenceSource::EnclosingHeading,
            0.8,
        );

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
                SettingKind::Bool => {
                    FieldState::Toggle { checked: current == "true", value: "true".into() }
                }
                SettingKind::Choice(options) => {
                    field.options = options
                        .iter()
                        .map(|o| ChoiceOption::new(*o, *o))
                        .collect();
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
            Inference::new(format!("Save {}", group.to_lowercase()), InferenceSource::ExplicitLabel),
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
                    Style { bold: true, ..Style::plain() },
                ),
                Span::text(current),
                Span::styled(
                    SafeText::sanitize(format!("  ({})", spec.key)),
                    Style { italic: true, ..Style::plain() },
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
        "SemBrowse renders what a page means rather than where its elements sat. \
         Content reads on the left; controls live on the right.",
    );

    b.heading(2, "Keyboard");
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut actions: Vec<&str> = keymap.actions();
    actions.sort_unstable();
    for action in actions {
        let keys = keymap.keys_for(action).join("  ");
        rows.push(vec![keys, action.to_string(), describe_action(action).to_string()]);
    }
    b.table(&["Keys", "Action", "What it does"], rows);

    b.heading(2, "Command mode");
    b.para("Press : for command mode. Available commands:");
    b.code(None, &sem_core::Document::empty(SourceKind::Internal).display_title().is_empty()
        .then(|| crate::command::Command::command_names().join("  "))
        .unwrap_or_else(|| crate::command::Command::command_names().join("  ")));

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
            for r in doc.filter.removals.iter().filter(|r| r.reason == reason).take(50) {
                b.spans(vec![
                    Span::styled(
                        SafeText::sanitize(format!("{}  ", r.path)),
                        Style { code: true, ..Style::plain() },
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
        "These are SemBrowse's own cookies. It never reads cookies from Chrome, Firefox, \
         or Safari, and never writes to them.",
    );
    b.divider();
    if rows.is_empty() {
        b.status(StatusLevel::Info, "No cookies stored.");
    } else {
        // Values are deliberately absent: §27 forbids logging or displaying cookie values.
        b.table(
            &["Name", "Domain", "Path", "Expires"],
            rows.into_iter().map(|(n, d, p, e)| vec![n, d, p, e]).collect(),
        );
    }
    b.build(&InternalPage::Cookies, PagePattern::Table)
}

/// The error page (§15, §17). Errors are content, not dialogs.
#[must_use]
pub fn error_page(url: Option<&Url>, reason: &str, advice: &str, actions: &[(&str, &str)]) -> Document {
    let mut b = PageBuilder::new();
    b.heading(1, "This page could not be loaded.");
    if let Some(u) = url {
        b.spans(vec![
            Span::styled(SafeText::sanitize("Address: "), Style { bold: true, ..Style::plain() }),
            Span::styled(SafeText::sanitize(u.as_str()), Style { code: true, ..Style::plain() }),
        ]);
    }
    b.divider();
    b.spans(vec![
        Span::styled(SafeText::sanitize("Reason: "), Style { bold: true, ..Style::plain() }),
        Span::text(reason),
    ]);
    b.para(advice);
    b.divider();
    b.heading(2, "Options");
    for (key, what) in actions {
        b.spans(vec![
            Span::styled(
                SafeText::sanitize(format!("[{key}]  ")),
                Style { code: true, bold: true, ..Style::plain() },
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

/// A page for a `sem://` address that does not exist.
#[must_use]
pub fn unknown_page(name: &str) -> Document {
    let mut b = PageBuilder::new();
    b.heading(1, "Unknown internal page");
    b.para(&format!("There is no internal page called “{name}”."));
    b.divider();
    b.heading(2, "Available");
    for p in ["home", "history", "bookmarks", "downloads", "offline", "settings", "help", "cookies"]
    {
        if let Ok(u) = Url::parse(&format!("sem://{p}")) {
            b.link(u, p, LinkRole::Content);
        }
    }
    b.build(&InternalPage::Unknown(name.to_string()), PagePattern::Navigation)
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
        d if d < 86_400 => format!("{} hour{} ago", d / 3_600, if d / 3_600 == 1 { "" } else { "s" }),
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
    const UNITS: &[(&str, u64)] =
        &[("GB", 1_000_000_000), ("MB", 1_000_000), ("kB", 1_000)];
    for (label, size) in UNITS {
        if bytes >= *size {
            return format!("{:.1} {label}", bytes as f64 / *size as f64);
        }
    }
    format!("{bytes} bytes")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn internal_urls_parse_in_both_forms() {
        assert_eq!(InternalPage::from_url(&url("sem://history")), Some(InternalPage::History));
        assert_eq!(InternalPage::from_url(&url("sem://settings")), Some(InternalPage::Settings));
        assert_eq!(InternalPage::from_url(&url("sem://home")), Some(InternalPage::Home));
        assert!(InternalPage::from_url(&url("https://a.test/")).is_none());
        assert!(matches!(
            InternalPage::from_url(&url("sem://nonsense")),
            Some(InternalPage::Unknown(_))
        ));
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
        assert!(!doc.forms.is_empty(), "settings must be forms, not hand-drawn text");

        let total_fields: usize = doc.forms.iter().map(Form::visible_field_count).sum();
        assert!(total_fields >= 10, "expected a field per setting, got {total_fields}");

        // Every field has a real label and a wire name, exactly like a web form.
        for form in &doc.forms {
            for field in form.visible_fields() {
                assert!(!field.label.value.is_empty());
                assert!(field.name.is_some(), "a setting with no key cannot be saved");
            }
            // And the form serializes through the same path a login form does.
            let req = form.build_request(None);
            assert!(!req.body_string().is_empty() || form.visible_field_count() == 0);
        }
    }

    #[test]
    fn settings_fields_reflect_current_values() {
        let mut s = Settings::default();
        s.theme = sem_config::Theme::Light;
        s.images = false;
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
            assert!(names.iter().any(|n| n == spec.key), "{} is missing from the page", spec.key);
        }
    }

    #[test]
    fn the_home_page_promotes_its_search_box_to_content() {
        let doc = home("duckduckgo");
        assert_eq!(doc.pattern, PagePattern::PrimaryAction);
        let form = doc.primary_form().expect("the search box must be the content");
        assert_eq!(form.intent.value, FormIntent::Search);
        assert!(form.expanded);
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
            assert!(text.contains(action), "{action} is missing from the help page");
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
            vec![("session".into(), "a.test".into(), "/".into(), "never".into())],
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
        doc.filter.record(sem_core::RemovalReason::Advertisement, "div.ad", "Buy now", 7);
        doc.filter.record(sem_core::RemovalReason::ConsentBanner, "div.gdpr", "We value privacy", 17);
        doc.filter.block("https://tracker.test/pixel.gif", Some("||tracker.test^".into()));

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
