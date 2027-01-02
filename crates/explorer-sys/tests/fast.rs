//! The quick copy, recycle and delete against the real Windows: same result as Windows' own
//! engine, and nothing lost when something goes wrong. Runs on the `windows-latest` CI runner.
#![cfg(windows)]

use std::fs;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use explorer_sys::fast_windows::{ProgressWindow, Rules, describe, run_quietly, run_to_the_end};
use explorer_sys::fastops::{Flow, Outcome, Refused, Status};
use explorer_sys::{FileOp, file_op_silent};

/// The runner's disk may not say that it is solid state.
const RULES: Rules = Rules { min_files: 1, solid_state_only: false, limit: Duration::from_secs(60) };

struct Temp(PathBuf);

impl Temp {
    /// The long form of %TEMP%, which is an 8.3 path on the runner.
    fn new(name: &str) -> Self {
        let t = fs::canonicalize(std::env::temp_dir()).unwrap();
        let t = PathBuf::from(t.to_string_lossy().trim_start_matches(r"\\?\"));
        let d = t.join(format!("oxi-fast-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("dst")).unwrap();
        Temp(d)
    }

    fn put(&self, rel: &str, text: &str) -> PathBuf {
        let p = self.0.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, text).unwrap();
        p
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn attrib(flags: &[&str], p: &Path) {
    assert!(Command::new("attrib").args(flags).arg(p).status().unwrap().success());
}

/// Path, attributes, size, modified time, content and "downloaded from the internet" mark of
/// everything below `dir`; folders without their times.
fn snapshot(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            let m = fs::symlink_metadata(&p).unwrap();
            let rel = p.strip_prefix(dir).unwrap().display().to_string();
            if m.is_dir() {
                out.push(format!("{rel} dir {:#x}", m.file_attributes()));
                stack.push(p);
            } else {
                let mut mark = p.as_os_str().to_owned();
                mark.push(":Zone.Identifier");
                out.push(format!(
                    "{rel} {:#x} {} {} {:?} {:?}",
                    m.file_attributes(),
                    m.len(),
                    m.last_write_time(),
                    fs::read(&p).unwrap(),
                    fs::read_to_string(mark).ok()
                ));
            }
        }
    }
    out.sort();
    out
}

fn sample(t: &Temp) -> PathBuf {
    for i in 0..300 {
        t.put(&format!(r"src\tree\d{}\s{}\f{i}.txt", i % 5, i % 3), &format!("file {i}"));
    }
    t.put(r"src\tree\Tiếng Việt ✓.md", "chào");
    fs::write(t.at(r"src\tree\Tiếng Việt ✓.md:Zone.Identifier"), "[ZoneTransfer]\r\nZoneId=3\r\n").unwrap();
    let ro = t.put(r"src\tree\d0\read only.txt", "r");
    attrib(&["+r"], &ro);
    let hidden = t.put(r"src\tree\d0\hidden.ini", "h");
    attrib(&["+h", "+s"], &hidden);
    fs::create_dir_all(t.at(r"src\tree\empty\folder")).unwrap();
    attrib(&["+h"], &t.at(r"src\tree\empty"));
    // An old date must survive the copy.
    let old = t.put(r"src\tree\old.txt", "old");
    let when = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    fs::File::options().write(true).open(&old).unwrap().set_modified(when).unwrap();
    t.at(r"src\tree")
}

#[test]
fn copy_gives_what_windows_gives() {
    let t = Temp::new("copy");
    println!("{}", describe(&t.0.to_string_lossy()[..3]));
    let tree = sample(&t);
    fs::create_dir(t.at("dst2")).unwrap();
    let out = run_quietly(FileOp::Copy, std::slice::from_ref(&tree), Some(&t.at("dst")), &RULES).unwrap();
    assert_eq!(out, Outcome::default());
    assert!(file_op_silent(FileOp::Copy, std::slice::from_ref(&tree), Some(&t.at("dst2"))).unwrap());
    let (ours, windows) = (snapshot(&t.at("dst")), snapshot(&t.at("dst2")));
    assert_eq!(ours.len(), snapshot(&t.at("src")).len());
    assert_eq!(ours, windows);
}

#[test]
fn copy_skips_a_file_in_use_and_says_so() {
    let t = Temp::new("copylock");
    let tree = sample(&t);
    let busy = t.put(r"src\tree\d1\busy.db", "busy");
    let _held = fs::File::options().read(true).write(true).share_mode(0).open(&busy).unwrap();
    let out = run_quietly(FileOp::Copy, &[tree], Some(&t.at("dst")), &RULES).unwrap();
    assert_eq!(out.files_left.len(), 1, "{out:?}");
    assert!(out.files_left[0].1.ends_with(r"dst\tree\d1\busy.db"));
    assert!(!t.at(r"dst\tree\d1\busy.db").exists());
    assert_eq!(snapshot(&t.at("dst")).len(), 1 + 5 + 15 + 2 + 300 + 4);
}

#[test]
fn paths_over_260_characters() {
    let t = Temp::new("long");
    let deep =
        (0..12).fold(PathBuf::from(r"\\?\").join(t.at(r"src\deep")), |p, i| p.join(format!("folder number {i:010}")));
    fs::create_dir_all(&deep).unwrap();
    fs::write(deep.join("end.txt"), "end").unwrap();
    assert!(deep.as_os_str().len() > 300);
    let src = [t.at(r"src\deep")];
    assert_eq!(run_quietly(FileOp::Copy, &src, Some(&t.at("dst")), &RULES).unwrap(), Outcome::default());
    let copy = deep.to_string_lossy().replace(r"\src\deep", r"\dst\deep");
    assert_eq!(fs::read_to_string(Path::new(&copy).join("end.txt")).unwrap(), "end");
    // Windows can't put an item with such a path back from the bin, so it gets to ask.
    let end = PathBuf::from(deep.join("end.txt").to_string_lossy().trim_start_matches(r"\\?\"));
    assert_eq!(run_quietly(FileOp::Recycle, &[end], None, &RULES), Err(Refused::Because("long path")));
    run_quietly(FileOp::Delete, &src, None, &RULES).unwrap();
    assert!(!src[0].exists());
}

/// "Studio Inc." and "Studio Inc" are two folders; most programs can only reach the second.
#[test]
fn a_dot_at_the_end_is_part_of_the_name() {
    let t = Temp::new("dot");
    let (with, without) = (t.at(r"src\Studio Inc."), t.at(r"src\Studio Inc"));
    let exact = PathBuf::from(format!(r"\\?\{}", with.display()));
    for (dir, text) in [(&exact, "with"), (&without, "without")] {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("a.txt"), text).unwrap();
    }
    run_quietly(FileOp::Copy, std::slice::from_ref(&with), Some(&t.at("dst")), &RULES).unwrap();
    let copied = format!(r"\\?\{}\Studio Inc.\a.txt", t.at("dst").display());
    assert_eq!(fs::read_to_string(copied).unwrap(), "with");
    run_quietly(FileOp::Delete, std::slice::from_ref(&with), None, &RULES).unwrap();
    assert!(!exact.exists());
    assert_eq!(fs::read_to_string(without.join("a.txt")).unwrap(), "without");
    let _ = fs::remove_dir_all(format!(r"\\?\{}\Studio Inc.", t.at("dst").display()));
}

#[test]
fn delete_takes_read_only_files_and_leaves_files_in_use() {
    let t = Temp::new("delete");
    let tree = sample(&t);
    let beside = t.put(r"src\tree2\keep.txt", "keep");
    let busy = t.put(r"src\tree\d1\busy.db", "busy");
    let held = fs::File::options().read(true).share_mode(0).open(&busy).unwrap();
    run_quietly(FileOp::Delete, std::slice::from_ref(&tree), None, &RULES).unwrap();
    drop(held);
    // Only the file in use and the folders above it are left.
    let left = snapshot(&tree);
    assert_eq!(left.len(), 2, "{left:?}");
    assert!(busy.exists() && beside.exists());
    run_quietly(FileOp::Delete, std::slice::from_ref(&tree), None, &RULES).unwrap();
    assert!(!tree.exists() && beside.exists());
}

/// The yes was for what was there when the question came. What another program saves into the
/// folders while they are being deleted stays, also when Windows is given a file that would not go.
#[test]
fn delete_never_takes_what_was_saved_meanwhile() {
    let t = Temp::new("late");
    let (late, again, made) = (t.at(r"src\tree\d1\late.docx"), t.at(r"src\loose.txt"), t.at(r"src\tree\new\x.txt"));
    let save = || {
        for p in [&late, &again, &made] {
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, "just saved").unwrap();
        }
    };
    let kept = || [&late, &again, &made].iter().all(|p| fs::read_to_string(p).is_ok_and(|s| s == "just saved"));
    for in_use in [false, true] {
        let tree = sample(&t);
        fs::remove_dir_all(t.at(r"src\tree\new")).ok();
        fs::remove_file(&late).ok();
        fs::write(&again, "old").unwrap();
        let busy = t.put(r"src\tree\d1\busy.db", "busy");
        let held = in_use.then(|| fs::File::options().read(true).share_mode(0).open(&busy).unwrap());
        let r = run_to_the_end(FileOp::Delete, &[tree.clone(), again.clone()], None, &RULES, save).unwrap();
        drop(held);
        assert!(kept(), "in use: {in_use}, {r:?}");
        assert_eq!((busy.exists(), matches!(r, Ok(true))), (in_use, !in_use), "{r:?}");
        // Nothing else is left: the two folders above and the new one, with their files.
        assert_eq!(snapshot(&tree).len(), 4 + usize::from(in_use));
    }
    // A file that is free again by then goes, and its folders with it.
    fs::remove_dir_all(t.at("src")).unwrap();
    let tree = sample(&t);
    let busy = t.put(r"src\tree\d1\busy.db", "busy");
    let held = fs::File::options().read(true).share_mode(0).open(&busy).unwrap();
    assert!(run_to_the_end(FileOp::Delete, std::slice::from_ref(&tree), None, &RULES, || drop(held)).unwrap().unwrap());
    assert!(!tree.exists());
}

/// Windows would take "Studio Inc." for its neighbour "Studio Inc".
#[test]
fn a_name_windows_shortens_never_costs_its_neighbour() {
    let t = Temp::new("neighbour");
    let (with, without) = (t.at(r"src\Studio Inc."), t.at(r"src\Studio Inc"));
    let exact = PathBuf::from(format!(r"\\?\{}", with.display()));
    for dir in [&exact, &without] {
        fs::create_dir_all(dir).unwrap();
        for i in 0..40 {
            fs::write(dir.join(format!("{i}.txt")), "x").unwrap();
        }
    }
    let count = |d: &Path| fs::read_dir(d).unwrap().count();
    // One file in use, so something is left for Windows.
    let held = fs::File::options().read(true).share_mode(0).open(exact.join("7.txt")).unwrap();
    let src = std::slice::from_ref(&with);
    assert!(run_to_the_end(FileOp::Delete, src, None, &RULES, || ()).unwrap().is_err());
    drop(held);
    assert_eq!((count(&exact), count(&without)), (1, 40));
    // And where Windows' engine is used from the start.
    for (op, dest) in [
        (FileOp::Delete, None),
        (FileOp::Recycle, None),
        (FileOp::Move, Some(t.at("dst"))),
        (FileOp::Copy, Some(t.at("dst"))),
    ] {
        assert!(file_op_silent(op, src, dest.as_deref()).is_err(), "{op:?}");
    }
    assert!(file_op_silent(FileOp::Copy, &[without.join("1.txt")], Some(&with)).is_err());
    assert_eq!((count(&exact), count(&without), count(&t.at("dst"))), (1, 40, 0));
    fs::remove_dir_all(&exact).unwrap();
}

/// What could not be copied at first is offered again, whatever became of the others.
#[test]
fn a_file_that_is_gone_does_not_keep_the_others_from_being_copied() {
    let t = Temp::new("gone");
    let tree = sample(&t);
    let (gone, busy) = (t.put(r"src\tree\d1\gone.tmp", "g"), t.put(r"src\tree\d1\busy.db", "busy"));
    let hold = |p: &Path| fs::File::options().read(true).share_mode(0).open(p).unwrap();
    let (h1, h2) = (hold(&gone), hold(&busy));
    let r = run_to_the_end(FileOp::Copy, &[tree], Some(&t.at("dst")), &RULES, || {
        drop((h1, h2));
        fs::remove_file(&gone).unwrap();
    });
    assert!(r.unwrap().unwrap());
    assert_eq!(fs::read_to_string(t.at(r"dst\tree\d1\busy.db")).unwrap(), "busy");
    assert_eq!(snapshot(&t.at("dst")), snapshot(&t.at("src")));
}

fn hold(p: &Path) -> fs::File {
    fs::File::options().read(true).share_mode(0).open(p).unwrap()
}

/// As when a drive is unplugged half-way: nothing may be called copied or deleted that isn't.
#[test]
fn what_is_out_of_reach_is_not_called_done() {
    let t = Temp::new("reach");
    let tree = sample(&t);
    let busy = t.put(r"src\tree\d1\busy.db", "busy");
    let mut held = Some(hold(&busy));
    let r = run_to_the_end(FileOp::Copy, std::slice::from_ref(&tree), Some(&t.at("dst")), &RULES, || {
        held.take();
        fs::rename(&tree, t.at("elsewhere")).unwrap();
    });
    assert!(!matches!(r, Ok(Ok(true))), "{r:?}");
    assert!(!t.at(r"dst\tree\d1\busy.db").exists());
    fs::rename(t.at("elsewhere"), &tree).unwrap();
    held = Some(hold(&busy));
    let r = run_to_the_end(FileOp::Delete, &[tree], None, &RULES, || {
        held.take();
        fs::rename(t.at("src"), t.at("elsewhere")).unwrap();
    });
    assert!(!matches!(r, Ok(Ok(true))), "{r:?}");
    assert!(t.at(r"elsewhere\tree\d1\busy.db").exists());
}

/// Windows takes "page.htm" and the folder "page_files" for one thing.
#[test]
fn a_web_page_does_not_take_its_folder_along() {
    let t = Temp::new("page");
    let (page, folder) = (t.put(r"src\page.htm", "<p>"), t.at(r"src\page_files"));
    let kept = t.put(r"src\page_files\kept.txt", "kept");
    let mut held = Some(hold(&page));
    let r = run_to_the_end(FileOp::Delete, std::slice::from_ref(&page), None, &RULES, || drop(held.take()));
    assert!(r.unwrap().unwrap());
    assert!(!page.exists() && kept.exists());
    // Nor the other way round.
    fs::write(&page, "<p>").unwrap();
    let late = folder.join("late.txt");
    held = Some(hold(&kept));
    let r = run_to_the_end(FileOp::Delete, &[folder], None, &RULES, || {
        held.take();
        fs::write(&late, "late").unwrap();
    });
    assert!(r.unwrap().unwrap());
    assert!(page.exists() && !kept.exists() && late.exists());
}

#[test]
fn delete_takes_read_only_folders_and_marks_those_that_stay() {
    let t = Temp::new("marked");
    let tree = sample(&t);
    let (gone, stays) = (t.at(r"src\tree\d1"), t.at(r"src\tree\stays"));
    t.put(r"src\tree\stays\old.txt", "old");
    for d in [&tree, &gone, &stays] {
        attrib(&["+r"], d);
    }
    let busy = hold(&stays.join("old.txt"));
    assert!(run_to_the_end(FileOp::Delete, std::slice::from_ref(&tree), None, &RULES, || ()).unwrap().is_err());
    assert!(!gone.exists() && fs::metadata(&stays).unwrap().permissions().readonly());
    drop(busy);
    assert!(run_to_the_end(FileOp::Delete, std::slice::from_ref(&tree), None, &RULES, || ()).unwrap().unwrap());
    assert!(!tree.exists());
}

#[test]
fn links_are_left_to_windows() {
    let t = Temp::new("junction");
    let tree = sample(&t);
    let precious = t.put(r"outside\precious.txt", "keep");
    let j = tree.join("junction");
    let made =
        Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&j).arg(precious.parent().unwrap()).output().unwrap();
    assert!(made.status.success(), "{made:?}");
    for (op, dest) in [(FileOp::Copy, Some(t.at("dst"))), (FileOp::Delete, None), (FileOp::Recycle, None)] {
        let r = run_quietly(op, std::slice::from_ref(&tree), dest.as_deref(), &RULES);
        assert_eq!(r, Err(Refused::Because("link")), "{op:?}");
    }
    assert!(tree.join("d0").exists() && precious.exists());
    fs::remove_dir(&j).unwrap();
}

#[test]
fn refuses_what_needs_a_question_or_is_special() {
    let t = Temp::new("refuse");
    let tree = sample(&t);
    let copy = |src: &Path, dst: &Path| run_quietly(FileOp::Copy, &[src.to_path_buf()], Some(dst), &RULES);
    fs::create_dir(t.at(r"dst\TREE")).unwrap();
    assert_eq!(copy(&tree, &t.at("dst")), Err(Refused::Because("a name is taken")));
    assert_eq!(copy(&tree, &tree.join("empty")), Err(Refused::Because("into itself")));
    assert_eq!(copy(&tree, &t.at("src")), Err(Refused::Because("into itself")));
    assert_eq!(copy(&tree, &t.at("nowhere")), Err(Refused::Because("destination is not a plain folder")));
    assert!(copy(Path::new(r"\\localhost\share\x"), &t.at("dst")).is_err());
    let delete = |p: PathBuf| run_quietly(FileOp::Delete, &[p], None, &RULES);
    let home = explorer_sys::home_dir();
    let special = Err(Refused::Because("a special folder"));
    assert_eq!(delete(home.clone()), special);
    assert_eq!(delete(home.parent().unwrap().to_path_buf()), special);
    assert_eq!(delete(PathBuf::from(r"C:\Windows")), special);
    assert_eq!(delete(PathBuf::from(r"C:\Windows\Temp")), special);
    assert_eq!(delete(PathBuf::from(r"C:\Program Files")), special);
    assert_eq!(delete(PathBuf::from(r"C:\$Recycle.Bin\x")), special);
    assert!(delete(PathBuf::from(r"C:\")).is_err());
    let few = Rules { min_files: 1000, ..RULES };
    assert_eq!(
        run_quietly(FileOp::Delete, std::slice::from_ref(&tree), None, &few),
        Err(Refused::Because("few files"))
    );
    // Nothing was touched: folders d0-d4 with three each, empty\folder, and the files.
    assert_eq!(snapshot(&tree).len(), 5 + 15 + 2 + 300 + 4);
}

/// What the shell's own Recycle Bin window lists as (name, original folder); with `restore`, it
/// also puts back the item called that.
fn shell_bin(restore: Option<&str>) -> String {
    let verb = restore.map_or_else(String::new, |n| {
        format!("$b.Items() | ? {{ $_.Name -eq '{n}' }} | % {{ $_.InvokeVerb('undelete') }}; Start-Sleep 2;")
    });
    let script = format!(
        "[Console]::OutputEncoding=[Text.Encoding]::UTF8; $b=(New-Object -ComObject Shell.Application).NameSpace(10); \
         {verb} $b.Items() | % {{ $_.Name + '|' + $b.GetDetailsOf($_,1) }}"
    );
    let out = Command::new("powershell").args(["-NoProfile", "-STA", "-Command", &script]).output().unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn recycled_folder_is_in_the_bin_like_any_other() {
    let t = Temp::new("bin");
    // The runner's account may never have recycled anything: Windows makes the bin the first time.
    let first = t.put(r"src\first.txt", "1");
    assert!(file_op_silent(FileOp::Recycle, &[first], None).unwrap());
    println!("{}", describe(&t.0.to_string_lossy()[..3]));
    let tree = sample(&t);
    let name = format!("oxi tree {}.v2", std::process::id());
    let item = tree.with_file_name(&name);
    fs::rename(&tree, &item).unwrap();
    let before = snapshot(&item);

    let out = run_quietly(FileOp::Recycle, std::slice::from_ref(&item), None, &RULES).unwrap();
    println!("{out:?}");
    assert!(!item.exists(), "{out:?}");
    let ours = explorer_sys::recycle_bin_items();
    let it = ours.iter().find(|i| i.original == item).expect("in the bin");
    assert!(it.is_dir && it.size > 1000, "{it:?}");
    explorer_sys::restore(it).unwrap();
    assert_eq!(snapshot(&item), before);

    // Windows itself lists it, with where it came from, and restores it.
    run_quietly(FileOp::Recycle, std::slice::from_ref(&item), None, &RULES).unwrap();
    let listed = shell_bin(None);
    let row = listed.lines().find(|l| l.starts_with(&name)).unwrap_or_else(|| panic!("{name} not in: {listed}"));
    assert!(row.ends_with(&t.at("src").to_string_lossy().into_owned()), "{row}");
    shell_bin(Some(&name));
    assert_eq!(snapshot(&item), before);
}

#[test]
fn a_folder_in_use_is_not_recycled() {
    let t = Temp::new("binlock");
    let first = t.put(r"src\first.txt", "1");
    assert!(file_op_silent(FileOp::Recycle, &[first], None).unwrap());
    let tree = sample(&t);
    let before = snapshot(&tree);
    let records = || explorer_sys::recycle_bin_items().iter().filter(|i| i.original == tree).count();
    let held = fs::File::options().read(true).share_mode(1).open(tree.join("old.txt")).unwrap();
    run_quietly(FileOp::Recycle, std::slice::from_ref(&tree), None, &RULES).unwrap();
    drop(held);
    assert_eq!(snapshot(&tree), before);
    assert_eq!(records(), 0);
}

/// What the quick way can't take goes to Windows, which would take the page along with its folder.
#[test]
fn what_is_left_for_the_bin_goes_alone() {
    let t = Temp::new("binalone");
    let first = t.put(r"src\first.txt", "1");
    assert!(file_op_silent(FileOp::Recycle, &[first], None).unwrap());
    let page = t.put(r"src\page.htm", "<html></html>");
    let inside = t.put(r"src\page_files\style.css", "x");
    let folder = t.at(r"src\page_files");
    let held = fs::File::options().read(true).share_mode(1).open(&inside).unwrap();
    let r = run_to_the_end(FileOp::Recycle, std::slice::from_ref(&folder), None, &RULES, || {
        // Still there: this does go to Windows.
        assert!(inside.exists());
        drop(held);
    });
    assert!(r.unwrap().unwrap() && !folder.exists());
    assert!(page.exists(), "the page went along");
}

#[test]
fn windows_progress_window_opens_and_answers() {
    let t = Temp::new("window");
    let mut w = ProgressWindow::new(0, FileOp::Copy, &t.at("src"), Some(&t.at("dst")));
    let s = Status { items: 5, items_total: 10, bytes: 500, bytes_total: 1000 };
    // Not for something this short.
    assert_eq!(w.update(&s), Flow::Go);
    assert!(!w.is_open());
    w.open().expect("open");
    assert!(w.is_open());
    for items in 6..10 {
        assert_eq!(w.update(&Status { items, ..s }), Flow::Go);
        std::thread::sleep(Duration::from_millis(50));
    }
}
