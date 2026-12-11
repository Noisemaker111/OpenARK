# ark-render

Full-replacement custom Rust Vulkan 1.3 renderer adapter, `0.37–0.54 GB` separate-folder live streaming, and ultra-cheap Linux dedicated server for **ARK: Survival Evolved** — unified with sibling **ARK: Survival Ascended** (`../asa-render`) under one Master Plan ([`../asa-render/STATE.md`](../asa-render/STATE.md)) and one companion app (`../asa-render/crates/ark-patcher`):

- **One Custom Rust Vulkan 1.3 Renderer (ASE + ASA):** Translates real engine shaders (`crates/dxbc` DXBC -> SPIR-V for ASE, `../asa-render/crates/ark-dxil-vk` DXIL -> SPIR-V for ASA), plugs into the shared Vulkan 1.3 pass runner (`../asa-render/crates/ark-vk-pipeline`), renders 3D before unmodified native Slate (`DirectD3d11BeforeSlate`), and gates every pass on strict 1:1 native pixel parity before optimizing speed or VRAM.
- **One Companion App (`../asa-render/crates/ark-patcher`):** Compact `432×312` native Win32 app for both ASE & ASA with independent **Performance & Bug Fixes** (reversible patch on existing Steam install) and **Tiny Install (Streaming)** (fresh install into a separate `<Game> (Stream)` folder — never shrinks, mutates, or deletes existing Steam files).
- **The dedicated server:** use far less CPU and memory for the same world, so one machine can host all 6 live maps in ~1.4 GB physical RAM and an empty server costs close to nothing.
- **Running it:** one cluster of every map, managed from a website by the owner and friends: start any map, travel between them, players, settings, backups, console ([docs/panel.md](docs/panel.md)).

It is a mod for your own install, not a copy of the game. On Windows, players install a
tiny one-time `d3d11.dll` loader (`crates/ark-loader`) next to `ShooterGame.exe` (or
`ShooterGameServer.exe`) that verifies and hot-swaps signed `ark_payload.dll` updates
(`crates/ark-render`) between frames with zero disconnect. Everything it needs (code
layouts, shader formats, function addresses) is read at build or load time from the exes
and the PDBs Wildcard ships next to them. Nothing from the game is ever committed here.

## Where it stands

