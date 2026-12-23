//! What runs on this PC, as the run sees it: processes by full path, their windows, the TCP and UDP ports something listens on
//! and the named pipes.  Read-only except `kill` and showing or hiding a window.  Port of kit_common.py's processes,
//! same_form, game_processes, kill, listening_ports, pipes, windows_of, top_windows, hide_windows and show_windows,
//! with the Prefer-System32 check the 2010-11 run refuses to start under.

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::{fs, mem, ptr};

use windows_sys::Win32::Foundation::{
    CloseHandle, FALSE, HWND, INVALID_HANDLE_VALUE, LPARAM, TRUE, WPARAM,
};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetTcpTable, GetUdpTable, MIB_TCP_STATE_LISTEN, MIB_TCPROW_LH, MIB_UDPROW,
};
use windows_sys::Win32::Storage::FileSystem::GetLongPathNameW;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::SystemServices::PROCESS_MITIGATION_IMAGE_LOAD_POLICY;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessMitigationPolicy, OpenProcess, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, ProcessImageLoadPolicy,
    QueryFullProcessImageNameW, TerminateProcess,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GW_OWNER, GetClassNameW, GetWindow, GetWindowTextW,
    GetWindowThreadProcessId, IsWindowVisible, SMTO_ABORTIFHUNG, SMTO_BLOCK, SW_HIDE,
    SW_SHOWNOACTIVATE, SendMessageTimeoutW, ShowWindowAsync, WM_GETTEXT,
};
use windows_sys::core::BOOL;

/// The game's programs, lower case.
pub const GAME_EXES: [&str; 5] = [
    "client_release.exe",
    "control_release.exe",
    "match_release.exe",
    "logowin.exe",
    "fpr_emu.exe",
];

/// The window classes `show_windows` brings back: a dialog and a console (what the server and the scripts open).
const SHOWN_CLASSES: [&str; 2] = ["#32770", "ConsoleWindowClass"];

/// One running process: its id, its parent's, its file name and its full path (empty if Windows would not say).
#[derive(Clone, Debug, PartialEq)]
pub struct Proc {
    pub pid: u32,
    pub parent: u32,
    pub name: String,
    pub path: PathBuf,
}

/// Every process by name, without its path (cheap: the panel counts seats with it).
pub fn snapshot() -> Vec<Proc> {
    let mut out = Vec::new();
    // SAFETY: the snapshot handle is checked and closed once; the entry is plain data with its size set.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return out;
        }
        let mut e: PROCESSENTRY32W = mem::zeroed();
        e.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snap, &mut e);
        while ok != 0 {
            let len = e
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(e.szExeFile.len());
            out.push(Proc {
                pid: e.th32ProcessID,
                parent: e.th32ParentProcessID,
                name: String::from_utf16_lossy(&e.szExeFile[..len]),
                path: PathBuf::new(),
            });
            ok = Process32NextW(snap, &mut e);
        }
        CloseHandle(snap);
    }
    out
}

/// Every process, with the full path of those this user may look at.
pub fn processes() -> Vec<Proc> {
    let mut out = snapshot();
    for p in &mut out {
        p.path = image(p.pid).unwrap_or_default();
    }
    out
}

/// The full path of a process's program, as Windows reports it (a program started through a junction: under the
/// junction's target), with 8.3 short names expanded: Windows keeps the form the program was started with
/// (C:\Users\RUNNER~1 on the CI runner), and [`same_form`] expands them on the folder's side.
pub fn image(pid: u32) -> Option<PathBuf> {
    // SAFETY: the handle is checked and closed once; the buffer and its length go together.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid);
        if h.is_null() {
            return None;
        }
        let mut buf = vec![0u16; 32_768];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len);
        CloseHandle(h);
        (ok != 0).then(|| long_name(&PathBuf::from(OsString::from_wide(&buf[..len as usize]))))
    }
}

/// A path with Windows' case folded and `/` as `\` (os.path.normcase): the form to compare a process's path in.
pub fn normcase(path: &Path) -> String {
    path.to_string_lossy().replace('/', "\\").to_lowercase()
}

