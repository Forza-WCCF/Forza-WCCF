//! The match relay (`relay.py`, and 2017-18's `_relay.py`): passes each cabinet's game packets to the other seat over
//! UDP, so every player only talks to the server. Packets (binary, magic `WRL1`):
//! `R seat` (I am seat n), `D to from payload` (a game packet), `P token` (a ping, answered `Q token`); the relay
//! sends `F from ip(4) payload`. A seat not heard from for `forget` is forgotten. A live seat belongs to the IP that
//! holds it (2010-11, A6): a claim from another IP is rejected until the owner is quiet for `forget`. The same IP on a
//! new port takes the seat at once (a router can give the game a new port at kick-off; refused, both games fell back to
//! a CPU match), except that a hello (`R`) from another port leaves a seat whose game data came within `HELLO_HOLD`
//! where it is: one PC's other socket must not pull the match off the socket that plays.
//! 2017-18's relay has no such rule. In 2017-18 the relay also runs the desync watch (`desync.rs`) on what passes: it
//! only reads and logs.
//!
//! Test switch (never on by default): with `FORZA_RELAY_STALL_FILE` set, a number of milliseconds written to that file
//! makes the relay drop every game packet (`D`) for that long, once; the file is removed when read. A one-PC stand-in
//! for a network stall in the middle of a match (`E:\wccf-builds\stall-tolerance-20261028\LIVE.md`).

use crate::desync::Watch;
use crate::{Edition, Handle, Log};
use std::collections::BTreeMap;
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const MAGIC: &[u8; 4] = b"WRL1";
/// After a seat's last game data, how long a hello from another port of the same IP leaves the seat where it is.
const HELLO_HOLD: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
pub struct RelayConfig {
    pub edition: Edition,
    /// `WCCF_BIND`, default `0.0.0.0`.
    pub bind: String,
    /// `WCCF_RELAY_PORT`, default 20040; 0 = any (tests).
    pub port: u16,
    /// `WCCF_RELAY_FORGET`, default 30 s.
    pub forget: Duration,
    /// How often it logs what passed and forgets quiet seats (the Python: 30 s).
    pub report: Duration,
    /// `FORZA_RELAY_STALL_FILE` (tests only): milliseconds written there drop all game packets that long.
    pub stall_file: Option<PathBuf>,
}

impl RelayConfig {
    pub fn new(edition: Edition) -> Self {
        Self {
            edition,
            bind: "0.0.0.0".into(),
            port: 20040,
            forget: Duration::from_secs(30),
            report: Duration::from_secs(30),
            stall_file: None,
        }
    }
}

struct Relay {
    cfg: RelayConfig,
    log: Log,
    /// seat -> (address, last heard, last game data from that address)
    seats: BTreeMap<u8, (SocketAddr, Instant, Option<Instant>)>,
    rejects: BTreeMap<u8, u32>,
}

impl Relay {
    /// Records `addr` as where `seat` is (`data`: a game packet, not a hello). False when another IP holds the seat
    /// and was heard within `forget` (2010-11 only).
    fn claim(&mut self, seat: u8, addr: SocketAddr, now: Instant, data: bool) -> bool {
        let known = self.seats.get(&seat).copied();
        if self.cfg.edition == Edition::E1011
            && let Some((a, t, d)) = known
            && now - t <= self.cfg.forget
        {
            if a.ip() != addr.ip() {
                *self.rejects.entry(seat).or_default() += 1;
                return false;
            }
            if a != addr && !data && d.is_some_and(|d| now - d <= HELLO_HOLD) {
                // the same PC's other socket: alive, the match stays on the port that plays
                self.seats.insert(seat, (a, now, d));
                return true;
            }
        }
        if known.is_none_or(|(a, ..)| a != addr) {
            (self.log)(&format!("seat {seat} is at {}:{}", addr.ip(), addr.port()));
        }
        let last_data = if data {
            Some(now)
        } else {
            known.filter(|(a, ..)| *a == addr).and_then(|(.., d)| d)
        };
        self.seats.insert(seat, (addr, now, last_data));
        true
    }
}

