#!/usr/bin/env bash
# Puts the game's own files of all its animation sequences and the skeletons they move in /var/tmp/openark-poses, once: 0.8 GB
# from ARK's free server, whose files hold the same numbers as the game's. ARK and our client both pose every one of them
# (`client-answers.sh UAnimSequence::GetAnimationPose`). Nothing of ARK starts.
set -euo pipefail
cd "$(dirname "$0")/.."
to=/var/tmp/openark-poses
[ ! -e "$to" ] || exit 0
[ -w /opt/depotdownloader ] || { sudo mkdir -p /opt/depotdownloader && sudo chown "$(id -un)" /opt/depotdownloader; }
want=$(mktemp)
trap 'rm -f "$want"' EXIT
{
  grep -P '^moving picture\t/' ark-client-list/stock.tsv | grep -wF AnimSequence | cut -f2 | sed 's/ (.*//'
  # The skeletons they name, as `animation-files.sh` read them.
  cat client-answers/skeletons.txt
} | sed -e 's#^/Game/#ShooterGame/Content/#' -e 's#^/Engine/#Engine/Content/#' -e 's#$#.uasset#' | sort -u >"$want"
ARK_SERVER_DIR=$to ARK_FILES=$want ARK_MODS=" " bash tools/runner-content.sh
