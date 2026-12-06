# The dedicated server: using far less CPU and memory

Goal: an ARK: Survival Evolved dedicated server that needs a small fraction of the CPU
and memory it does today, for the same world, with nothing players can notice.

"100x less" is the target, and it is honest to say where it can and can't come from:

- **An empty server** can get close: today it keeps simulating at 10–120 ticks a second
  for nobody. The server already has a switch that drops an empty server to 3 ticks a
  second (below), and the DLL can go further. Most hosted servers are empty most hours.
- **A busy server** is bounded by real work: creatures that are near players, structures
  that decay, saves. There the method is to measure which functions cost the most and
  make them do less, one measured step at a time. Big factors are possible on specific
  costs (saves, idle creatures, structure checks); the whole tick won't fall 100x.

## What the server spends on (from the binary; see findings.md)

- **Simulation on one thread:** creature AI and movement, structures (decay, damage,
  support checks), Blueprint logic, buffs, crops. Stasis already freezes what is far from
  every player; anything that opts out of stasis costs every tick.
- **Replication:** already parallel per connected player (`ServerReplicateActorsParallel`).
- **Saves:** `SaveWorld` serialises the whole world; reported as a freeze on busy servers.
- **Memory:** every structure and creature is a full actor with components;
  `-structurememopts` exists to trim structures.

## Levers, in the order to try them

Every lever gets a before/after `run.ps1 -Server` measurement; keep only what helps.

1. **Measure first.** `tools\bench\run.ps1 server-idle -Server` records ticks per second,
   work per tick, CPU cores and memory with nobody on. `server-save` records what a
   save costs. `-profileserver` adds the server's own per-tick-group report.
2. **Empty-server switch, free:** `-nitradotest2` drops an empty server to 3 ticks per
   second (`UGameEngine::GetMaxTickRate`, `GAllowDedicatedServerToLowerMaxFPSWhenNoneConnected`).
   World time still advances with each tick's delta, so crops and timers keep running.
   To check in game: creature and physics behaviour after an empty stretch.
3. **Tick rate under load:** `NetServerMaxTickRate` (Engine.ini) sets the busy rate, clamped
   10–120. Lower costs proportionally less CPU; too low and players see rubber-banding.
4. **Wild creature count:** `DinoCountMultiplier`, and `-NoDinos` as the measuring stick
   for what wild creatures cost at all.
5. **Structure and memory switches:** `-structurememopts`, `-UseStructureStasisGrid`.
6. **DLL patches on the server, guided by the sampler:** the benchmark names the hottest
   functions on the server's game thread. Each patch makes one of them do less (skip work
   for actors no player can see, stop ticking what can't change, sleep instead of
   spinning when empty), measured before and after.
7. **Sleep when empty:** past the 3 Hz switch, the DLL can lower the empty-server tick
   further or skip whole tick groups while nobody is connected, as long as world time
   still advances.

## Measured so far (VPS, Linux server build, TheIsland, nobody connected)

| Setup | CPU | RAM |
| --- | --- | --- |
| Default | 72% of one core | 5.7 GB |
| `-nitradotest2` (panel: "Save CPU while nobody is on") | 5% of one core | 5.9 GB |

The empty-server lever is proven on the real server: about 14x less CPU. Memory is the
next big cost (5.7 GB for an empty world).

## The bench (Dec 2026, live Linux server, 6 maps, VPS)

`tools/bench/bench.sh` runs on maps that are already up, all at once, in about 2.5
minutes. `libarkbench.so` (preloaded through a unit drop-in, `bench.sh setup`) wraps
UGameEngine::Tick's call to UWorld::Tick: it times every tick, adds fake players
(`TickStasisForCharacter(world, NULL, spot)`, what a real player's character calls every
tick), and sets the idle switch and the busy tick rate live from a control file.

Per map, 30 fake players spread over the map: 5–22 ms of work per tick at the stock 30
ticks/s, 20–60% of a core, worst ticks 0.4–0.7 s. Empty: stock 37–61% of a core, ours
(idle mode) 5–8%. Six maps: 33 GB.

**Latency.** The server's part of hit registration is the gap between ticks: a shot or a
move waits for the next tick to be applied and for the tick after it to be replicated.
`tickrate.sh` (The Island, 30 fake players):

| Busy tick rate | Ticks/s | Work/tick | Gap (server wait) | CPU |
| --- | --- | --- | --- | --- |
| 30 (stock) | 29.9 | 5.2 ms | 33.7 ms | 20% |
| 60 | 53.1 | 8.8 ms | 19.0 ms | 55% |
| 120 | 110.6 | 5.7 ms | 9.1 ms | 73% |

**Same game at any tick rate.** `same-game.sh` reads the world clock and the in-game day
from the server's memory: per real second, world time advances 1.0000–1.0002 s and the day
21.76–21.99 game seconds at 30 and 120 ticks/s with `libarkfix.so` enabled. The game
advances by elapsed time, not by ticks.