fn run(cfg: RelayConfig, log: Log, sock: UdpSocket, stop: Arc<AtomicBool>) {
    let mut r = Relay {
        cfg,
        log,
        seats: BTreeMap::new(),
        rejects: BTreeMap::new(),
    };
    let (mut counts, mut drops) = (BTreeMap::<(u8, u8), u32>::new(), BTreeMap::<u8, u32>::new());
    let mut next_report = Instant::now() + r.cfg.report;
    let mut watch = (r.cfg.edition == Edition::E1718).then(Watch::default);
    let (mut stall_until, mut stall_look) = (Instant::now(), Instant::now());
    // no per-datagram allocation: receive and build the outgoing packet in these two stack buffers
    let (mut buf, mut out) = ([0u8; 4200], [0u8; 4208]);
    while !stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        if let Some(w) = watch.as_mut() {
            w.tick(now, &*r.log);
        }
        if now >= next_report {
            if !(counts.is_empty() && drops.is_empty() && r.rejects.is_empty()) {
                let passed = counts
                    .iter()
                    .map(|((a, b), n)| format!("{a}->{b} {n}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let dropped = drops
                    .iter()
                    .map(|(b, n)| format!("->{b} {n}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let rejected = r
                    .rejects
                    .iter()
                    .map(|(b, n)| format!("seat {b} {n}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                (r.log)(&format!(
                    "last 30 s: {}{}{}",
                    if passed.is_empty() {
                        "nothing passed"
                    } else {
                        &passed
                    },
                    if drops.is_empty() {
                        String::new()
                    } else {
                        format!("; dropped (seat not known): {dropped}")
                    },
                    if r.rejects.is_empty() {
                        String::new()
                    } else {
                        format!("; rejected (seat held by another address): {rejected}")
                    }
                ));
            }
            (counts, drops, r.rejects) = Default::default();
            next_report = now + r.cfg.report;
            let quiet: Vec<u8> = r
                .seats
                .iter()
                .filter(|(_, (_, t, _))| now - *t > r.cfg.forget)
                .map(|(s, _)| *s)
                .collect();
            for seat in quiet {
                let Some((a, ..)) = r.seats.remove(&seat) else {
                    continue;
                };
                (r.log)(&format!(
                    "seat {seat} ({}:{}) not heard from for {} s - forgotten",
                    a.ip(),
                    a.port(),
                    r.cfg.forget.as_secs()
                ));
            }
        }
        // errors (a read timeout, or on Windows a "port unreachable" echo or an oversize datagram) are ignored
        let Ok((n, addr)) = sock.recv_from(&mut buf) else {
            continue;
        };
        let (data, now) = (buf.get(..n).unwrap_or_default(), Instant::now());
        if let Some(f) = r.cfg.stall_file.as_ref().filter(|_| now >= stall_look) {
            stall_look = now + Duration::from_millis(100);
            if let Some(ms) = take_stall(f) {
                stall_until = now + Duration::from_millis(ms);
                (r.log)(&format!(
                    "test stall: dropping every game packet for {ms} ms"
                ));
            }
        }
        // MAGIC, the kind, then at least one byte
        let Some((MAGIC, [kind, tail @ ..])) = data.split_first_chunk::<4>() else {
            continue;
        };
        if tail.is_empty() {
            continue;
        }
        match (*kind, tail) {
            (b'P', _) => {
                // a ping from a cabinet's meter: its bytes back, as "Q"
                if n <= 64
                    && let Some(reply) = frame(&mut out, &[MAGIC, b"Q", tail])
                {
                    let _ = sock.send_to(reply, addr);
                }
            }
            (b'R', &[seat, ..]) if (1..=8).contains(&seat) => {
                r.claim(seat, addr, now, false);
            }
            (b'D', &[to, from, ref payload @ ..])
                if (1..=8).contains(&to) && (1..=8).contains(&from) =>
            {
                if now < stall_until {
                    continue; // the test stall
                }
                if !r.claim(from, addr, now, true) {
                    continue; // not this seat's owner: drop the packet
                }
                let target = r
                    .seats
                    .get(&to)
                    .filter(|(_, t, _)| now - *t <= r.cfg.forget);
                let (Some((target, ..)), SocketAddr::V4(src)) = (target, addr) else {
                    *drops.entry(to).or_default() += 1;
                    continue;
                };
                let sent = frame(
                    &mut out,
                    &[MAGIC, &[b'F', from], &src.ip().octets(), payload],
                )
                .map(|f| sock.send_to(f, target));
                match sent {
                    Some(Ok(_)) => *counts.entry((from, to)).or_default() += 1,
                    _ => *drops.entry(to).or_default() += 1,
                }
                // after the send, so the watch never delays a packet
                if let Some(w) = watch.as_mut() {
                    w.packet(from, to, payload, now, &*r.log);
                }
            }
            _ => {}
        }
    }
    (r.log)("match relay: its time is up - stopping");
}

/// `parts` one after another at the start of `out`: the packet to send, or `None` when they do not fit.
fn frame<'a>(out: &'a mut [u8], parts: &[&[u8]]) -> Option<&'a [u8]> {
    let mut at = 0;
    for p in parts {
        out.get_mut(at..at + p.len())?.copy_from_slice(p);
        at += p.len();
    }
    out.get(..at)
}

/// The test stall's milliseconds from `f`, which is removed; `None` while there is no file or no number in it yet.
fn take_stall(f: &Path) -> Option<u64> {
    let ms = std::fs::read_to_string(f).ok()?.trim().parse().ok()?;
    let _ = std::fs::remove_file(f);
    Some(ms)
}

/// Starts the relay. Err(io error) when the port cannot be bound.
pub fn start(cfg: RelayConfig, log: Log) -> io::Result<Handle> {
    let sock = UdpSocket::bind((cfg.bind.as_str(), cfg.port))?;
    sock.set_read_timeout(Some(Duration::from_millis(200)))?;
    let addr = sock.local_addr()?;
    log(&format!("match relay listening on UDP {}", addr.port()));
    let stop = Arc::new(AtomicBool::new(false));
    let t = thread::spawn({
        let stop = stop.clone();
        move || run(cfg, log, sock, stop)
    });
    Ok(Handle::new(addr, stop, false, vec![t], vec![]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn relay(edition: Edition) -> (Relay, Arc<Mutex<Vec<String>>>) {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let sink = lines.clone();
        let r = Relay {
            cfg: RelayConfig::new(edition),
            log: Arc::new(move |m: &str| sink.lock().unwrap().push(m.to_string())),
            seats: BTreeMap::new(),
            rejects: BTreeMap::new(),
        };
        (r, lines)
    }

    fn at(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    /// #467: a hello from one port, then the game data from a new port of the same IP (a router at kick-off). The
    /// old relay refused it until `forget` ran out and both games fell back to a CPU match.
    #[test]
    fn the_same_ip_on_a_new_port_takes_its_seat_at_once() {
        let (mut r, lines) = relay(Edition::E1011);
        let t0 = Instant::now();
        assert!(r.claim(2, at("10.0.0.1:7411"), t0, false));
        let t1 = t0 + Duration::from_millis(400);
        assert!(r.claim(2, at("10.0.0.1:17389"), t1, true));
        assert_eq!(r.seats[&2].0, at("10.0.0.1:17389"));
        assert!(r.rejects.is_empty());
        let log = lines.lock().unwrap().join("\n");
        assert!(log.contains("seat 2 is at 10.0.0.1:17389"), "{log}");
        // a hello from the old port while the match plays leaves the seat on the port that plays
        assert!(r.claim(2, at("10.0.0.1:7411"), t0 + Duration::from_secs(3), false));
        assert_eq!(r.seats[&2].0, at("10.0.0.1:17389"));
        // once the data has been quiet for HELLO_HOLD, a hello may move it again
        assert!(r.claim(
            2,
            at("10.0.0.1:7411"),
            t1 + HELLO_HOLD + Duration::from_secs(1),
            false
        ));
        assert_eq!(r.seats[&2].0, at("10.0.0.1:7411"));
    }

    #[test]
    fn another_ip_is_refused_within_forget_and_takes_the_seat_after() {
        let (mut r, _) = relay(Edition::E1011);
        let t0 = Instant::now();
        assert!(r.claim(3, at("10.0.0.1:7411"), t0, true));
        let late = t0 + r.cfg.forget;
        assert!(!r.claim(3, at("10.0.0.9:7411"), late, false));
        assert!(!r.claim(3, at("10.0.0.9:7411"), late, true));
        assert_eq!(r.seats[&3].0, at("10.0.0.1:7411"));
        assert_eq!(r.rejects[&3], 2);
        assert!(r.claim(
            3,
            at("10.0.0.9:7411"),
            late + Duration::from_millis(1),
            false
        ));
        assert_eq!(r.seats[&3].0, at("10.0.0.9:7411"));
    }
}
