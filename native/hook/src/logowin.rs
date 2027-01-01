//! logowin.exe (2026-10-09): control_Release starts the original logowin.exe for its logo and error screens
//! (FUN_00453bd0: CreateProcessA("logowin.exe", "logowin.exe error=..." or "... warning=.. allnet=.. mainid=..
//! keychipid=..")), a white, always-on-top window over the whole screen. It only ever asks whether it still runs
//! (GetExitCodeProcess == STILL_ACTIVE, FUN_00453f70) and, to end it, posts WM_CLOSE to the window "logowin" or calls
//! TerminateProcess (FUN_00453ef0). So no program is started: the message goes to logowin_messages.txt in the current
//! folder (the game's), as the stand-in logowin.exe writes it, and the server gets a handle to its own process with
//! query rights only: "still running", as the stand-in was until the server ended, and a TerminateProcess on it fails
//! harmlessly. A windowless stand-in exe that waited on its parent was what antivirus programs flagged. Any other
//! CreateProcessA (match_Release, FPR_Emu) passes. 2017-18 (2026-10-29): its control_Release starts logowin.exe the
//! same way ("%s error=%s", "%s warning=%s ..." with "logowin.exe"), so bin\winmm.dll answers it too and the kit no
//! longer ships a stand-in logowin.exe.
//!
//! GmSync.exe (2026-12-13, #464): the 2017-18 control_Release starts the original GmSync.exe at every boot
//! (sub_48BB80 -> sub_41BEF0 -> sub_495EC0: CreateProcessA(NULL, "GmSync.exe"), with no setting checked first), a file
//! downloader with its own resolver and no wccfnet.dll, so it would run outside the guard. It is answered the same way,
//! without the message file: control only asks whether it still runs (GetExitCodeProcess, sub_496080) and talks to it
//! through the "GmSyncCom" shared memory, which then stays unanswered. A failed start is no way out: control reports
//! it as error 2060 ("GmSync createCoProcess failed!"). GMSYNC_DOWNLOAD_DISABLE in its settings does not help either:
//! control reads it into its options (sub_49EE90) but nothing tests it before that start. Control asks GmSync for a
//! download (sub_456D80 sets GmSyncCom byte 0) only when the server's sync version (GAME_CTRL +14,543, a string) is
//! set and differs from Y:/GmSync/download.list; the game-server stand-in leaves it empty, so control logs "GmSync:
//! Already Latest Version" and its 5 s minimum in state 0 (sub_455AD0) is the same as with the original running. The
//! 2010-11 programs never name GmSync.exe (no such string in them), so this changes nothing there.

/// The program a CreateProcessA starts, by its name after the last backslash (of the application name, else of the
/// command line), when it is one the hook answers itself: logowin.exe or GmSync.exe.
pub fn answered(app: Option<&[u8]>, cmd: Option<&[u8]>) -> Option<&'static str> {
    let p = app.or(cmd)?;
    let base = p.rsplit(|&b| b == b'\\').next().unwrap_or(p);
    ["logowin.exe", "GmSync.exe"].into_iter().find(|name| {
        base.get(..name.len())
            .is_some_and(|b| b.eq_ignore_ascii_case(name.as_bytes()))
            && matches!(base.get(name.len()), None | Some(b' ' | b'"'))
    })
}

#[cfg(all(
    target_arch = "x86",
    any(feature = "e1011", feature = "e1718", feature = "e1718-server")
))]
pub use hook::install;

#[cfg(all(
    target_arch = "x86",
    any(feature = "e1011", feature = "e1718", feature = "e1718-server")
))]
mod hook {
    use crate::log::{Text, log};
    use crate::patch::{Real, k32};
    use std::ffi::{CStr, c_void};
    use std::io::Write;
    use windows_sys::Win32::Foundation::{
        CloseHandle, DuplicateHandle, ERROR_FILE_NOT_FOUND, GetLastError, HANDLE, SetLastError,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE,
    };

    type CreateProcessA = unsafe extern "system" fn(
        *const u8,
        *mut u8,
        *const c_void,
        *const c_void,
        i32,
        u32,
        *const c_void,
        *const u8,
        *const c_void,
        *mut PROCESS_INFORMATION,
    ) -> i32;
    static REAL: Real<CreateProcessA> = Real::new();

    /// True if the program's CreateProcessA import now comes here.
    pub fn install() -> bool {
        k32(&REAL, c"CreateProcessA", hook_create_process_a)
    }

    fn bytes<'a>(p: *const u8) -> Option<&'a [u8]> {
        // SAFETY: the game's NUL-terminated strings
        (!p.is_null()).then(|| unsafe { CStr::from_ptr(p.cast()) }.to_bytes())
    }

