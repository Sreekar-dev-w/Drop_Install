//! AppImage (Type 2) inspection.
//!
//! A Type-2 AppImage is an ELF executable with a SquashFS filesystem
//! appended to it. DropInstall validates the ELF container, locates the
//! embedded filesystem through the `.fs_offset` section (with a bounded
//! scan as fallback), validates the SquashFS superblock, and reads
//! embedded desktop metadata **without ever executing the AppImage**.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{InspectError, PackageMetadata, ValidatedFile};
use crate::integration::desktop_entry::{self, DesktopEntryData};
use crate::security::validation::limits;
use crate::system::architecture::{self, Arch};

/// SquashFS superblock magic (little-endian on disk).
const SQUASHFS_MAGIC: &[u8; 4] = b"hsqs";
/// SquashFS superblock size in bytes.
const SUPERBLOCK_LEN: usize = 96;
/// Sanity cap on ELF section headers processed.
const MAX_ELF_SECTIONS: u16 = 8_192;
/// Cap on the section-name string table.
const MAX_SHSTRTAB: u64 = 4 * 1024 * 1024;
/// Cap on an embedded `.desktop` file.
const MAX_DESKTOP_BYTES: u64 = 512 * 1024;
/// Cap on an extracted icon.
pub const MAX_ICON_BYTES: u64 = 16 * 1024 * 1024;

/// Parsed ELF container information.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElfInfo {
    /// `e_machine` value.
    pub machine: u16,
    /// Whether the ELF is 64-bit.
    pub is_64: bool,
    /// Whether the ELF is little-endian.
    pub little_endian: bool,
    /// Section header table offset, when present.
    pub shoff: Option<u64>,
    pub shentsize: u16,
    pub shnum: u16,
    pub shstrndx: u16,
}

/// SquashFS superblock fields DropInstall cares about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuperblockInfo {
    pub compressor: u16,
    pub block_size: u32,
    pub bytes_used: u64,
    pub major: u16,
    pub minor: u16,
}

impl SuperblockInfo {
    /// Human-readable compressor name.
    pub fn compressor_name(&self) -> Option<&'static str> {
        match self.compressor {
            1 => Some("gzip"),
            2 => Some("lzma"),
            3 => Some("lzo"),
            4 => Some("xz"),
            5 => Some("lz4"),
            6 => Some("zstd"),
            _ => None,
        }
    }
}

/// Desktop metadata embedded in the AppImage (all optional — many
/// AppImages ship none).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbeddedDesktop {
    pub name: Option<String>,
    pub comment: Option<String>,
    pub icon: Option<String>,
    pub exec: Option<String>,
    pub categories: Option<String>,
    pub terminal: bool,
    /// Path of the desktop file inside the image.
    pub source_path: String,
}

/// An icon found inside the AppImage (data is read on demand).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IconInfo {
    /// Path inside the squashfs.
    pub member: String,
    /// Image kind.
    pub kind: IconKind,
    /// Pixel width, when derivable.
    pub width: Option<u32>,
    /// Pixel height, when derivable.
    pub height: Option<u32>,
    /// File size in bytes.
    pub size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IconKind {
    Png,
    Svg,
    Xpm,
    Other,
}

impl IconKind {
    pub fn extension(&self) -> &'static str {
        match self {
            IconKind::Png => "png",
            IconKind::Svg => "svg",
            IconKind::Xpm => "xpm",
            IconKind::Other => "bin",
        }
    }
}

/// Everything DropInstall learned about an AppImage.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppImageDetails {
    /// Offset of the embedded SquashFS filesystem.
    pub squashfs_offset: u64,
    /// SquashFS compressor, when recognised.
    pub compressor: Option<String>,
    /// Architecture from the ELF header.
    pub machine: Arch,
    /// Embedded desktop entry, when present.
    pub desktop: Option<EmbeddedDesktop>,
    /// Best icon found, when present.
    pub icon: Option<IconInfo>,
}

