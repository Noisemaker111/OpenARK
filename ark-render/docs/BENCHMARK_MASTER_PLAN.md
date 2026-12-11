# ARK:SE 1,000-Metric Benchmarking, Scaling & Telemetry Master Plan

## 1. Why This Exists (The Strategic Shift)

Today our benchmarks are far too narrow: we mostly measure one synthetic server point (`30 fake players @ 120 Hz` on a light save) and three headless client scenes (`empty`, `base-3000`, `tames-300`), and we report dry engineering numbers (`1.05 ms GT`, `18.59 Mcyc`).

Nobody outside a profiler knows why `1.05 ms GT` matters, and a single synthetic point hides what actually breaks ARK in real life:
- What happens when **100, 250, 500, or 1,000 real players** connect to one server? Where does Stock ARK collapse vs where does Ours collapse?
- What happens during a **megatribe raid** (100 players, 500 turrets firing, 20,000 structures, 300 fighting tames, rockets/C4)?
- What happens to **real GPU FPS, 1% / 0.1% lows, VRAM, and fly-in stutters** on D3D11 vs Vulkan at 1080p / 1440p / 4K across Low / Med / High / Epic?
- What happens on **Day 30** (500 MB save, 100k structures, 2,000 tames, 24h soak) to RAM, fragmentation, `zswap` faults, and autosave freezes?
- What happens to **hitreg, hitbox lag, and rubber-banding** under real internet latency (`50 / 120 / 200 ms` RTT, `2–5%` packet loss)?
- What does every improvement mean in **real human terms** (max players per server, hosting `$/player/month`, stutter-free fly-ins, shots that land, time from desktop click to playing)?

**Goal:** Build a unified, compiler-checked, repeatable **1,000+ data-point benchmark, scaling, and live-telemetry platform** (120+ distinct metrics × real-world scenarios × player-count curves × resolutions/renderers × Stock-vs-Ours A/B) where every raw measurement maps directly to a concrete player or server-owner outcome.

---

## 2. The Translation Layer: 6 Outcomes People Actually Care About

Every metric we collect and display must map cleanly to one of six outcomes that any ARK player, tribe leader, creator, or server host understands in two seconds:

1. **Server Player Capacity ("How many players before the map lags?")**
   - Max concurrent players holding locked **30 Hz** (official floor), **60 Hz** (smooth PvP), and **120 Hz** (esports-grade) without `p99 > tick budget`.
   - Full scaling curve: `1 → 10 → 30 → 70 → 100 → 250 → 500 → 1,000` players, Stock vs Ours.
2. **Hosting Economics ("What does a real cluster cost to run?")**
   - Max players per vCPU core, maps per 32/64 GB host, peak RAM + swap + disk I/O under real load, and **`$/player/month`** on real bare-metal/VPS hardware.
3. **Client Smoothness & Visual Stutter ("Does my game feel buttery or hitch constantly?")**
   - Real GPU + CPU **Avg FPS, 1% Low, 0.1% Low, p99.9 frame time**, stutter events per minute (`>2×` median frame), fly-in hitch ms when loading a 20k-piece megabase at 300% speed, shader compile stalls, and VRAM spill.
4. **Combat & Netcode Fairness ("Do my shots actually land where I aim?")**
   - Hitbox bone lag in meters at 150 m, entity sync rate (Hz) by distance, client-vs-server hitreg delta (ms), ghost-shot %, reload-lock %, rubber-banding distance (cm) under real RTT and packet loss.
5. **Day-30 Longevity ("Does it stay fast after a month of megabases and breeding?")**
   - Scaling with `1k → 10k → 50k → 100k` structures, `100 → 500 → 2,000` tames, `50 MB → 500 MB → 1 GB` save files, autosave pause under load, and 24-hour memory-leak / fragmentation / `zswap` fault curves.
6. **Time-to-Fun & Uptime ("How fast do I get in and stay playing?")**
   - Desktop click → Menu → Server List → Mod Sync → In-Body seconds, cross-map cluster transfer seconds, death → bed respawn seconds, crash → back-in-body seconds, Alt-Tab recovery, and zero-disconnect live updates.