    #[allow(clippy::too_many_arguments)]
    unsafe extern "system" fn hook_create_process_a(
        app: *const u8,
        cmd: *mut u8,
        pa: *const c_void,
        ta: *const c_void,
        inherit: i32,
        flags: u32,
        env: *const c_void,
        dir: *const u8,
        si: *const c_void,
        pi: *mut PROCESS_INFORMATION,
    ) -> i32 {
        let Some(name) = super::answered(bytes(app), bytes(cmd)) else {
            // logged before and after: a start that never returns leaves the first line alone (a 2017-18 client froze
            // before FPR_Emu.exe came up, with nothing to say whether Windows held or refused it)
            let (what, with) = (Text(if app.is_null() { cmd } else { app }), Text(cmd));
            log!("program start: {what} [{with}]");
            // SAFETY: the game's own call, passed on
            let ok = unsafe { REAL.get()(app, cmd, pa, ta, inherit, flags, env, dir, si, pi) };
            if ok == 0 {
                // SAFETY: reads this thread's last error, which `log!` keeps for the game
                let err = unsafe { GetLastError() };
                log!("program start: {what} FAILED, error {err}");
            } else {
                // SAFETY: Windows filled the game's PROCESS_INFORMATION
                let pid = unsafe { pi.as_ref() }.map_or(0, |p| p.dwProcessId);
                log!("program start: {what} is pid {pid}");
            }
            return ok;
        };
        let what =
            String::from_utf8_lossy(bytes(cmd).or(bytes(app)).unwrap_or_default()).into_owned();
        if name != "logowin.exe" {
            log!("{name}: not started, outside the guard ({what})");
            // SAFETY: the game's PROCESS_INFORMATION, passed on
            return unsafe { pretend_started(pi) };
        }
        let t = forza_native::local_time();
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open("logowin_messages.txt")
        {
            let _ = writeln!(
                f,
                "{:04}-{:02}-{:02} {:02}:{:02}:{:02}  started by pid {}  {what}  (not run: Forza-WCCF's hook)",
                t.wYear,
                t.wMonth,
                t.wDay,
                t.wHour,
                t.wMinute,
                t.wSecond,
                std::process::id()
            );
        }
        log!("logowin: not started ({what})");
        // SAFETY: the game's PROCESS_INFORMATION, passed on
        unsafe { pretend_started(pi) }
    }

    /// Gives the game handles to our own process with query rights only as the started program's: it "still runs"
    /// while the game does, and a TerminateProcess on it fails harmlessly. 1, or 0 and ERROR_FILE_NOT_FOUND.
    ///
    /// # Safety
    /// `pi` is null or the game's PROCESS_INFORMATION.
    unsafe fn pretend_started(pi: *mut PROCESS_INFORMATION) -> i32 {
        // SAFETY: handles to our own process with query rights only, given to the game as the started program's
        unsafe {
            let me = GetCurrentProcess();
            let (mut h, mut t): (HANDLE, HANDLE) = (std::ptr::null_mut(), std::ptr::null_mut());
            let rights = PROCESS_QUERY_LIMITED_INFORMATION;
            if pi.is_null()
                || DuplicateHandle(me, me, me, &mut h, rights | PROCESS_SYNCHRONIZE, 0, 0) == 0
                || DuplicateHandle(me, me, me, &mut t, rights, 0, 0) == 0
            {
                if !h.is_null() {
                    CloseHandle(h);
                }
                SetLastError(ERROR_FILE_NOT_FOUND);
                // the server's own "could not start it" path: nothing shows for logowin.exe, error 2060 for GmSync.exe;
                // either way the original never runs
                return 0;
            }
            pi.write(PROCESS_INFORMATION {
                hProcess: h,
                hThread: t,
                dwProcessId: 0,
                dwThreadId: 0,
            }); // the server closes hThread at once
        }
        1
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// #464: the hook answers control's start of GmSync.exe without calling the real CreateProcessA (REAL is unset
        /// here: a call through it panics in an extern "system" fn, which aborts the test).
        #[test]
        fn gmsync_never_reaches_windows() {
            let mut cmd = *b"GmSync.exe\0";
            // SAFETY: a zeroed PROCESS_INFORMATION is valid; the hook fills it
            let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
            use std::ptr::null;
            // SAFETY: control's call shape (sub_495EC0): no application name, a writable NUL-terminated command line
            let ok = unsafe {
                hook_create_process_a(
                    null(),
                    cmd.as_mut_ptr(),
                    null(),
                    null(),
                    0,
                    0,
                    null(),
                    null(),
                    null(),
                    &mut pi,
                )
            };
            assert_eq!(ok, 1);
            assert!(!pi.hProcess.is_null() && !pi.hThread.is_null());
            assert_eq!(pi.dwProcessId, 0);
            // SAFETY: the handles the hook just made
            unsafe {
                CloseHandle(pi.hProcess);
                CloseHandle(pi.hThread);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::answered;

    #[test]
    fn logowin_and_nothing_else() {
        let is_logowin =
            |app: Option<&[u8]>, cmd: Option<&[u8]>| answered(app, cmd) == Some("logowin.exe");
        assert!(is_logowin(
            Some(b"logowin.exe"),
            Some(b"logowin.exe error=SYS_NET_error_0014")
        ));
        assert!(is_logowin(None, Some(b"LOGOWIN.EXE warning=1")));
        // 2017-18 control_Release: application "logowin.exe", command line "%s warning=%s ..." (fields shortened)
        assert!(is_logowin(
            Some(b"logowin.exe"),
            Some(b"logowin.exe warning=1 allnet=0 mainid=0 keychipid=0")
        ));
        assert!(is_logowin(Some(br"C:\game\logowin.exe"), None));
        assert_eq!(answered(Some(b"match_Release.exe"), None), None);
        assert_eq!(answered(None, Some(br"FPR_Emu.exe 0 32")), None);
        assert_eq!(answered(Some(b"logowin.exe.bak"), None), None);
        assert_eq!(answered(None, None), None);
    }

    /// #464: the 2017-18 control's start of GmSync.exe (sub_495EC0: no application name, command line "GmSync.exe")
    /// never reaches Windows.
    #[test]
    fn gmsync_is_answered_too() {
        assert_eq!(answered(None, Some(b"GmSync.exe")), Some("GmSync.exe"));
        assert_eq!(
            answered(Some(br"D:\game\gmsync.exe"), Some(b"GmSync.exe -x")),
            Some("GmSync.exe")
        );
        assert_eq!(answered(None, Some(b"GmSync.exe.manifest")), None);
        assert_eq!(answered(None, Some(b"GmSyncX.exe")), None);
    }
}