impl AppImageDetails {
    /// Build generic metadata from the embedded desktop file.
    pub fn to_metadata(&self, file: &ValidatedFile) -> PackageMetadata {
        let mut meta = PackageMetadata::empty();
        if let Some(desktop) = &self.desktop {
            meta.name = desktop.name.clone();
            meta.description = desktop.comment.clone();
            meta.push_extra("Exec", desktop.exec.clone());
            meta.push_extra("Categories", desktop.categories.clone());
        }
        if meta.name.is_none() {
            // Fall back to the file name stem — this is the file's actual
            // name, not invented metadata.
            meta.name = file
                .path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned());
        }
        meta.architecture = Some(self.machine.canonical());
        meta.payload_compression = self.compressor.as_deref().map(str::to_string);
        meta.push_extra(
            "Embedded desktop file",
            self.desktop.as_ref().map(|d| d.source_path.clone()),
        );
        meta
    }
}

/// Parse the ELF container of `path`.
pub fn parse_elf(path: &Path) -> Result<ElfInfo, InspectError> {
    let mut file = super::open_read(path)?;
    let file_len = file
        .metadata()
        .map_err(|source| InspectError::Io {
            path: path.to_path_buf(),
            source,
        })?
        .len();
    let want = file_len.min(64) as usize;
    let mut ident = vec![0u8; want];
    read_exact(&mut file, 0, &mut ident, path)?;

    // Magic is checked first so random non-ELF files get a clear message.
    if ident.len() < 4 || ident[0..4] != [0x7f, b'E', b'L', b'F'] {
        return Err(InspectError::malformed("appimage", "bad ELF magic"));
    }
    if ident.len() < 6 {
        return Err(InspectError::malformed("appimage", "ELF header truncated"));
    }
    let is_64 = match ident[4] {
        1 => false,
        2 => true,
        other => {
            return Err(InspectError::malformed(
                "appimage",
                format!("unknown ELF class {other}"),
            ));
        }
    };
    let little_endian = match ident[5] {
        1 => true,
        2 => false,
        other => {
            return Err(InspectError::malformed(
                "appimage",
                format!("unknown ELF byte order {other}"),
            ));
        }
    };

    let header_len = if is_64 { 64 } else { 52 };
    if ident.len() < header_len {
        return Err(InspectError::malformed("appimage", "ELF header truncated"));
    }

    let machine = read_u16(&ident, 18, little_endian);

    let (shoff, shentsize, shnum, shstrndx) = if is_64 {
        (
            Some(read_u64(&ident, 40, little_endian)).filter(|&v| v != 0),
            read_u16(&ident, 58, little_endian),
            read_u16(&ident, 60, little_endian),
            read_u16(&ident, 62, little_endian),
        )
    } else {
        (
            Some(u64::from(read_u32(&ident, 32, little_endian))).filter(|&v| v != 0),
            read_u16(&ident, 46, little_endian),
            read_u16(&ident, 48, little_endian),
            read_u16(&ident, 50, little_endian),
        )
    };

    Ok(ElfInfo {
        machine,
        is_64,
        little_endian,
        shoff,
        shentsize,
        shnum,
        shstrndx,
    })
}

/// Locate the embedded SquashFS filesystem.
///
/// 1. Read the `.fs_offset` ELF section (the mechanism described by the
///    AppImage spec).
/// 2. Fall back to scanning the first [`limits::SQUASHFS_PROBE_WINDOW`]
///    bytes for a structurally valid superblock.
pub fn find_squashfs_offset(path: &Path) -> Result<Option<u64>, InspectError> {
    let elf = parse_elf(path)?;
    if let Some(offset) = offset_from_section_table(path, &elf)? {
        return Ok(Some(offset));
    }
    scan_for_superblock(path)
}

