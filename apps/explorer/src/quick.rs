//! Quick look: Space shows the selected file large over the window, Space or Esc puts it away.
//! The arrow keys keep moving through the folder while it is open. It shows what the preview pane
//! would (the file type's Windows preview handler, text, or a picture), only bigger.

use eframe::egui::{self, RichText, Ui, vec2};
use explorer_core::{format_bytes, format_time, icon_for};
use ui_common::Icon;

use crate::{App, IconKey, IconState, pane};

/// Longest side of the picture asked for, in pixels.
pub const QUICK_PX: u32 = 1280;

impl App {
    /// Opens quick look on the selected item, or closes it.
    pub fn toggle_quick(&mut self) {
        let open = !self.quick && self.single_selection().is_some();
        self.set_quick(open);
    }

    pub fn set_quick(&mut self, open: bool) {
        if self.quick != open {
            self.quick = open;
            // Read again at the other size; also closes a preview handler in the pane, as only one
            // window can hold it.
            self.preview = None;
        }
    }
}

pub fn show(app: &mut App, ctx: &egui::Context) {
    if !app.quick {
        return;
    }
    let Some(e) = app.single_selection().cloned() else {
        // Nothing to show: another folder, or the file is gone. Not while a folder is still read.
        if !app.loading && app.pending_select.is_none() {
            app.set_quick(false);
        }
        return;
    };
    app.update_preview();
    let window = ctx.content_rect().size();
    let size = vec2((window.x * 0.86).min(1400.0), window.y * 0.86 - 24.0).max(vec2(280.0, 200.0));
    let (mut close, mut open) = (false, false);
    let modal = egui::Modal::new(egui::Id::new("quick-look")).show(ctx, |ui| {
        ui.set_width(size.x);
        ui.set_height(size.y);
        ui.horizontal(|ui| {
            match app.icons.get(&IconKey::for_entry(&e, &app.cur)) {
                Some(IconState::Ready(tex)) => {
                    ui.add(egui::Image::new((tex.id(), vec2(16.0, 16.0))));
                }
                _ => {
                    ui.label(icon_for(&e));
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                close = ui_common::command_button(ui, Icon::Close, "", true, "Close (Space or Esc)").clicked();
                open = ui_common::command_button(ui, Icon::OpenFile, "Open", true, "Open (Enter)").clicked();
                let about = if e.is_dir {
                    e.type_name()
                } else {
                    format!(
                        "{}  ·  {}  ·  {}",
                        e.type_name(),
                        format_bytes(e.size),
                        format_time(e.modified, app.utc_offset)
                    )
                };
                // The name gives way first when the window is narrow.
                if size.x > 560.0 {
                    ui.label(RichText::new(about).weak());
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(egui::Label::new(RichText::new(e.display()).strong()).truncate());
                });
            });
        });
        ui.separator();
        body(app, ui, &e);
    });
    if open {
        app.set_quick(false);
        app.open_entry(&e);
    } else if close || modal.should_close() {
        app.set_quick(false);
    }
}

fn body(app: &mut App, ui: &mut Ui, e: &explorer_core::Entry) {
    if e.is_dir {
        return pane::centered_note(ui, "Folders have no preview. Press Enter to open it.");
    }
    if let Some((_, pane::PreviewState::Image(tex))) = &app.preview {
        // Whole and centered, never enlarged beyond its own pixels.
        let own = tex.size_vec2() / ui.ctx().pixels_per_point();
        let room = ui.available_size();
        let scale = (room.x / own.x).min(room.y / own.y).min(1.0);
        ui.centered_and_justified(|ui| {
            ui.add(egui::Image::new((tex.id(), own * scale)).fit_to_exact_size(own * scale))
        });
        return;
    }
    pane::preview(app, ui);
}
