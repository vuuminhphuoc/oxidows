//! Connections tab (oxidows only): which program holds which port and who it talks to. The tables
//! are read only while this page is open.

use std::collections::{HashMap, HashSet};

use egui::{RichText, Ui};
use taskmgr_core::connections::{Reach, Search};
use taskmgr_core::{Connection, ProcessRow, Snapshot};
use ui_common::{Icon, Palette, SortBy, cmp_text};

use crate::Status;
use crate::commands::Commands;
use crate::icons::Icons;
use crate::processes::{process_menu, request_end};
use crate::table::{self, Width};

/// The columns, in order; any of them sorts the list.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Col {
    Name,
    Pid,
    Protocol,
    Port,
    Local,
    Remote,
    State,
}

impl Col {
    const ALL: [Col; 7] = [Col::Name, Col::Pid, Col::Protocol, Col::Port, Col::Local, Col::Remote, Col::State];

    pub fn key(self) -> &'static str {
        match self {
            Col::Name => "name",
            Col::Pid => "pid",
            Col::Protocol => "protocol",
            Col::Port => "port",
            Col::Local => "local",
            Col::Remote => "remote",
            Col::State => "state",
        }
    }

    pub fn from_key(k: &str) -> Option<Col> {
        Col::ALL.into_iter().find(|c| c.key() == k)
    }

    fn title(self) -> &'static str {
        match self {
            Col::Name => "Name",
            Col::Pid => "PID",
            Col::Protocol => "Protocol",
            Col::Port => "Port",
            Col::Local => "Local address",
            Col::Remote => "Connected to",
            Col::State => "Status",
        }
    }

    fn right(self) -> bool {
        matches!(self, Col::Pid | Col::Port)
    }

    fn cmp(self, a: &Line<'_>, b: &Line<'_>) -> std::cmp::Ordering {
        match self {
            Col::Name => cmp_text(a.name(), b.name()),
            Col::Pid => a.c.pid.cmp(&b.c.pid),
            Col::Protocol => a.c.protocol.cmp(&b.c.protocol),
            Col::Port => a.c.local.port().cmp(&b.c.local.port()),
            Col::Local => a.c.local.ip().cmp(&b.c.local.ip()),
            Col::Remote => a.c.remote.cmp(&b.c.remote),
            Col::State => a.c.state.cmp(&b.c.state),
        }
    }
}

/// A connection with the process that holds it.
struct Line<'a> {
    c: &'a Connection,
    p: Option<&'a ProcessRow>,
}

impl Line<'_> {
    fn name(&self) -> &str {
        self.p.map_or("", |p| p.name.as_str())
    }
}

/// The selection, unless the search or "Show" has taken its line away: End task must not reach a
/// program that isn't in view.
fn still_shown(selected: Option<Connection>, view: &[Line<'_>]) -> Option<Connection> {
    selected.filter(|s| view.iter().any(|l| l.c.same(s)))
}

/// The lines the keys stop at. A program can have several UDP sockets on one port, and their lines
/// are all the same: the keys take them as one, or Down would never get past them.
fn stops(view: &[Line<'_>]) -> Vec<usize> {
    let mut seen = HashSet::new();
    let first = |l: &Line<'_>| seen.insert((l.c.pid, l.c.protocol, l.c.local, l.c.remote));
    view.iter().map(first).enumerate().filter_map(|(i, new)| new.then_some(i)).collect()
}

/// What the page shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    All,
    Open,
    Connected,
}

impl Kind {
    const ALL: [Kind; 3] = [Kind::All, Kind::Open, Kind::Connected];

    fn label(self) -> &'static str {
        match self {
            Kind::All => "Everything",
            Kind::Open => "Open ports",
            Kind::Connected => "Connections",
        }
    }

    fn shows(self, c: &Connection) -> bool {
        match self {
            Kind::All => true,
            Kind::Open => c.is_open_port(),
            Kind::Connected => !c.is_open_port(),
        }
    }
}

pub struct State {
    pub(crate) filter: String,
    pub sort: SortBy<Col>,
    selected: Option<Connection>,
    kind: Kind,
    status: Status,
    icons: Icons,
    pub confirm_efficiency: bool,
}

impl State {
    pub fn new(status: Status, icons: Icons, sort: Option<SortBy<Col>>, confirm_efficiency: bool) -> Self {
        Self {
            filter: String::new(),
            sort: sort.unwrap_or(SortBy::new(Col::Name, false)),
            selected: None,
            kind: Kind::All,
            status,
            icons,
            confirm_efficiency,
        }
    }

