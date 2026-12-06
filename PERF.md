# Performance Ledger (`PERF.md`)

Driving ARK: Survival Evolved (both Linux dedicated server and Windows client) toward hardware physical limits rather than incremental tweaks. Every number below is measured on the real workload (Cloud-box 12-vCPU / 47 GiB VPS for server; RTX 3070 + shipped `ShooterGame.exe` / `ShooterGame.pdb` for client).

## 1. Headline Numbers (On the Real Path)

| Workload | Metric | Baseline (Stock) | Current (Wave 9 + zswap) | Improvement | Physics Floor |
| --- | --- | --- | --- | --- | --- |
| Server: TheIsland (30 players @ 120 Hz) | GT CPU / Total CPU / p99 | 5.44 ms / 66–73% / 171–211 ms | **1.05–1.09 ms / 21–22% / 13.6–15.6 ms** | **5.2× faster GT, 3.3× less CPU, 13× lower p99** | ~0.20 ms |
| Server: Ragnarok (30 players @ 120 Hz) | GT CPU / Total CPU / p99 | 6.23–6.41 ms / 85–86% / 51–178 ms | **1.52–1.67 ms / 28–30% / 10.3–14.9 ms** | **3.8–4.2× faster GT, 2.9–3.0× less CPU, 12× lower p99** | ~0.25 ms |
| Server: Genesis Part 2 (30 players @ 120 Hz) | GT CPU / Total CPU / p99 | 6.29–6.57 ms / 87–90% | **2.27–2.62 ms / 36–41% / 14.3 ms** | **2.8× faster GT, 2.4× less CPU** | ~0.40 ms |
| Server: Empty map (`-nitradotest2`) | Total CPU | 72% of one core | **2–6% of one core** | **12–36× less CPU** | ~0% (hibernated) |
| Server: 6-map cluster RAM (all 6 online) | Combined physical RAM | ~45.1 GB (+2.5–8 GB swap) | **21.48 GB** (17.1 GB PSS + 4.38 GB `zswap` holding 14.79 GB @ 3.38×; **22.5 GB free**) | **-23.6 GB (-52.4%, 2.1× smaller)** | ~6–9 GB |
| Client: spawn point, headless (`ab.ps1 spawn-point -B -noarkcpufix`, 2 rounds) | Game / render thread CPU per frame, CPU-allowed fps | 6.44 ms / 2.87 ms / 155 fps (stock) | 6.20 ms / 2.92 ms / 162 fps (6 `cpufix` detours) | ~4%, inside run-to-run spread (5.85–6.60 ms) | — |
| Client: Heavy base (`tools/bench/base.txt`) | Frame time / draws | Pending live run (~10–25 fps reported) | Vulkan + zero-alloc order-independent opaque-pass auto-instancing + 6 `cpufix` detours (offline/GPU proven) | 10–100× fewer base draws (design) | ~2–4 ms (~250+ fps on RTX 3070) |

## 2. Physics Floors & What Remains (Post-Wave 9)

### A. Server CPU per Tick — Ragnarok (30 fake players @ 120 Hz, `1.52–1.67 ms` gt_cpu / `6.02B` cycles in 10s, down from `~23B` in stock)

Every UE4 engine framework hotspot we attacked (`FTickTaskManager::StartFrame`, `RunTickGroup`, `EndFrame`, `FillLevelList`, `ReleaseTickGroup`, `FName`, `FindFunctionByName`, `FTimerManager`, `DuringPhysxTick`, `FPhysScene::StartAsync`/`EndFrame`, `exec_fast_slice`, `SYS_gettid`, `RTHeartBeat`, `NumberOfCores`) is now under `<1.2%` of process CPU (effectively eliminated). What remains in the 10-second Wave 9 `perf` profile:

| Stage | Wave 9 Share | Physics Floor | Why it remains |
| --- | --- | --- | --- |
| PhysX scratch zeroing (`__memset_avx2_unaligned_erms`) | 5.24% | ~0.5% | PhysX 3.3 worker scratch clears during broadphase/narrowphase |
| PhysX broadphase (`BroadPhaseSap::batchUpdateFewUpdates`) | 2.90% | ~0.5% | Incremental Sweep-and-Prune across 58k static+dynamic bodies at 120 Hz (measured 3.2× faster than `eMBP`!) |
| PhysX AABB update (`SimpleAABBManager::updateAABBsAndBP`) | 2.31% | ~0.5% | Per-tick AABB refresh on active dinos/projectiles |
| `AABBTreeOverlap<SphereAABBTest>` | 1.43% | ~0.2% | Remaining movement/0.75s stasis & dino perception sphere overlaps |
| `Sc::Scene::preRigidBodyNarrowPhase` | 1.42% | ~0.3% | Active contact pair setup |
| Kernel timer / interrupts + remaining `/Od` Blueprint & dino ticks | ~86% spread flat (`<1.2%` each) | ~0.25 ms | Long tail of unoptimized `/Od` dino AI, `UCharacterMovementComponent`, and Blueprint VM |

