//! User-local AppImage integration.
//!
//! An AppImage never needs root: DropInstall copies it into the user's data
//! directory, marks it executable, installs its icon into the hicolor theme,
//! writes a desktop entry, and records everything it created so the whole
//! integration can be removed later. Nothing is ever overwritten silently —
//! a second install of an already-managed application is refused until the
//! user uninstalls the existing integration first.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config::{AppPaths, MANAGED_ID_PREFIX};
use crate::integration::desktop_entry::{self, DesktopEntryData};
use crate::integration::icons::{self, IconError};
use crate::package::appimage::IconKind;
use crate::utils::filesystem::{FsError, atomic_write, copy_executable};
use crate::utils::process::{CommandSpec, ProcessError, which};
use crate::utils::time;

#[derive(Debug, Error)]
pub enum IntegrationError {
    #[error("“{name}” is already integrated as {id}; uninstall it first")]
    AlreadyExists { name: String, id: String },
    #[error(transparent)]
    Fs(#[from] FsError),
    #[error("I/O error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Icon(#[from] IconError),
    #[error("could not write integration record: {0}")]
    Record(String),
}

/// Icon payload handed to [`install`] when one was found in the image.
#[derive(Debug, Clone)]
pub struct IconPayload {
    pub bytes: Vec<u8>,
    pub kind: IconKind,
    pub size: Option<u32>,
}

/// Everything DropInstall needs to integrate one AppImage.
#[derive(Debug, Clone)]
pub struct InstallRequest<'a> {
    /// The original file the user dropped (recorded for provenance).
    pub source: &'a Path,
    pub name: String,
    pub comment: Option<String>,
    pub categories: Option<String>,
    pub terminal: bool,
    pub icon: Option<IconPayload>,
}

/// Persistent record of one managed AppImage integration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppImageRecord {
    /// Stable identifier, e.g. `di-fixture-app`.
    pub id: String,
    /// Display name from the embedded desktop file (or file stem).
    pub name: String,
    /// Where the AppImage was when the user installed it.
    pub source_path: PathBuf,
    /// The managed copy DropInstall actually launches.
    pub installed_path: PathBuf,
    /// Desktop entry written for this application.
    pub desktop_file: PathBuf,
    /// Existing records always had a desktop launcher.
    #[serde(default = "launcher_by_default")]
    pub launcher_created: bool,
    /// Icons written into the hicolor theme.
    pub icon_files: Vec<PathBuf>,
    /// Unix timestamp of installation.
    pub installed_at: i64,
    /// Size of the managed copy in bytes.
    pub size: u64,
}

impl AppImageRecord {
    /// Desktop entry filename (`<id>.desktop`).
    pub fn desktop_file_name(&self) -> String {
        format!("{}.desktop", self.id)
    }
}

/// Derive a stable, filesystem-safe slug from a display name.
pub fn slugify(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut last_dash = true; // suppress leading dashes
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() { "app".into() } else { out }
}

/// Build the integration id for a display name.
pub fn id_for(name: &str) -> String {
    format!("{MANAGED_ID_PREFIX}-{}", slugify(name))
}

/// Integrate an AppImage for the current user.
///
/// Order of operations: validate nothing exists yet → copy executable →
/// install icon → write desktop entry → refresh caches → persist record.
/// If any step fails, already-created pieces are rolled back so a failed
/// install never leaves a half-integrated application behind.
pub fn install(
    paths: &AppPaths,
    request: &InstallRequest<'_>,
) -> Result<AppImageRecord, IntegrationError> {
    install_with_options(paths, request, IntegrationOptions::default())
}

fn launcher_by_default() -> bool {
    true
}

#[derive(Debug, Clone, Copy)]
pub struct IntegrationOptions {
    pub launcher: bool,
    pub refresh_caches: bool,
}

impl Default for IntegrationOptions {
    fn default() -> Self {
        Self {
            launcher: true,
            refresh_caches: true,
        }
    }
}

