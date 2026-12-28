#!/usr/bin/env bash
# Only the score is published. The two sessions and all game data stay local.
set -euo pipefail
cd "$(dirname "$0")/.."
export PYTHONPATH="$PWD/stock-answers${PYTHONPATH:+:$PYTHONPATH}"
export PYTHONDONTWRITEBYTECODE=1
out=$(mktemp)
trap 'rm -f "$out"' EXIT
clean_at() {
  [[ $(git rev-parse HEAD) == "$1" && -z $(git status --porcelain --untracked-files=normal) ]] ||
    { echo "Publish only from the same clean main checkout" >&2; exit 1; }
}
if [[ ${1:-} == --publish ]]; then
  git fetch -q origin main
  main=$(git rev-parse FETCH_HEAD)
  clean_at "$main"
fi
python3 playable/evening.py >"$out"
cat "$out"
if [[ ${1:-} == --publish ]]; then
  # Merges during the two sessions don't change the checkout under test.
  clean_at "$main"
  [[ $(jq -r .commit "$out") == "$main" ]]
  git fetch -q origin main
  git merge-base --is-ancestor "$main" FETCH_HEAD
  blob=$(git hash-object -w "$out")
  tree=$(printf '100644 blob %s\tscore.json\n' "$blob" | git mktree)
  parent=()
  if git ls-remote --exit-code origin refs/heads/playable >/dev/null; then
    git fetch -q origin playable
    previous=$(git show FETCH_HEAD:score.json | jq -er .commit)
    git merge-base --is-ancestor "$previous" "$main" ||
      { echo "A newer main score is already published" >&2; exit 1; }
    parent=(-p "$(git rev-parse FETCH_HEAD)")
  fi
  score=$(jq -r '"The Island evening: \(.passed) / \(.total) at \(.commit[:9])"' "$out")
  new=$(git -c user.name=playable -c user.email=playable@users.noreply.github.com commit-tree "$tree" "${parent[@]}" -m "$score")
  git push origin "$new:refs/heads/playable"
fi
