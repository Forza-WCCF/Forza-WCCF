//! The run's decisions, without Windows (port of play.py's pure parts): what the command line asks, the card rule,
//! what a game window's end means, whether a run went wrong, which seat an online PC takes and when RESTART NOW needs
//! only the cabinet.  Their cases are ported from test_ended.py, test_take_seat.py and play.py's own rules.

use forza::online::club::NotIn;
use forza::online::seat::{Fault, SeatError};
use forza_ui::lobby::{CupPlan, CupRefused};

use super::Text;
use crate::card::Session;

/// debug::run's line when it ends a game because its window was closed.
pub const WINDOW_CLOSED: &str = "its window was closed";
/// debug::run's line when a game's main process ends by itself with exit code 0 (no window closing, no crash).
pub const CLEAN_EXIT: &str = "process exited, exit code 0x00000000";
/// debug::run's words at a crash.
pub const CRASH_SIGNS: [&str; 2] = ["SECOND-chance / FATAL", "STOP: invalid parameter"];
/// The projector's launcher log: closing the projector leaves the seats playing.
pub const PROJECTOR_LOG: &str = "run_projector.txt";

/// The Launcher log's start-up line: milliseconds since the start began (PLAY) at the end of `stage`.
pub fn startup_line(stage: &str, since: std::time::Duration) -> String {
    format!("startup: {stage} {}", since.as_millis())
}

/// What a run is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Everything on this PC.
    Local,
    /// The server side only, for other players' PCs.
    Server,
    /// 2017-18 `server lan`: the server side for PCs on this network only: desk and relay open to it, LAN searches
    /// answered (`forza::online::lan`), no arcade tunnel or lobby room (no internet needed).
    LanServer,
    /// The cabinet only, on the server at this address; a seat asked for (1-8), or the next free one.
    Remote(String, Option<u8>),
    /// 2017-18 online: everything on this PC (its own arcade), the clubs and VS on the server data\panel.txt names
    /// (`server=`, the value held here) through [`vs_target`].
    Vs(String),
}

impl Mode {
    /// `server` or `server lan`.
    pub fn is_server(&self) -> bool {
        matches!(self, Self::Server | Self::LanServer)
    }

    pub fn word(&self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Server | Self::LanServer => "server",
            Self::Remote(..) => "remote",
            Self::Vs(_) => "vs",
        }
    }
}

/// The run's `session:` line in run_launcher.txt (SAVE LOGS copies every kept run's into pc.txt), to tell the players'
/// PCs apart: this PC's part (a server hosts, a remote seat is a guest, the rest plays solo), the arcade (the host's id
/// and room code, the guest's entry), the seat and the projector ("-" on a server).
pub fn session_line(mode: &Mode, arcade: Option<&str>, seat: u8, projector: Option<bool>) -> String {
    let role = match mode {
        Mode::Server | Mode::LanServer => "host",
        Mode::Remote(..) => "guest",
        Mode::Local | Mode::Vs(_) => "solo",
    };
    let projector = projector.map_or("-", |p| if p { "on" } else { "off" });
    format!(
        "session: role {role}, mode {}, arcade {}, seat {seat}, projector {projector}",
        mode.word(),
        arcade.unwrap_or("-")
    )
}

/// The line once the club came along: an online-VS run plays on this PC, in no arcade.
pub fn club_in_key(mode: &Mode) -> &'static str {
    if matches!(mode, Mode::Vs(_)) {
        "launcher.club_in_vs"
    } else {
        "launcher.club_in"
    }
}

/// A club the bring left home -> `Ok`: said, and the game starts on what the arcade has for the card; `Err`: the
/// arcade may hold the club with nothing to bring it home, so the start stops (#462).
pub fn club_not_in(why: NotIn, mode: &Mode) -> Result<Text, Text> {
    match why {
        NotIn::Home(why) => Ok(Text::Raw(why)),
        NotIn::Held(why) => Err(Text::key(if matches!(mode, Mode::Vs(_)) {
            "launcher.club_held_vs"
        } else {
            "launcher.club_held"
        })
        .arg("error", why)),
    }
}

/// A line after the run's start: online VS tells how two friends meet (FRIENDLY MATCH pairs one arcade's seats only)
/// when `arcade_rooms` (2017-18 with [`arcade_1718_on`]): otherwise the HOST ARCADE it points at is not there.
pub fn start_note_key(mode: &Mode, arcade_rooms: bool) -> Option<&'static str> {
    (arcade_rooms && matches!(mode, Mode::Vs(_))).then_some("launcher.run_vs_friend")
}

/// The Universal Cup a run's control gets from the saved choice (data\settings.json `cup`, read at `now`): the host
/// dialog's for a server, the PLAY tab's for local play, the same plan either way; VS keeps the game's times.
pub fn cup_plan(mode: &Mode, settings: &serde_json::Value, now: u32) -> Result<CupPlan, CupRefused> {
    match mode {
        Mode::Vs(_) => Ok(CupPlan::GameTimes),
        _ => crate::conf::cup_choice(settings).plan(now),
    }
}

/// What the command line asks (play.py's words).
#[derive(Debug, PartialEq, Eq)]
pub enum Words {
    /// A plain start: what the SETTINGS panel chose.
    Plain {
        debug: bool,
    },
    Start {
        mode: Mode,
        debug: bool,
    },
    /// "remote" without an address: the one remembered in data\settings.json.
    RemoteRemembered {
        seat: Option<u8>,
        debug: bool,
    },
    Stop {
        force: bool,
        check: bool,
    },
    Status,
    Show,
    Restart,
    /// Make the card pictures (what the Setup step runs last; also from a console).
    Pictures,
    /// Wrong words: what to say (exit 2).
    Wrong(String),
}

// 2017-18 with the shared arcade off: a server or remote run is refused (what the player is told:
// `launcher.run_online_1718`).

/// data\settings.json's switch for the 2017-18 shared arcade (ROADMAP M2): on unless `"shop_1718": false`; on lets
/// `server` (the host's control, desk and relay) and `remote HOST` (a seat on that host) run.
// the key keeps "shop" from before the arcade rename: players' settings.json already holds it
pub const ARCADE_1718: &str = "shop_1718";

/// The 2017-18 shared arcade is on unless data\settings.json says `"shop_1718": false` ([`ARCADE_1718`]).
pub fn arcade_1718_on(settings: &serde_json::Value) -> bool {
    settings[ARCADE_1718].as_bool() != Some(false)
}

/// 2017-18 refuses the shared-arcade modes (server, remote) unless `arcade` ([`ARCADE_1718`]) is on.
pub fn online_refused(edition: crate::Edition, mode: &Mode, arcade: bool) -> bool {
    edition == crate::Edition::E1718 && !arcade && (mode.is_server() || matches!(mode, Mode::Remote(..)))
}

/// `VSLINK_DELAY_MS` (tests only): milliseconds added to the arcade tunnel's round trip, 0-2000; anything else is none.
pub fn delay_knob(v: Option<&str>) -> std::time::Duration {
    let ms = v.and_then(|s| s.trim().parse::<u64>().ok()).filter(|ms| *ms <= 2000);
    std::time::Duration::from_millis(ms.unwrap_or(0))
}

