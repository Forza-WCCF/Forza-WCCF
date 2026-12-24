//! The WCCF 2005-06 tunnel on one PC: an in-process iroh test relay, a host side whose "server tree" is a TCP echo
//! on another loopback address, and join sides for seats 1-8. Checked: seat 1 reaches the host echo from 127.0.0.11
//! and seat 2 from 127.0.0.12; a host connection to 127.0.0.11:10703 reaches the guest's 127.0.0.1:10703 echo; a stream
//! headed by a port outside the list is closed and logged; a guest whose seat is taken gets a free one.

use forza::service::Log;
use iroh::endpoint::ConnectionError;
use iroh::tls::CaTlsConfig;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use vslink::naomi::{self, NaomiConfig, Role};

type Lines = Arc<Mutex<Vec<String>>>;

fn logger(tag: &str) -> (Log, Lines) {
    let lines: Lines = Arc::default();
    let (l, tag) = (lines.clone(), tag.to_owned());
    let log: Log = Arc::new(move |s| {
        eprintln!("[{tag}] {s}");
        l.lock().unwrap().push(s.to_owned());
    });
    (log, lines)
}

fn logged(lines: &Lines, what: &str) -> bool {
    lines.lock().unwrap().iter().any(|l| l.contains(what))
}

fn wait_logged(lines: &Lines, what: &str) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        if logged(lines, what) {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!(
        "no log line containing {what:?} in 10 s: {:#?}",
        lines.lock().unwrap()
    );
}

/// Holds a dedicated loopback port so the tests that bind the fixed game ports (59101 and 10703) run one at a time,
/// even when nextest runs every test in its own process.
struct FixedPortLock {
    _l: TcpListener,
}

fn lock_fixed_ports() -> FixedPortLock {
    let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 59499);
    let start = Instant::now();
    loop {
        match TcpListener::bind(addr) {
            Ok(l) => return FixedPortLock { _l: l },
            Err(_) if start.elapsed() < Duration::from_secs(50) => {
                thread::sleep(Duration::from_millis(50));
            }
            Err(e) => panic!("fixed-port test lock {addr}: {e}"),
        }
    }
}

struct Relay {
    map: iroh::RelayMap,
    url: iroh::RelayUrl,
    _server: iroh_relay::server::Server,
    rt: tokio::runtime::Runtime,
}

fn relay() -> Relay {
    vslink::net::test_on_loopback();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (map, url, server) = rt.block_on(iroh::test_utils::run_relay_server()).unwrap();
    Relay {
        map,
        url,
        _server: server,
        rt,
    }
}

