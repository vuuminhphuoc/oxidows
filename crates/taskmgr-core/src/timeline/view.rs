//! What the Timeline page draws, worked out from recorded minutes. All times are UTC minutes;
//! ranges are inclusive at both ends.

use std::collections::HashMap;
use std::sync::Arc;

use super::{AppDef, AppMinute, Before, Level, Metric, SysMinute};

/// Sorts by time and keeps one row per minute: the one that covers more of it (the app was closed
/// and opened again within a minute, or the clock was set back).
pub fn tidy(rows: &mut Vec<SysMinute>) {
    rows.sort_by_key(|m| (m.minute, std::cmp::Reverse(m.secs)));
    rows.dedup_by_key(|m| m.minute);
}

/// The rows from `from` to `to`.
pub fn slice(rows: &[SysMinute], from: u32, to: u32) -> &[SysMinute] {
    let a = rows.partition_point(|m| m.minute < from);
    let b = rows.partition_point(|m| m.minute <= to);
    rows.get(a..b).unwrap_or_default()
}

/// The machine over a range as one row: averages weighted by the seconds recorded, highest peaks.
/// `None` when nothing was recorded.
pub fn total(rows: &[SysMinute], from: u32, to: u32) -> Option<SysMinute> {
    let rows = slice(rows, from, to);
    let mut out = *rows.last()?;
    let weight: f64 = rows.iter().map(|m| f64::from(m.secs.max(1))).sum();
    let avg = |f: fn(&SysMinute) -> f32| {
        (rows.iter().map(|m| f64::from(f(m)) * f64::from(m.secs.max(1))).sum::<f64>() / weight) as f32
    };
    let level = |f: fn(&SysMinute) -> f32, peak: fn(&SysMinute) -> f32| {
        Level::new(avg(f), rows.iter().map(peak).fold(0.0, f32::max))
    };
    out.cpu = level(|m| m.cpu.avg, |m| m.cpu.peak);
    out.mem_mb = level(|m| m.mem_mb.avg, |m| m.mem_mb.peak);
    out.disk = level(|m| m.disk.avg, |m| m.disk.peak);
    out.net = level(|m| m.net.avg, |m| m.net.peak);
    out.gpu = level(|m| m.gpu.avg, |m| m.gpu.peak);
    out.disk_read = avg(|m| m.disk_read);
    out.disk_write = avg(|m| m.disk_write);
    out.net_down = avg(|m| m.net_down);
    out.vram_mb = avg(|m| m.vram_mb);
    Some(out)
}

/// The minute a click on a chart means: of the minutes under the pointer (`from..=to`), the one
/// where `metric` was highest, so a click on a peak lands on it. `None` in a gap.
pub fn highest(rows: &[SysMinute], from: u32, to: u32, metric: Metric) -> Option<u32> {
    slice(rows, from, to).iter().max_by(|a, b| metric.of(a).avg.total_cmp(&metric.of(b).avg)).map(|m| m.minute)
}

/// `n` equal steps from `from` to `to`, each with the average and the peak of its minutes. `None`
/// where nothing was recorded, so a gap is never drawn as zero.
pub fn buckets(rows: &[SysMinute], from: u32, to: u32, n: usize, metric: Metric) -> Vec<Option<Level>> {
    let n = n.max(1);
    let mut acc = vec![(0f64, 0f64, 0f32); n];
    for m in slice(rows, from, to) {
        let i = bucket_of(m.minute, from, to, n);
        let (l, w) = (metric.of(m), f64::from(m.secs.max(1)));
        let a = &mut acc[i];
        a.0 += f64::from(l.avg) * w;
        a.1 += w;
        a.2 = a.2.max(l.peak);
    }
    acc.into_iter().map(|(sum, w, peak)| (w > 0.0).then(|| Level::new((sum / w) as f32, peak))).collect()
}

/// Whole numbers throughout: a fraction rounded down would put some minutes one step early and
/// leave steps empty, which look like gaps.
fn bucket_of(minute: u32, from: u32, to: u32, n: usize) -> usize {
    let span = u64::from(to.saturating_sub(from)) + 1;
    ((u64::from(minute.saturating_sub(from)) * n as u64 / span) as usize).min(n - 1)
}

