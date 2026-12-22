//! XDG MIME association registration.
//!
//! DropInstall can register itself as a handler for the four package
//! formats. Two rules govern every write:
//!
//! 1. **Never silently clobber an existing default.** If the user (or
//!    another application) already owns a `Default Applications` entry for a
//!    type, it is kept unless the user explicitly asked to take over.
//! 2. **Always back up first.** `mimeapps.list` is copied aside before the
//!    first modification DropInstall ever makes to it.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use thiserror::Error;

use crate::config::AppPaths;
use crate::package::PackageFormat;
use crate::utils::filesystem::{FsError, atomic_write};

/// MIME type of Debian packages.
pub const MIME_DEB: &str = "application/vnd.debian.binary-package";
/// MIME type of RPM packages.
pub const MIME_RPM: &str = "application/x-rpm";
/// MIME type of AppImages.
pub const MIME_APPIMAGE: &str = "application/vnd.appimage";
/// MIME type DropInstall declares for Arch packages (`*.pkg.tar.*`).
///
/// shared-mime-info has no standard type for these, so DropInstall ships
/// its own definition in `dropinstall.xml`.
pub const MIME_ARCH: &str = "application/x-archpkg";

/// The MIME type DropInstall handles for a package format.
pub fn mime_type_for(format: PackageFormat) -> &'static str {
    match format {
        PackageFormat::Deb => MIME_DEB,
        PackageFormat::Rpm => MIME_RPM,
        PackageFormat::AppImage => MIME_APPIMAGE,
        PackageFormat::Arch => MIME_ARCH,
        PackageFormat::FlatpakRef => "application/vnd.flatpak.ref",
        PackageFormat::FlatpakBundle => "application/vnd.flatpak",
    }
}

/// All four MIME types DropInstall can handle, in display order.
pub const ALL_MIME_TYPES: [&str; 4] = [MIME_DEB, MIME_RPM, MIME_APPIMAGE, MIME_ARCH];

#[derive(Debug, Error)]
pub enum MimeError {
    #[error(transparent)]
    Fs(#[from] FsError),
    #[error("could not read {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
}

/// Outcome of a registration attempt, for honest reporting in the UI.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MimeReport {
    /// Types whose default is now DropInstall (newly added or forced).
    pub set: Vec<String>,
    /// Types that already had a different default and were left alone.
    pub kept: Vec<String>,
    /// Types added to `[Added Associations]` (safe, non-exclusive).
    pub associated: Vec<String>,
    /// Whether a backup of `mimeapps.list` was created.
    pub backed_up: bool,
}

/// Which `mimeapps.list` sections DropInstall touches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    DefaultApplications,
    AddedAssociations,
}

impl Section {
    fn header(self) -> &'static str {
        match self {
            Section::DefaultApplications => "[Default Applications]",
            Section::AddedAssociations => "[Added Associations]",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Section::DefaultApplications => "Default Applications",
            Section::AddedAssociations => "Added Associations",
        }
    }
}

/// Register `desktop_id` as a handler for all four package formats.
///
/// * `force == false` (the default path): existing defaults are preserved
///   and reported in [`MimeReport::kept`].
/// * `force == true` (explicit user choice in Settings): existing defaults
///   are replaced — but only after a backup has been taken.
///
/// `[Added Associations]` is always updated: it only widens the "Open With"
/// menu and never changes who opens a file by default.
pub fn register_handlers(
    paths: &AppPaths,
    desktop_id: &str,
    force: bool,
) -> Result<MimeReport, MimeError> {
    let file = paths.mimeapps_file();
    let original = match fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(source) => {
            return Err(MimeError::Read {
                path: file.clone(),
                source,
            });
        }
    };

    let mut report = MimeReport::default();
    let mut current = original.clone();

    for mime in ALL_MIME_TYPES {
        // 1. Default Applications — never clobber unless forced.
        match current_default(&current, mime) {
            Some(existing) if !force && !existing.split(';').any(|id| id == desktop_id) => {
                report.kept.push(mime.to_string());
            }
            Some(existing) if existing.split(';').any(|id| id == desktop_id) => {
                // Already ours; nothing to do.
            }
            _ => {
                if set_key(&mut current, Section::DefaultApplications, mime, desktop_id) {
                    report.set.push(mime.to_string());
                }
            }
        }

        // 2. Added Associations — always append if missing.
        if !has_association(&current, mime, desktop_id) {
            append_association(&mut current, mime, desktop_id);
            report.associated.push(mime.to_string());
        }
    }

    if current == original {
        return Ok(report);
    }

    // Backup before the first modification (never overwrite an older backup).
    if !original.is_empty() && !paths.mimeapps_backup_file().exists() {
        atomic_write(&paths.mimeapps_backup_file(), original.as_bytes())?;
        report.backed_up = true;
    }

    atomic_write(&file, current.as_bytes())?;
    Ok(report)
}

