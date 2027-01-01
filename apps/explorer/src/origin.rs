//! "Where is this from?": the site a file was downloaded from, who signed it, and a warning when a
//! program is dressed up as a document. Read from the file on this PC; nothing is sent anywhere.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, RichText, Ui};
use explorer_core::Entry;
use explorer_core::fastops::CLOUD_ATTRS;
use explorer_core::origin::{Mark, Signature, can_be_signed, summary};
use explorer_sys::{Drive, DriveKind};

/// What is known of one file so far.
#[derive(Clone, Default)]
pub struct Origin {
    /// `None` until the start of the file has been read.
    pub mark: Option<Mark>,
    /// Why it may pass for something it is not.
    pub warning: Option<String>,
    /// `None` until Windows has answered, or when nobody asked.
    pub signature: Option<Result<Signature, String>>,
}

impl Origin {
    /// One line for the menu: the most important thing, and whether it is a warning. `program`:
    /// the signature matters too.
    pub fn line(&self, program: bool) -> Option<(String, bool)> {
        if let Some(w) = &self.warning {
            return Some((w.clone(), true));
        }
        let signature = self.signature.as_ref().and_then(|s| s.as_ref().ok()).filter(|_| program);
        if let Some(s) = signature.filter(|s| s.first()) {
            return Some((s.line(), s.bad()));
        }
        summary(signature, self.mark.as_ref()?, crate::menus::MOST).map(|text| (text, false))
    }
}

struct Asked {
    /// Size and time of the file that was looked at; another one is looked at again.
    stamp: (u64, i64),
    with_signature: bool,
    found: Arc<Mutex<Origin>>,
}

/// What has been found out, each file read once on a thread of its own.
#[derive(Default)]
pub struct Origins(std::cell::RefCell<HashMap<PathBuf, Asked>>);

/// Enough for a session; past it everything is forgotten and read again when needed.
const MOST: usize = 500;

impl Origins {
    /// What is known now. The rest is read in the background, and then the window is redrawn.
    pub fn get(&self, path: &Path, stamp: (u64, i64), with_signature: bool, ctx: &egui::Context) -> Origin {
        let mut asked = self.0.borrow_mut();
        if let Some(a) = asked.get(path)
            && a.stamp == stamp
            && (a.with_signature || !with_signature)
        {
            return copy(&a.found);
        }
        if asked.len() >= MOST {
            asked.clear();
        }
        let found = Arc::new(Mutex::new(Origin::default()));
        asked.insert(path.to_path_buf(), Asked { stamp, with_signature, found: found.clone() });
        drop(asked);
        look(path.to_path_buf(), with_signature, found, ctx.clone());
        Origin::default()
    }
}

