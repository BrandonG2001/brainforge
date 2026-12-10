//! App-wide settings stored in the platform config folder: theme, zoom, recent vaults.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

use crate::app::APP_NAME;
use crate::theme::ThemeChoice;

/// Most vaults kept in the recent list.
const MAX_RECENT_VAULTS: usize = 10;

/// Settings that belong to the app rather than to a vault.
///
/// `#[serde(default)]` fills fields missing from an older file with their defaults,
/// so the file format can grow without breaking.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    theme: ThemeChoice,
    zoom: f32,
    recent_vaults: Vec<PathBuf>,
    reopen_last_vault: bool,
    /// Hotkeys changed from the defaults: command id to shortcut texts.
    hotkeys: BTreeMap<String, Vec<String>>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            theme: ThemeChoice::default(),
            zoom: 1.0,
            recent_vaults: Vec::new(),
            reopen_last_vault: true,
            hotkeys: BTreeMap::new(),
        }
    }
}

impl AppConfig {
    /// Read settings, or the defaults if the file does not exist yet.
    ///
    /// # Arguments
    ///
    /// * `path` - Settings file
    ///
    /// # Errors
    ///
    /// Returns an error if the file exists but cannot be read or parsed.
    pub fn load(path: &Path) -> Result<Self> {
        match fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text)
                .with_context(|| format!("invalid settings file {}", path.display())),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => {
                Err(error).with_context(|| format!("cannot read settings {}", path.display()))
            }
        }
    }

    /// Write settings, creating the folder if needed.
    ///
    /// # Arguments
    ///
    /// * `path` - Settings file
    ///
    /// # Errors
    ///
    /// Returns an error if the folder or file cannot be written.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder)
                .with_context(|| format!("cannot create {}", folder.display()))?;
        }
        let text = toml::to_string_pretty(self).context("settings cannot be serialized")?;
        fs::write(path, text).with_context(|| format!("cannot write {}", path.display()))
    }

    /// Current theme.
    pub fn theme(&self) -> ThemeChoice {
        self.theme
    }

    /// Change the theme.
    pub fn set_theme(&mut self, theme: ThemeChoice) {
        self.theme = theme;
    }

    /// UI zoom factor (1.0 = 100 %).
    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    /// Change the UI zoom factor.
    pub fn set_zoom(&mut self, zoom: f32) {
        self.zoom = zoom;
    }

    /// Hotkeys changed from the defaults (see [`crate::commands::Hotkeys::overrides`]).
    pub fn hotkeys(&self) -> &BTreeMap<String, Vec<String>> {
        &self.hotkeys
    }

    /// Replace the changed hotkeys.
    pub fn set_hotkeys(&mut self, hotkeys: BTreeMap<String, Vec<String>>) {
        self.hotkeys = hotkeys;
    }

    /// Recently opened vaults, most recent first.
    pub fn recent_vaults(&self) -> &[PathBuf] {
        &self.recent_vaults
    }

    /// The vault to open at startup, if reopening is enabled.
    pub fn startup_vault(&self) -> Option<&Path> {
        self.reopen_last_vault
            .then(|| self.recent_vaults.first().map(PathBuf::as_path))
            .flatten()
    }

    /// Move `vault` to the front of the recent list (adding it if new).
    ///
    /// # Arguments
    ///
    /// * `vault` - Folder of the vault just opened
    pub fn remember_vault(&mut self, vault: PathBuf) {
        self.recent_vaults.retain(|known| *known != vault);
        self.recent_vaults.insert(0, vault);
        self.recent_vaults.truncate(MAX_RECENT_VAULTS);
    }

    /// Remove `vault` from the recent list.
    ///
    /// # Arguments
    ///
    /// * `vault` - Folder to forget
    pub fn forget_vault(&mut self, vault: &Path) {
        self.recent_vaults.retain(|known| known != vault);
    }

    /// True if the last vault opens automatically at startup.
    pub fn reopen_last_vault(&self) -> bool {
        self.reopen_last_vault
    }

    /// Choose whether the last vault opens automatically at startup.
    pub fn set_reopen_last_vault(&mut self, reopen: bool) {
        self.reopen_last_vault = reopen;
    }
}

/// Platform location of the settings file, e.g.
/// `%APPDATA%\BrainForge\config\settings.toml` or `~/.config/brainforge/settings.toml`.
///
/// # Errors
///
/// Returns an error if the home folder cannot be determined.
pub fn default_config_path() -> Result<PathBuf> {
    ProjectDirs::from("", "", APP_NAME)
        .map(|dirs| dirs.config_dir().join("settings.toml"))
        .context("could not determine the user's home directory")
}

/// Platform folder for per-vault metadata caches (kept out of vaults so sync tools do
/// not copy them).
///
/// # Errors
///
/// Returns an error if the home folder cannot be determined.
pub fn default_cache_dir() -> Result<PathBuf> {
    ProjectDirs::from("", "", APP_NAME)
        .map(|dirs| dirs.cache_dir().join("vaults"))
        .context("could not determine the user's home directory")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_gives_defaults_and_save_round_trips() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("nested").join("settings.toml");
        let mut config = AppConfig::load(&path).unwrap();
        assert_eq!(config, AppConfig::default());

        config.set_theme(ThemeChoice::Gray);
        config.set_zoom(1.25);
        config.remember_vault(PathBuf::from("/vaults/a"));
        config.save(&path).unwrap();

        assert_eq!(AppConfig::load(&path).unwrap(), config);
    }

    #[test]
    fn recent_vaults_are_unique_most_recent_first_and_capped() {
        let mut config = AppConfig::default();

        for index in 0..12 {
            config.remember_vault(PathBuf::from(format!("v{index}")));
        }
        config.remember_vault(PathBuf::from("v5"));
        config.forget_vault(Path::new("v11"));

        assert_eq!(config.recent_vaults().len(), MAX_RECENT_VAULTS - 1);
        assert_eq!(config.recent_vaults()[0], PathBuf::from("v5"));
        assert_eq!(config.startup_vault(), Some(Path::new("v5")));
        config.set_reopen_last_vault(false);
        assert_eq!(config.startup_vault(), None);
    }

    #[test]
    fn unknown_and_missing_fields_are_tolerated() {
        let config: AppConfig = toml::from_str("theme = \"dark_blue\"\nfuture = 1\n").unwrap();

        assert_eq!(config.theme(), ThemeChoice::DarkBlue);
        assert_eq!(config.zoom(), 1.0);
    }
}
