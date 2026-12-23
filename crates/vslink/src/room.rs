//! The 2005-06 lobby room a `wccf0506-link host --game` keeps (`CREATE 0506`) and the join a
//! `wccf0506-link join --game --room/--code` makes (`JOIN 0506`, `SHOP`), smaller than the Launcher's `HostRoom`
//! because this program has one room and no window. The host's tunnel admits only the guests the room names: at each
//! guest connection the room's worker asks the desk (`SHOP` with the host's ticket), at most once a second shared by
//! waiting guests; a guest already admitted stays, and comes back within [`LOST_AFTER`] of a broken link; one that
//! left, or lost its link for longer, must be on the desk's list again. A lost room (`GONE`) leaves the running game and its guests alone:
//! the worker makes a new room (`CREATE 0506`) at once, then every [`RETRY_EVERY`] seconds until it works, and reports
//! it through the room hook.

use crate::core::EndpointId;
use crate::error_code::ErrorCode;
use crate::naomi::{self, Admit, Door, LOST_AFTER, Verdict};
use forza::online::lobby::{self, Created, Lobby, Peers, Reserved};
use forza::service::Log;
use std::collections::HashMap;
use std::fmt;
use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// The project's 2017-18 lobby server, whose desk also holds the WCCF 2005-06 rooms
/// (`crates/launcher/src/lobby.rs` `PROJECT_SERVER_1718`; the Launcher crate is not ours to use).
pub const DEFAULT_LOBBY: &str = "lobby.wccf.it:20032";
/// The lobby's port when `--lobby` names only a host.
pub const LOBBY_PORT: u16 = 20032;

/// How often the room's worker refreshes its guest list (and notices a lost room) when nobody waits at the door.
const GUESTS_EVERY: Duration = Duration::from_secs(10);
/// At most one guest-list ask per this time, however many guests knock.
const ASK_GAP: Duration = Duration::from_secs(1);
/// How long a guest at the door waits for the desk's answer before the host refuses it.
const ADMIT_WAIT: Duration = Duration::from_secs(12);
/// Between attempts to make a new room after the desk lost the old one.
pub const RETRY_EVERY: Duration = Duration::from_secs(30);

/// Why `--lobby` gave no address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LobbyAddrError {
    /// Not `HOST:PORT`, or a bad port.
    Usage(String),
    /// The host name did not resolve.
    Unreachable(String),
}

impl fmt::Display for LobbyAddrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LobbyAddrError::Usage(e) | LobbyAddrError::Unreachable(e) => f.write_str(e),
        }
    }
}

/// `text` as the lobby's address: `host:port`, a bare host using [`LOBBY_PORT`].
pub fn lobby_addr(text: &str) -> Result<SocketAddr, LobbyAddrError> {
    let text = text.trim();
    let bad = || LobbyAddrError::Usage(format!("--lobby {text}: not HOST:PORT"));
    let (host, port) = match text.rsplit_once(':') {
        Some((host, port)) => {
            let port: u16 = port.parse().ok().filter(|p| *p != 0).ok_or_else(bad)?;
            (host, port)
        }
        None => (text, LOBBY_PORT),
    };
    if host.is_empty()
        || host.len() > 253
        || host.contains(char::is_whitespace)
        || host.contains(':')
    {
        return Err(bad());
    }
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|e| LobbyAddrError::Unreachable(format!("{text}: {e}")))?
        .collect();
    addrs
        .iter()
        .copied()
        .find(SocketAddr::is_ipv4)
        .or_else(|| addrs.first().copied())
        .ok_or_else(|| LobbyAddrError::Unreachable(format!("{text}: no address")))
}

/// Words the lobby server answered with a fixed error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RoomError {
    /// The desk did not answer (or no address).
    Unreachable(String),
    /// `ERR slow`: too many asks from this address.
    Busy,
    /// `ERR host`: the desk holds a live room for this tunnel id.
    Hosting,
    /// Any other `ERR` to the 2005-06 word: a desk from before the room words, or a word error.
    Old(String),
    /// Every guest seat is taken (`FULL`), or on create the desk holds too many rooms.
    Full,
    /// No room has that id or code (`CLOSED`), or it closed between `JOIN` and `SHOP`.
    Closed,
    /// Another error.
    Other(String),
}

