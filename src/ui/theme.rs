//! Centralized colour tokens, typography and application-local CSS.
//!
//! DropInstall never edits `~/.config/gtk-4.0/gtk.css`, `GTK_THEME` or any
//! desktop setting. Everything in this module is loaded into *this process*
//! through a [`gtk::CssProvider`] attached to the active display, which is
//! invisible to every other application.
//!
//! The stylesheet keeps libadwaita's widget styles and semantic status
//! colors. It can override surface and accent colors with a built-in
//! palette, while high contrast always uses libadwaita's own colors.

use std::cell::{Cell, RefCell};
use std::fmt::Write as _;

use crate::storage::Settings;
use crate::storage::appearance::{Accent, Palette};
use crate::storage::settings::ThemeMode;

/// One step above `GTK_STYLE_PROVIDER_PRIORITY_USER` (800) so DropInstall's
/// tokens win over a global `gtk.css` — but only inside this process, since
/// a `GdkDisplay` and its style providers are per-process objects.
const PRIORITY: u32 = gtk::STYLE_PROVIDER_PRIORITY_USER + 1;

thread_local! {
    /// The provider currently installed for this process, if any.
    static PROVIDER: RefCell<Option<gtk::CssProvider>> = const { RefCell::new(None) };
    static APPEARANCE: Cell<(Palette, Accent)> = const { Cell::new((Palette::Default, Accent::Theme)) };
    static WATCHING_SCHEME: Cell<bool> = const { Cell::new(false) };
}

/// Re-link every libadwaita colour variable to its scheme-aware named
/// colour.
///
/// Deliberately *not* a copy of the palette: named colours are resolved by
/// libadwaita for the active [`adw::ColorScheme`], so one document is
/// correct for System, Light and Dark and can never drift out of sync with
/// the installed libadwaita.
pub const TOKENS_CSS: &str = r#"
:root {
  --accent-bg-color: @accent_bg_color;
  --accent-fg-color: @accent_fg_color;
  --accent-color: @accent_color;
  --destructive-bg-color: @destructive_bg_color;
  --destructive-fg-color: @destructive_fg_color;
  --destructive-color: @destructive_color;
  --success-bg-color: @success_bg_color;
  --success-fg-color: @success_fg_color;
  --success-color: @success_color;
  --warning-bg-color: @warning_bg_color;
  --warning-fg-color: @warning_fg_color;
  --warning-color: @warning_color;
  --error-bg-color: @error_bg_color;
  --error-fg-color: @error_fg_color;
  --error-color: @error_color;
  --window-bg-color: @window_bg_color;
  --window-fg-color: @window_fg_color;
  --view-bg-color: @view_bg_color;
  --view-fg-color: @view_fg_color;
  --headerbar-bg-color: @headerbar_bg_color;
  --headerbar-fg-color: @headerbar_fg_color;
  --headerbar-border-color: @headerbar_border_color;
  --headerbar-backdrop-color: @headerbar_backdrop_color;
  --headerbar-shade-color: @headerbar_shade_color;
  --headerbar-darker-shade-color: @headerbar_darker_shade_color;
  --sidebar-bg-color: @sidebar_bg_color;
  --sidebar-fg-color: @sidebar_fg_color;
  --sidebar-backdrop-color: @sidebar_backdrop_color;
  --sidebar-border-color: @sidebar_border_color;
  --sidebar-shade-color: @sidebar_shade_color;
  --secondary-sidebar-bg-color: @secondary_sidebar_bg_color;
  --secondary-sidebar-fg-color: @secondary_sidebar_fg_color;
  --secondary-sidebar-backdrop-color: @secondary_sidebar_backdrop_color;
  --secondary-sidebar-border-color: @secondary_sidebar_border_color;
  --secondary-sidebar-shade-color: @secondary_sidebar_shade_color;
  --card-bg-color: @card_bg_color;
  --card-fg-color: @card_fg_color;
  --card-shade-color: @card_shade_color;
  --dialog-bg-color: @dialog_bg_color;
  --dialog-fg-color: @dialog_fg_color;
  --popover-bg-color: @popover_bg_color;
  --popover-fg-color: @popover_fg_color;
  --popover-shade-color: @popover_shade_color;
  --thumbnail-bg-color: @thumbnail_bg_color;
  --thumbnail-fg-color: @thumbnail_fg_color;
  --shade-color: @shade_color;
  --scrollbar-outline-color: @scrollbar_outline_color;
}
"#;

