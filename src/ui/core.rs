//! Shared UI state, navigation and the event pump.
//!
//! [`UiCore`] owns the window, the navigation stack and the queue that
//! worker threads push events into. Pages are plain widget builders that
//! receive an `Rc<UiCore>` and call back into it — no page ever spawns
//! threads or performs I/O on the main loop.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;

use gtk::prelude::*;

use crate::config::AppPaths;
use crate::installer::{self, CancelToken, InstallEvent, InstallOutcome};
use crate::package::version::{VersionMatch, VersionRelation};
use crate::package::{self, InstallMethod, PackageFormat};
use crate::storage::settings::{MIN_HEIGHT, MIN_WIDTH};
use crate::storage::{HistoryStore, Settings, history};
use crate::system::SystemInfo;
use crate::ui::{self, EventSender, UiEvent};

use adw::prelude::*;

/// Everything the pages need that outlives a single navigation step.
pub struct AppState {
    pub paths: AppPaths,
    pub settings: RefCell<Settings>,
    pub system: SystemInfo,
    pub history: RefCell<HistoryStore>,
}

/// Icon of the Back control (`go-previous-symbolic`).
pub const BACK_ICON: &str = "go-previous-symbolic";
/// Tooltip of the Back control.
pub const BACK_TOOLTIP: &str = "Back";
/// Icon of the Forward control (`go-next-symbolic`).
pub const FORWARD_ICON: &str = "go-next-symbolic";
/// Tooltip of the Forward control.
pub const FORWARD_TOOLTIP: &str = "Forward";
/// Tag of the root page: Back is disabled there.
pub const ROOT_TAG: &str = "home";

/// Enable/disable a list of weakly held buttons, dropping dead entries.
fn apply_sensitivity(buttons: &mut Vec<gtk::glib::WeakRef<gtk::Button>>, sensitive: bool) {
    buttons.retain(|weak| {
        if let Some(button) = weak.upgrade() {
            button.set_sensitive(sensitive);
            true
        } else {
            false
        }
    });
}

/// Re-evaluate every live Back/Forward button against the current stack.
///
/// * Back is sensitive only when the visible page has a page below it, so
///   it is dead on the root page.
/// * Forward is sensitive only while [`UiCore::pop`] still has pages to
///   restore.
///
/// Buttons of pages that have been destroyed are pruned here, so the
/// registries never grow without bound.
pub fn update_nav_buttons(
    nav: &adw::NavigationView,
    forward_depth: usize,
    back_buttons: &mut Vec<gtk::glib::WeakRef<gtk::Button>>,
    forward_buttons: &mut Vec<gtk::glib::WeakRef<gtk::Button>>,
) {
    let can_back = nav
        .visible_page()
        .is_some_and(|page| nav.previous_page(&page).is_some());
    apply_sensitivity(back_buttons, can_back);
    apply_sensitivity(forward_buttons, forward_depth > 0);
}

/// Build the standard page header: built-in Back off, then our own
/// Back and Forward controls, then the title.
///
/// Free of [`UiCore`] so the navigation contract — which icon, which
/// tooltip, when each control is live — can be exercised directly by the
/// regression tests instead of only through a running window.
pub fn nav_header(
    back_buttons: &mut Vec<gtk::glib::WeakRef<gtk::Button>>,
    forward_buttons: &mut Vec<gtk::glib::WeakRef<gtk::Button>>,
    title: &str,
    subtitle: &str,
    on_back: Rc<dyn Fn()>,
    on_forward: Rc<dyn Fn()>,
) -> adw::HeaderBar {
    let header = adw::HeaderBar::new();
    // The built-in control would duplicate ours and cannot be disabled at
    // the root, so it is turned off for every page.
    header.set_show_back_button(false);

    let back = gtk::Button::from_icon_name(BACK_ICON);
    back.set_tooltip_text(Some(BACK_TOOLTIP));
    back.update_property(&[gtk::accessible::Property::Label(BACK_TOOLTIP)]);
    back.set_sensitive(false);
    let back_clicked = Rc::clone(&on_back);
    back.connect_clicked(move |_| back_clicked());
    header.pack_start(&back);

    let forward = gtk::Button::from_icon_name(FORWARD_ICON);
    forward.set_tooltip_text(Some(FORWARD_TOOLTIP));
    forward.update_property(&[gtk::accessible::Property::Label(FORWARD_TOOLTIP)]);
    forward.set_sensitive(false);
    let forward_clicked = Rc::clone(&on_forward);
    forward.connect_clicked(move |_| forward_clicked());
    header.pack_start(&forward);

    header.set_title_widget(Some(&adw::WindowTitle::new(title, subtitle)));

    back_buttons.push(back.downgrade());
    forward_buttons.push(forward.downgrade());
    // Both controls start dead: conservative until the caller reports the
    // real stack state through [`update_nav_buttons`].
    header
}

