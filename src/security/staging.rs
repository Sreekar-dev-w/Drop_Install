//! Private snapshots for package-manager handoff. The manager must see the
//! same bytes that DropInstall checked, not an independently reopened source.

use std::fs::{OpenOptions, Permissions};
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path};

use crate::package::{self, Inspection};
use crate::security::validation::limits::MAX_PACKAGE_BYTES;
use crate::system::SystemInfo;

pub struct StagedPackage {
    pub inspection: Inspection,
    _directory: tempfile::TempDir,
}

pub fn stage(expected: &Inspection, system: &SystemInfo) -> Result<StagedPackage, String> {
    stage_inner(expected, system).map_err(|error| format!("Cannot prepare package: {error}"))
}

fn stage_inner(
    expected: &Inspection,
    system: &SystemInfo,
) -> Result<StagedPackage, Box<dyn std::error::Error>> {
    let source_name = expected
        .path
        .file_name()
        .ok_or("missing package filename")?;
    let mut parts = Path::new(source_name).components();
    if !matches!(parts.next(), Some(Component::Normal(_))) || parts.next().is_some() {
        return Err("invalid package filename".into());
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&expected.path)?;
    let before = file.metadata()?;
    if !before.is_file() || before.len() != expected.size || before.len() > MAX_PACKAGE_BYTES {
        return Err("package changed since inspection".into());
    }
    let mut limited = file.take(expected.size + 1);
    let directory = tempfile::Builder::new()
        .prefix("dropinstall-stage-")
        .permissions(Permissions::from_mode(0o700))
        .tempdir()?;
    let path = directory.path().join(source_name);
    let mut destination = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    if io::copy(&mut limited, &mut destination)? != expected.size {
        return Err("package changed while being copied".into());
    }
    let after = limited.into_inner().metadata()?;
    if (
        before.len(),
        before.mtime(),
        before.mtime_nsec(),
        before.ctime(),
        before.ctime_nsec(),
    ) != (
        after.len(),
        after.mtime(),
        after.mtime_nsec(),
        after.ctime(),
        after.ctime_nsec(),
    ) {
        return Err("package changed while being copied".into());
    }
    destination.sync_all()?;
    let fresh = package::inspect(&path, system)?;
    if fresh.format != expected.format
        || fresh.arch != expected.arch
        || !fresh.compatibility.compatible
        || fresh.metadata.name != expected.metadata.name
        || fresh.metadata.version != expected.metadata.version
        || fresh.metadata.extra != expected.metadata.extra
    {
        return Err(
            "the staged package no longer matches the inspected package; review it again".into(),
        );
    }
    if fresh.format == package::PackageFormat::Arch {
        package::arch::verify_for_install(&path)?;
    }
    Ok(StagedPackage {
        inspection: fresh,
        _directory: directory,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn stage_reinspects_applicable_flatpak_without_invoking_it() {
        let source = tempfile::tempdir().unwrap();
        let input = source.path().join("example.flatpakref");
        std::fs::write(&input, b"[Flatpak Ref]\nName=org.example.App\nUrl=https://example.org/flatpak/\nGPGKey=YWJjZGVmZ2hpams=\n").unwrap();
        let system = SystemInfo::detect();
        let inspection = package::inspect(&input, &system).unwrap();
        let staged = stage(&inspection, &system).unwrap();
        let staged_path = staged.inspection.path.clone();
        assert_ne!(input, staged_path);
        assert_eq!(
            std::fs::metadata(staged_path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let reviewed_bytes = std::fs::read(&staged_path).unwrap();
        assert_eq!(
            std::fs::metadata(&staged_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let target = source.path().join("other");
        std::fs::rename(&input, &target).unwrap();
        symlink(&target, &input).unwrap();
        std::fs::write(&target, b"source no longer contains the reviewed package").unwrap();
        assert_eq!(std::fs::read(&staged_path).unwrap(), reviewed_bytes);
        assert!(stage(&inspection, &system).is_err());
        drop(staged);
        assert!(!staged_path.exists());
    }
}
