//! Command-line contract tests.
//!
//! `--print-system` and `--inspect` are the non-GUI entry points scripts
//! (and the CI gate) rely on. They must never open a window and never run
//! anything privileged.

use std::process::Command;

use dropinstall::test_fixtures as fx;
use tempfile::tempdir;

fn dropinstall() -> Command {
    Command::new(env!("CARGO_BIN_EXE_dropinstall"))
}

#[test]
fn inventory_is_json_without_a_display_using_mock_package_managers() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir().unwrap();
    for (name, body) in [
        (
            "flatpak",
            "#!/bin/sh\nprintf 'org.example.Editor/x86_64/stable\\tEditor\\t1.2.3\\tflathub\\n'\n",
        ),
        ("pacman", "#!/bin/sh\nprintf 'editor 1.2.3-1\\n'\n"),
    ] {
        let command = dir.path().join(name);
        std::fs::write(&command, body).unwrap();
        std::fs::set_permissions(command, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let out = dropinstall()
        .arg("--list-installed")
        .env("XDG_DATA_HOME", dir.path().join("data"))
        .env("XDG_STATE_HOME", dir.path().join("state"))
        .env("PATH", dir.path())
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["appimages"], serde_json::json!([]));
    assert_eq!(report["flatpaks"][0]["id"], "org.example.Editor");
}

#[test]
fn cli_uninstall_reports_a_nonzero_exit_even_without_stderr() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir().unwrap();
    let mock = dir.path().join("flatpak");
    std::fs::write(&mock, "#!/bin/sh\ncase \"$1\" in\nlist) printf 'org.example.Editor/x86_64/stable\\n';;\nuninstall) exit 27;;\nesac\n").unwrap();
    std::fs::set_permissions(&mock, std::fs::Permissions::from_mode(0o700)).unwrap();
    let output = dropinstall()
        .args(["--uninstall", "flatpak:org.example.Editor"])
        .env("PATH", dir.path())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("Flatpak uninstall exited") && error.contains("27"),
        "{error}"
    );
}

#[test]
fn management_commands_are_mutually_exclusive_and_reject_traversal() {
    let dir = tempdir().unwrap();
    let out = dropinstall()
        .args(["--rollback", "../config"])
        .env("XDG_DATA_HOME", dir.path())
        .output()
        .unwrap();
    assert!(!out.status.success());
    let out = dropinstall()
        .args(["--list-installed", "--uninstall", "app"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}

const CONTROL: &str = "\
Package: hello
Version: 1.2.3
Architecture: amd64
Maintainer: Test Builder <test@example.com>
Description: A fixture package used by the DropInstall test suite
";

#[test]
fn print_system_emits_json_and_exits_cleanly() {
    let out = dropinstall().arg("--print-system").output().unwrap();
    assert!(out.status.success(), "{:?}", out);

    let document: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(document.get("distro").is_some(), "{document:#}");
    assert!(document.get("arch").is_some(), "{document:#}");
    assert!(document.get("desktop").is_some(), "{document:#}");
    assert!(document.get("package_managers").is_some(), "{document:#}");
}

#[test]
fn inspect_emits_one_json_document_per_file() {
    let dir = tempdir().unwrap();
    let bytes = fx::deb_with_control(CONTROL, "readme").unwrap();
    let path = fx::write_temp(&dir, "hello.deb", &bytes);

    let out = dropinstall().arg("--inspect").arg(&path).output().unwrap();
    assert!(out.status.success(), "{:?}", out);

    let document: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(document["ok"], true, "{document:#}");
    assert_eq!(document["inspection"]["format"], "Deb", "{document:#}");
    assert_eq!(
        document["inspection"]["metadata"]["name"], "hello",
        "{document:#}"
    );
}

#[test]
fn inspect_fails_loudly_on_a_bad_file() {
    let dir = tempdir().unwrap();
    let path = fx::write_temp(&dir, "garbage.deb", b"this is not a package at all");

    let out = dropinstall().arg("--inspect").arg(&path).output().unwrap();

    assert!(!out.status.success(), "a bad file must fail the run");
    let document: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(document["ok"], false, "{document:#}");
    assert!(document["error"].as_str().is_some_and(|e| !e.is_empty()));
}

#[test]
fn inspect_without_files_is_a_usage_error() {
    let out = dropinstall().arg("--inspect").output().unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("at least one file"), "{stderr}");
}

#[test]
fn help_is_available_and_mentions_the_formats() {
    let out = dropinstall().arg("--help").output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("--inspect"), "{stdout}");
    assert!(stdout.contains("--print-system"), "{stdout}");
}
