//! The 2005-06 server's own windows: `hide_server_windows` hides the two main dialogs (`WCCF CONTROL` and `WCCFD`)
//! and leaves a real message box of the same program visible, also when the box opens after the main window is
//! hidden.
//!
//! A helper process (this test binary copied as `control.exe` and `wccfd.exe`) opens real `#32770` dialogs and
//! message boxes; the test asks for each over its stdin.
#![cfg(windows)]

use forza::procs;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use vslink::naomi_host;

const HELPER_ENV: &str = "WCCF_WINDOW_HELPER";

/// The `#32770` windows of a process with `title`.
fn windows_titled(pid: u32, title: &str) -> Vec<procs::Window> {
    procs::windows(pid)
        .into_iter()
        .filter(|w| w.class == "#32770" && w.title == title)
        .collect()
}

fn visible_titled(pid: u32, title: &str) -> usize {
    windows_titled(pid, title)
        .iter()
        .filter(|w| w.visible)
        .count()
}

fn wait_for(what: &str, secs: u64, check: impl Fn() -> bool) {
    let start = Instant::now();
    loop {
        if check() {
            return;
        }
        if start.elapsed() > Duration::from_secs(secs) {
            panic!("not within {secs} s: {what}");
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// A helper process, killed when the test ends (also on panic).
struct Helper {
    child: Child,
    pid: u32,
    title: &'static str,
}

impl Helper {
    fn spawn(exe: &Path, mode: &str, title: &'static str) -> Self {
        let child = Command::new(exe)
            .args(["windows_helper", "--exact", "--test-threads=1"])
            .env(HELPER_ENV, mode)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap_or_else(|e| panic!("{}: {e}", exe.display()));
        Self {
            pid: child.id(),
            child,
            title,
        }
    }

    fn send(&mut self, command: &str) {
        let stdin = self.child.stdin.as_mut().expect("helper stdin");
        writeln!(stdin, "{command}").expect("helper command");
        stdin.flush().expect("helper command");
    }

    fn titled(&self) -> Vec<procs::Window> {
        windows_titled(self.pid, self.title)
    }

    fn visible(&self) -> usize {
        visible_titled(self.pid, self.title)
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A temporary folder removed when the test ends.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let base = std::env::var_os("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let dir = base.join(format!(
            "vslink-naomi-windows-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn server_main_windows_are_hidden_and_message_boxes_stay_visible() {
    let dir = TempDir::new("hide");
    let me = std::env::current_exe().expect("current exe");
    fs::copy(&me, dir.0.join("control.exe")).unwrap();
    fs::copy(&me, dir.0.join("wccfd.exe")).unwrap();

    let mut control = Helper::spawn(&dir.0.join("control.exe"), "control", "WCCF CONTROL");
    let mut wccfd = Helper::spawn(&dir.0.join("wccfd.exe"), "wccfd", "WCCFD");
    wait_for("control.exe main dialog visible", 15, || {
        control.visible() == 1
    });
    wait_for("wccfd.exe main dialog visible", 15, || wccfd.visible() == 1);

    // The host calls this until control.exe listens; the main dialogs must go.
    naomi_host::hide_server_windows();
    wait_for("the WCCF CONTROL main window hidden", 5, || {
        control.visible() == 0
    });
    wait_for("the WCCFD main window hidden", 5, || wccfd.visible() == 0);
    assert_eq!(control.titled().len(), 1, "the main dialog was destroyed");
    assert_eq!(wccfd.titled().len(), 1, "the main dialog was destroyed");

    // A message box without an owner (a static text and an OK button) opened while the main window is hidden.
    control.send("msgbox");
    wait_for("the unowned message box visible", 5, || {
        control.visible() == 1
    });
    assert_eq!(control.titled().len(), 2, "box and main dialog");
    // A message box owned by the hidden main window, with the same title as the main window.
    wccfd.send("msgbox-owner");
    wait_for("the owned message box visible", 5, || wccfd.visible() == 1);
    assert_eq!(wccfd.titled().len(), 2, "box and main dialog");

    // A main window that appears late, while a message box is up: the watch loop's next calls hide it.
    wccfd.send("late-main");
    wait_for("the late WCCFD main dialog visible", 5, || {
        wccfd.visible() == 2
    });
    assert_eq!(wccfd.titled().len(), 3, "box, main dialog and late dialog");

    naomi_host::hide_server_windows();
    wait_for("the late WCCFD main window hidden", 5, || {
        let windows = wccfd.titled();
        windows.len() == 3 && windows.iter().filter(|w| w.visible).count() == 1
    });
    // Repeated calls (the watch loop) keep the message boxes and the hidden main windows as they are.
    for _ in 0..3 {
        naomi_host::hide_server_windows();
        thread::sleep(Duration::from_millis(150));
    }
    assert_eq!(control.visible(), 1, "the unowned message box was hidden");
    assert_eq!(control.titled().len() - control.visible(), 1);
    assert_eq!(wccfd.visible(), 1, "the owned message box was hidden");
    assert_eq!(wccfd.titled().len() - wccfd.visible(), 2);
}

/// Helper entry point, selected by libtest's `windows_helper` filter when this binary is copied and spawned.
#[test]
fn windows_helper() {
    let Ok(mode) = std::env::var(HELPER_ENV) else {
        return;
    };
    let title = match mode.as_str() {
        "control" => "WCCF CONTROL",
        "wccfd" => "WCCFD",
        other => panic!("unknown helper mode {other}"),
    };
    spawn_dialog(title);
    let start = Instant::now();
    while MAIN_HWND.load(Ordering::Relaxed) == 0 {
        if start.elapsed() > Duration::from_secs(10) {
            panic!("the helper dialog {title} did not open");
        }
        thread::sleep(Duration::from_millis(20));
    }
    for line in BufReader::new(std::io::stdin()).lines() {
        let Ok(line) = line else { break };
        match line.trim() {
            "msgbox" if mode == "control" => message_box(0, title),
            "msgbox-owner" if mode == "wccfd" => {
                message_box(MAIN_HWND.load(Ordering::Relaxed), title);
            }
            "late-main" if mode == "wccfd" => spawn_dialog(title),
            _ => {}
        }
    }
    // Keep the dialogs open until the test kills this helper.
    loop {
        thread::sleep(Duration::from_secs(60));
    }
}

use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DS_MODALFRAME, DialogBoxIndirectParamW, MB_OK, MessageBoxW, WM_INITDIALOG,
    WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};

/// The first helper dialog's handle, for a message box's owner.
static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn spawn_dialog(title: &'static str) {
    thread::spawn(move || {
        let template = dialog_template(title);
        // SAFETY: `GetModuleHandleW(NULL)` returns this process's module and needs no closing.
        let module = unsafe { GetModuleHandleW(std::ptr::null()) };
        // SAFETY: `template` holds a DLGTEMPLATE in memory, alive for the whole modal call; `dialog_proc` is this
        // process's function; the dialog has no parent window.
        unsafe {
            DialogBoxIndirectParamW(
                module,
                template.0.as_ptr().cast(),
                std::ptr::null_mut(),
                Some(dialog_proc),
                0,
            );
        }
    });
}

/// A dialog proc that adds a static text and a non-OK button, as a program's main dialog has, then lets Windows
/// show the dialog.
unsafe extern "system" fn dialog_proc(hwnd: HWND, msg: u32, _w: WPARAM, _l: LPARAM) -> isize {
    if msg == WM_INITDIALOG {
        let _ = MAIN_HWND.compare_exchange(0, hwnd as isize, Ordering::Relaxed, Ordering::Relaxed);
        let (class_label, text_label) = (wide("Static"), wide("server status"));
        let (class_button, text_button) = (wide("Button"), wide("Close"));
        // SAFETY: NUL-terminated class and text strings alive for these calls; `hwnd` is this dialog.
        unsafe {
            CreateWindowExW(
                0,
                class_label.as_ptr(),
                text_label.as_ptr(),
                WS_CHILD | WS_VISIBLE,
                8,
                8,
                120,
                16,
                hwnd,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            );
            CreateWindowExW(
                0,
                class_button.as_ptr(),
                text_button.as_ptr(),
                WS_CHILD | WS_VISIBLE,
                8,
                32,
                60,
                20,
                hwnd,
                100 as _,
                std::ptr::null_mut(),
                std::ptr::null(),
            );
        }
        return 1;
    }
    0
}

fn message_box(owner: isize, title: &'static str) {
    thread::spawn(move || {
        let text = wide("the server needs an answer");
        let caption = wide(title);
        let owner = owner as HWND;
        // SAFETY: NUL-terminated strings alive for the call; `owner` is null or a dialog of this process.
        let _ = unsafe { MessageBoxW(owner, text.as_ptr(), caption.as_ptr(), MB_OK) };
    });
}

/// A `#32770` dialog template in memory (caption only), in a 4-byte-aligned buffer.
#[repr(C, align(4))]
struct DlgBuf([u8; 512]);

fn dialog_template(title: &str) -> DlgBuf {
    let mut buf = DlgBuf([0u8; 512]);
    let style: u32 = WS_POPUP | WS_VISIBLE | WS_CAPTION | WS_SYSMENU | DS_MODALFRAME as u32;
    let words: [(usize, u16); 4] = [(10, 20), (12, 20), (14, 260), (16, 90)];
    buf.0[0..4].copy_from_slice(&style.to_le_bytes());
    for (at, value) in words {
        buf.0[at..at + 2].copy_from_slice(&value.to_le_bytes());
    }
    for (i, unit) in title.encode_utf16().chain([0u16]).enumerate() {
        let at = 22 + i * 2;
        buf.0[at..at + 2].copy_from_slice(&unit.to_le_bytes());
    }
    buf
}
