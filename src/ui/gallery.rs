//! Live appearance preview. Only Apply changes the saved preferences.

use std::cell::Cell;
use std::rc::Rc;

use adw::prelude::*;

use crate::storage::Settings;
use crate::storage::appearance::{Accent, Palette};
use crate::ui::{core::UiCore, theme};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Selection {
    palette: Palette,
    accent: Accent,
}

impl Selection {
    fn from_settings(settings: &Settings) -> Self {
        Self {
            palette: settings.palette,
            accent: settings.accent,
        }
    }

    fn commit(self, settings: &mut Settings) -> bool {
        if self == Self::from_settings(settings) {
            return false;
        }
        settings.palette = self.palette;
        settings.accent = self.accent;
        true
    }
}

struct Preview {
    // None while the page is hidden or synchronizing controls. A page popped
    // into the Forward stack can keep its widgets but not an unsaved draft.
    draft: Cell<Option<Selection>>,
    apply: gtk::Button,
    revert: gtk::Button,
    restore_default: gtk::Button,
    palettes: Vec<(Palette, gtk::ToggleButton)>,
    accents: adw::ComboRow,
}

impl Preview {
    fn load_saved(&self, core: &UiCore) {
        let saved = Selection::from_settings(&core.state.settings.borrow());
        self.load_selection(core, saved);
    }

    fn load_selection(&self, core: &UiCore, selection: Selection) {
        self.draft.set(None);
        for (palette, button) in &self.palettes {
            if *palette == selection.palette {
                button.set_active(true);
                break;
            }
        }
        if let Some(index) = Accent::ALL
            .iter()
            .position(|accent| *accent == selection.accent)
        {
            self.accents.set_selected(index as u32);
        }
        self.update(core, selection);
    }

    fn update(&self, core: &UiCore, draft: Selection) {
        self.draft.set(Some(draft));
        let settings = core.state.settings.borrow();
        let changed = draft != Selection::from_settings(&settings);
        self.apply.set_sensitive(changed);
        self.revert.set_sensitive(changed);
        self.restore_default
            .set_sensitive(draft.palette != Palette::Default || draft.accent != Accent::Theme);
        theme::apply_appearance(settings.theme, draft.palette, draft.accent);
    }

    fn leave(&self, core: &UiCore) {
        if self.draft.take().is_some() {
            theme::apply_settings(&core.state.settings.borrow());
        }
    }
}

pub fn build(core: &Rc<UiCore>) -> adw::NavigationPage {
    let toolbar = adw::ToolbarView::new();
    let header = core.page_header("Theme Gallery", "");
    toolbar.add_top_bar(&header);

    let apply = gtk::Button::with_label("Apply");
    apply.add_css_class("suggested-action");
    apply.set_widget_name("theme-gallery-apply");
    apply.set_sensitive(false);
    header.pack_end(&apply);

    let page = adw::PreferencesPage::builder()
        .margin_top(8)
        .margin_bottom(8)
        .build();
    let palettes = adw::PreferencesGroup::builder()
        .title("Palettes")
        .description("Choose a palette to preview it in DropInstall. Select Apply to keep your changes. Each tile shows its light and dark versions.")
        .build();
    let flow = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .homogeneous(true)
        .min_children_per_line(1)
        .max_children_per_line(4)
        .row_spacing(6)
        .column_spacing(6)
        .build();
    let mut buttons = Vec::new();
    for palette in Palette::ALL {
        let button = palette_tile(palette);
        if let Some((_, first)) = buttons.first() {
            button.set_group(Some(first));
        }
        flow.insert(&button, -1);
        buttons.push((palette, button));
    }
    palettes.add(&flow);
    page.add(&palettes);

    let tweaks = adw::PreferencesGroup::builder().title("Accent").build();
    let model = gtk::StringList::new(&Accent::ALL.map(Accent::label));
    let accents = adw::ComboRow::builder()
        .title("Accent color")
        .subtitle("Use the palette’s accent or choose your own.")
        .model(&model)
        .build();
    accents.set_widget_name("theme-gallery-accent");
    tweaks.add(&accents);
    page.add(&tweaks);

    let actions = adw::PreferencesGroup::new();
    let revert = gtk::Button::with_label("Revert preview");
    revert.set_halign(gtk::Align::End);
    revert.set_widget_name("theme-gallery-revert");
    revert.set_sensitive(false);
    let restore_default = gtk::Button::with_label("Restore default");
    restore_default.set_widget_name("theme-gallery-default");
    restore_default.set_tooltip_text(Some(
        "Preview the native palette and accent; select Apply to keep them",
    ));
    let controls = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    controls.set_halign(gtk::Align::End);
    controls.append(&restore_default);
    controls.append(&revert);
    actions.add(&controls);
    page.add(&actions);

    toolbar.set_content(Some(&page));
    let page = adw::NavigationPage::builder()
        .tag("theme-gallery")
        .title("Theme Gallery")
        .child(&toolbar)
        .build();
    let preview = Rc::new(Preview {
        draft: Cell::new(None),
        apply,
        revert,
        restore_default,
        palettes: buttons,
        accents,
    });
    connect_handlers(core, &page, &preview);
    page
}

