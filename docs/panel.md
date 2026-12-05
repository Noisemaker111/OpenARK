# The server panel

A website for running the ARK dedicated server on a Linux box, so the owner and friends
can manage it from a phone: `crates/panel` (one Rust binary, the page built in).

Live: https://ark.77-216-152-253.sslip.io (the owner's Cloud-box VPS, Ubuntu 24.04,
user `capy`). The name is the VPS address through sslip.io, which needs no domain;
pointing a real domain at the VPS and putting it in the Caddyfile replaces it.

## Who can do what

Everyone signs in with their name and a password. There are two passwords:

| | Owner | Friends |
| --- | --- | --- |
| Start, stop, restart, save, back up, update | yes | yes |
| Players, kick, message everyone | yes | yes |
| Admin console | yes | yes, unless the owner turns it off |
| Game settings (name, map, join password, rates, PvE, idle mode) | yes | yes |
| Admin password, ports, extra launch switches | yes | no |
| Restore or delete a backup, change passwords | yes | no |

Every action goes into the activity log with the person's name. Ten wrong passwords
from one address lock it out for ten minutes. Sessions last 30 days.

## What the buttons do

- **Start** writes `~/ark/start-server.sh` from the settings and starts the
  `ark-server` systemd user unit. The server is "starting" until its RCON answers.
- **Stop** saves the world over RCON, asks the server to exit, waits up to 60 s, then
  backs up. **Restart** is stop, back up, start. **Update** is stop, back up, SteamCMD
  `app_update 376030 validate`, and start again if it was running.
- **Back up** saves the world and packs `ShooterGame/Saved/SavedArks` and the server's
  ini files into `~/ark/backups/saves-<UTC time>-<reason>.tar.gz`. **Restore** stops the
  server, backs up the current world, unpacks the backup and starts.
- Settings only change the start script; they take effect on the next restart.

## Which server build runs

`platform` in `panel.json` picks the build: `linux` (the native Linux server in
`~/ark/server`) or `windows` (the Windows server under Wine in `~/ark/server-win`).
The Windows build is the one this project can see into (it ships a PDB, so the
profiler, fake players and our DLL work), so the live server runs the build the bench
measures. Update downloads the matching build. CPU and RAM on the page come from the
server unit's cgroup, so under Wine they include Wine's own processes.

## On the box

| Path | What |
| --- | --- |
| `~/ark/server` | The SteamCMD server install (about 23 GB). |
| `~/ark/panel.json` | Panel settings, game settings, password hashes (mode 600). |
| `~/ark/start-server.sh` | Generated from `panel.json`; don't edit. |
| `~/ark/backups` | World backups. |
| `~/ark/audit.log` | Who did what. |
| `~/.config/systemd/user/ark-server.service`, `ark-panel.service` | The two services (user units, lingering on). |
| `/etc/caddy/Caddyfile` | HTTPS in front of the panel (`127.0.0.1:8080`). |

Firewall (ufw): 80 and 443 TCP for the website, 7777–7778 and 27015 UDP for the game.
RCON (27020) stays closed to the internet; only the panel on the box uses it.

## Setting up or updating

From a clone of this repo on the box:

```
crates/panel/deploy/setup.sh ark.<ip with dashes>.sslip.io
```

It builds the panel, writes `panel.json` with fresh passwords the first time
(`~/ark/first-passwords.txt`), writes both units, installs Caddy and opens the ports.
Running it again rebuilds the panel and keeps settings, passwords, the install and
backups. Install the server itself with the panel's Update button.

Passwords from the command line: `~/ark/ark-panel password ~/ark/panel.json owner|friend <new>`.

## Measured on the VPS (Dec 2026)

- Empty server on TheIsland, default: 72% of one core, 5.7 GB RAM.
- Same with "Save CPU while nobody is on" (`-nitradotest2`): 5% of one core. That is
  about 14x less CPU while nobody plays. To check with players: the tick rate goes back
  up the moment someone joins.
- Start to online: 61 s on first start, 115 s after a restart.
