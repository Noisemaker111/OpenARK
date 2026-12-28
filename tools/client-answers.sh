#!/usr/bin/env bash
# Compares our client with ARK's own functions, on inputs where ARK's own function gave the answer:
#   bash tools/client-answers.sh                                   every function
#   bash tools/client-answers.sh FConvexVolume::IntersectSphere    one, by its name or a part of it
#   bash tools/client-answers.sh ask [family ...]                 refresh the answers
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.blood/bin:$PATH"
setup() {
  local phase=$1 hook
  shift
  for hook in client-answers/setup/*.sh; do
    source "$hook"
  done
}
if [ "${1:-}" = ask ]; then
  shift
  venv=${STOCK_ANSWERS_CACHE:-/var/tmp/stock-answers}/venv
  [ -x "$venv/bin/python" ] || { python3 -m venv "$venv" && "$venv/bin/pip" install -q unicorn==2.1.4 capstone==5.0.7; }
  "$venv/bin/python" -c "import numpy" 2>/dev/null || "$venv/bin/pip" install -q numpy==2.5.5
  setup ask "$@"
  exec "$venv/bin/python" client-answers/ask.py "$@"
fi
out=${TMPDIR:-/var/tmp}/client-answers-lists
mkdir -p "$out"
how=--dev
setup compare "$@"
cd blood-ark-client
blood pkg fetch >/dev/null 2>&1 || true
blood build $how -o "$out/client" >"$out/build.log" 2>&1 || { cat "$out/build.log" >&2; exit 1; }
"$out/client" stock-answers ../client-answers/answers "$out" "$@"
