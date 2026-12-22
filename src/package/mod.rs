//! Package inspection engine: format detection, metadata extraction and
//! compatibility analysis for `.deb`, `.rpm`, `.AppImage`, Arch and Flatpak packages.
//!
//! Everything in this module is **read-only**: no package scripts are ever
//! executed, no archives are extracted to disk, and every parser operates
//! under the resource limits defined in [`crate::security::validation`].

pub mod appimage;
pub mod arch;
pub mod compat;
pub mod deb;
pub mod detector;
pub mod flatpak;
pub mod metadata;
pub mod rpm;
pub mod version;

use std::fmt;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::security::validation::{ValidatedFile, ValidationError, validate_package_file};
use crate::system::SystemInfo;

/// Supported package formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PackageFormat {
    Deb,
    Rpm,
    AppImage,
    Arch,
    FlatpakRef,
    FlatpakBundle,
}

impl PackageFormat {
    pub fn label(&self) -> &'static str {
        match self {
            PackageFormat::Deb => "Debian package",
            PackageFormat::Rpm => "RPM package",
            PackageFormat::AppImage => "AppImage",
            PackageFormat::Arch => "Arch package",
            PackageFormat::FlatpakRef => "Flatpak reference",
            PackageFormat::FlatpakBundle => "Flatpak bundle",
        }
    }

    /// Canonical extension for display.
    pub fn extension(&self) -> &'static str {
        match self {
            PackageFormat::Deb => ".deb",
            PackageFormat::Rpm => ".rpm",
            PackageFormat::AppImage => ".AppImage",
            PackageFormat::Arch => ".pkg.tar.zst",
            PackageFormat::FlatpakRef => ".flatpakref",
            PackageFormat::FlatpakBundle => ".flatpak",
        }
    }
}

impl fmt::Display for PackageFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Compression of a tar payload (informational + parsing decisions).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Compression {
    #[default]
    None,
    Gzip,
    Xz,
    Zstd,
    Bzip2,
}

impl Compression {
    /// Detect from leading magic bytes.
    pub fn from_magic(prefix: &[u8]) -> Option<Self> {
        if prefix.starts_with(&[0x1f, 0x8b]) {
            Some(Compression::Gzip)
        } else if prefix.starts_with(&[0xfd, b'7', b'z', b'X', b'Z', 0x00]) {
            Some(Compression::Xz)
        } else if prefix.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
            Some(Compression::Zstd)
        } else if prefix.starts_with(b"BZh") {
            Some(Compression::Bzip2)
        } else {
            None
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Compression::None => "uncompressed",
            Compression::Gzip => "gzip",
            Compression::Xz => "xz",
            Compression::Zstd => "zstd",
            Compression::Bzip2 => "bzip2",
        }
    }
}

/// Metadata extracted from a package. `None` means *unavailable* — the UI
/// must show it as such and never invent a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageMetadata {
    pub name: Option<String>,
    pub version: Option<String>,
    pub architecture: Option<String>,
    pub description: Option<String>,
    /// Maintainer / packager / vendor, depending on format.
    pub maintainer: Option<String>,
    pub homepage: Option<String>,
    /// Installed size in bytes, when the format declares it.
    pub installed_size: Option<u64>,
    /// Payload compression, when applicable.
    pub payload_compression: Option<String>,
    /// Format-specific extra fields (license, section, group, …).
    pub extra: Vec<(String, String)>,
}

impl PackageMetadata {
    pub fn empty() -> Self {
        Self {
            name: None,
            version: None,
            architecture: None,
            description: None,
            maintainer: None,
            homepage: None,
            installed_size: None,
            payload_compression: None,
            extra: Vec::new(),
        }
    }

    /// Insert an extra field when the value is present and non-empty.
    pub fn push_extra(&mut self, key: &str, value: Option<String>) {
        if let Some(v) = value {
            let v = v.trim().to_string();
            if !v.is_empty() {
                self.extra.push((key.to_string(), v));
            }
        }
    }
}

/// Compatibility of a package with the current system.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Compatibility {
    pub compatible: bool,
    /// Human-readable explanation (always populated).
    pub reason: String,
    /// Suggested alternatives when incompatible.
    pub alternatives: Vec<String>,
}

impl Compatibility {
    pub fn ok(reason: impl Into<String>) -> Self {
        Self {
            compatible: true,
            reason: reason.into(),
            alternatives: Vec::new(),
        }
    }

    pub fn incompatible(reason: impl Into<String>, alternatives: Vec<String>) -> Self {
        Self {
            compatible: false,
            reason: reason.into(),
            alternatives,
        }
    }
}

/// How DropInstall would install/integrate a package.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum InstallMethod {
    /// Native installation through the distribution's package manager.
    Native { manager: String },
    /// User-local AppImage integration (no root required).
    AppImageIntegration,
    /// Unprivileged installation into the current user's Flatpak installation.
    FlatpakUser,
    /// No safe installation path exists.
    Unsupported { reason: String },
}

