# asa-render

Full-replacement custom Rust Vulkan renderer, sub-1 GiB live thin-client streaming, and sub-1 GB dedicated server for **ARK: Survival Ascended** (aligned with sibling **ARK: Survival Evolved** repo `../ark-render`). Nothing from the game (exes, DLLs, `.pak`/`.ucas`/`.utoc`, saves, dumps) is ever committed here.

## Direction & Non-Negotiable Rules

1. **Full Custom Rust Vulkan Renderer (Both ASA & ASE):** We are replacing the game's renderer with our own Vulkan renderer (`ark_renderer_host.dll`), not settling for UE5 tweak workarounds. To scale cleanly across every biome, DLC, and Workshop mod without hacks, the renderer executes the engine's **real compiled shader bytecode** (`DXIL -> SPIR-V` via `ark-dxil-vk` for ASA; `DXBC -> SPIR-V` via `../ark-render/crates/dxbc` for ASE) with real GPU buffers, mipmapped textures, and samplers, rendering 3D directly into the backbuffer before unmodified native UE5/UE4 Slate draws HUD/hotbar/icons/menus (`DirectBackbufferBeforeSlate`).
2. **1:1 Visuals First — Zero Premature FPS Claims:** Performance and VRAM gains only count once visuals match native UE5/UE4 1:1 with zero missing features or fallback look. Every cutover pass is gated by `ark-render-lint check --strict` (`E001`–`E010`, including missing-evidence checks and same-frame pixel / 8×8 worst-tile differentials against native output).
3. **Zero Hacks or Biome Heuristics:** Never guess shaders from texture names or hardcode Island-only procedural terrain/water/clouds/clutter (`docs/HACK_AUDIT_SOL.md`).
4. **Tiny T7-Style Companion App (`crates/ark-patcher`):** One compact native Win32 app (`432×312` px, `~0.5 MB`, covers both ASA & ASE) with two independent buttons:
   - **Performance & Bug Fixes:** Reversible patch on the user's existing Steam install.
   - **Tiny Install (Streaming):** Fresh install into a **separate** `<Game> (Stream)` directory (`~0.64 GiB` ASA / `~0.37–0.54 GiB` ASE via `StreamBootstrap`) — never mutates, shrinks, or deletes files in an existing Steam install.

## 4 Independent Products (`docs/PRODUCTS.md`)

| Product | Key Crates & Tools | Status |
| --- | --- | --- |
| **1. Full Custom Vulkan Renderer & Client Perf** | `ark-dxil-vk` (in flight), `crates/ark-vk-renderer`, `crates/ark-renderer-host`, `crates/ark-swapchain-interop`, `crates/ark-render-lint`, `client/crates/{asa-client-loader,asa-client-prof}` | Track 25 native 3D-before-Slate merged; pivoting shader & verification core to real DXIL->SPIR-V execution + strict `E009`/`E010` pixel gate (`docs/HACK_AUDIT_SOL.md`). |
| **2. Thin-Client Live Streaming** | `client-stream/`, `client/crates/asa-iostore`, `client-seed/on-demand-cdn.ts`, `crates/ark-patcher` | Multi-container virtual `.ucas`/`.pak` (`212.5 -> 0.64 GiB`), `$0` SteamPipe CDN, separate-dir `StreamBootstrap` hydrator & `ark-patcher` Win32 app verified. |
| **3. Dedicated Server** | `crates/{asa-loader,asa-payload,asa-abi}`, `gcp-node/asa-server.ts` | Wave 11 default-on: **`0.91–0.99 GiB` Private RAM**, **`1.35%` idle CPU**, **`10.7 s` warm boot**, **`14 ms` `SaveWorld`**, **`15,258` wild dinos**, live on bare-metal `147.135.6.166:7877`. |
| **4. Shared Platform, SDK & Dev Tooling** | `crates/ark-sdk-gen`, `crates/asa-sdk`, `crates/asa-client-sdk`, `crates/asatool`, `tools/` | Typed UE 5.8.3 server + client SDKs (`12,345` / `11,743` classes), `<1 s` binary/contract tooling, `manifest -> lint -> ship -> grind`. |

## Quick Commands

```bash
bun tools/check.ts                         # Full offline gate (~8 s): Rust tests, asatool verify/lint, bun tests, tsc, repo-check
bun tools/manifest.ts                      # Refresh .asaindex, validate SDK dumps, lint CVars & stream closure
cargo run --release -p ark-sdk-gen         # Regenerate typed UE 5.8.3 Rust SDKs (<0.4 s)
bun tools/pack-patcher.ts                  # Package standalone ark-patcher Win64 release zip (0 game files)
bun tools/ship.ts [--client] [--server]    # 2 s live hot-shipper
```

See [AGENTS.md](AGENTS.md), [STATE.md](STATE.md), [docs/PRODUCTS.md](docs/PRODUCTS.md), [docs/HACK_AUDIT_SOL.md](docs/HACK_AUDIT_SOL.md), and [docs/EXACT_PARITY_ARCHITECTURE.md](docs/EXACT_PARITY_ARCHITECTURE.md).
