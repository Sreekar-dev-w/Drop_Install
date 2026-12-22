//! Explicit, cancellable discovery requests and read-only source previews.

use std::cell::{Cell, RefCell};
use std::future::{Future, poll_fn};
use std::pin::pin;
use std::rc::{Rc, Weak};
use std::task::Poll;

use adw::prelude::*;
use gtk::{accessible::Property, glib};
use tokio::sync::oneshot;

use crate::discovery::{AurPackage, DiscoveryClient, FlathubApp, GitHubAsset, GitHubRelease};
use crate::ui::core::UiCore;

pub struct DiscoverView {
    pub widget: gtk::Widget,
    state: Rc<ViewState>,
}

impl DiscoverView {
    /// Prefill and submit the search explicitly requested by Package details.
    pub fn search(&self, term: &str) {
        self.state.query.set_text(term);
        self.state.search_apps();
    }
}

struct ViewState {
    core: Weak<UiCore>,
    query: gtk::SearchEntry,
    repository: gtk::Entry,
    app_results: gtk::Box,
    release_results: gtk::Box,
    status: gtk::Label,
    spinner: gtk::Spinner,
    cancel: gtk::Button,
    generation: Cell<u64>,
    pending: RefCell<Option<oneshot::Sender<()>>>,
}

pub fn build(core: &Rc<UiCore>, toolbar: &adw::ToolbarView) -> DiscoverView {
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(16)
        .margin_top(16)
        .margin_bottom(16)
        .margin_start(16)
        .margin_end(16)
        .build();

    let query = gtk::SearchEntry::builder()
        .placeholder_text("Application name")
        .hexpand(true)
        .build();
    query.update_property(&[Property::Label("Application name for Flathub and AUR")]);
    let search = gtk::Button::with_label("Search");
    search.add_css_class("suggested-action");
    search.set_sensitive(false);

    let repository = gtk::Entry::builder()
        .placeholder_text("https://github.com/owner/repository")
        .hexpand(true)
        .build();
    repository.update_property(&[Property::Label("GitHub repository URL")]);
    let load = gtk::Button::with_label("Load releases");
    load.set_sensitive(false);

    let apps_search = search_controls(
        "Flathub and AUR",
        "Search Flathub and the Arch User Repository by application name.",
        &query,
        &search,
    );
    let github_search = search_controls(
        "GitHub",
        "Paste a public GitHub repository URL to find Linux packages. Loading releases does not download the packages.",
        &repository,
        &load,
    );
    for controls in [&apps_search, &github_search] {
        controls.add_css_class("lg-reading-panel");
        content.append(&core.material.surface(controls));
    }

    let status_line = gtk::Box::builder()
        .spacing(8)
        .margin_start(16)
        .margin_end(16)
        .margin_top(8)
        .margin_bottom(8)
        .build();
    let spinner = gtk::Spinner::new();
    spinner.set_visible(false);
    status_line.append(&spinner);
    let status_region = gtk::Box::builder()
        .accessible_role(gtk::AccessibleRole::Status)
        .hexpand(true)
        .build();
    let status = text_label("No requests are sent until you search or load releases.");
    status.add_css_class("dim-label");
    status.set_hexpand(true);
    status_region.append(&status);
    status_line.append(&status_region);
    let cancel = gtk::Button::with_label("Cancel request");
    cancel.set_valign(gtk::Align::Center);
    cancel.set_visible(false);
    status_line.append(&cancel);

    let app_results = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.append(&app_results);
    let release_results = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.append(&release_results);
    let clamp = adw::Clamp::builder()
        .maximum_size(700)
        .tightening_threshold(580)
        .child(&content)
        .build();
    let scrolled = gtk::ScrolledWindow::builder()
        .child(&clamp)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .build();
    let root = adw::ToolbarView::builder()
        .extend_content_to_bottom_edge(true)
        .bottom_bar_style(adw::ToolbarStyle::Flat)
        .content(&scrolled)
        .build();
    let footer = gtk::Box::new(gtk::Orientation::Vertical, 4);
    footer.add_css_class("lg-layout");
    let status_glass = core.material.surface(&status_line);
    status_glass.add_css_class("lg-pill");
    status_glass.set_margin_start(16);
    status_glass.set_margin_end(16);
    status_glass.set_backdrop(&scrolled);
    footer.append(&status_glass);
    let outer_bar_reservation = gtk::Box::new(gtk::Orientation::Vertical, 0);
    toolbar
        .bind_property(
            "bottom-bar-height",
            &outer_bar_reservation,
            "height-request",
        )
        .sync_create()
        .build();
    footer.append(&outer_bar_reservation);
    root.add_bottom_bar(&footer);
    super::material::reserve_bar_space(toolbar, &content, Some(12), None);
    super::material::reserve_bar_space(&root, &content, None, Some(12));
    let state = Rc::new(ViewState {
        core: Rc::downgrade(core),
        query,
        repository,
        app_results,
        release_results,
        status,
        spinner,
        cancel,
        generation: Cell::new(0),
        pending: RefCell::new(None),
    });

    let weak = Rc::downgrade(&state);
    search.connect_clicked(move |_| {
        if let Some(state) = weak.upgrade() {
            state.search_apps();
        }
    });
    let weak = Rc::downgrade(&state);
    state.query.connect_changed(move |entry| {
        search.set_sensitive(!entry.text().trim().is_empty());
        if let Some(state) = weak.upgrade() {
            clear(&state.app_results);
            state.cancel_request();
        }
    });
    let weak = Rc::downgrade(&state);
    state.query.connect_activate(move |_| {
        if let Some(state) = weak.upgrade() {
            state.search_apps();
        }
    });
    let weak = Rc::downgrade(&state);
    load.connect_clicked(move |_| {
        if let Some(state) = weak.upgrade() {
            state.load_releases();
        }
    });
    let weak = Rc::downgrade(&state);
    state.repository.connect_changed(move |entry| {
        load.set_sensitive(!entry.text().trim().is_empty());
        if let Some(state) = weak.upgrade() {
            clear(&state.release_results);
            state.cancel_request();
        }
    });
    let weak = Rc::downgrade(&state);
    state.repository.connect_activate(move |_| {
        if let Some(state) = weak.upgrade() {
            state.load_releases();
        }
    });
    let weak = Rc::downgrade(&state);
    state.cancel.connect_clicked(move |_| {
        if let Some(state) = weak.upgrade() {
            state.cancel_request();
        }
    });
    // The root owns the state while it lives, even if the DiscoverView wrapper
    // has been dropped. The core and children use weak signal captures.
    let unmap_state = Rc::clone(&state);
    root.connect_unmap(move |_| unmap_state.cancel_request());

    DiscoverView {
        widget: root.upcast(),
        state,
    }
}

