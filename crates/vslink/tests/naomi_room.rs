//! The 2005-06 lobby room's admission and the join binary on loopback: a real desk from the server crate, an
//! in-process host tunnel whose "server tree" is a TCP echo on 127.0.0.2:59101, and the join binary (`--room`,
//! `--code`), plus a stranger with the host's tunnel id and no ticket refused with `not_in_room`.

mod common;

use forza::online::lobby;
use forza::service::Log;
use forza_server::desk::{DeskConfig, start as start_desk};
use forza_server::{Edition, Handle};
use iroh::tls::CaTlsConfig;
use serde_json::Value;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use vslink::naomi::{self, NaomiConfig, Role};
use vslink::room::{self, HostRoom};

const BIN: &str = env!("CARGO_BIN_EXE_wccf0506-link");

type Lines = Arc<Mutex<Vec<String>>>;

/// Holds a dedicated loopback port so the tests that bind the fixed game ports (59101, 10703) run one at a time.
struct FixedPortLock {
    _listener: TcpListener,
}

fn lock_fixed_ports() -> FixedPortLock {
    let addr: SocketAddr = (Ipv4Addr::LOCALHOST, 59499).into();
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

fn desk() -> Handle {
    let mut c = DeskConfig::new(Edition::E1718);
    c.bind = "127.0.0.1".into();
    c.port = 0;
    c.lobby_gap = Duration::ZERO;
    c.lobby_cache = Duration::ZERO;
    c.vs = None;
    c.reserve_lease = Duration::from_secs(120);
    start_desk(c, Arc::new(|_| {})).unwrap()
}

fn temp_path(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vslink_naomi_room_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir
}

/// A TCP echo server on `addr`, stopped when dropped.
struct Echo {
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Echo {
    fn start(addr: SocketAddr) -> Echo {
        let listener = TcpListener::bind(addr).unwrap_or_else(|e| panic!("echo {addr}: {e}"));
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = thread::spawn(move || {
            while !flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut c, _)) => {
                        thread::spawn(move || {
                            let mut b = [0u8; 1024];
                            loop {
                                match c.read(&mut b) {
                                    Ok(0) | Err(_) => return,
                                    Ok(n) => {
                                        if c.write_all(&b[..n]).is_err() {
                                            return;
                                        }
                                    }
                                }
                            }
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => return,
                }
            }
        });
        Echo {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Echo {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// A host room, its in-process host tunnel (server tree = echo on 127.0.0.2:59101) and its real desk.
struct Setup {
    _room: HostRoom,
    host: Option<vslink::naomi::NaomiLink>,
    _echo: Echo,
    relay: common::Relay,
    desk: Option<Handle>,
    addr: SocketAddr,
    dir: PathBuf,
    host_id_text: String,
    room_id: String,
    code: String,
    logs: Lines,
}

impl Drop for Setup {
    fn drop(&mut self) {
        self.host.take();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn setup(name: &str) -> Setup {
    let desk = desk();
    let addr = desk.addr();
    let relay = common::relay(name);
    let dir = temp_path(name);
    fs::create_dir_all(&dir).unwrap();
    let host_key = dir.join("host.key");
    let host_id = naomi::own_id(&host_key).unwrap();
    let host_id_text = naomi::id_text(&host_id);
    let logs: Lines = Arc::default();
    let seen = logs.clone();
    let log: Log = Arc::new(move |s| {
        seen.lock().unwrap().push(s.to_owned());
        eprintln!("[host] {s}");
    });
    let room = HostRoom::open(
        addr,
        &host_id_text,
        2,
        true,
        "Sala Room",
        log.clone(),
        Arc::new(|_| {}),
    )
    .unwrap();
    let made = room.current().expect("room made");
    let echo = Echo::start(SocketAddr::from((Ipv4Addr::new(127, 0, 0, 2), 59101)));
    let mut cfg = NaomiConfig::public(Role::Host, host_key, log);
    cfg.relay = relay.map.clone();
    cfg.ca = Some(CaTlsConfig::insecure_skip_verify());
    cfg.relay_only = true;
    cfg.server = Ipv4Addr::new(127, 0, 0, 2);
    cfg.admit = Some(room.admit());
    let host = naomi::spawn(cfg).unwrap();
    Setup {
        _room: room,
        host: Some(host),
        _echo: echo,
        relay,
        desk: Some(desk),
        addr,
        dir,
        host_id_text,
        room_id: made.id,
        code: made.code,
        logs,
    }
}

fn spawn_guest(
    setup: &Setup,
    host: vslink::core::EndpointId,
    seat: u8,
    local: Ipv4Addr,
    key: &Path,
) -> vslink::naomi::NaomiLink {
    let mut cfg = NaomiConfig::public(
        Role::Join { host, seat },
        key.to_path_buf(),
        Arc::new(|_: &str| {}),
    );
    cfg.relay = setup.relay.map.clone();
    cfg.ca = Some(CaTlsConfig::insecure_skip_verify());
    cfg.relay_only = true;
    cfg.local = local;
    naomi::spawn(cfg).unwrap()
}

struct ChildProc {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<String>,
    reader: Option<thread::JoinHandle<()>>,
}

impl ChildProc {
    fn spawn(mut command: Command) -> Self {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().expect("spawn wccf0506-link");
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

impl Drop for ChildProc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn join_command(setup: &Setup, game: &Path, key: &Path, selector: &[&str]) -> Command {
    let mut command = Command::new(BIN);
    command
        .args(["join", "--game"])
        .arg(game)
        .args(selector)
        .arg("--key")
        .arg(key)
        .args(["--lobby"])
        .arg(setup.addr.to_string())
        .args(["--relay-url"])
        .arg(setup.relay.url.as_str())
        .args(["--relay-ca"])
        .arg(&setup.relay.ca_pem);
    command
}

fn echo_at(local: Ipv4Addr, payload: &[u8]) {
    let mut c = TcpStream::connect(SocketAddr::from((local, 59101))).unwrap();
    c.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
    c.set_write_timeout(Some(Duration::from_secs(15))).unwrap();
    c.write_all(payload).unwrap();
    let mut got = vec![0u8; payload.len()];
    c.read_exact(&mut got).unwrap();
    assert_eq!(got, payload);
}

fn seats(setup: &Setup) -> u8 {
    lobby::fetch_0506(setup.addr)
        .unwrap()
        .arcades
        .iter()
        .find(|r| r.id == setup.room_id)
        .map_or(0, |r| r.seats)
}

/// A stranger who knows the host's tunnel id but holds no ticket is refused (`not_in_room` at the guest), and a guest
/// the room names is admitted and reaches the echo.
#[test]
fn a_stranger_with_the_host_id_is_refused_and_a_room_guest_gets_in() {
    let _lock = lock_fixed_ports();
    let s = setup("stranger");
    let gdir = temp_path("stranger-dir");
    fs::create_dir_all(&gdir).unwrap();
    let stranger_key = s.dir.join("stranger.key");
    let mut stranger = ChildProc::spawn({
        let mut c = Command::new(BIN);
        c.args(["join", "--game"])
            .arg(&gdir)
            .args(["--host", &s.host_id_text, "--seat", "1", "--key"])
            .arg(&stranger_key)
            .args(["--relay-url"])
            .arg(s.relay.url.as_str())
            .args(["--relay-ca"])
            .arg(&s.relay.ca_pem);
        c
    });
    let err = stranger.next_event(Duration::from_secs(30));
    assert_eq!(err["event"], "error", "{err}");
    assert_eq!(err["code"], "not_in_room", "{err}");
    let (status, _) = stranger.wait(Duration::from_secs(30));
    assert_eq!(status.code(), Some(2), "{status:?}");
    assert!(
        s.logs
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("refused: not in the room")),
        "host log: {:?}",
        s.logs.lock().unwrap()
    );

    // a guest the desk lists joins by code, is admitted and echoes through the host tunnel
    let gkey = s.dir.join("guest.key");
    let own = naomi::own_id(&gkey).unwrap();
    let joined = room::join_room(s.addr, &s.code, &own).unwrap();
    assert_eq!(joined.seat, 1);
    let _guest = spawn_guest(&s, joined.host, joined.seat, Ipv4Addr::LOCALHOST, &gkey);
    echo_at(Ipv4Addr::LOCALHOST, b"adm-ok");
    let _ = fs::remove_dir_all(&gdir);
}

/// With the desk gone, a guest at the door is refused `lobby_unreachable` (no answer from the desk).
#[test]
fn a_guest_is_refused_lobby_unreachable_when_the_desk_is_gone() {
    let _lock = lock_fixed_ports();
    let mut s = setup("desk-gone");
    s.desk.take();
    let gdir = temp_path("desk-gone-dir");
    fs::create_dir_all(&gdir).unwrap();
    let key = s.dir.join("guest.key");
    let mut guest = ChildProc::spawn({
        let mut c = Command::new(BIN);
        c.args(["join", "--game"])
            .arg(&gdir)
            .args(["--host", &s.host_id_text, "--seat", "1", "--key"])
            .arg(&key)
            .args(["--relay-url"])
            .arg(s.relay.url.as_str())
            .args(["--relay-ca"])
            .arg(&s.relay.ca_pem);
        c
    });
    let err = guest.next_event(Duration::from_secs(40));
    assert_eq!(err["event"], "error", "{err}");
    assert_eq!(err["code"], "lobby_unreachable", "{err}");
    let (status, _) = guest.wait(Duration::from_secs(30));
    assert_eq!(status.code(), Some(2), "{status:?}");
    assert!(
        s.logs
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("guest list did not come back")),
        "host log: {:?}",
        s.logs.lock().unwrap()
    );
    let _ = fs::remove_dir_all(&gdir);
}

/// The join binary joins a room by id, then by code: both get `ready` with the same node 11 (the first seat was
/// released on stop), echo through the tunnel, and stop releases the seat (`seats` back to 0).
#[test]
fn join_binary_by_room_and_by_code_round_trip_and_release() {
    let _lock = lock_fixed_ports();
    let s = setup("join-binary");
    let game = temp_path("join-game");
    fs::create_dir_all(&game).unwrap();

    let key1 = s.dir.join("guest1.key");
    let mut guest = ChildProc::spawn(join_command(&s, &game, &key1, &["--room", &s.room_id]));
    let ready = guest.next_event(Duration::from_secs(30));
    assert_eq!(ready["event"], "ready", "{ready}");
    assert_eq!(ready["node"], 11, "{ready}");
    assert_eq!(ready["server"], "127.0.0.1", "{ready}");
    assert_eq!(seats(&s), 1);
    echo_at(Ipv4Addr::LOCALHOST, b"by-room");
    guest.close_stdin();
    let stopped = guest.next_event(Duration::from_secs(30));
    assert_eq!(stopped["event"], "stopped", "{stopped}");
    let (status, _) = guest.wait(Duration::from_secs(30));
    assert!(status.success(), "{status:?}");
    assert_eq!(seats(&s), 0, "the stop released the seat");

    let key2 = s.dir.join("guest2.key");
    let mut guest = ChildProc::spawn(join_command(&s, &game, &key2, &["--code", &s.code]));
    let ready = guest.next_event(Duration::from_secs(30));
    assert_eq!(ready["event"], "ready", "{ready}");
    assert_eq!(ready["node"], 11, "{ready}");
    echo_at(Ipv4Addr::LOCALHOST, b"by-code");
    guest.close_stdin();
    let stopped = guest.next_event(Duration::from_secs(30));
    assert_eq!(stopped["event"], "stopped", "{stopped}");
    let (status, _) = guest.wait(Duration::from_secs(30));
    assert!(status.success(), "{status:?}");
    assert_eq!(seats(&s), 0);

    let _ = fs::remove_dir_all(&game);
}

/// The join binary reports `room_full` and `room_closed` as fixed error codes with exit 2.
#[test]
fn join_binary_reports_room_full_and_room_closed() {
    let _lock = lock_fixed_ports();
    let d = desk();
    let addr = d.addr();
    let game = temp_path("join-errors");
    fs::create_dir_all(&game).unwrap();
    let host_key = game.join("host.key");
    let host_id = naomi::id_text(&naomi::own_id(&host_key).unwrap());
    let made = room::create_room(addr, &host_id, 1, false, "").unwrap();
    // take the only guest seat
    let taken = match lobby::join_0506(addr, &made.code, None).unwrap() {
        lobby::Reserved::Ticket { ticket, seat } => {
            assert_eq!(seat, 1);
            ticket
        }
        r => panic!("{r:?}"),
    };
    // stdin stays open: closing it asks for a stop
    let join_error = |code: &str| {
        let mut command = Command::new(BIN);
        command
            .args(["join", "--game"])
            .arg(&game)
            .args(["--code", code, "--key"])
            .arg(game.join("join.key"))
            .args(["--lobby"])
            .arg(addr.to_string());
        let mut guest = ChildProc::spawn(command);
        let err = guest.next_event(Duration::from_secs(30));
        assert_eq!(err["event"], "error", "{err}");
        let (status, _) = guest.wait(Duration::from_secs(30));
        assert_eq!(status.code(), Some(2), "{status:?}");
        err["code"].as_str().unwrap().to_owned()
    };

    assert_eq!(join_error(&made.code), "room_full");
    assert!(lobby::heartbeat(addr, &taken).unwrap());

    assert_eq!(join_error("AAAAAAAA"), "room_closed");
    let _ = fs::remove_dir_all(&game);
}

/// The host stops normally while a guest plays: the join binary says `host_lost` at once, exits 2 and frees its seat.
#[test]
fn join_binary_reports_host_lost_when_the_host_stops() {
    let _lock = lock_fixed_ports();
    let mut s = setup("host-stops");
    let game = temp_path("host-stops-game");
    fs::create_dir_all(&game).unwrap();
    let key = s.dir.join("guest.key");
    let mut guest = ChildProc::spawn(join_command(&s, &game, &key, &["--room", &s.room_id]));
    let ready = guest.next_event(Duration::from_secs(30));
    assert_eq!(ready["event"], "ready", "{ready}");
    s.host.take();
    let err = guest.next_event(Duration::from_secs(5));
    assert_eq!(err["event"], "error", "{err}");
    assert_eq!(err["code"], "host_lost", "{err}");
    let (status, _) = guest.wait(Duration::from_secs(20));
    assert_eq!(status.code(), Some(2), "{status:?}");
    assert!(guest.rx.try_recv().is_err(), "an event after the error");
    assert_eq!(seats(&s), 0);
    let _ = fs::remove_dir_all(&game);
}

/// The host program dies without a goodbye. Back within the limit, the link heals and the host is never lost; gone for
/// longer, it is.
#[test]
fn a_dead_host_is_lost_only_after_the_limit() {
    let _lock = lock_fixed_ports();
    let relay = common::relay("dead-host");
    let dir = temp_path("dead-host");
    fs::create_dir_all(&dir).unwrap();
    let key = dir.join("host.key");
    let host = naomi::own_id(&key).unwrap();
    let start_host = || {
        let mut command = Command::new(BIN);
        command
            .args(["host", "--key"])
            .arg(&key)
            .args(["--relay-url", &relay.url, "--relay-ca"])
            .arg(&relay.ca_pem);
        let host = ChildProc::spawn(command);
        host.rx.recv_timeout(Duration::from_secs(15)).unwrap();
        host
    };
    let lines: Lines = Arc::default();
    let seen = lines.clone();
    let count = |what: &str| {
        let lines = lines.lock().unwrap();
        lines.iter().filter(|l| l.contains(what)).count()
    };
    let wait = |what: &str, n: usize| {
        let end = Instant::now() + Duration::from_secs(20);
        while count(what) < n {
            assert!(
                Instant::now() < end,
                "no {what:?}: {:?}",
                lines.lock().unwrap()
            );
            thread::sleep(Duration::from_millis(20));
        }
    };

    let running = start_host();
    // with this short idle time a dial before the host is on the relay fails for good
    let end = Instant::now() + Duration::from_secs(15);
    while !fs::read_to_string(dir.join("wccf0506-link.log"))
        .is_ok_and(|l| l.contains("relay connected"))
    {
        assert!(Instant::now() < end, "the host reached no relay");
        thread::sleep(Duration::from_millis(20));
    }
    let mut cfg = NaomiConfig::public(
        Role::Join { host, seat: 1 },
        dir.join("guest.key"),
        Arc::new(move |l: &str| seen.lock().unwrap().push(l.to_owned())),
    );
    cfg.relay = relay.map.clone();
    cfg.ca = Some(CaTlsConfig::insecure_skip_verify());
    cfg.relay_only = true;
    cfg.idle = Duration::from_secs(3);
    cfg.lost_after = Duration::from_secs(8);
    let guest = naomi::spawn(cfg).unwrap();

    drop(running); // killed
    let running = start_host();
    wait("link to the host up again", 1);
    assert!(!guest.host_lost(), "{:?}", lines.lock().unwrap());

    drop(running);
    wait("link to the host down", 2);
    let down = Instant::now();
    assert!(!guest.host_lost());
    wait("the host is gone", 1);
    assert!(
        down.elapsed() > Duration::from_secs(7),
        "{:?}",
        down.elapsed()
    );
    assert!(guest.host_lost());
    drop(guest);
    let _ = fs::remove_dir_all(&dir);
}

/// Stop while the join still dials a host that does not answer: `stopped`, exit 0, well before the dial's 20 s, and
/// the seat is free again.
#[test]
fn join_binary_stops_during_the_start() {
    let _lock = lock_fixed_ports();
    let mut s = setup("stop-start");
    s.host.take();
    let game = temp_path("stop-start-game");
    fs::create_dir_all(&game).unwrap();
    let key = s.dir.join("guest.key");
    let mut guest = ChildProc::spawn(join_command(&s, &game, &key, &["--room", &s.room_id]));
    let end = Instant::now() + Duration::from_secs(10);
    while seats(&s) == 0 {
        assert!(Instant::now() < end, "the join took no seat");
        thread::sleep(Duration::from_millis(50));
    }
    guest.close_stdin();
    let stopped = guest.next_event(Duration::from_secs(10));
    assert_eq!(stopped["event"], "stopped", "{stopped}");
    let (status, _) = guest.wait(Duration::from_secs(5));
    assert!(status.success(), "{status:?}");
    assert_eq!(seats(&s), 0);
    let _ = fs::remove_dir_all(&game);
}

/// A guest that gave its seat back is a stranger again: with the host's id alone it does not come back in.
#[test]
fn a_guest_that_left_the_room_is_refused() {
    let _lock = lock_fixed_ports();
    let s = setup("left");
    let game = temp_path("left-game");
    fs::create_dir_all(&game).unwrap();
    let key = s.dir.join("guest.key");
    let mut guest = ChildProc::spawn(join_command(&s, &game, &key, &["--room", &s.room_id]));
    let ready = guest.next_event(Duration::from_secs(30));
    assert_eq!(ready["event"], "ready", "{ready}");
    guest.close_stdin();
    let (status, _) = guest.wait(Duration::from_secs(30));
    assert!(status.success(), "{status:?}");

    let direct = ["--host", &s.host_id_text, "--seat", "1"];
    let guest = ChildProc::spawn(join_command(&s, &game, &key, &direct));
    let err = guest.next_event(Duration::from_secs(30));
    assert_eq!(err["event"], "error", "{err}");
    assert_eq!(err["code"], "not_in_room", "{err}");
    let _ = fs::remove_dir_all(&game);
}

/// The join program is killed in a two-player room and started again at once: its old ticket is given back first, so
/// the one guest seat is free for it.
#[test]
fn join_binary_gets_its_seat_back_after_a_crash() {
    let _lock = lock_fixed_ports();
    let s = setup("rejoin");
    let own = naomi::own_id(&s.dir.join("other.key")).unwrap();
    room::join_room(s.addr, &s.room_id, &own).unwrap(); // the room's other guest seat
    let game = temp_path("rejoin-game");
    fs::create_dir_all(&game).unwrap();
    let key = s.dir.join("guest.key");
    let guest = ChildProc::spawn(join_command(&s, &game, &key, &["--room", &s.room_id]));
    let ready = guest.next_event(Duration::from_secs(30));
    assert_eq!(ready["node"], 12, "{ready}");
    drop(guest); // killed
    let mut guest = ChildProc::spawn(join_command(&s, &game, &key, &["--room", &s.room_id]));
    let ready = guest.next_event(Duration::from_secs(30));
    assert_eq!(ready["event"], "ready", "{ready}");
    assert_eq!(ready["node"], 12, "{ready}");
    echo_at(Ipv4Addr::LOCALHOST, b"again");
    guest.close_stdin();
    guest.wait(Duration::from_secs(30));
    let _ = fs::remove_dir_all(&game);
}