/// Inter throughout, with the specified weights.
///
/// GTK resolves `font-weight` numerically (libadwaita itself ships 300/400/
/// 700/800), so 500 and 600 are valid. `Inter` is the family installed by
/// the `inter` package; when it is absent Pango falls back to the default
/// sans-serif, so the stylesheet degrades rather than breaking.
pub const TYPOGRAPHY_CSS: &str = r#"
* {
  font-family: Inter, sans-serif;
  font-weight: 500;
}

.title-1, .title-2, .title-3, .title-4, .heading, .caption-heading {
  font-weight: 600;
}

.body, .caption {
  font-weight: 500;
}

window.dialog.message box.dialog-vbox.vertical > box > box > box > label.title {
  font-weight: 600;
}
"#;

const COMPONENTS_CSS: &str = include_str!("components.css");

/// The base colour and typography stylesheet for modern GTK.
pub fn document() -> String {
    format!("{TOKENS_CSS}\n{TYPOGRAPHY_CSS}")
}

/// Map a persisted preference onto a concrete palette.
///
/// `system_is_dark` is only consulted for [`ThemeMode::System`]; an explicit
/// choice always wins so the preview in Settings matches the result.
pub fn resolve(mode: ThemeMode, system_is_dark: bool) -> bool {
    match mode {
        ThemeMode::Light => false,
        ThemeMode::Dark => true,
        ThemeMode::System => system_is_dark,
    }
}

/// Set the colour scheme with the native palette and accent.
pub fn apply(mode: ThemeMode) {
    apply_appearance(mode, Palette::Default, Accent::Theme);
}

/// Apply stored preferences without changing them or writing to disk.
pub fn apply_settings(settings: &Settings) {
    apply_appearance(settings.theme, settings.palette, settings.accent);
}

/// The gallery also calls this with draft choices for a live app-only preview.
pub(super) fn apply_appearance(mode: ThemeMode, palette: Palette, accent: Accent) {
    let manager = adw::StyleManager::default();
    APPEARANCE.set((palette, accent));
    let scheme = match mode {
        ThemeMode::System => adw::ColorScheme::Default,
        ThemeMode::Light => adw::ColorScheme::ForceLight,
        ThemeMode::Dark => adw::ColorScheme::ForceDark,
    };
    manager.set_color_scheme(scheme);

    // Listen once so System mode tracks desktop changes, including during a preview.
    if !WATCHING_SCHEME.replace(true) {
        manager.connect_dark_notify(refresh);
        manager.connect_high_contrast_notify(refresh);
    }
    refresh(&manager);
}

fn refresh(manager: &adw::StyleManager) {
    let (palette, accent) = APPEARANCE.get();
    install(&appearance_document(
        palette,
        accent,
        manager.is_dark(),
        manager.is_high_contrast(),
        gtk::check_version(4, 16, 0).is_none(),
    ));
    super::material::refresh_theme();
}

/// A compact palette for one mode: window, view, header, card and accent.
#[derive(Clone, Copy)]
struct Colors {
    window: u32,
    view: u32,
    header: u32,
    card: u32,
    accent: u32,
}

const fn colors(window: u32, view: u32, header: u32, card: u32, accent: u32) -> Colors {
    Colors {
        window,
        view,
        header,
        card,
        accent,
    }
}

