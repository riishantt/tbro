//! # sem-plugin
//!
//! Plugin **trait definitions only**. v1 defines the surface; nothing loads plugins yet.
//!
//! Publishing the traits before there is a loader is deliberate. It forces the engine to
//! call its own extension points from the start, so the hooks are exercised by real code
//! rather than designed in the abstract and discovered to be wrong on first contact. Every
//! hook below is invoked by `sem-engine` today, with the built-in implementations.
//!
//! Deliberately absent in v1: dynamic loading, WASM, and any hook that could execute
//! page-controlled code. §33.6 forbids executing webpage-controlled commands, and a
//! plugin API is exactly where that rule would be quietly broken.

#![forbid(unsafe_code)]
#![warn(clippy::pedantic)]
#![allow(clippy::module_name_repetitions, clippy::must_use_candidate)]

use sem_core::{Document, RenderPolicy};

/// Identifies a plugin for diagnostics and for the settings page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginInfo {
    pub name: String,
    pub version: String,
    pub description: String,
}

/// What a hook decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookResult {
    /// The plugin did nothing; continue to the next one.
    Skipped,
    /// The plugin acted; continue to the next one.
    Handled,
    /// The plugin acted and later plugins must not run.
    Consumed,
}

impl HookResult {
    #[must_use]
    pub const fn stops_chain(self) -> bool {
        matches!(self, Self::Consumed)
    }
}

/// The extension surface.
///
/// Every method has a default so a plugin implements only what it needs.
pub trait Plugin: Send + Sync {
    fn info(&self) -> PluginInfo;

    /// Called after an adapter produces a document and before classification.
    ///
    /// This is where an annotation layer or a declarative site override would act. The
    /// document is fully mutable, but note that everything it contains is already
    /// sanitized: a plugin cannot reintroduce terminal escapes, because
    /// [`sem_core::SafeText`] has no constructor that skips the sanitizer.
    fn on_document_parsed(&self, _doc: &mut Document) -> HookResult {
        HookResult::Skipped
    }

    /// Called after classification, to adjust how a page is laid out.
    fn on_render_policy(&self, _doc: &Document, _policy: &mut RenderPolicy) -> HookResult {
        HookResult::Skipped
    }

    /// Called for a command the engine did not recognise, so a plugin can add `:commands`.
    fn on_command(&self, _name: &str, _args: &str) -> HookResult {
        HookResult::Skipped
    }
}

/// The set of loaded plugins.
///
/// Holds none in v1. It exists so the engine's call sites are real from day one.
#[derive(Default)]
pub struct PluginRegistry {
    plugins: Vec<Box<dyn Plugin>>,
}

impl std::fmt::Debug for PluginRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginRegistry")
            .field("count", &self.plugins.len())
            .finish()
    }
}

impl PluginRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, plugin: Box<dyn Plugin>) {
        self.plugins.push(plugin);
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.plugins.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.plugins.is_empty()
    }

    #[must_use]
    pub fn list(&self) -> Vec<PluginInfo> {
        self.plugins.iter().map(|p| p.info()).collect()
    }

    /// Run the parse hook over every plugin, stopping if one consumes the event.
    pub fn document_parsed(&self, doc: &mut Document) -> HookResult {
        let mut result = HookResult::Skipped;
        for p in &self.plugins {
            let r = p.on_document_parsed(doc);
            if r != HookResult::Skipped {
                result = r;
            }
            if r.stops_chain() {
                break;
            }
        }
        result
    }

    /// Run the policy hook.
    pub fn render_policy(&self, doc: &Document, policy: &mut RenderPolicy) -> HookResult {
        let mut result = HookResult::Skipped;
        for p in &self.plugins {
            let r = p.on_render_policy(doc, policy);
            if r != HookResult::Skipped {
                result = r;
            }
            if r.stops_chain() {
                break;
            }
        }
        result
    }

    /// Offer an unrecognised command to the plugins.
    pub fn command(&self, name: &str, args: &str) -> HookResult {
        for p in &self.plugins {
            let r = p.on_command(name, args);
            if r != HookResult::Skipped {
                return r;
            }
        }
        HookResult::Skipped
    }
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
    use sem_core::SourceKind;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    struct Counter {
        name: &'static str,
        calls: Arc<AtomicUsize>,
        result: HookResult,
    }

    impl Plugin for Counter {
        fn info(&self) -> PluginInfo {
            PluginInfo {
                name: self.name.to_string(),
                version: "1.0".into(),
                description: "test".into(),
            }
        }

        fn on_document_parsed(&self, doc: &mut Document) -> HookResult {
            self.calls.fetch_add(1, Ordering::Relaxed);
            doc.title = sem_core::SafeText::sanitize(self.name);
            self.result
        }

        fn on_command(&self, name: &str, _args: &str) -> HookResult {
            if name == "mine" {
                HookResult::Consumed
            } else {
                HookResult::Skipped
            }
        }
    }

    fn counter(name: &'static str, result: HookResult) -> (Box<dyn Plugin>, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        (
            Box::new(Counter {
                name,
                calls: Arc::clone(&calls),
                result,
            }),
            calls,
        )
    }

    #[test]
    fn an_empty_registry_is_a_no_op() {
        let r = PluginRegistry::new();
        let mut doc = Document::empty(SourceKind::Html);
        assert_eq!(r.document_parsed(&mut doc), HookResult::Skipped);
        assert!(r.is_empty());
        assert!(r.list().is_empty());
    }

    #[test]
    fn hooks_run_in_registration_order() {
        let mut r = PluginRegistry::new();
        let (a, _) = counter("first", HookResult::Handled);
        let (b, _) = counter("second", HookResult::Handled);
        r.register(a);
        r.register(b);
        let mut doc = Document::empty(SourceKind::Html);
        r.document_parsed(&mut doc);
        assert_eq!(doc.title.as_str(), "second", "the last plugin to act wins");
    }

    #[test]
    fn consuming_stops_the_chain() {
        let mut r = PluginRegistry::new();
        let (a, _) = counter("first", HookResult::Consumed);
        let (b, b_calls) = counter("second", HookResult::Handled);
        r.register(a);
        r.register(b);
        let mut doc = Document::empty(SourceKind::Html);
        assert_eq!(r.document_parsed(&mut doc), HookResult::Consumed);
        assert_eq!(b_calls.load(Ordering::Relaxed), 0);
        assert_eq!(doc.title.as_str(), "first");
    }

    #[test]
    fn skipping_does_not_mask_a_later_plugin() {
        let mut r = PluginRegistry::new();
        let (a, a_calls) = counter("skipper", HookResult::Skipped);
        let (b, _) = counter("actor", HookResult::Handled);
        r.register(a);
        r.register(b);
        let mut doc = Document::empty(SourceKind::Html);
        assert_eq!(r.document_parsed(&mut doc), HookResult::Handled);
        assert_eq!(a_calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn commands_are_offered_until_one_takes_them() {
        let mut r = PluginRegistry::new();
        let (a, _) = counter("a", HookResult::Skipped);
        r.register(a);
        assert_eq!(r.command("mine", ""), HookResult::Consumed);
        assert_eq!(r.command("unknown", ""), HookResult::Skipped);
    }

    #[test]
    fn plugins_are_listed_for_the_settings_page() {
        let mut r = PluginRegistry::new();
        let (a, _) = counter("named", HookResult::Skipped);
        r.register(a);
        assert_eq!(r.len(), 1);
        assert_eq!(r.list()[0].name, "named");
    }
}
