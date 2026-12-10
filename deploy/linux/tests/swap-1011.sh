#!/bin/sh
# swap-1011.sh apply against fakes (systemctl, ss, sudo, install, python3, date, journalctl, mv) in a temp FORZA_HOME.
# No root, no server: run as `sh deploy/linux/tests/swap-1011.sh` (CI lint job). Exits 1 when a case fails.
# shellcheck disable=SC2016,SC2034,SC2294 # the fakes and checks expand later, on purpose; rc is read by eval
set -eu
src=$(cd "$(dirname "$0")/.." && pwd)
T=$(mktemp -d); trap 'rm -rf "$T"' EXIT
fail=0

setup() {  # fresh upload folder $T/up, home $T/home, fake bin $T/bin
  rm -rf "${T:?}/up" "${T:?}/home" "${T:?}/bin"; mkdir -p "$T/up" "$T/home/relay" "$T/bin"
  cp "$src/swap-1011.sh" "$src/wccf-1011.sh" "$T/up/"
  : > "$T/up/lobby_check.py"; : > "$T/up/smoke.py"; echo 'print(1)' > "$T/up/projector_relay.py"
  echo 'echo "log: /x/game.log; player seats: none"' > "$T/up/precheck.sh"
  printf '#!/bin/sh\necho forza-server new\n' > "$T/up/forza-server"; chmod +x "$T/up/forza-server"
  (cd "$T/up" && sha256sum forza-server > forza-server.sha256); echo "abc main" > "$T/up/COMMIT"
  for f in forza-server projector_relay.py; do echo old > "$T/home/relay/$f"; done; echo old > "$T/home/wccf-1011.sh"
  w() { printf '#!/bin/sh\n%s\n' "$2" > "$T/bin/$1"; chmod +x "$T/bin/$1"; }
  w systemctl 'echo "$*" >> "'"$T"'/calls"; case $1 in stop) echo inactive > "'"$T"'/state";; start) echo active > "'"$T"'/state";;
is-active) [ "$(cat "'"$T"'/state" 2>/dev/null)" = active ];; esac'
  w ss 'case "$*" in -Htn) exit "${FAKE_SS_RC:-0}";; -Hl*) [ -n "${FAKE_HELD-1}" ] && echo "\"forza-server\" \"python3\" \"control_Release\"";; esac; exit 0'
  w sudo 'shift 2; exec "$@"'
  w install 'a=""; for x in "$@"; do case $x in root|wccf|-o|-g) ;; *) a="$a $x";; esac; done; exec /usr/bin/install $a'
  w python3 'exit 0'
  w journalctl 'exit 0'
  w date 'exec /bin/date -d "${FAKE_NOW:-12:00}" "$@"'
  w mv '[ -z "${FAKE_MV_FAIL:-}" ] || exit 1; exec /bin/mv "$@"'
  echo active > "$T/state"; : > "$T/calls"
}

run() { PATH="$T/bin:$PATH" FORZA_HOME="$T/home" sh "$T/up/swap-1011.sh" apply > "$T/out" 2>&1; }
check() {  # check NAME COND...: COND is a shell test on the outcome
  name=$1; shift
  if eval "$@"; then echo "ok   $name"; else echo "FAIL $name"; sed 's/^/     /' "$T/out"; fail=1; fi
}

setup; rc=0; run || rc=$?
check "apply passes and logs the installed hash" '[ $rc = 0 ] && grep -q "new" "$T/home/relay/forza-server" && grep -q "$(sha256sum < "$T/up/forza-server" | cut -c1-64)" "$T/home/deploy-1011.log"'

setup; echo "0000  forza-server" > "$T/up/forza-server.sha256"; rc=0; run || rc=$?
check "stale forza-server.sha256 stops before the stop" '[ $rc != 0 ] && ! grep -q stop "$T/calls"'

setup; echo 'if then' >> "$T/up/wccf-1011.sh"; rc=0; run || rc=$?
check "wccf-1011.sh syntax error stops before the stop" '[ $rc != 0 ] && ! grep -q stop "$T/calls"'

setup; rc=0; FAKE_NOW=05:05 run || rc=$?
check "05:05 fails the gate (05:00 restart, minute passes)" '[ $rc != 0 ] && ! grep -q stop "$T/calls"'

setup; rc=0; FAKE_SS_RC=1 run || rc=$?
check "ss failing fails the gate" '[ $rc != 0 ] && ! grep -q stop "$T/calls"'

setup; rc=0; FAKE_MV_FAIL=1 run || rc=$?
check "a failed install still starts the unit" '[ $rc != 0 ] && [ "$(tail -n 1 "$T/calls")" = "start wccf-1011" ]'

setup; rc=0; FAKE_HELD='' run || rc=$?
check "VERIFY FAILED: not logged as applied, rollback carries FORZA_HOME" \
  '[ $rc != 0 ] && grep -q "abc main VERIFY FAILED" "$T/home/deploy-1011.log" && grep -q "FORZA_HOME=$T/home sh" "$T/out"'

exit $fail
