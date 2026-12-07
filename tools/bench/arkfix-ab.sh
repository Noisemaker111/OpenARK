#!/bin/bash
# A/B one arkfix fix inside one running testmap: flips its bit in `arkfix_mask` with gdb
# (same process, same world), alternating off/on windows, and prints each window's
# hitches (ticks over 100 ms) and mean tick from the testmap's server-diag.jsonl.
# Run on the box as root:  sudo tools/bench/arkfix-ab.sh <testmap> <bit> [minutes] [rounds]
# Bits are the BIT_* constants at the top of crates/arkfix/src/lib.rs.
set -u
TM=$1; BIT=$2; MIN=${3:-4}; ROUNDS=${4:-3}
P=$(for p in $(pgrep -x ShooterGameServ); do grep -qa "SessionName=TestMap $TM?" /proc/$p/cmdline && echo $p; done | head -1)
[ -n "$P" ] || { echo "testmap '$TM' is not running"; exit 1; }
D=/srv/ark/testmaps/$TM/state/server-diag.jsonl
ALL=0xffffffffffffffff
OFF=$(printf '0x%x' $(( ALL & ~(1 << BIT) )))
setmask() { gdb -q -batch -p "$P" -ex "set var *(unsigned long*)&arkfix_mask = $1" -ex "print/x *(unsigned long*)&arkfix_mask" 2>&1 | grep -q "= $1" || { echo "could not set arkfix_mask in $P"; exit 1; }; }
for round in $(seq "$ROUNDS"); do
  for mode in off on; do
    [ $mode = on ] && setmask $ALL || setmask "$OFF"
    timeout $((MIN * 60)) tail -n0 -F "$D" > /tmp/arkfix-ab.win 2>/dev/null
    python3 - "$round" "$mode" <<'PY'
import json, sys
rows = [json.loads(l) for l in open('/tmp/arkfix-ab.win') if l.strip().startswith('{')]
h = [r['tick_ms'] for r in rows if r['kind'] == 'hitch']
hb = [r for r in rows if r['kind'] == 'heartbeat']
mean = sum(r['mean_ms'] for r in hb) / max(len(hb), 1)
print(f"round {sys.argv[1]} fix {sys.argv[2]}: {len(h)} hitches ({sum(h):.0f} ms, worst {max(h, default=0):.0f}), mean tick {mean:.2f} ms", flush=True)
PY
  done
done
setmask $ALL
