//! The WCCF 2005-06 satellite tunnel: a remote satellite (Flycast) reaches one host's original server tree through
//! one iroh connection, so the host needs no inbound port (a hole punch, else the relay).
//!
//! - Join side (guest PC): listens on 127.0.0.1 TCP at the server tree's game ports ([`FORWARD_PORTS`]); each local
//!   connection becomes a QUIC bi-stream whose first 2 bytes are the port (u16 LE). Host-opened bi-streams whose
//!   first 2 bytes are [`REVERSE_PORT`] reach the guest's own 127.0.0.1:10703 (Flycast's NetDIMM port).
//! - Host side: a guest with seat N (1-8) maps to loopback 127.0.0.(10+N). Each guest stream connects to the server
//!   tree on [`NaomiConfig::server`]:<port> from a socket bound to the guest's address, so wccfd and control see a
//!   distinct peer IP. All eight listeners on 127.0.0.11-18:10703 bind at host start; a connection on an empty seat
//!   is closed at once and logged, while a guest's connections become host-to-guest bi-streams headed
//!   [`REVERSE_PORT`]. Any header port outside the list is refused and logged.
//! - The seat goes in a short handshake on the guest's first bi-stream: one byte, 1-8. A second guest on a seat already
//!   in use is refused and logged.
//! - Streams are lz4 frames (`crate::pack`), negotiated by the tunnel's own ALPN [`ALPN`]. The test-only delay
//!   ([`NaomiConfig::delay`], the CLI's `VSLINK_DELAY_MS` / 2) holds each chunk this much longer; reading goes on
//!   meanwhile, so it adds delay without cutting the rate.

pub use crate::arcade::{id_text, own_id, parse_id};
use crate::core::EndpointId;
use crate::net::{
    FALLBACK_AFTER, dial_relays, fallback_for, home_or_fall_back, id_short, load_key,
    public_relays, relay_addr, relay_from, relay_names, watch_path,
};
use crate::pack::{Packer, Unpacker, size};
use forza::service::{Handle, Log};
use iroh::endpoint::{
    Connection, ConnectionError, IdleTimeout, QuicTransportConfig, RecvStream, SendStream, presets,
};
use iroh::tls::CaTlsConfig;
use iroh::{Endpoint, EndpointAddr, PublicKey, RelayMap, RelayMode};
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, interval, sleep, sleep_until, timeout};

/// Both tunnel ends must speak this ALPN: the stream bytes are lz4 frames from the first byte after the port header.
pub const ALPN: &[u8] = b"forza-wccf/wccf0506/1";
/// The ports a guest's game dials on its own loopback (control, match instances and pumpken).
pub const FORWARD_PORTS: [u16; 13] = [
    59000, 59001, 59002, 59003, 59004, 59005, 59006, 59007, 59008, 59101, 59102, 59104, 59300,
];
/// The NetDIMM port the server tree dials back on each satellite.
pub const REVERSE_PORT: u16 = 10703;
/// Guests a host serves at once: seats 1-8, the first eight loopback addresses 127.0.0.11-18.
pub const MAX_GUESTS: usize = 8;
/// Host: guests checked against the room at once; more at the door are refused without a check.
const MAX_ADMITTING: usize = MAX_GUESTS * 2;
/// The header a guest sends for a forward stream; `u16` little-endian.
pub const HEADER_LEN: usize = 2;
/// Host: the close code for a seat already in use; the guest reads the reason `seat in use`.
const CLOSE_SEAT_IN_USE: u8 = 1;
/// Host: the close code for a missing or malformed seat handshake.
const CLOSE_BAD_HANDSHAKE: u8 = 2;
/// Host: the close code when its listener on the guest's address:10703 cannot bind.
const CLOSE_NO_LISTENER: u8 = 3;
/// Host: the close code for a guest its room does not name; the guest reads the reason `not_in_room`.
pub const CLOSE_NOT_IN_ROOM: u8 = 4;
/// Host: the close code when its room's guest list did not come back; the guest reads `lobby_unreachable`.
pub const CLOSE_NO_ANSWER: u8 = 5;
/// Host's answer on the handshake stream once the seat is admitted.
const HANDSHAKE_ACK: u8 = 1;
/// Streams a guest may hold open in one direction at once (the game uses a handful; reconnects add).
const MAX_STREAMS: usize = 64;
const KEEP_ALIVE: Duration = Duration::from_secs(5);
/// Above the game's 30 s silence error (2001).
const IDLE: Duration = Duration::from_secs(60);
/// Join: how long a broken link is dialled again before the host counts as lost. The host may hold the old connection,
/// and so refuse the seat, for up to [`IDLE`] after this side gave it up; one more dial ([`LINK_WAIT`]) fits after that.
const LOST_AFTER: Duration = Duration::from_secs(80);
/// How long a local connection waits for the link to the host, and a stream's port header.
const LINK_WAIT: Duration = Duration::from_secs(20);
/// Chunks (16 KiB at most each) one direction holds under the test delay before its reader waits: 17 s of the match's
/// 60 a second.
const DELAY_QUEUE: usize = 1024;

