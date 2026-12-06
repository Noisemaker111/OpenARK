#!/usr/bin/env bash
# The server bench on the VPS: the Windows dedicated server under Wine with our DLL
# (the Linux build has no symbols, so the profiler and fake players need this one).
# Runs a script from tools/bench, saves every result under windows-server/bench/<time>/,
# appends the result lines to windows-server/bench/history.tsv, and prints this run next to
# the previous run of the same stages.
#
#   tools/bench/vps.sh [script] [extra switches...]        default script: server-load
#
# Uses its own ports (7787-7788, 27025, RCON 27030 on localhost) and save folder, so it
# runs next to the live cluster without touching it. Needs /srv/ark/windows-server/server
# (SteamCMD, Windows platform) and /srv/ark/windows-server/d3d11.dll (built on Windows).
set -euo pipefail
REPO="$(cd "$(dirname "$0")/../.." && pwd)"
SCRIPT="${1:-server-load}"; shift || true
EXTRA="$*"
W=/srv/ark/windows-server
BIN="$W/server/ShooterGame/Binaries/Win64"
OUT="$W/bench/$(date -u +%Y%m%d-%H%M%S)-$SCRIPT"
TIMEOUT_MIN="${TIMEOUT_MIN:-25}"
mkdir -p "$OUT"
[ -f "$BIN/ShooterGameServer.exe" ] || { echo "no Windows server in $BIN"; exit 1; }
[ -f "$W/d3d11.dll" ] || { echo "no $W/d3d11.dll"; exit 1; }
[ -f "$BIN/ShooterGameServer.pdb" ] || { echo "no ShooterGameServer.pdb next to the exe"; exit 1; }

made=(d3d11.dll ark-bench.txt ark-bench-results.txt ark-render-server.log)
cleanup() { for f in "${made[@]}"; do rm -f "$BIN/$f"; done; }
trap cleanup EXIT
cleanup
cp "$W/d3d11.dll" "$BIN/"
cp "$REPO/tools/bench/$SCRIPT.txt" "$BIN/ark-bench.txt"

PW="$(head -c 12 /dev/urandom | od -An -tx1 | tr -d ' \n')"
URL="TheIsland?listen?SessionName=arkbench-$PW?ServerPassword=$PW?ServerAdminPassword=$PW?RCONEnabled=True?RCONPort=27030?Port=7787?QueryPort=27025?MaxPlayers=70"
echo "[bench] $SCRIPT $EXTRA"
start=$(date +%s)
(
  cd "$BIN"
  WINEDEBUG=-all WINEDLLOVERRIDES="d3d11=n,b" timeout "${TIMEOUT_MIN}m" \
    xvfb-run -a wine ShooterGameServer.exe "$URL" -server -log -NoBattlEye -AltSaveDirectoryName=ArkBench -arkbench $EXTRA \
    > "$OUT/wine.log" 2>&1
) &
pid=$!
shown=0
while kill -0 $pid 2>/dev/null; do
  sleep 15
  if [ -f "$BIN/ark-render-server.log" ]; then
    n=$(wc -l < "$BIN/ark-render-server.log")
    if [ "$n" -gt "$shown" ]; then tail -n +"$((shown + 1))" "$BIN/ark-render-server.log" | grep '^bench:' | sed 's/^/[bench] /' || true; shown=$n; fi
  fi
done
wait $pid || echo "[bench] server exited with $? (124 = timed out after ${TIMEOUT_MIN} min)"
echo "[bench] took $(( $(date +%s) - start )) s"
cp "$BIN/ark-bench-results.txt" "$BIN/ark-render-server.log" "$OUT/" 2>/dev/null || true
cp "$W/server/ShooterGame/Saved/Logs/ShooterGame.log" "$OUT/" 2>/dev/null || true

H="$W/bench/history.tsv"
prev="$(ls -1d "$W"/bench/*-"$SCRIPT" 2>/dev/null | grep -v "$OUT" | tail -1 || true)"
grep '^result ' "$OUT/ark-bench-results.txt" 2>/dev/null | sed "s|^result |$(basename "$OUT")\t$EXTRA\t|" >> "$H" || true
show() { # name tick_hz tick_ms_mean tick_ms_p99 tick_ms_max cpu_cores ram_mb creatures
  grep '^result ' "$1/ark-bench-results.txt" 2>/dev/null | while read -r line; do
    get() { echo "$line" | grep -o "$1=[^ ]*" | cut -d= -f2; }
    printf "%-12s %7s Hz  mean %6s ms  p99 %7s ms  max %7s ms  %5s cores  %6s MB  %s creatures\n" \
      "$(get name)" "$(get tick_hz)" "$(get tick_ms_mean)" "$(get tick_ms_p99)" "$(get tick_ms_max)" "$(get cpu_cores)" "$(get ram_mb)" "$(get creatures)"
  done
}
echo "== this run ($OUT)"; show "$OUT"
if [ -n "$prev" ]; then echo "== previous ($prev)"; show "$prev"; fi
