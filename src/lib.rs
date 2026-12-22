//! DropInstall — a native Linux desktop application for safely installing
//! `.deb`, `.rpm`, `.AppImage` and Arch packages.
//!
//! The crate is organised as a library (all application logic) plus a thin
//! binary that wires up logging, CLI arguments and the GTK application.

pub mod arguments;
pub mod config;
pub mod discovery;
pub mod installer;
pub mod integration;
pub mod package;
pub mod registry;
pub mod security;
pub mod storage;
pub mod system;
pub mod ui;
pub mod utils;

#[doc(hidden)]
pub mod test_fixtures;