/// Whether `port` is one of the game ports the guest forwards to the host.
pub fn is_forward_port(port: u16) -> bool {
    FORWARD_PORTS.contains(&port)
}

/// The guest's loopback address on the host: seat 1 is 127.0.0.11, seat 8 is 127.0.0.18.
pub fn guest_ip(seat: u8) -> Ipv4Addr {
    Ipv4Addr::new(127, 0, 0, 10 + seat)
}

/// A host-side seat event: a guest admitted on `seat`, or that guest's connection ending.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeatEvent {
    Joined { seat: u8 },
    Left { seat: u8 },
}

/// Host callback for [`SeatEvent`]; the CLI with `--game` prints these as JSON lines.
pub type SeatHook = Arc<dyn Fn(SeatEvent) + Send + Sync>;

/// Host: whether a guest's EndpointId may come in (a room's guest list, `vslink::room::HostRoom::admit`). It may
/// block (it runs off the network threads); None lets in anyone who knows the host's id.
pub type Admit = Arc<dyn Fn(&EndpointId) -> Verdict + Send + Sync>;

/// What an [`Admit`] rule says of a guest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    In,
    /// Definitely not in the room (or the room is gone): closed with [`CLOSE_NOT_IN_ROOM`].
    NotInRoom,
    /// No answer from the desk to go by: closed with [`CLOSE_NO_ANSWER`].
    NoAnswer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// The server tree's PC: guests dial this endpoint.
    Host,
    /// A satellite elsewhere: dials the host's EndpointId and asks for `seat` (1-8).
    Join { host: EndpointId, seat: u8 },
}

/// What [`spawn`] needs.
pub struct NaomiConfig {
    pub role: Role,
    /// The relays the endpoint homes on; the host is dialled through these and their fallback (`net::dial_relays`).
    pub relay: RelayMap,
    /// Trust for the relay's TLS certificate; None = the embedded web PKI roots.
    pub ca: Option<CaTlsConfig>,
    /// No direct paths: everything through the relay (tests).
    pub relay_only: bool,
    /// The endpoint's secret key, made on first use (the host's id stays the same across runs).
    pub key: PathBuf,
    pub log: Log,
    /// Test only: held this long more in each direction on this side (`VSLINK_DELAY_MS` / 2); zero in play.
    pub delay: Duration,
    /// Host: the loopback address of this PC's server tree that guest streams dial (127.0.0.1 in play; a one-PC test
    /// uses another loopback address so the join side's listeners and the echo server do not share a port).
    pub server: Ipv4Addr,
    /// Join: the loopback address the local forward listeners bind (127.0.0.1 in play; a second guest in a one-PC test
    /// binds another loopback address).
    pub local: Ipv4Addr,
    /// Host: called when a guest takes a seat and when it leaves; None when nobody listens (plain CLI, tests).
    pub on_seat: Option<SeatHook>,
    /// Host: who may come in ([`Admit`]); None lets in anyone who knows the host's id.
    pub admit: Option<Admit>,
    /// Silence after which a connection counts as broken ([`IDLE`] in play; tests shorten it).
    pub idle: Duration,
    /// Join: how long a broken link may stay down before [`NaomiLink::host_lost`] ([`LOST_AFTER`] in play; tests
    /// shorten it).
    pub lost_after: Duration,
}

impl NaomiConfig {
    /// What the CLI runs: `net::public_relays` (n0's as the fallback), direct paths allowed, no delay.
    pub fn public(role: Role, key: PathBuf, log: Log) -> Self {
        NaomiConfig {
            role,
            relay: public_relays(),
            ca: None,
            relay_only: false,
            key,
            log,
            delay: Duration::ZERO,
            server: Ipv4Addr::LOCALHOST,
            local: Ipv4Addr::LOCALHOST,
            on_seat: None,
            admit: None,
            idle: IDLE,
            lost_after: LOST_AFTER,
        }
    }

    /// Uses only `url` instead of `net::public_relays`, with no fallback; `ca_pem` (a PEM file) is then its only
    /// trusted root.
    pub fn set_relay(&mut self, url: &str, ca_pem: Option<&Path>) -> Result<(), String> {
        let (relay, ca) = relay_from(url, ca_pem)?;
        self.relay = relay;
        if ca.is_some() {
            self.ca = ca;
        }
        Ok(())
    }
}

/// A running tunnel. Dropping `handle` stops it within about 3 s (the endpoint's close, then the runtime's).
pub struct NaomiLink {
    pub handle: Handle,
    /// This endpoint's id (the host's is what guests dial).
    pub id: EndpointId,
    lost: Arc<AtomicBool>,
}

impl NaomiLink {
    /// Join: the host is gone for good: it stopped, or a broken link stayed down for [`NaomiConfig::lost_after`]. The
    /// tunnel goes on dialling; the caller decides whether to drop it.
    pub fn host_lost(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }
}

