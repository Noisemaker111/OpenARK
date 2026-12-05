#!/usr/bin/env bash
# Where a running map's game thread spends its time, by function, under N fake players
# (libarkbench.so, see bench.sh). perf samples with call stacks (the binary keeps frame
# pointers); names come from symxfer's map (/srv/ark/ShooterGameServer.map).
#   bash tools/bench/profile-linux.sh [players] [seconds] [map]   default 30, 20 s, TheIsland
# Prints self time (the function's own code) and inclusive time (it and what it calls).
set -euo pipefail
N="${1:-30}"; SECS="${2:-20}"; M="${3:-TheIsland}"
SYM=/srv/ark/ShooterGameServer.map
D=/srv/ark/bench
pid=$(systemctl show -p MainPID --value "ark-map@$M")
[ "$pid" != 0 ] || { echo "$M isn't running"; exit 1; }
declare -A SCALE=([TheIsland]=8000 [Ragnarok]=13100 [Aberration_P]=8000 [Extinction]=6850 [Genesis]=10500 [Gen2]=14500)
{ echo "idle 0"; awk -v n="$N" -v s="${SCALE[$M]:-8000}" 'BEGIN { srand(7); for (i = 0; i < n; i++) printf "player %.0f %.0f 0\n", (20 + rand() * 60 - 50) * s, (20 + rand() * 60 - 50) * s }'; } | sudo -u ark tee "$D/$M.ctl" >/dev/null
sleep 20
out=$(mktemp -d)
sudo perf record -q -F 1999 -g --call-graph fp -e cpu-clock -t "$pid" -o "$out/perf.data" -- sleep "$SECS" 2>/dev/null
sudo perf script -i "$out/perf.data" -F ip 2>/dev/null > "$out/stacks.txt"
idle=$(tr '\0' ' ' < /proc/$pid/cmdline | grep -c nitradotest2 || true)
echo "idle $idle" | sudo -u ark tee "$D/$M.ctl" >/dev/null
tail -n "$SECS" "$D/$M.stats" | awk -v n="$N" '{ f += $2; w += $3 * $2 } END { printf "%s fake players: %.1f ticks/s, %.1f ms work per tick\n", n, f / NR, w / f / 1000 }'
python3 - "$SYM" "$out/stacks.txt" <<'EOF'
import bisect, collections, sys
starts, ends, names = [], [], []
for l in open(sys.argv[1]):
    a, sz, n = l.rstrip("\n").split(" ", 2)
    starts.append(int(a, 16)); ends.append(int(a, 16) + int(sz, 16)); names.append(n)
order = sorted(range(len(starts)), key=lambda i: starts[i])
starts = [starts[i] for i in order]; ends = [ends[i] for i in order]; names = [names[i] for i in order]
def name(ip):
    if ip >= 0x7f0000000000:
        return "(libraries or kernel)"
    k = bisect.bisect_right(starts, ip) - 1
    return names[k] if k >= 0 and ip < ends[k] else f"unnamed {ip:x}"
self_, incl, total = collections.Counter(), collections.Counter(), 0
stack = []
def flush():
    global total
    if not stack:
        return
    total += 1
    fns = [name(ip) for ip in stack]
    self_[fns[0]] += 1
    for f in set(fns):
        incl[f] += 1
for line in open(sys.argv[2]):
    line = line.strip()
    if not line:
        flush(); stack.clear(); continue
    try:
        stack.append(int(line.split()[0], 16))
    except ValueError:
        pass
flush()
print(f"{total} samples on the game thread")
print("\nself (own code):")
for n, c in self_.most_common(30):
    print(f"{c*100/total:5.1f}%  {n}")
print("\ninclusive (with what it calls):")
for n, c in incl.most_common(30):
    print(f"{c*100/total:5.1f}%  {n}")
EOF
python3 - "$SYM" "$out/stacks.txt" <<'EOF'
# Top-down: what UWorld::Tick's time is made of, as a tree of callers (>= 1.5%).
import bisect, collections, sys
starts, ends, names = [], [], []
for l in open(sys.argv[1]):
    a, sz, n = l.rstrip("\n").split(" ", 2)
    starts.append(int(a, 16)); ends.append(int(a, 16) + int(sz, 16)); names.append(n)
order = sorted(range(len(starts)), key=lambda i: starts[i])
starts = [starts[i] for i in order]; ends = [ends[i] for i in order]; names = [names[i] for i in order]
def name(ip):
    if ip >= 0x7f0000000000:
        return "(libraries or kernel)"
    k = bisect.bisect_right(starts, ip) - 1
    return names[k] if k >= 0 and ip < ends[k] else f"?{ip:x}"
tree, total, stack = collections.Counter(), 0, []
def flush():
    global total
    if not stack:
        return
    fns = [name(ip) for ip in reversed(stack)]
    if "UWorld::Tick" not in fns:
        return
    total += 1
    path = fns[fns.index("UWorld::Tick"):][:9]
    for d in range(1, len(path) + 1):
        tree[tuple(path[:d])] += 1
for line in open(sys.argv[2]):
    line = line.strip()
    if not line:
        flush(); stack.clear(); continue
    try:
        stack.append(int(line.split()[0], 16))
    except ValueError:
        pass
flush()
print(f"\ntop-down under UWorld::Tick ({total} samples):")
def show(prefix):
    kids = sorted(((k, c) for k, c in tree.items() if len(k) == len(prefix) + 1 and k[:len(prefix)] == prefix), key=lambda x: -x[1])
    for k, c in kids:
        if c * 100 / total >= 1.5:
            print(f"{c*100/total:5.1f}% {'  ' * len(prefix)}{k[-1]}")
            show(k)
show(("UWorld::Tick",))
EOF
rm -rf "$out"
