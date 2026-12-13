//! # sem-engine
//!
//! Browser state, navigation, tabs, command dispatch, and the load pipeline.
//!
//! The engine is **synchronous and state-driven**. [`Engine::dispatch`] takes a
//! [`Command`] and returns an [`Effect`] describing what should happen; it never performs
//! I/O and never awaits. The host (`tbro`) turns effects into network requests,
//! subprocess calls, and database writes, then feeds results back through
//! [`Engine::complete_load`].
//!
//! Two things fall out of that, both required by the brief:
//!
//! * **The UI thread never blocks** (§25), because the engine cannot block.
//! * **The whole command surface is testable** without a terminal or a network, which is
//!   why `engine.rs` can assert real navigation, form-submission, and tab behaviour.
//!
//! [`Command`]: command::Command
//! [`Effect`]: engine::Effect
//! [`Engine::dispatch`]: engine::Engine::dispatch
//! [`Engine::complete_load`]: engine::Engine::complete_load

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
    clippy::too_many_lines
)]
#![allow(
    // lint allowances, each with its reason:
    // command dispatch: shared handling is not shared meaning
    clippy::match_same_arms,
    // helpers live beside their use
    clippy::items_after_statements,
    // `Engine` holds independent UI toggles, each meaningful on its own
    clippy::struct_excessive_bools,
)]
#![allow(
    // counts and offsets cross into i64 for storage and arithmetic
    clippy::cast_possible_wrap,
    // command dispatch: distinct cases that share a handler
    clippy::if_same_then_else,
    // dispatch takes owned commands by design
    clippy::needless_pass_by_value,
)]

pub mod command;
pub mod engine;
pub mod internal;
pub mod pipeline;
pub mod tab;

pub use command::{Command, Focus};
pub use engine::{
    wrap_index, Effect, Engine, LoadRequest, PostBody, PromptKind, ZapAction, ZapPick,
};
pub use internal::{human_bytes, order_zaps, relative_time, InternalPage, PageBuilder};
pub use pipeline::{
    apply_blocked_count, apply_http_status, parse_response, parse_response_with, AdapterUsed,
    PageFilters, Parsed,
};
pub use tab::{HistoryEntry, LoadState, Session, Tab, TabHistory, SESSION_VERSION};
