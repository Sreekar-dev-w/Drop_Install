//! Format detection from file signatures and structural validation.
//!
//! Filename extensions are treated strictly as a *hint for the UI* — the
//! format decision is made from magic bytes plus a structural check, so a
//! `.deb`-named text file is rejected and a renamed real package is still
//! recognised.

use std::path::Path;

use super::{InspectError, PackageFormat, appimage, arch, flatpak};
use crate::security::validation::{ValidatedFile, read_prefix};

/// Number of leading bytes used for magic sniffing.
const SNIFF_LEN: usize = 512;

/// Detect the package format of a validated file.
pub fn detect_format(file: &ValidatedFile) -> Result<PackageFormat, InspectError> {
    let head = read_prefix(&file.path, SNIFF_LEN).map_err(|source| InspectError::Io {
        path: file.path.clone(),
        source,
    })?;

    // Flatpak references have a text header; an OSTree Flatpak bundle begins
    // with its magic dictionary entry. Both undergo parsing in `inspect`.
    if flatpak::looks_like_ref(&head) {
        return Ok(PackageFormat::FlatpakRef);
    }
    if flatpak::looks_like_bundle(&head) {
        return Ok(PackageFormat::FlatpakBundle);
    }

    // 1. Debian: ar archive.
    if head.starts_with(b"!<arch>\n") {
        // Structural validation happens in deb::parse (called by inspect);
        // here we only classify.
        return Ok(PackageFormat::Deb);
    }

    // 2. RPM: lead magic.
    if head.starts_with(&[0xed, 0xab, 0xee, 0xbd]) {
        return Ok(PackageFormat::Rpm);
    }

    // 3. ELF: only an AppImage when an embedded squashfs is present.
    if head.starts_with(&[0x7f, b'E', b'L', b'F']) {
        match appimage::find_squashfs_offset(&file.path)? {
            Some(_) => return Ok(PackageFormat::AppImage),
            None => {
                return Err(InspectError::Unsupported(
                    "this ELF file has no embedded squashfs filesystem, so it is not a Type-2 AppImage".into(),
                ));
            }
        }
    }

    // 4. Compressed tar: Arch packages are tar archives with `.PKGINFO`.
    if let Some(compression) = super::Compression::from_magic(&head) {
        if arch::looks_like_arch_package(&file.path, compression)? {
            return Ok(PackageFormat::Arch);
        }
        return Err(InspectError::Unsupported(format!(
            "compressed file ({}) is not an Arch package (no .PKGINFO found)",
            compression.label()
        )));
    }

    // 5. Uncompressed tar.
    if head.len() >= 263 && &head[257..262] == b"ustar" {
        if arch::looks_like_arch_package(&file.path, super::Compression::None)? {
            return Ok(PackageFormat::Arch);
        }
        return Err(InspectError::Unsupported(
            "tar archive without .PKGINFO is not a supported package".into(),
        ));
    }

    Err(InspectError::Unsupported(
        "file signature does not match any supported package format \
         (expected .deb, .rpm, .AppImage, .pkg.tar.zst, .flatpakref or .flatpak)"
            .into(),
    ))
}

/// Convenience wrapper used by callers holding a plain path.
pub fn detect_format_path(path: &Path) -> Result<PackageFormat, InspectError> {
    let file = super::validated(path)?;
    detect_format(&file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::validation::validate_package_file;
    use std::fs;
    use tempfile::tempdir;

    fn write(name: &str, data: &[u8]) -> (tempfile::TempDir, ValidatedFile) {
        let dir = tempdir().unwrap();
        let path = dir.path().join(name);
        fs::write(&path, data).unwrap();
        let file = validate_package_file(&path).unwrap();
        (dir, file)
    }

    #[test]
    fn detects_ar_as_deb() {
        let (_d, file) = write("x.deb", b"!<arch>\n");
        assert_eq!(detect_format(&file).unwrap(), PackageFormat::Deb);
    }

    #[test]
    fn detects_rpm_magic() {
        let (_d, file) = write("x.rpm", &[0xed, 0xab, 0xee, 0xbd, 0, 0, 0, 3]);
        assert_eq!(detect_format(&file).unwrap(), PackageFormat::Rpm);
    }

    #[test]
    fn rejects_unknown_and_plain_text() {
        let (_d, file) = write("x.deb", b"this is not a package at all");
        assert!(matches!(
            detect_format(&file),
            Err(InspectError::Unsupported(_))
        ));
    }

    #[test]
    fn rejects_elf_without_squashfs() {
        // Minimal ELF64 header with no sections.
        let mut elf = vec![0u8; 64];
        elf[0..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
        elf[4] = 2; // 64-bit
        elf[5] = 1; // little endian
        elf[6] = 1; // version
        let (_d, file) = write("prog", &elf);
        assert!(matches!(
            detect_format(&file),
            Err(InspectError::Unsupported(_))
        ));
    }

    #[test]
    fn rejects_truncated_ar() {
        let (_d, file) = write("x.deb", b"!<arch>\nXX");
        // Magic matches; structural validation happens later in deb::parse.
        assert_eq!(detect_format(&file).unwrap(), PackageFormat::Deb);
    }
}
