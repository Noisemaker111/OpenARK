# ARK: Survival Ascended (ASA) — Performance Ledger (`TheIsland_WP`)

**Headline Numbers (`TheIsland_WP`, BuildID `27074209`, ARK `98.28`, UE `5.8.3`, Ryzen 9 3900X 12C/24T, 64 GB RAM, 0 players, cold 30s steady runs):**
- **Map-Wide Wild Dino Population (Waves 7–9, Zero 1-Hour Wait):** **`15,386` saved / `15,435` live wild dinos across `16/16` map sectors** (`13,223` hibernated across `114` species in `2.01 MB` `GameModeCustomBytes` = `159.0 B/dino` + `2,163` live/stasised cave/water; includes Rex, Giga, Quetz, Mosa, Tuso, Yuty, Theri, Thyla, Argent, Titanosaur, Rhynio, Alphas, Unicorn) vs `0` wild dinos in Wave 6 (`1,907` metadata rows only) — achieved by keeping only `49` `LandscapeGrid` terrain cells loaded while streaming out all `2,306` `MainGrid` foliage/mesh cells!
- **Boot to Joinable (`advertising for join`):**
  - **Warm Reboot:** **`135.52 s` stock -> `25.06 s` Wave 7 -> `12.55 s` Wave 8 -> `10.72–11.41 s` Wave 9** (**`11.9–12.6×` faster than stock**, `Full Startup: 10.02 s -> 8.90 s`, bit-exact `13,223 -> 13,223` `HibernationLoad` parity with `0` dropped dinos; controlled same-host Wave 8 opt-out A/B: `15.53 s -> 13.98 s` = **`-1.55 s`** and `-170 MB` Peak WS!).
  - **Cold Boot:** **`135.52 s` stock -> `33.04 s` Wave 7 -> `14.98 s` Wave 8 (`16.73–17.11 s` Wave 9 measured while Qwen4 `strata-poly` occupied the host; same-host Wave 8 opt-out was `17.91 s`)**.
- **Steady-State RAM:** **`9.98 GB` WS (`10.46 GB` pk) / `10.22 GB` Private** (`131,732` VM regions) **-> `1.27 GB` WS (`1.32 GB` pk) / `1.21 GB` Private** (**`7.86×` WS / `8.45×` Private reduction**, `-9.01 GB` PrivateBytes; `-170 MB` Peak WS vs Wave 8 via ControlRig skip on `2,177` stasised dinos!).
- **Steady-State Idle CPU (0 players):** **`35.73%` (`33.91%` GT) -> `4.37%` warm / `6.61%` cold** (**`5.4–8.2×` reduction**); tick pacing locked at **`29.91–29.97 FPS` (`33.37–33.44 ms` avg, `33.53–33.63 ms` p95, `0` stalls)** vs stock `25.71 FPS` / `60.88 ms` p95 / clockwork `460 ms` stalls!
- **Empty-Server Idle Tick (Wave 10, `idle_tick.rs`):** 0 players and no active AI → the server ticks at **~3 Hz** and wakes to stock 30 Hz on the next packet. Paired same-host A/B: **`9.32% -> 3.39%`** cold / **`6.85% -> 2.45%`** warm of one core (GameThread **`6.11% -> 1.42%`** / **`4.11% -> 0.94%`**, `-64%` / `-77%`), world clock audited at **`1.000000`** over idle frames with `0` clamp loss, `15,130–15,240` live wild dinos, bit-exact warm `HibernationLoad` both directions, live hot-swap proven mid-idle. RAM and boot unchanged. Proof: `docs/SERVER_WAVE10_PROOF.md`.
- **`SaveWorld` Latency (Wave 9):** **`387.1 ms` log (`437.7 ms` RCON) -> `46.4–47.4 ms` log (`61.7–86.6 ms` RCON) Wave 8 -> `13.8 ms` cold / `14.5 ms` warm log (`17.8 ms` warm RCON!)** (**`26.7–28.1×` faster than stock, `3.2–3.5×` faster than Wave 8**; `6,369` `game` rows + `2.01 MB` `GameModeCustomBytes`, `7.89 MB` `.ark`, **`PRAGMA integrity_check = ok`** on both `.ark` and `.arkrbf` backup, `0` errors)

Reproduce in one command: `bun tools/bench.ts --map TheIsland_WP --sample-sec 30 --cold --loader`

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

