# ARK: Survival Ascended (ASA) — Performance Ledger (`TheIsland_WP`)

**Headline Numbers (Stock Cold Baseline — BuildID `27074209`, ARK `98.28`, UE `5.8.3`, Ryzen 9 3900X 12C/24T, 64 GB RAM, 0 players):**
- **Cold Boot to Joinable (`advertising for join`):** **`135.52 s`** (Physics floor: **`~3.5 s`** — **`38.7×` gap**)
- **Steady-State RAM:** **`9.98 GB` WorkingSet (`10.46 GB` Peak) / `10.22 GB` PrivateBytes** for **`54.21 MB`** of actual serialized world state (`60,405` SQLite rows) (Physics floor: **`~0.6–0.9 GB`** — **`11–17×` gap**)
- **Steady-State Idle CPU (0 players):** **`35.73%` of 1 core (`33.91%` single-threaded `GameThread` = 94.9% of all CPU!)**, missing 30 FPS even empty: **`25.71 FPS` mean (`38.90 ms/tick`)**, `p50 = 36.10 ms`, `p95 = 60.88 ms`, **`max = 60.94 ms`** (clockwork **~460 ms GameThread stall every 7.0 s**!) (Physics floor for 0 players / stasised world: **`<1%` CPU, `33.33 ms` flat, `0` stalls** — **`>35×` gap**)
- **`SaveWorld` Latency (empty fresh `62.57 MB` SQLite save):** **`387.1 ms`** engine log / **`437.7 ms`** RCON wall (Physics floor: **`~25 ms`** — **`15×` gap**)

Reproduce in one command: `bun tools/bench.ts --map TheIsland_WP --sample-sec 30 --cold`

---

## 1. Stage Breakdown & Physics Floors

Hardware bounds on test host (AMD Ryzen 9 3900X: 12C/24T @ 3.8–4.6 GHz, ~45 GB/s DDR4 bandwidth, NVMe ~3.0 GB/s sequential read / ~1.5 GB/s write):

| Stage | Measured Now | Physical Bound | Physics Floor | Gap |
| --- | ---: | --- | ---: | ---: |
| **Boot Phase 1** (Engine + CFCore + PrimalData + EOS) | `4.46 s` | Read `206 MB` exe + metadata ÷ `3 GB/s` + 1 EOS RTT | `~0.4 s` | **11.2×** |
| **Boot Phase 2** (Base `TheIsland_WP` WorldPartition -> `Full Startup`) | `24.48 s` | Read needed collision/world headers (~`1.5 GB` of `10.98 GB` paks) ÷ `3 GB/s` | `~0.6 s` | **40.8×** |
| **Boot Phase 3** (Wild dino spawn + WP cell activation -> `advertising`, **93.4% 1-core `GameThread`**) | **`106.02 s`** | Instantiate `~30k–60k` compact actor structs across 12 cores (~`100 MB` writes ÷ `45 GB/s` + placement raycasts) | `~2.0 s` | **53.0×** |
| **Total Cold Boot (`log_open` -> `advertising`)** | **`135.52 s`** | Sum of Phases 1–3 | **`~3.0–3.5 s`** | **~39×** |
| **Steady-State RAM (`WorkingSet` / `PrivateBytes`)** | **`9.98 GB` / `10.22 GB`** | `0.21 GB` exe + `~0.15 GB` Chaos terrain/collision + `~0.15 GB` compact live actor state (`54.2 MB` serialized) + `~0.25 GB` UE runtime | **`~0.8 GB`** | **12.5×** |
| **Steady-State Idle CPU (0 players, all threads)** | **`35.73%` of 1 core** (`33.91%` GameThread) | Zero active players -> only coarse world-clock/decay/spawner heartbeat | **`<1.0%` of 1 core** | **>35×** |
| **Steady-State Tick Pacing (30 FPS target = `33.33 ms`)** | `38.90 ms` avg / `36.10 ms` p50 / **`60.88 ms` p95** | Pure idle tick < `0.5 ms`; timer sleep = `33.33 ms` | **`33.33 ms` flat** | **1.83× p95 (460ms stalls)** |
| **`SaveWorld` (`62.57 MB` SQLite, `60,405` rows)** | **`387.1 ms`** (`437.7 ms` RCON) | Serialize `54.2 MB` dirty state (~`2 ms` @ `30 GB/s`) + async SQLite WAL/page write (`62 MB` ÷ `1.5 GB/s` = `41 ms`, `0 ms` GameThread stall if forked/snapshotted!) | **`~25 ms` wall (`<2 ms` GT stall)** | **15.5× (>190× GT)** |

