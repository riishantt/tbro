//! The keymap: a key-sequence state machine with timeout and loud startup validation.
//!
//! §19 requires that startup **fail loudly on ambiguous prefixes**. That is the whole
//! reason this is a validated table rather than a `match` in the event loop: if `g` opens
//! a URL prompt and `go` also opens a URL prompt, one of them can never fire, and the
//! user deserves to be told at startup rather than to discover it by pressing keys.
//!
//! Actions are stored as strings and resolved by the engine. That keeps configuration
//! data-driven and keeps this crate free of any dependency on the command enum.

use crate::keys::{format_sequence, KeyChord, KeyParseError};
use std::collections::BTreeMap;

/// Result of feeding one key to the state machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyOutcome {
    /// A complete binding fired.
    Action(String),
    /// A prefix matched; more keys are expected. Carries the pending sequence for the
    /// status-line indicator.
    Pending(String),
    /// Nothing matched; the buffer was reset.
    Unbound,
}

/// A validated keymap.
#[derive(Debug, Clone, Default)]
pub struct Keymap {
    /// Sequence -> action, in insertion-independent order for deterministic reports.
    bindings: BTreeMap<Vec<KeyChord>, String>,
    /// When true, a binding may be a strict prefix of another; the shorter one fires on
    /// the sequence timeout. Off by default, because silent prefix shadowing is exactly
    /// the class of bug §19 asks us to reject at startup.
    allow_prefix_timeout: bool,
}

/// Raw keymap as it appears in TOML: `"go" = "open"`.
pub type RawKeymap = BTreeMap<String, String>;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeymapError {
    #[error("in binding {seq:?}: {source}")]
    Key { seq: String, source: KeyParseError },
    #[error(
        "ambiguous keymap: {prefix:?} is bound to {prefix_action:?} but is also the prefix of \
         {longer:?} ({longer_action:?}). One of them can never fire; change or remove one."
    )]
    Ambiguous {
        prefix: String,
        prefix_action: String,
        longer: String,
        longer_action: String,
    },
    #[error("binding {seq:?} has an empty action")]
    EmptyAction { seq: String },
}

impl Keymap {
    /// Build from raw string bindings, validating as we go.
    pub fn from_raw(raw: &RawKeymap) -> Result<Self, KeymapError> {
        Self::from_raw_with(raw, false)
    }

    /// Build, optionally permitting prefix bindings resolved by the sequence timeout.
    ///
    /// `allow_prefix_timeout` exists so a user who genuinely wants Vim's `]`/`]]` pair can
    /// have it, while the default stays strict.
    pub fn from_raw_with(raw: &RawKeymap, allow_prefix_timeout: bool) -> Result<Self, KeymapError> {
        let mut bindings = BTreeMap::new();
        for (seq_str, action) in raw {
            if action.trim().is_empty() {
                // An empty action means "unbind", which is how a user removes a default.
                continue;
            }
            let seq = KeyChord::parse_sequence(seq_str).map_err(|source| KeymapError::Key {
                seq: seq_str.clone(),
                source,
            })?;
            bindings.insert(seq, action.trim().to_string());
        }
        let map = Self {
            bindings,
            allow_prefix_timeout,
        };
        map.validate()?;
        Ok(map)
    }

