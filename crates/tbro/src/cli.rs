//! Command-line interface (§22).
//!
//! `--dump` and `--json` matter more than their size suggests: they make the browser
//! scriptable and pipeable, they are a trivial test harness, and they are a real
//! differentiator over existing terminal browsers. `tbro --dump URL | wc -w` is one
//! of the acceptance criteria (§30.16).

use clap::{Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

/// A semantic terminal web browser.
///
/// Renders what a page *means* rather than where its elements sat: content on the left,
/// controls on the right, no ads, no JavaScript, no telemetry.
#[derive(Debug, Parser)]
#[command(
    name = "tbro",
    version,
    about = "A semantic terminal web browser",
    long_about = None,
    after_help = "\
KEYBOARD
    go        open a URL (or search, when the input is not a URL)
    gs        search          gb / gf   back / forward
    j / k     scroll          Tab       cycle panes
    f         link hints      o         open the focused link externally
    /         find in page    hh        history        bb  bookmarks
    ?         help            :         command mode   q   quit

PRIVACY
    This browser makes no requests you did not ask for. There is no telemetry.
    The single exception is the filter-list update, which is off by default."
)]
pub struct Cli {
    /// URL or search terms to open at startup.
    #[arg(value_name = "URL")]
    pub url: Option<String>,

    /// Print the page's extracted text to stdout and exit.
    #[arg(long, conflicts_with_all = ["json", "links", "forms"])]
    pub dump: bool,

    /// Print the serialized semantic tree as JSON and exit.
    #[arg(long, conflicts_with_all = ["dump", "links", "forms"])]
    pub json: bool,

    /// Print the page's links, one per line, and exit.
    #[arg(long, conflicts_with_all = ["dump", "json", "forms"])]
    pub links: bool,

    /// Print the page's forms and fields, and exit.
    #[arg(long, conflicts_with_all = ["dump", "json", "links"])]
    pub forms: bool,

    /// Wrap dumped text to this width. 0 means do not wrap.
    #[arg(long, value_name = "COLUMNS", default_value_t = 80)]
    pub width: u16,

    /// Use a profile directory other than the default.
    #[arg(long, value_name = "DIR")]
    pub profile: Option<PathBuf>,

    /// Do not read or write history, cookies, or the cache.
    #[arg(long)]
    pub private: bool,

    /// Override the theme for this run.
    #[arg(long, value_enum)]
    pub theme: Option<ThemeArg>,

    /// Override the search engine for this run.
    #[arg(long, value_name = "NAME")]
    pub search_engine: Option<String>,

    /// Do not render images even if the terminal supports them.
    #[arg(long)]
    pub no_images: bool,

    /// Turn off ad and tracker filtering for this run.
    #[arg(long)]
    pub no_filter: bool,

    /// Show the page exactly as delivered, with no boilerplate removal.
    #[arg(long)]
    pub raw: bool,

    /// Log more. Repeat for more still: -v info, -vv debug, -vvv trace.
    #[arg(short, long, action = clap::ArgAction::Count)]
    pub verbose: u8,

