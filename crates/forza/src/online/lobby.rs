//! The desk's `LOBBY edition` answer: one JSON line listing the arcades and VS rooms the Launcher's lobby view shows
//! (ROADMAP, "Online lobby view"), and the client calls of the other words. Ids are random per server run; no answer
//! holds addresses, card numbers or names of people.
//!
//! The words, one line each way, the desk hangs up after its answer:
//! - `LOBBY edition` -> one [`Lobby`] JSON line, or `ERR slow`. A 2017-18 desk also answers `LOBBY 2005-06`: the
//!   public 2005-06 rooms only (`max` = MAX, edition `2005-06`), never its own arcade or a 2017-18 room.
//! - `RESERVE id [n]` -> [`Reserved`]: an arcade seat or the guest seat of a VS room.
//! - `HEARTBEAT t`, `RELEASE t` -> `OK` | `GONE`.
//! - `CREATE vs` -> [`Created`]: a VS room with this PC on seat 1; `CREATE vs open` puts it in the open pool instead
//!   (the desk seats it on seat 2 of the oldest room waiting there, else makes one; QUICK MATCH on VS ROOMS).
//! - `READY id t` -> `OK` | `GONE`: the ticket's seat in room `id` is ready (READY).
//! - `CLOSE id t` -> `OK` | `GONE`: the host's ticket closes room `id` (LEAVE by the host).
//! - `CREATE shop ID [public]` (2017-18) -> [`Created`]: an arcade room hosted by the PC whose arcade tunnel is ID (an
//!   iroh EndpointId, 64 hex digits), the host on seat 1. Private unless `public` (then listed, without its code).
//!   `CREATE shop ID public|private NAME...` names it too (the rest of the line, [`arcade_name`]); desks before this
//!   answer `ERR`, and the Launcher asks again without the name. `CREATE shop ID SECRET public|private [NAME...]`
//!   carries the host's room secret ([`valid_room_secret`]): the same secret gets its last room's code again (a
//!   restarted host keeps it; the desk keeps only the secret's hash, and forgets codes when it restarts). Desks
//!   before this answer `ERR`, and the Launcher asks again without the secret (a fresh code, as before).
//! - `CREATE seatless ID public|private [NAME...]` (2017-18) -> [`Created`] with seat 0: an arcade room whose host is a
//!   server that plays no game (forza-arcade), so it takes no room seat and guests get seats 1-8. Desks before this
//!   answer `ERR`, and forza-arcade asks again with `CREATE shop`.
//! - `JOIN CODE [n]` -> [`Reserved`]: a guest seat (2-8, 1-8 in a seatless room) in the arcade room with that code. `JOIN ID [n]` with the id of
//!   a listed (`public`) room seats a guest too; a private room's id answers `CLOSED`, so its code is the only way in.
//!   Desks before this list rooms without [`Arcade::room`]. The Launcher joins a row with it by `JOIN id`; a 2017-18
//!   row without it is the desk's own arcade, joined by playing at the desk's address (an old desk's room among
//!   them would lead there too).
//! - `CREATE 0506 ID MAX public|private [NAME...]` (2005-06, on a 2017-18 desk) -> [`Created`] with seat 0: a WCCF
//!   2005-06 room hosted by the PC whose tunnel is ID, `MAX` guest seats 1-8, its host on no seat (as `CREATE
//!   seatless`). `ERR id` for a bad tunnel id, `ERR max` for MAX outside 1-8. Same caps and limits as the arcade
//!   rooms, counted together with them; no room secret.
//! - `JOIN 0506 CODE|ID [n]` (2005-06) -> [`Reserved`]: a guest seat 1..=MAX in a 2005-06 room, by its code or a
//!   listed (`public`) room's id; a private room's id answers `CLOSED`. `JOIN` answers `CLOSED` for a 2005-06 room
//!   and `JOIN 0506` for a 2017-18 one; `SHOP`, `HEARTBEAT`, `RELEASE` and `CLOSE` work on both unchanged.
//! - `SHOP t [ID]` -> [`Peers`] | `GONE`: a guest's ticket (telling its own tunnel id) gets the host's id, the host's
//!   ticket the ids of the guests that asked. Ids go only to tickets of the same room, never into `LOBBY`.

use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

/// The wire version this build reads and writes.
pub const VERSION: u32 = 1;
/// The desk never answers `LOBBY` with more than this many bytes; the client reads no more.
pub const MAX_ANSWER: usize = 64 * 1024;
/// A reserved seat is held this long without a `HEARTBEAT`; clients send one every [`HEARTBEAT_EVERY`] seconds.
pub const LEASE_SECS: u64 = 60;
pub const HEARTBEAT_EVERY: u64 = 20;
/// An arcade room's code: this many letters and digits (the desk makes them, the Launcher's box takes them).
pub const ARCADE_CODE_LEN: usize = 8;
/// An arcade room's name: at most this many characters, as the desk lists its own arcade's.
pub const ARCADE_NAME_LEN: usize = 24;
/// A listed arcade room's name when its host gave none.
pub const ARCADE_ROOM_NAME: &str = "Arcade room";
/// The `LOBBY` word and the answer's `edition` for WCCF 2005-06 rooms ([`fetch_0506`]); not an [`Edition`](crate::Edition).
pub const LOBBY_0506: &str = "2005-06";

/// An arcade room's name as the words carry it: no control characters, single spaces, at most [`ARCADE_NAME_LEN`]
/// characters; empty when nothing is left.
pub fn arcade_name(s: &str) -> String {
    let seen: String = s.chars().filter(|&c| shown(c)).collect();
    let words = seen.split_whitespace().collect::<Vec<_>>().join(" ");
    let name: String = words
        .chars()
        .filter(|c| !c.is_control())
        .take(ARCADE_NAME_LEN)
        .collect();
    name.trim_end().to_owned()
}

