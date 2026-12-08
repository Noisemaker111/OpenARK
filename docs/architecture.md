# How ark-render works

## Getting in & live client DLL hot-reload (`crates/ark-loader`, `crates/ark-render`)

Both `ShooterGame.exe` and `ShooterGameServer.exe` import `d3d11.dll`. Windows looks in
the exe's folder before System32, so our `d3d11.dll` loads into either one (the same door
DXVK uses). The client DLL is split into two pieces communicating over `crates/ark-loader-abi`:

- **One-time tiny loader (`crates/ark-loader` -> `d3d11.dll`):** installed once next to
  `ShooterGame.exe` and rarely changes. It proxies all 51 exports to `C:\Windows\System32\d3d11.dll`,
  owns the process-wide atomic Windows x64 hook registry (`hook_registry.rs`), and runs an
  HTTPS-only Ed25519 + SHA-256 updater (`verify.rs`, `updater.rs`) with monotonic anti-downgrade,
  local fallback when offline, self-check validation, and automatic **5-frame crash rollback**
  (via VEH + on-disk `pending_probe`, reverting to the previous good payload if a new version
  fails self-check or crashes within 5 frames or on boot).
- **Signed hot-swappable payload (`crates/ark-render` -> `ark_payload.dll`):** holds all game
  hooks, fixes, Vulkan translation, browser/join logic, and benchmark code. On load it reads
  the exe's PDB for public symbols (no hard-coded RVAs). Normal D3D11 play leaves `GDynamicRHI`
  untouched (`hooks::on_engine_tick` drives frame stats and 10 s timeline uploads with zero
  per-draw wrapper overhead); `-arkbench` or explicit RHI profiling wraps the renderer tables.
- **Live ~1–5 s in-server hot-reload:** on the server, `crates/livemods/src/payload_ver.rs`
  watches `/srv/ark/client/payload-latest.json` (and per-testmap `wanted-payload.txt`) via
  zero-poll `inotify` while refreshing `ARKPAYLOAD_i` in Steam `A2S_RULES` every 5 s. As soon
  as a new signed payload is published, `crates/livemods/src/sync.rs` immediately broadcasts
  `payload v<N>` (deduplicated per `(player, wanted)`) to outdated online players. Each
  client downloads and verifies `ark_payload.dll` in the background, swaps hooks cleanly
  between two frames inside `UGameEngine::Tick` with **zero disconnect**, and replies
  `arkmods hello v<N>` so the website (`live-mods.json`) shows the new version immediately.
- **Mid-game hot-swap safety guarantees:**
  - **Atomic loader hook slots:** `LoaderHostV1::hook_detour` and `hook_detour_rip` write the
    payload's `orig_slot` before arming the slot so concurrent RenderThread, worker, and Steam
    threads never observe a zero trampoline pointer mid-swap.
  - **Zero live `.text` rewrite:** `visfix.rs` hooks `FrustumCull` with a RIP-relative detour
    (`hook_detour_rip`) rather than `hook_replace`, and `patch_bytes_once` accepts
    already-patched TEB leaf stubs idempotently, so live RenderThread code is never rewritten
    during a swap.
  - **Clean teardown:** `ark_payload_deactivate_v1` stops `LIVE_SAMPLER` and bench `Sampler`
    threads, silences deactivated RHI frame hooks, suppresses stale post-menu `hello`, and
    preserves unfinished auto-joins in loader carryover without re-arming startup
    `+connect`/`-arkjoin`.
  - **Queued multi-bump support:** `QUEUED_WANTED_VERSION` records any higher version
    requested while a download or swap is already in flight, so rapid `v6 -> v7 -> v8` bumps
    are never dropped.

## Renderer (client)

The engine draws through one object, `GDynamicRHI`, with two method tables:
`FDynamicRHI` (171 methods: create buffers, textures, shaders) and `IRHICommandContext`
(266: set state, draw). `build.rs` generates the Rust side of both tables from
`ShooterGame.pdb`: slot numbers, names, C++ signatures and Win64 function types, so a
game patch regenerates them.

