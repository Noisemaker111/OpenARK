# The benchmark

A benchmark run is one command and needs nobody at the keyboard:

```
tools\bench\run.ps1 <script> [-Renderer both|d3d11|vulkan] [-Server] [-Extra "<switches>"] [-Map TheIsland]
```

`run.ps1` refuses to start while another game or ARK is running, or while the PC's
compute picker (`~/4thwall/tools/compute.mjs pick local-gpu`) reports another session's
GPU job (`-Force` overrides),
builds the DLL (`-NoBuild` skips), copies it and the script (`tools/bench/<script>.txt`,
or any path) next to the exe as `d3d11.dll` and `ark-bench.txt`, and starts:

- client: `ShooterGame.exe <Map>?listen -arkbench -nosplash [-vulkan -savevulkanpsocacheonexit] <Extra>`,
  once per renderer;
- server (`-Server`): `ShooterGameServer.exe <Map>?listen?SessionName=...?ServerPassword=<random>?ServerAdminPassword=<random>?RCONEnabled=True?RCONPort=32330 -server -log -NoBattlEye -AltSaveDirectoryName=ArkBench -arkbench <Extra>`.

While it runs, the script's progress lines from `ark-render.log` (the server's:
`ark-render-server.log`) are echoed. When the
script quits the game (or after `-TimeoutMinutes`, default 20), the results, logs and
the engine's own log are copied to `target\bench\<time>-<script>\<run>\`, the DLL and
script are removed from the game folder, and a table of results is printed.

`-Renderer headless` runs the client on Unreal's own null renderer (`-arkheadless`, see
`src/headless.rs`): the whole game, animation and every draw the renderer issues still
run, but no GPU call reaches a GPU (0% GPU, 0 MB VRAM). It launches hidden with
`-nosound -unattended`, runs at `Idle` priority pinned to the top 4 logical cores, and
does not block on other games or a busy GPU (it still refuses if ARK is already running).
It reports per-thread CPU clock cycles (`gt_mcycles`, `rt_mcycles` via
`QueryThreadCycleTime`, which pause during OS preemption and stay invariant to GPU load),
OS thread CPU time (`gt_cpu_ms`, `rt_cpu_ms`), `cpu_fps`, and deterministic renderer work
counters (`draws`, `queries`, `rhi_calls`). GPU time and driver cost per draw still need
a real D3D11 or Vulkan run.

`-Join` measures the client as a player on a server runs it: `run.ps1` first starts a
dedicated server from the same install (random name, idle priority; no join password, since the client's `open` passes none, and `-UseOldAuthenticaionTiming`, the exe's own spelling, since `open` sends no Steam login ticket either and the server otherwise refuses with "Invalid authentication token"), waits until its RCON answers, then starts the client with no
map (the client reads no server address from its command line, so it starts in the
main menu) and puts `join 127.0.0.1:7777` and `cmd EnableCheats ...` before
the script, so the client joins and the script's cheats run on that server as admin. A hosting client also runs the
server's game (wild creature spawning, structure decay tagging, AI), which a client on
the VPS never does; compare client changes with `-Join`. On a joining client every step
waits for the controller of the joined game, not the main menu's.