/// Not an invisible or bidi format character: those could show a peer's text reversed or blank.
fn shown(c: char) -> bool {
    !matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}')
}

/// The desk's answer to `RESERVE id` (or `RESERVE id n`): `TICKET t n`, `FULL`, `TAKEN` (the seat asked for is
/// busy) or `CLOSED` (not this desk's arcade).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reserved {
    Ticket { ticket: String, seat: u8 },
    Full,
    Taken,
    Closed,
}

impl Reserved {
    pub fn line(&self) -> String {
        match self {
            Reserved::Ticket { ticket, seat } => format!("TICKET {ticket} {seat}\n"),
            Reserved::Full => "FULL\n".into(),
            Reserved::Taken => "TAKEN\n".into(),
            Reserved::Closed => "CLOSED\n".into(),
        }
    }

    pub fn parse(line: &str) -> Option<Reserved> {
        match line.split_whitespace().collect::<Vec<_>>()[..] {
            ["TICKET", t, n] => Some(Reserved::Ticket {
                ticket: t.into(),
                // the desk hands out the seats this arcade has (CREATED guards its own the same way); a broken or
                // newer desk must not send a player into a seat that does not exist
                seat: n.parse().ok().filter(|s| super::SEATS.contains(s))?,
            }),
            ["FULL"] => Some(Reserved::Full),
            ["TAKEN"] => Some(Reserved::Taken),
            ["CLOSED"] => Some(Reserved::Closed),
            _ => None,
        }
    }
}

/// An arcade's phase, as the desk reads it from the control's log.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Open,
    InMatch,
    Full,
    Closed,
}

/// One arcade: the 8 seats of one control.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Arcade {
    pub id: String,
    /// The operator's setting, up to 24 characters.
    pub name: String,
    pub seats: u8,
    pub max: u8,
    pub state: State,
    /// Seconds to the next ENTRY, when the desk knows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_entry: Option<u32>,
    /// `en`, `it` or `ja`, declared by the operator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    /// A listed arcade room (2017-18), joined by `JOIN id`; false for a desk's own arcade.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub room: bool,
}

/// An iroh EndpointId as written: 64 hex digits.
pub fn valid_endpoint_id(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// An arcade host's room secret as written: 64 hex digits, as an EndpointId (the Launcher derives it from its tunnel
/// key; only its holder gets the room's code back).
pub fn valid_room_secret(s: &str) -> bool {
    valid_endpoint_id(s)
}

/// The desk's answer to `SHOP t [ID]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Peers {
    /// To a guest: `HOST id`.
    Host(String),
    /// To the host: `GUESTS id id ...` (the guests that asked, in seat order; none yet: `GUESTS`).
    Guests(Vec<String>),
}

impl Peers {
    pub fn line(&self) -> String {
        match self {
            Peers::Host(id) => format!("HOST {id}\n"),
            Peers::Guests(ids) if ids.is_empty() => "GUESTS\n".into(),
            Peers::Guests(ids) => format!("GUESTS {}\n", ids.join(" ")),
        }
    }

    pub fn parse(line: &str) -> Option<Peers> {
        match line.split_whitespace().collect::<Vec<_>>()[..] {
            ["HOST", id] if valid_endpoint_id(id) => Some(Peers::Host(id.to_ascii_lowercase())),
            ["GUESTS", ref ids @ ..] if ids.iter().all(|i| valid_endpoint_id(i)) => Some(
                Peers::Guests(ids.iter().map(|i| i.to_ascii_lowercase()).collect()),
            ),
            _ => None,
        }
    }
}

/// A player in a VS room: the seat (1 = the host), a random club id, and whether READY was pressed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Occupant {
    pub seat: u8,
    pub club: String,
    #[serde(default)]
    pub ready: bool,
}

/// One VS room: a one-PC arcade waiting for, or holding, its opponent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VsRoom {
    pub id: String,
    /// The four-letter code players read out.
    pub code: String,
    pub players: u8,
    pub max: u8,
    /// The game's VS kind number (243 entries are kind 2).
    pub kind: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    /// Who sits in the room, by random club id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub occupants: Vec<Occupant>,
}

/// The desk's answer to `CREATE vs`: `ROOM id code t seat` (`t` a ticket like `RESERVE`'s, `seat` 1 in a new room,
/// 2 when `open` joined a waiting one; a desk without the seat field means 1; [`create_seatless_arcade`] alone reads 0) or `FULL` (the desk holds as many rooms
/// as it takes).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Created {
    Room {
        id: String,
        code: String,
        ticket: String,
        seat: u8,
    },
    Full,
}

impl Created {
    pub fn line(&self) -> String {
        match self {
            Created::Room {
                id,
                code,
                ticket,
                seat,
            } => format!("ROOM {id} {code} {ticket} {seat}\n"),
            Created::Full => "FULL\n".into(),
        }
    }

    pub fn parse(line: &str) -> Option<Created> {
        match line.split_whitespace().collect::<Vec<_>>()[..] {
            ["ROOM", id, code, t] => Some(Created::Room {
                id: id.into(),
                code: code.into(),
                ticket: t.into(),
                seat: 1,
            }),
            ["ROOM", id, code, t, seat] => Some(Created::Room {
                id: id.into(),
                code: code.into(),
                ticket: t.into(),
                seat: seat.parse().ok().filter(|s| (1..=2).contains(s))?,
            }),
            ["FULL"] => Some(Created::Full),
            _ => None,
        }
    }
}

