use std::io::Cursor;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

use tempfile::tempdir;

use crate::integration::appimage::{self as legacy, InstallRequest, IntegrationOptions};
use crate::test_fixtures::{FIXTURE_SQUASHFS_OFFSET, appimage_with, write_temp};

use super::*;

fn paths_in(dir: &Path) -> AppPaths {
    AppPaths::with_roots(
        dir.join("data"),
        dir.join("config"),
        dir.join("state"),
        dir.join("cache"),
    )
}

fn fixture(dir: &Path, file: &str, desktop_id: &str, name: &str, version: &str) -> PathBuf {
    let text = format!(
        "[Desktop Entry]\nType=Application\nName={name}\nExec=/ignored\nIcon=fixture-icon\nVersion=1.5\nX-AppImage-Version={version}\n"
    );
    let mut writer = backhand::FilesystemWriter::default();
    writer
        .push_file(
            text.as_bytes(),
            format!("/{desktop_id}"),
            backhand::NodeHeader::default(),
        )
        .unwrap();
    writer
        .push_file(
            &b"<svg xmlns='http://www.w3.org/2000/svg' width='1' height='1'/>"[..],
            "/fixture-icon.svg",
            backhand::NodeHeader::default(),
        )
        .unwrap();
    let mut squashfs = Cursor::new(Vec::new());
    writer.write(&mut squashfs).unwrap();
    let mut image = appimage_with(62, None, None);
    image.truncate(FIXTURE_SQUASHFS_OFFSET as usize);
    image.extend(squashfs.into_inner());
    write_temp(dir, file, &image)
}

fn install(paths: &AppPaths, source: &Path, options: ImportOptions) -> AppRecord {
    commit(paths, prepare(paths, source).unwrap(), options).unwrap()
}

fn update_options() -> ImportOptions {
    ImportOptions {
        replace: true,
        ..Default::default()
    }
}

