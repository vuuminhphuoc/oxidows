//! The timeline's files: one per day in `%LOCALAPPDATA%\oxidows\timeline`, in the format of
//! [`taskmgr_core::timeline::codec`]. [`Writer`] appends a minute at a time; [`Store`] reads,
//! sizes, prunes and deletes. Reading is safe while a writer is at work: a half-written minute at
//! the end is simply not there yet.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use taskmgr_core::timeline::codec::{self, HeaderError, Record, Scan};
use taskmgr_core::timeline::view::{Answer, Query, Summary, tidy};
use taskmgr_core::timeline::{AppDef, DAY, Row, SysMinute, day_of_file, file_name};

/// The history never takes more disk space than this, whatever the number of days kept.
pub const MAX_BYTES: u64 = 100 * 1024 * 1024;
const LOCK_FILE: &str = "timeline.lock";

/// Minutes to add to UTC for local time at `minute` (UTC), daylight saving included.
pub fn local_offset(minute: u32) -> i64 {
    crate::imp::local_offset_minutes(minute)
}

/// The user's own folder, which paths are stored relative to.
pub fn profile_dir() -> String {
    std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap_or_default()
}

/// A stored path with `%USERPROFILE%` filled in again.
pub fn full_path(stored: &str) -> String {
    match stored.strip_prefix("%USERPROFILE%") {
        Some(rest) => format!("{}{rest}", profile_dir()),
        None => stored.to_string(),
    }
}

/// The folder that holds the day files. `OXI_TASKMGR_TIMELINE_DIR` overrides the default (tests, CI).
pub fn default_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("OXI_TASKMGR_TIMELINE_DIR") {
        return Some(PathBuf::from(d));
    }
    let base = std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("XDG_DATA_HOME"))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))?;
    Some(base.join("oxidows").join("timeline"))
}

/// The recorded history in one folder.
#[derive(Clone, Debug)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Day, path and size of every file, oldest first. A folder that isn't there yet is empty.
    fn files(&self) -> Vec<(u32, PathBuf, u64)> {
        let Ok(rd) = fs::read_dir(&self.dir) else { return Vec::new() };
        let mut v: Vec<_> = rd
            .flatten()
            .filter_map(|e| {
                let day = day_of_file(e.file_name().to_str()?)?;
                Some((day, e.path(), e.metadata().ok()?.len()))
            })
            .collect();
        v.sort_by_key(|f| f.0);
        v
    }

    /// Bytes on disk.
    pub fn size(&self) -> u64 {
        self.files().iter().map(|f| f.2).sum()
    }

    /// Walks the files that can hold minutes from `from` to `to`.
    fn each(&self, from: u32, to: u32, mut f: impl FnMut(&[u8])) {
        // A clock set back can leave a minute in the neighbouring day's file.
        let days = (from / DAY).saturating_sub(1)..=(to / DAY).saturating_add(1);
        for (day, path, _) in self.files() {
            if days.contains(&day)
                && let Ok(bytes) = fs::read(&path)
                && codec::check_header(&bytes).is_ok()
            {
                f(&bytes);
            }
        }
    }

    /// The machine's figures for every minute from `from` on, in order.
    pub fn system_since(&self, from: u32) -> Vec<SysMinute> {
        let mut out = Vec::new();
        self.each(from, u32::MAX, |bytes| {
            for r in Scan::new(bytes) {
                if let Record::Minute(m, _) = r
                    && m.minute >= from
                {
                    out.push(m);
                }
            }
        });
        tidy(&mut out);
        out
    }

    /// The apps of a moment or range.
    pub fn query(&self, q: &Query) -> Answer {
        let mut s = Summary::new(q.clone());
        self.each(q.from.min(q.trend_from), q.to.max(q.trend_to), |bytes| {
            // This file's app numbers, as the summary's.
            let mut ids: HashMap<u32, usize> = HashMap::new();
            for r in Scan::new(bytes) {
                match r {
                    Record::App(id, def) => {
                        ids.insert(id, s.app(def));
                    }
                    Record::Minute(m, apps) if s.wants(m.minute) => {
                        s.add(
                            &m,
                            apps.filter_map(|(id, a)| match id {
                                0 => Some((None, a)),
                                _ => ids.get(&id).map(|i| (Some(*i), a)),
                            }),
                        );
                    }
                    Record::Minute(..) => {}
                }
            }
        });
        s.finish()
    }

    /// Deletes days older than `keep_days` before `today`, then the oldest ones while the rest
    /// takes more than `max_bytes`. Never today's.
    pub fn prune(&self, today: u32, keep_days: u32, max_bytes: u64) -> io::Result<()> {
        let files = self.files();
        let mut total: u64 = files.iter().map(|f| f.2).sum();
        for (day, path, len) in files {
            // One day more than asked: files are cut at midnight UTC, not local.
            if day < today && (day + keep_days < today || total > max_bytes) {
                fs::remove_file(&path)?;
                total -= len;
            }
        }
        Ok(())
    }

    /// Deletes every day file. Stop the writer first (see [`Writer::close_day`]).
    pub fn delete_all(&self) -> io::Result<()> {
        self.files().iter().try_for_each(|f| fs::remove_file(&f.1))
    }
}

