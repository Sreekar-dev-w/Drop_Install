//! Read-only inspection of Flatpak references and standalone application bundles.
//!
//! The bundle wire types come from OSTree's `ostree-repo-static-delta-private.h`.
//! GLib (already a GTK dependency) checks the serialized GVariant framing;
//! policy checks below restrict which parts of that format we accept.

use std::collections::{BTreeMap, HashSet};
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use gtk::glib::variant::ToVariant;
use gtk::glib::{self, Bytes, Checksum, ChecksumType, Variant, VariantTy};

use super::{InspectError, PackageFormat, PackageMetadata};
use crate::system::architecture::Arch;

const REF_HEADER: &str = "[Flatpak Ref]";
const MAX_REF_BYTES: usize = 64 * 1024;
const MAX_BUNDLE_BYTES: usize = 128 * 1024 * 1024;
const MAX_PART_BYTES: usize = 64 * 1024 * 1024;
const MAX_UNPACKED_BYTES: u64 = 512 * 1024 * 1024;
const MAX_PARTS: usize = 128;
const MAX_OBJECTS: usize = 100_000;
const BUNDLE_MAGIC: u32 = 0xe5890001;
const SUPERBLOCK: &str = "(a{sv}tayay(a{sv}aya(say)sstayay)aya(uayttay)a(yaytt))";
const DELTA_PART: &str = "(a(uuu)aa(ayay)ayay)";

pub(crate) struct FlatpakInput {
    /// The exact approved content for the command, not the source path.
    pub(crate) content: Bytes,
    pub(crate) metadata: PackageMetadata,
    pub(crate) warnings: Vec<String>,
}

impl FlatpakInput {
    pub(crate) fn into_metadata(self, warnings: &mut Vec<String>) -> PackageMetadata {
        warnings.extend(self.warnings);
        self.metadata
    }
}

pub(crate) fn looks_like_ref(head: &[u8]) -> bool {
    for line in head.split(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if !line.is_empty() && !line.starts_with(b"#") {
            return line == REF_HEADER.as_bytes();
        }
    }
    false
}

pub(crate) fn looks_like_bundle(head: &[u8]) -> bool {
    head.starts_with(b"flatpak\0")
        && head.get(8..12).is_some_and(|magic| {
            magic == BUNDLE_MAGIC.to_le_bytes() || magic == BUNDLE_MAGIC.to_be_bytes()
        })
}

pub(crate) fn read(path: &Path, format: PackageFormat) -> Result<FlatpakInput, InspectError> {
    let max = match format {
        PackageFormat::FlatpakRef => MAX_REF_BYTES,
        PackageFormat::FlatpakBundle => MAX_BUNDLE_BYTES,
        _ => return Err(InspectError::Unsupported("not a Flatpak format".into())),
    };
    let io = |source| InspectError::Io {
        path: path.to_path_buf(),
        source,
    };
    // No symlinks or blocking FIFOs if the canonical path has changed since sniffing.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(io)?;
    let metadata = file.metadata().map_err(io)?;
    if !metadata.is_file() || metadata.len() > max as u64 {
        return Err(InspectError::malformed(
            format.label(),
            "not a regular file within the size limit",
        ));
    }
    let mut data = Vec::new();
    file.take(max as u64 + 1)
        .read_to_end(&mut data)
        .map_err(io)?;
    if data.len() > max {
        return Err(InspectError::malformed(
            format.label(),
            "input exceeds size limit",
        ));
    }
    match format {
        PackageFormat::FlatpakRef => parse_ref(&data),
        PackageFormat::FlatpakBundle => parse_bundle(Bytes::from_owned(data)),
        _ => unreachable!(),
    }
}

/// A conservative subset of Flatpak app IDs. The last component may contain
/// hyphens; no wildcards, selectors, or option-like IDs are accepted.
pub(crate) fn valid_id(id: &str) -> bool {
    let mut pieces = id.split('.').peekable();
    let mut count = 0;
    if id.len() > 255 {
        return false;
    }
    while let Some(piece) = pieces.next() {
        count += 1;
        let last = pieces.peek().is_none();
        let mut chars = piece.bytes();
        if !chars
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
            || !chars.all(|b| b.is_ascii_alphanumeric() || b == b'_' || (last && b == b'-'))
        {
            return false;
        }
    }
    count >= 3
}

