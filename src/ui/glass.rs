//! A single-child glass surface. Only a separate branch of the widget tree is sampled;
//! the child is rendered normally, above and outside every material effect.

use std::cell::{Cell, RefCell};

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene, gsk};

const CORNER_RADIUS: f32 = 18.0;
const BLUR_RADIUS: f32 = 14.0;
const DEFAULT_ALPHA: f32 = 0.88;
pub(super) const MIN_ALPHA: f32 = 0.81;
pub(super) const SAMPLE_OPACITY: f64 = 0.84;

/// Effective style, resolved by the owner whenever theme or motion policy changes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlassStyle {
    pub dark: bool,
    pub high_contrast: bool,
    pub motion: bool,
    /// Tint opacity above the sample. A minimum keeps the foreground readable.
    pub alpha: f32,
    pub accent: gdk::RGBA,
    /// Palette surface chosen to contrast with the child's themed foreground.
    pub surface: gdk::RGBA,
}

impl Default for GlassStyle {
    fn default() -> Self {
        Self {
            dark: false,
            high_contrast: false,
            motion: false,
            alpha: DEFAULT_ALPHA,
            accent: gdk::RGBA::new(0.21, 0.52, 0.89, 1.0),
            surface: gdk::RGBA::new(0.96, 0.97, 0.99, 1.0),
        }
    }
}

impl GlassStyle {
    fn tint_alpha(self) -> f32 {
        if self.high_contrast {
            1.0
        } else if self.alpha.is_finite() {
            self.alpha.clamp(MIN_ALPHA, 1.0)
        } else {
            DEFAULT_ALPHA
        }
    }

    fn samples_backdrop(self) -> bool {
        self.tint_alpha() < 1.0
    }

    fn tracks_pointer(self) -> bool {
        self.motion && !self.high_contrast
    }
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Glass {
        pub(super) style: Cell<GlassStyle>,
        // GtkWidgetPaintable observes its widget without owning a reference.
        pub(super) backdrop: RefCell<Option<gtk::WidgetPaintable>>,
        pub(super) pointer: Cell<Option<(f32, f32)>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Glass {
        const NAME: &'static str = "DropInstallGlass";
        type Type = super::Glass;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_layout_manager_type::<gtk::BinLayout>();
            klass.set_css_name("dropinstall-glass");
            klass.set_accessible_role(gtk::AccessibleRole::Group);
        }
    }

    impl ObjectImpl for Glass {
        fn constructed(&self) {
            self.parent_constructed();
            let widget = self.obj();
            let motion = gtk::EventControllerMotion::new();
            motion.set_propagation_phase(gtk::PropagationPhase::Capture);
            let weak = widget.downgrade();
            let update = move |_: &gtk::EventControllerMotion, x, y| {
                if let Some(widget) = weak.upgrade() {
                    widget.update_pointer(x, y);
                }
            };
            motion.connect_enter(update.clone());
            motion.connect_motion(update);
            let weak = widget.downgrade();
            motion.connect_leave(move |_| {
                if let Some(widget) = weak.upgrade()
                    && widget.imp().pointer.take().is_some()
                {
                    widget.queue_draw();
                }
            });
            widget.add_controller(motion);
        }

