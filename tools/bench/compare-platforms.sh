#!/usr/bin/env bash
# Empty-server cost of the Windows server build under Wine, next to the live Linux
# server measured over the same minute. Decides whether the live server can move to
# the Windows build (the one with a PDB, where the profiler and our DLL work).
#
#   tools/bench/compare-platforms.sh > ~/arkwin/compare.txt    (run as a background job)
set -uo pipefail
REPO="$(cd "$(dirname "$0")/../.." && pwd)"
BIN="$HOME/arkwin/server/ShooterGame/Binaries/Win64"
PW="$(head -c 12 /dev/urandom | od -An -tx1 | tr -d ' \n')"
ticks() { awk '{print $14+$15}' "/proc/$1/stat" 2>/dev/null || echo 0; }
rss() { awk '/VmRSS/{print int($2/1024)}' "/proc/$1/status" 2>/dev/null || echo 0; }
live_pid() { systemctl --user show -p MainPID --value ark-server; }

for mode in default -nitradotest2; do
  extra=""; [ "$mode" = default ] || extra="$mode"
  t0=$(date +%s)
  (cd "$BIN" && WINEDEBUG=-all exec wine ShooterGameServer.exe \
    "TheIsland?listen?SessionName=arkbench-$PW?ServerPassword=$PW?ServerAdminPassword=$PW?RCONEnabled=True?RCONPort=27030?Port=7787?QueryPort=27025" \
    -server -log -NoBattlEye -AltSaveDirectoryName=ArkBench $extra > /dev/null 2>&1) &
  until python3 "$REPO/tools/bench/rcon.py" 27030 "$PW" ListPlayers > /dev/null 2>&1; do
    sleep 5
    [ $(( $(date +%s) - t0 )) -gt 1200 ] && { echo "$mode: not online after 20 min"; break; }
  done
  online=$(( $(date +%s) - t0 ))
  sleep 30
  pid=$(pgrep -f 'Win64\\ShooterGameServer.exe' | head -1)
  ws=$(pgrep -x wineserver | head -1)
  live=$(live_pid)
  a=$(( $(ticks "$pid") + $(ticks "$ws") )); l=$(ticks "$live")
  sleep 60
  b=$(( $(ticks "$pid") + $(ticks "$ws") )); m=$(ticks "$live")
  echo "windows+wine $mode: online after ${online} s, $(( (b - a) * 100 / 6000 ))% of a core (server + wineserver), $(rss "$pid") MB"
  echo "linux live (same minute, its own settings): $(( (m - l) * 100 / 6000 ))% of a core, $(rss "$live") MB"
  python3 "$REPO/tools/bench/rcon.py" 27030 "$PW" DoExit > /dev/null 2>&1
  for _ in $(seq 60); do pgrep -f 'Win64\\ShooterGameServer.exe' > /dev/null || break; sleep 2; done
  pkill -f 'Win64\\ShooterGameServer.exe'; sleep 3; pkill -9 -f 'Win64\\ShooterGameServer.exe'
done
echo done
