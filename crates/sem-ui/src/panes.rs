//! Drawing the three panes and the two bars (§10.1).
//!
//! The right pane is **controls only**: inputs on top, links and actions below. Neither
//! ever holds reading content, and the reading stream never holds a control. That
//! separation is the whole point of the stable frame — the user learns one geography and
//! keeps it on every page.

use crate::render::{scroll_percent, Highlight, LayoutCache};
use crate::theme::Palette;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use ratatui::Frame;
use sem_core::{Document, FieldKind, Form, LinkRef};
use sem_engine::{Engine, Focus};
use sem_text::truncate_to_width;
// `write!` into a `String` never fails; the results are discarded deliberately.
use std::fmt::Write as _;

/// Draw the title bar: title · host · pattern badge · tab indicators.
pub fn title_bar(f: &mut Frame<'_>, area: Rect, engine: &Engine, palette: &Palette) {
    if area.height == 0 {
        return;
    }
    let doc = engine.document();
    let mut spans: Vec<Span<'static>> = Vec::new();

    let title = doc.map_or_else(|| engine.tab().display_title(), Document::display_title);
    spans.push(Span::styled(
        truncate_to_width(&title, (area.width as usize).saturating_sub(30).max(8), "…"),
        palette.bar_style().add_modifier(Modifier::BOLD),
    ));

    if let Some(host) = doc.and_then(|d| d.url.as_ref()).map(sem_net::display_host) {
        if !host.is_empty() {
            spans.push(Span::styled("  ·  ", palette.bar_style()));
            spans.push(Span::styled(host, palette.bar_style()));
        }
    }

    // The pattern badge tells the user what the browser thinks this page *is*.
    if let Some(d) = doc {
        spans.push(Span::styled("  ", palette.bar_style()));
        spans.push(Span::styled(
            format!("[{}]", d.pattern.badge()),
            palette.bar_style().fg(palette.heading),
        ));
        // A lookalike domain is a security warning, not decoration (§23.5).
        if let Some(u) = &d.url {
            if engine.settings.privacy.homograph_warnings {
                if let Some(w) = sem_net::check_homograph(u) {
                    spans.push(Span::styled("  ", palette.bar_style()));
                    spans.push(Span::styled(
                        format!("⚠ lookalike domain ({})", w.punycode),
                        palette.bar_style().patch(palette.error_style()),
                    ));
                }
            }
        }
    }

    // Tab indicators, right-aligned.
    let tabs = tab_indicator(engine);
    let used: usize = spans
        .iter()
        .map(|s| sem_text::display_width(&s.content))
        .sum();
    let pad = (area.width as usize).saturating_sub(used + sem_text::display_width(&tabs));
    spans.push(Span::styled(" ".repeat(pad), palette.bar_style()));
    spans.push(Span::styled(tabs, palette.bar_style()));

    f.render_widget(
        Paragraph::new(Line::from(spans)).style(palette.bar_style()),
        area,
    );
}

/// `▌1 2 ●3 4▐` — compact enough to fit, explicit about which tab is active.
#[must_use]
pub fn tab_indicator(engine: &Engine) -> String {
    if engine.tabs.len() <= 1 {
        return String::new();
    }
    let mut out = String::new();
    for (i, tab) in engine.tabs.iter().enumerate() {
        out.push(' ');
        if i == engine.active {
            out.push('●');
        } else if tab.suspended {
            out.push('○');
        }
        out.push_str(&(i + 1).to_string());
    }
    out.push(' ');
    out
}

/// Draw the reading stream.
pub fn content_pane(
    f: &mut Frame<'_>,
    area: Rect,
    engine: &Engine,
    cache: &LayoutCache,
    palette: &Palette,
    scroll: usize,
) {
    let focused = engine.focus == Focus::Content;
    let block = pane_block("CONTENT", focused, palette, !engine.tabs.is_empty());
    let inner = block.inner(area);
    f.render_widget(block, area);

    if inner.height == 0 || inner.width == 0 {
        return;
    }

    // A suspended tab shows why, and how to get its content back (§20).
    if engine.tab().suspended {
        let msg = Paragraph::new(vec![
            Line::from(""),
            Line::from(Span::styled(
                sem_engine::Tab::suspended_message(),
                palette.dim_style(),
            )),
        ])
        .alignment(Alignment::Center);
        f.render_widget(msg, inner);
        return;
    }

    if engine.document().is_none() {
        let msg = if engine.loading {
            "Loading…"
        } else {
            "Nothing loaded. Press go to open a page, or ? for help."
        };
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(msg, palette.dim_style())))
                .alignment(Alignment::Center),
            inner,
        );
        return;
    }

    let highlight = engine.tab().find_query.as_ref().map(|q| Highlight {
        query: q.clone(),
        current: engine.tab().find_index,
        focused_link: if engine.focus == Focus::Links {
            engine.focused_link_id()
        } else {
            None
        },
        ..Highlight::default()
    });
    let highlight = highlight.or_else(|| {
        engine.focused_link_id().map(|id| Highlight {
            focused_link: Some(id),
            ..Highlight::default()
        })
    });
    // The picker draws over everything else: while it is open it is the only thing the
    // user is looking at.
    let highlight = if engine.zap.is_some() {
        let mut h = highlight.unwrap_or_default();
        h.zap_nodes = engine.zap_affected().into_iter().collect();
        Some(h)
    } else {
        highlight
    };

    // Virtualized: only the visible rows are converted (§10.4).
    let lines = cache.window(scroll, inner.height as usize, palette, highlight.as_ref());
    f.render_widget(Paragraph::new(lines).style(palette.body()), inner);
}

