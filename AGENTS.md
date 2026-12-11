# Working in asa-render

The goal is one clean product covering **ARK: Survival Ascended (ASA)** and sibling **ARK: Survival Evolved (`../ark-render`)**: a full custom Rust Vulkan 1.3 renderer that matches native visuals 1:1 before chasing speed/VRAM, an optional `<0.65 GiB` separate-folder streaming install, and sub-1 GB dedicated servers — all delivered via `crates/ark-patcher`.

Read [`STATE.md`](STATE.md) (the single canonical **Phase → Track** Master Board for both ASA and ASE) before changing anything. Historical logs live in [`docs/HISTORY.md`](docs/HISTORY.md).

## Non-Negotiable Architecture & Focus Rules

- **One Master Plan (`Phase 1–4`, numbered `Track 1..N`):** Every task maps directly to an active `Phase X · Track Y` in [`STATE.md`](STATE.md). Do not invent ad-hoc Waves, side-quests, or legacy cleanup tracks.
- **Single Active Renderer Path (Real Shaders Only):**
  - Translators: `crates/ark-dxil-vk` (ASA `DXIL -> SPIR-V`) and `../ark-render/crates/dxbc` (ASE `DXBC -> SPIR-V`).
  - Shared Vulkan 1.3 pass runner & router: `crates/ark-vk-pipeline` (`'ARKV'` C-ABI, fail-closed `PassCutoverRouter`).
  - Zero-copy GPU resource import & native UI: `crates/ark-swapchain-interop` + `DirectBackbufferBeforeSlate` (unmodified native Slate drawn on top).
  - Live client hooks: `client/crates/asa-client-prof` (`d3d12_capture` + `real_shader_cutover`).
  - Verification: `crates/ark-render-lint` (`E001`–`E010` strict pixel/8×8-tile differential).
- **FROZEN LEGACY — DO NOT INVEST:** `crates/ark-renderer-host/`, `crates/ark-vk-renderer/`, and `crates/ark-ue-bridge/`'s game-thread `live.wgsl` "Island simulator" are **frozen for deletion (`Phase 2 · Track 5`)**. Do not add features, shader hacks, or audit plumbing to them.
- **1:1 Visuals First, Then Speed:** Cut over passes only when pixel-exact against native (`ark-render-lint check --strict`). Zero premature FPS/VRAM bragging until visuals match 1:1. Once 1:1 holds, optimize via fewer draws (`[!CanSee] -> Zero Work`), persistent pipeline caching, async compute, and SPIR-V shader optimization proven pixel-exact by `E010`.
- **Single Source of Truth, Cohesive Colocation & DRY:** Build shared renderer, streaming, and patcher code once here and plug ASE into it via a thin adapter. Share C-ABI/contract definitions from one place — never copy-paste structs or hook tables. Colocate cohesive domain code cleanly, avoid bloat, and **never** enforce arbitrary line-count caps or churn files to satisfy a line limit.
- **`ark-patcher` Separate-Dir Tiny Install:** Performance & Bug Fixes patches an existing Steam install reversibly; Tiny Install (Streaming) ALWAYS installs fresh into its own separate `<Game> (Stream)` directory — never shrink, mutate, or delete existing Steam files.

## 4 Independent Products (`docs/PRODUCTS.md`)

1. **Custom Vulkan 1.3 Renderer & Client Perf (`client-perf`):** `ark-dxil-vk`, `ark-vk-pipeline`, `ark-swapchain-interop`, `asa-client-loader`, `asa-client-prof`, `ark-render-lint`. Runs on a normal full Steam install (`--no-virtual-ucas`).
2. **Thin-Client Live Streaming (`live-stream`):** `client-stream/`, `asa-iostore`, `client-seed/on-demand-cdn.ts`, `asatool lint stream` (`212.5 -> 0.64 GiB` via separate-dir `StreamBootstrap`, `$0` SteamPipe CDN).
3. **Dedicated Server (`dedicated-server`):** `crates/{asa-loader,asa-payload,asa-abi}`, `gcp-node/asa-server.ts` (`0.91–0.99 GiB` Private RAM, `1.35%` idle CPU, `10.7 s` warm boot, `14 ms` `SaveWorld`, `15.2k` wild dinos).
4. **Shared Platform, SDK & Companion App (`ark-platform`):** `crates/ark-patcher` (`432×312` Win32 app for ASA + ASE), `ark-sdk-gen`, `asa-sdk`, `asa-client-sdk`, `asatool`, `tools/`.

