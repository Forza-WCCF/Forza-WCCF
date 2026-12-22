//! The WCCF 2005-06 online server folder, its config edits and the first-boot EEPROM (`wccf0506-link --game`).
//!
//! `DIR\online\server\` is remade from `DIR\wccf\` at each host start: hard links for programs and data (an edit in
//! `DIR\wccf\` carries over), real copies of the `.conf` files, edited copies of `wccfd.conf` and `control.conf`, and
//! its own `VarDir` (`DIR/online/server/`, forward slashes, trailing slash) with its `log\`, `store\` and `patch\`
//! folders for the online season. Nothing in `DIR\wccf\` is written: a hard link is removed (unlinked), never
//! truncated or opened for writing. The online season is its own: `control.dat` and everything under `store\` and
//! `log\` are never copied from `DIR\wccf\`, so online files already there stay untouched at every host start.
//!
//! The config edits keep every byte outside the changed lines (the Japanese comments stay in their original bytes,
//! CRLF or LF as the file has them): `Hostname 127.0.0.1` and `127.0.0.11`..`127.0.0.18` once each (appended when
//! missing), `Projector 0`, `Satellite N`, and `VarDir`, `PatchWorkingDir` and `PatchExecDir` into the online folder.
//!
//! The first-boot EEPROM `DIR\data\wccf420e.zip.eeprom` (128 bytes) is the game's default settings record; Flycast
//! writes the satellite's node into it on first boot. It is written only when missing and never overwritten.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// The game's EEPROM file under `DIR\data\`.
pub const EEPROM_FILE: &str = "wccf420e.zip.eeprom";
/// The port `control.exe` listens on once the server is up.
pub const CONTROL_PORT: u16 = 59101;

/// The default settings record for `DIR\data\wccf420e.zip.eeprom`: the BIOS area is left zero for Flycast to fill,
/// and the game's settings record (offsets 44 and 64, 20 bytes each) with header {CRC, size, padded size} at 36 and 40.
pub fn eeprom_bytes() -> [u8; 128] {
    let header = [0x11u8, 0x3d, 0x14, 0x14];
    let record = [
        0x13u8, 0x14, 0x20, 0, b'W', b'C', b'C', b'F', 10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ];
    let mut eeprom = [0u8; 128];
    eeprom[36..40].copy_from_slice(&header);
    eeprom[40..44].copy_from_slice(&header);
    eeprom[44..64].copy_from_slice(&record);
    eeprom[64..84].copy_from_slice(&record);
    eeprom
}

/// Writes `DIR\data\wccf420e.zip.eeprom` when it is missing; an existing file is left untouched. Returns whether it
/// created the file.
pub fn ensure_eeprom(game: &Path) -> io::Result<bool> {
    let data = game.join("data");
    let path = data.join(EEPROM_FILE);
    if path.exists() {
        return Ok(false);
    }
    fs::create_dir_all(&data)?;
    match OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(mut file) => {
            file.write_all(&eeprom_bytes())?;
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e),
    }
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| char::from(b)).collect()
}

fn unlatin1(text: &str) -> Vec<u8> {
    text.chars().map(|c| c as u8).collect()
}

/// Splits `text` into `(line without its ending, ending)` pairs; endings are `\r\n`, `\n` or empty for a last line
/// without a newline.
fn lines(text: &str) -> Vec<(&str, &str)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            let mut body_end = i;
            if body_end > start && bytes[body_end - 1] == b'\r' {
                body_end -= 1;
            }
            out.push((&text[start..body_end], &text[body_end..=i]));
            start = i + 1;
        }
        i += 1;
    }
    if start < text.len() {
        out.push((&text[start..], ""));
    }
    out
}

