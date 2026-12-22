//! Mapped GTK smoke test. Uses test events, never a package manager.

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use adw::prelude::*;
use dropinstall::config::{APP_ID, AppPaths};
use dropinstall::installer::{InstallEvent, InstallOutcome};
use dropinstall::package::{
    Compatibility, Inspection, InstallMethod, PackageFormat, PackageMetadata,
};
use dropinstall::storage::appearance::Palette;
use dropinstall::storage::{Settings, ThemeMode};
use dropinstall::system::architecture::Arch;
use dropinstall::ui::{UiEvent, core::UiCore, progress};

fn pump_until(condition: impl Fn() -> bool) {
    let context = gtk::glib::MainContext::default();
    let deadline = Instant::now() + Duration::from_secs(3);
    while !condition() && Instant::now() < deadline {
        while context.iteration(false) {}
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(condition(), "GTK timed out waiting for the expected state");
}

fn find_stack(root: &gtk::Widget) -> Option<adw::ViewStack> {
    if let Ok(stack) = root.clone().downcast::<adw::ViewStack>() {
        return Some(stack);
    }
    let mut child = root.first_child();
    while let Some(widget) = child {
        if let Some(stack) = find_stack(&widget) {
            return Some(stack);
        }
        child = widget.next_sibling();
    }
    None
}

fn find_glass_control(root: &gtk::Widget) -> Option<adw::ComboRow> {
    if root.widget_name() == "glass-translucency" {
        return root.clone().downcast().ok();
    }
    let mut child = root.first_child();
    while let Some(widget) = child {
        if let Some(row) = find_glass_control(&widget) {
            return Some(row);
        }
        child = widget.next_sibling();
    }
    None
}

fn package() -> Inspection {
    let mut metadata = PackageMetadata::empty();
    metadata.name = Some("Example package".into());
    Inspection {
        path: PathBuf::from("/nonexistent/example.pkg.tar.zst"),
        file_name: "example.pkg.tar.zst".into(),
        size: 1024,
        format: PackageFormat::Arch,
        metadata,
        arch: Arch::X86_64,
        compatibility: Compatibility::ok("Compatible with the fixture system"),
        method: InstallMethod::Native {
            manager: "pacman".into(),
        },
        warnings: Vec::new(),
        appimage: None,
    }
}

fn snapshot(core: &UiCore, name: &str) {
    // Optional diagnostics from DropInstall's own surface, not a capture of
    // the compositor or any other window.
    let Some(dir) = std::env::var_os("DROPINSTALL_TEST_SNAPSHOTS") else {
        return;
    };
    let window = core.window().unwrap();
    let context = gtk::glib::MainContext::default();
    let paintable = gtk::WidgetPaintable::new(Some(&window));
    std::thread::sleep(Duration::from_millis(32));
    while context.iteration(false) {}
    let snapshot = gtk::Snapshot::new();
    paintable.snapshot(
        &snapshot,
        f64::from(window.width()),
        f64::from(window.height()),
    );
    if let Some(node) = snapshot.to_node() {
        let texture = window.renderer().unwrap().render_texture(&node, None);
        texture
            .save_to_png(PathBuf::from(dir).join(format!("{name}.png")))
            .unwrap();
    }
}

#[test]
fn compact_window_applies_preferences_and_renders_real_event_flow() {
    if adw::init().is_err() {
        eprintln!("SKIP: no display available, mapped GTK assertions not evaluated");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let paths = AppPaths::with_roots(
        root.join("data"),
        root.join("config"),
        root.join("state"),
        root.join("cache"),
    );
    let settings = Settings {
        theme: ThemeMode::Dark,
        palette: Palette::Midnight,
        reduced_motion: true,
        handlers_registered: false,
        keep_history: false,
        ..Settings::default()
    };
    settings.save(&paths).unwrap();

    let app = adw::Application::new(Some(APP_ID), gtk::gio::ApplicationFlags::NON_UNIQUE);
    app.register(None::<&gtk::gio::Cancellable>).unwrap();
    let core = UiCore::build_with_paths(&app, paths.clone());
    let window = core.window().unwrap();
    assert_eq!(window.default_size(), (460, 530));
    assert_eq!(window.size_request(), (380, 440));
    assert!(window.has_css_class("drop-compact"));
    assert!(window.has_css_class("drop-liquid-glass"));
    assert!(window.has_css_class("lg-balanced"));
    assert!(!core.nav.is_animate_transitions());
    let tabs = find_stack(core.nav.upcast_ref()).expect("main view stack");
    let mut titles = Vec::new();
    for name in ["install", "installed", "discover"] {
        let child = tabs.child_by_name(name).expect("each main tab has content");
        titles.push(tabs.page(&child).title().unwrap().to_string());
        tabs.set_visible_child_name(name);
        assert_eq!(tabs.visible_child_name().as_deref(), Some(name));
    }
    assert_eq!(titles, ["Install File", "Installed Apps", "Discover"]);
    tabs.set_visible_child_name("install");
    core.present();
    pump_until(|| window.is_mapped() && window.width() > 0 && window.height() > 0);
    snapshot(&core, "home-midnight");
    if std::env::var_os("DROPINSTALL_TEST_SNAPSHOTS").is_some() {
        tabs.set_visible_child_name("discover");
        snapshot(&core, "discover-midnight");
        tabs.set_visible_child_name("install");
        core.state.settings.borrow_mut().theme = ThemeMode::Light;
        core.save_settings();
        snapshot(&core, "home-light");
        core.state.settings.borrow_mut().theme = ThemeMode::Dark;
        core.save_settings();
    }

    core.state.settings.borrow_mut().compact = false;
    core.save_preferences();
    assert!(!window.has_css_class("drop-compact"));
    core.show_settings();
    let page = core.nav.visible_page().unwrap();
    let translucency = find_glass_control(page.upcast_ref()).expect("Glass Translucency control");
    assert_eq!(translucency.selected(), 1);
    translucency.set_selected(0);
    assert!(window.has_css_class("lg-clear"));
    assert!(!window.has_css_class("lg-balanced"));
    pump_until(|| Settings::load(&paths).glass_opacity == 58);
    snapshot(&core, "settings-midnight");
    core.show_gallery();
    snapshot(&core, "gallery-midnight");

    core.goto_home();
    let inspection = package();
    for success in [true, false] {
        progress::push(&core, &inspection);
        core.sender
            .send(UiEvent::InstallVerification("Checking fixture…"))
            .unwrap();
        pump_until(|| {
            core.status
                .borrow()
                .as_ref()
                .is_some_and(|label| label.text() == "Checking fixture…")
        });
        core.sender
            .send(UiEvent::Install(InstallEvent::Step(
                "Running fixture…".into(),
            )))
            .unwrap();
        pump_until(|| {
            core.status
                .borrow()
                .as_ref()
                .is_some_and(|label| label.text() == "Running fixture…")
        });
        if success {
            snapshot(&core, "install-orb");
        }
        core.sender
            .send(UiEvent::Install(InstallEvent::Finished(InstallOutcome {
                success,
                cancelled: false,
                exit_code: Some(if success { 0 } else { 1 }),
                summary: "Fixture outcome".into(),
            })))
            .unwrap();
        pump_until(|| core.visible_tag().as_deref() == Some("result"));
        let page = core.nav.visible_page().unwrap();
        assert_eq!(page.title(), if success { "Done" } else { "Failed" });
        snapshot(&core, if success { "success" } else { "failure" });
        core.goto_home();
    }
    // Wayland compositors may constrain or round the allocation. Check
    // the GTK size request persisted by DropInstall, not compositor pixels.
    window.set_default_size(495, 575);
    assert_eq!(window.default_size(), (495, 575));
    window.close();
    pump_until(|| Settings::load(&paths).window_size() == (495, 575));
    let restarted = UiCore::build_with_paths(&app, paths);
    let restored_window = restarted.window().unwrap();
    assert_eq!(restored_window.default_size(), (495, 575));
    assert!(restored_window.has_css_class("lg-clear"));
}