fn valid_branch(branch: &str) -> bool {
    !branch.is_empty()
        && branch.len() <= 255
        && !branch.starts_with(['.', '-'])
        && branch
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

pub(crate) fn app_ref(reference: &str) -> Option<(&str, &str, &str)> {
    let mut segments = reference.strip_prefix("app/")?.split('/');
    let (id, arch, branch) = (segments.next()?, segments.next()?, segments.next()?);
    (segments.next().is_none()
        && valid_id(id)
        && valid_branch(branch)
        && !arch.is_empty()
        && arch.len() <= 32
        && arch.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
    .then_some((id, arch, branch))
}

pub(crate) fn architecture(raw: &str) -> Arch {
    match raw {
        "x86_64" => Arch::X86_64,
        "i386" => Arch::X86,
        "aarch64" => Arch::Aarch64,
        "arm" => Arch::Armv7,
        "riscv64" => Arch::Riscv64,
        "ppc64le" => Arch::Ppc64le,
        "ppc64" => Arch::Ppc64,
        "s390x" => Arch::S390x,
        "loongarch64" => Arch::Loong64,
        other => Arch::Other(format!("flatpak-{other}")),
    }
}

fn https_url(value: &str) -> bool {
    // Disallow encoded authority, credentials, query/fragment, whitespace and
    // parser-dependent spellings. Restrict paths to static repository paths.
    let Some(rest) = value.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split('/').next().unwrap_or_default();
    value.len() <= 2048
        && !host.is_empty()
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~:/[]".contains(&b))
        && glib::Uri::parse(value, glib::UriFlags::NONE).is_ok_and(|uri| {
            uri.host().is_some_and(|host| !host.is_empty()) && uri.userinfo().is_none()
        })
}

fn digest(bytes: &[u8]) -> String {
    glib::compute_checksum_for_data(glib::ChecksumType::Sha256, bytes)
        .expect("GLib supports SHA-256")
        .into()
}

fn parse_ref(data: &[u8]) -> Result<FlatpakInput, InspectError> {
    let malformed = |detail| InspectError::malformed("Flatpak reference", detail);
    if data.len() > MAX_REF_BYTES {
        return Err(malformed("reference exceeds size limit"));
    }
    let text = std::str::from_utf8(data).map_err(|_| malformed("reference is not UTF-8"))?;
    let mut fields = BTreeMap::new();
    let mut has_header = false;
    for (index, line) in text.split_terminator('\n').enumerate() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if index >= 128 || line.chars().any(char::is_control) {
            return Err(malformed("too many lines or a control character"));
        }
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if !has_header && line == REF_HEADER {
            has_header = true;
            continue;
        }
        if !has_header {
            return Err(malformed("missing [Flatpak Ref] header"));
        }
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| malformed("expected key=value"))?;
        if !matches!(
            key,
            "Version"
                | "Name"
                | "Branch"
                | "Url"
                | "IsRuntime"
                | "GPGKey"
                | "Title"
                | "Comment"
                | "Description"
                | "Homepage"
                | "Icon"
                | "RuntimeRepo"
                | "SuggestRemoteName"
        ) {
            return Err(malformed("unsupported field or extra group"));
        }
        let limit = if key == "GPGKey" { 48 * 1024 } else { 2048 };
        if value.is_empty() || value.len() > limit || value != value.trim() || value.contains('\\')
        {
            return Err(malformed("empty, escaped, or oversized field"));
        }
        if fields.insert(key, value).is_some() {
            return Err(malformed("duplicate field"));
        }
    }
    if fields.get("Version").is_some_and(|v| *v != "1") {
        return Err(malformed("unsupported reference version"));
    }
    if fields.get("IsRuntime").is_some_and(|v| *v != "false") {
        return Err(malformed(
            "only application references are supported (IsRuntime=false)",
        ));
    }
    let id = fields
        .get("Name")
        .filter(|v| valid_id(v))
        .ok_or_else(|| malformed("invalid application ID"))?;
    let branch = fields.get("Branch").copied().unwrap_or("master");
    if !valid_branch(branch) {
        return Err(malformed("invalid branch"));
    }
    let url = fields
        .get("Url")
        .filter(|v| https_url(v))
        .ok_or_else(|| malformed("repository URL must be HTTPS without credentials"))?;
    for field in ["RuntimeRepo", "Homepage", "Icon"] {
        if fields.get(field).is_some_and(|v| !https_url(v)) {
            return Err(malformed("optional URLs must be HTTPS without credentials"));
        }
    }
    let key = fields
        .get("GPGKey")
        .ok_or_else(|| malformed("a repository GPG key is required"))?;
    let decoded = glib::base64_decode(key);
    if decoded.len() < 10 || glib::base64_encode(&decoded).as_str() != *key {
        return Err(malformed("invalid repository GPG key encoding"));
    }
    // No escaped fields, display-only metadata, runtime-repo descriptors, or
    // remote-name hints are passed to Flatpak's more permissive keyfile parser.
    let approved = format!(
        "{REF_HEADER}\nVersion=1\nName={id}\nBranch={branch}\nUrl={url}\nIsRuntime=false\nGPGKey={key}\n"
    );
    let mut metadata = PackageMetadata::empty();
    metadata.name = Some((*id).to_owned());
    metadata.description = fields
        .get("Description")
        .or_else(|| fields.get("Comment"))
        .map(|v| (*v).to_owned());
    metadata.homepage = fields.get("Homepage").map(|v| (*v).to_owned());
    metadata.push_extra("Branch", Some(branch.into()));
    metadata.push_extra("Repository", Some((*url).into()));
    metadata.push_extra("Source file SHA-256", Some(digest(data)));
    let mut warnings = vec![
        "The repository key comes from this reference and is not independently verified. Flatpak may reuse a configured remote for this URL. Install only from a publisher you trust."
            .into(),
    ];
    if fields.contains_key("RuntimeRepo") {
        warnings.push("The suggested runtime repository is not added; dependencies must come from configured remotes.".into());
    }
    Ok(FlatpakInput {
        content: Bytes::from_owned(approved),
        metadata,
        warnings,
    })
}

