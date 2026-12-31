//! The Timeline page: what the PC was doing at any minute of the last weeks, and which apps did it.
//! The chart, the busiest periods and the overview come from the machine's figures, which are kept
//! in memory while the page is open; the apps of a moment or range are read from the files on a
//! worker thread, so dragging over a month never holds up a frame.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{SystemTime, UNIX_EPOCH};

use egui::{
    Align2, Color32, FontId, Galley, Mesh, Pos2, Rect, Response, RichText, Sense, Shape, Stroke, StrokeKind, Ui, pos2,
    vec2,
};
use taskmgr_core::timeline::view::{self, Answer, AppUse, Busy, Gap, Query};
use taskmgr_core::timeline::{AppDef, AppMinute, DAY, Level, Metric, SysMinute, clock, day_label, demo, relative_day};
use taskmgr_core::{format_bits_per_sec, format_bytes};
use taskmgr_sys::timeline::{Store, Writer, full_path, local_offset};
use ui_common::theme::semibold;
use ui_common::{Palette, Resources, SortBy, cmp_text};

use crate::commands::Commands;
use crate::recorder;
use crate::table::{self, Width, number};

/// Points of every app's trend line, at most one per minute.
const TREND_POINTS: u32 = 120;
const MB: f64 = 1024.0 * 1024.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Col {
    Name,
    Trend,
    Cpu,
    Peak,
    Memory,
    Disk,
    Network,
    Gpu,
}

impl Col {
    const ALL: [Col; 8] = [Col::Name, Col::Trend, Col::Cpu, Col::Peak, Col::Memory, Col::Disk, Col::Network, Col::Gpu];

    pub fn key(self) -> &'static str {
        match self {
            Col::Name => "name",
            Col::Trend => "trend",
            Col::Cpu => "cpu",
            Col::Peak => "peak",
            Col::Memory => "memory",
            Col::Disk => "disk",
            Col::Network => "network",
            Col::Gpu => "gpu",
        }
    }

    pub fn from_key(k: &str) -> Option<Col> {
        Col::ALL.into_iter().find(|c| c.key() == k && *c != Col::Trend)
    }

    fn title(self) -> &'static str {
        match self {
            Col::Name => "Name",
            Col::Trend => "Trend",
            Col::Cpu => "CPU",
            Col::Peak => "Peak",
            Col::Memory => "Memory",
            Col::Disk => "Disk",
            Col::Network => "Network",
            Col::Gpu => "GPU",
        }
    }

    /// The width of the column; of Name, the least it needs.
    fn width(self) -> f32 {
        match self {
            Col::Name => 96.0,
            Col::Trend => 64.0,
            Col::Cpu => 44.0,
            Col::Peak => 60.0,
            Col::Memory => 70.0,
            Col::Disk => 68.0,
            Col::Network => 74.0,
            Col::Gpu => 42.0,
        }
    }

    fn table_width(self) -> Width {
        match self {
            Col::Name => Width::Fill(self.width()),
            _ => Width::Exact(self.width()),
        }
    }

    fn of(metric: Metric) -> Col {
        match metric {
            Metric::Cpu => Col::Cpu,
            Metric::Memory => Col::Memory,
            Metric::Disk => Col::Disk,
            Metric::Network => Col::Network,
            Metric::Gpu => Col::Gpu,
        }
    }
}

const SPANS: [(&str, u32); 5] = [("1h", 60), ("6h", 360), ("24h", DAY), ("7d", 7 * DAY), ("30d", 30 * DAY)];

/// What the table is about.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Selection {
    /// The newest minute, moving on with the clock.
    Latest,
    Moment(u32),
    /// Everything the chart shows.
    Visible,
    Range(u32, u32),
}

enum Job {
    /// The machine's figures from this minute on.
    System(u32),
    Apps(Query),
    /// The app behind each busy period.
    Names(Vec<Busy>),
}

enum Done {
    System(u32, Vec<SysMinute>),
    Apps(Query, Answer),
    Names(Vec<(Busy, Option<String>)>),
}

struct Loader {
    tx: Sender<Job>,
    rx: Receiver<Done>,
}

impl Loader {
    fn start(ctx: egui::Context) -> Self {
        let (tx, jobs) = channel::<Job>();
        let (out, rx) = channel();
        std::thread::spawn(move || {
            let store = if is_demo() { demo_store() } else { recorder::store() };
            while let Ok(first) = jobs.recv() {
                let mut todo = vec![first];
                todo.extend(jobs.try_iter());
                // While dragging, only the newest question matters.
                let last_apps = todo.iter().rposition(|j| matches!(j, Job::Apps(_)));
                let last_names = todo.iter().rposition(|j| matches!(j, Job::Names(_)));
                for (i, job) in todo.into_iter().enumerate() {
                    let done = match job {
                        Job::System(from) => {
                            Done::System(from, store.as_ref().map(|s| s.system_since(from)).unwrap_or_default())
                        }
                        Job::Apps(q) if Some(i) == last_apps => {
                            let a = store.as_ref().map(|s| s.query(&q)).unwrap_or_default();
                            Done::Apps(q, a)
                        }
                        Job::Names(b) if Some(i) == last_names => Done::Names(
                            b.into_iter().map(|b| (b, store.as_ref().and_then(|s| busy_app(s, &b)))).collect(),
                        ),
                        Job::Apps(_) | Job::Names(_) => continue,
                    };
                    if out.send(done).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            }
        });
        Self { tx, rx }
    }
}

fn busy_app(store: &Store, b: &Busy) -> Option<String> {
    let q = Query { from: b.from, to: b.to, trend_from: b.at, trend_to: b.at, trend_points: 1, metric: b.metric };
    view::top_app(&store.query(&q), b.metric).map(|a| a.def.name.clone())
}

/// OXI_TASKMGR_TIMELINE_DEMO=1: 30 made-up days, for screenshots.
fn is_demo() -> bool {
    std::env::var_os("OXI_TASKMGR_TIMELINE_DEMO").is_some()
}

fn demo_store() -> Option<Store> {
    let store = Store::new(std::env::temp_dir().join("oxi-timeline-demo"));
    let mut w = Writer::open(store.clone(), 31).ok()?;
    store.delete_all().ok()?;
    let now = now_minute();
    for row in demo::rows(now, 30, local_offset(now)) {
        w.append(&row).ok()?;
    }
    Some(store)
}

fn now_minute() -> u32 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| (d.as_secs() / 60) as u32)
}

/// What the page asks its caller to do.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    StartRecording,
}

pub struct State {
    loader: Option<Loader>,
    icons: crate::icons::Icons,
    status: crate::Status,
    pub filter: String,
    pub sort: SortBy<Col>,
    rows: Vec<SysMinute>,
    /// The first read has come back.
    loaded: bool,
    /// [`recorder::last_minute`] when the rows were last asked for.
    seen: Option<u32>,
    now: u32,
    /// Minutes from UTC to local time, now; also used for the past, so times across a change of
    /// daylight saving are an hour off, as in many charts.
    offset: i64,
    span: u32,
    /// The last minute shown; `None` keeps up with the clock.
    end: Option<u32>,
    metric: Metric,
    selection: Selection,
    /// The app whose line is drawn over the chart.
    app: Option<AppDef>,
    asked: Option<Query>,
    answer: Answer,
    busy: Vec<(Busy, Option<String>)>,
    busy_for: Option<(u32, u32, usize)>,
    /// Where a drag over the chart began.
    drag_from: Option<u32>,
}

