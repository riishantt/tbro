//! # sem-store
//!
//! Persistence: history with full-text search, bookmarks, downloads, cookies, offline
//! pages, and reading positions.
//!
//! ## Why `SQLite` FTS5 instead of `tantivy`
//!
//! §21.1 names `tantivy` for the history index. This uses `SQLite`'s FTS5 instead. The
//! reason is the memory budget: a `tantivy` index writer reserves a heap arena measured
//! in tens of megabytes, against a whole-process target of 40 MB (§24.1). FTS5 lives in
//! the database we already open — no extra dependency, no second on-disk format, no
//! separate memory pool. The cost is weaker relevance ranking, which is acceptable for
//! "find that page I read last week"; that is what the feature is for.
//!
//! ## Offline pages
//!
//! Saved pages are content-addressed by the digest of their serialized tree, and every
//! record carries the `schema_version` it was written with. Reopening a page saved by an
//! older build is detected and reported rather than mis-parsed (§21.4).

#![forbid(unsafe_code)]
#![warn(clippy::pedantic)]
#![allow(
    clippy::module_name_repetitions,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::too_many_lines
)]
#![allow(
    // lint allowances, each with its reason:
    // SQLite's integer type is i64; counts and timestamps cross that boundary
    clippy::cast_possible_wrap,
    // lookup tables
    clippy::match_same_arms,
)]

pub mod schema;

use rusqlite::{params, Connection, OptionalExtension};
use sem_core::{Document, NodeId, PagePattern, SafeText, ZapRule};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use url::Url;
// `write!` into a `String` never fails; the results are discarded deliberately.
use std::fmt::Write as _;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("could not read or write {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("the saved page could not be decoded: {0}")]
    Decode(String),
    #[error(
        "this page was saved with an older version of tbro (format {found}, this build \
         reads {expected}). Press r to fetch it again."
    )]
    SchemaMismatch { found: u16, expected: u16 },
    #[error("no saved copy of {0}")]
    NotSaved(String),
}

/// One history entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry {
    pub id: i64,
    pub url: String,
    pub title: String,
    pub pattern: String,
    pub visit_count: u32,
    pub last_visit: i64,
}

/// One bookmark.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bookmark {
    pub id: i64,
    pub url: String,
    pub title: String,
    /// Folders are tags (§21.2).
    pub tags: Vec<String>,
    pub added_at: i64,
}

/// One completed download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadRecord {
    pub id: i64,
    pub url: String,
    pub path: String,
    pub bytes: u64,
    pub content_type: Option<String>,
    pub started_at: i64,
    pub finished_at: Option<i64>,
}

/// One saved page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfflineEntry {
    pub id: i64,
    pub url: String,
    pub title: String,
    pub digest: String,
    pub schema_version: u16,
    pub source_kind: String,
    pub bytes: u64,
    pub saved_at: i64,
}

/// Where the user got to in a page (§22).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadingPosition {
    pub node_id: NodeId,
    pub percent: u8,
}

/// A full-text search hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub url: String,
    pub title: String,
    /// A snippet with the match marked by `[` and `]`.
    pub snippet: String,
}

/// The profile store.
pub struct Store {
    conn: Connection,
    offline_dir: PathBuf,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("offline_dir", &self.offline_dir)
            .finish_non_exhaustive()
    }
}