pub fn install_with_options(
    paths: &AppPaths,
    request: &InstallRequest<'_>,
    options: IntegrationOptions,
) -> Result<AppImageRecord, IntegrationError> {
    let id = id_for(&request.name);

    let app_dir = paths.apps_dir().join(&id);
    let installed = app_dir.join(format!("{id}.AppImage"));
    let desktop_file = paths.applications_dir().join(format!("{id}.desktop"));
    let record_file = paths.integration_dir().join(format!("{id}.json"));

    if [&desktop_file, &app_dir, &record_file]
        .into_iter()
        .any(|path| path.symlink_metadata().is_ok())
    {
        return Err(IntegrationError::AlreadyExists {
            name: request.name.clone(),
            id,
        });
    }

    // --- 1. Managed copy ---------------------------------------------------
    let mut rollback = Rollback {
        app_dir: Some(app_dir.clone()),
        ..Rollback::default()
    };

    fs::create_dir_all(paths.apps_dir())
        .and_then(|()| fs::create_dir(&app_dir))
        .map_err(|source| IntegrationError::Io {
            path: app_dir.clone(),
            source,
        })?;
    if let Err(e) = copy_executable(request.source, &installed) {
        rollback.run(paths);
        return Err(e.into());
    }

    // --- 2. Icon -----------------------------------------------------------
    let mut icon_files = Vec::new();
    if options.launcher
        && let Some(icon) = &request.icon
    {
        match icons::install_icon(paths, &id, &icon.bytes, icon.kind, icon.size) {
            Ok(written) => {
                rollback.icons = written.clone();
                icon_files = written;
            }
            Err(e) => {
                // A missing icon must not fail the integration; report it.
                tracing::warn!("icon installation failed for {id}: {e}");
            }
        }
    }

    // --- 3. Desktop entry --------------------------------------------------
    let entry = DesktopEntryData {
        entry_type: "Application".into(),
        name: request.name.clone(),
        comment: request.comment.clone(),
        exec: quote_exec(&installed.to_string_lossy()),
        icon: Some(id.clone()),
        categories: request.categories.clone(),
        terminal: request.terminal,
        extra: vec![("X-DropInstall-Id".into(), id.clone())],
        ..DesktopEntryData::default()
    };
    if options.launcher {
        let rendered = desktop_entry::render(&entry);
        if let Err(e) = atomic_write(&desktop_file, rendered.as_bytes()) {
            rollback.run(paths);
            return Err(e.into());
        }
        rollback.desktop = Some(desktop_file.clone());
    }

    // --- 4. Record ---------------------------------------------------------
    let size = fs::metadata(&installed).map(|m| m.len()).unwrap_or(0);
    let record = AppImageRecord {
        id: id.clone(),
        name: request.name.clone(),
        source_path: request.source.to_path_buf(),
        installed_path: installed,
        desktop_file,
        launcher_created: options.launcher,
        icon_files,
        installed_at: time::now_unix(),
        size,
    };
    let json = match serde_json::to_string_pretty(&record) {
        Ok(json) => json,
        Err(e) => {
            rollback.run(paths);
            return Err(IntegrationError::Record(e.to_string()));
        }
    };
    if let Err(e) = atomic_write(&record_file, json.as_bytes()) {
        rollback.run(paths);
        return Err(e.into());
    }

    // --- 5. Caches (best effort) -------------------------------------------
    if options.launcher && options.refresh_caches {
        refresh_caches(paths);
    }

    Ok(record)
}