impl RoomError {
    /// The fixed error word the Hub translates.
    pub fn code(&self) -> ErrorCode {
        match self {
            RoomError::Unreachable(_) => ErrorCode::LobbyUnreachable,
            RoomError::Busy => ErrorCode::LobbyBusy,
            RoomError::Hosting => ErrorCode::AlreadyHosting,
            RoomError::Old(_) => ErrorCode::LobbyOld,
            RoomError::Full => ErrorCode::RoomFull,
            RoomError::Closed => ErrorCode::RoomClosed,
            RoomError::Other(_) => ErrorCode::Lobby,
        }
    }

    /// The line for the log and the error event's message.
    pub fn message(&self) -> &str {
        match self {
            RoomError::Unreachable(e) | RoomError::Old(e) | RoomError::Other(e) => e,
            RoomError::Busy => "ERR slow",
            RoomError::Hosting => "ERR host",
            RoomError::Full => "the room is full",
            RoomError::Closed => "the room is closed",
        }
    }
}

impl fmt::Display for RoomError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

fn classify(e: String) -> RoomError {
    match e.as_str() {
        "ERR slow" => RoomError::Busy,
        "ERR host" => RoomError::Hosting,
        _ if e.starts_with("ERR") => RoomError::Old(e),
        _ => RoomError::Unreachable(e),
    }
}

/// `LOBBY 2005-06`: the public rooms. The desk answers an address once in 2 s: a busy one is asked once more.
pub fn list_rooms(addr: SocketAddr) -> Result<Vec<RoomRow>, RoomError> {
    let ask = || lobby::fetch_0506(addr).map_err(classify);
    let lobby = match ask() {
        Err(RoomError::Busy) => {
            thread::sleep(Duration::from_millis(2100));
            ask()
        }
        answer => answer,
    }?;
    Ok(room_rows(&lobby))
}

/// A 2005-06 room made at the desk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatedRoom {
    pub id: String,
    pub code: String,
    pub ticket: String,
}

/// `CREATE 0506 ID MAX public|private [NAME...]`: the host's room, its host on no seat (seat 0).
pub fn create_room(
    addr: SocketAddr,
    host: &str,
    max: u8,
    public: bool,
    name: &str,
) -> Result<CreatedRoom, RoomError> {
    match lobby::create_0506(addr, host, max, public, name) {
        Ok(Created::Room {
            id, code, ticket, ..
        }) => Ok(CreatedRoom { id, code, ticket }),
        Ok(Created::Full) => Err(RoomError::Full),
        Err(e) => Err(classify(e)),
    }
}

/// A guest's seat in a 2005-06 room and the host's tunnel id the desk gave it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinedRoom {
    pub ticket: String,
    pub seat: u8,
    pub host: EndpointId,
}

/// `JOIN 0506 id_or_code`, then `SHOP ticket own_id`: the seat the desk gave and the host's tunnel id.
pub fn join_room(
    addr: SocketAddr,
    id_or_code: &str,
    own: &EndpointId,
) -> Result<JoinedRoom, RoomError> {
    let reserved = lobby::join_0506(addr, id_or_code, None).map_err(classify)?;
    let (ticket, seat) = match reserved {
        Reserved::Ticket { ticket, seat } => (ticket, seat),
        Reserved::Full | Reserved::Taken => return Err(RoomError::Full),
        Reserved::Closed => return Err(RoomError::Closed),
    };
    let own = naomi::id_text(own);
    match lobby::arcade_peers(addr, &ticket, Some(&own)) {
        Ok(Some(Peers::Host(host))) => match naomi::parse_id(&host) {
            Some(host) => Ok(JoinedRoom { ticket, seat, host }),
            None => {
                let _ = lobby::release(addr, &ticket);
                Err(RoomError::Other(format!(
                    "the desk named {host}: not a tunnel id"
                )))
            }
        },
        Ok(None) => Err(RoomError::Closed),
        Ok(Some(Peers::Guests(_))) => {
            let _ = lobby::release(addr, &ticket);
            Err(RoomError::Other("not a guest answer".into()))
        }
        Err(e) => {
            let _ = lobby::release(addr, &ticket);
            Err(classify(e))
        }
    }
}

/// One public 2005-06 room in the `rooms` event. The desk counts guests only: `players` is its `seats` plus the host,
/// `max` its MAX plus the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoomRow {
    pub id: String,
    pub name: String,
    pub players: u32,
    pub max: u32,
}

/// The `LOBBY 2005-06` answer as the Hub's `rooms` rows.
pub fn room_rows(lobby: &Lobby) -> Vec<RoomRow> {
    lobby
        .arcades
        .iter()
        .map(|a| RoomRow {
            id: a.id.clone(),
            name: a.name.clone(),
            players: u32::from(a.seats) + 1,
            max: u32::from(a.max) + 1,
        })
        .collect()
}

