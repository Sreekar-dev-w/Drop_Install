//! Installation history.
//!
//! Every completed operation is recorded honestly — successes, failures and
//! cancellations alike — so the History screen reflects what actually
//! happened, not what was attempted.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config::AppPaths;
use crate::package::PackageFormat;
use crate::utils::filesystem::{FsError, atomic_write};
use crate::utils::time;

/// Hard cap on stored entries; the oldest are dropped first.
pub const HISTORY_LIMIT: usize = 500;

#[derive(Debug, Error)]
pub enum HistoryError {
    #[error(transparent)]
    Fs(#[from] FsError),
    #[error("could not serialize history: {0}")]
    Serialize(String),
    #[error("could not read history from {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// What happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    /// Package installed through a package manager.
    Installed,
    /// AppImage integrated for the current user.
    Integrated,
    /// Integration removed.
    Uninstalled,
    /// Operation failed (detail carries the reason).
    Failed,
    /// Operation cancelled by the user.
    Cancelled,
}

impl Action {
    /// Short label for the UI.
    pub fn label(self) -> &'static str {
        match self {
            Action::Installed => "Installed",
            Action::Integrated => "Integrated",
            Action::Uninstalled => "Removed",
            Action::Failed => "Failed",
            Action::Cancelled => "Cancelled",
        }
    }
}

/// One history record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    /// Unix timestamp (seconds).
    pub timestamp: i64,
    pub action: Action,
    pub package_name: String,
    pub file_name: String,
    /// Where the package file was when the operation ran (may be gone now).
    #[serde(default)]
    pub path: Option<PathBuf>,
    pub format: PackageFormat,
    pub size: u64,
    /// Installation method used ("APT", "DNF", "AppImage integration", …).
    pub method: String,
    /// Human-readable outcome detail (summary or error).
    pub detail: String,
}

impl HistoryEntry {
    /// Localised-ish timestamp for display.
    pub fn when(&self) -> String {
        time::format_local(self.timestamp)
    }
}

/// JSON file-backed history store.
#[derive(Debug, Clone)]
pub struct HistoryStore {
    path: PathBuf,
    entries: Vec<HistoryEntry>,
}

impl HistoryStore {
    /// Load the store from `paths`, starting empty when absent.
    pub fn load(paths: &AppPaths) -> Self {
        Self::open(&paths.history_file())
    }

