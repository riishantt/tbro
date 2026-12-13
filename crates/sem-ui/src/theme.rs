//! Themes (§10.5).
//!
//! **Colour communicates meaning only** — headings, selection, links, inputs, errors,
//! warnings, status. Never decoration. Every palette here is colour-blind-safe: the
//! distinctions that matter are carried by hue *and* by weight or underline, so a
//! deuteranopic reader loses nothing.
//!
//! `NO_COLOR` is honoured unconditionally and overrides the configured theme, because a
//! user who sets it has told us something about their terminal that our config cannot
//! know better than they do.

use ratatui::style::{Color, Modifier, Style};
use sem_config::Theme;

/// A resolved palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub fg: Color,
    pub bg: Color,
    /// Secondary text: metadata, captions, hints.
    pub dim: Color,
    /// Headings.
    pub heading: Color,
    /// Link text.
    pub link: Color,
    /// The selected link or field.
    pub selection_fg: Color,
    pub selection_bg: Color,
    /// Form field labels and borders.
    pub input: Color,
    /// Field values being edited.
    pub input_active: Color,
    pub error: Color,
    pub warning: Color,
    pub success: Color,
    /// Pane borders and dividers.
    pub border: Color,
    /// The title and status bars.
    pub bar_fg: Color,
    pub bar_bg: Color,
    /// Inline code and preformatted text.
    pub code: Color,
    /// Search-match highlight.
    pub match_fg: Color,
    pub match_bg: Color,
    /// True when the palette uses no colour at all.
    pub monochrome: bool,
}

impl Palette {
    /// Resolve a theme, honouring `NO_COLOR`.
    #[must_use]
    pub fn resolve(theme: Theme) -> Self {
        if no_color() {
            return Self::monochrome();
        }
        match theme {
            Theme::Dark => Self::dark(),
            Theme::Light => Self::light(),
            Theme::HighContrast => Self::high_contrast(),
            Theme::Monochrome => Self::monochrome(),
        }
    }

    /// The default. Blues and ambers rather than red/green, so the distinctions survive
    /// the common forms of colour blindness.
    #[must_use]
    pub const fn dark() -> Self {
        Self {
            fg: Color::Rgb(0xd4, 0xd4, 0xd4),
            bg: Color::Reset,
            dim: Color::Rgb(0x80, 0x84, 0x8c),
            heading: Color::Rgb(0x8a, 0xb4, 0xf8),
            link: Color::Rgb(0x6f, 0xc3, 0xdf),
            selection_fg: Color::Rgb(0x0b, 0x0d, 0x10),
            selection_bg: Color::Rgb(0x8a, 0xb4, 0xf8),
            input: Color::Rgb(0xc3, 0xa6, 0xff),
            input_active: Color::Rgb(0xe8, 0xdc, 0xff),
            error: Color::Rgb(0xff, 0x8b, 0x7a),
            warning: Color::Rgb(0xf0, 0xc3, 0x6f),
            success: Color::Rgb(0x8d, 0xd0, 0xa0),
            border: Color::Rgb(0x3a, 0x40, 0x4a),
            bar_fg: Color::Rgb(0xe6, 0xe6, 0xe6),
            bar_bg: Color::Rgb(0x1d, 0x21, 0x28),
            code: Color::Rgb(0xa8, 0xd8, 0xb0),
            match_fg: Color::Rgb(0x10, 0x10, 0x10),
            match_bg: Color::Rgb(0xf0, 0xc3, 0x6f),
            monochrome: false,
        }
    }

    #[must_use]
    pub const fn light() -> Self {
        Self {
            fg: Color::Rgb(0x1f, 0x23, 0x28),
            bg: Color::Reset,
            dim: Color::Rgb(0x5f, 0x66, 0x70),
            heading: Color::Rgb(0x11, 0x4a, 0x9c),
            link: Color::Rgb(0x0b, 0x60, 0x78),
            selection_fg: Color::Rgb(0xff, 0xff, 0xff),
            selection_bg: Color::Rgb(0x11, 0x4a, 0x9c),
            input: Color::Rgb(0x5b, 0x2d, 0xa0),
            input_active: Color::Rgb(0x33, 0x11, 0x77),
            error: Color::Rgb(0xa8, 0x22, 0x11),
            warning: Color::Rgb(0x8a, 0x5a, 0x00),
            success: Color::Rgb(0x1a, 0x66, 0x36),
            border: Color::Rgb(0xc2, 0xc7, 0xce),
            bar_fg: Color::Rgb(0x1f, 0x23, 0x28),
            bar_bg: Color::Rgb(0xe6, 0xe9, 0xee),
            code: Color::Rgb(0x1a, 0x5c, 0x38),
            match_fg: Color::Rgb(0x10, 0x10, 0x10),
            match_bg: Color::Rgb(0xff, 0xe0, 0x8a),
            monochrome: false,
        }
    }

