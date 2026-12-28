#!/usr/bin/env bash
# Only the score is published. The two sessions and all game data stay local.
set -euo pipefail
cd "$(dirname "$0")/.."
export PYTHONPATH="$PWD/stock-answers${PYTHONPATH:+:$PYTHONPATH}"
export PYTHONDONTWRITEBYTECODE=1
out=$(mktemp)
trap 'rm -f "$out"' EXIT
python3 playable/evening.py >"$out"
cat "$out"
if [[ ${1:-} == --publish ]]; then
  git fetch -q origin main
  main=$(git rev-parse FETCH_HEAD)
  [[ $(jq -r .commit "$out") == "$main" && -z $(git status --porcelain --untracked-files=normal) ]] || { echo "Publish only a clean build of current main" >&2; exit 1; }
  blob=$(git hash-object -w "$out")
  tree=$(printf '100644 blob %s\tscore.json\n' "$blob" | git mktree)
  parent=()
  if git ls-remote --exit-code origin refs/heads/playable >/dev/null; then
    git fetch -q origin playable
    parent=(-p "$(git rev-parse FETCH_HEAD)")
  fi
  score=$(jq -r '"The Island evening: \(.passed) / \(.total) at \(.commit[:9])"' "$out")
  new=$(git -c user.name=playable -c user.email=playable@users.noreply.github.com commit-tree "$tree" "${parent[@]}" -m "$score")
  git push origin "$new:refs/heads/playable"
fi
