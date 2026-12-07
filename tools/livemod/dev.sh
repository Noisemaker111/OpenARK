#!/usr/bin/env bash
# Live mod installs, dev loop against the experiment map on the VPS (its own save, ports
# 7813/27034, RCON 32345, never one of the panel's maps). Run from the PC:
#   tools/livemod/dev.sh build            sync crates/arkfix + crates/livemods, build both on the VPS;
#                                         the running map picks up the new liblivemods.so within 0.5 s
#   tools/livemod/dev.sh mods <id>...     set the experiment map's wanted mods, print its receipt
#   tools/livemod/dev.sh add-on-hello <id>...
#                                         waits for the next player's DLL to answer the server,
#                                         then sets the wanted mods (ends early if the map stops)
#   tools/livemod/dev.sh start | stop     the experiment map (start only after an arkfix hook change)
#   tools/livemod/dev.sh log              the map's live mod lines
#   tools/livemod/dev.sh client [secs] [renderer]
#                                         this PC's ARK joins the experiment map through
#                                         tools/bench/run.ts (headless by default), stays [secs]
#                                         (default 240), gives itself every item of the mods in
#                                         client-items.txt near the end, and quits
set -euo pipefail
cd "$(dirname "$0")/../.."
R=/srv/ark/livemod/src
STATE=/srv/ark/livemod/state
# Waits follow the map's own output and end when its process does (tail --pid), never a clock.
PID='$(systemctl --user show -p MainPID --value ark-livemod)'
case "${1:-build}" in
build)
  tar cf - Cargo.lock crates/arkfix/Cargo.toml crates/arkfix/src crates/livemods/Cargo.toml crates/livemods/src tools/livemod |
    ssh game-server "mkdir -p $R && cd $R && tar xf - && printf '[workspace]\nresolver = \"3\"\nmembers = [\"crates/arkfix\", \"crates/livemods\"]\n' > Cargo.toml &&
      RUSTFLAGS='-C force-frame-pointers=yes' nice -n 10 ~/.cargo/bin/cargo build -q --release -p arkfix -p livemods && ls -l --time-style=+%T target/release/*.so"
  ;;
check-panel)
  P=/srv/ark/livemod/panel-check
  tar cf - Cargo.lock crates/arkrcon crates/panel/Cargo.toml crates/panel/src crates/panel/static crates/panel/web/src/data/creatures.json crates/arkfix/Cargo.toml crates/arkfix/src crates/livemods/Cargo.toml crates/livemods/src |
    ssh game-server "mkdir -p $P && cd $P && tar xf - && printf '[workspace]\nresolver = \"3\"\nmembers = [\"crates/arkrcon\", \"crates/panel\", \"crates/arkfix\", \"crates/livemods\"]\n' > Cargo.toml &&
      nice -n 10 ~/.cargo/bin/cargo test --release -p ark-panel -p livemods &&
      RUSTFLAGS='-C force-frame-pointers=yes' nice -n 10 ~/.cargo/bin/cargo build --release -p arkfix -p livemods -p ark-panel &&
      ls -lh target/release/ark target/release/libarkfix.so target/release/liblivemods.so"
  ;;
mods)
  shift
  ids=$(printf '%s\n' "$@")
  ssh game-server "printf '%s\n' '$ids' > $STATE/live-mods.txt.new && mv $STATE/live-mods.txt.new $STATE/live-mods.txt &&
    tail --pid=$PID -n0 -F $STATE/live-mods.json 2>/dev/null | grep -m1 mtime"
  ;;
add-on-hello)
  shift
  ids=$(printf '%s\n' "$@")
  ssh game-server "journalctl --user -u ark-livemod -f -n0 --no-pager | grep -m1 -E 'says hello|Deactivated|Main process exited' &&
    printf '%s\n' '$ids' > $STATE/live-mods.txt.new && mv $STATE/live-mods.txt.new $STATE/live-mods.txt &&
    journalctl --user -u ark-livemod -f -n0 --no-pager | grep -m1 -E 'livemods: (mounted|mount failed)|Deactivated|Main process exited'"
  ;;
start)
  ssh game-server "systemctl --user is-active -q ark-livemod && echo 'already running' ||
    { L=/srv/ark/server/ShooterGame/Saved/Logs/LiveModTest.log; rm -f \$L; systemctl --user reset-failed ark-livemod 2>/dev/null;
      systemd-run --user --unit=ark-livemod --property=KillSignal=SIGINT $R/tools/livemod/run.sh &&
      tail --pid=$PID -n+1 -F \$L 2>/dev/null | grep -m1 -E 'Full Startup|Fatal'; }"
  ;;
stop) ssh game-server "systemctl --user stop ark-livemod; systemctl --user reset-failed ark-livemod 2>/dev/null; true" ;;
client)
  secs="${2:-240}"
  url=$(ssh game-server "cat /srv/ark/livemod/url.txt")
  pw=$(sed -n 's/.*?ServerPassword=\([^?]*\).*/\1/p' <<<"$url")
  admin=$(sed -n 's/.*?ServerAdminPassword=\([^?]*\).*/\1/p' <<<"$url")
  script=target/livemod-join.txt
  mkdir -p target
  {
    echo "spawn"
    echo "cmd EnableCheats $admin"
    echo "wait $((secs - 30))"
    sed -n 's/^\([^#].*\)/cmd cheat GiveItem "\1" 1 0 0/p' tools/livemod/client-items.txt
    echo "wait 25"
    echo "quit"
  } > "$script"
  bun tools/bench/run.ts "$script" --renderer "${3:-headless}" --connect "203.0.113.13:7813?Password=$pw" --query-port 27034
  ;;
log) ssh game-server "journalctl --user -u ark-livemod --no-pager | grep -E 'livemods|live mods' | tail -20" ;;
*) sed -n '2,17p' "$0"; exit 1 ;;
esac
