//! The match relay (`relay.py`, and 2017-18's `_relay.py`): passes each cabinet's game packets to the other seat over
//! UDP, so every player only talks to the server. Packets (binary, magic `WRL1`):
//! `R seat` (I am seat n), `D to from payload` (a game packet), `P token` (a ping, answered `Q token`); the relay
//! sends `F from ip(4) payload`. A seat not heard from for `forget` is forgotten. A live seat belongs to the IP that
//! holds it (2010-11, A6): a claim from another IP is rejected until the owner is quiet for `forget`. The same IP on a
//! new port takes the seat at once (a router can give the game a new port at kick-off; refused, both games fell back to
//! a CPU match) when it sends game data. Once data has picked a socket, a hello (`R`) from another port neither moves
//! nor refreshes that live route, however long the data pauses: old sockets keep sending hellos, and must not pull
//! the match off the socket that plays.
//! 2017-18's relay has no such rule. In 2017-18 the relay also runs the desync watch (`desync.rs`) on what passes: it
//! only reads and logs.
//! 2017-18 too: when the desk frees a seat whose opponent is still in a match with it, the relay sends that opponent the
//! game's own goodbye from the seat, once (#486): the game then drops to the CPU at once, not after its frame wait.
//!
//! Test switch (never on by default): with `FORZA_RELAY_STALL_FILE` set, a number of milliseconds written to that file
//! makes the relay drop every game packet (`D`) for that long, once; the file is removed when read. A one-PC stand-in
//! for a network stall in the middle of a match (`E:\wccf-builds\stall-tolerance-20261028\LIVE.md`).

use crate::desync::{self, Watch};
use crate::{Edition, FreedSeats, Handle, Log, seat_bit};
use std::collections::BTreeMap;
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const MAGIC: &[u8; 4] = b"WRL1";

/// A freed seat whose game was heard within this may only have lost its desk connection (the Launcher takes the seat
/// again), so its match goes on; an opponent not heard within this is no longer in the match.
const QUIET: Duration = Duration::from_secs(2);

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
    /// The seats the desk freed, when they run together (`forza-server all`).
    pub freed: FreedSeats,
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
            freed: Default::default(),
        }
    }
}

struct Relay {
    cfg: RelayConfig,
    log: Log,
    /// seat -> (address, last heard, last game data from that address)
    seats: BTreeMap<u8, (SocketAddr, Instant, Option<Instant>)>,
    rejects: BTreeMap<u8, u32>,
    /// hellos from another port of a seat's IP, left alone because data picked the seat's socket
    ignored: BTreeMap<u8, u32>,
    /// seat moves to a new address, for the log's limit
    moves: BTreeMap<u8, u32>,
    /// 2017-18: seat -> (opponent, when) of its last frame-sync packet, which a game sends only in a match
    syncs: BTreeMap<u8, (u8, Instant)>,
    /// freed seats not dealt with yet -> when the relay saw them freed
    left: BTreeMap<u8, Instant>,
}

impl Relay {
    /// A seat the desk freed whose opponent still waits for it, as (seat, opponent); each freed seat comes out at most
    /// once. A seat taken again, or whose game plays on without its desk connection, does not come out.
    fn gone(&mut self, now: Instant) -> Option<(u8, u8)> {
        if self.cfg.edition != Edition::E1718 {
            return None;
        }
        let freed = self.cfg.freed.load(Ordering::Relaxed);
        self.left.retain(|s, _| freed & seat_bit(*s) != 0);
        for seat in (1..=8).filter(|s| freed & seat_bit(*s) != 0) {
            let since = *self.left.entry(seat).or_insert(now);
            let last = self.syncs.get(&seat).map(|(_, t)| *t);
            let plays = last.filter(|t| now - *t < QUIET);
            if plays.is_some_and(|t| t < since + QUIET) {
                continue; // its last packets, or a lost desk connection: the next looks tell
            }
            self.left.remove(&seat);
            self.cfg.freed.fetch_and(!seat_bit(seat), Ordering::Relaxed);
            let waits = |(_, (to, t)): &(&u8, &(u8, Instant))| *to == seat && now - *t < QUIET;
            if plays.is_none()
                && let Some((opponent, _)) = self.syncs.iter().find(waits)
            {
                return Some((seat, *opponent));
            }
        }
        None
    }

