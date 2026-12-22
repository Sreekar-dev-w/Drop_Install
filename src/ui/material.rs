//! Window-scoped style and accessibility wiring for native Liquid Glass.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk::{gdk, gio, glib};

use crate::storage::settings::glass_preset;
use crate::ui::glass::{GlassContainer, GlassStyle};

const CSS: &str = include_str!("../../data/style/liquid-glass.css");
const OPACITY_CLASSES: [&str; 3] = ["lg-clear", "lg-balanced", "lg-frosted"];

thread_local! {
    static WINDOWS: RefCell<Vec<Weak<Material>>> = const { RefCell::new(Vec::new()) };
    static STYLED_DISPLAYS: RefCell<Vec<glib::WeakRef<gdk::Display>>> = const { RefCell::new(Vec::new()) };
}

pub(super) struct Material {
    window: glib::WeakRef<adw::ApplicationWindow>,
    surfaces: RefCell<Vec<glib::WeakRef<GlassContainer>>>,
    opacity: Cell<u8>,
    motion: Cell<bool>,
    preference_sources: Vec<(gio::Settings, &'static str)>,
    desktop_signals: RefCell<Vec<glib::SignalHandlerId>>,
}

impl Material {
    pub(super) fn new(window: &adw::ApplicationWindow) -> Rc<Self> {
        install_css(&WidgetExt::display(window));
        window.add_css_class("drop-liquid-glass");
        let material = Rc::new(Self {
            window: window.downgrade(),
            surfaces: RefCell::new(Vec::new()),
            opacity: Cell::new(78),
            motion: Cell::new(false),
            preference_sources: transparency_sources(),
            desktop_signals: RefCell::new(Vec::new()),
        });
        for (settings, key) in &material.preference_sources {
            let weak = Rc::downgrade(&material);
            let signal = settings.connect_changed(Some(key), move |_, _| {
                if let Some(material) = weak.upgrade() {
                    material.refresh();
                }
            });
            material.desktop_signals.borrow_mut().push(signal);
        }
        WINDOWS.with(|windows| windows.borrow_mut().push(Rc::downgrade(&material)));
        material
    }

    pub(super) fn update(&self, opacity: u8, motion: bool) {
        self.opacity.set(glass_preset(i64::from(opacity)));
        self.motion.set(motion);
        self.refresh();
    }

    pub(super) fn surface(&self, child: &impl IsA<gtk::Widget>) -> GlassContainer {
        let glass = GlassContainer::new(child);
        glass.add_css_class("lg-glass");
        if let Some((_, style)) = self.style() {
            glass.apply_style(style);
        }
        let mut surfaces = self.surfaces.borrow_mut();
        surfaces.retain(|glass| glass.upgrade().is_some());
        surfaces.push(glass.downgrade());
        glass
    }

    fn style(&self) -> Option<(adw::ApplicationWindow, GlassStyle)> {
        let window = self.window.upgrade()?;
        let manager = adw::StyleManager::for_display(&WidgetExt::display(&window));
        let dark = manager.is_dark();
        let reduce = self
            .preference_sources
            .iter()
            .any(|(settings, key)| settings.boolean(key));
        let (alpha, motion, accessible) = effective(
            self.opacity.get(),
            self.motion.get(),
            manager.is_high_contrast(),
            reduce,
        );
        // Read the resolved theme, including an unsaved Theme Gallery preview.
        #[allow(deprecated)] // GTK 4.12 compatibility for existing named colors.
        let lookup = |name| window.style_context().lookup_color(name);
        let surface = lookup("card_bg_color").unwrap_or_else(|| {
            if dark {
                gdk::RGBA::new(0.13, 0.14, 0.18, 1.0)
            } else {
                gdk::RGBA::WHITE
            }
        });
        let accent = lookup("accent_color").unwrap_or(gdk::RGBA::new(0.24, 0.52, 0.96, 1.0));
        let surface = if accessible {
            surface
        } else {
            text_surface(surface, dark)
        };
        Some((
            window,
            GlassStyle {
                dark,
                high_contrast: accessible,
                motion,
                alpha,
                surface,
                accent,
            },
        ))
    }

