//! XDG-style paths and config file loading with live reload.

use crate::settings::Settings;
use directories::{BaseDirs, ProjectDirs, UserDirs};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Where everything lives on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub downloads_dir: PathBuf,
}

impl Paths {
    /// Resolve from the platform's conventions.
    ///
    /// Falls back to `./.sembrowse` rather than failing: a browser that will not start
    /// because it cannot find a home directory is worse than one that keeps its state
    /// beside the binary.
    #[must_use]
    pub fn discover() -> Self {
        let proj = ProjectDirs::from("", "", "semantic-browser");
        let (config_dir, data_dir, cache_dir) = proj.map_or_else(
            || {
                let base = PathBuf::from(".sembrowse");
                (base.join("config"), base.join("data"), base.join("cache"))
            },
            |p| {
                (
                    p.config_dir().to_path_buf(),
                    p.data_dir().to_path_buf(),
                    p.cache_dir().to_path_buf(),
                )
            },
        );
        let downloads_dir = UserDirs::new()
            .and_then(|u| u.download_dir().map(Path::to_path_buf))
            .or_else(|| BaseDirs::new().map(|b| b.home_dir().join("Downloads")))
            .unwrap_or_else(|| PathBuf::from("."));
        Self { config_dir, data_dir, cache_dir, downloads_dir }
    }

    /// A profile rooted at an explicit directory. Used by `--profile` and by tests, so a
    /// test never touches the user's real profile.
    #[must_use]
    pub fn rooted(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            cache_dir: root.join("cache"),
            downloads_dir: root.join("downloads"),
        }
    }

    #[must_use]
    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    #[must_use]
    pub fn database(&self) -> PathBuf {
        self.data_dir.join("browser.sqlite")
    }

    #[must_use]
    pub fn offline_dir(&self) -> PathBuf {
        self.data_dir.join("offline")
    }

    #[must_use]
    pub fn session_file(&self) -> PathBuf {
        self.data_dir.join("session.json")
    }

    #[must_use]
    pub fn filter_list_dir(&self) -> PathBuf {
        self.data_dir.join("filters")
    }

    #[must_use]
    pub fn http_cache_dir(&self) -> PathBuf {
        self.cache_dir.join("http")
    }

    #[must_use]
    pub fn log_file(&self) -> PathBuf {
        self.data_dir.join("sembrowse.log")
    }

    /// Create every directory this profile needs.
    pub fn ensure(&self) -> std::io::Result<()> {
        for d in [
            &self.config_dir,
            &self.data_dir,
            &self.cache_dir,
            &self.offline_dir(),
            &self.filter_list_dir(),
            &self.http_cache_dir(),
        ] {
            std::fs::create_dir_all(d)?;
        }
        Ok(())
    }

    /// Resolve the effective download directory, honouring an override in settings.
    #[must_use]
    pub fn resolve_downloads(&self, settings: &Settings) -> PathBuf {
        settings
            .download_dir
            .as_ref()
            .filter(|s| !s.trim().is_empty())
            .map_or_else(|| self.downloads_dir.clone(), |s| expand_tilde(s))
    }
}

