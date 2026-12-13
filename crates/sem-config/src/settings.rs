//! Configuration (§21.5) and resource guards (§23.3).
//!
//! The TOML file is intentionally shallow and readable. Every field has a default, so a
//! missing or partial config file is normal rather than an error, and a config written by
//! an older version keeps working.

use crate::keymap::RawKeymap;
use serde::{Deserialize, Serialize};

/// Bumped when a migration is needed. `Settings::migrate` handles the upgrade.
pub const CONFIG_VERSION: u16 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Theme {
    #[default]
    Dark,
    Light,
    HighContrast,
    Monochrome,
}

impl Theme {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
            Self::HighContrast => "high-contrast",
            Self::Monochrome => "monochrome",
        }
    }

    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            "dark" => Some(Self::Dark),
            "light" => Some(Self::Light),
            "high-contrast" | "highcontrast" => Some(Self::HighContrast),
            "monochrome" | "mono" => Some(Self::Monochrome),
            _ => None,
        }
    }

    #[must_use]
    pub const fn all() -> &'static [Self] {
        &[
            Self::Dark,
            Self::Light,
            Self::HighContrast,
            Self::Monochrome,
        ]
    }
}

/// Cookie acceptance policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CookiePolicy {
    /// Accept first-party, block third-party. The default.
    #[default]
    BlockThirdParty,
    /// Accept everything.
    AcceptAll,
    /// Accept but never persist to disk.
    SessionOnly,
    /// Accept nothing.
    Block,
}

impl CookiePolicy {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::BlockThirdParty => "block-third-party",
            Self::AcceptAll => "accept-all",
            Self::SessionOnly => "session-only",
            Self::Block => "block",
        }
    }

    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            "block-third-party" | "blockthirdparty" => Some(Self::BlockThirdParty),
            "accept-all" | "acceptall" | "all" => Some(Self::AcceptAll),
            "session-only" | "sessiononly" | "session" => Some(Self::SessionOnly),
            "block" | "none" => Some(Self::Block),
            _ => None,
        }
    }

    #[must_use]
    pub const fn persists(self) -> bool {
        matches!(self, Self::BlockThirdParty | Self::AcceptAll)
    }
}

/// Which user agent to present (§15).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UserAgentMode {
    /// A current, standard desktop UA, so sites do not block an unknown client.
    #[default]
    Desktop,
    /// Identify honestly as `tbro`. Some sites will refuse.
    Honest,
    /// A user-supplied string.
    Custom(String),
}

/// A current desktop Firefox UA. Sites gate on UA far more than they should; presenting
/// an unknown one is the single fastest way to get a 403 on day one.
pub const DEFAULT_USER_AGENT: &str =
    "Mozilla/5.0 (X11; Linux x86_64; rv:128.0) Gecko/20100101 Firefox/128.0";

/// The honest identifier, offered as an option and used for the filter-list fetch.
pub const HONEST_USER_AGENT: &str = concat!(
    "tbro/",
    env!("CARGO_PKG_VERSION"),
    " (semantic terminal browser)"
);

impl UserAgentMode {
    #[must_use]
    pub fn resolve(&self) -> &str {
        match self {
            Self::Desktop => DEFAULT_USER_AGENT,
            Self::Honest => HONEST_USER_AGENT,
            Self::Custom(s) => s,
        }
    }
}

/// Pane geometry (§10.1).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Layout {
    /// Percentage of the terminal given to the content pane.
    pub content_percent: u16,
    /// Maximum content width in cells; long lines are hard to read even when there is room.
    pub max_content_width: u16,
    /// Below this many columns, switch to stacked single-pane mode (§10.2).
    pub stacked_below_columns: u16,
    /// Percentage of the right column given to the inputs panel.
    pub inputs_percent: u16,
    /// Max height in rows for one inline image.
    pub max_image_rows: u16,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            content_percent: 70,
            max_content_width: 96,
            stacked_below_columns: 100,
            inputs_percent: 50,
            max_image_rows: 30,
        }
    }
}

