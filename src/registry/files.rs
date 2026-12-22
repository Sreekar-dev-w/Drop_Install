use std::fs::{self, DirBuilder, File, Metadata, OpenOptions, Permissions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use crate::config::AppPaths;
use crate::security::validation::limits::MAX_PACKAGE_BYTES;

use super::{AppVersion, Candidate, RegistryError};

pub(super) trait IoAt<T> {
    fn at(self, path: &Path) -> Result<T, RegistryError>;
}

impl<T> IoAt<T> for io::Result<T> {
    fn at(self, path: &Path) -> Result<T, RegistryError> {
        self.map_err(|source| RegistryError::Io {
            path: path.into(),
            source,
        })
    }
}

pub(super) fn registry_root(paths: &AppPaths) -> Result<PathBuf, RegistryError> {
    let root = paths.dropinstall_data_dir().join("registry");
    directory(&root, true, true)?;
    Ok(root)
}

fn uid() -> u32 {
    // SAFETY: geteuid takes no arguments and has no memory preconditions.
    unsafe { libc::geteuid() }
}

pub(super) fn absolute_clean(path: &Path) -> bool {
    path.is_absolute()
        && path
            .components()
            .all(|part| matches!(part, Component::RootDir | Component::Normal(_)))
        && path.to_str().is_some()
}

/// Check every component before descending. Reject symlinks and directories
/// where another user could replace the next component; sticky directories
/// such as /tmp are safe since every child is owned by this user or root.
/// Private endpoints additionally must be owned by us with mode 0700.
pub(super) fn directory(path: &Path, create: bool, private: bool) -> Result<bool, RegistryError> {
    if !absolute_clean(path) {
        return Err(RegistryError::UnsafePath(path.into()));
    }
    let mut current = PathBuf::new();
    let mut components = path.components().peekable();
    while let Some(part) = components.next() {
        current.push(part);
        let entry = match fs::symlink_metadata(&current) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound && create => {
                match DirBuilder::new().mode(0o700).create(&current) {
                    Ok(()) => {
                        let durable = || {
                            fs::set_permissions(&current, Permissions::from_mode(0o700))
                                .at(&current)?;
                            sync_dir(&current)?;
                            if let Some(parent) = current.parent() {
                                sync_dir(parent)?;
                            }
                            Ok::<_, RegistryError>(())
                        };
                        if let Err(error) = durable() {
                            let _ = fs::remove_dir(&current);
                            return Err(error);
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
                    Err(source) => {
                        return Err(RegistryError::Io {
                            path: current,
                            source,
                        });
                    }
                }
                fs::symlink_metadata(&current).at(&current)?
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(source) => {
                return Err(RegistryError::Io {
                    path: current,
                    source,
                });
            }
        };
        let mode = entry.mode();
        let who = entry.uid();
        if !entry.is_dir()
            || (who != 0 && who != uid())
            || (mode & 0o022 != 0 && mode & libc::S_ISVTX == 0)
            || (private && components.peek().is_none() && (who != uid() || mode & 0o7777 != 0o700))
        {
            return Err(RegistryError::UnsafePath(current));
        }
    }
    Ok(true)
}

pub(super) fn require_directory(path: &Path) -> Result<(), RegistryError> {
    if !directory(path, false, true)? {
        return Err(RegistryError::UnsafePath(path.into()));
    }
    Ok(())
}

pub(super) fn lock(path: &Path) -> Result<File, RegistryError> {
    let file = match OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(file) => {
            file.set_permissions(Permissions::from_mode(0o600))
                .at(path)?;
            file
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let pinned = pin(path).at(path)?;
            check_private(&pinned.metadata().at(path)?, path, 0o600)?;
            OpenOptions::new()
                .read(true)
                .write(true)
                .open(fd_path(&pinned))
                .at(path)?
        }
        Err(error) => return Err(error).at(path),
    };
    loop {
        // SAFETY: an open fd, owned by `file`, is valid while calling flock.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
            return Ok(file);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(RegistryError::Io {
                path: path.into(),
                source: error,
            });
        }
    }
}

fn private_file(meta: &Metadata, mode: Option<u32>) -> bool {
    meta.is_file() && meta.uid() == uid() && mode.is_none_or(|mode| meta.mode() & 0o7777 == mode)
}

fn check_private(meta: &Metadata, path: &Path, mode: u32) -> Result<(), RegistryError> {
    if !private_file(meta, Some(mode)) {
        return Err(RegistryError::UnsafePath(path.into()));
    }
    Ok(())
}

fn pin(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
        .open(path)
}

pub(super) fn fd_path(file: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

fn checked_read(path: &Path, mode: u32, strict: bool) -> Result<Option<File>, RegistryError> {
    let pinned = match pin(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).at(path),
    };
    if !private_file(&pinned.metadata().at(path)?, Some(mode)) {
        return if strict {
            Err(RegistryError::UnsafePath(path.into()))
        } else {
            Ok(None)
        };
    }
    File::open(fd_path(&pinned)).map(Some).at(path)
}

pub(super) fn open_optional(path: &Path, mode: u32) -> Result<Option<File>, RegistryError> {
    checked_read(path, mode, true)
}

pub(super) fn require_absent(path: &Path) -> Result<(), RegistryError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Err(RegistryError::UnsafePath(path.into())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).at(path),
    }
}