/// A request line the Launcher sends (the server side parses these).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ask {
    Lobby {
        edition: String,
    },
    Reserve {
        id: String,
        seat: Option<u8>,
    },
    Heartbeat {
        ticket: String,
    },
    Release {
        ticket: String,
    },
    Create {
        open: bool,
    },
    /// `name` empty: the desk's own ([`ARCADE_ROOM_NAME`]); else already [`arcade_name`]. `secret`: the host's room
    /// secret ([`valid_room_secret`]), none from Launchers before it.
    CreateArcade {
        host: String,
        secret: Option<String>,
        public: bool,
        name: String,
    },
    /// `CREATE seatless`: like [`Ask::CreateArcade`] without a secret, for a host that takes no room seat.
    CreateSeatlessArcade {
        host: String,
        public: bool,
        name: String,
    },
    /// `CREATE 0506 ID MAX public|private [NAME...]` (2005-06): a room for WCCF 2005-06, its host on no seat and
    /// `max` guest seats 1-8.
    Create0506 {
        host: String,
        max: u8,
        public: bool,
        name: String,
    },
    /// `JOIN 0506 CODE|ID [n]` (2005-06): a guest seat 1..=MAX in a 2005-06 room.
    Join0506 {
        code: String,
        seat: Option<u8>,
    },
    JoinArcade {
        code: String,
        seat: Option<u8>,
    },
    Arcade {
        ticket: String,
        own: Option<String>,
    },
    Ready {
        id: String,
        ticket: String,
    },
    Close {
        id: String,
        ticket: String,
    },
}

impl Ask {
    pub fn line(&self) -> String {
        match self {
            Ask::Lobby { edition } => format!("LOBBY {edition}\n"),
            Ask::Reserve { id, seat: None } => format!("RESERVE {id}\n"),
            Ask::Reserve { id, seat: Some(n) } => format!("RESERVE {id} {n}\n"),
            Ask::Heartbeat { ticket } => format!("HEARTBEAT {ticket}\n"),
            Ask::Release { ticket } => format!("RELEASE {ticket}\n"),
            Ask::Create { open: false } => "CREATE vs\n".into(),
            Ask::Create { open: true } => "CREATE vs open\n".into(),
            // wire tokens `CREATE shop` and `SHOP` kept from before the arcade rename: older clients and desks speak them
            Ask::CreateArcade {
                host,
                secret: Some(secret),
                public,
                name,
            } => {
                let vis = if *public { "public" } else { "private" };
                let sp = if name.is_empty() { "" } else { " " };
                format!("CREATE shop {host} {secret} {vis}{sp}{name}\n")
            }
            Ask::CreateArcade {
                host, public, name, ..
            } if !name.is_empty() => {
                let vis = if *public { "public" } else { "private" };
                format!("CREATE shop {host} {vis} {name}\n")
            }
            Ask::CreateArcade {
                host,
                public: false,
                ..
            } => format!("CREATE shop {host}\n"),
            Ask::CreateArcade {
                host, public: true, ..
            } => format!("CREATE shop {host} public\n"),
            Ask::CreateSeatlessArcade { host, public, name } => {
                let vis = if *public { "public" } else { "private" };
                let sp = if name.is_empty() { "" } else { " " };
                format!("CREATE seatless {host} {vis}{sp}{name}\n")
            }
            Ask::Create0506 {
                host,
                max,
                public,
                name,
            } => {
                let vis = if *public { "public" } else { "private" };
                let sp = if name.is_empty() { "" } else { " " };
                format!("CREATE 0506 {host} {max} {vis}{sp}{name}\n")
            }
            Ask::Join0506 { code, seat: None } => format!("JOIN 0506 {code}\n"),
            Ask::Join0506 {
                code,
                seat: Some(n),
            } => format!("JOIN 0506 {code} {n}\n"),
            Ask::JoinArcade { code, seat: None } => format!("JOIN {code}\n"),
            Ask::JoinArcade {
                code,
                seat: Some(n),
            } => format!("JOIN {code} {n}\n"),
            Ask::Arcade { ticket, own: None } => format!("SHOP {ticket}\n"),
            Ask::Arcade {
                ticket,
                own: Some(id),
            } => format!("SHOP {ticket} {id}\n"),
            Ask::Ready { id, ticket } => format!("READY {id} {ticket}\n"),
            Ask::Close { id, ticket } => format!("CLOSE {id} {ticket}\n"),
        }
    }