impl Layout {
    /// Clamp user-supplied values into a range that cannot produce a broken frame.
    pub fn sanitize(&mut self) {
        self.content_percent = self.content_percent.clamp(30, 90);
        self.inputs_percent = self.inputs_percent.clamp(10, 90);
        self.max_content_width = self.max_content_width.clamp(20, 400);
        self.stacked_below_columns = self.stacked_below_columns.clamp(20, 300);
        self.max_image_rows = self.max_image_rows.clamp(1, 100);
    }
}

/// Resource guards (§23.3). Vague limits are no limits, so each has a number and a test.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Limits {
    pub max_response_bytes: u64,
    /// Reject a response whose decompressed size exceeds this multiple of the compressed
    /// size — the gzip-bomb guard.
    pub max_decompress_ratio: u32,
    pub max_image_pixels: u64,
    pub max_redirects: u8,
    pub max_dom_nodes: u32,
    pub max_dom_depth: u16,
    pub connect_timeout_secs: u64,
    pub total_timeout_secs: u64,
    pub max_concurrent_per_host: u8,
    /// Cap on the number of links extracted from one page.
    pub max_links: u32,
    /// Cap on the number of forms extracted from one page.
    pub max_forms: u16,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_response_bytes: 32 * 1024 * 1024,
            max_decompress_ratio: 20,
            max_image_pixels: 50_000_000,
            max_redirects: 10,
            max_dom_nodes: 500_000,
            max_dom_depth: 512,
            connect_timeout_secs: 10,
            total_timeout_secs: 60,
            max_concurrent_per_host: 4,
            max_links: 5_000,
            max_forms: 200,
        }
    }
}

impl Limits {
    /// Keep user overrides inside sane bounds; a limit of zero would be a denial of
    /// service against the user rather than a protection.
    pub fn sanitize(&mut self) {
        self.max_response_bytes = self.max_response_bytes.clamp(64 * 1024, 512 * 1024 * 1024);
        self.max_decompress_ratio = self.max_decompress_ratio.clamp(2, 1000);
        self.max_image_pixels = self.max_image_pixels.clamp(10_000, 500_000_000);
        self.max_redirects = self.max_redirects.clamp(0, 50);
        self.max_dom_nodes = self.max_dom_nodes.clamp(1_000, 5_000_000);
        self.max_dom_depth = self.max_dom_depth.clamp(16, 4_096);
        self.connect_timeout_secs = self.connect_timeout_secs.clamp(1, 300);
        self.total_timeout_secs = self.total_timeout_secs.clamp(1, 3_600);
        self.max_concurrent_per_host = self.max_concurrent_per_host.clamp(1, 16);
        self.max_links = self.max_links.clamp(10, 100_000);
        self.max_forms = self.max_forms.clamp(1, 5_000);
    }
}

/// Privacy and filtering.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Privacy {
    pub ad_blocking: bool,
    /// Apply the filter lists' *element-hiding* rules to the page as well as their
    /// request-blocking rules.
    ///
    /// Separate from `ad_blocking` because it fails differently. Blocking a request that
    /// turns out to be wanted costs an image; hiding an element that turns out to be
    /// wanted costs content. Both default on — with no CSS an unhidden ad slot is just
    /// text in the middle of the article — but a user who hits a false positive needs to
    /// be able to switch off the half that caused it.
    pub cosmetic_filtering: bool,
    /// Remove boilerplate: overlays, consent banners, recommendation carousels.
    pub boilerplate_removal: bool,
    /// Send a `Referer` header on cross-origin navigation.
    pub send_referer: bool,
    /// Send `Do-Not-Track`. Largely ignored, but free to send.
    pub send_dnt: bool,
    /// Fetch filter-list updates. §2 makes this the *only* non-user-initiated request,
    /// and it must be disclosed and disableable — so it is a setting, defaulting off
    /// until the user consents (§32).
    pub filter_list_updates: bool,
    /// Days between filter-list refreshes when updates are enabled.
    pub filter_list_refresh_days: u32,
    /// Keep history entries for this many days. Zero means forever.
    pub history_retention_days: u32,
    /// Warn about lookalike (punycode/homograph) domains.
    pub homograph_warnings: bool,
}

impl Default for Privacy {
    fn default() -> Self {
        Self {
            ad_blocking: true,
            cosmetic_filtering: true,
            boilerplate_removal: true,
            send_referer: true,
            send_dnt: true,
            filter_list_updates: false,
            filter_list_refresh_days: 7,
            history_retention_days: 0,
            homograph_warnings: true,
        }
    }
}

