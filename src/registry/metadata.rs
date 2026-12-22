use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::integration::{
    appimage::{IconPayload, slugify},
    desktop_entry,
};
use crate::package::appimage::{self, IconKind};
use crate::security::validation::limits::MAX_PACKAGE_BYTES;
use crate::system::architecture::{self, Arch};

use super::files::{IoAt, digest};
use super::{AppRecord, Candidate, RegistryError};

const MAX_DESKTOP: u64 = 32 * 1024;
const MAX_INODES: u32 = 250_000;
const MAX_NAME: usize = 128;
const MAX_ID: usize = 160;

#[derive(Debug)]
pub(super) struct Inspected {
    pub candidate: Candidate,
    pub details: appimage::AppImageDetails,
    pub name_key: Option<String>,
    pub comment: Option<String>,
    pub categories: Option<String>,
    pub terminal: bool,
    pub icon: Option<IconPayload>,
}

fn invalid(reason: impl Into<String>) -> RegistryError {
    RegistryError::Invalid(reason.into())
}

pub(super) fn inspect(
    path: &Path,
    source_path: PathBuf,
    size: u64,
    sha256: String,
) -> Result<Inspected, RegistryError> {
    let elf = appimage::parse_elf(path)?;
    let machine = if elf.machine == 21 && elf.little_endian {
        Arch::Ppc64le
    } else if matches!(elf.machine, 8 | 20) {
        Arch::Other(format!("elf-machine-{}", elf.machine))
    } else {
        architecture::from_elf_machine(elf.machine)
    };
    architecture::compatible(&architecture::host_arch(), &machine).map_err(invalid)?;
    if elf.is_64 != cfg!(target_pointer_width = "64")
        || elf.little_endian != cfg!(target_endian = "little")
    {
        return Err(invalid(
            "AppImage ELF class or byte order does not match this host",
        ));
    }
    let mut file = File::open(path).at(path)?;
    let mut header = [0; 24];
    file.read_exact(&mut header).at(path)?;
    let word = if elf.little_endian {
        u16::from_le_bytes
    } else {
        u16::from_be_bytes
    };
    if header[6] != 1
        || !matches!(word([header[16], header[17]]), 2 | 3)
        || (&header[8..10] == b"AI" && header[10] != 2)
    {
        return Err(invalid("not a Type-2 AppImage executable"));
    }
    let offset = appimage::find_squashfs_offset(path)?
        .ok_or_else(|| invalid("no embedded SquashFS filesystem found"))?;
    if offset < if elf.is_64 { 64 } else { 52 } {
        return Err(invalid("SquashFS payload overlaps the ELF header"));
    }
    appimage::read_superblock(path, offset)?;
    let mut count = [0; 4];
    file.seek(SeekFrom::Start(offset + 4)).at(path)?;
    file.read_exact(&mut count).at(path)?;
    if !(1..=MAX_INODES).contains(&u32::from_le_bytes(count)) {
        return Err(invalid("invalid or oversized SquashFS inode table"));
    }
    // The general inspector intentionally treats an unreadable filesystem as
    // a warning. Installation is stricter: require a readable payload first.
    let fs = backhand::FilesystemReader::from_reader_with_offset(BufReader::new(file), offset)
        .map_err(|e| invalid(format!("embedded SquashFS filesystem is not readable: {e}")))?;
    let mut warnings = Vec::new();
    let mut details = appimage::inspect(path, &mut warnings)?;
    details.machine = machine;
    // Use the existing desktop selection for presentation. Only a unique
    // root-level desktop entry or one in the canonical applications dir can
    // supply a replacement identity; nested helpers must not do so.
    let mut identity_entries = fs.files().filter(|node| {
        matches!(node.inner, backhand::InnerNode::File(_))
            && desktop_priority(&node.fullpath).is_some()
            && node.fullpath.extension().is_some_and(|s| s == "desktop")
    });
    let unique_entry = match identity_entries.next() {
        Some(first) => {
            let priority = desktop_priority(&first.fullpath);
            let best = identity_entries.fold(
                (first, priority, false),
                |(best, best_priority, tied), next| {
                    let priority = desktop_priority(&next.fullpath);
                    if priority < best_priority {
                        (next, priority, false)
                    } else {
                        (best, best_priority, tied || priority == best_priority)
                    }
                },
            );
            (!best.2).then_some(best.0)
        }
        None => None,
    };
    let mut desktop_id = None;
    let mut name_key = None;
    let mut version = None;
    let mut name = details
        .desktop
        .as_ref()
        .and_then(|d| d.name.as_deref())
        .and_then(|s| text(s, MAX_NAME));
    let mut comment = details
        .desktop
        .as_ref()
        .and_then(|d| d.comment.as_deref())
        .and_then(|s| text(s, 512));
    let mut categories = details
        .desktop
        .as_ref()
        .and_then(|d| d.categories.as_deref())
        .and_then(|s| text(s, 256));
    let mut terminal = details.desktop.as_ref().is_some_and(|d| d.terminal);
    if let Some(node) = unique_entry {
        if let Some(parsed) = read_member(&fs, node, MAX_DESKTOP)
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .and_then(|raw| desktop_entry::parse(&raw))
            .filter(|entry| entry.entry_type == "Application")
        {
            name = text(&parsed.name, MAX_NAME);
            name_key = name.as_deref().and_then(safe_name_key);
            comment = parsed.comment.as_deref().and_then(|s| text(s, 512));
            categories = parsed.categories.as_deref().and_then(|s| text(s, 256));
            terminal = parsed.terminal;
            desktop_id = node
                .fullpath
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|s| safe_desktop_id(s))
                .map(str::to_owned);
            version = ["X-AppImage-Version", "X-AppVersion"]
                .into_iter()
                .find_map(|key| {
                    parsed
                        .extra
                        .iter()
                        .find(|(k, _)| k == key)
                        .and_then(|(_, v)| text(v, MAX_NAME))
                });
        } else {
            warnings.push(
                "Embedded desktop identity is unavailable or exceeds the metadata limit".into(),
            );
        }
    }
    let icon = details.icon.as_ref().and_then(|icon| {
        if !matches!(icon.kind, IconKind::Png | IconKind::Svg | IconKind::Xpm) {
            return None;
        }
        let node = fs
            .files()
            .find(|node| node.fullpath == Path::new(&icon.member))?;
        let bytes = read_member(&fs, node, appimage::MAX_ICON_BYTES)?;
        (!bytes.is_empty()).then_some(IconPayload {
            bytes,
            kind: icon.kind,
            size: icon.width,
        })
    });
    let name = name
        .or_else(|| {
            source_path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| text(s, MAX_NAME))
        })
        .unwrap_or_else(|| "AppImage".into());
    Ok(Inspected {
        candidate: Candidate {
            name,
            desktop_id,
            version,
            sha256,
            size,
            source_path,
            warnings,
        },
        details,
        name_key,
        comment,
        categories,
        terminal,
        icon,
    })
}