struct DayFile {
    day: u32,
    file: File,
    /// Length up to the last whole minute.
    len: u64,
    ids: HashMap<Arc<AppDef>, u32>,
}

/// Appends minutes. Only one at a time per folder: it holds a lock file.
pub struct Writer {
    store: Store,
    /// Released when dropped, also if the process dies.
    _lock: File,
    keep_days: u32,
    today: Option<DayFile>,
}

impl Writer {
    pub fn open(store: Store, keep_days: u32) -> io::Result<Self> {
        fs::create_dir_all(store.dir())?;
        let lock = OpenOptions::new().create(true).truncate(false).write(true).open(store.dir().join(LOCK_FILE))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(io::Error::new(io::ErrorKind::WouldBlock, "another copy of Task Manager is recording"));
            }
            Err(TryLockError::Error(e)) => return Err(e),
        }
        Ok(Self { store, _lock: lock, keep_days, today: None })
    }

    pub fn keep_days(&mut self, days: u32) {
        if self.keep_days != days {
            self.keep_days = days;
            self.today = None; // pruned again with the next minute
        }
    }

    /// Lets go of the current file, so it can be deleted; the next minute opens one again.
    pub fn close_day(&mut self) {
        self.today = None;
    }

    /// Writes one minute. Returns the number of bytes added.
    pub fn append(&mut self, row: &Row) -> io::Result<usize> {
        let day = row.sys.minute / DAY;
        let mut f = match self.today.take() {
            Some(f) if f.day == day => f,
            _ => {
                self.store.prune(day, self.keep_days, MAX_BYTES)?;
                DayFile::open(&self.store.dir().join(file_name(day)), day)?
            }
        };
        let n = f.append(row)?;
        // Kept only after a clean write: anything else reopens the file, which repairs its end.
        self.today = Some(f);
        Ok(n)
    }
}

impl DayFile {
    fn open(path: &Path, day: u32) -> io::Result<Self> {
        let mut file = OpenOptions::new().create(true).truncate(false).read(true).write(true).open(path)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let mut ids = HashMap::new();
        let len = match codec::check_header(&bytes) {
            Ok(()) => {
                let mut scan = Scan::new(&bytes);
                for r in scan.by_ref() {
                    if let Record::App(id, def) = r {
                        ids.insert(Arc::new(def), id);
                    }
                }
                scan.valid_len() as u64
            }
            Err(HeaderError::NotATimeline) => 0,
            Err(HeaderError::Newer(v)) => {
                return Err(io::Error::other(format!("{} has format {v}, from a newer oxidows", path.display())));
            }
        };
        if len < bytes.len() as u64 {
            file.set_len(len)?;
        }
        file.seek(SeekFrom::Start(len))?;
        let mut f = Self { day, file, len, ids };
        if len == 0 {
            f.write(&codec::header())?;
        }
        Ok(f)
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        if let Err(e) = self.file.write_all(bytes) {
            // Disk full: take back the part that did fit.
            let _ = self.file.set_len(self.len);
            return Err(e);
        }
        self.len += bytes.len() as u64;
        Ok(())
    }

