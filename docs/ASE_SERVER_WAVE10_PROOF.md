# ASE server Wave 10: bare-metal idle / load / heavy and the GC-vs-reclaim fix

Measured 2026-12-10 on the bare-metal Xeon E3-1270 v6 (`ssh game-server`, 4c/8t, 62 GiB) on the isolated
`stage-theisland` testmap only (TheIsland, cloned live save, 6 mods, 120 Hz busy / 3 Hz idle).
The 6 live ASE maps, `ark-panel`, `vigild` and ASA (`:7877`) were not touched: same PIDs and
`NRestarts=0` before and after (TheIsland 28260, Ragnarok 28275, Aberration_P 28278, Extinction 28279,
Genesis 28321, Gen2 28312, panel 28249, vigild 28486, ASA 251010).

## Result

The biggest server bottleneck was our own code. Once anyone is connected, the engine runs
`CollectGarbage` every 120 s (`TimeBetweenPurgingPendingKillObjects=120`, ×10 when empty). The GC
walks every UObject (~440 MB of pages on TheIsland). `ram/cold.rs` judged those pages cold, because
its 8–15 s observe window only saw writes (soft-dirty), so it paged them out to zswap. The next GC then
faulted all of it back in on the game thread: **111,915 major faults, a 1.2 s frozen tick every
2 minutes**. Reclaim then re-compressed the same pages on another core.

| Heavy: 40 arkswarm UDP clients + 40 fake players, 120 Hz | Before | After |
| --- | --- | --- |
| GC freeze (worst tick in the GC second) | **1,215 ms** (111,915 major faults) | **57–98 ms** (0–228 major faults) |
| Game-thread CPU in `CollectGarbage` | ~1.2 s per pass, 18.3% of all GT CPU | ~0.14 s per pass |
| Process CPU (of one core) | 14.1% | **5.2%** |
| Game thread / reclaim thread CPU | 10.1% / 3.1% | 4.8% / ~0% |
| Major faults, average | 786/s | 2–60/s |
| Work per tick, mean / per-second p99 (median second) | 0.80 / 1.76 ms | 0.36 / 0.89 ms |
| tick_diag p50 / p95 / p99 (tick groups) | 0.38 / 1.09 / 4.75 ms | 0.18 / 0.52 / 1.03 ms |
| Tick rate | 117.5 Hz | 118.6 Hz |
| RSS (PSS) | saw-tooth 333–785 MB (308–760) every 120 s | steady 720–860 MB (693–835) |
| `world_clock_rate` | 1.0000265 | 1.0000022 |

RAM cost, stated plainly: while players are on, the GC working set now stays resident. Peak RSS is
about the same as before (785 → 731–860 MB; the old saw-tooth hit that peak after every GC anyway), but
the time-averaged RSS of a busy map is ~200–250 MB higher. On an empty map the set goes back to zswap
on the next reclaim pass: proven **756 → 253 MB** on the first SaveWorld after the 40 clients left.

## Baseline numbers (before any Wave 10 change)

The same 60–150 s window shape for each row: process and game-thread CPU from `/proc`, RSS/PSS/swap from
`smaps_rollup`, the true working set (pages referenced in the window via `clear_refs`), arkfix
`server-diag.jsonl` heartbeats and libarkbench's per-second tick stats.

| Bare metal, `stage-theisland` | Idle (0 clients) | Load (10 clients + 10 fake players) | Heavy (40 clients + 40 fake players) |
| --- | --- | --- | --- |
| Process CPU (of one core) | 1.2–1.4% | 4.5% | 14.1% |
| Game-thread CPU | 0.8–0.9% | 4.1% | 10.1% (+3.1% reclaim thread) |
| Tick rate | 3.0 Hz | 118.4 Hz | 117.5 Hz |
| Work per tick: mean | 2.83 ms | 0.30 ms | 0.80 ms |
| tick_diag p50 / p95 / p99 | – / 12.45 / – ms (pre-p50/p99 build) | 0.18 / 0.50 / 0.97 ms | 0.38 / 1.09 / 4.75 ms |
| Per-second p99, median / worst second | 9.9 / 22.5 ms | 0.71 / 6.6 ms | 1.76 / 42 ms |
| Worst tick (frame stall) | 22.5 ms | **941 ms** (GC) | **1,215 ms** (GC) |
| RSS / PSS | 231 / 207 MB | 432–442 / 407–418 MB | 333–785 / 308–760 MB |
| Swap (zswap) | 1,208 MB | 1,066 MB | 753–1,206 MB |
| Working set touched in the window | 80 MB | 107 MB | 134–645 MB |
| `world_clock_rate` | 1.0000009 | 0.9999999 | 1.0000265 |

After the fix, idle is unchanged within noise: 1.3% CPU, 0.9% game thread, 248–253 MB RSS
(224–229 MB PSS), 17 major faults/s, 3.22 ms mean work, per-second p99 8.6 ms, worst 18.9 ms, clock
1.0000088. (One idle heartbeat in that window shows a 511 ms tick: it contained the RCON `SaveWorld` the
proof script had just triggered.)

Load (10 clients) was not re-measured on its own after the fix. The fix acts on the same 120 s GC pass
that froze load at 941 ms.

