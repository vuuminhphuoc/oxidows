//! OS layer for the File Explorer.
//!
//! Windows is the real target. A folder is read with one `FindFirstFileExW(FindExInfoBasic,
//! FIND_FIRST_EX_LARGE_FETCH)` pass: name, size, time and attributes come with each record, so
//! there is no per-file stat and no 8.3 short-name lookup. Copy, move and delete go through
//! `SHFileOperationW`, which gives the standard progress, conflict and Recycle Bin behaviour;
//! copying and deleting many files goes the quick way ([`fastops`]) where nothing needs asking.
//! The clipboard uses `CF_HDROP`, so copy/paste works both ways with the built-in Explorer.
//!
//! The Unix module exists only so the app can be developed and screenshotted off Windows.
//! All `unsafe` in the explorer lives in this crate.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

pub use explorer_core::Entry;
use explorer_core::origin::{self, Mark};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as imp;

#[cfg(windows)]
mod default_handler;
#[cfg(windows)]
mod drop_target;
#[cfg(windows)]
pub use drop_target::{DragKeys, DropHost, shell_drop};
#[cfg(any(windows, test))]
pub mod everything;
#[cfg(windows)]
mod libraries;
#[cfg(windows)]
mod name_order;
#[cfg(windows)]
pub use name_order::{use_windows_name_order, windows_name_cmp};
/// Off Windows there is no system order to install; `natural_cmp_portable` stays in use.
#[cfg(not(windows))]
pub fn use_windows_name_order() {}

mod copy_mark;
#[cfg(windows)]
#[doc(hidden)]
pub mod fast_windows;
pub mod fastops;
pub use copy_mark::{CopyMark, nothing_only_in, written_since};
mod walk;
pub use walk::walk_parallel;
#[cfg(windows)]
mod in_use;
#[cfg(windows)]
mod preview;
#[cfg(windows)]
mod props;
#[cfg(windows)]
mod search;
#[cfg(windows)]
mod shell_menu;
#[cfg(windows)]
mod shell_new;
#[cfg(windows)]
mod shell_ns;
#[cfg(windows)]
mod signature;
#[cfg(windows)]
mod thumbs;
#[cfg(windows)]
mod wifi_direct;
#[cfg(windows)]
pub use preview::PreviewHost;

/// An app that has a file open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileUser {
    pub pid: u32,
    /// Its name as Windows tells it ("Notepad").
    pub name: String,
    /// For a Windows service, the service's short name.
    pub service: Option<String>,
}

/// What [`in_use`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InUse {
    pub users: Vec<FileUser>,
    /// How many files were asked about.
    pub files: usize,
    /// The folder holds more files than [`MAX_IN_USE_FILES`]; the rest were not asked about.
    pub partial: bool,
}

/// [`in_use`] asks about at most this many files.
pub const MAX_IN_USE_FILES: usize = 5000;

/// Which apps have `paths` open (for a folder: any file in it). Changes nothing. Blocking, so
/// not for the UI thread; `cancel` stops it early.
pub fn in_use(paths: &[PathBuf], cancel: &AtomicBool) -> io::Result<InUse> {
    #[cfg(windows)]
    return in_use::in_use(paths, cancel);
    #[cfg(not(windows))]
    {
        let _ = (paths, cancel);
        Err(io::Error::new(io::ErrorKind::Unsupported, "only Windows can tell"))
    }
}

/// Whether files with extension `ext` ("docx") have a registered preview handler.
pub fn has_preview_handler(ext: &str) -> bool {
    #[cfg(windows)]
    return preview::handler_for(ext).is_some();
    #[cfg(not(windows))]
    {
        let _ = ext;
        false
    }
}

/// The security zone a downloaded file came from (its Mark of the Web: the `Zone.Identifier`
/// stream): 3 = Internet, 4 = Restricted. `None` when it has none (made locally, FAT drives).
pub fn zone_of(path: &Path) -> Option<u32> {
    mark_of(path).zone
}

/// The whole mark: the zone, and the addresses the file came from where the browser wrote them.
pub fn mark_of(path: &Path) -> Mark {
    // Elsewhere this is just the name of a file that doesn't exist.
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    let text = read_start(Path::new(&stream), 64 * 1024).unwrap_or_default();
    Mark::parse(&String::from_utf8_lossy(&text))
}

fn read_start(path: &Path, max: usize) -> io::Result<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?.take(max as u64).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Why this file may pass for something it is not ([`origin::disguise`]), from its name and first
/// bytes.
pub fn disguise_of(path: &Path, downloaded: bool) -> Option<String> {
    let name = path.file_name()?.to_string_lossy();
    let head = read_start(path, origin::HEAD).unwrap_or_default();
    origin::disguise(&name, &head, downloaded)
}