## Binary, SDK & Engine Truth

- ASA Dedicated Server (`AppID 2430930`, BuildID `27074209`, ARK `98.28`) and Client (`BuildID 26821536`, ARK `98.15`) run **UE `5.8.3`**, **Chaos Physics**, **WorldPartition**, and **SQLite3** `.ark` saves.
- **No PDBs ship.** Query RVAs, xrefs, call graphs, CVars, and crashes in `<50 ms` via `target/release/asatool.exe` (`target/asatool-index/*.asaindex` + `sdk-server.json` / `sdk-client.json`).
- **Zero manual hex offsets:** Use generated `crates/asa-sdk` / `crates/asa-client-sdk` (`cargo run --release -p ark-sdk-gen`).
- Proxy DLL loader hook: **`VERSION.dll`** (all 17 System32 exports preserved so `_nvngx.dll` Tensor DLSS loads cleanly).

## Repo Rules

- **Nothing from the game is committed:** no exes, DLLs, PDBs, `.pak`/`.ucas`/`.utoc` files, saves, or dumps. Check `git status` before committing.
- **Keep ASA binaries local only (`C:\Users\Jk101\asa-server\`).** Do not put ASA game files on the VPS.
- **Protect Jon's GPU & PC:** Route heavy builds/tests off Jon's PC via `compute --cloud`. Check `compute status --fast` / run via `compute run --here --need rtx3070` before launching `ArkAscended*.exe`; never run while a game is open, and always clean up `VERSION.dll` and processes on exit.
- **Isolated saves only:** Benchmarks and grinds always use `AltSaveDirectoryName=AsaBench` or `ArkGrind` (`ServerAdminPassword=` LAST in URL).
- **Prove in code first, zero visual downgrades:** Prove logic in offline `cargo test` / `bun test` first, verify live via `grind.ts` / `prove-renderer.ts`, and never disable Clouds, Lumen, VSM, or Nanite to fake FPS.

## Core Commands

```bash
bun tools/check.ts [--allow-running]                       # Full offline gate (~8 s): Rust tests, asatool verify/lint, bun tests, tsc, repo-check
bun tools/dev.ts ctx|sym|files|art|verify <crate|path>    # ONE-call agent preflight/verify (symbol map + built artifacts + remote cargo test summary) — use FIRST, replaces read/grep/compute-discovery loops
bun tools/manifest.ts                                      # <1 s warm: refresh .asaindex, validate SDK dumps, lint CVar + stream closure
cargo run --release -p ark-sdk-gen [-- --check]            # <0.4 s: regenerate/verify typed crates/asa-sdk
bun tools/ship.ts [--client] [--server] [--dry-run]        # 2 s live hot-shipper (zero restart)
bun tools/grind.ts report|server|client [--diff]           # 6-cell perf matrix ledger & runner
bun tools/pack-patcher.ts                                  # Build standalone ark-patcher Win64 release zip (0 game files)
bun client/crates/asa-client-prof/prove-renderer.ts --capture-d3d12 --rt-readback # Capture live UE5 DXIL shaders & pass RTs
```

### Binary & Contract Queries (`target/release/asatool.exe`, target = `server` | `client`)

```bash
asatool lint cvar [client] [--json]                        # Static UE5 CVar contract gate
asatool lint stream [--json]                               # 100% pakchunk99 block closure gate
asatool verify <target>                                    # Verify all asa-abi prologue/patch specs offline
asatool find|fn|crash|calls|callers|cvar|utoc|class|field|ufunc <target> <pat>
```
