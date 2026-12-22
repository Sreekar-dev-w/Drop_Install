# Security model

DropInstall inspects untrusted package input before it can be handed to
an installer. Structural integrity and compatibility are not publisher
verification. Only download and install software from sources you trust.

## v0.2 trust boundaries

- Details and installation use the same privately staged bytes. Install
  requests recheck the installed-package status before handoff; the package
  manager acquires its own transaction locks. Native installs still have
  the package manager’s normal effects, including maintainer scripts.
  Debian rejects ambiguous metadata. Arch handoff checks for exactly one
  regular `.PKGINFO` within a bounded full archive scan and refuses unsafe
  entry paths. Large inputs can be refused if the scan cannot finish within
  its resource limits.
- AppImage imports validate a non-executable staged copy. The registry
  records SHA-256 to detect byte changes, not to authenticate publishers.
  State is restricted to the user, replacement is serialized, and an
  ambiguous identity or stale confirmation cannot replace an existing app.
- Flatpak file parsing does not launch Flatpak. A reference must provide
  an HTTPS repository and a syntactically valid key field; the key is
  supplied by the reference, not independently trusted by DropInstall.
  Runtime-repository and remote-name hints are discarded before handoff.
  Bundle inspection supports bounded standalone OSTree application bundles
  and checks structural consistency and object digests, not publisher trust.
- Discovery uses HTTPS with exact host allowlists, revalidates redirects,
  bounds responses and request times, and stages downloads in private
  temporary files. AUR recipes are shown as text. There is no execution
  or unattended installation from provider metadata.
- Where the exact installed version cannot be determined, the GUI stops
  replacement rather than guessing. It requires explicit consent when the
  reviewed native action is a downgrade. Another process can still change
  installed native packages between DropInstall's recheck and the manager
  acquiring its transaction lock. Avoid running concurrent native package
  operations when the exact version transition matters.
- User Flatpak actions refuse ambiguous refs. Confirming an update does
  not pin the remote transaction: Flatpak may follow an end-of-life rebase.
  Flatpak can also clean up runtimes when they become unused.

## Threat model

| # | Threat | Where it is stopped |
| --- | --- | --- |
| 1 | A file whose extension lies about its contents | `package::detector`, `security::validation` |
| 2 | A crafted archive whose member paths escape the destination (`../../etc/cron.d/x`) | `security::path_safety::safe_join`, `sanitize_archive_member` |
| 3 | A symlink inside an archive pointing outside the destination | structurally impossible: archives are never materialised, and non-regular members are refused |
| 4 | A decompression bomb (huge or deeply nested payload) | `security::validation::limits`, bounded readers |
| 5 | Shell metacharacters in a file name reaching a shell | `utils::process::CommandSpec` — argv arrays only |
| 6 | A file name that looks like a command-line option (`--remove-evil`) | `sanitize_file_component`, `starts_with('-')` refusal in `installer::verify` |
| 7 | Running install scripts during *inspection* | inspection never spawns a process |
| 8 | Running the GUI or user management as root | rejected by the CLI entry point; GUI does not re-exec itself with elevated privileges |
| 9 | Storing a password | impossible — authentication is polkit's, in another process |
| 10 | Silently stealing another application's file associations | `integration::mime` requires explicit `force` + confirmation + backup |
| 11 | Silently overwriting an existing AppImage integration | The managed registry requires a reviewed, unchanged match and explicit replacement consent. Legacy integrations are not replaced. |
| 12 | Uninstalling files DropInstall did not create | `integration::appimage::uninstall` only removes paths inside its own managed directories |
| 13 | A corrupt or hostile settings/history file crashing the app | serde defaults + corrupt-file tolerance in `storage` |
| 14 | A tampered AppImage integration record pointing outside the managed directories | prefix checks against `apps_dir()` / `applications_dir()` before every removal |

## 1. Content over extension

`security::validation::validate_package_file` runs before anything else:

* the path is **canonicalised**, so symlinks are resolved and the checks
  apply to the final target;
* it must be a readable, non-empty regular file;
* it must be at most `limits::MAX_PACKAGE_BYTES` (16 GiB).

`package::detector::detect_format` then reads a prefix of bytes and
requires both the magic **and** the structure:

* `.deb` → `!<arch>` signature *and* a parseable `debian-binary` entry;
* `.rpm` → a valid RPM header (magic, version, index/store sizes that
  fit inside the file);
* `.pkg.tar.*` → a real tar member list (`.PKGINFO` must be present);
* `.AppImage` → an ELF header *and* a squashfs superblock that
  validates.

A file that fails is reported as an error. DropInstall does not fall
back to "treat it as something else".

## 2–4. Archive handling

Inspection reads **one member at a time, in memory, with caps**:

