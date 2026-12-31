//! Speed of the pure-Rust pieces of `explorer-core` next to the Windows functions they replace,
//! plus a loose time budget for sorting a big folder. Run with
//! `cargo bench -p explorer-sys --bench vs_windows` (Windows only; prints nothing elsewhere).
//! Prints a Markdown table, and appends it to the job summary when `GITHUB_STEP_SUMMARY` is set.

fn main() {
    #[cfg(windows)]
    {
        windows_only::run();
        windows_only::file_ops().expect("file operations");
    }
}

#[cfg(windows)]
mod windows_only {
    use std::hint::black_box;
    use std::io::Write;
    use std::time::{Duration, Instant};

    use explorer_core::{Entry, SortKey, format_size_kb, natural_cmp_portable, sorted_view};
    use windows_sys::Win32::UI::Shell::{StrCmpLogicalW, StrFormatKBSizeW};

    /// Folder size for the sort budget.
    const FILES: usize = 100_000;
    /// Generous: a release build sorts 100k names in well under a second; this only trips on a
    /// slowdown of an order of magnitude, which shared CI runners can't fake.
    const SORT_BUDGET: Duration = Duration::from_secs(5);

    /// Deterministic pseudo-random numbers, so every run sorts the same names.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            self.0 >> 33
        }
    }

    fn names(n: usize) -> Vec<String> {
        let mut r = Lcg(42);
        (0..n)
            .map(|_| match r.next() % 3 {
                0 => format!("IMG_{:04}.jpg", r.next() % 10_000),
                1 => format!("Report {} (v{}).docx", r.next() % 500, r.next() % 20),
                _ => format!("file{}", r.next() % 100_000),
            })
            .collect()
    }

    /// Median of 5 runs.
    fn time(mut f: impl FnMut()) -> Duration {
        let mut runs: Vec<Duration> = (0..5)
            .map(|_| {
                let t = Instant::now();
                f();
                t.elapsed()
            })
            .collect();
        runs.sort();
        runs[2]
    }

    fn ms(d: Duration) -> String {
        format!("{:.1} ms", d.as_secs_f64() * 1000.0)
    }

    pub fn run() {
        let names = names(FILES);
        let wide: Vec<Vec<u16>> = names.iter().map(|n| n.encode_utf16().chain(Some(0)).collect()).collect();
        let mut rows: Vec<(String, Duration, Option<Duration>)> = Vec::new();

        // Name order: our `natural_cmp_portable` on &str against StrCmpLogicalW on UTF-16 prepared once
        // (the best case for Windows).
        let ours = time(|| {
            let mut v: Vec<&String> = names.iter().collect();
            v.sort_by(|a, b| natural_cmp_portable(a, b));
            black_box(v);
        });
        let theirs = time(|| {
            let mut v: Vec<&Vec<u16>> = wide.iter().collect();
            // SAFETY: every buffer is NUL-terminated and outlives the call.
            v.sort_by(|a, b| unsafe { StrCmpLogicalW(a.as_ptr(), b.as_ptr()) }.cmp(&0));
            black_box(v);
        });
        rows.push((format!("sort {FILES} names (natural order)"), ours, Some(theirs)));

        // Size column text.
        let sizes: Vec<u64> = (0..FILES as u64).map(|i| i * 7919 + 1).collect();
        let ours = time(|| {
            for &s in &sizes {
                black_box(format_size_kb(s));
            }
        });
        let theirs = time(|| {
            let mut buf = [0u16; 64];
            for &s in &sizes {
                // SAFETY: `buf` is writable for 64 u16 and the length passed is 64.
                unsafe { StrFormatKBSizeW(s as i64, buf.as_mut_ptr(), buf.len() as u32) };
                black_box(&buf);
            }
        });
        rows.push((format!("format {FILES} sizes (Size column)"), ours, Some(theirs)));

        // A whole folder view: filter + folders first + sort, no Windows counterpart to compare.
        let entries: Vec<Entry> = names
            .iter()
            .enumerate()
            .map(|(i, n)| Entry { name: n.clone(), is_dir: i % 10 == 0, size: sizes[i], ..Default::default() })
            .collect();
        let mut worst = Duration::ZERO;
        let mut view = |label: &str, key: SortKey| {
            let d = time(|| {
                black_box(sorted_view(&entries, "", true, key, true));
            });
            worst = worst.max(d);
            rows.push((format!("folder view of {FILES} entries sorted by {label}"), d, None));
        };
        view("Name (portable order)", SortKey::Name);
        // What the app does: Windows' own comparer behind `natural_cmp`.
        explorer_sys::use_windows_name_order();
        view("Name (Windows order, as in the app)", SortKey::Name);
        view("Size", SortKey::Size);

        let mut table = String::from(
            "### explorer-core vs Windows\n\n| Task | oxidows | Windows | Speed-up |\n| --- | --- | --- | --- |\n",
        );
        for (task, ours, theirs) in &rows {
            let (w, x) = match theirs {
                Some(t) => (ms(*t), format!("{:.1}x", t.as_secs_f64() / ours.as_secs_f64().max(1e-9))),
                None => ("-".into(), "-".into()),
            };
            table.push_str(&format!("| {task} | {} | {w} | {x} |\n", ms(*ours)));
        }
        println!("{table}");
        if let Ok(path) = std::env::var("GITHUB_STEP_SUMMARY")
            && let Ok(mut f) = std::fs::OpenOptions::new().append(true).create(true).open(path)
        {
            let _ = writeln!(f, "{table}");
        }
        assert!(worst < SORT_BUDGET, "sorting {FILES} entries took {worst:?}, over the {SORT_BUDGET:?} budget");
    }

    /// A folder tree like a small source checkout: 5,000 files of 1 to 16 KB in 200 folders.
    fn make_tree(root: &std::path::Path) -> std::io::Result<(usize, usize)> {
        let mut r = Lcg(7);
        let (mut files, mut bytes) = (0, 0);
        for d in 0..200 {
            let dir = root.join(format!("pkg{}", d / 20)).join(format!("mod{d}"));
            std::fs::create_dir_all(&dir)?;
            for f in 0..25 {
                let len = 1024 + (r.next() % (15 * 1024)) as usize;
                let text: Vec<u8> = (0..len).map(|_| b'a' + (r.next() % 26) as u8).collect();
                std::fs::write(dir.join(format!("file{f}.rs")), text)?;
                files += 1;
                bytes += len;
            }
        }
        Ok((files, bytes))
    }

    /// Copy, Recycle Bin and permanent delete: the quick way next to Windows' engine, both without
    /// windows, on the same files. Median of three, taking turns.
    pub fn file_ops() -> std::io::Result<()> {
        use explorer_sys::fast_windows::{Rules, describe, run_quietly};
        use explorer_sys::{FileOp, file_op_silent};
        let base = std::fs::canonicalize(std::env::temp_dir())?.join(format!("oxi-bench-{}", std::process::id()));
        let base = std::path::PathBuf::from(base.to_string_lossy().trim_start_matches(r"\\?\"));
        std::fs::create_dir_all(&base)?;
        println!("{}", describe(&base.to_string_lossy()[..3]));
        let src = base.join("tree");
        let (files, bytes) = make_tree(&src)?;
        let rules = Rules { solid_state_only: false, ..Rules::default() };
        let quick = |op, from: &std::path::Path, to: Option<&std::path::Path>| {
            let t = Instant::now();
            let left = run_quietly(op, &[from.to_path_buf()], to, &rules).unwrap_or_else(|e| panic!("{op:?}: {e:?}"));
            assert!(left.files_left.is_empty() && left.dirs_left.is_empty(), "{left:?}");
            t.elapsed()
        };
        let shell = |op, from: &std::path::Path, to: Option<&std::path::Path>| {
            let t = Instant::now();
            assert!(file_op_silent(op, &[from.to_path_buf()], to).unwrap());
            t.elapsed()
        };
        type Engine<'a> = &'a dyn Fn(FileOp, &std::path::Path, Option<&std::path::Path>) -> Duration;
        let engines: [Engine; 2] = [&quick, &shell];
        let mut times: [[Vec<Duration>; 2]; 3] = Default::default();
        for round in 0..3 {
            for (who, engine) in engines.into_iter().enumerate() {
                for (k, op) in [FileOp::Recycle, FileOp::Delete].into_iter().enumerate() {
                    let to = base.join(format!("{round}-{who}-{k}"));
                    std::fs::create_dir(&to)?;
                    times[0][who].push(engine(FileOp::Copy, &src, Some(&to)));
                    times[k + 1][who].push(engine(op, &to.join("tree"), None));
                    assert!(!to.join("tree").exists());
                }
            }
        }
        let median = |v: &mut Vec<Duration>| {
            v.sort();
            v[v.len() / 2]
        };
        let mut table = format!(
            "### {files} files, {:.0} MB: quick way vs Windows' engine\n\n| Task | oxidows | Windows | Speed-up |\n\
             | --- | --- | --- | --- |\n",
            bytes as f64 / 1e6
        );
        for (task, [ours, theirs]) in ["Copy", "To the Recycle Bin", "Delete for good"].into_iter().zip(&mut times) {
            let (o, w) = (median(ours), median(theirs));
            table.push_str(&format!(
                "| {task} | {} | {} | {:.1}x |\n",
                ms(o),
                ms(w),
                w.as_secs_f64() / o.as_secs_f64().max(1e-9)
            ));
        }
        println!("{table}");
        if let Ok(path) = std::env::var("GITHUB_STEP_SUMMARY")
            && let Ok(mut f) = std::fs::OpenOptions::new().append(true).create(true).open(path)
        {
            let _ = writeln!(f, "{table}");
        }
        std::fs::remove_dir_all(&base)
    }
}
