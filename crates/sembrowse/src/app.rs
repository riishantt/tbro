//! The terminal application: event loop, async wiring, and effect handling (§25).
//!
//! ```text
//! UI thread (never blocks)
//!    ├── network task        (tokio)
//!    ├── parse task          (spawn_blocking, large stack)
//!    ├── persistence task    (spawn_blocking)
//!    └── image decode        (bounded, viewport-only)
//!         ↕ channels, no shared mutable global state
//! ```
//!
//! The loop selects over terminal events and task results, so a slow page never stops the
//! user from scrolling, switching tabs, or pressing `Esc`. Every stage — network, parse,
//! and classify — checks the same [`Cancel`] token, which is what makes `Esc` work
//! everywhere rather than only during the fetch.

use crate::host;
use anyhow::{Context, Result};
use crossterm::event::{Event, EventStream, KeyEvent};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen};
use futures_util::StreamExt;
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use sem_config::{ConfigFile, KeyOutcome, KeySequence, Keymap, Paths, Settings};
use sem_engine::{Command, Effect, Engine, Focus, LoadRequest, PromptKind};
use sem_net::{Cancel, HttpClient};
use sem_store::Store;
use sem_ui::{
    compute_frame, panes, text_width, EditAction, FrameOptions, GraphicsProtocol, ImageCache,
    LayoutCache, Palette, RenderOptions,
};
use std::io::Stdout;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// A message from a background task.
#[derive(Debug)]
enum Message {
    /// A page finished loading.
    Loaded {
        request: Box<LoadRequest>,
        parsed: Box<sem_engine::Parsed>,
    },
    /// A load failed.
    Failed {
        request: Box<LoadRequest>,
        reason: String,
        advice: String,
    },
    /// Progress for the status line.
    Progress {
        tab: sem_core::TabId,
        state: sem_engine::LoadState,
    },
    /// A download finished.
    Downloaded { path: String, bytes: u64 },
    /// Something to say in the status line.
    Note(String),
}

/// What the UI is currently collecting from the keyboard.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Mode {
    Normal,
    /// A prompt is open.
    Prompt { kind: PromptKind, prompt: String },
    /// An overlay is showing; any key dismisses it.
    Overlay { title: String, body: String },
}

/// The running application.
pub struct App {
    engine: Engine,
    client: Arc<HttpClient>,
    /// `rusqlite::Connection` is `Send` but not `Sync`, so the store is shared behind a
    /// mutex rather than an `Arc` alone. Every use is short — a single query — and every
    /// long one runs on a blocking thread, so contention is not a concern.
    store: Arc<std::sync::Mutex<Store>>,
    paths: Paths,
    config: ConfigFile,
    palette: Palette,
    cache: LayoutCache,
    images: ImageCache,
    graphics: GraphicsProtocol,
    keys: KeySequence,
    mode: Mode,
    input: sem_text::TextCursor,
    /// Cancellation for the load in flight.
    cancel: Cancel,
    tx: mpsc::UnboundedSender<Message>,
    rx: mpsc::UnboundedReceiver<Message>,
    /// When the pending key sequence should time out.
    key_deadline: Option<Instant>,
    /// Rows the content pane can show, updated every frame.
    viewport_height: usize,
    /// Set when the terminal must be redrawn.
    dirty: bool,
}

impl App {
    /// Build the application. Does no terminal work; that is [`Self::run`].
    pub fn new(
        settings: Settings,
        keymap: Keymap,
        config: ConfigFile,
        paths: Paths,
        client: HttpClient,
        store: Store,
    ) -> Result<Self> {
        let palette = Palette::resolve(settings.theme);
        let graphics = if settings.images { GraphicsProtocol::detect() } else { GraphicsProtocol::None };
        let engine = Engine::new(settings, keymap);

        // §19: refuse to start on a keymap that binds an action no command implements,
        // rather than leaving the user with a key that silently does nothing.
        let unknown = engine.unknown_actions();
        anyhow::ensure!(
            unknown.is_empty(),
            "the keymap binds {} which no command implements. \
             Fix or remove {} in your config.",
            unknown.join(", "),
            if unknown.len() == 1 { "it" } else { "them" }
        );

        let (tx, rx) = mpsc::unbounded_channel();
        Ok(Self {
            engine,
            client: Arc::new(client),
            store: Arc::new(std::sync::Mutex::new(store)),
            paths,
            config,
            palette,
            cache: LayoutCache::new(),
            // 8 MB of terminal cells is generous for images that are only ever a few
            // dozen rows tall, and it is bounded, which is what the budget requires.
            images: ImageCache::new(8 * 1024 * 1024),
            graphics,
            keys: KeySequence::new(),
            mode: Mode::Normal,
            input: sem_text::TextCursor::new(""),
            cancel: Cancel::new(),
            tx,
            rx,
            key_deadline: None,
            viewport_height: 24,
            dirty: true,
        })
    }