    /// "Show connections" of a process, or a search for a port from another page: nothing of it
    /// may be hidden.
    pub fn show_all_kinds(&mut self) {
        self.kind = Kind::All;
        self.selected = None;
    }

    /// The process behind the selected line, while the line is still there.
    fn selected_process<'a>(&self, snap: &'a Snapshot) -> Option<&'a ProcessRow> {
        let sel = self.selected.as_ref()?;
        snap.connections.as_ref()?.iter().find(|c| c.same(sel))?;
        snap.processes.iter().find(|p| p.pid == sel.pid && p.pid != 0)
    }

    fn end_selected(&self, snap: &Snapshot) {
        if let Some(p) = self.selected_process(snap) {
            request_end(&self.status, &snap.processes, p.pid, &p.name);
        }
    }

    pub fn commands(&mut self, c: &mut Commands<'_>, snap: &Snapshot) {
        let can_end = self.selected_process(snap).is_some();
        if c.button(Icon::Close, "End task", can_end, "").clicked() {
            self.end_selected(snap);
        }
        c.menu(Icon::Filter, "Show", |ui| {
            for k in Kind::ALL {
                if ui_common::MenuItem::new(k.label()).selected(self.kind == k).ui(ui).clicked() {
                    self.kind = k;
                    ui.close();
                }
            }
        });
    }

    pub fn show(&mut self, ui: &mut Ui, snap: &Snapshot) {
        let Some(all) = snap.connections.as_ref() else {
            ui.label("Reading connections...");
            return;
        };
        let by_pid: HashMap<u32, &ProcessRow> = snap.processes.iter().map(|p| (p.pid, p)).collect();
        let search = Search::parse(&self.filter);
        let mut view: Vec<Line<'_>> = all
            .iter()
            .filter(|c| self.kind.shows(c))
            // PID 0 is not a program here: the one that held the port has gone.
            .map(|c| Line { c, p: by_pid.get(&c.pid).copied().filter(|p| p.pid != 0) })
            .filter(|l| search.finds(l.c, l.name()))
            .collect();
        let sort = self.sort;
        view.sort_by(|a, b| {
            sort.apply(sort.key.cmp(a, b))
                .then_with(|| cmp_text(a.name(), b.name()))
                .then(a.c.pid.cmp(&b.c.pid))
                .then(a.c.state.cmp(&b.c.state))
                .then(a.c.local.port().cmp(&b.c.local.port()))
        });

        self.selected = still_shown(self.selected, &view);
        if self.selected.is_some() && crate::keys::delete_pressed(ui) {
            self.end_selected(snap);
        }

        let open = view.iter().filter(|l| l.c.is_open_port()).count();
        let count = |n: usize, one: &str| format!("{n} {one}{}", if n == 1 { "" } else { "s" });
        let text = format!("{}, {}", count(open, "open port"), count(view.len() - open, "connection"));
        ui.label(RichText::new(text).weak());
        ui.add_space(4.0);
        if view.is_empty() {
            let text = match (&search, self.kind) {
                (Search::Port(p), Kind::All) => format!("No program is using port {p}."),
                (_, Kind::All) => "Nothing matches.".to_string(),
                (_, k) => format!("Nothing matches while only \"{}\" is shown.", k.label()),
            };
            ui.label(text);
            return;
        }

        let stops = stops(&view);
        let cursor = self.selected.as_ref().and_then(|s| stops.iter().position(|&i| view[i].c.same(s)));
        let mut scroll_to = None;
        if let Some(k) = crate::keys::list_keys(ui, stops.len(), cursor, |k| view[stops[k]].name().to_string()) {
            let i = stops[k];
            self.selected = Some(*view[i].c);
            scroll_to = Some(i);
        }
        let widths = [
            Width::Clip(190.0),
            Width::Exact(56.0),
            Width::Exact(68.0),
            Width::Exact(56.0),
            Width::Clip(150.0),
            Width::Fill(180.0),
            Width::Exact(90.0),
        ];
        let mut clicked = None;
        table::show(ui, "connections", &widths, table::HEAD, scroll_to, |t| {
            t.header(table::HEAD, |mut h| {
                for c in Col::ALL {
                    h.col(|ui| {
                        let (title, right, sorted) = (c.title(), c.right(), self.sort.arrow(c));
                        if (table::Head { title, right, sorted, ..Default::default() }).show(ui).clicked() {
                            clicked = Some(c);
                        }
                    });
                }
            })
            .body(|body| {
                body.rows(table::ROW, view.len(), |mut row| {
                    let l = &view[row.index()];
                    row.set_selected(self.selected.as_ref().is_some_and(|s| l.c.same(s)));
                    for c in Col::ALL {
                        row.col(|ui| self.cell(ui, c, l));
                    }
                    let resp = row.response();
                    if table::picked(&resp) {
                        self.selected = Some(*l.c);
                    }
                    self.menu(&resp, l, snap);
                });
            });
        });
        if let Some(c) = clicked {
            self.sort.click(c, false);
        }
    }

    fn cell(&self, ui: &mut Ui, col: Col, l: &Line<'_>) {
        let color = Palette::of(ui).dim;
        let dim = |text: &str| RichText::new(text).color(color);
        match col {
            Col::Name => match l.p {
                Some(p) => {
                    table::tight(ui);
                    self.icons.show(ui, p);
                    ui.label(&p.name);
                }
                None => {
                    let text = dim("(program closed)");
                    ui.label(text).on_hover_text("Windows keeps a port for a short while after its program closed it");
                }
            },
            Col::Pid => {
                table::right(ui, if l.c.pid == 0 { String::new() } else { l.c.pid.to_string() });
            }
            Col::Protocol => {
                ui.label(l.c.protocol.label());
            }
            Col::Port => {
                table::right(ui, l.c.local.port().to_string());
            }
            Col::Local => {
                let r = ui.label(l.c.local.ip().to_string());
                if l.c.is_open_port() {
                    r.on_hover_text(match l.c.reach() {
                        Reach::ThisPc => "Only programs on this PC can reach it",
                        Reach::OneAddress => "Can be reached on this address, if the firewall allows it",
                        Reach::AnyAddress => "Can be reached on every network this PC is on, if the firewall allows it",
                    });
                }
            }
            Col::Remote => {
                if let Some(r) = l.c.remote {
                    ui.label(r.to_string());
                }
            }
            Col::State => match l.c.state {
                Some(s) => {
                    ui.label(s.label()).on_hover_text(s.netstat());
                }
                None => {
                    ui.label(dim("Open")).on_hover_text("UDP has no connections: the port is open for messages");
                }
            },
        }
    }

    fn menu(&self, row: &egui::Response, l: &Line<'_>, snap: &Snapshot) {
        // The start time tells a process from a later one with the same PID.
        let key = (*l.c, l.p.map(|p| (p.pid, p.start_time)));
        table::row_menu(row, key, |ui, (c, process)| {
            if ui.button("Copy address").clicked() {
                ui.ctx().copy_text(c.remote.unwrap_or(c.local).to_string());
                ui.close();
            }
            let Some((pid, start)) = process else { return };
            match snap.processes.iter().find(|p| (p.pid, p.start_time) == (*pid, *start)) {
                Some(p) => {
                    ui.separator();
                    process_menu(ui, &self.status, &snap.processes, p, false, self.confirm_efficiency);
                }
                None => ui.close(),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use taskmgr_core::connections::{Protocol, TcpState};

    use super::*;

    fn listening(pid: u32, port: u16) -> Connection {
        let local = ([127, 0, 0, 1], port).into();
        Connection { pid, protocol: Protocol::Tcp, local, remote: None, state: Some(TcpState::Listen) }
    }

    /// Selecting one program and then searching for the port of another.
    #[test]
    fn a_line_out_of_view_is_not_selected() {
        let all = [listening(10, 8080), listening(20, 3000)];
        let view = |search: &str, kind: Kind| -> Vec<Line<'_>> {
            let search = Search::parse(search);
            let lines = all.iter().filter(|c| kind.shows(c)).map(|c| Line { c, p: None });
            lines.filter(|l| search.finds(l.c, l.name())).collect()
        };
        let selected = Some(all[0]);
        assert_eq!(still_shown(selected, &view("", Kind::All)), selected);
        assert_eq!(still_shown(selected, &view("8080", Kind::Open)), selected);
        assert_eq!(still_shown(selected, &view(":3000", Kind::All)), None);
        assert_eq!(still_shown(selected, &view("", Kind::Connected)), None);
        assert_eq!(still_shown(None, &view("", Kind::All)), None);
    }

    #[test]
    fn the_keys_take_equal_lines_as_one() {
        let all = [listening(10, 5353), listening(10, 5353), listening(10, 5354), listening(10, 5353)];
        let view: Vec<Line<'_>> = all.iter().map(|c| Line { c, p: None }).collect();
        assert_eq!(stops(&view), [0, 2]);
        assert!(stops(&[]).is_empty());
    }

    #[test]
    fn columns_keep_their_keys() {
        for c in Col::ALL {
            assert_eq!(Col::from_key(c.key()), Some(c));
        }
    }
}
