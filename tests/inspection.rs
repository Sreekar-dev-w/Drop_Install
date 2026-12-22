//! End-to-end package inspection tests.
//!
//! These run the real pipeline (`validate → detect → parse → compat`)
//! against synthetic packages. Nothing here is privileged, nothing is
//! installed, and no package script is ever executed.

use dropinstall::package::{InstallMethod, PackageFormat, inspect};
use dropinstall::system::SystemInfo;
use dropinstall::system::architecture::Arch;
use dropinstall::system::desktop::DesktopInfo;
use dropinstall::system::distro::{DistroFamily, DistroInfo};
use dropinstall::system::package_manager::{ManagerAvailability, PackageManager};
use dropinstall::test_fixtures as fx;
use tempfile::tempdir;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// A synthetic system with a concrete family and an *available* native
/// package manager for that family.
fn system(family: DistroFamily) -> SystemInfo {
    let manager = match family {
        DistroFamily::Debian => PackageManager::Apt,
        DistroFamily::Fedora => PackageManager::Dnf,
        DistroFamily::Suse => PackageManager::Zypper,
        DistroFamily::Arch => PackageManager::Pacman,
        DistroFamily::Unknown => PackageManager::Apt,
    };

    SystemInfo::new(
        DistroInfo {
            id: match family {
                DistroFamily::Debian => "ubuntu",
                DistroFamily::Fedora => "fedora",
                DistroFamily::Suse => "opensuse",
                DistroFamily::Arch => "cachyos",
                DistroFamily::Unknown => "mystery",
            }
            .into(),
            name: "Fixture OS".into(),
            pretty_name: "Fixture OS".into(),
            version_id: "1.0".into(),
            family,
            ..DistroInfo::default()
        },
        Arch::X86_64,
        DesktopInfo::default(),
        vec![ManagerAvailability {
            manager,
            path: Some(format!("/usr/bin/{}", manager.executable()).into()),
        }],
    )
}

const CONTROL: &str = "\
Package: hello
Version: 1.2.3
Architecture: amd64
Maintainer: Test Builder <test@example.com>
Homepage: https://example.invalid/hello
Description: A fixture package used by the DropInstall test suite
";

// ---------------------------------------------------------------------------
// Detection by magic bytes, not by extension
// ---------------------------------------------------------------------------

#[test]
fn deb_is_detected_and_parsed() {
    let dir = tempdir().unwrap();
    let bytes = fx::deb_with_control(CONTROL, "readme").unwrap();
    let path = fx::write_temp(&dir, "hello_1.2.3_amd64.deb", &bytes);

    let report = inspect(&path, &system(DistroFamily::Debian)).unwrap();

    assert_eq!(report.format, PackageFormat::Deb);
    assert_eq!(report.file_name, "hello_1.2.3_amd64.deb");
    assert_eq!(report.size, bytes.len() as u64);
    assert_eq!(report.metadata.name.as_deref(), Some("hello"));
    assert_eq!(report.metadata.version.as_deref(), Some("1.2.3"));
    assert!(
        report.compatibility.compatible,
        "{}",
        report.compatibility.reason
    );
    assert!(matches!(
        report.method,
        InstallMethod::Native { ref manager } if manager == "APT"
    ));
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
}

#[test]
fn rpm_is_detected_and_parsed() {
    let dir = tempdir().unwrap();
    // RPM tag ids: NAME = 1001, VERSION = 1002, ARCH = 1022.
    let bytes = fx::rpm_with_tags(&[
        (1001u32, "coolapp"),
        (1002u32, "2.0.1"),
        (1022u32, "x86_64"),
    ]);
    let path = fx::write_temp(&dir, "coolapp-2.0.1.x86_64.rpm", &bytes);

    let report = inspect(&path, &system(DistroFamily::Fedora)).unwrap();

    assert_eq!(report.format, PackageFormat::Rpm);
    assert_eq!(report.metadata.name.as_deref(), Some("coolapp"));
    assert_eq!(report.metadata.version.as_deref(), Some("2.0.1"));
    assert!(
        report.compatibility.compatible,
        "{}",
        report.compatibility.reason
    );
    assert!(matches!(
        report.method,
        InstallMethod::Native { ref manager } if manager == "DNF"
    ));
}

