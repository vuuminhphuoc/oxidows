//! Settings page, saved as `key=value` lines in %APPDATA%\oxidows\taskmgr.ini
//! (`$XDG_CONFIG_HOME/oxidows/taskmgr.ini` elsewhere).

use std::path::PathBuf;

use std::sync::{Arc, Mutex};

use egui::{Align, InnerResponse, Layout, Rect, Response, RichText, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};
use ui_common::{Palette, theme};

use crate::Status;
use crate::columns::{self, TableColumn};

pub use ui_common::Theme;

/// Settings > Run as administrator: how Task Manager starts when it is not elevated already.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum AdminMode {
    /// As Windows' own: elevated only through "Run as administrator".
    #[default]
    Off,
    /// Starts itself again through the UAC prompt every time.
    Ask,
    /// Starts itself again through a scheduled task that has the user's full token: no prompt.
    Task,
}

impl AdminMode {
    pub const ALL: [AdminMode; 3] = [AdminMode::Off, AdminMode::Ask, AdminMode::Task];

    pub fn key(self) -> &'static str {
        match self {
            AdminMode::Off => "off",
            AdminMode::Ask => "ask",
            AdminMode::Task => "task",
        }
    }

    pub fn parse(v: &str) -> Self {
        Self::ALL.into_iter().find(|m| m.key() == v).unwrap_or_default()
    }

    pub fn label(self) -> &'static str {
        match self {
            AdminMode::Off => "Only when asked",
            AdminMode::Ask => "Always, with a UAC prompt",
            AdminMode::Task => "Always, without a prompt",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            AdminMode::Off => "Use \"Run as administrator\" at the top of the window when you need it",
            AdminMode::Ask => "Every start asks for administrator rights through UAC",
            AdminMode::Task => {
                "A scheduled task (Task Scheduler > oxidows) starts Task Manager with your full rights, so no \
                 prompt appears. Setting it up asks once. Any program running as you can then start this exe \
                 as administrator too."
            }
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct Settings {
    /// Label of the tab to open on start.
    pub default_tab: String,
    pub interval_ms: u64,
    pub always_on_top: bool,
    /// Hide the window when minimized; the notification-area icon brings it back.
    pub hide_when_minimized: bool,
    /// Minimize after "Switch to".
    pub minimize_on_use: bool,
    pub theme: Theme,
    pub transparency: bool,
    pub run_as_admin: AdminMode,
    pub group_by_type: bool,
    /// Memory, Disk and Network on the Processes page as percentages.
    pub values_pct: bool,
    /// Visible Processes columns, as keys (see `processes::PCol::key`).
    pub processes_columns: String,
    /// Visible Details columns, as keys (see `details::Col::key`).
    pub details_columns: String,
    /// Visible Users columns, as keys (see `users::Col::key`).
    pub users_columns: String,
    /// Visible Startup columns, as keys (see `startup::Col::key`).
    pub startup_columns: String,
    /// Visible App history columns, as keys (see `history::Col::key`).
    pub history_columns: String,
    /// Show DOMAIN\user on the Users page.
    pub show_full_account_name: bool,
    /// App history includes classic processes.
    pub history_all_processes: bool,
    /// Prompt before turning Efficiency mode on.
    pub confirm_efficiency_mode: bool,
    /// Sorted column per table, as `column:asc` / `column:desc`; empty for the table's default.
    /// Task Manager keeps each page's sort order the same way.
    pub sort_processes: String,
    pub sort_history: String,
    pub sort_startup: String,
    pub sort_users: String,
    pub sort_details: String,
    pub sort_services: String,
    pub sort_connections: String,
    pub sort_timeline: String,
    /// Performance > CPU: one graph per logical processor, and kernel times drawn over the graphs.
    /// Task Manager remembers both checkboxes.
    pub cpu_logical: bool,
    pub cpu_kernel: bool,
    /// Record the timeline while Task Manager is open.
    pub timeline: bool,
    /// Days of it to keep, one of [`TIMELINE_DAYS`].
    pub timeline_days: u32,
}

pub const TIMELINE_DAYS: [u32; 3] = [7, 30, 90];

impl Default for Settings {
    fn default() -> Self {
        Self {
            default_tab: "Processes".into(),
            interval_ms: 1000,
            always_on_top: false,
            hide_when_minimized: false,
            minimize_on_use: false,
            theme: Theme::System,
            transparency: false,
            run_as_admin: AdminMode::Off,
            group_by_type: true,
            values_pct: false,
            processes_columns: columns::to_text(crate::processes::PCol::DEFAULT),
            details_columns: columns::to_text(crate::details::Col::DEFAULT),
            users_columns: columns::to_text(crate::users::Col::DEFAULT),
            startup_columns: columns::to_text(crate::startup::Col::DEFAULT),
            history_columns: columns::to_text(crate::history::Col::DEFAULT),
            show_full_account_name: false,
            history_all_processes: false,
            confirm_efficiency_mode: true,
            sort_processes: String::new(),
            sort_history: String::new(),
            sort_startup: String::new(),
            sort_users: String::new(),
            sort_details: String::new(),
            sort_services: String::new(),
            sort_connections: String::new(),
            sort_timeline: String::new(),
            cpu_logical: false,
            cpu_kernel: false,
            timeline: false,
            timeline_days: 30,
        }
    }
}

/// Where a start that hands over to the elevated task leaves its command line (the task can't
/// pass one on): `/startup` from Settings > Apps > Startup, for example.
pub fn handoff_path() -> Option<PathBuf> {
    Some(config_dir()?.join("taskmgr-launch.txt"))
}

/// The folder of everything the app saves, except the timeline.
pub fn config_dir() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME"))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("oxidows"))
}

