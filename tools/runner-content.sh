#!/usr/bin/env bash
# Puts the game content the tests read on a fresh runner (door.json `runnerSetup`; door runs it when a `runnerNeeds` path
# is missing, and the queue on GitHub when a waiting change needs it). The dedicated server is a free Steam download (app
# 376030, 22.9 GB, 10 GB sent, 5 minutes on a GitHub runner), and the Workshop mods the recordings use are free too. Steam's
# own steamcmd is 32-bit and on some runners never gets online, so DepotDownloader fetches both.
# ARK_FILES, when set, lists the only server files to fetch (the queue on GitHub: the ones the score and tests open).
# ARK_SERVER_DIR, when set, is where the server goes instead of /srv/ark/server (a T3 box, which may not create /srv/ark).
# The folder gets its name last, so a half-made one never looks whole.
set -euo pipefail
version=3.4.0
server=${ARK_SERVER_DIR:-/srv/ark/server}
part=$server.part
[ ! -e "$server" ] || exit 0
mkdir -p /opt/depotdownloader "$part"
if [ ! -x /opt/depotdownloader/DepotDownloader ]; then
  zip=$(mktemp)
  curl -fsSL "https://github.com/SteamRE/DepotDownloader/releases/download/DepotDownloader_$version/DepotDownloader-linux-x64.zip" -o "$zip"
  python3 -m zipfile -e "$zip" /opt/depotdownloader
  chmod +x /opt/depotdownloader/DepotDownloader
  rm -f "$zip"
fi
mkdir -p "$part/ShooterGame/Content/Mods"
# All at once: one after another the eight mods took a minute by themselves. Each keeps its settings in a folder of its own:
# started together on a fresh machine they all make the same one, and those that lose the race crash.
(cd /opt/depotdownloader && XDG_DATA_HOME=$(mktemp -d) ./DepotDownloader -app 376030 -os linux -dir "$part" ${ARK_FILES:+-filelist "$ARK_FILES"} -max-downloads "${ARK_DOWNLOADS:-32}" >/tmp/depot.log 2>&1) || { tail -5 /tmp/depot.log; exit 1; } &
waits=$!
for id in ${ARK_MODS:-1404697612 1967741708 1428596566 569786012 761535755 562231559 731604991 2016338122}; do
  { XDG_DATA_HOME=$(mktemp -d) /opt/depotdownloader/DepotDownloader -app 346110 -pubfile "$id" -dir "$part.mod-$id" >"/tmp/depot-mod-$id.log" 2>&1 &&
    bun "$(dirname "$0")/workshop-unpack.ts" "$part.mod-$id" "$part/ShooterGame/Content/Mods" "$id" &&
    rm -rf "$part.mod-$id"; } || { tail -5 "/tmp/depot-mod-$id.log"; exit 1; } &
  waits="$waits $!"
done
for pid in $waits; do wait "$pid"; done
mv "$part" "$server"
