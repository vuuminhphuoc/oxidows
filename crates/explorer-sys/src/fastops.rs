//! Copying, recycling and deleting many files quickly, for the common case where nothing needs
//! asking. Windows' own engine (`SHFileOperationW`) handles one file at a time; here several
//! threads work at once, and a folder goes to the Recycle Bin as one rename.
//!
//! The rule is that nobody's file is ever at risk for speed. This path is taken only when it can
//! do exactly what Windows would do without asking (see `fast_windows.rs` for the conditions):
//! no name is taken at the destination, nothing is a link or lives in the cloud, every folder can
//! be read. A file is never written over: copies fail if the name exists. What can't be done here
//! (a file in use, no access, a full disk) is left untouched and handed to Windows' engine, which
//! shows its usual dialogs for just those items.
//!
//! This file is the part that doesn't depend on Windows, so its failure cases are tested on
//! every platform.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use explorer_core::Entry;
use explorer_core::fastops::{CLOUD_ATTRS, bin_names, bin_record, copy_order, depth};

#[cfg(not(windows))]
use self::portable as os;
#[cfg(windows)]
use crate::fast_windows::os;

/// What the user wants, asked for about 20 times a second.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    Go,
    Pause,
    Cancel,
}

/// How far an operation is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub items: u64,
    pub items_total: u64,
    pub bytes: u64,
    pub bytes_total: u64,
}

/// Called with the progress; answers what to do.
pub type Monitor<'a> = &'a mut dyn FnMut(&Status) -> Flow;

/// Why a selection is left to Windows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// Something in it needs Windows' own handling.
    Because(&'static str),
    /// Reading it took longer than allowed; this many files were seen by then.
    TooSlow(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileItem {
    /// Index in [`Plan::dirs`], or [`LOOSE`].
    pub dir: u32,
    pub name: String,
    pub size: u64,
}

/// [`FileItem::dir`] of a file that was selected itself.
pub const LOOSE: u32 = u32::MAX;

/// Everything a selection holds. All of it is in one folder, `base`.
#[derive(Clone, Debug, Default)]
pub struct Plan {
    pub base: PathBuf,
    /// The selected folders and all folders below them, relative to `base`, parents first.
    pub dirs: Vec<PathBuf>,
    pub files: Vec<FileItem>,
    pub bytes: u64,
}

impl Plan {
    fn rel(&self, f: &FileItem) -> PathBuf {
        match self.dirs.get(f.dir as usize) {
            Some(d) => d.join(&f.name),
            None => PathBuf::from(&f.name),
        }
    }
}

/// Threads for file operations on a solid state drive.
pub fn threads() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 8)
}

/// A folder (relative) and the names and sizes of the files in it.
type Folder = (PathBuf, Vec<(String, u64)>);

fn refusal(e: &Entry) -> Option<&'static str> {
    if e.attrs & CLOUD_ATTRS != 0 {
        Some("cloud file")
    } else if e.link {
        Some("link")
    } else if e.name.contains('\u{FFFD}') {
        // A name that isn't valid Unicode: the text we have is not its real name.
        Some("odd name")
    } else {
        None
    }
}