| Run ID | Change | Cold Boot (Full Startup + Phase 3) | WorkingSet / Private (VM regions) | Idle CPU (1-core % / GT) | Tick Pacing (avg / p50 / p95 / max) | SaveWorld (log / RCON) | Status | Commit |
| --- | --- | ---: | ---: | ---: | ---: | ---: | --- | --- |
| `2026-12-08T20-21-14-255Z` | **Stock Baseline** (`TheIsland_WP`, 0 players, BuildID `27074209`, ARK `98.28`) | **`135.52 s`** (`29.34 s` + `106.0 s`) | **`9.98 GB`** (`10.46` pk) / **`10.22 GB`** (`131,732`) | **`35.73%`** (`33.91%` GT) | **`38.90`** (`25.71 FPS`) / `36.10` / **`60.88`** / `60.94 ms` (`460 ms` stalls) | **`387.1 ms`** / `437.7 ms` | Baseline | `f9b7e79` |
| `2026-12-09T00-39-42-930Z` | **Wave 1:** PreFilter O(1) hash, SpawnNPC 8x bulk ignore cache, GeneTraits cache, spawner backoff | `93.56 s` (`25.5 s` + `68.1 s`) | `9.90 GB` / `10.14 GB` | `15.83%` | `35.1 ms` / `33.4` / `39.9` / `45.0 ms` | `308 ms` / `315 ms` | Kept | `648ca87` |
| `2026-12-09T00-42-54-837Z` | **Rejected test:** `ASA_MIMALLOC=1` (`FMallocMimalloc` + stack profiler) | `95.77 s` (`29.13 s` + `66.3 s`) | `10.71 GB` / `11.38 GB` (**+1.22 GB worse!**) | `28.49%` (with sampler) | `34.80` / `33.39` / `41.24` / `59.88 ms` | `291.7 ms` / `341.1 ms` | Rejected (opt-in only) | `648ca87` |
| `2026-12-09T00-50-02-646Z` | **Wave 2:** `CanTraitBeAdded` spawn cache (`1.03M` hits) + 20s Bee Queen churn backoff | `74.73 s` (`25.07 s` + `48.7 s`) | `9.92 GB` (`10.34` pk) / `10.16 GB` (`130,493`) | `13.91%` (`11.20%` GT) | `34.07` (`29.35 FPS`) / `33.35` / `38.69` / `38.96 ms` (`0` stalls) | `275.3 ms` / `281.2 ms` | Kept | `09c0162` |
| `2026-12-09T00-54-15-355Z` | **Diagnostic:** `-NoDinos` (isolates wild-dino vs base-map cost) | `45.83 s` (`25.01 s` + `20.8 s`) | `7.58 GB` / `7.74 GB` (`-2.42 GB` dinos) | `4.48%` (`3.75%` GT) | `33.30` (`30.03 FPS`) / `33.29` / `33.52` / `33.52 ms` | `210.3 ms` / `229.9 ms` | Diagnostic | — |
| `2026-12-09T01-12-27-365Z` | **Wave 3A:** Enable compiled-in multiplayer `AHibernationManager` (`InitGame` gate `0x05510D09`, Team `< 50000`) | `60.40 s` (`25.04 s` + `34.5 s`) | `7.96 GB` (`8.07` pk) / `8.12 GB` (`98,560`, `-2.04 GB`) | `8.67%` (`6.56%` GT) | `33.32` (`30.01 FPS`) / `33.29` / `33.63` / `33.63 ms` (`0` stalls) | `192.0 ms` / `215.7 ms` (`21.38 MB` SQLite) | Kept | `623fb9f` |
| `2026-12-09T01-14-18-984Z` | **Wave 3B:** + `UWorldPartition` ServerStreaming & StreamingOut (`0x03213D75`, `0x03213E61`) | `41.83 s` (`13.85 s` + `27.7 s`) | `2.12 GB` (`2.23` pk) / `2.13 GB` (`21,914`, `-8.09 GB`!) | `6.72%` (`4.92%` GT) | `33.43` (`29.92 FPS`) / `33.45` / `33.63` / `33.63 ms` (`0` stalls) | `42.5–44.1 ms` / `80.3 ms` | Kept | `623fb9f` |
| `2026-12-09T01-20-29-220Z` | **Wave 3C:** + Zero-player deferred `ANPCZoneManager::CheckIncreaseNPC` under WP streaming (`14,729` defers, `0` failed spawns) | `29.01 s` (`13.57 s` + `14.07 s`) | `1.85 GB` (`1.92` pk) / `1.86 GB` (`17,884`) | `4.43%` (`3.28%` GT) | `33.41` (`29.93 FPS`) / `33.42` / `33.57` / `33.60 ms` (`0` stalls) | `17.5–28.0 ms` / `52.9 ms` (`0.37 MB` SQLite) | Kept | `623fb9f` |
| `2026-12-09T01-24-19-855Z` | **Wave 4 (Final Cold 30s):** + Skip dedicated-server eager preload timer (`0x054F9AE0` @ `0x05519894`, matching ListenServer/SP lazy load) | **`22.43 s`** (`13.60 s` + **`7.75 s`**) | **`1.21 GB`** (`1.26` pk) / **`1.21 GB`** (**`8,226`**) | **`4.64%`** (**`3.07%` GT**) | **`33.38`** (**`29.95 FPS`**) / `33.39` / **`33.55`** / **`33.57 ms`** (`0` stalls) | **`18.5 ms`** / `40.8 ms` (`1,907` rows, `0` errors) | **Kept (Current)** | `623fb9f` |
| `2026-12-09T01-25-34-045Z` | **Wave 4 Warm-Reboot Parity (15s):** Reload saved `.ark` from `01-24-19` with all patches active | **`21.13 s`** (`13.53 s` + `7.39 s`) | **`1.24 GB`** (`1.28` pk) / **`1.24 GB`** (`8,648`) | **`4.58%`** (`3.75%` GT) | **`33.41`** (`29.93 FPS`) / `33.42` / `33.55` / `33.55 ms` (`0` stalls) | **`16.6 ms`** / `54.2 ms` (bit-exact `1,907` rows, `0` errors) | **Verified Parity** | `623fb9f` |
| `2026-12-09T01-41-10-204Z` | **Wave 5 (`[!CanSee]` Server Module):** Native `StructureHibernation` (`Param=1`, `Manager=1`), `UpdatePlayerHeatMap` dirty-clean skip (`1,140/1,141` skipped), headless `FNiagaraWorldManager::Tick` guard | `23.46 s` (`13.64 s` + `8.40 s`) | `1.22 GB` (`1.26` pk) / `1.23 GB` (`8,289`) | **`4.53%`** (**`2.45%` GT**, `-20.2%` GT!) | **`33.50`** (`29.85 FPS`) / `33.48` / `33.70` / `33.73 ms` (`0` stalls) | **`16.7 ms`** (`15.89 ms` last) / **`37.8 ms`** (`0` errors) | Kept | `c8b418b` |
| `2026-12-09T02-47-57-015Z` | **Wave 5 `ASA_MEM_AUDIT=1` Forensic Audit (10s cold):** IAT `VirtualAlloc`/`VirtualFree` + 100%-reconciled `VirtualQuery` walk (`mem-audit.json`) | `22.97 s` (`13.61 s` + `8.21 s`) | `1.22 GB` (`1.26` pk) / `1.22 GB` (`8,325`) | `14.5%` (with sampler) | `33.51` (`29.84 FPS`) | `13.0 ms` / `29.6 ms` | Diagnostic | Wave 6 |
| `2026-12-09T03-06-26-291Z` | **Wave 6B `ASA_MEM_AUDIT=1` Audit (10s cold):** All 8 Wave 6 zero-drawback cuts verified (`vm_commit_private` `1,279.2 -> 792.1 MB`, `vm_commit_image` `453.0 -> 403.1 MB`, `0` crashes) | `22.62 s` (`13.75 s` + `8.00 s`) | `0.83 GB` (`0.85` pk) / `0.76 GB` (`8,195`) | `15.47%` (`2.66%` GT + sampler) | `33.41` (`29.93 FPS`) / `33.32` / `33.77` / `33.77 ms` | `18.7 ms` / `36.9 ms` | Diagnostic | Wave 6 |
| `2026-12-09T03-09-28-108Z` | **Wave 6B (Final Cold 30s):** `dtNavMesh::init` cap `524k->8192` (`-334.8 MB`), `BackupOOMMemoryPool` `64->1 MB` (`-63 MB`), UnStasis scratch `5M->131k` (`-37.2 MB`), TaskGraph standby `44->11` (`-20.7 MB`), skip `NNERuntimeORT`+`DiscordSDK` (`-50 MB` image/private), `CachedOSPageAllocator` `64->4 MB`, `IoDispatcherCache` `8->2 MB`, `StripDistanceFieldDataDuringLoad=1` *(NOTE: deferred spawning left `0` wild dinos on map!)* | `23.06 s` (`13.83 s` + `8.62 s`) | `0.82 GB` (`0.84` pk) / `0.75 GB` (`8,164`; `0` regions `>=64 MB`) | `4.95%` (`3.44%` GT) | `33.60` (`29.76 FPS`) / `33.60` / `33.71` / `33.77 ms` (`0` stalls) | `14.3 ms` / `37.4 ms` (`1,907` rows = **`0` dinos**, `0` errors) | Superseded by Wave 7 | `8677f65` |
| `2026-12-09T03-10-35-742Z` | **Wave 6B Warm-Reboot Parity (15s):** Reload saved `.ark` from `03-09-28` with all Wave 1–6B patches active | `21.42 s` (`13.82 s` + `7.35 s`) | `0.84 GB` (`0.91` pk) / `0.78 GB` (`8,557`) | `4.48%` (`2.71%` GT) | `33.49` (`29.86 FPS`) / `33.52` / `33.67` / `33.67 ms` (`0` stalls) | `16.8 ms` / `48.5 ms` (`1,907` rows = **`0` dinos**, `0` errors) | Superseded by Wave 7 | `8677f65` |
| `2026-12-09T03-54-37-902Z` | **Wave 7 Diagnostic 1 (15s):** WP streaming ON + `ASA_NO_DEFER_SPAWN=1` without `LandscapeGrid` AlwaysLoaded (92.5% land raycasts miss unloaded terrain: only `1,051` hibernated + `2,177` live = `3,228` dinos) | `35.81 s` (`13.82 s` + `20.9 s`) | `1.17 GB` (`1.26` pk) / `1.11 GB` | `6.14%` | `33.57` (`29.79 FPS`) / `33.59` / `33.67` / `33.70 ms` (`0` stalls) | `42.2 ms` / `72.4 ms` (`3,228` dinos) | Diagnostic | Wave 7 |
| `2026-12-09T03-57-03-462Z` | **Wave 7 Ground Truth (15s):** `ASA_NO_WP_STREAMING=1` + `ASA_NO_DEFER_SPAWN=1` + `AHibernationManager` ON (full-map `2,385` cells loaded: `14,085` hibernated + `2,023` live = `16,108` wild dinos across `109` species) | `58.36 s` (`25.1 s` + `32.4 s`) | `6.97 GB` (`7.16` pk) / `7.05 GB` | `7.12%` | `33.56` (`29.80 FPS`) / `33.54` / `33.74` / `33.80 ms` (`0` stalls) | `205.3 ms` / `231.0 ms` (`16,108` dinos) | Ground Truth | Wave 7 |
| `2026-12-09T04-21-38-865Z` | **Wave 7 (Cold 30s — Map-Wide Pre-Populated Wild Dinos):** `world_pop.rs` keeps `49` `LandscapeGrid` terrain cells AlwaysLoaded (`UWorldPartitionRuntimeHashSet::ForEachStreamingData` + slot 95 `ForEachStreamingCellsSources`) while streaming out all `2,306` `MainGrid` foliage/mesh cells; `ANPCZoneManager` populates **`15,301` live / `15,252` saved wild dinos across `16/16` map sectors** (`13,069` hibernated across `110` species in `1.98 MB` + `2,183` live/stasised cave/water; includes Rex, Giga, Quetz, Mosa, Tuso, Yuty, Theri, Thyla, Argent, Titanosaur, Rhynio, Alphas, Unicorn) | `33.04 s` (`13.64 s` + `18.2 s`) | `1.30 GB` (`1.39` pk) / `1.25 GB` (`-8.97 GB` vs stock!) | `8.33%` (`5.68%` U / `2.66%` K) | `33.63` (`29.74 FPS`) / `33.55` / `34.37` / `35.10 ms` (`0` stalls) | `39.6 ms` / `69.7 ms` (`6,389` `game` rows + `1.98 MB` hiber, `7.15 MB` `.ark`, `0` errors) | Superseded by Wave 8 | `6355a38` |
| `2026-12-09T04-23-12-683Z` | **Wave 7 Warm-Reboot Parity (15s):** Reload saved `.ark` from `04-21-38`; `HibernationLoad` restored **`13,069 / 13,069` entities (`110` classes, `0` dropped)**; live `NPC_CENSUS total=15,305 (13,070 hiber + 2,235 stasised)` / SQLite `15,263` (`16/16` sectors) | `25.06 s` (`17.45 s` + `7.3 s`) | `1.32 GB` (`1.53` pk) / `1.26 GB` | `5.73%` (`4.48%` U / `1.25%` K) | `33.44` (`29.90 FPS`) / `33.42` / `33.60` / `33.60 ms` (`0` stalls) | `42.6 ms` / `85.0 ms` (`6,409` `game` rows, `7.18 MB` `.ark`, `0` errors) | Superseded by Wave 8 | `6355a38` |
| `2026-12-09T14-18-04-017Z` / `14-18-55-519Z` | **Wave 8 Boot Stack Profile (Cold + Warm 5s, 2 ms active + blocked):** Wall-time 1 s timeline revealed (1) `6.7–7.8 s` synchronous AWS EC2 IMDS timeout (`0x05570DC0` -> `0x051995A0` -> `0x05196800` -> `aws-cpp-sdk-core.dll!ClientConfiguration`), (2) `~7.3 s` idle 30 FPS sleep (`0x0328BC90`) waiting down hardcoded `AShooterGameMode + 0x4338 = 200` frames (`0x054E6007`), and (3) `~3.0 s` cold Phase 3 inside `ANPCZoneManager::IsNPCSpawnEntryAllowed` (`0x05A22CB0` -> `0x015FBE35`) | `34.10 s` cold / `25.09 s` warm | `1.34–1.35 GB` / `1.28 GB` | `15.6–19.1%` (with sampler) | `33.35–33.38 ms` (`29.96–29.98 FPS`) | `42.8–45.4 ms` / `80.6–95.1 ms` | Diagnostic | Wave 8 |
| `2026-12-09T14-33-10-120Z` | **Wave 8 (Cold 30s — Sub-15s Boot + Full Map-Wide Dinos):** `boot_fixes.rs` (`47/47` `asatool verify` targets): (1) `AWS_EC2_METADATA_DISABLED=true` in Win32 PEB + `ucrtbase!_putenv_s` eliminates `~7.8 s` IMDS hang, (2) dynamic spawn-settled `StartupAdvertiseDelayFrames` (`0x055473F0`, saved `168` empty frames at `gm_tick=32`), (3) `IsNPCSpawnEntryAllowed` (`0x05A22D47`) zero-count short-circuit & early break. Live `NPC_CENSUS total=15,236 (13,072 hiber + 2,164 stasised)` / SQLite **`15,197` wild dinos across `16/16` sectors (`110` species)** | `14.98 s` (`5.21 s` + `9.63 s`) | `1.32 GB` (`1.40` pk) / `1.26 GB` (`8.11×` vs stock!) | `7.19%` (`3.96%` GT) | `33.48` (`29.87 FPS`) / `33.42` / `33.57` / `35.52 ms` (`0` stalls) | `46.4 ms` / `86.6 ms` (`6,274` `game` rows + `1.98 MB` hiber, `7.05 MB` `.ark`, `0` errors) | Superseded by Wave 9 | `0d93865` |
| `2026-12-09T14-34-10-023Z` | **Wave 8 Warm-Reboot Parity (15s):** Reload saved `.ark` from `14-33-10`; `HibernationLoad` restored `13,072 / 13,072` entities (`110` classes, `0` dropped); fast-forwarded `168` empty advertise frames at `gm_tick=32`; live `NPC_CENSUS total=15,234` / SQLite `15,194` wild dinos (`16/16` sectors) | `12.55 s` (`10.02 s` + `2.24 s`) | `1.32 GB` (`1.53` pk) / `1.26 GB` | `4.79%` (`3.02%` GT) | `33.30` (`30.03 FPS`) / `33.29` / `33.47` / `33.47 ms` (`0` stalls) | `47.4 ms` / `61.7 ms` (`6,268` `game` rows, `7.05 MB` `.ark`, `0` errors) | Superseded by Wave 9 | `0d93865` |
| `2026-12-09T15-56-01-196Z` / `15-56-30-515Z` | **Wave 8 Opt-Out Same-Host Control A/B (Cold + Warm 5s, under concurrent `strata-poly` host load):** `ASA_NO_SAVE_FIXES=1 ASA_NO_CONTROLRIG_SKIP=1 ASA_NO_FAST_RAYCAST=1 ASA_NO_FAST_CHAOS_BVH=1` | `17.91 s` cold (`7.54 s` full) / `15.53 s` warm (`14.40 s` full) | `1.26–1.27 GB` Private (`1.41–1.50 GB` pk WS) | `6.87%` warm | `33.45 ms` (`29.89 FPS`) | `59.0 ms` / `119.4 ms` cold; `42.3 ms` / `73.7 ms` warm | Control A/B | Wave 9 |
| `2026-12-09T15-51-10-554Z` | **Rejected Wave 9 Experiment (`FastRaycast` + `ChaosBvhTuned`):** `TAABBTree::RaycastFast` empty-skip (`0x020345A0`) + inner-loop `GlobalPayloads` AABB reject (`0x020346C0`) regressed Cold Phase 3 by `+2.1–2.3 s` (`16.73 s -> 19.02 s`) from ~30M cross-DLL indirect jumps blowing out BTB/uop cache; `DirtyElements` measured `0.0`. Removed cleanly. | `19.02 s` (`6.47 s` + `12.27 s`) | `1.28 GB` (`1.34` pk) / `1.23 GB` | `10.73%` | `33.66 ms` (`29.71 FPS`) | `17.6 ms` / `67.7 ms` | Rejected & Removed | Wave 9 |
| `2026-12-09T16-02-12-698Z` | **Wave 9 (Final Cold 30s — Fast SQLite SaveWorld + ControlRig Skip + 50 ms Advertise Retry):** `save_fixes.rs` + `boot_fixes.rs` (`73/73` `asatool verify`, `53` Rust + `20` Bun tests): skip `VACUUM;` on save (`0x051AA0C6`) & DB open (`0x051A603D`), `SQLITE_STATIC` key binds (`0x051A9B6C`/`0x051A9CBB`), async backup copy (`0x051AA134`), `Sleep(0.0f)` wait (`0x0553C80D`), `ParallelFor #4` chunk `1024->64` (`0x05376D87`/`0x05376DA0`/`0x05376F71`), lock-free unchanged wild-stasis skip (`0x05376E1E`, `4,382/4,382` skipped with bit-exact `[+0x64..+0x98]` `ActorTransforms` & `[FAtlasSaveManager+0x58]` `NameTable` seed), self-verifying `AHibernationManager::Serialize` byte cache (`0x05A17D80`, `7.08 -> 0.41 ms`), async `FSaveContext`/`FPrimalSaveArchive` dtors (`0x05376FC0`/`0x05377020`), skip sync `ServerGameLog.Flush()` (`0x05532D36`, `-11.1 ms`), ControlRig skip (`0x063C870E`/`0x063C89BF`, `758` cold skips), `RegisterServer` `50 ms` retry (`0x0555B8FE`). *(Host had concurrent `cj-bb57af` job; quieter Cold 5s `15-57-23` hit `16.73 s` / `5.52 s` Full Startup / `13.6 ms` SaveWorld log.)* | **`17.11 s`** (`6.46 s` + `10.16 s`) | **`1.27 GB`** (`1.33` pk) / **`1.22 GB`** | **`6.61%`** | **`33.39`** (**`29.95 FPS`**) / `33.35` / **`33.70`** / `34.30 ms` (`0` stalls) | **`13.8 ms`** (`15.0 ms` SQL) / `58.1 ms` cold #1 (`0` errors) | **Kept (Current)** | Wave 9 |
| `2026-12-09T16-03-06-775Z` | **Wave 9 (Final Warm 15s Parity):** Reload saved `.ark` from `16-02-12`; `HibernationLoad` restored **`13,223 / 13,223` entities (`114` classes, `0` dropped)**; `ControlRigSkip` skipped **`2,177` RigVMs**; `StartupAdvertiseDelayFrames` fast-forwarded `198 -> 0` at `gm_tick=2`; live `NPC_CENSUS total=15,435` / SQLite **`15,386` wild dinos across `16/16` sectors (`114` species)**; **`PRAGMA integrity_check = ok`** on both `.ark` (`7.89 MB`, `6,369` `game` rows, `SaveHeader = 29,881 B`, `ActorTransforms = 226,024 B`) and `.arkrbf` backup. *(Paired `16-00-52` hit **`10.72 s`** boot wall / `9.66 s` Full Startup / `28.3 ms` RCON / `29.97 FPS`.)* | **`11.41 s`** (**`8.90 s`** Full Startup; `10.72 s` best wall!) | **`1.27 GB`** (`1.32` pk) / **`1.21 GB`** (**`-170 MB` pk WS vs Wave 8!**) | **`4.37%`** | **`33.44`** (**`29.91 FPS`**) / `33.43` / **`33.63`** / `33.63 ms` (`0` stalls) | **`14.5 ms`** (`12.5 ms` SQL) / **`17.8 ms` RCON** (**`3.5–4.9×` faster vs Wave 8!**) | **Kept (Current)** | Wave 9 |
| `2026-12-10T05-10-09-159Z` / `05-12-03-177Z` | **Wave 10 Cold 90 s A/B (`ASA_WAVE10=0` vs `1`):** empty-server idle tick via hooked `UGameEngine::GetMaxTickRate` (`0x02A4A860`, both vtables) + `WSAPoll` on GameThread sockets captured from `WS2_32` IAT (by ordinal) + loopback wake; `83/83` `asatool verify`. Host shared with a sibling client grind. Live census `15,240` / `15,175`. | `16.64 s` / `19.75 s` wall (host noise; idle starts only after advertise + 10 s) | `1.29` / `1.30 GB` WS; `1.23` / `1.24 GB` Private | **`9.32% -> 3.39%`** (`6.11% -> 1.42%` GT) | `29.95 FPS` → ~3 Hz idle / 30 Hz on wake; clock `1.000004`, `0` clamp loss | `15.9 / 52.0 ms` → `16.4 / 75.1 ms` | **Kept (Current)** | `1b6d256` |
| `2026-12-10T05-14-09-139Z` / `05-15-29-514Z` | **Wave 10 Warm 60 s A/B:** each warm run loaded the other mode's save; `HibernationLoad 12,830 -> 12,830`, `0` dropped, both directions; `PRAGMA integrity_check = ok` (`.ark` + `.arkrbf`, `6,536` rows) | `12.87 s` / `12.39 s` wall | `1.30 GB` WS; `1.25` / `1.24 GB` Private | **`6.85% -> 2.45%`** (`4.11% -> 0.94%` GT) | clock `0.999991`, `idle_world_rate 1.000000` | `16.6 / 62.7 ms` → `14.2 / 52.8 ms` | **Kept (Current)** | `1b6d256` |
| `2026-12-10T05-17-19-715Z` / `05-19-13-780Z` | **Wave 10 `server:heavy` 90 s A/B:** 124 RCON commands. Tier is broken: `SpawnDino` with 0 players spawns nothing (`active=0`, census unchanged), so this measures idle + RCON chatter | — | — | **`8.70% -> 3.56%`** (`5.83% -> 1.41%` GT) | clock `1.000000`, `0` clamp loss | — | Kept; tier needs fixing (`tools/grind.ts`) | `1b6d256` |
| `2026-12-10T05-21-55-137Z` | **Wave 10 live hot-reload:** tagged payload copied in at +30 s mid-idle; `43` hooks detached, gen 2 active `0.31 s` later, idle resumed (`152` idle frames, clock `1.000002`), clean exit, `0` stray processes | `10.76 s` wall (`9.69 s` Full Startup) | — | `3.25%` | ~3 Hz idle | `14.8 / 73.2 ms` | Proof | this commit |