/// Who signed a program. Blocking: Windows reads the whole file.
pub fn signature(path: &Path) -> io::Result<origin::Signature> {
    #[cfg(windows)]
    return signature::signature(path);
    #[cfg(not(windows))]
    {
        let _ = path;
        Err(io::Error::new(io::ErrorKind::Unsupported, "only Windows can tell"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HotspotStatus {
    Starting,
    /// Phones can join now.
    Started,
    Stopped,
    Failed(String),
}

/// A Wi-Fi Direct group this PC owns, which phones join as an ordinary Wi-Fi network. Stops when
/// dropped.
pub struct Hotspot {
    #[cfg(windows)]
    inner: wifi_direct::Hotspot,
}

impl Hotspot {
    /// `ssid` up to 32 bytes; `passphrase` 8 to 63 characters.
    pub fn start(ssid: &str, passphrase: &str) -> io::Result<Self> {
        #[cfg(windows)]
        return Ok(Self { inner: wifi_direct::Hotspot::start(ssid, passphrase)? });
        #[cfg(not(windows))]
        {
            let _ = (ssid, passphrase);
            Err(io::Error::new(io::ErrorKind::Unsupported, "Wi-Fi Direct needs Windows"))
        }
    }

    pub fn status(&self) -> HotspotStatus {
        #[cfg(windows)]
        return self.inner.status();
        #[cfg(not(windows))]
        HotspotStatus::Stopped
    }
}

/// What Windows Firewall does with connections to this exe from phones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FirewallState {
    /// The nearby sharing rule is in place.
    Allowed,
    /// No rule yet: private networks may work after the first-run prompt, public ones do not.
    Missing,
    /// A block rule (left by a cancelled first-run prompt, or added by hand) stops phones.
    Blocked,
}

/// Reads the inbound firewall rules for this exe.
pub fn firewall_state() -> FirewallState {
    #[cfg(windows)]
    return wifi_direct::firewall_state();
    #[cfg(not(windows))]
    FirewallState::Allowed
}

/// Replaces this exe's inbound firewall rules with one allow rule on all network profiles (asks
/// for admin rights).
pub fn allow_in_firewall() -> io::Result<()> {
    #[cfg(windows)]
    return wifi_direct::allow_in_firewall();
    #[cfg(not(windows))]
    Ok(())
}

/// Off Windows there are no preview handlers; this stands in so the app needs no `cfg`.
#[cfg(not(windows))]
pub struct PreviewHost;

#[cfg(not(windows))]
impl PreviewHost {
    pub fn open(_parent: isize, _path: &Path, _rect: [i32; 4]) -> io::Result<Self> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "preview handlers need Windows"))
    }
    pub fn place(&mut self, _rect: Option<[i32; 4]>) {}
}

#[cfg(not(windows))]
mod unix;
#[cfg(not(windows))]
use unix as imp;

/// Entries are handed over in batches of this many so a huge folder shows up progressively.
pub const BATCH: usize = 2048;

/// Display text of each property column for `path` ("" where it has none; always "" off
/// Windows). Slow-ish (opens the file's property handler): call off the UI thread.
pub fn read_props(path: &Path, props: &[explorer_core::Prop]) -> Vec<String> {
    #[cfg(windows)]
    return props::read_props(path, props);
    #[cfg(not(windows))]
    {
        let _ = path;
        vec![String::new(); props.len()]
    }
}

/// Writes `value` to `prop` on `path` through the Windows property store.
pub fn write_prop(path: &Path, prop: explorer_core::Prop, value: &str) -> io::Result<()> {
    #[cfg(windows)]
    return props::write_prop(path, prop, value);
    #[cfg(not(windows))]
    {
        let _ = (path, prop, value);
        Err(io::Error::new(io::ErrorKind::Unsupported, "property writing needs Windows"))
    }
}

/// Whether `path` supports writing metadata through the Windows property store.
pub fn can_write_props(path: &Path) -> bool {
    #[cfg(windows)]
    return props::can_write_props(path);
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

/// The libraries (display name, folders), e.g. ("Documents", [C:\\Users\\a\\Documents]).
/// Without library files (or off Windows) the four standard ones are made from the known
/// folders.
pub fn libraries() -> Vec<(String, Vec<PathBuf>)> {
    #[cfg(windows)]
    let found = libraries::libraries();
    #[cfg(not(windows))]
    let found: Vec<(String, Vec<PathBuf>)> = Vec::new();
    if !found.is_empty() {
        return found;
    }
    known_folders()
        .into_iter()
        .filter(|(n, _)| matches!(*n, "Documents" | "Music" | "Pictures" | "Videos"))
        .map(|(n, p)| (n.to_string(), vec![p]))
        .collect()
}

/// Who opens folders for this user (see [`folder_handler`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FolderHandler {
    /// File Explorer.
    BuiltIn,
    /// oxi-explorer, at this path.
    Ours(String),
    /// Another program, by its exe (or its verb's name when it has no command).
    Other(String),
}

/// The program of a shell `command` value: `"C:\x\a.exe" "%1"` -> `C:\x\a.exe`.
pub fn command_exe(command: &str) -> String {
    let c = command.trim();
    match c.strip_prefix('"') {
        Some(rest) => rest.split('"').next().unwrap_or_default().to_string(),
        None => c.split_whitespace().next().unwrap_or_default().to_string(),
    }
}

/// Who opens folders now. Off Windows: always `BuiltIn`.
pub fn folder_handler() -> FolderHandler {
    #[cfg(windows)]
    return default_handler::handler();
    #[cfg(not(windows))]
    FolderHandler::BuiltIn
}

/// Whether folders (and Win+E) open in oxi-explorer for this user.
pub fn is_default_file_manager() -> bool {
    #[cfg(windows)]
    return default_handler::is_default();
    #[cfg(not(windows))]
    false
}

/// Makes `exe` (or, with `None`, the built-in Explorer again) open folders, drives and Win+E,
/// for this user only.
pub fn set_default_file_manager(exe: Option<&Path>) -> io::Result<()> {
    #[cfg(windows)]
    return match exe {
        Some(exe) => default_handler::set_default(exe),
        None => default_handler::unset_default(),
    };
    #[cfg(not(windows))]
    {
        let _ = exe;
        Err(io::Error::new(io::ErrorKind::Unsupported, "only on Windows"))
    }
}

/// Internal variant of [`folder_handler`] that reads from `root` instead of `Software\Classes`.
pub fn folder_handler_in(root: &str) -> FolderHandler {
    #[cfg(windows)]
    return default_handler::handler_in(root);
    #[cfg(not(windows))]
    {
        let _ = root;
        FolderHandler::BuiltIn
    }
}