fn path() -> Option<PathBuf> {
    Some(config_dir()?.join("taskmgr.ini"))
}

impl Settings {
    pub fn parse(text: &str) -> Self {
        let mut s = Self::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let (k, v) = (k.trim(), v.trim());
            match k {
                "default_tab" => s.default_tab = v.to_string(),
                "interval_ms" => s.interval_ms = v.parse().unwrap_or(s.interval_ms),
                "always_on_top" => s.always_on_top = v == "true",
                "hide_when_minimized" => s.hide_when_minimized = v == "true",
                "minimize_on_use" => s.minimize_on_use = v == "true",
                "group_by_type" => s.group_by_type = v != "false",
                "values_pct" => s.values_pct = v == "true",
                "processes_columns" => s.processes_columns = v.to_string(),
                "details_columns" => s.details_columns = v.to_string(),
                "users_columns" => s.users_columns = v.to_string(),
                "startup_columns" => s.startup_columns = v.to_string(),
                "history_columns" => s.history_columns = v.to_string(),
                "show_full_account_name" => s.show_full_account_name = v == "true",
                "history_all_processes" => s.history_all_processes = v == "true",
                "confirm_efficiency_mode" => s.confirm_efficiency_mode = v != "false",
                "sort_processes" => s.sort_processes = v.to_string(),
                "sort_history" => s.sort_history = v.to_string(),
                "sort_startup" => s.sort_startup = v.to_string(),
                "sort_users" => s.sort_users = v.to_string(),
                "sort_details" => s.sort_details = v.to_string(),
                "sort_services" => s.sort_services = v.to_string(),
                "sort_connections" => s.sort_connections = v.to_string(),
                "sort_timeline" => s.sort_timeline = v.to_string(),
                "theme" => s.theme = Theme::parse(v),
                "transparency" => s.transparency = v == "true",
                "cpu_logical" => s.cpu_logical = v == "true",
                "cpu_kernel" => s.cpu_kernel = v == "true",
                "run_as_admin" => s.run_as_admin = AdminMode::parse(v),
                "timeline" => s.timeline = v == "open",
                "timeline_days" => {
                    s.timeline_days = v.parse().ok().filter(|d| TIMELINE_DAYS.contains(d)).unwrap_or(s.timeline_days);
                }
                _ => {}
            }
        }
        s
    }

    pub fn to_text(&self) -> String {
        let theme = self.theme.key();
        let mut t = format!(
            "default_tab={}\ninterval_ms={}\nalways_on_top={}\nhide_when_minimized={}\nminimize_on_use={}\ntheme={theme}\ngroup_by_type={}\nvalues_pct={}\nprocesses_columns={}\ndetails_columns={}\nusers_columns={}\nstartup_columns={}\nhistory_columns={}\nshow_full_account_name={}\nhistory_all_processes={}\nconfirm_efficiency_mode={}\n",
            self.default_tab,
            self.interval_ms,
            self.always_on_top,
            self.hide_when_minimized,
            self.minimize_on_use,
            self.group_by_type,
            self.values_pct,
            self.processes_columns,
            self.details_columns,
            self.users_columns,
            self.startup_columns,
            self.history_columns,
            self.show_full_account_name,
            self.history_all_processes,
            self.confirm_efficiency_mode,
        );
        t.push_str(&format!("cpu_logical={}\ncpu_kernel={}\n", self.cpu_logical, self.cpu_kernel));
        t.push_str(&format!("transparency={}\n", self.transparency));
        t.push_str(&format!("timeline={}\n", if self.timeline { "open" } else { "off" }));
        t.push_str(&format!("timeline_days={}\n", self.timeline_days));
        for (k, v) in [
            ("sort_processes", &self.sort_processes),
            ("sort_history", &self.sort_history),
            ("sort_startup", &self.sort_startup),
            ("sort_users", &self.sort_users),
            ("sort_details", &self.sort_details),
            ("sort_services", &self.sort_services),
            ("sort_connections", &self.sort_connections),
            ("sort_timeline", &self.sort_timeline),
            ("run_as_admin", &self.run_as_admin.key().to_string()),
        ] {
            if !v.is_empty() {
                t.push_str(&format!("{k}={v}\n"));
            }
        }
        t
    }

    pub fn load() -> Self {
        path().and_then(|p| std::fs::read_to_string(p).ok()).map(|t| Self::parse(&t)).unwrap_or_default()
    }

    pub fn save(&self) -> std::io::Result<()> {
        let p = path().ok_or_else(|| std::io::Error::other("no settings folder"))?;
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(p, self.to_text())
    }

    pub fn apply_theme(&self, ctx: &egui::Context) {
        ui_common::theme::apply(ctx, self.theme);
    }

    pub fn apply_on_top(&self, ctx: &egui::Context) {
        let level = if self.always_on_top { egui::WindowLevel::AlwaysOnTop } else { egui::WindowLevel::Normal };
        ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(level));
    }
}

