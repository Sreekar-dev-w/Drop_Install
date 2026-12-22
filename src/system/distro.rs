//! Distribution detection from `/etc/os-release` (XDG/os-release spec).

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Coarse distribution family used to select a native package manager.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DistroFamily {
    /// Debian, Ubuntu, Mint, Pop, Kali, … (APT)
    Debian,
    /// Arch, CachyOS, Manjaro, EndeavourOS, … (Pacman)
    Arch,
    /// Fedora, RHEL, CentOS, Rocky, Alma, … (DNF)
    Fedora,
    /// openSUSE, SLES (Zypper)
    Suse,
    /// Unrecognised distribution.
    Unknown,
}

impl DistroFamily {
    pub fn label(&self) -> &'static str {
        match self {
            DistroFamily::Debian => "Debian family",
            DistroFamily::Arch => "Arch family",
            DistroFamily::Fedora => "Fedora/RHEL family",
            DistroFamily::Suse => "openSUSE family",
            DistroFamily::Unknown => "Unknown",
        }
    }
}

/// Result of parsing `/etc/os-release`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DistroInfo {
    /// Lowercase distribution ID (`ID=`).
    pub id: String,
    /// Space separated `ID_LIKE=` entries.
    pub id_like: Vec<String>,
    /// Distribution name (`NAME=`).
    pub name: String,
    /// Marketing name (`PRETTY_NAME=`).
    pub pretty_name: String,
    /// Version string (`VERSION_ID=`), if any.
    pub version_id: String,
    /// Resolved family.
    pub family: DistroFamily,
    /// Whether real os-release data was found (false for the fallback).
    pub from_os_release: bool,
}

impl Default for DistroInfo {
    fn default() -> Self {
        Self {
            id: "unknown".into(),
            id_like: Vec::new(),
            name: "Unknown Linux".into(),
            pretty_name: "Unknown Linux".into(),
            version_id: String::new(),
            family: DistroFamily::Unknown,
            from_os_release: false,
        }
    }
}

impl DistroInfo {
    /// Parse os-release file contents.
    pub fn parse_os_release(content: &str) -> Self {
        let mut id = String::new();
        let mut id_like = Vec::new();
        let mut name = String::new();
        let mut pretty_name = String::new();
        let mut version_id = String::new();

        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = unquote(value);
            match key.trim() {
                "ID" => id = value.to_lowercase(),
                "ID_LIKE" => {
                    id_like = value.split_whitespace().map(|s| s.to_lowercase()).collect();
                }
                "NAME" => name = value,
                "PRETTY_NAME" => pretty_name = value,
                "VERSION_ID" => version_id = value,
                _ => {}
            }
        }

        let family = resolve_family(&id, &id_like);
        if name.is_empty() {
            name = if pretty_name.is_empty() {
                if id.is_empty() {
                    "Unknown Linux".into()
                } else {
                    id.clone()
                }
            } else {
                pretty_name.clone()
            };
        }
        if pretty_name.is_empty() {
            pretty_name = name.clone();
        }

        Self {
            id,
            id_like,
            name,
            pretty_name,
            version_id,
            family,
            from_os_release: false,
        }
    }

    /// Detect the running distribution: `/etc/os-release` first, then
    /// `/usr/lib/os-release` (the fallback mandated by the spec).
    pub fn detect() -> Self {
        Self::detect_from(
            Path::new("/etc/os-release"),
            Path::new("/usr/lib/os-release"),
        )
    }

    /// Detection with explicit file locations (mockable in tests).
    pub fn detect_from(primary: &Path, fallback: &Path) -> Self {
        for candidate in [primary, fallback] {
            if let Ok(content) = fs::read_to_string(candidate) {
                let mut info = Self::parse_os_release(&content);
                if info.id.is_empty() {
                    continue;
                }
                info.from_os_release = true;
                return info;
            }
        }
        Self::default()
    }

    /// Human-readable one-liner for the UI.
    pub fn describe(&self) -> String {
        if self.version_id.is_empty() {
            self.pretty_name.clone()
        } else {
            format!("{} {}", self.pretty_name, self.version_id)
        }
    }
}

