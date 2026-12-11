//! Direct VS over the internet (ROADMAP M3), server side: the entry matcher behind messages 243-246 and the UDP
//! reflect service. Layouts are field tables from `docs/research/ONLINE-2017-18.md` and the M3 notes; offsets marked
//! A there are assumptions until a live capture.

use crate::service::{Handle, Log};
use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

const MAGIC: [u8; 8] = [0xF1, 0xC0, 0x80, 0x44, 0xB4, 0x9E, 0xDA, 0x3C];

/// What turns VS on: the reflect server address 202 hands out.
#[derive(Clone, Copy, Debug)]
pub struct VsConfig {
    pub public_ip: Ipv4Addr,
    pub reflect_port: u16,
    /// UDP port of the loopback reflect address (`127.0.0.1:<port>`) 202 gives to logins from a vslink-capable PC
    pub vslink_port: u16,
}

/// Entry window in seconds (answer 224 +8 and +12; the client needs >= 9).
pub const WINDOW_SECS: u32 = 40;
/// Waiting 243 entries in all, and from one address (an arcade's seats; a vslink PC has one).
const MAX_ENTRIES: usize = 256;
const MAX_ENTRIES_PER_PEER: usize = 8;
/// vslink PCs, EndpointIds and token registrations each kept at once ([`Links`]).
const MAX_LINKS: usize = 1024;
/// EndpointIds and token registrations one address may hold: an arcade's PCs behind one NAT, 8 seats each.
const MAX_LINKS_PER_PEER: usize = 64;
/// An entry lives this long after its 243 or its last 245: the control polls every 10 s, [`POLLS`] times (there is no
/// other cancel message).
const ENTRY_TTL: Duration = Duration::from_secs(10 * POLLS as u64 + 20);
/// 243 request and 246 answer sizes.
pub const ENTRY_LEN: usize = 280;
pub const MATCH_LEN: usize = 248;

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

/// The matching round id for 224 +4: one per window.
pub fn round(unix_secs: i64) -> u32 {
    (unix_secs.max(0) as u64 / u64::from(WINDOW_SECS)) as u32 & 0x7FFF_FFFF
}

/// 202 body (16 bytes, slot echo already in): the reflect address.
pub fn fill_login(body: &mut [u8], cfg: &VsConfig) {
    body[8..12].copy_from_slice(&cfg.public_ip.octets());
    body[12..14].copy_from_slice(&cfg.reflect_port.to_le_bytes());
}

/// 202 body for a login from a PC with a live vslink hello: the local sidecar answers the reflect probe.
pub fn fill_login_loopback(body: &mut [u8], cfg: &VsConfig) {
    body[8..12].copy_from_slice(&Ipv4Addr::LOCALHOST.octets());
    body[12..14].copy_from_slice(&cfg.vslink_port.to_le_bytes());
}

/// How many REQ_MATCH polls a client makes, 10 s apart, before its control commits the CPU fallback (GAME_CTRL byte
/// 19,740, client game state +0x5310; a received 0 replaces the client's default of 26 and means no polls, so no 245
/// and no pair). The first poll comes 10 s after the entry, so the fallback lands about 10 * POLLS s in: 90 s.
pub const POLLS: u8 = 9;
/// 238 payload offset of [`POLLS`] (GAME_CTRL starts at payload +16).
const POLLS_AT: usize = 16 + 19_740;
/// 238 payload (GAME_CTRL from +16): the relay thresholds in bytes 12, 14, 15 (payload +28 u16 ms, +30 and +31 u8
/// percent, A until a live capture) and the poll count. The Grand Trophy window (7,622 / 7,624, control
/// checkGrandTrophyOpen 0x4568A0) is open all day in every gamesvr's defaults: a closed one turns the VS game into a
/// friendly result with 243 +16 kbn 0.
pub fn fill_game_ctrl(body: &mut [u8]) {
    body[28..30].copy_from_slice(&200u16.to_le_bytes());
    body[30] = 20;
    body[31] = 50;
    body[POLLS_AT] = POLLS;
}

/// 224 body (92 bytes): round id and the entry window.
pub fn fill_round(body: &mut [u8], unix_secs: i64) {
    body[4..8].copy_from_slice(&round(unix_secs).to_le_bytes());
    body[8..12].copy_from_slice(&WINDOW_SECS.to_le_bytes());
    body[12..16].copy_from_slice(&WINDOW_SECS.to_le_bytes());
}

#[derive(Debug)]
struct Entry {
    req: [u8; ENTRY_LEN],
    /// The game server connection's address (the request's own +8 is whatever the sender wrote)
    peer: IpAddr,
    at: Instant,
    /// The 246 for this seat once paired (slot not yet echoed)
    pair: Option<[u8; MATCH_LEN]>,
    /// 245 polls answered without a pair; at [`POLLS`] the control has committed the CPU fallback
    polls: u8,
}

impl Entry {
    fn key(&self) -> (u32, u32, u32) {
        (
            u32_at(&self.req, 0),
            u32_at(&self.req, 44),
            u32_at(&self.req, 48),
        )
    }
    fn addr(&self) -> (u32, u16) {
        (u32_at(&self.req, 8), u16_at(&self.req, 12))
    }
    /// Past opponents' card ids, +172..+196 (+196 is the shop's country code, control 0x49EB60).
    fn history(&self) -> impl Iterator<Item = u32> + '_ {
        (0..6)
            .map(|i| u32_at(&self.req, 172 + 4 * i))
            .filter(|c| *c != 0)
    }
}

/// How long a vslink hello and a token registration live (vslink repeats the hello every 60 s).
const LINK_TTL: Duration = Duration::from_secs(600);

/// What vslink told gmsvr: which PCs run it, the EndpointId behind each token, and the lobby room ticket each
/// EndpointId's hello carried, and its match engine token; and what the desk told it: the room each live ticket sits
/// in.
#[derive(Debug, Default)]
struct Links {
    capable: HashMap<IpAddr, Instant>,
    /// Each EndpointId's address and last hello; `tickets` and `engines` hold only ids kept here.
    peers: HashMap<[u8; 32], (IpAddr, Instant)>,
    /// token -> the EndpointId it registered, when, and the address that registered it
    ids: HashMap<(u32, u16), ([u8; 32], Instant, IpAddr)>,
    tickets: HashMap<[u8; 32], (String, Instant)>,
    rooms: HashMap<String, u64>,
    engines: HashMap<[u8; 32], (String, Instant)>,
}

/// Where an entry may find its partner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pool {
    /// No room ticket: M3's open pool.
    Open,
    /// The PC holds a lobby room's ticket: only the other PC of that room.
    Room(u64),
    /// A room ticket the desk no longer holds (room closed, lease ended): pairs with nobody.
    Lost,
}

impl Links {
    /// The entry's pool: its token -> the EndpointId that registered it (902) -> the ticket that id's hello (900)
    /// carried -> the desk's room for that ticket.
    fn pool(&self, e: &Entry) -> Pool {
        let ticket = self
            .ids
            .get(&e.addr())
            .and_then(|(id, ..)| self.tickets.get(id));
        match ticket {
            None => Pool::Open,
            Some((t, _)) => self.rooms.get(t).map_or(Pool::Lost, |r| Pool::Room(*r)),
        }
    }

    /// The det-math token the entry's PC sent in its hello; None for an older vslink, or a PC without vslink.
    fn engine(&self, e: &Entry) -> Option<&str> {
        let (id, ..) = self.ids.get(&e.addr())?;
        self.engines.get(id).map(|(d, _)| d.as_str())
    }
}

/// The room ticket field of a vslink hello (900): payload +36..+52, ASCII, NUL-padded.
pub const HELLO_TICKET: std::ops::Range<usize> = 36..52;

