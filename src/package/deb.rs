//! Debian package (`.deb`) inspection.
//!
//! A `.deb` is an `ar` archive containing `debian-binary`, `control.tar.*`
//! and `data.tar.*`. DropInstall reads only `debian-binary` and
//! `control.tar.*` — payload and maintainer scripts are never unpacked or
//! executed during inspection.

use std::io::{Cursor, Read};
use std::path::Path;

use super::metadata::{find_field, parse_control};
use super::{Compression, InspectError, PackageMetadata};

/// Entries in a `.deb` we care about.
const MAX_AR_ENTRIES: usize = 128;

/// Parsed Debian package information.
#[derive(Debug, Clone)]
pub struct DebInfo {
    /// Contents of the `control` file.
    pub control: Vec<(String, String)>,
    /// Value of `debian-binary` (must be `2.0`).
    pub debian_binary: String,
    /// Compression of `control.tar.*`.
    pub control_compression: Compression,
    /// Compression of `data.tar.*` (informational).
    pub data_compression: Compression,
}

impl DebInfo {
    /// Convert control fields into generic package metadata.
    pub fn into_metadata(self) -> PackageMetadata {
        let mut meta = PackageMetadata::empty();
        meta.name = find_field(&self.control, "Package").map(str::to_string);
        meta.version = find_field(&self.control, "Version").map(str::to_string);
        meta.architecture = find_field(&self.control, "Architecture").map(str::to_string);
        meta.description = find_field(&self.control, "Description").map(str::to_string);
        meta.maintainer = find_field(&self.control, "Maintainer").map(str::to_string);
        meta.homepage = find_field(&self.control, "Homepage").map(str::to_string);
        // Installed-Size is declared in KiB by Debian policy.
        meta.installed_size = find_field(&self.control, "Installed-Size")
            .and_then(|v| {
                v.split_whitespace()
                    .next()
                    .unwrap_or("")
                    .parse::<u64>()
                    .ok()
            })
            .map(|kib| kib.saturating_mul(1024));
        meta.payload_compression = Some(self.data_compression.label().to_string());
        meta.push_extra(
            "Section",
            find_field(&self.control, "Section").map(str::to_string),
        );
        meta.push_extra(
            "Priority",
            find_field(&self.control, "Priority").map(str::to_string),
        );
        meta.push_extra(
            "Depends",
            find_field(&self.control, "Depends").map(|d| {
                let first = d.split('\n').next().unwrap_or(d);
                first.to_string()
            }),
        );
        meta.push_extra(
            "Source",
            find_field(&self.control, "Source").map(str::to_string),
        );
        meta
    }
}

/// Parse a `.deb` file.
pub fn parse(path: &Path) -> Result<DebInfo, InspectError> {
    let file = super::open_read(path)?;
    let mut archive = ar::Archive::new(file);

    let mut debian_binary: Option<String> = None;
    let mut control_tar: Option<(Vec<u8>, Compression)> = None;
    let mut data_compression = Compression::None;
    let mut entries_seen = 0usize;

    while let Some(entry) = archive.next_entry() {
        entries_seen += 1;
        if entries_seen > MAX_AR_ENTRIES {
            return Err(InspectError::malformed("deb", "too many archive entries"));
        }
        let mut entry = entry.map_err(|e| InspectError::malformed("deb", e.to_string()))?;
        let identifier = entry.header().identifier().to_string();

        if identifier == "debian-binary" {
            let mut buf = Vec::new();
            entry
                .by_ref()
                .take(64)
                .read_to_end(&mut buf)
                .map_err(|e| InspectError::malformed("deb", e.to_string()))?;
            debian_binary = Some(String::from_utf8_lossy(&buf).into_owned());
        } else if identifier.starts_with("control.tar") {
            let compression = compression_from_suffix(&identifier);
            let mut buf = Vec::new();
            entry
                .by_ref()
                .take(crate::security::validation::limits::MAX_MEMBER_BYTES)
                .read_to_end(&mut buf)
                .map_err(|e| InspectError::malformed("deb", e.to_string()))?;
            control_tar = Some((buf, compression));
        } else if identifier.starts_with("data.tar") {
            data_compression = compression_from_suffix(&identifier);
        }
        // Any other member (copyright, md5sums, …) is simply skipped.
    }

    let debian_binary = debian_binary
        .ok_or_else(|| InspectError::malformed("deb", "missing debian-binary member"))?;
    if !debian_binary.starts_with("2.0") {
        return Err(InspectError::malformed(
            "deb",
            format!("unsupported debian-binary version: {debian_binary:?}"),
        ));
    }

    let (control_tar, control_compression) =
        control_tar.ok_or_else(|| InspectError::malformed("deb", "missing control.tar member"))?;

    let decompressed =
        super::decompressor(control_compression, Box::new(Cursor::new(control_tar)))?;
    let control_raw = crate::security::archive::read_tar_member(decompressed, &["control"])
        .map_err(|e| InspectError::malformed("deb", e.to_string()))?
        .ok_or_else(|| InspectError::malformed("deb", "control archive has no control file"))?;

    let control_text = String::from_utf8_lossy(&control_raw);
    let control = parse_control(&control_text);
    if find_field(&control, "Package").is_none() {
        return Err(InspectError::malformed(
            "deb",
            "control file has no Package field",
        ));
    }

    Ok(DebInfo {
        control,
        debian_binary,
        control_compression,
        data_compression,
    })
}

