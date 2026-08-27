//! # sembrowse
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
            man.render(&mut std::io::stdout()).context("could not render the man page")?;
            return Ok(());
        }
        _ => {}
    }

    let paths = match &cli.profile {
        Some(dir) => Paths::rooted(dir),
        None => Paths::discover(),
    };
    paths.ensure().with_context(|| {
        format!("could not create the profile directory at {}", paths.data_dir.display())
    })?;

    init_logging(&cli, &paths)?;

    let (mut config, config_warning) = ConfigFile::load_lenient(&paths);
    cli.apply_overrides(&mut config.settings);
    let settings = config.settings.clone();

    match &cli.command {
        Some(Commands::Config) => {
            println!("{}", settings.to_toml().context("could not serialize the settings")?);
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
            println!("downloads  {}", paths.resolve_downloads(&settings).display());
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
        .thread_name("sembrowse")
        .build()
        .context("could not start the async runtime")?;

    runtime.block_on(async move {
        let client = build_client(&settings, &paths)?;
        let store = build_store(&settings, &paths)?;

        // Restore cookies from the previous session.
        if settings.cookies.persists() {
            if let Ok(saved) = store.load_cookies() {
                let cookies: Vec<sem_net::Cookie> = saved.iter().filter_map(from_persisted).collect();
                client.jar.lock().await.import(cookies);
            }
        }

        if cli.is_headless() {
            return headless(&cli, &settings, &client).await;
        }

        let mut app = app::App::new(settings, keymap, config, paths, client, store)?;
        if let Some(warning) = config_warning {
            tracing::warn!("{warning}");
        }
        app.run(cli.url.clone()).await
    })
}

/// Fetch, parse, print, exit (§22).
async fn headless(cli: &Cli, settings: &Settings, client: &HttpClient) -> Result<()> {
    let Some(target) = cli.url.clone() else {
        anyhow::bail!("--dump, --json, --links, and --forms need a URL");
    };

    let url = match sem_net::interpret_input(&target) {
        sem_net::UserInput::Url(u) => u,
        sem_net::UserInput::Search(q) => {
            let registry = sem_net::SearchRegistry::new(
                &settings.search_engine,
                settings.custom_search_template.as_deref(),
            );
            registry.query(&q).context("could not build a search URL")?
        }
    };

    let cancel = sem_net::Cancel::new();
    let response = client
        .fetch(sem_net::FetchRequest::get(url.clone()), &cancel, |_| {})
        .await
        .with_context(|| format!("could not fetch {url}"))?;

    let content_type = response.content_type().map(str::to_string);
    let mut parsed = sem_engine::parse_response(
        &response.body,
        Some(&response.url),
        content_type.as_deref(),
        settings,
    );
    sem_engine::apply_http_status(&mut parsed.document, response.status);

    let doc = &parsed.document;
    // A one-line summary ahead of the structured modes, so a script can read what kind of
    // page it got without parsing the whole thing.
    if cli.links || cli.forms {
        println!("# {}", dump::summary(doc, doc.forms.len()));
    }
    if cli.json {
        println!("{}", dump::dump_json(doc).context("could not serialize the page")?);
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
    Store::open(&paths.database(), &paths.offline_dir())
        .with_context(|| format!("could not open the profile database at {}", paths.database().display()))
}

/// Logging goes to a file, never to stdout (§27) — stdout belongs to the TUI, and to
/// whatever `--dump` is piped into.
fn init_logging(cli: &Cli, paths: &Paths) -> Result<()> {
    use tracing_subscriber::EnvFilter;

    let path = cli.log_file.clone().unwrap_or_else(|| paths.log_file());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let Ok(file) = std::fs::OpenOptions::new().create(true).append(true).open(&path) else {
        // A profile on a read-only filesystem should still browse.
        return Ok(());
    };

    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(cli.log_filter()));

    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(file)
        .with_ansi(false)
        .with_target(true)
        .try_init()
        .ok();

    tracing::info!(version = env!("CARGO_PKG_VERSION"), "sembrowse starting");
    Ok(())
}

/// Rehydrate a stored cookie.
fn from_persisted(p: &sem_store::PersistedCookie) -> Option<sem_net::Cookie> {
    use std::time::{Duration, UNIX_EPOCH};
    Some(sem_net::Cookie {
        name: p.name.clone(),
        value: p.value.clone(),
        domain: p.domain.clone(),
        path: p.path.clone(),
        expires: p.expires.and_then(|e| {
            u64::try_from(e).ok().and_then(|s| UNIX_EPOCH.checked_add(Duration::from_secs(s)))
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
    })
}

#[cfg(test)]
mod tests {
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
        let cookie = from_persisted(&stored).unwrap();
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
        assert!(from_persisted(&stored).unwrap().is_session());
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
        let cookie = from_persisted(&stored).unwrap();
        assert!(cookie.expires.is_none(), "a nonsensical expiry becomes a session cookie");
    }

    #[test]
    fn private_mode_uses_an_in_memory_store() {
        let mut settings = Settings::default();
        settings.cookies = sem_config::CookiePolicy::SessionOnly;
        settings.cache.enabled = false;
        settings.restore_session = false;
        let paths = Paths::rooted(std::env::temp_dir().join("sembrowse-private-test"));
        let store = build_store(&settings, &paths).unwrap();
        // Nothing was written to disk.
        assert!(!paths.database().exists());
        assert_eq!(store.schema_version(), sem_store::schema::latest_version());
    }

    #[test]
    fn a_client_builds_from_default_settings() {
        let settings = Settings::default();
        let paths = Paths::rooted(std::env::temp_dir().join("sembrowse-client-test"));
        paths.ensure().unwrap();
        assert!(build_client(&settings, &paths).is_ok());
    }

    #[test]
    fn filtering_can_be_turned_off() {
        let mut settings = Settings::default();
        settings.privacy.ad_blocking = false;
        let paths = Paths::rooted(std::env::temp_dir().join("sembrowse-nofilter-test"));
        paths.ensure().unwrap();
        assert!(build_client(&settings, &paths).is_ok());
    }
}