/// Remove `desktop_id` from DropInstall-managed associations, restoring the
/// previous default from the backup when the entry was set by DropInstall.
pub fn unregister_handlers(paths: &AppPaths, desktop_id: &str) -> Result<(), MimeError> {
    let file = paths.mimeapps_file();
    let text = match fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(MimeError::Read {
                path: file.clone(),
                source,
            });
        }
    };

    let mut current = text.clone();
    for mime in ALL_MIME_TYPES {
        if current_default(&current, mime).is_some_and(|d| d == desktop_id) {
            // Restore the pre-DropInstall default when we have a backup.
            let restored = paths
                .mimeapps_backup_file()
                .to_str()
                .and_then(|_| fs::read_to_string(paths.mimeapps_backup_file()).ok())
                .and_then(|backup| current_default(&backup, mime));
            match restored {
                Some(previous) => {
                    set_key(&mut current, Section::DefaultApplications, mime, &previous);
                }
                None => {
                    remove_key(&mut current, Section::DefaultApplications, mime);
                }
            }
        }
        remove_association(&mut current, mime, desktop_id);
    }

    if current != text {
        atomic_write(&file, current.as_bytes())?;
    }
    Ok(())
}

/// Write DropInstall's MIME package XML (declares the Arch package type)
/// and refresh the user MIME database. Best-effort: a missing
/// `update-mime-database` is reported, not fatal.
pub fn install_mime_package(paths: &AppPaths) -> Result<bool, MimeError> {
    let dir = paths.mime_packages_dir();
    fs::create_dir_all(&dir).map_err(|source| MimeError::Read {
        path: dir.clone(),
        source,
    })?;
    let xml = mime_package_xml();
    let file = dir.join(crate::config::MIME_PACKAGE_FILE);
    let existed = file.exists();
    atomic_write(&file, xml.as_bytes())?;

    let refreshed = match crate::utils::process::which("update-mime-database") {
        Some(tool) => {
            let spec = crate::utils::process::CommandSpec::new(tool, [paths.data_home.as_path()]);
            crate::utils::process::run_capture(&spec).is_ok()
        }
        None => false,
    };
    // Returning `refreshed` lets the caller warn honestly; `existed` is
    // available for reporting "already installed".
    let _ = existed;
    Ok(refreshed)
}

/// The XML content of DropInstall's MIME package.
///
/// Deliberately glob-only: a `<magic>` rule is only correct if it matches
/// real file bytes, and `*.pkg.tar.*` covers three different container
/// headers (zstd, xz, plain tar). shared-mime-info resolves these from
/// the glob alone, and no other package on the system claims them.
pub fn mime_package_xml() -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<mime-type xmlns="http://www.freedesktop.org/standards/shared-mime-info" type="{MIME_ARCH}">
  <comment>Arch Linux package</comment>
  <glob pattern="*.pkg.tar.*"/>
</mime-type>
"#
    )
}

// --- mimeapps.list editing -------------------------------------------------

/// Read the value of `key` inside `section`, if present.
fn lookup(text: &str, section: Section, key: &str) -> Option<String> {
    let mut in_section = false;
    for line in text.lines() {
        let line = line.trim();
        if let Some(header) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            in_section = header.trim() == section.key();
            continue;
        }
        if !in_section || line.starts_with('#') {
            continue;
        }
        if let Some(value) = line.strip_prefix(&format!("{key}=")) {
            // Values are semicolon-terminated lists; normalise the trailing
            // separator away so comparisons are stable.
            return Some(value.trim().trim_end_matches(';').to_string());
        }
    }
    None
}

/// Current default handler chain for `mime`.
fn current_default(text: &str, mime: &str) -> Option<String> {
    lookup(text, Section::DefaultApplications, mime)
}

/// Whether `desktop_id` is already in the `Added Associations` list.
fn has_association(text: &str, mime: &str, desktop_id: &str) -> bool {
    lookup(text, Section::AddedAssociations, mime)
        .is_some_and(|v| v.split(';').any(|id| id == desktop_id))
}

