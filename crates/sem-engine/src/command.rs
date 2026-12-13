//! Commands: the single vocabulary the keymap and the `:` line both speak (§19).
//!
//! Keys map to *action strings*, which this module resolves into [`Command`]s. That
//! indirection is what lets the keymap live in config as data while startup still fails
//! loudly on a typo: [`Command::parse_action`] returns `None` for an unknown name, and
//! the engine checks every binding at startup.

use std::fmt;

/// Which pane has focus (§10.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Focus {
    #[default]
    Content,
    Inputs,
    Links,
    Command,
    Status,
}

impl Focus {
    /// `Tab` order. `Command` and `Status` are entered directly, not cycled into.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Content => Self::Inputs,
            Self::Inputs => Self::Links,
            _ => Self::Content,
        }
    }

    #[must_use]
    pub const fn prev(self) -> Self {
        match self {
            Self::Content => Self::Links,
            Self::Links => Self::Inputs,
            _ => Self::Content,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Content => "content",
            Self::Inputs => "inputs",
            Self::Links => "links",
            Self::Command => "command",
            Self::Status => "status",
        }
    }
}

/// Everything the browser can be asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    // --- navigation ---
    /// Open the URL prompt, or navigate directly when an argument is given.
    Open(Option<String>),
    Search(Option<String>),
    Home,
    Feed,
    Back,
    Forward,
    Reload,
    ReloadNoCache,
    Stop,
    PageNext,
    PagePrev,
    /// Follow a link by id.
    FollowLink(u32),

    // --- scrolling ---
    ScrollDown,
    ScrollUp,
    ScrollHalfDown,
    ScrollHalfUp,
    ScrollPageDown,
    ScrollPageUp,
    Top,
    Bottom,
    LineStart,

    // --- focus and panes ---
    FocusNext,
    FocusPrev,
    FocusPane(Focus),
    ToggleInputs,
    ToggleLinks,
    ToggleSinglePane,
    /// Hide both side panels and give the reading pane the whole width.
    FocusMode,
    CyclePane,

    // --- interaction ---
    Activate,
    EditInput,
    Cancel,
    HintMode,
    LinksRevealAll,
    OpenExternal,
    OpenExternalPage,
    ShowAll,

    // --- find ---
    Find(Option<String>),
    FindNext,
    FindPrev,

    // --- tabs ---
    TabList,
    TabNew(Option<String>),
    TabClose,
    TabNext,
    TabPrev,
    TabSelect(usize),

    /// Open the image on screen at full size.
    ViewImage,
    /// Open the chat page.
    Chat,
    /// Forget the conversation on the chat page.
    ChatClear,

    // --- data ---
    History,
    Bookmarks,
    BookmarkAdd,
    BookmarkRemove,
    Downloads,
    SaveOffline,
    DownloadLink,
    Cookies(Option<String>),
    CookiesClear(Option<String>),
    CacheClear,

    // --- yank ---
    YankUrl,
    YankLink,
    YankTitle,

    // --- meta ---
    Help,
    Settings,
    /// Set a configuration key.
    Set {
        key: String,
        value: String,
    },
    Source,
    FilterReport,

    // --- element hiding (§8) ---
    /// Enter the element picker.
    Zap,
    /// Forget hiding rules: for this site, for a named site, or everywhere.
    ZapReset(Option<String>),
    /// Show the rule list.
    ZapList,
    /// Forget rule number `n` from that list.
    ZapRemove(usize),

    ClassifyReport,
    Pipe(String),
    Save(String),
    Edit,
    CommandMode,
    Quit,
    /// Not a command we know. Carried so the engine can offer it to plugins and then
    /// report it precisely.
    Unknown(String),
}