    /// Run until the user quits.
    pub async fn run(&mut self, initial: Option<String>) -> Result<()> {
        let mut terminal = enter_terminal()?;
        let result = self.event_loop(&mut terminal, initial).await;
        // Restore the terminal whatever happened, before reporting anything.
        let _ = leave_terminal(&mut terminal);
        result
    }

    async fn event_loop(
        &mut self,
        terminal: &mut Terminal<CrosstermBackend<Stdout>>,
        initial: Option<String>,
    ) -> Result<()> {
        // Restore the previous session, then open whatever was asked for.
        if self.engine.settings.restore_session {
            if let Some(session) = sem_engine::Session::load(&self.paths.session_file()) {
                self.engine.restore_session(&session);
            }
        }
        match initial {
            Some(target) => {
                let effect = self.engine.navigate_from_input(&target);
                self.handle_effect(effect, terminal).await?;
            }
            None if self.engine.document().is_none() => {
                let home = self.engine.settings.home_url.clone();
                let effect = self.engine.navigate_from_input(&home);
                self.handle_effect(effect, terminal).await?;
            }
            None => {}
        }

        let mut events = EventStream::new();

        loop {
            if self.dirty {
                self.draw(terminal)?;
                self.dirty = false;
            }
            if self.engine.should_quit {
                break;
            }

            // Wait for whichever happens first: a keystroke, a background result, or the
            // key-sequence timeout. The UI thread does nothing else, so it never blocks.
            let timeout = self
                .key_deadline
                .map(|d| d.saturating_duration_since(Instant::now()))
                .unwrap_or(Duration::from_secs(3600));

            tokio::select! {
                maybe_event = events.next() => {
                    match maybe_event {
                        Some(Ok(event)) => self.handle_event(event, terminal).await?,
                        Some(Err(e)) => {
                            tracing::warn!(error = %e, "terminal event error");
                        }
                        None => break,
                    }
                }
                Some(message) = self.rx.recv() => {
                    self.handle_message(message);
                }
                () = tokio::time::sleep(timeout), if self.key_deadline.is_some() => {
                    self.key_timeout();
                }
            }
        }

        self.shutdown();
        Ok(())
    }

    /// Persist what should survive the session.
    fn shutdown(&mut self) {
        if self.engine.settings.restore_session {
            let _ = self.engine.session().save(&self.paths.session_file());
        }
        // Cookies: the jar decides what is persistable, honouring the policy.
        let jar_handle = self.client.jar.clone();
        let cookies: Vec<sem_store::PersistedCookie> = match jar_handle.try_lock() {
            Ok(jar) => jar.export_persistent().iter().map(to_persisted).collect(),
            // A jar still locked by an in-flight request is not worth blocking shutdown
            // for; the cookies it holds are re-fetchable, an unresponsive quit is not.
            Err(_) => Vec::new(),
        };
        if let Ok(store) = self.store.lock() {
            let _ = store.save_cookies(&cookies);
            let _ = store.prune_history(self.engine.settings.privacy.history_retention_days);
        }
    }

    // -----------------------------------------------------------------
    // Drawing
    // -----------------------------------------------------------------

    fn draw(&mut self, terminal: &mut Terminal<CrosstermBackend<Stdout>>) -> Result<()> {
        // Take what the closure needs out of `self` first: `Terminal::draw` borrows the
        // closure for the whole call, and the layout cache needs a mutable borrow.
        let opts = FrameOptions {
            show_inputs: self.engine.show_inputs,
            show_links: self.engine.show_links,
            force_stacked: self.engine.single_pane,
            stacked_pane: self.engine.stacked_pane,
        };
        let size = terminal.size().context("could not read the terminal size")?;
        let area = ratatui::layout::Rect { x: 0, y: 0, width: size.width, height: size.height };
        let frame_layout = compute_frame(area, &self.engine.settings, &opts);

        // Lay out for the *content* pane's width, then scroll within it.
        let width = text_width(frame_layout.content, &self.engine.settings);
        let render_opts = RenderOptions {
            width,
            direction: self
                .engine
                .document()
                .map_or(sem_core::Direction::Ltr, |d| d.direction),
            bidi: self.engine.settings.bidi_reorder,
            show_all: self.engine.tab().show_all,
            max_image_rows: self.engine.settings.layout.max_image_rows,
            images: self.engine.settings.images && self.graphics.renders_pixels(),
        };

        let total_rows = if let Some(doc) = self.engine.document() {
            self.cache.layout(doc, &render_opts).len()
        } else {
            self.cache.invalidate();
            0
        };

        // Resolve the scroll anchor to a row, then clamp.
        let inner_height = frame_layout.content.height.saturating_sub(2) as usize;
        self.viewport_height = inner_height.max(1);
        let scroll = self.resolve_scroll(total_rows);

        let engine = &self.engine;
        let cache = &self.cache;
        let palette = &self.palette;
        let mode = self.mode.clone();
        let pending = self.keys.pending_display();

        terminal
            .draw(|f| {
                panes::title_bar(f, frame_layout.title_bar, engine, palette);

                if frame_layout.stacked {
                    match frame_layout.stacked_pane {
                        Focus::Inputs => panes::inputs_pane(f, frame_layout.content, engine, palette),
                        Focus::Links => panes::links_pane(f, frame_layout.content, engine, palette),
                        _ => panes::content_pane(f, frame_layout.content, engine, cache, palette, scroll),
                    }
                } else {
                    panes::content_pane(f, frame_layout.content, engine, cache, palette, scroll);
                    if let Some(area) = frame_layout.inputs {
                        panes::inputs_pane(f, area, engine, palette);
                    }
                    if let Some(area) = frame_layout.links {
                        panes::links_pane(f, area, engine, palette);
                    }
                }

                match &mode {
                    Mode::Prompt { prompt, .. } => {
                        panes::prompt_bar(
                            f,
                            frame_layout.status_bar,
                            prompt,
                            self_input_text(&self.input),
                            palette,
                        );
                    }
                    _ => panes::status_bar(
                        f,
                        frame_layout.status_bar,
                        engine,
                        palette,
                        scroll,
                        inner_height,
                        total_rows,
                        &pending,
                    ),
                }

                if engine.hint_mode {
                    panes::hint_overlay(f, area, engine, palette);
                }
                if let Mode::Overlay { title, body } = &mode {
                    panes::overlay(f, area, title, body, palette);
                }
            })
            .context("could not draw the terminal")?;

        Ok(())
    }

