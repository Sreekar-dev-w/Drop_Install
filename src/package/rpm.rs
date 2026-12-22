//! RPM package inspection.
//!
//! Implements a strictly bounded, read-only parser for the RPM lead and
//! header structures. Payload (cpio) data is never touched, and no RPM
//! scripts are ever executed during inspection.
//!
//! Layout reference: RPM File Format (lead → signature header → padding →
//! main header → payload).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use super::{InspectError, PackageMetadata};

/// RPM lead magic bytes.
const LEAD_MAGIC: [u8; 4] = [0xed, 0xab, 0xee, 0xbd];
/// Header magic bytes (also used for the signature header).
const HEADER_MAGIC: [u8; 3] = [0x8e, 0xad, 0xe8];
/// Lead size in bytes.
const LEAD_SIZE: u64 = 96;
/// Maximum header index entries we will process.
const MAX_INDEX_ENTRIES: usize = 4096;
/// Maximum header store size (signature + main headers stay small).
const MAX_STORE_BYTES: u64 = 8 * 1024 * 1024;

// RPM tag numbers used by DropInstall.
const RPMTAG_NAME: u32 = 1001;
const RPMTAG_VERSION: u32 = 1002;
const RPMTAG_RELEASE: u32 = 1003;
const RPMTAG_SUMMARY: u32 = 1004;
const RPMTAG_DESCRIPTION: u32 = 1005;
const RPMTAG_SIZE: u32 = 1009;
const RPMTAG_VENDOR: u32 = 1011;
const RPMTAG_LICENSE: u32 = 1014;
const RPMTAG_PACKAGER: u32 = 1015;
const RPMTAG_URL: u32 = 1019;
const RPMTAG_ARCH: u32 = 1022;
const RPMTAG_PAYLOADFORMAT: u32 = 1124;
const RPMTAG_PAYLOADCOMPRESSOR: u32 = 1125;

// RPM value types.
const TYPE_INT8: u32 = 2;
const TYPE_INT16: u32 = 3;
const TYPE_INT32: u32 = 4;
const TYPE_INT64: u32 = 5;
const TYPE_STRING: u32 = 6;
const TYPE_BIN: u32 = 7;
const TYPE_STRING_ARRAY: u32 = 8;
const TYPE_I18NSTRING: u32 = 9;

/// Parsed RPM header information.
#[derive(Debug, Clone, Default)]
pub struct RpmInfo {
    pub name: Option<String>,
    pub version: Option<String>,
    pub release: Option<String>,
    pub summary: Option<String>,
    pub description: Option<String>,
    pub arch: Option<String>,
    pub license: Option<String>,
    pub vendor: Option<String>,
    pub packager: Option<String>,
    pub url: Option<String>,
    /// Installed size in bytes (RPMTAG_SIZE).
    pub size: Option<u64>,
    pub payload_format: Option<String>,
    pub payload_compressor: Option<String>,
}

impl RpmInfo {
    /// Convert to generic package metadata.
    pub fn into_metadata(self) -> PackageMetadata {
        let mut meta = PackageMetadata::empty();
        meta.name = self.name;
        meta.version = match (self.version, self.release) {
            (Some(v), Some(r)) => Some(format!("{v}-{r}")),
            (Some(v), None) => Some(v),
            (None, Some(r)) => Some(r),
            (None, None) => None,
        };
        meta.architecture = self.arch;
        meta.description = self.description.or(self.summary);
        // Vendor/packager: packager is closer to "maintainer" when present.
        meta.maintainer = self.packager.clone().or_else(|| self.vendor.clone());
        meta.homepage = self.url;
        meta.installed_size = self.size;
        meta.payload_compression = self.payload_compressor;
        meta.push_extra("License", self.license);
        meta.push_extra("Vendor", self.vendor);
        meta.push_extra("Payload format", self.payload_format);
        meta
    }
}