/// A path in the form Windows reports a running program's: absolute, junctions and links resolved, case folded
/// (os.path.normcase(os.path.realpath(..))).  A kit started through its first-run link C:\Games\Forza-WCCF\2010-2011
/// runs programs that Windows reports under the link's target, so a path made from the kit's folder is put in this
/// form before it is compared with a process's (2026-10-12: "stop" found none of the kit's helpers).  The part that
/// does not exist is kept as it is.  8.3 short names (C:\Users\RUNNER~1) are expanded: canonicalize can keep them,
/// while Windows reports a process's path in long names (2026-10-21, the CI runner's %TEMP%).
pub fn same_form(path: &Path) -> String {
    let full = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut rest = Vec::new();
    let mut at = full.as_path();
    let resolved = loop {
        if let Ok(real) = fs::canonicalize(at) {
            break long_name(&real);
        }
        match (at.parent(), at.file_name()) {
            (Some(up), Some(name)) => {
                rest.push(name);
                at = up;
            }
            // nothing above this resolves (an unplugged drive, an offline share): the path is kept as it is, and the
            // parts pushed so far are not added to it a second time
            _ => {
                rest.clear();
                break full.clone();
            }
        }
    };
    let resolved = rest.iter().rev().fold(resolved, |p, n| p.join(n));
    let text = resolved.to_string_lossy();
    // canonicalize answers in the \\?\ form; Python's realpath and Windows' process paths do not
    let text = match text.strip_prefix(r"\\?\UNC\") {
        Some(unc) => format!(r"\\{unc}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned(),
    };
    normcase(Path::new(&text))
}

/// An existing path with its 8.3 short names expanded (GetLongPathNameW); the path itself if Windows would not say.
fn long_name(path: &Path) -> PathBuf {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut buf = vec![0u16; 32_768];
    // SAFETY: wide ends in a 0; the buffer and its length go together.
    let n = unsafe { GetLongPathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if n == 0 || n >= buf.len() {
        return path.to_path_buf();
    }
    PathBuf::from(OsString::from_wide(&buf[..n]))
}

/// The game's programs running from this game's folders (the game folder and the seat1 and misc folders beside it).
pub fn game_processes(game: &Path) -> Vec<Proc> {
    // resolved before its parent is taken: a seat's own folder may be a run junction (`launcher::alias`)
    let game = PathBuf::from(same_form(game));
    let root = same_form(game.parent().unwrap_or(&game)) + "\\";
    processes()
        .into_iter()
        .filter(|p| {
            GAME_EXES.contains(&p.name.to_lowercase().as_str())
                && normcase(&p.path).starts_with(&root)
        })
        .collect()
}

/// A program running from `dir` (in the form Windows reports it), this process aside: Launcher.exe's UPDATE writes
/// over the kit only when there is none.
pub fn running_from(dir: &Path) -> Option<PathBuf> {
    let root = same_form(dir) + "\\";
    let me = std::process::id();
    processes()
        .into_iter()
        .find(|p| p.pid != me && normcase(&p.path).starts_with(&root))
        .map(|p| p.path)
}

/// Ends a process at once (no questions to the program): true if Windows did.
pub fn kill(pid: u32) -> bool {
    // SAFETY: the handle is checked and closed once.
    unsafe {
        let h = OpenProcess(PROCESS_TERMINATE, FALSE, pid);
        if h.is_null() {
            return false;
        }
        let ok = TerminateProcess(h, 1) != 0;
        CloseHandle(h);
        ok
    }
}

/// A top-level window: its handle, class name, title and whether it is visible. A dialog (`#32770`) also tells
/// whether it has an owner window, a Static child and an OK button (a message box's shape).
pub struct Window {
    pub hwnd: HWND,
    pub class: String,
    pub title: String,
    pub visible: bool,
    /// The dialog has an owner window (`GW_OWNER`), as a message box shown by a program has.
    pub owner: bool,
    /// The dialog has a Static child (its message text or a label).
    pub has_static: bool,
    /// The dialog has a Button child whose text is OK.
    pub has_ok_button: bool,
}

/// What a dialog's children include, for [`Window`].
struct DialogChildren {
    has_static: bool,
    has_ok_button: bool,
}

unsafe extern "system" fn dialog_child(hwnd: HWND, lp: LPARAM) -> BOOL {
    // SAFETY: lp is the &mut DialogChildren given to EnumChildWindows, alive for the enumeration.
    let children = unsafe { &mut *(lp as *mut DialogChildren) };
    let mut class = [0u16; 32];
    // SAFETY: a child window handle Windows gave; the buffer and its length go together.
    let n = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), 32) }.max(0) as usize;
    let class = String::from_utf16_lossy(&class[..n]);
    if class.eq_ignore_ascii_case("Static") {
        children.has_static = true;
    } else if class.eq_ignore_ascii_case("Button") && button_is_ok(hwnd) {
        children.has_ok_button = true;
    }
    TRUE
}

