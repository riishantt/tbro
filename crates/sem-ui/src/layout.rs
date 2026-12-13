//! The stable frame (§10.1) and responsive behaviour (§10.2).
//!
//! ```text
//! ┌──────────────────────────────────────────────────────────────────────────────┐
//! │ TITLE BAR: page title · host · pattern badge · tab indicators                │
//! ├────────────────────────────────────────────┬─────────────────────────────────┤
//! │  CONTENT  (≈70%)                           │ INPUTS                          │
//! │                                            ├─────────────────────────────────┤
//! │                                            │ LINKS / ACTIONS                 │
//! ├────────────────────────────────────────────┴─────────────────────────────────┤
//! │ STATUS: Loaded · ⚠ JS required · 34 blocked · 62% · 7 min read · pending: g   │
//! └──────────────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! One layout, on every page, so users never re-learn where things are. Below a
//! configurable column threshold the frame stacks into a single pane the user cycles
//! through — but the two-panel model remains the conceptual frame regardless, which is
//! why the stacked mode shows one *of those panes* rather than a different design.

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use sem_config::Settings;
use sem_engine::Focus;

/// Where each part of the frame goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame {
    pub title_bar: Rect,
    pub content: Rect,
    /// `None` in stacked mode when another pane is showing.
    pub inputs: Option<Rect>,
    pub links: Option<Rect>,
    pub status_bar: Rect,
    /// True when the terminal is too narrow for two panes.
    pub stacked: bool,
    /// The pane the stacked layout is showing.
    pub stacked_pane: Focus,
}

impl Frame {
    /// True when the terminal is too small to render anything meaningful.
    #[must_use]
    pub const fn is_unusable(&self) -> bool {
        self.content.width < 10 || self.content.height < 1
    }
}

/// Compute the frame for a terminal size.
#[must_use]
pub fn compute(area: Rect, settings: &Settings, opts: &FrameOptions) -> Frame {
    // A terminal too small for the bars gets everything as content; showing a title bar
    // and a status bar with one row between them helps nobody.
    if area.height < 5 || area.width < 20 {
        return Frame {
            title_bar: Rect { height: 0, ..area },
            content: area,
            inputs: None,
            links: None,
            status_bar: Rect {
                y: area.y + area.height.saturating_sub(1),
                height: 0,
                ..area
            },
            stacked: true,
            stacked_pane: Focus::Content,
        };
    }

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .split(area);
    let (title_bar, body, status_bar) = (rows[0], rows[1], rows[2]);

    // §10.2: below the threshold, stack.
    let stacked = opts.force_stacked || area.width < settings.layout.stacked_below_columns;

    if stacked {
        return Frame {
            title_bar,
            content: body,
            inputs: None,
            links: None,
            status_bar,
            stacked: true,
            stacked_pane: opts.stacked_pane,
        };
    }

    // Both side panels hidden means the content gets the whole body.
    if !opts.show_inputs && !opts.show_links {
        return Frame {
            title_bar,
            content: body,
            inputs: None,
            links: None,
            status_bar,
            stacked: false,
            stacked_pane: Focus::Content,
        };
    }

    let content_pct = settings.layout.content_percent.clamp(30, 90);
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(content_pct),
            Constraint::Percentage(100 - content_pct),
        ])
        .split(body);
    let (content, side) = (cols[0], cols[1]);

    // Split the right column between inputs and links.
    let (inputs, links) = match (opts.show_inputs, opts.show_links) {
        (true, true) => {
            let inputs_pct = settings.layout.inputs_percent.clamp(10, 90);
            let side_rows = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Percentage(inputs_pct),
                    Constraint::Percentage(100 - inputs_pct),
                ])
                .split(side);
            (Some(side_rows[0]), Some(side_rows[1]))
        }
        (true, false) => (Some(side), None),
        (false, true) => (None, Some(side)),
        (false, false) => (None, None),
    };

    Frame {
        title_bar,
        content,
        inputs,
        links,
        status_bar,
        stacked: false,
        stacked_pane: Focus::Content,
    }
}