struct Sh {
    log: Log,
    ep: Endpoint,
    relay: RelayMap,
    delay: Duration,
    /// Host: the admitted guest on each seat (None = no guest; its 10703 connections are closed at once).
    seats: Mutex<[Option<Connection>; MAX_GUESTS]>,
    /// Host: whether each seat's 10703 listener bound at startup (a failed seat stays unusable).
    usable: [bool; MAX_GUESTS],
    server: Ipv4Addr,
    on_seat: Option<SeatHook>,
    admit: Option<Admit>,
    /// Guests checked against the room at once; more at the door are refused without a check.
    admitting: AtomicUsize,
}

/// Frees a host seat when the guest's handler ends.
struct SeatGuard {
    sh: Arc<Sh>,
    idx: usize,
}

impl Drop for SeatGuard {
    fn drop(&mut self) {
        self.sh.seats.lock().unwrap_or_else(PoisonError::into_inner)[self.idx] = None;
    }
}

fn close_text(why: &ConnectionError) -> String {
    match why {
        ConnectionError::ApplicationClosed(c) if !c.reason.is_empty() => {
            String::from_utf8_lossy(c.reason.as_ref()).into_owned()
        }
        other => other.to_string(),
    }
}

/// Reads a stream's 2-byte port header (u16 LE), within [`LINK_WAIT`].
async fn read_port(qr: &mut RecvStream) -> Result<u16, String> {
    let mut h = [0u8; HEADER_LEN];
    match timeout(LINK_WAIT, qr.read_exact(&mut h)).await {
        Ok(Ok(_)) => Ok(u16::from_le_bytes(h)),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err(format!(
            "no {HEADER_LEN}-byte port header in {} s",
            LINK_WAIT.as_secs()
        )),
    }
}

/// A chunk and when it arrived.
type Chunk = (Instant, Vec<u8>);

/// The queue between a direction's reader and [`deliver`]; with no delay, one chunk, so the reader keeps the writer's
/// pace.
fn delay_queue(delay: Duration) -> (mpsc::Sender<Chunk>, mpsc::Receiver<Chunk>) {
    mpsc::channel(if delay.is_zero() { 1 } else { DELAY_QUEUE })
}

/// Runs `read`, which queues chunks, and writes each to `w` at its arrival time plus `delay`, in order. After the
/// reader ends the queued chunks still go out; a failed write drops the reader. Then shuts `w` down and returns the
/// bytes written.
async fn deliver<W: AsyncWrite + Unpin>(
    read: impl Future<Output = ()>,
    mut rx: mpsc::Receiver<Chunk>,
    w: &mut W,
    delay: Duration,
) -> u64 {
    let mut written = 0;
    {
        let write = async {
            while let Some((at, chunk)) = rx.recv().await {
                if !delay.is_zero() {
                    sleep_until(at + delay).await;
                }
                if w.write_all(&chunk).await.is_err() {
                    break;
                }
                written += chunk.len() as u64;
            }
        };
        tokio::pin!(read, write);
        tokio::select! {
            () = &mut write => {}
            () = &mut read => write.await,
        }
    }
    let _ = w.shutdown().await;
    written
}

async fn tcp_to_stream(mut tcp: OwnedReadHalf, mut qw: SendStream, delay: Duration) -> (u64, u64) {
    let (tx, rx) = delay_queue(delay);
    let mut raw = 0u64;
    let read = async {
        let tx = tx; // dropped when reading ends, which ends the writer once the queue is empty
        let mut packer = Packer::default();
        let mut buf = vec![0u8; crate::pack::MAX_RAW];
        loop {
            let n = match tcp.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            raw += n as u64;
            let frame = packer.pack(&buf[..n]);
            if tx.send((Instant::now(), frame)).await.is_err() {
                break;
            }
        }
    };
    let wire = deliver(read, rx, &mut qw, delay).await;
    (raw, wire)
}

