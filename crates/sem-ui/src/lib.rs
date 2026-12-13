//! # sem-ui
//!
//! Terminal rendering: themes, the stable frame, virtualized layout, the three panes, and
//! terminal graphics.
//!
//! The architectural rule this crate exists to honour is §3's: **the UI must not depend on
//! any adapter.** `sem-ui` depends on `sem-core`, `sem-text`, `sem-config`, `sem-engine`,
//! and `sem-net` — never on `sem-html`, `sem-pdf`, or `sem-doc`. The renderer knows only
//! the semantic tree and cannot tell what produced it. `tests/architecture.rs` enforces
//! this from the dependency graph rather than from good intentions.
//!
//! Two other decisions worth knowing:
//!
//! * **Layout is virtualized** ([`render::LayoutCache`]). Only the visible window is
//!   materialised into `ratatui` lines, and per-node layout is cached by `(node, width)`.
//! * **Colour carries meaning only** ([`theme`]). Every distinction is also expressed by
//!   weight, underline, or reverse video, so `NO_COLOR` and monochrome lose nothing.

#![forbid(unsafe_code)]
#![warn(clippy::pedantic)]
#![allow(
    clippy::module_name_repetitions,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::too_many_lines,
    clippy::too_many_arguments
)]
#![allow(
    // lint allowances, each with its reason:
    // node-kind dispatch and theme tables
    clippy::match_same_arms,
    // `RenderOptions` and `FrameOptions` are flag records
    clippy::struct_excessive_bools,
)]
#![allow(
    // row and column counts cross into signed arithmetic
    clippy::cast_possible_wrap,
)]

pub mod draw_image;
pub mod graphics;
pub mod images;
pub mod input;
pub mod layout;
pub mod panes;
pub mod render;
pub mod theme;

pub use graphics::GraphicsImage;
pub use images::{CellImage, DecodedImage, GraphicsProtocol, ImageCache, ImageError};
pub use input::{
    apply_edit, edit_action, hint_action, translate, zap_action, EditAction, HintAction,
};
pub use layout::{
    compute as compute_frame, section_indent, text_width, text_width_in, Frame, FrameOptions,
};
pub use render::{
    format_duration, scroll_percent, Highlight, ImageSlot, LayoutCache, RenderOptions, Row,
};
pub use theme::{no_color, Palette};