/// Internal variant of [`is_default_file_manager`] that reads from `root`.
pub fn is_default_file_manager_in(root: &str) -> bool {
    #[cfg(windows)]
    return default_handler::is_default_in(root);
    #[cfg(not(windows))]
    {
        let _ = root;
        false
    }
}

/// Internal variant of [`set_default_file_manager`] that writes to `root`.
pub fn set_default_file_manager_in(exe: Option<&Path>, root: &str) -> io::Result<()> {
    #[cfg(windows)]
    return match exe {
        Some(exe) => default_handler::set_default_in(exe, root),
        None => default_handler::unset_default_in(root),
    };
    #[cfg(not(windows))]
    {
        let _ = (exe, root);
        Err(io::Error::new(io::ErrorKind::Unsupported, "only on Windows"))
    }
}

/// Lists a shell namespace folder (`::shell\\…`, or This PC / Network by CLSID): phones,
/// Control Panel, media servers. Items are named by full path (`::shell\\…` or a real path)
/// with their display name as `label`. Off Windows: `Unsupported`.
pub fn shell_list(path: &Path, cancel: &AtomicBool, sink: &mut dyn FnMut(Vec<Entry>)) -> io::Result<()> {
    #[cfg(windows)]
    return shell_ns::list(path, cancel, sink);
    #[cfg(not(windows))]
    {
        let _ = (path, cancel, sink);
        Err(io::Error::new(io::ErrorKind::Unsupported, "the shell namespace needs Windows"))
    }
}

/// Whether all that is in `copy` is still in the shell item `source` (on a phone) too, by name and size.
/// `false` whenever that is not certain.
pub fn shell_still_has(copy: &Path, source: &Path) -> bool {
    use std::rc::Rc;
    let list = |p: &Path| {
        let mut all = Vec::new();
        shell_list(p, &AtomicBool::new(false), &mut |some| all.extend(some)).map(|()| Rc::new(all))
    };
    let Some(Ok(around)) = explorer_core::parent_path(source).map(|p| list(&p)) else { return false };
    let mut to_see: Vec<(PathBuf, PathBuf, Rc<Vec<Entry>>)> = vec![(copy.to_path_buf(), source.to_path_buf(), around)];
    while let Some((copy, source, around)) = to_see.pop() {
        let Ok(c) = std::fs::symlink_metadata(imp::literal(&copy)) else { return false };
        let Some(s) = around.iter().find(|e| Path::new(&e.name) == source) else { return false };
        if c.is_dir() != s.is_dir || !c.is_dir() && c.len() != s.size {
            return false;
        }
        if c.is_dir() {
            let (Ok(children), Ok(theirs)) = (std::fs::read_dir(imp::literal(&copy)), list(&source)) else {
                return false;
            };
            for e in children {
                let Ok(e) = e else { return false };
                to_see.push((copy.join(e.file_name()), source.join(e.file_name()), Rc::clone(&theirs)));
            }
        }
    }
    true
}

/// Runs a shell item's default verb (opens an applet, a file on a phone…).
pub fn shell_open(hwnd: isize, path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    return shell_ns::run(hwnd, path, None);
    #[cfg(not(windows))]
    {
        let _ = (hwnd, path);
        Err(io::Error::new(io::ErrorKind::Unsupported, "the shell namespace needs Windows"))
    }
}

/// Whether a shell item is a folder one can go into.
pub fn shell_is_folder(path: &Path) -> bool {
    #[cfg(windows)]
    return shell_ns::is_folder(path);
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

/// A shell item's display name ("Galaxy S24").
pub fn shell_display_name(path: &Path) -> Option<String> {
    #[cfg(windows)]
    return shell_ns::display_name(path);
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
}

/// Runs a canonical verb of the shell's menu for `items` (or the folder `dir` when empty)
/// without showing it: "copy", "cut", "paste", "delete", "properties".
pub fn shell_verb(hwnd: isize, dir: &Path, items: &[PathBuf], verb: &str) -> io::Result<()> {
    #[cfg(windows)]
    return shell_menu::invoke_verb(hwnd, dir, items, verb);
    #[cfg(not(windows))]
    {
        let _ = (hwnd, dir, items, verb);
        Err(io::Error::new(io::ErrorKind::Unsupported, "shell verbs need Windows"))
    }
}

/// A phone, camera or media player under This PC: a shell folder with no drive letter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellDevice {
    /// `::shell\…` app path.
    pub path: PathBuf,
    /// "Galaxy S24".
    pub label: String,
    /// "Portable Device".
    pub kind: String,
    /// All its storages together, in bytes; 0 when unknown (locked phone, camera).
    pub total: u64,
    pub free: u64,
}

/// Phones and other devices under This PC, with their storage space. Talks to each device
/// (tens of milliseconds); call off the UI thread. Empty off Windows.
pub fn shell_devices() -> Vec<ShellDevice> {
    #[cfg(windows)]
    return shell_ns::devices();
    #[cfg(not(windows))]
    Vec::new()
}

/// Free bytes of a phone's storage (`::shell\…\SID-{…}`).
pub fn shell_free_space(path: &Path) -> Option<u64> {
    #[cfg(windows)]
    return shell_ns::free_space(path);
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
}

