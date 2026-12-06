# Performance Ledger (`PERF.md`)

Driving ARK: Survival Evolved (both Linux dedicated server and Windows client) toward hardware physical limits rather than incremental tweaks. Every number below is measured on the real workload (Cloud-box 12-vCPU / 47 GiB VPS for server; RTX 3070 + shipped `ShooterGame.exe` / `ShooterGame.pdb` for client).

## 1. Headline Numbers (On the Real Path)

| Workload | Metric | Baseline (Stock) | Current | Physics Floor | Gap |
| --- | --- | --- | --- | --- | --- |
| Server: Ragnarok (30 players @ 120 Hz) | Game-thread CPU ms/tick | 4.98 ms (72% CPU) | 2.34 ms (38% CPU) | ~0.25 ms | 9.4× |
| Server: TheIsland (30 players @ 120 Hz) | Game-thread CPU ms/tick | 5.44 ms (66% CPU) | 1.74–1.95 ms (31–35% CPU) | ~0.20 ms | 8.7× |
| Server: 6-map cluster RAM | Total PSS + Swap | 45.1 GB + 2.5–8 GB swap | 34.9 GB PSS, 0 MB swap | ~6–9 GB (world state + shared) | 4–6× |
| Client: Heavy base (`tools/bench/base.txt`) | Frame time / draws | Pending live run (~10–25 fps reported) | Vulkan + auto-instancing + cpufix (offline/GPU proven) | ~2–4 ms (~250+ fps on RTX 3070) | TBD live |

## 2. Physics Floors by Stage

### A. Server CPU per Tick — Ragnarok (30 fake players @ 120 Hz, `2.34 ms` gt_cpu / `12.76B` cycles in 15s)

| Stage | Current Share | Current ms/tick | Physics Floor | Gap × | Why it exists today |
| --- | --- | --- | --- | --- | --- |
| `FTickTaskManager::StartFrame` + `partition_level` | 17.7% proc (28.7% GT) | 0.67 ms | ~0.01 ms (only active ~300 ticks, zero scan) | **67×** | Scans 272 sublevels & `TSet`s every tick (32,640 level scans/s) |
| `TickStasisForCharacter` (`OverlapMultiInternalOctree`) | 8.7% proc (14.2% GT) | 0.33 ms | ~0.005 ms (re-query only on >250 cm move or 4 Hz) | **66×** | Runs 3,600 full-world octree sphere overlaps/s for stationary/slow players |
| Blueprint VM ticks (`ReceiveTick` Actor/Comp/GameState) | 6.5% proc (10.5% GT) | 0.25 ms | ~0.01 ms (native or event-driven) | **25×** | Interpreted Kismet bytecode every tick on game thread |
| Sublevel `AWorldSettings` (139×) + visual `Matinee_DayTime` | 6.8% proc (11.0% GT) | 0.26 ms | ~0.005 ms (1 persistent WorldSettings, no sky/sun moves) | **52×** | 139 sublevels tick `AWorldSettings`; `Matinee` moves sky/sun & runs `BP_Sky_Sphere` on headless server |
| `FStreamingManagerCollection` / misc `/Od` server code | ~5.0% proc (~8% GT) | 0.19 ms | ~0.01 ms (no streaming on headless, O2 codegen) | **19×** | Unoptimized `/Od` game classes + headless streaming loops |
| PhysX (`BroadPhaseSap`, `SimpleAABBManager`, narrowphase, workers) | ~32% proc (workers) + ~5% GT | ~1.1 ms CPU | ~0.10 ms (MBP broadphase, sleeping/static exclusion, 30 Hz step) | **11×** | Sweep-and-Prune across 57k static actors stepped at 120 Hz |
| Dino AI & `UCharacterMovementComponent` (`/Od` + sweeps) | ~12% proc (~19% GT) | 0.45 ms | ~0.08 ms (optimized native + multi-core) | **5.6×** | Unoptimized `/Od` `APrimalDinoCharacter::Tick` + serial game thread |

