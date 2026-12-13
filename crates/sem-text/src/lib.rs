//! # sem-text
//!
//! Unicode-correct text handling for the terminal: cell width, grapheme segmentation,
//! UAX #14 line breaking, UAX #9 bidi reordering, grapheme-aware editing, and folded
//! search.
//!
//! §11 of the brief makes this day-one work rather than polish. The target site set
//! includes Chinese, Hindi, and Arabic properties; wrapping by `char` count breaks all
//! three. Keeping every one of those concerns in this crate means the renderer never
//! touches a raw string and cannot get it wrong.
//!
//! Depends on `sem-core` only — no I/O, no terminal.

#![forbid(unsafe_code)]
#![warn(clippy::pedantic)]
#![allow(
    clippy::module_name_repetitions,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::must_use_candidate
)]
#![allow(
    // lint allowances, each with its reason:
    // lookup tables over Unicode categories
    clippy::match_same_arms,
)]

pub mod bidi;
pub mod cursor;
pub mod search;
pub mod width;
pub mod wrap;

pub use bidi::{contains_rtl, reorder_line, resolve_direction};
pub use cursor::TextCursor;
pub use search::{contains_folded, find_all, fold};
pub use width::{
    char_width, display_width, floor_boundary, grapheme_count, grapheme_width, graphemes,
    pad_to_width, scroll_window, take_width, truncate_to_width,
};
pub use wrap::{preformatted_lines, wrap_spans, wrap_str, LineSpan, WrapOptions, WrappedLine};