---

## 3. Complete Metric Taxonomy (7 Pillars, 120+ Distinct Metrics)

Across the 12 scenarios, 8 player-count steps, 2 renderers, and Stock-vs-Ours A/B, these 120+ distinct metrics yield **well over 1,000 structured, queryable measurements**.

### Pillar 1 — Server Simulation & Engine Internals (28 metrics)
- **Tick timing & stability:** target Hz, achieved Hz, `mean / p50 / p95 / p99 / p99.9 / max` tick ms, ticks over budget (`>33.3 / >16.7 / >8.3 ms`), consecutive lag-spike duration, hitch count (`>50 / >100 / >250 / >500 ms`), world-clock drift (`s/s`), game-day-clock parity (`s/s`).
- **Per-phase tick waterfall:** `PrePhysics`, `DuringPhysics`, `PostPhysics`, `PostUpdateWork`, `NetTickFlush`, `WorldTick`, `FTickTaskManager::StartFrame`, `ReleaseTickGroup`, `GC` pause ms, `SaveWorld` pause ms.
- **PhysX & collision:** broadphase ms, narrowphase ms, `FindFloor` calls/s & ms, capsule sweeps/s & ms, overlap queries/s, raycasts/s, active rigid bodies, sleeping rigid bodies, total scene shapes.
- **Actors, AI & world simulation:** live `UObject` count, ticking actors/tick, active vs stasised wild dinos, active tames, structure count, active projectiles, adaptive-tick stride distribution (`120 / 60 / 30 / 15 / 5 Hz`), Blueprint VM `ProcessEvent` calls/s & ms, active timers, Matinee ms, harvest repopulation octree queries/s.
- **Hardware CPU microarchitecture (Linux `perf` PMU):** game-thread `instructions/tick`, `cycles/tick`, `IPC`, `L1/LLC cache-miss rate`, `branch-miss rate`, process CPU % (total & per-thread), voluntary/involuntary context switches/s, `futex` wait ms/s, syscalls/tick (`stat`/`open`/`read`/`sendto`/`recvfrom`).

### Pillar 2 — Server Capacity & Load-Scaling Curves (16 metrics)
- **Player scaling curve (`1, 10, 30, 70, 100, 250, 500, 1000` concurrent real connections):**
  - Max players before `p99 > 33.3 ms` (30 Hz cliff), `p99 > 16.7 ms` (60 Hz cliff), `p99 > 8.3 ms` (120 Hz cliff).
  - Marginal cost per added player: `+µs GT/player`, `+MB RAM/player`, `+KB/s net/player`, `+packets/s/player`.
  - Spatial density sensitivity: 100 players spread across map vs 100 players stacked in one 200 m raid zone vs 500–1,000 players spread/clustered.
- **World-complexity scaling curves:**
  - Structures: `0 → 3k → 10k → 30k → 100k` (tick ms, RAM, replication, save time).
  - Tames: `0 → 100 → 300 → 1,000 → 2,000` (AI, physics, stasis, breeding/egg ticks).
  - Active combat entities: `0 → 50 → 200 → 500` auto-turrets firing + projectiles + explosions.

### Pillar 3 — Server Memory, Storage & Day-30 Aging (18 metrics)
- **Process memory anatomy:** RSS, PSS, Private Dirty, Shared Clean, Anonymous vs File-backed MB, `jemalloc` active vs allocated vs mapped vs fragmentation ratio (`resident / active`), peak RSS during boot/save/GC.
- **Cold-page & swap efficiency:** `zswap` stored MB, compressed pool MB, compression ratio (`×`), `zswap` page-ins/s under 100+ moving players, major page faults/s, minor page faults/s, free host RAM margin across full 6-map cluster.
- **Persistence & disk I/O:** `.ark` save file size (MB), `SaveWorld` game-thread freeze ms, forked background save total wall time, Copy-on-Write dirty-page RAM spike during fork (MB), disk read/write MB/s & IOPS during boot, play, and autosave.
- **Soak / aging stability (1h / 6h / 24h continuous load):** RSS slope (`MB/hour`), UObject count drift, tick-ms drift, GC pause growth, fragmentation growth.

