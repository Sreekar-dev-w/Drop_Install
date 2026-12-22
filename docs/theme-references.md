# GTK theme references

| Repository | Findings and design decision |
| --- | --- |
| [Adwaita AMOLED](https://github.com/librerob/adwaita-amoled) (GPL-3.0) | True black can retain visible hierarchy when raised surfaces are slightly lighter. DropInstall's AMOLED palette uses this approach and keeps accents independent. It does not use the repository's GTK or shell override files. |
| [Gradient-blue](https://github.com/kanehekili/Gradient-blue) (GPL-2.0-or-later or CC BY-SA 3.0-or-later, per README) | Layered surfaces distinguish controls from content. Its documented GTK 4.8 stylesheet and user-wide libadwaita setup are not suitable for DropInstall; use native control states and a small app-local surface system instead. |
| [MyAdwaita](https://github.com/kernc/MyAdwaita) (no top-level license found) | Reduced padding and visible focus help compact layouts. Preserve Adwaita's keyboard focus treatment and adjust app spacing rather than importing its dark-theme override. |
| [Libadwaita Breeze Dark](https://github.com/polhdez/Libadwaita-Breeze-Dark) (LGPL-2.1 license file) | Its fixed-dark CSS targets Flatpak libadwaita apps and does not follow the desktop color scheme. Keep palette and System/Light/Dark separate and let libadwaita control native widget and compositor behavior. |

These GTK projects were design references only. No CSS, artwork, palette files, or setup scripts were imported or run. DropInstall's twelve palettes are original interpretations. Default preserves native libadwaita colors, and desktop high contrast takes precedence over custom colors. See [animation.md](animation.md) for the separately attributed Thinking Orbs adaptation.