        fn dispose(&self) {
            self.backdrop.take();
            if let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for Glass {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            let width = widget.width() as f32;
            let height = widget.height() as f32;
            if width > 0.0 && height > 0.0 {
                let bounds = graphene::Rect::new(0.0, 0.0, width, height);
                let radius = if widget.has_css_class("lg-pill") {
                    width.min(height) * 0.5
                } else {
                    CORNER_RADIUS
                };
                let outline = gsk::RoundedRect::from_rect(bounds, radius);
                let style = self.style.get();
                let base = with_alpha(style.surface, 1.0);

                if !style.high_contrast {
                    snapshot_depth(snapshot, &outline, style.dark);
                }
                snapshot.push_rounded_clip(&outline);
                snapshot.append_color(&base, &bounds);
                if style.samples_backdrop() && widget.snapshot_backdrop(snapshot, &bounds) {
                    snapshot.append_color(&with_alpha(base, style.tint_alpha()), &bounds);
                }
                if !style.high_contrast {
                    snapshot_finish(snapshot, &bounds, radius, style, self.pointer.get());
                }
                snapshot.pop();

                if style.high_contrast {
                    snapshot.append_border(&outline, &[1.0; 4], &[widget.color(); 4]);
                } else {
                    snapshot_rim(snapshot, &bounds, &outline, style.dark);
                    snapshot_prism(snapshot, &bounds, radius);
                }
            }

            if let Some(child) = widget.first_child() {
                widget.snapshot_child(&child, snapshot);
            }
        }

        fn unmap(&self) {
            if self.pointer.take().is_some() {
                self.obj().queue_draw();
            }
            self.parent_unmap();
        }
    }
}

glib::wrapper! {
    pub struct Glass(ObjectSubclass<imp::Glass>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

pub type GlassContainer = Glass;

impl Glass {
    /// Wrap an unparented child. The owner supplies any desired child margins.
    pub fn new(child: &impl IsA<gtk::Widget>) -> Self {
        assert!(
            child.as_ref().parent().is_none(),
            "Glass child is already parented"
        );
        let widget: Self = glib::Object::new();
        child.as_ref().set_parent(&widget);
        widget
    }

    /// Observe a separate content branch, such as the content of an
    /// `AdwToolbarView` while this surface is in one of its bars. May be
    /// called before parenting. Ancestors, descendants, other Glass surfaces
    /// and widgets on a different root cannot supply the sample.
    pub fn set_backdrop(&self, backdrop: &impl IsA<gtk::Widget>) {
        let backdrop = backdrop.as_ref();
        let paintable = if backdrop.is::<Glass>() {
            None
        } else {
            let paintable = gtk::WidgetPaintable::new(Some(backdrop));
            let weak = self.downgrade();
            // WidgetPaintable emits invalidate-contents for a new frame, also
            // when its size changes. The owner is never captured strongly.
            paintable.connect_invalidate_contents(move |paintable| {
                if let Some(widget) = weak.upgrade()
                    && widget.is_mapped()
                    && widget.imp().style.get().samples_backdrop()
                    && paintable
                        .widget()
                        .is_none_or(|source| widget.can_sample(&source))
                {
                    widget.queue_draw();
                }
            });
            Some(paintable)
        };
        self.imp().backdrop.replace(paintable);
        self.queue_draw();
    }

    /// Update the appearance without starting an animation or frame clock.
    pub fn apply_style(&self, style: GlassStyle) {
        if self.imp().style.replace(style) != style {
            if !style.tracks_pointer() {
                // Retain the fixed specular finish, not a stale hover position.
                self.imp().pointer.set(None);
            }
            self.queue_draw();
        }
    }

    fn update_pointer(&self, x: f64, y: f64) {
        let imp = self.imp();
        if imp.style.get().tracks_pointer() {
            let next = pointer_position(x, y, self.width(), self.height());
            if imp.pointer.replace(next) != next {
                self.queue_draw();
            }
        }
    }

    fn can_sample(&self, source: &gtk::Widget) -> bool {
        let widget: &gtk::Widget = self.upcast_ref();
        widget != source
            && self
                .root()
                .is_some_and(|root| source.root().as_ref() == Some(&root))
            && !widget.is_ancestor(source)
            && !source.is_ancestor(widget)
    }

    fn snapshot_backdrop(&self, snapshot: &gtk::Snapshot, bounds: &graphene::Rect) -> bool {
        let backdrop = self.imp().backdrop.borrow();
        let Some(paintable) = backdrop.as_ref() else {
            return false;
        };
        let Some(source) = paintable
            .widget()
            .filter(|w| w.is_mapped() && self.can_sample(w))
        else {
            return false;
        };
        let Some((offset, scale_x, scale_y)) =
            source.compute_transform(self).and_then(sample_transform)
        else {
            return false;
        };
        let Some(source_bounds) = source.compute_bounds(&source) else {
            return false;
        };

        // A static image reads the sibling's cached render node, not its live
        // snapshot vfunc. Keep its native size and restore its local origin
        // before mapping it to our coordinate space.
        let image = paintable.current_image();
        let (width, height) = (image.intrinsic_width(), image.intrinsic_height());
        if width <= 0 || height <= 0 {
            return false;
        }

        snapshot.push_opacity(SAMPLE_OPACITY);
        snapshot.push_blur(f64::from(BLUR_RADIUS));
        // Do not blur the full sibling texture. Leave padding for the blur
        // kernel so the visible edge is clipped only after the blur.
        let pad = BLUR_RADIUS * 2.0;
        let sample_bounds = graphene::Rect::new(
            bounds.x() - pad,
            bounds.y() - pad,
            bounds.width() + 2.0 * pad,
            bounds.height() + 2.0 * pad,
        );
        snapshot.push_clip(&sample_bounds);
        snapshot.save();
        // A small center-anchored magnification makes the sample bend at
        // the rim. The clip and blur keep this local to the floating pill.
        let center = graphene::Point::new(bounds.width() * 0.5, bounds.height() * 0.5);
        snapshot.translate(&center);
        snapshot.scale(1.035, 1.035);
        snapshot.translate(&graphene::Point::new(-center.x(), -center.y()));
        snapshot.translate(&offset);
        if scale_x != 1.0 || scale_y != 1.0 {
            snapshot.scale(scale_x, scale_y);
        }
        snapshot.translate(&graphene::Point::new(source_bounds.x(), source_bounds.y()));
        image.snapshot(snapshot, f64::from(width), f64::from(height));
        snapshot.restore();
        snapshot.pop(); // sampling bounds
        snapshot.pop(); // blur
        snapshot.pop(); // opacity
        true
    }
}

fn sample_transform(matrix: graphene::Matrix) -> Option<(graphene::Point, f32, f32)> {
    // Emit ordinary GSK translate/scale nodes, not a generic 3D matrix:
    // inverse widget transforms have small float errors even for translation,
    // and the Cairo renderer cannot draw an arbitrary matrix transform.
    // Rotated, skewed, or perspective backdrops fall back to the static finish.
    let w = matrix.value(3, 3);
    if !w.is_finite() || w.abs() < f32::EPSILON {
        return None;
    }
    for (row, col) in [(0, 1), (1, 0), (0, 3), (1, 3)] {
        let component = matrix.value(row, col) / w;
        if !component.is_finite() || component.abs() > 1e-6 {
            return None;
        }
    }
    let x = matrix.value(3, 0) / w;
    let y = matrix.value(3, 1) / w;
    let sx = matrix.value(0, 0) / w;
    let sy = matrix.value(1, 1) / w;
    (x.is_finite() && y.is_finite() && sx.is_finite() && sy.is_finite() && sx != 0.0 && sy != 0.0)
        .then_some((graphene::Point::new(x, y), sx, sy))
}

fn pointer_position(x: f64, y: f64, width: i32, height: i32) -> Option<(f32, f32)> {
    (x >= 0.0 && x < f64::from(width) && y >= 0.0 && y < f64::from(height))
        .then_some((x as f32, y as f32))
}

fn with_alpha(mut color: gdk::RGBA, alpha: f32) -> gdk::RGBA {
    color.set_alpha(alpha);
    color
}

fn stop(offset: f32, color: gdk::RGBA, alpha: f32) -> gsk::ColorStop {
    gsk::ColorStop::new(offset, with_alpha(color, alpha))
}

fn snapshot_finish(
    snapshot: &gtk::Snapshot,
    bounds: &graphene::Rect,
    corner_radius: f32,
    style: GlassStyle,
    pointer: Option<(f32, f32)>,
) {
    let (width, height) = (bounds.width(), bounds.height());
    let (top, shoulder, shade) = if style.dark {
        // MacTahoe's header-button ramp uses white at 3% and 2%;
        // finish the expanded card below it with a local lower bevel.
        (0.03, 0.02, 0.095)
    } else {
        (0.30, 0.07, 0.035)
    };
    snapshot.append_linear_gradient(
        bounds,
        &graphene::Point::zero(),
        &graphene::Point::new(0.0, height),
        &[
            stop(0.0, gdk::RGBA::WHITE, top),
            stop(0.18, gdk::RGBA::WHITE, shoulder),
            stop(0.54, gdk::RGBA::WHITE, 0.0),
            stop(0.72, gdk::RGBA::BLACK, 0.0),
            stop(1.0, gdk::RGBA::BLACK, shade),
        ],
    );

    // A restrained spectrum on one corner. The accent anchors the spectrum
    // to the active palette instead of tinting the entire text area.
    snapshot.append_radial_gradient(
        bounds,
        &graphene::Point::new(corner_radius * 0.67, 0.0),
        (width * 0.44).clamp(1.0, 150.0),
        (height * 0.54).clamp(1.0, 84.0),
        0.0,
        1.0,
        &[
            stop(0.0, style.accent, if style.dark { 0.075 } else { 0.16 }),
            stop(0.36, gdk::RGBA::new(0.45, 0.75, 1.0, 1.0), 0.056),
            stop(0.69, gdk::RGBA::new(0.87, 0.58, 0.97, 1.0), 0.032),
            stop(1.0, style.accent, 0.0),
        ],
    );

    if let Some((x, y)) = pointer.filter(|_| style.tracks_pointer()) {
        let radius = width.min(height).clamp(36.0, 145.0);
        snapshot.append_radial_gradient(
            bounds,
            &graphene::Point::new(x, y),
            radius,
            radius * 0.76,
            0.0,
            1.0,
            &[
                stop(0.0, gdk::RGBA::WHITE, if style.dark { 0.036 } else { 0.26 }),
                stop(1.0, gdk::RGBA::WHITE, 0.0),
            ],
        );
    }
}

fn snapshot_depth(snapshot: &gtk::Snapshot, outline: &gsk::RoundedRect, dark: bool) {
    // The short 0 3px 8px / 15% black contact shadow follows MacTahoe's
    // GTK4 header-normal recipe. A broader falloff separates stacked cards.
    snapshot.append_outset_shadow(
        outline,
        &with_alpha(gdk::RGBA::BLACK, if dark { 0.24 } else { 0.075 }),
        0.0,
        7.0,
        0.0,
        18.0,
    );
    snapshot.append_outset_shadow(
        outline,
        &with_alpha(gdk::RGBA::BLACK, 0.15),
        0.0,
        3.0,
        0.0,
        8.0,
    );
}

fn snapshot_rim(
    snapshot: &gtk::Snapshot,
    bounds: &graphene::Rect,
    outline: &gsk::RoundedRect,
    dark: bool,
) {
    let diagonal = (bounds.width() + bounds.height()) * 0.5;
    let (bright, mid, low, tail) = if dark {
        (0.24, 0.16, 0.05, 0.13)
    } else {
        (0.55, 0.34, 0.12, 0.22)
    };
    snapshot.push_mask(gsk::MaskMode::Alpha);
    snapshot.append_border(outline, &[1.5; 4], &[gdk::RGBA::WHITE; 4]);
    snapshot.pop(); // alpha mask
    snapshot.append_linear_gradient(
        bounds,
        &graphene::Point::zero(),
        &graphene::Point::new(diagonal, diagonal),
        &[
            stop(0.0, gdk::RGBA::WHITE, bright),
            stop(0.32, gdk::RGBA::WHITE, mid),
            stop(0.68, gdk::RGBA::WHITE, low),
            stop(1.0, gdk::RGBA::WHITE, tail),
        ],
    );
    snapshot.pop(); // masked gradient
    // Inner edge lighting is under the child, never over its glyphs.
    snapshot.append_inset_shadow(
        outline,
        &with_alpha(gdk::RGBA::WHITE, if dark { 0.08 } else { 0.22 }),
        0.0,
        1.0,
        0.0,
        1.0,
    );
}

fn snapshot_prism(snapshot: &gtk::Snapshot, bounds: &graphene::Rect, radius: f32) {
    use std::f64::consts::{FRAC_PI_2, PI};
    let outer = f64::from(radius.min(bounds.width().min(bounds.height()) * 0.5));
    if outer <= 3.0 {
        return;
    }
    let inner = outer - 2.1;
    let cr = snapshot.append_cairo(bounds);
    cr.set_line_width(0.6);
    cr.set_line_cap(gtk::cairo::LineCap::Round);
    cr.set_source_rgba(110.0 / 255.0, 220.0 / 255.0, 1.0, 0.22);
    cr.arc(outer, outer, inner, PI * 1.08, PI * 1.44);
    let _ = cr.stroke();
    cr.set_source_rgba(1.0, 160.0 / 255.0, 210.0 / 255.0, 0.18);
    cr.arc(
        f64::from(bounds.width()) - outer,
        f64::from(bounds.height()) - outer,
        inner,
        FRAC_PI_2 * 0.12,
        FRAC_PI_2 * 0.92,
    );
    let _ = cr.stroke();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn high_contrast_always_disables_sampling_and_sheen() {
        let style = GlassStyle {
            high_contrast: true,
            motion: true,
            alpha: 0.2,
            ..GlassStyle::default()
        };
        assert_eq!(style.tint_alpha(), 1.0);
        assert!(!style.samples_backdrop());
        assert!(!style.tracks_pointer());
    }

    #[test]
    fn reduced_motion_keeps_the_static_material() {
        let mut style = GlassStyle::default();
        assert!(!style.tracks_pointer());
        assert!(style.samples_backdrop());
        style.motion = true;
        assert!(style.tracks_pointer());
    }

    #[test]
    fn clamps_tint_and_skips_invisible_blur() {
        let mut style = GlassStyle {
            alpha: f32::NAN,
            ..GlassStyle::default()
        };
        assert_eq!(style.tint_alpha(), DEFAULT_ALPHA);
        style.alpha = 0.0;
        assert_eq!(style.tint_alpha(), MIN_ALPHA);
        style.alpha = 42.0;
        assert_eq!(style.tint_alpha(), 1.0);
        assert!(!style.samples_backdrop());
    }

    #[test]
    fn sample_transform_preserves_native_translation_and_axis_scale() {
        let transform = graphene::Matrix::from_2d(1.0, 0.0, 0.0, 1.5, -230.0, -51.0);
        let (offset, sx, sy) = sample_transform(transform).unwrap();
        assert_eq!((offset.x(), offset.y(), sx, sy), (-230.0, -51.0, 1.0, 1.5));
        let skewed = graphene::Matrix::from_2d(1.0, 0.25, 0.0, 1.0, 0.0, 0.0);
        assert!(sample_transform(skewed).is_none());
    }

    #[test]
    fn motion_only_tracks_pointer_inside_the_surface() {
        assert_eq!(pointer_position(20.5, 30.25, 100, 60), Some((20.5, 30.25)));
        assert_eq!(pointer_position(100.0, 0.0, 100, 60), None);
        assert_eq!(pointer_position(0.0, -0.5, 100, 60), None);
        assert_eq!(pointer_position(f64::NAN, 0.0, 100, 60), None);
        assert_eq!(pointer_position(0.0, 0.0, 0, 60), None);
    }
}