/// The first and last minute of step `i` of [`buckets`]. With more steps than minutes, some steps
/// have none of their own and get the next one.
pub fn bucket_minutes(i: usize, from: u32, to: u32, n: usize) -> (u32, u32) {
    let (n, span) = (n.max(1) as u64, u64::from(to.saturating_sub(from)) + 1);
    let start_of = |i: u64| from + (i * span).div_ceil(n).min(span) as u32;
    let i = (i as u64).min(n - 1);
    let start = start_of(i).min(to.max(from));
    (start, start_of(i + 1).max(start + 1) - 1)
}

/// Why there is nothing to show for a while.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GapKind {
    /// Before the first row kept.
    NoData,
    Asleep,
    /// Shut down (or restarting).
    Off,
    /// The PC was on, but nothing recorded it.
    NotRecorded,
    Paused,
}

impl GapKind {
    pub fn label(self) -> &'static str {
        match self {
            GapKind::NoData => "No data yet",
            GapKind::Asleep => "PC asleep",
            GapKind::Off => "PC off",
            GapKind::NotRecorded => "Not recorded",
            GapKind::Paused => "Updates paused",
        }
    }
}

/// Missing minutes, inclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gap {
    /// Its part in the range asked for.
    pub from: u32,
    pub to: u32,
    /// All of it: it may begin before the range and end after it.
    pub start: u32,
    pub end: u32,
    pub kind: GapKind,
}

/// The gaps between `from` and `to`. `rows` must be [`tidy`] and hold everything recorded, since
/// the row after a gap says why it is there. `now` is the current minute, still being recorded.
pub fn gaps(rows: &[SysMinute], from: u32, to: u32, now: u32) -> Vec<Gap> {
    let mut out = Vec::new();
    let to = to.min(now.saturating_sub(1));
    let mut push = |a: u32, b: u32, kind| {
        let (start, end) = (a, b.min(now.saturating_sub(1)));
        let (a, b) = (a.max(from), b.min(to));
        if a <= b {
            out.push(Gap { from: a, to: b, start, end, kind });
        }
    };
    let (Some(first), Some(last)) = (rows.first(), rows.last()) else {
        push(from, to, GapKind::NoData);
        return out;
    };
    if first.minute > 0 {
        push(0, first.minute - 1, GapKind::NoData);
    }
    // Only pairs whose gap can reach the range.
    let start = rows.partition_point(|m| m.minute < from).saturating_sub(1);
    for w in rows.get(start..).unwrap_or_default().windows(2) {
        let (a, b) = (&w[0], &w[1]);
        if a.minute > to {
            break;
        }
        if b.minute <= a.minute + 1 {
            continue;
        }
        let (x, y) = (a.minute + 1, b.minute - 1);
        match b.before {
            Before::Recording => push(x, y, GapKind::Asleep),
            Before::Paused => push(x, y, GapKind::Paused),
            // Windows started within the gap: off until then, on but not recorded after.
            Before::Started if b.boot > x => {
                push(x, (b.boot - 1).min(y), GapKind::Off);
                push(b.boot, y, GapKind::NotRecorded);
            }
            Before::Started => push(x, y, GapKind::NotRecorded),
        }
    }
    // The last complete minute may still be on its way to the file.
    if last.minute + 2 < now {
        push(last.minute + 1, u32::MAX, GapKind::NotRecorded);
    }
    out
}

/// A stretch in which one resource was nearly used up.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Busy {
    pub metric: Metric,
    pub from: u32,
    pub to: u32,
    /// The minute with the highest average: where a click goes.
    pub at: u32,
    /// Highest one-minute average, percent.
    pub level: f32,
}

/// From this much of a resource a minute counts as busy.
fn busy_from(metric: Metric) -> Option<f32> {
    match metric {
        Metric::Cpu | Metric::Gpu | Metric::Disk => Some(80.0),
        Metric::Memory => Some(90.0),
        // No fixed limit to compare with.
        Metric::Network => None,
    }
}

