#![forbid(unsafe_code)]
// Release builds on Windows run without a console window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod details;
mod fps;
mod graph;
mod history;
mod icons;
mod keys;
mod performance;
mod processes;
mod recorder;
mod services;
mod settings;
mod startup;
mod table;
mod timeline;
mod users;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use taskmgr_core::{Extras, Sampler, Snapshot};
use ui_common::SortBy;

/// The sort of every table, in tab order.
type Sorts = (
    SortBy<taskmgr_core::SortKey>,
    SortBy<history::Sort>,
    SortBy<startup::Col>,
    SortBy<users::Col>,
    SortBy<details::Col>,
    SortBy<services::Col>,
    SortBy<timeline::Col>,
);

/// Shared with the sampler thread. 0 = paused.
static INTERVAL_MS: AtomicU64 = AtomicU64::new(1000);
/// The sampler reads services / sessions only while their tab is open.
static WANT_SERVICES: AtomicBool = AtomicBool::new(false);
static WANT_SESSIONS: AtomicBool = AtomicBool::new(false);
/// Started by the run-as-administrator task: the window must take the foreground itself.
static FOCUS_ON_START: AtomicBool = AtomicBool::new(false);
/// The command line of the start that handed over to the task (it can't pass one on).
static HANDED_ARGS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();

/// This start's command line, after the program name: the one handed over, if any.
fn launch_args() -> Vec<String> {
    HANDED_ARGS.get().cloned().unwrap_or_else(|| std::env::args().skip(1).collect())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tab {
    Processes,
    Performance,
    AppHistory,
    Timeline,
    Startup,
    Users,
    Details,
    Services,
    Settings,
}

impl Tab {
    const ALL: [Tab; 9] = [
        Tab::Processes,
        Tab::Performance,
        Tab::AppHistory,
        Tab::Timeline,
        Tab::Startup,
        Tab::Users,
        Tab::Details,
        Tab::Services,
        Tab::Settings,
    ];

    fn label(self) -> &'static str {
        match self {
            Tab::Processes => "Processes",
            Tab::Performance => "Performance",
            Tab::AppHistory => "App history",
            Tab::Timeline => "Timeline",
            Tab::Startup => "Startup apps",
            Tab::Users => "Users",
            Tab::Details => "Details",
            Tab::Services => "Services",
            Tab::Settings => "Settings",
        }
    }

    fn icon(self) -> ui_common::Icon {
        use ui_common::Icon;
        match self {
            Tab::Processes => Icon::Processes,
            Tab::Performance => Icon::Performance,
            Tab::AppHistory => Icon::AppHistory,
            Tab::Timeline => Icon::Timeline,
            Tab::Startup => Icon::Startup,
            Tab::Users => Icon::Users,
            Tab::Details => Icon::Details,
            Tab::Services => Icon::Services,
            Tab::Settings => Icon::Settings,
        }
    }

    fn find(v: &str) -> Option<Tab> {
        let v = v.to_lowercase();
        Tab::ALL.into_iter().find(|t| !v.is_empty() && t.label().to_lowercase().starts_with(&v))
    }

    /// `OXI_TASKMGR_TAB` wins over the saved default start page.
    fn initial(default_tab: &str) -> Tab {
        std::env::var("OXI_TASKMGR_TAB")
            .ok()
            .and_then(|v| Tab::find(&v))
            .or_else(|| tab_from_args(launch_args()))
            .or_else(|| Tab::find(default_tab))
            .unwrap_or(Tab::Processes)
    }
}

/// The page Windows asks for. Started in place of taskmgr.exe (IFEO), we get its command line:
/// `oxi-taskmgr.exe C:\Windows\system32\taskmgr.exe /0 /startup` from Settings > Apps >
/// Startup, for example.
fn tab_from_args(args: impl IntoIterator<Item = String>) -> Option<Tab> {
    args.into_iter().find_map(|a| match a.to_ascii_lowercase().as_str() {
        "/startup" | "-startup" => Some(Tab::Startup),
        _ => None,
    })
}

/// Default-app section texts (Settings > Default app).
pub const DEFAULT_APP: ui_common::default_app::Texts = ui_common::default_app::Texts {
    what: "Ctrl+Shift+Esc",
    builtin: "Windows Task Manager",
    covers: "Covers Ctrl+Shift+Esc, Ctrl+Alt+Del > Task Manager, the taskbar's right-click menu, and every \
             program that starts taskmgr.exe.",
    needs_admin: true,
    exe: "oxi-taskmgr.exe",
    now_default: "Ctrl+Shift+Esc now opens oxidows",
    now_builtin: "Ctrl+Shift+Esc opens Windows Task Manager again",
    failed: "Could not change the default Task Manager",
};

pub fn taskmgr_handler() -> ui_common::default_app::Handler {
    use ui_common::default_app::Handler;
    match taskmgr_sys::taskmgr_handler() {
        taskmgr_sys::TaskmgrHandler::BuiltIn => Handler::BuiltIn,
        taskmgr_sys::TaskmgrHandler::ThisExe => Handler::ThisApp,
        taskmgr_sys::TaskmgrHandler::OtherCopy(p) => Handler::OtherCopy(p),
        taskmgr_sys::TaskmgrHandler::OtherTool(p) => Handler::Other(p),
    }
}

/// A modal-ish window opened from a menu.
pub enum Dialog {
    RunTask {
        command: String,
        admin: bool,
    },
    Affinity {
        pid: u32,
        name: String,
        mask: u64,
        system: u64,
    },
    Confirm {
        text: String,
        action: ConfirmAction,
    },
    /// Result of "Analyze wait chain"; `names` labels the blocking processes.
    WaitChain {
        pid: u32,
        name: String,
        chains: Vec<taskmgr_core::WaitChain>,
        names: Vec<(u32, String)>,
    },
}

/// Actions that lose someone's work, so they ask first.
pub enum ConfirmAction {
    SignOff { session: u32, user: String },
    Disconnect { session: u32, user: String },
    EndTree { pid: u32, name: String },
    CriticalEndTask { pid: u32, name: String },
    EfficiencyMode { pid: u32, name: String },
    DeleteTimeline,
}

