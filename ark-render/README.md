# ark-render

ARK: Survival Evolved (UE `4.5`-era fork) engine workspace inside [OpenARK](../README.md).

Roadmap, shared policies, and the unified CLI live at the repository root: [OpenARK roadmap](../STATE.md), [shared instructions](../AGENTS.md), and [CLI guide](../docs/CLI.md). Shared renderer contracts, strict pixel gating (`../asa-render/crates/ark-render-lint`), and the companion app (`../asa-render/crates/ark-patcher`) live canonically in `../asa-render/`; the live `200+ FPS` renderer there is the custom 6-pass Rust Vulkan path (`ark-vk-renderer` + `ark-renderer-host` + `cutover.rs`, per [NORTH_STAR.md](../NORTH_STAR.md)). This workspace stays a thin UE `4.5` adapter on top of those shared contracts.

For current ASE cluster status, proof records, and measurements, see [STATE.md](STATE.md) and [docs/PERF.md](docs/PERF.md). Agents working in this workspace should read [AGENTS.md](AGENTS.md).

## How it works

See [docs/architecture.md](docs/architecture.md) and [docs/findings.md](docs/findings.md) for binary and runtime details:

1. **Loader & signed payload:** Windows loads `d3d11.dll` (`crates/ark-loader`) next to `ShooterGame.exe` or `ShooterGameServer.exe`. It forwards all 51 D3D11 exports to System32, owns the atomic hook registry, and loads/hot-swaps Ed25519-signed `ark_payload.dll` (`crates/ark-render`) with automatic crash rollback.
2. **PDB-driven bindings:** Class layouts, vtables, and function addresses are read from the PDBs Wildcard ships next to the exes (`crates/arkpdb` / `pdbscan`). No game binaries, PDBs, or assets are committed here.
3. **Renderer adapter:** `crates/dxbc` translates UE `4.5` D3D11 shader bytecode (`DXBC -> SPIR-V`) and hands off before unmodified native Slate (`DirectD3d11BeforeSlate`), sharing renderer contracts and the strict `E001`–`E010` pixel gate with ASA (`../asa-render/`).
4. **Dedicated server & live ops:** `libarkfix.so` and `liblivemods.so` hot-swap in-process on Linux cluster maps managed through `ark-panel` ([docs/server.md](docs/server.md), [docs/panel.md](docs/panel.md)).
5. **Isolated benchmark runner:** `-arkbench` hooks the engine tick, runs scripted benchmarks with `-AltSaveDirectoryName=ArkBench`, and profiles with a 1 kHz sampler ([docs/benchmark.md](docs/benchmark.md)).

## Commands & Owner Runbooks

From the OpenARK root, use the shared CLI (`--engine=ase`; see [CLI guide](../docs/CLI.md)):

```bash
bun tools/openark.ts --help
bun tools/openark.ts check --engine=ase
```

### Local Windows client & server proofs

Run from `ark-render/`. Requires Rust (stable), ARK: Survival Evolved installed via Steam, and Windows (set `ARK_DIR` if the game is not in the default Steam folder). See [docs/benchmark.md](docs/benchmark.md).

```bash
cargo build --release                                   # target/release/d3d11.dll
bun tools/bench/run.ts spawn-point                      # client: D3D11 then Vulkan
bun tools/bench/run.ts base                             # client: static base scaling
bun tools/bench/run.ts base --renderer headless         # client CPU only (null renderer)
bun tools/bench/run.ts base --renderer headless --join  # headless client joined to local server
bun tools/bench/run.ts server-idle --server             # idle dedicated server
```

Each `run.ts` invocation builds the DLL, stages it with the benchmark script, runs the game, copies results to `target/bench/`, and removes the DLL on exit. For local dev builds outside `run.ts`, copy `target/release/d3d11.dll` and sign `ark_payload.dll` locally with `bun tools/publish-client-dll.ts --sign-local <Win64>/ark-payload`. Single-player and servers without BattlEye only: BattlEye may kick or ban for an extra DLL. Logs land next to the exe (`ark-render.log`, `ark-render-profile.txt`, `ark-render-diag.jsonl`).