## Measured busy-load and RAM wins (Dec 2026, VPS, 6 live maps)

`crates/arkfix` (`libarkfix.so`, preloaded by `ark-panel`) plus modern `libjemalloc.so.2`
(`-ansimalloc`, `dirty_decay_ms:0,muzzy_decay_ms:0`, with `FMallocAnsi::IsInternallyThreadSafe`
patched to skip `FMallocThreadSafeProxy`'s global mutex) and `MemoryKSM=yes`:

**Busy tick cost (30 fake players @ 120 Hz, alternating `fixes-ab.sh` on the same map):**

| Map | Stock game thread / CPU | With `arkfix` + lock-free `jemalloc5` | Improvement |
| --- | --- | --- | --- |
| The Island | 5.44 ms / 66% (3.22–3.53 ms A/B on jemalloc5) | **1.91–2.05 ms / 33–36%** (p99 17–29 ms) | **~2.7× faster vs stock** (-41% A/B) |
| Ragnarok | 5.45–5.85 ms / 75–77% (p99 48–127 ms) | **3.37–3.42 ms / 49–50%** (p99 25–28 ms) | **-40% game thread, -35% CPU** |
| Extinction | 2.45–2.82 ms / 39–53% | **1.53–2.08 ms / 25–31%** (p99 9 ms) | **-31–46% game thread** |
| Genesis Part 2 | 6.00–7.00 ms / 82–90% | **4.17–4.66 ms / 59–63%** | **-31–33% game thread** |

**6-map cluster RAM (47 GiB VPS, all 6 maps loaded simultaneously):**

| Map | Stock `FMallocBinned` (RSS + Swap) | Lock-free `jemalloc5` (PSS, 0 Swap) | Saved |
| --- | --- | --- | --- |
| The Island | 5,871 MB | 4,131 MB | -1,740 MB (-29.6%) |
| Ragnarok | 6,423 MB | 4,618 MB | -1,805 MB (-28.1%) |
| Aberration | 5,785 MB | 3,837 MB | -1,948 MB (-33.7%) |
| Extinction | 5,361 MB | 3,385 MB | -1,976 MB (-36.9%) |
| Genesis Part 1 | 7,617 MB | 5,997 MB | -1,620 MB (-21.3%) |
| Genesis Part 2 | 14,067 MB | 12,934 MB | -1,133 MB (-8.1%) |
| **All 6 maps** | **~45,124 MB (+2.5–8 GB swap)** | **34,902 MB PSS (0 MB swap, 11 GiB avail)** | **-10.2 GB (-22.7%)** |

What moved the needle most (each measured in isolation with `arkfix_mask` + frame-pointer `perf`):
- Parking non-looping `SetTimerForNextTick` (`rate == 0`) Blueprint busy loops on stasised actors (`AActor::bStasised` at `+0x88` bit `0x40`; cut `FTimerManager::Tick` from 75.5% of `UWorld::Tick` to <1.5%).
- Modern `libjemalloc.so.2` (`-ansimalloc` + `FMallocAnsi::IsInternallyThreadSafe` patch): returns freed map-load pools to the OS instead of leaking via glibc `valloc()`/`brk()` and removes the global `FMallocThreadSafeProxy` mutex.
- Direct game-thread tick dispatch (`FTickTaskLevel::QueueAllTicks` / `RunTickGroup`), zero-copy `StartFrame`, O(1) `FName` index, wait-free `UClass::FindFunctionByName`, inline `DuringPhysxTick`, cached `NumberOfCores`, and TLS-cached `SYS_gettid` via `syscall@plt` GOT.

## The Linux server build has no symbols

The VPS runs the native Linux server (`ShooterGame/Binaries/Linux/ShooterGameServer`,
stripped ELF), which the panel manages. Everything in this repo that reads the game
through a PDB (the DLL, the benchmark, the sampler) works on the Windows server build
only. To profile or patch the server the VPS actually runs, the options are: run the
Windows server under Wine on the VPS (keeps the PDB and the DLL), or map the Linux
build's functions from the Windows PDB by matching code. Switches and settings, which
need no symbols, work on both.

## Hosting with it

The owner's server runs on the VPS through the web panel ([panel.md](panel.md)).
The rest of this section is for a Windows host.

When the owner hosts for real: a separate server install (SteamCMD, app 376030) keeps the
game and the server apart, and its own `Saved\` folder. Copy `d3d11.dll` into its
`ShooterGame\Binaries\Win64\` (the server imports d3d11.dll from there like the client),
start `ShooterGameServer.exe` with the chosen switches, delete the DLL to go back. Whether
BattlEye on the server tolerates the DLL is untested; unofficial servers can run
`-NoBattlEye`.

## Not done yet

- No server run yet; every number above is from reading the binary.
- Load with real players: the bench covers an empty server and saves; a loaded world
  needs the owner's save or a session with players, then `run.ps1` against that world.