fn newline(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

fn hostname_line(body: &str, ip: &str) -> bool {
    let Some(rest) = body.strip_prefix("Hostname") else {
        return false;
    };
    let after = rest.trim_start_matches([' ', '\t']);
    if after.len() == rest.len() {
        return false;
    }
    let Some(rest) = after.strip_prefix(ip) else {
        return false;
    };
    let rest = rest.trim_start_matches([' ', '\t']);
    rest.is_empty() || rest.starts_with('#')
}

fn has_hostname(text: &str, ip: &str) -> bool {
    lines(text).iter().any(|(body, _)| hostname_line(body, ip))
}

fn append_hostname(text: &mut String, ip: &str) {
    let nl = newline(text);
    if !text.ends_with('\n') {
        text.push_str(nl);
    }
    text.push_str("Hostname\t\t\t");
    text.push_str(ip);
    text.push_str(nl);
}

/// A numeric setting line: `key` + whitespace + digits + optional whitespace and `# comment`.
fn split_number_setting<'a>(body: &'a str, key: &str) -> Option<(&'a str, &'a str, &'a str)> {
    let rest = body.strip_prefix(key)?;
    let after = rest.trim_start_matches([' ', '\t']);
    if after.len() == rest.len() {
        return None;
    }
    let digits = after.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let tail = &after[digits..];
    let tail_trimmed = tail.trim_start_matches([' ', '\t']);
    if !(tail_trimmed.is_empty() || tail_trimmed.starts_with('#')) {
        return None;
    }
    let prefix_len = body.len() - after.len();
    Some((&body[..prefix_len], &after[..digits], tail))
}

fn set_number(text: &str, key: &str, value: &str) -> Result<String, String> {
    let mut out = String::with_capacity(text.len());
    let mut found = 0u32;
    for (body, ending) in lines(text) {
        if let Some((prefix, _, suffix)) = split_number_setting(body, key) {
            found += 1;
            if found == 1 {
                out.push_str(prefix);
                out.push_str(value);
                out.push_str(suffix);
            } else {
                out.push_str(body);
            }
        } else {
            out.push_str(body);
        }
        out.push_str(ending);
    }
    if found != 1 {
        return Err(format!("config: expected one {key} line, found {found}"));
    }
    Ok(out)
}

/// A path setting line: `key` + whitespace + the value up to a ` # comment` or the line end.
fn split_path_setting<'a>(body: &'a str, key: &str) -> Option<(&'a str, &'a str, &'a str)> {
    let rest = body.strip_prefix(key)?;
    let after = rest.trim_start_matches([' ', '\t']);
    if after.len() == rest.len() || after.is_empty() {
        return None;
    }
    let prefix_len = body.len() - after.len();
    let bytes = after.as_bytes();
    let mut end = after.len();
    for i in 0..bytes.len() {
        if bytes[i] == b'#' && i > 0 && matches!(bytes[i - 1], b' ' | b'\t') {
            end = i;
            break;
        }
    }
    let before = &after[..end];
    let value = before.trim_end_matches([' ', '\t']);
    if value.is_empty() {
        return None;
    }
    Some((&body[..prefix_len], value, &after[value.len()..]))
}

fn set_path(text: &str, key: &str, value: &str) -> Result<String, String> {
    let mut out = String::with_capacity(text.len());
    let mut found = 0u32;
    for (body, ending) in lines(text) {
        if let Some((prefix, _, suffix)) = split_path_setting(body, key) {
            found += 1;
            if found == 1 {
                out.push_str(prefix);
                out.push_str(value);
                out.push_str(suffix);
            } else {
                out.push_str(body);
            }
        } else {
            out.push_str(body);
        }
        out.push_str(ending);
    }
    if found != 1 {
        return Err(format!("config: expected one {key} line, found {found}"));
    }
    Ok(out)
}

/// `wccfd.conf` for the online server folder: the tunnel hostnames (`127.0.0.1`, `127.0.0.11`..`.18`) once each, and
/// `VarDir`, `PatchWorkingDir`, `PatchExecDir` into the online folder. Every other byte stays as it was.
pub fn edit_wccfd_conf(bytes: &[u8], online_dir: &str) -> Result<Vec<u8>, String> {
    let mut text = latin1(bytes);
    if !has_hostname(&text, "127.0.0.1") {
        append_hostname(&mut text, "127.0.0.1");
    }
    for seat in 1..=crate::naomi::MAX_GUESTS {
        let ip = format!("127.0.0.{}", 10 + seat);
        if !has_hostname(&text, &ip) {
            append_hostname(&mut text, &ip);
        }
    }
    let patch_dir = format!("{online_dir}patch/");
    text = set_path(&text, "VarDir", online_dir)?;
    text = set_path(&text, "PatchWorkingDir", &patch_dir)?;
    text = set_path(&text, "PatchExecDir", &patch_dir)?;
    Ok(unlatin1(&text))
}

