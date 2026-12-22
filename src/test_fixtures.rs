//! Synthetic package fixtures for tests.
//!
//! These builders construct *structurally valid* packages entirely in
//! memory so the test suite can exercise every parser without network
//! access, root privileges, or real third-party packages. The module is
//! `#[doc(hidden)]` because it is part of the public surface only for the
//! integration tests in `tests/`.

use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};

/// Write `bytes` into `dir/name` and return the path.
pub fn write_temp(dir: impl AsRef<Path>, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.as_ref().join(name);
    std::fs::write(&path, bytes).expect("write fixture");
    path
}

// ---------------------------------------------------------------------------
// DEB
// ---------------------------------------------------------------------------

/// Build a gzip-compressed tar containing a single `./control` file.
pub fn control_tar_gz(control: &str) -> Result<Vec<u8>, String> {
    let mut builder = tar::Builder::new(Vec::new());
    append_tar_file(&mut builder, "./control", control.as_bytes())?;
    let tarred = builder.into_inner().map_err(|e| e.to_string())?;
    gzip(&tarred)
}

/// Build a structurally valid `.deb`.
pub fn deb_with_control(control: &str, data: &str) -> Result<Vec<u8>, String> {
    let control_tar = control_tar_gz(control)?;

    let mut data_builder = tar::Builder::new(Vec::new());
    append_tar_file(
        &mut data_builder,
        "./usr/share/doc/pkg/readme",
        data.as_bytes(),
    )?;
    let data_tarred = data_builder.into_inner().map_err(|e| e.to_string())?;
    let data_tar = gzip(&data_tarred)?;

    let mut builder = ar::Builder::new(Vec::new());
    builder
        .append(&ar::Header::new("debian-binary".into(), 4), &b"2.0\n"[..])
        .map_err(|e| e.to_string())?;
    builder
        .append(
            &ar::Header::new("control.tar.gz".into(), control_tar.len() as u64),
            &control_tar[..],
        )
        .map_err(|e| e.to_string())?;
    builder
        .append(
            &ar::Header::new("data.tar.gz".into(), data_tar.len() as u64),
            &data_tar[..],
        )
        .map_err(|e| e.to_string())?;
    builder.into_inner().map_err(|e| e.to_string())
}

fn append_tar_file(
    builder: &mut tar::Builder<Vec<u8>>,
    path: &str,
    data: &[u8],
) -> Result<(), String> {
    let mut header = tar::Header::new_gnu();
    header.set_path(path).map_err(|e| e.to_string())?;
    header.set_size(data.len() as u64);
    header.set_mode(0o644);
    header.set_mtime(0);
    header.set_entry_type(tar::EntryType::Regular);
    header.set_cksum();
    builder.append(&header, data).map_err(|e| e.to_string())
}

fn gzip(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(data).map_err(|e| e.to_string())?;
    encoder.finish().map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// RPM
// ---------------------------------------------------------------------------

/// Value variant for RPM fixture tags.
#[derive(Clone, Copy)]
pub enum RpmTagVal<'a> {
    Str(&'a str),
    Int32(u32),
    Int64(u64),
}

impl<'a> From<&'a str> for RpmTagVal<'a> {
    fn from(v: &'a str) -> Self {
        RpmTagVal::Str(v)
    }
}

impl From<u32> for RpmTagVal<'_> {
    fn from(v: u32) -> Self {
        RpmTagVal::Int32(v)
    }
}

impl From<u64> for RpmTagVal<'_> {
    fn from(v: u64) -> Self {
        RpmTagVal::Int64(v)
    }
}

