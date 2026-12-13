//! An HTTP cache honouring `ETag`, `Last-Modified`, and `Cache-Control` (§15).
//!
//! Bounded by construction: every entry has a size cap, the store has a total cap, and
//! eviction is LRU by bytes rather than by entry count. "Never unbounded" is the whole
//! requirement — an unbounded disk cache is a slow-motion disk-full bug.

use crate::urls::normalize_for_key;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use url::Url;

/// What the caller wants from the cache on this request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CacheMode {
    /// Use a fresh entry; revalidate a stale one.
    #[default]
    Normal,
    /// Ignore what we have and revalidate unconditionally — the `R` key.
    Reload,
    /// Never touch the network. Used by the offline store.
    OnlyIfCached,
    /// Do not read or write the cache.
    Bypass,
}

/// Metadata for one cached response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheEntry {
    pub url: String,
    pub status: u16,
    pub content_type: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    /// When the entry stops being fresh without revalidation.
    pub expires_at: Option<SystemTime>,
    pub stored_at: SystemTime,
    pub last_access: SystemTime,
    pub size: u64,
    /// `no-store` responses are never written; this records `no-cache`, which means
    /// "revalidate every time" rather than "do not keep".
    pub must_revalidate: bool,
    /// The `Content-Encoding` and other headers a re-served response needs.
    pub headers: Vec<(String, String)>,
}

impl CacheEntry {
    #[must_use]
    pub fn is_fresh(&self, now: SystemTime) -> bool {
        if self.must_revalidate {
            return false;
        }
        self.expires_at.is_some_and(|e| e > now)
    }

    /// Can we at least ask the server "has this changed?"
    #[must_use]
    pub fn can_revalidate(&self) -> bool {
        self.etag.is_some() || self.last_modified.is_some()
    }
}

/// Parsed `Cache-Control` directives we act on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheControl {
    pub no_store: bool,
    pub no_cache: bool,
    pub max_age: Option<u64>,
    pub private: bool,
    pub immutable: bool,
}

impl CacheControl {
    #[must_use]
    pub fn parse(header: &str) -> Self {
        let mut cc = Self::default();
        for part in header.split(',') {
            let part = part.trim();
            let (k, v) = part
                .split_once('=')
                .map_or((part, ""), |(k, v)| (k, v.trim()));
            match k.to_ascii_lowercase().as_str() {
                "no-store" => cc.no_store = true,
                "no-cache" => cc.no_cache = true,
                "private" => cc.private = true,
                "immutable" => cc.immutable = true,
                "max-age" | "s-maxage" => {
                    if let Ok(n) = v.trim_matches('"').parse::<u64>() {
                        cc.max_age = Some(cc.max_age.map_or(n, |prev| prev.min(n)));
                    }
                }
                _ => {}
            }
        }
        cc
    }

