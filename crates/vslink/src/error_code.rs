//! Every error code `wccf0506-link` prints (`{"event":"error","code":"..."}`): the Hub translates these words, so a
//! released one never changes its spelling or meaning.

/// One error code; [`ErrorCode::as_str`] is the word on the wire. Host, join and rooms are the commands that print it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorCode {
    /// Host, join, rooms: an option is missing or wrong (a bug in the caller).
    Usage,
    /// Host, join: the game folder, or on a host a file of its server, is not there.
    MissingFile,
    /// Host: a server file (`control.exe`, `match.exe`, `playerdata_data.bin`) is not the original and no original
    /// backup is in `Studio\Originali\wccf\`.
    EditedServer,
    /// Host, join: a WCCF 2005-06 server program, or this program's own host or join, already runs on this PC.
    AlreadyRunning,
    /// Host: the lobby holds a live room for this host already.
    AlreadyHosting,
    /// Host: `wccfd.conf` or `control.conf` cannot be changed for online play.
    Config,
    /// Host, join: a file (EEPROM, key, log, server folder) cannot be read or written.
    Io,
    /// Host: the server program did not start, or ended or stayed silent before it listened.
    ServerStart,
    /// Host: after `ready`, the server program ended or stopped listening.
    ServerStopped,
    /// Host, join: the tunnel cannot start on this PC (a game port in use, a bad key file).
    Tunnel,
    /// Join: the host has no free seat for this guest, although the lobby gave one.
    SeatTaken,
    /// Join: the host did not answer, or refused for another reason, before `ready`.
    HostUnreachable,
    /// Join: after `ready`, the host stopped, or a broken link to it did not come back in time.
    HostLost,
    /// Join: the host's room does not name this guest.
    NotInRoom,
    /// Host, join, rooms: the lobby did not answer; on a join also the host could not ask it about this guest.
    LobbyUnreachable,
    /// Host, join, rooms: too many asks from this address; again in a moment (a join after wrong codes: in 10 minutes).
    LobbyBusy,
    /// Host, join, rooms: the lobby server does not know the 2005-06 words.
    LobbyOld,
    /// Host, join: the lobby gave an answer that makes no sense here, or lost the host's room before `ready`.
    Lobby,
    /// Join: every guest seat is taken. Host: the lobby holds too many rooms.
    RoomFull,
    /// Join: no room has that id or code.
    RoomClosed,
}

impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::Usage => "usage",
            ErrorCode::MissingFile => "missing_file",
            ErrorCode::EditedServer => "edited_server",
            ErrorCode::AlreadyRunning => "already_running",
            ErrorCode::AlreadyHosting => "already_hosting",
            ErrorCode::Config => "config",
            ErrorCode::Io => "io",
            ErrorCode::ServerStart => "server_start",
            ErrorCode::ServerStopped => "server_stopped",
            ErrorCode::Tunnel => "tunnel",
            ErrorCode::SeatTaken => "seat_taken",
            ErrorCode::HostUnreachable => "host_unreachable",
            ErrorCode::HostLost => "host_lost",
            ErrorCode::NotInRoom => "not_in_room",
            ErrorCode::LobbyUnreachable => "lobby_unreachable",
            ErrorCode::LobbyBusy => "lobby_busy",
            ErrorCode::LobbyOld => "lobby_old",
            ErrorCode::Lobby => "lobby",
            ErrorCode::RoomFull => "room_full",
            ErrorCode::RoomClosed => "room_closed",
        }
    }
}
