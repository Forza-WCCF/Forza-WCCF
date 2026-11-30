# Running your own Forza-WCCF server

Every online piece of Forza-WCCF can run on your own Linux host. The project runs public instances
(`lobby.wccf.it` and `relay.wccf.it`), but nothing needs them: a Launcher pointed at your host uses only your host.
This guide sets up the pieces in order. The templates are in `deploy/` (`deploy/README.md` lists them). Their
paths assume `FORZA_HOME=/srv/forza-wccf` and a service user `wccf`.

## 1. The pieces

| Piece | For | Program | Ports |
|---|---|---|---|
| 2010-11 arcade server | 2010-11 online play | the original control and four match engines under Wine, started by `wccf-linux-server` (`crates/linux-host`) with the server hook `winmm.dll` (`native/hook`, feature `e1011-server`) | TCP 20002 |
| 2010-11 seat desk, match relay | seats, the lobby, in-arcade matches | `forza-server --edition 2010-11 all` (`crates/server`) | TCP 20030, UDP 20040 |
| 2010-11 projector relay | the projector (big screen) on every player's PC | `projector_relay.py` (`crates/server/python`), the one service still in Python | TCP 20031 |
| 2017-18 server | the lobby, VS rooms, clubs and saves (SQLite), VS pairing | `forza-server --edition 2017-18 all` | TCP 20032, TCP 20060, UDP 20061 |
| iroh relay | 2017-18 direct VS when two PCs cannot reach each other | upstream `iroh-relay` | TCP 8443, UDP 7842 |

Run any subset. A 2017-18-only host needs no Wine and no game files beyond the two data files in section 6.

## 2. Host

- Debian 13 (or another distribution with Wine 10, Xvfb and systemd), x86-64. Wine runs the 32-bit original
  programs, so the 2010-11 server needs `wine32:i386`.
- 2 vCPU and 4 GB RAM carry the 2010-11 server (about 0.9 GB in use, control at about 6 % of a core idle with the
  spin fix, the engines 6-8 % each) and the 2017-18 server (under 512 MB) together.
- About 5 GB of disk for the 2010-11 game folder and the Wine prefix.
- A public IPv4 address. A DNS name is optional for the game servers and required for the iroh relay's certificate.

## 3. What you bring

The repository and its builds ship no game files. You need your own copies:

- 2010-11: the game folder (the Rev D programs and their data), the same one the Forza-WCCF Launcher sets up on a
  player's PC. `guard_imports.py` checks control against the original's pinned hash.
