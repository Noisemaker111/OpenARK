#!/usr/bin/env bash
# Proves every recording and every mesh's shape, skinned and breakable ones too, of the player's copy in T3's private folder (tools/player-files.sh fetches it, and
# again when a fuller one lies there): ARK's own reader on each, then ours, every sample, point and triangle. What goes in git is sums.
#   bash tools/prove-player-copy.sh
set -euo pipefail
cd "$(dirname "$0")/.."
# For a large private tar read one bounded part at a time. This path needs
# neither the server's meshes nor the Island maps. See docs/client-answers/meshes.md.
if [[ ${1:-} == --manifest ]]; then exec python3 client-answers/player_batch.py --manifest; fi
if (( $# )); then
  home=/var/tmp/openark-player-copy
  mkdir -p "$home"
  exec 9>"$home/index.lock"
  flock -n 9 || { echo "Another player-copy comparison is running." >&2; exit 1; }
  if [[ -e "$home/files" || -L "$home/files" ]]; then
    echo "A private player copy is already mounted at $home/files. Leaving it untouched." >&2
    exit 1
  fi
  cache=${STOCK_ANSWERS_CACHE:-/var/tmp/stock-answers}
  venv=$cache/venv
  [[ -x $venv/bin/python ]] || python3 -m venv "$venv"
  "$venv/bin/python" -c 'import capstone, unicorn' 2>/dev/null ||
    "$venv/bin/pip" install -q capstone==5.0.7 unicorn==2.1.4
  phase=ask
  source client-answers/setup/recordings.sh batch_recordings
  source tools/player-answer-stamps.sh
  SHAPES_CODE=$(mesh_reader_stamp)
  RECORDINGS_CODE=$(recording_reader_stamp)
  export SHAPES_CODE RECORDINGS_CODE
  stock_key=$({
    blood --version
    printf 'profile=dev cc=%s tc=%s\n' "${BLOOD_CC:-}" "${BLOOD_TOOLCHAIN:-}"
    find -L blood-ark-client blood-ark-bpvm blood-ark-core blood-ark-frame workspace.blood package.lock \
      -name .blood -prune -o -type f \( -name '*.blood' -o -name '*.c' -o -name '*.h' -o -name 'package.lock' \) \
      ! -name '*_tests.blood' -print 2>/dev/null | LC_ALL=C sort -u | xargs sha256sum
  } | sha256sum | cut -c1-16)
  shared_dir=${OPENARK_TOOLS_CACHE:-/insta_volume/box-cache/openark-tools}
  reader_bin=$cache/bin/client-stock-$stock_key
  shared_bin=$shared_dir/client-stock-$stock_key
  if [ ! -x "$reader_bin" ] && [ -x "$shared_bin" ]; then
    reader_bin=$shared_bin
  elif [ ! -x "$reader_bin" ]; then
    mkdir -p "$cache/bin"
    (
      flock 9
      if [ -x "$reader_bin" ] || [ -x "$shared_bin" ]; then exit 0; fi
      jobs=${BLOOD_JOBS:-}
      if [ -z "$jobs" ] && [ -r /proc/meminfo ]; then
        mem_kb=$(awk '/^MemTotal:/ {print $2; exit}' /proc/meminfo)
        if [ "${mem_kb:-0}" -gt 0 ] && [ "$mem_kb" -le 12582912 ]; then jobs=1; fi
      fi
      tmp=$reader_bin.$$.part
      if ! (cd blood-ark-client && env ${jobs:+"BLOOD_JOBS=$jobs"} blood build --dev blood_ark_client_stock.main -o "$tmp"); then
        (cd blood-ark-client && blood pkg fetch || true)
        (cd blood-ark-client && env ${jobs:+"BLOOD_JOBS=$jobs"} blood build --dev blood_ark_client_stock.main -o "$tmp") || { rm -f "$tmp"; exit 1; }
      fi
      mv -f "$tmp" "$reader_bin"
      if [ -d "$shared_dir" ] && [ -w "$shared_dir" ]; then
        ln -f "$reader_bin" "$shared_bin.$$.part" 2>/dev/null || cp -f "$reader_bin" "$shared_bin.$$.part" 2>/dev/null || true
        [ ! -e "$shared_bin.$$.part" ] || mv -f "$shared_bin.$$.part" "$shared_bin" 2>/dev/null || rm -f "$shared_bin.$$.part"
      fi
    ) 9>"$reader_bin.lock"
    if [ ! -x "$reader_bin" ] && [ -x "$shared_bin" ]; then reader_bin=$shared_bin; fi
  fi
  if [[ " $* " == *" --private "* ]]; then
    source tools/private-files.sh
    export PLAYER_TAR="$from/player-copy.tar"
  fi
  exec "$venv/bin/python" client-answers/player_batch.py --client "$reader_bin" "$@"
fi
bash tools/client-answers.sh ask player_recordings meshes skinned_meshes
bash tools/client-answers.sh FAsyncAudioDecompressWorker::DoWork
# Every kind of mesh in one run: their sums share one file, which counts for one state of our readers.
bash tools/client-answers.sh Mesh
git status --short client-answers/answers/{player_recordings,meshes,skinned_meshes}.tsv client-answers/{recording-samples,mesh-shapes}.tsv