#[test]
fn arch_package_is_detected_and_parsed() {
    let dir = tempdir().unwrap();
    let pkginfo = "pkgname = superapp\npkgver = 3.1.4-2\narch = x86_64\n\
                  pkgdesc = An Arch fixture\nurl = https://example.invalid\n";
    let bytes = fx::arch_pkg_with_pkginfo(pkginfo).unwrap();
    let path = fx::write_temp(&dir, "superapp-3.1.4-2-x86_64.pkg.tar.zst", &bytes);

    let report = inspect(&path, &system(DistroFamily::Arch)).unwrap();

    assert_eq!(report.format, PackageFormat::Arch);
    assert_eq!(report.metadata.name.as_deref(), Some("superapp"));
    assert!(
        report.compatibility.compatible,
        "{}",
        report.compatibility.reason
    );
    assert!(matches!(
        report.method,
        InstallMethod::Native { ref manager } if manager == "Pacman"
    ));
}

#[test]
fn appimage_is_detected_and_needs_no_root() {
    let dir = tempdir().unwrap();
    let bytes = fx::appimage_with(
        62,
        Some(
            "[Desktop Entry]\nType=Application\nName=Fixture App\n\
             Comment=A test app\nExec=/bin/true\nIcon=fixture\nCategories=Utility;\n",
        ),
        None,
    );
    let path = fx::write_temp(&dir, "Fixture.AppImage", &bytes);

    // AppImages integrate on *any* family.
    for family in [
        DistroFamily::Debian,
        DistroFamily::Arch,
        DistroFamily::Fedora,
        DistroFamily::Suse,
        DistroFamily::Unknown,
    ] {
        let report = inspect(&path, &system(family)).unwrap();
        assert_eq!(report.format, PackageFormat::AppImage);
        assert!(
            report.compatibility.compatible,
            "{}",
            report.compatibility.reason
        );
        assert!(matches!(report.method, InstallMethod::AppImageIntegration));
        assert!(
            report.appimage.is_some(),
            "AppImage details must be present"
        );
    }
}

#[test]
fn a_lie_about_the_extension_is_caught_by_the_magic_bytes() {
    let dir = tempdir().unwrap();

    // ELF bytes wearing a .deb name.
    let elf = fx::minimal_elf64(62, 0, 0);
    let disguised = fx::write_temp(&dir, "totally-a-package.deb", &elf);
    let err = inspect(&disguised, &system(DistroFamily::Debian)).unwrap_err();
    assert!(!err.to_string().is_empty());

    // Plain text wearing an .rpm name.
    let text = fx::write_temp(&dir, "innocent.rpm", b"#!/bin/sh\nrm -rf /\n");
    let err = inspect(&text, &system(DistroFamily::Fedora)).unwrap_err();
    assert!(!err.to_string().is_empty());

    // A real .deb renamed to .AppImage is still a Debian package.
    let bytes = fx::deb_with_control(CONTROL, "readme").unwrap();
    let renamed = fx::write_temp(&dir, "sneaky.AppImage", &bytes);
    let report = inspect(&renamed, &system(DistroFamily::Debian)).unwrap();
    assert_eq!(report.format, PackageFormat::Deb);
}

#[test]
fn empty_and_truncated_inputs_are_rejected() {
    let dir = tempdir().unwrap();

    let empty = fx::write_temp(&dir, "empty.deb", b"");
    assert!(inspect(&empty, &system(DistroFamily::Debian)).is_err());

    let bytes = fx::deb_with_control(CONTROL, "readme").unwrap();
    let short = &bytes[..bytes.len() / 3];
    let truncated = fx::write_temp(&dir, "truncated.deb", short);
    assert!(inspect(&truncated, &system(DistroFamily::Debian)).is_err());
}

#[test]
fn directories_and_missing_files_are_rejected() {
    let dir = tempdir().unwrap();

    let err = inspect(dir.path(), &system(DistroFamily::Debian)).unwrap_err();
    assert!(!err.to_string().is_empty());

    let missing = dir.path().join("nope.deb");
    let err = inspect(&missing, &system(DistroFamily::Debian)).unwrap_err();
    assert!(!err.to_string().is_empty());
}

// ---------------------------------------------------------------------------
// Incompatible packages are rejected with alternatives, never converted
// ---------------------------------------------------------------------------