impl State {
    pub fn new(status: crate::Status, icons: crate::icons::Icons, sort: Option<SortBy<Col>>) -> Self {
        Self {
            loader: None,
            icons,
            status,
            filter: String::new(),
            sort: sort.unwrap_or(SortBy::new(Col::Cpu, true)),
            rows: Vec::new(),
            loaded: false,
            seen: None,
            now: 0,
            offset: 0,
            span: DAY,
            end: None,
            metric: Metric::Cpu,
            selection: Selection::Latest,
            app: None,
            asked: None,
            answer: Answer::default(),
            busy: Vec::new(),
            busy_for: None,
            drag_from: None,
        }
    }

    /// Asks for what is new since the last frame and takes in what has arrived.
    fn update(&mut self, ctx: &egui::Context) {
        let now = now_minute();
        if now != self.now {
            (self.now, self.offset) = (now, local_offset(now));
        }
        // Out of `self` while its methods are used below.
        let loader = self.loader.take().unwrap_or_else(|| Loader::start(ctx.clone()));
        let written = recorder::last_minute();
        if self.seen != Some(written) {
            self.seen = Some(written);
            // Everything the first time and after a delete, then only the end.
            let from = if written == 0 { 0 } else { self.rows.last().map_or(0, |m| m.minute) };
            let _ = loader.tx.send(Job::System(from));
        }
        while let Ok(done) = loader.rx.try_recv() {
            match done {
                Done::System(from, new) => {
                    self.rows.retain(|m| m.minute < from);
                    self.rows.extend(new);
                    self.loaded = true;
                    self.asked = None;
                }
                Done::Apps(q, a) => {
                    if self.asked.as_ref() == Some(&q) {
                        self.answer = a;
                    }
                }
                Done::Names(b) => {
                    if is_demo()
                        && self.selection == Selection::Latest
                        && let Some((b, _)) = b.first()
                    {
                        self.selection = Selection::Moment(b.at);
                    }
                    self.busy = b;
                }
            }
        }
        let (from, to) = self.view();
        let key = (from, to, self.rows.len());
        if self.loaded && self.busy_for != Some(key) {
            self.busy_for = Some(key);
            let _ = loader.tx.send(Job::Names(view::busiest(&self.rows, from, to, 5)));
        }
        let (a, b) = self.selected();
        let q = Query {
            from: a,
            to: b,
            trend_from: from,
            trend_to: to,
            trend_points: TREND_POINTS.min(self.span) as usize,
            metric: self.metric,
        };
        if self.loaded && self.asked.as_ref() != Some(&q) {
            self.asked = Some(q.clone());
            let _ = loader.tx.send(Job::Apps(q));
        }
        self.loader = Some(loader);
    }

    /// Another page is showing: lets go of the history and the worker. Coming back reads it again.
    pub fn leave(&mut self) {
        if self.loader.take().is_some() {
            self.rows = Vec::new();
            self.answer = Answer::default();
            (self.loaded, self.seen, self.asked, self.busy_for) = (false, None, None, None);
        }
    }

    /// First and last minute of the chart.
    fn view(&self) -> (u32, u32) {
        let to = self.end.unwrap_or(self.now.saturating_sub(1));
        (to.saturating_sub(self.span - 1), to)
    }

    /// First and last minute the tiles and the table are about.
    fn selected(&self) -> (u32, u32) {
        match self.selection {
            Selection::Latest => {
                let m = self.rows.last().map_or(self.now, |m| m.minute);
                (m, m)
            }
            Selection::Moment(m) => (m, m),
            Selection::Visible => self.view(),
            Selection::Range(a, b) => (a, b),
        }
    }

    fn local(&self, minute: u32) -> i64 {
        i64::from(minute) + self.offset
    }

    fn day(&self, minute: u32) -> String {
        relative_day(self.local(minute), self.local(self.now))
    }

    /// "Today, 14:05"
    fn when(&self, minute: u32) -> String {
        format!("{}, {}", self.day(minute), clock(self.local(minute)))
    }

    /// "Today, 13:20 to 14:05", "28 Dec, 22:00 to Today, 14:05"
    fn when_range(&self, from: u32, to: u32) -> String {
        if from == to {
            return self.when(from);
        }
        let end = clock(self.local(to));
        if self.day(from) == self.day(to) {
            format!("{} to {end}", self.when(from))
        } else {
            format!("{} to {}, {end}", self.when(from), self.day(to))
        }
    }

    /// A gap ends when the next minute recorded begins, as its label in the chart says.
    fn when_gap(&self, g: &Gap) -> String {
        // The time before the first minute kept has no beginning of its own.
        let start = if g.kind == view::GapKind::NoData { g.from } else { g.start };
        self.when_range(start, g.end + 1)
    }

    fn set_metric(&mut self, m: Metric) {
        if self.metric != m {
            self.metric = m;
            self.sort = SortBy::new(Col::of(m), true);
        }
    }

    /// Moves the chart so that `minute` is on it.
    fn reveal(&mut self, minute: u32) {
        let (from, to) = self.view();
        if minute < from || minute > to {
            self.show_around(minute);
        }
    }

    fn show_around(&mut self, minute: u32) {
        let last = self.now.saturating_sub(1);
        let end = minute.saturating_add(self.span / 2);
        self.end = (end < last).then_some(end);
    }

    /// The state of recording, beside the page title.
    pub fn commands(&mut self, c: &mut Commands<'_>) -> Option<Action> {
        let p = Palette::of(c.ui);
        match recorder::state() {
            recorder::State::Off => c
                .button(ui_common::Icon::Record, "Start recording", true, "")
                .clicked()
                .then_some(Action::StartRecording),
            recorder::State::On => {
                let (dot, _) = c.ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                c.ui.painter().circle_filled(dot.center(), 4.0, p.success);
                c.ui.label("Recording").on_hover_text("Stop it under See more, or in Settings > Timeline");
                c.ui.add_space(4.0);
                None
            }
            recorder::State::Failed(e) => {
                c.ui.label(ui_common::Icon::Warning.sized(14.0).color(p.danger));
                c.ui.label(RichText::new("Not recording").color(p.danger)).on_hover_text(e);
                c.ui.add_space(4.0);
                None
            }
        }
    }

    pub fn show(&mut self, ui: &mut Ui) -> Option<Action> {
        self.update(ui.ctx());
        if !self.loaded {
            return None; // a few milliseconds
        }
        if self.rows.is_empty() {
            return self.empty(ui);
        }
        self.keys(ui);
        let height = ui.available_height();
        let small = height < 430.0;
        ui.add_space(4.0);
        if !small {
            self.tiles(ui);
            ui.add_space(4.0);
        }
        ui.horizontal(|ui| {
            self.span_buttons(ui);
            ui.add_space(4.0);
            self.busy(ui);
        });
        ui.add_space(2.0);
        self.chart(ui, (height * 0.32).clamp(80.0, 300.0));
        self.overview(ui);
        ui.add_space(4.0);
        self.table_title(ui);
        self.table(ui);
        None
    }

