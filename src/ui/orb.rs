//! Native, indeterminate installation indicator, inspired by Thinking Orbs.
//!
//! The latitude lattice, perspective and sweeping meridian adapt the globe
//! mode by Jakub Antalik (Copyright (c) 2026, MIT). See `docs/animation.md`
//! and `docs/licenses/thinking-orbs.MIT.txt` for sources and the license.

use std::cell::RefCell;
use std::f64::consts::{PI, TAU};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{cairo, gdk, glib};

use crate::installer::InstallOutcome;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Phase {
    Idle,
    Working,
    Verifying,
    Completed,
    Failed,
    Cancelled,
}

impl Phase {
    pub(super) fn from_outcome(outcome: &InstallOutcome) -> Self {
        match (outcome.cancelled, outcome.success) {
            (true, _) => Self::Cancelled,
            (false, true) => Self::Completed,
            (false, false) => Self::Failed,
        }
    }

    pub(super) fn indicator(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Completed => Some(("emblem-ok-symbolic", "Done")),
            Self::Failed => Some(("dialog-error-symbolic", "Failed")),
            Self::Cancelled => Some(("media-playback-stop-symbolic", "Cancelled")),
            _ => None,
        }
    }

    fn profile(self) -> Option<Profile> {
        let (spin, ripple, focus) = match self {
            Self::Idle => (0.16, 0.32, 0.22),
            Self::Working => (0.66, 1.52, 0.70),
            Self::Verifying => (0.10, 0.64, 1.0),
            Self::Completed | Self::Failed | Self::Cancelled => return None,
        };
        Some(Profile {
            spin,
            ripple,
            focus,
        })
    }
}

#[derive(Clone, Copy)]
struct Profile {
    spin: f64,
    ripple: f64,
    focus: f64,
}

struct Pose {
    spin: f64,
    ripple: f64,
    focus: f64,
    breath: f64,
}

impl Default for Pose {
    fn default() -> Self {
        Self {
            spin: 0.35,
            ripple: 0.7,
            focus: 0.22,
            breath: 0.0,
        }
    }
}

impl Pose {
    fn advance(&mut self, seconds: f64, profile: Profile) {
        self.spin = (self.spin + seconds * profile.spin) % TAU;
        self.ripple = (self.ripple + seconds * profile.ripple) % TAU;
        self.breath = (self.breath + seconds * 1.25) % TAU;
        // Ease the change in emphasis without resetting the sphere's pose.
        self.focus += (profile.focus - self.focus) * (seconds * 6.0).min(1.0);
    }
}

#[derive(Clone, Copy)]
struct MotionPolicy {
    enabled: bool,
    reduced: bool,
}

impl MotionPolicy {
    fn can_tick(self, phase: Phase, mapped: bool, minimized: bool, system_enabled: bool) -> bool {
        self.enabled
            && !self.reduced
            && system_enabled
            && mapped
            && !minimized
            && phase.profile().is_some()
    }
}

struct State {
    phase: Phase,
    policy: MotionPolicy,
    pose: Pose,
    tick: Option<gtk::TickCallbackId>,
    last_frame: Option<i64>,
    settings_watch: Option<(gtk::Settings, glib::SignalHandlerId)>,
    window_watch: Option<(gdk::Toplevel, glib::SignalHandlerId)>,
}

impl State {
    fn stop_tick(&mut self) {
        if let Some(tick) = self.tick.take() {
            tick.remove();
        }
        self.last_frame = None;
    }

    fn disconnect(&mut self) {
        self.stop_tick();
        if let Some((settings, id)) = self.settings_watch.take() {
            settings.disconnect(id);
        }
        if let Some((toplevel, id)) = self.window_watch.take() {
            toplevel.disconnect(id);
        }
    }
}

/// Owns the installation page's drawing area and its main-thread state.
pub(super) struct InstallOrb {
    area: gtk::DrawingArea,
    state: Rc<RefCell<State>>,
}