### Pillar 4 — Networking, Combat & Hitreg (18 metrics)
- **Transport & bandwidth:** server outbound/inbound `Mbps` & `KB/s per player`, packets/s in & out, replication bunches/s, saturated connection %, `NetDriver` flush ms, open `UActorChannel`s per player, dormancy wake/sleep rate.
- **Spatial sync quality:** actual update rate (Hz) of creatures & players at `<50 m`, `50–150 m`, `150–300 m`, `>300 m`; interpolation jitter (ms); rubber-banding correction count & mean/p99 correction distance (cm).
- **Combat & hitreg accuracy (tested at `0 / 50 / 120 / 200 ms` RTT and `0 / 2 / 5%` loss via Linux `tc netem`):**
  - Server-vs-client hitbox bone lag (cm) on moving dinos & flyers.
  - Shot-to-damage confirmation latency (ms) and client-assisted hitreg settle latency (ms).
  - Ghost-shot / dropped-hit rate (%), false-reject rate (%), reload-lock failure rate (%).
  - Turret target-acquisition latency (ms) and projectile desync rate under heavy raid load.

### Pillar 5 — Client Full-Stack: Real GPU + CPU + VRAM + Frame Pacing (28 metrics)
Measured across **Stock D3D11**, **Ours D3D11**, and **Ours Vulkan** at **1080p / 1440p / 4K** × **Low / Med / High / Epic** (plus **Headless CPU** for zero-GPU deterministic regressions):
- **Frame rate & pacing (PresentMon-grade):** Avg FPS, Median FPS, **1% Low FPS**, **0.1% Low FPS**, `p50 / p95 / p99 / p99.9 / max` frame time (ms), frame-time variance/jitter (ms), stutter frames/min (`>2×` median), micro-hitches (`>33 ms`), macro-hitches (`>100 ms`), freezes (`>500 ms`).
- **Pipeline bottleneck split:** Game Thread (GT) ms & Mcycles, Render Thread (RT) ms & Mcycles, RHI Thread ms, GPU Frame ms, `% of frames bound by GT / RT / RHI / GPU`, estimated input-to-photon latency (ms).
- **Renderer work counters:** Total draw calls/frame, instanced draw calls & merge ratio, merged base chunk count vs raw structure count, triangles/frame, occlusion queries/frame, shadow-pass draws & ms, dynamic lights, `FrustumCull` early-cull %, `FetchVisibility` skip %, shader/PSO compile stall count & total stall ms.
- **GPU hardware & VRAM (DXGI + NVML):** Dedicated VRAM used / peak / budget (MB), Shared System VRAM spill (MB), PCIe bandwidth utilization, GPU core util %, GPU clock (MHz), GPU power draw (W) & FPS-per-Watt, GPU temp (°C).
- **Client RAM, Disk & Subsystem hotspots:** Working Set / Private Commit (MB), peak load RAM, `mallocfix` slab hit %, disk read MB/s & `OpenRead`/`FileExists` miss counts, top-10 GT & RT sampled callstacks per phase.

### Pillar 6 — Player Journey & UX Friction (12 metrics)
- Cold process launch → Main Menu (s) and Menu interactive freeze duration (ms).
- Server Browser discovery time (s), UDP router-flood packet-loss probe (%), browser scroll worst frame (ms).
- Missing Workshop mods auto-download & mount time (s).
- Click Join → World Loaded → In-Body (s) broken down by phase (connect, auth, map read, `CreateExport`, replication initial bunch, spawn).
- Cross-map cluster travel time (s), Death → Bed respawn time (s), Bed fast-travel time (s).
- Hard crash → Back-in-body rejoin time (s) (verifying 0 s lockout).
- Alt-Tab out/in recovery time (ms) & focus-loss failure rate (%).