    /// May this response be written to disk at all?
    #[must_use]
    pub const fn is_storable(&self) -> bool {
        !self.no_store
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CacheError {
    #[error("cache I/O error at {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("cache metadata is corrupt: {0}")]
    Corrupt(String),
}

/// A disk-backed, size-bounded HTTP cache.
#[derive(Debug)]
pub struct HttpCache {
    dir: PathBuf,
    index: HashMap<String, CacheEntry>,
    total_bytes: u64,
    max_bytes: u64,
    max_entry_bytes: u64,
    enabled: bool,
}

impl HttpCache {
    /// Open (or create) a cache. A broken cache directory disables caching rather than
    /// failing startup — a browser that will not run because its cache is corrupt is
    /// worse than a slow one.
    #[must_use]
    pub fn open(dir: &Path, max_bytes: u64, max_entry_bytes: u64, enabled: bool) -> Self {
        let mut cache = Self {
            dir: dir.to_path_buf(),
            index: HashMap::new(),
            total_bytes: 0,
            max_bytes,
            max_entry_bytes,
            enabled,
        };
        if enabled {
            if std::fs::create_dir_all(dir).is_err() {
                cache.enabled = false;
                return cache;
            }
            cache.load_index();
        }
        cache
    }

    #[must_use]
    pub fn disabled() -> Self {
        Self {
            dir: PathBuf::new(),
            index: HashMap::new(),
            total_bytes: 0,
            max_bytes: 0,
            max_entry_bytes: 0,
            enabled: false,
        }
    }

    fn load_index(&mut self) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for e in entries.flatten() {
            let path = e.path();
            if path
                .extension()
                .is_none_or(|x| !x.eq_ignore_ascii_case("meta"))
            {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Ok(entry) = serde_json::from_str::<CacheEntry>(&text) else {
                // A corrupt metadata file takes its body with it.
                let _ = std::fs::remove_file(&path);
                continue;
            };
            let Some(key) = path.file_stem().map(|s| s.to_string_lossy().into_owned()) else {
                continue;
            };
            self.total_bytes += entry.size;
            self.index.insert(key, entry);
        }
        self.evict_to_fit();
    }

    #[must_use]
    pub fn key_for(url: &Url) -> String {
        let mut h = Sha256::new();
        h.update(normalize_for_key(url).as_bytes());
        format!("{:x}", h.finalize())
    }

    fn meta_path(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{key}.meta"))
    }

    fn body_path(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{key}.body"))
    }

    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    #[must_use]
    pub const fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    #[must_use]
    pub fn entry_count(&self) -> usize {
        self.index.len()
    }

    /// Look up an entry without reading its body.
    #[must_use]
    pub fn peek(&self, url: &Url) -> Option<&CacheEntry> {
        if !self.enabled {
            return None;
        }
        self.index.get(&Self::key_for(url))
    }

    /// Read a cached response, updating its access time.
    pub fn get(&mut self, url: &Url) -> Option<(CacheEntry, Vec<u8>)> {
        if !self.enabled {
            return None;
        }
        let key = Self::key_for(url);
        let entry = self.index.get(&key)?.clone();
        let body = std::fs::read(self.body_path(&key)).ok()?;
        if body.len() as u64 != entry.size {
            // Metadata and body disagree; treat as a miss and clean up.
            self.remove_key(&key);
            return None;
        }
        if let Some(e) = self.index.get_mut(&key) {
            e.last_access = SystemTime::now();
        }
        Some((entry, body))
    }

    /// Store a response.
    ///
    /// Returns `false` without erroring when the response is not cacheable or is too
    /// large — that is a routine outcome, not a failure.
    pub fn put(&mut self, url: &Url, entry: CacheEntry, body: &[u8]) -> bool {
        if !self.enabled {
            return false;
        }
        if body.len() as u64 > self.max_entry_bytes {
            return false;
        }
        if !(200..400).contains(&entry.status) {
            return false;
        }
        let key = Self::key_for(url);
        self.remove_key(&key);

        let mut entry = entry;
        entry.size = body.len() as u64;
        entry.last_access = SystemTime::now();

        let Ok(meta) = serde_json::to_string(&entry) else {
            return false;
        };
        if std::fs::write(self.body_path(&key), body).is_err() {
            return false;
        }
        if std::fs::write(self.meta_path(&key), meta).is_err() {
            let _ = std::fs::remove_file(self.body_path(&key));
            return false;
        }
        self.total_bytes += entry.size;
        self.index.insert(key, entry);
        self.evict_to_fit();
        true
    }

    /// Update an entry's freshness after a `304 Not Modified`.
    pub fn refresh(&mut self, url: &Url, expires_at: Option<SystemTime>, etag: Option<String>) {
        let key = Self::key_for(url);
        if let Some(e) = self.index.get_mut(&key) {
            e.expires_at = expires_at;
            e.stored_at = SystemTime::now();
            e.last_access = SystemTime::now();
            if etag.is_some() {
                e.etag = etag;
            }
            if let Ok(meta) = serde_json::to_string(&e) {
                let _ = std::fs::write(self.dir.join(format!("{key}.meta")), meta);
            }
        }
    }

    fn remove_key(&mut self, key: &str) {
        if let Some(e) = self.index.remove(key) {
            self.total_bytes = self.total_bytes.saturating_sub(e.size);
        }
        let _ = std::fs::remove_file(self.meta_path(key));
        let _ = std::fs::remove_file(self.body_path(key));
    }

    pub fn remove(&mut self, url: &Url) {
        let key = Self::key_for(url);
        self.remove_key(&key);
    }

    /// Evict least-recently-used entries until the total fits the budget.
    fn evict_to_fit(&mut self) {
        if self.total_bytes <= self.max_bytes {
            return;
        }
        let mut keys: Vec<(String, SystemTime)> = self
            .index
            .iter()
            .map(|(k, v)| (k.clone(), v.last_access))
            .collect();
        keys.sort_by_key(|(_, t)| *t);
        for (key, _) in keys {
            if self.total_bytes <= self.max_bytes {
                break;
            }
            self.remove_key(&key);
        }
    }

    /// `:cache clear`.
    pub fn clear(&mut self) {
        let keys: Vec<String> = self.index.keys().cloned().collect();
        for k in keys {
            self.remove_key(&k);
        }
        self.total_bytes = 0;
    }
}

/// Compute an expiry time from response headers.
#[must_use]
pub fn expiry_from_headers(
    cache_control: Option<&str>,
    expires: Option<&str>,
    now: SystemTime,
) -> Option<SystemTime> {
    if let Some(cc) = cache_control {
        let parsed = CacheControl::parse(cc);
        if parsed.no_store {
            return None;
        }
        if let Some(age) = parsed.max_age {
            return now.checked_add(Duration::from_secs(age));
        }
        if parsed.no_cache {
            return None;
        }
    }
    expires.and_then(crate::cookies::parse_http_date)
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

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn entry(status: u16, size: u64) -> CacheEntry {
        CacheEntry {
            url: "https://a.test/".into(),
            status,
            content_type: Some("text/html".into()),
            etag: Some("\"v1\"".into()),
            last_modified: None,
            expires_at: SystemTime::now().checked_add(Duration::from_secs(3600)),
            stored_at: SystemTime::now(),
            last_access: SystemTime::now(),
            size,
            must_revalidate: false,
            headers: Vec::new(),
        }
    }

    fn cache(dir: &Path, max: u64) -> HttpCache {
        HttpCache::open(dir, max, max, true)
    }

    #[test]
    fn stores_and_retrieves() {
        let d = tempfile::tempdir().unwrap();
        let mut c = cache(d.path(), 1_000_000);
        let url = u("https://a.test/page");
        assert!(c.put(&url, entry(200, 0), b"hello"));
        let (e, body) = c.get(&url).unwrap();
        assert_eq!(body, b"hello");
        assert_eq!(e.status, 200);
    }

    #[test]
    fn misses_for_unknown_urls() {
        let d = tempfile::tempdir().unwrap();
        let mut c = cache(d.path(), 1_000_000);
        assert!(c.get(&u("https://a.test/nope")).is_none());
    }

    #[test]
    fn fragment_does_not_affect_the_key() {
        let d = tempfile::tempdir().unwrap();
        let mut c = cache(d.path(), 1_000_000);
        c.put(&u("https://a.test/p#one"), entry(200, 0), b"x");
        assert!(c.get(&u("https://a.test/p#two")).is_some());
    }

    #[test]
    fn oversized_entries_are_refused() {
        let d = tempfile::tempdir().unwrap();
        let mut c = HttpCache::open(d.path(), 1_000_000, 10, true);
        assert!(!c.put(&u("https://a.test/big"), entry(200, 0), &[0u8; 100]));
        assert_eq!(c.entry_count(), 0);
    }

    #[test]
    fn lru_eviction_keeps_the_cache_within_budget() {
        let d = tempfile::tempdir().unwrap();
        let mut c = HttpCache::open(d.path(), 300, 1000, true);
        for i in 0..10 {
            c.put(
                &u(&format!("https://a.test/{i}")),
                entry(200, 0),
                &[b'x'; 100],
            );
        }
        assert!(
            c.total_bytes() <= 300,
            "cache grew past its budget: {}",
            c.total_bytes()
        );
        assert!(c.entry_count() <= 3);
    }

    #[test]
    fn eviction_removes_the_least_recently_used() {
        let d = tempfile::tempdir().unwrap();
        let mut c = HttpCache::open(d.path(), 250, 1000, true);
        c.put(&u("https://a.test/keep"), entry(200, 0), &[b'x'; 100]);
        std::thread::sleep(Duration::from_millis(5));
        c.put(&u("https://a.test/old"), entry(200, 0), &[b'x'; 100]);
        std::thread::sleep(Duration::from_millis(5));
        // Touch "keep" so "old" becomes the eviction candidate.
        let _ = c.get(&u("https://a.test/keep"));
        c.put(&u("https://a.test/new"), entry(200, 0), &[b'x'; 100]);
        assert!(c.peek(&u("https://a.test/keep")).is_some());
        assert!(c.peek(&u("https://a.test/old")).is_none());
    }

    #[test]
    fn non_success_responses_are_not_cached() {
        let d = tempfile::tempdir().unwrap();
        let mut c = cache(d.path(), 1_000_000);
        assert!(!c.put(&u("https://a.test/x"), entry(500, 0), b"error"));
        assert!(!c.put(&u("https://a.test/y"), entry(404, 0), b"missing"));
    }

    #[test]
    fn index_survives_reopening() {
        let d = tempfile::tempdir().unwrap();
        {
            let mut c = cache(d.path(), 1_000_000);
            c.put(&u("https://a.test/p"), entry(200, 0), b"persisted");
        }
        let mut c = cache(d.path(), 1_000_000);
        assert_eq!(c.get(&u("https://a.test/p")).unwrap().1, b"persisted");
    }

    #[test]
    fn corrupt_metadata_is_discarded_not_fatal() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("deadbeef.meta"), "{not json").unwrap();
        let c = cache(d.path(), 1_000_000);
        assert_eq!(c.entry_count(), 0);
        assert!(c.is_enabled());
    }