/// The det-math token field of a vslink hello (900): payload +52..+72, ASCII, NUL-padded ([`super::seat::dmath_token`]).
pub const HELLO_DMATH: std::ops::Range<usize> = 52..72;

/// 901 status for a hello that carried a det-math token while a PC in its lobby VS room holds another (or none): the
/// hello is accepted, but the two never pair.
pub const HELLO_DMATH_DIFFERS: u32 = 2;

/// A vslink hello (900) payload: +4 the EndpointId, with a lobby VS room +36 its ticket (the `ROOM`/`TICKET`
/// answer's `t`, at most 16 bytes; ROADMAP "Online lobby view", `crates/server/README.md`), and +52 this PC's
/// det-math token: gmsvr pairs only PCs whose tokens match.
pub fn hello_payload(id: &[u8; 32], ticket: Option<&str>, dmath: Option<&str>) -> Vec<u8> {
    let len = if dmath.is_some() {
        HELLO_DMATH.end
    } else if ticket.is_some() {
        HELLO_TICKET.end
    } else {
        36
    };
    let mut p = vec![0u8; len];
    p[4..36].copy_from_slice(id);
    for (field, text) in [(HELLO_TICKET, ticket), (HELLO_DMATH, dmath)] {
        if let Some(t) = text {
            let n = t.len().min(field.len());
            p[field.start..field.start + n].copy_from_slice(&t.as_bytes()[..n]);
        }
    }
    p
}

/// The waiting 243 entries and the pairs made from them, plus the vslink registry.
#[derive(Debug, Default)]
pub struct Matcher {
    entries: Mutex<Vec<Entry>>,
    links: Mutex<Links>,
}

/// An address in 127/8 (`addr().0` holds the octets in memory order).
fn is_loopback(ip: u32) -> bool {
    ip.to_le_bytes()[0] == 127
}

/// A card id as 245 sends it (-1 for none) and 243 stores it (0).
fn card(c: u32) -> u32 {
    if c == u32::MAX { 0 } else { c }
}

/// Two entries may pair: both open, or both in the same lobby room. The round (+4) is not compared: each home takes
/// its own 224 and polls for about 90 s, so two homes rarely share one 40 s round, and the control checks no round
/// either. The class (kbn, +16) is the Grand Trophy class 1..4 (Area B..World A) or 0 (Local class, or no GT; control
/// 0x46C680): open entries of any two classes 1..4 pair (2026-11-04: few players online), 0 pairs only with 0 and
/// any other value with nothing, so in the open pool a Local coach never meets a GT class and plays the CPU. A room
/// pair was chosen by its players, so it also skips the class and the rematch history. Two entries of one card id never pair: both would be Home (246 +20 == +8).
fn compatible(a: &Entry, b: &Entry, pa: Pool, pb: Pool) -> bool {
    let room = match (pa, pb) {
        (Pool::Open, Pool::Open) => false,
        (Pool::Room(x), Pool::Room(y)) if x == y => true,
        _ => return false,
    };
    let (ca, cb) = (u32_at(&a.req, 44), u32_at(&b.req, 44));
    // a 246 with +12 not 0 and +122 not 1 blocks the seat's later 245s (control 0x448AD0); build sets +122 = 1 and
    // +12 = the partner's card, so that card must be a real id (not 0, not -1)
    ![0, u32::MAX].contains(&ca)
        && ![0, u32::MAX].contains(&cb)
        && ca != cb
        && (room || a.req[16].max(b.req[16]) <= 4 && (a.req[16] == 0) == (b.req[16] == 0))
        && is_loopback(a.addr().0) == is_loopback(b.addr().0)
        && (a.addr().0 != b.addr().0 || u32_at(&a.req, 48) != u32_at(&b.req, 48))
        && (room || !a.history().any(|c| c == cb) && !b.history().any(|c| c == ca))
}

/// Copies `src` into `dst` as a C string no longer than `dst` (NUL kept).
fn cstr(dst: &mut [u8], src: &[u8]) {
    let n = src
        .iter()
        .position(|b| *b == 0)
        .unwrap_or(src.len())
        .min(dst.len() - 1);
    dst[..n].copy_from_slice(&src[..n]);
}

/// The 246 for the seat of `me`, from its partner `other`'s entry. `home` is the Home seat's card id.
fn build(me: &Entry, other: &Entry, seed: u32, home: u32) -> [u8; MATCH_LEN] {
    let (m, o) = (&me.req, &other.req);
    let mut r = [0u8; MATCH_LEN];
    r[8..12].copy_from_slice(&m[44..48]);
    r[12..16].copy_from_slice(&o[44..48]);
    r[16..20].copy_from_slice(&o[8..12]);
    r[20..24].copy_from_slice(&home.to_le_bytes());
    cstr(&mut r[28..56], &o[112..140]);
    r[56..60].copy_from_slice(&o[48..52]);
    cstr(&mut r[60..116], &o[56..112]);
    r[116..120].copy_from_slice(&seed.to_le_bytes());
    r[120..122].copy_from_slice(&o[12..14]);
    r[122] = 1;
    r[123] = o[15];
    // ponytail: the notes call +124..+147 a "rearranged" copy; the rearrangement is not known, so a straight copy
    r[124..148].copy_from_slice(&o[148..172]);
    cstr(&mut r[148..204], &o[200..256]);
    r[204..216].copy_from_slice(&o[256..268]);
    // +216 feeds the opponent's seat id (+90, must stay < 10, control 0x467090)
    r[216..248].copy_from_slice(&o[16..48]);
    // the control stores +240 as the opponent's GT class (0x467588 -> userdata +1560); the 243 leaves request +40 at 0
    r[240..244].copy_from_slice(&u32::from(o[16]).to_le_bytes());
    r
}

