#!/usr/bin/env bash
# Per-fix A/B for libarkfix inside one running testmap (same process, same world): N fake
# players at the busy tick rate, then each named set of arkfix_mask bits turned off in turn
# with gdb, every set measured between two "none off" rows so drift can't pass for a gain.
#   bash tools/bench/trial-ab.sh <testmap> <map> [players] [seconds] [rounds] [wake] -- <name>=<bits> ...
#   e.g. bash tools/bench/trial-ab.sh arch2 TheIsland 30 15 2 wake -- adaptive=22 repop=23 latent=24 all=22,23,24
# Bits are the BIT_* numbers at the top of crates/arkfix/src/lib.rs. A row named "<name>"
# runs with those bits OFF; "none off" rows run with every bit on. `wake` arms the census's
# wake mode each round (every actor within 240 m of a fake player kept out of stasis, as 30
# real players would), the active-dino load of docs/PERF.md Step 1. The testmap must run
# with ARKFIX_TRIALS naming any trial bit being measured, or the bit is off in both rows.
set -uo pipefail
. "$(dirname "$0")/lib.sh"
T="$1"; MAP="$2"; N="${3:-30}"; SECS="${4:-15}"; ROUNDS="${5:-2}"; WAKE="${6:-}"
shift $(( $# < 6 ? $# : 6 )); [ "${1:-}" = "--" ] && shift
M="test-$T"
pid=$(map_pid "$M")
[ -n "$pid" ] && [ "$pid" != 0 ] || { echo "testmap $T isn't running"; exit 1; }
ALL=0xffffffffffffffff
setmask() { sudo gdb -q -batch -p "$pid" -ex "set var *(unsigned long*)&arkfix_mask = $1" -ex "print/x *(unsigned long*)&arkfix_mask" 2>&1 | grep -q "= $1" || { echo "could not set arkfix_mask in $pid"; exit 1; }; }
mask_without() { # comma-separated bits
  local m=$(( ALL )) b
  for b in ${1//,/ }; do m=$(( m & ~(1 << b) )); done
  printf '0x%x' $(( m & 0xffffffffffffffff ))
}
trap 'setmask $ALL; reset_ctl "$M"' EXIT
set_ctl "$M" "idle 0" "fixes 1" "$(spots "$MAP" "$N")"
settle "$M" 10 || exit 1   # the world wakes around the players
echo "$ROW_HEAD"
# Wake (no census recording) for one pair of rows; a request made while the last one still
# runs waits for it, so this returns once the new one has been taken.
REQ="/srv/ark/testmaps/$T/state/tick-census.req"
wake() {
  echo "$(( (2 * SECS + 8) * 125 )) wake hold" | sudo -u ark tee "$REQ" >/dev/null
  while [ -e "$REQ" ]; do settle "$M" 1 || exit 1; done
}
for r in $(seq "$ROUNDS"); do
  for set in "$@"; do
    name=${set%%=*}; bits=${set#*=}
    [ "$WAKE" = wake ] && wake
    setmask $ALL; settle "$M" 2 || exit 1
    row "$M" "r$r none off" "$SECS" || exit 1
    setmask "$(mask_without "$bits")"; settle "$M" 2 || exit 1
    row "$M" "r$r $name off" "$SECS" || exit 1
  done
done