fn bundle_error(detail: impl Into<String>) -> InspectError {
    InspectError::malformed("Flatpak bundle", detail)
}

fn checked_variant(bytes: &Bytes, wire_type: &str) -> Result<Variant, InspectError> {
    let ty = VariantTy::new(wire_type).expect("constant GVariant wire type");
    let value = Variant::from_bytes_with_type(bytes, ty);
    if !value.is_normal_form() {
        return Err(bundle_error("invalid OSTree GVariant framing"));
    }
    Ok(value)
}

fn byte_array(value: &Variant) -> Result<&[u8], InspectError> {
    value
        .fixed_array::<u8>()
        .map_err(|_| bundle_error("expected OSTree byte array"))
}

fn dict(value: &Variant, limit: usize) -> Result<BTreeMap<String, Variant>, InspectError> {
    if value.n_children() > limit {
        return Err(bundle_error("too many OSTree metadata entries"));
    }
    let mut result = BTreeMap::new();
    for entry in value.iter() {
        let key = entry.child_value(0);
        let key = key
            .str()
            .filter(|v| !v.is_empty() && v.len() <= 256)
            .ok_or_else(|| bundle_error("invalid OSTree metadata key"))?;
        let field = entry
            .child_value(1)
            .as_variant()
            .ok_or_else(|| bundle_error("invalid OSTree metadata value"))?;
        if result.insert(key.to_owned(), field).is_some() {
            return Err(bundle_error("duplicate OSTree metadata key"));
        }
    }
    Ok(result)
}

fn part_prefix(checksum: &[u8]) -> String {
    let encoded = glib::base64_encode(checksum).replace('/', "_");
    let encoded = encoded.trim_end_matches('=');
    format!("deltas/{}/{}/", &encoded[..2], &encoded[2..])
}

