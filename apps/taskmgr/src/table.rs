//! What the tables of every page share: sideways scrolling, rows that take a click anywhere,
//! column widths, headers, figures and their heat, and the menu of a row. What the cells say and
//! which row is selected belong to the pages.

use egui::text::{LayoutJob, TextWrapping};
use egui::{Align, Color32, FontId, Id, Layout, Response, RichText, ScrollArea, Sense, Stroke, Ui, pos2, vec2};
use egui_extras::{Column, TableBuilder};
use ui_common::{Palette, motion, theme};

/// The height of a row; the table adds the item spacing (4) between rows.
pub const ROW: f32 = 24.0;
/// The height of the header, and of one with totals above the titles (Processes, Users).
pub const HEAD: f32 = 30.0;
pub const HEAD_TOTAL: f32 = 48.0;
/// The room between the text of two columns. Half of it belongs to each: a selected row reaches
/// that far past its text, which is also the margin of the card around the table.
pub const GAP: f32 = 16.0;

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
/// columns, and adds the header, `head` high, and the rows. `scroll_to` centres that row.
pub fn show(
    ui: &mut Ui,
    id: &'static str,
    widths: &[Width],
    head: f32,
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
        ui.spacing_mut().item_spacing.x = GAP;
        // No lines between the columns, until the pointer is where one can be dragged.
        let line = std::mem::replace(&mut ui.visuals_mut().widgets.noninteractive.bg_stroke, Stroke::NONE);
        let top = ui.next_widget_position().y;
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
                // In a low window it gets what is left, rather than growing past the window.
                .min_scrolled_height(0.0)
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
        // Between the header and the first row; it stays while the columns scroll sideways.
        let across = ui.min_rect().x_range().expand(GAP / 2.0);
        ui.painter().hline(across, top + head + ui.spacing().item_spacing.y / 2.0, line);
    });
}

/// The header of a column: a click sorts by it, and an arrow beside the title shows the order.
#[derive(Default)]
pub struct Head<'a> {
    pub title: &'a str,
    /// Over figures, which stand at the right of their column.
    pub right: bool,
    /// The column's total ("37%"), larger, above the title.
    pub total: Option<&'a str>,
    /// `Some(descending)` on the column the table is sorted by.
    pub sorted: Option<bool>,
    /// Responds to dragging as well.
    pub drag: bool,
}

impl Head<'_> {
    pub fn show(self, ui: &mut Ui) -> Response {
        let sense = if self.drag { Sense::click_and_drag() } else { Sense::click() };
        let (rect, resp) = ui.allocate_exact_size(ui.available_size().max(vec2(1.0, 1.0)), sense);
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, self.title));
        if !ui.is_rect_visible(rect) {
            return resp;
        }
        let p = Palette::of(ui);
        let painter = ui.painter();
        let t = motion::fade(ui.ctx(), resp.id, resp.hovered());
        if t > 0.0 {
            let r = rect.expand2(vec2(GAP / 2.0 - 2.0, 0.0));
            painter.rect_filled(r, 4.0, motion::lerp_color(Color32::TRANSPARENT, p.hover, t));
        }
        const ARROW: f32 = 11.0;
        let (font, color) = match self.sorted {
            Some(_) => (theme::semibold(theme::BODY), p.text),
            None => (FontId::proportional(theme::BODY), p.text_secondary),
        };
        let arrow = if self.sorted.is_some() { ARROW } else { 0.0 };
        let line = |text: &str, font, color, width: f32| {
            let mut job = LayoutJob::simple_singleline(text.to_string(), font, color);
            job.wrap = TextWrapping::truncate_at_width(width.max(0.0));
            painter.layout_job(job)
        };
        let x = |width: f32| if self.right { rect.right() - width } else { rect.left() };
        let title = line(self.title, font, color, rect.width() - arrow);
        let (w, y) = (title.size().x, rect.bottom() - title.size().y - 5.0);
        let left = x(w + arrow);
        if let Some(total) = self.total {
            let g = line(total, FontId::proportional(17.0), p.text, rect.width());
            painter.galley(pos2(x(g.size().x), y - g.size().y + 1.0), g, p.text);
        }
        let middle = y + title.size().y / 2.0 + 1.0;
        painter.galley(pos2(left, y), title, color);
        if let Some(descending) = self.sorted {
            let (x, d) = (left + w + 7.0, if descending { 1.0 } else { -1.0 });
            let tip = pos2(x, middle + 4.0 * d);
            let stroke = Stroke::new(1.2, p.text);
            painter.line_segment([pos2(x, middle - 4.0 * d), tip], stroke);
            painter.line(vec![tip + vec2(-3.0, -3.0 * d), tip, tip + vec2(3.0, -3.0 * d)], stroke);
        }
        // Windows keeps the arrow pointer over headers.
        resp
    }
}