### B. Server RAM per Map — Ragnarok (`4,696 MB` PSS, `1,561,223` live UObjects)

| Bucket | Current MB | Physics Floor | Gap × | What is inside |
| --- | --- | --- | --- | --- |
| Shallow `UObject` structs (1.56M objects) | 1,142 MB | ~150 MB | **7.6×** | 220k Particle/Distribution objects, 50k MaterialExpression/Texture/Sound objects, 29k `SkeletalMeshComponent` + 27k `*_Anim_BP_C` (~130 MB) |
| `AnimSequence::CompressedByteStream` (9,835 anims) | 371 MB | 0 MB (shared or stripped on headless) | **∞** | Animation curves loaded per map process |
| PhysX collision + Landscape + Foliage + NavMesh + Packages | ~3,183 MB | ~400–600 MB | **5–8×** | Duplicated across 6 map processes; KSM only merged 113 MB so far |

### C. Client Frame Time (`ShooterGame.exe` on RTX 3070)

| Stage | Current / Method | Physics Floor (RTX 3070) | Gap × | Biggest Architectural Bottleneck |
| --- | --- | --- | --- | --- |
| Base structures draw submission (Render Thread + RHI) | 1 draw per wall/foundation; `TStaticMeshDrawList::SortFrontToBack` interleaves meshes by distance | ~50–150 instanced draws total (~0.2 ms CPU) | **50–200×** | Consecutive-only batching misses interleaved draws; order-independent opaque-pass coalescing collapses entire passes |
| Shader translation + Vulkan driver cost | Cooked D3D11 -> SPIR-V (`dxbc::unreal`), wait-free remapping | Native Vulkan pipeline bind (~0.3 ms) | **2–4×** | Already verified 1,511/1,511 VS on RTX 3070 (0 mismatches across 19.4M values) |
| Client / Single-player Game Thread | `/Od` game classes (`APrimalDinoCharacter::Tick`, `AShooterCharacter::Tick`, `TickStasisForCharacter`), 4096-bucket `FName`, recursive `FindFunctionByName` | ~1–2 ms | **5–15×** | Unoptimized `/Od` codegen, octree stasis spam, serial ticking |

## 3. Assumption Audit (Law vs Requirement vs Choice)

| Assumption | Kind | Challenge ("What if this weren't true?") |
| --- | --- | --- |
| `FTickTaskManager::StartFrame` must scan all 272 sublevels' `TSet`s every tick | **Choice** | Maintain persistent event-driven dense tick lists updated only on add/remove/enable/prereq change -> 0 scans/tick (67× floor) |
| `TickStasisForCharacter` must run `OverlapMultiInternalOctree` 120×/s per player | **Choice** | Stasis timeout is seconds, sphere radius is 150–250 m; re-query only on >250 cm move or 4 Hz -> 30× fewer octree queries |
| Every streaming sublevel's `AWorldSettings` must tick every frame | **Choice** | Check if 138 sublevel `AWorldSettings` do redundant work; keep only active/persistent world settings |
| `AMatineeActor` (`Matinee_DayTime`) must move sky/sun meshes and fire `BP_Sky_Sphere` + `InterpTrackSound` on headless server | **Choice** | Only `DayCycleManager` / `Rag_DayCycle_C` affects gameplay clocks (proven by `same-game.sh`); visual/audio tracks are dead weight on `-server` |
| Client auto-instancing can only merge strictly consecutive draws | **Choice** | In any opaque depth-writing pass (`blendEnable == 0`, `depthTest && depthWrite`, `!stencilTest`), draw order is permutation-invariant on the Z-buffer; coalesce across the **entire render pass** into 1 draw per unique `(Mesh, Material, State)` |
| All 6 map processes must hold unshared copies of identical core assets in private RAM | **Choice** | Tune KSM scan rate + strip/avoid headless client-only bulk data (`AnimSequence`, `Particle`, `Sound`) -> multi-GB RAM drop |
| ARK game simulation must run single-threaded and unoptimized (`/Od`) | **Choice** | Hot `/Od` functions can be replaced with `-O3`/SIMD Rust; independent tick subsets can parallelize across cores |
| World clock = 1.0000 s/s and game-day clock = ~21.9 s/s; visual output matches D3D11 | **Real Requirement** | Verified on every experiment via `same-game.sh` (server) and RTX 3070 `difftest` (client) |
| Memory bandwidth (~40 GB/s DDR4, 448 GB/s GDDR6) and L1/L2/DRAM latency (~70 ns) | **Law** | Drives dense SoA/contiguous arrays, prefetching, and eliminating pointer-chasing `TSet` scans |

