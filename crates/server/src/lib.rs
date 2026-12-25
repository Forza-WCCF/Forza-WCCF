//! The Forza-WCCF online server (step 10, piece I2): the seat desk and the match relay, ported from
//! `server/seat_desk.py` and `relay.py` (and the 2017-18 `_seat_broker.py`, `_relay.py`). Std threads
//! and blocking I/O; builds for Windows and Linux. Ports, timers and paths are parameters of each service's config
//! (the binary fills them from the Python's environment variables); tests bind `127.0.0.1:0`.
// A failure in one relay, desk or room thread drops that packet or connection, never the server: no call that
// can panic (tests may, crates/clippy.toml)
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::unreachable,
    clippy::todo,
    clippy::unimplemented,
    clippy::string_slice
)]

pub mod arcade_room;
pub mod cli;
pub mod desk;
pub mod desync;
pub mod relay;

pub use forza::service::Log;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use time::{OffsetDateTime, UtcOffset};

/// Which edition's clients the server talks to. Only the seat desk and the relay differ (see [`desk::DeskConfig`],
/// [`relay::RelayConfig`]).
pub use forza::Edition;

/// Seats 1-8 as bits 0-7: the desk sets a seat's bit when it frees the seat and clears it when someone takes the seat;
/// the relay clears it once it has dealt with it ([`relay::RelayConfig::freed`]).
pub type FreedSeats = Arc<AtomicU8>;

/// `seat`'s bit in [`FreedSeats`] (0 for a number that is no seat).
pub(crate) fn seat_bit(seat: u8) -> u8 {
    1u8.checked_shl(u32::from(seat).wrapping_sub(1))
        .unwrap_or(0)
}

static OFFSET: OnceLock<UtcOffset> = OnceLock::new();

/// Reads the PC's UTC offset while the process has one thread (Linux refuses it later); call first in `main`.
pub fn init_clock() {
    if let Ok(o) = UtcOffset::current_local_offset() {
        let _ = OFFSET.set(o);
    }
}

/// The PC's clock: [`init_clock`]'s offset, else the OS's for that instant (Windows), else UTC.
pub fn now() -> OffsetDateTime {
    let utc = OffsetDateTime::now_utc();
    let off = OFFSET
        .get()
        .copied()
        .or_else(|| UtcOffset::local_offset_at(utc).ok());
    off.map_or(utc, |o| utc.to_offset(o))
}

/// `YYYY-MM-DD HH:MM:SS` for log lines, `YYYY-MM-DD_HHMMSS` for upload names (`file_name`).
pub fn stamp(t: OffsetDateTime, file_name: bool) -> String {
    let (y, mo, d) = (t.year(), u8::from(t.month()), t.day());
    let (h, mi, s) = (t.hour(), t.minute(), t.second());
    if file_name {
        format!("{y:04}-{mo:02}-{d:02}_{h:02}{mi:02}{s:02}")
    } else {
        format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
    }
}

/// A log file that reaches this size moves to `<name>.1` (replacing the one before), so a log never holds more than
/// about twice this on disk, whatever floods it (systemd's journal keeps its own cap for stdout).
pub const LOG_CAP: u64 = 32 << 20;

/// The server's log: each line stamped, printed, and appended to `file` (opened per line, failures ignored, as the
/// Python's `log()` did), which turns over at [`LOG_CAP`].
pub fn file_log(file: Option<PathBuf>) -> Log {
    capped_log(file, LOG_CAP)
}