    fn empty(&mut self, ui: &mut Ui) -> Option<Action> {
        let p = Palette::of(ui);
        let on = recorder::state() != recorder::State::Off;
        let mut action = None;
        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() * 0.22).max(16.0));
            ui.label(ui_common::Icon::Timeline.sized(40.0).color(p.text_secondary));
            ui.add_space(10.0);
            let title =
                if on { "Recording. The first minute shows up shortly." } else { "See what used your PC, any time" };
            ui.label(RichText::new(title).font(semibold(16.0)));
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "Once a minute, Task Manager saves which apps used the CPU, memory, disk and GPU.\nThe history \
                     stays on this PC, takes about 12 MB for 30 days, and can be deleted in Settings.",
                )
                .color(p.text_secondary),
            );
            ui.add_space(12.0);
            if !on {
                let text = RichText::new("Start recording").color(p.on_accent);
                if ui.add(egui::Button::new(text).fill(p.accent).min_size(vec2(130.0, 32.0))).clicked() {
                    action = Some(Action::StartRecording);
                }
                ui.add_space(8.0);
                ui.label(
                    RichText::new("It records while Task Manager is open, also minimized to the notification area.")
                        .color(p.text_secondary),
                );
            }
        });
        action
    }

    /// Left and right move the chosen moment by a minute.
    fn keys(&mut self, ui: &Ui) {
        if !crate::dialogs::page_has_keys(ui.ctx()) {
            return;
        }
        let (left, right, esc) = ui.input(|i| {
            (
                i.key_pressed(egui::Key::ArrowLeft),
                i.key_pressed(egui::Key::ArrowRight),
                i.key_pressed(egui::Key::Escape),
            )
        });
        if left || right {
            let (a, b) = self.selected();
            let m = if left { a.saturating_sub(1) } else { b.saturating_add(1).min(self.now) };
            self.selection = Selection::Moment(m);
            self.reveal(m);
        } else if esc {
            self.app = None;
        }
    }

    // ---- Tiles ----

    fn tiles(&mut self, ui: &mut Ui) {
        let (from, to) = self.selected();
        let at = view::total(&self.rows, from, to);
        let gap = || view::gaps(&self.rows, from, to, self.now).first().map_or("Not recorded", |g| g.kind.label());
        let mut pick = None;
        let gap_w = 8.0;
        let w = ((ui.available_width() - gap_w * 4.0) / 5.0).max(60.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap_w;
            for m in Metric::ALL {
                let (value, sub) = match &at {
                    Some(at) => tile_text(m, at),
                    None => ("-".to_string(), gap().to_string()),
                };
                if tile(ui, w, m, &value, &sub, self.metric == m).clicked() {
                    pick = Some(m);
                }
            }
        });
        if let Some(m) = pick {
            self.set_metric(m);
        }
    }

    // ---- Busiest periods ----

    fn busy(&mut self, ui: &mut Ui) {
        let p = Palette::of(ui);
        let mut pick = None;
        let today_only = self.span <= DAY;
        ui.horizontal(|ui| {
            ui.set_min_height(28.0);
            ui.label(RichText::new("Busiest").color(p.text_secondary));
            if self.busy.is_empty() {
                ui.label(RichText::new("nothing was close to its limit here").color(p.text_secondary));
                return;
            }
            let text = |b: &Busy, app: &Option<String>| {
                let t = clock(self.local(b.from));
                let time = if today_only { t } else { format!("{} {t}", day_label(self.local(b.from))) };
                let app = app.as_ref().map(|a| format!(", {a}")).unwrap_or_default();
                (time, format!("{} {:.0}%{app}", b.metric.label(), b.level))
            };
            // The worst of them that fit, in the order of the chart; the others are in a menu.
            let chips = self.busy.iter().map(|(b, app)| (*b, Chip::new(ui, text(b, app)))).collect::<Vec<_>>();
            let gap = ui.spacing().item_spacing.x;
            let widths = chips.iter().map(|(_, c)| c.width() + gap);
            let mut chips = chips.iter().collect::<Vec<_>>();
            let mut rest = chips.split_off(fitting(widths, ui.available_width(), 64.0));
            chips.sort_by_key(|(b, _)| b.from);
            rest.sort_by_key(|(b, _)| b.from);
            let none = chips.is_empty();
            for (b, c) in chips {
                let on = matches!(self.selection, Selection::Moment(m) if (b.from..=b.to).contains(&m));
                if c.show(ui, on) {
                    pick = Some(*b);
                }
            }
            if !rest.is_empty() {
                let label = if none { "to choose from" } else { "more" };
                let label = RichText::new(format!("{} {label}", rest.len())).color(p.accent);
                ui.menu_button(label, |ui| {
                    for (b, c) in &rest {
                        let text = format!("{}  {}", c.time.text(), c.what.text());
                        if ui_common::MenuItem::new(&text).ui(ui).clicked() {
                            pick = Some(*b);
                            ui.close();
                        }
                    }
                });
            }
        });
        if let Some(b) = pick {
            self.set_metric(b.metric);
            self.selection = Selection::Moment(b.at);
            self.reveal(b.at);
        }
    }

    // ---- Chart ----

    fn chart(&mut self, ui: &mut Ui, height: f32) {
        const MARKS: f32 = 7.0;
        const AXIS: f32 = 20.0;
        let p = Palette::of(ui);
        let (outer, resp) =
            ui.allocate_exact_size(vec2(ui.available_width(), height + MARKS + AXIS), Sense::click_and_drag());
        let rect = Rect::from_min_max(outer.min + vec2(0.0, MARKS), outer.max - vec2(0.0, AXIS));
        let (from, to) = self.view();
        let scale = Scale { rect, from, minutes: (to - from + 1) as f32 };
        let color = color_of(ui, self.metric);
        let n = ((rect.width() / 2.0) as usize).clamp(1, (to - from + 1) as usize);
        let points = view::buckets(&self.rows, from, to, n, self.metric);
        let max = if self.metric == Metric::Network {
            nice_max(points.iter().flatten().map(|l| l.peak).fold(0.0, f32::max))
        } else {
            100.0
        };

        let painter = ui.painter_at(rect);
        let line = Stroke::new(1.0, p.divider);
        for i in 1..4 {
            let y = rect.top() + rect.height() * i as f32 / 4.0;
            painter.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], line);
        }
        let ticks = self.ticks(from, to);
        let gaps = view::gaps(&self.rows, from, to, self.now);
        for g in &gaps {
            self.paint_gap(ui, &scale, g);
        }
        paint_levels(&painter, rect, &points, max, color);
        if let Some(app) = self.app_line(max) {
            paint_line(&painter, rect, &app, Stroke::new(1.5, p.text));
        }

        // The chosen range or moment.
        let chosen = match self.selection {
            Selection::Range(a, b) => Some((a, b)),
            Selection::Moment(m) => Some((m, m)),
            Selection::Latest | Selection::Visible => None,
        };
        let mut tag = None;
        if let Some((a, b)) = chosen
            && b >= from
            && a <= to
        {
            if a == b {
                let x = scale.middle_of(a);
                painter.vline(x, rect.y_range(), Stroke::new(1.5, p.text));
                if let Some(l) = view::total(&self.rows, a, a).map(|m| self.metric.of(&m)) {
                    painter.circle_filled(pos2(x, y_of(rect, l.avg, max)), 4.0, p.text);
                }
                let time = clock(self.local(a));
                let day = (self.span > DAY).then(|| day_label(self.local(a)));
                tag = Some((x, day.map_or(time.clone(), |d| format!("{d}, {time}"))));
            } else {
                let r = Rect::from_x_y_ranges(scale.left_of(a)..=scale.left_of(b + 1), rect.y_range());
                painter.rect_filled(r, 0.0, p.accent.gamma_multiply(0.18));
                for x in [r.left(), r.right()] {
                    painter.vline(x, rect.y_range(), Stroke::new(1.0, p.accent));
                }
            }
        }
        painter.rect_stroke(rect, 4.0, line, StrokeKind::Inside);
        let small = FontId::proportional(11.0);
        let title = match self.metric {
            Metric::Network => "Network, average and peak".to_string(),
            Metric::Disk => "% Disk active time, average and peak".to_string(),
            m => format!("% {}, average and peak", m.label()),
        };
        let title = match &self.app {
            Some(a) if self.app_line(max).is_some() => format!("{title}; {} drawn over it", a.name),
            _ => title,
        };
        let top = if self.metric == Metric::Network { format_bits_per_sec(f64::from(max)) } else { "100%".into() };
        // On a backing of their own, so the chosen moment's line and tall peaks don't run through them.
        let back = p.content.gamma_multiply(0.85);
        let top = painter.layout_no_wrap(top, small.clone(), p.text_secondary);
        let top_at = Rect::from_min_size(pos2(rect.right() - 6.0 - top.size().x, rect.top() + 4.0), top.size());
        let title = one_line(ui, &title, small.clone(), p.text_secondary, top_at.left() - rect.left() - 18.0);
        let title_at = Rect::from_min_size(rect.left_top() + vec2(6.0, 4.0), title.size());
        for (at, text) in [(title_at, title), (top_at, top)] {
            painter.rect_filled(at.expand2(vec2(3.0, 1.0)), 2.0, back);
            painter.galley(at.min, text, p.text_secondary);
        }

        // Marks over the busiest periods, the time axis, and the moment's time on it.
        let painter = ui.painter_at(outer);
        for (b, _) in &self.busy {
            let (x0, x1) = (scale.left_of(b.from), scale.left_of(b.to + 1));
            let bar = Rect::from_x_y_ranges(x0..=x1.max(x0 + 3.0), outer.top()..=outer.top() + 4.0);
            painter.rect_filled(bar, 2.0, p.warning);
        }
        let y = rect.bottom() + 3.0;
        let tag = tag.map(|(x, text)| {
            let g = painter.layout_no_wrap(text, FontId::proportional(11.5), p.content);
            let half = g.size().x / 2.0 + 6.0;
            let x = x.clamp(rect.left() + half, rect.right() - half);
            (Rect::from_center_size(pos2(x, y + 8.0), vec2(half * 2.0, 16.0)), g)
        });
        for (m, text) in &ticks {
            let g = painter.layout_no_wrap(text.clone(), small.clone(), p.text_secondary);
            let at = Rect::from_min_size(pos2(scale.left_of(*m), y), g.size());
            if at.right() <= rect.right() && !tag.as_ref().is_some_and(|(r, _)| r.expand(6.0).intersects(at)) {
                painter.galley(at.min, g, p.text_secondary);
            }
        }
        if let Some((r, g)) = tag {
            painter.rect_filled(r, 4.0, p.text);
            painter.galley(r.center() - g.size() / 2.0, g, p.content);
        }
        self.point_at(ui, &resp, &scale, n, &gaps);
    }

    /// Clicks, drags and the hover readout.
    fn point_at(&mut self, ui: &Ui, resp: &Response, scale: &Scale, n: usize, gaps: &[Gap]) {
        let (from, to) = self.view();
        let bucket = |x: f32| {
            let i = (((x - scale.rect.left()) / scale.rect.width()).clamp(0.0, 1.0) * n as f32) as usize;
            view::bucket_minutes(i, from, to, n)
        };
        if resp.drag_started()
            && let Some(at) = ui.input(|i| i.pointer.press_origin())
        {
            self.drag_from = Some(scale.minute_at(at.x));
        }
        if resp.dragged()
            && let (Some(a), Some(at)) = (self.drag_from, resp.interact_pointer_pos())
        {
            let b = scale.minute_at(at.x);
            self.selection = Selection::Range(a.min(b), a.max(b));
        }
        if resp.drag_stopped() {
            self.drag_from = None;
        }
        if resp.clicked()
            && let Some(at) = resp.interact_pointer_pos()
        {
            let (a, b) = bucket(at.x);
            let m = view::highest(&self.rows, a, b, self.metric).unwrap_or(a);
            self.selection = Selection::Moment(m);
        }
        if self.drag_from.is_some() {
            return;
        }
        let Some(at) = resp.hover_pos().filter(|p| scale.rect.contains(*p)) else { return };
        ui.painter_at(scale.rect).vline(
            at.x,
            scale.rect.y_range(),
            Stroke::new(1.0, Palette::of(ui).text_secondary.gamma_multiply(0.6)),
        );
        let (a, b) = bucket(at.x);
        let text = match view::total(&self.rows, a, b) {
            Some(m) => {
                let l = self.metric.of(&m);
                format!(
                    "{}\n{}: {} on average, {} at its peak",
                    self.when_range(a, b),
                    self.metric.label(),
                    machine_text(self.metric, l.avg),
                    machine_text(self.metric, l.peak)
                )
            }
            None => {
                let why = gaps.iter().find(|g| g.from <= b && a <= g.to);
                match why {
                    Some(g) => format!("{}\n{}", g.kind.label(), self.when_gap(g)),
                    None => self.when_range(a, b),
                }
            }
        };
        resp.clone().on_hover_text_at_pointer(text);
    }

    /// Round local times across the chart, with their labels.
    fn ticks(&self, from: u32, to: u32) -> Vec<(u32, String)> {
        let step: i64 = match self.span {
            0..=60 => 10,
            61..=360 => 60,
            361..=DAY => 240,
            s if s <= 7 * DAY => i64::from(DAY),
            _ => 5 * i64::from(DAY),
        };
        let first = self.local(from);
        let mut t = first + (step - first.rem_euclid(step)) % step;
        let mut out = Vec::new();
        while t <= self.local(to) {
            let text = if self.span <= DAY { clock(t) } else { day_label(t) };
            if let Ok(m) = u32::try_from(t - self.offset) {
                out.push((m, text));
            }
            t += step;
        }
        out
    }

    fn paint_gap(&self, ui: &Ui, scale: &Scale, g: &Gap) {
        let (x0, x1) = (scale.left_of(g.from), scale.left_of(g.to + 1));
        if x1 - x0 < 2.0 {
            return;
        }
        let p = Palette::of(ui);
        let r = Rect::from_x_y_ranges(x0..=x1, scale.rect.y_range()).intersect(scale.rect);
        let painter = ui.painter_at(r);
        // The time before the first minute kept is no event: it stays in the background.
        let no_data = g.kind == view::GapKind::NoData;
        painter.rect_filled(r, 0.0, if no_data { p.hover.gamma_multiply(0.5) } else { p.hover });
        let font = FontId::proportional(if no_data { 11.0 } else { 12.0 });
        let name = painter.layout_no_wrap(g.kind.label().into(), font, p.text_secondary);
        let times = format!("{} to {}", clock(self.local(g.start)), clock(self.local(g.end + 1)));
        let times = painter.layout_no_wrap(times, FontId::proportional(11.0), p.text_secondary);
        let w = name.size().x.max(times.size().x);
        if r.width() < w + 12.0 || r.height() < 60.0 {
            return;
        }
        // Times only make sense for a gap within a day or so.
        let two = g.end - g.start < DAY && !no_data;
        let size = vec2(w + 12.0, name.size().y + if two { times.size().y } else { 0.0 } + 6.0);
        let back = Rect::from_center_size(r.center(), size);
        painter.galley(pos2(back.center().x - name.size().x / 2.0, back.top() + 3.0), name.clone(), p.text_secondary);
        if two {
            let at = pos2(back.center().x - times.size().x / 2.0, back.top() + 3.0 + name.size().y);
            painter.galley(at, times, p.text_secondary);
        }
    }

    /// The chosen app's share of the chart, 0..=1. Disk has none: the chart shows active time and
    /// an app has only bytes.
    fn app_line(&self, max: f32) -> Option<Vec<Option<f32>>> {
        let app = self.app.as_ref()?;
        let used = self.answer.apps.iter().find(|a| *a.def == *app)?;
        let unit = match self.metric {
            Metric::Disk => return None,
            Metric::Memory => self.rows.last().map_or(0.0, |m| m.mem_total_mb),
            _ => max,
        };
        (unit > 0.0).then(|| used.trend.iter().map(|v| v.map(|v| (v / unit).min(1.0))).collect())
    }

    // ---- Range buttons and the overview ----

    fn span_buttons(&mut self, ui: &mut Ui) {
        let labels: Vec<&str> = SPANS.iter().map(|s| s.0).collect();
        let at = SPANS.iter().position(|s| s.1 == self.span);
        let Some(i) = segmented(ui, "timeline_span", &labels, at) else { return };
        // Stay around what is being looked at.
        let around = match self.selection {
            Selection::Moment(m) => Some(m),
            Selection::Range(a, b) => Some(a + (b - a) / 2),
            Selection::Latest | Selection::Visible => self.end.map(|e| e.saturating_sub(self.span / 2)),
        };
        self.span = SPANS[i].1;
        match around {
            Some(m) => self.show_around(m),
            None => self.end = None,
        }
    }

    /// All that is recorded, with the part the chart shows marked on it.
    fn overview(&mut self, ui: &mut Ui) {
        let p = Palette::of(ui);
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width().max(60.0), 24.0), Sense::click_and_drag());
        let first = self.rows.first().map_or(self.now, |m| m.minute);
        let to = self.now;
        let from = first.min(to.saturating_sub(30 * DAY)).max(to.saturating_sub(90 * DAY));
        let scale = Scale { rect, from, minutes: (to - from + 1) as f32 };
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 4.0, p.chrome);
        let n = (rect.width() / 3.0) as usize;
        let points = view::buckets(&self.rows, from, to, n, self.metric);
        let max = match self.metric {
            Metric::Network => nice_max(points.iter().flatten().map(|l| l.avg).fold(0.0, f32::max)),
            _ => 100.0,
        };
        let flat: Vec<Option<Level>> =
            points.into_iter().map(|l| l.map(|l| Level { avg: l.avg, peak: l.avg })).collect();
        paint_levels(&painter, rect.shrink2(vec2(0.0, 3.0)), &flat, max, color_of(ui, self.metric));
        let (a, b) = self.view();
        let (x0, x1) = (scale.left_of(a), scale.left_of(b + 1));
        let window = Rect::from_x_y_ranges(x0.min(x1 - 6.0).max(rect.left())..=x1.min(rect.right()), rect.y_range());
        painter.rect_filled(window, 3.0, p.accent.gamma_multiply(0.22));
        painter.rect_stroke(window, 3.0, Stroke::new(1.5, p.accent), StrokeKind::Inside);
        painter.rect_stroke(rect, 4.0, Stroke::new(1.0, p.divider), StrokeKind::Inside);
        if (resp.clicked() || resp.dragged())
            && let Some(at) = resp.interact_pointer_pos()
        {
            self.show_around(scale.minute_at(at.x));
            if let Selection::Moment(m) = self.selection {
                let (a, b) = self.view();
                if !(a..=b).contains(&m) {
                    self.selection = Selection::Visible;
                }
            }
        }
        let hover = resp.hover_pos().map(|at| scale.minute_at(at.x));
        if let Some(m) = hover {
            resp.on_hover_text_at_pointer(self.when(m));
        }
    }

    // ---- Table ----

    fn table_title(&mut self, ui: &mut Ui) {
        let (from, to) = self.selected();
        let title = self.when_range(from, to);
        ui.horizontal(|ui| {
            ui.set_min_height(28.0);
            ui.label(RichText::new(title).font(semibold(14.5)));
            ui.add_space(4.0);
            let moment = matches!(self.selection, Selection::Latest | Selection::Moment(_));
            if let Some(i) = segmented(ui, "timeline_mode", &["Moment", "Range"], Some(usize::from(!moment))) {
                self.selection = if i == 1 {
                    Selection::Visible
                } else {
                    match view::highest(&self.rows, from, to, self.metric) {
                        Some(m) => Selection::Moment(m),
                        None => Selection::Latest,
                    }
                };
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let away = self.end.is_some() || self.selection != Selection::Latest;
                if away && ui.button("Back to now").clicked() {
                    (self.end, self.selection) = (None, Selection::Latest);
                }
            });
        });
    }

    fn table(&mut self, ui: &mut Ui) {
        let p = Palette::of(ui);
        if self.answer.minutes == 0 {
            let (from, to) = self.selected();
            let gaps = view::gaps(&self.rows, from, to, self.now);
            ui.add_space(12.0);
            let text = gaps.first().map_or("Nothing was recorded here.".to_string(), |g| {
                format!("{}: {}.", g.kind.label(), self.when_gap(g))
            });
            ui.label(RichText::new(text).color(p.text_secondary));
            return;
        }
        let apps = self.sorted();
        let network = self.answer.apps.iter().any(|a| a.used.net > 0.0) || self.answer.others.net > 0.0;
        let mut cols: Vec<Col> = Col::ALL.into_iter().filter(|c| *c != Col::Network || network).collect();
        fit_columns(
            &mut cols,
            Col::of(self.metric),
            ui.available_width() - ui.spacing().scroll.allocated_width(),
            table::GAP,
        );
        let others = self.filter.trim().is_empty() && self.answer.others.count > 0;
        let mem_total = self.rows.last().map_or(0.0, |m| m.mem_total_mb).max(1.0);
        let (color, colors) = (color_of(ui, self.metric), Resources::of(ui));

        let cursor = self.app.as_ref().and_then(|d| apps.iter().position(|a| *a.def == *d));
        let mut scroll_to = None;
        if let Some(i) = crate::keys::list_keys(ui, apps.len(), cursor, |k| apps[k].def.name.clone()) {
            self.app = Some((*apps[i].def).clone());
            scroll_to = Some(i);
        }
        let mut sort = None;
        let widths: Vec<Width> = cols.iter().map(|c| c.table_width()).collect();
        let mut clicked = None;
        let peak_of = match self.metric {
            Metric::Network => Metric::Cpu,
            m => m,
        };
        table::show(ui, "timeline", &widths, table::HEAD, None, |mut t| {
            if let Some(i) = scroll_to {
                t = t.scroll_to_row(i, None);
            }
            t.resizable(false)
                .header(table::HEAD, |mut h| {
                    for &c in &cols {
                        h.col(|ui| {
                            let right = !matches!(c, Col::Name | Col::Trend);
                            let (title, sorted) = (c.title(), self.sort.arrow(c));
                            let r = table::Head { title, right, sorted, ..Default::default() }.show(ui);
                            let r = match c {
                                Col::Trend => {
                                    r.on_hover_text(format!("{} over the time in the chart", self.metric.label()))
                                }
                                Col::Peak => r.on_hover_text(format!("Highest {} in one sample", peak_of.label())),
                                _ => r,
                            };
                            if r.clicked() && c != Col::Trend {
                                sort = Some(c);
                            }
                        });
                    }
                })
                .body(|body| {
                    body.rows(table::ROW, apps.len() + usize::from(others), |mut row| {
                        let app = apps.get(row.index());
                        let used = app.map_or(&self.answer.others, |a| &a.used);
                        row.set_selected(app.is_some_and(|a| self.app.as_ref() == Some(&*a.def)));
                        for &c in &cols {
                            row.col(|ui| match c {
                                Col::Name => match app {
                                    Some(a) => {
                                        table::tight(ui);
                                        let path = full_path(&a.def.path);
                                        self.icons.show_path(ui, &path);
                                        let count = (used.count > 1).then_some(usize::from(used.count));
                                        let tip = [a.def.name.as_str(), &path].join("\n");
                                        table::name(ui, &a.def.name, count).on_hover_text(tip.trim_end());
                                    }
                                    None => {
                                        ui.add_space(crate::icons::SIZE + 10.0);
                                        ui.label(RichText::new("Other apps").color(p.text_secondary))
                                            .on_hover_text(format!("{} processes that used little", used.count));
                                    }
                                },
                                Col::Trend => {
                                    if let Some(a) = app {
                                        sparkline(ui, &a.trend, color);
                                    }
                                }
                                Col::Cpu => {
                                    number(ui, percent(used.cpu.avg), Some((colors.cpu, used.cpu.avg / 100.0)));
                                }
                                Col::Peak if app.is_none() => {}
                                Col::Peak => {
                                    let v = peak_of.of_app(used).peak;
                                    number(ui, app_text(peak_of, v), None);
                                }
                                Col::Memory => {
                                    let v = used.mem_mb.avg;
                                    let heat = (colors.memory, v / mem_total * 4.0);
                                    number(ui, app_text(Metric::Memory, v), Some(heat));
                                }
                                Col::Disk => {
                                    let v = used.disk.avg;
                                    let heat = (colors.disk, v / (30.0 * MB as f32));
                                    number(ui, app_text(Metric::Disk, v), Some(heat));
                                }
                                Col::Network => {
                                    let heat = (colors.network, used.net * 8.0 / 50e6);
                                    number(ui, app_text(Metric::Network, used.net), Some(heat));
                                }
                                Col::Gpu => {
                                    number(ui, percent(used.gpu.avg), Some((colors.gpu, used.gpu.avg / 100.0)));
                                }
                            });
                        }
                        let resp = row.response();
                        let Some(a) = app else { return };
                        if resp.clicked() {
                            clicked = Some((*a.def).clone());
                        }
                        table::row_menu(&resp, (*a.def).clone(), |ui, app| {
                            let path = full_path(&app.path);
                            let known = !path.is_empty();
                            if ui_common::MenuItem::new("Open file location").enabled(known).ui(ui).clicked() {
                                if let Err(e) = taskmgr_sys::open_file_location(&path) {
                                    self.status.set(format!("Could not open the folder: {e}"));
                                }
                                ui.close();
                            }
                            if ui_common::MenuItem::new("Search online").ui(ui).clicked() {
                                if let Err(e) = taskmgr_sys::search_online(&app.name) {
                                    self.status.set(format!("Could not open the browser: {e}"));
                                }
                                ui.close();
                            }
                        });
                    });
                });
        });
        if let Some(c) = sort {
            self.sort.click(c, c != Col::Name);
        }
        if let Some(d) = clicked {
            // A second click takes the line off the chart again.
            self.app = (self.app.as_ref() != Some(&d)).then_some(d);
        }
    }

    fn sorted(&self) -> Vec<AppUse> {
        let f = self.filter.trim().to_lowercase();
        let mut v: Vec<AppUse> = self
            .answer
            .apps
            .iter()
            .filter(|a| {
                f.is_empty() || a.def.name.to_lowercase().contains(&f) || a.def.path.to_lowercase().contains(&f)
            })
            .cloned()
            .collect();
        let peak_of = if self.metric == Metric::Network { Metric::Cpu } else { self.metric };
        let key = |a: &AppMinute| match self.sort.key {
            Col::Name | Col::Trend => 0.0,
            Col::Cpu => a.cpu.avg,
            Col::Peak => peak_of.of_app(a).peak,
            Col::Memory => a.mem_mb.avg,
            Col::Disk => a.disk.avg,
            Col::Network => a.net,
            Col::Gpu => a.gpu.avg,
        };
        v.sort_by(|a, b| {
            let o = match self.sort.key {
                Col::Name => cmp_text(&a.def.name, &b.def.name),
                _ => key(&a.used).total_cmp(&key(&b.used)),
            };
            self.sort.apply(o).then_with(|| cmp_text(&a.def.name, &b.def.name))
        });
        v
    }
}