fn parse_bundle(content: Bytes) -> Result<FlatpakInput, InspectError> {
    if content.len() > MAX_BUNDLE_BYTES || !looks_like_bundle(&content) {
        return Err(bundle_error(
            "unknown bundle header or bundle exceeds 128 MiB",
        ));
    }
    let delta = checked_variant(&content, SUPERBLOCK)?;
    let from = delta.child_value(2);
    if !byte_array(&from)?.is_empty()
        || delta.child_value(5).size() != 0
        || delta.child_value(7).n_children() != 0
    {
        return Err(InspectError::Unsupported(
            "only standalone Flatpak bundles with inline parts are supported".into(),
        ));
    }
    let to = delta.child_value(3);
    let target = byte_array(&to)?;
    let commit = delta.child_value(4);
    if !matches_digest(target, &[commit.data()]) {
        return Err(bundle_error(
            "OSTree target does not match the bundled commit",
        ));
    }
    if !matches!(commit.child_value(1).size(), 0 | 32)
        || commit.child_value(6).size() != 32
        || commit.child_value(7).size() != 32
        || commit.size() > 1024 * 1024
    {
        return Err(bundle_error("invalid OSTree commit structure"));
    }
    let commit_fields = dict(&commit.child_value(0), 256)?;
    if commit_fields.contains_key("xa.extra-data-sources") {
        return Err(InspectError::Unsupported(
            "bundles that download extra data are not supported".into(),
        ));
    }
    let mut fields = dict(&delta.child_value(0), MAX_PARTS + 32)?;
    let little = match fields
        .remove("ostree.endianness")
        .and_then(|v| v.get::<u8>())
    {
        Some(b'l') => true,
        Some(b'B') => false,
        _ => return Err(bundle_error("unknown OSTree byte order")),
    };
    let native = little == cfg!(target_endian = "little");
    let magic = fields.remove("flatpak").and_then(|v| v.get::<u32>());
    if magic.map(|v| if native { v } else { v.swap_bytes() }) != Some(BUNDLE_MAGIC) {
        return Err(bundle_error("wrong Flatpak bundle version"));
    }
    let reference = fields
        .remove("ref")
        .ok_or_else(|| bundle_error("missing bundled ref"))?;
    let reference = reference
        .str()
        .ok_or_else(|| bundle_error("invalid bundled application ref"))?;
    let (id, arch, branch) =
        app_ref(reference).ok_or_else(|| bundle_error("invalid bundled application ref"))?;
    if !commit_fields
        .get("ostree.ref-binding")
        .is_some_and(|bindings| {
            bindings.type_().as_str() == "as"
                && bindings
                    .iter()
                    .any(|binding| binding.str() == Some(reference))
        })
    {
        return Err(bundle_error(
            "OSTree commit is not bound to the bundled application ref",
        ));
    }
    if matches!(architecture(arch), Arch::Other(_)) {
        return Err(bundle_error("unsupported Flatpak architecture"));
    }
    if fields
        .remove("runtime-repo")
        .is_some_and(|runtime| runtime.str() != Some(""))
    {
        return Err(InspectError::Unsupported(
            "bundles with a runtime repository descriptor are not supported".into(),
        ));
    }
    let origin = fields.remove("origin");
    let keys = fields.remove("gpg-keys");
    if origin
        .as_ref()
        .is_some_and(|url| !url.str().is_some_and(https_url) || keys.is_none())
    {
        return Err(bundle_error(
            "an origin requires HTTPS and embedded repository keys",
        ));
    }
    if let Some(keys) = &keys
        && !(10..=48 * 1024).contains(&byte_array(keys)?.len())
    {
        return Err(bundle_error("invalid embedded repository key length"));
    }
    if fields
        .remove("collection-id")
        .is_some_and(|collection| collection.str() != Some(""))
    {
        return Err(InspectError::Unsupported(
            "bundle collection IDs are not supported".into(),
        ));
    }
    let manifest = fields
        .remove("metadata")
        .ok_or_else(|| bundle_error("missing application metadata"))?;
    let manifest = manifest
        .str()
        .filter(|v| v.len() <= MAX_REF_BYTES)
        .ok_or_else(|| bundle_error("invalid application metadata"))?;
    let keyfile = glib::KeyFile::new();
    keyfile
        .load_from_data(manifest, glib::KeyFileFlags::NONE)
        .map_err(|_| bundle_error("invalid application metadata"))?;
    if !keyfile
        .string("Application", "name")
        .is_ok_and(|name| name.as_str() == id)
    {
        return Err(bundle_error(
            "application metadata does not match the bundled ref",
        ));
    }
    let prefix = part_prefix(target);
    if let Some(detached) = fields.remove(&format!("{prefix}meta")) {
        if detached.type_().as_str() != "a{sv}" || detached.size() > 1024 * 1024 {
            return Err(bundle_error("invalid detached OSTree metadata"));
        }
        dict(&detached, 128)?;
    }
    let parts = delta.child_value(6);
    if !(1..=MAX_PARTS).contains(&parts.n_children()) {
        return Err(bundle_error("missing or too many OSTree delta parts"));
    }
    let mut budget = BundleBudget::default();
    let mut declared_size = 0u64;
    let mut objects = HashSet::new();
    let mut required_objects = HashSet::new();
    let mut manifest_objects = HashSet::new();
    let mut root_manifest = None;
    let root = commit.child_value(6);
    let root = byte_array(&root)?;
    for (index, header) in parts.iter().enumerate() {
        let version = header.child_value(0).get::<u32>();
        if version != Some(0) {
            return Err(bundle_error("unsupported OSTree delta version"));
        }
        let read_size = |index| {
            let raw = header
                .child_value(index)
                .get::<u64>()
                .expect("checked part header type");
            if native { raw } else { raw.swap_bytes() }
        };
        let part = fields
            .remove(&format!("{prefix}{index}"))
            .ok_or_else(|| bundle_error("missing inline delta part"))?;
        let part_digest = header.child_value(1);
        let checksum = byte_array(&part_digest)?;
        if part.type_().as_str() != "(yay)"
            || part.size() as u64 != read_size(2)
            || checksum.len() != 32
        {
            return Err(bundle_error("invalid inline delta part header"));
        }
        if !matches_digest(checksum, &[part.data()]) {
            return Err(bundle_error("inline delta part checksum does not match"));
        }
        declared_size = declared_size
            .checked_add(read_size(3))
            .filter(|size| *size <= MAX_UNPACKED_BYTES)
            .ok_or_else(|| bundle_error("declared delta object size exceeds limit"))?;
        let list = header.child_value(4);
        let list = byte_array(&list)?;
        let (list, remainder) = list.as_chunks::<33>();
        if list.is_empty() || !remainder.is_empty() || objects.len() + list.len() > MAX_OBJECTS {
            return Err(bundle_error("invalid OSTree object list"));
        }
        for object in list {
            if !matches!(object[0], 1..=3) || !objects.insert(*object) {
                return Err(bundle_error("unsupported or duplicate OSTree delta object"));
            }
        }
        validate_part(&part, list, &mut budget, |object, literal, file_mode| {
            let (kind, checksum) = (object[0], &object[1..]);
            if let Some((mode, attrs)) = file_mode {
                if validate_file_object(checksum, literal, mode, attrs)?
                    && literal == manifest.as_bytes()
                {
                    manifest_objects.insert(*object);
                }
            } else {
                validate_metadata_object(kind, checksum, literal, &mut required_objects)?;
                if kind == 2 && checksum == root {
                    let tree = checked_variant(&Bytes::from(literal), "(a(say)a(sayay))")?;
                    let files = tree.child_value(0);
                    root_manifest = Some(root_manifest_object(&files)?);
                }
            }
            Ok(())
        })?;
    }
    if !required_objects.is_subset(&objects)
        || !root_manifest.is_some_and(|key| manifest_objects.contains(&key))
    {
        return Err(bundle_error(
            "incomplete OSTree tree or mismatched application metadata",
        ));
    }
    for (key, value) in fields {
        if !matches!(key.as_str(), "appdata" | "icon-64" | "icon-128")
            || value.type_().as_str() != "ay"
            || value.size() > 4 * 1024 * 1024
        {
            return Err(bundle_error(
                "unexpected or oversized bundle metadata field",
            ));
        }
    }
    for (index, kind) in [(6, 2), (7, 3)] {
        if !objects.contains(&object_key(kind, &commit.child_value(index))?) {
            return Err(bundle_error("standalone delta is missing a root object"));
        }
    }
    let mut metadata = PackageMetadata::empty();
    metadata.name = Some(id.to_owned());
    metadata.architecture = Some(arch.to_owned());
    metadata.push_extra("Branch", Some(branch.into()));
    metadata.push_extra("OSTree commit", Some(digest(commit.data())));
    metadata.push_extra(
        "Repository",
        origin.as_ref().and_then(Variant::str).map(str::to_owned),
    );
    metadata.push_extra("Source file SHA-256", Some(digest(&content)));
    let warnings = vec!["Bundle structure was inspected; this does not verify the publisher. Install only bundles you trust.".into()];
    Ok(FlatpakInput {
        content,
        metadata,
        warnings,
    })
}