/// Whether the shell can show the file `path` like a folder: a zip file, and rar, 7z, tar and others
/// where this Windows knows them.
pub fn shell_browses(path: &Path) -> bool {
    #[cfg(windows)]
    return shell_ns::browses(path);
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

/// Whether files with extension `ext` ("zip") open in Windows' own Explorer, and not in another app
/// the user chose for them.
pub fn opens_in_explorer(ext: &str) -> bool {
    #[cfg(windows)]
    return shell_ns::opens_in_explorer(ext);
    #[cfg(not(windows))]
    {
        let _ = ext;
        false
    }
}

/// Copies shell items (files in an archive) into the folder `dest`. Blocks; `Ok(false)`: cancelled.
/// `made` gets each item with its new copy, also when cancelled part-way; not the ones that
/// replaced something or got another name.
pub fn shell_copy(hwnd: isize, items: &[PathBuf], dest: &Path, made: &mut Vec<(PathBuf, PathBuf)>) -> io::Result<bool> {
    #[cfg(windows)]
    return shell_ns::copy(hwnd, items, dest, made);
    #[cfg(not(windows))]
    {
        let _ = (hwnd, items, dest, made);
        Err(io::Error::new(io::ErrorKind::Unsupported, "the shell namespace needs Windows"))
    }
}

/// Pastes the clipboard (files, or shell items such as a phone's photos) into `dest`, which
/// may be a phone folder, through the shell's copy engine. Blocks; call off the UI thread.
/// `Ok(false)`: cancelled, or nothing to paste. `made` as in `shell_copy`; nothing after a cut.
pub fn shell_paste(hwnd: isize, dest: &Path, made: &mut Vec<(PathBuf, PathBuf)>) -> io::Result<bool> {
    #[cfg(windows)]
    return shell_ns::paste(hwnd, dest, made);
    #[cfg(not(windows))]
    {
        let _ = (hwnd, dest, made);
        Err(io::Error::new(io::ErrorKind::Unsupported, "the shell namespace needs Windows"))
    }
}

/// Deletes shell items (files on a phone), with the shell's confirmation. Blocks.
pub fn shell_delete(hwnd: isize, items: &[PathBuf]) -> io::Result<bool> {
    #[cfg(windows)]
    return shell_ns::delete(hwnd, items);
    #[cfg(not(windows))]
    {
        let _ = (hwnd, items);
        Err(io::Error::new(io::ErrorKind::Unsupported, "the shell namespace needs Windows"))
    }
}

/// One file or folder's entry; its `name` is the last path component.
pub fn stat(path: &Path) -> Option<Entry> {
    imp::stat(path)
}

/// Searches `root` (and below) through the Windows shell: the Windows Search index where the
/// location is indexed (file contents and every property included), a crawl otherwise. Calls
/// `found` with each result's path. Elsewhere: `Unsupported`, and the app's own search runs.
pub fn shell_search(root: &Path, query: &str, cancel: &AtomicBool, found: &mut dyn FnMut(PathBuf)) -> io::Result<()> {
    #[cfg(windows)]
    return search::shell_search(root, query, cancel, found);
    #[cfg(not(windows))]
    {
        let _ = (root, query, cancel, found);
        Err(io::Error::new(io::ErrorKind::Unsupported, "shell search needs Windows"))
    }
}

/// Name search through a running Everything (voidtools), which keeps every NTFS file name in memory: results in
/// milliseconds for a whole drive. `Err` when Everything isn't running or still indexing; then use shell_search.
///
/// Only `FULL_PATH_AND_NAME | SIZE | DATE_MODIFIED` are requested from Everything. Requesting `DATE_CREATED` or
/// `ATTRIBUTES` causes Everything 1.4 to read metadata from disk for every result rather than answering solely from
/// its in-memory database, which would turn millisecond searches into multi-second disk crawls.
pub fn everything_search(
    root: &Path,
    words: &[String],
    cancel: &AtomicBool,
    found: &mut dyn FnMut(Entry),
) -> io::Result<()> {
    #[cfg(windows)]
    return everything::search(root, words, cancel, found);
    #[cfg(not(windows))]
    {
        let _ = (root, words, cancel, found);
        Err(io::Error::new(io::ErrorKind::Unsupported, "Everything needs Windows"))
    }
}

/// Like [`everything_search`], but returns the duration until the WM_COPYDATA reply arrived from Everything.
pub fn everything_search_timed(
    root: &Path,
    words: &[String],
    cancel: &AtomicBool,
    found: &mut dyn FnMut(Entry),
) -> io::Result<std::time::Duration> {
    #[cfg(windows)]
    return everything::search_timed(root, words, cancel, found);
    #[cfg(not(windows))]
    {
        let _ = (root, words, cancel, found);
        Err(io::Error::new(io::ErrorKind::Unsupported, "Everything needs Windows"))
    }
}

/// Whether Everything indexes `root` by default (local fixed NTFS or ReFS volume).
pub fn everything_can_scope(root: &Path) -> bool {
    #[cfg(windows)]
    return everything::everything_can_scope(root);
    #[cfg(not(windows))]
    {
        let _ = root;
        false
    }
}

/// Reads `dir` and calls `sink` with batches of entries ("." and ".." skipped). Stops early,
/// returning `Ok`, once `cancel` is set (the user navigated elsewhere).
pub fn list_dir(dir: &Path, cancel: &AtomicBool, sink: &mut dyn FnMut(Vec<Entry>)) -> io::Result<()> {
    imp::list_dir(dir, cancel, sink)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveKind {
    Fixed,
    Removable,
    Network,
    Optical,
    Other,
}

#[derive(Clone, Debug)]
pub struct Drive {
    /// "C:\" on Windows, a mount point elsewhere.
    pub root: PathBuf,
    /// Volume label ("Windows", "Data"); may be empty.
    pub label: String,
    pub kind: DriveKind,
    pub total: u64,
    pub free: u64,
}

/// Mounted drives with label and free space. Network and optical drives are not queried for
/// size (that can block for seconds on a sleeping share or empty tray).
pub fn drives() -> Vec<Drive> {
    imp::drives()
}

/// Quick-access places (Desktop, Downloads, Documents, …) that exist on this machine.
pub fn known_folders() -> Vec<(&'static str, PathBuf)> {
    imp::known_folders()
}

/// OneDrive folders from `OneDrive`, `OneDriveConsumer`, `OneDriveCommercial` (deduplicated,
/// skipping missing folders). Empty off Windows.
pub fn onedrive_folders() -> Vec<(String, PathBuf)> {
    if cfg!(windows) { onedrive_folders_from(|k| std::env::var(k).ok(), |p| p.is_dir()) } else { Vec::new() }
}

pub(crate) fn onedrive_folders_from(
    var: impl Fn(&str) -> Option<String>,
    exists: impl Fn(&Path) -> bool,
) -> Vec<(String, PathBuf)> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    // Check Consumer and Commercial before generic `OneDrive`, so a business-only install gets
    // its "OneDrive - <folder name>" label when `OneDrive` points to the same path.
    for (key, business) in [("OneDriveConsumer", false), ("OneDriveCommercial", true), ("OneDrive", false)] {
        let Some(raw) = var(key).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
            continue;
        };
        let p = PathBuf::from(&raw);
        if !exists(&p) || !seen.insert(explorer_core::path_key_with(&p, true)) {
            continue;
        }
        let folder = p.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let business_suffix =
            folder.get(..11).is_some_and(|pre| pre.eq_ignore_ascii_case("OneDrive - ")) && folder.len() > 11;
        let label = if business {
            if folder.is_empty() || folder.eq_ignore_ascii_case("OneDrive") {
                "OneDrive".to_string()
            } else if business_suffix {
                format!("OneDrive - {}", &folder[11..])
            } else {
                format!("OneDrive - {folder}")
            }
        } else if business_suffix {
            format!("OneDrive - {}", &folder[11..])
        } else {
            "OneDrive".to_string()
        };
        out.push((label, p));
    }
    out
}