/// Shared by every tab and by background actions: the status line, an open dialog, and a
/// request to jump to a process on the Details tab.
#[derive(Clone, Default)]
pub struct Status {
    msg: Arc<Mutex<Option<(String, Instant)>>>,
    dialog: Arc<Mutex<Option<Dialog>>>,
    goto_details: Arc<Mutex<Option<u32>>>,
    goto_services: Arc<Mutex<Option<u32>>>,
    /// "Switch to" brought another window forward ("Minimize on use" acts on it).
    used: Arc<AtomicBool>,
}

impl Status {
    pub fn set(&self, msg: impl Into<String>) {
        if let Ok(mut m) = self.msg.lock() {
            *m = Some((msg.into(), Instant::now()));
        }
    }
    fn get(&self) -> Option<String> {
        let mut m = self.msg.lock().ok()?;
        if let Some((_, at)) = m.as_ref()
            && at.elapsed() >= Duration::from_secs(8)
        {
            *m = None;
            return None;
        }
        m.as_ref().map(|(s, _)| s.clone())
    }
    pub fn clear(&self) {
        if let Ok(mut m) = self.msg.lock() {
            *m = None;
        }
    }
    pub fn open(&self, d: Dialog) {
        if let Ok(mut m) = self.dialog.lock() {
            *m = Some(d);
        }
    }
    pub fn used(&self) {
        self.used.store(true, Ordering::Relaxed);
    }
    pub fn goto_services(&self, pid: u32) {
        if let Ok(mut m) = self.goto_services.lock() {
            *m = Some(pid);
        }
    }
    pub fn goto_details(&self, pid: u32) {
        if let Ok(mut m) = self.goto_details.lock() {
            *m = Some(pid);
        }
    }
}

struct App {
    rx: Receiver<Result<Arc<Snapshot>, String>>,
    snapshot: Arc<Snapshot>,
    error: Option<String>,
    search: String,
    tab: Tab,
    status: Status,
    elevated: bool,
    processes: processes::State,
    performance: performance::State,
    history: history::State,
    timeline: timeline::State,
    details: details::State,
    services: services::State,
    startup: startup::State,
    users: users::State,
    /// Program icons, shared by Processes, Details and Users.
    icons: icons::Icons,
    settings: settings::Settings,
    /// The About section at the bottom of Settings, with "Check for updates".
    updater: ui_common::Updater,
    /// Whether Ctrl+Shift+Esc opens this exe; None where that cannot be changed.
    default_app: ui_common::default_app::DefaultApp,
    hwnd: isize,
    tray: bool,
    /// Navigation pane expanded (icons and labels) or collapsed to icons.
    nav_open: bool,
    started: Instant,
    first_data_logged: bool,
    /// OXI_TASKMGR_TIMING: frames drawn since `frames_since`.
    frames: u32,
    frame_cpu: f32,
    frames_since: Instant,
}