fn matches_digest(expected: &[u8], chunks: &[&[u8]]) -> bool {
    if expected.len() != 32 {
        return false;
    }
    let mut checksum = Checksum::new(ChecksumType::Sha256).expect("GLib supports SHA-256");
    for chunk in chunks {
        checksum.update(chunk);
    }
    checksum.digest() == expected
}

fn validate_xattrs(attrs: &Variant) -> Result<(), InspectError> {
    if attrs.size() > 64 * 1024 || attrs.n_children() > 128 {
        return Err(bundle_error(
            "OSTree object's extended attributes exceed limits",
        ));
    }
    // OSTree's file checksum uses canonical xattr order.
    let mut previous: Option<Vec<u8>> = None;
    for attr in attrs.iter() {
        let name = attr.child_value(0);
        let name = byte_array(&name)?;
        if name.last() != Some(&0)
            || name.len() < 2
            || name[..name.len() - 1].contains(&0)
            || previous.as_deref().is_some_and(|last| last >= name)
        {
            return Err(bundle_error(
                "invalid OSTree extended attribute name or order",
            ));
        }
        previous = Some(name.to_vec());
    }
    Ok(())
}

/// Verify OSTree's canonical file stream: length, alignment, GVariant file
/// header, and regular file bytes. A symlink target resides in the header.
fn validate_file_object(
    checksum: &[u8],
    literal: &[u8],
    mode: Variant,
    attrs: Variant,
) -> Result<bool, InspectError> {
    let mode_bits = u32::from_be(mode.child_value(2).get::<u32>().expect("checked mode type"));
    let regular = (mode_bits & libc::S_IFMT) == libc::S_IFREG;
    let target = if regular {
        ""
    } else {
        if mode_bits & libc::S_IFMT != libc::S_IFLNK || literal.len() > 4096 || literal.contains(&0)
        {
            return Err(bundle_error("invalid OSTree file mode or symlink target"));
        }
        std::str::from_utf8(literal).map_err(|_| bundle_error("invalid OSTree symlink target"))?
    };
    validate_xattrs(&attrs)?;
    let header = Variant::tuple_from_iter([
        mode.child_value(0),
        mode.child_value(1),
        mode.child_value(2),
        0u32.to_variant(),
        target.to_variant(),
        attrs,
    ]);
    let length = (header.size() as u32).to_be_bytes();
    let bytes = if regular { literal } else { &[] };
    if !matches_digest(checksum, &[&length, &[0; 4], header.data(), bytes]) {
        return Err(bundle_error("OSTree file object checksum mismatch"));
    }
    Ok(regular)
}