    /// Turn the tab's anchor or scroll line into a clamped row index.
    fn resolve_scroll(&mut self, total_rows: usize) -> usize {
        let height = self.viewport_height;
        let max_scroll = total_rows.saturating_sub(height);

        // An anchor wins: it is what survives a resize (§20).
        if let Some(anchor) = self.engine.tab().scroll_anchor {
            if let Some(row) = self.cache.row_of(anchor) {
                let clamped = row.min(max_scroll);
                self.engine.tab_mut().scroll_line = clamped;
                self.engine.tab_mut().scroll_anchor = None;
                return clamped;
            }
        }

        let scroll = self.engine.tab().scroll_line.min(max_scroll);
        self.engine.tab_mut().scroll_line = scroll;
        scroll
    }

    // -----------------------------------------------------------------
    // Events
    // -----------------------------------------------------------------

    async fn handle_event(
        &mut self,
        event: Event,
        terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    ) -> Result<()> {
        self.dirty = true;
        match event {
            Event::Key(key) => self.handle_key(key, terminal).await?,
            Event::Resize(_, _) => {
                // A resize changes every wrap, so the layout cache is void.
                self.cache.invalidate();
                self.images.clear();
            }
            Event::Paste(text) => {
                if matches!(self.mode, Mode::Prompt { .. }) {
                    self.input.insert_str(&text);
                }
            }
            _ => self.dirty = false,
        }
        Ok(())
    }

    async fn handle_key(
        &mut self,
        key: KeyEvent,
        terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    ) -> Result<()> {
        let Some(chord) = sem_ui::translate(key) else {
            self.dirty = false;
            return Ok(());
        };

        // An overlay swallows the next key, whatever it is.
        if matches!(self.mode, Mode::Overlay { .. }) {
            self.mode = Mode::Normal;
            return Ok(());
        }

        // A prompt swallows everything except Esc and Enter (§10.3).
        if let Mode::Prompt { kind, .. } = self.mode.clone() {
            match sem_ui::edit_action(chord) {
                EditAction::Submit => {
                    let text = self.input.text().to_string();
                    self.mode = Mode::Normal;
                    self.input.clear();
                    let effect = self.engine.submit_prompt(kind, text);
                    self.handle_effect(effect, terminal).await?;
                }
                EditAction::Cancel => {
                    self.mode = Mode::Normal;
                    self.input.clear();
                }
                action => {
                    sem_ui::apply_edit(&mut self.input, &action);
                }
            }
            return Ok(());
        }

        // Link-hint mode consumes digits.
        if self.engine.hint_mode {
            match sem_ui::hint_action(chord) {
                sem_ui::HintAction::Digit(d) => {
                    self.engine.hint_buffer.push(d);
                    return Ok(());
                }
                sem_ui::HintAction::Backspace => {
                    self.engine.hint_buffer.pop();
                    return Ok(());
                }
                sem_ui::HintAction::Accept => {
                    let index: usize = self.engine.hint_buffer.parse().unwrap_or(0);
                    self.engine.hint_mode = false;
                    self.engine.hint_buffer.clear();
                    if index >= 1 {
                        let links = self.engine.visible_links();
                        if let Some(link) = links.get(index - 1) {
                            let id = link.id;
                            let effect = self.engine.dispatch(Command::FollowLink(id.get()), 1);
                            self.handle_effect(effect, terminal).await?;
                        }
                    }
                    return Ok(());
                }
                sem_ui::HintAction::Cancel => {
                    self.engine.hint_mode = false;
                    self.engine.hint_buffer.clear();
                    return Ok(());
                }
                sem_ui::HintAction::Ignored => return Ok(()),
            }
        }

        // Editing a focused field: `i` entered input mode, so keys go to the field.
        if self.engine.focus == Focus::Inputs {
            if let Some(action) = self.field_shortcut(chord) {
                let effect = self.engine.dispatch(action, 1);
                self.handle_effect(effect, terminal).await?;
                return Ok(());
            }
        }

        // Normal mode: feed the key-sequence state machine.
        let outcome = self.keys.feed(&self.engine.keymap, chord);
        match outcome {
            KeyOutcome::Action(action) => {
                self.key_deadline = None;
                let count = self.keys.count();
                self.keys.reset();
                let Some(cmd) = Command::parse_action(&action) else {
                    self.engine.message = Some(format!("Unknown action: {action}"));
                    return Ok(());
                };
                let effect = self.engine.dispatch(cmd, count);
                self.handle_effect(effect, terminal).await?;
            }
            KeyOutcome::Pending(_) => {
                self.key_deadline = Some(
                    Instant::now() + Duration::from_millis(self.engine.settings.key_timeout_ms),
                );
            }
            KeyOutcome::Unbound => {
                self.key_deadline = None;
            }
        }
        Ok(())
    }

