# Architecture

DropInstall is a **library plus a thin binary**. Everything that can be
decided without a window — format detection, metadata parsing,
compatibility policy, command construction, file-association editing —
lives in `src/lib.rs`'s modules and is covered by tests. `src/main.rs`
only wires logging, the CLI and the GUI together.

```
src/
├── arguments.rs        clap definition (files, --print-system, --inspect)
├── config.rs           app id, XDG paths, constants
├── lib.rs              module tree
├── main.rs             logging sinks, CLI dispatch, GUI launch
│
├── system/             what this machine is
│   ├── distro.rs         /etc/os-release → DistroInfo + DistroFamily
│   ├── architecture.rs   host arch, package-arch mapping, compatibility
│   ├── desktop.rs        session type, desktop name
│   └── package_manager.rs  manager detection with injectable lookup
│
├── package/            what the file is
│   ├── mod.rs            Inspection + PackageMetadata + Compatibility
│   ├── validation        (see security/) applied before parsing
│   ├── detector.rs       magic-byte format detection
│   ├── metadata.rs       Debian control parser (shared)
│   ├── deb.rs            ar + control.tar.gz reader
│   ├── rpm.rs            bounded RPM header reader
│   ├── arch.rs           zstd/xz/tar + .PKGINFO reader
│   ├── appimage.rs       ELF parser, squashfs probe, desktop/icon reader
│   └── compat.rs         compatibility + install-method policy
│
├── installer/          how to run the install
│   ├── mod.rs            resolve_spec, execute, CancelToken, events
│   ├── apt|dnf|zypper|pacman.rs  pure build_spec() builders
│   └── verify.rs         post-install verification (mockable)
│
├── integration/        user-local, no-root operations
│   ├── mime.rs           mimeapps.list editing (non-clobbering)
│   ├── icons.rs          hicolor install/remove + cache refresh
│   ├── desktop_entry.rs  .desktop render/parse with escaping
│   └── appimage.rs       copy, chmod, desktop entry, rollback, uninstall
│
├── security/           defences against hostile input
│   ├── validation.rs     pre-flight checks + hard limits
│   ├── path_safety.rs    traversal-proof joins and name sanitising
│   └── archive.rs        bounded single-member reads, symlink safety
│
├── storage/            persistence
│   ├── settings.rs       settings.json (tolerant of corruption)
│   └── history.rs        history.json, capped at 500 entries
│
├── ui/                 GTK4 + libadwaita shell
│   ├── mod.rs            Application, command-line forwarding, event types
│   ├── core.rs           UiCore: state, navigation, event pump, actions
│   ├── home.rs           drop target + file chooser + recents
│   ├── details.rs        metadata, verdict, install action + confirmation
│   ├── progress.rs       live log, cancel, completion page
│   ├── history.rs        the record, with clear-confirmation
│   └── settings.rs       theme, behaviour, file associations, about
│
├── utils/
│   ├── filesystem.rs     atomic writes, copy-with-mode, human sizes
│   ├── process.rs        CommandSpec (argv arrays, pkexec), which()
│   └── time.rs           timestamps and formatting
│
└── test_fixtures.rs     synthetic package builders shared with tests/
```

## Data flow

```
file path
   │
   ▼
security::validation::validate_package_file   (canonicalise, regular,
   │                                            non-empty, size cap)
   ▼
package::detector::detect_format              (magic bytes only)
   ▼
Deb | RPM | Arch | AppImage | Flatpak parsers
   │        (bounded reads, no extraction to disk, no execution)
   ▼
package::compat::check  ──► Compatibility { compatible, reason, alternatives }
package::compat::install_method ──► InstallMethod { Native | AppImageIntegration | Unsupported }
   │
   ▼
Inspection  ──►  UI (details page)  ──►  user confirms
   │
   ▼
Private staging and fresh inspection ──► registry commit or CommandSpec
   │
   ▼
installer::execute  ──►  pkexec <manager> … or flatpak --user   (argv arrays)
   │                        │
   │                        └── InstallEvent::{Step, Output, Warning, Finished}
   ▼
storage::history  +  completion page
```

## Application management in v0.2

- `package::version` compares native versions using distro commands and
  distinguishes an absent package from an inconclusive query. The GUI
  rechecks the result against the staged package immediately before handoff.