impl ViewState {
    fn search_apps(self: &Rc<Self>) {
        let term = self.query.text().trim().to_owned();
        if term.is_empty() {
            return;
        }
        clear(&self.app_results);
        clear(&self.release_results);
        let arch = self.core.upgrade().is_some_and(|core| {
            core.state.system.distro.family == crate::system::distro::DistroFamily::Arch
        });
        self.start(
            "Searching application sources…",
            move || async move {
                let client = new_client()?;
                let aur_client = client.clone();
                let aur_term = term.clone();
                let aur = arch
                    .then(|| tokio::spawn(async move { aur_client.search_aur(&aur_term).await }));
                let github_client = client.clone();
                let github_term = term.clone();
                let github =
                    tokio::spawn(
                        async move { github_client.github_repositories(&github_term).await },
                    );
                let flathub = client
                    .search_flathub(&term)
                    .await
                    .map_err(|error| error.to_string());
                let aur = if let Some(aur) = aur {
                    Some(
                        aur.await
                            .map_err(|_| "The AUR request stopped unexpectedly.".to_owned())?
                            .map_err(|error| error.to_string()),
                    )
                } else {
                    None
                };
                let github = github
                    .await
                    .map_err(|_| "The GitHub request stopped unexpectedly.".to_owned())?
                    .map_err(|error| error.to_string());
                Ok((flathub, aur, github))
            },
            |state, (flathub, aur, github)| {
                state.status.set_label("Search complete.");
                state.show_flathub(flathub);
                if let Some(aur) = aur {
                    state.show_aur(aur);
                }
                state.show_github_candidates(github);
            },
        );
    }

