//! Home page: drag-and-drop target, file chooser and recent packages.

use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use gtk::accessible::{Property, State};

use crate::config::APP_NAME;
use crate::package::PackageFormat;
use crate::ui::core::UiCore;

/// Build the home page (tag `home`).
pub fn build(core: &Rc<UiCore>) -> adw::NavigationPage {
    let toolbar = adw::ToolbarView::builder()
        .extend_content_to_top_edge(true)
        .extend_content_to_bottom_edge(true)
        .top_bar_style(adw::ToolbarStyle::Flat)
        .bottom_bar_style(adw::ToolbarStyle::Flat)
        .css_classes(["lg-overlap-top"])
        .build();

    let header = core.page_header(APP_NAME, "");
    header.set_centering_policy(adw::CenteringPolicy::Loose);
    let tabs = adw::ViewStack::new();
    // Explicitly use the requested switcher; supported by the libadwaita 1.4 baseline.
    #[allow(deprecated)]
    let switcher = adw::ViewSwitcherTitle::builder()
        .title(APP_NAME)
        .stack(&tabs)
        .build();
    let title_glass = core.material.surface(&switcher);
    title_glass.add_css_class("lg-pill");
    title_glass.set_backdrop(&tabs);
    header.set_title_widget(Some(&title_glass));
    let bottom = adw::ViewSwitcherBar::builder()
        .stack(&tabs)
        .reveal(true)
        .build();
    let bottom_glass = core.material.surface(&bottom);
    bottom_glass.add_css_class("lg-pill");
    bottom_glass.set_margin_start(12);
    bottom_glass.set_margin_end(12);
    bottom_glass.set_margin_bottom(8);
    bottom_glass.set_backdrop(&tabs);
    switcher
        .bind_property("title-visible", &bottom_glass, "visible")
        .sync_create()
        .build();
    toolbar.add_bottom_bar(&bottom_glass);

    // pack_end places the first button closest to the window controls.
    let settings_button = header_action("open-menu-symbolic", "Settings");
    let core_for_settings = core.clone();
    settings_button.connect_clicked(move |_| core_for_settings.show_settings());
    header.pack_end(&settings_button);

    let history_button = header_action("document-open-recent-symbolic", "History");
    let core_for_history = core.clone();
    history_button.connect_clicked(move |_| core_for_history.show_history());
    header.pack_end(&history_button);
    toolbar.add_top_bar(&header);

    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(16)
        .margin_top(16)
        .margin_bottom(16)
        .margin_start(16)
        .margin_end(16)
        .valign(gtk::Align::Start)
        .build();

    super::material::reserve_bar_space(&toolbar, &content, Some(14), Some(14));
    let branding = brand();
    branding.add_css_class("lg-readable");
    branding.set_halign(gtk::Align::Center);
    content.append(&branding);
    content.append(&drop_zone(core));
    let summary = system_summary(core);
    summary.add_css_class("lg-content");
    content.append(&core.material.surface(&summary));
    let (recent, rows) = recent_group(core);
    if rows.is_empty() {
        recent.set_visible(false);
    } else {
        for row in &rows {
            recent.add(row);
        }
    }
    *core.recent.borrow_mut() = Some(RecentState {
        group: recent.clone(),
        rows: rows
            .iter()
            .map(|row| row.clone().upcast::<gtk::Widget>())
            .collect(),
    });
    // Hide the coating with its group so an empty history has no blank panel.
    recent.add_css_class("lg-reading-panel");
    let recent_glass = core.material.surface(&recent);
    recent
        .bind_property("visible", &recent_glass, "visible")
        .sync_create()
        .build();
    content.append(&recent_glass);

    let clamp = adw::Clamp::builder()
        .maximum_size(576)
        .tightening_threshold(520)
        .child(&content)
        .build();
    let scrolled = gtk::ScrolledWindow::builder()
        .child(&clamp)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .build();
    tabs.add_titled_with_icon(
        &scrolled,
        Some("install"),
        "Install File",
        "folder-download-symbolic",
    );
    tabs.add_titled_with_icon(
        &super::installed_view::build(core, &toolbar),
        Some("installed"),
        "Installed Apps",
        "view-list-symbolic",
    );
    let discover = super::discover_view::build(core, &toolbar);
    tabs.add_titled_with_icon(
        &discover.widget,
        Some("discover"),
        "Discover",
        "system-search-symbolic",
    );
    toolbar.set_content(Some(&tabs));
    *core.home_tabs.borrow_mut() = Some((tabs, discover));

    adw::NavigationPage::builder()
        .tag("home")
        .title(APP_NAME)
        .child(&toolbar)
        .build()
}