    /// Keys that act on the focused pane before the keymap sees them.
    fn field_shortcut(&mut self, chord: sem_config::KeyChord) -> Option<Command> {
        use sem_config::Key;
        match chord.key {
            Key::Char('j') | Key::Down if chord.mods.is_none() => {
                self.engine.move_selection(1);
                None
            }
            Key::Char('k') | Key::Up if chord.mods.is_none() => {
                self.engine.move_selection(-1);
                None
            }
            Key::Char('J') => {
                self.engine.move_form(1);
                None
            }
            Key::Char('K') => {
                self.engine.move_form(-1);
                None
            }
            Key::Char(' ') => {
                if let Some(id) = self.engine.focused_field_id() {
                    self.engine.toggle_field(id);
                } else {
                    self.engine.toggle_form_expanded();
                }
                None
            }
            _ => None,
        }
    }

    fn key_timeout(&mut self) {
        self.key_deadline = None;
        if let KeyOutcome::Action(action) = self.keys.timeout(&self.engine.keymap) {
            if let Some(cmd) = Command::parse_action(&action) {
                let effect = self.engine.dispatch(cmd, 1);
                // A timeout-resolved binding cannot itself need the terminal, so the
                // simple effects are enough here.
                self.handle_simple_effect(effect);
            }
        }
        self.dirty = true;
    }

    // -----------------------------------------------------------------
    // Effects
    // -----------------------------------------------------------------

    async fn handle_effect(
        &mut self,
        effect: Effect,
        terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    ) -> Result<()> {
        match effect {
            Effect::Load(request) => self.start_load(*request),
            Effect::Prompt { kind, initial } => {
                let prompt = match kind {
                    PromptKind::Open => "open: ",
                    PromptKind::Search => "search: ",
                    PromptKind::Find => "/",
                    PromptKind::Command => ":",
                    PromptKind::Field(_) => "› ",
                };
                self.input = sem_text::TextCursor::new(initial);
                self.mode = Mode::Prompt { kind, prompt: prompt.to_string() };
            }
            Effect::OpenEditor { text, suffix } => {
                // The editor owns the terminal while it runs, so hand it over and take it
                // back cleanly rather than letting two programs fight over raw mode.
                leave_terminal(terminal)?;
                let result = host::open_in_editor(&text, suffix);
                *terminal = enter_terminal()?;
                terminal.clear().ok();
                match result {
                    Ok(_) => self.engine.message = Some("Closed the editor.".into()),
                    Err(e) => self.engine.message = Some(format!("Error: {e}")),
                }
            }
            other => self.handle_simple_effect(other),
        }
        self.dirty = true;
        Ok(())
    }

    /// Effects that never need to give up the terminal.
    fn handle_simple_effect(&mut self, effect: Effect) {
        match effect {
            Effect::None => {}
            Effect::Message(m) => self.engine.message = Some(m),
            Effect::Error(e) => self.engine.message = Some(format!("Error: {e}")),
            Effect::Quit => self.engine.should_quit = true,
            Effect::OpenExternal(url) => {
                let browser = self.engine.settings.external_browser.clone();
                match host::open_external(&url, &browser) {
                    Ok(()) => self.engine.message = Some(format!("Opened {url} externally.")),
                    Err(e) => self.engine.message = Some(format!("Error: {e}")),
                }
            }
            Effect::Yank { label, text } => match host::yank(&text) {
                Ok(target) => {
                    self.engine.message = Some(format!("Copied {label} to the {target}."));
                }
                Err(e) => self.engine.message = Some(format!("Error: {e}")),
            },
            Effect::Pipe { command, text } => match host::pipe(&command, &text) {
                Ok(output) => {
                    self.mode = Mode::Overlay { title: format!(": {command}"), body: output };
                }
                Err(e) => self.engine.message = Some(format!("Error: {e}")),
            },
            Effect::SaveToPath { path, text } => match host::save_to_path(&path, &text) {
                Ok(p) => self.engine.message = Some(format!("Saved to {}.", p.display())),
                Err(e) => self.engine.message = Some(format!("Error: {e}")),
            },
            Effect::SaveOffline => self.save_offline(),
            Effect::AddBookmark => self.add_bookmark(),
            Effect::RemoveBookmark => self.remove_bookmark(),
            Effect::Download(url) => self.start_download(url),
            Effect::ClearCookies(domain) => self.clear_cookies(domain),
            Effect::ClearCache => {
                let cache = self.client.cache.clone();
                tokio::spawn(async move {
                    cache.lock().await.clear();
                });
                self.engine.message = Some("Cache cleared.".into());
            }
            Effect::SettingsChanged => {
                self.config.settings = self.engine.settings.clone();
                self.palette = Palette::resolve(self.engine.settings.theme);
                self.cache.invalidate();
                match self.config.save() {
                    Ok(()) => self.engine.message = Some("Settings saved.".into()),
                    Err(e) => self.engine.message = Some(format!("Error: {e}")),
                }
            }
            Effect::Load(_) | Effect::Prompt { .. } | Effect::OpenEditor { .. } => {
                // Handled by `handle_effect`, which owns the terminal.
            }
        }
    }

