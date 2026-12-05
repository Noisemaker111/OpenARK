#!/usr/bin/env bash
# Bench stage 2, load: fake players (libfakeplayers.so) on The Island, 0 -> 2 -> 10 -> 30,
# each spread over the island, measured once settled. Idle mode is off: fake players
# aren't network connections, and real players turn idle mode off anyway.
# Run as a user with sudo (ssh my-server), in a job:
#   systemd-run --user --unit=bench-stage2 --collect bash tools/bench/stage2-load.sh [counts...]
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
COUNTS=("$@"); [ ${#COUNTS[@]} -eq 0 ] && COUNTS=(0 2 10 30)
OUT=/srv/ark/bench/$(date -u +%Y%m%d-%H%M%S); sudo install -d -o ark -g ark "$OUT"
log() { echo "$*" | sudo tee -a "$OUT/stage2.txt"; }
TOKEN=$(sudo cat /srv/ark/.token)
panel() { curl -s -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' "$@"; }
idle() { panel -X PUT -d "{\"game\":{\"low_tick_when_empty\":$1}}" localhost:8080/api/settings >/dev/null; }
online() { sudo -u ark ark | grep -qE "^  The Island +online"; }
FILE=/srv/ark/bench/fake-TheIsland.txt

# The library and a unit drop-in that preloads it into every map (no file = no players).
gcc -O2 -shared -fPIC -o /tmp/libfakeplayers.so "$HERE/fakeplayers.c"
sudo install -o ark -g ark -m 755 /tmp/libfakeplayers.so /srv/ark/bench/libfakeplayers.so
sudo install -d /etc/systemd/system/ark-map@.service.d
printf '[Service]\nEnvironment=LD_PRELOAD=/srv/ark/bench/libfakeplayers.so ARK_FAKE_PLAYERS=/srv/ark/bench/fake-%%i.txt\n' | sudo tee /etc/systemd/system/ark-map@.service.d/bench.conf >/dev/null
sudo systemctl daemon-reload
undo() { sudo rm -f /etc/systemd/system/ark-map@.service.d/bench.conf "$FILE"; sudo systemctl daemon-reload; idle true; sudo -u ark ark restart TheIsland >/dev/null; }
trap undo EXIT

# Spots spread over the island's land, from the middle out (lat/lon 20-80; 8000 units a degree).
spots() { awk -v n="$1" 'BEGIN { srand(7); for (i = 0; i < n; i++) { lat = 20 + rand() * 60; lon = 20 + rand() * 60; printf "%.0f %.0f 0\n", (lon - 50) * 8000, (lat - 50) * 8000 } }'; }

log "== stage 2: fake players on The Island, idle mode off ($(date -u))"
idle false
sudo rm -f "$FILE"
sudo -u ark ark stop TheIsland >/dev/null; sudo -u ark ark start TheIsland >/dev/null
t0=$(date +%s); until online; do sleep 5; done; log "  online after $(( $(date +%s) - t0 )) s"
sudo journalctl -u ark-map@TheIsland --since "-10min" --no-pager | grep -m1 fakeplayers | sed 's/^/  /' | sudo tee -a "$OUT/stage2.txt"
sleep 120
for n in "${COUNTS[@]}"; do
  spots "$n" | sudo -u ark tee "$FILE" >/dev/null
  sleep 90 # creatures near new players wake up and settle
  log "  $n players: $(bash "$HERE/server-tick.sh" TheIsland 60)"
done
sudo journalctl -u ark-map@TheIsland --since "-30min" --no-pager | grep fakeplayers | tail -3 | sed 's/^/  /' | sudo tee -a "$OUT/stage2.txt"
log "== done ($(date -u))"