/// The running application shell.
pub struct UiCore {
    pub state: AppState,
    pub nav: adw::NavigationView,
    pub overlay: adw::ToastOverlay,
    pub(super) material: Rc<ui::material::Material>,
    /// Worker threads push events here (Send + Clone).
    pub sender: EventSender,
    /// Package currently shown on the details page.
    pub current: RefCell<Option<Rc<package::Inspection>>>,
    /// Cancellation handle for the running operation.
    pub cancel: RefCell<Option<CancelToken>>,
    /// Live log buffer of the progress page (set while it exists).
    pub log: RefCell<Option<gtk::TextBuffer>>,
    /// Live status label of the progress page.
    pub status: RefCell<Option<gtk::Label>>,
    /// Live cancel button of the progress page.
    pub cancel_button: RefCell<Option<gtk::Button>>,
    pub(super) install_orb: RefCell<Option<ui::orb::InstallOrb>>,
    /// Whether the running operation can actually be cancelled.
    pub cancellable: RefCell<bool>,
    /// Pages popped with Back, waiting to be re-pushed by Forward.
    forward: RefCell<Vec<adw::NavigationPage>>,
    /// Back buttons of every live page (weak, pruned as pages die).
    back_buttons: RefCell<Vec<gtk::glib::WeakRef<gtk::Button>>>,
    /// Forward buttons of every live page.
    forward_buttons: RefCell<Vec<gtk::glib::WeakRef<gtk::Button>>>,
    /// Home page's "Recent packages" group, for in-place refresh.
    pub recent: RefCell<Option<ui::home::RecentState>>,
    pub(super) home_tabs: RefCell<Option<(adw::ViewStack, ui::discover_view::DiscoverView)>>,
    inspection_generation: std::cell::Cell<u64>,
    downloaded: RefCell<Option<tempfile::NamedTempFile>>,
    pub(super) version_match: RefCell<Option<VersionMatch>>,
    appimage_prepared: RefCell<Option<crate::registry::PreparedImport>>,
    staged_package: RefCell<Option<std::sync::Arc<crate::security::staging::StagedPackage>>>,
    window: RefCell<Option<adw::ApplicationWindow>>,
    active_install: std::cell::Cell<bool>,
    handlers_busy: std::cell::Cell<bool>,
    handlers_hold: RefCell<Option<gtk::gio::ApplicationHoldGuard>>,
    /// At most one disk write is in flight; subsequent changes are coalesced.
    preferences_hold: RefCell<Option<gtk::gio::ApplicationHoldGuard>>,
    pending_preferences: RefCell<Option<Settings>>,
}

struct OutputBudget {
    remaining: usize,
    exhausted: bool,
}

impl OutputBudget {
    fn forward(&mut self, event: InstallEvent) -> Option<InstallEvent> {
        match &event {
            InstallEvent::Finished(_) => None, // Sent only after the worker exits.
            InstallEvent::Output { line, .. } => {
                if self.exhausted {
                    return None;
                }
                // Include a per-line charge to bound the cost of tiny lines.
                let charge = line.len().saturating_add(128);
                if let Some(left) = self.remaining.checked_sub(charge) {
                    self.remaining = left;
                    Some(event)
                } else {
                    self.exhausted = true;
                    Some(InstallEvent::Warning(
                        "Installer output limit reached; remaining command output is not shown."
                            .into(),
                    ))
                }
            }
            _ => Some(event),
        }
    }
}

fn install_failure(summary: String) -> InstallOutcome {
    InstallOutcome {
        success: false,
        cancelled: false,
        exit_code: None,
        summary,
    }
}

impl UiCore {
    /// Build the window, push the home page and start the event pump.
    pub fn build(app: &adw::Application) -> Rc<Self> {
        Self::build_with_paths(app, AppPaths::from_env())
    }

