# ASA Wave 9 Bare-Metal Server Hosting (`147.135.6.166`)

Jon's ASA Wave 9 Dedicated Server and Product 5 (`ark-modsync`) run on the bare-metal dedicated server (`147.135.6.166`, Intel Xeon E3-1270 v6 @ 3.80 GHz, 8 threads, 62 GiB RAM, 22–24 ms Detroit RTT, **$0/mo extra cloud burn**).

All ASA resources live under `/srv/asa` owned by the dedicated system user `asa` (per `/srv/README.md`) with zero port or service collision against the 6 live ASE cluster maps (`ark-map@*`), `ark-panel.service`, or `vigild.service`.

## Network & Port Allocation

| Service | Protocol & Port | UFW Comment | Notes |
| --- | --- | --- | --- |
| ASA Wave 9 Game | UDP `7877` (+ `7878`) | `asa wave9 game` | Direct IPv4 UDP (`TheIsland_WP`, `ASA_ALLOW_LOCAL_MP=1`) |
| ASA Wave 9 Query | UDP `27115` | `asa wave9 query` | Query port (ASE uses `27015..27034` / `27042..27061`) |
| ASA Wave 9 RCON | TCP `27120` | `asa wave9 rcon` | Direct Source RCON (ASE uses `32330..32339`) |
| `ark-modsync` HTTP/SSE | TCP `8790` | `asa modsync` | Live mod manifest (`/v1/manifest.json`), CAS downloads & SSE push |

## Layout on `147.135.6.166`

- `/srv/asa/server/` — SteamCMD AppID `2430930` (`win64`, anonymous)
- `/srv/asa/server/ShooterGame/Binaries/Win64/VERSION.dll` — `asa_loader.dll` (hot-swap watcher enabled, `ASA_HOTSWAP_WATCH=1`, `ASA_HOTSWAP_POLL_MS=500`)
- `/srv/asa/server/ShooterGame/Binaries/Win64/asa_payload.dll` — Wave 9 server payload (atomic hot-reload, zero restart)
- `/srv/asa/server/ShooterGame/Saved/ArkBareMetalIsland/TheIsland_WP/TheIsland_WP.ark` — SQLite world save
- `/srv/asa/proton/GE-Proton11-17-x86_64/` — GE-Proton runtime + `/srv/asa/compat/2430930/` prefix
- `/srv/asa/bin/ark-modsync` — Native Linux `ark-modsync` binary serving `/srv/asa/mods`
- `/srv/asa/scripts/` — `rcon.ts`, `stop-server.sh` (graceful `SaveWorld` + `DoExit`), `stop-post.sh`, `proton-path.txt`
- Systemd units:
  - `asa-wave9-server.service` (`User=asa`)
  - `asa-modsync.service` (`User=asa`)

## Daily Operator Commands

```bash
# Live health, RSS/CPU/FPS/dinos, SQLite check, WAN RCON, WAN modsync, and 6-map ASE isolation check
bun tools/vps-asa.ts status

# Direct WAN RCON (defaults to 147.135.6.166:27120)
bun tools/rcon.ts ListPlayers
bun tools/rcon.ts SaveWorld

# Tail UE, loader, journal, or modsync logs
bun tools/vps-asa.ts logs --source loader --lines 40
bun tools/vps-asa.ts logs --source ue --lines 80

# Zero-downtime, zero-restart live payload hot-reload (SHA-256 verified, same PID, ~3 ms swap)
bun tools/ship.ts --server --force

# Graceful service restart (triggers stop-server.sh SaveWorld + DoExit; never touches ASE maps)
bun tools/vps-asa.ts restart --service server

# Launch client against 147.135.6.166:7877 (checks INI, syncs mods via 8790, kicks ghost session)
bun tools/play.ts

# Re-pack 1-click friend installer targeting 147.135.6.166:7877 + http://147.135.6.166:8790
bun tools/install-thin.ts pack
```

## Measured Live Proof (2026-12-09)

- **Detroit ICMP Ping:** `22–24 ms` (avg `23 ms`, `0%` loss)
- **Full Startup:** `11.57 s` (`33.76 s` cold GE-Proton11-17 boot to advertising)
- **Wild Dinos (`NPC_CENSUS`):** `15,134` (`stasised=2,155`, `hibernated_npc=12,979`, `active=0`)
- **RSS RAM:** `1,510–1,521 MB` (`1.47–1.49 GB` — `2.4%` of 62 GiB host RAM; `NavMesh saved=371.9 MB`)
- **Idle CPU:** `16.8%` of 1 core = **`2.1%`** total 8-thread server CPU
- **Server Tick Rate:** `30.17 FPS` (`0` stalls, `HeatMap skips=918/919`)
- **SaveWorld (steady-state):** `44.5 ms` (`sql #2: 15.05 ms`), `TheIsland_WP.ark` (`7.42 MB`), `PRAGMA integrity_check = ok`
- **Direct WAN RCON (`ListPlayers`):** `No Players Connected` (`122–131 ms` full TCP connect + auth + UE tick dispatch)
- **Direct WAN `ark-modsync`:** `http://147.135.6.166:8790/v1/manifest.json` -> `200 OK` (`54.6 ms`, `game=asa`, `generation=1`)
- **Live Server Hot-Reload (`bun tools/ship.ts --server --force`):** `2.6 s` build+upload, **3 ms** in-process swap (`gen 1 -> gen 2`), `asaPid 251263` unchanged (`restarts=0`), restored `49` persistent spawn-floor cell handles, WAN RCON responsive immediately after
- **ASE Cluster Isolation:** All 6 live ASE maps (`Aberration_P`, `Extinction`, `Gen2`, `Genesis`, `Ragnarok`, `TheIsland`), `ark-panel.service`, and `vigild.service` remained `active (running)` untouched
- **Cloud Burn:** Paused GCP resources (`ark-asa-server`, `ark-asa-server-disk`, firewall `ark-asa-server`, image `asa-wave9-golden`) deleted -> **`$0.00/mo`** GCP ASA burn
