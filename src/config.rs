//! Configuration and path resolution for caravela.
//!
//! State lives under the XDG state directory (`$XDG_STATE_HOME/caravela`,
//! falling back to `~/.local/state/caravela`). Configuration is read from
//! `$XDG_CONFIG_HOME/caravela/config.toml` (falling back to
//! `~/.config/caravela/config.toml`).
//!
//! The library API accepts a fully-resolved [`CaravelaConfig`], so embedders
//! (e.g. omens) can point caravela at any root they like rather than the
//! default XDG location.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// How the browser binary is provided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserMode {
    /// A pinned Chrome-for-Testing build downloaded and managed by caravela.
    Bundled,
    /// A browser already installed on the system.
    System,
}

impl BrowserMode {
    pub fn as_str(self) -> &'static str {
        match self {
            BrowserMode::Bundled => "bundled",
            BrowserMode::System => "system",
        }
    }

    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "bundled" => Ok(BrowserMode::Bundled),
            "system" => Ok(BrowserMode::System),
            other => Err(format!(
                "browser.mode must be `bundled` or `system`, got `{other}`"
            )),
        }
    }
}

/// Browser-related configuration.
#[derive(Debug, Clone)]
pub struct BrowserConfig {
    pub mode: BrowserMode,
    /// Explicit path to a system browser binary (only used in [`BrowserMode::System`]).
    pub system_binary_path: Option<PathBuf>,
    /// Chrome-for-Testing build number; `0` means "use the pinned default".
    pub bundled_build: u64,
    /// Override for the browser profile (user-data) directory.
    pub user_data_dir: Option<PathBuf>,
    /// Extra command-line arguments passed to the browser at launch.
    pub extra_args: Vec<String>,
    /// Default cap on page text returned by `content` (characters).
    pub max_page_chars: u32,
}

impl Default for BrowserConfig {
    fn default() -> Self {
        Self {
            mode: BrowserMode::System,
            system_binary_path: None,
            bundled_build: 0,
            user_data_dir: None,
            extra_args: Vec::new(),
            max_page_chars: 16000,
        }
    }
}

/// Fully-resolved configuration with absolute paths.
#[derive(Debug, Clone)]
pub struct CaravelaConfig {
    /// Root of all caravela state (chromium installs, profiles, session state).
    pub root_dir: PathBuf,
    /// Path the configuration was (or would be) read from.
    pub config_file: PathBuf,
    pub browser: BrowserConfig,
}

impl CaravelaConfig {
    /// Resolve configuration from the default XDG locations.
    ///
    /// `root_override` (typically a `--root` flag) wins over everything; then
    /// the `CARAVELA_ROOT` environment variable; then `root_dir` from the
    /// config file; then the XDG state default.
    pub fn load(root_override: Option<PathBuf>) -> Result<Self, String> {
        let config_file = default_config_file()?;
        let file = if config_file.exists() {
            parse_config_file(&config_file)?
        } else {
            FileConfig::default()
        };
        Self::from_file(config_file, file, root_override)
    }

    /// Build a configuration rooted at an explicit directory, using defaults
    /// for everything else. Intended for embedders.
    pub fn with_root(root_dir: impl Into<PathBuf>) -> Self {
        let root_dir = root_dir.into();
        Self {
            config_file: root_dir.join("config.toml"),
            root_dir,
            browser: BrowserConfig::default(),
        }
    }

    fn from_file(
        config_file: PathBuf,
        file: FileConfig,
        root_override: Option<PathBuf>,
    ) -> Result<Self, String> {
        let mode = BrowserMode::parse(&file.browser.mode)?;

        let root_dir = if let Some(root) = root_override {
            root
        } else if let Some(env_root) = env_root_override()? {
            env_root
        } else if let Some(file_root) = file.root_dir.as_deref().filter(|s| !s.trim().is_empty()) {
            expand_tilde(file_root)?
        } else {
            default_state_root()?
        };

        let browser = BrowserConfig {
            mode,
            system_binary_path: opt_path(file.browser.system_binary_path.as_deref())?,
            bundled_build: file.browser.bundled_build,
            user_data_dir: opt_path(file.browser.user_data_dir.as_deref())?,
            extra_args: file.browser.extra_args,
            max_page_chars: file.browser.max_page_chars,
        };

        Ok(Self {
            root_dir,
            config_file,
            browser,
        })
    }

    /// Directory holding managed Chromium installs.
    pub fn chromium_dir(&self) -> PathBuf {
        self.root_dir.join("browser/chromium")
    }

    /// Directory for a named browser profile.
    pub fn profile_dir(&self, name: &str) -> PathBuf {
        self.root_dir.join("browser/profiles").join(name)
    }

    /// The default browser profile directory (honours `browser.user_data_dir`).
    pub fn default_profile_dir(&self) -> PathBuf {
        self.browser
            .user_data_dir
            .clone()
            .unwrap_or_else(|| self.profile_dir("default"))
    }

    /// Directory holding Weston RDP display state.
    pub fn display_dir(&self) -> PathBuf {
        self.root_dir.join("display")
    }