/// The `max` busiest stretches of at least two minutes, worst first. Where two resources were busy at once only
/// the worse one is listed.
pub fn busiest(rows: &[SysMinute], from: u32, to: u32, max: usize) -> Vec<Busy> {
    let rows = slice(rows, from, to);
    let mut found: Vec<(f32, Busy)> = Vec::new();
    for metric in Metric::ALL {
        let Some(limit) = busy_from(metric) else { continue };
        let mut run: Option<(f32, Busy)> = None;
        let mut end = |r: Option<(f32, Busy)>| {
            if let Some(r) = r
                && r.1.to > r.1.from
            {
                found.push(r);
            }
        };
        for m in rows {
            let v = metric.of(m).avg;
            if v < limit {
                continue;
            }
            // How far over the limit, as a share of what is left: 100 % is as bad for memory as for CPU.
            let score = 1.0 + (v - limit) / (100.0 - limit) * 4.0;
            match &mut run {
                // One calmer minute doesn't split a stretch.
                Some((s, b)) if m.minute <= b.to + 2 => {
                    *s += score;
                    b.to = m.minute;
                    if v > b.level {
                        (b.level, b.at) = (v, m.minute);
                    }
                }
                _ => {
                    end(run.take());
                    run = Some((score, Busy { metric, from: m.minute, to: m.minute, at: m.minute, level: v }));
                }
            }
        }
        end(run);
    }
    found.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut out: Vec<Busy> = Vec::new();
    for (_, b) in found {
        if out.len() >= max {
            break;
        }
        if !out.iter().any(|o| b.from <= o.to && o.from <= b.to) {
            out.push(b);
        }
    }
    out
}

/// What the table and the chart's app line need, answered by one pass over the files.
#[derive(Clone, Debug, PartialEq)]
pub struct Query {
    /// The minutes the table adds up (the same minute twice for a moment).
    pub from: u32,
    pub to: u32,
    /// The minutes the trend lines cover.
    pub trend_from: u32,
    pub trend_to: u32,
    pub trend_points: usize,
    pub metric: Metric,
}

/// One table row.
#[derive(Clone, Debug, PartialEq)]
pub struct AppUse {
    pub def: Arc<AppDef>,
    /// Averages over the whole range (minutes without the app count as zero), highest peaks.
    pub used: AppMinute,
    /// The metric over the trend range; `None` where nothing was recorded.
    pub trend: Vec<Option<f32>>,
}

/// The answer to a [`Query`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Answer {
    pub apps: Vec<AppUse>,
    pub others: AppMinute,
    /// Minutes in the range that were recorded; 0 means it is all gap.
    pub minutes: u32,
}

#[derive(Clone, Copy, Default)]
struct Total {
    count: u16,
    cpu: (f64, f32),
    mem: (f64, f32),
    disk: (f64, f32),
    net: f64,
    gpu: (f64, f32),
    /// In the table's range (not only in the trend's).
    listed: bool,
}

impl Total {
    fn add(&mut self, a: &AppMinute, w: f64) {
        self.listed = true;
        self.count = self.count.max(a.count);
        for (t, l) in
            [(&mut self.cpu, a.cpu), (&mut self.mem, a.mem_mb), (&mut self.disk, a.disk), (&mut self.gpu, a.gpu)]
        {
            t.0 += f64::from(l.avg) * w;
            t.1 = t.1.max(l.peak);
        }
        self.net += f64::from(a.net) * w;
    }

    fn done(&self, total: f64) -> AppMinute {
        let l = |t: (f64, f32)| Level::new((t.0 / total) as f32, t.1);
        AppMinute {
            count: self.count,
            cpu: l(self.cpu),
            mem_mb: l(self.mem),
            disk: l(self.disk),
            net: (self.net / total) as f32,
            gpu: l(self.gpu),
        }
    }
}