/// Whether WSL is present (`%SystemRoot%\System32\wsl.exe`). Never enumerates `\\wsl.localhost`.
/// Always false off Windows.
pub fn has_wsl() -> bool {
    if !cfg!(windows) {
        return false;
    }
    let root = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    root.join("System32").join("wsl.exe").is_file()
}

pub fn home_dir() -> PathBuf {
    imp::home_dir()
}

/// Seconds to add to UTC for local time (current offset, including daylight saving).
pub fn utc_offset_secs() -> i64 {
    imp::utc_offset_secs()
}

/// Opens a file with its default program, or runs it (`ShellExecuteW` "open").
pub fn open(path: &Path) -> io::Result<()> {
    imp::open(path)
}

/// The shell's Properties dialog for a file or folder.
pub fn properties(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    if path.starts_with(explorer_core::SHELL) {
        return shell_ns::run(0, path, Some("properties"));
    }
    imp::properties(path)
}

/// Starts the program at `exe` (a full path) with `args` as typed, in the folder `dir`.
pub fn run_in(exe: &Path, args: &str, dir: &Path) -> io::Result<()> {
    imp::run_in(exe, args, dir)
}

/// Opens a terminal (Windows Terminal if installed, else cmd) in `dir`.
pub fn open_terminal(dir: &Path) -> io::Result<()> {
    imp::open_terminal(dir)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileOp {
    Copy,
    Move,
    /// To the Recycle Bin.
    Recycle,
    /// Permanently, after the shell's own warning.
    Delete,
}

/// Makes `hwnd` the owner of the dialogs the shell raises during file operations (replace or
/// skip, errors), so they open in front of the app. Windows only.
pub fn set_file_op_owner(hwnd: isize) {
    imp::set_file_op_owner(hwnd)
}

/// Whether [`file_op`] may copy and delete many files the quick way ([`fastops`]) where that is
/// certain to give the same result. On unless turned off.
pub fn set_fast_file_ops(on: bool) {
    #[cfg(windows)]
    fast_windows::set_enabled(on);
    #[cfg(not(windows))]
    let _ = on;
}

/// Runs a file operation and blocks until it finishes (call from a worker thread), through
/// Windows' engine or, for many files where nothing needs asking, the quick way. Windows shows its
/// own progress and "replace or skip" dialogs. Returns `Ok(false)` when the user cancelled part of
/// it.
///
/// Copies into the folder the files are in get another name ("a - Copy.txt"): `renamed` gets (the
/// item, its copy) for each of them, also when it was cancelled part-way.
pub fn file_op(
    op: FileOp,
    sources: &[PathBuf],
    dest: Option<&Path>,
    renamed: &mut Vec<(PathBuf, PathBuf)>,
) -> io::Result<bool> {
    imp::file_op(op, sources, dest, Run { interactive: true, only: false }, renamed)
}

/// [`file_op`] with exactly these items. That one also takes what Windows thinks belongs to them: the
/// folder "page_files" goes along with "page.htm", and the other way round.
pub fn file_op_only(
    op: FileOp,
    sources: &[PathBuf],
    dest: Option<&Path>,
    renamed: &mut Vec<(PathBuf, PathBuf)>,
) -> io::Result<bool> {
    imp::file_op(op, sources, dest, Run { interactive: true, only: true }, renamed)
}

/// [`file_op_only`] without UI, for tests.
#[doc(hidden)]
pub fn file_op_only_silent(op: FileOp, sources: &[PathBuf], dest: Option<&Path>) -> io::Result<bool> {
    imp::file_op(op, sources, dest, Run { interactive: false, only: true }, &mut Vec::new())
}

/// How a file operation is to run.
#[derive(Clone, Copy)]
pub(crate) struct Run {
    /// With Windows' progress and questions.
    pub interactive: bool,
    /// Nothing that Windows thinks belongs to the items.
    pub only: bool,
}

/// Like [`file_op`] but never shows UI: no progress, no confirmation, existing targets are
/// overwritten. For tests and scripted use.
pub fn file_op_silent(op: FileOp, sources: &[PathBuf], dest: Option<&Path>) -> io::Result<bool> {
    file_op_silent_named(op, sources, dest, &mut Vec::new())
}

/// [`file_op_silent`] with the new names, as in [`file_op`].
pub fn file_op_silent_named(
    op: FileOp,
    sources: &[PathBuf],
    dest: Option<&Path>,
    renamed: &mut Vec<(PathBuf, PathBuf)>,
) -> io::Result<bool> {
    imp::file_op(op, sources, dest, Run { interactive: false, only: false }, renamed)
}

/// Blocks until `dir`'s contents change (a file or folder added, removed, renamed, resized or
/// written), calling `on_change` each time, until `cancel` is set. Windows uses
/// `FindFirstChangeNotificationW`; the wait costs no CPU.
pub fn watch_dir(dir: &Path, cancel: &AtomicBool, on_change: &mut dyn FnMut()) -> io::Result<()> {
    imp::watch_dir(dir, cancel, on_change)
}

/// Ctrl+V held right now. egui only reports Ctrl+V when the clipboard holds text, so pasting
/// files needs this (Windows `GetKeyState`; always false elsewhere).
pub fn ctrl_v_down() -> bool {
    imp::ctrl_v_down()
}

/// Puts paths on the system clipboard as files (`CF_HDROP` + "Preferred DropEffect"), so the
/// built-in Explorer can paste them too. `cut` marks them to be moved.
pub fn clipboard_set_files(paths: &[PathBuf], cut: bool) -> io::Result<()> {
    imp::clipboard_set_files(paths, cut)
}

/// Files on the system clipboard and whether they were cut (move) rather than copied.
pub fn clipboard_get_files() -> Option<(Vec<PathBuf>, bool)> {
    imp::clipboard_get_files()
}

/// Whether the clipboard holds something the shell can paste as files: files, or shell items
/// (copied from a phone, say). Cheap: only looks at the formats, reads no data.
pub fn clipboard_has_data() -> bool {
    imp::clipboard_has_data()
}

/// Monotonic sequence number of the clipboard contents; changes whenever any program updates it.
pub fn clipboard_seq() -> u32 {
    imp::clipboard_seq()
}

/// A small (16 px at 100 % scaling) icon as straight RGBA, row-major, top row first.
#[derive(Clone, Debug)]
pub struct IconImage {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

/// The shell's small icon. With `per_file` false only the extension (or "folder") matters and
/// the disk is not touched (`SHGFI_USEFILEATTRIBUTES`), so one call serves every `.txt`. Use
/// `per_file` for items whose icon is inside the file itself: `.exe`, `.lnk`, `.ico`.
/// Call from a worker thread; `None` where there is no shell (non-Windows) or on failure.
pub fn shell_icon(path: &Path, is_dir: bool, per_file: bool) -> Option<IconImage> {
    imp::shell_icon(path, is_dir, per_file)
}

// ---- SMB / network -------------------------------------------------------------------------

/// A shared folder on a server, as `\\server` lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Share {
    pub name: String,
    pub remark: String,
}

/// Disk shares of `server` (a name or IP, without backslashes), hidden `$` shares left out.
/// Uses `NetShareEnum`, i.e. the SMB server's own list.
pub fn list_shares(server: &str) -> io::Result<Vec<Share>> {
    imp::list_shares(server)
}

/// Opens an SMB session to `remote` (`\\server\share`). With `prompt`, Windows asks for a
/// user name and password (and can remember them) when the current login is not accepted.
pub fn connect(remote: &Path, prompt: bool) -> io::Result<()> {
    imp::connect(remote, prompt)
}

/// Maps `letter:` to `remote`. `persistent` reconnects it at sign-in. `interactive` lets
/// Windows ask for credentials.
pub fn map_drive(letter: char, remote: &Path, persistent: bool, interactive: bool) -> io::Result<()> {
    imp::map_drive(letter, remote, persistent, interactive)
}

/// Disconnects a mapped drive and forgets it at sign-in.
pub fn unmap_drive(letter: char) -> io::Result<()> {
    imp::unmap_drive(letter)
}

/// Computers visible on the local network (`\\NAME`), from the network provider's browse
/// list. Can take seconds and depends on Network Discovery; call from a worker thread.
pub fn network_computers() -> Vec<String> {
    imp::network_computers()
}

/// Drive letters not in use, for "Map network drive".
pub fn free_drive_letters() -> Vec<char> {
    imp::free_drive_letters()
}

/// Errors that a login (another user name / password) could fix.
pub fn is_auth_error(e: &io::Error) -> bool {
    // ACCESS_DENIED, INVALID_PASSWORD, LOGON_FAILURE, NOT_AUTHENTICATED, ACCOUNT_RESTRICTION,
    // SESSION_CREDENTIAL_CONFLICT is not here: it needs a disconnect first.
    matches!(e.raw_os_error(), Some(5 | 86 | 1326 | 1244 | 1327))
}

/// What happened with the shell's right-click menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuOutcome {
    Dismissed,
    /// The shell ran the command (its canonical verb, may be empty for third-party items).
    Invoked(String),
    /// A command the app has to carry out itself: "rename", or "open"/"explore" on folders.
    Host(String),
}

