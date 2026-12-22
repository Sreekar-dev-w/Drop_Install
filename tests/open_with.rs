//! "Open With" and MIME registration regression tests.
//!
//! Reproduces the original defect — DropInstall had no desktop entry in the
//! user's XDG applications directory, so it never appeared in "Open With"
//! for any of the four formats and double-click could not be associated —
//! and pins what replaced it: a valid `%F` desktop entry declaring exactly
//! the four real MIME types, installed user-locally and idempotently, with
//! associations that widen the menu without ever stealing an existing
//! default.

use std::process::Command;

use dropinstall::config::{APP_ID, AppPaths, DESKTOP_FILE_NAME, MIME_PACKAGE_FILE};
use dropinstall::integration::mime::{
    ALL_MIME_TYPES, MIME_APPIMAGE, MIME_ARCH, MIME_DEB, MIME_RPM, desktop_entry, ensure_open_with,
    install_desktop_entry, parse_mimeapps, register_open_with, uninstall_desktop_entry,
    unregister_open_with,
};
use dropinstall::storage::Settings;
use dropinstall::utils::process::which;
use tempfile::tempdir;

fn roots(dir: &std::path::Path) -> AppPaths {
    AppPaths::with_roots(
        dir.join("data"),
        dir.join("config"),
        dir.join("state"),
        dir.join("cache"),
    )
}

fn section(text: &str, name: &str) -> std::collections::BTreeMap<String, String> {
    parse_mimeapps(text).remove(name).unwrap_or_default()
}

#[test]
fn mime_types_are_the_four_real_ones() {
    assert_eq!(MIME_DEB, "application/vnd.debian.binary-package");
    assert_eq!(MIME_RPM, "application/x-rpm");
    assert_eq!(MIME_APPIMAGE, "application/vnd.appimage");
    assert_eq!(MIME_ARCH, "application/x-archpkg");
    assert_eq!(ALL_MIME_TYPES.len(), 4);
}

#[test]
fn desktop_entry_forwards_every_file_and_declares_nothing_invented() {
    let exec = "/usr/local/bin/dropinstall";
    let text = desktop_entry(exec);

    assert!(
        text.starts_with("[Desktop Entry]"),
        "must be a desktop entry"
    );
    assert!(text.contains("Type=Application"));
    assert!(text.contains("Terminal=false"));
    assert!(text.contains(&format!("Icon={APP_ID}")));
    assert!(text.contains(&format!("TryExec={exec}")));

    // `%F`, not `%f`: a multi-selection must arrive in one launch.
    assert!(
        text.contains(&format!("Exec={exec} %F")),
        "Exec must take every file: {text}"
    );
    assert!(
        !text.contains("%f"),
        "a single-file placeholder would drop the other files"
    );

    let declared: Vec<String> = text
        .lines()
        .find_map(|line| line.strip_prefix("MimeType="))
        .expect("MimeType key")
        .split(';')
        .filter(|entry| !entry.is_empty())
        .map(str::to_string)
        .collect();
    assert_eq!(
        declared.len(),
        ALL_MIME_TYPES.len(),
        "no MIME type may be invented: {declared:?}"
    );
    for mime in ALL_MIME_TYPES {
        assert!(
            declared.contains(&mime.to_string()),
            "{mime} must be declared so the file manager offers DropInstall"
        );
    }
}