/// Adds up the apps of many minutes, from several files (each numbers its apps its own way).
pub struct Summary {
    q: Query,
    by_app: HashMap<Arc<AppDef>, usize>,
    apps: Vec<(Arc<AppDef>, Total, Vec<f64>)>,
    others: Total,
    /// Seconds recorded in the range, and per trend point.
    weight: f64,
    trend_weight: Vec<f64>,
    minutes: u32,
}

impl Summary {
    pub fn new(q: Query) -> Self {
        let n = q.trend_points.max(1);
        Self {
            q,
            by_app: HashMap::new(),
            apps: Vec::new(),
            others: Total::default(),
            weight: 0.0,
            trend_weight: vec![0.0; n],
            minutes: 0,
        }
    }

    /// The number this summary uses for `def`, to pass to [`Self::add`].
    pub fn app(&mut self, def: AppDef) -> usize {
        if let Some(i) = self.by_app.get(&def) {
            return *i;
        }
        let def = Arc::new(def);
        let i = self.apps.len();
        self.apps.push((def.clone(), Total::default(), vec![0.0; self.trend_weight.len()]));
        self.by_app.insert(def, i);
        i
    }

    /// Whether a minute matters to the query; if not, its apps need not be decoded.
    pub fn wants(&self, minute: u32) -> bool {
        self.listed(minute) || self.trended(minute)
    }

    fn listed(&self, minute: u32) -> bool {
        (self.q.from..=self.q.to).contains(&minute)
    }

    fn trended(&self, minute: u32) -> bool {
        (self.q.trend_from..=self.q.trend_to).contains(&minute)
    }

    /// Adds one minute; `None` as the app is "Other apps".
    pub fn add(&mut self, m: &SysMinute, apps: impl Iterator<Item = (Option<usize>, AppMinute)>) {
        let w = f64::from(m.secs.max(1));
        let (listed, trended) = (self.listed(m.minute), self.trended(m.minute));
        let point = bucket_of(m.minute, self.q.trend_from, self.q.trend_to, self.trend_weight.len());
        if listed {
            self.weight += w;
            self.minutes += 1;
        }
        if trended {
            self.trend_weight[point] += w;
        }
        for (i, a) in apps {
            let Some(i) = i else {
                if listed {
                    self.others.add(&a, w);
                }
                continue;
            };
            let Some((_, total, trend)) = self.apps.get_mut(i) else { continue };
            if listed {
                total.add(&a, w);
            }
            if trended {
                trend[point] += f64::from(self.q.metric.of_app(&a).avg) * w;
            }
        }
    }

    pub fn finish(self) -> Answer {
        let total = self.weight.max(1.0);
        let tw = self.trend_weight;
        let apps = self
            .apps
            .into_iter()
            .filter(|(_, t, _)| t.listed)
            .map(|(def, t, trend)| AppUse {
                def,
                used: t.done(total),
                trend: trend.iter().zip(&tw).map(|(v, w)| (*w > 0.0).then(|| (v / w) as f32)).collect(),
            })
            .collect();
        Answer { apps, others: self.others.done(total), minutes: self.minutes }
    }
}

/// The app that used most of `metric` in an answer.
pub fn top_app(a: &Answer, metric: Metric) -> Option<&AppUse> {
    a.apps.iter().max_by(|x, y| metric.of_app(&x.used).avg.total_cmp(&metric.of_app(&y.used).avg))
}

#[cfg(test)]
mod tests {
    use super::super::DAY;
    use super::*;

    fn at(minute: u32, cpu: f32) -> SysMinute {
        SysMinute {
            minute,
            secs: 60,
            cpu: Level::new(cpu, cpu + 5.0),
            mem_mb: Level::new(50.0, 50.0),
            mem_total_mb: 100.0,
            ..Default::default()
        }
    }

    #[test]
    fn one_row_per_minute() {
        let mut v = vec![at(5, 1.0), at(3, 1.0), SysMinute { secs: 20, ..at(3, 9.0) }, at(4, 1.0)];
        tidy(&mut v);
        assert_eq!(v.iter().map(|m| (m.minute, m.secs)).collect::<Vec<_>>(), [(3, 60), (4, 60), (5, 60)]);
        assert_eq!(slice(&v, 4, 9).len(), 2);
        assert!(slice(&v, 6, 9).is_empty());
        assert!(slice(&v, 9, 2).is_empty());
    }