/// Called when the room's worker made a new room after the desk lost the old one.
pub type RoomHook = Arc<dyn Fn(&CreatedRoom) + Send + Sync>;

/// A guest this host let in.
#[derive(Default)]
struct Admitted {
    /// Its connections now (two for a moment, when a new one replaces the old).
    open: u32,
    /// After a broken link: until when it may come back without the desk's word.
    until: Option<Instant>,
}

impl Admitted {
    fn stays(&self) -> bool {
        self.open > 0 || self.until.is_some_and(|t| Instant::now() < t)
    }
}

/// What the room's worker and its tunnel's admit rule share.
#[derive(Default)]
struct RoomState {
    current: Option<CreatedRoom>,
    /// The guests the desk named last.
    guests: Vec<String>,
    /// Guests this host admitted; kept across a lost room so they stay.
    admitted: HashMap<String, Admitted>,
    /// Answers from the desk so far; a guest at the door waits for one asked after it came.
    asked: u64,
    /// A guest is waiting: ask now.
    want: bool,
    /// An ask cycle is on the wire (its answer may predate the guest's own `SHOP`).
    busy: bool,
    /// The last ask cycle got the desk's list (not an I/O error).
    fresh: bool,
    /// The desk lost the room (`GONE`); the game and its guests keep running.
    lost: bool,
    stop: bool,
}

/// The 2005-06 room this PC hosts: created at the desk, kept with heartbeats and its guest list, and remade when the
/// desk loses it. Dropping it stops the worker and closes the room (`CLOSE`).
pub struct HostRoom {
    addr: SocketAddr,
    state: Arc<(Mutex<RoomState>, Condvar)>,
    worker: Option<JoinHandle<()>>,
}

impl HostRoom {
    /// Makes the room on `addr` for the tunnel `host_id`, `max` guest seats (1-8), listed in `LOBBY 2005-06` when
    /// `public` under `name`. `on_room` hears every room made after the first.
    pub fn open(
        addr: SocketAddr,
        host_id: &str,
        max: u8,
        public: bool,
        name: &str,
        log: Log,
        on_room: RoomHook,
    ) -> Result<HostRoom, RoomError> {
        let made = create_room(addr, host_id, max, public, name)?;
        let state: Arc<(Mutex<RoomState>, Condvar)> = Arc::new((
            Mutex::new(RoomState {
                current: Some(made.clone()),
                ..RoomState::default()
            }),
            Condvar::new(),
        ));
        let worker_state = state.clone();
        let spec = RoomSpec {
            addr,
            host_id: host_id.to_owned(),
            max,
            public,
            name: name.to_owned(),
        };
        let worker = match thread::Builder::new()
            .name("vslink-room".into())
            .spawn(move || work(spec, worker_state, log, on_room))
        {
            Ok(worker) => worker,
            Err(e) => {
                let _ = lobby::close(addr, &made.id, &made.ticket);
                return Err(RoomError::Other(format!("the room worker: {e}")));
            }
        };
        Ok(HostRoom {
            addr,
            state,
            worker: Some(worker),
        })
    }

    /// The room right now, when the desk has one.
    pub fn current(&self) -> Option<CreatedRoom> {
        let st = self.state.0.lock().unwrap_or_else(PoisonError::into_inner);
        st.current.clone()
    }

    /// Whether the desk currently holds no room for this host.
    pub fn lost(&self) -> bool {
        self.state
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .lost
    }

    /// The tunnel's admit rule: a guest that is here already or whose link broke less than [`LOST_AFTER`] ago, or one
    /// the desk names in its room. One not on the last list waits (at most [`ADMIT_WAIT`]) for an answer the worker
    /// asked after it came; a fresh list without it, or a lost room: not in the room. No fresh answer in time: no answer
    /// (the guest is refused `lobby_unreachable`).
    pub fn admit(&self) -> Admit {
        Arc::new(RoomDoor(self.state.clone()))
    }
}

struct RoomDoor(Arc<(Mutex<RoomState>, Condvar)>);

