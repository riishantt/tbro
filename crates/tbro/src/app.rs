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
use crossterm::event::{Event, EventStream, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use futures_util::StreamExt;
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use sem_config::{ConfigFile, KeyOutcome, KeySequence, Keymap, Paths, Settings};
use sem_engine::{Command, Effect, Engine, Focus, LoadRequest, PromptKind};
use sem_net::{Cancel, HttpClient};
use sem_store::Store;
use sem_ui::{
    compute_frame, panes, text_width_in, EditAction, FrameOptions, GraphicsProtocol, ImageCache,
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
    /// An image finished decoding and is ready to draw.
    ImageReady {
        key: String,
        image: Box<sem_ui::DecodedImage>,
    },
    /// A chat turn came back, or did not.
    ChatReply(Box<Result<String, sem_net::ChatError>>),
    /// Something to say in the status line.
    Note(String),
}

/// One field's value out of an `application/x-www-form-urlencoded` body.
///
/// The internal pages post through the same `build_request` path a web form uses, so
/// reading one back means decoding what that produced. Returns `None` for a field that is
/// absent or blank, because "the reader pressed Send on an empty box" and "the reader did
/// not touch this form" want the same answer: do nothing.
fn form_field(body: &str, name: &str) -> Option<String> {
    body.split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(k, _)| percent_decode(k) == name)
        .map(|(_, v)| percent_decode(v).trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Undo `application/x-www-form-urlencoded` escaping.
fn percent_decode(s: &str) -> String {
    let bytes = s.replace('+', " ").into_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or_default();
            if let Ok(b) = u8::from_str_radix(hex, 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// How often a too-long panel row advances by one column.
///
/// Slow enough to read, fast enough not to feel stuck. Any faster and a long link title
/// becomes a blur; any slower and the reader gives up before the end arrives.
const MARQUEE_STEP: Duration = Duration::from_millis(220);

/// What the last draw put where, for hit-testing a click.
#[derive(Debug, Clone, Copy)]
struct FrameGeometry {
    frame: sem_ui::Frame,
    /// First document row shown in the content pane.
    scroll: usize,
}

/// Where one on-screen image should be painted.
struct VisibleImage {
    key: String,
    area: ratatui::layout::Rect,
    /// Rows of the image that have scrolled above the content pane.
    skip_rows: u16,
}

/// What the UI is currently collecting from the keyboard.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Mode {
    Normal,
    /// A prompt is open.
    Prompt {
        kind: PromptKind,
        prompt: String,
    },
    /// An overlay is showing; any key dismisses it.
    Overlay {
        title: String,
        body: String,
    },
    /// A `<select>` is open as a list.
    ///
    /// Cycling a fifty-option country list one press at a time is not a control, it is a
    /// punishment. The picker shows the options, filters as you type, and returns the
    /// choice — the same shape as link hints, which readers already know.
    Picker(Picker),
    /// One image, filling the screen.
    ///
    /// Inline images are sized to leave room for the text around them, which is the right
    /// default for reading and the wrong one for *looking*: a dense diagram at twenty rows
    /// is legible as a shape and not as a diagram. This is the same picture with the whole
    /// frame given to it, decoded again at that size rather than scaled up from the
    /// inline copy.
    Image(ImageView),
}

/// The image the viewer is showing.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ImageView {
    /// Cache key for the full-screen decode, which is a different size and therefore a
    /// different entry from the inline one.
    key: String,
    /// Alt text, shown under the picture. Often the only description of a diagram.
    caption: String,
    /// Where it came from, so a resize can decode it again at the new size.
    src: sem_core::ResourceRef,
    cols: u16,
    rows: u16,
}

/// An open dropdown.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Picker {
    field: sem_core::FieldId,
    label: String,
    /// Every option, as `(index into the field's options, label)`.
    options: Vec<(usize, String)>,
    /// What the reader has typed to narrow the list.
    filter: String,
    /// Position within the *filtered* list.
    cursor: usize,
    /// A `<select multiple>` stays open and toggles instead of choosing.
    multiple: bool,
    /// Indices currently selected, for the multi-select case.
    chosen: Vec<usize>,
}

impl Picker {
    /// The options matching the current filter, in order.
    fn matches(&self) -> Vec<&(usize, String)> {
        if self.filter.is_empty() {
            return self.options.iter().collect();
        }
        let needle = self.filter.to_lowercase();
        self.options
            .iter()
            .filter(|(_, label)| label.to_lowercase().contains(&needle))
            .collect()
    }

    /// The option under the cursor.
    fn current(&self) -> Option<usize> {
        self.matches().get(self.cursor).map(|(i, _)| *i)
    }

    fn move_cursor(&mut self, delta: i32) {
        self.cursor = sem_engine::wrap_index(self.cursor, delta, self.matches().len());
    }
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
    /// The frame the last draw used, so a mouse event can be placed on a pane.
    last_frame: Option<FrameGeometry>,
    /// How far the selected panel row has scrolled, in columns.
    ///
    /// Reset whenever the selection moves, so a newly selected row is read from its
    /// beginning rather than from wherever the last one had got to.
    marquee: usize,
    /// Identifies what is selected, so the marquee knows when to start over.
    marquee_subject: (Focus, usize, Option<usize>),
    /// Terminal cell size in pixels, for sizing images a graphics protocol will draw.
    /// `None` until the terminal reports it, and on terminals that never do.
    cell_px: Option<(u16, u16)>,
    /// Ids handed to the graphics protocol. Monotonic, so a re-used id can never make the
    /// terminal draw a stale image in a new place.
    next_image_id: u32,
    /// True when the last frame placed at least one image, so the next one knows to clear.
    placed_images: bool,
    /// Image ids already transmitted to the terminal, so a scroll re-places rather than
    /// re-uploads. Kitty keeps the pixels; only the placement is cheap to repeat.
    transmitted: std::collections::HashSet<u32>,
    /// Set when the terminal still holds images we have stopped tracking, so the next
    /// frame tells it to free them.
    pending_forget: bool,
    /// Cache keys already requested for the page on screen. A key stays here while its
    /// fetch is in flight, so scrolling cannot queue the same image a dozen times, and
    /// stays *after* a failure, so a broken image is not retried on every frame. It is
    /// removed on success, which lets an image the cache evicted be fetched again.
    images_requested: std::collections::HashSet<String>,
    /// The site `tbro://zaps` was last built for.
    ///
    /// `:zap-remove 3` has to mean the rule the listing printed as 3, and the listing puts
    /// the current site first — but by the time the user types the command, the current
    /// page *is* the listing, and asking again would give a different order. So the
    /// question is answered once, when the page is built, and remembered.
    zap_list_host: Option<String>,
    /// The conversation on `tbro://chat`.
    ///
    /// In memory only, and deliberately so: a transcript is the most personal thing this
    /// browser ever holds, and §27 does not make an exception for it. It is not written
    /// to history, not saved offline, and gone when the process ends.
    chat: Vec<sem_net::ChatTurn>,
    chat_state: sem_engine::internal::ChatState,
    /// Cancellation for the reply in flight, separate from the one page loads use: a
    /// navigation must not silently abandon a reply, and cancelling a reply must not
    /// abandon a page.
    chat_cancel: Cancel,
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
        let graphics = if settings.images {
            GraphicsProtocol::detect()
        } else {
            GraphicsProtocol::None
        };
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
            last_frame: None,
            marquee: 0,
            marquee_subject: (Focus::Content, 0, None),
            cell_px: None,
            next_image_id: 1,
            placed_images: false,
            transmitted: std::collections::HashSet::new(),
            pending_forget: false,
            images_requested: std::collections::HashSet::new(),
            zap_list_host: None,
            chat: Vec::new(),
            chat_state: sem_engine::internal::ChatState::Idle,
            chat_cancel: Cancel::new(),
        })
    }

    /// Run until the user quits.
    pub async fn run(&mut self, initial: Option<String>) -> Result<()> {
        let mut terminal = enter_terminal(self.engine.settings.mouse)?;
        let result = self.event_loop(&mut terminal, initial).await;
        // Restore the terminal whatever happened, before reporting anything.
        leave_terminal(&mut terminal);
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

            // Wait for whichever happens first: a keystroke, a background result, the
            // key-sequence timeout, or the next step of a scrolling panel row. The UI
            // thread does nothing else, so it never blocks.
            let timeout = self.key_deadline.map_or(Duration::from_secs(3600), |d| {
                d.saturating_duration_since(Instant::now())
            });
            let marquee_due = self.marquee_running();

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
                () = tokio::time::sleep(MARQUEE_STEP), if marquee_due => {
                    self.advance_marquee();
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
        let size = terminal
            .size()
            .context("could not read the terminal size")?;
        let area = ratatui::layout::Rect {
            x: 0,
            y: 0,
            width: size.width,
            height: size.height,
        };
        let frame_layout = compute_frame(area, &self.engine.settings, &opts);

        // Cell size in pixels, for sizing images a graphics protocol will draw. Re-read
        // every frame because it changes with the terminal's font size, and an image
        // decoded for the old size would be soft or oversized.
        if self.graphics.is_pixel_exact() {
            if let Ok(ws) = crossterm::terminal::window_size() {
                let cell = (
                    ws.width.checked_div(ws.columns.max(1)).unwrap_or(0),
                    ws.height.checked_div(ws.rows.max(1)).unwrap_or(0),
                );
                let cell = (cell.0 > 0 && cell.1 > 0).then_some(cell);
                if cell != self.cell_px {
                    self.cell_px = cell;
                    self.forget_images();
                }
            }
        }

        // Lay out for the *content* pane's width, then scroll within it.
        let width = text_width_in(
            frame_layout.content,
            &self.engine.settings,
            self.engine.focus_mode,
        );
        let render_opts = RenderOptions {
            width,
            direction: self
                .engine
                .document()
                .map_or(sem_core::Direction::Ltr, |d| d.direction),
            bidi: self.engine.settings.bidi_reorder,
            show_all: self.engine.tab().show_all,
            // A picture gets the pane; only prose is held to a readable line length.
            image_width: usize::from(frame_layout.content.width.saturating_sub(2)),
            max_image_rows: self.max_image_rows(),
            images: self.can_draw_images(),
            cell_px: self.cell_px.unwrap_or(sem_ui::render::DEFAULT_CELL_PX),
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

        // §12: images are fetched and decoded only within or near the viewport, and the
        // buffers for images scrolled away from are freed.
        // The same width the layout reserved rows with, or the cache key names a size
        // nothing asked for and every image is fetched twice.
        let image_slots =
            self.request_visible_images(scroll, frame_layout.content, render_opts.image_width);

        // Where the viewer put its picture, so the graphics layer can place into it.
        let mut viewer_area: Option<ratatui::layout::Rect> = None;

        let engine = &self.engine;
        let cache = &self.cache;
        let palette = &self.palette;
        let images = &mut self.images;
        let mode = self.mode.clone();
        let marquee = self.marquee;
        let pending = self.keys.pending_display();

        terminal
            .draw(|f| {
                panes::title_bar(f, frame_layout.title_bar, engine, palette);

                if frame_layout.stacked {
                    match frame_layout.stacked_pane {
                        Focus::Inputs => {
                            panes::inputs_pane(f, frame_layout.content, engine, palette, marquee);
                        }
                        Focus::Links => {
                            panes::links_pane(f, frame_layout.content, engine, palette, marquee);
                        }
                        _ => panes::content_pane(
                            f,
                            frame_layout.content,
                            engine,
                            cache,
                            palette,
                            scroll,
                        ),
                    }
                } else {
                    panes::content_pane(f, frame_layout.content, engine, cache, palette, scroll);
                    if let Some(area) = frame_layout.inputs {
                        panes::inputs_pane(f, area, engine, palette, marquee);
                    }
                    if let Some(area) = frame_layout.links {
                        panes::links_pane(f, area, engine, palette, marquee);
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

                // The scrollbar rides the pane's own border, so it costs no reading
                // width, and appears only when there is something to scroll.
                if !frame_layout.stacked || frame_layout.stacked_pane == Focus::Content {
                    panes::scrollbar(
                        f,
                        frame_layout.content,
                        palette,
                        scroll,
                        inner_height,
                        total_rows,
                    );
                }

                // Images paint over the rows the layout reserved for them, once the
                // content pane has drawn the alt text that stands in until they arrive.
                let content_visible =
                    !frame_layout.stacked || frame_layout.stacked_pane == Focus::Content;
                if content_visible {
                    for slot in &image_slots {
                        let Some(decoded) = images.get(&slot.key) else {
                            continue;
                        };
                        match decoded {
                            sem_ui::DecodedImage::Cells(cells) => {
                                sem_ui::draw_image::draw_from(
                                    f.buffer_mut(),
                                    slot.area,
                                    cells,
                                    palette,
                                    slot.skip_rows,
                                );
                            }
                            // A pixel protocol paints after the frame is flushed, outside
                            // this buffer. Clearing the cells first stops the alt text
                            // showing through around the image's edges.
                            sem_ui::DecodedImage::Pixels(_) => {
                                sem_ui::draw_image::clear(f.buffer_mut(), slot.area);
                            }
                        }
                    }
                }

                if engine.hint_mode {
                    panes::hint_overlay(f, area, engine, palette);
                }
                if let Mode::Overlay { title, body } = &mode {
                    panes::overlay(f, area, title, body, palette);
                }
                if let Mode::Image(view) = &mode {
                    let ready = images.get(&view.key).is_some();
                    let status = if ready {
                        "Esc or click to close"
                    } else {
                        "Decoding…"
                    };
                    let inner = panes::image_viewer(f, area, &view.caption, status, palette);
                    // Half-blocks paint into this buffer; a pixel protocol paints after
                    // the flush, and only needs the ground cleared under it.
                    if let Some(sem_ui::DecodedImage::Cells(cells)) = images.get(&view.key) {
                        sem_ui::draw_image::draw(f.buffer_mut(), inner, cells, palette);
                    }
                    viewer_area = Some(inner);
                }
                if let Mode::Picker(picker) = &mode {
                    let matches = picker.matches();
                    let rows: Vec<panes::PickerRow<'_>> = matches
                        .iter()
                        .enumerate()
                        .map(|(i, (index, label))| panes::PickerRow {
                            label,
                            current: i == picker.cursor,
                            chosen: picker.chosen.contains(index),
                        })
                        .collect();
                    let title = if picker.filter.is_empty() {
                        picker.label.clone()
                    } else {
                        format!("{} — {}", picker.label, picker.filter)
                    };
                    let hint = if picker.multiple {
                        "Type to filter · Space toggles · Enter closes · Esc cancels"
                    } else {
                        "Type to filter · ↑↓ to move · Enter chooses · Esc cancels"
                    };
                    panes::picker_overlay(f, area, &title, hint, &rows, picker.cursor, palette);
                }
            })
            .context("could not draw the terminal")?;

        // The viewer owns the screen, so it owns the graphics layer too: placing the
        // inline images as well would paint them over the top of it.
        let slots = match (&self.mode, viewer_area) {
            (Mode::Image(view), Some(area)) => vec![VisibleImage {
                key: view.key.clone(),
                area,
                skip_rows: 0,
            }],
            _ => image_slots,
        };
        self.place_images(terminal, &slots)?;

        self.last_frame = Some(FrameGeometry {
            frame: frame_layout,
            scroll,
        });
        Ok(())
    }

    /// Draw pixel-protocol images over the frame that was just flushed.
    ///
    /// These escapes go straight to the terminal, outside the buffer `ratatui` diffs, so
    /// nothing else knows those cells are covered. Every frame that placed an image must
    /// therefore clear the placements before the next one, or a scrolled-away picture
    /// stays on screen — which is the whole reason this is not simply drawn in the closure
    /// above with everything else.
    fn place_images(
        &mut self,
        terminal: &mut Terminal<CrosstermBackend<Stdout>>,
        slots: &[VisibleImage],
    ) -> Result<()> {
        use std::fmt::Write as _;
        use std::io::Write as _;

        if !self.graphics.is_pixel_exact() {
            return Ok(());
        }
        let visible: Vec<(&VisibleImage, sem_ui::GraphicsImage)> = slots
            .iter()
            .filter_map(|slot| {
                self.images
                    .get(&slot.key)
                    .and_then(sem_ui::DecodedImage::pixels)
                    .map(|image| (slot, image.clone()))
            })
            .collect();

        if visible.is_empty() && !self.placed_images {
            return Ok(());
        }

        let mut out = String::new();
        if self.graphics == GraphicsProtocol::Kitty {
            if std::mem::take(&mut self.pending_forget) {
                // Free the pixels too, not just the placements: a resize or a new page
                // means none of them will be placed again.
                out.push_str("\x1b_Ga=d,d=A,q=2\x1b\\");
                self.placed_images = false;
            } else if self.placed_images {
                out.push_str(&sem_ui::graphics::kitty_clear());
            }
        }
        let cell_h = self.cell_px.map_or(16, |c| c.1);
        let mut placed = false;
        for (slot, image) in &visible {
            // Centred in the pane, the way a half-block image is: the cell box is the
            // image's own shape now, so a portrait picture leaves room either side.
            let x = slot
                .area
                .x
                .saturating_add(slot.area.width.saturating_sub(image.cols) / 2);
            let escape = match self.graphics {
                GraphicsProtocol::Kitty => {
                    // Kitty can address a source rectangle, so an image whose top has
                    // scrolled above the pane is clipped rather than dropped.
                    sem_ui::graphics::kitty_place_clipped(
                        image,
                        slot.skip_rows,
                        slot.area.height,
                        cell_h,
                    )
                }
                // iTerm2 has no source rectangle, and re-encoding a cropped PNG on every
                // frame of a scroll is not a trade worth making. It is placed while it
                // fits whole; the alt text stands in for the rest.
                GraphicsProtocol::ITerm2
                    if slot.skip_rows == 0 && slot.area.height >= image.rows =>
                {
                    Some(sem_ui::graphics::iterm2_place(
                        image, image.cols, image.rows,
                    ))
                }
                _ => None,
            };
            let Some(escape) = escape else {
                continue;
            };
            if self.graphics == GraphicsProtocol::Kitty && self.transmitted.insert(image.id) {
                // Terminal coordinates are 1-based.
                let _ = write!(out, "\x1b[{};{}H", slot.area.y + 1, x + 1);
                out.push_str(&sem_ui::graphics::kitty_transmit(image));
            }
            let _ = write!(out, "\x1b[{};{}H", slot.area.y + 1, x + 1);
            out.push_str(&escape);
            placed = true;
        }
        self.placed_images = placed;

        if !out.is_empty() {
            let backend = terminal.backend_mut();
            backend
                .write_all(out.as_bytes())
                .context("could not write the image to the terminal")?;
            backend.flush().context("could not flush the image")?;
        }
        Ok(())
    }

    /// Whether a panel row is currently scrolling, and so needs a repaint on a timer.
    ///
    /// Only while a panel has focus: nothing else on screen moves by itself, and a
    /// browser that repaints in the background for no reason is a browser that spins a
    /// laptop fan while the reader is reading.
    fn marquee_running(&self) -> bool {
        matches!(self.engine.focus, Focus::Inputs | Focus::Links)
    }

    /// Advance the scrolling row, restarting when the selection moves.
    fn advance_marquee(&mut self) {
        let subject = (
            self.engine.focus,
            match self.engine.focus {
                Focus::Links => self.engine.selected_link,
                _ => self.engine.selected_form,
            },
            match self.engine.focus {
                Focus::Links => None,
                _ => self.engine.selected_field,
            },
        );
        if subject == self.marquee_subject {
            self.marquee = self.marquee.wrapping_add(1);
        } else {
            // A newly selected row is read from its beginning, not from wherever the last
            // one had scrolled to.
            self.marquee_subject = subject;
            self.marquee = 0;
        }
        self.dirty = true;
    }

    // -----------------------------------------------------------------
    // The full-screen image viewer
    // -----------------------------------------------------------------

    /// Open the image covering a document row, if there is one.
    ///
    /// Returns whether anything opened, so a click that missed can fall through to
    /// whatever else is under it.
    fn open_image_at(&mut self, row: usize, area: ratatui::layout::Rect) -> bool {
        let Some((_, slot)) = self.cache.image_at(row) else {
            return false;
        };
        let Some(doc) = self.engine.document() else {
            return false;
        };
        let Some(node) = doc.root.find(slot.node) else {
            return false;
        };
        let sem_core::NodeKind::Image {
            src, alt, caption, ..
        } = &node.kind
        else {
            return false;
        };
        // A caption says more than alt text when there is one; alt text is the fallback.
        let text = caption
            .as_ref()
            .filter(|c| !c.is_blank())
            .or(Some(alt))
            .filter(|t| !t.is_blank())
            .map(ToString::to_string)
            .unwrap_or_default();

        let (cols, rows) = Self::viewer_box(area);
        let src = src.clone();
        let key = sem_ui::images::cache_key(&src, cols, rows);
        self.request_image(&key, &src, cols, rows);
        self.mode = Mode::Image(ImageView {
            key,
            caption: text,
            src,
            cols,
            rows,
        });
        self.dirty = true;
        true
    }

    /// The cell box the viewer draws into: the frame, less its border and caption line.
    fn viewer_box(area: ratatui::layout::Rect) -> (u16, u16) {
        (
            area.width.saturating_sub(2).max(1),
            area.height.saturating_sub(3).max(1),
        )
    }

    /// Open the first image on screen, for readers who are not using a mouse.
    fn open_first_visible_image(&mut self, area: ratatui::layout::Rect) {
        let scroll = self.last_frame.map_or(0, |g| g.scroll);
        let found = self
            .cache
            .visible_images(scroll, self.viewport_height)
            .first()
            .map(|(top, _)| *top);
        let opened = found.is_some_and(|top| self.open_image_at(top, area));
        if !opened {
            self.engine.message = Some("No image is on screen.".into());
        }
    }

    /// Ask for one image, unless it is already here or already asked for.
    ///
    /// Split out of `request_visible_images` so the viewer can want a size of its own
    /// without the scroll-driven bookkeeping that belongs to inline images.
    fn request_image(&mut self, key: &str, src: &sem_core::ResourceRef, cols: u16, rows: u16) {
        if self.images.get(key).is_some() || self.images_requested.contains(key) {
            return;
        }
        self.images_requested.insert(key.to_string());
        let id = self.next_image_id;
        self.next_image_id = self.next_image_id.wrapping_add(1).max(1);
        self.spawn_image_fetch(key.to_string(), src.clone(), cols, rows, id);
    }

    /// The tallest one image may be, in rows.
    ///
    /// The setting is the reader's ceiling, but a ceiling in absolute rows means something
    /// different on a 24-row terminal than on a 60-row one. §12 says an image may not take
    /// the screen; sixty per cent of the viewport is what that means here, and on a tall
    /// terminal the reader's own setting is what binds instead.
    fn max_image_rows(&self) -> u16 {
        let viewport = u16::try_from(self.viewport_height).unwrap_or(u16::MAX);
        let share = (viewport.saturating_mul(6) / 10).max(4);
        self.engine.settings.layout.max_image_rows.min(share)
    }

    /// Whether this terminal can show a picture at all.
    ///
    /// Monochrome is part of the question: a half-block image with no colour is a solid
    /// rectangle, so under `NO_COLOR` the layout should not reserve rows for one — the alt
    /// text is the better rendering, and it is what §12 asks for when graphics are absent.
    fn can_draw_images(&self) -> bool {
        self.engine.settings.images && self.graphics.renders_pixels() && !self.palette.monochrome
    }

    /// Drop every decoded image and every record of having asked for one.
    fn forget_images(&mut self) {
        self.images.clear();
        self.images_requested.clear();
        // The terminal is holding pixels for ids we will never place again.
        self.transmitted.clear();
        self.pending_forget = true;
    }

    /// Ask for the images near the viewport, and free the ones that are not.
    ///
    /// Returns where each visible image should be drawn, so the draw closure can paint
    /// whichever have already arrived.
    fn request_visible_images(
        &mut self,
        scroll: usize,
        pane: ratatui::layout::Rect,
        width: usize,
    ) -> Vec<VisibleImage> {
        if !self.can_draw_images() {
            return Vec::new();
        }
        let inner = ratatui::layout::Rect {
            x: pane.x.saturating_add(1),
            y: pane.y.saturating_add(1),
            width: pane.width.saturating_sub(2),
            height: pane.height.saturating_sub(2),
        };
        if inner.width == 0 || inner.height == 0 {
            return Vec::new();
        }

        let height = self.viewport_height;
        // Overscan by half a screen, so an image is usually decoded before it is reached.
        let overscan = height / 2;
        let start = scroll.saturating_sub(overscan);
        let window = height + overscan * 2;
        let cols = u16::try_from(width)
            .unwrap_or(u16::MAX)
            .max(1)
            .min(inner.width);

        let slots = self.cache.visible_images(start, window);
        let Some(doc) = self.engine.document() else {
            return Vec::new();
        };

        let mut visible = Vec::new();
        let mut wanted: Vec<String> = Vec::new();
        let mut to_fetch: Vec<(String, sem_core::ResourceRef, u16)> = Vec::new();

        for (top, slot) in slots {
            let Some(node) = doc.root.find(slot.node) else {
                continue;
            };
            let sem_core::NodeKind::Image { src, .. } = &node.kind else {
                continue;
            };
            let key = sem_ui::images::cache_key(src, cols, slot.rows);
            wanted.push(key.clone());

            // An image can start above the viewport and still have rows in it.
            if let Some((area, skip_rows)) =
                sem_ui::draw_image::slot_geometry(top, slot.rows, scroll, inner)
            {
                visible.push(VisibleImage {
                    key: key.clone(),
                    area,
                    skip_rows,
                });
            }

            if !self.images_requested.contains(&key) {
                to_fetch.push((key, src.clone(), slot.rows));
            }
        }

        // The viewer's copy is decoded at a size no inline slot asked for, so it is not in
        // `wanted` and the sweep below would free it on the very next frame — which showed
        // as a viewer stuck on "Decoding…" forever.
        if let Mode::Image(view) = &self.mode {
            wanted.push(view.key.clone());
        }

        // §12 and §23: buffers are freed on scroll-away. The cache is bounded anyway, but
        // relying on eviction alone would keep a screenful of stale images resident.
        self.images.retain_keys(&wanted);

        for (key, src, rows) in to_fetch {
            if self.images.get(&key).is_some() {
                continue;
            }
            self.images_requested.insert(key.clone());
            let id = self.next_image_id;
            self.next_image_id = self.next_image_id.wrapping_add(1).max(1);
            self.spawn_image_fetch(key, src, cols, rows, id);
        }
        visible
    }

    /// Fetch and decode one image, off the UI thread.
    ///
    /// Failure is silent by design: the alt text is already on screen and says what the
    /// image was, and a page of blocked tracking pixels must not fill the status line.
    fn spawn_image_fetch(
        &self,
        key: String,
        src: sem_core::ResourceRef,
        cols: u16,
        rows: u16,
        id: u32,
    ) {
        let pixel_exact = self.graphics.is_pixel_exact();
        // A terminal that reports no pixel size still gets a usable image: the decoder
        // falls back to a conservative cell size rather than refusing.
        let cell_px = self.cell_px.unwrap_or((8, 16));
        let client = Arc::clone(&self.client);
        let tx = self.tx.clone();
        let cancel = self.cancel.clone();
        let referrer = self.engine.tab().url.clone();
        let max_pixels = self.engine.settings.limits.max_image_pixels;

        tokio::spawn(async move {
            let bytes = match src {
                sem_core::ResourceRef::Inline { bytes, .. } => bytes,
                sem_core::ResourceRef::Remote(url) => {
                    let mut request = sem_net::FetchRequest::get(url);
                    // A subresource, not a navigation: this is what makes the content
                    // filter and the `SameSite` rules treat it as third-party (§23.2).
                    request.top_level = false;
                    request.resource = sem_net::ResourceType::Image;
                    request.referrer = referrer;
                    match client.fetch(request, &cancel, |_| {}).await {
                        Ok(response) if response.is_success() => response.body,
                        _ => return,
                    }
                }
                // A stored or unavailable image has no bytes to fetch.
                _ => return,
            };

            // Decoding is CPU work and would otherwise block an async worker for as long
            // as it takes a large JPEG to come apart.
            let decoded = tokio::task::spawn_blocking(move || {
                if pixel_exact {
                    sem_ui::images::decode_for_graphics(&bytes, cols, rows, cell_px, max_pixels, id)
                        .map(sem_ui::DecodedImage::Pixels)
                } else {
                    sem_ui::images::decode_to_cells(&bytes, cols, rows, max_pixels)
                        .map(sem_ui::DecodedImage::Cells)
                }
            })
            .await;

            if let Ok(Ok(image)) = decoded {
                let _ = tx.send(Message::ImageReady {
                    key,
                    image: Box::new(image),
                });
            }
        });
    }

    /// Turn the tab's anchor or scroll line into a clamped row index.
    /// Scroll to the picker's selection, but only when it has left the viewport.
    ///
    /// Anchoring on every move would jerk the page to the top on each keypress, which
    /// makes picking among visible blocks unusable; doing nothing would let the selection
    /// walk off screen. So: move only when there is something to move to.
    fn ensure_zap_visible(&mut self) {
        let Some(pick) = self.engine.zap else { return };
        let Some(row) = self.cache.row_of(pick.node) else {
            return;
        };
        let top = self.engine.tab().scroll_line;
        let height = self.viewport_height.max(1);
        if row < top || row >= top + height {
            // A little context above the selection reads better than pinning it to the
            // very first row.
            self.engine.tab_mut().scroll_line = row.saturating_sub(height / 4);
        }
    }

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
                // A resize changes every wrap, so the layout cache is void — and every
                // image was decoded for the old width.
                self.cache.invalidate();
                self.forget_images();
            }
            Event::Mouse(mouse) => self.handle_mouse(mouse, terminal).await?,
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

        // So does the image viewer — but scrolling the page underneath a picture that
        // fills the screen is the one thing that would be worse than doing nothing.
        if matches!(self.mode, Mode::Image(_)) {
            self.mode = Mode::Normal;
            return Ok(());
        }

        // An open dropdown owns the keyboard until it closes.
        if let Mode::Picker(picker) = self.mode.clone() {
            self.mode = match self.picker_key(picker, chord) {
                Some(open) => Mode::Picker(open),
                None => Mode::Normal,
            };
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

        // The element picker owns the keyboard while it is open: `j` and `k` move the
        // selection, and letting them fall through would scroll the page out from under
        // whatever the user is aiming at.
        if self.engine.zap.is_some() {
            let effect = self.engine.zap_key(sem_ui::zap_action(chord));
            self.ensure_zap_visible();
            self.handle_effect(effect, terminal).await?;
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

        // Keys a focused side panel owns. They must be consumed here: `j`, `k`, and the
        // arrows are also bound to scrolling, so falling through would move the selection
        // *and* scroll the page underneath it.
        if matches!(self.engine.focus, Focus::Inputs | Focus::Links) && self.pane_shortcut(chord) {
            return Ok(());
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

    // -----------------------------------------------------------------
    // Mouse (§19)
    // -----------------------------------------------------------------

    /// Handle a mouse event against the layout the last frame used.
    ///
    /// Everything the mouse does here has a keyboard equivalent, and the keyboard remains
    /// the primary interface — this is a convenience, not a second UI. Which is also why
    /// it is placed entirely from `last_frame`: there is no separate hit-test model to
    /// drift out of step with what was drawn.
    async fn handle_mouse(
        &mut self,
        mouse: MouseEvent,
        terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    ) -> Result<()> {
        let Some(geometry) = self.last_frame else {
            self.dirty = false;
            return Ok(());
        };
        // The viewer owns the screen; a click anywhere closes it, the way clicking a
        // lightbox does.
        if matches!(self.mode, Mode::Image(_)) {
            if matches!(mouse.kind, MouseEventKind::Down(_)) {
                self.mode = Mode::Normal;
                return Ok(());
            }
            self.dirty = false;
            return Ok(());
        }

        // An open overlay owns the screen; a stray click should dismiss it, not act on a
        // pane it is covering.
        if matches!(self.mode, Mode::Overlay { .. }) || self.engine.hint_mode {
            if matches!(mouse.kind, MouseEventKind::Down(_)) {
                self.mode = Mode::Normal;
                self.engine.hint_mode = false;
                self.engine.hint_buffer.clear();
                return Ok(());
            }
            self.dirty = false;
            return Ok(());
        }

        let point = (mouse.column, mouse.row);
        match mouse.kind {
            MouseEventKind::ScrollDown => {
                self.scroll_at(point, &geometry, 3);
            }
            MouseEventKind::ScrollUp => {
                self.scroll_at(point, &geometry, -3);
            }
            MouseEventKind::Down(MouseButton::Left) => {
                self.click(point, &geometry, terminal).await?;
            }
            _ => self.dirty = false,
        }
        Ok(())
    }

    /// Which pane a point falls in, if any.
    fn pane_at(point: (u16, u16), geometry: &FrameGeometry) -> Option<Focus> {
        let (x, y) = point;
        let inside = |r: ratatui::layout::Rect| {
            x >= r.x
                && x < r.x.saturating_add(r.width)
                && y >= r.y
                && y < r.y.saturating_add(r.height)
        };
        let frame = &geometry.frame;
        if inside(frame.content) {
            // In stacked mode the content rect is whichever pane is showing.
            return Some(if frame.stacked {
                frame.stacked_pane
            } else {
                Focus::Content
            });
        }
        if frame.inputs.is_some_and(inside) {
            return Some(Focus::Inputs);
        }
        if frame.links.is_some_and(inside) {
            return Some(Focus::Links);
        }
        None
    }

    /// The row inside a pane's border that a point falls on.
    fn row_in(point: (u16, u16), pane: ratatui::layout::Rect) -> Option<usize> {
        let (_, y) = point;
        let top = pane.y.saturating_add(1);
        let bottom = pane.y.saturating_add(pane.height).saturating_sub(1);
        (y >= top && y < bottom).then(|| (y - top) as usize)
    }

    /// Scroll whichever pane the pointer is over.
    fn scroll_at(&mut self, point: (u16, u16), geometry: &FrameGeometry, lines: i32) {
        let pane = Self::pane_at(point, geometry);
        if let Some(pane @ (Focus::Links | Focus::Inputs)) = pane {
            // A list scrolls by moving its selection, which is what keeps the highlighted
            // row and the visible rows from drifting apart.
            let previous = self.engine.focus;
            self.engine.focus = pane;
            self.engine.move_selection(lines.signum());
            self.engine.focus = previous;
            return;
        }
        let command = if lines > 0 {
            Command::ScrollDown
        } else {
            Command::ScrollUp
        };
        let effect = self.engine.dispatch(command, lines.unsigned_abs());
        self.handle_simple_effect(effect);
    }

    /// Act on a left click.
    async fn click(
        &mut self,
        point: (u16, u16),
        geometry: &FrameGeometry,
        terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    ) -> Result<()> {
        let Some(pane) = Self::pane_at(point, geometry) else {
            self.dirty = false;
            return Ok(());
        };
        self.engine.focus = pane;
        let frame = &geometry.frame;

        match pane {
            Focus::Content => {
                let Some(row) = Self::row_in(point, frame.content) else {
                    return Ok(());
                };
                // A picture is worth clicking on before a link is: an image's rows hold
                // its alt text underneath, and following that text's link instead of
                // opening the picture is not what anyone meant by clicking it.
                let full = terminal
                    .size()
                    .map_or(frame.content, |s| ratatui::layout::Rect {
                        x: 0,
                        y: 0,
                        width: s.width,
                        height: s.height,
                    });
                if self.open_image_at(geometry.scroll + row, full) {
                    return Ok(());
                }
                // The text starts one column in from the border.
                let column = usize::from(point.0.saturating_sub(frame.content.x + 1));
                if let Some(link) = self.cache.link_at(geometry.scroll + row, column) {
                    let effect = self.engine.dispatch(Command::FollowLink(link.get()), 1);
                    self.handle_effect(effect, terminal).await?;
                }
            }
            Focus::Links => {
                let Some(area) = frame.links.or(Some(frame.content)) else {
                    return Ok(());
                };
                let Some(row) = Self::row_in(point, area) else {
                    return Ok(());
                };
                // Clicking a link follows it, the way a click on a link anywhere does.
                if row < self.engine.visible_links().len() {
                    self.engine.selected_link = row;
                    let effect = self.engine.dispatch(Command::Activate, 1);
                    self.handle_effect(effect, terminal).await?;
                }
            }
            Focus::Inputs => {
                let Some(area) = frame.inputs.or(Some(frame.content)) else {
                    return Ok(());
                };
                let Some(row) = Self::row_in(point, area) else {
                    return Ok(());
                };
                if let Some(target) = self.input_row_at(row) {
                    self.engine.select_input_row(target);
                    self.activate_input_row();
                }
            }
            // The command line and status bar are not click targets.
            Focus::Command | Focus::Status => self.dirty = true,
        }
        Ok(())
    }

    /// Map a screen row of the inputs pane back to an index in [`Engine::input_rows`].
    ///
    /// The pane draws more rows than it has entries — a field can wrap onto two lines, and
    /// each group ends with a submit button and a blank — so the mapping is counted the
    /// same way the pane paints it rather than assumed to be one-to-one.
    fn input_row_at(&self, screen_row: usize) -> Option<usize> {
        let doc = self.engine.document()?;
        let mut drawn = 0usize;
        let mut index = 0usize;
        for form in &doc.forms {
            if form.placement == sem_core::InputPlacement::PrimaryContent {
                continue;
            }
            if drawn == screen_row {
                return Some(index);
            }
            drawn += 1;
            index += 1;
            if !form.expanded {
                continue;
            }
            for _ in form.visible_fields() {
                if drawn == screen_row {
                    return Some(index);
                }
                drawn += 1;
                index += 1;
            }
            // Submit buttons and the trailing blank are drawn but are not selectable.
            drawn += form.submits.iter().filter(|b| !b.label.is_blank()).count() + 1;
        }
        None
    }

    /// Open the picker for a choice field. Returns false when the field is not one.
    fn open_picker(&mut self, id: sem_core::FieldId) -> bool {
        let Some(doc) = self.engine.document() else {
            return false;
        };
        let Some(field) = doc.forms.iter().find_map(|f| f.field(id)) else {
            return false;
        };
        if !matches!(field.state, sem_core::FieldState::Choice { .. }) || field.options.is_empty() {
            return false;
        }
        // A two-option select is faster to toggle than to pick from, and that is most
        // yes/no selects on the web.
        if field.options.len() <= 2 && !field.multiple {
            return false;
        }

        let chosen = match &field.state {
            sem_core::FieldState::Choice { selected } => selected.clone(),
            _ => Vec::new(),
        };
        let options: Vec<(usize, String)> = field
            .options
            .iter()
            .enumerate()
            .filter(|(_, o)| !o.disabled)
            .map(|(i, o)| (i, o.label.to_string()))
            .collect();
        let cursor = chosen
            .first()
            .and_then(|sel| options.iter().position(|(i, _)| i == sel))
            .unwrap_or(0);

        self.mode = Mode::Picker(Picker {
            field: id,
            label: field.display_label(),
            options,
            filter: String::new(),
            cursor,
            multiple: field.multiple,
            chosen,
        });
        true
    }

    /// Drive an open picker. Returns false when the picker should close.
    fn picker_key(&mut self, mut picker: Picker, chord: sem_config::KeyChord) -> Option<Picker> {
        use sem_config::Key;
        match chord.key {
            Key::Esc => None,
            Key::Down => {
                picker.move_cursor(1);
                Some(picker)
            }
            Key::Up => {
                picker.move_cursor(-1);
                Some(picker)
            }
            // `j`/`k` navigate only while the filter is empty; once the reader is typing,
            // a `j` is a `j`.
            Key::Char('j') if picker.filter.is_empty() => {
                picker.move_cursor(1);
                Some(picker)
            }
            Key::Char('k') if picker.filter.is_empty() => {
                picker.move_cursor(-1);
                Some(picker)
            }
            Key::Backspace => {
                picker.filter.pop();
                picker.cursor = 0;
                Some(picker)
            }
            Key::Char(' ') if picker.multiple => {
                if let Some(index) = picker.current() {
                    if let Some(pos) = picker.chosen.iter().position(|x| *x == index) {
                        picker.chosen.remove(pos);
                    } else {
                        picker.chosen.push(index);
                    }
                    let chosen = picker.chosen.clone();
                    self.engine.set_field_selection(picker.field, chosen);
                }
                Some(picker)
            }
            Key::Enter => {
                if let Some(index) = picker.current() {
                    let chosen = if picker.multiple {
                        picker.chosen.clone()
                    } else {
                        vec![index]
                    };
                    self.engine.set_field_selection(picker.field, chosen);
                }
                None
            }
            Key::Char(c) if chord.mods.is_typing() => {
                picker.filter.push(c);
                picker.cursor = 0;
                Some(picker)
            }
            _ => Some(picker),
        }
    }

    /// Handle a key that a focused side panel owns. Returns whether it was consumed.
    ///
    /// Both panels are lists, and in a list the arrows move the selection. Without this,
    /// `j`, `k`, and the arrows fall through to the keymap — where they are bound to
    /// scrolling — so focusing the links panel and pressing Down scrolled the article
    /// behind it and left the selection where it was. There was no key at all that moved
    /// the link selection, which made keyboard link navigation impossible except through
    /// hint mode.
    fn pane_shortcut(&mut self, chord: sem_config::KeyChord) -> bool {
        use sem_config::Key;
        let inputs = self.engine.focus == Focus::Inputs;
        match chord.key {
            Key::Char('j') | Key::Down if chord.mods.is_none() => {
                self.engine.move_selection(1);
                true
            }
            Key::Char('k') | Key::Up if chord.mods.is_none() => {
                self.engine.move_selection(-1);
                true
            }
            // Jump a whole group at a time. Only the inputs panel has groups.
            Key::Char('J') if inputs => {
                self.engine.move_form(1);
                true
            }
            Key::Char('K') if inputs => {
                self.engine.move_form(-1);
                true
            }
            Key::Char(' ') if inputs => {
                self.activate_input_row();
                true
            }
            _ => false,
        }
    }

    /// Act on the selected row of the inputs panel.
    ///
    /// A header expands or collapses its group; a choice field opens the picker; anything
    /// else toggles or cycles in place.
    fn activate_input_row(&mut self) {
        if self.engine.selected_field.is_none() {
            self.engine.toggle_form_expanded();
            return;
        }
        let Some(id) = self.engine.focused_field_id() else {
            return;
        };
        if self.open_picker(id) {
            return;
        }
        self.engine.toggle_field(id);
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

    #[allow(
        // Kept `async` so every effect call site reads the same, and so an effect that
        // needs to await later does not change the shape of the loop.
        clippy::unused_async
    )]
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
                self.mode = Mode::Prompt {
                    kind,
                    prompt: prompt.to_string(),
                };
            }
            Effect::OpenEditor { text, suffix } => {
                // The editor owns the terminal while it runs, so hand it over and take it
                // back cleanly rather than letting two programs fight over raw mode.
                leave_terminal(terminal);
                let result = host::open_in_editor(&text, suffix);
                *terminal = enter_terminal(self.engine.settings.mouse)?;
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
                    self.mode = Mode::Overlay {
                        title: format!(": {command}"),
                        body: output,
                    };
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
            Effect::ClearChat => self.clear_chat(),
            Effect::ViewImage => {
                let area = self.last_frame.map_or(
                    ratatui::layout::Rect {
                        x: 0,
                        y: 0,
                        width: 80,
                        height: 24,
                    },
                    |g| {
                        let f = g.frame;
                        ratatui::layout::Rect {
                            x: 0,
                            y: 0,
                            width: f.content.width.max(f.title_bar.width),
                            height: f.title_bar.height + f.content.height + f.status_bar.height,
                        }
                    },
                );
                self.open_first_visible_image(area);
            }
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
            Effect::ZapAdd {
                domain,
                selector,
                preview,
            } => self.add_zap(&domain, &selector, &preview),
            Effect::ZapClear(domain) => self.clear_zaps(domain.as_deref()),
            Effect::ZapForget(n) => self.forget_zap(n),
            Effect::ZapList => self.open_zap_list(),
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
        if sem_core::is_internal_scheme(request.url.scheme()) {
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
                        sem_net::Progress::Connecting(_)
                        | sem_net::Progress::Redirecting { .. } => sem_engine::LoadState::Fetching,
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
                    let _ = tx.send(Message::Progress {
                        tab,
                        state: sem_engine::LoadState::Parsing,
                    });

                    let content_type = response.content_type().map(str::to_string);
                    let final_url = response.url.clone();
                    let status = response.status;
                    let body = response.body;

                    // Hiding rules are looked up against the URL the response actually
                    // came from, not the one that was asked for: a redirect to another
                    // host must get that host's rules, not the first one's.
                    let zaps = final_url
                        .host_str()
                        .and_then(|h| store.lock().ok().and_then(|s| s.zaps_for_host(h).ok()))
                        .unwrap_or_default();
                    let filter = Arc::clone(&client.filter);

                    // Parsing runs on a thread with a large stack: the extractor is
                    // recursive, and a 2 MB `spawn_blocking` stack is not enough for a
                    // deeply nested hostile page.
                    let parsed = match parse_on_big_stack(
                        body,
                        final_url,
                        content_type,
                        settings,
                        zaps,
                        filter,
                    )
                    .await
                    {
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
                let entries = self
                    .store
                    .lock()
                    .ok()
                    .and_then(|s| s.history(500).ok())
                    .unwrap_or_default();
                sem_engine::internal::history_page(&entries, None)
            }
            InternalPage::Bookmarks => {
                let marks = self
                    .store
                    .lock()
                    .ok()
                    .and_then(|s| s.bookmarks().ok())
                    .unwrap_or_default();
                sem_engine::internal::bookmarks_page(&marks)
            }
            InternalPage::Downloads => {
                let records = self
                    .store
                    .lock()
                    .ok()
                    .and_then(|s| s.downloads(200).ok())
                    .unwrap_or_default();
                sem_engine::internal::downloads_page(&records)
            }
            InternalPage::Offline => {
                let entries = self
                    .store
                    .lock()
                    .ok()
                    .and_then(|s| s.offline_pages().ok())
                    .unwrap_or_default();
                sem_engine::internal::offline_page(&entries)
            }
            InternalPage::Settings => sem_engine::internal::settings_page(&self.engine.settings),
            InternalPage::Help => sem_engine::internal::help_page(&self.engine.keymap),
            InternalPage::Cookies => {
                let rows = self.cookie_rows();
                let host = self
                    .engine
                    .tab()
                    .url
                    .as_ref()
                    .and_then(|u| u.host_str().map(str::to_string));
                sem_engine::internal::cookies_page(host.as_deref(), rows)
            }
            InternalPage::FilterReport => match self.engine.document() {
                Some(d) => sem_engine::internal::filter_report_page(d),
                None => sem_engine::internal::unknown_page("filter-report"),
            },
            InternalPage::Zaps => {
                // Read the host before the page is installed: once it is, `tbro://zaps`
                // is the current page and "this site" would become the listing itself.
                let host = self.zap_host();
                let rules = self.ordered_zaps(host.as_deref());
                self.zap_list_host.clone_from(&host);
                sem_engine::internal::zaps_page(&rules, host.as_deref())
            }
            InternalPage::Error => sem_engine::internal::error_page(
                None,
                "no error to show",
                "This page appears when a load fails.",
                &sem_engine::internal::default_error_actions(),
            ),
            InternalPage::Chat => {
                self.handle_chat_post(request.post.as_ref());
                let backend = self.chat_backend();
                sem_engine::internal::chat_page(
                    &self.chat,
                    &self.chat_state,
                    &backend.model,
                    &backend.host(),
                    self.chat_key().is_some(),
                )
            }
            InternalPage::Unknown(name) => sem_engine::internal::unknown_page(name),
        };

        let mut doc = doc;
        sem_classify::classify_document(&mut doc);
        self.engine.install_document(doc);
        self.cache.invalidate();
    }

    // -----------------------------------------------------------------
    // Chat
    // -----------------------------------------------------------------

    /// Where the conversation is sent, from settings.
    fn chat_backend(&self) -> sem_net::ChatBackend {
        sem_net::ChatBackend::new(
            &self.engine.settings.chat_endpoint,
            &self.engine.settings.chat_model,
        )
    }

    /// The API key, if there is one.
    ///
    /// The environment wins over the file, so a key exported for one session can be used
    /// without being saved anywhere.
    fn chat_key(&self) -> Option<String> {
        std::env::var("OPENAI_API_KEY")
            .ok()
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty())
            .or_else(|| sem_config::read_secret(&self.paths.chat_key_file()))
    }

    /// Act on a submission to `tbro://chat` before the page is rebuilt.
    ///
    /// Two forms post here — the message box and the key box — and which one it was is
    /// read from the field names, exactly as a server would read them. That is the point
    /// of internal pages going through the forms machinery rather than around it.
    fn handle_chat_post(&mut self, post: Option<&sem_engine::PostBody>) {
        let Some(post) = post else {
            return;
        };
        let body = String::from_utf8_lossy(&post.bytes).into_owned();
        let value = |name: &str| form_field(&body, name);

        if let Some(key) = value("key") {
            match sem_config::write_secret(&self.paths.chat_key_file(), &key) {
                Ok(()) => {
                    self.engine.message = Some("API key saved.".into());
                    self.chat_state = sem_engine::internal::ChatState::Idle;
                }
                Err(e) => self.engine.message = Some(format!("Could not save the key: {e}")),
            }
            return;
        }

        if let Some(message) = value("message") {
            self.send_chat_message(message);
        }
    }

    /// Append a message and ask for a reply.
    fn send_chat_message(&mut self, message: String) {
        let Some(key) = self.chat_key() else {
            let e = sem_net::ChatError::NoKey;
            self.chat_state = sem_engine::internal::ChatState::Failed {
                reason: e.to_string(),
                advice: e.advice(),
            };
            return;
        };

        self.chat
            .push(sem_net::ChatTurn::new(sem_net::ChatRole::User, message));
        self.chat_state = sem_engine::internal::ChatState::Waiting;

        // The system prompt is not a turn of the conversation and is read fresh each
        // time, so changing it in settings takes effect on the next message.
        let mut turns = Vec::with_capacity(self.chat.len() + 1);
        let system = self.engine.settings.chat_system_prompt.trim().to_string();
        if !system.is_empty() {
            turns.push(sem_net::ChatTurn::new(sem_net::ChatRole::System, system));
        }
        turns.extend(self.chat.iter().cloned());

        let client = Arc::clone(&self.client);
        let backend = self.chat_backend();
        let tx = self.tx.clone();
        // A message sent while one is in flight would interleave two replies into one
        // transcript, so the earlier request is dropped first.
        self.chat_cancel.cancel();
        self.chat_cancel = Cancel::new();
        let cancel = self.chat_cancel.clone();

        tokio::spawn(async move {
            let result = sem_net::chat::complete(&client, &backend, &key, &turns, &cancel).await;
            let _ = tx.send(Message::ChatReply(Box::new(result)));
        });
    }

    /// Install a reply, or the reason there is not one.
    fn receive_chat_reply(&mut self, result: Result<String, sem_net::ChatError>) {
        match result {
            Ok(text) => {
                self.chat
                    .push(sem_net::ChatTurn::new(sem_net::ChatRole::Assistant, text));
                self.chat_state = sem_engine::internal::ChatState::Idle;
            }
            Err(e) => {
                self.chat_state = sem_engine::internal::ChatState::Failed {
                    reason: e.to_string(),
                    advice: e.advice(),
                };
            }
        }
        self.refresh_chat_page();
    }

    /// Redraw `tbro://chat`, but only when that is what is on screen.
    ///
    /// A reply arriving after the reader has navigated away must not drag them back.
    fn refresh_chat_page(&mut self) {
        let showing_chat = self
            .engine
            .tab()
            .url
            .as_ref()
            .and_then(sem_engine::InternalPage::from_url)
            .is_some_and(|p| p == sem_engine::InternalPage::Chat);
        if !showing_chat {
            return;
        }
        let backend = self.chat_backend();
        let mut doc = sem_engine::internal::chat_page(
            &self.chat,
            &self.chat_state,
            &backend.model,
            &backend.host(),
            self.chat_key().is_some(),
        );
        sem_classify::classify_document(&mut doc);
        self.engine.install_document(doc);
        self.cache.invalidate();
        // The newest turn is the one the reader wants. `resolve_scroll` clamps this to
        // the last row once the layout for the real pane width exists.
        self.engine.tab_mut().scroll_anchor = None;
        self.engine.tab_mut().scroll_line = usize::MAX;
    }

    /// Forget the conversation.
    fn clear_chat(&mut self) {
        self.chat_cancel.cancel();
        self.chat.clear();
        self.chat_state = sem_engine::internal::ChatState::Idle;
        self.engine.message = Some("Conversation cleared.".into());
        self.refresh_chat_page();
    }

    fn cookie_rows(&self) -> Vec<(String, String, String, String)> {
        let Ok(jar) = self.client.jar.try_lock() else {
            return Vec::new();
        };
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
                    .map_or_else(|| "session".to_string(), |_| "persistent".to_string());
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
                self.forget_images();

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
                        let saved = self
                            .store
                            .lock()
                            .ok()
                            .and_then(|s| s.position(url.as_str()).ok().flatten());
                        if let Some(pos) = saved {
                            self.engine.tab_mut().scroll_anchor = Some(pos.node_id);
                        }
                    }
                }
            }
            Message::Failed {
                request,
                reason,
                advice,
            } => {
                self.engine
                    .fail_load(request.tab, Some(&request.url), &reason, &advice);
                self.cache.invalidate();
            }
            Message::Progress { tab, state } => {
                if let Some(t) = self.engine.tabs.iter_mut().find(|t| t.id == tab) {
                    t.load_state = state;
                }
            }
            Message::Downloaded { path, bytes } => {
                self.engine.message = Some(format!(
                    "Downloaded {} ({}).",
                    path,
                    sem_engine::human_bytes(bytes)
                ));
            }
            Message::ImageReady { key, image } => {
                self.images_requested.remove(&key);
                self.images.insert(key, *image);
            }
            Message::ChatReply(result) => self.receive_chat_reply(*result),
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
        let result = self
            .store
            .lock()
            .map_err(|_| "the store is busy".to_string())
            .and_then(|s| s.save_offline(doc).map_err(|e| e.to_string()));
        match result {
            Ok(entry) => {
                self.engine.message = Some(format!(
                    "Saved for offline reading ({}).",
                    sem_engine::human_bytes(entry.bytes)
                ));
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

    // -----------------------------------------------------------------
    // The zapper (§8)
    // -----------------------------------------------------------------

    /// The host zap rules apply to: the page's, or `None` on an internal page.
    fn zap_host(&self) -> Option<String> {
        self.engine
            .tab()
            .url
            .as_ref()
            .filter(|u| !sem_core::is_internal_scheme(u.scheme()))
            .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
    }

    /// Every rule, in the order `:zaps` lists them.
    fn ordered_zaps(&self, host: Option<&str>) -> Vec<sem_core::ZapRule> {
        let mut rules = self
            .store
            .lock()
            .ok()
            .and_then(|s| s.zaps().ok())
            .unwrap_or_default();
        sem_engine::order_zaps(&mut rules, host);
        rules
    }

    fn add_zap(&mut self, domain: &str, selector: &str, preview: &str) {
        let rule = sem_core::ZapRule::new(domain, selector).with_preview(preview);
        let result = self
            .store
            .lock()
            .map_err(|_| "the store is busy".to_string())
            .and_then(|s| s.add_zap(&rule).map_err(|e| e.to_string()));
        if let Err(e) = result {
            // The element is already off the page; say plainly that only the *permanent*
            // half failed, so the user knows it will come back on reload.
            self.engine.message = Some(format!(
                "Hidden for now, but the rule could not be saved: {e}"
            ));
            return;
        }
        self.cache.invalidate();
    }

    fn clear_zaps(&mut self, domain: Option<&str>) {
        let result = self
            .store
            .lock()
            .map_err(|_| "the store is busy".to_string())
            .and_then(|s| s.clear_zaps(domain).map_err(|e| e.to_string()));
        match result {
            Ok(0) => {
                self.engine.message = Some(match domain {
                    Some(d) => format!("Nothing was hidden on {d}."),
                    None => "Nothing was hidden anywhere.".into(),
                });
            }
            Ok(n) => {
                self.engine.message = Some(match domain {
                    Some(d) => format!("Restored {n} hidden element(s) on {d}. Reloading."),
                    None => format!("Restored {n} hidden element(s) everywhere. Reloading."),
                });
                self.reload_after_zap_change();
            }
            Err(e) => self.engine.message = Some(format!("Error: {e}")),
        }
    }

    fn forget_zap(&mut self, n: usize) {
        // The listing's order, not a fresh one: the number the user typed is the number
        // they read off the screen.
        let host = self.zap_list_host.clone().or_else(|| self.zap_host());
        let rules = self.ordered_zaps(host.as_deref());
        let Some(rule) = n.checked_sub(1).and_then(|i| rules.get(i)) else {
            self.engine.message = Some(format!("There is no rule {n}. Run :zaps to see the list."));
            return;
        };
        let (id, selector, domain) = (rule.id, rule.selector.clone(), rule.domain.clone());
        let result = self
            .store
            .lock()
            .map_err(|_| "the store is busy".to_string())
            .and_then(|s| s.remove_zap(id).map_err(|e| e.to_string()));
        match result {
            Ok(true) => {
                self.engine.message = Some(format!("Restored {selector} on {domain}."));
                self.reload_after_zap_change();
            }
            Ok(false) => self.engine.message = Some(format!("Rule {n} was already gone.")),
            Err(e) => self.engine.message = Some(format!("Error: {e}")),
        }
    }

    fn open_zap_list(&mut self) {
        if let Effect::Load(request) = self.engine.navigate(
            sem_engine::InternalPage::Zaps.url(),
            sem_net::CacheMode::Normal,
        ) {
            self.start_load(*request);
        }
    }

    /// Put back what a reset restored.
    ///
    /// Rules are applied when a page is parsed, so the page on screen still has the old
    /// ones baked in. The listing rebuilds in place; a real page has to be fetched again.
    fn reload_after_zap_change(&mut self) {
        self.cache.invalidate();
        let url = self.engine.tab().url.clone();
        let is_listing = url
            .as_ref()
            .and_then(sem_engine::InternalPage::from_url)
            .is_some_and(|p| p == sem_engine::InternalPage::Zaps);
        if is_listing {
            self.open_zap_list();
            return;
        }
        if url.is_some() {
            let effect = self.engine.dispatch(Command::Reload, 1);
            if let Effect::Load(request) = effect {
                self.start_load(*request);
            }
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
            match sem_net::download::download(&client, url.clone(), &dir, referrer, &cancel, |_| {})
                .await
            {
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
                                let _ = store.record_download(
                                    &url,
                                    &done_path,
                                    done.bytes,
                                    ct.as_deref(),
                                );
                            }
                        }
                    })
                    .await;
                    let _ = tx.send(Message::Downloaded {
                        path,
                        bytes: done.bytes,
                    });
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
    zaps: Vec<sem_core::ZapRule>,
    filter: Arc<sem_net::ContentFilter>,
) -> Result<sem_engine::Parsed> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("tbro-parse".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(move || {
            let parsed = sem_engine::parse_response_with(
                &body,
                Some(&url),
                content_type.as_deref(),
                &settings,
                sem_engine::PageFilters {
                    filter: Some(&filter),
                    zaps: Some(&zaps),
                },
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
            e.duration_since(std::time::UNIX_EPOCH)
                .ok()
                .and_then(|d| i64::try_from(d.as_secs()).ok())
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
            .ok()
            .and_then(|d| i64::try_from(d.as_secs()).ok())
            .unwrap_or(0),
    }
}

fn self_input_text(cursor: &sem_text::TextCursor) -> &str {
    cursor.text()
}

/// Take over the terminal.
fn enter_terminal(mouse: bool) -> Result<Terminal<CrosstermBackend<Stdout>>> {
    enable_raw_mode().context("could not put the terminal into raw mode")?;
    let mut stdout = std::io::stdout();
    crossterm::execute!(stdout, EnterAlternateScreen, crossterm::cursor::Hide)
        .context("could not switch to the alternate screen")?;
    if mouse {
        // Capturing the mouse takes the terminal's own click-to-select with it, which is
        // why this is a setting and why the help says so.
        crossterm::execute!(stdout, crossterm::event::EnableMouseCapture)
            .context("could not enable mouse reporting")?;
    }
    let terminal = Terminal::new(CrosstermBackend::new(stdout))
        .context("could not initialise the terminal")?;
    Ok(terminal)
}

/// Give it back. Deliberately best-effort in every step: a failure here must not stop the
/// remaining cleanup, or the user's shell is left in raw mode.
fn leave_terminal(terminal: &mut Terminal<CrosstermBackend<Stdout>>) {
    let _ = disable_raw_mode();
    // Unconditional: leaving mouse reporting on would make the user's shell emit escape
    // sequences on every click, and disabling it when it was never enabled is harmless.
    let _ = crossterm::execute!(
        terminal.backend_mut(),
        crossterm::event::DisableMouseCapture,
        LeaveAlternateScreen,
        crossterm::cursor::Show
    );
    let _ = terminal.show_cursor();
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
        let html = format!(
            "<body>{}deep{}</body>",
            "<div>".repeat(4_000),
            "</div>".repeat(4_000)
        );
        let url = url::Url::parse("https://a.test/deep").unwrap();
        let parsed = parse_on_big_stack(
            html.into_bytes(),
            url,
            Some("text/html".into()),
            Settings::default(),
            Vec::new(),
            Arc::new(sem_net::ContentFilter::disabled()),
        )
        .await
        .expect("parsing must complete rather than crashing");
        assert!(parsed.document.capabilities.content_truncated);
    }

    #[tokio::test]
    async fn parsing_a_normal_page_works_through_the_same_path() {
        let url = url::Url::parse("https://a.test/x").unwrap();
        let parsed = parse_on_big_stack(
            b"<html><head><title>T</title></head><body><main><p>Body.</p></main></body></html>"
                .to_vec(),
            url,
            Some("text/html".into()),
            Settings::default(),
            Vec::new(),
            Arc::new(sem_net::ContentFilter::disabled()),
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
        let paths = Paths::rooted(std::env::temp_dir().join("tbro-app-test"));
        let config = ConfigFile::load(&paths).unwrap();
        let client = HttpClient::new(
            &settings,
            sem_net::CookieJar::new(settings.cookies),
            sem_net::HttpCache::disabled(),
            sem_net::ContentFilter::disabled(),
        )
        .unwrap();
        let store = Store::in_memory().unwrap();

        let Err(err) = App::new(settings, keymap, config, paths, client, store) else {
            panic!("an unknown binding must be rejected at startup")
        };
        assert!(err.to_string().contains("no-such-command"), "got {err}");
    }

    fn picker(labels: &[&str], chosen: Vec<usize>, multiple: bool) -> Picker {
        Picker {
            field: sem_core::IdGen::new().field(),
            label: "Country".into(),
            options: labels
                .iter()
                .enumerate()
                .map(|(i, l)| (i, (*l).to_string()))
                .collect(),
            filter: String::new(),
            cursor: 0,
            multiple,
            chosen,
        }
    }

    #[test]
    fn the_picker_filters_as_you_type() {
        let mut p = picker(
            &["Argentina", "Australia", "United Kingdom", "United States"],
            vec![],
            false,
        );
        assert_eq!(p.matches().len(), 4);

        p.filter = "united".into();
        let matched: Vec<&str> = p.matches().iter().map(|(_, l)| l.as_str()).collect();
        assert_eq!(matched, ["United Kingdom", "United States"]);

        // The cursor indexes the *filtered* list, and `current` maps it back to the
        // option's real index — without that, filtering would select the wrong country.
        p.cursor = 1;
        assert_eq!(p.current(), Some(3));

        // Matching is case-insensitive and matches anywhere in the label.
        p.filter = "STRA".into();
        assert_eq!(
            p.matches()
                .iter()
                .map(|(_, l)| l.as_str())
                .collect::<Vec<_>>(),
            ["Australia"]
        );
    }

    #[test]
    fn the_picker_cursor_wraps_and_survives_an_empty_filter() {
        let mut p = picker(&["A", "B", "C"], vec![], false);
        p.move_cursor(1);
        assert_eq!(p.cursor, 1);
        p.move_cursor(-2);
        assert_eq!(p.cursor, 2, "moving past the top wraps to the bottom");
        p.move_cursor(1);
        assert_eq!(p.cursor, 0);

        // A filter that matches nothing must not leave a cursor pointing at a row that is
        // not there.
        p.filter = "zzz".into();
        p.move_cursor(1);
        assert_eq!(p.cursor, 0);
        assert_eq!(p.current(), None);
    }

    #[test]
    fn an_app_with_the_default_keymap_starts() {
        let settings = Settings::default();
        let paths = Paths::rooted(std::env::temp_dir().join("tbro-app-test-2"));
        let config = ConfigFile::load(&paths).unwrap();
        let client = HttpClient::new(
            &settings,
            sem_net::CookieJar::new(settings.cookies),
            sem_net::HttpCache::disabled(),
            sem_net::ContentFilter::disabled(),
        )
        .unwrap();
        let store = Store::in_memory().unwrap();
        assert!(App::new(
            settings,
            Keymap::default_validated(),
            config,
            paths,
            client,
            store
        )
        .is_ok());
        // And the app's own invariant holds: no binding names a command that is missing.
    }
}
