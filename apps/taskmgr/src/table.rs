//! What the tables of every page share: sideways scrolling, rows that take a click anywhere,
//! column widths, row heights, the menu of a row and the heat colour. Headers, cells and selection
//! belong to the pages.

use egui::{Align, Color32, Id, Layout, Response, ScrollArea, Sense, Ui, vec2};
use egui_extras::{Column, TableBuilder};

/// Row heights; the table adds the item spacing (4) between rows.
pub const ROW_DENSE: f32 = 20.0;
pub const ROW: f32 = 22.0;
pub const ROW_TALL: f32 = 24.0;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Width {
    /// Never changes.
    Exact(f32),
    /// Starts here, can be dragged, clips its text.
    Clip(f32),
    /// Starts here, can be dragged, never narrower than its text.
    Grow(f32),
    /// Takes the room that is left, at least this much.
    Fill(f32),
}

impl Width {
    fn points(self) -> f32 {
        match self {
            Width::Exact(w) | Width::Clip(w) | Width::Grow(w) | Width::Fill(w) => w,
        }
    }

    fn column(self) -> Column {
        match self {
            Width::Exact(w) => Column::exact(w),
            Width::Clip(w) => Column::initial(w).clip(true),
            Width::Grow(w) => Column::initial(w),
            Width::Fill(w) => Column::remainder().at_least(w).clip(true),
        }
    }
}

/// The last column fills the table, but is never narrower than its own width: without that it
/// shrinks to nothing where the columns don't fit, and scrolling can't reach it.
pub fn fill_last(widths: impl IntoIterator<Item = Width>) -> Vec<Width> {
    let mut v: Vec<Width> = widths.into_iter().collect();
    if let Some(w) = v.last_mut() {
        *w = Width::Fill(w.points());
    }
    v
}

/// A table that scrolls sideways when its columns don't fit. `add` gets the builder with its
/// columns, and adds the header and the rows. `scroll_to` centres that row.
pub fn show(
    ui: &mut Ui,
    id: &'static str,
    widths: &[Width],
    scroll_to: Option<usize>,
    add: impl FnOnce(TableBuilder<'_>),
) {
    // egui keeps the width of a column that can be dragged, also of one that fills the table. It
    // may not be dragged for the one frame after the room changed, which makes it fit again.
    let room = ui.available_width();
    let refit = ui.data_mut(|d| {
        let last = d.get_temp_mut_or(Id::new(("table_room", id)), room);
        std::mem::replace(last, room) != room
    });
    ui.scope(|ui| {
        // Text that can be selected takes the click, and the row would not get it.
        ui.style_mut().interaction.selectable_labels = false;
        let page_clip = ui.clip_rect();
        let inner = ui.spacing().scroll;
        // The sideways bar has its own strip: over the last row it would take that row's clicks. No
        // fade at the edges: it would lie over the vertical bar.
        let s = &mut ui.spacing_mut().scroll;
        s.fade.strength = 0.0;
        s.floating_allocated_width = s.bar_width;
        s.dormant_handle_opacity = s.active_handle_opacity;
        ScrollArea::horizontal().id_salt(id).auto_shrink(false).show_viewport(ui, |ui, view| {
            ui.spacing_mut().scroll = inner;
            // The fill of a row reaches half a gap past its cells.
            let over = ui.spacing().item_spacing.x * 0.5;
            ui.set_clip_rect(ui.clip_rect().expand2(vec2(over, 0.0)).intersect(page_clip));
            let left = ui.min_rect().left();
            let mut t = TableBuilder::new(ui)
                .id_salt(id)
                .resizable(true)
                .sense(Sense::click())
                .cell_layout(Layout::left_to_right(Align::Center));
            for w in widths {
                let c = w.column();
                t = t.column(if refit && matches!(w, Width::Fill(_)) { c.resizable(false) } else { c });
            }
            if let Some(i) = scroll_to {
                t = t.scroll_to_row(i, Some(Align::Center));
            }
            add(t);
            // While a column is dragged narrower at the far right, keep the width of the content:
            // the view would follow it, and the column would go on shrinking under a still pointer.
            if ui.input(|i| i.pointer.any_down()) {
                ui.expand_to_include_x(left + view.right());
            }
        });
    });
}

/// The right-click menu of a row, for what the row held when the menu opened. The menu stays at the
/// row's place while the list is sorted again behind it, so "End task" would otherwise act on
/// whichever process moved there. `add` gets that `key` back and closes the menu if it is gone.
pub fn row_menu<K: Clone + Send + Sync + 'static>(row: &Response, key: K, add: impl FnOnce(&mut Ui, &K)) {
    let id = Id::new("table_row_menu");
    if row.secondary_clicked() {
        row.ctx.data_mut(|d| d.insert_temp(id, key.clone()));
    }
    row.context_menu(|ui| {
        let opened_on = ui.data(|d| d.get_temp::<K>(id)).unwrap_or(key);
        add(ui, &opened_on);
    });
}

/// Task Manager's heat: faint at 0, amber at the top of the scale.
pub fn heat_color(dark: bool, fraction: f32) -> Color32 {
    let base = if dark { Color32::from_rgb(180, 120, 0) } else { Color32::from_rgb(255, 200, 40) };
    base.gamma_multiply((0.08 + fraction.clamp(0.0, 1.0) * 0.7).min(0.78))
}

#[cfg(test)]
mod tests {
    use egui::{Context, Event, Modifiers, PointerButton, Pos2, RawInput, Rect, pos2};

