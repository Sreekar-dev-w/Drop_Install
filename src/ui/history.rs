//! History page: an honest record of what DropInstall did.

use std::rc::Rc;

use adw::prelude::*;
use gtk::accessible::Property;

use crate::storage::HistoryEntry;
use crate::storage::history::Action;
use crate::ui::core::UiCore;

/// Build the history page.
pub fn build(core: &Rc<UiCore>) -> adw::NavigationPage {
    let toolbar = adw::ToolbarView::new();

    let header = core.page_header("History", "");

    let entries: Vec<HistoryEntry> = {
        let mut all: Vec<HistoryEntry> = core
            .state
            .history
            .borrow()
            .newest_first()
            .into_iter()
            .cloned()
            .collect();
        all.truncate(200);
        all
    };

    if !entries.is_empty() {
        let clear = gtk::Button::from_icon_name("user-trash-symbolic");
        clear.add_css_class("flat");
        clear.set_tooltip_text(Some("Clear history"));
        clear.update_property(&[Property::Label("Clear history")]);
        let core = core.clone();
        clear.connect_clicked(move |_| {
            confirm_clear(&core, |core| core.show_history());
        });
        header.pack_end(&clear);
    }

    toolbar.add_top_bar(&header);

    if entries.is_empty() {
        let empty = adw::StatusPage::builder()
            .icon_name("document-open-recent-symbolic")
            .title("No installation history yet.")
            .description("Installed and integrated packages will be listed here.")
            .css_classes(["compact", "dropinstall-history-empty"])
            .build();
        toolbar.set_content(Some(&empty));
    } else {
        let list = gtk::ListBox::builder()
            .css_classes(["boxed-list", "dropinstall-history-list"])
            .selection_mode(gtk::SelectionMode::None)
            .margin_top(12)
            .margin_bottom(16)
            .margin_start(16)
            .margin_end(16)
            .valign(gtk::Align::Start)
            .build();
        for entry in &entries {
            list.append(&entry_row(entry));
        }
        let clamp = adw::Clamp::builder()
            .maximum_size(640)
            .tightening_threshold(560)
            .child(&list)
            .build();
        let scrolled = gtk::ScrolledWindow::builder()
            .child(&clamp)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .build();
        toolbar.set_content(Some(&scrolled));
    }

    adw::NavigationPage::builder()
        .tag("history")
        .title("History")
        .child(&toolbar)
        .build()
}

/// One history entry as a row, with full-width space for its detail text.
fn entry_row(entry: &HistoryEntry) -> gtk::ListBoxRow {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 3);
    content.set_margin_start(12);
    content.set_margin_end(12);
    content.set_margin_top(8);
    content.set_margin_bottom(8);

    let heading = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let name = gtk::Label::builder()
        .label(&entry.package_name)
        .css_classes(["heading"])
        .xalign(0.0)
        .hexpand(true)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .build();
    heading.append(&name);

    let badge = gtk::Label::builder()
        .label(entry.action.label())
        .css_classes(["caption-heading", "dropinstall-history-badge"])
        .valign(gtk::Align::Start)
        .build();
    badge.add_css_class(match entry.action {
        Action::Installed | Action::Integrated => "success",
        Action::Failed => "error",
        Action::Cancelled => "warning",
        Action::Uninstalled => "accent",
    });
    heading.append(&badge);

    if entry.path.as_ref().is_some_and(|path| path.exists()) {
        let file = gtk::Image::from_icon_name("folder-download-symbolic");
        file.set_valign(gtk::Align::Start);
        file.update_property(&[Property::Label("Package file available")]);
        heading.append(&file);
    }
    content.append(&heading);

    let when = entry.when();
    let detail = [when.as_str(), entry.method.as_str(), entry.detail.as_str()]
        .into_iter()
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    content.append(
        &gtk::Label::builder()
            .label(detail)
            .css_classes(["dim-label"])
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .build(),
    );

    let row = gtk::ListBoxRow::builder()
        .child(&content)
        .activatable(false)
        .selectable(false)
        .build();
    if let Some(path) = &entry.path {
        row.set_tooltip_text(Some(&path.display().to_string()));
    }
    row
}

/// Confirm before wiping the record.
///
/// `refresh` runs after a successful clear so each caller can restore the
/// view it was on: the History page rebuilds itself, Settings stays put.
/// Only `history.json` is written — installed applications, AppImage
/// integrations, desktop entries and icons are never touched.
///
/// Returns the dialog so callers (and the regression tests) can inspect or
/// drive it; production simply presents it.
pub fn confirm_clear(
    core: &Rc<UiCore>,
    refresh: impl Fn(&Rc<UiCore>) + 'static,
) -> adw::MessageDialog {
    let dialog = adw::MessageDialog::builder()
        .heading("Clear history?")
        .body("All recorded installations and integrations will be removed from this computer. Installed applications are not affected.")
        .build();
    dialog.add_response("cancel", "Cancel");
    dialog.add_response("clear", "Clear");
    dialog.set_response_appearance("clear", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");

    let core_rc = core.clone();
    dialog.connect_response(None, move |_, response| {
        if response != "clear" {
            return;
        }
        if let Err(e) = core_rc.state.history.borrow_mut().clear() {
            core_rc.toast(&format!("Could not clear history: {e}"));
            return;
        }
        core_rc.toast("History cleared");
        // The store is empty in memory and on disk; make the page the user
        // is looking at say so immediately, and drop the stale rows the
        // home page still holds.
        core_rc.refresh_recent();
        refresh(&core_rc);
    });
    if let Some(window) = core.window() {
        dialog.set_transient_for(Some(&window));
    }
    dialog.present();
    dialog
}