/// `control.conf` for `satellites` (the host's own and the guests'): `Projector 0`, `Satellite N`, and `VarDir` into
/// the online folder. Every other byte stays as it was.
pub fn edit_control_conf(
    bytes: &[u8],
    online_dir: &str,
    satellites: u8,
) -> Result<Vec<u8>, String> {
    let mut text = latin1(bytes);
    text = set_number(&text, "Projector", "0")?;
    text = set_number(&text, "Satellite", &satellites.to_string())?;
    text = set_path(&text, "VarDir", online_dir)?;
    Ok(unlatin1(&text))
}

/// The online server folder as the configs name it: absolute, forward slashes, trailing slash.
pub fn online_dir_text(server: &Path) -> io::Result<String> {
    let mut text = std::path::absolute(server)?
        .to_string_lossy()
        .replace('\\', "/");
    while text.len() > 1 && text.ends_with('/') {
        text.pop();
    }
    if !text.ends_with('/') {
        text.push('/');
    }
    Ok(text)
}

/// The first server file `DIR\wccf\` lacks, in the order the server needs them; None when all are there.
pub fn missing_server_file(game: &Path) -> Option<PathBuf> {
    let tree = game.join("wccf");
    for name in [
        "wccfd.exe",
        "control.exe",
        "match.exe",
        "wccfd.conf",
        "control.conf",
    ] {
        let path = tree.join(name);
        if !path.is_file() {
            return Some(path);
        }
    }
    None
}

/// What [`prepare_server`] failed on.
#[derive(Debug)]
pub enum PrepareError {
    Missing(PathBuf),
    Config(String),
    Io(String),
}

impl std::fmt::Display for PrepareError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PrepareError::Missing(path) => write!(f, "{}: missing", path.display()),
            PrepareError::Config(e) => f.write_str(e),
            PrepareError::Io(e) => f.write_str(e),
        }
    }
}

fn io_error(path: &Path, e: io::Error) -> PrepareError {
    if e.kind() == io::ErrorKind::NotFound {
        PrepareError::Missing(path.to_path_buf())
    } else {
        PrepareError::Io(format!("{}: {e}", path.display()))
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    same_file::is_same_file(a, b).unwrap_or(false)
}

/// The number of hard links the file at `path` has (1 when it cannot be read).
#[cfg(windows)]
fn link_count(path: &Path) -> u64 {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandle, OPEN_EXISTING,
    };
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: wide ends in a 0; the handle is checked and closed below; the info struct is zeroed and filled.
    unsafe {
        let handle = CreateFileW(
            wide.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        );
        if handle == INVALID_HANDLE_VALUE {
            return 1;
        }
        let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
        let ok = GetFileInformationByHandle(handle, &mut info);
        CloseHandle(handle);
        if ok == 0 {
            1
        } else {
            u64::from(info.nNumberOfLinks)
        }
    }
}

#[cfg(not(windows))]
fn link_count(path: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(path).map(|m| m.nlink()).unwrap_or(1)
}

/// Whether the file at `path` is a hard link to another name (it must be unlinked, never opened for writing).
pub fn has_other_links(path: &Path) -> bool {
    link_count(path) > 1
}

