//! Exercise the rendered backdrop node, not just the preference's boolean.

use std::time::{Duration, Instant};

use dropinstall::ui::glass::{GlassContainer, GlassStyle};
use gtk::prelude::*;

fn until(mut check: impl FnMut() -> bool) {
    let context = gtk::glib::MainContext::default();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        while context.iteration(false) {}
        if check() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "GTK did not render the expected material"
        );
        std::thread::sleep(Duration::from_millis(8));
    }
}

fn contains_nodes(paintable: &gtk::WidgetPaintable, names: &[&str]) -> Option<bool> {
    let width = paintable.intrinsic_width();
    let height = paintable.intrinsic_height();
    if width <= 0 || height <= 0 {
        return None;
    }
    let snapshot = gtk::Snapshot::new();
    paintable.snapshot(&snapshot, f64::from(width), f64::from(height));
    let node = snapshot.to_node()?;
    // GSK serializes actual render nodes as a textual tree. An opaque border
    // or specular gradient alone must not count as a backdrop blur.
    let serialized = node.serialize();
    Some(names.iter().all(|name| {
        let token = format!("{name} {{");
        serialized
            .as_ref()
            .windows(token.len())
            .any(|bytes| bytes == token.as_bytes())
    }))
}

#[test]
fn blur_samples_a_separate_content_branch_and_respects_accessibility() {
    if adw::init().is_err() {
        eprintln!("SKIP: a display is required for GSK backdrop assertions");
        return;
    }
    let provider = gtk::CssProvider::new();
    let errors = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let messages = errors.clone();
    provider
        .connect_parsing_error(move |_, _, error| messages.borrow_mut().push(error.to_string()));
    provider.load_from_string(include_str!("../data/style/liquid-glass.css"));
    assert!(errors.borrow().is_empty(), "{:?}", errors.borrow());

    let source = gtk::DrawingArea::new();
    source.set_content_width(220);
    source.set_content_height(160);
    source.set_draw_func(|_, cr, width, height| {
        cr.set_source_rgb(0.15, 0.25, 0.85);
        let _ = cr.paint();
        cr.set_source_rgb(0.95, 0.30, 0.12);
        cr.rectangle(17.0, 9.0, f64::from(width) / 3.0, f64::from(height) / 2.0);
        let _ = cr.fill();
    });
    let controls = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    let glass = GlassContainer::new(&gtk::Label::new(Some("Switch view")));
    glass.set_size_request(150, 42);
    controls.append(&glass);
    // The source is intentionally not the immediate sibling of the glass,
    // as with a switcher mounted inside an AdwToolbarView header.
    let overlay = gtk::Overlay::new();
    overlay.set_child(Some(&source));
    controls.set_halign(gtk::Align::Center);
    controls.set_valign(gtk::Align::Start);
    overlay.add_overlay(&controls);
    let window = gtk::Window::new();
    window.set_child(Some(&overlay));
    glass.set_backdrop(&source);
    glass.apply_style(GlassStyle {
        motion: false,
        alpha: 0.84,
        ..GlassStyle::default()
    });
    let sample = gtk::WidgetPaintable::new(Some(&glass));
    window.present();
    until(|| contains_nodes(&sample, &["blur", "outset-shadow", "inset-shadow"]) == Some(true));

    glass.apply_style(GlassStyle {
        high_contrast: true,
        motion: true,
        ..GlassStyle::default()
    });
    until(|| {
        ["blur", "outset-shadow", "inset-shadow"]
            .into_iter()
            .all(|name| contains_nodes(&sample, &[name]) == Some(false))
    });
    glass.apply_style(GlassStyle::default());
    until(|| contains_nodes(&sample, &["blur", "outset-shadow", "inset-shadow"]) == Some(true));

    glass.set_backdrop(&overlay); // Sampling an ancestor would recurse.
    until(|| contains_nodes(&sample, &["blur"]) == Some(false));
    window.close();
}