/// Draw the inputs panel (§13.2).
pub fn inputs_pane(
    f: &mut Frame<'_>,
    area: Rect,
    engine: &Engine,
    palette: &Palette,
    marquee: usize,
) {
    let focused = engine.focus == Focus::Inputs;
    let block = pane_block("INPUTS", focused, palette, true);
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }

    let Some(doc) = engine.document() else {
        return;
    };
    // A form promoted into the content pane does not also appear here (§13.3). The
    // document index travels with it: `selected_form` indexes `doc.forms`, and comparing
    // it against a position in the filtered list highlights the wrong group on any page
    // that has a promoted form and others besides.
    let forms: Vec<(usize, &Form)> = doc
        .forms
        .iter()
        .enumerate()
        .filter(|(_, form)| form.placement != sem_core::InputPlacement::PrimaryContent)
        .collect();

    if forms.is_empty() {
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "No inputs on this page.",
                palette.dim_style(),
            ))),
            inner,
        );
        return;
    }

    let width = inner.width as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();

    for (fi, form) in forms.iter().copied() {
        let selected_group = fi == engine.selected_form;
        // The header is selected in its own right, so it can be arrowed onto and expanded.
        let header_selected = selected_group && engine.selected_field.is_none();
        lines.push(form_header(
            form,
            header_selected,
            focused,
            engine,
            palette,
            width,
            marquee,
        ));

        if !form.expanded {
            continue;
        }
        for (xi, field) in form.visible_fields().enumerate() {
            let selected = selected_group && focused && Some(xi) == engine.selected_field;
            lines.extend(field_lines(
                field, selected, palette, width, engine, marquee,
            ));
        }
        // Submit buttons.
        for button in &form.submits {
            if button.label.is_blank() {
                continue;
            }
            let style = if selected_group && focused {
                palette.input_active_style()
            } else {
                palette.input_style()
            };
            lines.push(Line::from(vec![
                Span::raw("    "),
                Span::styled(format!("[ {} ]", button.label), style),
            ]));
        }
        lines.push(Line::from(""));
    }

    f.render_widget(Paragraph::new(lines).style(palette.body()), inner);
}

/// `▼ Login   ~0.91` / `▶ Search`.
fn form_header(
    form: &Form,
    selected: bool,
    pane_focused: bool,
    engine: &Engine,
    palette: &Palette,
    width: usize,
    marquee: usize,
) -> Line<'static> {
    let marker = if form.expanded { "▼" } else { "▶" };
    let label = form.display_label();
    let badge = if engine.settings.show_confidence {
        format!("~{:.2}", form.intent.confidence)
    } else {
        String::new()
    };

    let mut style = Style::default()
        .fg(palette.input)
        .add_modifier(Modifier::BOLD);
    if selected && pane_focused {
        style = style.patch(palette.selection_style());
    }

    let room = width.saturating_sub(badge.len() + 1);
    let head = format!("{marker} {label}");
    let head = if selected && pane_focused && sem_text::display_width(&head) > room {
        sem_text::scroll_window(&head, room, marquee)
    } else {
        head
    };
    let pad = width.saturating_sub(sem_text::display_width(&head) + badge.len() + 1);
    Line::from(vec![
        Span::styled(head, style),
        Span::raw(" ".repeat(pad)),
        Span::styled(badge, palette.dim_style()),
    ])
}