/// Collects on its own thread so a slow OS call never blocks a frame. The UI only repaints when
/// a new snapshot arrives (or on input), which keeps idle CPU near zero.
fn spawn_sampler(ctx: egui::Context, tx: Sender<Result<Arc<Snapshot>, String>>) {
    thread::Builder::new()
        .name("sampler".into())
        .spawn(move || {
            let mut collector = match taskmgr_sys::Collector::new() {
                Ok(c) => c,
                Err(e) => {
                    let _ = tx.send(Err(e.to_string()));
                    return;
                }
            };
            let mut sampler = Sampler::new();
            let mut fps = taskmgr_core::FpsTracker::default();
            let mut first = true;
            let timing = std::env::var_os("OXI_TASKMGR_TIMING").is_some();
            let (mut n, mut spent, mut since) = (0u32, Duration::ZERO, Instant::now());
            loop {
                let ms = INTERVAL_MS.load(Ordering::Relaxed);
                if ms == 0 && !first {
                    recorder::paused();
                    thread::sleep(Duration::from_millis(200));
                    continue;
                }
                let extras = Extras {
                    services: WANT_SERVICES.load(Ordering::Relaxed),
                    sessions: WANT_SESSIONS.load(Ordering::Relaxed),
                };
                let t0 = Instant::now();
                let msg = collector
                    .collect(extras)
                    .map(|(raw, extra)| {
                        let mut snap = sampler.update(raw);
                        snap.services = extra.services.map(Arc::new);
                        snap.sessions = extra.sessions.map(Arc::new);
                        if fps::WANT.load(Ordering::Relaxed) {
                            let status = taskmgr_sys::fps::start();
                            snap.fps = Arc::new(fps.update(status, &taskmgr_sys::fps::read(), &snap.processes));
                        }
                        Arc::new(snap)
                    })
                    .map_err(|e| e.to_string());
                if timing {
                    n += 1;
                    spent += t0.elapsed();
                    if since.elapsed() >= Duration::from_secs(5) {
                        eprintln!("sampler: {n} samples, {:.1} ms each", spent.as_secs_f64() * 1000.0 / f64::from(n));
                        if let Ok(s) = &msg {
                            let busy: Vec<String> = s
                                .processes
                                .iter()
                                .filter(|p| p.net_bps > 0.0)
                                .take(5)
                                .map(|p| format!("{} {:.0} B/s", p.name, p.net_bps))
                                .collect();
                            let suspended = s.processes.iter().filter(|p| p.suspended).count();
                            let gpus: Vec<String> = s
                                .system
                                .gpus
                                .iter()
                                .map(|g| {
                                    format!(
                                        "{} {:.0}% driver {} {} dx {} at {}",
                                        g.name, g.util, g.driver_version, g.driver_date, g.directx, g.location
                                    )
                                })
                                .collect();
                            eprintln!("gpus: [{}]", gpus.join(", "));
                            let drawing: Vec<String> = s
                                .fps
                                .apps
                                .iter()
                                .take(5)
                                .map(|a| format!("{} {:.0} fps ({})", a.name, a.stats.fps, a.api.label()))
                                .collect();
                            eprintln!("fps: {:?}, apps: [{}]", s.fps.status, drawing.join(", "));
                            if let Some(a) = s.system.adapters.first() {
                                eprintln!("adapter {}: {:?}", a.name, taskmgr_sys::adapter_info(&a.name));
                            }
                            eprintln!(
                                "per-process network: {}, active: [{}]; suspended processes: {suspended}",
                                s.system.per_process_net,
                                busy.join(", ")
                            );
                        }
                        (n, spent, since) = (0, Duration::ZERO, Instant::now());
                    }
                }
                if let Ok(s) = &msg {
                    // The first sample has no rates yet.
                    if !first {
                        recorder::sample(s);
                    }
                    let sys = &s.system;
                    let mem = if sys.mem_total == 0 { 0.0 } else { sys.mem_used as f64 * 100.0 / sys.mem_total as f64 };
                    taskmgr_sys::tray::update(
                        sys.cpu_pct,
                        &format!("Task Manager (oxidows)\nCPU: {:.0}%  Memory: {mem:.0}%", sys.cpu_pct),
                    );
                }
                if tx.send(msg).is_err() {
                    return; // window closed
                }
                // A zero-delay request makes egui paint two frames; a tiny delay paints one, which
                // halves idle CPU where rendering is expensive (software rendering in VMs and RDP).
                ctx.request_repaint_after(Duration::from_millis(1));
                if first {
                    // A second sample right away gives real CPU % on screen within ~250 ms.
                    first = false;
                    thread::sleep(Duration::from_millis(250));
                } else {
                    thread::sleep(Duration::from_millis(ms.max(250)));
                }
            }
        })
        .expect("spawn sampler thread");
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        if std::env::var_os("OXI_TASKMGR_TIMING").is_some() {
            match &cc.wgpu_render_state {
                Some(rs) => {
                    let i = rs.adapter.get_info();
                    eprintln!("renderer: wgpu {:?} {} ({:?}, driver {})", i.backend, i.name, i.device_type, i.driver);
                    for a in &rs.available_adapters {
                        let i = a.get_info();
                        eprintln!("  available: {:?} {} ({:?})", i.backend, i.name, i.device_type);
                    }
                }
                None => eprintln!("renderer: glow"),
            }
        }
        let settings = settings::Settings::load();
        let transparent = settings.transparency && ui_common::mica::is_supported();
        ui_common::setup_with_transparency(&cc.egui_ctx, settings.theme, transparent);
        if settings.always_on_top {
            settings.apply_on_top(&cc.egui_ctx);
        }
        let interval = std::env::var("OXI_TASKMGR_INTERVAL_MS").ok().and_then(|v| v.parse().ok());
        INTERVAL_MS.store(interval.unwrap_or(settings.interval_ms), Ordering::Relaxed);
        recorder::configure(settings.timeline, settings.timeline_days);
        let tab = Tab::initial(&settings.default_tab);
        WANT_SERVICES.store(tab == Tab::Services, Ordering::Relaxed);
        WANT_SESSIONS.store(tab == Tab::Users, Ordering::Relaxed);
        let (tx, rx) = channel();
        spawn_sampler(cc.egui_ctx.clone(), tx);
        let status = Status::default();
        let icons = icons::Icons::new(&cc.egui_ctx);
        Self {
            rx,
            snapshot: Arc::default(),
            error: None,
            search: String::new(),
            tab,
            elevated: taskmgr_sys::is_elevated(),
            processes: processes::State::new(
                status.clone(),
                icons.clone(),
                settings.group_by_type,
                settings.values_pct,
                processes::parse_columns(&settings.processes_columns),
                SortBy::parse(&settings.sort_processes, taskmgr_core::SortKey::from_key),
                settings.confirm_efficiency_mode,
            ),
            performance: performance::State::with_cpu_view(settings.cpu_logical, settings.cpu_kernel),
            history: history::State::new(
                cc.egui_ctx.clone(),
                history::parse_columns(&settings.history_columns),
                SortBy::parse(&settings.sort_history, history::Col::from_key),
                settings.history_all_processes,
            ),
            timeline: timeline::State::new(
                status.clone(),
                icons.clone(),
                SortBy::parse(&settings.sort_timeline, timeline::Col::from_key),
            ),
            details: details::State::new(
                status.clone(),
                icons.clone(),
                details::parse_columns(&settings.details_columns),
                SortBy::parse(&settings.sort_details, details::Col::from_key),
                settings.confirm_efficiency_mode,
            ),
            services: services::State::new(
                status.clone(),
                cc.egui_ctx.clone(),
                SortBy::parse(&settings.sort_services, services::Col::from_key),
            ),
            startup: startup::State::new(
                status.clone(),
                startup::parse_columns(&settings.startup_columns),
                SortBy::parse(&settings.sort_startup, startup::Col::from_key),
            ),
            users: users::State::new(
                status.clone(),
                icons.clone(),
                users::parse_columns(&settings.users_columns),
                SortBy::parse(&settings.sort_users, users::Col::from_key),
                settings.show_full_account_name,
            ),
            icons,
            settings,
            updater: ui_common::Updater::new(ui_common::AppInfo {
                name: "Task Manager",
                asset: "oxi-taskmgr.exe",
                version: env!("CARGO_PKG_VERSION"),
            }),
            default_app: ui_common::default_app::DefaultApp::new(cfg!(windows).then(taskmgr_handler)),
            hwnd: 0,
            tray: false,
            nav_open: true,
            status,
            started: Instant::now(),
            first_data_logged: false,
            frames: 0,
            frame_cpu: 0.0,
            frames_since: Instant::now(),
        }
    }

    /// Every table's sort, to notice a header click (each one is saved, as Task Manager does).
    fn sorts(&self) -> Sorts {
        (
            self.processes.sort,
            self.history.sort,
            self.startup.sort,
            self.users.sort,
            self.details.sort,
            self.services.sort,
            self.timeline.sort,
        )
    }

    fn save_settings(&self) {
        if let Err(e) = self.settings.save() {
            self.status.set(format!("Could not save settings: {e}"));
        }
    }

    fn drain(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Ok(s) => {
                    self.snapshot = s;
                    self.error = None;
                    if !self.first_data_logged && !self.snapshot.processes.is_empty() {
                        self.first_data_logged = true;
                        if std::env::var_os("OXI_TASKMGR_TIMING").is_some() {
                            eprintln!("first process list after {} ms", self.started.elapsed().as_millis());
                        }
                    }
                }
                Err(e) => self.error = Some(e),
            }
        }
    }
}

