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
- **Saves:** `SaveWorld` serialises the whole world on the game thread: 1.16 s on The
  Island (docs/findings.md). arkfix now serialises autosaves in a forked copy of the
  server (`crates/arkfix/src/save.rs`): the game thread pays only for `fork()` (140-230 ms
  on The Island, ~35 ms per GB of the map's memory, swapped or not). Admin/RCON saves and
  the save on shutdown stay as they were, because callers wait for those files. Each
  background save writes `<map>/background-save.json`; a child that dies or blocks is
  replaced by a stock save on the next tick. `ark save-census a.ark b.ark` compares two
  saves class by class. Profile any game-thread freeze on a testmap with
  `touch <state>/sampler.start` (optionally holding a function name to keep only samples
  under it), do the thing, `touch <state>/sampler.stop`, read `<state>/sampler.txt`;
  `slow <ms>` in `sampler.start` keeps only frames longer than that.
- **Host freezes:** the VPS host stops single vCPUs (each ~70 times a minute, 20-660 ms)
  and sometimes the whole VM; a tick that spans one is a 100+ ms hitch no tick group
  explains (about two thirds of map hitches). Swap, reclaim and compaction don't cause them
  (re-checked 2026-12-07). `bash tools/bench/vmpause.sh [s]` on the box (ssh my-server) says what
  every map hitch in that window was: its own vCPU stopped, page faults, game work or
  blocked, and what the kernel did across each whole-box freeze (docs/findings.md).
- **Memory:** every structure and creature is a full actor with components;
  `-structurememopts` exists to trim structures.

## Levers, in the order to try them

Every lever gets a before/after `run.ts --server` measurement; keep only what helps.

1. **Measure first.** `bun tools/bench/run.ts server-idle --server` records ticks per second,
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

The scripts (`bench.sh`, `tickrate.sh`, `fixes-ab.sh`, `same-game.sh`, `profile-linux.sh`,
`offcpu.sh`) share `tools/bench/lib.sh`: fake player spots, writing the control file
(`stats 1` with every bench setting; reset leaves it out, so a cluster that isn't being
benched writes no per-second lines and its stats files stop growing), and waits that
follow those per-second lines as the server writes them and end if the map stops. The
VPS copy lives in `~/bench` on the admin login: copy `tools/bench` there after a change
(`bench.sh setup` rebuilds the library; a map picks it up at its next restart).

`testmap-cost.sh <testmap> <map>` is the same row for one testmap (its bench name is
`test-<name>`), plus where the game thread's time goes by library and by our own
functions (`oursyms.mjs` names hot-swapped libraries, which perf can't). Compare
library shares, not whole-tick ms: the VPS's other load moves a testmap's tick by
±1.5 ms run to run.

`trial-ab.sh <testmap> <map> [players] [secs] [rounds] [wake] -- <name>=<bits> ...` is the
per-fix A/B: in one running testmap it turns each named set of `arkfix_mask` bits off with
gdb, every set measured against the all-on row just before it, and adds the game thread's
instructions per tick (`perf stat`), the work a fix removes, which the VPS's other load
barely moves. `wake` adds the active-dino load (everything within 240 m of a fake player
kept out of stasis). Start the testmap with `ARKFIX_TRIALS` naming any trial bit measured.
`same-game.sh test-<name>` checks a testmap's clocks.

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
patched to skip `FMallocThreadSafeProxy`'s global mutex), `MemoryKSM=yes` (off since
2026-12-07: 37% of a core for 117 MB), and built-in
kernel `zswap` (`zstd` + `zsmalloc`) with post-boot cold-page reclaim (`ark-reclaim-cold`):

**Busy tick cost (30 fake players @ 120 Hz, alternating `fixes-ab.sh` on the same map):**

| Map | Stock game thread / CPU | With `arkfix` (Wave 9) + `jemalloc5` + `zswap` | Improvement |
| --- | --- | --- | --- |
| The Island | 5.44 ms / 66–73% (p99 171–211 ms) | **1.05–1.09 ms / 21–22%** (p99 13.6–15.6 ms) | **5.2× faster game thread, 3.3× less CPU, 13× lower p99** |
| Ragnarok | 6.23–6.41 ms / 85–86% (p99 51–178 ms) | **1.52–1.67 ms / 28–30%** (p99 10.3–14.9 ms) | **3.8–4.2× faster game thread, 3.0× less CPU, 12× lower p99** |
| Extinction | 2.45–2.82 ms / 39–53% | **1.53–2.08 ms / 25–31%** (p99 9 ms, Wave 4 baseline) | **-31–46% game thread** |
| Genesis Part 2 | 6.29–6.57 ms / 87–90% | **2.27–2.62 ms / 36–41%** (p99 14.3 ms) | **2.8× faster game thread, 2.4× less CPU** |

Clock parity verified via `same-game.sh` on The Island (30 fake players @ 120 Hz): `world 0.9999 s/s`, `game-day 21.9436 s/s`.

**6-map cluster RAM (47 GiB VPS, all 6 maps loaded simultaneously):**

| Map | Stock `FMallocBinned` (RSS + Swap) | `jemalloc5` only (PSS) | `jemalloc5` + `zswap` (`zstd`, 3.38×) | Total Saved vs Stock |
| --- | --- | --- | --- | --- |
| The Island | 5,871 MB | 4,131 MB | 2,185 MB PSS (+1,872 MB compressed) | ~-3.1 GB |
| Ragnarok | 6,423 MB | 4,618 MB | 2,401 MB PSS (+2,212 MB compressed) | ~-3.4 GB |
| Aberration | 5,785 MB | 3,837 MB | 1,480 MB PSS (+2,387 MB compressed) | ~-3.6 GB |
| Extinction | 5,361 MB | 3,385 MB | 1,347 MB PSS (+2,055 MB compressed) | ~-3.4 GB |
| Genesis Part 1 | 7,617 MB | 5,997 MB | 2,360 MB PSS (+3,742 MB compressed) | ~-4.2 GB |
| Genesis Part 2 | 14,067 MB | 12,934 MB | 7,737 MB PSS (+5,474 MB compressed) | ~-4.7 GB |
| **All 6 maps** | **~45,124 MB (+2.5–8 GB swap)** | **34,902 MB PSS (11 GiB avail)** | **21.48 GB physical RAM** (17.10 GB PSS + 4.38 GB `zswap` holding 14.79 GB; **22.5 GB avail**) | **-23.6 GB (-52.4%, 2.1× smaller)** |

Post-reclaim 30-player 120 Hz stress on Ragnarok recorded only **2 major page faults over 20 seconds** (`2,356` ticks) with `1.52 ms` gt_cpu and `10.3 ms` p99, proving >50% of every map's memory is cold load-time-only data. Full stage breakdown and experiment ledger live in [PERF.md](PERF.md).

What moved the needle most (each measured in isolation with `arkfix_mask` + frame-pointer `perf` / `trial-ab.sh`):
- **O(1) incremental persistent tick manager & direct dispatch:** replaces per-frame 272-sublevel `TSet` scans, `FillLevelList` rebuilds, `FastPath` copies, `TGraphTask`/`FGraphEvent` barriers (including `TG_PostPhysics`/`TG_PostUpdateWork` and topologically promoted same-group prerequisite chains), and 2,448/tick `QueueNewlySpawned` loops with incremental dense lists and active-level-only contexts (`start_frame` self time dropped `3.30% -> 0.06%`).
- **Observation-driven adaptive tick & 10 Hz repopulation (`crates/arkfix/src/adaptive.rs`, `BIT_ADAPTIVE_TICK` + `BIT_FAST_REPOP`, on by default; [PERF.md](PERF.md) #28):** keeps players, singletons, clocks, Matinees (so day/night clocks stay exact at `10.80` vs `10.81` game-s/s, world `0.99–1.00 s/s`), `bPendingNetUpdate`, and everything within **150 m** (matching combat range) at full **120 Hz**; steps `150–240 m` down to `60/30/15 Hz` with exact accumulated `DeltaSeconds`; runs escaped-stasis actors beyond `240 m` at `5 Hz`; and rate-limits `AShooterGameMode::CheckForRepopulation` from `120 Hz` to `10 Hz` (`0.59 M` insn / `1.04 ms` saved per tick). Together they cut **~40% of game-thread instructions per tick** (`0.78 M` vs `1.30 M` at 30p@120Hz TheIsland, `-0.54 ms` gt_cpu; **~44%** with active dinos, `~1.4 M` insn saved) and drop worst-second p99 spikes from **67–442 ms to 25–93 ms**.
- **Zero-poll `inotify` in `livemods` & `arkfix` host (`crates/ark-server-abi/src/watch.rs`, `crates/arkfix/src/hotswap.rs`; [PERF.md](PERF.md) #27):** replaces per-tick `stat`/`open` polling of control files with one `inotify` watch per folder, cutting `liblivemods` game-thread share from `11.5–13.4%` to `2.1–3.0%` (`~0.53 -> ~0.11 ms/tick`).
- **Empty async PhysX scene & dead headless work removal:** skips simulating/synchronizing `PST_Async` (`scene[1]`, 0 actors) in `FPhysScene::StartAsync`, tunes `dynamicTreeRebuildRateHint=100` (keeping `eSAP`, which `perf` proved 3.2× faster than `eMBP` for 58k mostly-static bodies), skips 138 dead sublevel `AWorldSettings` and headless visual/camera ticks, and separates 152 inactive `FSkeletalMeshComponentEndPhysicsTickFunction` ticks (15 Hz probe, instant 120 Hz ramp on ragdoll/cloth).
- **Stasis & engine hot paths:** parks `SetTimerForNextTick` (`rate == 0`) Blueprint busy loops on stasised actors (`AActor::bStasised` at `+0x88` bit `0x40`), movement-gates `TickStasisForCharacter` sphere overlaps (immediate on `>250 cm` move, `0.75 s` stationary refresh), O(1) `FName` index, wait-free `UClass::FindFunctionByName`, inline `FUnstasisRangeCheck`, cached `NumberOfCores`, TLS-cached `SYS_gettid`, and 250 ms `RTHeartBeat` sleep.
- **Lock-free `jemalloc5` + `zswap` cold-page compression:** returns freed map-load buffers to the OS, skips `FMallocThreadSafeProxy`'s global mutex, and compresses cold load-time pages 3.38× in RAM via built-in `zswap` (`zstd` + `zsmalloc`) and `ark-reclaim-cold`.
- **GC working set kept across hot-swaps and joins (`crates/arkfix/src/ram/cold_sets.rs`):** the learned `ram/cold` sets pass to the next `libarkfix.so` generation through a process-scoped memfd; empty maps learn their own GC set; on 0 → ≥1 clients the busy set is faulted back in (`MADV_POPULATE_READ`) and the first busy GC is held to 15 s out so it lands first. Unit-proven (`vps.ts test arkfix`); the live empty → busy freeze has not been re-measured yet.
- **Batched UDP on the server's own socket (`crates/arkfix/src/netfast.rs`, off unless `ARKFIX_FAST_UDP=mmsg|gso|uring|uring-gso|baseline`):** the exe's `recvfrom`/`sendto` GOT slots are served by `crates/ark-net-fast` engines that adopt the game socket (no re-bind, no option changes, byte-identical wire); sends leave in one batch when `UNetDriver::TickFlush` returns. Anything unexpected falls back to the stock calls; hot-swap gives the GOT back first, then closes the rings. Loopback parity proven on all five backends (3,000 datagrams, 120 vs 3,120 receive syscalls for `mmsg`); not yet measured in game.

## Gameplay fixes in the server libraries

**Crossbow / longneck stuck empty** (`crates/livemods/src/weapons.rs`). Weapons with
`bClientTriggersHandleFiring` fire and reload on the player's machine first. The server
drops a shot or reload it won't allow (blocked muzzle, `CanFire` false, clip already full)
without telling the player, so the player's game spends the arrow while the server keeps
it; the next reload is refused as "full" and `bClientAlreadyReloaded` blocks retries until
a timer at twice the reload time: "can't shoot, can't reload" for seconds, or until the
weapon is put away (players have reported it since 2017). livemods wraps the five RPCs'
exec thunks (`UFunction::Func`, a GCC member pointer at +0xA8/+0xB0) and, when one changed
nothing, sends the game's own `ClientSetClipAmmo(clip, false)`. Counts go to
`<map>/weapon-sync.json`, each drop to `weapon-sync.jsonl`.

The Linux build's `AShooterWeapon` layout is not the PDB's (fields sit 0x18-0x20 lower:
`CurrentAmmoInClip` 0xAA4, not 0xAC4), so the wrapper reads reflected fields by name and
the unreflected `CurrentState`, `LastFireTime` and `bPendingReload` at fixed distances from
reflected neighbours, checked against the Linux `CanFire`/`CanReload`/`HandleFiring` code.
Server-side proof on a testmap: `touch <state>/weapon-sync.selftest` spawns an unowned
crossbow and asks it to reload; `weapon-sync.selftest.res` must show `reload_dropped=1
corrections=1` (firing an unowned weapon crashes in the engine itself, so it isn't tried).

Real-combat before/after proof (`tools/bench/crossbow-reload.txt` on a TheIsland testmap,
PC headless client ~100 ms RTT, forward-kiting shoot+reload against a wild Bronto):
- Before (old live `liblivemods.so` `3e8acae8...`): crossbow+tranq `3/50` (6.0%) hard-stuck
  `6,001–6,005 ms` until weapon swap (plus `2/20` in 20-cycle smoke = `5/70`, 7.1% hard-stuck,
  20 reload presses refused each); longneck+tranq dart `1/20` (5.0%, `1,131 ms`); bow+tranq
  `0/20` (`bClientTriggersHandleFiring=false`).
- After (`liblivemods.so` `b1a9d8e9cace404287afc07e5f2a0c9acede196517bd398509905917866abca3`,
  hot-swapped into the same server): crossbow+tranq **`0/50` stuck (0.0%)** with `8/8` dropped
  shots restored (`0 ms` wait after reload anim, `0` retries); longneck+tranq dart **`0/20`
  stuck (0.0%)** with `3/3` dropped shots restored; bow+tranq `0/20`. Server `weapon-sync.json`
  recorded `fire_ok=59, fire_dropped=10, reload_ok=61, reload_dropped=11, corrections=21,
  correction_failed=0`.

**High-rate sync & animated dedicated-server hitboxes** (`crates/livemods/src/netrate/mod.rs`,
on by default). Stock ARK caps client net speed at `15–60 KB/s`, replicates creatures at
`7–9 Hz` (with `AIStateMelee` resetting `NetUpdateFrequency` back to `7 Hz`), and leaves
dedicated-server skeletal meshes frozen in ref-pose (`UAnimInstance_DinoBlueprintBase::NativeUpdateAnimation`
sets `bSkipAnimGraph=1` unless `APrimalCharacter::IsMeshGameplayRelevant` passes:
`World->TimeSeconds - Mesh->LastMeshGameplayRelevantTime < 6.0 s`), leaving server bones
and PhysX hitboxes `9–21 m` behind capsules. `netrate.rs` raises `MaxClientRate`,
`MaxInternetClientRate`, and `CurrentNetSpeed` to **1 MB/s** (`1,000,000 B/s`, matched on
the client by `crates/ark-render`), re-enforces **`1000 Hz`** `NetUpdateFrequency` for
characters within **150 m** of any player, sets the dedicated-server `USkeletalMeshComponent`
tick/kinematic flags (including unaligned `PrimaryComponentTick` at `+0x39`), and refreshes
`LastMeshGameplayRelevantTime` (`+0x9a8`), restoring everything when creatures leave range.
Live `hitisland` proof (`6ec5c6f`): `74/74` dinos animated (`anim_sleep=0`, `skip=false`,
Raptor head bite lunges `105.6 cm`, Parasaur head `18–132 cm/s`, CPU `120.7%` vs `126.8%`
stock). Live A/B overrides go in `<state>/net-rate.kv` (`off=1`, `rate=`, `near_hz=`,
`near_anim=`, `radius=`, `log=`).

**Client-assisted arrow hit judge & packmate hit hold** (`crates/ark-render/src/hitreg.rs` +
`crates/livemods/src/hitreg/mod.rs`). A client's arrow flies locally and shows blood, while the
server's copy flies half an RTT later with no lag compensation. The client hooks
`AShooterProjectile::OnImpact` and sends `arkmods hit ...` for own arrow hits on wild
creatures; the server pairs each claim with one of that player's own real server arrows
(within `1.2 s`, `150 m` range, `10 m` lag allowance, `3 m` short allowance, max 8 waiting
claims) and replays `OnImpact` once (`ImpactedActors` blocks double hits). While a player is
sending claims, server arrow hits on wild creatures are held up to `PAIR_WINDOW_S` (`1.2 s`)
so a charging packmate standing where the player saw open air does not steal the arrow before
the claim arrives. Verdicts write to `<map>/hitreg.json` and `hitreg.jsonl`.

**Live ~1–5 s in-game client DLL auto-reload** (`crates/livemods/src/payload_ver.rs` +
`sync.rs`, `crates/ark-loader`, `crates/ark-render`). `payload_ver.rs` watches
`/srv/ark/client/payload-latest.json` (and per-testmap `wanted-payload.txt`) via zero-poll
`inotify` while refreshing `ARKPAYLOAD_i` in Steam `A2S_RULES` every 5 s. On any version
bump, `sync.rs` immediately broadcasts `payload v<N>` (deduplicated per `(player, wanted)`)
to outdated online players; the tiny `d3d11.dll` loader downloads and verifies the signed
`ark_payload.dll` (Ed25519 + SHA-256, anti-downgrade, 5-frame crash rollback), swaps hooks
atomically between two frames with zero disconnect (RIP-relative `FrustumCull` detour with
zero live `.text` rewrite, clean sampler teardown, queued multi-bump support), and replies
`arkmods hello v<N>` so the website updates immediately ([architecture.md](architecture.md)).

## The Linux server build has no symbols

The VPS runs the native Linux server (`ShooterGame/Binaries/Linux/ShooterGameServer`,
stripped ELF), which the panel manages. Everything in this repo that reads the game
through a PDB (the DLL, the benchmark, the sampler) works on the Windows server build
only. To profile or patch the server the VPS actually runs, the options are: run the
Windows server under Wine on the VPS (keeps the PDB and the DLL), or map the Linux
build's functions from the Windows PDB by matching code. Switches and settings, which
need no symbols, work on both.

## Shipping & changing a live map (1-command rollout & safety gate)

On 2026-12-07 a thread live-mounted an untested mod into The Island while people played
and crashed it. Since then the tools refuse any change to a cluster map (TheIsland,
Ragnarok, Aberration_P, Extinction, Genesis, Gen2) that has not passed on a copy of that
map's save with a client connected. The checks live in the code every change runs through,
so a hand edit is refused too (`crates/panel/src/gate/mod.rs`, `crates/ark-contracts/src/gate.rs`).

### Default 1-command rollout (`bun tools/vps.ts ship`)

```
bun tools/vps.ts ship [--dry-run] [--skip-client] [--keep-warm] [--maps <list>|all] [--note "..."]
```

This is the standard way to ship server, panel, and client changes end to end (replacing
the old multi-step deploy/stage/promote/publish ceremony):

1. **Change detection:** compares local committed changes against what is live on the VPS
   (panel/CLI, `libarkfix.so`, `liblivemods.so`, client `ark_payload.dll`) and skips
   unchanged targets.
2. **Parallel build:** deploys server/panel builds on the VPS and cross-builds the Windows
   client `ark_payload.dll` in parallel.
3. **One-shot staging (`ark stage all`):** stages all changed server libraries together on
   a warm testmap (~2–3 s), verifying exact SHA-256 loaded, advancing server ticks, zero
   fatal log errors, unchanged PID, and the warm client still in a body.
4. **One-shot promotion (`ark promote all`):** promotes all changed server libraries
   together — one empty-map canary proof (covering rotated UE `<Map>_2.log` siblings, RCON
   `World Saved`, and `.ark` save file mtime advancement) followed by parallel rollout across
   all remaining maps (~1–2 s total for hot-swaps; bounded 2-at-a-time for legacy handovers).
5. **Signed client publish:** Ed25519-signs and publishes `ark_payload.dll` to
   `/srv/ark/client/payload-latest.json`, triggering an immediate ~1–5 s in-game hot-reload
   for every online player with zero disconnect.
6. **Timings:** prints per-phase timings (`build`, `stage`, `promote`, `client_publish`,
   `total`).

### Fast dev iteration (`warm` + `prove`, ~3–5 s per edit)

Before committing and shipping, iterate against a warm copy of a live map's save:

- `bun tools/vps.ts warm up --map TheIsland` (add `--pc` when the PC is idle for a faster
  native client) once starts a copy of the map's live save (`Saved/SavedArks/<Map>.ark`)
  with a headless client in a body (`Step::Serve`).
- `bun tools/vps.ts prove <arkfix|livemods|mod> [path] --map TheIsland` hot-swaps both
  `libarkfix.so` and `liblivemods.so` (or mounts/reloads data mods) between frames without
  restarting the server or dropping the client (~2.5–5 s over `vps.ts`'s persistent SSH mux).
- `bun tools/vps.ts warm down --map TheIsland` tears down the warm pair when done.
- `tools/bench/warm-exec.ts` runs any bench script (`fight.txt`, `crossbow-reload.txt`, etc.)
  against the shared warm PC client in FIFO order without restarting ARK (60 s default budget,
  live ETA, cancel, non-lethal `fail()`, `events.jsonl` + `summary.json` under `target/bench/`).
  `bun tools/timeacct.ts` accounts for wall time across transcripts.

### Safety gate internals & low-level escape hatches

Use these directly only when debugging, rolling back, or shipping a single artifact:

1. **`ark stage <all|livemods|arkfix|mod|spawns> [artifact] --map TheIsland`:** runs the
   staging proof on the testmap copy and records a pass in `/srv/ark/gate/passes/` keyed by
   SHA-256 (a crash blocks the hash). One pass per library build covers all six maps; mods
   and spawns pass per map. Cold one-shot `bun tools/vps.ts stage` remains for a fresh boot.
2. **`ark promote <all|kind> [artifact]`:** verifies the pass for every target map, runs
   empty-map canary first (refused if every target has players), runs `SaveWorld` on
   populated maps, snapshots known-good (`gate/good/<map>/`), writes
   `maps/<map>/pending-change.json`, and hot-swaps both `liblivemods.so` (~50 ms) and
   `libarkfix.so` (~80 ms, zero restart; legacy pre-hotswap maps hand over once to upgrade).
   On the canary, `watch_canary` confirms the loaded SHA-256 receipt, triggers RCON
   `SaveWorld`, tails Unreal Engine's rotated handover log siblings (`<Map>.log`,
   `<Map>_2.log`, ..., resolved via `/proc/<pid>/fd` or newest sibling), verifies RCON
   `World Saved` plus non-empty `.ark` disk mtime advancement, and confirms live ticks over
   3 s (`--window`, `ARK_CANARY_WINDOW_SECS`). Remaining maps roll out in parallel and
   confirm via `arkfix-ping`. A rollback on any map stops the rollout, and every map keeps
   the passive 10-minute supervisor auto-rollback watch (`DEFAULT_CRASH_WINDOW_SECS = 600`,
   zero wait). `arkfix`'s crash logger (`crashlog.rs`) prints signal, RIP, module+offset,
   and backtrace to `journalctl` on any SIGSEGV/SIGBUS/SIGABRT.
3. **In-process production gate (`ARKFIX_PROD=1`):** `arkfix` refuses to `dlopen` an
   un-staged `liblivemods.so` (unless known-good), `livemods` refuses un-staged mod mounts
   or spawn-mode switches, and live kill tests are off. Refusals write to
   `maps/<map>/gate-refusal.json`; the old code keeps running.
4. **Supervisor & circuit breaker (`ark supervise`):** a crash within 10 minutes of first
   running a pending change restores known-good libraries, mod list and settings, blocks
   the artifact, writes `last-rollback.json`, and restarts. A second crash within 5 minutes
   trips `crash-breaker.json` and leaves the map down (`ark start <map>` or
   `ark gate reset-breaker <map>` clears it; `ark stop` writes `stop-requested` so stops are
   never crashes). Surviving the window promotes the change to known-good. After a gate
   code fix, cold-restart maps (`ark stop`, `ark start`) so the supervisor runs the new code.
5. **`ark rollback <map>` (and `ark rollback web`):** always works — cancels any handover
   in progress, works even if RCON is dead, inspects the restored `libarkfix.so` for
   `arkfix_activate_v1`/`arkfix_deactivate_v1`, hot-swaps both libraries back in <1 s with
   zero restart when both sides support hot-swap, and fails fast on `ok:false` receipts or
   falls back to a clean server restart when rolling back to a pre-hotswap `libarkfix.so`
   snapshot (or when the server is dead).
6. **`bun tools/publish-client-dll.ts` & `git push ark`:** standalone Ed25519 signing/publish
   of `ark_payload.dll` (or `--loader` for the one-time `d3d11.dll`), and website-only deploy
   from `git archive` (keeps `releases/ark.prev`, auto-rolls back on health-check failure,
   stages new `.so`s in `gate/staging/` only, enforces `Users see:` via `tools/check-users-see.ts`
   and `.githooks/commit-msg`).
7. **Audit & gate self-test:** every live change, refusal, rollback and deploy is recorded
   in `/srv/ark/gate/live-changes.jsonl` (`ark gate log`, `ark gate status`, and the website
   System page). Map jobs run inside the website (`TimeoutStopSec=900`); wrap long user jobs
   as `systemd-run --user ... sg systemd-journal -c "<cmd>"`. To test the gate itself, make
   a testmap with `--prod-gate --supervised` and target it with `ARKFIX_GATE_DIR=/srv/ark/testmaps/<name>/gate`
   and `ark promote ... --testmap <name>`. Legacy-start maps without `ARKFIX_PROD=1` upgrade
   once on `ark restart <map>` while empty.

## Measuring UDP modes on an isolated testmap

Provision the copy with `ark testmap up <alias> --map TheIsland --lan --offpc-client`
for `arkswarm`. The game log should say `Running raw sockets and new net code` before
launching the bots. The LAN setting selects the protocol the synthetic clients speak.
Use the testmap's allocated game port over loopback.

`bun tools/vps.ts testmap-udp <alias> mmsg <VPS-libarkfix.so>` hot-swaps the candidate
and reports the generation, game socket inode, kernel socket drops, and io_uring FDs
before and after. The command also accepts `uring-gso` and `off`. Use `--inspect` to
capture a second snapshot after traffic has activated the transport. It uses the
testmap's `state/fast-udp.mode` activation override. The server logs packet and syscall
totals per adopted socket plus both GOT restore results when unloading a mode.

Measure each mode under the same swarm with
`bun tools/vps.ts bench-testmap --map TheIsland --testmap <alias> --cpu --ram --perf --dwell 25 --json`.
With libarkbench and `stats 1` enabled, the collector also reports game-thread CPU per
tick, the median of the per-second world-tick p99 values, and maximum world-tick work
over complete sample seconds in the dwell. The server telemetry p99 measures
start-to-start time and includes frame pacing.

## Hosting with it

The owner's server runs on the VPS through the web panel ([panel.md](panel.md)).
The rest of this section is for a Windows host.

When the owner hosts for real: a separate server install (SteamCMD, app 376030) keeps the
game and the server apart, and its own `Saved\` folder. Copy `d3d11.dll` into its
`ShooterGame\Binaries\Win64\` (the server imports d3d11.dll from there like the client),
start `ShooterGameServer.exe` with the chosen switches, delete the DLL to go back. Whether
BattlEye on the server tolerates the DLL is untested; unofficial servers can run
`-NoBattlEye`.

## Rejoining after a crash & join / server-list fixes

A client killed while it is in a body is let back in by the stock server (its old
connection is gone within 90 s, and a rejoin 10 s after the kill also passes). A client that
dies while joining or loading the map is different: its half-open connection stays until
`ConnectionTimeout` (300 s in ARK's own Engine.ini; stock Unreal is 60), and
`AShooterGameMode::ExtraPreLoginChecksBeforeWelcomePlayer` refuses the same Steam account
meanwhile ("PreLogin: There is already a player with this account connected!", then
"Invalid Attempt, already authenticating." from `AShooterGameSession::ApproveLogin` on
retries). `arkfix` hooks `PreLogin`: when an account logs in again, every other connection
with its id gets the engine's own `UNetConnection::CleanUp` (what a timeout does), then the
game's checks run and pass; each login logs `arkfix: rejoin: login on ...` with the count.
Proof: `run.ts rejoin --connect ... --crash-rejoin --crash-at join_sent+20` ([benchmark.md](benchmark.md)):
stock refused three times; with the hook, in a body 67.5 s after the crash, first try.
The timeout stays at 300 s: clients stand still for long stretches (map load, live mod
installs), and with the hook it no longer decides how long a crash locks anyone out.

Paired client-side join and server-browser fixes (`crates/ark-render/src/browserfix/mod.rs`,
`modsync.rs`, `livemods.rs`):
- **0.6 s our-server listing:** a parallel pinned query (`gameaddr=<our host>`,
  `-arkpinhost=`) lists our cluster maps in `0.61–0.63 s` (vs never in 60 s stock) and shows
  them without ticking Password Protected.
- **On-demand scrolling without router flood:** Steam's internet scan pauses (`CancelQuery`)
  once a screen below the viewport is filled and fetches further servers (`RefreshServer`)
  only as the player scrolls (`51 ms` GT / `0` UDP probe loss instead of flooding 5,000+
  servers at once).
- **Auto-mod install before join:** `modsync.rs` reads `MOD*_s` from `A2S_RULES`, runs
  `SubscribeAndInstall`, and waits for `IS_Ready` before opening the map.
- **Handover Steam ID refresh:** joins stop any active server-list search before querying
  `A2S_INFO`, drop stale cached Steam IDs on handover reconnects, and wait for the new
  server's `OWNINGID` so reconnects never fail with `Invalid authentication token`.