async fn stream_to_tcp(
    mut qr: RecvStream,
    mut tcp: OwnedWriteHalf,
    delay: Duration,
    what: &str,
    log: &Log,
) -> (u64, u64) {
    let (tx, rx) = delay_queue(delay);
    let mut unpacker = Unpacker::default();
    let read = async {
        let tx = tx;
        loop {
            match unpacker.next(&mut qr).await {
                Ok(Some(chunk)) => {
                    if tx.send((Instant::now(), chunk)).await.is_err() {
                        break;
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    log(&format!(
                        "{what}: a bad frame from the other side ({e}), closed"
                    ));
                    break;
                }
            }
        }
    };
    let raw = deliver(read, rx, &mut tcp, delay).await;
    (unpacker.wire, raw)
}

/// Both directions between a local TCP connection and a lz4-framed QUIC stream; logs the totals when both end.
async fn splice(
    tcp: TcpStream,
    qr: RecvStream,
    qw: SendStream,
    delay: Duration,
    what: String,
    log: Log,
) {
    let (tr, tw) = tcp.into_split();
    let (out, inn) = tokio::join!(
        tcp_to_stream(tr, qw, delay),
        stream_to_tcp(qr, tw, delay, &what, &log)
    );
    log(&format!(
        "{what} closed ({} bytes out, {} in)",
        out.0, inn.1
    ));
    log(&format!(
        "{what} lz4: out {} -> {}, in {} -> {}",
        size(out.0),
        size(out.1),
        size(inn.1),
        size(inn.0)
    ));
}

// ---- host ----

impl Sh {
    fn take_seat(self: &Arc<Self>, seat: u8, conn: &Connection) -> Option<SeatGuard> {
        let idx = usize::from(seat - 1);
        let mut seats = self.seats.lock().unwrap_or_else(PoisonError::into_inner);
        if seats[idx].is_some() {
            return None;
        }
        seats[idx] = Some(conn.clone());
        Some(SeatGuard {
            sh: self.clone(),
            idx,
        })
    }

    async fn host(self: Arc<Self>) {
        while let Some(inc) = self.ep.accept().await {
            let me = self.clone();
            tokio::spawn(async move {
                match inc.await {
                    Ok(c) => me.serve_guest(c).await,
                    Err(e) => (me.log)(&format!("incoming guest: {e}")),
                }
            });
        }
    }

    async fn serve_guest(self: Arc<Self>, conn: Connection) {
        let who = id_text(conn.remote_id().as_bytes());
        // the room first, so a stranger never holds a seat or a listener while it is checked
        if let Some(admit) = self.admit.clone() {
            if self.admitting.fetch_add(1, Ordering::Relaxed) >= MAX_ADMITTING {
                self.admitting.fetch_sub(1, Ordering::Relaxed);
                (self.log)(&format!(
                    "guest {who}: {MAX_ADMITTING} at the door already, refused"
                ));
                conn.close(CLOSE_NO_ANSWER.into(), b"lobby_unreachable");
                return;
            }
            let id = *conn.remote_id().as_bytes();
            let verdict = match tokio::task::spawn_blocking(move || admit(&id)).await {
                Ok(v) => v,
                Err(_) => Verdict::NoAnswer,
            };
            self.admitting.fetch_sub(1, Ordering::Relaxed);
            match verdict {
                Verdict::In => {}
                Verdict::NotInRoom => {
                    (self.log)(&format!("guest {who} refused: not in the room"));
                    conn.close(CLOSE_NOT_IN_ROOM.into(), b"not_in_room");
                    return;
                }
                Verdict::NoAnswer => {
                    (self.log)(&format!(
                        "guest {who} refused: the room's guest list did not come back"
                    ));
                    conn.close(CLOSE_NO_ANSWER.into(), b"lobby_unreachable");
                    return;
                }
            }
        }
        // the seat handshake is the guest's first bi-stream: one byte, 1-8
        let (mut hw, mut hr) = match timeout(LINK_WAIT, conn.accept_bi()).await {
            Ok(Ok(x)) => x,
            Ok(Err(e)) => {
                (self.log)(&format!("guest {who}: handshake stream: {e}"));
                return;
            }
            Err(_) => {
                (self.log)(&format!(
                    "guest {who}: no handshake stream in {} s",
                    LINK_WAIT.as_secs()
                ));
                conn.close(CLOSE_BAD_HANDSHAKE.into(), b"no handshake");
                return;
            }
        };
        let mut seat_byte = [0u8; 1];
        if !matches!(
            timeout(LINK_WAIT, hr.read_exact(&mut seat_byte)).await,
            Ok(Ok(_))
        ) {
            (self.log)(&format!("guest {who}: handshake: bad or missing seat"));
            conn.close(CLOSE_BAD_HANDSHAKE.into(), b"bad handshake");
            return;
        }
        let seat = seat_byte[0];
        if !(1..=MAX_GUESTS as u8).contains(&seat) {
            (self.log)(&format!(
                "guest {who}: handshake seat {seat} refused: not 1-{MAX_GUESTS}"
            ));
            conn.close(CLOSE_BAD_HANDSHAKE.into(), b"bad seat");
            return;
        }
        if !self.usable[usize::from(seat - 1)] {
            (self.log)(&format!("guest {who} refused: seat {seat} has no listener"));
            conn.close(CLOSE_NO_LISTENER.into(), b"cannot listen for 10703");
            return;
        }
        let Some(guard) = self.take_seat(seat, &conn) else {
            (self.log)(&format!("guest {who} refused: seat {seat} already in use"));
            conn.close(CLOSE_SEAT_IN_USE.into(), b"seat in use");
            return;
        };
        let ip = guest_ip(seat);
        if let Err(e) = hw.write_all(&[HANDSHAKE_ACK]).await {
            (self.log)(&format!("guest {who}: handshake answer: {e}"));
            return;
        }
        let _ = hw.shutdown().await;
        drop(hr);
        (self.log)(&format!("guest {who} -> {ip}"));
        if let Some(hook) = &self.on_seat {
            hook(SeatEvent::Joined { seat });
        }
        tokio::spawn(watch_path(self.log.clone(), conn.clone()));
        let mut tasks = JoinSet::new();
        loop {
            match conn.accept_bi().await {
                Ok((mut qw, qr)) => {
                    while tasks.try_join_next().is_some() {}
                    if tasks.len() >= MAX_STREAMS {
                        (self.log)(&format!(
                            "guest {who}: more than {MAX_STREAMS} streams, one refused"
                        ));
                        let _ = qw.shutdown().await;
                        continue;
                    }
                    tasks.spawn(self.clone().guest_stream(qw, qr, who.clone(), seat));
                }
                Err(e) => {
                    let why = conn
                        .close_reason()
                        .map_or_else(|| e.to_string(), |w| close_text(&w));
                    drop(tasks);
                    drop(guard);
                    (self.log)(&format!("guest {who} left: {why}"));
                    if let Some(hook) = &self.on_seat {
                        hook(SeatEvent::Left { seat });
                    }
                    return;
                }
            }
        }
    }

    async fn guest_stream(
        self: Arc<Self>,
        mut qw: SendStream,
        mut qr: RecvStream,
        who: String,
        seat: u8,
    ) {
        let port = match read_port(&mut qr).await {
            Ok(port) => port,
            Err(e) => {
                (self.log)(&format!("guest {who}: stream: {e}"));
                let _ = qw.shutdown().await;
                return;
            }
        };
        if !is_forward_port(port) {
            (self.log)(&format!(
                "guest {who}: stream for port {port} refused: not a WCCF 2005-06 port"
            ));
            let _ = qw.shutdown().await;
            return;
        }
        match connect_from(guest_ip(seat), SocketAddrV4::new(self.server, port).into()).await {
            Ok(tcp) => {
                let _ = tcp.set_nodelay(true);
                (self.log)(&format!("guest {who}: port {port} connection"));
                splice(
                    tcp,
                    qr,
                    qw,
                    self.delay,
                    format!("guest {who}: port {port} connection"),
                    self.log.clone(),
                )
                .await;
            }
            Err(e) => {
                (self.log)(&format!("guest {who}: port {port}: {e}"));
                let _ = qw.shutdown().await;
            }
        }
    }

    async fn reverse_accept(self: Arc<Self>, seat: u8, listener: TcpListener) {
        let mut tasks = JoinSet::new();
        loop {
            match listener.accept().await {
                Ok((tcp, _)) => {
                    let conn = {
                        let seats = self.seats.lock().unwrap_or_else(PoisonError::into_inner);
                        seats[usize::from(seat - 1)].clone()
                    };
                    let Some(conn) = conn else {
                        (self.log)(&format!(
                            "seat {seat}: no guest, {REVERSE_PORT} connection closed"
                        ));
                        drop(tcp);
                        continue;
                    };
                    while tasks.try_join_next().is_some() {}
                    if tasks.len() >= MAX_STREAMS {
                        (self.log)(&format!(
                            "seat {seat}: more than {MAX_STREAMS} streams, a {REVERSE_PORT} connection refused"
                        ));
                        drop(tcp);
                        continue;
                    }
                    let who = id_text(conn.remote_id().as_bytes());
                    let me = self.clone();
                    tasks.spawn(async move {
                        let _ = tcp.set_nodelay(true);
                        match conn.open_bi().await {
                            Ok((mut qw, qr)) => {
                                if let Err(e) = qw.write_all(&REVERSE_PORT.to_le_bytes()).await {
                                    (me.log)(&format!(
                                        "guest {who}: {REVERSE_PORT} connection: {e}"
                                    ));
                                    let _ = qw.shutdown().await;
                                    return;
                                }
                                (me.log)(&format!("guest {who}: {REVERSE_PORT} connection"));
                                splice(
                                    tcp,
                                    qr,
                                    qw,
                                    me.delay,
                                    format!("guest {who}: {REVERSE_PORT} connection"),
                                    me.log.clone(),
                                )
                                .await;
                            }
                            Err(e) => {
                                (me.log)(&format!("guest {who}: {REVERSE_PORT} connection: {e}"));
                            }
                        }
                    });
                }
                Err(e) => {
                    (self.log)(&format!("seat {seat}: {REVERSE_PORT} listener: {e}"));
                    sleep(Duration::from_millis(100)).await;
                }
            }
        }
    }
}

/// The host's refusal reason when it closed the connection: `the host refused seat N: <reason>` (the reason is
/// `not_in_room`, `lobby_unreachable`, `seat in use`, ...); `fallback` when it did not close.
async fn refusal(conn: &Connection, seat: u8, fallback: String) -> String {
    let why = match conn.close_reason() {
        Some(w) => Some(close_text(&w)),
        None => match timeout(Duration::from_secs(2), conn.closed()).await {
            Ok(w) => Some(close_text(&w)),
            Err(_) => None,
        },
    };
    match why {
        Some(w) => format!("the host refused seat {seat}: {w}"),
        None => fallback,
    }
}

/// Host: a TCP connection to `dst` from a socket bound to `src` port 0 (no SO_REUSEADDR): the server tree sees the
/// guest's own loopback address as the peer.
async fn connect_from(src: Ipv4Addr, dst: SocketAddr) -> io::Result<TcpStream> {
    let socket = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::STREAM,
        Some(socket2::Protocol::TCP),
    )?;
    socket.set_nonblocking(true)?;
    let bind = SocketAddr::from((src, 0));
    socket.bind(&bind.into())?;
    let stream: std::net::TcpStream = socket.into();
    tokio::net::TcpSocket::from_std_stream(stream)
        .connect(dst)
        .await
}

