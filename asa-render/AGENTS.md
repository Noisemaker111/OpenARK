# Working in asa-render

`asa-render/` is the **ARK: Survival Ascended (ASA, UE `5.8.3`)** workspace and home of the shared OpenARK Vulkan 1.3 renderer core, pixel gate, and `ark-patcher` companion app.

Root owns the [OpenARK roadmap](../STATE.md), [shared policies](../AGENTS.md), and [CLI guide](../docs/CLI.md). Read root `STATE.md` and `AGENTS.md` before acting, and run shared commands from the repository root via `bun tools/openark.ts <command> --engine=asa`.

Local references: [products map](docs/PRODUCTS.md), [exact-parity architecture](docs/EXACT_PARITY_ARCHITECTURE.md), [hack audit](docs/HACK_AUDIT_SOL.md), [server hosting](docs/SERVER_HOSTING.md), [grind workflow](docs/GRIND_WORKFLOW.md), and [ASA history](docs/HISTORY.md).

## Engine Architecture & Ownership

- **Active real-shader renderer path:**
  - `crates/ark-dxil-vk` — ASA `DXIL -> SPIR-V` shader translator.
  - `crates/ark-vk-pipeline` — shared Vulkan 1.3 pass runner & fail-closed `PassCutoverRouter` (`'ARKV'` C-ABI).
  - `crates/ark-swapchain-interop` + `DirectBackbufferBeforeSlate` — zero-copy GPU resource import with unmodified native Slate drawn on top.
  - `client/crates/asa-client-prof` — live client hooks (`d3d12_capture` + `real_shader_cutover`).
  - `crates/ark-render-lint` — strict pixel / 8×8 worst-tile differential gate (`E001`–`E010`).
- **Frozen legacy crates (do not invest):** `crates/ark-renderer-host/`, `crates/ark-vk-renderer/`, and `crates/ark-ue-bridge/`'s game-thread `live.wgsl` path are frozen for deletion in `Phase 2 · Track 5`. Do not add features, shader hacks, or audit plumbing to them.
- **Shared core & contracts:** Keep shared renderer, streaming, companion-app (`crates/ark-patcher`), and C-ABI/contract definitions in one place here — never copy-paste structs or hook tables. Colocate cohesive domain code cleanly and never enforce arbitrary line-count caps or churn files to satisfy a line limit.

## Binary, SDK & Engine Truth

- ASA Dedicated Server (`AppID 2430930`, BuildID `27074209`, ARK `98.28`) and Client (`BuildID 26821536`, ARK `98.15`) run **UE `5.8.3`**, **Chaos Physics**, **WorldPartition**, and **SQLite3** `.ark` saves.
- **No PDBs ship.** Query RVAs, xrefs, call graphs, CVars, and crashes in `<50 ms` via `target/release/asatool.exe` (`target/asatool-index/*.asaindex` + `sdk-server.json` / `sdk-client.json`).
- **Zero manual hex offsets:** Use generated `crates/asa-sdk` / `crates/asa-client-sdk` (`cargo run --release -p ark-sdk-gen`).
- Proxy DLL loader hook: **`VERSION.dll`** (all 17 System32 exports preserved so `_nvngx.dll` Tensor DLSS loads cleanly).

## ASA Safety & Operational Guardrails

- **Keep ASA binaries local only (`C:\Users\Jk101\asa-server\`).** Do not put ASA game files on the VPS.
- **Protect Jon's GPU & PC (Zero-TDR Rule):** Route heavy builds/tests off Jon's PC via `compute --cloud`. Never execute a game shader with dummy/zeroed scratch buffers on a hardware GPU (hard fail-closed BEFORE `vkQueueSubmit` unless 100% of bindings are real imported GPU resources; `robustBufferAccess` + `robustImageAccess` required; prove on CPU `Lavapipe` first). Check `compute status --fast` before launching `ArkAscended*.exe`; never run while a game is open, and always clean up `VERSION.dll` and processes on exit.
- **Isolated saves only:** Benchmarks and grinds always use `AltSaveDirectoryName=AsaBench` or `ArkGrind` (`ServerAdminPassword=` LAST in URL).
- **Prove in code first, zero visual downgrades:** Prove logic in offline `cargo test` / `bun test` first, verify live via `grind.ts` / `prove-renderer.ts` (`ark-render-lint check --strict`), and never disable Clouds, Lumen, VSM, or Nanite to fake FPS.

## CLI & Owner Runbooks

Prefer the root CLI (`bun tools/openark.ts <command> --engine=asa`; see [CLI guide](../docs/CLI.md)). Direct ASA owner runbooks (run from `asa-render/`):

```bash
bun tools/check.ts [--allow-running]                       # Offline gate: Rust tests, asatool verify/lint, bun tests, tsc, repo-check
bun tools/manifest.ts                                      # Refresh .asaindex, validate SDK dumps, lint CVar + stream closure
cargo run --release -p ark-sdk-gen [-- --check]            # Regenerate/verify typed crates/asa-sdk
bun tools/ship.ts [--client] [--server] [--dry-run]        # Live hot-shipper (zero restart)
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