impl InstallOrb {
    pub(super) fn new(animations: bool, reduced_motion: bool) -> Self {
        let area = gtk::DrawingArea::builder()
            .content_width(96)
            .content_height(96)
            .halign(gtk::Align::Center)
            .accessible_role(gtk::AccessibleRole::Presentation)
            .build();
        // Resolve ink from the widget's computed CSS, including the active
        // DropInstall/libadwaita accent and high-contrast styles.
        area.add_css_class("accent");
        let state = Rc::new(RefCell::new(State {
            phase: Phase::Idle,
            policy: MotionPolicy {
                enabled: animations,
                reduced: reduced_motion,
            },
            pose: Pose::default(),
            tick: None,
            last_frame: None,
            settings_watch: None,
            window_watch: None,
        }));

        let points = sphere_points();
        let paint_state = state.clone();
        area.set_draw_func(move |area, cr, width, height| {
            draw(
                &points,
                &paint_state.borrow().pose,
                area.color(),
                cr,
                width,
                height,
            );
        });

        let map_state = state.clone();
        area.connect_map(move |area| {
            connect_visibility(area, &map_state);
            sync_tick(area, &map_state);
        });
        let unmap_state = state.clone();
        area.connect_unmap(move |_| unmap_state.borrow_mut().disconnect());
        Self { area, state }
    }

    pub(super) fn widget(&self) -> &gtk::DrawingArea {
        &self.area
    }

    pub(super) fn set_phase(&self, phase: Phase) {
        let mut state = self.state.borrow_mut();
        if state.phase == phase || state.phase.indicator().is_some() {
            return;
        }
        state.phase = phase;
        if phase.indicator().is_some() {
            state.disconnect();
        }
        drop(state);
        sync_tick(&self.area, &self.state);
    }
}

impl Drop for InstallOrb {
    fn drop(&mut self) {
        self.state.borrow_mut().disconnect();
    }
}

fn connect_visibility(area: &gtk::DrawingArea, state: &Rc<RefCell<State>>) {
    if state.borrow().phase.indicator().is_some() {
        return;
    }
    let settings = area.settings();
    // The observers are scoped to the mapped page; neither observer owns
    // the drawing area or its state.
    let notify = {
        let area = area.downgrade();
        let state = Rc::downgrade(state);
        move || {
            if let (Some(area), Some(state)) = (area.upgrade(), state.upgrade()) {
                sync_tick(&area, &state);
            }
        }
    };
    let settings_notify = notify.clone();
    let id = settings.connect_gtk_enable_animations_notify(move |_| settings_notify());
    state.borrow_mut().settings_watch = Some((settings, id));

    if let Some(toplevel) = area
        .native()
        .and_then(|native| native.surface())
        .and_then(|surface| surface.dynamic_cast::<gdk::Toplevel>().ok())
    {
        let id = toplevel.connect_state_notify(move |_| notify());
        state.borrow_mut().window_watch = Some((toplevel, id));
    }
}

fn sync_tick(area: &gtk::DrawingArea, state: &Rc<RefCell<State>>) {
    let mut current = state.borrow_mut();
    let minimized = current
        .window_watch
        .as_ref()
        .is_some_and(|(window, _)| window.state().contains(gdk::ToplevelState::MINIMIZED));
    if !current.policy.can_tick(
        current.phase,
        area.is_mapped(),
        minimized,
        area.settings().is_gtk_enable_animations(),
    ) {
        current.stop_tick();
    } else if current.tick.is_none() {
        let state = state.clone();
        current.tick = Some(area.add_tick_callback(move |area, clock| {
            let mut state = state.borrow_mut();
            let Some(profile) = state.phase.profile() else {
                state.tick.take();
                return glib::ControlFlow::Break;
            };
            let now = clock.frame_time();
            if let Some(previous) = state.last_frame {
                let elapsed = now - previous;
                // On high-refresh displays, redraw at about 60 fps at most.
                if elapsed < 16_000 {
                    return glib::ControlFlow::Continue;
                }
                // If the compositor stalls the frame clock, resume smoothly.
                state
                    .pose
                    .advance(elapsed.min(100_000) as f64 / 1e6, profile);
                area.queue_draw();
            }
            state.last_frame = Some(now);
            glib::ControlFlow::Continue
        }));
    }
}

