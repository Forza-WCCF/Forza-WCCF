//! A memory snapshot at a crash, so every crash leaves enough to find its cause.  The report printed at a crash says
//! WHERE (address, registers, the callers); the snapshot holds what WHY needs.  Two per crash, in data\dumps (beside data\logs, so a start's log
//! rotation never zips them): _lean = every thread's stack, the memory it points to and every memory region's state
//! (so a fault's page shows whether it was still mapped at the crash), a cabinet ~1 MB, ~90 KB zipped: SAVE LOGS puts it
//! in the ZIP; and _full = also the program's globals (the server 3.5 MB, a cabinet 36 MB: kept on this PC).  The newest
//! `DUMPS_KEEP` of each kind stay.  Open with Visual Studio or WinDbg (.effmach x86).
//!
//! dbghelp's MiniDumpWriteDump through windows-sys, not the minidump-writer crate: on Windows that crate is a wrapper of
//! the same call that needs a crash context (EXCEPTION_POINTERS inside the crashed process, which a debugger does not
//! have), opens the process again by pid with PROCESS_ALL_ACCESS, and brings goblin, serde and a dozen other crates.

use std::fs;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::ptr;
use std::time::SystemTime;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Diagnostics::Debug::{MINIDUMP_TYPE, MiniDumpWriteDump};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_DUP_HANDLE, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ,
};

/// Handles, unloaded modules, indirectly referenced memory, process/thread data, thread info, full memory info.
const DUMP_LEAN: MINIDUMP_TYPE = 0x1164 | 0x800;
/// The lean one plus the data segments (the globals).
const DUMP_FULL: MINIDUMP_TYPE = DUMP_LEAN | 0x1;
const DUMPS_KEEP: usize = 5;

/// Both snapshots of a process the debugger holds stopped, into `folder` -> a line for the log.  Never fails: a report
/// must not stop the debugger.
pub(crate) fn write_dumps(hproc: HANDLE, pid: u32, name: &str, why: &str, folder: &Path) -> String {
    write(hproc, pid, name, why, folder, true)
}

/// `write_dumps`, the lean snapshot alone unless `full`.
fn write(hproc: HANDLE, pid: u32, name: &str, why: &str, folder: &Path, full: bool) -> String {
    if let Err(e) = fs::create_dir_all(folder) {
        return format!("memory snapshot ({why}) not written: {e}");
    }
    let t = crate::logs::local(SystemTime::now());
    let stem = format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}_{}_{pid}",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second(),
        Path::new(name).file_stem().and_then(|s| s.to_str()).unwrap_or(name)
    );
    let mut made = Vec::new();
    for (kind, flags) in [("lean", DUMP_LEAN), ("full", DUMP_FULL)]
        .into_iter()
        .take(if full { 2 } else { 1 })
    {
        let path = folder.join(format!("{stem}_{kind}.dmp"));
        let file = match fs::File::create(&path) {
            Ok(f) => f,
            Err(e) => {
                made.push(format!("{kind}: cannot create ({})", e.raw_os_error().unwrap_or(0)));
                continue;
            }
        };
        // SAFETY: `hproc` is the debuggee's handle from its debug event (all access), the file handle is live; no
        // exception, user-stream or callback parameters.
        let ok = unsafe {
            MiniDumpWriteDump(
                hproc,
                pid,
                file.as_raw_handle(),
                flags,
                ptr::null(),
                ptr::null(),
                ptr::null(),
            )
        } != 0;
        let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32;
        drop(file);
        made.push(if ok {
            format!("{kind} {} KB", fs::metadata(&path).map_or(0, |m| m.len()) / 1024)
        } else {
            format!("{kind}: failed 0x{err:08X}")
        });
        prune(folder, kind);
    }
    format!("memory snapshot ({why}): data\\dumps\\{stem}_* - {}", made.join(", "))
}

/// The newest `DUMPS_KEEP` snapshots of one `kind` stay; the older ones, whose names sort by their timestamp, go.
fn prune(folder: &Path, kind: &str) {
    let suffix = format!("_{kind}.dmp");
    let mut old: Vec<_> = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(&suffix))
        .collect();
    old.sort();
    for n in &old[..old.len().saturating_sub(DUMPS_KEEP)] {
        let _ = fs::remove_file(folder.join(n));
    }
}

/// A lean snapshot of the game's client and match engines now running from `game`'s folders (SAVE LOGS puts the newest
/// in its ZIP), into `folder`; a line each for the log.  Nothing running: nothing written.  The programs are only read
/// (dbghelp holds their threads for a moment); one that cannot be opened is left out.
pub fn dump_running(game: &Path, folder: &Path) -> Vec<String> {
    let mut lines = Vec::new();
    for p in crate::procs::game_processes(game).into_iter().filter(|p| {
        matches!(
            p.name.to_lowercase().as_str(),
            "client_release.exe" | "match_release.exe"
        )
    }) {
        lines.extend(dump_one(p.pid, &p.name, "SAVE LOGS", folder));
    }
    lines
}

/// A lean snapshot of the running program `pid`, into `folder`, and its line for the log.  None: it cannot be opened.
pub(crate) fn dump_one(pid: u32, name: &str, why: &str, folder: &Path) -> Option<String> {
    // SAFETY: the handle is checked, used for the one call and closed.
    let h = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_DUP_HANDLE, 0, pid) };
    if h.is_null() {
        return None;
    }
    let line = write(h, pid, name, why, folder, false);
    // SAFETY: as above.
    unsafe { CloseHandle(h) };
    Some(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two more snapshots of one kind than `DUMPS_KEEP`: the newest `DUMPS_KEEP` stay, the two oldest go, and the other
    /// kind and other files are left.
    #[test]
    fn pruning_keeps_the_newest_dumps() {
        let t = crate::scratch();
        let folder = t.path();
        let name = |i: usize| format!("202601{i:02}-120000_Client_Release_100_lean.dmp");
        for i in 1..=DUMPS_KEEP + 2 {
            fs::write(folder.join(name(i)), b"x").unwrap();
        }
        fs::write(folder.join("20260101-000000_Client_Release_100_full.dmp"), b"x").unwrap();
        fs::write(folder.join("notes.txt"), b"x").unwrap();
        prune(folder, "lean");
        let mut left: Vec<String> = fs::read_dir(folder)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        let mut want: Vec<String> = (3..=DUMPS_KEEP + 2).map(name).collect();
        want.push("20260101-000000_Client_Release_100_full.dmp".to_owned());
        want.push("notes.txt".to_owned());
        want.sort();
        assert_eq!(left, want);
    }
}