/// Remove an integration and everything DropInstall created for it.
///
/// Only paths recorded by DropInstall (or derived from its own id) are
/// removed — never anything the user placed there themselves.
pub fn uninstall(paths: &AppPaths, id: &str) -> Result<AppImageRecord, IntegrationError> {
    if !id
        .strip_prefix("di-")
        .is_some_and(|suffix| !suffix.is_empty() && slugify(suffix) == suffix)
    {
        return Err(IntegrationError::Record(
            "invalid managed application ID".into(),
        ));
    }
    let record_file = paths.integration_dir().join(format!("{id}.json"));
    let record = read_record(&record_file)?
        .ok_or_else(|| IntegrationError::Record(format!("no managed application with id {id}")))?;

    let app_dir = paths.apps_dir().join(id);
    if record.installed_path == app_dir.join(format!("{id}.AppImage"))
        && app_dir.symlink_metadata().is_ok_and(|meta| meta.is_dir())
    {
        let _ = fs::remove_file(&record.installed_path);
        // AppImage portable data/config may sit next to the binary.
        let _ = fs::remove_dir(&app_dir);
    }
    if record.launcher_created
        && record.desktop_file == paths.applications_dir().join(format!("{id}.desktop"))
    {
        let _ = fs::remove_file(&record.desktop_file);
    }
    if !record.icon_files.is_empty() {
        icons::remove_icon(paths, id);
    }

    if record_file.exists() {
        let _ = fs::remove_file(&record_file);
    }

    refresh_caches(paths);
    Ok(record)
}

/// List every managed integration, skipping unreadable records.
pub fn list(paths: &AppPaths) -> Vec<AppImageRecord> {
    let dir = paths.integration_dir();
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        match read_record(&path) {
            Ok(Some(record)) => out.push(record),
            Ok(None) => {}
            Err(e) => tracing::warn!("skipping unreadable record {}: {e}", path.display()),
        }
    }
    out.sort_by_key(|a| a.name.to_lowercase());
    out
}

/// Find the managed record for a given source file, if any.
pub fn find_by_source(paths: &AppPaths, source: &Path) -> Option<AppImageRecord> {
    list(paths).into_iter().find(|r| r.source_path == source)
}

/// Find a record by id.
pub fn find(paths: &AppPaths, id: &str) -> Option<AppImageRecord> {
    let file = paths.integration_dir().join(format!("{id}.json"));
    read_record(&file).ok().flatten()
}

fn read_record(path: &Path) -> Result<Option<AppImageRecord>, IntegrationError> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(IntegrationError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    match serde_json::from_str(&text) {
        Ok(record) => Ok(Some(record)),
        Err(e) => Err(IntegrationError::Record(format!("{}: {e}", path.display()))),
    }
}

/// Best-effort refresh of desktop-entry and icon caches.
fn refresh_caches(paths: &AppPaths) {
    if let Some(tool) = which("update-desktop-database") {
        let spec = CommandSpec::new(tool, [paths.applications_dir()]);
        if let Err(e) = run_quiet(&spec) {
            tracing::warn!("update-desktop-database failed: {e}");
        }
    }
    if !icons::refresh_icon_cache(paths) {
        tracing::debug!("icon cache refresh skipped (tool missing or failed)");
    }
}

fn run_quiet(spec: &CommandSpec) -> Result<(), ProcessError> {
    crate::utils::process::run_capture(spec).map(|_| ())
}

/// Quote an Exec value if it contains characters the desktop entry spec
/// treats as separators. Paths DropInstall creates never need this, but
/// callers may pass arbitrary locations.
pub fn quote_exec(exec: &str) -> String {
    let needs_quotes = exec
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '"' | '`' | '$' | '\\' | '|'));
    if !needs_quotes {
        return exec.to_string();
    }
    let escaped = exec.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

/// Undo a partially-completed install.
#[derive(Default)]
struct Rollback {
    app_dir: Option<PathBuf>,
    desktop: Option<PathBuf>,
    icons: Vec<PathBuf>,
}