/// Writes a real copy at `dst`, never writing through a link: an existing hard link or symlink is removed first; a
/// plain copy already holding `content` stays as it is.
fn write_copy(src: &Path, dst: &Path, content: &[u8]) -> Result<(), PrepareError> {
    if let Ok(meta) = fs::symlink_metadata(dst) {
        if meta.is_dir() {
            return Err(PrepareError::Io(format!(
                "{}: a folder is in the way",
                dst.display()
            )));
        }
        let linked = meta.file_type().is_symlink() || same_file(src, dst) || link_count(dst) > 1;
        if linked {
            fs::remove_file(dst).map_err(|e| io_error(dst, e))?;
        } else if fs::read(dst).is_ok_and(|old| old == content) {
            return Ok(());
        }
    }
    fs::write(dst, content).map_err(|e| io_error(dst, e))
}

/// Hard-links `src` at `dst`, or copies it when a link fails. An existing link to `src` stays; any other file at
/// `dst` is removed (unlinked) before a new link is made.
fn link_or_copy(src: &Path, dst: &Path) -> Result<(), PrepareError> {
    if let Ok(meta) = fs::symlink_metadata(dst) {
        if meta.is_dir() {
            return Err(PrepareError::Io(format!(
                "{}: a folder is in the way",
                dst.display()
            )));
        }
        if !meta.file_type().is_symlink() && same_file(src, dst) {
            return Ok(());
        }
        fs::remove_file(dst).map_err(|e| io_error(dst, e))?;
    }
    match fs::hard_link(src, dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            let data = fs::read(src).map_err(|e| io_error(src, e))?;
            if let Ok(meta) = fs::symlink_metadata(dst) {
                if meta.is_dir() {
                    return Err(PrepareError::Io(format!(
                        "{}: a folder is in the way",
                        dst.display()
                    )));
                }
                fs::remove_file(dst).map_err(|e| io_error(dst, e))?;
            }
            fs::write(dst, &data).map_err(|e| io_error(dst, e))
        }
    }
}

/// Paths that get a real copy rather than a hard link: the configs.
fn is_copied(rel: &Path) -> bool {
    rel.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .ends_with(".conf")
}

/// The online season's own files, never copied from `DIR\wccf\` over the online ones: `control.dat` and everything
/// under `store\` and `log\`.
fn is_online_season(rel: &Path) -> bool {
    let name = rel
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if name == "control.dat" {
        return true;
    }
    matches!(
        rel.components()
            .next()
            .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
            .as_deref(),
        Some("store" | "log")
    )
}

fn mirror_file(
    src: &Path,
    dst: &Path,
    rel: &Path,
    online_dir: &str,
    satellites: u8,
) -> Result<(), PrepareError> {
    if is_online_season(rel) {
        return Ok(());
    }
    if !is_copied(rel) {
        return link_or_copy(src, dst);
    }
    let raw = fs::read(src).map_err(|e| io_error(src, e))?;
    let name = rel
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let content = match name.as_str() {
        "wccfd.conf" => edit_wccfd_conf(&raw, online_dir).map_err(PrepareError::Config)?,
        "control.conf" => {
            edit_control_conf(&raw, online_dir, satellites).map_err(PrepareError::Config)?
        }
        _ => raw,
    };
    write_copy(src, dst, &content)
}

fn mirror_dir(
    root: &Path,
    dir: &Path,
    target_root: &Path,
    online_dir: &str,
    satellites: u8,
) -> Result<(), PrepareError> {
    let entries = fs::read_dir(dir).map_err(|e| io_error(dir, e))?;
    for entry in entries {
        let entry = entry.map_err(|e| io_error(dir, e))?;
        let path = entry.path();
        let rel = path
            .strip_prefix(root)
            .map_err(|e| PrepareError::Io(format!("{}: {e}", path.display())))?;
        let dst = target_root.join(rel);
        let kind = entry.file_type().map_err(|e| io_error(&path, e))?;
        if kind.is_dir() {
            fs::create_dir_all(&dst).map_err(|e| io_error(&dst, e))?;
            mirror_dir(root, &path, target_root, online_dir, satellites)?;
        } else if kind.is_file() {
            mirror_file(&path, &dst, rel, online_dir, satellites)?;
        }
    }
    Ok(())
}

