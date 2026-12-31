//! Samples in, one [`Row`] per minute out.

use std::collections::HashMap;
use std::sync::Arc;

use super::{AppDef, AppMinute, Before, Level, Metric, Row, SysMinute, TOP_APPS, TOP_PEAKS};
use crate::{ProcessRow, Snapshot};

const MB: f64 = 1024.0 * 1024.0;
/// A sample stands for at most this long: after a stall or sleep its rates cover a gap, not the minute.
const MAX_WEIGHT: f64 = 5.0;
/// Exes remembered between minutes; a compiler's throwaway programs would otherwise add up.
const MAX_APPS: usize = 4096;

/// A weighted sum and the highest value.
#[derive(Clone, Copy, Default)]
struct Sum {
    sum: f64,
    peak: f64,
}

impl Sum {
    fn add(&mut self, v: f64, w: f64) {
        self.sum += v * w;
        self.peak = self.peak.max(v);
    }

    fn level(self, total: f64) -> Level {
        Level::new((self.sum / total) as f32, self.peak as f32)
    }
}

#[derive(Clone, Copy, Default)]
struct Figures<T> {
    cpu: T,
    mem: T,
    disk: T,
    net: T,
    gpu: T,
}

struct AppAcc {
    def: Arc<AppDef>,
    /// This sample: summed over the app's processes.
    now: Figures<f64>,
    now_count: u16,
    /// This minute.
    sum: Figures<Sum>,
    count: u16,
}

#[derive(Default)]
struct MinuteAcc {
    minute: u32,
    before: Before,
    boot: u32,
    /// Seconds sampled.
    weight: f64,
    cpu: Sum,
    mem: Sum,
    mem_total: u64,
    disk: Sum,
    disk_read: Sum,
    disk_write: Sum,
    net: Sum,
    net_down: Sum,
    gpu: Sum,
    vram: Sum,
}

/// Feed it every snapshot; it hands back a [`Row`] whenever a minute is complete.
pub struct Collector {
    /// The user's folder (`C:\Users\name`), written as `%USERPROFILE%`.
    profile: String,
    cur: Option<MinuteAcc>,
    last_ms: Option<i64>,
    /// What to say about the gap before the next minute.
    before: Before,
    apps: Vec<AppAcc>,
    /// Lower-case exe path (or name, when the path is not readable) to `apps`.
    index: HashMap<String, usize>,
    /// Live processes, so a sample costs one lookup each and no text work.
    procs: HashMap<(u32, u64), usize>,
}

impl Collector {
    pub fn new(profile: &str) -> Self {
        Self {
            profile: profile.trim_end_matches(['\\', '/']).to_string(),
            cur: None,
            last_ms: None,
            before: Before::Started,
            apps: Vec::new(),
            index: HashMap::new(),
            procs: HashMap::new(),
        }
    }

    /// Sampling stops for now (update speed set to Paused): the minute so far is done.
    pub fn pause(&mut self) -> Option<Row> {
        let row = self.flush();
        if row.is_some() {
            self.before = Before::Paused;
        }
        row
    }

    /// Ends the current minute early (the app closes, or recording is switched off).
    pub fn flush(&mut self) -> Option<Row> {
        self.last_ms = None;
        let m = self.cur.take()?;
        Some(self.finish(m))
    }

    /// Adds a sample taken at `now_ms` (Unix time). Returns the previous minute once `now_ms` is past it.
    pub fn add(&mut self, now_ms: i64, snap: &Snapshot) -> Option<Row> {
        let minute = u32::try_from(now_ms.div_euclid(60_000)).ok()?;
        let done = match &self.cur {
            Some(m) if m.minute != minute => self.cur.take().map(|m| self.finish(m)),
            _ => None,
        };
        let w = match self.last_ms {
            Some(last) => ((now_ms - last) as f64 / 1000.0).clamp(0.05, MAX_WEIGHT),
            None => 1.0,
        };
        self.last_ms = Some(now_ms);

        let s = &snap.system;
        let before = std::mem::take(&mut self.before);
        let m = self.cur.get_or_insert_with(|| MinuteAcc {
            minute,
            before,
            boot: if before == Before::Started {
                minute.saturating_sub((s.uptime.as_secs() / 60).min(u64::from(minute)) as u32)
            } else {
                0
            },
            ..Default::default()
        });
        m.weight += w;
        m.cpu.add(f64::from(s.cpu_pct), w);
        m.mem.add(s.mem_used as f64 / MB, w);
        m.mem_total = s.mem_total;
        m.disk.add(f64::from(s.disk_active_pct.unwrap_or(0.0)), w);
        m.disk_read.add(s.disk_read_bps, w);
        m.disk_write.add(s.disk_write_bps, w);
        m.net.add(s.net_rx_bps + s.net_tx_bps, w);
        m.net_down.add(s.net_rx_bps, w);
        m.gpu.add(f64::from(s.gpu_pct.unwrap_or(0.0)), w);
        m.vram.add(s.gpu_dedicated_used.unwrap_or(0) as f64 / MB, w);
        self.add_apps(&snap.processes, w);
        done
    }

