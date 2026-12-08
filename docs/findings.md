# What makes ARK slow: findings from the shipped binaries

Everything here was read from `ShooterGame.exe` / `ShooterGameServer.exe` and their PDBs
(build 21291776, Steam, December 2026) without running the game: public symbols (211k
client, 204k server), class layouts from the PDB type stream, every call site that reads
a command-line switch, writes to engine globals, and disassembly of the functions that
decide threading. Each finding says how it was found so it can be re-checked after a
patch. What players report comes last and is marked as reported, not proven.

## Client

**Bases cost draws, one structure at a time.** Neither exe has any instanced, merged or
batched structure type: every `APrimalStructure` is its own actor with its own static
mesh component, so every wall and foundation is at least one draw per pass (base pass,
depth, each shadow cascade). Found by searching all symbols for instancing, merging and
proxy types on structures; the only instancing is foliage
(`UHierarchicalInstancedStaticMeshComponent`) and generic instanced meshes.

**The D3D11 renderer is already multi-threaded.** `FD3D11DynamicRHI`'s constructor sets
`GRHISupportsRHIThread = 1` and `GRHISupportsParallelRHIExecute = 1`;
`FEngineLoop::PreInit` turns the RHI thread on unless `-norhithread`. Parallel rendering
cvars exist (`r.ParallelInitViews`, `r.ParallelShadows`, `r.RHICmdUseParallelAlgorithms`).
So Vulkan does not add render threads; what it can lower is the driver's CPU cost per
draw, which matters exactly where draws pile up (bases). Found from writes to those
globals and the `PreInit` disassembly.

**Single-player runs the server on the game thread.** Single-player is a listen server
in the same process (`?listen`), so creature AI, movement, structures and Blueprints share
the game thread with the client's own work. Physics already runs in parallel
(`UEngine::Init` sets `GIsExtendedParellelPhysics` and `GIsUsingSimplifiedPhysicsGraph`).

**The engine predates Unreal's later scaling work.** No GC clusters (`FUObjectCluster`),
no `ReplicationGraph`, no network object list, no `USignificanceManager`, no HLOD
actors. Garbage collection walks every object; there are few knobs
(`gc.MinDesiredObjectsPerSubTask` is the only `gc.` cvar).

**Settings that only touch far-away creatures** (no visible change up close), applied in
`UShooterGameUserSettings::ApplySettings`: `bUseSimpleDistanceMovement`,
`bAllowAnimationStaggering`, `bLowQualityAnimations`.

**Per-object constants are visible to the renderer.** Every uniform buffer carries its
layout (`FRHIUniformBuffer::Layout`, whose `Name` tells the per-object "Primitive"
buffer apart; `FPrimitiveUniformShaderParameters` is 272 bytes with `LocalToWorld`
first). On the Vulkan renderer the buffers keep their bytes on the CPU
(`FVulkanUniformBuffer::ConstantData`). That makes instancing possible inside the
renderer: a run of draws that differ only in Primitive can become one instanced draw.

## Launch switches

The full lists of switches each exe reads, with the function that reads each, are in
[switches-client.txt](switches-client.txt) (279) and [switches-server.txt](switches-server.txt)
(298). Found by finding every call to `FParse::Param` / `FParse::Value` and the string
passed to it.

- `-useallavailablecores` and `-high`, the most repeated fps tips, are read by neither
  exe. The `USEALLAVAILABLECORES` string sits next to the shader compiler and no code
  loads its address.
- `-usehyperthreading` is real: `FWindowsPlatformMisc::NumberOfCores` then returns logical
  processors instead of physical cores, which sizes the engine's worker threads.
- `-sm4` / `-dx10` (older shader model) and `-nomansky` (simpler sky) trade picture for speed.
- `-structurememopts` sets `GStructureMemOpts`; `-lowmemory` sets `GLowMemoryMode`;
  `-nogpuparticles`, `-notexturestreaming`, `-noblockloads` exist; effects to be measured.
