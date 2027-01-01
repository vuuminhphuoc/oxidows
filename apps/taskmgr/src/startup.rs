//! Startup apps tab: Run keys and Startup folders; enable / disable like the built-in tool.

use egui::{RichText, Ui};
use std::collections::{HashMap, HashSet};

use taskmgr_core::{Snapshot, StartupItem, format_bytes, startup_impact};
use ui_common::{SortBy, cmp_text};

use crate::Status;
use crate::columns::{self, Fixed, TableColumn};
use crate::commands::Commands;
use crate::table::{self, Width};

/// The columns, in order; any of them sorts the list.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Col {
    Name,
    Publisher,
    Status,
    StartupType,
    Impact,
    RunningNow,
    DisabledTime,
    Cpu,
    Disk,
    Command,
    Location,
}

impl TableColumn for Col {
    const ALL: &[Self] = &[
        Col::Name,
        Col::Publisher,
        Col::Status,
        Col::StartupType,
        Col::Impact,
        Col::RunningNow,
        Col::DisabledTime,
        Col::Cpu,
        Col::Disk,
        Col::Command,
        Col::Location,
    ];
    const DEFAULT: &[Self] =
        &[Col::Name, Col::Publisher, Col::Status, Col::Impact, Col::Cpu, Col::Disk, Col::Command, Col::Location];
    const FIXED: Fixed<Self> = Fixed::Column(Col::Name);

    fn key(self) -> &'static str {
        match self {
            Col::Name => "name",
            Col::Publisher => "publisher",
            Col::Status => "status",
            Col::StartupType => "startup_type",
            Col::Impact => "impact",
            Col::RunningNow => "running_now",
            Col::DisabledTime => "disabled_time",
            Col::Cpu => "cpu",
            Col::Disk => "disk",
            Col::Command => "command",
            Col::Location => "location",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Col::Name => "Name",
            Col::Publisher => "Publisher",
            Col::Status => "Status",
            Col::StartupType => "Startup type",
            Col::Impact => "Startup impact",
            Col::RunningNow => "Running now",
            Col::DisabledTime => "Disabled time",
            Col::Cpu => "CPU at startup",
            Col::Disk => "Disk I/O at startup",
            Col::Command => "Command",
            Col::Location => "Registered in",
        }
    }

    fn right(self) -> bool {
        matches!(self, Col::Cpu | Col::Disk)
    }
}

impl Col {
    fn width(self) -> Width {
        match self {
            Col::Name => Width::Clip(200.0),
            Col::Publisher => Width::Clip(160.0),
            Col::Status => Width::Exact(80.0),
            Col::StartupType => Width::Exact(90.0),
            Col::Impact => Width::Exact(106.0),
            Col::RunningNow => Width::Exact(98.0),
            Col::DisabledTime => Width::Clip(130.0),
            Col::Cpu => Width::Exact(106.0),
            Col::Disk => Width::Exact(128.0),
            Col::Command => Width::Clip(300.0),
            Col::Location => Width::Fill(160.0),
        }
    }

    /// Text columns sort A to Z first; impact and costs biggest first.
    fn descending_first(self) -> bool {
        matches!(self, Col::Impact | Col::Cpu | Col::Disk | Col::DisabledTime)
    }
}

/// "Startup impact" as shown: disabled apps have none, unmeasured ones say so.
fn impact(it: &StartupItem, cost: Option<(u64, u64)>) -> &'static str {
    match cost {
        _ if !it.enabled => "None",
        Some((cpu, io)) => startup_impact(cpu, io),
        None => "Not measured",
    }
}

fn impact_rank(label: &str) -> i8 {
    match label {
        "High" => 3,
        "Medium" => 2,
        "Low" => 1,
        "None" => 0,
        _ => -1,
    }
}