fn object_key(kind: u8, checksum: &Variant) -> Result<[u8; 33], InspectError> {
    let checksum = byte_array(checksum)?;
    if checksum.len() != 32 {
        return Err(bundle_error("invalid OSTree tree reference checksum"));
    }
    let mut key = [0u8; 33];
    key[0] = kind;
    key[1..].copy_from_slice(checksum);
    Ok(key)
}

fn root_manifest_object(files: &Variant) -> Result<[u8; 33], InspectError> {
    for entry in files.iter() {
        if entry.child_value(0).str() == Some("metadata") {
            return object_key(1, &entry.child_value(1));
        }
    }
    Err(bundle_error("OSTree root tree lacks Flatpak metadata"))
}

fn validate_metadata_object(
    kind: u8,
    checksum: &[u8],
    literal: &[u8],
    required: &mut HashSet<[u8; 33]>,
) -> Result<(), InspectError> {
    if literal.len() > 4 * 1024 * 1024 || !matches_digest(checksum, &[literal]) {
        return Err(bundle_error("oversized or corrupt OSTree metadata object"));
    }
    let bytes = Bytes::from(literal);
    if kind == 3 {
        let meta = checked_variant(&bytes, "(uuua(ayay))")?;
        let mode = u32::from_be(meta.child_value(2).get::<u32>().expect("checked mode type"));
        if mode & libc::S_IFMT != libc::S_IFDIR {
            return Err(bundle_error("invalid OSTree directory mode"));
        }
        return validate_xattrs(&meta.child_value(3));
    }
    let tree = checked_variant(&bytes, "(a(say)a(sayay))")?;
    let mut names = HashSet::new();
    for (index, kind) in [(0, 1), (1, 2)] {
        for entry in tree.child_value(index).iter() {
            let name = entry.child_value(0);
            let name = name.str().expect("checked tree filename type");
            if matches!(name, "" | "." | "..")
                || name.len() > 255
                || name.contains('/')
                || !names.insert(name.to_owned())
                || names.len() > MAX_OBJECTS
            {
                return Err(bundle_error("invalid or duplicate OSTree filename"));
            }
            required.insert(object_key(kind, &entry.child_value(1))?);
            if kind == 2 {
                required.insert(object_key(3, &entry.child_value(2))?);
            }
            if required.len() > MAX_OBJECTS {
                return Err(bundle_error("OSTree tree reference count exceeds limit"));
            }
        }
    }
    Ok(())
}

#[derive(Default)]
struct BundleBudget {
    decoded: u64,
    object_bytes: u64,
}

impl BundleBudget {
    fn charge_object(&mut self, object_bytes: usize) -> Result<(), InspectError> {
        // A literal or xattr table may be referenced repeatedly. Declared
        // sizes and the decoded part length do not bound that work.
        self.object_bytes = self
            .object_bytes
            .checked_add(object_bytes as u64)
            .filter(|size| *size <= MAX_UNPACKED_BYTES)
            .ok_or_else(|| bundle_error("OSTree bundle object bytes exceed limit"))?;
        Ok(())
    }
}