    pub fn parse(line: &str) -> Option<Ask> {
        let s = |x: &str| x.to_owned();
        Some(match line.split_whitespace().collect::<Vec<_>>()[..] {
            ["LOBBY", e] => Ask::Lobby { edition: s(e) },
            ["RESERVE", id] => Ask::Reserve {
                id: s(id),
                seat: None,
            },
            ["RESERVE", id, n] => Ask::Reserve {
                id: s(id),
                seat: Some(n.parse().ok()?),
            },
            ["HEARTBEAT", t] => Ask::Heartbeat { ticket: s(t) },
            ["RELEASE", t] => Ask::Release { ticket: s(t) },
            ["CREATE", "vs"] => Ask::Create { open: false },
            ["CREATE", "vs", "open"] => Ask::Create { open: true },
            // kept wire tokens `CREATE shop` and `SHOP` (see `line`)
            [
                "CREATE",
                "shop",
                id,
                secret,
                vis @ ("public" | "private"),
                ref name @ ..,
            ] if valid_endpoint_id(id) && valid_room_secret(secret) => Ask::CreateArcade {
                host: s(id),
                secret: Some(s(secret)),
                public: vis == "public",
                name: arcade_name(&name.join(" ")),
            },
            ["CREATE", "shop", id] if valid_endpoint_id(id) => Ask::CreateArcade {
                host: s(id),
                secret: None,
                public: false,
                name: String::new(),
            },
            ["CREATE", "shop", id, "public"] if valid_endpoint_id(id) => Ask::CreateArcade {
                host: s(id),
                secret: None,
                public: true,
                name: String::new(),
            },
            [
                "CREATE",
                "shop",
                id,
                vis @ ("public" | "private"),
                ref name @ ..,
            ] if valid_endpoint_id(id) && !arcade_name(&name.join(" ")).is_empty() => {
                Ask::CreateArcade {
                    host: s(id),
                    secret: None,
                    public: vis == "public",
                    name: arcade_name(&name.join(" ")),
                }
            }
            [
                "CREATE",
                "seatless",
                id,
                vis @ ("public" | "private"),
                ref name @ ..,
            ] if valid_endpoint_id(id) => Ask::CreateSeatlessArcade {
                host: s(id),
                public: vis == "public",
                name: arcade_name(&name.join(" ")),
            },
            [
                "CREATE",
                "0506",
                id,
                max,
                vis @ ("public" | "private"),
                ref name @ ..,
            ] if valid_endpoint_id(id) => {
                let max = max.parse().ok().filter(|m| super::SEATS.contains(m))?;
                Ask::Create0506 {
                    host: s(id),
                    max,
                    public: vis == "public",
                    name: arcade_name(&name.join(" ")),
                }
            }
            ["JOIN", "0506", c] => Ask::Join0506 {
                code: s(c),
                seat: None,
            },
            ["JOIN", "0506", c, n] => Ask::Join0506 {
                code: s(c),
                seat: Some(n.parse().ok()?),
            },
            ["JOIN", c] => Ask::JoinArcade {
                code: s(c),
                seat: None,
            },
            ["JOIN", c, n] => Ask::JoinArcade {
                code: s(c),
                seat: Some(n.parse().ok()?),
            },
            ["SHOP", t] => Ask::Arcade {
                ticket: s(t),
                own: None,
            },
            ["SHOP", t, id] if valid_endpoint_id(id) => Ask::Arcade {
                ticket: s(t),
                own: Some(s(id)),
            },
            ["READY", id, t] => Ask::Ready {
                id: s(id),
                ticket: s(t),
            },
            ["CLOSE", id, t] => Ask::Close {
                id: s(id),
                ticket: s(t),
            },
            _ => return None,
        })
    }
}

/// The whole answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lobby {
    pub v: u32,
    pub edition: String,
    /// Seconds since the Unix epoch, when the desk built the answer.
    pub at: u64,
    #[serde(default, rename = "shops")] // wire field kept: older clients and desks read `shops`
    pub arcades: Vec<Arcade>,
    #[serde(default)]
    pub vs: Vec<VsRoom>,
    /// The server's notice to players, when one is live ([`ServerNotice`]); desks before it send none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<ServerNotice>,
}

/// A notice id: at most this many characters.
pub const NOTICE_ID_LEN: usize = 64;
/// A notice's text, in each language: at most this many characters (three lines of the panel's message line).
pub const NOTICE_TEXT_LEN: usize = 160;
/// A self-hosted arcade's notice as its host types it: at most this many characters, so the guest's "Arcade notice:"
/// prefix fits in [`NOTICE_TEXT_LEN`].
pub const HOST_NOTICE_LEN: usize = 140;

/// A short notice from the server's operator ("server update at 23:00"), in English and maybe Italian and Japanese.
/// The Launcher shows it and hands it to the panel (`data\notice.json`), which shows each `id` once.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerNotice {
    pub id: String,
    pub en: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub it: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ja: Option<String>,
}

impl ServerNotice {
    /// Bounded and on one line: control characters become spaces, invisible and bidi format characters go, each part
    /// trimmed and cut to its length; an empty `it`/`ja` is missing. `None` when the id or the English text is empty.
    pub fn clean(self) -> Option<ServerNotice> {
        fn line(s: &str, max: usize) -> String {
            let s: String = s
                .chars()
                .filter(|&c| shown(c))
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            s.trim()
                .chars()
                .take(max)
                .collect::<String>()
                .trim_end()
                .to_owned()
        }
        let opt = |s: Option<String>| {
            s.map(|s| line(&s, NOTICE_TEXT_LEN))
                .filter(|s| !s.is_empty())
        };
        let n = ServerNotice {
            id: line(&self.id, NOTICE_ID_LEN),
            en: line(&self.en, NOTICE_TEXT_LEN),
            it: opt(self.it),
            ja: opt(self.ja),
        };
        (!n.id.is_empty() && !n.en.is_empty()).then_some(n)
    }

    /// The text in language `code` ("en", "it", "ja"), else English.
    pub fn text(&self, code: &str) -> &str {
        match code {
            "it" => self.it.as_deref(),
            "ja" => self.ja.as_deref(),
            _ => None,
        }
        .unwrap_or(&self.en)
    }

    /// Not shown yet: `seen` (the id shown last) is another id.
    pub fn unseen(&self, seen: Option<&str>) -> bool {
        seen.map(str::trim) != Some(self.id.as_str())
    }
}

impl Lobby {
    /// Reads one answer line. A version this build does not know is an error, not a guess.
    pub fn parse(line: &str) -> Result<Lobby, String> {
        let l: Lobby = serde_json::from_str(line.trim()).map_err(|e| e.to_string())?;
        if l.v != VERSION {
            return Err(format!(
                "lobby version {} (this build reads {VERSION})",
                l.v
            ));
        }
        Ok(l)
    }

    /// The answer as one line, newline included.
    pub fn line(&self) -> String {
        let mut s = serde_json::to_string(self).expect("plain data serializes");
        s.push('\n');
        s
    }
}

/// Connect, send, read time-outs: the Launcher's polling thread must never hang on a dead desk.
const TIMEOUT: Duration = Duration::from_secs(3);