/// Parse an RPM file's headers.
pub fn parse(path: &Path) -> Result<RpmInfo, InspectError> {
    let mut file = File::open(path).map_err(|source| InspectError::Io {
        path: path.to_path_buf(),
        source,
    })?;

    // --- Lead ------------------------------------------------------------
    let mut lead = [0u8; LEAD_SIZE as usize];
    read_exact_at(&mut file, 0, &mut lead, path)?;
    if lead[0..4] != LEAD_MAGIC {
        return Err(InspectError::malformed("rpm", "bad lead magic"));
    }
    if lead[4] != 3 {
        return Err(InspectError::malformed(
            "rpm",
            format!("unsupported RPM lead version {}", lead[4]),
        ));
    }

    // --- Signature header ------------------------------------------------
    let sig_header = read_header(&mut file, LEAD_SIZE, path)?;
    let sig_end = LEAD_SIZE + sig_header.total_len();

    // Padding to the next 8-byte boundary (relative to file start; the lead
    // is already a multiple of 8).
    let pad = (8 - (sig_end % 8)) % 8;

    // --- Main header -----------------------------------------------------
    let main_header = read_header(&mut file, sig_end + pad, path)?;
    let tags = main_header.tags();

    let info = RpmInfo {
        name: tags.string(RPMTAG_NAME),
        version: tags.string(RPMTAG_VERSION),
        release: tags.string(RPMTAG_RELEASE),
        summary: tags.string(RPMTAG_SUMMARY),
        description: tags.string(RPMTAG_DESCRIPTION),
        arch: tags.string(RPMTAG_ARCH),
        license: tags.string(RPMTAG_LICENSE),
        vendor: tags.string(RPMTAG_VENDOR),
        packager: tags.string(RPMTAG_PACKAGER),
        url: tags.string(RPMTAG_URL),
        size: tags
            .uint64(RPMTAG_SIZE)
            .or_else(|| tags.uint32(RPMTAG_SIZE).map(u64::from)),
        payload_format: tags.string(RPMTAG_PAYLOADFORMAT),
        payload_compressor: tags.string(RPMTAG_PAYLOADCOMPRESSOR),
    };

    if info.name.is_none() {
        return Err(InspectError::malformed("rpm", "header has no NAME tag"));
    }
    Ok(info)
}

/// A parsed RPM header (index + store).
struct Header {
    index: Vec<IndexEntry>,
    store: Vec<u8>,
    /// Total bytes consumed including the 16-byte header preamble.
    total: u64,
}

#[derive(Debug, Clone, Copy)]
struct IndexEntry {
    tag: u32,
    typ: u32,
    offset: u32,
    count: u32,
}

impl Header {
    fn total_len(&self) -> u64 {
        self.total
    }

    fn tags(&self) -> Tags<'_> {
        Tags {
            index: &self.index,
            store: &self.store,
        }
    }
}

struct Tags<'a> {
    index: &'a [IndexEntry],
    store: &'a [u8],
}

impl Tags<'_> {
    fn find(&self, tag: u32) -> Option<&IndexEntry> {
        self.index.iter().find(|e| e.tag == tag)
    }

    fn string(&self, tag: u32) -> Option<String> {
        let entry = self.find(tag)?;
        if entry.typ != TYPE_STRING
            && entry.typ != TYPE_STRING_ARRAY
            && entry.typ != TYPE_I18NSTRING
        {
            return None;
        }
        let start = entry.offset as usize;
        if start >= self.store.len() {
            return None;
        }
        if entry.typ == TYPE_STRING {
            let rest = &self.store[start..];
            let end = rest.iter().position(|&b| b == 0)?;
            return Some(String::from_utf8_lossy(&rest[..end]).into_owned());
        }
        // String array / i18n: take the first element (usually the C locale).
        let mut cursor = start;
        for _ in 0..entry.count.max(1) {
            if cursor >= self.store.len() {
                return None;
            }
            let rest = &self.store[cursor..];
            let end = rest.iter().position(|&b| b == 0)?;
            let value = String::from_utf8_lossy(&rest[..end]).into_owned();
            cursor += end + 1;
            if !value.is_empty() {
                return Some(value);
            }
        }
        None
    }

    fn uint32(&self, tag: u32) -> Option<u32> {
        let entry = self.find(tag)?;
        if entry.typ != TYPE_INT32 {
            return None;
        }
        let start = entry.offset as usize;
        let bytes = self.store.get(start..start + 4)?;
        Some(u32::from_be_bytes(bytes.try_into().unwrap()))
    }

    fn uint64(&self, tag: u32) -> Option<u64> {
        let entry = self.find(tag)?;
        if entry.typ != TYPE_INT64 {
            return None;
        }
        let start = entry.offset as usize;
        let bytes = self.store.get(start..start + 8)?;
        Some(u64::from_be_bytes(bytes.try_into().unwrap()))
    }
}