/// One field's rows: label, value, and the confidence badge when it is weak.
fn field_lines(
    field: &sem_core::Field,
    selected: bool,
    palette: &Palette,
    width: usize,
    engine: &Engine,
    marquee: usize,
) -> Vec<Line<'static>> {
    let label = field.display_label();
    let label_width = 12.min(width / 3).max(6);
    // Field labels are the narrowest thing on screen and the most often cut off, so the
    // selected one scrolls to reveal the rest.
    let label_text = if selected && sem_text::display_width(&label) > label_width {
        sem_text::scroll_window(&label, label_width, marquee)
    } else {
        sem_text::pad_to_width(&truncate_to_width(&label, label_width, "…"), label_width)
    };

    // The value is masked for password fields by `display_value` itself, so no call site
    // can forget (§13.4).
    let value = field.display_value();
    let value_width = width.saturating_sub(label_width + 8).max(6);
    let shown = if value.is_empty() {
        field
            .placeholder
            .as_ref()
            .map(|p| truncate_to_width(p.as_str(), value_width, "…"))
            .unwrap_or_default()
    } else {
        truncate_to_width(&value, value_width, "…")
    };

    let value_style = if value.is_empty() {
        palette.dim_style()
    } else {
        palette.body()
    };
    let mut label_style = palette.input_style();
    if selected {
        label_style = label_style.patch(palette.selection_style());
    }

    let field_box = match field.kind {
        FieldKind::Checkbox | FieldKind::Radio | FieldKind::Select => shown.clone(),
        FieldKind::Textarea => format!("[{}]", sem_text::pad_to_width(&shown, value_width.min(20))),
        _ => format!("[{}]", sem_text::pad_to_width(&shown, value_width.min(20))),
    };

    let mut spans = vec![
        Span::raw("    "),
        Span::styled(label_text, label_style),
        Span::raw(" "),
        Span::styled(field_box, value_style),
    ];
    if field.required {
        spans.push(Span::styled(" *", palette.warning_style()));
    }
    // A low-confidence label is flagged so the user knows we guessed (§6.1).
    if engine.settings.show_confidence && field.label.is_low_confidence() {
        spans.push(Span::styled(
            format!("  {}", field.label.badge()),
            palette.dim_style(),
        ));
    }

    let mut lines = vec![Line::from(spans)];
    if selected {
        if let Some(help) = &field.help {
            lines.push(Line::from(vec![
                Span::raw("      "),
                Span::styled(
                    truncate_to_width(help.as_str(), width.saturating_sub(6), "…"),
                    palette.dim_style(),
                ),
            ]));
        }
    }
    lines
}

/// Draw the links / actions panel, or the outline for a `Document` (§7.2, §16).
pub fn links_pane(
    f: &mut Frame<'_>,
    area: Rect,
    engine: &Engine,
    palette: &Palette,
    marquee: usize,
) {
    let doc = engine.document();
    let use_outline = doc.is_some_and(|d| d.policy().sidebar == sem_core::SidebarFocus::Outline)
        && doc.is_some_and(|d| !d.outline.is_empty());

    let focused = engine.focus == Focus::Links;
    let title = if use_outline {
        "OUTLINE"
    } else {
        "LINKS / ACTIONS"
    };
    let block = pane_block(title, focused, palette, true);
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    let Some(doc) = doc else { return };
    let width = inner.width as usize;

    if use_outline {
        // A PDF or a structured document gets its table of contents here rather than a
        // links list, which §7.2 is explicit about.
        let lines: Vec<Line<'static>> = doc
            .outline
            .iter()
            .take(inner.height as usize)
            .map(|e| {
                let indent = "  ".repeat((e.level.saturating_sub(1) as usize).min(4));
                let page = e.page.map(|p| format!("  p{p}")).unwrap_or_default();
                Line::from(vec![
                    Span::raw(indent),
                    Span::styled(
                        truncate_to_width(e.title.as_str(), width.saturating_sub(8), "…"),
                        palette.body(),
                    ),
                    Span::styled(page, palette.dim_style()),
                ])
            })
            .collect();
        f.render_widget(Paragraph::new(lines), inner);
        return;
    }

    let links = engine.visible_links();
    if links.is_empty() {
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "No links on this page.",
                palette.dim_style(),
            ))),
            inner,
        );
        return;
    }

    // Scroll the list so the selection stays visible.
    let height = inner.height as usize;
    let visible_rows = height.saturating_sub(1).max(1);
    let start = if engine.selected_link >= visible_rows {
        engine.selected_link - visible_rows + 1
    } else {
        0
    };

    let mut rows: Vec<Line<'static>> = Vec::new();
    for (index, link) in links.iter().enumerate().skip(start).take(visible_rows) {
        let is_selected = index == engine.selected_link && focused;
        rows.push(link_line(
            index,
            link,
            is_selected,
            palette,
            width,
            engine,
            marquee,
        ));
    }

    // §16: a visible count of what is hidden.
    let hidden = doc.links.hidden_count();
    if hidden > 0 && !engine.tab().links_reveal_all {
        rows.push(Line::from(Span::styled(
            format!("… {hidden} more (press L)"),
            palette.dim_style(),
        )));
    }

    f.render_widget(Paragraph::new(rows), inner);
}

fn link_line(
    index: usize,
    link: &LinkRef,
    selected: bool,
    palette: &Palette,
    width: usize,
    engine: &Engine,
    marquee: usize,
) -> Line<'static> {
    let number = format!("{:>3} ", index + 1);
    let mut text_width = width.saturating_sub(number.len());

    // Off-site and flagged links carry a marker, because where a link *goes* is the
    // information the user needs before pressing Enter.
    let mut suffix = String::new();
    if link.homograph_warning && engine.settings.privacy.homograph_warnings {
        suffix.push_str(" ⚠");
    } else if link.off_site {
        suffix.push_str(" ↗");
    }
    if link.role == sem_core::LinkRole::Action {
        suffix.push_str(" ▸");
    }
    text_width = text_width
        .saturating_sub(sem_text::display_width(&suffix))
        .max(4);

    // The selected row scrolls rather than being cut off, so a long title can actually
    // be read. Only the selected one: a panel where every row moves is unreadable.
    let text = link.display_text();
    let label = if selected && sem_text::display_width(&text) > text_width {
        sem_text::scroll_window(&text, text_width, marquee)
    } else {
        truncate_to_width(&text, text_width, "…")
    };
    let style = if selected {
        palette.selection_style()
    } else if link.homograph_warning {
        palette.error_style()
    } else {
        palette.link_style()
    };

    Line::from(vec![
        Span::styled(number, palette.dim_style()),
        Span::styled(label, style),
        Span::styled(suffix, palette.dim_style()),
    ])
}

