//! Package details page: metadata, compatibility verdict and the install
//! action.

use std::rc::Rc;

use adw::prelude::*;

use crate::package::version::VersionRelation;
use crate::package::{Compatibility, Inspection, InstallMethod};
use crate::ui::core::UiCore;
use crate::utils::filesystem::human_size;

/// Build the details page for `inspection`.
pub fn build(core: &Rc<UiCore>, inspection: &Rc<Inspection>) -> adw::NavigationPage {
    build_reviewed(core, inspection, None)
}

pub(super) fn build_reviewed(
    core: &Rc<UiCore>,
    inspection: &Rc<Inspection>,
    problem: Option<&str>,
) -> adw::NavigationPage {
    let toolbar = adw::ToolbarView::builder()
        .extend_content_to_bottom_edge(true)
        .bottom_bar_style(adw::ToolbarStyle::Flat)
        .build();

    let header = core.page_header("Package details", "");
    toolbar.add_top_bar(&header);

    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(16)
        .margin_bottom(16)
        .margin_start(16)
        .margin_end(16)
        .build();

    super::material::reserve_bar_space(&toolbar, &content, None, Some(16));
    let summary = summary_header(inspection);
    summary.add_css_class("lg-content");
    content.append(&core.material.surface(&summary));
    let verdict = verdict(inspection);
    verdict.add_css_class("lg-semantic");
    content.append(&verdict);
    if inspection.compatibility.compatible
        && let Some(assessment) = core.version_match.borrow().as_ref()
    {
        let badge = wrapped_label(assessment.relation.badge());
        badge.add_css_class("heading");
        badge.add_css_class("lg-semantic");
        badge.set_halign(gtk::Align::Start);
        badge.add_css_class(match assessment.relation {
            VersionRelation::Downgrade | VersionRelation::Unknown => "warning",
            VersionRelation::Upgrade => "success",
            _ => "accent",
        });
        content.append(&badge);
        if let Some(installed) = &assessment.installed_version {
            let incoming = inspection.metadata.version.as_deref().unwrap_or("unknown");
            content.append(&readable_label(&format!(
                "Installed: {installed} → Incoming: {incoming}"
            )));
        }
        if let Some(problem) = problem {
            content.append(&readable_label(problem));
        } else if assessment.relation == VersionRelation::Unknown {
            content.append(&readable_label("Could not confirm the installed version or identity. No replacement will be attempted."));
        }
    }
    if !inspection.compatibility.compatible
        && let Some(name) = &inspection.metadata.name
    {
        let search = gtk::Button::with_label("Search native alternatives");
        search.set_tooltip_text(Some(
            "Search Flathub, AUR where available, and GitHub on demand",
        ));
        search.add_css_class("drop-secondary");
        let search_glass = core.material.surface(&search);
        search_glass.add_css_class("lg-pill");
        search_glass.set_halign(gtk::Align::Start);
        let core = Rc::downgrade(core);
        let name = name.clone();
        search.connect_clicked(move |_| {
            if let Some(core) = core.upgrade() {
                core.show_discover(&name);
            }
        });
        content.append(&search_glass);
    }

    // Keep warnings visible and let even unbroken strings wrap.
    if !inspection.warnings.is_empty() {
        let warnings = readable_label(&inspection.warnings.join("\n"));
        warnings.add_css_class("dropinstall-details-warning");
        content.append(&warnings);
    }

    let fields = metadata_rows(inspection);
    let details = metadata_group(
        "Details",
        fields.iter().map(|(key, value)| (*key, value.as_str())),
    );
    details.add_css_class("lg-reading-panel");
    content.append(&core.material.surface(&details));

    if !inspection.metadata.extra.is_empty() {
        let extra = metadata_group(
            "Package fields",
            inspection
                .metadata
                .extra
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str())),
        );
        extra.add_css_class("lg-reading-panel");
        content.append(&core.material.surface(&extra));
    }

    let clamp = adw::Clamp::builder()
        .maximum_size(640)
        .tightening_threshold(560)
        .child(&content)
        .build();
    let scrolled = gtk::ScrolledWindow::builder()
        .child(&clamp)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .build();
    toolbar.set_content(Some(&scrolled));

    // --- action bar --------------------------------------------------------
    let actions = core.material.surface(&action_bar(core, inspection));
    actions.add_css_class("lg-pill");
    actions.set_margin_start(12);
    actions.set_margin_end(12);
    actions.set_margin_bottom(8);
    actions.set_backdrop(&scrolled);
    toolbar.add_bottom_bar(&actions);

    adw::NavigationPage::builder()
        .tag("details")
        .title("Package details")
        .child(&toolbar)
        .build()
}

