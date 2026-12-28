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
is=$(curl -fsSI "$from/player-copy.tar" | tr -d '\r' | grep -iE '^(content-length|last-modified|etag):' | sort)
[ "$(cat "$home/is" 2>/dev/null)" != "$is" ] || exit 0
rm -rf "$home/is" "$home/files" "$home/files.part"
mkdir "$home/files.part"
pieces player-copy.tar "$(length player-copy.tar)" | tar -xf - --no-same-owner -C "$home/files.part"
mv "$home/files.part" "$home/files"
echo "$is" >"$home/is"
