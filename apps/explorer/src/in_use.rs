//! "What is using this?": the apps that have the selected files open, or files in the selected
//! folders. It only shows them; closing an app is left to the user, who may have unsaved work.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};

use eframe::egui::{self, Ui};
use explorer_sys::InUse;

/// The open window: what was asked, and the answer once it is there.
pub struct InUseDialog {
    paths: Vec<PathBuf>,
    answer: Option<std::io::Result<InUse>>,
    rx: Receiver<std::io::Result<InUse>>,
    cancel: Arc<AtomicBool>,
}

impl Drop for InUseDialog {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl InUseDialog {
    pub fn new(paths: Vec<PathBuf>, ctx: &egui::Context) -> Self {
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (asked, stop, ctx) = (paths.clone(), cancel.clone(), ctx.clone());
        std::thread::Builder::new()
            .name("in-use".into())
            .spawn(move || {
                let _ = tx.send(explorer_sys::in_use(&asked, &stop));
                ctx.request_repaint();
            })
            .expect("spawn in-use thread");
        Self { paths, answer: None, rx, cancel }
    }

    /// Draws the window; `false` once it is closed.
    pub fn show(&mut self, ui: &Ui) -> bool {
        if self.answer.is_none() {
            self.answer = self.rx.try_recv().ok();
        }
        let (mut close, mut again) = (false, false);
        let modal = egui::Modal::new(egui::Id::new("in-use")).show(ui.ctx(), |ui| {
            ui.set_width(420.0);
            ui.heading("What is using this?");
            ui.add_space(4.0);
            ui.add(egui::Label::new(title(&self.paths)).truncate());
            ui.add_space(8.0);
            match &self.answer {
                None => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Asking Windows…");
                    });
                }
                Some(Err(e)) => {
                    ui.label(format!("Windows could not tell: {e}"));
                }
                Some(Ok(found)) => {
                    egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                        egui::Grid::new("in-use-apps").num_columns(2).spacing([24.0, 6.0]).show(ui, |ui| {
                            for user in &found.users {
                                ui.label(match &user.service {
                                    Some(s) if *s != user.name => format!("{} (service {s})", user.name),
                                    _ => user.name.clone(),
                                });
                                ui.weak(format!("PID {}", user.pid));
                                ui.end_row();
                            }
                        });
                    });
                    ui.label(summary(found));
                }
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                close = ui.button("Close").clicked();
                again = ui.add_enabled(self.answer.is_some(), egui::Button::new("Check again")).clicked();
            });
        });
        if again {
            *self = Self::new(std::mem::take(&mut self.paths), ui.ctx());
        }
        !close && !modal.should_close()
    }
}

fn title(paths: &[PathBuf]) -> String {
    match paths {
        [one] => one.display().to_string(),
        many => format!("{} items", many.len()),
    }
}

fn summary(found: &InUse) -> String {
    let mut text = if found.users.is_empty() {
        "No app has it open, as far as Windows can tell.".to_owned()
    } else {
        "Close these apps, or the file in them, to move, rename or delete it.".to_owned()
    };
    if found.partial {
        text.push_str(&format!(" Only the first {} files in it were checked.", found.files));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wording() {
        let nobody = InUse { users: Vec::new(), files: 3, partial: false };
        assert_eq!(summary(&nobody), "No app has it open, as far as Windows can tell.");
        let some = InUse {
            users: vec![explorer_sys::FileUser { pid: 1, name: "Notepad".into(), service: None }],
            files: 5000,
            partial: true,
        };
        assert!(summary(&some).starts_with("Close these apps"));
        assert!(summary(&some).ends_with("first 5000 files in it were checked."));
        assert_eq!(title(&[PathBuf::from("a"), PathBuf::from("b")]), "2 items");
    }
}
