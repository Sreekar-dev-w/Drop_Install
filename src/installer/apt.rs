//! APT installation for Debian-family systems.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::utils::process::CommandSpec;

/// Build the APT command for installing a local `.deb`.
///
/// `apt install` on a local file resolves dependencies through APT's normal
/// dependency resolution and runs the package's maintainer scripts (as any
/// package installation does). The path is passed as a single argument —
/// never through a shell.
///
/// The returned spec is marked privileged: the caller escalates through
/// polkit (`pkexec`).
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
    fn builds_apt_install_command() {
        let spec = build_spec(PathBuf::from("/usr/bin/apt"), Path::new("/tmp/a.deb"));
        assert_eq!(spec.program, PathBuf::from("/usr/bin/apt"));
        assert_eq!(
            spec.args,
            ["install", "-y", "/tmp/a.deb"]
                .iter()
                .map(OsString::from)
                .collect::<Vec<_>>()
        );
        assert!(spec.privileged);
        assert_eq!(spec.effective_program(), std::path::Path::new("pkexec"));
        assert_eq!(spec.effective_args()[0], OsString::from("/usr/bin/apt"));
    }

    #[test]
    fn arguments_are_not_shell_interpolated() {
        // A hostile filename stays one literal argument.
        let nasty = "/tmp/a; rm -rf /.deb";
        let spec = build_spec(PathBuf::from("apt"), Path::new(nasty));
        assert!(spec.args.iter().any(|a| a == nasty));
        assert_eq!(spec.args.len(), 3);
    }
}
