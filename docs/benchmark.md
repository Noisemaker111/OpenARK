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

While it runs, the script's progress lines from `ark-render.log` are echoed. When the
script quits the game (or after `-TimeoutMinutes`, default 20), the results, logs and
the engine's own log are copied to `target\bench\<time>-<script>\<run>\`, the DLL and
script are removed from the game folder, and a table of results is printed.

`-Renderer headless` runs the client on Unreal's own null renderer (`-arkheadless`, see
`src/headless.rs`): the whole game, animation and every draw the renderer issues still
run, but no GPU call reaches a GPU, and the game runs at idle priority. It still waits
for a free GPU like any run (other sessions' GPU guards see ARK's window and the Steam
overlay), but its numbers carry no GPU or driver noise, so game-thread and
render-thread changes show cleanly; its `cpu_fps` is the frame rate the CPU allows. GPU time and driver cost per draw still
need a real D3D11 or Vulkan run.

For a before/after, `tools\bench\ab.ps1 <script> -B "<switches>" [-A "<switches>"]
[-Renderer headless|d3d11|vulkan] [-Rounds 2]` alternates the two sets of launch
options (A, B, A, B) through `run.ps1` and prints every run and each side's mean.

A fresh single-player save stops at character creation; the client scripts start with
`spawn`, which presses the creation screen's Spawn (a default character) when there is
no character yet. The first Vulkan run builds the engine's pipeline cache; compare the
second.

## Scripts

| Script | What it measures |
| --- | --- |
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
| `cpu_fps` | `1000 / max(gt_cpu_ms, rt_cpu_ms)`: the frame rate the CPU allows. With `-Renderer headless` this is the number to compare. |
| `ram_mb`, `private_mb` | Working set and committed private memory at the end. |
| `renderer` | `d3d11`, `vulkan` or `null` (headless) (client only, as are the fields below). |
| `fps_median`, `ms_p50`, `ms_p95`, `ms_p99` | Frame time from frame to frame at the renderer. |
| `game_ms`, `render_ms`, `gpu_ms` | The engine's own `stat unit` numbers, averaged; the block also says how often each was the slowest. |
| `draws` | Draw calls per frame. |
| `mergeable` | Draws per frame whose only change since the previous draw was per-object constants: the ceiling for instancing. |
| `rhi_ms` | Time inside the renderer's methods per frame. |

After the result fields the block lists the 30 hottest functions on the game thread
(and the render thread on the client), inclusive and exclusive, from a 1 kHz sampling
profiler (`src/sampler.rs`) named through the PDB.
