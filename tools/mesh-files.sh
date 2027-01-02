#!/usr/bin/env bash
# Puts the game's own files of all its meshes in ~/.cache/openark/meshes, once, from ARK's free server. Its copies say all a mesh
# says but the points and triangles of its shape, which only a player's copy has (breakable ones keep theirs). ARK's files name each
# other without minding capitals, so here all have small letters. Nothing of ARK starts.
set -euo pipefail
cd "$(dirname "$0")/.."
to=${HOME:?}/.cache/openark/meshes
shared=${OPENARK_CLIENT_ASSETS:-/insta_volume/box-cache/openark-client-assets}/meshes
if [ ! -e "$to" ] && [ -s "$shared.tar.zst" ] && command -v zstd >/dev/null 2>&1; then
  stage=${OPENARK_LOCAL_ASSETS:-/var/tmp/openark-client-assets}/meshes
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
grep -P '^mesh\t/' ark-client-list/stock.tsv | cut -f2 | sed 's/ (.*//' | tr A-Z a-z | sed -e 's#^/game/#shootergame/content/#' -e 's#^/engine/#engine/content/#' -e 's#$#.uasset#' | sort -u >"$work/want"
ARK_SERVER_DIR=$work/files ARK_FILES=$work/want ARK_MODS=" " bash tools/runner-content.sh
python3 -I - "$work/files" "$work/small" <<'PY'
import os, sys
start, to = sys.argv[1:]
# As ARK compares names: only the Latin letters.
lower = lambda t: "".join(c.lower() if c.isascii() else c for c in t)
for folder, _, files in os.walk(start):
    small = os.path.join(to, lower(os.path.relpath(folder, start)))
    for name in files:
        if name.endswith(".uasset"):
            os.makedirs(small, exist_ok=True)
            if not os.path.exists(os.path.join(small, lower(name))):
                os.link(os.path.join(folder, name), os.path.join(small, lower(name)))
PY
mv "$work/small" "$to"
rm -rf "$work"