    /// [`UiCore::build`] with explicit XDG roots.
    ///
    /// Production passes [`AppPaths::from_env`]; the regression tests pass a
    /// temporary directory so that building a shell — which registers file
    /// handlers in the background — never touches the real profile.
    pub fn build_with_paths(app: &adw::Application, paths: AppPaths) -> Rc<Self> {
        let system = SystemInfo::detect();
        let settings = Settings::load(&paths);
        let history_store = HistoryStore::load(&paths);
        ui::settings::apply_theme(&settings);

        let ensure_handlers = settings.handlers_registered;

        let overlay = adw::ToastOverlay::new();
        let nav = adw::NavigationView::new();
        overlay.set_child(Some(&nav));

        let (width, height) = settings.window_size();
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title(crate::config::APP_NAME)
            .default_width(width)
            .default_height(height)
            .width_request(MIN_WIDTH)
            .height_request(MIN_HEIGHT)
            .content(&overlay)
            .build();

        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();

        let core = Rc::new(Self {
            state: AppState {
                paths,
                settings: RefCell::new(settings),
                system,
                history: RefCell::new(history_store),
            },
            nav,
            overlay,
            material: ui::material::Material::new(&window),
            sender,
            current: RefCell::new(None),
            cancel: RefCell::new(None),
            log: RefCell::new(None),
            status: RefCell::new(None),
            cancel_button: RefCell::new(None),
            install_orb: RefCell::new(None),
            cancellable: RefCell::new(false),
            forward: RefCell::new(Vec::new()),
            back_buttons: RefCell::new(Vec::new()),
            forward_buttons: RefCell::new(Vec::new()),
            recent: RefCell::new(None),
            home_tabs: RefCell::new(None),
            inspection_generation: std::cell::Cell::new(0),
            downloaded: RefCell::new(None),
            version_match: RefCell::new(None),
            appimage_prepared: RefCell::new(None),
            staged_package: RefCell::new(None),
            window: RefCell::new(Some(window.clone())),
            active_install: std::cell::Cell::new(false),
            handlers_busy: std::cell::Cell::new(ensure_handlers),
            handlers_hold: RefCell::new(None),
            preferences_hold: RefCell::new(None),
            pending_preferences: RefCell::new(None),
        });
        core.apply_view_preferences();
        if ensure_handlers {
            // Startup installs only DropInstall's own entries and never changes defaults.
            let paths = core.state.paths.clone();
            let sender = core.sender.clone();
            std::thread::spawn(move || {
                use crate::integration::mime;
                if let Err(error) = mime::ensure_open_with(&paths, &mime::current_exec()) {
                    tracing::warn!("could not install package handlers: {error}");
                }
                let _ = sender.send(UiEvent::StartupHandlersReady);
            });
        }
        let weak = Rc::downgrade(&core);
        window.connect_close_request(move |window| {
            let Some(core) = weak.upgrade() else {
                return gtk::glib::Propagation::Proceed;
            };
            if core.active_install.get() {
                core.toast("Wait for the operation to finish or cancel it before closing.");
                return gtk::glib::Propagation::Stop;
            }
            if core.handlers_hold.borrow().is_some() {
                core.toast("Wait for the file-association change to finish before closing.");
                return gtk::glib::Propagation::Stop;
            }
            let changed = {
                let mut settings = core.state.settings.borrow_mut();
                let (width, height) = window.default_size();
                if settings.remember_dimensions
                    && !window.is_maximized()
                    && !window.is_fullscreen()
                    && width >= MIN_WIDTH
                    && height >= MIN_HEIGHT
                    && settings.window_size() != (width, height)
                {
                    settings.window_width = width;
                    settings.window_height = height;
                    true
                } else {
                    false
                }
            };
            if changed {
                core.save_preferences();
            }
            core.inspection_generation
                .set(core.inspection_generation.get().wrapping_add(1));
            core.appimage_prepared.take();
            core.staged_package.take();
            core.downloaded.take();
            *core.window.borrow_mut() = None;
            gtk::glib::Propagation::Proceed
        });
        if let Some(toolkit) = gtk::Settings::default() {
            let weak = Rc::downgrade(&core);
            toolkit.connect_gtk_enable_animations_notify(move |_| {
                if let Some(core) = weak.upgrade() {
                    core.apply_view_preferences();
                }
            });
        }

        // Every stack change re-evaluates Back/Forward sensitivity, so the
        // buttons can never claim an action the stack cannot perform.
        let pump_nav = Rc::downgrade(&core);
        core.nav.connect_visible_page_notify(move |_| {
            if let Some(core) = pump_nav.upgrade() {
                core.refresh_nav_buttons();
            }
        });

        let home = ui::home::build(&core);
        core.push_page(&home);

        // The receiver wakes GLib only when a worker sends an event.
        let pump = Rc::downgrade(&core);
        gtk::glib::spawn_future_local(async move {
            while let Some(event) = receiver.recv().await {
                let Some(core) = pump.upgrade() else { break };
                core.handle(event);
            }
        });

        core
    }

    /// Show the main window (idempotent).
    pub fn present(&self) {
        if let Some(window) = self.window.borrow().as_ref() {
            window.present();
        }
    }

    /// The application window, for dialog parenting.
    pub fn window(&self) -> Option<adw::ApplicationWindow> {
        self.window.borrow().clone()
    }

    // --- navigation --------------------------------------------------------

    /// Tag of the visible page, when it has one.
    pub fn visible_tag(&self) -> Option<String> {
        self.nav
            .visible_page()
            .and_then(|p| p.tag())
            .map(|t| t.to_string())
    }