/// Leaves out the columns a narrow window has no room for, the least needed first, so the table
/// under the chart needs no sideways scrolling. `keep` always stays.
fn fit_columns(cols: &mut Vec<Col>, keep: Col, room: f32, gap: f32) {
    let needed = |cols: &[Col]| cols.iter().map(|c| c.width() + gap).sum::<f32>() - gap;
    for c in [Col::Trend, Col::Peak, Col::Network, Col::Gpu] {
        if needed(cols) <= room {
            return;
        }
        cols.retain(|x| *x != c || c == keep);
    }
}

/// `text` on one line, shortened with "…" to `width`.
fn one_line(ui: &Ui, text: &str, font: FontId, color: Color32, width: f32) -> Arc<Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(0.0));
    ui.painter().layout_job(job)
}

/// Minutes to pixels.
struct Scale {
    rect: Rect,
    from: u32,
    minutes: f32,
}

impl Scale {
    fn left_of(&self, minute: u32) -> f32 {
        let d = f64::from(minute) - f64::from(self.from);
        self.rect.left() + self.rect.width() * (d as f32 / self.minutes)
    }

    fn middle_of(&self, minute: u32) -> f32 {
        self.left_of(minute) + self.rect.width() / self.minutes / 2.0
    }

    fn minute_at(&self, x: f32) -> u32 {
        let t = ((x - self.rect.left()) / self.rect.width()).clamp(0.0, 1.0);
        self.from + ((t * self.minutes) as u32).min((self.minutes as u32).saturating_sub(1))
    }
}