impl Command {
    /// Resolve a keymap action string.
    ///
    /// Returns `None` for an unknown name so startup validation can reject a typo in the
    /// user's config instead of silently binding a dead key.
    #[must_use]
    pub fn parse_action(action: &str) -> Option<Self> {
        Some(match action.trim() {
            "open" => Self::Open(None),
            "search" => Self::Search(None),
            "home" => Self::Home,
            "feed" => Self::Feed,
            "back" => Self::Back,
            "forward" => Self::Forward,
            "reload" => Self::Reload,
            "reload-nocache" => Self::ReloadNoCache,
            "stop" => Self::Stop,
            "page-next" => Self::PageNext,
            "page-prev" => Self::PagePrev,

            "scroll-down" => Self::ScrollDown,
            "scroll-up" => Self::ScrollUp,
            "scroll-half-down" => Self::ScrollHalfDown,
            "scroll-half-up" => Self::ScrollHalfUp,
            "scroll-page-down" => Self::ScrollPageDown,
            "scroll-page-up" => Self::ScrollPageUp,
            "top" => Self::Top,
            "bottom" => Self::Bottom,
            "line-start" => Self::LineStart,

            "focus-next" => Self::FocusNext,
            "focus-prev" => Self::FocusPrev,
            "focus-content" => Self::FocusPane(Focus::Content),
            "focus-inputs" => Self::FocusPane(Focus::Inputs),
            "focus-links" => Self::FocusPane(Focus::Links),
            "toggle-inputs" => Self::ToggleInputs,
            "toggle-links" => Self::ToggleLinks,
            "toggle-single-pane" => Self::ToggleSinglePane,
            "focus-mode" => Self::FocusMode,
            "cycle-pane" => Self::CyclePane,

            "activate" => Self::Activate,
            "edit-input" => Self::EditInput,
            "cancel" => Self::Cancel,
            "hint-mode" => Self::HintMode,
            "links-reveal-all" => Self::LinksRevealAll,
            "open-external" => Self::OpenExternal,
            "open-external-page" => Self::OpenExternalPage,
            "show-all" => Self::ShowAll,

            "find" => Self::Find(None),
            "find-next" => Self::FindNext,
            "find-prev" => Self::FindPrev,

            "tab-list" => Self::TabList,
            "tab-new" => Self::TabNew(None),
            "tab-close" => Self::TabClose,
            "tab-next" => Self::TabNext,
            "tab-prev" => Self::TabPrev,

            "view-image" => Self::ViewImage,
            "chat" => Self::Chat,
            "chat-clear" => Self::ChatClear,
            "history" => Self::History,
            "bookmarks" => Self::Bookmarks,
            "bookmark-add" => Self::BookmarkAdd,
            "bookmark-remove" => Self::BookmarkRemove,
            "downloads" => Self::Downloads,
            "save-offline" => Self::SaveOffline,
            "download-link" => Self::DownloadLink,
            "cookies" => Self::Cookies(None),
            "cache-clear" => Self::CacheClear,

            "yank-url" => Self::YankUrl,
            "yank-link" => Self::YankLink,
            "yank-title" => Self::YankTitle,

            "help" => Self::Help,
            "settings" => Self::Settings,
            "source" => Self::Source,
            "filter-report" => Self::FilterReport,
            "zap" => Self::Zap,
            "zap-reset" => Self::ZapReset(None),
            "zap-list" | "zaps" => Self::ZapList,
            "classify-report" => Self::ClassifyReport,
            "edit" => Self::Edit,
            "command" => Self::CommandMode,
            "quit" => Self::Quit,
            _ => return None,
        })
    }

