//! Player load (`#[ignore]`d): how many 2017-18 players one `forza-server all` holds. For N = 8, 32, 128, 512 it
//! starts the built server on loopback with a scratch store and runs N players, each from its own 127.1.x.y address
//! (the game server allows 8 connections per address). A player cards in once (COACH_LIST 271, a new club 279, its
//! first save 277), then every `PERIOD` asks the cup schedule (237), saves (277), reads the save back (275) and lists
//! the lobby on the desk (`LOBBY 2017-18`). That is far above a real cabinet (one save per match, minutes apart), so
//! the numbers are a floor. One line per N: p50/p99 reply time, errors, server RSS and CPU; it stops raising N at the
//! first error or a p99 over 1 s.
//!
//! Run: `cargo test --profile fast -p forza-server --test it -- --ignored players --nocapture`

use crate::gmsvr::{Server, ask, le, req, word};
use socket2::{Domain, Socket, Type};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const STEPS: [usize; 4] = [8, 32, 128, 512];
const PERIOD: Duration = Duration::from_secs(3); // the desk answers one LOBBY per address every 2 s
const LOAD: Duration = Duration::from_secs(20);
const REPLY: Duration = Duration::from_secs(5);

/// Server (RSS KiB, CPU seconds so far).
#[cfg(target_os = "linux")]
fn usage(pid: u32) -> (u64, f64) {
    let st = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let rss = st
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(|v| v.split_whitespace().next()?.parse().ok())
        .unwrap_or(0);
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let f: Vec<&str> = s.rsplit_once(')').unwrap().1.split_whitespace().collect();
    let ticks = f[11].parse::<u64>().unwrap() + f[12].parse::<u64>().unwrap(); // utime + stime
    (rss, ticks as f64 / 100.0)
}

/// Server (RSS KiB, CPU seconds so far).
#[cfg(windows)]
fn usage(pid: u32) -> (u64, f64) {
    let out = Command::new("powershell.exe")
        .args(["-NoProfile", "-Command"])
        .arg(format!(
            "$p = Get-Process -Id {pid}; \"$($p.WorkingSet64) $($p.TotalProcessorTime.TotalSeconds)\""
        ))
        .output()
        .unwrap();
    let s = String::from_utf8_lossy(&out.stdout);
    let mut it = s.split_whitespace();
    let ws: u64 = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    let cpu: f64 = it.next().and_then(|v| v.parse().ok()).unwrap_or(0.0);
    (ws / 1024, cpu)
}

fn free() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

fn connect(from: [u8; 4], to: u16) -> std::io::Result<TcpStream> {
    let s = Socket::new(Domain::IPV4, Type::STREAM, None)?;
    s.bind(&SocketAddr::from((from, 0)).into())?;
    s.connect_timeout(&SocketAddr::from(([127, 0, 0, 1], to)).into(), REPLY)?;
    let c = TcpStream::from(s);
    c.set_read_timeout(Some(REPLY))?;
    Ok(c)
}

/// One player until `end`: its reply times in microseconds and its first error.
fn player(i: usize, gm: u16, desk: u16, end: Instant) -> (Vec<u32>, Option<String>) {
    let ip = [127, 1, (i / 200) as u8, (i % 200 + 1) as u8];
    let aime = 0x1000_0000 + i as u32;
    let mut times = Vec::new();
    let mut timed = |f: &mut dyn FnMut() -> Result<(), String>| {
        let t = Instant::now();
        let r = f();
        times.push(t.elapsed().as_micros() as u32);
        r
    };
    // ask() panics on a broken link or a short reply: that is this player's error
    let call = |c: &mut TcpStream, cmd: u16, p: &[u8], want: u16| match catch_unwind(
        AssertUnwindSafe(|| ask(c, cmd, p)),
    ) {
        Ok((rc, body)) if rc == want => Ok(body),
        Ok((rc, _)) => Err(format!("{cmd} answered {rc}")),
        Err(_) => Err(format!("{cmd}: link broke or timed out")),
    };
    let pkt = |size, rev_at| {
        let mut b = req(size, rev_at);
        le(&mut b, 4, aime);
        b
    };
    let mut run = || -> Result<(), String> {
        let mut c = connect(ip, gm).map_err(|e| format!("connect: {e}"))?;
        let c = &mut c;
        let mut add = pkt(36, 32);
        add[12] = 1;
        let mut a = Vec::new();
        timed(&mut || call(c, 271, &pkt(20, 16), 272).map(drop))?;
        timed(&mut || call(c, 279, &add, 280).map(|b| a = b))?;
        let (coach, card) = (word(&a, 8), word(&a, 12));
        let blk = vec![i as u8; 3072];
        let mut set = pkt(8572, 5940);
        le(&mut set, 8, coach);
        le(&mut set, 12, card);
        set[24] = 1;
        set[28..3100].copy_from_slice(&blk);
        set[3100..3104].copy_from_slice(&[12, 0, 0, 12]);
        let sum = blk.chunks(4).fold(0u32, |s, w| {
            s.wrapping_add(u32::from_le_bytes(w.try_into().unwrap()))
        });
        le(&mut set, 5236, sum);
        let mut get = pkt(32, 28);
        le(&mut get, 8, coach);
        le(&mut get, 12, card);
        let saved = |b: Vec<u8>| match word(&b, 4) {
            0 => Ok(()),
            s => Err(format!("277 status {s}")),
        };
        timed(&mut || call(c, 277, &set, 278).and_then(saved))?;
        while Instant::now() < end {
            let next = Instant::now() + PERIOD;
            timed(&mut || call(c, 237, &pkt(20, 16), 238).map(drop))?;
            timed(&mut || call(c, 277, &set, 278).and_then(saved))?;
            timed(&mut || call(c, 275, &get, 276).map(drop))?;
            timed(&mut || {
                let mut d = connect(ip, desk).map_err(|e| format!("desk: {e}"))?;
                let mut json = String::new();
                d.write_all(b"LOBBY 2017-18\n")
                    .and_then(|()| d.read_to_string(&mut json))
                    .map_err(|e| format!("LOBBY: {e}"))?;
                if json.starts_with('{') {
                    Ok(())
                } else {
                    Err(format!("LOBBY said {:?}", json.trim()))
                }
            })?;
            thread::sleep(next.saturating_duration_since(Instant::now()));
        }
        Ok(())
    };
    let err = run().err();
    (times, err)
}

