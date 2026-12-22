//! Read-only verification of installed packages.
//!
//! Used to show an honest "management status" in the history screen:
//! DropInstall only claims a package is present when the distribution's own
//! query tool confirms it.

use std::path::PathBuf;
use std::process::Output;

use crate::package::PackageFormat;
use crate::system::SystemInfo;
use crate::system::distro::DistroFamily;
use crate::utils::process::{CommandSpec, run_capture, which};

/// Verified state of a package on this system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstalledState {
    /// The package manager confirms the package is installed.
    Installed,
    /// The package manager confirms the package is not installed.
    NotInstalled,
    /// State could not be determined (tool missing, query failed, …).
    Unknown(String),
}

/// Query tool used to verify a format on a family.
fn query_spec(
    system: &SystemInfo,
    format: PackageFormat,
    name: &str,
    lookup: &dyn Fn(&str) -> Option<PathBuf>,
) -> Result<CommandSpec, String> {
    // Package names are restricted to the character set every distro uses;
    // anything else cannot be verified safely.
    if name.is_empty()
        || name.len() > 200
        || name.starts_with('-')
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.' | '_' | ':'))
    {
        return Err(format!("invalid package name: {name:?}"));
    }

    match (format, &system.distro.family) {
        (PackageFormat::Deb, DistroFamily::Debian) => {
            let program = lookup("dpkg-query").ok_or("dpkg-query not found")?;
            Ok(CommandSpec::new(program, ["-W", "-f=${Status}", name]))
        }
        (PackageFormat::Rpm, DistroFamily::Fedora | DistroFamily::Suse) => {
            let program = lookup("rpm").ok_or("rpm not found")?;
            Ok(CommandSpec::new(program, ["-q", name]))
        }
        (PackageFormat::Arch, DistroFamily::Arch) => {
            let program = lookup("pacman").ok_or("pacman not found")?;
            Ok(CommandSpec::new(program, ["-Q", name]))
        }
        _ => Err("no query tool for this format on this system".into()),
    }
}

/// Verify whether `name` is installed, using an injectable lookup and
/// runner (mocked in tests).
pub fn verify_with(
    system: &SystemInfo,
    format: PackageFormat,
    name: &str,
    lookup: &dyn Fn(&str) -> Option<PathBuf>,
    runner: &dyn Fn(&CommandSpec) -> Result<Output, String>,
) -> InstalledState {
    let spec = match query_spec(system, format, name, lookup) {
        Ok(spec) => spec,
        Err(reason) => return InstalledState::Unknown(reason),
    };
    let output = match runner(&spec) {
        Ok(output) => output,
        Err(e) => return InstalledState::Unknown(format!("query failed: {e}")),
    };

    match (format, output.status.code()) {
        (PackageFormat::Deb, Some(0)) => {
            let text = String::from_utf8_lossy(&output.stdout);
            if text.contains("install ok installed") {
                InstalledState::Installed
            } else {
                InstalledState::NotInstalled
            }
        }
        (PackageFormat::Deb, Some(1)) => {
            let text = String::from_utf8_lossy(&output.stderr);
            if text.contains("no packages found") || text.contains("not installed") {
                InstalledState::NotInstalled
            } else {
                InstalledState::Unknown(format!("dpkg-query exited 1: {}", text.trim()))
            }
        }
        (PackageFormat::Rpm | PackageFormat::Arch, Some(0)) => InstalledState::Installed,
        (PackageFormat::Rpm | PackageFormat::Arch, Some(1)) => InstalledState::NotInstalled,
        (_, Some(code)) => InstalledState::Unknown(format!("query exited with code {code}")),
        (_, None) => InstalledState::Unknown("query terminated by signal".into()),
    }
}

