//! Semantic tree → terminal lines, virtualized (§10.4).
//!
//! Laying out a whole 8,000-line article on every frame is incompatible with both the
//! responsiveness target and the memory budget, so this module does two things:
//!
//! * **Per-node layout caching**, keyed by `(node_id, width)`. A resize invalidates the
//!   cache; scrolling does not.
//! * **Viewport-window layout**: only the visible rows plus a small overscan are
//!   materialised into `ratatui` lines.
//!
//! The cache is bounded in *lines*, not entries, because one long code block costs more
//! than a hundred short paragraphs and an entry count would not notice.

use crate::theme::Palette;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span as TSpan};
use sem_core::{Document, LinkId, Node, NodeId, NodeKind, StatusLevel};
use sem_text::{
    display_width, reorder_line, truncate_to_width, wrap_spans, LineSpan, WrapOptions, WrappedLine,
};
use std::collections::{HashMap, HashSet};

/// One laid-out row, with enough provenance to scroll to a node and to highlight matches.
#[derive(Debug, Clone)]
pub struct Row {
    pub line: WrappedLine,
    /// The node this row came from, for anchor-based scrolling.
    pub node: NodeId,
    /// A style applied to the whole row, e.g. for status banners.
    pub row_style: Option<Style>,
    /// True when this row is a heading, so the outline can find it.
    pub is_heading: bool,
    /// Set when this row is an image placeholder, so the image layer can draw over it.
    pub image: Option<ImageSlot>,
}

/// An inline image's position in the rendered stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageSlot {
    pub node: NodeId,
    /// Rows reserved for the image, starting at this row.
    pub rows: u16,
}

/// The cell size assumed when the terminal will not say: about twice as tall as wide.
pub const DEFAULT_CELL_PX: (u16, u16) = (8, 16);

/// Options that affect layout and therefore cache validity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderOptions {
    pub width: usize,
    pub direction: sem_core::Direction,
    /// Run the UAX #9 reordering pass.
    pub bidi: bool,
    /// Reveal content the filter removed.
    pub show_all: bool,
    /// Columns an image may occupy.
    ///
    /// Separate from `width`, which is the *prose* measure. That one is capped by
    /// `max-content-width`, because a very long line of text is hard to read — and a
    /// picture is not read. Holding an image to the text column left it in a fraction of
    /// a wide pane with empty space either side of it.
    pub image_width: usize,
    /// Rows one image may occupy.
    pub max_image_rows: u16,
    /// Render images at all.
    pub images: bool,
    /// The terminal cell's size in pixels.
    ///
    /// Reserving rows for an image means converting its pixel size into cells, and a cell
    /// is neither square nor a fixed shape. This is the same figure the decoder uses to
    /// pick the placement box, and they have to agree: where they do not, the difference
    /// shows as a blank band under every picture.
    pub cell_px: (u16, u16),
}

impl RenderOptions {
    /// The cache generation key. Anything that changes layout must appear here, or a
    /// stale cache will survive a change that should have invalidated it.
    #[must_use]
    fn generation(&self) -> u64 {
        let mut g = self.width as u64;
        g = g.wrapping_mul(31).wrapping_add(self.direction as u64);
        g = g.wrapping_mul(31).wrapping_add(u64::from(self.bidi));
        g = g.wrapping_mul(31).wrapping_add(u64::from(self.show_all));
        g = g.wrapping_mul(31).wrapping_add(self.image_width as u64);
        g = g
            .wrapping_mul(31)
            .wrapping_add(u64::from(self.max_image_rows));
        g = g.wrapping_mul(31).wrapping_add(u64::from(self.images));
        g = g.wrapping_mul(31).wrapping_add(u64::from(self.cell_px.0));
        g = g.wrapping_mul(31).wrapping_add(u64::from(self.cell_px.1));
        g
    }
}

/// A bounded, width-keyed layout cache.
#[derive(Debug, Default)]
pub struct LayoutCache {
    rows: Vec<Row>,
    /// Row index of each node's first row, for anchor scrolling.
    node_rows: HashMap<NodeId, usize>,
    /// The document and options the cache was built for.
    doc_id: Option<sem_core::DocId>,
    generation: u64,
    /// Total rows held, against the budget.
    budget_rows: usize,
}

/// Maximum rows kept in the cache.
///
/// 40,000 rows of spans is on the order of a few megabytes, which fits the budget while
/// covering any document a person will actually read. Past it we lay out on demand rather
/// than growing without bound.
const MAX_CACHED_ROWS: usize = 40_000;

impl LayoutCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Lay out a document, reusing the cache when nothing relevant changed.
    pub fn layout(&mut self, doc: &Document, opts: &RenderOptions) -> &[Row] {
        let generation = opts.generation();
        if self.doc_id == Some(doc.id) && self.generation == generation && !self.rows.is_empty() {
            return &self.rows;
        }
        self.rebuild(doc, opts, generation);
        &self.rows
    }

    fn rebuild(&mut self, doc: &Document, opts: &RenderOptions, generation: u64) {
        self.rows.clear();
        self.node_rows.clear();
        self.doc_id = Some(doc.id);
        self.generation = generation;

        let mut ctx = LayoutCtx {
            rows: Vec::new(),
            opts: *opts,
            node_rows: HashMap::new(),
            forms: &doc.forms,
        };
        ctx.node(&doc.root, 0);

        // The "show everything" toggle (§7.1 step 5) appends the rejected subtrees rather
        // than re-running extraction, so toggling is instant and reversible.
        if opts.show_all && !doc.rejected.is_empty() {
            ctx.divider(doc.root.id);
            ctx.plain_heading(doc.root.id, "Content removed by the filter");
            for node in &doc.rejected {
                ctx.node(node, 0);
            }
        }

        self.rows = ctx.rows;
        self.node_rows = ctx.node_rows;
        self.budget_rows = self.rows.len();

        if self.budget_rows > MAX_CACHED_ROWS {
            // Keep the head; a document this long is being read from the top, and the
            // tail can be laid out again if the reader ever reaches it.
            self.rows.truncate(MAX_CACHED_ROWS);
            self.node_rows.retain(|_, r| *r < MAX_CACHED_ROWS);
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    #[must_use]
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// The row a node starts on.
    #[must_use]
    pub fn row_of(&self, node: NodeId) -> Option<usize> {
        self.node_rows.get(&node).copied()
    }

    /// The node at a row, for recording the scroll anchor.
    #[must_use]
    pub fn node_at(&self, row: usize) -> Option<NodeId> {
        self.rows.get(row).map(|r| r.node)
    }

    /// Force a rebuild on the next call.
    pub fn invalidate(&mut self) {
        self.doc_id = None;
        self.rows.clear();
        self.node_rows.clear();
    }

    /// Rows currently held, for the debug view.
    #[must_use]
    pub const fn cached_rows(&self) -> usize {
        self.budget_rows
    }

    /// Materialise just the visible window into `ratatui` lines (§10.4).
    ///
    /// This is the virtualization: the caller asks for `height` rows at `scroll`, and only
    /// those are converted, whatever the document's length.
    #[must_use]
    pub fn window(
        &self,
        scroll: usize,
        height: usize,
        palette: &Palette,
        highlight: Option<&Highlight>,
    ) -> Vec<Line<'static>> {
        let start = scroll.min(self.rows.len());
        let end = (start + height).min(self.rows.len());
        self.rows[start..end]
            .iter()
            .map(|row| row_to_line(row, palette, highlight))
            .collect()
    }

    /// The link at a laid-out cell, for click-to-follow.
    ///
    /// `column` is measured from the left edge of the text, not the pane, so the caller
    /// subtracts the border itself. Widths are display widths: clicking the right half of
    /// a double-width glyph has to find the same link as the left half.
    #[must_use]
    pub fn link_at(&self, row: usize, column: usize) -> Option<LinkId> {
        let row = self.rows.get(row)?;
        let mut x = row.line.indent;
        for span in &row.line.spans {
            let width = display_width(span.text.as_str());
            if column < x + width {
                return span.link;
            }
            x += width;
        }
        None
    }

    /// The image slot covering a row, if one does.
    ///
    /// A slot marks only its *first* row, so a click halfway down a picture has to look
    /// back for the row that opened it. The scan is bounded by the slot it finds rather
    /// than by a guess at the tallest image, so it stays correct if the cap changes.
    #[must_use]
    pub fn image_at(&self, row: usize) -> Option<(usize, ImageSlot)> {
        self.rows
            .get(..=row)?
            .iter()
            .enumerate()
            .rev()
            .find_map(|(top, r)| {
                let slot = r.image.clone()?;
                (row < top + slot.rows as usize).then_some((top, slot))
            })
    }

    /// Image slots inside the visible window, so only those get decoded (§12).
    #[must_use]
    pub fn visible_images(&self, scroll: usize, height: usize) -> Vec<(usize, ImageSlot)> {
        let start = scroll.min(self.rows.len());
        let end = (start + height).min(self.rows.len());
        self.rows[start..end]
            .iter()
            .enumerate()
            .filter_map(|(i, r)| r.image.clone().map(|slot| (start + i, slot)))
            .collect()
    }
}