    /// Maximum contrast, for low vision and for terminals with unusual backgrounds.
    #[must_use]
    pub const fn high_contrast() -> Self {
        Self {
            fg: Color::White,
            bg: Color::Black,
            dim: Color::Gray,
            heading: Color::Yellow,
            link: Color::Cyan,
            selection_fg: Color::Black,
            selection_bg: Color::White,
            input: Color::Magenta,
            input_active: Color::LightMagenta,
            error: Color::LightRed,
            warning: Color::LightYellow,
            success: Color::LightGreen,
            border: Color::White,
            bar_fg: Color::Black,
            bar_bg: Color::White,
            code: Color::LightCyan,
            match_fg: Color::Black,
            match_bg: Color::Yellow,
            monochrome: false,
        }
    }

    /// No colour at all. Meaning is carried entirely by weight, underline, and reverse
    /// video, which is what `NO_COLOR` users are asking for.
    #[must_use]
    pub const fn monochrome() -> Self {
        Self {
            fg: Color::Reset,
            bg: Color::Reset,
            dim: Color::Reset,
            heading: Color::Reset,
            link: Color::Reset,
            selection_fg: Color::Reset,
            selection_bg: Color::Reset,
            input: Color::Reset,
            input_active: Color::Reset,
            error: Color::Reset,
            warning: Color::Reset,
            success: Color::Reset,
            border: Color::Reset,
            bar_fg: Color::Reset,
            bar_bg: Color::Reset,
            code: Color::Reset,
            match_fg: Color::Reset,
            match_bg: Color::Reset,
            monochrome: true,
        }
    }

    // --- styles -----------------------------------------------------------

    #[must_use]
    pub fn body(&self) -> Style {
        Style::default().fg(self.fg)
    }

    #[must_use]
    pub fn dim_style(&self) -> Style {
        let s = Style::default().fg(self.dim);
        if self.monochrome {
            s.add_modifier(Modifier::DIM)
        } else {
            s
        }
    }

    /// Headings carry weight as well as colour, so the hierarchy survives without it.
    #[must_use]
    pub fn heading_style(&self, level: u8) -> Style {
        let base = Style::default()
            .fg(self.heading)
            .add_modifier(Modifier::BOLD);
        match level {
            1 => base.add_modifier(Modifier::UNDERLINED),
            2 => base,
            _ => Style::default()
                .fg(self.heading)
                .add_modifier(Modifier::BOLD),
        }
    }

    /// Links are underlined as well as coloured — the underline is what makes them
    /// findable in monochrome.
    #[must_use]
    pub fn link_style(&self) -> Style {
        Style::default()
            .fg(self.link)
            .add_modifier(Modifier::UNDERLINED)
    }

    #[must_use]
    pub fn selection_style(&self) -> Style {
        if self.monochrome {
            Style::default().add_modifier(Modifier::REVERSED)
        } else {
            Style::default().fg(self.selection_fg).bg(self.selection_bg)
        }
    }

    #[must_use]
    pub fn input_style(&self) -> Style {
        Style::default().fg(self.input)
    }

    #[must_use]
    pub fn input_active_style(&self) -> Style {
        Style::default()
            .fg(self.input_active)
            .add_modifier(Modifier::BOLD)
    }

    #[must_use]
    pub fn error_style(&self) -> Style {
        Style::default().fg(self.error).add_modifier(Modifier::BOLD)
    }

    #[must_use]
    pub fn warning_style(&self) -> Style {
        Style::default().fg(self.warning)
    }

    #[must_use]
    pub fn success_style(&self) -> Style {
        Style::default().fg(self.success)
    }

    #[must_use]
    pub fn border_style(&self) -> Style {
        Style::default().fg(self.border)
    }

    #[must_use]
    pub fn border_focused_style(&self) -> Style {
        Style::default()
            .fg(self.heading)
            .add_modifier(Modifier::BOLD)
    }

    #[must_use]
    pub fn bar_style(&self) -> Style {
        if self.monochrome {
            Style::default().add_modifier(Modifier::REVERSED)
        } else {
            Style::default().fg(self.bar_fg).bg(self.bar_bg)
        }
    }

    #[must_use]
    pub fn code_style(&self) -> Style {
        Style::default().fg(self.code)
    }

    #[must_use]
    pub fn match_style(&self) -> Style {
        if self.monochrome {
            Style::default().add_modifier(Modifier::REVERSED)
        } else {
            Style::default().fg(self.match_fg).bg(self.match_bg)
        }
    }

    /// Convert a semantic [`sem_core::Style`] into a terminal style.
    ///
    /// The mapping is meaning-preserving: emphasis becomes weight, code becomes a colour
    /// *and* stays legible without one, and a link keeps its underline in every theme.
    #[must_use]
    pub fn span_style(&self, style: sem_core::Style, is_link: bool) -> Style {
        let mut s = if style.code {
            self.code_style()
        } else {
            self.body()
        };
        if style.bold {
            s = s.add_modifier(Modifier::BOLD);
        }
        if style.italic {
            s = s.add_modifier(Modifier::ITALIC);
        }
        if style.underline {
            s = s.add_modifier(Modifier::UNDERLINED);
        }
        if style.strike {
            s = s.add_modifier(Modifier::CROSSED_OUT);
        }
        if style.mark {
            s = s.patch(self.match_style());
        }
        if is_link {
            s = s.fg(self.link).add_modifier(Modifier::UNDERLINED);
        }
        s
    }