    fn add_apps(&mut self, processes: &[ProcessRow], w: f64) {
        let mut live = HashMap::with_capacity(processes.len());
        for p in processes {
            // PID 0 is the idle time, not a program.
            if p.pid == 0 {
                continue;
            }
            let key = (p.pid, p.start_time);
            let i = match self.procs.get(&key) {
                Some(i) => *i,
                None => self.app_of(p),
            };
            live.insert(key, i);
            let a = &mut self.apps[i];
            a.now_count = a.now_count.saturating_add(1);
            a.now.cpu += f64::from(p.cpu_pct);
            a.now.mem += p.memory as f64 / MB;
            a.now.disk += p.disk_bps;
            a.now.net += p.net_bps;
            a.now.gpu += f64::from(p.gpu_pct);
        }
        self.procs = live;
        for a in &mut self.apps {
            if a.now_count == 0 {
                continue;
            }
            a.sum.cpu.add(a.now.cpu.min(100.0), w);
            a.sum.mem.add(a.now.mem, w);
            a.sum.disk.add(a.now.disk, w);
            a.sum.net.add(a.now.net, w);
            a.sum.gpu.add(a.now.gpu.min(100.0), w);
            a.count = a.count.max(a.now_count);
            (a.now, a.now_count) = (Figures::default(), 0);
        }
    }

    fn app_of(&mut self, p: &ProcessRow) -> usize {
        let key = if p.info.path.is_empty() { &p.name } else { &p.info.path }.to_lowercase();
        if let Some(i) = self.index.get(&key) {
            return *i;
        }
        let def = AppDef { name: crate::display_name(p).to_string(), path: private_path(&p.info.path, &self.profile) };
        let i = self.apps.len();
        self.apps.push(AppAcc {
            def: Arc::new(def),
            now: Figures::default(),
            now_count: 0,
            sum: Figures::default(),
            count: 0,
        });
        self.index.insert(key, i);
        i
    }

    fn finish(&mut self, m: MinuteAcc) -> Row {
        let total = m.weight.max(0.001);
        let sys = SysMinute {
            minute: m.minute,
            secs: total.round().clamp(1.0, 60.0) as u8,
            before: m.before,
            boot: m.boot,
            cpu: m.cpu.level(total),
            mem_mb: m.mem.level(total),
            mem_total_mb: (m.mem_total as f64 / MB) as f32,
            disk: m.disk.level(total),
            disk_read: m.disk_read.level(total).avg,
            disk_write: m.disk_write.level(total).avg,
            net: m.net.level(total),
            net_down: m.net_down.level(total).avg,
            gpu: m.gpu.level(total),
            vram_mb: m.vram.level(total).avg,
        };
        let mut all: Vec<(Arc<AppDef>, AppMinute)> = Vec::new();
        for a in &mut self.apps {
            if a.count == 0 {
                continue;
            }
            let s = std::mem::take(&mut a.sum);
            let count = std::mem::take(&mut a.count);
            all.push((
                a.def.clone(),
                AppMinute {
                    count,
                    cpu: s.cpu.level(total),
                    mem_mb: s.mem.level(total),
                    disk: s.disk.level(total),
                    net: s.net.level(total).avg,
                    gpu: s.gpu.level(total),
                },
            ));
        }
        if self.apps.len() > MAX_APPS {
            self.apps.clear();
            self.index.clear();
            self.procs.clear();
        }
        let (apps, others) = keep_top(all);
        Row { sys, apps, others }
    }
}

