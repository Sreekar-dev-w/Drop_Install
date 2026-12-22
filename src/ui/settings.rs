//! Settings page: appearance, accessibility, behaviour, package files and diagnostics.

use std::rc::Rc;

use adw::prelude::*;

use crate::integration::mime;
use crate::storage::Settings;
use crate::storage::settings::ThemeMode;
use crate::system::SystemInfo;
use crate::ui::core::UiCore;

/// Apply the theme preference globally.
///
/// The colour scheme is delegated to [`crate::ui::theme`], which also owns
/// the application-local stylesheet: see that module for why the CSS lives
/// here rather than in `~/.config/gtk-4.0/`.
pub fn apply_theme(settings: &Settings) {
    crate::ui::theme::apply_settings(settings);
}

/// Build the settings page.
pub fn build(core: &Rc<UiCore>) -> adw::NavigationPage {
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&core.page_header("Settings", ""));
    populate(&toolbar, core);

    adw::NavigationPage::builder()
        .tag("settings")
        .title("Settings")
        .child(&toolbar)
        .build()
}

fn populate(toolbar: &adw::ToolbarView, core: &Rc<UiCore>) {
    let page = adw::PreferencesPage::builder()
        .margin_top(8)
        .margin_bottom(8)
        .build();

    for group in [
        appearance_group(core),
        accessibility_group(core),
        window_group(core),
        behaviour_group(core),
        notifications_group(core),
        appimage_group(core),
        file_handling_group(core),
        data_group(core, toolbar),
        about_group(core),
    ] {
        group.add_css_class("lg-tahoe-group");
        page.add(&group);
    }

    toolbar.set_content(Some(&page));
}

fn switch_row(
    core: &Rc<UiCore>,
    title: &str,
    subtitle: &str,
    preference: fn(&mut Settings) -> &mut bool,
) -> adw::SwitchRow {
    let row = adw::SwitchRow::builder()
        .title(title)
        .subtitle(subtitle)
        .active(*preference(&mut core.state.settings.borrow_mut()))
        .build();
    let core = Rc::downgrade(core);
    row.connect_active_notify(move |row| {
        let Some(core) = core.upgrade() else { return };
        *preference(&mut core.state.settings.borrow_mut()) = row.is_active();
        core.save_preferences();
    });
    row
}

fn action_row(title: &str, subtitle: &str, label: &str) -> (adw::ActionRow, gtk::Button) {
    let row = adw::ActionRow::builder()
        .use_markup(false)
        .title(title)
        .subtitle(subtitle)
        .build();
    let button = gtk::Button::with_label(label);
    button.add_css_class("drop-secondary");
    button.set_valign(gtk::Align::Center);
    row.add_suffix(&button);
    row.set_activatable_widget(Some(&button));
    (row, button)
}

fn appearance_group(core: &Rc<UiCore>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title("Appearance")
        .description("Theme follows the desktop unless you choose otherwise.")
        .build();

    let themes = gtk::StringList::new(&["System", "Light", "Dark"]);
    let current = match core.state.settings.borrow().theme {
        ThemeMode::System => 0,
        ThemeMode::Light => 1,
        ThemeMode::Dark => 2,
    };
    let row = adw::ComboRow::builder()
        .title("Theme")
        .model(&themes)
        .selected(current)
        .build();

    let weak_core = Rc::downgrade(core);
    row.connect_selected_notify(move |row| {
        let Some(core) = weak_core.upgrade() else {
            return;
        };
        let theme = match row.selected() {
            0 => ThemeMode::System,
            1 => ThemeMode::Light,
            2 => ThemeMode::Dark,
            _ => return,
        };
        let mut settings = core.state.settings.borrow_mut();
        if settings.theme != theme {
            settings.theme = theme;
            drop(settings);
            core.save_settings();
        }
    });
    group.add(&row);

    let opacity =
        crate::storage::settings::glass_preset(core.state.settings.borrow().glass_opacity.into());
    let glass = adw::ComboRow::builder()
        .title("Glass Translucency")
        .subtitle("Accessibility settings take precedence.")
        .model(&gtk::StringList::new(&[
            "Crystal Clear",
            "Balanced",
            "Frosted",
        ]))
        .selected(
            crate::storage::settings::GLASS_OPACITIES
                .iter()
                .position(|preset| *preset == opacity)
                .unwrap_or(1) as u32,
        )
        .build();
    glass.set_widget_name("glass-translucency");
    let weak = Rc::downgrade(core);
    glass.connect_selected_notify(move |row| {
        if let (Some(core), Some(&opacity)) = (
            weak.upgrade(),
            crate::storage::settings::GLASS_OPACITIES.get(row.selected() as usize),
        ) {
            core.state.settings.borrow_mut().glass_opacity = opacity;
            core.save_preferences();
        }
    });
    group.add(&glass);

    let (gallery, button) = action_row(
        "Theme gallery",
        "Preview and choose a palette and accent color.",
        "Browse…",
    );
    let weak_core = Rc::downgrade(core);
    button.connect_clicked(move |_| {
        if let Some(core) = weak_core.upgrade() {
            core.show_gallery();
        }
    });
    group.add(&gallery);
    group.add(&switch_row(
        core,
        "Compact layout",
        "Use less space between interface elements.",
        |settings| &mut settings.compact,
    ));
    group
}

