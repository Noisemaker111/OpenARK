[[ $phase == ask ]] || return 0
# The sky sequences the sky library is asked with, from ARK's free server: 30 MB.
skies=$HOME/.cache/openark/sky/sequences
if [[ "${1:-}" =~ ^(sky|clouds)$ ]] && [ ! -e "$skies" ]; then
  want=$(mktemp)
  echo 'regex:^ShooterGame/Content/.*/(Sky|TrueSky|SkyTest)/[^/]*\.uasset$' >"$want"
  ARK_SERVER_DIR=$skies ARK_FILES=$want ARK_MODS=" " bash tools/runner-content.sh
  rm -f "$want"
fi
