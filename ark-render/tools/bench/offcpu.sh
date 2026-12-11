#!/usr/bin/env bash
# Where a running map's game thread blocks inside a tick (waits for other threads, locks,
# files): its stack each time it gives up the CPU, by count, under N fake players.
#   bash tools/bench/offcpu.sh [players] [seconds] [map]   default 30, 10 s, TheIsland
set -euo pipefail
. "$(dirname "$0")/lib.sh"
N="${1:-30}"; SECS="${2:-10}"; M="${3:-TheIsland}"
SYM=/srv/ark/ShooterGameServer.map
pid=$(map_pid "$M")
trap 'reset_ctl "$M"' EXIT
set_ctl "$M" "idle 0" "$(spots "$M" "$N")"
settle "$M" 15   # the world wakes around the players
out=$(mktemp -d)
sudo perf record -q -e sched:sched_switch --call-graph fp -t "$pid" -o "$out/p" -- sleep "$SECS" 2>/dev/null
sudo perf script -i "$out/p" -F ip,sym,dso 2>/dev/null > "$out/s"
python3 - "$SYM" "$out/s" <<'EOF'
import bisect, collections, sys
starts, ends, names = [], [], []
for l in open(sys.argv[1]):
    a, sz, n = l.rstrip("\n").split(" ", 2)
    starts.append(int(a, 16)); ends.append(int(a, 16) + int(sz, 16)); names.append(n)
order = sorted(range(len(starts)), key=lambda i: starts[i])
starts = [starts[i] for i in order]; ends = [ends[i] for i in order]; names = [names[i] for i in order]
def name(ip, sym):
    if ip >= 0xffff800000000000:
        return "[k]" + (sym or "")
    if ip >= 0x7f0000000000 or ip < 0x400000:
        return "[lib]" + (sym or "?")
    k = bisect.bisect_right(starts, ip) - 1
    return names[k] if k >= 0 and ip < ends[k] else f"?{ip:x}"
paths, total, frames = collections.Counter(), 0, []
def flush():
    global total
    if frames:
        total += 1
        # The first game frames above the kernel/library ones: where the game decided to wait.
        kern = [f[3:] for f in frames if f.startswith("[k]")]
        lib = [f[5:] for f in frames if f.startswith("[lib]")]
        game = [f for f in frames if not f.startswith("[")]
        paths[(kern[-1] if kern else "") + " | " + " < ".join(lib[:2]) + " | " + " < ".join(game[:6])] += 1
for line in open(sys.argv[2]):
    p = line.split()
    if not p:
        flush(); frames.clear(); continue
    try:
        ip = int(p[0], 16)
    except ValueError:
        continue
    frames.append(name(ip, p[1] if len(p) > 1 else ""))
flush()
print(f"{total} context switches")
for k, c in paths.most_common(15):
    print(f"{c*100/total:5.1f}%  {k}")
EOF
rm -rf "$out"