/// Reads all of `names` (files and folders in `base`) and below. Refuses the lot when anything in
/// it is a link, a cloud file or can't be read, so nothing is ever left out silently.
pub fn scan(base: &Path, names: &[String], limit: Duration) -> Result<Plan, Refused> {
    let end = Instant::now() + limit;
    let mut plan = Plan { base: base.to_path_buf(), ..Default::default() };
    let mut start = Vec::new();
    for (i, name) in names.iter().enumerate() {
        let e = crate::stat(&base.join(name)).ok_or(Refused::Because("not found"))?;
        if let Some(why) = refusal(&e) {
            return Err(Refused::Because(why));
        }
        if e.is_dir {
            start.push(PathBuf::from(name));
        } else {
            plan.bytes += e.size;
            plan.files.push(FileItem { dir: LOOSE, name: name.clone(), size: e.size });
        }
        if i % 256 == 255 && Instant::now() > end {
            return Err(Refused::TooSlow(names.len()));
        }
    }
    if start.is_empty() {
        return Ok(plan);
    }
    let stop = AtomicBool::new(false);
    let why: Mutex<Option<Refused>> = Mutex::new(None);
    let refuse = |r: Refused| {
        why.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(r);
        stop.store(true, Ordering::Relaxed);
    };
    let seen = AtomicUsize::new(plan.files.len());
    let folders: Mutex<Vec<Folder>> = Mutex::new(Vec::new());
    crate::walk::walk_from(
        base,
        start,
        threads(),
        &stop,
        &|rel, entries| {
            if let Some(r) = entries.iter().find_map(refusal) {
                return refuse(Refused::Because(r));
            }
            let files: Vec<_> = entries.into_iter().filter(|e| !e.is_dir).map(|e| (e.name, e.size)).collect();
            let n = seen.fetch_add(files.len(), Ordering::Relaxed) + files.len();
            folders.lock().unwrap_or_else(|e| e.into_inner()).push((rel.to_path_buf(), files));
            if Instant::now() > end {
                refuse(Refused::TooSlow(n));
            }
        },
        &|_, _| refuse(Refused::Because("unreadable folder")),
    );
    if let Some(r) = why.into_inner().unwrap_or_else(|e| e.into_inner()) {
        return Err(r);
    }
    let mut folders = folders.into_inner().unwrap_or_else(|e| e.into_inner());
    folders.sort_by_cached_key(|(rel, _)| (depth(rel), rel.clone()));
    for (rel, files) in folders {
        let dir = plan.dirs.len() as u32;
        plan.dirs.push(rel);
        for (name, size) in files {
            plan.bytes += size;
            plan.files.push(FileItem { dir, name, size });
        }
    }
    Ok(plan)
}

/// Pause, cancel and "stop, the disk is full", shared by the threads of one operation.
pub struct Gate {
    paused: AtomicBool,
    /// Non-zero = cancelled. An `i32` because `CopyFileExW` reads it as a `BOOL`.
    cancelled: AtomicI32,
    full: AtomicBool,
    bytes: AtomicU64,
}

impl Gate {
    fn new() -> Self {
        Gate {
            paused: AtomicBool::new(false),
            cancelled: AtomicI32::new(0),
            full: AtomicBool::new(false),
            bytes: AtomicU64::new(0),
        }
    }

    /// Waits while paused; `false` = stop.
    pub fn wait(&self) -> bool {
        while self.paused.load(Ordering::Relaxed) && !self.is_cancelled() {
            std::thread::sleep(Duration::from_millis(30));
        }
        !self.is_cancelled() && !self.full.load(Ordering::Relaxed)
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed) != 0
    }

    #[cfg(windows)]
    pub fn cancel_flag(&self) -> *mut i32 {
        self.cancelled.as_ptr()
    }

    pub fn add_bytes(&self, n: u64) {
        self.bytes.fetch_add(n, Ordering::Relaxed);
    }

    fn follow(&self, flow: Flow) {
        self.paused.store(flow == Flow::Pause, Ordering::Relaxed);
        if flow == Flow::Cancel {
            self.cancelled.store(1, Ordering::Relaxed);
        }
    }
}

/// Runs `work(0..count)` on `threads` threads while this one reports progress and listens for
/// pause and cancel. `status` gives the progress.
fn run(
    count: usize,
    threads: usize,
    gate: &Gate,
    status: &dyn Fn() -> Status,
    monitor: Monitor<'_>,
    work: &(dyn Fn(usize) + Sync),
) {
    let next = AtomicUsize::new(0);
    let (alive, ended) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|s| {
        for _ in 0..threads.clamp(1, count.max(1)) {
            let (alive, next) = (alive.clone(), &next);
            s.spawn(move || {
                let _alive = alive;
                while gate.wait() {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= count {
                        break;
                    }
                    work(i);
                }
            });
        }
        drop(alive);
        // Nothing is ever sent: the channel closes when the last thread is done.
        while ended.recv_timeout(Duration::from_millis(50)) == Err(RecvTimeoutError::Timeout) {
            gate.follow(monitor(&status()));
        }
    });
}

