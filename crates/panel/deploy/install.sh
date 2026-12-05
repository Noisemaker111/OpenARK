#!/usr/bin/env bash
# Sets up the box for the ARK cluster, once, as a user with sudo. Safe to run again.
#
#   sudo bash install.sh <website name> <ssh public key file>
#   e.g. sudo bash install.sh ark.77-216-152-253.sslip.io /tmp/ark.pub
#
# Result:
#   ssh game-server                      logs in as the ark user, home /srv/ark
#   git push ark                 deploys (the repo's post-receive hook builds and restarts)
#   ark                          the cluster at a glance; ark help for the rest
#   systemctl status ark-panel   the website;  ark-map@<map> is one map's server
#
# /srv/ark holds everything: server/ (SteamCMD install), cluster/, backups/, maps/,
# panel.json, audit.log, steamcmd/, src/ (checkout), repo.git, bin/ark.
set -euo pipefail
SITE="${1:?website name, e.g. ark.77-216-152-253.sslip.io}"
PUBKEY="${2:?ssh public key file for logging in as ark}"
A=/srv/ark
HERE="$(cd "$(dirname "$0")" && pwd)"

echo "== user and folders"
id ark >/dev/null 2>&1 || useradd --system --home-dir "$A" --create-home --shell /bin/bash ark
install -d -o ark -g ark -m 755 "$A" "$A/bin" "$A/.ssh"
install -o ark -g ark -m 600 "$PUBKEY" "$A/.ssh/authorized_keys"

# Move an earlier setup under the capy user (~/ark, user services) here.
OLD=/home/you/ark
if [ -d "$OLD" ] && [ ! -e "$A/panel.json" ]; then
  echo "== moving $OLD to $A"
  sudo -u capy XDG_RUNTIME_DIR=/run/user/$(id -u capy) systemctl --user stop ark-panel 'ark-map@*' 2>/dev/null || true
  sudo -u capy XDG_RUNTIME_DIR=/run/user/$(id -u capy) systemctl --user disable ark-panel 2>/dev/null || true
  rm -f /home/you/.config/systemd/user/ark-panel.service /home/you/.config/systemd/user/ark-map@.service
  shopt -s dotglob
  mv "$OLD"/* "$A"/
  rmdir "$OLD"
  [ -d /home/you/arkwin ] && mv /home/you/arkwin "$A/windows-server"
  rm -f "$A/ark-panel"
fi
[ -d "$A/steamcmd" ] || { mkdir -p "$A/steamcmd"; curl -sSL https://steamcdn-a.akamaihd.net/client/installer/steamcmd_linux.tar.gz | tar -xz -C "$A/steamcmd"; }
if [ -f "$A/panel.json" ]; then
  python3 - "$A" <<'EOF'
import json, sys
a = sys.argv[1]
p = f"{a}/panel.json"
c = json.load(open(p))
c["ark_dir"] = a
c["steamcmd"] = f"{a}/steamcmd/steamcmd.sh"
json.dump(c, open(p, "w"), indent=2)
EOF
fi
# The server's mod installer runs SteamCMD from inside the install; point it at ours.
if [ -d "$A/server" ]; then
  ln -sfn "$A/steamcmd" "$A/server/Engine/Binaries/ThirdParty/SteamCMD/Linux"
fi
chown -R ark:ark "$A"

echo "== deploy by git push"
[ -d "$A/repo.git" ] || sudo -u ark git init -q --bare "$A/repo.git"
install -o ark -g ark -m 755 "$HERE/post-receive" "$A/repo.git/hooks/post-receive"
sudo -u ark bash -c 'command -v ~/.cargo/bin/cargo >/dev/null || curl -sSf https://sh.rustup.rs | sh -s -- -y -q --profile minimal >/dev/null'
ln -sfn "$A/bin/ark" /usr/local/bin/ark

echo "== services"
cat > /etc/systemd/system/ark-map@.service <<EOF
[Unit]
Description=ARK cluster map %i
After=network-online.target

[Service]
User=ark
ExecStart=$A/maps/%i/start.sh
Restart=on-failure
RestartSec=15
LimitNOFILE=100000
TimeoutStopSec=300
KillSignal=SIGINT
# Lets the kernel merge memory pages that are the same in several maps' servers.
MemoryKSM=yes
EOF
cat > /etc/systemd/system/ark-panel.service <<EOF
[Unit]
Description=ARK cluster website
After=network-online.target

[Service]
User=ark
Environment=ARK_CONFIG=$A/panel.json
ExecStart=$A/bin/ark serve
Restart=always
RestartSec=3

[Install]
WantedBy=multi-user.target
EOF
# The ark user may start, stop and restart its own services, and nothing else.
cat > /etc/polkit-1/rules.d/50-ark.rules <<'EOF'
polkit.addRule(function (action, subject) {
  if (action.id == "org.freedesktop.systemd1.manage-units" && subject.user == "ark") {
    var unit = action.lookup("unit") || "";
    if (unit.indexOf("ark-map@") == 0 || unit == "ark-panel.service") return polkit.Result.YES;
  }
});
EOF
systemctl daemon-reload
systemctl enable ark-panel >/dev/null 2>&1
[ -x "$A/bin/ark" ] && systemctl restart ark-panel

echo "== https, firewall, shared memory"
command -v caddy >/dev/null || { apt-get update -qq && apt-get install -y -qq caddy; }
printf '%s {\n\tencode gzip\n\treverse_proxy 127.0.0.1:8080\n}\n' "$SITE" > /etc/caddy/Caddyfile
systemctl reload caddy || systemctl restart caddy
ufw allow 80/tcp comment 'ark website (certificates)' >/dev/null
ufw allow 443/tcp comment 'ark website' >/dev/null
# Map number i uses game ports 7777+2i and 7778+2i and query port 27015+i: room for the
# 12 official maps and 8 custom ones.
ufw allow 7777:7816/udp comment 'ark cluster game' >/dev/null
ufw allow 27015:27034/udp comment 'ark cluster query' >/dev/null
printf 'w /sys/kernel/mm/ksm/run - - - - 1\nw /sys/kernel/mm/ksm/pages_to_scan - - - - 500\n' > /etc/tmpfiles.d/ark-ksm.conf
systemd-tmpfiles --create /etc/tmpfiles.d/ark-ksm.conf

echo "== done: https://$SITE   (deploy with: git push ark)"