fn palette_colors(palette: Palette, dark: bool) -> Option<Colors> {
    use Palette::*;
    let (light, night) = match palette {
        Default => return None,
        Midnight => (
            colors(0xeceff1, 0xf9fafb, 0xe1e6e9, 0xf3f5f6, 0x335887),
            colors(0x191b21, 0x13151b, 0x222630, 0x292e39, 0xaac6ed),
        ),
        Amoled => (
            colors(0xf1f2f3, 0xffffff, 0xe8e9eb, 0xf8f9fa, 0x2950a1),
            colors(0x000000, 0x060607, 0x0d0e12, 0x15161d, 0xa4bcff),
        ),
        Nord => (
            colors(0xe8edf8, 0xf7f9ff, 0xdce5f6, 0xf0f4fd, 0x364f98),
            colors(0x27313d, 0x1f2833, 0x303b49, 0x374452, 0xaacfe8),
        ),
        CatppuccinMocha => (
            colors(0xf5ecf3, 0xfff9fa, 0xedddeb, 0xfcf3f8, 0x704886),
            colors(0x241f2b, 0x1b1722, 0x2c2636, 0x352d42, 0xe3bde1),
        ),
        Dracula => (
            colors(0xf1eaf8, 0xfcf8ff, 0xe9dff3, 0xf7f0fc, 0x633b8c),
            colors(0x272239, 0x1e192e, 0x312942, 0x3b304d, 0xf1b3f4),
        ),
        TokyoNight => (
            colors(0xe9ecfa, 0xf9faff, 0xdfe6f9, 0xf2f5ff, 0x264c92),
            colors(0x161a30, 0x111326, 0x202641, 0x2b3351, 0xa0baff),
        ),
        Gruvbox => (
            colors(0xf9efda, 0xfffcf3, 0xf4e7c4, 0xfdf6e4, 0x775012),
            colors(0x32271b, 0x271e15, 0x3e321e, 0x483923, 0xffc095),
        ),
        RosePine => (
            colors(0xf7e9ed, 0xfff8fa, 0xf0dce3, 0xfcf1f4, 0x8b3459),
            colors(0x2a2132, 0x211928, 0x36293d, 0x413247, 0xeab6cc),
        ),
        SolarizedDark => (
            colors(0xf4eedd, 0xfffcf3, 0xeee6cf, 0xfaf6e9, 0x2d5f66),
            colors(0x143036, 0x102328, 0x1a393e, 0x224146, 0x9ddad2),
        ),
        Light => (
            colors(0xf4f6f9, 0xffffff, 0xe9edf4, 0xfdfdff, 0x275694),
            colors(0x2b2f36, 0x22252b, 0x323844, 0x3c434f, 0xbbd2ef),
        ),
        Ocean => (
            colors(0xe9f4fb, 0xf8fcff, 0xdceef8, 0xf2faff, 0x1d5787),
            colors(0x192933, 0x12212b, 0x233a46, 0x29424f, 0x92d9fb),
        ),
        Emerald => (
            colors(0xe7f1eb, 0xf6fbf8, 0xdcebe1, 0xeff7f1, 0x235a46),
            colors(0x1a2d25, 0x13231c, 0x253a30, 0x2a4336, 0x92dbb5),
        ),
    };
    Some(if dark { night } else { light })
}

fn accent_color(accent: Accent, dark: bool) -> Option<u32> {
    let (light, night) = match accent {
        Accent::Theme => return None,
        Accent::Blue => (0x195891, 0x99ccfc),
        Accent::Teal => (0x126166, 0x80dcd9),
        Accent::Green => (0x226231, 0x9be2ac),
        Accent::Yellow => (0x775313, 0xf5d47c),
        Accent::Orange => (0x864116, 0xffbc88),
        Accent::Red => (0x942e39, 0xffa9ad),
        Accent::Pink => (0x8d3562, 0xf9adce),
        Accent::Purple => (0x643e8f, 0xdbb5fa),
        Accent::Slate => (0x465764, 0xbecedb),
    };
    Some(if dark { night } else { light })
}

/// Representative window, card and theme accent colors for a gallery tile.
pub(super) fn swatch(palette: Palette, dark: bool) -> [u32; 3] {
    match palette_colors(palette, dark) {
        Some(c) => [c.window, c.card, c.accent],
        // Native appearance varies with the desktop; use a neutral illustration.
        None if dark => [0x252525, 0x393939, 0xbababa],
        None => [0xebebeb, 0xffffff, 0x545454],
    }
}

const fn foreground(dark: bool) -> u32 {
    if dark { 0xf5f6f8 } else { 0x1c2025 }
}

const fn accent_foreground(dark: bool) -> u32 {
    if dark { 0x16181c } else { 0xffffff }
}

