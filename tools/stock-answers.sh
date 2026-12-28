#!/usr/bin/env bash
# Compares our server with ARK's own functions, on inputs where ARK's own function gave the answer:
#   bash tools/stock-answers.sh                                       every function
#   bash tools/stock-answers.sh APrimalCharacter::DoFindGoodSpot      one, by its name or a part of it
# It prints the inputs where ours differs, with both answers. Needs no game files and starts no game.
#   bash tools/stock-answers.sh ask [family ...]                      asks ARK again (docs/stock-answers.md)
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.blood/bin:$PATH"
if [ "${1:-}" = ask ]; then
  shift
  venv=${STOCK_ANSWERS_CACHE:-/var/tmp/stock-answers}/venv
  [ -x "$venv/bin/python" ] || { python3 -m venv "$venv" && "$venv/bin/pip" install -q unicorn==2.1.4 capstone==5.0.7; }
  # ARK's server program with its symbols, from T3's private folder, and the cooked files the questions read, from the
  # free server on Steam. A machine that has both says where with ARK_DIR and ARK_CONTENT.
  if [ -z "${ARK_DIR:-}" ] && [ ! -e "$HOME/.openark/ase-dev/ARK/ShooterGame/Binaries/Win64/ShooterGameServer.pdb" ]; then
    bun -e 'const { fetchBoxEngine } = await import("./tools/pdb-fast.ts"); process.exit(fetchBoxEngine() ? 0 : 1)'
  fi
  content=${STOCK_ANSWERS_CACHE:-/var/tmp/stock-answers}/content
  if [ -z "${ARK_CONTENT:-}" ] && [ ! -e "$content/.whole" ]; then
    want=$(mktemp)
    printf '%s\n' 'regex:^ShooterGame/Content/(?!Mods/).*(Character_BP|StatusComponent|PrimalItem|PrimalGameData|DmgType|Proj|Weap|Buff|GameMode|Inventory|Settings|Dino|AIController|AIState|Library|Hazard).*\.uasset$' \
      'regex:^ShooterGame/Content/PrimalEarth/CoreBlueprints/.*\.uasset$' 'regex:.*/P_Chupa_unburrow_debris\.uasset$' >"$want"
    [ -d /opt/depotdownloader ] || { sudo mkdir -p /opt/depotdownloader && sudo chown "$USER" /opt/depotdownloader; }
    ARK_SERVER_DIR=$content ARK_FILES=$want ARK_MODS=" " ARK_DOWNLOADS=64 bash tools/runner-content.sh
    # A structure's file is known by the item that builds it, and a parent's by its child.
    while "$venv/bin/python" stock-answers/missing.py >"$want" && grep -q . "$want" && ! cmp -s "$want" "$want.before"; do
      cp "$want" "$want.before"
      (cd /opt/depotdownloader && ./DepotDownloader -app 376030 -os linux -dir "$content" -filelist "$want" -max-downloads 64) >"$want.log" 2>&1 || { tail -5 "$want.log"; exit 1; }
    done
    rm -f "$want" "$want.before" "$want.log"
    touch "$content/.whole"
  fi
  exec "$venv/bin/python" stock-answers/ask.py "$@"
fi
out=${TMPDIR:-/var/tmp}/stock-answers-lists
mkdir -p "$out"
cd stock-answers
blood pkg fetch >/dev/null 2>&1 || true
blood build --dev -o "$out/compare" >"$out/build.log" 2>&1 || { cat "$out/build.log" >&2; exit 1; }
"$out/compare" answers "$out" "$@"
