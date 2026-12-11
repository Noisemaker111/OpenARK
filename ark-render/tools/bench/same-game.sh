#!/usr/bin/env bash
# Proves a tick rate leaves the game's clocks alone: for each rate, how far world time and
# the in-game day advance per real second, with N fake players. Same numbers = same game.
#   bash tools/bench/same-game.sh [map] [players] [rates...]   default TheIsland 30, 30 120
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
. "$HERE/lib.sh"
M="${1:-TheIsland}"; N="${2:-30}"; shift 2 2>/dev/null; RATES=("$@"); [ ${#RATES[@]} -eq 0 ] && RATES=(30 120)
trap 'reset_ctl "$M"' EXIT
clock() { echo "$(date +%s.%N) $(sudo python3 "$HERE/gametime.py" "$M")"; }
printf '%-6s %10s %16s %18s\n' rate ticks/s "world s per s" "game-day s per s"
for r in "${RATES[@]}"; do
  set_ctl "$M" "idle 0" "tickrate $r" "$(spots "$M" "$N")"
  settle "$M" 10 || exit 1
  a=$(clock); lines=$(next_stats "$M" 30) || exit 1; b=$(clock)
  hz=$(printf '%s\n' "$lines" | awk '{ n++; f += $2 } END { printf "%.1f", f / n }')
  echo "$a $b" | awk -v r="$r" -v hz="$hz" '{ dt = $5 - $1; printf "%-6s %10s %16.4f %18.4f\n", r, hz, ($6 - $2) / dt, ($8 - $4 + ($7 - $3) * 86400) / dt }'
done