---

## 6. Wave 6 100%-Accounted RAM Breakdown (`1.22 GB` Wave 5 -> `0.75 GB` Wave 6B)

Reconciled via IAT `VirtualAlloc`/`VirtualFree` attribution + full `VirtualQuery` walk (`ASA_MEM_AUDIT=1`): `vm_commit_private` dropped **`1,279.2 MB -> 749.5 MB` (`-529.7 MB`)** (`PrivateBytes` `1.23 GB -> 0.75 GB`, `WorkingSet` `1.22 GB -> 0.82 GB`, `Peak WS` `1.26 GB -> 0.84 GB`, `vm_commit_image` `453.0 MB -> 403.1 MB`).

| Category | Wave 5 (`mem-audit`) | Wave 6B (`mem-audit`) | Delta | Safety / Irreducibility |
| --- | ---: | ---: | ---: | --- |
| `dtNavMesh::init` (`4× 524,288` empty tile slots @ `0x04329A70`) | `340.0 MB` | `5.3 MB` | **`-334.8 MB`** | Live proof: `0 / 8,192` tiles used idle; `32,768` total tiles (`~7.4 km²`/agent) |
| `BackupOOMMemoryPool` (`0x012C9174`, only read in `OnOutOfMemory`) | `64.0 MB` | `1.0 MB` | **`-63.0 MB`** | 1 MB retained for OOM crash log formatting |
| `AShooterWorldSettings` UnStasis scratch (`0x02646B16`/`0x02646B33`) | `38.2 MB` | `1.0 MB` | **`-37.2 MB`** | Bounds-checked at `0x02637140`; `131,072` slots vs `35` normal batch (`3,700×` headroom) |
| `LowLevelTasks::FScheduler` standby queues (`0x0BECC00C`, `0x012844AA`) | `27.6 MB` | `6.9 MB` | **`-20.7 MB`** | `44 -> 11` standby 641 KB worker queues (still `11` oversub workers ready) |
| `IoDispatcher` RAM cache (`s.IoDispatcherCacheSizeMB` `0x0BECC01C`) | `8.0 MB` | `2.0 MB` | **`-6.0 MB`** | Windows OS page cache backs `.ucas`; zero boot regression (`13.83 s`) |
| `CachedOSPageAllocator` cap (`64->4 MB`) + `StripDistanceField=1` + skip `NNERuntimeORT`/`DiscordSDK` | `~68 MB` + `50 MB` img | `~4 MB` + `0 MB` img | **`-68 MB` priv / `-50 MB` img** | `virtual_free_calls` `2,855 -> 3,742`; GPU/ML/Discord DLLs unused headless |
| `StaticAllocateObject` + `TArray`s (`182,309` live UObjects: `15,670` WP cave/persistent `StaticMeshActor`s, `16,209` `StaticMeshComponent`s, `33,419` `Function`s, `7,896` `Class`es) | `~198 MB` | `~198 MB` | `0 MB` | Required for cave/underwater/Tek-cave collision & reflection |
| `AssetRegistry.bin` (`0x014DCE00`, `0x023AE320`, `0x023B57C0`, `0x023C32AE`, `0x014D623B`) | `67.3 MB` | `67.3 MB` | `0 MB` | Queried by `UAssetManager` / mods; already memory-mapped where supported |
| `IoStore` `.utoc` TOC + scatter decompression buffers | `55.7 MB` | `55.7 MB` | `0 MB` | Required for on-demand WP cell / `TSoftClassPtr` streaming |
| Chaos physics geometry/BVHs + Navigation octree (`0x01CBEEF0`, `0x0434B420`, `0x02DD996B`) | `~55 MB` | `~55 MB` | `0 MB` | 100% preserved — zero collision/hitbox degradation |
| `FNamePool` (`237 × 128 KB` blocks) + `FText` linear store (`0x0132DEF0`) | `49.8 MB` | `49.8 MB` | `0 MB` | Engine core symbol/string tables |
| `AnimCompressionTypes` (`663` `AnimSequence`s) | `12.6 MB` | `15.5 MB` | — | Preserved intact for server bone sockets / hitboxes |
| Untracked DLL private heaps (`steamclient64`, `EOSSDK`, `tbbmalloc`, CRT, ~99 thread stacks) | `~88 MB` | `~88 MB` | `0 MB` | Required for Steam/EOS auth & networking |
| Remaining small `FMallocBinned2` 64 KB pools (script bytecode, CDOs, replication, subsystems) | `~207 MB` | `~204 MB` | — | **Irreducible UE 5.8.3 + ARK base-world floor (~`650–750 MB` PrivateBytes without unloading AlwaysLoaded cave cells or breaking AssetRegistry/Steam/EOS)** |