    /// The default keymap from §19 of the brief.
    #[must_use]
    pub fn defaults() -> RawKeymap {
        let mut m = RawKeymap::new();
        let mut bind = |k: &str, a: &str| {
            m.insert(k.to_string(), a.to_string());
        };

        // g — go
        bind("go", "open");
        bind("gs", "search");
        bind("gh", "home");
        bind("gr", "feed");
        bind("gb", "back");
        bind("gf", "focus-mode");
        // Forward moves up one shifted key so that `gf` can be focus mode. Back stays on
        // `gb`, which is the one of the pair people actually reach for.
        bind("gF", "forward");
        bind("gg", "top");
        bind("G", "bottom");

        bind("gi", "view-image");

        // c — chat
        bind("gc", "chat");
        bind("gk", "chat-clear");

        // h — history
        bind("hh", "history");

        // b — bookmarks
        bind("bb", "bookmarks");
        bind("ba", "bookmark-add");

        // d — data
        bind("dd", "save-offline");
        bind("df", "download-link");

        // t — tabs
        bind("tt", "tab-list");
        bind("tn", "tab-new");
        bind("tx", "tab-close");
        // The brief's table lists `]`/`[` for tabs *and* `]]`/`[[` for pagination. Those
        // are ambiguous by construction, and §19 also requires startup to fail loudly on
        // ambiguous prefixes. Pagination keeps the two-key form, which §16 states in
        // prose as well, and tabs take Vim's own `gt`/`gT`. A user who prefers the
        // ambiguous pair can set `allow_prefix_timeout = true` and rebind.
        bind("gt", "tab-next");
        bind("gT", "tab-prev");
        bind("]]", "page-next");
        bind("[[", "page-prev");

        // z — panes and the zapper
        bind("zi", "toggle-inputs");
        bind("zl", "toggle-links");
        bind("zz", "toggle-single-pane");
        // `zx` for the picker: `x` is the delete key everywhere else in this keymap, and
        // the whole `z` family is already "change what I can see".
        bind("zx", "zap");
        bind("zX", "zap-reset");
        bind("zL", "zap-list");

        // y — yank
        bind("yy", "yank-url");
        bind("yl", "yank-link");
        bind("yt", "yank-title");

        // Navigation and reading
        bind("j", "scroll-down");
        bind("k", "scroll-up");
        bind("<C-d>", "scroll-half-down");
        bind("<C-u>", "scroll-half-up");
        bind("<C-f>", "scroll-page-down");
        bind("<C-b>", "scroll-page-up");
        bind("<Down>", "scroll-down");
        bind("<Up>", "scroll-up");
        bind("<PgDn>", "scroll-page-down");
        bind("<PgUp>", "scroll-page-up");
        bind("<Home>", "top");
        bind("<End>", "bottom");

        // Focus
        bind("<Tab>", "focus-next");
        bind("<S-Tab>", "focus-prev");

        // Activation
        bind("<Enter>", "activate");
        bind("i", "edit-input");
        bind("<Esc>", "cancel");

        // Links
        bind("f", "hint-mode");
        bind("L", "links-reveal-all");
        bind("o", "open-external");
        bind("O", "open-external-page");

        // Find
        bind("/", "find");
        bind("n", "find-next");
        bind("N", "find-prev");

        // Page
        bind("r", "reload");
        bind("R", "reload-nocache");

        // Meta
        bind("?", "help");
        bind(":", "command");
        bind("q", "quit");

        m
    }

    /// Build the validated default keymap. Panics only if the defaults are themselves
    /// broken, which a test in this module prevents.
    #[must_use]
    pub fn default_validated() -> Self {
        Self::from_raw(&Self::defaults())
            .unwrap_or_else(|e| unreachable!("built-in keymap is invalid: {e}"))
    }

    /// Merge user overrides over a base map. An empty action unbinds.
    pub fn with_overrides(base: &RawKeymap, overrides: &RawKeymap) -> Result<Self, KeymapError> {
        Self::with_overrides_opts(base, overrides, false)
    }

    /// As [`Self::with_overrides`], with the prefix-timeout opt-in.
    pub fn with_overrides_opts(
        base: &RawKeymap,
        overrides: &RawKeymap,
        allow_prefix_timeout: bool,
    ) -> Result<Self, KeymapError> {
        let mut merged = base.clone();
        for (k, v) in overrides {
            if v.trim().is_empty() {
                merged.remove(k);
            } else {
                merged.insert(k.clone(), v.clone());
            }
        }
        Self::from_raw_with(&merged, allow_prefix_timeout)
    }

    /// True when this map resolves prefix collisions by timeout rather than rejecting them.
    #[must_use]
    pub const fn allows_prefix_timeout(&self) -> bool {
        self.allow_prefix_timeout
    }