    fn refresh(&self) {
        let Some((window, style)) = self.style() else {
            return;
        };
        let class = match self.opacity.get() {
            58 => OPACITY_CLASSES[0],
            92 => OPACITY_CLASSES[2],
            _ => OPACITY_CLASSES[1],
        };
        for name in OPACITY_CLASSES {
            if name == class {
                window.add_css_class(name);
            } else {
                window.remove_css_class(name);
            }
        }
        let (active_scheme, inactive_scheme) = if style.dark {
            ("lg-dark", "lg-light")
        } else {
            ("lg-light", "lg-dark")
        };
        window.remove_css_class(inactive_scheme);
        window.add_css_class(active_scheme);
        if style.high_contrast {
            window.add_css_class("lg-accessible");
        } else {
            window.remove_css_class("lg-accessible");
        }
        self.surfaces.borrow_mut().retain(|reference| {
            if let Some(glass) = reference.upgrade() {
                glass.apply_style(style);
                true
            } else {
                false
            }
        });
    }
}

impl Drop for Material {
    fn drop(&mut self) {
        for ((settings, _), signal) in self
            .preference_sources
            .iter()
            .zip(self.desktop_signals.get_mut().drain(..))
        {
            settings.disconnect(signal);
        }
    }
}

pub(super) fn refresh_theme() {
    WINDOWS.with(|windows| {
        windows.borrow_mut().retain(|session| {
            if let Some(session) = session.upgrade() {
                session.refresh();
                true
            } else {
                false
            }
        })
    });
}

fn text_surface(surface: gdk::RGBA, dark: bool) -> gdk::RGBA {
    let channels = [surface.red(), surface.green(), surface.blue()];
    // Scale toward black or white as a unit. Clipping each channel
    // independently made saturated palettes converge on the same gray tint.
    let [r, g, b] = if dark {
        let scale = 0.20 / channels.into_iter().fold(0.20, f32::max);
        channels.map(|channel| channel * scale)
    } else {
        let scale = 0.14
            / channels
                .map(|channel| 1.0 - channel)
                .into_iter()
                .fold(0.14, f32::max);
        channels.map(|channel| 1.0 - (1.0 - channel) * scale)
    };
    gdk::RGBA::new(r, g, b, 1.0)
}

fn effective(
    opacity: u8,
    motion: bool,
    high_contrast: bool,
    reduce_transparency: bool,
) -> (f32, bool, bool) {
    if high_contrast || reduce_transparency {
        (1.0, false, true)
    } else {
        (
            f32::from(glass_preset(i64::from(opacity))) / 100.0,
            motion,
            false,
        )
    }
}

fn transparency_sources() -> Vec<(gio::Settings, &'static str)> {
    // No cross-desktop Wayland transparency preference is guaranteed. Only
    // query installed desktop schemas that actually expose a boolean hint.
    let Some(source) = gio::SettingsSchemaSource::default() else {
        return Vec::new();
    };
    let mut sources = Vec::new();
    for schema in [
        "org.gnome.desktop.interface",
        "org.gnome.desktop.a11y.interface",
    ] {
        if let Some(schema) = source.lookup(schema, true) {
            for key in ["reduce-transparency", "reduced-transparency"] {
                if schema.has_key(key) && schema.key(key).value_type() == glib::VariantTy::BOOLEAN {
                    sources.push((
                        gio::Settings::new_full(&schema, gio::SettingsBackend::NONE, None),
                        key,
                    ));
                }
            }
        }
    }
    sources
}

fn install_css(display: &gdk::Display) {
    STYLED_DISPLAYS.with(|displays| {
        let mut displays = displays.borrow_mut();
        displays.retain(|display| display.upgrade().is_some());
        if displays
            .iter()
            .any(|item| item.upgrade().as_ref() == Some(display))
        {
            return;
        }
        let provider = gtk::CssProvider::new();
        provider.load_from_string(CSS);
        gtk::style_context_add_provider_for_display(
            display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        displays.push(display.downgrade());
    });
}

/// Pad actual scroll content, not the viewport: it can move under the blur,
/// but the first and last controls still have room to scroll fully into view.
pub(super) fn reserve_bar_space(
    toolbar: &adw::ToolbarView,
    child: &impl IsA<gtk::Widget>,
    top: Option<i32>,
    bottom: Option<i32>,
) {
    for (source, destination, padding) in [
        ("top-bar-height", "margin-top", top),
        ("bottom-bar-height", "margin-bottom", bottom),
    ] {
        if let Some(padding) = padding {
            toolbar
                .bind_property(source, child, destination)
                .transform_to(move |_, height: i32| Some(height.saturating_add(padding)))
                .sync_create()
                .build();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optical_fill_retains_aa_contrast_for_theme_body_text() {
        use crate::ui::glass::{MIN_ALPHA, SAMPLE_OPACITY};
        let mix =
            |base: f32, overlay: f32, opacity: f32| base * (1.0 - opacity) + overlay * opacity;
        let transmitted = (1.0 - MIN_ALPHA) * SAMPLE_OPACITY as f32;
        // Model hostile white/black in-app content and the worst compositor
        // color channel. Use peak highlight/shadow strength everywhere.
        let dark = text_surface(gdk::RGBA::WHITE, true).red();
        let dark = [transmitted, 0.033, 0.075, 0.036]
            .into_iter()
            .fold(dark, |value, opacity| mix(value, 1.0, opacity));
        let light = text_surface(gdk::RGBA::BLACK, false).red();
        let light = [transmitted, 0.035, 0.16]
            .into_iter()
            .fold(light, |value, opacity| mix(value, 0.0, opacity));
        let linear = |v: f32| {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        assert!((linear(0.95) + 0.05) / (linear(dark) + 0.05) >= 4.5);
        assert!((linear(light) + 0.05) / (linear(0.145) + 0.05) >= 4.5);
    }

    #[test]
    fn accessibility_clears_translucency_and_motion_independently() {
        assert_eq!(effective(58, true, false, false), (0.58, true, false));
        assert_eq!(effective(78, false, false, false), (0.78, false, false));
        assert_eq!(effective(58, true, true, false), (1.0, false, true));
        assert_eq!(effective(58, true, false, true), (1.0, false, true));
    }
}