    use super::*;

    /// A window without a screen: draws one frame of `width` x 300 with these events.
    fn frame(ctx: &Context, width: f32, events: Vec<Event>, add: impl FnMut(&mut Ui)) {
        let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 300.0)));
        ctx.run_ui(RawInput { screen_rect, events, ..Default::default() }, add).drop_without_applying_deltas();
    }

    fn click(pos: Pos2, button: PointerButton) -> [Vec<Event>; 3] {
        let press = |pressed| Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE };
        [vec![Event::PointerMoved(pos)], vec![press(true)], vec![press(false)]]
    }

    /// The cells of the first row, in points from the left edge, after a few frames.
    fn cells(ctx: &Context, width: f32, widths: &[Width]) -> Vec<Rect> {
        let mut out = Vec::new();
        for _ in 0..4 {
            frame(ctx, width, Vec::new(), |ui| {
                show(ui, "test", widths, None, |t| {
                    t.header(20.0, |mut h| widths.iter().for_each(|_| drop(h.col(|_| {})))).body(|b| {
                        b.rows(ROW, 3, |mut row| {
                            let first = row.index() == 0;
                            let mut rects = Vec::new();
                            for _ in widths {
                                row.col(|ui| rects.push(ui.max_rect()));
                            }
                            if first {
                                out = rects;
                            }
                        });
                    });
                });
            });
        }
        out
    }

    #[test]
    fn the_last_column_fills() {
        assert_eq!(fill_last([Width::Exact(1.0), Width::Clip(2.0)]), [Width::Exact(1.0), Width::Fill(2.0)]);
        assert_eq!(fill_last([]), []);
    }

    #[test]
    fn heat_stays_on_its_scale() {
        assert_eq!(heat_color(true, 1.0), heat_color(true, 9.0));
        assert_eq!(heat_color(false, 0.0), heat_color(false, -1.0));
        assert!(heat_color(false, 0.0).a() > 0);
        assert_ne!(heat_color(false, 1.0), heat_color(true, 1.0));
    }

    #[test]
    fn columns_that_do_not_fit_keep_their_width() {
        let widths = fill_last([Width::Clip(300.0), Width::Exact(100.0), Width::Clip(200.0)]);
        let narrow = cells(&Context::default(), 300.0, &widths);
        assert!(narrow[2].width() >= 199.0, "{narrow:?}");
        assert!(narrow[2].right() > 600.0, "{narrow:?}");
        let wide = cells(&Context::default(), 1000.0, &widths);
        assert!(wide[2].right() > 970.0 && wide[2].right() <= 1000.0, "{wide:?}");
    }

    #[test]
    fn a_first_column_that_fills_follows_the_window() {
        let ctx = Context::default();
        let widths = [Width::Fill(200.0), Width::Clip(100.0), Width::Exact(100.0)];
        let wide = cells(&ctx, 1000.0, &widths);
        let narrow = cells(&ctx, 700.0, &widths);
        assert!((wide[0].width() - narrow[0].width() - 300.0).abs() < 1.0, "{wide:?} {narrow:?}");
        assert_eq!(wide[1].width(), narrow[1].width());
        assert_eq!(cells(&ctx, 1000.0, &widths)[0].width(), wide[0].width());
    }

    /// Two rows that swap places while the test runs. Returns the rows clicked, and the names the
    /// menu was drawn for.
    struct Rows {
        names: [&'static str; 2],
        text: Rect,
        clicked: Vec<&'static str>,
        menu: Vec<&'static str>,
    }

    impl Rows {
        fn frame(&mut self, ctx: &Context, events: Vec<Event>) {
            frame(ctx, 400.0, events, |ui| {
                show(ui, "test", &[Width::Fill(100.0)], None, |t| {
                    t.header(20.0, |mut h| drop(h.col(|_| {}))).body(|b| {
                        b.rows(ROW, 2, |mut row| {
                            let i = row.index();
                            let name = self.names[i];
                            row.col(|ui| {
                                let r = ui.label(name).rect;
                                if i == 0 {
                                    self.text = r;
                                }
                            });
                            let resp = row.response();
                            if resp.clicked() {
                                self.clicked.push(name);
                            }
                            row_menu(&resp, name, |ui, name| {
                                ui.label(*name);
                                self.menu.push(name);
                            });
                        });
                    });
                });
            });
        }
    }

    #[test]
    fn a_click_on_the_text_reaches_the_row_and_the_menu_keeps_its_row() {
        let ctx = Context::default();
        let mut rows = Rows { names: ["alpha", "beta"], text: Rect::NOTHING, clicked: vec![], menu: vec![] };
        rows.frame(&ctx, Vec::new());
        rows.frame(&ctx, Vec::new());
        let at = rows.text.center();
        assert!(at.x > 0.0 && at != pos2(0.0, 0.0), "{at:?}");
        for events in click(at, PointerButton::Primary) {
            rows.frame(&ctx, events);
        }
        assert_eq!(rows.clicked, ["alpha"]);

        for events in click(at, PointerButton::Secondary) {
            rows.frame(&ctx, events);
        }
        rows.frame(&ctx, Vec::new());
        assert_eq!(rows.menu.last(), Some(&"alpha"));
        rows.names.reverse();
        rows.menu.clear();
        rows.frame(&ctx, Vec::new());
        assert!(!rows.menu.is_empty() && rows.menu.iter().all(|n| *n == "alpha"), "{:?}", rows.menu);
    }
}
