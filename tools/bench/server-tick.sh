#!/usr/bin/env bash
# How fast one running map ticks and what each tick costs, measured on the live Linux
# server with uprobes at addresses symxfer named (/srv/ark/ShooterGameServer.map).
# Run as a user with sudo (ssh my-server):
#   bash tools/bench/server-tick.sh [map] [seconds]     default TheIsland, 30 s
# Prints one line: frames/s, work per frame (UGameEngine::Tick) p50/p99/max/mean, CPU,
# memory (RSS, and PSS, which splits pages shared with other maps between them).
set -euo pipefail
MAP="${1:-TheIsland}"; SECS="${2:-30}"
BIN=/srv/ark/server/ShooterGame/Binaries/Linux/ShooterGameServer
SYM=/srv/ark/ShooterGameServer.map
addr() { awk -v n="$1" '$3 == n { print "0x" $1; exit }' "$SYM"; }
LOOP=$(addr FEngineLoop::Tick); GAME=$(addr UGameEngine::Tick)
pid=$(systemctl show -p MainPID --value "ark-map@$MAP")
[ "$pid" != 0 ] || { echo "$MAP isn't running"; exit 1; }

# The binary is stripped, so tools can't place probes by name; register them with the
# kernel by file offset (address - 0x400000, the binary's fixed load base).
T=/sys/kernel/tracing/uprobe_events
off() { printf '0x%x' $(( $1 - 0x400000 )); }
add() { sudo sh -c "echo '$1' >> $T"; }
data=$(mktemp -d)
cleanup() { for e in frame work work_ret; do add "-:arkbench/$e" 2>/dev/null || true; done; sudo rm -rf "$data"; }
cleanup; data=$(mktemp -d); trap cleanup EXIT
add "p:arkbench/frame $BIN:$(off "$LOOP")"
add "p:arkbench/work $BIN:$(off "$GAME")"
add "r:arkbench/work_ret $BIN:$(off "$GAME")"

cpu0=$(awk '{print $14 + $15}' /proc/$pid/stat); t0=$(date +%s.%N)
sudo perf record -q -o "$data/p" -e arkbench:frame -e arkbench:work -e arkbench:work_ret -p "$pid" -- sleep "$SECS" >/dev/null 2>&1 || true
cpu1=$(awk '{print $14 + $15}' /proc/$pid/stat); t1=$(date +%s.%N)
sudo perf script -i "$data/p" -F tid,time,event 2>/dev/null > "$data/s" || true

frames=$(grep -c 'arkbench:frame' "$data/s" || true)
# Work per tick in microseconds, sorted.
awk '{ t = $2; sub(/:$/, "", t); t *= 1e6 }
  /arkbench:work:/ { start[$1] = t }
  /arkbench:work_ret:/ && ($1 in start) { printf "%d\n", t - start[$1]; delete start[$1] }' "$data/s" | sort -n > "$data/w"
read -r n p50 p99 max mean < <(awk '{ w[NR] = $1; s += $1 } END { n = NR; if (!n) { print "0 0 0 0 0"; exit }
  i99 = int(n * 0.99) + 1; if (i99 > n) i99 = n
  printf "%d %d %d %d %d\n", n, w[int(n * 0.5) + 1], w[i99], w[n], s / n }' "$data/w")

hz=$(awk -v f="${frames:-0}" -v s="$SECS" 'BEGIN { printf "%.1f", f / s }')
cpu=$(awk -v a="$cpu0" -v b="$cpu1" -v x="$t0" -v y="$t1" -v hz="$(getconf CLK_TCK)" 'BEGIN { printf "%.0f", (b - a) / hz / (y - x) * 100 }')
rss=$(awk '/^VmRSS/ {printf "%.1f", $2 / 1048576}' /proc/$pid/status)
pss=$(sudo awk '/^Pss:/ {s += $2} END {printf "%.1f", s / 1048576}' /proc/$pid/smaps_rollup)
echo "$MAP: ${hz} frames/s, work/tick p50 ${p50} us p99 ${p99} us max ${max} us mean ${mean} us ($n ticks), CPU ${cpu}% of a core, RSS ${rss} GB, PSS ${pss} GB"
