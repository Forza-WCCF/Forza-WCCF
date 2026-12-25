//! The seat desk (`seat_desk.py`, and 2017-18's `_seat_broker.py`): hands each PC the lowest free cabinet seat 1-8,
//! keeps it while the PC's connection lives and pings, never gives a seat that is in the game (2010-11: read from
//! control's debug log), and holds the projector box out of the game until a player is in (2010-11).
//!
//! Lines in [`forza::online`]'s words: `WANT` / `WANT SEAT n` -> `SEAT n PROJECTOR p` | `TAKEN n` | `FULL` | `ERR ...`,
//! then `PING` -> `PONG`. `RELEASE t` -> `OK` | `GONE` drops a lobby reservation. `REPORT ...` (older Launchers' problem
//! reports) -> `NO ...`: logs are not collected, players save them and send them themselves. `CLUB PUT|GET|DONE ...`:
//! a 2017-18 arcade guest's club to the host's store and back ([`forza::online::club`]). `HOLD` -> `HOLD 1` | `HOLD 0` (2010-11 only; the box asks it).
//! `OCCUPANCY` (admin, loopback only) -> `OCCUPANCY players=N ...`: every room's players, private ones too.
//!
//! The lobby's VS rooms ([`forza::online::lobby`] has the words): `CREATE vs [open]` -> `ROOM id code t seat` | `FULL`,
//! `RESERVE room-id [2]` -> `TICKET t 2` | `FULL` | `TAKEN` | `CLOSED`, `READY id t`, `CLOSE id t`, and `HEARTBEAT` /
//! `RELEASE` for room tickets as for arcade seats. Each live room ticket is told to the shared [`Matcher`], which pairs
//! the two PCs holding one room's tickets with each other only (`crates/server/README.md`, "VS rooms").
//!
//! WCCF 2005-06 rooms (2017-18 desk, [`forza::online::lobby`] has the words): `CREATE 0506 ID MAX public|private
//! [NAME...]` -> `ROOM id code t 0` | `FULL`, `JOIN 0506 CODE|ID [n]` -> `TICKET t n` | `FULL` | `TAKEN` | `CLOSED`,
//! `LOBBY 2005-06` -> the public 2005-06 rooms only. `SHOP`, `HEARTBEAT`, `RELEASE` and `CLOSE` work as for arcade
//! rooms; the limits and caps are the same, counted together with the arcade rooms.

use crate::arcade_room::Kind;
use crate::{Edition, Handle, Log};
use forza::online::lobby::{
    self, Arcade, Created, Lobby, Occupant, Reserved, ServerNotice, State as ArcadeState, VsRoom,
};
use forza::online::sessions::Sessions;
use forza::online::vs::Matcher;
use forza::online::{Reply, SEATS, Want, seat};
use regex::Regex;
use sha2::Digest as _;
use std::collections::{BTreeMap, HashMap};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Open connections one address may hold at once (the desk answers the rest by hanging up). A cabinet has 8 PCs;
/// the rest is room for lobby polls behind one NAT.
const MAX_PER_IP: usize = 16;

/// Open connections in all (a thread each); the desk hangs up on the rest.
const MAX_OPEN: usize = 512;

/// Whether the per-address limits ([`MAX_PER_IP`], `lobby_gap`, `ask_limit`) apply to `ip`. Not to loopback on a
/// desk behind a 2017-18 arcade tunnel ([`DeskConfig::tunnel`]): there every guest arrives as 127.0.0.1, and the
/// tunnel holds each guest to a few streams itself (`vslink::arcade`), so one address is many players.
fn per_address(tunnel: bool, ip: &str) -> bool {
    !(tunnel && loopback(ip))
}

/// Whether `ip` (an address as the desk keeps it, without the port) is this machine.
fn loopback(ip: &str) -> bool {
    ip.parse::<std::net::IpAddr>()
        .is_ok_and(|a| a.is_loopback())
}

#[derive(Clone, Debug)]
pub struct DeskConfig {
    pub edition: Edition,
    /// `WCCF_BIND`, default `0.0.0.0`.
    pub bind: String,
    /// `WCCF_BROKER_PORT`, default 20030; 0 = any (tests).
    pub port: u16,
    /// `WCCF_BROKER_SILENT`, default 75 s: a PC silent this long is gone.
    pub silent: Duration,
    /// Control's debug log (`WCCF_CONTROL_LOG`, else `_dbg_control.txt` beside the desk's log). 2010-11 only.
    pub control_log: Option<PathBuf>,
    /// `data\hold_projector.txt` (`WCCF_HOLD_FILE`). 2010-11 only.
    pub hold_file: Option<PathBuf>,
    /// `WCCF_HOLD_FW=FILE` (tests): the firewall rule's on/off is appended to FILE as `block ADDRESS` / `open`.
    pub hold_fw_test: Option<PathBuf>,
    /// How often the hold looks at the game (the Python: 1 s).
    pub hold_every: Duration,
    /// The arcade's name in the lobby (`WCCF_SHOP_NAME`, `--name`), at most 24 characters.
    pub name: String,
    /// The arcade's language in the lobby: `en`, `it` or `ja` (`WCCF_SHOP_LANG`); unset = not declared.
    pub lang: Option<String>,
    /// The projector relay's TCP port, told to a 2010-11 PC that claims with the `RELAY` word (`WCCF_PROJECTOR_PORT`,
    /// 20031, the Python `projector_relay.py`).
    pub projector_port: u16,
    /// How long a `RESERVE` holds its seat without a `HEARTBEAT` (60 s; tests shorten it).
    pub reserve_lease: Duration,
    /// One `LOBBY` per address in this time, else `ERR slow` (2 s; tests set 0).
    pub lobby_gap: Duration,
    /// The `LOBBY` answer is rebuilt at most this often (1 s; tests set 0).
    pub lobby_cache: Duration,
    /// The game server's VS matcher when they run together (`forza-server all`): the desk tells it which room each
    /// live room ticket sits in.
    pub vs: Option<Arc<Matcher>>,
    /// VS rooms the desk holds at most; `CREATE vs` answers `FULL` beyond (200 keep `LOBBY` far below 64 KiB).
    pub max_rooms: usize,
    /// VS rooms one address may hold open at once (`WCCF_ROOMS_PER_ADDRESS`, 8: players behind one NAT share an
    /// address); the next `CREATE vs` answers `FULL`, so a few addresses cannot take all of [`DeskConfig::max_rooms`].
    pub vs_rooms_per_address: usize,
    /// Arcade rooms one address may hold open at once (`WCCF_SHOP_ROOMS_PER_ADDRESS`, 2).
    pub arcade_rooms_per_address: usize,
    /// Wrong `JOIN` codes one address may send in [`DeskConfig::join_fail_address_window`] (10 per 10 min); past
    /// that its `JOIN`s answer `ERR slow` until the window ends. The main brake on guessing codes.
    pub join_fail_per_address: u32,
    pub join_fail_address_window: Duration,
    /// Wrong `JOIN` codes the whole desk takes in [`DeskConfig::join_fail_window`] (2,000 per 60 s): only a high
    /// ceiling (logged when it trips), so one stranger cannot lock every player out.
    pub join_fail_limit: u32,
    pub join_fail_window: Duration,
    /// A room made with a room secret whose host has not sent a `HEARTBEAT` for this long (45 s, two of the Launcher's
    /// 20 s beats missed) may be replaced by a new `CREATE shop` with that secret (a host that crashed and came back
    /// within the lease); a live room never, so a secret read off the wire cannot take a room that is in use.
    pub host_stale: Duration,
    /// The same for a room made without a secret (Launchers up to 0.7.0), by a `CREATE shop` with its tunnel id from
    /// its creator's address: 15 s, the rule whose 15 + 2 s wait those Launchers have compiled in.
    pub old_host_stale: Duration,
    /// `RESERVE` and `CREATE` per address in [`DeskConfig::ask_window`], else `ERR slow` (20 per 60 s).
    pub ask_limit: u32,
    pub ask_window: Duration,
    /// Behind a 2017-18 arcade tunnel (`WCCF_DESK_TUNNEL=1`, set by the Launcher's arcade host): loopback is many guests.
    pub tunnel: bool,
    /// The arcade host's club store (`WCCF_CLUB_DB`, its `gamesvr.db`): guests bring their clubs there with `CLUB`
    /// ([`forza::online::club`]). None: `CLUB` answers `NO`.
    pub club_db: Option<PathBuf>,
    /// The club store is this server's own game server's (`forza-server all` on a public server): any PC brings its
    /// club there without a seat, and it replaces what the server kept for the card
    /// ([`forza::online::club::Store::import_public`]).
    pub club_public: bool,
    /// Who may use `CLUB` on a public server: the game server's allowlist (`forza-server all`, unless
    /// `--allow-any`). None: anyone.
    pub club_allow: Option<Allow>,
    /// The arcade host's own cards (its `aimedb.json`, beside the `gamesvr` folder of [`DeskConfig::club_db`] as the
    /// Launcher lays them out): a bring never replaces the club of one of them ([`forza::online::club::serve`]).
    pub club_cards: Option<PathBuf>,
    /// The game server's open connections when they run together (`forza-server all`): 2017-18 players log in there
    /// with a card and take no seat, so the lobby row counts their cards, and the desk logs a summary line every
    /// [`DeskConfig::summary_every`] while anyone is on.
    pub sessions: Option<Arc<Sessions>>,
    /// 5 min.
    pub summary_every: Duration,
    /// The operator's notice to players (`WCCF_NOTICE`, else `notice.json` in the data or store folder, `cli.rs`):
    /// JSON with `id`, `en`, optional `it`, `ja` and RFC 3339 `start`, `end` with an offset (the format and an
    /// example: `docs/SELF-HOSTING.md`). Read again when its time changes; missing or unreadable = no notice, and a
    /// `start`/`end` that is not such a date drops the notice too (the log says why). None: never a notice.
    pub notice: Option<PathBuf>,
    /// The match relay's view of seats this desk freed, when they run together (`forza-server all`).
    pub freed: crate::FreedSeats,
}

