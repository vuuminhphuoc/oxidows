//! Hand-drawn line + area graphs: a few hundred vertices per frame, no plotting crate.

use egui::{Color32, Pos2, Rect, Sense, Shape, Stroke, Ui, Vec2};
use taskmgr_core::Ring;
use ui_common::Palette;

/// The corners of a graph.
const RADIUS: f32 = 4.0;

#[derive(Clone, Copy, Debug)]
pub struct AxisLabels<'a> {
    pub top_left: &'a str,
    pub top_right: &'a str,
    pub bottom_left: &'a str,
    pub bottom_right: &'a str,
}

impl<'a> AxisLabels<'a> {
    pub const PERCENT: Self =
        Self { top_left: "% Utilization", top_right: "100%", bottom_left: "60 seconds", bottom_right: "0" };

    pub fn with_top(top_left: &'a str, top_right: &'a str) -> Self {
        Self { top_left, top_right, bottom_left: "60 seconds", bottom_right: "0" }
    }
}

pub fn area(ui: &mut Ui, size: Vec2, ring: &Ring, max: f32, color: Color32, grid: bool) -> egui::Response {
    area_labeled(ui, size, ring, max, color, grid, None)
}

pub fn area_labeled(
    ui: &mut Ui,
    size: Vec2,
    ring: &Ring,
    max: f32,
    color: Color32,
    grid: bool,
    labels: Option<AxisLabels<'_>>,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    paint(ui, rect, &[(ring, color)], max, grid, labels);
    resp
}

/// Utilization with its kernel-mode part drawn darker on top ("Show kernel times").
pub fn with_kernel(ui: &mut Ui, size: Vec2, ring: &Ring, kernel: &Ring, color: Color32, grid: bool) -> egui::Response {
    with_kernel_labeled(ui, size, ring, kernel, color, grid, None)
}

pub fn with_kernel_labeled(
    ui: &mut Ui,
    size: Vec2,
    ring: &Ring,
    kernel: &Ring,
    color: Color32,
    grid: bool,
    labels: Option<AxisLabels<'_>>,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    paint(ui, rect, &[(ring, color), (kernel, color.gamma_multiply(0.6))], 100.0, grid, labels);
    resp
}

/// Several series on one set of axes (network send + receive, disk read + write).
pub fn multi_labeled(
    ui: &mut Ui,
    size: Vec2,
    series: &[(&Ring, Color32)],
    max: f32,
    labels: Option<AxisLabels<'_>>,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    paint(ui, rect, series, max, true, labels);
    resp
}

fn paint(ui: &Ui, rect: Rect, series: &[(&Ring, Color32)], max: f32, grid: bool, labels: Option<AxisLabels<'_>>) {
    let painter = ui.painter_at(rect);
    let line = Stroke::new(1.0, Palette::of(ui).divider);
    if grid {
        for i in 1..4 {
            painter.hline(rect.x_range(), rect.top() + rect.height() * i as f32 / 4.0, line);
        }
    } else if let Some((_, c)) = series.first() {
        painter.rect_filled(rect, RADIUS, c.gamma_multiply(0.08));
    }
    let max = if max > 0.0 { max } else { 1.0 };
    for (ring, color) in series {
        let cap = ring.capacity().max(2);
        let n = ring.len();
        // Newest point on the right edge; older points scroll left.
        let pts: Vec<Pos2> = ring
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let x = rect.right() - rect.width() * (n - 1 - i) as f32 / (cap - 1) as f32;
                let y = rect.bottom() - rect.height() * (v / max).clamp(0.0, 1.0);
                Pos2::new(x, y)
            })
            .collect();
        let fill = color.gamma_multiply(0.22);
        for w in pts.windows(2) {
            let quad = vec![w[0], w[1], Pos2::new(w[1].x, rect.bottom()), Pos2::new(w[0].x, rect.bottom())];
            painter.add(Shape::convex_polygon(quad, fill, Stroke::NONE));
        }
        if pts.len() >= 2 {
            painter.add(Shape::line(pts, Stroke::new(1.5, *color)));
        }
    }
    painter.rect_stroke(rect, RADIUS, line, egui::StrokeKind::Inside);
    if let Some(lbl) = labels {
        let font = egui::FontId::proportional(11.0);
        let color = ui.visuals().weak_text_color();
        let (l, r, t, b) = (rect.left() + 6.0, rect.right() - 6.0, rect.top() + 4.0, rect.bottom() - 4.0);
        let corners = [
            (lbl.top_left, Pos2::new(l, t), egui::Align2::LEFT_TOP),
            (lbl.top_right, Pos2::new(r, t), egui::Align2::RIGHT_TOP),
            (lbl.bottom_left, Pos2::new(l, b), egui::Align2::LEFT_BOTTOM),
            (lbl.bottom_right, Pos2::new(r, b), egui::Align2::RIGHT_BOTTOM),
        ];
        for (text, pos, align) in corners {
            if !text.is_empty() {
                painter.text(pos, align, text, font.clone(), color);
            }
        }
    }
}

/// Hover readout for a graph drawn by the functions above: a thin line at the sample under the
/// pointer and a tooltip naming it ("12 seconds ago") with each series' value there.
/// `title` heads the tooltip (e.g. "CPU 3"); `fmt` turns a raw sample into text.
pub fn hover(ui: &Ui, resp: &egui::Response, title: &str, series: &[(&str, &Ring)], fmt: impl Fn(f32) -> String) {
    let Some(pos) = resp.hover_pos() else { return };
    let Some((_, first)) = series.first() else { return };
    let rect = resp.rect;
    let step = rect.width() / (first.capacity().max(2) - 1) as f32;
    let back = ((rect.right() - pos.x) / step).round().max(0.0) as usize;
    let at = |r: &Ring| r.len().checked_sub(back + 1).and_then(|i| r.iter().nth(i));
    if series.iter().all(|(_, r)| at(r).is_none()) {
        return;
    }
    let x = rect.right() - back as f32 * step;
    ui.painter_at(rect).vline(x, rect.y_range(), Stroke::new(1.0, ui.visuals().weak_text_color()));
    let mut lines = Vec::new();
    if !title.is_empty() {
        lines.push(title.to_string());
    }
    let ms = crate::INTERVAL_MS.load(std::sync::atomic::Ordering::Relaxed);
    lines.push(match back {
        0 => "Now".to_string(),
        _ if ms == 0 => format!("{back} samples ago"),
        _ => format!("{} seconds ago", (back as u64 * ms).div_ceil(1000)),
    });
    for (name, r) in series {
        if let Some(v) = at(r) {
            lines.push(if name.is_empty() { fmt(v) } else { format!("{name}: {}", fmt(v)) });
        }
    }
    resp.clone().on_hover_text_at_pointer(lines.join("\n"));
}
