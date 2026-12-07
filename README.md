# ark-render

Makes ARK: Survival Evolved cheaper to run, on both sides:

- **The game:** stop single-player and busy bases dropping to ~10 fps.
- **The dedicated server:** use far less CPU and memory for the same world, so one
  machine can host more and an empty server costs close to nothing.
- **Running it:** one cluster of every map, managed from a website by the owner and
  friends: start any map, travel between them, players, settings, backups, console
  ([docs/panel.md](docs/panel.md)).

It is a mod for your own install, not a copy of the game. It ships as one `d3d11.dll`
that both `ShooterGame.exe` and `ShooterGameServer.exe` load from their own folder.
Everything it needs (code layouts, shader formats, function addresses) is read at build
or load time from the exes and the PDBs Wildcard ships next to them. Nothing from the
game is ever committed here.

## Where it stands

| Piece | State |
| --- | --- |
| Shader translation (D3D11 bytecode to Vulkan SPIR-V) | All 271,200 shaders in the game translate. Checked on the GPU against D3D11: compute 93/93, global pixel 477/477, vertex 72/72, a 1-in-20 slice of every material shader (82.2M values identical), plus 4-instance GPU instancing `difftest` across a 1-in-30 slice of all material vertex shaders (1,511/1,511 passed, 19.3M identical values, 0 different). |
| Converted shaders read by the game's own code | 287,641 of 287,641 (`enginecheck`). |
| Vulkan renderer & client CPU fixes (`-vulkan`) | Built and patched in with wait-free bind remapping, zero-alloc order-independent opaque-pass GPU instancing (up to 240 static meshes/draw across interleaved bases; `-noarkinstancing` to disable), and 6 PDB-verified client game-thread detours (`FName`, `FindFunctionByName`, `TickStasisForCharacter`, stasis `SetTimerForNextTick` parking; `-noarkcpufix` to disable). Verified offline (`benchcheck`, `enginecheck`, `samplercheck`, 10/10 unit tests); live client fps run pending. |
| Benchmark that plays itself, client and server | Built and checked offline (`benchcheck`, `samplercheck`); live Linux server bench running on the VPS across all 6 maps. |
| Server resource cuts | Live on the VPS (`crates/arkfix` Wave 9 + lock-free `jemalloc5` + `zswap` `zstd` cold-page reclaim): empty server 72% -> 2–6% CPU (`-nitradotest2`); busy server (30 fake players @ 120 Hz) **5.2× faster game thread on The Island** (5.44 -> 1.05 ms, CPU 66–73% -> 21%, p99 171 -> 13.6 ms), **3.8–4.2× faster on Ragnarok** (6.32 -> 1.52–1.67 ms, CPU 86% -> 28–30%, p99 178 -> 10.3 ms), **2.8× faster on Gen2** (6.43 -> 2.27–2.62 ms, CPU 89% -> 36–41%); **all 6 maps online simultaneously cut from ~45.1 GB (+swap) to 21.48 GB physical RAM** (-52.4%, 22.5 GB free). Details in [PERF.md](PERF.md) and [docs/server.md](docs/server.md). |
| Cluster and panel | Live on the VPS: all 12 maps in one cluster, 6 maps running side by side with `MemoryKSM=yes`, lock-free `jemalloc5`, and `zswap` (`zstd` + `zsmalloc`) + `ark-reclaim-cold`. See [docs/panel.md](docs/panel.md). |

No client fps numbers yet: those runs need the PC with no other game open.

## Quick start

Needs Rust (stable), ARK: Survival Evolved installed through Steam, and Windows.
Set `ARK_DIR` if the game is not in the default Steam folder.

```
cargo build --release                      # target\release\d3d11.dll
bun tools/bench/run.ts spawn-point                      # client: 60 s at the spawn point, D3D11 then Vulkan
bun tools/bench/run.ts base                             # client: fps as a base grows to 3,000 pieces
bun tools/bench/run.ts base --renderer headless         # client CPU only, null renderer (no GPU calls)
bun tools/bench/run.ts base --renderer headless --join  # the same, joined to a local server as on the VPS
bun tools/bench/run.ts server-idle --server              # dedicated server with nobody on it
```

