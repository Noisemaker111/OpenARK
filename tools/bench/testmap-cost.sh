#!/usr/bin/env bash
# One testmap's busy cost, the number every server CPU change is judged by: N fake players
# at its tick rate, then game-thread ms/tick, process CPU, and where the game thread's
# time goes by library (the game, libarkfix, liblivemods, libc, kernel) and by our own
# functions, from perf on the game thread.
#   bash tools/bench/testmap-cost.sh <testmap> <map> [players] [seconds]   default 30, 20
#   e.g. bash tools/bench/testmap-cost.sh arch TheIsland
# OURS=<regex> keeps only our functions whose "lib: name" matches (e.g. OURS=liblivemods).
set -uo pipefail
. "$(dirname "$0")/lib.sh"
T="$1"; MAP="$2"; N="${3:-30}"; SECS="${4:-20}"
M="test-$T"
pid=$(map_pid "$M")
[ -n "$pid" ] && [ "$pid" != 0 ] || { echo "testmap $T isn't running"; exit 1; }
trap 'reset_ctl "$M"' EXIT
set_ctl "$M" "idle 0" "fixes 1" "$(spots "$MAP" "$N")"
settle "$M" 10 || exit 1   # the world wakes around the players
out=$(mktemp -d)
# perf samples the same seconds the row measures, and stops when the row does.
sudo perf record -q -F 1999 -g --call-graph fp -e cpu-clock -t "$pid" -o "$out/perf.data" 2>/dev/null &
echo "$ROW_HEAD"
row "$M" "$T $N players" "$SECS"; ok=$?
sudo pkill -INT -f "perf record .*-o $out/perf.data"; wait
[ $ok = 0 ] || exit 1
echo; echo "game thread by library (self):"
sudo perf report -i "$out/perf.data" --no-children --sort dso --stdio 2>/dev/null | grep -E '^ +[0-9]' | head -12
# Hot-swapped libraries run from deleted /tmp copies, so perf can't name them: copy each
# out of the process's own mapping and name the addresses with oursyms.mjs.
sudo cat "/proc/$pid/maps" > "$out/maps"
awk '$6 ~ /arkfix|livemods/ && $3 == "00000000" { print $1, $6 }' "$out/maps" | sort -u -k2,2 | while read -r range path; do
  mkdir -p "$out/sym$(dirname "$path")"
  sudo cat "/proc/$pid/map_files/$range" > "$out/sym$path"
done
sudo perf script -i "$out/perf.data" -F ip 2>/dev/null > "$out/stacks"
node "$(dirname "$0")/oursyms.mjs" "$out/maps" "$out/sym" "$out/stacks" 25 "${OURS:-}"
sudo rm -rf "$out"
