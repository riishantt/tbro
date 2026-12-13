//! Explicit, ordered database migrations (§21.6).
//!
//! Migrations are numbered and applied in order, with the applied version recorded in the
//! database itself. A migration is never edited after it ships — a mistake is corrected by
//! a new migration, because an edited one has already run on somebody's profile.

use rusqlite::{Connection, Result};

/// One migration: a version, a name, and the SQL that performs it.
pub struct Migration {
    pub version: u32,
    pub name: &'static str,
    pub sql: &'static str,
}

/// Every migration, in order.
pub static MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "001_initial",
        sql: r"
            CREATE TABLE history (
                id            INTEGER PRIMARY KEY,
                url           TEXT NOT NULL,
                title         TEXT NOT NULL DEFAULT '',
                pattern       TEXT NOT NULL DEFAULT 'unknown',
                visit_count   INTEGER NOT NULL DEFAULT 1,
                first_visit   INTEGER NOT NULL,
                last_visit    INTEGER NOT NULL,
                scroll_anchor INTEGER
            );
            CREATE UNIQUE INDEX history_url ON history(url);
            CREATE INDEX history_last_visit ON history(last_visit DESC);

            CREATE TABLE bookmarks (
                id       INTEGER PRIMARY KEY,
                url      TEXT NOT NULL,
                title    TEXT NOT NULL DEFAULT '',
                tags     TEXT NOT NULL DEFAULT '',
                added_at INTEGER NOT NULL
            );
            CREATE UNIQUE INDEX bookmarks_url ON bookmarks(url);

            CREATE TABLE downloads (
                id           INTEGER PRIMARY KEY,
                url          TEXT NOT NULL,
                path         TEXT NOT NULL,
                bytes        INTEGER NOT NULL DEFAULT 0,
                content_type TEXT,
                started_at   INTEGER NOT NULL,
                finished_at  INTEGER
            );
            CREATE INDEX downloads_started ON downloads(started_at DESC);
        ",
    },
    Migration {
        version: 2,
        name: "002_cookie_indexes",
        sql: r"
            CREATE TABLE cookies (
                id          INTEGER PRIMARY KEY,
                name        TEXT NOT NULL,
                value       TEXT NOT NULL,
                domain      TEXT NOT NULL,
                path        TEXT NOT NULL,
                expires     INTEGER,
                secure      INTEGER NOT NULL DEFAULT 0,
                http_only   INTEGER NOT NULL DEFAULT 0,
                same_site   TEXT NOT NULL DEFAULT 'lax',
                host_only   INTEGER NOT NULL DEFAULT 1,
                created     INTEGER NOT NULL
            );
            CREATE UNIQUE INDEX cookies_key ON cookies(name, domain, path);
            CREATE INDEX cookies_domain ON cookies(domain);
            CREATE INDEX cookies_expires ON cookies(expires);
        ",
    },
    Migration {
        version: 3,
        name: "003_offline_pages",
        sql: r"
            CREATE TABLE offline (
                id             INTEGER PRIMARY KEY,
                url            TEXT NOT NULL,
                title          TEXT NOT NULL DEFAULT '',
                digest         TEXT NOT NULL,
                schema_version INTEGER NOT NULL,
                source_kind    TEXT NOT NULL,
                bytes          INTEGER NOT NULL DEFAULT 0,
                saved_at       INTEGER NOT NULL
            );
            CREATE UNIQUE INDEX offline_url ON offline(url);
            CREATE INDEX offline_saved ON offline(saved_at DESC);
        ",
    },
    Migration {
        version: 4,
        name: "004_fulltext_index",
        // FTS5 over extracted page text (§21.1).
        //
        // The brief names `tantivy`. This uses SQLite's FTS5 instead, and the reason is
        // the memory budget: a `tantivy` index writer reserves a heap arena measured in
        // tens of megabytes, against a whole-process target of 40 MB (§24.1). FTS5 lives
        // inside the database we already open, adds no dependency, no second file format,
        // and no separate memory pool. The trade is weaker relevance ranking than
        // `tantivy` offers — acceptable for "find that page I read", which is the actual
        // requirement. Documented in `docs/architecture.md`.
        sql: r"
            CREATE VIRTUAL TABLE page_text USING fts5(
                url UNINDEXED,
                title,
                body,
                tokenize = 'unicode61 remove_diacritics 2'
            );
        ",
    },
    Migration {
        version: 5,
        name: "005_reading_positions",
        sql: r"
            CREATE TABLE reading_positions (
                url          TEXT PRIMARY KEY,
                node_id      INTEGER NOT NULL,
                percent      INTEGER NOT NULL DEFAULT 0,
                updated_at   INTEGER NOT NULL
            );
        ",
    },
    Migration {
        version: 6,
        name: "006_visit_precision",
        // Second-resolution timestamps tie constantly: opening two pages within the same
        // second left "newest first" ordering to whatever SQLite happened to return.
        // Milliseconds make it deterministic, and correct.
        sql: r"
            ALTER TABLE history ADD COLUMN last_visit_ms INTEGER NOT NULL DEFAULT 0;
            UPDATE history SET last_visit_ms = last_visit * 1000;
            CREATE INDEX history_last_visit_ms ON history(last_visit_ms DESC);
        ",
    },
    Migration {
        version: 7,
        name: "007_zap_rules",
        // The zapper's persistence (§8). A rule is (domain, selector); the preview is
        // there so `:zaps` can show what was hidden rather than a bare selector nobody
        // will recognise a week later.
        //
        // Zapping the same element twice is not two rules, hence the unique index —
        // it also makes "already hidden" a cheap question to ask.
        sql: r"
            CREATE TABLE zap_rules (
                id         INTEGER PRIMARY KEY,
                domain     TEXT NOT NULL,
                selector   TEXT NOT NULL,
                preview    TEXT NOT NULL DEFAULT '',
                created_at INTEGER NOT NULL
            );
            CREATE UNIQUE INDEX zap_rules_key ON zap_rules(domain, selector);
            CREATE INDEX zap_rules_domain ON zap_rules(domain);
        ",
    },
];

