//! Compatibility and installation-method decisions.
//!
//! This is the policy layer that answers: *can this package be installed
//! natively on this system, and if so, how?* It is deliberately strict —
//! foreign formats are never converted or force-installed.

use super::{Compatibility, InstallMethod, PackageFormat};
use crate::system::SystemInfo;
use crate::system::architecture::{self, Arch};
use crate::system::package_manager::PackageManager;

/// Alternatives offered whenever a package cannot be installed natively.
fn generic_alternatives() -> Vec<String> {
    vec![
        "Search your distribution's repositories for a native build of this application".into(),
        "Look for an AppImage, Flatpak or Snap of this application".into(),
        "Check the developer's website for supported installation methods".into(),
    ]
}

/// Decide whether `format` + `arch` can be installed on `system`.
pub fn check(format: PackageFormat, arch: &Arch, system: &SystemInfo) -> Compatibility {
    // References don't specify an architecture; Flatpak resolves the host build.
    if format == PackageFormat::FlatpakRef {
        return Compatibility::ok("Flatpak selects the build for this system when installed");
    }
    // Architecture must match (universal arches always pass on native packages).
    if let Err(reason) = architecture::compatible(&system.arch, arch) {
        let mut alternatives = generic_alternatives();
        alternatives.insert(
            0,
            format!("Download a build for {} from the publisher", system.arch),
        );
        return Compatibility::incompatible(reason, alternatives);
    }

    // 2. Format must belong to this distribution's ecosystem.
    let family = &system.distro.family;
    match format {
        PackageFormat::Deb => {
            if matches!(family, crate::system::distro::DistroFamily::Debian) {
                Compatibility::ok(format!(
                    "Debian package matches {}",
                    system.distro.describe()
                ))
            } else {
                Compatibility::incompatible(
                    format!(
                        "DEB packages can only be installed natively on Debian-family \
                         systems; this is {}",
                        system.distro.describe()
                    ),
                    generic_alternatives(),
                )
            }
        }
        PackageFormat::Rpm => {
            if matches!(
                family,
                crate::system::distro::DistroFamily::Fedora
                    | crate::system::distro::DistroFamily::Suse
            ) {
                Compatibility::ok(format!("RPM package matches {}", system.distro.describe()))
            } else {
                Compatibility::incompatible(
                    format!(
                        "RPM packages can only be installed natively on Fedora/RHEL or \
                         openSUSE-family systems; this is {}",
                        system.distro.describe()
                    ),
                    generic_alternatives(),
                )
            }
        }
        PackageFormat::Arch => {
            if matches!(family, crate::system::distro::DistroFamily::Arch) {
                Compatibility::ok(format!("Arch package matches {}", system.distro.describe()))
            } else {
                Compatibility::incompatible(
                    format!(
                        "Arch packages can only be installed natively on Arch-family \
                         systems; this is {}",
                        system.distro.describe()
                    ),
                    generic_alternatives(),
                )
            }
        }
        PackageFormat::AppImage => Compatibility::ok(
            "AppImage integrates for the current user and runs on any compatible architecture",
        ),
        PackageFormat::FlatpakRef | PackageFormat::FlatpakBundle => {
            Compatibility::ok("Flatpak installs for the current user on compatible systems")
        }
    }
}

