#!/usr/bin/env bash
# Puts the game's own files of all its particle effects in ~/.cache/openark/effects, once: 290 MB from ARK's free server, whose
# files hold the same numbers as the game's. `client-answers.sh` plays every one of them. Nothing of ARK starts.
set -euo pipefail
cd "$(dirname "$0")/.."
to=${HOME:?}/.cache/openark/effects
[ ! -e "$to" ] || exit 0
[ -w /opt/depotdownloader ] || { sudo mkdir -p /opt/depotdownloader && sudo chown "$(id -un)" /opt/depotdownloader; }
want=$(mktemp)
trap 'rm -f "$want"' EXIT
grep -P '^particle system\t/' ark-client-list/stock.tsv | cut -f2 | sed -e 's/ (.*//' -e 's#^/Game/#ShooterGame/Content/#' -e 's#^/Engine/#Engine/Content/#' -e 's#$#.uasset#' >"$want"
ARK_SERVER_DIR=$to ARK_FILES=$want ARK_MODS=" " bash tools/runner-content.sh
