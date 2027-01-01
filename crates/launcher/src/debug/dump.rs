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

use std::ffi::c_void;
use std::fs;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::ptr;
use std::time::SystemTime;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, TRUE};
use windows_sys::Win32::System::Diagnostics::Debug::{
    MINIDUMP_CALLBACK_INFORMATION, MINIDUMP_CALLBACK_INPUT, MINIDUMP_CALLBACK_OUTPUT, MINIDUMP_CALLBACK_OUTPUT_0_0,
    MINIDUMP_TYPE, MemoryCallback, MiniDumpWriteDump,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQueryEx};
use windows_sys::Win32::System::Threading::{
    OpenProcess, OpenThread, PROCESS_DUP_HANDLE, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ, THREAD_GET_CONTEXT,
    THREAD_QUERY_INFORMATION,
};

/// Handles, unloaded modules, indirectly referenced memory, process/thread data, thread info, full memory info.
const DUMP_LEAN: MINIDUMP_TYPE = 0x1164 | 0x800;
/// The lean one plus the data segments (the globals).
const DUMP_FULL: MINIDUMP_TYPE = DUMP_LEAN | 0x1;
const DUMPS_KEEP: usize = 5;
/// The most of one thread's 32-bit stack a snapshot takes, from its top.
const STACK_MAX: u64 = 256 * 1024;

/// The 32-bit stacks of `pid`'s threads in use, as (address, bytes).  A 64-bit dbghelp saves the 64-bit stack of a
/// 32-bit program's thread and only bits of the other: without these a snapshot of a hang does not say where it is.
/// None for a 64-bit program.  A thread that runs on meanwhile may give a stale top, a hung or held one does not.
fn stacks32(hproc: HANDLE, pid: u32) -> Vec<(u64, u32)> {
    let mut out = Vec::new();
    // SAFETY: a thread list of our own, checked and closed below.
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snap == INVALID_HANDLE_VALUE {
        return out;
    }
    let mut t = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    // SAFETY: the live list and an entry with its size set.
    let mut more = unsafe { Thread32First(snap, &mut t) } != 0;
    while more {
        if t.th32OwnerProcessID == pid {
            // SAFETY: the handle may be null, which `context` takes; closed once.
            let h = unsafe { OpenThread(THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION, 0, t.th32ThreadID) };
            if let Some(ctx) = super::context(h) {
                let top = u64::from(ctx.Esp);
                let mut m = MEMORY_BASIC_INFORMATION::default();
                // SAFETY: only asks about an address of the other process; `m` is live and its size given.
                let n = unsafe { VirtualQueryEx(hproc, top as *const c_void, &mut m, size_of_val(&m)) };
                // the committed part of a stack is one region that ends at its base
                let end = m.BaseAddress as u64 + m.RegionSize as u64;
                if n != 0 && end > top {
                    out.push((top, (end - top).min(STACK_MAX) as u32));
                }
            }
            if !h.is_null() {
                // SAFETY: opened above.
                unsafe { CloseHandle(h) };
            }
        }
        // SAFETY: as Thread32First.
        more = unsafe { Thread32Next(snap, &mut t) } != 0;
    }
    // SAFETY: opened above.
    unsafe { CloseHandle(snap) };
    out
}

/// dbghelp's callback: it asks for more memory until it gets none, and takes the next of the ranges left (`param`).
/// Everything else stays as dbghelp has it.
unsafe extern "system" fn add_stacks(
    param: *mut c_void,
    input: *const MINIDUMP_CALLBACK_INPUT,
    output: *mut MINIDUMP_CALLBACK_OUTPUT,
) -> i32 {
    // SAFETY: dbghelp passes its live input and output, and `param` is `write`'s list, used by this one thread.
    unsafe {
        if (*input).CallbackType == MemoryCallback as u32 {
            let Some((at, len)) = (*param.cast::<Vec<(u64, u32)>>()).pop() else {
                return 0;
            };
            (*output).Anonymous.Anonymous1 = MINIDUMP_CALLBACK_OUTPUT_0_0 {
                MemoryBase: at,
                MemorySize: len,
            };
        }
    }
    TRUE
}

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
        let mut stacks = stacks32(hproc, pid);
        let more = MINIDUMP_CALLBACK_INFORMATION {
            CallbackRoutine: Some(add_stacks),
            CallbackParam: (&raw mut stacks).cast(),
        };
        // SAFETY: `hproc` is the debuggee's handle from its debug event (all access) or `dump_one`'s, the file handle is
        // live; no exception or user-stream parameters; the callback and its list outlive the call.
        let ok =
            unsafe { MiniDumpWriteDump(hproc, pid, file.as_raw_handle(), flags, ptr::null(), ptr::null(), &more) } != 0;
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

    /// A 32-bit program that waits: its snapshot holds each thread's own stack, from its top to its base.
    #[test]
    fn a_snapshot_holds_the_32_bit_stacks() {
        let windows = std::env::var("SystemRoot").unwrap();
        // waits for its input
        let mut kid = std::process::Command::new(Path::new(&windows).join(r"SysWOW64\cmd.exe"))
            .arg("/q")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_secs(1));
        let t = crate::scratch();
        // SAFETY: a child of ours, kept running; closed below.
        let h = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, kid.id()) };
        let stacks = stacks32(h, kid.id());
        // SAFETY: opened above.
        unsafe { CloseHandle(h) };
        let line = dump_one(kid.id(), "cmd.exe", "test", t.path());
        kid.kill().unwrap();
        kid.wait().unwrap();
        assert!(!stacks.is_empty(), "no 32-bit thread found");
        let file = fs::read_dir(t.path()).unwrap().next().unwrap().unwrap().path();
        let d = fs::read(file).unwrap();
        let int = |at: usize| u32::from_le_bytes(d[at..at + 4].try_into().unwrap()) as usize;
        // the header's directory (count at 8, offset at 12), then stream 5: a count and {u64 address, u32 size, u32 offset}
        let list = (0..int(8))
            .map(|i| int(12) + 12 * i)
            .find(|&e| int(e) == 5)
            .map(|e| int(e + 8))
            .unwrap();
        let saved: Vec<(u64, u64)> = (0..int(list))
            .map(|i| list + 4 + 16 * i)
            .map(|e| (u64::from_le_bytes(d[e..e + 8].try_into().unwrap()), int(e + 8) as u64))
            .collect();
        for (at, len) in stacks {
            assert!(
                saved.iter().any(|&(a, n)| a <= at && at + u64::from(len) <= a + n),
                "stack at {at:#x}, {len} bytes, is not in the snapshot ({line:?})"
            );
        }
    }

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
