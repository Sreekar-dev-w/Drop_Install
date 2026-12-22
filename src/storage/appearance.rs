//! Stable appearance choices stored in settings.json.

use serde::{Deserialize, Serialize};

/// The native appearance or one of DropInstall's built-in palettes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Palette {
    Midnight,
    Amoled,
    Nord,
    CatppuccinMocha,
    Dracula,
    TokyoNight,
    Gruvbox,
    RosePine,
    SolarizedDark,
    Light,
    Ocean,
    Emerald,
    #[default]
    #[serde(other)]
    Default,
}

impl Palette {
    /// Gallery order, with the native option first.
    pub const ALL: [Self; 13] = [
        Self::Default,
        Self::Midnight,
        Self::Amoled,
        Self::Nord,
        Self::CatppuccinMocha,
        Self::Dracula,
        Self::TokyoNight,
        Self::Gruvbox,
        Self::RosePine,
        Self::SolarizedDark,
        Self::Light,
        Self::Ocean,
        Self::Emerald,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::Midnight => "Midnight",
            Self::Amoled => "AMOLED",
            Self::Nord => "Nord",
            Self::CatppuccinMocha => "Catppuccin Mocha",
            Self::Dracula => "Dracula",
            Self::TokyoNight => "Tokyo Night",
            Self::Gruvbox => "Gruvbox",
            Self::RosePine => "Rosé Pine",
            Self::SolarizedDark => "Solarized Dark",
            Self::Light => "Light",
            Self::Ocean => "Ocean",
            Self::Emerald => "Emerald",
        }
    }
}

/// Preferred accent. Theme uses the palette's accent or libadwaita's native accent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Accent {
    Blue,
    Teal,
    Green,
    Yellow,
    Orange,
    Red,
    Pink,
    Purple,
    Slate,
    #[default]
    #[serde(other)]
    Theme,
}

impl Accent {
    pub const ALL: [Self; 10] = [
        Self::Theme,
        Self::Blue,
        Self::Teal,
        Self::Green,
        Self::Yellow,
        Self::Orange,
        Self::Red,
        Self::Pink,
        Self::Purple,
        Self::Slate,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Theme => "Theme accent",
            Self::Blue => "Blue",
            Self::Teal => "Teal",
            Self::Green => "Green",
            Self::Yellow => "Yellow",
            Self::Orange => "Orange",
            Self::Red => "Red",
            Self::Pink => "Pink",
            Self::Purple => "Purple",
            Self::Slate => "Slate",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appearance_ids_are_stable_and_future_strings_fall_back() {
        assert_eq!(
            serde_json::to_string(&Palette::Default).unwrap(),
            "\"default\""
        );
        assert_eq!(serde_json::to_string(&Accent::Theme).unwrap(), "\"theme\"");
        assert_eq!(
            serde_json::from_str::<Palette>("\"future-palette\"").unwrap(),
            Palette::Default
        );
        assert_eq!(
            serde_json::from_str::<Accent>("\"future-accent\"").unwrap(),
            Accent::Theme
        );
        for palette in Palette::ALL {
            let json = serde_json::to_string(&palette).unwrap();
            assert_eq!(serde_json::from_str::<Palette>(&json).unwrap(), palette);
        }
        for accent in Accent::ALL {
            let json = serde_json::to_string(&accent).unwrap();
            assert_eq!(serde_json::from_str::<Accent>(&json).unwrap(), accent);
        }
    }
}