/// HTTP cache behaviour (§15).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct CacheSettings {
    pub enabled: bool,
    pub max_bytes: u64,
    /// Cap on one cached entry, so a single huge response cannot fill the cache.
    pub max_entry_bytes: u64,
}

impl Default for CacheSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            max_bytes: 128 * 1024 * 1024,
            max_entry_bytes: 8 * 1024 * 1024,
        }
    }
}

/// Everything configurable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Settings {
    pub version: u16,

    // --- browsing ---
    /// Search backend id, e.g. `duckduckgo`, `brave`, `marginalia`, `custom`.
    pub search_engine: String,
    /// Template used when `search_engine = "custom"`; `{query}` is substituted.
    pub custom_search_template: Option<String>,
    pub home_url: String,
    /// Command used for `o` / `O`. `"system"` means the OS default handler.
    pub external_browser: String,

    // --- chat ---
    /// Model asked for on `tbro://chat`.
    pub chat_model: String,
    /// Chat completions endpoint. Anything speaking the `OpenAI` wire format works, which
    /// is most of them — including a model running locally.
    pub chat_endpoint: String,
    /// Standing instructions sent ahead of every conversation. Empty means none.
    pub chat_system_prompt: String,

    // --- rendering ---
    pub theme: Theme,
    pub images: bool,
    /// Accept mouse clicks and the scroll wheel.
    ///
    /// On by default, but worth knowing what it costs: while the browser is capturing the
    /// mouse, your terminal's own click-to-select-text stops working, because the escape
    /// sequences go here instead. Turn it off to get that back — most terminals also let
    /// you hold Shift or Option to bypass capture for one drag.
    pub mouse: bool,
    /// Run the UAX #9 reordering pass. Turn off for terminals that do their own bidi.
    pub bidi_reorder: bool,
    /// Show `~0.82`-style confidence badges beside inferred labels.
    pub show_confidence: bool,
    pub layout: Layout,

    // --- capability ---
    /// Reserved for the staged JavaScript work (§18). No engine ships in v1, so this is
    /// honest about being inert rather than pretending.
    pub javascript: bool,

    // --- network ---
    #[serde(rename = "user-agent")]
    pub user_agent: UserAgentMode,
    pub accept_language: String,
    pub cookies: CookiePolicy,
    pub cache: CacheSettings,
    pub limits: Limits,
    pub privacy: Privacy,

    // --- storage ---
    /// Download directory. `None` means the OS Downloads folder.
    pub download_dir: Option<String>,
    /// Maximum tabs kept live before the oldest is suspended.
    pub max_tabs: u16,
    /// Restore the previous session's tabs on start.
    pub restore_session: bool,

    // --- input ---
    /// Milliseconds to wait for the second key of a sequence.
    pub key_timeout_ms: u64,
    /// Permit a binding that is a strict prefix of another, resolved by the timeout.
    pub allow_prefix_timeout: bool,
    /// User keymap overrides. An empty value unbinds.
    pub keymap: RawKeymap,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            search_engine: "duckduckgo".into(),
            custom_search_template: None,
            home_url: "tbro://home".into(),
            chat_model: "gpt-4o".into(),
            chat_endpoint: "https://api.openai.com/v1/chat/completions".into(),
            chat_system_prompt: String::new(),
            external_browser: "system".into(),
            theme: Theme::Dark,
            images: true,
            mouse: true,
            bidi_reorder: true,
            show_confidence: true,
            layout: Layout::default(),
            javascript: false,
            user_agent: UserAgentMode::Desktop,
            accept_language: "en-US,en;q=0.9".into(),
            cookies: CookiePolicy::BlockThirdParty,
            cache: CacheSettings::default(),
            limits: Limits::default(),
            privacy: Privacy::default(),
            download_dir: None,
            max_tabs: 32,
            restore_session: true,
            key_timeout_ms: 700,
            allow_prefix_timeout: false,
            keymap: RawKeymap::new(),
        }
    }
}