/// Validate the superblock at `offset` and return its parsed form.
pub fn read_superblock(path: &Path, offset: u64) -> Result<SuperblockInfo, InspectError> {
    let mut file = super::open_read(path)?;
    let file_len = file
        .metadata()
        .map_err(|source| InspectError::Io {
            path: path.to_path_buf(),
            source,
        })?
        .len();
    let mut buf = [0u8; SUPERBLOCK_LEN];
    read_exact(&mut file, offset, &mut buf, path)?;
    validate_superblock(&buf, file_len, offset)
        .ok_or_else(|| InspectError::malformed("appimage", "invalid SquashFS superblock"))
}

fn validate_superblock(buf: &[u8], file_len: u64, offset: u64) -> Option<SuperblockInfo> {
    if buf.len() < SUPERBLOCK_LEN || &buf[0..4] != SQUASHFS_MAGIC {
        return None;
    }
    let major = read_u16(buf, 28, true);
    let minor = read_u16(buf, 30, true);
    if major != 4 || minor != 0 {
        return None;
    }
    let block_size = read_u32(buf, 12, true);
    if !(4096..=1_048_576).contains(&block_size) || !block_size.is_power_of_two() {
        return None;
    }
    let bytes_used = read_u64(buf, 40, true);
    if bytes_used < SUPERBLOCK_LEN as u64 {
        return None;
    }
    if offset.saturating_add(bytes_used) > file_len {
        return None;
    }
    let compressor = read_u16(buf, 20, true);
    Some(SuperblockInfo {
        compressor,
        block_size,
        bytes_used,
        major,
        minor,
    })
}

/// Try to read the `.fs_offset` section.
fn offset_from_section_table(path: &Path, elf: &ElfInfo) -> Result<Option<u64>, InspectError> {
    let (Some(shoff), shentsize, shnum) = (elf.shoff, elf.shentsize, elf.shnum) else {
        return Ok(None);
    };
    let expected_size: u16 = if elf.is_64 { 64 } else { 40 };
    if shnum == 0 || shentsize < expected_size || shnum > MAX_ELF_SECTIONS {
        return Ok(None);
    }
    if elf.shstrndx >= shnum {
        return Ok(None);
    }

    let mut file = super::open_read(path)?;

    // Section header of the section-name string table.
    let mut shstr_hdr = vec![0u8; shentsize as usize];
    let strtab_hdr_offset = shoff
        .checked_add(u64::from(elf.shstrndx) * u64::from(shentsize))
        .ok_or_else(|| InspectError::malformed("appimage", "section table overflow"))?;
    if read_exact(&mut file, strtab_hdr_offset, &mut shstr_hdr, path).is_err() {
        return Ok(None);
    }
    let (strtab_off, strtab_size) = if elf.is_64 {
        (
            read_u64(&shstr_hdr, 24, elf.little_endian),
            read_u64(&shstr_hdr, 32, elf.little_endian),
        )
    } else {
        (
            u64::from(read_u32(&shstr_hdr, 16, elf.little_endian)),
            u64::from(read_u32(&shstr_hdr, 20, elf.little_endian)),
        )
    };
    if strtab_size == 0 || strtab_size > MAX_SHSTRTAB {
        return Ok(None);
    }
    let mut strtab = vec![0u8; strtab_size as usize];
    if read_exact(&mut file, strtab_off, &mut strtab, path).is_err() {
        return Ok(None);
    }

    // Scan section headers for `.fs_offset`.
    for i in 0..shnum {
        let mut hdr = vec![0u8; shentsize as usize];
        let at = shoff
            .checked_add(u64::from(i) * u64::from(shentsize))
            .ok_or_else(|| InspectError::malformed("appimage", "section table overflow"))?;
        if read_exact(&mut file, at, &mut hdr, path).is_err() {
            return Ok(None);
        }
        let name_off = read_u32(&hdr, 0, elf.little_endian) as usize;
        let Some(name) = cstr_at(&strtab, name_off) else {
            continue;
        };
        if name != ".fs_offset" {
            continue;
        }
        let (content_off, content_size) = if elf.is_64 {
            (
                read_u64(&hdr, 24, elf.little_endian),
                read_u64(&hdr, 32, elf.little_endian),
            )
        } else {
            (
                u64::from(read_u32(&hdr, 16, elf.little_endian)),
                u64::from(read_u32(&hdr, 20, elf.little_endian)),
            )
        };
        if content_size < 8 {
            continue;
        }
        let mut content = [0u8; 8];
        if read_exact(&mut file, content_off, &mut content, path).is_err() {
            continue;
        }
        let offset = u64::from_le_bytes(content);
        if offset == 0 {
            continue;
        }
        // Validate the superblock at that offset before trusting it.
        if read_superblock(path, offset).is_ok() {
            return Ok(Some(offset));
        }
    }
    Ok(None)
}

