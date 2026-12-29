#!/usr/bin/env bash
# Puts the game's own files of all its particle effects in ~/.cache/openark/effects, once: 290 MB from ARK's free server, whose
# files hold the same numbers as the game's. `client-answers.sh` plays every one of them. Nothing of ARK starts.
# The fields of forces they name, 2 MB, go in ~/.cache/openark/effect-fields. On a T3 box the game's own shader file, which moves
# the particles of the graphics card, is streamed straight from client.tar.zst without downloading the rest of the world.
set -euo pipefail
cd "$(dirname "$0")/.."
[ -w /opt/depotdownloader ] || { sudo mkdir -p /opt/depotdownloader && sudo chown "$(id -un)" /opt/depotdownloader; }
want_effects=$(mktemp)
want_fields=$(mktemp)
trap 'rm -f "$want_effects" "$want_fields"' EXIT
fetch() { ARK_SERVER_DIR=${HOME:?}/.cache/openark/$1 ARK_FILES=$2 ARK_MODS=" " bash tools/runner-content.sh; }
fetch_shader() {
  local kept=/var/tmp/openark-client-box/bundle/files/engine/globalshadercache-pcd3d_sm5.bin
  if [ ! -e "$kept" ]; then
    local home=/var/tmp/openark-client-box
    mkdir -p "$home" "$(dirname "$kept")"
    if ! command -v zstd >/dev/null; then
      sudo -n apt-get install -y -q zstd >/dev/null 2>&1 || { sudo -n apt-get update -q >/dev/null 2>&1 && sudo -n apt-get install -y -q zstd >/dev/null 2>&1; }
    fi
    source tools/private-files.sh
    local size tmp=$kept.$$.part
    size=$(length client.tar.zst)
    # Stream-extract only globalshadercache-pcd3d_sm5.bin and stop on first match.
    set +o pipefail
    pieces client.tar.zst "$size" | tar --zstd -xOf - --wildcards --occurrence=1 '*globalshadercache-pcd3d_sm5.bin' >"$tmp"
    local tar_rc=${PIPESTATUS[1]}
    set -o pipefail
    if [ "$tar_rc" -eq 0 ] && [ -s "$tmp" ]; then
      mv "$tmp" "$kept"
    else
      rm -f "$tmp"
      bash tools/world-files.sh true
    fi
  fi
  ln -sf "$kept" "$shaders"
}
pids=()
if [ ! -e "${HOME:?}/.cache/openark/effects" ] || [ ! -e "${HOME:?}/.cache/openark/effect-fields" ]; then
  if [ ! -x /opt/depotdownloader/DepotDownloader ]; then
    zip=$(mktemp)
    curl -fsSL "https://github.com/SteamRE/DepotDownloader/releases/download/DepotDownloader_3.4.0/DepotDownloader-linux-x64.zip" -o "$zip"
    python3 -m zipfile -e "$zip" /opt/depotdownloader
    chmod +x /opt/depotdownloader/DepotDownloader
    rm -f "$zip"
  fi
fi
if [ ! -e "${HOME:?}/.cache/openark/effects" ]; then
  grep -P '^particle system\t/' ark-client-list/stock.tsv | cut -f2 | sed -e 's/ (.*//' -e 's#^/Game/#ShooterGame/Content/#' -e 's#^/Engine/#Engine/Content/#' -e 's#$#.uasset#' >"$want_effects"
  fetch effects "$want_effects" &
  pids+=($!)
fi
if [ ! -e "${HOME:?}/.cache/openark/effect-fields" ]; then
  echo 'regex:^ShooterGame/Content/.*/(VectorFields/.*|V_Snow_Vector|Nukecloudvel)\.uasset$' >"$want_fields"
  fetch effect-fields "$want_fields" &
  pids+=($!)
fi
shaders=${HOME:?}/.cache/openark/globalshadercache-pcd3d_sm5.bin
if [ ! -e "$shaders" ] && [ -n "$(git config --get-urlmatch http.proxy https://github.com/ || true)" ]; then
  fetch_shader &
  pids+=($!)
fi
failed=
if [ "${#pids[@]}" -gt 0 ]; then
  for pid in "${pids[@]}"; do wait "$pid" || failed=1; done
fi
[ -z "$failed" ] || exit 1
