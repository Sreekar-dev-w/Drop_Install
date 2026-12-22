//! Navigation contract regression tests.
//!
//! Reproduces the original defect — two `‹` arrows on every page header and
//! no Forward control anywhere — and pins the behaviour that replaced it:
//! exactly one Back and one Forward control per header, the mandated icons
//! and tooltips, Back dead on the root page, Forward dead until something
//! has actually been popped, and a new push invalidating the forward
//! history.

use std::rc::Rc;

use adw::prelude::*;
use dropinstall::config::{APP_ID, AppPaths};
use dropinstall::ui::core::{
    BACK_ICON, BACK_TOOLTIP, FORWARD_ICON, FORWARD_TOOLTIP, ROOT_TAG, UiCore, nav_header,
    update_nav_buttons,
};
use tempfile::tempdir;

/// Only one `#[test]` in this binary may touch GTK: gtk-rs panics if GTK is
/// initialized from a second thread and the harness runs tests in parallel.
/// Everything GTK-dependent therefore lives in [`navigation_contract`].
fn gtk_ready() -> bool {
    static READY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *READY.get_or_init(|| adw::init().is_ok())
}

#[test]
fn navigation_constants_match_the_design() {
    assert_eq!(BACK_ICON, "go-previous-symbolic");
    assert_eq!(BACK_TOOLTIP, "Back");
    assert_eq!(FORWARD_ICON, "go-next-symbolic");
    assert_eq!(FORWARD_TOOLTIP, "Forward");
    assert_eq!(ROOT_TAG, "home");
}

#[test]
fn navigation_contract() {
    if !gtk_ready() {
        eprintln!("SKIP: no display available, GUI assertions not evaluated");
        return;
    }

    // --- the header itself ------------------------------------------------
    let mut backs: Vec<gtk::glib::WeakRef<gtk::Button>> = Vec::new();
    let mut forwards: Vec<gtk::glib::WeakRef<gtk::Button>> = Vec::new();
    let header = nav_header(
        &mut backs,
        &mut forwards,
        "Title",
        "Subtitle",
        Rc::new(|| {}),
        Rc::new(|| {}),
    );

    assert!(
        !header.shows_back_button(),
        "AdwHeaderBar must not draw its own Back button inside a NavigationView — \
         that was the duplicated arrow"
    );

    let back = backs
        .first()
        .and_then(|weak| weak.upgrade())
        .expect("Back button registered");
    let forward = forwards
        .first()
        .and_then(|weak| weak.upgrade())
        .expect("Forward button registered");
    assert_eq!(back.icon_name().as_deref(), Some(BACK_ICON));
    assert_eq!(back.tooltip_text().as_deref(), Some(BACK_TOOLTIP));
    assert_eq!(forward.icon_name().as_deref(), Some(FORWARD_ICON));
    assert_eq!(forward.tooltip_text().as_deref(), Some(FORWARD_TOOLTIP));
    assert!(!back.is_sensitive(), "Back starts disabled");
    assert!(!forward.is_sensitive(), "Forward starts disabled");

    // A header built on top of an empty stack must not claim otherwise.
    update_nav_buttons(&adw::NavigationView::new(), 0, &mut backs, &mut forwards);
    assert!(!back.is_sensitive());
    assert!(!forward.is_sensitive());

    // --- the stack, through the real shell --------------------------------
    let root = tempdir().expect("tempdir");
    let paths = AppPaths::with_roots(
        root.path().join("data"),
        root.path().join("config"),
        root.path().join("state"),
        root.path().join("cache"),
    );
    let app = adw::Application::new(Some(APP_ID), gtk::gio::ApplicationFlags::NON_UNIQUE);
    // `AdwApplicationWindow` refuses to be attached before GApplication has
    // emitted `startup`; registering a non-unique application does that
    // locally without touching the session bus.
    app.register(None::<&gtk::gio::Cancellable>)
        .expect("local application registration");
    let core = UiCore::build_with_paths(&app, paths);
    // No main loop runs here, so transitions must complete synchronously.
    core.nav.set_animate_transitions(false);

    let visible_tag = || -> Option<String> {
        core.nav
            .visible_page()
            .and_then(|page| page.tag().map(|tag| tag.to_string()))
    };

    // Root: nothing below, nothing ahead.
    assert_eq!(
        visible_tag().as_deref(),
        Some(ROOT_TAG),
        "the home page must be the root"
    );
    assert_eq!(
        core.nav_state(),
        (false, false),
        "Back and Forward must both be dead on the root page"
    );

    let page = |tag: &str, label: &str| {
        adw::NavigationPage::builder()
            .tag(tag)
            .title(label)
            .child(&gtk::Label::new(Some(label)))
            .build()
    };

    // Above the root: Back wakes up, Forward stays asleep.
    core.push_page(&page("details", "Details"));
    assert_eq!(visible_tag().as_deref(), Some("details"));
    assert_eq!(
        core.nav_state(),
        (true, false),
        "Back must be live above the root and Forward dead until something is popped"
    );

    // Back: pops and remembers the page, Forward wakes up.
    core.pop();
    assert_eq!(
        visible_tag().as_deref(),
        Some(ROOT_TAG),
        "Back must return to the root page"
    );
    assert_eq!(
        core.nav_state(),
        (false, true),
        "Forward must be live after Back; Back cannot go below the root"
    );

    // Forward: restores the page and spends the history.
    core.go_forward();
    assert_eq!(visible_tag().as_deref(), Some("details"));
    assert_eq!(
        core.nav_state(),
        (true, false),
        "Forward must go dead once its history is spent"
    );

    // A new push invalidates whatever Forward still held.
    core.pop();
    assert_eq!(core.nav_state(), (false, true));
    core.push_page(&page("settings", "Settings"));
    assert_eq!(visible_tag().as_deref(), Some("settings"));
    assert_eq!(
        core.nav_state(),
        (true, false),
        "pushing a new page must clear the forward history"
    );

    // Back to the root from an arbitrary depth.
    core.goto_home();
    assert_eq!(visible_tag().as_deref(), Some(ROOT_TAG));
    assert_eq!(
        core.nav_state(),
        (false, false),
        "returning home must leave neither control actionable"
    );
}
