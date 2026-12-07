#!/usr/bin/env bash
# How often the host freezes the whole VPS, and for how long (vmpause.c says how).
#   bash tools/bench/vmpause.sh [seconds]   default 60; run on the box (ssh my-server)
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
gcc -O2 -Wall -pthread -o /tmp/vmpause "$HERE/vmpause.c"
sudo /tmp/vmpause "${1:-60}"
