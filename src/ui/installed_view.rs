//! On-demand inventory of user apps and explicitly installed native packages.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk::accessible::Property;
use gtk::{gio, glib};

use crate::config::AppPaths;
use crate::installer::inventory::{InstalledFlatpak, user_flatpaks};
use crate::installer::{flatpak_uninstall_spec, flatpak_update_spec};
use crate::package::flatpak::app_ref;
use crate::package::version::list_explicit_native;
use crate::registry;
use crate::system::SystemInfo;
use crate::ui::core::UiCore;
use crate::utils::process::{CommandSpec, run_capture};

struct Section {
    title: &'static str,
    description: &'static str,
    rows: Result<Option<Vec<InstalledRow>>, String>,
    unavailable: &'static str,
}

struct InstalledRow {
    name: String,
    detail: String,
    actions: Vec<Operation>,
}

#[derive(Clone)]
enum Operation {
    RollbackAppImage(std::sync::Arc<registry::AppRecord>),
    UninstallAppImage(std::sync::Arc<registry::AppRecord>),
    UpdateFlatpak(String, String),
    UninstallFlatpak(String, String),
}

impl Operation {
    fn label(&self) -> &'static str {
        match self {
            Self::RollbackAppImage(_) => "Roll Back",
            Self::UninstallAppImage(_) | Self::UninstallFlatpak(..) => "Uninstall",
            Self::UpdateFlatpak(..) => "Update",
        }
    }

    fn confirmation(&self) -> Option<&'static str> {
        match self {
            Self::RollbackAppImage(_) => Some(
                "The previous managed AppImage version will become active. The current version will not be kept.",
            ),
            Self::UninstallAppImage(_) => Some(
                "DropInstall will remove the managed copies and launcher. Your original AppImage and portable settings will not be removed.",
            ),
            Self::UninstallFlatpak(..) => Some(
                "This will remove the Flatpak for your user. Its saved app data will not be removed.",
            ),
            Self::UpdateFlatpak(..) => Some(
                "Flatpak will update this app from its configured origin. The transaction may also update runtimes or replace an end-of-life app with a successor selected by the origin.",
            ),
        }
    }
}

struct View {
    core: Weak<UiCore>,
    initialized: Cell<bool>,
    busy: Cell<bool>,
    refresh: gtk::Button,
    activity: gtk::Box,
    spinner: gtk::Spinner,
    progress: gtk::Label,
    result: gtk::Label,
    inventory: gtk::Box,
}

pub fn build(core: &Rc<UiCore>, toolbar: &adw::ToolbarView) -> gtk::Widget {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let controls = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(12)
        .margin_top(16)
        .margin_bottom(8)
        .margin_start(16)
        .margin_end(16)
        .build();
    let title = text("Installed Apps", "title-2");
    title.set_hexpand(true);
    controls.append(&title);
    let refresh = gtk::Button::with_label("Refresh");
    refresh.set_valign(gtk::Align::Center);
    controls.append(&refresh);
    controls.add_css_class("lg-reading-panel");

    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(16)
        .margin_top(8)
        .margin_bottom(16)
        .margin_start(16)
        .margin_end(16)
        .valign(gtk::Align::Start)
        .build();
    super::material::reserve_bar_space(toolbar, &content, Some(12), Some(14));
    content.append(&core.material.surface(&controls));
    let activity = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    activity.add_css_class("lg-readable");
    let spinner = gtk::Spinner::new();
    let progress = text("", "dim-label");
    activity.append(&spinner);
    activity.append(&progress);
    activity.set_visible(false);
    content.append(&activity);

    let result = text("", "error");
    result.add_css_class("lg-readable");
    result.set_selectable(true);
    result.set_visible(false);
    content.append(&result);

    let inventory = gtk::Box::new(gtk::Orientation::Vertical, 16);
    content.append(&inventory);

    let scrolled = gtk::ScrolledWindow::builder()
        .child(&clamp(&content))
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .build();
    root.append(&scrolled);

    let view = Rc::new(View {
        core: Rc::downgrade(core),
        initialized: Cell::new(false),
        busy: Cell::new(false),
        refresh,
        activity,
        spinner,
        progress,
        result,
        inventory,
    });
    let weak = Rc::downgrade(&view);
    view.refresh.connect_clicked(move |_| {
        if let Some(view) = weak.upgrade() {
            view.refresh();
        }
    });
    // The root owns the view. Row handlers and local futures do not keep it alive.
    root.connect_map(move |_| {
        if !view.initialized.get() {
            view.refresh();
        }
    });
    root.upcast()
}