/// Name / version / size header block.
fn summary_header(inspection: &Inspection) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row.add_css_class("dropinstall-details-summary");

    let icon = gtk::Image::from_icon_name("package-x-generic-symbolic");
    icon.set_pixel_size(32);
    icon.set_valign(gtk::Align::Start);
    icon.update_state(&[gtk::accessible::State::Hidden(true)]);
    row.append(&icon);

    let texts = gtk::Box::new(gtk::Orientation::Vertical, 3);
    texts.set_hexpand(true);
    let name = inspection
        .metadata
        .name
        .as_deref()
        .unwrap_or(&inspection.file_name);
    let title = wrapped_label(name);
    title.add_css_class("title-2");
    texts.append(&title);

    let mut subtitle_parts = vec![inspection.format.label().to_owned()];
    if let Some(version) = &inspection.metadata.version {
        subtitle_parts.push(version.clone());
    }
    subtitle_parts.push(inspection.arch.canonical());
    subtitle_parts.push(human_size(inspection.size));
    let subtitle = wrapped_label(&subtitle_parts.join(" · "));
    subtitle.add_css_class("dim-label");
    texts.append(&subtitle);

    if name != inspection.file_name {
        let filename = wrapped_label(&inspection.file_name);
        filename.add_css_class("dim-label");
        filename.set_selectable(true);
        texts.append(&filename);
    }

    row.append(&texts);
    row
}

fn readable_label(text: &str) -> gtk::Label {
    let label = wrapped_label(text);
    label.add_css_class("lg-readable");
    label
}

fn wrapped_label(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .build()
}

fn metadata_group<'a>(
    title: &str,
    fields: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title(title).build();
    let list = gtk::ListBox::builder()
        .css_classes(["boxed-list"])
        .selection_mode(gtk::SelectionMode::None)
        .build();
    for (key, value) in fields {
        let fields = gtk::Box::new(gtk::Orientation::Vertical, 2);
        fields.add_css_class("dropinstall-detail-field");
        fields.set_margin_top(7);
        fields.set_margin_bottom(7);
        fields.set_margin_start(12);
        fields.set_margin_end(12);

        let key = wrapped_label(key);
        let value = wrapped_label(value);
        value.add_css_class("dim-label");
        value.set_selectable(true);
        fields.append(&key);
        fields.append(&value);
        list.append(
            &gtk::ListBoxRow::builder()
                .activatable(false)
                .selectable(false)
                .child(&fields)
                .build(),
        );
    }
    group.add(&list);
    group
}

/// Compatibility verdict: honest either way, with alternatives when the
/// package cannot be installed natively.
fn verdict(inspection: &Inspection) -> gtk::Box {
    let Compatibility {
        compatible,
        reason,
        alternatives,
    } = &inspection.compatibility;

    let card = gtk::Box::new(gtk::Orientation::Vertical, 4);
    card.add_css_class("dropinstall-verdict");
    let (status, style) = if *compatible {
        ("Compatible", "success")
    } else {
        ("Cannot be installed", "error")
    };
    let head = wrapped_label(status);
    head.add_css_class("heading");
    head.add_css_class(style);
    card.append(&head);
    card.append(&wrapped_label(reason));

    if !*compatible && !alternatives.is_empty() {
        let hint = wrapped_label("Instead, you can:");
        hint.add_css_class("dim-label");
        card.append(&hint);
        for alternative in alternatives {
            card.append(&wrapped_label(&format!("• {alternative}")));
        }
    }

    card
}

/// Ordered (label, value) metadata pairs; `None` values are omitted —
/// DropInstall never invents metadata.
fn metadata_rows(inspection: &Inspection) -> Vec<(&'static str, String)> {
    let meta = &inspection.metadata;
    let mut rows: Vec<(&'static str, String)> = Vec::new();

    let mut push = |label: &'static str, value: Option<&String>| {
        if let Some(value) = value
            && !value.trim().is_empty()
        {
            rows.push((label, value.trim().to_string()));
        }
    };

    push("Version", meta.version.as_ref());
    push("Architecture", meta.architecture.as_ref());
    push("Maintainer", meta.maintainer.as_ref());
    push("Homepage", meta.homepage.as_ref());
    push("Description", meta.description.as_ref());
    push("Payload compression", meta.payload_compression.as_ref());
    if let Some(size) = meta.installed_size {
        rows.push(("Installed size", human_size(size)));
    }
    rows.push((
        "Format",
        format!(
            "{} ({})",
            inspection.format.label(),
            inspection.format.extension()
        ),
    ));
    rows.push((
        "Installation",
        match &inspection.method {
            InstallMethod::Native { manager } => {
                format!("{manager} (administrator rights required)")
            }
            InstallMethod::AppImageIntegration => {
                "Integrated for your user account — no root required".to_string()
            }
            InstallMethod::FlatpakUser => "Install with Flatpak for the current user".into(),
            InstallMethod::Unsupported { reason } => reason.clone(),
        },
    ));
    rows
}

