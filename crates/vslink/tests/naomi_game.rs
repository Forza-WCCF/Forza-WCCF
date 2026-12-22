//! End-to-end checks of `wccf0506-link host --game`: the online server folder, config copies, season file, EEPROM,
//! the fake server program and the kill-on-close job.
//!
//! The fake server is this test binary copied as `wccf/wccfd.exe`: `start` listens on 59101 (the control port) and
//! spawns `child`, which listens on 59102. No test name here contains `start` or `child` beyond those two entry
//! points, so the libtest filter selects exactly one of them.
#![cfg(windows)]

use forza::procs::listening_ports;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};
use vslink::naomi_host;

const FAKE_ENV: &str = "WCCF_FAKE_SERVER";
const CHILD_ENV: &str = "WCCF_FAKE_CHILD";
const NO_CHILD_ENV: &str = "WCCF_FAKE_NO_CHILD";
const BIN: &str = env!("CARGO_BIN_EXE_wccf0506-link");

/// Holds a dedicated loopback port so the tests that use the fixed control ports (59101, 59102) run one at a time
/// across test binaries, as the tunnel tests do.
struct FixedPortLock {
    _listener: TcpListener,
}

fn lock_fixed_ports() -> FixedPortLock {
    let addr: std::net::SocketAddr = (Ipv4Addr::LOCALHOST, 59499).into();
    let start = Instant::now();
    loop {
        match TcpListener::bind(addr) {
            Ok(listener) => {
                return FixedPortLock {
                    _listener: listener,
                };
            }
            Err(_) if start.elapsed() < Duration::from_secs(90) => {
                thread::sleep(Duration::from_millis(50));
            }
            Err(e) => panic!("fixed-port test lock {addr}: {e}"),
        }
    }
}