/// Shows the shell's own context menu at the mouse pointer for `items` (full paths, all in
/// `dir`), or the folder background menu when `items` is empty. `hwnd` is the app window.
/// `extended` (Shift held) adds the extended verbs, as in Explorer. Blocks until closed.
/// Not available off Windows (`Unsupported`).
pub fn shell_context_menu(hwnd: isize, dir: &Path, items: &[PathBuf], extended: bool) -> io::Result<MenuOutcome> {
    #[cfg(windows)]
    {
        shell_menu::show(hwnd, dir, items, extended)
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd, dir, items, extended);
        Err(io::Error::new(io::ErrorKind::Unsupported, "shell menu is Windows-only"))
    }
}

/// The canonical verbs ("open", "properties", "delete", …) the shell menu would offer for
/// `items`, without showing it. Windows only.
pub fn shell_menu_verbs(dir: &Path, items: &[PathBuf]) -> io::Result<Vec<String>> {
    #[cfg(windows)]
    {
        shell_menu::verbs(dir, items)
    }
    #[cfg(not(windows))]
    {
        let _ = (dir, items);
        Err(io::Error::new(io::ErrorKind::Unsupported, "shell menu is Windows-only"))
    }
}

/// Where a `.lnk` shortcut points. Windows only (`None` elsewhere).
pub fn resolve_link(lnk: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        shell_menu::resolve_link(lnk)
    }
    #[cfg(not(windows))]
    {
        let _ = lnk;
        None
    }
}