| Piece | State |
| --- | --- |
| Shader translation (D3D11 bytecode to Vulkan SPIR-V) | All 271,200 shaders in the game translate. Checked on the GPU against D3D11: compute 93/93, global pixel 477/477, vertex 72/72, a 1-in-20 slice of every material shader (82.2M values identical), plus 4-instance GPU instancing `difftest` across a 1-in-30 slice of all material vertex shaders (1,511/1,511 passed, 19.3M identical values, 0 different). |
| Converted shaders read by the game's own code | 287,641 of 287,641 (`enginecheck`). |
| Vulkan renderer & client CPU/render fixes | Built and patched in: wait-free Vulkan bind remapping + order-independent opaque-pass GPU instancing (up to 240 meshes/draw; `-noarkinstancing`), 32 m static base `chunkmerge` (D3D11 + Vulkan), lock-free slab `GMalloc`, O(1) `FTickTaskManager`, fused-SSE2 `FrustumCull`, Slate subtree pruning, and PDB-verified `cpufix` (`-noarkcpufix`). Live 0-GPU headless A/B (`docs/PERF.md` #23): open world **162 -> 204 CPU fps (+25.9%)**, 3,000-piece base **90 -> 194 CPU fps (2.16×, 2,903 pieces -> 16 chunks)**, 300 tames **-41.9% RT cycles**, cold load **62.5–83.5 s** (~2.4–3× faster). Live RTX 3070 GPU-bound fps run pending. |
| Client auto-updater, join & server list | One-time `d3d11.dll` loader + Ed25519/SHA-256 signed `ark_payload.dll` with anti-downgrade, 5-frame crash rollback, and **~1–5 s live in-server hot-reload** (zero disconnect). Our servers list in **0.6 s**, scrolling fetches on demand without a 5,000-server router flood, mods auto-install before join, handover refreshes Steam `OWNINGID`, and crash-during-load rejoins work immediately (no 5-min lockout). |
| Combat sync, animated hitboxes & reload fixes | Live on the server (`crates/livemods`): **1 MB/s** client net speed + **1000 Hz** replication within 150 m, unfrozen dedicated-server animated skeletal hitboxes (`LastMeshGameplayRelevantTime` + mesh tick/kinematic flags), crossbow/longneck reload-stuck fix (**0/50** and **0/20** stuck vs 5/70 and 1/20 stock), and client-assisted arrow hit judge with packmate hit hold. |
| Benchmark that plays itself, client and server | Built and checked offline (`benchcheck`, `samplercheck`); live Linux server bench (`tools/bench/bench.sh`, `trial-ab.sh`) running on the VPS across all 6 maps. |
| Server resource cuts | Live on the VPS (`crates/arkfix` + `crates/livemods` zero-poll inotify + lock-free `jemalloc5` + `zswap` `zstd` cold-page reclaim): empty server 72% -> 2–6% CPU (`-nitradotest2`); busy server (30 fake players @ 120 Hz) **5.2× faster game thread on The Island** (5.44 -> 1.05 ms, CPU 66–73% -> 21%, p99 171 -> 13.6 ms), **3.8–4.2× faster on Ragnarok** (6.32 -> 1.52–1.67 ms), **2.8× faster on Gen2** (6.43 -> 2.27–2.62 ms); observation-driven **adaptive tick** (120 Hz within 150 m, full-rate Matinees, 15–60 Hz 150–240 m) + **10 Hz repopulation** cut another **~40% game-thread instructions/tick** (0.78M vs 1.30M, ~44% with active dinos; worst-tick spikes 25–93 ms vs 67–442 ms); **all 6 maps online cut from ~45.1 GB (+swap) to 21.48 GB physical RAM** (-52.4%, 22.5 GB free). Details in [docs/PERF.md](docs/PERF.md) and [docs/server.md](docs/server.md). |
| Cluster, panel & 1-command rollout | Live on the VPS: all 12 maps in one cluster, 6 running side by side, managed from [docs/panel.md](docs/panel.md). One command (`bun tools/vps.ts ship`) builds, stages (`ark stage all`), hot-swap promotes (`ark promote all`), and pushes live signed client updates with zero restarts. |

GPU-bound RTX 3070 client fps runs need the PC with no other game open; CPU-side headless client numbers are already measured in [docs/PERF.md](docs/PERF.md).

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

To play on our cluster: download the one-time **JonsPatch** loader (`d3d11.dll`) from
the panel ([docs/panel.md](docs/panel.md)) into `ShooterGame\Binaries\Win64\`; signed
`ark_payload.dll` updates then hot-load automatically on launch and in-game (~1–5 s, zero
disconnect). For local dev builds, copy `target\release\d3d11.dll` (from `ark-loader`) and
sign `ark_payload.dll` locally with `bun tools/publish-client-dll.ts --sign-local <Win64>/ark-payload`.
Add `-vulkan` for the Vulkan renderer; delete `d3d11.dll` to go back. Single-player and
servers without BattlEye only: BattlEye may kick or ban for an extra DLL. Logs land next
to the exe (`ark-render.log`, `ark-render-profile.txt`, `ark-render-diag.jsonl`).

## Fast VPS workflow, 1-command rollout & mod suite

One command ships server, panel, and client changes end to end (zero map restarts, ~1–5 s
live client hot-reload), and the warm-pair loop iterates on edits in ~3–5 s ([docs/server.md](docs/server.md), [docs/modding.md](docs/modding.md)):

```
bun tools/vps.ts ship [--dry-run] [--skip-client] [--keep-warm] [--maps <list>|all] [--note "..."]
bun tools/vps.ts warm up --map TheIsland           # start warm testmap + client once
bun tools/vps.ts prove <arkfix|livemods|mod>       # hot-swap & prove against warm pair (~3–5 s)
bun tools/vps.ts warm down --map TheIsland         # tear down warm pair when done
bun tools/vps.ts build [livemods|arkfix|panel|dll] --fast [--testmap <name>]
bun tools/vps.ts exec <script.sh> [args...]        # run a saved script on the VPS, no quoting layers
bun tools/vps.ts rollback web|<map>                # instant rollback (<1 s hot-swap on maps)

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

1. Windows loads our one-time `d3d11.dll` loader (`crates/ark-loader`) from the exe's folder first; it forwards all 51 D3D11 exports to System32, owns the atomic hook registry, and loads the latest Ed25519-signed `ark_payload.dll` (`crates/ark-render`), hot-swapping newer versions between frames without disconnecting.
2. The payload reads the exe's PDB to resolve `GDynamicRHI`, engine/UI/network hooks, and client CPU/visibility/browser fixes.
3. Renderer: with `-vulkan` it activates Unreal's linked Vulkan renderer and feeds it our DXBC-to-SPIR-V translation with opaque-pass GPU instancing; on both D3D11 and Vulkan, `chunkmerge` collapses static base walls into 32 m meshes.
4. Server & live ops: `libarkfix.so` and `liblivemods.so` hot-swap in-process on Linux cluster maps (~50–80 ms, zero restarts) for CPU/RAM cuts, adaptive tick, high-rate combat sync with animated hitboxes, hit judging, live mod mounting, and instant client payload broadcasts.
5. Benchmark: with `-arkbench` it hooks the engine's tick and plays a script on the game thread, records, and profiles with a 1 kHz sampler.

## Layout

| Path | What |
| --- | --- |
| `crates/ark-loader`, `crates/ark-loader-abi` | One-time `d3d11.dll` D3D11 proxy, atomic Windows x64 hook registry, Ed25519/SHA-256 HTTPS updater, 5-frame crash rollback, and loader/payload ABI. |
| `crates/ark-render` | Hot-swappable `ark_payload.dll`: Vulkan & `chunkmerge`, `cpufix`/`visfix`/`mallocfix`/`tickfix`, `browserfix`, `modsync`, `hitreg`, benchmark, sampler. |
| `crates/dxbc` | DXBC reader and the DXBC to SPIR-V translator, plus Unreal's shader formats. |
| `crates/vkrhi` | Our own Vulkan core with D3D11 binding slots (fallback renderer). |
| `crates/arkpdb` | Reads the PDBs; generates the renderer interface; `pdbscan` tool. |
| `crates/panel` | The server website (`ark-panel`), `ark` CLI, staging/promotion gate, and setup script. |
| `crates/arkfix` | Hot-swappable Linux dedicated server `LD_PRELOAD` performance, adaptive-tick, forked-save & rejoin patches (`libarkfix.so`). |
| `crates/livemods` | Hot-swappable Linux server live mod mounting, high-rate combat sync/animated hitboxes, hit judge, weapon-sync, census, analytics & client payload broadcast (`liblivemods.so`). |
| `crates/arkhook` | Atomic indirect-jump hook registry shared by hot-swappable Linux server libraries. |
| `crates/modharness` | Hot-reloading in-process test & reflection harness for warm VPS testmaps (`libmodharness.so`). |
| `crates/offpc` | Testmap-only library for off-PC Wine staging clients. |
| `crates/arkrcon` | RCON client shared by the benchmark and the panel. |
| `crates/difftest`, `crates/vkcheck` | Run translated shaders against D3D11 and the Vulkan driver. |
| `tools/bench` | Benchmark runner, warm-exec FIFO runner, and scripts. |
| `tools/vps.ts`, `tools/publish-client-dll.ts` | Zero-quoting VPS runner (`ship`, `warm`, `prove`, `build`, `deploy`, `rollback`, `testmap`) and Ed25519 client payload signer/publisher. |
| `tools/mod` | Mod suite: `mod.ts` (`new`/`build`/`test`/`watch`/`cook`/`inspect`), cooked `.uasset`/`.mod` writer (`uasset.ts`), warm test runner (`test.ts`). |
| `docs/` | Findings, server & rollout ([docs/server.md](docs/server.md)), panel ([docs/panel.md](docs/panel.md)), architecture ([docs/architecture.md](docs/architecture.md)), perf ledger ([docs/PERF.md](docs/PERF.md)), benchmark ([docs/benchmark.md](docs/benchmark.md)), modding ([docs/modding.md](docs/modding.md)), analytics ([docs/analytics.md](docs/analytics.md)). |

Agents working here: read [AGENTS.md](AGENTS.md) first.
