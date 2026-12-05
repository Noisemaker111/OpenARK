#!/usr/bin/env bash
# Where the live native Linux server spends its CPU, by function name, with nothing
# added to the game: perf samples the process, and the names come from the map
# symxfer made from the Windows PDB (~/ark/ShooterGameServer.map).
#
#   tools/bench/profile-linux.sh [seconds] [unit]        default 30 s, ark-server
set -euo pipefail
SECS="${1:-30}"; UNIT="${2:-ark-server}"
MAP="$HOME/ark/ShooterGameServer.map"
pid=$(systemctl --user show -p MainPID --value "$UNIT")
[ "$pid" != 0 ] || { echo "$UNIT isn't running"; exit 1; }
out=$(mktemp -d)
sudo perf record -q -F 999 -e cpu-clock -p "$pid" -o "$out/perf.data" -- sleep "$SECS" 2>/dev/null
sudo perf script -i "$out/perf.data" -F tid,ip,dso 2>/dev/null > "$out/samples.txt"
python3 - "$MAP" "$out/samples.txt" <<'EOF'
import bisect, collections, sys
starts, names = [], []
for l in open(sys.argv[1]):
    a, sz, n = l.rstrip("\n").split(" ", 2)
    starts.append(int(a, 16)); names.append((int(a, 16) + int(sz, 16), n))
order = sorted(range(len(starts)), key=lambda i: starts[i])
starts = [starts[i] for i in order]; names = [names[i] for i in order]
by_fn, by_thread, total = collections.Counter(), collections.Counter(), 0
for line in open(sys.argv[2]):
    p = line.split()
    if len(p) < 3:
        continue
    tid, ip, dso = p[0], int(p[1], 16), p[2]
    total += 1
    by_thread[tid] += 1
    if "ShooterGameServer" not in dso:
        by_fn[dso.strip("()").split("/")[-1] + " (library or kernel)"] += 1
        continue
    k = bisect.bisect_right(starts, ip) - 1
    if k >= 0 and ip < names[k][0]:
        by_fn[names[k][1]] += 1
    else:
        by_fn[f"unnamed game code"] += 1
print(f"{total} samples")
print("busiest threads:", ", ".join(f"{t} {n*100/total:.0f}%" for t, n in by_thread.most_common(4)))
for n, c in by_fn.most_common(35):
    print(f"{c*100/total:5.1f}%  {n}")
EOF
rm -rf "$out"
