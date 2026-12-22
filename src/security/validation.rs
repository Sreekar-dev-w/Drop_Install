//! Validation of untrusted package files before any processing.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use thiserror::Error;

/// Hard limits applied while inspecting untrusted input.
pub mod limits {
    /// Maximum bytes read from any single archive member (control files,
    /// `.PKGINFO`, `.desktop`, icons …).
    pub const MAX_MEMBER_BYTES: u64 = 4 * 1024 * 1024;
    /// Maximum number of archive entries scanned during inspection.
    pub const MAX_SCAN_ENTRIES: usize = 4096;
    /// Maximum bytes decompressed while sniffing an archive.
    pub const MAX_SNIFF_BYTES: u64 = 16 * 1024 * 1024;
    /// Files larger than this are rejected outright as unreasonable input.
    pub const MAX_PACKAGE_BYTES: u64 = 16 * 1024 * 1024 * 1024;
    /// Window scanned for an embedded squashfs superblock.
    pub const SQUASHFS_PROBE_WINDOW: u64 = 8 * 1024 * 1024;
}

#[derive(Debug, Error)]
pub enum ValidationError {
    #[error("file not found: {0}")]
    NotFound(PathBuf),
    #[error("not a regular file: {0}")]
    NotRegularFile(PathBuf),
    #[error("cannot read {path}: {source}")]
    Unreadable {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("file is empty: {0}")]
    Empty(PathBuf),
    #[error("file is unreasonably large ({size} bytes): {path}")]
    TooLarge { path: PathBuf, size: u64 },
}

/// A package file that passed structural pre-validation.
#[derive(Debug, Clone)]
pub struct ValidatedFile {
    /// Fully resolved path (symlinks followed).
    pub path: PathBuf,
    /// File size in bytes.
    pub size: u64,
}

impl ValidatedFile {
    /// The file name, lossily converted for display.
    pub fn file_name(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.display().to_string())
    }
}

/// Validate that `path` points at a readable, non-empty regular file.
///
/// The path is canonicalised first, so symlinks are resolved and the checks
/// apply to the final target. Callers should re-validate immediately before
/// performing an installation (the file may have changed since inspection).
pub fn validate_package_file(path: &Path) -> Result<ValidatedFile, ValidationError> {
    let resolved = fs::canonicalize(path).map_err(|source| {
        if source.kind() == io::ErrorKind::NotFound {
            ValidationError::NotFound(path.to_path_buf())
        } else {
            ValidationError::Unreadable {
                path: path.to_path_buf(),
                source,
            }
        }
    })?;
    let meta = fs::metadata(&resolved).map_err(|source| ValidationError::Unreadable {
        path: resolved.clone(),
        source,
    })?;
    if !meta.is_file() {
        return Err(ValidationError::NotRegularFile(resolved));
    }
    if meta.len() == 0 {
        return Err(ValidationError::Empty(resolved));
    }
    if meta.len() > limits::MAX_PACKAGE_BYTES {
        return Err(ValidationError::TooLarge {
            path: resolved,
            size: meta.len(),
        });
    }
    // Verify the file can actually be opened for reading.
    File::open(&resolved).map_err(|source| ValidationError::Unreadable {
        path: resolved.clone(),
        source,
    })?;
    Ok(ValidatedFile {
        path: resolved,
        size: meta.len(),
    })
}

/// Read up to `max` leading bytes of a file (used for magic detection).
pub fn read_prefix(path: &Path, max: usize) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let mut buf = vec![0u8; max];
    let mut read = 0;
    while read < max {
        let n = file.read(&mut buf[read..])?;
        if n == 0 {
            break;
        }
        read += n;
    }
    buf.truncate(read);
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::tempdir;

    #[test]
    fn validates_regular_nonempty_file() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("pkg.deb");
        let mut f = File::create(&file).unwrap();
        f.write_all(b"!<arch>\n").unwrap();
        let v = validate_package_file(&file).unwrap();
        assert_eq!(v.size, 8);
        assert!(v.path.is_absolute());
        assert_eq!(v.file_name(), "pkg.deb");
    }

    #[test]
    fn rejects_missing_empty_and_directories() {
        let dir = tempdir().unwrap();
        assert!(matches!(
            validate_package_file(&dir.path().join("nope")),
            Err(ValidationError::NotFound(_))
        ));
        let empty = dir.path().join("empty");
        File::create(&empty).unwrap();
        assert!(matches!(
            validate_package_file(&empty),
            Err(ValidationError::Empty(_))
        ));
        assert!(matches!(
            validate_package_file(dir.path()),
            Err(ValidationError::NotRegularFile(_))
        ));
    }

    #[test]
    fn resolves_symlink_to_target() {
        let dir = tempdir().unwrap();
        let real = dir.path().join("real.deb");
        fs::write(&real, b"!<arch>\n").unwrap();
        let link = dir.path().join("link.deb");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let v = validate_package_file(&link).unwrap();
        assert_eq!(v.path, fs::canonicalize(&real).unwrap());
    }

    #[test]
    fn rejects_symlink_to_missing_target() {
        let dir = tempdir().unwrap();
        let link = dir.path().join("dangling");
        std::os::unix::fs::symlink(dir.path().join("missing"), &link).unwrap();
        assert!(validate_package_file(&link).is_err());
    }

    #[test]
    fn read_prefix_handles_short_files() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("short");
        fs::write(&file, b"abc").unwrap();
        assert_eq!(read_prefix(&file, 16).unwrap(), b"abc");
        assert!(read_prefix(&dir.path().join("missing"), 4).is_err());
    }
}
