//! Undo / Redo (Ctrl+Z / Ctrl+Y) for what this window did: rename, new folder, move, copy and
//! delete to the Recycle Bin. Permanent deletes can't be undone, as in Explorer.

use std::path::{Path, PathBuf};

use explorer_sys::{CopyMark, FileOp};

use crate::{App, Msg};

/// Records kept; older ones are dropped.
const DEPTH: usize = 50;
pub const WAIT: &str = "Wait until the running operation is done";

#[derive(Clone, Debug, PartialEq)]
pub enum Undoable {
    Rename {
        from: PathBuf,
        to: PathBuf,
    },
    /// A batch rename: (from, to) for each item.
    Renames(Vec<(PathBuf, PathBuf)>),
    NewFolder(PathBuf),
    /// (where it was, where it went)
    Moved(Vec<(PathBuf, PathBuf)>),
    Copied(Vec<Copied>),
    /// Original paths now in the Recycle Bin.
    Recycled(Vec<PathBuf>),
}

/// A copy this window made.
#[derive(Clone, Debug, PartialEq)]
pub struct Copied {
    pub from: PathBuf,
    pub to: PathBuf,
    /// What `to` was when it was made. `None`: not certain, so Ctrl+Z leaves it.
    mark: Option<CopyMark>,
}

impl Copied {
    /// Call as soon as the copying is over, off the UI thread.
    pub fn new((from, to): (PathBuf, PathBuf)) -> Self {
        let mark = CopyMark::of(&to, on_disk(&from).then_some(&from)).ok();
        Self { from, to, mark }
    }

    /// Nobody worked on the copy since, and it is not the only one left.
    fn is_spare(&self) -> bool {
        let original = !on_disk(&self.from) || std::fs::symlink_metadata(&self.from).is_ok();
        original && self.mark.is_some_and(|m| m.still_fits(&self.to))
    }
}

/// Not in an archive or on a phone.
fn on_disk(p: &Path) -> bool {
    !p.starts_with(explorer_core::SHELL)
}

/// What a finished operation means for Ctrl+Z.
#[derive(Clone, Debug, PartialEq)]
pub enum After {
    /// Nothing changed: the steps recorded so far stay.
    Keep,
    Undo(Undoable),
    /// Ctrl+Y did it again: this can be taken back, and the steps after it can still be redone.
    Redone(Undoable),
    /// Ctrl+Z took this back: Ctrl+Y can do it again.
    Undone(Undoable),
    /// It changed, or may have changed, something that can't be taken back (files replaced, copied
    /// under another name, stopped by an error). The older steps go too: Ctrl+Z right after it would
    /// take back one of those instead.
    Lost,
}

impl After {
    /// After an operation that left `rec`.
    pub fn of(rec: Option<Undoable>) -> Self {
        rec.map_or(Self::Lost, Self::Undo)
    }

    /// The same for Ctrl+Y.
    fn again(self) -> Self {
        match self {
            Self::Undo(u) => Self::Redone(u),
            other => other,
        }
    }
}

impl Undoable {
    pub fn label(&self) -> String {
        let n = |k: usize| if k == 1 { String::new() } else { format!(" {k} items") };
        match self {
            Undoable::Rename { .. } => "Rename".into(),
            Undoable::Renames(v) => format!("Rename{}", n(v.len())),
            Undoable::NewFolder(_) => "New folder".into(),
            Undoable::Moved(v) => format!("Move{}", n(v.len())),
            Undoable::Copied(v) => format!("Copy{}", n(v.len())),
            Undoable::Recycled(v) => format!("Delete{}", n(v.len())),
        }
    }
}

