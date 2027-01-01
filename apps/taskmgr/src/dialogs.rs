//! The windows over a page: "Create new task", the questions before something is lost, and what
//! the menus of a process open. They open in the middle, Esc closes them, and while one is open the
//! page behind it gets no keys.

use egui::{Align2, Context, Id, LayerId, Order, Ui, Window, containers::WindowDrag};
use taskmgr_core::ProcessRow;

use crate::{Status, processes, recorder};

/// A window opened from a menu or a button.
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
    /// Result of "Analyze wait chain"; `names` labels the blocking processes the last reading had.
    WaitChain {
        pid: u32,
        name: String,
        chains: Vec<taskmgr_core::WaitChain>,
        names: Vec<(u32, Option<String>)>,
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

impl ConfirmAction {
    /// The texts of the two buttons: do it, and leave it.
    fn buttons(&self) -> (&'static str, &'static str) {
        match self {
            ConfirmAction::SignOff { .. } | ConfirmAction::Disconnect { .. } => ("Yes", "No"),
            ConfirmAction::EndTree { .. } => ("End process tree", "Cancel"),
            ConfirmAction::CriticalEndTask { .. } => ("Shut down", "Cancel"),
            ConfirmAction::EfficiencyMode { .. } => ("Turn on Efficiency mode", "Cancel"),
            ConfirmAction::DeleteTimeline => ("Delete", "Cancel"),
        }
    }

    fn run(&self, status: &Status, rows: &[ProcessRow]) {
        status.set(match self {
            ConfirmAction::EndTree { pid, name } => return processes::end_tree(status, rows, *pid, name),
            ConfirmAction::CriticalEndTask { pid, name } => return processes::end_task(status, rows, *pid, name),
            ConfirmAction::EfficiencyMode { pid, name } => return processes::set_efficiency(status, *pid, name, true),
            ConfirmAction::SignOff { session, user } => match taskmgr_sys::logoff_session(*session) {
                Ok(()) => format!("Signing out {user}"),
                Err(e) => format!("Could not sign out {user}: {e}"),
            },
            ConfirmAction::Disconnect { session, user } => match taskmgr_sys::disconnect_session(*session) {
                Ok(()) => format!("Disconnected {user}"),
                Err(e) => format!("Could not disconnect {user}: {e}"),
            },
            ConfirmAction::DeleteTimeline => match recorder::delete_history() {
                Ok(()) => "Timeline history deleted".to_string(),
                Err(e) => format!("Could not delete the timeline history: {e}"),
            },
        });
    }
}

/// The keys of this frame.
#[derive(Clone, Copy, Default)]
struct Keys {
    dialog_open: bool,
    /// Esc was pressed and no dialog has taken it yet.
    esc: bool,
}

fn keys_id() -> Id {
    Id::new("dialog_keys")
}

/// To call before anything draws. A menu that is open gets Esc before the dialog does, and egui
/// has closed it by the time the dialog draws.
pub fn begin_frame(ctx: &Context, dialog_open: bool) {
    let esc = dialog_open && !egui::Popup::is_any_open(ctx) && ctx.input(|i| i.key_pressed(egui::Key::Escape));
    ctx.data_mut(|d| d.insert_temp(keys_id(), Keys { dialog_open, esc }));
}

/// Whether a dialog was open when the frame began.
pub fn is_open(ctx: &Context) -> bool {
    ctx.data(|d| d.get_temp::<Keys>(keys_id())).is_some_and(|k| k.dialog_open)
}

/// Whether keys go to the page: not to a text box, and not past a dialog or an open menu.
pub fn page_has_keys(ctx: &Context) -> bool {
    !is_open(ctx) && !egui::Popup::is_any_open(ctx) && ctx.memory(|m| m.focused().is_none())
}

/// One Esc closes one dialog.
fn take_esc(ctx: &Context) -> bool {
    ctx.data_mut(|d| std::mem::take(&mut d.get_temp_mut_or_default::<Keys>(keys_id()).esc))
}

/// A dialog, in the middle each time it opens; the user may drag it from there. `add` returns
/// whether it is done. True: close it, for that reason or because of Esc.
pub fn window(ctx: &Context, title: &str, add: impl FnOnce(&mut Ui) -> bool) -> bool {
    let id = Id::new(("dialog", title));
    let opening = !ctx.memory(|m| m.areas().visible_last_frame(&LayerId::new(Order::Middle, id)));
    let mut w = Window::new(title).id(id).collapsible(false).resizable(false).pivot(Align2::CENTER_CENTER);
    if opening {
        // A window that can be dragged goes back to where it was last.
        w = w.drag_area(WindowDrag::Off).current_pos(ctx.content_rect().center());
    }
    let done = w.show(ctx, add).and_then(|r| r.inner).unwrap_or(false);
    take_esc(ctx) || done
}

/// The most a list in a dialog may take: the title, a line of text and the buttons stay on screen.
pub fn list_height(ctx: &Context) -> f32 {
    (ctx.content_rect().height() - 180.0).max(80.0)
}

/// Draws the open dialog, if any.
pub fn show(ctx: &Context, status: &Status, rows: &[ProcessRow]) {
    let Some(mut dialog) = status.take_dialog() else { return };
    let close = match &mut dialog {
        Dialog::RunTask { command, admin } => window(ctx, "Create new task", |ui| {
            run_task(ui, command, admin, |command, admin| {
                status.set(match taskmgr_sys::run_new_task(command, admin) {
                    Ok(()) => format!("Started {command}"),
                    Err(e) => format!("Could not start {command}: {e}"),
                });
            })
        }),
        Dialog::Affinity { pid, name, mask, system } => {
            window(ctx, "Processor affinity", |ui| affinity(ui, status, *pid, name, mask, *system))
        }
        Dialog::Confirm { text, action } => window(ctx, "Task Manager", |ui| {
            ui.label(text.as_str());
            ui.add_space(8.0);
            let (yes, no) = action.buttons();
            ui.horizontal(|ui| {
                let yes = ui.button(yes).clicked();
                if yes {
                    action.run(status, rows);
                }
                ui.button(no).clicked() || yes
            })
            .inner
        }),
        Dialog::WaitChain { pid, name, chains, names } => {
            window(ctx, "Analyze wait chain", |ui| wait_chain(ui, status, rows, (*pid, name), chains, names))
        }
    };
    if !close {
        status.keep_dialog(dialog);
    }
}

fn run_task(ui: &mut Ui, command: &mut String, admin: &mut bool, start: impl FnOnce(&str, bool)) -> bool {
    ui.label("Type the name of a program, folder, document or Internet resource.");
    let r = ui.add(egui::TextEdit::singleline(command).desired_width(360.0).hint_text("e.g. notepad"));
    // Enter takes the focus from the text box, so look before giving it back.
    let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    r.request_focus();
    ui.checkbox(admin, "Create this task with administrative privileges");
    ui.horizontal(|ui| {
        let ok = (ui.button("OK").clicked() || enter) && !command.trim().is_empty();
        if ok {
            start(command, *admin);
        }
        ui.button("Cancel").clicked() || ok
    })
    .inner
}

fn affinity(ui: &mut Ui, status: &Status, pid: u32, name: &str, mask: &mut u64, system: u64) -> bool {
    ui.label(format!("Which processors are allowed to run {name} ({pid})?"));
    let mut all = *mask & system == system;
    if ui.checkbox(&mut all, "<All Processors>").changed() {
        *mask = if all { system } else { 0 };
    }
    egui::ScrollArea::vertical().max_height(list_height(ui.ctx()).min(260.0)).show(ui, |ui| {
        egui::Grid::new("cpus").show(ui, |ui| {
            for (n, i) in (0..64).filter(|i| system & (1u64 << i) != 0).enumerate() {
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
        let ok = ui.add_enabled(*mask != 0, egui::Button::new("OK")).clicked();
        if ok {
            status.set(match taskmgr_sys::set_affinity(pid, *mask) {
                Ok(()) => format!("Affinity of {name} set"),
                Err(e) => format!("Could not set affinity of {name}: {e}"),
            });
        }
        ui.button("Cancel").clicked() || ok
    })
    .inner
}

fn wait_chain(
    ui: &mut Ui,
    status: &Status,
    rows: &[ProcessRow],
    (pid, name): (u32, &str),
    chains: &[taskmgr_core::WaitChain],
    names: &[(u32, Option<String>)],
) -> bool {
    if chains.is_empty() {
        ui.label(format!("{name} ({pid}) is running normally: none of its threads are waiting on another process."));
    } else {
        ui.label(format!("{name} ({pid}) has {} blocked thread(s).", chains.len()));
        egui::ScrollArea::vertical().max_height(list_height(ui.ctx()).min(400.0)).show(ui, |ui| {
            for c in chains {
                let cycle = if c.cycle { "  (deadlock)" } else { "" };
                ui.label(format!("Thread {}: waits on {}{cycle}", c.thread, c.steps.join(" -> ")));
            }
            if !names.is_empty() {
                ui.separator();
                ui.label("Ending one of these processes may let it continue:");
            }
            for (p, n) in names {
                ui.horizontal(|ui| {
                    ui.label(format!("{} ({p})", n.as_deref().unwrap_or("process")));
                    if ui.button("End process").clicked() {
                        match n {
                            Some(n) => processes::end_task(status, rows, *p, n),
                            // Started after the last reading, so there is no name to check.
                            None => processes::end_now(status, *p, "process"),
                        }
                    }
                });
            }
        });
    }
    ui.button("Close").clicked()
}

#[cfg(test)]
mod tests {
    use egui::{Event, Key, Modifiers, Pos2, RawInput, Rect, vec2};

    use super::*;

    const SMALL: egui::Vec2 = vec2(560.0, 360.0);

    fn frame(ctx: &Context, size: egui::Vec2, keys: &[Key], draw: impl FnMut(&mut Ui)) {
        let events = keys.iter().map(|&key| Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        });
        let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, size));
        let input = RawInput { screen_rect, events: events.collect(), ..Default::default() };
        ctx.run_ui(input, draw).drop_without_applying_deltas();
    }

    /// One frame of the app with the dialog in `status`; returns whether it is still open.
    fn app_frame(ctx: &Context, size: egui::Vec2, status: &Status, keys: &[Key]) -> bool {
        frame(ctx, size, keys, |ui| {
            begin_frame(ui.ctx(), status.dialog_open());
            show(ui.ctx(), status, &[]);
        });
        status.dialog_open()
    }

    fn rect_of(ctx: &Context, title: &str) -> Rect {
        ctx.memory(|m| m.area_rect(Id::new(("dialog", title)))).expect("the dialog was drawn")
    }

    /// A question whose answer can do nothing: no process is called that.
    fn no_one() -> ConfirmAction {
        ConfirmAction::EndTree { pid: 0, name: "no-such-process".into() }
    }

    fn all_dialogs() -> Vec<(&'static str, Dialog)> {
        let chain =
            |i| taskmgr_core::WaitChain { thread: i, steps: vec!["a mutex".into()], cycle: false, blocking: vec![i] };
        vec![
            ("Create new task", Dialog::RunTask { command: String::new(), admin: false }),
            ("Processor affinity", Dialog::Affinity { pid: 4, name: "a.exe".into(), mask: 1, system: u64::MAX }),
            ("Task Manager", Dialog::Confirm { text: "Delete?".into(), action: no_one() }),
            (
                "Analyze wait chain",
                Dialog::WaitChain {
                    pid: 4,
                    name: "a.exe".into(),
                    chains: (0..30).map(chain).collect(),
                    names: (0..30).map(|i| (i, Some("b.exe".into()))).collect(),
                },
            ),
        ]
    }

    #[test]
    fn dialogs_open_in_the_middle_of_any_window_and_close_on_esc() {
        for (title, dialog) in all_dialogs() {
            let (ctx, status) = (Context::default(), Status::default());
            status.open(dialog);
            for size in [SMALL, vec2(1000.0, 660.0), SMALL] {
                for _ in 0..4 {
                    assert!(app_frame(&ctx, size, &status, &[]), "{title}");
                }
                let r = rect_of(&ctx, title);
                let middle = (size * 0.5).to_pos2();
                assert!(r.center().distance(middle) < 2.0, "{title} at {r:?} in {size}");
                assert!(Rect::from_min_size(Pos2::ZERO, size).contains_rect(r), "{title} at {r:?} in {size}");
                assert!(!app_frame(&ctx, size, &status, &[Key::Escape]), "{title}");
                app_frame(&ctx, size, &status, &[]);
                let again = all_dialogs().into_iter().find(|(t, _)| *t == title).expect("listed").1;
                status.open(again);
            }
        }
    }

    #[test]
    fn the_page_gets_no_keys_past_a_dialog() {
        let (ctx, status) = (Context::default(), Status::default());
        app_frame(&ctx, SMALL, &status, &[]);
        assert!(page_has_keys(&ctx));
        status.open(Dialog::Confirm { text: String::new(), action: no_one() });
        app_frame(&ctx, SMALL, &status, &[]);
        assert!(!page_has_keys(&ctx));
        // The Esc that closes the dialog doesn't reach the page either.
        app_frame(&ctx, SMALL, &status, &[Key::Escape]);
        assert!(!status.dialog_open() && !page_has_keys(&ctx));
        app_frame(&ctx, SMALL, &status, &[]);
        assert!(page_has_keys(&ctx));
    }

    #[test]
    fn one_esc_closes_one_dialog() {
        let ctx = Context::default();
        let (mut first, mut second) = (false, false);
        for keys in [&[][..], &[Key::Escape]] {
            frame(&ctx, SMALL, keys, |ui| {
                begin_frame(ui.ctx(), true);
                first = window(ui.ctx(), "first", |_| false);
                second = window(ui.ctx(), "second", |_| false);
            });
        }
        assert!(first && !second);
    }

    #[test]
    fn enter_starts_a_new_task_only_with_text() {
        for (text, starts) in [("  ", 0), ("notepad", 1)] {
            let ctx = Context::default();
            let (mut command, mut admin, mut started) = (text.to_string(), false, Vec::new());
            for keys in [&[][..], &[], &[Key::Enter]] {
                frame(&ctx, SMALL, keys, |ui| {
                    run_task(ui, &mut command, &mut admin, |c, _| started.push(c.to_string()));
                });
            }
            assert_eq!(started, vec![text; starts]);
        }
    }
}