fn header_action(icon: &str, label: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon);
    button.add_css_class("flat");
    button.add_css_class("dropinstall-home-action");
    button.set_tooltip_text(Some(label));
    button.update_property(&[Property::Label(label)]);
    button
}

fn brand() -> gtk::Box {
    const ARTWORK: &[u8] = include_bytes!(
        "../../data/icons/hicolor/scalable/apps/io.github.dropinstall.DropInstall.svg"
    );
    const SIZE: i32 = 28;

    // Use the packaged artwork even when launching an uninstalled build.
    let stream = gtk::gio::MemoryInputStream::from_bytes(&gtk::glib::Bytes::from_static(ARTWORK));
    let pixbuf = gtk::gdk_pixbuf::Pixbuf::from_stream_at_scale(
        &stream,
        SIZE,
        SIZE,
        true,
        None::<&gtk::gio::Cancellable>,
    );
    let logo = match pixbuf {
        Ok(pixbuf) => gtk::Image::from_paintable(Some(&gtk::gdk::Texture::for_pixbuf(&pixbuf))),
        Err(_) => gtk::Image::from_icon_name("package-x-generic-symbolic"),
    };
    logo.set_pixel_size(SIZE);
    logo.update_state(&[State::Hidden(true)]);

    let title = gtk::Label::builder()
        .label(APP_NAME)
        .css_classes(["heading"])
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    let brand = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    brand.add_css_class("dropinstall-brand");
    brand.append(&logo);
    brand.append(&title);
    brand
}

/// The drop target with the keyboard-accessible file chooser alternative.
fn drop_zone(core: &Rc<UiCore>) -> gtk::Widget {
    let zone = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .halign(gtk::Align::Fill)
        .css_classes(["dropinstall-drop-zone"])
        .build();

    let icon = gtk::Image::from_icon_name("folder-download-symbolic");
    icon.set_pixel_size(40);
    icon.set_halign(gtk::Align::Center);
    icon.add_css_class("dropinstall-drop-icon");
    icon.update_state(&[State::Hidden(true)]);
    zone.append(&icon);

    let title = gtk::Label::builder()
        .label("Drop your application here")
        .css_classes(["title-2"])
        .justify(gtk::Justification::Center)
        .wrap(true)
        .build();
    zone.append(&title);

    let subtitle = gtk::Label::builder()
        .label("Inspect a Linux package before installing it.")
        .css_classes(["dim-label"])
        .justify(gtk::Justification::Center)
        .wrap(true)
        .build();
    zone.append(&subtitle);

    let button = gtk::Button::with_label("Browse Files");
    button.add_css_class("suggested-action");
    button.add_css_class("pill");
    button.add_css_class("dropinstall-browse-button");
    button.set_halign(gtk::Align::Center);
    button.set_margin_top(2);
    button.set_margin_bottom(2);
    button.set_margin_start(2);
    button.set_margin_end(2);
    let core_for_dialog = core.clone();
    button.connect_clicked(move |_| open_chooser(&core_for_dialog));
    let browse_glass = core.material.surface(&button);
    browse_glass.add_css_class("lg-pill");
    browse_glass.set_halign(gtk::Align::Center);
    zone.append(&browse_glass);

    // Drag-and-drop: accept a single package file.
    let core_for_drop = core.clone();
    let drop = gtk::DropTarget::new(
        gtk::gdk::FileList::static_type(),
        gtk::gdk::DragAction::COPY,
    );
    drop.connect_drop(move |_, value, _, _| {
        let Ok(list) = value.get::<gtk::gdk::FileList>() else {
            return false;
        };
        let files = list.files();
        let mut paths = Vec::new();
        for file in &files {
            if let Some(path) = file.path() {
                paths.push(path);
            }
        }
        if paths.is_empty() {
            return false;
        }
        if paths.len() > 1 {
            core_for_drop.toast("Only the first dropped file will be opened.");
        }
        core_for_drop.open_path(paths.remove(0));
        true
    });
    zone.add_controller(drop);

    zone.add_css_class("lg-content");
    core.material.surface(&zone).upcast()
}

