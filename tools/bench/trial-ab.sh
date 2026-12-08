#!/usr/bin/env bash
# Per-fix A/B for libarkfix inside one running testmap (same process, same world): N fake
# players at the busy tick rate, then each named set of arkfix_mask bits turned off in turn
# with gdb, every set measured on/off/off/on so a load that drifts within the window (the
# woken dinos settle after a wake) can't pass for a gain.
#   bash tools/bench/trial-ab.sh <testmap> <map> [players] [seconds] [rounds] [wake] -- <name>=<bits> ...
#   e.g. bash tools/bench/trial-ab.sh arch2 TheIsland 30 15 2 wake -- adaptive=22 repop=23 latent=24 all=22,23,24
# Bits are the BIT_* numbers at the top of crates/arkfix/src/lib.rs. A "<name> off" row
# runs with those bits OFF; "<name> on" rows run with every bit on. `wake` arms the census's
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
setmask1() { sudo gdb -q -batch -p "$pid" -ex "set var *(unsigned long*)&arkfix_mask = $1" -ex "print/x *(unsigned long*)&arkfix_mask" 2>&1 | grep -q "= $1"; }
# A gdb attach now and then fails while perf is still letting go of the thread; once more.
setmask() { setmask1 "$1" || setmask1 "$1" || { echo "could not set arkfix_mask in $pid"; exit 1; }; }
mask_without() { # comma-separated bits
  local m=$(( ALL )) b
  for b in ${1//,/ }; do m=$(( m & ~(1 << b) )); done
  printf '0x%x' $(( m & 0xffffffffffffffff ))
}
trap 'setmask $ALL; reset_ctl "$M"' EXIT
set_ctl "$M" "idle 0" "fixes 1" "$(spots "$MAP" "$N")"
settle "$M" 10 || exit 1   # the world wakes around the players
# Wake (no census recording) for one pair of rows; a request made while the last one still
# runs waits for it, so this returns once the new one has been taken.
REQ="/srv/ark/testmaps/$T/state/tick-census.req"
wake() {
  echo "$(( (4 * SECS + 24) * 125 )) wake hold" | sudo -u ark tee "$REQ" >/dev/null
  while [ -e "$REQ" ]; do settle "$M" 1 || exit 1; done
  settle "$M" 8 || exit 1   # past the burst of AI waking up
}
# Each row also counts the game thread's instructions per tick (perf stat on the main
# thread): the work a fix removes, nearly untouched by the VPS's other load, which moves
# CPU ms per tick by +-1.5 ms from row to row.
OUT=$(mktemp -d)
mrow() { # label
  sudo perf stat -x, -e instructions:u -t "$pid" -o "$OUT/stat" 2>/dev/null &
  local line; line=$(row "$M" "$1" "$SECS") || { echo "$line"; exit 1; }
  sudo pkill -INT -f "perf stat .*-o $OUT/stat"; wait
  local insn hz; insn=$(sudo awk -F, '/instructions/ { print $1 }' "$OUT/stat")
  hz=$(echo "${line:26}" | awk '{ print $1 }')
  printf '%s %9.2f\n' "$line" "$(awk -v i="$insn" -v hz="$hz" -v s="$SECS" 'BEGIN { print i / (hz * s) / 1e6 }')"
}
echo "$ROW_HEAD  Minsn/t"
for r in $(seq "$ROUNDS"); do
  for set in "$@"; do
    name=${set%%=*}; bits=${set#*=}
    [ "$WAKE" = wake ] && wake
    for state in on off off on; do
      [ $state = on ] && setmask $ALL || setmask "$(mask_without "$bits")"
      settle "$M" 2 || exit 1
      mrow "r$r $name $state"
    done
  done
done | tee "$OUT/rows"
# Per set: what turning it off costs, mean of its off rows minus mean of its on rows.
echo; echo "turning off      gt_cpu ms/tick   Minsn/tick   (positive = the fix saves this)"
awk '{ k = $2; s = ($3 == "off") ? 1 : -1; n[k] += ($3 == "off"); dg[k] += s * $(NF-2); dm[k] += s * $NF }
     END { for (k in n) if (n[k]) printf "%-16s %+15.2f %+12.2f   (%d rounds)\n", k, dg[k] / n[k], dm[k] / n[k], n[k] / 2 }' "$OUT/rows"
sudo rm -rf "$OUT"
