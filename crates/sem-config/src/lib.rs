//! # sem-config
//!
//! Configuration, keymap, and filesystem layout.
//!
//! Two design decisions shape this crate:
//!
//! * **The keymap is data, validated at startup.** §19 requires loud failure on ambiguous
//!   prefixes, which is only possible if bindings are a table rather than a `match`.
//! * **Nothing here depends on a terminal.** [`keys::Key`] is our own type; `sem-ui`
//!   translates real `crossterm` events into it. That keeps config parsing testable
//!   without a TTY.

#![forbid(unsafe_code)]
#![warn(clippy::pedantic)]
#![allow(
    clippy::module_name_repetitions,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::must_use_candidate
)]

pub mod keymap;
pub mod keys;
pub mod paths;
pub mod settings;

pub use keymap::{KeyOutcome, KeySequence, Keymap, KeymapError, RawKeymap};
pub use keys::{format_sequence, Key, KeyChord, KeyParseError, Mods};
pub use paths::{expand_tilde, ConfigError, ConfigFile, Paths};
pub use settings::{
    CacheSettings, CookiePolicy, Layout, Limits, Privacy, SettingKind, SettingSpec, Settings,
    Theme, UserAgentMode, CONFIG_VERSION, DEFAULT_USER_AGENT, HONEST_USER_AGENT,
};
