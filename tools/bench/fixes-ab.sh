#!/usr/bin/env bash
# What libarkfix's fixes buy, on one running map with N fake players at its tick rate:
# fixes off, on, off, on (alternating, so drift can't pass for a gain).
#   bash tools/bench/fixes-ab.sh [map] [players]     default TheIsland 30
set -uo pipefail
. "$(dirname "$0")/lib.sh"
M="${1:-TheIsland}"; N="${2:-30}"
trap 'reset_ctl "$M"; echo "fixes 1" | sudo -u ark tee -a "$D/$M.ctl" >/dev/null' EXIT
set_ctl "$M" "idle 0" "fixes 1" "$(spots "$M" "$N")"
settle "$M" 30 || exit 1   # the world wakes around the players
echo "$ROW_HEAD"
for f in 0 1 0 1; do
  set_ctl "$M" "idle 0" "fixes $f" "$(spots "$M" "$N")"
  settle "$M" 5 || exit 1
  row "$M" "fixes $([ $f = 1 ] && echo on || echo off)" 20 || exit 1
done
