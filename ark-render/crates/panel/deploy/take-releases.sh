#!/usr/bin/env bash
# Makes this box take each release (`openark ship`) by itself (blood/panel/follow.blood). Once, as root. Safe to run again.
#
#   sudo bash take-releases.sh vX.Y.Z    first time: also puts that build's website and map tool on, which can follow
#   sudo bash take-releases.sh           the website here can follow already: only the timer
#
# No map is started, stopped or changed here. The website restarts (~1 s).
set -euo pipefail
A=/srv/ark
BUILDS=https://github.com/Noisemaker111/OpenARK/releases/download/server
VERSION="${1:-}"

# Only ark-panel's own process is told to stop: a map job it started goes on to its end.
mkdir -p /etc/systemd/system/ark-panel.service.d
printf '[Service]\nKillMode=mixed\nEnvironment=ARK_CONFIG=%s/private.json\n' "$A" > /etc/systemd/system/ark-panel.service.d/follow.conf

if [ -n "$VERSION" ]; then
  [[ "$VERSION" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "not a version: $VERSION"; exit 2; }
  tmp="$(mktemp -d)"
  trap 'rm -rf "$tmp"' EXIT
  curl -fsSL --retry 3 "$BUILDS/build-$VERSION.json" -o "$tmp/build.json"
  curl -fsSL --retry 3 "$BUILDS/openark-server-$VERSION.tar.gz" -o "$tmp/build.tar.gz"
  want="$(grep -oE 'sha256\\":\\"[0-9a-f]{64}' "$tmp/build.json" | grep -oE '[0-9a-f]{64}$')"
  echo "$want  $tmp/build.tar.gz" | sha256sum -c --quiet
  mkdir "$tmp/new"
  tar -xzf "$tmp/build.tar.gz" -C "$tmp/new" --no-same-owner

  # Everything replaced here, to put back by hand: the copy is named in the last line.
  keep="$A/backups/before-following-$(date -u +%Y%m%dT%H%M%SZ)"
  install -d -o ark -g ark "$keep" "$keep/bin"
  for f in panel.json server.json private.json server-base.json; do [ -f "$A/$f" ] && cp -p "$A/$f" "$keep/"; done
  for b in openark-panel ark arkswarm ark-restore; do
    [ -f "$A/bin/$b" ] && cp -p "$A/bin/$b" "$keep/bin/"
    install -o ark -g ark -m 755 "$tmp/new/bin/$b" "$A/bin/$b.new" && mv "$A/bin/$b.new" "$A/bin/$b"
  done
  [ -d "$A/panel-static/dist" ] && cp -rp "$A/panel-static/dist" "$keep/site"
  install -d -o ark -g ark "$A/panel-static/dist"
  cp -r "$tmp/new/site/." "$A/panel-static/dist/"
  chown -R ark:ark "$A/panel-static/dist"
  # The repo's file as this box had it before: with 40, so the first build brings 120, and without what this box never
  # had (which maps run, names, settings the repo named since), so those arrive too. Every value set on the website stays.
  if [ ! -f "$A/server-base.json" ] && [ -f "$A/panel.json" ]; then
    python3 -I - "$tmp/new/server.json" "$A/panel.json" "$A/server-base.json" <<'PY'
import json, sys
repo, box = (json.load(open(p)) for p in sys.argv[1:3])
base = {k: v for k, v in repo.items() if k in box}
base["settings"] = {k: "40.0" if k.endswith("|EggHatchSpeedMultiplier") else v for k, v in repo["settings"].items() if k in box["settings"]}
json.dump(base, open(sys.argv[3], "w"))
PY
    chown ark:ark "$A/server-base.json"
  fi
  systemctl daemon-reload
  systemctl restart ark-panel
  for _ in $(seq 60); do curl -sf -o /dev/null http://127.0.0.1:8080/api/auth/info && break; sleep 0.5; done
  if ! curl -sf -o /dev/null http://127.0.0.1:8080/api/auth/info || [ ! -f "$A/private.json" ]; then
    for b in openark-panel ark arkswarm ark-restore; do [ -f "$keep/bin/$b" ] && cp -p "$keep/bin/$b" "$A/bin/$b.new" && mv "$A/bin/$b.new" "$A/bin/$b"; done
    [ -f "$keep/panel.json" ] && cp -p "$keep/panel.json" "$A/panel.json"
    rm -f /etc/systemd/system/ark-panel.service.d/follow.conf
    systemctl daemon-reload
    systemctl restart ark-panel
    echo "the new website did not answer: the old one is back, and this box takes no releases"
    exit 1
  fi
fi

cat > /etc/systemd/system/ark-follow.service <<EOF
[Unit]
Description=Take the released build
After=network-online.target ark-panel.service

[Service]
Type=oneshot
User=ark
Environment=ARK_CONFIG=$A/private.json
Environment=OPENARK_ARK_DIR=$A
ExecStart=$A/bin/openark-panel follow
TimeoutStartSec=5400
Nice=5
EOF
cat > /etc/systemd/system/ark-follow.timer <<'EOF'
[Unit]
Description=Look for a release every minute

[Timer]
OnBootSec=2min
OnUnitInactiveSec=1min

[Install]
WantedBy=timers.target
EOF
systemctl daemon-reload
systemctl enable --now ark-follow.timer
echo "this box takes releases from now on${keep:+; what was here is in $keep}"