    /// Records `addr` as where `seat` is (`data`: a game packet, not a hello). False when another IP holds the seat
    /// and was heard within `forget` (2010-11 only).
    fn claim(&mut self, seat: u8, addr: SocketAddr, now: Instant, data: bool) -> bool {
        let known = self.seats.get(&seat).copied();
        if self.cfg.edition == Edition::E1011
            && let Some((a, t, d)) = known
            && now - t <= self.cfg.forget
        {
            let refused = if a.ip() != addr.ip() {
                Some((&mut self.rejects, "rejected"))
            } else if a != addr && !data && d.is_some_and(|d| now - d <= self.cfg.forget) {
                Some((&mut self.ignored, "ignored"))
            } else {
                None
            };
            if let Some((counts, what)) = refused {
                let n = counts.entry(seat).or_default();
                *n += 1;
                if *n == 1 {
                    (self.log)(&format!(
                        "seat {seat}: {what} {} from {}:{}; the seat is at {}:{}, heard {:.3} s ago",
                        if data { "data" } else { "hello" },
                        addr.ip(),
                        addr.port(),
                        a.ip(),
                        a.port(),
                        (now - t).as_secs_f64()
                    ));
                }
                // an ignored hello is the same PC's old socket: the route and its lifetime stay as they are
                return what == "ignored";
            }
        }
        if known.is_none_or(|(a, ..)| a != addr) {
            let n = self.moves.entry(seat).or_default();
            *n += 1;
            // two sockets taking turns on a seat log a few lines per report, not one per packet
            match *n {
                ..=3 => (self.log)(&format!("seat {seat} is at {}:{}", addr.ip(), addr.port())),
                4 => (self.log)(&format!(
                    "seat {seat} keeps moving - its moves are not logged until the next report"
                )),
                _ => {}
            }
        }
        let last_data = if data {
            Some(now)
        } else {
            known
                .filter(|(a, t, _)| *a == addr && now - *t <= self.cfg.forget)
                .and_then(|(.., d)| d)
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
        ignored: BTreeMap::new(),
        moves: BTreeMap::new(),
        syncs: BTreeMap::new(),
        left: BTreeMap::new(),
    };
    let (mut counts, mut drops) = (BTreeMap::<(u8, u8), u32>::new(), BTreeMap::<u8, u32>::new());
    let mut send_errors = BTreeMap::<u8, u32>::new();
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
        if let Some((seat, opponent)) = r.gone(now)
            && let (Some((SocketAddr::V4(src), ..)), Some((target, ..))) =
                (r.seats.get(&seat), r.seats.get(&opponent))
            && let Some(f) = bye(&mut out, seat, src.ip().octets())
        {
            let sent = sock.send_to(f, target);
            (r.log)(&format!(
                "seat {seat} left its match with seat {opponent}: goodbye sent to seat {opponent}{}",
                sent.err()
                    .map_or(String::new(), |e| format!(" - failed: {e}"))
            ));
        }
        if now >= next_report {
            let parts = [
                ("dropped (seat not known)", "->", &drops),
                (
                    "rejected (seat held by another address)",
                    "seat ",
                    &r.rejects,
                ),
                ("ignored hello from another port", "seat ", &r.ignored),
                ("send errors", "->", &send_errors),
            ];
            if !counts.is_empty() || parts.iter().any(|(.., m)| !m.is_empty()) {
                let passed = counts
                    .iter()
                    .map(|((a, b), n)| format!("{a}->{b} {n}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let mut line = format!(
                    "last 30 s: {}",
                    if passed.is_empty() {
                        "nothing passed"
                    } else {
                        &passed
                    }
                );
                for (label, pre, m) in parts.iter().filter(|(.., m)| !m.is_empty()) {
                    let list = m.iter().map(|(b, n)| format!("{pre}{b} {n}"));
                    line += &format!("; {label}: {}", list.collect::<Vec<_>>().join(", "));
                }
                (r.log)(&line);
            }
            (counts, drops, r.rejects, r.ignored, r.moves, send_errors) = Default::default();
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
                if r.cfg.edition == Edition::E1718 && desync::looks_like_sync(payload) {
                    r.syncs.insert(from, (to, now));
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
                    Some(Err(e)) => {
                        let n = send_errors.entry(to).or_default();
                        *n += 1;
                        if *n == 1 {
                            (r.log)(&format!("{from}->{to}: send to {target} failed: {e}"));
                        }
                    }
                    None => *drops.entry(to).or_default() += 1,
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

/// `seat`'s goodbye as the 2017-18 game sends it when it drops a match: its 52-byte header alone, kind 8 (built by
/// `client_Release.exe` `0x4CDCA0` for `0x4C5EC0`, read by `0x4C6270`; header layout in `desync.rs`).
fn bye(out: &mut [u8], seat: u8, ip: [u8; 4]) -> Option<&[u8]> {
    frame(
        out,
        &[
            MAGIC,
            &[b'F', seat],
            &ip,
            &desync::MAGIC,
            &8u32.to_le_bytes(), // the kind, a u16, and 2 zero bytes
            &[0; 4],
            &52u32.to_le_bytes(),
            &[0; 32],
        ],
    )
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
            ignored: BTreeMap::new(),
            moves: BTreeMap::new(),
            syncs: BTreeMap::new(),
            left: BTreeMap::new(),
        };
        (r, lines)
    }

    fn at(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    /// Seat 1 and seat 2 in a match at `t0`, on a 2017-18 relay whose desk frees seats through `cfg.freed`.
    fn in_match(t0: Instant) -> Relay {
        let (mut r, _) = relay(Edition::E1718);
        r.syncs.extend([(1, (2, t0)), (2, (1, t0))]);
        r
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn a_freed_seat_comes_out_once_when_its_opponent_waits() {
        let t0 = Instant::now();
        let mut r = in_match(t0);
        r.cfg.freed.fetch_or(seat_bit(1), Ordering::Relaxed);
        r.syncs.insert(2, (1, t0 + ms(1900)));
        // its last packets may still be on their way
        assert_eq!(r.gone(t0 + ms(100)), None);
        r.syncs.insert(1, (2, t0 + ms(200)));
        assert_eq!(r.gone(t0 + ms(2100)), None);
        assert_eq!(r.gone(t0 + ms(2200)), Some((1, 2)));
        assert_eq!(r.gone(t0 + ms(2201)), None);
        assert_eq!(r.cfg.freed.load(Ordering::Relaxed), 0);
        // freed again (a resent release): the opponent dropped to the CPU and sends no frames any more
        r.cfg.freed.fetch_or(seat_bit(1), Ordering::Relaxed);
        assert_eq!(r.gone(t0 + ms(6000)), None);
        assert_eq!(r.cfg.freed.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_silent_seat_the_desk_still_holds_never_comes_out() {
        let t0 = Instant::now();
        let mut r = in_match(t0);
        for s in 1..60 {
            let now = t0 + Duration::from_secs(s);
            r.syncs.insert(2, (1, now));
            assert_eq!(r.gone(now), None, "{s} s");
        }
    }

    /// The Launcher's desk connection broke and it takes the seat back up to ~23 s later, the match playing on.
    #[test]
    fn a_seat_that_plays_on_without_its_desk_connection_keeps_its_match() {
        let t0 = Instant::now();
        let mut r = in_match(t0);
        r.cfg.freed.fetch_or(seat_bit(1), Ordering::Relaxed);
        let play = |r: &mut Relay, from: u64, to: u64| {
            for i in from..to {
                let now = t0 + ms(i * 100);
                r.syncs.extend([(1, (2, now)), (2, (1, now))]);
                assert_eq!(r.gone(now), None);
            }
        };
        play(&mut r, 0, 30);
        // a stall after that is a stall like any other
        r.syncs.insert(2, (1, t0 + ms(8000)));
        assert_eq!(r.gone(t0 + ms(8000)), None);
        // taken back before the relay decided: nothing is left of the free
        r.cfg.freed.fetch_or(seat_bit(1), Ordering::Relaxed);
        play(&mut r, 81, 90);
        r.cfg.freed.fetch_and(!seat_bit(1), Ordering::Relaxed);
        r.syncs.insert(2, (1, t0 + ms(14_000)));
        assert_eq!(r.gone(t0 + ms(14_000)), None);
        assert!(r.left.is_empty());
    }

    #[test]
    fn a_freed_seat_with_no_match_or_an_opponent_that_moved_on_tells_nobody() {
        let t0 = Instant::now();
        let now = t0 + ms(5000);
        // seat 2 plays seat 3 now; seat 1 had played seat 2; seat 4 never played
        let mut r = in_match(t0);
        r.syncs.extend([(2, (3, now)), (3, (2, now))]);
        r.cfg
            .freed
            .fetch_or(seat_bit(1) | seat_bit(4), Ordering::Relaxed);
        assert_eq!(r.gone(now), None);
        assert_eq!(r.cfg.freed.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn seat_bits() {
        assert_eq!((1..=8).fold(0, |b, s| b | seat_bit(s)), 0xFF);
        assert_eq!((seat_bit(0), seat_bit(1), seat_bit(9)), (0, 1, 0));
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
    }

    /// kit b1eade3: old sockets kept sending hellos while the match socket's data paused for over 5 s; they must not
    /// pull the route to themselves or keep it alive.
    #[test]
    fn an_old_socket_hello_never_moves_or_refreshes_the_route_data_picked() {
        let (mut r, lines) = relay(Edition::E1011);
        let (old, playing) = (at("10.0.0.1:7411"), at("10.0.0.1:17389"));
        let t0 = Instant::now();
        assert!(r.claim(2, old, t0, false));
        assert!(r.claim(2, playing, t0, true));
        for s in [6, 20, 29] {
            assert!(r.claim(2, old, t0 + Duration::from_secs(s), false));
        }
        assert_eq!(r.seats[&2], (playing, t0, Some(t0)));
        assert_eq!(r.ignored[&2], 3);
        let log = lines.lock().unwrap().join("\n");
        assert_eq!(log.matches("ignored hello").count(), 1, "{log}");
        assert!(
            log.contains("seat 2: ignored hello from 10.0.0.1:7411; the seat is at 10.0.0.1:17389"),
            "{log}"
        );
        // the playing socket's data goes on; once the route expires, a hello may take the seat
        assert!(r.claim(2, playing, t0 + Duration::from_secs(29), true));
        assert_eq!(r.seats[&2].0, playing);
        assert!(r.claim(2, old, t0 + Duration::from_secs(60), false));
        assert_eq!(r.seats[&2].0, old);
    }

    /// Review of #470: a socket that played in one match and keeps saying hello must not hold the seat for ever.
    #[test]
    fn game_data_older_than_forget_no_longer_holds_the_route() {
        let (mut r, _) = relay(Edition::E1011);
        let (old, new) = (at("10.0.0.1:7411"), at("10.0.0.1:17389"));
        let t0 = Instant::now();
        assert!(r.claim(2, old, t0, true));
        for s in [10, 20, 30, 40] {
            assert!(r.claim(2, old, t0 + Duration::from_secs(s), false));
        }
        assert!(r.claim(2, new, t0 + Duration::from_secs(41), false));
        assert_eq!(r.seats[&2].0, new);
    }

    #[test]
    fn a_seat_that_keeps_moving_logs_a_few_lines_per_report() {
        let (mut r, lines) = relay(Edition::E1011);
        let t0 = Instant::now();
        for i in 0..10 {
            let port = if i % 2 == 0 { 7411 } else { 17389 };
            let addr = SocketAddr::from(([10, 0, 0, 1], port));
            assert!(r.claim(1, addr, t0 + Duration::from_millis(i), true));
        }
        let log = lines.lock().unwrap().join("\n");
        assert_eq!(log.matches("seat 1 is at").count(), 3, "{log}");
        assert_eq!(log.matches("seat 1 keeps moving").count(), 1, "{log}");
    }

    #[test]
    fn another_ip_is_refused_within_forget_and_takes_the_seat_after() {
        let (mut r, lines) = relay(Edition::E1011);
        let t0 = Instant::now();
        assert!(r.claim(3, at("10.0.0.1:7411"), t0, true));
        let late = t0 + r.cfg.forget;
        assert!(!r.claim(3, at("10.0.0.9:7411"), late, false));
        assert!(!r.claim(3, at("10.0.0.9:7411"), late, true));
        assert_eq!(r.seats[&3].0, at("10.0.0.1:7411"));
        assert_eq!(r.rejects[&3], 2);
        let log = lines.lock().unwrap().join("\n");
        assert_eq!(log.matches("rejected").count(), 1, "{log}");
        assert!(
            log.contains("seat 3: rejected hello from 10.0.0.9:7411"),
            "{log}"
        );
        assert!(r.claim(
            3,
            at("10.0.0.9:7411"),
            late + Duration::from_millis(1),
            false
        ));
        assert_eq!(r.seats[&3].0, at("10.0.0.9:7411"));
    }
}
