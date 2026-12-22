//! User settings.
//!
//! Settings are stored as JSON under `$XDG_CONFIG_HOME/dropinstall/`.
//! Unknown keys from newer versions are ignored; missing keys fall back to
//! safe defaults, so the file survives upgrades in both directions.

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config::AppPaths;
use crate::storage::appearance::{Accent, Palette};

pub const DEFAULT_WIDTH: i32 = 460;
pub const DEFAULT_HEIGHT: i32 = 530;
pub const MIN_WIDTH: i32 = 380;
pub const MIN_HEIGHT: i32 = 440;
const CURRENT_SCHEMA: u32 = 1;
use crate::utils::filesystem::{FsError, atomic_write};

#[derive(Debug, Error)]
pub enum SettingsError {
    #[error(transparent)]
    Fs(#[from] FsError),
    #[error("could not serialize settings: {0}")]
    Serialize(String),
    #[error("settings were written by a newer version of DropInstall; file left unchanged")]
    NewerSchema,
}

/// Theme preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    /// Follow the desktop's preference.
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeMode {
    pub fn label(self) -> &'static str {
        match self {
            ThemeMode::System => "System",
            ThemeMode::Light => "Light",
            ThemeMode::Dark => "Dark",
        }
    }
}

/// Deserialize [`ThemeMode`], falling back to the default on any value that
/// is not one of `system`, `light` or `dark`.
fn theme_or_default<'de, D>(deserializer: D) -> Result<ThemeMode, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(ThemeMode::deserialize(deserializer).unwrap_or_default())
}

/// Only these opacity presets are presented by the GUI.
pub const GLASS_OPACITIES: [u8; 3] = [58, 78, 92];

pub fn glass_preset(opacity: i64) -> u8 {
    let opacity = opacity.clamp(58, 92) as u8;
    GLASS_OPACITIES
        .into_iter()
        .min_by_key(|preset| preset.abs_diff(opacity))
        .unwrap_or(78)
}

fn deserialize_glass_opacity<'de, D: serde::Deserializer<'de>>(input: D) -> Result<u8, D::Error> {
    let value = serde_json::Value::deserialize(input)?;
    let raw = value.as_i64().or_else(|| {
        value
            .as_u64()
            .map(|value| i64::try_from(value).unwrap_or(i64::MAX))
    });
    Ok(glass_preset(raw.unwrap_or(78)))
}

/// All persisted preferences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Version of the JSON format; set by the storage layer when saving.
    pub schema_version: u32,
    pub palette: Palette,
    pub accent: Accent,
    pub animations: bool,
    pub reduced_motion: bool,
    pub compact: bool,
    /// Liquid Glass window opacity in percent (58, 78, or 92).
    #[serde(deserialize_with = "deserialize_glass_opacity")]
    pub glass_opacity: u8,
    pub remember_dimensions: bool,
    pub window_width: i32,
    pub window_height: i32,
    pub minimize_after_install: bool,
    pub close_window_after_install: bool,
    pub notifications: bool,
    pub notify_success: bool,
    pub notify_failure: bool,
    pub confirm_all_installs: bool,
    pub appimage_launcher: bool,
    pub appimage_icon: bool,
    pub appimage_refresh: bool,
    /// Optional parent directory for new managed AppImages.
    pub appimage_directory: Option<PathBuf>,
    /// Appearance.
    ///
    /// An unrecognised value in the file (hand-edited, or written by a
    /// newer version) falls back to [`ThemeMode::System`] instead of
    /// discarding every other preference.
    #[serde(deserialize_with = "theme_or_default")]
    pub theme: ThemeMode,
    /// Offer to register DropInstall as the default handler for the four
    /// package formats (never applied without user confirmation).
    pub offer_mime_registration: bool,
    /// Ask for explicit confirmation before every privileged operation.
    pub confirm_privileged: bool,
    /// Record completed operations in History.
    pub keep_history: bool,
    /// Maximum number of history entries kept on disk.
    pub history_limit: usize,
    /// Close the package view after a successful installation.
    pub close_after_install: bool,
    /// Whether DropInstall's own desktop entry is kept in the user's XDG
    /// applications directory so the four formats can be opened with it.
    ///
    /// Defaults to `true` (double-click and "Open With" work out of the
    /// box); the "Unregister" button in Settings clears it so the entry is
    /// not silently re-installed on the next start. Never written by
    /// anything other than an explicit user action.
    #[serde(default = "enabled_by_default")]
    pub handlers_registered: bool,
}