// ---- join ----

struct Join {
    sh: Arc<Sh>,
    host: EndpointAddr,
    link: watch::Sender<Option<Connection>>,
    seat: u8,
    lost_after: Duration,
    lost: Arc<AtomicBool>,
}

impl Join {
    async fn dial(&self) -> Result<Connection, String> {
        let dial = async {
            self.sh
                .ep
                .connect(self.host.clone(), ALPN)
                .await
                .map_err(|e| e.to_string())
        };
        match timeout(LINK_WAIT, dial).await {
            Ok(r) => r,
            Err(_) => Err(format!("no answer in {} s", LINK_WAIT.as_secs())),
        }
    }

    /// The seat handshake: one byte on the guest's first bi-stream, then the host's acknowledgement. A host that
    /// refuses the seat closes the connection with the reason.
    async fn handshake(conn: &Connection, seat: u8) -> Result<(), String> {
        let (mut qw, mut qr) = match timeout(LINK_WAIT, conn.open_bi()).await {
            Ok(Ok(x)) => x,
            Ok(Err(e)) => {
                return Err(refusal(conn, seat, format!("handshake stream: {e}")).await);
            }
            Err(_) => {
                return Err(format!(
                    "handshake stream: no answer in {} s",
                    LINK_WAIT.as_secs()
                ));
            }
        };
        qw.write_all(&[seat])
            .await
            .map_err(|e| format!("handshake: {e}"))?;
        let _ = qw.shutdown().await;
        let mut ack = [0u8; 1];
        match timeout(LINK_WAIT, qr.read_exact(&mut ack)).await {
            Ok(Ok(_)) if ack[0] == HANDSHAKE_ACK => Ok(()),
            Ok(Ok(_)) => Err(format!("handshake: unexpected answer {}", ack[0])),
            Ok(Err(e)) => Err(refusal(conn, seat, format!("handshake: {e}")).await),
            Err(_) => Err(format!("handshake: no answer in {} s", LINK_WAIT.as_secs())),
        }
    }

