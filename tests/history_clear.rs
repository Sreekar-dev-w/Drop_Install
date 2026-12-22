//! "Clear History" regression tests.
//!
//! Reproduces the original defects — the Settings button wiped the record
//! with no confirmation, the Home page kept showing the packages that had
//! just been cleared, and the empty state said "No history yet" — and pins
//! what replaced them: one shared confirmation, an immediate refresh of
//! every view, the specified empty-state wording, a record that stays
//! cleared after a restart, and absolutely nothing else deleted.

use std::path::PathBuf;

use adw::prelude::*;
use dropinstall::config::{APP_ID, AppPaths};
use dropinstall::package::PackageFormat;
use dropinstall::storage::history::Action;
use dropinstall::storage::{HistoryEntry, HistoryStore};
use dropinstall::ui::core::UiCore;
use tempfile::tempdir;

fn roots(dir: &std::path::Path) -> AppPaths {
    AppPaths::with_roots(
        dir.join("data"),
        dir.join("config"),
        dir.join("state"),
        dir.join("cache"),
    )
}

fn entry(package: &str, file: &str, path: PathBuf) -> HistoryEntry {
    HistoryEntry {
        timestamp: 1_700_000_000,
        action: Action::Installed,
        package_name: package.to_string(),
        file_name: file.to_string(),
        path: Some(path),
        format: PackageFormat::Deb,
        size: 4_096,
        method: "APT".to_string(),
        detail: "installed".to_string(),
    }
}

/// gtk-rs panics when GTK is initialized from a second thread, so the one
/// GTK-touching test in this binary owns initialization.
fn gtk_ready() -> bool {
    static READY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *READY.get_or_init(|| adw::init().is_ok())
}

fn find_button(widget: &gtk::Widget, label: &str) -> Option<gtk::Button> {
    if let Ok(button) = widget.clone().downcast::<gtk::Button>()
        && button.label().as_deref() == Some(label)
    {
        return Some(button);
    }
    children(widget)
        .into_iter()
        .find_map(|node| find_button(&node, label))
}

fn find_button_with_tooltip(widget: &gtk::Widget, tooltip: &str) -> Option<gtk::Button> {
    if let Ok(button) = widget.clone().downcast::<gtk::Button>()
        && button.tooltip_text().as_deref() == Some(tooltip)
    {
        return Some(button);
    }
    children(widget)
        .into_iter()
        .find_map(|node| find_button_with_tooltip(&node, tooltip))
}

fn children(widget: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut out = Vec::new();
    let mut child = widget.first_child();
    while let Some(node) = child {
        out.push(node.clone());
        child = node.next_sibling();
    }
    out
}

fn find_status_page(widget: &gtk::Widget) -> Option<adw::StatusPage> {
    if let Ok(status) = widget.clone().downcast::<adw::StatusPage>() {
        return Some(status);
    }
    children(widget)
        .into_iter()
        .find_map(|node| find_status_page(&node))
}

fn dialogs() -> Vec<adw::MessageDialog> {
    gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|widget| widget.downcast::<adw::MessageDialog>().ok())
        .collect()
}

/// The confirmation raised by the interaction that just happened.
///
/// Anything already on screen is filtered out by object identity, so a
/// dialog left over from an earlier Cancel can never be driven by mistake.
fn fresh_dialog(existing: &[adw::MessageDialog]) -> Option<adw::MessageDialog> {
    dialogs()
        .into_iter()
        .find(|dialog| !existing.iter().any(|old| old == dialog))
}

#[test]
fn clearing_only_ever_touches_the_history_file() {
    let root = tempdir().expect("tempdir");
    let paths = roots(root.path());

    // A populated XDG profile: settings, a desktop entry, an icon, an
    // AppImage integration, a MIME package and the history itself.
    let keep: Vec<(PathBuf, Vec<u8>)> = vec![
        (
            paths.config_home.join("dropinstall").join("settings.json"),
            b"{\"theme\":\"dark\"}".to_vec(),
        ),
        (
            paths
                .data_home
                .join("applications")
                .join("io.github.dropinstall.DropInstall.desktop"),
            b"[Desktop Entry]\nType=Application\n".to_vec(),
        ),
        (
            paths
                .data_home
                .join("icons")
                .join("hicolor")
                .join("128x128")
                .join("apps")
                .join("io.github.dropinstall.DropInstall.png"),
            vec![0x89, b'P', b'N', b'G'],
        ),
        (
            paths
                .data_home
                .join("appimage-integration")
                .join("sample.AppImage.desktop"),
            b"[Desktop Entry]\nType=Application\n".to_vec(),
        ),
        (
            paths
                .data_home
                .join("mime")
                .join("packages")
                .join("dropinstall.xml"),
            b"<mime-info/>\n".to_vec(),
        ),
    ];
    for (path, bytes) in &keep {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, bytes).expect("write");
    }

    let history_path = paths.history_file();
    std::fs::create_dir_all(history_path.parent().expect("parent")).expect("mkdir");
    let seeded =
        serde_json::to_string_pretty(&[entry("hello", "hello.deb", root.path().join("hello.deb"))])
            .expect("serialize");
    std::fs::write(&history_path, seeded).expect("seed history");

    let mut store = HistoryStore::load(&paths);
    assert_eq!(store.entries().len(), 1);
    store.clear().expect("clear");

    // The record is gone, in memory and on disk.
    assert!(store.entries().is_empty());
    let reloaded = HistoryStore::load(&paths);
    assert!(
        reloaded.entries().is_empty(),
        "cleared history must stay cleared"
    );
    assert_eq!(
        std::fs::read_to_string(&history_path).expect("read history"),
        "[]"
    );

    // Everything else in the profile is byte-for-byte untouched: clearing
    // history must not uninstall anything or delete integrations, desktop
    // entries, icons or configuration.
    for (path, bytes) in &keep {
        assert_eq!(
            &std::fs::read(path).expect("read kept file"),
            bytes,
            "{} must survive clearing history",
            path.display()
        );
    }
}

