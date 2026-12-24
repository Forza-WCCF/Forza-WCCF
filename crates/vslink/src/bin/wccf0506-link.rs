//! wccf0506-link: the WCCF 2005-06 satellite tunnel over iroh, the room list, and the online game server's host/join
//! setup for the Hub (`--game`).
//!
//!     wccf0506-link id --key FILE
//!     wccf0506-link rooms [--lobby HOST:PORT]
//!     wccf0506-link host --key FILE [--relay-url URL]
//!     wccf0506-link join --host ID --seat N --key FILE [--relay-url URL]
//!     wccf0506-link host --game DIR --players N --key FILE [--name NAME] [--public] [--lobby HOST:PORT] [--relay-url URL] [--relay-ca FILE]
//!     wccf0506-link join --game DIR (--room ID | --code CODE) --key FILE [--lobby HOST:PORT] [--relay-url URL] [--relay-ca FILE]
//!     wccf0506-link join --game DIR --host ID --seat N --key FILE [--relay-url URL] [--relay-ca FILE]
//!
//! `id` prints the endpoint id of a key (making the key if missing). Without `--game`, `host` runs the server tree's
//! side and prints its endpoint id once, `join` runs the satellite's side for seat 1-8 and binds the game ports on
//! this PC's loopback; both log to `wccf0506-link.log` beside the key, wait for a stop signal and never read stdin.
//! `--host ID --seat N` with `--game` only works against a host that runs without a room (no `--room`/`--code`).
//! `rooms` prints the public 2005-06 rooms on the lobby (default [`room::DEFAULT_LOBBY`]) as one JSON line.
//!
//! With `--game`, stdout is one JSON object per line and closing stdin stops everything the program started:
//!
//!     host: makes DIR\online\server\ from DIR\wccf\, starts `wccfd.exe start` (its windows hidden, in a kill-on-close
//!           job with control.exe and match.exe), writes DIR\data\wccf420e.zip.eeprom when missing, makes a 2005-06 room at the
//!           lobby once control.exe listens on 59101 (`CREATE 0506`, MAX = players - 1, private unless `--public`;
//!           `--private` is still accepted and changes nothing; the tunnel, under an id made for this start, admits
//!           only the guests the room names, on the room's seats), starts the tunnel, and prints
//!           `{"event":"ready","node":10,"server":"127.0.0.1","room":"..","code":".."}`.
//!           Online play uses only the original players and stats: `control.exe`, `match.exe` and
//!           `data\player\playerdata_data.bin` must match [`vslink::naomi_host::ORIGINAL_SERVER_FILES`] in DIR\wccf\ or
//!           in DIR\..\Studio\Originali\wccf\; otherwise it stops with `edited_server` before starting anything.
//!     join (--room ID | --code CODE): writes the EEPROM when missing, takes a seat (`JOIN 0506`, then `SHOP` with
//!           this PC's tunnel id), starts the tunnel and prints `{"event":"ready","node":10+seat,"server":"127.0.0.1"}`
//!           with the seat the host gave, which may be another than the lobby's.
//!     both: `{"event":"guest","seat":N,"state":"joined"|"left"}` on a host as guests take and leave seats,
//!           `{"event":"room","room":"..","code":".."}` when the lobby lost the host's room and a new one was made,
//!           `{"event":"stopped"}` after a normal stop (exit 0), and
//!           `{"event":"error","code":"...","message":"..."}` (exit 2); the codes: `vslink::error_code`.
//!
//! One `--game` program runs per key folder: it holds `wccf0506-link.ticket` there, with its room's ticket. A crash leaves
//! the ticket, and the next start gives it back, so the old room or seat is free at once.
//!
//! If this program is killed, Windows closes the job and ends the server program and its children.

use forza::online::lobby;
use forza::service::Log;
use serde_json::json;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, mpsc};
use std::time::{Duration, Instant};
use vslink::error_code::ErrorCode;
use vslink::naomi::{self, NaomiConfig, Role, SeatEvent};
use vslink::naomi_host::{self, Job, PrepareError};
use vslink::room::{self, HostRoom, LobbyAddrError, RoomError, RoomHook};

