# The cluster panel

A website for running an ARK: Survival Evolved cluster on a Linux box, so the owner
and friends can manage it from a phone: `crates/panel` (one Rust binary, the page built
in).

Live: https://ark.77-216-152-253.sslip.io (the owner's Cloud-box VPS, Ubuntu 24.04,
user `ark`, home `/srv/ark`). The name is the VPS address through sslip.io, which needs no domain;
pointing a real domain at the VPS and putting it in the Caddyfile replaces it.

## One cluster, every map

All twelve official maps belong to one cluster. Each map is its own server process
(`ark-map@<map>` systemd service), started from the page when someone wants to play
there and stopped when they're done. Every map runs with the same `-clusterid` and
`-ClusterDirOverride=/srv/ark/cluster`, so any obelisk, terminal, supply drop or Tek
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

People sign in with **Google Sign-In** (OAuth 2.0 + PKCE, configured via `/srv/ark/google-oauth.json`). Only Google accounts listed in `owner_emails` (Owner) or `friend_emails` (Friend) on **Cluster & access** can sign in; legacy shared-password login is disabled by default when Google Sign-In is active.

| | Owner | Friends |
| --- | --- | --- |
| Play & setup, Steam join links, 1-click client speedup pack | yes | yes |
| Start, stop, restart, save any map; back up; update | yes | yes |
| Players on every map, kick, message everyone | yes | yes |
| Admin console (one map or all running maps) | yes | yes, unless the owner turns it off |
| Live rate presets, custom templates, game settings, mods | yes | yes |
| Admin password, extra launch switches, raw ini | yes | no |
| Google access list, restore or delete a backup | yes | no |

Every action goes into the activity log with the person's name. Ten wrong passwords
from one address lock it out for ten minutes. Sessions last 30 days.

## The page

Sidebar on a computer, a tab bar at the bottom on a phone: **Play & setup**, **Maps**, **Rates & settings**, **Mods**, and under More **Players**, **Cluster & access**, **Backups**, **Activity & logs**.

- **Play & setup**: one-click Steam join links for online maps, current rules summary, a one-click Windows installer ZIP (`d3d11.dll` + `Install-ARK-Speedup.bat` + `Uninstall-ARK-Speedup.bat`) with plain-English explanation, and quick Gmail friend invites.
- **Maps**: each map's state (Online, Loading with a timer, Stopping, Stopped), players, memory, CPU, and one Start or Stop button. Click a map for Save world, Restart, its Steam join link, an admin console for that map (with history) and its log.
- **Rates & settings**: 14 researched community presets with clickable primary source links (Syntac-style Duo, High-Level Lv 180 & Lv 300, Phlinger Phoo, Weekend Warrior 5×, Story Ascension, Chill PvE 10×, Small Tribes, Fast PvP, Breeding Lab, Builder, Mega 25×, Hardcore, Official 1×), user-saved custom templates, a **Live in-game outcome** simulator with real ARK item/dino icons (mining hits & metal base cost, high-level dino caps/knockout darts/boss & crate scaling/Island spawn skew, taming times/narcotics, breeding & 100% imprint checker, day/night & weight), automated edge-case guardrails, and **instant live hot-reload** on running maps (`libarkfix.so` `UProperty` patcher + `-UseDynamicConfig`) with zero player kicks.
- **Mods**: curated essential QoL mods with Workshop IDs and load-order notes, plus Workshop search, reorder, and Remove.
- Confirmations only where someone else is affected: stopping or restarting a map
  people are on, bans, restores, deleting a backup, updating.

## What the buttons do

- **Start** (a map) writes `/srv/ark/maps/<map>/start.sh` and the map's ini files from the settings and starts its
  unit. It shows "starting" until its RCON answers, one to three minutes.
- **Stop** saves that map over RCON, asks it to exit, waits up to 60 s, then backs up.
  **Restart** is stop, back up, start.
- **Update the server** stops the running maps, backs up, runs SteamCMD
  `app_update 376030 validate` (one install serves every map), and starts them again.
- **Back up now** saves the running maps and packs every map's world, the cluster folder
  and the ini files into `/srv/ark/backups/saves-<UTC time>-<reason>.tar.gz`. **Restore**
  stops the running maps, backs up the current state, unpacks the backup and starts
  them again.
- Settings are shared by every map and take effect when a map next starts.

## On the box

`ssh game-server` from the owner's PC logs in as the ark user. Everything is in its home,
`/srv/ark`:

| Path | What |
| --- | --- |
| `server/` | The SteamCMD server install (about 23 GB, all twelve maps). |
| `server/ShooterGame/Saved/<map>/` | Each map's world, players, tribes, and its own `Config/LinuxServer` ini files (`-ConfigsUseAltDir`). |
| `cluster/` | What players carry between maps. |
| `panel.json` | Every setting, the cluster id, password hashes (mode 600). The one source of truth. |
| `maps/<map>/start.sh` | Generated from `panel.json` at each start; don't edit. |
| `backups/`, `audit.log` | Backups; who did what. |
| `bin/ark`, `src/`, `repo.git` | The command and website, the checkout it was built from, the repo `git push ark` lands in. |
| `steamcmd/` | SteamCMD, also linked where the server's mod installer looks for it. |

`ark-panel` (the website) and `ark-map@<map>` (one per map) are system services run as
ark; a polkit rule lets ark start, stop and restart those and nothing else. Caddy
(`/etc/caddy/Caddyfile`) serves HTTPS in front of `127.0.0.1:8080`.

ARK rewrites `GameUserSettings.ini` as a map starts and keeps only keys it already
knows, so the shared `[ServerSettings]` values and the mod list travel on the map's URL;
`Game.ini` holds the Game.ini settings and `[ModInstaller]`.

Firewall (ufw): 80 and 443 TCP for the website, 7777–7816 and 27015–27034 UDP for up to
20 maps. RCON stays closed to the internet; only the panel on the box uses it.

## The ark command

On the box, `ark` does what the website does, through the running website (a local
token in `/srv/ark/.token`), so both share one job list and activity log:

```
ark                              the cluster at a glance
ark start island | all           start a map (loose names work)
ark stop island | all            save and stop
ark restart island | running
ark players    ark say <message>    ark run island DestroyWildDinos
ark logs island                  follow a map's log
ark backup | backups | update
ark password owner|friend <new>
```

## Setting up or updating

Once per box, as a user with sudo, from a clone of this repo:

```
sudo bash crates/panel/deploy/install.sh ark.<ip with dashes>.sslip.io <ssh public key>
```

It makes the ark user and `/srv/ark`, the services, the polkit rule, Caddy, the
firewall ports, same-page merging and the deploy hook. Then from the PC:

```
git remote add ark ark:repo.git
git push ark
```

Every push builds and installs `ark` and restarts the website; maps keep running. The
first push writes `panel.json` with fresh passwords (`/srv/ark/first-passwords.txt`).
Install the server itself with the page's Update button or `ark update`.

## Measured on the VPS (Dec 2026)

- Empty TheIsland, default: 72% of one core, 5.7 GB RAM. With "Save CPU on maps nobody
  is on" (`-nitradotest2`): 5% of one core.
- The Island and Ragnarok started together from the page: both online 100 s later,
  4.5 GB and 5.6 GB, and both answer a Steam server query from the internet.
- Two TheIsland servers with same-page merging shared 2.5 GB after three minutes
  (measured 2026-12-05; the one-off script is in git history).