impl App {
    fn dialogs(&mut self, ctx: &egui::Context) {
        let Ok(mut slot) = self.status.dialog.lock() else {
            return;
        };
        let mut close = false;
        match slot.as_mut() {
            None => {}
            Some(Dialog::RunTask { command, admin }) => {
                egui::Window::new("Create new task").collapsible(false).resizable(false).show(ctx, |ui| {
                    ui.label("Type the name of a program, folder, document or Internet resource.");
                    let r = ui.add(egui::TextEdit::singleline(command).desired_width(360.0).hint_text("e.g. notepad"));
                    r.request_focus();
                    ui.checkbox(admin, "Create this task with administrative privileges");
                    ui.horizontal(|ui| {
                        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if (ui.button("OK").clicked() || enter) && !command.trim().is_empty() {
                            match taskmgr_sys::run_new_task(command, *admin) {
                                Ok(()) => self.status.set(format!("Started {command}")),
                                Err(e) => self.status.set(format!("Could not start {command}: {e}")),
                            }
                            close = true;
                        }
                        if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            close = true;
                        }
                    });
                });
            }
            Some(Dialog::Affinity { pid, name, mask, system }) => {
                egui::Window::new("Processor affinity").collapsible(false).resizable(false).show(ctx, |ui| {
                    ui.label(format!("Which processors are allowed to run {name} ({pid})?"));
                    let cpus: Vec<u32> = (0..64).filter(|i| *system & (1u64 << i) != 0).collect();
                    let mut all = *mask & *system == *system;
                    if ui.checkbox(&mut all, "<All Processors>").changed() {
                        *mask = if all { *system } else { 0 };
                    }
                    egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                        egui::Grid::new("cpus").show(ui, |ui| {
                            for (n, i) in cpus.iter().enumerate() {
                                let mut on = *mask & (1u64 << i) != 0;
                                if ui.checkbox(&mut on, format!("CPU {i}")).changed() {
                                    *mask ^= 1u64 << i;
                                }
                                if n % 4 == 3 {
                                    ui.end_row();
                                }
                            }
                        });
                    });
                    ui.horizontal(|ui| {
                        if ui.add_enabled(*mask != 0, egui::Button::new("OK")).clicked() {
                            match taskmgr_sys::set_affinity(*pid, *mask) {
                                Ok(()) => self.status.set(format!("Affinity of {name} set")),
                                Err(e) => self.status.set(format!("Could not set affinity of {name}: {e}")),
                            }
                            close = true;
                        }
                        if ui.button("Cancel").clicked() {
                            close = true;
                        }
                    });
                });
            }
            Some(Dialog::Confirm { text, action }) => {
                egui::Window::new("Task Manager").collapsible(false).resizable(false).show(ctx, |ui| {
                    ui.label(text.as_str());
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let confirm_label = match action {
                            ConfirmAction::SignOff { .. } => "Yes",
                            ConfirmAction::Disconnect { .. } => "Yes",
                            ConfirmAction::EndTree { .. } => "End process tree",
                            ConfirmAction::CriticalEndTask { .. } => "Shut down",
                            ConfirmAction::EfficiencyMode { .. } => "Turn on Efficiency mode",
                            ConfirmAction::DeleteTimeline => "Delete",
                        };
                        let cancel_label = match action {
                            ConfirmAction::SignOff { .. } | ConfirmAction::Disconnect { .. } => "No",
                            _ => "Cancel",
                        };
                        if ui.button(confirm_label).clicked() {
                            let msg = match action {
                                ConfirmAction::SignOff { session, user } => match taskmgr_sys::logoff_session(*session)
                                {
                                    Ok(()) => format!("Signing out {user}"),
                                    Err(e) => format!("Could not sign out {user}: {e}"),
                                },
                                ConfirmAction::Disconnect { session, user } => {
                                    match taskmgr_sys::disconnect_session(*session) {
                                        Ok(()) => format!("Disconnected {user}"),
                                        Err(e) => format!("Could not disconnect {user}: {e}"),
                                    }
                                }
                                ConfirmAction::EndTree { pid, name } => {
                                    processes::end_tree(&self.status, &self.snapshot.processes, *pid, name);
                                    String::new()
                                }
                                ConfirmAction::CriticalEndTask { pid, name } => {
                                    processes::end_task(&self.status, &self.snapshot.processes, *pid, name);
                                    String::new()
                                }
                                ConfirmAction::EfficiencyMode { pid, name } => {
                                    match taskmgr_sys::set_efficiency_mode(*pid, true) {
                                        Ok(()) => format!("Efficiency mode on for {name}"),
                                        Err(e) => format!("Could not change efficiency mode of {name}: {e}"),
                                    }
                                }
                                ConfirmAction::DeleteTimeline => match recorder::delete_history() {
                                    Ok(()) => "Timeline history deleted".to_string(),
                                    Err(e) => format!("Could not delete the timeline history: {e}"),
                                },
                            };
                            if !msg.is_empty() {
                                self.status.set(msg);
                            }
                            close = true;
                        }
                        if ui.button(cancel_label).clicked() {
                            close = true;
                        }
                    });
                });
            }
            Some(Dialog::WaitChain { pid, name, chains, names }) => {
                egui::Window::new("Analyze wait chain").collapsible(false).resizable(true).show(ctx, |ui| {
                    if chains.is_empty() {
                        ui.label(format!(
                            "{name} ({pid}) is running normally: none of its threads are waiting on another process."
                        ));
                    } else {
                        ui.label(format!("{name} ({pid}) has {} blocked thread(s).", chains.len()));
                        egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                            for c in chains.iter() {
                                let cycle = if c.cycle { "  (deadlock)" } else { "" };
                                ui.label(format!("Thread {}: waits on {}{cycle}", c.thread, c.steps.join(" -> ")));
                            }
                        });
                        if !names.is_empty() {
                            ui.separator();
                            ui.label("Ending one of these processes may let it continue:");
                            for (p, n) in names.iter() {
                                ui.horizontal(|ui| {
                                    ui.label(format!("{n} ({p})"));
                                    if ui.button("End process").clicked() {
                                        self.status.set(match taskmgr_sys::end_process(*p) {
                                            Ok(()) => format!("Ended {n} ({p})"),
                                            Err(e) => format!("Could not end {n} ({p}): {e}"),
                                        });
                                    }
                                });
                            }
                        }
                    }
                    if ui.button("Close").clicked() {
                        close = true;
                    }
                });
            }
        }
        if close {
            *slot = None;
        }
    }
}

