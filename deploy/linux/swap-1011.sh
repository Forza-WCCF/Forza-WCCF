#!/bin/sh
# Update the 2010-11 server's own programs: forza-server (seat desk TCP 20030 and match relay UDP 20040, run as
# `--edition 2010-11 all`), wccf-1011.sh and projector_relay.py (TCP 20031). The Wine supervisor, runtime/ and the
# server hook stay as they are. Run as root from an upload folder holding, all from one commit: forza-server,
# forza-server.sha256, COMMIT, and from the repo swap-1011.sh, wccf-1011.sh, precheck.sh, smoke.py, lobby_check.py
# (deploy/linux) and projector_relay.py (crates/server/python).
#   sudo sh swap-1011.sh dry-run    hashes, --version, smoke.py on loopback ports with the uploaded files
#   sudo sh swap-1011.sh gate       the gate alone (read-only)
#   sudo sh swap-1011.sh apply      gate, trial, backups, gate again, stop wccf-1011, install, start, verify
#   sudo sh swap-1011.sh verify     live checks only
#   sudo sh swap-1011.sh rollback   the files from the last apply back, stop, start, verify
# verify and rollback also run from the copy apply keeps: sudo FORZA_HOME=<home> sh <home>/backup-1011/swap-1011.sh rollback
# The gate: no remote TCP peer on 20002, 20030 or 20031, control's game.log read with no player seat, the minute not
# :50-:59, the time not 04:40-05:10 (wccf-1011-restart.timer restarts the unit at 05:00). 2017-18 peers do not block it: wccf-1011 shares nothing with forza-1718.
# FORZA_HOME: the server's home (default /srv/wccf, the layout on the project's own server).
set -eu
cd "$(dirname "$0")"
K=$(pwd); H=${FORZA_HOME:-/srv/wccf}; D=$H/relay; B=$H/backup-1011; LAST=$B/LAST-SWAP; LOG=$H/deploy-1011.log
TAG=pre-$(date +%Y%m%d-%H%M); mode=${1:-dry-run}
FILES="forza-server wccf-1011.sh projector_relay.py"

dst() { if [ "$1" = wccf-1011.sh ]; then echo "$H/$1"; else echo "$D/$1"; fi; }

gate() {
  ok=0; pre=$(FORZA_HOME=$H sh "$K/precheck.sh" 2>&1) || true
  printf '%s\n' "$pre" | sed -n '/== seats/,/== services/p'
  ss -Htn >/dev/null 2>&1 || { echo "FAIL ss does not run"; ok=1; }
  p=$(ss -Htn state established '( sport = :20002 or sport = :20030 or sport = :20031 )' | awk '{print $3, $4}' |
      grep -v -E '(^| )(127\.0\.0\.1|\[::1\]|\[::ffff:127\.0\.0\.1\]):' || true)
  if [ -z "$p" ]; then echo "PASS no remote peer on 20002/20030/20031"; else echo "$p"; echo "FAIL a 2010-11 PC is connected"; ok=1; fi
  if printf '%s\n' "$pre" | grep -qE '^log: [^ ]+/game\.log; player seats: none$'; then echo "PASS game.log: no player seat"
  else echo "FAIL game.log unread or a player seat"; ok=1; fi
  m=$(date +%M)
  if [ "$m" -lt 50 ]; then echo "PASS minute :$m"; else echo "FAIL minute :$m is in :50-:59"; ok=1; fi
  hm=$(date +%H%M)
  if [ "$hm" -lt 440 ] || [ "$hm" -gt 510 ]; then echo "PASS time $hm"; else echo "FAIL time $hm is near the 05:00 restart"; ok=1; fi
  return $ok
}

trial() {
  # explicit returns: set -e is off inside a function called as `trial || ...`
  sha256sum -c forza-server.sha256 || return 1
  sudo -u wccf ./forza-server --version || return 1  # never run the upload as root
  bash -n wccf-1011.sh || return 1
  grep -q -- '--edition 2010-11 all' wccf-1011.sh || { echo "FAIL wccf-1011.sh does not run forza-server all"; return 1; }
  sudo -u wccf python3 -I smoke.py "$K/forza-server" "$K/projector_relay.py"
}