#[test]
#[cfg(target_arch = "x86_64")]
fn staging_is_private_and_original_is_not_reopened() {
    let scratch = tempdir().unwrap();
    let paths = paths_in(scratch.path());
    let source = fixture(
        scratch.path(),
        "renamed.bin",
        "org.example.App.desktop",
        "My App",
        "1.2",
    );
    let expected_bytes = fs::read(&source).unwrap();
    let mut prepared = prepare(&paths, &source).unwrap();
    assert_eq!(
        prepared.candidate.desktop_id.as_deref(),
        Some("org.example.App.desktop")
    );
    assert_eq!(prepared.candidate.version.as_deref(), Some("1.2"));
    assert_eq!(prepared.candidate.sha256, digest(&expected_bytes));
    assert_eq!(
        prepared.staged.metadata().unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(prepared.staged.metadata().unwrap().nlink(), 0);
    fs::write(&source, b"source replaced").unwrap();
    prepared.candidate.name = "untrusted preview edit".into();
    prepared.candidate.source_path = PathBuf::from("different.AppImage");
    let staged_inspection = prepared.inspection(&SystemInfo::detect());
    assert_eq!(staged_inspection.path, source);
    assert_eq!(staged_inspection.file_name, "renamed.bin");
    assert_eq!(staged_inspection.size, expected_bytes.len() as u64);
    assert_eq!(staged_inspection.metadata.name.as_deref(), Some("My App"));
    assert_eq!(staged_inspection.metadata.version.as_deref(), Some("1.2"));
    assert_eq!(staged_inspection.format, PackageFormat::AppImage);
    let record = commit(&paths, prepared, ImportOptions::default()).unwrap();
    assert_eq!(record.name, "My App");
    assert_eq!(fs::read(&record.installed_path).unwrap(), expected_bytes);
    assert_eq!(fs::read(&source).unwrap(), b"source replaced");
    assert_eq!(verify(&paths, &record.id).unwrap(), record);
    let desktop_path = record.desktop_file.as_ref().unwrap();
    let launcher = fs::read_to_string(desktop_path).unwrap();
    assert!(launcher.contains("Name=My App"));
    assert!(launcher.contains(record.installed_path.to_str().unwrap()));
    assert!(!launcher.contains("/ignored"));
    for file in [
        desktop_path,
        &Registry::open(&paths).unwrap().record_path(&record.id),
    ] {
        assert_eq!(
            fs::metadata(file).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    assert_eq!(
        fs::metadata(&record.installed_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
}

#[test]
#[cfg(target_arch = "x86_64")]
fn replacement_uses_approved_match_and_keeps_custom_storage_and_settings() {
    let scratch = tempdir().unwrap();
    let paths = paths_in(scratch.path());
    let first_image = fixture(
        scratch.path(),
        "old.AppImage",
        "org.example.App.desktop",
        "Old Name",
        "1",
    );
    let new_image = fixture(
        scratch.path(),
        "new.AppImage",
        "org.example.App.desktop",
        "New Name",
        "2",
    );
    let custom = scratch.path().join("more space % $'");
    let first = install(
        &paths,
        &first_image,
        ImportOptions {
            storage_dir: Some(custom.clone()),
            ..Default::default()
        },
    );
    assert!(first.installed_path.starts_with(custom));
    let config = first.installed_path.with_extension("AppImage.config");
    fs::create_dir(&config).unwrap();
    fs::write(config.join("settings"), "keep").unwrap();
    let launcher = fs::read_to_string(first.desktop_file.as_ref().unwrap()).unwrap();
    assert!(launcher.contains("%%"));
    let reviewed = prepare(&paths, &new_image).unwrap();
    assert_eq!(reviewed.existing.as_ref(), Some(&first));
    let err = commit(&paths, reviewed, ImportOptions::default()).unwrap_err();
    assert!(matches!(err, RegistryError::ReplacementRequired { .. }));
    assert_eq!(verify(&paths, &first.id).unwrap(), first);

    let reviewed = prepare(&paths, &new_image).unwrap();
    let second = commit(
        &paths,
        reviewed,
        ImportOptions {
            storage_dir: Some(scratch.path().join("unused")),
            launcher: false,
            icon: false,
            replace: true,
        },
    )
    .unwrap();
    assert_eq!(second.installed_path, first.installed_path);
    assert_eq!(second.desktop_file, first.desktop_file);
    assert_eq!(second.previous.as_ref(), Some(&first.current));
    assert_eq!(second.current.version.as_deref(), Some("2"));
    let restored = rollback(&paths, &second.id).unwrap();
    assert_eq!(restored.current, first.current);
    assert!(restored.previous.is_none());
    assert!(matches!(
        rollback(&paths, &second.id),
        Err(RegistryError::NoPreviousVersion(_))
    ));
    assert_eq!(verify(&paths, &second.id).unwrap(), restored);
    let icon = icon_path(&restored).unwrap();
    assert!(icon.exists());
    uninstall(&paths, &second.id).unwrap();
    assert!(!icon.exists());
    assert_eq!(fs::read_to_string(config.join("settings")).unwrap(), "keep");
    assert!(!first.installed_path.exists());
    assert!(!first.desktop_file.unwrap().exists());
    assert!(first_image.exists() && new_image.exists());
}

#[test]
#[cfg(target_arch = "x86_64")]
fn stale_approval_cannot_replace_a_different_version() {
    let scratch = tempdir().unwrap();
    let paths = paths_in(scratch.path());
    let image = |file, version| {
        fixture(
            scratch.path(),
            file,
            "org.example.App.desktop",
            "App Name",
            version,
        )
    };
    let first = install(&paths, &image("1.AppImage", "1"), Default::default());
    let staged = prepare(&paths, &image("2.AppImage", "2")).unwrap();
    let interim = install(&paths, &image("3.AppImage", "3"), update_options());
    assert!(matches!(
        commit(&paths, staged, update_options()),
        Err(RegistryError::StalePreparation)
    ));
    assert_eq!(verify(&paths, &first.id).unwrap(), interim);
    let newest = install(&paths, &image("4.AppImage", "4"), update_options());
    assert!(!blob(&first, &first.current).exists());
    assert_eq!(newest.previous, Some(interim.current));
}

#[test]
#[cfg(target_arch = "x86_64")]
fn reviewed_rollback_and_uninstall_reject_a_changed_record() {
    let scratch = tempdir().unwrap();
    let paths = paths_in(scratch.path());
    let image = |file, version| {
        fixture(
            scratch.path(),
            file,
            "org.example.App.desktop",
            "App Name",
            version,
        )
    };
    install(&paths, &image("1.AppImage", "1"), Default::default());
    let reviewed = install(&paths, &image("2.AppImage", "2"), update_options());
    let current = install(&paths, &image("3.AppImage", "3"), update_options());
    assert!(matches!(
        rollback_reviewed(&paths, &reviewed),
        Err(RegistryError::StalePreparation)
    ));
    assert!(matches!(
        uninstall_reviewed(&paths, &reviewed),
        Err(RegistryError::StalePreparation)
    ));
    assert_eq!(verify(&paths, &current.id).unwrap(), current);
    let restored = rollback_reviewed(&paths, &current).unwrap();
    assert_eq!(restored.current, reviewed.current);
    assert_eq!(uninstall_reviewed(&paths, &restored).unwrap(), restored);
    assert!(matches!(
        uninstall_reviewed(&paths, &restored),
        Err(RegistryError::StalePreparation)
    ));
}

#[test]
#[cfg(target_arch = "x86_64")]
fn ambiguous_identity_refuses_fallback_and_distinct_desktop_ids_coexist() {
    let scratch = tempdir().unwrap();
    let paths = paths_in(scratch.path());
    let image = |file, id, name| fixture(scratch.path(), file, id, name, "1");
    let a = install(
        &paths,
        &image("a.AppImage", "org.example.First.desktop", "Common App"),
        Default::default(),
    );
    let b = install(
        &paths,
        &image("b.AppImage", "org.example.Second.desktop", "Common App"),
        Default::default(),
    );
    assert_ne!(a.id, b.id);
    assert!(matches!(
        prepare(&paths, &image("c.AppImage", "app.desktop", "Common App")),
        Err(RegistryError::AmbiguousIdentity(_))
    ));
    let fallback = install(
        &paths,
        &image("d.AppImage", "app.desktop", "Only One"),
        Default::default(),
    );
    let exact = prepare(&paths, &image("e.AppImage", "default.desktop", "Only One")).unwrap();
    assert_eq!(exact.existing, Some(fallback));
    let collision = prepare(&paths, &image("f.AppImage", "default.desktop", "Only-One")).unwrap();
    assert!(collision.existing.is_none());
}

#[test]
#[cfg(target_arch = "x86_64")]
fn corrupt_or_foreign_images_are_not_registered() {
    let scratch = tempdir().unwrap();
    let paths = paths_in(scratch.path());
    let fake = write_temp(scratch.path(), "fake.AppImage", b"not an AppImage");
    let foreign = write_temp(
        scratch.path(),
        "foreign.AppImage",
        &appimage_with(183, None, None),
    );
    let mut corrupt = appimage_with(62, None, None);
    corrupt[(FIXTURE_SQUASHFS_OFFSET + 4) as usize..(FIXTURE_SQUASHFS_OFFSET + 8) as usize].fill(0);
    let corrupt = write_temp(scratch.path(), "corrupt.AppImage", &corrupt);
    assert!(prepare(&paths, &fake).is_err());
    assert!(prepare(&paths, &foreign).is_err());
    assert!(prepare(&paths, &corrupt).is_err());
    assert!(list(&paths).unwrap().is_empty());
}

#[test]
#[cfg(target_arch = "x86_64")]
fn changed_previous_bytes_cannot_be_rolled_back() {
    let scratch = tempdir().unwrap();
    let paths = paths_in(scratch.path());
    let image = |file, version| {
        fixture(
            scratch.path(),
            file,
            "org.example.App.desktop",
            "App Name",
            version,
        )
    };
    let first = install(&paths, &image("1.AppImage", "1"), Default::default());
    let second = install(&paths, &image("2.AppImage", "2"), update_options());
    fs::write(blob(&first, &first.current), "edited").unwrap();
    assert!(matches!(
        rollback(&paths, &second.id),
        Err(RegistryError::Integrity(_))
    ));
    assert_eq!(verify(&paths, &second.id).unwrap(), second);
    fs::write(&second.installed_path, "edited again").unwrap();
    assert!(matches!(
        verify(&paths, &second.id),
        Err(RegistryError::Integrity(_))
    ));
}

#[test]
#[cfg(target_arch = "x86_64")]
fn pending_intent_recovers_on_both_sides_of_atomic_switch() {
    let scratch = tempdir().unwrap();
    let paths = paths_in(scratch.path());
    let image = |file, version| {
        fixture(
            scratch.path(),
            file,
            "org.example.App.desktop",
            "App Name",
            version,
        )
    };
    let first = install(&paths, &image("1.AppImage", "1"), Default::default());
    let candidate = prepare(&paths, &image("2.AppImage", "2")).unwrap();
    let mut next = first.clone();
    next.current = version(&candidate.candidate);
    next.previous = Some(first.current.clone());
    let incoming = blob(&next, &next.current);
    let swap = activation_link(&next);
    for step in 0..4 {
        let registry = Registry::open(&paths).unwrap();
        registry.write(&first, Some(&next), false).unwrap();
        if step == 1 {
            fs::write(incoming_copy(&next), b"partial bytes").unwrap();
        }
        if step >= 2 {
            registry.store_blob(&next, &candidate).unwrap();
        }
        if step >= 3 {
            fs::hard_link(&incoming, &swap).unwrap();
        }
        drop(registry);
        assert_eq!(list(&paths).unwrap(), vec![first.clone()]);
        assert!(!incoming_copy(&next).exists());
        assert!(!incoming.exists());
        assert!(!swap.exists());
    }
    let registry = Registry::open(&paths).unwrap();
    registry.write(&first, Some(&next), false).unwrap();
    registry.store_blob(&next, &candidate).unwrap();
    fs::hard_link(incoming, &swap).unwrap();
    fs::rename(swap, &next.installed_path).unwrap();
    drop(registry);
    assert_eq!(list(&paths).unwrap(), vec![next.clone()]);
    assert_eq!(verify(&paths, &next.id).unwrap(), next);
}

#[test]
#[cfg(target_arch = "x86_64")]
fn interrupted_fresh_import_is_cleaned_and_can_be_retried() {
    let scratch = tempdir().unwrap();
    let paths = paths_in(scratch.path());
    let image = fixture(
        scratch.path(),
        "app.AppImage",
        "org.example.App.desktop",
        "App Name",
        "1",
    );
    let record = install(&paths, &image, Default::default());
    let launcher = record.desktop_file.as_ref().unwrap();
    let launcher_bytes = fs::read(launcher).unwrap();
    let icon = icon_path(&record).unwrap();
    let icon_bytes = fs::read(&icon).unwrap();
    uninstall(&paths, &record.id).unwrap();
    for step in 0..6 {
        let prepared = prepare(&paths, &image).unwrap();
        files::directory(app_dir(&record), true, true).unwrap();
        let registry = Registry::open(&paths).unwrap();
        registry.write_install_intent(&record).unwrap();
        let artifact = blob(&record, &record.current);
        if step == 1 {
            fs::write(incoming_copy(&record), b"partial bytes").unwrap();
        }
        if step >= 2 {
            registry.store_blob(&record, &prepared).unwrap();
        }
        if step >= 3 {
            files::write_atomic(&icon, &icon_bytes, true).unwrap();
        }
        if step >= 4 {
            fs::hard_link(&artifact, &record.installed_path).unwrap();
        }
        if step >= 5 {
            files::write_atomic(launcher, &launcher_bytes, true).unwrap();
        }
        drop(registry);
        assert!(list(&paths).unwrap().is_empty());
        assert!(!incoming_copy(&record).exists());
        assert!(
            !artifact.exists()
                && !record.installed_path.exists()
                && !launcher.exists()
                && !icon.exists()
        );
    }
    let retried = install(&paths, &image, Default::default());
    assert_eq!(verify(&paths, &retried.id).unwrap(), retried);
}

#[test]
#[cfg(target_arch = "x86_64")]
fn failed_switch_sync_does_not_prune_either_recovery_version() {
    let scratch = tempdir().unwrap();
    let paths = paths_in(scratch.path());
    let image = |name, version| {
        fixture(
            scratch.path(),
            name,
            "org.example.App.desktop",
            "App Name",
            version,
        )
    };
    let first = install(&paths, &image("1.AppImage", "1"), Default::default());
    let second = install(&paths, &image("2.AppImage", "2"), update_options());
    let newer_blob = blob(&second, &second.current);
    files::fail_next_sync_at(app_dir(&second));
    assert!(matches!(
        rollback(&paths, &second.id),
        Err(RegistryError::Io { .. })
    ));
    assert!(newer_blob.exists());
    assert!(blob(&first, &first.current).exists());
    files::fail_next_sync_at(app_dir(&second));
    assert!(matches!(list(&paths), Err(RegistryError::Io { .. })));
    assert!(newer_blob.exists());
    let recovered = verify(&paths, &second.id).unwrap();
    assert_eq!(recovered.current, first.current);
    assert!(recovered.previous.is_none());
    assert!(!newer_blob.exists());
}

#[test]
#[cfg(target_arch = "x86_64")]
fn failed_launcher_sync_leaves_uninstall_intent_for_recovery() {
    let scratch = tempdir().unwrap();
    let paths = paths_in(scratch.path());
    let image = fixture(
        scratch.path(),
        "app.AppImage",
        "org.example.App.desktop",
        "App Name",
        "1",
    );
    let record = install(&paths, &image, Default::default());
    let launcher = record.desktop_file.as_ref().unwrap();
    files::fail_next_sync_at(launcher.parent().unwrap());
    assert!(matches!(
        uninstall(&paths, &record.id),
        Err(RegistryError::Io { .. })
    ));
    assert!(record.installed_path.exists());
    assert!(blob(&record, &record.current).exists());
    assert!(list(&paths).unwrap().is_empty());
    assert!(!record.installed_path.exists() && !launcher.exists());
}

#[test]
#[cfg(target_arch = "x86_64")]
fn interrupted_uninstall_preserves_unrelated_replacement_files() {
    let scratch = tempdir().unwrap();
    let paths = paths_in(scratch.path());
    let image = |name, version| {
        fixture(
            scratch.path(),
            name,
            "org.example.App.desktop",
            "App Name",
            version,
        )
    };
    let first = install(&paths, &image("1.AppImage", "1"), Default::default());
    let second = install(&paths, &image("2.AppImage", "2"), update_options());
    let launcher = second.desktop_file.as_ref().unwrap();
    let icon = icon_path(&second).unwrap();
    let unrelated = write_temp(scratch.path(), "unrelated.txt", b"keep");
    let registry = Registry::open(&paths).unwrap();
    registry.write(&second, None, true).unwrap();
    // Resume after the launcher was removed and an unrelated file now occupies
    // its old path. An unrelated replacement at the executable path is kept too.
    fs::remove_file(launcher).unwrap();
    symlink(&unrelated, launcher).unwrap();
    files::write_atomic(&icon, b"another icon", false).unwrap();
    fs::remove_file(&second.installed_path).unwrap();
    fs::write(&second.installed_path, b"another file").unwrap();
    drop(registry);
    assert!(list(&paths).unwrap().is_empty());
    assert_eq!(fs::read(&second.installed_path).unwrap(), b"another file");
    assert_eq!(fs::read_link(launcher).unwrap(), unrelated);
    assert_eq!(fs::read(&icon).unwrap(), b"another icon");
    assert_eq!(fs::read(&unrelated).unwrap(), b"keep");
    assert!(!blob(&first, &first.current).exists());
    assert!(!blob(&second, &second.current).exists());
}

#[test]
#[cfg(target_arch = "x86_64")]
fn registry_and_storage_permissions_are_checked_after_install() {
    let scratch = tempdir().unwrap();
    let paths = paths_in(scratch.path());
    let image = fixture(
        scratch.path(),
        "app.AppImage",
        "org.example.App.desktop",
        "App Name",
        "1",
    );
    let record = install(&paths, &image, Default::default());
    let registry = Registry::open(&paths).unwrap();
    let saved = registry.record_path(&record.id);
    let lock = registry.root.join("lock");
    drop(registry);
    fs::set_permissions(&saved, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(list(&paths), Err(RegistryError::UnsafePath(path)) if path == saved));
    fs::set_permissions(&saved, fs::Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(&record.storage_root, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        matches!(uninstall(&paths, &record.id), Err(RegistryError::UnsafePath(path)) if path == record.storage_root)
    );
    assert!(record.installed_path.exists());
    assert_eq!(list(&paths).unwrap(), vec![record.clone()]);
    fs::set_permissions(&record.storage_root, fs::Permissions::from_mode(0o700)).unwrap();
    fs::remove_file(&lock).unwrap();
    symlink(&saved, &lock).unwrap();
    assert!(list(&paths).is_err());
    assert_eq!(fs::read_link(lock).unwrap(), saved);
}

#[test]
#[cfg(target_arch = "x86_64")]
fn symlink_storage_and_preexisting_launchers_are_not_overwritten() {
    let scratch = tempdir().unwrap();
    let paths = paths_in(scratch.path());
    let source = fixture(
        scratch.path(),
        "app.AppImage",
        "org.example.App.desktop",
        "App Name",
        "1",
    );
    let target = scratch.path().join("target");
    fs::create_dir(&target).unwrap();
    let link = scratch.path().join("link");
    symlink(&target, &link).unwrap();
    assert!(matches!(
        commit(
            &paths,
            prepare(&paths, &source).unwrap(),
            ImportOptions {
                storage_dir: Some(link),
                ..Default::default()
            }
        ),
        Err(RegistryError::UnsafePath(_))
    ));
    assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
    let prepared = prepare(&paths, &source).unwrap();
    let id = metadata::id_for(&prepared.inspected);
    fs::create_dir_all(paths.applications_dir()).unwrap();
    let launcher = write_temp(
        paths.applications_dir(),
        &format!("{id}.desktop"),
        b"precious",
    );
    assert!(commit(&paths, prepared, ImportOptions::default()).is_err());
    assert_eq!(fs::read(&launcher).unwrap(), b"precious");
    assert!(list(&paths).unwrap().is_empty());
}

#[test]
#[cfg(target_arch = "x86_64")]
fn legacy_integrations_and_config_are_untouched() {
    let scratch = tempdir().unwrap();
    let paths = paths_in(scratch.path());
    let source = fixture(
        scratch.path(),
        "app.AppImage",
        "org.example.App.desktop",
        "Legacy App",
        "1",
    );
    let old = legacy::install_with_options(
        &paths,
        &InstallRequest {
            source: &source,
            name: "Legacy App".into(),
            comment: None,
            categories: None,
            icon: None,
            terminal: false,
        },
        IntegrationOptions {
            launcher: true,
            refresh_caches: false,
        },
    )
    .unwrap();
    let registered = install(
        &paths,
        &source,
        ImportOptions {
            launcher: false,
            ..Default::default()
        },
    );
    assert_ne!(old.id, registered.id);
    assert!(registered.desktop_file.is_none());
    uninstall(&paths, &registered.id).unwrap();
    assert_eq!(legacy::find(&paths, &old.id), Some(old.clone()));
    assert!(old.desktop_file.exists() && old.installed_path.exists());
}
