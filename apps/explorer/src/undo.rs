//! Undo / Redo (Ctrl+Z / Ctrl+Y) for what this window did: rename, new folder, move, copy and
//! delete to the Recycle Bin. Permanent deletes can't be undone, as in Explorer.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use explorer_sys::{CopyMark, FileOp, nothing_only_in, shell_still_has, written_since};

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
    Recycled(Vec<Recycled>),
}

/// An item this window sent to the Recycle Bin.
#[derive(Clone, Debug, PartialEq)]
pub struct Recycled {
    pub from: PathBuf,
    /// The bin's own file for it: others deleted from the same path may be there too. `None`: it is
    /// not in the bin, as on a network drive, which has none.
    bin: Option<PathBuf>,
}

/// A copy this window made.
#[derive(Clone, Debug, PartialEq)]
pub struct Copied {
    pub from: PathBuf,
    pub to: PathBuf,
    /// What `to` was when it was made. `None`: not certain, so Ctrl+Z leaves it.
    mark: Option<CopyMark>,
    /// The archive it came out of, as that was then.
    archive: Option<(PathBuf, CopyMark)>,
}

impl Copied {
    /// Call as soon as the copying, which began at `since`, is over, off the UI thread.
    pub fn new((from, to): (PathBuf, PathBuf), since: SystemTime) -> Self {
        // What is in an archive or on a phone can't be compared, but what was written since then did not
        // come from there.
        let source = on_disk(&from).then_some(&*from);
        let untouched = source.is_some() || written_since(&to, since).is_ok_and(|w| !w);
        let mark = untouched.then(|| CopyMark::of(&to, source).ok()).flatten();
        let archive = explorer_core::archive_of(&from).and_then(|a| CopyMark::of(&a, None).ok().map(|m| (a, m)));
        Self { from, to, mark, archive }
    }

    /// Nobody worked on the copy since, and all that is in it is still where it came from.
    fn is_spare(&self) -> bool {
        self.mark.is_some_and(|m| m.still_fits(&self.to)) && self.original_has_it()
    }

