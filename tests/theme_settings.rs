//! Settings → theme acceptance regression test.
//!
//! The unit tests in `src/ui/theme.rs` and `tests/theme.rs` cover the
//! stylesheet itself; this one drives the real Settings page the way a user
//! does — pick Light in the Theme row — and pins the full contract: the
//! change is applied to the running window immediately, written to disk,
//! and still in effect for the next process ("restart"), without ever
//! touching the desktop's own GTK configuration.

use adw::prelude::*;

use dropinstall::config::{APP_ID, AppPaths};
use dropinstall::storage::settings::{Settings, ThemeMode};
use dropinstall::ui::core::UiCore;
use tempfile::tempdir;

/// gtk-rs panics when GTK is initialized from a second thread, so the one
/// GTK-touching test in this binary owns initialization.
fn gtk_ready() -> bool {
    static READY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *READY.get_or_init(|| adw::init().is_ok())
}

fn roots(dir: &std::path::Path) -> AppPaths {
    AppPaths::with_roots(
        dir.join("data"),
        dir.join("config"),
        dir.join("state"),
        dir.join("cache"),
    )
}

fn find_combo_row(widget: &gtk::Widget) -> Option<adw::ComboRow> {
    if let Ok(row) = widget.clone().downcast::<adw::ComboRow>() {
        return Some(row);
    }
    let mut child = widget.first_child();
    while let Some(node) = child {
        if let Some(found) = find_combo_row(&node) {
            return Some(found);
        }
        child = node.next_sibling();
    }
    None
}

fn wait_for_theme(paths: &AppPaths, expected: ThemeMode) {
    let context = gtk::glib::MainContext::default();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while Settings::load(paths).theme != expected && std::time::Instant::now() < until {
        while context.iteration(false) {}
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(Settings::load(paths).theme, expected);
}

#[test]
fn choosing_a_theme_in_settings_is_applied_and_survives_a_restart() {
    if !gtk_ready() {
        eprintln!("SKIP: no display available, GUI assertions not evaluated");
        return;
    }

    let dir = tempdir().expect("tempdir");
    let paths = roots(dir.path());

    // Theme A, chosen in an earlier session.
    let mut settings = Settings::load(&paths);
    settings.theme = ThemeMode::Dark;
    settings.save(&paths).expect("save theme A");

    let app = adw::Application::new(Some(APP_ID), gtk::gio::ApplicationFlags::NON_UNIQUE);
    app.register(None::<&gtk::gio::Cancellable>)
        .expect("register");
    let core = UiCore::build_with_paths(&app, paths.clone());
    core.nav.set_animate_transitions(false);

    // The real Settings page, with the real Theme row on it.
    let page = dropinstall::ui::settings::build(&core);
    let row =
        find_combo_row(page.upcast_ref::<gtk::Widget>()).expect("Settings must offer a Theme row");
    assert_eq!(
        row.selected(),
        2,
        "the row must show theme A (Dark) as the current choice"
    );

    // Accept theme B in the GUI.
    row.set_selected(1);

    // Applied to the running window right away — the original bug was that
    // this selection changed nothing visible.
    assert_eq!(
        adw::StyleManager::default().color_scheme(),
        adw::ColorScheme::ForceLight,
        "choosing Light must take effect immediately"
    );
    assert_eq!(
        core.state.settings.borrow().theme,
        ThemeMode::Light,
        "the in-memory preference must follow the row"
    );

    // …and persisted, so the next process starts with B.
    wait_for_theme(&paths, ThemeMode::Light);

    // The desktop's own configuration is never part of this transaction.
    let user_css = std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(std::path::PathBuf::from)
        .map(|home| home.join(".config/gtk-4.0/gtk.css"));
    if let Some(path) = user_css.filter(|path| path.exists()) {
        let before = std::fs::read(&path).expect("read user gtk.css");
        row.set_selected(2);
        wait_for_theme(&paths, ThemeMode::Dark);
        let after = std::fs::read(&path).expect("read user gtk.css");
        assert_eq!(
            before, after,
            "the global GTK stylesheet must never be modified"
        );
    }

    // Going back to A must round-trip too: A → B → A all survive.
    assert_eq!(core.state.settings.borrow().theme, ThemeMode::Dark);
    wait_for_theme(&paths, ThemeMode::Dark);
}