held() {  # held PROTO PORT PROGRAM: PROGRAM listens on PORT
  if ss -Hl"$1"np "sport = :$2" | grep -q "\"$3\""; then echo "PASS $1 $2 $3"; else echo "FAIL $1 $2 not held by $3"; return 1; fi
}

verify() {
  ok=0; systemctl is-active wccf-1011 || ok=1
  relay=python3  # a rollback to the old script brings the Python match relay back
  grep -q -- '--edition 2010-11 all' "$H/wccf-1011.sh" && relay=forza-server
  held t 20030 forza-server || ok=1; held u 20040 "$relay" || ok=1
  held t 20031 python3 || ok=1; held t 20002 control_Release || ok=1
  python3 -I "$K/lobby_check.py" 127.0.0.1:20030 2010-11 || ok=1
  tail -n 2 "$D/data/logs/seat_broker.txt" "$D/data/logs/match_relay.txt" "$D/data/logs/projector_relay.txt" 2>&1 || true
  journalctl -u wccf-1011 --since -5min --no-pager | tail -n 8
  sha256sum "$D/forza-server" "$H/wccf-1011.sh" "$D/projector_relay.py" 2>&1 || true
  return $ok
}

case "$mode" in
dry-run) trial ;;
gate) gate ;;
apply)
  gate || { echo "STOP: gate"; exit 1; }
  trial || { echo "STOP: trial"; exit 1; }
  install -d -m 700 "$B" "$B/$TAG"
  for f in $FILES; do
    t=$(dst "$f"); if [ -e "$t" ]; then cp -p "$t" "$B/$TAG/$f"; else : > "$B/$TAG/$f.absent"; fi
  done
  cp swap-1011.sh lobby_check.py "$B/"
  for f in $FILES; do  # staged beside the live files first: a failed copy stops here, with the server untouched
    m=644; [ "$f" = projector_relay.py ] || m=755
    install -m "$m" -o root -g wccf "$f" "$(dst "$f").new"
  done
  gate || { for f in $FILES; do rm -f "$(dst "$f").new"; done; echo "STOP: gate (nothing changed)"; exit 1; }  # the trial took a while
  echo "$TAG" > "$LAST"
  # stop before the install: ExecStop runs the wccf-1011.sh on disk, and only the old one knows its services' pid files
  # a dropped ssh, Ctrl-C or a failed mv from here on still starts the unit (with whatever files are in place)
  trap 'systemctl is-active -q wccf-1011 || systemctl start wccf-1011' EXIT; trap 'exit 1' HUP INT TERM
  systemctl stop wccf-1011 || { echo "STOP: systemctl stop failed, nothing installed: systemctl status wccf-1011"; exit 1; }
  for f in $FILES; do t=$(dst "$f"); mv -f "$t.new" "$t"; done
  systemctl start wccf-1011 || echo "START FAILED"
  trap - EXIT HUP INT TERM
  sleep 2
  if verify; then r=$(sha256sum < "$D/forza-server" | cut -c1-64)
  else r="VERIFY FAILED"; echo "VERIFY FAILED - roll back: sudo FORZA_HOME=$H sh $B/swap-1011.sh rollback"; fi
  echo "$(date '+%F %T') $(cat COMMIT) $r backup $TAG" | tee -a "$LOG"
  [ "$r" != "VERIFY FAILED" ]
  ;;
verify) verify ;;
rollback)
  T=$(cat "$LAST"); [ -d "$B/$T" ] || { echo "no backup $B/$T"; exit 1; }
  systemctl stop wccf-1011 || echo "WARNING: stop failed; a service may still hold its port"
  for f in $FILES; do
    t=$(dst "$f")
    if [ -e "$B/$T/$f.absent" ]; then rm -f "$t"; else cp -p "$B/$T/$f" "$t.new"; mv -f "$t.new" "$t"; fi
  done
  systemctl start wccf-1011 || echo "START FAILED"
  sleep 2; verify || echo "VERIFY FAILED after the rollback"
  echo "$(date '+%F %T') rollback to $T" | tee -a "$LOG"
  ;;
*) echo "usage: $0 dry-run|gate|apply|verify|rollback"; exit 2 ;;
esac
