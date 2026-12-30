//! The 30-day timeline: which app used the machine, minute by minute.
//!
//! [`Collector`] turns the sampler's [`Snapshot`](crate::Snapshot)s into one [`Row`] per minute (average
//! and peak), [`codec`] is the file format (one append-only file per day), and [`view`] answers what
//! the Timeline page asks: chart points, gaps, busiest periods, and the apps of a moment or range.
//! Reading and writing the files is `taskmgr-sys`'s job; nothing here touches the OS.

pub mod codec;
mod collect;
pub mod demo;
pub mod view;

pub use collect::{Collector, private_path};

/// Apps kept per minute and per resource; the rest are added up as "Other apps".
pub const TOP_APPS: usize = 8;
/// Of those with a short burst, this many more are kept by their peak.
pub const TOP_PEAKS: usize = 3;
/// Minutes in a day (one file).
pub const DAY: u32 = 24 * 60;

/// Average over a minute (or a longer range) and the highest single sample in it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Level {
    pub avg: f32,
    pub peak: f32,
}

impl Level {
    pub fn new(avg: f32, peak: f32) -> Self {
        Self { avg, peak: peak.max(avg) }
    }
}

/// Why the minutes just before a row are missing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Before {
    /// Nothing special: the previous minute is there, or the PC slept (see [`view::gaps`]).
    #[default]
    Recording,
    /// Recording began with this row (the app was started, or recording was switched on).
    Started,
    /// The update speed was set to Paused.
    Paused,
}

/// The whole machine over one minute.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SysMinute {
    /// Minutes since 1970-01-01 UTC.
    pub minute: u32,
    /// Seconds of the minute that were sampled (1..=60).
    pub secs: u8,
    pub before: Before,
    /// When Windows was started, as a minute; only written with [`Before::Started`], else 0.
    pub boot: u32,
    /// Percent.
    pub cpu: Level,
    /// Megabytes in use.
    pub mem_mb: Level,
    pub mem_total_mb: f32,
    /// Active time in percent.
    pub disk: Level,
    /// Bytes per second.
    pub disk_read: f32,
    pub disk_write: f32,
    /// Bytes per second, sent and received together.
    pub net: Level,
    pub net_down: f32,
    /// Percent.
    pub gpu: Level,
    pub vram_mb: f32,
}

/// One app: every process started from the same exe.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct AppDef {
    /// The name the Processes page shows ("Google Chrome").
    pub name: String,
    /// The exe, with the user's folder written as `%USERPROFILE%`; empty when not readable.
    pub path: String,
}

/// One app over one minute.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AppMinute {
    /// Most processes at once.
    pub count: u16,
    /// Percent of the whole machine.
    pub cpu: Level,
    pub mem_mb: Level,
    /// Bytes per second.
    pub disk: Level,
    /// Bytes per second; 0 unless recorded as administrator.
    pub net: f32,
    /// Percent.
    pub gpu: Level,
}

/// What is written every minute.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub sys: SysMinute,
    pub apps: Vec<(std::sync::Arc<AppDef>, AppMinute)>,
    /// Everything not listed in `apps`, added up (its peaks are not known, so they equal the averages).
    pub others: AppMinute,
}

/// The resource a chart shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Metric {
    #[default]
    Cpu,
    Memory,
    Disk,
    Network,
    Gpu,
}

impl Metric {
    pub const ALL: [Metric; 5] = [Metric::Cpu, Metric::Memory, Metric::Disk, Metric::Network, Metric::Gpu];

    pub fn label(self) -> &'static str {
        match self {
            Metric::Cpu => "CPU",
            Metric::Memory => "Memory",
            Metric::Disk => "Disk",
            Metric::Network => "Network",
            Metric::Gpu => "GPU",
        }
    }

    /// The machine's figure: percent, except Network (bytes per second).
    pub fn of(self, m: &SysMinute) -> Level {
        match self {
            Metric::Cpu => m.cpu,
            Metric::Memory if m.mem_total_mb > 0.0 => {
                let pct = |mb: f32| (mb * 100.0 / m.mem_total_mb).clamp(0.0, 100.0);
                Level::new(pct(m.mem_mb.avg), pct(m.mem_mb.peak))
            }
            Metric::Memory => Level::default(),
            Metric::Disk => m.disk,
            Metric::Network => m.net,
            Metric::Gpu => m.gpu,
        }
    }

    /// An app's figure, in the units of its table column (percent, megabytes or bytes per second).
    pub fn of_app(self, a: &AppMinute) -> Level {
        match self {
            Metric::Cpu => a.cpu,
            Metric::Memory => a.mem_mb,
            Metric::Disk => a.disk,
            Metric::Network => Level::new(a.net, a.net),
            Metric::Gpu => a.gpu,
        }
    }
}