#[derive(Clone, Copy)]
struct Point {
    x: f64,
    y: f64,
    z: f64,
    longitude: f64,
}

fn sphere_points() -> Vec<Point> {
    const RINGS: u32 = 12;
    (0..=RINGS)
        .flat_map(|ring| {
            let (y, radius) = (f64::from(ring) / f64::from(RINGS) * PI - PI / 2.0).sin_cos();
            let count = (radius * 22.0).round().max(1.0) as u32;
            (0..count).map(move |index| {
                let longitude = TAU * f64::from(index) / f64::from(count);
                let (z, x) = longitude.sin_cos();
                Point {
                    x: x * radius,
                    y,
                    z: z * radius,
                    longitude,
                }
            })
        })
        .collect()
}

fn draw(
    points: &[Point],
    pose: &Pose,
    ink: gdk::RGBA,
    cr: &cairo::Context,
    width: i32,
    height: i32,
) {
    let size = f64::from(width.min(height));
    if size <= 0.0 {
        return;
    }
    let (cx, cy) = (f64::from(width) / 2.0, f64::from(height) / 2.0);
    let orbital_radius = size * (0.404 + 0.012 * pose.breath.sin());
    let (sin_spin, cos_spin) = pose.spin.sin_cos();
    let (sin_tilt, cos_tilt) = 0.38_f64.sin_cos();
    let (red, green, blue) = (ink.red().into(), ink.green().into(), ink.blue().into());

    // Each dot has the same ink but different opacity; its compositing is
    // order-independent, so the renderer needs no frame allocations or sort.
    for point in points {
        let x = point.x * cos_spin + point.z * sin_spin;
        let z = point.z * cos_spin - point.x * sin_spin;
        let y = point.y * cos_tilt - z * sin_tilt;
        let front = point.y * sin_tilt + z * cos_tilt;
        let depth = (1.0 + front) / 2.0;
        let perspective = 1.0 / (1.0 - 0.12 * front);
        let angle = (point.longitude - pose.ripple + PI).rem_euclid(TAU) - PI;
        let crest = (-angle * angle / (0.34 - 0.21 * pose.focus)).exp() * front.max(0.0);
        let radius = size * (0.0055 + 0.010 * depth + 0.007 * pose.focus * crest);
        let alpha = f64::from(ink.alpha()) * (0.13 + 0.52 * depth + 0.22 * pose.focus * crest);
        cr.set_source_rgba(red, green, blue, alpha);
        cr.arc(
            cx + orbital_radius * x * perspective,
            cy + orbital_radius * y * perspective,
            radius,
            0.0,
            TAU,
        );
        if cr.fill().is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn motion_requires_a_visible_active_page_and_all_preferences() {
        let policy = MotionPolicy {
            enabled: true,
            reduced: false,
        };
        for phase in [Phase::Idle, Phase::Working, Phase::Verifying] {
            assert!(policy.can_tick(phase, true, false, true));
            assert!(!policy.can_tick(phase, false, false, true));
            assert!(!policy.can_tick(phase, true, true, true));
            assert!(!policy.can_tick(phase, true, false, false));
            assert!(
                !MotionPolicy {
                    enabled: false,
                    ..policy
                }
                .can_tick(phase, true, false, true)
            );
            assert!(
                !MotionPolicy {
                    reduced: true,
                    ..policy
                }
                .can_tick(phase, true, false, true)
            );
        }
        for phase in [Phase::Completed, Phase::Failed, Phase::Cancelled] {
            assert!(!policy.can_tick(phase, true, false, true));
            assert!(phase.indicator().is_some());
        }
    }

    #[test]
    fn outcomes_have_distinct_static_indicators() {
        for (success, cancelled, phase) in [
            (true, false, Phase::Completed),
            (false, false, Phase::Failed),
            (false, true, Phase::Cancelled),
            (true, true, Phase::Cancelled),
        ] {
            let outcome = InstallOutcome {
                success,
                cancelled,
                exit_code: None,
                summary: String::new(),
            };
            assert_eq!(Phase::from_outcome(&outcome), phase);
        }
        assert_ne!(Phase::Completed.indicator(), Phase::Failed.indicator());
        assert_ne!(Phase::Cancelled.indicator(), Phase::Failed.indicator());
    }

    #[test]
    fn compact_lattice_is_bounded_and_working_moves_faster_than_verifying() {
        let points = sphere_points();
        assert!((100..=180).contains(&points.len()));
        assert!(
            points
                .iter()
                .all(|p| { (p.x * p.x + p.y * p.y + p.z * p.z - 1.0).abs() < 1e-12 })
        );
        let mut working = Pose::default();
        let mut verifying = Pose::default();
        working.advance(0.1, Phase::Working.profile().unwrap());
        verifying.advance(0.1, Phase::Verifying.profile().unwrap());
        assert!(working.spin > verifying.spin);
        assert!(verifying.focus > working.focus);
    }

    #[test]
    fn cairo_renders_a_centered_orb_and_keeps_padding() {
        let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 112, 96).unwrap();
        let cr = cairo::Context::new(&surface).unwrap();
        draw(
            &sphere_points(),
            &Pose::default(),
            gdk::RGBA::BLACK,
            &cr,
            112,
            96,
        );
        drop(cr);
        let stride = surface.stride() as usize;
        let pixels = surface.data().unwrap();
        let visible = |x: usize, y: usize| {
            let start = y * stride + x * 4;
            u32::from_ne_bytes(pixels[start..start + 4].try_into().unwrap()) >> 24 != 0
        };
        assert!((30..82).any(|x| (24..72).any(|y| visible(x, y))));
        assert!((0..112).all(|x| !visible(x, 0) && !visible(x, 95)));
        assert!((0..96).all(|y| !visible(0, y) && !visible(111, y)));
    }

    #[test]
    fn mapped_orb_stops_on_unmap_and_finish_and_install_page_can_be_programmatically_popped() {
        if adw::init().is_err() {
            eprintln!("SKIP: no display for mapped orb assertions");
            return;
        }
        let orb = InstallOrb::new(true, false);
        let nav = adw::NavigationView::new();
        // Disable navigation effects so hide/map follows the explicit test actions.
        nav.set_animate_transitions(false);
        let root = adw::NavigationPage::new(&gtk::Box::new(gtk::Orientation::Vertical, 0), "Home");
        let page = adw::NavigationPage::builder()
            .title("Installation")
            .child(orb.widget())
            .can_pop(false)
            .build();
        nav.push(&root);
        nav.push(&page);
        let window = gtk::Window::builder().child(&nav).build();
        let settings = window.settings();
        let saved = settings.is_gtk_enable_animations();
        settings.set_gtk_enable_animations(true);
        assert!(orb.state.borrow().tick.is_none());

        window.present();
        assert!(orb.widget().is_mapped());
        assert!(orb.state.borrow().tick.is_some());
        settings.set_gtk_enable_animations(false);
        assert!(orb.state.borrow().tick.is_none());
        settings.set_gtk_enable_animations(true);
        assert!(orb.state.borrow().tick.is_some());

        window.set_visible(false);
        assert!(orb.state.borrow().tick.is_none());
        assert!(orb.state.borrow().settings_watch.is_none());
        window.present();
        assert!(orb.state.borrow().tick.is_some());

        orb.set_phase(Phase::Working);
        orb.set_phase(Phase::Completed);
        assert!(orb.state.borrow().tick.is_none());
        assert!(orb.state.borrow().settings_watch.is_none());
        assert!(
            nav.pop(),
            "can-pop blocks user actions, not the result swap"
        );
        assert_eq!(nav.visible_page().as_ref(), Some(&root));
        window.close();
        settings.set_gtk_enable_animations(saved);
    }
}
