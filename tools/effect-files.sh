#!/usr/bin/env bash
# Puts the game's own files of all its particle effects in ~/.cache/openark/effects, once: 290 MB from ARK's free server, whose
# files hold the same numbers as the game's. `client-answers.sh` plays every one of them. Nothing of ARK starts.
# The fields of forces they name, 2 MB, go in ~/.cache/openark/effect-fields. On a T3 box the game's own shader file, which moves
# the particles of the graphics card, comes with them (tools/world-files.sh); the free server has none.
set -euo pipefail
cd "$(dirname "$0")/.."
[ -w /opt/depotdownloader ] || { sudo mkdir -p /opt/depotdownloader && sudo chown "$(id -un)" /opt/depotdownloader; }
want=$(mktemp)
trap 'rm -f "$want"' EXIT
fetch() { ARK_SERVER_DIR=${HOME:?}/.cache/openark/$1 ARK_FILES=$want ARK_MODS=" " bash tools/runner-content.sh; }
if [ ! -e "${HOME:?}/.cache/openark/effects" ]; then
  grep -P '^particle system\t/' ark-client-list/stock.tsv | cut -f2 | sed -e 's/ (.*//' -e 's#^/Game/#ShooterGame/Content/#' -e 's#^/Engine/#Engine/Content/#' -e 's#$#.uasset#' >"$want"
  fetch effects
fi
if [ ! -e "${HOME:?}/.cache/openark/effect-fields" ]; then
  echo 'regex:^ShooterGame/Content/.*/(VectorFields/.*|V_Snow_Vector|Nukecloudvel)\.uasset$' >"$want"
  fetch effect-fields
fi
shaders=${HOME:?}/.cache/openark/globalshadercache-pcd3d_sm5.bin
if [ ! -e "$shaders" ] && [ -n "$(git config --get-urlmatch http.proxy https://github.com/ || true)" ]; then
  kept=/var/tmp/openark-client-box/bundle/files/engine/globalshadercache-pcd3d_sm5.bin
  # The rest of the world, 1.5 GB more, is nothing to an effect.
  [ -e "$kept" ] || bash tools/world-files.sh true
  ln -sf "$kept" "$shaders"
fi