fn accessibility_group(core: &Rc<UiCore>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title("Accessibility")
        .build();
    let animations = switch_row(
        core,
        "Animations",
        "Animate page transitions when the desktop allows it.",
        |settings| &mut settings.animations,
    );
    let reduced_motion = switch_row(
        core,
        "Reduce motion",
        "Turn off animated transitions, even when Animations is enabled.",
        |settings| &mut settings.reduced_motion,
    );
    group.add(&animations);
    group.add(&reduced_motion);
    group
}

fn window_group(core: &Rc<UiCore>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title("Window").build();
    group.add(&switch_row(
        core,
        "Remember window size",
        "Restore the last window size when DropInstall starts.",
        |settings| &mut settings.remember_dimensions,
    ));
    let close = switch_row(
        core,
        "Close window after success",
        "Close the DropInstall window after a successful installation.",
        |settings| &mut settings.close_window_after_install,
    );
    let minimize = switch_row(
        core,
        "Minimize after installing",
        "Ask the desktop to minimize DropInstall on success instead of closing the window.",
        |settings| &mut settings.minimize_after_install,
    );
    close
        .bind_property("active", &minimize, "sensitive")
        .invert_boolean()
        .sync_create()
        .build();
    group.add(&close);
    group.add(&minimize);
    group
}

fn behaviour_group(core: &Rc<UiCore>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title("Behaviour").build();
    let confirm_all = switch_row(
        core,
        "Confirm every installation",
        "Ask before installing any package, including integrating an AppImage.",
        |settings| &mut settings.confirm_all_installs,
    );
    let confirm_privileged = switch_row(
        core,
        "Confirm before privileged operations",
        "Ask for confirmation before running anything that needs administrator rights.",
        |settings| &mut settings.confirm_privileged,
    );
    group.add(&confirm_privileged);
    group.add(&confirm_all);
    group.add(&switch_row(
        core,
        "Return home after installing",
        "Skip the completion page on success.",
        |settings| &mut settings.close_after_install,
    ));
    group
}

fn notifications_group(core: &Rc<UiCore>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title("Notifications")
        .build();
    let enabled = switch_row(
        core,
        "Desktop notifications",
        "Send installation results through the desktop notification service.",
        |settings| &mut settings.notifications,
    );
    let success = switch_row(
        core,
        "Successful installations",
        "Notify when an installation completes successfully.",
        |settings| &mut settings.notify_success,
    );
    let failure = switch_row(
        core,
        "Failed installations",
        "Notify when an installation fails, but not when it is cancelled.",
        |settings| &mut settings.notify_failure,
    );
    for row in [&success, &failure] {
        enabled
            .bind_property("active", row, "sensitive")
            .sync_create()
            .build();
    }
    group.add(&enabled);
    group.add(&success);
    group.add(&failure);
    group
}

