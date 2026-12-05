#!/usr/bin/env bash
# What a higher busy tick rate costs, live on one running map with N fake players:
#   bash tools/bench/tickrate.sh [map] [players] [rates...]   default TheIsland 30, 30 60 120
# Columns: ticks/s reached, work per tick, gap between ticks (the most a player's shot or
# move waits for the server), CPU.
set -uo pipefail
M="${1:-TheIsland}"; N="${2:-30}"; shift 2 2>/dev/null; RATES=("$@"); [ ${#RATES[@]} -eq 0 ] && RATES=(30 60 120)
D=/srv/ark/bench
declare -A SCALE=([TheIsland]=8000 [Ragnarok]=13100 [Aberration_P]=8000 [Extinction]=6850 [Genesis]=10500 [Gen2]=14500)
pid=$(systemctl show -p MainPID --value "ark-map@$M")
spots=$(awk -v n="$N" -v s="${SCALE[$M]:-8000}" 'BEGIN { srand(7); for (i = 0; i < n; i++) printf "player %.0f %.0f 0\n", (20 + rand() * 60 - 50) * s, (20 + rand() * 60 - 50) * s }')
printf '%s\n' "idle 0" "$spots" | sudo -u ark tee "$D/$M.ctl" >/dev/null
sleep 30
printf '%-8s %8s %8s %8s %8s %6s\n' rate ticks/s "work ms" "p99 ms" "gap ms" CPU
for r in "${RATES[@]}"; do
  printf '%s\n' "idle 0" "tickrate $r" "$spots" | sudo -u ark tee "$D/$M.ctl" >/dev/null
  sleep 8
  t0=$(date +%s); c0=$(awk '{print $14 + $15}' /proc/$pid/stat); sleep 15; c1=$(awk '{print $14 + $15}' /proc/$pid/stat)
  awk -v t0="$t0" -v r="$r" -v cpu="$(( (c1 - c0) * 100 / $(getconf CLK_TCK) / 15 ))" '$1 > t0 { n++; f += $2; w += $3 * $2; if ($4 > p) p = $4; g += $6 * $2; tr = $9 }
    END { printf "%-8s %8.1f %8.1f %8.1f %8.1f %5d%%   (server field reads %s)\n", r, f / n, w / f / 1000, p / 1000, g / f / 1000, cpu, tr }' "$D/$M.stats"
done
echo "idle $(tr '\0' ' ' < /proc/$pid/cmdline | grep -c nitradotest2)" | sudo -u ark tee "$D/$M.ctl" >/dev/null
