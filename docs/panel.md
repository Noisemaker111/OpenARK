# Game Servers Hub & ARK Cluster Panel

A unified website for running all of the owner's game servers on a Linux box, so the owner
and friends can manage ARK and any other game from one phone-friendly interface: `crates/panel`
(one Rust binary, the React SPA built in), backed by open-source **Pelican Panel + Wings**
(running headless on localhost) for Docker-managed game servers.

Live: https://gameservers.noisemakerjon.com (the owner's Cloud-box VPS, Ubuntu 24.04,
user `ark`, home `/srv/ark`, Pelican engine in `/srv/pelican/`). Legacy bookmarks
(`ark.gameservers.noisemakerjon.com`, `ark.77-216-152-253.sslip.io`) redirect straight to
`https://gameservers.noisemakerjon.com/ark`.

## Unified multi-game hub (`/`)

The home screen lists every game server in one place:
- **ARK: Survival Evolved Cluster** (`/ark`): native `systemd` + `libarkfix.so` + `liblivemods.so` (5× faster server tick + ~40% less game-thread work via adaptive tick, 1 MB/s / 1000 Hz combat sync with animated server hitboxes, live rate & mod hot-reload, 118-creature Obelisk rates/breeding simulator, one-time JonsPatch `d3d11.dll` loader with automatic ~1–5 s signed `ark_payload.dll` hot-reloads, How to join guide). Join address: `play.ark.noisemakerjon.com:27015` (DNS-only).
- **Any other game server** (`/server/<id>`): Minecraft (Paper, Vanilla, Fabric, Modrinth), Palworld, Valheim, Terraria, tModLoader, Factorio, Satisfactory, Enshrouded, Project Zomboid, V Rising, Core Keeper, plus 1-click import from the **400+ official Pelican Eggs** catalog. Join addresses resolve automatically via wildcard DNS-only `*.play.noisemakerjon.com` (`mc.play.noisemakerjon.com`, `palworld.play.noisemakerjon.com:8211`, `valheim.play.noisemakerjon.com:2456`, etc.). Powered under the hood by **Pelican Panel** (`127.0.0.1:8090`, internal API via `/srv/ark/pelican-api.json`) and **Pelican Wings** (`127.0.0.1:8444`, proxied over TLS on `:8443` by Caddy for direct browser WebSocket console streaming, plus SFTP on `:2022`).
- **Access & Whitelist** (`/access`): one place to whitelist Google/Gmail accounts for website sign-in, manage ARK's Steam player whitelist (`-exclusivejoin` + `PlayersExclusiveJoinList.txt` + live RCON `AllowPlayerToJoinNoCheck` with automatic Steam profile/vanity lookup), and jump straight into any other game server's per-game Whitelist tab (Minecraft `whitelist on/add/remove`, Valheim `permittedlist.txt`, Factorio `server-whitelist.json`).
- Credits **Pelican Panel (AGPL-3.0)**, **Pelican Wings & Pterodactyl (MIT)**, **Pelican Eggs**, **Beacon**, and **Project Obelisk / Purlovia** directly on the hub page.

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
- Box-wide memory settings live in `deploy/install.sh` (`/etc/tmpfiles.d/ark-ksm.conf`:
  zswap on, same-page merging off; `/etc/sysctl.d/99-ark.conf`), applied with sudo.

## Who can do what

People sign in with **Google Sign-In** (OAuth 2.0 + PKCE, configured via `/srv/ark/google-oauth.json`). Only Google accounts listed in `owner_emails` (Owner) or `friend_emails` (Friend) on **Access & Whitelist** (`/access`) can sign in, and removals or role changes apply immediately to active sessions; legacy shared-password login is disabled by default when Google Sign-In is active.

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

React + TypeScript + Tailwind v4 SPA (`crates/panel/web`, built via `bun run build` into `crates/panel/static/dist/` and embedded into the single `ark` binary). Live updates stream over Server-Sent Events (`/api/events`, Caddy `flush_interval -1`) with parallelized map status checks and hardened HTTPS headers. Left rail on desktop, 5-icon bar on mobile, plus `Ctrl+K` / `Cmd+K` search across maps, presets, admin commands and every ASE setting.