/// What to highlight in the rendered text.
#[derive(Debug, Clone, Default)]
pub struct Highlight {
    /// The in-page search query.
    pub query: String,
    /// Which occurrence is current, for a stronger highlight.
    pub current: usize,
    /// The focused link, drawn in the selection style.
    pub focused_link: Option<LinkId>,
    /// Blocks the element picker would remove, drawn in reverse video.
    ///
    /// A set rather than one node because widening the selection covers a whole subtree,
    /// and the user has to see everything the rule would take before pressing Enter —
    /// that is the difference between a picker and a guess.
    pub zap_nodes: HashSet<NodeId>,
}

/// Convert one row into a styled line.
fn row_to_line(row: &Row, palette: &Palette, highlight: Option<&Highlight>) -> Line<'static> {
    let mut spans: Vec<TSpan<'static>> = Vec::new();
    if row.line.indent > 0 {
        spans.push(TSpan::raw(" ".repeat(row.line.indent)));
    }

    let is_zapped = highlight.is_some_and(|h| h.zap_nodes.contains(&row.node));

    for ls in &row.line.spans {
        let is_focused = highlight
            .and_then(|h| h.focused_link)
            .is_some_and(|f| ls.link == Some(f));
        let base = row
            .row_style
            .unwrap_or_else(|| palette.span_style(ls.style, ls.link.is_some()));
        let style = if is_zapped {
            // Reverse video, not colour: §11 requires every distinction to survive
            // `NO_COLOR` and a monochrome terminal, and this one has to be unmissable.
            base.patch(palette.selection_style())
                .add_modifier(Modifier::REVERSED)
        } else if is_focused {
            base.patch(palette.selection_style())
        } else {
            base
        };

        // Split the span around search matches so only the match is highlighted.
        match highlight.filter(|h| !h.query.is_empty()) {
            Some(h) => {
                let text = ls.text.as_str();
                let matches = sem_text::find_all(text, &h.query);
                if matches.is_empty() {
                    spans.push(TSpan::styled(text.to_string(), style));
                } else {
                    let mut pos = 0;
                    for (s, e) in matches {
                        if s > pos {
                            spans.push(TSpan::styled(text[pos..s].to_string(), style));
                        }
                        spans.push(TSpan::styled(text[s..e].to_string(), palette.match_style()));
                        pos = e;
                    }
                    if pos < text.len() {
                        spans.push(TSpan::styled(text[pos..].to_string(), style));
                    }
                }
            }
            None => spans.push(TSpan::styled(ls.text.to_string(), style)),
        }
    }

    Line::from(spans)
}

/// Walks the tree emitting rows.
struct LayoutCtx<'a> {
    rows: Vec<Row>,
    opts: RenderOptions,
    node_rows: HashMap<NodeId, usize>,
    /// The forms of the document being laid out.
    ///
    /// The renderer needs them for one case only: §13.3's promoted form, which *is* the
    /// content of a page whose whole purpose is one action, and so has to be drawn in the
    /// reading stream rather than pointed at.
    forms: &'a [sem_core::Form],
}