fn desktop_priority(path: &Path) -> Option<u8> {
    match path.parent()?.to_str()? {
        "/" => Some(0),
        "/usr/share/applications" => Some(1),
        _ => None,
    }
}

fn read_member(
    fs: &backhand::FilesystemReader<'_>,
    node: &backhand::Node<backhand::SquashfsFileReader>,
    cap: u64,
) -> Option<Vec<u8>> {
    let backhand::InnerNode::File(file) = &node.inner else {
        return None;
    };
    if file.file_len() as u64 > cap {
        return None;
    }
    let mut buf = Vec::new();
    fs.file(file)
        .reader()
        .take(cap + 1)
        .read_to_end(&mut buf)
        .ok()?;
    (buf.len() as u64 <= cap).then_some(buf)
}

fn text(raw: &str, cap: usize) -> Option<String> {
    let raw = raw.trim();
    (!raw.is_empty() && raw.len() <= cap && !raw.contains(char::is_control)).then(|| raw.to_owned())
}

fn safe_desktop_id(id: &str) -> bool {
    let Some(stem) = id.strip_suffix(".desktop") else {
        return false;
    };
    if id.len() > MAX_ID || generic(stem) {
        return false;
    }
    stem.split('.').all(|part| {
        part.as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
            && part
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    })
}