/// What a finished copy/move/recycle did, worked out from what existed before and after.
/// Items that replaced or were renamed around an existing target are left out: they can't be
/// put back exactly. `renamed`: copies that got another name, as `explorer_sys::file_op` gives them.
pub fn record(
    op: FileOp,
    sources: &[PathBuf],
    dest: Option<&Path>,
    pre_existing: &[bool],
    renamed: Vec<(PathBuf, PathBuf)>,
) -> Option<Undoable> {
    let target = |s: &PathBuf| dest.and_then(|d| s.file_name().map(|n| d.join(n)));
    let made = || {
        sources
            .iter()
            .zip(pre_existing)
            .filter_map(|(s, &pre)| target(s).filter(|t| !pre && t.exists()).map(|t| (s.clone(), t)))
    };
    let rec = match op {
        FileOp::Copy => {
            let renamed = renamed.into_iter().filter(|(_, t)| t.exists());
            Undoable::Copied(made().chain(renamed).map(Copied::new).collect())
        }
        FileOp::Move => Undoable::Moved(made().filter(|(s, _)| !s.exists()).collect()),
        FileOp::Recycle => Undoable::Recycled(sources.iter().filter(|s| !s.exists()).cloned().collect()),
        FileOp::Delete => return None,
    };
    let empty = match &rec {
        Undoable::Copied(v) => v.is_empty(),
        Undoable::Moved(v) => v.is_empty(),
        Undoable::Recycled(v) => v.is_empty(),
        _ => false,
    };
    (!empty).then_some(rec)
}

/// For each source, whether its name already exists in `dest` (taken before the operation).
pub fn snapshot_targets(sources: &[PathBuf], dest: Option<&Path>) -> Vec<bool> {
    sources.iter().map(|s| dest.zip(s.file_name()).is_some_and(|(d, n)| d.join(n).exists())).collect()
}

/// Groups (from, to) moves by destination folder, for one file operation each.
fn by_parent(pairs: impl Iterator<Item = (PathBuf, PathBuf)>) -> Vec<(PathBuf, Vec<PathBuf>)> {
    let mut out: Vec<(PathBuf, Vec<PathBuf>)> = Vec::new();
    for (src, to) in pairs {
        let Some(dir) = to.parent().map(Path::to_path_buf) else { continue };
        match out.iter_mut().find(|(d, _)| *d == dir) {
            Some((_, v)) => v.push(src),
            None => out.push((dir, vec![src])),
        }
    }
    out
}

impl App {
    pub fn after_op(&mut self, a: After) {
        match a {
            After::Keep => {}
            After::Undo(u) => self.push_undo(u),
            After::Redone(u) => self.undo_stack.push(u),
            After::Undone(u) => self.redo_stack.push(u),
            After::Lost => {
                self.undo_stack.clear();
                self.redo_stack.clear();
            }
        }
    }

