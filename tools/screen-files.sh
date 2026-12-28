#!/usr/bin/env bash
# Every screen ARK has cooked, its fonts and its rules for where a line may break, from ARK's free server (a minute, once):
#   bash tools/screen-files.sh     ~/.cache/openark/screens/files
set -euo pipefail
cd "$(dirname "$0")/.."
at=$HOME/.cache/openark/screens
want=$(mktemp)
awk -F'\t' '$1 == "cooked screen" { split($2, a, " "); sub("^/Game/", "", a[1]); print "ShooterGame/Content/" a[1] ".uasset" }' ark-client-list/stock.tsv >"$want"
echo 'Engine/Content/Localization/ICU/icudt53l/brkitr/line.brk' >>"$want"
echo 'regex:^ShooterGame/Content/PrimalEarth/UI/Fonts/[^/]*\.uasset$' >>"$want"
echo 'regex:^Engine/Content/EngineFonts/[^/]*\.uasset$' >>"$want"
echo 'regex:^ShooterGame/Content/OldAssets/UI/HUD/(Roboto18|Roboto51|SansationBold18)\.uasset$' >>"$want"
# What a list's button draws around itself is cut by the picture's own size.
echo 'regex:^ShooterGame/Content/PrimalEarth/UI/Inventory/Textures/Item[A-Za-z]*Box\.uasset$' >>"$want"
echo 'regex:^ShooterGame/Content/PrimalEarth/UI/Textures/BaseBorder[A-Za-z]*\.uasset$' >>"$want"
echo 'regex:^Engine/Content/Slate/Fonts/[^/]*\.ttf$' >>"$want"
if ! cmp -s "$want" "$at/wanted"; then
  # What fetches leaves a folder it finds as it is.
  rm -rf "$HOME/.cache/openark/screens"
  mkdir -p "$at"
  ARK_SERVER_DIR=$at/files ARK_FILES=$want ARK_MODS=" " bash tools/runner-content.sh
  cp "$want" "$at/wanted"
fi
rm -f "$want"
