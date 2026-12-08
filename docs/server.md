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

What moved the needle most (each measured in isolation with `arkfix_mask` + frame-pointer `perf`):
- **O(1) incremental persistent tick manager & direct dispatch:** replaces per-frame 272-sublevel `TSet` scans, `FillLevelList` rebuilds, `FastPath` copies, `TGraphTask`/`FGraphEvent` barriers (including `TG_PostPhysics`/`TG_PostUpdateWork` and topologically promoted same-group prerequisite chains), and 2,448/tick `QueueNewlySpawned` loops with incremental dense lists and active-level-only contexts (`start_frame` self time dropped `3.30% -> 0.06%`).
- **Empty async PhysX scene & dead headless work removal:** skips simulating/synchronizing `PST_Async` (`scene[1]`, 0 actors) in `FPhysScene::StartAsync`, tunes `dynamicTreeRebuildRateHint=100` (keeping `eSAP`, which `perf` proved 3.2× faster than `eMBP` for 58k mostly-static bodies), skips 138 dead sublevel `AWorldSettings` and headless visual/camera ticks, and separates 152 inactive `FSkeletalMeshComponentEndPhysicsTickFunction` ticks (15 Hz probe, instant 120 Hz ramp on ragdoll/cloth).
- **Stasis & engine hot paths:** parks `SetTimerForNextTick` (`rate == 0`) Blueprint busy loops on stasised actors (`AActor::bStasised` at `+0x88` bit `0x40`), movement-gates `TickStasisForCharacter` sphere overlaps (immediate on `>250 cm` move, `0.75 s` stationary refresh), O(1) `FName` index, wait-free `UClass::FindFunctionByName`, inline `FUnstasisRangeCheck`, cached `NumberOfCores`, TLS-cached `SYS_gettid`, and 250 ms `RTHeartBeat` sleep.
- **Lock-free `jemalloc5` + `zswap` cold-page compression:** returns freed map-load buffers to the OS, skips `FMallocThreadSafeProxy`'s global mutex, and compresses cold load-time pages 3.38× in RAM via built-in `zswap` (`zstd` + `zsmalloc`) and `ark-reclaim-cold`.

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

## The Linux server build has no symbols

The VPS runs the native Linux server (`ShooterGame/Binaries/Linux/ShooterGameServer`,
stripped ELF), which the panel manages. Everything in this repo that reads the game
through a PDB (the DLL, the benchmark, the sampler) works on the Windows server build
only. To profile or patch the server the VPS actually runs, the options are: run the
Windows server under Wine on the VPS (keeps the PDB and the DLL), or map the Linux
build's functions from the Windows PDB by matching code. Switches and settings, which
need no symbols, work on both.

## Changing a live map (the safety gate)

On 2026-12-07 a thread live-mounted an untested mod into The Island while people played
and crashed it. Since then the tools refuse any change to a cluster map (TheIsland,
Ragnarok, Aberration_P, Extinction, Genesis, Gen2) that has not passed on a copy of that
map's save with a client connected. The checks live in the code every change runs through,
so a hand edit is refused too (`crates/panel/src/gate.rs`, `crates/arkfix/src/gate.rs`,
`crates/livemods/src/gate.rs`).

1. **Default proof path (`warm` + `prove`, ~3–5 s per edit):** run
   `bun tools/vps.ts warm up --map TheIsland` (add `--pc` when the PC is idle for a faster
   native client) once to start a copy of the map's live save (`Saved/SavedArks/<Map>.ark`,
   found by `Config::map_save_file`) with a headless client in a body (`Step::Serve`), then
   `bun tools/vps.ts prove <arkfix|livemods|mod> [path] --map TheIsland` on every edit, and
   `bun tools/vps.ts warm down --map TheIsland` when done. Each testmap owns its own
   `libarkfix.so` and `liblivemods.so`, and hot-swaps both between frames without restarting
   the server or dropping the client (`vps.ts` reuses one persistent SSH connection). Cold
   one-shot `bun tools/vps.ts stage` remains only for a fresh boot when needed.
2. `tools/bench/warm-exec.ts` runs any bench script (`fight.txt`, `crossbow-reload.txt`, etc.)
   against that ONE shared warm PC client in FIFO order without restarting ARK (`--admin-password`,
   `--connect` skips rejoining when already on the same server, strips trailing `quit` so the
   shared client stays live, and writes `events.jsonl` + `summary.json` under `target/bench/`).
   `bun tools/timeacct.ts` accounts for wall time across both Claude and Neon (Antigravity)
   transcripts so queues and wait loops stay visible.
3. `ark stage <livemods|arkfix|mod|spawns> <artifact> --map TheIsland` applies it to that
   copy (hot-swapping `arkfix` and `livemods`, or live-mounting/reloading data mods),
   verifies the exact new SHA-256 loaded, real server ticks advancing, zero fatal log errors,
   unchanged PID, and the warm client still in a body, then records a pass in
   `/srv/ark/gate/passes/` keyed by the artifact's SHA-256. A crash during staging blocks
   the hash. A library (livemods, arkfix) is the same bytes on every map, so one pass, on
   the hardest map, covers all six; mods and spawns pass per map.
