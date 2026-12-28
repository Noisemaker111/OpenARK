#!/usr/bin/env bash
# Makes the list of everything ARK's own client does (ark-client-list/stock.tsv) anew, from ARK's program, code and content:
#   bash tools/ark-client-list.sh
# The first run fetches those (the programs and code from T3's private folder, the sky library and content from ARK's free
# server, a quarter of an hour); later ones take about half a minute. Nothing of ARK starts. What ours has of it: `blood run ark-client-list -- match`.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.blood/bin:$PATH"
cache=$HOME/.cache/openark
bun -e 'const { wholeCode } = await import("./tools/whole-code.ts"); process.exit(wholeCode("client") ? 0 : 1)'
engine=$HOME/.openark/ase-dev/ARK/ShooterGame/Binaries/Win64
[ -e "$engine/ShooterGame.pdb" ] || bun -e 'const { fetchBoxEngine } = await import("./tools/pdb-fast.ts"); process.exit(fetchBoxEngine() ? 0 : 1)'
sky=$cache/sky
if [ ! -e "$sky/.whole" ]; then
  mkdir -p "$sky"
  printf '%s\n' 'regex:^Engine/Binaries/ThirdParty/Simul/Win64/(Simul(Sky|Clouds|Math)|TrueSkyPluginRender)_MD\.(dll|pdb)$' >"$sky/wanted"
  ARK_SERVER_DIR=$sky/files ARK_FILES=$sky/wanted ARK_MODS=" " bash tools/runner-content.sh
  for dll in "$sky"/files/Engine/Binaries/ThirdParty/Simul/Win64/*.dll; do
    binary-decompile symbols "$dll" --pdb "${dll%.dll}.pdb" --filter :: --limit 10000000 >"$sky/$(basename "$dll" .dll).txt"
  done
  touch "$sky/.whole"
fi
tables=$cache/client-tables.txt
[ -s "$tables" ] || { binary-decompile symbols "$engine/ShooterGame.exe" --pdb "$engine/ShooterGame.pdb" --filter vftable --limit 10000000 >"$tables.part" && mv "$tables.part" "$tables"; }
# The content: 16 GB, of which only what each package is made of and refers to is kept. A folder at a time, so that it never
# holds more than one on disk.
notes=$cache/content-notes
part() { # <name> <pattern>
  [ ! -e "$notes/$1.tsv" ] || return 0
  local at=$notes/$1.files
  rm -rf "$at" "$at.part"
  printf 'regex:%s\n' "$2" >"$notes/$1.wanted"
  ARK_SERVER_DIR=$at ARK_FILES=$notes/$1.wanted ARK_MODS=" " bash tools/runner-content.sh
  blood run ark-client-list -- note "$at" "$notes/$1.part"
  mv "$notes/$1.part" "$notes/$1.tsv"
  rm -rf "$at" "$notes/$1.wanted"
}
mkdir -p "$notes"
part packages '^(Engine|ShooterGame)/Content/(?!ReflectionCaptures/|Localization/|Movies/).*\.uasset$'
for maps in Genesis2 Genesis Abyss TheIslandSubMaps Extinction Aberration ScorchedEarth; do part "maps-$maps" "^ShooterGame/Content/Maps/$maps/.*\.umap$"; done
part maps-other '^ShooterGame/Content/(?!Mods/)(?!Maps/(Genesis2|Genesis|Abyss|TheIslandSubMaps|Extinction|Aberration|ScorchedEarth)/).*\.umap$'
for mod in CrystalIsles LostIsland Ragnarok FjordurOfficial TheCenter Valguero; do part "maps-$mod" "^ShooterGame/Content/Mods/$mod/.*\.umap$"; done
part maps-mods '^ShooterGame/Content/Mods/(?!(CrystalIsles|LostIsland|Ragnarok|FjordurOfficial|TheCenter|Valguero)/).*\.umap$'
blood run ark-client-list -- build "$cache/decompiled/client" "$engine/ShooterGame.exe" "$tables" "$sky" "$notes"