/// Map an ar member name suffix to a compression type.
fn compression_from_suffix(identifier: &str) -> Compression {
    match identifier {
        "control.tar" | "data.tar" => Compression::None,
        s if s.ends_with(".gz") => Compression::Gzip,
        s if s.ends_with(".xz") => Compression::Xz,
        s if s.ends_with(".zst") => Compression::Zstd,
        s if s.ends_with(".bz2") => Compression::Bzip2,
        _ => Compression::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_fixtures::{control_tar_gz, deb_with_control, write_temp};
    use tempfile::tempdir;

    #[test]
    fn parses_valid_deb() {
        let dir = tempdir().unwrap();
        let control = "Package: hello\nVersion: 1.2.3-1\nArchitecture: amd64\n\
                       Maintainer: Dev <dev@example.com>\nHomepage: https://example.com\n\
                       Installed-Size: 2048\nSection: utils\nPriority: optional\n\
                       Depends: libc6 (>= 2.34)\n\
                       Description: A greeting tool\n Says hello to the world.\n";
        let bytes = deb_with_control(control, "payload").unwrap();
        let path = write_temp(&dir, "hello.deb", &bytes);

        let info = parse(&path).unwrap();
        assert_eq!(info.debian_binary, "2.0\n");
        let meta = info.into_metadata();
        assert_eq!(meta.name.as_deref(), Some("hello"));
        assert_eq!(meta.version.as_deref(), Some("1.2.3-1"));
        assert_eq!(meta.architecture.as_deref(), Some("amd64"));
        assert_eq!(meta.maintainer.as_deref(), Some("Dev <dev@example.com>"));
        assert_eq!(meta.homepage.as_deref(), Some("https://example.com"));
        assert_eq!(meta.installed_size, Some(2048 * 1024));
        assert!(meta.description.unwrap().starts_with("A greeting tool"));
        assert!(
            meta.extra
                .iter()
                .any(|(k, v)| k == "Depends" && v.starts_with("libc6"))
        );
    }

    #[test]
    fn missing_control_is_malformed() {
        let dir = tempdir().unwrap();
        // ar archive without control.tar.
        let mut builder = ar::Builder::new(Vec::new());
        builder
            .append(&ar::Header::new("debian-binary".into(), 4), &b"2.0\n"[..])
            .unwrap();
        let bytes = builder.into_inner().unwrap();
        let path = write_temp(&dir, "broken.deb", &bytes);
        let err = parse(&path).unwrap_err();
        assert!(err.to_string().contains("control.tar"), "{err}");
    }

    #[test]
    fn wrong_debian_binary_version_rejected() {
        let dir = tempdir().unwrap();
        let mut builder = ar::Builder::new(Vec::new());
        builder
            .append(&ar::Header::new("debian-binary".into(), 3), &b"1.0"[..])
            .unwrap();
        let control = control_tar_gz("Package: x\n").unwrap();
        builder
            .append(
                &ar::Header::new("control.tar.gz".into(), control.len() as u64),
                &control[..],
            )
            .unwrap();
        let bytes = builder.into_inner().unwrap();
        let path = write_temp(&dir, "old.deb", &bytes);
        let err = parse(&path).unwrap_err();
        assert!(
            err.to_string().contains("unsupported debian-binary"),
            "{err}"
        );
    }

    #[test]
    fn control_without_package_field_rejected() {
        let dir = tempdir().unwrap();
        let bytes = deb_with_control("Version: 1.0\nArchitecture: amd64\n", "").unwrap();
        let path = write_temp(&dir, "nopkg.deb", &bytes);
        let err = parse(&path).unwrap_err();
        assert!(err.to_string().contains("Package field"), "{err}");
    }

    #[test]
    fn compression_suffix_mapping() {
        assert_eq!(compression_from_suffix("control.tar"), Compression::None);
        assert_eq!(compression_from_suffix("control.tar.gz"), Compression::Gzip);
        assert_eq!(compression_from_suffix("control.tar.xz"), Compression::Xz);
        assert_eq!(
            compression_from_suffix("control.tar.zst"),
            Compression::Zstd
        );
        assert_eq!(compression_from_suffix("data.tar.bz2"), Compression::Bzip2);
        assert_eq!(compression_from_suffix("weird.tar.lzma"), Compression::None);
    }
}
