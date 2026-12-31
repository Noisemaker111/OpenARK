#!/usr/bin/env bash
# Compares our client with ARK's own functions, on inputs where ARK's own function gave the answer:
#   bash tools/client-answers.sh                                   every function
#   bash tools/client-answers.sh FConvexVolume::IntersectSphere    one, by its name or a part of it
#   bash tools/client-answers.sh ask [family ...]                 refresh the answers
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.blood/bin:$PATH"
setup() {
  local phase=$1 hook
  shift
  for hook in client-answers/setup/*.sh; do
    source "$hook"
  done
}
if [ "${1:-}" = ask ]; then
  shift
  venv=${STOCK_ANSWERS_CACHE:-/var/tmp/stock-answers}/venv
  [ -x "$venv/bin/python" ] || { python3 -m venv "$venv" && "$venv/bin/pip" install -q unicorn==2.1.4 capstone==5.0.7; }
  "$venv/bin/python" -c "import numpy" 2>/dev/null || "$venv/bin/pip" install -q numpy==2.5.5
  setup ask "$@"
  exec "$venv/bin/python" client-answers/ask.py "$@"
fi
if [ "${1:-}" = --cached ]; then
  cache_dir=$(realpath -m "${2:?usage: client-answers.sh --cached <cache-dir> [prev-commit] [all]}")
  prev=${3:-}
  all=${4:-}
  out=${TMPDIR:-/var/tmp}/client-answers-lists
  mkdir -p "$out" "$cache_dir/files"
  python3 tools/answer-cache.py plan client "$cache_dir" "$prev" "$(nproc)" "$all"
  need_steam=$(python3 -c 'import json,sys; print(" ".join(json.load(open(sys.argv[1]))["need_steam"]))' "$cache_dir/plan.json")
  shard_count=$(python3 -c 'import json,sys; print(len(json.load(open(sys.argv[1]))["shards"]))' "$cache_dir/plan.json")
  # Export kept-answer verification hashes (cheap local sha256s, no Steam downloads).
  export SHADERS_KEPT=$PWD/client-answers/shader-verdicts.tsv
  export SHADERS_CODE=$(bash tools/shader-answers.sh --code)
  export SHADER_MAP_KEPT=$PWD/client-answers/shader-map.tsv
  export SHADER_MAP_CODE=$(cat blood-ark-client/{shader_map,shader_types,stock_answers_shaders}.blood | sha256sum | cut -c1-16)
  export CARD_KEPT=$PWD/client-answers/card-moves.tsv
  export CARD_CODE=$(cd blood-ark-client && ls particle_*.blood gpu_particles.blood dxbc*.blood wgpu*.blood stock_answers_effects.blood | grep -v _tests | xargs cat ../client-answers/answers/effects.tsv | sha256sum | cut -c1-16)
  export SHAPES_KEPT=$PWD/client-answers/mesh-shapes.tsv
  export SHAPES_CODE=$(cat blood-ark-client/{ue4_mesh,ue4_skel,stock_answers_meshes,stock_answers_skinned}.blood | sha256sum | cut -c1-16)
  export RECORDINGS_KEPT=$PWD/client-answers/recording-samples.tsv
  source tools/player-answer-stamps.sh
  export RECORDINGS_CODE=$(recording_reader_stamp)
  fetch_pids=()
  if [ -n "$need_steam" ]; then
    # Ensure DepotDownloader exists once before parallel asset fetches.
    steam=${ARK_DOWNLOADER:-/opt/depotdownloader}
    [ -w "$steam" ] || mkdir -p "$steam" 2>/dev/null || { sudo mkdir -p "$steam" && sudo chown "$(id -un)" "$steam"; }
    if [ ! -x "$steam/DepotDownloader" ]; then
      zip=$(mktemp)
      curl -fsSL "https://github.com/SteamRE/DepotDownloader/releases/download/DepotDownloader_3.4.0/DepotDownloader-linux-x64.zip" -o "$zip"
      python3 -m zipfile -e "$zip" "$steam"
      chmod +x "$steam/DepotDownloader"
      rm -f "$zip"
    fi
    for group in $need_steam; do
      case "$group" in
        effects) bash tools/effect-files.sh & fetch_pids+=($!) ;;
        materials) bash tools/material-files.sh & fetch_pids+=($!) ;;
        meshes) bash tools/mesh-files.sh & fetch_pids+=($!) ;;
        poses) bash tools/pose-files.sh & fetch_pids+=($!) ;;
        screens) bash tools/screen-files.sh & fetch_pids+=($!) ;;
      esac
    done
  fi
  if [ "$shard_count" -gt 0 ]; then
    (cd blood-ark-client && { blood pkg fetch >/dev/null 2>&1 || true; } && blood build --dev blood_ark_client_stock.main -o "$out/client" >"$out/build.log" 2>&1 || { cat "$out/build.log" >&2; exit 1; })
  fi
  fetch_fail=0
  for pid in "${fetch_pids[@]}"; do wait "$pid" || fetch_fail=1; done
  [ "$fetch_fail" = 0 ] || exit 1
  if [ "$shard_count" -gt 0 ]; then
    pids=()
    for idx in $(seq 0 $((shard_count - 1))); do
      files_csv=$(python3 -c 'import json,sys; print(",".join(json.load(open(sys.argv[1]))["shards"][int(sys.argv[2])]))' "$cache_dir/plan.json" "$idx")
      (
        cd blood-ark-client
        CLIENT_ANSWERS_FILES="$files_csv" CLIENT_ANSWERS_PER_FILE_DIR="$cache_dir/files" CLIENT_ANSWERS_SKIP_OURS=1 "$out/client" stock-answers ../client-answers/answers "$out" >"$out/shard-$idx.txt"
      ) &
      pids+=($!)
    done
    fail=0
    for pid in "${pids[@]}"; do wait "$pid" || fail=1; done
    for idx in $(seq 0 $((shard_count - 1))); do [ ! -f "$out/shard-$idx.txt" ] || cat "$out/shard-$idx.txt"; done
    [ "$fail" = 0 ] || exit 1
  fi
  python3 tools/answer-cache.py merge client "$cache_dir" client-answers/answers
  exit
fi
out=${TMPDIR:-/var/tmp}/client-answers-lists
mkdir -p "$out"
if [ $# -eq 0 ] || [[ "${1:-}" != *"::"* ]]; then
  setup compare "$@"
fi
# Keep the developer executable separate from shader and release builds. Comparisons
# in other checkouts share TMPDIR, but their binaries and build receipts must not.
build="$out/dev-$(printf '%s' "$PWD" | sha256sum | cut -c1-24)"
mkdir -p "$build"
# The client package and its local package dependencies (package.blood), plus the
# workspace and root lock that pin its packages. Fetched packages live in the
# toolchain's cache on Blood 0.0.28, so they are keyed by the lock, not .blood/pkgs.
client_deps=(blood-ark-client blood-ark-bpvm blood-ark-core blood-ark-frame workspace.blood package.lock)
client_inputs() {
  # Include removals and edits that preserve mtime, native sources, the BPVM,
  # fetched package locks, the workspace lock and the actual compiler. Never
  # descend into build stores.
  {
    local blood_bin real_bin
    blood_bin=$(command -v blood || true)
    printf 'blood=%s\0' "$blood_bin"
    if [ -n "$blood_bin" ]; then
      real_bin=$(realpath -e -- "$blood_bin" 2>/dev/null || printf '%s' "$blood_bin")
      printf 'real=%s\0' "$real_bin"
      stat -Lc 'bin %n %s %Y' -- "$blood_bin" "$real_bin" 2>/dev/null || true
      sha256sum -- "$blood_bin" 2>/dev/null || true
    fi
    if [ -n "${BLOOD_REAL_BIN:-}" ]; then
      printf 'env-real=%s\0' "$BLOOD_REAL_BIN"
      [ -e "$BLOOD_REAL_BIN" ] && stat -Lc 'env %n %s %Y' -- "$BLOOD_REAL_BIN" 2>/dev/null || true
    fi
    blood --version
    printf '%s\0' "$PWD" "${BLOOD_CC:-}" "${BLOOD_TOOLCHAIN:-}"
    local deps=()
    for dep in "${client_deps[@]}"; do
      [ -e "$dep" ] && deps+=("$dep")
    done
    find -L "${deps[@]}" \
      -name .blood -prune -o -type f -printf '%p %D %i %s %T@ %C@\0' | LC_ALL=C sort -z || return 1
  } | sha256sum
}
# Expand glob patterns in CLIENT_ANSWERS_FILES against client-answers/answers/ so
# e.g. CLIENT_ANSWERS_FILES="native-*.tsv" works without silently matching nothing.
if [ -n "${CLIENT_ANSWERS_FILES:-}" ]; then
  case "$CLIENT_ANSWERS_FILES" in
    *'*'*|*'?'*|*'['*)
      expanded=()
      IFS=',' read -r -a _caf_parts <<<"$CLIENT_ANSWERS_FILES"
      for _caf_pat in "${_caf_parts[@]}"; do
        [ -n "$_caf_pat" ] || continue
        _caf_matched=()
        for _caf_path in client-answers/answers/$_caf_pat; do
          [ -f "$_caf_path" ] && _caf_matched+=("${_caf_path##*/}")
        done
        if [ "${#_caf_matched[@]}" -gt 0 ]; then
          expanded+=("${_caf_matched[@]}")
        else
          expanded+=("$_caf_pat")
        fi
      done
      CLIENT_ANSWERS_FILES=$(IFS=','; printf '%s' "${expanded[*]}")
      export CLIENT_ANSWERS_FILES
      ;;
  esac
fi
(
  flock 9
  current=$(client_inputs)
  if [ ! -x "$build/client" ] || [ ! -f "$build/inputs" ] || \
     [ "$current" != "$(<"$build/inputs")" ]; then
    (cd blood-ark-client && blood pkg fetch) >"$build/build.log" 2>&1 || { cat "$build/build.log" >&2; exit 1; }
    before=$(client_inputs)
    (cd blood-ark-client && blood build --dev blood_ark_client_stock.main -o "$build/client.next") >>"$build/build.log" 2>&1 || { cat "$build/build.log" >&2; exit 1; }
    after=$(client_inputs)
    if [ "$before" != "$after" ]; then echo "Client inputs changed during the build" >&2; exit 1; fi
    rm -f "$build/inputs"
    mv "$build/client.next" "$build/client"
    printf '%s\n' "$after" >"$build/inputs"
  fi
) 9>"$build/lock"
cd blood-ark-client
"$build/client" stock-answers ../client-answers/answers "$out" "$@"