    /// Reject any binding that is a strict prefix of another.
    fn validate(&self) -> Result<(), KeymapError> {
        if self.allow_prefix_timeout {
            return Ok(());
        }
        let keys: Vec<&Vec<KeyChord>> = self.bindings.keys().collect();
        for (i, a) in keys.iter().enumerate() {
            for b in keys.iter().skip(i + 1) {
                let (short, long) = if a.len() < b.len() {
                    (*a, *b)
                } else {
                    (*b, *a)
                };
                if short.len() < long.len() && long.starts_with(short) {
                    return Err(KeymapError::Ambiguous {
                        prefix: format_sequence(short),
                        prefix_action: self.bindings[short].clone(),
                        longer: format_sequence(long),
                        longer_action: self.bindings[long].clone(),
                    });
                }
            }
        }
        Ok(())
    }

    /// Look up a complete sequence.
    #[must_use]
    pub fn action(&self, seq: &[KeyChord]) -> Option<&str> {
        self.bindings.get(seq).map(String::as_str)
    }

    /// True when `seq` is a prefix of at least one binding but not a binding itself.
    #[must_use]
    pub fn is_prefix(&self, seq: &[KeyChord]) -> bool {
        self.bindings
            .keys()
            .any(|k| k.len() > seq.len() && k.starts_with(seq))
    }

    /// All bindings, for the help page.
    pub fn iter(&self) -> impl Iterator<Item = (String, &str)> {
        self.bindings
            .iter()
            .map(|(k, v)| (format_sequence(k), v.as_str()))
    }

    /// Keys bound to a given action, for showing hints in the UI.
    #[must_use]
    pub fn keys_for(&self, action: &str) -> Vec<String> {
        self.bindings
            .iter()
            .filter(|(_, v)| v.as_str() == action)
            .map(|(k, _)| format_sequence(k))
            .collect()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.bindings.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bindings.is_empty()
    }

    /// Every distinct action referenced. The engine checks these are all known at
    /// startup, so a typo in a user's config is reported rather than silently dead.
    #[must_use]
    pub fn actions(&self) -> Vec<&str> {
        let mut v: Vec<&str> = self.bindings.values().map(String::as_str).collect();
        v.sort_unstable();
        v.dedup();
        v
    }
}

/// The running key-sequence state machine.
#[derive(Debug, Clone, Default)]
pub struct KeySequence {
    pending: Vec<KeyChord>,
    /// Vim-style numeric count typed before the sequence (`5j`).
    count: Option<u32>,
}

impl KeySequence {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The count typed so far, defaulting to 1.
    #[must_use]
    pub fn count(&self) -> u32 {
        self.count.unwrap_or(1)
    }

    #[must_use]
    pub fn raw_count(&self) -> Option<u32> {
        self.count
    }

