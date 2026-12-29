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
tables=$cache/client-tables.txt
[ -s "$tables" ] || { binary-decompile symbols "$engine/ShooterGame.exe" --pdb "$engine/ShooterGame.pdb" --filter vftable --limit 10000000 >"$tables.part" && mv "$tables.part" "$tables"; }
# Reuse the server's package inventory, including the maps with level scripts and the Workshop mods.
# Only names and flags from the client's real startup registrations go to the list maker.
client_scripts() {
  local types=$cache/client-types.txt regs=$cache/client-events.tsv
  local work=${STOCK_ANSWERS_CACHE:-/var/tmp/stock-answers}
  local venv=$work/venv game=$work/script-classes
  [ "$types" -nt "$engine/ShooterGame.pdb" ] || { binary-decompile struct "$engine/ShooterGame.pdb" >"$types.part" && mv "$types.part" "$types"; }
  [ -x "$venv/bin/python" ] || python3 -m venv "$venv"
  "$venv/bin/python" -c 'import unicorn, capstone' 2>/dev/null || "$venv/bin/pip" install -q unicorn==2.1.4 capstone==5.0.7
  PYTHONPATH=client-answers:stock-answers "$venv/bin/python" - >"$regs" <<'PYTHON'
import ask  # selects ShooterGame.exe
import ark_image, native_registry
for owner, functions in ark_image.cached("native-registered-properties", native_registry.registrations).items():
    for name, values, _ in functions:
        if values["FunctionFlags"] & 0x800:
            print(owner, name, values["FunctionFlags"], sep="\t")
PYTHON
  if [ "$#" = 0 ]; then
    if [ -e "$cache/server-content/.whole" ]; then
      set -- "$cache/server-content/ShooterGame/Content"
    else
      awk -F '\t' '$4 == "ARK" && $2 ~ /^\/Game\// { sub("^/Game/", "ShooterGame/Content/", $2); print $2 ".uasset"; print $2 ".umap" }' ark-server-list/content.tsv | LC_ALL=C sort -u >"$work/script-packages"
      printf '%s\n' ShooterGame/Config/DefaultInput.ini >>"$work/script-packages"
      ARK_DOWNLOADER=${ARK_DOWNLOADER:-$work/steam} ARK_SERVER_DIR=$game ARK_FILES=$work/script-packages bash tools/runner-content.sh
      if [ ! -s "$game/ShooterGame/Config/DefaultInput.ini" ]; then
        printf '%s\n' ShooterGame/Config/DefaultInput.ini >"$work/input-config"
        ARK_REFRESH=1 ARK_MODS=" " ARK_DOWNLOADER=${ARK_DOWNLOADER:-$work/steam} ARK_SERVER_DIR=$game ARK_FILES=$work/input-config bash tools/runner-content.sh
      fi
      # A replicated field can refer to an enum or a struct which in turn uses another type.
      # Complete the partial download before walking the decoder. A user-supplied tree stays untouched.
      local missing=$work/field-types last=$work/field-types.previous
      : >"$last"
      while true; do
        blood run ark-client-list -- script-field-types "$game/ShooterGame/Content" >"$missing"
        [ -s "$missing" ] || break
        if cmp -s "$missing" "$last"; then cat "$missing" >&2; return 1; fi
        cp "$missing" "$last"
        ARK_REFRESH=1 ARK_MODS=" " ARK_DOWNLOADER=${ARK_DOWNLOADER:-$work/steam} ARK_SERVER_DIR=$game ARK_FILES=$missing bash tools/runner-content.sh
      done
      set -- "$game/ShooterGame/Content"
    fi
  fi
  blood run ark-client-list -- scripts "$cache/decompiled/client" "$engine/ShooterGame.exe" "$types" "$tables" "$regs" "$@"
  blood run ark-client-list -- script-targets "$@"
  # Keep a binding only on the package that defines the listed event. Inherited listeners appear on
  # many classes, and two properties on one class can name the same listener.
  awk -F '\t' '/^@/ { print substr($1,2) }' ark-client-list/scripts.tsv | LC_ALL=C sort -u >"$work/bound-packages"
  cp "$work/bound-packages" "$work/actor-packages"
  awk -F '\t' '$1=="item" && $5=="" {print "item\t"$2}' ark-server-list/content.tsv | LC_ALL=C sort -u >>"$work/actor-packages"
  blood run blood-ark-client -- script-actor-events "$work/actor-packages" "$@" >"$work/script-actor-events.tsv"
  test -s "$work/script-actor-events.tsv"
  mv "$work/script-actor-events.tsv" ark-client-list/script-actor-events.tsv
  blood run blood-ark-client -- script-calls "$work/bound-packages" "$@" >"$work/script-calls.tsv"
  test -s "$work/script-calls.tsv"
  mv "$work/script-calls.tsv" ark-client-list/script-calls.tsv
  blood run blood-ark-client -- script-fields "$work/bound-packages" "$@" >"$work/bound-fields"
  awk -F '\t' 'NR == FNR { if (/^@/) p = substr($1,2); else if ($3 == "e") event[p,$1] = 1; next } ($1,$3) in event' \
    ark-client-list/scripts.tsv "$work/bound-fields" >"$work/script-bindings.tsv"
  test -s "$work/script-bindings.tsv"
  mv "$work/script-bindings.tsv" ark-client-list/script-bindings.tsv
  blood run blood-ark-client -- script-meshes "$work/bound-packages" "$@" >"$work/script-meshes.tsv"
  test -s "$work/script-meshes.tsv"
  mv "$work/script-meshes.tsv" ark-client-list/script-meshes.tsv
  blood run blood-ark-client -- script-graph-inputs ark-client-list/script-meshes.tsv "$@" >"$work/script-graph-inputs.tsv"
  test -s "$work/script-graph-inputs.tsv"
  mv "$work/script-graph-inputs.tsv" ark-client-list/script-graph-inputs.tsv
  awk -F '\t' '/^@/ {p=substr($1,2)} /^Inp(Act|Axis)Evt_/ {print p}' ark-client-list/scripts.tsv | LC_ALL=C sort -u >"$work/input-packages"
  blood run blood-ark-client -- script-inputs "$work/input-packages" "$@" >"$work/script-inputs.tsv"
  blood run blood-ark-client -- script-widgets "$@" >"$work/script-widgets.tsv"
  for kind in inputs widgets; do
    test -s "$work/script-$kind.tsv"
    mv "$work/script-$kind.tsv" "ark-client-list/script-$kind.tsv"
  done
}
if [ "${1:-}" = scripts ]; then shift; client_scripts "$@"; exit; fi

