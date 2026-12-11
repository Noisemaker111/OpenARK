# Working in ark-render

The goal is one unified product covering **ARK: Survival Evolved (ASE)** and sibling **ARK: Survival Ascended (`../asa-render`)**: a full custom Rust Vulkan 1.3 renderer that matches native visuals 1:1 before optimizing speed/VRAM, optional `<0.54 GB` separate-folder streaming, and ultra-cheap Linux dedicated servers — delivered via `../asa-render/crates/ark-patcher`.

Read [`STATE.md`](STATE.md) (live cluster status) and the **canonical Master Phase → Track Board** in [`../asa-render/STATE.md`](../asa-render/STATE.md) before changing anything. Historical logs live in [`docs/HISTORY.md`](docs/HISTORY.md).

## Non-Negotiable Architecture & Focus Rules

- **One Master Plan (`Phase 1–4`, numbered `Track 1..N`):** Every task maps to an active `Phase X · Track Y` in [`../asa-render/STATE.md`](../asa-render/STATE.md). Do not invent ad-hoc Waves, side-quests, or legacy cleanup tracks.
- **Single Active Renderer Path (Real Shaders Only):**
  - ASE translates real UE 4.5 shaders via `crates/dxbc` (`DXBC -> SPIR-V`), hands off D3D11 to Vulkan via synchronized `DirectD3d11BeforeSlate`, and plugs into the shared Vulkan 1.3 pass runner (`../asa-render/crates/ark-vk-pipeline`) and strict pixel gate (`../asa-render/crates/ark-render-lint` `E010`).
  - **FROZEN LEGACY — DO NOT INVEST:** Do not extend the legacy `../asa-render/crates/ark-renderer-host` / `live.wgsl` UObject-scraping simulator (scheduled for deletion in `Phase 2 · Track 5`).
- **1:1 Visuals First, Then Speed:** Zero premature FPS/VRAM claims before visuals match native UE4 1:1. Once 1:1 holds, optimize via `[!CanSee] -> Zero Work` culling, persistent pipeline caching, and SPIR-V shader optimization gated by `E010`.
- **Single Source of Truth, Cohesive Colocation & DRY:** Keep shared renderer, streaming, and companion-app code in `../asa-render` and keep ASE a thin engine adapter. Colocate cohesive domain logic cleanly, cut repetition and dead bloat, and **never** enforce arbitrary line-count caps or churn files to satisfy a line limit.
- **`ark-patcher` Separate-Dir Tiny Install:** Performance & Bug Fixes patches an existing Steam install reversibly; Tiny Install (Streaming) ALWAYS installs fresh into its own separate `<Game> (Stream)` directory — never shrink, mutate, or delete existing Steam files.

## 4 Independent Products (`docs/PRODUCTS.md`)

1. **Custom Vulkan 1.3 Renderer & Client Perf (`client-perf`):** `crates/ark-loader`, `crates/ark-render`, `crates/dxbc`, plugged into shared `../asa-render/crates/ark-vk-pipeline` (`-arkstream` unset = `0` overhead).
2. **Thin-Client Live Streaming (`live-stream`):** `crates/ark-stream`, `crates/ark-texwire`, `ark_symbols.bin` (`338.5 -> 0.37–0.54 GB`, separate-dir install only).
3. **Dedicated Server (`dedicated-server`):** `crates/arkfix`, `crates/livemods`, `crates/ark-server-abi`, `crates/panel` (live 6-map VPS cluster).
4. **Shared Platform, SDK & Tooling (`ark-platform`):** `crates/arkpdb` (`pdbscan`), `crates/ark-contracts`, `crates/ark-metrics`, `tools/vps.ts`, `tools/bench/run.ts`.

## Binary & PDB Truth

ARK is a closed UE 4.x fork (4.5-era core + 4.1x/4.2x backports), and Wildcard ships full PDBs next to both exes (`ShooterGame.pdb`, `ShooterGameServer.pdb`). Always read class layouts, vtable slots, and RVAs from the PDBs/exes — never guess from stock UE4.

- `pdbscan <pdb|client|server>` (`target/release/pdbscan.exe`, indexed in `target/pdbscan-index/`) answers `find`, `class`, `vtable`, `disasm`, `xref`, `sdk`, `field`, `calls`/`callers`/`cg`, `ini`, `summary`, `linux`, `enum`, `parity-cvar`, and `atlas` in `<1 s`.
- Build-time client layouts come from `crates/arkpdb/src/bindings.rs`; client and server layouts differ (server resolves at load time).