/// Insert or replace `key=value` inside `section`, creating the section if
/// needed. Returns whether anything changed.
fn set_key(text: &mut String, section: Section, key: &str, value: &str) -> bool {
    let lines: Vec<String> = text.lines().map(str::to_string).collect();
    let mut out: Vec<String> = Vec::with_capacity(lines.len() + 2);
    let mut in_section = false;
    let mut replaced = false;
    let mut section_seen = false;

    for line in lines {
        if let Some(header) = line
            .trim()
            .strip_prefix('[')
            .and_then(|l| l.strip_suffix(']'))
        {
            // Leaving the target section without finding the key: insert now.
            if in_section && !replaced {
                out.push(format!("{key}={value}"));
                replaced = true;
            }
            in_section = header.trim() == section.key();
            if in_section {
                section_seen = true;
            }
            out.push(line);
            continue;
        }
        if in_section && !line.trim_start().starts_with('#') {
            let prefix = format!("{key}=");
            if line.trim_start().starts_with(&prefix) {
                if !replaced {
                    out.push(format!("{key}={value}"));
                    replaced = true;
                }
                continue; // drop the old line
            }
        }
        out.push(line);
    }

    if in_section && !replaced {
        out.push(format!("{key}={value}"));
        replaced = true;
    }

    if !section_seen {
        if !out.is_empty() && !out.last().is_some_and(|l| l.trim().is_empty()) {
            out.push(String::new());
        }
        out.push(section.header().to_string());
        out.push(format!("{key}={value}"));
        replaced = true;
    }

    if !replaced {
        return false;
    }
    let mut new_text = out.join("\n");
    if !new_text.ends_with('\n') {
        new_text.push('\n');
    }
    *text = new_text;
    true
}

/// Remove `key` (and only that key) from `section`.
fn remove_key(text: &mut String, section: Section, key: &str) {
    let prefix = format!("{key}=");
    let mut in_section = false;
    let out: Vec<String> = text
        .lines()
        .filter(|line| {
            let trimmed = line.trim();
            if let Some(header) = trimmed.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                in_section = header.trim() == section.key();
                return true;
            }
            !(in_section && trimmed.starts_with(&prefix))
        })
        .map(str::to_string)
        .collect();
    let mut new_text = out.join("\n");
    if !new_text.ends_with('\n') {
        new_text.push('\n');
    }
    *text = new_text;
}

/// Append `desktop_id` to the `Added Associations` list for `mime`.
fn append_association(text: &mut String, mime: &str, desktop_id: &str) {
    let existing = lookup(text, Section::AddedAssociations, mime);
    let value = match existing {
        Some(list) if !list.is_empty() => format!("{list};{desktop_id};"),
        _ => format!("{desktop_id};"),
    };
    set_key(text, Section::AddedAssociations, mime, &value);
}

/// Remove `desktop_id` from the `Added Associations` list for `mime`.
fn remove_association(text: &mut String, mime: &str, desktop_id: &str) {
    let Some(list) = lookup(text, Section::AddedAssociations, mime) else {
        return;
    };
    let kept: Vec<&str> = list
        .split(';')
        .filter(|id| !id.is_empty() && *id != desktop_id)
        .collect();
    if kept.is_empty() {
        remove_key(text, Section::AddedAssociations, mime);
    } else {
        let mut value = kept.join(";");
        value.push(';');
        set_key(text, Section::AddedAssociations, mime, &value);
    }
}

/// Parse a `mimeapps.list` into section → (key → value) maps (for tests and
/// reporting).
pub fn parse_mimeapps(text: &str) -> BTreeMap<String, BTreeMap<String, String>> {
    let mut out: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut current = String::new();
    for line in text.lines() {
        let line = line.trim();
        if let Some(header) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            current = header.trim().to_string();
            out.entry(current.clone()).or_default();
            continue;
        }
        if current.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            out.entry(current.clone()).or_default().insert(
                k.trim().to_string(),
                v.trim().trim_end_matches(';').to_string(),
            );
        }
    }
    out
}

// --- desktop entry (the "Open With" half) ---------------------------------