fn generic(value: &str) -> bool {
    matches!(
        value.to_ascii_lowercase().as_str(),
        "app"
            | "appimage"
            | "application"
            | "default"
            | "desktop"
            | "launcher"
            | "main"
            | "unknown"
    )
}

fn safe_name_key(name: &str) -> Option<String> {
    let key = name.to_ascii_lowercase();
    (!generic(&key)
        && name.len() >= 3
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b' ' | b'-' | b'_' | b'.'))
        && !name.contains("  "))
    .then_some(key)
}

pub(super) fn valid_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

pub(super) fn valid_id(value: &str) -> bool {
    let Some(suffix) = value.strip_prefix("di-ai-") else {
        return false;
    };
    let Some((label, hash)) = suffix.rsplit_once('-') else {
        return false;
    };
    !label.is_empty()
        && label.len() <= 32
        && slugify(label) == label
        && hash.len() == 24
        && hash
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn identity_id(name: &str, desktop: Option<&str>, name_key: Option<&str>, sha256: &str) -> String {
    let (kind, identity) = if let Some(id) = desktop {
        ("desktop", id)
    } else if let Some(key) = name_key {
        ("name", key)
    } else {
        ("bytes", sha256)
    };
    let label = slugify(
        desktop
            .and_then(|d| d.strip_suffix(".desktop"))
            .or(name_key)
            .unwrap_or(name),
    );
    let label = label[..label.len().min(32)].trim_end_matches('-');
    let hash = digest(format!("{kind}:{identity}").as_bytes());
    format!("di-ai-{label}-{}", &hash[..24])
}

pub(super) fn id_for(image: &Inspected) -> String {
    identity_id(
        &image.candidate.name,
        image.candidate.desktop_id.as_deref(),
        image.name_key.as_deref(),
        &image.candidate.sha256,
    )
}

pub(super) fn valid_record_identity(record: &AppRecord) -> bool {
    text(&record.name, MAX_NAME).as_ref() == Some(&record.name)
        && record.desktop_id.as_deref().is_none_or(safe_desktop_id)
        && record
            .name_key
            .as_ref()
            .is_none_or(|key| safe_name_key(&record.name).as_ref() == Some(key))
        && record.id
            == identity_id(
                &record.name,
                record.desktop_id.as_deref(),
                record.name_key.as_deref(),
                &record.current.sha256,
            )
        && std::iter::once(&record.current)
            .chain(record.previous.as_ref())
            .all(|v| {
                (1..=MAX_PACKAGE_BYTES).contains(&v.size)
                    && v.version
                        .as_ref()
                        .is_none_or(|ver| text(ver, MAX_NAME).as_ref() == Some(ver))
            })
}

/// Escape a single executable path, not an arbitrary desktop Exec command.
/// The desktop renderer applies the separate desktop-entry value escapes.
pub(super) fn exec(path: &Path) -> Result<String, RegistryError> {
    let text = path
        .to_str()
        .filter(|path| !path.contains(char::is_control))
        .ok_or_else(|| RegistryError::UnsafePath(path.into()))?;
    if !text
        .bytes()
        .any(|c| c.is_ascii_whitespace() || b"\"'\\><~|&;$*?#()`%".contains(&c))
    {
        return Ok(text.into());
    }
    let mut escaped = String::from("\"");
    for c in text.chars() {
        match c {
            '%' => escaped.push('%'),
            '"' | '`' | '$' | '\\' => escaped.push('\\'),
            _ => (),
        }
        escaped.push(c);
    }
    escaped.push('"');
    Ok(escaped)
}