/// The highest [`TOP_APPS`] of every resource, and [`TOP_PEAKS`] by peak; the rest summed.
fn keep_top(all: Vec<(Arc<AppDef>, AppMinute)>) -> (Vec<(Arc<AppDef>, AppMinute)>, AppMinute) {
    let mut keep = vec![false; all.len()];
    let mut mark = |n: usize, value: &dyn Fn(&AppMinute) -> f32| {
        let mut idx: Vec<usize> = (0..all.len()).filter(|i| value(&all[*i].1) > 0.0).collect();
        idx.sort_by(|a, b| value(&all[*b].1).total_cmp(&value(&all[*a].1)));
        for i in idx.into_iter().take(n) {
            keep[i] = true;
        }
    };
    for m in Metric::ALL {
        mark(TOP_APPS, &|a| m.of_app(a).avg);
    }
    for m in [Metric::Cpu, Metric::Disk, Metric::Gpu] {
        mark(TOP_PEAKS, &|a| m.of_app(a).peak);
    }
    let (mut top, mut others) = (Vec::new(), AppMinute::default());
    for (kept, (def, a)) in keep.into_iter().zip(all) {
        if kept {
            top.push((def, a));
            continue;
        }
        others.count = others.count.saturating_add(a.count);
        others.cpu.avg += a.cpu.avg;
        others.mem_mb.avg += a.mem_mb.avg;
        others.disk.avg += a.disk.avg;
        others.net += a.net;
        others.gpu.avg += a.gpu.avg;
    }
    for l in [&mut others.cpu, &mut others.mem_mb, &mut others.disk, &mut others.gpu] {
        l.peak = l.avg;
    }
    (top, others)
}