/// Makes `DIR\online\server\` from `DIR\wccf\` (see the module comment) and returns that folder's path.
/// `satellites` (2-9) goes into `control.conf`'s `Satellite` line.
pub fn prepare_server(game: &Path, satellites: u8) -> Result<PathBuf, PrepareError> {
    if let Some(path) = missing_server_file(game) {
        return Err(PrepareError::Missing(path));
    }
    let source = game.join("wccf");
    let server = game.join("online").join("server");
    for sub in ["log", "store", "patch"] {
        let dir = server.join(sub);
        fs::create_dir_all(&dir).map_err(|e| io_error(&dir, e))?;
    }
    let online_dir = online_dir_text(&server).map_err(|e| io_error(&server, e))?;
    mirror_dir(&source, &source, &server, &online_dir, satellites)?;
    Ok(server)
}

/// A running WCCF 2005-06 server program, when one is already up (`wccfd.exe`, `control.exe`, `match.exe`).
#[cfg(windows)]
pub fn running_server_process() -> Option<String> {
    let mut found = Vec::new();
    for proc in forza::procs::snapshot() {
        let name = proc.name.to_ascii_lowercase();
        if matches!(name.as_str(), "wccfd.exe" | "control.exe" | "match.exe") {
            found.push(format!("{} (pid {})", proc.name, proc.pid));
        }
    }
    (!found.is_empty()).then(|| found.join(", "))
}

#[cfg(not(windows))]
pub fn running_server_process() -> Option<String> {
    None
}

/// Whether something listens on IPv4 TCP `port`, from Windows' own listening table.
#[cfg(windows)]
pub fn port_listening(port: u16) -> bool {
    forza::procs::listening_ports().contains(&port)
}

#[cfg(not(windows))]
pub fn port_listening(_port: u16) -> bool {
    false
}

/// Whether `control.exe` listens on its port yet.
pub fn control_listening() -> bool {
    port_listening(CONTROL_PORT)
}

#[cfg(windows)]
mod win_job {
    use std::io;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command};
    use std::time::{Duration, Instant};
    use std::{mem, ptr};

    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
        QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};

    #[link(name = "ntdll")]
    unsafe extern "system" {
        /// Resumes every thread of the process (its one suspended thread, just put in the job).
        fn NtResumeProcess(process: HANDLE) -> i32;
    }

    /// One kill-on-close job holds the server programs we start, grandchildren included. Closing the handle - our
    /// drop, our crash or our being killed - ends every process in it; `stop` does the ordered end.
    pub struct Job {
        handle: OwnedHandle,
    }

    impl Job {
        pub fn new() -> io::Result<Self> {
            // SAFETY: null attributes and name are allowed; the returned handle is checked and owned.
            let raw = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
            if raw.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: the handle just returned to this process, owned by nobody else.
            let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
            // SAFETY: zeroed limits with the kill-on-close flag is the struct the class asks for.
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { mem::zeroed() };
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // SAFETY: the handle is ours and the struct is live for the call.
            let ok = unsafe {
                SetInformationJobObject(
                    handle.as_raw_handle(),
                    JobObjectExtendedLimitInformation,
                    (&raw const limits).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { handle })
        }

        /// Starts `cmd` in the job with no window. The child is created suspended and resumed once it is in the job, so
        /// it cannot start a grandchild outside it. Sets `CREATE_NO_WINDOW`.
        pub fn spawn(&self, cmd: &mut Command) -> io::Result<Child> {
            let mut child = cmd
                .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
                .spawn()?;
            let raw = child.as_raw_handle();
            // SAFETY: `raw` is the live process handle that `child` owns; the job handle is ours.
            let ok = unsafe {
                AssignProcessToJobObject(self.handle.as_raw_handle(), raw) != 0
                    && NtResumeProcess(raw) >= 0
            };
            if ok {
                Ok(child)
            } else {
                let err = io::Error::last_os_error();
                let _ = child.kill();
                Err(err)
            }
        }

        /// Processes in the job now (grandchildren included).
        pub fn active(&self) -> usize {
            // SAFETY: the buffer is the struct the class fills.
            let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { mem::zeroed() };
            // SAFETY: the handle is ours and the buffer is the struct the class asks for.
            let ok = unsafe {
                QueryInformationJobObject(
                    self.handle.as_raw_handle(),
                    JobObjectBasicAccountingInformation,
                    (&raw mut info).cast(),
                    size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                    ptr::null_mut(),
                )
            };
            if ok == 0 {
                0
            } else {
                info.ActiveProcesses as usize
            }
        }

        /// Ends every process in the job and waits for the job to empty.
        pub fn stop(&self) {
            // SAFETY: the job handle is ours.
            unsafe { TerminateJobObject(self.handle.as_raw_handle(), 1) };
            let end = Instant::now() + Duration::from_secs(5);
            while self.active() > 0 && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            self.stop();
        }
    }
}

