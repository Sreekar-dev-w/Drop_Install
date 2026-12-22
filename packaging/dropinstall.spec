# RPM packaging for Fedora / RHEL / CentOS (DNF family).
#
# The build is offline (`--frozen`): generate a vendor tarball with
#   cargo vendor > vendor.tar.xz
# and add it to Source1 plus the `.cargo/config.toml` it produces, or drop
# `--frozen` when building on a networked builder.
Name:           dropinstall
Version:        0.1.0
Release:        1%{?dist}
Summary:        Safely inspect and install .deb, .rpm, .AppImage and Arch packages

License:        GPL-3.0-or-later
URL:            https://github.com/dropinstall/dropinstall
Source0:        %{url}/archive/v%{version}/%{name}-%{version}.tar.gz

BuildRequires:  cargo
BuildRequires:  rust
BuildRequires:  gcc
BuildRequires:  pkgconfig(gtk4)
BuildRequires:  pkgconfig(libadwaita-1)
BuildRequires:  make

Requires:       gtk4
Requires:       libadwaita
Recommends:     polkit

%description
DropInstall is a native GTK4 application that shows you exactly what is
inside a .deb, .rpm, .AppImage or Arch package before anything is
installed. Packages are identified by their content rather than their
file extension, inspection never runs install scripts or extracts
archives to disk, and incompatible packages are refused with an
explanation instead of being force-converted.

Native installs go through the distribution's own package manager
(APT, DNF, Zypper or pacman) with administrator authentication handled
by polkit. AppImages are integrated into the current user account
without any privileges.

%prep
%autosetup

%build
%set_build_flags
cargo build --release --frozen

%check
cargo test --frozen --all-targets

%install
make DESTDIR=%{buildroot} PREFIX=%{_prefix} install

%files
%license LICENSE
%license %{_datadir}/doc/dropinstall/thinking-orbs.MIT.txt
%license %{_datadir}/doc/dropinstall/mactahoe.MIT.txt
%doc README.md
%{_bindir}/dropinstall
%{_datadir}/applications/io.github.dropinstall.DropInstall.desktop
%{_datadir}/metainfo/io.github.dropinstall.DropInstall.metainfo.xml
%{_datadir}/mime/packages/dropinstall.xml
%{_datadir}/icons/hicolor/scalable/apps/io.github.dropinstall.DropInstall.svg

%changelog
* Mon Dec 21 2026 DropInstall contributors <dropinstall@example.invalid> - 0.1.0-1
- Initial release
