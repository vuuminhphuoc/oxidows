//! When the quick way of [`crate::fastops`] may be used on Windows, and the Windows calls behind
//! it. Everything that doesn't pass every check here goes to Windows' own engine as before.
//!
//! The Recycle Bin on an NTFS drive is a folder, `X:\$Recycle.Bin\<user's SID>`: an item in it is
//! the item itself, renamed to `$R…`, beside a small `$I…` record of where it came from. Windows
//! lists, restores and empties what is put there this way like anything else.

use std::ffi::c_void;
use std::io;
use std::mem::size_of_val;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use explorer_core::fastops::{
    MIN_FILES, has_same_names, is_plain_drive_path, is_same_or_inside, loses_its_ending, sid_text,
};
use explorer_core::{format_bytes, group_thousands};
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, HWND, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Security::{
    GetFileSecurityW, GetSecurityDescriptorOwner, GetTokenInformation, OWNER_SECURITY_INFORMATION, TOKEN_QUERY,
    TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDiskFreeSpaceExW, GetDriveTypeW, GetVolumeInformationW,
    GetVolumeNameForVolumeMountPointW, OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW,
    RegGetValueW, RegOpenKeyExW,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::UI::Shell::{SHCNE_UPDATEDIR, SHCNF_PATHW, SHChangeNotify};
use windows_sys::Win32::UI::WindowsAndMessaging::{IDYES, MB_ICONWARNING, MB_SETFOREGROUND, MB_YESNO, MessageBoxW};

use crate::fastops::{self, Flow, LOOSE, Outcome, Plan, Recycled, Refused, Status};
use crate::windows::{com_init, wide};
use crate::{FileOp, Run};

const DRIVE_FIXED: u32 = 3;

static ENABLED: AtomicBool = AtomicBool::new(true);

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

/// The calls `fastops` makes.
pub mod os {
    use std::ffi::c_void;
    use std::io;
    use std::path::Path;
    use std::ptr::null;

    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::{
        COPY_FILE_FAIL_IF_EXISTS, CopyFileExW, CreateDirectoryExW, MoveFileExW,
    };

    use crate::fastops::Gate;
    use crate::windows::wide;

    const PROGRESS_CONTINUE: u32 = 0;
    const PROGRESS_CANCEL: u32 = 1;

    /// A new folder with the attributes of `template` (hidden, custom icon…). Fails if it exists.
    pub fn make_dir_like(template: &Path, new: &Path) -> io::Result<()> {
        let (t, n) = (wide(template), wide(new));
        // SAFETY: NUL-terminated paths; default security.
        if unsafe { CreateDirectoryExW(t.as_ptr(), n.as_ptr(), null()) } != 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    struct Progress<'a> {
        gate: &'a Gate,
        told: u64,
    }

    unsafe extern "system" fn on_progress(
        _size: i64,
        copied: i64,
        _stream_size: i64,
        _stream_copied: i64,
        _stream: u32,
        _reason: u32,
        _from: HANDLE,
        _to: HANDLE,
        data: *const c_void,
    ) -> u32 {
        // SAFETY: `data` is the `Progress` of the `copy_new` call this runs inside of, on its thread.
        let p = unsafe { &mut *data.cast_mut().cast::<Progress>() };
        let copied = copied.max(0) as u64;
        p.gate.add_bytes(copied.saturating_sub(p.told));
        p.told = p.told.max(copied);
        // Also holds the copy while paused.
        if p.gate.wait() { PROGRESS_CONTINUE } else { PROGRESS_CANCEL }
    }

    /// Copies one file with its dates, attributes and streams (the "downloaded from the internet"
    /// mark is one). Fails if `to` exists; a cancelled copy removes its unfinished file.
    pub fn copy_new(from: &Path, to: &Path, gate: &Gate) -> io::Result<()> {
        let (f, t) = (wide(from), wide(to));
        let mut p = Progress { gate, told: 0 };
        // SAFETY: NUL-terminated paths; `p` and the cancel flag outlive the call.
        let ok = unsafe {
            CopyFileExW(
                f.as_ptr(),
                t.as_ptr(),
                Some(on_progress),
                (&raw mut p).cast::<c_void>(),
                gate.cancel_flag(),
                COPY_FILE_FAIL_IF_EXISTS,
            )
        };
        if ok != 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }

    /// A rename on the same drive: never over something, never a copy.
    pub fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
        let (f, t) = (wide(from), wide(to));
        // SAFETY: NUL-terminated paths.
        if unsafe { MoveFileExW(f.as_ptr(), t.as_ptr(), 0) } != 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }
}

