//! User-local icon installation into the hicolor icon theme.
//!
//! Icons are written under `~/.local/share/icons/hicolor/…` — no root, no
//! system directories, and every path DropInstall creates is recorded so it
//! can be removed again.

use std::fs;
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::config::AppPaths;
use crate::package::appimage::IconKind;
use crate::security::path_safety::{PathSafetyError, safe_join, sanitize_file_component};
use crate::utils::filesystem::{FsError, atomic_write};

#[derive(Debug, Error)]
pub enum IconError {
    #[error(transparent)]
    Fs(#[from] FsError),
    #[error(transparent)]
    Path(#[from] PathSafetyError),
    #[error("icon is empty")]
    Empty,
}

/// Standard hicolor sizes, ascending.
const STANDARD_SIZES: [u32; 10] = [16, 22, 24, 32, 48, 64, 96, 128, 256, 512];

/// Pick the hicolor directory for an icon of the given pixel size.
///
/// PNGs go into the closest standard size ≤ their actual size (or `128`
/// when unknown); SVGs go into `scalable`.
pub fn hicolor_dir(kind: IconKind, size: Option<u32>) -> PathBuf {
    if matches!(kind, IconKind::Svg) {
        return PathBuf::from("scalable").join("apps");
    }
    let chosen = match size {
        Some(px) => STANDARD_SIZES
            .iter()
            .copied()
            .rfind(|s| *s <= px)
            .unwrap_or(16),
        None => 128,
    };
    PathBuf::from(format!("{chosen}x{chosen}")).join("apps")
}

/// Install `bytes` as the icon named `icon_id` in the user's hicolor tree.
///
/// Returns every path written (so uninstall can remove them).
pub fn install_icon(
    paths: &AppPaths,
    icon_id: &str,
    bytes: &[u8],
    kind: IconKind,
    size: Option<u32>,
) -> Result<Vec<PathBuf>, IconError> {
    if bytes.is_empty() {
        return Err(IconError::Empty);
    }
    // The id becomes a file name: it must survive sanitising even though
    // callers normally pass an already-slugified integration id.
    let icon_id = sanitize_file_component(icon_id)?;
    let dir = safe_join(&paths.icons_dir(), &hicolor_dir(kind, size))?;
    fs::create_dir_all(&dir).map_err(|source| {
        IconError::Fs(FsError::Io {
            path: dir.clone(),
            source,
        })
    })?;
    let file = safe_join(&dir, Path::new(&format!("{icon_id}.{}", kind.extension())))?;
    atomic_write(&file, bytes)?;
    Ok(vec![file])
}

/// Remove every hicolor entry DropInstall may have created for `icon_id`,
/// across all standard sizes. Missing files are not an error.
pub fn remove_icon(paths: &AppPaths, icon_id: &str) -> Vec<PathBuf> {
    // A hostile id can never name a file outside the icon theme: it is
    // sanitised first and every join is containment-checked.
    let Ok(icon_id) = sanitize_file_component(icon_id) else {
        return Vec::new();
    };
    let mut removed = Vec::new();
    let mut dirs: Vec<PathBuf> = vec![PathBuf::from("scalable").join("apps")];
    for s in STANDARD_SIZES {
        dirs.push(PathBuf::from(format!("{s}x{s}")).join("apps"));
    }
    for dir in dirs {
        let Ok(base) = safe_join(&paths.icons_dir(), &dir) else {
            continue;
        };
        for ext in ["png", "svg", "svgz", "xpm", "bin"] {
            let Ok(file) = safe_join(&base, Path::new(&format!("{icon_id}.{ext}"))) else {
                continue;
            };
            if file.exists() && fs::remove_file(&file).is_ok() {
                removed.push(file);
            }
        }
    }
    removed
}

/// Best-effort icon cache refresh for the user's hicolor theme.
/// Returns `true` when the cache was refreshed (or nothing to do).
pub fn refresh_icon_cache(paths: &AppPaths) -> bool {
    let Some(tool) = crate::utils::process::which("gtk-update-icon-cache") else {
        return false;
    };
    let spec = crate::utils::process::CommandSpec::new(
        tool,
        [
            "-f".to_string(),
            "-t".to_string(),
            paths.icons_dir().to_string_lossy().into_owned(),
        ],
    );
    crate::utils::process::run_capture(&spec).is_ok()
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
    fn hicolor_dir_rounds_down_to_standard_size() {
        assert_eq!(
            hicolor_dir(IconKind::Png, Some(128)),
            PathBuf::from("128x128/apps")
        );
        assert_eq!(
            hicolor_dir(IconKind::Png, Some(200)),
            PathBuf::from("128x128/apps")
        );
        assert_eq!(
            hicolor_dir(IconKind::Png, Some(512)),
            PathBuf::from("512x512/apps")
        );
        assert_eq!(
            hicolor_dir(IconKind::Png, None),
            PathBuf::from("128x128/apps")
        );
        assert_eq!(
            hicolor_dir(IconKind::Svg, Some(64)),
            PathBuf::from("scalable/apps")
        );
    }

    #[test]
    fn install_then_remove_round_trip() {
        let dir = tempdir().unwrap();
        let paths = paths_in(dir.path());
        let png = [0x89, b'P', b'N', b'G', 1, 2, 3];
        let written = install_icon(&paths, "di-test", &png, IconKind::Png, Some(64)).unwrap();
        assert_eq!(written.len(), 1);
        assert!(written[0].exists());
        assert!(written[0].to_string_lossy().contains("64x64"));
        assert_eq!(std::fs::read(&written[0]).unwrap(), png);

        let removed = remove_icon(&paths, "di-test");
        assert_eq!(removed, written);
        assert!(!written[0].exists());
        // Removing again is a no-op, not an error.
        assert!(remove_icon(&paths, "di-test").is_empty());
    }

    #[test]
    fn empty_icon_is_refused() {
        let dir = tempdir().unwrap();
        let paths = paths_in(dir.path());
        let err = install_icon(&paths, "x", &[], IconKind::Png, None).unwrap_err();
        assert!(matches!(err, IconError::Empty));
    }

    #[test]
    fn svg_goes_to_scalable() {
        let dir = tempdir().unwrap();
        let paths = paths_in(dir.path());
        let svg = b"<svg xmlns='http://www.w3.org/2000/svg'/>";
        let written = install_icon(&paths, "di-svg", svg, IconKind::Svg, None).unwrap();
        assert!(written[0].to_string_lossy().contains("scalable"));
        assert!(written[0].to_string_lossy().ends_with("di-svg.svg"));
    }

    #[test]
    fn hostile_icon_id_cannot_escape_the_icon_theme() {
        let dir = tempdir().unwrap();
        let paths = paths_in(dir.path());
        let png = [0x89, b'P', b'N', b'G', 1, 2, 3];

        // Path traversal and absolute ids are neutralised, not obeyed.
        let written = install_icon(&paths, "../../evil", &png, IconKind::Png, Some(64)).unwrap();
        assert!(
            written[0].starts_with(paths.icons_dir()),
            "{:?}",
            written[0]
        );
        assert!(remove_icon(&paths, "../../evil").contains(&written[0]));

        // An id that sanitises to nothing is refused outright.
        let err = install_icon(&paths, "...", &png, IconKind::Png, Some(64)).unwrap_err();
        assert!(matches!(err, IconError::Path(_)), "{err:?}");
    }

    #[test]
    fn install_overwrites_own_icon_cleanly() {
        let dir = tempdir().unwrap();
        let paths = paths_in(dir.path());
        install_icon(&paths, "di-a", b"one", IconKind::Png, Some(32)).unwrap();
        let second = install_icon(&paths, "di-a", b"two", IconKind::Png, Some(32)).unwrap();
        assert_eq!(std::fs::read(&second[0]).unwrap(), b"two");
    }
}