fn appearance_document(
    palette: Palette,
    accent: Accent,
    dark: bool,
    high_contrast: bool,
    supports_variables: bool,
) -> String {
    let mut css = if supports_variables && !high_contrast {
        document()
    } else {
        TYPOGRAPHY_CSS.to_owned()
    };
    writeln!(css, "\n{COMPONENTS_CSS}").unwrap();
    if high_contrast {
        return css;
    }
    // libadwaita before 1.6 used GTK named colors directly. Newer versions use
    // CSS variables, linked to the same names above. Define each color once.
    let palette = palette_colors(palette, dark);
    if let Some(c) = palette {
        let fg = foreground(dark);
        for (name, value) in [
            ("window_bg_color", c.window),
            ("window_fg_color", fg),
            ("view_bg_color", c.view),
            ("view_fg_color", fg),
            ("headerbar_bg_color", c.header),
            ("headerbar_fg_color", fg),
            ("headerbar_border_color", fg),
            ("headerbar_backdrop_color", c.window),
            ("sidebar_bg_color", c.header),
            ("sidebar_fg_color", fg),
            ("sidebar_backdrop_color", c.window),
            ("secondary_sidebar_bg_color", c.card),
            ("secondary_sidebar_fg_color", fg),
            ("secondary_sidebar_backdrop_color", c.window),
            ("card_bg_color", c.card),
            ("card_fg_color", fg),
            ("dialog_bg_color", c.card),
            ("dialog_fg_color", fg),
            ("popover_bg_color", c.card),
            ("popover_fg_color", fg),
            ("thumbnail_bg_color", c.card),
            ("thumbnail_fg_color", fg),
        ] {
            writeln!(css, "@define-color {name} #{value:06x};").unwrap();
        }
    }
    if let Some(bg) = accent_color(accent, dark).or_else(|| palette.map(|c| c.accent)) {
        let fg = accent_foreground(dark);
        writeln!(css, "@define-color accent_bg_color #{bg:06x};").unwrap();
        writeln!(css, "@define-color accent_fg_color #{fg:06x};").unwrap();
        writeln!(css, "@define-color accent_color #{bg:06x};").unwrap();
    }
    css
}

/// Install `css`, replacing any provider this process installed before.
fn install(css: &str) {
    let Some(display) = gtk::gdk::Display::default() else {
        // No display (unit tests, headless runs): nothing to style.
        return;
    };
    PROVIDER.with(|slot| {
        let mut slot = slot.borrow_mut();
        if let Some(previous) = slot.take() {
            gtk::style_context_remove_provider_for_display(&display, &previous);
        }
        let provider = gtk::CssProvider::new();
        provider.load_from_string(css);
        gtk::style_context_add_provider_for_display(&display, &provider, PRIORITY);
        *slot = Some(provider);
    });
}