fn appimage_group(core: &Rc<UiCore>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title("AppImage integration")
        .description(
            "Changes apply only to future integrations. DropInstall stores a copy for your user \
             account and leaves the original AppImage untouched.",
        )
        .build();
    let (storage, choose) = action_row(
        "Storage for new AppImages",
        "Uses DropInstall’s default directory.",
        "Choose…",
    );
    let display_storage = |row: &adw::ActionRow, path: Option<&std::path::Path>| {
        let display = path.map(|path| path.display().to_string());
        row.set_subtitle(
            display
                .as_deref()
                .unwrap_or("Uses DropInstall’s default directory."),
        );
    };
    display_storage(
        &storage,
        core.state.settings.borrow().appimage_directory.as_deref(),
    );
    let use_default = gtk::Button::with_label("Default");
    use_default.set_valign(gtk::Align::Center);
    storage.add_suffix(&use_default);
    let weak = Rc::downgrade(core);
    let row = storage.downgrade();
    choose.connect_clicked(move |_| {
        let Some(core) = weak.upgrade() else { return };
        let dialog = gtk::FileDialog::builder()
            .title("Choose an AppImage storage parent folder")
            .build();
        let weak = weak.clone();
        let row = row.clone();
        dialog.select_folder(
            core.window().as_ref(),
            None::<&gtk::gio::Cancellable>,
            move |result| {
                let (Some(core), Some(row), Ok(folder)) = (weak.upgrade(), row.upgrade(), result)
                else {
                    return;
                };
                let Some(path) = folder.path().filter(|path| path.is_absolute()) else {
                    core.toast("Choose a local folder with Unix filesystem support.");
                    return;
                };
                display_storage(&row, Some(&path));
                core.state.settings.borrow_mut().appimage_directory = Some(path);
                core.save_preferences();
            },
        );
    });
    let weak = Rc::downgrade(core);
    let row = storage.downgrade();
    use_default.connect_clicked(move |_| {
        if let (Some(core), Some(row)) = (weak.upgrade(), row.upgrade()) {
            core.state.settings.borrow_mut().appimage_directory = None;
            display_storage(&row, None);
            core.save_preferences();
        }
    });
    group.add(&storage);
    let launcher = switch_row(
        core,
        "Create an application launcher",
        "Add the integrated AppImage to your desktop’s application menu.",
        |settings| &mut settings.appimage_launcher,
    );
    let icon = switch_row(
        core,
        "Use the bundled icon",
        "Extract and install the AppImage’s icon for its launcher, if available.",
        |settings| &mut settings.appimage_icon,
    );
    launcher
        .bind_property("active", &icon, "sensitive")
        .sync_create()
        .build();
    group.add(&launcher);
    group.add(&icon);
    group.add(&switch_row(
        core,
        "Refresh desktop caches",
        "Ask the desktop to update its application and icon caches after integration.",
        |settings| &mut settings.appimage_refresh,
    ));
    group
}

fn file_handling_group(core: &Rc<UiCore>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title("Package files")
        .description(
            "DropInstall can open .deb, .rpm, .AppImage and .pkg.tar.zst files. \
             Existing defaults are never replaced without your say-so.",
        )
        .build();

    // Register as an additional handler (never touches existing defaults).
    let (register, button) = action_row(
        "Offer DropInstall for package files",
        "Add DropInstall to the “Open With” list for all four formats.",
        "Register",
    );
    let core_for_register = core.clone();
    button.connect_clicked(move |_| do_register(&core_for_register, false));
    group.add(&register);

    // Take over as default (explicit, confirmed).
    let (take_over, button) = action_row(
        "Open package files with DropInstall by default",
        "Replaces existing defaults — a backup of mimeapps.list is kept.",
        "Take over…",
    );
    let core_for_take_over = core.clone();
    button.connect_clicked(move |_| confirm_take_over(&core_for_take_over));
    group.add(&take_over);

    // Undo.
    let (undo, button) = action_row(
        "Remove DropInstall from file associations",
        "Restores the previous defaults from the backup when possible.",
        "Unregister",
    );
    let core_for_undo = core.clone();
    button.connect_clicked(move |_| do_unregister(&core_for_undo));
    group.add(&undo);

    group
}

