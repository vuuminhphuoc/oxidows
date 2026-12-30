//! Made-up history, so the Timeline page can be laid out, screenshotted and timed without waiting
//! 30 days (`OXI_TASKMGR_TIMELINE_DEMO=1`).

use std::sync::Arc;

use super::{AppDef, AppMinute, Before, DAY, Level, Row, SysMinute};

/// Name, path, processes, usual CPU %, memory in MB, disk in KB/s, GPU %.
const APPS: [(&str, &str, u16, f32, f32, f32, f32); 10] = [
    ("Google Chrome", r"C:\Program Files\Google\Chrome\Application\chrome.exe", 31, 6.0, 4200.0, 900.0, 4.0),
    (
        "Visual Studio Code",
        r"%USERPROFILE%\AppData\Local\Programs\Microsoft VS Code\Code.exe",
        15,
        3.0,
        1600.0,
        500.0,
        1.0,
    ),
    ("Windows Explorer", r"C:\Windows\explorer.exe", 1, 0.6, 168.0, 40.0, 0.0),
    ("Desktop Window Manager", r"C:\Windows\System32\dwm.exe", 1, 1.2, 140.0, 0.0, 2.0),
    ("Host Process for Windows Services", r"C:\Windows\System32\svchost.exe", 86, 1.0, 980.0, 260.0, 0.0),
    (
        "Antimalware Service Executable",
        r"C:\ProgramData\Microsoft\Windows Defender\Platform\MsMpEng.exe",
        1,
        0.8,
        310.0,
        120.0,
        0.0,
    ),
    ("Discord", r"%USERPROFILE%\AppData\Local\Discord\Discord.exe", 6, 1.0, 620.0, 60.0, 0.5),
    ("Spotify", r"%USERPROFILE%\AppData\Roaming\Spotify\Spotify.exe", 5, 0.7, 340.0, 90.0, 0.2),
    ("rustc", r"%USERPROFILE%\.rustup\toolchains\stable\bin\rustc.exe", 8, 0.0, 0.0, 0.0, 0.0),
    ("Blender", r"C:\Program Files\Blender Foundation\Blender\blender.exe", 1, 0.0, 0.0, 0.0, 0.0),
];
const RUSTC: usize = 8;
const BLENDER: usize = 9;

/// A repeatable value in 0..1 for a minute and a seed.
fn noise(minute: u32, seed: u32) -> f32 {
    let mut x = minute.wrapping_mul(0x9E37_79B1) ^ seed.wrapping_mul(0x85EB_CA6B);
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^= x >> 12;
    (x >> 8) as f32 / (1u32 << 24) as f32
}