/// `path` without the account name: the user's own folder becomes `%USERPROFILE%`, and a path in
/// another account's folder is left out.
pub fn private_path(path: &str, profile: &str) -> String {
    let starts = |root: &str| {
        path.get(..root.len()).is_some_and(|p| p.eq_ignore_ascii_case(root))
            && path[root.len()..].starts_with(['\\', '/'])
    };
    if !profile.is_empty() && starts(profile) {
        return format!("%USERPROFILE%{}", &path[profile.len()..]);
    }
    let mut parts = path.split('\\');
    let drive = parts.next().unwrap_or_default();
    let in_users = drive.ends_with(':') && parts.next().is_some_and(|p| p.eq_ignore_ascii_case("Users"));
    let shared = |p: &str| ["Public", "Default", "All Users"].iter().any(|s| s.eq_ignore_ascii_case(p));
    if in_users && !parts.next().is_some_and(shared) { String::new() } else { path.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{StaticInfo, SystemRates};
    use std::time::Duration;

    const T0: i64 = 1_798_639_500_000; // 2026-12-30 14:05:00 UTC

    fn proc(pid: u32, path: &str, cpu: f32, mem_mb: u64) -> ProcessRow {
        let name = path.rsplit('\\').next().unwrap_or_default().to_string();
        ProcessRow {
            pid,
            start_time: 1,
            name,
            cpu_pct: cpu,
            memory: mem_mb << 20,
            info: Arc::new(StaticInfo { path: path.into(), ..Default::default() }),
            ..Default::default()
        }
    }

    fn snap(cpu: f32, processes: Vec<ProcessRow>) -> Snapshot {
        let system = SystemRates {
            cpu_pct: cpu,
            mem_used: 8 << 30,
            mem_total: 16 << 30,
            uptime: Duration::from_secs(3600),
            ..Default::default()
        };
        Snapshot { processes, system, ..Default::default() }
    }

    #[test]
    fn a_minute_has_averages_and_peaks() {
        let mut c = Collector::new(r"C:\Users\Me");
        for s in 0..60 {
            let busy = s == 30;
            let ps = vec![
                proc(1, r"C:\x\chrome.exe", 1.0, 100),
                proc(2, r"C:\X\Chrome.exe", if busy { 50.0 } else { 1.0 }, 100),
                proc(0, "", 90.0, 0),
            ];
            assert!(c.add(T0 + s * 1000, &snap(if busy { 100.0 } else { 40.0 }, ps)).is_none());
        }
        let row = c.add(T0 + 60_000, &snap(0.0, vec![])).unwrap();
        assert_eq!((row.sys.minute as i64, row.sys.secs), (T0 / 60_000, 60));
        assert!((row.sys.cpu.avg - 41.0).abs() < 0.01, "{:?}", row.sys.cpu);
        assert_eq!(row.sys.cpu.peak, 100.0);
        assert_eq!((row.sys.before, row.sys.boot as i64), (Before::Started, T0 / 60_000 - 60));
        // Both processes of one exe are one app; the peak is of their sum in one sample.
        assert_eq!(row.apps.len(), 1);
        let a = row.apps[0].1;
        assert_eq!((a.count, a.cpu.peak, a.mem_mb.avg.round()), (2, 51.0, 200.0));
        // The next minute follows on.
        let next = c.flush().unwrap();
        assert_eq!((next.sys.before, next.sys.boot), (Before::Recording, 0));
        assert!(c.flush().is_none());
    }

    #[test]
    fn a_late_sample_does_not_outweigh_the_minute() {
        let mut c = Collector::new("");
        c.add(T0, &snap(10.0, vec![]));
        // Woke from sleep 50 s later, in the same minute.
        c.add(T0 + 50_000, &snap(0.0, vec![]));
        let r = c.flush().unwrap();
        assert_eq!(r.sys.secs, 6);
        // The clock was set back: still a valid row, and no panic.
        c.add(T0, &snap(10.0, vec![]));
        let r = c.add(T0 - 3_600_000, &snap(10.0, vec![])).unwrap();
        assert_eq!(i64::from(r.sys.minute), T0 / 60_000);
        assert!(c.add(-1, &snap(0.0, vec![])).is_none());
    }

    #[test]
    fn pause_is_remembered_once() {
        let mut c = Collector::new("");
        c.add(T0, &snap(10.0, vec![]));
        assert!(c.pause().is_some());
        assert!(c.pause().is_none());
        c.add(T0 + 600_000, &snap(10.0, vec![]));
        assert_eq!(c.flush().unwrap().sys.before, Before::Paused);
    }

    #[test]
    fn a_reused_pid_is_another_app() {
        let mut c = Collector::new("");
        c.add(T0, &snap(0.0, vec![proc(7, r"C:\a.exe", 5.0, 1)]));
        let mut b = proc(7, r"C:\b.exe", 9.0, 1);
        b.start_time = 2;
        c.add(T0 + 1000, &snap(0.0, vec![b]));
        let names: Vec<String> = c.flush().unwrap().apps.iter().map(|a| a.0.name.clone()).collect();
        assert_eq!(names, ["a.exe", "b.exe"]);
    }

    #[test]
    fn only_the_top_apps_are_kept() {
        let mut c = Collector::new("");
        let ps: Vec<ProcessRow> =
            (1..=40).map(|i| proc(i, &format!(r"C:\{i}.exe"), i as f32 / 10.0, u64::from(100 - i))).collect();
        c.add(T0, &snap(80.0, ps));
        let r = c.flush().unwrap();
        assert_eq!(r.apps.len(), 2 * TOP_APPS);
        assert_eq!(r.others.count, 24);
        let cpu: f32 = r.apps.iter().map(|a| a.1.cpu.avg).sum::<f32>() + r.others.cpu.avg;
        assert!((cpu - 82.0).abs() < 0.01, "{cpu}");
        // An idle app is not listed for being the "top" of a resource nobody uses.
        c.add(T0, &snap(0.0, vec![proc(1, r"C:\idle.exe", 0.0, 0)]));
        assert!(c.flush().unwrap().apps.is_empty());
    }

    #[test]
    fn paths_hide_the_account() {
        let me = r"C:\Users\Phuoc";
        assert_eq!(private_path(r"C:\Users\Phuoc\AppData\x.exe", me), r"%USERPROFILE%\AppData\x.exe");
        assert_eq!(private_path(r"c:\users\phuoc\x.exe", me), r"%USERPROFILE%\x.exe");
        assert_eq!(private_path(r"C:\Users\Phuoc2\x.exe", me), "");
        assert_eq!(private_path(r"C:\Users\Public\x.exe", me), r"C:\Users\Public\x.exe");
        assert_eq!(private_path(r"C:\Windows\explorer.exe", me), r"C:\Windows\explorer.exe");
        assert_eq!(private_path(r"D:\Users\", ""), "");
        assert_eq!(private_path("", me), "");
    }
}
