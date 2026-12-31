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
  (cd blood-ark-client && blood build --dev blood_ark_client_stock.main -o "$cache/player-reader")
  if [[ " $* " == *" --private "* ]]; then
    source tools/private-files.sh
    export PLAYER_TAR="$from/player-copy.tar"
  fi
  exec "$venv/bin/python" client-answers/player_batch.py --client "$cache/player-reader" "$@"
fi
bash tools/client-answers.sh ask player_recordings meshes skinned_meshes
bash tools/client-answers.sh FAsyncAudioDecompressWorker::DoWork
# Every kind of mesh in one run: their sums share one file, which counts for one state of our readers.
bash tools/client-answers.sh Mesh
git status --short client-answers/answers/{player_recordings,meshes,skinned_meshes}.tsv client-answers/{recording-samples,mesh-shapes}.tsv