fn owned_file(path: &Path) -> Result<Option<Metadata>, RegistryError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if private_file(&meta, None) => Ok(Some(meta)),
        Ok(_) => Ok(None),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).at(path),
    }
}

pub(super) fn remove_owned(path: &Path) -> Result<(), RegistryError> {
    if owned_file(path)?.is_some() {
        remove(path)?;
    }
    Ok(())
}

pub(super) fn remove_if_digest(path: &Path, cap: u64, expected: &str) -> Result<(), RegistryError> {
    if let Some(file) = checked_read(path, 0o600, false)? {
        let (size, hash) = stream(file.take(cap + 1), io::sink()).at(path)?;
        if size <= cap && hash == expected {
            remove(path)?;
        }
    }
    Ok(())
}

fn stream(mut input: impl Read, mut output: impl Write) -> io::Result<(u64, String)> {
    let mut hash = Sha256::new();
    let mut buf = [0_u8; 64 * 1024];
    let mut size = 0;
    loop {
        let count = match input.read(&mut buf) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        size += count as u64;
        if size > MAX_PACKAGE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "AppImage exceeds size limit",
            ));
        }
        hash.update(&buf[..count]);
        output.write_all(&buf[..count])?;
    }
    Ok((size, format!("{:x}", hash.finalize())))
}

pub(super) fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(super) fn stage(
    source: &Path,
    staged: &mut File,
) -> Result<(PathBuf, u64, String), RegistryError> {
    let source = fs::canonicalize(source).at(source)?;
    staged
        .set_permissions(Permissions::from_mode(0o600))
        .at(&source)?;
    if source.to_str().is_none() {
        return Err(RegistryError::UnsafePath(source));
    }
    // Inspect a pinned inode before opening it for reading: even a leaf
    // swapped for a FIFO or device between canonicalize and open is inert.
    let pinned = pin(&source).at(&source)?;
    let info = pinned.metadata().at(&source)?;
    if !info.is_file() || info.len() == 0 || info.len() > MAX_PACKAGE_BYTES {
        return Err(RegistryError::Invalid(
            "AppImage source must be a non-empty regular file within the size limit".into(),
        ));
    }
    let input = File::open(fd_path(&pinned)).at(&source)?;
    let (size, sha256) = stream(input, staged).at(&source)?;
    if size == 0 {
        return Err(RegistryError::Invalid(
            "AppImage staging copy is empty".into(),
        ));
    }
    Ok((source, size, sha256))
}