/// `\\?\C:\…`: names are taken literally, so "Studio Inc." is never mistaken for "Studio Inc", and
/// may be longer than 260 characters.
fn exact(p: &Path) -> PathBuf {
    let mut s = std::ffi::OsString::from(r"\\?\");
    s.push(p);
    PathBuf::from(s)
}

/// Back to the form the shell takes.
fn plain(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    PathBuf::from(s.strip_prefix(r"\\?\").unwrap_or(&s))
}

fn root_of(p: &Path) -> String {
    p.to_string_lossy().chars().take(3).collect::<String>().to_uppercase()
}

/// A local disk with NTFS.
fn is_local_ntfs(root: &str) -> bool {
    let w = wide(root);
    let mut fs = [0u16; 32];
    // SAFETY: NUL-terminated root; `fs` is writable for its length.
    unsafe {
        GetDriveTypeW(w.as_ptr()) == DRIVE_FIXED
            && GetVolumeInformationW(
                w.as_ptr(),
                null_mut(),
                0,
                null_mut(),
                null_mut(),
                null_mut(),
                fs.as_mut_ptr(),
                fs.len() as u32,
            ) != 0
            && text(&fs) == "NTFS"
    }
}

fn text(buf: &[u16]) -> String {
    String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())])
}

/// Whether the drive has no moving head (`None`: it doesn't say). Several copies at once make a
/// hard disk slower, not faster.
pub fn is_solid_state(root: &str) -> Option<bool> {
    const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
    const STORAGE_DEVICE_SEEK_PENALTY_PROPERTY: u32 = 7;
    let device = wide(format!(r"\\.\{}", root.trim_end_matches('\\')));
    // SAFETY: NUL-terminated name. No access rights are asked for, so no administrator is needed.
    let h = unsafe {
        CreateFileW(device.as_ptr(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, null(), OPEN_EXISTING, 0, null_mut())
    };
    if h == INVALID_HANDLE_VALUE {
        return None;
    }
    // STORAGE_PROPERTY_QUERY and DEVICE_SEEK_PENALTY_DESCRIPTOR { Version, Size, IncursSeekPenalty }.
    let query = [STORAGE_DEVICE_SEEK_PENALTY_PROPERTY, 0, 0];
    let mut answer = [0u32; 3];
    let mut got = 0u32;
    // SAFETY: both buffers are 12 bytes, as passed; the handle is closed right after.
    let ok = unsafe {
        let ok = DeviceIoControl(
            h,
            IOCTL_STORAGE_QUERY_PROPERTY,
            query.as_ptr().cast(),
            size_of_val(&query) as u32,
            answer.as_mut_ptr().cast(),
            size_of_val(&answer) as u32,
            &mut got,
            null_mut(),
        );
        CloseHandle(h);
        ok
    };
    (ok != 0 && got >= 9).then(|| answer[2] & 0xFF == 0)
}

fn reg_dword(root: HKEY, key: &str, name: &str) -> Option<u32> {
    let (k, n) = (wide(key), wide(name));
    let (mut v, mut len) = (0u32, 4u32);
    // SAFETY: NUL-terminated names; the value is 4 bytes, as passed.
    let r = unsafe {
        RegGetValueW(root, k.as_ptr(), n.as_ptr(), RRF_RT_REG_DWORD, null_mut(), (&raw mut v).cast(), &mut len)
    };
    (r == ERROR_SUCCESS).then_some(v)
}

fn reg_text(root: HKEY, key: &str, name: &str) -> Option<String> {
    let (k, n) = (wide(key), wide(name));
    let mut buf = [0u16; 1024];
    let mut len = size_of_val(&buf) as u32;
    // SAFETY: NUL-terminated names; the buffer's size in bytes is passed.
    let r = unsafe {
        RegGetValueW(root, k.as_ptr(), n.as_ptr(), RRF_RT_REG_SZ, null_mut(), buf.as_mut_ptr().cast(), &mut len)
    };
    (r == ERROR_SUCCESS).then(|| text(&buf))
}

/// The folders cloud apps keep in sync (OneDrive, Dropbox, iCloud…), as they registered them with
/// Windows, and OneDrive's own variables. What leaves or enters one is Windows' and theirs to do.
fn sync_folders(sid: &str) -> Vec<PathBuf> {
    const KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\SyncRootManager";
    let mut out: Vec<PathBuf> = crate::onedrive_folders().into_iter().map(|(_, p)| p).collect();
    let mut h: HKEY = null_mut();
    let k = wide(KEY);
    // SAFETY: NUL-terminated name, out-pointer to a local; the key is closed below.
    if unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, k.as_ptr(), 0, KEY_READ, &mut h) } != ERROR_SUCCESS {
        return out;
    }
    for i in 0.. {
        let mut name = [0u16; 256];
        let mut len = name.len() as u32;
        // SAFETY: open key; the name buffer's length is passed; unused outputs are null.
        let r = unsafe { RegEnumKeyExW(h, i, name.as_mut_ptr(), &mut len, null(), null_mut(), null_mut(), null_mut()) };
        if r != ERROR_SUCCESS {
            break;
        }
        out.extend(
            reg_text(HKEY_LOCAL_MACHINE, &format!(r"{KEY}\{}\UserSyncRoots", text(&name)), sid).map(PathBuf::from),
        );
    }
    // SAFETY: the key opened above.
    unsafe { RegCloseKey(h) };
    out
}