- `-vulkan` picks the engine's Vulkan renderer (unusable without this mod: ARK cooked
  only D3D11 shaders). `-savevulkanpsocacheonexit` keeps its pipeline cache.

## Server

**Replication is already parallel per player.** `UNetDriver::TickFlush` calls
`ServerReplicateActorsParallel`, which dispatches one `FParallelNetConnectionTask` per
connection. The usual "the server uses one core" is only true of the simulation and the
save. Found from the vtables (`ServerReplicateActors` at +0x260, the parallel one at
+0x268, called when the driver is a server) and the function's calls.

**Tick rate and the empty-server switch.** `UGameEngine::GetMaxTickRate` takes the net
driver's tick rate clamped to 10–120 Hz (`NetServerMaxTickRate` in Engine.ini). If the
server was started with `-nitradotest2` (sets `GAllowDedicatedServerToLowerMaxFPSWhenNoneConnected`
in `FEngineLoop::PreInit`) and no client is connected, it returns 3 Hz instead. Found
in the disassembly of both functions.

**The server ships a profiler.** `-profileserver` (`FServerProfiler::StartFrame`) writes
`PerfReports/*.perfreport`: time per tick group and "SPIKE FRAME" dumps.

**Other server switches worth measuring:** `-nodormancythrottling`, `-UseStructureStasisGrid`
(`GUseStructureStasisGrid`, read in `AShooterGameMode::InitGame`), `-StasisKeepControllers`,
`-PreventHibernation`, `-NoDinos`, `-structurememopts`, `-UseDynamicConfig`.

**Stasis is the existing big saving.** Actors away from players are put into stasis
(not ticked): `AActor::bStasised`, a stasis grid, per-class opt-outs (`bPreventStasis`),
and scaling of the creature stasis range with player count
(`GNPCNetworkStasisRange*`). Creatures or structures that opt out of stasis cost every tick.

**A world save is a 1.16 s game-thread freeze, nearly all serialisation.** Measured
2026-12-07 on a testmap from The Island's save (Linux server, three `SaveWorld`s, livemods'
game-thread sampler, `crates/livemods/src/sampler.rs`): 3,483 samples at 1 ms, all under
`AShooterGameMode::SaveWorld`. 87% is `WorldSerializedObject::SerializeHeaders` ->
`UObject::Serialize` -> `UStruct::SerializeTaggedProperties` (tags, default comparisons);
about 16% is `memmove` (much of it `TMemoryWriter` growing its buffer); 1.3% `madvise`
(jemalloc with `dirty_decay_ms:0`). The live maps autosave every 15 min
(`AutoSavePeriodMinutes`), so everyone on a map freezes ~1 s four times an hour
(The Island's diagnostics: 1.08-1.15 s ticks at each save). Trimming copies saves at most
~0.2 s; removing the freeze means serialising off the game thread.

**A fork-based save costs the game thread ~35 ms per GB of the map's memory.** Measured
2026-12-07 on a testmap of The Island's live save with 30 fake players (arkfix
`save.rs`): stock autosaves 0.98-1.25 s; forked ones 140-230 ms, all of it `fork()`
copying page tables (`copy_present_pte`, bpftrace: 140 of 141 ms in `copy_page_range`
for 4.3 GB). Pushing half the memory into zswap first changed nothing (swap entries cost
the same per page). jemalloc `thp:always` got only 190 MB of 4.4 GB into huge pages
(`dirty_decay_ms:0` purges split them), so it doesn't shrink the copy. The child writes
the file 1.5-2 s later. The background save and a stock save two seconds after it hold
the same objects in all 708 classes; the map restarted from the background save with all
tames, players, items and structures and the same 27,644 wild dinos.

