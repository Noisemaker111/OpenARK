#!/usr/bin/env bash
# Compares our client with ARK's own functions, on inputs where ARK's own function gave the answer:
#   bash tools/client-answers.sh                                   every function
#   bash tools/client-answers.sh FConvexVolume::IntersectSphere    one, by its name or a part of it
# It prints the inputs where ours differs, with both answers. Needs no game files and starts no game.
#   bash tools/client-answers.sh ask [sky|clouds] [family ...]            asks ARK, or its sky and cloud libraries, again (docs/client-answers.md)
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.blood/bin:$PATH"
if [ "${1:-}" = ask ]; then
  shift
  venv=${STOCK_ANSWERS_CACHE:-/var/tmp/stock-answers}/venv
  [ -x "$venv/bin/python" ] || { python3 -m venv "$venv" && "$venv/bin/pip" install -q unicorn==2.1.4 capstone==5.0.7; }
  # The sky sequences the sky library is asked with, from ARK's free server: 30 MB.
  skies=$HOME/.cache/openark/sky/sequences
  if [[ "${1:-}" =~ ^(sky|clouds)$ ]] && [ ! -e "$skies" ]; then
    want=$(mktemp)
    echo 'regex:^ShooterGame/Content/.*/(Sky|TrueSky|SkyTest)/[^/]*\.uasset$' >"$want"
    ARK_SERVER_DIR=$skies ARK_FILES=$want ARK_MODS=" " bash tools/runner-content.sh
    rm -f "$want"
  fi
  exec "$venv/bin/python" client-answers/ask.py "$@"
fi
out=${TMPDIR:-/var/tmp}/client-answers-lists
mkdir -p "$out"
cd blood-ark-client
blood pkg fetch >/dev/null 2>&1 || true
blood build --dev -o "$out/client" >"$out/build.log" 2>&1 || { cat "$out/build.log" >&2; exit 1; }
"$out/client" stock-answers ../client-answers/answers "$out" "$@"
