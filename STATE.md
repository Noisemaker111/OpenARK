# asa-render State

## Current Phase
- **Phase 1 Complete:** Repo bootstrapped, ASA Dedicated Server (AppID `2430930`, BuildID `27074209`, ARK `98.28`, UE `5.8.3`) downloaded to `C:\Users\Jk101\asa-server\server`, PE64/engine recon documented (`docs/findings.md`), and `TheIsland_WP` cold baseline established.
- **Phase 2A Complete (`648ca87`, `09c0162`):** `VERSION.dll` proxy loader + `asa_payload.dll` hot-swap + VEH crash logger + stack sampler + `UObject` census; landed `FChaosQueryFilterCallback::PreFilter` O(1) hash, `SpawnNPC` 8x bulk ignore cache, `GeneTraits` pure query & `CanTraitBeAdded` spawn caches, and `ANPCZoneManager` churn/failure backoff (`135.52 s -> 74.73 s` boot, `35.73% -> 13.91%` idle CPU, `0` stalls).
- **Phase 2B Complete (Waves 3 & 4 — RAM, Boot, Idle CPU & SaveWorld):**
  1. Enabled compiled-in multiplayer-safe `AHibernationManager` for wild dinos (`Team < 50000`, honors `-preventhibernation`) via `AShooterGameMode::InitGame` gate (`0x05510D09`).
  2. Enabled UE5 `UWorldPartition` Server Streaming & Streaming Out (`0x03213D75`, `0x03213E61`) so dedicated servers stream cells dynamically around players instead of eagerly loading all `2,391` cells (`85k` foliage + `85k` static mesh components) at boot.
  3. Added zero-player deferred spawner activation in `ANPCZoneManager::CheckIncreaseNPC` (queries live player count via `GetCustomActorListOwner`/`GetNumCustomActors(owner, 8)` and defers spawning while `NumPlayers == 0` under WP streaming, resuming immediately on first player connect).
  4. Skipped dedicated-server-only eager full-game asset preload timer (`0x054F9AE0` at `0x05519894`), matching ListenServer/Singleplayer on-demand `TSoftClassPtr` loading (`-0.64 GB` RAM, `-6.6 s` Phase 3 boot).
- **Next Phase (Phase 3):**
  1. **Live-client join & cell-streaming proof:** Connect a real ASA client to verify seamless `WorldPartition` cell streaming + `AHibernationManager` wild-dino wakeup + on-demand `ANPCZoneManager` population and zero terrain fall-through.
  2. **Phase 2 `Full Startup` (`13.6 s`):** Profile & cut `Full Startup` IoStore/PrimalGameData/config init (`13.6 s -> ~3–5 s`).
  3. **Populated-server async / dirty-row SQLite `SaveWorld`:** Empty save is now `18.5 ms`, but populated servers with 100k+ structures/tames will still benefit from dirty-row incremental SQLite WAL commits on a background writer thread.

## Verified `TheIsland_WP` Snapshot (0 players, BuildID `27074209`, 30s steady cold runs)
- **Cold Boot (`advertising`):** `135.52 s` stock -> `74.73 s` Wave 2 -> **`22.43 s`** (`6.04×` faster; Phase 3 `106.0 s -> 48.7 s -> 7.75 s`, `13.7×` faster; warm reboot `21.13 s`)
- **RAM:** `9.98 GB` WS (`10.46 GB` pk) / `10.22 GB` Private (`131,732` VM regions) -> **`1.21 GB` WS (`1.26 GB` pk) / `1.21 GB` Private (`8,226` VM regions)** (`8.25×` WS / `8.45×` Private reduction; `16.0×` fewer VM regions!)
- **CPU (steady state, 0 players):** `35.73%` (`33.91%` GT) -> `13.91%` (`11.20%` GT) -> **`4.64%` (`3.07%` GT)** (`7.70×` all-thread / `11.0×` GameThread reduction)
- **Tick Pacing:** `25.71 FPS` (`38.90 ms` avg, `60.88 ms` p95, `460 ms` stalls) -> **`29.95 FPS` (`33.38 ms` avg, `33.39 ms` p50, `33.55 ms` p95, `33.57 ms` max, `0` stalls)**
- **SaveWorld:** `387.1 ms` log (`437.7 ms` RCON) -> **`18.5 ms` log (`40.8 ms` RCON)** (`20.9×` faster; cold & warm SQLite round-trip parity verified: `1,907` `game` rows + `4` `custom` rows, `0` errors)

## Paths & Constraints
- Repo: `C:\Users\Jk101\Projects\asa-render`
- Server install (local, untracked): `C:\Users\Jk101\asa-server\server`
- Local Windows PC only (never put ASA binaries on VPS; check `compute status --fast` before launches; zero stray `ArkAscendedServer.exe` processes).
