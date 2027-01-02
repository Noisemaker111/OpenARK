#!/usr/bin/env bash
# Puts the game's own files of all its animation sequences, montages, blend spaces and animation blueprints and the skeletons they move in /var/tmp/openark-poses,
# those that are not there yet: 0.9 GB from ARK's free server, whose files hold the same numbers as the game's. ARK and our
# client both pose every one of them (`client-answers.sh UAnimSequence::GetAnimationPose`, `... SlotEvaluatePose`). Nothing of
# ARK starts.
set -euo pipefail
cd "$(dirname "$0")/.."
to=/var/tmp/openark-poses
shared=${OPENARK_CLIENT_ASSETS:-/insta_volume/box-cache/openark-client-assets}/openark-poses
if [ ! -e "$to" ] && [ -s "$shared.tar.zst" ] && command -v zstd >/dev/null 2>&1; then
  stage=${OPENARK_LOCAL_ASSETS:-/var/tmp/openark-client-assets}/openark-poses
  if [ ! -d "$stage" ]; then
    part=$stage.part.$$
    rm -rf "$part"
    mkdir -p "$part"
    tar --zstd -xf "$shared.tar.zst" -C "$part"
    mv "$part" "$stage"
  fi
  ln -sfn "$stage" "$to"
fi
if [ ! -e "$to" ] && [ -d "$shared" ] && [ -n "$(ls -A "$shared" 2>/dev/null)" ]; then
  ln -sfn "$shared" "$to"
fi
if [ -z "${ARK_DOWNLOADER:-}" ] && [ -x /insta_volume/stock-answers/steam/DepotDownloader ]; then
  export ARK_DOWNLOADER=/insta_volume/stock-answers/steam
fi
if [ -z "${ARK_DOWNLOADER:-}" ] && [ ! -w /opt/depotdownloader ]; then
  sudo mkdir -p /opt/depotdownloader && sudo chown "$(id -un)" /opt/depotdownloader
fi
want=$(mktemp)
trap 'rm -f "$want"' EXIT
{
  grep -P '^moving picture\t/' ark-client-list/stock.tsv | grep -E '\b(AnimSequence|AnimMontage|(AimOffset)?BlendSpace(1D)?|AnimBlueprintGeneratedClass)\b' | cut -f2 | sed 's/ (.*//'
  # The skeletons they name, as `animation-files.sh` read them.
  cat client-answers/skeletons.txt
} | sed -e 's#^/Game/#ShooterGame/Content/#' -e 's#^/Engine/#Engine/Content/#' -e 's#$#.uasset#' | sort -u | while read -r file; do [ -e "$to/$file" ] || echo "$file"; done >"$want"
[ -s "$want" ] || exit 0
part=$to.more
rm -rf "$part"
ARK_SERVER_DIR=$part ARK_FILES=$want ARK_MODS=" " bash tools/runner-content.sh
mkdir -p "$to"
cp -rlf "$part"/. "$to"/
rm -rf "$part"