    /// Return to the home page.
    pub fn goto_home(&self) {
        self.forward.borrow_mut().clear();
        self.nav.pop_to_tag(ROOT_TAG);
        self.refresh_nav_buttons();
    }

    /// Pop one page off the stack (Back button behaviour).
    ///
    /// The popped page is remembered so Forward can restore it. Popping at
    /// the root is a no-op: the home page is never discarded.
    pub fn pop(&self) {
        let Some(page) = self.nav.visible_page() else {
            return;
        };
        if self.nav.previous_page(&page).is_none() {
            return;
        }
        self.forward.borrow_mut().push(page);
        self.nav.pop();
        self.refresh_nav_buttons();
    }

    /// Push the page Back just left (Forward button behaviour).
    ///
    /// No-op when nothing was popped, which is exactly when Forward is
    /// disabled.
    pub fn go_forward(&self) {
        let Some(page) = self.forward.borrow_mut().pop() else {
            return;
        };
        self.nav.push(&page);
        self.refresh_nav_buttons();
    }

    /// Push `page` as a new step, invalidating any forward history.
    pub fn push_page(&self, page: &adw::NavigationPage) {
        self.forward.borrow_mut().clear();
        self.nav.push(page);
        self.refresh_nav_buttons();
    }

    /// Re-evaluate Back/Forward sensitivity for every live page.
    ///
    /// Back is enabled only when the stack has a page below the visible
    /// one; Forward only when [`UiCore::pop`] has something to restore.
    pub fn refresh_nav_buttons(&self) {
        update_nav_buttons(
            &self.nav,
            self.forward.borrow().len(),
            &mut self.back_buttons.borrow_mut(),
            &mut self.forward_buttons.borrow_mut(),
        );
    }

    /// Whether Back and Forward are currently actionable.
    ///
    /// Every page shares one stack, so all live buttons agree; this reports
    /// that shared state as `(back, forward)`. Dead buttons left behind by
    /// destroyed pages are ignored rather than counted.
    pub fn nav_state(&self) -> (bool, bool) {
        let live = |buttons: &RefCell<Vec<gtk::glib::WeakRef<gtk::Button>>>| {
            buttons
                .borrow()
                .iter()
                .any(|weak| weak.upgrade().is_some_and(|button| button.is_sensitive()))
        };
        (live(&self.back_buttons), live(&self.forward_buttons))
    }

    /// The standard page header: Back, title, Forward.
    ///
    /// `AdwHeaderBar` renders its own Back button whenever it sits inside
    /// an `AdwNavigationView`; packing ours as well produced two arrows, and
    /// the built-in one offers no Forward counterpart and cannot be disabled
    /// at the root. It is switched off and both controls are built by
    /// [`nav_header`] so icon, tooltip and sensitivity come from one place.
    pub fn page_header(self: &Rc<Self>, title: &str, subtitle: &str) -> adw::HeaderBar {
        let on_back = Rc::clone(self);
        let on_forward = Rc::clone(self);
        let header = nav_header(
            &mut self.back_buttons.borrow_mut(),
            &mut self.forward_buttons.borrow_mut(),
            title,
            subtitle,
            Rc::new(move || on_back.pop()),
            Rc::new(move || on_forward.go_forward()),
        );
        // The page is pushed after its header exists; the push itself
        // refreshes again, but this keeps already-visible pages correct.
        self.refresh_nav_buttons();
        header
    }

    /// Push `page` unless a page with the same tag is already in the stack.
    pub fn push_unique(&self, page: adw::NavigationPage) {
        let tag = page.tag().map(|t| t.to_string());
        if let Some(tag) = tag
            && self.nav.find_page(&tag).is_some()
            && self.nav.pop_to_tag(&tag)
        {
            self.forward.borrow_mut().clear();
            self.refresh_nav_buttons();
            return;
        }
        self.push_page(&page);
    }

    /// Show a transient "working" page.
    pub fn show_loading(&self, title: &str, description: &str) {
        let status = adw::StatusPage::builder()
            .icon_name("content-loading-symbolic")
            .title(title)
            .description(ui::plain(description))
            .build();
        let spinner = gtk::Spinner::new();
        spinner.start();
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .halign(gtk::Align::Center)
            .build();
        content.append(&spinner);
        content.append(&status);
        let page = adw::NavigationPage::builder()
            .tag("loading")
            .title(title)
            .child(&content)
            .build();
        // Replace any previous loading page rather than stacking them.
        if self.visible_tag().as_deref() == Some("loading") {
            self.nav.pop();
        }
        self.push_page(&page);
    }

    /// Drop the loading page if it is on top.
    fn finish_loading(&self) {
        if self.visible_tag().as_deref() == Some("loading") {
            self.nav.pop();
        }
    }

    // --- feedback ----------------------------------------------------------