impl View {
    fn set_busy(&self, message: Option<&str>) {
        let busy = message.is_some();
        self.busy.set(busy);
        self.refresh.set_sensitive(!busy);
        self.inventory.set_sensitive(!busy);
        self.progress.set_text(message.unwrap_or_default());
        let animate = busy
            && self
                .core
                .upgrade()
                .is_some_and(|core| core.motion_enabled());
        self.spinner.set_spinning(animate);
        self.spinner.set_visible(animate);
        self.activity.set_visible(busy);
    }

    fn set_error(&self, message: Option<&str>) {
        self.result.set_text(message.unwrap_or_default());
        self.result.set_visible(message.is_some());
    }

    fn refresh(self: &Rc<Self>) {
        if !self.busy.get() {
            self.start_refresh(None);
        }
    }

    fn start_refresh(self: &Rc<Self>, action_error: Option<&str>) {
        let Some(core) = self.core.upgrade() else {
            return;
        };
        self.initialized.set(true);
        self.set_error(action_error);
        self.set_busy(Some("Reading installed apps…"));
        let paths = core.state.paths.clone();
        let system = core.state.system.clone();
        let task = gio::spawn_blocking(move || read_inventory(&paths, &system));
        let weak = Rc::downgrade(self);
        glib::MainContext::default().spawn_local(async move {
            let result = task.await;
            if let Some(view) = weak.upgrade() {
                view.finish_refresh(result);
            }
        });
    }

    fn finish_refresh(self: &Rc<Self>, result: std::thread::Result<Vec<Section>>) {
        match result {
            Ok(sections) => self.render(sections),
            Err(_) => {
                self.render(Vec::new());
                let prior = self.result.text();
                let reload = "Could not read the installed apps. Select Refresh to try again.";
                if prior.is_empty() {
                    self.set_error(Some(reload));
                } else {
                    self.set_error(Some(&format!("{prior}\n{reload}")));
                }
            }
        }
        self.set_busy(None);
    }

    fn render(self: &Rc<Self>, sections: Vec<Section>) {
        while let Some(child) = self.inventory.first_child() {
            self.inventory.remove(&child);
        }
        for Section {
            title,
            description,
            rows,
            unavailable,
        } in sections
        {
            let group = adw::PreferencesGroup::builder()
                .css_classes(["lg-tahoe-rows"])
                .title(title)
                .description(description)
                .build();
            match rows {
                Ok(None) => group.add(&text(unavailable, "dim-label")),
                Ok(Some(rows)) if rows.is_empty() => group.add(&text("None found.", "dim-label")),
                Ok(Some(mut rows)) => {
                    rows.sort_unstable_by(|a, b| a.name.cmp(&b.name).then(a.detail.cmp(&b.detail)));
                    for row in rows {
                        group.add(&self.row(row));
                    }
                }
                Err(error) => {
                    let label = text(&error, "error");
                    label.set_selectable(true);
                    group.add(&label);
                }
            }
            if let Some(core) = self.core.upgrade() {
                group.add_css_class("lg-reading-panel");
                self.inventory.append(&core.material.surface(&group));
            } else {
                self.inventory.append(&group);
            }
        }
    }

    fn row(self: &Rc<Self>, app: InstalledRow) -> adw::ActionRow {
        let row = crate::ui::plain_row(&app.name, &app.detail);
        row.add_css_class("lg-tahoe-row");
        row.set_activatable(false);
        row.set_selectable(false);
        for operation in app.actions {
            let button = gtk::Button::with_label(operation.label());
            button.add_css_class(if operation.confirmation().is_some() {
                "destructive-action"
            } else {
                "drop-secondary"
            });
            button.set_valign(gtk::Align::Center);
            let label = format!("{} {}", operation.label(), app.name);
            button.update_property(&[Property::Label(&label)]);
            let weak = Rc::downgrade(self);
            let name = app.name.clone();
            button.connect_clicked(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.request(operation.clone(), name.clone());
                }
            });
            row.add_suffix(&button);
        }
        row
    }

    fn request(self: &Rc<Self>, operation: Operation, name: String) {
        if self.busy.get() || !self.inventory.is_mapped() {
            return;
        }
        let Some(body) = operation.confirmation() else {
            self.run(operation, name);
            return;
        };
        let Some(window) = self.core.upgrade().and_then(|core| core.window()) else {
            return;
        };
        let heading = format!("{} “{name}”?", operation.label());
        let dialog = adw::MessageDialog::builder()
            .transient_for(&window)
            .modal(true)
            .heading_use_markup(false)
            .heading(heading)
            .body(body)
            .build();
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("apply", operation.label());
        dialog.set_response_appearance("apply", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        let weak = Rc::downgrade(self);
        dialog.connect_response(Some("apply"), move |_, _| {
            if let Some(view) = weak.upgrade() {
                view.run(operation.clone(), name.clone());
            }
        });
        dialog.present();
    }

    fn run(self: &Rc<Self>, operation: Operation, name: String) {
        if self.busy.get() || !self.inventory.is_mapped() {
            return;
        }
        let Some(core) = self.core.upgrade() else {
            return;
        };
        if !core.begin_management() {
            return;
        }
        let hold = core
            .window()
            .and_then(|window| window.application())
            .map(|app| app.hold());
        self.set_error(None);
        self.set_busy(Some(&format!("{}: {name}…", operation.label())));
        let paths = core.state.paths.clone();
        let operation_label = operation.label();
        let task = gio::spawn_blocking(move || execute(&paths, operation));
        let weak = Rc::downgrade(self);
        let weak_core = self.core.clone();
        glib::MainContext::default().spawn_local(async move {
            let result = task
                .await
                .unwrap_or_else(|_| Err("The background task stopped unexpectedly.".into()));
            if let Some(core) = weak_core.upgrade() {
                core.end_management();
            }
            drop(hold);
            let error = match result {
                Ok(()) => {
                    if let Some(core) = weak_core.upgrade() {
                        core.toast(&format!("{operation_label} finished for “{name}”."));
                    }
                    None
                }
                Err(error) => Some(format!("{operation_label} failed for “{name}”: {error}")),
            };
            if let (Some(core), Some(error)) = (weak_core.upgrade(), &error) {
                core.toast(error);
            }
            if let Some(view) = weak.upgrade() {
                // Even a failed operation may have changed the inventory.
                view.start_refresh(error.as_deref());
            }
        });
    }
}