fn color_of(ui: &Ui, m: Metric) -> Color32 {
    let c = Resources::of(ui);
    match m {
        Metric::Cpu => c.cpu,
        Metric::Memory => c.memory,
        Metric::Disk => c.disk,
        Metric::Network => c.network,
        Metric::Gpu => c.gpu,
    }
}

fn y_of(rect: Rect, v: f32, max: f32) -> f32 {
    rect.bottom() - rect.height() * (v / max).clamp(0.0, 1.0)
}

/// The average as a line over a soft fill, and the peak as a paler band above it. A missing point
/// breaks both.
fn paint_levels(painter: &egui::Painter, rect: Rect, points: &[Option<Level>], max: f32, color: Color32) {
    let step = rect.width() / points.len().max(1) as f32;
    let x = |i: usize| rect.left() + step * (i as f32 + 0.5);
    let (fill, band) = (color.gamma_multiply(0.30), color.gamma_multiply(0.22));
    let mut mesh = Mesh::default();
    let mut lines: Vec<Vec<Pos2>> = Vec::new();
    for run in runs(points) {
        let mut line = Vec::with_capacity(run.len());
        let single = run.len() == 1;
        for i in run {
            let Some(l) = points[i] else { continue };
            // A lone minute between two gaps still shows, as a narrow column.
            let xs = if single { vec![x(i) - (step / 2.0).max(1.0), x(i) + (step / 2.0).max(1.0)] } else { vec![x(i)] };
            for (k, x) in xs.into_iter().enumerate() {
                let (a, b, c) =
                    (pos2(x, rect.bottom()), pos2(x, y_of(rect, l.avg, max)), pos2(x, y_of(rect, l.peak, max)));
                let v = mesh.vertices.len() as u32;
                for (pos, color) in [(a, fill), (b, fill), (b, band), (c, band)] {
                    mesh.colored_vertex(pos, color);
                }
                if !line.is_empty() || k > 0 {
                    for q in [0, 2] {
                        let (p0, p1) = (v - 4 + q, v + q);
                        mesh.add_triangle(p0, p0 + 1, p1);
                        mesh.add_triangle(p0 + 1, p1, p1 + 1);
                    }
                }
                line.push(b);
            }
        }
        lines.push(line);
    }
    painter.add(Shape::mesh(mesh));
    for l in lines {
        painter.add(Shape::line(l, Stroke::new(1.5, color)));
    }
}