    // -----------------------------------------------------------------
    // Loading
    // -----------------------------------------------------------------

    fn start_load(&mut self, request: LoadRequest) {
        // A new load cancels the one in flight (§25).
        self.cancel.cancel();
        self.cancel = Cancel::new();

        // Internal pages are built locally and installed straight away — no round trip.
        if request.url.scheme() == "sem" {
            self.load_internal(&request);
            return;
        }

        let client = Arc::clone(&self.client);
        let store = Arc::clone(&self.store);
        let tx = self.tx.clone();
        let cancel = self.cancel.clone();
        let settings = self.engine.settings.clone();
        let tab = request.tab;

        tokio::spawn(async move {
            let progress_tx = tx.clone();
            let mut fetch = sem_net::FetchRequest::get(request.url.clone());
            fetch.cache_mode = request.cache_mode;
            fetch.referrer.clone_from(&request.referrer);
            if let Some(post) = &request.post {
                fetch.method = sem_net::Method::Post;
                fetch.body = Some(post.bytes.clone());
                fetch.content_type = Some(post.content_type.clone());
            }

            let result = client
                .fetch(fetch, &cancel, |p| {
                    let state = match p {
                        sem_net::Progress::Connecting(_) | sem_net::Progress::Redirecting { .. } => {
                            sem_engine::LoadState::Fetching
                        }
                        sem_net::Progress::Receiving { .. } => sem_engine::LoadState::Fetching,
                        sem_net::Progress::Done { .. } | sem_net::Progress::ServedFromCache => {
                            sem_engine::LoadState::Parsing
                        }
                    };
                    let _ = progress_tx.send(Message::Progress { tab, state });
                })
                .await;

            match result {
                Ok(response) => {
                    if cancel.is_cancelled() {
                        return;
                    }
                    let _ = tx.send(Message::Progress { tab, state: sem_engine::LoadState::Parsing });

                    let content_type = response.content_type().map(str::to_string);
                    let final_url = response.url.clone();
                    let status = response.status;
                    let body = response.body;

                    // Parsing runs on a thread with a large stack: the extractor is
                    // recursive, and a 2 MB `spawn_blocking` stack is not enough for a
                    // deeply nested hostile page.
                    let parsed = match parse_on_big_stack(body, final_url, content_type, settings).await {
                        Ok(p) => p,
                        Err(e) => {
                            let _ = tx.send(Message::Failed {
                                request: Box::new(request),
                                reason: "the page could not be parsed".into(),
                                advice: e.to_string(),
                            });
                            return;
                        }
                    };
                    if cancel.is_cancelled() {
                        return;
                    }

                    let mut parsed = parsed;
                    sem_engine::apply_http_status(&mut parsed.document, status);

                    // Persistence runs off the UI thread.
                    let doc_for_store = parsed.document.clone();
                    tokio::task::spawn_blocking(move || {
                        if let Ok(store) = store.lock() {
                            let _ = store.record_visit(&doc_for_store);
                        }
                    });

                    let _ = tx.send(Message::Loaded {
                        request: Box::new(request),
                        parsed: Box::new(parsed),
                    });
                }
                Err(e) => {
                    if matches!(e, sem_net::FetchError::Cancelled) {
                        return;
                    }
                    let _ = tx.send(Message::Failed {
                        request: Box::new(request),
                        reason: e.to_string(),
                        advice: e.advice().to_string(),
                    });
                }
            }
        });
    }