/// How an operation ended.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub cancelled: bool,
    /// Files that could not be handled: (source, the full path it should have got). Untouched.
    pub files_left: Vec<(PathBuf, PathBuf)>,
    /// Folders that could not be made at the destination: (source, the folder to put it in).
    pub dirs_left: Vec<(PathBuf, PathBuf)>,
    /// Files of a permanent delete that could not be deleted.
    pub undeleted: Vec<PathBuf>,
    /// What went wrong, for tests and logs. Also there when a second try helped.
    pub errors: Vec<String>,
}

/// Copies everything in `plan` into `dest`. Never writes over a file that is there.
pub fn copy(plan: &Plan, dest: &Path, threads: usize, monitor: Monitor<'_>) -> Outcome {
    let mut out = Outcome::default();
    let gate = Gate::new();
    let total = Status { items_total: plan.files.len() as u64, bytes_total: plan.bytes, ..Default::default() };
    // Folders first, parents before children. One that can't be made takes what is in it with it.
    let mut usable = vec![true; plan.dirs.len()];
    let mut failed: std::collections::HashSet<&Path> = std::collections::HashSet::new();
    let mut asked = Instant::now();
    for (i, rel) in plan.dirs.iter().enumerate() {
        if asked.elapsed() > Duration::from_millis(50) {
            asked = Instant::now();
            gate.follow(monitor(&total));
        }
        if !gate.wait() {
            out.cancelled = true;
            return out;
        }
        if rel.parent().is_some_and(|p| failed.contains(p)) {
            (usable[i], _) = (false, failed.insert(rel));
            continue;
        }
        let (from, to) = (plan.base.join(rel), dest.join(rel));
        if os::make_dir_like(&from, &to).is_err() {
            (usable[i], _) = (false, failed.insert(rel));
            out.dirs_left.push((from, to.parent().unwrap_or(dest).to_path_buf()));
        }
    }
    let todo: Vec<usize> = (0..plan.files.len())
        .filter(|&i| usable.get(plan.files[i].dir as usize).copied().unwrap_or(plan.files[i].dir == LOOSE))
        .collect();
    let keys: Vec<(u32, u64)> = todo.iter().map(|&i| (plan.files[i].dir, plan.files[i].size)).collect();
    let order = copy_order(&keys);
    let done: Vec<AtomicBool> = todo.iter().map(|_| AtomicBool::new(false)).collect();
    let items = AtomicU64::new(0);
    let status = || Status {
        items: items.load(Ordering::Relaxed),
        bytes: gate.bytes.load(Ordering::Relaxed).min(plan.bytes),
        ..total
    };
    run(order.len(), threads, &gate, &status, monitor, &|n| {
        let k = order[n] as usize;
        let rel = plan.rel(&plan.files[todo[k]]);
        match os::copy_new(&plan.base.join(&rel), &dest.join(&rel), &gate) {
            Ok(()) => done[k].store(true, Ordering::Relaxed),
            // The rest would fail too: Windows asks about the space once, for all of it.
            Err(e) if matches!(e.kind(), io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded) => {
                gate.full.store(true, Ordering::Relaxed);
            }
            Err(_) => {}
        }
        items.fetch_add(1, Ordering::Relaxed);
    });
    out.cancelled = gate.is_cancelled();
    if !out.cancelled {
        for (k, &i) in todo.iter().enumerate() {
            if !done[k].load(Ordering::Relaxed) {
                let rel = plan.rel(&plan.files[i]);
                out.files_left.push((plan.base.join(&rel), dest.join(&rel)));
            }
        }
    }
    out
}

