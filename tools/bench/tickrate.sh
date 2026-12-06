#!/usr/bin/env bash
# What a higher busy tick rate costs, live on one running map with N fake players:
#   bash tools/bench/tickrate.sh [map] [players] [rates...]   default TheIsland 30, 30 60 120
# Columns (lib.sh's row): ticks/s reached, work per tick, gap between ticks (the most a
# player's shot or move waits for the server), game-thread CPU, process CPU.
set -uo pipefail
. "$(dirname "$0")/lib.sh"
M="${1:-TheIsland}"; N="${2:-30}"; shift 2 2>/dev/null; RATES=("$@"); [ ${#RATES[@]} -eq 0 ] && RATES=(30 60 120)
trap 'reset_ctl "$M"' EXIT
set_ctl "$M" "idle 0" "$(spots "$M" "$N")"
settle "$M" 30 || exit 1   # the world wakes around the players
echo "$ROW_HEAD"
for r in "${RATES[@]}"; do
  set_ctl "$M" "idle 0" "tickrate $r" "$(spots "$M" "$N")"
  settle "$M" 8 || exit 1
  row "$M" "rate $r" 15 || exit 1
done