static STOP: AtomicBool = AtomicBool::new(false);
/// With `--game`: the exit code, set by the one `stopped` or `error` line that ends the output.
static END: OnceLock<u8> = OnceLock::new();
/// With `--game`: how long after a stop request the clean-up may still take. The Hub kills this program after 20 s.
const STOP_LIMIT: Duration = Duration::from_secs(15);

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
    if std::env::var_os("VSLINK_TEST_LOOPBACK").is_some() {
        vslink::net::test_on_loopback(); // tests only
    }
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

/// The original server files' SHA-256 a host start checks: [`naomi_host::ORIGINAL_SERVER_FILES`], or
/// `VSLINK_TEST_SERVER_HASHES` (tests only), a `;` list of `file=hex` pairs for the same three files, so tests can host
/// a fake game folder. Anything else falls back to the real hashes.
fn original_hashes() -> Vec<(String, String)> {
    let real = || {
        naomi_host::ORIGINAL_SERVER_FILES
            .iter()
            .map(|(file, hash)| ((*file).to_owned(), (*hash).to_owned()))
            .collect::<Vec<_>>()
    };
    let Some(text) = std::env::var_os("VSLINK_TEST_SERVER_HASHES") else {
        return real();
    };
    let parsed: Vec<(String, String)> = text
        .to_string_lossy()
        .split(';')
        .filter_map(|pair| pair.split_once('='))
        .map(|(file, hash)| (file.trim().to_owned(), hash.trim().to_ascii_lowercase()))
        .collect();
    let valid = parsed.len() == naomi_host::ORIGINAL_SERVER_FILES.len()
        && naomi_host::ORIGINAL_SERVER_FILES.iter().all(|(name, _)| {
            parsed.iter().any(|(file, hash)| {
                file == name && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
            })
        });
    if valid { parsed } else { real() }
}

/// `VSLINK_DELAY_MS` (tests only): milliseconds added to the tunnel's round trip, 0-2000; anything else is none.
fn delay_knob(v: Option<&str>) -> Duration {
    let ms = v
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|ms| *ms <= 2000);
    Duration::from_millis(ms.unwrap_or(0))
}

/// Applies `--relay-url` and, when given, `--relay-ca FILE` (a self-hosted relay's CA certificate PEM).
fn apply_relay(cfg: &mut NaomiConfig, args: &[String]) -> Result<(), String> {
    if let Some(url) = value(args, "--relay-url") {
        let ca = value(args, "--relay-ca").map(Path::new);
        cfg.set_relay(url, ca)?;
    }
    Ok(())
}

/// The lobby address from `--lobby` (default [`room::DEFAULT_LOBBY`]).
fn lobby_addr_arg(args: &[String]) -> Result<SocketAddr, String> {
    let text = value(args, "--lobby").unwrap_or(room::DEFAULT_LOBBY);
    room::lobby_addr(text).map_err(|e| match e {
        LobbyAddrError::Usage(m) => game_error(ErrorCode::Usage, m),
        LobbyAddrError::Unreachable(m) => game_error(ErrorCode::LobbyUnreachable, m),
    })
}

/// An error event for a lobby outcome and its message for the stderr line and exit code 2.
fn room_error(err: RoomError) -> String {
    let code = err.code();
    let message = err.message().to_owned();
    game_error(code, message)
}

/// A line for the Hub, and who waits until it is printed.
type Line = (String, Option<mpsc::Sender<()>>);

/// Prints lines to `out` on its own thread, so that a Hub that stops reading never holds the tunnel's threads or a stop:
/// what does not fit in the queue is dropped.
fn printer(mut out: impl Write + Send + 'static) -> mpsc::SyncSender<Line> {
    let (tx, rx) = mpsc::sync_channel::<Line>(256);
    std::thread::spawn(move || {
        for (line, printed) in rx {
            let _ = out.write_all(line.as_bytes()).and_then(|()| out.flush());
            if let Some(printed) = printed {
                let _ = printed.send(());
            }
        }
    });
    tx
}

/// The last line: waits until it is printed, at most `limit`.
fn print_last(printer: &mpsc::SyncSender<Line>, line: String, limit: Duration) {
    let (tx, rx) = mpsc::channel();
    let _ = printer.try_send((line, Some(tx)));
    let _ = rx.recv_timeout(limit);
}