    /// Show a toast.
    pub fn toast(&self, message: &str) {
        let toast = adw::Toast::new(&ui::plain(message));
        toast.set_timeout(4);
        self.overlay.add_toast(toast);
    }

    /// Refill the home page's "Recent packages" list from the store.
    ///
    /// Clearing History must not leave stale rows on the page the user
    /// returns to, and rebuilding the navigation stack instead would throw
    /// away whatever page they are currently on.
    pub fn refresh_recent(self: &Rc<Self>) {
        let Some(state) = self.recent.borrow().clone() else {
            return;
        };
        for row in &state.rows {
            state.group.remove(row);
        }

        let rows = ui::home::recent_rows(self);
        if rows.is_empty() {
            state.group.set_visible(false);
        } else {
            state.group.set_visible(true);
            for row in &rows {
                state.group.add(row);
            }
        }

        *self.recent.borrow_mut() = Some(ui::home::RecentState {
            group: state.group,
            rows: rows
                .iter()
                .map(|row| row.clone().upcast::<gtk::Widget>())
                .collect(),
        });
    }

    // --- inspection --------------------------------------------------------

    /// Inspect a package file in the background and navigate on completion.
    pub fn open_path(self: &Rc<Self>, path: PathBuf) {
        self.inspect_path(path, None);
    }

    pub fn open_download(self: &Rc<Self>, download: tempfile::NamedTempFile) {
        self.inspect_path(download.path().to_owned(), Some(download));
    }

    pub(super) fn show_discover(&self, term: &str) {
        if self.active_install.get() {
            return;
        }
        self.goto_home();
        if let Some((tabs, view)) = self.home_tabs.borrow().as_ref() {
            tabs.set_visible_child_name("discover");
            view.search(term);
        }
    }

    fn inspect_path(self: &Rc<Self>, path: PathBuf, download: Option<tempfile::NamedTempFile>) {
        let Some(app) = self.window().and_then(|window| window.application()) else {
            return;
        };
        if self.active_install.get() {
            self.toast("Finish the current operation before opening another package.");
            return;
        }
        self.goto_home();
        self.current.take();
        self.version_match.take();
        self.appimage_prepared.take();
        self.staged_package.take();
        self.downloaded.take();
        if let Some((tabs, _)) = self.home_tabs.borrow().as_ref() {
            tabs.set_visible_child_name("install");
        }
        self.show_loading("Inspecting package", &path.display().to_string());
        let system = self.state.system.clone();
        let generation = self.inspection_generation.get().wrapping_add(1);
        self.inspection_generation.set(generation);
        let paths = self.state.paths.clone();
        let hold = app.hold();
        let task = gtk::gio::spawn_blocking(move || {
            let result = package::inspect(&path, &system)
                .map(|inspection| ui::review::prepare(inspection, &paths, &system))
                .map_err(|e| e.to_string());
            UiEvent::Inspected {
                generation,
                result: Box::new(result),
                download,
            }
        });
        let core = self.clone();
        gtk::glib::spawn_future_local(async move {
            let _hold = hold;
            let event = task.await.unwrap_or_else(|_| UiEvent::Inspected {
                generation,
                result: Box::new(Err("Inspection stopped unexpectedly.".into())),
                download: None,
            });
            core.handle(event);
        });
    }

    // --- installation ------------------------------------------------------

    /// Begin installing the package currently shown in the UI.
    pub fn start_install(self: &Rc<Self>, confirmed: bool) {
        let Some(inspection) = self.current.borrow().clone() else {
            return;
        };
        let Some(assessment) = self.version_match.borrow().clone() else {
            return;
        };
        if assessment.relation == VersionRelation::Unknown
            || !inspection.compatibility.compatible
            || (!confirmed && self.needs_confirmation())
        {
            self.toast("Review the package and installed version before proceeding.");
            return;
        }
        if self.active_install.replace(true) {
            self.toast("An operation is already running.");
            return;
        }

        match inspection.format {
            PackageFormat::AppImage => self.integrate_appimage(inspection, confirmed),
            _ => {
                let Some(staged) = self.staged_package.borrow().clone() else {
                    self.active_install.set(false);
                    self.toast("Open the package again to review its staged contents.");
                    return;
                };
                self.install_native(inspection, assessment, staged);
            }
        }
    }

    pub(super) fn state_current_package(&self, inspection: &Rc<package::Inspection>) -> bool {
        self.current
            .borrow()
            .as_ref()
            .is_some_and(|current| Rc::ptr_eq(current, inspection))
    }

