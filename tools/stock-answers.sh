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
stock_compare_build_key() {
  {
    local blood_bin real_bin
    blood_bin=$(command -v blood || true)
    printf 'blood=%s\n' "$blood_bin"
    if [ -n "$blood_bin" ]; then
      real_bin=$(realpath -e -- "$blood_bin" 2>/dev/null || printf '%s' "$blood_bin")
      stat -Lc 'bin %s %Y' -- "$real_bin" 2>/dev/null || true
    fi
    blood --version
    printf 'profile=dev cc=%s tc=%s\n' "${BLOOD_CC:-}" "${BLOOD_TOOLCHAIN:-}"
    {
      find stock-answers blood-ark-server blood-ark-bpvm blood-ark-core blood-ark-frame blood-ark-client/mod-host \
        -name .blood -prune -o -type f \( -name '*.blood' -o -name '*.c' -o -name '*.h' -o -name 'package.lock' \) \
        ! -name '*_tests.blood' -print 2>/dev/null
      for f in workspace.blood package.lock; do [ -e "$f" ] && printf '%s\n' "$f"; done
    } | LC_ALL=C sort -u | xargs sha256sum
  } | sha256sum | cut -c1-16
}
ensure_compare_bin() {
  local out_dir=$1 log=$2 key local_dir shared_dir local_bin shared_bin tmp jobs
  key=$(stock_compare_build_key)
  local_dir=$out_dir/bin
  shared_dir=${OPENARK_TOOLS_CACHE:-/insta_volume/box-cache/openark-tools}
  local_bin=$local_dir/stock-compare-$key
  shared_bin=$shared_dir/stock-compare-$key
  if [ -x "$local_bin" ]; then
    compare_bin=$local_bin
    return 0
  fi
  if [ -x "$shared_bin" ]; then
    compare_bin=$shared_bin
    return 0
  fi
  jobs=${BLOOD_JOBS:-}
  if [ -z "$jobs" ] && [ -r /proc/meminfo ]; then
    local mem_kb
    mem_kb=$(awk '/^MemTotal:/ {print $2; exit}' /proc/meminfo)
    if [ "${mem_kb:-0}" -gt 0 ] && [ "$mem_kb" -le 12582912 ]; then jobs=1; fi
  fi
  mkdir -p "$local_dir"
  (
    flock 9
    if [ -x "$local_bin" ] || [ -x "$shared_bin" ]; then exit 0; fi
    tmp=$local_bin.$$.part
    if ! (cd stock-answers && env ${jobs:+"BLOOD_JOBS=$jobs"} blood build --dev -o "$tmp" >"$log" 2>&1); then
      (cd stock-answers && blood pkg fetch >>"$log" 2>&1 || true)
      if ! (cd stock-answers && env ${jobs:+"BLOOD_JOBS=$jobs"} blood build --dev -o "$tmp" >>"$log" 2>&1); then
        rm -f "$tmp"
        cat "$log" >&2
        exit 1
      fi
    fi
    mv -f "$tmp" "$local_bin"
    if [ -d "$shared_dir" ] && [ -w "$shared_dir" ]; then
      ln -f "$local_bin" "$shared_bin.$$.part" 2>/dev/null || cp -f "$local_bin" "$shared_bin.$$.part" 2>/dev/null || true
      [ ! -e "$shared_bin.$$.part" ] || mv -f "$shared_bin.$$.part" "$shared_bin" 2>/dev/null || rm -f "$shared_bin.$$.part"
    fi
  ) 9>"$local_bin.lock"
  if [ -x "$local_bin" ]; then
    compare_bin=$local_bin
  elif [ -x "$shared_bin" ]; then
    compare_bin=$shared_bin
  else
    echo "stock-answers: failed to build $local_bin" >&2
    exit 1
  fi
}
if [ "${1:-}" = --cached ]; then
  cache_dir=$(realpath -m "${2:?usage: stock-answers.sh --cached <cache-dir> [prev-commit] [all]}")
  prev=${3:-}
  all=${4:-}
  out=${TMPDIR:-/var/tmp}/stock-answers-lists
  mkdir -p "$out" "$cache_dir/files"
  python3 tools/answer-cache.py plan server "$cache_dir" "$prev" "$(nproc)" "$all"
  mapfile -t shard_csvs < <(python3 -c 'import json,sys
for shard in json.load(open(sys.argv[1]))["shards"]:
    print(",".join(shard))' "$cache_dir/plan.json")
  shard_count=${#shard_csvs[@]}
  run_rep=0
  if [ "$shard_count" -gt 0 ] || [ ! -s "$cache_dir/replication-verdicts.tsv" ]; then
    # Replication reads cooked structures and their mod.info mappings too.
    content & fetch_pid=$!
    ensure_compare_bin "$out" "$out/build.log"
    wait "$fetch_pid"
    run_rep=1
  else
    cp "$cache_dir/replication-verdicts.tsv" stock-answers/replication-verdicts.tsv
  fi
  pids=()
  rep_pid=""
  if [ "$run_rep" = 1 ]; then
    (cd stock-answers && "$compare_bin" replication >"$out/replication.txt") &
    rep_pid=$!
  fi
  if [ "$shard_count" -gt 0 ]; then
    for idx in "${!shard_csvs[@]}"; do
      files_csv=${shard_csvs[$idx]}
      (
        cd stock-answers
        STOCK_ANSWERS_FILES="$files_csv" STOCK_ANSWERS_PER_FILE_DIR="$cache_dir/files" "$compare_bin" answers "$out" >"$out/shard-$idx.txt"
      ) &
      pids+=($!)
    done
  fi
  fail=0
  if [ -n "$rep_pid" ]; then
    wait "$rep_pid" || fail=1
    [ ! -f "$out/replication.txt" ] || cat "$out/replication.txt"
    [ "$fail" = 0 ] && cp stock-answers/replication-verdicts.tsv "$cache_dir/replication-verdicts.tsv"
  fi
  for pid in "${pids[@]}"; do wait "$pid" || fail=1; done
  for idx in "${!shard_csvs[@]}"; do [ ! -f "$out/shard-$idx.txt" ] || cat "$out/shard-$idx.txt"; done
  [ "$fail" = 0 ] || exit 1
  python3 tools/answer-cache.py merge server "$cache_dir" stock-answers/answers
  exit
fi
out=${TMPDIR:-/var/tmp}/stock-answers-lists
mkdir -p "$out"
if [ "${1:-}" = replication ] || [ "$#" = 0 ]; then
  # Overlap cooked content fetch with compiling the comparator.
  content & fetch_pid=$!
  ensure_compare_bin "$out" "$out/build.log"
  wait "$fetch_pid"
  if [ "$#" != 0 ]; then
    cd stock-answers
    "$compare_bin" replication
    exit
  fi
  # Full default run: shard across available cores and run replication in parallel.
  per_file="$out/full-files"
  rm -rf "$per_file"
  mkdir -p "$per_file"
  mapfile -t shard_csvs < <(python3 -c 'import os,sys
from pathlib import Path
files = sorted(Path("stock-answers/answers").glob("*.tsv"), key=lambda p: (-p.stat().st_size, p.name))
n = max(1, min(int(sys.argv[1]), len(files)))
buckets = [(0, []) for _ in range(n)]
for p in files:
    sz, lst = min(buckets, key=lambda b: b[0])
    i = buckets.index((sz, lst))
    buckets[i] = (sz + p.stat().st_size, lst + [p.name])
for _, lst in buckets:
    if lst:
        print(",".join(sorted(lst)))' "$(nproc)")
  (cd stock-answers && "$compare_bin" replication >"$out/replication.txt") &
  rep_pid=$!
  pids=()
  for idx in "${!shard_csvs[@]}"; do
    files_csv=${shard_csvs[$idx]}
    (
      cd stock-answers
      STOCK_ANSWERS_FILES="$files_csv" STOCK_ANSWERS_PER_FILE_DIR="$per_file" "$compare_bin" answers "$out" >"$out/shard-$idx.txt"
    ) &
    pids+=($!)
  done
  fail=0
  wait "$rep_pid" || fail=1
  [ ! -f "$out/replication.txt" ] || cat "$out/replication.txt"
  for pid in "${pids[@]}"; do wait "$pid" || fail=1; done
  for idx in "${!shard_csvs[@]}"; do [ ! -f "$out/shard-$idx.txt" ] || cat "$out/shard-$idx.txt"; done
  [ "$fail" = 0 ] || exit 1
  python3 -c 'import sys
from pathlib import Path
ans = Path("stock-answers/answers")
parent = ans.parent
files_dir = Path(sys.argv[1])
all_tsvs = sorted(p.name for p in ans.glob("*.tsv"))
for out_name, header, suffix in (
    ("verdicts.tsv", "function\tcolumn\tsame\tdiffer\tnot_asked\treason\tblocks_reached\tblocks_total\n", ".verdicts.tsv"),
    ("verdicts-by-subject.tsv", "subject\tfunction\tsame\tdiffer\tnot_asked\n", ".subjects.tsv"),
    ("verdicts-by-value.tsv", "subject\tvalue\tfunction\tsame\tdiffer\tnot_asked\n", ".values.tsv"),
):
    with (parent / out_name).open("w", encoding="utf-8") as out:
        out.write(header)
        for fname in all_tsvs:
            out.write((files_dir / (fname + suffix)).read_text(encoding="utf-8"))' "$per_file"
  exit
fi
ensure_compare_bin "$out" "$out/build.log"
cd stock-answers
"$compare_bin" answers "$out" "$@"