fn clamp(child: &impl IsA<gtk::Widget>) -> adw::Clamp {
    adw::Clamp::builder()
        .maximum_size(700)
        .tightening_threshold(560)
        .child(child)
        .build()
}

fn text(label: &str, css_class: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(label)
        .css_classes([css_class])
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .build()
}

// All backend adapters below run on the I/O pool and return plain data.
fn read_inventory(paths: &AppPaths, system: &SystemInfo) -> Vec<Section> {
    vec![
        Section {
            title: "AppImages",
            description: "Apps managed by DropInstall for your user.",
            rows: registry::list(paths)
                .map(|apps| {
                    let mut rows: Vec<_> = apps.into_iter().map(appimage_row).collect();
                    rows.extend(crate::integration::appimage::list(paths).into_iter().map(|legacy| InstalledRow {
                        name: legacy.name,
                        detail: "Legacy integration · no version or rollback record".into(),
                        actions: Vec::new(),
                    }));
                    Some(rows)
                })
                .map_err(|error| {
                    format!("Could not read the AppImage registry: {error}. Check access to DropInstall’s data directory, then select Refresh.")
                }),
            unavailable: "AppImage inventory unavailable.",
        },
        Section {
            title: "Flatpaks",
            description: "Applications installed for your user. System-wide Flatpaks are not listed.",
            rows: read_flatpaks(),
            unavailable: "Flatpak is not installed. Install Flatpak to browse user apps here.",
        },
        Section {
            title: "Native Packages",
            description: "Explicitly installed packages, not dependencies. Manage these in your system package manager.",
            rows: read_native(system),
            unavailable: "Listing explicitly installed packages is not supported for this system or its package manager is unavailable.",
        },
    ]
}

fn appimage_row(app: registry::AppRecord) -> InstalledRow {
    let version = app
        .current
        .version
        .as_deref()
        .unwrap_or("Version not recorded");
    let size = UiCore::size_label(app.current.size);
    let mut detail = format!("{version} · {size}");
    let mut actions = Vec::new();
    let app = std::sync::Arc::new(app);
    if let Some(previous) = &app.previous {
        let previous_version = previous
            .version
            .as_deref()
            .unwrap_or("version not recorded");
        detail.push_str(&format!(" · Previous: {previous_version}"));
        actions.push(Operation::RollbackAppImage(app.clone()));
    }
    actions.push(Operation::UninstallAppImage(app.clone()));
    InstalledRow {
        name: app.name.clone(),
        detail,
        actions,
    }
}

fn read_flatpaks() -> Result<Option<Vec<InstalledRow>>, String> {
    user_flatpaks()
        .map(|apps| apps.map(flatpak_rows))
        .map_err(|error| {
            format!("Could not list user Flatpaks: {error}. Select Refresh to try again.")
        })
}