- 2017-18: `prog_data/player_data/player_data.bin` (the 2D-code cards) and `prog_data/cpu_team/cpu_50.dat` (the club
  the test-only `--skip-tutorial` makes; players play the game's tutorial), from your game folder.

Keep them on the server with mode 600. Never put them, the databases or the logs in a repository.

## 4. Build

On any Linux machine with the repository's Rust toolchain (`rust-toolchain.toml`). The server's glibc must be the
same or newer than the build machine's; build on the server itself when unsure.

    cargo build --release -p forza-server -p linux-host
    # target/release/forza-server, target/release/wccf-linux-server

For the 2010-11 server also, build the two Windows helpers on a Windows PC with the MSVC toolchain
([CONTRIBUTING.md](../CONTRIBUTING.md)) and copy them to the server:

    cargo build --release -p linux-host --target i686-pc-windows-msvc --bin win32-helper --bin check-crt
    # target\i686-pc-windows-msvc\release\win32-helper.exe, check-crt.exe
    cargo xtask build        # also on Windows
    # the network guard: target/kit/2017-18/bin/wccfnet.dll, source/build/netguard.dll, source/build/test_wccfnet.exe
    # the server hook: target/kit/2017-18/source/build/server-hook/winmm.dll and its three self-tests
    # the 2017-18 arcade: target/kit/2017-18/source/build/server-hook-1718/winmm.dll, server1718_test.exe, sddy_maps.exe

The iroh relay is upstream's binary at the iroh version in `Cargo.lock` (1.4.1 now), built the same way:

    cargo install --locked iroh-relay@1.4.1 --features server

Another architecture for `forza-server`: `deploy/linux/Dockerfile.forza-server`.

## 5. Base setup (root)

    adduser --system --group --home /srv/forza-wccf wccf
    apt install nftables python3 sqlite3 zstd curl
    sh deploy/linux/harden.sh       # then open a NEW SSH session and run: systemctl stop nft-revert.timer

`harden.sh` installs `deploy/linux/nftables.conf`. Delete its lines for the pieces you do not run first (section 9).

## 6. The 2017-18 server

    install -d -o wccf -g wccf -m 750 /srv/forza-wccf/1718/{data,logs,backup} /srv/forza-wccf/1718/game-data/prog_data/{player_data,cpu_team}
    install -o wccf -g wccf -m 755 target/release/forza-server /srv/forza-wccf/1718/
    install -o wccf -g wccf -m 600 player_data.bin /srv/forza-wccf/1718/game-data/prog_data/player_data/
    install -o wccf -g wccf -m 600 cpu_50.dat /srv/forza-wccf/1718/game-data/prog_data/cpu_team/
    install -o wccf -g wccf -m 644 /dev/null /srv/forza-wccf/1718/allow.txt
    cp deploy/linux/forza-1718*.service deploy/linux/forza-1718-backup.timer /etc/systemd/system/
    # in forza-1718.service: --vs-public-ip = this host's public IPv4
    systemctl daemon-reload && systemctl enable --now forza-1718 forza-1718-backup.timer

- The game server has no sign-in. It serves loopback and the addresses in `allow.txt` (one IP or CIDR per line, `#`
  comments, re-read when the file changes). The desk, the lobby and the VS reflect answer anyone. To serve everyone,
  replace `--allow-file …` with `--allow-any` in the unit.
- Check from a player's PC: `python3 deploy/linux/lobby_check.py game.example.org:20032 2017-18 --room`.
- The VS options, the room words and the pairing rules: `crates/server/README.md`.

### Server notices

The desk sends one short notice to players in its lobby answer; the Launcher shows it, and the in-game panel shows it
once per id across the top of the game picture for 30 seconds, between matches. The Launcher asks every minute, also
while the game runs, so a new notice reaches a running game within about a minute (or after the match on). The notice is a JSON file, read on the first lobby answer and again whenever its time changes
(`WCCF_NOTICE` names another file):

    /srv/forza-wccf/1718/data/notice.json      # `--store`'s folder

```json
{
  "id": "n11",
  "en": "Server update tonight at 23:00 CET, about ten minutes.",
  "it": "Aggiornamento del server stasera alle 23:00 CET, circa dieci minuti.",
  "ja": "今夜23:00(CET)にサーバーを更新します。約10分。",
  "start": "2026-11-05T22:50:00+01:00",
  "end": "2026-11-05T23:20:00+01:00"
}
```

- `id`: the notice's name, at most 64 characters and unique per notice. The panel keeps the last id it showed, so a
  changed text under the same id is not shown again.
- `en`: the text, required, at most 160 characters; anything longer is cut. `it` and `ja` carry the same text in those
  languages, shown when the player's panel runs in one of them; without one the panel shows the English.
- `start`, `end`: optional RFC 3339 timestamps **with an offset** (`Z` or `+01:00`), the window the notice is live in;
  `end` is exclusive, either end may be left out. A local time without an offset (`2026-11-05T23:00:00`), a bare date
  (`2026-11-05`) or a number is not guessed: the whole notice is dropped and the log names the field and the wanted
  form, `notice: … unreadable (start: … want an RFC 3339 date with an offset, such as 2026-11-05T23:00:00+01:00)`.
- A good read logs `notice: /srv/forza-wccf/1718/data/notice.json read, id n11`; removing the file takes the notice
  off the lobby at the next answer.
- 2017-18 only. The Launcher asks the lobby it is pointed at for the notice (`WCCF_LOBBY`, else the default
  `lobby.wccf.it`). While a seat plays on another server's desk (a LAN arcade, or a seat that a listed server
  reserved), it asks that desk instead, so the seat shows the notice of the server it plays on: that desk's own file
  (`WCCF_NOTICE`, else `notice.json` in its `--store` folder). A seat shows that notice under an "Arcade notice:"
  prefix; when that desk has none, the project server's notice stays.
