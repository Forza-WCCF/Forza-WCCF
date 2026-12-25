//! Replays `rec/relay.jsonl` (recorded against the Python relays by `rec_i2_relay.py`: R and D packets, pings, junk,
//! a stranger's claim of a live seat, forgetting, 2017-18) against `forza_server::relay`, and ports `test_relay.py`'s
//! ownership rule (the recorded `hijack` scenario) with the 30-second report's wording. A seat belongs to an IP, so a
//! stranger binds 127.0.0.2 (the recording's `"ip"`); another port of 127.0.0.1 is the same PC (#467), so in `basic`
//! op 39 (c sends seat 1's data from a new port of 127.0.0.1) now reaches b, as in the later Python relay (op 48).

use crate::common::*;
use forza_server::Edition;
use forza_server::relay::{RelayConfig, start};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// On a busy Windows PC loopback datagrams from different sockets reach the relay out of order, the first datagram a
/// socket sends after a few quiet seconds can vanish, and threads stall for a few hundred ms. So each socket sends a
/// junk datagram (the relay ignores it) before every real one, one packet at a time, and the recorded clock (the
/// `forget` time and the sleeps) is scaled with its ratios kept.
const PAUSE: Duration = Duration::from_millis(10);
const SLOW: f64 = 3.0;
const LATE: Duration = Duration::from_secs(5);

/// Sends one real datagram after a junk one (see above), then pauses.
fn send(s: &std::net::UdpSocket, p: &[u8], to: std::net::SocketAddr) {
    s.send_to(b"x", to).unwrap();
    std::thread::sleep(PAUSE);
    s.send_to(p, to).unwrap();
    std::thread::sleep(PAUSE);
}