fn config(
    relay: &Relay,
    role: Role,
    key: PathBuf,
    log: Log,
    server: Ipv4Addr,
    local: Ipv4Addr,
) -> NaomiConfig {
    let mut cfg = NaomiConfig::public(role, key, log);
    cfg.relay = relay.map.clone();
    cfg.ca = Some(CaTlsConfig::insecure_skip_verify());
    cfg.relay_only = true;
    cfg.server = server;
    cfg.local = local;
    cfg
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vslink_naomi_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// TCP echo server: records each accepted peer IP, echoes every byte back.
struct Echo {
    peers: Arc<Mutex<Vec<IpAddr>>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Echo {
    fn start(addr: SocketAddr) -> Self {
        let listener =
            TcpListener::bind(addr).unwrap_or_else(|e| panic!("echo server {addr}: {e}"));
        listener.set_nonblocking(true).unwrap();
        let peers: Arc<Mutex<Vec<IpAddr>>> = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let (seen, flag) = (peers.clone(), stop.clone());
        let thread = thread::spawn(move || {
            while !flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut c, peer)) => {
                        seen.lock().unwrap().push(peer.ip());
                        thread::spawn(move || {
                            let mut b = [0u8; 4096];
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
                    Err(_) => break,
                }
            }
        });
        Echo {
            peers,
            stop,
            thread: Some(thread),
        }
    }

    fn wait_peers(&self, want: &[IpAddr]) {
        let start = Instant::now();
        loop {
            let got = self.peers.lock().unwrap().clone();
            if got == want {
                return;
            }
            if start.elapsed() > Duration::from_secs(5) {
                panic!("echo peers {got:?}, wanted {want:?}");
            }
            thread::sleep(Duration::from_millis(10));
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

/// A round trip through the tunnel to `addr`: the echo server must return `payload` unchanged.
fn echo_once(addr: SocketAddr, payload: &[u8]) {
    let mut c = TcpStream::connect(addr).unwrap_or_else(|e| panic!("connect {addr}: {e}"));
    c.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    c.set_write_timeout(Some(Duration::from_secs(10))).unwrap();
    c.write_all(payload).unwrap();
    let mut got = vec![0u8; payload.len()];
    c.read_exact(&mut got)
        .unwrap_or_else(|e| panic!("read echo from {addr}: {e}"));
    assert_eq!(got, payload, "echo from {addr}");
}

/// Acceptance 1: join-side connect to 127.0.0.1:59101 reaches the host-side echo on 59101 as peer 127.0.0.11 (seat
/// 1); a second guest on seat 2 gets 127.0.0.12.
#[test]
fn seats_map_to_guest_addresses_and_forward_to_host_echo() {
    let _lock = lock_fixed_ports();
    let dir = temp_dir("seats");
    let relay = relay();
    let host_server = Ipv4Addr::new(127, 0, 0, 2);
    let echo = Echo::start(SocketAddrV4::new(host_server, 59101).into());

    let (host_log, host_lines) = logger("host");
    let host = naomi::spawn(config(
        &relay,
        Role::Host,
        dir.join("host.key"),
        host_log,
        host_server,
        Ipv4Addr::LOCALHOST,
    ))
    .unwrap();

    let (seat1_log, _seat1_lines) = logger("seat1");
    let seat1 = naomi::spawn(config(
        &relay,
        Role::Join {
            host: host.id,
            seat: 1,
        },
        dir.join("seat1.key"),
        seat1_log,
        Ipv4Addr::LOCALHOST,
        Ipv4Addr::LOCALHOST,
    ))
    .unwrap();
    wait_logged(
        &host_lines,
        &format!("guest {} -> 127.0.0.11", naomi::id_text(&seat1.id)),
    );
    echo_once(
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, 59101).into(),
        b"seat-one",
    );
    echo.wait_peers(&[IpAddr::V4(Ipv4Addr::new(127, 0, 0, 11))]);

    // the second guest on this one PC listens on another loopback address (the first holds 127.0.0.1:59101)
    let seat2_local = Ipv4Addr::new(127, 0, 0, 3);
    let (seat2_log, _seat2_lines) = logger("seat2");
    let seat2 = naomi::spawn(config(
        &relay,
        Role::Join {
            host: host.id,
            seat: 2,
        },
        dir.join("seat2.key"),
        seat2_log,
        Ipv4Addr::LOCALHOST,
        seat2_local,
    ))
    .unwrap();
    wait_logged(
        &host_lines,
        &format!("guest {} -> 127.0.0.12", naomi::id_text(&seat2.id)),
    );
    echo_once(SocketAddrV4::new(seat2_local, 59101).into(), b"seat-two");
    echo.wait_peers(&[
        IpAddr::V4(Ipv4Addr::new(127, 0, 0, 11)),
        IpAddr::V4(Ipv4Addr::new(127, 0, 0, 12)),
    ]);
    wait_logged(&host_lines, "connection lz4:");

    drop((seat1, seat2, host));
    drop(echo);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Acceptance 2: a host-side connect to 127.0.0.11:10703 reaches the guest's echo on 127.0.0.1:10703.
#[test]
fn host_connect_to_guest_10703_reaches_guest_echo() {
    let _lock = lock_fixed_ports();
    let dir = temp_dir("reverse");
    let relay = relay();
    let echo = Echo::start(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 10703).into());

    let (host_log, host_lines) = logger("host");
    let host = naomi::spawn(config(
        &relay,
        Role::Host,
        dir.join("host.key"),
        host_log,
        Ipv4Addr::LOCALHOST,
        Ipv4Addr::LOCALHOST,
    ))
    .unwrap();
    let (join_log, _join_lines) = logger("join");
    let join = naomi::spawn(config(
        &relay,
        Role::Join {
            host: host.id,
            seat: 1,
        },
        dir.join("join.key"),
        join_log,
        Ipv4Addr::LOCALHOST,
        Ipv4Addr::LOCALHOST,
    ))
    .unwrap();
    wait_logged(
        &host_lines,
        &format!("guest {} -> 127.0.0.11", naomi::id_text(&join.id)),
    );

    echo_once(
        SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, 11), 10703).into(),
        b"reverse-stream",
    );
    echo.wait_peers(&[IpAddr::V4(Ipv4Addr::LOCALHOST)]);

    drop((join, host));
    drop(echo);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A connection to 127.0.0.13:10703 with no guest on seat 3 is closed at once and logged, so it cannot fall through
/// to the host's own Flycast on 0.0.0.0:10703.
#[test]
fn empty_seat_10703_connection_is_closed_and_logged() {
    let _lock = lock_fixed_ports();
    let dir = temp_dir("emptyseat");
    let relay = relay();
    let (host_log, host_lines) = logger("host");
    let host = naomi::spawn(config(
        &relay,
        Role::Host,
        dir.join("host.key"),
        host_log,
        Ipv4Addr::LOCALHOST,
        Ipv4Addr::LOCALHOST,
    ))
    .unwrap();

    let mut c = TcpStream::connect(SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, 13), 10703))
        .expect("host listener on empty seat 3");
    c.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut b = [0u8; 1];
    match c.read(&mut b) {
        Ok(0) | Err(_) => {}
        Ok(n) => panic!("empty seat 3 answered {n} byte(s)"),
    }
    wait_logged(&host_lines, "seat 3: no guest, 10703 connection closed");

    drop(host);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A guest endpoint with a fresh key and its connection to the host, no handshake yet.
async fn raw_guest(
    map: &iroh::RelayMap,
    host: iroh::PublicKey,
    url: &iroh::RelayUrl,
) -> (iroh::Endpoint, iroh::endpoint::Connection) {
    let ep = vslink::net::loopback_udp(iroh::Endpoint::builder(iroh::endpoint::presets::Minimal))
        .secret_key(iroh::SecretKey::generate())
        .relay_mode(iroh::RelayMode::Custom(map.clone()))
        .ca_tls_config(CaTlsConfig::insecure_skip_verify())
        .clear_address_lookup()
        .bind()
        .await
        .unwrap();
    ep.online().await;
    let addr = iroh::EndpointAddr::new(host).with_relay_url(url.clone());
    let conn = ep.connect(addr, naomi::ALPN).await.unwrap();
    (ep, conn)
}

/// Acceptance 3: a stream whose 2-byte header names a port outside the list is closed and logged. On the way: a guest
/// that insists on a taken seat is refused.
#[test]
fn a_stream_header_outside_the_list_is_closed_and_logged() {
    let _lock = lock_fixed_ports();
    let dir = temp_dir("badheader");
    let relay = relay();
    let (host_log, host_lines) = logger("host");
    let host = naomi::spawn(config(
        &relay,
        Role::Host,
        dir.join("host.key"),
        host_log,
        Ipv4Addr::LOCALHOST,
        Ipv4Addr::LOCALHOST,
    ))
    .unwrap();

    let pk = iroh::PublicKey::from_bytes(&host.id).unwrap();
    let map = relay.map.clone();
    let url = relay.url.clone();
    let closed = relay.rt.block_on(async move {
        let (ep, conn) = raw_guest(&map, pk, &url).await;
        // seat handshake, seat 1, any other will do
        let (mut hw, mut hr) = conn.open_bi().await.unwrap();
        hw.write_all(&[1u8, 0]).await.unwrap();
        hw.finish().unwrap();
        let mut ack = [0u8; 1];
        hr.read_exact(&mut ack).await.unwrap();
        assert_eq!(ack[0], 1);
        // another guest whose game already runs on seat 1 gets no other seat
        let (other, late) = raw_guest(&map, conn.remote_id(), &url).await;
        let (mut hw, mut hr) = late.open_bi().await.unwrap();
        hw.write_all(&[1u8, 1]).await.unwrap();
        assert!(hr.read_exact(&mut ack).await.is_err());
        match late.closed().await {
            ConnectionError::ApplicationClosed(c) => assert_eq!(&c.reason[..], b"seat in use"),
            e => panic!("{e}"),
        }
        other.close().await;
        // a header outside the list
        let (mut w, mut r) = conn.open_bi().await.unwrap();
        w.write_all(&12345u16.to_le_bytes()).await.unwrap();
        let mut b = [0u8; 1];
        let closed = match tokio::time::timeout(Duration::from_secs(10), r.read(&mut b)).await {
            Ok(Ok(None)) | Ok(Err(_)) => true,
            Ok(Ok(Some(n))) => panic!("host answered {n} byte(s) on a refused stream"),
            Err(_) => false,
        };
        conn.close(0u8.into(), b"bye");
        let _ = ep.close().await;
        closed
    });
    assert!(closed, "the refused stream was not closed within 10 s");
    wait_logged(&host_lines, "stream for port 12345 refused");

    drop(host);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Connections without a seat are counted: the 17th is refused, and one more fits when one leaves. The kinds of stream
/// the tunnel never reads cannot be opened, and a build with the old handshake gets no connection.
#[test]
fn connections_without_a_seat_are_limited() {
    let _lock = lock_fixed_ports();
    let dir = temp_dir("door");
    let relay = relay();
    let (host_log, host_lines) = logger("host");
    let host = naomi::spawn(config(
        &relay,
        Role::Host,
        dir.join("host.key"),
        host_log,
        Ipv4Addr::LOCALHOST,
        Ipv4Addr::LOCALHOST,
    ))
    .unwrap();
    let pk = iroh::PublicKey::from_bytes(&host.id).unwrap();
    relay.rt.block_on(async {
        let (ep, first) = raw_guest(&relay.map, pk, &relay.url).await;
        let uni = tokio::time::timeout(Duration::from_millis(500), first.open_uni()).await;
        assert!(uni.is_err(), "a one-way stream opened");
        let addr = iroh::EndpointAddr::new(pk).with_relay_url(relay.url.clone());
        // a build from before the host gave the seats
        let old = ep.connect(addr.clone(), b"forza-wccf/wccf0506/1").await;
        assert!(old.is_err(), "an old build got a connection");
        let mut open = vec![first];
        for _ in 1..16 {
            open.push(ep.connect(addr.clone(), naomi::ALPN).await.unwrap());
        }
        assert!(ep.connect(addr.clone(), naomi::ALPN).await.is_err());
        open.pop().unwrap().close(0u8.into(), b"bye");
        let end = Instant::now() + Duration::from_secs(10);
        while ep.connect(addr.clone(), naomi::ALPN).await.is_err() {
            assert!(Instant::now() < end, "no place after one left");
        }
        ep.close().await;
    });
    assert!(logged(&host_lines, "16 at the door already"));
    drop(host);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Host seat events: a guest admitted on seat 2 reports `Joined`, and its connection ending reports `Left`.
#[test]
fn host_reports_guest_joined_and_left() {
    use vslink::naomi::SeatEvent;
    let _lock = lock_fixed_ports();
    let dir = temp_dir("seats-events");
    let relay = relay();
    let events: Arc<Mutex<Vec<SeatEvent>>> = Arc::default();
    let (host_log, host_lines) = logger("host");
    let mut host_cfg = config(
        &relay,
        Role::Host,
        dir.join("host.key"),
        host_log,
        Ipv4Addr::LOCALHOST,
        Ipv4Addr::LOCALHOST,
    );
    let seen = events.clone();
    host_cfg.on_seat = Some(Arc::new(move |event| seen.lock().unwrap().push(event)));
    let host = naomi::spawn(host_cfg).unwrap();
    let (join_log, _join_lines) = logger("join");
    let join = naomi::spawn(config(
        &relay,
        Role::Join {
            host: host.id,
            seat: 2,
        },
        dir.join("join.key"),
        join_log,
        Ipv4Addr::LOCALHOST,
        Ipv4Addr::LOCALHOST,
    ))
    .unwrap();
    let wait_event = |want: SeatEvent| {
        let start = Instant::now();
        loop {
            if events.lock().unwrap().contains(&want) {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(15),
                "no {want:?} event in 15 s: {:?}",
                events.lock().unwrap()
            );
            thread::sleep(Duration::from_millis(20));
        }
    };
    wait_event(SeatEvent::Joined { seat: 2 });
    wait_logged(
        &host_lines,
        &format!("guest {} -> 127.0.0.12", naomi::id_text(&join.id)),
    );
    drop(join);
    wait_event(SeatEvent::Left { seat: 2 });
    drop(host);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The host decides the seat. A guest whose wish is taken gets the lowest free seat; a guest that comes again under
/// the same id gets one seat, not two: the host ends its old connection.
#[test]
fn the_host_gives_each_id_one_free_seat() {
    use vslink::naomi::SeatEvent::{Joined, Left};
    let _lock = lock_fixed_ports();
    let dir = temp_dir("free-seat");
    let relay = relay();
    let events: Arc<Mutex<Vec<vslink::naomi::SeatEvent>>> = Arc::default();
    let seen = events.clone();
    let (host_log, host_lines) = logger("host");
    let mut cfg = config(
        &relay,
        Role::Host,
        dir.join("host.key"),
        host_log,
        Ipv4Addr::LOCALHOST,
        Ipv4Addr::LOCALHOST,
    );
    cfg.on_seat = Some(Arc::new(move |event| seen.lock().unwrap().push(event)));
    let host = naomi::spawn(cfg).unwrap();
    let guest = |key: &str, seat, local| {
        let (log, _) = logger(key);
        let role = Role::Join {
            host: host.id,
            seat,
        };
        let local = Ipv4Addr::new(127, 0, 0, local);
        let key_file = dir.join(key);
        let link = naomi::spawn(config(
            &relay,
            role,
            key_file,
            log,
            Ipv4Addr::LOCALHOST,
            local,
        ));
        link.unwrap_or_else(|e| panic!("{key} for seat {seat}: {e}"))
    };
    let first = guest("first.key", 1, 2);
    let second = guest("second.key", 1, 3);
    wait_logged(
        &host_lines,
        &format!("guest {} -> 127.0.0.12", naomi::id_text(&second.id)),
    );

    let again = guest("first.key", 3, 4);
    wait_logged(
        &host_lines,
        &format!("guest {} -> 127.0.0.13", naomi::id_text(&again.id)),
    );
    let events = events.lock().unwrap().clone();
    assert_eq!((first.seat, second.seat, again.seat), (1, 2, 3));
    assert_eq!(
        events,
        [
            Joined { seat: 1 },
            Joined { seat: 2 },
            Left { seat: 1 },
            Joined { seat: 3 },
        ]
    );

    drop((first, second, again, host));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The test delay adds delay only: a one-way stream of 4 KB every 1/60 s arrives whole, in order, about one delay
/// after it was sent. The sender closes while the last delay's worth of chunks is still held: all of them arrive.
#[test]
fn a_delayed_stream_keeps_its_rate_and_loses_nothing_at_close() {
    const CHUNKS: u32 = 120;
    const CHUNK: usize = 4096;
    // each side holds its chunks this long, so both copy directions of the tunnel are on the path
    const SIDE: Duration = Duration::from_millis(400);
    let _lock = lock_fixed_ports();
    let dir = temp_dir("delay");
    let relay = relay();
    let host_server = Ipv4Addr::new(127, 0, 0, 2);
    let sink = TcpListener::bind(SocketAddrV4::new(host_server, 59101)).unwrap();
    let sink = thread::spawn(move || {
        let (mut c, _) = sink.accept().unwrap();
        c.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        let (mut got, mut first, mut b) = (Vec::new(), None, [0u8; CHUNK]);
        loop {
            match c.read(&mut b).expect("sink read") {
                0 => return (got, first.expect("no byte arrived"), Instant::now()),
                n => {
                    first.get_or_insert_with(Instant::now);
                    got.extend_from_slice(&b[..n]);
                }
            }
        }
    });

    let (host_log, host_lines) = logger("host");
    let mut cfg = config(
        &relay,
        Role::Host,
        dir.join("host.key"),
        host_log,
        host_server,
        Ipv4Addr::LOCALHOST,
    );
    cfg.delay = SIDE;
    let host = naomi::spawn(cfg).unwrap();
    let (join_log, _join_lines) = logger("join");
    let role = Role::Join {
        host: host.id,
        seat: 1,
    };
    let mut cfg = config(
        &relay,
        role,
        dir.join("join.key"),
        join_log,
        Ipv4Addr::LOCALHOST,
        Ipv4Addr::LOCALHOST,
    );
    cfg.delay = SIDE;
    let join = naomi::spawn(cfg).unwrap();
    wait_logged(
        &host_lines,
        &format!("guest {} -> 127.0.0.11", naomi::id_text(&join.id)),
    );

    let mut c = TcpStream::connect(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 59101)).unwrap();
    c.set_write_timeout(Some(Duration::from_secs(30))).unwrap();
    let mut sent = Vec::new();
    let start = Instant::now();
    for i in 0..CHUNKS {
        let due = start + Duration::from_secs(1) * i / 60;
        thread::sleep(due.saturating_duration_since(Instant::now()));
        let chunk: Vec<u8> = i.to_le_bytes().into_iter().cycle().take(CHUNK).collect();
        c.write_all(&chunk).unwrap();
        sent.extend(chunk);
    }
    let send_time = start.elapsed();
    drop(c);

    let (got, first, end) = sink.join().unwrap();
    assert_eq!(got.len(), sent.len(), "bytes lost");
    assert!(got == sent, "bytes out of order");
    let (first, total) = (first - start, end - start);
    eprintln!("sent in {send_time:?}, first byte after {first:?}, all after {total:?}");
    assert!(first >= SIDE * 2, "first byte after {first:?}");
    assert!(
        total < send_time + SIDE * 2 + Duration::from_secs(3),
        "sent in {send_time:?}, arrived in {total:?}"
    );

    drop((join, host));
    let _ = std::fs::remove_dir_all(&dir);
}

/// `wccf0506-link id --key FILE` makes the key when missing, prints the same id as [`naomi::own_id`] on one stdout
/// line and exits 0.
#[test]
fn id_command_prints_own_id() {
    let dir = temp_dir("id");
    let key = dir.join("id.key");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_wccf0506-link"))
        .args(["id", "--key"])
        .arg(&key)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "status {:?}, stderr {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let expected = naomi::id_text(&naomi::own_id(&key).unwrap());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 1, "stdout {stdout:?}");
    assert_eq!(stdout.trim_end(), expected);
    assert!(key.exists(), "id created the key");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Acceptance 4 (Windows only): the host's own Flycast may hold 0.0.0.0:10703; can the host still bind
/// 127.0.0.11:10703 without SO_REUSEADDR? The wildcard socket is bound but never listens (a Windows Firewall prompt);
/// that a second wildcard bind fails shows the bind alone holds the port.
#[cfg(windows)]
#[test]
fn windows_binds_guest_address_beside_wildcard_without_reuseaddr() {
    use socket2::{Domain, Protocol, Socket, Type};
    let wildcard = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).unwrap();
    wildcard
        .bind(&SocketAddr::from(([0, 0, 0, 0], 0)).into())
        .unwrap();
    let port = wildcard.local_addr().unwrap().as_socket().unwrap().port();
    let second = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).unwrap();
    assert!(
        second
            .bind(&SocketAddr::from(([0, 0, 0, 0], port)).into())
            .is_err(),
        "0.0.0.0:{port} bound twice"
    );
    let guest = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).unwrap();
    if let Err(e) = guest.bind(&SocketAddr::from(([127, 0, 0, 11], port)).into()) {
        panic!("binding 127.0.0.11:{port} beside 0.0.0.0:{port} without SO_REUSEADDR failed: {e}");
    }
    guest.listen(1).unwrap();
}

/// Windows reverse bind order: the host binds 127.0.0.11:P at startup; then Flycast starts and binds 0.0.0.0:P
/// without SO_REUSEADDR. Only the bind: a wildcard `listen` raises a Windows Firewall prompt.
#[cfg(windows)]
#[test]
fn windows_binds_wildcard_beside_guest_address_without_reuseaddr() {
    use socket2::{Domain, Protocol, Socket, Type};
    let specific = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).unwrap();
    specific
        .bind(&SocketAddr::from(([127, 0, 0, 11], 0)).into())
        .unwrap();
    specific.listen(1).unwrap();
    let port = specific.local_addr().unwrap().as_socket().unwrap().port();
    let wildcard = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).unwrap();
    if let Err(e) = wildcard.bind(&SocketAddr::from(([0, 0, 0, 0], port)).into()) {
        panic!("binding 0.0.0.0:{port} beside 127.0.0.11:{port} without SO_REUSEADDR failed: {e}");
    }
}
