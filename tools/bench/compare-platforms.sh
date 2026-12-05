#!/usr/bin/env bash
# Empty-server cost of the Windows server build under Wine, next to the live Linux
# server measured over the same minute. Decides whether the live server can move to
# the Windows build (the one with a PDB, where the profiler and our DLL work).
#
# Each server runs as its own systemd user unit, and CPU and memory come from the
# unit's cgroup: everything it started (under Wine: the game, its loader, wineserver)
# counts, and nothing else does.
#
#   systemd-run --user --unit=ark-compare bash tools/bench/compare-platforms.sh > ~/arkwin/compare.txt
set -uo pipefail
REPO="$(cd "$(dirname "$0")/../.." && pwd)"
BIN="$HOME/arkwin/server/ShooterGame/Binaries/Win64"
PW="$(head -c 12 /dev/urandom | od -An -tx1 | tr -d ' \n')"
cg() { echo "/sys/fs/cgroup$(systemctl --user show -p ControlGroup --value "$1")"; }
cpu_us() { awk '/^usage_usec/{print $2}' "$(cg "$1")/cpu.stat"; }
anon_mb() { awk '/^anon /{print int($2/1048576)}' "$(cg "$1")/memory.stat"; }

for mode in default -nitradotest2; do
  extra=""; [ "$mode" = default ] || extra="$mode"
  t0=$(date +%s)
  systemd-run --user --unit=ark-cmp --collect -q bash -c \
    "cd '$BIN' && WINEDEBUG=-all exec wine ShooterGameServer.exe 'TheIsland?listen?SessionName=arkbench-$PW?ServerPassword=$PW?ServerAdminPassword=$PW?RCONEnabled=True?RCONPort=27030?Port=7787?QueryPort=27025' -server -log -NoBattlEye -AltSaveDirectoryName=ArkBench $extra"
  until python3 "$REPO/tools/bench/rcon.py" 27030 "$PW" ListPlayers > /dev/null 2>&1; do
    sleep 5
    [ $(( $(date +%s) - t0 )) -gt 1500 ] && { echo "$mode: not online after 25 min"; break; }
  done
  online=$(( $(date +%s) - t0 ))
  sleep 30
  a=$(cpu_us ark-cmp); l=$(cpu_us ark-server)
  sleep 60
  b=$(cpu_us ark-cmp); m=$(cpu_us ark-server)
  echo "windows+wine $mode: online after ${online} s, $(( (b - a) / 600000 ))% of a core, $(anon_mb ark-cmp) MB"
  echo "linux live, same minute: $(( (m - l) / 600000 ))% of a core, $(anon_mb ark-server) MB"
  python3 "$REPO/tools/bench/rcon.py" 27030 "$PW" DoExit > /dev/null 2>&1
  for _ in $(seq 60); do systemctl --user is-active --quiet ark-cmp || break; sleep 2; done
  systemctl --user stop ark-cmp 2>/dev/null
done
echo done