    /// Parse a `:` command line. Mirrors and extends the prefix commands (§19).
    #[must_use]
    pub fn parse_line(line: &str) -> Self {
        let line = line.trim().trim_start_matches(':').trim();
        if line.is_empty() {
            return Self::Cancel;
        }
        let (name, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let rest = rest.trim();
        let arg = if rest.is_empty() {
            None
        } else {
            Some(rest.to_string())
        };

        match name {
            "open" | "o" | "e" => Self::Open(arg),
            "search" | "s" => Self::Search(arg),
            "home" => Self::Home,
            "feed" => Self::Feed,
            "back" | "b" => Self::Back,
            "forward" | "f" => Self::Forward,
            "reload" | "r" => Self::Reload,
            "reload!" | "r!" => Self::ReloadNoCache,
            "stop" => Self::Stop,
            "bookmark" | "bm" => match arg.as_deref() {
                Some("remove" | "delete" | "rm") => Self::BookmarkRemove,
                Some("list") | None => Self::BookmarkAdd,
                Some(_) => Self::BookmarkAdd,
            },
            "bookmarks" => Self::Bookmarks,
            "history" | "hist" => match arg.as_deref() {
                Some("clear") => Self::CookiesClear(Some("__history__".into())),
                _ => Self::History,
            },
            "download" | "dl" => Self::DownloadLink,
            "downloads" => Self::Downloads,
            "save" => arg.map_or(Self::SaveOffline, Self::Save),
            "settings" | "set" => match arg {
                None => Self::Settings,
                Some(a) => {
                    let (k, v) = a.split_once([' ', '=']).unwrap_or((a.as_str(), ""));
                    Self::Set {
                        key: k.trim().to_string(),
                        value: v.trim().to_string(),
                    }
                }
            },
            "cookies" => match arg.as_deref() {
                Some(a) if a.starts_with("clear") => {
                    let domain = a["clear".len()..].trim();
                    Self::CookiesClear(if domain.is_empty() {
                        None
                    } else {
                        Some(domain.to_string())
                    })
                }
                other => Self::Cookies(other.map(str::to_string)),
            },
            "cache" => match arg.as_deref() {
                Some("clear") => Self::CacheClear,
                _ => Self::Unknown(line.to_string()),
            },
            "source" | "view-source" => Self::Source,
            "filter-report" | "filter" => Self::FilterReport,
            "zap" => Self::Zap,
            "zaps" | "hidden" => Self::ZapList,
            // `:zap-reset` clears this site, `:zap-reset all` clears every site, and
            // `:zap-reset example.com` clears one named site.
            "zap-reset" | "unzap" => Self::ZapReset(arg),
            "zap-remove" | "zap-rm" => arg
                .as_deref()
                .and_then(|a| a.trim().parse::<usize>().ok())
                .filter(|n| *n > 0)
                .map_or_else(|| Self::Unknown(line.to_string()), Self::ZapRemove),
            "classify-report" | "classify" => Self::ClassifyReport,
            "pipe" | "|" => arg.map_or_else(|| Self::Unknown(line.to_string()), Self::Pipe),
            "edit" => Self::Edit,
            "find" | "/" => Self::Find(arg),
            "tab" | "tabnew" => Self::TabNew(arg),
            "tabclose" | "tabc" | "q!" => Self::TabClose,
            "tabs" => Self::TabList,
            "help" | "h" | "?" => Self::Help,
            "quit" | "q" | "exit" => Self::Quit,
            "top" => Self::Top,
            "bottom" => Self::Bottom,
            _ => {
                // `:5` jumps to a tab, `:12` follows a link — both are Vim-ish and cheap.
                if let Ok(n) = name.parse::<usize>() {
                    return Self::TabSelect(n);
                }
                Self::Unknown(line.to_string())
            }
        }
    }

    /// Does this command need a text prompt before it can run?
    #[must_use]
    pub const fn needs_prompt(&self) -> bool {
        matches!(
            self,
            Self::Open(None) | Self::Search(None) | Self::Find(None) | Self::CommandMode
        )
    }

    /// The prompt shown when it does.
    #[must_use]
    pub const fn prompt(&self) -> &'static str {
        match self {
            Self::Open(_) => "open: ",
            Self::Search(_) => "search: ",
            Self::Find(_) => "/",
            Self::CommandMode => ":",
            _ => "",
        }
    }

    /// True for commands that make a network request, so `Esc` knows what to cancel.
    #[must_use]
    pub const fn is_navigation(&self) -> bool {
        matches!(
            self,
            Self::Open(_)
                | Self::Search(_)
                | Self::Home
                | Self::Feed
                | Self::Back
                | Self::Forward
                | Self::Reload
                | Self::ReloadNoCache
                | Self::PageNext
                | Self::PagePrev
                | Self::FollowLink(_)
        )
    }

    /// Every command-mode name, for `:` completion and the help page.
    #[must_use]
    pub fn command_names() -> &'static [&'static str] {
        &[
            "open",
            "search",
            "home",
            "feed",
            "back",
            "forward",
            "reload",
            "stop",
            "bookmark",
            "bookmarks",
            "history",
            "download",
            "downloads",
            "save",
            "settings",
            "set",
            "cookies",
            "cache",
            "source",
            "filter-report",
            "classify-report",
            "pipe",
            "edit",
            "find",
            "tab",
            "tabclose",
            "tabs",
            "help",
            "quit",
            "top",
            "bottom",
        ]
    }
}