/// Verify on the live system.
pub fn verify(system: &SystemInfo, format: PackageFormat, name: &str) -> InstalledState {
    verify_with(system, format, name, &|n| which(n), &|spec| {
        run_capture(spec).map_err(|e| e.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::architecture::Arch;
    use crate::system::desktop::DesktopInfo;
    use crate::system::distro::DistroInfo;
    use crate::system::package_manager::ManagerAvailability;
    use std::process::{ExitStatus, Output};

    fn system(family: DistroFamily) -> SystemInfo {
        SystemInfo::new(
            DistroInfo {
                id: "test".into(),
                family,
                ..Default::default()
            },
            Arch::X86_64,
            DesktopInfo::default(),
            vec![ManagerAvailability {
                manager: crate::system::package_manager::PackageManager::Pacman,
                path: Some(PathBuf::from("/usr/bin/pacman")),
            }],
        )
    }

    use std::os::unix::process::ExitStatusExt;

    fn output(code: i32, stdout: &str, stderr: &str) -> Output {
        Output {
            // wait(2) encodes the exit code in the high byte.
            status: ExitStatus::from_raw(code << 8),
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    #[test]
    fn pacman_installed_and_missing() {
        let sys = system(DistroFamily::Arch);
        let lookup = |n: &str| Some(PathBuf::from(format!("/usr/bin/{n}")));

        let state = verify_with(&sys, PackageFormat::Arch, "pacman", &lookup, &|_| {
            Ok(output(0, "pacman 7.0.0-1\n", ""))
        });
        assert_eq!(state, InstalledState::Installed);

        let state = verify_with(&sys, PackageFormat::Arch, "nope", &lookup, &|_| {
            Ok(output(1, "", "error: package 'nope' was not found\n"))
        });
        assert_eq!(state, InstalledState::NotInstalled);
    }

    #[test]
    fn deb_status_parsing() {
        let sys = system(DistroFamily::Debian);
        let lookup = |n: &str| Some(PathBuf::from(format!("/usr/bin/{n}")));

        let state = verify_with(&sys, PackageFormat::Deb, "hello", &lookup, &|_| {
            Ok(output(0, "install ok installed", ""))
        });
        assert_eq!(state, InstalledState::Installed);

        let state = verify_with(&sys, PackageFormat::Deb, "hello", &lookup, &|_| {
            Ok(output(
                1,
                "",
                "dpkg-query: no packages found matching hello\n",
            ))
        });
        assert_eq!(state, InstalledState::NotInstalled);
    }

    #[test]
    fn rpm_query_codes() {
        let sys = system(DistroFamily::Fedora);
        let lookup = |n: &str| Some(PathBuf::from(format!("/usr/bin/{n}")));
        let state = verify_with(&sys, PackageFormat::Rpm, "foo", &lookup, &|_| {
            Ok(output(0, "foo-1.0-1.x86_64\n", ""))
        });
        assert_eq!(state, InstalledState::Installed);
        let state = verify_with(&sys, PackageFormat::Rpm, "foo", &lookup, &|_| {
            Ok(output(1, "", "package foo is not installed\n"))
        });
        assert_eq!(state, InstalledState::NotInstalled);
    }

    #[test]
    fn wrong_family_yields_unknown() {
        let sys = system(DistroFamily::Arch);
        let lookup = |n: &str| Some(PathBuf::from(format!("/usr/bin/{n}")));
        let state = verify_with(&sys, PackageFormat::Deb, "hello", &lookup, &|_| {
            Ok(output(0, "", ""))
        });
        assert!(matches!(state, InstalledState::Unknown(_)));
    }

    #[test]
    fn missing_tool_yields_unknown() {
        let sys = system(DistroFamily::Arch);
        let state = verify_with(&sys, PackageFormat::Arch, "foo", &|_| None, &|_| {
            Ok(output(0, "", ""))
        });
        assert!(matches!(state, InstalledState::Unknown(_)));
    }

    #[test]
    fn invalid_package_names_are_refused() {
        let sys = system(DistroFamily::Arch);
        let lookup = |n: &str| Some(PathBuf::from(format!("/usr/bin/{n}")));
        for bad in ["", "has space", "semi;colon", "$(evil)", "-rf"] {
            let state = verify_with(&sys, PackageFormat::Arch, bad, &lookup, &|_| {
                Ok(output(0, "", ""))
            });
            assert!(matches!(state, InstalledState::Unknown(_)), "bad: {bad}");
        }
    }

    #[test]
    fn live_query_of_absent_package_does_not_panic() {
        // Only meaningful when pacman exists; must return a state either way.
        let sys = system(DistroFamily::Arch);
        let state = verify(&sys, PackageFormat::Arch, "definitely-not-installed-xyz");
        assert!(
            matches!(
                state,
                InstalledState::NotInstalled | InstalledState::Unknown(_)
            ),
            "{state:?}"
        );
    }
}
