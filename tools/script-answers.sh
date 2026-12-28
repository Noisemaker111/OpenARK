#!/usr/bin/env bash
# Runs every script of ARK's list in ARK's own interpreter and in ours, from the same start on the same inputs, and says of
# each whether all it does is the same (docs/script-answers.md):
#   bash tools/script-answers.sh                       all of them: 20 minutes on 4 cores
#   bash tools/script-answers.sh Dodo_Character_BP     the classes with this in their path
#   bash tools/script-answers.sh "moving bodies"       every animation blueprint, with what only a player's own game runs
#   bash tools/script-answers.sh --share 3 10          one part of 10, as GitHub does it (.github/workflows/scripts.yml)
#   bash tools/script-answers.sh --ours                only our half again, on what ARK's half wrote last time
# Verdicts go to stock-answers/script-verdicts.tsv; what differs, by the native function a fix would be in, is printed.
# It starts no game: ARK's program runs in an emulator. What it lacks of ARK's files comes from the free server on Steam.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.blood/bin:$HOME/.local/bin:$PATH"
cache=${STOCK_ANSWERS_CACHE:-/var/tmp/stock-answers}
out=$cache/script-runs
one=0 of=1 part="" ask=1
case "${1:-}" in
  --share) one=$2 of=$3 ;;
  --ours) ask="" ;;
  *) part=${1:-} ;;
esac
mkdir -p "$cache/bin" "$out"

# Our own programs: the reader of scripts that is also our interpreter, the reader of cooked files and the one of symbols.
if [ -z "${BPVM:-}" ]; then
  export BPVM=$cache/bin/bpvm-$(cat blood-ark-bpvm/*.blood | sha256sum | cut -c1-16)
  [ -x "$BPVM" ] || (cd blood-ark-bpvm && { blood pkg fetch >/dev/null 2>&1 || true; } && blood build --release -o "$BPVM.part" >&2 && mv "$BPVM.part" "$BPVM")
fi
if ! command -v openark >/dev/null; then
  mkdir -p "$HOME/.local/bin"
  # From the root: the workspace in blood/ is the panel's alone.
  blood pkg fetch >/dev/null 2>&1 || true
  blood build --release blood/cli -o "$HOME/.local/bin/openark" >&2
fi
if ! command -v binary-decompile >/dev/null; then
  git clone -q --depth 1 https://github.com/Noisemaker111/binary-decompile "$cache/binary-decompile"
  (cd "$cache/binary-decompile" && { blood pkg fetch >/dev/null 2>&1 || true; } && blood build --release -o "$HOME/.local/bin/binary-decompile" >&2)
fi

if [ -n "$ask" ]; then
  venv=$cache/venv
  [ -x "$venv/bin/python" ] || { python3 -m venv "$venv" && "$venv/bin/pip" install -q unicorn==2.1.4 capstone==5.0.7; }
  if [ -z "${ARK_CONTENT:-}" ]; then
    export ARK_DIR=${ARK_DIR:-$cache/server} ARK_CONTENT=$cache/content/ShooterGame/Content
    want=$(mktemp)
    trap 'rm -f "$want" "$want.before" "$want.log"' EXIT
    steam() { # <windows|linux> <folder>: the files $want lists
      (cd "$cache/steam" && ./DepotDownloader -app 376030 -os "$1" -dir "$2" -filelist "$want" -max-downloads 64) >"$want.log" 2>&1 || { tail -5 "$want.log"; exit 1; }
    }
    if [ ! -x "$cache/steam/DepotDownloader" ]; then
      mkdir -p "$cache/steam"
      curl -fsSL --retry 6 --retry-all-errors -o "$cache/steam.zip" https://github.com/SteamRE/DepotDownloader/releases/download/DepotDownloader_3.4.0/DepotDownloader-linux-x64.zip
      echo "a999dec66b4850fc961bd50366696d23c2d0fad7b18790e6a5647b2f19097a53  $cache/steam.zip" | sha256sum -c --quiet -
      python3 -I -m zipfile -e "$cache/steam.zip" "$cache/steam"
      chmod +x "$cache/steam/DepotDownloader"
    fi
    if [ ! -e "$ARK_DIR/ShooterGame/Binaries/Win64/ShooterGameServer.pdb" ]; then
      echo 'regex:(?i)^ShooterGame[/\\]Binaries[/\\]Win64[/\\]ShooterGameServer\.(exe|pdb)$' >"$want"
      steam windows "$ARK_DIR"
    fi
    # The Workshop mods our server runs, as it installs them, when a class of theirs is asked about.
    if "$venv/bin/python" stock-answers/script_questions.py files "$one" "$of" "$part" >"$want" && grep -q '^ShooterGame/Content/Mods/' "$want"; then
      mods=$ARK_CONTENT/Mods waits=""
      mkdir -p "$mods"
      for id in $(sed -nE 's/.*ARK_MODS:-([0-9 ]+)\}.*/\1/p' tools/runner-content.sh); do
        [ ! -e "$mods/$id/mod.info" ] || continue
        { for try in 1 2 3; do (cd "$cache/steam" && ./DepotDownloader -app 346110 -pubfile "$id" -dir "$cache/mod-$id") >"$cache/mod-$id.log" 2>&1 && break; done
          bun tools/workshop-unpack.ts "$cache/mod-$id" "$mods" "$id" || { tail -5 "$cache/mod-$id.log"; exit 1; }
          rm -rf "$cache/mod-$id" "$cache/mod-$id.log"; } &
        waits="$waits $!"
      done
      for each in $waits; do wait "$each"; done
    fi
    # A class's file names its parents and the classes its scripts speak of, so each round asks for what the last one named.
    : >"$want.before"
    while "$venv/bin/python" stock-answers/script_questions.py files "$one" "$of" "$part" >"$want" && grep -q . "$want" && ! cmp -s "$want" "$want.before"; do
      cp "$want" "$want.before"
      steam linux "$cache/content"
    done
  fi
  rm -f "$out"/*.gz
  # What is worked out from ARK's program once is kept, so the first process does it alone.
  [ -e "$cache/worked-out" ] || { "$venv/bin/python" stock-answers/script_questions.py ask 0 1 "no class has this in its path" "$out/none.gz" && touch "$cache/worked-out"; }
  asked=() cores=$(nproc)
  for k in $(seq 0 $((cores - 1))); do
    "$venv/bin/python" stock-answers/script_questions.py ask $((one + k * of)) $((of * cores)) "$part" "$out/$k.gz" &
    asked+=($!)
  done
  for each in "${asked[@]}"; do wait "$each"; done
fi
content=${ARK_CONTENT:-$cache/content/ShooterGame/Content}
for each in "$out"/*.gz; do
  gunzip -c "$each" >"$out/now.txt"
  "$BPVM" script-answers "$content" "$out/now.txt"
done >stock-answers/script-verdicts.tsv
rm -f "$out/now.txt"
"$BPVM" script-verdicts stock-answers/script-verdicts.tsv
