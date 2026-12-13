//! # tbro
//!
//! A semantic terminal web browser.
//!
//! This binary is the wiring: it parses the command line, resolves the profile, builds the
//! networking and persistence layers, and either runs the terminal application or produces
//! headless output and exits.
//!
//! Two things happen here and nowhere else:
//!
//! * **The panic hook is installed first**, before anything can panic, so a crash restores
//!   the terminal instead of leaving the user's shell in raw mode (§26).
//! * **`anyhow` appears only at this boundary** (§26). Every library below returns typed
//!   errors; context is attached here, where a human reads it.

#![forbid(unsafe_code)]
#![warn(clippy::pedantic)]
#![allow(
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    clippy::too_many_lines
)]
#![allow(
    // lint allowances, each with its reason:
    // effect dispatch
    clippy::match_same_arms,
    // `Cli` flags are independent switches
    clippy::struct_excessive_bools,
    // helpers live beside their use
    clippy::items_after_statements,
)]

mod app;
mod cli;
mod dump;
mod host;

use anyhow::{Context, Result};
use clap::{CommandFactory, Parser};
use cli::{Cli, Commands};
use sem_config::{ConfigFile, Keymap, Paths, Settings};
use sem_net::{ContentFilter, CookieJar, HttpCache, HttpClient};
use sem_store::Store;

fn main() -> Result<()> {
    // Before anything else: a crash must not corrupt the user's shell (§26).
    host::install_panic_hook();

    let cli = Cli::parse();

    // Subcommands that never touch a profile.
    match &cli.command {
        Some(Commands::Completions { shell }) => {
            let mut cmd = Cli::command();
            let name = cmd.get_name().to_string();
            clap_complete::generate(*shell, &mut cmd, name, &mut std::io::stdout());
            return Ok(());
        }
        Some(Commands::Man) => {
            let man = clap_mangen::Man::new(Cli::command());
            man.render(&mut std::io::stdout())
                .context("could not render the man page")?;
            return Ok(());
        }
        _ => {}
    }

    let paths = match &cli.profile {
        Some(dir) => Paths::rooted(dir),
        None => Paths::discover(),
    };
    paths.ensure().with_context(|| {
        format!(
            "could not create the profile directory at {}",
            paths.data_dir.display()
        )
    })?;

    init_logging(&cli, &paths);

    let (mut config, config_warning) = ConfigFile::load_lenient(&paths);
    cli.apply_overrides(&mut config.settings);
    let settings = config.settings.clone();

    match &cli.command {
        Some(Commands::Config) => {
            println!(
                "{}",
                settings
                    .to_toml()
                    .context("could not serialize the settings")?
            );
            return Ok(());
        }
        Some(Commands::Paths) => {
            println!("config     {}", paths.config_file().display());
            println!("database   {}", paths.database().display());
            println!("offline    {}", paths.offline_dir().display());
            println!("cache      {}", paths.http_cache_dir().display());
            println!("filters    {}", paths.filter_list_dir().display());
            println!("session    {}", paths.session_file().display());
            println!("log        {}", paths.log_file().display());
            println!(
                "downloads  {}",
                paths.resolve_downloads(&settings).display()
            );
            return Ok(());
        }
        _ => {}
    }

    // §19: an ambiguous or unknown binding is a startup failure, not a surprise later.
    let keymap = Keymap::with_overrides_opts(
        &Keymap::defaults(),
        &settings.keymap,
        settings.allow_prefix_timeout,
    )
    .context("your keymap could not be loaded")?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .thread_name("tbro")
        .build()
        .context("could not start the async runtime")?;

    runtime.block_on(async move {
        let client = build_client(&settings, &paths)?;
        let store = build_store(&settings, &paths)?;

        // Restore cookies from the previous session.
        if settings.cookies.persists() {
            if let Ok(saved) = store.load_cookies() {
                let cookies: Vec<sem_net::Cookie> = saved.iter().map(from_persisted).collect();
                client.jar.lock().await.import(cookies);
            }
        }

        if cli.is_headless() {
            return headless(&cli, &settings, &keymap, &client, &store).await;
        }

        let mut app = app::App::new(settings, keymap, config, paths, client, store)?;
        if let Some(warning) = config_warning {
            tracing::warn!("{warning}");
        }
        // A path on the command line means the file, not a search for its name.
        let initial = cli
            .url
            .as_deref()
            .map(|arg| match sem_net::interpret_cli_arg(arg) {
                sem_net::UserInput::Url(url) => url.to_string(),
                sem_net::UserInput::Search(query) => query,
            });
        app.run(initial).await
    })
}