**The 100-250 ms hitches with players on are the VPS host freezing the whole VM.** The
live Island's diagnostics (2026-12-07, the only map with players that day): 568 hitches
in 2.75 busy hours, one every ~18 s, median 140 ms, 504 of them with less than half the
tick inside any tick group. A testmap with 30 fake players shows the same between its
saves. Splitting each slow tick with bpftrace (sched_switch, a 997 Hz profile, do_swap_page):
some are "running" 180-290 ms by the guest's scheduler yet get 1-2 profile samples (the
CPU itself wasn't running), the rest sleep 100-120 ms in `physx::shdfnd::SyncImpl::wait`
for PhysX workers that stopped the same way; no swap-in, no reclaim. `vmpause.c`
(SCHED_FIFO sleepers, one per CPU) sees wakes 20-450 ms late on most of the 12 CPUs at the
same millisecond, 19-40 times a minute, with no direct reclaim or compaction over 20 ms in
the guest. From outside, TCP connects from the PC to port 443 stall in the same windows
and all complete as the inside freeze ends (to the millisecond after the 0.56 s clock
offset). The host reports no steal time (`/proc/stat` steal is 0), so this is the only
view of it. Fix is hosting: dedicated CPUs, not anything in the server.

**Re-checked 2026-12-07 against the memory explanation (swap, THP compaction, KSM): the
host still explains it; memory does not.** The host stops single vCPUs far more often than
the whole box: each of the 12 vCPUs is stopped 20-660 ms about 70 times a minute (5.3% of
all CPU time), besides 13-17 whole-box freezes a minute. The kernel's `timerlat` tracer
shows the timer interrupt itself arriving 20-205 ms late with thread latency equal to it,
which a guest can only cause with interrupts off for that long. Across every whole-box
freeze, allocation stalls, compaction, swap-in, swap-out and PSI memory moved no more than
their average (`vmpause.c` prints them per freeze). Turning guest memory features off in
interleaved 30 s windows (8 rounds each) changed nothing beyond the noise: late timer
interrupts per window were 330 normal, 291 with KSM stopped, 451 with the balloon's
free-page reporting unbound. Attribution of every >100 ms tick on the six live maps over
5 minutes (`vmpause.sh`, idle maps): 43 their own vCPU stopped, 22 game work on the CPU
(13 of them Genesis, 130-160 ms in PrePhysics), 2 major page faults, 0 blocked. The
cumulative `allocstall`/`compact_stall`/refault counters since boot come from a Qwen4
`llama-perplexity` run that streamed a model through the page cache (00:00-01:30, 350 MB/s
page-in), not from the maps. KSM was costing 37% of a core for 117 MB net and is off.