/// AiMeDB answers every card the hash of its access code when the clubs are on another PC's game server: VS, and a
/// seat that joins an arcade elsewhere (each PC's AiMeDB numbers its own cards, so two homes' first cards would both be
/// Aime ID 1, one club). This PC alone, and a seat on this PC's own server (`own_store`, [`is_this_pc`] of the address
/// joined: its game server is this PC's store, where an older card's club lives under its old ID), keep the IDs the
/// store has; new cards get the hash there too.
pub fn aime_hashed(mode: &Mode, own_store: bool) -> bool {
    match mode {
        Mode::Local => false,
        Mode::Remote(..) => !own_store,
        Mode::Vs(_) | Mode::Server | Mode::LanServer => true,
    }
}

/// The seat joined at `ip` plays on this PC's store ([`aime_hashed`]): `ip` is this PC, and not through the arcade
/// tunnel, whose local end is 127.0.0.1 although the arcade's game server is the host's.
pub fn own_store(ip: &str, tunnelled: bool) -> bool {
    !tunnelled && is_this_pc(ip)
}

/// `ip` is this PC: a loopback address, or one a socket here can bind (one of this PC's own addresses).
pub fn is_this_pc(ip: &str) -> bool {
    is_own(ip, |a| std::net::UdpSocket::bind((a, 0)).is_ok())
}

/// [`is_this_pc`], with what says whether a socket here can bind an address.
fn is_own(ip: &str, binds: impl Fn(std::net::IpAddr) -> bool) -> bool {
    ip.parse::<std::net::IpAddr>()
        .is_ok_and(|a| !a.is_unspecified() && (a.is_loopback() || binds(a)))
}

/// The seat to play with when the server's seat desk cannot be reached: only 2010-11 servers may run without one
/// ([`SeatError::no_desk_seat`]); a 2017-18 arcade always has its desk, so there it is a stop, never seat 1.
pub fn desk_fallback(edition: crate::Edition, e: &SeatError, asked: Option<u8>) -> Option<(u8, bool)> {
    e.no_desk_seat(asked).filter(|_| edition == crate::Edition::E1011)
}

/// Where a 2017-18 online run plays: the game server (control's GAME_SVR_IP / GAME_SVR_PORT, with GAME_SVR_ENTRY=1)
/// and, for a VS room the lobby held, the desk that holds its ticket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VsTarget {
    pub host: String,
    pub port: u16,
    /// The room's desk address and ticket (data\panel.txt `server=` and `ticket=`).
    pub room: Option<(String, String)>,
}

/// data\panel.txt's `server=` and `ticket=` and data\settings.json `club_server` into a [`VsTarget`]. A held room
/// plays on its own server's game server (port [`crate::choices::CLUB_PORT`]; `server=` is the lobby's entry, whose
/// `:port` is the desk's); else a club server overrides the panel's server. `Err`: what is wrong, for the player.
pub fn vs_target(panel: &str, club_server: &str) -> Result<VsTarget, Text> {
    use crate::choices::{CLUB_PORT, host_port, panel_value, parse_club_server};
    let server = panel_value(panel, "server")
        .and_then(|s| host_port(&s, CLUB_PORT))
        .map(|(h, _)| h);
    let ticket = panel_value(panel, "ticket").filter(|t| !t.is_empty());
    let club = club_server.trim();
    if let (Some(s), Some(t)) = (&server, ticket) {
        return Ok(VsTarget {
            host: s.clone(),
            port: CLUB_PORT,
            room: Some((s.clone(), t)),
        });
    }
    if !club.is_empty() {
        let (host, port) =
            parse_club_server(club).ok_or_else(|| Text::key("launcher.run_bad_club_server").arg("club", club))?;
        return Ok(VsTarget { host, port, room: None });
    }
    match server {
        Some(host) => Ok(VsTarget {
            host,
            port: CLUB_PORT,
            room: None,
        }),
        None => Err(Text::key("launcher.run_no_server_set")),
    }
}

pub const USAGE: &str = "Launcher.exe [local | server [lan] | remote [ADDRESS] [seat N]] [debug] | stop [force | check] | \
                         status | show | restart | pictures";

/// play.py main()'s reading of its words.
pub fn parse(words: &[String]) -> Words {
    let a: Vec<String> = words.iter().map(|w| w.to_lowercase()).collect();
    match a.first().map(String::as_str) {
        Some("stop") => {
            return Words::Stop {
                force: a.iter().any(|w| w == "force"),
                check: a.iter().any(|w| w == "check"),
            };
        }
        Some("status") => return Words::Status,
        Some("show") if a.len() == 1 => return Words::Show,
        Some("restart") => return Words::Restart,
        Some("pictures") if a.len() == 1 => return Words::Pictures,
        _ => {}
    }
    let debug = a.iter().any(|w| w == "debug");
    let rest: Vec<&str> = a.iter().map(String::as_str).filter(|w| *w != "debug").collect();
    match rest.as_slice() {
        [] => Words::Plain { debug },
        ["local"] => Words::Start {
            mode: Mode::Local,
            debug,
        },
        ["server"] => Words::Start {
            mode: Mode::Server,
            debug,
        },
        ["server", "lan"] => Words::Start {
            mode: Mode::LanServer,
            debug,
        },
        ["remote", more @ ..] => {
            let mut words = more.to_vec();
            let mut seat = None;
            if words.len() >= 2 && words[words.len() - 2] == "seat" {
                match words[words.len() - 1].parse::<u8>() {
                    Ok(n) if (1..=8).contains(&n) && words[words.len() - 1].bytes().all(|b| b.is_ascii_digit()) => {
                        seat = Some(n);
                    }
                    _ => {
                        return Words::Wrong(
                            "Seats are 1 to 8, e.g. Launcher.exe remote 192.168.1.20 seat 2. Leave the seat out for the next free one."
                                .into(),
                        );
                    }
                }
                words.truncate(words.len() - 2);
            }
            match words.as_slice() {
                [] => Words::RemoteRemembered { seat, debug },
                [ip] if crate::choices::host_port(ip, forza::online::SEAT_PORT).is_some() => Words::Start {
                    mode: Mode::Remote((*ip).to_owned(), seat),
                    debug,
                },
                [ip] => Words::Wrong(format!(
                    "\"{ip}\" is not a server address. Use a name or an IP like 192.168.1.20, plus :PORT if the seat desk uses another port."
                )),
                _ => Words::Wrong(USAGE.into()),
            }
        }
        _ => Words::Wrong(USAGE.into()),
    }
}

/// `stop`: the server run on this PC is asked too unless the cabinet run beside it is still on after its own stop was
/// asked (refused by the card rule, or no answer: a "Stop anyway?" box nobody answered). `run_answer`: None when no
/// cabinet run was on when asked (or one started since). The seat's match needs the server.
pub fn stop_server_too(run_answer: Option<i32>, run_still_on: bool) -> bool {
    run_answer.map_or(!run_still_on, |a| a == super::OK) || !run_still_on
}

