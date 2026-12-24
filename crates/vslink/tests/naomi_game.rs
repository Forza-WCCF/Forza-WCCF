//! End-to-end checks of `wccf0506-link host --game`: the online server folder, config copies, season file, EEPROM,
//! the fake server program and the kill-on-close job.
//!
//! The fake server is this test binary copied as `wccf/wccfd.exe`: `start` listens on 59101 (the control port) and
//! spawns `child`, which listens on 59102. No test name here contains `start` or `child` beyond those two entry
//! points, so the libtest filter selects exactly one of them.
#![cfg(windows)]

mod common;

use forza::online::lobby;
use forza::procs::listening_ports;
use forza::service::Log;
use forza_server::desk::{DeskConfig, start as start_desk};
use forza_server::{Edition, Handle};
use iroh::tls::CaTlsConfig;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use vslink::naomi::{self, NaomiConfig, Role};
use vslink::naomi_host;
use vslink::room;

const FAKE_ENV: &str = "WCCF_FAKE_SERVER";
const CHILD_ENV: &str = "WCCF_FAKE_CHILD";
const NO_CHILD_ENV: &str = "WCCF_FAKE_NO_CHILD";
const CLOSE_PORT: &[u8] = b"close-port";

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
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 59101)).expect("fake server bind 59101");
    // The fake server echoes bytes on 59101: a round trip through the tunnel reaches it from the guest's seat.
    // [`CLOSE_PORT`] ends the listener alone, as when control.exe crashes and wccfd.exe stays.
    static CLOSED: AtomicBool = AtomicBool::new(false);
    thread::spawn(move || {
        for mut c in listener.incoming().flatten() {
            if CLOSED.load(Ordering::Relaxed) {
                return;
            }
            thread::spawn(move || {
                let mut b = [0u8; 1024];
                loop {
                    match c.read(&mut b) {
                        Ok(0) | Err(_) => return,
                        Ok(n) if &b[..n] == CLOSE_PORT => {
                            CLOSED.store(true, Ordering::Relaxed);
                            let _ = TcpStream::connect((Ipv4Addr::LOCALHOST, 59101));
                            return;
                        }
                        Ok(n) => {
                            if c.write_all(&b[..n]).is_err() {
                                return;
                            }
                        }
                    }
                }
            });
        }
    });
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
    let _listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 59102)).expect("fake child bind 59102");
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

// The fake game's three original server files; `VSLINK_TEST_SERVER_HASHES` tells the host binary to expect these.
const FAKE_CONTROL: &[u8] = b"control stand-in";
const FAKE_MATCH: &[u8] = b"match stand-in";
const FAKE_PLAYERDATA: &[u8] = b"playerdata stand-in";

fn write_fake_game(dir: &Path) {
    let wccf = dir.join("wccf");
    fs::create_dir_all(wccf.join("data").join("player")).unwrap();
    let me = std::env::current_exe().unwrap();
    let fake = wccf.join("wccfd.exe");
    if fs::hard_link(&me, &fake).is_err() {
        fs::copy(&me, &fake).unwrap();
    }
    fs::write(wccf.join("control.exe"), FAKE_CONTROL).unwrap();
    fs::write(wccf.join("match.exe"), FAKE_MATCH).unwrap();
    fs::write(
        wccf.join("data").join("player").join("playerdata_data.bin"),
        FAKE_PLAYERDATA,
    )
    .unwrap();
    fs::write(wccf.join("wccfd.conf"), sample_wccfd_conf()).unwrap();
    fs::write(wccf.join("control.conf"), sample_control_conf()).unwrap();
    fs::write(wccf.join("common.conf"), b"Language\t1\r\nGameMode\t0\r\n").unwrap();
    fs::write(wccf.join("data").join("team.bin"), b"team data").unwrap();
}

fn fake_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The host binary's test-only hash override for `write_fake_game`'s three original files.
fn fake_hashes() -> String {
    format!(
        "control.exe={};match.exe={};data/player/playerdata_data.bin={}",
        fake_hex(FAKE_CONTROL),
        fake_hex(FAKE_MATCH),
        fake_hex(FAKE_PLAYERDATA)
    )
}

fn listening(port: u16) -> bool {
    listening_ports().contains(&port)
}

/// The real 2017-18 desk from the server crate on loopback (its lobby cache and gap off for the tests).
fn desk_on(port: u16) -> Handle {
    let mut c = DeskConfig::new(Edition::E1718);
    c.bind = "127.0.0.1".into();
    c.port = port;
    c.lobby_gap = Duration::ZERO;
    c.lobby_cache = Duration::ZERO;
    c.vs = None;
    c.reserve_lease = Duration::from_secs(120);
    start_desk(c, Arc::new(|_| {})).unwrap()
}