- **D3D11 (default):** on the first real device call the DLL points the object at copies
  of both tables whose slots are timing wrappers around the game's own methods
  (`hooks.rs`). That gives `ark-render-profile.txt` and the benchmark's renderer numbers.
- **Vulkan (`-vulkan`):** the exe already links Unreal's Vulkan renderer
  (`FVulkanDynamicRHI`); it couldn't run because ARK only cooked D3D11 shaders.
  `vulkan.rs` patches that renderer's tables in place before the engine starts: after its
  `Init` the shader platform goes back to `SP_PCD3D_SM5` so the engine loads the shaders
  ARK shipped; each `RHICreate*Shader` gets the D3D11 bytecode converted to the Vulkan
  renderer's format (`dxbc::unreal::convert`: header + SPIR-V); each bind call has its
  D3D register number rewritten to the Vulkan renderer's per-shader index via a wait-free
  open-addressing table.
- **Automatic GPU instancing (`-vulkan`, disable with `-noarkinstancing`):** ARK draws
  every base wall and foundation as its own single-instance draw call, and `SortFrontToBack`
  interleaves different meshes by distance. For non-instanced vertex declarations
  (`FVertexElement::bUseInstanceIndex == 0`, no `SV_InstanceID`, no HS/DS/GS), `vulkan.rs`
  lazily builds a companion vertex shader (`dxbc::unreal::convert_instanced`) that widens
  the 272-byte `Primitive` uniform buffer to 240 instances indexed by `gl_InstanceIndex * 17 + reg`,
  captures 272-byte resource-free `Primitive` buffers at `RHICreateUniformBuffer`, and
  coalesces draws **across the entire opaque depth-writing render pass** (order-independent
  when `blendEnable == 0`, `depthTest && depthWrite`, `!stencilTest`; zero per-draw heap
  allocations on bucket hits) into one instanced draw per 240 meshes uploaded through
  `FVulkanResourceMultiBuffer::Lock` (`FTempFrameAllocationBuffer`). Transparent or
  stencil-writing draws fall back to consecutive batching; foliage and particles stay on
  unmodified shaders.
- **Static base chunk merging (`chunkmerge.rs`, D3D11 & Vulkan):** collapses stationary base
  structures into 32 m `FLocalVertexFactory` `UStaticMesh` chunks using ARK's own cooked
  materials (`2,903` pieces -> `16` chunks in `base-3000`, cutting added base draws `11.4×`
  and occlusion queries `25.6×` on both D3D11 and Vulkan).
- **Client CPU, visibility & load fixes (`mallocfix.rs`, `tickfix.rs`, `visfix.rs`, `cpufix.rs`,
  `loadfix.rs`; disable with `-noarkcpufix`):** PDB-resolved, prologue-verified x64 detours
  through the loader hook registry — O(1) lock-free per-thread slab `GMalloc`, direct-dispatch
  persistent `FTickTaskManager` with parallel skeletal-anim passthrough, fused-SSE2 parallel
  `FrustumCull` + zero-word-skip `FetchVisibility` + `rol 4` occlusion hash fix, Slate UI
  `TickWidgetsRecursively` subtree pruning and `SlatePrepass` reorder, O(1) `FName` and
  `FindFunctionByName`, stasis timer parking, movement-gated base/HUD overlaps, cached
  `CalcAABB`/`FindFloor`, and `loadfix.rs` (`AddUniqueImpl` -> `Emplace`, `Content/` directory
  index, ASCII `Stristr`, cutting cold map load from 2.5–4 min to `62.5–83.5 s`).