/// This user's SID ("S-1-5-21-…").
fn user_sid() -> Option<String> {
    let mut token: HANDLE = null_mut();
    // SAFETY: out-pointer to a local; the token is closed below.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return None;
    }
    // u64 elements: TOKEN_USER holds a pointer.
    let mut buf = [0u64; 32];
    let mut len = 0u32;
    // SAFETY: the buffer's size in bytes is passed.
    let ok = unsafe {
        let ok = GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), size_of_val(&buf) as u32, &mut len);
        CloseHandle(token);
        ok
    };
    if ok == 0 {
        return None;
    }
    // SAFETY: filled in by GetTokenInformation; its SID is inside `buf`.
    unsafe { sid_at((*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid) }
}

/// # Safety
/// `sid` points to a valid SID.
unsafe fn sid_at(sid: *mut c_void) -> Option<String> {
    if sid.is_null() {
        return None;
    }
    // SAFETY: a SID is 8 bytes and 4 for each of its byte 1 parts.
    unsafe {
        let p = sid.cast::<u8>();
        let len = 8 + 4 * usize::from(*p.add(1));
        sid_text(std::slice::from_raw_parts(p, len))
    }
}

fn owner_of(p: &Path) -> Option<String> {
    let w = wide(p);
    let mut buf = [0u64; 64];
    let (mut len, mut owner, mut defaulted) = (0u32, null_mut(), 0);
    // SAFETY: the buffer's size in bytes is passed; `owner` then points into it.
    unsafe {
        if GetFileSecurityW(
            w.as_ptr(),
            OWNER_SECURITY_INFORMATION,
            buf.as_mut_ptr().cast(),
            size_of_val(&buf) as u32,
            &mut len,
        ) == 0
            || GetSecurityDescriptorOwner(buf.as_mut_ptr().cast(), &mut owner, &mut defaulted) == 0
        {
            return None;
        }
        sid_at(owner)
    }
}

/// This user's bin on `root`, if it is the one Windows made: real folders (not links) owned by the
/// user or the system. Anybody else's folder there could read what is deleted.
fn bin_folder(root: &str, sid: &str) -> Option<PathBuf> {
    let top = PathBuf::from(format!(r"\\?\{root}$Recycle.Bin"));
    let bin = top.join(sid);
    let real = |p: &Path| crate::stat(p).is_some_and(|e| e.is_dir && !e.link);
    let owner = owner_of(&bin)?;
    let trusted = owner == sid || owner == "S-1-5-18" || owner == "S-1-5-32-544";
    (real(&top) && real(&bin) && trusted).then_some(bin)
}

/// The most bytes the bin of `root` may hold; `None` when it is off, governed by a policy or its
/// settings aren't known.
fn bin_limit(root: &str) -> Option<u64> {
    const POLICY: &str = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";
    const BIN: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume";
    for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        if ["NoRecycleFiles", "RecycleBinSize"].iter().any(|n| reg_dword(hive, POLICY, n).is_some_and(|v| v != 0)) {
            return None;
        }
    }
    let r = wide(root);
    let mut name = [0u16; 64];
    // SAFETY: NUL-terminated root with its backslash; the buffer's length is passed.
    if unsafe { GetVolumeNameForVolumeMountPointW(r.as_ptr(), name.as_mut_ptr(), name.len() as u32) } == 0 {
        return None;
    }
    // \\?\Volume{guid}\ -> {guid}
    let name = text(&name);
    let guid = name.strip_prefix(r"\\?\Volume")?.trim_end_matches('\\');
    let key = format!(r"{BIN}\{guid}");
    if reg_dword(HKEY_CURRENT_USER, &key, "NukeOnDelete").unwrap_or(0) != 0 {
        return None;
    }
    reg_dword(HKEY_CURRENT_USER, &key, "MaxCapacity").map(|mb| u64::from(mb) << 20)
}

