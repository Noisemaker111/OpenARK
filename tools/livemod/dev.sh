#!/usr/bin/env bash
# Live mod installs, dev loop against the experiment map on the VPS (its own save, ports
# 7813/27034, RCON 32345, never one of the panel's maps). Run from the PC:
#   tools/livemod/dev.sh build            sync crates/arkfix + crates/livemods, build both on the VPS;
#                                         the running map picks up the new liblivemods.so within 0.5 s
#   tools/livemod/dev.sh mods <id>...     set the experiment map's wanted mods, print its receipt
#   tools/livemod/dev.sh start | stop     the experiment map (start only after an arkfix hook change)
#   tools/livemod/dev.sh log              the map's live mod lines
set -euo pipefail
cd "$(dirname "$0")/../.."
R=/srv/ark/livemod/src
STATE=/srv/ark/livemod/state
case "${1:-build}" in
build)
  tar cf - Cargo.lock crates/arkfix/Cargo.toml crates/arkfix/src crates/livemods/Cargo.toml crates/livemods/src tools/livemod |
    ssh game-server "mkdir -p $R && cd $R && tar xf - && printf '[workspace]\nresolver = \"3\"\nmembers = [\"crates/arkfix\", \"crates/livemods\"]\n' > Cargo.toml &&
      RUSTFLAGS='-C force-frame-pointers=yes' nice ~/.cargo/bin/cargo build -q --release -p arkfix -p livemods && ls -l --time-style=+%T target/release/*.so"
  ;;
mods)
  shift
  ids=$(printf '%s\n' "$@")
  ssh game-server "printf '%s\n' '$ids' > $STATE/live-mods.txt.new && mv $STATE/live-mods.txt.new $STATE/live-mods.txt &&
    timeout 60 tail -n0 -F $STATE/live-mods.json 2>/dev/null | grep -m1 mtime"
  ;;
start)
  ssh game-server "systemctl --user is-active -q ark-livemod && echo 'already running' ||
    { systemd-run --user --unit=ark-livemod --property=KillSignal=SIGINT $R/tools/livemod/run.sh &&
      timeout 400 tail -n0 -F /srv/ark/server/ShooterGame/Saved/Logs/LiveModTest.log | grep -m1 -E 'Full Startup|Fatal'; }"
  ;;
stop) ssh game-server "systemctl --user stop ark-livemod" ;;
log) ssh game-server "journalctl --user -u ark-livemod --no-pager | grep -E 'livemods|live mods' | tail -20" ;;
*) sed -n '2,9p' "$0"; exit 1 ;;
esac