### VPS workflow & mod suite

Run from `ark-render/` (see [docs/server.md](docs/server.md) and [docs/modding.md](docs/modding.md)):

```bash
bun tools/vps.ts ship [--dry-run] [--skip-client] [--keep-warm] [--maps <list>|all] [--note "..."]
bun tools/vps.ts warm up --map TheIsland                # start warm testmap + client once
bun tools/vps.ts prove <arkfix|livemods|mod>            # hot-swap & prove against warm pair
bun tools/vps.ts warm down --map TheIsland              # tear down warm pair
bun tools/vps.ts build [livemods|arkfix|panel|dll] --fast [--testmap <name>]
bun tools/vps.ts exec <script.sh> [args...]             # run a saved script on the VPS
bun tools/vps.ts rollback web|<map>                     # rollback panel or map

bun tools/mod/mod.ts new <dir> --id 123456789 --name "MyMod"
bun tools/mod/mod.ts build <dir>                        # cooked data-only .uasset + .mod
bun tools/mod/mod.ts test <dir-or-id>                   # live-mount on warm testmap
bun tools/mod/mod.ts watch <dir>                        # rebuild + retest on save
bun tools/mod/mod.ts cook <dir>                         # script ARK Dev Kit cook
```

## Layout

| Path | What |
| --- | --- |
| `crates/ark-loader`, `crates/ark-loader-abi` | One-time `d3d11.dll` proxy, atomic Windows x64 hook registry, Ed25519/SHA-256 updater, crash rollback, and loader/payload ABI. |
| `crates/ark-render` | Hot-swappable `ark_payload.dll`: Vulkan/D3D11 bridge & `chunkmerge`, `cpufix`/`visfix`/`mallocfix`/`tickfix`, `browserfix`, `modsync`, `hitreg`, benchmark, sampler. |
| `crates/dxbc`, `crates/vkrhi` | DXBC reader, DXBC-to-SPIR-V translator, Unreal shader formats, and Vulkan RHI core. |
| `crates/ark-stream`, `crates/ark-texwire` | Separate-folder thin-client live streaming and texture wire codecs. |
| `crates/arkpdb` | PDB reader, layout codegen, and `pdbscan` CLI. |
| `crates/panel` | Cluster web panel (`ark-panel`), `ark` CLI, staging/promotion gate, and setup script. |
| `crates/arkfix` | Hot-swappable Linux dedicated server `LD_PRELOAD` perf, adaptive-tick, forked-save & rejoin patches (`libarkfix.so`). |
| `crates/livemods` | Hot-swappable Linux server live mod mounting, combat sync, hitboxes, weapon-sync, census, analytics & client payload broadcast (`liblivemods.so`). |
| `crates/arkhook` | Atomic indirect-jump hook registry shared by hot-swappable Linux server libraries. |
| `crates/modharness`, `crates/offpc` | Hot-reloading test/reflection harness for warm VPS testmaps (`libmodharness.so`) and Wine staging client library. |
| `crates/ark-server-abi`, `crates/ark-contracts`, `crates/ark-metrics`, `crates/arkrcon` | Server ABI specs, shared contracts, metrics, and RCON client. |
| `crates/difftest`, `crates/vkcheck` | Shader differential and Vulkan validation harnesses. |
| `tools/bench`, `tools/vps.ts`, `tools/publish-client-dll.ts`, `tools/mod` | Benchmark runner, VPS workflow, Ed25519 payload signer/publisher, and mod suite. |
| `docs/` | [findings.md](docs/findings.md), [server.md](docs/server.md), [panel.md](docs/panel.md), [architecture.md](docs/architecture.md), [PERF.md](docs/PERF.md), [benchmark.md](docs/benchmark.md), [modding.md](docs/modding.md), [analytics.md](docs/analytics.md), [PRODUCTS.md](docs/PRODUCTS.md), [HISTORY.md](docs/HISTORY.md). |
