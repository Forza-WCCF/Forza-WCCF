//! wccf0506-link: the WCCF 2005-06 satellite tunnel over iroh. `id` prints the endpoint id of a key (making the key
//! if missing), `host` runs the server tree's side and prints its endpoint id once, `join` runs the satellite's side
//! for seat 1-8 and binds the game ports on this PC's loopback. `host` and `join` log to `wccf0506-link.log` beside
//! the key and never depend on stdout or stderr staying open.
//!
//!     wccf0506-link id --key FILE
//!     wccf0506-link host --key FILE [--relay-url URL]
//!     wccf0506-link join --host ID --seat N --key FILE [--relay-url URL]

use forza::service::Log;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use vslink::naomi::{self, NaomiConfig, Role};

static STOP: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
fn on_stop() {
    unsafe extern "C" {
        fn signal(number: i32, handler: extern "C" fn(i32)) -> usize;
    }
    extern "C" fn stop(_: i32) {
        STOP.store(true, Ordering::Relaxed);
    }
    // SAFETY: libc's signal() with a handler that only stores to an atomic
    unsafe {
        signal(2, stop);
        signal(15, stop);
    }
}
#[cfg(not(unix))]
fn on_stop() {}

fn main() -> ExitCode {
    match run(&std::env::args().skip(1).collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            // a closed or missing stderr must not panic the launcher's child
            let _ = writeln!(std::io::stderr().lock(), "wccf0506-link: {e}");
            ExitCode::from(2)
        }
    }
}

fn value<'a>(args: &'a [String], key: &str) -> Option<&'a str> {
    let i = args.iter().position(|a| a == key)?;
    args.get(i + 1).map(String::as_str)
}

fn need<'a>(args: &'a [String], key: &str) -> Result<&'a str, String> {
    value(args, key).ok_or_else(|| format!("{key} is missing"))
}

/// `--seat`: a number 1-8.
fn seat(args: &[String]) -> Result<u8, String> {
    let s = need(args, "--seat")?;
    let n: u8 = s
        .parse()
        .map_err(|_| format!("--seat {s}: not a seat 1-{}", naomi::MAX_GUESTS))?;
    if !(1..=naomi::MAX_GUESTS as u8).contains(&n) {
        return Err(format!("--seat {s}: not a seat 1-{}", naomi::MAX_GUESTS));
    }
    Ok(n)
}

/// `VSLINK_DELAY_MS` (tests only): milliseconds added to the tunnel's round trip, 0-2000; anything else is none.
fn delay_knob(v: Option<&str>) -> Duration {
    let ms = v
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|ms| *ms <= 2000);
    Duration::from_millis(ms.unwrap_or(0))
}

/// Prints one line to stdout; a closed or missing stdout is ignored.
fn print_line(s: &str) {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(s.as_bytes());
    let _ = out.write_all(b"\n");
}

/// The log file next to the key.
fn log_path(key: &Path) -> PathBuf {
    let dir = key
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    dir.join("wccf0506-link.log")
}

/// A line log appended to `wccf0506-link.log` beside the key; write errors are ignored so a full disk cannot stop the
/// tunnel.
fn file_log(key: &Path) -> Result<Log, String> {
    let path = log_path(key);
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("log {}: {e}", path.display()))?;
    let file = Mutex::new(file);
    Ok(Arc::new(move |s: &str| {
        let mut f = file.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = writeln!(f, "{s}");
    }))
}

fn wait_stop() {
    while !STOP.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn run(args: &[String]) -> Result<(), String> {
    let cmd = args.first().map(String::as_str);
    if !matches!(cmd, Some("id" | "host" | "join")) {
        return Err(
            "usage: wccf0506-link id --key FILE | host --key FILE [--relay-url URL] | join --host ID --seat N --key FILE [--relay-url URL]"
                .into(),
        );
    }
    let key = PathBuf::from(need(args, "--key")?);
    let own = naomi::own_id(&key).map_err(|e| format!("{}: {e}", key.display()))?;
    if cmd == Some("id") {
        print_line(&naomi::id_text(&own));
        return Ok(());
    }
    let log = file_log(&key)?;
    let knob = delay_knob(std::env::var("VSLINK_DELAY_MS").ok().as_deref());
    let cfg = |role| -> Result<NaomiConfig, String> {
        let mut c = NaomiConfig::public(role, key.clone(), log.clone());
        if let Some(url) = value(args, "--relay-url") {
            c.set_relay(url, None)?;
        }
        c.delay = knob / 2;
        Ok(c)
    };
    match cmd {
        Some("host") => {
            on_stop();
            let link = naomi::spawn(cfg(Role::Host)?).map_err(|e| format!("the tunnel: {e}"))?;
            print_line(&naomi::id_text(&link.id));
            wait_stop();
            Ok(())
        }
        Some("join") => {
            let host_text = need(args, "--host")?;
            let host = naomi::parse_id(host_text)
                .ok_or_else(|| format!("--host {host_text}: not an endpoint id"))?;
            let seat = seat(args)?;
            on_stop();
            let _link = naomi::spawn(cfg(Role::Join { host, seat })?)
                .map_err(|e| format!("the tunnel: {e}"))?;
            wait_stop();
            Ok(())
        }
        _ => unreachable!("cmd checked above"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delay_knob_takes_only_0_to_2000_ms() {
        assert_eq!(delay_knob(None), Duration::ZERO);
        assert_eq!(delay_knob(Some("0")), Duration::ZERO);
        assert_eq!(delay_knob(Some(" 100 ")), Duration::from_millis(100));
        assert_eq!(delay_knob(Some("2000")), Duration::from_millis(2000));
        assert_eq!(delay_knob(Some("2001")), Duration::ZERO);
        assert_eq!(delay_knob(Some("abc")), Duration::ZERO);
    }

    #[test]
    fn seat_takes_only_1_to_8() {
        let args = |s: &str| vec!["join".to_owned(), "--seat".to_owned(), s.to_owned()];
        assert_eq!(seat(&args("1")), Ok(1));
        assert_eq!(seat(&args("8")), Ok(8));
        assert!(seat(&args("0")).is_err());
        assert!(seat(&args("9")).is_err());
        assert!(seat(&args("x")).is_err());
    }
}