/// An arcade server: a plain stop (or restart) waits while this PC's seat still runs beside it or guests are connected
/// through its tunnel (their match is on this server); `force` goes on. The refusal's words, or None.
pub fn arcade_rule(force: bool, seat_on: bool, guests: usize) -> Option<Text> {
    if force || (!seat_on && guests == 0) {
        return None;
    }
    Some(if seat_on {
        Text::key("launcher.run_arcade_seat_on")
    } else if guests == 1 {
        Text::key("launcher.run_arcade_guest")
    } else {
        Text::key("launcher.run_arcade_guests").arg("n", guests)
    })
}

/// The line an arcade server's stop refusal ends with for the asker, never shown: how many guests are connected.
pub const GUESTS_LINE: &str = "guests=";

/// A refused stop's answer for the person at the stop: the lines to show, and the "Stop anyway?" question - the arcade's
/// connected guests when its answer counts them ([`GUESTS_LINE`]), else the match's.
pub fn stop_question(said: &str, edition: crate::Edition) -> (Vec<&str>, Text) {
    let mut guests = 0;
    let shown = said
        .lines()
        .filter(|l| match l.strip_prefix(GUESTS_LINE).and_then(|n| n.parse().ok()) {
            Some(n) => {
                guests = n;
                false
            }
            None => true,
        })
        .collect();
    let question = match guests {
        0 if edition == crate::Edition::E1718 => Text::key("launcher.msg_stop_anyway_1718"),
        0 => Text::key("launcher.msg_stop_anyway"),
        1 => Text::key("launcher.msg_stop_guest"),
        n => Text::key("launcher.msg_stop_guests").arg("n", n),
    };
    (shown, question)
}

/// A restart.request from the panel's crash screen (its line `force=crashed`): the control is gone, so the match and
/// the card session are lost already and the card rule must not keep the dead game running.
pub fn restart_forced(request: &str) -> bool {
    request.lines().any(|l| l.trim() == "force=crashed")
}

/// The card rule (play.py's stop_guard): while seat 1 runs, nothing that would end it goes on while the club card is in
/// the reader or a card session is open - unless forced.  The refusal's words, or None to go on.
pub fn card_rule(seat_up: bool, force: bool, card_in: Option<bool>, session: Session) -> Option<Text> {
    if !seat_up || force || (card_in == Some(false) && session != Session::Open) {
        return None;
    }
    Some(Text::key(if session == Session::Open {
        "launcher.run_card_session"
    } else if card_in == Some(true) {
        "launcher.run_card_in"
    } else {
        "launcher.run_card_unknown"
    }))
}

/// When a game window's launcher has ended (play.py's crashed_logs): `gone` = the logs of the window launchers that
/// have ended, `others_alive` = another game window still runs.  None: stop the rest (a seat window was closed, or none
/// is left).  Some(logs): they went by themselves (crashes) or the projector was closed - nothing stops, the other
/// windows keep running.
pub fn after_end(gone: &[&str], others_alive: bool, read: impl Fn(&str) -> String) -> Option<Vec<String>> {
    let mut gone: Vec<String> = gone.iter().map(|s| (*s).to_owned()).collect();
    gone.sort();
    gone.dedup();
    let seat_closed = gone
        .iter()
        .any(|log| log != PROJECTOR_LOG && read(log).contains(WINDOW_CLOSED));
    if seat_closed || !others_alive {
        return None;
    }
    Some(gone)
}

/// What the run says when `gone` (logs of windows that ended by themselves, from [`after_end`]) did not stop it: a
/// program that quit with exit code 0 ended, only the others crashed.
pub fn went_by_itself(gone: &[String], read: impl Fn(&str) -> String) -> Text {
    let (ended, crashed): (Vec<&str>, Vec<&str>) = gone.iter().map(String::as_str).partition(|log| {
        let log = read(log);
        log.contains(CLEAN_EXIT) || log.contains(WINDOW_CLOSED)
    });
    let list = |logs: &[&str]| logs.join(", ");
    match (ended.is_empty(), crashed.is_empty()) {
        (false, true) => Text::key("launcher.run_window_ended").arg("logs", list(&ended)),
        (false, false) => Text::key("launcher.run_window_ended_crashed")
            .arg("logs", list(&ended))
            .arg("crashed", list(&crashed)),
        _ => Text::key("launcher.run_window_crashed").arg("logs", list(&crashed)),
    }
}

/// Whether another game window counts as left for [`after_end`]. At home (one PC, one seat) a seat that went by itself
/// leaves only the projector, which nobody plays: that stops too. A projector crash still lets the seat play on, and in
/// an arcade the projector stays for the other PCs' seats.
pub fn windows_left(others_alive: bool, home: bool, seat_gone: bool) -> bool {
    others_alive && !(home && seat_gone)
}

/// Why a run went wrong, empty if it did not (play.py's went_wrong): a game window that went without being closed, a
/// crash a launcher recorded, the server link lost (forza_panel.dll's server_link.txt; a drop after the player's close is
/// written ENDED, not LOST, and is no fault).
pub fn went_wrong(launcher_logs: &[&str], read: impl Fn(&str) -> String) -> Vec<String> {
    let mut why: Vec<String> = launcher_logs
        .iter()
        .filter(|n| {
            let log = read(n);
            !log.contains(WINDOW_CLOSED) && !log.contains(CLEAN_EXIT)
        })
        .map(|n| format!("{n}: the game window went by itself, not closed"))
        .collect();
    let mut logs: Vec<&str> = launcher_logs.iter().copied().chain(["run_server.txt"]).collect();
    logs.sort_unstable();
    logs.dedup();
    for n in logs {
        let text = read(n);
        why.extend(
            CRASH_SIGNS
                .iter()
                .filter(|s| text.contains(**s))
                .map(|s| format!("{n}: a crash recorded ({s})")),
        );
    }
    why.extend(
        read("server_link.txt")
            .lines()
            .filter(|l| l.contains(" LOST "))
            .map(|l| format!("server_link.txt: {}", l.trim())),
    );
    why
}

/// The end's words when the host closed the arcade; `club`: whether the club came home at the end, None when none came
/// along. Not home: a save after its last good copy-back (a VS or a CPU match) may be missing at home.
pub fn host_closed_notice(club: Option<bool>) -> Text {
    Text::key(match club {
        None => "launcher.run_host_closed",
        Some(true) => "launcher.run_host_closed_club_safe",
        Some(false) => "launcher.run_host_closed_club_maybe_old",
    })
}

/// [`went_wrong`]'s reasons without the server link's LOST lines, which follow the host closing the arcade.
pub fn without_link_lost(why: Vec<String>) -> Vec<String> {
    why.into_iter()
        .filter(|w| !w.starts_with("server_link.txt: "))
        .collect()
}