- HOST ARCADE (2017-18): the host dialog's "Arcade notice" box takes one line of up to 140 characters, saved as
  `arcade_notice` in `data\settings.json`. The run writes it to `data\host_notice.json` under a fresh id (`h` and the
  Unix time) and points its desk's `WCCF_NOTICE` there; an empty box removes the file. Guests who joined through the
  tunnel ask the host's desk through it once a minute while their run lasts, so each guest's panel shows the notice
  once per hosting session. The text is set at HOST ARCADE; control, invisible and bidi characters are dropped.

### The 2017-18 arcade

A 2017-18 arcade runs the original control and its four match engines under Wine like 2010-11, started by
`wccf-linux-server start --edition 2017-18` (section 7 builds it). Its `winmm.dll` (`native/hook`,
feature `e1718-server`) forwards every winmm call to `winmm_orig.dll` (`winmm_orig.py`, section 7), ends the process unless
`netguard.dll` loads, blocks the DHCP release and renew (the guarded control imports them from `wccfnet.dll`), and
shows the control one network address (`MXHOOK_NET_IP`, default 127.0.0.1). None of the 2010-11 fixes apply; it gives
control the players' messages only whole (`whole messages: ON`, off with `WCCF_WHOLEMSG=0`), which keeps control's
own broken reassembly from running (the crash at control+0x14838). Its log,
`mxhook_<pid>.log` in `MXHOOK_LOG_DIR` (a Wine path, for example `Z:\srv\...`), says `edition: 2017-18 server`.