/// A group of settings: its name, and a card with a row for each of them.
struct Rows<'a> {
    ui: &'a mut Ui,
    first: bool,
}

/// The room at the left and right of a row.
const EDGE: f32 = 14.0;

fn group(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Rows<'_>)) {
    let p = Palette::of(ui);
    ui.add_space(6.0);
    ui.label(RichText::new(title).font(theme::semibold(theme::BODY)));
    egui::Frame::new().fill(p.content).stroke(Stroke::new(1.0, p.divider)).corner_radius(8.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 0.0;
        add(&mut Rows { ui, first: true });
    });
    ui.add_space(6.0);
}

impl Rows<'_> {
    /// Anything in a row of its own.
    fn any<R>(&mut self, add: impl FnOnce(&mut Ui) -> R) -> InnerResponse<R> {
        let ui = &mut *self.ui;
        if !std::mem::take(&mut self.first) {
            let line = Palette::of(ui).divider;
            ui.painter().hline(ui.max_rect().x_range(), ui.cursor().top(), Stroke::new(1.0, line));
        }
        egui::Frame::new().inner_margin(egui::Margin::symmetric(EDGE as i8, 6)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
    }

    /// A setting: its name and what there is to know about it at the left, `control` at the right.
    fn row(&mut self, name: &str, hint: &str, control: impl FnOnce(&mut Ui)) -> Response {
        let r = self.any(|ui| {
            let p = Palette::of(ui);
            let height = if hint.is_empty() { 28.0 } else { 36.0 };
            let size = vec2(ui.available_width(), height);
            ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), |ui| {
                control(ui);
                ui.add_space(8.0);
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    // The text of a switch's row is part of a button.
                    ui.style_mut().interaction.selectable_labels = false;
                    ui.add_space(if hint.is_empty() { (height - 18.0) / 2.0 } else { 0.0 });
                    ui.label(name);
                    if !hint.is_empty() {
                        ui.label(RichText::new(hint).small().color(p.text_secondary));
                    }
                });
            });
        });
        r.response
    }

    /// A setting that is on or off. A click anywhere on its row turns it over.
    fn switch(&mut self, on: &mut bool, name: &str, hint: &str, enabled: bool) {
        const SIZE: Vec2 = vec2(40.0, 20.0);
        let mut at = Rect::NOTHING;
        let r = self.row(name, hint, |ui| at = ui.allocate_exact_size(SIZE, Sense::hover()).0);
        let ui = &mut *self.ui;
        let sense = if enabled { Sense::click() } else { Sense::hover() };
        let r = ui.interact(r.rect, ui.id().with(name), sense);
        if r.clicked() {
            *on = !*on;
        }
        r.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, enabled, *on, name));
        let p = Palette::of(ui);
        let t = ui_common::motion::animate_value(ui.ctx(), r.id, if *on { 1.0 } else { 0.0 }, 0.1);
        let fade = if enabled { 1.0 } else { 0.4 };
        let line = if *on { p.accent } else { p.text_secondary };
        let knob = if *on { p.on_accent } else { p.text_secondary };
        let fill = theme::mix(p.content, p.accent, t);
        let painter = ui.painter();
        let stroke = Stroke::new(1.0, line.gamma_multiply(fade));
        painter.rect(at, SIZE.y / 2.0, fill.gamma_multiply(fade), stroke, StrokeKind::Inside);
        let x = egui::lerp(at.left() + 10.0..=at.right() - 10.0, t);
        let radius = if r.hovered() && enabled { 7.0 } else { 6.0 };
        painter.circle_filled(pos2(x, at.center().y), radius, knob.gamma_multiply(fade));
        if r.has_focus() {
            painter.rect_stroke(at.expand(3.0), 13.0, Stroke::new(2.0, p.text), StrokeKind::Outside);
        }
    }
}

