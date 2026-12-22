//! Persistent state: installation history and user settings.
//!
//! Everything is stored as human-readable JSON under XDG directories and
//! written atomically. Corrupt files are never fatal: DropInstall reports
//! the problem and falls back to safe defaults rather than losing the app.

pub mod appearance;
pub mod history;
pub mod settings;

pub use history::{Action, HistoryEntry, HistoryStore};
pub use settings::{Settings, ThemeMode};