/// Why no seat was taken on the server at `ip` (play.py's _seat_decision messages): every fault but "no broker" stops
/// the start, so two PCs never land on one seat (A4).
pub fn seat_refusal(e: &SeatError, asked: Option<u8>, ip: &str) -> Text {
    let detail = if e.detail.is_empty() {
        e.fault.as_str()
    } else {
        &e.detail
    };
    if let ["ERR", "dmath", theirs, mine] = detail.split_whitespace().collect::<Vec<_>>()[..] {
        return Text::key("launcher.run_dmath_differs")
            .arg("ip", ip)
            .arg("theirs", theirs)
            .arg("mine", mine);
    }
    let key = match e.fault {
        Fault::Full => "launcher.run_seat_full",
        Fault::Taken => {
            let seat = asked.map_or_else(|| "?".into(), |s| s.to_string());
            return Text::key("launcher.run_seat_taken").arg("seat", seat).arg("ip", ip);
        }
        Fault::NoAnswer => "launcher.run_desk_no_answer",
        Fault::NoBroker => "launcher.run_desk_unreachable",
        _ => "launcher.run_desk_refused",
    };
    Text::key(key).arg("ip", ip).arg("detail", detail)
}

/// RESTART NOW needs only the cabinet (play.py's cabinet_restart_fits) when a plain start would play the same way -
/// THIS PC, or ONLINE on the same server - and no change of the game's text is asked: the projector would come back
/// exactly as it is, so it is kept.  `panel` is data\panel.txt, `language` the game's text now ("en", "it", "");
/// `vs` (2017-18 online) data\settings.json `club_server` and the [`VsTarget`] the run started with: the same game
/// server, and no other VS room's ticket waiting in the panel (the run's own ticket left it at the start).
pub fn cabinet_restart_fits(
    mode: &Mode,
    has_cabinet: bool,
    panel: &str,
    language: &str,
    vs: (&str, Option<&VsTarget>),
) -> bool {
    use crate::choices::panel_value;
    if !has_cabinet {
        return false;
    }
    if english_change(panel, language).is_some() {
        return false;
    }
    let online = panel_value(panel, "play_on").is_some_and(|v| v.eq_ignore_ascii_case("online"));
    match mode {
        Mode::Remote(ip, _) => online && panel_value(panel, "server").as_deref() == Some(ip.as_str()),
        Mode::Local => !online,
        Mode::Vs(_) => {
            let (club, started) = vs;
            online
                && started.is_some_and(|s| {
                    vs_target(panel, club).is_ok_and(|now| {
                        (now.host.as_str(), now.port) == (s.host.as_str(), s.port)
                            && now.room.is_none_or(|r| Some(&r) == s.room.as_ref())
                    })
                })
        }
        Mode::Server | Mode::LanServer => false,
    }
}

/// The SETTINGS panel's english=on|it|off when it asks for another text than `language` has in place: the language
/// it asks for ("en", "it", "").
pub fn english_change(panel: &str, language: &str) -> Option<&'static str> {
    let want = match crate::choices::panel_value(panel, "english")?.to_lowercase().as_str() {
        "on" => "en",
        "it" => "it",
        "off" => "",
        _ => return None,
    };
    (want != language).then_some(want)
}

/// The `__COMPAT_LAYER` a game program starts with: `existing` (the Launcher's own, if any) plus `HighDpiAware`.  The
/// game programs declare no DPI awareness, so on a screen scaled above 100% Windows draws them at a lower size and
/// stretches the picture (and the panel on it) blurry; this per-process compatibility layer makes Windows give them
/// real pixels instead.  Nothing on the host changes: it is an environment variable of the child alone.
pub fn compat_layer(existing: Option<&str>) -> String {
    let mut layers: Vec<&str> = existing.unwrap_or_default().split_whitespace().collect();
    if !layers.iter().any(|l| l.eq_ignore_ascii_case("HighDpiAware")) {
        layers.push("HighDpiAware");
    }
    layers.join(" ")
}

