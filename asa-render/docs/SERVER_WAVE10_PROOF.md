# ASA Dedicated Server — Wave 10 Proof (empty-server idle tick, wake-on-packet)

Wave 10 drops an empty ASA dedicated server from 30 ticks a second to ~3, and wakes it to the stock
30 Hz the instant a packet arrives. World time stays exactly 1.0x wall time. Code:
`crates/asa-payload/src/idle_tick.rs`; verified targets in `crates/asa-abi/src/lib.rs`
(`hooks::GAME_ENGINE_GET_MAX_TICK_RATE`, `UPDATE_TIME_GET_MAX_TICK_RATE_CALL`, `UPDATE_TIME_WAIT_AND_REREAD`).
On by default; `ASA_WAVE10=0` turns it off (hook stays as an observer so both modes report the same
clock audit), `ASA_IDLE_HZ=<1..30>` changes the idle rate (default 3).

## Result (local Ryzen 9 3900X, `TheIsland_WP`, 0 players, BuildID 27074209)

Interleaved pairs on the same host, same DLL build, only `ASA_WAVE10` differs. The host was shared
with a concurrent `ArkAscended.exe` client grind (sibling lane), so absolute numbers carry some
contention; the pairs ran back to back to cancel it.

| Run | Mode | Server CPU (1 core) | GameThread CPU | Private / WS | Boot wall | SaveWorld log / RCON | Ticks | Wild dinos (live census) |
| --- | --- | ---: | ---: | ---: | ---: | ---: | --- | ---: |
| `05-10-09` cold 90 s | Wave 9 | **9.32%** | **6.11%** | 1.23 / 1.29 GB | 16.64 s | 15.9 / 52.0 ms | 29.95 FPS | 15,240 |
| `05-12-03` cold 90 s | **Wave 10** | **3.39%** (−64%) | **1.42%** (−77%) | 1.24 / 1.30 GB | 19.75 s | 16.4 / 75.1 ms | ~3 Hz idle, 30 Hz on wake | 15,175 |
| `05-14-09` warm 60 s | Wave 9 | **6.85%** | **4.11%** | 1.25 / 1.30 GB | 12.87 s | 16.6 / 62.7 ms | 30.07 FPS | 15,178 |
| `05-15-29` warm 60 s | **Wave 10** | **2.45%** (−64%) | **0.94%** (−77%) | 1.24 / 1.30 GB | 12.39 s | 14.2 / 52.8 ms | ~3 Hz idle, 30 Hz on wake | 15,130 |

- The CPU windows include Wave 10's 10 s full-rate settle grace after boot and the bench's own 1 Hz RCON
  probes (each one wakes a frame), so steady empty-server CPU is lower than the window average.
- Boot is unchanged by design: idle only starts after `StartupAdvertiseDelayFrames == 0` + 10 s. Boot wall
  differences above are host noise (Full Startup 5.89 vs 6.87 s cold, 11.84 vs 11.47 s warm).
- RAM is unchanged (idle ticking removes CPU, not objects).
- RCON round trip at idle: p50 32.1–32.7 ms (Wave 9: 24.8–29.0 ms): a woken frame still pays the
  engine's stock `1/30 s` wait, so an idle server answers within one stock frame.

## Parity proof