/// Resolve the distribution family from `ID` and `ID_LIKE`.
///
/// Matching walks `ID` first, then each `ID_LIKE` entry in order, so derived
/// distributions (e.g. `cachyos` → `arch`) resolve through their lineage
/// instead of relying on executable names.
pub fn resolve_family(id: &str, id_like: &[String]) -> DistroFamily {
    let candidates: Vec<&str> = std::iter::once(id)
        .chain(id_like.iter().map(String::as_str))
        .collect();
    for candidate in candidates {
        if let Some(family) = family_for_id(candidate) {
            return family;
        }
    }
    DistroFamily::Unknown
}

fn family_for_id(id: &str) -> Option<DistroFamily> {
    const DEBIAN: &[&str] = &[
        "debian",
        "ubuntu",
        "linuxmint",
        "mint",
        "pop",
        "elementary",
        "kali",
        "raspbian",
        "devuan",
        "zorin",
        "neon",
        "deepin",
        "parrot",
        "gnuinos",
    ];
    const ARCH: &[&str] = &[
        "arch",
        "archlinux",
        "cachyos",
        "manjaro",
        "endeavouros",
        "garuda",
        "artix",
        "arcolinux",
        "rebornos",
        "hyperbola",
    ];
    const FEDORA: &[&str] = &[
        "fedora",
        "rhel",
        "centos",
        "rocky",
        "almalinux",
        "ol",
        "oracle",
        "amzn",
        "nobara",
        "ultramarine",
        "risios",
    ];
    const SUSE: &[&str] = &[
        "suse",
        "sles",
        "sled",
        "opensuse",
        "opensuse-tumbleweed",
        "opensuse-leap",
        "tumbleweed",
        "leap",
        "kalpa",
        "slowroll",
    ];

    if DEBIAN.contains(&id) {
        Some(DistroFamily::Debian)
    } else if ARCH.contains(&id) {
        Some(DistroFamily::Arch)
    } else if FEDORA.contains(&id) {
        Some(DistroFamily::Fedora)
    } else if SUSE.contains(&id) {
        Some(DistroFamily::Suse)
    } else {
        None
    }
}