impl App {
    /// The navigation pane, as in Windows 11's Task Manager: a menu button that collapses it to
    /// icons, the pages, and Settings at the bottom.
    fn nav(&mut self, ui: &mut egui::Ui) {
        // Narrow windows get the icon strip, as Task Manager does.
        let open = self.nav_open && ui.ctx().content_rect().width() >= 720.0;
        let target_width = if open { 200.0 } else { 52.0 };
        let width = ui_common::motion::animate_value(ui.ctx(), egui::Id::new("taskmgr_nav_width"), target_width, 0.15);
        egui::Panel::left("nav").resizable(false).exact_size(width).show(ui, |ui| {
            ui.add_space(4.0);
            let menu = ui_common::Icon::Menu;
            if ui_common::tool_button(ui, menu, true, if open { "Collapse navigation" } else { "Expand navigation" })
                .clicked()
            {
                self.nav_open = !open;
            }
            ui.add_space(4.0);
            let show_labels = open && width > 100.0;
            let mut selected_rect = None;
            let mut item = |ui: &mut egui::Ui, t: Tab| {
                let label = if show_labels { t.label() } else { "" };
                let is_sel = self.tab == t;
                let r = ui_common::nav_item_opt(ui, Some(t.icon()), label, is_sel, egui::Sense::click(), false);
                if is_sel {
                    selected_rect = Some(r.rect);
                }
                let r = if show_labels { r } else { r.on_hover_text(t.label()) };
                if r.clicked() {
                    self.tab = t;
                }
            };
            for t in Tab::ALL.into_iter().filter(|t| *t != Tab::Settings) {
                item(ui, t);
            }
            ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                ui.add_space(6.0);
                item(ui, Tab::Settings);
            });
            if let Some(rect) = selected_rect {
                let p = ui_common::Palette::of(ui);
                let (bar_y, bar_h) = ui_common::motion::slide_indicator(
                    ui.ctx(),
                    egui::Id::new("taskmgr_nav_indicator"),
                    rect.center().y,
                    16.0,
                );
                let bar_rect =
                    egui::Rect::from_center_size(egui::pos2(rect.left() + 1.5, bar_y), egui::vec2(3.0, bar_h));
                ui.painter().rect_filled(bar_rect, 1.5, p.accent);
            }
        });
    }

    fn search_bar(&mut self, ui: &mut egui::Ui) {
        let focus_search = ui.input_mut(|i| {
            i.consume_key(egui::Modifiers::CTRL, egui::Key::E) || i.consume_key(egui::Modifiers::CTRL, egui::Key::F)
        });
        let before = self.search.clone();
        egui::Panel::top("search").show_separator_line(false).show(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let total_w = 360.0 + 16.0 + ui.spacing().item_spacing.x;
                let pad = ((ui.available_width() - total_w) / 2.0).max(0.0);
                ui.add_space(pad);
                ui.label(ui_common::Icon::Search.rich());
                let r = ui.add(
                    egui::TextEdit::singleline(&mut self.search)
                        .desired_width(360.0)
                        .hint_text("Type a name, publisher, or PID to search"),
                );
                if focus_search {
                    r.request_focus();
                }
                // egui drops focus on Esc before widgets see the key, so read it from the raw events.
                let esc = ui.input(|i| {
                    i.raw
                        .events
                        .iter()
                        .any(|e| matches!(e, egui::Event::Key { key: egui::Key::Escape, pressed: true, .. }))
                });
                if esc && (r.has_focus() || r.lost_focus()) {
                    self.search.clear();
                }
            });
            ui.add_space(4.0);
        });
        if self.search != before && matches!(self.tab, Tab::Performance | Tab::Settings) {
            self.tab = Tab::Processes;
        }
    }

    /// The page title on the left, commands on the right.
    fn header(&mut self, ui: &mut egui::Ui) {
        let snap = self.snapshot.clone();
        egui::Panel::top("header").show_separator_line(false).show(ui, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.add_space(4.0);
                ui_common::page_title(ui, self.tab.label());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if self.tab != Tab::Settings {
                        self.see_more_menu(ui);
                        ui_common::command_separator(ui);
                        match self.tab {
                            Tab::Processes => self.processes.commands(ui, &snap),
                            Tab::Performance => {}
                            Tab::AppHistory => self.history.commands(ui),
                            Tab::Timeline => {
                                if let Some(a) = self.timeline.commands(ui) {
                                    self.timeline_action(a);
                                }
                            }
                            Tab::Startup => self.startup.commands(ui, &snap),
                            Tab::Users => self.users.commands(ui, &snap),
                            Tab::Details => self.details.commands(ui, &snap),
                            Tab::Services => self.services.commands(ui, &snap),
                            Tab::Settings => {}
                        }
                        if self.tab != Tab::Performance {
                            ui_common::command_separator(ui);
                        }
                        if ui_common::command_button(ui, ui_common::Icon::Add, "Run new task", true, "").clicked() {
                            self.status.open(Dialog::RunTask { command: String::new(), admin: false });
                        }
                    }
                });
            });
            self.info_bar(ui);
            ui.add_space(4.0);
        });
    }

    fn timeline_action(&mut self, a: timeline::Action) {
        match a {
            timeline::Action::StartRecording => self.settings.timeline = true,
        }
        self.apply_timeline();
    }

    /// Applies and saves Settings > Timeline.
    fn apply_timeline(&mut self) {
        recorder::configure(self.settings.timeline, self.settings.timeline_days);
        self.save_settings();
    }

    fn see_more_menu(&mut self, ui: &mut egui::Ui) {
        ui_common::tool_menu(ui, ui_common::Icon::More, "See more", |ui| {
            if self.tab == Tab::Startup {
                if ui_common::menu_item(ui, ui_common::Icon::Refresh, "Refresh", None).clicked() {
                    self.startup.reload();
                    ui.close();
                }
                ui.separator();
            } else if self.tab == Tab::AppHistory {
                if ui_common::menu_item(ui, ui_common::Icon::Refresh, "Refresh", None).clicked() {
                    self.history.start();
                    ui.close();
                }
                ui.separator();
            }
            if self.tab == Tab::Timeline {
                if self.settings.timeline
                    && ui_common::menu_item(ui, ui_common::Icon::Stop, "Stop recording", None).clicked()
                {
                    self.settings.timeline = false;
                    self.apply_timeline();
                    ui.close();
                }
                if ui_common::menu_item(ui, ui_common::Icon::Settings, "Timeline settings", None).clicked() {
                    self.tab = Tab::Settings;
                    ui.close();
                }
                ui.separator();
            }
            ui_common::MenuItem::new("Real time update speed").submenu(ui, |ui| {
                let cur = INTERVAL_MS.load(Ordering::Relaxed);
                for (ms, label) in [(500, "High 0.5 s"), (1000, "Normal 1 s"), (2000, "Low 2 s"), (0, "Paused")] {
                    if ui_common::MenuItem::new(label).selected(cur == ms).ui(ui).clicked() {
                        INTERVAL_MS.store(ms, Ordering::Relaxed);
                        self.settings.interval_ms = ms;
                        self.save_settings();
                        ui.close();
                    }
                }
            });
            if !self.elevated {
                ui.separator();
                let r = ui_common::menu_item(ui, ui_common::Icon::Shield, "Run as administrator", None).on_hover_text(
                    "Needed to end elevated processes, control services and edit machine-wide startup apps",
                );
                if r.clicked() {
                    match taskmgr_sys::restart_elevated() {
                        Ok(()) => {
                            recorder::finish();
                            std::process::exit(0)
                        }
                        Err(e) => self.status.set(e.to_string()),
                    }
                    ui.close();
                }
            }
        });
    }

    fn info_bar(&mut self, ui: &mut egui::Ui) {
        let err = self.error.clone();
        let status = self.status.get();
        if err.is_none() && status.is_none() {
            return;
        }
        let p = ui_common::Palette::of(ui);
        ui.add_space(4.0);
        if let Some(e) = err {
            let frame = egui::Frame::new()
                .corner_radius(4.0)
                .fill(ui_common::theme::mix(p.chrome, p.danger, 0.15))
                .stroke(egui::Stroke::new(1.0, p.danger))
                .inner_margin(egui::Margin::symmetric(8, 4));
            frame.show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(ui_common::Icon::Warning.sized(14.0).color(p.danger));
                    ui.label(egui::RichText::new(&e).color(p.text));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(egui::Button::new(ui_common::Icon::Close.sized(10.0)).frame_when_inactive(false))
                            .on_hover_text("Close")
                            .clicked()
                        {
                            self.error = None;
                        }
                    });
                });
            });
        } else if let Some(msg) = status {
            let frame = egui::Frame::new()
                .corner_radius(4.0)
                .fill(p.hover)
                .stroke(egui::Stroke::new(1.0, p.divider))
                .inner_margin(egui::Margin::symmetric(8, 4));
            frame.show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(ui_common::Icon::Info.sized(14.0));
                    ui.label(egui::RichText::new(&msg).color(p.text));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(egui::Button::new(ui_common::Icon::Close.sized(10.0)).frame_when_inactive(false))
                            .on_hover_text("Close")
                            .clicked()
                        {
                            self.status.clear();
                        }
                    });
                });
            });
        }
    }
}

