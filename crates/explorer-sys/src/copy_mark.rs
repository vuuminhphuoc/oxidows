//! Tells whether a copy is still the very one that was made, with nobody's work in it since: what
//! Ctrl+Z asks before it takes a copy away.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::Metadata;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime};

/// A copy as it was when it was made: which item on the drive it is, and the name, size and times of
/// every file in it. Its contents are not read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CopyMark(u64);

impl CopyMark {
    /// Of `copy`, just made from `source` (`None`: not on a drive, as in an archive). An error when it
    /// can't be read, or already holds something else than `source` does: someone worked on it while
    /// the rest was being copied.
    pub fn of(copy: &Path, source: Option<&Path>) -> io::Result<Self> {
        if let Some(s) = source
            && !is_copy_of(copy, &std::fs::symlink_metadata(copy)?, s, &std::fs::symlink_metadata(s)?)?
        {
            return Err(io::Error::other("not what was copied"));
        }
        Self::read(copy, false)
    }

    /// `p` is that copy, unchanged. `false` whenever that is not certain.
    pub fn still_fits(self, p: &Path) -> bool {
        Self::read(p, true).is_ok_and(|now| now == self)
    }

    /// `exact`: ask each file, not its folder, which may show an old size while the file is open.
    fn read(p: &Path, exact: bool) -> io::Result<Self> {
        let mut h = DefaultHasher::new();
        crate::imp::file_id(p)?.hash(&mut h);
        add(p, &std::fs::symlink_metadata(p)?, exact, &mut h)?;
        Ok(Self(h.finish()))
    }
}

/// What a folder holds, in a fixed order.
fn entries(dir: &Path) -> io::Result<Vec<(OsString, Metadata)>> {
    let mut all = std::fs::read_dir(dir)?
        .map(|e| e.and_then(|e| Ok((e.file_name(), e.metadata()?))))
        .collect::<io::Result<Vec<_>>>()?;
    all.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(all)
}

fn add(p: &Path, m: &Metadata, exact: bool, h: &mut DefaultHasher) -> io::Result<()> {
    (m.is_dir(), m.is_symlink(), m.created().ok()).hash(h);
    if !m.is_dir() {
        // A folder's own time also changes when something only looks into it.
        (m.len(), m.modified()?).hash(h);
        return Ok(());
    }
    let all = entries(p)?;
    all.len().hash(h);
    for (name, m) in all {
        name.hash(h);
        let path = p.join(&name);
        let m = if exact { std::fs::symlink_metadata(&path)? } else { m };
        add(&path, &m, exact, h)?;
    }
    Ok(())
}

/// Nothing is in `copy` that isn't in `source`. Less may be: the copying was cancelled, a file skipped.
fn is_copy_of(copy: &Path, c: &Metadata, source: &Path, s: &Metadata) -> io::Result<bool> {
    if s.is_symlink() {
        // Windows copies what the link leads to.
        return Ok(true);
    }
    if c.is_dir() != s.is_dir() {
        return Ok(false);
    }
    if !c.is_dir() {
        return Ok(
            same_file(c, s)? || same_file(&std::fs::symlink_metadata(copy)?, &std::fs::symlink_metadata(source)?)?
        );
    }
    let in_source: HashMap<OsString, Metadata> = entries(source)?.into_iter().collect();
    for (name, c) in entries(copy)? {
        let Some(s) = in_source.get(&name) else { return Ok(false) };
        if !is_copy_of(&copy.join(&name), &c, &source.join(&name), s)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// A copy keeps the time of its source, rounded to two seconds on some drives.
fn same_file(a: &Metadata, b: &Metadata) -> io::Result<bool> {
    let apart = |a: SystemTime, b: SystemTime| a.duration_since(b).unwrap_or_else(|e| e.duration());
    Ok(a.len() == b.len() && apart(a.modified()?, b.modified()?) <= Duration::from_secs(2))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("oxi-mark-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn set_time(p: &Path, secs: u64) {
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
        fs::File::options().write(true).open(p).unwrap().set_modified(t).unwrap();
    }

    /// As Windows does it: the copy keeps the time.
    fn copy(from: &Path, to: &Path) {
        fs::copy(from, to).unwrap();
        fs::File::options()
            .write(true)
            .open(to)
            .unwrap()
            .set_modified(from.metadata().unwrap().modified().unwrap())
            .unwrap();
    }

    #[test]
    fn a_file_that_was_worked_on_is_told_apart() {
        let d = scratch("file");
        let (a, b) = (d.join("a.txt"), d.join("a - Copy.txt"));
        fs::write(&a, "one").unwrap();
        set_time(&a, 1_700_000_000);
        copy(&a, &b);
        let mark = CopyMark::of(&b, Some(&a)).unwrap();
        assert!(mark.still_fits(&b));
        // The original has the same contents, but it is another file, even under the copy's name.
        assert!(!mark.still_fits(&a));
        fs::rename(&b, d.join("elsewhere.txt")).unwrap();
        assert!(!mark.still_fits(&b));
        fs::rename(&a, &b).unwrap();
        assert!(!mark.still_fits(&b));
        fs::rename(&b, &a).unwrap();
        fs::rename(d.join("elsewhere.txt"), &b).unwrap();
        assert!(mark.still_fits(&b));
        // Written again, to the same length.
        fs::write(&b, "two").unwrap();
        assert!(!mark.still_fits(&b));
        // Worked on before the copying was over: never ours to take away.
        assert!(CopyMark::of(&b, Some(&a)).is_err());
        assert!(CopyMark::of(&b, None).is_ok() && CopyMark::of(&d.join("gone"), None).is_err());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_folder_is_as_untouched_as_all_that_is_in_it() {
        let d = scratch("folder");
        let (a, b) = (d.join("a"), d.join("a - Copy"));
        for dir in [&a, &b] {
            fs::create_dir_all(dir.join("in")).unwrap();
        }
        for f in ["1.txt", "2.txt"] {
            fs::write(a.join("in").join(f), f).unwrap();
            set_time(&a.join("in").join(f), 1_700_000_000);
        }
        // Cancelled after the first file.
        copy(&a.join("in").join("1.txt"), &b.join("in").join("1.txt"));
        assert!(CopyMark::of(&b, Some(&a)).unwrap().still_fits(&b));
        copy(&a.join("in").join("2.txt"), &b.join("in").join("2.txt"));
        let mark = CopyMark::of(&b, Some(&a)).unwrap();
        assert!(mark.still_fits(&b));

        fs::write(b.join("in").join("mine.txt"), "new").unwrap();
        assert!(!mark.still_fits(&b) && CopyMark::of(&b, Some(&a)).is_err());
        fs::remove_file(b.join("in").join("mine.txt")).unwrap();
        assert!(mark.still_fits(&b));
        fs::write(b.join("in").join("2.txt"), "22222").unwrap();
        assert!(!mark.still_fits(&b) && CopyMark::of(&b, Some(&a)).is_err());
        fs::remove_dir_all(&d).unwrap();
    }
}