/// Bytes in the bin now: a file's own size, a folder's from its record.
fn bin_holds(bin: &Path) -> io::Result<u64> {
    let mut total = 0u64;
    for e in std::fs::read_dir(bin)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(id) = name.strip_prefix("$R") else { continue };
        let md = e.metadata()?;
        total += if md.is_dir() {
            std::fs::read(bin.join(format!("$I{id}")))
                .ok()
                .and_then(|b| crate::parse_bin_info(&b))
                .map_or(0, |(size, ..)| size)
        } else {
            md.len()
        };
    }
    Ok(total)
}

/// Folders Windows warns about, or that hold them: never deleted here.
fn is_special(p: &Path) -> bool {
    let vars = ["SystemRoot", "ProgramFiles", "ProgramFiles(x86)", "ProgramData", "PUBLIC", "APPDATA", "LOCALAPPDATA"];
    let special = vars
        .iter()
        .filter_map(|v| std::env::var_os(v).map(PathBuf::from))
        .chain(crate::known_folders().into_iter().map(|(_, p)| p))
        .chain([crate::home_dir()]);
    let mut windows = std::env::var_os("SystemRoot").map(PathBuf::from).into_iter();
    special.into_iter().any(|s| is_same_or_inside(&s, p)) || windows.any(|w| is_same_or_inside(p, &w))
}

/// How strict to be. The app uses the default; tests and measurements relax it.
#[derive(Clone, Copy, Debug)]
pub struct Rules {
    pub min_files: usize,
    /// Copy only between solid state drives.
    pub solid_state_only: bool,
    /// How long reading the selection may take.
    pub limit: Duration,
}

impl Default for Rules {
    fn default() -> Self {
        Rules { min_files: MIN_FILES, solid_state_only: true, limit: Duration::from_secs(10) }
    }
}

/// A selection that passed every check.
struct Job {
    base: PathBuf,
    names: Vec<String>,
    dest: Option<PathBuf>,
    /// This user's bin and how many bytes it may take.
    bin: Option<(PathBuf, u64)>,
}

type Checked<T> = Result<T, Refused>;

fn no<T>(why: &'static str) -> Checked<T> {
    Err(Refused::Because(why))
}

/// The checks that don't read the selection itself.
fn check(op: FileOp, sources: &[PathBuf], dest: Option<&Path>, rules: &Rules) -> Checked<Job> {
    if op == FileOp::Move {
        return no("move");
    }
    let Some(base) = sources.first().and_then(|s| s.parent()) else { return no("no parent folder") };
    if !sources.iter().all(|s| is_plain_drive_path(&s.to_string_lossy()) && s.parent() == Some(base)) {
        return no("not ordinary paths in one folder");
    }
    if has_same_names(sources) {
        return no("same name twice");
    }
    let root = root_of(base);
    if !is_local_ntfs(&root) {
        return no("not a local NTFS drive");
    }
    let Some(sid) = user_sid() else { return no("unknown user") };
    let synced = sync_folders(&sid);
    let near_sync = |p: &Path| synced.iter().any(|s| is_same_or_inside(p, s) || is_same_or_inside(s, p));
    if sources.iter().any(|s| near_sync(s)) {
        return no("in a synced folder");
    }
    let (mut to, mut bin) = (None, None);
    match op {
        FileOp::Copy => {
            let Some(d) = dest else { return no("no destination") };
            let droot = root_of(d);
            // The root itself ("D:\") is a fine destination.
            if !(is_plain_drive_path(&d.to_string_lossy()) || d.to_string_lossy() == droot) {
                return no("not an ordinary destination");
            }
            if !is_local_ntfs(&droot) || synced.iter().any(|s| is_same_or_inside(d, s)) {
                return no("destination is not a local NTFS folder");
            }
            if rules.solid_state_only && (is_solid_state(&root) != Some(true) || is_solid_state(&droot) != Some(true)) {
                return no("not a solid state drive");
            }
            if !crate::stat(&exact(d)).is_none_or(|e| e.is_dir && !e.link) || !d.is_dir() {
                return no("destination is not a plain folder");
            }
            if sources.iter().any(|s| is_same_or_inside(d, s)) || d == base {
                return no("into itself");
            }
            let taken = |s: &PathBuf| s.file_name().is_none_or(|n| crate::stat(&exact(&d.join(n))).is_some());
            if sources.iter().any(taken) {
                return no("a name is taken");
            }
            to = Some(d.to_path_buf());
        }
        FileOp::Recycle | FileOp::Delete => {
            if sources.iter().any(|s| is_special(s) || is_same_or_inside(s, Path::new(&format!("{root}$Recycle.Bin"))))
            {
                return no("a special folder");
            }
            if op == FileOp::Recycle {
                // Windows asks about these: it could not put them back from the bin.
                if sources.iter().any(|s| s.to_string_lossy().encode_utf16().count() >= 260) {
                    return no("long path");
                }
                let Some(folder) = bin_folder(&root, &sid) else { return no("no bin folder") };
                let Some(limit) = bin_limit(&root) else { return no("bin settings") };
                bin = Some((folder, limit));
            }
        }
        FileOp::Move => {}
    }
    let names = sources.iter().filter_map(|s| s.file_name()).map(|n| n.to_string_lossy().into_owned()).collect();
    Ok(Job { base: exact(base), names, dest: to, bin })
}