**Our own load does not cause the stops (2026-12-07 21:50Z).** Guest at ~4 of 12 cores
busy, 20 s `vmpause` windows alternating with six extra `nice 19` busy loops: single-vCPU
stops 11.1% / 12.8% of CPU time without them, 10.0% / 10.7% with them; whole-box freezes
9-16 without, 1-3 with (busy vCPUs don't halt, so the host has none to wake late). The
host takes vCPUs away for its own reasons (other tenants on shared cores); no guest load
level, including a map over 100% of a core, explains it. Guest idle is plain HLT
(`cpuidle` driver none); `cpuidle_haltpoll` could trim the whole-box part (needs a reboot),
not the per-vCPU stops, which only dedicated cores remove.

**The VPS is in Berlin (ipinfo.io), 98-163 ms from the owner's PC in Detroit (avg 131 ms).**
OVH Beauharnois and Vint Hill answer in 22-23 ms from the same PC. Hosting options with
prices: `~/.claude/research/2026-12-07-ark-hosting.md` (bare metal OVH SYS-1 in
Beauharnois, 6 cores at 4.5 GHz with 64 GB, $44 a month).

**Genesis' game-work hitches are world hazards ticking with nobody near (2026-12-07).**
On a copy of Genesis 1's save with nobody on, 88% of slow-frame samples sat under
`APrimalBuff::Tick`. Per class (bpftrace on the copy's own binary): `Buff_UnderwaterCyclone_C`
took 12.6 s of game thread in 5 minutes, 446 ticks over 5 ms, the worst 202 ms. Its 28
instances each run `UVictoryCore::ServerOctreeOverlapActors` (group 3, radius 160 or 615 m)
that returns up to 1,500 actors, all stasised, then walk them in Blueprint. Every hazard
seen (underwater cyclones, cyclone and bubble boxes, volcano eruptions) is a buff with no
instigator and no target, so the engine never stasises it. arkfix now skips the tick of
such a buff (base `APrimalBuff::Tick`, no native override) while no player was within
1 km of it in the last 30 frames (`crates/arkfix/src/lib.rs`, 6c; bit 21). A/B in one
process, the bit flipped every 2-3 minutes (`sudo tools/bench/arkfix-ab.sh <testmap> 21`):
game thread on CPU 7.5% -> 4.2% (3 rounds of 120 s), slow frames 104 -> 62 per 140 s and
the time spent in them 5.5 s -> 1.7 s, the buff tick's share of slow frames 58% -> 0; the
slow frames left are the host's stops (futex wake and wait calls). Hitch counts alone don't
show it: host stops swing them 28-204 per 3 minutes either way.
Promoted 2026-12-07 in build 297c2874: Genesis and The Island handed over fine; Ragnarok's
standby died (SIGSEGV) 4 s after its handover and rolled back. The same build on a Ragnarok
copy ran 17 min under gdb, then a supervised handover, autosave and 600 s, with no crash, so
the live crash is not reproduced; live maps are back on 1f219f89.
It crashed the same way on 2026-12-08 (`addr=0x350 rip=0x299f5a7`, 4 s after the delta
handover): `AWorldSettings::Tick` sweeps one of its six `UnstasisSet`s (raw `AActor*`, not GC
references) each tick and reads `Actor->StasisCheckComponent->OctreeFlags` with no check. Stock
code only adds actors whose `StasisCheckComponent` is set and removes them in
`Stasis`/`Destroyed`/`UninitializeComponents`. The delta load breaks that: `UWorld::LoadFromFile`
destroys any live actor a save object names (Linux 0x2994065..0x29940da, `FindObjectByPath` then
`DestroyActor`), on a world that already began play and with `bActorsInitialized` cleared, which
stock ARK only does before any actor is in the set. The split puts DayCycle, both
`ShooterGameState`s and `TestGameMode_C` in both files on Ragnarok and Genesis alike. A stale entry
then points at an actor the GC freed (jemalloc's `dirty_decay_ms:0` hands the page back zeroed) or
whose `StasisCheckComponent` it nulled. `crates/arkfix/src/unstasis.rs` now checks each entry
against `GUObjectArray` and skips dead ones, logging the first 20 with their class, so the next
handover names the actor. No core was kept (apport drops non-package crashes).

**Admin commands run through RCON with a cheat manager.** `RCONClientConnection` holds a
`UShooterCheatManager` and calls its `ProcessConsoleExec` (vtable +0x1F8), so every admin
command works over RCON; the benchmark uses that path on the server.

## What players report (not proven here)

- Steam, last 300 English negative reviews of ASE (Sep–Dec 2026): 26 (9%) name fps,
  lag or optimisation; 44 (15%) bugs or crashes; 62 (21%) either. ASE 80% positive of
  257k reviews; Ascended (the UE5 remaster) 60% of 61k.
- Fps falls with base size: "3 story metal building and my fps tanked from 80 to 20"
  (r/ARK, 2023); near a base "none of my CPU cores is at 100%, the graphics card is bored
  with 10% load" (survivetheark forums, 2020). Both fit a single busy game thread.
- Server hosts point at structures, tames, turrets and saves, and fix them with limits
  and cleanup (DinoCountMultiplier, turret limits, cryopods, Structures Plus). The
  AsaApi "PerformaceGC" plugin for Ascended tunes GC and structure network rates from a
  server plugin, the same hooking method this project uses.
