//! Zypper installation for openSUSE-family systems.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::utils::process::CommandSpec;

/// Build the Zypper command for installing a local `.rpm`.
///
/// `--non-interactive` keeps the package manager from prompting on the
/// terminal (authorization is handled by polkit, not by Zypper).
pub fn build_spec(program: PathBuf, package: &Path) -> CommandSpec {
    let args = vec![
        OsString::from("--non-interactive"),
        OsString::from("install"),
        package.as_os_str().to_os_string(),
    ];
    CommandSpec::new(program, args).privileged()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_zypper_install_command() {
        let spec = build_spec(PathBuf::from("/usr/bin/zypper"), Path::new("/tmp/a.rpm"));
        assert_eq!(
            spec.args,
            ["--non-interactive", "install", "/tmp/a.rpm"]
                .iter()
                .map(OsString::from)
                .collect::<Vec<_>>()
        );
        assert!(spec.privileged);
    }

    #[test]
    fn hostile_filename_stays_one_argument() {
        let nasty = "/tmp/a || b.rpm";
        let spec = build_spec(PathBuf::from("zypper"), Path::new(nasty));
        assert!(spec.args.iter().any(|a| a == nasty));
        assert_eq!(spec.args.len(), 3);
    }
}
