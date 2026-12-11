# OpenARK Architecture — one-page monorepo map

One Win32 app (`OpenARK.exe`, `432×312` px) for ASA + ASE. The contract is [NORTH_STAR.md](../NORTH_STAR.md): `200+ FPS` (`<= 5.0 ms` GPU, `<= 3.7 GiB` VRAM), unmodified native Slate on top, optional `<0.65 GiB` separate-folder streaming, low-RAM bare-metal servers. Any path replaying UE5's 250–400 RDG passes (16–20 ms floor) is disqualified.

**Module standard:** keep source modules clean, cohesive, and `<= 1,000` lines per file (split by responsibility into domain subfolders). Enforced fail-closed by `bun tools/openark.ts hygiene-check` (doc-drift + line-limit), wired into `tools/check.ts`.

## Root

| Path | Role |
| --- | --- |
| `tools/openark.ts` (+ `openark-ops.ts`, `openark-shared.ts`, `openark-hygiene.ts`, `openark-handoff.ts`) | Root CLI: engine selection (`--engine=asa|ase`), registry/delegation, `north-star-check`, `hygiene-check`, worktree pruning, fast-check, build-live-dlls, release |
| `tools/check.ts` | Shared offline gate: hygiene-check + CLI/bun tests + repo-check |
| `STATE.md` / `NORTH_STAR.md` / `AGENTS.md` | Roadmap · immutable 200+ FPS contract · shared agent policies |
| `docs/CLI.md` / `docs/RELEASES.md` | Command guide · how releases are cut |

## `asa-render/` — ASA (UE 5.8.3) active renderer + server + streamer

| Area | Crates & paths | Role |
| --- | --- | --- |
| **Live 200+ FPS renderer** | `crates/ark-vk-renderer`, `crates/ark-renderer-host`, `crates/ark-ue-bridge`, `crates/ark-material-bridge`, `crates/ark-swapchain-interop`, `client/crates/asa-client-prof` (`cutover.rs`, `renderer.rs`) | Custom 6-pass Rust Vulkan 3D renderer (measured `3.20 ms`); verified by `ark-render-lint` `E001`–`E010` + `render-dev.ts` regional parity |
| Offline research/reference only | `crates/ark-vk-pipeline`, `crates/ark-dxil-vk` | DXIL translation / reference material — never the live path |
| Server / loader / ABI | `crates/{asa-loader,asa-payload,asa-abi}`, `gcp-node/asa-server.ts` | ASA dedicated server, verified ABI specs, hot-swappable payload |
| Streaming / patcher / SDK / tools | `client-stream/`, `client/crates/asa-iostore`, `crates/ark-patcher`, `crates/{ark-sdk-gen,asa-sdk,asa-client-sdk,asatool}`, `tools/` | `<0.65 GiB` separate-folder streaming, standalone patcher, generated SDKs, grind/manifest tooling |
| Living docs | `docs/{PRODUCTS,RENDERER_AGENT_PLAYBOOK,ARK_PATCHER,SERVER_HOSTING,GRIND_WORKFLOW,HISTORY,FRIEND_INSTALL,ASA_SUB1GB_STREAMING,STRICT_PIXEL_GATE,RENDER_PARITY_LINTER,HACK_AUDIT_SOL}.md` | Current docs only; historical phase/wave snapshots live in `asa-render/docs/archive/` |

Enforced line-limit dirs (skip-if-absent until landed): `ark-ue-bridge/src/live_mesh/{nanite,landscape}`, `ark-renderer-host/src/live/cache_tex`.

## `ark-render/` — ASE (UE 4.5-era) thin adapter

| Area | Crates & paths | Role |
| --- | --- | --- |
| Loader / payload / renderer adapter | `crates/{ark-loader,ark-render,dxbc,vkrhi}` | Signed `d3d11.dll` loader + hot-swappable payload; DXBC→SPIR-V with handoff before unmodified native Slate |
| Streaming / server / panel | `crates/{ark-stream,ark-texwire,arkfix,livemods,panel,arkpdb,ark-server-abi,ark-contracts}` | Separate-folder streaming, Linux server perf/mods, cluster panel, PDB scanner (`pdbscan`) |

ASE shares renderer contracts, streaming, patcher, and the `E001`–`E010` pixel gate canonically from `asa-render/` — adapters stay thin; shared code is never copied.