/// The page. Returns whether a setting changed.
pub fn show(
    ui: &mut Ui,
    s: &mut Settings,
    tabs: &[&str],
    status: &Status,
    default_app: &mut ui_common::default_app::DefaultApp,
) -> bool {
    let before = s.clone();
    // The scroll bar has its own room at the right.
    ui.set_max_width((ui.available_width() - 6.0).min(760.0));
    group(ui, "General", |rows| {
        rows.row("Default start page", "", |ui| {
            egui::ComboBox::from_id_salt("default_tab").selected_text(s.default_tab.clone()).show_ui(ui, |ui| {
                for t in tabs {
                    ui.selectable_value(&mut s.default_tab, (*t).to_string(), *t);
                }
            });
        });
        rows.row("Real time update speed", "", |ui| {
            const SPEEDS: [(u64, &str); 4] =
                [(500, "High (0.5 s)"), (1000, "Normal (1 s)"), (2000, "Low (2 s)"), (0, "Paused")];
            let now = SPEEDS.iter().find(|x| x.0 == s.interval_ms).map_or("Low (2 s)", |x| x.1);
            egui::ComboBox::from_id_salt("speed").selected_text(now).show_ui(ui, |ui| {
                for (ms, label) in SPEEDS {
                    ui.selectable_value(&mut s.interval_ms, ms, label);
                }
            });
        });
        rows.row("App theme", "", |ui| {
            let now = Theme::ALL.iter().find(|x| x.0 == s.theme).map_or("", |x| x.1);
            egui::ComboBox::from_id_salt("theme").selected_text(now).show_ui(ui, |ui| {
                for (t, label) in Theme::ALL {
                    ui.selectable_value(&mut s.theme, t, label);
                }
            });
        });
        if ui_common::mica::is_supported() {
            rows.switch(&mut s.transparency, "Transparency effects", "Takes effect after restart", true);
        }
    });
    group(ui, "Window", |rows| {
        rows.switch(&mut s.always_on_top, "Always on top", "", true);
        let hint = "Minimize Task Manager after \"Switch to\" brings another app forward";
        rows.switch(&mut s.minimize_on_use, "Minimize on use", hint, true);
        let hint = "The CPU icon in the notification area brings the window back";
        rows.switch(&mut s.hide_when_minimized, "Hide when minimized", hint, cfg!(windows));
    });
    group(ui, "Pages", |rows| {
        rows.switch(&mut s.group_by_type, "Group processes by type", "", true);
        let hint = "Memory, Disk and Network as a share of the machine's total";
        rows.switch(&mut s.values_pct, "Resource values as percentages", hint, true);
        rows.switch(&mut s.confirm_efficiency_mode, "Ask me before applying Efficiency mode", "", true);
        let hint = "The Users page shows DOMAIN\\user instead of the short name";
        rows.switch(&mut s.show_full_account_name, "Show full account name", hint, true);
        let hint = "App history lists classic desktop apps and background processes as well as packaged apps";
        rows.switch(&mut s.history_all_processes, "Show history for all processes", hint, true);
    });
    group(ui, "Timeline", |rows| timeline(rows, s, status));
    group(ui, "System", |rows| {
        if let Some(msg) = admin_mode(rows, s) {
            status.set(msg);
        }
        let set = taskmgr_sys::set_replaces_taskmgr_as_admin;
        let msg = rows.any(|ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            if !cfg!(windows) {
                ui.label("Default app");
            }
            default_app.show(ui, &crate::DEFAULT_APP, crate::taskmgr_handler, set)
        });
        if let Some(msg) = msg.inner {
            status.set(msg);
        }
    });
    ui.add_space(6.0);
    if ui.button("Reset to defaults").clicked() {
        // Like the default app, this one changes Windows (a scheduled task): it stays as it is.
        // So do the timeline's settings: fewer days would delete history.
        *s = Settings {
            run_as_admin: s.run_as_admin,
            timeline: s.timeline,
            timeline_days: s.timeline_days,
            ..Settings::default()
        };
    }
    ui.add_space(6.0);
    *s != before
}

