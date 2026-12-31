//! Which apps have a file open, asked from Windows' Restart Manager (what installers use before
//! they replace a file). It needs no administrator rights and changes nothing.
//!
//! Restart Manager knows files, not folders, so a folder is asked about through the files in it.
//! An app that only has a folder as its current directory is therefore not found.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
use windows_sys::Win32::System::RestartManager::{
    CCH_RM_SESSION_KEY, RM_PROCESS_INFO, RmEndSession, RmGetList, RmRegisterResources, RmStartSession,
};

use crate::windows::wide;
use crate::{FileUser, InUse, MAX_IN_USE_FILES};

struct Session(u32);

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: the handle came from `RmStartSession` and is ended once.
        unsafe { RmEndSession(self.0) };
    }
}

fn check(code: u32) -> io::Result<()> {
    if code == ERROR_SUCCESS { Ok(()) } else { Err(io::Error::from_raw_os_error(code as i32)) }
}

pub fn in_use(paths: &[PathBuf], cancel: &AtomicBool) -> io::Result<InUse> {
    let (files, partial) = files_of(paths, cancel);
    let mut out = InUse { users: Vec::new(), files: files.len(), partial };
    if files.is_empty() || cancel.load(Ordering::Relaxed) {
        return Ok(out);
    }
    let mut session = 0u32;
    let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
    // SAFETY: both pointers are to live locals; the key buffer has the documented length.
    check(unsafe { RmStartSession(&mut session, 0, key.as_mut_ptr()) })?;
    let session = Session(session);
    let names: Vec<Vec<u16>> = files.iter().map(wide).collect();
    let ptrs: Vec<*const u16> = names.iter().map(|n| n.as_ptr()).collect();
    // SAFETY: `ptrs` holds `ptrs.len()` null-terminated strings that outlive the call; no apps
    // or services are given, so their pointers may be null.
    check(unsafe {
        RmRegisterResources(session.0, ptrs.len() as u32, ptrs.as_ptr(), 0, std::ptr::null(), 0, std::ptr::null())
    })?;
    // Apps come and go between the two calls, so the list may outgrow the size just given.
    let mut list: Vec<RM_PROCESS_INFO> = Vec::new();
    for _ in 0..8 {
        let (mut needed, mut count, mut reasons) = (0u32, list.len() as u32, 0u32);
        let buf = if list.is_empty() { std::ptr::null_mut() } else { list.as_mut_ptr() };
        // SAFETY: `buf` has room for `count` records (null with a count of 0 only asks for the size).
        let code = unsafe { RmGetList(session.0, &mut needed, &mut count, buf, &mut reasons) };
        if code == ERROR_MORE_DATA {
            // SAFETY: the record is plain integers, for which all zeroes is a valid value.
            list.resize(needed as usize + 4, unsafe { std::mem::zeroed() });
            continue;
        }
        check(code)?;
        list.truncate(count as usize);
        out.users = list.iter().map(user).collect();
        out.users.sort_by(|a, b| (a.name.to_lowercase(), a.pid).cmp(&(b.name.to_lowercase(), b.pid)));
        return Ok(out);
    }
    Err(io::Error::other("the list of apps kept changing"))
}

fn user(info: &RM_PROCESS_INFO) -> FileUser {
    let text = |s: &[u16]| String::from_utf16_lossy(&s[..s.iter().position(|&c| c == 0).unwrap_or(s.len())]);
    let service = text(&info.strServiceShortName);
    FileUser {
        pid: info.Process.dwProcessId,
        name: text(&info.strAppName),
        service: (!service.is_empty()).then_some(service),
    }
}

/// The files to ask about: `paths` themselves, or for folders the files in them, up to
/// [`MAX_IN_USE_FILES`]; and whether files were left out.
fn files_of(paths: &[PathBuf], cancel: &AtomicBool) -> (Vec<PathBuf>, bool) {
    let mut files: Vec<PathBuf> = Vec::new();
    let mut partial = false;
    for path in paths {
        let room = MAX_IN_USE_FILES.saturating_sub(files.len());
        if room == 0 {
            partial = true;
            break;
        }
        // A link's own target may be anywhere (and huge), so only real folders are walked.
        match std::fs::symlink_metadata(path) {
            Ok(m) if m.is_dir() => {
                let (found, more) = folder_files(path, room, cancel);
                files.extend(found);
                partial |= more;
            }
            _ => files.push(path.clone()),
        }
    }
    (files, partial)
}

fn folder_files(root: &Path, room: usize, cancel: &AtomicBool) -> (Vec<PathBuf>, bool) {
    // Stops the walk when there are enough files, or when the caller gave up.
    let stop = AtomicBool::new(false);
    let found = Mutex::new(Vec::new());
    crate::walk_parallel(root, 4, &stop, &|rel, entries| {
        if cancel.load(Ordering::Relaxed) {
            stop.store(true, Ordering::Relaxed);
        }
        let mut found = found.lock().unwrap_or_else(|e| e.into_inner());
        found.extend(entries.iter().filter(|e| !e.is_dir).map(|e| root.join(rel).join(&e.name)));
        if found.len() > room {
            stop.store(true, Ordering::Relaxed);
        }
    });
    let mut found = found.into_inner().unwrap_or_else(|e| e.into_inner());
    let more = found.len() > room;
    found.truncate(room);
    (found, more)
}