    /// Load from an explicit file path (used by tests).
    pub fn open(path: &Path) -> Self {
        let entries = match fs::read_to_string(path) {
            Ok(text) => match serde_json::from_str::<Vec<HistoryEntry>>(&text) {
                Ok(entries) => entries,
                Err(e) => {
                    tracing::warn!(
                        "history file {} is corrupt ({e}); starting fresh",
                        path.display()
                    );
                    Vec::new()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => {
                tracing::warn!("could not read history {}: {e}", path.display());
                Vec::new()
            }
        };
        Self {
            path: path.to_path_buf(),
            entries,
        }
    }

    /// Append an entry, enforcing the size cap, and persist.
    pub fn record(&mut self, entry: HistoryEntry) -> Result<(), HistoryError> {
        self.entries.push(entry);
        if self.entries.len() > HISTORY_LIMIT {
            let excess = self.entries.len() - HISTORY_LIMIT;
            self.entries.drain(0..excess);
        }
        self.persist()
    }

    /// All entries, newest first.
    pub fn entries(&self) -> &[HistoryEntry] {
        &self.entries
    }

    /// Entries in chronological display order (newest first).
    pub fn newest_first(&self) -> Vec<&HistoryEntry> {
        self.entries.iter().rev().collect()
    }

    /// Remove every entry.
    pub fn clear(&mut self) -> Result<(), HistoryError> {
        self.entries.clear();
        self.persist()
    }

    /// Persist the current entries.
    pub fn persist(&self) -> Result<(), HistoryError> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|source| HistoryError::Read {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let json = serde_json::to_string_pretty(&self.entries)
            .map_err(|e| HistoryError::Serialize(e.to_string()))?;
        atomic_write(&self.path, json.as_bytes())?;
        Ok(())
    }
}

/// Convenience constructor for an entry stamped with the current time.
#[allow(clippy::too_many_arguments)]
pub fn entry(
    action: Action,
    package_name: impl Into<String>,
    file_name: impl Into<String>,
    path: Option<PathBuf>,
    format: PackageFormat,
    size: u64,
    method: impl Into<String>,
    detail: impl Into<String>,
) -> HistoryEntry {
    HistoryEntry {
        timestamp: time::now_unix(),
        action,
        package_name: package_name.into(),
        file_name: file_name.into(),
        path,
        format,
        size,
        method: method.into(),
        detail: detail.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn sample(format: PackageFormat, name: &str) -> HistoryEntry {
        entry(
            Action::Installed,
            name,
            format!("{name}.deb"),
            Some(PathBuf::from(format!("/tmp/{name}.deb"))),
            format,
            1024,
            "APT",
            "Completed successfully",
        )
    }

    #[test]
    fn round_trip_persists_entries() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("history.json");
        let mut store = HistoryStore::open(&path);
        store.record(sample(PackageFormat::Deb, "hello")).unwrap();
        store.record(sample(PackageFormat::Rpm, "world")).unwrap();

        let reloaded = HistoryStore::open(&path);
        assert_eq!(reloaded.entries().len(), 2);
        assert_eq!(reloaded.entries()[0].package_name, "hello");
        assert_eq!(reloaded.entries()[1].package_name, "world");
    }

    #[test]
    fn newest_first_ordering() {
        let dir = tempdir().unwrap();
        let mut store = HistoryStore::open(&dir.path().join("h.json"));
        store.record(sample(PackageFormat::Deb, "first")).unwrap();
        store.record(sample(PackageFormat::Deb, "second")).unwrap();
        let ordered = store.newest_first();
        assert_eq!(ordered[0].package_name, "second");
        assert_eq!(ordered[1].package_name, "first");
    }

    #[test]
    fn missing_file_starts_empty() {
        let dir = tempdir().unwrap();
        let store = HistoryStore::open(&dir.path().join("nope.json"));
        assert!(store.entries().is_empty());
    }

    #[test]
    fn corrupt_file_starts_empty_without_panic() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("h.json");
        std::fs::write(&path, "{ definitely not json").unwrap();
        let store = HistoryStore::open(&path);
        assert!(store.entries().is_empty());
        // And the store is usable afterwards.
        let mut store = store;
        store.record(sample(PackageFormat::Arch, "ok")).unwrap();
        assert_eq!(HistoryStore::open(&path).entries().len(), 1);
    }

    #[test]
    fn history_is_capped_oldest_dropped() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("h.json");
        let mut store = HistoryStore::open(&path);
        for i in 0..(HISTORY_LIMIT + 10) {
            store
                .record(sample(PackageFormat::Deb, &format!("pkg{i}")))
                .unwrap();
        }
        assert_eq!(store.entries().len(), HISTORY_LIMIT);
        // Oldest gone, newest kept.
        assert_eq!(store.entries()[0].package_name, "pkg10");
        assert_eq!(
            store.entries().last().unwrap().package_name,
            format!("pkg{}", HISTORY_LIMIT + 9)
        );
        assert_eq!(HistoryStore::open(&path).entries().len(), HISTORY_LIMIT);
    }

    #[test]
    fn clear_empties_store_and_file() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("h.json");
        let mut store = HistoryStore::open(&path);
        store.record(sample(PackageFormat::Deb, "x")).unwrap();
        store.clear().unwrap();
        assert!(store.entries().is_empty());
        assert!(HistoryStore::open(&path).entries().is_empty());
    }

    #[test]
    fn every_action_round_trips() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("h.json");
        let mut store = HistoryStore::open(&path);
        for action in [
            Action::Installed,
            Action::Integrated,
            Action::Uninstalled,
            Action::Failed,
            Action::Cancelled,
        ] {
            let mut e = sample(PackageFormat::AppImage, "app");
            e.action = action;
            store.record(e).unwrap();
        }
        let reloaded = HistoryStore::open(&path);
        assert_eq!(reloaded.entries().len(), 5);
        assert_eq!(reloaded.entries()[4].action, Action::Cancelled);
        assert_eq!(Action::Failed.label(), "Failed");
        assert!(!reloaded.entries()[0].when().is_empty());
    }

    #[test]
    fn store_loads_via_app_paths() {
        let dir = tempdir().unwrap();
        let paths = AppPaths::with_roots(
            dir.path().join("data"),
            dir.path().join("config"),
            dir.path().join("state"),
            dir.path().join("cache"),
        );
        let mut store = HistoryStore::load(&paths);
        store
            .record(sample(PackageFormat::Deb, "via-paths"))
            .unwrap();
        let again = HistoryStore::load(&paths);
        assert_eq!(again.entries()[0].package_name, "via-paths");
        assert!(paths.history_file().exists());
    }
}