/// A button's text is OK ("OK" or "&OK", any case); the control's own id is not the same on every Windows build.
fn button_is_ok(hwnd: HWND) -> bool {
    let mut buf = [0u16; 16];
    let mut n = 0usize;
    // SAFETY: the buffer and its length go together; WM_GETTEXT carries no pointer across the call; the 500 ms
    // timeout keeps a hung program from stalling the caller.
    let ok = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_GETTEXT,
            buf.len() as WPARAM,
            buf.as_mut_ptr() as LPARAM,
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            500,
            &mut n,
        )
    };
    if ok == 0 {
        return false;
    }
    let text = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
    text.trim()
        .trim_start_matches('&')
        .eq_ignore_ascii_case("ok")
}

/// Every top-level window of a process (a console counts as the program's that writes to it).
pub fn windows(pid: u32) -> Vec<Window> {
    struct Find {
        pid: u32,
        found: Vec<Window>,
    }
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
        // SAFETY: lp is the &mut Find given to EnumWindows below, alive for the whole enumeration.
        let find = unsafe { &mut *(lp as *mut Find) };
        let mut owner = 0;
        // SAFETY: a window handle Windows gave; the buffers and their lengths go together.
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut owner);
            if owner == find.pid {
                let (mut class, mut title) = ([0u16; 256], [0u16; 256]);
                let c = GetClassNameW(hwnd, class.as_mut_ptr(), 256).max(0) as usize;
                let t = GetWindowTextW(hwnd, title.as_mut_ptr(), 256).max(0) as usize;
                let class = String::from_utf16_lossy(&class[..c]);
                let (owner, has_static, has_ok_button) = if class == "#32770" {
                    let mut children = DialogChildren {
                        has_static: false,
                        has_ok_button: false,
                    };
                    EnumChildWindows(hwnd, Some(dialog_child), (&raw mut children) as LPARAM);
                    (
                        !GetWindow(hwnd, GW_OWNER).is_null(),
                        children.has_static,
                        children.has_ok_button,
                    )
                } else {
                    (false, false, false)
                };
                find.found.push(Window {
                    hwnd,
                    class,
                    title: String::from_utf16_lossy(&title[..t]),
                    visible: IsWindowVisible(hwnd) != 0,
                    owner,
                    has_static,
                    has_ok_button,
                });
            }
        }
        TRUE
    }
    let mut find = Find {
        pid,
        found: Vec::new(),
    };
    // SAFETY: `find` outlives the call; `each` only touches it through lp.
    unsafe { EnumWindows(Some(each), (&raw mut find) as LPARAM) };
    find.found
}

/// The process has a visible top-level window (kit_common.windows_of, as play.py uses it), or the 2017-18 projector's
/// window hidden by its setting: the run must not take that for a closed one.
pub fn has_window(pid: u32) -> bool {
    windows(pid)
        .iter()
        .any(|w| w.visible || w.title.starts_with(crate::kit::PROJECTOR_TITLE))
}

/// Hides one window; asynchronous, as [`hide_windows`].
pub fn hide_window(w: &Window) {
    // SAFETY: a window handle Windows just gave.
    unsafe {
        ShowWindowAsync(w.hwnd, SW_HIDE);
    }
}

/// Hides every visible top-level window of a process; their titles.  Asynchronous: never waits for the program (a stuck
/// one included), so the windows go a moment later.
pub fn hide_windows(pid: u32) -> Vec<String> {
    windows(pid)
        .into_iter()
        .filter(|w| w.visible)
        .inspect(hide_window)
        .map(|w| w.title)
        .collect()
}

