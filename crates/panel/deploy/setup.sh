#!/usr/bin/env bash
# Sets up (or updates) the ARK server and its web panel on an Ubuntu box, as the
# current user. Safe to run again: it rebuilds the panel and rewrites the units, and
# keeps panel.json (settings and passwords), the server install and the backups.
#
#   crates/panel/deploy/setup.sh <public host name>      e.g. ark.77-216-152-253.sslip.io
#
# Needs: sudo (Caddy, firewall, lingering), Rust (rustup), SteamCMD in ~/steamcmd.
set -euo pipefail
HOST="${1:?public host name for the website, e.g. ark.<ip-with-dashes>.sslip.io}"
REPO="$(cd "$(dirname "$0")/../../.." && pwd)"
ARK="$HOME/ark"
# IPv4: the ARK client's server browser and steam://connect links want it.
IP="$(curl -4 -s -m 10 https://ifconfig.me)"
mkdir -p "$ARK" "$HOME/.config/systemd/user"

echo "== panel"
cargo build --release -p ark-panel --manifest-path "$REPO/Cargo.toml"
install -m 755 "$REPO/target/release/ark-panel" "$ARK/ark-panel.new"
mv "$ARK/ark-panel.new" "$ARK/ark-panel"
if [ ! -f "$ARK/panel.json" ]; then
  umask 077
  "$ARK/ark-panel" init "$ARK/panel.json" "$ARK" "$IP" > "$ARK/first-passwords.txt"
  echo "first passwords written to $ARK/first-passwords.txt"
fi
chmod 600 "$ARK/panel.json"

echo "== services"
cat > "$HOME/.config/systemd/user/ark-server.service" <<EOF
[Unit]
Description=ARK: Survival Evolved dedicated server

[Service]
ExecStart=$ARK/start-server.sh
Restart=on-failure
RestartSec=15
LimitNOFILE=100000
TimeoutStopSec=300
KillSignal=SIGINT
EOF
cat > "$HOME/.config/systemd/user/ark-panel.service" <<EOF
[Unit]
Description=ARK server web panel

[Service]
ExecStart=$ARK/ark-panel serve $ARK/panel.json
Restart=always
RestartSec=3

[Install]
WantedBy=default.target
EOF
sudo loginctl enable-linger "$USER"
systemctl --user daemon-reload
systemctl --user enable ark-panel.service
systemctl --user restart ark-panel.service

echo "== https and firewall"
if ! command -v caddy >/dev/null; then sudo apt-get update -qq && sudo apt-get install -y -qq caddy; fi
sudo tee /etc/caddy/Caddyfile >/dev/null <<EOF
$HOST {
	encode gzip
	reverse_proxy 127.0.0.1:8080
}
EOF
sudo systemctl reload caddy || sudo systemctl restart caddy
sudo ufw allow 80/tcp comment 'caddy (certificates)' >/dev/null
sudo ufw allow 443/tcp comment 'ark panel' >/dev/null
sudo ufw allow 7777:7778/udp comment 'ark game' >/dev/null
sudo ufw allow 27015/udp comment 'ark query' >/dev/null

echo "== done: https://$HOST"
