//! Installation progress page and the completion page.

use std::rc::Rc;

use adw::prelude::*;

use crate::installer::InstallOutcome;
use crate::package::Inspection;
use crate::ui::core::UiCore;
use crate::ui::orb::{InstallOrb, Phase};

/// Push the live installation page (tag `install`).
pub fn push(core: &Rc<UiCore>, inspection: &Inspection) {
    let toolbar = adw::ToolbarView::builder()
        .extend_content_to_bottom_edge(true)
        .bottom_bar_style(adw::ToolbarStyle::Flat)
        .build();

    let header = adw::HeaderBar::new();
    // No back button: leaving mid-operation would be misleading. The
    // operation itself is cancellable from the page. `AdwHeaderBar` would
    // otherwise draw its own Back arrow, since this page sits inside an
    // `AdwNavigationView`.
    header.set_show_back_button(false);
    let name = inspection
        .metadata
        .name
        .as_deref()
        .unwrap_or(&inspection.file_name);
    let title_text = format!("Installing {name}");
    let title = adw::WindowTitle::new("Installation", inspection.format.label());
    header.set_title_widget(Some(&title));
    toolbar.add_top_bar(&header);

    // --- content -----------------------------------------------------------
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(12)
        .margin_bottom(8)
        .margin_start(16)
        .margin_end(16)
        .build();

    let orb = {
        let settings = core.state.settings.borrow();
        InstallOrb::new(settings.animations, settings.reduced_motion)
    };
    let head = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(4)
        .build();
    head.append(orb.widget());

    let heading = gtk::Label::builder()
        .label(&title_text)
        .wrap(true)
        .justify(gtk::Justification::Center)
        .lines(2)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    heading.add_css_class("title-2");
    head.append(&heading);

    let status = gtk::Label::builder()
        .label("Preparing…")
        .justify(gtk::Justification::Center)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .selectable(true)
        .build();
    head.append(&status);
    head.add_css_class("lg-reading-panel");
    content.append(&core.material.surface(&head));

    let log_view = gtk::TextView::builder()
        .editable(false)
        .cursor_visible(false)
        .monospace(true)
        .wrap_mode(gtk::WrapMode::WordChar)
        .left_margin(12)
        .right_margin(12)
        .top_margin(12)
        .bottom_margin(12)
        .build();
    let buffer = log_view.buffer();
    buffer.set_text("");

    let scrolled = gtk::ScrolledWindow::builder()
        .child(&log_view)
        .min_content_height(112)
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    content.append(&scrolled);

    toolbar.set_content(Some(&content));

    // --- action bar --------------------------------------------------------
    let bar = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .margin_top(8)
        .margin_bottom(12)
        .margin_start(16)
        .margin_end(16)
        .build();

    let cancel = gtk::Button::with_label("Cancel");
    cancel.add_css_class("destructive-action");
    cancel.set_halign(gtk::Align::End);
    cancel.set_hexpand(true);
    cancel.set_sensitive(*core.cancellable.borrow());
    let core_for_cancel = Rc::downgrade(core);
    cancel.connect_clicked(move |_| {
        if let Some(core) = core_for_cancel.upgrade() {
            core.cancel_install();
        }
    });
    bar.append(&cancel);
    let actions = core.material.surface(&bar);
    actions.add_css_class("lg-pill");
    actions.set_margin_start(12);
    actions.set_margin_end(12);
    actions.set_margin_bottom(8);
    actions.set_backdrop(&scrolled);
    toolbar.add_bottom_bar(&actions);
    toolbar
        .bind_property("bottom-bar-height", &log_view, "bottom-margin")
        .transform_to(|_, height: i32| Some(height.saturating_add(12)))
        .sync_create()
        .build();

    // Hand the live widgets to the core so events can drive them.
    *core.log.borrow_mut() = Some(buffer);
    *core.status.borrow_mut() = Some(status);
    *core.cancel_button.borrow_mut() = Some(cancel);
    *core.install_orb.borrow_mut() = Some(orb);

    let page = adw::NavigationPage::builder()
        .tag("install")
        .title("Installation")
        .can_pop(false)
        .child(&toolbar)
        .build();
    core.push_page(&page);
}

/// A real installer step marks the beginning of indeterminate work.
pub(super) fn mark_working(core: &UiCore) {
    if let Some(orb) = core.install_orb.borrow().as_ref() {
        orb.set_phase(Phase::Working);
    }
}

/// Compatibility is being re-checked before the actual operation begins.
pub(super) fn mark_verifying(core: &UiCore) {
    if let Some(orb) = core.install_orb.borrow().as_ref() {
        orb.set_phase(Phase::Verifying);
    }
}

/// Stop the frame clock before swapping to the static result or returning home.
pub(super) fn finish_animation(core: &UiCore, outcome: &InstallOutcome) {
    if let Some(orb) = core.install_orb.borrow_mut().take() {
        orb.set_phase(Phase::from_outcome(outcome));
    }
}

/// The completion page shown after an operation finishes.
pub fn result_page(core: &Rc<UiCore>, outcome: &InstallOutcome) -> adw::NavigationPage {
    let (icon, title) = Phase::from_outcome(outcome)
        .indicator()
        .expect("an install outcome always has a terminal indicator");

    let status = adw::StatusPage::builder()
        .icon_name(icon)
        .title(title)
        // The summary can contain package-manager output with `<`, `&`
        // and quotes; StatusPage parses its description as markup.
        .description(crate::ui::plain(&outcome.summary))
        .build();
    if !outcome.cancelled {
        status.add_css_class(if outcome.success {
            "drop-result-success"
        } else {
            "drop-result-failure"
        });
    }

    // Live log excerpt for failures — the honest record of what happened.
    if !outcome.success
        && !outcome.cancelled
        && let Some(buffer) = core.log.borrow().clone()
    {
        let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
        if !text.trim().is_empty() {
            let view = gtk::TextView::builder()
                .editable(false)
                .cursor_visible(false)
                .monospace(true)
                .wrap_mode(gtk::WrapMode::WordChar)
                .left_margin(12)
                .right_margin(12)
                .top_margin(12)
                .bottom_margin(12)
                .build();
            view.buffer().set_text(&text);
            let scrolled = gtk::ScrolledWindow::builder()
                .child(&view)
                .min_content_height(160)
                .max_content_height(280)
                .vscrollbar_policy(gtk::PolicyType::Automatic)
                .hscrollbar_policy(gtk::PolicyType::Never)
                .build();
            scrolled.set_margin_top(16);
            status.set_child(Some(&scrolled));
        }
    }

    // Buttons: Done returns home; History opens the record.
    let buttons = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(12)
        .halign(gtk::Align::Center)
        .margin_top(16)
        .build();

    let history_button = gtk::Button::with_label("View History");
    let core_for_history = core.clone();
    history_button.connect_clicked(move |_| core_for_history.show_history());
    buttons.append(&history_button);

    let done = gtk::Button::with_label("Done");
    done.add_css_class("suggested-action");
    let core_for_done = core.clone();
    done.connect_clicked(move |_| core_for_done.goto_home());
    buttons.append(&done);

    // Append the button row below the status content.
    let wrapper = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build();
    wrapper.append(&status);
    wrapper.append(&buttons);
    wrapper.add_css_class("lg-reading-panel");
    let result = core.material.surface(&wrapper);
    result.set_halign(gtk::Align::Center);
    result.set_valign(gtk::Align::Center);
    result.set_margin_start(12);
    result.set_margin_end(12);

    adw::NavigationPage::builder()
        .tag("result")
        .title(title)
        .child(&result)
        .build()
}
