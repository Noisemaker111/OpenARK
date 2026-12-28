#!/usr/bin/env bash
# Proves every recording of the player's copy in T3's private folder (tools/player-files.sh fetches it, and again when a fuller one
# lies there): ARK's own decoder on each, then ours, every sample. What goes in git is sums, never a sample.
#   bash tools/prove-player-copy.sh
set -euo pipefail
cd "$(dirname "$0")/.."
bash tools/client-answers.sh ask player_recordings
bash tools/client-answers.sh FAsyncAudioDecompressWorker::DoWork
git status --short client-answers/answers/player_recordings.tsv client-answers/recording-samples.tsv
