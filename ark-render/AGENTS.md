# Working in ark-render

`ark-render/` is the **ARK: Survival Evolved (ASE, UE `4.5`-era fork)** workspace inside OpenARK.

Root owns the [OpenARK roadmap](../STATE.md), [shared policies](../AGENTS.md), and [CLI guide](../docs/CLI.md). Read root `STATE.md` and `AGENTS.md` before acting, and run shared commands from the repository root via `bun tools/openark.ts <command> --engine=ase`.

Local ASE records and docs: [ASE cluster & proof record](STATE.md), [ASE history](docs/HISTORY.md), [products map](docs/PRODUCTS.md), [server runbook](docs/server.md), [benchmark guide](docs/benchmark.md), and [binary findings](docs/findings.md).

## Engine Architecture & Ownership

- **Thin ASE adapter:** `crates/dxbc` translates UE `4.5` shaders (`DXBC -> SPIR-V`); `crates/ark-loader` / `crates/ark-render` hand off D3D11 before unmodified native Slate via synchronized `DirectD3d11BeforeSlate`. ASE shares renderer contracts and the strict pixel gate (`../asa-render/crates/ark-render-lint` `E001`–`E010`) with ASA; the live `200+ FPS` path is ASA's custom 6-pass Rust Vulkan renderer (`ark-vk-renderer` + `ark-renderer-host` + `cutover.rs`, per [NORTH_STAR.md](../NORTH_STAR.md)) — keep this adapter thin and never fork shared contracts.
- **Shared core boundary:** Shared renderer, streaming companion (`../asa-render/crates/ark-patcher`), and shared contract crates live canonically in `../asa-render/`. Keep `-arkstream` unset at zero streaming overhead on normal Steam installs. Keep source modules cohesive and `<= 1,000` lines per file (enforced by `openark hygiene-check`).

## Binary & PDB Truth

ARK: Survival Evolved is a closed UE 4.x fork (4.5-era core + 4.1x/4.2x backports), and Wildcard ships full PDBs next to both exes (`ShooterGame.pdb`, `ShooterGameServer.pdb`). Always read class layouts, vtable slots, and RVAs from the PDBs/exes — never guess from stock UE4.

- `pdbscan <pdb|client|server>` (`target/release/pdbscan.exe`, indexed in `target/pdbscan-index/`) answers `find`, `class`, `vtable`, `disasm`, `xref`, `sdk`, `field`, `calls`/`callers`/`cg`, `ini`, `summary`, `linux`, `enum`, `parity-cvar`, and `atlas` in `<1 s`.
- Build-time client layouts come from `crates/arkpdb/src/bindings.rs`; client and server layouts differ (server resolves at load time).

## ASE Safety & Operational Guardrails

- **Cloud-first compute routing (`compute` / VPS):** Route heavy builds, tests, Linux `.so` builds, and live server proofs off Jon's PC via `compute` or `bun tools/vps.ts`. Run local Windows-only proofs only while no game is running. Never pause by time of day.
- **Hold on Jon's playable Steam ASE install:** Do not touch `d3d11.dll` in Jon's playable Steam ASE folder until Jon approves.
- **Isolated launches & saves:** Launch ASE or its server for proof only via `bun tools/bench/run.ts` (installs DLL, runs script, removes DLL; `-AltSaveDirectoryName=ArkBench`).
- **Prove in code first & measure before fixing:** Isolate logic into pure functions with millisecond offline tests (`cargo test` / `bun test`) before live runs. Use `difftest`/`vkcheck`/`ueconvert` for shaders, `enginecheck` for formats, `benchcheck`/`samplercheck` for hooks, and before/after `run.ts` for speed claims.
- **Unified `[!CanSee] -> Zero Work`, zero visual downgrades:** Remove work via one visibility oracle; never disable visible graphics to buy fake FPS.
- **Safe VPS rollouts:** People play on `147.135.6.166` (`/srv/ark`). Test on `ark testmap` copies (`bun tools/vps.ts warm up` / `prove`), and ship to live maps only via `bun tools/vps.ts ship` once approved ([docs/server.md](docs/server.md)). Clean up testmaps and Wine clients when done.

## CLI & Owner Runbooks

Prefer the root CLI (`bun tools/openark.ts <command> --engine=ase`; see [CLI guide](../docs/CLI.md)). Direct ASE owner runbooks (run from `ark-render/`):

```bash
bun tools/check.ts [--json] [--list]                    # Parallel tools/ tests + tsc + repo-check
bun tools/vps.ts test [<crate|dll>...]                  # Linux crates or Windows crates via Wine
bun tools/vps.ts check dll | build dll [--release]      # Fast Windows DLL check / build on VPS
bun tools/vps.ts web check                              # Worktree-safe panel web tsc + UI check
bun tools/vps.ts bench-testmap --map <Map> [--cpu|--ram|--perf]
bun tools/worktree-setup.ts [--check]                   # OpenARK worktree bootstrap (both engines; = openark setup-worktree)
bun tools/vps.ts ship [--dry-run]                       # Unified build, stage, promote & client publish
```

## Things That Bit Before

- `AShooterPlayerController` primary vtable symbol is `??_7AShooterPlayerController@@6BAActor@@@` (named by first base).
- Server vtables differ from client; match function addresses in the table when code runs in both.
- `GetThreadContext` needs 16-byte aligned `CONTEXT`; `Sleep(1)` sleeps 15.6 ms without high-res waitable timer.
- `DllMain` runs under loader lock: no DLL loads, no cross-thread waits, and never allocate while another thread is suspended.
- `-useallavailablecores` and `-high` do nothing in either exe ([docs/findings.md](docs/findings.md)).

## Layout

- `crates/ark-loader` / `crates/ark-render`: signed `d3d11.dll` loader + hot-swappable `ark_payload.dll` (client hooks, Vulkan/D3D11 bridge, `cpufix`, `visfix`, `chunkmerge`, `browserfix`, `modsync`, `hitreg`, `bench`).
- `crates/dxbc` / `crates/vkrhi`: DXBC-to-SPIR-V translator & Vulkan RHI core.
- `crates/ark-stream` / `crates/ark-texwire`: separate-folder thin-client live streaming.
- `crates/arkfix` / `crates/livemods` / `crates/ark-server-abi` / `crates/ark-contracts`: Linux server perf, live mods, and verified ABI contracts.
- `crates/panel` / `crates/arkpdb` / `crates/arkrcon` / `crates/ark-metrics`: cluster panel & `ark` CLI, PDB scanner, RCON, metrics.
- `docs/`: [findings.md](docs/findings.md), [server.md](docs/server.md), [panel.md](docs/panel.md), [architecture.md](docs/architecture.md), [benchmark.md](docs/benchmark.md), [PERF.md](docs/PERF.md), [modding.md](docs/modding.md), [HISTORY.md](docs/HISTORY.md).
