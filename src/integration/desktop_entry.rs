//! XDG Desktop Entry reading and rendering.
//!
//! Used both for *reading* desktop files embedded inside AppImages and for
//! *writing* desktop entries for DropInstall itself and for managed
//! AppImage integrations.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::utils::filesystem::{FsError, atomic_write};

/// A parsed or to-be-written desktop entry (the `[Desktop Entry]` group).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopEntryData {
    /// Entry type, normally `Application`.
    pub entry_type: String,
    pub name: String,
    pub generic_name: Option<String>,
    pub comment: Option<String>,
    /// Command line, as required by the spec (executable + args).
    pub exec: String,
    pub try_exec: Option<String>,
    /// Icon name or absolute path (extension optional).
    pub icon: Option<String>,
    pub categories: Option<String>,
    pub terminal: bool,
    pub startup_wm_class: Option<String>,
    pub keywords: Option<String>,
    /// Additional `X-…` keys, sorted for stable output.
    pub extra: Vec<(String, String)>,
}

impl Default for DesktopEntryData {
    fn default() -> Self {
        Self {
            entry_type: "Application".into(),
            name: String::new(),
            generic_name: None,
            comment: None,
            exec: String::new(),
            try_exec: None,
            icon: None,
            categories: None,
            terminal: false,
            startup_wm_class: None,
            keywords: None,
            extra: Vec::new(),
        }
    }
}

/// Escape a desktop entry *value* per the XDG spec.
///
/// Spaces are left literal (the normal convention: values run to the end of
/// the line); backslashes and control characters are escaped.
pub fn escape_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out
}

/// Unescape a desktop entry value.
pub fn unescape_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Whether a key is a valid desktop entry key name.
fn is_valid_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Render a desktop entry to file contents (always ends with a newline).
pub fn render(entry: &DesktopEntryData) -> String {
    let mut out = String::new();
    out.push_str("[Desktop Entry]\n");
    out.push_str(&format!("Type={}\n", entry.entry_type));
    out.push_str(&format!("Name={}\n", escape_value(&entry.name)));
    if let Some(v) = &entry.generic_name {
        out.push_str(&format!("GenericName={}\n", escape_value(v)));
    }
    if let Some(v) = &entry.comment {
        out.push_str(&format!("Comment={}\n", escape_value(v)));
    }
    out.push_str(&format!("Exec={}\n", escape_value(&entry.exec)));
    if let Some(v) = &entry.try_exec {
        out.push_str(&format!("TryExec={}\n", escape_value(v)));
    }
    if let Some(v) = &entry.icon {
        out.push_str(&format!("Icon={}\n", escape_value(v)));
    }
    if let Some(v) = &entry.categories {
        out.push_str(&format!("Categories={}\n", escape_value(v)));
    }
    out.push_str(&format!(
        "Terminal={}\n",
        if entry.terminal { "true" } else { "false" }
    ));
    if let Some(v) = &entry.startup_wm_class {
        out.push_str(&format!("StartupWMClass={}\n", escape_value(v)));
    }
    if let Some(v) = &entry.keywords {
        out.push_str(&format!("Keywords={}\n", escape_value(v)));
    }
    let mut extra = entry.extra.clone();
    extra.sort();
    for (key, value) in extra {
        if is_valid_key(&key) && !key.is_empty() {
            out.push_str(&format!("{key}={}\n", escape_value(&value)));
        }
    }
    out
}