impl RoomDoor {
    fn ask(&self, id: &str) -> Verdict {
        let (lock, cv) = &*self.0;
        let mut st = lock.lock().unwrap_or_else(PoisonError::into_inner);
        let stays = |s: &RoomState| s.admitted.get(id).is_some_and(Admitted::stays);
        let named = |s: &RoomState| s.guests.iter().any(|g| g == id);
        if stays(&st) {
            return Verdict::In;
        }
        if st.stop || st.lost {
            return Verdict::NotInRoom;
        }
        if named(&st) {
            return Verdict::In;
        }
        // an answer already on the wire may predate this guest's `SHOP`: wait for the one after it
        let target = st.asked + if st.busy { 2 } else { 1 };
        st.want = true;
        cv.notify_all();
        let (st, _) = cv
            .wait_timeout_while(st, ADMIT_WAIT, |s| {
                s.asked < target && !s.stop && !s.lost && !stays(s)
            })
            .unwrap_or_else(PoisonError::into_inner);
        if stays(&st) {
            Verdict::In
        } else if st.stop || st.lost {
            Verdict::NotInRoom
        } else if named(&st) {
            Verdict::In
        } else if st.asked < target || !st.fresh {
            Verdict::NoAnswer
        } else {
            Verdict::NotInRoom
        }
    }
}

impl Door for RoomDoor {
    fn admit(&self, id: &EndpointId) -> Verdict {
        let id = naomi::id_text(id);
        let verdict = self.ask(&id);
        if verdict == Verdict::In {
            let mut st = self.0.0.lock().unwrap_or_else(PoisonError::into_inner);
            st.admitted.entry(id).or_default().open += 1;
        }
        verdict
    }

    fn left(&self, id: &EndpointId, broken: bool) {
        let id = naomi::id_text(id);
        let mut st = self.0.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(a) = st.admitted.get_mut(&id) {
            a.open = a.open.saturating_sub(1);
            a.until = broken.then(|| Instant::now() + LOST_AFTER);
            if a.open == 0 {
                st.guests.retain(|g| *g != id); // the list may be from before it left
            }
        }
        st.admitted.retain(|_, a| a.stays());
    }
}

impl Drop for HostRoom {
    fn drop(&mut self) {
        let (lock, cv) = &*self.state;
        {
            let mut st = lock.lock().unwrap_or_else(PoisonError::into_inner);
            st.stop = true;
            st.want = false;
        }
        cv.notify_all();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        let current = lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .current
            .take();
        if let Some(c) = current {
            let _ = lobby::close(self.addr, &c.id, &c.ticket);
        }
    }
}

enum Action {
    Cycle(CreatedRoom),
    Recreate,
}

struct RoomSpec {
    addr: SocketAddr,
    host_id: String,
    max: u8,
    public: bool,
    name: String,
}