    #[test]
    fn peaks_survive_shrinking() {
        let mut rows: Vec<SysMinute> = (0..1440).map(|m| at(m, 10.0)).collect();
        rows[700].cpu.peak = 99.0;
        rows.drain(100..400);
        let b = buckets(&rows, 0, 1439, 100, Metric::Cpu);
        assert_eq!(b.len(), 100);
        assert_eq!(b.iter().flatten().map(|l| l.peak).fold(0.0, f32::max), 99.0);
        assert!(b[10].is_none() && b[20].is_none() && b[30].is_some());
        assert!(b.iter().flatten().all(|l| (l.avg - 10.0).abs() < 0.001));
        // More points than minutes: the ones between are empty, none is lost.
        assert_eq!(buckets(&rows[..3], 0, 2, 10, Metric::Cpu).iter().flatten().count(), 3);
        assert_eq!(buckets(&[], 0, 0, 0, Metric::Cpu), [None]);
    }

    #[test]
    fn a_step_per_minute_leaves_none_empty() {
        // The chart is often one step per minute wide; a rounding error here drew false gaps.
        for span in [60, 360, DAY] {
            let rows: Vec<SysMinute> = (0..span).map(|m| at(29_977_325 + m, 10.0)).collect();
            let (from, to) = (rows[0].minute, rows[0].minute + span - 1);
            for n in [span as usize, span as usize - 1, 47, 1] {
                assert!(buckets(&rows, from, to, n, Metric::Cpu).iter().all(Option::is_some), "{span} in {n}");
            }
        }
    }

    #[test]
    fn steps_know_their_minutes() {
        for (from, to, n) in
            [(100, 459, 360), (100, 459, 359), (100, 1539, 450), (7, 66, 60), (7, 7, 1), (0, 43_199, 311)]
        {
            let mut next = from;
            for i in 0..n {
                let (a, b) = bucket_minutes(i, from, to, n);
                assert_eq!(a, next, "step {i} of {n}");
                assert!((a..=b).all(|m| bucket_of(m, from, to, n) == i), "step {i} of {n}");
                next = b + 1;
            }
            assert_eq!(next, to + 1);
        }
        // More steps than minutes: always a minute of the range.
        assert!((0..9).all(|i| (5..=7).contains(&bucket_minutes(i, 5, 7, 9).0)));
    }

    #[test]
    fn totals_and_clicks() {
        let mut rows = vec![at(1, 10.0), SysMinute { secs: 30, ..at(2, 40.0) }, at(9, 90.0)];
        rows[1].cpu.peak = 77.0;
        let t = total(&rows, 0, 5).unwrap();
        assert_eq!((t.cpu.avg, t.cpu.peak, t.mem_mb.avg), (20.0, 77.0, 50.0));
        assert_eq!(total(&rows, 3, 8), None);
        assert_eq!(highest(&rows, 0, 5, Metric::Cpu), Some(2));
        assert_eq!(highest(&rows, 3, 8, Metric::Cpu), None);
    }