/// Parse desktop entry contents, reading only the `[Desktop Entry]` group.
///
/// Unknown keys are preserved in `extra` so integrations survive round
/// trips. Returns `None` when the file has no `[Desktop Entry]` group or no
/// `Name`/`Exec` (both mandatory for our purposes).
pub fn parse(contents: &str) -> Option<DesktopEntryData> {
    let mut entry = DesktopEntryData::default();
    let mut in_desktop_group = false;
    let mut found_desktop_group = false;
    let mut has_name = false;
    let mut has_exec = false;
    let mut extra: BTreeMap<String, String> = BTreeMap::new();

    for line in contents.lines() {
        let line = line.trim_end();
        if let Some(header) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            in_desktop_group = header.trim() == "Desktop Entry";
            found_desktop_group |= in_desktop_group;
            continue;
        }
        if !in_desktop_group
            || line.starts_with('#')
            || line.starts_with(' ')
            || line.starts_with('\t')
        {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = unescape_value(value.trim_start());
        match key {
            "Type" => entry.entry_type = value,
            "Name" => {
                entry.name = value;
                has_name = true;
            }
            "GenericName" => entry.generic_name = Some(value),
            "Comment" => entry.comment = Some(value),
            "Exec" => {
                entry.exec = value;
                has_exec = true;
            }
            "TryExec" => entry.try_exec = Some(value),
            "Icon" => entry.icon = Some(value),
            "Categories" => entry.categories = Some(value),
            "Terminal" => entry.terminal = value.eq_ignore_ascii_case("true"),
            "StartupWMClass" => entry.startup_wm_class = Some(value),
            "Keywords" => entry.keywords = Some(value),
            other if is_valid_key(other) => {
                extra.insert(other.to_string(), value);
            }
            _ => {}
        }
    }

    if !found_desktop_group || !has_name || !has_exec {
        return None;
    }
    entry.extra = extra.into_iter().collect();
    Some(entry)
}

/// Atomically write a desktop entry file.
pub fn write_file(path: &Path, entry: &DesktopEntryData) -> Result<(), FsError> {
    atomic_write(path, render(entry).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn renders_and_parses_round_trip() {
        let entry = DesktopEntryData {
            name: "My App".into(),
            comment: Some("Does things".into()),
            exec: "/opt/apps/myapp --flag".into(),
            icon: Some("myapp".into()),
            categories: Some("Utility;".into()),
            terminal: false,
            extra: vec![("X-DropInstall-Id".into(), "di-myapp".into())],
            ..Default::default()
        };
        let text = render(&entry);
        assert!(text.starts_with("[Desktop Entry]\n"));
        assert!(text.contains("Name=My App\n"));
        assert!(text.contains("X-DropInstall-Id=di-myapp\n"));

        let parsed = parse(&text).unwrap();
        assert_eq!(parsed.name, "My App");
        assert_eq!(parsed.exec, "/opt/apps/myapp --flag");
        assert_eq!(parsed.icon.as_deref(), Some("myapp"));
        assert_eq!(
            parsed.extra,
            vec![("X-DropInstall-Id".to_string(), "di-myapp".to_string())]
        );
    }

    #[test]
    fn escaping_round_trip() {
        let original = "a b\nc\\d\te";
        let escaped = escape_value(original);
        assert_eq!(escaped, "a b\\nc\\\\d\\te");
        assert_eq!(unescape_value(&escaped), original);
        // Spec-style \s sequences from foreign files are decoded on read.
        assert_eq!(unescape_value("hello\\sworld"), "hello world");
    }

    #[test]
    fn parse_requires_group_and_required_keys() {
        assert!(parse("").is_none());
        assert!(parse("[Other Group]\nName=x\nExec=y\n").is_none());
        assert!(parse("[Desktop Entry]\nName=x\n").is_none());
        assert!(parse("[Desktop Entry]\nExec=y\n").is_none());
    }

    #[test]
    fn parse_ignores_other_groups_and_comments() {
        let text = "[Desktop Entry]\nName=App\nExec=/bin/app\n# comment\n\
                   [Desktop Action foo]\nName=Ignored\nExec=ignored\n";
        let parsed = parse(text).unwrap();
        assert_eq!(parsed.name, "App");
        assert!(parsed.extra.is_empty());
    }

    #[test]
    fn writes_file_atomically() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("sub/app.desktop");
        let entry = DesktopEntryData {
            name: "A".into(),
            exec: "/bin/true".into(),
            ..Default::default()
        };
        write_file(&path, &entry).unwrap();
        let back = std::fs::read_to_string(&path).unwrap();
        assert!(back.contains("Name=A"));
        write_file(&path, &entry).unwrap(); // overwrite works
    }

    #[test]
    fn invalid_keys_are_dropped_on_render() {
        let entry = DesktopEntryData {
            name: "A".into(),
            exec: "/bin/true".into(),
            extra: vec![("Bad Key!".into(), "v".into())],
            ..Default::default()
        };
        let text = render(&entry);
        assert!(!text.contains("Bad Key!"));
    }
}
