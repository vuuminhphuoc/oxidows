//! The parts of fast copy and delete that need no OS: which paths qualify, in what order files
//! are copied, and the Recycle Bin's own names and records. `explorer-sys::fastops` does the work.

use std::path::{Component, Path, PathBuf};

use crate::path_key_with;

/// Attributes of items whose content is (or may be) only in the cloud: OFFLINE, RECALL_ON_OPEN
/// and RECALL_ON_DATA_ACCESS. Reading or moving one can start a download.
pub const CLOUD_ATTRS: u32 = 0x1000 | 0x4_0000 | 0x40_0000;

/// Below this many files Windows' own engine is quick enough, and keeps its own dialogs.
pub const MIN_FILES: usize = 32;

/// Files at least this big are copied first, so none of them is left running alone at the end.
const BIG: u64 = 8 << 20;

/// `C:\folder\item`: a drive letter and ordinary names. Anything else (shares, `\\?\` paths, `..`,
/// a drive root, streams, 8.3 short names) is left to Windows.
pub fn is_plain_drive_path(p: &str) -> bool {
    let b = p.as_bytes();
    if b.len() < 4 || !b[0].is_ascii_alphabetic() || b[1] != b':' || b[2] != b'\\' {
        return false;
    }
    p[3..].split('\\').all(|name| {
        !name.is_empty()
            && name != "."
            && name != ".."
            && !name.contains(['/', ':', '*', '?', '"', '<', '>', '|', '\u{FFFD}'])
            && !looks_like_short_name(name)
    })
}

/// `PROGRA~1`: may be the 8.3 name of something else, and a record must hold the real one.
fn looks_like_short_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name);
    name.len() <= 12
        && stem.rsplit_once('~').is_some_and(|(a, n)| {
            !a.is_empty() && !n.is_empty() && stem.len() <= 8 && n.bytes().all(|c| c.is_ascii_digit())
        })
}

/// Whether an ordinary Windows path to `p` reaches something else: Windows drops a dot at the end
/// of any name in it, and dots and spaces at the end of the last one. "Studio Inc." made by another
/// system would become its neighbour "Studio Inc".
pub fn loses_its_ending(p: &str) -> bool {
    let p = p.trim_end_matches(['\\', '/']);
    p.ends_with(' ') || p.split(['\\', '/']).any(|name| name.ends_with('.') && !matches!(name, "." | ".."))
}

/// `child` is `parent` or inside it, ignoring case.
pub fn is_same_or_inside(child: &Path, parent: &Path) -> bool {
    let (c, p) = (path_key_with(child, true), path_key_with(parent, true));
    !p.is_empty() && c.strip_prefix(&p).is_some_and(|rest| rest.is_empty() || rest.starts_with(['\\', '/']))
}

/// Whether two of `paths` have the same last name, ignoring case (they would land on each other).
pub fn has_same_names(paths: &[PathBuf]) -> bool {
    let mut seen = std::collections::HashSet::new();
    paths.iter().any(|p| !seen.insert(p.file_name().map(|n| n.to_string_lossy().to_lowercase())))
}

/// How deep a relative path is ("a\b" = 2).
pub fn depth(rel: &Path) -> usize {
    rel.components().filter(|c| matches!(c, Component::Normal(_))).count()
}

/// The order to copy `files` in, given as (folder, size): big files first, then one from each folder
/// in turn. Threads that write into the same folder wait for each other, so spreading them is faster.
pub fn copy_order(files: &[(u32, u64)]) -> Vec<u32> {
    let mut nth: std::collections::HashMap<u32, u32> = std::collections::HashMap::new();
    let mut keyed: Vec<((u8, u64, u32), u32)> = files
        .iter()
        .enumerate()
        .map(|(i, &(dir, size))| {
            let i = i as u32;
            if size >= BIG {
                return ((0, u64::MAX - size, 0), i);
            }
            let n = nth.entry(dir).or_insert(0);
            *n += 1;
            ((1, u64::from(*n), dir), i)
        })
        .collect();
    keyed.sort_unstable();
    keyed.into_iter().map(|(_, i)| i).collect()
}

/// Names of a recycled item's data and record: `$RXXXXXX.ext` and `$IXXXXXX.ext`, as Windows makes
/// them. `seed` gives the six characters.
pub fn bin_names(item_name: &str, mut seed: u64) -> (String, String) {
    const LETTERS: &[u8; 36] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let six: String = (0..6)
        .map(|_| {
            let c = LETTERS[(seed % 36) as usize] as char;
            seed /= 36;
            c
        })
        .collect();
    // A dot or space at the end would be dropped when the shell looks the item up.
    let ext = match item_name.rsplit_once('.') {
        Some((_, e)) if !e.trim_end().is_empty() => format!(".{}", e.trim_end()),
        _ => String::new(),
    };
    (format!("$R{six}{ext}"), format!("$I{six}{ext}"))
}