/// How many application-local stylesheets this process currently has
/// installed.
///
/// [`apply`] *replaces* the previous provider instead of stacking another
/// one, so this never grows past `1` however often the theme changes — and
/// stays `0` when there is no display to attach to.
pub fn provider_count() -> usize {
    PROVIDER.with(|slot| usize::from(slot.borrow().is_some()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_relink_every_variable_a_global_gtk_css_can_pin() {
        // The variables a user-level `~/.config/gtk-4.0/gtk.css` typically
        // hard-codes must all be re-linked, or the theme switch stays
        // invisible for those surfaces.
        for var in [
            "--window-bg-color",
            "--window-fg-color",
            "--view-bg-color",
            "--headerbar-bg-color",
            "--headerbar-border-color",
            "--sidebar-bg-color",
            "--secondary-sidebar-bg-color",
            "--card-bg-color",
            "--dialog-bg-color",
            "--popover-bg-color",
            "--thumbnail-bg-color",
            "--accent-bg-color",
            "--accent-fg-color",
            "--accent-color",
            "--destructive-bg-color",
            "--success-bg-color",
            "--warning-bg-color",
            "--error-bg-color",
            "--shade-color",
            "--scrollbar-outline-color",
        ] {
            assert!(
                TOKENS_CSS.contains(&format!("{var}: @")),
                "{var} is not re-linked to a libadwaita named colour"
            );
        }
    }

    #[test]
    fn tokens_never_hardcode_a_colour() {
        // Hard-coding hex values would freeze the palette and drift from
        // the installed libadwaita.
        assert!(!TOKENS_CSS.contains('#'), "tokens must use named colours");
        assert!(
            !TOKENS_CSS.contains("rgb("),
            "tokens must use named colours"
        );
    }

    #[test]
    fn typography_uses_inter_with_the_specified_weights() {
        assert!(TYPOGRAPHY_CSS.contains("font-family: Inter"));
        assert!(TYPOGRAPHY_CSS.contains("font-weight: 500"));
        for heading in [".title-1", ".title-2", ".title-3", ".title-4", ".heading"] {
            assert!(TYPOGRAPHY_CSS.contains(heading), "{heading} missing");
        }
        // Headings are declared after the universal rule so 600 beats 500.
        let star = TYPOGRAPHY_CSS.find("* {").expect("universal rule");
        let heading = TYPOGRAPHY_CSS
            .find(".title-1, .title-2")
            .expect("heading rule");
        assert!(star < heading, "heading rule must follow the body rule");
        assert!(
            TYPOGRAPHY_CSS.contains("font-weight: 600"),
            "headings must be SemiBold 600"
        );
    }

    #[test]
    fn document_is_the_tokens_plus_typography() {
        let doc = document();
        assert!(doc.starts_with(TOKENS_CSS));
        assert!(doc.contains(TYPOGRAPHY_CSS));
    }

    #[test]
    fn resolve_follows_the_system_only_when_asked_to() {
        assert!(!resolve(ThemeMode::Light, true));
        assert!(resolve(ThemeMode::Dark, false));
        assert!(resolve(ThemeMode::System, true));
        assert!(!resolve(ThemeMode::System, false));
    }

    #[test]
    fn each_original_palette_has_readable_foregrounds_and_accents() {
        fn luminance(rgb: u32) -> f64 {
            let linear = |shift: u32| {
                let v = f64::from((rgb >> shift) & 255) / 255.0;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(16) + 0.7152 * linear(8) + 0.0722 * linear(0)
        }
        let contrast = |a, b| {
            let (a, b) = (luminance(a), luminance(b));
            (a.max(b) + 0.05) / (a.min(b) + 0.05)
        };
        assert_eq!(Palette::ALL.len() - 1, 12);
        for palette in Palette::ALL.into_iter().filter(|p| *p != Palette::Default) {
            assert_ne!(swatch(palette, false), swatch(palette, true));
            for dark in [false, true] {
                let colors = palette_colors(palette, dark).unwrap();
                for surface in [colors.window, colors.view, colors.header, colors.card] {
                    assert!(contrast(surface, foreground(dark)) >= 4.5, "{palette:?}");
                    for accent in Accent::ALL {
                        let color = accent_color(accent, dark).unwrap_or(colors.accent);
                        assert!(contrast(surface, color) >= 4.5, "{palette:?} × {accent:?}");
                        assert!(
                            contrast(color, accent_foreground(dark)) >= 4.5,
                            "{accent:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn native_appearance_high_contrast_and_older_gtk_have_safe_fallbacks() {
        let native = appearance_document(Palette::Default, Accent::Theme, false, false, true);
        assert!(!native.contains("@define-color"));
        let high_contrast = appearance_document(Palette::Ocean, Accent::Red, false, true, true);
        assert!(!high_contrast.contains(TOKENS_CSS));
        assert!(!high_contrast.contains("@define-color window_bg_color"));
        let legacy = appearance_document(Palette::Ocean, Accent::Red, true, false, false);
        assert!(!legacy.contains(TOKENS_CSS));
        assert!(legacy.contains("@define-color window_bg_color #192933;"));
        assert!(legacy.contains("@define-color accent_bg_color #ffa9ad;"));
        assert!(!legacy.contains("@define-color destructive_bg_color"));
    }

    #[test]
    fn priority_sits_above_the_user_level() {
        assert_eq!(PRIORITY, gtk::STYLE_PROVIDER_PRIORITY_USER + 1);
        // Compile-time, because both sides are constants.
        const _: () = assert!(PRIORITY > gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
}