    /// Style for a status-level message.
    #[must_use]
    pub fn status_style(&self, level: sem_core::StatusLevel) -> Style {
        match level {
            sem_core::StatusLevel::Info => self.dim_style(),
            sem_core::StatusLevel::Warning => self.warning_style(),
            sem_core::StatusLevel::Error => self.error_style(),
            sem_core::StatusLevel::Truncation => Style::default()
                .fg(self.warning)
                .add_modifier(Modifier::BOLD),
        }
    }
}

/// True when the environment asks for no colour.
///
/// Per the `NO_COLOR` convention, *any* non-empty value means yes.
#[must_use]
pub fn no_color() -> bool {
    std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty())
}

/// True when the terminal claims not to support colour at all.
#[must_use]
pub fn term_is_dumb() -> bool {
    std::env::var("TERM").is_ok_and(|t| t == "dumb" || t.is_empty())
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
    fn every_theme_resolves_to_a_distinct_palette() {
        // Guarded against NO_COLOR being set in the test environment.
        if no_color() {
            return;
        }
        let dark = Palette::resolve(Theme::Dark);
        let light = Palette::resolve(Theme::Light);
        assert_ne!(dark.fg, light.fg);
        assert_ne!(dark.heading, light.heading);
        assert!(!dark.monochrome);
        assert!(Palette::resolve(Theme::Monochrome).monochrome);
    }

    #[test]
    fn monochrome_carries_meaning_without_colour() {
        let p = Palette::monochrome();
        // Selection must still be visible.
        assert!(p
            .selection_style()
            .add_modifier
            .contains(Modifier::REVERSED));
        // Headings must still stand out.
        assert!(p.heading_style(1).add_modifier.contains(Modifier::BOLD));
        // Links must still be findable.
        assert!(p.link_style().add_modifier.contains(Modifier::UNDERLINED));
    }

    #[test]
    fn links_are_underlined_in_every_theme() {
        for t in Theme::all() {
            let p = Palette::resolve(*t);
            assert!(
                p.link_style().add_modifier.contains(Modifier::UNDERLINED),
                "{t:?} links must be findable without colour"
            );
        }
    }

    #[test]
    fn headings_are_bold_in_every_theme() {
        for t in Theme::all() {
            for level in 1..=6 {
                assert!(
                    Palette::resolve(*t)
                        .heading_style(level)
                        .add_modifier
                        .contains(Modifier::BOLD),
                    "{t:?} h{level}"
                );
            }
        }
    }

    #[test]
    fn semantic_styles_map_to_terminal_modifiers() {
        let p = Palette::dark();
        let bold = sem_core::Style {
            bold: true,
            ..sem_core::Style::plain()
        };
        assert!(p
            .span_style(bold, false)
            .add_modifier
            .contains(Modifier::BOLD));

        let code = sem_core::Style {
            code: true,
            ..sem_core::Style::plain()
        };
        assert_eq!(p.span_style(code, false).fg, Some(p.code));

        let strike = sem_core::Style {
            strike: true,
            ..sem_core::Style::plain()
        };
        assert!(p
            .span_style(strike, false)
            .add_modifier
            .contains(Modifier::CROSSED_OUT));

        // A link overrides colour but keeps the other modifiers.
        let linked = p.span_style(bold, true);
        assert_eq!(linked.fg, Some(p.link));
        assert!(linked.add_modifier.contains(Modifier::BOLD));
        assert!(linked.add_modifier.contains(Modifier::UNDERLINED));
    }

    #[test]
    fn status_levels_are_visually_distinct() {
        let p = Palette::dark();
        let info = p.status_style(sem_core::StatusLevel::Info);
        let error = p.status_style(sem_core::StatusLevel::Error);
        let warning = p.status_style(sem_core::StatusLevel::Warning);
        assert_ne!(info.fg, error.fg);
        assert_ne!(warning.fg, error.fg);
    }

    #[test]
    fn no_color_detection_follows_the_convention() {
        // The convention is that any non-empty value means yes.
        let previous = std::env::var_os("NO_COLOR");
        // SAFETY-free: this is a test-only environment mutation, restored below.
        std::env::set_var("NO_COLOR", "1");
        assert!(no_color());
        assert!(
            Palette::resolve(Theme::Dark).monochrome,
            "NO_COLOR must override the theme"
        );

        std::env::set_var("NO_COLOR", "");
        assert!(!no_color(), "an empty value does not enable it");

        match previous {
            Some(v) => std::env::set_var("NO_COLOR", v),
            None => std::env::remove_var("NO_COLOR"),
        }
    }
}
