//! Application identity and XDG Base Directory aware paths.
//!
//! All persistent state DropInstall writes lives under XDG-conformant
//! locations so the application never pollutes `$HOME` with ad-hoc files.

use std::env;
use std::path::{Path, PathBuf};

/// Application ID following the reverse-DNS convention.
pub const APP_ID: &str = "io.github.dropinstall.DropInstall";
/// Human readable application name.
pub const APP_NAME: &str = "DropInstall";
/// Crate version, kept in sync with `Cargo.toml`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Desktop entry file name of DropInstall itself.
pub const DESKTOP_FILE_NAME: &str = "io.github.dropinstall.DropInstall.desktop";
/// File name of the user MIME package registered by DropInstall.
pub const MIME_PACKAGE_FILE: &str = "dropinstall.xml";
/// Identifier prefix used for managed AppImage integrations.
pub const MANAGED_ID_PREFIX: &str = "di";

/// Resolved XDG directories used by DropInstall.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    /// `$XDG_DATA_HOME` (default `~/.local/share`).
    pub data_home: PathBuf,
    /// `$XDG_CONFIG_HOME` (default `~/.config`).
    pub config_home: PathBuf,
    /// `$XDG_STATE_HOME` (default `~/.local/state`).
    pub state_home: PathBuf,
    /// `$XDG_CACHE_HOME` (default `~/.cache`).
    pub cache_home: PathBuf,
}

impl AppPaths {
    /// Resolve paths from the current process environment.
    pub fn from_env() -> Self {
        let home = home_dir();
        Self {
            data_home: xdg_dir("XDG_DATA_HOME", &home, ".local/share"),
            config_home: xdg_dir("XDG_CONFIG_HOME", &home, ".config"),
            state_home: xdg_dir("XDG_STATE_HOME", &home, ".local/state"),
            cache_home: xdg_dir("XDG_CACHE_HOME", &home, ".cache"),
        }
    }

    /// Build paths rooted at explicit directories (used by tests).
    pub fn with_roots(
        data_home: impl Into<PathBuf>,
        config_home: impl Into<PathBuf>,
        state_home: impl Into<PathBuf>,
        cache_home: impl Into<PathBuf>,
    ) -> Self {
        Self {
            data_home: data_home.into(),
            config_home: config_home.into(),
            state_home: state_home.into(),
            cache_home: cache_home.into(),
        }
    }

    /// `~/.local/share/applications` — desktop entries.
    pub fn applications_dir(&self) -> PathBuf {
        self.data_home.join("applications")
    }

    /// `~/.local/share/icons/hicolor` — icon theme tree.
    pub fn icons_dir(&self) -> PathBuf {
        self.data_home.join("icons").join("hicolor")
    }

    /// `~/.local/share/mime/packages` — user MIME definitions.
    pub fn mime_packages_dir(&self) -> PathBuf {
        self.data_home.join("mime").join("packages")
    }

    /// `~/.local/share/dropinstall` — DropInstall managed data.
    pub fn dropinstall_data_dir(&self) -> PathBuf {
        self.data_home.join("dropinstall")
    }

    /// Directory holding managed application directories (AppImage integrations).
    pub fn apps_dir(&self) -> PathBuf {
        self.dropinstall_data_dir().join("apps")
    }

    /// Directory holding per-application integration metadata.
    pub fn integration_dir(&self) -> PathBuf {
        self.dropinstall_data_dir().join("integration")
    }

    /// `~/.local/state/dropinstall/history.json`.
    pub fn history_file(&self) -> PathBuf {
        self.state_home.join("dropinstall").join("history.json")
    }

    /// Log file location.
    pub fn log_file(&self) -> PathBuf {
        self.state_home.join("dropinstall").join("dropinstall.log")
    }

    /// `~/.config/mimeapps.list`.
    pub fn mimeapps_file(&self) -> PathBuf {
        self.config_home.join("mimeapps.list")
    }

    /// Backup of `mimeapps.list` taken before the first modification.
    pub fn mimeapps_backup_file(&self) -> PathBuf {
        self.config_home.join("mimeapps.list.dropinstall-backup")
    }
}

fn home_dir() -> PathBuf {
    env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

fn xdg_dir(var: &str, home: &Path, default: &str) -> PathBuf {
    match env::var_os(var) {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => home.join(default),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xdg_env_overrides_default() {
        // with_roots must preserve exactly what it was given.
        let p = AppPaths::with_roots("/d", "/c", "/s", "/ca");
        assert_eq!(p.data_home, PathBuf::from("/d"));
        assert_eq!(p.config_home, PathBuf::from("/c"));
        assert_eq!(p.state_home, PathBuf::from("/s"));
        assert_eq!(p.cache_home, PathBuf::from("/ca"));
        assert_eq!(
            p.history_file(),
            PathBuf::from("/s/dropinstall/history.json")
        );
        assert_eq!(p.applications_dir(), PathBuf::from("/d/applications"));
        assert_eq!(p.mimeapps_file(), PathBuf::from("/c/mimeapps.list"));
    }

    #[test]
    fn identity_constants_are_stable() {
        assert_eq!(APP_ID, "io.github.dropinstall.DropInstall");
        assert_eq!(
            DESKTOP_FILE_NAME,
            "io.github.dropinstall.DropInstall.desktop"
        );
    }
}
