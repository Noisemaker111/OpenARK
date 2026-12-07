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

[ -d "$A/steamcmd" ] || { mkdir -p "$A/steamcmd"; curl -sSL https://steamcdn-a.akamaihd.net/client/installer/steamcmd_linux.tar.gz | tar -xz -C "$A/steamcmd"; }
chown -R ark:ark "$A"
# Its own user services keep running without a login (systemd-run --user for long jobs).
loginctl enable-linger ark

echo "== deploy by git push"
[ -d "$A/repo.git" ] || sudo -u ark git init -q --bare "$A/repo.git"
install -o ark -g ark -m 755 "$HERE/post-receive" "$A/repo.git/hooks/post-receive"
[ -f "$HERE/pre-receive" ] && install -o ark -g ark -m 755 "$HERE/pre-receive" "$A/repo.git/hooks/pre-receive"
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
cat > /etc/caddy/Caddyfile <<EOF
$SITE {
	header {
		-Server
		Strict-Transport-Security "max-age=31536000; includeSubDomains"
		X-Content-Type-Options "nosniff"
		X-Frame-Options "DENY"
		Referrer-Policy "strict-origin-when-cross-origin"
		Permissions-Policy "camera=(), microphone=(), geolocation=()"
	}
	handle /api/events {
		reverse_proxy 127.0.0.1:8080 {
			flush_interval -1
		}
	}
	handle {
		encode zstd gzip
		reverse_proxy 127.0.0.1:8080
	}
}
EOF
systemctl reload caddy || systemctl restart caddy
ufw allow 80/tcp comment 'ark website (certificates)' >/dev/null
ufw allow 443/tcp comment 'ark website' >/dev/null
# Map number i uses game ports 7777+2i and 7778+2i and query port 27015+i: room for the
# 12 official maps and 8 custom ones.
ufw allow 7777:7816/udp comment 'ark cluster game' >/dev/null
ufw allow 27015:27034/udp comment 'ark cluster query' >/dev/null
printf '%s\n' \
  'w /sys/kernel/mm/ksm/run - - - - 1' \
  'w /sys/kernel/mm/ksm/pages_to_scan - - - - 1000' \
  'w /sys/kernel/mm/ksm/sleep_millisecs - - - - 50' \
  'w /sys/kernel/mm/ksm/use_zero_pages - - - - 1' \
  'w /sys/module/zswap/parameters/zpool - - - - zsmalloc' \
  'w /sys/module/zswap/parameters/compressor - - - - zstd' \
  'w /sys/module/zswap/parameters/max_pool_percent - - - - 35' \
  'w /sys/module/zswap/parameters/same_filled_pages_enabled - - - - Y' \
  'w /sys/module/zswap/parameters/enabled - - - - Y' \
  > /etc/tmpfiles.d/ark-ksm.conf
systemd-tmpfiles --create /etc/tmpfiles.d/ark-ksm.conf
printf 'vm.page-cluster = 0\nvm.swappiness = 100\n' > /etc/sysctl.d/99-ark.conf
sysctl -q --system
cat > /usr/local/sbin/ark-reclaim-cold <<'EOF'
#!/usr/bin/env bash
# Compresses cold load-time-only pages of loaded ARK maps into in-RAM zswap (zstd, ~3.1x)
# once per map boot after startup settles, leaving the hot simulation set uncompressed.
set -uo pipefail
now=$(awk '{print int($1)}' /proc/uptime)
for unit in $(systemctl list-units 'ark-map@*' --state=active --plain --no-legend | awk '{print $1}'); do
  started_us=$(systemctl show -p ActiveEnterTimestampMonotonic --value "$unit")
  age=$(( now - started_us / 1000000 ))
  [ "$age" -ge 240 ] || continue
  cg="/sys/fs/cgroup$(systemctl show -p ControlGroup --value "$unit")"
  [ -w "$cg/memory.reclaim" ] || continue
  swap=$(cat "$cg/memory.swap.current" 2>/dev/null || echo 0)
  anon=$(awk '$1 == "anon" { print $2 }' "$cg/memory.stat" 2>/dev/null || echo 0)
  # Only reclaim once per boot when a map has >2 GiB anon and <512 MiB already compressed.
  # Two gentle passes clear file page cache first and then compress cold load-time anon pages.
  if [ "$anon" -gt 2147483648 ] && [ "$swap" -lt 536870912 ]; then
    target=$(( anon * 60 / 100 ))
    timeout 45 sh -c "echo $target > '$cg/memory.reclaim'" 2>/dev/null || true
    anon2=$(awk '$1 == "anon" { print $2 }' "$cg/memory.stat" 2>/dev/null || echo 0)
    if [ "$anon2" -gt 2147483648 ]; then
      timeout 45 sh -c "echo $(( anon2 * 50 / 100 )) > '$cg/memory.reclaim'" 2>/dev/null || true
    fi
  fi
done
EOF
chmod 755 /usr/local/sbin/ark-reclaim-cold
cat > /etc/systemd/system/ark-reclaim.service <<'EOF'
[Unit]
Description=Compress cold load-time pages of loaded ARK maps into zswap

[Service]
Type=oneshot
ExecStart=/usr/local/sbin/ark-reclaim-cold
EOF
cat > /etc/systemd/system/ark-reclaim.timer <<'EOF'
[Unit]
Description=Periodically compress cold load-time pages of newly loaded ARK maps

[Timer]
OnBootSec=5min
OnUnitActiveSec=5min

[Install]
WantedBy=timers.target
EOF
systemctl daemon-reload
systemctl enable --now ark-reclaim.timer >/dev/null 2>&1

echo "== done: https://$SITE   (deploy with: git push ark)"