/// Strip OS-release quoting and escapes.
fn unquote(raw: &str) -> String {
    let raw = raw.trim();
    if let Some(inner) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(other) => out.push(other),
                    None => out.push('\\'),
                }
            } else {
                out.push(ch);
            }
        }
        out
    } else if let Some(inner) = raw.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        inner.to_string()
    } else {
        // Unquoted values may contain shell-style comments.
        raw.split(" #").next().unwrap_or(raw).trim().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    const CACHYOS: &str = r#"
NAME="CachyOS Linux"
PRETTY_NAME="CachyOS"
ID=cachyos
ID_LIKE=arch
BUILD_ID=rolling
ANSI_COLOR="38;2;23;147;209"
"#;

    const UBUNTU: &str = r#"
PRETTY_NAME="Ubuntu 24.04.1 LTS"
NAME="Ubuntu"
VERSION_ID="24.04"
VERSION="24.04.1 LTS (Noble Numbat)"
ID=ubuntu
ID_LIKE=debian
HOME_URL="https://www.ubuntu.com/"
"#;

    const DEBIAN: &str = r#"PRETTY_NAME="Debian GNU/Linux 12 (bookworm)"
NAME="Debian GNU/Linux"
VERSION_ID="12"
ID=debian
"#;

    const FEDORA: &str = r#"NAME="Fedora Linux"
VERSION_ID="41"
ID=fedora
VERSION_CODENAME=fedora
"#;

    const OPENSUSE: &str = r#"NAME="openSUSE Tumbleweed"
ID="opensuse-tumbleweed"
ID_LIKE="opensuse suse"
VERSION_ID="20250301"
"#;

    const MINT: &str = r#"NAME="Linux Mint"
ID=linuxmint
ID_LIKE="ubuntu debian"
VERSION_ID="22"
"#;

    const UNKNOWN: &str = r#"NAME="Mystery OS"
ID=mysteryos
VERSION_ID="1.0"
"#;

    #[test]
    fn parses_cachyos_as_arch_family() {
        let d = DistroInfo::parse_os_release(CACHYOS);
        assert_eq!(d.id, "cachyos");
        assert_eq!(d.family, DistroFamily::Arch);
        assert_eq!(d.pretty_name, "CachyOS");
        assert_eq!(d.describe(), "CachyOS");
    }

    #[test]
    fn parses_ubuntu_and_mint_as_debian_family() {
        let u = DistroInfo::parse_os_release(UBUNTU);
        assert_eq!(u.id, "ubuntu");
        assert_eq!(u.family, DistroFamily::Debian);
        assert_eq!(u.version_id, "24.04");
        assert!(u.describe().contains("Ubuntu"));

        let m = DistroInfo::parse_os_release(MINT);
        assert_eq!(m.family, DistroFamily::Debian);
        assert_eq!(m.id, "linuxmint");
    }

    #[test]
    fn parses_debian_fedora_opensuse() {
        assert_eq!(
            DistroInfo::parse_os_release(DEBIAN).family,
            DistroFamily::Debian
        );
        assert_eq!(
            DistroInfo::parse_os_release(FEDORA).family,
            DistroFamily::Fedora
        );
        let s = DistroInfo::parse_os_release(OPENSUSE);
        assert_eq!(s.family, DistroFamily::Suse);
        assert_eq!(s.id, "opensuse-tumbleweed");
    }

    #[test]
    fn unknown_distribution_is_unknown_family() {
        let d = DistroInfo::parse_os_release(UNKNOWN);
        assert_eq!(d.family, DistroFamily::Unknown);
        assert_eq!(d.name, "Mystery OS");
    }

    #[test]
    fn empty_input_defaults_gracefully() {
        let d = DistroInfo::parse_os_release("");
        assert_eq!(d.family, DistroFamily::Unknown);
        assert!(!d.from_os_release);
        assert_eq!(d.describe(), "Unknown Linux");
    }

    #[test]
    fn detect_uses_primary_then_fallback() {
        let dir = tempdir().unwrap();
        let primary = dir.path().join("os-release");
        let fallback = dir.path().join("usr-lib-os-release");

        // Neither exists → default.
        let d = DistroInfo::detect_from(&primary, &fallback);
        assert_eq!(d.family, DistroFamily::Unknown);

        // Only fallback exists.
        std::fs::write(&fallback, UBUNTU).unwrap();
        let d = DistroInfo::detect_from(&primary, &fallback);
        assert_eq!(d.id, "ubuntu");

        // Primary wins when both exist.
        std::fs::write(&primary, FEDORA).unwrap();
        let d = DistroInfo::detect_from(&primary, &fallback);
        assert_eq!(d.id, "fedora");
        assert!(d.from_os_release);
    }

    #[test]
    fn family_resolution_walks_id_like() {
        assert_eq!(
            resolve_family("cachyos", &["arch".into()]),
            DistroFamily::Arch
        );
        assert_eq!(
            resolve_family("somespin", &["ubuntu".into(), "debian".into()]),
            DistroFamily::Debian
        );
        assert_eq!(
            resolve_family("weird", &["notreal".into()]),
            DistroFamily::Unknown
        );
    }

    #[test]
    fn unquote_handles_escapes_and_comments() {
        assert_eq!(unquote("\"a\\nb\""), "a\nb");
        assert_eq!(unquote("'single'"), "single");
        assert_eq!(unquote("plain # comment"), "plain");
        assert_eq!(unquote("\"quote\\\"inside\""), "quote\"inside");
    }
}