/// What the drop target did with a drag from [`drag_out`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropResult {
    /// Cancelled, or dropped where files aren't accepted.
    None,
    Copied,
    /// The target moved the files (they are gone from here).
    Moved,
    Linked,
}

/// Starts a system drag of `items` (all in one folder) so they can be dropped on other
/// programs. Call while the mouse button is held; blocks until the drop. Windows only.
pub fn drag_out(hwnd: isize, items: &[PathBuf]) -> io::Result<DropResult> {
    #[cfg(windows)]
    {
        shell_menu::drag_out(hwnd, items)
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd, items);
        Err(io::Error::new(io::ErrorKind::Unsupported, "drag out is Windows-only"))
    }
}

/// Stand-in so the app builds off Windows: nothing can drop on the window there.
#[cfg(not(windows))]
pub struct DropHost;

#[cfg(not(windows))]
#[derive(Clone, Copy, Debug, Default)]
pub struct DragKeys {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub right: bool,
}

#[cfg(not(windows))]
pub fn shell_drop(_hwnd: isize, _items: &[PathBuf], _target: &Path, _keys: DragKeys) -> io::Result<DropResult> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "shell drop is Windows-only"))
}

#[cfg(not(windows))]
impl DropHost {
    pub fn register(_hwnd: isize, _wake: impl Fn() + 'static) -> io::Result<DropHost> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "drop target is Windows-only"))
    }
    pub fn active(&self) -> bool {
        false
    }
    pub fn client_pos(&self) -> Option<(i32, i32)> {
        None
    }
    pub fn set_target(&self, _target: Option<&Path>) {}
    pub fn take_dropped(&self) -> bool {
        false
    }
}

// ---- Recycle Bin ---------------------------------------------------------------------------

/// One deleted item. Windows keeps `$R…` (the data) and `$I…` (where it came from, when) side
/// by side in `X:\$Recycle.Bin\<user SID>\`; that is all a restore needs.
#[derive(Clone, Debug)]
pub struct BinItem {
    /// Where it was deleted from, full path.
    pub original: PathBuf,
    /// Seconds since 1970 UTC.
    pub deleted: i64,
    pub size: u64,
    pub is_dir: bool,
    /// The `$R…` data file or folder.
    pub data: PathBuf,
    /// The `$I…` record.
    pub info: PathBuf,
}

/// Everything in the current user's Recycle Bin on every fixed drive, newest first.
pub fn recycle_bin_items() -> Vec<BinItem> {
    imp::recycle_bin_items()
}

/// The bin's own file (`BinItem::data`) of each of `paths`, just deleted in an operation that began at
/// `since`. An older item that was deleted from the same place is another one.
pub fn just_recycled(paths: &[PathBuf], since: std::time::SystemTime) -> Vec<Option<PathBuf>> {
    imp::just_recycled(paths, since)
}

/// Puts an item back where it was deleted from (fails if something is there now).
pub fn restore(item: &BinItem) -> io::Result<()> {
    if item.original.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} already exists", item.original.display()),
        ));
    }
    if let Some(parent) = item.original.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::rename(&item.data, &item.original)?;
    let _ = std::fs::remove_file(&item.info);
    Ok(())
}

/// Deletes an item from the bin for good.
pub fn purge(item: &BinItem) -> io::Result<()> {
    if item.is_dir {
        std::fs::remove_dir_all(&item.data)?
    } else {
        std::fs::remove_file(&item.data)?
    }
    let _ = std::fs::remove_file(&item.info);
    Ok(())
}

/// Empties the bin on all drives; with `confirm`, Windows asks first.
pub fn empty_recycle_bin(confirm: bool) -> io::Result<()> {
    imp::empty_recycle_bin(confirm)
}

/// Parses a `$I` record: version 1 (Vista–8.1, fixed 260-char path) or 2 (Windows 10+).
pub fn parse_bin_info(bytes: &[u8]) -> Option<(u64, i64, PathBuf)> {
    let u64_at = |o: usize| bytes.get(o..o + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap()));
    let version = u64_at(0)?;
    let size = u64_at(8)?;
    let ft = u64_at(16)? as i64;
    let deleted = if ft == 0 { 0 } else { (ft - 116_444_736_000_000_000) / 10_000_000 };
    let wide: &[u8] = match version {
        1 => bytes.get(24..24 + 520)?,
        2 => {
            let n = u32::from_le_bytes(bytes.get(24..28)?.try_into().ok()?) as usize;
            bytes.get(28..28 + n * 2)?
        }
        _ => return None,
    };
    let units: Vec<u16> =
        wide.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).take_while(|&c| c != 0).collect();
    Some((size, deleted, PathBuf::from(String::from_utf16_lossy(&units))))
}

