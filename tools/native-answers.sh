#!/usr/bin/env bash
# Ask the native functions on either list. Never write a checked-in answer unless named explicitly.
set -euo pipefail
cd "$(dirname "$0")/.."
venv=${STOCK_ANSWERS_CACHE:-/var/tmp/stock-answers}/venv
[ -x "$venv/bin/python" ] || python3 -m venv "$venv"
"$venv/bin/python" -c 'import iced_x86, capstone, unicorn' 2>/dev/null ||
    "$venv/bin/pip" install -q unicorn==2.1.4 capstone==5.0.7 iced-x86==1.21.0
exec "$venv/bin/python" stock-answers/native_questions.py "$@"