fn data_group(core: &Rc<UiCore>, toolbar: &adw::ToolbarView) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title("Data").build();
    group.add(&switch_row(
        core,
        "Keep history",
        "Record completed operations under History.",
        |settings| &mut settings.keep_history,
    ));

    let clear = adw::ActionRow::builder()
        .use_markup(false)
        .title("Clear history")
        .subtitle("Removes all recorded operations from this computer.")
        .activatable(true)
        .build();
    let button = gtk::Button::with_label("Clear…");
    button.add_css_class("destructive-action");
    button.set_valign(gtk::Align::Center);
    let core_for_clear = core.clone();
    // Same confirmation as the History page's trash button: nothing is
    // erased until the user says so, and Settings stays where it is.
    button.connect_clicked(move |_| {
        crate::ui::history::confirm_clear(&core_for_clear, |_| {});
    });
    clear.add_suffix(&button);
    clear.set_activatable_widget(Some(&button));
    group.add(&clear);

    let (reset, button) = action_row(
        "Reset preferences",
        "Restore default preferences without clearing history or changing file associations.",
        "Reset…",
    );
    let weak_core = Rc::downgrade(core);
    let toolbar = toolbar.downgrade();
    button.connect_clicked(move |_| {
        if let (Some(core), Some(toolbar)) = (weak_core.upgrade(), toolbar.upgrade()) {
            confirm_reset(&core, &toolbar);
        }
    });
    group.add(&reset);
    group
}