fn validate_part(
    part: &Variant,
    objects: &[[u8; 33]],
    budget: &mut BundleBudget,
    mut validate_object: impl FnMut(
        &[u8; 33],
        &[u8],
        Option<(Variant, Variant)>,
    ) -> Result<(), InspectError>,
) -> Result<(), InspectError> {
    let compression = part.child_value(0).get::<u8>();
    let stored = part.child_value(1);
    let stored = byte_array(&stored)?;
    let limit = (MAX_UNPACKED_BYTES - budget.decoded).min(MAX_PART_BYTES as u64);
    let bytes = match compression {
        Some(b'x') => {
            let stream = liblzma::stream::Stream::new_stream_decoder(100 * 1024 * 1024, 0)
                .map_err(|_| bundle_error("unable to initialize XZ decoder"))?;
            let mut decoder = liblzma::bufread::XzDecoder::new_stream(stored, stream);
            let mut output = Vec::new();
            (&mut decoder)
                .take(limit + 1)
                .read_to_end(&mut output)
                .map_err(|_| bundle_error("invalid or oversized XZ delta part"))?;
            if output.len() as u64 > limit || decoder.total_in() != stored.len() as u64 {
                return Err(bundle_error("XZ part exceeds limits or has trailing data"));
            }
            Bytes::from_owned(output)
        }
        Some(0) if stored.len() as u64 <= limit => Bytes::from(stored),
        _ => return Err(bundle_error("unsupported delta compression or size")),
    };
    budget.decoded += bytes.len() as u64;
    let decoded = checked_variant(&bytes, DELTA_PART)?;
    let modes = decoded.child_value(0);
    let attrs = decoded.child_value(1);
    let payload = decoded.child_value(2);
    let payload = byte_array(&payload)?;
    let ops = decoded.child_value(3);
    let mut ops = byte_array(&ops)?;
    let mut hashed = 0usize;
    // Standalone Flatpak writer uses literal splice operations (one complete
    // object per S). Reject opcodes that depend on existing repository data.
    for object in objects {
        let Some((&b'S', rest)) = ops.split_first() else {
            return Err(bundle_error(
                "unsupported or truncated standalone delta opcode",
            ));
        };
        ops = rest;
        let file_mode = if object[0] == 1 {
            let index = |ops: &mut &[u8], values: &Variant| {
                usize::try_from(read_varint(ops)?)
                    .ok()
                    .and_then(|index| values.try_child_value(index))
                    .ok_or_else(|| {
                        bundle_error("delta opcode references an invalid mode or attribute")
                    })
            };
            Some((index(&mut ops, &modes)?, index(&mut ops, &attrs)?))
        } else {
            None
        };
        let length = read_varint(&mut ops)?;
        let offset = read_varint(&mut ops)?;
        let literal = offset
            .checked_add(length)
            .filter(|end| *end <= payload.len() as u64)
            .map(|end| &payload[offset as usize..end as usize])
            .ok_or_else(|| bundle_error("delta opcode references bytes outside its payload"))?;
        let attrs_size = file_mode.as_ref().map_or(0, |(_, attrs)| attrs.size());
        let object_bytes = literal
            .len()
            .checked_add(attrs_size)
            .ok_or_else(|| bundle_error("OSTree part object bytes exceed limit"))?;
        hashed = hashed
            .checked_add(object_bytes)
            .filter(|size| *size <= MAX_PART_BYTES)
            .ok_or_else(|| bundle_error("OSTree part object bytes exceed limit"))?;
        budget.charge_object(object_bytes)?;
        validate_object(object, literal, file_mode)?;
    }
    if !ops.is_empty() {
        return Err(bundle_error("trailing delta operations"));
    }
    Ok(())
}