    fn show_flathub(self: &Rc<Self>, apps: Result<Vec<FlathubApp>, String>) {
        let section = result_section(&self.app_results, "Flathub results");
        let apps = match apps {
            Ok(apps) if !apps.is_empty() => apps,
            Ok(_) => {
                section.append(&text_label("No matching Flathub apps."));
                return;
            }
            Err(error) => {
                section.append(&text_label(&error));
                return;
            }
        };
        let list = result_list(&section);
        for app in apps {
            let details = app.summary.as_ref().map_or_else(
                || app.app_id.clone(),
                |summary| format!("{}\n{summary}", app.app_id),
            );
            let actions = result_row(&list, &app.name, &details);
            actions.append(&source_link("View on Flathub", &app.name, &app.page_url));
            let download = gtk::Button::with_label("Download and review");
            let weak = Rc::downgrade(self);
            download.connect_clicked(move |_| {
                let Some(state) = weak.upgrade() else { return };
                let id = app.app_id.clone();
                state.start(
                    "Downloading Flathub reference…",
                    move || async move {
                        DiscoveryClient::new()
                            .map_err(|error| error.to_string())?
                            .download_flathub_ref(&id)
                            .await
                            .map_err(|error| error.to_string())
                    },
                    |state, file| {
                        state.status.set_label("Download complete.");
                        if let Some(core) = state.core.upgrade() {
                            core.open_download(file);
                        }
                    },
                );
            });
            actions.append(&download);
        }
    }

    fn show_github_candidates(self: &Rc<Self>, results: Result<Vec<String>, String>) {
        let section = result_section(&self.app_results, "GitHub repository candidates");
        let urls = match results {
            Ok(urls) if urls.is_empty() => {
                section.append(&text_label("No matching public repositories."));
                return;
            }
            Ok(urls) => urls,
            Err(error) => {
                section.append(&text_label(&error));
                return;
            }
        };
        let list = result_list(&section);
        for url in urls {
            let label = url.trim_start_matches("https://github.com/");
            let actions = result_row(
                &list,
                label,
                "Check the publisher before downloading a release.",
            );
            let releases = gtk::Button::with_label("Find releases");
            let weak = Rc::downgrade(self);
            releases.connect_clicked(move |_| {
                if let Some(state) = weak.upgrade() {
                    state.repository.set_text(&url);
                    state.load_releases();
                }
            });
            actions.append(&releases);
        }
    }

    fn show_aur(self: &Rc<Self>, packages: Result<Vec<AurPackage>, String>) {
        let section = result_section(&self.app_results, "AUR results (community packages)");
        let packages = match packages {
            Ok(packages) if !packages.is_empty() => packages,
            Ok(_) => {
                section.append(&text_label("No matching AUR packages."));
                return;
            }
            Err(error) => {
                section.append(&text_label(&error));
                return;
            }
        };
        let list = result_list(&section);
        for package in packages {
            let maintainer = package.maintainer.as_deref().unwrap_or("Unmaintained");
            let outdated = if package.out_of_date {
                " · Flagged out of date"
            } else {
                ""
            };
            let mut details = format!(
                "{} · Maintainer: {maintainer} · Votes: {}{outdated}",
                package.version, package.votes,
            );
            if let Some(description) = &package.description {
                details.push('\n');
                details.push_str(description);
            }
            let actions = result_row(&list, &package.name, &details);
            let inspect = gtk::Button::with_label("Inspect PKGBUILD");
            inspect.update_property(&[Property::Label(&format!(
                "Inspect PKGBUILD for {}",
                package.name
            ))]);
            actions.append(&inspect);
            actions.append(&source_link(
                "View on AUR",
                &package.name,
                &package.page_url,
            ));
            let weak = Rc::downgrade(self);
            inspect.connect_clicked(move |_| {
                if let Some(state) = weak.upgrade() {
                    state.inspect_pkgbuild(package.clone());
                }
            });
        }
    }

    fn inspect_pkgbuild(self: &Rc<Self>, package: AurPackage) {
        let title = format!("PKGBUILD for {}", package.name);
        self.start(
            "Loading PKGBUILD for inspection…",
            move || async move {
                new_client()?
                    .preview_aur_pkgbuild(&package)
                    .await
                    .map_err(|e| e.to_string())
            },
            move |state, text| {
                state
                    .status
                    .set_label("PKGBUILD loaded for read-only inspection.");
                if let Some(parent) = state.core.upgrade().and_then(|core| core.window()) {
                    show_pkgbuild(&parent, &title, &text);
                }
            },
        );
    }

    fn load_releases(self: &Rc<Self>) {
        let repository = self.repository.text().trim().to_owned();
        if repository.is_empty() {
            return;
        }
        clear(&self.app_results);
        clear(&self.release_results);
        let source = repository.clone();
        self.start(
            "Loading GitHub releases…",
            move || async move {
                new_client()?
                    .github_releases(&repository)
                    .await
                    .map_err(|e| e.to_string())
            },
            move |state, releases| state.show_releases(&source, releases),
        );
    }

