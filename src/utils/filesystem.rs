//! Filesystem helpers: atomic writes, filename sanitising, size formatting.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use thiserror::Error;

// Path sanitising lives in the security module; re-exported here because
// callers that write files usually need both.
pub use crate::security::path_safety::{safe_join, sanitize_file_component};

#[derive(Debug, Error)]
pub enum FsError {
    #[error("I/O error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("refusing to write to {path}: parent directory does not exist")]
    MissingParent { path: PathBuf },
}

/// Write `data` to `path` atomically: a temporary file in the same directory
/// is written, flushed, then renamed over the destination. A partial write can
/// therefore never be observed by another process.
pub fn atomic_write(path: &Path, data: &[u8]) -> Result<(), FsError> {
    let parent = path.parent().ok_or_else(|| FsError::MissingParent {
        path: path.to_path_buf(),
    })?;
    if !parent.exists() {
        fs::create_dir_all(parent).map_err(|source| FsError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "dropinstall-file".to_string());
    let mut tmp = tempfile_in_parent(parent, &file_name)?;
    tmp.write_all(data).map_err(|source| FsError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    tmp.as_file().sync_all().ok();
    tmp.persist(path).map_err(|e| FsError::Io {
        path: path.to_path_buf(),
        source: e.error,
    })?;
    Ok(())
}

fn tempfile_in_parent(parent: &Path, file_name: &str) -> Result<tempfile::NamedTempFile, FsError> {
    tempfile::NamedTempFile::new_in(parent).map_err(|source| FsError::Io {
        path: parent.join(file_name),
        source,
    })
}

/// Copy `src` to `dst` atomically and mark the result executable (0755).
pub fn copy_executable(src: &Path, dst: &Path) -> Result<(), FsError> {
    let parent = dst.parent().ok_or_else(|| FsError::MissingParent {
        path: dst.to_path_buf(),
    })?;
    fs::create_dir_all(parent).map_err(|source| FsError::Io {
        path: parent.to_path_buf(),
        source,
    })?;
    let tmp = tempfile_in_parent(parent, "dropinstall-copy")?;
    fs::copy(src, tmp.path()).map_err(|source| FsError::Io {
        path: src.to_path_buf(),
        source,
    })?;
    let tmp_path = tmp.path().to_path_buf();
    fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o755)).map_err(|source| {
        FsError::Io {
            path: tmp_path.clone(),
            source,
        }
    })?;
    tmp.persist(dst).map_err(|e| FsError::Io {
        path: dst.to_path_buf(),
        source: e.error,
    })?;
    Ok(())
}

/// Human readable byte size for the UI (binary units).
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Total size of a directory tree (best effort; unreadable entries skipped).
pub fn dir_size(path: &Path) -> u64 {
    let mut total = 0u64;
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            total = total.saturating_add(dir_size(&entry.path()));
        } else {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn re_exported_path_helpers_work() {
        assert_eq!(
            safe_join(Path::new("/opt"), Path::new("a/b")).unwrap(),
            PathBuf::from("/opt/a/b")
        );
        assert!(safe_join(Path::new("/opt"), Path::new("../x")).is_err());
        assert_eq!(sanitize_file_component("a/b").unwrap(), "a_b");
    }

    #[test]
    fn atomic_write_creates_parents_and_replaces() {
        let dir = tempdir().unwrap();
        let target = dir.path().join("nested/file.txt");
        atomic_write(&target, b"one").unwrap();
        atomic_write(&target, b"two").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"two");
        // No leftover temp files.
        let count = fs::read_dir(target.parent().unwrap()).unwrap().count();
        assert_eq!(count, 1);
    }

    #[test]
    fn copy_executable_sets_mode() {
        let dir = tempdir().unwrap();
        let src = dir.path().join("src.bin");
        fs::write(&src, b"#!/bin/true\n").unwrap();
        let dst = dir.path().join("bin/dst.bin");
        copy_executable(&src, &dst).unwrap();
        let mode = fs::metadata(&dst).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
        assert_eq!(fs::read(&dst).unwrap(), b"#!/bin/true\n");
    }

    #[test]
    fn human_size_formats() {
        assert_eq!(human_size(10), "10 B");
        assert_eq!(human_size(2048), "2.0 KiB");
        assert_eq!(human_size(5 * 1024 * 1024), "5.0 MiB");
    }
}