/// Determine the concrete installation method for a *compatible* package.
pub fn install_method(
    format: PackageFormat,
    system: &SystemInfo,
    compatibility: &Compatibility,
) -> InstallMethod {
    if !compatibility.compatible {
        return InstallMethod::Unsupported {
            reason: compatibility.reason.clone(),
        };
    }

    match format {
        PackageFormat::AppImage => InstallMethod::AppImageIntegration,
        PackageFormat::FlatpakRef | PackageFormat::FlatpakBundle => {
            if crate::utils::process::which("flatpak").is_some() {
                InstallMethod::FlatpakUser
            } else {
                InstallMethod::Unsupported {
                    reason: "Flatpak is not installed on this system".into(),
                }
            }
        }
        PackageFormat::Deb => {
            let apt = PackageManager::Apt;
            if system.manager_available(apt) {
                InstallMethod::Native {
                    manager: apt.label().to_string(),
                }
            } else {
                InstallMethod::Unsupported {
                    reason: "APT is not installed on this system".into(),
                }
            }
        }
        PackageFormat::Rpm => match system.distro.family {
            crate::system::distro::DistroFamily::Fedora => {
                if system.manager_available(PackageManager::Dnf)
                    || system.manager_available(PackageManager::Dnf5)
                {
                    InstallMethod::Native {
                        manager: PackageManager::Dnf.label().to_string(),
                    }
                } else {
                    InstallMethod::Unsupported {
                        reason: "DNF is not installed on this system".into(),
                    }
                }
            }
            crate::system::distro::DistroFamily::Suse => {
                if system.manager_available(PackageManager::Zypper) {
                    InstallMethod::Native {
                        manager: PackageManager::Zypper.label().to_string(),
                    }
                } else {
                    InstallMethod::Unsupported {
                        reason: "Zypper is not installed on this system".into(),
                    }
                }
            }
            _ => InstallMethod::Unsupported {
                reason: "no native RPM package manager for this distribution".into(),
            },
        },
        PackageFormat::Arch => {
            if system.manager_available(PackageManager::Pacman) {
                InstallMethod::Native {
                    manager: PackageManager::Pacman.label().to_string(),
                }
            } else {
                InstallMethod::Unsupported {
                    reason: "pacman is not installed on this system".into(),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::architecture::Arch;
    use crate::system::desktop::DesktopInfo;
    use crate::system::distro::{DistroFamily, DistroInfo};
    use crate::system::package_manager::{ManagerAvailability, PackageManager};
    use std::path::PathBuf;

    fn distro(id: &str, family: DistroFamily) -> DistroInfo {
        DistroInfo {
            id: id.into(),
            pretty_name: id.into(),
            family,
            ..Default::default()
        }
    }

    fn system(distro: DistroInfo, arch: Arch, managers: &[PackageManager]) -> SystemInfo {
        SystemInfo::new(
            distro,
            arch,
            DesktopInfo::default(),
            managers
                .iter()
                .map(|m| ManagerAvailability {
                    manager: *m,
                    path: Some(PathBuf::from("/usr/bin/x")),
                })
                .collect(),
        )
    }

    #[test]
    fn deb_on_ubuntu_with_apt_is_native() {
        let sys = system(
            distro("ubuntu", DistroFamily::Debian),
            Arch::X86_64,
            &[PackageManager::Apt],
        );
        let compat = check(PackageFormat::Deb, &Arch::X86_64, &sys);
        assert!(compat.compatible);
        assert!(matches!(
            install_method(PackageFormat::Deb, &sys, &compat),
            InstallMethod::Native { ref manager } if manager == "APT"
        ));
    }

    #[test]
    fn deb_on_arch_is_incompatible_with_alternatives() {
        let sys = system(
            distro("cachyos", DistroFamily::Arch),
            Arch::X86_64,
            &[PackageManager::Pacman],
        );
        let compat = check(PackageFormat::Deb, &Arch::X86_64, &sys);
        assert!(!compat.compatible);
        assert!(compat.reason.contains("Debian-family"));
        assert!(!compat.alternatives.is_empty());
        assert!(matches!(
            install_method(PackageFormat::Deb, &sys, &compat),
            InstallMethod::Unsupported { .. }
        ));
    }

    #[test]
    fn rpm_on_fedora_and_opensuse() {
        let fedora = system(
            distro("fedora", DistroFamily::Fedora),
            Arch::X86_64,
            &[PackageManager::Dnf],
        );
        let compat = check(PackageFormat::Rpm, &Arch::X86_64, &fedora);
        assert!(compat.compatible);
        assert!(matches!(
            install_method(PackageFormat::Rpm, &fedora, &compat),
            InstallMethod::Native { .. }
        ));

        let suse = system(
            distro("opensuse-tumbleweed", DistroFamily::Suse),
            Arch::X86_64,
            &[PackageManager::Zypper],
        );
        assert!(check(PackageFormat::Rpm, &Arch::X86_64, &suse).compatible);
    }

    #[test]
    fn rpm_on_ubuntu_is_incompatible() {
        let sys = system(
            distro("ubuntu", DistroFamily::Debian),
            Arch::X86_64,
            &[PackageManager::Apt],
        );
        let compat = check(PackageFormat::Rpm, &Arch::X86_64, &sys);
        assert!(!compat.compatible);
        assert!(compat.reason.contains("RPM"));
    }

    #[test]
    fn arch_pkg_on_cachyos_is_native() {
        let sys = system(
            distro("cachyos", DistroFamily::Arch),
            Arch::X86_64,
            &[PackageManager::Pacman],
        );
        let compat = check(PackageFormat::Arch, &Arch::X86_64, &sys);
        assert!(compat.compatible);
        assert!(matches!(
            install_method(PackageFormat::Arch, &sys, &compat),
            InstallMethod::Native { ref manager } if manager == "Pacman"
        ));
    }

    #[test]
    fn arch_pkg_on_fedora_is_incompatible() {
        let sys = system(
            distro("fedora", DistroFamily::Fedora),
            Arch::X86_64,
            &[PackageManager::Dnf],
        );
        let compat = check(PackageFormat::Arch, &Arch::X86_64, &sys);
        assert!(!compat.compatible);
        assert!(compat.reason.contains("Arch-family"));
    }

    #[test]
    fn architecture_mismatch_beats_format_match() {
        let sys = system(
            distro("ubuntu", DistroFamily::Debian),
            Arch::X86_64,
            &[PackageManager::Apt],
        );
        let compat = check(PackageFormat::Deb, &Arch::Aarch64, &sys);
        assert!(!compat.compatible);
        assert!(compat.reason.contains("aarch64"));
        assert!(compat.alternatives[0].contains("x86_64"));
    }

    #[test]
    fn appimage_always_compatible_when_arch_matches() {
        let sys = system(
            distro("cachyos", DistroFamily::Arch),
            Arch::X86_64,
            &[PackageManager::Pacman],
        );
        let compat = check(PackageFormat::AppImage, &Arch::X86_64, &sys);
        assert!(compat.compatible);
        assert!(matches!(
            install_method(PackageFormat::AppImage, &sys, &compat),
            InstallMethod::AppImageIntegration
        ));
    }

    #[test]
    fn missing_manager_disables_installation() {
        let sys = system(distro("ubuntu", DistroFamily::Debian), Arch::X86_64, &[]);
        let compat = check(PackageFormat::Deb, &Arch::X86_64, &sys);
        assert!(compat.compatible, "format is compatible");
        assert!(matches!(
            install_method(PackageFormat::Deb, &sys, &compat),
            InstallMethod::Unsupported { ref reason } if reason.contains("APT")
        ));
    }

    #[test]
    fn universal_arch_ok_everywhere() {
        let sys = system(
            distro("fedora", DistroFamily::Fedora),
            Arch::Aarch64,
            &[PackageManager::Dnf],
        );
        let compat = check(PackageFormat::Rpm, &Arch::Other("noarch".into()), &sys);
        assert!(compat.compatible);
    }
}