---

## 2. Detailed Baseline Measurements (`2026-12-08T20-21-14-255Z`)

### Memory & Virtual Address Map (`asatool profile`, post-advertising)
- **WorkingSet:** `9.98 GB` (`Peak: 10.46 GB`) | **PrivateBytes / Commit:** `10.22 GB` | **PageFaults:** `3,904,008`
- **VirtualQueryEx Breakdown:**
  - `MEM_PRIVATE` committed: **`10.17 GB`** across **`131,732` distinct VM regions** (`100%` `PAGE_READWRITE`)
  - `MEM_IMAGE`: `0.42 GB` (`ArkAscendedServer.exe` + DLLs)
  - `MEM_MAPPED`: `0.05 GB`
  - `MEM_RESERVE`: `5.37 GB`
- **Private Region Size Histogram (Smoking Gun #1):**
  - **`64 KB – 1 MB`:** **`123,305` regions = `8.21 GB` (`80.7%` of all RAM!)** — mean region size **`69.8 KB`**!
  - `>= 64 MB`: `7` regions = `0.78 GB` (largest: `283.2 MB`, `115.1 MB`, four `84.0 MB` slabs, one `64.0 MB`)
  - `16 – 64 MB`: `15` regions = `0.41 GB`
  - `1 – 16 MB`: `191` regions = `0.46 GB`
  - `< 64 KB`: `8,214` regions = `0.31 GB`
- **Serialized World State (`tools/inspect-save.ts` on `TheIsland_WP.ark`):**
  - SQLite3 database: **`62.57 MB`** (`+` two `62.57 MB` `.arkrbf` backup copies = `187.7 MB` written across 2 saves)
  - `game` table: **`60,405` rows**, `51.97 MB` total value blobs (avg `902 B`, max `26,469 B`)
  - `custom` table: `4` rows, `2.24 MB` total
  - **RAM-to-state bloat ratio: `10.22 GB / 54.21 MB = 188.5×`!**

### Thread-by-Thread CPU Breakdown (`30.00 s` post-advertising steady state, 106 threads)
- **All-thread CPU:** **`35.73%` of 1 core** (`34.17%` User / `1.56%` Kernel)
  - **`GameThread` (1 thread): `33.91%`** (**`94.9%`** of all server CPU!)
  - `OnlineAsyncTaskThreadSteam` (2 threads): `0.36%`
  - `LogConsoleHwnd` (1 thread): `0.36%`
  - `unnamed` (23 OS/driver threads): `0.31%`
  - `Foreground Worker` (2 threads): `0.26%`
  - `Background Worker` (18 threads): `0.21%`
  - `FAsyncWriter_ServerGame` (1 thread): `0.16%`
  - `IPC:CSteamEngine` (1 thread): `0.10%`
  - `FAsyncLoadingThread`, `CNet Encrypt:0`, `LibwebsocketsThread`, `OutputDeviceRedirector`, `Foreground Worker (Standby)`: `0.05%` each
  - All other ~55 threads (including `DeferredMovmentThreadPool` workers, `HttpManagerThread`, `BackgroundThreadPool`, `CFileWriterThread`): **`0.00%`**
- **During Phase 3 Cold Boot (`24.8s -> 135.0s`, measured in run 2):**
  - All-thread CPU = **`101.67%` of 1 core**: **`GameThread` = `93.44%`**, `FAsyncLoadingThread` = `5.26%`, `Background Worker` (17 threads combined) = `1.15%`, `IoService` = `0.68%`.
  - 11 of 12 physical cores sit **completely idle** while `GameThread` single-threadedly churns for **106 seconds**!

### Tick Pacing & Clockwork Hitch Signature (28 one-second steady-state windows, 0 players)
- **Mean:** **`25.71 FPS` (`38.90 ms/tick`)** — fails to hold 30 FPS even with **zero players**!
- **Percentiles (1s window averages):** `min = 32.55 ms`, `p50 = 36.10 ms`, **`p95 = 60.88 ms`**, **`max = 60.94 ms`**
- **RCON GameThread RTT (`30` probes):** `p50 = 30.5 ms`, `p95 = 68.5 ms`, `p99 = 79.5 ms`
- **Clockwork 7.0-second Stall:** Every **7.00 seconds** (`probes 2->3, 9->10, 16->17, 23->24`), frame count collapses from `~30 frames/s` to **`17 frames/s` (`~460 ms` synchronous GameThread freeze!)**, with secondary `~150–200 ms` dips every `~3 s` between them (`23–25 frames/s`).
- **Log Stability Notes:**
  - `FailedWaterDinoSpawns.log`: 17 failed water dino spawns (Coelacanth/Piranha) during Phase 3 startup (Frames `8` and `9` took **62.6 seconds** combined for 4 frames!).
  - `Attempted GC & Defrag`: Ran `3` stop-the-world passes during boot (`11 ms` @ `0.63 GB`, `90 ms` @ `4.91 GB`, **`600 ms`** @ `10.70 GB` freeing only `0.51 GB`).
  - `CrashReportClient`: 3 `UECC-Windows-*` crash-context folders created on forced/abrupt stops.

---

## 3. Assumption Audit (Laws vs Real Requirements vs Choices)

| Assumption in Stock ASA Server | Kind | Evidence / What Happens Without It |
| --- | --- | --- |
| Players need authoritative physics, combat, inventory, and world persistence | **Real requirement** | Core product — cannot be approximated away for active players |
| Every WorldPartition cell & all `~60k` wild actors must be spawned into full UE5 `AActor`/`UObject`/Chaos bodies at boot even with 0 players nearby | **Choice** | Causes **106 s** of Phase 3 boot (`78%` of boot) and **`+5.9 GB`** RAM jump (`4.8 GB -> 10.7 GB`). WorldPartition was *designed* for spatial cell streaming; spawning the whole island eagerly defeats it |
| `FMallocBinned2`/`Binned3` commits `123,305` individual `64 KB` `VirtualAlloc` blocks (`8.21 GB`) and keeps fragmented pools pinned without OS page return | **Choice** | `131,732` kernel VAD entries, `3.9M` page faults, and `~2–4 GB` of slab fragmentation / unreturned cold pages (`GC & Defrag` freed only `0.51 GB` of `10.70 GB`!) |
| Dedicated server loads client-only visual/mesh/animation/rendering/DirectML/Aftermath/Discord/Houdini asset data into RAM | **Choice** | Binary links DX12, OpenGL, DirectSound, DirectML, NVIDIA Aftermath, Discord SDK (480 imports), S3 SDK (287 imports), SDL3, and loads client `StaticMesh`/`SkeletalMesh`/material/Foliage bulk data into server RAM |
| Wild/stasised actors, NPCZoneManagers, and periodic sweeps run synchronously on ONE single `GameThread` (`94.9%` of CPU) | **Choice** | Causes `33.9%` idle GameThread burn and **clockwork `460 ms` stalls every 7.0 s** even with 0 players, while 11 CPU cores sit at `0%` |
| `SaveWorld` runs synchronously on `GameThread`, serializing all `60,405` rows + writing full `62.57 MB` SQLite DB + full `.arkrbf` copies | **Choice** | `387 ms` GameThread stall on an *empty* server (scales linearly to multi-second rubberband freezes on populated servers with 500k+ structures/dinos!). Dirty-row incremental SQLite commits + background snapshot eliminate the stall |
| Wildcard's `ServerPerformanceTunables` reacts to low FPS by degrading AI/Movement/Stasis (`BT 5 frames`, `Movement 2/8/16`) | **Choice** | Symptom-throttling instead of removing the root `GameThread` work (causes rubberbanding & brain-dead dinos under load) |

---

## 4. Ranked Top-5 Architectural Attack Plan (Highest Leverage First)

All 5 targets are designed to deploy via a single zero-conflict **`VERSION.dll` proxy loader** (6 static imports) + hot-swappable `asa_payload.dll` (same proven loader pattern as `ark-render`), with `tbbmalloc.dll` (4 static imports) available for allocator-level work.

### #1 — True Lazy WorldPartition & Deferred Wild-Dino Hydration (Target: **5–10× Boot, 3–5× RAM, 5–10× Idle CPU**)
- **Root cause observed:** Phase 3 (`Full Startup -> advertising`) spends **`106.0 s` (`78%` of boot)** single-threaded on `GameThread` spawning `60,405` actors/components and bloating RAM from **`4.83 GB` -> `10.70 GB` (`+5.87 GB`)** before a single player joins.
- **Architectural fix:** Intercept initial `ANPCZoneManager` / WorldPartition cell hydration so empty regions keep only lightweight spawner descriptors (kilobytes) instead of full `APrimalDinoCharacter` + `UCharacterMovementComponent` + `USkeletalMeshComponent` + Chaos rigid bodies until a player approaches (or hydrate in parallel across worker threads on demand, and dehydrate back to compact state when cells go cold).
- **Predicted gain:** Cold boot **`135.5 s -> ~15–25 s` (~6–9×)**; idle RAM **`10.0 GB -> ~3–4 GB` (~3×)**; idle GameThread CPU **`33.9% -> <5%` (~7×)**; eliminates the 62-second startup freeze frames (`Frames 5..9`).

### #2 — Eliminate the Clockwork 7-Second (`460 ms`) & 3-Second (`180 ms`) `GameThread` Stalls + Idle Stasis Tick Skip (Target: **5–10× Active/Idle CPU, Zero 460ms Freezes, Rock-Solid 30+ FPS**)
- **Root cause observed:** Even with **0 players**, `GameThread` burns **`33.91%` of 1 core (`94.9%` of all server CPU)**, fails to hold 30 FPS (`25.71 FPS` mean), and hits a **`~460 ms` synchronous stall every `7.00 s`**.
- **Architectural fix:** Profile `GameThread` inside the 7-second spike (ETW / stack sampler in `asatool` over `FTickTaskManager` `0xC38E500` and `UWorld::Tick`), identify the exact periodic sweeper (likely `ANPCZoneManager` spawn/stasis scan, `UWorldPartition` streaming tick, `StructureHibernation`, or Chaos broadphase rebuild), skip O(N) scans over unchanged/stasised actors, and move read-only spatial/AI checks onto the 18 idle `Background Worker` threads.
- **Predicted gain:** Idle CPU **`35.7% -> <3%` (~12×)**; tick pacing **`38.9 ms` avg / `60.9 ms` p95 -> `33.33 ms` flat (0 hitches)**; massive headroom under active players (pushing toward 30–60 FPS server tick instead of Wildcard's dynamic degradation).

### #3 — Replace `FMallocBinned2/3` 64 KB VAD Explosion & Strip Server-Dead Client Assets (Target: **2.5–4× RAM, Eliminating `123,305` VM Regions & `600 ms` GC Defrag Stalls**)
- **Root cause observed:** **`8.21 GB` (`80.7%` of RAM)** is scattered across **`123,305` separate `64 KB–1 MB` `MEM_PRIVATE` VM regions** (`3.9M` page faults), and `Attempted GC & Defrag` stalls `GameThread` for **`600 ms`** while recovering only `0.51 GB` of `10.70 GB`. Furthermore, dedicated servers retain visual mesh/LOD/material/animation/render bulk buffers never used by physics or gameplay.
- **Architectural fix:** (a) Replace/wrap `FMallocBinned2/3` / `tbbmalloc.dll` with a huge-segment, OS-page-returning allocator (`mimalloc` / custom arena with `MEM_RESET`/`VirtualFree(MEM_DECOMMIT)` and 2 MB coalesced segments) to collapse `131,732` VAD entries -> `<2,000` and return freed pages immediately; (b) strip/stub server-unused visual `UStaticMesh` render buffers, `UTexture`, `UMaterial`, `USkeletalMesh` render-only LODs, and client SDK init (DirectML/Aftermath/Discord) at IoStore/Pak load time.
- **Predicted gain:** RAM **`10.0 GB -> ~2.0–3.5 GB`** (combined with #1 -> **`<1.5–2.0 GB`** per map!); eliminates `600 ms` GC defrag stalls and cuts TLB/VAD kernel overhead.

### #4 — Incremental Dirty-Row Async SQLite `SaveWorld` (Target: **>50× Reduction in SaveWorld `GameThread` Stall, Zero Save Rubberbanding**)
- **Root cause observed:** `SaveWorld` (`[0x537ACD0..0x537CE3C]`) already stalls `387.1 ms` on a **0-player, empty `62.57 MB` map** (`60,405` rows rewritten + full `62.57 MB` `.arkrbf` copy), which explodes to multi-second server freezes and disconnects on populated servers.
- **Architectural fix:** ASA already uses **SQLite3** (`CREATE TABLE game (key BLOB primary key, value blob)`), which natively supports **incremental row-level `UPSERT`/`DELETE` + WAL mode**! Track dirty actor GUIDs between saves, snapshot only modified rows on `GameThread` (`<2 ms`), and commit + checkpoint asynchronously on a background writer thread (using SQLite incremental backup/WAL instead of copying the whole `.ark` file synchronously).
- **Predicted gain:** `GameThread` save stall **`387 ms` (empty) / `3,000–15,000 ms` (populated) -> `<5 ms`** (**>75×–1,000×**), eliminating save-induced disconnects and rollback corruption.

### #5 — Stability & Crash-Proofing: Guarded Fault Isolation, Chaos NaN/OOB Sanitization & Zero-Disconnect Hot-Swap (Target: **Eliminate Unhandled Crashes & Patch Downtime**)
- **Root cause observed:** Shipping build has zero PDBs, links GPU/client crash libs (`GFSDK_Aftermath`), spawns `CrashReportClient` UECC dumps on abrupt exit, has failed water dino spawns in base game (`FailedWaterDinoSpawns.log`), and restarts take **`135.5 s`** of downtime per map.
- **Architectural fix:** Build the `VERSION.dll` atomic hot-swap loader (validating binary BuildID + signature before patching), add structured VEH crash diagnostics (symbolized via `.pdata` RVAs + `GWorld`/`UObject` context dump instead of blind silent crashes), sanitize common Chaos/NaN/null-component tick dereferences at the root, and enable live payload hot-reload without kicking players.
- **Predicted gain:** Near-zero unrecoverable crash loops, instant root-cause crash RVA telemetry without PDBs, and **~1–2 s** hot-swap patching vs **135.5 s** cold restarts.

---

## 5. Experiment Ledger

| Run ID | Change | Cold Boot | WorkingSet / Private | Idle CPU (1-core %) | Tick Pacing (avg / p50 / p95) | SaveWorld | Status | Commit |
| --- | --- | ---: | ---: | ---: | ---: | ---: | --- | --- |
| `2026-12-08T20-21-14-255Z` | **Stock Baseline** (`TheIsland_WP`, 0 players, BuildID `27074209`, ARK `98.28`) | **`135.52 s`** (`Full Startup` `29.34 s` + `106.0 s` pop) | **`9.98 GB`** (`10.46 GB` pk) / **`10.22 GB`** (`131,732` VM regions) | **`35.73%`** (`GameThread` `33.91%`) | **`38.90 ms`** (`25.71 FPS`) / `36.10 ms` / **`60.88 ms`** (7s `460 ms` stalls) | **`387.1 ms`** (`62.57 MB` SQLite, `60,405` rows) | Baseline | Initial |