fn work(spec: RoomSpec, state: Arc<(Mutex<RoomState>, Condvar)>, log: Log, on_room: RoomHook) {
    let addr = spec.addr;
    let (lock, cv) = &*state;
    let every = Duration::from_secs(lobby::HEARTBEAT_EVERY);
    let mut beat_at = Instant::now() + every;
    let mut list_at = Instant::now() + GUESTS_EVERY;
    let mut asked_at: Option<Instant> = None;
    let mut retry_at: Option<Instant> = None;
    let mut failing = false;
    loop {
        let action = {
            let mut st = lock.lock().unwrap_or_else(PoisonError::into_inner);
            if st.stop {
                return;
            }
            if st.lost {
                let at = *retry_at.get_or_insert_with(Instant::now);
                while !st.stop {
                    let now = Instant::now();
                    if now >= at {
                        break;
                    }
                    st = cv
                        .wait_timeout(st, at.saturating_duration_since(now))
                        .unwrap_or_else(PoisonError::into_inner)
                        .0;
                }
                if st.stop {
                    return;
                }
                Action::Recreate
            } else {
                let Some(cur) = st.current.clone() else {
                    st.lost = true;
                    continue;
                };
                loop {
                    if st.stop {
                        return;
                    }
                    let now = Instant::now();
                    let soonest = asked_at.map_or(now, |t| t + ASK_GAP);
                    let list_due = if st.want {
                        soonest
                    } else {
                        list_at.max(soonest)
                    };
                    let due = beat_at.min(list_due);
                    if now >= due {
                        break;
                    }
                    st = cv
                        .wait_timeout(st, due.saturating_duration_since(now))
                        .unwrap_or_else(PoisonError::into_inner)
                        .0;
                }
                Action::Cycle(cur)
            }
        };
        match action {
            Action::Recreate => {
                match create_room(addr, &spec.host_id, spec.max, spec.public, &spec.name) {
                    Ok(made) => {
                        let mut st = lock.lock().unwrap_or_else(PoisonError::into_inner);
                        if st.stop {
                            drop(st);
                            let _ = lobby::close(addr, &made.id, &made.ticket);
                            return;
                        }
                        st.current = Some(made.clone());
                        st.lost = false;
                        st.guests.clear();
                        st.fresh = false;
                        st.want = false;
                        st.busy = false;
                        retry_at = None;
                        failing = false;
                        beat_at = Instant::now() + every;
                        list_at = Instant::now() + GUESTS_EVERY;
                        asked_at = None;
                        drop(st);
                        cv.notify_all();
                        log(&format!(
                            "room {}: the lobby lost the old one; made a new room {}",
                            made.code, made.id
                        ));
                        on_room(&made);
                    }
                    Err(e) => {
                        log(&format!(
                            "room: the lobby did not take a new room ({}); trying again in {} s",
                            e.message(),
                            RETRY_EVERY.as_secs()
                        ));
                        retry_at = Some(Instant::now() + RETRY_EVERY);
                    }
                }
            }
            Action::Cycle(cur) => {
                let do_beat = Instant::now() >= beat_at;
                let ticket = cur.ticket;
                let code = cur.code;
                {
                    let mut st = lock.lock().unwrap_or_else(PoisonError::into_inner);
                    if st.stop {
                        return;
                    }
                    st.busy = true;
                    st.want = false;
                }
                let mut gone = false;
                let mut err: Option<String> = None;
                if do_beat {
                    beat_at = Instant::now() + every;
                    match lobby::heartbeat(addr, &ticket) {
                        Ok(false) => gone = true,
                        Ok(true) => {}
                        Err(e) => err = Some(e),
                    }
                }
                let stopping = lock.lock().unwrap_or_else(PoisonError::into_inner).stop;
                let guests = if gone || stopping {
                    None
                } else {
                    list_at = Instant::now() + GUESTS_EVERY;
                    asked_at = Some(Instant::now());
                    match lobby::arcade_peers(addr, &ticket, None) {
                        Ok(Some(Peers::Guests(g))) => Some(g),
                        Ok(None) => {
                            gone = true;
                            None
                        }
                        Ok(Some(other)) => {
                            err = Some(format!("not a host answer: {}", other.line().trim()));
                            None
                        }
                        Err(e) => {
                            err = Some(e);
                            None
                        }
                    }
                };
                match (&err, failing) {
                    (Some(e), false) => log(&format!(
                        "room {code}: the lobby did not answer ({e}); trying again"
                    )),
                    (None, true) => log(&format!("room {code}: the lobby answers again")),
                    _ => {}
                }
                failing = err.is_some();
                let mut st = lock.lock().unwrap_or_else(PoisonError::into_inner);
                if st.stop {
                    return;
                }
                st.asked += 1;
                st.busy = false;
                if gone {
                    st.current = None;
                    st.guests.clear();
                    st.fresh = false;
                    st.lost = true;
                    retry_at = Some(Instant::now());
                    drop(st);
                    cv.notify_all();
                    log(&format!(
                        "room {code}: the lobby no longer holds it; keeping the game and its guests, making a new room"
                    ));
                } else {
                    st.fresh = guests.is_some();
                    if let Some(g) = guests {
                        st.guests = g;
                    }
                    drop(st);
                    cv.notify_all();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lobby_addresses_take_host_port_or_the_default_port() {
        assert_eq!(
            lobby_addr("127.0.0.1:20032").unwrap(),
            "127.0.0.1:20032".parse().unwrap()
        );
        assert_eq!(
            lobby_addr("127.0.0.1").unwrap(),
            "127.0.0.1:20032".parse().unwrap()
        );
        assert_eq!(LOBBY_PORT, 20032);
        assert!(matches!(lobby_addr(""), Err(LobbyAddrError::Usage(_))));
        assert!(matches!(lobby_addr(":1"), Err(LobbyAddrError::Usage(_))));
        assert!(matches!(
            lobby_addr("127.0.0.1:0"),
            Err(LobbyAddrError::Usage(_))
        ));
        assert!(matches!(
            lobby_addr("127.0.0.1:x"),
            Err(LobbyAddrError::Usage(_))
        ));
        assert!(matches!(lobby_addr("a b:1"), Err(LobbyAddrError::Usage(_))));
    }

    #[test]
    fn room_rows_count_the_host_in_players_and_max() {
        let line = r#"{"v":1,"edition":"2005-06","at":1,"shops":[{"id":"r1","name":"Sala","seats":2,"max":4,"state":"open","room":true}]}"#;
        let lob = Lobby::parse(line).unwrap();
        assert_eq!(
            room_rows(&lob),
            [RoomRow {
                id: "r1".into(),
                name: "Sala".into(),
                players: 3,
                max: 5,
            }]
        );
    }
}