pub(super) fn write_blob_copy(
    staged: &File,
    target: &Path,
    candidate: &Candidate,
) -> Result<(), RegistryError> {
    let input = File::open(fd_path(staged)).at(&candidate.source_path)?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(target)
        .at(target)?;
    check_stream(
        input,
        &mut output,
        target,
        candidate.size,
        &candidate.sha256,
    )?;
    output
        .set_permissions(Permissions::from_mode(0o700))
        .at(target)?;
    output.sync_all().at(target)
}

fn check_stream(
    input: impl Read,
    output: impl Write,
    path: &Path,
    size: u64,
    digest: &str,
) -> Result<(), RegistryError> {
    let (actual_size, actual_hash) = stream(input.take(size.saturating_add(1)), output).at(path)?;
    if actual_size != size || actual_hash != digest {
        return Err(RegistryError::Integrity(path.into()));
    }
    Ok(())
}

pub(super) fn check_version(path: &Path, version: &AppVersion) -> Result<(), RegistryError> {
    let file = open_optional(path, 0o700)?.ok_or_else(|| RegistryError::Integrity(path.into()))?;
    check_stream(file, io::sink(), path, version.size, &version.sha256)
}

#[cfg(test)]
thread_local! {
    static FAIL_SYNC_AT: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(super) fn fail_next_sync_at(path: &Path) {
    FAIL_SYNC_AT.with(|failure| *failure.borrow_mut() = Some(path.into()));
}

pub(super) fn sync_dir(path: &Path) -> Result<(), RegistryError> {
    #[cfg(test)]
    if FAIL_SYNC_AT.with(|failure| {
        let mut failure = failure.borrow_mut();
        if failure.as_deref() == Some(path) {
            failure.take();
            true
        } else {
            false
        }
    }) {
        return Err(io::Error::from_raw_os_error(libc::EIO)).at(path);
    }
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
        .and_then(|dir| dir.sync_all())
        .at(path)
}

pub(super) fn write_atomic(
    path: &Path,
    bytes: &[u8],
    no_clobber: bool,
) -> Result<(), RegistryError> {
    let parent = path.parent().expect("managed file parent");
    let mut file = NamedTempFile::new_in(parent).at(parent)?;
    file.as_file()
        .set_permissions(Permissions::from_mode(0o600))
        .at(path)?;
    file.write_all(bytes).at(path)?;
    file.as_file().sync_all().at(path)?;
    if no_clobber {
        file.persist_noclobber(path).map_err(|e| e.error).at(path)?;
    } else {
        file.persist(path).map_err(|e| e.error).at(path)?;
    }
    sync_dir(parent)
}

pub(super) fn same_owned_inode(a: &Path, b: &Path) -> Result<bool, RegistryError> {
    let (Some(a), Some(b)) = (owned_file(a)?, owned_file(b)?) else {
        return Ok(false);
    };
    Ok(a.dev() == b.dev() && a.ino() == b.ino())
}

pub(super) fn matches_version(path: &Path, version: &AppVersion) -> Result<bool, RegistryError> {
    let Some(file) = checked_read(path, 0o700, false)? else {
        return Ok(false);
    };
    if file.metadata().at(path)?.len() != version.size {
        return Ok(false);
    }
    match check_stream(file, io::sink(), path, version.size, &version.sha256) {
        Ok(()) => Ok(true),
        Err(RegistryError::Integrity(_)) => Ok(false),
        Err(error) => Err(error),
    }
}

pub(super) fn remove(path: &Path) -> Result<(), RegistryError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(RegistryError::Io {
            path: path.into(),
            source,
        }),
    }
}

pub(super) fn same_inode(a: &Path, b: &Path) -> Result<bool, RegistryError> {
    let (Some(a_file), Some(b_file)) = (open_optional(a, 0o700)?, open_optional(b, 0o700)?) else {
        return Ok(false);
    };
    let a = a_file.metadata().at(a)?;
    let b = b_file.metadata().at(b)?;
    Ok(a.dev() == b.dev() && a.ino() == b.ino())
}
