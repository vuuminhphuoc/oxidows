//! The day file: an 8-byte header, then frames of `length, CRC-32, payload`. A frame is either an
//! app definition (its number in this file, name and path) or one minute. Numbers are LEB128
//! varints, so an idle minute is small. Files are only ever appended to; a frame cut short by a
//! crash or power loss fails its length or CRC check and reading stops before it.

use super::{AppDef, AppMinute, Before, Level, SysMinute};

const MAGIC: &[u8; 4] = b"OXTL";
/// Raise it when old readers would misread a new file.
pub const VERSION: u8 = 1;
pub const HEADER_LEN: usize = 8;
/// A sanity limit for a frame (a minute is about 300 bytes).
const MAX_FRAME: usize = 64 * 1024;
const KIND_APP: u8 = 1;
const KIND_MINUTE: u8 = 2;

pub fn header() -> [u8; HEADER_LEN] {
    let mut h = [0; HEADER_LEN];
    h[..4].copy_from_slice(MAGIC);
    h[4] = VERSION;
    h
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeaderError {
    /// Empty, cut short or something else entirely: safe to start over.
    NotATimeline,
    /// Written by a newer oxidows: leave it alone.
    Newer(u8),
}

pub fn check_header(bytes: &[u8]) -> Result<(), HeaderError> {
    if bytes.len() < HEADER_LEN || !bytes.starts_with(MAGIC) {
        return Err(HeaderError::NotATimeline);
    }
    match bytes[4] {
        VERSION => Ok(()),
        0 => Err(HeaderError::NotATimeline),
        v => Err(HeaderError::Newer(v)),
    }
}

const fn crc_table() -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
}

static CRC: [u32; 256] = crc_table();

/// CRC-32 (IEEE), as in zip and PNG.
pub fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0u32, |c, b| CRC[((c ^ u32::from(*b)) & 0xff) as usize] ^ (c >> 8))
}