/// An address check ([`DeskConfig::club_allow`]).
#[derive(Clone)]
pub struct Allow(pub Arc<dyn Fn(std::net::IpAddr) -> bool + Send + Sync>);

impl std::fmt::Debug for Allow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Allow(..)")
    }
}

/// A positive count from the environment variable `name`, else `default`.
fn env_count(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .filter(|n| *n > 0)
        .unwrap_or(default)
}

impl DeskConfig {
    pub fn new(edition: Edition) -> Self {
        Self {
            edition,
            bind: "0.0.0.0".into(),
            port: forza::online::SEAT_PORT,
            silent: Duration::from_secs(75),
            control_log: None,
            hold_file: None,
            hold_fw_test: None,
            hold_every: Duration::from_secs(1),
            tunnel: std::env::var("WCCF_DESK_TUNNEL").is_ok_and(|v| v == "1"),
            club_db: std::env::var_os("WCCF_CLUB_DB").map(PathBuf::from),
            club_public: false,
            club_allow: None,
            // save\gamesvr\gamesvr.db and save\aimedb.json (launcher run/mod.rs)
            club_cards: std::env::var_os("WCCF_CLUB_DB")
                .and_then(|db| Some(Path::new(&db).parent()?.parent()?.join("aimedb.json"))),
            sessions: None,
            summary_every: Duration::from_secs(300),
            notice: std::env::var_os("WCCF_NOTICE")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            // WCCF_SHOP_* names kept from before the arcade rename: hosts' service files set them
            name: std::env::var("WCCF_SHOP_NAME").unwrap_or_else(|_| "Forza-WCCF".into()),
            lang: std::env::var("WCCF_SHOP_LANG")
                .ok()
                .filter(|l| ["en", "it", "ja"].contains(&l.as_str())),
            projector_port: 20031,
            reserve_lease: Duration::from_secs(lobby::LEASE_SECS),
            lobby_gap: Duration::from_secs(2),
            lobby_cache: Duration::from_secs(1),
            vs: None,
            max_rooms: 200,
            ask_limit: 20,
            vs_rooms_per_address: env_count("WCCF_ROOMS_PER_ADDRESS", 8),
            arcade_rooms_per_address: env_count("WCCF_SHOP_ROOMS_PER_ADDRESS", 2),
            join_fail_per_address: 10,
            join_fail_address_window: Duration::from_secs(600),
            join_fail_limit: 2000,
            join_fail_window: Duration::from_secs(60),
            host_stale: Duration::from_secs(45),
            old_host_stale: Duration::from_secs(15),
            ask_window: Duration::from_secs(60),
            freed: Default::default(),
        }
    }
}

/// The seats control has a cabinet on now (0 = the projector), from its debug log. Each look reads only what control
/// wrote since the last; a new run's log (another birth time, or shorter) is read from its start; no log = nobody.
struct InGame {
    path: Option<PathBuf>,
    born: Option<SystemTime>,
    pos: u64,
    part: String,
    seats: BTreeMap<u32, String>,
    seat: Option<u32>,
    sate: Regex,
    accept: Regex,
    gone: Regex,
    step: Regex,
    /// Control's last state (0-7, see [`InGame::phase`]) and the start of its last ENTRY.
    state: Option<u8>,
    entry_start: Option<Instant>,
    /// ENTRY start to next ENTRY start. The `optionTime` line (ENTRY seconds, 120 in every observed cycle) is
    /// not read: the lobby has no field for the remaining ENTRY seconds.
    cycle: Option<Duration>,
}

impl InGame {
    #[allow(
        clippy::unwrap_used,
        reason = "fixed patterns, built by every desk test"
    )]
    fn new(path: Option<PathBuf>) -> Self {
        Self {
            path,
            born: None,
            pos: 0,
            part: String::new(),
            seats: BTreeMap::new(),
            seat: None,
            sate: Regex::new(r"client\[\d+\]\s*:\s*sateID=(\d+)").unwrap(),
            accept: Regex::new(r"\+\+ACCEPT\+\+\s+'([0-9.]+):\d+'").unwrap(),
            gone: Regex::new(r"---DISCONNECT---\s*sateID=(\d+)").unwrap(),
            step: Regex::new(r"^state\s+\w+\(\d\)\s*->\s*\w+\((\d)\)").unwrap(),
            state: None,
            entry_start: None,
            cycle: None,
        }
    }

    fn reset(&mut self, born: Option<SystemTime>) {
        (self.born, self.pos, self.seat) = (born, 0, None);
        self.part.clear();
        self.seats.clear();
        (self.state, self.entry_start, self.cycle) = (None, None, None);
    }

    fn now(&mut self) -> BTreeMap<u32, String> {
        self.at(Instant::now())
    }

    /// Control's state and the seconds to its next ENTRY: `Some(0)` during ENTRY, `None` until a full cycle was
    /// seen. Times are when the desk read the lines, not the `ctime` text on them: a late look (the desk starting
    /// on a running log, a stalled poll) dates every new line to that look. A cycle read in one go has length 0
    /// and is dropped. ponytail: parse the ctime text if that ceiling ever matters.
    fn phase(&mut self, now: Instant) -> (Option<u8>, Option<u32>) {
        self.at(now);
        let next = match (self.state, self.entry_start, self.cycle) {
            (Some(1), ..) => Some(0),
            (_, Some(start), Some(cycle)) => {
                Some((start + cycle).saturating_duration_since(now).as_secs() as u32)
            }
            _ => None,
        };
        (self.state, next)
    }

    fn at(&mut self, now: Instant) -> BTreeMap<u32, String> {
        let Some((path, meta)) = self
            .path
            .clone()
            .and_then(|p| std::fs::metadata(&p).ok().map(|m| (p, m)))
        else {
            self.reset(None);
            return BTreeMap::new();
        };
        let born = meta.created().ok();
        if born != self.born || meta.len() < self.pos {
            self.reset(born);
        }
        let mut data = Vec::new();
        let read = std::fs::File::open(path).and_then(|mut f| {
            io::Seek::seek(&mut f, io::SeekFrom::Start(self.pos))?;
            f.read_to_end(&mut data)
        });
        if read.is_err() {
            return self.seats.clone();
        }
        self.pos += data.len() as u64;
        let text = format!("{}{}", self.part, String::from_utf8_lossy(&data));
        let mut lines: Vec<&str> = text.split('\n').collect();
        self.part = lines.pop().unwrap_or("").to_string(); // a line control is still writing: next time
        for line in lines {
            if let Some(m) = self.step.captures(line) {
                self.state = m[1].parse().ok();
                if self.state == Some(1) {
                    if let Some(prev) = self.entry_start {
                        self.cycle = Some(now.duration_since(prev)).filter(|c| !c.is_zero());
                    }
                    self.entry_start = Some(now);
                }
            }
            if let Some(m) = self.sate.captures(line) {
                self.seat = m[1].parse().ok();
            }
            if let (Some(m), Some(seat)) = (self.accept.captures(line), self.seat) {
                self.seats.insert(seat, m[1].to_string());
            }
            if let Some(m) = self.gone.captures(line)
                && let Ok(s) = m[1].parse()
            {
                self.seats.remove(&s);
            }
        }
        self.seats.clone()
    }
}

/// The address in the hold file (its first word, four numbers 0-255), or `None`.
pub fn read_hold_ip(path: &Path) -> Option<String> {
    let text = String::from_utf8_lossy(&std::fs::read(path).ok()?).into_owned();
    let ip = text.split_whitespace().next()?;
    let octet = |p: &str| {
        let t = p.trim_start_matches('0');
        !p.is_empty()
            && p.bytes().all(|b| b.is_ascii_digit())
            && t.len() <= 3
            && t.parse::<u16>().unwrap_or(0) < 256
    };
    let parts: Vec<&str> = ip.split('.').collect();
    (parts.len() == 4 && parts.iter().all(|p| octet(p))).then(|| ip.to_string())
}

/// A player in a VS room: the ticket is the secret, the club id the random name the lobby shows.
struct Sitter {
    ticket: String,
    club: String,
    ready: bool,
    end: Instant,
}

/// A VS room `CREATE vs` made: seat 1 the host, seat 2 the guest. Id, code and key are random, never from a request.
struct Room {
    id: String,
    code: String,
    /// `CREATE vs open` (QUICK MATCH): the next `CREATE vs open` sits down here.
    open: bool,
    /// The matcher's name for this room.
    key: u64,
    /// The creator's address, for [`DeskConfig::vs_rooms_per_address`].
    by: String,
    seats: [Option<Sitter>; 2],
}

#[derive(Default)]
struct State {
    /// seat -> (peer, lease id, the PC's det-math token: `WANT ... DMATH d`, [`seat::NO_DMATH`] without).
    leases: HashMap<u8, (String, u64, String)>,
    /// `RESERVE`d seats: seat -> (ticket, lease end). A seat in here is busy until claimed or expired.
    reserved: HashMap<u8, (String, Instant)>,
    next_id: u64,
    /// 2017-18: the seat whose PC shows the projector.
    projector: Option<u8>,
    /// VS rooms, oldest first.
    rooms: Vec<Room>,
    /// 2017-18 arcade rooms (`CREATE shop`).
    arcades: crate::arcade_room::ArcadeRooms,
}

struct Shared {
    cfg: DeskConfig,
    log: Log,
    state: Mutex<State>,
    in_game: Mutex<InGame>,
    held: AtomicBool,
    /// This run's arcade id in the lobby: random, never stored.
    arcade_id: String,
    /// Last `LOBBY` per address, and the cached answers per edition with their build time.
    lobby_seen: Mutex<HashMap<String, Instant>>,
    lobby_cached: Mutex<HashMap<String, (Instant, String)>>,
    /// The notice file as last read: its modified time, and its notice with the window's start and end.
    notice: Mutex<Option<(Option<SystemTime>, Option<Notice>)>>,
    /// Open connections per address ([`MAX_PER_IP`]), each one a [`Slot`].
    open: Arc<Mutex<HashMap<String, usize>>>,
    /// `RESERVE` + `CREATE` per address: window start, count.
    asks: Mutex<HashMap<String, (Instant, u32)>>,
    /// Wrong `JOIN` codes, desk-wide: window start, count.
    join_fails: Mutex<(Instant, u32)>,
    /// Wrong `JOIN` codes per address: window start, count.
    join_fails_by: Mutex<HashMap<String, (Instant, u32)>>,
}