/// Shows a process's hidden dialog and console windows again without taking the keyboard - never its other hidden
/// windows (Windows' own helpers such as "Default IME"); their titles.
pub fn show_windows(pid: u32) -> Vec<String> {
    windows(pid)
        .into_iter()
        .filter(|w| !w.visible && SHOWN_CLASSES.contains(&w.class.as_str()))
        // SAFETY: a window handle Windows just gave.
        .inspect(|w| unsafe {
            ShowWindowAsync(w.hwnd, SW_SHOWNOACTIVATE);
        })
        .map(|w| w.title)
        .collect()
}

/// The IPv4 TCP ports something listens on, from Windows' own table (not netstat's translated text); empty when the
/// table could not be read (the readiness gate takes that for "the server is not up": use [`listening_ports_result`]
/// there, which says why).
pub fn listening_ports() -> Vec<u16> {
    listening_ports_result().unwrap_or_default()
}

/// [`listening_ports`] with the OS error Windows gave after its five tries.
pub fn listening_ports_result() -> std::io::Result<Vec<u16>> {
    let mut error = 0u32;
    for _ in 0..5 {
        let mut size = 0u32;
        // SAFETY: a size query first (no buffer), then a buffer of the size Windows asked for and room to grow; the
        // table is a row count and that many rows, u32-aligned like the buffer.
        unsafe {
            GetTcpTable(ptr::null_mut(), &mut size, FALSE);
            let mut buf = vec![0u32; (size as usize + 1024) / 4];
            let mut size = (buf.len() * 4) as u32;
            // the call answers the error itself (NO_ERROR, 0, on success)
            error = GetTcpTable(buf.as_mut_ptr().cast(), &mut size, FALSE);
            if error != 0 {
                continue;
            }
            let n = buf[0] as usize;
            let rows = buf.as_ptr().add(1).cast::<MIB_TCPROW_LH>();
            return Ok((0..n)
                .map(|i| &*rows.add(i))
                .filter(|r| r.Anonymous.dwState == MIB_TCP_STATE_LISTEN as u32)
                .map(|r| u16::from_be(r.dwLocalPort as u16))
                .collect());
        }
    }
    Err(std::io::Error::from_raw_os_error(error as i32))
}

/// The IPv4 UDP ports something is bound to, from Windows' own table.
pub fn udp_ports() -> Vec<u16> {
    for _ in 0..5 {
        let mut size = 0u32;
        // SAFETY: as listening_ports: a size query, then a u32-aligned buffer with room to grow; a row count and rows.
        unsafe {
            GetUdpTable(ptr::null_mut(), &mut size, FALSE);
            let mut buf = vec![0u32; (size as usize + 1024) / 4];
            let mut size = (buf.len() * 4) as u32;
            if GetUdpTable(buf.as_mut_ptr().cast(), &mut size, FALSE) != 0 {
                continue;
            }
            let n = buf[0] as usize;
            let rows = buf.as_ptr().add(1).cast::<MIB_UDPROW>();
            return (0..n)
                .map(|i| u16::from_be((*rows.add(i)).dwLocalPort as u16))
                .collect();
        }
    }
    Vec::new()
}

/// The named pipes that exist now, lower case.
pub fn pipes() -> Vec<String> {
    fs::read_dir(r"\\.\pipe\")
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().to_lowercase())
                .collect()
        })
        .unwrap_or_default()
}

/// This process loads only Windows' own copy of a DLL that Windows also has ("Prefer System32 images", which every
/// program it starts inherits).  The 2010-11 game would then load Windows' winmm.dll instead of the kit's hook beside
/// it and run without the guard: seen 2026-10-10 for every program started from a WSL session (wslhost.exe has it
/// on), so the run refuses to start the game then.
pub fn prefers_system32() -> bool {
    let mut policy = PROCESS_MITIGATION_IMAGE_LOAD_POLICY::default();
    // SAFETY: the structure and its size go together; the pseudo-handle needs no closing.
    let ok = unsafe {
        GetProcessMitigationPolicy(
            GetCurrentProcess(),
            ProcessImageLoadPolicy,
            (&raw mut policy).cast(),
            size_of::<PROCESS_MITIGATION_IMAGE_LOAD_POLICY>(),
        )
    };
    // SAFETY: the union is plain flags.
    ok != 0 && unsafe { policy.Anonymous.Flags } & 0b100 != 0 // PreferSystem32Images
}