fn copy(found: &Mutex<Origin>) -> Origin {
    found.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn look(path: PathBuf, with_signature: bool, found: Arc<Mutex<Origin>>, ctx: egui::Context) {
    let work = move || {
        let mark = explorer_sys::mark_of(&path);
        let warning = explorer_sys::disguise_of(&path, mark.downloaded());
        {
            let mut f = found.lock().unwrap_or_else(|e| e.into_inner());
            (f.mark, f.warning) = (Some(mark), warning);
        }
        ctx.request_repaint();
        if with_signature {
            // The slow part for a large program: Windows reads all of it.
            let s = explorer_sys::signature(&path).map_err(|e| e.to_string());
            found.lock().unwrap_or_else(|e| e.into_inner()).signature = Some(s);
            ctx.request_repaint();
        }
    };
    std::thread::Builder::new().name("origin".into()).spawn(work).expect("spawn origin thread");
}

/// Files worth asking about. Not folders, and not files that are only in the cloud: looking into
/// one would download it.
pub fn worth_asking(e: &Entry, path: &Path) -> bool {
    !e.is_dir && e.attrs & CLOUD_ATTRS == 0 && path.is_absolute() && !path.starts_with(explorer_core::SHELL)
}

/// Whether the menu may check the signature by itself. Windows reads the whole file for that, so
/// only a file of ordinary size on a disk in this PC: a right-click must not pull an installer over
/// the network. The window checks any file, because there somebody asked.
pub fn quick_to_check(path: &Path, size: u64, drives: &[Drive]) -> bool {
    const MOST: u64 = 256 << 20;
    size <= MOST && drives.iter().any(|d| d.kind == DriveKind::Fixed && path.starts_with(&d.root))
}

/// The open window.
pub struct OriginDialog {
    path: PathBuf,
    program: bool,
    found: Arc<Mutex<Origin>>,
}

impl OriginDialog {
    pub fn new(path: PathBuf, ctx: &egui::Context) -> Self {
        let program = path.extension().is_some_and(|e| can_be_signed(&e.to_string_lossy()));
        let found = Arc::new(Mutex::new(Origin::default()));
        look(path.clone(), program, found.clone(), ctx.clone());
        Self { path, program, found }
    }

    /// Draws the window; `false` once it is closed.
    pub fn show(&mut self, ui: &Ui) -> bool {
        let mut close = false;
        let found = copy(&self.found);
        let modal = egui::Modal::new(egui::Id::new("origin")).show(ui.ctx(), |ui| {
            ui.set_width(460.0);
            ui.heading("Where is this from?");
            ui.add_space(4.0);
            // The whole name: Windows may be set to hide the ending.
            let name = self.path.file_name().unwrap_or_default().to_string_lossy();
            ui.add(egui::Label::new(name.as_ref()).truncate()).on_hover_text(self.path.display().to_string());
            ui.add_space(8.0);
            if let Some(w) = &found.warning {
                ui.colored_label(ui.visuals().error_fg_color, w);
                ui.add_space(8.0);
            }
            let rows = rows(&found, self.program);
            egui::Grid::new("origin-rows").num_columns(2).spacing([16.0, 6.0]).show(ui, |ui| {
                for (label, value) in &rows {
                    ui.label(RichText::new(*label).weak());
                    match value {
                        Some(v) => {
                            ui.add(egui::Label::new(v).truncate()).on_hover_text(v);
                        }
                        None => {
                            ui.spinner();
                        }
                    }
                    ui.end_row();
                }
            });
            if let Some(text) = hint(&found) {
                ui.add_space(8.0);
                ui.label(text);
            }
            ui.add_space(8.0);
            ui.label(RichText::new("Read from the file on this PC. Nothing was sent anywhere.").weak());
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                close = ui.button("Close").clicked();
                if let Some(url) = found.mark.as_ref().and_then(|m| m.url.as_ref().or(m.page.as_ref()))
                    && ui.button("Copy address").clicked()
                {
                    ui.ctx().copy_text(url.clone());
                }
            });
        });
        !close && !modal.should_close()
    }
}

/// What to do about a signature that says neither yes nor no.
fn hint(found: &Origin) -> Option<&'static str> {
    matches!(found.signature, Some(Ok(Signature::Unconfirmed(_)))).then_some(
        "Anybody can make a signature like this, but Windows may also just not know an honest maker yet. \
         Properties > Digital Signatures > Details lets Windows look it up.",
    )
}