    fn append(&mut self, row: &Row) -> io::Result<usize> {
        let mut buf = Vec::with_capacity(1024);
        let mut apps = Vec::with_capacity(row.apps.len());
        for (def, a) in &row.apps {
            let next = self.ids.len() as u32 + 1;
            let id = *self.ids.entry(def.clone()).or_insert_with(|| {
                codec::write_app(&mut buf, next, def);
                next
            });
            apps.push((id, *a));
        }
        codec::write_minute(&mut buf, &row.sys, &row.others, &apps);
        // One write, so a reader or a crash sees whole minutes nearly always, and the CRC catches the rest.
        self.write(&buf)?;
        Ok(buf.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use taskmgr_core::timeline::view::top_app;
    use taskmgr_core::timeline::{AppMinute, Level, Metric, demo};

    /// A folder that is removed again.
    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str) -> Self {
            let d = std::env::temp_dir().join(format!("oxi-timeline-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&d);
            Self(d)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const NOW: u32 = 29_977_325; // 2026-12-30 14:05 UTC

    fn row(minute: u32, app: &str, cpu: f32) -> Row {
        let def = Arc::new(AppDef { name: app.into(), path: format!(r"C:\{app}.exe") });
        let a = AppMinute { count: 1, cpu: Level::new(cpu, cpu), ..Default::default() };
        Row {
            sys: SysMinute { minute, secs: 60, cpu: Level::new(cpu, cpu), ..Default::default() },
            apps: vec![(def, a)],
            others: AppMinute::default(),
        }
    }

    fn moment(m: u32) -> Query {
        Query { from: m, to: m, trend_from: m, trend_to: m, trend_points: 1, metric: Metric::Cpu }
    }

    #[test]
    fn thirty_days_round_trip() {
        let t = Temp::new("month");
        let store = Store::new(&t.0);
        assert!(store.system_since(0).is_empty());
        let mut w = Writer::open(store.clone(), 30).unwrap();
        let rows: Vec<Row> = demo::rows(NOW, 30, 420).collect();
        for r in &rows {
            w.append(r).unwrap();
        }
        let back = store.system_since(0);
        assert_eq!(back.len(), rows.len());
        assert!((back[100].cpu.avg - rows[100].sys.cpu.avg).abs() <= 0.06);
        assert!(store.size() < 20 * 1024 * 1024, "{}", store.size());
        let r = &rows[rows.len() - 1];
        let a = store.query(&moment(r.sys.minute));
        assert_eq!((a.minutes, a.apps.len()), (1, r.apps.len()));
        assert_eq!(a.others.count, 120);
        // The whole month in one go.
        let q = Query { from: 0, to: NOW, trend_from: NOW - DAY, trend_to: NOW, trend_points: 40, metric: Metric::Cpu };
        let a = store.query(&q);
        assert_eq!(a.minutes as usize, rows.len());
        assert_eq!(a.apps.len(), 10);
        assert!(a.apps.iter().all(|x| x.trend.len() == 40));
    }

    #[test]
    fn reopening_goes_on_in_the_same_file() {
        let t = Temp::new("reopen");
        let store = Store::new(&t.0);
        let mut w = Writer::open(store.clone(), 30).unwrap();
        w.append(&row(NOW, "a", 10.0)).unwrap();
        // One recorder at a time.
        assert_eq!(Writer::open(store.clone(), 30).err().map(|e| e.kind()), Some(io::ErrorKind::WouldBlock));
        drop(w);
        let mut w = Writer::open(store.clone(), 30).unwrap();
        let known = w.append(&row(NOW + 1, "a", 20.0)).unwrap();
        let new = w.append(&row(NOW + 2, "b", 30.0)).unwrap();
        assert!(new > known, "a known app is not defined twice");
        assert_eq!(store.files().len(), 1);
        assert_eq!(store.system_since(NOW + 1).len(), 2);
        assert_eq!(top_app(&store.query(&moment(NOW + 1)), Metric::Cpu).unwrap().def.name, "a");
        assert_eq!(top_app(&store.query(&moment(NOW + 2)), Metric::Cpu).unwrap().def.name, "b");
    }

    #[test]
    fn a_torn_end_is_repaired() {
        let t = Temp::new("torn");
        let store = Store::new(&t.0);
        let mut w = Writer::open(store.clone(), 30).unwrap();
        for i in 0..3 {
            w.append(&row(NOW + i, "a", 10.0)).unwrap();
        }
        drop(w);
        let path = store.files()[0].1.clone();
        let len = fs::metadata(&path).unwrap().len();
        OpenOptions::new().write(true).open(&path).unwrap().set_len(len - 5).unwrap();
        assert_eq!(store.system_since(0).len(), 2);
        let mut w = Writer::open(store.clone(), 30).unwrap();
        w.append(&row(NOW + 9, "a", 10.0)).unwrap();
        let m: Vec<u32> = store.system_since(0).iter().map(|m| m.minute - NOW).collect();
        assert_eq!(m, [0, 1, 9]);
        drop(w);
        // Not our file at all, then one from a newer version.
        fs::write(&path, b"hello").unwrap();
        Writer::open(store.clone(), 30).unwrap().append(&row(NOW, "a", 1.0)).unwrap();
        assert_eq!(store.system_since(0).len(), 1);
        fs::write(&path, b"OXTL\x07\0\0\0later").unwrap();
        assert!(Writer::open(store.clone(), 30).unwrap().append(&row(NOW, "a", 1.0)).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"OXTL\x07\0\0\0later");
        assert!(store.system_since(0).is_empty());
    }

    #[test]
    fn old_days_go() {
        let t = Temp::new("prune");
        let store = Store::new(&t.0);
        let mut w = Writer::open(store.clone(), 7).unwrap();
        for d in 0..12 {
            w.append(&row(NOW + d * DAY, "a", 10.0)).unwrap();
        }
        assert_eq!(store.files().len(), 8); // today and 7 before
        fs::write(t.0.join("notes.txt"), "mine").unwrap();
        store.prune(NOW / DAY + 11, 7, 0).unwrap();
        assert_eq!(store.files().len(), 1); // over the size limit: all but today
        w.close_day();
        store.delete_all().unwrap();
        assert_eq!(store.size(), 0);
        assert!(t.0.join("notes.txt").exists());
        w.append(&row(NOW, "a", 10.0)).unwrap();
        assert_eq!(store.system_since(0).len(), 1);
    }

    #[test]
    fn paths_and_offset() {
        assert_eq!(full_path(r"C:\x.exe"), r"C:\x.exe");
        assert_eq!(full_path("%USERPROFILE%/x"), format!("{}/x", profile_dir()));
        assert!((-14 * 60..=14 * 60).contains(&local_offset(NOW)));
    }
}