/// The ports an arcade tunnel asks for. A host's: the usual ones (its tunnel binds none of them). A join's: 0 (any free
/// one, the tunnel says which it bound) for each this PC already holds: `tcp` reads its listening TCP ports,
/// `udp_taken` says whether a UDP port is taken. Windows lets the tunnel's 127.0.0.1 bind shadow a 0.0.0.0 listener on
/// the same port, TCP and UDP alike (this PC's own control or relay), and this PC's dials or datagrams to it would then
/// loop into the tunnel.
pub fn tunnel_ports(
    want: vslink::arcade::Ports,
    host: bool,
    tcp: impl FnOnce() -> Vec<u16>,
    udp_taken: impl FnOnce(u16) -> bool,
) -> vslink::arcade::Ports {
    if host {
        return want;
    }
    let listening = tcp();
    let free = |p: u16, taken: bool| if taken { 0 } else { p };
    vslink::arcade::Ports {
        control: free(want.control, listening.contains(&want.control)),
        desk: free(want.desk, listening.contains(&want.desk)),
        relay: free(want.relay, udp_taken(want.relay)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn online_vs_says_it_is_no_arcade() {
        let vs = Mode::Vs("5.6.7.8".into());
        assert_eq!(club_in_key(&vs), "launcher.club_in_vs");
        assert_eq!(start_note_key(&vs, true), Some("launcher.run_vs_friend"));
        assert_eq!(
            start_note_key(&vs, false),
            None,
            "no arcade rooms: no HOST ARCADE to point at"
        );
        let guest = Mode::Remote("1.2.3.4".into(), None);
        assert_eq!(club_in_key(&guest), "launcher.club_in");
        for m in [Mode::Local, Mode::Server, Mode::LanServer, guest] {
            assert_eq!(start_note_key(&m, true), None, "{m:?}");
        }
    }

    #[test]
    fn a_club_the_arcade_may_hold_stops_the_start() {
        let vs = Mode::Vs("5.6.7.8".into());
        let guest = Mode::Remote("1.2.3.4".into(), None);
        let home = club_not_in(NotIn::Home("refused".into()), &guest);
        assert_eq!(home, Ok(Text::Raw("refused".into())));
        let held = |m: &Mode| club_not_in(NotIn::Held("lost".into()), m);
        assert_eq!(held(&guest), Err(Text::key("launcher.club_held").arg("error", "lost")));
        assert_eq!(held(&vs), Err(Text::key("launcher.club_held_vs").arg("error", "lost")));
    }

    #[test]
    fn a_joining_tunnel_leaves_the_ports_this_pc_listens_on() {
        let want = vslink::arcade::Ports {
            control: 20002,
            desk: 20030,
            relay: 20040,
        };
        let free = |_| false;
        // separate PCs: nothing of the arcade's listens here, the usual ports
        assert_eq!(tunnel_ports(want, false, || vec![135, 445], free), want);
        // one PC that hosts too: its control holds 20002, its desk 20030, its relay 20040
        let moved = vslink::arcade::Ports {
            control: 0,
            desk: 0,
            relay: 0,
        };
        let busy = || vec![20002, 20003, 20030];
        assert_eq!(tunnel_ports(want, false, busy, |p| p == 20040), moved);
        // only the control: the desk and relay stay
        let only = vslink::arcade::Ports { control: 0, ..want };
        assert_eq!(tunnel_ports(want, false, || vec![20002], free), only);
        // a host's tunnel binds no ports: the usual ones, nothing read
        let unread = || -> Vec<u16> { panic!("a host reads no table") };
        assert_eq!(tunnel_ports(want, true, unread, |_| panic!("nor probes")), want);
    }

    /// Local PLAY with a cup chosen gives the control the arcade host's schedule. The file carries no seat count: the
    /// local control has seat 1 only and fills the other 7 teams with CPU, as a host's with one seat did (probe 1).
    #[test]
    fn local_play_with_a_cup_writes_the_hosts_schedule() {
        let two_pm = 14 * 3600;
        for st in [
            serde_json::json!({"cup": "in", "cup_minutes": 25}),
            serde_json::json!({"cup": "at", "cup_at": 1530}),
            serde_json::json!({"cup": "off"}),
            serde_json::json!({}),
            serde_json::json!({"cup": "in", "cup_minutes": 5}),
        ] {
            let host = cup_plan(&Mode::Server, &st, two_pm);
            assert_eq!(cup_plan(&Mode::Local, &st, two_pm), host, "{st}");
            assert_eq!(cup_plan(&Mode::LanServer, &st, two_pm), host, "{st}");
        }
        let st = serde_json::json!({"cup": "in", "cup_minutes": 25});
        let Ok(CupPlan::Slot { friendlies, .. }) = cup_plan(&Mode::Local, &st, two_pm) else {
            panic!("no slot")
        };
        assert_eq!(crate::conf::schedule_text(friendlies), crate::conf::schedule_text(3));
        assert_eq!(cup_plan(&Mode::Vs("x".into()), &st, two_pm), Ok(CupPlan::GameTimes));
    }

    #[test]
    fn the_session_line_names_the_role_arcade_seat_and_projector() {
        assert_eq!(
            session_line(&Mode::Remote("abc".into(), None), Some("abc"), 2, Some(false)),
            "session: role guest, mode remote, arcade abc, seat 2, projector off"
        );
        assert_eq!(
            session_line(&Mode::Server, Some("xyz code VBWZBPKS"), 1, None),
            "session: role host, mode server, arcade xyz code VBWZBPKS, seat 1, projector -"
        );
        assert_eq!(
            session_line(&Mode::Local, None, 1, Some(true)),
            "session: role solo, mode local, arcade -, seat 1, projector on"
        );
    }

    #[test]
    fn the_startup_line_names_the_stage_and_whole_milliseconds() {
        let ms = std::time::Duration::from_micros(1_234_567);
        assert_eq!(startup_line("guard", ms), "startup: guard 1234");
    }

    #[test]
    fn the_2017_18_arcade_is_on_unless_settings_say_false() {
        assert!(arcade_1718_on(&serde_json::json!({})), "missing: on");
        assert!(arcade_1718_on(&serde_json::Value::Null), "no settings file: on");
        assert!(arcade_1718_on(&serde_json::json!({"shop_1718": true})));
        assert!(!arcade_1718_on(&serde_json::json!({"shop_1718": false})), "opt-out");
    }

    #[test]
    fn a_seat_still_on_keeps_the_server_beside_it() {
        use super::super::{FAILED, OK, REFUSED};
        // refused, or no answer (a question nobody answered): the seat is on, so is the server
        assert!(!stop_server_too(Some(REFUSED), true));
        assert!(!stop_server_too(Some(FAILED), true));
        assert!(stop_server_too(Some(FAILED), false));
        assert!(stop_server_too(Some(OK), true), "stopped: its lock goes a moment later");
        assert!(stop_server_too(None, false));
        // no answer at all while it is on (started meanwhile, or its request file could not be written)
        assert!(!stop_server_too(None, true));
    }

    #[test]
    fn a_live_arcade_room_holds_a_plain_stop() {
        assert!(arcade_rule(false, true, 0).is_some_and(|w| w.en().contains("seat")));
        assert!(arcade_rule(false, false, 2).is_some_and(|w| w.en().contains("2 guests")));
        assert!(arcade_rule(false, false, 1).is_some_and(|w| w.en().starts_with("1 guest ")));
        assert_eq!(arcade_rule(false, false, 0), None);
        assert_eq!(arcade_rule(true, true, 3), None);
    }

    #[test]
    fn a_stop_refused_for_guests_asks_about_them() {
        use crate::Edition::{E1011, E1718};
        let said = format!("2 guests are connected.\nNot stopped.\n{GUESTS_LINE}2");
        let (shown, q) = stop_question(&said, E1718);
        assert_eq!(shown, ["2 guests are connected.", "Not stopped."]);
        // what host_arcade logs of it
        assert!(!shown.join("\n").contains(GUESTS_LINE));
        for lang in forza_ui::Lang::ALL {
            let q = q.get(lang);
            assert!(q.contains('2') && !q.contains("Launcher.exe"), "{lang:?}: {q}");
        }
        assert!(q.en().contains("2 guests") && q.en().ends_with("Stop anyway?"));
        let (_, one) = stop_question(&format!("x\n{GUESTS_LINE}1"), E1718);
        assert!(one.en().starts_with("1 guest connected"));
        // a match keeps its own question
        let (shown, q) = stop_question("A card session is open.\nNot stopped.", E1718);
        assert_eq!(
            (shown.len(), q.en()),
            (
                2,
                forza_ui::text(forza_ui::Lang::En, "launcher.msg_stop_anyway_1718", &[])
            )
        );
        let (_, q) = stop_question("Not stopped.", E1011);
        assert_eq!(
            q.en(),
            forza_ui::text(forza_ui::Lang::En, "launcher.msg_stop_anyway", &[])
        );
    }

    #[test]
    fn game_programs_are_dpi_aware() {
        assert_eq!(compat_layer(None), "HighDpiAware");
        assert_eq!(compat_layer(Some("")), "HighDpiAware");
        assert_eq!(compat_layer(Some("~ RUNASADMIN")), "~ RUNASADMIN HighDpiAware");
        assert_eq!(compat_layer(Some("highdpiaware")), "highdpiaware");
    }

    #[test]
    fn online_1718_is_refused_unless_the_arcade_is_on() {
        use crate::Edition::{E1011, E1718};
        let remote = Mode::Remote("192.168.1.20".into(), None);
        for arcade in [false, true] {
            assert_eq!(online_refused(E1718, &remote, arcade), !arcade);
            assert_eq!(online_refused(E1718, &Mode::Server, arcade), !arcade);
            assert_eq!(online_refused(E1718, &Mode::LanServer, arcade), !arcade);
            assert!(!online_refused(E1718, &Mode::Local, arcade));
            assert!(!online_refused(E1718, &Mode::Vs("192.168.1.20".into()), arcade));
            assert!(!online_refused(E1011, &remote, arcade));
            assert!(!online_refused(E1011, &Mode::Server, arcade));
        }
    }

    #[test]
    fn the_delay_knob_takes_0_to_2000_ms() {
        use std::time::Duration;
        assert_eq!(delay_knob(None), Duration::ZERO);
        assert_eq!(delay_knob(Some("150")), Duration::from_millis(150));
        assert_eq!(delay_knob(Some(" 50 ")), Duration::from_millis(50));
        for bad in ["", "-5", "abc", "2001", "1.5"] {
            assert_eq!(delay_knob(Some(bad)), Duration::ZERO, "{bad}");
        }
    }

    #[test]
    fn aime_ids_are_hashed_on_another_pcs_game_server() {
        let remote = Mode::Remote("192.168.1.20".into(), None);
        assert!(!aime_hashed(&Mode::Local, false));
        assert!(aime_hashed(&Mode::Vs("192.168.1.20".into()), false));
        assert!(
            aime_hashed(&remote, false),
            "a guest: its own AiMeDB's IDs mean nothing on the host's store"
        );
        assert!(
            !aime_hashed(&Mode::Remote("127.0.0.1".into(), None), true),
            "the host's own seat keeps its store's IDs, so its old club still loads"
        );
    }

    /// The host seat is told by the address joined, not by a server running here: a PC with its own server that joins
    /// another arcade is a guest there.
    #[test]
    fn this_pc_is_loopback_or_an_own_address() {
        assert!(is_this_pc("127.0.0.1") && is_this_pc("127.0.0.2"));
        // TEST-NET-1 and a broadcast: never an address of this PC
        assert!(!is_this_pc("192.0.2.1") && !is_this_pc("255.255.255.255"));
        assert!(!is_this_pc("not an address") && !is_this_pc(""));
        // no real bind of a network address here: it can raise a Windows Firewall prompt
        assert!(
            !is_own("0.0.0.0", |_| true) && !is_own("::", |_| true),
            "bindable, but no address to join"
        );
        assert!(is_own("192.168.1.5", |_| true) && !is_own("192.168.1.5", |_| false));
        let guest = Mode::Remote("192.0.2.1".into(), None);
        assert!(aime_hashed(&guest, is_this_pc("192.0.2.1")));
        // a guest through the tunnel joins 127.0.0.1, and is still a guest
        assert!(own_store("127.0.0.1", false) && !own_store("127.0.0.1", true));
        assert!(aime_hashed(
            &Mode::Remote("127.0.0.1".into(), None),
            own_store("127.0.0.1", true)
        ));
    }

    #[test]
    fn vs_target_room_then_club_then_panel() {
        let t = |panel: &str, club: &str| vs_target(panel, club);
        let room = t(
            "play_on=online\nserver=203.0.113.7\nticket=ab12cd34\n",
            "club.example.org:2000",
        )
        .unwrap();
        assert_eq!(
            room,
            VsTarget {
                host: "203.0.113.7".into(),
                port: 20060,
                room: Some(("203.0.113.7".into(), "ab12cd34".into())),
            },
            "a held room plays on its own server, whatever the club server says"
        );
        let club = t("play_on=online\nserver=203.0.113.7\n", " club.example.org:2000 ").unwrap();
        assert_eq!(
            (club.host.as_str(), club.port, club.room),
            ("club.example.org", 2000, None)
        );
        let plain = t("play_on=online\nserver=203.0.113.7\nticket=\n", "").unwrap();
        assert_eq!(
            (plain.host.as_str(), plain.port, plain.room),
            ("203.0.113.7", 20060, None)
        );
        // the lobby's entry for a desk on its own port (a 2017-18 desk beside a 2010-11 one): the host, the game server on 20060
        let public = t("play_on=online\nserver=203.0.113.10:20032\nticket=ab12\n", "").unwrap();
        assert_eq!((public.host.as_str(), public.port), ("203.0.113.10", 20060));
        assert_eq!(public.room.map(|r| r.1).as_deref(), Some("ab12"));
        assert!(t("play_on=online\n", "").is_err());
        assert!(t("play_on=online\nserver=not an address\n", "").is_err());
        assert!(t("play_on=online\nserver=203.0.113.7\n", "bad host:0").is_err());
    }

    fn w(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    fn logs(pairs: &[(&str, &str)]) -> impl Fn(&str) -> String {
        let map: Vec<(String, String)> = pairs.iter().map(|(a, b)| ((*a).into(), (*b).into())).collect();
        move |n: &str| {
            map.iter()
                .find(|(k, _)| k == n)
                .map_or_else(String::new, |(_, v)| v.clone())
        }
    }

    const CLOSED: &str = "  t+ 42.0s its window was closed - ending client_Release.exe\n";

    #[test]
    fn words() {
        assert_eq!(parse(&[]), Words::Plain { debug: false });
        assert_eq!(parse(&w("DEBUG")), Words::Plain { debug: true });
        assert_eq!(
            parse(&w("local")),
            Words::Start {
                mode: Mode::Local,
                debug: false
            }
        );
        assert_eq!(
            parse(&w("server debug")),
            Words::Start {
                mode: Mode::Server,
                debug: true
            }
        );
        assert_eq!(
            parse(&w("server LAN")),
            Words::Start {
                mode: Mode::LanServer,
                debug: false
            }
        );
        assert!(matches!(parse(&w("server lan lan")), Words::Wrong(_)));
        assert!(Mode::LanServer.is_server() && !Mode::Remote("1.2.3.4".into(), None).is_server());
        assert!(aime_hashed(&Mode::LanServer, false));
        assert_eq!(
            parse(&w("remote 1.2.3.4 seat 3")),
            Words::Start {
                mode: Mode::Remote("1.2.3.4".into(), Some(3)),
                debug: false
            }
        );
        assert_eq!(
            parse(&w("remote")),
            Words::RemoteRemembered {
                seat: None,
                debug: false
            }
        );
        assert_eq!(
            parse(&w("remote seat 2")),
            Words::RemoteRemembered {
                seat: Some(2),
                debug: false
            }
        );
        assert!(matches!(parse(&w("remote 1.2.3.4 seat 9")), Words::Wrong(m) if m.starts_with("Seats are 1 to 8")));
        // a lobby entry as written: a name, ":port" the seat desk's (run::Run resolves it at step 2)
        assert_eq!(
            parse(&w("remote lobby.example:20032 seat 2")),
            Words::Start {
                mode: Mode::Remote("lobby.example:20032".into(), Some(2)),
                debug: false
            }
        );
        assert!(matches!(parse(&w("remote a_b")), Words::Wrong(m) if m.contains("not a server address")));
        assert!(matches!(parse(&w("remote host:0")), Words::Wrong(_)));
        assert!(matches!(parse(&w("remote 1.2.3.4 5.6.7.8")), Words::Wrong(_)));
        assert!(
            matches!(parse(&w("ended")), Words::Wrong(_)),
            "the watcher's word is gone"
        );
        assert_eq!(
            parse(&w("stop")),
            Words::Stop {
                force: false,
                check: false
            }
        );
        assert_eq!(
            parse(&w("stop force")),
            Words::Stop {
                force: true,
                check: false
            }
        );
        assert_eq!(
            parse(&w("stop check")),
            Words::Stop {
                force: false,
                check: true
            }
        );
        assert_eq!(parse(&w("status")), Words::Status);
        assert_eq!(parse(&w("show")), Words::Show);
        assert_eq!(parse(&w("restart")), Words::Restart);
        assert_eq!(parse(&w("Pictures")), Words::Pictures);
        assert!(matches!(parse(&w("pictures now")), Words::Wrong(_)));
    }

    #[test]
    fn the_card_rule() {
        assert_eq!(
            card_rule(false, false, Some(true), Session::Open),
            None,
            "seat 1 not up: nothing to protect"
        );
        assert_eq!(card_rule(true, true, Some(true), Session::Open), None, "forced");
        assert_eq!(
            card_rule(true, false, Some(false), Session::Closed),
            None,
            "card out, no session"
        );
        assert_eq!(
            card_rule(true, false, Some(false), Session::Cut),
            None,
            "an old cut is no open session"
        );
        let r = card_rule(true, false, Some(true), Session::Closed).unwrap().en();
        assert!(r.starts_with("Your club card is IN the reader"), "{r}");
        let r = card_rule(true, false, None, Session::Closed).unwrap().en();
        assert!(r.starts_with("Cannot tell"), "{r}");
        let r = card_rule(true, false, Some(false), Session::Open).unwrap().en();
        assert!(
            r.starts_with("A card session is open"),
            "the session counts with the card out: {r}"
        );
    }

    #[test]
    fn at_home_a_crashed_seat_leaves_no_window_but_a_crashed_projector_does() {
        assert!(
            !windows_left(true, true, true),
            "home: seat gone, only the projector left"
        );
        assert!(windows_left(true, true, false), "home: projector gone, seat plays on");
        assert!(
            windows_left(true, false, true),
            "arcade: the projector stays for other seats"
        );
        assert!(!windows_left(false, true, false), "nothing left");
    }

    /// #468: seat 1 crashed while the projector runs, chained as supervise.rs `ended` does.
    #[test]
    fn a_seat_crash_stops_a_home_run_and_keeps_an_online_projector() {
        let seat = "run_seat1.txt";
        let pairs = [(seat, "  FATAL 0xC0000005\n")];
        let crashed = logs(&pairs);
        let stops = |home| after_end(&[seat], windows_left(true, home, true), &crashed).is_none();
        assert!(stops(true), "home (local, VS): the run stops");
        assert!(!stops(false), "online: the projector stays for the other PCs' seats");
        // the card rule does not hold the home stop: seat 1 is down, even with the card in and a session open
        assert_eq!(card_rule(false, false, Some(true), Session::Open), None);
        // while seat 1 runs, a card session holds a stop; a server with guests on it is held too
        assert!(card_rule(true, false, Some(false), Session::Open).is_some());
        assert!(arcade_rule(false, false, 1).is_some());
    }

    /// test_ended.py
    #[test]
    fn a_closed_window_stops_the_rest_a_crash_does_not() {
        let seat = "run_seat1.txt";
        let proj = "run_projector.txt";
        assert_eq!(
            after_end(&[seat], true, logs(&[(seat, CLOSED)])),
            None,
            "seat closed: the rest stops"
        );
        assert_eq!(
            after_end(&[seat], true, logs(&[(seat, "  FATAL 0xC0000005\n")])),
            Some(vec![seat.to_owned()]),
            "seat crashed while the projector runs: nothing stops"
        );
        assert_eq!(
            after_end(&[proj], true, logs(&[])),
            Some(vec![proj.to_owned()]),
            "projector crashed: seat 1 plays on"
        );
        assert_eq!(
            after_end(&[proj], true, logs(&[(proj, CLOSED)])),
            Some(vec![proj.to_owned()]),
            "projector closed: seat 1 plays on"
        );
        assert_eq!(
            went_by_itself(&[proj.to_owned()], logs(&[(proj, CLOSED)])).en(),
            "A game window ended (see data\\logs\\run_projector.txt). The rest keeps running."
        );
        assert_eq!(
            after_end(&[seat, proj], false, logs(&[])),
            None,
            "no game window left: the rest stops"
        );
        assert_eq!(
            after_end(&[], true, logs(&[])),
            Some(vec![]),
            "nothing ended: nothing stops"
        );
    }

    #[test]
    fn exit_code_0_is_an_end_not_a_crash() {
        let proj = "run_projector.txt";
        let clean = "  t+ 9.0s process exited, exit code 0x00000000\n";
        let bad = "  t+ 9.0s process exited, exit code 0xC0000005\n";
        let gone = [proj.to_owned()];
        assert!(
            went_by_itself(&gone, logs(&[(proj, clean)]))
                .en()
                .starts_with("A game window ended")
        );
        assert!(
            went_by_itself(&gone, logs(&[(proj, bad)]))
                .en()
                .starts_with("A game window crashed")
        );
        assert!(went_wrong(&[proj], logs(&[(proj, clean)])).is_empty());
        assert!(!went_wrong(&[proj], logs(&[(proj, bad)])).is_empty());
    }

    /// test_ended.py: the automatic report's reasons
    #[test]
    fn what_went_wrong() {
        let seat = ["run_seat1.txt"];
        assert!(
            went_wrong(&seat, logs(&[("run_seat1.txt", CLOSED)])).is_empty(),
            "closed by the player"
        );
        let why = went_wrong(&seat, logs(&[("run_seat1.txt", "  t+ 9.0s process exited\n")]));
        assert!(
            why[0].starts_with("run_seat1.txt: the game window went by itself"),
            "{why:?}"
        );
        let crash = format!("{CLOSED}  SECOND-chance / FATAL exception 0xC0000005\n");
        let why = went_wrong(&seat, logs(&[("run_seat1.txt", &crash)]));
        assert_eq!(why, ["run_seat1.txt: a crash recorded (SECOND-chance / FATAL)"]);
        let lost = "2026-10-11 20:01:02 UP 1.2.3.4\n2026-10-11 20:09:40 LOST (it was up 518 s)\n";
        let why = went_wrong(&seat, logs(&[("run_seat1.txt", CLOSED), ("server_link.txt", lost)]));
        assert_eq!(why, ["server_link.txt: 2026-10-11 20:09:40 LOST (it was up 518 s)"]);
        let ended = "2026-10-13 00:01:00 UP 1.2.3.4\n2026-10-13 00:02:03 ENDED (it was up 63 s)\n";
        let why = went_wrong(&seat, logs(&[("run_seat1.txt", CLOSED), ("server_link.txt", ended)]));
        assert!(why.is_empty(), "a drop after the player's close is no fault: {why:?}");
        let why = went_wrong(
            &seat,
            logs(&[
                ("run_seat1.txt", CLOSED),
                ("run_server.txt", "  STOP: invalid parameter\n"),
            ]),
        );
        assert_eq!(why, ["run_server.txt: a crash recorded (STOP: invalid parameter)"]);
    }

    /// The host closes the arcade while the guest plays (the guest's 2026-11-01 logs): the server link's LOST is no
    /// problem then, the end is a notice, and the club is called safe only when it came home at the end.
    #[test]
    fn the_host_closing_is_a_notice_not_a_problem() {
        let seat = ["run_seat1.txt"];
        let lost = "2026-11-01 00:01:58 UP 127.0.0.1\n2026-11-01 00:27:13 LOST (it was up 1514 s)\n";
        let why = went_wrong(&seat, logs(&[("run_seat1.txt", CLOSED), ("server_link.txt", lost)]));
        assert_eq!(why.len(), 1);
        assert!(without_link_lost(why).is_empty());
        let crash = format!("{CLOSED}  SECOND-chance / FATAL exception 0xC0000005\n");
        let why = went_wrong(&seat, logs(&[("run_seat1.txt", &crash), ("server_link.txt", lost)]));
        assert_eq!(without_link_lost(why).len(), 1, "a crash stays a problem");

        assert_eq!(
            host_closed_notice(Some(true)).en(),
            "The host closed the arcade. Your club is safe (brought home at the end)."
        );
        assert!(
            host_closed_notice(Some(false))
                .en()
                .contains("may be from before your last match")
        );
        assert_eq!(host_closed_notice(None).en(), "The host closed the arcade.");
    }

    /// The words must stay the launcher's and the panel's own (test_ended.py read debugger.py and wccfpanel.c; now the Rust panel's link_watch).
    #[test]
    fn the_words_match_their_writers() {
        let dbg = include_str!("../debug/mod.rs");
        assert!(
            dbg.contains(WINDOW_CLOSED),
            "debug::run no longer prints {WINDOW_CLOSED:?}"
        );
        assert!(
            dbg.contains("process exited, {how}") && dbg.contains("exit code 0x{:08X}"),
            "debug::run no longer prints {CLEAN_EXIT:?}"
        );
        for s in CRASH_SIGNS {
            assert!(dbg.contains(s), "debug::run no longer prints {s:?}");
        }
        let panel = include_str!("../../../panel/src/lib.rs");
        assert!(
            panel.contains("\"LOST\"") && panel.contains(" (it was up "),
            "forza-panel link_watch's LOST line"
        );
        assert!(
            panel.contains("\"ENDED\"") && panel.contains("CLOSING.load"),
            "forza-panel link_watch's ENDED after a close"
        );
        assert!(
            panel.contains(&format!("\"{}", super::super::PANEL_UP)),
            "the panel no longer logs the line the run waits for ({:?})",
            super::super::PANEL_UP
        );
        assert!(
            panel.contains("running.json"),
            "the panel reads the run's start from running.json's time"
        );
    }

    /// test_take_seat.py's messages (the decision itself is SeatError::no_desk_seat, tested in forza).
    #[test]
    fn seat_refusals_name_the_trouble() {
        let e = |fault, detail: &str| SeatError {
            fault,
            detail: detail.into(),
        };
        assert!(
            seat_refusal(&e(Fault::Full, "FULL"), None, "20.0.0.1")
                .en()
                .contains("full")
        );
        let m = seat_refusal(&e(Fault::NoAnswer, "slow"), None, "20.0.0.1").en();
        assert!(m.contains("did not answer") && m.contains("local"), "{m}");
        assert!(
            seat_refusal(&e(Fault::Taken, "TAKEN 2"), Some(2), "20.0.0.1")
                .en()
                .starts_with("seat 2 is taken")
        );
        assert_eq!(e(Fault::NoBroker, "refused").no_desk_seat(None), Some((1, true)));
        // 2017-18: an unreachable desk stops the start; only 2010-11 plays seat 1 without one
        use crate::Edition::{E1011, E1718};
        let gone = e(Fault::NoBroker, "refused");
        assert_eq!(desk_fallback(E1011, &gone, None), Some((1, true)));
        assert_eq!(desk_fallback(E1718, &gone, None), None);
        assert_eq!(desk_fallback(E1718, &gone, Some(2)), None);
        assert!(seat_refusal(&gone, None, "10.0.0.5").en().contains("shop_lan"));
        assert_eq!(e(Fault::Full, "").no_desk_seat(None), None);
        // the engine mismatch: both tokens are named, the arcade's and this PC's
        let m = seat_refusal(&e(Fault::Refused, "ERR dmath 0123 0123-off"), None, "127.0.0.1").en();
        assert!(
            m.contains("its match engine (0123)") && m.contains("this PC's (0123-off)"),
            "{m}"
        );
    }

    #[test]
    fn only_the_crash_screen_forces_a_restart() {
        assert!(restart_forced(
            "RESTART NOW - asked by the CRASH panel in seat 1 (pid 7)\nforce=crashed\n"
        ));
        assert!(!restart_forced("RESTART NOW - asked by the panel in seat 1 (pid 7)\n"));
        assert!(!restart_forced("force=crashedx"));
    }

    #[test]
    fn restart_keeps_the_projector_only_when_nothing_changes() {
        const NO_VS: (&str, Option<&VsTarget>) = ("", None);
        let remote = Mode::Remote("1.2.3.4".into(), None);
        assert!(cabinet_restart_fits(&Mode::Local, true, "play_on=this_pc\n", "", NO_VS));
        assert!(cabinet_restart_fits(&Mode::Local, true, "", "en", NO_VS));
        assert!(
            !cabinet_restart_fits(&Mode::Local, false, "", "", NO_VS),
            "no cabinet running"
        );
        assert!(!cabinet_restart_fits(
            &Mode::Local,
            true,
            "play_on=online\nserver=1.2.3.4\n",
            "",
            NO_VS
        ));
        assert!(cabinet_restart_fits(
            &remote,
            true,
            "play_on=online\nserver=1.2.3.4\n",
            "",
            NO_VS
        ));
        assert!(!cabinet_restart_fits(
            &remote,
            true,
            "play_on=online\nserver=5.6.7.8\n",
            "",
            NO_VS
        ));
        assert!(
            !cabinet_restart_fits(&Mode::Local, true, "english=on\n", "", NO_VS),
            "a text switch needs a full restart"
        );
        assert!(
            cabinet_restart_fits(&Mode::Local, true, "english=on\n", "en", NO_VS),
            "already English: no switch"
        );
        assert!(!cabinet_restart_fits(&Mode::Server, true, "", "", NO_VS));
        // 2017-18 online: the game server the run started on, and no new room's ticket
        let vs = Mode::Vs("1.2.3.4".into());
        let on = "play_on=online\nserver=1.2.3.4\n";
        let club = vs_target(on, "club.example:20061").unwrap();
        assert!(cabinet_restart_fits(
            &vs,
            true,
            on,
            "",
            ("club.example:20061", Some(&club))
        ));
        assert!(
            !cabinet_restart_fits(&vs, true, on, "", ("", Some(&club))),
            "club server taken off"
        );
        assert!(!cabinet_restart_fits(&vs, true, on, "", ("other.example", Some(&club))));
        let room = vs_target("play_on=online\nserver=1.2.3.4\nticket=ab12\n", "").unwrap();
        assert!(
            cabinet_restart_fits(&vs, true, on, "", ("", Some(&room))),
            "the room's ticket was spent"
        );
        let next = "play_on=online\nserver=1.2.3.4\nticket=cd34\n";
        assert!(
            !cabinet_restart_fits(&vs, true, next, "", ("", Some(&room))),
            "another room"
        );
        assert!(!cabinet_restart_fits(&vs, true, on, "", ("", None)));
        assert_eq!(english_change("english=IT\n", "en"), Some("it"));
        assert_eq!(english_change("english=off\n", ""), None);
        assert_eq!(english_change("english=maybe\n", ""), None);
    }
}