/// [`Settings::handlers_registered`] when the key is absent from an older
/// settings file.
fn enabled_by_default() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_SCHEMA,
            palette: Palette::default(),
            accent: Accent::default(),
            animations: true,
            reduced_motion: false,
            compact: true,
            glass_opacity: 78,
            remember_dimensions: true,
            window_width: DEFAULT_WIDTH,
            window_height: DEFAULT_HEIGHT,
            minimize_after_install: false,
            close_window_after_install: false,
            notifications: false,
            notify_success: true,
            notify_failure: true,
            confirm_all_installs: false,
            appimage_launcher: true,
            appimage_icon: true,
            appimage_refresh: true,
            appimage_directory: None,
            theme: ThemeMode::System,
            offer_mime_registration: true,
            confirm_privileged: true,
            keep_history: true,
            history_limit: 500,
            close_after_install: false,
            handlers_registered: true,
        }
    }
}

impl Settings {
    pub fn file_name() -> &'static str {
        "settings.json"
    }

    /// Path of the settings file for these XDG roots.
    pub fn path_for(paths: &AppPaths) -> PathBuf {
        paths
            .config_home
            .join("dropinstall")
            .join(Self::file_name())
    }

    /// Load settings, returning defaults when absent or unreadable.
    pub fn load(paths: &AppPaths) -> Self {
        Self::read(&Self::path_for(paths))
    }

    /// Read from an explicit path (used by tests).
    pub fn read(path: &std::path::Path) -> Self {
        match fs::read_to_string(path) {
            Ok(text) => match serde_json::from_str::<Settings>(&text) {
                Ok(settings) => settings.sanitised(),
                Err(e) => {
                    tracing::warn!(
                        "settings file {} is invalid ({e}); using defaults",
                        path.display()
                    );
                    Self::default()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => {
                tracing::warn!("could not read settings {}: {e}", path.display());
                Self::default()
            }
        }
    }

    /// Persist to the standard location.
    pub fn save(&self, paths: &AppPaths) -> Result<(), SettingsError> {
        self.write(&Self::path_for(paths))
    }

    /// Write to an explicit path (used by tests).
    pub fn write(&self, path: &std::path::Path) -> Result<(), SettingsError> {
        // An older binary must not erase preferences owned by a newer one.
        if fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .and_then(|value| value["schema_version"].as_u64())
            .is_some_and(|version| version > u64::from(CURRENT_SCHEMA))
        {
            return Err(SettingsError::NewerSchema);
        }
        let validated = self.clone().sanitised();
        let json = serde_json::to_string_pretty(&validated)
            .map_err(|e| SettingsError::Serialize(e.to_string()))?;
        atomic_write(path, json.as_bytes())?;
        Ok(())
    }

    pub fn window_size(&self) -> (i32, i32) {
        if self.remember_dimensions {
            (self.window_width, self.window_height)
        } else {
            (DEFAULT_WIDTH, DEFAULT_HEIGHT)
        }
    }

    pub fn motion_enabled(&self, toolkit_animations: bool) -> bool {
        self.animations && !self.reduced_motion && toolkit_animations
    }

    /// Restore defaults without changing an explicit desktop registration decision.
    pub fn reset_preferences(&mut self) {
        *self = Self {
            handlers_registered: self.handlers_registered,
            ..Self::default()
        };
    }

    /// Clamp values that could cause harm if edited by hand.
    fn sanitised(mut self) -> Self {
        self.schema_version = CURRENT_SCHEMA;
        self.glass_opacity = glass_preset(i64::from(self.glass_opacity));
        if self
            .appimage_directory
            .as_ref()
            .is_some_and(|path| !path.is_absolute())
        {
            self.appimage_directory = None;
        }
        self.window_width = self.window_width.clamp(MIN_WIDTH, 4096);
        self.window_height = self.window_height.clamp(MIN_HEIGHT, 4096);
        self.history_limit = self.history_limit.clamp(10, 10_000);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn legacy_settings_migrate_on_explicit_save_only() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let legacy = r#"{"theme":"dark","close_after_install":true,"handlers_registered":false}"#;
        fs::write(&path, legacy).unwrap();
        let settings = Settings::read(&path);
        assert_eq!(settings.theme, ThemeMode::Dark);
        assert!(settings.close_after_install);
        assert!(!settings.close_window_after_install);
        assert!(!settings.handlers_registered);
        assert_eq!(fs::read_to_string(&path).unwrap(), legacy);
        settings.write(&path).unwrap();
        let written: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(written["schema_version"], CURRENT_SCHEMA);
        assert_eq!(Settings::read(&path), settings);
    }

    #[test]
    fn future_schema_is_not_overwritten() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let future = r#"{"schema_version":314,"future_preference":true}"#;
        fs::write(&path, future).unwrap();
        assert!(matches!(
            Settings::default().write(&path),
            Err(SettingsError::NewerSchema)
        ));
        assert_eq!(fs::read_to_string(&path).unwrap(), future);
    }

    #[test]
    fn window_preferences_round_trip_and_reset_without_reregistering() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut settings = Settings {
            window_width: 525,
            window_height: 620,
            handlers_registered: false,
            ..Settings::default()
        };
        settings.write(&path).unwrap();
        assert_eq!(Settings::read(&path).window_size(), (525, 620));
        settings.remember_dimensions = false;
        assert_eq!(settings.window_size(), (DEFAULT_WIDTH, DEFAULT_HEIGHT));
        settings.reset_preferences();
        assert_eq!(settings.window_size(), (DEFAULT_WIDTH, DEFAULT_HEIGHT));
        assert!(!settings.handlers_registered);
        assert!(settings.confirm_privileged);
    }

    #[test]
    fn either_accessibility_preference_disables_motion() {
        let mut settings = Settings::default();
        assert!(settings.motion_enabled(true));
        assert!(!settings.motion_enabled(false));
        settings.reduced_motion = true;
        assert!(!settings.motion_enabled(true));
        settings.reduced_motion = false;
        settings.animations = false;
        assert!(!settings.motion_enabled(true));
    }

    #[test]
    fn glass_opacity_clamps_and_round_trips_without_resetting_other_settings() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.json");
        assert_eq!(Settings::read(&path).glass_opacity, 78);
        for (literal, expected) in [
            ("-15", 58),
            ("77", 78),
            ("1234", 92),
            ("18446744073709551615", 92),
            ("\"invalid\"", 78),
        ] {
            fs::write(
                &path,
                format!(r#"{{"glass_opacity":{literal},"keep_history":false}}"#),
            )
            .unwrap();
            let settings = Settings::read(&path);
            assert_eq!(settings.glass_opacity, expected);
            assert!(!settings.keep_history);
            settings.write(&path).unwrap();
            assert_eq!(Settings::read(&path), settings);
        }
    }

    #[test]
    fn defaults_are_safe() {
        let s = Settings::default();
        assert_eq!(s.theme, ThemeMode::System);
        assert!(s.confirm_privileged, "privileged ops must be confirmed");
        assert!(s.keep_history);
        assert!(s.offer_mime_registration);
    }

    #[test]
    fn round_trip() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let s = Settings {
            theme: ThemeMode::Dark,
            close_after_install: true,
            history_limit: 42,
            ..Settings::default()
        };
        s.write(&path).unwrap();

        let loaded = Settings::read(&path);
        assert_eq!(loaded, s);
        assert_eq!(loaded.theme, ThemeMode::Dark);
    }

    #[test]
    fn missing_file_gives_defaults() {
        let dir = tempdir().unwrap();
        let s = Settings::read(&dir.path().join("absent.json"));
        assert_eq!(s, Settings::default());
    }

    #[test]
    fn corrupt_file_gives_defaults_not_panic() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, "not json at all").unwrap();
        assert_eq!(Settings::read(&path), Settings::default());
    }

    #[test]
    fn unknown_keys_are_ignored() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"theme":"dark","future_feature":true}"#).unwrap();
        let s = Settings::read(&path);
        assert_eq!(s.theme, ThemeMode::Dark);
    }

    #[test]
    fn missing_keys_fall_back_to_defaults() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"theme":"light"}"#).unwrap();
        let s = Settings::read(&path);
        assert_eq!(s.theme, ThemeMode::Light);
        assert!(s.confirm_privileged, "security default must survive");
    }

    #[test]
    fn absurd_history_limit_is_clamped() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"history_limit":999999999}"#).unwrap();
        assert_eq!(Settings::read(&path).history_limit, 10_000);
        std::fs::write(&path, r#"{"history_limit":1}"#).unwrap();
        assert_eq!(Settings::read(&path).history_limit, 10);
    }

    #[test]
    fn theme_labels_and_serde_names() {
        assert_eq!(ThemeMode::System.label(), "System");
        assert_eq!(serde_json::to_string(&ThemeMode::Dark).unwrap(), "\"dark\"");
    }

    #[test]
    fn save_via_app_paths() {
        let dir = tempdir().unwrap();
        let paths = AppPaths::with_roots(
            dir.path().join("data"),
            dir.path().join("config"),
            dir.path().join("state"),
            dir.path().join("cache"),
        );
        let mut s = Settings::load(&paths);
        s.keep_history = false;
        s.save(&paths).unwrap();
        assert!(!Settings::load(&paths).keep_history);
        assert!(Settings::path_for(&paths).exists());
    }
}
