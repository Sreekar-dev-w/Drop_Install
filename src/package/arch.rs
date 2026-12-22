//! Native Arch Linux package (`.pkg.tar.zst`) inspection.
//!
//! An Arch package is a tar archive (usually zstd-compressed) containing a
//! `.PKGINFO` metadata file. DropInstall reads only `.PKGINFO`; package
//! scripts (`.install`) are never executed, and the pacman database is never
//! touched directly.

use std::path::Path;

use super::{Compression, InspectError, PackageMetadata};

/// Candidate member names for the metadata file.
const PKGINFO_NAMES: &[&str] = &[".PKGINFO", "PKGINFO"];

/// Parsed Arch package metadata.
#[derive(Debug, Clone, Default)]
pub struct ArchPkgInfo {
    pub pkgname: Option<String>,
    pub pkgver: Option<String>,
    pub pkgdesc: Option<String>,
    pub url: Option<String>,
    pub arch: Option<String>,
    pub licenses: Vec<String>,
    /// Installed size in bytes.
    pub size: Option<u64>,
    pub depends: Vec<String>,
    /// Compression used by the archive.
    pub compression: Compression,
}

impl ArchPkgInfo {
    pub fn into_metadata(self) -> PackageMetadata {
        let mut meta = PackageMetadata::empty();
        meta.name = self.pkgname;
        meta.version = self.pkgver;
        meta.architecture = self.arch;
        meta.description = self.pkgdesc;
        meta.homepage = self.url;
        meta.installed_size = self.size;
        meta.payload_compression = Some(self.compression.label().to_string());
        meta.push_extra(
            "License",
            (!self.licenses.is_empty()).then(|| self.licenses.join(", ")),
        );
        meta.push_extra(
            "Depends",
            (!self.depends.is_empty()).then(|| self.depends.join(", ")),
        );
        meta
    }
}

/// Cheap structural probe used by format detection: does the archive
/// contain a `.PKGINFO` member?
///
/// Any I/O or decompression failure is reported as "not an Arch package"
/// so that detection fails safe (the caller surfaces an unsupported-format
/// error rather than crashing on hostile input).
pub fn looks_like_arch_package(
    path: &Path,
    compression: Compression,
) -> Result<bool, InspectError> {
    match probe_pkginfo(path, compression) {
        Ok(found) => Ok(found),
        Err(InspectError::Malformed { .. }) => Ok(false),
        Err(InspectError::Unsupported(_)) => Ok(false),
        Err(other) => Err(other),
    }
}

fn probe_pkginfo(path: &Path, compression: Compression) -> Result<bool, InspectError> {
    let file = super::open_read(path)?;
    let decompressed = super::decompressor(compression, Box::new(file))?;
    let capped = super::capped(
        decompressed,
        crate::security::validation::limits::MAX_SNIFF_BYTES,
    );
    match crate::security::archive::read_tar_member(capped, PKGINFO_NAMES) {
        Ok(found) => Ok(found.is_some()),
        Err(crate::security::archive::ArchiveError::Malformed(_)) => Ok(false),
        Err(crate::security::archive::ArchiveError::TooLarge(_)) => Ok(false),
    }
}

