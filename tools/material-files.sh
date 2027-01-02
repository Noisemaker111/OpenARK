#!/usr/bin/env bash
# Puts the game's own files of all its materials in ~/.cache/openark/materials, once: 270 MB from ARK's free server, whose files
# say the same of a material as the game's and leave out only its compiled shaders. ARK's files name each other without minding
# capitals, so here all have small letters. Nothing of ARK starts.
set -euo pipefail
cd "$(dirname "$0")/.."
to=${HOME:?}/.cache/openark/materials
shared=${OPENARK_CLIENT_ASSETS:-/insta_volume/box-cache/openark-client-assets}/materials
if [ ! -e "$to" ] && [ -s "$shared.tar.zst" ] && command -v zstd >/dev/null 2>&1; then
  stage=${OPENARK_LOCAL_ASSETS:-/var/tmp/openark-client-assets}/materials
  if [ ! -d "$stage" ]; then
    part=$stage.part.$$
    rm -rf "$part"
    mkdir -p "$part"
    tar --zstd -xf "$shared.tar.zst" -C "$part"
    mv "$part" "$stage"
  fi
  mkdir -p "$(dirname "$to")"
  ln -sfn "$stage" "$to"
  exit 0
fi
if [ ! -e "$to" ] && [ -d "$shared" ] && [ -n "$(ls -A "$shared" 2>/dev/null)" ]; then
  mkdir -p "$(dirname "$to")"
  ln -sfn "$shared" "$to"
  exit 0
fi
[ ! -e "$to" ] || exit 0
if [ -z "${ARK_DOWNLOADER:-}" ] && [ -x /insta_volume/stock-answers/steam/DepotDownloader ]; then
  export ARK_DOWNLOADER=/insta_volume/stock-answers/steam
fi
if [ -z "${ARK_DOWNLOADER:-}" ] && [ ! -w /opt/depotdownloader ]; then
  sudo mkdir -p /opt/depotdownloader && sudo chown "$(id -un)" /opt/depotdownloader
fi
work=$to.work
mkdir -p "$work"
{
  grep -P '^material\t/' ark-client-list/stock.tsv | cut -f2 | sed 's/ (.*//'
  # The functions, collections and parents they name. One that is not here is named by the comparison.
  cat client-answers/material-parts.txt
} | tr A-Z a-z | sed -e 's#^/game/#shootergame/content/#' -e 's#^/engine/#engine/content/#' -e 's#$#.uasset#' | sort -u >"$work/want"
ARK_SERVER_DIR=$work/files ARK_FILES=$work/want ARK_MODS=" " bash tools/runner-content.sh
python3 -I - "$work/files" "$work/small" <<'PY'
import os, sys
start, to = sys.argv[1:]
for folder, _, files in os.walk(start):
    small = os.path.join(to, os.path.relpath(folder, start).lower())
    for name in files:
        if name.endswith(".uasset"):
            os.makedirs(small, exist_ok=True)
            if not os.path.exists(os.path.join(small, name.lower())):
                os.link(os.path.join(folder, name), os.path.join(small, name.lower()))
PY
mv "$work/small" "$to"
rm -rf "$work"
