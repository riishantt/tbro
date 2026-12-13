//! # sem-net
//!
//! The networking layer: HTTP client, cookie jar, HTTP cache, content filtering,
//! downloads, search backends, and content-type detection.
//!
//! Two boundaries define this crate:
//!
//! * **Everything hostile is handled here.** Size limits, decompression-bomb detection,
//!   redirect loops, timeouts, and TLS failures never reach an adapter. What comes out of
//!   `fetch` is bytes that are already within budget, with an honest report of anything
//!   that was cut short.
//! * **No persistence dependency.** The cookie jar exports plain records and the engine
//!   hands them to `sem-store`. `sem-net` never reaches into the persistence layer, which
//!   is what keeps the one-way dependency rule (§3) enforceable.
//!
//! ## Telemetry
//!
//! This crate makes exactly one request the user did not ask for: the filter-list
//! refresh, which is off by default and gated behind
//! `Settings::privacy.filter_list_updates`. There is no analytics, no phone-home, and no
//! crash reporting.

#![forbid(unsafe_code)]
#![warn(clippy::pedantic)]
#![allow(
    clippy::module_name_repetitions,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]
#![allow(
    // lint allowances, each with its reason:
    // lookup tables mapping schemes and statuses to behaviour
    clippy::match_same_arms,
)]
#![allow(
    // URL paths and cache filenames are case-sensitive by specification, so a
    // case-insensitive comparison would be the bug
    clippy::case_sensitive_file_extension_comparisons,
    // keyword tables live beside the function that owns them
    clippy::items_after_statements,
    // byte-level parsing loops read better with short names
    clippy::many_single_char_names,
    // `CacheSettings` is a settings record
    clippy::struct_excessive_bools,
    // the adblock engine has no useful Debug and printing it would be noise
    clippy::missing_fields_in_debug,
)]

pub mod cache;
pub mod chat;
pub mod cookies;
pub mod download;
pub mod fetch;
pub mod filter;
pub mod mime;
pub mod search;
pub mod urls;

pub use cache::{CacheEntry, CacheMode, HttpCache};
pub use chat::{ChatBackend, ChatError, ChatTurn, Role as ChatRole};
pub use cookies::{Cookie, CookieJar, CookieRejected, RequestContext, SameSite};
pub use download::{sanitize_filename, Download, DownloadError, DownloadProgress};
pub use fetch::{
    Cancel, FetchError, FetchRequest, FetchResponse, HttpClient, Method, Progress,
    StreamingResponse,
};
pub use filter::{ContentFilter, CosmeticRules, FilterVerdict, ResourceType};
pub use mime::{decode, detect, ContentKind, ContentType, Decoded};
pub use search::{SearchBackend, SearchError, SearchRegistry, SearchResult, TemplateBackend};
pub use urls::{
    check_external, check_fetchable, check_homograph, display_host, interpret_cli_arg,
    interpret_input, normalize_for_key, path_to_file_url, HomographWarning, UrlPolicyError,
    UserInput,
};
