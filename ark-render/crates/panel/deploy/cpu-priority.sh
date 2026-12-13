#!/usr/bin/env bash
# Live ARK maps win the CPU on a shared box. Everything started from a login (cargo builds from
# `vps live`/`dev --server`, testmaps and staging copies, other projects' agents and jobs, systemd
# --user units) runs in user.slice and takes what the maps leave.
#
# Weights only, by design: an idle core still goes to a build at full speed, nothing is capped,
# niced or queued, and `systemctl set-property` changes running units in place (no restart).
# cgroup v2 splits CPU between siblings by weight only when they compete, so a map that needs
# a core gets it from user.slice within one scheduler slice.
#
#   sudo bash cpu-priority.sh     (install.sh runs it; so does `bun tools/vps.ts cpu-priority apply`)
#
# `bun tools/vps.ts cpu-priority status` and `vps info` read these two numbers from this file.
set -euo pipefail

# system-ark\x2dmap.slice holds every ark-map@<map>.service, including a handover standby, which
# the supervisor starts inside the same unit. 10000 is the cgroup v2 maximum; siblings in
# system.slice (asa, docker, the panel) stay at the default 100.
MAP_SLICE_WEIGHT=10000
# user.slice against system.slice (default 100): only when both want every core does user.slice
# drop to 10/110 of the box; whatever system.slice leaves idle stays with user.slice.
SESSION_WEIGHT=10

systemctl set-property 'system-ark\x2dmap.slice' CPUWeight=$MAP_SLICE_WEIGHT
systemctl set-property user.slice CPUWeight=$SESSION_WEIGHT
echo "cpu priority: system-ark\\x2dmap.slice CPUWeight=$MAP_SLICE_WEIGHT, user.slice CPUWeight=$SESSION_WEIGHT"