/// Read and validate one RPM header structure at `offset`.
fn read_header(file: &mut File, offset: u64, path: &Path) -> Result<Header, InspectError> {
    let mut preamble = [0u8; 16];
    read_exact_at(file, offset, &mut preamble, path)?;
    if preamble[0..3] != HEADER_MAGIC {
        return Err(InspectError::malformed("rpm", "bad header magic"));
    }
    if preamble[3] != 1 {
        return Err(InspectError::malformed(
            "rpm",
            format!("unsupported header version {}", preamble[3]),
        ));
    }
    let nindex = u32::from_be_bytes(preamble[8..12].try_into().unwrap()) as usize;
    let hsize = u32::from_be_bytes(preamble[12..16].try_into().unwrap()) as u64;

    if nindex > MAX_INDEX_ENTRIES {
        return Err(InspectError::malformed("rpm", "header index too large"));
    }
    if hsize > MAX_STORE_BYTES {
        return Err(InspectError::malformed("rpm", "header store too large"));
    }

    let index_len = nindex as u64 * 16;
    let mut index_bytes = vec![0u8; index_len as usize];
    read_exact_at(file, offset + 16, &mut index_bytes, path)?;
    let mut store = vec![0u8; hsize as usize];
    read_exact_at(file, offset + 16 + index_len, &mut store, path)?;

    let mut index = Vec::with_capacity(nindex);
    for chunk in index_bytes.as_chunks::<16>().0 {
        index.push(IndexEntry {
            tag: u32::from_be_bytes(chunk[0..4].try_into().unwrap()),
            typ: u32::from_be_bytes(chunk[4..8].try_into().unwrap()),
            offset: u32::from_be_bytes(chunk[8..12].try_into().unwrap()),
            count: u32::from_be_bytes(chunk[12..16].try_into().unwrap()),
        });
    }

    // Validate every entry so later reads cannot run out of bounds.
    for entry in &index {
        validate_entry(entry, &store, path)?;
    }

    Ok(Header {
        index,
        store,
        total: 16 + index_len + hsize,
    })
}

/// Bounds-check a single index entry against the store.
fn validate_entry(entry: &IndexEntry, store: &[u8], path: &Path) -> Result<(), InspectError> {
    let bad = |detail: &str| {
        InspectError::malformed("rpm", format!("{} (in {})", detail, path.display()))
    };
    let start = entry.offset as usize;
    match entry.typ {
        TYPE_INT8 => {
            if start + entry.count as usize > store.len() {
                return Err(bad("int8 entry out of bounds"));
            }
        }
        TYPE_INT16 => {
            if start + entry.count as usize * 2 > store.len() {
                return Err(bad("int16 entry out of bounds"));
            }
        }
        TYPE_INT32 => {
            if start + entry.count as usize * 4 > store.len() {
                return Err(bad("int32 entry out of bounds"));
            }
        }
        TYPE_INT64 => {
            if start + entry.count as usize * 8 > store.len() {
                return Err(bad("int64 entry out of bounds"));
            }
        }
        TYPE_BIN => {
            if start + entry.count as usize > store.len() {
                return Err(bad("binary entry out of bounds"));
            }
        }
        TYPE_STRING | TYPE_STRING_ARRAY | TYPE_I18NSTRING => {
            if start >= store.len() {
                return Err(bad("string entry out of bounds"));
            }
            // Ensure the (array of) strings is NUL-terminated inside the store.
            let mut cursor = start;
            for _ in 0..entry.count.max(1) {
                if cursor >= store.len() {
                    return Err(bad("unterminated string in header"));
                }
                match store[cursor..].iter().position(|&b| b == 0) {
                    Some(rel) => cursor += rel + 1,
                    None => return Err(bad("unterminated string in header")),
                }
            }
        }
        // NULL and unknown types carry no payload we read.
        _ => {}
    }
    Ok(())
}