/// Reads the selection and checks its size against what it needs.
fn read(job: &Job, rules: &Rules) -> Checked<Plan> {
    let plan = fastops::scan(&job.base, &job.names, rules.limit)?;
    if plan.files.len() < rules.min_files {
        return no("few files");
    }
    if let Some(d) = &job.dest {
        // Room for the files and, roughly, for the space each one wastes.
        let need = plan.bytes + plan.files.len() as u64 * 4096 + (64 << 20);
        let mut free = 0u64;
        let w = wide(d);
        // SAFETY: NUL-terminated path; out-pointer to a local.
        if unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut free, null_mut(), null_mut()) } == 0 || free < need {
            return no("little free space");
        }
    }
    if let Some((bin, limit)) = &job.bin {
        // When it would overflow, Windows decides what goes, and asks where it must.
        if bin_holds(bin).map_or(true, |held| held.saturating_add(plan.bytes) > *limit) {
            return no("bin too full");
        }
    }
    Ok(plan)
}

/// Does the work. `true` = cancelled.
fn perform(job: &Job, plan: &Plan, monitor: fastops::Monitor<'_>) -> (bool, Outcome) {
    // On a hard disk more threads only make the head jump about.
    let quick = is_solid_state(&root_of(&plain(&job.base))) == Some(true);
    let threads = if quick || job.dest.is_some() { fastops::threads() } else { 2 };
    match (&job.dest, &job.bin) {
        (Some(d), _) => {
            let out = fastops::copy(plan, &exact(d), threads, monitor);
            notify(d);
            (out.cancelled, out)
        }
        (None, Some((bin, _))) => {
            let sizes = item_sizes(plan, &job.names);
            let items: Vec<Recycled> = job
                .names
                .iter()
                .zip(sizes)
                .map(|(n, size)| {
                    let from = job.base.join(n);
                    Recycled { original: plain(&from).to_string_lossy().into_owned(), from, size }
                })
                .collect();
            let out = fastops::recycle(bin, &items, filetime_now(), threads, monitor);
            notify(&plain(&job.base));
            notify_bin();
            (out.cancelled, out)
        }
        (None, None) => {
            let out = fastops::delete(plan, threads, monitor);
            notify(&plain(&job.base));
            (out.cancelled, out)
        }
    }
}

/// The size of each selected item, folders with everything in them.
fn item_sizes(plan: &Plan, names: &[String]) -> Vec<u64> {
    let index: std::collections::HashMap<&str, usize> =
        names.iter().enumerate().map(|(i, n)| (n.as_str(), i)).collect();
    let top_of =
        |rel: &Path| rel.components().next().and_then(|c| index.get(c.as_os_str().to_string_lossy().as_ref()).copied());
    let dirs: Vec<Option<usize>> = plan.dirs.iter().map(|d| top_of(d)).collect();
    let mut sizes = vec![0; names.len()];
    for f in &plan.files {
        let i = if f.dir == LOOSE { index.get(f.name.as_str()).copied() } else { dirs[f.dir as usize] };
        if let Some(i) = i {
            sizes[i] += f.size;
        }
    }
    sizes
}

fn filetime_now() -> u64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    116_444_736_000_000_000 + (since.as_nanos() / 100) as u64
}

/// Tells other windows (File Explorer, the desktop) that `dir` changed.
fn notify(dir: &Path) {
    let w = wide(dir);
    // SAFETY: NUL-terminated path, as SHCNF_PATHW says.
    unsafe { SHChangeNotify(SHCNE_UPDATEDIR as i32, SHCNF_PATHW, w.as_ptr().cast(), null()) };
}

