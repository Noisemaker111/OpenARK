#!/usr/bin/env bash
# Puts the game content the tests read on a fresh runner (door.json `runnerSetup`; door runs it when a `runnerNeeds` path
# is missing, and the queue on GitHub when a waiting change needs it). The dedicated server is a free Steam download (app
# 376030, 22.9 GB, 10 GB sent, 5 minutes on a GitHub runner), and the Workshop mods the recordings use are free too. Steam's
# own steamcmd is 32-bit and on some runners never gets online, so DepotDownloader fetches both.
# ARK_FILES, when set, lists the only server files to fetch (the queue on GitHub: the ones the score and tests open).
# ARK_SERVER_DIR, when set, is where the server goes instead of /srv/ark/server (a T3 box, which may not create /srv/ark).
# ARK_OS, when set, is whose server: windows has the libraries the game itself ships.
# The folder gets its name last, so a half-made one never looks whole. One that is there is left as it is; with ARK_REFRESH it is
# brought up to ARK_FILES, fetching only what is missing or has changed (content-refresh.ts).
# ARK_DOWNLOADER, when set, is the folder DepotDownloader is in.
set -euo pipefail
version=3.4.0
server=${ARK_SERVER_DIR:-/srv/ark/server}
part=$server.part
steam=${ARK_DOWNLOADER:-/opt/depotdownloader}
mods=${ARK_MODS:-1404697612 1967741708 1428596566 569786012 761535755 562231559 731604991 2016338122 3416351002}
[ ! -e "$server" ] || [ -n "${ARK_REFRESH:-}" ] || exit 0
[ -w "$steam" ] || mkdir -p "$steam" 2>/dev/null || { sudo mkdir -p "$steam" && sudo chown "$(id -un)" "$steam"; }
if [ ! -x "$steam/DepotDownloader" ]; then
  zip=$(mktemp)
  curl -fsSL "https://github.com/SteamRE/DepotDownloader/releases/download/DepotDownloader_$version/DepotDownloader-linux-x64.zip" -o "$zip"
  python3 -m zipfile -e "$zip" "$steam"
  chmod +x "$steam/DepotDownloader"
  rm -f "$zip"
fi
[ ! -e "$server" ] || exec bun "$(dirname "$0")/content-refresh.ts" "$server" "$ARK_FILES" $mods
mkdir -p "$part/ShooterGame/Content/Mods"
# All at once: one after another the eight mods took a minute by themselves. Started together one of them crashes now and then
# before it fetches anything, so each gets three tries; what is already there is not fetched again.
fetch() { # <log> <argument>...
  local log=$1 try
  shift
  for try in 1 2 3; do
    (cd "$steam" && ./DepotDownloader "$@") >"$log" 2>&1 && return
    echo "$(basename "$log") failed (try $try): $(grep -m3 -i 'exception\|error' "$log" || tail -3 "$log")"
    # Another try finds no more room.
    ! grep -qi 'no space left' "$log" || return 1
  done
  return 1
}
fetch "/tmp/depot-$$.log" -app 376030 -os "${ARK_OS:-linux}" -dir "$part" ${ARK_FILES:+-filelist "$ARK_FILES"} -max-downloads "${ARK_DOWNLOADS:-32}" &
waits=$!
for id in $mods; do
  # Its `.mod` is written last: a fetch that was cut off had this one whole.
  if [ -e "$part/ShooterGame/Content/Mods/$id.mod" ]; then rm -rf "$part.mod-$id" && continue; fi
  { fetch "/tmp/depot-mod-$id.log" -app 346110 -pubfile "$id" -dir "$part.mod-$id" &&
    bun "$(dirname "$0")/workshop-unpack.ts" "$part.mod-$id" "$part/ShooterGame/Content/Mods" "$id" &&
    rm -rf "$part.mod-$id"; } &
  waits="$waits $!"
done
# All of them, so that none is still writing after this has failed.
failed=
for pid in $waits; do wait "$pid" || failed=1; done
[ -z "$failed" ] || exit 1
mv "$part" "$server"
