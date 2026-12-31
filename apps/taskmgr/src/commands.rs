//! The commands beside the title of a page. They show their names while there is room for them, and
//! only their icons in a narrow window.

use std::fmt::Debug;
use std::hash::Hash;

use egui::{Id, Response, Ui};
use ui_common::Icon;

pub struct Commands<'a> {
    pub ui: &'a mut Ui,
    names: bool,
}

/// Draws the commands `add` gives. `key` tells apart sets of commands of different widths; `room`
/// is what they may take.
pub fn show(ui: &mut Ui, key: impl Hash + Debug, room: f32, add: impl FnOnce(&mut Commands<'_>)) {
    let id = Id::new(("commands", key));
    let wanted: Option<f32> = ui.data(|d| d.get_temp(id));
    let names = wanted.is_none_or(|w| w <= room);
    let r = ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        add(&mut Commands { ui, names });
    });
    if names {
        let width = r.response.rect.width();
        ui.data_mut(|d| d.insert_temp(id, width));
        if width > room {
            ui.ctx().request_discard("the names of the commands do not fit");
        }
    }
}

impl Commands<'_> {
    pub fn button(&mut self, icon: Icon, name: &str, enabled: bool, tooltip: &str) -> Response {
        let r = ui_common::command_button(self.ui, icon, if self.names { name } else { "" }, enabled, "");
        self.explain(r, name, tooltip)
    }

    pub fn menu<R>(&mut self, icon: Icon, name: &str, add: impl FnOnce(&mut Ui) -> R) -> Response {
        let r = ui_common::command_menu(self.ui, icon, if self.names { name } else { "" }, "", add);
        self.explain(r, name, "")
    }

    fn explain(&self, r: Response, name: &str, tooltip: &str) -> Response {
        let tip = match (self.names, tooltip.is_empty()) {
            (true, true) => return r,
            (true, false) => tooltip.to_string(),
            (false, true) => name.to_string(),
            (false, false) => format!("{name}\n{tooltip}"),
        };
        r.on_hover_text(tip.as_str()).on_disabled_hover_text(tip.as_str())
    }
}