sky=$cache/sky
if [ ! -e "$sky/.whole" ]; then
  mkdir -p "$sky"
  printf '%s\n' 'regex:^Engine/Binaries/ThirdParty/Simul/Win64/(Simul(Base|Clouds|CrossPlatform|Geometry|Math|Meta|Sky|Terrain)|TrueSkyPluginRender)_MD\.(dll|pdb)$' >"$sky/wanted"
  ARK_SERVER_DIR=$sky/files ARK_FILES=$sky/wanted ARK_MODS=" " bash tools/runner-content.sh
  for dll in "$sky"/files/Engine/Binaries/ThirdParty/Simul/Win64/*.dll; do
    binary-decompile symbols "$dll" --pdb "${dll%.dll}.pdb" --filter :: --limit 10000000 >"$sky/$(basename "$dll" .dll).txt"
  done
  touch "$sky/.whole"
fi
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
# What no player's game can run, walked in its machine code from its start; it needs the list that was just made.
unreached() {
  local venv=${STOCK_ANSWERS_CACHE:-/var/tmp/stock-answers}/venv marks=$cache/client-marks.tsv
  [ -x "$venv/bin/python" ] || python3 -m venv "$venv"
  "$venv/bin/python" -c 'import iced_x86, numpy, unicorn' 2>/dev/null || "$venv/bin/pip" install -q numpy unicorn==2.1.4 iced-x86==1.21.0
  git fetch -q origin client-list
  git show FETCH_HEAD:marks.tsv >"$marks"
  "$venv/bin/python" stock-answers/client_reach.py "$cache/decompiled/client" "$cache/client-calls.tsv" "$marks"
  blood run ark-client-list -- reasons
}
unreached
client_scripts