fn system_summary(core: &UiCore) -> gtk::Box {
    let formats = [
        PackageFormat::Deb,
        PackageFormat::Rpm,
        PackageFormat::AppImage,
        PackageFormat::Arch,
        PackageFormat::FlatpakBundle,
        PackageFormat::FlatpakRef,
    ]
    .iter()
    .map(PackageFormat::extension)
    .collect::<Vec<_>>()
    .join(" · ");

    let summary = gtk::Box::new(gtk::Orientation::Vertical, 4);
    summary.add_css_class("dropinstall-system-summary");
    let distro = gtk::Label::builder()
        .label(format!(
            "Detected distribution: {}",
            core.state.system.distro.pretty_name
        ))
        .css_classes(["heading"])
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .build();
    summary.append(&distro);

    let formats = gtk::Label::builder()
        .label(format!("Supported formats: {formats}"))
        .css_classes(["dim-label"])
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .build();
    summary.append(&formats);
    summary
}

/// Native file chooser filtered to supported extensions by default.
fn open_chooser(core: &Rc<UiCore>) {
    let Some(window) = core.window() else {
        return;
    };

    let packages = gtk::FileFilter::new();
    packages.set_name(Some("Package files"));
    for pattern in [
        "*.deb",
        "*.rpm",
        "*.AppImage",
        "*.pkg.tar.*",
        "*.flatpak",
        "*.flatpakref",
    ] {
        packages.add_pattern(pattern);
    }
    let all = gtk::FileFilter::new();
    all.set_name(Some("All files"));
    all.add_pattern("*");

    let filters = gtk::gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&packages);
    filters.append(&all);

    let dialog = gtk::FileDialog::new();
    dialog.set_title("Choose a package");
    dialog.set_filters(Some(&filters));
    dialog.set_default_filter(Some(&packages));

    let core = core.clone();
    dialog.open(
        Some(&window),
        None::<&gtk::gio::Cancellable>,
        move |result| {
            if let Ok(file) = result
                && let Some(path) = file.path()
            {
                core.open_path(path);
            }
        },
    );
}

/// The home page's "Recent packages" group plus the rows currently in it.
///
/// Kept on [`UiCore`] so clearing History can refresh the list in place
/// instead of rebuilding the navigation stack underneath the user.
#[derive(Clone)]
pub struct RecentState {
    pub group: adw::PreferencesGroup,
    pub rows: Vec<gtk::Widget>,
}

/// Recent packages from history whose files still exist.
///
/// The group is always returned (hidden when empty) so it can be refilled
/// later; the rows come back separately so they can be replaced.
fn recent_group(core: &Rc<UiCore>) -> (adw::PreferencesGroup, Vec<adw::ActionRow>) {
    let group = adw::PreferencesGroup::builder()
        .title("Recent packages")
        .css_classes(["dropinstall-recent"])
        .build();
    (group, recent_rows(core))
}

/// Rows for the "Recent packages" group: newest first, at most five,
/// only for files that still exist.
pub fn recent_rows(core: &Rc<UiCore>) -> Vec<adw::ActionRow> {
    let history = core.state.history.borrow();
    let mut seen: Vec<String> = Vec::new();
    let mut wanted: Vec<(String, String, PathBuf)> = Vec::new();

    for entry in history.entries().iter().rev() {
        if seen.contains(&entry.file_name) {
            continue;
        }
        seen.push(entry.file_name.clone());
        if wanted.len() >= 5 {
            break;
        }
        let Some(path) = entry.path.clone() else {
            continue;
        };
        if !path.exists() {
            continue;
        }
        wanted.push((
            entry.package_name.clone(),
            format!("{} · {}", entry.when(), entry.action.label()),
            path,
        ));
    }
    drop(history);

    let mut rows = Vec::with_capacity(wanted.len());
    for (name, subtitle, path) in wanted {
        let row = crate::ui::plain_row(&name, &subtitle);
        row.add_css_class("dropinstall-recent-row");
        row.set_title_lines(1);
        row.set_tooltip_text(Some(&name));
        row.set_activatable(true);
        let chevron = gtk::Image::from_icon_name("go-next-symbolic");
        chevron.update_state(&[State::Hidden(true)]);
        row.add_suffix(&chevron);
        let core = core.clone();
        row.connect_activate(move |_| core.open_path(path.clone()));
        rows.push(row);
    }
    rows
}