/// Shares (0..=1) as a line, broken where there is no data.
fn paint_line(painter: &egui::Painter, rect: Rect, points: &[Option<f32>], stroke: Stroke) {
    let step = rect.width() / points.len().max(1) as f32;
    for run in runs(points) {
        let line: Vec<Pos2> = run
            .filter_map(|i| Some(pos2(rect.left() + step * (i as f32 + 0.5), y_of(rect, points[i]?, 1.0))))
            .collect();
        if line.len() > 1 {
            painter.add(Shape::line(line, stroke));
        }
    }
}

/// The stretches of points that are there.
fn runs<T>(points: &[Option<T>]) -> Vec<std::ops::Range<usize>> {
    let mut out: Vec<std::ops::Range<usize>> = Vec::new();
    for (i, p) in points.iter().enumerate() {
        if p.is_none() {
            continue;
        }
        match out.last_mut() {
            Some(r) if r.end == i => r.end = i + 1,
            _ => out.push(i..i + 1),
        }
    }
    out
}

fn sparkline(ui: &mut Ui, points: &[Option<f32>], color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 18.0), Sense::hover());
    let max = points.iter().flatten().fold(0f32, |a, b| a.max(*b));
    if max <= 0.0 || !ui.is_rect_visible(rect) {
        return;
    }
    let levels: Vec<Option<Level>> = points.iter().map(|v| v.map(|v| Level { avg: v, peak: v })).collect();
    paint_levels(&ui.painter_at(rect), rect.shrink2(vec2(0.0, 1.0)), &levels, max, color);
}