/// Parse an Arch package file.
pub fn parse(path: &Path) -> Result<ArchPkgInfo, InspectError> {
    let head = super::prefix(path, 16)?;
    let compression = Compression::from_magic(&head).unwrap_or(Compression::None);

    let file = super::open_read(path)?;
    let decompressed = super::decompressor(compression, Box::new(file))?;
    let capped = super::capped(
        decompressed,
        crate::security::validation::limits::MAX_SNIFF_BYTES,
    );
    let raw = crate::security::archive::read_tar_member(capped, PKGINFO_NAMES)
        .map_err(|e| InspectError::malformed("arch", e.to_string()))?
        .ok_or_else(|| InspectError::malformed("arch", "archive has no .PKGINFO file"))?;

    let text = String::from_utf8_lossy(&raw);
    let mut info = ArchPkgInfo {
        compression,
        ..Default::default()
    };

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        match key {
            "pkgname" => info.pkgname = Some(value.to_string()),
            "pkgver" => info.pkgver = Some(value.to_string()),
            "pkgdesc" => info.pkgdesc = Some(value.to_string()),
            "url" => info.url = Some(value.to_string()),
            "arch" => info.arch = Some(value.to_string()),
            "license" => info.licenses.push(value.to_string()),
            "depend" => info.depends.push(value.to_string()),
            "size" => info.size = value.parse::<u64>().ok(),
            _ => {}
        }
    }

    if info.pkgname.is_none() {
        return Err(InspectError::malformed(
            "arch",
            ".PKGINFO has no pkgname field",
        ));
    }
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_fixtures::{arch_pkg_with_pkginfo, write_temp};
    use tempfile::tempdir;

    #[test]
    fn parses_valid_arch_package() {
        let dir = tempdir().unwrap();
        let pkginfo = "pkgname = superapp\npkgver = 3.1.4-2\n\
                       pkgdesc = Super application\nurl = https://super.app\n\
                       arch = x86_64\nlicense = MIT\nlicense = Apache-2.0\n\
                       size = 4096000\ndepend = glibc\ndepend = gcc-libs\n";
        let bytes = arch_pkg_with_pkginfo(pkginfo).unwrap();
        let path = write_temp(&dir, "superapp.pkg.tar.zst", &bytes);

        let info = parse(&path).unwrap();
        assert_eq!(info.pkgname.as_deref(), Some("superapp"));
        assert_eq!(info.pkgver.as_deref(), Some("3.1.4-2"));
        assert_eq!(info.arch.as_deref(), Some("x86_64"));
        assert_eq!(info.licenses, vec!["MIT", "Apache-2.0"]);
        assert_eq!(info.depends, vec!["glibc", "gcc-libs"]);
        assert_eq!(info.size, Some(4096000));

        let meta = info.into_metadata();
        assert_eq!(meta.name.as_deref(), Some("superapp"));
        assert_eq!(meta.version.as_deref(), Some("3.1.4-2"));
        assert_eq!(meta.installed_size, Some(4096000));
        assert!(meta.payload_compression.is_some());
    }

    #[test]
    fn probe_detects_arch_and_rejects_plain_tar() {
        let dir = tempdir().unwrap();
        let good = arch_pkg_with_pkginfo("pkgname = x\n").unwrap();
        let good_path = write_temp(&dir, "x.pkg.tar.zst", &good);
        assert!(looks_like_arch_package(&good_path, Compression::Zstd).unwrap());

        // A tar without .PKGINFO.
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_path("readme.txt").unwrap();
        header.set_size(5);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append(&header, &b"hello"[..]).unwrap();
        let plain = builder.into_inner().unwrap();
        let plain_path = write_temp(&dir, "plain.tar", &plain);
        assert!(!looks_like_arch_package(&plain_path, Compression::None).unwrap());
    }

    #[test]
    fn corrupt_compression_is_not_arch() {
        let dir = tempdir().unwrap();
        let bogus = [0x28, 0xb5, 0x2f, 0xfd, 0x01, 0x02, 0x03, 0x04];
        let path = write_temp(&dir, "bogus.pkg.tar.zst", &bogus);
        assert!(!looks_like_arch_package(&path, Compression::Zstd).unwrap());
    }

    #[test]
    fn missing_pkgname_is_malformed() {
        let dir = tempdir().unwrap();
        let bytes = arch_pkg_with_pkginfo("pkgver = 1.0\n").unwrap();
        let path = write_temp(&dir, "bad.pkg.tar.zst", &bytes);
        let err = parse(&path).unwrap_err();
        assert!(err.to_string().contains("pkgname"), "{err}");
    }

    #[test]
    fn missing_pkginfo_is_malformed() {
        let dir = tempdir().unwrap();
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_path("other").unwrap();
        header.set_size(1);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append(&header, &b"x"[..]).unwrap();
        let plain = builder.into_inner().unwrap();
        let path = write_temp(&dir, "nopkg.tar", &plain);
        let err = parse(&path).unwrap_err();
        assert!(err.to_string().contains("PKGINFO"), "{err}");
    }
}