/// Has the desktop's Recycle Bin icon show whether the bin is empty. The shell exports this but
/// no import library has it.
fn notify_bin() {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    let dll = wide("shell32.dll");
    // SAFETY: shell32 is loaded (this program links to it); the function takes and returns nothing.
    unsafe {
        let module = GetModuleHandleW(dll.as_ptr());
        if module.is_null() {
            return;
        }
        if let Some(f) = GetProcAddress(module, c"SHUpdateRecycleBinIcon".as_ptr().cast()) {
            let f: unsafe extern "system" fn() = std::mem::transmute(f);
            f();
        }
    }
}

/// Runs a copy, recycle or delete the quick way when that is certain to give what Windows would.
/// `None`: it isn't, and nothing was touched; use Windows' engine. `only`: see `Run`, for what is left
/// to Windows.
pub fn try_fast(op: FileOp, sources: &[PathBuf], dest: Option<&Path>, only: bool) -> Option<io::Result<bool>> {
    let run = Run { interactive: true, only };
    if !ENABLED.load(Ordering::Relaxed) {
        return None;
    }
    let rules = Rules::default();
    let job = check(op, sources, dest, &rules).ok()?;
    let owner = crate::windows::file_op_owner();
    let plan = if op == FileOp::Delete {
        let short = Rules { limit: Duration::from_millis(700), ..rules };
        let (files, size) = match read(&job, &short) {
            Ok(p) => (group_thousands(p.files.len() as u64), Some(p.bytes)),
            Err(Refused::TooSlow(n)) => (format!("more than {}", group_thousands(n as u64)), None),
            Err(Refused::Because(_)) => return None,
        };
        if !confirm_delete(owner, &job.names, &files, size) {
            return Some(Ok(false));
        }
        // Read again: the question may have stood there for a while.
        match read(&job, &rules) {
            Ok(p) => p,
            // Windows gets the folders whole, so it asks for itself: a lot may have changed.
            Err(_) => return Some(crate::windows::shell_file_op(op, sources, None, run)),
        }
    } else {
        read(&job, &rules).ok()?
    };
    let mut window = ProgressWindow::new(owner, op, &plain(&job.base), dest);
    let (cancelled, left) = perform(&job, &plan, &mut |s| window.update(s));
    drop(window);
    if cancelled {
        return Some(Ok(false));
    }
    Some(finish(op, sources, &plan, left, run))
}

/// Hands what is left to Windows, which says what is wrong and offers to retry or skip.
fn finish(op: FileOp, sources: &[PathBuf], plan: &Plan, left: Outcome, run: Run) -> io::Result<bool> {
    match op {
        FileOp::Delete => finish_delete(plan, &left.undeleted, run.interactive),
        FileOp::Copy => finish_copy(left, run),
        // Whatever is in these by now goes to the bin with them, and can be put back.
        FileOp::Recycle | FileOp::Move => {
            let still = sources.iter().filter(|s| crate::stat(&exact(s)).is_some()).cloned().collect();
            let (still, odd) = for_shell(still);
            Ok(crate::windows::shell_file_op(op, &still, None, run)? && none_left(&odd)?)
        }
    }
}

/// The yes was for what was in the folders when they were read. So Windows gets the files of that
/// list that would not go, one by one, and never a folder: it would take along, for good and
/// without a word, whatever has been saved there since.
fn finish_delete(plan: &Plan, undeleted: &[PathBuf], interactive: bool) -> io::Result<bool> {
    let still = undeleted.iter().filter(|f| match crate::stat(f) {
        Some(e) => !e.is_dir,
        None => !fastops::is_gone(f, &plan.base),
    });
    let (files, odd) = for_shell(still.map(|f| plain(f)).collect());
    if !files.is_empty() {
        let done = crate::windows::shell_delete_confirmed(&files, interactive);
        fastops::remove_emptied(plan);
        if !done? {
            return Ok(false);
        }
    }
    none_left(&odd)?;
    let mut folders = fastops::empty_folders_left(plan);
    if folders.is_empty() {
        return Ok(true);
    }
    // A program that watches a folder may need a moment to let go of it.
    std::thread::sleep(Duration::from_millis(200));
    fastops::remove_emptied(plan);
    folders.retain(|f| crate::stat(f).is_some());
    let (folders, odd) = for_shell(folders.iter().map(|f| plain(f)).collect());
    // Asks once more, so nothing that turns up in one now is lost either.
    Ok(crate::windows::shell_delete_folders(&folders, interactive)? && none_left(&odd)?)
}