How load was made: `arkswarm` bots complete the real UDP login/join (`in_world=N/N`, counted in
`ClientConnections`, which puts the server on its 120 Hz busy rate and the 120 s GC cycle). They have no
pawn and don't move or fight. The world load comes from libarkbench fake players
(`TickStasisForCharacter` at 10/40 fixed spots, the `tools/bench` method). Census `wake hold` found only 6
actors near real viewers, so no combat-scale dino load was reached. A real-combat heavy row still needs a
client that spawns a pawn.

## What changed in `crates/arkfix`

1. **GC-aware cold reclaim (`ram/cold.rs`, `ram/mod.rs`).**
   - The game thread publishes connected clients, the engine GC interval and GC passes
     (`note_engine_gc_state`, every 32 frames).
   - With clients on, live passes observe for one full GC cycle plus 10 s (130 s).
   - Pages faulted back in during the window are kept.
   - After each pass, a learn window (130 s busy / 60 s idle) records every paged-out page that live
     ticks faulted back in. This uses the kernel's own refault signal, because GC mostly reads those
     pages and soft-dirty never sees them.
   - Refaults learned with clients on go into the busy set, kept only while clients are on. Refaults
     learned on an empty map, with no GC pass in the window, go into the idle set, kept always.
   - This is Tier 0: it only changes which pages stay resident. Game state, timing and the save are
     untouched.
2. **Sudo-free game-thread profiler (`bootprof.rs`).** `perf` is blocked on the box
   (`perf_event_paranoid=4`, no sudo).
   - Usage: `echo "<secs> [hz]" > <state>/tick-profile.req` → `<state>/tick-profile.txt` plus a
     folded `tick-profile.stacks` (flamegraph-ready).
   - It samples on the game thread's CPU clock. The first version used a wall-clock timer, and its
     signals cut the frame limiter's `clock_nanosleep` short (EINTR is never restarted), so the server
     ticked at 1,024 Hz and GT CPU rose 0.8% → 16% while profiling. That is documented in the code.
   - Measured overhead with the CPU clock: none (0.83% GT while profiling vs 0.8% without).
   - The report also prints the live GC interval and the GC passes in the window. Aggregation runs off
     the game thread.
3. **Heartbeats see stalls (`tick_diag.rs`).** The old heartbeat timed only StartFrame..EndFrame, so a
   1.2 s GC freeze logged `hitches: 0`. Heartbeats now carry `p50_ms`, `p99_ms`, `other_groups_ms` and the
   start-to-start `gap_p99_ms`/`gap_max_ms`. Any frame gap of 500 ms or more writes a `"kind":"stall"`
   line (proven: `stalls: 3` across the learning GCs under load).

## Proof

- `bun tools/vps.ts test arkfix`: **97/97 passed, 0 warnings**. New tests:
  - observe window / refault window / refault target split
  - ascending page-set union and range intersection
  - GC-pass detection
  - profiler request parsing, on-CPU mask and stack folding
  - nearest-rank percentiles
- Hot-swap survival: 8 live hot-swaps into the running testmap (gen 2 → 9, 50–70 ms each, 125 hooks /
  8 taps). No restart, `world_clock_rate` 0.99998–1.00003 throughout.
- End-to-end cycle on one process, every GC's worst tick and major faults measured:
  - idle: the idle set learned 11.7 MB.
  - 40 clients join: the first GC faults the set the empty map had released (1,899 ms).
  - one learning cycle (1,546 ms), after which 336.8 MB is learned into the busy set.
  - steady GCs: **65, 89, 57, 154 ms**. A SaveWorld pass under load paged out only 20.7 MB (it was
    315–349 MB before the busy set existed).
  - clients leave: SaveWorld pass 756 → 253 MB.
- Known cost: after a map goes from empty to busy, the first ~2 GC cycles (~4 min) still freeze 1.5–1.9 s
  while the set is learned. A hot-swap also starts the sets empty.
- Cleanup: `stage-theisland` stopped with `ark testmap down`. Its `run.sh`/`url.txt` were restored
  (MaxPlayers=10, no libarkbench) and its `libarkfix.so` put back to the live build (`f14a0471…`). The
  `test-stage-theisland` bench files were removed and all `wave10-swarm*` units reset. No testmap,
  arkswarm or collector processes are left.
- Not a regression: stopping the testmap ends in `SIGABRT` from `FEngineLoop::Exit` ("DS, forcing hard
  exit.") with the same stack on the stock build. This is Wildcard's deliberate hard exit.

## Not done / next levers (from the profiles)

- **Idle 3 Hz:** about 18–23% of idle game-thread CPU (0.83% of a core) is PhysX scene raycasts fired
  from game timers. The call chain is `FTimerManager::Tick` (`arkfix::stasis_timers::timer_manager_tick`)
  → `0x2921000` → `0x104d000` → `0x1050000` → `0x2aad000` → `NpSceneQueries::raycast`, on an empty map.
  Naming the timer owner (`pdbscan server linux 0x104d…`) is the next idle cut.
- **Heavy after the fix:** the game thread is flat. The biggest remaining items are PhysX raycasts
  (5.8% self), socket `sendto`/`recvfrom` (~4%) and `ServerReplicateActorsParallel`.
- **Tooling:** `bun tools/vps.ts bench-testmap` is broken in two ways (owned by `tools/vps/**`, not
  touched here). Its quoting fails through `watch-run ssh` (`unexpected EOF`), and it doesn't actually
  dwell (`dwell_actual_s: 0.13`). The numbers here came from a scratch collector with the same fields.