impl fmt::Display for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Open(Some(u)) => write!(f, "open {u}"),
            Self::Search(Some(q)) => write!(f, "search {q}"),
            Self::Unknown(s) => write!(f, "unknown command: {s}"),
            other => write!(f, "{other:?}"),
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

    #[test]
    fn every_default_keymap_action_resolves() {
        // This is the startup check that turns a typo in the user's config into a loud
        // failure rather than a dead key.
        let map = sem_config::Keymap::default_validated();
        for action in map.actions() {
            assert!(
                Command::parse_action(action).is_some(),
                "the default keymap binds {action:?}, which no command implements"
            );
        }
    }

    #[test]
    fn unknown_actions_are_rejected() {
        assert!(Command::parse_action("no-such-action").is_none());
        assert!(Command::parse_action("").is_none());
    }

    #[test]
    fn command_lines_parse_with_and_without_arguments() {
        assert_eq!(Command::parse_line(":open"), Command::Open(None));
        assert_eq!(
            Command::parse_line(":open https://a.test/"),
            Command::Open(Some("https://a.test/".into()))
        );
        assert_eq!(Command::parse_line("quit"), Command::Quit);
        assert_eq!(Command::parse_line(":q"), Command::Quit);
    }

    #[test]
    fn cookies_clear_parses_its_optional_domain() {
        assert_eq!(
            Command::parse_line(":cookies clear"),
            Command::CookiesClear(None)
        );
        assert_eq!(
            Command::parse_line(":cookies clear example.test"),
            Command::CookiesClear(Some("example.test".into()))
        );
        assert_eq!(Command::parse_line(":cookies"), Command::Cookies(None));
    }

    #[test]
    fn set_parses_both_separators() {
        assert_eq!(
            Command::parse_line(":set theme light"),
            Command::Set {
                key: "theme".into(),
                value: "light".into()
            }
        );
        assert_eq!(
            Command::parse_line(":set theme=light"),
            Command::Set {
                key: "theme".into(),
                value: "light".into()
            }
        );
        assert_eq!(Command::parse_line(":settings"), Command::Settings);
    }

    #[test]
    fn pipe_and_save_take_their_arguments() {
        assert_eq!(
            Command::parse_line(":pipe wc -w"),
            Command::Pipe("wc -w".into())
        );
        assert_eq!(
            Command::parse_line(":save /tmp/page.txt"),
            Command::Save("/tmp/page.txt".into())
        );
        // A bare `:pipe` has nothing to pipe to.
        assert!(matches!(Command::parse_line(":pipe"), Command::Unknown(_)));
    }

    #[test]
    fn an_empty_line_cancels() {
        assert_eq!(Command::parse_line(":"), Command::Cancel);
        assert_eq!(Command::parse_line("   "), Command::Cancel);
    }

    #[test]
    fn a_bare_number_selects_a_tab() {
        assert_eq!(Command::parse_line(":3"), Command::TabSelect(3));
    }

    #[test]
    fn unknown_commands_are_reported_not_swallowed() {
        match Command::parse_line(":frobnicate") {
            Command::Unknown(s) => assert_eq!(s, "frobnicate"),
            other => panic!("expected Unknown, got {other:?}"),
        }
    }

    #[test]
    fn focus_cycles_through_the_three_panes() {
        assert_eq!(Focus::Content.next(), Focus::Inputs);
        assert_eq!(Focus::Inputs.next(), Focus::Links);
        assert_eq!(Focus::Links.next(), Focus::Content);
        assert_eq!(Focus::Content.prev(), Focus::Links);
        // Command mode is entered directly, never cycled into.
        assert_eq!(Focus::Command.next(), Focus::Content);
    }

    #[test]
    fn prompting_commands_declare_their_prompt() {
        assert!(Command::Open(None).needs_prompt());
        assert!(!Command::Open(Some("x".into())).needs_prompt());
        assert_eq!(Command::Find(None).prompt(), "/");
        assert_eq!(Command::CommandMode.prompt(), ":");
    }

    #[test]
    fn navigation_commands_are_identified_for_cancellation() {
        assert!(Command::Reload.is_navigation());
        assert!(Command::FollowLink(3).is_navigation());
        assert!(!Command::ScrollDown.is_navigation());
        assert!(!Command::Help.is_navigation());
    }

    #[test]
    fn every_advertised_command_name_parses() {
        // A few commands are meaningless without an argument and say so; the test
        // supplies one rather than asserting that `:pipe` alone is valid.
        for name in Command::command_names() {
            let line = match *name {
                "pipe" => "pipe wc -w".to_string(),
                "cache" => "cache clear".to_string(),
                other => other.to_string(),
            };
            assert!(
                !matches!(Command::parse_line(&line), Command::Unknown(_)),
                "{name} is advertised but does not parse"
            );
        }
    }

    #[test]
    fn commands_that_require_an_argument_say_so_rather_than_doing_nothing() {
        assert!(matches!(Command::parse_line(":pipe"), Command::Unknown(_)));
        assert!(matches!(Command::parse_line(":cache"), Command::Unknown(_)));
    }
}