    /// Write logs to this file instead of the profile's default.
    #[arg(long, value_name = "FILE")]
    pub log_file: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Option<Commands>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ThemeArg {
    Dark,
    Light,
    HighContrast,
    Monochrome,
}

impl From<ThemeArg> for sem_config::Theme {
    fn from(t: ThemeArg) -> Self {
        match t {
            ThemeArg::Dark => Self::Dark,
            ThemeArg::Light => Self::Light,
            ThemeArg::HighContrast => Self::HighContrast,
            ThemeArg::Monochrome => Self::Monochrome,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Generate a shell completion script.
    Completions {
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },
    /// Generate the man page to stdout.
    Man,
    /// Print the resolved configuration and exit.
    Config,
    /// Print where this profile keeps its files and exit.
    Paths,
}

impl Cli {
    /// True when the run should print to stdout and exit rather than opening a terminal.
    #[must_use]
    pub const fn is_headless(&self) -> bool {
        self.dump || self.json || self.links || self.forms || self.command.is_some()
    }

    /// The tracing filter for this verbosity.
    #[must_use]
    pub fn log_filter(&self) -> &'static str {
        match self.verbose {
            0 => "warn",
            1 => "info",
            2 => "debug",
            _ => "trace",
        }
    }

    /// Apply the command-line overrides to loaded settings.
    ///
    /// Overrides are per-run and never written back: `--theme light` for one session
    /// should not silently rewrite the user's config file.
    pub fn apply_overrides(&self, settings: &mut sem_config::Settings) {
        if let Some(t) = self.theme {
            settings.theme = t.into();
        }
        if let Some(e) = &self.search_engine {
            settings.search_engine.clone_from(e);
        }
        if self.no_images {
            settings.images = false;
        }
        if self.no_filter {
            settings.privacy.ad_blocking = false;
        }
        if self.raw {
            settings.privacy.boilerplate_removal = false;
        }
        if self.private {
            settings.cookies = sem_config::CookiePolicy::SessionOnly;
            settings.cache.enabled = false;
            settings.restore_session = false;
        }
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
    use clap::CommandFactory;

    #[test]
    fn the_cli_definition_is_valid() {
        // clap's own consistency check: catches conflicting arg names and bad defaults.
        Cli::command().debug_assert();
    }

    #[test]
    fn a_bare_url_is_accepted() {
        let cli = Cli::parse_from(["tbro", "https://example.test/"]);
        assert_eq!(cli.url.as_deref(), Some("https://example.test/"));
        assert!(!cli.is_headless());
    }

    #[test]
    fn no_arguments_opens_the_home_page() {
        let cli = Cli::parse_from(["tbro"]);
        assert!(cli.url.is_none());
        assert!(!cli.is_headless());
    }

    #[test]
    fn dump_and_json_are_headless_and_mutually_exclusive() {
        // §30.16: `tbro --dump URL | wc -w`.
        let cli = Cli::parse_from(["tbro", "--dump", "https://a.test/"]);
        assert!(cli.dump && cli.is_headless());

        assert!(Cli::try_parse_from(["tbro", "--dump", "--json", "https://a.test/"]).is_err());
    }

    #[test]
    fn every_output_mode_is_headless() {
        for flag in ["--dump", "--json", "--links", "--forms"] {
            let cli = Cli::parse_from(["tbro", flag, "https://a.test/"]);
            assert!(cli.is_headless(), "{flag} should not open a terminal");
        }
    }

    #[test]
    fn verbosity_maps_to_log_levels() {
        assert_eq!(Cli::parse_from(["tbro"]).log_filter(), "warn");
        assert_eq!(Cli::parse_from(["tbro", "-v"]).log_filter(), "info");
        assert_eq!(Cli::parse_from(["tbro", "-vv"]).log_filter(), "debug");
        assert_eq!(Cli::parse_from(["tbro", "-vvvv"]).log_filter(), "trace");
    }

    #[test]
    fn overrides_apply_without_touching_the_file() {
        let cli = Cli::parse_from([
            "tbro",
            "--theme",
            "light",
            "--no-images",
            "--no-filter",
            "--raw",
            "--search-engine",
            "brave",
        ]);
        let mut s = sem_config::Settings::default();
        cli.apply_overrides(&mut s);
        assert_eq!(s.theme, sem_config::Theme::Light);
        assert!(!s.images);
        assert!(!s.privacy.ad_blocking);
        assert!(!s.privacy.boilerplate_removal);
        assert_eq!(s.search_engine, "brave");
    }

    #[test]
    fn private_mode_turns_off_persistence() {
        let cli = Cli::parse_from(["tbro", "--private"]);
        let mut s = sem_config::Settings::default();
        cli.apply_overrides(&mut s);
        assert_eq!(s.cookies, sem_config::CookiePolicy::SessionOnly);
        assert!(!s.cache.enabled);
        assert!(!s.restore_session);
    }

    #[test]
    fn subcommands_parse() {
        assert!(matches!(
            Cli::parse_from(["tbro", "completions", "bash"]).command,
            Some(Commands::Completions { .. })
        ));
        assert!(matches!(
            Cli::parse_from(["tbro", "man"]).command,
            Some(Commands::Man)
        ));
        assert!(matches!(
            Cli::parse_from(["tbro", "config"]).command,
            Some(Commands::Config)
        ));
        assert!(matches!(
            Cli::parse_from(["tbro", "paths"]).command,
            Some(Commands::Paths)
        ));
    }

    #[test]
    fn the_help_text_states_the_telemetry_position() {
        // §31: an explicit telemetry statement, where a user will actually see it.
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("no telemetry") || help.contains("There is no telemetry"));
    }
}