impl LayoutCtx<'_> {
    fn mark(&mut self, node: NodeId) {
        self.node_rows.entry(node).or_insert(self.rows.len());
    }

    fn push(&mut self, node: NodeId, line: WrappedLine, is_heading: bool, style: Option<Style>) {
        let line = if self.opts.bidi {
            reorder_line(&line, self.opts.direction)
        } else {
            line
        };
        self.rows.push(Row {
            line,
            node,
            row_style: style,
            is_heading,
            image: None,
        });
    }

    fn blank(&mut self, node: NodeId) {
        // Never two blank rows in a row: vertical rhythm is a real thing and doubled
        // blanks in a terminal read as a break the author did not write.
        if self.rows.last().is_some_and(|r| r.line.is_empty()) {
            return;
        }
        self.rows.push(Row {
            line: WrappedLine::default(),
            node,
            row_style: None,
            is_heading: false,
            image: None,
        });
    }

    fn divider(&mut self, node: NodeId) {
        let width = self.opts.width.clamp(4, 60);
        let text = sem_core::SafeText::sanitize("─".repeat(width));
        let line = WrappedLine {
            width: display_width(text.as_str()),
            spans: vec![LineSpan {
                text,
                style: sem_core::Style::plain(),
                link: None,
            }],
            indent: 0,
        };
        self.rows.push(Row {
            line,
            node,
            row_style: None,
            is_heading: false,
            image: None,
        });
    }

    /// Draw a promoted form as the page's content (§13.3).
    ///
    /// Centred, one field per line, with the submit button under it — the shape of a
    /// search home page. The fields are still owned by `Document::forms` and edited
    /// through the same commands as any other field; this only decides where they appear.
    fn primary_form(&mut self, node: NodeId, form: &sem_core::Form, indent: usize, width: usize) {
        let centre = |text: &str, width: usize| -> usize {
            indent + width.saturating_sub(display_width(text)) / 2
        };

        for field in form.visible_fields() {
            let label = field.display_label();
            if !label.trim().is_empty() {
                let spans = vec![sem_core::Span::styled(
                    sem_core::SafeText::sanitize(&label),
                    sem_core::Style {
                        bold: true,
                        ..sem_core::Style::plain()
                    },
                )];
                for mut l in wrap_spans(&spans, WrapOptions::new(width)) {
                    l.indent = centre(&label, width);
                    self.push(node, l, false, None);
                }
            }

            // The box is drawn at a readable width rather than the field's declared size,
            // which on a search page is usually absent and otherwise usually a lie.
            let inner = width.saturating_sub(4).clamp(8, 48);
            let value = field.display_value();
            let shown = if value.is_empty() {
                field
                    .placeholder
                    .as_ref()
                    .map(|p| truncate_to_width(p.as_str(), inner, "…"))
                    .unwrap_or_default()
            } else {
                truncate_to_width(&value, inner, "…")
            };
            let boxed = format!("[ {} ]", sem_text::pad_to_width(&shown, inner));
            let spans = vec![sem_core::Span::text(&boxed)];
            for mut l in wrap_spans(&spans, WrapOptions::new(width.max(boxed.len()))) {
                l.indent = centre(&boxed, width);
                self.push(node, l, false, None);
            }
            self.blank(node);
        }

        for button in &form.submits {
            if button.label.is_blank() {
                continue;
            }
            let text = format!("[ {} ]", button.label);
            let spans = vec![sem_core::Span::text(&text)];
            for mut l in wrap_spans(&spans, WrapOptions::new(width.max(text.len()))) {
                l.indent = centre(&text, width);
                self.push(node, l, false, None);
            }
        }
    }

    fn plain_heading(&mut self, node: NodeId, text: &str) {
        let spans = vec![sem_core::Span::text(text)];
        let lines = wrap_spans(&spans, WrapOptions::new(self.opts.width));
        for l in lines {
            self.push(node, l, true, None);
        }
    }

    /// Emit a node, with `indent` cells of leading indentation.
    #[allow(clippy::too_many_lines)]
    fn node(&mut self, node: &Node, indent: usize) {
        let width = self.opts.width.saturating_sub(indent).max(8);
        match &node.kind {
            NodeKind::Section {
                level,
                heading,
                children,
            } => {
                self.mark(node.id);
                if let Some(h) = heading {
                    self.node(h, indent);
                }
                let child_indent = indent + crate::layout::section_indent(*level);
                for c in children {
                    self.node(c, child_indent.min(self.opts.width / 3));
                }
            }
            NodeKind::Article { children } | NodeKind::Group { children, .. } => {
                self.mark(node.id);
                for c in children {
                    self.node(c, indent);
                }
            }
            NodeKind::Navigation { children } => {
                self.mark(node.id);
                // Navigation regions are collapsed to a marker in the reading stream; the
                // links themselves live in the links panel, where they are usable.
                //
                // A one- or two-item nav is not worth even the marker: a page built from
                // many small `<nav>` elements would otherwise open with a stack of
                // "[navigation: 1 item]" lines, which is more noise than the links were.
                let count = children.iter().map(sem_core::Node::count).sum::<usize>();
                if count <= 2 {
                    return;
                }
                self.blank(node.id);
                let spans = vec![sem_core::Span::text(format!(
                    "[navigation: {count} items — see the links panel]"
                ))];
                for l in wrap_spans(
                    &spans,
                    WrapOptions::indented(self.opts.width, indent, indent),
                ) {
                    self.push(node.id, l, false, None);
                }
            }
            NodeKind::Heading { level, spans } => {
                self.mark(node.id);
                self.blank(node.id);
                // A visible prefix so heading level survives in monochrome.
                let prefix = "#".repeat((*level).clamp(1, 6) as usize);
                let mut all = vec![sem_core::Span::styled(
                    sem_core::SafeText::sanitize(format!("{prefix} ")),
                    sem_core::Style::plain(),
                )];
                all.extend(spans.iter().cloned());
                let opts = WrapOptions::indented(width, indent, indent + prefix.len() + 1);
                for l in wrap_spans(&all, opts) {
                    self.push(node.id, l, true, None);
                }
            }
            NodeKind::Paragraph { spans } => {
                self.mark(node.id);
                self.blank(node.id);
                for l in wrap_spans(spans, WrapOptions::indented(width, indent, indent)) {
                    self.push(node.id, l, false, None);
                }
            }
            NodeKind::List {
                ordered,
                start,
                items,
            } => {
                self.mark(node.id);
                self.blank(node.id);
                // Right-align the numbers within the list, so a list that runs past 9 does
                // not step its text one column right at item 10.
                let digits = if *ordered {
                    let last = start + items.len().saturating_sub(1) as i64;
                    last.to_string().len()
                } else {
                    0
                };
                for (i, item) in items.iter().enumerate() {
                    let marker = if *ordered {
                        format!("{:>digits$}. ", start + i as i64)
                    } else {
                        "• ".to_string()
                    };
                    self.list_item(item, indent, &marker);
                }
            }
            NodeKind::ListItem { children } => {
                self.mark(node.id);
                for c in children {
                    self.node(c, indent);
                }
            }
            NodeKind::Table {
                caption,
                head,
                body,
            } => {
                self.mark(node.id);
                self.blank(node.id);
                if let Some(c) = caption {
                    let spans = vec![sem_core::Span::styled(
                        c.clone(),
                        sem_core::Style {
                            italic: true,
                            ..sem_core::Style::plain()
                        },
                    )];
                    for l in wrap_spans(&spans, WrapOptions::indented(width, indent, indent)) {
                        self.push(node.id, l, false, None);
                    }
                }
                self.table(node.id, head, body, indent, width);
            }
            NodeKind::Code { lang, text } => {
                self.mark(node.id);
                self.blank(node.id);
                if let Some(l) = lang {
                    let spans = vec![sem_core::Span::text(format!("({l})"))];
                    for line in wrap_spans(&spans, WrapOptions::indented(width, indent, indent)) {
                        self.push(node.id, line, false, None);
                    }
                }
                // Code is never reflowed (§10.2); it scrolls horizontally instead.
                for mut line in sem_text::preformatted_lines(text.as_str()) {
                    line.indent = indent + 2;
                    line.width += indent + 2;
                    self.push(node.id, line, false, None);
                }
            }
            NodeKind::Quote { children, .. } => {
                self.mark(node.id);
                self.blank(node.id);
                let quote_indent = indent + 2;
                for c in children {
                    self.node(c, quote_indent);
                }
            }
            NodeKind::Image {
                alt,
                caption,
                dims,
                src,
            } => {
                self.mark(node.id);
                self.blank(node.id);
                self.image(node.id, alt, caption.as_ref(), *dims, src, indent, width);
            }
            NodeKind::Media {
                kind,
                title,
                duration,
                ..
            } => {
                self.mark(node.id);
                self.blank(node.id);
                // §12: never played, always described, opened externally.
                let dur = duration.map(format_duration).unwrap_or_default();
                let label = if dur.is_empty() {
                    format!("[{}: {} — press o to open externally]", kind.label(), title)
                } else {
                    format!(
                        "[{}: {} · {dur} — press o to open externally]",
                        kind.label(),
                        title
                    )
                };
                let spans = vec![sem_core::Span::text(label)];
                for l in wrap_spans(&spans, WrapOptions::indented(width, indent, indent + 2)) {
                    self.push(node.id, l, false, None);
                }
            }
            NodeKind::FormRef { form_id } => {
                self.mark(node.id);
                self.blank(node.id);
                let form = self.forms.iter().find(|f| f.id == *form_id);

                // §13.3: when a page's whole purpose is one action, that input *is* the
                // content and belongs in the reading stream. Pointing at the inputs panel
                // instead was worse than unhelpful — the panel filters promoted forms out,
                // so a search home page said "see the inputs panel" beside a panel that
                // said "No inputs on this page."
                if let Some(form) =
                    form.filter(|f| f.placement == sem_core::InputPlacement::PrimaryContent)
                {
                    self.primary_form(node.id, form, indent, width);
                    return;
                }

                let spans = vec![sem_core::Span::text(format!(
                    "[form {} — see the inputs panel]",
                    form_id.get() + 1
                ))];
                for l in wrap_spans(&spans, WrapOptions::indented(width, indent, indent)) {
                    self.push(node.id, l, false, None);
                }
            }
            NodeKind::Conversation { turns } => {
                self.mark(node.id);
                for turn in turns {
                    self.blank(node.id);
                    if let Some(speaker) = &turn.speaker {
                        let mut spans = vec![sem_core::Span::styled(
                            speaker.clone(),
                            sem_core::Style {
                                bold: true,
                                ..sem_core::Style::plain()
                            },
                        )];
                        if let Some(ts) = &turn.timestamp {
                            spans.push(sem_core::Span::styled(
                                sem_core::SafeText::sanitize(format!("  {ts}")),
                                sem_core::Style {
                                    italic: true,
                                    ..sem_core::Style::plain()
                                },
                            ));
                        }
                        for l in wrap_spans(&spans, WrapOptions::indented(width, indent, indent)) {
                            self.push(node.id, l, false, None);
                        }
                    }
                    for c in &turn.children {
                        self.node(c, indent + 2);
                    }
                }
            }
            NodeKind::Status { level, message } => {
                self.mark(node.id);
                self.blank(node.id);
                // The truncation banner from §14.2, drawn as a rule so it reads as a
                // boundary rather than as more prose.
                let rule = if *level == StatusLevel::Truncation {
                    let bar = "─".repeat(4);
                    format!("{bar} {message} {bar}")
                } else {
                    message.to_string()
                };
                let spans = vec![sem_core::Span::text(rule)];
                let style = Some(status_style_for(*level));
                for l in wrap_spans(&spans, WrapOptions::indented(width, indent, indent)) {
                    self.push(node.id, l, false, style);
                }
            }
            NodeKind::Divider => {
                self.mark(node.id);
                self.blank(node.id);
                self.divider(node.id);
            }
            NodeKind::Raw { text } => {
                self.mark(node.id);
                self.blank(node.id);
                let spans = vec![sem_core::Span::safe(text.clone())];
                for l in wrap_spans(&spans, WrapOptions::indented(width, indent, indent)) {
                    self.push(node.id, l, false, None);
                }
            }
        }
    }

    /// A list item with a hanging indent, so wrapped text aligns under the text rather
    /// than under the bullet.
    fn list_item(&mut self, item: &Node, indent: usize, marker: &str) {
        let marker_width = display_width(marker);
        let inner_width = self.opts.width.saturating_sub(indent + marker_width).max(8);

        // Render the item's children into a sub-context so the marker can be prepended
        // to the first row only.
        let mut sub = LayoutCtx {
            rows: Vec::new(),
            opts: RenderOptions {
                width: inner_width,
                ..self.opts
            },
            node_rows: HashMap::new(),
            forms: self.forms,
        };
        sub.node(item, 0);

        // Drop the leading blank a paragraph adds; a list item is already separated.
        while sub.rows.first().is_some_and(|r| r.line.is_empty()) {
            sub.rows.remove(0);
        }

        let mut first = true;
        for mut row in sub.rows {
            if first && !row.line.is_empty() {
                row.line.spans.insert(
                    0,
                    LineSpan {
                        text: sem_core::SafeText::sanitize(marker),
                        style: sem_core::Style::plain(),
                        link: None,
                    },
                );
                row.line.width += marker_width;
                row.line.indent = indent;
                first = false;
            } else {
                row.line.indent = indent + marker_width;
            }
            self.rows.push(row);
        }
        self.node_rows
            .entry(item.id)
            .or_insert(self.rows.len().saturating_sub(1));
    }

    /// Tables get fixed columns sized to their content, and scroll horizontally when they
    /// do not fit (§10.2) rather than being reflowed into unreadable soup.
    fn table(
        &mut self,
        node: NodeId,
        head: &[sem_core::Row],
        body: &[sem_core::Row],
        indent: usize,
        width: usize,
    ) {
        let all: Vec<&sem_core::Row> = head.iter().chain(body.iter()).collect();
        if all.is_empty() {
            return;
        }
        let columns = all.iter().map(|r| r.cells.len()).max().unwrap_or(0);
        if columns == 0 {
            return;
        }

        // Natural width per column, then shrink proportionally to fit.
        let mut widths: Vec<usize> = vec![0; columns];
        for row in &all {
            for (i, cell) in row.cells.iter().enumerate().take(columns) {
                widths[i] = widths[i].max(display_width(&cell.plain_text()).min(40));
            }
        }
        // Scale the *content* to fit, having first taken the gutters out of the budget —
        // scaling against a total that already includes them leaves the gutters to
        // overflow the pane. A gutter is `│` with a space either side, and the table's
        // outer rules cost two more cells.
        let gutter = 3;
        // `│ a │ b │` — a gutter between every pair, plus the two outer rules and their
        // padding.
        let chrome = |n: usize| gutter * n.saturating_sub(1) + 4;
        let mut gutter_total = chrome(columns);
        let natural: usize = widths.iter().sum();
        let available = width.saturating_sub(gutter_total);
        if natural > available && natural > 0 {
            let scale = available as f32 / natural as f32;
            for w in &mut widths {
                *w = ((*w as f32 * scale).floor() as usize).max(3);
            }
        }

        // A minimum-width column still has a minimum, so a table with more columns than
        // the pane has cells drops the trailing ones rather than overflowing. Truncation
        // is visible; overflow corrupts the frame.
        while widths.len() > 1 && widths.iter().sum::<usize>() + gutter_total > width {
            widths.pop();
            gutter_total = chrome(widths.len());
        }
        let columns = widths.len();

        // A cell may be missing entirely — a `colspan` row, a ragged export — and a rule
        // that stops halfway across is worse than an empty cell.
        let rule = |left: &str, mid: &str, right: &str, widths: &[usize]| -> String {
            let mut out = String::from(left);
            for (i, w) in widths.iter().enumerate() {
                if i > 0 {
                    out.push_str(mid);
                }
                out.push_str(&"─".repeat(w + 2));
            }
            out.push_str(right);
            out
        };

        let render_row = |row: &sem_core::Row, widths: &[usize]| -> Vec<LineSpan> {
            let mut spans = vec![LineSpan {
                text: sem_core::SafeText::sanitize("│ "),
                style: sem_core::Style::plain(),
                link: None,
            }];
            for (i, &cell_width) in widths.iter().enumerate() {
                if i > 0 {
                    spans.push(LineSpan {
                        text: sem_core::SafeText::sanitize(" │ "),
                        style: sem_core::Style::plain(),
                        link: None,
                    });
                }
                let Some(cell) = row.cells.get(i) else {
                    spans.push(LineSpan {
                        text: sem_core::SafeText::sanitize(" ".repeat(cell_width)),
                        style: sem_core::Style::plain(),
                        link: None,
                    });
                    continue;
                };
                let text = truncate_to_width(&cell.plain_text(), cell_width, "…");
                let padded = sem_text::pad_to_width(&text, cell_width);
                let style = if cell.header {
                    sem_core::Style {
                        bold: true,
                        ..sem_core::Style::plain()
                    }
                } else {
                    cell.spans
                        .first()
                        .map_or_else(sem_core::Style::plain, |s| s.style)
                };
                spans.push(LineSpan {
                    text: sem_core::SafeText::sanitize(padded),
                    style,
                    link: cell.spans.first().and_then(|s| s.link),
                });
            }
            spans.push(LineSpan {
                text: sem_core::SafeText::sanitize(" │"),
                style: sem_core::Style::plain(),
                link: None,
            });
            spans
        };

        let emit = |this: &mut Self, spans: Vec<LineSpan>| {
            let w: usize = spans.iter().map(LineSpan::width).sum();
            this.push(
                node,
                WrappedLine {
                    spans,
                    indent,
                    width: w + indent,
                },
                false,
                None,
            );
        };
        let line = |text: String| {
            vec![LineSpan {
                text: sem_core::SafeText::sanitize(text),
                style: sem_core::Style::plain(),
                link: None,
            }]
        };

        let _ = columns;
        emit(self, line(rule("┌", "┬", "┐", &widths)));
        for row in head {
            let spans = render_row(row, &widths);
            emit(self, spans);
        }
        if !head.is_empty() {
            // A heavier rule under the header: it is the one line in the grid that says
            // which way the table is read.
            emit(self, line(rule("╞", "╪", "╡", &widths)));
        }
        for row in body {
            let spans = render_row(row, &widths);
            emit(self, spans);
        }
        emit(self, line(rule("└", "┴", "┘", &widths)));
    }

    /// An image, either as reserved rows for the graphics layer or as alt text.
    fn image(
        &mut self,
        node: NodeId,
        alt: &sem_core::SafeText,
        caption: Option<&sem_core::SafeText>,
        dims: Option<(u32, u32)>,
        src: &sem_core::ResourceRef,
        indent: usize,
        width: usize,
    ) {
        let describable = !alt.is_blank();
        let label = if describable {
            format!("[IMAGE] {alt}")
        } else {
            match src {
                sem_core::ResourceRef::Unavailable { reason } => {
                    format!("[IMAGE unavailable: {reason}]")
                }
                _ => "[IMAGE]".to_string(),
            }
        };

        if self.opts.images
            && matches!(
                src,
                sem_core::ResourceRef::Remote(_) | sem_core::ResourceRef::Inline { .. }
            )
        {
            // Reserve rows for the graphics layer, sized to the image's aspect ratio and
            // capped so one image cannot take the screen (§12).
            // Exactly what the decoder will do with the real file, so the rows reserved
            // here and the rows the picture is placed into are the same number. An image
            // that declares no size gets a modest reservation, since guessing large and
            // being wrong leaves a hole.
            // The pane, not the text column: see `image_width`.
            let cols = u16::try_from(self.opts.image_width.max(width))
                .unwrap_or(u16::MAX)
                .max(1);
            let limit = (cols, self.opts.max_image_rows);
            let rows = dims.map_or(self.opts.max_image_rows.min(10), |d| {
                crate::images::fit_cells(d, self.opts.cell_px, limit).1
            });

            let first = self.rows.len();
            for i in 0..rows {
                let text = if i == 0 {
                    sem_core::SafeText::sanitize(&label)
                } else {
                    sem_core::SafeText::empty()
                };
                let w = display_width(text.as_str());
                self.rows.push(Row {
                    line: WrappedLine {
                        spans: vec![LineSpan {
                            text,
                            style: sem_core::Style {
                                italic: true,
                                ..sem_core::Style::plain()
                            },
                            link: None,
                        }],
                        indent,
                        width: w + indent,
                    },
                    node,
                    row_style: None,
                    is_heading: false,
                    image: None,
                });
            }
            if let Some(r) = self.rows.get_mut(first) {
                r.image = Some(ImageSlot { node, rows });
            }
        } else {
            // §12: without graphics, the alt text renders in a distinct style, in position.
            let spans = vec![sem_core::Span::styled(
                sem_core::SafeText::sanitize(&label),
                sem_core::Style {
                    italic: true,
                    ..sem_core::Style::plain()
                },
            )];
            for l in wrap_spans(&spans, WrapOptions::indented(width, indent, indent + 2)) {
                self.push(node, l, false, None);
            }
        }

        if let Some(c) = caption {
            if !c.is_blank() {
                let spans = vec![sem_core::Span::styled(
                    c.clone(),
                    sem_core::Style {
                        italic: true,
                        ..sem_core::Style::plain()
                    },
                )];
                for l in wrap_spans(&spans, WrapOptions::indented(width, indent + 2, indent + 2)) {
                    self.push(node, l, false, None);
                }
            }
        }
    }
}