    fn show_releases(self: &Rc<Self>, source: &str, releases: Vec<GitHubRelease>) {
        self.status.set_label("GitHub releases loaded.");
        let section = result_section(&self.release_results, "GitHub release packages");
        // Only expose the pasted URI as a link after the provider validated it.
        let link = source_link("View repository on GitHub", "source", source);
        link.set_halign(gtk::Align::Start);
        section.append(&link);
        section.append(&text_label(
            "These files come from the repository’s publisher. Review the package and check that you trust the source before installing.",
        ));
        if releases.iter().all(|release| release.assets.is_empty()) {
            section.append(&text_label(
                "No supported Linux packages found in recent releases.",
            ));
            return;
        }
        for release in releases
            .into_iter()
            .filter(|release| !release.assets.is_empty())
        {
            let mut title = match release.name {
                Some(name) if name != release.tag => format!("{name} ({})", release.tag),
                _ => release.tag,
            };
            if release.prerelease {
                title.push_str(" · Pre-release");
            }
            let group = result_section(&section, &title);
            let list = result_list(&group);
            for asset in release.assets {
                let detail = format!("GitHub release asset · {}", glib::format_size(asset.size));
                let actions = result_row(&list, &asset.name, &detail);
                let download = gtk::Button::with_label("Download and review");
                download.update_property(&[Property::Label(&format!(
                    "Download and review {}",
                    asset.name
                ))]);
                actions.append(&download);
                let weak = Rc::downgrade(self);
                download.connect_clicked(move |_| {
                    if let Some(state) = weak.upgrade() {
                        state.download_asset(asset.clone());
                    }
                });
            }
        }
    }

    fn download_asset(self: &Rc<Self>, asset: GitHubAsset) {
        let message = format!("Downloading {}…", asset.name);
        self.start(
            &message,
            move || async move {
                new_client()?
                    .download_github_asset(&asset)
                    .await
                    .map_err(|e| e.to_string())
            },
            |state, file| {
                state.status.set_label("Download complete.");
                if let Some(core) = state.core.upgrade() {
                    core.open_download(file);
                }
            },
        );
    }

    fn set_busy(&self, busy: bool) {
        let animate = busy
            && self
                .core
                .upgrade()
                .is_some_and(|core| core.motion_enabled());
        self.spinner.set_spinning(animate);
        self.spinner.set_visible(animate);
        self.cancel.set_visible(busy);
    }

    fn cancel_request(&self) {
        // Dropping the sender wakes the worker. The generation also invalidates
        // any result that made it to GLib before the cancellation.
        if self.pending.borrow_mut().take().is_some() {
            self.generation.set(self.generation.get().wrapping_add(1));
            self.set_busy(false);
            self.status.set_label("Request cancelled.");
        }
    }

    fn start<T, F, Fut>(
        self: &Rc<Self>,
        message: &str,
        work: F,
        complete: impl FnOnce(&Rc<Self>, T) + 'static,
    ) where
        T: Send + 'static,
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, String>>,
    {
        let Some(app) = self
            .core
            .upgrade()
            .and_then(|core| core.window())
            .and_then(|window| window.application())
        else {
            return;
        };
        self.cancel_request();
        let hold = app.hold();
        let generation = self.generation.get();
        let (cancel, cancel_rx) = oneshot::channel();
        let (send, receive) = oneshot::channel();
        let worker = std::thread::Builder::new()
            .name("dropinstall-discover".into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let _ = send.send(Err(format!("Could not start discovery: {error}")));
                        return;
                    }
                };
                if let Some(result) = runtime.block_on(async move {
                    let mut cancel = pin!(cancel_rx);
                    let mut request = pin!(async move { work().await });
                    poll_fn(|cx| {
                        if cancel.as_mut().poll(cx).is_ready() {
                            Poll::Ready(None)
                        } else {
                            request.as_mut().poll(cx).map(Some)
                        }
                    })
                    .await
                }) {
                    let _ = send.send(result);
                }
            });
        if let Err(error) = worker {
            self.status
                .set_label(&format!("Could not start discovery: {error}"));
            return;
        }
        self.pending.replace(Some(cancel));
        self.status.set_label(message);
        self.set_busy(true);
        let weak = Rc::downgrade(self);
        // The oneshot wakes GLib when the worker finishes; GTK objects never
        // leave the main thread, and nothing periodically checks for results.
        glib::MainContext::default().spawn_local(async move {
            // Normal shutdown waits for the cancelled worker to dispose of any
            // in-flight temporary file instead of killing its destructor.
            let _hold = hold;
            let result = receive.await;
            let Some(state) = weak.upgrade() else { return };
            if state.generation.get() != generation {
                return;
            }
            state.pending.borrow_mut().take();
            state.set_busy(false);
            match result {
                Ok(Ok(value)) => complete(&state, value),
                Ok(Err(error)) => state.status.set_label(&error),
                Err(_) => state
                    .status
                    .set_label("The discovery worker stopped unexpectedly."),
            }
        });
    }
}

