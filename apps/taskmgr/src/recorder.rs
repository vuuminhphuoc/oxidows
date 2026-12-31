//! Records the timeline while Task Manager runs: the sampler thread hands over every snapshot, and
//! once a minute a row goes to today's file. Off until the user turns it on.

use std::io;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use taskmgr_core::Snapshot;
use taskmgr_core::timeline::{Collector, Row};
use taskmgr_sys::timeline::{Store, Writer, default_dir, profile_dir};

/// The last minute written (UTC), so a page showing the history knows when to read again.
static LAST_MINUTE: AtomicU32 = AtomicU32::new(0);
static RECORDER: Mutex<Recorder> = Mutex::new(Recorder::off());

struct Recorder {
    keep_days: u32,
    collector: Option<Collector>,
    writer: Option<Writer>,
    /// Why the last row could not be saved.
    error: Option<String>,
    /// OXI_TASKMGR_TIMING: samples this minute and the time they took.
    samples: u32,
    spent: Duration,
}

fn recorder() -> MutexGuard<'static, Recorder> {
    RECORDER.lock().unwrap_or_else(|e| e.into_inner())
}

/// The folder of the recorded history.
pub fn store() -> Option<Store> {
    default_dir().map(Store::new)
}

/// Applies Settings > Timeline.
pub fn configure(on: bool, keep_days: u32) {
    // OXI_TASKMGR_TIMELINE=1 records whatever the setting says (CI).
    let on = on || std::env::var_os("OXI_TASKMGR_TIMELINE").is_some();
    let mut r = recorder();
    r.keep_days = keep_days;
    if let Some(w) = &mut r.writer {
        w.keep_days(keep_days);
    }
    if on && r.collector.is_none() {
        r.collector = Some(Collector::new(&profile_dir()));
    } else if !on {
        r.finish();
    }
}

/// What the page and the settings say about recording.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Off,
    On,
    Failed(String),
}

pub fn state() -> State {
    let r = recorder();
    match (&r.collector, &r.error) {
        (None, _) => State::Off,
        (Some(_), Some(e)) => State::Failed(e.clone()),
        (Some(_), None) => State::On,
    }
}

pub fn last_minute() -> u32 {
    LAST_MINUTE.load(Ordering::Relaxed)
}

/// Every snapshot, from the sampler thread. Does nothing while recording is off.
pub fn sample(snap: &Snapshot) {
    let mut r = recorder();
    let Some(c) = &mut r.collector else { return };
    let t0 = Instant::now();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
    let row = c.add(now, snap);
    r.samples += 1;
    r.spent += t0.elapsed();
    if let Some(row) = row {
        r.save(&row);
    }
}

/// Called again and again while the update speed is Paused.
pub fn paused() {
    let mut r = recorder();
    if let Some(row) = r.collector.as_mut().and_then(Collector::pause) {
        r.save(&row);
    }
}

/// Saves the minute so far; call before the process exits.
pub fn finish() {
    recorder().finish();
}

/// Deletes everything recorded. Recording goes on, if it is on.
pub fn delete_history() -> io::Result<()> {
    let mut r = recorder();
    if let Some(w) = &mut r.writer {
        w.close_day();
    }
    LAST_MINUTE.store(0, Ordering::Relaxed);
    store().map_or(Ok(()), |s| s.delete_all())
}

impl Recorder {
    const fn off() -> Self {
        Self { keep_days: 30, collector: None, writer: None, error: None, samples: 0, spent: Duration::ZERO }
    }

    fn finish(&mut self) {
        if let Some(row) = self.collector.take().and_then(|mut c| c.flush()) {
            self.save(&row);
        }
        self.writer = None;
        self.error = None;
    }

    fn save(&mut self, row: &Row) {
        let result = self.write(row);
        if std::env::var_os("OXI_TASKMGR_TIMING").is_some() {
            let per = self.spent.as_secs_f64() * 1e6 / f64::from(self.samples.max(1));
            match &result {
                Ok(n) => eprintln!(
                    "timeline: a minute of {} s with {} apps in {n} bytes; {} samples, {per:.0} us each",
                    row.sys.secs,
                    row.apps.len(),
                    self.samples
                ),
                Err(e) => eprintln!("timeline: not saved: {e}"),
            }
        }
        (self.samples, self.spent) = (0, Duration::ZERO);
        match result {
            Ok(_) => {
                self.error = None;
                LAST_MINUTE.store(row.sys.minute, Ordering::Relaxed);
            }
            // Tried again with the next minute: the disk may have room, or the other copy may be gone.
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    fn write(&mut self, row: &Row) -> io::Result<usize> {
        if self.writer.is_none() {
            let store = store().ok_or_else(|| io::Error::other("no folder for the history"))?;
            self.writer = Some(Writer::open(store, self.keep_days)?);
        }
        self.writer.as_mut().map_or(Ok(0), |w| w.append(row))
    }
}
