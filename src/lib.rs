//! Support crate for the workspace's cross-crate integration tests.
//!
//! The tests themselves live in `tests/`. This crate exists so the workspace root is a
//! package and those tests can depend on every crate at once — §28 asks for
//! HTML → tree → render, form → submit → response, and the hostile suite, each of which
//! spans layers that no single crate can test alone.
//!
//! It deliberately contains no logic: anything worth testing belongs in a real crate.

#![forbid(unsafe_code)]

/// The workspace's fixture directory.
#[must_use]
pub fn fixture_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures")
}
