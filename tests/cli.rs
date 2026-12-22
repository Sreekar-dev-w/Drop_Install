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