    #[test]
    fn body_and_metadata_mismatch_is_a_miss() {
        let d = tempfile::tempdir().unwrap();
        let mut c = cache(d.path(), 1_000_000);
        let url = u("https://a.test/p");
        c.put(&url, entry(200, 0), b"hello");
        let key = HttpCache::key_for(&url);
        std::fs::write(d.path().join(format!("{key}.body")), b"truncated!!").unwrap();
        assert!(c.get(&url).is_none());
    }

    #[test]
    fn cache_control_parsing() {
        let cc = CacheControl::parse("max-age=600, public");
        assert_eq!(cc.max_age, Some(600));
        assert!(!cc.no_store);

        let cc = CacheControl::parse("no-store, no-cache");
        assert!(cc.no_store && cc.no_cache);
        assert!(!cc.is_storable());

        // The most restrictive max-age wins when both forms appear.
        assert_eq!(
            CacheControl::parse("max-age=600, s-maxage=60").max_age,
            Some(60)
        );
    }

    #[test]
    fn no_store_yields_no_expiry() {
        assert!(expiry_from_headers(Some("no-store"), None, SystemTime::now()).is_none());
    }

    #[test]
    fn max_age_sets_expiry_in_the_future() {
        let now = SystemTime::now();
        let e = expiry_from_headers(Some("max-age=3600"), None, now).unwrap();
        assert!(e > now);
    }