/// Fetch, parse, print, exit (§22).
async fn headless(
    cli: &Cli,
    settings: &Settings,
    keymap: &Keymap,
    client: &HttpClient,
    store: &Store,
) -> Result<()> {
    let Some(target) = cli.url.clone() else {
        anyhow::bail!("--dump, --json, --links, and --forms need a URL");
    };

    let url = match sem_net::interpret_cli_arg(&target) {
        sem_net::UserInput::Url(u) => u,
        sem_net::UserInput::Search(q) => {
            let registry = sem_net::SearchRegistry::new(
                &settings.search_engine,
                settings.custom_search_template.as_deref(),
            );
            registry.query(&q).context("could not build a search URL")?
        }
    };

    // `sem://` pages are built, not fetched, so they need their own branch here — without
    // it `tbro --dump sem://help` reports a transport error for a page that never
    // touches the network. §22 asks the semantic tree to be scriptable, and the keyboard
    // reference is one of the more useful things to read from a script.
    let parsed = if let Some(page) = sem_engine::internal::InternalPage::from_url(&url) {
        let mut doc = internal_document(&page, settings, keymap, client, store).await;
        let classification = sem_classify::classify_document(&mut doc);
        sem_engine::Parsed {
            document: doc,
            // An internal page is built from the store, not decoded from a body: the
            // closest honest label is the one for "no adapter ran".
            adapter: sem_engine::AdapterUsed::Unsupported,
            classification,
        }
    } else {
        let cancel = sem_net::Cancel::new();
        let response = client
            .fetch(sem_net::FetchRequest::get(url.clone()), &cancel, |_| {})
            .await
            .with_context(|| format!("could not fetch {url}"))?;

        let content_type = response.content_type().map(str::to_string);
        // Headless output goes through the same hiding rules as the interactive one. A
        // `--dump` that still carried the ads would make the two disagree about what the
        // page says, and scripts read this one.
        let zaps = response
            .url
            .host_str()
            .and_then(|h| store.zaps_for_host(h).ok())
            .unwrap_or_default();
        let mut parsed = sem_engine::parse_response_with(
            &response.body,
            Some(&response.url),
            content_type.as_deref(),
            settings,
            sem_engine::PageFilters {
                filter: Some(&client.filter),
                zaps: Some(&zaps),
            },
        );
        sem_engine::apply_http_status(&mut parsed.document, response.status);
        parsed
    };

    let doc = &parsed.document;
    // A one-line summary ahead of the structured modes, so a script can read what kind of
    // page it got without parsing the whole thing.
    if cli.links || cli.forms {
        println!("# {}", dump::summary(doc, doc.forms.len()));
    }
    if cli.json {
        println!(
            "{}",
            dump::dump_json(doc).context("could not serialize the page")?
        );
    } else if cli.links {
        print!("{}", dump::dump_links(doc, false));
    } else if cli.forms {
        print!("{}", dump::dump_forms(doc));
    } else {
        print!("{}", dump::dump_text(doc, cli.width));
    }

    // A non-zero exit tells a script the page was not fully represented, which is more
    // useful than making it grep for a warning.
    if doc.status.is_problem() {
        std::process::exit(2);
    }
    Ok(())
}

