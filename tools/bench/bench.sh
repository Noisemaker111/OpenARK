#!/usr/bin/env bash
# The server bench, on every map that is already running, all at once, in about 2.5 min.
# Needs libarkbench.so in the maps (bash tools/bench/bench.sh setup, once; it restarts
# the running maps). Run as a user with sudo:  ssh my-server 'bash bench/bench.sh'
#
# Per map, without restarting anything:
#   empty, ours   idle mode on (the server's own -nitradotest2)
#   empty, stock  idle mode off, as a server runs by default
#   2/10/30 fake players spread over the map (idle mode off, as with real players)
# Columns: frames/s, work per tick (mean, p99), gap between ticks (the most a player's
# input waits for the server), CPU, and memory with and without page merging (KSM).
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
. "$HERE/lib.sh"

if [ "${1:-}" = setup ]; then
  gcc -O2 -fno-omit-frame-pointer -Wall -shared -fPIC -o /tmp/libarkbench.so "$HERE/arkbench.c"
  sudo install -d -o ark -g ark "$D"
  sudo install -o ark -g ark -m 755 /tmp/libarkbench.so "$D/libarkbench.so"
  sudo install -d /etc/systemd/system/ark-map@.service.d
  printf '[Service]\nEnvironment=LD_PRELOAD=%s/libarkbench.so ARK_BENCH=%s/%%i\n' "$D" "$D" | sudo tee /etc/systemd/system/ark-map@.service.d/bench.conf >/dev/null
  sudo systemctl daemon-reload
  sudo -u ark ark restart running
  exit
fi

maps=$(systemctl list-units 'ark-map@*' --state=active --plain --no-legend | sed -E 's/^ark-map@([^.]+)\.service.*/\1/')
[ -n "$maps" ] || { echo "no map is running"; exit 1; }
bench_map() { measure_map "$1"; reset_ctl "$1"; }
measure_map() {
  local m=$1
  [ -f "$D/$m.stats" ] || { echo "$m: no stats file; run: bash bench/bench.sh setup"; return; }
  set_ctl "$m" "idle 1";                        settle "$m" 5 && row "$m" "$m: empty, ours" 10 || return
  set_ctl "$m" "idle 0";                        settle "$m" 5 && row "$m" "$m: empty, stock" 10 || return
  for n in 2 10 30; do
    set_ctl "$m" "idle 0" "$(spots "$m" $n)"; settle "$m" 20 && row "$m" "$m: $n players" 15 || return
  done
}

echo "$(date -u '+%F %H:%M UTC'), maps running: $(echo $maps | tr '\n' ' ')"
echo "$ROW_HEAD"
for m in $maps; do bench_map "$m" > "/tmp/bench-$m.txt" & done
wait
for m in $maps; do cat "/tmp/bench-$m.txt"; done
pss=0; for m in $maps; do p=$(sudo awk '/^Pss:/ {print $2}' /proc/$(systemctl show -p MainPID --value "ark-map@$m")/smaps_rollup); pss=$((pss + p)); done
merged=$(( $(cat /sys/kernel/mm/ksm/pages_sharing) * 4 ))
printf '\nmemory, %d maps: %.1f GB with page merging, %.1f GB without (merging saves %.1f GB)\n' "$(echo $maps | wc -w)" "$(echo "$pss / 1048576" | bc -l)" "$(echo "($pss + $merged) / 1048576" | bc -l)" "$(echo "$merged / 1048576" | bc -l)"