/// Deletes everything in `plan` for good. A folder goes only once it is empty, so anything that
/// could not be deleted, or was added meanwhile, stays with its folders.
pub fn delete(plan: &Plan, threads: usize, monitor: Monitor<'_>) -> Outcome {
    let gate = Gate::new();
    let total = Status {
        items_total: (plan.files.len() + plan.dirs.len()) as u64,
        bytes_total: plan.bytes,
        ..Default::default()
    };
    let items = AtomicU64::new(0);
    let undeleted = Mutex::new(Vec::new());
    let status = || Status { items: items.load(Ordering::Relaxed), bytes: gate.bytes.load(Ordering::Relaxed), ..total };
    run(plan.files.len(), threads, &gate, &status, monitor, &|i| {
        let f = &plan.files[i];
        // `remove_file` refuses folders, and removes read-only files as Windows' engine does.
        let path = plan.base.join(plan.rel(f));
        if std::fs::remove_file(&path).is_err() && !is_gone(&path, &plan.base) {
            undeleted.lock().unwrap().push(path);
        }
        gate.add_bytes(f.size);
        items.fetch_add(1, Ordering::Relaxed);
    });
    let mut asked = Instant::now();
    for rel in plan.dirs.iter().rev() {
        if asked.elapsed() > Duration::from_millis(50) {
            asked = Instant::now();
            gate.follow(monitor(&status()));
        }
        if !gate.wait() {
            break;
        }
        remove_empty_dir(&plan.base.join(rel));
        items.fetch_add(1, Ordering::Relaxed);
    }
    let mut undeleted = undeleted.into_inner().unwrap();
    undeleted.sort();
    Outcome { cancelled: gate.is_cancelled(), undeleted, ..Default::default() }
}

/// Whether `path` is really not there any more. With `root`, a folder above it, out of reach too
/// (a drive that was unplugged, a folder that got another name), nobody can tell.
pub fn is_gone(path: &Path, root: &Path) -> bool {
    std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        && std::fs::symlink_metadata(root).is_ok()
}

/// Removes the folders of `plan` that are empty by now. Never anything in them.
pub fn remove_emptied(plan: &Plan) {
    for rel in plan.dirs.iter().rev() {
        remove_empty_dir(&plan.base.join(rel));
    }
}

/// Removes `dir` if there is nothing in it. Windows refuses a read-only one (any folder with its
/// own icon) until that mark is off; if it stays, it gets the mark back.
fn remove_empty_dir(dir: &Path) {
    let r = std::fs::remove_dir(dir);
    #[cfg(windows)]
    if r.is_err_and(|e| e.kind() == io::ErrorKind::PermissionDenied)
        && let Ok(marked) = std::fs::symlink_metadata(dir).map(|m| m.permissions())
        && marked.readonly()
    {
        let mut free = marked.clone();
        #[allow(clippy::permissions_set_readonly_false)] // Only Windows gets here.
        free.set_readonly(false);
        if std::fs::set_permissions(dir, free).is_ok() && std::fs::remove_dir(dir).is_err() {
            let _ = std::fs::set_permissions(dir, marked);
        }
    }
    #[cfg(not(windows))]
    let _ = r;
}

/// The topmost folders of `plan` that are still there without a single file (or link) in them:
/// nothing but a lack of rights, or a program that uses one, can have kept them.
pub fn empty_folders_left(plan: &Plan) -> Vec<PathBuf> {
    fn hollow(d: &Path) -> bool {
        std::fs::read_dir(d).is_ok_and(|mut items| {
            items.all(|e| e.is_ok_and(|e| e.file_type().is_ok_and(|t| t.is_dir()) && hollow(&e.path())))
        })
    }
    let mut out: Vec<PathBuf> = Vec::new();
    for rel in &plan.dirs {
        let d = plan.base.join(rel);
        if !out.iter().any(|o| d.starts_with(o)) && hollow(&d) {
            out.push(d);
        }
    }
    out
}

/// One selected item on its way to the Recycle Bin.
#[derive(Clone, Debug)]
pub struct Recycled {
    /// Its path, as the file system calls take it.
    pub from: PathBuf,
    /// Its path as the bin should show it.
    pub original: String,
    pub size: u64,
}