/// One item that fails does not keep the others from being offered; a cancel does.
fn finish_copy(left: Outcome, run: Run) -> io::Result<bool> {
    let takes = |(f, t): &(PathBuf, PathBuf)| shell_takes(f) && shell_takes(t);
    let pairs = |of: &[(PathBuf, PathBuf)]| of.iter().map(|(f, t)| (plain(f), plain(t))).collect::<Vec<_>>();
    let (dirs, mut odd): (Vec<_>, Vec<_>) = pairs(&left.dirs_left).into_iter().partition(takes);
    // A temporary file may be gone since the selection was read. That is no reason to stop, but
    // files that are out of reach with their folder were not copied, and Windows has to say so.
    let files = pairs(&left.files_left).into_iter();
    let files = files.filter(|(f, _)| !f.parent().is_some_and(|folder| fastops::is_gone(&exact(f), &exact(folder))));
    let (files, odd_files): (Vec<_>, Vec<_>) = files.partition(takes);
    odd.extend(odd_files);
    // One question for all that goes to the same folder.
    let mut groups: Vec<(PathBuf, Vec<PathBuf>)> = Vec::new();
    for (from, into) in dirs {
        match groups.iter_mut().find(|(g, _)| *g == into) {
            Some((_, all)) => all.push(from),
            None => groups.push((into, vec![from])),
        }
    }
    let mut failed = None;
    for (into, from) in groups {
        match crate::windows::shell_file_op(FileOp::Copy, &from, Some(&into), run) {
            Ok(false) => return Ok(false),
            r => failed = failed.or(r.err()),
        }
    }
    let (from, to): (Vec<PathBuf>, Vec<PathBuf>) = files.into_iter().unzip();
    match crate::windows::shell_copy_each(&from, &to, run.interactive) {
        Ok(false) => return Ok(false),
        r => failed = failed.or(r.err()),
    }
    match failed {
        Some(e) => Err(e),
        None => none_left(&odd.into_iter().map(|(f, _)| f).collect::<Vec<_>>()),
    }
}

/// Whether Windows' engine, which takes ordinary paths only, would find exactly this item.
fn shell_takes(p: &Path) -> bool {
    let p = p.to_string_lossy();
    p.encode_utf16().count() < 260 && !loses_its_ending(&p)
}

/// Those Windows' engine can be given, and those it can't.
fn for_shell(items: Vec<PathBuf>) -> (Vec<PathBuf>, Vec<PathBuf>) {
    items.into_iter().partition(|p| shell_takes(p))
}

/// An error that names what could be neither handled here nor given to Windows.
fn none_left(odd: &[PathBuf]) -> io::Result<bool> {
    match odd {
        [] => Ok(true),
        [one] => Err(io::Error::other(format!("{} is in use or protected and was left as it is", one.display()))),
        [first, rest @ ..] => Err(io::Error::other(format!(
            "{} and {} more are in use or protected and were left as they are",
            first.display(),
            group_thousands(rest.len() as u64)
        ))),
    }
}

/// The question Shift+Delete asks.
fn confirm_delete(owner: isize, names: &[String], files: &str, size: Option<u64>) -> bool {
    let what = match names {
        [one] => format!("\"{one}\""),
        many => format!("these {} items", group_thousands(many.len() as u64)),
    };
    let size = size.map_or_else(String::new, |s| format!(", {}", format_bytes(s)));
    let body = wide(format!("Are you sure you want to permanently delete {what}?\n\n{files} files{size}"));
    let title = wide(if names.len() == 1 { "Delete Folder" } else { "Delete Multiple Items" });
    com_init();
    // SAFETY: NUL-terminated texts; the owner is the app's window or null.
    let r = unsafe {
        MessageBoxW(owner as HWND, body.as_ptr(), title.as_ptr(), MB_YESNO | MB_ICONWARNING | MB_SETFOREGROUND)
    };
    r == IDYES
}

/// CLSID_ProgressDialog.
const PROGRESS_DIALOG: windows::core::GUID = windows::core::GUID::from_u128(0xF8383852_FCD3_11D1_A6B9_006097DF5BD4);

/// Windows' own copy window (time left, speed graph, pause, cancel), shown once an operation has
/// taken a moment.
pub struct ProgressWindow {
    owner: isize,
    op: FileOp,
    from: PathBuf,
    to: Option<PathBuf>,
    since: Instant,
    dialog: Option<windows::Win32::UI::Shell::IOperationsProgressDialog>,
    failed: bool,
}

impl ProgressWindow {
    pub fn new(owner: isize, op: FileOp, from: &Path, to: Option<&Path>) -> Self {
        ProgressWindow {
            owner,
            op,
            from: from.to_path_buf(),
            to: to.map(Path::to_path_buf),
            since: Instant::now(),
            dialog: None,
            failed: false,
        }
    }

    pub fn is_open(&self) -> bool {
        self.dialog.is_some()
    }