### Pillar 7 — Operations, Reliability & Velocity (8 metrics)
- Live server patch rollout time across all 6 maps (s) and in-proc hot-swap pause (ms) with 0 disconnects.
- Live client DLL hot-reload download + swap time (s) and in-game frame hitch during swap (ms).
- Live Workshop mod mount time (s) with 0 restarts.
- Automatic rollback time (s) on canary or crash failure.
- In-game proof loop wall time (s) from code edit to live PASS.
- Crash rate (crashes per 100 player-hours) and server uptime %.

---

## 4. The 12 Real-World Benchmark Scenarios

Every scenario is seeded deterministically so Stock and Ours run against **identical world geometry, actors, camera paths, and bot scripts**:

| # | Scenario | What It Tests | Why Players & Hosts Care |
| --- | --- | --- | --- |
| 1 | **Open World Baseline** | Beach / plains walk + idle wild ecosystem | Baseline floor for Stock vs Ours comparison |
| 2 | **Player Scaling Ladder (`1→1,000`)** | Real UDP bots (`1, 10, 30, 70, 100, 250, 500, 1000`) walking, fighting, looting | Exact player capacity cliff at 30 / 60 / 120 Hz + `$/player` |
| 3 | **300% Flyer Biome Sweep** | Fixed spline flight across 5 biomes + bases at high speed | Streaming hitches, LOD pop-in, `zswap` faults, 0.1% lows |
| 4 | **Megabase Fly-In (`3k / 10k / 30k / 50k` pieces)** | Approach, enter, and orbit huge metal/tek base | Chunk merge, draw/query collapse, VRAM & base-lag survival |
| 5 | **Breeding Barn (`100 / 300 / 1,000` tames)** | Dense animated dinos + eggs + nameplates + shadows | Skeletal anim scaling, `CalcAABB`, RT/GPU shadow cost |
| 6 | **Megatribe Raid (100p + 500 Turrets)** | Concentrated combat zone: turrets firing, rockets, C4, dinos, players | Worst-case PvP raid lag, network saturation, FPS floor |
| 7 | **High-Latency Combat (`0/50/120/200ms` + loss)** | Moving targets, flyers, bows/crossbows/guns under `tc netem` | Hitreg accuracy, hitbox lag in cm, ghost shots, rubber-banding |
| 8 | **Dense Foliage & Volumetric Weather** | Redwood / Swamp / Gen2 / TrueSky storm | GPU fill-rate, foliage occlusion hash fix, D3D11 vs Vulkan |
| 9 | **Boss Arena & Caves** | Boss fight with 20 tames + cave streaming transitions | Sublevel transitions, heavy VFX/particles, combat frame pacing |
| 10 | **Day-30 Aged Save (`500 MB` `.ark` + Autosave)** | Heavy aged world + triggered `SaveWorld` under active players | Autosave freeze, fork CoW RAM spike, GC & disk I/O |
| 11 | **24-Hour Continuous Soak** | Sustained multi-hour active load on isolated testmap | Memory leaks, fragmentation, tick degradation over time |
| 12 | **Full Player Journey** | Cold launch → Menu → Browser → Mod sync → Join → Transfer → Crash Rejoin → Alt-Tab | Every second of friction between clicking Play and playing |

---

## 5. System Architecture (Zero Spreadsheets, Zero Fake Stand-Ins)

1. **`crates/ark-metrics` (Single Typed Schema + Time-Series Store)**
   - One compiler-checked Rust crate defining every metric struct, unit, direction (`higher_better`), and human-outcome mapping (zero hand-copied markdown or TS metric tables!).
   - Backed by a clean SQLite/JSONL benchmark & telemetry database (`/srv/ark/metrics/metrics.db`) indexing runs by `(git_sha, variant[stock|ours], renderer, gpu, resolution, quality, map, scenario, player_count, timestamp)`.