/// One step: (p50 ms, p99 ms, replies, errors, first error, RSS KiB, CPU % of one core).
fn step(n: usize) -> (f64, f64, usize, usize, Option<String>, u64, f64) {
    let dir = crate::common::scratch(&format!("players_{n}"));
    let (desk, gm, relay) = (free(), free(), free());
    std::fs::create_dir_all(dir.join("logs")).unwrap();
    let srv = Server(
        Command::new(crate::common::server_exe())
            .args([
                "--edition",
                "2017-18",
                "all",
                "--desk-port",
                &desk.to_string(),
            ])
            .args([
                "--relay-port",
                &relay.to_string(),
                "--gmsvr-port",
                &gm.to_string(),
            ])
            .arg("--store")
            .arg(dir.join("srv"))
            .arg("600")
            .arg(dir.join("logs"))
            .env("WCCF_BIND", "127.0.0.1")
            .env_remove("WCCF_CLUB_DB")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let pid = srv.0.id();
    let t = Instant::now();
    while TcpStream::connect(("127.0.0.1", gm)).is_err() {
        assert!(t.elapsed() < Duration::from_secs(10), "no game server");
        thread::sleep(Duration::from_millis(50));
    }
    thread::sleep(Duration::from_secs(1)); // the store opens after the bind
    let (_, cpu0) = usage(pid);
    let t0 = Instant::now();
    let end = t0 + LOAD;
    let players: Vec<_> = (0..n)
        .map(|i| {
            // spread the card-ins over one period, as players arrive
            thread::sleep(PERIOD / n as u32);
            thread::spawn(move || player(i, gm, desk, end))
        })
        .collect();
    thread::sleep(end.saturating_duration_since(Instant::now()));
    let (rss, cpu1) = usage(pid);
    let cpu = (cpu1 - cpu0) / t0.elapsed().as_secs_f64() * 100.0;
    let (mut all, mut errors, mut first) = (Vec::new(), 0, None);
    for p in players {
        let (times, err) = p.join().unwrap();
        all.extend(times);
        if let Some(e) = err {
            errors += 1;
            first.get_or_insert(e);
        }
    }
    drop(srv);
    let _ = std::fs::remove_dir_all(&dir);
    all.sort_unstable();
    let pct = |p: usize| {
        all.get(all.len().saturating_sub(1) * p / 100)
            .map_or(0.0, |&us| f64::from(us) / 1000.0)
    };
    (pct(50), pct(99), all.len(), errors, first, rss, cpu)
}

#[test]
#[ignore = "player load: run explicitly, see the module doc"]
fn players() {
    println!(
        "| players | p50 ms | p99 ms | replies | errors | server RSS MiB | server CPU % of one core | first error |"
    );
    println!("|---|---|---|---|---|---|---|---|");
    for n in STEPS {
        let (p50, p99, replies, errors, first, rss, cpu) = step(n);
        println!(
            "| {n} | {p50:.2} | {p99:.2} | {replies} | {errors} | {:.1} | {cpu:.1} | {} |",
            rss as f64 / 1024.0,
            first.as_deref().unwrap_or("-")
        );
        if errors > 0 || p99 > 1000.0 {
            println!("stopped at {n} players");
            break;
        }
    }
}
