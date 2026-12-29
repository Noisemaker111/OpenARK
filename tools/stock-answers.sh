#!/usr/bin/env bash
# Compares our server with ARK's own functions, on inputs where ARK's own function gave the answer:
#   bash tools/stock-answers.sh                                       every function
#   bash tools/stock-answers.sh APrimalCharacter::DoFindGoodSpot      one, by its name or a part of it
# It prints the inputs where ours differs, with both answers. Needs no game files and starts no game.
#   bash tools/stock-answers.sh files                                 fetches the cooked files the things of the content are loaded from
#   bash tools/stock-answers.sh ask [family ...]                      asks ARK again (docs/stock-answers.md)
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.blood/bin:$PATH"
cache=${STOCK_ANSWERS_CACHE:-/var/tmp/stock-answers}
want=$(mktemp)
trap 'rm -f "$want" "$want.before" "$want.log" "$want.request"' EXIT
steam() { # <windows|linux> <folder>: the files $want lists, from the free server on Steam
  if [ ! -x "$cache/steam/DepotDownloader" ]; then
    mkdir -p "$cache/steam"
    curl -fsSL -o "$cache/steam.zip" https://github.com/SteamRE/DepotDownloader/releases/download/DepotDownloader_3.4.0/DepotDownloader-linux-x64.zip
    echo "a999dec66b4850fc961bd50366696d23c2d0fad7b18790e6a5647b2f19097a53  $cache/steam.zip" | sha256sum -c --quiet -
    python3 -I -m zipfile -e "$cache/steam.zip" "$cache/steam"
    chmod +x "$cache/steam/DepotDownloader"
  fi
  (cd "$cache/steam" && ./DepotDownloader -app 376030 -os "$1" -dir "$2" -filelist "$want" -max-downloads 64) >"$want.log" 2>&1 || { tail -5 "$want.log"; exit 1; }
}
mods() { # the Workshop mods our server runs, as it installs them: free, and named by the same numbers in tools/runner-content.sh
  local mods=$cache/content/ShooterGame/Content/Mods waits= id
  mkdir -p "$mods"
  for id in $(sed -nE 's/.*ARK_MODS:-([0-9 ]+)\}.*/\1/p' tools/runner-content.sh); do
    [ ! -e "$mods/$id/mod.info" ] || continue
    { for try in 1 2 3; do (cd "$cache/steam" && ./DepotDownloader -app 346110 -pubfile "$id" -dir "$cache/mod-$id") >"$cache/mod-$id.log" 2>&1 && break; done
      bun tools/workshop-unpack.ts "$cache/mod-$id" "$mods" "$id" || { tail -5 "$cache/mod-$id.log"; exit 1; }
      rm -rf "$cache/mod-$id" "$cache/mod-$id.log"; } &
    waits="$waits $!"
  done
  for id in $waits; do wait "$id"; done
}
content() { # what is asked about, by name in the answers, with the game's own data and what it is made from
  [ -z "${ARK_CONTENT:-}" ] || return 0
  grep -ohE '^& [^[:space:]]+[[:space:]]/Game/[^[:space:]]+' stock-answers/answers/*.tsv | sed -E 's#^.*[[:space:]]/Game/(.*)$#ShooterGame/Content/\1.uasset#' | sort -u >"$want"
  cat stock-answers/files/*.txt >>"$want"
  if [ -f "$cache/content/.asked" ] && cmp -s <(sort "$want") <(sort "$cache/content/.asked"); then return 0; fi
  steam linux "$cache/content"
  mods
  cp "$want" "$cache/content/.asked"
}
if [ "${1:-}" = files ]; then
  content
  exit
fi
if [ "${1:-}" = ask ]; then
  shift
  venv=$cache/venv
  [ -x "$venv/bin/python" ] || python3 -m venv "$venv"
  "$venv/bin/python" -c 'import iced_x86, capstone, unicorn' 2>/dev/null || "$venv/bin/pip" install -q unicorn==2.1.4 capstone==5.0.7 iced-x86==1.21.0
  # ARK's server program with its symbols and the cooked files the questions read. A machine that has them says where with
  # ARK_DIR and ARK_CONTENT.
  if [ -z "${ARK_DIR:-}" ]; then
    export ARK_DIR=$cache/server
    if [ ! -e "$ARK_DIR/.whole" ]; then
      echo 'regex:(?i)^ShooterGame[/\\]Binaries[/\\]Win64[/\\]ShooterGameServer\.(exe|pdb)$' >"$want"
      steam windows "$ARK_DIR" && touch "$ARK_DIR/.whole"
    fi
  fi
  cat stock-answers/ask-files/*.txt >"$want"
  if [ -z "${ARK_CONTENT:-}" ] && ! cmp -s "$want" "$cache/content/.whole"; then
    cp "$want" "$want.request"
    steam linux "$cache/content"
    # A structure's file is known by the item that builds it, and a parent's by its child.
    while "$venv/bin/python" stock-answers/missing.py >"$want" && grep -q . "$want" && ! cmp -s "$want" "$want.before"; do
      cp "$want" "$want.before"
      steam linux "$cache/content"
    done
    mods
    mv "$want.request" "$cache/content/.whole"
  fi
  "$venv/bin/python" stock-answers/ask.py "$@"
  exit
fi
if [ "${1:-}" = --cached ]; then
  cache_dir=$(realpath -m "${2:?usage: stock-answers.sh --cached <cache-dir> [prev-commit] [all]}")
  prev=${3:-}
  all=${4:-}
  out=${TMPDIR:-/var/tmp}/stock-answers-lists
  mkdir -p "$out" "$cache_dir/files"
  python3 tools/answer-cache.py plan server "$cache_dir" "$prev" "$(nproc)" "$all"
  need_steam=$(python3 -c 'import json,sys; print(" ".join(json.load(open(sys.argv[1]))["need_steam"]))' "$cache_dir/plan.json")
  shard_count=$(python3 -c 'import json,sys; print(len(json.load(open(sys.argv[1]))["shards"]))' "$cache_dir/plan.json")
  fetch_pid=""
  if [ -n "$need_steam" ]; then
    content & fetch_pid=$!
  fi
  if [ "$shard_count" -gt 0 ] || [ ! -s "$cache_dir/replication-verdicts.tsv" ]; then
    (cd stock-answers && { blood pkg fetch >/dev/null 2>&1 || true; } && blood build --release -o "$out/compare" >"$out/build.log" 2>&1 || { cat "$out/build.log" >&2; exit 1; })
    (cd stock-answers && "$out/compare" replication)
    cp stock-answers/replication-verdicts.tsv "$cache_dir/replication-verdicts.tsv"
  else
    cp "$cache_dir/replication-verdicts.tsv" stock-answers/replication-verdicts.tsv
  fi
  if [ -n "$fetch_pid" ]; then wait "$fetch_pid"; fi
  if [ "$shard_count" -gt 0 ]; then
    pids=()
    for idx in $(seq 0 $((shard_count - 1))); do
      files_csv=$(python3 -c 'import json,sys; print(",".join(json.load(open(sys.argv[1]))["shards"][int(sys.argv[2])]))' "$cache_dir/plan.json" "$idx")
      (
        cd stock-answers
        STOCK_ANSWERS_FILES="$files_csv" STOCK_ANSWERS_PER_FILE_DIR="$cache_dir/files" "$out/compare" answers "$out" >"$out/shard-$idx.txt"
      ) &
      pids+=($!)
    done
    fail=0
    for pid in "${pids[@]}"; do wait "$pid" || fail=1; done
    for idx in $(seq 0 $((shard_count - 1))); do [ ! -f "$out/shard-$idx.txt" ] || cat "$out/shard-$idx.txt"; done
    [ "$fail" = 0 ] || exit 1
  fi
  python3 tools/answer-cache.py merge server "$cache_dir" stock-answers/answers
  exit
fi
out=${TMPDIR:-/var/tmp}/stock-answers-lists
mkdir -p "$out"
cd stock-answers
blood pkg fetch >/dev/null 2>&1 || true
blood build --dev -o "$out/compare" >"$out/build.log" 2>&1 || { cat "$out/build.log" >&2; exit 1; }
if [ "${1:-}" = replication ] || [ "$#" = 0 ]; then
  "$out/compare" replication
  if [ "$#" != 0 ]; then exit; fi
fi
"$out/compare" answers "$out" "$@"
