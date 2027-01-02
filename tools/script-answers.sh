#!/usr/bin/env bash
# Runs every script of ARK's list in ARK's own interpreter and in ours, from the same start on the same inputs, and says of
# each whether all it does is the same (docs/script-answers.md):
#   bash tools/script-answers.sh                               all of them: 20 minutes on 4 cores
#   bash tools/script-answers.sh Dodo_Character_BP             the classes with this in their path
#   bash tools/script-answers.sh "moving bodies"               every animation blueprint, with what only a player's own game runs
#   bash tools/script-answers.sh --share 3 20                  one part of 20 (legacy full run)
#   bash tools/script-answers.sh --plan <folder> [all]         what the whole run on GitHub must ask (.github/workflows/scripts.yml)
#   bash tools/script-answers.sh --part 3 <folder>             one part of that plan: only ARK's half, into the folder
#   bash tools/script-answers.sh --kept <folder> [since] [all] our half on what changed since `since` (or all) + kept ARK answers
#   bash tools/script-answers.sh --ours                        only our half again, on what ARK's half wrote last time
#   bash tools/script-answers.sh --refresh-stock <path>        bypass cached stock Unicorn traces (also STOCK_ANSWERS_REFRESH=1)
# Verdicts go to stock-answers/script-verdicts.tsv; what differs, by the native function a fix would be in, is printed.
# It starts no game: ARK's program runs in an emulator. What it lacks of ARK's files comes from the free server on Steam.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.blood/bin:$HOME/.local/bin:$PATH"
cache=${STOCK_ANSWERS_CACHE:-/var/tmp/stock-answers}
out=$cache/script-runs
one=0 of=1 part="" ask=1 plan="" kept="" shelve_only="" run_kept="" number="" since="" all=""
refresh_stock=${STOCK_ANSWERS_REFRESH:-}
args=()
for arg in "$@"; do
  if [ "$arg" = "--refresh-stock" ]; then
    refresh_stock=1
  else
    args+=("$arg")
  fi
done
set -- "${args[@]}"
if [ -n "$refresh_stock" ]; then
  export STOCK_ANSWERS_REFRESH=1
fi
case "${1:-}" in
  --share) one=$2 of=$3 ;;
  --plan) plan=$(realpath -m "$2") all=${3:-} ;;
  --part) number=$2 folder=$(realpath "$3") ;;
  --shelve) shelve_only=$(realpath "$2") since=${3:-} all=${4:-} ask="" ;;
  --run-kept) run_kept=$(realpath "$2") ask="" ;;
  --kept) kept=$(realpath "$2") since=${3:-} all=${4:-} ask="" ;;
  --ours) ask="" ;;
  *) part=${1:-} ;;
esac
mkdir -p "$cache/bin" "$out"

want=$(mktemp)
trap 'rm -f "$want" "$want.before" "$want.log"' EXIT
downloader() {
  [ ! -x "$cache/steam/DepotDownloader" ] || return 0
  mkdir -p "$cache/steam"
  curl -fsSL --retry 6 --retry-all-errors -o "$cache/steam.zip" https://github.com/SteamRE/DepotDownloader/releases/download/DepotDownloader_3.4.0/DepotDownloader-linux-x64.zip
  echo "a999dec66b4850fc961bd50366696d23c2d0fad7b18790e6a5647b2f19097a53  $cache/steam.zip" | sha256sum -c --quiet -
  python3 -I -m zipfile -e "$cache/steam.zip" "$cache/steam"
  chmod +x "$cache/steam/DepotDownloader"
}
steam() { # <windows|linux> <folder>: the files $want lists
  (cd "$cache/steam" && ./DepotDownloader -app 376030 -os "$1" -dir "$2" -filelist "$want" -max-downloads 64) >"$want.log" 2>&1 || { tail -5 "$want.log"; exit 1; }
}
mod_ids=$(sed -nE 's/.*ARK_MODS:-([0-9 ]+)\}.*/\1/p' tools/runner-content.sh)
workshop() { # the Workshop mods our server runs, as it installs them, into <folder>
  local mods=$1 id waits=""
  mkdir -p "$mods"
  for id in $mod_ids; do
    [ ! -e "$mods/$id/mod.info" ] || continue
    { for try in 1 2 3; do (cd "$cache/steam" && ./DepotDownloader -app 346110 -pubfile "$id" -dir "$cache/mod-$id") >"$cache/mod-$id.log" 2>&1 && break; done
      bun tools/workshop-unpack.ts "$cache/mod-$id" "$mods" "$id" || { tail -5 "$cache/mod-$id.log"; exit 1; }
      rm -rf "$cache/mod-$id" "$cache/mod-$id.log"; } &
    waits="$waits $!"
  done
  for id in $waits; do wait "$id"; done
}