impl Shared {
    /// Tells the matcher where `ticket` sits now (`None`: nowhere).
    fn bind(&self, ticket: &str, room: Option<u64>) {
        if let Some(m) = &self.cfg.vs {
            m.room_ticket(ticket, room);
        }
    }

    /// One more `RESERVE` or `CREATE` from `ip`; true when that is over the limit.
    fn slow(&self, ip: &str, now: Instant) -> bool {
        if !per_address(self.cfg.tunnel, ip) {
            return false;
        }
        let w = self.cfg.ask_window;
        let mut asks = lock(&self.asks);
        asks.retain(|_, (t, _)| now.duration_since(*t) < w);
        let a = asks.entry(ip.to_string()).or_insert((now, 0));
        a.1 += 1;
        a.1 > self.cfg.ask_limit
    }

    /// Drops a whole room (its host left, or its lease ended) and the guest's ticket with it.
    fn drop_room(&self, r: &Room) {
        for s in r.seats.iter().flatten() {
            self.bind(&s.ticket, None);
        }
        (self.log)(&format!("VS room {}: closed", r.code));
    }
}

/// `m` locked; a lock a panicked thread held is used as it was left, so one failed connection never stops the desk.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// No 0/O, 1/I/L: read out loud or typed from a screen.
const CODE_CHARS: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";

/// `n` characters of [`CODE_CHARS`] (VS room codes and club ids).
pub(crate) fn code(n: usize) -> String {
    let mut out = String::new();
    while out.len() < n {
        let mut b = [0u8; 1];
        #[allow(
            clippy::expect_used,
            reason = "no OS randomness: panics the session thread; the connection closes and no code is issued"
        )]
        getrandom::fill(&mut b).expect("the OS random source");
        // 248 = 8 * 31: no modulo bias
        if b[0] < 248
            && let Some(&c) = CODE_CHARS.get(usize::from(b[0]) % CODE_CHARS.len())
        {
            out.push(c as char);
        }
    }
    out
}

fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    #[allow(
        clippy::expect_used,
        reason = "no OS randomness: panics the session thread; the connection closes and no ticket is issued"
    )]
    getrandom::fill(&mut b).expect("the OS has randomness");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Drops the leases that ran out: arcade reservations, room guests, and rooms whose host's lease ended.
fn expire(sh: &Shared, st: &mut State, now: Instant) {
    st.reserved.retain(|_, (_, end)| *end > now);
    for r in &mut st.rooms {
        if let Some(g) = r.seats[1].take_if(|g| g.end <= now) {
            sh.bind(&g.ticket, None);
        }
    }
    st.rooms.retain(|r| {
        let live = r.seats[0].as_ref().is_some_and(|h| h.end > now);
        if !live {
            sh.drop_room(r);
        }
        live
    });
    for code in st.arcades.expire(now) {
        (sh.log)(&format!("arcade room {code}: closed"));
    }
}

/// The hold on (block `ip`) or off. Only `hold_fw_test` records it (tests); the host firewall is never touched.
fn firewall(cfg: &DeskConfig, ip: &str, block: bool) -> bool {
    if let Some(file) = &cfg.hold_fw_test {
        let line = if block {
            format!("block {ip}\n")
        } else {
            "open\n".into()
        };
        return std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(file)
            .and_then(|mut f| f.write_all(line.as_bytes()))
            .is_ok();
    }
    // No host firewall change (docs/SAFETY.md): the hold is the `HOLD` answer the box polls, nothing else.
    true
}

/// The projector box's hold: held while no player is in the game and the box is not in it.
struct Hold {
    ip: String,
    held: Option<bool>,
    fails: u32,
}

impl Hold {
    fn tick(&mut self, sh: &Shared) {
        let game = lock(&sh.in_game).now();
        let player = game.keys().any(|&s| s >= 1);
        let want = !player && game.get(&0) != Some(&self.ip);
        if Some(want) == self.held {
            return;
        }
        if !firewall(&sh.cfg, &self.ip, want) {
            self.fails += 1;
            if matches!(self.fails, 1 | 60) || self.fails.is_multiple_of(600) {
                (sh.log)(&format!(
                    "projector box {}: the firewall rule could not be {} (try {}) - is this the server task (SYSTEM)?",
                    self.ip,
                    if want { "set" } else { "lifted" },
                    self.fails
                ));
            }
            return;
        }
        (self.held, self.fails) = (Some(want), 0);
        sh.held.store(want, Ordering::Relaxed);
        (sh.log)(&format!(
            "projector box {}: {}",
            self.ip,
            if want {
                "held - it joins the game once a player is in"
            } else if player {
                "let in - a player is in the game"
            } else {
                "in the game - not held"
            }
        ));
    }
}

/// One line from the PC without its end; errors when the PC is gone or the line is too long.
struct Lines {
    conn: TcpStream,
    buf: Vec<u8>,
}

impl Lines {
    fn read(&mut self) -> io::Result<String> {
        loop {
            if let Some(at) = self.buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=at).collect();
                return Ok(String::from_utf8_lossy(line.trim_ascii()).into_owned());
            }
            if self.buf.len() > 200 {
                return Err(io::Error::other("line too long"));
            }
            let mut b = [0u8; 256];
            match self.conn.read(&mut b)? {
                0 => return Err(io::Error::other("closed")),
                n => self.buf.extend_from_slice(b.get(..n).unwrap_or_default()),
            }
        }
    }
}