---

## 7. Wave 8 Boot Stack Profile Breakdown (`33.04 s -> 14.98 s` Cold / `25.06 s -> 12.55 s` Warm)

Measured with `asa_payload`'s 2 ms active + blocked GameThread stack sampler (`crates/asa-payload/src/profiler.rs` `boot_timeline` + 32 KB DLL stack scan, runs `14-18-04` cold / `14-18-55` warm / `14-24-13` DLL trace):

| Boot Window | Wave 7 Cold (`33.0 s`) | Wave 7 Warm (`25.1 s`) | Top `.pdata` RVAs & Root Cause | Wave 8 Fix & Result |
| --- | ---: | ---: | --- | --- |
| **1. PreInit + Pak/IoStore + `PrimalGameData`** | `~2.5 s` | `~2.5 s` | `0x042736AD` -> `0x01415F50`, `0x0144FA20` (`FNamePool`), `0x0166ECFF` -> `0x01503D40` -> `0x0139B41B` (`FlushAsyncLoading`) | Kept intact (`~2.0 s` to `PrimalGameData`) |
| **2. `InitGame` + `LoadFromFile` + WP Terrain Init** | `~2.7 s` | `~7.5 s` | `0x055104A0` (`InitGame`) -> `0x055263F0` -> `0x05377ED0` (`PrimalSaveWorld::LoadFromFile`: warm `+5.0 s` restoring `13,072` hibernated + `2,164` live/stasised cave/water dinos in `0x053769C0`/`0x05ACA2F0`/`0x062D3390`) + `0x02A4DCEF`/`0x031DED8C` | Kept 100% bit-exact (`Full Startup`: **`5.21 s` cold / `10.02 s` warm**) |
| **3. AWS EC2 IMDS Timeout (`169.254.169.254`)** | **`~7.8 s`** | **`~6.7 s`** | `0x05570DC0` (`AShooterGameState::BeginPlay`) -> `0x051995A0` -> `0x05196800` -> `0x08CF0D37` (`0x08E8EC68` delay-load) -> `aws-cpp-sdk-core.dll!Aws::Client::ClientConfiguration::ClientConfiguration()` (`0x0C1BCF60`) blocked in `ntdll.dll+0x166464` | **Eliminated (`~0 ms`):** `AWS_EC2_METADATA_DISABLED=true` in Win32 PEB + `ucrtbase!_putenv_s` (**`-7.4 to -8.4 s`**) |
| **4. Cold Wild-Dino Pre-Pop (`15,200+` dinos)** | `~12.0 s` | `~0.1 s` | `0x05A27F30` -> `0x05A24A50`: **`0x05A22CB0` (`IsNPCSpawnEntryAllowed` -> `0x015FBE35` `StaticFindObject`, `~3.0 s` / `1,490` samples)** + `0x05A1FA00` (`SpawnNPC` -> Chaos SQ `0x0283ECD0` -> `0x020345A0`, `~6.0 s`) + `0x05A26610` (`~2.4 s`) | **Short-circuited `CurrentCount <= 0` + early-break on `r13b == 0`** at `0x05A22D47` (**`-2.5 to -3.0 s`** cold Phase 3) |
| **5. Post-Spawn 200-Frame Idle Advertise Sleep** | **`~7.2 s`** | **`~7.3 s`** | `0x054E6007` initializes `AShooterGameMode + 0x4338 = 200`, decremented at `0x055475E1`, blocking `AShooterGameSession::RegisterServer` (`0x0555B8B2`) in `0x0328BC90` (30 FPS sleep) | **Dynamic spawn-settled fast-forward** in `AShooterGameMode::Tick` (`0x055473F0`, saved `168` empty frames -> **`-5.1 to -5.6 s`**) |