impl Rollback {
    fn run(self, paths: &AppPaths) {
        if let Some(desktop) = &self.desktop
            && desktop.starts_with(paths.applications_dir())
        {
            let _ = fs::remove_file(desktop);
        }
        for icon in &self.icons {
            let _ = fs::remove_file(icon);
        }
        if let Some(dir) = &self.app_dir
            && dir.starts_with(paths.apps_dir())
        {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_fixtures::write_temp;
    use tempfile::tempdir;

    fn paths_in(dir: &std::path::Path) -> AppPaths {
        AppPaths::with_roots(
            dir.join("data"),
            dir.join("config"),
            dir.join("state"),
            dir.join("cache"),
        )
    }

    fn request<'a>(source: &'a Path, name: &'a str) -> InstallRequest<'a> {
        InstallRequest {
            source,
            name: name.into(),
            comment: Some("A test app".into()),
            categories: Some("Utility;".into()),
            terminal: false,
            icon: Some(IconPayload {
                bytes: vec![0x89, b'P', b'N', b'G', 1, 2, 3, 4],
                kind: IconKind::Png,
                size: Some(64),
            }),
        }
    }

    #[test]
    fn slugify_produces_safe_ids() {
        assert_eq!(slugify("Fixture App"), "fixture-app");
        assert_eq!(slugify("  --Weird!! Name--  "), "weird-name");
        assert_eq!(slugify("Ünïcode"), "n-code");
        assert_eq!(slugify("..."), "app");
        assert_eq!(slugify(""), "app");
        assert_eq!(id_for("My App"), "di-my-app");
        // Never path traversal.
        assert!(!slugify("../../etc").contains('/'));
        assert!(!slugify("..").contains('.'));
    }

    #[test]
    fn install_creates_complete_integration() {
        let dir = tempdir().unwrap();
        let paths = paths_in(dir.path());
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        let source = write_temp(dir.path().join("src"), "Fixture.AppImage", b"\x7fELF fake");

        let record = install(&paths, &request(&source, "Fixture App")).unwrap();

        assert_eq!(record.id, "di-fixture-app");
        assert!(record.installed_path.exists(), "managed copy written");
        assert!(record.desktop_file.exists(), "desktop entry written");
        assert_eq!(record.icon_files.len(), 1);
        assert!(record.icon_files[0].exists());
        assert!(record.size > 0);
        assert!(record.installed_at > 0);

        // The copy is executable.
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&record.installed_path)
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(mode & 0o111, 0, "not executable: {mode:o}");

        // Desktop entry points at the managed copy and names the icon id.
        let text = std::fs::read_to_string(&record.desktop_file).unwrap();
        assert!(text.contains("Name=Fixture App"), "{text}");
        assert!(text.contains("Icon=di-fixture-app"), "{text}");
        assert!(
            text.contains(record.installed_path.to_string_lossy().as_ref()),
            "{text}"
        );
        assert!(text.contains("X-DropInstall-Id=di-fixture-app"), "{text}");

        // Record file exists and round-trips.
        let found = find(&paths, "di-fixture-app").unwrap();
        assert_eq!(found, record);
        assert_eq!(find_by_source(&paths, &source), Some(record.clone()));

        // Listing shows exactly one app.
        let all = list(&paths);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].name, "Fixture App");
    }

    #[test]
    fn second_install_is_refused_without_overwriting() {
        let dir = tempdir().unwrap();
        let paths = paths_in(dir.path());
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        let source = write_temp(dir.path().join("src"), "app.AppImage", b"\x7fELF one");

        let first = install(&paths, &request(&source, "Dup App")).unwrap();
        let err = install(&paths, &request(&source, "Dup App")).unwrap_err();
        assert!(
            matches!(err, IntegrationError::AlreadyExists { .. }),
            "{err}"
        );

        // The original integration is untouched.
        assert!(first.installed_path.exists());
        assert_eq!(list(&paths).len(), 1);
    }

    #[test]
    fn uninstall_removes_everything_it_created() {
        let dir = tempdir().unwrap();
        let paths = paths_in(dir.path());
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        let source = write_temp(dir.path().join("src"), "app.AppImage", b"\x7fELF one");
        let record = install(&paths, &request(&source, "Gone App")).unwrap();

        let removed = uninstall(&paths, &record.id).unwrap();
        assert_eq!(removed.id, record.id);

        assert!(!record.installed_path.exists(), "binary removed");
        assert!(!record.desktop_file.exists(), "desktop entry removed");
        assert!(!record.icon_files[0].exists(), "icon removed");
        assert!(list(&paths).is_empty());
        assert!(find(&paths, &record.id).is_none());
        // The original dropped file is never touched.
        assert!(source.exists());
    }

    #[test]
    fn optional_launcher_and_portable_data_are_preserved_correctly() {
        let dir = tempdir().unwrap();
        let paths = paths_in(dir.path());
        let source = write_temp(dir.path(), "App.AppImage", b"\x7fELF one");
        let record = install_with_options(
            &paths,
            &request(&source, "Portable App"),
            IntegrationOptions {
                launcher: false,
                refresh_caches: false,
            },
        )
        .unwrap();
        assert!(!record.launcher_created);
        assert!(!record.desktop_file.exists());
        assert!(record.icon_files.is_empty());
        let portable_config = record.installed_path.with_extension("AppImage.config");
        fs::create_dir(&portable_config).unwrap();
        fs::write(portable_config.join("prefs"), "keep me").unwrap();
        uninstall(&paths, &record.id).unwrap();
        assert!(!record.installed_path.exists());
        assert_eq!(
            fs::read_to_string(portable_config.join("prefs")).unwrap(),
            "keep me"
        );
    }

    #[test]
    fn uninstall_unknown_id_is_an_error() {
        let dir = tempdir().unwrap();
        let paths = paths_in(dir.path());
        let err = uninstall(&paths, "di-nope").unwrap_err();
        assert!(matches!(err, IntegrationError::Record(_)));
    }

    #[test]
    fn uninstall_never_escapes_managed_dirs() {
        // A tampered record pointing outside DropInstall's directories must
        // not cause deletion of arbitrary files.
        let dir = tempdir().unwrap();
        let paths = paths_in(dir.path());
        let victim = dir.path().join("victim.txt");
        std::fs::write(&victim, "precious").unwrap();

        std::fs::create_dir_all(paths.integration_dir()).unwrap();
        let tampered = AppImageRecord {
            id: "di-evil".into(),
            name: "Evil".into(),
            source_path: PathBuf::from("/tmp/x"),
            installed_path: victim.clone(), // outside apps_dir
            desktop_file: victim.clone(),
            launcher_created: true,
            icon_files: vec![victim.clone()],
            installed_at: 0,
            size: 1,
        };
        let file = paths.integration_dir().join("di-evil.json");
        std::fs::write(&file, serde_json::to_string(&tampered).unwrap()).unwrap();

        let _ = uninstall(&paths, "di-evil");
        assert!(victim.exists(), "victim file must survive");
    }

    #[test]
    fn list_skips_corrupt_records() {
        let dir = tempdir().unwrap();
        let paths = paths_in(dir.path());
        std::fs::create_dir_all(paths.integration_dir()).unwrap();
        std::fs::write(paths.integration_dir().join("bad.json"), "{not json").unwrap();
        std::fs::write(paths.integration_dir().join("notes.txt"), "ignored").unwrap();
        assert!(list(&paths).is_empty());
    }

    #[test]
    fn quote_exec_handles_hostile_paths() {
        assert_eq!(quote_exec("/usr/bin/app"), "/usr/bin/app");
        assert_eq!(quote_exec("/opt/My App/run"), "\"/opt/My App/run\"");
        assert_eq!(quote_exec("/tmp/a\"b"), "\"/tmp/a\\\"b\"");
    }

    #[test]
    fn install_without_icon_still_works() {
        let dir = tempdir().unwrap();
        let paths = paths_in(dir.path());
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        let source = write_temp(dir.path().join("src"), "app.AppImage", b"\x7fELF");
        let mut req = request(&source, "No Icon");
        req.icon = None;
        let record = install(&paths, &req).unwrap();
        assert!(record.icon_files.is_empty());
        assert!(record.desktop_file.exists());
    }

    #[test]
    fn missing_source_file_fails_cleanly() {
        let dir = tempdir().unwrap();
        let paths = paths_in(dir.path());
        let source = dir.path().join("does-not-exist.AppImage");
        let err = install(&paths, &request(&source, "Ghost")).unwrap_err();
        assert!(matches!(
            err,
            IntegrationError::Fs(_) | IntegrationError::Io { .. }
        ));
        // No partial state.
        assert!(list(&paths).is_empty());
        assert!(!paths.apps_dir().join("di-ghost").exists());
    }
}
