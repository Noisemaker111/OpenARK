#!/usr/bin/env bash
# Puts the game's own files of all its particle effects in ~/.cache/openark/effects, once: 290 MB from ARK's free server, whose
# files hold the same numbers as the game's. `client-answers.sh` plays every one of them. Nothing of ARK starts.
# The fields of forces they name, 2 MB, go in ~/.cache/openark/effect-fields. On a T3 box the game's own shader file, which moves
# the particles of the graphics card, is taken from any local/shared ARK install or cache before streaming just that one file
# from client.tar.zst.
set -euo pipefail
cd "$(dirname "$0")/.."
source tools/client-assets.sh
want_effects=$(mktemp)
want_fields=$(mktemp)
trap 'rm -f "$want_effects" "$want_fields"' EXIT
shared_root=${OPENARK_CLIENT_ASSETS:-/insta_volume/box-cache/openark-client-assets}
local_root=${OPENARK_LOCAL_ASSETS:-/var/tmp/openark-client-assets}
seed_shared() {
  local name=$1 to=${HOME:?}/.cache/openark/$1
  local shared=$shared_root/$name stage=$local_root/$name
  [ ! -e "$to" ] || return 0
  if [ -s "$shared.tar.zst" ] && ark_ensure_zstd; then
    if [ ! -d "$stage" ]; then
      local part=$stage.part.$$
      rm -rf "$part"
      mkdir -p "$part"
      tar --zstd -xf "$shared.tar.zst" -C "$part"
      mv "$part" "$stage"
    fi
    mkdir -p "$(dirname "$to")"
    ln -sfn "$stage" "$to"
    return 0
  fi
  if [ -d "$shared" ] && [ -n "$(ls -A "$shared" 2>/dev/null)" ]; then
    mkdir -p "$(dirname "$to")"
    ln -sfn "$shared" "$to"
    return 0
  fi
  return 1
}

fetch() { ARK_SERVER_DIR=${HOME:?}/.cache/openark/$1 ARK_FILES=$2 ARK_MODS=" " bash tools/runner-content.sh; }

need_effects=
need_fields=
if [ ! -e "${HOME:?}/.cache/openark/effects" ] && ! seed_shared effects; then
  grep -P '^particle system\t/' ark-client-list/stock.tsv | cut -f2 | sed -e 's/ (.*//' -e 's#^/Game/#ShooterGame/Content/#' -e 's#^/Engine/#Engine/Content/#' -e 's#$#.uasset#' >"$want_effects"
  if ! ark_seed_from_local "${HOME:?}/.cache/openark/effects" "$want_effects"; then need_effects=1; fi
fi
if [ ! -e "${HOME:?}/.cache/openark/effect-fields" ] && ! seed_shared effect-fields; then
  echo 'regex:^ShooterGame/Content/.*/(VectorFields/.*|V_Snow_Vector|Nukecloudvel)\.uasset$' >"$want_fields"
  if ! ark_seed_from_local "${HOME:?}/.cache/openark/effect-fields" "$want_fields"; then need_fields=1; fi
fi

shader_mode=0
if ! ark_link_shader; then
  if [ -n "$(git config --get-urlmatch http.proxy https://github.com/ || true)" ]; then
    shader_mode=1
  else
    shader_mode=2
  fi
fi

if [ -n "$need_effects" ] || [ -n "$need_fields" ]; then
  if [ -z "${ARK_DOWNLOADER:-}" ] && [ -x /insta_volume/stock-answers/steam/DepotDownloader ]; then
    export ARK_DOWNLOADER=/insta_volume/stock-answers/steam
  fi
  if [ -z "${ARK_DOWNLOADER:-}" ]; then
    [ -w /opt/depotdownloader ] || { sudo mkdir -p /opt/depotdownloader && sudo chown "$(id -un)" /opt/depotdownloader; }
    if [ ! -x /opt/depotdownloader/DepotDownloader ]; then
      zip=$(mktemp)
      curl -fsSL "https://github.com/SteamRE/DepotDownloader/releases/download/DepotDownloader_3.4.0/DepotDownloader-linux-x64.zip" -o "$zip"
      python3 -m zipfile -e "$zip" /opt/depotdownloader
      chmod +x /opt/depotdownloader/DepotDownloader
      rm -f "$zip"
    fi
  fi
fi

pids=()
failed=
if [ -n "$need_effects" ]; then
  fetch effects "$want_effects" &
  pids+=($!)
fi
if [ -n "$need_fields" ]; then
  fetch effect-fields "$want_fields" &
  pids+=($!)
fi
if [ "$shader_mode" = 1 ]; then
  (ark_fetch_shader_single && ark_link_shader) &
  pids+=($!)
elif [ "$shader_mode" = 2 ]; then
  # GitHub runners have no game install or T3 gateway; the client-answers comparison uses the kept card-moves.tsv fallback there.
  echo "GlobalShaderCache-PCD3D_SM5.bin not found and no T3 gateway is available; continuing without the GPU particle shader" >&2
fi
if [ "${#pids[@]}" -gt 0 ]; then
  for pid in "${pids[@]}"; do wait "$pid" || failed=1; done
fi
[ -z "$failed" ] || exit 1