#[cfg(windows)]
pub use win_job::Job;

/// Non-Windows stub: the WCCF 2005-06 server is a Windows program, so starting it fails at once.
#[cfg(not(windows))]
pub struct Job;

#[cfg(not(windows))]
impl Job {
    pub fn new() -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "the WCCF 2005-06 server runs on Windows only",
        ))
    }

    pub fn spawn(&self, _cmd: &mut std::process::Command) -> io::Result<std::process::Child> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "the WCCF 2005-06 server runs on Windows only",
        ))
    }

    pub fn active(&self) -> usize {
        0
    }

    pub fn stop(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    // Shift-JIS bytes of a Japanese comment (not UTF-8: the edits must keep them byte for byte).
    const SJIS: &[u8] = &[0x83, 0x65, 0x83, 0x58, 0x83, 0x67];

    fn wccfd_sample(nl: &str) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"#### ");
        out.extend_from_slice(SJIS);
        out.extend_from_slice(b" ####");
        out.extend_from_slice(nl.as_bytes());
        for line in [
            "VarDir\t\t\t\tE:/wccf/",
            "Hostname\t\t\t192.168.26.11",
            "Port\t\t\t\t59200",
            "PatchWorkingDir\t\t\tE:/wccf/patch/",
            "PatchExecDir\t\t\tD:/wccf/",
        ] {
            out.extend_from_slice(line.as_bytes());
            out.extend_from_slice(nl.as_bytes());
        }
        out
    }

    fn control_sample(nl: &str) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"#### ");
        out.extend_from_slice(SJIS);
        out.extend_from_slice(b" ####");
        out.extend_from_slice(nl.as_bytes());
        for line in [
            "Satellite\t\t\t1",
            "Projector\t\t\t2",
            "MatchPrss\t\t\t9",
            "VarDir\t\t\t\tE:/wccf/",
        ] {
            out.extend_from_slice(line.as_bytes());
            out.extend_from_slice(nl.as_bytes());
        }
        out
    }

    fn count(text: &[u8], needle: &[u8]) -> usize {
        let mut n = 0;
        let mut at = 0;
        while at + needle.len() <= text.len() {
            if &text[at..at + needle.len()] == needle {
                n += 1;
                at += needle.len();
            } else {
                at += 1;
            }
        }
        n
    }

    #[test]
    fn wccfd_conf_edits_keep_every_other_byte_crlf_and_lf() {
        let online = "E:/games/My WCCF/online/server/";
        for nl in ["\r\n", "\n"] {
            let src = wccfd_sample(nl);
            let out = edit_wccfd_conf(&src, online).unwrap();
            assert_eq!(count(&out, SJIS), 1, "Shift-JIS bytes survive");
            // The header's Shift-JIS bytes and every untouched line stay in place; the three paths are new.
            let mut head = Vec::new();
            head.extend_from_slice(b"#### ");
            head.extend_from_slice(SJIS);
            head.extend_from_slice(
                format!(
                    " ####{nl}VarDir\t\t\t\t{online}{nl}Hostname\t\t\t192.168.26.11{nl}Port\t\t\t\t59200{nl}PatchWorkingDir\t\t\t{online}patch/{nl}PatchExecDir\t\t\t{online}patch/{nl}"
                )
                .as_bytes(),
            );
            let appended_start = head.len();
            assert_eq!(&out[..appended_start], &head[..]);
            let tail = String::from_utf8(out[appended_start..].to_vec()).unwrap();
            let mut expected_tail = String::new();
            for ip in [
                "127.0.0.1",
                "127.0.0.11",
                "127.0.0.12",
                "127.0.0.13",
                "127.0.0.14",
                "127.0.0.15",
                "127.0.0.16",
                "127.0.0.17",
                "127.0.0.18",
            ] {
                expected_tail.push_str(&format!("Hostname\t\t\t{ip}{nl}"));
            }
            assert_eq!(tail, expected_tail);
            if nl == "\n" {
                assert!(!out.contains(&b'\r'), "LF input stays LF");
            }
            assert_eq!(edit_wccfd_conf(&out, online).unwrap(), out, "idempotent");
        }
        // Partial tunnel hostnames are not duplicated.
        let partial = "VarDir\tE:/wccf/\nHostname\t192.168.1.1\nHostname\t\t\t127.0.0.12\nPatchWorkingDir\tE:/x/\nPatchExecDir\tD:/y/\n";
        let out = edit_wccfd_conf(partial.as_bytes(), "C:/g/online/server/").unwrap();
        assert_eq!(count(&out, b"Hostname\t\t\t127.0.0.12\n"), 1);
        assert_eq!(count(&out, b"Hostname\t\t\t127.0.0.1\n"), 1);
        assert_eq!(count(&out, b"Hostname\t192.168.1.1\n"), 1);
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.contains("Hostname\t192.168.1.1\nHostname\t\t\t127.0.0.12\n"),
            "existing hostname line stays in place: {text:?}"
        );
    }

    #[test]
    fn control_conf_edits_only_the_three_lines_and_keeps_comments() {
        let online = "E:/games/My WCCF/online/server/";
        for nl in ["\r\n", "\n"] {
            let src = control_sample(nl);
            let out = edit_control_conf(&src, online, 2).unwrap();
            assert_eq!(count(&out, SJIS), 1);
            assert_eq!(count(&out, format!("Satellite\t\t\t2{nl}").as_bytes()), 1);
            assert_eq!(count(&out, format!("Projector\t\t\t0{nl}").as_bytes()), 1);
            assert_eq!(count(&out, format!("MatchPrss\t\t\t9{nl}").as_bytes()), 1);
            assert_eq!(
                count(&out, format!("VarDir\t\t\t\t{online}{nl}").as_bytes()),
                1
            );
            if nl == "\n" {
                assert!(!out.contains(&b'\r'));
            }
            assert_eq!(edit_control_conf(&out, online, 2).unwrap(), out);
            assert_eq!(edit_control_conf(&out, online, 9).unwrap().len(), out.len());
        }
        let commented = "Satellite 1 # commento\r\nProjector 2\r\nVarDir E:/wccf/\r\n";
        let out = edit_control_conf(commented.as_bytes(), "C:/g/online/server/", 3).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "Satellite 3 # commento\r\nProjector 0\r\nVarDir C:/g/online/server/\r\n"
        );
    }

    #[test]
    fn malformed_config_keys_are_refused() {
        let base = "Satellite\t1\r\nProjector\t2\r\nVarDir\tE:/wccf/\r\n";
        assert!(
            edit_control_conf(base.replace("Satellite\t1\r\n", "").as_bytes(), "C:/x/", 2).is_err()
        );
        assert!(
            edit_control_conf(format!("Satellite\t1\r\n{base}").as_bytes(), "C:/x/", 2).is_err()
        );
        assert!(
            edit_control_conf(base.replace("Projector", "Other").as_bytes(), "C:/x/", 2).is_err()
        );
        let wccfd = "VarDir\tE:/wccf/\r\nPatchWorkingDir\tE:/x/\r\n";
        assert!(edit_wccfd_conf(wccfd.as_bytes(), "C:/x/").is_err());
    }

    #[test]
    fn prepare_server_keeps_the_online_season_across_starts() {
        let dir = temp("season");
        let source = dir.join("wccf");
        let server = dir.join("online").join("server");
        fs::create_dir_all(source.join("store")).unwrap();
        fs::create_dir_all(source.join("log")).unwrap();
        fs::create_dir_all(server.join("store")).unwrap();
        fs::create_dir_all(server.join("log")).unwrap();
        for (name, bytes) in [
            ("wccfd.exe", b"MZ".as_slice()),
            ("control.exe", b"MZ"),
            ("match.exe", b"MZ"),
            ("wccfd.conf", &wccfd_sample("\r\n")[..]),
            ("control.conf", &control_sample("\r\n")[..]),
        ] {
            fs::write(source.join(name), bytes).unwrap();
        }
        fs::write(source.join("control.dat"), b"source season").unwrap();
        fs::write(source.join("store").join("season.dat"), b"source store").unwrap();
        fs::write(source.join("log").join("wccfd.log"), b"source log").unwrap();
        fs::write(server.join("control.dat"), b"online season").unwrap();
        fs::write(server.join("store").join("season.dat"), b"online store").unwrap();
        fs::write(server.join("log").join("wccfd.log"), b"online log").unwrap();
        for _ in 0..2 {
            prepare_server(&dir, 2).unwrap();
            assert_eq!(
                fs::read(server.join("control.dat")).unwrap(),
                b"online season"
            );
            assert_eq!(
                fs::read(server.join("store").join("season.dat")).unwrap(),
                b"online store"
            );
            assert_eq!(
                fs::read(server.join("log").join("wccfd.log")).unwrap(),
                b"online log"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn online_dir_text_is_absolute_forward_slashes_with_trailing_slash() {
        let dir = temp("dirtext");
        let text = online_dir_text(&dir.join("online").join("server")).unwrap();
        assert!(text.ends_with("/online/server/"), "{text}");
        assert!(!text.contains('\\'));
        let _ = fs::remove_dir_all(&dir);
    }

    // The algorithm of NAOMI flash ROM's `eeprom_crc` (as in the Hub's LauncherTests).
    fn eeprom_crc(data: &[u8], start: usize, size: usize) -> u16 {
        let mut n: u32 = 0xdebd_eb00;
        for i in 0..=size {
            if i < size {
                n = (n & 0xffff_ff00) + u32::from(data[start + i]);
            }
            for _ in 0..8 {
                n = if n & 0x8000_0000 != 0 {
                    (n << 1).wrapping_add(0x1021_0000)
                } else {
                    n << 1
                };
            }
        }
        (n >> 16) as u16
    }

    #[test]
    fn eeprom_bytes_match_the_default_record() {
        let mut expected = [0u8; 128];
        let header = [0x11u8, 0x3d, 0x14, 0x14];
        let record = [
            0x13u8, 0x14, 0x20, 0, b'W', b'C', b'C', b'F', 10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        expected[36..40].copy_from_slice(&header);
        expected[40..44].copy_from_slice(&header);
        expected[44..64].copy_from_slice(&record);
        expected[64..84].copy_from_slice(&record);
        let got = eeprom_bytes();
        assert_eq!(got, expected);
        let crc = eeprom_crc(&got, 44, usize::from(got[39]));
        assert_eq!(crc, 0x3d11);
        for at in [36, 40] {
            assert_eq!(u16::from_le_bytes([got[at], got[at + 1]]), crc);
            assert_eq!(got[at + 2], 20);
            assert_eq!(got[at + 3], 20);
        }
        assert_eq!(got[44..64], got[64..84]);
    }

    #[test]
    fn ensure_eeprom_creates_once_and_never_overwrites() {
        let dir = temp("eeprom");
        assert!(ensure_eeprom(&dir).unwrap());
        let path = dir.join("data").join(EEPROM_FILE);
        assert_eq!(fs::read(&path).unwrap(), eeprom_bytes().to_vec());
        fs::write(&path, [1u8]).unwrap();
        assert!(!ensure_eeprom(&dir).unwrap());
        assert_eq!(fs::read(&path).unwrap(), vec![1u8]);
        let _ = fs::remove_dir_all(&dir);
    }

    fn temp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("vslink_naomi_host_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }
}