- `package::flatpak` validates references and the supported OSTree bundle
  subset without invoking Flatpak. The installer separately stages the
  approved bytes and uses user-scope Flatpak commands. `installer::inventory`
  shares user Flatpak inventory between GUI and CLI.
- `registry` owns recent managed AppImages. It stages and inspects files,
  records SHA-256 and paths in restricted JSON, and serializes mutations
  with a filesystem lock. Replacement swaps the binary at a stable path;
  recovery uses the recorded transaction intent. Rollback consumes the one
  retained previous version. Legacy integrations are not migrated in place.
- `discovery` provides request-scoped HTTPS clients and bounded downloads.
  The completion of a download opens the same inspection workflow as a
  local package; repository candidates never trigger installations.

## UI model

GTK objects are not `Send`, so the UI never touches a worker thread's
state and workers never touch GTK.

* `UiCore` is an `Rc` owned by the main thread. It holds the
  `NavigationView`, the `ToastOverlay`, the current `Inspection`, the
  cancellation token, and the live widgets of the progress page.
* Workers hold a Tokio `UnboundedSender<UiEvent>`. A GLib-local sibling
  task awaits the receiver and wakes only on sends. No repeating GLib
  timer polls for worker events.
* The root navigation page wraps an `AdwViewStack` with Install File,
  Installed Apps, and Discover. `AdwViewSwitcherTitle` and the narrow
  `AdwViewSwitcherBar` share the stack; the existing `AdwNavigationView`
  still owns Details, progress, completion, history, and preferences.
* Installed Apps queries on first activation and on explicit refresh or
  action. Discover starts a cancellable worker and a private Tokio
  runtime only for a query, preview, or download. GTK callbacks never
  wait for those operations.

### Liquid Glass

`ui::glass::GlassContainer` is a GTK widget with `GtkBinLayout`. It uses GSK
rounded clips, a bounded blur of a mapped content branch's cached render node,
and gradient nodes for tint, bevel and pointer sheen. Cairo supplies the
thin prismatic arcs. Child controls are drawn after the material, without
being blurred or made translucent. Sampling rejects ancestors and widgets
outside the window. Floating bars extend over scroll content, which has
inset padding so first and last controls can scroll clear of the bars.

`ui::material` installs the scoped stylesheet at GTK application priority
and updates each live surface from the current palette, including theme
previews. The persisted window-opacity presets are 58%, 78%, and 92%; the
readable tint on controls has a higher minimum. Pointer motion queues
redraws via `EventControllerMotion`, not a timer. Reduced Motion disables
sheen movement. Libadwaita High Contrast and a desktop transparency hint
(when the desktop exposes one in its settings schema) disable translucency
and backdrop sampling. An alpha window does not request desktop blur: the
in-app effect works independently of the Wayland compositor's wallpaper
blur policy. The floating material also magnifies the sampled content
slightly before blurring it to suggest refraction.

The surface recipes are adapted from [vinceliuice/MacTahoe-gtk-theme at
`1e45e19`](https://github.com/vinceliuice/MacTahoe-gtk-theme/tree/1e45e19f510edb8cde18fa84d6cd5319f60b086b).
The GTK4 drawing and libadwaita SCSS and the Light/Dark release CSS informed
capsules, entry states, popovers, and layered shadows. DropInstall draws its
own rims and ambient canvas, uses GTK's normal window actions and icons,
and does not import a system theme, external artwork, or a GNOME Shell
extension. See the [upstream MIT notice](licenses/mactahoe.MIT.txt).

### Second-instance handling

The application is built with `ApplicationFlags::HANDLES_COMMAND_LINE`.
When the user double-clicks a package while DropInstall is already
running, GApplication forwards the new process's argv to the first
instance; `connect_command_line` re-parses it with clap and calls
`open_path()` for each file. The first instance is built with a
sanitised argv (own flags removed, `--` inserted before any path that
starts with a dash) so GApplication's own option parsing cannot swallow
a file named `-weird.deb`.

## Threading rules

1. Only the main thread may construct or mutate GTK objects.
2. Only worker threads may block on I/O or process execution.
3. Cross the boundary with a channel (→ UI) and plain owned data
   (`PathBuf`, `String`, `Inspection`) — never with `Rc` or `RefCell`.
4. Cancellation is a `CancelToken` (`Arc`-backed, `Send + Sync`)
   polled by the process wait loop; it signals the child's **process
   group**, not just the direct child, so `pkexec`'s children die too.