/// Year, month, day, hour and minute of a (local) minute count.
pub fn civil(minute: i64) -> (i64, u32, u32, u32, u32) {
    let days = minute.div_euclid(i64::from(DAY));
    let rest = minute.rem_euclid(i64::from(DAY)) as u32;
    // Civil from days (Howard Hinnant), as in `format_filetime`.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(month <= 2), month, day, rest / 60, rest % 60)
}

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// "14:05" for a local minute.
pub fn clock(minute: i64) -> String {
    let (_, _, _, h, m) = civil(minute);
    format!("{h:02}:{m:02}")
}

/// "29 Dec" for a local minute.
pub fn day_label(minute: i64) -> String {
    let (_, month, day, ..) = civil(minute);
    format!("{day} {}", MONTHS[(month as usize).clamp(1, 12) - 1])
}

/// "Today", "Yesterday" or "29 Dec", relative to `now` (both local).
pub fn relative_day(minute: i64, now: i64) -> String {
    let day = |m: i64| m.div_euclid(i64::from(DAY));
    match day(now) - day(minute) {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        _ => day_label(minute),
    }
}

/// The day a file covers (days since 1970-01-01 UTC) as its name: `2026-12-30.oxt`.
pub fn file_name(day: u32) -> String {
    let (y, m, d, ..) = civil(i64::from(day) * i64::from(DAY));
    format!("{y:04}-{m:02}-{d:02}.oxt")
}

/// The day of a file named by [`file_name`]; `None` for any other file.
pub fn day_of_file(name: &str) -> Option<u32> {
    let stem = name.strip_suffix(".oxt")?;
    let mut it = stem.split('-');
    let (y, m, d) = (it.next()?, it.next()?, it.next()?);
    if it.next().is_some() || y.len() != 4 || m.len() != 2 || d.len() != 2 {
        return None;
    }
    let (y, m, d): (i64, i64, i64) = (y.parse().ok()?, m.parse().ok()?, d.parse().ok()?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // Days from civil (Howard Hinnant).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let day = u32::try_from(era * 146_097 + doe - 719_468).ok()?;
    (file_name(day) == name).then_some(day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        // 2026-12-30 14:05 UTC.
        let m = 1_798_639_500 / 60;
        assert_eq!(civil(m), (2026, 12, 30, 14, 5));
        assert_eq!((clock(m).as_str(), day_label(m).as_str()), ("14:05", "30 Dec"));
        assert_eq!(relative_day(m - 14 * 60 - 6, m), "Yesterday");
        assert_eq!(relative_day(m - 14 * 60 - 5, m), "Today");
        assert_eq!(relative_day(m - 3 * 1440, m), "27 Dec");
        let day = (m / 1440) as u32;
        assert_eq!(file_name(day), "2026-12-30.oxt");
        for d in [0, 58, 59, 60, 11_016, day, day + 1, day + 800] {
            assert_eq!(day_of_file(&file_name(d)), Some(d));
        }
        for bad in [
            "",
            "timeline.lock",
            "2026-12-30",
            "2026-02-30.oxt",
            "2026-13-01.oxt",
            "2026-12-30-1.oxt",
            "+026-12-30.oxt",
        ] {
            assert_eq!(day_of_file(bad), None, "{bad}");
        }
    }

    #[test]
    fn metrics() {
        let m = SysMinute { mem_mb: Level::new(8192.0, 9000.0), mem_total_mb: 16384.0, ..Default::default() };
        assert_eq!(Metric::Memory.of(&m).avg, 50.0);
        assert_eq!(Metric::Memory.of(&SysMinute::default()), Level::default());
    }
}