impl eframe::App for App {
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        recorder::finish();
        taskmgr_sys::shutdown();
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        self.drain();
        self.icons.poll(ui.ctx());
        // Started by the run-as-administrator task: take the foreground once the window shows
        // (the start that handed over allowed it).
        if ui.ctx().cumulative_pass_nr() >= 2 && FOCUS_ON_START.swap(false, Ordering::Relaxed) {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        if self.hwnd == 0
            && let Ok(h) = raw_window_handle::HasWindowHandle::window_handle(frame)
            && let raw_window_handle::RawWindowHandle::Win32(w) = h.as_raw()
        {
            self.hwnd = w.hwnd.get();
            if !self.tray {
                self.tray = true;
                taskmgr_sys::tray::install(self.hwnd);
            }
            ui_common::mica::apply(
                self.hwnd,
                self.settings.transparency && ui_common::mica::is_supported(),
                ui.visuals().dark_mode,
            );
        }
        if self.status.used.swap(false, Ordering::Relaxed) && self.settings.minimize_on_use {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
        if self.settings.hide_when_minimized && ui.ctx().input(|i| i.viewport().minimized == Some(true)) {
            taskmgr_sys::tray::hide_window();
        }
        if self.first_data_logged && std::env::var_os("OXI_TASKMGR_TIMING").is_some() {
            self.frames += 1;
            self.frame_cpu += frame.info().cpu_usage.unwrap_or(0.0);
            if self.frames_since.elapsed() >= Duration::from_secs(5) {
                let (icons_ready, icons_asked) = self.icons.counts();
                eprintln!(
                    "ui: {} frames in {:.1} s, {:.1} ms app time each; icons {icons_ready} of {icons_asked} loaded; \
                     per-process network {}",
                    self.frames,
                    self.frames_since.elapsed().as_secs_f64(),
                    self.frame_cpu * 1000.0 / self.frames as f32,
                    if self.snapshot.system.per_process_net { "on" } else { "off" },
                );
                (self.frames, self.frame_cpu, self.frames_since) = (0, 0.0, Instant::now());
            }
        }
        let snap = self.snapshot.clone();
        if let Ok(guard) = self.status.msg.lock()
            && let Some((_, at)) = guard.as_ref()
        {
            // Wake once when the message is due to go; an expired one waits for the header to clear
            // it (the summary view has no header, so don't spin on it).
            let remaining = Duration::from_secs(8).saturating_sub(at.elapsed());
            if !remaining.is_zero() {
                ui.ctx().request_repaint_after(remaining);
            }
        }
        // Ctrl+Tab / Ctrl+Shift+Tab move between pages, as in Task Manager.
        let (next, prev) = ui.input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::CTRL, egui::Key::Tab),
                i.consume_key(egui::Modifiers::CTRL | egui::Modifiers::SHIFT, egui::Key::Tab),
            )
        });
        if next || prev {
            let n = Tab::ALL.len();
            let i = Tab::ALL.iter().position(|t| *t == self.tab).unwrap_or(0);
            self.tab = Tab::ALL[if next { (i + 1) % n } else { (i + n - 1) % n }];
        }

        // Summary view: the Performance list alone, as in Task Manager.
        let summary = self.tab == Tab::Performance && self.performance.summary;
        if !summary {
            self.search_bar(ui);
            self.nav(ui);
            self.header(ui);
        }
        if let Some(pid) = self.status.goto_details.lock().ok().and_then(|mut g| g.take()) {
            self.tab = Tab::Details;
            self.search.clear();
            self.details.select(pid, &snap);
        }
        if let Some(pid) = self.status.goto_services.lock().ok().and_then(|mut g| g.take()) {
            self.tab = Tab::Services;
            self.search = pid.to_string();
            self.services.show_pid(pid);
        }
        self.dialogs(ui.ctx());
        WANT_SERVICES.store(self.tab == Tab::Services, Ordering::Relaxed);
        WANT_SESSIONS.store(self.tab == Tab::Users, Ordering::Relaxed);
        if self.tab != Tab::Timeline {
            self.timeline.leave();
        }

        let content = ui_common::content_frame(ui.style());
        let sorts = self.sorts();
        egui::CentralPanel::default().frame(content).show(ui, |ui| match self.tab {
            Tab::Processes => {
                self.processes.filter = self.search.clone();
                if self.processes.show(ui, &snap) {
                    self.settings.processes_columns = processes::columns_text(&self.processes.columns);
                    self.save_settings();
                }
            }
            Tab::Performance => {
                self.performance.show(ui, &snap);
                let p = &self.performance;
                if (p.per_core, p.kernel) != (self.settings.cpu_logical, self.settings.cpu_kernel) {
                    self.settings.cpu_logical = p.per_core;
                    self.settings.cpu_kernel = p.kernel;
                    self.save_settings();
                }
            }
            Tab::AppHistory => {
                self.history.filter = self.search.clone();
                self.history.show_all_processes = self.settings.history_all_processes;
                if self.history.show(ui, self.elevated) {
                    self.settings.history_columns = history::columns_text(&self.history.columns);
                    self.save_settings();
                }
            }
            Tab::Timeline => {
                self.timeline.filter = self.search.clone();
                if let Some(a) = self.timeline.show(ui) {
                    self.timeline_action(a);
                }
            }
            Tab::Startup => {
                self.startup.filter = self.search.clone();
                if self.startup.show(ui, &snap) {
                    self.settings.startup_columns = startup::columns_text(&self.startup.columns);
                    self.save_settings();
                }
            }
            Tab::Users => {
                self.users.filter = self.search.clone();
                self.users.show_full_name = self.settings.show_full_account_name;
                if self.users.show(ui, &snap) {
                    self.settings.users_columns = users::columns_text(&self.users.columns);
                    self.save_settings();
                }
            }
            Tab::Details => {
                self.details.filter = self.search.clone();
                if self.details.show(ui, &snap) {
                    self.settings.details_columns = details::columns_text(&self.details.columns);
                    self.save_settings();
                }
            }
            Tab::Services => {
                self.services.filter = self.search.clone();
                self.services.show(ui, &snap);
            }
            Tab::Settings => {
                egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                    let tabs: Vec<&str> = Tab::ALL.iter().filter(|t| **t != Tab::Settings).map(|t| t.label()).collect();
                    let before = self.settings.clone();
                    if settings::show(ui, &mut self.settings, &tabs, &self.status, &mut self.default_app) {
                        let s = &self.settings;
                        if s.theme != before.theme {
                            s.apply_theme(ui.ctx());
                        }
                        if s.always_on_top != before.always_on_top {
                            s.apply_on_top(ui.ctx());
                        }
                        INTERVAL_MS.store(s.interval_ms, Ordering::Relaxed);
                        if (s.timeline, s.timeline_days) != (before.timeline, before.timeline_days) {
                            recorder::configure(s.timeline, s.timeline_days);
                        }
                        self.processes.set_group(s.group_by_type);
                        self.processes.percent = s.values_pct;
                        // "Reset" also clears the Performance graph choices.
                        self.performance.set_per_core(s.cpu_logical);
                        self.performance.kernel = s.cpu_kernel;
                        self.processes.confirm_efficiency = s.confirm_efficiency_mode;
                        self.details.confirm_efficiency = s.confirm_efficiency_mode;
                        self.users.show_full_name = s.show_full_account_name;
                        self.history.show_all_processes = s.history_all_processes;
                        self.save_settings();
                    }
                    // As in Windows 11's Task Manager, About closes the Settings page.
                    ui.add_space(20.0);
                    ui.separator();
                    ui.add_space(8.0);
                    ui.label(egui::RichText::new("About").strong().size(16.0));
                    self.updater.ui(ui);
                });
            }
        });
        if self.processes.group != self.settings.group_by_type {
            self.settings.group_by_type = self.processes.group;
            self.save_settings();
        }
        if self.sorts() != sorts {
            let s = &mut self.settings;
            s.sort_processes = self.processes.sort.to_text(taskmgr_core::SortKey::key);
            s.sort_history = self.history.sort.to_text(history::Sort::key);
            s.sort_startup = self.startup.sort.to_text(startup::Col::key);
            s.sort_users = self.users.sort.to_text(users::Col::key);
            s.sort_details = self.details.sort.to_text(details::Col::key);
            s.sort_services = self.services.sort.to_text(services::Col::key);
            s.sort_timeline = self.timeline.sort.to_text(timeline::Col::key);
            self.save_settings();
        }
    }
}

