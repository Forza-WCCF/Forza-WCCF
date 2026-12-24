//! Which DLLs a game program lacks: Windows ends one that imports a DLL it cannot find with exit code 0xC0000135 and
//! does not say which.  The debugger writes the names to the run's log ([`line`]); a failed start reads them back
//! ([`cause`]) and tells the player what to do.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::{env, fs};

use crate::guard::import_list;
use crate::run::Text;

const FOUND: &str = "missing DLLs: ";

/// The DLLs the game's programs, and the game's own DLLs, take from Windows (read from both editions' import tables).
const WINDOWS: [&str; 24] = [
    "advapi32.dll",
    "crypt32.dll",
    "d3d9.dll",
    "dbghelp.dll",
    "dnsapi.dll",
    "gdi32.dll",
    "gdiplus.dll",
    "imagehlp.dll",
    "iphlpapi.dll",
    "kernel32.dll",
    "msvcp60.dll",
    "msvcrt.dll",
    "ntdll.dll",
    "ole32.dll",
    "oleaut32.dll",
    "psapi.dll",
    "quartz.dll",
    "setupapi.dll",
    "shell32.dll",
    "shlwapi.dll",
    "user32.dll",
    "wininet.dll",
    "winmm.dll",
    "ws2_32.dll",
];

/// The DLLs `exe` and the DLLs beside it import that are nowhere: not beside it, not in its Microsoft.VC90.* folders
/// or Windows' own (WinSxS), not among Windows' 32-bit ones.
// shortcut: PATH is not searched, so a DLL found only there is named too; search it if a player's log shows one
pub fn names(exe: &Path) -> Vec<String> {
    let dir = exe.parent().unwrap_or(Path::new("."));
    let windows = env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    let mut places = vec![windows.join("SysWOW64")];
    places.extend(folders(dir, "microsoft.vc90."));
    places.extend(folders(&windows.join("WinSxS"), "x86_microsoft.vc90."));
    let (mut seen, mut missing) = (HashSet::new(), Vec::new());
    let mut unread = vec![exe.to_path_buf()];
    while let Some(file) = unread.pop() {
        let imports = fs::read(file).ok().and_then(|d| import_list(&d).ok());
        for (dll, _) in imports.unwrap_or_default() {
            let low = dll.to_lowercase();
            // Windows answers these names itself: no file has them
            if low.starts_with("api-ms-") || low.starts_with("ext-ms-") || !seen.insert(low) {
                continue;
            }
            let beside = dir.join(&dll);
            if beside.is_file() {
                unread.push(beside);
            } else if !places.iter().any(|p| p.join(&dll).is_file()) {
                missing.push(dll);
            }
        }
    }
    missing
}

/// The folders in `dir` whose names start with `prefix` (lower case).
fn folders(dir: &Path, prefix: &str) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().to_lowercase().starts_with(prefix))
        .map(|e| e.path())
        .collect()
}

/// What the run's log says of `exe` after such an end.
pub fn line(exe: &Path) -> String {
    match &names(exe)[..] {
        [] => "a DLL is missing (0xC0000135), but every DLL the program and the DLLs beside it import was found".into(),
        dlls => format!("{FOUND}{}", dlls.join(", ")),
    }
}

/// Why `what` did not come up, from its session's `log`, when [`line`] named DLLs there.  One cause at a time, the
/// likeliest first; the log has every name.
pub fn cause(what: &Text, log: &str) -> Option<Text> {
    let named = log.lines().rev().find_map(|l| Some(l.split_once(FOUND)?.1))?;
    let kind = |dll: &str| {
        let low = dll.to_lowercase();
        if low.starts_with("d3dx9_") {
            "launcher.run_no_directx"
        } else if WINDOWS.contains(&low.as_str()) {
            "launcher.run_no_windows_dll"
        } else {
            "launcher.run_no_game_dll"
        }
    };
    [
        "launcher.run_no_directx",
        "launcher.run_no_game_dll",
        "launcher.run_no_windows_dll",
    ]
    .into_iter()
    .find_map(|key| {
        let files: Vec<&str> = named.trim_end().split(", ").filter(|d| kind(d) == key).collect();
        (!files.is_empty()).then(|| Text::key(key).part("what", what.clone()).arg("files", files.join(", ")))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(names: &str) -> String {
        let log = format!("12:00:00   t+  0.0s process exited\n12:00:00   {FOUND}{names}\n12:00:00   counts\n");
        cause(&Text::key("launcher.run_the_game"), &log).unwrap().en()
    }

    /// Each kind of DLL gets its own advice; a Windows one never the game folder's.
    #[test]
    fn each_kind_of_dll_gets_its_advice() {
        let directx = said("cg.dll, D3DX9_40.dll");
        assert!(
            directx.contains("Missing: D3DX9_40.dll. Install Microsoft's \"DirectX"),
            "{directx}"
        );
        let game = said("quartz.dll, cg.dll, HitMaker00.dll");
        assert!(
            game.contains("Missing from the game folder: cg.dll, HitMaker00.dll."),
            "{game}"
        );
        let windows = said("QUARTZ.dll");
        assert!(windows.contains("Missing from Windows: QUARTZ.dll."), "{windows}");
        assert!(!windows.contains("game folder"), "{windows}");
    }

    #[test]
    fn a_log_without_names_gives_no_cause() {
        let log = "process exited, exit code 0xC0000135\na DLL is missing (0xC0000135), but every DLL was found\n";
        assert!(cause(&Text::key("launcher.run_the_game"), log).is_none());
    }
}
