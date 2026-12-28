#!/usr/bin/env bash
# Puts the game's own files of all its materials in ~/.cache/openark/materials, once: 270 MB from ARK's free server, whose files
# say the same of a material as the game's and leave out only its compiled shaders. First every material of the list, then the
# functions, collections and parents those name, until nothing named is missing. ARK's files name each other without minding
# capitals, so here all have small letters. Nothing of ARK starts.
set -euo pipefail
cd "$(dirname "$0")/.."
to=${HOME:?}/.cache/openark/materials
[ ! -e "$to" ] || exit 0
[ -w /opt/depotdownloader ] || { sudo mkdir -p /opt/depotdownloader && sudo chown "$(id -un)" /opt/depotdownloader; }
work=$to.work
mkdir -p "$work/all"
grep -P '^material\t/' ark-client-list/stock.tsv | cut -f2 | sed -e 's/ (.*//' -e 's#^/Game/#ShooterGame/Content/#' -e 's#^/Engine/#Engine/Content/#' -e 's#$#.uasset#' | tr A-Z a-z | sort -u >"$work/want"
cp "$work/want" "$work/asked"
round=0
while [ -s "$work/want" ]; do
  round=$((round + 1))
  if [ ! -e "$work/round$round" ]; then
    rm -rf "$work/round$round.new.part"
    ARK_SERVER_DIR=$work/round$round.new ARK_FILES=$work/want ARK_MODS=" " bash tools/runner-content.sh
    mv "$work/round$round.new" "$work/round$round"
  fi
  python3 -I - "$work/round$round" "$work/all" <<'PY'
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
  find "$work/round$round" -name '*.uasset' -print0 | xargs -0 -r -n 200 -P 4 openark asset dump --json |
    { grep -oE "(MaterialFunction|MaterialParameterCollection|Material|MaterialInstanceConstant)'/(Game|Engine)/[^.']+" || true; } | sed -E -e "s/^[A-Za-z]+'//" -e 's#^/Game/#ShooterGame/Content/#' -e 's#^/Engine/#Engine/Content/#' -e 's#$#.uasset#' |
    tr A-Z a-z | sort -u | comm -13 "$work/asked" - >"$work/next"
  sort -u -o "$work/asked" "$work/asked" "$work/next"
  mv "$work/next" "$work/want"
done
mv "$work/all" "$to"
rm -rf "$work"