/// Render DropInstall's own `.desktop` file.
///
/// `%F` (not `%f`) so a multi-file launch forwards every path, and the
/// declared `MimeType` list is exactly [`ALL_MIME_TYPES`] — no type is
/// invented here.
pub fn desktop_entry(exec: &str) -> String {
    let program = quote_exec(exec);
    let try_exec = if exec.contains([' ', '"', '\\', '\t']) {
        // `TryExec` takes a bare path; skip it rather than write something
        // the desktop entry spec would reject.
        String::new()
    } else {
        format!("TryExec={exec}\n")
    };
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Version=1.0\n\
         Name=DropInstall\n\
         GenericName=Package Installer\n\
         Comment=Safely inspect and install .deb, .rpm, .AppImage and Arch packages\n\
         Exec={program} %F\n\
         {try_exec}\
         Icon={app_id}\n\
         Terminal=false\n\
         StartupNotify=true\n\
         Categories=System;\n\
         MimeType={mimes}\n\
         Keywords=deb;rpm;appimage;pacman;package;installer;archive;\n\
         StartupWMClass={app_id}\n",
        app_id = crate::config::APP_ID,
        mimes = ALL_MIME_TYPES
            .iter()
            .map(|m| format!("{m};"))
            .collect::<String>(),
    )
}

/// Quote an executable path for the `Exec=` key when the spec requires it.
fn quote_exec(program: &str) -> String {
    if program.contains([' ', '"', '\\', '\t']) {
        format!("\"{}\"", program.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        program.to_string()
    }
}

/// Install DropInstall's desktop entry into the user's XDG applications
/// directory and refresh the desktop database.
///
/// User-local (no root), idempotent and only ever writes DropInstall's own
/// file. Returns whether the entry actually changed.
pub fn install_desktop_entry(paths: &AppPaths, exec: &str) -> Result<bool, MimeError> {
    let dir = paths.applications_dir();
    fs::create_dir_all(&dir).map_err(|source| MimeError::Read {
        path: dir.clone(),
        source,
    })?;
    let file = dir.join(crate::config::DESKTOP_FILE_NAME);
    let content = desktop_entry(exec);
    let unchanged = fs::read_to_string(&file).is_ok_and(|old| old == content);
    if unchanged {
        return Ok(false);
    }
    atomic_write(&file, content.as_bytes())?;
    refresh_desktop_database(paths);
    Ok(true)
}

/// Remove DropInstall's desktop entry. Nothing else in the applications
/// directory is touched.
pub fn uninstall_desktop_entry(paths: &AppPaths) -> Result<bool, MimeError> {
    let file = paths
        .applications_dir()
        .join(crate::config::DESKTOP_FILE_NAME);
    if !file.exists() {
        return Ok(false);
    }
    fs::remove_file(&file).map_err(|source| MimeError::Read {
        path: file.clone(),
        source,
    })?;
    refresh_desktop_database(paths);
    Ok(true)
}

/// Run `update-desktop-database` over the user's applications directory.
///
/// Best-effort: a missing tool is reported as `false`, never fatal — the
/// desktop file is still usable, GIO just has a stale cache.
pub fn refresh_desktop_database(paths: &AppPaths) -> bool {
    let Some(tool) = crate::utils::process::which("update-desktop-database") else {
        return false;
    };
    let dir = paths.applications_dir();
    let spec = crate::utils::process::CommandSpec::new(tool, [dir.as_path()]);
    crate::utils::process::run_capture(&spec).is_ok()
}

/// Absolute path of the running binary, for `Exec=`/`TryExec=`.
///
/// Regenerated on every run, so a development build in `target/` and an
/// installed `/usr/bin/dropinstall` both end up with a working entry.
pub fn current_exec() -> String {
    std::env::current_exe()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| crate::config::APP_NAME.to_lowercase())
}

/// Everything "Open With" needs, in one call: the desktop entry, the MIME
/// package, and *added* (never exclusive) associations.
///
/// Existing defaults are left alone — [`register_handlers`] only claims a
/// default when none exists — so the user keeps whoever opens these files
/// today until they explicitly choose DropInstall.
pub fn register_open_with(paths: &AppPaths, exec: &str) -> Result<MimeReport, MimeError> {
    ensure_open_with(paths, exec)?;
    register_handlers(paths, crate::config::DESKTOP_FILE_NAME, false)
}