    /// Build and install a `sem://` page.
    fn load_internal(&mut self, request: &LoadRequest) {
        use sem_engine::InternalPage;
        let Some(page) = InternalPage::from_url(&request.url) else {
            return;
        };
        let doc = match &page {
            InternalPage::Home => sem_engine::internal::home(&self.engine.settings.search_engine),
            InternalPage::History => {
                let entries =
                    self.store.lock().ok().and_then(|s| s.history(500).ok()).unwrap_or_default();
                sem_engine::internal::history_page(&entries, None)
            }
            InternalPage::Bookmarks => {
                let marks =
                    self.store.lock().ok().and_then(|s| s.bookmarks().ok()).unwrap_or_default();
                sem_engine::internal::bookmarks_page(&marks)
            }
            InternalPage::Downloads => {
                let records =
                    self.store.lock().ok().and_then(|s| s.downloads(200).ok()).unwrap_or_default();
                sem_engine::internal::downloads_page(&records)
            }
            InternalPage::Offline => {
                let entries =
                    self.store.lock().ok().and_then(|s| s.offline_pages().ok()).unwrap_or_default();
                sem_engine::internal::offline_page(&entries)
            }
            InternalPage::Settings => sem_engine::internal::settings_page(&self.engine.settings),
            InternalPage::Help => sem_engine::internal::help_page(&self.engine.keymap),
            InternalPage::Cookies => {
                let rows = self.cookie_rows();
                let host = self.engine.tab().url.as_ref().and_then(|u| u.host_str().map(str::to_string));
                sem_engine::internal::cookies_page(host.as_deref(), rows)
            }
            InternalPage::FilterReport => match self.engine.document() {
                Some(d) => sem_engine::internal::filter_report_page(d),
                None => sem_engine::internal::unknown_page("filter-report"),
            },
            InternalPage::Error => sem_engine::internal::error_page(
                None,
                "no error to show",
                "This page appears when a load fails.",
                &sem_engine::internal::default_error_actions(),
            ),
            InternalPage::Unknown(name) => sem_engine::internal::unknown_page(name),
        };

        let mut doc = doc;
        sem_classify::classify_document(&mut doc);
        self.engine.install_document(doc);
        self.cache.invalidate();
    }

    fn cookie_rows(&self) -> Vec<(String, String, String, String)> {
        let Ok(jar) = self.client.jar.try_lock() else { return Vec::new() };
        let host = self.engine.tab().url.as_ref().and_then(url::Url::host_str);
        let cookies: Vec<&sem_net::Cookie> = match host {
            Some(h) => jar.for_host(h),
            None => jar.all().iter().collect(),
        };
        cookies
            .iter()
            .map(|c| {
                // §27: names and scopes, never values.
                let expires = c
                    .expires
                    .map(|_| "persistent".to_string())
                    .unwrap_or_else(|| "session".to_string());
                (c.name.clone(), c.domain.clone(), c.path.clone(), expires)
            })
            .collect()
    }

    fn handle_message(&mut self, message: Message) {
        self.dirty = true;
        match message {
            Message::Loaded { request, parsed } => {
                let tab = request.tab;
                self.engine.complete_load(tab, *parsed, &request);
                self.cache.invalidate();

                // A `<meta http-equiv="refresh">` is a redirect the server expressed in
                // HTML rather than in a header. Following it is what the reader expects;
                // the engine caps the hops.
                if let Some(Effect::Load(next)) = self.engine.follow_meta_refresh() {
                    self.start_load(*next);
                    return;
                }
                // Restore where the reader was on this URL, if we know (§22).
                if let Some(url) = self.engine.tab().url.clone() {
                    if request.restore_anchor.is_none() && request.fragment.is_none() {
                        let saved =
                            self.store.lock().ok().and_then(|s| s.position(url.as_str()).ok().flatten());
                        if let Some(pos) = saved {
                            self.engine.tab_mut().scroll_anchor = Some(pos.node_id);
                        }
                    }
                }
            }
            Message::Failed { request, reason, advice } => {
                self.engine.fail_load(request.tab, Some(&request.url), &reason, &advice);
                self.cache.invalidate();
            }
            Message::Progress { tab, state } => {
                if let Some(t) = self.engine.tabs.iter_mut().find(|t| t.id == tab) {
                    t.load_state = state;
                }
            }
            Message::Downloaded { path, bytes } => {
                self.engine.message =
                    Some(format!("Downloaded {} ({}).", path, sem_engine::human_bytes(bytes)));
            }
            Message::Note(note) => self.engine.message = Some(note),
        }
    }

    // -----------------------------------------------------------------
    // Persistence-backed effects
    // -----------------------------------------------------------------

    fn save_offline(&mut self) {
        let Some(doc) = self.engine.document() else {
            self.engine.message = Some("There is no page to save.".into());
            return;
        };
        let result = self.store.lock().map_err(|_| "the store is busy".to_string()).and_then(|s| {
            s.save_offline(doc).map_err(|e| e.to_string())
        });
        match result {
            Ok(entry) => {
                self.engine.message =
                    Some(format!("Saved for offline reading ({}).", sem_engine::human_bytes(entry.bytes)));
            }
            Err(e) => self.engine.message = Some(format!("Error: {e}")),
        }
    }