fn percent(v: f32) -> String {
    if v < 0.05 {
        "0%".into()
    } else if v < 9.95 {
        format!("{v:.1}%")
    } else {
        format!("{v:.0}%")
    }
}

/// An app's figure as its column shows it.
fn app_text(m: Metric, v: f32) -> String {
    match m {
        Metric::Cpu | Metric::Gpu => percent(v),
        Metric::Memory => format_bytes(f64::from(v) * MB),
        Metric::Disk => format!("{}/s", format_bytes(f64::from(v))),
        Metric::Network => format_bits_per_sec(f64::from(v)),
    }
}

/// The machine's figure as the chart measures it.
fn machine_text(m: Metric, v: f32) -> String {
    if m == Metric::Network { format_bits_per_sec(f64::from(v)) } else { format!("{v:.0}%") }
}

/// The large and the small line of a tile.
fn tile_text(m: Metric, at: &SysMinute) -> (String, String) {
    let l = m.of(at);
    let sub = match m {
        Metric::Cpu => format!("peak {:.0}%", l.peak),
        Metric::Memory => format_bytes(f64::from(at.mem_mb.avg) * MB),
        Metric::Disk => format!("{}/s", format_bytes(f64::from(at.disk_read + at.disk_write))),
        Metric::Network => format!("peak {}", format_bits_per_sec(f64::from(l.peak))),
        Metric::Gpu => format!("{} VRAM", format_bytes(f64::from(at.vram_mb) * MB)),
    };
    (machine_text(m, l.avg), sub)
}

/// The next round figure above `v` bytes per second, in bits.
fn nice_max(v: f32) -> f32 {
    let bits = f64::from(v.max(12_500.0)) * 8.0;
    let mag = 10f64.powf(bits.log10().floor());
    let step = [1.0, 2.0, 5.0, 10.0].into_iter().find(|s| s * mag >= bits).unwrap_or(10.0);
    (step * mag / 8.0) as f32
}