/// Draw the status line (§17): flags, progress, pending keys.
pub fn status_bar(
    f: &mut Frame<'_>,
    area: Rect,
    engine: &Engine,
    palette: &Palette,
    scroll: usize,
    viewport: usize,
    total_rows: usize,
    pending_keys: &str,
) {
    if area.height == 0 {
        return;
    }

    // While the picker is open the bar belongs to it. It shows the rule that pressing
    // Enter would write, which is the one thing the user cannot see anywhere else — the
    // highlight says *what* would go, and this says what would be remembered.
    if engine.zap.is_some() {
        let text = match engine.zap_preview() {
            Some((rule, _)) => {
                format!("ZAP  {rule}   j/k pick · h widen · l narrow · Enter hide · Esc cancel")
            }
            None => "ZAP  (no selector here — press h to widen)   Esc cancels".to_string(),
        };
        let style = engine.zap_preview().map_or_else(
            || palette.bar_style().patch(palette.warning_style()),
            |_| palette.bar_style().patch(palette.selection_style()),
        );
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                truncate_to_width(&text, area.width as usize, "…"),
                style,
            )))
            .style(palette.bar_style()),
            area,
        );
        return;
    }

    // A prompt or a message takes the whole bar.
    if let Some(msg) = &engine.message {
        let style = if msg.starts_with("Error") || msg.starts_with('!') {
            palette.bar_style().patch(palette.error_style())
        } else {
            palette.bar_style()
        };
        let text = truncate_to_width(msg.lines().next().unwrap_or(msg), area.width as usize, "…");
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(text, style))).style(palette.bar_style()),
            area,
        );
        return;
    }

    let mut parts: Vec<String> = Vec::new();

    if engine.loading {
        parts.push(engine.tab().load_state.label().to_string());
    }
    parts.extend(engine.status_flags());
    if total_rows > 0 {
        parts.push(format!("{}%", scroll_percent(scroll, viewport, total_rows)));
    }
    if let Some(q) = &engine.tab().find_query {
        let n = engine.count_matches(q);
        parts.push(format!("/{q} ({}/{n})", engine.tab().find_index + 1));
    }

    let mut spans: Vec<Span<'static>> = Vec::new();
    for (i, p) in parts.iter().filter(|p| !p.is_empty()).enumerate() {
        if i > 0 {
            spans.push(Span::styled(" · ", palette.bar_style()));
        }
        // Problems are styled as problems; everything else is neutral.
        let style = if p.contains("required")
            || p.contains("paywall")
            || p.contains("truncated")
            || p.contains("error")
        {
            palette.bar_style().patch(palette.warning_style())
        } else {
            palette.bar_style()
        };
        spans.push(Span::styled(p.clone(), style));
    }

    // The pending-key indicator (§19) sits at the right, where it does not move.
    if !pending_keys.is_empty() {
        let used: usize = spans
            .iter()
            .map(|s| sem_text::display_width(&s.content))
            .sum();
        let label = format!("pending: {pending_keys}");
        let pad = (area.width as usize).saturating_sub(used + label.len() + 1);
        spans.push(Span::styled(" ".repeat(pad), palette.bar_style()));
        spans.push(Span::styled(
            label,
            palette.bar_style().add_modifier(Modifier::BOLD),
        ));
    }

    f.render_widget(
        Paragraph::new(Line::from(spans)).style(palette.bar_style()),
        area,
    );
}

/// Draw the prompt line over the status bar.
pub fn prompt_bar(f: &mut Frame<'_>, area: Rect, prompt: &str, input: &str, palette: &Palette) {
    if area.height == 0 {
        return;
    }
    let width = area.width as usize;
    let available = width.saturating_sub(sem_text::display_width(prompt));
    let cursor = sem_text::TextCursor::new(input.to_string());
    let (shown, _col) = cursor.visible_window(available.saturating_sub(1));
    let line = Line::from(vec![
        Span::styled(
            prompt.to_string(),
            palette.bar_style().add_modifier(Modifier::BOLD),
        ),
        Span::styled(shown, palette.bar_style()),
        Span::styled("▏", palette.bar_style().add_modifier(Modifier::RAPID_BLINK)),
    ]);
    f.render_widget(Paragraph::new(line).style(palette.bar_style()), area);
}