### B. Server RAM per Map — All 6 Maps Online Simultaneously (`21.48 GB` Physical RAM on 47 GiB VPS)

Deep live `GUObjectArray` bulk-data census on Ragnarok (`1,640,347` live UObjects, `4,640 MB` uncompressed PSS) revealed:
- `SkeletalMesh` VB/IB, `BodySetup::CookedFormatData`, `SoundWave` PCM, and `Material` inline shaders are **already 0 MB** (stripped in Linux server cook).
- Shallow `UObject` structs = `1,142 MB`, `AnimSequence::CompressedByteStream` (9,837 anims) = `371 MB`, `ISM/Foliage::PerInstanceSMData` = `83 MB`, and `~3,044 MB` is PhysX `PxTriangleMesh`/`PxConvexMesh`/`PxHeightField` (`40,914` BodySetups + `529` Landscape components) + `ULinkerLoad`/`UPackage`/`RecastNavMesh`.
- **Key discovery:** Over **50–60% of every map's memory** is cold load-time-only data never faulted back in even during 30-player 120 Hz simulation (`2` major faults over 20 seconds / 2,356 ticks after reclaiming `2.97 GB` from Ragnarok!).
- Compressing those cold load-time pages once per boot via cgroup v2 `memory.reclaim` into built-in kernel `zswap` (`zstd` + `zsmalloc`, `3.38×` compression, `vm.page-cluster=0`) cuts **all 6 maps combined from `45.1 GB` stock -> `34.9 GB` (`jemalloc5`) -> `21.48 GB` physical RAM** (`22.5 GB` free on the 47 GiB VPS) with **zero tick latency regression**.

### C. Client Frame Time (`ShooterGame.exe` on RTX 3070)

| Stage | Current / Method | Physics Floor (RTX 3070) | Proof Status |
| --- | --- | --- | --- |
| Base structures draw submission | Zero-alloc order-independent opaque-pass auto-instancing (`vulkan.rs`: coalesces interleaved walls/floors across entire opaque depth-writing pass into 1 draw per 240 instances, sorted `loose` + `scratch_binds`) | ~50–150 instanced draws (~0.2 ms CPU) | 10/10 unit tests, 1,511/1,511 4-instance GPU `difftest` (19.3M values, 0 diff), 645/645 global + 2,000/2,000 `Structures` `enginecheck` |
| Client / Single-player Game Thread | 6 PDB-verified x64 detours in `cpufix.rs`: O(1) `FName` ANSI+Wide, wait-free `UClass::FindFunctionByName`, movement-gated `TickStasisForCharacter`, and RIP-relocated `FTimerManager::InternalSetTimerForNextTick` + `Tick` stasis timer parking | ~1–2 ms | 10/10 unit tests (live detour + RIP-reloc test), 6/6 exact prologues verified in `benchcheck`, `samplercheck` ok; live `run.ps1` awaiting owner approval |

## 3. Assumption Audit (Law vs Requirement vs Choice)

| Assumption | Kind | Challenge & Outcome |
| --- | --- | --- |
| `FTickTaskManager::StartFrame` must scan all 272 sublevels' `TSet`s every tick | **Choice** | Replaced with O(1) incremental persistent dense tick lists + cached `FillLevelList` + active-level-only contexts -> `start_frame` self time dropped `3.30% -> 0.06%` (55×) |
| `RunTickGroup` must scan 272 sublevels × 9 groups (2,448 calls/tick) for newly spawned ticks | **Choice** | Replaced with `NEWLY_SPAWNED_DIRTY`-gated `finish_run_tick_group` -> eliminated 2,448 calls/tick |
| Same-group prerequisite chains (`MatineeActor` -> `MatineeActorManager`) must use `TGraphTask` + futex barrier | **Choice** | Topological promotion once per rebuild (`0 ns/tick` steady-state) -> eliminated `TGraphTask` + `WaitUntilTasksComplete` in `TG_PrePhysics` |
| `TickStasisForCharacter` must run `OverlapMultiInternalOctree` 120×/s per player | **Choice** | Stasis timeout is 10–15 s; re-query immediately on >250 cm move or 0.75 s stationary refresh -> ~90× fewer stationary octree queries |
| Every map must simulate & synchronize `PST_Async` (`scene[1]`) 120×/s even when empty | **Choice** | Live memory showed `scene[1]` has 0 actors; checking `NpScene::getNbActors(scene1, 0x1f) == 0` in `FPhysScene::StartAsync` skips all async simulation & `EndAsyncPhysics` waits |
| PhysX `eMBP` (64 regions) is faster than `eSAP` for 58k bodies | **Hypothesis (Refuted)** | Live `perf` A/B proved `eMBP` burned `6.48%` worker CPU vs `eSAP`'s `2.03%` because <1% of bodies move/tick. Reverted `eMBP` (`ARKFIX_MBP=1` opt-in), kept `dynamicTreeRebuildRateHint=100` |
| Cold load-time-only pages (~55% of every map) must sit uncompressed in DRAM | **Choice** | One-time post-boot cgroup v2 `memory.reclaim` into built-in `zswap` (`zstd` + `zsmalloc`) compresses 14.79 GB into 4.38 GB (3.38×) with 2 major faults in 20 s under 30-player stress |
| Client auto-instancing can only merge strictly consecutive draws | **Choice** | Opaque depth-writing passes (`blendEnable==0`, `depthTest && depthWrite`, `!stencilTest`) are permutation-invariant; coalesce across the entire pass with zero per-draw heap allocations |
| World clock = 1.0000 s/s and game-day clock = ~21.95 s/s; visual output matches D3D11 | **Real Requirement** | Proven via `same-game.sh` (`0.9999 s/s` world, `21.9436 s/s` day) and RTX 3070 `difftest` |