/// The last group of the page: this app and its updates.
pub fn about(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    group(ui, "About", |rows| {
        rows.any(|ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            add(ui);
        });
    });
}

/// Recording the timeline: on or off, how long to keep it, how much room it takes, and deleting it.
fn timeline(rows: &mut Rows<'_>, s: &mut Settings, status: &Status) {
    let hint = "Minute by minute while Task Manager is open, on this PC only. With Hide when minimized on, it goes \
                on in the notification area.";
    rows.switch(&mut s.timeline, "Record which apps use this PC", hint, true);
    if let crate::recorder::State::Failed(e) = crate::recorder::state() {
        rows.any(|ui| ui.colored_label(ui.visuals().error_fg_color, format!("Not recording: {e}")));
    }
    rows.row("Keep history for", "", |ui| {
        let label = |d| format!("{d} days");
        egui::ComboBox::from_id_salt("timeline_days").selected_text(label(s.timeline_days)).show_ui(ui, |ui| {
            for d in TIMELINE_DAYS {
                ui.selectable_value(&mut s.timeline_days, d, label(d));
            }
        });
    });
    let Some(store) = crate::recorder::store() else { return };
    // The folder's size, looked up every few seconds rather than every frame. Not kept while a
    // dialog is open: it may be the one that deletes the history.
    let (id, now) = (egui::Id::new("timeline_size"), rows.ui.input(|i| i.time));
    let kept = rows.ui.data_mut(|d| d.remove_temp::<(f64, u64)>(id)).filter(|(at, _)| now - at < 3.0);
    let (at, size) = kept.unwrap_or_else(|| (now, store.size()));
    if !crate::dialogs::is_open(rows.ui.ctx()) {
        rows.ui.data_mut(|d| d.insert_temp(id, (at, size)));
    }
    if size == 0 {
        return;
    }
    rows.row("Recorded history", &format!("{} used", taskmgr_core::format_bytes(size as f64)), |ui| {
        if ui.button("Delete history").clicked() {
            status.open(crate::Dialog::Confirm {
                text: "Delete everything the timeline has recorded? This cannot be undone.".into(),
                action: crate::ConfirmAction::DeleteTimeline,
            });
        }
        if ui.button("Open folder").clicked()
            && let Err(e) = taskmgr_sys::run_new_task(&format!("\"{}\"", store.dir().display()), false)
        {
            status.set(format!("Could not open the folder: {e}"));
        }
    });
}

/// A change of [`AdminMode`] that is adding or removing the task (it may be waiting on the UAC
/// prompt, so it runs on its own thread): the mode asked for, and the result once it is done.
type AdminChange = Arc<Mutex<(AdminMode, Option<std::io::Result<()>>)>>;

