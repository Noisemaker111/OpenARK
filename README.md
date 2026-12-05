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
| Shader translation (D3D11 bytecode to Vulkan SPIR-V) | All 271,200 shaders in the game translate. Checked on the GPU against D3D11: compute 93/93, global pixel 477/477, vertex 72/72, plus a 1-in-20 slice of every material shader (82.2M values identical). |
| Converted shaders read by the game's own code | 287,641 of 287,641 (`enginecheck`). |
| Vulkan renderer in the game (`-vulkan`) | Built and patched in, not yet run in the game. |
| Benchmark that plays itself, client and server | Built and checked offline (`benchcheck`, `samplercheck`); not yet run in the game. |
| Server resource cuts | Empty server measured on the VPS: 72% of a core by default, 5% with the server's own idle switch (about 14x less). Everything else in [docs/server.md](docs/server.md). |
| Cluster and panel | Live on the VPS: all 12 maps in one cluster, each started on demand; The Island and Ragnarok tested together. See [docs/panel.md](docs/panel.md). |

No client fps numbers yet: those runs need the PC with no other game open.

## Quick start

Needs Rust (stable), ARK: Survival Evolved installed through Steam, and Windows.
Set `ARK_DIR` if the game is not in the default Steam folder.

```
cargo build --release                      # target\release\d3d11.dll
tools\bench\run.ps1 spawn-point            # client: 60 s at the spawn point, D3D11 then Vulkan
tools\bench\run.ps1 base                   # client: fps as a base grows to 3,000 pieces
tools\bench\run.ps1 server-idle -Server    # dedicated server with nobody on it
```

Each run builds the DLL, installs it with a script, launches, waits for the script to
quit, copies the results to `target\bench\`, removes the DLL and prints a table.
[docs/benchmark.md](docs/benchmark.md) has the scripts and what every number means.

To play with it yourself: copy `target\release\d3d11.dll` into
`ShooterGame\Binaries\Win64\`, add `-vulkan` to the launch options for the Vulkan
renderer, and delete the file to go back. Single-player and servers without BattlEye
only: BattlEye may kick or ban for an extra DLL. Logs land next to the exe
(`ark-render.log`, `ark-render-profile.txt`).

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
| `crates/arkrcon` | RCON client shared by the benchmark and the panel. |
| `crates/difftest`, `crates/vkcheck` | Run translated shaders against D3D11 and the Vulkan driver. |
| `tools/bench` | Benchmark runner and scripts. |
| `docs/` | Findings, server plan, architecture, benchmark. |

Agents working here: read [AGENTS.md](AGENTS.md) first.
