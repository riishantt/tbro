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
#![allow(
    // lint allowances, each with its reason:
    // `Privacy` and `Mods` are flag records, which is what a settings file is
    clippy::struct_excessive_bools,
    // lookup tables mapping names to values
    clippy::match_same_arms,
    // `Settings::set` and `Settings::get` are one arm per setting; splitting them would
    // put half the settings in one function and half in another for no reader's benefit
    clippy::too_many_lines,
)]

pub mod keymap;
pub mod keys;
pub mod paths;
pub mod settings;

pub use keymap::{KeyOutcome, KeySequence, Keymap, KeymapError, RawKeymap};
pub use keys::{format_sequence, Key, KeyChord, KeyParseError, Mods};
pub use paths::{expand_tilde, read_secret, write_secret, ConfigError, ConfigFile, Paths};
pub use settings::{
    CacheSettings, CookiePolicy, Layout, Limits, Privacy, SettingKind, SettingSpec, Settings,
    Theme, UserAgentMode, CONFIG_VERSION, DEFAULT_USER_AGENT, HONEST_USER_AGENT,
};