2. **`crates/arkswarm` (Real-Protocol 1,000-Player Rust Bot Swarm)**
   - Why: In-process fake pawns (`libarkbench`) only test simulation CPU — they bypass `UNetDriver`, UDP sockets, packet serialization, channel saturation, and real client movement/combat RPCs.
   - How: A lightweight Rust client speaking ARK's UE4 `UNetConnection` handshake + `ServerMove` + combat/inventory RPCs against local/isolated testmaps (`-UseOldAuthenticaionTiming`). At ~1 MB RAM per bot, **one binary spawns 10 to 1,000 real network players** with deterministic behavior scripts (spread exploration, clustered raid, combat volley, login storm) and measures client-observed latency, rubber-banding, and replication Hz from the outside!
   - Also pairs with `tc netem` profiles (`0 ms`, `50 ms`, `120 ms / 2% loss`, `200 ms / 5% loss`) for honest real-internet combat tests.
3. **Deep Server Telemetry Collector (`crates/arkfix` + `crates/livemods` + Linux `perf`/procfs)**
   - Upgrades our existing 1-line tick JSON to a **structured 1 Hz / 10 s telemetry frame** emitting all Pillar 1–4 metrics (tick histogram + phases, PhysX timings, actor/dino/structure/adaptive-stride counts, NetDriver bytes/packets/channels/saturation, hitreg stats, jemalloc/PSS/zswap/faults, autosave fork metrics, optional `perf` PMU IPC/cache-miss sampling) at `<0.1%` game-thread cost.
   - Runs **continuously on all 6 live cluster maps** AND in high-resolution mode during benchmark sweeps.