/// Draw a modal overlay: help for a status flag, or a long message.
pub fn overlay(f: &mut Frame<'_>, area: Rect, title: &str, body: &str, palette: &Palette) {
    let w = (f32::from(area.width) * 0.7) as u16;
    let h = (f32::from(area.height) * 0.6) as u16;
    let rect = Rect {
        x: area.x + (area.width.saturating_sub(w)) / 2,
        y: area.y + (area.height.saturating_sub(h)) / 2,
        width: w.max(20).min(area.width),
        height: h.max(5).min(area.height),
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(palette.border_focused_style())
        .title(format!(" {title} "))
        .style(palette.body());
    let inner = block.inner(rect);
    f.render_widget(ratatui::widgets::Clear, rect);
    f.render_widget(block, rect);
    let lines: Vec<Line<'static>> = body
        .lines()
        .map(|l| Line::from(Span::styled(l.to_string(), palette.body())))
        .collect();
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

/// The frame for a full-screen image, and the rectangle its pixels go in.
///
/// The picture itself is drawn by the graphics layer *after* the frame is flushed, the
/// same as an inline one — this paints the chrome around it and clears the ground beneath,
/// so nothing of the page shows through the margins.
///
/// Returns the inner rectangle, so the caller can place the image in it.
pub fn image_viewer(
    f: &mut Frame<'_>,
    area: Rect,
    caption: &str,
    status: &str,
    palette: &Palette,
) -> Rect {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(palette.border_focused_style())
        .title(" IMAGE ")
        .style(palette.body());
    let inner = block.inner(area);
    f.render_widget(ratatui::widgets::Clear, area);
    f.render_widget(block, area);

    // One line of caption at the bottom, so the picture keeps the rest. Alt text is often
    // the only description of a diagram, and hiding it to gain a row would be a poor
    // trade on the one screen devoted to looking at the thing.
    if inner.height < 3 {
        return inner;
    }
    let bar = Rect {
        x: inner.x,
        y: inner.y + inner.height - 1,
        width: inner.width,
        height: 1,
    };
    let mut spans = vec![Span::styled(status.to_string(), palette.dim_style())];
    if !caption.is_empty() {
        spans.push(Span::styled("  ·  ", palette.dim_style()));
        spans.push(Span::styled(
            truncate_to_width(caption, usize::from(inner.width).saturating_sub(30), "…"),
            palette.body(),
        ));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), bar);

    Rect {
        height: inner.height - 1,
        ..inner
    }
}

/// Draw a vertical scrollbar down the right border of a pane.
///
/// On the border rather than inside it, so it costs no reading width. Drawn only when
/// there is something to scroll — a full-height thumb on a page that fits is decoration
/// that says nothing.
pub fn scrollbar(
    f: &mut Frame<'_>,
    area: Rect,
    palette: &Palette,
    position: usize,
    visible: usize,
    total: usize,
) {
    if total <= visible || area.height < 3 || area.width < 1 {
        return;
    }
    let track = area.height.saturating_sub(2) as usize;
    if track == 0 {
        return;
    }

    // Thumb length in proportion to how much of the document is on screen, with a floor of
    // one cell so it never vanishes on a very long page.
    let thumb = ((visible * track) / total).max(1).min(track);
    let scrollable = total.saturating_sub(visible);
    let travel = track.saturating_sub(thumb);
    // Rounded rather than truncated, so the thumb reaches the bottom of the track at the
    // bottom of the document instead of stopping one cell short.
    let offset = (position.min(scrollable) * travel + scrollable / 2)
        .checked_div(scrollable)
        .unwrap_or(0);

    let x = area.x + area.width.saturating_sub(1);
    for i in 0..track {
        let y = area.y + 1 + i as u16;
        let on = i >= offset && i < offset + thumb;
        let (glyph, style) = if on {
            ("█", palette.border_focused_style())
        } else {
            ("│", palette.dim_style())
        };
        f.buffer_mut()[(x, y)].set_symbol(glyph).set_style(style);
    }
}

/// One row of an open dropdown.
pub struct PickerRow<'a> {
    pub label: &'a str,
    /// Highlighted by the cursor.
    pub current: bool,
    /// Part of the field's current selection.
    pub chosen: bool,
}

