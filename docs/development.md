# Development

## Layout

* `src/lib.rs` — the whole engine. Nothing in it needs a display.
* `src/main.rs` — logging sinks, CLI dispatch, GUI launch.
* `src/ui/` — the GTK4 + libadwaita shell (see `docs/architecture.md`).
* `tests/` — black-box tests that only use the public API and the real
  binary.
* `src/test_fixtures.rs` — `#[doc(hidden)] pub mod`, so `tests/` can
  build the same synthetic packages the unit tests use.

## The validation gate

Every change must pass all four, in this order:

```sh
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets
cargo build --release
```

`-D warnings` is deliberate: a new warning is a new defect, not
noise to clean up later.

## Tests

199 tests, all offline and unprivileged.

| Suite | Count | What it covers |
| --- | --- | --- |
| lib unit tests | 181 | parsers, detection, compatibility, command builders, path safety, archive limits, MIME editing, storage, AppImage integration lifecycle |
| `tests/cli.rs` | 5 | `--print-system`, `--inspect`, exit codes, `--help` |
| `tests/inspection.rs` | 13 | end-to-end `inspect()` over all four formats, extension lies, truncation, cross-family rejection, missing managers, read-only inspection |

### Fixtures, not real packages

There is no network access and no dependency on `dpkg-deb`, `rpm`,
`mksquashfs` or `appimagetool` at test time. `src/test_fixtures.rs`
builds structurally valid packages in memory:

* `deb_with_control` — real `ar` archive with `debian-binary`,
  `control.tar.gz` and `data.tar.gz`;
* `rpm_with_tags` — real RPM header with an index and store;
* `arch_pkg_with_pkginfo` — real zstd-compressed tar with `.PKGINFO`;
* `appimage_with` — hand-built ELF64 with a `.fs_offset` section pointing
  at a real squashfs written by `backhand`;
* `minimal_elf64` — bare ELF header for negative tests.

Because the AppImage fixture carries a genuine squashfs superblock and
desktop entry, the "no external tools" constraint costs nothing: the
inspection path is exercised for real.

### Rules for tests

* **Never run a privileged command.** `pkexec` is never executed by the
  suite. The processes it does spawn are read-only and unprivileged:
  `echo` for output streaming, `/bin/sh -c 'exit 3'` as a fixed literal
  for exit-code propagation, `sleep` for the cancellation test, and a
  package-manager *query* (`pacman -Q`, `dpkg-query`, `rpm -q`) when one
  is present, to prove `verify` returns a state instead of panicking.
* **Never touch the real XDG directories.** Every test roots its
  `AppPaths` inside a `tempdir()` via `AppPaths::with_roots`.
* **Mock the package-manager lookup.** `resolve_spec_with` and
  `verify_with` take `&dyn Fn(&str) -> Option<PathBuf>` precisely so
  tests can supply a fake `apt`/`dnf`/`pacman` without needing one.
* **Assert on argv, not on strings.** Command builders are checked to
  produce flat vectors, so a hostile file name can never become a flag
  or a shell word.

## Things worth knowing when hacking on it

* **Tokio without `macros`.** The dependency deliberately omits the
  `macros` feature, so there is no `tokio::select!`. Cancellation polls
  with `tokio::time::timeout` in a loop.
* **`gtk` and `adw` are renames.** `Cargo.toml` maps `gtk4` → `gtk` and
  `libadwaita` → `adw`, matching gtk-rs convention.
* **GTK method names are not guessable.** `MessageDialog::present()`
  takes no argument (it *is* a `gtk::Window`), `Widget::set_valign` is
  not `valign`, `FileDialog::set_filters` takes `Option<&impl IsA<ListModel>>`.
  Check the registry source before assuming a signature.
* **`Rc` never crosses a thread boundary.** Workers get
  `mpsc::Sender<UiEvent>`; the main loop drains it on a 75 ms tick.
* **Edition 2024 / let-chains** are fine (rustc 1.89+): `if let Some(x) = a && cond`.

## GUI verification

The application can be exercised on a Wayland session:

```sh
WAYLAND_DISPLAY=wayland-1 ./target/release/dropinstall
./target/release/dropinstall --print-system
./target/release/dropinstall --inspect some.deb
```

A full manual pass covers: drop a package → details render → verdict is
correct for the host → cancel mid-install → history records the real
outcome → settings theme switches → *Register* adds an association
without stealing the default → *Take over* prompts and backs up
`mimeapps.list`.

### Compact UI and appearance checks

- The default client size is 460 × 530 logical pixels; the minimum is
  380 × 440. Settings can remember the last normal window size. A Wayland
  compositor can choose a different initial size or tile the window.
- The theme gallery previews the live UI. **Apply** saves the palette and
  accent; backing out restores the saved appearance. **Restore default**
  previews native colors and the native accent without changing the
  System/Light/Dark setting. Desktop high contrast takes precedence.
- With a display available, `cargo test --test compact_gui` maps the real
  GTK window using temporary XDG directories. It drives the real UI event
  pump through verification, work, success and failure using fixtures, not
  a privileged install. It also exercises window-size persistence. Run it
  on an isolated Wayland display if the desktop is in use. An optional
  `DROPINSTALL_TEST_SNAPSHOTS` directory receives screenshots of the app
  surface only; it does not capture the desktop.
- Theme, navigation and preference tests can run against the active Niri
  display without mapping an app window or injecting input. A manual Niri
  pass is still needed for file-manager context menus, compositor placement,
  cross-application drag-and-drop and assistive technology.

## Known limitations

Recorded honestly; none of these is a silent failure.

1. **No progress percentage for native installs.** APT, DNF, Zypper and
   pacman do not emit machine-readable progress on stdout. DropInstall
   streams their real output instead of inventing a bar, and labels the
   operation with the step it is on.
2. **Cancellation of a native install is best-effort.** The child's
   process group gets `SIGTERM` then `SIGKILL`, but a package manager
   that has already entered its commit phase will finish that
   transaction. The outcome is then reported as whatever the process
   actually did — never as "cancelled" if it was not.
3. **Cross-format installation is out of scope.** No `alien`, no
   `rpm2cpio`, no repackaging. A `.deb` on Arch is refused with
   alternatives.
4. **RPM flavour is not distinguished.** Any `.rpm` is offered on both
   Fedora and openSUSE families; dependency and architecture failures
   come back from the package manager verbatim.
5. **Inspection never extracts to disk**, so a package that hides
   required metadata outside its standard header is reported with a
   warning rather than guessed at.
6. **Single-package operations.** DropInstall opens one package at a
   time; dropping several files opens the first and says so.
7. **No dependency solving of its own.** DropInstall delegates entirely
   to the distribution's manager, which is the only component that
   knows the repository state.
8. **`.rpm` / `.pkg.tar.*` on a foreign distribution** can be inspected
   but not installed — by design, per above.
9. **`pkexec` must be present** for system-wide installs. Without it
   the install button explains the problem instead of failing silently.
10. **History is local and unencrypted** — it records package names,
    methods and outcomes in `~/.local/state/dropinstall/history.json`.
    Turn it off in Settings if that is not wanted.
11. **Floating, centering, rounded compositor clipping, and always-on-top**
    are compositor policy, not settings DropInstall can enforce on Wayland.
    For example, a Niri user can opt in to a rule matching app ID
    `io.github.dropinstall.DropInstall` with `open-floating true`. DropInstall
    never installs or edits a compositor rule.
12. **AppImage location and safety policy**: managed copies stay under
    `$XDG_DATA_HOME/dropinstall/apps`. Settings can control the optional
    launcher, icon, and cache refresh for future integrations. Inspection
    and compatibility checks cannot be disabled. Removal preserves portable
    data alongside the binary. Existing managed applications are not
    automatically replaced. Native upgrade/downgrade classification and
    managed AppImage update/rollback are not implemented here.
13. **Detection and diagnostics scope**: there is no Flatpak or desktop-entry
    identity matcher, persistent application log collector, or metadata cache
    to clear. Settings can view the current session's install log and copy a
    separate allowlisted report without that log, raw paths, or environment
    values. There are no placeholder controls for unsupported operations.