/// One request line, one answer line (at most [`MAX_ANSWER`] bytes), the desk hangs up.
fn ask(addr: SocketAddr, line: &str) -> Result<String, String> {
    let io = |e: std::io::Error| e.to_string();
    let mut c = TcpStream::connect_timeout(&addr, TIMEOUT).map_err(io)?;
    c.set_read_timeout(Some(TIMEOUT)).map_err(io)?;
    c.set_write_timeout(Some(TIMEOUT)).map_err(io)?;
    c.write_all(line.as_bytes()).map_err(io)?;
    let mut buf = Vec::new();
    c.take(MAX_ANSWER as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(io)?;
    if buf.len() > MAX_ANSWER {
        return Err("answer too long".into());
    }
    Ok(String::from_utf8_lossy(&buf).trim().to_string())
}

/// `LOBBY edition`: the desk's answer, or why there is none (`ERR slow` included).
pub fn fetch(addr: SocketAddr, edition: &str) -> Result<Lobby, String> {
    let a = ask(
        addr,
        &Ask::Lobby {
            edition: edition.into(),
        }
        .line(),
    )?;
    if a.starts_with("ERR") {
        return Err(a);
    }
    Lobby::parse(&a)
}

/// `OK` true, `GONE` false, anything else the error.
fn ok_gone(a: String) -> Result<bool, String> {
    match a.as_str() {
        "OK" => Ok(true),
        "GONE" => Ok(false),
        _ => Err(a),
    }
}

/// `CREATE vs` (or `CREATE vs open`, the open pool): a room with this PC on seat 1.
pub fn create(addr: SocketAddr, open: bool) -> Result<Created, String> {
    let a = ask(addr, &Ask::Create { open }.line())?;
    Created::parse(&a).ok_or(a)
}

/// `CREATE shop ID [SECRET] [public]` (2017-18): an arcade room for the PC whose arcade tunnel is `host`, this PC on
/// seat 1; `public` lists it in `LOBBY` (never its code) under `name` ([`arcade_name`] applied; empty: the desk's
/// own); `secret` ([`valid_room_secret`]) gets the code of its last room again.
pub fn create_arcade(
    addr: SocketAddr,
    host: &str,
    secret: Option<&str>,
    public: bool,
    name: &str,
) -> Result<Created, String> {
    let a = ask(
        addr,
        &Ask::CreateArcade {
            host: host.into(),
            secret: secret.map(Into::into),
            public,
            name: arcade_name(name),
        }
        .line(),
    )?;
    Created::parse(&a).ok_or(a)
}

/// `CREATE seatless ID public|private [NAME...]` (2017-18): [`create_arcade`] for a server that hosts the arcade and
/// plays no game (forza-arcade): it takes no room seat, so 8 guests fit. `Created::Room` has seat 0.
pub fn create_seatless_arcade(
    addr: SocketAddr,
    host: &str,
    public: bool,
    name: &str,
) -> Result<Created, String> {
    let a = ask(
        addr,
        &Ask::CreateSeatlessArcade {
            host: host.into(),
            public,
            name: arcade_name(name),
        }
        .line(),
    )?;
    parse_seatless(&a)
}

/// A seatless host's answer (`ROOM id code t 0`), or [`Created::parse`]: `Created::parse` takes the VS rooms' 1-2.
fn parse_seatless(a: &str) -> Result<Created, String> {
    match a.split_whitespace().collect::<Vec<_>>()[..] {
        ["ROOM", id, code, t, "0"] => Ok(Created::Room {
            id: id.into(),
            code: code.into(),
            ticket: t.into(),
            seat: 0,
        }),
        _ => Created::parse(a).ok_or_else(|| a.to_owned()),
    }
}

/// `CREATE 0506 ID MAX public|private [NAME...]` (2005-06, on a 2017-18 desk): a WCCF 2005-06 room for the PC whose
/// tunnel is `host`, `max` guest seats (1-8), the host on seat 0; `public` lists it in `LOBBY 2005-06` (never its
/// code) under `name` ([`arcade_name`] applied; empty: the desk's own).
pub fn create_0506(
    addr: SocketAddr,
    host: &str,
    max: u8,
    public: bool,
    name: &str,
) -> Result<Created, String> {
    let a = ask(
        addr,
        &Ask::Create0506 {
            host: host.into(),
            max,
            public,
            name: arcade_name(name),
        }
        .line(),
    )?;
    parse_seatless(&a)
}

/// `JOIN CODE [n]`: a guest seat in the arcade room with that code, or in the listed room with that id.
pub fn join_arcade(addr: SocketAddr, code: &str, seat: Option<u8>) -> Result<Reserved, String> {
    let a = ask(
        addr,
        &Ask::JoinArcade {
            code: code.into(),
            seat,
        }
        .line(),
    )?;
    Reserved::parse(&a).ok_or(a)
}

/// `JOIN 0506 CODE|ID [n]` (2005-06): a guest seat (1..=MAX) in a 2005-06 room, by its code or a listed room's id.
pub fn join_0506(addr: SocketAddr, code: &str, seat: Option<u8>) -> Result<Reserved, String> {
    let a = ask(
        addr,
        &Ask::Join0506 {
            code: code.into(),
            seat,
        }
        .line(),
    )?;
    Reserved::parse(&a).ok_or(a)
}

/// `LOBBY 2005-06`: the public 2005-06 rooms a 2017-18 desk lists (`edition` `2005-06`, never its own arcade).
pub fn fetch_0506(addr: SocketAddr) -> Result<Lobby, String> {
    fetch(addr, LOBBY_0506)
}

/// `SHOP t [ID]`: the room's other tunnel ids for this ticket; `Ok(None)` when the desk says `GONE`.
pub fn arcade_peers(
    addr: SocketAddr,
    ticket: &str,
    own: Option<&str>,
) -> Result<Option<Peers>, String> {
    let a = ask(
        addr,
        &Ask::Arcade {
            ticket: ticket.into(),
            own: own.map(str::to_owned),
        }
        .line(),
    )?;
    if a == "GONE" {
        return Ok(None);
    }
    Peers::parse(&a).map(Some).ok_or(a)
}

/// `READY id t`: true while the room and the ticket's seat still exist.
pub fn ready(addr: SocketAddr, id: &str, ticket: &str) -> Result<bool, String> {
    ok_gone(ask(
        addr,
        &Ask::Ready {
            id: id.into(),
            ticket: ticket.into(),
        }
        .line(),
    )?)
}

/// `CLOSE id t`: the host closes the room (the guest's ticket is let go by the desk).
pub fn close(addr: SocketAddr, id: &str, ticket: &str) -> Result<bool, String> {
    ok_gone(ask(
        addr,
        &Ask::Close {
            id: id.into(),
            ticket: ticket.into(),
        }
        .line(),
    )?)
}

/// `RESERVE id`: a seat held for [`LEASE_SECS`]. Claim it with `WANT ... TICKET t`.
pub fn reserve(addr: SocketAddr, id: &str) -> Result<Reserved, String> {
    reserve_seat(addr, id, None)
}

/// `RESERVE id n`: that seat (a rejoin), or the lowest free one when `seat` is `None`.
pub fn reserve_seat(addr: SocketAddr, id: &str, seat: Option<u8>) -> Result<Reserved, String> {
    let a = ask(
        addr,
        &Ask::Reserve {
            id: id.into(),
            seat,
        }
        .line(),
    )?;
    Reserved::parse(&a).ok_or(a)
}

/// `HEARTBEAT t`: true while the desk still holds the seat (send every [`HEARTBEAT_EVERY`] seconds).
pub fn heartbeat(addr: SocketAddr, ticket: &str) -> Result<bool, String> {
    ok_gone(ask(
        addr,
        &Ask::Heartbeat {
            ticket: ticket.into(),
        }
        .line(),
    )?)
}

/// `RELEASE t`: the seat is free at once; false when the ticket is spent, expired or unknown.
pub fn release(addr: SocketAddr, ticket: &str) -> Result<bool, String> {
    ok_gone(ask(
        addr,
        &Ask::Release {
            ticket: ticket.into(),
        }
        .line(),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{"v":1,"edition":"2017-18","at":1792400000,"shops":[{"id":"k3f9q2","name":"FORZA ROMA","seats":3,"max":8,"state":"open","next_entry":32,"lang":"it"},{"id":"m1","name":"MILANO CUP","seats":5,"max":8,"state":"in_match"}],"vs":[{"id":"r7x1","code":"K7QM","players":1,"max":2,"kind":2}]}"#;

    #[test]
    fn parses_and_round_trips() {
        let l = Lobby::parse(SAMPLE).unwrap();
        assert_eq!(l.arcades.len(), 2);
        assert_eq!(l.arcades[0].state, State::Open);
        assert_eq!(l.arcades[1].state, State::InMatch);
        assert_eq!(l.arcades[1].next_entry, None);
        assert_eq!(l.vs[0].code, "K7QM");
        assert_eq!(l.line(), format!("{SAMPLE}\n"));
        assert_eq!(Lobby::parse(&l.line()).unwrap(), l);
    }

    /// The desk hands out seats 1-8: a `TICKET` naming any other number is no ticket (`CREATED` guards its own).
    #[test]
    fn a_reserved_seat_is_one_to_eight() {
        for (line, seat) in [("TICKET t 1", 1), ("TICKET t 8", 8)] {
            assert_eq!(
                Reserved::parse(line),
                Some(Reserved::Ticket {
                    ticket: "t".into(),
                    seat
                }),
                "{line}"
            );
        }
        for line in ["TICKET t 0", "TICKET t 9", "TICKET t 200", "TICKET t x"] {
            assert_eq!(Reserved::parse(line), None, "{line}");
        }
    }

    #[test]
    fn a_notice_rides_along_and_older_answers_have_none() {
        assert_eq!(Lobby::parse(SAMPLE).unwrap().notice, None);
        let j = r#"{"v":1,"edition":"2017-18","at":1,"notice":{"id":"n1","en":"Server update at 23:00","ja":"23:00に更新"}}"#;
        let n = Lobby::parse(j).unwrap().notice.unwrap();
        assert_eq!(n.text("ja"), "23:00に更新");
        // no Italian: English
        assert_eq!(n.text("it"), "Server update at 23:00");
        assert_eq!(n.text("en"), "Server update at 23:00");
        assert!(
            Lobby::parse(&Lobby::parse(j).unwrap().line())
                .unwrap()
                .notice
                .is_some()
        );
    }

    #[test]
    fn a_notice_is_cleaned_and_shown_once() {
        let n = ServerNotice {
            id: " n2 ".into(),
            en: format!("line one\nline\u{7}two {}", "x".repeat(400)),
            it: Some(" \t ".into()),
            ja: Some("日本語".repeat(100)),
        }
        .clean()
        .unwrap();
        assert_eq!(n.id, "n2");
        assert!(n.en.starts_with("line one line two x"));
        assert!(!n.en.chars().any(char::is_control));
        assert_eq!(n.en.chars().count(), NOTICE_TEXT_LEN);
        assert_eq!(n.it, None);
        assert_eq!(n.ja.as_ref().unwrap().chars().count(), NOTICE_TEXT_LEN);
        let blank = ServerNotice {
            id: "n3".into(),
            en: "\r\n".into(),
            ..ServerNotice::default()
        };
        assert_eq!(blank.clean(), None);
        // a peer's text (a self-hosted arcade's) cannot show reversed or hide words
        let peer = ServerNotice {
            id: "h1".into(),
            en: format!("open \u{202E}late\u{200B} tonight {}", "y".repeat(400)),
            ..ServerNotice::default()
        }
        .clean()
        .unwrap();
        assert!(peer.en.starts_with("open late tonight y"), "{}", peer.en);
        assert_eq!(peer.en.chars().count(), NOTICE_TEXT_LEN);
        assert!(n.unseen(None) && n.unseen(Some("n1")));
        assert!(!n.unseen(Some("n2\n")));
    }

    #[test]
    fn room_occupants_round_trip() {
        let j = r#"{"v":1,"edition":"2017-18","at":1,"vs":[{"id":"r7x1","code":"K7QM","players":2,"max":2,"kind":2,"occupants":[{"seat":1,"club":"A7K2","ready":true},{"seat":2,"club":"Q3ZD","ready":false}]}]}"#;
        let l = Lobby::parse(j).unwrap();
        assert_eq!(l.vs[0].occupants[1].club, "Q3ZD");
        assert!(l.vs[0].occupants[0].ready && !l.vs[0].occupants[1].ready);
        assert_eq!(Lobby::parse(&l.line()).unwrap(), l);
    }

    /// The arcade-room words: only a well-formed tunnel id is a word.
    #[test]
    fn arcade_room_words_round_trip() {
        let id = "ab".repeat(32);
        for ask in [
            Ask::CreateArcade {
                host: id.clone(),
                secret: None,
                public: false,
                name: String::new(),
            },
            Ask::CreateArcade {
                host: id.clone(),
                secret: None,
                public: true,
                name: String::new(),
            },
            Ask::CreateArcade {
                host: id.clone(),
                secret: None,
                public: false,
                name: "Sala Roma".into(),
            },
            Ask::CreateArcade {
                host: id.clone(),
                secret: None,
                public: true,
                name: "ゲームセンター 1".into(),
            },
            Ask::CreateArcade {
                host: id.clone(),
                secret: Some("cd".repeat(32)),
                public: false,
                name: String::new(),
            },
            Ask::CreateArcade {
                host: id.clone(),
                secret: Some("cd".repeat(32)),
                public: true,
                name: "Sala Roma".into(),
            },
            Ask::CreateSeatlessArcade {
                host: id.clone(),
                public: true,
                name: String::new(),
            },
            Ask::CreateSeatlessArcade {
                host: id.clone(),
                public: false,
                name: "Universal Cup".into(),
            },
            Ask::JoinArcade {
                code: "K7QMZD".into(),
                seat: None,
            },
            Ask::JoinArcade {
                code: "K7QMZD".into(),
                seat: Some(3),
            },
            Ask::Arcade {
                ticket: "0123456789abcdef".into(),
                own: None,
            },
            Ask::Arcade {
                ticket: "0123456789abcdef".into(),
                own: Some(id.clone()),
            },
        ] {
            assert_eq!(Ask::parse(&ask.line()), Some(ask.clone()), "{ask:?}");
        }
        assert_eq!(Ask::parse("CREATE shop 1.2.3.4"), None);
        assert_eq!(Ask::parse(&format!("SHOP t {}", &id[..60])), None);
        assert_eq!(Ask::parse(&format!("CREATE shop {id} hidden Roma")), None);
        assert_eq!(
            Ask::parse(&format!("CREATE shop {id} {} private", &id[..60])),
            None
        );
    }

    /// The 2005-06 room words: only a well-formed tunnel id and a MAX of guest seats 1-8 are words.
    #[test]
    fn rooms_0506_words_round_trip() {
        let id = "ab".repeat(32);
        for ask in [
            Ask::Create0506 {
                host: id.clone(),
                max: 1,
                public: false,
                name: String::new(),
            },
            Ask::Create0506 {
                host: id.clone(),
                max: 8,
                public: true,
                name: "Sala 2005".into(),
            },
            Ask::Join0506 {
                code: "K7QMZD".into(),
                seat: None,
            },
            Ask::Join0506 {
                code: id.clone(),
                seat: Some(4),
            },
            Ask::Lobby {
                edition: "2005-06".into(),
            },
        ] {
            assert_eq!(Ask::parse(&ask.line()), Some(ask.clone()), "{ask:?}");
        }
        assert_eq!(
            Ask::Create0506 {
                host: id.clone(),
                max: 4,
                public: false,
                name: String::new(),
            }
            .line(),
            format!("CREATE 0506 {id} 4 private\n")
        );
        assert_eq!(
            Ask::Create0506 {
                host: id.clone(),
                max: 4,
                public: true,
                name: "Sala".into(),
            }
            .line(),
            format!("CREATE 0506 {id} 4 public Sala\n")
        );
        assert_eq!(Ask::parse("CREATE 0506 1.2.3.4 4 public"), None);
        assert_eq!(Ask::parse(&format!("CREATE 0506 {id} 0 public")), None);
        assert_eq!(Ask::parse(&format!("CREATE 0506 {id} 9 public")), None);
        assert_eq!(Ask::parse(&format!("CREATE 0506 {id} 4")), None);
        assert_eq!(Ask::parse(&format!("CREATE 0506 {id} x public")), None);
    }

    /// The 2005-06 client calls send the words and read the desk's answers.
    #[test]
    fn client_calls_for_rooms_0506_send_the_words() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let desk = std::thread::spawn(move || {
            let mut heard = vec![];
            for _ in 0..3 {
                let (c, _) = l.accept().unwrap();
                let mut line = String::new();
                std::io::BufRead::read_line(&mut std::io::BufReader::new(&c), &mut line).unwrap();
                let answer = match Ask::parse(&line) {
                    Some(Ask::Lobby { edition }) if edition == "2005-06" => {
                        r#"{"v":1,"edition":"2005-06","at":1}"#.to_owned() + "\n"
                    }
                    Some(Ask::Create0506 { host, max: 2, .. }) if host == "ab".repeat(32) => {
                        "ROOM r7x1 K7QMZD t9 0\n".to_owned()
                    }
                    Some(Ask::Join0506 {
                        code,
                        seat: Some(1),
                    }) if code == "r7x1" => "TICKET t10 1\n".to_owned(),
                    _ => "ERR\n".to_owned(),
                };
                (&c).write_all(answer.as_bytes()).unwrap();
                heard.push(line);
            }
            heard
        });
        let l = fetch_0506(addr).unwrap();
        assert_eq!((l.edition.as_str(), l.arcades.len()), ("2005-06", 0));
        let created = create_0506(addr, &"ab".repeat(32), 2, true, "Sala").unwrap();
        assert_eq!(
            created,
            Created::Room {
                id: "r7x1".into(),
                code: "K7QMZD".into(),
                ticket: "t9".into(),
                seat: 0,
            }
        );
        assert_eq!(
            join_0506(addr, "r7x1", Some(1)).unwrap(),
            Reserved::Ticket {
                ticket: "t10".into(),
                seat: 1
            }
        );
        let heard = desk.join().unwrap();
        assert_eq!(
            heard,
            [
                "LOBBY 2005-06\n".to_owned(),
                format!("CREATE 0506 {} 2 public Sala\n", "ab".repeat(32)),
                "JOIN 0506 r7x1 1\n".to_owned(),
            ]
        );
    }

    /// A room's name loses control characters and extra spaces, and stops at 24 characters.
    #[test]
    fn arcade_names_fit_the_line() {
        assert_eq!(arcade_name("  Sala\t Roma \n"), "Sala Roma");
        assert_eq!(arcade_name("a\u{7}b"), "ab");
        assert_eq!(
            arcade_name("\u{202E}amoR \u{200B} alaS\u{2066}\u{FEFF}"),
            "amoR alaS"
        );
        assert_eq!(arcade_name(" \r\n "), "");
        assert_eq!(
            arcade_name(&"ゲ".repeat(30)).chars().count(),
            ARCADE_NAME_LEN
        );
        assert_eq!(
            arcade_name(&format!("{} x", "a".repeat(23))),
            "a".repeat(23)
        );
    }

    #[test]
    fn words_round_trip() {
        for a in [
            Ask::Lobby {
                edition: "2017-18".into(),
            },
            Ask::Reserve {
                id: "r7x1".into(),
                seat: None,
            },
            Ask::Reserve {
                id: "k3".into(),
                seat: Some(3),
            },
            Ask::Heartbeat {
                ticket: "t1".into(),
            },
            Ask::Release {
                ticket: "t1".into(),
            },
            Ask::Create { open: false },
            Ask::Create { open: true },
            Ask::Ready {
                id: "r7x1".into(),
                ticket: "t1".into(),
            },
            Ask::Close {
                id: "r7x1".into(),
                ticket: "t1".into(),
            },
        ] {
            assert_eq!(Ask::parse(&a.line()), Some(a.clone()), "{a:?}");
        }
        assert_eq!(Ask::Create { open: false }.line(), "CREATE vs\n");
        assert_eq!(Ask::parse("READY r7x1"), None); // no ticket: no seat to mark
        assert_eq!(Ask::parse("CREATE shop"), None);
        for c in [
            Created::Room {
                id: "r7x1".into(),
                code: "K7QM".into(),
                ticket: "t9".into(),
                seat: 2,
            },
            Created::Full,
        ] {
            assert_eq!(Created::parse(&c.line()), Some(c.clone()));
        }
        assert_eq!(Created::parse("ERR slow"), None);
        assert_eq!(Created::parse("ROOM r7x1 K7QM t9 3"), None);
        // seat 0 is a seatless arcade host's, never a VS room's
        assert_eq!(Created::parse("ROOM r7x1 K7QM t9 0"), None);
    }

    /// The client calls against a stand-in desk that answers each word as B4's desk will.
    #[test]
    fn client_calls_send_the_words() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let desk = std::thread::spawn(move || {
            let mut heard = vec![];
            for _ in 0..4 {
                let (c, _) = l.accept().unwrap();
                let mut line = String::new();
                std::io::BufRead::read_line(&mut std::io::BufReader::new(&c), &mut line).unwrap();
                let answer = match Ask::parse(&line) {
                    // the old desk's 3-field form: seat 1
                    Some(Ask::Create { open: false }) => "ROOM r7x1 K7QM t9\n",
                    Some(Ask::Create { open: true }) => "FULL\n",
                    Some(Ask::Ready { .. }) => "OK\n",
                    Some(Ask::Close { .. }) => "GONE\n",
                    _ => "ERR\n",
                };
                (&c).write_all(answer.as_bytes()).unwrap();
                heard.push(line);
            }
            heard
        });
        let room = Created::Room {
            id: "r7x1".into(),
            code: "K7QM".into(),
            ticket: "t9".into(),
            seat: 1,
        };
        assert_eq!(create(addr, false), Ok(room));
        assert_eq!(create(addr, true), Ok(Created::Full));
        assert_eq!(ready(addr, "r7x1", "t9"), Ok(true));
        assert_eq!(close(addr, "r7x1", "t9"), Ok(false));
        let heard = desk.join().unwrap();
        assert_eq!(
            heard,
            [
                "CREATE vs\n",
                "CREATE vs open\n",
                "READY r7x1 t9\n",
                "CLOSE r7x1 t9\n"
            ]
        );
    }

    #[test]
    fn refuses_other_versions_and_junk() {
        assert!(Lobby::parse(&SAMPLE.replace("\"v\":1", "\"v\":2")).is_err());
        assert!(Lobby::parse("ERR slow").is_err());
    }
}