impl Matcher {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Entry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn links(&self) -> std::sync::MutexGuard<'_, Links> {
        self.links.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A 900: `ip` runs vslink as EndpointId `id`; `ticket` is the lobby room ticket its hello carried (a hello
    /// without one takes the id back to the open pool), `dmath` its det-math token (None: an older vslink). Some(true)
    /// when another PC in the same lobby room holds a different token (or none): the room's two PCs will not pair.
    /// None when the hello is not kept: [`MAX_LINKS`] PCs or ids are known, or `ip` holds [`MAX_LINKS_PER_PEER`] ids.
    pub fn hello(
        &self,
        ip: IpAddr,
        id: [u8; 32],
        ticket: Option<&str>,
        dmath: Option<&str>,
        now: Instant,
    ) -> Option<bool> {
        let mut l = self.links();
        l.capable.retain(|_, t| now.duration_since(*t) < LINK_TTL);
        l.peers
            .retain(|_, (_, t)| now.duration_since(*t) < LINK_TTL);
        l.tickets
            .retain(|_, (_, t)| now.duration_since(*t) < LINK_TTL);
        l.engines
            .retain(|_, (_, t)| now.duration_since(*t) < LINK_TTL);
        // full: a new PC or EndpointId is not kept (it plays as a PC without vslink); known ones stay served, room
        // and engine included
        if !l.capable.contains_key(&ip) && l.capable.len() >= MAX_LINKS
            || !l.peers.contains_key(&id)
                && (l.peers.len() >= MAX_LINKS
                    || l.peers.values().filter(|(p, _)| *p == ip).count() >= MAX_LINKS_PER_PEER)
        {
            return None;
        }
        l.capable.insert(ip, now);
        l.peers.insert(id, (ip, now));
        // vslink registers a seat's token once per run: its hellos keep the registration (room, engine) alive; one
        // made from an address the PC no longer has ends with the TTL
        for (_, at, _) in l.ids.values_mut().filter(|(r, _, a)| *r == id && *a == ip) {
            *at = now;
        }
        match dmath.filter(|d| !d.is_empty()) {
            Some(d) => l.engines.insert(id, (d.to_owned(), now)),
            None => l.engines.remove(&id),
        };
        let Some(t) = ticket.filter(|t| !t.is_empty()) else {
            l.tickets.remove(&id);
            return Some(false);
        };
        l.tickets.insert(id, (t.to_owned(), now));
        let Some(room) = l.rooms.get(t) else {
            return Some(false);
        };
        let mine = l.engines.get(&id).map(|(d, _)| d);
        Some(l.tickets.iter().any(|(other, (ot, _))| {
            *other != id
                && l.rooms.get(ot) == Some(room)
                && l.engines.get(other).map(|(d, _)| d) != mine
        }))
    }

    /// The desk: `ticket` sits in the room `room` now (`None`: the ticket is gone). The two PCs holding one room's
    /// tickets pair only with each other.
    pub fn room_ticket(&self, ticket: &str, room: Option<u64>) {
        let mut l = self.links();
        match room {
            Some(r) => l.rooms.insert(ticket.to_owned(), r),
            None => l.rooms.remove(ticket),
        };
    }

    /// Whether `ip` said hello within [`LINK_TTL`].
    pub fn capable(&self, ip: IpAddr, now: Instant) -> bool {
        let mut l = self.links();
        l.capable.retain(|_, t| now.duration_since(*t) < LINK_TTL);
        l.capable.contains_key(&ip)
    }

    /// A 902 from `peer`: token (ip in memory order, port) -> EndpointId. First wins until the TTL; false only on a
    /// collision. A new token replaces the id's earlier one for the same seat from `peer` (the port is the seat: each
    /// vslink run mints a new token, and the id's hellos would keep the dead one alive). While [`MAX_LINKS`] are kept
    /// or `peer` holds [`MAX_LINKS_PER_PEER`], a new token is answered true but not kept: vslink (0.7.6 too) reads
    /// false as a collision and retries at once without end; unkept, the seat plays as a PC without vslink.
    pub fn register(&self, peer: IpAddr, ip: u32, port: u16, id: [u8; 32], now: Instant) -> bool {
        let mut l = self.links();
        l.ids.retain(|&(_, p), (r, t, a)| {
            now.duration_since(*t) < LINK_TTL && !(p == port && *r == id && *a == peer)
        });
        if let Some((r, ..)) = l.ids.get(&(ip, port)) {
            return *r == id;
        }
        if l.ids.len() < MAX_LINKS
            && l.ids.values().filter(|(.., p)| *p == peer).count() < MAX_LINKS_PER_PEER
        {
            l.ids.insert((ip, port), (id, now, peer));
        }
        true
    }

    /// A 904: once the entry holding this token is paired, the opponent's token (ip, port) and EndpointId (zeros if
    /// it never registered).
    pub fn lookup(&self, ip: u32, port: u16, now: Instant) -> Option<([u8; 6], [u8; 32])> {
        let p = {
            let mut v = self.lock();
            v.retain(|x| now.duration_since(x.at) < ENTRY_TTL);
            v.iter().find(|x| x.addr() == (ip, port))?.pair?
        };
        let key = (u32_at(&p, 16), u16_at(&p, 120));
        let mut token = [0u8; 6];
        token[..4].copy_from_slice(&p[16..20]);
        token[4..].copy_from_slice(&p[120..122]);
        let mut l = self.links();
        l.ids
            .retain(|_, (_, t, _)| now.duration_since(*t) < LINK_TTL);
        Some((token, l.ids.get(&key).map_or([0; 32], |(id, ..)| *id)))
    }

    /// A 243 from `peer`. Port 0 is CANCEL: the seat's entry goes. Otherwise the whole request replaces the seat's
    /// entry, unless [`MAX_ENTRIES`] wait or `peer` has [`MAX_ENTRIES_PER_PEER`] (then the seat plays the CPU).
    /// Returns true when an entry is now waiting.
    pub fn enter(&self, req: &[u8], peer: IpAddr, now: Instant) -> bool {
        let Ok(req) = <[u8; ENTRY_LEN]>::try_from(req.get(..ENTRY_LEN).unwrap_or(&[])) else {
            return false;
        };
        let e = Entry {
            req,
            peer,
            at: now,
            pair: None,
            polls: 0,
        };
        let mut v = self.lock();
        v.retain(|x| x.key() != e.key() && now.duration_since(x.at) < ENTRY_TTL);
        if e.addr().1 == 0
            || v.len() >= MAX_ENTRIES
            || v.iter().filter(|x| x.peer == peer).count() >= MAX_ENTRIES_PER_PEER
        {
            return false;
        }
        v.push(e);
        true
    }

    /// A 245 (20 bytes): the 246 body (slot not echoed) for the caller, or `None` while it waits. The first poll
    /// that finds a compatible waiting entry makes the pair, once; later polls of either seat return the same one.
    /// Each poll keeps the entry alive; the [`POLLS`]-th without a pair drops it (its seat plays the CPU now).
    pub fn poll(&self, req: &[u8], now: Instant) -> Option<[u8; MATCH_LEN]> {
        if req.len() < 16 {
            return None;
        }
        let key = (u32_at(req, 0), card(u32_at(req, 8)), u32_at(req, 12));
        let mut v = self.lock();
        v.retain(|x| now.duration_since(x.at) < ENTRY_TTL);
        let me = v.iter().position(|x| x.key() == key)?;
        v[me].at = now;
        if let Some(p) = v[me].pair {
            return Some(p);
        }
        // the oldest compatible waiting entry (lock order: entries, then links)
        let other = {
            let l = self.links();
            let pm = l.pool(&v[me]);
            v.iter()
                .enumerate()
                .find(|(i, x)| {
                    *i != me
                        && x.pair.is_none()
                        && compatible(&v[me], x, pm, l.pool(x))
                        // one engine math on both PCs, else the match desyncs; an older vslink sends no token
                        && l.engine(&v[me]) == l.engine(x)
                })
                .map(|(i, _)| i)
        };
        let Some(other) = other else {
            v[me].polls += 1;
            if v[me].polls >= POLLS {
                v.remove(me);
            }
            return None;
        };
        let seed = getrandom::u32().unwrap_or(0x1234_5678);
        let hc = u32_at(&v[me.min(other)].req, 44); // the older entry is Home
        let (for_me, for_other) = (
            build(&v[me], &v[other], seed, hc),
            build(&v[other], &v[me], seed, hc),
        );
        v[me].pair = Some(for_me);
        v[other].pair = Some(for_other);
        Some(for_me)
    }

    pub fn waiting(&self) -> usize {
        self.lock().len()
    }
}

// ---- the reflect service ----

/// 58 bytes: the echo of a probe, carrying the sender's public address.
pub const PROBE_LEN: usize = 58;

/// What the reflect service does with one datagram.
#[derive(Debug, PartialEq)]
pub enum Reflect {
    Echo([u8; PROBE_LEN]),
    /// Forward the datagram unchanged to this address (header +44 ip, +50 port)
    Relay(SocketAddrV4),
    Ignore,
}

/// Classifies a datagram from `src`. A probe (type 1, >= 52 bytes) gets the echo. Any other type with a
/// destination port at +50 is relay traffic.
pub fn reflect(pkt: &[u8], src: SocketAddrV4) -> Reflect {
    if pkt.len() < 52 || pkt[..8] != MAGIC {
        return Reflect::Ignore;
    }
    if u16_at(pkt, 8) == 1 {
        let mut r = [0u8; PROBE_LEN];
        r[..10].copy_from_slice(&pkt[..10]);
        r[16..20].copy_from_slice(&(PROBE_LEN as u32).to_le_bytes());
        r[52..56].copy_from_slice(&src.ip().octets());
        r[56..58].copy_from_slice(&src.port().to_le_bytes());
        return Reflect::Echo(r);
    }
    // ponytail: the destination port's byte order (host order here, like the probe's) is unconfirmed by a capture
    let port = u16_at(pkt, 50);
    if port == 0 {
        return Reflect::Ignore;
    }
    Reflect::Relay(SocketAddrV4::new(
        Ipv4Addr::from(<[u8; 4]>::try_from(&pkt[44..48]).unwrap()),
        port,
    ))
}

const PROBED_FOR: Duration = Duration::from_secs(60);
/// Relay packets per second per source (lock-step play needs ~60 plus pings).
const RELAY_RATE: u32 = 300;
/// Sources the reflect service remembers at once (probed, and relaying): spoofed sources past it get no state.
const MAX_SOURCES: usize = 16_384;
/// New probe sources logged per minute; the rest are counted in one line.
const PROBE_LINES: u32 = 20;

/// The reflect service's state between datagrams: who probed (relay goes only between fresh probers) and each
/// relaying source's packets this second. Both maps are swept once a second and capped at [`MAX_SOURCES`].
#[derive(Default)]
struct Reflector {
    probed: HashMap<SocketAddrV4, Instant>,
    rate: HashMap<SocketAddrV4, (Instant, u32)>,
    swept: Option<Instant>,
    /// Probe lines this minute (since .0), and the new sources not logged.
    said: (Option<Instant>, u32, u32),
}

impl Reflector {
    /// What to send for one datagram: [`reflect`]'s answer, with a relay only between fresh probers within
    /// [`RELAY_RATE`].
    fn step(&mut self, pkt: &[u8], src: SocketAddrV4, now: Instant, log: &Log) -> Reflect {
        if self
            .swept
            .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(1))
        {
            self.swept = Some(now);
            self.probed
                .retain(|_, t| now.duration_since(*t) < PROBED_FOR);
            self.rate
                .retain(|_, (t, _)| now.duration_since(*t) < Duration::from_secs(1));
        }
        match reflect(pkt, src) {
            Reflect::Echo(r) => {
                if !self.probed.contains_key(&src) {
                    if self.probed.len() >= MAX_SOURCES {
                        return Reflect::Echo(r);
                    }
                    self.said_new(src, now, log);
                }
                self.probed.insert(src, now);
                Reflect::Echo(r)
            }
            Reflect::Relay(dst) => {
                let fresh = |a: &SocketAddrV4| {
                    self.probed
                        .get(a)
                        .is_some_and(|t| now.duration_since(*t) < PROBED_FOR)
                };
                // only a prober has a rate entry, so the map is no bigger than `probed`
                if !fresh(&src) || !fresh(&dst) {
                    return Reflect::Ignore;
                }
                let r = self.rate.entry(src).or_insert((now, 0));
                if now.duration_since(r.0) >= Duration::from_secs(1) {
                    *r = (now, 0);
                }
                r.1 += 1;
                if r.1 <= RELAY_RATE {
                    Reflect::Relay(dst)
                } else {
                    Reflect::Ignore
                }
            }
            Reflect::Ignore => Reflect::Ignore,
        }
    }

