if [[ $phase != ask ]]; then
  if [[ "FAsyncAudioDecompressWorker::DoWork" == *"${1:-}"* ]]; then
    how=--release
    # The players' recordings may not be on GitHub: there the numbers count that this checkout's code gave on a T3 box. Asked about
    # everything, nothing is fetched for them either.
    [ -z "${1:-}" ] || [ -z "$(git config --get-urlmatch http.proxy https://github.com/ || true)" ] || bash tools/player-files.sh
    export RECORDINGS_KEPT=$PWD/client-answers/recording-samples.tsv
    RECORDINGS_CODE=$(cat blood-ark-client/{vorbis,ue4_audio,stock_answers_recordings}.blood client-answers/answers/player_recordings.tsv | sha256sum | cut -c1-16)
    export RECORDINGS_CODE
  fi
  return 0
fi
# The libraries the game reads its recordings with, from the free server's package, and a maker of recordings to ask with.
voices=$HOME/.cache/openark/vorbis
[[ " ${*:-player_recordings} " != *" player_recordings "* ]] || bash tools/player-files.sh
if [[ " ${*:-recordings} " == *"recordings "* ]]; then
  command -v oggenc >/dev/null || sudo apt-get install -y -q vorbis-tools
  if [ ! -e "$voices/files/Engine" ]; then
    want=$(mktemp)
    echo 'regex:^Engine/Binaries/ThirdParty/(Ogg|Vorbis)/Win64/.*\.dll$' >"$want"
    ARK_OS=windows ARK_SERVER_DIR=$voices/files ARK_FILES=$want ARK_MODS=" " bash tools/runner-content.sh
    rm -f "$want"
  fi
fi