    async fn connect(&self) -> Result<Connection, String> {
        let conn = self.dial().await?;
        if let Err(e) = Self::handshake(&conn, self.seat).await {
            conn.close(0u8.into(), b"handshake failed");
            return Err(e);
        }
        Ok(conn)
    }

    /// Keeps the link to the host up: `first` is the one [`spawn`] made; a dropped link is dialled and handshaken
    /// again. Only a host that stops closes a seated guest's connection itself, so that counts as lost at once; any
    /// other end does after `lost_after` without a new link.
    async fn keep(self: Arc<Self>, first: Connection) {
        let mut conn = first;
        let mut reconnected = false;
        loop {
            self.link.send_replace(Some(conn.clone()));
            if reconnected {
                (self.sh.log)(&format!("link to the host up again (seat {})", self.seat));
            }
            tokio::spawn(watch_path(self.sh.log.clone(), conn.clone()));
            let inbound = tokio::spawn(self.clone().from_host(conn.clone()));
            let why = conn.closed().await;
            inbound.abort();
            self.link.send_replace(None);
            (self.sh.log)(&format!("link to the host down: {why}; dialling again"));
            let grace = match why {
                ConnectionError::ApplicationClosed(_) => Duration::ZERO,
                _ => self.lost_after,
            };
            let redial = async {
                loop {
                    match self.connect().await {
                        Ok(c) => break c,
                        Err(e) => {
                            (self.sh.log)(&format!("host: {e}"));
                            sleep(Duration::from_secs(2)).await;
                        }
                    }
                }
            };
            tokio::pin!(redial);
            conn = tokio::select! {
                biased;
                () = sleep(grace) => {
                    (self.sh.log)("the host is gone");
                    self.lost.store(true, Ordering::Relaxed);
                    redial.await
                }
                c = &mut redial => c,
            };
            reconnected = true;
        }
    }