#[test]
fn desktop_entry_passes_the_spec_validator() {
    let Some(tool) = which("desktop-file-validate") else {
        eprintln!("SKIP: desktop-file-validate not installed");
        return;
    };
    let dir = tempdir().expect("tempdir");
    let path = dir.path().join(DESKTOP_FILE_NAME);
    std::fs::write(&path, desktop_entry("/usr/bin/dropinstall")).expect("write");

    let output = Command::new(tool).arg(&path).output().expect("run");
    assert!(
        output.status.success(),
        "desktop-file-validate rejected the entry:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn installing_the_entry_is_user_local_idempotent_and_touches_only_our_file() {
    let root = tempdir().expect("tempdir");
    let paths = roots(root.path());

    // An unrelated entry that must survive everything we do.
    let other = paths.applications_dir().join("org.example.Other.desktop");
    std::fs::create_dir_all(other.parent().expect("applications dir")).expect("mkdir");
    let other_bytes = "[Desktop Entry]\nType=Application\nName=Other\nExec=other\n";
    std::fs::write(&other, other_bytes).expect("write other");

    let ours = paths.applications_dir().join(DESKTOP_FILE_NAME);
    assert!(!ours.exists());

    assert!(
        install_desktop_entry(&paths, "/usr/bin/dropinstall").expect("install"),
        "a first install must report a change"
    );
    assert!(
        ours.exists(),
        "the entry must land in the XDG applications dir"
    );
    assert!(
        std::fs::read_to_string(&ours)
            .expect("read")
            .contains("Exec=/usr/bin/dropinstall %F")
    );

    assert!(
        !install_desktop_entry(&paths, "/usr/bin/dropinstall").expect("reinstall"),
        "re-installing the same entry must be a no-op"
    );

    // The entry is regenerated from the running binary, so a development
    // build in target/ and an installed /usr/bin build both stay valid.
    assert!(
        install_desktop_entry(&paths, "/opt/dropinstall/dropinstall").expect("move"),
        "moving the executable must refresh the entry"
    );
    assert!(
        std::fs::read_to_string(&ours)
            .expect("read")
            .contains("Exec=/opt/dropinstall/dropinstall %F")
    );

    assert_eq!(
        std::fs::read_to_string(&other).expect("read other"),
        other_bytes,
        "another application's entry must never be modified"
    );

    assert!(uninstall_desktop_entry(&paths).expect("uninstall"));
    assert!(!ours.exists());
    assert!(
        other.exists(),
        "unregistering must not delete other entries"
    );
    assert!(
        !uninstall_desktop_entry(&paths).expect("uninstall again"),
        "uninstalling twice must be a no-op"
    );
}

#[test]
fn registering_widens_open_with_without_stealing_a_default() {
    let root = tempdir().expect("tempdir");
    let paths = roots(root.path());
    std::fs::create_dir_all(paths.config_home.clone()).expect("mkdir");

    // A profile where .deb files already open with FileRoller.
    let existing = "\
[Default Applications]
application/vnd.debian.binary-package=org.gnome.FileRoller.desktop;

[Added Associations]
application/vnd.debian.binary-package=org.gnome.FileRoller.desktop;
";
    std::fs::write(paths.mimeapps_file(), existing).expect("seed mimeapps");

    let report = register_open_with(&paths, "/usr/bin/dropinstall").expect("register");
    assert!(
        report.kept.contains(&MIME_DEB.to_string()),
        "an existing default must be kept, not replaced"
    );
    assert!(
        !report.set.contains(&MIME_DEB.to_string()),
        "DropInstall must not claim a default that belongs to someone else"
    );
    assert_eq!(
        report.associated.len(),
        ALL_MIME_TYPES.len(),
        "all four formats must appear in Open With: {:?}",
        report.associated
    );

    let text = std::fs::read_to_string(paths.mimeapps_file()).expect("read mimeapps");
    assert_eq!(
        section(&text, "Default Applications")
            .get(MIME_DEB)
            .map(String::as_str),
        Some("org.gnome.FileRoller.desktop"),
        "the previous default must survive registration"
    );
    let added = section(&text, "Added Associations");
    for mime in ALL_MIME_TYPES {
        let list = added
            .get(mime)
            .unwrap_or_else(|| panic!("{mime} must be offered in Open With"));
        assert!(
            list.split(';').any(|id| id == DESKTOP_FILE_NAME),
            "{mime} must list DropInstall: {list}"
        );
    }

    // Both halves of "Open With" exist: a launchable entry and a MIME
    // package declaring the custom Arch type.
    assert!(paths.applications_dir().join(DESKTOP_FILE_NAME).exists());
    assert!(
        paths.mime_packages_dir().join(MIME_PACKAGE_FILE).exists(),
        "the MIME package must be installed so application/x-archpkg resolves"
    );

    unregister_open_with(&paths).expect("unregister");
    let text = std::fs::read_to_string(paths.mimeapps_file()).expect("read mimeapps");
    assert_eq!(
        section(&text, "Default Applications")
            .get(MIME_DEB)
            .map(String::as_str),
        Some("org.gnome.FileRoller.desktop"),
        "unregistering must not disturb the default either"
    );
    let added = section(&text, "Added Associations");
    for mime in ALL_MIME_TYPES {
        if let Some(list) = added.get(mime) {
            assert!(
                !list.contains(DESKTOP_FILE_NAME),
                "{mime} must stop offering DropInstall: {list}"
            );
        }
    }
    assert!(
        !paths.applications_dir().join(DESKTOP_FILE_NAME).exists(),
        "unregistering must remove the entry DropInstall installed"
    );
}

#[test]
fn ensuring_open_with_never_rewrites_mimeapps_list() {
    let root = tempdir().expect("tempdir");
    let paths = roots(root.path());
    std::fs::create_dir_all(paths.config_home.clone()).expect("mkdir");

    let existing = "\
[Default Applications]
application/vnd.debian.binary-package=org.gnome.FileRoller.desktop;
";
    std::fs::write(paths.mimeapps_file(), existing).expect("seed mimeapps");

    // What runs in the background on every start.
    ensure_open_with(&paths, "/usr/bin/dropinstall").expect("ensure");

    assert_eq!(
        std::fs::read_to_string(paths.mimeapps_file()).expect("read mimeapps"),
        existing,
        "startup must not rewrite the user's mimeapps.list"
    );
    assert!(
        paths.applications_dir().join(DESKTOP_FILE_NAME).exists(),
        "the desktop entry is what makes Open With work"
    );
    assert!(
        paths.mime_packages_dir().join(MIME_PACKAGE_FILE).exists(),
        "the MIME package must be installed"
    );
}

#[test]
fn unregistering_is_remembered_across_restarts() {
    let root = tempdir().expect("tempdir");
    let paths = roots(root.path());

    // Out of the box: double-click and Open With work.
    let mut settings = Settings::load(&paths);
    assert!(
        settings.handlers_registered,
        "the entry must be installed by default"
    );

    // The user presses "Unregister" in Settings…
    settings.handlers_registered = false;
    settings.save(&paths).expect("save");
    assert!(
        !Settings::load(&paths).handlers_registered,
        "the choice must survive a restart"
    );

    // …and a settings file written by an older release still defaults to
    // "installed", so upgrading does not silently disable the entry.
    std::fs::write(
        Settings::path_for(&paths),
        r#"{"theme":"dark","keep_history":false}"#,
    )
    .expect("write old settings");
    let reloaded = Settings::load(&paths);
    assert!(reloaded.handlers_registered);
    assert!(!reloaded.keep_history, "other preferences must survive too");
}