- **Server browser, join & combat client (`browserfix.rs`, `modsync.rs`, `hitreg.rs`, `livemods.rs`):**
  pinned `gameaddr=<our host>` query lists our cluster servers in **~0.6 s** without requiring
  Password Protected; `CancelQuery` + `RefreshServer` pauses Steam's internet scan one screen
  below the viewport and fetches rows on demand as you scroll (no 5,000-server router flood);
  `modsync.rs` reads `MOD*_s` from `A2S_RULES` and calls `SubscribeAndInstall` before opening
  so mods auto-install; handover reconnects stop the list search, drop stale cached Steam IDs,
  and wait for the new server's `OWNINGID`; client net speed is raised to `1 MB/s` on our
  servers; `hitreg.rs` hooks `AShooterProjectile::OnImpact` to report client-seen arrow hits
  to the server's hit judge.

## Dedicated server fixes & live mods (`crates/arkfix`, `crates/livemods`, `crates/arkhook`)

`libarkfix.so` and `liblivemods.so` run on every Linux map server alongside `libjemalloc.so.2`
(`-ansimalloc`, `dirty_decay_ms:0,muzzy_decay_ms:0`), kernel `zswap` (`zstd` + `zsmalloc`),
and post-boot cold-page reclaim (`ark-reclaim-cold`). Both libraries hot-swap in-process
between frames with zero server restart and zero player disconnect (`crates/arkhook` atomic
indirect-jump registry + `crates/arkfix/src/hotswap.rs` single-binary `LD_PRELOAD` host /
`dlopen(RTLD_LOCAL)` payload: `~80 ms` for `arkfix`, `~50 ms` for `livemods`), and
`crates/arkfix/src/crashlog.rs` logs exact faulting signal, RIP, module+offset, and backtrace
on any fatal signal. Every patch verifies target prologue bytes before hooking and can be
toggled live via `arkfix_enabled` / `arkfix_mask` for A/B benchmarking:

- **Lock-free `jemalloc5` + `zswap` cold-page compression:** patches `FMallocAnsi::IsInternallyThreadSafe`
  (`0x1b542f0`) to skip `FMallocThreadSafeProxy`'s global mutex, returns freed map-load
  buffers to the OS, and compresses cold load-time-only pages 3.38× in RAM (`21.48 GB`
  physical RAM across all 6 maps vs `45.1 GB` stock).
- **O(1) incremental persistent tick manager & direct dispatch:** replaces `FTickTaskManager::StartFrame`'s
  272-sublevel scans, `FillLevelList` rebuilds, `FastPath` copies, `TGraphTask`/`FGraphEvent`
  barriers (including `TG_PostPhysics`/`TG_PostUpdateWork` and topologically promoted
  same-group prerequisite chains), and 2,448/tick `QueueNewlySpawned` loops with incremental
  dense lists and active-level-only contexts.
- **Observation-driven adaptive tick & 10 Hz repopulation (`adaptive.rs`, `BIT_ADAPTIVE_TICK` + `BIT_FAST_REPOP`, on by default):**
  keeps players, singletons, clocks, Matinees (so day/night clocks stay exact at `10.80` vs
  `10.81` game-s/s), `bPendingNetUpdate` actors, and everything within **150 m** of any player
  at full **120 Hz**; steps `150–240 m` actors down to `60/30/15 Hz` with exact accumulated
  `DeltaSeconds`; runs escaped-stasis actors beyond `240 m` at `5 Hz`; and rate-limits
  `AShooterGameMode::CheckForRepopulation` from `120 Hz` to `10 Hz` — cutting **~40% of
  game-thread instructions per tick** (`0.78M` vs `1.30M` at 30p@120Hz, **~44%** with active
  dinos; worst-tick spikes `25–93 ms` vs `67–442 ms`).
- **Empty async PhysX & dead headless work removal:** skips simulating/synchronizing empty
  `PST_Async` (`scene[1]`) in `FPhysScene::StartAsync`, tunes `dynamicTreeRebuildRateHint=100`
  (keeping `eSAP`), skips 138 dead sublevel `AWorldSettings` and headless visual/camera
  ticks, and separates 152 inactive `FSkeletalMeshComponentEndPhysicsTickFunction` ticks.