/// The record (`$I…`, version 2, Windows 10 and later) of an item of `size` bytes deleted from
/// `original` at `deleted` (100 ns steps since 1601, UTC).
pub fn bin_record(size: u64, deleted: u64, original: &str) -> Vec<u8> {
    let path: Vec<u16> = original.encode_utf16().chain(Some(0)).collect();
    let mut b = Vec::with_capacity(28 + path.len() * 2);
    b.extend(2u64.to_le_bytes());
    b.extend(size.to_le_bytes());
    b.extend(deleted.to_le_bytes());
    b.extend((path.len() as u32).to_le_bytes());
    for c in path {
        b.extend(c.to_le_bytes());
    }
    b
}

/// A binary SID as text ("S-1-5-21-…"), the name of a user's folder in the Recycle Bin.
pub fn sid_text(sid: &[u8]) -> Option<String> {
    let (&revision, &count) = (sid.first()?, sid.get(1)?);
    let authority = sid.get(2..8)?.iter().fold(0u64, |a, &b| (a << 8) | u64::from(b));
    let subs = sid.get(8..8 + usize::from(count) * 4)?;
    let mut s = format!("S-{revision}-{authority}");
    for sub in subs.as_chunks::<4>().0 {
        s.push_str(&format!("-{}", u32::from_le_bytes(*sub)));
    }
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_ordinary_drive_paths_qualify() {
        for ok in
            [r"C:\a", r"d:\Dự án\node_modules", r"C:\x\~$report.docx", r"C:\x\backup~2026-final.zip", r"C:\x\end."]
        {
            assert!(is_plain_drive_path(ok), "{ok}");
        }
        for no in [
            r"C:\",
            "C:",
            r"\\server\share\x",
            r"\\?\C:\x",
            r"C:\a\..\b",
            r"C:\a\.\b",
            r"C:\a\\b",
            r"C:\a\",
            "C:/a/b",
            r"C:\a/b",
            r"C:\file.txt:stream",
            r"C:\Users\RUNNER~1\x",
            r"C:\x\LONGNA~1.TXT",
            "C:\\bad\u{FFFD}name",
            "::shell\\x",
            "",
            "é:\\x",
        ] {
            assert!(!is_plain_drive_path(no), "{no}");
        }
    }

    #[test]
    fn inside_and_same_names() {
        let p = Path::new;
        assert!(is_same_or_inside(p(r"C:\A\b"), p(r"c:\a")));
        assert!(is_same_or_inside(p(r"C:\a\"), p(r"C:\A")));
        assert!(!is_same_or_inside(p(r"C:\ab"), p(r"C:\a")));
        assert!(!is_same_or_inside(p(r"C:\a"), p(r"C:\a\b")));
        assert!(!is_same_or_inside(p(r"C:\a"), p("")));
        let v = |s: &[&str]| s.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert!(has_same_names(&v(&["/x/Read.me", "/y/read.ME"])));
        assert!(!has_same_names(&v(&["/x/a", "/x/b"])));
    }

    #[test]
    fn names_windows_would_shorten() {
        for p in [r"C:\x\Studio Inc.", r"C:\x\Studio Inc.\a.txt", r"C:\x\end ", r"C:\x\end. ", r"C:\x\Inc.\"] {
            assert!(loses_its_ending(p), "{p}");
        }
        for p in
            [r"C:\x\Studio Inc", r"C:\x y\a.txt", r"C:\x \a.txt", r"C:\", r"C:\x\.git", r"\\nas\share\a", r"C:\x\..\a"]
        {
            assert!(!loses_its_ending(p), "{p}");
        }
    }

    #[test]
    fn copies_big_files_first_then_takes_turns() {
        // Folder 0: three small files; folder 1: one small and two big.
        let files = [(0, 1), (0, 2), (0, 3), (1, 4), (1, 9 << 20), (1, 20 << 20)];
        assert_eq!(copy_order(&files), [5, 4, 0, 3, 1, 2]);
        assert!(copy_order(&[]).is_empty());
    }

    #[test]
    fn bin_names_keep_the_extension() {
        let (r, i) = bin_names("photo.jpg", 0);
        assert_eq!((r.as_str(), i.as_str()), ("$RAAAAAA.jpg", "$IAAAAAA.jpg"));
        assert_eq!(bin_names("node_modules", 35).0, "$R9AAAAA");
        assert_eq!(bin_names("my.app", 36).0, "$RABAAAA.app");
        assert_eq!(bin_names("Studio Inc.", 0).0, "$RAAAAAA");
        assert_eq!(bin_names("odd. ", 0).0, "$RAAAAAA");
        assert_ne!(bin_names("a", 1).0, bin_names("a", 2).0);
    }

    #[test]
    fn sid_as_text() {
        let mut sid = vec![1u8, 5, 0, 0, 0, 0, 0, 5];
        for sub in [21u32, 111, 222, 333, 1001] {
            sid.extend(sub.to_le_bytes());
        }
        assert_eq!(sid_text(&sid).as_deref(), Some("S-1-5-21-111-222-333-1001"));
        assert_eq!(sid_text(&[1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0]).as_deref(), Some("S-1-5-18"));
        assert_eq!(sid_text(&sid[..12]), None);
        assert_eq!(sid_text(&[]), None);
    }
}