fn put(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Tenths, for percentages.
fn put_pct(out: &mut Vec<u8>, v: f32) {
    put(out, (v.clamp(0.0, 1000.0) * 10.0).round() as u64);
}

/// Whole units (megabytes).
fn put_unit(out: &mut Vec<u8>, v: f32) {
    put(out, v.max(0.0).round() as u64);
}

/// Bytes per second as KB/s; a trickle still counts as 1.
fn put_rate(out: &mut Vec<u8>, v: f32) {
    let kb = (v.max(0.0) / 1024.0).round() as u64;
    put(out, if v >= 1.0 { kb.max(1) } else { 0 });
}

fn frame(out: &mut Vec<u8>, payload: &[u8]) {
    put(out, payload.len() as u64);
    out.extend_from_slice(&crc32(payload).to_le_bytes());
    out.extend_from_slice(payload);
}

/// Cuts to at most `max` bytes on a character boundary.
fn cut(s: &str, max: usize) -> &str {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Appends the definition of app number `id` (1 and up; 0 is "Other apps").
pub fn write_app(out: &mut Vec<u8>, id: u32, app: &AppDef) {
    let mut p = vec![KIND_APP];
    put(&mut p, u64::from(id));
    for s in [cut(&app.name, 512), cut(&app.path, 2048)] {
        put(&mut p, s.len() as u64);
        p.extend_from_slice(s.as_bytes());
    }
    frame(out, &p);
}

/// Appends one minute. `apps` pairs each app's number in this file with its figures.
pub fn write_minute(out: &mut Vec<u8>, m: &SysMinute, others: &AppMinute, apps: &[(u32, AppMinute)]) {
    let mut p = vec![KIND_MINUTE];
    put(&mut p, u64::from(m.minute));
    p.push(m.secs);
    p.push(match m.before {
        Before::Recording => 0,
        Before::Started => 1,
        Before::Paused => 2,
    });
    put(&mut p, u64::from(m.boot));
    put_pct(&mut p, m.cpu.avg);
    put_pct(&mut p, m.cpu.peak);
    put_unit(&mut p, m.mem_mb.avg);
    put_unit(&mut p, m.mem_mb.peak);
    put_unit(&mut p, m.mem_total_mb);
    put_pct(&mut p, m.disk.avg);
    put_pct(&mut p, m.disk.peak);
    put_rate(&mut p, m.disk_read);
    put_rate(&mut p, m.disk_write);
    put_rate(&mut p, m.net.avg);
    put_rate(&mut p, m.net.peak);
    put_rate(&mut p, m.net_down);
    put_pct(&mut p, m.gpu.avg);
    put_pct(&mut p, m.gpu.peak);
    put_unit(&mut p, m.vram_mb);
    put(&mut p, apps.len() as u64 + 1);
    put_app(&mut p, 0, others);
    for (id, a) in apps {
        put_app(&mut p, *id, a);
    }
    frame(out, &p);
}

/// The figures of one app: a bit mask of the ones that aren't zero, then those.
fn put_app(p: &mut Vec<u8>, id: u32, a: &AppMinute) {
    put(p, u64::from(id));
    put(p, u64::from(a.count));
    let figures =
        [a.cpu.avg, a.cpu.peak, a.mem_mb.avg, a.mem_mb.peak, a.disk.avg, a.disk.peak, a.net, a.gpu.avg, a.gpu.peak];
    let (mut mask, mut body) = (0u64, Vec::with_capacity(18));
    for (i, v) in figures.into_iter().enumerate() {
        let at = body.len();
        match i {
            0 | 1 | 7 | 8 => put_pct(&mut body, v),
            2 | 3 => put_unit(&mut body, v),
            _ => put_rate(&mut body, v),
        }
        if body[at..] == [0] {
            body.truncate(at);
        } else {
            mask |= 1 << i;
        }
    }
    put(p, mask);
    p.extend_from_slice(&body);
}

/// Reads varints and bytes; every read fails softly at the end.
#[derive(Clone, Copy)]
struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn byte(&mut self) -> Option<u8> {
        let (b, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(*b)
    }

    fn num(&mut self) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.byte()?;
            v |= u64::from(b & 0x7f) << shift;
            if b < 0x80 {
                return Some(v);
            }
        }
        None
    }

    fn u32(&mut self) -> Option<u32> {
        u32::try_from(self.num()?).ok()
    }

    fn pct(&mut self) -> Option<f32> {
        Some(self.num()? as f32 / 10.0)
    }

    fn unit(&mut self) -> Option<f32> {
        Some(self.num()? as f32)
    }

    fn rate(&mut self) -> Option<f32> {
        Some(self.num()? as f32 * 1024.0)
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(a)
    }

    fn text(&mut self) -> Option<String> {
        let n = usize::try_from(self.num()?).ok()?;
        Some(String::from_utf8_lossy(self.take(n)?).into_owned())
    }
}

/// One frame of a file.
pub enum Record<'a> {
    App(u32, AppDef),
    Minute(SysMinute, Apps<'a>),
}

/// The apps of a minute, decoded only when iterated: `(number in this file, figures)`, where
/// number 0 is "Other apps".
#[derive(Clone, Copy)]
pub struct Apps<'a> {
    cur: Cursor<'a>,
    left: u64,
}

impl Iterator for Apps<'_> {
    type Item = (u32, AppMinute);

    fn next(&mut self) -> Option<Self::Item> {
        self.left = self.left.checked_sub(1)?;
        let c = &mut self.cur;
        let id = c.u32()?;
        let count = c.num()?.min(u64::from(u16::MAX)) as u16;
        let mask = c.num()?;
        let has = |i: u32| mask & (1 << i) != 0;
        let mut v = [0f32; 9];
        for (i, slot) in v.iter_mut().enumerate() {
            if has(i as u32) {
                *slot = match i {
                    0 | 1 | 7 | 8 => c.pct()?,
                    2 | 3 => c.unit()?,
                    _ => c.rate()?,
                };
            }
        }
        let l = |a: usize| Level { avg: v[a], peak: v[a + 1] };
        Some((id, AppMinute { count, cpu: l(0), mem_mb: l(2), disk: l(4), net: v[6], gpu: l(7) }))
    }
}

