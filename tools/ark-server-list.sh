#!/usr/bin/env bash
# Makes the list of everything ARK's own server does (ark-server-list/*.tsv) anew, from ARK's program, code and content:
#   bash tools/ark-server-list.sh
# The first run fetches those (17 GB of server content from Steam, the rest from T3's private folder); later ones take about
# half a minute. Nothing of ARK starts. What ours has of it: `blood run ark-server-list -- match`, which needs none of this.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.blood/bin:$PATH"
cache=$HOME/.cache/openark
game=$cache/server-content
bun -e 'const { wholeCode } = await import("./tools/whole-code.ts"); for (const t of ["server", "client"]) if (!wholeCode(t)) process.exit(1)'
engine=$HOME/.openark/ase-dev/ARK/ShooterGame/Binaries/Win64
[ -e "$engine/ShooterGameServer.pdb" ] || bun -e 'const { fetchBoxEngine } = await import("./tools/pdb-fast.ts"); process.exit(fetchBoxEngine() ? 0 : 1)'
if [ ! -e "$game/.whole" ]; then
  wanted=$(mktemp)
  trap 'rm -f "$wanted"' EXIT
  printf '%s\n' 'regex:^ShooterGame/Content/(?!ReflectionCaptures/|Localization/).*\.(uasset|umap)$' 'regex:^ShooterGame/Config/.*' >"$wanted"
  sudo mkdir -p /opt/depotdownloader && sudo chown "$USER" /opt/depotdownloader
  # The parts and mods the score uses come the way it gets them; the rest of the server is added in the same folder.
  ARK_SERVER_DIR=$game ARK_FILES=$wanted ARK_DOWNLOADS=16 bash tools/runner-content.sh
  touch "$game/.whole"
fi
types=$cache/server-types.txt
[ -s "$types" ] || { binary-decompile struct "$engine/ShooterGameServer.pdb" >"$types.part" && mv "$types.part" "$types"; }
tables=$cache/server-tables.txt
[ -s "$tables" ] || { binary-decompile symbols "$engine/ShooterGameServer.exe" --pdb "$engine/ShooterGameServer.pdb" --filter vftable --limit 10000000 >"$tables.part" && mv "$tables.part" "$tables"; }
calls=$cache/server-calls.txt
[ "$calls" -nt stock-answers/server_calls.py ] || {
  venv=${STOCK_ANSWERS_CACHE:-/var/tmp/stock-answers}/venv
  [ -x "$venv/bin/python" ] || python3 -m venv "$venv"
  "$venv/bin/python" -c 'import iced_x86, unicorn' 2>/dev/null || "$venv/bin/pip" install -q unicorn==2.1.4 iced-x86==1.21.0
  "$venv/bin/python" stock-answers/server_calls.py "$cache/decompiled/server" "$calls"
}
blood run bin/ark-server-list -- build "$cache/decompiled/server" "$cache/decompiled/client" "$engine/ShooterGameServer.exe" "$types" "$tables" "$game/ShooterGame" "$calls"