#[test]
fn clear_history_confirms_refreshes_and_survives_a_restart() {
    if !gtk_ready() {
        eprintln!("SKIP: no display available, GUI assertions not evaluated");
        return;
    }

    let root = tempdir().expect("tempdir");
    let paths = roots(root.path());

    // Two package files that still exist, so Home lists both.
    let alpha = root.path().join("alpha.deb");
    let beta = root.path().join("beta.AppImage");
    std::fs::write(&alpha, b"alpha").expect("alpha");
    std::fs::write(&beta, b"beta").expect("beta");

    std::fs::create_dir_all(paths.history_file().parent().expect("parent")).expect("mkdir");
    let seeded = serde_json::to_string_pretty(&[
        entry("alpha", "alpha.deb", alpha),
        entry("beta", "beta.AppImage", beta),
    ])
    .expect("serialize");
    std::fs::write(paths.history_file(), seeded).expect("seed history");

    let app = adw::Application::new(Some(APP_ID), gtk::gio::ApplicationFlags::NON_UNIQUE);
    app.register(None::<&gtk::gio::Cancellable>)
        .expect("local application registration");
    let core = UiCore::build_with_paths(&app, paths.clone());
    // No main loop runs here, so transitions must complete synchronously.
    core.nav.set_animate_transitions(false);

    // 1. Home shows both recent packages before anything is cleared.
    let recent = core.recent.borrow().clone().expect("recent state");
    assert_eq!(recent.rows.len(), 2, "Home must list both recent packages");
    // The `visible` property, not `is_visible()`: the latter also requires
    // every ancestor to be mapped, and no main loop runs in this test.
    assert!(
        recent.group.property::<bool>("visible"),
        "Home must show its recent packages"
    );

    // 2. Settings' "Clear…" asks first — it used to wipe silently.
    let settings_page = dropinstall::ui::settings::build(&core);
    let clear_button = find_button(&settings_page.child().expect("settings child"), "Clear…")
        .expect("Settings has a Clear… button");
    let before = dialogs();
    clear_button.emit_clicked();
    assert_eq!(
        core.state.history.borrow().entries().len(),
        2,
        "Settings must confirm before clearing"
    );
    let dialog = fresh_dialog(&before).expect("confirmation dialog must be raised");
    assert_eq!(
        dialog.heading().as_deref(),
        Some("Clear history?"),
        "the confirmation must ask a real question"
    );

    // 3. Cancel keeps everything.
    dialog.response("cancel");
    assert_eq!(
        core.state.history.borrow().entries().len(),
        2,
        "Cancel must leave the record alone"
    );

    // 4. The History page's own control goes through the very same dialog.
    core.show_history();
    let history_page = core
        .nav
        .visible_page()
        .expect("the History page must be showing");
    let trash = find_button_with_tooltip(history_page.upcast_ref::<gtk::Widget>(), "Clear history")
        .expect("the History page offers Clear history");
    let before = dialogs();
    trash.emit_clicked();
    let dialog = fresh_dialog(&before).expect("confirmation dialog must be raised");
    assert_eq!(
        dialog.heading().as_deref(),
        Some("Clear history?"),
        "the confirmation must ask a real question"
    );
    dialog.response("clear");

    assert!(
        core.state.history.borrow().entries().is_empty(),
        "the in-memory record must be empty immediately"
    );
    assert_eq!(
        std::fs::read_to_string(paths.history_file()).expect("read history"),
        "[]",
        "the on-disk record must be empty immediately"
    );

    let recent = core.recent.borrow().clone().expect("recent state");
    assert!(
        recent.rows.is_empty(),
        "Home must not keep showing packages that were just cleared"
    );
    assert!(
        !recent.group.property::<bool>("visible"),
        "the Home group must hide when it has nothing to show"
    );

    // The refresh callback re-pushed History, so the empty state is on
    // screen immediately rather than after a restart or a re-navigation.
    let history_page = core
        .nav
        .visible_page()
        .expect("the History page must be showing");
    let status = find_status_page(history_page.upcast_ref::<gtk::Widget>()).expect("empty state");
    assert_eq!(
        &*status.title(),
        "No installation history yet.",
        "the empty state must use the specified wording"
    );

    // 5. A restart still sees an empty record.
    let reloaded = HistoryStore::load(&paths);
    assert!(
        reloaded.entries().is_empty(),
        "cleared history must survive a restart"
    );
}
