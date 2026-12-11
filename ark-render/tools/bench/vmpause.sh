#!/usr/bin/env bash
# What every map hitch on the box was made of (host vCPU stops, page faults, game work)
# and what the kernel did across each whole-box freeze (vmpause.c says how).
#   bash tools/bench/vmpause.sh [seconds]   default 60; run on the box (ssh my-server)
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
gcc -O2 -Wall -pthread -o /tmp/vmpause "$HERE/vmpause.c"
sudo /tmp/vmpause "${1:-60}"