/// Full result of inspecting one package file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Inspection {
    /// Resolved path of the package.
    pub path: PathBuf,
    /// Original file name.
    pub file_name: String,
    /// File size in bytes.
    pub size: u64,
    pub format: PackageFormat,
    pub metadata: PackageMetadata,
    /// Parsed package architecture.
    pub arch: crate::system::architecture::Arch,
    pub compatibility: Compatibility,
    pub method: InstallMethod,
    /// Non-fatal issues found while inspecting.
    pub warnings: Vec<String>,
    /// AppImage-specific details, when applicable.
    pub appimage: Option<appimage::AppImageDetails>,
}

#[derive(Debug, Error)]
pub enum InspectError {
    #[error(transparent)]
    Validation(#[from] ValidationError),
    #[error("unsupported package format: {0}")]
    Unsupported(String),
    #[error("{format} package is malformed: {detail}")]
    Malformed {
        format: &'static str,
        detail: String,
    },
    #[error("cannot read {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

impl InspectError {
    pub fn malformed(format: &'static str, detail: impl Into<String>) -> Self {
        InspectError::Malformed {
            format,
            detail: detail.into(),
        }
    }
}

/// Inspect a package file end-to-end.
///
/// The pipeline is: validate file → detect format from magic bytes →
/// extract metadata → evaluate compatibility against `system`.
pub fn inspect(path: &Path, system: &SystemInfo) -> Result<Inspection, InspectError> {
    let file = validate_package_file(path)?;
    let format = detector::detect_format(&file)?;

    let mut warnings = Vec::new();
    let (metadata, appimage_details): (PackageMetadata, Option<appimage::AppImageDetails>) =
        match format {
            PackageFormat::Deb => (deb::parse(&file.path)?.into_metadata(), None),
            PackageFormat::Rpm => (rpm::parse(&file.path)?.into_metadata(), None),
            PackageFormat::Arch => (arch::parse(&file.path)?.into_metadata(), None),
            PackageFormat::FlatpakRef | PackageFormat::FlatpakBundle => (
                flatpak::read(&file.path, format)?.into_metadata(&mut warnings),
                None,
            ),
            PackageFormat::AppImage => {
                let details = appimage::inspect(&file.path, &mut warnings)?;
                let meta = details.to_metadata(&file);
                (meta, Some(details))
            }
        };

    let arch = match format {
        PackageFormat::AppImage => appimage_details
            .as_ref()
            .map(|d| d.machine.clone())
            .unwrap_or(crate::system::architecture::Arch::Other("unknown".into())),
        _ => metadata
            .architecture
            .as_deref()
            .map(|raw| match format {
                PackageFormat::Deb => crate::system::architecture::from_debian(raw),
                PackageFormat::Rpm => crate::system::architecture::from_rpm(raw),
                PackageFormat::Arch => crate::system::architecture::from_pacman(raw),
                PackageFormat::FlatpakRef | PackageFormat::FlatpakBundle => {
                    flatpak::architecture(raw)
                }
                PackageFormat::AppImage => {
                    crate::system::architecture::Arch::Other(raw.to_string())
                }
            })
            .unwrap_or(crate::system::architecture::Arch::Other("unknown".into())),
    };

    let compatibility = compat::check(format, &arch, system);
    let method = compat::install_method(format, system, &compatibility);

    Ok(Inspection {
        path: file.path.clone(),
        file_name: file.file_name(),
        size: file.size,
        format,
        metadata,
        arch,
        compatibility,
        method,
        warnings,
        appimage: appimage_details,
    })
}

/// Open a package file for streaming reads.
pub(crate) fn open_read(path: &Path) -> Result<File, InspectError> {
    File::open(path).map_err(|source| InspectError::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// Wrap a decompressed stream in a reader capped at `limit` bytes so that
/// hostile archives cannot balloon memory usage.
pub(crate) fn capped(reader: impl Read + 'static, limit: u64) -> Box<dyn Read> {
    Box::new(reader.take(limit))
}

/// Build a decompressor for `compression` around `reader`.
pub(crate) fn decompressor(
    compression: Compression,
    reader: Box<dyn Read>,
) -> Result<Box<dyn Read>, InspectError> {
    match compression {
        Compression::None => Ok(reader),
        Compression::Gzip => Ok(Box::new(flate2::read::GzDecoder::new(reader))),
        Compression::Xz => Ok(Box::new(liblzma::read::XzDecoder::new(reader))),
        Compression::Zstd => Ok(Box::new(
            zstd::stream::read::Decoder::new(reader)
                .map_err(|e| InspectError::malformed("archive", format!("zstd: {e}")))?,
        )),
        Compression::Bzip2 => Ok(Box::new(bzip2::read::BzDecoder::new(reader))),
    }
}

/// Helper: read a file's leading bytes for magic detection.
pub(crate) fn prefix(path: &Path, len: usize) -> Result<Vec<u8>, InspectError> {
    crate::security::validation::read_prefix(path, len).map_err(|source| InspectError::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// Convenience for tests and callers that already have a validated file.
pub(crate) fn validated(path: &Path) -> Result<ValidatedFile, InspectError> {
    validate_package_file(path).map_err(InspectError::from)
}

/// Re-export so UI code can name the type without extra imports.
pub type PackageFile = ValidatedFile;