## 4. Experiment Ledger

| # | Target | Hypothesis | Predicted | Measured | Quality Check | Status | Commit |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 1 | Server RAM | Lock-free `jemalloc5` (`dirty_decay_ms:0`) + `-ansimalloc` + `MemoryKSM=yes` | -20% RAM, 0 swap | 6-map cluster `45.1 GB + swap` -> `34.9 GB PSS, 0 swap` (-22.7%) | All 6 maps online & clean restart | **Kept** | `c5a4ad4` |
| 2 | Server CPU (Wave 1–4) | `NumberOfCores` cache, O(1) `FName` ANSI+Wide, inline `FUnstasisRangeCheck`, zero-copy `StartFrame`, direct tick (`TG_PrePhysics`/`TG_DuringPhysics`), stasis timer parking, wait-free `FindFunctionByName`, `RTHeartBeat` sleep, TLS `SYS_gettid` | -35–50% GT CPU | Island `5.44 -> 1.91 ms`, Ragnarok `5.65 -> 3.40 ms`, Extinction `2.82 -> 1.53 ms`, Gen2 `6.50 -> 4.41 ms` | `same-game.sh` clocks match 1.0000 s/s & 21.9 s/s | **Kept** | `c5a4ad4` |
| 3 | Server CPU (Kahn topo sort) | Direct-dispatch prereq chains via per-frame Kahn sort | -5% GT CPU | `+0.08–0.15 ms` slower on Island (`2.20 vs 2.05 ms`) | N/A | **Reverted** | — |
| 4 | Server CPU (Wave 5A) | Event-driven `PREREQS_DIRTY` + single-TLS `start_frame` + `_mm_prefetch` | -8% GT CPU | Flat (`~0.00–0.05 ms` noise; `partition_level` 272-level TSet scan still dominated) | `same-game.sh` pass | **Kept** (enabler for S1) | `ebd779b` |
| 5 | Server CPU (Wave 5B) | Direct-dispatch ARK's real `TG_PostPhysics (7)` & `TG_PostUpdateWork (8)` (not UE4.15's 4/5) | -12–16% GT CPU | Ragnarok `3.08 -> 2.34 ms` (-24% vs W4, **-53% vs stock 4.98 ms**; CPU `72% -> 38%`), Island `1.98 -> 1.74 ms` (-44% vs stock) | `same-game.sh` pass (`0.9999` world, `22.02` day) | **Kept** | `fd0adcf` |
| 6 | Client GPU/CPU | Vulkan shader translator + consecutive auto-instancing + client `FName`/`FindFunctionByName` `cpufix` | 1.5–2× in consecutive draws | Offline/GPU: 1,511/1,511 VS match D3D11 (19.4M values, 0 diff); 1,453+393 pass `enginecheck`; 6/6 unit tests + `benchcheck` pass | Live `run.ps1` pending approval | **Kept** | `a0de211` |
| 7 | Server CPU (S1+S2+S3) | Event-driven persistent dense tick lists + movement-gated `TickStasisForCharacter` + headless dead-work removal | `2.34 ms -> ~1.1–1.4 ms` | In progress | `same-game.sh` + dino census | **Next** | — |
| 8 | Client Render (C1) | Order-independent opaque-pass auto-instancing (coalesce interleaved walls/floors across entire pass) | 10×–100× fewer draws in bases | In progress | Unit tests + `benchcheck` + `difftest` | **Next** | — |