    /// The "probe from" line, at most [`PROBE_LINES`] a minute; the next minute's first line says how many went unsaid.
    fn said_new(&mut self, src: SocketAddrV4, now: Instant, log: &Log) {
        let (since, lines, unsaid) = &mut self.said;
        if since.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(60)) {
            if *unsaid > 0 {
                log(&format!(
                    "reflect: {unsaid} more new probe source(s) not logged"
                ));
            }
            (*since, *lines, *unsaid) = (Some(now), 0, 0);
        }
        if *lines < PROBE_LINES {
            *lines += 1;
            log(&format!("reflect: probe from {src}"));
        } else {
            *unsaid += 1;
        }
    }
}

/// Serves the reflect echo and relay on `sock`. Stops when the handle is dropped.
pub fn spawn_reflect(sock: UdpSocket, log: Log) -> io::Result<Handle> {
    sock.set_read_timeout(Some(Duration::from_millis(100)))?;
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let thread = std::thread::spawn(move || {
        let mut buf = [0u8; 2048];
        let mut state = Reflector::default();
        while !flag.load(std::sync::atomic::Ordering::Relaxed) {
            let Ok((n, SocketAddr::V4(src))) = sock.recv_from(&mut buf) else {
                continue;
            };
            match state.step(&buf[..n], src, Instant::now(), &log) {
                Reflect::Echo(r) => {
                    let _ = sock.send_to(&r, src);
                }
                Reflect::Relay(dst) => {
                    let _ = sock.send_to(&buf[..n], dst);
                }
                Reflect::Ignore => {}
            }
        }
    });
    Ok(Handle::new(stop, thread))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 243 from the address its own +8 names (each fake cabinet below is one game server peer).
    fn enter(m: &Matcher, req: &[u8], t: Instant) -> bool {
        m.enter(
            req,
            IpAddr::from(<[u8; 4]>::try_from(&req[8..12]).unwrap()),
            t,
        )
    }

    // `shop`: the original packets' venue fields, not an arcade room
    fn entry(slot: u32, seq: u32, ip: [u8; 4], port: u16, card: u32, shop: u32) -> Vec<u8> {
        let mut r = vec![0u8; ENTRY_LEN];
        r[0..4].copy_from_slice(&slot.to_le_bytes());
        r[4..8].copy_from_slice(&seq.to_le_bytes());
        r[8..12].copy_from_slice(&ip);
        r[12..14].copy_from_slice(&port.to_le_bytes());
        r[17] = slot as u8;
        r[44..48].copy_from_slice(&card.to_le_bytes());
        r[48..52].copy_from_slice(&shop.to_le_bytes());
        r[56..61].copy_from_slice(b"club\0");
        r[200..205].copy_from_slice(b"coach");
        r[112..116].copy_from_slice(b"shop");
        r
    }

    fn poll_req(slot: u32, card: u32, shop: u32) -> Vec<u8> {
        let mut r = vec![0u8; 20];
        r[0..4].copy_from_slice(&slot.to_le_bytes());
        r[8..12].copy_from_slice(&card.to_le_bytes());
        r[12..16].copy_from_slice(&shop.to_le_bytes());
        r
    }

    /// One address holds 8 waiting entries (whatever +8 its requests name), and all addresses 256; a seat's own new
    /// entry still replaces its old one, and a freed place takes the next.
    #[test]
    fn entries_are_capped_per_address_and_in_all() {
        let m = Matcher::default();
        let t = Instant::now();
        let one = IpAddr::from([203, 0, 113, 1]);
        for slot in 0..MAX_ENTRIES_PER_PEER as u32 {
            assert!(m.enter(
                &entry(slot, 7, [9, 9, 9, slot as u8], 20001, 100 + slot, 5),
                one,
                t
            ));
        }
        assert!(
            !m.enter(&entry(99, 7, [8, 8, 8, 8], 20001, 999, 5), one, t),
            "a 9th seat"
        );
        assert!(
            m.enter(&entry(0, 7, [9, 9, 9, 0], 20001, 100, 5), one, t),
            "a seat again"
        );
        assert_eq!(m.waiting(), MAX_ENTRIES_PER_PEER);
        for n in 0..(MAX_ENTRIES - MAX_ENTRIES_PER_PEER) as u32 {
            let peer = IpAddr::from([198, 51, (n / 256) as u8, n as u8]);
            assert!(m.enter(
                &entry(1000 + n, 7, [9, 9, 9, 1], 20001, 5000 + n, 5),
                peer,
                t
            ));
        }
        assert_eq!(m.waiting(), MAX_ENTRIES);
        let late = IpAddr::from([192, 0, 2, 1]);
        assert!(
            !m.enter(&entry(7777, 7, [9, 9, 9, 1], 20001, 7777, 5), late, t),
            "full"
        );
        assert!(
            !m.enter(&entry(0, 7, [9, 9, 9, 0], 0, 100, 5), one, t),
            "a cancel"
        );
        assert!(
            m.enter(&entry(7777, 7, [9, 9, 9, 1], 20001, 7777, 5), late, t),
            "a freed place"
        );
        assert_eq!(m.waiting(), MAX_ENTRIES);
    }

    /// Hellos (900) and token registrations (902) from ever new ids keep at most 1,024 of each; the PCs already
    /// known keep working, and an expired one frees its place.
    #[test]
    fn registrations_are_capped() {
        let m = Matcher::default();
        let t = Instant::now();
        let id = |n: u32| {
            let mut i = [0u8; 32];
            i[..4].copy_from_slice(&n.to_le_bytes());
            i
        };
        let ip = |n: u32| IpAddr::from(n.to_be_bytes());
        for n in 0..5000 {
            m.hello(ip(n), id(n), Some("t"), Some("d"), t);
            m.register(ip(n), n, 1, id(n), t);
        }
        let sizes = |m: &Matcher| {
            let l = m.links();
            [
                l.capable.len(),
                l.ids.len(),
                l.peers.len(),
                l.tickets.len(),
                l.engines.len(),
            ]
        };
        assert_eq!(sizes(&m), [MAX_LINKS; 5]);
        assert!(m.capable(ip(5), t) && !m.capable(ip(4999), t));
        assert!(m.register(ip(5), 5, 1, id(5), t), "a known token");
        assert!(
            m.register(ip(4999), 4999, 1, id(4999), t),
            "a new one while full: true, or vslink retries at once"
        );
        assert!(!m.links().ids.contains_key(&(4999, 1)), "and not kept");
        let later = t + LINK_TTL;
        m.hello(ip(6000), id(6000), None, None, later);
        assert!(m.capable(ip(6000), later), "expired places are free again");
        assert!(m.register(ip(6000), 6000, 1, id(6000), later));
    }

    /// Fake EndpointIds from one address do not fill the links: a PC known before the flood still takes its room
    /// ticket, and a new PC from another address is still kept.
    #[test]
    fn one_address_cannot_fill_the_links() {
        let m = Matcher::default();
        let t = Instant::now();
        let id = |n: u32| {
            let mut i = [0u8; 32];
            i[..4].copy_from_slice(&n.to_le_bytes());
            i
        };
        let (honest, flood) = (IpAddr::from([10, 0, 0, 1]), IpAddr::from([10, 9, 9, 9]));
        m.hello(honest, id(1), None, None, t);
        for n in 100..5000 {
            m.hello(flood, id(n), Some("fake"), Some("d"), t);
        }
        m.room_ticket("tk", Some(1));
        m.hello(honest, id(1), Some("tk"), None, t);
        m.hello(IpAddr::from([10, 0, 0, 2]), id(2), Some("tk"), Some("d"), t);
        let l = m.links();
        assert!(
            l.tickets.contains_key(&id(1)),
            "the known PC joined its room"
        );
        assert!(
            l.tickets.contains_key(&id(2)) && l.engines.contains_key(&id(2)),
            "a new PC is kept"
        );
        assert_eq!(
            l.peers.values().filter(|(p, _)| *p == flood).count(),
            MAX_LINKS_PER_PEER
        );
        drop(l);
        for n in 0..5000 {
            assert!(m.register(flood, n, 1, id(n), t), "full: true, not kept");
        }
        assert_eq!(
            m.links().ids.values().filter(|(.., p)| *p == flood).count(),
            MAX_LINKS_PER_PEER
        );
        assert!(
            m.register(honest, 9999, 1, id(1), t),
            "a token from another address"
        );
        // ever new addresses fill the ids: a known one is still served, a new one hears status 0 (refused)
        for n in 10_000u32..12_000 {
            m.hello(IpAddr::from(n.to_be_bytes()), id(n), None, None, t);
        }
        assert!(m.hello(honest, id(1), Some("tk"), None, t).is_some());
        assert_eq!(
            m.hello(IpAddr::from([10, 0, 0, 3]), id(3), None, None, t),
            None
        );
    }

    /// vslink keeps its EndpointId across runs and mints a new token per seat each run, and its hellos refresh the
    /// id's tokens: 100 runs of one PC keep one token per seat, each run's token registers, and the old token from
    /// an address the PC left is not refreshed.
    #[test]
    fn a_pc_restarting_vslink_keeps_one_token_per_seat() {
        let m = Matcher::default();
        let t = Instant::now();
        let (pc, id) = (IpAddr::from([10, 0, 0, 1]), [7u8; 32]);
        for run in 0..100u32 {
            m.hello(pc, id, None, None, t);
            for seat in 0..2 {
                assert!(m.register(pc, run, 20_000 + seat, id, t), "run {run}");
            }
        }
        let tokens = |m: &Matcher| m.links().ids.keys().copied().collect::<Vec<_>>();
        let mut have = tokens(&m);
        have.sort();
        assert_eq!(have, [(99, 20_000), (99, 20_001)]);
        // a new address: its run's token is kept beside the old one, and only the new address's hellos keep theirs
        let moved = IpAddr::from([10, 0, 0, 2]);
        m.hello(moved, id, None, None, t);
        assert!(m.register(moved, 500, 20_000, id, t));
        let later = t + LINK_TTL / 2 + Duration::from_secs(1);
        m.hello(moved, id, None, None, later);
        m.register(moved, 501, 20_001, id, later + LINK_TTL / 2);
        assert_eq!(
            tokens(&m).len(),
            2,
            "the old address's tokens ended: {:?}",
            tokens(&m)
        );
    }

    /// A flood from ever new (spoofed) sources keeps no more than MAX_SOURCES probers, no rate entry for a source
    /// that never probed, 20 probe lines a minute plus one count; a minute later the sweep empties both maps, and two
    /// real probers still relay.
    #[test]
    fn the_reflect_state_is_bounded() {
        let said: Arc<Mutex<Vec<String>>> = Arc::default();
        let log: Log = {
            let said = said.clone();
            Arc::new(move |l: &str| said.lock().unwrap().push(l.to_owned()))
        };
        let mut probe = vec![0u8; 52];
        probe[..8].copy_from_slice(&MAGIC);
        probe[8] = 1;
        let relay = |to: SocketAddrV4| {
            let mut p = probe.clone();
            p[8] = 2;
            p[44..48].copy_from_slice(&to.ip().octets());
            p[50..52].copy_from_slice(&to.port().to_le_bytes());
            p
        };
        let src = |n: u32| SocketAddrV4::new(Ipv4Addr::from(n), 1);
        let (mut r, t) = (Reflector::default(), Instant::now());
        for n in 0..50_000 {
            assert!(matches!(r.step(&probe, src(n), t, &log), Reflect::Echo(_)));
            r.step(&relay(src(0)), src(1_000_000 + n), t, &log);
        }
        assert_eq!((r.probed.len(), r.rate.len()), (MAX_SOURCES, 0));
        assert_eq!(said.lock().unwrap().len(), PROBE_LINES as usize);
        assert_eq!(
            r.step(&relay(src(1)), src(0), t, &log),
            Reflect::Relay(src(1))
        );
        assert_eq!(r.rate.len(), 1, "a prober's rate entry");
        let later = t + PROBED_FOR;
        let (a, b) = (src(7_000_000), src(7_000_001));
        r.step(&probe, a, later, &log);
        assert_eq!((r.probed.len(), r.rate.len()), (1, 0), "both swept");
        r.step(&probe, b, later, &log);
        assert_eq!(r.step(&relay(b), a, later, &log), Reflect::Relay(b));
        assert_eq!(r.rate.len(), 1);
        assert!(said.lock().unwrap()[PROBE_LINES as usize].contains("not logged"));
    }

    #[test]
    fn login_and_round_layouts() {
        let mut b = [0u8; 16];
        fill_login(
            &mut b,
            &VsConfig {
                public_ip: Ipv4Addr::new(1, 2, 3, 4),
                reflect_port: 0x1234,
                vslink_port: 20090,
            },
        );
        assert_eq!(b[8..14], [1, 2, 3, 4, 0x34, 0x12]);
        let mut r = [0u8; 92];
        fill_round(&mut r, 400);
        assert_eq!((u32_at(&r, 4), u32_at(&r, 8), u32_at(&r, 12)), (10, 40, 40));
        let mut c = vec![0u8; 0x5A54];
        fill_game_ctrl(&mut c);
        assert_eq!((u16_at(&c, 28), c[30], c[31]), (200, 20, 50));
        assert_eq!(c[19_756], POLLS);
    }

    #[test]
    fn pair_is_mirrored_stable_and_once() {
        let m = Matcher::default();
        let t = Instant::now();
        let mut a = entry(1, 7, [9, 9, 9, 1], 20001, 111, 5);
        let mut b = entry(2, 7, [9, 9, 9, 2], 20002, 222, 6);
        (a[16], b[16]) = (2, 3);
        assert!(enter(&m, &a, t) && enter(&m, &b, t));
        assert_eq!(m.poll(&poll_req(1, 111, 5), t).map(|_| ()), Some(()));
        let pa = m.poll(&poll_req(1, 111, 5), t).unwrap();
        let pb = m.poll(&poll_req(2, 222, 6), t).unwrap();
        assert_eq!((u32_at(&pa, 12), u32_at(&pb, 12)), (222, 111));
        assert_eq!(pa[16..20], [9, 9, 9, 2]);
        assert_eq!(pb[16..20], [9, 9, 9, 1]);
        assert_eq!((u16_at(&pa, 120), u16_at(&pb, 120)), (20002, 20001));
        assert_eq!(u32_at(&pa, 116), u32_at(&pb, 116));
        assert_eq!((pa[122], pb[122]), (1, 1));
        assert_eq!(&pa[60..64], b"club");
        assert_eq!(&pa[148..153], b"coach");
        // the waiting seat (a) is Home: +20 equals +8 only for it
        assert_eq!(u32_at(&pa, 20), u32_at(&pa, 8));
        assert_ne!(u32_at(&pb, 20), u32_at(&pb, 8));
        // +216..+248 is the partner's +16..+48, except +240: the partner's class
        assert_eq!((&pa[216..240], &pa[244..248]), (&b[16..40], &b[44..48]));
        assert_eq!((&pb[216..240], &pb[244..248]), (&a[16..40], &a[44..48]));
        assert_eq!((u32_at(&pa, 240), u32_at(&pb, 240)), (3, 2));
    }

    #[test]
    fn no_partner_waits_cancel_and_expiry() {
        let m = Matcher::default();
        let t = Instant::now();
        assert!(enter(&m, &entry(1, 7, [9, 9, 9, 1], 20001, 111, 5), t));
        assert!(m.poll(&poll_req(1, 111, 5), t).is_none());
        // same cabinet, same card id elsewhere (both would be Home), a GT class (kbn 1) with no class (0) do not pair
        enter(&m, &entry(2, 7, [9, 9, 9, 1], 20002, 222, 5), t);
        enter(&m, &entry(3, 7, [9, 9, 9, 3], 20003, 111, 7), t);
        let mut k = entry(4, 7, [9, 9, 9, 4], 20004, 444, 8);
        k[16] = 1;
        enter(&m, &k, t);
        assert!(m.poll(&poll_req(1, 111, 5), t).is_none());
        // history (+172..+196) blocks a rematch
        let mut h = entry(5, 7, [9, 9, 9, 5], 20005, 555, 9);
        h[192..196].copy_from_slice(&111u32.to_le_bytes());
        enter(&m, &h, t);
        assert!(m.poll(&poll_req(1, 111, 5), t).is_none());
        // cancel (port 0) removes; expiry drops
        assert_eq!(m.waiting(), 5);
        assert!(!enter(&m, &entry(5, 7, [9, 9, 9, 5], 0, 555, 9), t));
        assert_eq!(m.waiting(), 4);
        assert!(m.poll(&poll_req(1, 111, 5), t + ENTRY_TTL).is_none());
        assert_eq!(m.waiting(), 0);
    }

    #[test]
    fn gt_classes_pair_across_classes_and_local_plays_the_cpu() {
        let t = Instant::now();
        let step = Duration::from_secs(10);
        let gt = |slot: u32, card, kbn| {
            let mut e = entry(
                slot,
                7,
                [9, 9, 9, slot as u8],
                20000 + slot as u16,
                card,
                slot,
            );
            e[16] = kbn;
            e
        };
        // a Local coach (kbn 0) waits first; Area B (1) and World A (4) pair with each other, never with it
        let m = Matcher::default();
        assert!(
            enter(&m, &gt(1, 111, 0), t)
                && enter(&m, &gt(2, 222, 1), t)
                && enter(&m, &gt(3, 333, 4), t)
        );
        let p = m.poll(&poll_req(3, 333, 3), t).unwrap();
        assert_eq!(u32_at(&p, 12), 222, "World A takes the waiting Area B");
        assert_eq!(
            u32_at(&p, 240),
            1,
            "the 246 carries the partner's class at +240"
        );
        for i in 1..=u32::from(POLLS) {
            assert!(
                m.poll(&poll_req(1, 111, 1), t + step * i).is_none(),
                "poll {i}"
            );
        }
        assert_eq!(
            m.waiting(),
            2,
            "Local got no pair and its seat plays the CPU"
        );
        // a lone Area A entry answers no pair to each poll and drops out at the last: the CPU fallback
        let m = Matcher::default();
        enter(&m, &gt(2, 222, 2), t);
        for i in 1..u32::from(POLLS) {
            assert!(m.poll(&poll_req(2, 222, 2), t + step * i).is_none());
            assert_eq!(m.waiting(), 1, "poll {i}");
        }
        assert!(
            m.poll(&poll_req(2, 222, 2), t + step * u32::from(POLLS))
                .is_none()
        );
        assert_eq!(m.waiting(), 0);
        // one class pairs with itself, 3 takes a leftover 2, and a value above 4 pairs with nothing
        let m = Matcher::default();
        assert!(
            enter(&m, &gt(4, 444, 2), t)
                && enter(&m, &gt(5, 555, 2), t)
                && enter(&m, &gt(6, 666, 2), t)
                && enter(&m, &gt(7, 777, 3), t)
                && enter(&m, &gt(8, 888, 5), t)
        );
        // 888 polls while all four valid entries still wait
        assert!(
            m.poll(&poll_req(8, 888, 8), t).is_none(),
            "kbn 5 is no class"
        );
        assert_eq!(u32_at(&m.poll(&poll_req(5, 555, 5), t).unwrap(), 12), 444);
        assert_eq!(u32_at(&m.poll(&poll_req(7, 777, 7), t).unwrap(), 12), 666);
        let m = Matcher::default();
        assert!(enter(&m, &gt(1, 111, 4), t) && enter(&m, &gt(2, 222, 7), t));
        assert!(
            m.poll(&poll_req(2, 222, 2), t).is_none(),
            "kbn 7 never meets class 4"
        );
        assert!(
            m.poll(&poll_req(1, 111, 1), t).is_none(),
            "class 4 never meets kbn 7"
        );
    }

    #[test]
    fn rounds_country_and_poll_count() {
        let t = Instant::now();
        // two homes in different 224 rounds pair; +196 is the country code, not a past opponent
        let m = Matcher::default();
        enter(&m, &entry(1, 7, [9, 9, 9, 1], 20001, 111, 5), t);
        let mut b = entry(2, 9, [9, 9, 9, 2], 20002, 222, 6);
        b[196..200].copy_from_slice(&111u32.to_le_bytes());
        enter(&m, &b, t);
        let p = m.poll(&poll_req(1, 111, 5), t).unwrap();
        // a pair always says MatchingOK: +12 a real card and +122 = 1
        assert_eq!((u32_at(&p, 12), p[122]), (222, 1));
        // each poll keeps the entry past the TTL; the POLLS-th without a pair drops it
        let m = Matcher::default();
        enter(&m, &entry(1, 7, [9, 9, 9, 1], 20001, 111, 5), t);
        let step = Duration::from_secs(10);
        for i in 1..u32::from(POLLS) {
            assert!(m.poll(&poll_req(1, 111, 5), t + step * i).is_none());
            assert_eq!(m.waiting(), 1, "poll {i}");
        }
        assert!(
            m.poll(&poll_req(1, 111, 5), t + step * u32::from(POLLS))
                .is_none()
        );
        assert_eq!(m.waiting(), 0, "the seat plays the CPU now");
        // a card id of -1 never pairs (its 246 would block the seat)
        let m = Matcher::default();
        enter(&m, &entry(1, 7, [9, 9, 9, 1], 20001, u32::MAX, 5), t);
        enter(&m, &entry(2, 7, [9, 9, 9, 2], 20002, 222, 6), t);
        assert!(m.poll(&poll_req(2, 222, 6), t).is_none());
    }

    #[test]
    fn probe_echo_and_relay() {
        let src = SocketAddrV4::new(Ipv4Addr::new(5, 6, 7, 8), 20003);
        let mut p = [0u8; 58];
        p[..8].copy_from_slice(&MAGIC);
        p[8] = 1;
        p[16] = 58;
        let Reflect::Echo(r) = reflect(&p, src) else {
            panic!()
        };
        assert_eq!((r[..8] == MAGIC, r[8], r[16]), (true, 1, 58));
        assert_eq!(
            (r[52..56].to_vec(), u16_at(&r, 56)),
            (vec![5, 6, 7, 8], 20003)
        );
        assert_eq!(reflect(&p[..51], src), Reflect::Ignore);
        p[8] = 2;
        assert_eq!(reflect(&p, src), Reflect::Ignore);
        p[44..48].copy_from_slice(&[1, 1, 1, 1]);
        p[50..52].copy_from_slice(&99u16.to_le_bytes());
        assert_eq!(
            reflect(&p, src),
            Reflect::Relay(SocketAddrV4::new(Ipv4Addr::new(1, 1, 1, 1), 99))
        );
    }

    fn paired(m: &Matcher, t: Instant, a_ip: [u8; 4], b_ip: [u8; 4]) {
        assert!(enter(m, &entry(1, 7, a_ip, 20001, 111, 5), t));
        assert!(enter(m, &entry(2, 7, b_ip, 20002, 222, 6), t));
    }

    #[test]
    fn vslink_register_collision_and_ttl() {
        let m = Matcher::default();
        let t = Instant::now();
        let ip = IpAddr::from([1, 2, 3, 4]);
        assert!(!m.capable(ip, t));
        m.hello(ip, [1; 32], None, None, t);
        assert!(m.capable(ip, t) && !m.capable([1, 2, 3, 5].into(), t));
        assert!(!m.capable(ip, t + LINK_TTL));
        let tok = u32::from_le_bytes([127, 1, 2, 3]);
        assert!(m.register(ip, tok, 20001, [7; 32], t));
        assert!(
            m.register(ip, tok, 20001, [7; 32], t),
            "same id again is fine"
        );
        assert!(!m.register(ip, tok, 20001, [8; 32], t), "first wins");
        assert!(
            m.register(ip, tok, 20001, [8; 32], t + LINK_TTL),
            "expired token is free"
        );
    }

    #[test]
    fn vslink_lookup_before_and_after_pairing() {
        let m = Matcher::default();
        let t = Instant::now();
        let (ta, tb) = ([127, 1, 1, 1], [127, 2, 2, 2]);
        let (ka, kb) = (u32::from_le_bytes(ta), u32::from_le_bytes(tb));
        let peer = IpAddr::from([10, 0, 0, 1]);
        assert!(m.register(peer, ka, 20001, [0xAA; 32], t));
        assert!(enter(&m, &entry(1, 7, ta, 20001, 111, 5), t));
        assert_eq!(m.lookup(ka, 20001, t), None, "unpaired");
        assert!(enter(&m, &entry(2, 7, tb, 20002, 222, 6), t));
        assert_eq!(m.lookup(ka, 20001, t), None, "not polled yet");
        m.poll(&poll_req(1, 111, 5), t).unwrap();
        // b has not registered: zeros; a is known to b
        let (tok, id) = m.lookup(ka, 20001, t).unwrap();
        assert_eq!(
            (tok[..4].to_vec(), u16_at(&tok, 4), id),
            (tb.to_vec(), 20002, [0; 32])
        );
        assert!(m.register(peer, kb, 20002, [0xBB; 32], t));
        assert_eq!(m.lookup(ka, 20001, t).unwrap().1, [0xBB; 32]);
        let (tok, id) = m.lookup(kb, 20002, t).unwrap();
        assert_eq!(
            (tok[..4].to_vec(), u16_at(&tok, 4), id),
            (ta.to_vec(), 20001, [0xAA; 32])
        );
        assert_eq!(m.lookup(ka, 20009, t), None, "unknown token");
        // registrations expire (the entries, at 60 s, are gone by then too)
        assert_eq!(m.lookup(ka, 20001, t + LINK_TTL), None);
    }

    /// A vslink PC: token 127.n.n.n:2000n registered as EndpointId [n; 32], its hello with `ticket`; its 243.
    fn pc(m: &Matcher, t: Instant, n: u8, ticket: Option<&str>, round: u32) -> Vec<u8> {
        pc_dmath(m, t, n, ticket, None, round)
    }

    /// [`pc`] whose hello carries the det-math token `dmath` (None: an older vslink).
    fn pc_dmath(
        m: &Matcher,
        t: Instant,
        n: u8,
        ticket: Option<&str>,
        dmath: Option<&str>,
        round: u32,
    ) -> Vec<u8> {
        let ip = [127, n, n, n];
        let port = 20000 + u16::from(n);
        m.hello(IpAddr::from([10, 0, 0, n]), [n; 32], ticket, dmath, t);
        assert!(m.register(
            IpAddr::from([10, 0, 0, n]),
            u32::from_le_bytes(ip),
            port,
            [n; 32],
            t
        ));
        let e = entry(u32::from(n), round, ip, port, 100 + u32::from(n), 5);
        assert!(enter(m, &e, t));
        e
    }

    /// The card id of the partner a seat got, if any.
    fn partner(m: &Matcher, t: Instant, n: u8) -> Option<u32> {
        m.poll(&poll_req(u32::from(n), 100 + u32::from(n), 5), t)
            .map(|p| u32_at(&p, 12))
    }

    #[test]
    fn rooms_pair_only_inside_and_open_pool_apart() {
        let m = Matcher::default();
        let t = Instant::now();
        m.room_ticket("ta1", Some(1));
        m.room_ticket("ta2", Some(1));
        m.room_ticket("tb1", Some(2));
        m.room_ticket("tb2", Some(2));
        // oldest first: an open entry and room B's host wait before room A's pair
        pc(&m, t, 1, None, 7);
        pc(&m, t, 2, Some("tb1"), 7);
        pc(&m, t, 3, Some("ta1"), 7);
        pc(&m, t, 4, Some("ta2"), 8); // another round: a room pair skips it
        pc(&m, t, 5, None, 7);
        pc(&m, t, 6, Some("tb2"), 7);
        assert_eq!(partner(&m, t, 4), Some(103), "room A pairs, across rounds");
        assert_eq!(partner(&m, t, 3), Some(104));
        assert_eq!(
            partner(&m, t, 6),
            Some(102),
            "room B, never with A or the open pool"
        );
        assert_eq!(
            partner(&m, t, 5),
            Some(101),
            "the open pool pairs as M3 does"
        );
        assert_eq!(partner(&m, t, 1), Some(105));
    }

    #[test]
    fn a_room_pair_skips_the_class() {
        let m = Matcher::default();
        let t = Instant::now();
        m.room_ticket("ta1", Some(1));
        m.room_ticket("ta2", Some(1));
        pc(&m, t, 1, Some("ta1"), 7);
        let mut e = pc(&m, t, 2, Some("ta2"), 7);
        e[16] = 3;
        assert!(enter(&m, &e, t));
        assert_eq!(partner(&m, t, 2), Some(101));
    }

    #[test]
    fn a_room_ticket_the_desk_dropped_pairs_with_nobody() {
        let m = Matcher::default();
        let t = Instant::now();
        m.room_ticket("ta1", Some(1));
        m.room_ticket("ta2", Some(1));
        pc(&m, t, 1, Some("ta1"), 7);
        pc(&m, t, 2, None, 7);
        m.room_ticket("ta2", None); // the host closed the room before the guest's run entered
        pc(&m, t, 3, Some("ta2"), 7);
        assert_eq!(
            partner(&m, t, 3),
            None,
            "a lost ticket is not the open pool"
        );
        assert_eq!(
            partner(&m, t, 1),
            None,
            "the room's host waits for its own guest"
        );
        // a later hello without a ticket takes the PC back to the open pool
        m.hello(IpAddr::from([10, 0, 0, 3]), [3; 32], None, None, t);
        assert_eq!(partner(&m, t, 3), Some(102));
    }

    #[test]
    fn only_equal_det_math_tokens_pair() {
        let m = Matcher::default();
        let t = Instant::now();
        m.room_ticket("ta1", Some(1));
        m.room_ticket("ta2", Some(1));
        let hello = |n: u8, ticket, dmath| {
            m.hello(IpAddr::from([10, 0, 0, n]), [n; 32], ticket, dmath, t)
                .unwrap()
        };
        // a room: the second hello learns the engines differ, and the two never pair
        pc_dmath(&m, t, 1, Some("ta1"), Some("00ff00ff00ff00ff"), 7);
        assert!(
            !hello(1, Some("ta1"), Some("00ff00ff00ff00ff")),
            "alone in the room"
        );
        pc_dmath(&m, t, 2, Some("ta2"), Some("00ff00ff00ff00ff-off"), 7);
        assert!(hello(2, Some("ta2"), Some("00ff00ff00ff00ff-off")));
        assert!(
            hello(1, Some("ta1"), Some("00ff00ff00ff00ff")),
            "the host learns at its next hello"
        );
        assert_eq!((partner(&m, t, 2), partner(&m, t, 1)), (None, None));
        // the guest sets up again: same token, they pair
        assert!(!hello(2, Some("ta2"), Some("00ff00ff00ff00ff")));
        assert_eq!(partner(&m, t, 2), Some(101));
        // the open pool: an older vslink (no token) never pairs with a token, two equal tokens do
        pc_dmath(&m, t, 3, None, Some("00ff00ff00ff00ff"), 7);
        pc_dmath(&m, t, 4, None, None, 7);
        assert_eq!(partner(&m, t, 4), None, "an old build meets nobody new");
        pc_dmath(&m, t, 5, None, Some("00ff00ff00ff00ff"), 7);
        assert_eq!(partner(&m, t, 5), Some(103));
    }

    #[test]
    fn hellos_keep_a_registration_and_its_engine_alive() {
        let m = Matcher::default();
        let t = Instant::now();
        pc_dmath(&m, t, 1, None, Some("00ff00ff00ff00ff"), 7);
        pc_dmath(&m, t, 2, None, Some("00ff00ff00ff00ff-off"), 7);
        // past the registrations' first TTL, with hellos every minute: the tokens still keep the two apart
        let mut at = t;
        while at < t + LINK_TTL + Duration::from_secs(60) {
            at += Duration::from_secs(60);
            m.hello(
                IpAddr::from([10, 0, 0, 1]),
                [1; 32],
                None,
                Some("00ff00ff00ff00ff"),
                at,
            );
            m.hello(
                IpAddr::from([10, 0, 0, 2]),
                [2; 32],
                None,
                Some("00ff00ff00ff00ff-off"),
                at,
            );
        }
        assert!(enter(&m, &entry(1, 8, [127, 1, 1, 1], 20001, 101, 5), at));
        assert!(enter(&m, &entry(2, 8, [127, 2, 2, 2], 20002, 102, 5), at));
        assert_eq!(partner(&m, at, 2), None);
    }

    #[test]
    fn an_older_vslink_in_a_room_is_a_mismatch() {
        let m = Matcher::default();
        let t = Instant::now();
        m.room_ticket("ta1", Some(1));
        m.room_ticket("ta2", Some(1));
        pc_dmath(&m, t, 1, Some("ta1"), None, 7);
        // the old hello is told nothing new; the new one hears the clash and neither pairs
        let ip = IpAddr::from([10, 0, 0, 2]);
        assert_eq!(
            m.hello(
                ip,
                [2; 32],
                Some("ta2"),
                Some(crate::online::seat::NO_DMATH),
                t
            ),
            Some(true)
        );
        assert!(m.register(ip, u32::from_le_bytes([127, 2, 2, 2]), 20002, [2; 32], t));
        assert!(enter(&m, &entry(2, 7, [127, 2, 2, 2], 20002, 102, 5), t));
        assert_eq!((partner(&m, t, 2), partner(&m, t, 1)), (None, None));
    }

    #[test]
    fn hello_payload_carries_the_ticket() {
        let p = hello_payload(&[7; 32], Some("0123456789abcdef"), None);
        assert_eq!(
            (p.len(), &p[4..36], &p[HELLO_TICKET]),
            (52, &[7u8; 32][..], &b"0123456789abcdef"[..])
        );
        assert_eq!(hello_payload(&[7; 32], None, None).len(), 36);
        let p = hello_payload(&[7; 32], None, Some("00ff00ff00ff00ff-off"));
        assert_eq!(
            (p.len(), &p[HELLO_TICKET], &p[HELLO_DMATH]),
            (72, &[0u8; 16][..], &b"00ff00ff00ff00ff-off"[..])
        );
    }

    #[test]
    fn loopback_and_public_never_pair() {
        let t = Instant::now();
        for (a, b, pairs) in [
            ([127, 1, 1, 1], [9, 9, 9, 2], false),
            ([9, 9, 9, 2], [127, 1, 1, 1], false),
            ([127, 1, 1, 1], [127, 2, 2, 2], true),
            ([9, 9, 9, 1], [9, 9, 9, 2], true),
        ] {
            let m = Matcher::default();
            paired(&m, t, a, b);
            assert_eq!(
                m.poll(&poll_req(1, 111, 5), t).is_some(),
                pairs,
                "{a:?} {b:?}"
            );
        }
    }
}
