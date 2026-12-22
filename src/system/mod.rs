//! System detection: distribution, architecture, desktop session and
//! package manager availability.

pub mod architecture;
pub mod desktop;
pub mod distro;
pub mod package_manager;

use serde::{Deserialize, Serialize};

use architecture::Arch;
use desktop::DesktopInfo;
use distro::DistroInfo;
use package_manager::{ManagerAvailability, PackageManager};

/// Aggregated snapshot of the host system.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemInfo {
    pub distro: DistroInfo,
    pub arch: Arch,
    pub desktop: DesktopInfo,
    pub package_managers: Vec<ManagerAvailability>,
}

impl SystemInfo {
    /// Detect everything from the live system.
    pub fn detect() -> Self {
        Self {
            distro: DistroInfo::detect(),
            arch: architecture::host_arch(),
            desktop: DesktopInfo::detect(),
            package_managers: package_manager::detect_managers(),
        }
    }

    /// Build from explicit parts (tests / previews).
    pub fn new(
        distro: DistroInfo,
        arch: Arch,
        desktop: DesktopInfo,
        package_managers: Vec<ManagerAvailability>,
    ) -> Self {
        Self {
            distro,
            arch,
            desktop,
            package_managers,
        }
    }

    /// The distribution's native package manager (regardless of availability).
    pub fn native_manager(&self) -> Option<PackageManager> {
        package_manager::native_manager(&self.distro.family)
    }

    /// Whether a specific manager's executable is present.
    pub fn manager_available(&self, manager: PackageManager) -> bool {
        self.package_managers
            .iter()
            .find(|a| a.manager == manager)
            .is_some_and(ManagerAvailability::available)
    }

    /// The native manager *and* its availability, or `None` when the
    /// distribution has no known native manager.
    pub fn native_manager_status(&self) -> Option<(PackageManager, bool)> {
        self.native_manager()
            .map(|m| (m, self.manager_available(m)))
    }

    /// Short description for the UI.
    pub fn describe(&self) -> String {
        format!(
            "{} · {} · {}",
            self.distro.describe(),
            self.arch,
            self.desktop.describe()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use package_manager::ManagerAvailability;
    use std::path::PathBuf;

    fn mgr(m: PackageManager, found: bool) -> ManagerAvailability {
        ManagerAvailability {
            manager: m,
            path: found.then(|| PathBuf::from("/usr/bin/x")),
        }
    }

    #[test]
    fn system_info_composes() {
        let info = SystemInfo::new(
            DistroInfo::parse_os_release("ID=cachyos\nID_LIKE=arch\nPRETTY_NAME=\"CachyOS\""),
            Arch::X86_64,
            DesktopInfo::default(),
            vec![
                mgr(PackageManager::Pacman, true),
                mgr(PackageManager::Apt, false),
            ],
        );
        assert_eq!(info.native_manager(), Some(PackageManager::Pacman));
        assert!(info.manager_available(PackageManager::Pacman));
        assert!(!info.manager_available(PackageManager::Apt));
        assert_eq!(
            info.native_manager_status(),
            Some((PackageManager::Pacman, true))
        );
        assert!(info.describe().contains("CachyOS"));
        assert!(info.describe().contains("x86_64"));
    }

    #[test]
    fn unknown_distro_has_no_native_manager() {
        let info = SystemInfo::new(
            DistroInfo::default(),
            Arch::X86_64,
            DesktopInfo::default(),
            vec![],
        );
        assert_eq!(info.native_manager(), None);
        assert_eq!(info.native_manager_status(), None);
    }

    #[test]
    fn live_detection_is_sane() {
        let info = SystemInfo::detect();
        assert!(!info.distro.id.is_empty());
        assert!(!info.package_managers.is_empty());
    }
}
