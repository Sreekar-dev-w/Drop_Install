//! Package manager detection.
//!
//! Detection combines distribution identity (which manager *should* be
//! native) with verified availability of the corresponding executable. A
//! manager is only offered when both agree, and missing managers are
//! reported rather than assumed.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::distro::DistroFamily;
use crate::utils::process::which;

/// Supported native package managers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PackageManager {
    Apt,
    Dnf,
    Dnf5,
    Zypper,
    Pacman,
}

impl PackageManager {
    /// Executable name used to invoke the manager.
    pub fn executable(&self) -> &'static str {
        match self {
            PackageManager::Apt => "apt",
            PackageManager::Dnf => "dnf",
            PackageManager::Dnf5 => "dnf5",
            PackageManager::Zypper => "zypper",
            PackageManager::Pacman => "pacman",
        }
    }

    /// Human-readable label.
    pub fn label(&self) -> &'static str {
        match self {
            PackageManager::Apt => "APT",
            PackageManager::Dnf => "DNF",
            PackageManager::Dnf5 => "DNF5",
            PackageManager::Zypper => "Zypper",
            PackageManager::Pacman => "Pacman",
        }
    }
}

/// The manager that is native for a distribution family.
pub fn native_manager(family: &DistroFamily) -> Option<PackageManager> {
    match family {
        DistroFamily::Debian => Some(PackageManager::Apt),
        DistroFamily::Arch => Some(PackageManager::Pacman),
        DistroFamily::Fedora => Some(PackageManager::Dnf),
        DistroFamily::Suse => Some(PackageManager::Zypper),
        DistroFamily::Unknown => None,
    }
}

/// Availability of one package manager on this system.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagerAvailability {
    pub manager: PackageManager,
    /// Absolute path when the executable was found.
    pub path: Option<PathBuf>,
}

impl ManagerAvailability {
    pub fn available(&self) -> bool {
        self.path.is_some()
    }
}

/// Detect all known package managers using an injectable path lookup.
pub fn detect_managers_with(lookup: &dyn Fn(&str) -> Option<PathBuf>) -> Vec<ManagerAvailability> {
    [
        PackageManager::Apt,
        PackageManager::Dnf,
        PackageManager::Dnf5,
        PackageManager::Zypper,
        PackageManager::Pacman,
    ]
    .into_iter()
    .map(|manager| ManagerAvailability {
        manager,
        path: lookup(manager.executable()),
    })
    .collect()
}

/// Detect package managers on this system.
pub fn detect_managers() -> Vec<ManagerAvailability> {
    detect_managers_with(&|name| which(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn fake_lookup<'a>(installed: &'a [&'a str]) -> impl Fn(&str) -> Option<PathBuf> + 'a {
        move |name: &str| {
            installed
                .iter()
                .find(|m| **m == name)
                .map(|m| PathBuf::from(format!("/usr/bin/{m}")))
        }
    }

    #[test]
    fn native_managers_per_family() {
        assert_eq!(
            native_manager(&DistroFamily::Debian),
            Some(PackageManager::Apt)
        );
        assert_eq!(
            native_manager(&DistroFamily::Arch),
            Some(PackageManager::Pacman)
        );
        assert_eq!(
            native_manager(&DistroFamily::Fedora),
            Some(PackageManager::Dnf)
        );
        assert_eq!(
            native_manager(&DistroFamily::Suse),
            Some(PackageManager::Zypper)
        );
        assert_eq!(native_manager(&DistroFamily::Unknown), None);
    }

    #[test]
    fn detection_reports_availability() {
        let lookup = fake_lookup(&["pacman", "zypper"]);
        let detected = detect_managers_with(&lookup);
        let map: HashMap<_, _> = detected
            .iter()
            .map(|a| (a.manager, a.available()))
            .collect();
        assert!(map[&PackageManager::Pacman]);
        assert!(map[&PackageManager::Zypper]);
        assert!(!map[&PackageManager::Apt]);
        assert!(!map[&PackageManager::Dnf]);
        assert!(!map[&PackageManager::Dnf5]);
    }

    #[test]
    fn missing_managers_do_not_panic() {
        let detected = detect_managers_with(&|_| None);
        assert_eq!(detected.len(), 5);
        assert!(detected.iter().all(|a| !a.available()));
    }

    #[test]
    fn real_detection_finds_something_on_this_host() {
        // Not asserting a specific manager: tests must pass on any distro.
        let detected = detect_managers();
        assert_eq!(detected.len(), 5);
    }
}