Each run builds the DLL, installs it with a script, launches, waits for the script to
quit, copies the results to `target\bench\`, removes the DLL and prints a table.
[docs/benchmark.md](docs/benchmark.md) has the scripts and what every number means.

To play with it yourself: copy `target\release\d3d11.dll` into
`ShooterGame\Binaries\Win64\`, add `-vulkan` to the launch options for the Vulkan
renderer, and delete the file to go back. Single-player and servers without BattlEye
only: BattlEye may kick or ban for an extra DLL. Logs land next to the exe
(`ark-render.log`, `ark-render-profile.txt`).

## Fast VPS workflow & mod suite

For server/panel/mod iteration without 130 s restarts or PowerShell/SSH quoting bugs ([docs/modding.md](docs/modding.md)):

```
bun tools/vps.ts build [livemods|arkfix|panel|modharness] --fast [--testmap <name>]
bun tools/vps.ts exec <script.sh> [args...]        # run a saved script on the VPS, no quoting layers
bun tools/vps.ts deploy                            # deploy committed HEAD only (never dirty files)
bun tools/vps.ts testmap up <name> --owner <you> --wait
bun tools/vps.ts wait <map|testmap> ready|stopped|players
bun tools/vps.ts run <map|testmap> <command>       # real output (log delta + StaticExec/reflection)

bun tools/mod/mod.ts new <dir> --id 123456789 --name "MyMod"
bun tools/mod/mod.ts build <dir>                   # cooked data-only .uasset + .mod (~10 ms, no Dev Kit)
bun tools/mod/mod.ts test <dir-or-id>              # live-mount on warm testmap + reflect/spawn/census (~1.6 s)
bun tools/mod/mod.ts watch <dir>                   # rebuild + retest on every save
bun tools/mod/mod.ts cook <dir>                    # script ARK Dev Kit cook for meshes/textures/graphs
```

## Why ARK is slow

Read from the shipped binaries (details and proof in [docs/findings.md](docs/findings.md)):

- **Bases:** every wall and foundation is its own actor and its own draw calls; the
  engine has no way to batch them. Frame rate falls as a base grows.
- **Game thread:** single-player runs the server's simulation (creatures, structures,
  Blueprints) and the client on the same game thread. The engine is a 4.x Unreal fork
  without later scaling features (no GC clusters, no replication graph, no significance
  manager).
- **Folk fixes:** `-useallavailablecores` and `-high` are never read by either exe.
  `-usehyperthreading` is (the engine counts 24 cores instead of 12 on a 3900X).
- **Server:** network replication is already split across threads per player; the cost
  is simulation and saves. An empty server ticks at 10–120 Hz unless started with the
  server's own `-nitradotest2` switch, which drops it to 3 Hz while nobody is connected.

## How it works

[docs/architecture.md](docs/architecture.md) has the full picture. In short:

1. Windows loads `d3d11.dll` from the exe's folder first, so ours loads into the game.
2. It reads the exe's PDB and finds the renderer object (`GDynamicRHI`) and the engine.
3. Renderer: it swaps the renderer's two method tables (171 and 266 methods) for copies
   that time every call. With `-vulkan` it turns on the Vulkan renderer Unreal already
   linked into the exe and feeds it our translation of ARK's D3D11 shaders.
4. Benchmark: with `-arkbench` it hooks the engine's tick and plays a script on the
   game thread, records, and profiles with a 1 kHz sampler.

## Layout

| Path | What |
| --- | --- |
| `crates/ark-render` | The DLL: loading, renderer hooks, Vulkan patching, benchmark, sampler. |
| `crates/dxbc` | DXBC reader and the DXBC to SPIR-V translator, plus Unreal's shader formats. |
| `crates/vkrhi` | Our own Vulkan core with D3D11 binding slots (fallback renderer). |
| `crates/arkpdb` | Reads the PDBs; generates the renderer interface; `pdbscan` tool. |
| `crates/panel` | The server website (`ark-panel`) and its setup script. |
| `crates/arkfix` | Linux dedicated server `LD_PRELOAD` performance patches (`libarkfix.so`). |
| `crates/modharness` | Hot-reloading in-process test & reflection harness for warm VPS testmaps (`libmodharness.so`). |
| `crates/arkrcon` | RCON client shared by the benchmark and the panel. |
| `crates/difftest`, `crates/vkcheck` | Run translated shaders against D3D11 and the Vulkan driver. |
| `tools/bench` | Benchmark runner and scripts. |
| `tools/vps.ts` | Zero-quoting VPS runner: `exec`, incremental `--fast` `build`, HEAD-only `deploy`, `testmap`/`wait`/`run`. |
| `tools/mod` | Mod suite: `mod.ts` (`new`/`build`/`test`/`watch`/`cook`/`inspect`), cooked `.uasset`/`.mod` writer (`uasset.ts`), warm test runner (`test.ts`). |
| `docs/` | Findings, server plan, architecture, benchmark, modding & fast VPS loop (`docs/modding.md`). |

Agents working here: read [AGENTS.md](AGENTS.md) first.