    /// The pending-key indicator for the status line.
    #[must_use]
    pub fn pending_display(&self) -> String {
        let mut s = String::new();
        if let Some(c) = self.count {
            s.push_str(&c.to_string());
        }
        s.push_str(&format_sequence(&self.pending));
        s
    }

    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.pending.is_empty() && self.count.is_none()
    }

    pub fn reset(&mut self) {
        self.pending.clear();
        self.count = None;
    }

    /// Feed one key.
    ///
    /// Digits are Vim *counts*, not link indices (§19) — but a leading `0` is not a count,
    /// it is "go to column zero", so it falls through to the bindings.
    pub fn feed(&mut self, map: &Keymap, chord: KeyChord) -> KeyOutcome {
        use crate::keys::Key;
        if self.pending.is_empty() {
            if let Key::Char(c) = chord.key {
                if chord.mods.is_none() && c.is_ascii_digit() && !(c == '0' && self.count.is_none())
                {
                    let d = c.to_digit(10).unwrap_or(0);
                    let next = self.count.unwrap_or(0).saturating_mul(10).saturating_add(d);
                    self.count = Some(next.min(99_999));
                    return KeyOutcome::Pending(self.pending_display());
                }
            }
        }

        self.pending.push(chord);
        let exact = map.action(&self.pending).map(str::to_string);
        let extends = map.is_prefix(&self.pending);
        match (exact, extends) {
            // Unambiguous complete binding: fire now. The count stays available to the
            // caller until it resets us.
            (Some(action), false) => {
                self.pending.clear();
                KeyOutcome::Action(action)
            }
            // Complete *and* a prefix — only reachable with `allow_prefix_timeout`. Hold
            // for the timeout so the longer binding still has a chance to arrive.
            (Some(_) | None, true) => KeyOutcome::Pending(self.pending_display()),
            (None, false) => {
                self.reset();
                KeyOutcome::Unbound
            }
        }
    }

    /// Called when the sequence timeout elapses.
    ///
    /// If the pending sequence is itself a complete binding it fires; otherwise it is
    /// discarded. With the ambiguity check in place the first case cannot occur, but the
    /// timeout still needs to clear a dangling prefix.
    pub fn timeout(&mut self, map: &Keymap) -> KeyOutcome {
        if let Some(a) = map.action(&self.pending) {
            let a = a.to_string();
            self.reset();
            return KeyOutcome::Action(a);
        }
        self.reset();
        KeyOutcome::Unbound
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
    use crate::keys::Key;

    fn raw(pairs: &[(&str, &str)]) -> RawKeymap {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    #[test]
    fn default_keymap_is_unambiguous() {
        // This is the test that lets `default_validated` be infallible.
        Keymap::from_raw(&Keymap::defaults()).expect("built-in keymap must validate");
    }

    #[test]
    fn ambiguous_prefix_is_rejected_loudly() {
        let err = Keymap::from_raw(&raw(&[("g", "home"), ("go", "open")])).unwrap_err();
        match err {
            KeymapError::Ambiguous { prefix, longer, .. } => {
                assert_eq!(prefix, "g");
                assert_eq!(longer, "go");
            }
            other => panic!("expected ambiguity error, got {other:?}"),
        }
    }

    #[test]
    fn bracket_pair_is_rejected_by_default_and_allowed_on_opt_in() {
        let pair = raw(&[("]", "tab-next"), ("]]", "page-next")]);
        assert!(
            Keymap::from_raw(&pair).is_err(),
            "strict mode must reject the collision"
        );
        assert!(
            Keymap::from_raw_with(&pair, true).is_ok(),
            "opt-in must permit it"
        );
    }

    #[test]
    fn prefix_timeout_resolution_fires_the_short_binding_on_timeout() {
        let map =
            Keymap::from_raw_with(&raw(&[("]", "tab-next"), ("]]", "page-next")]), true).unwrap();
        let mut seq = KeySequence::new();
        // First `]` waits rather than firing, because `]]` might still arrive.
        assert_eq!(
            seq.feed(&map, KeyChord::char(']')),
            KeyOutcome::Pending("]".into())
        );
        // A second `]` completes the longer binding.
        assert_eq!(
            seq.feed(&map, KeyChord::char(']')),
            KeyOutcome::Action("page-next".into())
        );
        // Whereas a timeout fires the shorter one.
        seq.feed(&map, KeyChord::char(']'));
        assert_eq!(seq.timeout(&map), KeyOutcome::Action("tab-next".into()));
    }

    #[test]
    fn default_tab_bindings_use_vims_own_gt() {
        let map = Keymap::default_validated();
        assert_eq!(
            map.action(&KeyChord::parse_sequence("gt").unwrap()),
            Some("tab-next")
        );
        assert_eq!(
            map.action(&KeyChord::parse_sequence("gT").unwrap()),
            Some("tab-prev")
        );
        assert_eq!(
            map.action(&KeyChord::parse_sequence("]]").unwrap()),
            Some("page-next")
        );
    }

    #[test]
    fn two_key_sequence_fires_on_the_second_key() {
        let map = Keymap::from_raw(&raw(&[("go", "open"), ("gs", "search")])).unwrap();
        let mut seq = KeySequence::new();
        assert_eq!(
            seq.feed(&map, KeyChord::char('g')),
            KeyOutcome::Pending("g".into())
        );
        assert_eq!(
            seq.feed(&map, KeyChord::char('o')),
            KeyOutcome::Action("open".into())
        );
        assert!(seq.is_idle());
    }

    #[test]
    fn unbound_sequence_resets() {
        let map = Keymap::from_raw(&raw(&[("go", "open")])).unwrap();
        let mut seq = KeySequence::new();
        seq.feed(&map, KeyChord::char('g'));
        assert_eq!(seq.feed(&map, KeyChord::char('z')), KeyOutcome::Unbound);
        assert!(seq.is_idle());
    }

    #[test]
    fn digits_are_counts_not_link_indices() {
        let map = Keymap::from_raw(&raw(&[("j", "scroll-down")])).unwrap();
        let mut seq = KeySequence::new();
        seq.feed(&map, KeyChord::char('5'));
        assert_eq!(seq.count(), 5);
        assert_eq!(
            seq.feed(&map, KeyChord::char('j')),
            KeyOutcome::Action("scroll-down".into())
        );
        assert_eq!(
            seq.count(),
            5,
            "count survives until the caller consumes it"
        );
        seq.reset();
        assert_eq!(seq.count(), 1);
    }

    #[test]
    fn multi_digit_counts_accumulate() {
        let map = Keymap::from_raw(&raw(&[("j", "scroll-down")])).unwrap();
        let mut seq = KeySequence::new();
        for c in ['1', '2', '3'] {
            seq.feed(&map, KeyChord::char(c));
        }
        assert_eq!(seq.count(), 123);
    }

    #[test]
    fn leading_zero_is_not_a_count() {
        let map = Keymap::from_raw(&raw(&[("0", "line-start")])).unwrap();
        let mut seq = KeySequence::new();
        assert_eq!(
            seq.feed(&map, KeyChord::char('0')),
            KeyOutcome::Action("line-start".into())
        );
    }

    #[test]
    fn empty_action_unbinds() {
        let base = raw(&[("q", "quit"), ("r", "reload")]);
        let over = raw(&[("q", "")]);
        let map = Keymap::with_overrides(&base, &over).unwrap();
        assert!(map.action(&[KeyChord::char('q')]).is_none());
        assert!(map.action(&[KeyChord::char('r')]).is_some());
    }

    #[test]
    fn overrides_replace_defaults() {
        let map =
            Keymap::with_overrides(&raw(&[("q", "quit")]), &raw(&[("q", "tab-close")])).unwrap();
        assert_eq!(map.action(&[KeyChord::char('q')]), Some("tab-close"));
    }

    #[test]
    fn overrides_that_create_ambiguity_are_rejected() {
        let base = raw(&[("go", "open")]);
        let over = raw(&[("g", "home")]);
        assert!(Keymap::with_overrides(&base, &over).is_err());
    }

    #[test]
    fn keys_for_action_supports_help_display() {
        let map = Keymap::default_validated();
        assert!(map.keys_for("quit").contains(&"q".to_string()));
        assert!(
            map.keys_for("scroll-down").len() >= 2,
            "j and <Down> both scroll"
        );
    }

    #[test]
    fn timeout_clears_a_dangling_prefix() {
        let map = Keymap::from_raw(&raw(&[("go", "open")])).unwrap();
        let mut seq = KeySequence::new();
        seq.feed(&map, KeyChord::char('g'));
        assert_eq!(seq.timeout(&map), KeyOutcome::Unbound);
        assert!(seq.is_idle());
    }

    #[test]
    fn ctrl_keys_are_single_chords() {
        let map = Keymap::from_raw(&raw(&[("<C-d>", "scroll-half-down")])).unwrap();
        let mut seq = KeySequence::new();
        assert_eq!(
            seq.feed(&map, KeyChord::ctrl('d')),
            KeyOutcome::Action("scroll-half-down".into())
        );
    }

    #[test]
    fn special_keys_dispatch() {
        let map = Keymap::default_validated();
        let mut seq = KeySequence::new();
        assert_eq!(
            seq.feed(&map, KeyChord::plain(Key::Tab)),
            KeyOutcome::Action("focus-next".into())
        );
    }
}