Self-test: in a folder with `winmm.dll`, `winmm_orig.dll`, `netguard.dll`, `wccfnet.dll` (the kit's `bin/`) and
`server1718_test.exe`, run `MXHOOK_LOG_DIR='Z:\path\to\logs' WINEDLLOVERRIDES="winmm,winmm_orig,netguard=n" wine
server1718_test.exe`; the last line is `2017-18 server hook test: all passed`. The test imports the DHCP calls from
IPHLPAPI; for the guarded control's case, run it again on a copy with that import renamed as setup does
(`iphlpapi.dll\0` to `wccfnet.dll\0\0`).

The arcade has a tree of its own (the layout of section 7, with `1718-shop` for `1011`; the folder keeps the name hosts already use), so its Wine prefix and display
differ: both editions use the same shared-memory names, so they never share a prefix. As `wccf`:

    S=/srv/forza-wccf/1718-shop
    mkdir -p $S/{runtime,run,logs,evidence,target/release,tools}
    cp -a GAME_FOLDER/. $S/runtime/             # your set up and guarded 2017-18 game folder (control imports wccfnet.dll)
    cp target/kit/2017-18/source/build/server-hook-1718/winmm.dll target/kit/2017-18/bin/wccfnet.dll \
       target/kit/2017-18/source/build/netguard.dll target/kit/2017-18/source/build/test_wccfnet.exe $S/runtime/
    python3 deploy/linux/winmm_orig.py $S/runtime/winmm_orig.dll
    cp target/kit/2017-18/source/build/server-hook-1718/sddy_maps.exe $S/run/
    cp target/release/wccf-linux-server $S/target/release/ && ln -s /usr $S/tools/usr
    WINEARCH=win32 WINEPREFIX=$S/wineprefix xvfb-run wineboot -i
    (cd $S && sha256sum runtime/{control_Release.exe,match_Release.exe,wccfnet.dll,netguard.dll,winmm.dll,winmm_orig.dll} \
        run/sddy_maps.exe > evidence/runtime.sha256)
    WCCF_ROOT=$S $S/target/release/wccf-linux-server start --edition 2017-18

`runtime/local/ctrl_user_option.conf` needs `GAME_SVR_IP=localhost` once (the supervisor refuses anything else,
`127.0.0.1` too: the control reads that as the network's own host), the `GAME_SVR_PORT` of the arcade's `forza-server`,
and a `CONTROL_PORT` that is not 20002, the 2010-11 arcade's port.
The player setup writes `CONTROL_PORT=20002`, so the deploy step sets these values in the arcade's own copy of the
conf; the port must also differ from `MATCH_PORT` and `GAME_SVR_PORT`.
The seat desk and match relay are `forza-server`'s (the built-in ones speak the 2010-11 protocol). Start runs
`sddy_maps.exe` (the `SDDY_*` shared memory the Launcher makes), then control, and declares the arcade up when control's
port listens (in this prefix), four `match_Release` run and a `mxhook_<pid>.log` per live process (five) in `logs/<start time>/` say
`edition: 2017-18 server` with none saying `REFUSED`; the supervisor checks this again every 10 s and stops the arcade on a refusal. `status` and `stop` take the same `WCCF_ROOT`.

### The hourly cup arcade

A server can run a 2017-18 arcade of its own that holds a Universal Cup every hour, so online players find a cup
without a player hosting one. The `forza-1718-cup*` units in `deploy/linux` run it beside `forza-1718.service`:

- `forza-1718-cup.service`: `wccf-linux-server cups --edition 2017-18` (control and engines under Wine, as above) in a
  network namespace of its own: control binds UDP 20020, as the 2010-11 control does, so it never shares the host's.
- `forza-1718-cup-gmsvr.service`: the arcade's own game server in that namespace, with `--no-timed-cups` (GAME_CTRL
  1172 = 0): control opens no cup at its open times and never the Universal Championship.
- `forza-1718-cup-desk.service`: the arcade's seat desk and match relay on loopback (`WCCF_DESK_TUNNEL=1`).
- `forza-1718-cup-control.socket` and `.service`: the control port on loopback, forwarded into the namespace.
- `forza-1718-cup-tunnel.service`: `forza-arcade host`, the arcade's room in this host's lobby and the host side of
  the arcade tunnel. Players join it from ARCADES like a player's arcade, over iroh (the relay of section 8, or
  directly): no new inbound port.