/// An open `<select>`, drawn as a scrolling list (§13.2).
///
/// Scrolled to keep the cursor visible, because a country list is longer than any overlay
/// and a picker whose cursor runs off the bottom is worse than cycling in place.
pub fn picker_overlay(
    f: &mut Frame<'_>,
    area: Rect,
    title: &str,
    hint: &str,
    rows: &[PickerRow<'_>],
    cursor: usize,
    palette: &Palette,
) {
    let w = ((f32::from(area.width) * 0.6) as u16).clamp(24, area.width);
    let h = ((f32::from(area.height) * 0.7) as u16).clamp(5, area.height);
    let rect = Rect {
        x: area.x + (area.width.saturating_sub(w)) / 2,
        y: area.y + (area.height.saturating_sub(h)) / 2,
        width: w,
        height: h,
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(palette.border_focused_style())
        .title(format!(" {title} "))
        .style(palette.body());
    let inner = block.inner(rect);
    f.render_widget(ratatui::widgets::Clear, rect);
    f.render_widget(block, rect);
    if inner.height == 0 || inner.width == 0 {
        return;
    }

    let mut lines: Vec<Line<'static>> = vec![Line::from(Span::styled(
        hint.to_string(),
        palette.dim_style(),
    ))];

    let list_height = (inner.height as usize).saturating_sub(1);
    let start = cursor.saturating_sub(list_height.saturating_sub(1) / 2);
    let start = start.min(rows.len().saturating_sub(list_height));

    if rows.is_empty() {
        lines.push(Line::from(Span::styled(
            "No option matches.".to_string(),
            palette.dim_style(),
        )));
    }
    for (i, row) in rows.iter().enumerate().skip(start).take(list_height) {
        let mark = if row.chosen { "●" } else { "○" };
        let text = format!(" {mark} {}", row.label);
        let style = if i == cursor {
            palette.body().patch(palette.selection_style())
        } else {
            palette.body()
        };
        lines.push(Line::from(Span::styled(
            sem_text::pad_to_width(
                &truncate_to_width(&text, inner.width as usize, "…"),
                inner.width as usize,
            ),
            style,
        )));
    }

    f.render_widget(Paragraph::new(lines), inner);
}

/// Link hints (`f`), drawn as an overlay list.
pub fn hint_overlay(f: &mut Frame<'_>, area: Rect, engine: &Engine, palette: &Palette) {
    let links = engine.visible_links();
    let mut body = String::from("Type a number and press Enter, or Esc to cancel.\n\n");
    for (i, l) in links.iter().enumerate().take(60) {
        if !engine.hint_buffer.is_empty() && !(i + 1).to_string().starts_with(&engine.hint_buffer) {
            continue;
        }
        let _ = writeln!(body, "{:>3}  {}", i + 1, l.display_text());
    }
    let title = if engine.hint_buffer.is_empty() {
        "Link hints".to_string()
    } else {
        format!("Link hints — {}", engine.hint_buffer)
    };
    overlay(f, area, &title, &body, palette);
}

