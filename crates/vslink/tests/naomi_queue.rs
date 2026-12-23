//! Queue limit on the 2005-06 tunnel over a simulated line: a TCP proxy in front of the loopback relay limits bytes
//! per second per direction, adds a delay per hop and can stall. The match stand-in sends 7.4 KB numbered,
//! timestamped frames 30 times a second on a non-blocking socket and, like match.exe, skips whole frames while the
//! socket is full but always finishes a frame it began; the payload is about 37 % under lz4.
//!
//! - 60 KB/s: the newest frame the guest gets stays within 2.5 s + round trip after start-up; frames are whole and in
//!   rising order; some are skipped.
//! - 400 ms round trip, no rate limit: all frames after the first 2 s arrive at the full 30 a second.
//! - After a 0.5 s stall, the age returns within 2 s on a line with room (120 KB/s) and stays within the 60 KB/s bound
//!   on a full one.

mod common;

use forza::service::Log;
use iroh::tls::CaTlsConfig;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use vslink::naomi::{self, NaomiConfig, Role};

type Lines = Arc<Mutex<Vec<String>>>;

/// One frame on the wire: number, send time (Unix ms), 7388-byte payload.
const FRAME: usize = 7400;
const HEAD: usize = 12;
const PAYLOAD: usize = FRAME - HEAD;
const PERIOD: Duration = Duration::from_micros(33_333);
/// 30 frames a second: frame 60 starts at 2.0 s.
const AFTER_STARTUP: u32 = 60;
/// The slow line: 60 KB/s per direction.
const SLOW_RATE: u64 = 60_000;
/// A line with room: the match needs about 83 KB/s of it.
const ROOMY_RATE: u64 = 120_000;
/// One-way delay of each relay hop (host -> relay and relay -> guest): 5 ms a hop is 20 ms round trip, 100 ms a hop
/// is 400 ms round trip.
const SMALL_HOP: Duration = Duration::from_millis(5);
const RTT_HOP: Duration = Duration::from_millis(100);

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
    while start.elapsed() < Duration::from_secs(15) {
        if logged(lines, what) {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!(
        "no log line containing {what:?} in 15 s: {:#?}",
        lines.lock().unwrap()
    );
}

/// Holds a dedicated loopback port so the tests that bind the fixed game ports (59101 and 10703) run one at a time.
struct FixedPortLock {
    _l: TcpListener,
}

fn lock_fixed_ports() -> FixedPortLock {
    let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 59499);
    let start = Instant::now();
    loop {
        match TcpListener::bind(addr) {
            Ok(l) => return FixedPortLock { _l: l },
            Err(_) if start.elapsed() < Duration::from_secs(110) => {
                thread::sleep(Duration::from_millis(50));
            }
            Err(e) => panic!("fixed-port test lock {addr}: {e}"),
        }
    }
}