- **Stasis, engine hot paths & forked autosaves (`save.rs`):** parks `SetTimerForNextTick`
  Blueprint busy loops on stasised actors (`AActor::bStasised`, `+0x88` bit `0x40`),
  movement-gates `TickStasisForCharacter` octree overlaps (`>250 cm` immediate / `0.75 s`
  stationary), indexes `GNames` in O(1), flattens `UClass::FindFunctionByName`, runs
  `DuringPhysxTick`'s inline `FUnstasisRangeCheck`, caches `NumberOfCores` and `SYS_gettid`,
  slows `RTHeartBeat` to 250 ms, and serialises autosaves in a `fork()`ed child (`140–230 ms`
  vs `1.16 s` game-thread freeze).
- **Rejoin after a crash:** `AShooterGameMode::PreLogin` cleans up a rejoining account's
  half-open dead connection instead of refusing login for the 5-minute (`300 s`)
  `ConnectionTimeout` ([docs/server.md](server.md)).
- **Live mods, combat sync, hitboxes & payload broadcast (`crates/livemods`):** driven by
  zero-poll `inotify` (`watch.rs`, cutting `liblivemods` GT share from `11.5–13.4%` to
  `2.1–3.0%`). Raises server `MaxClientRate`/`CurrentNetSpeed` to `1 MB/s`, replicates nearby
  characters at `1000 Hz` within `150 m`, and enables live dedicated-server skeletal animations
  and PhysX kinematic hitboxes (`netrate.rs`: mesh tick/kinematic flags + `LastMeshGameplayRelevantTime`);
  fixes crossbow/longneck reload-stuck drops (`weapons.rs`); judges client-reported arrow hits
  against real server arrows with wild-creature packmate hit hold (`hitreg.rs`); live-mounts
  mods (`mount.rs`), runs wild dino census (`census.rs`) and analytics taps (`analytics.rs`),
  and broadcasts client payload updates (`payload_ver.rs` + `sync.rs`).

## Shader translation (`crates/dxbc`)

`decode.rs` reads DXBC; `spirv.rs` translates each instruction to SPIR-V following
D3D11's rules where Vulkan's differ (denormals in compares, saturating float to int,
unwritten outputs read 0, fused multiply-add like NVIDIA's D3D compiler, inf*0 kept as
NaN, robust out-of-range reads, vertex inputs matched by semantic). `unreal.rs` reads
Unreal's D3D11 shader code (resource tables and parameter maps) and writes the Vulkan
renderer's `FVulkanShaderHeader`, whose layout came from the exe's own reader
(`pdbscan disasm`). Proof lives in `difftest` (D3D11 vs ours on the same GPU, value by
value), `vkcheck` (the driver builds a pipeline), `ueconvert` and `enginecheck` (the
exe's own reader functions take the result back).

`crates/vkrhi` is our own Vulkan core with D3D11-style binding slots, kept as the
fallback renderer and for replacing hot methods one at a time.

## Benchmark (client and server)

With `-arkbench` (`bench.rs`) the DLL replaces `UGameEngine::Tick` in the engine's vtable
(the slot is found by matching the function's address, so one DLL fits both exes). Each
tick it runs due steps of `ark-bench.txt`, then the real Tick, timed. Console commands go
through the local `APlayerController::ConsoleCommand` on the client and the server's own
RCON (`crates/arkrcon`) on the dedicated server. Recordings combine the tick times, process CPU
and memory, the renderer's counters, and the sampler.

## Sampler

`sampler.rs` suspends the game thread (and render thread) about once a millisecond on a
high-resolution timer, walks the stack with the exe's own unwind tables
(`RtlLookupFunctionEntry`/`RtlVirtualUnwind`), and counts every exe function on it. It
never allocates while a thread is suspended, and a watchdog resumes a thread if a walk
stalls. Names come from the PDB at report time.

## Reading the game (`crates/arkpdb`)

`pdbscan` answers layout questions from the PDBs: `find`, `class` (fields with offsets,
virtual methods with slots), `enum`, `vtable` (each slot and the method in it),
`disasm` (with symbol names on every call and global, and the text of every string
literal), `xref` (every function whose code uses a string containing some text), `modules`.
