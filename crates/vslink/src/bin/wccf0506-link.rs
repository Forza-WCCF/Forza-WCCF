//! wccf0506-link: the WCCF 2005-06 satellite tunnel over iroh, and the online game server's host/join setup for the
//! Hub (`--game`).
//!
//!     wccf0506-link id --key FILE
//!     wccf0506-link host --key FILE [--relay-url URL]
//!     wccf0506-link join --host ID --seat N --key FILE [--relay-url URL]
//!     wccf0506-link host --game DIR --players N --key FILE [--relay-url URL]
//!     wccf0506-link join --game DIR --host ID --seat N --key FILE [--relay-url URL]
//!
//! `id` prints the endpoint id of a key (making the key if missing). Without `--game`, `host` runs the server tree's
//! side and prints its endpoint id once, `join` runs the satellite's side for seat 1-8 and binds the game ports on
//! this PC's loopback; both log to `wccf0506-link.log` beside the key, wait for a stop signal and never read stdin.
//!
//! With `--game`, stdout is one JSON object per line and closing stdin stops everything the program started:
//!
//!     host: makes DIR\online\server\ from DIR\wccf\, starts the tunnel and `wccfd.exe start` (hidden, in a
//!           kill-on-close job with control.exe and match.exe), writes DIR\data\wccf420e.zip.eeprom when missing, and
//!           prints `{"event":"ready","node":10,"server":"127.0.0.1"}` once control.exe listens on 59101 (60 s limit).
//!     join: writes the EEPROM when missing, starts the tunnel, prints
//!           `{"event":"ready","node":11,"server":"127.0.0.1"}` (node 10 + seat); starts no server.
//!     both: `{"event":"guest","seat":N,"state":"joined"|"left"}` on a host as guests take and leave seats,
//!           `{"event":"stopped"}` after a normal stop (exit 0), and
//!           `{"event":"error","code":"...","message":"..."}` (exit 2) with codes `usage`, `missing_file`,
//!           `already_running`, `config`, `io`, `tunnel`, `seat_taken`, `host_unreachable`, `server_start`.
//!
//! If this program is killed, Windows closes the job and ends the server program and its children.

use forza::service::Log;
use serde_json::json;
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use vslink::naomi::{self, NaomiConfig, Role, SeatEvent};
use vslink::naomi_host::{self, Job, PrepareError};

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
    let _ = out.flush();
}

fn print_event(event: serde_json::Value) {
    print_line(&event.to_string());
}