/// Fake `wccfd.exe start` (selected by libtest's `start` filter when this binary is copied as `wccfd.exe`).
#[test]
#[allow(clippy::zombie_processes)] // the child listener is meant to live until the job ends it
fn start() {
    if std::env::var_os(FAKE_ENV).is_none() {
        return;
    }
    let _listener =
        TcpListener::bind((Ipv4Addr::UNSPECIFIED, 59101)).expect("fake server bind 59101");
    if std::env::var_os(NO_CHILD_ENV).is_none() {
        let me = std::env::current_exe().expect("current exe");
        Command::new(me)
            .arg("child")
            .env(CHILD_ENV, "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("fake server child");
    }
    loop {
        thread::sleep(Duration::from_secs(3600));
    }
}

/// Fake `control.exe`/`match.exe` child of the fake server: listens on 59102.
#[test]
fn child() {
    if std::env::var_os(CHILD_ENV).is_none() {
        return;
    }
    let _listener =
        TcpListener::bind((Ipv4Addr::UNSPECIFIED, 59102)).expect("fake child bind 59102");
    loop {
        thread::sleep(Duration::from_secs(3600));
    }
}

fn sample_wccfd_conf() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0x83, 0x65, 0x83, 0x58, 0x83, 0x67]);
    out.extend_from_slice(b" ####\r\n");
    for line in [
        "VarDir\t\t\t\tE:/wccf/",
        "Hostname\t\t\t192.168.26.11",
        "Port\t\t\t\t59200",
        "PatchWorkingDir\t\t\tE:/wccf/patch/",
        "PatchExecDir\t\t\tD:/wccf/",
    ] {
        out.extend_from_slice(line.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out
}

fn sample_control_conf() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0x83, 0x65, 0x83, 0x58, 0x83, 0x67]);
    out.extend_from_slice(b" ####\r\n");
    for line in [
        "Satellite\t\t\t1",
        "Projector\t\t\t2",
        "MatchPrss\t\t\t9",
        "VarDir\t\t\t\tE:/wccf/",
    ] {
        out.extend_from_slice(line.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out
}

fn temp_game(name: &str) -> PathBuf {
    let base = std::env::var_os("CARGO_TARGET_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!("vslink-naomi-game-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("wccf")).unwrap();
    dir
}

fn write_fake_game(dir: &Path) {
    let wccf = dir.join("wccf");
    fs::create_dir_all(wccf.join("data")).unwrap();
    let me = std::env::current_exe().unwrap();
    let fake = wccf.join("wccfd.exe");
    if fs::hard_link(&me, &fake).is_err() {
        fs::copy(&me, &fake).unwrap();
    }
    fs::write(wccf.join("control.exe"), b"control stand-in").unwrap();
    fs::write(wccf.join("match.exe"), b"match stand-in").unwrap();
    fs::write(wccf.join("wccfd.conf"), sample_wccfd_conf()).unwrap();
    fs::write(wccf.join("control.conf"), sample_control_conf()).unwrap();
    fs::write(wccf.join("common.conf"), b"Language\t1\r\nGameMode\t0\r\n").unwrap();
    fs::write(wccf.join("data").join("team.bin"), b"team data").unwrap();
}

fn listening(port: u16) -> bool {
    listening_ports().contains(&port)
}

fn eventually(what: &str, timeout: Duration, mut check: impl FnMut() -> bool) {
    let end = Instant::now() + timeout;
    loop {
        if check() {
            return;
        }
        if Instant::now() >= end {
            panic!("{what} not reached in {timeout:?}");
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// Content fingerprint of a file: length and a streaming FNV-1a 64-bit hash.
fn fingerprint(path: &Path) -> (u64, u64) {
    let mut file = fs::File::open(path).unwrap();
    let mut buf = [0u8; 64 * 1024];
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut len = 0u64;
    loop {
        let n = file.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        for &b in &buf[..n] {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        len += n as u64;
    }
    (len, hash)
}

fn tree(dir: &Path) -> BTreeMap<String, (u64, u64)> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, (u64, u64)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                walk(root, &path, out);
            } else if kind.is_file() {
                let rel = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(rel, fingerprint(&path));
            }
        }
    }
    let mut out = BTreeMap::new();
    if dir.is_dir() {
        walk(dir, dir, &mut out);
    }
    out
}

struct HostProc {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<String>,
    reader: Option<thread::JoinHandle<()>>,
}

impl HostProc {
    fn spawn(game: &Path, key: &Path) -> Self {
        let mut child = Command::new(BIN)
            .args(["host", "--game"])
            .arg(game)
            .args(["--players", "2", "--key"])
            .arg(key)
            .env(FAKE_ENV, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn wccf0506-link host");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        let reader = thread::spawn(move || {
            let mut out = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                match out.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        Self {
            child,
            stdin,
            rx,
            reader: Some(reader),
        }
    }

    fn next_event(&self, timeout: Duration) -> Value {
        let line = self
            .rx
            .recv_timeout(timeout)
            .unwrap_or_else(|_| panic!("no event from wccf0506-link in {timeout:?}"));
        let text = line.trim();
        serde_json::from_str(text).unwrap_or_else(|e| panic!("not a JSON event {text:?}: {e}"))
    }

    fn close_stdin(&mut self) {
        self.stdin.take();
    }

    fn wait(&mut self, timeout: Duration) -> (ExitStatus, String) {
        let end = Instant::now() + timeout;
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= end {
                let _ = self.child.kill();
                panic!("wccf0506-link did not exit in {timeout:?}");
            }
            thread::sleep(Duration::from_millis(50));
        };
        let stderr = self
            .child
            .stderr
            .take()
            .map(|mut e| {
                let mut s = String::new();
                let _ = e.read_to_string(&mut s);
                s
            })
            .unwrap_or_default();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        (status, stderr)
    }
}

impl Drop for HostProc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn stop_and_check(host: &mut HostProc) {
    host.close_stdin();
    let stopped = host.next_event(Duration::from_secs(30));
    assert_eq!(stopped["event"], "stopped", "{stopped}");
    let (status, stderr) = host.wait(Duration::from_secs(30));
    assert!(status.success(), "exit {status:?}: {stderr}");
}

/// Two host starts: the source tree is byte-identical, the online configs are real copies (not links), the season file
/// survives the second start, and the online server folder is unchanged between the runs.
#[test]
fn host_makes_server_folder_and_keeps_source() {
    let _lock = lock_fixed_ports();
    let dir = temp_game("folder");
    write_fake_game(&dir);
    let source = dir.join("wccf");
    let source_before = tree(&source);
    let key = dir.join("online").join("host.key");

    let mut host = HostProc::spawn(&dir, &key);
    let ready = host.next_event(Duration::from_secs(90));
    assert_eq!(ready["event"], "ready", "{ready}");
    assert_eq!(ready["node"], 10, "{ready}");
    assert_eq!(ready["server"], "127.0.0.1", "{ready}");
    stop_and_check(&mut host);
    eventually(
        "fake server and child ended",
        Duration::from_secs(10),
        || !listening(59101) && !listening(59102),
    );

    let server = dir.join("online").join("server");
    for sub in ["log", "store", "patch"] {
        assert!(server.join(sub).is_dir(), "{sub} folder");
    }
    let eeprom_path = dir.join("data").join("wccf420e.zip.eeprom");
    assert_eq!(
        fs::read(&eeprom_path).unwrap(),
        naomi_host::eeprom_bytes().to_vec()
    );

    // What the server wrote in its own online folder must survive the next start.
    let season = server.join("control.dat");
    fs::write(&season, b"season-data").unwrap();
    let online_after_first = tree(&server);

    let mut host2 = HostProc::spawn(&dir, &key);
    let ready2 = host2.next_event(Duration::from_secs(90));
    assert_eq!(ready2["event"], "ready", "{ready2}");
    stop_and_check(&mut host2);
    eventually(
        "fake server and child ended",
        Duration::from_secs(10),
        || !listening(59101) && !listening(59102),
    );

    assert_eq!(tree(&source), source_before, "source tree bytes changed");
    assert_eq!(
        fs::read(&season).unwrap(),
        b"season-data",
        "season file lost"
    );
    assert_eq!(
        tree(&server),
        online_after_first,
        "online server folder changed on the second start"
    );

    let online_dir = naomi_host::online_dir_text(&server).unwrap();
    let wccfd_src = fs::read(source.join("wccfd.conf")).unwrap();
    let control_src = fs::read(source.join("control.conf")).unwrap();
    let common_src = fs::read(source.join("common.conf")).unwrap();
    let wccfd_online = fs::read(server.join("wccfd.conf")).unwrap();
    let control_online = fs::read(server.join("control.conf")).unwrap();
    let common_online = fs::read(server.join("common.conf")).unwrap();
    assert_eq!(
        wccfd_online,
        naomi_host::edit_wccfd_conf(&wccfd_src, &online_dir).unwrap()
    );
    assert_eq!(
        control_online,
        naomi_host::edit_control_conf(&control_src, &online_dir, 2).unwrap()
    );
    assert_eq!(common_online, common_src);
    assert_eq!(
        fs::read(server.join("data").join("team.bin")).unwrap(),
        b"team data"
    );

    for name in ["wccfd.conf", "control.conf", "common.conf"] {
        let src = source.join(name);
        let dst = server.join(name);
        assert!(
            !same_file::is_same_file(&src, &dst).unwrap(),
            "{name} in the online folder is a link to the source"
        );
        assert!(
            !naomi_host::has_other_links(&dst),
            "{name} in the online folder is a hard link"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

/// `ready` comes once the fake server listens on 59101; closing stdin ends both the fake server and its child.
#[test]
fn ready_then_stdin_eof_ends_the_tree() {
    let _lock = lock_fixed_ports();
    let dir = temp_game("eof");
    write_fake_game(&dir);
    let key = dir.join("online").join("host.key");
    let mut host = HostProc::spawn(&dir, &key);
    let ready = host.next_event(Duration::from_secs(90));
    assert_eq!(ready["event"], "ready", "{ready}");
    assert_eq!(ready["node"], 10, "{ready}");
    assert_eq!(ready["server"], "127.0.0.1", "{ready}");
    eventually(
        "fake server and child listening",
        Duration::from_secs(15),
        || listening(59101) && listening(59102),
    );
    stop_and_check(&mut host);
    eventually("server and child ended", Duration::from_secs(10), || {
        !listening(59101) && !listening(59102)
    });
    let _ = fs::remove_dir_all(&dir);
}

/// Killing wccf0506-link itself ends the fake server and its child through the job's kill-on-close.
#[test]
fn killing_the_link_ends_the_tree() {
    let _lock = lock_fixed_ports();
    let dir = temp_game("kill");
    write_fake_game(&dir);
    let key = dir.join("online").join("host.key");
    let mut host = HostProc::spawn(&dir, &key);
    let ready = host.next_event(Duration::from_secs(90));
    assert_eq!(ready["event"], "ready", "{ready}");
    eventually(
        "fake server and child listening",
        Duration::from_secs(15),
        || listening(59101) && listening(59102),
    );
    host.child.kill().unwrap();
    let (status, _) = host.wait(Duration::from_secs(15));
    assert!(!status.success(), "killed link exit {status:?}");
    host.close_stdin();
    eventually(
        "server and child ended after kill",
        Duration::from_secs(10),
        || !listening(59101) && !listening(59102),
    );
    let _ = fs::remove_dir_all(&dir);
}

fn error_code(out: &std::process::Output) -> String {
    assert_eq!(
        out.status.code(),
        Some(2),
        "exit {:?}, stdout {:?}",
        out.status,
        String::from_utf8_lossy(&out.stdout)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    let first = text
        .lines()
        .next()
        .unwrap_or_else(|| panic!("no error line: {out:?}"));
    let value: Value =
        serde_json::from_str(first).unwrap_or_else(|e| panic!("not JSON {first:?}: {e}"));
    assert_eq!(value["event"], "error", "{value}");
    value["code"]
        .as_str()
        .expect("error code string")
        .to_owned()
}

/// A missing game tree, a missing game folder on join, and a server program already running all refuse with an error
/// line and exit 2; the refusal does not end the server already running.
#[test]
fn refuses_running_program_or_missing_files() {
    let _lock = lock_fixed_ports();
    let dir = temp_game("refuse");
    let key = dir.join("online").join("host.key");

    let out = Command::new(BIN)
        .args(["host", "--game"])
        .arg(&dir)
        .args(["--players", "2", "--key"])
        .arg(&key)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(error_code(&out), "missing_file");

    let host_id = vslink::naomi::id_text(&vslink::naomi::own_id(&key).unwrap());
    let missing = dir.join("no-such-game");
    let out = Command::new(BIN)
        .args(["join", "--game"])
        .arg(&missing)
        .args(["--host", &host_id, "--seat", "1", "--key"])
        .arg(dir.join("online").join("guest.key"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(error_code(&out), "missing_file");

    write_fake_game(&dir);
    let fake = dir.join("wccf").join("wccfd.exe");
    let mut running = Command::new(&fake)
        .arg("start")
        .env(FAKE_ENV, "1")
        .env(NO_CHILD_ENV, "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    eventually(
        "direct fake server listening",
        Duration::from_secs(15),
        || listening(59101),
    );
    let out = Command::new(BIN)
        .args(["host", "--game"])
        .arg(&dir)
        .args(["--players", "2", "--key"])
        .arg(&key)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(error_code(&out), "already_running");
    assert!(listening(59101), "the refusal stopped the running server");
    running.kill().unwrap();
    running.wait().unwrap();
    eventually("direct fake server ended", Duration::from_secs(10), || {
        !listening(59101)
    });
    let _ = fs::remove_dir_all(&dir);
}