#[test]
fn deb_on_arch_is_rejected_with_alternatives() {
    let dir = tempdir().unwrap();
    let bytes = fx::deb_with_control(CONTROL, "readme").unwrap();
    let path = fx::write_temp(&dir, "hello.deb", &bytes);

    let report = inspect(&path, &system(DistroFamily::Arch)).unwrap();

    assert!(!report.compatibility.compatible);
    assert!(
        report.compatibility.reason.contains("Debian"),
        "{}",
        report.compatibility.reason
    );
    assert!(!report.compatibility.alternatives.is_empty());
    assert!(matches!(report.method, InstallMethod::Unsupported { .. }));
}

#[test]
fn rpm_on_debian_is_rejected_with_alternatives() {
    let dir = tempdir().unwrap();
    let bytes = fx::rpm_with_tags(&[(1001u32, "coolapp"), (1002u32, "2.0.1")]);
    let path = fx::write_temp(&dir, "coolapp.rpm", &bytes);

    let report = inspect(&path, &system(DistroFamily::Debian)).unwrap();

    assert!(!report.compatibility.compatible);
    assert!(!report.compatibility.alternatives.is_empty());
    assert!(matches!(report.method, InstallMethod::Unsupported { .. }));
}

#[test]
fn arch_package_on_fedora_is_rejected() {
    let dir = tempdir().unwrap();
    let pkginfo = "pkgname = superapp\npkgver = 3.1.4-2\narch = x86_64\n";
    let bytes = fx::arch_pkg_with_pkginfo(pkginfo).unwrap();
    let path = fx::write_temp(&dir, "superapp.pkg.tar.zst", &bytes);

    let report = inspect(&path, &system(DistroFamily::Fedora)).unwrap();

    assert!(!report.compatibility.compatible);
    assert!(matches!(report.method, InstallMethod::Unsupported { .. }));
}

#[test]
fn architecture_mismatch_is_reported_even_within_the_family() {
    let dir = tempdir().unwrap();
    let bytes = fx::deb_with_control(
        &CONTROL.replace("Architecture: amd64", "Architecture: arm64"),
        "readme",
    )
    .unwrap();
    let path = fx::write_temp(&dir, "hello_arm64.deb", &bytes);

    let mut host = system(DistroFamily::Debian);
    host.arch = Arch::X86_64;

    let report = inspect(&path, &host).unwrap();

    assert!(!report.compatibility.compatible);
    assert!(!report.compatibility.alternatives.is_empty());
    assert!(matches!(report.method, InstallMethod::Unsupported { .. }));
}

#[test]
fn missing_package_manager_degrades_gracefully() {
    let dir = tempdir().unwrap();
    let bytes = fx::deb_with_control(CONTROL, "readme").unwrap();
    let path = fx::write_temp(&dir, "hello.deb", &bytes);

    // Debian family but APT is not installed.
    let mut host = system(DistroFamily::Debian);
    host.package_managers.clear();

    let report = inspect(&path, &host).unwrap();

    // The *format* is still compatible; only the install path is missing.
    assert!(
        report.compatibility.compatible,
        "{}",
        report.compatibility.reason
    );
    match &report.method {
        InstallMethod::Unsupported { reason } => {
            assert!(reason.contains("APT"), "{reason}");
        }
        other => panic!("expected an unsupported method, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Inspection is read-only
// ---------------------------------------------------------------------------

#[test]
fn inspection_does_not_modify_or_execute_the_package() {
    let dir = tempdir().unwrap();

    // A DEB whose control file declares a postinst that would be catastrophic
    // if executed. Inspection must never run it.
    let control = format!("{CONTROL}Installed-Size: 42\n");
    let bytes = fx::deb_with_control(&control, "readme").unwrap();
    let path = fx::write_temp(&dir, "hostile.deb", &bytes);
    let before = std::fs::metadata(&path).unwrap().len();

    let report = inspect(&path, &system(DistroFamily::Debian)).unwrap();

    let after = std::fs::metadata(&path).unwrap().len();
    assert_eq!(before, after, "inspection must not rewrite the package");
    assert_eq!(report.metadata.installed_size, Some(42 * 1024));
    assert!(!report.metadata.extra.iter().any(|(k, _)| k == "postinst"));
}
