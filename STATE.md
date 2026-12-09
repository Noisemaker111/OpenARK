# asa-render State

## Current Phase
- **Phase 1 Complete:** Repo bootstrapped, ASA Dedicated Server (AppID `2430930`, BuildID `27074209`, ARK `98.28`, UE `5.8.3`) downloaded to `C:\Users\Jk101\asa-server\server`, PE64/engine recon documented (`docs/findings.md`), and `TheIsland_WP` cold baseline established.
- **Phase 2A Complete (`648ca87`, `09c0162`):** `VERSION.dll` proxy loader + `asa_payload.dll` hot-swap + VEH crash logger + stack sampler + `UObject` census; landed `FChaosQueryFilterCallback::PreFilter` O(1) hash, `SpawnNPC` 8x bulk ignore cache, `GeneTraits` pure query & `CanTraitBeAdded` spawn caches, and `ANPCZoneManager` churn/failure backoff (`135.52 s -> 74.73 s` boot, `35.73% -> 13.91%` idle CPU, `0` stalls).
- **Phase 2B Complete (Waves 3 & 4 — RAM, Boot, Idle CPU & SaveWorld):**
  1. Enabled compiled-in multiplayer-safe `AHibernationManager` for wild dinos (`Team < 50000`, honors `-preventhibernation`) via `AShooterGameMode::InitGame` gate (`0x05510D09`).
  2. Enabled UE5 `UWorldPartition` Server Streaming & Streaming Out (`0x03213D75`, `0x03213E61`) so dedicated servers stream cells dynamically around players instead of eagerly loading all `2,391` cells (`85k` foliage + `85k` static mesh components) at boot.
  3. Added zero-player deferred spawner activation in `ANPCZoneManager::CheckIncreaseNPC` (queries live player count via `GetCustomActorListOwner`/`GetNumCustomActors(owner, 8)` and defers spawning while `NumPlayers == 0` under WP streaming, resuming immediately on first player connect).
  4. Skipped dedicated-server-only eager full-game asset preload timer (`0x054F9AE0` at `0x05519894`), matching ListenServer/Singleplayer on-demand `TSoftClassPtr` loading (`-0.64 GB` RAM, `-6.6 s` Phase 3 boot).
- **Phase 2C Complete (Wave 5 — Unified `[!CanSee] -> Zero Work` Architecture, Server + Client):**
  1. Completed full 5-domain UE `5.8.3` forensic audit (`docs/VISIBILITY_ARCHITECTURE.md`) across Data, Position, Computations, Graphics, and Animations with PE `.data` CVar default verification and official UE 5.x doc fact-check.
  2. Server `crates/asa-payload/src/visibility.rs`: unlocked native multiplayer `StructureHibernation` (`0x05B47C07`, `Param=1 Manager=1`), added `AShooterGameState::UpdatePlayerHeatMap` dirty-clean skip (`0x0558CEB0`, `1,140/1,141` empty ticks skipped -> `-20.2%` GameThread CPU: `3.07% -> 2.45%`), and armed headless dedicated-server `FNiagaraWorldManager::Tick` guard (`0x04959840`).
  3. Client `client/crates/asa-client-prof/src/visibility.rs` + rewritten `client/CLIENT_PERF.md`: built unified 6-bit `VisMask` `VisibilityOracle` driving all 5 domains with 0-frame wake-on-visible, `FurthestHZB` cloud tile gate, `<0.5 px` VSM WPO gate, and runtime Zero-Downgrade Validator (`20/20` client tests passing).