/// A thumbnail at most `size` px on its longer side (pictures, videos, documents; for other
/// files the shell returns the large icon). RGBA, alpha premultiplied. Call from a worker
/// thread; `None` off Windows or on failure.
pub fn thumbnail(path: &Path, size: u32) -> Option<IconImage> {
    #[cfg(windows)]
    {
        thumbs::thumbnail(path, size)
    }
    #[cfg(not(windows))]
    {
        let _ = (path, size);
        None
    }
}
/// One entry of File Explorer's New menu besides Folder: a file type with a ShellNew handler.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewItem {
    pub ext: String,
    pub name: String,
}

/// The types Windows lists under New, sorted by name (.lnk = "Shortcut" included).
pub fn new_items() -> Vec<NewItem> {
    #[cfg(windows)]
    {
        shell_new::new_items()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Creates "New <name><ext>" in `dir` ("New <name> (2)<ext>" etc. if taken) the way Windows does and returns its path.
pub fn create_new(dir: &Path, item: &NewItem) -> io::Result<PathBuf> {
    #[cfg(windows)]
    {
        shell_new::create_new(dir, item)
    }
    #[cfg(not(windows))]
    {
        // No ShellNew templates here: an empty file with Windows' name.
        let path = dir.join(unique_new_name(&item.name, &item.ext, |n| dir.join(n).exists()));
        std::fs::File::create_new(&path)?;
        Ok(path)
    }
}

pub(crate) fn new_file_name(name: &str, ext: &str, index: usize) -> String {
    if index <= 1 { format!("New {name}{ext}") } else { format!("New {name} ({index}){ext}") }
}

pub(crate) fn unique_new_name(name: &str, ext: &str, mut exists: impl FnMut(&str) -> bool) -> String {
    let mut i = 1;
    loop {
        let candidate = new_file_name(name, ext, i);
        if !exists(&candidate) {
            return candidate;
        }
        i += 1;
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn command_exe() {
        assert_eq!(super::command_exe(r#""C:\Tools\oxi-explorer.exe" "%1""#), r"C:\Tools\oxi-explorer.exe");
        assert_eq!(super::command_exe(r#"C:\Files\files.exe -select "%1""#), r"C:\Files\files.exe");
        assert_eq!(super::command_exe(""), "");
    }

    #[test]
    fn bin_info_v2() {
        let path: Vec<u16> = "C:\\Users\\a\\x.txt".encode_utf16().chain(Some(0)).collect();
        let mut b = Vec::new();
        b.extend(2u64.to_le_bytes());
        b.extend(1234u64.to_le_bytes());
        b.extend((116_444_736_000_000_000u64 + 10_000_000 * 1_700_000_000).to_le_bytes());
        b.extend((path.len() as u32).to_le_bytes());
        for c in &path {
            b.extend(c.to_le_bytes());
        }
        let (size, deleted, p) = super::parse_bin_info(&b).unwrap();
        assert_eq!((size, deleted), (1234, 1_700_000_000));
        assert_eq!(p.to_string_lossy(), "C:\\Users\\a\\x.txt");
        assert!(super::parse_bin_info(&b[..10]).is_none());
    }
    #[test]
    fn new_name_unique() {
        let mut existing = std::collections::HashSet::new();
        let name1 = super::unique_new_name("Text Document", ".txt", |n| existing.contains(n));
        assert_eq!(name1, "New Text Document.txt");
        existing.insert(name1);
        let name2 = super::unique_new_name("Text Document", ".txt", |n| existing.contains(n));
        assert_eq!(name2, "New Text Document (2).txt");
        existing.insert(name2);
        let name3 = super::unique_new_name("Text Document", ".txt", |n| existing.contains(n));
        assert_eq!(name3, "New Text Document (3).txt");
    }
    #[test]
    fn onedrive_dedup_and_names() {
        // Forward slashes are separators on every platform, so this runs on Linux too.
        use std::collections::HashMap;
        use std::path::{Path, PathBuf};
        let env = HashMap::from([
            ("OneDrive", r"C:/Users/a/OneDrive - Contoso/"),
            ("OneDriveConsumer", r"C:/Users/a/OneDrive"),
            ("OneDriveCommercial", r"c:/users/a/OneDrive - Contoso"),
        ]);
        let dirs = HashMap::from([(r"c:/users/a/onedrive", true), (r"c:/users/a/onedrive - contoso", true)]);
        let got = super::onedrive_folders_from(
            |k| env.get(k).map(|s| (*s).to_string()),
            |p: &Path| dirs.get(explorer_core::path_key_with(p, true).as_str()).copied().unwrap_or(false),
        );
        assert_eq!(
            got,
            vec![
                ("OneDrive".to_string(), PathBuf::from(r"C:/Users/a/OneDrive")),
                ("OneDrive - Contoso".to_string(), PathBuf::from(r"c:/users/a/OneDrive - Contoso")),
            ]
        );

        // Business folder named after company, plus missing personal folder skipped.
        let env2 = HashMap::from([
            ("OneDriveConsumer", r"C:/Users/a/Missing"),
            ("OneDriveCommercial", r"C:/Users/a/Acme Corp"),
        ]);
        let got2 = super::onedrive_folders_from(
            |k| env2.get(k).map(|s| (*s).to_string()),
            |p: &Path| explorer_core::path_key_with(p, true) == r"c:/users/a/acme corp",
        );
        assert_eq!(got2, vec![("OneDrive - Acme Corp".to_string(), PathBuf::from(r"C:/Users/a/Acme Corp"))]);
    }
}