4. `ark promote <kind> <artifact>` checks the pass for every target map, goes to empty
   maps first (canary; refused if every target has players), runs SaveWorld and waits
   on maps with players, snapshots the last known-good set (`gate/good/<map>/`), writes
   `maps/<map>/pending-change.json`, and hot-swaps BOTH `liblivemods.so` (~50 ms) and
   `libarkfix.so` (~80 ms, no restart; legacy pre-hotswap maps hand over once to upgrade)
   in place. On the first empty map (canary), it confirms the loaded SHA-256 receipt,
   triggers RCON `SaveWorld` (~0.5–1 s), and verifies real ticks over 3 seconds (`--window`,
   `ARK_CANARY_WINDOW_SECS`); remaining maps hot-swap and confirm via `arkfix-ping` in
   under a second each (~5–7 s total for all six maps). A rollback on any map stops the
   rollout, and every map still keeps the passive 10-minute supervisor auto-rollback watch
   (`DEFAULT_CRASH_WINDOW_SECS = 600`, zero wait). `arkfix`'s crash logger (`crashlog.rs`)
   prints exact faulting signal, address, RIP, module+offset, and backtrace to `journalctl`
   on any SIGSEGV/SIGBUS/SIGABRT.
4. Inside a production map (`ARKFIX_PROD=1` in `run-server.sh`), arkfix refuses to
   dlopen a liblivemods.so whose hash has no pass and isn't the known-good one,
   livemods refuses to mount a mod or switch spawn mode without a pass, and live kill
   tests are off. Refusals go to `maps/<map>/gate-refusal.json`; the old code keeps running.
5. `ark supervise` (every map's start.sh) watches the server. A crash within 10 minutes
   of the server first running a pending change (for arkfix: of a process started after
   the promote) restores the known-good libraries, mod list and settings, blocks the
   artifact, writes `last-rollback.json` and restarts. Counting from the promote instead
   let an arkfix that had not run yet become known-good on 2026-12-07. A supervisor keeps
   the code it started with: after a gate fix, cold-restart the maps (`ark stop`, `ark
   start`) to run it. A second crash within 5
   minutes (or one soon after a rollback) trips `crash-breaker.json` and leaves the map
   down instead of looping; `ark start <map>` or `ark gate reset-breaker <map>` clears
   it. `ark stop` marks its exit (`stop-requested`) so a stop is not a crash.
6. A change that survives the window becomes the new known-good. Nothing else snapshots
   known-good while a change is pending.
7. `ark rollback <map>` always works: it cancels a handover in progress, rolls back even
   when RCON doesn't answer, hot-swaps both `libarkfix.so` and `liblivemods.so` back to
   known-good in <1 s with zero restart when the running server supports hot-swap, and
   restarts the map only when the server is dead or pre-hotswap.

Map jobs (restart, handover, start, stop) run inside the website; a website restart (a
deploy) waits for them (`TimeoutStopSec=900`), and the CLI reports a job that vanished
as a failure. ark's user services can't read the system journal (its user manager
started before ark joined `systemd-journal`): wrap long jobs as
`systemd-run --user ... sg systemd-journal -c "<cmd>"`.

A map process started before the gate existed (a "legacy start", without `ARKFIX_PROD=1` in
its environment) checks nothing: on 2026-12-07 The Island live-mounted Auto Engrams from a
Mods-page save with no staging pass. `ark restart <map>` while it is empty upgrades it to
supervised mode once ("upgrading from legacy start"). A mod with no pass still reaches an
empty map the cold way: save it in the one mod list, then `ark restart <map>`; the new
process starts with every mod on its command line (`GameModIds=` in the map's log).

`git push ark` builds the pushed commit from `git archive` in `/srv/ark/build` (never a
working tree), keeps the previous website as `releases/ark.prev` (`ark rollback web`),
rolls back on its own if the new website fails its health check, and only stages new
libraries in `gate/staging/`; it never replaces a map's libraries. Its pre-receive hook
refuses commits that touch the website or gameplay settings without a `Users see:` line
(`tools/check-users-see.ts`, also `.githooks/commit-msg` with `git config core.hooksPath
.githooks`).

Every live change, refusal, rollback and deploy is a line in
`/srv/ark/gate/live-changes.jsonl`, shown on the website's System page and by
`ark gate log`. `ark gate status` lists passes and blocked hashes; `ark rollback <map>`
restores a map's known-good set by hand.

To prove the gate itself, a testmap made with `--prod-gate --supervised` runs with the
production checks and supervisor against its own store (`testmaps/<name>/gate`), and
`ark promote ... --testmap <name>` targets it; run `ark stage` with
`ARKFIX_GATE_DIR=/srv/ark/testmaps/<name>/gate` so the pass lands in that store.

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
  needs the owner's save or a session with players, then `run.ts` against that world.

## Rejoining after a crash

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
Proof: `run.ts rejoin --connect ... --crash-rejoin --crash-at join_sent+20` (docs/benchmark.md):
stock refused three times; with the hook, in a body 67.5 s after the crash, first try.
The timeout stays at 300 s: clients stand still for long stretches (map load, live mod
installs), and with the hook it no longer decides how long a crash locks anyone out.