4. **Deep Client Telemetry Collector (`crates/ark-render/src/diag/telemetry.rs`)**
   - Upgrades `timeline.rs` & `bench/` to capture full Pillar 5–6 metrics: per-frame PresentMon-style pacing ring buffer (`Avg / 1% / 0.1% / p99.9`, stutter & hitch taxonomy), GT/RT/RHI/GPU split, draw/tri/instance/occlusion/shadow counters, DXGI VRAM + NVML GPU util/clock/power/temp, PSO compile stall hook, heap/disk/network stats, and join-phase timings.
   - Works in both **passive live-play mode** (auto-uploaded to `/api/client-timeline` so Jon & friends' real play sessions populate real-world charts) and **automated benchmark mode** (`D3D11`, `Vulkan`, `Headless`).
5. **One Unified Benchmark Suite Runner (extends `tools/bench/run.ts`, planned Wave 3)**
   - Single command driving slices (`quick`, `server-scale`, `world-stress`, `client-gpu`, `combat-net`, `journey`, `full`) with `--compare stock`.
   - Automatically provisions isolated testmaps, seeds the scenario save, alternates Stock vs Ours (`A/B/A/B`), collects server + swarm + client + PMU + NVML telemetry, writes to `metrics.db`, and prints both a terminal summary and regression diff.
6. **Live Deep Explorer & Auto-Generated Shareables (`crates/panel`)**
   - Replaces static hardcoded `perfData.ts` numbers with **live queries against `metrics.db` + real-time cluster telemetry**:
     - **Live Server Deep Telemetry (`/ark#system`):** 40+ real-time gauges & sparklines per map (tick waterfall, PhysX/AI/Net/Hitreg/zswap/RAM/autosave/actors) — everything live, not just `Online · 12ms`!
     - **Scaling & Benchmark Explorer (`/ark#performance`):** Interactive Stock-vs-Ours curves (`1→1,000` players, `3k→50k` base pieces, `1080p/1440p/4K`, D3D11 vs Vulkan, 1% lows, latency combat) organized by the **6 Human Outcomes**.
     - **1-Click Shareable Generator:** Exports clean, compact PNG/HTML cards for any slice (Overall Summary, Server 1→1,000 Capacity, Megabase GPU/CPU, Combat/Hitreg, Hosting Cost).

---

## 6. Compute & Hardware Plan (Zero Lag on Jon's PC)

- **Server `1 → 100` players & world-stress sweeps:** Run on Cloud-box VPS (`ssh game-server`) on isolated `testmap` copies (off Jon's PC; never touches live maps).
- **Server `250 → 1,000` player scaling:** Cloud-box's 12 shared vCPUs running 6 live maps will hit host ceiling before we find the true single-server software ceiling. For the `250–1,000` player proof, spin up a temporary high-clock bare-metal/dedicated CPU node (or dedicated burst VPS via our compute pool) so the benchmark measures ARK's real limit — not noisy neighbors — and tear it down right after.
- **Client GPU sweeps (D3D11 vs Vulkan × 1080p/1440p/4K × Low–Epic):**
  - Run automated RTX 3070 sweeps **only when Jon's PC is idle / overnight** (never while gaming!), OR on a cloud Windows GPU node (L4 / RTX 4090 / A10G) for multi-GPU scaling charts (`Mid-range GPU` vs `High-end GPU`).
  - Headless CPU & Wine functional proofs continue running on the VPS 24/7.

---

## 7. Phased Execution Roadmap (5 Waves)

| Wave | Focus | Concrete Deliverables | Proof Bar |
| --- | --- | --- | --- |
| **Wave 1** | **Telemetry Foundation (`ark-metrics` + Deep Server & Client Collectors)** | `crates/ark-metrics` typed schema + SQLite store; upgrade `arkfix`/`livemods` to emit 60+ live server metrics (tick phases, PhysX, AI/adaptive, net, hitreg, jemalloc, zswap, autosave); upgrade `ark-render` with DXGI/NVML VRAM+GPU+1%/0.1% lows+stutter+PSO+draw counters. | Live 6-map cluster streaming 60+ real metrics/map at `<0.1%` CPU overhead; real client session recording 30+ GPU/VRAM/pacing metrics. |
| **Wave 2** | **World Seeder + `arkswarm` Real-Protocol Bot Swarm (`1 → 1,000` Players)** | Deterministic scenario save seeder (`Megabase 3k/10k/30k/50k`, `BreedingBarn 1000`, `TurretRaid 500`, `AgedDay30 500MB`); Rust `crates/arkswarm` connecting real UDP `UNetConnection` bots + `tc netem` latency/loss combat harness. | First real Stock-vs-Ours scaling curve (`1 → 30 → 70 → 100 → 250+` players) and hitreg/rubber-banding curve under `0/50/120/200 ms` RTT, showing exact player cliff. |
| **Wave 3** | **Client Full GPU + Frame-Pacing Matrix (D3D11 vs Vulkan)** | Automated camera/flight benchmark scripts for all client scenarios (300% flyer sweep, megabase fly-in, breeding barn, dense foliage, raid, full journey); unified benchmark suite runner executing D3D11 vs Vulkan × resolutions × quality presets on RTX 3070 (idle) / cloud GPU. | Complete Stock-D3D11 vs Ours-D3D11 vs Ours-Vulkan matrix with real Avg/1%/0.1% lows, VRAM, draws, GPU ms, stutter count, and fly-in frame-time traces. |
| **Wave 4** | **Push the 500–1,000 Player Ceiling (Optimize What the Data Reveals)** | Use the new `1→1,000` player + 500-turret + 100k-structure profiles to attack the *real* bottlenecks that only appear at high player counts (replication fan-out, `NetDriver` O(N²), PhysX contention, lock contention, `GC`, memory per player). | Measured jump in max players at locked 30/60/120 Hz on real hardware, verified with `arkswarm`. |
| **Wave 5** | **Live Deep Dashboard + "Why People Care" Interactive Explorer & Auto-Cards** | Upgrade `/ark#system` with 40+ live deep server gauges/sparklines per map; replace static `/ark#performance` with DB-backed interactive Stock-vs-Ours curves framed around the 6 Human Outcomes + 1-click compact shareable card export. | Live website displaying real-time deep cluster telemetry + interactive 1,000-point Stock-vs-Ours explorer with zero hardcoded fake/stale numbers. |
