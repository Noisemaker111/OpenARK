#!/usr/bin/env bash
# How much memory several ARK servers on one box can share. Starts two extra native
# Linux servers (TheIsland, own ports and save folders) with the kernel's same-page
# merging on (systemd MemoryKSM=yes), waits until both are up, then reports each
# server's memory and how much the kernel merged, every minute for 10 minutes.
#
#   sudo needed once: echo 1 > /sys/kernel/mm/ksm/run
set -uo pipefail
REPO="$(cd "$(dirname "$0")/../.." && pwd)"
DIR="$HOME/ark/server/ShooterGame/Binaries/Linux"
MAPS=(${MAPS:-TheIsland TheIsland})
PW="$(head -c 12 /dev/urandom | od -An -tx1 | tr -d ' \n')"
K=/sys/kernel/mm/ksm
cg() { echo "/sys/fs/cgroup$(systemctl --user show -p ControlGroup --value "$1")"; }
anon_mb() { awk '/^anon /{print int($2/1048576)}' "$(cg "$1")/memory.stat" 2>/dev/null || echo 0; }
units=()
for i in "${!MAPS[@]}"; do
  u="ark-mem-$i"; units+=("$u")
  p=$((7787 + 10 * i)); q=$((27025 + 10 * i)); r=$((27030 + 10 * i))
  systemd-run --user --unit="$u" --collect -q -p MemoryKSM=yes -p LimitNOFILE=100000 bash -c \
    "cd '$DIR' && exec ./ShooterGameServer '${MAPS[$i]}?listen?SessionName=arkmem-$PW-$i?ServerPassword=$PW?ServerAdminPassword=$PW?RCONEnabled=True?RCONPort=$r?Port=$p?QueryPort=$q' -server -log -NoBattlEye -AltSaveDirectoryName=ArkMem$i"
done
t0=$(date +%s)
for i in "${!MAPS[@]}"; do
  until python3 "$REPO/tools/bench/rcon.py" $((27030 + 10 * i)) "$PW" ListPlayers > /dev/null 2>&1; do sleep 5; done
done
echo "both up after $(( $(date +%s) - t0 )) s (maps: ${MAPS[*]})"
for m in 0 1 2 3 4 5 6 7 8 9 10; do
  line="minute $m:"
  for u in "${units[@]}"; do line="$line $u $(anon_mb "$u") MB;"; done
  echo "$line live $(anon_mb ark-server) MB; merged away $(( $(cat $K/pages_sharing) * 4 / 1024 )) MB ($(cat $K/pages_shared) shared pages), ksmd cpu $(ps -o times= -C ksmd | tr -d ' ') s"
  sleep 60
done
for u in "${units[@]}"; do systemctl --user stop "$u"; done
echo done