    /// Directory holding browse session state.
    pub fn browse_dir(&self) -> PathBuf {
        self.root_dir.join("browse")
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct FileConfig {
    root_dir: Option<String>,
    browser: BrowserFileConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
struct BrowserFileConfig {
    mode: String,
    system_binary_path: Option<String>,
    bundled_build: u64,
    user_data_dir: Option<String>,
    extra_args: Vec<String>,
    max_page_chars: u32,
}

impl Default for BrowserFileConfig {
    fn default() -> Self {
        let defaults = BrowserConfig::default();
        Self {
            mode: defaults.mode.as_str().to_string(),
            system_binary_path: None,
            bundled_build: defaults.bundled_build,
            user_data_dir: None,
            extra_args: Vec::new(),
            max_page_chars: defaults.max_page_chars,
        }
    }
}

fn parse_config_file(path: &Path) -> Result<FileConfig, String> {
    let text = fs::read_to_string(path)
        .map_err(|e| format!("failed to read config file {}: {e}", path.display()))?;
    toml::from_str(&text).map_err(|e| format!("config parse error in {}: {e}", path.display()))
}

fn opt_path(value: Option<&str>) -> Result<Option<PathBuf>, String> {
    match value {
        Some(v) if !v.trim().is_empty() => Ok(Some(expand_tilde(v)?)),
        _ => Ok(None),
    }
}

fn env_root_override() -> Result<Option<PathBuf>, String> {
    match std::env::var("CARAVELA_ROOT") {
        Ok(v) if !v.trim().is_empty() => Ok(Some(expand_tilde(&v)?)),
        _ => Ok(None),
    }
}

/// `$XDG_STATE_HOME/caravela`, falling back to `~/.local/state/caravela`.
pub fn default_state_root() -> Result<PathBuf, String> {
    Ok(xdg_dir("XDG_STATE_HOME", ".local/state")?.join("caravela"))
}

/// `$XDG_CONFIG_HOME/caravela/config.toml`, falling back to
/// `~/.config/caravela/config.toml`.
pub fn default_config_file() -> Result<PathBuf, String> {
    Ok(xdg_dir("XDG_CONFIG_HOME", ".config")?
        .join("caravela")
        .join("config.toml"))
}

fn xdg_dir(env_var: &str, home_fallback: &str) -> Result<PathBuf, String> {
    match std::env::var(env_var) {
        Ok(v) if !v.trim().is_empty() => Ok(PathBuf::from(v)),
        _ => Ok(home_dir()?.join(home_fallback)),
    }
}

fn expand_tilde(input: &str) -> Result<PathBuf, String> {
    if input == "~" {
        return home_dir();
    }
    if let Some(rest) = input.strip_prefix("~/") {
        return Ok(home_dir()?.join(rest));
    }
    Ok(PathBuf::from(input))
}

fn home_dir() -> Result<PathBuf, String> {
    let home =
        std::env::var("HOME").map_err(|_| "HOME environment variable is not set".to_string())?;
    if home.trim().is_empty() {
        return Err("HOME environment variable is empty".to_string());
    }
    Ok(PathBuf::from(home))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_mode_parses_and_rejects() {
        assert_eq!(BrowserMode::parse("system").unwrap(), BrowserMode::System);
        assert_eq!(BrowserMode::parse("bundled").unwrap(), BrowserMode::Bundled);
        assert!(BrowserMode::parse("nope").is_err());
    }

    #[test]
    fn defaults_are_system_mode() {
        let config = CaravelaConfig::with_root("/tmp/caravela-test");
        assert_eq!(config.browser.mode, BrowserMode::System);
        assert_eq!(config.root_dir, PathBuf::from("/tmp/caravela-test"));
        assert_eq!(
            config.chromium_dir(),
            PathBuf::from("/tmp/caravela-test/browser/chromium")
        );
        assert_eq!(
            config.default_profile_dir(),
            PathBuf::from("/tmp/caravela-test/browser/profiles/default")
        );
    }

    #[test]
    fn file_config_parses_browser_section() {
        let file: FileConfig = toml::from_str(
            "root_dir = \"~/somewhere\"\n\
             [browser]\nmode = \"bundled\"\nbundled_build = 1418433\nmax_page_chars = 5000\n",
        )
        .expect("config should parse");
        assert_eq!(file.root_dir.as_deref(), Some("~/somewhere"));
        assert_eq!(file.browser.mode, "bundled");
        assert_eq!(file.browser.bundled_build, 1418433);
        assert_eq!(file.browser.max_page_chars, 5000);
    }

    #[test]
    fn root_override_wins() {
        let resolved = CaravelaConfig::from_file(
            PathBuf::from("/tmp/c.toml"),
            FileConfig {
                root_dir: Some("/from/file".to_string()),
                ..FileConfig::default()
            },
            Some(PathBuf::from("/from/flag")),
        )
        .expect("should resolve");
        assert_eq!(resolved.root_dir, PathBuf::from("/from/flag"));
    }

    #[test]
    fn file_root_used_without_override() {
        // Guard against CARAVELA_ROOT leaking in from the environment.
        // SAFETY: single-threaded test, no other threads read the env here.
        unsafe {
            std::env::remove_var("CARAVELA_ROOT");
        }
        let resolved = CaravelaConfig::from_file(
            PathBuf::from("/tmp/c.toml"),
            FileConfig {
                root_dir: Some("/from/file".to_string()),
                ..FileConfig::default()
            },
            None,
        )
        .expect("should resolve");
        assert_eq!(resolved.root_dir, PathBuf::from("/from/file"));
    }

    #[test]
    fn xdg_state_home_is_respected() {
        // SAFETY: single-threaded test.
        unsafe {
            std::env::set_var("XDG_STATE_HOME", "/xdg/state");
        }
        let root = default_state_root().expect("should resolve");
        assert_eq!(root, PathBuf::from("/xdg/state/caravela"));
        unsafe {
            std::env::remove_var("XDG_STATE_HOME");
        }
    }
}