    #[test]
    fn expires_header_is_honoured_when_cache_control_is_absent() {
        let e = expiry_from_headers(
            None,
            Some("Sun, 06 Nov 2094 08:49:37 GMT"),
            SystemTime::now(),
        );
        assert!(e.is_some());
    }

    #[test]
    fn freshness_and_revalidation_flags() {
        let mut e = entry(200, 5);
        assert!(e.is_fresh(SystemTime::now()));
        assert!(e.can_revalidate());
        e.must_revalidate = true;
        assert!(!e.is_fresh(SystemTime::now()));
        e.etag = None;
        e.last_modified = None;
        assert!(!e.can_revalidate());
    }

    #[test]
    fn disabled_cache_does_nothing() {
        let mut c = HttpCache::disabled();
        assert!(!c.put(&u("https://a.test/x"), entry(200, 0), b"x"));
        assert!(c.get(&u("https://a.test/x")).is_none());
    }

    #[test]
    fn clear_empties_the_store() {
        let d = tempfile::tempdir().unwrap();
        let mut c = cache(d.path(), 1_000_000);
        for i in 0..5 {
            c.put(&u(&format!("https://a.test/{i}")), entry(200, 0), b"x");
        }
        c.clear();
        assert_eq!(c.entry_count(), 0);
        assert_eq!(c.total_bytes(), 0);
    }
}