fn events() -> &'static mpsc::SyncSender<Line> {
    static EVENTS: OnceLock<mpsc::SyncSender<Line>> = OnceLock::new();
    EVENTS.get_or_init(|| printer(std::io::stdout()))
}

/// Prints one line to stdout; a closed or missing stdout is ignored.
fn print_line(s: &str) {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(s.as_bytes());
    let _ = out.write_all(b"\n");
    let _ = out.flush();
}

fn print_event(event: serde_json::Value) {
    let _ = events().try_send((format!("{event}\n"), None));
}

/// Prints the last event, unless one was printed already.
fn end_event(event: serde_json::Value, code: u8) {
    if END.set(code).is_ok() {
        print_last(events(), format!("{event}\n"), Duration::from_secs(2));
    }
}

fn end_stopped() {
    end_event(json!({"event": "stopped"}), 0);
}

/// How a `--game` command ended: Ok after a stop, also when the stop made a step of the start fail.
fn ended(result: Result<(), String>) -> Result<(), String> {
    if result.is_ok() {
        end_stopped();
    }
    if END.get() == Some(&0) {
        Ok(())
    } else {
        result
    }
}

/// Ends the output with an error event (`stopped` when a stop was asked for: the failure no longer matters) and
/// returns the message for the stderr line and exit code 2.
fn game_error(code: ErrorCode, message: impl Into<String>) -> String {
    let message = message.into();
    if STOP.load(Ordering::Relaxed) {
        end_stopped();
    } else {
        end_event(
            json!({"event": "error", "code": code.as_str(), "message": &message}),
            2,
        );
    }
    message
}

/// The folder of the key, for the log and the ticket.
fn key_dir(key: &Path) -> &Path {
    key.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

/// A log above this is set aside at the start.
const LOG_KEEP: u64 = 5 << 20;
/// A log above this is not written further: strangers can make lines all night.
const LOG_FULL: u64 = 20 << 20;

/// A line log appended to `wccf0506-link.log` beside the key ([`log_file`]).
fn file_log(key: &Path) -> Result<Log, String> {
    let path = key_dir(key).join("wccf0506-link.log");
    log_file(&path, LOG_KEEP, LOG_FULL).map_err(|e| format!("log {}: {e}", path.display()))
}

/// Appends lines to `path` up to `full` bytes; a file above `keep` becomes `*.old.log` first. Write errors are ignored
/// so a full disk cannot stop the tunnel.
fn log_file(path: &Path, keep: u64, full: u64) -> std::io::Result<Log> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if std::fs::metadata(path).is_ok_and(|m| m.len() > keep) {
        // still open in another program: go on in the same file
        let _ = std::fs::rename(path, path.with_extension("old.log"));
    }
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    let size = file.metadata()?.len();
    let file = Mutex::new((file, size));
    Ok(Arc::new(move |s: &str| {
        let mut f = file.lock().unwrap_or_else(PoisonError::into_inner);
        if f.1 < full {
            f.1 += s.len() as u64 + 1;
            let _ = writeln!(f.0, "{s}");
        }
    }))
}

/// `wccf0506-link.ticket` beside the key, held (locked) while a `--game` command runs: it keeps a second one out, and
/// after a crash it has the lobby ticket to give back.
#[derive(Clone)]
struct TicketFile(Arc<File>);

impl TicketFile {
    /// None: another program holds it.
    fn open(key: &Path) -> std::io::Result<Option<TicketFile>> {
        std::fs::create_dir_all(key_dir(key))?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(key_dir(key).join("wccf0506-link.ticket"))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(TicketFile(Arc::new(file)))),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e),
        }
    }

    /// Gives back the ticket a crashed run left: its room closes, or its seat is free.
    fn release_old(&self, lobby: SocketAddr) {
        let mut old = String::new();
        let _ = (&*self.0).take(64).read_to_string(&mut old);
        if !old.is_empty() && old.bytes().all(|b| b.is_ascii_alphanumeric()) {
            let _ = lobby::release(lobby, &old);
        }
        self.set("");
    }

    /// Best effort: without it a crash only costs the wait for the lease.
    fn set(&self, ticket: &str) {
        let mut file = &*self.0;
        let _ = file.set_len(0);
        let _ = file.rewind();
        let _ = file.write_all(ticket.as_bytes());
    }
}