## Repo Rules

- **Nothing from the game is committed:** no exes, PDBs, shaders, assets, or dumps. Check `git status` before committing.
- **Cloud-first compute routing (`compute` / VPS):** Route heavy builds, tests, Linux `.so` builds, and live server proofs off Jon's PC via `compute` or `bun tools/vps.ts`. Run local Windows-only proofs only while no game is running. Never pause by time of day. Hold on touching `d3d11.dll` in Jon's playable Steam ASE folder until Jon approves.
- **Isolated launches & saves:** Launch ARK or its server for proof only via `bun tools/bench/run.ts` (installs DLL, runs script, removes DLL; `-AltSaveDirectoryName=ArkBench`).
- **Prove in code first & measure before fixing:** Isolate logic into pure functions with millisecond offline tests (`cargo test` / `bun test`) before live runs. Use `difftest`/`vkcheck`/`ueconvert` for shaders, `enginecheck` for formats, `benchcheck`/`samplercheck` for hooks, and before/after `run.ts` for speed claims.
- **Unified `[!CanSee] -> Zero Work`, zero visual downgrades:** Remove work via one visibility oracle; never disable visible graphics to buy fake FPS.
- **Safe VPS rollouts:** People play on `147.135.6.166` (`/srv/ark`). Test on `ark testmap` copies (`bun tools/vps.ts warm up` / `prove`), and ship to live maps only via `bun tools/vps.ts ship` once approved (`docs/server.md`). Clean up testmaps and Wine clients when done.

## Build & Checks

```bash
bun tools/check.ts [--json] [--list]                    # Parallel tools/ tests + tsc + repo-check (~2 s)
bun tools/dev.ts ctx|sym|files|art|verify <crate|path>  # ONE-call agent preflight/verify (canonical impl in ../asa-render/tools/dev.ts) — use FIRST, replaces read/grep/compute-discovery loops
bun tools/vps.ts test [<crate|dll>...]                  # Linux crates or Windows crates via Wine
bun tools/vps.ts check dll | build dll [--release]      # Fast Windows DLL check / build on VPS
bun tools/vps.ts web check                              # Worktree-safe panel web tsc + UI check
bun tools/vps.ts bench-testmap --map <Map> [--cpu|--ram|--perf]
bun tools/worktree-setup.ts [--check]                   # <1 s worktree bootstrap
bun tools/vps.ts ship [--dry-run]                       # Unified build, stage, promote & client publish
```

## Things That Bit Before

- `AShooterPlayerController` primary vtable symbol is `??_7AShooterPlayerController@@6BAActor@@@` (named by first base).
- Server vtables differ from client; match function addresses in the table when code runs in both.
- `GetThreadContext` needs 16-byte aligned `CONTEXT`; `Sleep(1)` sleeps 15.6 ms without high-res waitable timer.
- `DllMain` runs under loader lock: no DLL loads, no cross-thread waits, and never allocate while another thread is suspended.
- `-useallavailablecores` and `-high` do nothing in either exe (`docs/findings.md`).

## Layout

- `crates/ark-loader` / `crates/ark-render`: signed `d3d11.dll` loader + hot-swappable `ark_payload.dll` (client hooks, Vulkan/D3D11 bridge, `cpufix`, `visfix`, `chunkmerge`, `browserfix`, `modsync`, `hitreg`, `bench`).
- `crates/dxbc` / `crates/vkrhi`: DXBC-to-SPIR-V translator & Vulkan RHI core.
- `crates/ark-stream` / `crates/ark-texwire`: `<0.54 GB` thin-client live streaming.
- `crates/arkfix` / `crates/livemods` / `crates/ark-server-abi` / `crates/ark-contracts`: Linux server perf, live mods, and verified ABI contracts.
- `crates/panel` / `crates/arkpdb` / `crates/arkrcon` / `crates/ark-metrics`: cluster panel & `ark` CLI, PDB scanner, RCON, metrics.
- `docs/`: `findings.md`, `server.md`, `panel.md`, `architecture.md`, `benchmark.md`, `PERF.md`, `HISTORY.md`.