/// Bottom action bar with the primary install button.
fn action_bar(core: &Rc<UiCore>, inspection: &Rc<Inspection>) -> gtk::Widget {
    let bar = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .margin_top(8)
        .margin_bottom(10)
        .margin_start(16)
        .margin_end(16)
        .css_classes(["dropinstall-details-actions"])
        .build();

    let installable = inspection.compatibility.compatible
        && matches!(
            inspection.method,
            InstallMethod::Native { .. }
                | InstallMethod::AppImageIntegration
                | InstallMethod::FlatpakUser
        );
    let relation = core
        .version_match
        .borrow()
        .as_ref()
        .map(|assessment| assessment.relation);
    let installable = installable && relation != Some(VersionRelation::Unknown);
    let label = match (relation, &inspection.method) {
        (Some(VersionRelation::Upgrade), _) => "Upgrade…",
        (Some(VersionRelation::Same), _) => "Reinstall…",
        (Some(VersionRelation::Downgrade), _) => "Downgrade…",
        (_, InstallMethod::AppImageIntegration) => "Integrate for this user",
        (_, InstallMethod::Native { .. } | InstallMethod::FlatpakUser) => "Install…",
        (_, InstallMethod::Unsupported { .. }) => "Not installable",
    };
    let button = gtk::Button::with_label(label);
    button.add_css_class("suggested-action");
    button.set_halign(gtk::Align::End);
    button.set_hexpand(true);
    button.set_sensitive(installable);

    let reason = if !inspection.compatibility.compatible {
        Some(inspection.compatibility.reason.clone())
    } else if let InstallMethod::Unsupported { reason } = &inspection.method {
        Some(reason.clone())
    } else {
        None
    };
    if let Some(reason) = &reason {
        button.set_tooltip_text(Some(reason));
    }

    if installable {
        let core = core.clone();
        let inspection = inspection.clone();
        button.connect_clicked(move |_| confirm_then_install(&core, &inspection));
    }

    bar.append(&button);
    bar.upcast::<gtk::Widget>()
}

/// Show the privileged-operation confirmation when required, then start.
fn confirm_then_install(core: &Rc<UiCore>, inspection: &Rc<Inspection>) {
    if !core.state_current_package(inspection) {
        core.toast("The selected package changed. Review its details before installing.");
        return;
    }
    if !core.needs_confirmation() {
        core.start_install(false);
        return;
    }

    let (mut heading, mut body) = match &inspection.method {
        InstallMethod::Native { manager } => (
            format!("Install with {manager}?"),
            "Installing system-wide requires administrator rights. \
             Authentication happens through the desktop's polkit prompt — \
             DropInstall never sees or stores your password.",
        ),
        InstallMethod::AppImageIntegration => (
            "Integrate this AppImage?".to_owned(),
            "DropInstall will copy it into your account without launching it. The original file stays unchanged.",
        ),
        InstallMethod::FlatpakUser => (
            "Install this Flatpak for your account?".to_owned(),
            "Flatpak will install this application in your user installation. Continue only if you trust its source.",
        ),
        InstallMethod::Unsupported { .. } => return,
    };
    let action = match core
        .version_match
        .borrow()
        .as_ref()
        .map(|assessment| assessment.relation)
    {
        Some(VersionRelation::Upgrade) => "Upgrade",
        Some(VersionRelation::Same) => "Reinstall",
        Some(VersionRelation::Downgrade) => "Downgrade",
        _ => "Install",
    };
    if action != "Install" {
        heading = format!("{action} this application?");
        if action == "Downgrade" {
            body = "This replaces the installed version with an older one. Older versions may not be able to read newer application data. Review the versions before continuing.";
        }
    }
    let dialog = adw::MessageDialog::builder()
        .heading(heading)
        .body(body)
        .build();
    dialog.add_response("cancel", "Cancel");
    dialog.add_response("install", action);
    dialog.set_response_appearance("install", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");

    let core_rc = core.clone();
    let shown = inspection.clone();
    dialog.connect_response(None, move |_, response| {
        if response == "install" {
            if core_rc.state_current_package(&shown) {
                core_rc.start_install(true);
            } else {
                core_rc
                    .toast("The selected package changed. Review its details before installing.");
            }
        }
    });
    if let Some(window) = core.window() {
        dialog.set_transient_for(Some(&window));
    }
    dialog.present();
}
