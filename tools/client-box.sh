#!/usr/bin/env bash
# Scores the Blood client in a T3 box, which has no graphics card and no ARK install:
#   bash tools/client-box.sh [score.ts arguments]    such as --json or --why hud
# Nothing starts ARK. score.ts draws the recorded scenes with our own client, here on the processor (Mesa's llvmpipe),
# and compares them with the recording. The ARK files the client opens may never go on GitHub, so they stay in T3's
# private folder on Jon's server (~/private-files/noisemaker111/openark) and a box reads them through T3's gateway:
#   client.tar.zst     the small files, the scenes already decoded (OSLC cache), the one map
#                      they read whole, and the held-out recording
#   ark-client-maps/   the big maps, read in place a piece at a time: with the decoded scenes only slivers are needed
# A client that decodes scenes differently (a new `slice_v` number) reads the maps whole, which takes minutes once.
# The decoded scenes check the size of every map around them, so those maps must all be there, opened or not.
# "not found" for a file that ARK does have means that nothing opened it before: ask for it to be added there.
set -euo pipefail
cd "$(dirname "$0")/.."
# The box's git already goes through that gateway, with this box's own pass in the address.
gateway=$(git config --get-urlmatch http.proxy https://github.com/ || true)
[ -n "$gateway" ] || { echo "only a T3 box has the gateway this reads from" >&2; exit 1; }
from=${gateway%/}/files/noisemaker111/openark
home=$HOME/.cache/openark-client-box
mkdir -p "$home"

packages=""
command -v rclone >/dev/null && command -v fusermount3 >/dev/null || packages="rclone fuse3"
command -v zstd >/dev/null || packages="$packages zstd"
[ -e /usr/share/vulkan/icd.d/lvp_icd.json ] || packages="$packages mesa-vulkan-drivers libvulkan1"
if [ -n "$packages" ]; then
  # shellcheck disable=SC2086
  { sudo -n apt-get install -y -q $packages || { sudo -n apt-get update -q && sudo -n apt-get install -y -q $packages; }; } >"$home/apt.log" 2>&1 || {
    tail -5 "$home/apt.log"
    exit 1
  }
fi

library=$HOME/.cache/wgpu-native
if [ ! -e "$library/lib/libwgpu_native.so" ]; then
  curl -fsSL -o "$home/wgpu.zip" https://github.com/gfx-rs/wgpu-native/releases/download/v29.0.1.1/wgpu-linux-x86_64-release.zip
  echo "95a4d90c071005a98d03eab348beaa6b07e16eb00d1dcdb9f8348f75eb97ec5a  $home/wgpu.zip" | sha256sum -c --quiet -
  mkdir -p "$library"
  python3 -m zipfile -e "$home/wgpu.zip" "$library"
fi

size=$(curl -fsSI "$from/client.tar.zst" | tr -d '\r' | awk 'tolower($1) == "content-length:" { print $2 }')
mkdir -p "$HOME/.cache/openark" "$HOME/.openark/truth-captures/pure-stock-v1-heldout"
if [ "$(cat "$home/bundle/size" 2>/dev/null)" != "$size" ]; then
  # The server is a quarter of a second away, so one stream crawls; sixteen pieces at once do not.
  piece=16777216
  rm -rf "$home/pieces" "$home/bundle.part"
  mkdir -p "$home/pieces" "$home/bundle.part"
  export from piece home
  seq -w 0 1 999 | head -n $(((size + piece - 1) / piece)) | xargs -P16 -I{} bash -c \
    'n=$((10#{})); curl -fsS --retry 5 --retry-all-errors -r $((n * piece))-$((n * piece + piece - 1)) -o "$home/pieces/{}" "$from/client.tar.zst"'
  cat "$home"/pieces/* | tar --zstd -xf - -C "$home/bundle.part"
  rm -rf "$home/pieces" "$home/bundle" "$home/read"
  cp -r "$home/bundle.part/slice-cache" "$HOME/.cache/openark/"
  rm -rf "$home/bundle.part/slice-cache"
  echo "$size" >"$home/bundle.part/size"
  mv "$home/bundle.part" "$home/bundle"
fi
cp "$home"/bundle/heldout_stock_*.json "$HOME/.openark/truth-captures/pure-stock-v1-heldout/"

# ARK's files name each other without minding capitals, as Windows allows. The mount does the same. It lasts as long as this run.
ark=$home/ark
fusermount3 -uz "$ark" 2>/dev/null || true
mkdir -p "$ark"
RCLONE_CONFIG_MAPS_TYPE=http RCLONE_CONFIG_MAPS_URL=$from/ark-client-maps/ RCLONE_CONFIG_ARK_TYPE=union \
  RCLONE_CONFIG_ARK_UPSTREAMS="$home/bundle/files:ro maps::ro" \
  rclone mount ark: "$ark" --read-only --vfs-case-insensitive --dir-cache-time 24h --attr-timeout 1h \
  --log-file "$home/mount.log" &
mount=$!
trap 'fusermount3 -uz "$ark" 2>/dev/null || true; kill $mount 2>/dev/null || true' EXIT
for _ in $(seq 100); do [ ! -d "$ark/engine" ] || break; sleep 0.2; done
[ -d "$ark/engine" ] || { grep -v "Config file" "$home/mount.log" | tail -3 | sed 's#//[^@/ ]*@#//#g'; exit 1; }
# score.ts builds from its own copy of the tree, which needs its packages beside it.
build=$HOME/.cache/openark-client-truth/source/blood-ark-client
mkdir -p "$build"
cp blood-ark-client/package.blood blood-ark-client/package.lock "$build/"
(cd "$build" && blood pkg fetch >/dev/null)
export ARK_DIR=$ark VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.json
bun truth-pack/score.ts "$@"