fn pane_block(title: &str, focused: bool, palette: &Palette, show_title: bool) -> Block<'static> {
    let style = if focused {
        palette.border_focused_style()
    } else {
        palette.border_style()
    };
    let mut block = Block::default().borders(Borders::ALL).border_style(style);
    if show_title {
        let marker = if focused { "▌" } else { " " };
        block = block.title(Span::styled(format!("{marker}{title} "), style));
    }
    block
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
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;
    use sem_config::{Keymap, Settings};
    use sem_engine::Engine;

    fn engine_with(html: &str) -> Engine {
        let mut e = Engine::new(Settings::default(), Keymap::default_validated());
        let u = url::Url::parse("https://example.test/page").unwrap();
        let parsed =
            sem_engine::parse_response(html.as_bytes(), Some(&u), Some("text/html"), &e.settings);
        let tab_id = e.tab().id;
        let req = sem_engine::LoadRequest {
            tab: tab_id,
            url: u.clone(),
            cache_mode: sem_net::CacheMode::Normal,
            post: None,
            referrer: None,
            restore_anchor: None,
            fragment: None,
        };
        e.tab_mut()
            .history
            .push(sem_engine::HistoryEntry::new(u, "t".into()));
        e.complete_load(tab_id, parsed, &req);
        e
    }

    /// Render a closure into a test terminal and return the visible text.
    fn draw(width: u16, height: u16, f: impl FnOnce(&mut Frame<'_>, Rect)) -> String {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                f(frame, area);
            })
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn the_title_bar_shows_title_host_and_pattern() {
        let e = engine_with(
            "<html><head><title>Rust Ownership</title></head><body><main><h1>Rust Ownership</h1>\
             <p>Some prose that makes this an article.</p><p>And more prose here.</p>\
             <p>And a third paragraph so it classifies.</p></main></body></html>",
        );
        let palette = Palette::dark();
        let out = draw(100, 1, |f, a| title_bar(f, a, &e, &palette));
        assert!(out.contains("Rust Ownership"), "got {out:?}");
        assert!(out.contains("example.test"), "got {out:?}");
        assert!(
            out.contains('['),
            "the pattern badge must be visible: {out:?}"
        );
    }

    #[test]
    fn the_content_pane_renders_the_reading_stream() {
        let e = engine_with("<main><h1>Heading</h1><p>Body paragraph text.</p></main>");
        let palette = Palette::dark();
        let mut cache = LayoutCache::new();
        let opts = crate::render::RenderOptions {
            width: 60,
            direction: sem_core::Direction::Ltr,
            bidi: false,
            show_all: false,
            image_width: 80,
            max_image_rows: 20,
            images: false,
            cell_px: crate::render::DEFAULT_CELL_PX,
        };
        cache.layout(e.document().unwrap(), &opts);
        let out = draw(70, 12, |f, a| content_pane(f, a, &e, &cache, &palette, 0));
        assert!(out.contains("Heading"));
        assert!(out.contains("Body paragraph"));
        assert!(out.contains("CONTENT"));
    }

    #[test]
    fn a_page_with_no_document_says_what_to_do() {
        let e = Engine::new(Settings::default(), Keymap::default_validated());
        let palette = Palette::dark();
        let cache = LayoutCache::new();
        let out = draw(70, 8, |f, a| content_pane(f, a, &e, &cache, &palette, 0));
        assert!(out.contains("Nothing loaded"), "got {out:?}");
    }

    #[test]
    fn a_suspended_tab_says_how_to_restore_it() {
        let mut e = engine_with("<main><p>content</p></main>");
        e.tab_mut().suspend();
        let palette = Palette::dark();
        let cache = LayoutCache::new();
        let out = draw(70, 8, |f, a| content_pane(f, a, &e, &cache, &palette, 0));
        assert!(out.contains("suspended"), "got {out:?}");
        assert!(out.contains("Enter"));
    }

    #[test]
    fn the_inputs_panel_shows_login_expanded_and_others_collapsed() {
        // §13.2, rendered.
        let e = engine_with(
            r#"<body>
                 <form action="/login" method="post"><label for="e">Email</label>
                   <input id="e" type="email" name="email"><input type="password" name="password">
                   <button type="submit">Sign in</button></form>
                 <form action="/subscribe" method="post"><label for="n">Your email</label>
                   <input id="n" type="email" name="e2"><button>Subscribe</button></form>
               </body>"#,
        );
        let palette = Palette::dark();
        let out = draw(40, 20, |f, a| inputs_pane(f, a, &e, &palette, 0));
        assert!(out.contains("▼ Login"), "Login must be expanded: {out:?}");
        assert!(out.contains("Email"), "an expanded group shows its fields");
        assert!(out.contains('▶'), "other groups must be collapsed: {out:?}");
    }

    #[test]
    fn password_values_are_masked_in_the_panel() {
        // Enough prose that the page is an Article, so the form stays a *control* in the
        // right pane rather than being promoted to content by the primary-action rule.
        let mut e = engine_with(
            r#"<body><main><h1>Sign in to continue</h1>
               <p>A paragraph of real content so this page is not a primary action.</p>
               <p>And a second paragraph, for the same reason.</p>
               <p>And a third, so the classifier is in no doubt at all about it.</p></main>
               <form action="/login" method="post"><label for="p">Password</label>
               <input id="p" type="password" name="p"><button>Sign in</button></form></body>"#,
        );
        let field = e.document().unwrap().forms[0].fields[0].id;
        e.set_field_value(field, "hunter2");
        let palette = Palette::dark();
        let out = draw(40, 12, |f, a| inputs_pane(f, a, &e, &palette, 0));
        assert!(
            !out.contains("hunter2"),
            "a password must never be drawn: {out:?}"
        );
        assert!(out.contains('•'), "it should be masked, not blank: {out:?}");
    }

    #[test]
    fn a_page_with_no_forms_says_so() {
        let e = engine_with("<main><p>Just prose.</p></main>");
        let palette = Palette::dark();
        let out = draw(40, 10, |f, a| inputs_pane(f, a, &e, &palette, 0));
        assert!(out.contains("No inputs"), "got {out:?}");
    }

    #[test]
    fn the_links_panel_numbers_links_and_counts_the_hidden_ones() {
        let e = engine_with(
            r#"<body><main><a href="/a">First article link</a><a href="/b">Second article link</a></main>
               <nav><a href="/n1">Nav one</a><a href="/n2">Nav two</a></nav></body>"#,
        );
        let palette = Palette::dark();
        let out = draw(40, 12, |f, a| links_pane(f, a, &e, &palette, 0));
        assert!(out.contains("First article"), "got {out:?}");
        assert!(
            out.contains("more (press L)"),
            "hidden links must be counted: {out:?}"
        );
    }

    #[test]
    fn a_document_pattern_gets_an_outline_instead_of_links() {
        // §7.2: never force webpage link semantics onto a document.
        let mut e = engine_with("<main><h1>One</h1><p>x</p><h2>Two</h2><p>y</p></main>");
        if let Some(d) = e.document_mut() {
            d.pattern = sem_core::PagePattern::Document;
        }
        let palette = Palette::dark();
        let out = draw(40, 12, |f, a| links_pane(f, a, &e, &palette, 0));
        assert!(out.contains("OUTLINE"), "got {out:?}");
        assert!(out.contains("One"));
        assert!(out.contains("Two"));
    }

    #[test]
    fn the_status_bar_reports_flags_and_progress() {
        let e = engine_with(
            r#"<body><div id="root"></div><script src="/a.js"></script>
               <noscript>Enable JavaScript</noscript></body>"#,
        );
        let palette = Palette::dark();
        let out = draw(100, 1, |f, a| {
            status_bar(f, a, &e, &palette, 0, 20, 100, "");
        });
        assert!(out.contains("JavaScript"), "got {out:?}");
        assert!(out.contains('%'), "scroll progress must be shown: {out:?}");
    }

    #[test]
    fn the_pending_key_indicator_appears() {
        // §19: a pending-key indicator in the status line.
        let e = engine_with("<main><p>x</p></main>");
        let palette = Palette::dark();
        let out = draw(100, 1, |f, a| {
            status_bar(f, a, &e, &palette, 0, 20, 100, "g");
        });
        assert!(out.contains("pending: g"), "got {out:?}");
    }

    #[test]
    fn the_prompt_bar_shows_the_prompt_and_input() {
        let palette = Palette::dark();
        let out = draw(60, 1, |f, a| {
            prompt_bar(f, a, "open: ", "https://example.test/", &palette);
        });
        assert!(out.contains("open: "), "got {out:?}");
        assert!(out.contains("example.test"), "got {out:?}");
    }

    #[test]
    fn a_long_prompt_input_scrolls_rather_than_overflowing() {
        let palette = Palette::dark();
        let long = format!("https://example.test/{}", "segment/".repeat(40));
        let out = draw(40, 1, |f, a| prompt_bar(f, a, "open: ", &long, &palette));
        assert_eq!(out.lines().next().unwrap().chars().count(), 40);
    }

    #[test]
    fn tab_indicators_mark_the_active_and_suspended_tabs() {
        let mut e = engine_with("<main><p>x</p></main>");
        assert_eq!(tab_indicator(&e), "", "one tab needs no indicator");
        e.tabs.push(sem_engine::Tab::new());
        e.tabs.push(sem_engine::Tab::new());
        e.tabs[2].suspended = true;
        let ind = tab_indicator(&e);
        assert!(ind.contains("●1"), "the active tab must be marked: {ind:?}");
        assert!(
            ind.contains("○3"),
            "a suspended tab must be marked: {ind:?}"
        );
    }

    #[test]
    fn the_overlay_draws_a_titled_box() {
        let palette = Palette::dark();
        let out = draw(60, 20, |f, a| {
            overlay(
                f,
                a,
                "JavaScript required",
                "The full explanation.",
                &palette,
            );
        });
        assert!(out.contains("JavaScript required"), "got {out:?}");
        assert!(out.contains("full explanation"));
    }

    #[test]
    fn hint_mode_lists_numbered_links() {
        let mut e =
            engine_with(r#"<main><a href="/a">Alpha link</a><a href="/b">Beta link</a></main>"#);
        e.hint_mode = true;
        let palette = Palette::dark();
        let out = draw(60, 20, |f, a| hint_overlay(f, a, &e, &palette));
        assert!(out.contains("Alpha link"), "got {out:?}");
        assert!(out.contains("Link hints"));
    }

    #[test]
    fn every_pane_survives_a_one_by_one_terminal() {
        // Never assume a size (§10.2). These must not panic.
        let e = engine_with("<main><p>x</p></main>");
        let palette = Palette::dark();
        let cache = LayoutCache::new();
        for (w, h) in [(1u16, 1u16), (2, 2), (5, 3), (200, 1)] {
            let _ = draw(w, h, |f, a| title_bar(f, a, &e, &palette));
            let _ = draw(w, h, |f, a| content_pane(f, a, &e, &cache, &palette, 0));
            let _ = draw(w, h, |f, a| inputs_pane(f, a, &e, &palette, 0));
            let _ = draw(w, h, |f, a| links_pane(f, a, &e, &palette, 0));
            let _ = draw(w, h, |f, a| status_bar(f, a, &e, &palette, 0, 1, 1, ""));
        }
    }

    #[test]
    fn cjk_content_does_not_overflow_the_pane() {
        let e =
            engine_with("<main><p>这是一个关于所有权的段落，它没有空格，必须正确换行。</p></main>");
        let palette = Palette::dark();
        let mut cache = LayoutCache::new();
        let opts = crate::render::RenderOptions {
            width: 30,
            direction: sem_core::Direction::Ltr,
            bidi: false,
            show_all: false,
            image_width: 80,
            max_image_rows: 20,
            images: false,
            cell_px: crate::render::DEFAULT_CELL_PX,
        };
        cache.layout(e.document().unwrap(), &opts);
        // The invariant that matters is the laid-out width: every row must fit inside the
        // pane's text area. Measuring the drawn buffer instead would double-count, because
        // a double-width glyph occupies two cells and the continuation cell has no symbol
        // of its own.
        for row in cache.rows() {
            assert!(
                row.line.width <= 30,
                "row overflowed the text width: {:?} ({} cells)",
                row.line.plain_text(),
                row.line.width
            );
        }

        // And the frame itself stays exactly as wide as the terminal.
        let out = draw(36, 12, |f, a| content_pane(f, a, &e, &cache, &palette, 0));
        for line in out.lines() {
            assert_eq!(
                line.chars().count(),
                36,
                "the frame must not wrap: {line:?}"
            );
        }
    }
}
