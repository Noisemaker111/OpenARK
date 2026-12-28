#!/usr/bin/env bash
# Scores the Blood client in a T3 box, which has no graphics card and no ARK install:
#   bash tools/client-box.sh [score.ts arguments]    such as --json or --why hud
#   bash tools/client-box.sh -- <command>            anything else that needs an ARK client's files, at $ARK_DIR
# Nothing starts ARK. score.ts draws the recorded scenes with our own client, here on the processor (Mesa's llvmpipe),
# and compares them with the recording. The ARK files the client opens may never go on GitHub, so they stay in T3's
# private folder on Jon's server (~/private-files/noisemaker111/openark) and a box reads them through T3's gateway:
#   client.tar.zst     the files a scored run reads, the scenes already decoded (OSLC cache) and the held-out recording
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
home=/var/tmp/openark-client-box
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

# The server is a quarter of a second away, so one stream crawls; sixteen pieces at once do not.
export piece=16777216
length() { curl -fsSI "$from/$1" | tr -d '\r' | awk 'tolower($1) == "content-length:" { print $2 }'; }
pieces() { # <file> <its size>: the whole file on standard output
  # A command may end before the last piece is here, so what came whole stays for the next run.
  export parts=$home/pieces/$2-${1//\//_} url=$from/$1
  mkdir -p "$parts"
  seq -w 0 1 999 | head -n $((($2 + piece - 1) / piece)) | xargs -P16 -I{} bash -c \
    '[ -e "$parts/{}" ] || { n=$((10#{})); curl -fsS --retry 5 --retry-all-errors -r $((n * piece))-$((n * piece + piece - 1)) -o "$parts/{}.part" "$url" && mv "$parts/{}.part" "$parts/{}"; }'
  cat "$parts"/???
  rm -rf "$parts"
}

size=$(length client.tar.zst)
mkdir -p "$HOME/.cache/openark" "$HOME/.openark/truth-captures/pure-stock-v1-heldout"
if [ "$(cat "$home/bundle/size" 2>/dev/null)" != "$size" ]; then
  rm -rf "$home/bundle.part" "$home/bundle"
  mkdir -p "$home/bundle.part"
  pieces client.tar.zst "$size" | tar --zstd -xf - -C "$home/bundle.part"
  cp -r "$home/bundle.part/slice-cache" "$HOME/.cache/openark/"
  rm -rf "$home/bundle.part/slice-cache"
  echo "$size" >"$home/bundle.part/size"
  mv "$home/bundle.part" "$home/bundle"
fi
cp "$home"/bundle/heldout_stock_*.json "$HOME/.openark/truth-captures/pure-stock-v1-heldout/"
# The client looks through all of this one for the landscape's shaders, so it is here whole.
land=shootergame/content/maps/theislandsubmaps/landscapesublevel.umap
if [ ! -e "$home/bundle/files/$land" ]; then
  mkdir -p "$home/bundle/files/$(dirname "$land")"
  pieces "ark-client-maps/$land" "$(length "ark-client-maps/$land")" >"$home/land.part"
  mv "$home/land.part" "$home/bundle/files/$land"
fi

# What the bundle lacks and ARK's free dedicated server has: the sky's shaders, the cubemaps baked for reflections, the
# maps that place the island-wide ones and the graph of ARK's colour enhancer. Steam gives that server to anyone, so these come from there.
free=$home/bundle/free
wanted=$(
  cat <<'FILES'
regex:(?i)^Engine[/\\]Binaries[/\\]ThirdParty[/\\]Simul[/\\]Win64[/\\]shaderbin[/\\].*\.fxo$
regex:(?i)^ShooterGame[/\\]Content[/\\]ReflectionCaptures[/\\]TheIsland[/\\].*\.uasset$
regex:(?i)^ShooterGame[/\\]Content[/\\]Maps[/\\]TheIslandSubMaps[/\\]MasterIBL.*\.umap$
regex:(?i)^ShooterGame[/\\]Content[/\\]PrimalEarth[/\\]CoreBlueprints[/\\]ARK_PostProcess(_MIC)?\.uasset$
FILES
)
if [ "$(cat "$free/done" 2>/dev/null)" != "$wanted" ]; then
  rm -rf "$home/steam" "$free"
  mkdir -p "$home/steam/tool" "$free"
  curl -fsSL -o "$home/steam/tool.zip" https://github.com/SteamRE/DepotDownloader/releases/download/DepotDownloader_3.4.0/DepotDownloader-linux-x64.zip
  echo "a999dec66b4850fc961bd50366696d23c2d0fad7b18790e6a5647b2f19097a53  $home/steam/tool.zip" | sha256sum -c --quiet -
  python3 -m zipfile -e "$home/steam/tool.zip" "$home/steam/tool"
  chmod +x "$home/steam/tool/DepotDownloader"
  echo "$wanted" >"$home/steam/files"
  "$home/steam/tool/DepotDownloader" -app 376030 -depot 376031 -os windows -filelist "$home/steam/files" -dir "$home/steam/out" -max-downloads 24 >"$home/steam.log" || { tail -5 "$home/steam.log"; exit 1; }
  (
    cd "$home/steam/out"
    find Engine ShooterGame -type f | while read -r file; do
      to=${file,,}
      to=$free/${to/shootergame\/content\/maps/shootergame\/seekfreecontent\/maps}
      mkdir -p "$(dirname "$to")"
      mv -f "$file" "$to"
    done
  )
  rm -rf "$home/steam"
  echo "$wanted" >"$free/done"
fi

# ARK's files name each other without minding capitals, as Windows allows. The mount does the same. It lasts as long as this run,
# but the pieces of the maps it read stay on disk: a client opens every map's header, and the server is far for that.
ark=$home/ark
far=$home/far
fusermount3 -uz "$ark" 2>/dev/null || true
fusermount3 -uz "$far" 2>/dev/null || true
mkdir -p "$ark" "$far"
export RCLONE_CONFIG_MAPS_TYPE=http RCLONE_CONFIG_MAPS_URL=$from/ark-client-maps/ RCLONE_CONFIG_ARK_TYPE=union
# The server's own files (tools/server-box.sh fetches them) come last: they hold every creature and item, without the
# pictures. The other parts are all in small letters, and a folder in capitals would hide theirs: so these get links that match.
named=$HOME/ark-server/ShooterGame/Content
server=
if [ -d "$named" ]; then
  [ -e "$home/server/done" ] && [ ! "$named" -nt "$home/server/done" ] || {
    rm -rf "$home/server"
    bun -e '
      const { mkdirSync, linkSync, symlinkSync, readdirSync } = require("node:fs");
      const [from, to] = process.argv.slice(1);
      const link = (a, b) => { try { linkSync(a, b); } catch { try { symlinkSync(a, b); } catch {} } };
      const walk = (a, b) => { mkdirSync(b, { recursive: true }); for (const e of readdirSync(a, { withFileTypes: true })) e.isDirectory() ? walk(`${a}/${e.name}`, `${b}/${e.name.toLowerCase()}`) : link(`${a}/${e.name}`, `${b}/${e.name.toLowerCase()}`); };
      walk(from, to);' "$named" "$home/server/shootergame/content"
    touch "$home/server/done"
  }
  server=" $home/server:ro"
fi
export RCLONE_CONFIG_ARK_UPSTREAMS="$home/bundle/files:ro $free:ro $far:ro$server"
mounts=()
trap 'fusermount3 -uz "$ark" 2>/dev/null || true; fusermount3 -uz "$far" 2>/dev/null || true; kill "${mounts[@]}" 2>/dev/null || true' EXIT
rclone mount maps: "$far" --read-only --dir-cache-time 24h --attr-timeout 1h --log-file "$home/mount.log" \
  --cache-dir "$HOME/.cache/openark-client-box" --vfs-cache-mode full --vfs-cache-max-age 720h --vfs-cache-max-size 3G --vfs-fast-fingerprint \
  --vfs-read-chunk-size 4M --vfs-read-chunk-size-limit 64M --vfs-read-ahead 32M --buffer-size 4M &
mounts+=($!)
for _ in $(seq 100); do [ ! -d "$far/shootergame" ] || break; sleep 0.2; done
rclone mount ark: "$ark" --read-only --vfs-case-insensitive --dir-cache-time 24h --attr-timeout 1h --log-file "$home/mount.log" &
mounts+=($!)
for _ in $(seq 100); do [ ! -d "$ark/engine" ] || break; sleep 0.2; done
[ -d "$ark/engine" ] || { grep -v "Config file" "$home/mount.log" | tail -3 | sed 's#//[^@/ ]*@#//#g'; exit 1; }
# Asking the far server about each takes minutes, so the answer is kept until the list or the bundle changes.
asked=$(cat "$home/bundle/size" tools/client-files-wanted.txt | sha256sum)
if [ "$(head -1 "$home/lacking" 2>/dev/null)" != "$asked" ]; then
  { echo "$asked"; grep -v '^#' tools/client-files-wanted.txt | grep . | while read -r file; do [ -s "$ark/$file" ] || echo "  $file"; done; } >"$home/lacking.part"
  mv "$home/lacking.part" "$home/lacking"
fi
lacking=$(tail -n +2 "$home/lacking")
[ -z "$lacking" ] || printf 'The store lacks these files of an ARK client, so what they draw is missing here (tools/client-files-wanted.txt):\n%s\n' "$lacking" >&2
# score.ts builds from its own copy of the tree, which needs its packages beside it.
build=$HOME/.cache/openark-client-truth/source/blood-ark-client
mkdir -p "$build"
cp blood-ark-client/package.blood blood-ark-client/package.lock "$build/"
(cd "$build" && blood pkg fetch >/dev/null)
export ARK_DIR=$ark VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.json
# `bash tools/client-box.sh -- <command>` runs that instead, with ARK_DIR on the same files.
if [ "${1:-}" = -- ]; then
  shift
  "$@"
else
  bun truth-pack/score.ts "$@"
fi
