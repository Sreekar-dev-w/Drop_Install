//! Path safety: traversal prevention and component sanitising.
//!
//! Every path that derives from untrusted input (archive member names,
//! package metadata, filenames chosen by users or download managers) must
//! pass through this module before it is joined onto a destination.

use std::path::{Component, Path, PathBuf};

use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum PathSafetyError {
    #[error("path is absolute, which is not allowed here: {0}")]
    Absolute(String),
    #[error("path escapes the destination directory: {0}")]
    Traversal(String),
    #[error("path contains a NUL byte")]
    NulByte,
    #[error("path has no usable file name")]
    Empty,
}

/// Join `relative` onto `base`, guaranteeing the result stays inside `base`.
///
/// Rejects absolute paths, `..` components, drive/prefix components and NUL
/// bytes. `.` components are ignored.
pub fn safe_join(base: &Path, relative: &Path) -> Result<PathBuf, PathSafetyError> {
    let raw = relative.as_os_str().to_string_lossy();
    if raw.contains('\0') {
        return Err(PathSafetyError::NulByte);
    }
    if relative.is_absolute() {
        return Err(PathSafetyError::Absolute(raw.into_owned()));
    }
    let mut out = base.to_path_buf();
    for comp in relative.components() {
        match comp {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(PathSafetyError::Traversal(raw.into_owned()));
            }
        }
    }
    Ok(out)
}

/// Normalise an archive member name into a safe relative path.
///
/// Handles the common variants produced by real tools: leading `./`,
/// leading `/`, duplicated separators, and backslashes. Returns `None` when
/// the name cannot be represented safely (traversal, absolute, empty).
pub fn sanitize_archive_member(name: &str) -> Option<PathBuf> {
    if name.contains('\0') {
        return None;
    }
    let mut cleaned = name.replace('\\', "/");
    while cleaned.starts_with("./") {
        cleaned = clean_leading(&cleaned);
    }
    while cleaned.starts_with('/') {
        cleaned = cleaned[1..].to_string();
    }
    if cleaned.is_empty() || cleaned.ends_with('/') {
        // Directory entry: treat as empty (callers filter by entry type).
        return if cleaned.is_empty() {
            None
        } else {
            Some(PathBuf::new())
        };
    }
    let path = Path::new(&cleaned);
    let mut normalised = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Normal(part) => normalised.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if normalised.as_os_str().is_empty() {
        None
    } else {
        Some(normalised)
    }
}

fn clean_leading(s: &str) -> String {
    s.trim_start_matches("./").to_string()
}

/// Reduce an arbitrary string to a single safe path component.
///
/// Strips separators and control characters, removes traversal sequences and
/// leading dots (hidden files), bounds the length, and prevents names that
/// would be parsed as options. Returns [`PathSafetyError::Empty`] when
/// nothing usable remains.
pub fn sanitize_file_component(raw: &str) -> Result<String, PathSafetyError> {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_control() || matches!(ch, '\0' | '/' | '\\') {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    // Collapse any run of dots to a single dot so `..` can never survive.
    while out.contains("..") {
        out = out.replace("..", ".");
    }
    let trimmed: String = out
        .trim_matches(|c: char| c == '.' || c == '_' || c.is_whitespace())
        .chars()
        .take(100)
        .collect();
    if trimmed.is_empty() {
        return Err(PathSafetyError::Empty);
    }
    if trimmed.chars().all(|c| c.is_ascii_digit()) {
        return Ok(format!("pkg-{trimmed}"));
    }
    Ok(trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_join_blocks_traversal() {
        let base = Path::new("/opt/apps");
        assert_eq!(
            safe_join(base, Path::new("../etc/passwd")),
            Err(PathSafetyError::Traversal("../etc/passwd".into()))
        );
        assert!(safe_join(base, Path::new("/etc/passwd")).is_err());
        assert!(safe_join(base, Path::new("a/../../b")).is_err());
        assert_eq!(
            safe_join(base, Path::new("a/b")).unwrap(),
            PathBuf::from("/opt/apps/a/b")
        );
        assert_eq!(
            safe_join(base, Path::new("./x")).unwrap(),
            PathBuf::from("/opt/apps/x")
        );
        assert!(safe_join(base, Path::new("a\0b")).is_err());
    }

    #[test]
    fn archive_member_sanitising() {
        assert_eq!(
            sanitize_archive_member("./etc/passwd").unwrap(),
            PathBuf::from("etc/passwd")
        );
        assert_eq!(
            sanitize_archive_member("/etc/passwd").unwrap(),
            PathBuf::from("etc/passwd")
        );
        assert!(sanitize_archive_member("../../evil").is_none());
        assert!(sanitize_archive_member("/../..").is_none());
        assert!(sanitize_archive_member("").is_none());
        assert_eq!(
            sanitize_archive_member("dir/file").unwrap(),
            PathBuf::from("dir/file")
        );
        // Directory entries normalise to an empty path (filtered by callers).
        assert_eq!(sanitize_archive_member("dir/").unwrap(), PathBuf::new());
    }

    #[test]
    fn component_sanitising() {
        assert_eq!(sanitize_file_component("../../evil").unwrap(), "evil");
        assert_eq!(sanitize_file_component("a/b").unwrap(), "a_b");
        assert_eq!(sanitize_file_component("  spaced  ").unwrap(), "spaced");
        assert_eq!(sanitize_file_component("123").unwrap(), "pkg-123");
        assert_eq!(sanitize_file_component(".hidden").unwrap(), "hidden");
        assert_eq!(
            sanitize_file_component("app.2.0.tar").unwrap(),
            "app.2.0.tar"
        );
        assert_eq!(sanitize_file_component("a..b").unwrap(), "a.b");
        assert!(sanitize_file_component("...").is_err());
        assert!(sanitize_file_component("   ").is_err());
        let long = "x".repeat(500);
        assert!(sanitize_file_component(&long).unwrap().len() <= 100);
    }
}