    pub fn push_undo(&mut self, u: Undoable) {
        self.undo_stack.push(u);
        if self.undo_stack.len() > DEPTH {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
    }

    /// After a command of Windows' own menu: most change files in ways this window can't take back.
    pub fn after_menu(&mut self, verb: &str) {
        const HARMLESS: [&str; 12] = [
            "open",
            "cut",
            "opennewwindow",
            "opennewprocess",
            "openas",
            "runas",
            "explore",
            "edit",
            "print",
            "copy",
            "copyaspath",
            "properties",
        ];
        if !HARMLESS.contains(&verb) {
            self.after_op(After::Lost);
        }
    }

    /// While an operation runs, its step isn't there yet: Ctrl+Z would take back an older one.
    fn wait_for_ops(&mut self) -> bool {
        if self.ops_running > 0 {
            self.status = Some(WAIT.into());
        }
        self.ops_running > 0
    }

    pub fn undo(&mut self) {
        if self.wait_for_ops() {
            return;
        }
        let Some(u) = self.undo_stack.pop() else {
            self.status = Some("Nothing to undo".into());
            return;
        };
        match self.apply(&u, true) {
            Ok(()) => {
                self.status = Some(format!("Undo {}", u.label()));
                // Copies report which of them were taken back.
                if !matches!(u, Undoable::Copied(_)) {
                    self.redo_stack.push(u);
                }
            }
            Err(e) => self.status = Some(format!("Could not undo {}: {e}", u.label())),
        }
        self.refresh();
    }

    pub fn redo(&mut self) {
        if self.wait_for_ops() {
            return;
        }
        let Some(u) = self.redo_stack.pop() else {
            self.status = Some("Nothing to redo".into());
            return;
        };
        match self.apply(&u, false) {
            Ok(()) => {
                self.status = Some(format!("Redo {}", u.label()));
                // The others report what they did when they are done.
                if matches!(u, Undoable::Rename { .. } | Undoable::Renames(_) | Undoable::NewFolder(_)) {
                    self.undo_stack.push(u);
                }
            }
            Err(e) => self.status = Some(format!("Could not redo {}: {e}", u.label())),
        }
        self.refresh();
    }

    /// Runs `u` backwards (`undo`) or again. Quick steps run here; file operations run in
    /// the background with Windows' own progress and confirmation.
    fn apply(&mut self, u: &Undoable, undo: bool) -> std::io::Result<()> {
        match (u, undo) {
            (Undoable::Rename { from, to }, true) => rename_no_replace(to, from),
            (Undoable::Rename { from, to }, false) => rename_no_replace(from, to),
            // Last first: one item may have taken the name another one had.
            (Undoable::Renames(pairs), true) => pairs.iter().rev().try_for_each(|(f, t)| rename_no_replace(t, f)),
            (Undoable::Renames(pairs), false) => pairs.iter().try_for_each(|(f, t)| rename_no_replace(f, t)),
            (Undoable::NewFolder(p), true) => match std::fs::remove_dir(p) {
                Ok(()) => Ok(()),
                // Something was put in it since: send it to the Recycle Bin instead.
                Err(_) => {
                    self.run_undo_op(FileOp::Recycle, vec![p.clone()], None);
                    Ok(())
                }
            },
            (Undoable::NewFolder(p), false) => std::fs::create_dir(p),
            (Undoable::Moved(pairs), true) => {
                for (dir, srcs) in by_parent(pairs.iter().map(|(s, t)| (t.clone(), s.clone()))) {
                    self.run_undo_op(FileOp::Move, srcs, Some(dir));
                }
                Ok(())
            }
            (Undoable::Moved(pairs), false) => {
                for (dir, srcs) in by_parent(pairs.iter().cloned()) {
                    self.run_op_as(FileOp::Move, srcs, Some(dir), String::new(), After::again);
                }
                Ok(())
            }
            (Undoable::Copied(copies), true) => {
                let copies = copies.clone();
                self.in_background(move || {
                    take_back(copies, |spare| explorer_sys::file_op(FileOp::Recycle, spare, None, &mut Vec::new()))
                });
                Ok(())
            }
            (Undoable::Copied(copies), false) => {
                for (dir, srcs) in by_parent(copies.iter().map(|c| (c.from.clone(), c.to.clone()))) {
                    // Out of an archive again.
                    if srcs.iter().any(|s| s.starts_with(explorer_core::SHELL)) {
                        self.run_shell_copy(String::new(), After::again, move |hwnd, made| {
                            explorer_sys::shell_copy(hwnd, &srcs, &dir, made)
                        });
                    } else {
                        self.run_op_as(FileOp::Copy, srcs, Some(dir), String::new(), After::again);
                    }
                }
                Ok(())
            }
            (Undoable::Recycled(paths), true) => {
                let items = explorer_sys::recycle_bin_items();
                let mut missing = 0;
                for p in paths {
                    // The newest deletion of that path.
                    match items.iter().filter(|i| i.original == *p).max_by_key(|i| i.deleted) {
                        Some(it) => explorer_sys::restore(it)?,
                        None => missing += 1,
                    }
                }
                if missing > 0 {
                    return Err(std::io::Error::other(format!("{missing} item(s) are no longer in the Recycle Bin")));
                }
                Ok(())
            }
            (Undoable::Recycled(paths), false) => {
                self.run_op_as(FileOp::Recycle, paths.clone(), None, String::new(), After::again);
                Ok(())
            }
        }
    }

    /// A file operation that takes a step back, so it records nothing.
    fn run_undo_op(&mut self, op: FileOp, sources: Vec<PathBuf>, dest: Option<PathBuf>) {
        self.run_op_as(op, sources, dest, String::new(), |_| After::Keep);
    }

    /// Runs `op` in the background, says `desc` when it is done, and passes what it means for Ctrl+Z
    /// through `with`.
    pub fn run_op_as(
        &mut self,
        op: FileOp,
        sources: Vec<PathBuf>,
        dest: Option<PathBuf>,
        desc: String,
        with: fn(After) -> After,
    ) {
        self.in_background(move || {
            let left = |p: &&PathBuf| std::fs::symlink_metadata(p).is_err();
            let pre = snapshot_targets(&sources, dest.as_deref());
            let missing = sources.iter().filter(left).count();
            let mut renamed = Vec::new();
            let r = explorer_sys::file_op(op, &sources, dest.as_deref(), &mut renamed);
            let gone = sources.iter().filter(left).count();
            // Skip in the Replace dialog still reports success: say what actually happened.
            let desc = if op == FileOp::Move && matches!(r, Ok(true)) && gone < sources.len() && !desc.is_empty() {
                crate::dnd::moved_text(gone, sources.len())
            } else {
                desc
            };
            // Recorded even when cancelled part-way: whatever was done can be undone.
            let rec = if r.is_ok() { record(op, &sources, dest.as_deref(), &pre, renamed) } else { None };
            let after = match op {
                FileOp::Delete => After::Keep,
                // Moved to where it is.
                FileOp::Move if sources.iter().all(|p| p.parent() == dest.as_deref()) => After::Keep,
                // Nothing left its place: nothing to take back. A folder may have been moved in part.
                FileOp::Move | FileOp::Recycle if gone == missing && !sources.iter().any(|p| p.is_dir()) => After::Keep,
                FileOp::Recycle if gone == missing && r.is_ok() => After::Keep,
                _ => After::of(rec),
            };
            (desc, r, with(after))
        });
    }

    /// Runs `work` off the UI thread. It gives what to say, how it went and what it means for Ctrl+Z.
    fn in_background(&mut self, work: impl FnOnce() -> (String, std::io::Result<bool>, After) + Send + 'static) {
        self.ops_running += 1;
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        let work = move || {
            let (desc, r, after) = work();
            let _ = tx.send(Msg::OpDone(desc, r, after));
            ctx.request_repaint();
        };
        std::thread::Builder::new().name("file-op".into()).spawn(work).expect("spawn file-op thread");
    }
}

/// Ctrl+Z for copies: `recycle` gets those that are still as they were made, never an original nor a
/// copy that was worked on since.
fn take_back(
    copies: Vec<Copied>,
    recycle: impl FnOnce(&[PathBuf]) -> std::io::Result<bool>,
) -> (String, std::io::Result<bool>, After) {
    let there = |c: &Copied| std::fs::symlink_metadata(&c.to).is_ok();
    let (spare, kept): (Vec<_>, Vec<_>) = copies.into_iter().filter(there).partition(Copied::is_spare);
    let paths: Vec<PathBuf> = spare.iter().map(|c| c.to.clone()).collect();
    let r = if paths.is_empty() { Ok(true) } else { recycle(&paths) };
    let gone: Vec<Copied> = spare.into_iter().filter(|c| !there(c)).collect();
    let desc = match &kept[..] {
        [] => String::new(),
        [c] => {
            let name = c.to.file_name().unwrap_or_default().to_string_lossy().into_owned();
            format!("Undo Copy: kept \"{name}\", it was changed since or its original is gone")
        }
        _ => format!("Undo Copy: kept {} items that were changed since or whose original is gone", kept.len()),
    };
    (desc, r, if gone.is_empty() { After::Keep } else { After::Undone(Undoable::Copied(gone)) })
}

fn rename_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    let same_item = from.to_string_lossy().eq_ignore_ascii_case(&to.to_string_lossy());
    if to.exists() && !same_item {
        return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, format!("{} exists", to.display())));
    }
    std::fs::rename(from, to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_only_what_was_made() {
        let d = std::env::temp_dir().join(format!("oxi-undo-{}", std::process::id()));
        let (src, dst) = (d.join("src"), d.join("dst"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        let (a, b) = (src.join("a.txt"), src.join("b.txt"));
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();
        std::fs::write(dst.join("b.txt"), "old").unwrap();
        let sources = vec![a.clone(), b.clone()];
        let made = |v: &[(&PathBuf, PathBuf)]| {
            Some(Undoable::Copied(v.iter().map(|(s, t)| Copied::new((s.to_path_buf(), t.clone()))).collect()))
        };
        let pre = snapshot_targets(&sources, Some(&dst));
        assert_eq!(pre, [false, true]);
        // Pretend the copy ran: a was copied, b replaced the existing one.
        std::fs::copy(&a, dst.join("a.txt")).unwrap();
        assert_eq!(record(FileOp::Copy, &sources, Some(&dst), &pre, Vec::new()), made(&[(&a, dst.join("a.txt"))]));
        // Copied into their own folder: only the copies, by the names Windows gave them.
        let pre = snapshot_targets(&sources, Some(&src));
        assert_eq!(record(FileOp::Copy, &sources, Some(&src), &pre, Vec::new()), None);
        let named = src.join("a - Copy.txt");
        std::fs::copy(&a, &named).unwrap();
        let renamed = vec![(a.clone(), named.clone()), (b.clone(), src.join("never made.txt"))];
        assert_eq!(record(FileOp::Copy, &sources, Some(&src), &pre, renamed), made(&[(&a, named)]));
        // Nothing moved (sources still exist): nothing to undo.
        assert_eq!(record(FileOp::Move, &sources, Some(&dst), &pre, Vec::new()), None);
        assert_eq!(record(FileOp::Delete, &sources, None, &pre, Vec::new()), None);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn only_untouched_copies_are_taken_back() {
        let d = std::env::temp_dir().join(format!("oxi-take-back-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let p = |n: &str| d.join(n);
        let time = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let write = |n: &str, text: &str| {
            std::fs::write(p(n), text).unwrap();
            std::fs::File::options().write(true).open(p(n)).unwrap().set_modified(time).unwrap();
        };
        let copies: Vec<Copied> = ["spare", "edited", "lone", "thrown away"]
            .iter()
            .map(|n| {
                write(&format!("{n}.txt"), n);
                write(&format!("{n} - Copy.txt"), n);
                Copied::new((p(&format!("{n}.txt")), p(&format!("{n} - Copy.txt"))))
            })
            .collect();
        std::fs::write(p("edited - Copy.txt"), "my work").unwrap();
        std::fs::remove_file(p("lone.txt")).unwrap();
        std::fs::remove_file(p("thrown away - Copy.txt")).unwrap();
        let bin = |paths: &[PathBuf]| {
            assert_eq!(paths, [p("spare - Copy.txt")]);
            paths.iter().try_for_each(std::fs::remove_file).map(|()| true)
        };
        let (desc, r, after) = take_back(copies.clone(), bin);
        assert!(r.unwrap() && desc.contains("kept 2 items"), "{desc}");
        assert_eq!(after, After::Undone(Undoable::Copied(vec![copies[0].clone()])));
        assert_eq!(std::fs::read_to_string(p("edited - Copy.txt")).unwrap(), "my work");
        assert!(["spare.txt", "edited.txt", "lone - Copy.txt", "thrown away.txt"].iter().all(|n| p(n).exists()));
        // Nothing of ours is left there.
        let (desc, r, after) = take_back(copies[1..3].to_vec(), |_| panic!("nothing to take away"));
        assert!(r.unwrap() && !desc.is_empty() && after == After::Keep);
        // The original under the copy's name is still the original.
        write("spare - Copy.txt", "spare");
        let again = vec![Copied::new((p("spare.txt"), p("spare - Copy.txt")))];
        std::fs::remove_file(p("spare - Copy.txt")).unwrap();
        std::fs::rename(p("spare.txt"), p("spare - Copy.txt")).unwrap();
        write("spare.txt", "spare");
        assert_eq!(take_back(again, |_| panic!("the original")).2, After::Keep);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn an_older_step_is_never_undone_instead() {
        let u = Undoable::NewFolder(PathBuf::from("/a"));
        assert_eq!(After::of(Some(u.clone())), After::Undo(u.clone()));
        assert_eq!(After::of(None), After::Lost);
        assert_eq!(After::of(Some(u.clone())).again(), After::Redone(u));
        // Ctrl+Y that did nothing leaves no step that would take back someone else's file.
        assert_eq!(After::of(None).again(), After::Lost);
    }

    #[test]
    fn groups_moves_by_folder() {
        let p = |s: &str| PathBuf::from(s);
        let g = by_parent([(p("/x/1"), p("/a/1")), (p("/x/2"), p("/b/2")), (p("/x/3"), p("/a/3"))].into_iter());
        assert_eq!(g, [(p("/a"), vec![p("/x/1"), p("/x/3")]), (p("/b"), vec![p("/x/2")])]);
    }
}