/// Read exactly `buf.len()` bytes at `offset`.
fn read_exact_at(
    file: &mut File,
    offset: u64,
    buf: &mut [u8],
    path: &Path,
) -> Result<(), InspectError> {
    file.seek(SeekFrom::Start(offset))
        .map_err(|source| InspectError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    file.read_exact(buf).map_err(|source| {
        if source.kind() == std::io::ErrorKind::UnexpectedEof {
            InspectError::malformed("rpm", "file truncated inside header")
        } else {
            InspectError::Io {
                path: path.to_path_buf(),
                source,
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_fixtures::{rpm_with_tags, write_temp};
    use tempfile::tempdir;

    #[test]
    fn parses_valid_rpm_header() {
        let dir = tempdir().unwrap();
        let bytes = rpm_with_tags(&[
            (RPMTAG_NAME, "coolapp"),
            (RPMTAG_VERSION, "2.0.1"),
            (RPMTAG_RELEASE, "1.fc41"),
            (RPMTAG_ARCH, "x86_64"),
            (RPMTAG_SUMMARY, "A cool application"),
            (RPMTAG_DESCRIPTION, "Cool application\nWith details"),
            (RPMTAG_LICENSE, "MIT"),
            (RPMTAG_PACKAGER, "Packager <p@example.com>"),
            (RPMTAG_URL, "https://example.org"),
            (RPMTAG_PAYLOADFORMAT, "cpio"),
            (RPMTAG_PAYLOADCOMPRESSOR, "zstd"),
        ]);
        let path = write_temp(&dir, "coolapp.rpm", &bytes);
        let info = parse(&path).unwrap();
        assert_eq!(info.name.as_deref(), Some("coolapp"));
        assert_eq!(info.version.as_deref(), Some("2.0.1"));
        assert_eq!(info.release.as_deref(), Some("1.fc41"));
        assert_eq!(info.arch.as_deref(), Some("x86_64"));
        assert_eq!(info.payload_compressor.as_deref(), Some("zstd"));

        let meta = info.into_metadata();
        assert_eq!(meta.version.as_deref(), Some("2.0.1-1.fc41"));
        assert_eq!(meta.maintainer.as_deref(), Some("Packager <p@example.com>"));
        assert_eq!(meta.payload_compression.as_deref(), Some("zstd"));
    }

    #[test]
    fn missing_name_is_malformed() {
        let dir = tempdir().unwrap();
        let bytes = rpm_with_tags(&[(RPMTAG_VERSION, "1.0")]);
        let path = write_temp(&dir, "noname.rpm", &bytes);
        let err = parse(&path).unwrap_err();
        assert!(err.to_string().contains("NAME"), "{err}");
    }

    #[test]
    fn truncated_file_is_rejected() {
        let dir = tempdir().unwrap();
        let bytes = rpm_with_tags(&[(RPMTAG_NAME, "x")]);
        let path = write_temp(&dir, "cut.rpm", &bytes[..40]);
        let err = parse(&path).unwrap_err();
        assert!(err.to_string().contains("truncated"), "{err}");
    }

    #[test]
    fn bad_lead_magic_rejected() {
        let dir = tempdir().unwrap();
        let mut bytes = rpm_with_tags(&[(RPMTAG_NAME, "x")]);
        bytes[0] = 0x00;
        let path = write_temp(&dir, "bad.rpm", &bytes);
        let err = parse(&path).unwrap_err();
        assert!(err.to_string().contains("lead magic"), "{err}");
    }

    #[test]
    fn missing_optional_fields_stay_none() {
        let dir = tempdir().unwrap();
        let bytes = rpm_with_tags(&[(RPMTAG_NAME, "minimal")]);
        let path = write_temp(&dir, "min.rpm", &bytes);
        let meta = parse(&path).unwrap().into_metadata();
        assert_eq!(meta.name.as_deref(), Some("minimal"));
        assert_eq!(meta.version, None);
        assert_eq!(meta.description, None);
        assert_eq!(meta.maintainer, None);
        assert_eq!(meta.installed_size, None);
    }

    #[test]
    fn integer_tags_are_parsed() {
        use crate::test_fixtures::RpmTagVal;
        let dir = tempdir().unwrap();
        let bytes = rpm_with_tags(&[
            (RPMTAG_NAME, RpmTagVal::Str("sized")),
            (RPMTAG_SIZE, RpmTagVal::Int32(4242)),
        ]);
        let path = write_temp(&dir, "sized.rpm", &bytes);
        let meta = parse(&path).unwrap().into_metadata();
        assert_eq!(meta.installed_size, Some(4242));
    }
}