/// The table in the window; `None` as a value is still being found out.
fn rows(found: &Origin, program: bool) -> Vec<(&'static str, Option<String>)> {
    let mut rows = Vec::new();
    match &found.mark {
        None => rows.push(("Downloaded from", None)),
        Some(m) => {
            if let Some(u) = &m.url {
                rows.push(("Downloaded from", Some(u.clone())));
            }
            if let Some(p) = &m.page {
                rows.push(("Linked on", Some(p.clone())));
            }
            if m.url.is_none() && m.page.is_none() {
                let text = if m.downloaded() {
                    "The internet; the app that saved it didn't note where"
                } else {
                    "No download mark on it"
                };
                rows.push(("Downloaded from", Some(text.to_owned())));
            }
        }
    }
    if program {
        let text = found.signature.as_ref().map(|s| match s {
            Ok(s) => s.line(),
            Err(e) => format!("Windows could not tell: {e}"),
        });
        rows.push(("Signature", text));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin(mark: &str, warning: Option<&str>, signature: Option<Signature>) -> Origin {
        Origin { mark: Some(Mark::parse(mark)), warning: warning.map(str::to_owned), signature: signature.map(Ok) }
    }

    #[test]
    fn the_menu_says_the_most_important_thing() {
        let web = "ZoneId=3\nHostUrl=https://a.vn/x";
        let signed = || Some(Signature::Signed("A".into()));
        assert_eq!(Origin::default().line(true), None);
        assert_eq!(origin("", None, None).line(false), None);
        assert_eq!(origin(web, None, None).line(true), Some(("From a.vn".into(), false)));
        assert_eq!(origin(web, None, signed()).line(true), Some(("Signed by A. From a.vn".into(), false)));
        assert_eq!(origin("", None, signed()).line(true), Some(("Signed by A".into(), false)));
        assert_eq!(origin(web, Some("Look out"), signed()).line(true), Some(("Look out".into(), true)));
        assert!(origin(web, None, Some(Signature::Changed)).line(true).is_some_and(|(_, bad)| bad));
    }

    #[test]
    fn a_right_click_reads_no_large_or_distant_file() {
        let drive = |root: &str, kind| Drive { root: root.into(), label: String::new(), kind, total: 0, free: 0 };
        let drives = [drive("/disk", DriveKind::Fixed), drive("/share", DriveKind::Network)];
        assert!(quick_to_check(Path::new("/disk/a/setup.exe"), 90 << 20, &drives));
        assert!(!quick_to_check(Path::new("/disk/a/setup.exe"), 1 << 30, &drives));
        assert!(!quick_to_check(Path::new("/share/a/setup.exe"), 1, &drives));
        // A server's folder, which is on none of the drives.
        assert!(!quick_to_check(Path::new("//server/a/setup.exe"), 1, &drives));
    }

    /// A home-made certificate that names Microsoft can't pass for Microsoft's: the doubt comes
    /// first, before the site too. It is no warning, since a real one can look the same.
    #[test]
    fn a_signer_that_cannot_be_confirmed() {
        let web = "ZoneId=3\nHostUrl=https://a.vn/x";
        let fake = origin(web, None, Some(Signature::Unconfirmed("Microsoft Corporation".into())));
        let (text, bad) = fake.line(true).unwrap();
        assert!(!bad && text.starts_with("This PC can't confirm who signed it"), "{text}");
        assert!(hint(&fake).is_some_and(|t| t.contains("Digital Signatures")));
        assert_eq!(hint(&origin(web, None, Some(Signature::Signed("A".into())))), None);
    }

    #[test]
    fn the_window_tells_what_is_missing() {
        assert_eq!(rows(&Origin::default(), true), [("Downloaded from", None), ("Signature", None)]);
        let plain = rows(&origin("", None, None), false);
        assert_eq!(plain, [("Downloaded from", Some("No download mark on it".to_owned()))]);
        let both = rows(&origin("ZoneId=3\nHostUrl=https://f.vn/x\nReferrerUrl=https://a.vn/", None, None), false);
        assert_eq!(both.iter().map(|r| r.0).collect::<Vec<_>>(), ["Downloaded from", "Linked on"]);
    }

    #[test]
    fn files_only_in_the_cloud_stay_there() {
        use explorer_core::attr;
        let here = |attrs| Entry { name: "a.pdf".into(), attrs, ..Entry::default() };
        let path = std::env::temp_dir().join("a.pdf");
        assert!(worth_asking(&here(attr::ARCHIVE), &path));
        assert!(!worth_asking(&here(attr::ARCHIVE | 0x40_0000), &path));
        assert!(!worth_asking(&here(attr::OFFLINE), &path));
        assert!(!worth_asking(&Entry { is_dir: true, ..here(0) }, &path));
    }
}