/// The "Run as administrator" choice. Going to or from [`AdminMode::Task`] adds or removes the
/// task first, and the setting only changes when that worked. Returns a status line, if any.
fn admin_mode(rows: &mut Rows<'_>, s: &mut Settings) -> Option<String> {
    let ui = &mut *rows.ui;
    let id = egui::Id::new("admin_mode_change");
    let mut status = None;
    let running = ui.data(|d| d.get_temp::<AdminChange>(id));
    if let Some(change) = &running {
        let done = change.lock().ok().and_then(|mut c| c.1.take().map(|r| (c.0, r)));
        if let Some((mode, r)) = done {
            ui.data_mut(|d| d.remove::<AdminChange>(id));
            match r {
                Ok(()) => {
                    s.run_as_admin = mode;
                    status = Some(format!("Run as administrator: {}", mode.label().to_lowercase()));
                }
                Err(e) => status = Some(format!("Could not change how Task Manager starts: {e}")),
            }
        } else {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(150));
        }
    }
    let busy = ui.data(|d| d.get_temp::<AdminChange>(id)).is_some();
    let hint = if busy { "Waiting for the administrator prompt…" } else { s.run_as_admin.hint() };
    let mut want = s.run_as_admin;
    rows.row("Run as administrator", hint, |ui| {
        ui.add_enabled_ui(cfg!(windows) && !busy, |ui| {
            egui::ComboBox::from_id_salt("run_as_admin").selected_text(want.label()).show_ui(ui, |ui| {
                for m in AdminMode::ALL {
                    ui.selectable_value(&mut want, m, m.label()).on_hover_text(m.hint());
                }
            });
        });
        if busy {
            ui.spinner();
        }
    });
    if want != s.run_as_admin {
        if (want == AdminMode::Task) == (s.run_as_admin == AdminMode::Task) {
            s.run_as_admin = want; // no task to add or remove
        } else {
            let change: AdminChange = Arc::new(Mutex::new((want, None)));
            let c = change.clone();
            let ctx = rows.ui.ctx().clone();
            std::thread::spawn(move || {
                let r = taskmgr_sys::set_admin_task_as_admin(want == AdminMode::Task);
                if let Ok(mut c) = c.lock() {
                    c.1 = Some(r);
                }
                ctx.request_repaint();
            });
            rows.ui.data_mut(|d| d.insert_temp(id, change));
        }
    }
    status
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches_by_mouse_and_keyboard() {
        let ctx = egui::Context::default();
        ui_common::setup(&ctx, Theme::Light);
        let (mut on, mut fixed) = (false, false);
        let mut row = Rect::NOTHING;
        let mut frame = |events: Vec<egui::Event>, on: &mut bool| {
            let screen = Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(600.0, 400.0)));
            let mut out = ctx.run_ui(egui::RawInput { events, screen_rect: screen, ..Default::default() }, |ui| {
                group(ui, "Group", |rows| {
                    let top = rows.ui.cursor().top();
                    rows.switch(on, "On or off", "A hint", true);
                    row = Rect::from_x_y_ranges(rows.ui.max_rect().x_range(), top..=rows.ui.cursor().top());
                    rows.switch(&mut fixed, "Not on this system", "", false);
                });
            });
            out.textures_delta.clear();
            row
        };
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        let key = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        };
        frame(vec![], &mut on);
        let row = frame(vec![], &mut on);
        // Far from the switch itself, and on the row below, which is disabled.
        for (at, expected) in [(row.left_top() + vec2(20.0, 10.0), true), (row.left_bottom() + vec2(20.0, 10.0), true)]
        {
            frame(vec![egui::Event::PointerMoved(at)], &mut on);
            frame(vec![button(at, true)], &mut on);
            frame(vec![button(at, false)], &mut on);
            assert_eq!(on, expected);
        }
        frame(vec![key(egui::Key::Tab)], &mut on);
        frame(vec![key(egui::Key::Space)], &mut on);
        assert!(!on);
        assert!(!fixed);
    }

    #[test]
    fn round_trip() {
        let s = Settings {
            default_tab: "Performance".into(),
            interval_ms: 500,
            always_on_top: true,
            hide_when_minimized: true,
            minimize_on_use: true,
            theme: Theme::Dark,
            transparency: true,
            run_as_admin: AdminMode::Task,
            group_by_type: false,
            values_pct: true,
            processes_columns: "status,cpu,memory".into(),
            details_columns: "name,pid,cmdline".into(),
            users_columns: "user,id,cpu".into(),
            startup_columns: "name,status".into(),
            history_columns: "name,cpu".into(),
            show_full_account_name: true,
            history_all_processes: true,
            confirm_efficiency_mode: false,
            sort_processes: "memory:desc".into(),
            sort_history: "name:asc".into(),
            sort_startup: "impact:desc".into(),
            sort_users: "cpu:desc".into(),
            sort_details: "pid:asc".into(),
            sort_services: "status:desc".into(),
            sort_connections: "port:asc".into(),
            sort_timeline: "disk:desc".into(),
            cpu_logical: true,
            cpu_kernel: true,
            timeline: true,
            timeline_days: 90,
        };
        assert_eq!(Settings::parse(&s.to_text()), s);
        assert_eq!(Settings::parse("junk\ninterval_ms=abc"), Settings::default());
    }
}