    fn original_has_it(&self) -> bool {
        if on_disk(&self.from) {
            return nothing_only_in(&self.to, &self.from);
        }
        match &self.archive {
            Some((a, m)) => m.still_fits(a),
            None if explorer_core::archive_of(&self.from).is_some() => false,
            // On a phone.
            None => shell_still_has(&self.to, &self.from),
        }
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
    /// These are gone for good, and with them the steps that made or moved them.
    Deleted(Vec<PathBuf>),
    Undo(Undoable),
    /// Ctrl+Y did it again: this can be taken back, and the steps after it can still be redone.
    Redone(Undoable),
    /// Ctrl+Z was to take back the first and took back the second: that is what Ctrl+Y can do again.
    Undone(Undoable, Option<Undoable>),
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
/// `since`: when it began.
pub fn record(
    op: FileOp,
    sources: &[PathBuf],
    dest: Option<&Path>,
    pre_existing: &[bool],
    renamed: Vec<(PathBuf, PathBuf)>,
    since: SystemTime,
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
            Undoable::Copied(made().chain(renamed).map(|c| Copied::new(c, since)).collect())
        }
        FileOp::Move => Undoable::Moved(made().filter(|(s, _)| !s.exists()).collect()),
        FileOp::Recycle => {
            let gone: Vec<PathBuf> = sources.iter().filter(|s| !s.exists()).cloned().collect();
            let bin = explorer_sys::just_recycled(&gone, since);
            Undoable::Recycled(gone.into_iter().zip(bin).map(|(from, bin)| Recycled { from, bin }).collect())
        }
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

/// Windows doesn't tell "A.HTM" from "a.htm".
fn lower(p: &Path) -> String {
    p.to_string_lossy().to_lowercase()
}

/// Takes out of `steps` what became of `gone`, deleted for good: another item may get the same path,
/// and is nothing those steps could take back.
fn forget(steps: &mut Vec<Undoable>, gone: &[PathBuf]) {
    let mut gone: BTreeSet<PathBuf> = gone.iter().map(|p| lower(p).into()).collect();
    if gone.is_empty() {
        return;
    }
    // In the bin when the folder they were in went.
    let mut safe = BTreeSet::new();
    // In the order of paths, what is in a folder comes right after it.
    let take = |set: &mut BTreeSet<PathBuf>, top: &Path| {
        let all: Vec<PathBuf> = set.range(top.to_path_buf()..).take_while(|p| p.starts_with(top)).cloned().collect();
        for p in &all {
            set.remove(p);
        }
        all
    };
    let covers = |set: &BTreeSet<PathBuf>, p: &Path| p.ancestors().any(|a| set.contains(a));
    // From the last step back, `gone` and `safe` are where those items were at that time.
    for step in steps.iter_mut().rev() {
        // Whether `to` is one of them or in one. `from` is where it was before; `None`: it was nowhere.
        let mut went = |from: Option<&Path>, to: &Path| {
            let to = PathBuf::from(lower(to));
            let lost = covers(&gone, &to) && !covers(&safe, &to);
            let (now_gone, now_safe) = (take(&mut gone, &to), take(&mut safe, &to));
            if let Some(from) = from.map(|p| PathBuf::from(lower(p))) {
                // What is at `from` now came there later.
                take(&mut gone, &from);
                take(&mut safe, &from);
                let before = |p: PathBuf| match p.strip_prefix(&to) {
                    Ok(rest) if !rest.as_os_str().is_empty() => from.join(rest),
                    _ => from.clone(),
                };
                gone.extend(now_gone.into_iter().map(before));
                if lost {
                    gone.insert(from);
                } else {
                    safe.extend(now_safe.into_iter().map(before));
                }
            }
            lost
        };
        match step {
            Undoable::Rename { from, to } => {
                if went(Some(from), to) {
                    *step = Undoable::Renames(Vec::new());
                }
            }
            Undoable::Renames(v) => {
                let keep: Vec<bool> = v.iter().rev().map(|(f, t)| !went(Some(f), t)).collect();
                let mut keep = keep.into_iter().rev();
                v.retain(|_| keep.next().unwrap_or(true));
            }
            Undoable::Moved(v) => v.retain(|(f, t)| !went(Some(f), t)),
            Undoable::NewFolder(p) => {
                if went(None, p) {
                    *step = Undoable::Renames(Vec::new());
                }
            }
            Undoable::Copied(v) => v.retain(|c| !went(None, &c.to)),
            // That was an item before this one.
            Undoable::Recycled(v) => {
                for r in v {
                    let from = PathBuf::from(lower(&r.from));
                    if !gone.remove(&from) && r.bin.is_some() && covers(&gone, &from) {
                        safe.insert(from);
                    }
                }
            }
        }
    }
    steps.retain(|s| match s {
        Undoable::Renames(v) | Undoable::Moved(v) => !v.is_empty(),
        Undoable::Copied(v) => !v.is_empty(),
        _ => true,
    });
}

/// What Windows takes along unasked: a saved web page "page.htm" and its folder "page_files" belong
/// together ("-Dateien", "_fichiers" and so on in other languages). Not what is in `dest` already.
fn companions(sources: &[PathBuf], dest: Option<&Path>) -> Vec<PathBuf> {
    const PAGES: [&str; 2] = ["htm", "html"];
    let ends = |c: char| matches!(c, '_' | '-' | '.');
    let chosen: HashSet<String> = sources.iter().map(|p| lower(p)).collect();
    // Each folder is read once, however many pages of it are taken.
    let mut pages: HashMap<&Path, HashSet<&str>> = HashMap::new();
    let mut found: Vec<PathBuf> = Vec::new();
    for s in sources {
        let (Some(dir), Some(name)) = (s.parent(), s.file_name().and_then(|n| n.to_str())) else { continue };
        if let Some((page, ext)) = name.rsplit_once('.')
            && PAGES.iter().any(|e| ext.eq_ignore_ascii_case(e))
        {
            pages.entry(dir).or_default().insert(page);
        }
        if let Some((page, _)) = name.rsplit_once(ends)
            && s.is_dir()
        {
            found.extend(PAGES.iter().map(|e| dir.join(format!("{page}.{e}"))).filter(|p| p.is_file()));
        }
    }
    for (dir, pages) in pages {
        let Ok(all) = std::fs::read_dir(dir) else { continue };
        for e in all.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())) {
            let name = e.file_name();
            if name.to_str().and_then(|n| n.rsplit_once(ends)).is_some_and(|(page, _)| pages.contains(page)) {
                found.push(e.path());
            }
        }
    }
    let there = |p: &PathBuf| dest.zip(p.file_name()).is_some_and(|(d, n)| d.join(n).exists());
    found.retain(|p| !chosen.contains(&lower(p)) && !there(p));
    found.sort();
    found.dedup_by_key(|p| lower(p));
    found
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
            // Answered with No.
            After::Deleted(gone) if gone.is_empty() => {}
            After::Deleted(gone) => {
                forget(&mut self.undo_stack, &gone);
                self.redo_stack.clear();
            }
            After::Undo(u) => self.push_undo(u),
            After::Redone(u) => {
                self.forget_unbinned(&u);
                self.undo_stack.push(u);
            }
            // Not if something newer was done meanwhile: that emptied the steps to do again.
            After::Undone(asked, done) => {
                if self.redo_stack.last() == Some(&asked) {
                    self.redo_stack.pop();
                    self.redo_stack.extend(done);
                }
            }
            After::Lost => {
                self.undo_stack.clear();
                self.redo_stack.clear();
            }
        }
    }

    pub fn push_undo(&mut self, u: Undoable) {
        self.forget_unbinned(&u);
        self.undo_stack.push(u);
        if self.undo_stack.len() > DEPTH {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
    }

    /// "Delete" where there is no bin is for good.
    fn forget_unbinned(&mut self, u: &Undoable) {
        if let Undoable::Recycled(v) = u {
            let gone: Vec<PathBuf> = v.iter().filter(|r| r.bin.is_none()).map(|r| r.from.clone()).collect();
            forget(&mut self.undo_stack, &gone);
        }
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
                // Copies report later which of them were taken back.
                self.redo_stack.push(u);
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
                // Something was put in it since. That is not this step's to take away, least of all a
                // copy that Ctrl+Z has just left there.
                Err(_) if std::fs::read_dir(p).is_ok_and(|mut left| left.next().is_some()) => {
                    Err(std::io::Error::other("it is not empty"))
                }
                Err(e) => Err(e),
            },
            (Undoable::NewFolder(p), false) => std::fs::create_dir(p),
            (Undoable::Moved(pairs), true) => {
                for (dir, srcs) in by_parent(pairs.iter().map(|(s, t)| (t.clone(), s.clone()))) {
                    self.in_background(move || {
                        let r = made_again(&dir).and_then(|()| {
                            explorer_sys::file_op_only(FileOp::Move, &srcs, Some(&dir), &mut Vec::new())
                        });
                        (String::new(), r, After::Keep)
                    });
                }
                Ok(())
            }
            (Undoable::Moved(pairs), false) => {
                for (dir, srcs) in by_parent(pairs.iter().cloned()) {
                    self.redo_op(FileOp::Move, srcs, Some(dir));
                }
                Ok(())
            }
            (Undoable::Copied(copies), true) => {
                let copies = copies.clone();
                self.in_background(move || {
                    take_back(copies, |spare| explorer_sys::file_op_only(FileOp::Recycle, spare, None, &mut Vec::new()))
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
                        self.redo_op(FileOp::Copy, srcs, Some(dir));
                    }
                }
                Ok(())
            }
            (Undoable::Recycled(gone), true) => {
                let items = explorer_sys::recycle_bin_items();
                let mut missing = Vec::new();
                for r in gone {
                    match items.iter().find(|i| r.bin.as_ref() == Some(&i.data)) {
                        Some(it) => explorer_sys::restore(it)?,
                        None => missing.push(r.from.clone()),
                    }
                }
                if !missing.is_empty() {
                    forget(&mut self.undo_stack, &missing);
                    let missing = missing.len();
                    return Err(std::io::Error::other(format!("{missing} item(s) are no longer in the Recycle Bin")));
                }
                Ok(())
            }
            (Undoable::Recycled(gone), false) => {
                let paths = gone.iter().map(|r| r.from.clone()).collect();
                self.redo_op(FileOp::Recycle, paths, None);
                Ok(())
            }
        }
    }

    /// Runs `op` in the background, says `desc` when it is done, and keeps it for Ctrl+Z.
    pub fn run_recorded_op(&mut self, op: FileOp, sources: Vec<PathBuf>, dest: Option<PathBuf>, desc: String) {
        self.file_op(op, sources, dest, desc, false);
    }

    /// The same for Ctrl+Y: with what was recorded and nothing else.
    fn redo_op(&mut self, op: FileOp, sources: Vec<PathBuf>, dest: Option<PathBuf>) {
        self.file_op(op, sources, dest, String::new(), true);
    }

    fn file_op(&mut self, op: FileOp, sources: Vec<PathBuf>, dest: Option<PathBuf>, desc: String, redo: bool) {
        self.in_background(move || {
            let left = |p: &&PathBuf| std::fs::symlink_metadata(p).is_err();
            let since = SystemTime::now();
            let pre = snapshot_targets(&sources, dest.as_deref());
            let along = if redo { Vec::new() } else { companions(&sources, dest.as_deref()) };
            let missing = sources.iter().filter(left).count();
            let mut renamed = Vec::new();
            let run = if redo { explorer_sys::file_op_only } else { explorer_sys::file_op };
            let ready = if redo { dest.as_deref().map_or(Ok(()), made_again) } else { Ok(()) };
            let r = ready.and_then(|()| run(op, &sources, dest.as_deref(), &mut renamed));
            let gone = sources.iter().filter(left).count();
            // Skip in the Replace dialog still reports success: say what actually happened.
            let desc = if op == FileOp::Move && matches!(r, Ok(true)) && gone < sources.len() && !desc.is_empty() {
                crate::dnd::moved_text(gone, sources.len())
            } else {
                desc
            };
            // Recorded even when cancelled part-way: whatever was done can be undone.
            let pre = pre.into_iter().chain(along.iter().map(|_| false)).collect::<Vec<_>>();
            let all = [&sources[..], &along].concat();
            let rec = if r.is_ok() { record(op, &all, dest.as_deref(), &pre, renamed, since) } else { None };
            let after = match op {
                FileOp::Delete => After::Deleted(all.into_iter().filter(|p| left(&p)).collect()),
                // Moved to where it is.
                FileOp::Move if sources.iter().all(|p| p.parent() == dest.as_deref()) => After::Keep,
                // Nothing left its place: nothing to take back. A folder may have been moved in part.
                FileOp::Move | FileOp::Recycle if gone == missing && !sources.iter().any(|p| p.is_dir()) => After::Keep,
                FileOp::Recycle if gone == missing && r.is_ok() => After::Keep,
                _ => After::of(rec),
            };
            (desc, r, if redo { after.again() } else { after })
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
    let asked = Undoable::Copied(copies.clone());
    let there = |c: &Copied| std::fs::symlink_metadata(&c.to).is_ok();
    let (spare, kept): (Vec<_>, Vec<_>) = copies.into_iter().filter(there).partition(Copied::is_spare);
    let paths: Vec<PathBuf> = spare.iter().map(|c| c.to.clone()).collect();
    let r = if paths.is_empty() { Ok(true) } else { recycle(&paths) };
    let gone: Vec<Copied> = spare.into_iter().filter(|c| !there(c)).collect();
    let desc = match &kept[..] {
        [] => String::new(),
        [c] => {
            let name = c.to.file_name().unwrap_or_default().to_string_lossy().into_owned();
            format!("Undo Copy: kept \"{name}\", it or its original was changed or deleted since")
        }
        _ => format!("Undo Copy: kept {} items, they or their originals were changed or deleted since", kept.len()),
    };
    (desc, r, After::Undone(asked, (!gone.is_empty()).then_some(Undoable::Copied(gone))))
}

/// The folder things go back to may be gone by now, and Windows would give a single item its name.
fn made_again(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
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
        let now = SystemTime::now();
        let made = |v: &[(&PathBuf, PathBuf)]| {
            Some(Undoable::Copied(v.iter().map(|(s, t)| Copied::new((s.to_path_buf(), t.clone()), now)).collect()))
        };
        let pre = snapshot_targets(&sources, Some(&dst));
        assert_eq!(pre, [false, true]);
        // Pretend the copy ran: a was copied, b replaced the existing one.
        std::fs::copy(&a, dst.join("a.txt")).unwrap();
        assert_eq!(record(FileOp::Copy, &sources, Some(&dst), &pre, Vec::new(), now), made(&[(&a, dst.join("a.txt"))]));
        // Copied into their own folder: only the copies, by the names Windows gave them.
        let pre = snapshot_targets(&sources, Some(&src));
        assert_eq!(record(FileOp::Copy, &sources, Some(&src), &pre, Vec::new(), now), None);
        let named = src.join("a - Copy.txt");
        std::fs::copy(&a, &named).unwrap();
        let renamed = vec![(a.clone(), named.clone()), (b.clone(), src.join("never made.txt"))];
        assert_eq!(record(FileOp::Copy, &sources, Some(&src), &pre, renamed, now), made(&[(&a, named)]));
        // Nothing moved (sources still exist): nothing to undo.
        assert_eq!(record(FileOp::Move, &sources, Some(&dst), &pre, Vec::new(), now), None);
        assert_eq!(record(FileOp::Delete, &sources, None, &pre, Vec::new(), now), None);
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
                Copied::new((p(&format!("{n}.txt")), p(&format!("{n} - Copy.txt"))), SystemTime::now())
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
        let (all, done) = (Undoable::Copied(copies.clone()), Undoable::Copied(vec![copies[0].clone()]));
        assert_eq!(after, After::Undone(all, Some(done)));
        assert_eq!(std::fs::read_to_string(p("edited - Copy.txt")).unwrap(), "my work");
        assert!(["spare.txt", "edited.txt", "lone - Copy.txt", "thrown away.txt"].iter().all(|n| p(n).exists()));
        // Nothing of ours is left there.
        let (desc, r, after) = take_back(copies[1..3].to_vec(), |_| panic!("nothing to take away"));
        assert!(r.unwrap() && !desc.is_empty() && matches!(after, After::Undone(_, None)));
        // The original under the copy's name is still the original.
        write("spare - Copy.txt", "spare");
        let again = vec![Copied::new((p("spare.txt"), p("spare - Copy.txt")), SystemTime::now())];
        std::fs::remove_file(p("spare - Copy.txt")).unwrap();
        std::fs::rename(p("spare.txt"), p("spare - Copy.txt")).unwrap();
        write("spare.txt", "spare");
        assert!(matches!(take_back(again, |_| panic!("the original")).2, After::Undone(_, None)));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// The folder it was copied from is still there, but not all that was in it.
    #[test]
    fn a_copy_with_the_last_of_a_file_stays() {
        let d = std::env::temp_dir().join(format!("oxi-last-one-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (a, b) = (d.join("a"), d.join("a - Copy"));
        for dir in [&a, &b] {
            std::fs::create_dir_all(dir).unwrap();
            for f in ["1.txt", "2.txt"] {
                std::fs::write(dir.join(f), f).unwrap();
                let time = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
                std::fs::File::options().write(true).open(dir.join(f)).unwrap().set_modified(time).unwrap();
            }
        }
        let copies = vec![Copied::new((a.clone(), b.clone()), SystemTime::now())];
        assert!(copies[0].is_spare());
        std::fs::remove_file(a.join("2.txt")).unwrap();
        let (desc, ..) = take_back(copies.clone(), |_| panic!("the last one"));
        assert!(desc.contains("kept \"a - Copy\""), "{desc}");
        std::fs::remove_file(a.join("1.txt")).unwrap();
        assert!(take_back(copies, |_| panic!("the last one")).1.unwrap());
        assert!(b.join("1.txt").exists() && b.join("2.txt").exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Out of a zip file: spare while that is as it was, and nobody wrote in the copy meanwhile.
    #[test]
    fn a_copy_out_of_an_archive_needs_the_archive() {
        let d = std::env::temp_dir().join(format!("oxi-out-of-zip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let (zip, out) = (d.join("a.zip"), d.join("x.txt"));
        let old = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let write = |p: &Path, text: &str| {
            std::fs::write(p, text).unwrap();
            std::fs::File::options().write(true).open(p).unwrap().set_modified(old).unwrap();
        };
        write(&zip, "a zip file");
        write(&out, "x");
        let from = explorer_core::shell_path(&zip.join("x.txt").to_string_lossy());
        // Only Windows' paths lead into archives.
        if explorer_core::archive_of(&from).is_some() {
            let since = SystemTime::now();
            let made = || Copied::new((from.clone(), out.clone()), since);
            let copy = made();
            assert!(copy.is_spare());
            std::fs::write(&zip, "another zip file").unwrap();
            assert!(!copy.is_spare());
            std::fs::remove_file(&zip).unwrap();
            assert!(!copy.is_spare() && !made().is_spare());
            write(&zip, "a zip file");
            assert!(made().is_spare());
            std::fs::write(&out, "my own work").unwrap();
            assert!(!made().is_spare());
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn what_came_along_with_a_web_page_is_recorded() {
        let d = std::env::temp_dir().join(format!("oxi-along-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (src, dst) = (d.join("src"), d.join("dst"));
        std::fs::create_dir_all(src.join("page_files")).unwrap();
        for other in ["pager_files", "page", "page_taken"] {
            std::fs::create_dir(src.join(other)).unwrap();
        }
        std::fs::create_dir_all(dst.join("page_taken")).unwrap();
        for f in ["page.htm", "page.txt", "page_notes.txt"] {
            std::fs::write(src.join(f), f).unwrap();
        }
        let of = |names: &[&str]| companions(&names.iter().map(|n| src.join(n)).collect::<Vec<_>>(), Some(&dst));
        assert_eq!(of(&["page.htm"]), [src.join("page_files")]);
        assert_eq!(of(&["page_files"]), [src.join("page.htm")]);
        assert!(of(&["page.htm", "page_files"]).is_empty() && of(&["page.txt", "page", "pager_files"]).is_empty());
        // Windows doesn't tell one from the other.
        std::fs::write(src.join("Index.HTM"), "").unwrap();
        std::fs::create_dir(src.join("Index_files")).unwrap();
        assert!(of(&["Index.HTM", "Index_files"]).is_empty());
        // To the bin goes all of it.
        let of = companions(&[src.join("page.htm")], None);
        assert_eq!(of, [src.join("page_files"), src.join("page_taken")]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Deleted for good, then another item gets the same path: the older steps are not about that one.
    #[test]
    fn steps_of_a_deleted_item_are_forgotten() {
        let p = |s: &str| PathBuf::from(s);
        let pair = |f: &str, t: &str| (p(f), p(t));
        let rename = |f: &str, t: &str| Undoable::Rename { from: p(f), to: p(t) };
        let binned = |f: &str| Undoable::Recycled(vec![Recycled { from: p(f), bin: Some(p("/bin/1")) }]);
        let after = |steps: &[Undoable], gone: &str| {
            let mut left = steps.to_vec();
            forget(&mut left, &[p(gone)]);
            left
        };
        // All it went through, and nothing of the others.
        let steps = [
            rename("/in/a", "/in/b"),
            rename("/in/x", "/in/y"),
            Undoable::Moved(vec![pair("/in/b", "/out/b"), pair("/in/c", "/out/c")]),
            rename("/out/b", "/out/B2"),
        ];
        assert_eq!(after(&steps, "/out/b2"), [steps[1].clone(), Undoable::Moved(vec![pair("/in/c", "/out/c")])]);
        // Another item, at a place that one has left.
        assert_eq!(after(&steps, "/in/b"), steps);
        assert_eq!(after(&steps, "/out/bb"), steps);
        // With the folder goes what was put in it, also under the folder's older name.
        let steps = [
            Undoable::NewFolder(p("/new")),
            Undoable::Moved(vec![pair("/a", "/new/a"), pair("/b", "/else/b")]),
            rename("/new", "/album"),
        ];
        assert_eq!(after(&steps, "/album"), [Undoable::Moved(vec![pair("/b", "/else/b")])]);
        assert_eq!(
            after(&steps, "/album/a"),
            [steps[0].clone(), Undoable::Moved(vec![pair("/b", "/else/b")]), steps[2].clone()]
        );
        // The item in the bin is another one than the one deleted later.
        let steps = [rename("/a", "/b"), binned("/b"), Undoable::NewFolder(p("/b"))];
        assert_eq!(after(&steps, "/b"), steps[..2]);
        // In the bin before its folder went: it can come back, and then go back where it was.
        let moved = |n: &str| Undoable::Moved(vec![(p("/d").join(n), p("/f").join(n))]);
        let steps = [rename("/old", "/new"), moved("x"), moved("y"), binned("/f/x")];
        assert_eq!(after(&steps, "/f"), [&steps[..2], &steps[3..]].concat());
        // Thousands at once take no time.
        let many = |f: &str| (0..20_000).map(|i| p(&format!("{f}/{i}.jpg"))).collect::<Vec<_>>();
        let mut steps = vec![Undoable::Moved(many("/camera").into_iter().zip(many("/photos")).collect())];
        let start = std::time::Instant::now();
        forget(&mut steps, &many("/photos"));
        assert!(steps.is_empty() && start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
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