fn connect_handlers(core: &Rc<UiCore>, page: &adw::NavigationPage, preview: &Rc<Preview>) {
    // The page owns the preview. Its buttons hold only Weak refs back to it.
    let enter = Rc::clone(preview);
    let weak = Rc::downgrade(core);
    page.connect_showing(move |_| {
        if let Some(core) = weak.upgrade() {
            enter.load_saved(&core);
        }
    });
    let exit = Rc::clone(preview);
    let weak = Rc::downgrade(core);
    // Wait until the transition completes: a cancelled swipe signals hiding
    // and then shown without actually leaving the gallery.
    page.connect_hidden(move |_| {
        if let Some(core) = weak.upgrade() {
            exit.leave(&core);
        }
    });

    for &(palette, ref button) in &preview.palettes {
        let weak_preview = Rc::downgrade(preview);
        let weak = Rc::downgrade(core);
        button.connect_toggled(move |button| {
            if button.is_active()
                && let (Some(preview), Some(core)) = (weak_preview.upgrade(), weak.upgrade())
                && let Some(draft) = preview.draft.get()
            {
                preview.update(&core, Selection { palette, ..draft });
            }
        });
    }
    let weak_preview = Rc::downgrade(preview);
    let weak = Rc::downgrade(core);
    preview.accents.connect_selected_notify(move |row| {
        if let (Some(preview), Some(core)) = (weak_preview.upgrade(), weak.upgrade())
            && let Some(draft) = preview.draft.get()
            && let Some(&accent) = Accent::ALL.get(row.selected() as usize)
        {
            preview.update(&core, Selection { accent, ..draft });
        }
    });
    let weak_preview = Rc::downgrade(preview);
    let weak = Rc::downgrade(core);
    preview.apply.connect_clicked(move |_| {
        if let (Some(preview), Some(core)) = (weak_preview.upgrade(), weak.upgrade())
            && let Some(draft) = preview.draft.get()
        {
            let changed = draft.commit(&mut core.state.settings.borrow_mut());
            if changed {
                core.save_preferences();
                preview.update(&core, draft);
                core.toast("Appearance applied");
            }
        }
    });
    let weak_preview = Rc::downgrade(preview);
    let weak = Rc::downgrade(core);
    preview.revert.connect_clicked(move |_| {
        if let (Some(preview), Some(core)) = (weak_preview.upgrade(), weak.upgrade())
            && preview.draft.get().is_some()
        {
            preview.load_saved(&core);
        }
    });
    let weak_preview = Rc::downgrade(preview);
    let weak = Rc::downgrade(core);
    preview.restore_default.connect_clicked(move |_| {
        if let (Some(preview), Some(core)) = (weak_preview.upgrade(), weak.upgrade())
            && preview.draft.get().is_some()
        {
            preview.load_selection(
                &core,
                Selection {
                    palette: Palette::Default,
                    accent: Accent::Theme,
                },
            );
        }
    });
}

fn palette_tile(palette: Palette) -> gtk::ToggleButton {
    let button = gtk::ToggleButton::new();
    button.set_widget_name(&format!(
        "theme-palette-{}",
        palette.label().to_ascii_lowercase()
    ));
    button.update_property(&[gtk::accessible::Property::Label(palette.label())]);
    if palette == Palette::Default {
        button.set_tooltip_text(Some("Native libadwaita appearance"));
    }
    let content = gtk::Box::new(gtk::Orientation::Vertical, 5);
    let art = gtk::DrawingArea::builder()
        .content_width(104)
        .content_height(45)
        .build();
    art.set_draw_func(move |_, cr, width, height| {
        let half = f64::from(width) / 2.0;
        let height = f64::from(height);
        for (i, dark) in [false, true].into_iter().enumerate() {
            let [surface, card, accent] = theme::swatch(palette, dark);
            let x = i as f64 * half;
            fill(cr, surface, (x, 0.0, half, height));
            fill(
                cr,
                card,
                (x + half * 0.14, height * 0.22, half * 0.72, height * 0.56),
            );
            fill(
                cr,
                accent,
                (x + half * 0.25, height * 0.46, half * 0.40, height * 0.13),
            );
        }
    });
    content.append(&art);
    content.append(
        &gtk::Label::builder()
            .label(palette.label())
            .wrap(true)
            .build(),
    );
    button.add_css_class("drop-palette-tile");
    button.set_child(Some(&content));
    button
}

fn fill(cr: &gtk::cairo::Context, rgb: u32, rect: (f64, f64, f64, f64)) {
    let channel = |shift: u32| f64::from((rgb >> shift) & 255) / 255.0;
    cr.set_source_rgb(channel(16), channel(8), channel(0));
    cr.rectangle(rect.0, rect.1, rect.2, rect.3);
    let _ = cr.fill();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::settings::ThemeMode;

    #[test]
    fn only_committing_a_draft_changes_appearance_preferences() {
        let mut settings = Settings {
            theme: ThemeMode::Dark,
            keep_history: false,
            ..Settings::default()
        };
        let saved = Selection::from_settings(&settings);
        let draft = Selection {
            palette: Palette::Nord,
            accent: Accent::Teal,
        };
        assert_eq!(Selection::from_settings(&settings), saved);
        assert!(draft.commit(&mut settings));
        assert!(!draft.commit(&mut settings));
        assert_eq!(Selection::from_settings(&settings), draft);
        assert_eq!(settings.theme, ThemeMode::Dark);
        assert!(!settings.keep_history);
    }
}