fn confirm_reset(core: &Rc<UiCore>, toolbar: &adw::ToolbarView) {
    let dialog = adw::MessageDialog::builder()
        .heading("Reset preferences?")
        .body("This restores the default preferences. Your history and file associations are kept.")
        .modal(true)
        .build();
    dialog.add_response("cancel", "Cancel");
    dialog.add_response("reset", "Reset");
    dialog.set_response_appearance("reset", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    let weak_core = Rc::downgrade(core);
    let toolbar = toolbar.downgrade();
    dialog.connect_response(Some("reset"), move |_, _| {
        if let (Some(core), Some(toolbar)) = (weak_core.upgrade(), toolbar.upgrade()) {
            core.reset_preferences();
            populate(&toolbar, &core);
        }
    });
    if let Some(window) = core.window() {
        dialog.set_transient_for(Some(&window));
    }
    dialog.present();
}

fn about_group(core: &Rc<UiCore>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title("Diagnostics")
        .build();

    let (row, button) = action_row(
        "Installation log",
        "View the last operation's output in this session. This is not included in the diagnostic report.",
        "View log",
    );
    let weak_core = Rc::downgrade(core);
    button.connect_clicked(move |_| {
        if let Some(core) = weak_core.upgrade() {
            show_install_log(&core);
        }
    });
    group.add(&row);

    let (row, button) = action_row(
        &format!("{} {}", crate::config::APP_NAME, crate::config::VERSION),
        "View app, toolkit and system information without sharing personal data.",
        "System info",
    );
    let weak_core = Rc::downgrade(core);
    button.connect_clicked(move |_| {
        if let Some(core) = weak_core.upgrade() {
            show_about(&core);
        }
    });
    group.add(&row);
    group
}

fn show_install_log(core: &UiCore) {
    let Some(buffer) = core.log.borrow().clone() else {
        core.toast("No installation log is available in this session.");
        return;
    };
    let view = gtk::TextView::builder()
        .buffer(&buffer)
        .editable(false)
        .cursor_visible(false)
        .wrap_mode(gtk::WrapMode::WordChar)
        .build();
    let scroll = gtk::ScrolledWindow::builder()
        .child(&view)
        .min_content_height(210)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    let dialog = adw::MessageDialog::builder()
        .heading("Installation log")
        .modal(true)
        .extra_child(&scroll)
        .build();
    dialog.add_response("close", "Close");
    dialog.set_close_response("close");
    if let Some(window) = core.window() {
        dialog.set_transient_for(Some(&window));
    }
    dialog.present();
}

/// Register as an additional handler (safe, non-exclusive).
fn do_register(core: &Rc<UiCore>, force: bool) {
    core.change_handlers(move |paths| {
        let exec = mime::current_exec();
        let report = if force {
            mime::ensure_open_with(&paths, &exec).and_then(|()| {
                mime::register_handlers(&paths, crate::config::DESKTOP_FILE_NAME, true)
            })
        } else {
            mime::register_open_with(&paths, &exec)
        }
        .map_err(|error| error.to_string())?;
        let mut parts = Vec::new();
        if !report.set.is_empty() {
            parts.push(format!("default for {} format(s)", report.set.len()));
        }
        if !report.kept.is_empty() {
            parts.push(format!(
                "existing defaults kept for {} format(s)",
                report.kept.len()
            ));
        }
        if !report.associated.is_empty() {
            parts.push(format!(
                "added to Open With for {} format(s)",
                report.associated.len()
            ));
        }
        let message = if parts.is_empty() {
            "Already registered".into()
        } else {
            format!("Registered — {}", parts.join(", "))
        };
        Ok((true, message))
    });
}

/// Explicit confirmation before replacing another application's default.
fn confirm_take_over(core: &Rc<UiCore>) {
    let dialog = adw::MessageDialog::builder()
        .heading("Open package files with DropInstall?")
        .body(
            "Other applications that currently open .deb, .rpm, .AppImage or \
             Arch packages will lose that role. Your current settings are \
             backed up first and can be restored with “Unregister”.",
        )
        .build();
    dialog.add_response("cancel", "Cancel");
    dialog.add_response("take", "Take over");
    dialog.set_response_appearance("take", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");

    let core_rc = core.clone();
    dialog.connect_response(None, move |_, response| {
        if response == "take" {
            do_register(&core_rc, true);
        }
    });
    if let Some(window) = core.window() {
        dialog.set_transient_for(Some(&window));
    }
    dialog.present();
}

fn do_unregister(core: &Rc<UiCore>) {
    core.change_handlers(|paths| {
        mime::unregister_open_with(&paths).map_err(|error| error.to_string())?;
        Ok((false, "DropInstall file associations removed".into()))
    });
}

fn diagnostics_report(system: &SystemInfo) -> String {
    // Format only known labels; raw system detection can contain executable
    // paths, desktop environment values and free-form distribution strings.
    let managers: Vec<_> = system
        .package_managers
        .iter()
        .filter(|availability| availability.available())
        .map(|availability| availability.manager.label())
        .collect();
    let managers = if managers.is_empty() {
        "None detected".to_string()
    } else {
        managers.join(", ")
    };
    format!(
        "{} {} ({})\n\n\
         Linux distribution family: {}\n\
         Build architecture: {}\n\
         Display session: {}\n\
         Package managers found: {managers}",
        crate::config::APP_NAME,
        crate::config::VERSION,
        crate::config::APP_ID,
        system.distro.family.label(),
        std::env::consts::ARCH,
        system.desktop.session.label(),
    )
}

fn show_about(core: &Rc<UiCore>) {
    let report = format!(
        "{}\n\nGTK {}.{}.{}\nLibadwaita {}.{}.{}",
        diagnostics_report(&core.state.system),
        gtk::major_version(),
        gtk::minor_version(),
        gtk::micro_version(),
        adw::major_version(),
        adw::minor_version(),
        adw::micro_version(),
    );
    let dialog = adw::MessageDialog::builder()
        .heading("System information")
        .body(&report)
        .modal(true)
        .build();
    dialog.add_response("close", "Close");
    dialog.add_response("copy", "Copy diagnostics");
    dialog.set_default_response(Some("close"));
    dialog.set_close_response("close");
    let weak_core = Rc::downgrade(core);
    dialog.connect_response(Some("copy"), move |dialog, _| {
        dialog.clipboard().set_text(&report);
        if let Some(core) = weak_core.upgrade() {
            core.toast("Diagnostics copied");
        }
    });
    if let Some(window) = core.window() {
        dialog.set_transient_for(Some(&window));
    }
    dialog.present();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::architecture::Arch;
    use crate::system::desktop::{DesktopInfo, SessionType};
    use crate::system::distro::DistroInfo;
    use crate::system::package_manager::{ManagerAvailability, PackageManager};

    #[test]
    fn diagnostics_use_classifications_not_raw_system_data() {
        let system = SystemInfo::new(
            DistroInfo::parse_os_release("ID=debian\nPRETTY_NAME=private-distro-name"),
            Arch::Other("private-arch".into()),
            DesktopInfo {
                desktop: "private-desktop".into(),
                session: SessionType::Wayland,
                session_name: "private-session".into(),
            },
            vec![
                ManagerAvailability {
                    manager: PackageManager::Apt,
                    path: Some("/home/private-user/bin/apt".into()),
                },
                ManagerAvailability {
                    manager: PackageManager::Dnf,
                    path: None,
                },
            ],
        );
        let report = diagnostics_report(&system);
        assert!(report.contains("Linux distribution family: Debian family"));
        assert!(report.contains("Display session: Wayland"));
        assert!(report.contains("Package managers found: APT"));
        assert!(!report.contains("DNF"));
        assert!(!report.contains("private-"));
        assert!(!report.contains("/home/"));
    }
}
