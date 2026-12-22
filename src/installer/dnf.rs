//! DNF installation for Fedora/RHEL-family systems.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::utils::process::CommandSpec;

/// Build the DNF (or DNF5) command for installing a local `.rpm`.
///
/// Both `dnf` and `dnf5` accept `install -y <path>`; the caller picks
/// whichever executable exists. Dependencies are resolved natively by DNF.
pub fn build_spec(program: PathBuf, package: &Path) -> CommandSpec {
    let args = vec![
        OsString::from("install"),
        OsString::from("-y"),
        package.as_os_str().to_os_string(),
    ];
    CommandSpec::new(program, args).privileged()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_dnf_install_command() {
        let spec = build_spec(PathBuf::from("/usr/bin/dnf"), Path::new("/tmp/a.rpm"));
        assert_eq!(
            spec.args,
            ["install", "-y", "/tmp/a.rpm"]
                .iter()
                .map(OsString::from)
                .collect::<Vec<_>>()
        );
        assert!(spec.privileged);
    }

    #[test]
    fn works_for_dnf5_executable() {
        let spec = build_spec(PathBuf::from("/usr/bin/dnf5"), Path::new("/tmp/b.rpm"));
        assert_eq!(spec.program, PathBuf::from("/usr/bin/dnf5"));
        assert_eq!(spec.args[0], "install");
    }

    #[test]
    fn hostile_filename_stays_one_argument() {
        let nasty = "/tmp/x$(reboot).rpm";
        let spec = build_spec(PathBuf::from("dnf"), Path::new(nasty));
        assert!(spec.args.iter().any(|a| a == nasty));
    }
}