/// Bounded scan of the file head for a valid SquashFS superblock.
fn scan_for_superblock(path: &Path) -> Result<Option<u64>, InspectError> {
    let mut file = super::open_read(path)?;
    let file_len = file
        .metadata()
        .map_err(|source| InspectError::Io {
            path: path.to_path_buf(),
            source,
        })?
        .len();
    let window = file_len.min(limits::SQUASHFS_PROBE_WINDOW);
    let mut buf = vec![0u8; window as usize];
    read_exact(&mut file, 0, &mut buf, path)?;

    let mut from = 0usize;
    while let Some(rel) = find_magic(&buf[from..]) {
        let pos = from + rel;
        if pos + SUPERBLOCK_LEN <= buf.len() {
            let candidate = &buf[pos..pos + SUPERBLOCK_LEN];
            if validate_superblock(candidate, file_len, pos as u64).is_some() {
                return Ok(Some(pos as u64));
            }
        }
        from = pos + 1;
    }
    Ok(None)
}

fn find_magic(haystack: &[u8]) -> Option<usize> {
    haystack.windows(4).position(|w| w == SQUASHFS_MAGIC)
}

/// Read embedded metadata (desktop file + icon discovery) from the image.
///
/// Never executes the file. Failures to read the embedded filesystem are
/// reported as warnings — the package remains a valid AppImage.
pub fn inspect(path: &Path, warnings: &mut Vec<String>) -> Result<AppImageDetails, InspectError> {
    let elf = parse_elf(path)?;
    let machine = architecture::from_elf_machine(elf.machine);

    let offset = find_squashfs_offset(path)?.ok_or_else(|| {
        InspectError::malformed("appimage", "no embedded SquashFS filesystem found")
    })?;
    let superblock = read_superblock(path, offset)?;

    let mut details = AppImageDetails {
        squashfs_offset: offset,
        compressor: superblock.compressor_name().map(str::to_string),
        machine,
        desktop: None,
        icon: None,
    };
    if superblock.compressor_name().is_none() {
        warnings.push(format!(
            "unknown SquashFS compressor (id {}); embedded metadata may be unreadable",
            superblock.compressor
        ));
    }

    let file = super::open_read(path)?;
    let reader = BufReader::new(file);
    let fs = match backhand::FilesystemReader::from_reader_with_offset(reader, offset) {
        Ok(fs) => fs,
        Err(e) => {
            warnings.push(format!(
                "embedded filesystem could not be read ({e}); metadata unavailable"
            ));
            return Ok(details);
        }
    };

    // --- Desktop file ----------------------------------------------------
    let mut desktop_nodes: Vec<&backhand::Node<backhand::SquashfsFileReader>> = fs
        .files()
        .filter(|n| {
            matches!(n.inner, backhand::InnerNode::File(_))
                && n.fullpath.extension().is_some_and(|e| e == "desktop")
        })
        .collect();
    // Prefer a root-level desktop file, then the shortest path.
    desktop_nodes.sort_by_key(|n| {
        let depth = n.fullpath.components().count();
        let at_root = n.fullpath.parent() == Some(Path::new("/"));
        (if at_root { 0 } else { 1 }, depth, n.fullpath.clone())
    });

    if let Some(&node) = desktop_nodes.first() {
        let source_path = node.fullpath.display().to_string();
        match read_node(&fs, node, MAX_DESKTOP_BYTES) {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                if let Some(parsed) = desktop_entry::parse(&text) {
                    details.desktop = Some(embedded_desktop(&parsed, &source_path));
                } else {
                    warnings.push(format!(
                        "embedded file {source_path} is not a usable desktop entry"
                    ));
                }
            }
            Err(e) => warnings.push(format!("cannot read embedded desktop file: {e}")),
        }
    }

    // --- Icon ------------------------------------------------------------
    details.icon = find_icon(&fs, details.desktop.as_ref());

    Ok(details)
}

