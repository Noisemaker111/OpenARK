#!/usr/bin/env bash
# Scores the Blood server in a T3 box, which comes without the recordings and without the game's files:
#   bash tools/server-box.sh [score.ts arguments]    such as --family storage, --why Sarco or --json
#   bash tools/server-box.sh --help | -h             score.ts usage, before any setup or fetch
# The first run fetches both (the recordings from our private store, 2.8 GB of server files from Steam); later ones only score, and
# when the recordings change, fetch what the new ones need besides.
# Without arguments it plays what your change touches and says what that lost against trunk's kept score.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.blood/bin:$HOME/.cargo/bin:$PATH"
# The scorer's own parser answers help and rejects bad arguments before any box setup.
set +e
bun -e 'import { cliPreflight } from "./truth/score.ts"; process.exit(cliPreflight(process.argv.slice(1)))' -- "$@"
parsed=$?
set -e
[ "$parsed" -eq 3 ] || exit "$parsed"
# The scorer is built from its source, and a new box has no Rust. The first build takes the compiler the repo names.
command -v rustc >/dev/null || curl -fsSL https://sh.rustup.rs | sh -s -- -y -q --no-modify-path --profile minimal --default-toolchain none
ref=$(bun tools/pack-store.ts ref)
server=$HOME/ark-server
# Beside what it speaks for: a cache is emptied on its own, and then everything here was fetched a second time. One line for
# each pack that was found whole here.
ready=$HOME/.local/share/OpenARK-accept/box-ready
if [ ! -d "$server" ] || ! grep -qxF "$ref" "$ready" 2>/dev/null; then
  mkdir -p "$HOME/.cache" "$(dirname "$ready")"
  pack=$(mktemp -d -p "$HOME/.cache")
  trap 'rm -rf "$pack"' EXIT
  git -C "$pack" init -q
  git -C "$pack" fetch -q --depth 1 https://github.com/Noisemaker111/tokens-and-context.git "$ref"
  git -C "$pack" checkout -q FETCH_HEAD
  bun tools/pack-store.ts place "$pack"
  sudo mkdir -p /opt/depotdownloader && sudo chown "$USER" /opt/depotdownloader
  # A new pack may play with files the last one did not: only those are fetched, and what is here stays until they are.
  ARK_REFRESH=1 ARK_SERVER_DIR=$server ARK_FILES=$pack/game-files.list ARK_DOWNLOADS=160 bash tools/runner-content.sh
  bun tools/pack-store.ts game "$pack" "$server"
  # Every server file was held against Steam's checksums, so if something is still wrong it is in a mod: those come anew next time.
  bun tools/pack-store.ts check "$pack" || { rm -f "$server"/ShooterGame/Content/Mods/[0-9]*.mod; exit 1; }
  # A server can say hundreds of packets in one tick; the replay loses some without room for them. A container has its host's.
  [ ! -e /proc/sys/net/core/rmem_max ] || sudo sysctl -qw net.core.rmem_max=16777216
  echo "$ref" >>"$ready"
fi
# A run that was cut off leaves its worlds in /tmp, which is memory here.
for left in /tmp/openark-truth-*; do
  pid=${left#/tmp/openark-truth-}
  [ ! -d "$left" ] || kill -0 "${pid%%-*}" 2>/dev/null || rm -rf "$left"
done
# A new box has none of the server's packages, and the build does not fetch them.
blood pkg fetch >/dev/null
# The scorer counts the cores and the memory itself.
bun truth/score.ts "$@"
