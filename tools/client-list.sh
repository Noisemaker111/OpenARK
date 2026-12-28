#!/usr/bin/env bash
# What your change moves on the list of everything ARK's own client does:
#   bash tools/client-list.sh
# It asks our client ARK's own questions (tools/client-answers.sh), marks the list from this checkout's source and names every
# entry that stands otherwise than on trunk: newly there, newly exact, or lost. The queue marks trunk after every merge.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.blood/bin:$PATH"
out=${TMPDIR:-/var/tmp}/client-answers-lists
mkdir -p "$out"
git fetch -q origin client-list
git show FETCH_HEAD:marks.tsv >"$out/trunk-marks.tsv"
bash tools/client-answers.sh >"$out/answers.txt"
grep -E 'asked .*, [1-9][0-9]* answers differ' "$out/answers.txt" || true
echo "Against trunk at $(git show FETCH_HEAD:score.json | jq -r '.commit[0:9]'):"
blood run ark-client-list -- match --since "$out/trunk-marks.tsv"