    /// True when a confirmation must be shown first.
    pub fn needs_confirmation(&self) -> bool {
        let settings = self.state.settings.borrow();
        settings.confirm_all_installs
            || self
                .current
                .borrow()
                .as_ref()
                .is_some_and(|value| matches!(value.method, InstallMethod::FlatpakUser))
            || self
                .version_match
                .borrow()
                .as_ref()
                .is_some_and(|assessment| {
                    matches!(
                        assessment.relation,
                        VersionRelation::Upgrade
                            | VersionRelation::Same
                            | VersionRelation::Downgrade
                    )
                })
            || (settings.confirm_privileged
                && matches!(
                    self.current.borrow().as_ref().map(|i| &i.method),
                    Some(InstallMethod::Native { .. })
                ))
    }

    fn install_native(
        self: &Rc<Self>,
        inspection: Rc<package::Inspection>,
        assessment: VersionMatch,
        staged: std::sync::Arc<crate::security::staging::StagedPackage>,
    ) {
        let system = self.state.system.clone();
        let sender = self.sender.clone();
        let cancel = CancelToken::new();
        *self.cancel.borrow_mut() = Some(cancel.clone());
        *self.cancellable.borrow_mut() = true;

        ui::progress::push(self, &inspection);
        std::thread::spawn(move || {
            let _ = sender.send(UiEvent::InstallVerification(
                "Checking package compatibility…",
            ));
            let prepare = || {
                if ui::review::classify(&staged.inspection) != assessment {
                    return Err("The installed version changed or could not be confirmed. Open the package again.".into());
                }
                let spec = installer::resolve_reviewed_spec(
                    &staged.inspection,
                    &system,
                    assessment.relation,
                )
                .map_err(|error| error.to_string())?;
                Ok(spec)
            };
            let spec = match prepare() {
                Ok(operation) => operation,
                Err(message) => {
                    let _ = sender.send(UiEvent::Install(InstallEvent::Finished(install_failure(
                        message,
                    ))));
                    return;
                }
            };
            let (tx, rx) = mpsc::channel();
            let handle = std::thread::spawn(move || installer::execute(&spec, &cancel, tx));
            let mut budget = OutputBudget {
                remaining: 2 * 1024 * 1024,
                exhausted: false,
            };
            for event in rx {
                if let Some(event) = budget.forward(event) {
                    let _ = sender.send(UiEvent::Install(event));
                }
            }
            let outcome = handle.join().unwrap_or_else(|_| {
                install_failure("Installation worker stopped unexpectedly.".into())
            });
            drop(staged);
            let _ = sender.send(UiEvent::Install(InstallEvent::Finished(outcome)));
        });
    }

    fn integrate_appimage(self: &Rc<Self>, inspection: Rc<package::Inspection>, confirmed: bool) {
        let Some(prepared) = self.appimage_prepared.take() else {
            self.active_install.set(false);
            self.toast("Open the AppImage again to review the current installed version.");
            return;
        };
        let sender = self.sender.clone();
        let paths = self.state.paths.clone();
        let preferences = self.state.settings.borrow().clone();
        *self.cancellable.borrow_mut() = false;
        *self.cancel.borrow_mut() = None;
        ui::progress::push(self, &inspection);
        std::thread::spawn(move || {
            let _ = sender.send(UiEvent::InstallVerification(
                "Checking the managed AppImage registry…",
            ));
            let options = crate::registry::ImportOptions {
                storage_dir: preferences.appimage_directory,
                launcher: preferences.appimage_launcher,
                icon: preferences.appimage_icon,
                replace: confirmed,
            };
            let outcome = match crate::registry::commit(&paths, prepared, options) {
                Ok(record) => {
                    if preferences.appimage_refresh && record.desktop_file.is_some() {
                        crate::integration::mime::refresh_desktop_database(&paths);
                    }
                    InstallOutcome {
                        success: true,
                        cancelled: false,
                        exit_code: Some(0),
                        summary: format!("“{}” is managed by DropInstall.", record.name),
                    }
                }
                Err(error) => install_failure(error.to_string()),
            };
            let _ = sender.send(UiEvent::Install(InstallEvent::Finished(outcome)));
        });
    }

    pub(super) fn begin_management(&self) -> bool {
        if self.active_install.replace(true) {
            self.toast("Finish the current operation first.");
            return false;
        }
        true
    }

    pub(super) fn end_management(&self) {
        self.active_install.set(false);
    }

    /// Cancel the running operation, if it is cancellable.
    pub fn cancel_install(&self) {
        if let Some(token) = self.cancel.borrow().as_ref()
            && *self.cancellable.borrow()
        {
            token.cancel();
            if let Some(status) = self.status.borrow().as_ref() {
                status.set_text("Cancelling…");
            }
        }
    }

    // --- event pump --------------------------------------------------------

