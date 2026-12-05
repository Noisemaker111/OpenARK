#!/usr/bin/env bash
# What libarkfix's fixes buy, on one running map with N fake players at its tick rate:
# fixes off, on, off, on (alternating, so drift can't pass for a gain).
#   bash tools/bench/fixes-ab.sh [map] [players]     default TheIsland 30
set -uo pipefail
M="${1:-TheIsland}"; N="${2:-30}"
D=/srv/ark/bench
declare -A SCALE=([TheIsland]=8000 [Ragnarok]=13100 [Aberration_P]=8000 [Extinction]=6850 [Genesis]=10500 [Gen2]=14500)
pid=$(systemctl show -p MainPID --value "ark-map@$M")
spots=$(awk -v n="$N" -v s="${SCALE[$M]:-8000}" 'BEGIN { srand(7); for (i = 0; i < n; i++) printf "player %.0f %.0f 0\n", (20 + rand() * 60 - 50) * s, (20 + rand() * 60 - 50) * s }')
set_ctl() { printf '%s\n' "idle 0" "fixes $1" "$spots" | sudo -u ark tee "$D/$M.ctl" >/dev/null; }
set_ctl 1; sleep 30
printf '%-6s %8s %8s %8s %8s %8s %6s\n' fixes ticks/s "gt_cpu" "work ms" "p99 ms" "gap ms" CPU
for f in 0 1 0 1; do
  set_ctl $f; sleep 5
  t0=$(date +%s); c0=$(awk '{print $14 + $15}' /proc/$pid/stat); sleep 20; c1=$(awk '{print $14 + $15}' /proc/$pid/stat)
  awk -v t0="$t0" -v fx="$([ $f = 1 ] && echo on || echo off)" -v cpu="$(( (c1 - c0) * 100 / $(getconf CLK_TCK) / 20 ))" '$1 > t0 { n++; f += $2; w += $3 * $2; if ($4 > p) p = $4; g += $6 * $2; c += $10 * $2 }
    END { printf "%-6s %8.1f %8.2f %8.2f %8.1f %8.2f %5d%%\n", fx, f / n, c / f / 1000, w / f / 1000, p / 1000, g / f / 1000, cpu }' "$D/$M.stats"
done
printf '%s\n' "idle $(tr '\0' ' ' < /proc/$pid/cmdline | grep -c nitradotest2)" "fixes 1" | sudo -u ark tee "$D/$M.ctl" >/dev/null