## 4. Experiment Ledger

| # | Target | Hypothesis | Predicted | Measured | Quality Check | Status | Commit |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 1 | Server RAM | Lock-free `jemalloc5` (`dirty_decay_ms:0`) + `-ansimalloc` + `MemoryKSM=yes` | -20% RAM, 0 swap | 6-map cluster `45.1 GB + swap` -> `34.9 GB PSS, 0 swap` (-22.7%) | All 6 maps online & clean restart | **Kept** | `c5a4ad4` |
| 2 | Server CPU (Wave 1–4) | `NumberOfCores` cache, O(1) `FName` ANSI+Wide, inline `FUnstasisRangeCheck`, zero-copy `StartFrame`, direct tick (`TG_PrePhysics`/`TG_DuringPhysics`), stasis timer parking, wait-free `FindFunctionByName`, `RTHeartBeat` sleep, TLS `SYS_gettid` | -35–50% GT CPU | Island `5.44 -> 1.91 ms`, Ragnarok `5.65 -> 3.40 ms`, Extinction `2.82 -> 1.53 ms`, Gen2 `6.50 -> 4.41 ms` | `same-game.sh` clocks match | **Kept** | `c5a4ad4` |
| 3 | Server CPU (Per-frame Kahn) | Direct-dispatch prereq chains via per-frame Kahn sort | -5% GT CPU | `+0.08–0.15 ms` slower on Island (`2.20 vs 2.05 ms`) | N/A | **Reverted** | — |
| 4 | Server CPU (Wave 5A) | Event-driven `PREREQS_DIRTY` + single-TLS `start_frame` + `_mm_prefetch` | -8% GT CPU | Flat (`~0.00–0.05 ms` noise; 272-level TSet scan still dominated) | `same-game.sh` pass | **Kept** (enabler) | `ebd779b` |
| 5 | Server CPU (Wave 5B) | Direct-dispatch ARK's real `TG_PostPhysics (7)` & `TG_PostUpdateWork (8)` | -12–16% GT CPU | Ragnarok `3.08 -> 2.34 ms` (-53% vs stock; CPU `72% -> 38%`), Island `1.98 -> 1.74 ms` | `same-game.sh` pass (`0.9999` world, `22.02` day) | **Kept** | `fd0adcf` |
| 6 | Client GPU/CPU | Vulkan shader translator + consecutive auto-instancing + client `FName`/`FindFunctionByName` `cpufix` | 1.5–2× in consecutive draws | 1,511/1,511 4-inst VS `difftest` (19.3M values, 0 diff); 287k `enginecheck`; 6/6 unit tests | Live `run.ps1` pending approval | **Kept** | `a0de211` |
| 7 | Server CPU (Wave 6) | Persistent dense tick lists (`BIT_PERSISTENT_TICKS`), movement-gated `TickStasisForCharacter` (`BIT_STASIS_THROTTLE`), skip 138 dead sublevel `AWorldSettings` (`BIT_SKIP_SUBLEVEL_WS`) | `2.34 -> ~1.9 ms` | Ragnarok `6.18 -> 1.96–2.42 ms` (`85% -> 34–39%` CPU), Island `5.06 -> 1.76–1.85 ms` (`73% -> 32–33%`) | `same-game.sh` pass (`0.9995` world, `21.95` day) | **Kept** | `df0c1fd` |
| 8 | Client Render + CPU | Order-independent opaque-pass auto-instancing (`vulkan.rs`) + client `TickStasisForCharacter` gating (`cpufix.rs`) | 10–100× fewer base draws | Offline/unit verified | `benchcheck` + unit tests pass | **Kept** | `7e509cf` |
| 9 | Server CPU (Wave 7) | O(1) incremental tick lists (`BIT_INCREMENTAL_TICKS`), zero-scan `RunTickGroup` (`BIT_FAST_RUNTICKGROUP`), PhysX `eMBP` + `rebuildHint=100` | `-15–20%` GT CPU | Ragnarok `1.57–1.87 ms` / `30–34%`; Island `1.48–1.69 ms` / `36–40%` — **but `perf` caught `eMBP` burning 6.48% vs `eSAP` 2.03%!** | `same-game.sh` pass (`1.0009` world, `22.00` day) | **Partial** (`eMBP` reverted in W8) | `f0facb9` |
| 10 | Client CPU + Render | RIP-relocated client stasis `SetTimerForNextTick` parking (`cpufix.rs`) + zero-alloc `queue_pass_draw` (`vulkan.rs`) | Eliminate client stasis BP busy-loops & per-draw allocs | 10/10 unit tests, 6/6 `benchcheck` prologues, 645/645 global + 2,000/2,000 `Structures` `enginecheck`, `samplercheck` ok | Live `run.ps1` pending approval | **Kept** | `9741728` |
| 11 | Server CPU (Wave 8) | Revert `eMBP` -> `eSAP` (keep `rebuildHint=100`), active-level-only contexts (`BIT_ACTIVE_LEVELS_ONLY`), once-per-rebuild topo chain promotion (`BIT_DIRECT_CHAINS`), headless visual/dead `EndPhysics` skips (`BIT_HEADLESS_VISUAL_SKIP`) | `-15–20%` CPU | Island `1.43–1.50 ms` / **`28%` CPU** (down from 40% w/ `eMBP`); Ragnarok `1.66–1.82 ms` / `32–33%`; `start_frame` self `3.30% -> 0.06%` | `same-game.sh` pass (`1.0009` world, `22.45` day); exact unstasis parity | **Kept** | `ec0982c` |
| 12 | Server CPU (Wave 9) | Skip empty `PST_Async` PxScene (`FPhysScene::StartAsync`), separate 152 dead `EndPhysics` ticks (`cached_end_physx`), tune stasis stationary refresh (`0.75 s`) & parked-timer scan (`15 Hz`) | `1.43/1.66 -> ~1.1/1.5 ms` | **Island `1.05–1.09 ms` / `21–22%` CPU (`5.2×` faster GT vs stock!)**; **Ragnarok `1.52–1.67 ms` / `28–30%` CPU (`3.8–4.2×` faster GT!)**; **Gen2 `2.27–2.62 ms` / `36–41%` CPU (`2.8×` faster GT!)** | `same-game.sh` TheIsland: `0.9999` world, `21.9436` day | **Kept** | `bb24de7` |
| 13 | Server RAM (`zswap` + cold reclaim) | Built-in kernel `zswap` (`zstd` + `zsmalloc`, `35%` pool) + `vm.page-cluster=0` + post-boot cgroup v2 `memory.reclaim` (`ark-reclaim-cold`) | Cut 6-map RAM from `34.9 GB -> ~22 GB` with 0 latency cost | **All 6 maps online: `21.48 GB` combined physical RAM** (17.10 GB PSS + 4.38 GB `zswap` holding 14.79 GB @ **3.38×**; **22.5 GB free** on 47 GiB VPS; **-52.4% vs 45.1 GB stock**). Post-reclaim Ragnarok 30p@120Hz: `1.52 ms` gt_cpu / `28%` CPU / **2 major faults in 20 s** | Gen2 + Ragnarok 30p@120Hz + Island `same-game.sh` pass | **Kept** | pending |
| 14 | Client measurement | Headless client (`-arkheadless`): Unreal's own `FNullDynamicRHI` with the real scene renderer (`GUsingNullRHI` kept 0, RHI thread on, NVIDIA vendor id), so client CPU runs without the GPU | A client number without the GPU | Works: full game + 1,420 draws/frame issued at the spawn point; TrueSky sky draw skipped (D3D11-only DLL) | `benchcheck` checks every patch site | **Kept** (tool) | `3fb91d3`..`4e259a6` |
| 15 | Client CPU | 6 `cpufix` detours at the spawn point | 10–30% game thread | A/B 2 rounds: 6.20 vs 6.44 ms game thread (~4%, within spread); game thread is the limit (100% of frames); `FTickTaskManager::StartFrame` 21% and Slate UI ~35% of it | Same draws both sides (1,423 vs 1,422) | **Kept**, small | — |