| Invariant | Evidence |
| --- | --- |
| World clock exactly 1.0x | Per-frame audit of `UWorld::RealTimeSeconds` (`+0xB48`) vs QPC wall: `real_clock_rate=1.000002–1.000004` cold, `0.999991` warm (Wave 9 same audit: `0.999999`, `0.999991`). Over idle frames `ΣΔTimeSeconds / ΣΔRealTimeSeconds = 1.000000`, `idle_clamp_loss_s = 0.0000` over 306 + 191 audited idle frames. |
| No idle frame clamped | Idle period `min(1/3 s, 0.9 × MaxUndilatedFrameTime)`; live `MaxUndilatedFrameTime = 0.500` → 0.333 s frames, never clamped (audit above). |
| Engine re-reads its clock after the wait | Idle only when `DeltaTime < 1/30 − 2 ms`, so the engine's own `WaitTime > 0` and it re-reads QPC (`0x0329E18A`, verified bytes) — `DeltaSeconds` includes the whole idle wait. |
| 15k wild dinos, all sectors | Live `NPC_CENSUS` 15,130–15,240 total in every run (12,830–13,045 hibernated + 2,195–2,348 stasised), `active=0`. |
| Warm-boot bit-exact hibernation, both directions | Wave 9 warm loaded the Wave 10 cold save: `HibernationLoad: 12830 -> kept 12830, dropped 0`; Wave 10 warm loaded the Wave 9 warm save: `12830 -> 12830, dropped 0`. |
| Save integrity | `PRAGMA integrity_check = ok` on `TheIsland_WP.ark` and its `.arkrbf` backup after the Wave 10 warm run (6,536 `game` rows). |
| 0 stalls | Wave 10 runs: `engine_busy=1` long frame in 90 s, `stock_clamp_loss_s=0.000`. |
| Never idles with players or live AI | Governor requires `ClientConnections == 0` (+10 s grace after the last leaves), `NPCActiveCount == 0` and `NPCActiveCountTamed == 0` (+1 s), boot settled, a captured game socket, and no `DynamicTargetFPS=` / `-benchmark` / fixed-timestep mode. Unit-tested; heavy tier below. |
| Wake latency | Real Winsock test: a packet sent 40 ms into a 300 ms idle wait ends it in < 15 ms without consuming it (`wait_for_activity_wakes_on_packet_without_consuming_it`). Live: RCON p95 33.1–33.8 ms while idling. |
| Clean shutdown | Every bench: `post no stray ArkAscendedServer.exe or VERSION.dll remains`. |

## Heavy tier (`server:heavy` RCON scenario, 124 commands, 90 s)

| Run | Mode | Server CPU (1 core) | GameThread CPU | Clock audit |
| --- | --- | ---: | ---: | --- |
| `05-17-19` | Wave 9 | **8.70%** | **5.83%** | `0.999999` |
| `05-19-13` | **Wave 10** | **3.56%** (−59%) | **1.41%** (−76%) | `real_clock_rate=1.000000`, `idle_clamp_loss_s=0.0000` |

Finding: this tier does not load the server. Its `SpawnDino` commands spawn nothing when 0 players are
connected: live `NPC_CENSUS` stayed unchanged and `NPCActiveCount` stayed `0` for the whole run. So
`server:heavy` currently measures idle plus RCON traffic, not dino AI. The scenario lives in `tools/grind.ts`
(sibling lane, not changed here). A real heavy tier needs a connected client or a spawn path that does not
need a player. Until then, Wave 10's "never idles with live AI" gate is proven by unit tests and by the live
`active_npcs` readout, not by a loaded run.

## Live hot-reload proof (`2026-12-10T05-21-55-137Z`, warm, `ASA_WAVE10=1`)

At 30.2 s into the run, with 39 idle frames logged, a second payload built with
`ASA_PAYLOAD_BUILD_TAG=hotreload-b` was copied over `Win64/asa_payload.dll`
(`.runs/wave10/hotswap-driver.ts`):

```
[+ 30628ms] hot-swap detached 43 hooks from gen 1
[+ 30630ms] asa_payload_init: ... build_match=true ... build_tag=hotreload-b
[+ 30633ms] IDLE_TICK installed: enabled=true ... vtables=2/2 iat_hooks=4 wake_port=58712
[+ 30634ms] hot-swap watch succeeded: gen 2
[+ 90314ms] IDLE_STATS ... idle_frames=152 idle_wait_s=40.37 real_clock_rate=1.000002 idle_world_rate=1.000000 idle_clamp_loss_s=0.0000 clock_tripped=false
```

- The new generation was active 0.31 s after the copy, swapped while the GameThread was parked in the idle wait.
- Idle resumed under gen 2 (152 idle frames, 40.4 s idle wait). The clock audit stayed exact across the swap.
- The run finished normally: boot 10.76 s wall (9.69 s Full Startup), SaveWorld 14.8 ms log / 73.2 ms RCON,
  0 errors, `post no stray ArkAscendedServer.exe or VERSION.dll remains`.

