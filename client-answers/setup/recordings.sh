if [[ $phase != ask ]]; then
  if [[ "FAsyncAudioDecompressWorker::DoWork FOpusAudioInfo::StreamCompressedData" == *"${1:-}"* ]]; then
    how=--release
    # The players' recordings may not be on GitHub: there the numbers count that this checkout's code gave on a T3 box. Asked about
    # everything, nothing is fetched for them either.
    [ -z "${1:-}" ] || [ -z "$(git config --get-urlmatch http.proxy https://github.com/ || true)" ] || bash tools/player-files.sh --compare
    export RECORDINGS_KEPT=$PWD/client-answers/recording-samples.tsv
    source tools/player-answer-stamps.sh
    RECORDINGS_CODE=$(recording_reader_stamp)
    export RECORDINGS_CODE
  fi
  return 0
fi
# The libraries the game reads its recordings with, from the free server's package, and a maker of recordings to ask with.
voices=$HOME/.cache/openark/vorbis
[[ " ${*:-player_recordings} " != *" player_recordings "* ]] || bash tools/player-files.sh
if [[ " ${*:-recordings} " == *" recordings "* ]]; then
  command -v oggenc >/dev/null || sudo apt-get install -y -q vorbis-tools
fi
if [[ " ${*:-recordings} " == *"recordings "* ]]; then
  if [ ! -e "$voices/files/Engine" ]; then
    want=$(mktemp)
    echo 'regex:^Engine/Binaries/ThirdParty/(Ogg|Vorbis)/Win64/.*\.dll$' >"$want"
    ARK_OS=windows ARK_SERVER_DIR=$voices/files ARK_FILES=$want ARK_MODS=" " bash tools/runner-content.sh
    rm -f "$want"
  fi
fi