/// Expand a leading `~` so config files can use it.
#[must_use]
pub fn expand_tilde(s: &str) -> PathBuf {
    if let Some(rest) = s.strip_prefix("~/") {
        if let Some(base) = BaseDirs::new() {
            return base.home_dir().join(rest);
        }
    }
    PathBuf::from(s)
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("could not read {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("{path} is not valid TOML: {source}")]
    Parse {
        path: String,
        #[source]
        source: toml::de::Error,
    },
    #[error("could not serialize settings: {0}")]
    Serialize(#[from] toml::ser::Error),
    #[error("invalid keymap: {0}")]
    Keymap(#[from] crate::keymap::KeymapError),
}

/// Settings plus the file they came from, so live reload can detect changes.
#[derive(Debug, Clone)]
pub struct ConfigFile {
    pub settings: Settings,
    pub path: PathBuf,
    modified: Option<SystemTime>,
}

impl ConfigFile {
    /// Load, or return defaults when the file does not exist.
    ///
    /// A missing config file is the normal first-run state, not an error.
    pub fn load(paths: &Paths) -> Result<Self, ConfigError> {
        let path = paths.config_file();
        if !path.exists() {
            return Ok(Self { settings: Settings::default(), path, modified: None });
        }
        let text = std::fs::read_to_string(&path)
            .map_err(|source| ConfigError::Io { path: path.display().to_string(), source })?;
        let settings = Settings::from_toml(&text)
            .map_err(|source| ConfigError::Parse { path: path.display().to_string(), source })?;
        let modified = std::fs::metadata(&path).ok().and_then(|m| m.modified().ok());
        Ok(Self { settings, path, modified })
    }

    /// Load, falling back to defaults with a warning if the file is broken.
    ///
    /// A syntax error in a config file must not prevent the browser from starting; the
    /// user needs a working browser to go and read about the mistake.
    #[must_use]
    pub fn load_lenient(paths: &Paths) -> (Self, Option<String>) {
        match Self::load(paths) {
            Ok(c) => (c, None),
            Err(e) => {
                let msg = format!("{e}; using defaults");
                (
                    Self {
                        settings: Settings::default(),
                        path: paths.config_file(),
                        modified: None,
                    },
                    Some(msg),
                )
            }
        }
    }

    /// Write the current settings back, creating parent directories as needed.
    pub fn save(&mut self) -> Result<(), ConfigError> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| ConfigError::Io {
                path: parent.display().to_string(),
                source,
            })?;
        }
        let text = self.settings.to_toml()?;
        let banner = "# SemBrowse configuration.\n\
                      # Every key has a default; delete a line to restore it.\n\
                      # Edit here or use the settings page (press ?).\n\n";
        std::fs::write(&self.path, format!("{banner}{text}")).map_err(|source| {
            ConfigError::Io { path: self.path.display().to_string(), source }
        })?;
        self.modified = std::fs::metadata(&self.path).ok().and_then(|m| m.modified().ok());
        Ok(())
    }

    /// True when the file changed on disk since we last read or wrote it (§21.5 live
    /// reload).
    #[must_use]
    pub fn changed_on_disk(&self) -> bool {
        let Ok(meta) = std::fs::metadata(&self.path) else {
            return false;
        };
        let Ok(m) = meta.modified() else {
            return false;
        };
        self.modified.is_none_or(|prev| m > prev)
    }

    /// Re-read from disk. Returns `Ok(false)` when nothing changed.
    pub fn reload_if_changed(&mut self) -> Result<bool, ConfigError> {
        if !self.changed_on_disk() {
            return Ok(false);
        }
        let text = std::fs::read_to_string(&self.path)
            .map_err(|source| ConfigError::Io { path: self.path.display().to_string(), source })?;
        self.settings = Settings::from_toml(&text).map_err(|source| ConfigError::Parse {
            path: self.path.display().to_string(),
            source,
        })?;
        self.modified = std::fs::metadata(&self.path).ok().and_then(|m| m.modified().ok());
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rooted_paths_stay_under_the_root() {
        let p = Paths::rooted("/tmp/profile-x");
        assert!(p.config_file().starts_with("/tmp/profile-x"));
        assert!(p.database().starts_with("/tmp/profile-x"));
        assert!(p.offline_dir().starts_with("/tmp/profile-x"));
    }

    #[test]
    fn missing_config_file_yields_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::rooted(dir.path());
        let cfg = ConfigFile::load(&paths).unwrap();
        assert_eq!(cfg.settings, Settings::default());
    }

    #[test]
    fn save_then_load_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::rooted(dir.path());
        let mut cfg = ConfigFile::load(&paths).unwrap();
        cfg.settings.theme = crate::settings::Theme::Light;
        cfg.settings.layout.content_percent = 60;
        cfg.save().unwrap();

        let again = ConfigFile::load(&paths).unwrap();
        assert_eq!(again.settings.theme, crate::settings::Theme::Light);
        assert_eq!(again.settings.layout.content_percent, 60);
    }

    #[test]
    fn broken_config_still_starts_the_browser() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::rooted(dir.path());
        paths.ensure().unwrap();
        std::fs::write(paths.config_file(), "this is [not valid toml").unwrap();
        let (cfg, warning) = ConfigFile::load_lenient(&paths);
        assert_eq!(cfg.settings, Settings::default());
        assert!(warning.is_some());
    }

    #[test]
    fn live_reload_detects_external_edits() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::rooted(dir.path());
        paths.ensure().unwrap();
        let mut cfg = ConfigFile::load(&paths).unwrap();
        cfg.save().unwrap();
        assert!(!cfg.reload_if_changed().unwrap());

        // Simulate an external edit with a clearly newer mtime.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(paths.config_file(), "theme = \"monochrome\"\n").unwrap();
        assert!(cfg.reload_if_changed().unwrap());
        assert_eq!(cfg.settings.theme, crate::settings::Theme::Monochrome);
    }

    #[test]
    fn download_override_is_honoured() {
        let paths = Paths::rooted("/tmp/p");
        let mut s = Settings::default();
        assert_eq!(paths.resolve_downloads(&s), PathBuf::from("/tmp/p/downloads"));
        s.download_dir = Some("/tmp/elsewhere".into());
        assert_eq!(paths.resolve_downloads(&s), PathBuf::from("/tmp/elsewhere"));
        s.download_dir = Some("   ".into());
        assert_eq!(paths.resolve_downloads(&s), PathBuf::from("/tmp/p/downloads"));
    }

    #[test]
    fn ensure_creates_the_tree() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::rooted(dir.path());
        paths.ensure().unwrap();
        assert!(paths.config_dir.is_dir());
        assert!(paths.offline_dir().is_dir());
        assert!(paths.http_cache_dir().is_dir());
    }
}