if [ -n "$plan" ]; then
  # Steam says what each of ARK's files hashes to and which version of a mod is out, without sending either.
  downloader
  mkdir -p "$plan"
  rm -rf "$cache/listed"
  (cd "$cache/steam" && ./DepotDownloader -app 376030 -os linux -dir "$cache/listed" -manifest-only) >"$want.log" 2>&1 || { tail -5 "$want.log"; exit 1; }
  mv "$cache"/listed/manifest_376031_*.txt "$plan/manifest.txt"
  asks=() n=0
  for id in $mod_ids; do asks+=(--data "publishedfileids[$n]=$id") n=$((n + 1)); done
  curl -fsSL --retry 6 --retry-all-errors --data "itemcount=$n" "${asks[@]}" https://api.steampowered.com/ISteamRemoteStorage/GetPublishedFileDetails/v1/ |
    jq -er '.response.publishedfiledetails[] | "\(.publishedfileid) \(.hcontent_file // error("no version"))"' >"$plan/mods.txt"
  python3 stock-answers/kept_answers.py plan "$plan" "$plan/last.tsv" "$plan/index.tsv" "$plan/manifest.txt" "$plan/mods.txt" $all
  exit
fi

# Our own programs: the reader of cooked files and the one of symbols (only asking the game needs them).
bpvm_bin=${BPVM:-}
bpvm_build_key() {
  {
    blood --version
    printf 'profile=%s\n' "$1"
    LC_ALL=C bash -c '
      for f in blood-ark-bpvm/*.blood blood-ark-bpvm/c/*.c blood-ark-bpvm/package.blood blood-ark-bpvm/package.lock \
        bin/blood-ark-bpvm/*.blood bin/blood-ark-bpvm/package.blood \
        blood-ark-core/*.blood blood-ark-core/package.blood blood-ark-core/package.lock \
        workspace.blood package.lock; do
        case "$f" in *_tests.blood) continue ;; esac
        [ -e "$f" ] && printf "%s\n" "$f"
      done
    ' | xargs sha256sum
  } | sha256sum | cut -c1-16
}
ensure_bpvm() {
  if [ -n "$bpvm_bin" ]; then
    export BPVM=$bpvm_bin
    return 0
  fi
  local profile=release flag=--release
  if [ -n "$part" ] && [ "$part" != "moving bodies" ]; then
    profile=dev flag=--dev
  fi
  local key shared_dir shared_bin tmp
  key=$(bpvm_build_key "$profile")
  shared_dir=${OPENARK_TOOLS_CACHE:-/insta_volume/box-cache/openark-tools}
  bpvm_bin=$cache/bin/bpvm-$profile-$key
  shared_bin=$shared_dir/bpvm-$profile-$key
  if [ ! -x "$bpvm_bin" ] && [ -x "$shared_bin" ]; then
    bpvm_bin=$shared_bin
  elif [ ! -x "$bpvm_bin" ]; then
    mkdir -p "$cache/bin"
    (
      flock 9
      if [ -x "$bpvm_bin" ] || [ -x "$shared_bin" ]; then exit 0; fi
      tmp=$bpvm_bin.$$.part
      if ! (cd bin/blood-ark-bpvm && blood build "$flag" -o "$tmp" >&2); then
        blood pkg fetch >&2
        if ! (cd bin/blood-ark-bpvm && blood build "$flag" -o "$tmp" >&2); then
          rm -f "$tmp"
          exit 1
        fi
      fi
      mv -f "$tmp" "$bpvm_bin"
      if [ -d "$shared_dir" ] && [ -w "$shared_dir" ]; then
        ln -f "$bpvm_bin" "$shared_bin.$$.part" 2>/dev/null || cp -f "$bpvm_bin" "$shared_bin.$$.part" 2>/dev/null || true
        [ ! -e "$shared_bin.$$.part" ] || mv -f "$shared_bin.$$.part" "$shared_bin" 2>/dev/null || rm -f "$shared_bin.$$.part"
      fi
    ) 9>"$bpvm_bin.lock"
    if [ ! -x "$bpvm_bin" ] && [ -x "$shared_bin" ]; then
      bpvm_bin=$shared_bin
    fi
  fi
  export BPVM=$bpvm_bin
}
# Only asking the game needs the cooked-file and symbol readers.
if [ -n "$ask" ] && ! command -v openark >/dev/null; then
  mkdir -p "$HOME/.local/bin"
  # From the root: the workspace in blood/ is the panel's alone.
  blood pkg fetch >/dev/null 2>&1 || true
  blood build --release blood/cli -o "$HOME/.local/bin/openark" >&2
fi
if [ -n "$ask" ] && ! command -v binary-decompile >/dev/null; then
  git clone -q --depth 1 https://github.com/Noisemaker111/binary-decompile "$cache/binary-decompile"
  (cd "$cache/binary-decompile" && blood pkg update >/dev/null 2>&1 && { blood pkg fetch >/dev/null 2>&1 || true; } && blood build --release -o "$HOME/.local/bin/binary-decompile" >&2)
fi

if [ -n "$number" ]; then
  export ONLY_SCRIPTS=$folder/only.tsv
  awk -F'\t' -v part="$number" '$1 == part { print $2 "\t" $3 }' "$folder/ask.tsv" >"$ONLY_SCRIPTS"
fi
if [ -n "$ask" ]; then
  venv=$cache/venv
  [ -x "$venv/bin/python" ] || { python3 -m venv "$venv" && "$venv/bin/pip" install -q unicorn==2.1.4 capstone==5.0.7; }
  if [ -z "${ARK_CONTENT:-}" ]; then
    export ARK_DIR=${ARK_DIR:-$cache/server} ARK_CONTENT=$cache/content/ShooterGame/Content
    downloader
    if [ ! -e "$ARK_DIR/ShooterGame/Binaries/Win64/ShooterGameServer.pdb" ]; then
      echo 'regex:(?i)^ShooterGame[/\\]Binaries[/\\]Win64[/\\]ShooterGameServer\.(exe|pdb)$' >"$want"
      steam windows "$ARK_DIR"
    fi
    # The Workshop mods, when a class of theirs is asked about.
    missing_files() { "$venv/bin/python" stock-answers/script_questions.py files "$one" "$of" "$part" >"$want"; }
    missing_files
    if grep -q '^ShooterGame/Content/Mods/' "$want"; then
      workshop "$ARK_CONTENT/Mods"
      missing_files
    fi
    # Recompute only after fetching files. A class can name parents and other classes.
    : >"$want.before"
    while grep -q . "$want" && ! cmp -s "$want" "$want.before"; do
      cp "$want" "$want.before"
      steam linux "$cache/content"
      missing_files
    done
  fi
  rm -f "$out"/*.gz
  bpvm_pid=""
  if [ -z "$number" ] && [ -z "$bpvm_bin" ]; then
    ensure_bpvm &
    bpvm_pid=$!
  fi
  # What is worked out from ARK's program once is kept, so the first process does it alone.
  [ -e "$cache/worked-out" ] || { "$venv/bin/python" stock-answers/script_questions.py prime && touch "$cache/worked-out"; }
  asked=() cores=$(nproc)
  for k in $(seq 0 $((cores - 1))); do
    "$venv/bin/python" stock-answers/script_questions.py ask $((one + k * of)) $((of * cores)) "$part" "$out/$k.gz" &
    asked+=($!)
  done
  for each in "${asked[@]}"; do wait "$each"; done
  [ -z "$bpvm_pid" ] || wait "$bpvm_pid"
fi
if [ -n "$number" ]; then
  for k in $(seq 0 $((cores - 1))); do mv "$out/$k.gz" "$folder/part-$number-$k.gz"; done
  exit
fi
if [ -n "$shelve_only" ] || [ -n "$kept" ]; then
  # ARK's half of every script, on sixteen shelves: merge new part-*.gz into .xz + index.tsv and prepare run/need files.
  shelf_dir=${shelve_only:-$kept}
  export kept=$shelf_dir content=${ARK_CONTENT:-$cache/content/ShooterGame/Content} out
  python3 stock-answers/kept_answers.py reach "$kept" "$kept/last.tsv" "$since" $all
  rm -f "$out"/run-*.txt "$out"/need-*.txt "$out"/verdicts-*.tsv "$kept"/index-*.tsv
  prepare_shelf() {
    set -euo pipefail
    local mode old=$out/old-$1.txt now=$out/now-$1.txt
    mode=$(python3 stock-answers/kept_answers.py touch "$1" "$kept")
    if [ "$mode" = skip ]; then
      : >"$out/run-$1.txt"
      : >"$out/need-$1.txt"
      return 0
    fi
    if [ -e "$kept/$1.xz" ]; then xz -dc "$kept/$1.xz" >"$old"; else : >"$old"; fi
    if [ "$mode" = write ]; then
      python3 stock-answers/kept_answers.py shelve "$1" "$kept" "$old" "$out/run-$1.txt" "$out/need-$1.txt" $(find "$kept" -maxdepth 1 -name 'part-*.gz' | sort) >"$now"
      xz -2 -c "$now" >"$kept/$1.xz.part" && mv "$kept/$1.xz.part" "$kept/$1.xz"
      rm -f "$now"
    else
      python3 stock-answers/kept_answers.py shelve "$1" "$kept" "$old" "$out/run-$1.txt" "$out/need-$1.txt" >/dev/null
    fi
    rm -f "$old"
  }
  export -f prepare_shelf
  seq 0 15 | xargs -P "$(nproc)" -I{} bash -c 'prepare_shelf {}'
  python3 stock-answers/kept_answers.py index "$kept"
  rm -f "$kept"/part-*.gz
  if [ -n "$shelve_only" ]; then exit 0; fi
  run_kept=$kept
fi
missing_replay_files() {
  python3 stock-answers/kept_answers.py missing "$content" "$@" >"$want.before"
}
require_replay_files() {
  missing_replay_files "$@"
  if [ -s "$want.before" ] && [ -z "${ARK_CONTENT:-}" ]; then
    downloader
    # Trace package names have no extension. The depot contains the asset or map.
    awk '{ print "ShooterGame/Content/" $0 ".uasset"; print "ShooterGame/Content/" $0 ".umap" }' "$want.before" >"$want"
    steam linux "$cache/content"
    missing_replay_files "$@"
    if grep -q '^Mods/' "$want.before"; then
      workshop "$content/Mods"
      missing_replay_files "$@"
    fi
  fi
  if [ -s "$want.before" ]; then
    echo "Missing $(wc -l <"$want.before") script replay packages under $content" >&2
    head -20 "$want.before" >&2
    exit 1
  fi
}
if [ -n "$run_kept" ]; then
  export kept=$run_kept content=${ARK_CONTENT:-$cache/content/ShooterGame/Content} out
  if [ -z "${ARK_CONTENT:-}" ]; then
    sort -u "$out"/need-*.txt >"$want.before"
    grep -v '^MODS$' "$want.before" >"$want" || true
    if [ -s "$want" ] || grep -qx 'MODS' "$want.before"; then
      downloader
      here=""
      if [ -s "$want" ]; then steam linux "$cache/content" & here=$!; fi
      if grep -qx 'MODS' "$want.before"; then workshop "$content/Mods"; fi
      [ -z "$here" ] || wait "$here"
    fi
  else
    require_replay_files "$out"/run-*.txt
  fi
  ensure_bpvm
  run_shelf() {
    set -euo pipefail
    if [ -s "$out/run-$1.txt" ]; then
      "$BPVM" script-answers "$content" "$out/run-$1.txt" >"$out/verdicts-$1.tsv"
    else
      : >"$out/verdicts-$1.tsv"
    fi
    rm -f "$out/run-$1.txt" "$out/need-$1.txt"
  }
  export -f run_shelf
  seq 0 15 | xargs -P "$(nproc)" -I{} bash -c 'run_shelf {}'
  python3 stock-answers/kept_answers.py merge "$kept" "$kept/last.tsv" stock-answers/script-verdicts.tsv "$kept/client-last.tsv" client-answers/script-verdicts.tsv "$out"/verdicts-*.tsv
  rm -f "$out"/verdicts-*.tsv
  exit
fi
ensure_bpvm
content=${ARK_CONTENT:-$cache/content/ShooterGame/Content}
: >"$out/now.txt"
for each in "$out"/*.gz; do
  [ -e "$each" ] || continue
  gunzip -c "$each" >>"$out/now.txt"
done
# A saved trace can come from another machine or an older, partial content cache.
# Resolve the same recorded package chains as the CI shelves before comparing.
if [ -z "$ask" ]; then
  [ -s "$out/now.txt" ] || { echo "No saved script questions in $out" >&2; exit 1; }
  require_replay_files "$out/now.txt"
fi
if [ -s "$out/now.txt" ]; then
  "$bpvm_bin" script-answers "$content" "$out/now.txt" >stock-answers/script-verdicts.tsv
else
  : >stock-answers/script-verdicts.tsv
fi
rm -f "$out/now.txt"
"$bpvm_bin" script-verdicts stock-answers/script-verdicts.tsv