    /// Host-opened streams: each must be headed [`REVERSE_PORT`] and is dialled on this PC's 127.0.0.1:10703.
    async fn from_host(self: Arc<Self>, conn: Connection) {
        let mut tasks = JoinSet::new();
        while let Ok((mut qw, mut qr)) = conn.accept_bi().await {
            while tasks.try_join_next().is_some() {}
            if tasks.len() >= MAX_STREAMS {
                (self.sh.log)(&format!(
                    "host: more than {MAX_STREAMS} streams, one refused"
                ));
                let _ = qw.shutdown().await;
                continue;
            }
            let me = self.clone();
            tasks.spawn(async move {
                let port = match read_port(&mut qr).await {
                    Ok(port) => port,
                    Err(e) => {
                        (me.sh.log)(&format!("host: stream: {e}"));
                        let _ = qw.shutdown().await;
                        return;
                    }
                };
                if port != REVERSE_PORT {
                    (me.sh.log)(&format!(
                        "host: stream for port {port} refused: not {REVERSE_PORT}"
                    ));
                    let _ = qw.shutdown().await;
                    return;
                }
                let local = SocketAddrV4::new(Ipv4Addr::LOCALHOST, REVERSE_PORT);
                match TcpStream::connect(local).await {
                    Ok(tcp) => {
                        let _ = tcp.set_nodelay(true);
                        (me.sh.log)(&format!("host: {REVERSE_PORT} connection"));
                        splice(
                            tcp,
                            qr,
                            qw,
                            me.sh.delay,
                            format!("host: {REVERSE_PORT} connection"),
                            me.sh.log.clone(),
                        )
                        .await;
                    }
                    Err(e) => {
                        (me.sh.log)(&format!("host: {REVERSE_PORT}: {e}"));
                        let _ = qw.shutdown().await;
                    }
                }
            });
        }
    }

    /// Local connections on one forward port, each a stream to the host headed by the port (u16 LE).
    async fn accept(self: Arc<Self>, listener: TcpListener, port: u16) {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                continue;
            };
            let me = self.clone();
            tokio::spawn(async move {
                let _ = tcp.set_nodelay(true);
                let mut rx = me.link.subscribe();
                let conn = match timeout(LINK_WAIT, rx.wait_for(Option::is_some)).await {
                    Ok(Ok(c)) => c.clone().expect("waited for Some"),
                    _ => {
                        (me.sh.log)(&format!(
                            "port {port} connection dropped: no link to the host"
                        ));
                        return;
                    }
                };
                match conn.open_bi().await {
                    Ok((mut qw, qr)) => {
                        if qw.write_all(&port.to_le_bytes()).await.is_ok() {
                            splice(
                                tcp,
                                qr,
                                qw,
                                me.sh.delay,
                                format!("port {port} connection"),
                                me.sh.log.clone(),
                            )
                            .await;
                        } else {
                            (me.sh.log)(&format!("port {port} connection: header write failed"));
                        }
                    }
                    Err(e) => (me.sh.log)(&format!("port {port} connection: {e}")),
                }
            });
        }
    }
}

type Started = (
    Arc<Sh>,
    Option<(Arc<Join>, Connection, Vec<(u16, TcpListener)>)>,
);