fn desk() -> Handle {
    desk_on(0)
}

fn spawn_guest(
    relay: &common::Relay,
    host: vslink::core::EndpointId,
    seat: u8,
    local: Ipv4Addr,
    key: &Path,
    log: Log,
) -> vslink::naomi::NaomiLink {
    let mut cfg = NaomiConfig::public(Role::Join { host, seat }, key.to_path_buf(), log);
    cfg.relay = relay.map.clone();
    cfg.ca = Some(CaTlsConfig::insecure_skip_verify());
    cfg.relay_only = true;
    cfg.local = local;
    naomi::spawn(cfg).unwrap()
}

/// One byte round trip to the tunnel's forwarded control port on `local`; the fake server echoes it.
fn echo_round_trip(local: Ipv4Addr, payload: &[u8]) {
    let mut c = TcpStream::connect(SocketAddr::from((local, 59101)))
        .unwrap_or_else(|e| panic!("connect {local}:59101: {e}"));
    c.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
    c.set_write_timeout(Some(Duration::from_secs(15))).unwrap();
    c.write_all(payload).unwrap();
    let mut got = vec![0u8; payload.len()];
    c.read_exact(&mut got).unwrap();
    assert_eq!(got, payload, "echo through {local}:59101");
}

fn wait_event(host: &HostProc, timeout: Duration, mut ok: impl FnMut(&Value) -> bool) -> Value {
    let end = Instant::now() + timeout;
    loop {
        let left = end.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "no matching event in {timeout:?}");
        let ev = host.next_event(left);
        if ok(&ev) {
            return ev;
        }
    }
}

fn wait_guest_joined(host: &HostProc, seats: &[u64], timeout: Duration) {
    let mut got = vec![false; seats.len()];
    let end = Instant::now() + timeout;
    while got.iter().any(|g| !g) {
        let left = end.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "no guest joined event in {timeout:?}");
        let ev = host.next_event(left);
        if ev["event"] == "guest" && ev["state"] == "joined" {
            let seat = ev["seat"].as_u64().unwrap_or(0);
            if let Some(i) = seats.iter().position(|&s| s == seat) {
                got[i] = true;
            }
        }
    }
}

/// A loopback TCP forwarder to a changeable desk address: a desk restart keeps the host's `--lobby` address.
struct Proxy {
    addr: SocketAddr,
    target: Arc<Mutex<SocketAddr>>,
    stop: Arc<AtomicBool>,
}

