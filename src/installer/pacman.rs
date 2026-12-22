//! Pacman installation for Arch-family systems.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::utils::process::CommandSpec;

/// Build the pacman command for installing a native Arch package.
///
/// `-U` installs straight from the package file and lets pacman resolve
/// dependencies from the configured repositories. The pacman database is
/// only ever touched by pacman itself — DropInstall never writes to it.
pub fn build_spec(program: PathBuf, package: &Path) -> CommandSpec {
    let args = vec![
        OsString::from("-U"),
        OsString::from("--noconfirm"),
        package.as_os_str().to_os_string(),
    ];
    CommandSpec::new(program, args).privileged()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_pacman_u_command() {
        let spec = build_spec(
            PathBuf::from("/usr/bin/pacman"),
            Path::new("/tmp/x.pkg.tar.zst"),
        );
        assert_eq!(
            spec.args,
            ["-U", "--noconfirm", "/tmp/x.pkg.tar.zst"]
                .iter()
                .map(OsString::from)
                .collect::<Vec<_>>()
        );
        assert!(spec.privileged);
        assert_eq!(spec.effective_program(), std::path::Path::new("pkexec"));
    }

    #[test]
    fn hostile_filename_stays_one_argument() {
        let nasty = "/tmp/x -Syu.pkg.tar.zst";
        let spec = build_spec(PathBuf::from("pacman"), Path::new(nasty));
        // The whole path is one argument; flags inside it are inert.
        assert!(spec.args.iter().any(|a| a == nasty));
        assert_eq!(spec.args.len(), 3);
    }
}