/// One figure of the chosen moment: the resource in its colour and how much of it was used. The
/// rest of what is known is in the hint.
fn tile(ui: &mut Ui, w: f32, m: Metric, value: &str, sub: &str, on: bool) -> Response {
    // Too narrow for "Network" and "123.4 Mbps" on one line: the figure goes below the name.
    let stacked = w < 152.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(w, if stacked { 44.0 } else { 34.0 }), Sense::click());
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let p = Palette::of(ui);
    let (fill, line) = match on {
        true => (p.selected, p.accent),
        false if resp.hovered() => (p.hover, p.divider),
        false => (Color32::TRANSPARENT, p.divider),
    };
    let painter = ui.painter_at(rect);
    painter.rect(rect, 6.0, fill, Stroke::new(1.0, line), StrokeKind::Inside);
    let inner = rect.shrink2(vec2(10.0, 0.0));
    let (name_at, value_at, align) = if stacked {
        let (x, y) = (inner.left(), rect.center().y);
        (pos2(x, y - 9.0), pos2(x, y + 9.0), Align2::LEFT_CENTER)
    } else {
        (inner.left_center(), inner.right_center(), Align2::RIGHT_CENTER)
    };
    painter.text(name_at, Align2::LEFT_CENTER, m.label(), semibold(12.5), color_of(ui, m));
    painter.text(value_at, align, value, semibold(14.5), p.text);
    resp.on_hover_text(format!("{}: {value}, {sub}", m.label()))
}

/// How many of `widths` fit in `room`: all of them, or as many as leave `more` for a button after them.
fn fitting(widths: impl Iterator<Item = f32> + Clone, room: f32, more: f32) -> usize {
    if widths.clone().sum::<f32>() <= room {
        return widths.count();
    }
    let mut left = room - more;
    widths
        .take_while(|w| {
            left -= w;
            left >= 0.0
        })
        .count()
}

/// A busy period as a button: its time, and what was busy.
struct Chip {
    time: Arc<Galley>,
    what: Arc<Galley>,
}

impl Chip {
    fn new(ui: &Ui, (time, what): (String, String)) -> Self {
        let color = Palette::of(ui).text;
        let galley = |text, font| ui.painter().layout_no_wrap(text, font, color);
        Self { time: galley(time, semibold(12.5)), what: galley(what, FontId::proportional(12.5)) }
    }

    fn width(&self) -> f32 {
        9.0 + 3.0 + 6.0 + self.time.size().x + 6.0 + self.what.size().x + 9.0
    }

    /// Returns true when it is clicked.
    fn show(&self, ui: &mut Ui, on: bool) -> bool {
        let p = Palette::of(ui);
        let (rect, resp) = ui.allocate_exact_size(vec2(self.width(), 26.0), Sense::click());
        let fill = if on {
            p.selected
        } else if resp.hovered() {
            p.hover
        } else {
            Color32::TRANSPARENT
        };
        let painter = ui.painter();
        painter.rect_filled(rect, 13.0, fill);
        painter.rect_stroke(rect, 13.0, Stroke::new(1.0, if on { p.accent } else { p.divider }), StrokeKind::Inside);
        let mark = Rect::from_center_size(pos2(rect.left() + 10.5, rect.center().y), vec2(3.0, 12.0));
        painter.rect_filled(mark, 1.5, p.warning);
        let mut x = rect.left() + 18.0;
        for g in [&self.time, &self.what] {
            painter.galley(pos2(x, rect.center().y - g.size().y / 2.0), g.clone(), p.text);
            x += g.size().x + 6.0;
        }
        resp.on_hover_text("Go to this moment").clicked()
    }
}

/// A row of choices in one frame. Returns the one clicked.
fn segmented(ui: &mut Ui, id: &str, labels: &[&str], on: Option<usize>) -> Option<usize> {
    let p = Palette::of(ui);
    let font = FontId::proportional(12.5);
    let galleys: Vec<_> =
        labels.iter().map(|l| ui.painter().layout_no_wrap((*l).to_string(), font.clone(), p.text)).collect();
    let widths: Vec<f32> = galleys.iter().map(|g| g.size().x + 18.0).collect();
    let (rect, _) = ui.allocate_exact_size(vec2(widths.iter().sum(), 28.0), Sense::hover());
    ui.painter().rect_filled(rect, 6.0, p.hover);
    let mut x = rect.left();
    let mut out = None;
    for (i, (g, w)) in galleys.into_iter().zip(widths).enumerate() {
        let r = Rect::from_min_size(pos2(x, rect.top()), vec2(w, rect.height()));
        x += w;
        let resp = ui.interact(r, ui.id().with((id, i)), Sense::click());
        if on == Some(i) {
            ui.painter().rect(r.shrink(2.0), 4.0, p.content, Stroke::new(1.0, p.divider), StrokeKind::Inside);
        } else if resp.hovered() {
            ui.painter().rect_filled(r.shrink(2.0), 4.0, p.divider);
        }
        ui.painter().galley(r.center() - g.size() / 2.0, g, p.text);
        if resp.clicked() {
            out = Some(i);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chips_that_fit() {
        let fit = |room| fitting([100.0, 50.0, 80.0].into_iter(), room, 64.0);
        assert_eq!((fit(230.0), fit(229.0), fit(214.0), fit(213.0), fit(100.0)), (3, 2, 2, 1, 0));
    }

    #[test]
    fn column_keys() {
        for c in Col::ALL {
            assert_eq!(Col::from_key(c.key()), (c != Col::Trend).then_some(c));
        }
    }

    #[test]
    fn narrow_windows_keep_every_column_reachable() {
        let fit = |network: bool, room: f32| {
            let mut v: Vec<Col> = Col::ALL.into_iter().filter(|c| *c != Col::Network || network).collect();
            fit_columns(&mut v, Col::Network, room, table::GAP);
            v
        };
        assert_eq!(fit(false, 600.0).len(), 7);
        // What the narrowest window (560 px) leaves.
        assert_eq!(fit(false, 478.0), [Col::Name, Col::Cpu, Col::Peak, Col::Memory, Col::Disk, Col::Gpu]);
        assert_eq!(fit(true, 478.0), [Col::Name, Col::Cpu, Col::Memory, Col::Disk, Col::Network, Col::Gpu]);
        assert_eq!(fit(true, 700.0).len(), 8);
        // The column of the chosen figure is never the one to go.
        assert!(fit(true, 100.0).contains(&Col::Network));
    }

    #[test]
    fn figures() {
        assert_eq!((percent(0.02).as_str(), percent(0.4).as_str(), percent(52.4).as_str()), ("0%", "0.4%", "52%"));
        assert_eq!(app_text(Metric::Memory, 4300.8), "4.2 GB");
        assert_eq!(app_text(Metric::Disk, 0.0), "0 B/s");
        assert_eq!(nice_max(0.0), 12_500.0);
        // 3 MB/s is 24 Mbps: the axis ends at 50.
        assert_eq!(format_bits_per_sec(f64::from(nice_max(3e6))), "50.0 Mbps");
    }

    #[test]
    fn runs_of_points() {
        assert_eq!(runs(&[Some(1), Some(2), None, Some(3)]), [0..2, 3..4]);
        assert_eq!(runs::<u8>(&[None, None]), []);
    }

    #[test]
    fn pixels_and_minutes() {
        let s = Scale { rect: Rect::from_min_size(pos2(10.0, 0.0), vec2(600.0, 100.0)), from: 1000, minutes: 60.0 };
        assert_eq!((s.left_of(1000), s.left_of(1060)), (10.0, 610.0));
        assert_eq!((s.minute_at(0.0), s.minute_at(15.0), s.minute_at(1e6)), (1000, 1000, 1059));
        assert_eq!(s.middle_of(1000), 15.0);
    }
}