/// Walks a file's frames, stopping at the first broken one.
pub struct Scan<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Scan<'a> {
    /// `bytes` is the whole file; check its header with [`check_header`] first.
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: HEADER_LEN.min(bytes.len()) }
    }

    /// Where the frames read so far end: after the last [`Iterator::next`], the length worth keeping.
    pub fn valid_len(&self) -> usize {
        self.pos
    }
}

fn parse(payload: &[u8]) -> Option<Record<'_>> {
    let mut c = Cursor(payload);
    match c.byte()? {
        KIND_APP => {
            let id = c.u32()?;
            Some(Record::App(id, AppDef { name: c.text()?, path: c.text()? }))
        }
        KIND_MINUTE => {
            let m = SysMinute {
                minute: c.u32()?,
                secs: c.byte()?,
                before: match c.byte()? {
                    1 => Before::Started,
                    2 => Before::Paused,
                    _ => Before::Recording,
                },
                boot: c.u32()?,
                cpu: Level { avg: c.pct()?, peak: c.pct()? },
                mem_mb: Level { avg: c.unit()?, peak: c.unit()? },
                mem_total_mb: c.unit()?,
                disk: Level { avg: c.pct()?, peak: c.pct()? },
                disk_read: c.rate()?,
                disk_write: c.rate()?,
                net: Level { avg: c.rate()?, peak: c.rate()? },
                net_down: c.rate()?,
                gpu: Level { avg: c.pct()?, peak: c.pct()? },
                vram_mb: c.unit()?,
            };
            let left = c.num()?;
            Some(Record::Minute(m, Apps { cur: c, left }))
        }
        _ => None,
    }
}

impl<'a> Iterator for Scan<'a> {
    type Item = Record<'a>;