## How it works

1. `UGameEngine::GetMaxTickRate` (`0x02A4A860`) is hooked through both vtable slots (`UGameEngine`
   `0x09700F88`, `UShooterGameEngine` `0x0A5A4C58`, `+0x338`) via the loader's hot-swap registry. Only
   `UEngine::UpdateTimeAndHandleMaxTickRate` calls it with `bAllowFrameRateSmoothing = true` (`0x0329E022`).
2. On that call the hook reads the Game world exactly like the engine does (`Engine->WorldList`,
   `EWorldType::Game`, `+0x2C0`), then `NetDriver->ClientConnections`, `ShooterGameMode::NPCActiveCount*`,
   `WorldSettings::MaxUndilatedFrameTime`.
3. Empty → `WSAPoll` on every socket the GameThread reads (game UDP port, RCON listen + clients),
   captured through the exe's own `WS2_32` IAT slots (`recvfrom`/`recv`/`select`/`accept`, imported by
   Winsock ordinal) plus a private loopback wake socket. Readiness is observed, never consumed. A game
   packet keeps the next 1 s at stock rate; a hung-up socket the engine keeps selecting is muted.
4. The hook returns the stock rate, so the engine then waits its usual `1/30 − DeltaTime` and re-reads
   the clock: the frame lasts ~0.333 s and the world sees every bit of it.
5. Hot reload: `asa_payload_shutdown` first pings the wake socket and waits for any in-flight idle wait
   to leave payload code before the loader frees the DLL.

## Facts found on the way

- `asa_abi::globals::GWORLD` (`0x0C394688`) is **`GEngine`**: `UGameplayStatics::GetTimeSeconds`
  (`0x02A71842`) loads it into `rcx` and calls `UEngine::GetWorldFromContextObject` (`0x0328CAC0`).
  Added `GENGINE` and the `WorldList` layout; `docs/findings.md` §4 still lists it as `GWorld`.
- `UWorld::TimeSeconds` = `+0xB38`, `RealTimeSeconds` = `+0xB48` (doubles).
- ASA has no `GAllowDedicatedServerToLowerMaxFPSWhenNoneConnected` path: `UGameEngine::GetMaxTickRate`
  returns `clamp(NetServerMaxTickRate, 1, 1000)` unconditionally for `NM_DedicatedServer`.
- `ServerPerformanceTunables` dynamic mode (`DynamicTargetFPS=`) is frame-count driven; Wave 10 stays off
  when it is on the command line.

## Not attempted in this wave (next levers, measured)

- **RAM floor (1.22–1.24 GB private with all dinos):** ~13k hibernated dinos cost ~2 MB, while ~2,200
  stasised cave/water dinos kept as full live actors account for most of the ~450 MB gap to the 0.75 GB
  no-dino floor (Wave 6B audit) — about 200 KB per live dino. Hibernating them through ARK's own
  `AHibernationManager` would reach ~0.8 GB, but changes which dinos are live in always-loaded cells and
  needs its own parity study.
- **Heavy-load CPU:** Wave 10 deliberately does nothing while any NPC is active.
- **Cold boot (~6 s Chaos `RaycastFast`):** untouched this wave.

## Reproduce

```
CARGO_TARGET_DIR=target/wave10-srv compute --here cargo test -p asa-abi -p asa-loader -p asa-payload
CARGO_TARGET_DIR=target/wave10-srv compute --here cargo build --release -p asa-loader -p asa-payload -p asatool
target/release/asatool.exe verify server        # 83/83 targets
bun tools/bench.ts --map TheIsland_WP --sample-sec 90 --cold --loader --env ASA_WAVE10=0   # Wave 9
bun tools/bench.ts --map TheIsland_WP --sample-sec 90 --cold --loader --env ASA_WAVE10=1   # Wave 10
grep IDLE_STATS .runs/bench/<run>/asa-loader.log   # idle frames, wakes, clock audit, census
```
