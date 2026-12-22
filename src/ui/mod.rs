//! GTK4 + libadwaita user interface.
//!
//! The UI is a thin shell over the library: every decision (detection,
//! compatibility, command construction, integration) happens in the lib
//! where it is testable. Pages push [`UiEvent`]s through a queue that the
//! main loop drains, so worker threads never touch GTK directly.

pub mod core;
pub mod details;
mod discover_view;
pub mod gallery;
pub mod glass;
pub mod history;
pub mod home;
mod installed_view;
mod material;
mod orb;
pub mod progress;
mod review;
pub mod settings;
pub mod theme;

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use crate::config::APP_ID;

/// Events flowing from worker threads into the GTK main loop.
pub enum UiEvent {
    /// Background inspection finished.
    Inspected {
        generation: u64,
        result: Box<Result<review::Review, String>>,
        download: Option<tempfile::NamedTempFile>,
    },
    /// Progress update from an installation.
    Install(crate::installer::InstallEvent),
    /// A worker started a real pre-install compatibility or metadata check.
    InstallVerification(&'static str),
    /// Informational notice (toast).
    Notice(String),
    /// The serialized preferences writer has finished a write.
    PreferencesSaved(Result<(), String>),
    /// The initial desktop handler setup completed; no preference changed.
    StartupHandlersReady,
    /// An explicitly requested file-association change completed.
    HandlersChanged(Result<(bool, String), String>),
}

/// An `AdwActionRow` that renders both lines as plain text.
///
/// `AdwPreferencesRow:use-markup` defaults to `TRUE`, so title and
/// subtitle are parsed as Pango markup. Package metadata routinely
/// contains `<name@example.com>` and friends, which GTK refuses to
/// parse — and the property has to be in effect *before* the text is
/// set, so it is applied during construction and the text afterwards.
pub fn plain_row(title: &str, subtitle: &str) -> adw::ActionRow {
    let row = adw::ActionRow::builder().use_markup(false).build();
    row.set_title(title);
    row.set_subtitle(subtitle);
    row
}

/// Escape text for libadwaita widgets that parse Pango markup.
///
/// `AdwStatusPage:description`, `AdwToast:title` and `AdwBanner:title`
/// are markup by default, and package metadata routinely contains `<`,
/// `&` and `@` that would otherwise make GTK refuse to render them.
pub fn plain(text: &str) -> gtk::glib::GString {
    gtk::glib::markup_escape_text(text)
}

/// Sender half of the event channel: `Send + Clone`, handed to workers.
pub type EventSender = tokio::sync::mpsc::UnboundedSender<UiEvent>;

/// Run the GUI. Returns the process exit code.
pub fn run(initial_files: Vec<PathBuf>) -> i32 {
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gtk::gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();

    // Files parsed by clap in `main`, used as a fallback when GApplication
    // hands us a command line we cannot parse (and by the first instance).
    let fallback_files = Rc::new(initial_files);

    // The single shared UI instance, created on first use.
    let ui: Rc<RefCell<Option<Rc<core::UiCore>>>> = Rc::new(RefCell::new(None));

    {
        let ui = ui.clone();
        app.connect_activate(move |app| {
            let mut slot = ui.borrow_mut();
            if slot.as_ref().is_none_or(|core| core.window().is_none()) {
                *slot = Some(core::UiCore::build(app));
            }
            if let Some(core) = slot.as_ref() {
                core.present();
            }
        });
    }

    {
        let ui = ui.clone();
        let fallback_files = fallback_files.clone();
        app.connect_command_line(move |app, cmdline| {
            let files = parse_files(cmdline).unwrap_or_else(|| (*fallback_files).clone());

            let core = {
                let mut slot = ui.borrow_mut();
                if slot.as_ref().is_none_or(|core| core.window().is_none()) {
                    *slot = Some(core::UiCore::build(app));
                }
                slot.as_ref().expect("UI just created").clone()
            };
            core.present();
            for file in files {
                core.open_path(file);
            }
            glib::ExitCode::SUCCESS
        });
    }

    // Sanitised argv: our own flags were handled (or exited) in `main`, so
    // only the program name and file paths reach GApplication. `--` stops
    // any option parsing from swallowing paths that begin with a dash.
    let mut argv: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if argv.len() > 1
        && argv[1..]
            .iter()
            .any(|a| a.to_string_lossy().starts_with('-'))
    {
        argv.insert(1, "--".into());
    }

    let code = app.run_with_args_os(&argv);
    i32::from(code)
}

/// Extract package files from a GApplication command line.
fn parse_files(cmdline: &gtk::gio::ApplicationCommandLine) -> Option<Vec<PathBuf>> {
    let mut argv: Vec<std::ffi::OsString> = cmdline.arguments();
    if argv.is_empty() {
        return None;
    }
    argv.remove(0); // program name
    if argv.first().is_some_and(|a| a == "--") {
        argv.remove(0);
    }
    if argv.is_empty() {
        return Some(Vec::new());
    }

    let mut with_name = vec![std::ffi::OsString::from("dropinstall")];
    with_name.extend(argv);
    match <crate::arguments::Arguments as clap::Parser>::try_parse_from(with_name) {
        Ok(args) => Some(args.files),
        Err(_) => None, // fall back to the clap-parsed list from main()
    }
}