/// The schema version this build expects.
#[must_use]
pub fn latest_version() -> u32 {
    MIGRATIONS.last().map_or(0, |m| m.version)
}

/// Apply every migration the database has not yet seen.
pub fn migrate(conn: &Connection) -> Result<u32> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA foreign_keys = ON;
         PRAGMA synchronous = NORMAL;
         CREATE TABLE IF NOT EXISTS schema_migrations (
             version    INTEGER PRIMARY KEY,
             name       TEXT NOT NULL,
             applied_at INTEGER NOT NULL
         );",
    )?;

    let current: u32 = conn
        .query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);

    for m in MIGRATIONS {
        if m.version <= current {
            continue;
        }
        // Each migration is its own transaction: a failure half-way leaves the database
        // at the last complete version rather than in an undefined state.
        conn.execute_batch("BEGIN")?;
        match conn.execute_batch(m.sql) {
            Ok(()) => {
                conn.execute(
                    "INSERT INTO schema_migrations (version, name, applied_at) VALUES (?1, ?2, ?3)",
                    rusqlite::params![m.version, m.name, now_secs()],
                )?;
                conn.execute_batch("COMMIT")?;
            }
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                return Err(e);
            }
        }
    }

    conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
        [],
        |r| r.get(0),
    )
}

/// Seconds since the Unix epoch.
#[must_use]
pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Milliseconds since the Unix epoch, for orderings that must not tie.
#[must_use]
pub fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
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

    #[test]
    fn migrations_apply_to_a_fresh_database() {
        let conn = Connection::open_in_memory().unwrap();
        let v = migrate(&conn).unwrap();
        assert_eq!(v, latest_version());
        for table in [
            "history",
            "bookmarks",
            "downloads",
            "cookies",
            "offline",
            "page_text",
        ] {
            let n: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE name = ?1",
                    [table],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 1, "missing table {table}");
        }
    }

    #[test]
    fn migrations_are_idempotent() {
        let conn = Connection::open_in_memory().unwrap();
        let first = migrate(&conn).unwrap();
        let second = migrate(&conn).unwrap();
        assert_eq!(first, second);
        let applied: i64 = conn
            .query_row("SELECT COUNT(*) FROM schema_migrations", [], |r| r.get(0))
            .unwrap();
        assert_eq!(applied as usize, MIGRATIONS.len());
    }

    #[test]
    fn versions_are_ordered_and_unique() {
        let mut seen = Vec::new();
        for (i, m) in MIGRATIONS.iter().enumerate() {
            assert_eq!(
                m.version as usize,
                i + 1,
                "migration versions must be dense and ordered"
            );
            assert!(!seen.contains(&m.version));
            seen.push(m.version);
            assert!(!m.name.is_empty());
        }
    }

    #[test]
    fn partial_upgrade_applies_only_what_is_missing() {
        let conn = Connection::open_in_memory().unwrap();
        // Pretend only the first migration ran.
        conn.execute_batch(
            "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, name TEXT NOT NULL, applied_at INTEGER NOT NULL);",
        )
        .unwrap();
        conn.execute_batch(MIGRATIONS[0].sql).unwrap();
        conn.execute(
            "INSERT INTO schema_migrations VALUES (1, '001_initial', 0)",
            [],
        )
        .unwrap();

        let v = migrate(&conn).unwrap();
        assert_eq!(v, latest_version());
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'cookies'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn fts5_is_available_in_this_build() {
        // The whole full-text search feature depends on it, so fail loudly here rather
        // than at the first search.
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        conn.execute(
            "INSERT INTO page_text (url, title, body) VALUES ('u', 'Title', 'ownership rules')",
            [],
        )
        .unwrap();
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM page_text WHERE page_text MATCH 'ownership'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn fts_tokenizer_folds_diacritics() {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        conn.execute(
            "INSERT INTO page_text (url, title, body) VALUES ('u', 't', 'café')",
            [],
        )
        .unwrap();
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM page_text WHERE page_text MATCH 'cafe'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1, "search must be diacritic-tolerant");
    }
}