/// Moves `items` into `bin`, this user's Recycle Bin folder on the same drive: each gets its
/// record first and is then renamed, so at no moment is an item in the bin that can't be
/// restored. One that can't be renamed (in use, no access) stays where it is.
/// `deleted`: 100 ns steps since 1601.
pub fn recycle(bin: &Path, items: &[Recycled], deleted: u64, threads: usize, monitor: Monitor<'_>) -> Outcome {
    let gate = Gate::new();
    let errors = Mutex::new(Vec::new());
    // Shared by all items: something that stays in use must not cost a wait for each of them.
    let waits = AtomicUsize::new(0);
    let handled = AtomicU64::new(0);
    let bytes_total = items.iter().map(|i| i.size).sum();
    let status = || Status {
        items: handled.load(Ordering::Relaxed),
        items_total: items.len() as u64,
        bytes: gate.bytes.load(Ordering::Relaxed),
        bytes_total,
    };
    let seed = deleted ^ (u64::from(std::process::id()) << 40);
    run(items.len(), threads, &gate, &status, monitor, &|i| {
        let item = &items[i];
        for attempt in 0..20u64 {
            let Err(e) = recycle_one(bin, item, deleted, mix(seed.wrapping_add(i as u64 * 1024 + attempt))) else {
                break;
            };
            if e.kind() == io::ErrorKind::AlreadyExists {
                continue;
            }
            errors.lock().unwrap_or_else(|e| e.into_inner()).push(format!("{}: {e}", item.original));
            // A virus scanner or the search index may be reading a new file for a moment, which
            // keeps the folder it is in from being renamed.
            if !is_in_use(&e) || waits.fetch_add(1, Ordering::Relaxed) >= MAX_WAITS {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        gate.add_bytes(item.size);
        handled.fetch_add(1, Ordering::Relaxed);
    });
    Outcome {
        cancelled: gate.is_cancelled(),
        errors: errors.into_inner().unwrap_or_else(|e| e.into_inner()),
        ..Default::default()
    }
}

/// How often one operation waits 50 ms for something in use.
const MAX_WAITS: usize = 10;

/// "Access is denied" and "used by another process": what renaming a folder says while a file in
/// it is open.
fn is_in_use(e: &io::Error) -> bool {
    cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32))
}

