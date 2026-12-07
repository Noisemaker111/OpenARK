# How ark-render works

## Getting in

Both `ShooterGame.exe` and `ShooterGameServer.exe` import `d3d11.dll`. Windows looks in
the exe's folder before System32, so our `d3d11.dll` loads into either one (the same door
DXVK uses). It exports what the system DLL exports and forwards each call to the real
`C:\Windows\System32\d3d11.dll`, so the game still draws with its own D3D11 renderer.

On load (`DllMain`, `lib.rs`) it works out which exe it is in and reads that exe's PDB
for public symbols (name to address). With no `-vulkan` or `-arkbench`, the client gets
timing wrappers on its renderer at the first D3D11 device (below), which also save each
shader the game creates to `ark-render-shaders/`; the server is left alone.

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
- **Client game-thread CPU fixes (`cpufix.rs`, disable with `-noarkcpufix`):** six
  PDB-resolved, prologue-verified x64 detours in `ShooterGame.exe` (including near-trampoline
  RIP-relative `disp32` relocation): O(1) open-addressing `FName` ANSI+Wide index, wait-free
  `UClass::FindFunctionByName` dispatch table, movement-gated `TickStasisForCharacter`
  octree sphere queries, and `FTimerManager::InternalSetTimerForNextTick` / `Tick` stasis
  busy-loop parking (`AActor::bStasised` at `+0x90` bit `0x40`).

## Dedicated server fixes (`crates/arkfix`)

`libarkfix.so` is preloaded into every Linux map server by `ark-panel`'s generated
`start.sh` alongside `libjemalloc.so.2` (`-ansimalloc`, `dirty_decay_ms:0,muzzy_decay_ms:0`),
backed by built-in kernel `zswap` (`zstd` + `zsmalloc`), and
post-boot cold-page reclaim (`ark-reclaim-cold`). Every patch verifies the target
function's prologue bytes before hooking and can be toggled live via `arkfix_enabled` /
`arkfix_mask` for A/B benchmarking:

- **Lock-free `jemalloc5` + `zswap` cold-page compression:** patches `FMallocAnsi::IsInternallyThreadSafe`
  (`0x1b542f0`) to skip `FMallocThreadSafeProxy`'s global mutex, returns freed map-load
  buffers to the OS, and compresses cold load-time-only pages 3.38× in RAM (`21.48 GB`
  physical RAM across all 6 maps vs `45.1 GB` stock).
- **O(1) incremental persistent tick manager & direct dispatch:** replaces `FTickTaskManager::StartFrame`'s
  272-sublevel scans, `FillLevelList` rebuilds, `FastPath` copies, `TGraphTask`/`FGraphEvent`
  barriers (including `TG_PostPhysics`/`TG_PostUpdateWork` and topologically promoted
  same-group prerequisite chains), and 2,448/tick `QueueNewlySpawned` loops with incremental
  dense lists and active-level-only contexts.
- **Empty async PhysX & dead headless work removal:** skips simulating/synchronizing empty
  `PST_Async` (`scene[1]`) in `FPhysScene::StartAsync`, tunes `dynamicTreeRebuildRateHint=100`
  (keeping `eSAP`), skips 138 dead sublevel `AWorldSettings` and headless visual/camera
  ticks, and separates 152 inactive `FSkeletalMeshComponentEndPhysicsTickFunction` ticks.
- **Stasis & engine hot paths:** parks `SetTimerForNextTick` Blueprint busy loops on stasised
  actors (`AActor::bStasised`, `+0x88` bit `0x40`), movement-gates `TickStasisForCharacter`
  octree overlaps (`>250 cm` immediate / `0.75 s` stationary), indexes `GNames` in O(1),
  flattens `UClass::FindFunctionByName`, runs `DuringPhysxTick`'s inline `FUnstasisRangeCheck`,
  caches `NumberOfCores` and `syscall(SYS_gettid)` in TLS, and slows `RTHeartBeat` to 250 ms.
- **Rejoin after a crash:** `AShooterGameMode::PreLogin` cleans up a rejoining account's
  dead connection instead of refusing the login for 5 minutes (docs/server.md).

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
RCON (`rcon.rs`) on the dedicated server. Recordings combine the tick times, process CPU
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
