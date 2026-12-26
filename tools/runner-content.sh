#!/usr/bin/env bash
# Puts the game content the tests read on a fresh runner (door.json `runnerSetup`; door runs it when a `runnerNeeds` path
# is missing). The dedicated server is a free Steam download (app 376030, 22.9 GB, 10 GB sent, 206 s on an 8-core Colab
# session). Steam's own steamcmd is 32-bit and never gets online there, so DepotDownloader fetches it. The workshop mods
# are not in it: the PC that keeps the session puts them in ~/ark-mods.tar.gz (compute tools/compute-pool/colab-runner.mjs).
# The folder gets its name last, so a half-made one never looks whole.
set -euo pipefail
version=3.4.0
part=/srv/ark/server.part
[ ! -e /srv/ark/server ] || exit 0
mkdir -p /opt/depotdownloader "$part"
if [ ! -x /opt/depotdownloader/DepotDownloader ]; then
  zip=$(mktemp)
  curl -fsSL "https://github.com/SteamRE/DepotDownloader/releases/download/DepotDownloader_$version/DepotDownloader-linux-x64.zip" -o "$zip"
  python3 -m zipfile -e "$zip" /opt/depotdownloader
  chmod +x /opt/depotdownloader/DepotDownloader
  rm -f "$zip"
fi
mkdir -p "$part/ShooterGame/Content/Mods"
(cd /opt/depotdownloader && ./DepotDownloader -app 376030 -os linux -dir "$part" -max-downloads 32 >/tmp/depot.log 2>&1) || { tail -5 /tmp/depot.log; exit 1; }
for _ in {1..120}; do [ ! -e ~/ark-mods.tar.gz ] || break; sleep 1; done
tar -xzf ~/ark-mods.tar.gz -C "$part/ShooterGame/Content/Mods"
mv "$part" /srv/ark/server