impl Settings {
    /// Parse from TOML, tolerating unknown keys so a newer config does not break an
    /// older binary.
    pub fn from_toml(s: &str) -> Result<Self, toml::de::Error> {
        let mut settings: Self = toml::from_str(s)?;
        settings.migrate();
        settings.sanitize();
        Ok(settings)
    }

    pub fn to_toml(&self) -> Result<String, toml::ser::Error> {
        toml::to_string_pretty(self)
    }

    /// Apply versioned migrations (§21.5).
    pub fn migrate(&mut self) {
        // v0 predates the version field; nothing structural changed, so the migration is
        // just the stamp. Future migrations chain from here.
        if self.version == 0 {
            self.version = 1;
        }
        self.version = CONFIG_VERSION;
    }

    /// Clamp everything user-supplied into a workable range.
    pub fn sanitize(&mut self) {
        self.layout.sanitize();
        self.limits.sanitize();
        self.max_tabs = self.max_tabs.clamp(1, 500);
        self.key_timeout_ms = self.key_timeout_ms.clamp(50, 10_000);
        self.privacy.filter_list_refresh_days = self.privacy.filter_list_refresh_days.clamp(1, 365);
        if self.accept_language.trim().is_empty() {
            self.accept_language = "en-US,en;q=0.9".into();
        }
    }

    /// Set a value by dotted key. Backs the `tbro://settings` page and `:set`.
    ///
    /// Returns a human-readable error rather than a type error, because the caller is a
    /// form on screen.
    pub fn set(&mut self, key: &str, value: &str) -> Result<(), String> {
        let v = value.trim();
        let parse_bool = |v: &str| -> Result<bool, String> {
            match v.to_ascii_lowercase().as_str() {
                "true" | "yes" | "on" | "1" => Ok(true),
                "false" | "no" | "off" | "0" | "" => Ok(false),
                _ => Err(format!("expected true or false, got {v:?}")),
            }
        };
        match key {
            "search-engine" | "search_engine" => self.search_engine = v.to_string(),
            "custom-search-template" => {
                self.custom_search_template = if v.is_empty() {
                    None
                } else {
                    Some(v.to_string())
                };
            }
            "home-url" | "home_url" => self.home_url = v.to_string(),
            _ if self.set_chat(key, v) => {}
            "external-browser" | "external_browser" => self.external_browser = v.to_string(),
            "theme" => {
                self.theme = Theme::parse(v).ok_or_else(|| format!("unknown theme {v:?}"))?;
            }
            "images" => self.images = parse_bool(v)?,
            "mouse" => self.mouse = parse_bool(v)?,
            "bidi-reorder" => self.bidi_reorder = parse_bool(v)?,
            "show-confidence" => self.show_confidence = parse_bool(v)?,
            "javascript" => self.javascript = parse_bool(v)?,
            "cookies" => {
                self.cookies =
                    CookiePolicy::parse(v).ok_or_else(|| format!("unknown cookie policy {v:?}"))?;
            }
            "user-agent" | "user_agent" => {
                self.user_agent = match v.to_ascii_lowercase().as_str() {
                    "desktop" | "default" => UserAgentMode::Desktop,
                    "honest" | "tbro" => UserAgentMode::Honest,
                    _ => UserAgentMode::Custom(v.to_string()),
                };
            }
            "accept-language" => self.accept_language = v.to_string(),
            "ad-blocking" => self.privacy.ad_blocking = parse_bool(v)?,
            "cosmetic-filtering" => self.privacy.cosmetic_filtering = parse_bool(v)?,
            "boilerplate-removal" => self.privacy.boilerplate_removal = parse_bool(v)?,
            "filter-list-updates" => self.privacy.filter_list_updates = parse_bool(v)?,
            "send-referer" => self.privacy.send_referer = parse_bool(v)?,
            "send-dnt" => self.privacy.send_dnt = parse_bool(v)?,
            "homograph-warnings" => self.privacy.homograph_warnings = parse_bool(v)?,
            "history-retention-days" => {
                self.privacy.history_retention_days = v
                    .parse()
                    .map_err(|_| format!("expected a number, got {v:?}"))?;
            }
            "cache" => self.cache.enabled = parse_bool(v)?,
            "cache-max-bytes" => {
                self.cache.max_bytes = v
                    .parse()
                    .map_err(|_| format!("expected a number, got {v:?}"))?;
            }
            "content-width" | "max-content-width" => {
                self.layout.max_content_width = v
                    .parse()
                    .map_err(|_| format!("expected a number, got {v:?}"))?;
            }
            "content-percent" => {
                self.layout.content_percent = v
                    .parse()
                    .map_err(|_| format!("expected a number, got {v:?}"))?;
            }
            "inputs-percent" => {
                self.layout.inputs_percent = v
                    .parse()
                    .map_err(|_| format!("expected a number, got {v:?}"))?;
            }
            "max-image-rows" => {
                self.layout.max_image_rows = v
                    .parse()
                    .map_err(|_| format!("expected a number, got {v:?}"))?;
            }
            "download-dir" => {
                self.download_dir = if v.is_empty() {
                    None
                } else {
                    Some(v.to_string())
                };
            }
            "max-tabs" => {
                self.max_tabs = v
                    .parse()
                    .map_err(|_| format!("expected a number, got {v:?}"))?;
            }
            "restore-session" => self.restore_session = parse_bool(v)?,
            "key-timeout-ms" => {
                self.key_timeout_ms = v
                    .parse()
                    .map_err(|_| format!("expected a number, got {v:?}"))?;
            }
            "allow-prefix-timeout" => self.allow_prefix_timeout = parse_bool(v)?,
            other => return Err(format!("unknown setting {other:?}")),
        }
        self.sanitize();
        Ok(())
    }