/// [`TicketFile::open`], or the error event.
fn hold_ticket_file(key: &Path) -> Result<TicketFile, String> {
    match TicketFile::open(key) {
        Ok(Some(file)) => Ok(file),
        Ok(None) => Err(game_error(
            ErrorCode::AlreadyRunning,
            "wccf0506-link already hosts or joins on this PC",
        )),
        Err(e) => Err(game_error(
            ErrorCode::Io,
            format!("{}: wccf0506-link.ticket: {e}", key_dir(key).display()),
        )),
    }
}

fn wait_stop() {
    while !STOP.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// With `--game`: sets [`STOP`] when stdin reaches end-of-file (the Hub closed it or died). A clean-up or a step of the
/// start still running after [`STOP_LIMIT`] (a lobby that hangs) is cut off by leaving: Windows then ends the server
/// program with the job, and the lobby drops the room or seat when its heartbeats stop.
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
        std::thread::sleep(STOP_LIMIT);
        end_stopped();
        std::thread::sleep(Duration::from_millis(500)); // the main thread may be printing its own last line
        std::process::exit(END.get().copied().unwrap_or(0).into());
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
fn tunnel_error_code(message: &str) -> ErrorCode {
    if message.contains("not_in_room") {
        ErrorCode::NotInRoom
    } else if message.contains("lobby_unreachable") {
        ErrorCode::LobbyUnreachable
    } else if message.contains("seat in use") {
        ErrorCode::SeatTaken
    } else if message.contains("did not answer") || message.contains("refused seat") {
        ErrorCode::HostUnreachable
    } else {
        ErrorCode::Tunnel
    }
}

/// `rooms [--lobby HOST:PORT]`: the public WCCF 2005-06 rooms as one JSON line.
fn rooms_command(args: &[String]) -> Result<(), String> {
    let addr = lobby_addr_arg(args)?;
    let rooms: Vec<serde_json::Value> = room::list_rooms(addr)
        .map_err(room_error)?
        .into_iter()
        .map(|r| {
            json!({
                "id": r.id,
                "name": r.name,
                "players": r.players,
                "max": r.max,
            })
        })
        .collect();
    print_line(&json!({"event": "rooms", "rooms": rooms}).to_string());
    Ok(())
}

/// A guest's lobby seat kept with `HEARTBEAT` every `HEARTBEAT_EVERY` s; dropped or [`Beat::release`] stops its beats.
struct Beat {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    addr: SocketAddr,
    ticket: String,
}

impl Beat {
    fn start(addr: SocketAddr, ticket: String, log: Log) -> Beat {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let t = ticket.clone();
        let thread = std::thread::spawn(move || {
            let every = Duration::from_secs(lobby::HEARTBEAT_EVERY);
            let mut failing = false;
            loop {
                let end = Instant::now() + every;
                while Instant::now() < end {
                    if flag.load(Ordering::Relaxed) {
                        return;
                    }
                    let left = end.saturating_duration_since(Instant::now());
                    std::thread::sleep(left.min(Duration::from_millis(100)));
                }
                if flag.load(Ordering::Relaxed) {
                    return;
                }
                match lobby::heartbeat(addr, &t) {
                    Ok(true) => failing = false,
                    Ok(false) => {
                        log("room seat: the lobby no longer holds it");
                        return;
                    }
                    Err(e) => {
                        if !failing {
                            log(&format!(
                                "room seat: the lobby did not answer ({e}); trying again"
                            ));
                        }
                        failing = true;
                    }
                }
            }
        });
        Beat {
            stop,
            thread: Some(thread),
            addr,
            ticket,
        }
    }

    fn join(&mut self) {
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }

    /// Stops the beats and frees the seat at once (`RELEASE`).
    fn release(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.join();
        let _ = lobby::release(self.addr, &self.ticket);
    }
}

impl Drop for Beat {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.join();
    }
}

fn prepare_error_code(error: &PrepareError) -> ErrorCode {
    match error {
        PrepareError::Missing(_) => ErrorCode::MissingFile,
        PrepareError::Edited(_) => ErrorCode::EditedServer,
        PrepareError::Config(_) => ErrorCode::Config,
        PrepareError::Io(_) => ErrorCode::Io,
    }
}

