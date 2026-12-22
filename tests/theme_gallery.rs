//! Drives the real gallery through preview, Back, Forward and Apply.

use std::time::{Duration, Instant};

use adw::prelude::*;
use dropinstall::config::{APP_ID, AppPaths};
use dropinstall::storage::Settings;
use dropinstall::storage::appearance::{Accent, Palette};
use dropinstall::storage::settings::ThemeMode;
use dropinstall::ui::{core::UiCore, gallery};
use tempfile::tempdir;

fn named<T: IsA<gtk::Widget>>(widget: &gtk::Widget, name: &str) -> Option<T> {
    if widget.widget_name() == name {
        return widget.clone().downcast::<T>().ok();
    }
    let mut child = widget.first_child();
    while let Some(node) = child {
        if let Some(found) = named(&node, name) {
            return Some(found);
        }
        child = node.next_sibling();
    }
    None
}

#[test]
fn preview_restores_on_back_and_forward_only_loads_saved_appearance() {
    if adw::init().is_err() {
        eprintln!("SKIP: no display available, gallery assertions not evaluated");
        return;
    }
    let dir = tempdir().unwrap();
    let root = dir.path();
    let paths = AppPaths::with_roots(
        root.join("data"),
        root.join("config"),
        root.join("state"),
        root.join("cache"),
    );
    let saved = Settings {
        theme: ThemeMode::Light,
        palette: Palette::Ocean,
        handlers_registered: false,
        ..Settings::default()
    };
    saved.save(&paths).unwrap();
    let app = adw::Application::new(Some(APP_ID), gtk::gio::ApplicationFlags::NON_UNIQUE);
    app.register(None::<&gtk::gio::Cancellable>).unwrap();
    let core = UiCore::build_with_paths(&app, paths.clone());
    core.nav.set_animate_transitions(false);
    core.show_settings();
    let gallery = gallery::build(&core);
    core.push_page(&gallery);
    let widget = gallery.upcast_ref::<gtk::Widget>();
    let ocean: gtk::ToggleButton = named(widget, "theme-palette-ocean").unwrap();
    let nord: gtk::ToggleButton = named(widget, "theme-palette-nord").unwrap();
    let accent: adw::ComboRow = named(widget, "theme-gallery-accent").unwrap();
    let apply: gtk::Button = named(widget, "theme-gallery-apply").unwrap();
    let revert: gtk::Button = named(widget, "theme-gallery-revert").unwrap();
    let window = core.window().unwrap();
    #[allow(deprecated)]
    let window_color = || window.style_context().lookup_color("window_bg_color");
    let saved_color = window_color();
    let use_palette = !adw::StyleManager::default().is_high_contrast();
    assert!(ocean.is_active());
    assert!(!apply.is_sensitive());

    let restore: gtk::Button = named(widget, "theme-gallery-default").unwrap();
    for palette in Palette::ALL {
        let name = format!("theme-palette-{}", palette.label().to_ascii_lowercase());
        let tile: gtk::ToggleButton = named(widget, &name).unwrap();
        tile.set_active(true);
        assert!(tile.is_active());
        assert_eq!(dropinstall::ui::theme::provider_count(), 1);
        assert_eq!(*core.state.settings.borrow(), saved);
    }
    restore.emit_clicked();
    let native: gtk::ToggleButton = named(widget, "theme-palette-default").unwrap();
    assert!(native.is_active());
    assert!(!restore.is_sensitive());
    revert.emit_clicked();
    assert!(ocean.is_active());

    let teal_index = Accent::ALL.iter().position(|&a| a == Accent::Teal).unwrap() as u32;
    nord.set_active(true);
    accent.set_selected(teal_index);
    assert!(apply.is_sensitive());
    if use_palette {
        assert!(saved_color.is_some());
        assert_ne!(window_color(), saved_color);
    }
    assert_eq!(*core.state.settings.borrow(), saved);
    assert_eq!(Settings::load(&paths), saved);
    core.pop();
    assert_eq!(core.visible_tag().as_deref(), Some("settings"));
    assert_eq!(window_color(), saved_color);
    assert_eq!(*core.state.settings.borrow(), saved);
    core.go_forward();
    assert_eq!(core.visible_tag().as_deref(), Some("theme-gallery"));
    assert!(ocean.is_active());
    assert_eq!(Accent::ALL[accent.selected() as usize], Accent::Theme);
    assert!(!apply.is_sensitive());

    nord.set_active(true);
    revert.emit_clicked();
    assert!(ocean.is_active());
    assert!(!apply.is_sensitive());
    nord.set_active(true);
    accent.set_selected(teal_index);
    apply.emit_clicked();
    assert!(!apply.is_sensitive());
    let expected = Settings {
        palette: Palette::Nord,
        accent: Accent::Teal,
        ..saved
    };
    assert_eq!(*core.state.settings.borrow(), expected);

    let context = gtk::glib::MainContext::default();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Settings::load(&paths) != expected && Instant::now() < deadline {
        while context.iteration(false) {}
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(Settings::load(&paths), expected);
    core.pop();
    core.go_forward();
    assert!(nord.is_active());
    assert_eq!(accent.selected(), teal_index);
    assert!(!apply.is_sensitive());
}