    fn handle(self: &Rc<Self>, event: UiEvent) {
        match event {
            UiEvent::Inspected {
                generation,
                result,
                download,
            } => {
                if generation != self.inspection_generation.get()
                    || self.visible_tag().as_deref() != Some("loading")
                {
                    return;
                }
                self.finish_loading();
                match *result {
                    Ok(review) => {
                        let inspection = Rc::new(review.inspection);
                        *self.downloaded.borrow_mut() = download;
                        *self.current.borrow_mut() = Some(inspection.clone());
                        *self.version_match.borrow_mut() = Some(review.version);
                        *self.appimage_prepared.borrow_mut() = review.appimage;
                        *self.staged_package.borrow_mut() = review.staged.map(std::sync::Arc::new);
                        let page = ui::details::build_reviewed(
                            self,
                            &inspection,
                            review.problem.as_deref(),
                        );
                        self.push_page(&page);
                    }
                    Err(message) => self.toast(&format!("Cannot open package: {message}")),
                }
            }
            UiEvent::Notice(message) => self.toast(&message),
            UiEvent::StartupHandlersReady => self.handlers_busy.set(false),
            UiEvent::HandlersChanged(result) => {
                self.handlers_busy.set(false);
                self.handlers_hold.take();
                match result {
                    Ok((enabled, message)) => {
                        self.state.settings.borrow_mut().handlers_registered = enabled;
                        self.save_preferences();
                        self.toast(&message);
                    }
                    Err(error) => {
                        self.toast(&format!("Could not change file associations: {error}"))
                    }
                }
            }
            UiEvent::PreferencesSaved(result) => {
                if let Err(message) = result {
                    self.toast(&format!("Could not save preferences: {message}"));
                }
                if let Some(settings) = self.pending_preferences.take() {
                    self.write_preferences(settings);
                } else {
                    self.preferences_hold.take();
                }
            }
            UiEvent::InstallVerification(step) => {
                ui::progress::mark_verifying(self);
                if let Some(status) = self.status.borrow().as_ref() {
                    status.set_text(step);
                }
                self.append_log(&format!("• {step}\n"));
            }
            UiEvent::Install(InstallEvent::Step(step)) => {
                ui::progress::mark_working(self);
                if let Some(status) = self.status.borrow().as_ref() {
                    status.set_text(&step);
                }
                self.append_log(&format!("• {step}\n"));
            }
            UiEvent::Install(InstallEvent::Output { line, .. }) => {
                self.append_log(&format!("{line}\n"));
            }
            UiEvent::Install(InstallEvent::Warning(message)) => {
                self.append_log(&format!("warning: {message}\n"));
            }
            UiEvent::Install(InstallEvent::Finished(outcome)) => {
                self.finish_install(outcome);
            }
        }
    }

    fn append_log(&self, text: &str) {
        if let Some(buffer) = self.log.borrow().as_ref() {
            let mut iter = buffer.end_iter();
            buffer.insert(&mut iter, text);
        }
    }

    /// Record the outcome honestly and show the result page.
    fn finish_install(self: &Rc<Self>, outcome: InstallOutcome) {
        ui::progress::finish_animation(self, &outcome);
        let inspection = self.current.borrow().clone();
        *self.cancel.borrow_mut() = None;
        self.active_install.set(false);
        let settings = self.state.settings.borrow().clone();
        if settings.notifications
            && !outcome.cancelled
            && if outcome.success {
                settings.notify_success
            } else {
                settings.notify_failure
            }
            && let Some(app) = self.window().and_then(|window| window.application())
        {
            let notification = gtk::gio::Notification::new(if outcome.success {
                "Installation completed"
            } else {
                "Installation failed"
            });
            // Package-manager output and filesystem paths stay inside the app.
            notification.set_body(Some("Open DropInstall for details."));
            app.send_notification(Some("installation-result"), &notification);
        }

        let keep_history = self.state.settings.borrow().keep_history;
        if keep_history && let Some(inspection) = inspection.as_ref() {
            let action = if outcome.cancelled {
                history::Action::Cancelled
            } else if outcome.success {
                match inspection.format {
                    PackageFormat::AppImage => history::Action::Integrated,
                    _ => history::Action::Installed,
                }
            } else {
                history::Action::Failed
            };
            let method = match &inspection.method {
                InstallMethod::Native { manager } => manager.clone(),
                InstallMethod::AppImageIntegration => "AppImage integration".to_string(),
                InstallMethod::FlatpakUser => "Flatpak (user)".to_string(),
                InstallMethod::Unsupported { reason } => reason.clone(),
            };
            let entry = history::entry(
                action,
                inspection
                    .metadata
                    .name
                    .clone()
                    .unwrap_or_else(|| inspection.file_name.clone()),
                inspection.file_name.clone(),
                Some(inspection.path.clone()),
                inspection.format,
                inspection.size,
                method,
                outcome.summary.clone(),
            );
            if let Err(e) = self.state.history.borrow_mut().record(entry) {
                tracing::warn!("could not record history: {e}");
            }
            // Keep the home page's "Recent packages" in step with the file.
            self.refresh_recent();
        }

        // Swap the progress page for the result page (or return home when
        // the user asked to skip it).
        if self.visible_tag().as_deref() == Some("install") {
            self.nav.pop();
        }
        let skip_result = outcome.success && settings.close_after_install;
        if skip_result {
            self.goto_home();
            self.toast(&outcome.summary);
        } else {
            let page = ui::progress::result_page(self, &outcome);
            self.push_page(&page);
        }
        if outcome.success
            && let Some(window) = self.window()
        {
            if settings.close_window_after_install {
                window.close();
            } else if settings.minimize_after_install {
                window.minimize();
            }
        }
    }