/// Build a `sem://` page for headless output.
///
/// Deliberately data-driven rather than shared with the terminal application: the app owns
/// its store behind a mutex and its jar behind an async one, and threading those through
/// would be more coupling than the six lookups here are worth. What must not diverge — the
/// page *content* — lives in `sem_engine::internal` and is shared.
async fn internal_document(
    page: &sem_engine::internal::InternalPage,
    settings: &Settings,
    keymap: &Keymap,
    client: &HttpClient,
    store: &Store,
) -> sem_core::Document {
    use sem_engine::internal::{self, InternalPage};

    match page {
        InternalPage::Home => internal::home(&settings.search_engine),
        InternalPage::History => {
            internal::history_page(&store.history(500).unwrap_or_default(), None)
        }
        InternalPage::Bookmarks => internal::bookmarks_page(&store.bookmarks().unwrap_or_default()),
        InternalPage::Downloads => {
            internal::downloads_page(&store.downloads(200).unwrap_or_default())
        }
        InternalPage::Offline => internal::offline_page(&store.offline_pages().unwrap_or_default()),
        InternalPage::Settings => internal::settings_page(settings),
        InternalPage::Help => internal::help_page(keymap),
        InternalPage::Cookies => {
            let jar = client.jar.lock().await;
            let rows = jar
                .all()
                .iter()
                .map(|c| {
                    (
                        c.name.clone(),
                        c.domain.clone(),
                        c.path.clone(),
                        if c.expires.is_some() {
                            "persistent".to_string()
                        } else {
                            "session".to_string()
                        },
                    )
                })
                .collect();
            internal::cookies_page(None, rows)
        }
        // A filter report describes the page that was just loaded, and headless mode has
        // not loaded one. Saying so beats printing an empty report that looks like a
        // claim that nothing was filtered.
        InternalPage::FilterReport => internal::unknown_page("filter-report"),
        InternalPage::Zaps => {
            let mut rules = store.zaps().unwrap_or_default();
            internal::order_zaps(&mut rules, None);
            internal::zaps_page(&rules, None)
        }
        // A conversation is a session, and `--dump` has none: there is nothing to print
        // and nowhere for a reply to go. The page says so rather than rendering an empty
        // transcript that looks like a claim that nothing was said.
        InternalPage::Chat => {
            let backend = sem_net::ChatBackend::new(&settings.chat_endpoint, &settings.chat_model);
            internal::chat_page(
                &[],
                &internal::ChatState::Failed {
                    reason: "chat needs an interactive session".into(),
                    advice: "Run tbro without --dump and open tbro://chat.".into(),
                },
                &backend.model,
                &backend.host(),
                true,
            )
        }
        InternalPage::Error => internal::error_page(
            None,
            "no error to show",
            "This page appears when a load fails.",
            &internal::default_error_actions(),
        ),
        InternalPage::Unknown(name) => internal::unknown_page(name),
    }
}

fn build_client(settings: &Settings, paths: &Paths) -> Result<HttpClient> {
    let jar = CookieJar::new(settings.cookies);

    let cache = if settings.cache.enabled {
        HttpCache::open(
            &paths.http_cache_dir(),
            settings.cache.max_bytes,
            settings.cache.max_entry_bytes,
            true,
        )
    } else {
        HttpCache::disabled()
    };

    let filter = if settings.privacy.ad_blocking {
        ContentFilter::load(&paths.filter_list_dir(), true)
    } else {
        ContentFilter::disabled()
    };
    tracing::info!(
        rules = filter.rule_count(),
        sources = ?filter.sources(),
        "content filter ready"
    );

    HttpClient::new(settings, jar, cache, filter).context("could not build the HTTP client")
}

fn build_store(settings: &Settings, paths: &Paths) -> Result<Store> {
    // `--private` keeps everything in memory, so nothing reaches the disk.
    if !settings.cookies.persists() && !settings.cache.enabled && !settings.restore_session {
        return Store::in_memory().context("could not open an in-memory profile");
    }
    Store::open(&paths.database(), &paths.offline_dir()).with_context(|| {
        format!(
            "could not open the profile database at {}",
            paths.database().display()
        )
    })
}

/// Logging goes to a file, never to stdout (§27) — stdout belongs to the TUI, and to
/// whatever `--dump` is piped into.
fn init_logging(cli: &Cli, paths: &Paths) {
    use tracing_subscriber::EnvFilter;

    let path = cli.log_file.clone().unwrap_or_else(|| paths.log_file());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    else {
        // A profile on a read-only filesystem should still browse.
        return;
    };

    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(cli.log_filter()));

    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(file)
        .with_ansi(false)
        .with_target(true)
        .try_init()
        .ok();

    tracing::info!(version = env!("CARGO_PKG_VERSION"), "tbro starting");
}

