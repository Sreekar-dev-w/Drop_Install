//! Bounded, in-memory archive reading for inspection.
//!
//! DropInstall **never extracts archives to disk** during inspection: member
//! contents are read into memory under strict limits, which removes whole
//! classes of extraction attacks (zip bombs, traversal, symlink escapes,
//! device nodes). Anything written to disk is written by explicit, audited
//! code paths (AppImage integration), not by generic extraction.

use std::io::Read;

use thiserror::Error;

use crate::security::path_safety::sanitize_archive_member;
use crate::security::validation::limits;

#[derive(Debug, Error)]
pub enum ArchiveError {
    #[error("archive is malformed: {0}")]
    Malformed(String),
    #[error("archive exceeds inspection limits ({0})")]
    TooLarge(&'static str),
}

/// Read one regular-file member from an uncompressed tar stream.
///
/// * `wanted` — candidate member names (exact match after normalisation;
///   leading `./` variants are accepted automatically).
/// * Members are scanned in order; scanning stops after
///   [`limits::MAX_SCAN_ENTRIES`] entries or
///   [`limits::MAX_SNIFF_BYTES`] decompressed bytes.
/// * The returned member is capped at [`limits::MAX_MEMBER_BYTES`].
///
/// Returns `Ok(None)` when the member does not exist or the archive ends
/// before reaching it within the limits.
pub fn read_tar_member<R: Read>(
    reader: R,
    wanted: &[&str],
) -> Result<Option<Vec<u8>>, ArchiveError> {
    let normalised_wanted: Vec<String> = wanted
        .iter()
        .map(|w| {
            w.trim_start_matches("./")
                .trim_start_matches('/')
                .to_string()
        })
        .collect();

    let capped = reader.take(limits::MAX_SNIFF_BYTES.saturating_add(1));
    let mut archive = tar::Archive::new(capped);
    let entries = archive
        .entries()
        .map_err(|e| ArchiveError::Malformed(e.to_string()))?;

    let mut scanned = 0usize;
    for entry in entries {
        scanned += 1;
        if scanned > limits::MAX_SCAN_ENTRIES {
            return Err(ArchiveError::TooLarge("too many entries"));
        }
        let mut entry = entry.map_err(|e| ArchiveError::Malformed(e.to_string()))?;
        let path = entry
            .path()
            .map_err(|e| ArchiveError::Malformed(e.to_string()))?
            .to_string_lossy()
            .into_owned();
        let Some(sanitised) = sanitize_archive_member(&path) else {
            // Unsafe name: skip it entirely (never materialised anyway).
            continue;
        };
        let name = sanitised.to_string_lossy().into_owned();
        if normalised_wanted.contains(&name) {
            if !entry.header().entry_type().is_file() {
                // Wanted name exists but is not a regular file.
                return Ok(None);
            }
            let size = entry
                .header()
                .size()
                .map_err(|e| ArchiveError::Malformed(e.to_string()))?;
            if size > limits::MAX_MEMBER_BYTES {
                return Err(ArchiveError::TooLarge("member too large"));
            }
            let mut buf = Vec::with_capacity(size as usize);
            entry
                .by_ref()
                .take(limits::MAX_MEMBER_BYTES + 1)
                .read_to_end(&mut buf)
                .map_err(|e| ArchiveError::Malformed(e.to_string()))?;
            if buf.len() as u64 > limits::MAX_MEMBER_BYTES {
                return Err(ArchiveError::TooLarge("member too large"));
            }
            return Ok(Some(buf));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn tar_with(entries: &[(&str, &[u8], bool)]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (name, data, is_file) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_path(name).unwrap();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_mtime(0);
            if *is_file {
                header.set_entry_type(tar::EntryType::Regular);
            } else {
                header.set_entry_type(tar::EntryType::Symlink);
                header.set_link_name("target").unwrap();
            }
            header.set_cksum();
            if *is_file {
                builder.append(&header, Cursor::new(*data)).unwrap();
            } else {
                builder.append(&header, Cursor::new(Vec::new())).unwrap();
            }
        }
        builder.into_inner().unwrap()
    }

    #[test]
    fn reads_wanted_member() {
        let data = tar_with(&[("./control", b"Package: test\n", true)]);
        let got = read_tar_member(Cursor::new(data), &["control"]).unwrap();
        assert_eq!(got.unwrap(), b"Package: test\n");
    }

    #[test]
    fn missing_member_returns_none() {
        let data = tar_with(&[("./other", b"x", true)]);
        assert!(
            read_tar_member(Cursor::new(data), &["control"])
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn non_file_member_returns_none() {
        let data = tar_with(&[("control", b"", false)]);
        assert!(
            read_tar_member(Cursor::new(data), &["control"])
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn malformed_tar_errors() {
        // Not a tar stream at all: header checksum validation must fail.
        let err = read_tar_member(Cursor::new(vec![b'A'; 2048]), &["x"]).unwrap_err();
        assert!(matches!(err, ArchiveError::Malformed(_)), "got {err:?}");
    }

    #[test]
    fn traversal_member_names_are_skipped() {
        // tar-rs refuses to *write* `..` names through `set_path`, so craft
        // the raw header bytes to simulate a hostile archive.
        let mut header = tar::Header::new_gnu();
        header.set_size(4);
        header.set_mode(0o644);
        header.set_entry_type(tar::EntryType::Regular);
        let name = b"../../etc/passwd";
        header.as_old_mut().name[..name.len()].copy_from_slice(name);
        header.set_cksum();
        let mut builder = tar::Builder::new(Vec::new());
        builder
            .append(&header, Cursor::new(b"evil".to_vec()))
            .unwrap();
        let data = builder.into_inner().unwrap();
        assert!(
            read_tar_member(Cursor::new(data), &["etc/passwd"])
                .unwrap()
                .is_none(),
            "traversal member must never be readable as a wanted member"
        );
    }

    #[test]
    fn oversized_member_rejected() {
        // Build a tar claiming a huge size without providing the data.
        let mut header = tar::Header::new_gnu();
        header.set_path("big").unwrap();
        header.set_size(limits::MAX_MEMBER_BYTES + 1);
        header.set_mode(0o644);
        header.set_entry_type(tar::EntryType::Regular);
        header.set_cksum();
        let mut builder = tar::Builder::new(Vec::new());
        builder.append(&header, Cursor::new(Vec::new())).unwrap();
        let data = builder.into_inner().unwrap();
        match read_tar_member(Cursor::new(data), &["big"]) {
            Err(ArchiveError::TooLarge(_)) | Err(ArchiveError::Malformed(_)) => {}
            other => panic!("expected limit error, got {other:?}"),
        }
    }
}