/// Indices of `items` in the order of `sort`, name breaking ties.
fn sorted(items: &[StartupItem], cost: &[Option<(u64, u64)>], running: &[bool], sort: SortBy<Col>) -> Vec<usize> {
    let mut v: Vec<usize> = (0..items.len()).collect();
    v.sort_by(|&i, &j| {
        let (a, b) = (&items[i], &items[j]);
        let o = match sort.key {
            Col::Name => cmp_text(&a.name, &b.name),
            Col::Publisher => cmp_text(&a.publisher, &b.publisher),
            Col::Status => a.enabled.cmp(&b.enabled),
            Col::StartupType => cmp_text(&a.startup_type, &b.startup_type),
            Col::Impact => impact_rank(impact(a, cost[i])).cmp(&impact_rank(impact(b, cost[j]))),
            Col::RunningNow => running[i].cmp(&running[j]),
            Col::DisabledTime => a.disabled_time.cmp(&b.disabled_time),
            Col::Cpu => cost[i].map(|c| c.0).cmp(&cost[j].map(|c| c.0)),
            Col::Disk => cost[i].map(|c| c.1).cmp(&cost[j].map(|c| c.1)),
            Col::Command => cmp_text(&a.command, &b.command),
            Col::Location => cmp_text(&a.location, &b.location),
        };
        sort.apply(o).then_with(|| cmp_text(&a.name, &b.name))
    });
    v
}

/// Which entry of the list this is: its name, where it is registered and what it starts. Its place
/// in the list changes when the list is read again and an app has come or gone.
type Entry = (String, String, String);

fn entry(it: &StartupItem) -> Entry {
    (it.name.clone(), it.location.clone(), it.command.clone())
}

fn is_entry(it: &StartupItem, (name, location, command): &Entry) -> bool {
    it.name == *name && it.location == *location && it.command == *command
}

pub struct State {
    pub(crate) filter: String,
    items: Option<Vec<StartupItem>>,
    pub sort: SortBy<Col>,
    pub columns: Vec<Col>,
    selected: Option<Entry>,
    bios_ms: Option<u32>,
    status: Status,
    /// CPU time (100 ns) and disk I/O bytes per startup exe (lower-case path), from the first
    /// time a matching process that began soon after boot was seen; read again on Refresh.
    measured: HashMap<String, (u64, u64)>,
}

/// Processes that started within this long after boot count as started by sign-in.
const STARTUP_WINDOW_100NS: u64 = 5 * 60 * 10_000_000;

fn now_filetime() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| (d.as_nanos() / 100) as u64 + 116_444_736_000_000_000)
}

impl State {
    pub fn new(status: Status, columns: Vec<Col>, sort: Option<SortBy<Col>>) -> Self {
        Self {
            filter: String::new(),
            items: None,
            sort: sort.unwrap_or(SortBy::new(Col::Name, false)),
            columns,
            selected: None,
            bios_ms: taskmgr_sys::last_bios_ms(),
            status,
            measured: HashMap::new(),
        }
    }

    pub fn reload(&mut self) {
        self.items = None;
        self.measured.clear();
    }

    fn set_enabled(&mut self, i: usize, on: bool) {
        let Some(it) = self.items.as_ref().and_then(|items| items.get(i)) else { return };
        match taskmgr_sys::set_startup_enabled(it, on) {
            Ok(()) => {
                self.status.set(format!("{} {}", if on { "Enabled" } else { "Disabled" }, it.name));
                self.reload();
            }
            Err(e) if !it.per_user => self.status.set(format!("{}: needs administrator ({e})", it.name)),
            Err(e) => self.status.set(format!("Could not change {}: {e}", it.name)),
        }
    }

    pub fn commands(&mut self, c: &mut Commands<'_>, snap: &Snapshot) {
        if self.measured.is_empty() || self.items.is_none() {
            self.measure(snap);
        }
        let items = self.items.get_or_insert_with(taskmgr_sys::startup_items);
        let at = self.selected.as_ref().and_then(|s| items.iter().position(|it| is_entry(it, s)));
        let sel = at.map(|i| &items[i]);
        let can_enable = sel.is_some_and(|s| !s.enabled);
        let can_disable = sel.is_some_and(|s| s.enabled);

        for (icon, label, can, on) in [
            (ui_common::Icon::CheckMark, "Enable", can_enable, true),
            (ui_common::Icon::Close, "Disable", can_disable, false),
        ] {
            if c.button(icon, label, can, "").clicked()
                && let Some(i) = at
            {
                self.set_enabled(i, on);
            }
        }
    }

