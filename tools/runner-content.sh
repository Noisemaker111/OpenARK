#!/usr/bin/env bash
# Puts the game content the tests read on a fresh runner (door.json `runnerSetup`; door runs it when a `runnerNeeds` path
# is missing). The dedicated server is a free Steam download (app 376030, 22.9 GB, 10 GB sent, 206 s on an 8-core Colab
# session). Steam's own steamcmd is 32-bit and never gets online there, so DepotDownloader fetches it. The workshop mods
# are not in it: the runner's hub sends the ones its own tests can read (compute tools/compute-pool/colab-runner.mjs).
# The hub also sends the pinned ShooterGame.pdb that the Windows-only crates are checked against (build.rs `runner_pdb`).
# The folder gets its name last, so a half-made one never looks whole.
set -euo pipefail
version=3.4.0
part=/srv/ark/server.part
[ ! -e /srv/ark/server ] || exit 0
# shellcheck source=/dev/null
. ~/.ssh/door_hub
hub() { ssh -n -i ~/.ssh/tunnel -p "$DOOR_HUB_PORT" -o BatchMode=yes "$DOOR_HUB" "$@"; }
inputs=~/.cache/compute-pool/inputs-v1
pdb=$(grep -o '"pdbSha256": *"[0-9a-f]*' "$DOOR_CHECKOUT/tools/gate/windows-client.json" | cut -d'"' -f4)
if [ ! -e "$inputs/$pdb" ]; then
  mkdir -p "$inputs"
  hub input "$pdb" > "$inputs/$pdb.part"
  echo "$pdb  $inputs/$pdb.part" | sha256sum -c --quiet -
  mv "$inputs/$pdb.part" "$inputs/$pdb"
fi
mkdir -p /opt/depotdownloader "$part"
if [ ! -x /opt/depotdownloader/DepotDownloader ]; then
  zip=$(mktemp)
  curl -fsSL "https://github.com/SteamRE/DepotDownloader/releases/download/DepotDownloader_$version/DepotDownloader-linux-x64.zip" -o "$zip"
  python3 -m zipfile -e "$zip" /opt/depotdownloader
  chmod +x /opt/depotdownloader/DepotDownloader
  rm -f "$zip"
fi
mkdir -p "$part/ShooterGame/Content/Mods"
hub mods | tar -xf - -C "$part/ShooterGame/Content/Mods" &
mods=$!
(cd /opt/depotdownloader && ./DepotDownloader -app 376030 -os linux -dir "$part" -max-downloads 32 >/tmp/depot.log 2>&1) || { tail -5 /tmp/depot.log; exit 1; }
wait "$mods"
mv "$part" /srv/ark/server
