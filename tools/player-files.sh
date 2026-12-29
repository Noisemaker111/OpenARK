#!/usr/bin/env bash
# Puts what T3's private folder has of a player's copy of ARK in /var/tmp/openark-player-copy/files, by the game's own paths: the
# recordings and shapes the free server's files leave out. When another copy lies there (player-copy.tar), that one comes instead.
#   bash tools/player-files.sh
# Nothing of it may go on GitHub, nor a sample of it. Nothing of ARK starts.
set -euo pipefail
cd "$(dirname "$0")/.."
home=/var/tmp/openark-player-copy
source tools/private-files.sh
mkdir -p "$home"
exec 9>"$home/index.lock"
flock -n 9 || { echo "Another player-copy comparison is running." >&2; exit 1; }
is=$(curl -fsSI "$from/player-copy.tar" | tr -d '\r' | grep -iE '^(content-length|last-modified|etag):' | sort)
[ ! -L "$home/files" ] || { echo "A batch is mounted at $home/files. Leaving it untouched." >&2; exit 1; }
if [ -d "$home/files" ] && [ "$(cat "$home/is" 2>/dev/null)" = "$is" ]; then exit 0; fi
# The small-copy downloader stages both the pieces and the unpacked files.
# Never discard a working copy to make room for a replacement that cannot fit.
bytes=$(awk 'tolower($1) == "content-length:" {print $2}' <<<"$is")
[[ $bytes =~ ^[0-9]+$ && $bytes -gt 0 ]] || { echo "Missing private archive length." >&2; exit 1; }
free=$(df -B1 --output=avail "$home" | tail -1)
if (( bytes * 2 >= free || bytes > 1000 * piece )); then
  echo "Player archive too large to unpack here. Index it with bash tools/prove-player-copy.sh --private --batches 1." >&2
  if [[ ${1:-} == --compare && ! -e "$home/files" ]]; then
    echo "Comparing from stamped reader numbers only." >&2
    exit 0
  fi
  exit 1
fi
rm -rf "$home/files.part"
mkdir "$home/files.part"
pieces player-copy.tar "$bytes" | tar -xf - --no-same-owner -C "$home/files.part"
rm -rf "$home/is" "$home/files"
mv "$home/files.part" "$home/files"
echo "$is" >"$home/is"
