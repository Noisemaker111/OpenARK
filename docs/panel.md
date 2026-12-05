# The cluster panel

A website for running an ARK: Survival Evolved cluster on a Linux box, so the owner
and friends can manage it from a phone: `crates/panel` (one Rust binary, the page built
in).

Live: https://ark.77-216-152-253.sslip.io (the owner's Cloud-box VPS, Ubuntu 24.04,
user `capy`). The name is the VPS address through sslip.io, which needs no domain;
pointing a real domain at the VPS and putting it in the Caddyfile replaces it.

## One cluster, every map

All twelve official maps belong to one cluster. Each map is its own server process
(`ark-map@<map>` systemd user unit), started from the page when someone wants to play
there and stopped when they're done. Every map runs with the same `-clusterid` and
`-ClusterDirOverride=~/ark/cluster`, so any obelisk, terminal, supply drop or Tek
transmitter lists the running maps, and survivors, creatures and items travel between
them (`-NoTransferFromFiltering` keeps single-player data out). A map has to be running
to travel to it.

- Each map keeps its own world, players and tribes in `Saved/<map>`
  (`-AltSaveDirectoryName`); what someone is carrying between maps sits in the cluster
  folder.
- "Any creature can travel to any map" (`CrossARKAllowForeignDinoDownloads`, on by
  default) lifts Aberration's creature filter. Titans still can't enter Genesis, by the
  game's own rules.
- Ports: map number i in `config::MAPS` gets game ports 7777+2i and 7778+2i, query port
  27015+i, RCON 32330+i (local only). The order of `MAPS` never changes; new maps go at
  the end.
- Maps that run at the same time share memory: the units have `MemoryKSM=yes`, and
  kernel same-page merging is on (`/etc/tmpfiles.d/ark-ksm.conf`).

## Who can do what

Everyone signs in with their name and a password. There are two passwords:

| | Owner | Friends |
| --- | --- | --- |
| Start, stop, restart, save any map; back up; update | yes | yes |
| Players on every map, kick, message everyone | yes | yes |
| Admin console (one map or all running maps) | yes | yes, unless the owner turns it off |
| Shared game settings (name, join password, rates, PvE, transfers, idle mode) | yes | yes |
| Admin password, extra launch switches | yes | no |
| Restore or delete a backup, change passwords | yes | no |

Every action goes into the activity log with the person's name. Ten wrong passwords
from one address lock it out for ten minutes. Sessions last 30 days.

## What the buttons do

- **Start** (a map) writes `~/ark/maps/<map>/start.sh` from the settings and starts its
  unit. It shows "starting" until its RCON answers, one to three minutes.
- **Stop** saves that map over RCON, asks it to exit, waits up to 60 s, then backs up.
  **Restart** is stop, back up, start.
- **Update the server** stops the running maps, backs up, runs SteamCMD
  `app_update 376030 validate` (one install serves every map), and starts them again.
- **Back up now** saves the running maps and packs every map's world, the cluster folder
  and the ini files into `~/ark/backups/saves-<UTC time>-<reason>.tar.gz`. **Restore**
  stops the running maps, backs up the current state, unpacks the backup and starts
  them again.
- Settings are shared by every map and take effect when a map next starts.

## On the box

| Path | What |
| --- | --- |
| `~/ark/server` | The SteamCMD server install (about 23 GB, all twelve maps). |
| `~/ark/server/ShooterGame/Saved/<map>` | Each map's world, players, tribes. |
| `~/ark/cluster` | What players carry between maps. |
| `~/ark/panel.json` | Panel settings, cluster id, game settings, password hashes (mode 600). |
| `~/ark/maps/<map>/start.sh` | Generated from `panel.json`; don't edit. |
| `~/ark/backups` | Backups. |
| `~/ark/audit.log` | Who did what. |
| `~/.config/systemd/user/ark-map@.service`, `ark-panel.service` | The services (user units, lingering on). |
| `/etc/caddy/Caddyfile` | HTTPS in front of the panel (`127.0.0.1:8080`). |

Firewall (ufw): 80 and 443 TCP for the website, 7777–7800 and 27015–27026 UDP for the
maps. RCON stays closed to the internet; only the panel on the box uses it.

## Setting up or updating

From a clone of this repo on the box:

```
crates/panel/deploy/setup.sh ark.<ip with dashes>.sslip.io
```

It builds the panel, writes `panel.json` with fresh passwords the first time
(`~/ark/first-passwords.txt`), writes the units, installs Caddy, opens the ports and
turns on same-page merging. Running it again rebuilds the panel and keeps settings,
passwords, the install, worlds and backups; it never restarts a map. Install the server
itself with the page's Update button.

Passwords from the command line: `~/ark/ark-panel password ~/ark/panel.json owner|friend <new>`.

## Measured on the VPS (Dec 2026)

- Empty TheIsland, default: 72% of one core, 5.7 GB RAM. With "Save CPU on maps nobody
  is on" (`-nitradotest2`): 5% of one core.
- The Island and Ragnarok started together from the page: both online 100 s later,
  4.5 GB and 5.6 GB, and both answer a Steam server query from the internet.
- Two TheIsland servers with same-page merging shared 2.5 GB after three minutes
  (`tools/bench/ksm-test.sh`).