async fn start(cfg: NaomiConfig, lost: Arc<AtomicBool>) -> io::Result<Started> {
    if cfg.relay.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "no relay URL"));
    }
    let role = cfg.role;
    if let Role::Join { seat, .. } = role
        && !(1..=MAX_GUESTS as u8).contains(&seat)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("seat {seat}: not 1-{MAX_GUESTS}"),
        ));
    }
    let relay = dial_relays(&cfg.relay);
    let transport = QuicTransportConfig::builder()
        .keep_alive_interval(KEEP_ALIVE.min(cfg.idle / 3))
        .max_idle_timeout(Some(
            IdleTimeout::try_from(cfg.idle).map_err(io::Error::other)?,
        ))
        .build();
    let mut b = Endpoint::builder(presets::Minimal)
        .secret_key(load_key(&cfg.key)?)
        .relay_mode(RelayMode::Custom(cfg.relay.clone()))
        .clear_address_lookup()
        .alpns(vec![ALPN.to_vec()])
        .transport_config(transport);
    if let Some(ca) = cfg.ca {
        b = b.ca_tls_config(ca);
    }
    if cfg.relay_only {
        b = b.clear_ip_transports();
    }
    let ep = b.bind().await.map_err(io::Error::other)?;
    let mut usable = [false; MAX_GUESTS];
    let mut host_listeners = Vec::new();
    if matches!(role, Role::Host) {
        for seat in 1..=MAX_GUESTS as u8 {
            let addr = SocketAddrV4::new(guest_ip(seat), REVERSE_PORT);
            match TcpListener::bind(addr).await {
                Ok(l) => {
                    usable[usize::from(seat - 1)] = true;
                    host_listeners.push((seat, l));
                }
                Err(e) => (cfg.log)(&format!("seat {seat}: cannot listen on {addr}: {e}")),
            }
        }
    }
    let on_seat = cfg.on_seat.clone();
    let sh = Arc::new(Sh {
        log: cfg.log,
        ep,
        relay,
        delay: cfg.delay,
        seats: Mutex::new(std::array::from_fn(|_| None)),
        usable,
        server: cfg.server,
        on_seat,
        admit: cfg.admit.clone(),
        admitting: AtomicUsize::new(0),
    });
    let fallback = fallback_for(&cfg.relay);
    let only = format!(
        "{}{}",
        if fallback.is_empty() {
            ""
        } else {
            ", public relays if it does not answer"
        },
        if cfg.relay_only { ", relay only" } else { "" }
    );
    let (ep, log) = (sh.ep.clone(), sh.log.clone());
    tokio::spawn(async move { home_or_fall_back(&ep, &fallback, FALLBACK_AFTER, &log).await });
    if !sh.delay.is_zero() {
        (sh.log)(&format!(
            "test delay: {} ms more each way on this side (VSLINK_DELAY_MS)",
            sh.delay.as_millis()
        ));
    }
    match role {
        Role::Host => {
            for (seat, listener) in host_listeners {
                tokio::spawn(sh.clone().reverse_accept(seat, listener));
            }
            (sh.log)(&format!(
                "wccf0506 host {} (relay {}{only}): guests join on seats 1-{MAX_GUESTS}",
                sh.ep.id().fmt_short(),
                relay_names(&cfg.relay)
            ));
            Ok((sh, None))
        }
        Role::Join {
            host: host_id,
            seat,
        } => {
            let local_ip = cfg.local;
            let mut listeners = Vec::with_capacity(FORWARD_PORTS.len());
            for port in FORWARD_PORTS {
                let addr = SocketAddrV4::new(local_ip, port);
                let l = TcpListener::bind(addr).await.map_err(|e| {
                    io::Error::new(e.kind(), format!("forward listener {addr}: {e}"))
                })?;
                listeners.push((port, l));
            }
            let pk = PublicKey::from_bytes(&host_id).map_err(io::Error::other)?;
            let join = Arc::new(Join {
                host: relay_addr(pk, &sh.relay),
                sh: sh.clone(),
                link: watch::channel(None).0,
                seat,
                lost_after: cfg.lost_after,
                lost,
            });
            let ports: Vec<String> = FORWARD_PORTS.iter().map(u16::to_string).collect();
            (sh.log)(&format!(
                "wccf0506 join {} to {} seat {seat} (relay {}{only}), TCP {} on {local_ip}",
                sh.ep.id().fmt_short(),
                id_short(&host_id),
                ports.join(","),
                relay_names(&cfg.relay)
            ));
            let first = join.connect().await.map_err(|e| {
                io::Error::other(format!(
                    "the host {} did not answer: {e}",
                    id_short(&host_id)
                ))
            })?;
            (sh.log)(&format!("link to the host up (seat {seat})"));
            Ok((sh, Some((join, first, listeners))))
        }
    }
}

/// Starts the tunnel on its own thread. Host: returns once the endpoint is bound. Join: once the forward listeners
/// are bound and the seat handshake with the host succeeded (an error if the host refuses or does not answer within
/// 20 s).
pub fn spawn(cfg: NaomiConfig) -> io::Result<NaomiLink> {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let lost = Arc::new(AtomicBool::new(false));
    let host_lost = lost.clone();
    let (tx, rx) = std::sync::mpsc::channel::<io::Result<EndpointId>>();
    let thread = std::thread::Builder::new()
        .name("vslink-wccf0506".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("vslink-wccf0506-rt")
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            };
            let (sh, join) = match rt.block_on(start(cfg, host_lost)) {
                Ok(x) => x,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            };
            let _ = tx.send(Ok(*sh.ep.id().as_bytes()));
            rt.block_on(async {
                match join {
                    None => {
                        tokio::spawn(sh.clone().host());
                    }
                    Some((j, first, listeners)) => {
                        tokio::spawn(j.clone().keep(first));
                        for (port, l) in listeners {
                            tokio::spawn(j.clone().accept(l, port));
                        }
                    }
                }
                let mut t = interval(Duration::from_millis(100));
                while !flag.load(Ordering::Relaxed) {
                    t.tick().await;
                }
                let _ = timeout(Duration::from_secs(2), sh.ep.close()).await;
            });
            rt.shutdown_timeout(Duration::from_secs(1));
        })?;
    let id = rx
        .recv()
        .map_err(|_| io::Error::other("the wccf0506 tunnel's thread ended at start"))??;
    Ok(NaomiLink {
        handle: Handle::new(stop, thread),
        id,
        lost,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seats_and_ports_map_to_their_loopback_addresses() {
        assert_eq!(guest_ip(1), Ipv4Addr::new(127, 0, 0, 11));
        assert_eq!(guest_ip(8), Ipv4Addr::new(127, 0, 0, 18));
        assert_eq!(FORWARD_PORTS.len(), 13);
        for port in [59101, 59102, 59104, 59000, 59008, 59300] {
            assert!(is_forward_port(port), "{port}");
        }
        for port in [10703, 59200, 59103, 59110, 59009, 0, u16::MAX] {
            assert!(!is_forward_port(port), "{port}");
        }
    }
}