    #[test]
    fn gaps_know_their_reason() {
        let start = |minute, boot| SysMinute { before: Before::Started, boot, ..at(minute, 1.0) };
        let rows = [
            start(100, 90),
            at(101, 1.0),
            at(200, 1.0),
            start(300, 250),
            start(400, 250),
            SysMinute { before: Before::Paused, ..at(500, 1.0) },
        ];
        let g =
            |from, to, now| gaps(&rows, from, to, now).into_iter().map(|g| (g.from, g.to, g.kind)).collect::<Vec<_>>();
        use GapKind::*;
        assert_eq!(
            g(50, 600, 601),
            [
                (50, 99, NoData),
                (102, 199, Asleep),
                (201, 249, Off),
                (250, 299, NotRecorded),
                (301, 399, NotRecorded),
                (401, 499, Paused),
                (501, 600, NotRecorded),
            ]
        );
        // A range inside a gap, and one that starts right after a row.
        assert_eq!(g(120, 130, 601), [(120, 130, Asleep)]);
        let whole = |from, to| gaps(&rows, from, to, 601).first().map(|g| (g.start, g.end));
        assert_eq!((whole(120, 130), whole(550, 560)), (Some((102, 199)), Some((501, 600))));
        assert_eq!(g(101, 101, 601), []);
        // The minute being recorded, and the one being written, are no gap.
        assert_eq!(g(500, 600, 502), []);
        assert_eq!(gaps(&[], 1, 5, 100), [Gap { from: 1, to: 5, start: 1, end: 5, kind: NoData }]);
        // Started again right after a restart that took less than the gap.
        let r = [at(10, 1.0), start(20, 20)];
        assert_eq!(gaps(&r, 0, 20, 21)[1..], [Gap { from: 11, to: 19, start: 11, end: 19, kind: Off }]);
    }

    #[test]
    fn busiest_periods() {
        let mut rows: Vec<SysMinute> = (0..600).map(|m| at(m, 10.0)).collect();
        for m in &mut rows[100..110] {
            m.cpu = Level::new(95.0, 100.0);
        }
        rows[105].cpu.avg = 40.0; // one calmer minute
        rows[108].cpu.avg = 99.0;
        rows[200].cpu.avg = 100.0; // a single minute: not a period
        for m in &mut rows[300..303] {
            m.gpu = Level::new(85.0, 90.0);
        }
        for m in &mut rows[102..104] {
            m.disk = Level::new(81.0, 90.0); // at the same time as the CPU
        }
        let b = busiest(&rows, 0, 599, 5);
        assert_eq!(b.len(), 2, "{b:?}");
        assert_eq!((b[0].metric, b[0].from, b[0].to, b[0].at, b[0].level), (Metric::Cpu, 100, 109, 108, 99.0));
        assert_eq!((b[1].metric, b[1].from, b[1].to), (Metric::Gpu, 300, 302));
        assert_eq!(busiest(&rows, 0, 599, 1).len(), 1);
        assert!(busiest(&rows, 400, 599, 5).is_empty());
    }

    fn app(cpu: f32) -> AppMinute {
        AppMinute { count: 1, cpu: Level::new(cpu, cpu * 2.0), ..Default::default() }
    }

    #[test]
    fn apps_over_a_range() {
        let q = Query { from: 10, to: 11, trend_from: 0, trend_to: 19, trend_points: 2, metric: Metric::Cpu };
        let mut s = Summary::new(q);
        let a = s.app(AppDef { name: "a".into(), path: "a".into() });
        let b = s.app(AppDef { name: "b".into(), path: "b".into() });
        // The same app from another file has the same number.
        assert_eq!(s.app(AppDef { name: "a".into(), path: "a".into() }), a);
        assert!(s.wants(0) && !s.wants(20));
        s.add(&at(5, 0.0), [(Some(b), app(8.0))].into_iter());
        s.add(&at(10, 0.0), [(Some(a), app(30.0)), (None, app(4.0))].into_iter());
        s.add(&at(11, 0.0), [(Some(a), app(10.0))].into_iter());
        s.add(&at(12, 0.0), std::iter::empty());
        let r = s.finish();
        assert_eq!((r.minutes, r.apps.len()), (2, 1)); // b only ran outside the range
        assert_eq!(r.apps[0].used.cpu, Level { avg: 20.0, peak: 60.0 });
        assert_eq!(r.others.cpu.avg, 2.0);
        assert_eq!(r.apps[0].trend[0], Some(0.0));
        assert!((r.apps[0].trend[1].unwrap() - 40.0 / 3.0).abs() < 0.01);
        assert_eq!(top_app(&r, Metric::Cpu).map(|x| x.def.name.as_str()), Some("a"));
        assert_eq!(top_app(&Answer::default(), Metric::Cpu), None);
    }
}
