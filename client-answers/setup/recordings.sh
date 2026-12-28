[[ $phase == ask ]] || return 0
# The libraries the game reads its recordings with, from the free server's package, and a maker of recordings to ask with.
voices=$HOME/.cache/openark/vorbis
if [[ " ${*:-recordings} " == *" recordings "* ]]; then
  command -v oggenc >/dev/null || sudo apt-get install -y -q vorbis-tools
  if [ ! -e "$voices/files/Engine" ]; then
    want=$(mktemp)
    echo 'regex:^Engine/Binaries/ThirdParty/(Ogg|Vorbis)/Win64/.*\.dll$' >"$want"
    ARK_OS=windows ARK_SERVER_DIR=$voices/files ARK_FILES=$want ARK_MODS=" " bash tools/runner-content.sh
    rm -f "$want"
  fi
fi