/// Make DropInstall launchable for the four formats **without** editing
/// `mimeapps.list`.
///
/// Writes only DropInstall's own files — the desktop entry and the MIME
/// package — and runs the two standard databases
/// (`update-desktop-database`, `update-mime-database`) so the file manager
/// picks them up. The entry's `MimeType` key is what puts DropInstall in
/// the "Open With" menu; nothing here claims or replaces a default, which
/// is why this is safe to run on every start.
pub fn ensure_open_with(paths: &AppPaths, exec: &str) -> Result<(), MimeError> {
    install_desktop_entry(paths, exec)?;
    // A missing `update-mime-database` only leaves the custom Arch type
    // unresolved; the desktop entry itself still works, so it is reported
    // rather than fatal.
    match install_mime_package(paths) {
        Ok(true) => {}
        Ok(false) => tracing::debug!("update-mime-database unavailable"),
        Err(e) => tracing::warn!("mime package install failed: {e}"),
    }
    Ok(())
}

/// Undo [`register_open_with`]: drop the associations, the MIME package
/// and the desktop entry.
pub fn unregister_open_with(paths: &AppPaths) -> Result<(), MimeError> {
    unregister_handlers(paths, crate::config::DESKTOP_FILE_NAME)?;
    uninstall_desktop_entry(paths)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn paths_in(dir: &std::path::Path) -> AppPaths {
        AppPaths::with_roots(
            dir.join("data"),
            dir.join("config"),
            dir.join("state"),
            dir.join("cache"),
        )
    }

    #[test]
    fn mime_types_match_formats() {
        assert_eq!(mime_type_for(PackageFormat::Deb), MIME_DEB);
        assert_eq!(mime_type_for(PackageFormat::Rpm), MIME_RPM);
        assert_eq!(mime_type_for(PackageFormat::AppImage), MIME_APPIMAGE);
        assert_eq!(mime_type_for(PackageFormat::Arch), MIME_ARCH);
    }

    #[test]
    fn registers_when_no_mimeapps_exists() {
        let dir = tempdir().unwrap();
        let paths = paths_in(dir.path());
        let report =
            register_handlers(&paths, "io.github.dropinstall.DropInstall.desktop", false).unwrap();
        assert_eq!(report.set.len(), 4, "{:?}", report.set);
        assert!(report.kept.is_empty());
        assert_eq!(report.associated.len(), 4);
        // No backup for a file that never existed.
        assert!(!report.backed_up);

        let text = std::fs::read_to_string(paths.mimeapps_file()).unwrap();
        let parsed = parse_mimeapps(&text);
        let defaults = &parsed["Default Applications"];
        assert_eq!(
            defaults[MIME_DEB],
            "io.github.dropinstall.DropInstall.desktop"
        );
        assert!(defaults[MIME_APPIMAGE].contains("dropinstall"));
    }

    #[test]
    fn preserves_existing_defaults_without_force() {
        let dir = tempdir().unwrap();
        let paths = paths_in(dir.path());
        std::fs::create_dir_all(&paths.config_home).unwrap();
        let original = "[Default Applications]\napplication/x-rpm=other.desktop;\n\n[Added Associations]\napplication/x-rpm=other.desktop;\n";
        std::fs::write(paths.mimeapps_file(), original).unwrap();

        let report =
            register_handlers(&paths, "io.github.dropinstall.DropInstall.desktop", false).unwrap();

        assert_eq!(
            report.set.len(),
            3,
            "rpm default must not be taken: {:?}",
            report.set
        );
        assert_eq!(report.kept, vec![MIME_RPM.to_string()]);
        assert!(report.backed_up, "existing file must be backed up");

        let text = std::fs::read_to_string(paths.mimeapps_file()).unwrap();
        let parsed = parse_mimeapps(&text);
        assert_eq!(
            parsed["Default Applications"][MIME_RPM], "other.desktop",
            "existing default preserved"
        );
        // RPM is still offered under Open With.
        assert!(parsed["Added Associations"][MIME_RPM].contains("dropinstall"));
        // Backup contains the original.
        let backup = std::fs::read_to_string(paths.mimeapps_backup_file()).unwrap();
        assert_eq!(backup, original);
    }

    #[test]
    fn force_replaces_existing_default() {
        let dir = tempdir().unwrap();
        let paths = paths_in(dir.path());
        std::fs::create_dir_all(&paths.config_home).unwrap();
        std::fs::write(
            paths.mimeapps_file(),
            "[Default Applications]\napplication/x-rpm=other.desktop;\n",
        )
        .unwrap();

        let report =
            register_handlers(&paths, "io.github.dropinstall.DropInstall.desktop", true).unwrap();
        assert_eq!(report.set.len(), 4);
        assert!(report.kept.is_empty());

        let text = std::fs::read_to_string(paths.mimeapps_file()).unwrap();
        assert!(text.contains("application/x-rpm=io.github.dropinstall.DropInstall.desktop"));
        // The untouched original is preserved in the backup.
        let backup = std::fs::read_to_string(paths.mimeapps_backup_file()).unwrap();
        assert!(backup.contains("other.desktop"));
    }

    #[test]
    fn registration_is_idempotent() {
        let dir = tempdir().unwrap();
        let paths = paths_in(dir.path());
        let id = "io.github.dropinstall.DropInstall.desktop";
        register_handlers(&paths, id, false).unwrap();
        let second = register_handlers(&paths, id, false).unwrap();
        assert!(
            second.set.is_empty(),
            "already registered: {:?}",
            second.set
        );
        assert!(second.kept.is_empty());
        assert!(second.associated.is_empty());
        assert!(!second.backed_up);
    }

    #[test]
    fn unregister_restores_backup_default() {
        let dir = tempdir().unwrap();
        let paths = paths_in(dir.path());
        std::fs::create_dir_all(&paths.config_home).unwrap();
        let original = "[Default Applications]\napplication/x-rpm=other.desktop;\n";
        std::fs::write(paths.mimeapps_file(), original).unwrap();

        register_handlers(&paths, "io.github.dropinstall.DropInstall.desktop", true).unwrap();
        unregister_handlers(&paths, "io.github.dropinstall.DropInstall.desktop").unwrap();

        let text = std::fs::read_to_string(paths.mimeapps_file()).unwrap();
        let parsed = parse_mimeapps(&text);
        assert_eq!(parsed["Default Applications"][MIME_RPM], "other.desktop");
        // DropInstall is no longer associated anywhere.
        assert!(!text.contains("dropinstall"), "{text}");
    }

    #[test]
    fn unregister_on_missing_file_is_fine() {
        let dir = tempdir().unwrap();
        let paths = paths_in(dir.path());
        unregister_handlers(&paths, "x.desktop").unwrap();
    }

    #[test]
    fn comments_and_other_sections_survive() {
        let dir = tempdir().unwrap();
        let paths = paths_in(dir.path());
        std::fs::create_dir_all(&paths.config_home).unwrap();
        let original = "# my comment\n[Default Applications]\n# inline comment\ntext/plain=foo.desktop;\n\n[Other]\nkey=value;\n";
        std::fs::write(paths.mimeapps_file(), original).unwrap();

        register_handlers(&paths, "io.github.dropinstall.DropInstall.desktop", false).unwrap();

        let text = std::fs::read_to_string(paths.mimeapps_file()).unwrap();
        assert!(text.starts_with("# my comment"), "{text}");
        assert!(text.contains("# inline comment"), "{text}");
        assert!(text.contains("[Other]\nkey=value;"), "{text}");
        assert!(text.contains("text/plain=foo.desktop;"), "{text}");
    }

    #[test]
    fn mime_package_xml_declares_arch_type() {
        let xml = mime_package_xml();
        assert!(xml.contains(MIME_ARCH));
        assert!(xml.contains("*.pkg.tar.*"));
        assert!(xml.contains("<?xml version=\"1.0\""));
    }

    #[test]
    fn checked_in_mime_package_matches_the_generated_one() {
        let on_disk = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("data/dropinstall.xml");
        let content = std::fs::read_to_string(&on_disk)
            .unwrap_or_else(|e| panic!("{}: {e}", on_disk.display()));
        assert_eq!(
            content,
            mime_package_xml(),
            "data/dropinstall.xml is out of date"
        );
    }

    #[test]
    fn install_mime_package_writes_file() {
        let dir = tempdir().unwrap();
        let paths = paths_in(dir.path());
        install_mime_package(&paths).unwrap();
        let file = paths
            .mime_packages_dir()
            .join(crate::config::MIME_PACKAGE_FILE);
        assert!(file.exists());
        let content = std::fs::read_to_string(file).unwrap();
        assert!(content.contains(MIME_ARCH));
    }

    #[test]
    fn associations_can_be_removed_cleanly() {
        let dir = tempdir().unwrap();
        let paths = paths_in(dir.path());
        register_handlers(&paths, "io.github.dropinstall.DropInstall.desktop", false).unwrap();
        unregister_handlers(&paths, "io.github.dropinstall.DropInstall.desktop").unwrap();
        let text = std::fs::read_to_string(paths.mimeapps_file()).unwrap();
        assert!(!text.contains("dropinstall"), "{text}");
    }
}