fn embedded_desktop(entry: &DesktopEntryData, source_path: &str) -> EmbeddedDesktop {
    EmbeddedDesktop {
        name: Some(entry.name.clone()).filter(|n| !n.is_empty()),
        comment: entry.comment.clone(),
        icon: entry.icon.clone(),
        exec: Some(entry.exec.clone()).filter(|e| !e.is_empty()),
        categories: entry.categories.clone(),
        terminal: entry.terminal,
        source_path: source_path.to_string(),
    }
}

/// Locate the best icon for the embedded desktop entry.
fn find_icon(
    fs: &backhand::FilesystemReader<'_>,
    desktop: Option<&EmbeddedDesktop>,
) -> Option<IconInfo> {
    let icon_name = desktop?.icon.as_ref()?;
    let wanted_stem = Path::new(icon_name)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())?;

    let mut candidates: Vec<&backhand::Node<backhand::SquashfsFileReader>> = fs
        .files()
        .filter(|n| matches!(n.inner, backhand::InnerNode::File(_)))
        .filter(|n| {
            let Some(ext) = n.fullpath.extension().and_then(|e| e.to_str()) else {
                return false;
            };
            let ext = ext.to_ascii_lowercase();
            if !matches!(ext.as_str(), "png" | "svg" | "svgz" | "xpm") {
                return false;
            }
            let stem = n
                .fullpath
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            stem == icon_name.as_str() || stem == wanted_stem
        })
        .collect();

    // Prefer root-level icons, then shortest paths.
    candidates.sort_by_key(|n| {
        let depth = n.fullpath.components().count();
        let at_root = n.fullpath.parent() == Some(Path::new("/"));
        (if at_root { 0 } else { 1 }, depth, n.fullpath.clone())
    });

    let node = candidates.first()?;
    let backhand::InnerNode::File(file) = &node.inner else {
        return None;
    };
    let size = file.file_len() as u64;
    if size > MAX_ICON_BYTES {
        return None;
    }
    let ext = node
        .fullpath
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("bin")
        .to_ascii_lowercase();
    let kind = match ext.as_str() {
        "png" => IconKind::Png,
        "svg" | "svgz" => IconKind::Svg,
        "xpm" => IconKind::Xpm,
        _ => IconKind::Other,
    };

    // Read the header to derive dimensions for PNGs.
    let (width, height) = if kind == IconKind::Png {
        read_node(fs, node, MAX_ICON_BYTES)
            .map(|b| png_dimensions(&b))
            .unwrap_or((None, None))
    } else {
        (None, None)
    };

    Some(IconInfo {
        member: node.fullpath.display().to_string(),
        kind,
        width,
        height,
        size,
    })
}

/// Extract a file from the embedded filesystem (used for icons).
///
/// The returned bytes are capped at `MAX_ICON_BYTES`.
pub fn read_member(path: &Path, offset: u64, member: &str) -> Result<Vec<u8>, InspectError> {
    let file = super::open_read(path)?;
    let fs = backhand::FilesystemReader::from_reader_with_offset(BufReader::new(file), offset)
        .map_err(|e| InspectError::malformed("appimage", format!("squashfs: {e}")))?;
    let target = Path::new(member);
    let node = fs
        .files()
        .find(|n| n.fullpath == target && matches!(n.inner, backhand::InnerNode::File(_)))
        .ok_or_else(|| InspectError::malformed("appimage", format!("no such member: {member}")))?;
    read_node(&fs, node, MAX_ICON_BYTES).map_err(|e| InspectError::malformed("appimage", e))
}

