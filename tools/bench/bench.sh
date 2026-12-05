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
D=/srv/ark/bench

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
# Map units per degree of latitude/longitude, to spread fake players over each map's land.
declare -A SCALE=([TheIsland]=8000 [Ragnarok]=13100 [Aberration_P]=8000 [Extinction]=6850 [Genesis]=10500 [Gen2]=14500)

bench_map() {
  local m=$1 pid; pid=$(systemctl show -p MainPID --value "ark-map@$m")
  local ctl=$D/$m.ctl stats=$D/$m.stats scale=${SCALE[$m]:-8000}
  [ -f "$stats" ] || { echo "$m: no stats file; run: bash bench/bench.sh setup"; return; }
  set_ctl() { printf '%s\n' "$@" | sudo -u ark tee "$ctl" >/dev/null; }
  spots() { awk -v n="$1" -v s="$scale" 'BEGIN { srand(7); for (i = 0; i < n; i++) printf "player %.0f %.0f 0\n", (20 + rand() * 60 - 50) * s, (20 + rand() * 60 - 50) * s }'; }
  measure() { # label settle seconds
    sleep "$2"
    local t0 c0 c1; t0=$(date +%s); c0=$(awk '{print $14 + $15}' /proc/$pid/stat)
    sleep "$3"
    c1=$(awk '{print $14 + $15}' /proc/$pid/stat)
    awk -v t0="$t0" -v l="$1" -v m="$m" -v cpu="$(( (c1 - c0) * 100 / $(getconf CLK_TCK) / $3 ))" '$1 > t0 {
        n++; f += $2; w += $3 * $2; if ($4 > p) p = $4; g += $6 * $2 }
      END { if (!n || !f) { printf "%-13s %-16s no ticks\n", m, l; exit }
        printf "%-13s %-16s %6.1f %8.1f %8.1f %8.1f %5d%%\n", m, l, f / n, w / f / 1000, p / 1000, g / f / 1000, cpu }' "$stats"
  }
  set_ctl "idle 1";                       measure "empty, ours" 5 10
  set_ctl "idle 0";                       measure "empty, stock" 5 10
  for n in 2 10 30; do set_ctl "idle 0" "$(spots $n)"; measure "$n players" 20 15; done
  # Back to how the panel started it.
  set_ctl "idle $(tr '\0' ' ' < /proc/$pid/cmdline | grep -c nitradotest2)"
}

echo "$(date -u '+%F %H:%M UTC'), maps running: $(echo $maps | tr '\n' ' ')"
printf '%-13s %-16s %6s %8s %8s %8s %6s\n' map setup frames/s "work ms" "p99 ms" "gap ms" CPU
for m in $maps; do bench_map "$m" > "/tmp/bench-$m.txt" & done
wait
for m in $maps; do cat "/tmp/bench-$m.txt"; done
pss=0; for m in $maps; do p=$(sudo awk '/^Pss:/ {print $2}' /proc/$(systemctl show -p MainPID --value "ark-map@$m")/smaps_rollup); pss=$((pss + p)); done
merged=$(( $(cat /sys/kernel/mm/ksm/pages_sharing) * 4 ))
printf '\nmemory, %d maps: %.1f GB with page merging, %.1f GB without (merging saves %.1f GB)\n' "$(echo $maps | wc -w)" "$(echo "$pss / 1048576" | bc -l)" "$(echo "($pss + $merged) / 1048576" | bc -l)" "$(echo "$merged / 1048576" | bc -l)"
