//! Theme engine regression tests.
//!
//! Reproduces the original defect — the Light/Dark choice in Settings had
//! no visible effect because a global `~/.config/gtk-4.0/gtk.css` pins the
//! libadwaita colour variables at `GTK_STYLE_PROVIDER_PRIORITY_USER` while
//! the app only toggled `AdwStyleManager:color-scheme` — and pins what
//! replaced it: an application-local stylesheet that re-links those
//! variables, is replaced rather than stacked, persists across restarts,
//! and never writes to the desktop's configuration.

use std::cell::RefCell;
use std::rc::Rc;

use dropinstall::config::AppPaths;
use dropinstall::storage::settings::{Settings, ThemeMode};
use dropinstall::ui::theme;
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

#[test]
fn stylesheet_relinks_the_variables_a_global_gtk_css_pins() {
    let document = theme::document();

    // These are exactly the variables the iNiR-style `~/.config/gtk-4.0/
    // gtk.css` hard-codes. Re-linking them to libadwaita's scheme-aware
    // named colours is what makes the Light/Dark choice visible again.
    for var in [
        "--window-bg-color",
        "--window-fg-color",
        "--view-bg-color",
        "--view-fg-color",
        "--headerbar-bg-color",
        "--headerbar-fg-color",
        "--headerbar-border-color",
        "--sidebar-bg-color",
        "--secondary-sidebar-bg-color",
        "--card-bg-color",
        "--card-fg-color",
        "--dialog-bg-color",
        "--popover-bg-color",
        "--accent-bg-color",
        "--accent-fg-color",
        "--accent-color",
        "--success-bg-color",
        "--warning-bg-color",
        "--error-bg-color",
        "--destructive-bg-color",
        "--shade-color",
        "--scrollbar-outline-color",
    ] {
        assert!(
            document.contains(&format!("{var}: @")),
            "{var} must be re-linked to a libadwaita named colour"
        );
    }

    // No frozen palette: named colours follow the active colour scheme.
    assert!(!document.contains('#'), "no hard-coded colours");
    assert!(!document.contains("rgb("), "no hard-coded colours");
}

#[test]
fn typography_is_inter_with_the_specified_weights() {
    let document = theme::document();
    assert!(
        document.contains("font-family: Inter"),
        "Inter must be the application font"
    );
    assert!(
        document.contains("font-weight: 500"),
        "body, buttons, labels and metadata are Medium 500"
    );
    assert!(
        document.contains("font-weight: 600"),
        "headings and dialog titles are SemiBold 600"
    );
    for heading in [".title-1", ".title-2", ".title-3", ".title-4", ".heading"] {
        assert!(document.contains(heading), "{heading} must be styled");
    }

    // The heading rule has to come after the universal rule, otherwise the
    // universal `500` wins and every heading renders Medium.
    let universal = document.find("* {").expect("universal rule");
    let headings = document.find(".title-1, .title-2").expect("heading rule");
    assert!(
        universal < headings,
        "the SemiBold heading rule must follow the Medium body rule"
    );
}

#[test]
fn chosen_theme_survives_a_restart() {
    let dir = tempdir().expect("tempdir");
    let paths = roots(dir.path());

    // Theme A.
    let mut settings = Settings::load(&paths);
    settings.theme = ThemeMode::Dark;
    settings.save(&paths).expect("save dark");
    assert_eq!(Settings::load(&paths).theme, ThemeMode::Dark);

    // Theme B, then "restart": the next load must still be B.
    settings.theme = ThemeMode::Light;
    settings.save(&paths).expect("save light");
    let reloaded = Settings::load(&paths);
    assert_eq!(
        reloaded.theme,
        ThemeMode::Light,
        "the last chosen theme must win after a restart"
    );
}

#[test]
fn unknown_theme_name_falls_back_without_losing_other_preferences() {
    let dir = tempdir().expect("tempdir");
    let path = dir.path().join("settings.json");
    std::fs::write(
        &path,
        r#"{"theme":"neon","keep_history":false,"history_limit":42,"close_after_install":false}"#,
    )
    .expect("write settings");

    let settings = Settings::read(&path);
    assert_eq!(
        settings.theme,
        ThemeMode::System,
        "an unrecognised theme must fall back to the default"
    );
    assert!(
        !settings.keep_history,
        "a bad theme must not discard the other preferences"
    );
    assert_eq!(settings.history_limit, 42);
    assert!(!settings.close_after_install);
}

#[test]
fn stylesheet_parses_and_theme_selection_is_applied() {
    if !gtk_ready() {
        eprintln!("SKIP: no display available, GUI assertions not evaluated");
        return;
    }

    // 1. The document must parse: an invalid property or colour would be
    //    silently dropped by GTK and quietly break the whole theme.
    let errors: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let provider = gtk::CssProvider::new();
    {
        let errors = Rc::clone(&errors);
        provider.connect_parsing_error(move |_, _, error| {
            errors.borrow_mut().push(error.message().to_string());
        });
    }
    provider.load_from_string(&theme::document());
    assert!(
        errors.borrow().is_empty(),
        "application stylesheet must parse cleanly: {:?}",
        errors.borrow()
    );

    // 2. The preference drives libadwaita's colour scheme.
    let manager = adw::StyleManager::default();
    theme::apply(ThemeMode::Light);
    assert_eq!(manager.color_scheme(), adw::ColorScheme::ForceLight);
    theme::apply(ThemeMode::Dark);
    assert_eq!(manager.color_scheme(), adw::ColorScheme::ForceDark);
    theme::apply(ThemeMode::System);
    assert_eq!(manager.color_scheme(), adw::ColorScheme::Default);

    // 3. Switching repeatedly replaces the provider instead of stacking
    //    one more stylesheet on every change.
    for _ in 0..5 {
        theme::apply(ThemeMode::Dark);
    }
    assert_eq!(
        theme::provider_count(),
        1,
        "exactly one application-local stylesheet may be installed"
    );

    // 4. Nothing outside this process is touched: the desktop's own
    //    stylesheet is read before and after and must be byte-identical.
    let user_css = dirs_home().map(|home| home.join(".config/gtk-4.0/gtk.css"));
    if let Some(path) = user_css.filter(|path| path.exists()) {
        let before = std::fs::read(&path).expect("read user gtk.css");
        theme::apply(ThemeMode::Light);
        let after = std::fs::read(&path).expect("read user gtk.css");
        assert_eq!(
            before, after,
            "the global GTK stylesheet must never be modified"
        );
    }
}

/// `$HOME` without pulling in a `dirs` dependency.
fn dirs_home() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(std::path::PathBuf::from)
}