/// Read a squashfs node's contents under a byte cap.
fn read_node(
    fs: &backhand::FilesystemReader<'_>,
    node: &backhand::Node<backhand::SquashfsFileReader>,
    cap: u64,
) -> Result<Vec<u8>, String> {
    let backhand::InnerNode::File(file) = &node.inner else {
        return Err(format!("{} is not a regular file", node.fullpath.display()));
    };
    let len = file.file_len() as u64;
    if len > cap {
        return Err(format!("{} exceeds size limit", node.fullpath.display()));
    }
    let mut reader = fs.file(file).reader();
    let mut buf = Vec::with_capacity(len as usize);
    reader
        .by_ref()
        .take(cap + 1)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    if buf.len() as u64 > cap {
        return Err(format!("{} exceeds size limit", node.fullpath.display()));
    }
    Ok(buf)
}

/// Read width/height out of a PNG IHDR chunk.
fn png_dimensions(head: &[u8]) -> (Option<u32>, Option<u32>) {
    // 8-byte signature + IHDR length(4) + "IHDR"(4) + width(4) + height(4)
    if head.len() >= 24 && head[0..8] == [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a] {
        let width = u32::from_be_bytes(head[16..20].try_into().unwrap());
        let height = u32::from_be_bytes(head[20..24].try_into().unwrap());
        (Some(width), Some(height))
    } else {
        (None, None)
    }
}

// --- byte helpers ---------------------------------------------------------

fn read_exact(
    file: &mut File,
    offset: u64,
    buf: &mut [u8],
    path: &Path,
) -> Result<(), InspectError> {
    file.seek(SeekFrom::Start(offset))
        .and_then(|_| file.read_exact(buf))
        .map_err(|source| {
            if source.kind() == std::io::ErrorKind::UnexpectedEof {
                InspectError::malformed("appimage", "file truncated")
            } else {
                InspectError::Io {
                    path: path.to_path_buf(),
                    source,
                }
            }
        })
}

fn read_u16(buf: &[u8], off: usize, le: bool) -> u16 {
    let Some(bytes) = buf.get(off..off + 2) else {
        return 0;
    };
    let arr: [u8; 2] = bytes.try_into().unwrap();
    if le {
        u16::from_le_bytes(arr)
    } else {
        u16::from_be_bytes(arr)
    }
}

fn read_u32(buf: &[u8], off: usize, le: bool) -> u32 {
    let Some(bytes) = buf.get(off..off + 4) else {
        return 0;
    };
    let arr: [u8; 4] = bytes.try_into().unwrap();
    if le {
        u32::from_le_bytes(arr)
    } else {
        u32::from_be_bytes(arr)
    }
}

fn read_u64(buf: &[u8], off: usize, le: bool) -> u64 {
    let Some(bytes) = buf.get(off..off + 8) else {
        return 0;
    };
    let arr: [u8; 8] = bytes.try_into().unwrap();
    if le {
        u64::from_le_bytes(arr)
    } else {
        u64::from_be_bytes(arr)
    }
}