/// Runtime state the layout needs that is not configuration.
#[derive(Debug, Clone, Copy)]
pub struct FrameOptions {
    pub show_inputs: bool,
    pub show_links: bool,
    /// The user pressed `zz`.
    pub force_stacked: bool,
    pub stacked_pane: Focus,
}

impl Default for FrameOptions {
    fn default() -> Self {
        Self {
            show_inputs: true,
            show_links: true,
            force_stacked: false,
            stacked_pane: Focus::Content,
        }
    }
}

/// The width prose should wrap to inside a pane.
///
/// Capped by `max_content_width` because a 300-column terminal produces lines nobody can
/// track back to the start of, and reduced by the pane's own borders and gutter.
#[must_use]
pub fn text_width(pane: Rect, settings: &Settings) -> usize {
    text_width_in(pane, settings, false)
}

/// Text width for the content pane, with an override for focus mode.
///
/// `max_content_width` exists because a line of prose two hundred cells long is hard to
/// read: the eye loses the return sweep. That is the right default, and it is why simply
/// hiding the panels widens the *pane* without widening the *text*.
///
/// Focus mode is the reader asking for the opposite, in as many words. `gf` has no purpose
/// other than giving the article the screen, so honouring the cap there would make the
/// binding do nothing at all on any terminal already wider than the cap — which is most of
/// them. When `unconstrained` is set the pane's own width is the only limit.
#[must_use]
pub fn text_width_in(pane: Rect, settings: &Settings, unconstrained: bool) -> usize {
    // 2 for the border, 2 for the gutter.
    let usable = pane.width.saturating_sub(4).max(1);
    if unconstrained {
        return usable as usize;
    }
    usable.min(settings.layout.max_content_width).max(1) as usize
}