Every screen uses the shared controls in `web/src/components/ui.tsx` (button, input, select, switch, slider, segmented control, tabs, card) and the colour tokens in `web/src/index.css`. Every status change (saving, saved, restart needed, a job finishing, an error) is a toast from `web/src/lib/notify.ts`; rows carry no status dots or badges. `bun run check` (typecheck plus `scripts/check-ui.ts`) fails on hard-coded colours, native range inputs, checkboxes or pulsing dots in a screen.

- **Cluster**: join strip (Steam join on the Query Port, copy Steam Favorites Query Port address and password, JonsPatch one-time loader card showing `JonsPatch.zip` / `d3d11.dll`, current signed `ark_payload.dll` version, and live per-player payload versions updated immediately via `arkmods hello v<N>`, plus Gmail invite) and the map list with real Steam map art, state as text (Online / Starting / Stopped), CPU/RAM/players, admin console, `-FORCELOGFLUSH` server log, and a link to the map's own settings.
- **Analytics**: who is on and when (hour-by-day calendar), what each player does (kills, deaths, tames, engrams, crafting, building, gathering, damage by weapon, creatures ridden, time per map), what nobody does (maps, creatures, engrams, stats never touched), where time is spent on each map, and fps over each play session with what limited every slow stretch (`/api/analytics`, `src/analytics.rs`, `web/src/views/AnalyticsView.tsx`; sources and costs in [analytics.md](analytics.md)).
- **Wild Dinos**: live per-map wild dino census read inside the running server by `crates/livemods/src/census/mod.rs` (`/api/map/{map}/dinos`, `crates/panel/src/dinos.rs`, `web/src/views/DinosView.tsx`) — total and per-species counts, average/min/max wild levels and 120+ count, % aggressive (attacks a player who leaves it alone: the AI's FindTarget can pick an untouched player, its `HasEnemyTree` has the attack task rather than fleeing, and a damaging wild attack can reach; and it wants a nearby player, as measured per class on a test map (Blueprint overrides included) in `crates/livemods/src/dino_player_desire.tsv`; unmeasured species are flagged `aggression_verified:false`, regenerated by `bun tools/livemod/dino-behaviour.ts`, which also writes the full watched table to `target/dino-behaviour.tsv`), and per-`ANPCZoneManager` fill vs desired count, below-normal zones, and recent spawns/deaths.
- **How to join**: dedicated friend guide showing how to connect (Steam Join link, copyable Query Port address for Steam Favorites, join password, and in-game `open <ip>:<game_port>` fallback), the one-time JonsPatch loader download (`JonsPatch.zip` at `/api/client/jonspatch.zip` or `d3d11.dll` at `/api/client/dll` — installed once, with signed `ark_payload.dll` updates hot-loading automatically on launch and in-game in ~1–5 s with zero disconnect, 0.6 s our-server listing, on-demand browser scroll, and automatic pre-join mod install), the exact `Win64` folder path and install/No-BattlEye/uninstall steps, and how to change rates and manage maps on the website.
- **Rates & Rules**: six pages (**Rates**, **Breeding**, **Stats**, **Dinos**, **Building**, **World**) plus **All settings**, as a left rail on desktop and one tab strip on a phone; the open page is kept in the URL (`#rates/<page>`). Every setting the panel serves sits in a named group on a page (`PAGES` in `web/src/lib/arkData.ts`; rarely-touched groups are folded). On top: scope (every map or one map), a × / % switch for how multipliers read, and **Presets & templates**; search and a filter (All, Changed, Needs restart, Unsaved) stay stuck to the top and search takes plain English ("build anywhere", "tamed weight", "oxy"), friendly names and ini names (`SEARCH_ALIASES`, `FRIENDLY_NAMES`). What a number means in game (per node, tame time, raise time, day length, spoil time, wild level cap, for any of 118 creatures) sits under the row that sets it. **Stats** has one grid, a row per stat and a column for player, tamed dino and wild dino (`web/src/components/StatMatrix.tsx`); **Building** has one **Build anywhere** switch for the six placement rules (`BUILD_ANYWHERE_KEYS`); **Dinos** has the wild level cap and **Wipe wild dinos**. The drawer (`web/src/components/PresetDrawer.tsx`) lists the 14 researched presets and saved templates with their in-game results and applies everything or only one page, so taming can come from one preset and breeding from another; **Save** there stores the current settings as a template, all of them or one page (the template note records which sections, `sections@2:` meaning it restores them exactly). Edits wait in a save bar that shows only while something is unsaved: the count, which apply live and which need a map restart, Discard and Save. Multipliers take fine values (0.005, 1.25, 150%); only settings that need a map restart or a wild dino wipe say so, and the raw ini key shows in **All settings**, in search results and on hover.
- **Mods**: the mods on the server, in load order. There is one list (`mods`) and every map runs all of it; there are no per-map mod lists (an old `map_mods` in panel.json is folded into `mods` on load, and `config::tests::every_map_runs_the_one_mod_list` fails if one comes back). Adding a mod installs it live into running maps and connected speedup-pack clients with no restart (SteamCMD + `src/modinstall.rs` + `crates/livemods` + `crates/ark-render/src/livemods.rs`), showing live download/mount progress from `live-mods.json`. Each row says whether the server has downloaded the latest version (`Content/Mods/<id>.mod` against the Workshop's update time) and which running maps loaded it (`/api/mods/status`, `src/mods.rs`); removing or reordering a loaded mod switches over via background handover instead of a cold restart. A players card explains that the speedup pack installs a map's mods before joining (`crates/ark-render/src/modsync.rs`) and links each mod for everyone else. Mod settings such as Custom Dino Levels' spawn curve are data on the mod's entry in `CURATED_MODS` (`web/src/lib/arkData.ts`), written as an ini section.
- **Performance**: measured stock-vs-ours numbers for the server and the client DLL with what each change does, plus the cluster's live memory and CPU. The numbers live in `web/src/lib/perfData.ts` and come from `docs/PERF.md` / `docs/server.md`; change them there first.
- **Players & Backups**: online players across maps (kick/ban/message/unban) and world backups, keeping the newest ten automatic ones.
- **Access & System**: shortcut to **Access & Whitelist** (`/access`), server basics, which official maps are in the cluster, SteamCMD update, the activity log, and **Live server diagnostics** (`/api/diagnostics`: live VPS load/RAM/swap/disk, per-map RCON latency, and systemd journal showing active `libarkfix.so` patches and server events).

Regenerate the PDB-verified ASE catalog (`crates/panel/static/settings.json`) and Obelisk creature dataset (`crates/panel/web/src/data/creatures.json`) anytime with `bun run tools/gen-panel-data.ts`.

## What the buttons do

- **Start** (a map) writes `/srv/ark/maps/<map>/start.sh` and the map's ini files from the settings and starts its
  unit. It shows "starting" until its RCON answers, one to three minutes.
- **Stop** saves that map over RCON, asks it to exit, waits up to 60 s, then backs up.
- **Restart / Handover** (`src/handover.rs`, `ark supervise <map>`, `crates/arkfix/src/handover.rs`): prepares the new `ShooterGameServer` in the background while the live map keeps serving players (`bind` redirects to ephemeral ports during warm-up). On empty maps (`ARKFIX_HANDOVER_AT=tick`), it hands over sockets via `dup2` in `0.3 ms` (`0.74 s` total switch-over). When players are on (`ARKFIX_HANDOVER_AT=loadworld`), it runs `SaveWorld`, sends auto-reconnect (`arkmods reconnect` for DLL clients, which drops stale cached Steam IDs and waits for the new server's `OWNINGID` so reconnects never hit `Invalid authentication token`; `ClientTravel` for vanilla clients), swaps sockets in `0.2 ms`, and loads the fresh save with zero lost progress.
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
| `pelican-api.json` | Local Pelican headless API credentials (mode 600, `http://127.0.0.1:8090`). |
| `/srv/pelican/` | Headless Pelican Panel + MariaDB + Redis compose stack (`127.0.0.1:8090`, private). |
| `/etc/pelican/config.yml` | Pelican Wings daemon config (`127.0.0.1:8444`, proxied at `:8443`, SFTP `:2022`). |
| `maps/<map>/start.sh` | Generated from `panel.json` at each start; don't edit. |
| `backups/`, `audit.log` | Backups; who did what. |
| `bin/ark`, `src/`, `repo.git` | The command and website, the checkout it was built from, the repo `git push ark` lands in. |
| `client/` | One-time `d3d11.dll` loader (`loader.json`), current signed payload manifest (`payload-latest.json`, watched via inotify by `liblivemods.so`), and versioned `payloads/`. |
| `steamcmd/` | SteamCMD, also linked where the server's mod installer looks for it. |

`ark-panel` (the website) and `ark-map@<map>` (one per map) are system services run as
ark; a polkit rule lets ark start, stop and restart those and nothing else. Caddy
(`/etc/caddy/Caddyfile`) serves HTTPS in front of `127.0.0.1:8080`.

ARK rewrites `GameUserSettings.ini` as a map starts and keeps only keys it already
knows, so the shared `[ServerSettings]` values and the mod list travel on the map's URL;
`Game.ini` holds the Game.ini settings and `[ModInstaller]`.

Firewall (ufw): 80 and 443 TCP for the website, 8443 TCP for Wings console WebSockets, 2022 TCP for Wings SFTP, 7777–7816 and 27015–27034 UDP for up to 20 ARK maps, plus allocated ports for other games (25565–25575 TCP/UDP Minecraft, 8211 UDP Palworld, 2456–2458 UDP Valheim, 34197 UDP Factorio, 7770–7772 TCP/UDP Terraria, 15777 UDP Satisfactory, 16261–16262 UDP Project Zomboid). RCON and Pelican's internal HTTP port (`8090`) stay closed to the internet.

## The ark command

On the box, `ark` does what the website does, through the running website (a local
token in `/srv/ark/.token`), so both share one job list and activity log:

```
ark                              the cluster at a glance
ark start island | all           start a map (loose names work)
ark stop island | all            save and stop
ark restart island | running
ark players    ark dinos island    ark say <message>    ark run island DestroyWildDinos
ark logs island                  follow a map's log
ark backup | backups | update
ark stage all | <kind> <path>    stage server libraries on a warm testmap
ark promote all | <kind> <path>  canary + parallel hot-swap rollout
ark rollback <map> | web         instant hot-swap map rollback (<1 s) or web rollback
ark gate status | log            staging passes, blocked hashes, and live-change log
ark password owner|friend <new>
```

## Setting up or shipping updates

Once per box, as a user with sudo, from a clone of this repo:

```
sudo bash crates/panel/deploy/install.sh ark.<ip with dashes>.sslip.io <ssh public key>
```

It makes the ark user and `/srv/ark`, the services, the polkit rule, Caddy, the
firewall ports, `zswap` / sysctl settings and the deploy hook. Then from the PC:

```
git remote add ark ark:repo.git
```

**Default 1-command rollout (panel + server libraries + signed client DLL):**

```
bun tools/vps.ts ship [--dry-run] [--skip-client] [--keep-warm] [--maps <list>|all] [--note "..."]
```

`ship` detects what changed versus live (panel/CLI, `libarkfix.so`, `liblivemods.so`,
client `ark_payload.dll`), deploys server builds and cross-builds the Windows client DLL
in parallel, stages all changed server libraries in one shot (`ark stage all`, ~2–3 s on a
warm testmap), promotes them in one shot (`ark promote all`: one canary proof across
rotated `<Map>_2.log` + `.ark` mtime advancement -> parallel hot-swap across all remaining
maps in ~1–2 s), signs and publishes `ark_payload.dll` (triggering ~1–5 s automatic
in-game hot-reload for every online player with zero disconnect), and prints per-phase
timings (`build`, `stage`, `promote`, `client_publish`, `total`). Full rollout details live
in [server.md](server.md).

**Low-level escape hatches:**
- `git push ark`: builds and installs `ark` from `git archive` and restarts the website
  (maps keep running; new server libraries land in `gate/staging/` only). The first push
  writes `panel.json` with fresh passwords (`/srv/ark/first-passwords.txt`). Install the
  server itself with the page's Update button or `ark update`.
- `bun tools/publish-client-dll.ts [--note "..."]`: builds, Ed25519-signs (using the
  PC-only private key at `~/.ark-render/signing-key.pem`), and publishes `ark_payload.dll`
  to `/srv/ark/client/payload-latest.json` + `/api/client/payload/v/<N>/dll`. Pass
  `--loader` only when updating the rarely changing one-time `d3d11.dll` loader.

## Measured on the VPS (Dec 2026)

- Empty TheIsland, default: 72% of one core, 5.7 GB RAM. With "Save CPU on maps nobody
  is on" (`-nitradotest2`): 2–6% of one core.
- All 6 maps online simultaneously (`jemalloc5` + `zswap` `zstd` + `ark-reclaim-cold`):
  **21.48 GB physical RAM** (down from ~45.1 GB + swap stock; 22.5 GB free).
- Live 6-map hot-swap rollout: **<10 s** total with zero restarts; map rollback in **<1 s**;
  online players receive signed client payload updates in **~1–5 s** with zero disconnect.
