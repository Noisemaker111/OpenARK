#!/usr/bin/env bash
# Puts the game's own files of all its meshes in ~/.cache/openark/meshes, once, from ARK's free server. Its copies say all a mesh
# says but the points and triangles of its shape, which only a player's copy has (breakable ones keep theirs). ARK's files name each
# other without minding capitals, so here all have small letters. Nothing of ARK starts.
set -euo pipefail
cd "$(dirname "$0")/.."
to=${HOME:?}/.cache/openark/meshes
[ ! -e "$to" ] || exit 0
[ -w /opt/depotdownloader ] || { sudo mkdir -p /opt/depotdownloader && sudo chown "$(id -un)" /opt/depotdownloader; }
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