    fn next(&mut self) -> Option<Record<'a>> {
        let rest = self.bytes.get(self.pos..)?;
        let mut c = Cursor(rest);
        let len = usize::try_from(c.num()?).ok().filter(|n| *n <= MAX_FRAME)?;
        let crc = u32::from_le_bytes(c.take(4)?.try_into().ok()?);
        let payload = c.take(len)?;
        if crc32(payload) != crc {
            return None;
        }
        let r = parse(payload)?;
        self.pos = self.bytes.len() - c.0.len();
        Some(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(n: u16) -> AppMinute {
        AppMinute {
            count: n,
            cpu: Level::new(12.5, 71.3),
            mem_mb: Level::new(2900.0, 3000.0),
            disk: Level::new(35.0 * 1024.0 * 1024.0, 80.0 * 1024.0 * 1024.0),
            net: 0.0,
            gpu: Level::new(0.0, 3.0),
        }
    }

    fn minute(i: u32) -> SysMinute {
        SysMinute {
            minute: 29_977_325 + i,
            secs: 60,
            before: if i == 0 { Before::Started } else { Before::Recording },
            boot: if i == 0 { 29_970_000 } else { 0 },
            cpu: Level::new(71.0, 98.4),
            mem_mb: Level::new(19_800.0, 20_100.0),
            mem_total_mb: 32_540.0,
            disk: Level::new(38.0, 100.0),
            disk_read: 1024.0 * 1024.0,
            disk_write: 40.0 * 1024.0 * 1024.0,
            net: Level::new(1.2 * 1024.0 * 1024.0, 4096.0 * 1024.0),
            net_down: 1024.0 * 1024.0,
            gpu: Level::new(6.0, 11.0),
            vram_mb: 1434.0,
        }
    }

    fn sample(n: u32) -> Vec<u8> {
        let mut f = header().to_vec();
        write_app(&mut f, 1, &AppDef { name: "Ứng dụng".into(), path: r"%USERPROFILE%\a.exe".into() });
        for i in 0..n {
            write_minute(&mut f, &minute(i), &app(200), &[(1, app(8))]);
        }
        f
    }

    #[test]
    fn crc_known_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn round_trip() {
        let f = sample(3);
        assert_eq!(check_header(&f), Ok(()));
        let mut s = Scan::new(&f);
        let Some(Record::App(1, d)) = s.next() else { panic!("app first") };
        assert_eq!((d.name.as_str(), d.path.as_str()), ("Ứng dụng", r"%USERPROFILE%\a.exe"));
        for i in 0..3 {
            let Some(Record::Minute(m, apps)) = s.next() else { panic!("minute {i}") };
            let want = minute(i);
            assert_eq!((m.minute, m.secs, m.before, m.boot), (want.minute, 60, want.before, want.boot));
            assert!((m.net.avg - want.net.avg).abs() <= 512.0);
            assert_eq!(SysMinute { net: want.net, ..m }, want);
            let v: Vec<_> = apps.collect();
            assert_eq!(v, vec![(0, app(200)), (1, app(8))]);
        }
        assert!(s.next().is_none());
        assert_eq!(s.valid_len(), f.len());
    }

    #[test]
    fn stops_at_a_cut_or_damaged_frame() {
        let whole = sample(4);
        let two = sample(2).len();
        let three = sample(3).len();
        // Cut anywhere inside the third minute: the first two survive.
        for cut in two..three {
            let mut s = Scan::new(&whole[..cut]);
            assert_eq!(s.by_ref().count(), 3, "cut at {cut}");
            assert_eq!(s.valid_len(), two);
        }
        let mut bad = whole.clone();
        bad[two + 12] ^= 0x40;
        let mut s = Scan::new(&bad);
        assert_eq!(s.by_ref().count(), 3);
        assert_eq!(s.valid_len(), two);
        // Zeros (a file extended but never written before power loss) are not frames.
        let mut zeros = sample(1);
        let end = zeros.len();
        zeros.extend([0; 64]);
        let mut s = Scan::new(&zeros);
        assert_eq!(s.by_ref().count(), 2);
        assert_eq!(s.valid_len(), end);
    }

    #[test]
    fn never_panics_on_noise() {
        let mut x = 0x2545_F491u32;
        for n in 0..400 {
            let mut f = header().to_vec();
            for _ in 0..n {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                f.push(x as u8);
            }
            for r in Scan::new(&f) {
                if let Record::Minute(_, apps) = r {
                    let _ = apps.count();
                }
            }
            if let Some(Record::Minute(_, apps)) = parse(&f[HEADER_LEN..]) {
                let _ = apps.count();
            }
        }
    }

    #[test]
    fn headers() {
        assert_eq!(check_header(b""), Err(HeaderError::NotATimeline));
        assert_eq!(check_header(b"PK\x03\x04aaaa"), Err(HeaderError::NotATimeline));
        assert_eq!(check_header(b"OXTL\x09\0\0\0"), Err(HeaderError::Newer(9)));
        assert_eq!(check_header(&header()), Ok(()));
    }

    #[test]
    fn small_and_odd_values() {
        let mut f = header().to_vec();
        let tiny = AppMinute { net: 3.0, cpu: Level { avg: f32::NAN, peak: -1.0 }, ..Default::default() };
        write_minute(&mut f, &SysMinute::default(), &tiny, &[]);
        let Some(Record::Minute(_, mut apps)) = Scan::new(&f).next() else { panic!() };
        let (_, a) = apps.next().unwrap();
        assert_eq!((a.net, a.cpu), (1024.0, Level::default()));
        assert_eq!(cut("héllo", 2), "h");
        // A minute of an idle PC with 27 apps stays small.
        let mut f = Vec::new();
        let apps: Vec<_> = (1..=27).map(|i| (i, app(1))).collect();
        write_minute(&mut f, &minute(1), &app(100), &apps);
        assert!(f.len() < 700, "{}", f.len());
    }
}
