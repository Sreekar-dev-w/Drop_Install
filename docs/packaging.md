# Packaging DropInstall

DropInstall ships its own packaging assets so it can be distributed
without re-deriving the install layout. All three formats share one
rule: **`make install`**, so the file list exists in exactly one place.

```
make install PREFIX=/usr DESTDIR=<staging root>
```

installs:

| Source | Destination |
| --- | --- |
| `target/release/dropinstall` | `$PREFIX/bin/dropinstall` |
| `data/io.github.dropinstall.DropInstall.desktop` | `$PREFIX/share/applications/` |
| `data/io.github.dropinstall.DropInstall.metainfo.xml` | `$PREFIX/share/metainfo/` |
| `data/dropinstall.xml` | `$PREFIX/share/mime/packages/` |
| `data/icons/hicolor/scalable/apps/io.github.dropinstall.DropInstall.svg` | `$PREFIX/share/icons/hicolor/scalable/apps/` |

`make uninstall` removes exactly the same five paths.

## Build-time validation of the data files

Both are checked by the tools on this machine; re-run them after editing:

```sh
desktop-file-validate data/io.github.dropinstall.DropInstall.desktop
appstreamcli validate --no-net data/io.github.dropinstall.DropInstall.metainfo.xml
```

The desktop file declares all four MIME types in `MimeType=`, so a
package file can be double-clicked straight into DropInstall once the
association exists (see the *File associations* section of the README —
registration is an explicit user action, never a silent default).

`data/dropinstall.xml` is verified byte-for-byte against the string the
application itself writes, by
`integration::mime::tests::checked_in_mime_package_matches_the_generated_one`.
If you change one, the test fails until you change the other.

## Arch Linux — `packaging/PKGBUILD`

```sh
cd packaging
makepkg -si
```

`prepare()` runs `cargo fetch --locked`, `build()` runs
`cargo build --frozen --release`, and `check()` runs the full test suite
before packaging. The package depends on `gtk4`, `libadwaita` and
`polkit`.

## Fedora / RHEL — `packaging/dropinstall.spec`

```sh
rpmbuild -ba packaging/dropinstall.spec
```

The spec builds offline with `--frozen`; generate a vendor tarball with
`cargo vendor` if your builder has no network. `Recommends: polkit`
rather than `Requires:` because inspection and AppImage integration work
without it — only system-wide installs need `pkexec`.

## Debian / Ubuntu — `debian/`

The `debian/` directory lives at the repository root, as debhelper
expects:

```sh
dpkg-buildpackage -us -uc -b
```

`Rules-Requires-Root: no`, `debhelper-compat (= 13)`, and
`override_dh_auto_*` delegate to `cargo` and `make install`.

## Installing by hand

```sh
cargo build --release
sudo make install PREFIX=/usr
sudo update-desktop-database /usr/share/applications
sudo update-mime-database  /usr/share/mime
sudo gtk-update-icon-cache -f -t /usr/share/icons/hicolor
```

The three refresh commands are optional — the desktop environment
picks the new files up on next login — but they make the association
available immediately.

## Version bumps

Keep these four in step, or the gates will catch you:

1. `Cargo.toml` → `version`
2. `data/io.github.dropinstall.DropInstall.metainfo.xml` → `<release version=…>`
3. `packaging/PKGBUILD` → `pkgver`
4. `packaging/dropinstall.spec` → `Version:` and `debian/changelog`

`config::VERSION` reads `CARGO_PKG_VERSION` at compile time, so it
cannot drift from `Cargo.toml`.
