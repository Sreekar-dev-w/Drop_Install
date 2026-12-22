# Package formats, detection and compatibility

DropInstall answers two questions about every file it is handed:

1. **What is this, really?** — decided from bytes, never from the name.
2. **Can it be installed here, and how?** — decided from the running
   distribution and architecture.

## Detection pipeline

```
validate_package_file   canonicalise, regular file, non-empty, ≤ 16 GiB
        │
        ▼
read_prefix(512 bytes)
        │
        ├── "!<arch>\n"                    → Deb
        ├── ed ab ee bd                    → Rpm
        ├── 7f 45 4c 46  (ELF)             → find squashfs → AppImage, else reject
        ├── zstd / xz / gzip / bz2 magic   → tar with .PKGINFO? → Arch, else reject
        ├── "ustar" at offset 257          → tar with .PKGINFO? → Arch, else reject
        └── otherwise                      → reject
        │
        ▼
format-specific parser (bounded, in memory, no execution, no extraction)
        │
        ▼
compat::check  +  compat::install_method
```

Detection is only the first gate: `deb::parse`, `rpm::parse`,
`arch::parse` and `appimage::parse` each perform structural validation,
so a file that has the right magic but is truncated, corrupt or
internally inconsistent is reported as malformed rather than shown with
invented metadata.

| Format | First gate (magic) | Second gate (structure) |
| --- | --- | --- |
| Debian | `!<arch>\n` | `debian-binary` entry, parseable `control.tar.gz` containing `control` |
| RPM | `ed ab ee bd` lead | header index/store sizes fit the file; a `NAME` tag must exist |
| Arch | zstd/xz/gzip/bz2 or `ustar` | archive lists a `.PKGINFO` with a `pkgname` field |
| AppImage | `7f 45 4c 46` ELF | `.fs_offset` section or an 8 MiB probe finds a valid squashfs superblock |

An ELF file with no embedded squashfs is **not** an AppImage and says so:
*"this ELF file has no embedded squashfs filesystem, so it is not a
Type-2 AppImage."*

## Distribution families

`system::distro` parses `/etc/os-release` (`ID`, `ID_LIKE`) into a
family. Detection is by identity, not by which executable happens to
exist:

| Family | Recognised `ID` / `ID_LIKE` values | Native manager |
| --- | --- | --- |
| `Debian` | debian, ubuntu, linuxmint, mint, pop, elementary, kali, raspbian, devuan, zorin, neon, deepin, parrot, gnuinos | APT (`apt`) |
| `Fedora` | fedora, rhel, centos, rocky, almalinux, ol, oracle, amzn, nobara, ultramarine, risios | DNF (`dnf`, `dnf5`) |
| `Suse` | suse, sles, sled, opensuse, opensuse-tumbleweed, opensuse-leap, tumbleweed, leap, kalpa, slowroll | Zypper (`zypper`) |
| `Arch` | arch, archlinux, cachyos, manjaro, endeavouros, garuda, artix, arcolinux, rebornos, hyperbola | pacman (`pacman`) |
| `Unknown` | anything else | none — packages are inspectable but not installable |

`ID` is tried first, then every `ID_LIKE` entry in order, so a
derivative such as `pop` (`ID_LIKE=ubuntu debian`) resolves to
`Debian` even though `pop` is not in the list itself. When `/etc/os-release` is absent the
family is `Unknown` and every native install is refused with an
explanation — never guessed at.

Manager availability is checked separately: a Debian system without
`apt` installed still gets a *compatible* verdict, but an
`Unsupported { reason: "APT is not installed on this system" }` method.

## Architecture

`system::architecture` maps the host (`uname -m`) and each package's
declared architecture onto one `Arch` value, then compares them:

* universal architectures (`all`, `noarch`, `any`, `src`) always match;
* otherwise the package's declared architecture is canonicalised
  (`amd64` → `x86_64`, `i386` → `i686`, `aarch64` → `aarch64`, …) and
  must equal the host exactly;
* 32-bit packages on a 64-bit host are **not** accepted implicitly —
  that would require multiarch configuration DropInstall does not
  assume;
* a mismatch is reported with an alternative — *"Download a build for
  x86_64 from the publisher"* — as the first entry, and an
  unrecognisable architecture is reported as such rather than guessed.

## Compatibility matrix

`compat::check` produces the verdict shown on the details page:

| Package ↓ / Host → | Debian | Fedora | openSUSE | Arch | Unknown |
| --- | --- | --- | --- | --- | --- |
| `.deb` | ✅ APT | ❌ | ❌ | ❌ | ❌ |
| `.rpm` | ❌ | ✅ DNF | ✅ Zypper | ❌ | ❌ |
| `.pkg.tar.*` | ❌ | ❌ | ❌ | ✅ pacman | ❌ |
| `.AppImage` | ✅ | ✅ | ✅ | ✅ | ✅ |

DropInstall does not try to distinguish which flavour of RPM you have;
the package manager itself refuses a package whose dependencies it
cannot satisfy, and that error is reported verbatim on the completion
page. The same applies to an `.rpm` whose payload architecture does not
match the host.

Every ❌ cell is accompanied by `alternatives`:

1. *"Search your distribution's repositories for a native build of this
   application"*
2. *"Look for an AppImage, Flatpak or Snap of this application"*
3. *"Check the developer's website for supported installation methods"*

plus, for architecture mismatches, *"Download a build for \<host arch\>
from the publisher"*.

**Nothing is ever converted.** There is no `alien`, no `rpm2cpio`, no
repackaging path anywhere in DropInstall.

## Installation methods

| Method | Command shape | Elevation |
| --- | --- | --- |
| APT | `pkexec apt install -y <path>` | polkit |
| DNF | `pkexec dnf install -y <path>` | polkit |
| Zypper | `pkexec zypper --non-interactive install <path>` | polkit |
| pacman | `pkexec pacman -U --noconfirm <path>` | polkit |
| AppImage integration | in-process copy + chmod + desktop entry | none |

Arguments are built by pure `build_spec(program, package)` functions in
`installer/{apt,dnf,zypper,pacman}.rs`, each covered by a test that feeds
it a hostile file name and asserts the result is still a flat argv vector.

## AppImage integration

For an AppImage DropInstall does not "install" anything system-wide. It:

1. reads the embedded `.desktop` entry and icon from the squashfs
   (in memory, never extracted to disk);
2. derives an integration id `di-<slug>` from the application name;
3. refuses if that id is already integrated (`AlreadyExists`);
4. copies the AppImage to `~/.local/share/dropinstall/apps/<id>/` and
   `chmod 0755` it;
5. writes `~/.local/share/applications/di-<id>.desktop` with a quoted
   `Exec=` line;
6. installs the icon into the user's hicolor tree;
7. refreshes the desktop/icon caches.

If any step fails, everything created in that attempt is rolled back.
Uninstalling uses the recorded paths only, and only inside the managed
directories.

## What inspection deliberately does *not* do

* run `postinst`, `%post` or `.install` scripts;
* extract anything to disk;
* query the network;
* ask the package manager anything (that is a separate, post-confirmation
  step);
* trust the file name, the MIME type reported by the desktop, or the
  file's permissions.