fn status_style_for(level: StatusLevel) -> Style {
    // The palette is not available here, so this carries the *modifier* half of the
    // meaning and `row_to_line` patches the colour in.
    use ratatui::style::Modifier;
    match level {
        StatusLevel::Info => Style::default().add_modifier(Modifier::DIM),
        StatusLevel::Warning | StatusLevel::Truncation => {
            Style::default().add_modifier(Modifier::BOLD)
        }
        StatusLevel::Error => Style::default().add_modifier(Modifier::BOLD),
    }
}

/// `12:04`, `1:02:03`.
#[must_use]
pub fn format_duration(seconds: u32) -> String {
    let h = seconds / 3600;
    let m = (seconds % 3600) / 60;
    let s = seconds % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Scroll progress as a percentage (§22).
#[must_use]
pub fn scroll_percent(scroll: usize, height: usize, total: usize) -> u8 {
    if total <= height {
        return 100;
    }
    let max_scroll = total - height;
    let pct = (scroll.min(max_scroll) * 100) / max_scroll.max(1);
    pct.min(100) as u8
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
    use sem_core::{IdGen, Node, NodeKind, SafeText, SourceKind, Span};

    fn opts(width: usize) -> RenderOptions {
        RenderOptions {
            width,
            direction: sem_core::Direction::Ltr,
            bidi: false,
            show_all: false,
            image_width: 80,
            max_image_rows: 20,
            images: false,
            cell_px: DEFAULT_CELL_PX,
        }
    }

    /// Build a document from already-created children.
    ///
    /// Takes the same `IdGen` the children came from: minting root's id from a fresh
    /// generator would collide with a child's, and the anchor lookup would then resolve to
    /// whichever was marked first.
    fn doc_from(g: &mut IdGen, children: Vec<Node>) -> Document {
        let mut d = Document::empty(SourceKind::Html);
        d.root = Node::new(g.node(), NodeKind::Article { children });
        d
    }

    fn doc_with(children: Vec<Node>) -> Document {
        let mut g = IdGen::new();
        // Skip past any ids the children already used.
        let highest = children.iter().map(max_id).max().unwrap_or(0);
        for _ in 0..=highest {
            g.node();
        }
        doc_from(&mut g, children)
    }

    fn max_id(node: &Node) -> u64 {
        let mut m = node.id.get();
        node.walk(&mut |n| m = m.max(n.id.get()));
        m
    }

    fn text_of(rows: &[Row]) -> String {
        rows.iter()
            .map(|r| r.line.plain_text())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn para(g: &mut IdGen, s: &str) -> Node {
        Node::new(
            g.node(),
            NodeKind::Paragraph {
                spans: vec![Span::text(s)],
            },
        )
    }

    #[test]
    fn paragraphs_wrap_to_the_pane_width() {
        let mut g = IdGen::new();
        let doc = doc_with(vec![para(&mut g, &"word ".repeat(60))]);
        let mut cache = LayoutCache::new();
        let rows = cache.layout(&doc, &opts(40)).to_vec();
        assert!(rows.len() > 5);
        for r in &rows {
            assert!(r.line.width <= 40, "row too wide: {}", r.line.width);
        }
    }

    #[test]
    fn reading_order_survives_layout() {
        let mut g = IdGen::new();
        let doc = doc_with(vec![
            para(&mut g, "first"),
            Node::new(
                g.node(),
                NodeKind::Image {
                    src: sem_core::ResourceRef::Unavailable {
                        reason: SafeText::sanitize("x"),
                    },
                    alt: SafeText::sanitize("a diagram"),
                    caption: None,
                    dims: None,
                },
            ),
            para(&mut g, "second"),
        ]);
        let mut cache = LayoutCache::new();
        let text = text_of(cache.layout(&doc, &opts(60)));
        let a = text.find("first").unwrap();
        let img = text.find("a diagram").unwrap();
        let b = text.find("second").unwrap();
        assert!(
            a < img && img < b,
            "the image must stay between the paragraphs"
        );
    }

    #[test]
    fn headings_are_marked_and_prefixed() {
        let mut g = IdGen::new();
        let doc = doc_with(vec![
            Node::new(
                g.node(),
                NodeKind::Heading {
                    level: 1,
                    spans: vec![Span::text("Title")],
                },
            ),
            para(&mut g, "body"),
        ]);
        let mut cache = LayoutCache::new();
        let rows = cache.layout(&doc, &opts(60)).to_vec();
        let heading = rows.iter().find(|r| r.is_heading).expect("a heading row");
        assert!(
            heading.line.plain_text().starts_with("# "),
            "level must be visible without colour"
        );
        assert!(heading.line.plain_text().contains("Title"));
    }

    #[test]
    fn lists_get_markers_and_hanging_indents() {
        let mut g = IdGen::new();
        let items: Vec<Node> = ["alpha beta gamma delta epsilon zeta eta theta", "short"]
            .iter()
            .map(|t| {
                let p = para(&mut g, t);
                Node::new(g.node(), NodeKind::ListItem { children: vec![p] })
            })
            .collect();
        let doc = doc_with(vec![Node::new(
            g.node(),
            NodeKind::List {
                ordered: true,
                start: 3,
                items,
            },
        )]);

        let mut cache = LayoutCache::new();
        let rows = cache.layout(&doc, &opts(24)).to_vec();
        let text = text_of(&rows);
        assert!(
            text.contains("3. alpha"),
            "ordered lists must start where the source says"
        );
        assert!(text.contains("4. short"));
        // The wrapped continuation is indented past the marker.
        let continuation = rows
            .iter()
            .find(|r| r.line.plain_text().trim_start().starts_with("epsilon") || r.line.indent > 0);
        assert!(continuation.is_some());
    }

    #[test]
    fn code_blocks_are_not_reflowed() {
        let mut g = IdGen::new();
        let code =
            "fn main() {\n    let a_very_long_variable_name = compute_something(x, y, z);\n}";
        let doc = doc_with(vec![Node::new(
            g.node(),
            NodeKind::Code {
                lang: Some("rust".into()),
                text: SafeText::sanitize(code),
            },
        )]);
        let mut cache = LayoutCache::new();
        let text = text_of(cache.layout(&doc, &opts(30)));
        assert!(
            text.contains("a_very_long_variable_name"),
            "code must not be wrapped mid-token"
        );
        assert!(text.contains("(rust)"));
        assert!(text.contains("    let"), "indentation must survive");
    }

    #[test]
    fn tables_render_with_aligned_columns() {
        let mut g = IdGen::new();
        let head = vec![sem_core::Row {
            cells: vec![
                sem_core::Cell::header(vec![Span::text("Name")]),
                sem_core::Cell::header(vec![Span::text("Value")]),
            ],
        }];
        let body = vec![sem_core::Row {
            cells: vec![
                sem_core::Cell::new(vec![Span::text("alpha")]),
                sem_core::Cell::new(vec![Span::text("1")]),
            ],
        }];
        let doc = doc_with(vec![Node::new(
            g.node(),
            NodeKind::Table {
                caption: Some(SafeText::sanitize("A table")),
                head,
                body,
            },
        )]);
        let mut cache = LayoutCache::new();
        let text = text_of(cache.layout(&doc, &opts(60)));
        assert!(text.contains("A table"));
        assert!(text.contains("Name"));
        assert!(text.contains("alpha"));
        assert!(text.contains('─'), "a header rule separates head from body");
    }

    #[test]
    fn a_wide_table_is_narrowed_rather_than_overflowing() {
        let mut g = IdGen::new();
        let cells: Vec<sem_core::Cell> = (0..8)
            .map(|i| sem_core::Cell::new(vec![Span::text(format!("column value {i}"))]))
            .collect();
        let doc = doc_with(vec![Node::new(
            g.node(),
            NodeKind::Table {
                caption: None,
                head: vec![],
                body: vec![sem_core::Row { cells }],
            },
        )]);
        let mut cache = LayoutCache::new();
        for r in cache.layout(&doc, &opts(40)) {
            assert!(r.line.width <= 44, "table row overflowed: {}", r.line.width);
        }
    }

    #[test]
    fn media_is_described_never_played() {
        let mut g = IdGen::new();
        let doc = doc_with(vec![Node::new(
            g.node(),
            NodeKind::Media {
                kind: sem_core::MediaKind::Video,
                src: None,
                poster: None,
                title: SafeText::sanitize("A talk"),
                duration: Some(724),
            },
        )]);
        let mut cache = LayoutCache::new();
        let text = text_of(cache.layout(&doc, &opts(60)));
        assert!(text.contains("[video: A talk · 12:04"), "got {text:?}");
        assert!(text.contains("press o"));
    }

    #[test]
    fn images_without_graphics_render_as_alt_text_in_position() {
        let mut g = IdGen::new();
        let doc = doc_with(vec![Node::new(
            g.node(),
            NodeKind::Image {
                src: sem_core::ResourceRef::Remote(
                    url::Url::parse("https://a.test/i.png").unwrap(),
                ),
                alt: SafeText::sanitize("ownership diagram"),
                caption: Some(SafeText::sanitize("Figure 1")),
                dims: None,
            },
        )]);
        let mut cache = LayoutCache::new();
        let text = text_of(cache.layout(&doc, &opts(60)));
        assert!(text.contains("[IMAGE] ownership diagram"));
        assert!(text.contains("Figure 1"));
    }

    #[test]
    fn images_with_graphics_reserve_rows_sized_to_the_aspect_ratio() {
        let mut g = IdGen::new();
        let doc = doc_with(vec![Node::new(
            g.node(),
            NodeKind::Image {
                src: sem_core::ResourceRef::Remote(
                    url::Url::parse("https://a.test/i.png").unwrap(),
                ),
                alt: SafeText::sanitize("wide banner"),
                caption: None,
                dims: Some((800, 200)),
            },
        )]);
        let mut cache = LayoutCache::new();
        let o = RenderOptions {
            images: true,
            cell_px: DEFAULT_CELL_PX,
            ..opts(60)
        };
        let rows = cache.layout(&doc, &o).to_vec();
        let slot = rows
            .iter()
            .find_map(|r| r.image.clone())
            .expect("an image slot");
        // 4:1 aspect at 60 cells wide is about 8 rows once cell aspect is accounted for.
        assert!(slot.rows >= 2 && slot.rows <= 20, "got {} rows", slot.rows);
    }

    #[test]
    fn one_image_can_never_take_the_whole_screen() {
        // §12: capped at a configurable max height.
        let mut g = IdGen::new();
        let doc = doc_with(vec![Node::new(
            g.node(),
            NodeKind::Image {
                src: sem_core::ResourceRef::Remote(
                    url::Url::parse("https://a.test/i.png").unwrap(),
                ),
                alt: SafeText::empty(),
                caption: None,
                dims: Some((100, 10_000)),
            },
        )]);
        let mut cache = LayoutCache::new();
        let o = RenderOptions {
            images: true,
            cell_px: DEFAULT_CELL_PX,
            image_width: 80,
            max_image_rows: 6,
            ..opts(60)
        };
        let slot = cache
            .layout(&doc, &o)
            .iter()
            .find_map(|r| r.image.clone())
            .expect("an image slot");
        assert_eq!(slot.rows, 6);
    }

    #[test]
    fn the_truncation_banner_reads_as_a_boundary() {
        let mut g = IdGen::new();
        let doc = doc_with(vec![Node::new(
            g.node(),
            NodeKind::Status {
                level: StatusLevel::Truncation,
                message: SafeText::sanitize("Content continues after login"),
            },
        )]);
        let mut cache = LayoutCache::new();
        let text = text_of(cache.layout(&doc, &opts(70)));
        assert!(text.contains("Content continues after login"));
        assert!(
            text.contains("────"),
            "the banner must read as a rule, not as prose"
        );
    }

    #[test]
    fn the_cache_is_reused_until_the_width_changes() {
        let mut g = IdGen::new();
        let doc = doc_with(vec![para(&mut g, &"word ".repeat(100))]);
        let mut cache = LayoutCache::new();

        let first = cache.layout(&doc, &opts(40)).len();
        let second = cache.layout(&doc, &opts(40)).len();
        assert_eq!(first, second);

        // A resize must invalidate it.
        let narrow = cache.layout(&doc, &opts(20)).len();
        assert!(narrow > first, "narrower width must produce more rows");
    }

    #[test]
    fn cache_invalidation_is_explicit_and_effective() {
        let mut g = IdGen::new();
        let doc = doc_with(vec![para(&mut g, "text")]);
        let mut cache = LayoutCache::new();
        cache.layout(&doc, &opts(40));
        assert!(!cache.is_empty());
        cache.invalidate();
        assert!(cache.is_empty());
    }

    #[test]
    fn show_all_appends_the_filtered_content() {
        let mut g = IdGen::new();
        let mut doc = doc_with(vec![para(&mut g, "real content")]);
        doc.rejected = vec![Node::new(
            g.node(),
            NodeKind::Raw {
                text: SafeText::sanitize("removed advertisement"),
            },
        )];

        let mut cache = LayoutCache::new();
        assert!(!text_of(cache.layout(&doc, &opts(60))).contains("removed advertisement"));

        let shown = RenderOptions {
            show_all: true,
            ..opts(60)
        };
        let text = text_of(cache.layout(&doc, &shown));
        assert!(text.contains("removed advertisement"));
        assert!(text.contains("Content removed by the filter"));
    }

    #[test]
    fn only_the_visible_window_is_materialised() {
        // The virtualization requirement (§10.4).
        let mut g = IdGen::new();
        let children: Vec<Node> = (0..2_000)
            .map(|i| para(&mut g, &format!("paragraph {i}")))
            .collect();
        let doc = doc_with(children);
        let mut cache = LayoutCache::new();
        let total = cache.layout(&doc, &opts(60)).len();
        assert!(total > 2_000);

        let palette = Palette::dark();
        let window = cache.window(1_000, 30, &palette, None);
        assert_eq!(
            window.len(),
            30,
            "only the viewport is converted, whatever the length"
        );
    }

    #[test]
    fn the_window_clamps_at_the_end_of_the_document() {
        let mut g = IdGen::new();
        let doc = doc_with(vec![para(&mut g, "one"), para(&mut g, "two")]);
        let mut cache = LayoutCache::new();
        let total = cache.layout(&doc, &opts(60)).len();
        let palette = Palette::dark();
        assert!(cache.window(total + 100, 30, &palette, None).is_empty());
        assert!(cache.window(0, 10_000, &palette, None).len() <= total);
    }

    #[test]
    fn nodes_are_findable_by_row_for_anchor_scrolling() {
        let mut g = IdGen::new();
        let target = para(&mut g, "the anchor target");
        let target_id = target.id;
        let mut children: Vec<Node> = (0..20)
            .map(|i| para(&mut g, &format!("filler {i}")))
            .collect();
        children.insert(10, target);
        let doc = doc_with(children);

        let mut cache = LayoutCache::new();
        cache.layout(&doc, &opts(60));
        let row = cache
            .row_of(target_id)
            .expect("the anchored node must have a row");
        assert!(row > 5);
        assert_eq!(cache.node_at(row), Some(target_id));
    }

    #[test]
    fn an_image_is_found_from_any_row_it_covers() {
        // A slot marks only its first row, but a click lands wherever the pointer was.
        let mut g = IdGen::new();
        let doc = doc_with(vec![
            para(&mut g, "before"),
            Node::new(
                g.node(),
                NodeKind::Image {
                    src: sem_core::ResourceRef::Remote(
                        url::Url::parse("https://a.test/i.png").unwrap(),
                    ),
                    alt: SafeText::sanitize("A diagram"),
                    caption: None,
                    dims: Some((800, 400)),
                },
            ),
            para(&mut g, "after"),
        ]);
        let mut cache = LayoutCache::new();
        let o = RenderOptions {
            images: true,
            image_width: 80,
            max_image_rows: 12,
            cell_px: DEFAULT_CELL_PX,
            ..opts(40)
        };
        cache.layout(&doc, &o);

        let (top, slot) = cache
            .rows()
            .iter()
            .enumerate()
            .find_map(|(i, r)| r.image.clone().map(|s| (i, s)))
            .expect("an image slot");
        assert!(slot.rows > 1, "the fixture needs a multi-row image");
        assert!(top > 0, "there is text above it");

        // Every row the picture covers finds it; the rows either side do not.
        for row in top..top + slot.rows as usize {
            assert_eq!(
                cache.image_at(row).map(|(t, _)| t),
                Some(top),
                "row {row} is inside the image"
            );
        }
        assert!(cache.image_at(top - 1).is_none(), "the row above is text");
        assert!(cache.image_at(top + slot.rows as usize).is_none());
    }

    #[test]
    fn only_images_in_the_window_are_reported_for_decoding() {
        // §12: lazy decode is a memory requirement, not an optimization.
        let mut g = IdGen::new();
        let mut children = Vec::new();
        for i in 0..50 {
            children.push(para(&mut g, &format!("paragraph {i}")));
            children.push(Node::new(
                g.node(),
                NodeKind::Image {
                    src: sem_core::ResourceRef::Remote(
                        url::Url::parse(&format!("https://a.test/{i}.png")).unwrap(),
                    ),
                    alt: SafeText::empty(),
                    caption: None,
                    dims: Some((100, 100)),
                },
            ));
        }
        let doc = doc_with(children);
        let mut cache = LayoutCache::new();
        let o = RenderOptions {
            images: true,
            cell_px: DEFAULT_CELL_PX,
            image_width: 80,
            max_image_rows: 4,
            ..opts(60)
        };
        let total = cache.layout(&doc, &o).len();

        let visible = cache.visible_images(0, 20);
        assert!(!visible.is_empty());
        assert!(
            visible.len() < 10,
            "only nearby images should be decoded, got {}",
            visible.len()
        );
        assert!(total > 100);
    }

    #[test]
    fn search_matches_are_highlighted_within_their_span() {
        let mut g = IdGen::new();
        let doc = doc_with(vec![para(&mut g, "ownership and borrowing and ownership")]);
        let mut cache = LayoutCache::new();
        cache.layout(&doc, &opts(80));
        let palette = Palette::dark();
        let highlight = Highlight {
            query: "ownership".into(),
            ..Highlight::default()
        };
        let lines = cache.window(0, 10, &palette, Some(&highlight));
        let highlighted: usize = lines
            .iter()
            .flat_map(|l| &l.spans)
            .filter(|s| {
                s.style.bg == palette.match_style().bg && palette.match_style().bg.is_some()
            })
            .count();
        assert!(highlighted >= 2, "both occurrences must be marked");
    }

    #[test]
    fn rtl_documents_are_reordered_when_enabled() {
        let mut g = IdGen::new();
        let doc = doc_with(vec![para(&mut g, "مرحبا بالعالم")]);
        let mut cache = LayoutCache::new();

        let logical = text_of(cache.layout(&doc, &opts(40))).trim().to_string();
        cache.invalidate();
        let rtl = RenderOptions {
            bidi: true,
            direction: sem_core::Direction::Rtl,
            ..opts(40)
        };
        let visual = text_of(cache.layout(&doc, &rtl)).trim().to_string();
        assert_ne!(logical, visual, "RTL text must be reordered for display");
    }

    #[test]
    fn an_empty_document_lays_out_without_panicking() {
        let doc = doc_with(vec![]);
        let mut cache = LayoutCache::new();
        let rows = cache.layout(&doc, &opts(60));
        assert!(rows.is_empty() || rows.len() < 3);
    }

    #[test]
    fn a_one_column_terminal_does_not_hang() {
        let mut g = IdGen::new();
        let doc = doc_with(vec![para(&mut g, "some text that must wrap somehow")]);
        let mut cache = LayoutCache::new();
        let rows = cache.layout(&doc, &opts(1));
        assert!(!rows.is_empty());
        assert!(rows.len() < 500);
    }

    #[test]
    fn duration_formatting() {
        assert_eq!(format_duration(724), "12:04");
        assert_eq!(format_duration(59), "0:59");
        assert_eq!(format_duration(3_723), "1:02:03");
    }

    #[test]
    fn scroll_percentage_is_sane_at_the_edges() {
        assert_eq!(scroll_percent(0, 20, 100), 0);
        assert_eq!(scroll_percent(80, 20, 100), 100);
        assert_eq!(scroll_percent(40, 20, 100), 50);
        assert_eq!(
            scroll_percent(0, 50, 10),
            100,
            "a document that fits is fully read"
        );
    }

    #[test]
    fn conversations_render_with_speaker_attribution() {
        let mut g = IdGen::new();
        let turns = vec![
            sem_core::Turn {
                speaker: Some(SafeText::sanitize("Ada")),
                timestamp: Some(SafeText::sanitize("10:00")),
                children: vec![para(&mut g, "First point.")],
            },
            sem_core::Turn {
                speaker: Some(SafeText::sanitize("Alan")),
                timestamp: None,
                children: vec![para(&mut g, "Second point.")],
            },
        ];
        let doc = doc_with(vec![Node::new(g.node(), NodeKind::Conversation { turns })]);
        let mut cache = LayoutCache::new();
        let text = text_of(cache.layout(&doc, &opts(60)));
        assert!(text.contains("Ada"));
        assert!(text.contains("10:00"));
        assert!(text.find("Ada").unwrap() < text.find("First point").unwrap());
        assert!(text.find("First point").unwrap() < text.find("Alan").unwrap());
    }

    #[test]
    fn a_click_finds_the_link_under_it() {
        let mut g = IdGen::new();
        let link = g.link();
        let node = Node::new(
            g.node(),
            NodeKind::Paragraph {
                spans: vec![
                    sem_core::Span::text("Read "),
                    sem_core::Span::text("Learn more").with_link(link),
                    sem_core::Span::text(" today"),
                ],
            },
        );
        let doc = doc_with(vec![node]);
        let mut cache = LayoutCache::new();
        cache.layout(&doc, &opts(80));

        let row = cache
            .rows()
            .iter()
            .position(|r| r.line.plain_text().contains("Learn more"))
            .expect("the paragraph is laid out");

        // "Read " is columns 0..5, "Learn more" is 5..15, " today" follows.
        assert_eq!(cache.link_at(row, 0), None, "before the link");
        assert_eq!(cache.link_at(row, 4), None, "still before the link");
        assert_eq!(cache.link_at(row, 5), Some(link), "first cell of the link");
        assert_eq!(cache.link_at(row, 14), Some(link), "last cell of the link");
        assert_eq!(cache.link_at(row, 15), None, "just past the link");
        assert_eq!(cache.link_at(row, 500), None, "past the end of the row");
        assert_eq!(
            cache.link_at(9_999, 5),
            None,
            "past the end of the document"
        );
    }

    #[test]
    fn a_click_accounts_for_indentation() {
        // A list item's text starts past its marker, and a click has to be measured from
        // the left edge of the pane, not the left edge of the text.
        let mut g = IdGen::new();
        let link = g.link();
        let item = Node::new(
            g.node(),
            NodeKind::ListItem {
                children: vec![Node::new(
                    g.node(),
                    NodeKind::Paragraph {
                        spans: vec![sem_core::Span::text("Linked item").with_link(link)],
                    },
                )],
            },
        );
        let doc = doc_with(vec![Node::new(
            g.node(),
            NodeKind::List {
                ordered: true,
                start: 1,
                items: vec![item],
            },
        )]);
        let mut cache = LayoutCache::new();
        cache.layout(&doc, &opts(40));
        let row = cache
            .rows()
            .iter()
            .position(|r| r.line.plain_text().contains("Linked item"))
            .expect("the item is laid out");

        // The marker "1. " is three cells; the link starts after it.
        assert_eq!(cache.link_at(row, 0), None, "the marker is not the link");
        assert_eq!(cache.link_at(row, 3), Some(link));
    }

    #[test]
    fn blank_rows_are_never_doubled() {
        let mut g = IdGen::new();
        let doc = doc_with(vec![
            para(&mut g, "a"),
            para(&mut g, "b"),
            para(&mut g, "c"),
        ]);
        let mut cache = LayoutCache::new();
        let rows = cache.layout(&doc, &opts(60)).to_vec();
        for pair in rows.windows(2) {
            assert!(
                !(pair[0].line.is_empty() && pair[1].line.is_empty()),
                "doubled blank rows read as a break the author did not write"
            );
        }
    }
}