    pub fn open(&mut self) -> windows::core::Result<()> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
        use windows::Win32::UI::Shell::{
            IOperationsProgressDialog, IShellItem, OPPROGDLG_ENABLEPAUSE, OPPROGDLG_NOMULTIDAYESTIMATES,
            SPACTION_COPYING, SPACTION_DELETING, SPACTION_RECYCLING,
        };
        com_init();
        let action = match self.op {
            FileOp::Recycle => SPACTION_RECYCLING,
            FileOp::Delete => SPACTION_DELETING,
            FileOp::Copy | FileOp::Move => SPACTION_COPYING,
        };
        let flags = OPPROGDLG_ENABLEPAUSE.0 as u32 | OPPROGDLG_NOMULTIDAYESTIMATES.0 as u32;
        // SAFETY: COM is set up on this thread, which also makes every later call.
        let d: IOperationsProgressDialog = unsafe { CoCreateInstance(&PROGRESS_DIALOG, None, CLSCTX_INPROC_SERVER)? };
        unsafe {
            d.StartProgressDialog(HWND(self.owner as *mut _), flags)?;
            d.SetOperation(action)?;
        }
        let from: Option<IShellItem> = crate::shell_ns::item(&self.from).ok();
        let to: Option<IShellItem> = self.to.as_deref().and_then(|t| crate::shell_ns::item(t).ok());
        // Only the "from … to …" line: the window works without it.
        let _ = unsafe { d.UpdateLocations(from.as_ref(), to.as_ref(), None) };
        self.dialog = Some(d);
        Ok(())
    }

    pub fn update(&mut self, s: &Status) -> Flow {
        if self.dialog.is_none() {
            if self.failed || self.since.elapsed() < Duration::from_millis(500) {
                return Flow::Go;
            }
            self.failed = self.open().is_err();
        }
        let Some(d) = &self.dialog else { return Flow::Go };
        use windows::Win32::UI::Shell::PropertiesSystem::{PDOPS_CANCELLED, PDOPS_PAUSED, PDOPS_STOPPED};
        // Small files cost time each, big ones by their bytes: count both.
        let points = |items: u64, bytes: u64| items * 65_536 + bytes;
        // SAFETY: on the thread that made the dialog.
        unsafe {
            let _ = d.UpdateProgress(
                points(s.items, s.bytes),
                points(s.items_total, s.bytes_total),
                s.bytes,
                s.bytes_total,
                s.items,
                s.items_total,
            );
            match d.GetOperationStatus() {
                Ok(x) if x == PDOPS_PAUSED => Flow::Pause,
                Ok(x) if x == PDOPS_CANCELLED || x == PDOPS_STOPPED => Flow::Cancel,
                _ => Flow::Go,
            }
        }
    }
}

impl Drop for ProgressWindow {
    fn drop(&mut self) {
        if let Some(d) = self.dialog.take() {
            // SAFETY: on the thread that made the dialog.
            let _ = unsafe { d.StopProgressDialog() };
        }
    }
}

/// The quick way without any window, for tests and measurements: what it did, or why it refused.
/// What it could not do is reported, not handed to Windows.
pub fn run_quietly(op: FileOp, sources: &[PathBuf], dest: Option<&Path>, rules: &Rules) -> Result<Outcome, Refused> {
    let job = check(op, sources, dest, rules)?;
    let plan = read(&job, rules)?;
    Ok(perform(&job, &plan, &mut |_| Flow::Go).1)
}

/// The whole quick way without any window and with only these items, for tests: `meanwhile` runs after the work and before
/// what is left goes to Windows.
pub fn run_to_the_end(
    op: FileOp,
    sources: &[PathBuf],
    dest: Option<&Path>,
    rules: &Rules,
    meanwhile: impl FnOnce(),
) -> Result<io::Result<bool>, Refused> {
    let job = check(op, sources, dest, rules)?;
    let plan = read(&job, rules)?;
    let (_, left) = perform(&job, &plan, &mut |_| Flow::Go);
    meanwhile();
    Ok(finish(op, sources, &plan, left, Run { interactive: false, only: true }))
}

/// What stands in the way of the quick way on this PC, for the test log.
pub fn describe(root: &str) -> String {
    let sid = user_sid();
    let bin = sid.as_deref().and_then(|s| bin_folder(root, s));
    format!(
        "{root}: NTFS {}, solid state {:?}, bin folder {}, bin limit {:?}, bin holds {:?}, synced folders {}",
        is_local_ntfs(root),
        is_solid_state(root),
        bin.is_some(),
        bin_limit(root).map(format_bytes),
        bin.and_then(|b| bin_holds(&b).ok()).map(format_bytes),
        sid.map_or(0, |s| sync_folders(&s).len()),
    )
}