/// Gives a cell with more than one thing in it (icon and name) the normal room between them.
pub fn tight(ui: &mut Ui) {
    ui.spacing_mut().item_spacing.x = 8.0;
}

/// The name of an app and how many processes it has. A long name is shortened, never the number.
pub fn name(ui: &mut Ui, name: &str, count: Option<usize>) -> Response {
    let color = Palette::of(ui).text_secondary;
    let count = count.map(|n| n.to_string());
    let taken = count.as_ref().map_or(0.0, |n| {
        let g = ui.painter().layout_no_wrap(n.clone(), FontId::proportional(theme::BODY), color);
        g.size().x + ui.spacing().item_spacing.x
    });
    let r = ui.scope(|ui| {
        ui.set_max_width((ui.available_width() - taken).max(0.0));
        // Callers add a hint that has the whole name; egui's own would stand above it.
        ui.add(egui::Label::new(name).show_tooltip_when_elided(false))
    });
    if let Some(n) = count {
        ui.label(RichText::new(n).color(color));
    }
    r.inner
}

/// Text at the right of its cell.
pub fn right(ui: &mut Ui, text: impl Into<egui::WidgetText>) -> Response {
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(text)).inner
}

/// A figure at the right of its cell, on its heat: the colour of the resource and how much of the
/// scale it takes. Zero is dimmed and has none, so what did something stands out.
pub fn number(ui: &mut Ui, text: impl Into<String>, heat: Option<(Color32, f32)>) -> Response {
    let text = text.into();
    if is_zero(&text) {
        return right(ui, RichText::new(text).color(Palette::of(ui).dim));
    }
    if let Some((color, fraction)) = heat {
        // Cells clip what they hold; the heat reaches into the room beside them, but not out of
        // the table where its edge cuts the cell.
        let beside = vec2(GAP / 2.0 - 2.0, 0.0);
        let (cell, mut clip) = (ui.max_rect(), ui.clip_rect());
        if clip.left() <= cell.left() {
            clip.min.x -= beside.x;
        }
        if clip.right() >= cell.right() {
            clip.max.x += beside.x;
        }
        let mut painter = ui.painter().clone();
        painter.set_clip_rect(clip);
        painter.rect_filled(ui.max_rect().expand2(beside), 5.0, heat_color(color, fraction));
    }
    right(ui, text)
}

/// "0%", "0.0%", "0 B/s", "0:00:00": digits, and none but 0.
fn is_zero(text: &str) -> bool {
    let mut digits = text.chars().filter(char::is_ascii_digit).peekable();
    digits.peek().is_some() && digits.all(|c| c == '0')
}

/// Whether this row is the one to select now. A right-click selects too, as in Windows: what the
/// menu names is then also what the commands and Delete act on.
pub fn picked(row: &Response) -> bool {
    row.clicked() || row.secondary_clicked()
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

/// The heat behind a figure: faint near 0, clear at the top of the scale. The text stays readable
/// on it (see the contrast test of the palette).
fn heat_color(color: Color32, fraction: f32) -> Color32 {
    color.gamma_multiply(0.07 + fraction.clamp(0.0, 1.0) * 0.33)
}

#[cfg(test)]
mod tests {
    use egui::{Context, Event, Modifiers, PointerButton, Pos2, RawInput, Rect};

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
                show(ui, "test", widths, 20.0, None, |t| {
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
        let c = Color32::from_rgb(0x1f, 0x6f, 0xd0);
        assert_eq!(heat_color(c, 1.0), heat_color(c, 9.0));
        assert_eq!(heat_color(c, 0.0), heat_color(c, -1.0));
        assert!(heat_color(c, 0.0).a() > 0 && heat_color(c, 1.0).a() <= 102);
    }

    #[test]
    fn zeros() {
        for z in ["0", "0%", "0.0%", "0 B/s", "0 Kbps", "0:00:00"] {
            assert!(is_zero(z), "{z}");
        }
        for v in ["", "-", "Yes", "0.1%", "10 KB", "0:00:01", "Very low"] {
            assert!(!is_zero(v), "{v}");
        }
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
                show(ui, "test", &[Width::Fill(100.0)], 20.0, None, |t| {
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