fn main() -> eframe::Result {
    // After an in-app update: wait for the replaced exe to exit, clear its leftovers.
    ui_common::update::startup();
    // `--set-default` / `--restore-default`: change Ctrl+Shift+Esc without opening the window
    // (the settings page runs this elevated, and it is the way back if the window won't open).
    if let Some((cmd, quiet)) = ui_common::default_app::command_from_args(std::env::args().skip(1)) {
        let code = ui_common::default_app::run_command(
            "Task Manager (oxidows)",
            cmd,
            quiet,
            taskmgr_sys::set_replaces_taskmgr_as_admin,
            &DEFAULT_APP,
        );
        std::process::exit(code);
    }
    // Helpers the Settings page runs elevated to add or remove the run-as-administrator task.
    if let Some(on) = std::env::args().skip(1).find_map(|a| match a.as_str() {
        "--admin-task-on" => Some(true),
        "--admin-task-off" => Some(false),
        _ => None,
    }) {
        std::process::exit(match taskmgr_sys::set_admin_task(on) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("{e}");
                1
            }
        });
    }
    // One Task Manager at a time, like Windows': a second start brings the open window forward.
    let restarted = std::env::args().any(|a| a == "--restarted");
    let from_task = std::env::args().any(|a| a == "--from-task");
    if !taskmgr_sys::single_instance(restarted || from_task) {
        return Ok(());
    }
    if from_task {
        take_handed_args();
        FOCUS_ON_START.store(true, Ordering::Relaxed);
    } else if !restarted && !taskmgr_sys::is_elevated() {
        start_as_admin_if_set();
    }
    if std::env::args().any(|a| a == "--fix-admin-task") && taskmgr_sys::is_elevated() {
        // The task was missing (removed, or this exe moved) and the UAC prompt stood in for it:
        // put it back, so the next start needs no prompt again.
        thread::spawn(|| taskmgr_sys::set_admin_task(true));
    }
    // OpenGL where there is a GPU driver, wgpu (WARP) otherwise; see `ui_common::choose_renderer`.
    let (renderer, auto) = ui_common::choose_renderer();
    let r = run(renderer);
    // Only OpenGL start-up failures: an error from the app itself would fail the same way again.
    let gl_failed =
        matches!(r, Err(eframe::Error::Glutin(_) | eframe::Error::NoGlutinConfigs(..) | eframe::Error::OpenGL(_)));
    if gl_failed && auto && renderer == ui_common::Renderer::Glow {
        eprintln!("OpenGL failed ({r:?}); starting again with wgpu");
        if ui_common::relaunch_with(ui_common::Renderer::Wgpu).is_ok() {
            return Ok(());
        }
    }
    r
}