    fn add_bookmark(&mut self) {
        let Some(doc) = self.engine.document() else {
            self.engine.message = Some("There is no page to bookmark.".into());
            return;
        };
        let Some(url) = doc.url.clone() else {
            self.engine.message = Some("This page has no address to bookmark.".into());
            return;
        };
        let title = doc.display_title();
        let result = self
            .store
            .lock()
            .map_err(|_| "the store is busy".to_string())
            .and_then(|s| s.add_bookmark(&url, &title, &[]).map_err(|e| e.to_string()));
        match result {
            Ok(()) => self.engine.message = Some(format!("Bookmarked “{title}”.")),
            Err(e) => self.engine.message = Some(format!("Error: {e}")),
        }
    }

    fn remove_bookmark(&mut self) {
        let Some(url) = self.engine.tab().url.clone() else {
            return;
        };
        let result = self
            .store
            .lock()
            .map_err(|_| "the store is busy".to_string())
            .and_then(|s| s.remove_bookmark(url.as_str()).map_err(|e| e.to_string()));
        match result {
            Ok(true) => self.engine.message = Some("Bookmark removed.".into()),
            Ok(false) => self.engine.message = Some("This page was not bookmarked.".into()),
            Err(e) => self.engine.message = Some(format!("Error: {e}")),
        }
    }

    fn clear_cookies(&mut self, domain: Option<String>) {
        let jar = self.client.jar.clone();
        let store = Arc::clone(&self.store);
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let mut jar = jar.lock().await;
            let n = jar.clear(domain.as_deref());
            if let Ok(store) = store.lock() {
                let _ = store.clear_cookies(domain.as_deref());
            }
            let _ = tx.send(Message::Note(format!("Cleared {n} cookie(s).")));
        });
    }

    fn start_download(&mut self, url: url::Url) {
        let client = Arc::clone(&self.client);
        let store = Arc::clone(&self.store);
        let tx = self.tx.clone();
        let cancel = self.cancel.clone();
        let dir = host::download_dir(&self.paths, &self.engine.settings);
        let referrer = self.engine.tab().url.clone();

        self.engine.message = Some(format!("Downloading {url}…"));
        tokio::spawn(async move {
            match sem_net::download::download(&client, url.clone(), &dir, referrer, &cancel, |_| {}).await {
                Ok(done) => {
                    // Last line of defence (§23.5): the filename sanitizer already ran,
                    // but the file has now actually been written, and a path that escaped
                    // the download directory is worth refusing to *record* and reporting
                    // loudly rather than quietly listing as a normal download.
                    if !host::is_within(&dir, &done.path) {
                        let _ = tx.send(Message::Note(format!(
                            "Refused a download that resolved outside {}.",
                            dir.display()
                        )));
                        let _ = std::fs::remove_file(&done.path);
                        return;
                    }
                    let path = done.path.display().to_string();
                    let _ = tokio::task::spawn_blocking({
                        let store = Arc::clone(&store);
                        let done_path = done.path.clone();
                        let ct = done.content_type.clone();
                        let url = url.to_string();
                        move || {
                            if let Ok(store) = store.lock() {
                                let _ = store.record_download(&url, &done_path, done.bytes, ct.as_deref());
                            }
                        }
                    })
                    .await;
                    let _ = tx.send(Message::Downloaded { path, bytes: done.bytes });
                }
                Err(e) => {
                    let _ = tx.send(Message::Note(format!("Download failed: {e}")));
                }
            }
        });
    }
}

/// Parse on a thread with a large stack.
///
/// The HTML extractor recurses over the DOM; `spawn_blocking`'s default 2 MB stack is not
/// enough for a pathologically nested page, and a stack overflow is a crash rather than a
/// graceful failure. The extractor has its own depth guard, and this is the second layer.
async fn parse_on_big_stack(
    body: Vec<u8>,
    url: url::Url,
    content_type: Option<String>,
    settings: Settings,
) -> Result<sem_engine::Parsed> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("sembrowse-parse".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(move || {
            let parsed = sem_engine::parse_response(
                &body,
                Some(&url),
                content_type.as_deref(),
                &settings,
            );
            let _ = tx.send(parsed);
        })
        .context("could not start the parser thread")?;
    rx.await.context("the parser thread stopped unexpectedly")
}

fn to_persisted(c: &sem_net::Cookie) -> sem_store::PersistedCookie {
    sem_store::PersistedCookie {
        name: c.name.clone(),
        value: c.value.clone(),
        domain: c.domain.clone(),
        path: c.path.clone(),
        expires: c.expires.and_then(|e| {
            e.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_secs() as i64)
        }),
        secure: c.secure,
        http_only: c.http_only,
        same_site: match c.same_site {
            sem_net::SameSite::Strict => "strict".into(),
            sem_net::SameSite::Lax => "lax".into(),
            sem_net::SameSite::None => "none".into(),
        },
        host_only: c.host_only,
        created: c
            .created
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0),
    }
}

fn self_input_text(cursor: &sem_text::TextCursor) -> &str {
    cursor.text()
}

