//! # sem-core
//!
//! The semantic document model: the single internal representation that HTML, PDF,
//! Markdown, RSS, plain text, and internal pages all become.
//!
//! This crate has **no I/O dependencies** — no network, no filesystem, no terminal. It
//! defines types and the pure logic that operates on them (sanitization, wire
//! serialization, word counting). That constraint is what keeps the one-way dependency
//! rule enforceable: everything else in the workspace depends on this crate, and this
//! crate depends on nothing in the workspace.
//!
//! ## Where to start
//!
//! * [`Document`] — one page.
//! * [`Node`] / [`NodeKind`] — the reading-order tree. Child order is reading order.
//! * [`SafeText`] — the render-boundary security newtype. Read its module docs first.
//! * [`Form`] — extraction *and* wire-level serialization.
//! * [`PagePattern`] / [`RenderPolicy`] — what a page is, and what that implies for layout.

#![forbid(unsafe_code)]
#![warn(clippy::pedantic)]
#![allow(
    clippy::module_name_repetitions,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
#![allow(
    // lint allowances, each with its reason:
    // lookup tables: two arms sharing a value is coincidence, not shared meaning
    clippy::match_same_arms,
    // `Style` and `CapabilityReport` are flag records; a bitfield would be unreadable
    clippy::struct_excessive_bools,
)]

pub mod capability;
pub mod document;
pub mod filter;
pub mod form;
pub mod ids;
pub mod inference;
pub mod link;
pub mod node;
pub mod pattern;
pub mod safetext;
pub mod zap;

pub use capability::{AuthSupport, CapabilityReport, Note, NoteCode, PageStatus};
pub use document::{
    count_words, is_internal_scheme, Document, OutlineEntry, SourceKind, INTERNAL_SCHEMES,
    SCHEMA_VERSION,
};
pub use filter::{BlockedRequest, FilterReport, Removal, RemovalReason};
pub use form::{
    ChoiceOption, Encoding, Field, FieldKind, FieldState, Form, FormIntent, FormMethod,
    InputPlacement, SubmitButton, SubmitRequest, WireValue,
};
pub use ids::{next_doc_id, next_tab_id, DocId, FieldId, FormId, IdGen, LinkId, NodeId, TabId};
pub use inference::{Inference, InferenceSource, ScoreCard, ScoreEntry};
pub use link::{LinkIndex, LinkRef, LinkRole, PageRel};
pub use node::{
    spans_text, Cell, Direction, MediaKind, Node, NodeKind, NodeMetadata, ResourceRef, Row,
    SourceLocation, Span, StatusLevel, Style, Turn,
};
pub use pattern::{ItemStyle, PagePattern, RenderPolicy, SidebarFocus};
pub use safetext::{SafeText, SanitizeReport};
pub use zap::{active_selectors, Element, Selector, SelectorIndex, ZapRule, ALL_SITES};

/// Errors an adapter can return.
#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    #[error("content type {0} is not supported by this adapter")]
    UnsupportedContentType(String),
    #[error("the document exceeded a resource guard: {0}")]
    LimitExceeded(String),
    #[error("the source could not be decoded: {0}")]
    Decode(String),
    #[error("the source is malformed: {0}")]
    Malformed(String),
    #[error("parsing was cancelled")]
    Cancelled,
    #[error("{0}")]
    Other(String),
}