| Limit | Value | Meaning |
| --- | --- | --- |
| `MAX_MEMBER_BYTES` | 4 MiB | largest single member read (control, `.PKGINFO`, desktop, icon) |
| `MAX_SCAN_ENTRIES` | 4096 | entries scanned before giving up |
| `MAX_SNIFF_BYTES` | 16 MiB | decompressed bytes while sniffing |
| `MAX_PACKAGE_BYTES` | 16 GiB | whole-file ceiling |
| `SQUASHFS_PROBE_WINDOW` | 8 MiB | window scanned for an embedded squashfs superblock |

No archive is ever extracted to disk during inspection — which is
precisely why symlink, device-node and hardlink attacks do not arise:
nothing is ever created from an archive entry. `read_tar_member`
additionally refuses any wanted member that is not a regular file.

When integration *does* write a file, the destination is built with
`safe_join`, which rejects absolute paths, `..` components, prefixes
and NUL bytes and returns `PathSafetyError` rather than trusting the
input; file names derived from package metadata go through
`sanitize_file_component` first. Both are wired into
`integration::icons` and exercised by
`hostile_icon_id_cannot_escape_the_icon_theme`.

## 5–6. Process execution

`utils::process::CommandSpec` is the only way anything is executed.

```rust
CommandSpec::new(program, args)              // unprivileged
CommandSpec::privileged(program, args)        // wraps as: pkexec <program> <args…>
```

`effective_program()` / `effective_args()` return an `OsString` vector
that goes straight to `Command::new(...).args(...)`. **No code path in
the application invokes a shell** — the only `/bin/sh` in the tree is a
unit test checking exit-code propagation — so a package named
`foo; rm -rf ~.deb` is passed as one literal argument.

`resolve_spec_with` is a second line of defence between inspection and
execution: it re-checks the compatibility verdict, requires an absolute
package path, and re-resolves the manager executable rather than
trusting whatever the inspection recorded. Package *names* used for
verification are additionally restricted to the character set every
distribution accepts, and a name beginning with `-` is refused outright
(`installer::verify::query_spec`), so a hostile name can never become a
flag.

## 7. Inspection never executes anything

There is no code path from `package::inspect` to `std::process`. Debian
`postinst`, RPM `%post`, pacman `.install` scripts and AppImage entry
points are read as *text or data*, never run. The application never
invokes a shell either — the only `/bin/sh` in the tree is a unit test
that checks exit-code propagation. The test
`inspection_does_not_modify_or_execute_the_package` asserts the file's
size is unchanged after inspection and that a declared `postinst` does
not leak into the metadata shown to the user.

## 8–9. Privilege

* The GUI never calls `pkexec` on itself. Elevation happens only for the
  package manager child process.
* `pkexec` hands authentication to the desktop's polkit agent. DropInstall
  has no code that reads, prompts for, logs or writes a password.
* AppImage integration is by construction unprivileged: it writes only
  under `~/.local/share` and `~/.local/share/applications`.

## 10. File associations

`integration::mime` edits `~/.config/mimeapps.list` with three rules:

1. `[Added Associations]` is only ever **appended to** — safe by
   construction.
2. `[Default Applications]` is never rewritten unless the caller passes
   `force = true`, and the UI only passes that after an explicit
   confirmation dialog.
3. Before the first modification, the original file is copied to
   `mimeapps.list.dropinstall-backup`.

Section keys are matched with the exact freedesktop spelling
(`[Default Applications]`, `[Added Associations]`), so a section can
never be duplicated or confused with its neighbour.

## 11–12. AppImage integration lifecycle

* Integration id is `di-<slug>`; the slug is lowercased alphanumerics
  and hyphens only, so it cannot escape a directory or a desktop-file
  key.
* Installing over an existing id returns `AlreadyExists`; there is no
  silent overwrite.
* Every created path is recorded in `AppImageRecord`. If any step fails,
  the `Rollback` struct removes exactly what was created in that
  attempt — nothing else.
* Uninstall never trusts a record blindly: the desktop entry is removed
  only if it is inside `applications_dir()`, and the managed directory
  is removed only if it is inside `apps_dir()`. Both checks are
  exercised by `uninstall_never_escapes_managed_dirs`.
* The integration id is produced by `slugify` (lowercase alphanumerics
  and hyphens only) and then re-checked by `sanitize_file_component`
  wherever it becomes a file name.

## 13. Hostile persistence files

`settings.json` and `history.json` are user-writable, so they are
treated as untrusted: missing fields fall back to defaults, an unreadable
or malformed file yields defaults instead of an error, and history is
capped at `HISTORY_LIMIT` (500) entries on load as well as on write.

## Known residual risks

* `pkexec` authenticates *the package manager*, not the specific file.
  A user who approves the polkit prompt approves whatever command was
  constructed — which is why `resolve_spec` is re-validated and unit
  tested against hostile names.
* The user can still run DropInstall under `sudo`. Nothing prevents
  that; the app does not warn about it either. Running as root writes
  root-owned files into root's XDG directories, which is at worst
  untidy, not an escalation.
* `update-desktop-database`, `update-mime-database` and
  `gtk-update-icon-cache` are executed after integration. They are
  invoked by absolute path found with `which()` and with argv arrays.
