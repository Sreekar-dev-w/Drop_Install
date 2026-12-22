//! User-local, versioned AppImage registry. All operations are blocking; GUI
//! callers must run them on a worker. AppImages are never executed here.
//!
//! This registry is deliberately separate from legacy integrations. It uses a
//! stable executable pathname so AppImage portable `.home` and `.config`
//! directories keep working across replacement and rollback.

mod files;
mod metadata;
#[cfg(test)]
mod tests;

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config::AppPaths;
use crate::integration::desktop_entry::{self, DesktopEntryData};
use crate::package::{InspectError, Inspection, PackageFile, PackageFormat, compat};
use crate::system::SystemInfo;
use crate::utils::time;

use self::files::{IoAt, digest, sync_dir};

const STORAGE_SUBDIR: &str = "appimages";
const STATE_CAP: usize = 64 * 1024;

#[derive(Debug, Error)]
pub enum RegistryError {
    #[error("I/O error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error(transparent)]
    Inspect(#[from] InspectError),
    #[error("{0}")]
    Invalid(String),
    #[error("unsafe or unexpected managed path: {0}")]
    UnsafePath(PathBuf),
    #[error("invalid registry record: {0}")]
    Record(String),
    #[error("multiple or conflicting AppImage identities for {0}")]
    AmbiguousIdentity(String),
    #[error("{name} is already managed as {id}; explicitly approve replacement")]
    ReplacementRequired { id: String, name: String },
    #[error("the registry changed after preparation; review this AppImage again")]
    StalePreparation,
    #[error("no registered AppImage with ID {0}")]
    NotFound(String),
    #[error("no previous version is available for {0}")]
    NoPreviousVersion(String),
    #[error("integrity check failed for {0}")]
    Integrity(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppVersion {
    pub version: Option<String>,
    pub sha256: String,
    pub size: u64,
    pub source_path: PathBuf,
    pub installed_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppRecord {
    pub id: String,
    pub name: String,
    pub desktop_id: Option<String>,
    pub installed_path: PathBuf,
    pub desktop_file: Option<PathBuf>,
    pub current: AppVersion,
    pub previous: Option<AppVersion>,
    // Fallback eligibility must not be derived from a filename or a slug.
    name_key: Option<String>,
    storage_root: PathBuf,
    icon_extension: Option<String>,
    #[serde(default)]
    icon_sha256: Option<String>,
    launcher_sha256: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Candidate {
    pub name: String,
    pub desktop_id: Option<String>,
    pub version: Option<String>,
    pub sha256: String,
    pub size: u64,
    pub source_path: PathBuf,
    pub warnings: Vec<String>,
}

/// Holds a non-executable, privately staged copy until the caller makes a
/// decision. The public fields are previews; mutating them cannot change what
/// is committed or bypass the expected-state check.
pub struct PreparedImport {
    pub candidate: Candidate,
    pub existing: Option<AppRecord>,
    staged: File,
    origin: PathBuf,
    reviewed: Option<AppRecord>,
    inspected: metadata::Inspected,
}

impl fmt::Debug for PreparedImport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedImport")
            .field("candidate", &self.candidate)
            .field("existing", &self.existing)
            .finish_non_exhaustive()
    }
}

impl PreparedImport {
    /// Present the inspection already performed on the staged bytes. This
    /// neither opens the original source again nor exposes the private copy.
    pub fn inspection(&self, system: &SystemInfo) -> Inspection {
        let candidate = &self.inspected.candidate;
        let source = PackageFile {
            path: candidate.source_path.clone(),
            size: candidate.size,
        };
        let details = &self.inspected.details;
        let mut metadata = details.to_metadata(&source);
        metadata.name = Some(candidate.name.clone());
        metadata.version = candidate.version.clone();
        let format = PackageFormat::AppImage;
        let arch = details.machine.clone();
        let compatibility = compat::check(format, &arch, system);
        let method = compat::install_method(format, system, &compatibility);
        Inspection {
            file_name: source.file_name(),
            path: source.path,
            size: source.size,
            format,
            metadata,
            arch,
            compatibility,
            method,
            warnings: candidate.warnings.clone(),
            appimage: Some(details.clone()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ImportOptions {
    /// Optional absolute parent directory for new imports. It must support
    /// Unix permissions, hard links, and atomic rename. Existing applications
    /// never move on update.
    pub storage_dir: Option<PathBuf>,
    /// Create a desktop entry for a new app; updates preserve the entry.
    pub launcher: bool,
    /// Install an embedded icon for a newly created launcher.
    pub icon: bool,
    /// The reviewed existing application may be replaced. Defaults to false.
    pub replace: bool,
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            storage_dir: None,
            launcher: true,
            icon: true,
            replace: false,
        }
    }
}

/// Stage and inspect the source. Reopening or changing the original path after
/// this operation cannot affect the import.
pub fn prepare(paths: &AppPaths, source: &Path) -> Result<PreparedImport, RegistryError> {
    let origin = files::registry_root(paths)?;
    let mut staged = tempfile::tempfile_in(&origin).at(&origin)?;
    let (source_path, size, sha256) = files::stage(source, &mut staged)?;
    let inspected = metadata::inspect(&files::fd_path(&staged), source_path, size, sha256)?;
    let registry = Registry::open(paths)?;
    let reviewed = match_identity(&registry.records()?, &inspected)?;
    Ok(PreparedImport {
        candidate: inspected.candidate.clone(),
        existing: reviewed.clone(),
        staged,
        origin,
        reviewed,
        inspected,
    })
}

/// Commit the precise staged bytes reviewed by the caller. Incoming metadata
/// never controls the launch command. A replacement requires explicit consent
/// and an unchanged match since preparation, including across CLI/UI races.
pub fn commit(
    paths: &AppPaths,
    prepared: PreparedImport,
    options: ImportOptions,
) -> Result<AppRecord, RegistryError> {
    let registry = Registry::open(paths)?;
    if registry.root != prepared.origin {
        return Err(RegistryError::StalePreparation);
    }
    let matching = match_identity(&registry.records()?, &prepared.inspected)?;
    if matching != prepared.reviewed {
        return Err(RegistryError::StalePreparation);
    }
    if let Some(old) = matching {
        if !options.replace {
            return Err(RegistryError::ReplacementRequired {
                id: old.id,
                name: old.name,
            });
        }
        registry.replace(old, &prepared)
    } else {
        registry.install(&prepared, options)
    }
}

/// List registry entries, without hashing potentially large AppImages.
pub fn list(paths: &AppPaths) -> Result<Vec<AppRecord>, RegistryError> {
    Registry::open(paths)?.records()
}

/// Validate the current managed executable against its recorded size and SHA-256.
/// This detects byte changes, not publisher authenticity.
pub fn verify(paths: &AppPaths, id: &str) -> Result<AppRecord, RegistryError> {
    let registry = Registry::open(paths)?;
    let record = registry.find(id)?;
    require_app_directory(&record)?;
    files::check_version(&record.installed_path, &record.current)?;
    Ok(record)
}

/// Restore the one retained previous version. This consumes the rollback slot.
pub fn rollback(paths: &AppPaths, id: &str) -> Result<AppRecord, RegistryError> {
    let registry = Registry::open(paths)?;
    registry.restore(&registry.find(id)?)
}

/// Roll back only if the confirmed record is still current under the lock.
pub(crate) fn rollback_reviewed(
    paths: &AppPaths,
    expected: &AppRecord,
) -> Result<AppRecord, RegistryError> {
    let registry = Registry::open(paths)?;
    registry.restore(&registry.find_reviewed(expected)?)
}

/// Remove only artifacts owned by this registry, not the source image, legacy
/// files, portable settings, or any other files beside the executable.
pub fn uninstall(paths: &AppPaths, id: &str) -> Result<AppRecord, RegistryError> {
    let registry = Registry::open(paths)?;
    let record = registry.find(id)?;
    registry.remove(&record)?;
    Ok(record)
}

/// Uninstall only if the confirmed record is still current under the lock.
pub(crate) fn uninstall_reviewed(
    paths: &AppPaths,
    expected: &AppRecord,
) -> Result<AppRecord, RegistryError> {
    let registry = Registry::open(paths)?;
    let record = registry.find_reviewed(expected)?;
    registry.remove(&record)?;
    Ok(record)
}

// A replacement is committed by a single rename over the stable executable.
// The durable intent covers the interval before/after that rename. A recovery
// can identify the winning version by a hard link's inode, without hashing the
// image every time the library opens. All operations hold the same flock.
#[derive(Serialize, Deserialize)]
struct RecordFile {
    active: AppRecord,
    pending: Option<AppRecord>,
    #[serde(default)]
    installing: bool,
    #[serde(default)]
    removing: bool,
}

struct Registry<'a> {
    paths: &'a AppPaths,
    root: PathBuf,
    _lock: File,
}

impl<'a> Registry<'a> {
    fn open(paths: &'a AppPaths) -> Result<Self, RegistryError> {
        let root = files::registry_root(paths)?;
        let lock = files::lock(&root.join("lock"))?;
        Ok(Self {
            paths,
            root,
            _lock: lock,
        })
    }

    fn record_path(&self, id: &str) -> PathBuf {
        self.root.join(format!("{id}.json"))
    }

    fn records(&self) -> Result<Vec<AppRecord>, RegistryError> {
        let mut out = Vec::new();
        for entry in fs::read_dir(&self.root).at(&self.root)? {
            let entry = entry.at(&self.root)?;
            let path = entry.path();
            if path.extension().is_some_and(|s| s == "json") {
                let id = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default();
                if let Some(record) = self.read(id)? {
                    out.push(record);
                }
            }
        }
        out.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then(a.id.cmp(&b.id))
        });
        Ok(out)
    }

    fn find(&self, id: &str) -> Result<AppRecord, RegistryError> {
        self.read(id)?
            .ok_or_else(|| RegistryError::NotFound(id.into()))
    }

    fn find_reviewed(&self, expected: &AppRecord) -> Result<AppRecord, RegistryError> {
        self.read(&expected.id)?
            .filter(|record| record == expected)
            .ok_or(RegistryError::StalePreparation)
    }

    fn write(
        &self,
        active: &AppRecord,
        pending: Option<&AppRecord>,
        removing: bool,
    ) -> Result<(), RegistryError> {
        self.write_state(RecordFile {
            active: active.clone(),
            pending: pending.cloned(),
            installing: false,
            removing,
        })
    }

    fn write_install_intent(&self, record: &AppRecord) -> Result<(), RegistryError> {
        self.write_state(RecordFile {
            active: record.clone(),
            pending: None,
            installing: true,
            removing: false,
        })
    }

    fn write_state(&self, payload: RecordFile) -> Result<(), RegistryError> {
        let bytes =
            serde_json::to_vec(&payload).map_err(|e| RegistryError::Record(e.to_string()))?;
        if bytes.len() > STATE_CAP {
            return Err(RegistryError::Record("record exceeds size limit".into()));
        }
        files::write_atomic(
            &self.record_path(&payload.active.id),
            &bytes,
            payload.installing,
        )
    }

    fn read(&self, id: &str) -> Result<Option<AppRecord>, RegistryError> {
        if !metadata::valid_id(id) {
            return Err(RegistryError::Invalid(format!("invalid registry ID: {id}")));
        }
        let path = self.record_path(id);
        let Some(file) = files::open_optional(&path, 0o600)? else {
            return Ok(None);
        };
        let mut bytes = Vec::new();
        file.take(STATE_CAP as u64 + 1)
            .read_to_end(&mut bytes)
            .at(&path)?;
        if bytes.len() > STATE_CAP {
            return Err(RegistryError::Record(format!(
                "{} exceeds size limit",
                path.display()
            )));
        }
        let mut state: RecordFile = serde_json::from_slice(&bytes)
            .map_err(|e| RegistryError::Record(format!("{}: {e}", path.display())))?;
        self.validate(id, &state.active)?;
        if state.removing || state.installing {
            if state.pending.is_some()
                || (state.installing && (state.removing || state.active.previous.is_some()))
            {
                return Err(RegistryError::Record("conflicting registry intents".into()));
            }
            // A prior operation may have published its intent but failed to
            // sync it. Do not delete artifacts until the intent is durable.
            sync_dir(&self.root)?;
            self.finish_remove(&state.active, state.installing)?;
            return Ok(None);
        }
        if let Some(pending) = state.pending.take() {
            self.validate(id, &pending)?;
            let mut expected = state.active.clone();
            expected.current = pending.current.clone();
            expected.previous = pending.previous.clone();
            let replacement = pending.previous.as_ref() == Some(&state.active.current);
            let rollback = pending.previous.is_none()
                && state.active.previous.as_ref() == Some(&pending.current);
            if pending != expected
                || pending.current.sha256 == state.active.current.sha256
                || !(replacement || rollback)
            {
                return Err(RegistryError::Record(
                    "inconsistent pending replacement".into(),
                ));
            }
            require_app_directory(&pending)?;
            // Establish both barriers again before pruning either possible
            // winner; the interrupted writer may have failed either sync.
            sync_dir(&self.root)?;
            sync_dir(app_dir(&pending))?;
            let incoming = blob(&pending, &pending.current);
            let activated = files::same_inode(&pending.installed_path, &incoming)?;
            let still_active = files::same_inode(
                &state.active.installed_path,
                &blob(&state.active, &state.active.current),
            )?;
            if activated == still_active {
                return Err(RegistryError::Integrity(pending.installed_path));
            }
            files::remove_owned(&incoming_copy(&pending))?;
            let link = activation_link(&pending);
            if files::same_owned_inode(&link, &incoming)? {
                files::remove(&link)?;
                sync_dir(app_dir(&pending))?;
            }
            if activated {
                prune(&state.active, &pending)?;
                self.write(&pending, None, false)?;
                state.active = pending;
            } else {
                prune(&pending, &state.active)?;
                self.write(&state.active, None, false)?;
            }
        }
        Ok(Some(state.active))
    }

    fn validate(&self, id: &str, record: &AppRecord) -> Result<(), RegistryError> {
        let expected_launcher = self.paths.applications_dir().join(format!("{id}.desktop"));
        if record.id != id
            || !files::absolute_clean(&record.storage_root)
            || record
                .storage_root
                .file_name()
                .is_none_or(|s| s != STORAGE_SUBDIR)
            || record.installed_path != record.storage_root.join(id).join(format!("{id}.AppImage"))
            || record
                .desktop_file
                .as_ref()
                .is_some_and(|p| p != &expected_launcher)
            || record.desktop_file.is_some() != record.launcher_sha256.is_some()
            || record
                .launcher_sha256
                .as_deref()
                .is_some_and(|s| !metadata::valid_hash(s))
            || record
                .icon_extension
                .as_deref()
                .is_some_and(|ext| !matches!(ext, "png" | "svg" | "xpm"))
            || (record.icon_extension.is_some() && record.desktop_file.is_none())
            || record
                .icon_sha256
                .as_deref()
                .is_some_and(|hash| record.icon_extension.is_none() || !metadata::valid_hash(hash))
            || !metadata::valid_hash(&record.current.sha256)
            || record.previous.as_ref().is_some_and(|v| {
                !metadata::valid_hash(&v.sha256) || v.sha256 == record.current.sha256
            })
            || !metadata::valid_record_identity(record)
        {
            return Err(RegistryError::Record(format!("invalid fields for {id}")));
        }
        Ok(())
    }

    fn install(
        &self,
        prepared: &PreparedImport,
        options: ImportOptions,
    ) -> Result<AppRecord, RegistryError> {
        let inspected = &prepared.inspected;
        let candidate = &inspected.candidate;
        let id = metadata::id_for(inspected);
        let storage = options
            .storage_dir
            .unwrap_or_else(|| self.paths.dropinstall_data_dir());
        files::directory(&storage, true, false)?;
        let storage_root = storage.join(STORAGE_SUBDIR);
        files::directory(&storage_root, true, true)?;
        let dir = storage_root.join(&id);
        files::directory(&dir, true, true)?;
        let desktop_file = options
            .launcher
            .then(|| self.paths.applications_dir().join(format!("{id}.desktop")));
        let icon = if options.launcher && options.icon {
            inspected.icon.as_ref()
        } else {
            None
        };
        let mut record = AppRecord {
            id: id.clone(),
            name: candidate.name.clone(),
            desktop_id: candidate.desktop_id.clone(),
            installed_path: dir.join(format!("{id}.AppImage")),
            desktop_file,
            current: version(candidate),
            previous: None,
            name_key: inspected.name_key.clone(),
            storage_root,
            icon_extension: icon.map(|icon| icon.kind.extension().into()),
            icon_sha256: icon.map(|icon| digest(&icon.bytes)),
            launcher_sha256: None,
        };
        let artifact = blob(&record, &record.current);
        let icon_file = icon_path(&record);
        let launcher_text = if let Some(launcher) = &record.desktop_file {
            files::directory(launcher.parent().expect("launcher parent"), true, false)?;
            let text = desktop_entry::render(&DesktopEntryData {
                name: record.name.clone(),
                comment: inspected.comment.clone(),
                exec: metadata::exec(&record.installed_path)?,
                icon: icon_file
                    .as_ref()
                    .map(|path| path.to_string_lossy().into_owned()),
                categories: inspected.categories.clone(),
                terminal: inspected.terminal,
                extra: vec![("X-DropInstall-Id".into(), id)],
                ..Default::default()
            });
            record.launcher_sha256 = Some(digest(text.as_bytes()));
            Some(text)
        } else {
            None
        };
        for path in [&artifact, &record.installed_path, &incoming_copy(&record)]
            .into_iter()
            .chain(icon_file.as_ref())
            .chain(record.desktop_file.as_ref())
        {
            files::require_absent(path)?;
        }
        self.write_install_intent(&record)?;
        let publish = || -> Result<(), RegistryError> {
            self.store_blob(&record, prepared)?;
            if let (Some(path), Some(icon)) = (&icon_file, icon) {
                files::write_atomic(path, &icon.bytes, true)?;
            }
            // Activate the executable before publishing the desktop entry.
            fs::hard_link(&artifact, &record.installed_path).at(&record.installed_path)?;
            sync_dir(&dir)?;
            if let (Some(path), Some(text)) = (&record.desktop_file, &launcher_text) {
                files::write_atomic(path, text.as_bytes(), true)?;
            }
            Ok(())
        };
        if let Err(error) = publish() {
            if let Err(cleanup) = self.finish_remove(&record, true) {
                tracing::warn!("AppImage import cleanup pending: {cleanup}");
            }
            return Err(error);
        }
        self.write(&record, None, false)?;
        Ok(record)
    }

    fn store_blob(
        &self,
        record: &AppRecord,
        prepared: &PreparedImport,
    ) -> Result<(), RegistryError> {
        let target = blob(record, &record.current);
        let copy = incoming_copy(record);
        files::write_blob_copy(&prepared.staged, &copy, &prepared.inspected.candidate)?;
        fs::hard_link(&copy, &target).at(&target)?;
        files::remove(&copy)?;
        sync_dir(app_dir(record))
    }

    fn replace(
        &self,
        old: AppRecord,
        prepared: &PreparedImport,
    ) -> Result<AppRecord, RegistryError> {
        require_app_directory(&old)?;
        files::check_version(&old.installed_path, &old.current)?;
        let incoming = version(&prepared.inspected.candidate);
        if incoming.sha256 == old.current.sha256 {
            return Ok(old);
        }
        let mut next = old.clone();
        next.current = incoming;
        next.previous = Some(old.current.clone());
        let staged = old
            .previous
            .as_ref()
            .is_none_or(|v| v.sha256 != next.current.sha256)
            .then_some(prepared);
        self.activate(&old, &next, staged)?;
        Ok(next)
    }

    fn restore(&self, old: &AppRecord) -> Result<AppRecord, RegistryError> {
        let previous = old
            .previous
            .clone()
            .ok_or_else(|| RegistryError::NoPreviousVersion(old.id.clone()))?;
        let mut next = old.clone();
        next.current = previous;
        next.previous = None;
        self.activate(old, &next, None)?;
        Ok(next)
    }

    fn activate(
        &self,
        old: &AppRecord,
        next: &AppRecord,
        staged: Option<&PreparedImport>,
    ) -> Result<(), RegistryError> {
        let dir = app_dir(old);
        require_app_directory(old)?;
        let target = blob(next, &next.current);
        if staged.is_some() {
            files::require_absent(&target)?;
        } else {
            files::check_version(&target, &next.current)?;
        }
        if !files::same_inode(&old.installed_path, &blob(old, &old.current))? {
            return Err(RegistryError::Integrity(old.installed_path.clone()));
        }
        let link = activation_link(old);
        files::require_absent(&link)?;
        files::require_absent(&incoming_copy(old))?;
        self.write(old, Some(next), false)?;
        if let Some(prepared) = staged {
            self.store_blob(next, prepared)?;
        }
        fs::hard_link(&target, &link).at(&link)?;
        fs::rename(&link, &old.installed_path).at(&old.installed_path)?;
        // The executable switch must be durable before deleting the old blob
        // or publishing a record that no longer describes it.
        sync_dir(dir)?;
        if let Err(error) = prune(old, next).and_then(|()| self.write(next, None, false)) {
            tracing::warn!("AppImage activated; pending registry finalization: {error}");
        }
        Ok(())
    }

    fn remove(&self, record: &AppRecord) -> Result<(), RegistryError> {
        // Preflight before marking removal, especially for offline storage.
        require_app_directory(record)?;
        if let Some(launcher) = &record.desktop_file {
            files::directory(launcher.parent().expect("launcher parent"), false, false)?;
        }
        self.write(record, None, true)?;
        self.finish_remove(record, false)
    }

    fn finish_remove(&self, record: &AppRecord, installing: bool) -> Result<(), RegistryError> {
        let dir = app_dir(record);
        require_app_directory(record)?;
        if let (Some(launcher), Some(hash)) = (&record.desktop_file, &record.launcher_sha256) {
            let parent = launcher.parent().expect("launcher parent");
            if files::directory(parent, false, false)? {
                files::remove_if_digest(launcher, STATE_CAP as u64, hash)?;
                sync_dir(parent)?;
            }
        }
        let current = blob(record, &record.current);
        if files::same_owned_inode(&record.installed_path, &current)?
            || files::matches_version(&record.installed_path, &record.current)?
        {
            files::remove(&record.installed_path)?;
        }
        // Keep the hard-link identity available until the executable's
        // removal is durable, including if a prior attempt failed to sync.
        sync_dir(dir)?;
        if installing {
            files::remove_owned(&incoming_copy(record))?;
        }
        if !installing || files::matches_version(&current, &record.current)? {
            files::remove_owned(&current)?;
        }
        if let Some(previous) = &record.previous {
            files::remove_owned(&blob(record, previous))?;
        }
        if let (Some(icon), Some(hash)) = (icon_path(record), &record.icon_sha256) {
            files::remove_if_digest(&icon, crate::package::appimage::MAX_ICON_BYTES, hash)?;
        }
        sync_dir(dir)?;
        files::remove(&self.record_path(&record.id))?;
        sync_dir(&self.root)?;
        // Only remove an empty directory. Portable config/data belongs to
        // the user, even when it's located beside DropInstall's executable.
        let _ = fs::remove_dir(dir);
        Ok(())
    }
}

fn match_identity(
    records: &[AppRecord],
    image: &metadata::Inspected,
) -> Result<Option<AppRecord>, RegistryError> {
    let mut exact = records.iter().filter(|record| {
        image
            .candidate
            .desktop_id
            .as_ref()
            .is_some_and(|id| record.desktop_id.as_ref() == Some(id))
            || image.candidate.sha256 == record.current.sha256
                && image.name_key.is_none()
                && image.candidate.desktop_id.is_none()
    });
    if let Some(found) = exact.next() {
        if exact.next().is_some() {
            return Err(RegistryError::AmbiguousIdentity(
                image.candidate.name.clone(),
            ));
        }
        return Ok(Some(found.clone()));
    }
    let Some(key) = image.name_key.as_ref() else {
        return Ok(None);
    };
    let mut same_name = records
        .iter()
        .filter(|record| record.name_key.as_ref() == Some(key));
    let Some(found) = same_name.next() else {
        return Ok(None);
    };
    // Two different reliable IDs may legitimately have the same name.
    // Never guess when one side has a reliable ID and the other doesn't.
    if image.candidate.desktop_id.is_some() {
        if found.desktop_id.is_some() && same_name.all(|r| r.desktop_id.is_some()) {
            return Ok(None);
        }
    } else if found.desktop_id.is_none() && same_name.next().is_none() {
        return Ok(Some(found.clone()));
    }
    Err(RegistryError::AmbiguousIdentity(
        image.candidate.name.clone(),
    ))
}

fn version(candidate: &Candidate) -> AppVersion {
    AppVersion {
        version: candidate.version.clone(),
        sha256: candidate.sha256.clone(),
        size: candidate.size,
        source_path: candidate.source_path.clone(),
        installed_at: time::now_unix(),
    }
}

fn app_dir(record: &AppRecord) -> &Path {
    record
        .installed_path
        .parent()
        .expect("validated executable path")
}

fn icon_path(record: &AppRecord) -> Option<PathBuf> {
    record
        .icon_extension
        .as_ref()
        .map(|ext| app_dir(record).join(format!("icon.{ext}")))
}

fn blob(record: &AppRecord, version: &AppVersion) -> PathBuf {
    app_dir(record).join(format!(".version-{}", version.sha256))
}

// These private names are preflighted before publishing an intent and
// recovered with it, so even an interrupted multi-gigabyte copy is removed.
fn incoming_copy(record: &AppRecord) -> PathBuf {
    app_dir(record).join(".incoming")
}

fn activation_link(record: &AppRecord) -> PathBuf {
    app_dir(record).join(".activation")
}

fn require_app_directory(record: &AppRecord) -> Result<(), RegistryError> {
    files::require_directory(&record.storage_root)?;
    files::require_directory(app_dir(record))
}

fn prune(old: &AppRecord, next: &AppRecord) -> Result<(), RegistryError> {
    for version in std::iter::once(&old.current).chain(old.previous.as_ref()) {
        if version.sha256 != next.current.sha256
            && next
                .previous
                .as_ref()
                .is_none_or(|v| v.sha256 != version.sha256)
        {
            files::remove_owned(&blob(old, version))?;
        }
    }
    sync_dir(app_dir(old))
}