impl Store {
    /// Open (or create) the profile database.
    pub fn open(db_path: &Path, offline_dir: &Path) -> Result<Self, StoreError> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| StoreError::Io {
                path: parent.display().to_string(),
                source,
            })?;
        }
        std::fs::create_dir_all(offline_dir).map_err(|source| StoreError::Io {
            path: offline_dir.display().to_string(),
            source,
        })?;
        let conn = Connection::open(db_path)?;
        schema::migrate(&conn)?;
        Ok(Self {
            conn,
            offline_dir: offline_dir.to_path_buf(),
        })
    }

    /// An in-memory store, for tests and `--private`.
    pub fn in_memory() -> Result<Self, StoreError> {
        let conn = Connection::open_in_memory()?;
        schema::migrate(&conn)?;
        Ok(Self {
            conn,
            offline_dir: std::env::temp_dir().join("tbro-offline-memory"),
        })
    }

    #[must_use]
    pub fn schema_version(&self) -> u32 {
        self.conn
            .query_row(
                "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0)
    }

    // ---------------------------------------------------------------------
    // History
    // ---------------------------------------------------------------------

    /// Record a visit and index the page's text.
    pub fn record_visit(&self, doc: &Document) -> Result<(), StoreError> {
        let Some(url) = &doc.url else { return Ok(()) };
        // Internal pages are navigation, not history worth keeping.
        if sem_core::is_internal_scheme(url.scheme()) {
            return Ok(());
        }
        let url_s = url.as_str();
        let title = doc.display_title();
        let now = schema::now_secs();

        let now_ms = schema::now_millis();
        self.conn.execute(
            "INSERT INTO history
                 (url, title, pattern, visit_count, first_visit, last_visit, last_visit_ms)
             VALUES (?1, ?2, ?3, 1, ?4, ?4, ?5)
             ON CONFLICT(url) DO UPDATE SET
                 title         = excluded.title,
                 pattern       = excluded.pattern,
                 visit_count   = history.visit_count + 1,
                 last_visit    = excluded.last_visit,
                 last_visit_ms = excluded.last_visit_ms",
            params![url_s, title, doc.pattern.badge(), now, now_ms],
        )?;

        self.index_text(url_s, &title, &doc.plain_text())?;
        Ok(())
    }

    /// Add or replace a page in the full-text index.
    pub fn index_text(&self, url: &str, title: &str, body: &str) -> Result<(), StoreError> {
        // Cap the indexed body: a 32 MiB page would otherwise bloat the index for no
        // gain, since nobody searches the ten-thousandth paragraph.
        const MAX_INDEXED: usize = 256 * 1024;
        let body = if body.len() > MAX_INDEXED {
            let end = body
                .char_indices()
                .take_while(|(i, _)| *i < MAX_INDEXED)
                .last()
                .map_or(0, |(i, c)| i + c.len_utf8());
            &body[..end]
        } else {
            body
        };
        self.conn
            .execute("DELETE FROM page_text WHERE url = ?1", [url])?;
        self.conn.execute(
            "INSERT INTO page_text (url, title, body) VALUES (?1, ?2, ?3)",
            params![url, title, body],
        )?;
        Ok(())
    }

    /// Most recent history entries.
    pub fn history(&self, limit: u32) -> Result<Vec<HistoryEntry>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, url, title, pattern, visit_count, last_visit
             FROM history ORDER BY last_visit_ms DESC, id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit], |r| {
            Ok(HistoryEntry {
                id: r.get(0)?,
                url: r.get(1)?,
                title: r.get(2)?,
                pattern: r.get(3)?,
                visit_count: r.get::<_, i64>(4)? as u32,
                last_visit: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Full-text search across everything read, including PDFs and offline pages (§21.1).
    pub fn search_text(&self, query: &str, limit: u32) -> Result<Vec<SearchHit>, StoreError> {
        let q = fts_query(query);
        if q.is_empty() {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare(
            "SELECT url, title, snippet(page_text, 2, '[', ']', '…', 12)
             FROM page_text WHERE page_text MATCH ?1
             ORDER BY rank LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![q, limit], |r| {
            Ok(SearchHit {
                url: r.get(0)?,
                title: r.get(1)?,
                snippet: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Substring search over history URLs and titles, for the `hh` list filter.
    pub fn search_history(&self, query: &str, limit: u32) -> Result<Vec<HistoryEntry>, StoreError> {
        let like = format!("%{}%", query.replace('%', "\\%").replace('_', "\\_"));
        let mut stmt = self.conn.prepare(
            "SELECT id, url, title, pattern, visit_count, last_visit FROM history
             WHERE title LIKE ?1 ESCAPE '\\' OR url LIKE ?1 ESCAPE '\\'
             ORDER BY last_visit_ms DESC, id DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![like, limit], |r| {
            Ok(HistoryEntry {
                id: r.get(0)?,
                url: r.get(1)?,
                title: r.get(2)?,
                pattern: r.get(3)?,
                visit_count: r.get::<_, i64>(4)? as u32,
                last_visit: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn delete_history(&self, url: &str) -> Result<(), StoreError> {
        self.conn
            .execute("DELETE FROM history WHERE url = ?1", [url])?;
        self.conn
            .execute("DELETE FROM page_text WHERE url = ?1", [url])?;
        Ok(())
    }

    pub fn clear_history(&self) -> Result<(), StoreError> {
        self.conn.execute("DELETE FROM history", [])?;
        self.conn.execute("DELETE FROM page_text", [])?;
        Ok(())
    }

    /// Apply the retention policy. Zero days means keep forever.
    pub fn prune_history(&self, retention_days: u32) -> Result<usize, StoreError> {
        if retention_days == 0 {
            return Ok(0);
        }
        let cutoff = schema::now_secs() - i64::from(retention_days) * 86_400;
        let n = self
            .conn
            .execute("DELETE FROM history WHERE last_visit < ?1", [cutoff])?;
        self.conn.execute(
            "DELETE FROM page_text WHERE url NOT IN (SELECT url FROM history)
             AND url NOT IN (SELECT url FROM offline)",
            [],
        )?;
        Ok(n)
    }

    // ---------------------------------------------------------------------
    // Bookmarks
    // ---------------------------------------------------------------------

    pub fn add_bookmark(&self, url: &Url, title: &str, tags: &[String]) -> Result<(), StoreError> {
        self.conn.execute(
            "INSERT INTO bookmarks (url, title, tags, added_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(url) DO UPDATE SET title = excluded.title, tags = excluded.tags",
            params![url.as_str(), title, tags.join(","), schema::now_secs()],
        )?;
        Ok(())
    }

    pub fn remove_bookmark(&self, url: &str) -> Result<bool, StoreError> {
        Ok(self
            .conn
            .execute("DELETE FROM bookmarks WHERE url = ?1", [url])?
            > 0)
    }

    pub fn is_bookmarked(&self, url: &str) -> Result<bool, StoreError> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM bookmarks WHERE url = ?1",
            [url],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    pub fn bookmarks(&self) -> Result<Vec<Bookmark>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, url, title, tags, added_at FROM bookmarks ORDER BY added_at DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            let tags: String = r.get(3)?;
            Ok(Bookmark {
                id: r.get(0)?,
                url: r.get(1)?,
                title: r.get(2)?,
                tags: tags
                    .split(',')
                    .filter(|t| !t.trim().is_empty())
                    .map(str::to_string)
                    .collect(),
                added_at: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    // -----------------------------------------------------------------
    // Zap rules (§8)
    // -----------------------------------------------------------------

    /// Store an element-hiding rule. Re-zapping the same element refreshes its preview
    /// rather than accumulating duplicates.
    pub fn add_zap(&self, rule: &ZapRule) -> Result<i64, StoreError> {
        self.conn.execute(
            "INSERT INTO zap_rules (domain, selector, preview, created_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(domain, selector) DO UPDATE SET preview = excluded.preview",
            params![
                rule.domain.to_ascii_lowercase(),
                rule.selector,
                rule.preview,
                schema::now_secs()
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Every rule, newest first.
    pub fn zaps(&self) -> Result<Vec<ZapRule>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, domain, selector, preview, created_at
             FROM zap_rules ORDER BY domain ASC, created_at DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            let created: i64 = r.get(4)?;
            Ok(ZapRule {
                id: r.get(0)?,
                domain: r.get(1)?,
                selector: r.get(2)?,
                preview: r.get(3)?,
                created_at: std::time::UNIX_EPOCH
                    + std::time::Duration::from_secs(created.max(0) as u64),
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// The rules that apply to `host`, including wildcard rules.
    ///
    /// Domain scoping is decided in Rust rather than SQL because `example.com` has to
    /// cover `www.example.com` too, and a `LIKE` that did the same job would also match
    /// `notexample.com`.
    pub fn zaps_for_host(&self, host: &str) -> Result<Vec<ZapRule>, StoreError> {
        let mut all = self.zaps()?;
        all.retain(|r| r.applies_to(host));
        Ok(all)
    }

    /// Forget one rule by id.
    pub fn remove_zap(&self, id: i64) -> Result<bool, StoreError> {
        Ok(self
            .conn
            .execute("DELETE FROM zap_rules WHERE id = ?1", [id])?
            > 0)
    }

    /// Forget every rule for one host, or all of them when `host` is `None`.
    ///
    /// This is the reset the zapper promises: what was hidden comes back on the next
    /// load, and nothing else changes. A rule scoped to every site survives a per-host
    /// reset — it was not made here, and clearing one site is not a request to drop it.
    pub fn clear_zaps(&self, host: Option<&str>) -> Result<usize, StoreError> {
        let Some(host) = host else {
            return Ok(self.conn.execute("DELETE FROM zap_rules", [])?);
        };
        let doomed: Vec<i64> = self
            .zaps_for_host(host)?
            .iter()
            .filter(|r| r.domain != sem_core::ALL_SITES)
            .map(|r| r.id)
            .filter(|id| *id != 0)
            .collect();
        let mut n = 0;
        for id in doomed {
            n += self
                .conn
                .execute("DELETE FROM zap_rules WHERE id = ?1", [id])?;
        }
        Ok(n)
    }

    /// Export bookmarks as JSON (§21.2).
    pub fn export_bookmarks_json(&self) -> Result<String, StoreError> {
        let marks = self.bookmarks()?;
        let value: Vec<serde_json::Value> = marks
            .iter()
            .map(|b| {
                serde_json::json!({
                    "url": b.url,
                    "title": b.title,
                    "tags": b.tags,
                    "added_at": b.added_at,
                })
            })
            .collect();
        Ok(serde_json::to_string_pretty(&value).unwrap_or_else(|_| "[]".into()))
    }

    /// Export bookmarks as Netscape HTML, the format every browser imports.
    pub fn export_bookmarks_netscape(&self) -> Result<String, StoreError> {
        let mut out = String::from(
            "<!DOCTYPE NETSCAPE-Bookmark-file-1>\n\
             <META HTTP-EQUIV=\"Content-Type\" CONTENT=\"text/html; charset=UTF-8\">\n\
             <TITLE>Bookmarks</TITLE>\n<H1>Bookmarks</H1>\n<DL><p>\n",
        );
        for b in self.bookmarks()? {
            let _ = writeln!(
                out,
                "    <DT><A HREF=\"{}\" ADD_DATE=\"{}\" TAGS=\"{}\">{}</A>",
                escape_html(&b.url),
                b.added_at,
                escape_html(&b.tags.join(",")),
                escape_html(&b.title)
            );
        }
        out.push_str("</DL><p>\n");
        Ok(out)
    }

    /// Import bookmarks from the JSON export format.
    pub fn import_bookmarks_json(&self, json: &str) -> Result<usize, StoreError> {
        let Ok(value) = serde_json::from_str::<Vec<serde_json::Value>>(json) else {
            return Err(StoreError::Decode("bookmark JSON is not an array".into()));
        };
        let mut n = 0;
        for item in value {
            let Some(url_s) = item.get("url").and_then(|u| u.as_str()) else {
                continue;
            };
            let Ok(url) = Url::parse(url_s) else { continue };
            let title = item.get("title").and_then(|t| t.as_str()).unwrap_or("");
            let tags: Vec<String> = item
                .get("tags")
                .and_then(|t| t.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            self.add_bookmark(&url, title, &tags)?;
            n += 1;
        }
        Ok(n)
    }

    // ---------------------------------------------------------------------
    // Downloads
    // ---------------------------------------------------------------------

    pub fn record_download(
        &self,
        url: &str,
        path: &Path,
        bytes: u64,
        content_type: Option<&str>,
    ) -> Result<(), StoreError> {
        let now = schema::now_secs();
        self.conn.execute(
            "INSERT INTO downloads (url, path, bytes, content_type, started_at, finished_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            params![
                url,
                path.display().to_string(),
                bytes as i64,
                content_type,
                now
            ],
        )?;
        Ok(())
    }

    pub fn downloads(&self, limit: u32) -> Result<Vec<DownloadRecord>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, url, path, bytes, content_type, started_at, finished_at
             FROM downloads ORDER BY started_at DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit], |r| {
            Ok(DownloadRecord {
                id: r.get(0)?,
                url: r.get(1)?,
                path: r.get(2)?,
                bytes: r.get::<_, i64>(3)? as u64,
                content_type: r.get(4)?,
                started_at: r.get(5)?,
                finished_at: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    // ---------------------------------------------------------------------
    // Cookies
    // ---------------------------------------------------------------------

    /// Replace the persisted cookie set.
    pub fn save_cookies(&self, cookies: &[PersistedCookie]) -> Result<(), StoreError> {
        self.conn.execute_batch("BEGIN")?;
        let result = (|| -> Result<(), StoreError> {
            self.conn.execute("DELETE FROM cookies", [])?;
            for c in cookies {
                self.conn.execute(
                    "INSERT OR REPLACE INTO cookies
                     (name, value, domain, path, expires, secure, http_only, same_site, host_only, created)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    params![
                        c.name, c.value, c.domain, c.path, c.expires,
                        i32::from(c.secure), i32::from(c.http_only), c.same_site,
                        i32::from(c.host_only), c.created
                    ],
                )?;
            }
            Ok(())
        })();
        match result {
            Ok(()) => {
                self.conn.execute_batch("COMMIT")?;
                Ok(())
            }
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    pub fn load_cookies(&self) -> Result<Vec<PersistedCookie>, StoreError> {
        let now = schema::now_secs();
        let mut stmt = self.conn.prepare(
            "SELECT name, value, domain, path, expires, secure, http_only, same_site, host_only, created
             FROM cookies WHERE expires IS NULL OR expires > ?1",
        )?;
        let rows = stmt.query_map([now], |r| {
            Ok(PersistedCookie {
                name: r.get(0)?,
                value: r.get(1)?,
                domain: r.get(2)?,
                path: r.get(3)?,
                expires: r.get(4)?,
                secure: r.get::<_, i32>(5)? != 0,
                http_only: r.get::<_, i32>(6)? != 0,
                same_site: r.get(7)?,
                host_only: r.get::<_, i32>(8)? != 0,
                created: r.get(9)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn clear_cookies(&self, domain: Option<&str>) -> Result<usize, StoreError> {
        Ok(match domain {
            Some(d) => self.conn.execute(
                "DELETE FROM cookies WHERE domain = ?1 OR domain LIKE ?2",
                params![d, format!("%.{d}")],
            )?,
            None => self.conn.execute("DELETE FROM cookies", [])?,
        })
    }

    // ---------------------------------------------------------------------
    // Offline pages (§21.4)
    // ---------------------------------------------------------------------

    /// Save a page for offline reading.
    ///
    /// The serialized tree is content-addressed, so re-saving an unchanged page costs no
    /// extra disk. The record keeps the `schema_version` it was written with.
    pub fn save_offline(&self, doc: &Document) -> Result<OfflineEntry, StoreError> {
        let Some(url) = &doc.url else {
            return Err(StoreError::Decode("cannot save a page with no URL".into()));
        };
        let json = serde_json::to_vec(doc)
            .map_err(|e| StoreError::Decode(format!("could not serialize the page: {e}")))?;
        let digest = format!("{:x}", Sha256::digest(&json));
        let path = self.offline_path(&digest);
        if !path.exists() {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|source| StoreError::Io {
                    path: parent.display().to_string(),
                    source,
                })?;
            }
            std::fs::write(&path, &json).map_err(|source| StoreError::Io {
                path: path.display().to_string(),
                source,
            })?;
        }

        let now = schema::now_secs();
        self.conn.execute(
            "INSERT INTO offline (url, title, digest, schema_version, source_kind, bytes, saved_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(url) DO UPDATE SET
                 title = excluded.title, digest = excluded.digest,
                 schema_version = excluded.schema_version, bytes = excluded.bytes,
                 saved_at = excluded.saved_at",
            params![
                url.as_str(),
                doc.display_title(),
                digest,
                i64::from(doc.schema_version),
                doc.source.label(),
                json.len() as i64,
                now
            ],
        )?;

        // Saved pages are searchable alongside history (§21.4).
        self.index_text(url.as_str(), &doc.display_title(), &doc.plain_text())?;

        Ok(OfflineEntry {
            id: self.conn.last_insert_rowid(),
            url: url.to_string(),
            title: doc.display_title(),
            digest,
            schema_version: doc.schema_version,
            source_kind: doc.source.label().to_string(),
            bytes: json.len() as u64,
            saved_at: now,
        })
    }

    /// Reopen a saved page.
    ///
    /// A page saved by an older build produces [`StoreError::SchemaMismatch`] with a
    /// re-fetch suggestion, never a silently mis-parsed document (§21.4).
    pub fn load_offline(&self, url: &str) -> Result<Document, StoreError> {
        let row: Option<(String, i64)> = self
            .conn
            .query_row(
                "SELECT digest, schema_version FROM offline WHERE url = ?1",
                [url],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((digest, version)) = row else {
            return Err(StoreError::NotSaved(url.to_string()));
        };
        let version = version as u16;
        if version != sem_core::SCHEMA_VERSION {
            return Err(StoreError::SchemaMismatch {
                found: version,
                expected: sem_core::SCHEMA_VERSION,
            });
        }
        let path = self.offline_path(&digest);
        let bytes = std::fs::read(&path).map_err(|source| StoreError::Io {
            path: path.display().to_string(),
            source,
        })?;
        let mut doc: Document = serde_json::from_slice(&bytes)
            .map_err(|e| StoreError::Decode(format!("saved page is corrupt: {e}")))?;
        doc.source = sem_core::SourceKind::Offline;
        doc.status = sem_core::PageStatus::Offline;
        Ok(doc)
    }

    pub fn offline_pages(&self) -> Result<Vec<OfflineEntry>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, url, title, digest, schema_version, source_kind, bytes, saved_at
             FROM offline ORDER BY saved_at DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(OfflineEntry {
                id: r.get(0)?,
                url: r.get(1)?,
                title: r.get(2)?,
                digest: r.get(3)?,
                schema_version: r.get::<_, i64>(4)? as u16,
                source_kind: r.get(5)?,
                bytes: r.get::<_, i64>(6)? as u64,
                saved_at: r.get(7)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn is_saved_offline(&self, url: &str) -> Result<bool, StoreError> {
        let n: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM offline WHERE url = ?1", [url], |r| {
                    r.get(0)
                })?;
        Ok(n > 0)
    }

    /// Remove a saved page, deleting its blob when nothing else references it.
    pub fn delete_offline(&self, url: &str) -> Result<(), StoreError> {
        let digest: Option<String> = self
            .conn
            .query_row("SELECT digest FROM offline WHERE url = ?1", [url], |r| {
                r.get(0)
            })
            .optional()?;
        self.conn
            .execute("DELETE FROM offline WHERE url = ?1", [url])?;
        if let Some(d) = digest {
            let still_used: i64 = self.conn.query_row(
                "SELECT COUNT(*) FROM offline WHERE digest = ?1",
                [&d],
                |r| r.get(0),
            )?;
            if still_used == 0 {
                let _ = std::fs::remove_file(self.offline_path(&d));
            }
        }
        Ok(())
    }

    fn offline_path(&self, digest: &str) -> PathBuf {
        // Two-level fan-out so a large collection does not put 100k files in one directory.
        let (a, rest) = digest.split_at(2.min(digest.len()));
        self.offline_dir.join(a).join(format!("{rest}.json"))
    }

    // ---------------------------------------------------------------------
    // Reading positions (§22)
    // ---------------------------------------------------------------------

    pub fn save_position(&self, url: &str, node: NodeId, percent: u8) -> Result<(), StoreError> {
        self.conn.execute(
            "INSERT INTO reading_positions (url, node_id, percent, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(url) DO UPDATE SET
                 node_id = excluded.node_id, percent = excluded.percent,
                 updated_at = excluded.updated_at",
            params![
                url,
                node.get() as i64,
                i64::from(percent),
                schema::now_secs()
            ],
        )?;
        Ok(())
    }

    pub fn position(&self, url: &str) -> Result<Option<ReadingPosition>, StoreError> {
        Ok(self
            .conn
            .query_row(
                "SELECT node_id, percent FROM reading_positions WHERE url = ?1",
                [url],
                |r| {
                    Ok(ReadingPosition {
                        node_id: NodeId(r.get::<_, i64>(0)? as u64),
                        percent: r.get::<_, i64>(1)? as u8,
                    })
                },
            )
            .optional()?)
    }

    /// Reclaim space after large deletions.
    pub fn vacuum(&self) -> Result<(), StoreError> {
        self.conn.execute_batch("VACUUM")?;
        Ok(())
    }
}

/// A cookie as stored on disk. Mirrors `sem_net::Cookie` without depending on it, which
/// is what keeps the network layer and the persistence layer independent (§3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    /// Seconds since the Unix epoch, or `None` for a session cookie.
    pub expires: Option<i64>,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: String,
    pub host_only: bool,
    pub created: i64,
}

/// Turn user input into an FTS5 query.
///
/// User input is not FTS5 syntax: a stray `"` or `*` is a syntax error, and an unquoted
/// `AND` means something the user did not intend. Each word becomes a quoted term with a
/// prefix match, which is what "search as you remember it" actually means.
#[must_use]
pub fn fts_query(input: &str) -> String {
    let terms: Vec<String> = input
        .split_whitespace()
        .map(|w| {
            w.chars()
                .filter(|c| c.is_alphanumeric() || *c == '\'')
                .collect::<String>()
        })
        .filter(|w| !w.is_empty())
        .map(|w| format!("\"{w}\"*"))
        .collect();
    terms.join(" ")
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Convert a pattern badge back into a `PagePattern` for the history list.
#[must_use]
pub fn pattern_from_badge(s: &str) -> PagePattern {
    PagePattern::from_label(s).unwrap_or(PagePattern::Unknown)
}

/// Title for a history row, falling back to the URL.
#[must_use]
pub fn display_title(entry: &HistoryEntry) -> SafeText {
    if entry.title.trim().is_empty() {
        SafeText::sanitize(&entry.url)
    } else {
        SafeText::sanitize(&entry.title).collapse_whitespace()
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
    use sem_core::{IdGen, Node, NodeKind, SourceKind, Span};

    fn doc(url: &str, title: &str, body: &str) -> Document {
        let mut d = Document::empty(SourceKind::Html);
        d.url = Some(Url::parse(url).unwrap());
        d.title = SafeText::sanitize(title);
        let mut g = IdGen::new();
        let p = Node::new(
            g.node(),
            NodeKind::Paragraph {
                spans: vec![Span::text(body)],
            },
        );
        d.root = Node::new(g.node(), NodeKind::Article { children: vec![p] });
        d
    }

    fn store() -> Store {
        Store::in_memory().unwrap()
    }

    #[test]
    fn a_fresh_store_is_at_the_latest_schema() {
        assert_eq!(store().schema_version(), schema::latest_version());
    }

    #[test]
    fn a_zap_rule_survives_and_scopes_to_its_site() {
        let s = store();
        s.add_zap(&ZapRule::new("example.com", ".promo").with_preview("Subscribe now"))
            .unwrap();
        s.add_zap(&ZapRule::new("other.test", "#ad")).unwrap();

        let mine = s.zaps_for_host("www.example.com").unwrap();
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].selector, ".promo");
        assert_eq!(mine[0].preview, "Subscribe now");
        assert!(s.zaps_for_host("unrelated.test").unwrap().is_empty());
        assert_eq!(s.zaps().unwrap().len(), 2);
    }

    #[test]
    fn zapping_the_same_element_twice_is_still_one_rule() {
        let s = store();
        s.add_zap(&ZapRule::new("example.com", ".promo").with_preview("first"))
            .unwrap();
        s.add_zap(&ZapRule::new("example.com", ".promo").with_preview("second"))
            .unwrap();
        let all = s.zaps().unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].preview, "second");
    }

    #[test]
    fn resetting_one_site_leaves_the_others_and_the_global_rules_alone() {
        let s = store();
        s.add_zap(&ZapRule::new("example.com", ".promo")).unwrap();
        s.add_zap(&ZapRule::new("other.test", "#ad")).unwrap();
        s.add_zap(&ZapRule::new(sem_core::ALL_SITES, ".cookie-bar"))
            .unwrap();

        assert_eq!(s.clear_zaps(Some("example.com")).unwrap(), 1);
        let left: Vec<String> = s.zaps().unwrap().into_iter().map(|r| r.domain).collect();
        assert_eq!(left.len(), 2);
        assert!(left.contains(&"other.test".to_string()));
        assert!(left.contains(&sem_core::ALL_SITES.to_string()));

        assert_eq!(s.clear_zaps(None).unwrap(), 2);
        assert!(s.zaps().unwrap().is_empty());
    }

    #[test]
    fn a_single_zap_rule_can_be_removed_by_id() {
        let s = store();
        s.add_zap(&ZapRule::new("example.com", ".a")).unwrap();
        s.add_zap(&ZapRule::new("example.com", ".b")).unwrap();
        let id = s.zaps().unwrap()[0].id;
        assert!(s.remove_zap(id).unwrap());
        assert!(!s.remove_zap(id).unwrap());
        assert_eq!(s.zaps().unwrap().len(), 1);
    }

    #[test]
    fn visits_are_recorded_and_counted() {
        let s = store();
        let d = doc("https://a.test/x", "Page X", "body text");
        s.record_visit(&d).unwrap();
        s.record_visit(&d).unwrap();
        let h = s.history(10).unwrap();
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].visit_count, 2);
        assert_eq!(h[0].title, "Page X");
    }

    #[test]
    fn internal_pages_are_not_recorded() {
        // Both spellings. The check used to name one scheme, so renaming the browser
        // would have started filling history with visits to the settings page.
        for internal in ["tbro://history", "sem://history", "tbro://settings"] {
            let s = store();
            let mut d = doc("https://a.test/x", "T", "b");
            d.url = Some(Url::parse(internal).unwrap());
            s.record_visit(&d).unwrap();
            assert!(
                s.history(10).unwrap().is_empty(),
                "{internal} should not be recorded"
            );
        }
        // And an ordinary page still is.
        let s = store();
        s.record_visit(&doc("https://a.test/x", "T", "b")).unwrap();
        assert_eq!(s.history(10).unwrap().len(), 1);
    }

    #[test]
    fn full_text_search_finds_pages_by_body() {
        // §30.12: search your own history full-text.
        let s = store();
        s.record_visit(&doc(
            "https://a.test/1",
            "Rust",
            "ownership and borrowing rules",
        ))
        .unwrap();
        s.record_visit(&doc("https://a.test/2", "Go", "goroutines and channels"))
            .unwrap();

        let hits = s.search_text("borrowing", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].url, "https://a.test/1");
        assert!(hits[0].snippet.contains('['), "snippet must mark the match");

        assert!(s.search_text("goroutines", 10).unwrap().len() == 1);
        assert!(s.search_text("nonexistent", 10).unwrap().is_empty());
    }

    #[test]
    fn search_is_prefix_matching_and_diacritic_tolerant() {
        let s = store();
        s.record_visit(&doc("https://a.test/1", "T", "ownership café"))
            .unwrap();
        assert!(
            !s.search_text("owner", 10).unwrap().is_empty(),
            "prefix match"
        );
        assert!(
            !s.search_text("cafe", 10).unwrap().is_empty(),
            "diacritic fold"
        );
    }

    #[test]
    fn fts_query_sanitizes_user_input() {
        // A stray quote or operator must not become a syntax error.
        assert_eq!(fts_query("rust ownership"), "\"rust\"* \"ownership\"*");
        assert_eq!(fts_query("a\"b OR c*"), "\"ab\"* \"OR\"* \"c\"*");
        assert!(fts_query("   ").is_empty());
    }

    #[test]
    fn search_with_hostile_input_does_not_error() {
        let s = store();
        s.record_visit(&doc("https://a.test/1", "T", "body"))
            .unwrap();
        for q in ["\"", "*", "AND OR NOT", "a\" OR \"1\"=\"1", "((("] {
            assert!(s.search_text(q, 10).is_ok(), "query {q:?} must not error");
        }
    }

    #[test]
    fn history_search_matches_title_and_url() {
        let s = store();
        s.record_visit(&doc("https://example.test/rust", "Ownership", "b"))
            .unwrap();
        assert_eq!(s.search_history("Owner", 10).unwrap().len(), 1);
        assert_eq!(s.search_history("example", 10).unwrap().len(), 1);
        assert!(s.search_history("zzz", 10).unwrap().is_empty());
    }

    #[test]
    fn history_is_ordered_newest_first_even_within_one_second() {
        // Two visits in the same second must still come back in the order they happened.
        let s = store();
        s.record_visit(&doc("https://a.test/first", "First", "x"))
            .unwrap();
        s.record_visit(&doc("https://a.test/second", "Second", "y"))
            .unwrap();
        let h = s.history(10).unwrap();
        assert_eq!(h[0].url, "https://a.test/second");
        assert_eq!(h[1].url, "https://a.test/first");
    }

    #[test]
    fn history_can_be_deleted_and_cleared() {
        let s = store();
        s.record_visit(&doc("https://a.test/1", "A", "alpha"))
            .unwrap();
        s.record_visit(&doc("https://a.test/2", "B", "beta"))
            .unwrap();
        s.delete_history("https://a.test/1").unwrap();
        assert_eq!(s.history(10).unwrap().len(), 1);
        assert!(
            s.search_text("alpha", 10).unwrap().is_empty(),
            "index must follow the deletion"
        );
        s.clear_history().unwrap();
        assert!(s.history(10).unwrap().is_empty());
    }

    #[test]
    fn retention_pruning_respects_zero_meaning_forever() {
        let s = store();
        s.record_visit(&doc("https://a.test/1", "A", "x")).unwrap();
        assert_eq!(s.prune_history(0).unwrap(), 0);
        assert_eq!(s.history(10).unwrap().len(), 1);
        // A retention of one day keeps a page visited just now.
        assert_eq!(s.prune_history(1).unwrap(), 0);
    }

    #[test]
    fn bookmarks_round_trip_with_tags() {
        let s = store();
        let url = Url::parse("https://a.test/x").unwrap();
        s.add_bookmark(&url, "Title", &["rust".into(), "reading".into()])
            .unwrap();
        assert!(s.is_bookmarked(url.as_str()).unwrap());
        let marks = s.bookmarks().unwrap();
        assert_eq!(marks[0].tags, ["rust", "reading"]);
        assert!(s.remove_bookmark(url.as_str()).unwrap());
        assert!(!s.is_bookmarked(url.as_str()).unwrap());
    }

    #[test]
    fn adding_a_bookmark_twice_updates_rather_than_duplicating() {
        let s = store();
        let url = Url::parse("https://a.test/x").unwrap();
        s.add_bookmark(&url, "First", &[]).unwrap();
        s.add_bookmark(&url, "Second", &[]).unwrap();
        let marks = s.bookmarks().unwrap();
        assert_eq!(marks.len(), 1);
        assert_eq!(marks[0].title, "Second");
    }

    #[test]
    fn bookmarks_export_and_import_round_trip() {
        let s = store();
        s.add_bookmark(
            &Url::parse("https://a.test/1").unwrap(),
            "One",
            &["x".into()],
        )
        .unwrap();
        s.add_bookmark(&Url::parse("https://a.test/2").unwrap(), "Two", &[])
            .unwrap();
        let json = s.export_bookmarks_json().unwrap();

        let s2 = store();
        assert_eq!(s2.import_bookmarks_json(&json).unwrap(), 2);
        assert_eq!(s2.bookmarks().unwrap().len(), 2);
        assert_eq!(
            s2.bookmarks().unwrap()[0].tags.len() + s2.bookmarks().unwrap()[1].tags.len(),
            1
        );
    }

    #[test]
    fn netscape_export_escapes_html() {
        let s = store();
        s.add_bookmark(
            &Url::parse("https://a.test/x").unwrap(),
            "A <script> & \"quote\"",
            &[],
        )
        .unwrap();
        let html = s.export_bookmarks_netscape().unwrap();
        assert!(html.contains("&lt;script&gt;"));
        assert!(!html.contains("<script>"));
    }

    #[test]
    fn downloads_are_recorded() {
        let s = store();
        s.record_download(
            "https://a.test/f.pdf",
            Path::new("/tmp/f.pdf"),
            1024,
            Some("application/pdf"),
        )
        .unwrap();
        let d = s.downloads(10).unwrap();
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].bytes, 1024);
    }

    #[test]
    fn cookies_round_trip_and_expired_ones_are_dropped_on_load() {
        let s = store();
        let live = PersistedCookie {
            name: "a".into(),
            value: "1".into(),
            domain: "x.test".into(),
            path: "/".into(),
            expires: Some(schema::now_secs() + 3600),
            secure: true,
            http_only: true,
            same_site: "lax".into(),
            host_only: false,
            created: schema::now_secs(),
        };
        let dead = PersistedCookie {
            name: "b".into(),
            expires: Some(schema::now_secs() - 3600),
            ..live.clone()
        };
        s.save_cookies(&[live.clone(), dead]).unwrap();
        let loaded = s.load_cookies().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].name, "a");
        assert!(loaded[0].secure);
    }

    #[test]
    fn cookies_can_be_cleared_by_domain() {
        let s = store();
        let base = PersistedCookie {
            name: "a".into(),
            value: "1".into(),
            domain: "a.test".into(),
            path: "/".into(),
            expires: None,
            secure: false,
            http_only: false,
            same_site: "lax".into(),
            host_only: true,
            created: 0,
        };
        s.save_cookies(&[
            base.clone(),
            PersistedCookie {
                domain: "b.test".into(),
                ..base.clone()
            },
            PersistedCookie {
                domain: "sub.a.test".into(),
                ..base
            },
        ])
        .unwrap();
        assert_eq!(s.clear_cookies(Some("a.test")).unwrap(), 2);
        assert_eq!(s.load_cookies().unwrap().len(), 1);
    }

    #[test]
    fn offline_pages_round_trip_through_the_same_pipeline() {
        // §30.13: save with dd, reopen with no network.
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("db.sqlite"), &dir.path().join("offline")).unwrap();
        let d = doc(
            "https://a.test/article",
            "Saved Article",
            "The body of the article.",
        );
        let entry = s.save_offline(&d).unwrap();
        assert!(entry.bytes > 0);
        assert!(s.is_saved_offline("https://a.test/article").unwrap());

        let back = s.load_offline("https://a.test/article").unwrap();
        assert_eq!(back.title.as_str(), "Saved Article");
        assert!(back.plain_text().contains("body of the article"));
        assert_eq!(back.source, SourceKind::Offline);
        assert_eq!(back.status, sem_core::PageStatus::Offline);
    }

    #[test]
    fn saved_pages_are_searchable_alongside_history() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("db.sqlite"), &dir.path().join("offline")).unwrap();
        s.save_offline(&doc("https://a.test/x", "T", "a distinctive phrase here"))
            .unwrap();
        assert_eq!(s.search_text("distinctive", 10).unwrap().len(), 1);
    }

    #[test]
    fn a_page_saved_by_an_older_version_is_reported_not_misparsed() {
        // §21.4: migration or an honest "re-fetch?" path.
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("db.sqlite"), &dir.path().join("offline")).unwrap();
        let d = doc("https://a.test/x", "T", "b");
        s.save_offline(&d).unwrap();
        s.conn
            .execute(
                "UPDATE offline SET schema_version = 999 WHERE url = 'https://a.test/x'",
                [],
            )
            .unwrap();

        match s.load_offline("https://a.test/x") {
            Err(StoreError::SchemaMismatch { found, expected }) => {
                assert_eq!(found, 999);
                assert_eq!(expected, sem_core::SCHEMA_VERSION);
            }
            other => panic!("expected a schema mismatch, got {other:?}"),
        }
    }

    #[test]
    fn an_unsaved_page_reports_not_saved() {
        let s = store();
        assert!(matches!(
            s.load_offline("https://a.test/never"),
            Err(StoreError::NotSaved(_))
        ));
    }

    #[test]
    fn deleting_an_offline_page_removes_its_blob() {
        let dir = tempfile::tempdir().unwrap();
        let offline = dir.path().join("offline");
        let s = Store::open(&dir.path().join("db.sqlite"), &offline).unwrap();
        let entry = s.save_offline(&doc("https://a.test/x", "T", "b")).unwrap();
        let path = s.offline_path(&entry.digest);
        assert!(path.exists());
        s.delete_offline("https://a.test/x").unwrap();
        assert!(!path.exists());
        assert!(s.offline_pages().unwrap().is_empty());
    }

    #[test]
    fn identical_pages_share_one_blob() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("db.sqlite"), &dir.path().join("offline")).unwrap();
        let d = doc("https://a.test/x", "T", "b");
        let first = s.save_offline(&d).unwrap();
        let second = s.save_offline(&d).unwrap();
        assert_eq!(
            first.digest, second.digest,
            "content addressing must dedupe"
        );
    }

    #[test]
    fn reading_positions_are_remembered_per_url() {
        let s = store();
        s.save_position("https://a.test/x", NodeId(42), 63).unwrap();
        let p = s.position("https://a.test/x").unwrap().unwrap();
        assert_eq!(p.node_id, NodeId(42));
        assert_eq!(p.percent, 63);
        assert!(s.position("https://a.test/other").unwrap().is_none());
        // And updating replaces rather than duplicating.
        s.save_position("https://a.test/x", NodeId(99), 80).unwrap();
        assert_eq!(
            s.position("https://a.test/x").unwrap().unwrap().node_id,
            NodeId(99)
        );
    }

    #[test]
    fn a_very_large_page_body_is_capped_in_the_index() {
        let s = store();
        let big = "word ".repeat(200_000);
        s.index_text("https://a.test/big", "Big", &big).unwrap();
        // Still searchable, and the insert did not fail.
        assert_eq!(s.search_text("word", 10).unwrap().len(), 1);
    }

    #[test]
    fn store_opens_on_disk_and_survives_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("db.sqlite");
        let offline = dir.path().join("offline");
        {
            let s = Store::open(&db, &offline).unwrap();
            s.record_visit(&doc("https://a.test/x", "Persisted", "b"))
                .unwrap();
        }
        let s = Store::open(&db, &offline).unwrap();
        assert_eq!(s.history(10).unwrap()[0].title, "Persisted");
    }

    #[test]
    fn pattern_badges_round_trip() {
        assert_eq!(pattern_from_badge("article"), PagePattern::Article);
        assert_eq!(pattern_from_badge("nonsense"), PagePattern::Unknown);
    }
}
