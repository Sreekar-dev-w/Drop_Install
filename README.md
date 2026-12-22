# DropInstall

**DropInstall v0.1.0 — Basic Working Version**

DropInstall is a native Rust and GTK4 Linux package installer with package inspection, distribution compatibility checks, native installer routing, customizable themes, and installation feedback.

Open a downloaded package to see what it contains, whether it suits your system, and which installer will handle it. DropInstall is a graphical front end for local package files, not a replacement for your distribution's package manager. This is an early working version, not a stable production release.

## What it does

- **Inspect before installing.** Drop a file onto the window, browse for one, or open a registered package file from your file manager. Inspection checks file signatures and structure rather than trusting the extension. It does not run package scripts or launch AppImages.
- **Check compatibility.** See available metadata such as version, architecture, and maintainer, along with the compatibility verdict. DropInstall rejects incompatible native packages instead of converting them. System-wide installations use the matching package manager through polkit; AppImage integration is user-local and needs no elevation.
- **Follow the installation.** A native Cairo dotted orb shows indeterminate activity while the app displays actual status and installer output. DropInstall reports success, failure, or cancellation and can record the outcome in local history.
- **Customize the application.** Preview twelve palettes plus the native default in the theme gallery, choose an accent, and use System, Light, or Dark mode. Appearance changes apply in DropInstall without editing global GTK or desktop theme settings.
- **Set preferences.** Configure motion and reduced motion, remembered window dimensions, behavior after a successful install, confirmations, notifications, AppImage launcher and icon integration, and file associations. Copy a diagnostic report that excludes raw paths, environment values, and installation logs.

## Supported formats and platforms

| Format | Compatible installation route |
| --- | --- |
| Debian package (`.deb`) | APT on Debian-family systems such as Debian and Ubuntu |
| RPM package (`.rpm`) | DNF or DNF5 on Fedora-family systems; Zypper on openSUSE-family systems |
| Arch package (`.pkg.tar.*`, including `.pkg.tar.zst`) | pacman on Arch-family systems such as Arch Linux and CachyOS |
| Type 2 AppImage (`.AppImage`) | User-local integration on Linux, subject to architecture compatibility; optional launcher and icon |

Inspection is available even if the host cannot install that format. Native installation requires a compatible host architecture, a matching distribution family, the corresponding package manager, and `pkexec`. See the [format and compatibility guide](docs/formats.md) for the detection rules. The routes above describe implemented support, not an end-to-end test matrix for every distribution.

## Build and run

DropInstall uses **Rust (edition 2024), GTK4, libadwaita, and Cairo**. Install a Rust toolchain, a C toolchain, `pkg-config`, and your distribution's development packages for GTK 4.12+ and libadwaita 1.4+. For native installation, run inside a desktop session with a working polkit agent. Run DropInstall as your regular user.

```sh
git clone https://github.com/Sreekar-dev-w/Drop_Install.git
cd Drop_Install
cargo build
cargo run
```

Pass a package path to open it in the GUI, or use inspection mode to get JSON without opening a window:

```sh
cargo run -- /path/to/package.deb
cargo run -- --inspect /path/to/package.deb
cargo run -- --print-system
```

For validation commands and GUI test notes, see the [development guide](docs/development.md). See also the [architecture](docs/architecture.md), [security model](docs/security.md), and [packaging instructions](docs/packaging.md).

## Current limitations

- DropInstall does not classify an incoming file as an upgrade, reinstall, or downgrade. It does not match installed applications across native packages, Flatpak, and desktop entries.
- AppImage integration copies the file into DropInstall's existing user-local storage. Choosing a different managed storage location, replacing an existing managed AppImage, and rolling back an update are not available.
- DropInstall does not convert packages or resolve dependencies itself. Dependencies are handled by the native package manager. Compatibility checks are not a guarantee that a package is trustworthy or that it will install successfully.
- Installation progress has no percentage indicator. Native cancellation is best-effort, and an AppImage integration cannot be cancelled once started.
- Theme and navigation tests ran on CachyOS/Niri, and the mapped installer UI was exercised with simulated events on an isolated Wayland display. Live file-manager click-through, cross-application drag-and-drop, and assistive-technology behavior still need manual validation. Window placement and floating behavior are controlled by the compositor.

## License

GPL-3.0-or-later. See [`LICENSE`](LICENSE). The Thinking Orbs-inspired animation has a separate [MIT attribution](docs/licenses/thinking-orbs.MIT.txt); see [animation design and sources](docs/animation.md).

## Future Scope

These are planned improvements and are **not available in v0.1.0**:

- Version-aware package updates, reinstalls, and downgrades.
- Configurable managed AppImage storage, replacement, and rollback.
- Improved application identity detection across Pacman, Flatpak, and desktop entries.
- Cross-distribution application alternatives using the AUR and verified GitHub releases.
- Broader Niri/Wayland, drag-and-drop, and accessibility validation.
- Additional package formats and distribution support where technically feasible.