- **Phase 2D Complete (Wave 6 — Zero-Drawback Server RAM Floor):**
  1. Built 100%-reconciled live memory auditor (`ASA_MEM_AUDIT=1` in `crates/asa-payload/src/mem_audit.rs` + enriched `uobject_census.rs`) via IAT `VirtualAlloc`/`VirtualFree` hooks + full `VirtualQuery` walk (`vm_commit_private` + `MEM_IMAGE` + `MEM_MAPPED`).
  2. Landed 8 disassembly-verified zero-drawback cuts in `crates/asa-payload/src/mem_fixes.rs` (`asatool verify`: `41/41` targets matched, `26/26` workspace tests passing): `dtNavMesh::init` tile pool cap (`524,288 -> 8,192`, `-334.8 MB`), `BackupOOMMemoryPool` (`64 -> 1 MB`, `-63 MB`), `AShooterWorldSettings` UnStasis scratch (`5M -> 131k`, `-37.2 MB`), `TaskGraph` standby queues (`44 -> 11`, `-20.7 MB`), headless skip for `NNERuntimeORT` & `DiscordPartnerSDK` (`-50 MB` image/private), `FMallocBinned2::CachedOSPageAllocator` cap (`64 -> 4 MB`), `s.IoDispatcherCacheSizeMB` (`8 -> 2 MB`), and `r.StaticMesh.StripDistanceFieldDataDuringLoad=1`.
  3. Pushed `TheIsland_WP` steady RAM from **`1.23 GB` Private / `1.22 GB` WS (`1.26 GB` pk) -> `0.75 GB` Private / `0.82 GB` WS (`0.84 GB` pk)** (**`13.6×` Private / `12.2×` WS below `10.22 GB` stock**), with `0` log errors, `0` crashes, and bit-exact `1,907`-row warm-reboot SQLite parity.
- **Next Phase (Phase 3):**
  1. **Live-client join & cell-streaming proof:** Connect a real ASA client to verify seamless `WorldPartition` cell streaming + `AHibernationManager` wild-dino wakeup + on-demand `ANPCZoneManager` population and zero terrain fall-through.
  2. **Phase 2 `Full Startup` (`13.6 s`):** Profile & cut `Full Startup` IoStore/PrimalGameData/config init (`13.6 s -> ~3–5 s`).
  3. **Populated-server async / dirty-row SQLite `SaveWorld`:** Empty save is now `18.5 ms`, but populated servers with 100k+ structures/tames will still benefit from dirty-row incremental SQLite WAL commits on a background writer thread.

## Verified `TheIsland_WP` Snapshot (0 players, BuildID `27074209`, 30s steady cold runs)
- **Cold Boot (`advertising`):** `135.52 s` stock -> `74.73 s` Wave 2 -> **`23.06 s`** (`5.88×` faster; warm reboot `21.42 s`)
- **RAM:** `9.98 GB` WS (`10.46 GB` pk) / `10.22 GB` Private (`131,732` VM regions) -> `1.22 GB` / `1.23 GB` Wave 5 -> **`0.82 GB` WS (`0.84 GB` pk) / `0.75 GB` Private (`8,164` VM regions)** (**`12.2×` WS / `13.6×` Private reduction**, **`16.1×` fewer VM regions**, `-9.47 GB` PrivateBytes!)
- **CPU (steady state, 0 players):** `35.73%` (`33.91%` GT) -> `13.91%` (`11.20%` GT) -> **`4.48–4.95%` (`2.71–3.44%` GT)** (`7.2–8.0×` all-thread / `9.9–12.5×` GameThread reduction)
- **Tick Pacing:** `25.71 FPS` (`38.90 ms` avg, `60.88 ms` p95, `460 ms` stalls) -> **`29.76–29.86 FPS` (`33.49–33.60 ms` avg, `33.67–33.71 ms` p95, `0` stalls)**
- **SaveWorld:** `387.1 ms` log (`437.7 ms` RCON) -> **`14.3 ms` log (`37.4 ms` RCON)** (`27.1×` faster; cold & warm SQLite round-trip parity bit-exact at `1,907` rows, `0` errors)

## Paths & Constraints
- Repo: `C:\Users\Jk101\Projects\asa-render`
- Server install (local, untracked): `C:\Users\Jk101\asa-server\server`
- Local Windows PC only (never put ASA binaries on VPS; check `compute status --fast` before launches; zero stray `ArkAscendedServer.exe` processes).