impl Proxy {
    fn start(target: SocketAddr) -> Proxy {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let target = Arc::new(Mutex::new(target));
        let stop = Arc::new(AtomicBool::new(false));
        let (t, f) = (target.clone(), stop.clone());
        thread::spawn(move || {
            while !f.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((c, _)) => {
                        let target = *t.lock().unwrap();
                        thread::spawn(move || forward(c, target));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => return,
                }
            }
        });
        Proxy { addr, target, stop }
    }

    fn point(&self, target: SocketAddr) {
        *self.target.lock().unwrap() = target;
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn forward(client: TcpStream, target: SocketAddr) {
    let Ok(server) = TcpStream::connect_timeout(&target, Duration::from_secs(3)) else {
        return;
    };
    let (mut cr, mut cw) = (client.try_clone().unwrap(), client);
    let (mut sr, mut sw) = (server.try_clone().unwrap(), server);
    let out = thread::spawn(move || {
        let _ = std::io::copy(&mut cr, &mut sw);
    });
    let _ = std::io::copy(&mut sr, &mut cw);
    let _ = cw.shutdown(Shutdown::Write);
    let _ = out.join();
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
    fn spawn(game: &Path, key: &Path, lobby: SocketAddr) -> Self {
        Self::spawn_args(game, key, lobby, 2, &[])
    }

    fn spawn_args(game: &Path, key: &Path, lobby: SocketAddr, players: u8, extra: &[&str]) -> Self {
        let mut command = common::link();
        command
            .args(["host", "--game"])
            .arg(game)
            .args(["--players", &players.to_string(), "--key"])
            .arg(key)
            .args(["--lobby", &lobby.to_string()])
            .args(extra)
            .env(FAKE_ENV, "1")
            .env("VSLINK_TEST_SERVER_HASHES", fake_hashes())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if !extra.contains(&"--relay-url") {
            // no guest here needs a relay: one that never answers, not the public one (its DNS lookup opens UDP sockets)
            command.args(["--relay-url", "http://127.0.0.1:1"]);
        }
        let mut child = command.spawn().expect("spawn wccf0506-link host");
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
    let end = Instant::now() + Duration::from_secs(30);
    let stopped = loop {
        let left = end.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "no stopped event in 30 s");
        let ev = host.next_event(left);
        match ev["event"].as_str() {
            Some("stopped") => break ev,
            Some("guest" | "room") => {}
            _ => panic!("event before stopped: {ev}"),
        }
    };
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
    let desk = desk();

    let mut host = HostProc::spawn(&dir, &key, desk.addr());
    let ready = host.next_event(Duration::from_secs(90));
    assert_eq!(ready["event"], "ready", "{ready}");
    assert_eq!(ready["node"], 10, "{ready}");
    assert_eq!(ready["server"], "127.0.0.1", "{ready}");
    assert!(
        ready["room"].as_str().is_some_and(|r| !r.is_empty()),
        "{ready}"
    );
    assert_eq!(ready["code"].as_str().map(str::len), Some(8), "{ready}");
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

    let mut host2 = HostProc::spawn(&dir, &key, desk.addr());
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
    let backup = server.join(naomi_host::SEASON_BACKUP);
    assert_eq!(fs::read(&backup).unwrap(), b"season-data");
    fs::remove_file(&backup).unwrap(); // the one file the second start adds
    assert_eq!(
        tree(&server),
        online_after_first,
        "online server folder changed on the second start"
    );

    let wccfd_src = fs::read(source.join("wccfd.conf")).unwrap();
    let control_src = fs::read(source.join("control.conf")).unwrap();
    let common_src = fs::read(source.join("common.conf")).unwrap();
    let wccfd_online = fs::read(server.join("wccfd.conf")).unwrap();
    let control_online = fs::read(server.join("control.conf")).unwrap();
    let common_online = fs::read(server.join("common.conf")).unwrap();
    assert_eq!(
        wccfd_online,
        naomi_host::edit_wccfd_conf(&wccfd_src).unwrap()
    );
    assert_eq!(
        control_online,
        naomi_host::edit_control_conf(&control_src, 2).unwrap()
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
    let desk = desk();
    let mut host = HostProc::spawn(&dir, &key, desk.addr());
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
    let desk = desk();
    let mut host = HostProc::spawn(&dir, &key, desk.addr());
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

    let out = common::link()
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
    let out = common::link()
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
    let out = common::link()
        .args(["host", "--game"])
        .arg(&dir)
        .args(["--players", "2", "--key"])
        .arg(&key)
        .env("VSLINK_TEST_SERVER_HASHES", fake_hashes())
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

/// Acceptance 2: a real desk, the fake game server, the host binary and two guest tunnels. One PC cannot run two
/// join binaries on the fixed ports (nor join beside the fake `wccfd.exe`): the guests are in-process tunnels with
/// `NaomiConfig::local` seams 127.0.0.2 and 127.0.0.3, joining the desk by room id and by code as the join binary does.
#[test]
fn rooms_host_two_guests_by_id_and_code_round_trip_and_stop() {
    let _lock = lock_fixed_ports();
    let d = desk();
    let addr = d.addr();
    let relay = common::relay("e2e");
    let dir = temp_game("e2e-host");
    write_fake_game(&dir);
    let key = dir.join("online").join("host.key");
    let mut host = HostProc::spawn_args(
        &dir,
        &key,
        addr,
        3,
        &[
            "--name",
            "Sala E2E",
            "--public",
            "--relay-url",
            relay.url.as_str(),
            "--relay-ca",
            relay.ca_pem.to_str().unwrap(),
        ],
    );
    let ready = host.next_event(Duration::from_secs(90));
    assert_eq!(ready["event"], "ready", "{ready}");
    assert_eq!(ready["node"], 10, "{ready}");
    assert_eq!(ready["server"], "127.0.0.1", "{ready}");
    let room_id = ready["room"].as_str().expect("room id").to_owned();
    let room_code = ready["code"].as_str().expect("room code").to_owned();
    assert_eq!(room_code.len(), 8, "{ready}");

    // rooms counts the host in both numbers: 1 of 3 (the desk itself says 0 of 2 guest seats)
    let out = common::link()
        .args(["rooms", "--lobby"])
        .arg(addr.to_string())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    let rooms: Value = serde_json::from_str(text.lines().next().expect("rooms line")).unwrap();
    assert_eq!(rooms["event"], "rooms", "{rooms}");
    let row = rooms["rooms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == room_id.as_str())
        .expect("room listed");
    assert_eq!(row["name"], "Sala E2E");
    assert_eq!(row["players"], 1);
    assert_eq!(row["max"], 3);

    // guest 1 joins by id, guest 2 by code (JOIN 0506 + SHOP with each own id, as join --game does)
    let log: Log = Arc::new(|_: &str| {});
    let g1_dir = temp_game("e2e-guest1");
    let g1_key = g1_dir.join("guest.key");
    let own1 = naomi::own_id(&g1_key).unwrap();
    let j1 = room::join_room(addr, &room_id, &own1).unwrap();
    assert_eq!(j1.seat, 1, "{j1:?}");
    let g1 = spawn_guest(
        &relay,
        j1.host,
        j1.seat,
        Ipv4Addr::new(127, 0, 0, 2),
        &g1_key,
        log.clone(),
    );
    let g2_dir = temp_game("e2e-guest2");
    let g2_key = g2_dir.join("guest.key");
    let own2 = naomi::own_id(&g2_key).unwrap();
    let j2 = room::join_room(addr, &room_code, &own2).unwrap();
    assert_eq!(j2.seat, 2, "{j2:?}");
    let g2 = spawn_guest(
        &relay,
        j2.host,
        j2.seat,
        Ipv4Addr::new(127, 0, 0, 3),
        &g2_key,
        log,
    );
    assert_eq!(10 + j1.seat, 11);
    assert_eq!(10 + j2.seat, 12);
    wait_guest_joined(&host, &[1, 2], Duration::from_secs(30));

    // a byte round trip reaches the fake server from each seat
    echo_round_trip(Ipv4Addr::new(127, 0, 0, 2), b"seat-one");
    echo_round_trip(Ipv4Addr::new(127, 0, 0, 3), b"seat-two");

    // stop ends the host, its fake server tree and the room
    stop_and_check(&mut host);
    drop((g1, g2));
    eventually(
        "fake server and child ended",
        Duration::from_secs(10),
        || !listening(59101) && !listening(59102),
    );
    let out = common::link()
        .args(["rooms", "--lobby"])
        .arg(addr.to_string())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    let rooms: Value = serde_json::from_str(text.lines().next().expect("rooms line")).unwrap();
    assert!(rooms["rooms"].as_array().unwrap().is_empty(), "{rooms}");
    let _ = lobby::fetch_0506(addr).unwrap();
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&g1_dir);
    let _ = fs::remove_dir_all(&g2_dir);
}

/// Acceptance 4: the desk restarts during a run (a forwarder keeps the host's `--lobby` address). The guest's
/// tunnel stays up and carries bytes; the host makes a new room and prints its `room` line; stop closes it. A new
/// guest gets in after it, although the new desk names the seat the first guest still holds.
#[test]
fn desk_restart_keeps_guests_and_makes_a_new_room() {
    let _lock = lock_fixed_ports();
    let d1 = desk();
    let proxy = Proxy::start(d1.addr());
    let proxy_addr = proxy.addr;
    let relay = common::relay("restart");
    let dir = temp_game("restart-host");
    write_fake_game(&dir);
    let key = dir.join("online").join("host.key");
    let mut host = HostProc::spawn_args(
        &dir,
        &key,
        proxy_addr,
        3,
        &[
            "--public",
            "--relay-url",
            relay.url.as_str(),
            "--relay-ca",
            relay.ca_pem.to_str().unwrap(),
        ],
    );
    let ready = host.next_event(Duration::from_secs(90));
    assert_eq!(ready["event"], "ready", "{ready}");
    let old_room = ready["room"].as_str().unwrap().to_owned();
    let old_code = ready["code"].as_str().unwrap().to_owned();

    let g_dir = temp_game("restart-guest");
    let g_key = g_dir.join("guest.key");
    let own = naomi::own_id(&g_key).unwrap();
    let joined = room::join_room(proxy_addr, &old_room, &own).unwrap();
    let guest = spawn_guest(
        &relay,
        joined.host,
        joined.seat,
        Ipv4Addr::new(127, 0, 0, 2),
        &g_key,
        Arc::new(|_: &str| {}),
    );
    wait_guest_joined(&host, &[1], Duration::from_secs(30));
    echo_round_trip(Ipv4Addr::new(127, 0, 0, 2), b"before");

    // the desk restarts: the old room and its tickets are gone; the forwarder now sends to the new desk
    drop(d1);
    let d2 = desk();
    proxy.point(d2.addr());
    let made = wait_event(&host, Duration::from_secs(45), |e| e["event"] == "room");
    let new_room = made["room"].as_str().expect("new room id").to_owned();
    let new_code = made["code"].as_str().expect("new room code").to_owned();
    assert_eq!(new_code.len(), 8, "{made}");
    assert_ne!(old_room, new_room);
    assert_ne!(old_code, new_code);
    echo_round_trip(Ipv4Addr::new(127, 0, 0, 2), b"after");

    let out = common::link()
        .args(["rooms", "--lobby"])
        .arg(proxy_addr.to_string())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    let rooms: Value = serde_json::from_str(text.lines().next().expect("rooms line")).unwrap();
    assert!(
        rooms["rooms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == new_room.as_str()),
        "{rooms}"
    );

    let c_key = g_dir.join("late.key");
    let own = naomi::own_id(&c_key).unwrap();
    let late = room::join_room(proxy_addr, &new_code, &own).unwrap();
    assert_eq!(late.seat, 1, "the new desk knows no guest yet");
    let late = spawn_guest(
        &relay,
        late.host,
        late.seat,
        Ipv4Addr::new(127, 0, 0, 3),
        &c_key,
        Arc::new(|_: &str| {}),
    );
    wait_guest_joined(&host, &[2], Duration::from_secs(30));
    echo_round_trip(Ipv4Addr::new(127, 0, 0, 3), b"late");
    echo_round_trip(Ipv4Addr::new(127, 0, 0, 2), b"still");

    stop_and_check(&mut host);
    drop((guest, late));
    eventually(
        "fake server and child ended",
        Duration::from_secs(10),
        || !listening(59101) && !listening(59102),
    );
    let out = common::link()
        .args(["rooms", "--lobby"])
        .arg(proxy_addr.to_string())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    let rooms: Value = serde_json::from_str(text.lines().next().expect("rooms line")).unwrap();
    assert!(rooms["rooms"].as_array().unwrap().is_empty(), "{rooms}");
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&g_dir);
}

/// A host at start: no desk answer is `lobby_unreachable`, a desk that answers `ERR` to `CREATE 0506` is `lobby_old`;
/// the fake server started before the room is ended either way.
#[test]
fn host_room_errors_at_start() {
    let _lock = lock_fixed_ports();
    let dir = temp_game("lobby-errors");
    write_fake_game(&dir);
    let key = dir.join("online").join("host.key");

    // a desk that accepts the connection and never answers: the ask times out
    let silent = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let silent_addr = silent.local_addr().unwrap();
    let mut host = HostProc::spawn_args(&dir, &key, silent_addr, 2, &["--name", "Sala"]);
    let err = host.next_event(Duration::from_secs(90));
    assert_eq!(err["event"], "error", "{err}");
    assert_eq!(err["code"], "lobby_unreachable", "{err}");
    let (status, _) = host.wait(Duration::from_secs(30));
    assert_eq!(status.code(), Some(2), "{status:?}");
    eventually("fake server ended", Duration::from_secs(10), || {
        !listening(59101) && !listening(59102)
    });
    drop(silent);

    // a desk that answers ERR to the 2005-06 word
    let stub = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let stub_addr = stub.local_addr().unwrap();
    thread::spawn(move || {
        for mut c in stub.incoming().flatten() {
            let mut b = [0u8; 256];
            let _ = c.read(&mut b);
            let _ = c.write_all(b"ERR say WANT or WANT SEAT n\n");
        }
    });
    let mut host = HostProc::spawn_args(&dir, &key, stub_addr, 2, &["--name", "Sala"]);
    let err = host.next_event(Duration::from_secs(90));
    assert_eq!(err["event"], "error", "{err}");
    assert_eq!(err["code"], "lobby_old", "{err}");
    let (status, _) = host.wait(Duration::from_secs(30));
    assert_eq!(status.code(), Some(2), "{status:?}");
    eventually("fake server ended", Duration::from_secs(10), || {
        !listening(59101) && !listening(59102)
    });
    let _ = fs::remove_dir_all(&dir);
}

/// Acceptance 2: a room is private by default (`--private` stays accepted and changes nothing) and listed in `rooms`
/// only with `--public`. The private room's code still joins.
#[test]
fn host_rooms_are_private_by_default_and_public_only_with_the_flag() {
    let _lock = lock_fixed_ports();
    let d = desk();
    let addr = d.addr();
    for (name, extra, public) in [
        ("private-default", &[][..], false),
        ("private-flag", &["--private"][..], false),
        ("public-flag", &["--public"][..], true),
    ] {
        let dir = temp_game(name);
        write_fake_game(&dir);
        let key = dir.join("online").join("host.key");
        let mut host = HostProc::spawn_args(&dir, &key, addr, 2, extra);
        let ready = host.next_event(Duration::from_secs(90));
        assert_eq!(ready["event"], "ready", "{name}: {ready}");
        let room_id = ready["room"].as_str().expect("room id").to_owned();
        let code = ready["code"].as_str().expect("room code").to_owned();

        let out = common::link()
            .args(["rooms", "--lobby"])
            .arg(addr.to_string())
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let text = String::from_utf8_lossy(&out.stdout);
        let rooms: Value = serde_json::from_str(text.lines().next().expect("rooms line")).unwrap();
        let listed = rooms["rooms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == room_id.as_str());
        assert_eq!(listed, public, "{name}: {rooms}");

        if !public {
            let guest_key = dir.join("online").join("guest.key");
            let own = naomi::own_id(&guest_key).unwrap();
            let joined = room::join_room(addr, &code, &own).unwrap();
            assert_eq!(joined.seat, 1);
            assert!(lobby::release(addr, &joined.ticket).unwrap());
        }

        stop_and_check(&mut host);
        eventually(
            "fake server and child ended",
            Duration::from_secs(10),
            || !listening(59101) && !listening(59102),
        );
        let _ = fs::remove_dir_all(&dir);
    }
}

/// Acceptance 1 (the binary): an edited server file with no original backup gives `edited_server` naming the file,
/// exits 2 and starts nothing: no server, no online folder.
#[test]
fn refuses_an_edited_server_file_before_starting() {
    let _lock = lock_fixed_ports();
    let dir = temp_game("edited-server");
    write_fake_game(&dir);
    fs::write(dir.join("wccf").join("control.exe"), b"control EDITED!").unwrap();
    let key = dir.join("online").join("host.key");
    let out = common::link()
        .args(["host", "--game"])
        .arg(&dir)
        .args(["--players", "2", "--key"])
        .arg(&key)
        .env("VSLINK_TEST_SERVER_HASHES", fake_hashes())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(error_code(&out), "edited_server");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("control.exe"), "{text}");
    assert!(
        !listening(59101) && !listening(59102),
        "a server was started for an edited file"
    );
    assert!(
        !dir.join("online").join("server").exists(),
        "the online folder was made for an edited file"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// A desk that accepts and then answers one byte a second for ever: each read is in time, the answer never ends.
fn dribbling_desk() -> SocketAddr {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        for mut c in listener.incoming().flatten() {
            thread::spawn(move || {
                while c.write_all(b"x").is_ok() {
                    thread::sleep(Duration::from_secs(1));
                }
            });
        }
    });
    addr
}

/// A stop ends within 20 s with `stopped`, exit 0 and no server program left, although the lobby never finishes its
/// answer to `CLOSE`; and the guest's tunnel hears of the stop at once, not after the lobby's delay.
#[test]
fn host_stop_ends_in_time_when_the_lobby_hangs() {
    let _lock = lock_fixed_ports();
    let d = desk();
    let proxy = Proxy::start(d.addr());
    let relay = common::relay("stop-hang");
    let dir = temp_game("stop-hang");
    write_fake_game(&dir);
    let key = dir.join("online").join("host.key");
    let mut host = HostProc::spawn_args(
        &dir,
        &key,
        proxy.addr,
        2,
        &[
            "--public",
            "--relay-url",
            relay.url.as_str(),
            "--relay-ca",
            relay.ca_pem.to_str().unwrap(),
        ],
    );
    let ready = host.next_event(Duration::from_secs(90));
    assert_eq!(ready["event"], "ready", "{ready}");
    let g_key = dir.join("online").join("guest.key");
    let own = naomi::own_id(&g_key).unwrap();
    let joined = room::join_room(proxy.addr, ready["room"].as_str().unwrap(), &own).unwrap();
    let lines: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = lines.clone();
    let guest = spawn_guest(
        &relay,
        joined.host,
        joined.seat,
        Ipv4Addr::new(127, 0, 0, 2),
        &g_key,
        Arc::new(move |l: &str| seen.lock().unwrap().push(l.to_owned())),
    );
    wait_guest_joined(&host, &[1], Duration::from_secs(30));

    proxy.point(dribbling_desk());
    let asked = Instant::now();
    host.close_stdin();
    eventually("the guest saw the stop", Duration::from_secs(5), || {
        let lines = lines.lock().unwrap();
        lines.iter().any(|l| l.contains("link to the host down"))
    });
    let left = Duration::from_secs(20).saturating_sub(asked.elapsed());
    wait_event(&host, left, |e| e["event"] == "stopped");
    let (status, stderr) = host.wait(Duration::from_secs(20).saturating_sub(asked.elapsed()));
    assert!(status.success(), "{status:?}: {stderr}");
    drop(guest); // it listens on 59101 too
    eventually("fake server ended", Duration::from_secs(5), || {
        !listening(59101) && !listening(59102)
    });
    let _ = fs::remove_dir_all(&dir);
}

fn relay_args(relay: &common::Relay) -> [&str; 4] {
    [
        "--relay-url",
        &relay.url,
        "--relay-ca",
        relay.ca_pem.to_str().unwrap(),
    ]
}

/// A guest of a two-player room asks for seat 5: refused, the host serves its room's seats only. Port 59102 (the
/// projector's, which `Projector 0` leaves unused) is not forwarded either.
#[test]
fn a_room_host_serves_only_its_seats_and_ports() {
    let _lock = lock_fixed_ports();
    let d = desk();
    let relay = common::relay("max");
    let dir = temp_game("max");
    write_fake_game(&dir);
    let online = dir.join("online");
    let mut extra = relay_args(&relay).to_vec();
    extra.push("--public");
    let mut host = HostProc::spawn_args(&dir, &online.join("host.key"), d.addr(), 2, &extra);
    let ready = host.next_event(Duration::from_secs(90));
    assert_eq!(ready["event"], "ready", "{ready}");
    let key = online.join("guest.key");
    let own = naomi::own_id(&key).unwrap();
    let joined = room::join_room(d.addr(), ready["room"].as_str().unwrap(), &own).unwrap();
    let guest = |seat| {
        let role = Role::Join {
            host: joined.host,
            seat,
        };
        let mut cfg = NaomiConfig::public(role, key.clone(), Arc::new(|_: &str| {}));
        cfg.relay = relay.map.clone();
        cfg.ca = Some(CaTlsConfig::insecure_skip_verify());
        cfg.relay_only = true;
        cfg.local = Ipv4Addr::new(127, 0, 0, 2);
        naomi::spawn(cfg)
    };
    let refused = guest(5).err().expect("seat 5 of a two-player room");
    assert!(refused.to_string().contains("bad seat"), "{refused}");

    let guest = guest(joined.seat).unwrap();
    echo_round_trip(Ipv4Addr::new(127, 0, 0, 2), b"seat-one");
    let mut c = TcpStream::connect((Ipv4Addr::new(127, 0, 0, 2), 59102)).unwrap();
    c.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    assert!(matches!(c.read(&mut [0u8; 1]), Ok(0)), "59102 is open");

    stop_and_check(&mut host);
    drop(guest);
    let _ = fs::remove_dir_all(&dir);
}

/// The program is killed and HOST pressed again at once, three times over: each start gets its room, under a tunnel id
/// no old guest knows, and the dead rooms are gone from the list.
#[test]
fn host_works_at_once_after_a_crash_with_a_new_id() {
    let _lock = lock_fixed_ports();
    let d = desk();
    let dir = temp_game("crash");
    write_fake_game(&dir);
    let key = dir.join("online").join("host.key");
    let own = naomi::own_id(&dir.join("online").join("guest.key")).unwrap();
    let mut ids = Vec::new();
    for _ in 0..3 {
        let mut host = HostProc::spawn_args(&dir, &key, d.addr(), 2, &["--public"]);
        let ready = host.next_event(Duration::from_secs(90));
        assert_eq!(ready["event"], "ready", "{ready}");
        let joined = room::join_room(d.addr(), ready["room"].as_str().unwrap(), &own).unwrap();
        assert!(!ids.contains(&joined.host), "the same tunnel id again");
        ids.push(joined.host);
        assert_eq!(lobby::fetch_0506(d.addr()).unwrap().arcades.len(), 1);
        host.child.kill().unwrap();
        host.wait(Duration::from_secs(15));
        eventually("the server ended", Duration::from_secs(10), || {
            !listening(59101) && !listening(59102)
        });
    }
    let _ = fs::remove_dir_all(&dir);
}

/// The game server ends after `ready`: wccfd.exe as a whole, or only control.exe's port. The Hub hears
/// `server_stopped`, the program exits 2 and the room is closed.
#[test]
fn host_reports_a_server_that_ends_after_ready() {
    let _lock = lock_fixed_ports();
    let d = desk();
    let dir = temp_game("server-ends");
    write_fake_game(&dir);
    let key = dir.join("online").join("host.key");
    for whole in [true, false] {
        let mut host = HostProc::spawn(&dir, &key, d.addr());
        let ready = host.next_event(Duration::from_secs(90));
        assert_eq!(ready["event"], "ready", "{ready}");
        if whole {
            for p in forza::procs::snapshot() {
                if p.name.eq_ignore_ascii_case("wccfd.exe") {
                    forza::procs::kill(p.pid);
                }
            }
        } else {
            let mut c = TcpStream::connect((Ipv4Addr::LOCALHOST, 59101)).unwrap();
            c.write_all(CLOSE_PORT).unwrap();
        }
        let err = host.next_event(Duration::from_secs(10));
        assert_eq!(err["event"], "error", "{err}");
        assert_eq!(err["code"], "server_stopped", "{err}");
        let (status, _) = host.wait(Duration::from_secs(20));
        assert_eq!(status.code(), Some(2), "{status:?}");
        assert!(lobby::fetch_0506(d.addr()).unwrap().arcades.is_empty());
        eventually("the server ended", Duration::from_secs(10), || {
            !listening(59101) && !listening(59102)
        });
    }
    let _ = fs::remove_dir_all(&dir);
}

/// A game folder in Japanese, and one with a space: the server's configs name its folder as `./`, so no letter of it
/// has to survive the configs' encoding.
#[test]
fn a_host_in_any_folder_writes_relative_config_paths() {
    let _lock = lock_fixed_ports();
    let d = desk();
    for name in ["ゲーム上太", "My Games"] {
        let dir = temp_game(name);
        write_fake_game(&dir);
        let mut host = HostProc::spawn(&dir, &dir.join("online").join("host.key"), d.addr());
        let ready = host.next_event(Duration::from_secs(90));
        assert_eq!(ready["event"], "ready", "{ready}");
        stop_and_check(&mut host);
        let server = dir.join("online").join("server");
        let wccfd =
            String::from_utf8_lossy(&fs::read(server.join("wccfd.conf")).unwrap()).into_owned();
        let control =
            String::from_utf8_lossy(&fs::read(server.join("control.conf")).unwrap()).into_owned();
        let has = |text: &str, line: &str| text.lines().any(|l| l == line);
        assert!(has(&wccfd, "VarDir\t\t\t\t./"), "{wccfd}");
        assert!(has(&wccfd, "PatchWorkingDir\t\t\t./patch/"), "{wccfd}");
        assert!(has(&wccfd, "PatchExecDir\t\t\t./patch/"), "{wccfd}");
        assert!(has(&control, "VarDir\t\t\t\t./"), "{control}");
        let _ = fs::remove_dir_all(&dir);
    }
}

/// A desk whose every answer is `answer`; it counts the questions.
fn stub_desk(answer: &'static [u8]) -> (SocketAddr, Arc<Mutex<Vec<Instant>>>) {
    let stub = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = stub.local_addr().unwrap();
    let asked: Arc<Mutex<Vec<Instant>>> = Arc::default();
    let seen = asked.clone();
    thread::spawn(move || {
        for mut c in stub.incoming().flatten() {
            let mut b = [0u8; 256];
            let _ = c.read(&mut b);
            seen.lock().unwrap().push(Instant::now());
            let _ = c.write_all(answer);
        }
    });
    (addr, asked)
}

/// The desk's `ERR` words keep their meaning: a busy desk is asked for the rooms once more after its 2 s, then
/// `lobby_busy`; another live room of this host is `already_hosting`; only an unknown word is `lobby_old`.
#[test]
fn desk_errors_have_their_own_codes() {
    let _lock = lock_fixed_ports();
    let rooms = |addr: SocketAddr| {
        let out = common::link()
            .args(["rooms", "--lobby", &addr.to_string()])
            .output()
            .unwrap();
        error_code(&out)
    };
    let (busy, asked) = stub_desk(b"ERR slow\n");
    assert_eq!(rooms(busy), "lobby_busy");
    {
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 2);
        assert!(asked[1] - asked[0] >= Duration::from_secs(2));
    }
    assert_eq!(rooms(stub_desk(b"ERR edition\n").0), "lobby_old");

    let dir = temp_game("desk-errors");
    write_fake_game(&dir);
    let key = dir.join("online").join("host.key");
    let host = HostProc::spawn(&dir, &key, stub_desk(b"ERR host\n").0);
    let err = host.next_event(Duration::from_secs(90));
    assert_eq!(err["code"], "already_hosting", "{err}");
    let _ = fs::remove_dir_all(&dir);
}