/// Settings > Run as administrator: hands this start over to an elevated instance (which waits
/// for this one to exit) and exits. Goes on, not elevated, if that is off or was refused.
fn start_as_admin_if_set() {
    let mode = settings::Settings::load().run_as_admin;
    if mode == settings::AdminMode::Off {
        return;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if mode == settings::AdminMode::Task {
        let handoff = settings::handoff_path();
        if let Some(p) = &handoff {
            let _ = std::fs::write(p, args.join("\n"));
        }
        if taskmgr_sys::run_admin_task().is_ok() {
            std::process::exit(0);
        }
        if let Some(p) = &handoff {
            let _ = std::fs::remove_file(p);
        }
    }
    let quoted = args.iter().map(|a| if a.contains(' ') { format!("\"{a}\"") } else { a.clone() });
    let mut params = vec!["--restarted".to_string()];
    if mode == settings::AdminMode::Task {
        params.push("--fix-admin-task".into());
    }
    params.extend(quoted);
    if taskmgr_sys::start_elevated(&params.join(" ")).is_ok() {
        std::process::exit(0);
    }
}

/// Reads (and removes) the command line [`start_as_admin_if_set`] left for the task's instance.
/// Only a fresh one: an old file is from a start whose task never ran.
fn take_handed_args() {
    let Some(p) = settings::handoff_path() else { return };
    let fresh = std::fs::metadata(&p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < Duration::from_secs(30));
    let text = if fresh { std::fs::read_to_string(&p).unwrap_or_default() } else { String::new() };
    let _ = std::fs::remove_file(&p);
    let _ = HANDED_ARGS.set(text.lines().filter(|l| !l.is_empty()).map(str::to_string).collect());
}

/// OXI_TASKMGR_SIZE=620x720: the window's size at the start, for screenshots.
fn window_size() -> Option<[f32; 2]> {
    let v = std::env::var("OXI_TASKMGR_SIZE").ok()?;
    let (w, h) = v.split_once('x')?;
    Some([w.parse().ok()?, h.parse().ok()?])
}

fn run(renderer: ui_common::Renderer) -> eframe::Result {
    let settings = settings::Settings::load();
    let transparent = settings.transparency && ui_common::mica::is_supported();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Task Manager (oxidows)")
        .with_icon(Arc::new(
            eframe::icon_data::from_png_bytes(ui_common::app_icon::TASKMGR_PNG).expect("embedded icon is a PNG"),
        ))
        .with_inner_size(window_size().unwrap_or([1000.0, 660.0]))
        .with_min_inner_size([560.0, 360.0]);
    if transparent {
        viewport = viewport.with_transparent(true);
    }
    let mut options = eframe::NativeOptions {
        renderer: match renderer {
            ui_common::Renderer::Glow => eframe::Renderer::Glow,
            ui_common::Renderer::Wgpu => eframe::Renderer::Wgpu,
        },
        viewport,
        ..Default::default()
    };
    // OXI_PRESENT=immediate|mailbox|fifo|novsync: tuning knob for software rendering (WARP).
    let present = match std::env::var("OXI_PRESENT").as_deref() {
        Ok("immediate") => Some(eframe::wgpu::PresentMode::Immediate),
        Ok("mailbox") => Some(eframe::wgpu::PresentMode::Mailbox),
        Ok("fifo") => Some(eframe::wgpu::PresentMode::Fifo),
        Ok("novsync") => Some(eframe::wgpu::PresentMode::AutoNoVsync),
        _ => None,
    };
    if let Some(mode) = present {
        options.wgpu_options.surface.present_mode = mode;
    }
    eframe::run_native("oxi-taskmgr", options, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_from_taskmgr_command_line() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(tab_from_args(args(&[r"C:\Windows\system32\taskmgr.exe", "/0", "/startup"])), Some(Tab::Startup));
        assert_eq!(tab_from_args(args(&[r"C:\Windows\system32\taskmgr.exe"])), None);
    }

    #[test]
    fn status_message_expiry_and_clear() {
        let status = Status::default();
        assert_eq!(status.get(), None);
        status.set("Hello");
        assert_eq!(status.get(), Some("Hello".to_string()));
        status.clear();
        assert_eq!(status.get(), None);
    }
}
