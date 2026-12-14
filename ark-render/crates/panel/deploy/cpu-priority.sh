#!/usr/bin/env bash
# Box policy for the ARK cluster, applied live as root (no unit is started, stopped or
# restarted here; every step is in place): live maps win CPU and memory over builds, and
# every cluster map comes back by itself after a reboot.
#
#   sudo bash cpu-priority.sh     (install.sh runs it; so does `bun tools/vps.ts cpu-priority apply`)
#
# `bun tools/vps.ts cpu-priority status` and `vps info` read these numbers from this file.
set -euo pipefail

ARK_DIR_BOX=/srv/ark
MAP_TEMPLATE=/etc/systemd/system/ark-map@.service

# --- CPU: weights only, by design. An idle core still goes to a build at full speed, nothing is
# capped, niced or queued, and `systemctl set-property` changes running units in place.
# cgroup v2 splits CPU between siblings by weight only when they compete, so a map that needs
# a core gets it from user.slice within one scheduler slice.
#
# system-ark\x2dmap.slice holds every ark-map@<map>.service, including a handover standby, which
# the supervisor starts inside the same unit. 10000 is the cgroup v2 maximum; siblings in
# system.slice (asa, docker, the panel) stay at the default 100.
MAP_SLICE_WEIGHT=10000
# user.slice against system.slice (default 100): only when both want every core does user.slice
# drop to 10/110 of the box; whatever system.slice leaves idle stays with user.slice.
SESSION_WEIGHT=10

# --- Memory: MemoryLow on the map slice is a floor, not a cap. Under pressure the kernel
# reclaims from builds (user.slice) before it touches map memory below this floor, so a cargo
# build cannot push live maps into swap. Sized Dec 2026 from the measured slice footprint at
# boot (memory.current summed ~16.5 GiB across the 6 maps, cold pages already in zswap):
# 24576 MiB is that hot set with ~1.5x headroom for player load, and still leaves a 64 GiB box
# mostly free for builds whenever the maps are not using it.
MAP_MEMORY_LOW_MB=24576

# --- Boot survival, part 1: the ark-map@ template must carry [Install] or its instances report
# "static" and can never be enabled, so no map would start at boot. Append it to an existing
# template that lacks it (install.sh writes the full unit on a fresh box) and reload. A reload
# changes no running unit.
if [ -f "$MAP_TEMPLATE" ] && ! grep -q '^WantedBy=multi-user.target' "$MAP_TEMPLATE"; then
  printf '\n[Install]\nWantedBy=multi-user.target\n' >> "$MAP_TEMPLATE"
  echo "boot survival: added [Install] WantedBy=multi-user.target to $MAP_TEMPLATE"
  systemctl daemon-reload
fi

# --- Boot survival, part 2: the ark user manages only its own units, with no password prompt.
# Start/stop/restart go through polkit (systemd names the unit and verb there, so the rule can
# be narrow). Enable/disable go through systemd's manage-unit-files action, which carries NO
# unit detail polkit could narrow by (measured: lookup("unit") and lookup("verb") are empty),
# so those two verbs use a sudoers rule scoped to exactly ark's units instead: the panel runs
# `sudo -n systemctl enable|disable <own unit>` and nothing else. Testmaps are the ark user's
# own --user units and never needed either rule. polkitd reloads rules.d on change.
mkdir -p /etc/polkit-1/rules.d
cat > /etc/polkit-1/rules.d/50-ark.rules <<'EOF'
polkit.addRule(function (action, subject) {
  if (action.id != "org.freedesktop.systemd1.manage-units") return;
  if (subject.user != "ark") return;
  var verb = action.lookup("verb") || "";
  if (["start", "stop", "restart"].indexOf(verb) < 0) return;
  var unit = action.lookup("unit") || "";
  if (unit.indexOf("ark-map@") == 0 && unit.slice(-8) == ".service") return polkit.Result.YES;
  if (unit == "ark-panel.service") return polkit.Result.YES;
});
EOF
chgrp polkitd /etc/polkit-1/rules.d/50-ark.rules 2>/dev/null || true
chmod 644 /etc/polkit-1/rules.d/50-ark.rules
# Sudoers half: enable/disable of ark's own units only (see above). Validated before install;
# a box whose sudoers rejects it keeps the polkit half and the panel logs the enable failure.
SUDOERS_TMP="$(mktemp)"
cat > "$SUDOERS_TMP" <<'EOF'
# ark may enable/disable only its own units at boot (see cpu-priority.sh).
ark ALL=(root) NOPASSWD: /usr/bin/systemctl enable ark-map@*.service, /usr/bin/systemctl enable ark-map@*, /usr/bin/systemctl disable ark-map@*.service, /usr/bin/systemctl disable ark-map@*, /usr/bin/systemctl enable ark-panel.service, /usr/bin/systemctl disable ark-panel.service
EOF
if visudo -cf "$SUDOERS_TMP" >/dev/null 2>&1; then
  install -m 440 -o root -g root "$SUDOERS_TMP" /etc/sudoers.d/50-ark-systemctl
  echo "boot survival: sudoers enable/disable rule installed for ark (own units only)"
else
  echo "boot survival: sudoers rule rejected by visudo; NOT installed (polkit start/stop/restart still applies)"
fi
rm -f "$SUDOERS_TMP"

# CPU weights and the slice memory floor (live, in place).
systemctl set-property 'system-ark\x2dmap.slice' CPUWeight=$MAP_SLICE_WEIGHT
systemctl set-property user.slice CPUWeight=$SESSION_WEIGHT
systemctl set-property 'system-ark\x2dmap.slice' MemoryLow=${MAP_MEMORY_LOW_MB}M
echo "cpu priority: system-ark\\x2dmap.slice CPUWeight=$MAP_SLICE_WEIGHT, user.slice CPUWeight=$SESSION_WEIGHT"
echo "memory floor: system-ark\\x2dmap.slice MemoryLow=${MAP_MEMORY_LOW_MB}M"

# --- Boot survival, part 3: enable exactly the panel's cluster maps (panel.json `maps` plus
# custom maps) so they start at boot; disable any enabled ark-map@ instance the panel no longer
# lists. Enable/disable only: nothing is started or stopped here, so a map the owner stopped on
# purpose stays stopped until the next boot, then comes back.
if [ -f "$ARK_DIR_BOX/panel.json" ] && command -v python3 >/dev/null 2>&1; then
  declare -A want=()
  while IFS= read -r m; do
    case "$m" in
      ''|*[!A-Za-z0-9_]*) continue ;;
    esac
    want["$m"]=1
    systemctl enable "ark-map@$m.service" >/dev/null 2>&1 || echo "boot survival: could not enable ark-map@$m.service"
  done < <(python3 -c 'import json,sys; c=json.load(open(sys.argv[1])); [print(m) for m in c.get("maps") or []]; [print(m["map"]) for m in c.get("custom_maps") or []]' "$ARK_DIR_BOX/panel.json")
  for u in $(systemctl list-unit-files 'ark-map@*' --state=enabled --plain --no-legend 2>/dev/null | awk '{print $1}'); do
    name="${u#ark-map@}"; name="${name%.service}"
    if [ -z "${want[$name]:-}" ]; then
      systemctl disable "$u" >/dev/null 2>&1 || echo "boot survival: could not disable $u"
      echo "boot survival: disabled $u (not in the panel's cluster maps)"
    fi
  done
  echo "boot survival: enabled cluster maps: ${!want[*]}"
else
  echo "boot survival: no panel.json (or no python3); enable sync skipped (panel start/boot sync covers it)"
fi
