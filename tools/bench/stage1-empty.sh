#!/usr/bin/env bash
# Bench stage 1, nobody connected: a stock server against ours.
#   stock: the server's defaults (no idle mode), memory merging off
#   ours:  idle mode (-nitradotest2) on, memory merging (KSM) on
# First one map, then all six cluster maps at once. Run as a user with sudo (ssh my-server),
# in a job:  systemd-run --user --unit=bench bash tools/bench/stage1-empty.sh
# Results go to /srv/ark/bench/<time>/stage1.txt.
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
OUT=/srv/ark/bench/$(date -u +%Y%m%d-%H%M%S); sudo install -d -o ark -g ark "$OUT"
log() { echo "$*" | sudo tee -a "$OUT/stage1.txt"; }
TOKEN=$(sudo cat /srv/ark/.token)
panel() { curl -s -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' "$@"; }
idle() { panel -X PUT -d "{\"game\":{\"low_tick_when_empty\":$1}}" localhost:8080/api/settings >/dev/null; }
ksm() { echo "$1" | sudo tee /sys/kernel/mm/ksm/run >/dev/null; }
online() { sudo -u ark ark | grep -qE "^  $1 +online"; }
MAPS=(TheIsland Ragnarok Aberration_P Extinction Genesis Gen2)
TITLES=("The Island" Ragnarok Aberration Extinction "Genesis Part 1" "Genesis Part 2")
start_maps() { # names...
  for m in "$@"; do sudo -u ark ark start "$m" >/dev/null; done
  local t0=$(date +%s)
  for m in "$@"; do
    local i; for i in "${!MAPS[@]}"; do [ "${MAPS[$i]}" = "$m" ] && t="${TITLES[$i]}"; done
    until online "$t"; do sleep 5; [ $(( $(date +%s) - t0 )) -gt 1200 ] && { log "  $m not online after 20 min"; break; }; done
  done
  log "  online after $(( $(date +%s) - t0 )) s"
}
stop_all() { sudo -u ark ark stop all >/dev/null; }
measure() { # label maps...
  local label=$1; shift
  sleep 120 # settle: the first minutes after loading are not the steady state
  local cpu=0 pss=0
  for m in "$@"; do
    line=$(bash "$HERE/server-tick.sh" "$m" 60)
    log "  $label $line"
    cpu=$(awk -v a="$cpu" -v l="$line" 'BEGIN { match(l, /CPU [0-9]+%/); print a + substr(l, RSTART + 4, RLENGTH - 5) }')
    pss=$(awk -v a="$pss" -v l="$line" 'BEGIN { match(l, /PSS [0-9.]+ GB/); print a + substr(l, RSTART + 4, RLENGTH - 7) }')
  done
  log "  $label total: CPU ${cpu}% of a core, memory (PSS) ${pss} GB, box used $(free -g | awk '/^Mem/ {print $3}') GB"
}

log "== stage 1: nobody connected ($(date -u))"
stop_all
for mode in stock ours; do
  if [ $mode = stock ]; then idle false; ksm 2; else idle true; ksm 1; fi
  log "-- $mode, one map"
  start_maps TheIsland; measure "$mode 1 map" TheIsland; stop_all
  log "-- $mode, six maps"
  start_maps "${MAPS[@]}"; measure "$mode 6 maps" "${MAPS[@]}"; stop_all
done
idle true; ksm 1
sudo -u ark ark start TheIsland >/dev/null
log "== done ($(date -u))"