fn cstr_at(buf: &[u8], off: usize) -> Option<&str> {
    let rest = buf.get(off..)?;
    let end = rest.iter().position(|&b| b == 0)?;
    std::str::from_utf8(&rest[..end]).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_fixtures::{appimage_with, write_temp};
    use tempfile::tempdir;

    #[test]
    fn elf_parsing_reads_machine_and_sections() {
        let dir = tempdir().unwrap();
        let bytes = crate::test_fixtures::minimal_elf64(62, 4096, 8);
        let path = write_temp(&dir, "elf", &bytes);
        let elf = parse_elf(&path).unwrap();
        assert_eq!(elf.machine, 62);
        assert!(elf.is_64);
        assert!(elf.little_endian);
        assert!(elf.shoff.is_some());
    }

    #[test]
    fn rejects_non_elf() {
        let dir = tempdir().unwrap();
        let path = write_temp(&dir, "text", b"hello world, not an ELF");
        let err = parse_elf(&path).unwrap_err();
        assert!(err.to_string().contains("ELF magic"), "{err}");
    }

    #[test]
    fn appimage_probe_finds_embedded_squashfs() {
        let dir = tempdir().unwrap();
        let bytes = appimage_with(
            62,
            Some(
                "[Desktop Entry]\nType=Application\nName=Fixture App\nExec=/bin/true\nIcon=fixture\n",
            ),
            Some(("fixture.png", &png_bytes(64, 64))),
        );
        let path = write_temp(&dir, "fixture.AppImage", &bytes);
        let offset = find_squashfs_offset(&path).unwrap().unwrap();
        assert!(offset > 0);
        let sb = read_superblock(&path, offset).unwrap();
        assert_eq!(sb.major, 4);
        assert!(sb.compressor_name().is_some());
    }

    #[test]
    fn full_inspection_reads_desktop_and_icon() {
        let dir = tempdir().unwrap();
        let bytes = appimage_with(
            62,
            Some(
                "[Desktop Entry]\nType=Application\nName=Fixture App\n\
                 Comment=A test app\nExec=/bin/true\nIcon=fixture\nCategories=Utility;\n",
            ),
            Some(("fixture.png", &png_bytes(128, 128))),
        );
        let path = write_temp(&dir, "fixture.AppImage", &bytes);
        let mut warnings = Vec::new();
        let details = inspect(&path, &mut warnings).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        let desktop = details.desktop.unwrap();
        assert_eq!(desktop.name.as_deref(), Some("Fixture App"));
        assert_eq!(desktop.comment.as_deref(), Some("A test app"));
        let icon = details.icon.unwrap();
        assert_eq!(icon.kind, IconKind::Png);
        assert_eq!(icon.width, Some(128));
        assert_eq!(icon.height, Some(128));

        // Icon extraction round-trip.
        let raw = read_member(&path, details.squashfs_offset, &icon.member).unwrap();
        assert_eq!(raw, png_bytes(128, 128));
    }

    #[test]
    fn appimage_without_desktop_still_valid() {
        let dir = tempdir().unwrap();
        let bytes = appimage_with(62, None, None);
        let path = write_temp(&dir, "bare.AppImage", &bytes);
        let mut warnings = Vec::new();
        let details = inspect(&path, &mut warnings).unwrap();
        assert!(details.desktop.is_none());
        assert!(details.icon.is_none());

        let file = crate::security::validation::validate_package_file(&path).unwrap();
        let meta = details.to_metadata(&file);
        // Falls back to the file stem, clearly derived from the file name.
        assert_eq!(meta.name.as_deref(), Some("bare"));
    }

    #[test]
    fn foreign_arch_is_detected() {
        let dir = tempdir().unwrap();
        let bytes = appimage_with(183, None, None); // aarch64
        let path = write_temp(&dir, "arm.AppImage", &bytes);
        let mut warnings = Vec::new();
        let details = inspect(&path, &mut warnings).unwrap();
        assert_eq!(details.machine, Arch::Aarch64);
    }

    #[test]
    fn elf_without_squashfs_reports_no_filesystem() {
        let dir = tempdir().unwrap();
        let bytes = crate::test_fixtures::minimal_elf64(62, 0, 0);
        let path = write_temp(&dir, "plain", &bytes);
        let err = find_squashfs_offset(&path).unwrap();
        assert!(err.is_none());
    }

    /// Tiny valid PNG (1x1) scaled by re-writing IHDR dimensions only —
    /// enough for dimension parsing tests.
    fn png_bytes(w: u32, h: u32) -> Vec<u8> {
        let mut png = vec![
            0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, // signature
            0, 0, 0, 13, b'I', b'H', b'D', b'R', // IHDR header
        ];
        png.extend_from_slice(&w.to_be_bytes());
        png.extend_from_slice(&h.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0]); // bit depth, colour, etc.
        png.extend_from_slice(&[0, 0, 0, 0]); // CRC (not validated by us)
        png
    }
}