/// Prints an error event (stdout) and returns its message for the stderr line and exit code 2.
fn game_error(code: &str, message: impl Into<String>) -> String {
    let message = message.into();
    print_event(json!({"event": "error", "code": code, "message": &message}));
    message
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

/// With `--game`: sets [`STOP`] when stdin reaches end-of-file (the Hub closed it or died).
fn stop_on_stdin_eof() {
    std::thread::spawn(|| {
        let mut input = std::io::stdin().lock();
        let mut buf = [0u8; 256];
        loop {
            match input.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
        STOP.store(true, Ordering::Relaxed);
    });
}

/// Host seat events as JSON lines for the Hub.
fn seat_hook() -> naomi::SeatHook {
    Arc::new(|event: SeatEvent| {
        let (seat, state) = match event {
            SeatEvent::Joined { seat } => (seat, "joined"),
            SeatEvent::Left { seat } => (seat, "left"),
        };
        print_event(json!({"event": "guest", "seat": seat, "state": state}));
    })
}

/// The error code for a failed join tunnel start.
fn tunnel_error_code(message: &str) -> &'static str {
    if message.contains("seat in use") {
        "seat_taken"
    } else if message.contains("did not answer") || message.contains("refused seat") {
        "host_unreachable"
    } else {
        "tunnel"
    }
}

fn host_game(args: &[String]) -> Result<(), String> {
    on_stop();
    let key = PathBuf::from(need(args, "--key").map_err(|e| game_error("usage", e))?);
    let game = PathBuf::from(
        value(args, "--game").ok_or_else(|| game_error("usage", "--game DIR is missing"))?,
    );
    let players = match need(args, "--players") {
        Ok(text) => match text.parse::<u8>() {
            Ok(n) if (2..=9).contains(&n) => n,
            _ => return Err(game_error("usage", format!("--players {text}: not 2-9"))),
        },
        Err(e) => return Err(game_error("usage", e)),
    };
    if !game.is_dir() {
        return Err(game_error(
            "missing_file",
            format!("{}: game folder missing", game.display()),
        ));
    }
    if let Some(path) = naomi_host::missing_server_file(&game) {
        return Err(game_error(
            "missing_file",
            format!("{}: missing", path.display()),
        ));
    }
    if let Some(procs) = naomi_host::running_server_process() {
        return Err(game_error(
            "already_running",
            format!("a WCCF 2005-06 server already runs: {procs}"),
        ));
    }
    stop_on_stdin_eof();
    if let Err(e) = naomi_host::ensure_eeprom(&game) {
        return Err(game_error(
            "io",
            format!(
                "{}: {e}",
                game.join("data").join(naomi_host::EEPROM_FILE).display()
            ),
        ));
    }
    naomi::own_id(&key).map_err(|e| game_error("io", format!("{}: {e}", key.display())))?;
    let log = file_log(&key).map_err(|e| game_error("io", e))?;
    let server = match naomi_host::prepare_server(&game, players) {
        Ok(server) => server,
        Err(e) => {
            let code = match &e {
                PrepareError::Missing(_) => "missing_file",
                PrepareError::Config(_) => "config",
                PrepareError::Io(_) => "io",
            };
            return Err(game_error(code, e.to_string()));
        }
    };
    let mut cfg = NaomiConfig::public(Role::Host, key, log);
    if let Some(url) = value(args, "--relay-url") {
        cfg.set_relay(url, None)
            .map_err(|e| game_error("usage", e))?;
    }
    cfg.delay = delay_knob(std::env::var("VSLINK_DELAY_MS").ok().as_deref()) / 2;
    cfg.on_seat = Some(seat_hook());
    let link = naomi::spawn(cfg).map_err(|e| game_error("tunnel", format!("the tunnel: {e}")))?;
    let job = Job::new().map_err(|e| game_error("server_start", format!("the job: {e}")))?;
    let wccfd = server.join("wccfd.exe");
    let mut command = Command::new(&wccfd);
    command
        .arg("start")
        .current_dir(&server)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = job
        .spawn(&mut command)
        .map_err(|e| game_error("server_start", format!("{}: {e}", wccfd.display())))?;
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if STOP.load(Ordering::Relaxed) {
            drop(child);
            drop(job);
            drop(link);
            print_event(json!({"event": "stopped"}));
            return Ok(());
        }
        if let Ok(Some(status)) = child.try_wait() {
            drop(job);
            drop(link);
            return Err(game_error(
                "server_start",
                format!(
                    "wccfd exited before control.exe listened on {} ({status})",
                    naomi_host::CONTROL_PORT
                ),
            ));
        }
        if naomi_host::control_listening() {
            break;
        }
        if Instant::now() >= deadline {
            drop(job);
            drop(link);
            return Err(game_error(
                "server_start",
                format!(
                    "control.exe did not listen on {} within 60 s",
                    naomi_host::CONTROL_PORT
                ),
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    print_event(json!({"event": "ready", "node": 10, "server": "127.0.0.1"}));
    wait_stop();
    drop(child);
    drop(job);
    drop(link);
    print_event(json!({"event": "stopped"}));
    Ok(())
}

fn join_game(args: &[String]) -> Result<(), String> {
    on_stop();
    let key = PathBuf::from(need(args, "--key").map_err(|e| game_error("usage", e))?);
    let game = PathBuf::from(
        value(args, "--game").ok_or_else(|| game_error("usage", "--game DIR is missing"))?,
    );
    let host_text = need(args, "--host").map_err(|e| game_error("usage", e))?;
    let host = naomi::parse_id(host_text)
        .ok_or_else(|| game_error("usage", format!("--host {host_text}: not an endpoint id")))?;
    let seat = seat(args).map_err(|e| game_error("usage", e))?;
    if !game.is_dir() {
        return Err(game_error(
            "missing_file",
            format!("{}: game folder missing", game.display()),
        ));
    }
    if let Some(procs) = naomi_host::running_server_process() {
        return Err(game_error(
            "already_running",
            format!("a WCCF 2005-06 server already runs: {procs}"),
        ));
    }
    stop_on_stdin_eof();
    if let Err(e) = naomi_host::ensure_eeprom(&game) {
        return Err(game_error(
            "io",
            format!(
                "{}: {e}",
                game.join("data").join(naomi_host::EEPROM_FILE).display()
            ),
        ));
    }
    naomi::own_id(&key).map_err(|e| game_error("io", format!("{}: {e}", key.display())))?;
    let log = file_log(&key).map_err(|e| game_error("io", e))?;
    let mut cfg = NaomiConfig::public(Role::Join { host, seat }, key, log);
    if let Some(url) = value(args, "--relay-url") {
        cfg.set_relay(url, None)
            .map_err(|e| game_error("usage", e))?;
    }
    cfg.delay = delay_knob(std::env::var("VSLINK_DELAY_MS").ok().as_deref()) / 2;
    let link = match naomi::spawn(cfg) {
        Ok(link) => link,
        Err(e) => {
            let message = format!("the tunnel: {e}");
            let code = tunnel_error_code(&message);
            return Err(game_error(code, message));
        }
    };
    if STOP.load(Ordering::Relaxed) {
        drop(link);
        print_event(json!({"event": "stopped"}));
        return Ok(());
    }
    print_event(json!({"event": "ready", "node": 10 + seat, "server": "127.0.0.1"}));
    wait_stop();
    drop(link);
    print_event(json!({"event": "stopped"}));
    Ok(())
}

fn run(args: &[String]) -> Result<(), String> {
    let cmd = args.first().map(String::as_str);
    if !matches!(cmd, Some("id" | "host" | "join")) {
        return Err(
            "usage: wccf0506-link id --key FILE | host --key FILE [--game DIR --players N] [--relay-url URL] | join --host ID --seat N --key FILE [--game DIR] [--relay-url URL]"
                .into(),
        );
    }
    let has_game = args.iter().any(|a| a == "--game");
    match cmd {
        Some("host") if has_game => return host_game(args),
        Some("join") if has_game => return join_game(args),
        _ => {}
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

    #[test]
    fn tunnel_errors_map_to_fixed_codes() {
        assert_eq!(
            tunnel_error_code(
                "the tunnel: the host abc did not answer: the host refused seat 1: seat in use"
            ),
            "seat_taken"
        );
        assert_eq!(
            tunnel_error_code("the tunnel: the host abc did not answer: no answer in 20 s"),
            "host_unreachable"
        );
        assert_eq!(
            tunnel_error_code("the tunnel: the host refused seat 1: bad seat"),
            "host_unreachable"
        );
        assert_eq!(tunnel_error_code("the tunnel: key missing"), "tunnel");
    }
}