/// Rehydrate a stored cookie.
fn from_persisted(p: &sem_store::PersistedCookie) -> sem_net::Cookie {
    use std::time::{Duration, UNIX_EPOCH};
    sem_net::Cookie {
        name: p.name.clone(),
        value: p.value.clone(),
        domain: p.domain.clone(),
        path: p.path.clone(),
        expires: p.expires.and_then(|e| {
            u64::try_from(e)
                .ok()
                .and_then(|s| UNIX_EPOCH.checked_add(Duration::from_secs(s)))
        }),
        secure: p.secure,
        http_only: p.http_only,
        same_site: match p.same_site.as_str() {
            "strict" => sem_net::SameSite::Strict,
            "none" => sem_net::SameSite::None,
            _ => sem_net::SameSite::Lax,
        },
        host_only: p.host_only,
        last_access: std::time::SystemTime::now(),
        created: u64::try_from(p.created)
            .ok()
            .and_then(|s| UNIX_EPOCH.checked_add(Duration::from_secs(s)))
            .unwrap_or_else(std::time::SystemTime::now),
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

    #[test]
    fn cookies_round_trip_between_the_jar_and_the_store() {
        let stored = sem_store::PersistedCookie {
            name: "sid".into(),
            value: "abc".into(),
            domain: "example.test".into(),
            path: "/app".into(),
            expires: Some(1_700_000_000),
            secure: true,
            http_only: true,
            same_site: "strict".into(),
            host_only: false,
            created: 1_600_000_000,
        };
        let cookie = from_persisted(&stored);
        assert_eq!(cookie.name, "sid");
        assert_eq!(cookie.domain, "example.test");
        assert!(cookie.secure && cookie.http_only && !cookie.host_only);
        assert_eq!(cookie.same_site, sem_net::SameSite::Strict);
        assert!(cookie.expires.is_some());
    }

    #[test]
    fn a_stored_session_cookie_stays_a_session_cookie() {
        let stored = sem_store::PersistedCookie {
            name: "s".into(),
            value: "v".into(),
            domain: "a.test".into(),
            path: "/".into(),
            expires: None,
            secure: false,
            http_only: false,
            same_site: "lax".into(),
            host_only: true,
            created: 0,
        };
        assert!(from_persisted(&stored).is_session());
    }

    #[test]
    fn a_negative_timestamp_does_not_panic() {
        let stored = sem_store::PersistedCookie {
            name: "s".into(),
            value: "v".into(),
            domain: "a.test".into(),
            path: "/".into(),
            expires: Some(-1),
            secure: false,
            http_only: false,
            same_site: "lax".into(),
            host_only: true,
            created: -5,
        };
        let cookie = from_persisted(&stored);
        assert!(
            cookie.expires.is_none(),
            "a nonsensical expiry becomes a session cookie"
        );
    }

    #[test]
    fn private_mode_uses_an_in_memory_store() {
        let mut settings = Settings {
            cookies: sem_config::CookiePolicy::SessionOnly,
            restore_session: false,
            ..Settings::default()
        };
        settings.cache.enabled = false;
        let paths = Paths::rooted(std::env::temp_dir().join("tbro-private-test"));
        let store = build_store(&settings, &paths).unwrap();
        // Nothing was written to disk.
        assert!(!paths.database().exists());
        assert_eq!(store.schema_version(), sem_store::schema::latest_version());
    }

    #[test]
    fn a_client_builds_from_default_settings() {
        let settings = Settings::default();
        let paths = Paths::rooted(std::env::temp_dir().join("tbro-client-test"));
        paths.ensure().unwrap();
        assert!(build_client(&settings, &paths).is_ok());
    }

    #[test]
    fn filtering_can_be_turned_off() {
        let mut settings = Settings::default();
        settings.privacy.ad_blocking = false;
        let paths = Paths::rooted(std::env::temp_dir().join("tbro-nofilter-test"));
        paths.ensure().unwrap();
        assert!(build_client(&settings, &paths).is_ok());
    }
}