/// Spreads a counter over all 64 bits (SplitMix64's finalizer).
fn mix(n: u64) -> u64 {
    let n = n.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let n = (n ^ (n >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    let n = (n ^ (n >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    (n ^ (n >> 31)) >> 8
}

/// `AlreadyExists`: that name is taken in the bin, try another.
fn recycle_one(bin: &Path, item: &Recycled, deleted: u64, seed: u64) -> io::Result<()> {
    use std::io::Write;
    let name = item.from.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let (data, record) = bin_names(&name, seed);
    let (data, record) = (bin.join(data), bin.join(record));
    // `create_new` claims the name: nobody else's record is ever written over.
    let mut f = std::fs::File::create_new(&record)?;
    let moved = f.write_all(&bin_record(item.size, deleted, &item.original)).and_then(|()| {
        drop(f);
        if std::fs::symlink_metadata(&data).is_ok() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        os::rename_new(&item.from, &data)
    });
    if moved.is_err() {
        let _ = std::fs::remove_file(&record);
    }
    moved
}

/// Stand-ins for the Windows calls, so everything above can be tested anywhere.
#[cfg(not(windows))]
mod portable {
    use std::io;
    use std::path::Path;

    use super::Gate;

    pub fn make_dir_like(_template: &Path, new: &Path) -> io::Result<()> {
        std::fs::create_dir(new)
    }

    pub fn copy_new(from: &Path, to: &Path, gate: &Gate) -> io::Result<()> {
        #[cfg(test)]
        super::tests::fail_on_purpose(from)?;
        let mut src = std::fs::File::open(from)?;
        let n = io::copy(&mut src, &mut std::fs::File::create_new(to)?)?;
        gate.add_bytes(n);
        Ok(())
    }

    pub fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
        #[cfg(test)]
        super::tests::fail_on_purpose(from)?;
        std::fs::rename(from, to)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const LONG: Duration = Duration::from_secs(60);

    /// Files named "locked…" can't be opened, "huge…" don't fit.
    #[cfg(not(windows))]
    pub fn fail_on_purpose(p: &Path) -> io::Result<()> {
        let n = p.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        if n.starts_with("locked") {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if n.starts_with("huge") {
            return Err(io::ErrorKind::StorageFull.into());
        }
        Ok(())
    }

    struct Temp(PathBuf);
    impl Temp {
        fn new(name: &str) -> Self {
            let d = std::env::temp_dir().join(format!("oxi-fast-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(&d).unwrap();
            Temp(d)
        }
        fn put(&self, rel: &str, text: &str) -> PathBuf {
            let p = self.0.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, text).unwrap();
            p
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Every file below `dir` with its content, and empty folders.
    fn tree(dir: &Path) -> Vec<(PathBuf, Option<String>)> {
        let mut out = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            let items: Vec<_> = fs::read_dir(&d).unwrap().map(|e| e.unwrap().path()).collect();
            if items.is_empty() {
                out.push((d.strip_prefix(dir).unwrap().to_path_buf(), None));
            }
            for p in items {
                if p.is_dir() {
                    stack.push(p);
                } else {
                    out.push((p.strip_prefix(dir).unwrap().to_path_buf(), Some(fs::read_to_string(&p).unwrap())));
                }
            }
        }
        out.sort();
        out
    }

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_string()).collect()
    }

    fn sample(t: &Temp) {
        t.put("src/pkg/a.txt", "a");
        t.put("src/pkg/deep/er/b.txt", "bb");
        t.put("src/pkg/deep/c.txt", "ccc");
        fs::create_dir_all(t.0.join("src/pkg/empty")).unwrap();
        t.put("src/loose.txt", "loose");
        for i in 0..200 {
            t.put(&format!("src/pkg/many/{}/f{i}", i % 7), &format!("file {i}"));
        }
        fs::create_dir_all(t.0.join("dst")).unwrap();
    }

    #[test]
    fn scan_lists_everything_parents_first() {
        let t = Temp::new("scan");
        sample(&t);
        let p = scan(&t.0.join("src"), &names(&["pkg", "loose.txt"]), LONG).unwrap();
        assert_eq!(p.files.len(), 204);
        assert_eq!(p.dirs.len(), 1 + 2 + 1 + 1 + 7);
        assert_eq!(p.dirs[0], Path::new("pkg"));
        for (i, d) in p.dirs.iter().enumerate().skip(1) {
            let parent = p.dirs.iter().position(|x| x == d.parent().unwrap()).unwrap();
            assert!(parent < i, "{d:?} before its parent");
        }
        assert_eq!(p.bytes, p.files.iter().map(|f| f.size).sum::<u64>());
        assert_eq!(scan(&t.0, &names(&["gone"]), LONG).unwrap_err(), Refused::Because("not found"));
        assert!(matches!(scan(&t.0.join("src"), &names(&["pkg"]), Duration::ZERO), Err(Refused::TooSlow(_))));
    }

    #[cfg(unix)]
    #[test]
    fn scan_refuses_links() {
        let t = Temp::new("links");
        sample(&t);
        let outside = t.put("outside/precious.txt", "keep");
        std::os::unix::fs::symlink(outside.parent().unwrap(), t.0.join("src/pkg/deep/link")).unwrap();
        assert_eq!(scan(&t.0.join("src"), &names(&["pkg"]), LONG).unwrap_err(), Refused::Because("link"));
        std::os::unix::fs::symlink(&outside, t.0.join("src/alias")).unwrap();
        assert_eq!(scan(&t.0.join("src"), &names(&["alias"]), LONG).unwrap_err(), Refused::Because("link"));
    }

    #[test]
    fn copy_makes_an_equal_tree() {
        let t = Temp::new("copy");
        sample(&t);
        let p = scan(&t.0.join("src"), &names(&["pkg", "loose.txt"]), LONG).unwrap();
        let out = copy(&p, &t.0.join("dst"), 4, &mut |_| Flow::Go);
        assert_eq!(out, Outcome::default());
        assert_eq!(tree(&t.0.join("src")), tree(&t.0.join("dst")));
    }

    #[test]
    fn copy_never_writes_over_anything() {
        let t = Temp::new("keep");
        sample(&t);
        let p = scan(&t.0.join("src"), &names(&["pkg", "loose.txt"]), LONG).unwrap();
        // Appeared after the check that nothing is there.
        t.put("dst/loose.txt", "someone else's");
        t.put("dst/pkg/a.txt", "older");
        let out = copy(&p, &t.0.join("dst"), 4, &mut |_| Flow::Go);
        assert_eq!(fs::read_to_string(t.0.join("dst/loose.txt")).unwrap(), "someone else's");
        assert_eq!(fs::read_to_string(t.0.join("dst/pkg/a.txt")).unwrap(), "older");
        // The folder goes to Windows whole, once, to be merged there; the file as well.
        assert_eq!(out.dirs_left, [(t.0.join("src/pkg"), t.0.join("dst"))]);
        assert_eq!(out.files_left, [(t.0.join("src/loose.txt"), t.0.join("dst/loose.txt"))]);
        assert!(!t.0.join("dst/pkg/deep").exists());
    }

    #[cfg(not(windows))]
    #[test]
    fn what_cannot_be_copied_is_reported_and_the_rest_is_done() {
        let t = Temp::new("locked");
        sample(&t);
        let locked = t.put("src/pkg/deep/locked.db", "in use");
        let p = scan(&t.0.join("src"), &names(&["pkg"]), LONG).unwrap();
        let out = copy(&p, &t.0.join("dst"), 4, &mut |_| Flow::Go);
        assert_eq!(out.files_left, [(locked, t.0.join("dst/pkg/deep/locked.db"))]);
        assert_eq!(tree(&t.0.join("dst/pkg")).len() + 1, tree(&t.0.join("src/pkg")).len());
    }

    #[cfg(not(windows))]
    #[test]
    fn a_full_disk_stops_the_copy_and_loses_nothing_from_the_list() {
        let t = Temp::new("full");
        sample(&t);
        // Bigger than the rest, so it goes first.
        t.put("src/pkg/huge.bin", &"x".repeat(9 << 20));
        let p = scan(&t.0.join("src"), &names(&["pkg"]), LONG).unwrap();
        let out = copy(&p, &t.0.join("dst"), 1, &mut |_| Flow::Go);
        assert!(!out.cancelled);
        assert_eq!(out.files_left.len(), p.files.len(), "every file is either copied or left");
    }

    #[test]
    fn cancel_and_pause() {
        let t = Temp::new("cancel");
        sample(&t);
        let p = scan(&t.0.join("src"), &names(&["pkg"]), LONG).unwrap();
        let gate = Gate::new();
        let (count, mut asked) = (AtomicUsize::new(0), 0);
        let slow = |_| {
            count.fetch_add(1, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(5));
        };
        let mut at_pause = 0;
        run(
            10_000,
            2,
            &gate,
            &|| Status::default(),
            &mut |_| {
                asked += 1;
                match asked {
                    1 => Flow::Go,
                    2 => Flow::Pause,
                    3 => {
                        at_pause = count.load(Ordering::Relaxed);
                        Flow::Pause
                    }
                    4..8 => Flow::Pause,
                    _ => Flow::Cancel,
                }
            },
            &slow,
        );
        assert!(gate.is_cancelled());
        let n = count.load(Ordering::Relaxed);
        assert!(n < 10_000 && n <= at_pause + 2, "{n} done, {at_pause} at the pause");
        // Cancelled: nothing is handed to Windows afterwards.
        assert!(!copy(&p, &t.0.join("dst"), 2, &mut |_| Flow::Go).cancelled);
    }

    #[test]
    fn delete_removes_the_tree_and_nothing_else() {
        let t = Temp::new("delete");
        sample(&t);
        let beside = t.put("src/pkg2/keep.txt", "keep");
        let p = scan(&t.0.join("src"), &names(&["pkg", "loose.txt"]), LONG).unwrap();
        // Written after the scan: must survive, with its folders.
        let late = t.put("src/pkg/deep/late.txt", "late");
        assert_eq!(delete(&p, 4, &mut |_| Flow::Go), Outcome::default());
        assert!(beside.exists() && late.exists());
        // Not after a second round either, and its folders don't count as empty.
        remove_emptied(&p);
        assert!(late.exists());
        assert!(empty_folders_left(&p).is_empty());
        assert_eq!(tree(&t.0.join("src")).len(), 2);
        let p = scan(&t.0.join("src"), &names(&["pkg"]), LONG).unwrap();
        assert_eq!(delete(&p, 4, &mut |_| Flow::Go), Outcome::default());
        assert!(!t.0.join("src/pkg").exists() && beside.exists());
        // Folders that would not go are named once, by the topmost one.
        fs::create_dir_all(t.0.join("src/pkg/deep")).unwrap();
        assert_eq!(empty_folders_left(&p), [t.0.join("src/pkg")]);
        remove_emptied(&p);
        assert!(!t.0.join("src/pkg").exists());
    }

    fn recycled(t: &Temp, rel: &str) -> Recycled {
        let from = t.0.join(rel);
        Recycled { original: from.to_string_lossy().into_owned(), size: 7, from }
    }

    #[test]
    fn recycled_items_can_be_found_and_put_back() {
        let t = Temp::new("bin");
        sample(&t);
        let bin = t.0.join("bin");
        fs::create_dir(&bin).unwrap();
        let before = tree(&t.0.join("src"));
        let items = [recycled(&t, "src/pkg"), recycled(&t, "src/loose.txt")];
        assert_eq!(recycle(&bin, &items, 133_000_000_000_000_000, 2, &mut |_| Flow::Go), Outcome::default());
        assert!(!items[0].from.exists() && !items[1].from.exists());
        let mut back = 0;
        for e in fs::read_dir(&bin).unwrap() {
            let name = e.unwrap().file_name().into_string().unwrap();
            let Some(id) = name.strip_prefix("$I") else { continue };
            // The app's own reader of Windows' records understands ours.
            let (size, _, original) = crate::parse_bin_info(&fs::read(bin.join(&name)).unwrap()).unwrap();
            assert_eq!(size, 7);
            fs::rename(bin.join(format!("$R{id}")), original).unwrap();
            back += 1;
        }
        assert_eq!(back, 2);
        assert_eq!(tree(&t.0.join("src")), before);
    }

    #[cfg(not(windows))]
    #[test]
    fn an_item_that_cannot_move_stays_and_leaves_no_record() {
        let t = Temp::new("bin-locked");
        let locked = t.put("src/locked.db", "in use");
        let bin = t.0.join("bin");
        fs::create_dir(&bin).unwrap();
        assert_eq!(recycle(&bin, &[recycled(&t, "src/locked.db")], 1, 2, &mut |_| Flow::Go).errors.len(), 1);
        assert_eq!(fs::read_to_string(locked).unwrap(), "in use");
        assert_eq!(fs::read_dir(&bin).unwrap().count(), 0);
    }

    #[test]
    fn a_taken_name_in_the_bin_is_left_alone() {
        let t = Temp::new("bin-taken");
        t.put("src/a.txt", "mine");
        let item = recycled(&t, "src/a.txt");
        let (data, record) = bin_names("a.txt", 5);
        let theirs = t.put(&format!("bin/{record}"), "theirs");
        let e = recycle_one(&t.0.join("bin"), &item, 1, 5).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&theirs).unwrap(), "theirs");
        // Data without a record: also taken, and our own record goes again.
        fs::remove_file(&theirs).unwrap();
        let orphan = t.put(&format!("bin/{data}"), "orphan");
        assert_eq!(recycle_one(&t.0.join("bin"), &item, 1, 5).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(orphan).unwrap(), "orphan");
        assert!(!theirs.exists() && item.from.exists());
    }
}
