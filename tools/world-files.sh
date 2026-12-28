#!/usr/bin/env bash
# Runs a command that needs an ARK client's files on a machine without ARK, with $ARK_DIR on them:
#   bash tools/world-files.sh <command>
#   bash tools/world-files.sh --whole     brings the big maps here whole (7 GB, some half an hour; run it again until it says so),
#                                         for work on the world itself: from then on nothing of them is read from afar
# Nothing starts ARK. The ARK files the client opens may never go on GitHub, so they stay in T3's private folder on
# Jon's server (~/private-files/noisemaker111/openark) and a box reads them through T3's gateway:
#   client.tar.zst     the files a drawn scene reads, and the scenes already decoded (OSLC cache)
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
  # A command may end before the last piece is here, so all that came stays, and the next run goes on from the very byte.
  export parts=$home/pieces/$2-${1//\//_} url=$from/$1 size=$2
  mkdir -p "$parts"
  seq -w 0 1 999 | head -n $((($2 + piece - 1) / piece)) | xargs -P16 -I{} bash -c '
    first=$((10#{} * piece)) last=$((10#{} * piece + piece - 1)) tries=0
    [ "$last" -lt "$size" ] || last=$((size - 1))
    [ ! -e "$parts/{}" ] || exit 0
    touch "$parts/{}.part"
    while here=$(stat -c %s "$parts/{}.part"); [ $((first + here)) -le "$last" ]; do
      [ $((tries++)) -lt 8 ] || exit 1
      curl -fsS -r $((first + here))-"$last" "$url" >>"$parts/{}.part" || sleep 1
    done
    mv "$parts/{}.part" "$parts/{}"'
  cat "$parts"/???
  rm -rf "$parts"
}

size=$(length client.tar.zst)
mkdir -p "$HOME/.cache/openark"
if [ "$(cat "$home/bundle/size" 2>/dev/null)" != "$size" ]; then
  rm -rf "$home/bundle.part" "$home/bundle"
  mkdir -p "$home/bundle.part"
  pieces client.tar.zst "$size" | tar --zstd -xf - -C "$home/bundle.part"
  cp -r "$home/bundle.part/slice-cache" "$HOME/.cache/openark/"
  rm -rf "$home/bundle.part/slice-cache"
  echo "$size" >"$home/bundle.part/size"
  mv "$home/bundle.part" "$home/bundle"
fi
# The client looks through all of this one for the landscape's shaders, so it is here whole.
land=shootergame/content/maps/theislandsubmaps/landscapesublevel.umap
if [ ! -e "$home/bundle/files/$land" ]; then
  mkdir -p "$home/bundle/files/$(dirname "$land")"
  pieces "ark-client-maps/$land" "$(length "ark-client-maps/$land")" >"$home/land.part"
  mv "$home/land.part" "$home/bundle/files/$land"
fi

if [ "${1:-}" = --whole ]; then
  export RCLONE_CONFIG_MAPS_TYPE=http RCLONE_CONFIG_MAPS_URL=$from/ark-client-maps/
  whole() { # <map>: put in its place once all of it is here
    [ ! -e "$home/bundle/files/$1" ] || return 0
    mkdir -p "$(dirname "$home/bundle/files/$1")"
    pieces "ark-client-maps/$1" "$(length "ark-client-maps/$1")" >"$home/bundle/files/$1.part"
    mv "$home/bundle/files/$1.part" "$home/bundle/files/$1"
    echo "$1"
  }
  export -f whole pieces length
  export home from
  rclone lsf maps: -R --files-only --http-no-head --checkers 64 --include '*.umap' 2>/dev/null | xargs -P4 -I{} bash -euo pipefail -c 'whole {}'
  echo "every map is here"
  exit 0
fi

# What the bundle lacks and ARK's free dedicated server has: the sky's shaders, the cubemaps baked for reflections, the
# maps that place the island-wide ones and the graph of ARK's colour enhancer. Steam gives that server to anyone, so these come from there.
free=$home/bundle/free
wanted=$(
  cat <<'FILES'
regex:(?i)^Engine[/\\]Content[/\\]Functions[/\\].*\.uasset$
regex:(?i)^ShooterGame[/\\]Content[/\\]PrimalEarth[/\\]CoreMaterials[/\\]Functions[/\\].*\.uasset$
regex:(?i)^Engine[/\\]Binaries[/\\]ThirdParty[/\\]Simul[/\\]Win64[/\\]shaderbin[/\\].*\.fxo$
regex:(?i)^ShooterGame[/\\]Content[/\\]ReflectionCaptures[/\\]TheIsland[/\\].*\.uasset$
regex:(?i)^ShooterGame[/\\]Content[/\\]Maps[/\\]TheIslandSubMaps[/\\]MasterIBL.*\.umap$
regex:(?i)^ShooterGame[/\\]Content[/\\]PrimalEarth[/\\]CoreBlueprints[/\\]ARK_PostProcess(_MIC)?\.uasset$
regex:(?i)^ShooterGame[/\\]Content[/\\]PrimalEarth[/\\]Environment[/\\]Materials[/\\](Snow)?IslandParameters\.uasset$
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
# The far server is asked once a day which maps it has. The joined folder sees links to them, so opening anything else asks
# nobody; it used to ask for every folder, six seconds of every start.
maps=$home/maps
export RCLONE_CONFIG_ARK_UPSTREAMS="$home/bundle/files:ro $free:ro $maps:ro$server"
mounts=()
trap 'fusermount3 -uz "$ark" 2>/dev/null || true; fusermount3 -uz "$far" 2>/dev/null || true; kill "${mounts[@]}" 2>/dev/null || true' EXIT
rclone mount maps: "$far" --read-only --dir-cache-time 24h --attr-timeout 1h --log-file "$home/mount.log" \
  --checkers 64 --cache-dir "$HOME/.cache/openark-client-box" --vfs-cache-mode full --vfs-cache-max-age 720h --vfs-cache-max-size 3G --vfs-fast-fingerprint \
  --vfs-read-chunk-size 4M --vfs-read-chunk-size-limit 64M --vfs-read-ahead 32M --buffer-size 4M &
mounts+=($!)
for _ in $(seq 100); do [ ! -d "$far/shootergame" ] || break; sleep 0.2; done
if [ -z "$(find "$maps/done" -mmin -1440 2>/dev/null)" ]; then
  rm -rf "$maps"
  mkdir -p "$maps"
  # Names alone, many folders at once: asking for every file's size as well took minutes.
  rclone lsf maps: -R --files-only --http-no-head --checkers 64 --log-file "$home/mount.log" >"$home/maps.names"
  sed 's|/[^/]*$||' "$home/maps.names" | sort -u | (cd "$maps" && xargs -d '\n' mkdir -p)
  while IFS= read -r name; do printf '%s\0%s\0' "$far/$name" "$maps/$name"; done <"$home/maps.names" | xargs -0 -n2 -P8 ln -s
  touch "$maps/done"
fi
rclone mount ark: "$ark" --copy-links --read-only --vfs-case-insensitive --dir-cache-time 24h --attr-timeout 1h --log-file "$home/mount.log" &
mounts+=($!)
for _ in $(seq 100); do [ ! -d "$ark/engine" ] || break; sleep 0.2; done
[ -d "$ark/engine" ] || { grep -v "Config file" "$home/mount.log" | tail -3 | sed 's#//[^@/ ]*@#//#g'; exit 1; }
export ARK_DIR=$ark VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.json
"$@"
