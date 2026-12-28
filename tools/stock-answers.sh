#!/usr/bin/env bash
# Compares our server with ARK's own functions, on inputs where ARK's own function gave the answer:
#   bash tools/stock-answers.sh                                       every function
#   bash tools/stock-answers.sh APrimalCharacter::DoFindGoodSpot      one, by its name or a part of it
# It prints the inputs where ours differs, with both answers. Needs no game files and starts no game.
#   bash tools/stock-answers.sh ask [family ...]                      asks ARK again (stock-answers/README.md)
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.blood/bin:$PATH"
if [ "${1:-}" = ask ]; then
  shift
  venv=${STOCK_ANSWERS_CACHE:-/var/tmp/stock-answers}/venv
  [ -x "$venv/bin/python" ] || { python3 -m venv "$venv" && "$venv/bin/pip" install -q unicorn==2.1.4 capstone==5.0.7; }
  exec "$venv/bin/python" stock-answers/ask.py "$@"
fi
out=${TMPDIR:-/var/tmp}/stock-answers-lists
mkdir -p "$out"
cd stock-answers
blood pkg fetch >/dev/null 2>&1 || true
blood build --dev -o "$out/compare" >"$out/build.log" 2>&1 || { cat "$out/build.log" >&2; exit 1; }
"$out/compare" answers "$out" "$@"
