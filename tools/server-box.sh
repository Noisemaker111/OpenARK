#!/usr/bin/env bash
# Scores the Blood server in a T3 box, which comes without the recordings and without the game's files:
#   bash tools/server-box.sh [score.ts arguments]    such as --family storage, --why Sarco or --json
# The first run fetches both (the recordings from our private store, 2.8 GB of server files from Steam); later ones only score.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.blood/bin:$HOME/.cargo/bin:$PATH"
# The scorer is built from its source, and a new box has no Rust. The first build takes the compiler the repo names.
command -v rustc >/dev/null || curl -fsSL https://sh.rustup.rs | sh -s -- -y -q --no-modify-path --profile minimal --default-toolchain none
ref=$(bun tools/pack-store.ts ref)
server=$HOME/ark-server
ready=$HOME/.cache/openark-server-box
if [ "$(cat "$ready" 2>/dev/null)" != "$ref" ]; then
  pack=$(mktemp -d -p "$HOME/.cache")
  trap 'rm -rf "$pack"' EXIT
  git -C "$pack" init -q
  git -C "$pack" fetch -q --depth 1 https://github.com/Noisemaker111/tokens-and-context.git "$ref"
  git -C "$pack" checkout -q FETCH_HEAD
  bun tools/pack-store.ts place "$pack"
  sudo mkdir -p /opt/depotdownloader && sudo chown "$USER" /opt/depotdownloader
  # A new pack may play with files the last one did not.
  rm -rf "$server" "$server".part*
  ARK_SERVER_DIR=$server ARK_FILES=$pack/game-files.list ARK_DOWNLOADS=160 bash tools/runner-content.sh
  bun tools/pack-store.ts game "$pack" "$server"
  # A server can say hundreds of packets in one tick; the replay loses some without room for them.
  # A box that is a container has no such setting of its own, and keeps its host's.
  [ ! -e /proc/sys/net/core/rmem_max ] || sudo sysctl -qw net.core.rmem_max=16777216
  echo "$ref" >"$ready"
fi
# The scorer starts a server for every core it is given, and each needs about 2.5 GB.
gb=$(awk '/MemAvailable/ { print int($2 / 1048576) }' /proc/meminfo)
# A container shows its host's memory there, and its own limit here.
limit=$(cat /sys/fs/cgroup/memory.max 2>/dev/null || echo max)
[ "$limit" = max ] || [ "$gb" -le "$((limit >> 30))" ] || gb=$((limit >> 30))
cores=$((gb / 5 * 2))
[ "$cores" -ge 1 ] || cores=1
[ "$cores" -le "$(nproc)" ] || cores=$(nproc)
# A new box has none of the server's packages, and the build does not fetch them.
blood pkg fetch >/dev/null
first=$(taskset -pc $$ | sed 's/.*: //; s/[-,].*//') # the first core this box may use is not always 0
taskset -c "$first-$((first + cores - 1))" bun truth/score.ts "$@"