`cups` writes control's `local/schedule_option.conf` before each run: friendly slots, then the cup, then friendlies.
It starts the run so that the cup opens 15 s before the hour (05:01 for the 05:00 hour: control's day starts at
05:00, as a slot starts, and no cup runs across it; the 05:01 cup's final still leaves time for 06:00). A run holds the cups the slot grid brings within 2 minutes of their hour: on a
2-core host under Wine (508 s friendly slots, a cup of about 40 minutes) that is one. After the run's last final is
matched, `cups` stops control at the first moment no seat has been paired for a match in the last 460 s, then plans
the next run. A restart too late for the hour opens the cup at 10 past, else that hour has none. The slot lengths
are `cups::OVH1` in `crates/linux-host/src/cups.rs`; measure your host's from `game.log` before you rely on them.
Install as for the arcade above in the units' tree (`/srv/forza-wccf/1718-cup/arcade`), with
`deploy/linux/ctrl_user_option-1718-cup.conf` as `runtime/local/ctrl_user_option.conf`, then
`systemctl enable --now forza-1718-cup-gmsvr forza-1718-cup forza-1718-cup-desk forza-1718-cup-control.socket
forza-1718-cup-tunnel`. `journalctl -u forza-1718-cup` shows each plan (`plan: start ..., cups 03:00:00 (opens
02:59:45)`), the cup's rounds and each restart.

## 7. The 2010-11 server

Packages (root):

    dpkg --add-architecture i386 && apt update
    apt install wine wine32:i386 wine64 xvfb xauth fonts-liberation

The tree (`crates/linux-host/README.md` describes each part), as `wccf`:

    H=/srv/forza-wccf
    mkdir -p $H/1011/{runtime,run,logs,evidence,target/release,tools} $H/relay/data/logs
    cp -a GAME_FOLDER/. $H/1011/runtime/                       # your 2010-11 game folder
    python3 deploy/linux/guard_imports.py $H/1011/runtime          # control now imports wccfnet.dll
    cp deploy/linux/ctrl_user_option.conf $H/1011/runtime/local/
    cp target/kit/2017-18/source/build/server-hook/winmm.dll $H/1011/runtime/
    python3 deploy/linux/winmm_orig.py $H/1011/runtime/winmm_orig.dll     # Wine's 32-bit winmm.dll, renamed
    cp target/kit/2017-18/bin/wccfnet.dll target/kit/2017-18/source/build/netguard.dll \
       target/kit/2017-18/source/build/test_wccfnet.exe $H/1011/runtime/
    cp target/i686-pc-windows-msvc/release/win32-helper.exe $H/1011/run/
    cp target/release/wccf-linux-server $H/1011/target/release/
    ln -s /usr $H/1011/tools/usr                                   # Xvfb and its xkb files from the system
    WINEARCH=win32 WINEPREFIX=$H/1011/wineprefix xvfb-run wineboot -i
    (cd $H/1011 && sha256sum runtime/{control_Release.exe,match_Release.exe,wccfnet.dll,netguard.dll,winmm.dll,winmm_orig.dll} \
        run/win32-helper.exe > evidence/runtime.sha256)
    cp target/release/forza-server crates/server/python/projector_relay.py $H/relay/
    cp deploy/linux/wccf-1011.sh $H/

`winmm_orig.py` reads Wine's own 32-bit `winmm.dll`, so run it on a host with `wine32` installed (or give it a copy
of `/usr/lib/i386-linux-gnu/wine/i386-windows/winmm.dll` from one as its second argument). The server hook's
self-tests run under Wine in a folder with `winmm.dll`, `winmm_orig.dll`, `netguard.dll` and the three tests, with
`WINEDLLOVERRIDES="winmm,winmm_orig,netguard=n"`; each prints PASS: `wine msgguard_test.exe`,
`MXHOOK_SLEEPFIX=1 wine sleepfix_test.exe`, `MXHOOK_SPINFIX=1 wine spinfix_test.exe`. The hook refuses to run when it
cannot read the program's IPHLPAPI import: `wine test_dhcphook.exe winmm.dll` (the kit's `source/build/`) passes, and on
a copy with that import's name table (OriginalFirstThunk) zeroed it fails `wccfk.dll loads` and the hook's log says
`REFUSING TO RUN`. The supervisor refuses to start when a file in
`evidence/runtime.sha256` changed; write the file again after each deliberate change.

Before the first start, check the services alone (no game, loopback ports):

    python3 deploy/linux/smoke.py $H/relay/forza-server $H/relay/projector_relay.py      # 6 of 6 passed

Then (root):

    cp deploy/linux/wccf-1011.service deploy/linux/wccf-1011-restart.* /etc/systemd/system/
    systemctl daemon-reload && systemctl enable --now wccf-1011 wccf-1011-restart.timer
    sudo -u wccf FORZA_HOME=/srv/forza-wccf /srv/forza-wccf/wccf-1011.sh status

Start takes about 30 s. `status` shows the supervisor ready, 4 of 4 match engines and ports 20002, 20030, 20031
and 20040 listening. Each Wine process writes `mxhook_<pid>.log` in `1011/logs/<start time>/`; control's must
say `MSGPARSE guard: on`, `SLEEP fix: on`, `SPIN fix: on`. `deploy/linux/cpu.sh` prints the CPU of control and the
engines. From a player's PC: `python3 deploy/linux/lobby_check.py game.example.org 2010-11`, and on Windows
`check-network.exe game.example.org` (`crates/linux-host`) tests TCP 20002, two seat leases and both relay directions.

