# DropInstall

**v0.2.0 — Application Manager**

DropInstall is an on-demand Linux package inspector and application manager built with **Rust 2024, GTK4, libadwaita, and Cairo**. It does not run a tray daemon, schedule updates, or poll discovery sources. Native packages stay owned by the distribution package manager.

## Three views

| View | What it does |
| --- | --- |
| **Install File** | Drop or browse for a package, review its detected format, metadata, compatibility, and installed-version status, then choose an installation action. |
| **Installed Apps** | Review managed AppImages, user-installed Flatpaks, and explicitly installed pacman packages. Roll back or uninstall a managed AppImage, or update or uninstall an unambiguous user Flatpak. Native inventory is read-only. |
| **Discover** | Search Flathub and public GitHub repositories, plus AUR on Arch-family systems. Open GitHub release assets or Flathub references in the ordinary inspection flow. An incompatible package can prefill the search. AUR metadata and editable shell recipes are never used as executable instructions. |

The compact GUI retains its local theme gallery, reduced-motion controls, history, and Cairo installation feedback. **Liquid Glass** adds native glass cards and floating controls. Set **Glass Translucency** in Appearance to Crystal Clear, Balanced, or Frosted. The controls blur DropInstall’s own content, not the desktop; wallpaper blur still depends on compositor policy. High Contrast and supported desktop reduced-transparency hints switch to opaque surfaces, and Reduced Motion turns off pointer sheen. The orb uses actual status events and does not invent percentage progress.

## Package support

| Input | Installation route |
| --- | --- |
| Debian `.deb` | APT on Debian-family Linux with polkit |
| RPM `.rpm` | DNF/DNF5 on Fedora-family Linux, or Zypper on openSUSE-family Linux, with polkit |
| Arch `.pkg.tar.*` | pacman on Arch-family Linux with polkit |
| Type 2 `.AppImage` | DropInstall-managed user storage and optional launcher |
| `.flatpakref` | Flatpak user installation from a validated application reference |
| `.flatpak` | Flatpak user installation from a supported standalone application bundle (up to 128 MiB) |

Filename extensions are not proof of format. Inspection never launches AppImages or runs package maintainer scripts. Before handoff, DropInstall checks a private snapshot. Native version comparison uses the available distro tools; an unknown match or version is not presented as a fresh install. Downgrades require an explicit confirmation.

Managed AppImage imports keep one previous version and replace the executable at its stable path. The default storage is `$XDG_DATA_HOME/dropinstall/appimages` (normally `~/.local/share/dropinstall/appimages`). Preferences can select a different parent for **new** imports. Existing managed paths and portable application data are preserved. v0.1 integrations are left in place and not migrated automatically.

## Build and run

Install Rust 1.89+, a C toolchain, `pkg-config`, and development packages for GTK 4.12+ and libadwaita 1.4+. Use an ordinary user session. For installation, the relevant package manager must also be installed.

```sh
cargo build
cargo run
cargo run -- /path/to/package.deb
cargo run -- --inspect /path/to/package.flatpakref
cargo run -- --print-system
cargo run -- --list-installed
cargo run -- --rollback MANAGED_APPIMAGE_ID
cargo run -- --uninstall MANAGED_APPIMAGE_ID
cargo run -- --uninstall flatpak:org.example.App
```

`--list-installed` reports unavailable inventories as `null` and query failures as error objects. Management commands use the exact ID from inventory; rollback is for managed AppImages only.

```sh
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets
```

See [architecture](docs/architecture.md), [security](docs/security.md), and [development](docs/development.md).

## Current limitations

- AUR is a search and read-only PKGBUILD preview. DropInstall does not call `paru`, `yay`, or `makepkg`: reviewing text is not a security sandbox, and a helper can fetch bytes other than those reviewed.
- A Flatpak reference does not pin an installed app version. For an existing or ambiguous Flatpak, use **Installed Apps** rather than treating a downloaded file as a verified version update. DropInstall does not automatically add a reference’s suggested runtime repository; a required remote may need to be configured separately. System-scope Flatpaks and unsupported bundle variants are not managed.
- Explicitly installed native inventory currently comes from `pacman -Qe`. Native packages on other supported families can still be inspected and routed through their native manager.
- A downloadable package is not automatically verified as coming from the expected publisher. Search results are candidates, not equivalents; check the maintainer, origin, and source before installation. GitHub listings show public repositories and recent release assets, not an endorsement.
- DropInstall does not support cross-distro conversion, unattended updates, or Flatpak file-association registration. Do not infer full desktop-session coverage from isolated compositor or fixture tests.

## License

GPL-3.0-or-later. See [`LICENSE`](LICENSE) and the [MIT attribution](docs/licenses/thinking-orbs.MIT.txt) for the Thinking Orbs-inspired animation.