/// Build a structurally valid RPM: lead + empty signature header + main
/// header + dummy payload.
pub fn rpm_with_tags<'a, V: Into<RpmTagVal<'a>> + Copy>(tags: &[(u32, V)]) -> Vec<u8> {
    let mut out = Vec::new();

    // Lead: magic, version 3, then zeros (96 bytes total).
    out.extend_from_slice(&[0xed, 0xab, 0xee, 0xbd, 3]);
    out.resize(96, 0);

    // Signature header: intentionally empty (16 bytes).
    out.extend_from_slice(&build_header(&[]));

    // 96 + 16 = 112, already 8-byte aligned → no padding.

    // Main header.
    let converted: Vec<(u32, RpmTagVal<'_>)> =
        tags.iter().map(|(t, v)| (*t, (*v).into())).collect();
    out.extend_from_slice(&build_header(&converted));
    out.extend_from_slice(b"fake cpio payload");
    out
}

fn build_header(entries: &[(u32, RpmTagVal<'_>)]) -> Vec<u8> {
    let mut store: Vec<u8> = Vec::new();
    let mut index: Vec<(u32, u32, u32, u32)> = Vec::new();

    for (tag, value) in entries {
        match value {
            RpmTagVal::Str(s) => {
                let offset = store.len() as u32;
                store.extend_from_slice(s.as_bytes());
                store.push(0);
                index.push((*tag, 6, offset, 1)); // RPM_STRING_TYPE
            }
            RpmTagVal::Int32(v) => {
                while !store.len().is_multiple_of(4) {
                    store.push(0);
                }
                let offset = store.len() as u32;
                store.extend_from_slice(&v.to_be_bytes());
                index.push((*tag, 4, offset, 1)); // RPM_INT32_TYPE
            }
            RpmTagVal::Int64(v) => {
                while !store.len().is_multiple_of(8) {
                    store.push(0);
                }
                let offset = store.len() as u32;
                store.extend_from_slice(&v.to_be_bytes());
                index.push((*tag, 5, offset, 1)); // RPM_INT64_TYPE
            }
        }
    }

    let mut out = Vec::new();
    out.extend_from_slice(&[0x8e, 0xad, 0xe8, 0x01]); // magic + version
    out.extend_from_slice(&[0u8; 4]); // reserved
    out.extend_from_slice(&(index.len() as u32).to_be_bytes());
    out.extend_from_slice(&(store.len() as u32).to_be_bytes());
    for (tag, typ, offset, count) in index {
        out.extend_from_slice(&tag.to_be_bytes());
        out.extend_from_slice(&typ.to_be_bytes());
        out.extend_from_slice(&offset.to_be_bytes());
        out.extend_from_slice(&count.to_be_bytes());
    }
    out.extend_from_slice(&store);
    out
}

// ---------------------------------------------------------------------------
// Arch packages
// ---------------------------------------------------------------------------

/// Build a structurally valid `.pkg.tar.zst`.
pub fn arch_pkg_with_pkginfo(pkginfo: &str) -> Result<Vec<u8>, String> {
    let mut builder = tar::Builder::new(Vec::new());
    append_tar_file(&mut builder, ".PKGINFO", pkginfo.as_bytes())?;
    let tarred = builder.into_inner().map_err(|e| e.to_string())?;

    let mut encoder = zstd::stream::Encoder::new(Vec::new(), 3).map_err(|e| e.to_string())?;
    encoder.write_all(&tarred).map_err(|e| e.to_string())?;
    encoder.finish().map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// ELF / AppImage
// ---------------------------------------------------------------------------

/// Minimal 64-bit little-endian ELF header (no sections).
pub fn minimal_elf64(machine: u16, shoff: u64, shnum: u16) -> Vec<u8> {
    elf64_header(machine, shoff, shnum, 0)
}

fn elf64_header(machine: u16, shoff: u64, shnum: u16, shstrndx: u16) -> Vec<u8> {
    let mut elf = vec![0u8; 64];
    elf[0..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
    elf[4] = 2; // ELFCLASS64
    elf[5] = 1; // ELFDATA2LSB
    elf[6] = 1; // EV_CURRENT
    elf[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    elf[18..20].copy_from_slice(&machine.to_le_bytes());
    elf[20..24].copy_from_slice(&1u32.to_le_bytes()); // e_version
    elf[40..48].copy_from_slice(&shoff.to_le_bytes());
    elf[52..54].copy_from_slice(&64u16.to_le_bytes()); // e_ehsize
    elf[58..60].copy_from_slice(&64u16.to_le_bytes()); // e_shentsize
    elf[60..62].copy_from_slice(&shnum.to_le_bytes());
    elf[62..64].copy_from_slice(&shstrndx.to_le_bytes());
    elf
}

/// Offset at which the fixture places its squashfs payload.
pub const FIXTURE_SQUASHFS_OFFSET: u64 = 4096;

/// Build a synthetic Type-2 AppImage: a minimal ELF64 with a `.fs_offset`
/// section pointing at a real SquashFS image created with `backhand`.
///
/// * `machine` — ELF e_machine (62 = x86_64, 183 = aarch64, …).
/// * `desktop` — optional desktop entry stored as `/app.desktop`.
/// * `icon` — optional `(file_name, contents)` stored at the image root.
pub fn appimage_with(machine: u16, desktop: Option<&str>, icon: Option<(&str, &[u8])>) -> Vec<u8> {
    let mut writer = backhand::FilesystemWriter::default();
    if let Some(contents) = desktop {
        writer
            .push_file(
                contents.as_bytes(),
                "/app.desktop",
                backhand::NodeHeader::default(),
            )
            .expect("push desktop fixture");
    }
    if let Some((name, data)) = icon {
        writer
            .push_file(data, format!("/{name}"), backhand::NodeHeader::default())
            .expect("push icon fixture");
    }

    let mut cursor = Cursor::new(Vec::new());
    writer.write(&mut cursor).expect("write squashfs fixture");
    let squashfs = cursor.into_inner();

    // Section layout inside the ELF:
    //   0   .. 64    ELF header
    //   64  .. 72    .fs_offset content (u64 LE)
    //   72  .. 94    .shstrtab content
    //   96  .. 288   3 section headers (64 bytes each)
    let shstrtab: &[u8] = b"\0.shstrtab\0.fs_offset\0";
    let fs_offset_content = FIXTURE_SQUASHFS_OFFSET.to_le_bytes();

    let mut elf = elf64_header(machine, 96, 3, 1);
    elf.extend_from_slice(&fs_offset_content);
    debug_assert_eq!(elf.len(), 72);
    elf.extend_from_slice(shstrtab);
    debug_assert_eq!(elf.len(), 94);
    elf.resize(96, 0);

    // Section 0: NULL.
    elf.extend_from_slice(&[0u8; 64]);

    // Section 1: .shstrtab (name at offset 1, content at 72).
    let mut sh = section_header(1, 3, 72, shstrtab.len() as u64);
    elf.append(&mut sh);

    // Section 2: .fs_offset (name at offset 11, content at 64, 8 bytes).
    let mut sh = section_header(11, 1, 64, 8);
    elf.append(&mut sh);
    debug_assert_eq!(elf.len(), 288);

    // Pad to the squashfs offset and append the filesystem.
    elf.resize(FIXTURE_SQUASHFS_OFFSET as usize, 0);
    elf.extend_from_slice(&squashfs);
    elf
}

fn section_header(sh_name: u32, sh_type: u32, sh_offset: u64, sh_size: u64) -> Vec<u8> {
    let mut sh = vec![0u8; 64];
    sh[0..4].copy_from_slice(&sh_name.to_le_bytes());
    sh[4..8].copy_from_slice(&sh_type.to_le_bytes());
    sh[24..32].copy_from_slice(&sh_offset.to_le_bytes());
    sh[32..40].copy_from_slice(&sh_size.to_le_bytes());
    sh
}