    // --- misc --------------------------------------------------------------

    /// Open the history page (always above home).
    pub fn show_history(self: &Rc<Self>) {
        self.goto_home();
        let page = ui::history::build(self);
        self.push_page(&page);
    }

    /// Open the settings page (always above home).
    pub fn show_settings(self: &Rc<Self>) {
        self.goto_home();
        let page = ui::settings::build(self);
        self.push_page(&page);
    }

    pub fn show_gallery(self: &Rc<Self>) {
        self.push_unique(ui::gallery::build(self));
    }

    /// Serialize explicit updates with the app's initial desktop setup.
    pub(super) fn change_handlers(
        &self,
        change: impl FnOnce(AppPaths) -> Result<(bool, String), String> + Send + 'static,
    ) {
        if self.handlers_busy.get() {
            self.toast("A file-association operation is still running.");
            return;
        }
        if let Some(app) = self.window().and_then(|window| window.application()) {
            self.handlers_busy.set(true);
            *self.handlers_hold.borrow_mut() = Some(app.hold());
            let paths = self.state.paths.clone();
            let sender = self.sender.clone();
            std::thread::spawn(move || {
                let _ = sender.send(UiEvent::HandlersChanged(change(paths)));
            });
        }
    }

    /// Restore preferences without re-registering file handlers or clearing History.
    pub fn reset_preferences(&self) {
        self.state.settings.borrow_mut().reset_preferences();
        if let Some(window) = self.window() {
            let (width, height) = self.state.settings.borrow().window_size();
            window.set_default_size(width, height);
        }
        self.save_settings();
    }

    pub fn motion_enabled(&self) -> bool {
        let toolkit_animations =
            gtk::Settings::default().is_none_or(|toolkit| toolkit.is_gtk_enable_animations());
        self.state
            .settings
            .borrow()
            .motion_enabled(toolkit_animations)
    }

    fn apply_view_preferences(&self) {
        let motion = self.motion_enabled();
        self.nav.set_animate_transitions(motion);
        self.material
            .update(self.state.settings.borrow().glass_opacity, motion);
        if let Some(window) = self.window() {
            if self.state.settings.borrow().compact {
                window.add_css_class("drop-compact");
            } else {
                window.remove_css_class("drop-compact");
            }
        }
    }

    /// Apply visual preferences immediately and queue persistence off the GTK thread.
    pub fn save_settings(&self) {
        ui::settings::apply_theme(&self.state.settings.borrow());
        self.save_preferences();
    }

    /// Persist the latest preferences without changing a gallery preview.
    pub fn save_preferences(&self) {
        self.apply_view_preferences();
        let settings = self.state.settings.borrow().clone();
        if self.preferences_hold.borrow().is_some() {
            *self.pending_preferences.borrow_mut() = Some(settings);
            return;
        }
        if let Some(app) = self.window().and_then(|window| window.application()) {
            *self.preferences_hold.borrow_mut() = Some(app.hold());
            self.write_preferences(settings);
        }
    }

    fn write_preferences(&self, settings: Settings) {
        let paths = self.state.paths.clone();
        let sender = self.sender.clone();
        std::thread::spawn(move || {
            let result = settings.save(&paths).map_err(|error| error.to_string());
            let _ = sender.send(UiEvent::PreferencesSaved(result));
        });
    }

    /// Format a byte count for display.
    pub fn size_label(bytes: u64) -> String {
        crate::utils::filesystem::human_size(bytes)
    }
}

#[cfg(test)]
mod audit_tests {
    use super::*;

    #[test]
    fn installer_output_budget_warns_once_and_keeps_lifecycle_events() {
        let output = || InstallEvent::Output {
            stderr: false,
            line: "hello".into(),
        };
        let mut budget = OutputBudget {
            remaining: 133,
            exhausted: false,
        };
        assert!(matches!(
            budget.forward(output()),
            Some(InstallEvent::Output { .. })
        ));
        assert!(matches!(
            budget.forward(output()),
            Some(InstallEvent::Warning(_))
        ));
        assert!(budget.forward(output()).is_none());
        assert!(matches!(
            budget.forward(InstallEvent::Step("done".into())),
            Some(InstallEvent::Step(_))
        ));
    }
}