/// Indent for a nested section, capped so deep nesting cannot squeeze the text away.
#[must_use]
pub fn section_indent(level: u8) -> usize {
    (level.saturating_sub(1) as usize * 2).min(6)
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

    fn area(w: u16, h: u16) -> Rect {
        Rect {
            x: 0,
            y: 0,
            width: w,
            height: h,
        }
    }

    fn settings() -> Settings {
        Settings::default()
    }

    #[test]
    fn the_standard_frame_has_all_five_regions() {
        let f = compute(area(120, 40), &settings(), &FrameOptions::default());
        assert_eq!(f.title_bar.height, 1);
        assert_eq!(f.status_bar.height, 1);
        assert!(f.inputs.is_some());
        assert!(f.links.is_some());
        assert!(!f.stacked);
        // Content takes roughly the configured share.
        assert!(
            f.content.width >= 70 && f.content.width <= 90,
            "got {}",
            f.content.width
        );
    }

    #[test]
    fn regions_do_not_overlap_and_cover_the_area() {
        let a = area(120, 40);
        let f = compute(a, &settings(), &FrameOptions::default());
        assert_eq!(f.title_bar.y, 0);
        assert_eq!(f.content.y, 1);
        assert_eq!(f.status_bar.y, a.height - 1);
        let inputs = f.inputs.unwrap();
        let links = f.links.unwrap();
        assert_eq!(inputs.x, links.x);
        assert_eq!(inputs.y + inputs.height, links.y);
        assert_eq!(f.content.x + f.content.width, inputs.x);
    }

    #[test]
    fn a_narrow_terminal_stacks_automatically() {
        // §10.2: below the configured threshold, switch to single-pane.
        let f = compute(area(80, 30), &settings(), &FrameOptions::default());
        assert!(
            f.stacked,
            "80 columns is below the default 100-column threshold"
        );
        assert!(f.inputs.is_none() && f.links.is_none());
        assert!(f.content.width >= 78);
    }

    #[test]
    fn the_stacking_threshold_is_configurable() {
        let mut s = settings();
        s.layout.stacked_below_columns = 60;
        assert!(!compute(area(80, 30), &s, &FrameOptions::default()).stacked);
        s.layout.stacked_below_columns = 200;
        assert!(compute(area(180, 30), &s, &FrameOptions::default()).stacked);
    }

    #[test]
    fn stacked_mode_reports_which_pane_it_is_showing() {
        let opts = FrameOptions {
            stacked_pane: Focus::Links,
            force_stacked: true,
            ..FrameOptions::default()
        };
        let f = compute(area(120, 40), &settings(), &opts);
        assert!(f.stacked);
        assert_eq!(f.stacked_pane, Focus::Links);
    }

    #[test]
    fn hiding_both_panels_gives_the_content_everything() {
        let opts = FrameOptions {
            show_inputs: false,
            show_links: false,
            ..FrameOptions::default()
        };
        let f = compute(area(160, 40), &settings(), &opts);
        assert!(f.inputs.is_none() && f.links.is_none());
        assert_eq!(f.content.width, 160);
        assert!(!f.stacked);
    }

    #[test]
    fn hiding_one_panel_gives_the_other_the_whole_column() {
        let opts = FrameOptions {
            show_inputs: false,
            ..FrameOptions::default()
        };
        let f = compute(area(160, 40), &settings(), &opts);
        assert!(f.inputs.is_none());
        let links = f.links.unwrap();
        assert_eq!(links.height, f.content.height);
    }

    #[test]
    fn a_tiny_terminal_still_produces_a_usable_frame() {
        // Never assume 80x24 (§10.2). These must not panic or produce zero-sized regions.
        for (w, h) in [(20u16, 5u16), (10, 3), (1, 1), (200, 2)] {
            let f = compute(area(w, h), &settings(), &FrameOptions::default());
            assert!(f.content.width <= w);
            assert!(f.content.height <= h);
        }
    }

    #[test]
    fn a_very_large_terminal_caps_the_text_width() {
        let f = compute(area(400, 100), &settings(), &FrameOptions::default());
        let width = text_width(f.content, &settings());
        assert!(
            width <= 96,
            "prose must not run to 300 columns, got {width}"
        );
    }

    #[test]
    fn text_width_accounts_for_borders() {
        let s = settings();
        let pane = Rect {
            x: 0,
            y: 0,
            width: 50,
            height: 20,
        };
        assert_eq!(text_width(pane, &s), 46);
        // And never goes to zero.
        let tiny = Rect {
            x: 0,
            y: 0,
            width: 2,
            height: 1,
        };
        assert!(text_width(tiny, &s) >= 1);
    }

    #[test]
    fn focus_mode_gives_the_article_the_whole_pane() {
        // Hiding the panels widens the pane; without this it does not widen the text, and
        // on any terminal wider than the cap `gf` would appear to do nothing.
        let s = settings();
        let pane = Rect {
            x: 0,
            y: 0,
            width: 200,
            height: 40,
        };
        assert_eq!(text_width(pane, &s), s.layout.max_content_width as usize);
        assert_eq!(text_width_in(pane, &s, true), 196);
        // A pane narrower than the cap is unaffected either way.
        let narrow = Rect { width: 60, ..pane };
        assert_eq!(text_width_in(narrow, &s, true), text_width(narrow, &s));
    }

    #[test]
    fn split_ratios_are_configurable() {
        let mut s = settings();
        s.layout.content_percent = 50;
        let f = compute(area(100, 40), &s, &FrameOptions::default());
        assert!(
            (i32::from(f.content.width) - 50).abs() <= 1,
            "got {}",
            f.content.width
        );
    }

    #[test]
    fn absurd_split_ratios_are_clamped() {
        let mut s = settings();
        s.layout.content_percent = 200;
        s.sanitize();
        let f = compute(area(100, 40), &s, &FrameOptions::default());
        assert!(
            f.inputs.is_some(),
            "the side panel must not vanish entirely"
        );
    }

    #[test]
    fn section_indent_is_bounded() {
        assert_eq!(section_indent(1), 0);
        assert_eq!(section_indent(2), 2);
        assert_eq!(
            section_indent(9),
            6,
            "deep nesting must not squeeze out the text"
        );
    }
}
