//! Desktop environment and display session detection.

use std::env;

use serde::{Deserialize, Serialize};

/// Display server backing the current session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionType {
    Wayland,
    X11,
    Unknown,
}

impl SessionType {
    pub fn label(&self) -> &'static str {
        match self {
            SessionType::Wayland => "Wayland",
            SessionType::X11 => "X11",
            SessionType::Unknown => "Unknown",
        }
    }
}

/// Desktop environment / session information.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopInfo {
    /// First entry of `XDG_CURRENT_DESKTOP` (lowercased), e.g. `niri`.
    pub desktop: String,
    /// Display server type.
    pub session: SessionType,
    /// `DESKTOP_SESSION`, when present.
    pub session_name: String,
}

impl Default for DesktopInfo {
    fn default() -> Self {
        Self {
            desktop: String::new(),
            session: SessionType::Unknown,
            session_name: String::new(),
        }
    }
}

impl DesktopInfo {
    /// Detect from the current process environment.
    pub fn detect() -> Self {
        Self::from_lookup(&|key| env::var(key).ok())
    }

    /// Detection from an injectable lookup (mockable in tests).
    pub fn from_lookup(lookup: &dyn Fn(&str) -> Option<String>) -> Self {
        let current_desktop = lookup("XDG_CURRENT_DESKTOP").unwrap_or_default();
        let desktop = current_desktop
            .split(':')
            .find(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_lowercase())
            .unwrap_or_default();

        let session_name = lookup("DESKTOP_SESSION").unwrap_or_default();

        let session = match lookup("XDG_SESSION_TYPE")
            .map(|v| v.trim().to_lowercase())
            .as_deref()
        {
            Some("wayland") => SessionType::Wayland,
            Some("x11") => SessionType::X11,
            _ => {
                // Fall back to well-known environment variables.
                if lookup("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty()) {
                    SessionType::Wayland
                } else if lookup("DISPLAY").is_some_and(|v| !v.is_empty()) {
                    SessionType::X11
                } else {
                    SessionType::Unknown
                }
            }
        };

        Self {
            desktop,
            session,
            session_name,
        }
    }

    /// One-line description for the UI.
    pub fn describe(&self) -> String {
        let de = if self.desktop.is_empty() {
            "unknown desktop".to_string()
        } else {
            self.desktop.clone()
        };
        format!("{de} · {}", self.session.label())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn lookup<'a>(
        map: &'a HashMap<&'static str, &'static str>,
    ) -> impl Fn(&str) -> Option<String> + 'a {
        |k: &str| map.get(k).map(|v| v.to_string())
    }

    #[test]
    fn detects_wayland_niri() {
        let mut map = HashMap::new();
        map.insert("XDG_CURRENT_DESKTOP", "niri");
        map.insert("XDG_SESSION_TYPE", "wayland");
        map.insert("WAYLAND_DISPLAY", "wayland-1");
        let d = DesktopInfo::from_lookup(&lookup(&map));
        assert_eq!(d.desktop, "niri");
        assert_eq!(d.session, SessionType::Wayland);
        assert_eq!(d.describe(), "niri · Wayland");
    }

    #[test]
    fn detects_x11_from_session_type() {
        let mut map = HashMap::new();
        map.insert("XDG_CURRENT_DESKTOP", "GNOME");
        map.insert("XDG_SESSION_TYPE", "x11");
        let d = DesktopInfo::from_lookup(&lookup(&map));
        assert_eq!(d.session, SessionType::X11);
        assert_eq!(d.desktop, "gnome");
    }

    #[test]
    fn falls_back_to_display_variables() {
        let mut map = HashMap::new();
        map.insert("DISPLAY", ":0");
        let d = DesktopInfo::from_lookup(&lookup(&map));
        assert_eq!(d.session, SessionType::X11);

        let mut map = HashMap::new();
        map.insert("WAYLAND_DISPLAY", "wayland-0");
        let d = DesktopInfo::from_lookup(&lookup(&map));
        assert_eq!(d.session, SessionType::Wayland);
    }

    #[test]
    fn unknown_when_nothing_set() {
        let map = HashMap::new();
        let d = DesktopInfo::from_lookup(&lookup(&map));
        assert_eq!(d.session, SessionType::Unknown);
        assert_eq!(d.desktop, "");
        assert_eq!(d.describe(), "unknown desktop · Unknown");
    }

    #[test]
    fn colon_separated_desktops_use_first() {
        let mut map = HashMap::new();
        map.insert("XDG_CURRENT_DESKTOP", "ubuntu:GNOME");
        map.insert("XDG_SESSION_TYPE", "wayland");
        let d = DesktopInfo::from_lookup(&lookup(&map));
        assert_eq!(d.desktop, "ubuntu");
    }
}