## 8. The iroh relay (2017-18 VS)

Two PCs in a VS match connect directly over iroh; when no direct path works, their traffic goes through a relay.
The relay needs a DNS name with a certificate that Windows trusts.

    sh deploy/iroh-relay/install.sh relay.example.org ~/.cargo/bin/iroh-relay

`install.sh` gets a Let's Encrypt certificate with certbot's HTTP-01 check, which needs TCP 80 open for that moment
(add `tcp dport 80 accept` to the firewall while it runs). With a certificate from elsewhere, put `fullchain.pem` and
`privkey.pem` in `/etc/forza/relay/` (group `irohrelay`) and run it with `CERTBOT=0`. Renewals run
`/etc/forza/relay-deploy-hook.sh`, and the relay re-reads the files (`cert_mode = "Reloading"`). Check from any PC:
`curl https://relay.example.org:8443/` answers 200 "Iroh Relay".

A relay with a private CA works too: the players set `vs_relay_ca` (section 10) to that CA's PEM file, which then
becomes the only root the Launcher trusts for the relay.

## 9. Ports and firewall

| Port | Proto | Piece | Who connects |
|---|---|---|---|
| 22 | TCP | SSH | you |
| 20002 | TCP | 2010-11 control | players (capped per source: 16 connections, 10 new a second) |
| 20030 | TCP | 2010-11 seat desk and lobby | players |
| 20031 | TCP | 2010-11 projector relay | players |
| 20040 | UDP | 2010-11 match relay | players |
| 20032 | TCP | 2017-18 desk and lobby | players |
| 20060 | TCP | 2017-18 game server | players in `allow.txt` |
| 20061 | UDP | 2017-18 VS reflect | players |
| 20042 | UDP | 2017-18 match relay | nobody: keep it closed |
| 8443 | TCP | iroh relay (HTTPS) | players |
| 7842 | UDP | iroh relay (QUIC address discovery) | players |

`deploy/linux/nftables.conf` opens exactly these (not 20042). TCP 20003 (match engines) and UDP 20020 stay local.

## 10. Pointing players at your server

The Launcher's lobby asks the servers in the edition's `data\settings.json` `servers` list; without one, the
address typed under "Server address" (if any) and then the default, `lobby.wccf.it`. Each entry is `host[:port]`;
the desk port defaults to 20030 (2010-11) or 20032 (2017-18). For 2017-18 the game server is the same host on TCP
20060.

| Setting | Where | Effect |
|---|---|---|
| `"servers": ["game.example.org"]` | `data\settings.json` | the lobby lists these servers only |
| Server address | the Launcher's online screen | one server, typed in |
| `WCCF_LOBBY=game.example.org[:port]` | environment | replaces the default `lobby.wccf.it` |
| `"vs_relay": "https://relay.example.org:8443"` | `data\settings.json` | the iroh relay for 2017-18 VS |
| `"vs_relay_ca": "C:\\path\\ca.pem"` | `data\settings.json` | trust only this CA for the relay (with `vs_relay` or `WCCF_VS_RELAY`) |
| `WCCF_VS_RELAY=https://relay.example.org:8443` | environment | the relay; wins over `vs_relay` |
| `WCCF_UPDATE_URL=…` | environment | where the Launcher looks for updates |

## 11. Player logs

Servers collect no logs. SAVE LOGS (the panel's SETTINGS, the crash screen, the Launcher's REPORT A PROBLEM and its
log view) writes `forza-wccf-logs-DATE-TIME.zip` to the player's Downloads folder and shows the path; the player sends
the file to whoever asked for it. In the ZIP, the Windows user folder (any `X:\Users\NAME`),
the user name and the PC's name are replaced. Older Launchers that still try to upload get `NO` from the desk
(`REPORT`) or a closed port (TCP 20050, which `forza-server` no longer opens).