fn taken(st: &State) -> String {
    let mut seats: Vec<u8> = st.leases.keys().copied().collect();
    seats.sort_unstable();
    if seats.is_empty() {
        return "none".into();
    }
    seats
        .iter()
        .map(|s| {
            format!(
                "{s}{}",
                if st.projector == Some(*s) {
                    " (projector)"
                } else {
                    ""
                }
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Returns the connection for [`crate::hang_up`], which the caller runs once the lease is free.
fn serve(sh: &Shared, conn: TcpStream, peer: String) -> Option<TcpStream> {
    let keep = conn.try_clone().ok();
    let _ = conn.set_read_timeout(Some(sh.cfg.silent));
    let _ = conn.set_write_timeout(Some(sh.cfg.silent));
    let mut lease: Option<(u8, u64)> = None;
    let _ = session(sh, conn, &peer, &mut lease);
    if let Some((seat, id)) = lease {
        let mut st = lock(&sh.state);
        if st.leases.get(&seat).is_some_and(|l| l.1 == id) {
            st.leases.remove(&seat);
            sh.cfg
                .freed
                .fetch_or(crate::seat_bit(seat), Ordering::Relaxed);
            if st.projector == Some(seat) {
                st.projector = None;
            }
            (sh.log)(&format!(
                "{peer}: seat {seat} free again - taken now: {}",
                taken(&st)
            ));
        }
    }
    keep
}

fn session(
    sh: &Shared,
    conn: TcpStream,
    peer: &str,
    lease: &mut Option<(u8, u64)>,
) -> io::Result<()> {
    let log = &sh.log;
    let e1011 = sh.cfg.edition == Edition::E1011;
    let mut lines = Lines {
        conn: conn.try_clone()?,
        buf: Vec::new(),
    };
    let mut out = conn;
    let line = lines.read()?;
    let ip = peer.rsplit_once(':').map_or(peer, |p| p.0);
    if e1011 && line.split_whitespace().eq(["HOLD"]) {
        // the projector box: held? (no seat taken)
        let held = sh.held.load(Ordering::Relaxed);
        return out.write_all(if held { b"HOLD 1\n" } else { b"HOLD 0\n" });
    }
    let rooms = sh.cfg.vs.is_some() && !sh.cfg.tunnel;
    match line.split_whitespace().collect::<Vec<_>>()[..] {
        // an arcade's own desk behind its tunnel (loopback is many guests, so no per-address limits there) seats its
        // own PCs only: rooms live on the public lobby
        ["CREATE" | "JOIN" | "SHOP" | "READY" | "CLOSE", ..] if sh.cfg.tunnel => {
            return out.write_all(b"ERR rooms are on the lobby\n");
        }
        ["LOBBY", edition] => return lobby_answer(sh, ip, edition, &mut out),
        // admin, from this machine only, and never behind a tunnel (there loopback is the guests)
        ["OCCUPANCY"] if !sh.cfg.tunnel && loopback(ip) => return occupancy(sh, &mut out),
        ["OCCUPANCY"] => return out.write_all(b"ERR admin\n"),
        ["RESERVE" | "CREATE" | "JOIN", ..] if sh.slow(ip, Instant::now()) => {
            return out.write_all(b"ERR slow\n");
        }
        ["RESERVE", id] => return reserve(sh, id, None, &mut out),
        ["RESERVE", id, n] => {
            return match n.parse().ok().filter(|n| SEATS.contains(n)) {
                Some(n) => reserve(sh, id, Some(n), &mut out),
                None => out.write_all(b"ERR seat\n"),
            };
        }
        // older Launchers send problem reports here: refused at once, nothing read or kept
        ["REPORT", ..] => {
            return out
                .write_all(b"NO logs are not collected - save them and send the file yourself\n");
        }
        ["HEARTBEAT", t] => return heartbeat(sh, t, &mut out),
        ["RELEASE", t] => return release(sh, t, &mut out),
        // VS rooms only beside a game server's matcher (`all`, 2017-18); else these words are unknown (ERR below)
        ["CREATE", "vs"] if rooms => return create(sh, ip, false, &mut out),
        ["CREATE", "vs", "open"] if rooms => return create(sh, ip, true, &mut out),
        ["READY", id, t] if rooms => return ready(sh, id, t, &mut out),
        ["CLOSE", id, t] if rooms || !e1011 => return close(sh, id, t, &mut out),
        // 2017-18 arcade rooms: no matcher needed, the arcade's own desk seats its PCs; the wire tokens `CREATE shop`
        // and `SHOP` are kept from before the arcade rename, as 0.6.x clients send them
        ["CREATE", "shop", host] if !e1011 => {
            return create_arcade(
                sh,
                ip,
                host,
                None,
                false,
                String::new(),
                false,
                Kind::Arcade,
                8,
                &mut out,
            );
        }
        ["CREATE", "shop", host, "public"] if !e1011 => {
            return create_arcade(
                sh,
                ip,
                host,
                None,
                true,
                String::new(),
                false,
                Kind::Arcade,
                8,
                &mut out,
            );
        }
        // the host's room secret, then public or private and maybe a name: the secret gets its last code again
        [
            "CREATE",
            "shop",
            host,
            secret,
            vis @ ("public" | "private"),
            ref name @ ..,
        ] if !e1011 && lobby::valid_room_secret(secret) => {
            let name = lobby::arcade_name(&name.join(" "));
            let public = vis == "public";
            return create_arcade(
                sh,
                ip,
                host,
                Some(secret),
                public,
                name,
                false,
                Kind::Arcade,
                8,
                &mut out,
            );
        }
        // a named room: the rest of the line is its name
        [
            "CREATE",
            "shop",
            host,
            vis @ ("public" | "private"),
            ref name @ ..,
        ] if !e1011 => {
            let name = lobby::arcade_name(&name.join(" "));
            return create_arcade(
                sh,
                ip,
                host,
                None,
                vis == "public",
                name,
                false,
                Kind::Arcade,
                8,
                &mut out,
            );
        }
        // a server that hosts the arcade and plays no game (forza-arcade): no room seat of its own, guests on 1-8
        [
            "CREATE",
            "seatless",
            host,
            vis @ ("public" | "private"),
            ref name @ ..,
        ] if !e1011 => {
            let name = lobby::arcade_name(&name.join(" "));
            return create_arcade(
                sh,
                ip,
                host,
                None,
                vis == "public",
                name,
                true,
                Kind::Arcade,
                8,
                &mut out,
            );
        }
        // WCCF 2005-06 rooms on the 2017-18 desk: host on no seat (seat 0), guests 1..=MAX, same caps and limits
        // as the arcade rooms and counted together with them
        [
            "CREATE",
            "0506",
            host,
            max,
            vis @ ("public" | "private"),
            ref name @ ..,
        ] if !e1011 => {
            let Some(max) = max.parse::<u8>().ok().filter(|m| SEATS.contains(m)) else {
                return out.write_all(b"ERR max\n");
            };
            let name = lobby::arcade_name(&name.join(" "));
            return create_arcade(
                sh,
                ip,
                host,
                None,
                vis == "public",
                name,
                true,
                Kind::Wccf0506,
                max,
                &mut out,
            );
        }
        ["JOIN", "0506", code] if !e1011 => {
            return join_arcade(sh, ip, code, None, Kind::Wccf0506, &mut out);
        }
        ["JOIN", "0506", code, n] if !e1011 => {
            return match n.parse().ok().filter(|n| SEATS.contains(n)) {
                Some(n) => join_arcade(sh, ip, code, Some(n), Kind::Wccf0506, &mut out),
                None => out.write_all(b"ERR seat\n"),
            };
        }
        ["JOIN", code] if !e1011 => {
            return join_arcade(sh, ip, code, None, Kind::Arcade, &mut out);
        }
        ["JOIN", code, n] if !e1011 => {
            return match n.parse().ok().filter(|n| SEATS.contains(n)) {
                Some(n) => join_arcade(sh, ip, code, Some(n), Kind::Arcade, &mut out),
                None => out.write_all(b"ERR seat\n"),
            };
        }
        ["SHOP", t] if !e1011 => return arcade_peers(sh, t, None, &mut out),
        ["SHOP", t, own] if !e1011 => return arcade_peers(sh, t, Some(own), &mut out),
        // an arcade guest's own club, to the host's store and back (forza::online::club checks every record)
        ["CLUB", ..] if !e1011 => {
            let Some(db) = &sh.cfg.club_db else {
                return out.write_all(format!("NO {}\n", forza::online::club::NO_STORE).as_bytes());
            };
            let public = sh.cfg.club_public;
            // the game server's allowlist holds for the clubs brought to it as well
            if public
                && let Some(allow) = &sh.cfg.club_allow
                && !ip.parse().is_ok_and(|a| allow.0(a))
            {
                return out.write_all(b"NO not allowed on this server\n");
            }
            // no seat holds a public server's uploads back: the per-address ask limit does
            if public && line.starts_with("CLUB PUT") && sh.slow(ip, Instant::now()) {
                return out.write_all(b"NO slow\n");
            }
            let held = |s: u8| lock(&sh.state).leases.contains_key(&s);
            // a cards file it cannot read counts every Aime id as the host's own: nothing kept is replaced
            let own = |aime: u32| {
                sh.cfg.club_cards.as_ref().is_some_and(|f| {
                    forza::standins::aimedb::Db::open(f.clone())
                        .ok()
                        .is_none_or(|db| db.holds(aime))
                })
            };
            // a public server never evicts the copy of a card on its game server
            let playing = |aime: u32| sh.cfg.sessions.as_ref().is_some_and(|s| s.holds(aime));
            let said = forza::online::club::serve(
                db,
                &line,
                std::mem::take(&mut lines.buf),
                &mut out,
                &held,
                &own,
                public.then_some(&playing as &dyn Fn(u32) -> bool),
            )?;
            if !said.is_empty() {
                log(&format!("{peer}: {said}"));
            }
            return Ok(());
        }
        _ => {}
    }
    // `WANT ... DMATH d`: the PC's match engine math; every seat must run the same (forza::online::seat::dmath_token)
    let (line, dmath) = match line.split_whitespace().collect::<Vec<_>>()[..] {
        [.., "DMATH", d] => (
            line.rsplitn(3, char::is_whitespace)
                .last()
                .unwrap_or("")
                .to_string(),
            d.to_string(),
        ),
        _ => (line, seat::NO_DMATH.to_string()),
    };
    // `WANT ... TICKET t` claims the seat `RESERVE` held
    let (line, ticket) = match line.split_whitespace().collect::<Vec<_>>()[..] {
        [.., "TICKET", t] => (
            line.rsplitn(3, char::is_whitespace)
                .last()
                .unwrap_or("")
                .to_string(),
            Some(t.to_string()),
        ),
        _ => (line, None),
    };
    let (line, relay) = kit_words(&line);
    {
        let mut st = lock(&sh.state);
        expire(sh, &mut st, Instant::now());
        let others: BTreeMap<u32, String> = if e1011 {
            lock(&sh.in_game).now()
        } else {
            BTreeMap::new()
        }
        .into_iter()
        .filter(|(_, a)| a != ip)
        .collect();
        let busy = |st: &State, s: u8| {
            st.leases.contains_key(&s)
                || st.reserved.contains_key(&s)
                || others.contains_key(&u32::from(s))
        };
        if let Some(theirs) = seat::dmath_clash(&dmath, st.leases.values().map(|l| l.2.as_str())) {
            log(&format!(
                "{peer}: refused - det-math {dmath}, a seat here runs {theirs}"
            ));
            return out.write_all(format!("ERR dmath {theirs} {dmath}\n").as_bytes());
        }
        let want = Want::parse(&line);
        let seat = if let Some(t) = ticket {
            let held = st
                .reserved
                .iter()
                .find(|(_, (k, _))| *k == t)
                .map(|(s, _)| *s);
            let (Some(want), Some(seat)) = (want, held) else {
                return out.write_all(b"ERR ticket\n");
            };
            if let Want::Seat(n) = want
                && n != seat
            {
                return out.write_all(Reply::Taken(n).line().as_bytes());
            }
            st.reserved.remove(&seat);
            // the seat may have been taken since RESERVE: the reservation is gone, the client asks again
            if st.leases.contains_key(&seat) || others.contains_key(&u32::from(seat)) {
                return out.write_all(Reply::Taken(seat).line().as_bytes());
            }
            seat
        } else {
            match want {
                Some(Want::Any) => {
                    let Some(seat) = SEATS.clone().find(|&s| !busy(&st, s)) else {
                        out.write_all(Reply::Full.line().as_bytes())?;
                        log(&format!("{peer}: no seat - all 8 taken"));
                        return Ok(());
                    };
                    let skipped: Vec<u8> = SEATS
                        .clone()
                        .filter(|&s| {
                            s < seat
                                && !st.leases.contains_key(&s)
                                && others.contains_key(&u32::from(s))
                        })
                        .collect();
                    if !skipped.is_empty() {
                        let seats = skipped
                            .iter()
                            .map(u8::to_string)
                            .collect::<Vec<_>>()
                            .join(", ");
                        let addrs = skipped
                            .iter()
                            .filter_map(|s| others.get(&u32::from(*s)).map(String::as_str))
                            .collect::<Vec<_>>()
                            .join(", ");
                        log(&format!(
                            "{peer}: seat {seats} skipped - in the game ({addrs}) with no lease"
                        ));
                    }
                    seat
                }
                Some(Want::Seat(n)) => {
                    if busy(&st, n) {
                        out.write_all(Reply::Taken(n).line().as_bytes())?;
                        let by = match others.get(&u32::from(n)) {
                            Some(a)
                                if !st.leases.contains_key(&n) && !st.reserved.contains_key(&n) =>
                            {
                                format!(" (in the game by {a})")
                            }
                            _ => String::new(),
                        };
                        log(&format!("{peer}: seat {n} refused - taken{by}"));
                        return Ok(());
                    }
                    n
                }
                None => {
                    return out.write_all(
                        Reply::Err("say WANT or WANT SEAT n".into())
                            .line()
                            .as_bytes(),
                    );
                }
            }
        };
        st.next_id += 1;
        let id = st.next_id;
        st.leases.insert(seat, (peer.to_string(), id, dmath));
        sh.cfg
            .freed
            .fetch_and(!crate::seat_bit(seat), Ordering::Relaxed);
        *lease = Some((seat, id));
        let show = !e1011 && st.projector.is_none();
        if show {
            st.projector = Some(seat);
        }
        let answer = if e1011 && relay {
            format!("SEAT {seat} PROJECTOR {}\n", sh.cfg.projector_port)
        } else {
            Reply::Seat {
                seat,
                projector: show,
            }
            .line()
        };
        out.write_all(answer.as_bytes())?;
        log(&format!(
            "{peer}: seat {seat}{} - taken now: {}",
            if show { " + the projector" } else { "" },
            taken(&st)
        ));
    }
    loop {
        if lines.read()? == "PING" {
            out.write_all(b"PONG\n")?;
        }
    }
}

/// Takes off the words the upstream kits' `seat.py` adds: `WANT [SEAT n] [RELAY] [CARD c] [TOKEN t]`, read from
/// the end as `seat_desk.py` does. Returns the rest and whether `RELAY` was there (the PC shows the projector through
/// the projector relay). The token is not checked (Forza-WCCF does not use it to identify a player) and the card is not kept (only
/// the upstream witness read it, from `leases.json`; this desk writes no `leases.json`).
fn kit_words(line: &str) -> (String, bool) {
    let mut w: Vec<&str> = line.split_whitespace().collect();
    if let Some([_, "TOKEN", _]) = w.get(w.len().saturating_sub(3)..) {
        w.truncate(w.len() - 2);
    }
    if let Some(&[_, "CARD", c]) = w.get(w.len().saturating_sub(3)..)
        && c.bytes().all(|b| b.is_ascii_digit())
    {
        w.truncate(w.len() - 2);
    }
    let relay = w.last() == Some(&"RELAY");
    if relay {
        w.pop();
    }
    (w.join(" "), relay)
}

/// Seats in use: led by a lease, held by a reservation, or in the game (2010-11).
fn used(sh: &Shared, st: &State) -> Vec<u8> {
    let game = if sh.cfg.edition == Edition::E1011 {
        lock(&sh.in_game).now()
    } else {
        BTreeMap::new()
    };
    SEATS
        .filter(|s| {
            st.leases.contains_key(s)
                || st.reserved.contains_key(s)
                || game.contains_key(&u32::from(*s))
        })
        .collect()
}

/// `OCCUPANCY` (loopback admin, the ovh1 deploy's `apply-idle`): who is on this desk, in one line,
/// `OCCUPANCY players=N desk=D arcade=A vs=V cup=C`, N the sum. desk: the lobby row's seats (leases, reservations,
/// game-server cards); arcade: every arcade room's seats, public or private, but those of rooms made from this
/// machine; vs: VS room seats; cup: the guests of rooms made from this machine (the hourly cup's host program sits
/// on their seat 1). Unlike `LOBBY` it is never cached and lists private rooms.
fn occupancy(sh: &Shared, out: &mut TcpStream) -> io::Result<()> {
    let line = {
        let mut st = lock(&sh.state);
        expire(sh, &mut st, Instant::now());
        let desk = used(sh, &st)
            .len()
            .max(sh.cfg.sessions.as_ref().map_or(0, |s| s.cards()));
        let vs: usize = st
            .rooms
            .iter()
            .map(|r| r.seats.iter().flatten().count())
            .sum();
        let (arcade, cup) = st.arcades.seated(loopback);
        format!(
            "OCCUPANCY players={} desk={desk} arcade={arcade} vs={vs} cup={cup}\n",
            desk + arcade + vs + cup
        )
    };
    out.write_all(line.as_bytes())
}

/// `LOBBY edition`: this desk's arcade as the one JSON line, then the hang-up. `LOBBY 2005-06` (on a 2017-18 desk)
/// lists only the public 2005-06 rooms (`max` = MAX, edition `2005-06`), not the desk's own arcade or VS rooms. The
/// answer holds no address, card number, Aime id or name of a person; ids are random per run.
fn lobby_answer(sh: &Shared, ip: &str, edition: &str, out: &mut TcpStream) -> io::Result<()> {
    let own = sh.cfg.edition.name();
    let desk = edition == own;
    // 2005-06 rooms are listed by a 2017-18 desk only; the 2010-11 desk knows no 2005-06 lobby
    let rooms_0506 = edition == lobby::LOBBY_0506 && sh.cfg.edition == Edition::E1718;
    if !desk && !rooms_0506 {
        return out.write_all(b"ERR edition\n");
    }
    let now = Instant::now();
    {
        let mut seen = lock(&sh.lobby_seen);
        seen.retain(|_, t| now.duration_since(*t) < sh.cfg.lobby_gap.max(Duration::from_secs(60)));
        if per_address(sh.cfg.tunnel, ip)
            && seen
                .insert(ip.to_string(), now)
                .is_some_and(|t| now.duration_since(t) < sh.cfg.lobby_gap)
        {
            return out.write_all(b"ERR slow\n");
        }
    }
    let mut cache = lock(&sh.lobby_cached);
    cache.retain(|e, _| e.as_str() == own || e.as_str() == lobby::LOBBY_0506);
    if let Some((at, line)) = cache.get(edition)
        && now.duration_since(*at) < sh.cfg.lobby_cache
    {
        return out.write_all(line.as_bytes());
    }
    let (arcades, vs) = if rooms_0506 {
        let rooms = {
            let mut st = lock(&sh.state);
            expire(sh, &mut st, now);
            st.arcades.listed(Kind::Wccf0506)
        };
        (rooms, Vec::<VsRoom>::new())
    } else {
        let (seats, vs, rooms) = {
            let mut st = lock(&sh.state);
            expire(sh, &mut st, now);
            (
                // the larger, not the sum: one PC may hold a seat lease and a card on the game server
                used(sh, &st)
                    .len()
                    .max(sh.cfg.sessions.as_ref().map_or(0, |s| s.cards()))
                    .min(SEATS.count()) as u8,
                st.rooms.iter().map(vs_room).collect(),
                st.arcades.listed(Kind::Arcade),
            )
        };
        let (phase, next_entry) = lock(&sh.in_game).phase(now);
        let arcade = Arcade {
            id: sh.arcade_id.clone(),
            name: sh.cfg.name.chars().take(24).collect(),
            seats,
            max: SEATS.count() as u8,
            // Control's states: 0 boot, 1 ENTRY (seats open), 2 CR_DATA_WAIT, 3 MATCHING_WAIT, 4 MATCHING, 5 GAME,
            // 6 GAME_RESULT_WAIT, 7 GAME_RESULT. From 2 to 6 a PC that connects waits for the next ENTRY; in 7 and 1 it
            // can sit down, so those stay OPEN.
            state: if seats >= 8 {
                ArcadeState::Full
            } else if phase.is_some_and(|p| (2..=6).contains(&p)) {
                ArcadeState::InMatch
            } else {
                ArcadeState::Open
            },
            next_entry,
            lang: sh.cfg.lang.clone(),
            room: false,
        };
        (std::iter::once(arcade).chain(rooms).collect(), vs)
    };
    let answer = Lobby {
        v: lobby::VERSION,
        edition: if rooms_0506 {
            lobby::LOBBY_0506.into()
        } else {
            own.into()
        },
        at: unix_now(),
        arcades,
        vs,
        notice: notice(sh, unix_now()),
    }
    .line();
    debug_assert!(answer.len() <= lobby::MAX_ANSWER);
    cache.insert(edition.to_owned(), (now, answer.clone()));
    drop(cache);
    out.write_all(answer.as_bytes())
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// A notice and when it is live (Unix seconds, either end open).
type Notice = (ServerNotice, Option<i64>, Option<i64>);

/// A notice's `start`/`end` as the desk wants it: an operator's local time or a bare date cannot be placed on the
/// clock, so it is refused (with this text in the log) rather than guessed.
const NOTICE_DATE: &str = "an RFC 3339 date with an offset, such as 2026-11-05T23:00:00+01:00";

/// The notice file's words ([`DeskConfig::notice`]), cleaned ([`ServerNotice::clean`]).
fn read_notice(raw: &[u8]) -> Result<Notice, String> {
    use time::{OffsetDateTime, format_description::well_known::Rfc3339};
    let v: serde_json::Value = serde_json::from_slice(raw).map_err(|e| e.to_string())?;
    let when = |k: &str| {
        // present but not an RFC 3339 string with an offset (a number, a local time, a bare date): an error, never
        // an open window. The notice is dropped and the desk's log names the field and the wanted form.
        v.get(k)
            .map(|t| {
                let t = t
                    .as_str()
                    .ok_or(format!("{k}: not a string, want {NOTICE_DATE}"))?;
                OffsetDateTime::parse(t, &Rfc3339)
                    .map_err(|e| format!("{k}: {e}, want {NOTICE_DATE}"))
            })
            .transpose()
            .map(|t| t.map(OffsetDateTime::unix_timestamp))
    };
    let n = serde_json::from_value::<ServerNotice>(v.clone())
        .map_err(|e| e.to_string())?
        .clean()
        .ok_or("no id or no English text")?;
    Ok((n, when("start")?, when("end")?))
}

/// The notice live at `now` (Unix seconds): the file read again when its modified time changed, a log line each time.
fn notice(sh: &Shared, now: u64) -> Option<ServerNotice> {
    let path = sh.cfg.notice.as_ref()?;
    let stamp = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let mut cached = lock(&sh.notice);
    if cached.as_ref().is_none_or(|(t, _)| *t != stamp) {
        let read = stamp.map(|_| {
            std::fs::read(path)
                .map_err(|e| e.to_string())
                .and_then(|b| read_notice(&b))
        });
        let shown = path.display();
        match &read {
            Some(Ok((n, ..))) => (sh.log)(&format!("notice: {shown} read, id {}", n.id)),
            Some(Err(e)) => (sh.log)(&format!("notice: {shown} unreadable ({e}) - no notice")),
            None if cached.is_some() => (sh.log)(&format!("notice: {shown} gone - no notice")),
            None => {}
        }
        *cached = Some((stamp, read.and_then(Result::ok)));
    }
    let (n, start, end) = cached.as_ref()?.1.as_ref()?;
    let now = i64::try_from(now).unwrap_or(i64::MAX);
    (start.is_none_or(|s| now >= s) && end.is_none_or(|e| now < e)).then(|| n.clone())
}

/// A room as the lobby shows it: random id, code and club ids, the ready flags; never a ticket or an address.
fn vs_room(r: &Room) -> VsRoom {
    let occupants: Vec<Occupant> = (1u8..)
        .zip(&r.seats)
        .filter_map(|(seat, s)| {
            s.as_ref().map(|s| Occupant {
                seat,
                club: s.club.clone(),
                ready: s.ready,
            })
        })
        .collect();
    VsRoom {
        id: r.id.clone(),
        code: r.code.clone(),
        players: occupants.len() as u8,
        max: 2,
        kind: 2,
        lang: None,
        occupants,
    }
}

fn sitter(sh: &Shared, now: Instant) -> Sitter {
    Sitter {
        ticket: random_hex(8),
        club: code(4),
        ready: false,
        end: now + sh.cfg.reserve_lease,
    }
}

/// `CREATE vs` -> `ROOM id code t 1` (this PC on seat 1) or `FULL`. `CREATE vs open` sits down on seat 2 of the
/// oldest open room still waiting (`ROOM id code t 2`), else makes an open room.
fn create(sh: &Shared, ip: &str, open: bool, out: &mut TcpStream) -> io::Result<()> {
    let now = Instant::now();
    let mut st = lock(&sh.state);
    expire(sh, &mut st, now);
    if open && let Some(r) = st.rooms.iter_mut().find(|r| r.open && r.seats[1].is_none()) {
        let s = sitter(sh, now);
        sh.bind(&s.ticket, Some(r.key));
        let reply = Created::Room {
            id: r.id.clone(),
            code: r.code.clone(),
            ticket: s.ticket.clone(),
            seat: 2,
        };
        r.seats[1] = Some(s);
        (sh.log)(&format!("VS room {}: paired from the open pool", r.code));
        drop(st);
        return out.write_all(reply.line().as_bytes());
    }
    let mine = st.rooms.iter().filter(|r| r.by == ip).count();
    if st.rooms.len() + st.arcades.len() >= sh.cfg.max_rooms
        || (mine >= sh.cfg.vs_rooms_per_address && per_address(sh.cfg.tunnel, ip))
    {
        drop(st);
        return out.write_all(Created::Full.line().as_bytes());
    }
    let id = loop {
        let id = random_hex(4);
        if id != sh.arcade_id && st.rooms.iter().all(|r| r.id != id) && !st.arcades.has_id(&id) {
            break id;
        }
    };
    let code = loop {
        let c = code(4);
        if st.rooms.iter().all(|r| r.code != c) {
            break c;
        }
    };
    let s = sitter(sh, now);
    #[allow(
        clippy::expect_used,
        reason = "no OS randomness: panics the session thread; the connection closes and no key is issued"
    )]
    let key = getrandom::u64().expect("the OS has randomness");
    sh.bind(&s.ticket, Some(key));
    let reply = Created::Room {
        id: id.clone(),
        code: code.clone(),
        ticket: s.ticket.clone(),
        seat: 1,
    };
    st.rooms.push(Room {
        id,
        code: code.clone(),
        open,
        key,
        by: ip.to_owned(),
        seats: [Some(s), None],
    });
    (sh.log)(&format!(
        "VS room {code}: made{} - {} rooms",
        if open { " (open pool)" } else { "" },
        st.rooms.len()
    ));
    drop(st);
    out.write_all(reply.line().as_bytes())
}

/// `CREATE shop ID [SECRET] [public]` (or `... public|private NAME...`) -> `ROOM id code t 1` (the host PC on seat 1;
/// `seatless` from `CREATE seatless`: `ROOM id code t 0`, a host on no seat),
/// `FULL` (the desk's rooms, or this address's [`DeskConfig::arcade_rooms_per_address`]), `ERR id` (not a tunnel id)
/// or `ERR host` (that tunnel id or secret holds a live room already: one room per host). A `secret` gets its last
/// room's code.
#[allow(clippy::too_many_arguments)]
fn create_arcade(
    sh: &Shared,
    ip: &str,
    host: &str,
    secret: Option<&str>,
    public: bool,
    name: String,
    seatless: bool,
    kind: Kind,
    max: u8,
    out: &mut TcpStream,
) -> io::Result<()> {
    if !crate::arcade_room::valid_id(host) {
        return out.write_all(b"ERR id\n");
    }
    // the desk keeps only the hash: the secret goes in no log or list
    let secret: Option<crate::arcade_room::SecretHash> =
        secret.map(|s| sha2::Sha256::digest(s.to_ascii_lowercase().as_bytes()).into());
    let now = Instant::now();
    let mut st = lock(&sh.state);
    expire(sh, &mut st, now);
    // one live room per host and per secret; a quiet one is replaced (by its secret, or without one from its
    // address), before the caps count that room
    let quiet = |stale| {
        (now + sh.cfg.reserve_lease)
            .checked_sub(stale)
            .unwrap_or(now)
    };
    let (quiet, old_quiet) = (quiet(sh.cfg.host_stale), quiet(sh.cfg.old_host_stale));
    match st
        .arcades
        .replace_stale(host, ip, secret.as_ref(), quiet, old_quiet)
    {
        crate::arcade_room::Prior::Alive => {
            drop(st);
            return out.write_all(b"ERR host\n");
        }
        crate::arcade_room::Prior::Replaced(old) => {
            (sh.log)(&format!(
                "arcade room {old}: replaced by its host's new room"
            ));
        }
        crate::arcade_room::Prior::None => {}
    }
    if st.rooms.len() + st.arcades.len() >= sh.cfg.max_rooms
        || (st.arcades.count_by(ip) >= sh.cfg.arcade_rooms_per_address
            && per_address(sh.cfg.tunnel, ip))
    {
        drop(st);
        return out.write_all(Created::Full.line().as_bytes());
    }
    // a host back from a restart keeps its code: its guests have that one
    let mut kept = secret.as_ref().and_then(|s| st.arcades.kept_code(s));
    let (id, code) = loop {
        let id = random_hex(4);
        let code = kept
            .clone()
            .unwrap_or_else(|| code(crate::arcade_room::CODE_LEN));
        let vs = st.rooms.iter().any(|r| r.id == id || r.code == code);
        if id != sh.arcade_id && !vs && !st.arcades.holds(&id, &code, secret.as_ref()) {
            break (id, code);
        }
        // no other room holds a kept code; after a clash anyway, a fresh one rather than an endless loop
        kept = None;
    };
    let ticket = random_hex(8);
    let reply = Created::Room {
        id: id.clone(),
        code: code.clone(),
        ticket: ticket.clone(),
        seat: u8::from(!seatless),
    };
    st.arcades.create(
        id,
        code.clone(),
        host,
        ip,
        secret,
        public,
        name,
        ticket,
        now + sh.cfg.reserve_lease,
        seatless,
        kind,
        max,
    );
    (sh.log)(&format!(
        "arcade room {code}: made{} - {} arcade rooms",
        if seatless { " (seatless host)" } else { "" },
        st.arcades.len()
    ));
    drop(st);
    out.write_all(reply.line().as_bytes())
}

/// `JOIN [0506] CODE|ID [n]` -> `TICKET t n`, `FULL`, `TAKEN` or `CLOSED`: a guest seat in a `kind` room, by its
/// code or a listed room's id; a private room's id counts as a wrong code, and another kind's room as no room.
fn join_arcade(
    sh: &Shared,
    ip: &str,
    code: &str,
    seat: Option<u8>,
    kind: Kind,
    out: &mut TcpStream,
) -> io::Result<()> {
    let now = Instant::now();
    let mut st = lock(&sh.state);
    expire(sh, &mut st, now);
    // wrong codes: this address's own budget, and a high desk-wide ceiling
    let mut by = lock(&sh.join_fails_by);
    by.retain(|_, (t, _)| now.duration_since(*t) < sh.cfg.join_fail_address_window);
    let mine = by.entry(ip.to_owned()).or_insert((now, 0));
    let mut all = lock(&sh.join_fails);
    if now.duration_since(all.0) >= sh.cfg.join_fail_window {
        *all = (now, 0);
    }
    if mine.1 >= sh.cfg.join_fail_per_address || all.1 >= sh.cfg.join_fail_limit {
        drop((all, by, st));
        return out.write_all(b"ERR slow\n");
    }
    let reply = st
        .arcades
        .join(kind, code, seat, random_hex(8), now + sh.cfg.reserve_lease);
    if reply == Reserved::Closed {
        mine.1 += 1;
        all.1 += 1;
        if all.1 == sh.cfg.join_fail_limit {
            (sh.log)(&format!(
                "arcade rooms: {} wrong codes from all addresses in {} s, JOIN slowed for the rest of it",
                all.1,
                sh.cfg.join_fail_window.as_secs()
            ));
        }
    }
    drop((all, by));
    drop(st);
    out.write_all(reply.line().as_bytes())
}

/// `SHOP t [ID]` -> `HOST id` (a guest's ticket, its own id kept), `GUESTS id ...` (the host's) or `GONE`.
fn arcade_peers(sh: &Shared, t: &str, own: Option<&str>, out: &mut TcpStream) -> io::Result<()> {
    if own.is_some_and(|o| !crate::arcade_room::valid_id(o)) {
        return out.write_all(b"ERR id\n");
    }
    let mut st = lock(&sh.state);
    expire(sh, &mut st, Instant::now());
    let peers = st.arcades.peers(t, own);
    drop(st);
    match peers {
        Some(p) => out.write_all(p.line().as_bytes()),
        None => out.write_all(b"GONE\n"),
    }
}

/// The room `id` and the seat (0 host, 1 guest) whose ticket is `t`.
fn sat(st: &mut State, id: &str, t: &str) -> Option<(usize, usize)> {
    let r = st.rooms.iter().position(|r| r.id == id)?;
    let s = st
        .rooms
        .get(r)?
        .seats
        .iter()
        .position(|s| s.as_ref().is_some_and(|s| s.ticket == t))?;
    Some((r, s))
}

/// `READY id t` -> `OK` (the ticket's seat is ready) or `GONE`.
fn ready(sh: &Shared, id: &str, t: &str, out: &mut TcpStream) -> io::Result<()> {
    let mut st = lock(&sh.state);
    expire(sh, &mut st, Instant::now());
    let ok = sat(&mut st, id, t)
        .and_then(|(r, s)| st.rooms.get_mut(r)?.seats.get_mut(s)?.as_mut())
        .map(|g| g.ready = true);
    drop(st);
    out.write_all(if ok.is_some() { b"OK\n" } else { b"GONE\n" })
}

/// `CLOSE id t` -> `OK` or `GONE`: the host's ticket closes the room (the guest's ticket goes too, its `HEARTBEAT`
/// then answers `GONE`); a guest's ticket leaves its seat.
fn close(sh: &Shared, id: &str, t: &str, out: &mut TcpStream) -> io::Result<()> {
    let mut st = lock(&sh.state);
    expire(sh, &mut st, Instant::now());
    if let Some(closed) = st.arcades.leave(Some(id), t) {
        if let Some(code) = closed {
            (sh.log)(&format!("arcade room {code}: closed by its host"));
        }
        drop(st);
        return out.write_all(b"OK\n");
    }
    let ok = sat(&mut st, id, t).map(|at| leave(sh, &mut st, at));
    drop(st);
    out.write_all(if ok.is_some() { b"OK\n" } else { b"GONE\n" })
}

/// Seat `s` of room `r` leaves: the host takes the room with it.
fn leave(sh: &Shared, st: &mut State, (r, s): (usize, usize)) {
    if s == 0 {
        let room = st.rooms.remove(r);
        sh.drop_room(&room);
    } else if let Some(g) = st.rooms.get_mut(r).and_then(|room| room.seats[1].take()) {
        sh.bind(&g.ticket, None);
    }
}

/// `RESERVE id [n]`: a ticket for the lowest free seat (or seat n) for the lease, `FULL`, `TAKEN` (n is busy) or
/// `CLOSED` (not this desk's arcade).
fn reserve(sh: &Shared, id: &str, seat: Option<u8>, out: &mut TcpStream) -> io::Result<()> {
    let mut st = lock(&sh.state);
    let now = Instant::now();
    expire(sh, &mut st, now);
    let reply = if st.arcades.has_id(id) {
        // an arcade room is joined with JOIN (its code, or a public row's id), never RESERVE
        Reserved::Closed
    } else if let Some(r) = st.rooms.iter_mut().find(|r| r.id == id) {
        // a VS room: the guest's seat 2 only
        match (seat, &r.seats[1]) {
            (Some(n), _) if n != 2 => Reserved::Taken,
            (Some(_), Some(_)) => Reserved::Taken,
            (None, Some(_)) => Reserved::Full,
            (_, None) => {
                let s = sitter(sh, now);
                sh.bind(&s.ticket, Some(r.key));
                let ticket = s.ticket.clone();
                r.seats[1] = Some(s);
                Reserved::Ticket { ticket, seat: 2 }
            }
        }
    } else if id != sh.arcade_id {
        Reserved::Closed
    } else {
        let busy = used(sh, &st);
        match seat {
            Some(n) if busy.contains(&n) => Reserved::Taken,
            Some(n) => take(&mut st, n, now, sh.cfg.reserve_lease),
            None => match SEATS.clone().find(|s| !busy.contains(s)) {
                Some(n) => take(&mut st, n, now, sh.cfg.reserve_lease),
                None => Reserved::Full,
            },
        }
    };
    drop(st);
    out.write_all(reply.line().as_bytes())
}

fn take(st: &mut State, seat: u8, now: Instant, lease: Duration) -> Reserved {
    let ticket = random_hex(8);
    st.reserved.insert(seat, (ticket.clone(), now + lease));
    Reserved::Ticket { ticket, seat }
}

/// `HEARTBEAT t` -> `OK` (lease extended) or `GONE`.
fn heartbeat(sh: &Shared, t: &str, out: &mut TcpStream) -> io::Result<()> {
    let mut st = lock(&sh.state);
    let now = Instant::now();
    expire(sh, &mut st, now);
    let end = now + sh.cfg.reserve_lease;
    let s = &mut *st;
    let ok = s
        .reserved
        .values_mut()
        .map(|(k, e)| (&*k, e))
        .chain(
            s.rooms
                .iter_mut()
                .flat_map(|r| r.seats.iter_mut().flatten())
                .map(|s| (&s.ticket, &mut s.end)),
        )
        .find(|(k, _)| *k == t)
        .map(|(_, e)| *e = end)
        .is_some()
        || s.arcades.heartbeat(t, end);
    drop(st);
    out.write_all(if ok { b"OK\n" } else { b"GONE\n" })
}

/// `RELEASE t` -> `OK` (the seat is free at once) or `GONE`. The ticket is the secret, so only its holder gets here.
fn release(sh: &Shared, t: &str, out: &mut TcpStream) -> io::Result<()> {
    let mut st = lock(&sh.state);
    expire(sh, &mut st, Instant::now());
    let had = st.reserved.len();
    st.reserved.retain(|_, (k, _)| k != t);
    let in_room = st.rooms.iter().enumerate().find_map(|(r, room)| {
        let s = room
            .seats
            .iter()
            .position(|s| s.as_ref().is_some_and(|s| s.ticket == t))?;
        Some((r, s))
    });
    if let Some(at) = in_room {
        leave(sh, &mut st, at);
    }
    let arcade = st.arcades.leave(None, t);
    if let Some(Some(code)) = &arcade {
        (sh.log)(&format!("arcade room {code}: closed by its host"));
    }
    let ok = st.reserved.len() < had || in_room.is_some() || arcade.is_some();
    drop(st);
    out.write_all(if ok { b"OK\n" } else { b"GONE\n" })
}

/// A connection's place in [`MAX_OPEN`] and [`MAX_PER_IP`], given back when dropped. It is held through `serve` and
/// the hang-up after it, so connections the desk is still hanging up on count too.
struct Slot {
    open: Arc<Mutex<HashMap<String, usize>>>,
    ip: String,
}

impl Slot {
    /// `None` when the desk is full or `ip` holds its share ([`per_address`] decides whether the share applies).
    fn take(open: &Arc<Mutex<HashMap<String, usize>>>, ip: String, tunnel: bool) -> Option<Slot> {
        let mut map = lock(open);
        if map.values().sum::<usize>() >= MAX_OPEN {
            return None;
        }
        let n = map.entry(ip.clone()).or_default();
        if *n >= MAX_PER_IP && per_address(tunnel, &ip) {
            return None;
        }
        *n += 1;
        Some(Slot {
            open: open.clone(),
            ip,
        })
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut map = lock(&self.open);
        if let Some(n) = map.get_mut(&self.ip) {
            *n -= 1;
            if *n == 0 {
                map.remove(&self.ip);
            }
        }
    }
}

/// Runs `work` on its own thread, holding `slot` until it ends. When `spawn` fails (no threads or memory left),
/// `work` and `slot` are dropped at once, with the connection `work` owns, and the accept loop goes on.
fn spawn_in(
    slot: Slot,
    work: impl FnOnce() + Send + 'static,
    spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> io::Result<()>,
) -> io::Result<()> {
    spawn(Box::new(move || {
        let _slot = slot;
        work();
    }))
}

/// Starts the desk. Err(io error) when the port cannot be bound (the caller logs "cannot listen ...").
pub fn start(cfg: DeskConfig, log: Log) -> io::Result<Handle> {
    let listener = TcpListener::bind((cfg.bind.as_str(), cfg.port))?;
    let addr = listener.local_addr()?;
    let e1011 = cfg.edition == Edition::E1011;
    let sh = Arc::new(Shared {
        in_game: Mutex::new(InGame::new(cfg.control_log.clone().filter(|_| e1011))),
        cfg,
        log: log.clone(),
        state: Mutex::default(),
        held: AtomicBool::new(false),
        arcade_id: random_hex(4),
        lobby_seen: Mutex::default(),
        lobby_cached: Mutex::default(),
        notice: Mutex::default(),
        open: Arc::default(),
        asks: Mutex::default(),
        join_fails: Mutex::new((Instant::now(), 0)),
        join_fails_by: Mutex::default(),
    });
    log(&format!(
        "seat broker listening on TCP {}: seats 1-8, {}",
        addr.port(),
        if e1011 {
            "no projector for the PCs"
        } else {
            "the first PC also shows the projector"
        }
    ));
    let stop = Arc::new(AtomicBool::new(false));
    let mut threads = vec![];
    let mut tickers = vec![];
    let hold_ip = sh
        .cfg
        .hold_file
        .as_deref()
        .filter(|_| e1011)
        .and_then(read_hold_ip)
        // nothing in this repo obeys `HOLD` and the desk no longer touches the firewall: only the test hook holds
        .filter(|_| sh.cfg.hold_fw_test.is_some());
    if let Some(ip) = hold_ip {
        let mut hold = Hold {
            ip,
            held: None,
            fails: 0,
        };
        hold.tick(&sh); // at once: the box must not be the first in
        let (tx, rx) = mpsc::channel::<()>();
        tickers.push(tx);
        let (sh, every) = (sh.clone(), sh.cfg.hold_every);
        threads.push(thread::spawn(move || {
            while rx.recv_timeout(every) == Err(mpsc::RecvTimeoutError::Timeout) {
                hold.tick(&sh);
            }
        }));
    }
    if let Some(sessions) = sh.cfg.sessions.clone() {
        let (tx, rx) = mpsc::channel::<()>();
        tickers.push(tx);
        let (sh, every) = (sh.clone(), sh.cfg.summary_every);
        threads.push(thread::spawn(move || {
            while rx.recv_timeout(every) == Err(mpsc::RecvTimeoutError::Timeout) {
                if let Some(line) = sessions.summary() {
                    let (vs, arcades) = {
                        let mut st = lock(&sh.state);
                        expire(&sh, &mut st, Instant::now());
                        (st.rooms.len(), st.arcades.len())
                    };
                    (sh.log)(&format!(
                        "{line}; lobby: {vs} VS room(s), {arcades} arcade room(s)"
                    ));
                }
            }
        }));
    }
    let stopped = stop.clone();
    threads.push(thread::spawn(move || {
        let (log, mut said) = (sh.log.clone(), None);
        for conn in listener.incoming() {
            if stopped.load(Ordering::Relaxed) {
                break;
            }
            let conn = match conn {
                Ok(c) => c,
                // out of handles (EMFILE): wait for some to close instead of spinning
                Err(_) => {
                    thread::sleep(Duration::from_millis(50));
                    continue;
                }
            };
            let Ok(peer) = conn.peer_addr() else { continue };
            // none left: dropped without an answer, nothing to lose to a reset
            let Some(slot) = Slot::take(&sh.open, peer.ip().to_string(), sh.cfg.tunnel) else {
                continue;
            };
            let sh = sh.clone();
            let work = move || {
                // the lease is free before we wait for the PC to read our last line; the slot is held to the end
                if let Some(keep) = serve(&sh, conn, peer.to_string()) {
                    crate::hang_up(keep);
                }
            };
            if let Err(e) = spawn_in(slot, work, |f| thread::Builder::new().spawn(f).map(drop))
                && forza::service::once_a_minute(&mut said)
            {
                log(&format!("{peer}: dropped, cannot start a thread ({e})"));
            }
        }
    }));
    Ok(Handle::new(addr, stop, true, threads, tickers))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// A thread the OS refuses must cost the desk that one connection only: its slot comes back, nothing panics,
    /// and the next connection gets a slot and a thread.
    #[test]
    fn a_failed_spawn_drops_the_connection_and_frees_its_slot() {
        let open = Arc::default();
        let ran = Arc::new(AtomicBool::new(false));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut pc = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (conn, _) = listener.accept().unwrap();
        let slot = Slot::take(&open, "203.0.113.9".into(), false).unwrap();
        let r = ran.clone();
        let failed = spawn_in(
            slot,
            move || {
                let _conn = conn;
                r.store(true, Ordering::Relaxed);
            },
            |_| Err(io::Error::other("no threads left")),
        );
        assert!(failed.is_err() && !ran.load(Ordering::Relaxed));
        assert!(open.lock().unwrap().is_empty(), "the slot is given back");
        pc.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        assert_eq!(
            pc.read(&mut [0u8; 1]).unwrap(),
            0,
            "the connection is closed"
        );
        let slot = Slot::take(&open, "203.0.113.9".into(), false).unwrap();
        let (tx, rx) = mpsc::channel();
        spawn_in(
            slot,
            move || tx.send(()).unwrap(),
            |f| thread::Builder::new().spawn(f).map(drop),
        )
        .unwrap();
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
    }

    #[test]
    fn slots_stop_at_the_per_address_share_but_not_behind_a_tunnel() {
        let open = Arc::default();
        let held: Vec<Slot> = (0..MAX_PER_IP)
            .map(|_| Slot::take(&open, "203.0.113.9".into(), false).unwrap())
            .collect();
        assert!(Slot::take(&open, "203.0.113.9".into(), false).is_none());
        assert!(Slot::take(&open, "203.0.113.10".into(), false).is_some());
        let tunnel: Vec<Slot> = (0..MAX_PER_IP + 1)
            .map(|_| Slot::take(&open, "127.0.0.1".into(), true).unwrap())
            .collect();
        drop((held, tunnel));
        assert!(open.lock().unwrap().is_empty());
    }

    /// Behind an arcade tunnel the guests all come from loopback: the per-address limits leave them to the tunnel's
    /// own caps. Any other desk limits loopback as any address.
    #[test]
    fn per_address_limits_skip_loopback_behind_a_tunnel() {
        assert!(!per_address(true, "127.0.0.1") && !per_address(true, "127.4.5.6"));
        assert!(!per_address(true, "::1"));
        assert!(per_address(true, "192.168.1.20") && per_address(true, "203.0.113.9"));
        assert!(
            per_address(true, "not an address"),
            "anything odd stays limited"
        );
        assert!(per_address(false, "127.0.0.1") && per_address(false, "192.168.1.20"));
    }

    fn tmp(what: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("forza_deskunit_{what}_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d.join("game.log")
    }

    fn step(from: &str, to: &str) -> String {
        format!("state  {from} -> {to} :whatever\n")
    }

    #[test]
    fn kit_words_come_off_as_seat_desk_py_reads_them() {
        let k = |l: &str| kit_words(l);
        assert_eq!(k("WANT"), ("WANT".into(), false));
        assert_eq!(k("WANT RELAY"), ("WANT".into(), true));
        assert_eq!(
            k("WANT SEAT 3 RELAY CARD 12345678 TOKEN ab"),
            ("WANT SEAT 3".into(), true)
        );
        assert_eq!(k("WANT CARD 12345678"), ("WANT".into(), false));
        assert_eq!(k("WANT CARD x"), ("WANT CARD x".into(), false)); // not a card id: ERR, as the Python
        assert_eq!(k("WANT TOKEN"), ("WANT TOKEN".into(), false));
        assert_eq!(k(""), (String::new(), false));
    }

    #[test]
    fn lobby_phase_follows_control_states() {
        let path = tmp("lobby_phase");
        let mut log = std::fs::File::create(&path).unwrap();
        let mut g = InGame::new(Some(path.clone()));
        let t0 = Instant::now();
        assert_eq!(g.phase(t0), (None, None));

        write!(
            log,
            "noise\nstate garbage\nstate  A(x) -> B(y)\n{}",
            step("PRJ_BOOT_WAIT(0)", "ENTRY(1)")
        )
        .unwrap();
        assert_eq!(g.phase(t0), (Some(1), Some(0)));
        write!(log, "{}", step("ENTRY(1)", "CR_DATA_WAIT(2)")).unwrap();
        assert_eq!(g.phase(t0 + Duration::from_secs(120)), (Some(2), None));
        for (to, n) in [
            ("MATCHING_WAIT(3)", 3),
            ("MATCHING(4)", 4),
            ("GAME(5)", 5),
            ("GAME_RESULT_WAIT(6)", 6),
        ] {
            write!(log, "{}", step("X(0)", to)).unwrap();
            assert_eq!(g.phase(t0 + Duration::from_secs(130)).0, Some(n));
        }
        write!(log, "{}", step("GAME_RESULT_WAIT(6)", "GAME_RESULT(7)")).unwrap();
        assert_eq!(g.phase(t0 + Duration::from_secs(300)).0, Some(7));

        // second ENTRY 400 s after the first: cycle 400 s
        write!(log, "{}partial", step("GAME_RESULT(7)", "ENTRY(1)")).unwrap();
        assert_eq!(g.phase(t0 + Duration::from_secs(400)), (Some(1), Some(0)));
        write!(log, " line\n{}", step("ENTRY(1)", "CR_DATA_WAIT(2)")).unwrap();
        assert_eq!(g.phase(t0 + Duration::from_secs(520)), (Some(2), Some(280)));
        assert_eq!(g.phase(t0 + Duration::from_secs(900)), (Some(2), Some(0))); // overdue: never negative
    }

    #[test]
    fn restart_log_forgets_the_old_run() {
        let path = tmp("restart_log");
        std::fs::write(&path, step("ENTRY(1)", "GAME(5)") + &"x".repeat(200) + "\n").unwrap();
        let mut g = InGame::new(Some(path.clone()));
        assert_eq!(g.phase(Instant::now()).0, Some(5));
        std::fs::write(&path, step("PRJ_BOOT_WAIT(0)", "ENTRY(1)")).unwrap(); // shorter: a new run
        assert_eq!(g.phase(Instant::now()), (Some(1), Some(0)));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(g.phase(Instant::now()), (None, None));
    }

    /// A `start` that is not an RFC 3339 date with an offset drops the whole notice (the log carries the reason),
    /// so an operator's local time never turns into a window nobody expected.
    #[test]
    fn a_notice_date_without_an_offset_drops_the_notice_with_the_reason() {
        let body = r#""id":"n1","en":"Server update""#;
        let read = |field: &str, value: &str| {
            read_notice(format!(r#"{{{body},"{field}":{value}}}"#).as_bytes())
        };
        let (_, start, end) =
            read("start", r#""2026-11-05T23:00:00+01:00""#).expect("a date with an offset");
        assert!(start.is_some() && end.is_none());
        for (field, value) in [
            ("start", r#""2026-11-05T23:00:00""#),
            ("end", r#""2026-11-05""#),
            ("start", "1762372800"),
        ] {
            let e = read(field, value).expect_err("dropped, not taken as open");
            assert!(
                e.starts_with(&format!("{field}: ")) && e.contains("RFC 3339"),
                "{e} names neither the field nor the wanted form"
            );
        }
    }

    #[test]
    fn a_backlog_read_in_one_go_gives_no_cycle() {
        let path = tmp("backlog");
        std::fs::write(
            &path,
            step("A(0)", "ENTRY(1)") + &step("ENTRY(1)", "GAME(5)") + &step("GAME(5)", "ENTRY(1)"),
        )
        .unwrap();
        assert_eq!(
            InGame::new(Some(path)).phase(Instant::now()),
            (Some(1), Some(0))
        );
    }
}