fn read_varint(data: &mut &[u8]) -> Result<u64, InspectError> {
    let mut number = 0u64;
    for shift in (0..=63).step_by(7) {
        let Some((&b, rest)) = data.split_first() else {
            break;
        };
        *data = rest;
        if shift == 63 && b > 1 {
            break;
        }
        number |= u64::from(b & 0x7f) << shift;
        if b < 0x80 {
            return Ok(number);
        }
    }
    Err(bundle_error("bad OSTree delta varint"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const REF: &str = "[Flatpak Ref]\nName=org.example.App\nUrl=https://example.net/repo/\nGPGKey=YWJjZGVmZ2hpams=\n";
    const BUNDLE: &[u8] = include_bytes!("../../tests/fixtures/example.flatpak");

    #[test]
    fn reference_is_reduced_to_approved_fields() {
        let text = format!(
            "{REF}Title=Example\nRuntimeRepo=https://example.net/repo.flatpakrepo\nSuggestRemoteName=example\n"
        );
        let approved = parse_ref(text.as_bytes()).unwrap();
        assert_eq!(approved.metadata.name.as_deref(), Some("org.example.App"));
        assert_eq!(approved.metadata.architecture, None);
        assert_eq!(approved.metadata.version, None);
        assert!(
            !std::str::from_utf8(&approved.content)
                .unwrap()
                .contains("RuntimeRepo")
        );
        assert_eq!(approved.warnings.len(), 2);
    }

    #[test]
    fn rejects_ambiguous_and_unsafe_references() {
        for suffix in [
            "GPGVerify=false\n",
            "NoGPGVerify=true\n",
            "Url=https://evil.net\n",
            "[Other]\nName=org.example.Other\n",
            "RuntimeRepo=file:///tmp/repo\n",
            "IsRuntime=true\n",
            "Branch=--all\n",
            "Title=x\\nabc\n",
            "Title=x\0\n",
            "Version=2\n",
        ] {
            assert!(
                parse_ref(format!("{REF}{suffix}").as_bytes()).is_err(),
                "accepted {suffix:?}"
            );
        }
        for url in [
            "http://example.net/",
            "file:///tmp/repo",
            "https:///local",
            "https://user@example.net/",
            "https://example.net/%0a",
            "https://example.net\\@evil.net/",
        ] {
            assert!(
                parse_ref(REF.replace("https://example.net/repo/", url).as_bytes()).is_err(),
                "accepted {url:?}"
            );
        }
        assert!(parse_ref(&vec![b'x'; MAX_REF_BYTES + 1]).is_err());
        assert!(parse_ref(REF.replace("org.example.App", "--user").as_bytes()).is_err());
        assert!(parse_ref(REF.replace("YWJjZGVmZ2hpams=", "not-a-key").as_bytes()).is_err());
    }

    #[test]
    fn reads_bundle_generated_by_flatpak_build_bundle() {
        let input = parse_bundle(Bytes::from_static(BUNDLE)).unwrap();
        assert_eq!(
            input.metadata.name.as_deref(),
            Some("org.example.DropInstallFixture")
        );
        assert_eq!(input.metadata.architecture.as_deref(), Some("x86_64"));
        assert_eq!(input.metadata.version, None);
        assert_eq!(input.content.as_ref(), BUNDLE);
    }

    #[test]
    fn rejects_bundle_reference_or_metadata_that_disagrees_with_commit() {
        let mut bytes = BUNDLE.to_vec();
        let ref_id = bytes
            .windows(4)
            .position(|window| window == b"app/")
            .unwrap()
            + 4;
        bytes[ref_id] = b'x';
        assert!(parse_bundle(Bytes::from_owned(bytes)).is_err());

        let mut bytes = BUNDLE.to_vec();
        let runtime = bytes
            .windows(7)
            .position(|window| window == b"runtime")
            .unwrap();
        bytes[runtime] = b'R';
        assert!(parse_bundle(Bytes::from_owned(bytes)).is_err());
    }

    #[test]
    fn rejects_bundle_branch_not_bound_by_commit() {
        let original = b"app/org.example.DropInstallFixture/x86_64/stable";
        let mut bytes = BUNDLE.to_vec();
        let reference = bytes
            .windows(original.len())
            .position(|w| w == original)
            .unwrap();
        let branch = reference + original.len() - b"stable".len();
        bytes[branch..branch + b"stable".len()].copy_from_slice(b"review");
        let error = parse_bundle(Bytes::from_owned(bytes)).err().unwrap();
        assert!(error.to_string().contains("commit is not bound"));
    }

    #[test]
    fn limits_object_work_across_parts_independently_of_decoded_bytes() {
        let mut budget = BundleBudget {
            decoded: 0,
            object_bytes: MAX_UNPACKED_BYTES - 1,
        };
        budget.charge_object(1).unwrap();
        assert!(budget.charge_object(1).is_err());
    }

    #[test]
    fn rejects_truncated_corrupt_and_appended_bundle_data() {
        for count in [8, 12, 1024, BUNDLE.len() - 1] {
            assert!(
                parse_bundle(Bytes::from(&BUNDLE[..count])).is_err(),
                "accepted prefix {count}"
            );
        }
        let mut modified = BUNDLE.to_vec();
        let xz = modified
            .windows(6)
            .position(|w| w == b"\xfd7zXZ\0")
            .unwrap();
        modified[xz + 40] ^= 0x01;
        assert!(parse_bundle(Bytes::from_owned(modified)).is_err());
        let mut appended = BUNDLE.to_vec();
        appended.push(0);
        assert!(parse_bundle(Bytes::from_owned(appended)).is_err());
    }
}