    /// Records the startup cost of processes that sign-in started. Windows measures the boot itself;
    /// here the process's own totals stand in, so the earlier this runs after sign-in, the closer.
    fn measure(&mut self, snap: &Snapshot) {
        let boot = now_filetime().saturating_sub(snap.system.uptime.as_nanos() as u64 / 100);
        for p in &snap.processes {
            if p.info.path.is_empty() || p.start_time.saturating_sub(boot) > STARTUP_WINDOW_100NS {
                continue;
            }
            let e = self.measured.entry(p.info.path.to_lowercase()).or_insert((0, 0));
            e.0 = e.0.max(p.cpu_time);
            e.1 = e.1.max(p.io_read_bytes + p.io_write_bytes);
        }
    }

    pub fn show(&mut self, ui: &mut Ui, snap: &Snapshot) -> bool {
        let before = self.columns.clone();
        if self.measured.is_empty() || self.items.is_none() {
            self.measure(snap);
        }
        // Registry reads take well under a millisecond: load on first view, reload on demand.
        let items = self.items.get_or_insert_with(taskmgr_sys::startup_items);
        let cost: Vec<Option<(u64, u64)>> = items
            .iter()
            .map(|it| self.measured.get(&taskmgr_sys::startup_exe(&it.command).to_lowercase()).copied())
            .collect();
        let live: HashSet<String> =
            snap.processes.iter().filter(|p| !p.info.path.is_empty()).map(|p| p.info.path.to_lowercase()).collect();
        let running: Vec<bool> = items
            .iter()
            .map(|it| {
                let exe = taskmgr_sys::startup_exe(&it.command).to_lowercase();
                !exe.is_empty() && live.contains(&exe)
            })
            .collect();
        let view = sorted(items, &cost, &running, self.sort);
        let f = self.filter.trim().to_lowercase();
        let view: Vec<usize> = view
            .into_iter()
            .filter(|&i| {
                let it = &items[i];
                f.is_empty() || it.name.to_lowercase().contains(&f) || it.publisher.to_lowercase().contains(&f)
            })
            .collect();
        let mut toggle = None;
        let mut clicked = None;
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("{} startup apps", items.len())).weak());
            if let Some(ms) = self.bios_ms {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(format!("Last BIOS time: {:.1} seconds", ms as f32 / 1000.0));
                });
            }
        });
        ui.add_space(4.0);
        if items.is_empty() {
            ui.label("No startup apps found.");
        }
        let cursor = self.selected.as_ref().and_then(|s| view.iter().position(|&i| is_entry(&items[i], s)));
        crate::keys::keep_in_view(ui, &mut self.selected, cursor);
        let mut scroll_to = None;
        if let Some(new_k) = crate::keys::list_keys(ui, view.len(), cursor, |k| items[view[k]].name.clone()) {
            self.selected = Some(entry(&items[view[new_k]]));
            scroll_to = Some(new_k);
        }
        let cols = self.columns.clone();
        let widths = table::fill_last(cols.iter().map(|c| c.width()));
        table::show(ui, "startup", &widths, table::HEAD, scroll_to, |t| {
            t.header(table::HEAD, |mut h| {
                for &c in &cols {
                    h.col(|ui| {
                        let (title, right, sorted) = (c.title(), c.right(), self.sort.arrow(c));
                        let resp = table::Head { title, right, sorted, ..Default::default() }.show(ui);
                        if resp.clicked() {
                            clicked = Some(c);
                        }
                        resp.context_menu(|ui| columns::header_menu(ui, &mut self.columns));
                    });
                }
            })
            .body(|body| {
                body.rows(table::ROW, view.len(), |mut row| {
                    let i = view[row.index()];
                    let it = &items[i];
                    row.set_selected(self.selected.as_ref().is_some_and(|s| is_entry(it, s)));
                    for &c in &cols {
                        row.col(|ui| match c {
                            Col::Name => {
                                ui.label(&it.name);
                            }
                            Col::Publisher => {
                                ui.label(&it.publisher);
                            }
                            Col::Status => {
                                ui.label(if it.enabled { "Enabled" } else { "Disabled" });
                            }
                            Col::StartupType => {
                                ui.label(&it.startup_type);
                            }
                            Col::Impact => {
                                ui.label(impact(it, cost[i]))
                                    .on_hover_text("From the app's own CPU and disk use since it started at sign-in");
                            }
                            Col::RunningNow => {
                                ui.label(if running[i] { "Yes" } else { "No" });
                            }
                            Col::DisabledTime => {
                                let dt = it.disabled_time.map_or(String::new(), taskmgr_core::format_filetime);
                                ui.label(dt);
                            }
                            Col::Cpu => {
                                let c = cost[i];
                                table::right(ui, c.map_or(String::new(), |(cpu, _)| format!("{} ms", cpu / 10_000)));
                            }
                            Col::Disk => {
                                let c = cost[i];
                                table::right(ui, c.map_or(String::new(), |(_, io)| format_bytes(io as f64)));
                            }
                            Col::Command => {
                                ui.label(&it.command).on_hover_text(&it.command);
                            }
                            Col::Location => {
                                ui.label(&it.location);
                            }
                        });
                    }
                    let resp = row.response();
                    if table::picked(&resp) {
                        self.selected = Some(entry(it));
                    }
                    table::row_menu(&resp, i, |ui, &i| {
                        let Some(it) = items.get(i) else {
                            return ui.close();
                        };
                        let label = if it.enabled { "Disable" } else { "Enable" };
                        if ui.button(label).clicked() {
                            toggle = Some((i, !it.enabled));
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Open file location").clicked() {
                            let _ = taskmgr_sys::open_file_location(&taskmgr_sys::startup_exe(&it.command));
                            ui.close();
                        }
                        if ui.button("Search online").clicked() {
                            let _ = taskmgr_sys::search_online(&it.name);
                            ui.close();
                        }
                        if ui.button("Properties").clicked() {
                            let _ = taskmgr_sys::file_properties(&taskmgr_sys::startup_exe(&it.command));
                            ui.close();
                        }
                    });
                });
            });
        });
        if let Some(c) = clicked {
            self.sort.click(c, c.descending_first());
        }
        if let Some((i, on)) = toggle {
            self.set_enabled(i, on);
        }
        if !self.columns.contains(&self.sort.key) {
            self.sort = SortBy::new(Col::Name, false);
        }
        self.columns != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str) -> StartupItem {
        StartupItem {
            name: name.into(),
            command: String::new(),
            location: String::new(),
            enabled: true,
            per_user: true,
            publisher: String::new(),
            startup_type: String::new(),
            disabled_time: None,
        }
    }

    #[test]
    fn the_selection_stays_on_its_app_when_the_list_changes() {
        let (ctx, snap) = (crate::keys::test_context(), Snapshot::default());
        let mut page = State::new(Status::default(), vec![Col::Name, Col::Status], None);
        page.selected = Some(entry(&item("second")));
        for (names, kept) in [
            ("first second", true),
            ("second third", true),
            ("before first second third", true),
            ("first third", false),
            ("first second", false),
        ] {
            page.items = Some(names.split(' ').map(item).collect());
            crate::keys::test_frames(&ctx, &[], |ui| {
                page.show(ui, &snap);
            });
            assert_eq!(page.selected, kept.then(|| entry(&item("second"))), "{names:?}");
        }
    }

    #[test]
    fn an_app_searched_away_is_not_selected() {
        let (ctx, snap) = (crate::keys::test_context(), Snapshot::default());
        for (search, kept) in [("", true), ("first", true), ("second", false)] {
            let mut page = State::new(Status::default(), vec![Col::Name, Col::Status], None);
            page.items = Some(vec![item("first"), item("second")]);
            page.selected = Some(entry(&item("first")));
            page.filter = search.into();
            crate::keys::test_frames(&ctx, &[], |ui| {
                page.show(ui, &snap);
            });
            assert_eq!(page.selected.is_some(), kept, "{search:?}");
        }
    }
}
