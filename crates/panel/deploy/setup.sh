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
# One unit per map of the cluster (ark-map@TheIsland, ark-map@Ragnarok, ...). MemoryKSM
# lets the kernel merge memory pages that are the same in several maps' servers.
rm -f "$HOME/.config/systemd/user/ark-server.service"
cat > "$HOME/.config/systemd/user/ark-map@.service" <<EOF
[Unit]
Description=ARK: Survival Evolved cluster map %i

[Service]
ExecStart=$ARK/maps/%i/start.sh
Restart=on-failure
RestartSec=15
LimitNOFILE=100000
TimeoutStopSec=300
KillSignal=SIGINT
MemoryKSM=yes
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
# Map number i of the cluster uses game ports 7777+2i and 7778+2i, query port 27015+i:
# room for the 12 official maps and 8 custom ones.
sudo ufw allow 7777:7816/udp comment 'ark cluster game' >/dev/null
sudo ufw allow 27015:27034/udp comment 'ark cluster query' >/dev/null

echo "== kernel same-page merging (shared memory between maps)"
echo 'w /sys/kernel/mm/ksm/run - - - - 1' | sudo tee /etc/tmpfiles.d/ark-ksm.conf >/dev/null
echo 'w /sys/kernel/mm/ksm/pages_to_scan - - - - 500' | sudo tee -a /etc/tmpfiles.d/ark-ksm.conf >/dev/null
sudo systemd-tmpfiles --create /etc/tmpfiles.d/ark-ksm.conf

echo "== done: https://$HOST"
