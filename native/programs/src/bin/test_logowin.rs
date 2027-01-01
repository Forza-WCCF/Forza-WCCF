//! Not shipped. test_logowin.exe <path to the 2017-18 winmm.dll>: once the hook has loaded, this program's
//! CreateProcessA of logowin.exe, made as control_Release makes it, must be answered in-process: success, no new
//! process, a handle to this process that only queries (control's TerminateProcess on it fails), and the message in
//! logowin_messages.txt in the current folder. Any other start passes on: this program started again (without arguments it
//! exits 2) runs as a real process, and the hook's log (MXHOOK_LOG_DIR is the current folder) says so; one Windows refuses
//! is logged with its error, which the caller still reads. The starts are made only once the import points into the hook; the test folder has no
//! logowin.exe, so even an unhooked call starts nothing.
#[path = "../check.rs"]
mod check;
use check::{check, done, load, owner, target};
use std::process::ExitCode;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, GetLastError, STILL_ACTIVE, SetLastError,
};
use windows_sys::Win32::System::Threading::{
    CreateProcessA, GetExitCodeProcess, GetProcessId, INFINITE, PROCESS_INFORMATION, STARTUPINFOA,
    TerminateProcess, WaitForSingleObject,
};

const MESSAGES: &str = "logowin_messages.txt";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 2 {
        return ExitCode::from(2);
    }
    let _ = std::fs::remove_file(MESSAGES);
    let h = load(&args[1]);
    if !check(!h.is_null(), "winmm.dll loads") {
        return ExitCode::from(1);
    }
    let into = owner(target(std::hint::black_box(
        CreateProcessA as *const () as usize,
    ))) == h;
    if !check(into, "the CreateProcessA import points into winmm.dll") {
        return done("logowin hook test");
    }
    let mut cmd = *b"logowin.exe error=TEST_error_0001\0";
    // SAFETY: plain structs, all zero is their empty value
    let mut si: STARTUPINFOA = unsafe { std::mem::zeroed() };
    si.cb = size_of::<STARTUPINFOA>() as u32;
    // SAFETY: as above
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: NUL-terminated strings and live structs; the import points into the hook (checked above)
    let ok = unsafe {
        CreateProcessA(
            c"logowin.exe".as_ptr().cast(),
            cmd.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            0,
            std::ptr::null(),
            std::ptr::null(),
            &si,
            &mut pi,
        )
    };
    if !check(ok != 0, "the start of logowin.exe succeeds") {
        return done("logowin hook test");
    }
    check(pi.dwProcessId == 0, "no new process (process id 0)");
    // SAFETY: the handles the hook gave; each is closed once
    unsafe {
        check(
            GetProcessId(pi.hProcess) == std::process::id(),
            "the handle is this process's own",
        );
        let mut code = 0;
        check(
            GetExitCodeProcess(pi.hProcess, &mut code) != 0 && code == STILL_ACTIVE as u32,
            "it reads as still running",
        );
        check(
            TerminateProcess(pi.hProcess, 1) == 0,
            "TerminateProcess on it fails (query rights only)",
        );
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
    }
    let text = std::fs::read_to_string(MESSAGES).unwrap_or_default();
    check(
        text.contains("logowin.exe error=TEST_error_0001"),
        "the message is in logowin_messages.txt",
    );
    // any other program starts as before (control's match_Release, the client's FPR_Emu)
    let me = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let mut app = me.clone().into_bytes();
    app.push(0);
    let mut cmd = format!("\"{me}\"\0").into_bytes();
    // SAFETY: as above
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: NUL-terminated strings and live structs
    let ok = unsafe {
        CreateProcessA(
            app.as_ptr(),
            cmd.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            0,
            std::ptr::null(),
            std::ptr::null(),
            &si,
            &mut pi,
        )
    };
    if check(
        ok != 0 && pi.dwProcessId != 0,
        "another program starts as a real process",
    ) {
        // SAFETY: the started child's handles; each is closed once
        unsafe {
            let mut code = 0;
            WaitForSingleObject(pi.hProcess, INFINITE);
            check(
                GetExitCodeProcess(pi.hProcess, &mut code) != 0 && code == 2,
                "it runs (exit code 2)",
            );
            CloseHandle(pi.hThread);
            CloseHandle(pi.hProcess);
        }
    }
    let started = pi.dwProcessId;
    // SAFETY: NUL-terminated strings and live structs; the program does not exist
    let (ok, err) = unsafe {
        SetLastError(0);
        let ok = CreateProcessA(
            c"no_such_program.exe".as_ptr().cast(),
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            0,
            std::ptr::null(),
            std::ptr::null(),
            &si,
            &mut pi,
        );
        (ok, GetLastError())
    };
    check(
        ok == 0 && err == ERROR_FILE_NOT_FOUND,
        "a refused start fails with Windows' own error",
    );
    let log =
        std::fs::read_to_string(format!("mxhook_{}.log", std::process::id())).unwrap_or_default();
    check(
        log.contains(&format!("program start: {me} [\"{me}\"]"))
            && log.contains(&format!("program start: {me} is pid {started}")),
        "the hook's log has the start and its process id",
    );
    check(
        log.contains("program start: no_such_program.exe FAILED, error 2"),
        "the hook's log has the refused start and its error",
    );
    check(
        std::fs::read_to_string(MESSAGES).unwrap_or_default() == text,
        "logowin_messages.txt has no line for it",
    );
    done("logowin hook test")
}