fn search_controls(
    title: &str,
    description: &str,
    entry: &impl IsA<gtk::Widget>,
    button: &gtk::Button,
) -> gtk::Box {
    let group = gtk::Box::new(gtk::Orientation::Vertical, 6);
    group.append(&heading(title));
    group.append(&text_label(description));
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.append(entry);
    row.append(button);
    group.append(&row);
    group
}

fn text_label(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .build()
}

fn heading(text: &str) -> gtk::Label {
    let label = text_label(text);
    label.add_css_class("heading");
    label
}

fn new_client() -> Result<DiscoveryClient, String> {
    DiscoveryClient::new().map_err(|error| error.to_string())
}

fn result_section(container: &gtk::Box, title: &str) -> gtk::Box {
    let section = gtk::Box::new(gtk::Orientation::Vertical, 6);
    section.add_css_class("lg-tahoe-group");
    let title = heading(title);
    section.append(&title);
    container.append(&section);
    section
}

fn result_list(section: &gtk::Box) -> gtk::ListBox {
    let list = gtk::ListBox::builder()
        .css_classes(["boxed-list"])
        .selection_mode(gtk::SelectionMode::None)
        .build();
    section.append(&list);
    list
}

fn result_row(list: &gtk::ListBox, title: &str, detail: &str) -> gtk::Box {
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .margin_start(12)
        .margin_end(12)
        .margin_top(8)
        .margin_bottom(8)
        .build();
    content.append(&heading(title));
    let detail = text_label(detail);
    detail.add_css_class("dim-label");
    content.append(&detail);
    let actions = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .halign(gtk::Align::Start)
        .build();
    content.append(&actions);
    list.append(
        &gtk::ListBoxRow::builder()
            .activatable(false)
            .selectable(false)
            .child(&content)
            .build(),
    );
    actions
}

fn source_link(label: &str, item: &str, url: &str) -> gtk::LinkButton {
    let link = gtk::LinkButton::with_label(url, label);
    link.update_property(&[Property::Label(&format!("{label}: {item}"))]);
    link.set_tooltip_text(Some(url));
    link
}

fn show_pkgbuild(parent: &adw::ApplicationWindow, title: &str, text: &str) {
    let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
    body.add_css_class("lg-source");
    let disclaimer = text_label(
        "Read-only view of an untrusted community script. It may differ from the version in the search result. DropInstall does not run or install it.",
    );
    disclaimer.set_margin_top(12);
    disclaimer.set_margin_bottom(12);
    disclaimer.set_margin_start(12);
    disclaimer.set_margin_end(12);
    body.append(&disclaimer);
    let viewer = gtk::TextView::builder()
        .editable(false)
        .monospace(true)
        .left_margin(12)
        .right_margin(12)
        .top_margin(8)
        .bottom_margin(8)
        .build();
    viewer.update_property(&[Property::Label("PKGBUILD source (read-only)")]);
    viewer.buffer().set_text(text);
    let scrolled = gtk::ScrolledWindow::builder()
        .child(&viewer)
        .vexpand(true)
        .build();
    body.append(&scrolled);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&body));
    let window = adw::Window::builder()
        .title(title)
        .transient_for(parent)
        .modal(true)
        .destroy_with_parent(true)
        .default_width(650)
        .default_height(450)
        .accessible_role(gtk::AccessibleRole::Dialog)
        .content(&toolbar)
        .build();
    let shortcuts = gtk::ShortcutController::new();
    shortcuts.set_scope(gtk::ShortcutScope::Managed);
    shortcuts.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string("Escape"),
        Some(gtk::NamedAction::new("window.close")),
    ));
    window.add_controller(shortcuts);
    window.present();
}

fn clear(container: &gtk::Box) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}
