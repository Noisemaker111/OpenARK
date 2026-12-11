# asa-render

ARK: Survival Ascended (UE `5.8.3`) workspace and shared Vulkan 1.3 renderer core, pixel gate, and companion app (`crates/ark-patcher`) inside [OpenARK](../README.md).

Roadmap, shared policies, and the unified CLI live at the repository root: [OpenARK roadmap](../STATE.md), [shared instructions](../AGENTS.md), and [CLI guide](../docs/CLI.md). Agents working in this workspace should also read [AGENTS.md](AGENTS.md).

## Workspace Layout

| Area | Crates & Paths | Role & Source Docs |
| --- | --- | --- |
| **Real-Shader Vulkan Core & ASA Client** | `crates/ark-dxil-vk`, `crates/ark-vk-pipeline`, `crates/ark-swapchain-interop`, `crates/ark-render-lint`, `client/crates/{asa-client-loader,asa-client-prof}` | ASA `DXIL -> SPIR-V` translator, shared Vulkan 1.3 pass runner (`'ARKV'`), zero-copy GPU import + `DirectBackbufferBeforeSlate`, `VERSION.dll` client loader/hooks, and strict `E001`–`E010` pixel gate ([docs/EXACT_PARITY_ARCHITECTURE.md](docs/EXACT_PARITY_ARCHITECTURE.md), [docs/HACK_AUDIT_SOL.md](docs/HACK_AUDIT_SOL.md)). Legacy `crates/ark-renderer-host` and `crates/ark-vk-renderer` are frozen for deletion (`Phase 2 · Track 5`). |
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
bun tools/pack-patcher.ts --build-payloads # Build self-contained OpenARK.exe + empty-folder E2E proof (0 game files)
bun tools/ship.ts [--client] [--server]    # Live hot-shipper
```

## References

- [OpenARK roadmap](../STATE.md) · [CLI guide](../docs/CLI.md) · [AGENTS.md](AGENTS.md)
- [docs/PRODUCTS.md](docs/PRODUCTS.md) · [docs/ARK_PATCHER.md](docs/ARK_PATCHER.md) · [docs/HACK_AUDIT_SOL.md](docs/HACK_AUDIT_SOL.md) · [docs/SERVER_HOSTING.md](docs/SERVER_HOSTING.md) · [docs/GRIND_WORKFLOW.md](docs/GRIND_WORKFLOW.md) · [docs/HISTORY.md](docs/HISTORY.md)
