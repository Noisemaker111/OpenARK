#!/usr/bin/env bash
# Proves a tick rate leaves the game's clocks alone: for each rate, how far world time and
# the in-game day advance per real second, with N fake players. Same numbers = same game.
#   bash tools/bench/same-game.sh [map] [players] [rates...]   default TheIsland 30, 30 120
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
M="${1:-TheIsland}"; N="${2:-30}"; shift 2 2>/dev/null; RATES=("$@"); [ ${#RATES[@]} -eq 0 ] && RATES=(30 120)
D=/srv/ark/bench
declare -A SCALE=([TheIsland]=8000 [Ragnarok]=13100 [Aberration_P]=8000 [Extinction]=6850 [Genesis]=10500 [Gen2]=14500)
spots=$(awk -v n="$N" -v s="${SCALE[$M]:-8000}" 'BEGIN { srand(7); for (i = 0; i < n; i++) printf "player %.0f %.0f 0\n", (20 + rand() * 60 - 50) * s, (20 + rand() * 60 - 50) * s }')
pid=$(systemctl show -p MainPID --value "ark-map@$M")
clock() { echo "$(date +%s.%N) $(sudo python3 "$HERE/gametime.py" "$M")"; }
printf '%-6s %10s %16s %18s\n' rate ticks/s "world s per s" "game-day s per s"
for r in "${RATES[@]}"; do
  printf '%s\n' "idle 0" "tickrate $r" "$spots" | sudo -u ark tee "$D/$M.ctl" >/dev/null
  sleep 10
  a=$(clock); t0=$(date +%s); sleep 30; b=$(clock)
  hz=$(awk -v t0="$t0" '$1 > t0 { n++; f += $2 } END { printf "%.1f", f / n }' "$D/$M.stats")
  echo "$a $b" | awk -v r="$r" -v hz="$hz" '{ dt = $5 - $1; printf "%-6s %10s %16.4f %18.4f\n", r, hz, ($6 - $2) / dt, ($8 - $4 + ($7 - $3) * 86400) / dt }'
done
echo "idle $(tr '\0' ' ' < /proc/$pid/cmdline | grep -c nitradotest2)" | sudo -u ark tee "$D/$M.ctl" >/dev/null