A Windows dedicated server saves into `Saved\SavedArks` and writes its settings to
`Saved\Config\WindowsServer` whatever `-AltSaveDirectoryName` says, so `-Join` and
`-Server` refuse to start when either exists (a real server's) and remove both after.

For a before/after, `tools\bench\ab.ps1 <script> -B "<switches>" [-A "<switches>"]
[-Renderer headless|d3d11|vulkan] [-Rounds 2] [-Join]` alternates the two sets of launch
options (A, B, A, B) through `run.ps1`, then runs `tools\bench\compare.ps1` on them:
every run's row, each side's mean, and per recording the game-thread functions whose
ms per frame moved most (share of the thread x `gt_cpu_ms`, only functions in both
sides' top 30). `compare.ps1 -A <dirs> -B <dirs>` does the same for any runs already in
`target\bench`. Runs differ by about 0.3 ms per frame in character movement alone (wild
creatures wander), so compare means over rounds, not single runs.

A run never sits in a dead state. The log says what the game shows each time it changes
(`bench: the game shows TheIsland, joined to a server, in a body`), and the run stops
itself with `failed <reason>` in the results, which `run.ps1` prints in red and exits 1
on (and `ab.ps1` stops on), when:
- the game reports a failed connection or map change (the engine's own
  `HandleNetworkFailure` / `HandleTravelFailure`, with their reason text), or
- a step that waits on the game (`spawn`, `join`, `wait-pawn`, ...) sees nothing change
  for 2 minutes and 600 engine ticks (ticks too, so a map load that blocks the game
  thread is not taken for a stall), or
- the whole run passes `-TimeoutMinutes`.

A fresh single-player save stops at character creation; the client scripts start with
`spawn`, which presses the creation screen's Spawn (a default character) when there is
no character yet. The first Vulkan run builds the engine's pipeline cache; compare the
second.

## Scripts

| Script | What it measures |
| --- | --- |
| `quick` | All-in-one fast client check (one map load, 10 s windows): `empty`, `base-3000` (3,000 metal pieces), and `tames-300` (240 dodos + 60 rexes). Designed for `-Renderer headless` while gaming. |
| `spawn-point` | 60 s where the player stands, at noon; logs the position (`where`) for pinning later scripts. |
| `base` | Fps as a base grows: 0, 500, 1,500, 3,000 metal floors and walls spawned 30 m ahead. Cleans up. |
| `tames` | Fps as tamed creatures pile up: 0, 50, 150, 300 dodos and rexes. Cleans up. |
| `server-idle` | An empty dedicated server for 120 s. |
| `server-save` | A world save on the dedicated server, sent over RCON. |

Format (parsed by `crates/ark-render/src/bench_script.rs`; `benchcheck` parses every
script offline):

| Step | Meaning |
| --- | --- |
| `wait-world` | Until a map is loaded and ticking. Client and server. |
| `wait-controller`, `wait-pawn` | Until the local player exists / is in the world. Client only (skipped on the server). |
| `spawn` | `wait-pawn`, but with no character yet it presses character creation's Spawn (`ServerRequestRespawnAtPoint`, default character, first region). Client only. |
| `wait <s>` | Real seconds. |
| `cmd <command>` | A console command: typed by the local player on the client, sent over the server's own RCON as admin on the server. Every cheat and admin command works. |
| `look <pitch> <yaw>`, `where` | Set the camera; log position and view. Client only. |
| `measure <name> <s>` | Record for that long. Same as `begin <name>`, `wait <s>`, `end`. |
| `begin <name>` ... `end` | Record everything between, so commands can run inside a recording. |
| `quit` | Close the game or server. |

## What a recording holds

Appended to `ark-bench-results.txt`, one block per recording, ending in a `result` line
of `key=value` pairs that `run.ps1` turns into the table.

| Field | Meaning |
| --- | --- |
| `exe` | `client` or `server`. |
| `tick_hz` | Engine ticks per second. |
| `tick_ms_mean`, `tick_ms_p50`, `tick_ms_p99`, `tick_ms_max` | Work per tick: time inside `UGameEngine::Tick` (the engine's frame-rate sleep is outside it). On the server this is the simulation cost. |
| `cpu_cores` | CPU time of the whole process (all threads) per second of wall time. |
| `gt_cpu_ms`, `rt_cpu_ms` | CPU time the game thread and the render thread used per engine tick (from the OS, so priority and other load don't change it). |
| `gt_mcycles`, `rt_mcycles` | Exact CPU clock cycles (millions) executed by the game thread and render thread per tick (`QueryThreadCycleTime`; pauses during preemption and stays invariant under heavy GPU or background CPU load). |
| `hosting` | `false` when the client joined a server (`-Join`), so no server work is in its numbers. |
| `cpu_fps` | `1000 / max(gt_cpu_ms, rt_cpu_ms)`: the frame rate the CPU allows. With `-Renderer headless` this is the number to compare. |
| `ram_mb`, `private_mb` | Working set and committed private memory at the end. |
| `renderer` | `d3d11`, `vulkan` or `null` (headless) (client only, as are the fields below). |
| `fps_median`, `ms_p50`, `ms_p95`, `ms_p99` | Frame time from frame to frame at the renderer. |
| `game_ms`, `render_ms`, `gpu_ms` | The engine's own `stat unit` numbers, averaged; the block also says how often each was the slowest. |
| `draws`, `queries`, `rhi_calls` | Deterministic renderer work per frame: draw calls, hardware occlusion query reads (`RHIGetRenderQueryResult`), and total RHI calls. |
| `mergeable` | Draws per frame whose only change since the previous draw was per-object constants: the ceiling for instancing. |
| `rhi_ms` | Time inside the renderer's methods per frame. |

After the result fields the block lists the 30 hottest functions on the game thread
(and the render thread on the client), inclusive and exclusive, from a 1 kHz sampling
profiler (`src/sampler.rs`) named through the PDB, then the call tree: each function's
share of the thread, and under it what it calls directly, down to 1%. Chains with one
child are shown on one line (`A > B > C`). A function called from several places is
expanded once, under the first, with its total from all of them. Names come from the
PDB's public symbols, so a static function shows as the public one before it (`+0x..`).

A recording also lists our game-thread replacements (`cpufix.rs`): calls, how many ran
the game's original code, and how many of those the replacement should have answered.
