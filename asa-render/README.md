# asa-render

ARK: Survival Ascended (UE `5.8.3`) workspace and home of the `200+ FPS` custom 6-pass Rust Vulkan renderer, pixel gate, and companion app (`crates/ark-patcher`) inside [OpenARK](../README.md). The contract is the [North Star](../NORTH_STAR.md): `200+ FPS` (`<= 5.0 ms` GPU) with unmodified native Slate on top — see the [architecture map](../docs/ARCHITECTURE.md).

Roadmap, shared policies, and the unified CLI live at the repository root: [OpenARK roadmap](../STATE.md), [shared instructions](../AGENTS.md), and [CLI guide](../docs/CLI.md). Agents working in this workspace should also read [AGENTS.md](AGENTS.md).

## Workspace Layout

| Area | Crates & Paths | Role & Source Docs |
| --- | --- | --- |
| **200+ FPS Custom 6-Pass Vulkan Renderer & ASA Client** | `crates/ark-vk-renderer`, `crates/ark-renderer-host`, `crates/ark-ue-bridge`, `crates/ark-material-bridge`, `crates/ark-swapchain-interop`, `crates/ark-render-lint`, `client/crates/{asa-client-loader,asa-client-prof}` | Clean-sheet 6-pass Rust Vulkan 3D renderer (`<= 5.0 ms` GPU target, measured `3.20 ms`) with unmodified native Slate HUD on top via `cutover.rs` + `renderer.rs`, zero-copy GPU import, `VERSION.dll` client loader/hooks, and strict `E001`–`E010` pixel gate ([renderer playbook](docs/RENDERER_AGENT_PLAYBOOK.md), [hack audit](docs/HACK_AUDIT_SOL.md)). `crates/ark-vk-pipeline` / `crates/ark-dxil-vk` are offline research/reference only. |
| **Separate-Folder Streaming** | `client-stream/`, `client/crates/asa-iostore`, `client-seed/on-demand-cdn.ts` | On-demand IoStore/CAS streaming for separate-folder `<Game> (Stream)` installs ([docs/PRODUCTS.md](docs/PRODUCTS.md)). |
| **Dedicated Server** | `crates/{asa-loader,asa-payload,asa-abi}`, `gcp-node/asa-server.ts` | ASA dedicated server loader, verified ABI specs, hot-swappable payload, and deployment tooling ([docs/SERVER_HOSTING.md](docs/SERVER_HOSTING.md)). |
| **Shared Platform, SDK & Companion App** | `crates/ark-patcher`, `crates/{ark-sdk-gen,asa-sdk,asa-client-sdk,asatool}`, `crates/{ark-hotreload,ark-modsync}`, `tools/` | ASA + ASE Win32 companion patcher ([docs/ARK_PATCHER.md](docs/ARK_PATCHER.md)), generated UE `5.8.3` Rust SDKs, offline binary/CVar/stream verification, standalone hot-reload/modsync, and grind tooling ([docs/GRIND_WORKFLOW.md](docs/GRIND_WORKFLOW.md)). |

## Commands

From the OpenARK root, use the shared CLI (`--engine=asa`; see [CLI guide](../docs/CLI.md)):

```bash
bun tools/openark.ts --help
bun tools/openark.ts check --engine=asa
```

Direct ASA owner runbooks (run from `asa-render/`):

```bash
bun tools/check.ts                         # Offline gate: Rust tests, asatool verify/lint, bun tests, tsc, repo-check
bun tools/manifest.ts                      # Refresh .asaindex, validate SDK dumps, lint CVars & stream closure
cargo run --release -p ark-sdk-gen         # Regenerate typed UE 5.8.3 Rust SDKs
bun tools/pack-patcher.ts                  # Package standalone ark-patcher Win64 release zip (0 game files)
bun tools/ship.ts [--client] [--server]    # Live hot-shipper
```

## References

- [OpenARK roadmap](../STATE.md) · [CLI guide](../docs/CLI.md) · [AGENTS.md](AGENTS.md)
- [docs/PRODUCTS.md](docs/PRODUCTS.md) · [docs/ARK_PATCHER.md](docs/ARK_PATCHER.md) · [docs/HACK_AUDIT_SOL.md](docs/HACK_AUDIT_SOL.md) · [docs/SERVER_HOSTING.md](docs/SERVER_HOSTING.md) · [docs/GRIND_WORKFLOW.md](docs/GRIND_WORKFLOW.md) · [docs/HISTORY.md](docs/HISTORY.md)