fn temp_dir(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("vslink_naomi_queue_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// Holds the fixed-port lock until every listener the tunnel bound has closed: dropping a [`naomi::NaomiLink`] stops
/// its thread asynchronously, and the next fixed-port test binds 0.0.0.0:59101 at once.
fn wait_tunnel_ports_free() {
    let start = Instant::now();
    let ports: Vec<SocketAddr> = naomi::FORWARD_PORTS
        .iter()
        .map(|&p| SocketAddrV4::new(Ipv4Addr::LOCALHOST, p).into())
        .chain((11..=18).map(|s| SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, s), 10703).into()))
        .collect();
    loop {
        let busy = ports.iter().any(|&a| TcpListener::bind(a).is_err());
        if !busy {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "tunnel ports still bound after 10 s"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

/// A simulated line in front of the relay: a byte rate per direction (`0` = none), a one-way delay per relay hop,
/// and a pause switch.
struct Line {
    rate: AtomicU64,
    delay: Duration,
    paused: AtomicBool,
}

impl Line {
    fn new(rate: u64, delay: Duration) -> Arc<Self> {
        Arc::new(Line {
            rate: AtomicU64::new(rate),
            delay,
            paused: AtomicBool::new(false),
        })
    }

    /// Blocks while the line is stalled; whether it was.
    fn unpaused(&self) -> bool {
        let stalled = self.paused.load(Ordering::Relaxed);
        while self.paused.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(2));
        }
        stalled
    }
}

/// Copies bytes from `src` to `dst` through `line`: each chunk is held `line.delay` (a pipeline, not one chunk at a
/// time), writes are paced to `line.rate` and stop while the line is paused. A bounded channel carries the
/// backpressure to the reader.
fn pump(mut src: TcpStream, mut dst: TcpStream, line: Arc<Line>) {
    let (tx, rx) = std::sync::mpsc::sync_channel::<(Instant, Vec<u8>)>(128);
    let reader_line = line.clone();
    thread::spawn(move || {
        let mut buf = vec![0u8; 2048];
        loop {
            reader_line.unpaused();
            let n = match src.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            if tx.send((Instant::now(), buf[..n].to_vec())).is_err() {
                break;
            }
        }
    });
    let mut next = Instant::now();
    while let Ok((arrival, chunk)) = rx.recv() {
        // `next` may lie in the past: a sleep that overran on a busy PC is made up, the time of a stall is lost
        if line.unpaused() {
            next = Instant::now();
        }
        let n = chunk.len();
        let release = arrival + line.delay;
        let rate = line.rate.load(Ordering::Relaxed);
        let due = if rate > 0 {
            let start = next.max(release);
            next = start + Duration::from_secs_f64(n as f64 / rate as f64);
            start
        } else {
            release
        };
        let now = Instant::now();
        if due > now {
            thread::sleep(due - now);
        }
        if line.unpaused() {
            next = Instant::now();
        }
        if dst.write_all(&chunk).is_err() {
            break;
        }
    }
    let _ = dst.shutdown(std::net::Shutdown::Write);
}

/// A TCP proxy forwarding every connection to `upstream` through `line`; all tunnel traffic crosses it.
struct Proxy {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Proxy {
    fn start(upstream: SocketAddr, line: Arc<Line>) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = thread::spawn(move || {
            while !flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((client, _)) => {
                        // Windows accepted sockets inherit the listener's non-blocking mode
                        client.set_nonblocking(false).unwrap();
                        let Ok(up) = TcpStream::connect(upstream) else {
                            continue;
                        };
                        up.set_nonblocking(false).unwrap();
                        let _ = client.set_nodelay(true);
                        let _ = up.set_nodelay(true);
                        let c2u = (client.try_clone().unwrap(), up.try_clone().unwrap());
                        let u2c = (up, client);
                        let (l1, l2) = (line.clone(), line.clone());
                        thread::spawn(move || pump(c2u.0, c2u.1, l1));
                        thread::spawn(move || pump(u2c.0, u2c.1, l2));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Proxy {
            addr,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Deterministic payload for frame `no`: 37 % pseudo-random bytes unique to the frame, the rest zero. lz4 stores it
/// at about 37 % of the raw size.
fn payload(no: u32, out: &mut [u8]) {
    let random = out.len() * 37 / 100;
    let mut x = 0x9e37_79b9u32 ^ no.wrapping_mul(0x85eb_ca6b);
    for b in &mut out[..random] {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        *b = x as u8;
    }
    out[random..].fill(0);
}

fn frame(no: u32, sent_ms: u64) -> Vec<u8> {
    let mut f = vec![0u8; FRAME];
    f[..4].copy_from_slice(&no.to_le_bytes());
    f[4..HEAD].copy_from_slice(&sent_ms.to_le_bytes());
    payload(no, &mut f[HEAD..]);
    f
}

/// Stand-in match server: sends `frames` numbered, timestamped 7.4 KB frames at 30 a second on a non-blocking socket.
/// While the socket is full at a frame's start it skips that frame; a frame it began is always finished.
struct Match {
    skipped: Arc<Mutex<Vec<u32>>>,
    start_ms: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Match {
    fn start(addr: SocketAddr, frames: u32) -> Self {
        let listener =
            TcpListener::bind(addr).unwrap_or_else(|e| panic!("match stand-in {addr}: {e}"));
        listener.set_nonblocking(true).unwrap();
        let skipped: Arc<Mutex<Vec<u32>>> = Arc::default();
        let start_ms = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (sk, start, flag) = (skipped.clone(), start_ms.clone(), stop.clone());
        let thread = thread::spawn(move || {
            let mut stream = loop {
                if flag.load(Ordering::Relaxed) {
                    return;
                }
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => return,
                }
            };
            stream.set_nonblocking(true).unwrap();
            let mut due = Instant::now();
            for no in 0..frames {
                while Instant::now() < due {
                    if flag.load(Ordering::Relaxed) {
                        return;
                    }
                    thread::sleep((due - Instant::now()).min(Duration::from_millis(5)));
                }
                if flag.load(Ordering::Relaxed) {
                    break;
                }
                if no == 0 {
                    start.store(unix_ms(), Ordering::Relaxed);
                }
                let f = frame(no, unix_ms());
                let mut written = 0;
                loop {
                    match stream.write(&f[written..]) {
                        Ok(n) if n > 0 => {
                            written += n;
                            if written == FRAME {
                                break;
                            }
                        }
                        Ok(_) => break,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            if written == 0 {
                                // socket full before any byte of this frame: skip it whole, as match.exe does
                                sk.lock().unwrap().push(no);
                                break;
                            }
                            // a frame begun is always finished
                            thread::sleep(Duration::from_millis(1));
                        }
                        Err(_) => return,
                    }
                }
                due += PERIOD;
                let now = Instant::now();
                if due < now {
                    due = now + PERIOD;
                }
            }
            thread::sleep(Duration::from_millis(50));
            let _ = stream.shutdown(std::net::Shutdown::Write);
        });
        Match {
            skipped,
            start_ms,
            stop,
            thread: Some(thread),
        }
    }

    fn finish(mut self) -> Vec<u32> {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        self.skipped.lock().unwrap().clone()
    }
}

impl Drop for Match {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[derive(Debug)]
struct Got {
    no: u32,
    sent_ms: u64,
    recv_ms: u64,
}

/// Reads whole frames from the guest's forward socket until the stream ends or `max_wait` passes.
fn read_frames(addr: SocketAddr, max_wait: Duration) -> (Vec<Got>, Vec<String>) {
    let deadline = Instant::now() + max_wait;
    let mut stream = loop {
        match TcpStream::connect(addr) {
            Ok(s) => break s,
            Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            Err(e) => panic!("guest forward socket {addr}: {e}"),
        }
    };
    stream
        .set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    let (mut got, mut errors) = (Vec::new(), Vec::new());
    let (mut buf, mut chunk) = (Vec::new(), vec![0u8; 4096]);
    let mut last: Option<u32> = None;
    loop {
        if Instant::now() >= deadline {
            errors.push(format!("no end of stream within {max_wait:?}"));
            break;
        }
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) => {}
            Err(e) => {
                errors.push(format!("read: {e}"));
                break;
            }
        }
        let mut offset = 0;
        while buf.len() - offset >= FRAME {
            let f = &buf[offset..offset + FRAME];
            offset += FRAME;
            let no = u32::from_le_bytes(f[..4].try_into().unwrap());
            let sent_ms = u64::from_le_bytes(f[4..HEAD].try_into().unwrap());
            let mut want = vec![0u8; PAYLOAD];
            payload(no, &mut want);
            if f[HEAD..] != want[..] {
                errors.push(format!("frame {no}: payload differs"));
            }
            if let Some(prev) = last
                && no <= prev
            {
                errors.push(format!("frame {no} after {prev}: not rising"));
            }
            last = Some(no);
            got.push(Got {
                no,
                sent_ms,
                recv_ms: unix_ms(),
            });
        }
        if offset > 0 {
            buf.drain(..offset);
        }
    }
    (got, errors)
}

fn config(
    map: iroh::RelayMap,
    role: Role,
    key: PathBuf,
    log: Log,
    server: Ipv4Addr,
    local: Ipv4Addr,
) -> NaomiConfig {
    let mut cfg = NaomiConfig::public(role, key, log);
    cfg.relay = map;
    cfg.ca = Some(CaTlsConfig::insecure_skip_verify());
    cfg.relay_only = true;
    cfg.server = server;
    cfg.local = local;
    cfg
}

struct Pair {
    _host: naomi::NaomiLink,
    _join: naomi::NaomiLink,
}

fn spawn_pair(proxy: &Proxy, dir: &Path, host_server: Ipv4Addr) -> Pair {
    let map = common::relay_map_via(proxy.addr);
    let (host_log, host_lines) = logger("host");
    let host = naomi::spawn(config(
        map.clone(),
        Role::Host,
        dir.join("host.key"),
        host_log,
        host_server,
        Ipv4Addr::LOCALHOST,
    ))
    .unwrap();
    let (join_log, _join_lines) = logger("join");
    let join = naomi::spawn(config(
        map,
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
    Pair {
        _host: host,
        _join: join,
    }
}

const HOST_SERVER: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 2);
/// A match port (59000-59008; the host shrinks the socket buffer on these only).
const MATCH_PORT: u16 = 59000;
const GUEST_FORWARD: SocketAddr =
    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, MATCH_PORT));
const MATCH_SERVER: SocketAddr = SocketAddr::V4(SocketAddrV4::new(HOST_SERVER, MATCH_PORT));

fn age_limit(rtt: Duration) -> Duration {
    Duration::from_millis(2500) + rtt + Duration::from_millis(150)
}

/// A 60 KB/s line with a small delay: after the first 2 s the newest frame the guest gets is at most 2.5 s + round
/// trip old, frames are whole and in rising order, and some are skipped. The old code's age keeps growing.
#[test]
fn slow_line_bounds_age_and_skips_whole_frames() {
    let _lock = lock_fixed_ports();
    let dir = temp_dir("slow");
    let relay = common::relay("slow");
    let line = Line::new(SLOW_RATE, SMALL_HOP);
    let proxy = Proxy::start(relay.https, line.clone());
    let rtt = 4 * SMALL_HOP;

    // the stand-in's payload shrinks to about 37 % under lz4 (first frame, empty history)
    let packed = vslink::pack::Packer::default().pack(&frame(0, 0));
    let ratio = packed.len() as f64 / FRAME as f64;
    eprintln!(
        "lz4 frame: {} of {FRAME} bytes ({:.1} %)",
        packed.len(),
        ratio * 100.0
    );
    assert!((0.34..=0.41).contains(&ratio), "payload ratio {ratio:.3}");

    let frames: u32 = 300; // 10 s
    let match_srv = Match::start(MATCH_SERVER, frames);
    let pair = spawn_pair(&proxy, &dir, HOST_SERVER);
    let reader = thread::spawn(move || read_frames(GUEST_FORWARD, Duration::from_secs(25)));
    let (got, errors) = reader.join().unwrap();
    let skipped = match_srv.finish();

    let mut per_second = [0u64; 16];
    let mut max_after = 0u64;
    let mut max_all = 0u64;
    for g in &got {
        let age = g.recv_ms.saturating_sub(g.sent_ms);
        max_all = max_all.max(age);
        if g.no >= AFTER_STARTUP {
            max_after = max_after.max(age);
            let sec = (age / 1000) as usize;
            if sec < per_second.len() {
                per_second[sec] += 1;
            }
        }
    }
    let last_no = got.last().map_or(0, |g| g.no);
    let skipped_after = skipped.iter().filter(|&&n| n >= AFTER_STARTUP).count();
    eprintln!(
        "60 KB/s: {} frames received (last {last_no} of {}); skipped {} (after 2 s {skipped_after}); \
         worst age all {} ms, after 2 s {} ms; limit {} ms",
        got.len(),
        frames - 1,
        skipped.len(),
        max_all,
        max_after,
        age_limit(rtt).as_millis()
    );
    let limit = age_limit(rtt).as_millis() as u64;
    assert!(errors.is_empty(), "errors: {errors:?}");
    assert!(
        got.windows(2).all(|w| w[1].no > w[0].no),
        "frames not in rising order"
    );
    assert!(
        max_after > 0 && max_after <= limit,
        "worst age after 2 s {max_after} ms > {limit} ms (all {max_all} ms); per-second age bins {per_second:?}"
    );
    assert!(
        skipped_after > 0 || got.last().is_some_and(|g| g.no < frames - 1),
        "no frame was skipped on a 60 KB/s line"
    );

    drop(pair);
    wait_tunnel_ports_free();
    let _ = std::fs::remove_dir_all(&dir);
}

/// 400 ms round trip with no rate limit: all frames arrive, none skipped after the first 2 s, at the
/// full 30 a second.
#[test]
fn full_rate_at_400_ms_round_trip() {
    let _lock = lock_fixed_ports();
    let dir = temp_dir("rtt");
    let relay = common::relay("rtt");
    let line = Line::new(0, RTT_HOP);
    let proxy = Proxy::start(relay.https, line.clone());

    let frames: u32 = 180; // 6 s
    let match_srv = Match::start(MATCH_SERVER, frames);
    let pair = spawn_pair(&proxy, &dir, HOST_SERVER);
    let reader = thread::spawn(move || read_frames(GUEST_FORWARD, Duration::from_secs(25)));
    let (got, errors) = reader.join().unwrap();
    let skipped = match_srv.finish();

    let after: Vec<&Got> = got.iter().filter(|g| g.no >= AFTER_STARTUP).collect();
    let skipped_after: Vec<u32> = skipped
        .iter()
        .copied()
        .filter(|&n| n >= AFTER_STARTUP)
        .collect();
    let want: Vec<u32> = (AFTER_STARTUP..frames).collect();
    let nos: Vec<u32> = after.iter().map(|g| g.no).collect();
    let span = after
        .last()
        .zip(after.first())
        .map_or(0, |(l, f)| l.recv_ms.saturating_sub(f.recv_ms));
    let worst_age = after
        .iter()
        .map(|g| g.recv_ms.saturating_sub(g.sent_ms))
        .max()
        .unwrap_or(0);
    eprintln!(
        "400 ms RTT: {} frames received, skipped {} (after 2 s {}); after 2 s: {} frames over {span} ms, \
         worst age {worst_age} ms, expected {}",
        got.len(),
        skipped.len(),
        skipped_after.len(),
        after.len(),
        want.len()
    );
    assert!(errors.is_empty(), "errors: {errors:?}");
    assert!(
        skipped_after.is_empty(),
        "skipped after 2 s: {skipped_after:?}"
    );
    assert_eq!(nos, want, "frames after 2 s not all delivered");
    assert!(
        span >= 3000,
        "frames after 2 s arrived in bursts over {span} ms"
    );

    drop(pair);
    wait_tunnel_ports_free();
    let _ = std::fs::remove_dir_all(&dir);
}

/// After a 0.5 s stall of a line with room, the age is back to normal within 2 s; after one of a 60 KB/s line it stays
/// within the slow-line bound.
#[test]
fn age_recovers_within_two_seconds_after_a_stall() {
    let _lock = lock_fixed_ports();
    let dir = temp_dir("stall");
    let relay = common::relay("stall");
    let line = Line::new(ROOMY_RATE, SMALL_HOP);
    let proxy = Proxy::start(relay.https, line.clone());
    let rtt = 4 * SMALL_HOP;

    let frames: u32 = 375; // 12.5 s
    let match_srv = Match::start(MATCH_SERVER, frames);
    let start_ms = match_srv.start_ms.clone();
    let pair = spawn_pair(&proxy, &dir, HOST_SERVER);
    let reader = thread::spawn(move || read_frames(GUEST_FORWARD, Duration::from_secs(25)));

    let started = Instant::now();
    while start_ms.load(Ordering::Relaxed) == 0 {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "frame start not seen in 10 s"
        );
        thread::sleep(Duration::from_millis(5));
    }
    let t0 = start_ms.load(Ordering::Relaxed);
    let wait_until = |ms: u64| thread::sleep(Duration::from_millis(ms.saturating_sub(unix_ms())));
    // stalls the line for 0.5 s; the Unix ms of the stall and of the resume
    let stall = || {
        let stall_ms = unix_ms();
        line.paused.store(true, Ordering::Relaxed);
        thread::sleep(Duration::from_millis(500));
        let resumed_ms = unix_ms();
        line.paused.store(false, Ordering::Relaxed);
        (stall_ms, resumed_ms)
    };
    wait_until(t0 + 2000);
    let (stall_ms, resumed_ms) = stall();
    wait_until(resumed_ms + 3000);
    let slow_ms = unix_ms();
    line.rate.store(SLOW_RATE, Ordering::Relaxed);
    wait_until(slow_ms + 1500);
    let (_, slow_resumed_ms) = stall();

    let (got, errors) = reader.join().unwrap();
    let skipped = match_srv.finish();

    // the median and worst age of the frames received from `from` until `to`
    let ages = |from: u64, to: u64| {
        let mut v: Vec<u64> = got
            .iter()
            .filter(|g| (from..to).contains(&g.recv_ms))
            .map(|g| g.recv_ms.saturating_sub(g.sent_ms))
            .collect();
        v.sort_unstable();
        assert!(!v.is_empty(), "no frames between {from} and {to}");
        (v[v.len() / 2], v[v.len() - 1])
    };
    let (normal, _) = ages(stall_ms - 1000, stall_ms);
    let (_, peak) = ages(resumed_ms, slow_ms);
    let (settled, _) = ages(resumed_ms + 2000, slow_ms);
    let (slow_settled, slow_worst) = ages(slow_resumed_ms + 2000, u64::MAX);
    let (limit, slow_limit) = (normal + 150, age_limit(rtt).as_millis() as u64);
    eprintln!(
        "stall: {} frames received, skipped {}; 120 KB/s: median before {normal} ms, peak after resume {peak} ms, \
         median after 2 s {settled} ms (limit {limit} ms); 60 KB/s: median after 2 s {slow_settled} ms \
         (limit {slow_limit} ms), worst {slow_worst} ms",
        got.len(),
        skipped.len()
    );
    assert!(errors.is_empty(), "errors: {errors:?}");
    assert!(
        peak > normal + 200,
        "the stall did not raise the age: peak {peak} ms, normal {normal} ms"
    );
    assert!(
        settled <= limit,
        "120 KB/s: median age after 2 s {settled} ms, normal {normal} ms"
    );
    // only the bound: a full line has no spare rate to drain, and the stand-in's OS send buffer sets where it settles
    assert!(
        slow_settled <= slow_limit,
        "60 KB/s: median age after 2 s {slow_settled} ms > {slow_limit} ms"
    );

    drop(pair);
    wait_tunnel_ports_free();
    let _ = std::fs::remove_dir_all(&dir);
}