    /// The chat keys, split out so [`Self::set`] stays inside the line budget.
    ///
    /// Returns whether the key was one of them, so the caller's match can fall through to
    /// its "unknown setting" arm untouched.
    fn set_chat(&mut self, key: &str, v: &str) -> bool {
        match key {
            "chat-model" | "chat_model" => self.chat_model = v.to_string(),
            "chat-endpoint" | "chat_endpoint" => self.chat_endpoint = v.to_string(),
            "chat-system-prompt" | "chat_system_prompt" => self.chat_system_prompt = v.to_string(),
            _ => return false,
        }
        true
    }

    /// Read a value by dotted key, for the settings page's initial field values.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<String> {
        Some(match key {
            "search-engine" => self.search_engine.clone(),
            "custom-search-template" => self.custom_search_template.clone().unwrap_or_default(),
            "home-url" => self.home_url.clone(),
            "chat-model" => self.chat_model.clone(),
            "chat-endpoint" => self.chat_endpoint.clone(),
            "chat-system-prompt" => self.chat_system_prompt.clone(),
            "external-browser" => self.external_browser.clone(),
            "theme" => self.theme.label().to_string(),
            "images" => self.images.to_string(),
            "mouse" => self.mouse.to_string(),
            "bidi-reorder" => self.bidi_reorder.to_string(),
            "show-confidence" => self.show_confidence.to_string(),
            "javascript" => self.javascript.to_string(),
            "cookies" => self.cookies.label().to_string(),
            "user-agent" => match &self.user_agent {
                UserAgentMode::Desktop => "desktop".into(),
                UserAgentMode::Honest => "honest".into(),
                UserAgentMode::Custom(s) => s.clone(),
            },
            "accept-language" => self.accept_language.clone(),
            "ad-blocking" => self.privacy.ad_blocking.to_string(),
            "cosmetic-filtering" => self.privacy.cosmetic_filtering.to_string(),
            "boilerplate-removal" => self.privacy.boilerplate_removal.to_string(),
            "filter-list-updates" => self.privacy.filter_list_updates.to_string(),
            "send-referer" => self.privacy.send_referer.to_string(),
            "send-dnt" => self.privacy.send_dnt.to_string(),
            "homograph-warnings" => self.privacy.homograph_warnings.to_string(),
            "history-retention-days" => self.privacy.history_retention_days.to_string(),
            "cache" => self.cache.enabled.to_string(),
            "cache-max-bytes" => self.cache.max_bytes.to_string(),
            "content-width" | "max-content-width" => self.layout.max_content_width.to_string(),
            "content-percent" => self.layout.content_percent.to_string(),
            "inputs-percent" => self.layout.inputs_percent.to_string(),
            "max-image-rows" => self.layout.max_image_rows.to_string(),
            "download-dir" => self.download_dir.clone().unwrap_or_default(),
            "max-tabs" => self.max_tabs.to_string(),
            "restore-session" => self.restore_session.to_string(),
            "key-timeout-ms" => self.key_timeout_ms.to_string(),
            "allow-prefix-timeout" => self.allow_prefix_timeout.to_string(),
            _ => return None,
        })
    }

    /// Every settable key with a human label and a kind hint, so `tbro://settings` can be
    /// built entirely from this list rather than hand-written markup.
    #[must_use]
    pub fn schema() -> &'static [SettingSpec] {
        SETTING_SCHEMA
    }
}