fn flatpak_rows(apps: Vec<InstalledFlatpak>) -> Vec<InstalledRow> {
    let mut counts = HashMap::new();
    for app in &apps {
        *counts.entry(app.id.clone()).or_insert(0) += 1;
    }
    apps.into_iter()
        .filter_map(|app| {
            let (_, arch, branch) = app_ref(&app.reference)?;
            let mut detail = vec![app.id.clone(), branch.into(), arch.into()];
            detail.extend(
                [app.version, app.origin]
                    .into_iter()
                    .filter(|field| !field.is_empty()),
            );
            let actions = if counts.get(&app.id) == Some(&1) {
                vec![
                    Operation::UpdateFlatpak(app.id.clone(), app.reference.clone()),
                    Operation::UninstallFlatpak(app.id.clone(), app.reference),
                ]
            } else {
                detail.push("Multiple refs installed; manage with Flatpak".into());
                Vec::new()
            };
            Some(InstalledRow {
                name: if app.name.is_empty() {
                    app.id
                } else {
                    app.name
                },
                detail: detail.join(" · "),
                actions,
            })
        })
        .collect()
}

fn read_native(system: &SystemInfo) -> Result<Option<Vec<InstalledRow>>, String> {
    let Some((manager, true)) = system.native_manager_status() else {
        return Ok(None);
    };
    list_explicit_native(manager)
        .map(|packages| {
            packages.map(|packages| {
                packages
                    .into_iter()
                    .map(|package| {
                        let mut detail = format!("{} · {}", manager.label(), package.version);
                        if let Some(architecture) = package.architecture {
                            detail.push_str(&format!(" · {architecture}"));
                        }
                        InstalledRow {
                            name: package.name,
                            detail,
                            actions: Vec::new(),
                        }
                    })
                    .collect()
            })
        })
        .map_err(|error| {
            format!(
                "Could not list native packages: {error}. Check that {} is working, then select Refresh.",
                manager.label()
            )
        })
}

fn execute(paths: &AppPaths, operation: Operation) -> Result<(), String> {
    match operation {
        Operation::RollbackAppImage(expected) => registry::rollback_reviewed(paths, &expected)
            .map(|_| ())
            .map_err(appimage_error),
        Operation::UninstallAppImage(expected) => registry::uninstall_reviewed(paths, &expected)
            .map(|_| ())
            .map_err(appimage_error),
        Operation::UpdateFlatpak(id, reference) => {
            run_flatpak_action(flatpak_update_spec(&id), &reference)
        }
        Operation::UninstallFlatpak(id, reference) => {
            run_flatpak_action(flatpak_uninstall_spec(&id), &reference)
        }
    }
}

fn appimage_error(error: registry::RegistryError) -> String {
    format!("{error}. Check the AppImage information after refresh before trying again.")
}

fn run_flatpak_action(
    spec: Result<CommandSpec, crate::installer::InstallError>,
    expected_ref: &str,
) -> Result<(), String> {
    let spec = spec
        .map_err(|error| format!("{error}. Select Refresh to check the current installation."))?;
    if !spec
        .args
        .last()
        .is_some_and(|arg| arg == std::ffi::OsStr::new(expected_ref))
    {
        return Err(
            "The installed Flatpak ref changed. Select Refresh and review it again.".into(),
        );
    }
    run_flatpak(&spec).map(|_| ())
}

fn run_flatpak(spec: &CommandSpec) -> Result<Vec<u8>, String> {
    let output = run_capture(spec).map_err(|error| error.to_string())?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let detail = stderr.lines().map(str::trim).rfind(|line| !line.is_empty());
    Err(match detail {
        Some(detail) => detail
            .chars()
            .filter(|ch| !ch.is_control())
            .take(300)
            .collect(),
        None => format!("Flatpak exited with {}.", output.status),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flatpak_rows_only_offer_actions_for_unambiguous_application_refs() {
        let entry = |id: &str, arch: &str, branch: &str| InstalledFlatpak {
            id: id.into(),
            reference: format!("app/{id}/{arch}/{branch}"),
            name: id.into(),
            version: "1.0".into(),
            origin: "flathub".into(),
        };
        let rows = flatpak_rows(vec![
            entry("org.example.Ambiguous", "x86_64", "beta"),
            entry("org.example.Ambiguous", "x86_64", "stable"),
            entry("org.example.Unique", "aarch64", "stable"),
        ]);
        assert_eq!(rows.len(), 3);
        assert!(rows[..2].iter().all(|row| row.actions.is_empty()));
        let [update, uninstall] = rows[2].actions.as_slice() else {
            panic!("expected one update and one uninstall action");
        };
        assert!(
            matches!(update, Operation::UpdateFlatpak(_, reference) if reference == "app/org.example.Unique/aarch64/stable")
        );
        assert!(
            update
                .confirmation()
                .is_some_and(|body| body.contains("end-of-life"))
        );
        assert!(uninstall.confirmation().is_some());
    }
}