fn host_game(args: &[String]) -> Result<(), String> {
    on_stop();
    let key = PathBuf::from(need(args, "--key").map_err(|e| game_error(ErrorCode::Usage, e))?);
    let game = PathBuf::from(
        value(args, "--game")
            .ok_or_else(|| game_error(ErrorCode::Usage, "--game DIR is missing"))?,
    );
    let players = match need(args, "--players") {
        Ok(text) => match text.parse::<u8>() {
            Ok(n) if (2..=9).contains(&n) => n,
            _ => {
                return Err(game_error(
                    ErrorCode::Usage,
                    format!("--players {text}: not 2-9"),
                ));
            }
        },
        Err(e) => return Err(game_error(ErrorCode::Usage, e)),
    };
    let max = players - 1;
    let name = value(args, "--name").unwrap_or("").to_owned();
    // private unless --public; --private is still accepted and changes nothing
    let public = args.iter().any(|a| a == "--public");
    if !game.is_dir() {
        return Err(game_error(
            ErrorCode::MissingFile,
            format!("{}: game folder missing", game.display()),
        ));
    }
    if let Some(path) = naomi_host::missing_server_file(&game) {
        return Err(game_error(
            ErrorCode::MissingFile,
            format!("{}: missing", path.display()),
        ));
    }
    // the original players and stats, before anything is written or started
    let hashes = original_hashes();
    let hash_refs: Vec<(&str, &str)> = hashes
        .iter()
        .map(|(file, hash)| (file.as_str(), hash.as_str()))
        .collect();
    let originals = naomi_host::resolve_originals(&game, &hash_refs)
        .map_err(|e| game_error(prepare_error_code(&e), e.to_string()))?;
    if let Some(procs) = naomi_host::running_server_process() {
        return Err(game_error(
            ErrorCode::AlreadyRunning,
            format!("a WCCF 2005-06 server already runs: {procs}"),
        ));
    }
    if naomi_host::control_listening() {
        // it would pass for our own server below
        return Err(game_error(
            ErrorCode::AlreadyRunning,
            format!("port {} is in use", naomi_host::CONTROL_PORT),
        ));
    }
    let ticket_file = hold_ticket_file(&key)?;
    stop_on_stdin_eof();
    let lobby = lobby_addr_arg(args)?;
    ticket_file.release_old(lobby);
    if let Err(e) = naomi_host::ensure_eeprom(&game) {
        return Err(game_error(
            ErrorCode::Io,
            format!(
                "{}: {e}",
                game.join("data").join(naomi_host::EEPROM_FILE).display()
            ),
        ));
    }
    // a new id at each start: nobody who knew the last one can hold a room or a connection under it
    let secret = naomi::SecretKey::generate();
    let host_id = naomi::id_text(secret.public().as_bytes());
    let log = file_log(&key).map_err(|e| game_error(ErrorCode::Io, e))?;
    let server = match naomi_host::prepare_server(&game, players, &STOP, &originals) {
        Ok(server) => server,
        Err(e) => {
            let code = prepare_error_code(&e);
            return Err(game_error(code, e.to_string()));
        }
    };
    let mut cfg = NaomiConfig::public(Role::Host, key, log.clone());
    apply_relay(&mut cfg, args).map_err(|e| game_error(ErrorCode::Usage, e))?;
    cfg.delay = delay_knob(std::env::var("VSLINK_DELAY_MS").ok().as_deref()) / 2;
    cfg.on_seat = Some(seat_hook());
    cfg.secret = Some(secret);
    cfg.max = max;
    cfg.projector = false;
    let job =
        Job::new().map_err(|e| game_error(ErrorCode::ServerStart, format!("the job: {e}")))?;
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
        .map_err(|e| game_error(ErrorCode::ServerStart, format!("{}: {e}", wccfd.display())))?;
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if STOP.load(Ordering::Relaxed) {
            drop(child);
            drop(job);
            return Ok(());
        }
        if let Ok(Some(status)) = child.try_wait() {
            drop(job);
            return Err(game_error(
                ErrorCode::ServerStart,
                format!(
                    "wccfd exited before control.exe listened on {} ({status})",
                    naomi_host::CONTROL_PORT
                ),
            ));
        }
        naomi_host::hide_server_windows();
        if naomi_host::control_listening() {
            break;
        }
        if Instant::now() >= deadline {
            drop(job);
            return Err(game_error(
                ErrorCode::ServerStart,
                format!(
                    "control.exe did not listen on {} within 60 s",
                    naomi_host::CONTROL_PORT
                ),
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let new_ticket = ticket_file.clone();
    let on_room: RoomHook = Arc::new(move |room| {
        new_ticket.set(&room.ticket);
        print_event(json!({"event": "room", "room": room.id, "code": room.code}));
    });
    let host_room = match HostRoom::open(lobby, &host_id, max, public, &name, log, on_room) {
        Ok(room) => room,
        Err(e) => {
            let code = e.code();
            let message = e.message().to_owned();
            drop(child);
            drop(job);
            return Err(game_error(code, message));
        }
    };
    if let Some(room) = host_room.current() {
        ticket_file.set(&room.ticket);
    }
    if STOP.load(Ordering::Relaxed) {
        drop(host_room);
        drop(child);
        drop(job);
        ticket_file.set("");
        return Ok(());
    }
    cfg.admit = Some(host_room.admit());
    let link = match naomi::spawn(cfg) {
        Ok(link) => link,
        Err(e) => {
            drop(host_room);
            drop(child);
            drop(job);
            return Err(game_error(ErrorCode::Tunnel, format!("the tunnel: {e}")));
        }
    };
    let Some(made) = host_room.current() else {
        drop(host_room);
        drop(link);
        drop(child);
        drop(job);
        return Err(game_error(
            ErrorCode::Lobby,
            "the room went away before ready",
        ));
    };
    print_event(json!({
        "event": "ready",
        "node": 10,
        "server": "127.0.0.1",
        "room": made.id,
        "code": made.code,
    }));
    let mut silent = 0;
    let mut look_at = Instant::now() + Duration::from_secs(1);
    let mut ended = None;
    while ended.is_none() && !STOP.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(100));
        if Instant::now() < look_at {
            continue;
        }
        look_at = Instant::now() + Duration::from_secs(1);
        naomi_host::hide_server_windows();
        silent = if naomi_host::control_listening() {
            0
        } else {
            silent + 1
        };
        let why = match child.try_wait() {
            Ok(Some(status)) => format!("wccfd ended ({status})"),
            _ if silent >= 2 => {
                format!(
                    "control.exe no longer listens on {}",
                    naomi_host::CONTROL_PORT
                )
            }
            _ => continue,
        };
        // said before the clean-up, which may wait for the lobby
        ended = Some(game_error(ErrorCode::ServerStopped, why));
    }
    // the tunnel first: its close tells the guests at once, while the lobby may take its time over the room
    drop(link);
    drop(child);
    drop(job);
    drop(host_room);
    ticket_file.set("");
    ended.map_or(Ok(()), Err)
}

fn join_game(args: &[String]) -> Result<(), String> {
    on_stop();
    let key = PathBuf::from(need(args, "--key").map_err(|e| game_error(ErrorCode::Usage, e))?);
    let game = PathBuf::from(
        value(args, "--game")
            .ok_or_else(|| game_error(ErrorCode::Usage, "--game DIR is missing"))?,
    );
    let room_text = value(args, "--room");
    let code_text = value(args, "--code");
    if room_text.is_some() && code_text.is_some() {
        return Err(game_error(ErrorCode::Usage, "--room and --code: give one"));
    }
    let by_room = room_text.is_some() || code_text.is_some();
    if by_room && (args.iter().any(|a| a == "--host") || args.iter().any(|a| a == "--seat")) {
        return Err(game_error(
            ErrorCode::Usage,
            "--room/--code and --host/--seat: give one",
        ));
    }
    let direct = if by_room {
        None
    } else {
        let host_text = need(args, "--host").map_err(|e| game_error(ErrorCode::Usage, e))?;
        let host = naomi::parse_id(host_text).ok_or_else(|| {
            game_error(
                ErrorCode::Usage,
                format!("--host {host_text}: not an endpoint id"),
            )
        })?;
        let seat = seat(args).map_err(|e| game_error(ErrorCode::Usage, e))?;
        Some((host, seat))
    };
    if !game.is_dir() {
        return Err(game_error(
            ErrorCode::MissingFile,
            format!("{}: game folder missing", game.display()),
        ));
    }
    if let Some(procs) = naomi_host::running_server_process() {
        return Err(game_error(
            ErrorCode::AlreadyRunning,
            format!("a WCCF 2005-06 server already runs: {procs}"),
        ));
    }
    let ticket_file = hold_ticket_file(&key)?;
    stop_on_stdin_eof();
    if let Err(e) = naomi_host::ensure_eeprom(&game) {
        return Err(game_error(
            ErrorCode::Io,
            format!(
                "{}: {e}",
                game.join("data").join(naomi_host::EEPROM_FILE).display()
            ),
        ));
    }
    let own = naomi::own_id(&key)
        .map_err(|e| game_error(ErrorCode::Io, format!("{}: {e}", key.display())))?;
    let log = file_log(&key).map_err(|e| game_error(ErrorCode::Io, e))?;
    let (role, joined) = if let Some((host, seat)) = direct {
        (Role::Join { host, seat }, None)
    } else {
        let lobby = lobby_addr_arg(args)?;
        let selector = room_text.or(code_text).unwrap_or_default();
        ticket_file.release_old(lobby);
        let joined = room::join_room(lobby, selector, &own).map_err(room_error)?;
        ticket_file.set(&joined.ticket);
        if STOP.load(Ordering::Relaxed) {
            let _ = lobby::release(lobby, &joined.ticket);
            ticket_file.set("");
            return Ok(());
        }
        let role = Role::Join {
            host: joined.host,
            seat: joined.seat,
        };
        (role, Some((lobby, joined.ticket)))
    };
    let mut cfg = NaomiConfig::public(role, key, log.clone());
    apply_relay(&mut cfg, args).map_err(|e| game_error(ErrorCode::Usage, e))?;
    cfg.delay = delay_knob(std::env::var("VSLINK_DELAY_MS").ok().as_deref()) / 2;
    // on its own thread: a host that does not answer holds it for 20 s and more, and a stop must not wait for that
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || tx.send(naomi::spawn(cfg)));
    let started = loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(started) => break Some(started),
            Err(_) if STOP.load(Ordering::Relaxed) => break None,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(e) => break Some(Err(std::io::Error::other(e))),
        }
    };
    let link = match started {
        Some(Ok(link)) if !STOP.load(Ordering::Relaxed) => link,
        other => {
            if let Some((addr, ticket)) = &joined {
                let _ = lobby::release(*addr, ticket);
                ticket_file.set("");
            }
            let Some(Err(e)) = other else {
                return Ok(());
            };
            let message = format!("the tunnel: {e}");
            let code = if e.kind() == ErrorKind::AddrInUse {
                ErrorCode::AlreadyRunning // the game ports: another join or server on this PC
            } else {
                tunnel_error_code(&message)
            };
            return Err(game_error(code, message));
        }
    };
    let beat = joined.map(|(addr, ticket)| Beat::start(addr, ticket, log));
    print_event(json!({"event": "ready", "node": 10 + link.seat, "server": "127.0.0.1"}));
    let mut lost = None;
    while lost.is_none() && !STOP.load(Ordering::Relaxed) {
        if link.host_lost() {
            // said before the clean-up, which may wait for the lobby
            lost = Some(game_error(ErrorCode::HostLost, "the host is gone"));
        } else {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    if let Some(beat) = beat {
        beat.release();
        ticket_file.set("");
    }
    drop(link);
    if let Some(message) = lost {
        return Err(message);
    }
    Ok(())
}

fn run(args: &[String]) -> Result<(), String> {
    let cmd = args.first().map(String::as_str);
    if !matches!(cmd, Some("id" | "rooms" | "host" | "join")) {
        return Err(
            "usage: wccf0506-link id --key FILE | rooms [--lobby HOST:PORT] | host --key FILE [--relay-url URL] | host --game DIR --players 2-9 --key FILE [--name NAME] [--public] [--lobby HOST:PORT] [--relay-url URL] | join --host ID --seat N --key FILE [--relay-url URL] | join --game DIR (--room ID | --code CODE) --key FILE [--lobby HOST:PORT] [--relay-url URL] | join --game DIR --host ID --seat N --key FILE [--relay-url URL] (only against a host started without a room)"
                .into(),
        );
    }
    if cmd == Some("rooms") {
        return rooms_command(args);
    }
    let has_game = args.iter().any(|a| a == "--game");
    match cmd {
        Some("host") if has_game => return ended(host_game(args)),
        Some("join") if has_game => return ended(join_game(args)),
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
        apply_relay(&mut c, args)?;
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
            let link = naomi::spawn(cfg(Role::Join { host, seat })?)
                .map_err(|e| format!("the tunnel: {e}"))?;
            if link.seat != seat {
                // nothing prints the node here, so a game started for `seat` would run as another's
                return Err(format!("the host refused seat {seat}: seat in use"));
            }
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
            ErrorCode::SeatTaken
        );
        assert_eq!(
            tunnel_error_code(
                "the tunnel: the host abc did not answer: the host refused seat 1: not_in_room"
            ),
            ErrorCode::NotInRoom
        );
        assert_eq!(
            tunnel_error_code(
                "the tunnel: the host abc did not answer: the host refused seat 1: lobby_unreachable"
            ),
            ErrorCode::LobbyUnreachable
        );
        assert_eq!(
            tunnel_error_code("the tunnel: the host abc did not answer: no answer in 20 s"),
            ErrorCode::HostUnreachable
        );
        assert_eq!(
            tunnel_error_code("the tunnel: the host refused seat 1: bad seat"),
            ErrorCode::HostUnreachable
        );
        assert_eq!(
            tunnel_error_code("the tunnel: key missing"),
            ErrorCode::Tunnel
        );
    }

    #[test]
    fn room_errors_map_to_fixed_codes() {
        assert_eq!(
            RoomError::Unreachable("refused".into()).code(),
            ErrorCode::LobbyUnreachable
        );
        assert_eq!(
            RoomError::Old("ERR say WANT".into()).code(),
            ErrorCode::LobbyOld
        );
        assert_eq!(RoomError::Busy.code(), ErrorCode::LobbyBusy);
        assert_eq!(RoomError::Hosting.code(), ErrorCode::AlreadyHosting);
        assert_eq!(RoomError::Full.code(), ErrorCode::RoomFull);
        assert_eq!(RoomError::Closed.code(), ErrorCode::RoomClosed);
        assert_eq!(RoomError::Other("x".into()).code(), ErrorCode::Lobby);
    }

    /// A Hub that stops reading: printing goes on without waiting, and the last line waits only its limit. A Hub that
    /// reads gets every line in order.
    #[test]
    fn a_stuck_hub_never_holds_the_program() {
        struct Stuck;
        impl Write for Stuck {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                loop {
                    std::thread::park();
                }
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let stuck = printer(Stuck);
        let start = Instant::now();
        print_last(&stuck, "x\n".into(), Duration::from_millis(200));
        for _ in 0..1000 {
            let _ = stuck.try_send(("x\n".into(), None));
        }
        print_last(&stuck, "x\n".into(), Duration::from_secs(60));
        assert!(start.elapsed() < Duration::from_secs(10));

        let (reader, writer) = std::io::pipe().unwrap();
        let out = printer(writer);
        out.try_send(("one\n".into(), None)).unwrap();
        print_last(&out, "two\n".into(), Duration::from_secs(10));
        drop(out);
        assert_eq!(std::io::read_to_string(reader).unwrap(), "one\ntwo\n");
    }

    #[test]
    fn a_big_log_is_set_aside_and_a_full_one_ends() {
        let dir = std::env::temp_dir().join(format!("vslink_log_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("x.log");
        let log = log_file(&path, 10, 20).unwrap();
        for _ in 0..10 {
            log("12345");
        }
        drop(log);
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 4);
        log_file(&path, 10, 20).unwrap()("new");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new\n");
        assert!(dir.join("x.old.log").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn one_program_holds_the_ticket_file() {
        let dir = std::env::temp_dir().join(format!("vslink_ticket_{}", std::process::id()));
        let key = dir.join("link.key");
        let first = TicketFile::open(&key).unwrap().expect("free");
        assert!(TicketFile::open(&key).unwrap().is_none());
        drop(first);
        assert!(TicketFile::open(&key).unwrap().is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
