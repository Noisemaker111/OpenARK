#!/usr/bin/env bash
# Proves every recording and every mesh's shape of the player's copy in T3's private folder (tools/player-files.sh fetches it, and
# again when a fuller one lies there): ARK's own reader on each, then ours, every sample, point and triangle. What goes in git is sums.
#   bash tools/prove-player-copy.sh
set -euo pipefail
cd "$(dirname "$0")/.."
bash tools/client-answers.sh ask player_recordings player_meshes
bash tools/client-answers.sh FAsyncAudioDecompressWorker::DoWork
bash tools/client-answers.sh FStaticMeshLODResources::Serialize
git status --short client-answers/answers/player_{recordings,meshes}.tsv client-answers/{recording-samples,mesh-shapes}.tsv
