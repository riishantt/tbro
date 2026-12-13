//! # sem-doc
//!
//! Markdown, plain text, and RSS/Atom → [`sem_core::Document`].
//!
//! §7.3 asks for these in the first week, and the reason is worth restating: they cost
//! almost nothing and they *prove the model is source-agnostic*. The renderer receives
//! the same tree from a Markdown file, a plain-text RFC, an Atom feed, and an HTML
//! article, and cannot tell which is which. If that were not true, the "one internal
//! model" principle would be aspirational rather than real.
//!
//! Feeds in particular serve the project's mission directly: full text, no ads, no
//! JavaScript, no recommendation engine.

#![forbid(unsafe_code)]
#![warn(clippy::pedantic)]
#![allow(
    clippy::module_name_repetitions,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    clippy::cast_possible_truncation,
    clippy::too_many_lines
)]
#![allow(
    // lint allowances, each with its reason:
    // event dispatch over the Markdown token stream
    clippy::match_same_arms,
)]
#![allow(
    // the section-nesting stack is a local tuple, not an API
    clippy::type_complexity,
)]

pub mod feed;
pub mod markdown;
pub mod text;

pub use feed::{entry_count, parse_feed, strip_html};
pub use markdown::parse_markdown;
pub use text::parse_text;