/// One row of the settings page.
pub struct SettingSpec {
    pub key: &'static str,
    pub label: &'static str,
    pub help: &'static str,
    pub kind: SettingKind,
    pub group: &'static str,
}

pub enum SettingKind {
    Bool,
    Text,
    Number,
    Choice(&'static [&'static str]),
}

static SETTING_SCHEMA: &[SettingSpec] = &[
    SettingSpec {
        key: "search-engine",
        label: "Search engine",
        help: "Backend used by gs and by go when the input is not a URL.",
        kind: SettingKind::Choice(&[
            "duckduckgo",
            "brave",
            "startpage",
            "marginalia",
            "searxng",
            "wikipedia",
            "custom",
        ]),
        group: "Browsing",
    },
    SettingSpec {
        key: "custom-search-template",
        label: "Custom search URL",
        help: "Used when the engine is \"custom\". {query} is replaced.",
        kind: SettingKind::Text,
        group: "Browsing",
    },
    SettingSpec {
        key: "home-url",
        label: "Home page",
        help: "Opened by gh and at startup.",
        kind: SettingKind::Text,
        group: "Browsing",
    },
    SettingSpec {
        key: "external-browser",
        label: "External browser",
        help: "Command for o and O. \"system\" uses the OS default handler.",
        kind: SettingKind::Text,
        group: "Browsing",
    },
    SettingSpec {
        key: "chat-model",
        label: "Chat model",
        help: "Model asked for on tbro://chat, e.g. gpt-4o.",
        kind: SettingKind::Text,
        group: "Chat",
    },
    SettingSpec {
        key: "chat-endpoint",
        label: "Chat endpoint",
        help: "Chat completions URL. Any service speaking OpenAI's format works.",
        kind: SettingKind::Text,
        group: "Chat",
    },
    SettingSpec {
        key: "chat-system-prompt",
        label: "Chat instructions",
        help: "Standing instructions sent ahead of every conversation. Blank for none.",
        kind: SettingKind::Text,
        group: "Chat",
    },
    SettingSpec {
        key: "theme",
        label: "Theme",
        help: "Colour scheme. NO_COLOR always wins over this.",
        kind: SettingKind::Choice(&["dark", "light", "high-contrast", "monochrome"]),
        group: "Display",
    },
    SettingSpec {
        key: "images",
        label: "Show images",
        help: "Render images inline when the terminal supports a graphics protocol.",
        kind: SettingKind::Bool,
        group: "Display",
    },
    SettingSpec {
        key: "mouse",
        label: "Mouse",
        help: "Click to follow links and pick fields, and scroll with the wheel. While \
               this is on, your terminal's own text selection is disabled.",
        kind: SettingKind::Bool,
        group: "Display",
    },
    SettingSpec {
        key: "bidi-reorder",
        label: "Reorder bidirectional text",
        help: "Turn off if your terminal implements the Unicode bidi algorithm itself.",
        kind: SettingKind::Bool,
        group: "Display",
    },
    SettingSpec {
        key: "show-confidence",
        label: "Show inference confidence",
        help: "Display ~0.82 badges beside inferred form labels.",
        kind: SettingKind::Bool,
        group: "Display",
    },
    SettingSpec {
        key: "content-percent",
        label: "Content pane width (%)",
        help: "Share of the terminal given to the reading pane.",
        kind: SettingKind::Number,
        group: "Display",
    },
    SettingSpec {
        key: "max-content-width",
        label: "Maximum text width",
        help: "Columns of prose before wrapping, even on a wide terminal.",
        kind: SettingKind::Number,
        group: "Display",
    },
    SettingSpec {
        key: "inputs-percent",
        label: "Inputs panel height (%)",
        help: "Share of the right column given to inputs rather than links.",
        kind: SettingKind::Number,
        group: "Display",
    },
    SettingSpec {
        key: "max-image-rows",
        label: "Maximum image height",
        help: "Rows one inline image may occupy.",
        kind: SettingKind::Number,
        group: "Display",
    },
    SettingSpec {
        key: "ad-blocking",
        label: "Block ads and trackers",
        help: "Filter requests using EasyList and EasyPrivacy rules.",
        kind: SettingKind::Bool,
        group: "Privacy",
    },
    SettingSpec {
        key: "cosmetic-filtering",
        label: "Hide ad slots in the page",
        help: "Remove the ad containers the markup still carries after the request was blocked.",
        kind: SettingKind::Bool,
        group: "Privacy",
    },
    SettingSpec {
        key: "boilerplate-removal",
        label: "Remove page boilerplate",
        help: "Strip overlays, consent banners, and recommendation carousels.",
        kind: SettingKind::Bool,
        group: "Privacy",
    },
    SettingSpec {
        key: "filter-list-updates",
        label: "Update filter lists",
        help: "The only request this browser makes on its own. Off until you enable it.",
        kind: SettingKind::Bool,
        group: "Privacy",
    },
    SettingSpec {
        key: "cookies",
        label: "Cookie policy",
        help: "Cookies are kept in this browser's own jar, never read from another browser.",
        kind: SettingKind::Choice(&["block-third-party", "accept-all", "session-only", "block"]),
        group: "Privacy",
    },
    SettingSpec {
        key: "send-referer",
        label: "Send Referer header",
        help: "Some sites reject requests without one.",
        kind: SettingKind::Bool,
        group: "Privacy",
    },
    SettingSpec {
        key: "send-dnt",
        label: "Send Do-Not-Track",
        help: "Widely ignored, but costs nothing.",
        kind: SettingKind::Bool,
        group: "Privacy",
    },
    SettingSpec {
        key: "homograph-warnings",
        label: "Warn about lookalike domains",
        help: "Flag punycode hosts that imitate a familiar name.",
        kind: SettingKind::Bool,
        group: "Privacy",
    },
    SettingSpec {
        key: "history-retention-days",
        label: "History retention (days)",
        help: "0 keeps history until you clear it.",
        kind: SettingKind::Number,
        group: "Privacy",
    },
    SettingSpec {
        key: "user-agent",
        label: "User agent",
        help: "\"desktop\" avoids blocks; \"honest\" identifies as tbro.",
        kind: SettingKind::Text,
        group: "Network",
    },
    SettingSpec {
        key: "accept-language",
        label: "Accept-Language",
        help: "Languages requested from servers.",
        kind: SettingKind::Text,
        group: "Network",
    },
    SettingSpec {
        key: "cache",
        label: "Enable HTTP cache",
        help: "Honours ETag and Cache-Control, with an LRU size cap.",
        kind: SettingKind::Bool,
        group: "Network",
    },
    SettingSpec {
        key: "cache-max-bytes",
        label: "Cache size (bytes)",
        help: "Total on-disk cache budget.",
        kind: SettingKind::Number,
        group: "Network",
    },
    SettingSpec {
        key: "javascript",
        label: "JavaScript",
        help: "No engine ships in this version; pages needing JS are reported, not run.",
        kind: SettingKind::Bool,
        group: "Network",
    },
    SettingSpec {
        key: "download-dir",
        label: "Download directory",
        help: "Empty uses your system Downloads folder.",
        kind: SettingKind::Text,
        group: "Storage",
    },
    SettingSpec {
        key: "max-tabs",
        label: "Maximum tabs",
        help: "Older tabs are suspended past this count.",
        kind: SettingKind::Number,
        group: "Storage",
    },
    SettingSpec {
        key: "restore-session",
        label: "Restore tabs on start",
        help: "Reopen the tabs from your last session.",
        kind: SettingKind::Bool,
        group: "Storage",
    },
    SettingSpec {
        key: "key-timeout-ms",
        label: "Key sequence timeout (ms)",
        help: "How long to wait for the second key of a sequence.",
        kind: SettingKind::Number,
        group: "Keyboard",
    },
    SettingSpec {
        key: "allow-prefix-timeout",
        label: "Allow prefix key collisions",
        help: "Permit bindings like ] and ]] together, resolved by the timeout.",
        kind: SettingKind::Bool,
        group: "Keyboard",
    },
];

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
    fn defaults_round_trip_through_toml() {
        let s = Settings::default();
        let text = s.to_toml().unwrap();
        let back = Settings::from_toml(&text).unwrap();
        assert_eq!(s, back);
    }

    #[test]
    fn the_briefs_example_config_parses() {
        // §21.5 shows this exact shape; it must keep working.
        let text = r#"
search-engine = "duckduckgo"
javascript = false
images = true
external-browser = "system"
theme = "light"
"#;
        let s = Settings::from_toml(text).unwrap();
        assert_eq!(s.search_engine, "duckduckgo");
        assert!(!s.javascript);
        assert!(s.images);
        assert_eq!(s.theme, Theme::Light);
        // Everything unspecified falls back to defaults.
        assert_eq!(s.limits.max_redirects, 10);
    }

    #[test]
    fn empty_config_is_all_defaults() {
        assert_eq!(Settings::from_toml("").unwrap(), Settings::default());
    }

    #[test]
    fn unknown_keys_do_not_break_parsing() {
        let s = Settings::from_toml("theme = \"dark\"\nfuture-option = 42\n");
        assert!(
            s.is_ok(),
            "a newer config must not break an older binary: {s:?}"
        );
    }

    #[test]
    fn absurd_values_are_clamped_not_obeyed() {
        let s = Settings::from_toml(
            "[layout]\ncontent-percent = 500\n[limits]\nmax-redirects = 250\nmax-dom-depth = 0\n",
        )
        .unwrap();
        assert_eq!(s.layout.content_percent, 90);
        assert_eq!(s.limits.max_redirects, 50);
        assert_eq!(s.limits.max_dom_depth, 16);
    }

    #[test]
    fn default_limits_match_the_brief() {
        let l = Limits::default();
        assert_eq!(l.max_response_bytes, 32 * 1024 * 1024);
        assert_eq!(l.max_decompress_ratio, 20);
        assert_eq!(l.max_image_pixels, 50_000_000);
        assert_eq!(l.max_redirects, 10);
        assert_eq!(l.max_dom_nodes, 500_000);
        assert_eq!(l.max_dom_depth, 512);
        assert_eq!(l.connect_timeout_secs, 10);
        assert_eq!(l.total_timeout_secs, 60);
        assert_eq!(l.max_concurrent_per_host, 4);
    }

    #[test]
    fn filter_list_updates_are_off_until_consent() {
        // §2 and §32: the only non-user-initiated request, so it must be opt-in.
        assert!(!Privacy::default().filter_list_updates);
    }

    #[test]
    fn set_and_get_round_trip_for_every_schema_key() {
        let mut s = Settings::default();
        for spec in Settings::schema() {
            let current = s
                .get(spec.key)
                .unwrap_or_else(|| panic!("no getter for {}", spec.key));
            s.set(spec.key, &current)
                .unwrap_or_else(|e| panic!("setter for {} rejected its own value: {e}", spec.key));
            assert_eq!(
                s.get(spec.key).as_deref(),
                Some(current.as_str()),
                "{}",
                spec.key
            );
        }
    }

    #[test]
    fn set_rejects_unknown_keys_and_bad_values() {
        let mut s = Settings::default();
        assert!(s.set("no-such-key", "1").is_err());
        assert!(s.set("theme", "chartreuse").is_err());
        assert!(s.set("images", "maybe").is_err());
        assert!(s.set("max-tabs", "lots").is_err());
    }

    #[test]
    fn user_agent_modes_resolve() {
        assert!(UserAgentMode::Desktop.resolve().contains("Mozilla"));
        assert!(UserAgentMode::Honest.resolve().contains("tbro"));
        assert_eq!(UserAgentMode::Custom("x".into()).resolve(), "x");
    }

    #[test]
    fn cookie_policy_persistence_matches_intent() {
        assert!(CookiePolicy::BlockThirdParty.persists());
        assert!(!CookiePolicy::SessionOnly.persists());
        assert!(!CookiePolicy::Block.persists());
    }
}