/// Take over the terminal.
fn enter_terminal() -> Result<Terminal<CrosstermBackend<Stdout>>> {
    enable_raw_mode().context("could not put the terminal into raw mode")?;
    let mut stdout = std::io::stdout();
    crossterm::execute!(stdout, EnterAlternateScreen, crossterm::cursor::Hide)
        .context("could not switch to the alternate screen")?;
    let terminal = Terminal::new(CrosstermBackend::new(stdout))
        .context("could not initialise the terminal")?;
    Ok(terminal)
}

/// Give it back. Deliberately best-effort in every step: a failure here must not stop the
/// remaining cleanup, or the user's shell is left in raw mode.
fn leave_terminal(terminal: &mut Terminal<CrosstermBackend<Stdout>>) -> Result<()> {
    let _ = disable_raw_mode();
    let _ = crossterm::execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        crossterm::cursor::Show
    );
    let _ = terminal.show_cursor();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookie_conversion_preserves_the_fields_that_matter() {
        let cookie = sem_net::Cookie {
            name: "sid".into(),
            value: "abc".into(),
            domain: "example.test".into(),
            path: "/app".into(),
            expires: Some(std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
            secure: true,
            http_only: true,
            same_site: sem_net::SameSite::Strict,
            host_only: false,
            last_access: std::time::SystemTime::now(),
            created: std::time::UNIX_EPOCH + Duration::from_secs(1_600_000_000),
        };
        let p = to_persisted(&cookie);
        assert_eq!(p.name, "sid");
        assert_eq!(p.domain, "example.test");
        assert_eq!(p.path, "/app");
        assert_eq!(p.expires, Some(1_700_000_000));
        assert!(p.secure && p.http_only && !p.host_only);
        assert_eq!(p.same_site, "strict");
        assert_eq!(p.created, 1_600_000_000);
    }

    #[test]
    fn a_session_cookie_has_no_expiry_on_disk() {
        let cookie = sem_net::Cookie {
            name: "s".into(),
            value: "v".into(),
            domain: "a.test".into(),
            path: "/".into(),
            expires: None,
            secure: false,
            http_only: false,
            same_site: sem_net::SameSite::Lax,
            host_only: true,
            last_access: std::time::SystemTime::now(),
            created: std::time::SystemTime::now(),
        };
        assert!(to_persisted(&cookie).expires.is_none());
    }

    #[tokio::test]
    async fn parsing_a_deeply_nested_page_does_not_overflow_the_stack() {
        // The §28.2 hostile fixture, through the real threading path.
        let html = format!("<body>{}deep{}</body>", "<div>".repeat(4_000), "</div>".repeat(4_000));
        let url = url::Url::parse("https://a.test/deep").unwrap();
        let parsed = parse_on_big_stack(
            html.into_bytes(),
            url,
            Some("text/html".into()),
            Settings::default(),
        )
        .await
        .expect("parsing must complete rather than crashing");
        assert!(parsed.document.capabilities.content_truncated);
    }

    #[tokio::test]
    async fn parsing_a_normal_page_works_through_the_same_path() {
        let url = url::Url::parse("https://a.test/x").unwrap();
        let parsed = parse_on_big_stack(
            b"<html><head><title>T</title></head><body><main><p>Body.</p></main></body></html>".to_vec(),
            url,
            Some("text/html".into()),
            Settings::default(),
        )
        .await
        .unwrap();
        assert_eq!(parsed.document.title.as_str(), "T");
    }

    #[test]
    fn an_app_refuses_to_start_on_an_unknown_keymap_action() {
        // §19: fail loudly rather than leaving a dead key.
        let mut raw = Keymap::defaults();
        raw.insert("X".into(), "no-such-command".into());
        let keymap = Keymap::from_raw(&raw).unwrap();

        let settings = Settings::default();
        let paths = Paths::rooted(std::env::temp_dir().join("sembrowse-app-test"));
        let config = ConfigFile::load(&paths).unwrap();
        let client = HttpClient::new(
            &settings,
            sem_net::CookieJar::new(settings.cookies),
            sem_net::HttpCache::disabled(),
            sem_net::ContentFilter::disabled(),
        )
        .unwrap();
        let store = Store::in_memory().unwrap();

        let err = match App::new(settings, keymap, config, paths, client, store) {
            Ok(_) => panic!("an unknown binding must be rejected at startup"),
            Err(e) => e,
        };
        assert!(err.to_string().contains("no-such-command"), "got {err}");
    }

    #[test]
    fn an_app_with_the_default_keymap_starts() {
        let settings = Settings::default();
        let paths = Paths::rooted(std::env::temp_dir().join("sembrowse-app-test-2"));
        let config = ConfigFile::load(&paths).unwrap();
        let client = HttpClient::new(
            &settings,
            sem_net::CookieJar::new(settings.cookies),
            sem_net::HttpCache::disabled(),
            sem_net::ContentFilter::disabled(),
        )
        .unwrap();
        let store = Store::in_memory().unwrap();
        assert!(App::new(settings, Keymap::default_validated(), config, paths, client, store).is_ok());
        // And the app's own invariant holds: no binding names a command that is missing.
    }
}