## 12. Backups

- 2017-18: `forza-1718-backup.timer` writes `1718/backup/gamesvr-DATE.db.zst` every night (`sqlite3 .backup`, safe while the
  server runs, then zstd; 14 days kept). Copy that folder off the host. Restore: stop `forza-1718`, unpack one backup
  over the database (`zstd -d -f gamesvr-DATE.db.zst -o 1718/data/gamesvr.db`), delete `gamesvr.db-wal` and `-shm`, start.
- 2010-11: `relay/data/` (logs and player uploads). The 2010-11 server keeps no player state of its own; the
  cards and saves live on the players' PCs.
- Keep a copy of `1011/runtime/` and `evidence/runtime.sha256`; the Wine prefix can be made again.

## 13. Updating

1. `sudo sh deploy/linux/precheck.sh`: exit 0 means nobody is connected or in the game. Update only then.
2. Build the new binary, copy it beside the old one as `NAME.new`, keep the old one as `NAME.prev`, then `mv` the
   new one over it.
3. 2017-18: `systemctl restart forza-1718`. 2010-11: `systemctl restart wccf-1011`; after a new `winmm.dll` or
   `win32-helper.exe`, write `evidence/runtime.sha256` again first.
4. Check as at the first start (`status`, `lobby_check.py`). To go back, move `NAME.prev` back and restart.

For the 2010-11 server's own programs (`forza-server`, `wccf-1011.sh`, `projector_relay.py`), `deploy/linux/swap-1011.sh`
does these steps in one go: copy those files, `forza-server.sha256` and `COMMIT` from one build, and the script's
helpers (its header lists them) into one folder, then `sudo FORZA_HOME=/srv/forza-wccf sh swap-1011.sh dry-run`, then
`apply` (it refuses while a 2010-11 PC is connected or seated, keeps the old files, stops and starts `wccf-1011`,
checks the ports and the LOBBY) and, if a check fails, `rollback`.

## 14. Troubleshooting

| Symptom | Look at | Fix |
|---|---|---|
| `start` says a hash differs | `evidence/runtime.sha256` | a file in `runtime/` changed: put the right one back, or write the list again after a deliberate change |
| `refusing cleanup of unowned pid` | `wccf-linux-server status` | Wine lives elsewhere on this distribution: add its paths in `verify_prefix` (`crates/linux-host/src/supervisor.rs`) |
| a match engine exits with 0xC0000417 | `1011/logs/<start>/game.log` | Wine's CRT rejected control's 14-character `Match[Control]` label; the helper shortens it. Check Wine's CRT: `check-crt.exe` copied into `runtime/`, run there with the server's `WINEPREFIX` (PASS) |
| control at a full core while idle | `deploy/linux/cpu.sh`, control's `mxhook_<pid>.log` | `SPIN fix: on` should be there. If the spin fix is suspected in a crash, start with `MXHOOK_SPINFIX=0` in `wccf-1011.service` (`Environment=`); control then uses a full core idle |
| control dies with `FATAL … code=0xc0000005` | control's `mxhook_<pid>.log`: `MSGPARSE guard` and `stack esp+` lines | the guard catches the known parser fault; a stepped-aside fault logs the addresses to report. `MXHOOK_MSGGUARD=0` turns the guard off |
| the service is "active" but control is gone | `wccf-1011.sh status` | the unit is oneshot: `systemctl restart wccf-1011` |
| players get "Network, Error" on the projector | the projector relay's log, `relay/data/logs/projector_relay.txt` | the relay calls control only once a player is in; a projector that stalls 100 s is cut and may reconnect |
| 2017-18 players are refused | `1718/logs/gmsvr.txt` | add their address to `allow.txt` |
| VS falls back to a CPU team | the player's `vslink_log.txt` | the relay URL, its certificate, UDP 20061 and the relay ports |

The server runs the original programs unchanged in memory except for the hook's fixes, and the original protocols
have no authentication. Expose only the ports in section 9.