fn capped_log(file: Option<PathBuf>, cap: u64) -> Log {
    // one for every log of the process: `all --lan` opens two on seat_broker.txt, and two turning one file over at
    // once would move a 1-line file over the full `.1`
    static ONE: Mutex<()> = Mutex::new(());
    Arc::new(move |msg| {
        let line = format!("{} {msg}", stamp(now(), false));
        let _ = writeln!(std::io::stdout(), "{line}");
        let Some(p) = &file else { return };
        let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
        if std::fs::metadata(p).is_ok_and(|m| m.len() >= cap) {
            let mut old = p.clone().into_os_string();
            old.push(".1");
            let _ = std::fs::rename(p, old);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
        {
            let _ = writeln!(f, "{line}");
        }
    })
}

/// A running service. Dropping it (or [`Handle::stop`]) stops it and joins its threads; connection threads of the
/// TCP services end with their connections.
pub struct Handle {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    tcp: bool,
    threads: Vec<JoinHandle<()>>,
    /// Dropped to wake and end the ticker threads.
    tickers: Vec<mpsc::Sender<()>>,
}

impl Handle {
    pub(crate) fn new(
        addr: SocketAddr,
        stop: Arc<AtomicBool>,
        tcp: bool,
        threads: Vec<JoinHandle<()>>,
        tickers: Vec<mpsc::Sender<()>>,
    ) -> Self {
        Self {
            addr,
            stop,
            tcp,
            threads,
            tickers,
        }
    }

    /// The address the service listens on (the real port when it was asked for port 0).
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn stop(self) {}
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.tickers.clear();
        if self.tcp {
            // wakes the blocking accept
            let mut wake = self.addr;
            if wake.ip().is_unspecified() {
                wake.set_ip(std::net::Ipv4Addr::LOCALHOST.into());
            }
            let _ = TcpStream::connect(wake);
        }
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

/// Ends a connection after our last line. Closing with the PC's bytes still unread makes the OS send a reset, which
/// can discard the answer before the PC reads it (a refusal sent while the upload is still arriving). So: FIN after
/// the answer, then read off what the PC still sends (at most 1 MiB, for [`HANG_UP`] in all) until it hangs up. The
/// total limit matters: a PC that trickles a byte now and then would otherwise keep the thread and socket for good.
pub(crate) fn hang_up(conn: TcpStream) {
    let _ = conn.shutdown(std::net::Shutdown::Write);
    let end = Instant::now() + HANG_UP;
    let mut left = 1usize << 20;
    let mut buf = [0u8; 4096];
    while left > 0 {
        let wait = end.saturating_duration_since(Instant::now());
        if wait.is_zero() || conn.set_read_timeout(Some(wait)).is_err() {
            break;
        }
        match (&conn).read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => left = left.saturating_sub(n),
        }
    }
}

/// How long [`hang_up`] waits in all for the PC to hang up.
pub const HANG_UP: Duration = Duration::from_secs(3);

#[cfg(test)]
mod tests {
    use super::*;

    /// A flood of lines keeps the log and its one older file near the cap, the newest line in the log.
    #[test]
    fn a_log_turns_over_at_its_cap() {
        let dir = std::env::temp_dir().join(format!("forza_log_cap_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("gmsvr.txt");
        let log = capped_log(Some(p.clone()), 1000);
        for i in 0..2000 {
            log(&format!("<- cmd 18 seq {i} status 0 payload 4"));
        }
        let size = |n: &str| std::fs::metadata(dir.join(n)).unwrap().len();
        assert!(size("gmsvr.txt") < 1100 && size("gmsvr.txt.1") < 1100);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        assert!(std::fs::read_to_string(&p).unwrap().contains("seq 1999 "));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Two logs on one file (`all --lan`'s seat_broker.txt) from four threads: each turnover moves a full file to `.1`,
    /// never a short one over it.
    #[test]
    fn two_logs_on_one_file_turn_it_over_once() {
        let dir = std::env::temp_dir().join(format!("forza_log_two_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("seat_broker.txt");
        let (a, b) = (
            capped_log(Some(p.clone()), 1000),
            capped_log(Some(p.clone()), 1000),
        );
        let old = dir.join("seat_broker.txt.1");
        std::thread::scope(|s| {
            for log in [&a, &b, &a, &b] {
                s.spawn(|| {
                    for i in 0..3000 {
                        log(&format!("seat {i}"));
                        if let Ok(m) = std::fs::metadata(&old) {
                            assert!(m.len() >= 1000, "a short .1: {} bytes", m.len());
                        }
                    }
                });
            }
        });
        let _ = std::fs::remove_dir_all(&dir);
    }
}