/// Waits up to 10 s for a logged line that satisfies `ok`.
fn wait_for(lines: &std::sync::Mutex<Vec<String>>, ok: impl Fn(&str) -> bool) -> String {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let text = lines.lock().unwrap().join("\n");
        if ok(&text) || Instant::now() > end {
            return text;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn config(edition: Edition, forget: f64) -> RelayConfig {
    let mut c = RelayConfig::new(edition);
    c.bind = "127.0.0.1".into();
    c.port = 0;
    c.forget = Duration::from_secs_f64(forget);
    c
}

#[test]
fn the_relay_passes_packets_as_the_python_relay_did() {
    let recs = records("relay");
    assert_eq!(recs.len(), 4);
    for rec in &recs {
        let name = rec["name"].as_str().unwrap();
        let ed = if rec["cfg"]["edition"] == "2017-18" {
            Edition::E1718
        } else {
            Edition::E1011
        };
        let relay = start(
            config(ed, rec["cfg"]["forget"].as_f64().unwrap() * SLOW),
            capture().0,
        )
        .unwrap();
        let mut seats = HashMap::new();
        for (i, op) in rec["ops"].as_array().unwrap().iter().enumerate() {
            let id = op["c"].as_str().unwrap_or("").to_string();
            match op["op"].as_str().unwrap() {
                "uopen" => {
                    let s = match op["ip"].as_str() {
                        Some(ip) => std::net::UdpSocket::bind((ip, 0)).unwrap(),
                        None => udp_client(),
                    };
                    seats.insert(id, s);
                }
                "usend" => send(
                    &seats[&id],
                    &unhex(op["hex"].as_str().unwrap()),
                    relay.addr(),
                ),
                "sleep" => {
                    std::thread::sleep(Duration::from_secs_f64(op["s"].as_f64().unwrap() * SLOW))
                }
                "urecv" => {
                    let s = &seats[&id];
                    let want: Vec<&str> = op["got"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|g| g.as_str().unwrap())
                        .collect();
                    let wait = Duration::from_secs_f64(op["wait"].as_f64().unwrap());
                    let (mut got, mut buf) = (Vec::new(), [0u8; 65536]);
                    // wait up to 5 s for the packets that must come, then `wait` for any that must not
                    loop {
                        let t = if got.len() < want.len() { LATE } else { wait };
                        s.set_read_timeout(Some(t)).unwrap();
                        let Ok(n) = s.recv(&mut buf) else { break };
                        got.push(hex(&buf[..n]));
                    }
                    assert_eq!(got, want, "{name} op {i}: seat {id}");
                }
                other => panic!("{name}: unknown op {other}"),
            }
        }
    }
}

#[test]
fn the_report_says_what_passed_was_dropped_and_rejected() {
    let mut c = config(Edition::E1011, 2.0);
    c.report = Duration::from_secs(1);
    let (log, lines) = capture();
    let relay = start(c, log).unwrap();
    let (a, a2, b) = (udp_client(), udp_client(), udp_client());
    let stranger = std::net::UdpSocket::bind("127.0.0.2:0").unwrap();
    let send = |s: &std::net::UdpSocket, p: &[u8]| send(s, p, relay.addr());
    send(&a, b"WRL1R\x03");
    send(&b, b"WRL1R\x04");
    send(&a, b"WRL1D\x04\x03x");
    send(&a, b"WRL1D\x06\x03x"); // seat 6 unknown: dropped
    send(&a2, b"WRL1R\x03"); // the same IP's other port: data picked a's socket, ignored
    send(&stranger, b"WRL1R\x03"); // seat 3 is live: rejected, twice
    send(&stranger, b"WRL1D\x04\x03x");
    let text = wait_for(&lines, |t| t.contains("last 30 s"));
    assert!(text.contains("seat 3 is at 127.0.0.1:"), "{text}");
    assert!(
        text.contains("last 30 s: 3->4 1; dropped (seat not known): ->6 1; rejected (seat held by another address): seat 3 2; ignored hello from another port: seat 3 1"),
        "{text}"
    );
    // nobody refreshes: both seats are forgotten at the first report after `forget`
    let text = wait_for(&lines, |t| t.contains("forgotten"));
    assert!(
        text.contains("seat 3 (127.0.0.1:") && text.contains("not heard from for 2 s - forgotten"),
        "{text}"
    );
}

/// A hosted 2017-18 arcade (live 2026-10-27): every tunnelled seat reaches the relay from 127.0.0.1, each from its own
/// port. Seats 1 and 2 play; then seats 3 and 4 start a match of their own. Each seat gets only its opponent's
/// packets, all of them, labelled with the opponent's seat, before and after the second match starts.
#[test]
fn two_matches_in_one_arcade_stay_apart() {
    let relay = start(config(Edition::E1718, 30.0), capture().0).unwrap();
    let seats: Vec<_> = (0..4).map(|_| udp_client()).collect();
    let peer = |s: u8| [2, 1, 4, 3][usize::from(s) - 1];
    for (i, s) in seats.iter().enumerate() {
        send(
            s,
            &[b"WRL1R".as_slice(), &[i as u8 + 1]].concat(),
            relay.addr(),
        );
    }
    let mut buf = [0u8; 256];
    for round in 0..40u8 {
        // the second match kicks off at round 20
        let playing: &[u8] = if round < 20 { &[1, 2] } else { &[1, 2, 3, 4] };
        for &s in playing {
            let d = [b"WRL1D".as_slice(), &[peer(s), s, s, round]].concat();
            send(&seats[usize::from(s) - 1], &d, relay.addr());
        }
        for &s in playing {
            let sock = &seats[usize::from(s) - 1];
            sock.set_read_timeout(Some(LATE)).unwrap();
            let n = sock
                .recv(&mut buf)
                .unwrap_or_else(|e| panic!("seat {s} round {round}: {e}"));
            let p = peer(s);
            // F, the sender's seat, its address 127.0.0.1, then its payload (its seat and the round)
            assert_eq!(
                &buf[..n],
                [b"WRL1F".as_slice(), &[p, 127, 0, 0, 1, p, round]].concat(),
                "seat {s} round {round}"
            );
        }
    }
    for (i, s) in seats.iter().enumerate() {
        s.set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        assert!(
            s.recv(&mut buf).is_err(),
            "seat {}: a packet too many",
            i + 1
        );
    }
}

/// A paired seat leaves mid-match (its game window closed, its socket gone): the seat left playing keeps sending to it,
/// which on Windows makes the relay's socket report "port unreachable"; the relay keeps serving the seat that stayed
/// (its echo answered, nothing of its own sent back to it), so the stayer's game sees only silence from the leaver and
/// takes the game's own drop to the CPU (`client_Release.exe` 0x4B1940: TIMEOUT(ON) -> sub_4B1F90). A seat that comes
/// back on a new socket of the same PC plays again at once.
#[test]
fn a_seat_that_leaves_mid_match_leaves_the_other_seat_served() {
    let relay = start(config(Edition::E1718, 30.0), capture().0).unwrap();
    let (leaver, stayer) = (udp_client(), udp_client());
    let mut buf = [0u8; 256];
    let mut recv = |s: &std::net::UdpSocket, t: Duration| {
        s.set_read_timeout(Some(t)).unwrap();
        s.recv(&mut buf).ok().map(|n| buf[..n].to_vec())
    };
    send(&leaver, b"WRL1R\x01", relay.addr());
    send(&stayer, b"WRL1R\x02", relay.addr());
    send(&leaver, b"WRL1D\x02\x01a", relay.addr());
    assert_eq!(recv(&stayer, LATE).unwrap(), b"WRL1F\x01\x7f\x00\x00\x01a");
    drop(leaver);
    for round in 0..30u8 {
        send(
            &stayer,
            &[b"WRL1D\x01\x02".as_slice(), &[round]].concat(),
            relay.addr(),
        );
    }
    send(&stayer, b"WRL1Palive", relay.addr());
    assert_eq!(
        recv(&stayer, LATE).as_deref(),
        Some(b"WRL1Qalive".as_slice()),
        "the relay stopped serving the seat that stayed"
    );
    assert_eq!(
        recv(&stayer, Duration::from_millis(300)),
        None,
        "a packet came back to the stayer"
    );
    let back = udp_client();
    send(&back, b"WRL1D\x02\x01b", relay.addr());
    assert_eq!(recv(&stayer, LATE).unwrap(), b"WRL1F\x01\x7f\x00\x00\x01b");
}

/// A 2017-18 frame-sync datagram (layout in `desync.rs`) carrying frames `f-5..=f` with values from `value`.
fn sync_packet(f: u16, value: impl Fn(u16) -> u32) -> Vec<u8> {
    let mut p = vec![0u8; 520];
    p[..8].copy_from_slice(&[0xF1, 0xC0, 0x80, 0x44, 0xB4, 0x9E, 0xDA, 0x3C]);
    p[8] = 10;
    p[16..20].copy_from_slice(&520u32.to_le_bytes());
    p[54] = 6;
    let newest = i32::from(f) + 100;
    p[56..60].copy_from_slice(&newest.to_le_bytes());
    for k in 0..6 {
        let r = &mut p[64 + k * 76..64 + (k + 1) * 76];
        let g = f + k as u16 - 5;
        r[..4].copy_from_slice(&(newest - 5 + k as i32).to_le_bytes());
        r[8] = 5;
        r[9] = 64;
        r[12..14].copy_from_slice(&g.to_be_bytes());
        r[14..18].copy_from_slice(&value(g).to_be_bytes());
    }
    p
}

/// Takes `seat` on the desk; dropping the connection leaves it.
fn take_seat(desk: &forza_server::Handle, seat: u8) -> std::net::TcpStream {
    use std::io::{Read, Write};
    let mut c = std::net::TcpStream::connect(desk.addr()).unwrap();
    c.write_all(format!("WANT SEAT {seat}\n").as_bytes())
        .unwrap();
    let mut b = [0u8; 64];
    let n = c.read(&mut b).unwrap();
    assert!(b[..n].starts_with(format!("SEAT {seat}").as_bytes()));
    c
}

/// A desk and a relay that run together, as `forza-server all` starts them.
fn desk_and_relay(
    edition: Edition,
    log: forza_server::Log,
) -> (forza_server::Handle, forza_server::Handle) {
    let mut d = forza_server::desk::DeskConfig::new(edition);
    d.bind = "127.0.0.1".into();
    d.port = 0;
    let mut r = config(edition, 30.0);
    r.freed = d.freed.clone();
    let desk = forza_server::desk::start(d, log.clone()).unwrap();
    (desk, start(r, log).unwrap())
}

/// `seat` sends `peer` one frame-sync packet.
fn sync(s: &std::net::UdpSocket, seat: u8, peer: u8, f: u16, relay: std::net::SocketAddr) {
    let d = [
        b"WRL1D".as_slice(),
        &[peer, seat],
        &sync_packet(f, u32::from),
    ]
    .concat();
    send(s, &d, relay);
}

/// What `s` received from the relay until it was quiet for 100 ms, without the frame-sync packets.
fn not_syncs(s: &std::net::UdpSocket) -> Vec<Vec<u8>> {
    s.set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let mut buf = [0u8; 600];
    std::iter::from_fn(|| s.recv(&mut buf).ok().map(|n| buf[..n].to_vec()))
        .filter(|p| p.len() != 10 + 520)
        .collect()
}

/// The game's goodbye from `seat` at 127.0.0.1, byte for byte (`client_Release.exe` 0x4CDCA0: kind 8, 52 bytes).
fn goodbye(seat: u8) -> Vec<u8> {
    let head = "f1c08044b49eda3c080000000000000034000000";
    [
        b"WRL1F".as_slice(),
        &[seat, 127, 0, 0, 1],
        &unhex(head),
        &[0; 32],
    ]
    .concat()
}

/// #486: seat 1 leaves mid-match. Its opponent's game keeps asking for the missing frame for up to ~18 s; the desk
/// freeing the seat makes the relay send it seat 1's goodbye, once. Silence alone, with the seat held, sends none. Then
/// the seat is taken again and a new match starts: no goodbye left over.
#[test]
fn a_seat_that_leaves_the_desk_mid_match_says_goodbye_to_its_opponent_once() {
    let (log, lines) = capture();
    let (desk, relay) = desk_and_relay(Edition::E1718, log);
    let (lease, _lease2) = (take_seat(&desk, 1), take_seat(&desk, 2));
    let (one, two) = (udp_client(), udp_client());
    // seat 2 waits: its game sends the same frame again and again
    let wait = |rounds: u16| -> Vec<Vec<u8>> {
        (0..rounds)
            .flat_map(|_| {
                sync(&two, 2, 1, 20, relay.addr());
                not_syncs(&two)
            })
            .collect()
    };
    for f in 10..20 {
        sync(&one, 1, 2, f, relay.addr());
        sync(&two, 2, 1, f, relay.addr());
    }
    assert!(not_syncs(&two).is_empty());
    // a stall of over 3 s: both seats held
    assert!(wait(30).is_empty(), "a goodbye on silence");
    sync(&one, 1, 2, 20, relay.addr());
    // seat 1 leaves
    drop(lease);
    assert_eq!(wait(40), [goodbye(1)]);
    let text = lines.lock().unwrap().join("\n");
    assert!(
        text.contains("seat 1 left its match with seat 2: goodbye sent to seat 2"),
        "{text}"
    );
    // a new match on the seat
    let _lease = take_seat(&desk, 1);
    let back = udp_client();
    for f in 10..40 {
        sync(&back, 1, 2, f, relay.addr());
        sync(&two, 2, 1, f, relay.addr());
        assert!(not_syncs(&two).is_empty(), "a stale goodbye");
    }
}

/// 2010-11 keeps its own way: the same exit sends the opponent nothing.
#[test]
fn a_2010_11_seat_that_leaves_sends_no_goodbye() {
    let (desk, relay) = desk_and_relay(Edition::E1011, capture().0);
    let lease = take_seat(&desk, 1);
    let (one, two) = (udp_client(), udp_client());
    sync(&two, 2, 1, 10, relay.addr());
    sync(&one, 1, 2, 10, relay.addr());
    two.set_read_timeout(Some(LATE)).unwrap();
    let mut buf = [0u8; 600];
    assert_eq!(two.recv(&mut buf).unwrap(), 530, "traffic passes");
    drop(lease);
    for _ in 0..30 {
        sync(&two, 2, 1, 11, relay.addr());
        assert!(not_syncs(&two).is_empty());
    }
}

#[test]
fn the_desync_watch_logs_the_first_differing_frame_and_passes_every_packet() {
    let (log, lines) = capture();
    let relay = start(config(Edition::E1718, 30.0), log).unwrap();
    let seats: Vec<_> = (0..2).map(|_| udp_client()).collect();
    for (i, s) in seats.iter().enumerate() {
        send(
            s,
            &[b"WRL1R".as_slice(), &[i as u8 + 1]].concat(),
            relay.addr(),
        );
    }
    let mut buf = [0u8; 600];
    for f in (10..60u16).step_by(4) {
        for (s, peer) in [(1u8, 2u8), (2, 1)] {
            // seat 2's engine draws a different number from frame 40 on
            let p = sync_packet(f, |g| {
                u32::from(g) ^ if s == 2 && g >= 40 { 0x100 } else { 0 }
            });
            let d = [b"WRL1D".as_slice(), &[peer, s], &p].concat();
            send(&seats[usize::from(s) - 1], &d, relay.addr());
            let sock = &seats[usize::from(peer) - 1];
            sock.set_read_timeout(Some(LATE)).unwrap();
            let n = sock.recv(&mut buf).unwrap();
            assert_eq!(
                &buf[10..n],
                &p[..],
                "frame {f} seat {s}: the packet passes unchanged"
            );
        }
    }
    let text = wait_for(&lines, |t| t.contains("differs"));
    assert!(text.contains("desync watch: seats 1-2\n"), "{text}");
    assert!(
        text.contains(
            "desync watch: seats 1-2 frame 40 differs: seat 2 0x00000128, seat 1 0x00000028"
        ),
        "{text}"
    );
    assert_eq!(text.matches("differs").count(), 1, "{text}");
}

#[test]
fn the_test_stall_drops_game_packets_for_its_time() {
    let file = std::env::temp_dir().join(format!("relay_stall_{}.txt", std::process::id()));
    let mut c = config(Edition::E1718, 30.0);
    c.stall_file = Some(file.clone());
    let relay = start(c, capture().0).unwrap();
    let (a, b) = (udp_client(), udp_client());
    send(&a, b"WRL1R\x01", relay.addr());
    send(&b, b"WRL1R\x02", relay.addr());
    b.set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    let mut buf = [0u8; 64];
    let mut passes = |round: u8| {
        send(
            &a,
            &[b"WRL1D\x02\x01".as_slice(), &[round]].concat(),
            relay.addr(),
        );
        b.recv(&mut buf).is_ok_and(|n| buf[n - 1] == round)
    };
    assert!(passes(0));
    std::fs::write(&file, "1500").unwrap();
    std::thread::sleep(Duration::from_millis(150)); // the relay looks every 100 ms, when a packet comes
    assert!(!passes(1) && !passes(2), "a game packet passed the stall");
    assert!(!file.exists(), "the stall file is read once");
    std::thread::sleep(Duration::from_millis(1500));
    assert!(passes(3));
}

/// Two `forza-server relay` processes on port 0 side by side (two worktrees' checks at once, as xtask's panel self-test
/// starts one): each says the port it bound on its "listening on UDP" line, the ports differ, and each answers a ping.
#[test]
fn two_relays_on_port_0_run_side_by_side() {
    use std::io::BufRead;
    use std::process::{Child, Command, Stdio};
    // kills the relay on drop, including when an assert below fails (1.100's `mem::DropGuard`; the release toolchain is
    // 1.99.0)
    struct Kill(Child);
    impl Drop for Kill {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let start = || {
        let mut c = Command::new(server_exe())
            .args(["relay", "30"])
            .env("WCCF_RELAY_PORT", "0")
            .env("WCCF_BIND", "127.0.0.1")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut lines = std::io::BufReader::new(c.stdout.take().unwrap()).lines();
        let port: u16 = lines
            .find_map(|l| {
                l.ok()?
                    .split("listening on UDP ")
                    .nth(1)?
                    .trim()
                    .parse()
                    .ok()
            })
            .expect("a \"listening on UDP <port>\" line");
        (Kill(c), port)
    };
    let ((_a, pa), (_b, pb)) = (start(), start());
    assert_ne!(pa, pb);
    let s = udp_client();
    s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    for port in [pa, pb] {
        let to: std::net::SocketAddr = ([127, 0, 0, 1], port).into();
        let mut buf = [0u8; 64];
        // a busy PC can lose the first datagram (see `send`): a few tries
        let n = (0..5)
            .find_map(|_| {
                send(&s, b"WRL1Ptoken", to);
                s.recv_from(&mut buf).ok().filter(|(_, from)| *from == to)
            })
            .map(|(n, _)| n);
        assert_eq!(
            n.map(|n| &buf[..n]),
            Some(&b"WRL1Qtoken"[..]),
            "relay on {port}"
        );
    }
}