/// The rows of the last `days` days up to `now` (UTC minutes). The PC sleeps from 00:36 to 07:12
/// local time (`offset` minutes from UTC), compiles most afternoons and renders some evenings.
pub fn rows(now: u32, days: u32, offset: i64) -> impl Iterator<Item = Row> {
    let defs: Vec<Arc<AppDef>> = APPS.iter().map(|a| Arc::new(AppDef { name: a.0.into(), path: a.1.into() })).collect();
    let start = now.saturating_sub(days * DAY);
    let mut first = true;
    (start..now).filter_map(move |minute| {
        let local = i64::from(minute) + offset;
        let of_day = local.rem_euclid(i64::from(DAY)) as u32;
        let day = local.div_euclid(i64::from(DAY)) as u32;
        // Asleep at night, and off for one whole day.
        let days_ago = now.abs_diff(minute) / DAY;
        if (36..432).contains(&of_day) || days_ago == 11 {
            return None;
        }
        let restarted = first || (days_ago == 10 && now.abs_diff(minute + 1) / DAY == 9 && of_day == 0);
        first = false;
        let compile = of_day.abs_diff(845) < 5 + day % 9 || (of_day.abs_diff(1050) < 4 && day.is_multiple_of(3));
        let render = day.is_multiple_of(2) && of_day.abs_diff(1220) < 20;
        let mut apps = Vec::with_capacity(APPS.len());
        let (mut cpu, mut mem, mut disk, mut gpu) = (2.0, 5200.0, 200.0, 0.0f32);
        let wave = 0.6 + 0.8 * noise(minute / 7, 1);
        for (i, a) in APPS.iter().enumerate() {
            let n = noise(minute, i as u32 + 2);
            let (count, c, m, d, g) = match i {
                RUSTC if compile => (a.2, 58.0 + 30.0 * n, 2900.0 + 900.0 * n, 34_000.0 + 20_000.0 * n, 0.0),
                BLENDER if render => (a.2, 14.0 + 6.0 * n, 3800.0, 700.0, 88.0 + 10.0 * n),
                RUSTC | BLENDER => continue,
                _ => (
                    a.2,
                    a.3 * wave * (0.5 + n),
                    a.4 * (0.92 + 0.12 * wave),
                    a.5 * wave * n * 1.6,
                    a.6 * wave * n * 2.0,
                ),
            };
            (cpu, mem, disk, gpu) = (cpu + c, mem + m, disk + d, gpu + g);
            let burst = 1.3 + 1.5 * noise(minute, i as u32 + 40);
            apps.push((
                defs[i].clone(),
                AppMinute {
                    count,
                    cpu: Level::new(c, (c * burst).min(98.0)),
                    mem_mb: Level::new(m, m * 1.02),
                    disk: Level::new(d * 1024.0, d * 1024.0 * burst),
                    net: 0.0,
                    gpu: Level::new(g, (g * burst).min(99.0)),
                },
            ));
        }
        let (cpu, gpu) = (cpu.min(97.0), gpu.min(99.0));
        let net = 1024.0 * (200.0 + 2600.0 * noise(minute / 3, 90) * noise(minute, 91));
        let sys = SysMinute {
            minute,
            secs: 60,
            before: if restarted { Before::Started } else { Before::Recording },
            boot: if restarted { minute.saturating_sub(3) } else { 0 },
            cpu: Level::new(cpu, (cpu * (1.2 + 0.9 * noise(minute, 92))).min(100.0)),
            mem_mb: Level::new(mem, mem * 1.01),
            mem_total_mb: 32_540.0,
            disk: Level::new((disk / 900.0).min(72.0), (disk / 400.0).min(100.0)),
            disk_read: disk * 1024.0 * 0.35,
            disk_write: disk * 1024.0 * 0.65,
            net: Level::new(net, net * 2.2),
            net_down: net * 0.85,
            gpu: Level::new(gpu, (gpu * 1.3).min(100.0)),
            vram_mb: if render { 9200.0 } else { 1434.0 },
        };
        let others = AppMinute {
            count: 120,
            cpu: Level::new(2.0, 2.0),
            mem_mb: Level::new(5200.0, 5200.0),
            disk: Level::new(200.0 * 1024.0, 200.0 * 1024.0),
            ..Default::default()
        };
        Some(Row { sys, apps, others })
    })
}

#[cfg(test)]
mod tests {
    use super::super::view::{GapKind, busiest, gaps, tidy};
    use super::*;

    #[test]
    fn looks_like_a_used_pc() {
        let now = 29_977_325;
        let mut sys: Vec<SysMinute> = rows(now, 30, 420).map(|r| r.sys).collect();
        let n = sys.len();
        tidy(&mut sys);
        assert_eq!(sys.len(), n);
        let g = gaps(&sys, now - 30 * DAY, now, now);
        assert!(g.iter().filter(|g| g.kind == GapKind::Asleep).count() >= 26, "{g:?}");
        assert_eq!(busiest(&sys, now - 30 * DAY, now, 5).len(), 5);
        assert!(sys.iter().all(|m| m.cpu.peak <= 100.0 && m.mem_mb.avg < m.mem_total_mb));
    }
}