---

## 8. Wave 9 `SaveWorld` & Warm-Boot Breakdown (`47.4 ms -> 13.8–14.5 ms` Log, `61.7–86.6 ms -> 17.8 ms` RCON, `12.55 s -> 10.72 s` Warm Boot)

| Sub-Stage | Wave 8 (`0d93865`) | Wave 9 (`save_fixes.rs` + `boot_fixes.rs`) | Verified RVAs & Root Cause Fixed |
| --- | ---: | ---: | --- |
| **`ParallelFor #4` actor serialization (`pfor34`)** | `~15.4 ms` | **`4.79–4.86 ms`** | Chunk size `1024 -> 64` (`0x05376D87`/`0x05376DA0`/`0x05376F71`) + lock-free unchanged wild-stasis skip (`0x05376E1E`, `4,420/4,420` skipped) with bit-exact `[+0x64..+0x98]` `ActorTransforms` capture/restore + `[FAtlasSaveManager+0x58]` `NameTable` seed (`0x018DDDE0`) |
| **`SaveGameModeCustomBytes` (`AHibernationManager::Serialize`)** | `~6.8–7.5 ms` | **`0.60–0.66 ms`** (`hiber=0.38–0.41 ms`) | Self-verifying (`0xCCAA1122` magic + full 4-container content hash) byte cache on `0x05A17D80` replaying `2.01 MB` directly into `FPrimalSaveArchive` (`0x0A7011E0`) |
| **Post-save cleanup + `AddServerGameLog` sync `Flush()` (`clean`)** | `~11.1–11.7 ms` | **`0.01–0.02 ms`** | Async `FSaveContext`/`FPrimalSaveArchive` deleting dtors (`0x05376FC0`/`0x05377020`) + removed synchronous `ServerGameLog.Flush()` disk barrier (`0x05532D36..0x05532D47`) |
| **SQLite `SaveOperationSql` + `SaveWorld` wait loop** | `~25–40 ms` | **`11.3–15.0 ms`** (`17.8 ms` RCON wall!) | Skipped unconditional post-COMMIT `VACUUM;` (`0x051AA0C6 -> 0x051AA122`) + open-DB `VACUUM;` (`0x051A603D`), `SQLITE_STATIC` key binds (`0x051A9B6C`/`0x051A9CBB`), `Sleep(0.01f -> 0.0f)` (`0x0553C80D`), serialized async backup worker (`0x051AA134`); confirmed UE5 `SQLiteCore` VFS rejects WAL `xShmMap` so `SetupSqlitePragmas` (`0x051AA1A0`) keeps clean `delete + stock_sync` (zero `-journal` files, `PRAGMA integrity_check = ok`) |
| **Warm `LoadFromFile` (`URigVM::Execute`) + `RegisterServer` poll** | `12.55 s` wall (`10.02 s` Full Startup, `1.53 GB` pk WS) | **`10.72–11.41 s` wall (`8.90 s` Full Startup, `1.32 GB` pk WS)** | `ControlRig` skip (`0x063C870E`/`0x063C89BF`) eliminated `0x062D3390` (`URigVM::Execute`) on `2,177` stasised dinos (`-1.5 s` warm load, `-170 MB` Peak WS) + warm-load `StartupAdvertiseGate` (`gm_tick=2`, `198` frames skipped) + `RegisterServer` retry rate `1.0f -> 0.05f` (`0x0555B8FE`) |
