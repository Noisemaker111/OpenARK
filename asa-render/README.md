# asa-render

Full-replacement custom Rust Vulkan 1.3 renderer, `<0.65 GiB` separate-folder live streaming, and sub-1 GB dedicated server for **ARK: Survival Ascended** — sharing one core and one companion app (`crates/ark-patcher`) with sibling **ARK: Survival Evolved** (`../ark-render`). Nothing from the game (exes, DLLs, `.pak`/`.ucas`/`.utoc`, saves, dumps) is ever committed here.

## Direction & Non-Negotiable Rules

1. **One Custom Rust Vulkan 1.3 Renderer (ASA + ASE):** Executes each game's **real compiled shaders** (`DXIL -> SPIR-V` via `crates/ark-dxil-vk` for ASA; `DXBC -> SPIR-V` via `../ark-render/crates/dxbc` for ASE) through our shared Vulkan 1.3 pass runner (`crates/ark-vk-pipeline`) and zero-copy GPU importer (`crates/ark-swapchain-interop`), with unmodified native Slate drawn on top (`DirectBackbufferBeforeSlate`).
2. **1:1 Visuals First, Then Real Speed:** Every cutover pass is gated by `ark-render-lint check --strict` (`E001`–`E010` pixel / 8×8 worst-tile diff). Zero premature FPS/VRAM claims until visuals match native 1:1. Once visuals match, speed and VRAM gains come from skipping unseen work (`[!CanSee] -> Zero Work`), persistent pipeline caching, async compute, and SPIR-V shader optimization verified pixel-exact by `E010`.
3. **Zero Hacks & Frozen Legacy:** Never guess shaders from texture names or hardcode Island-only procedural substitutes (`docs/HACK_AUDIT_SOL.md`). The legacy hand-written `live.wgsl` renderer (`ark-renderer-host` / `ark-vk-renderer`) is frozen for deletion in `Phase 2 · Track 5`.
4. **One Companion App (`crates/ark-patcher`):** Compact native Win32 app (`432×312` px, `~0.5 MB`, covers both ASA & ASE) with two independent choices:
   - **Performance & Bug Fixes:** Reversible patch on the user's existing Steam install.
   - **Tiny Install (Streaming):** Fresh install into a **separate** `<Game> (Stream)` folder (`~0.64 GiB` ASA / `~0.37–0.54 GiB` ASE) — never shrinks, mutates, or deletes an existing Steam install.

## 4 Independent Products (`docs/PRODUCTS.md`)

| Product | Active Crates & Tools | Status |
| --- | --- | --- |
| **1. Custom Vulkan 1.3 Renderer** | `ark-dxil-vk`, `ark-vk-pipeline`, `ark-swapchain-interop`, `asa-client-loader`, `asa-client-prof`, `ark-render-lint` | Phase 1 core built (`4/5`), Phase 2 Track 1 live pass-by-pass bridge merged (`fe6480f`); next: live UE5 shader capture & first live Vulkan passes. |
| **2. Thin-Client Live Streaming** | `client-stream/`, `asa-iostore`, `client-seed/on-demand-cdn.ts`, `crates/ark-patcher` | Multi-container virtual `.ucas`/`.pak` (`212.5 -> 0.64 GiB`), `$0` SteamPipe CDN, separate-dir `StreamBootstrap` verified. |
| **3. Dedicated Server** | `crates/{asa-loader,asa-payload,asa-abi}`, `gcp-node/asa-server.ts` | Wave 11 proven (`0.91–0.99 GiB` Private RAM, `1.35%` idle CPU, `10.7 s` warm boot, `14 ms` `SaveWorld`, `15.2k` wild dinos); live on `147.135.6.166:7877`. |
| **4. Shared Platform, SDK & App** | `crates/ark-patcher`, `ark-sdk-gen`, `asa-sdk`, `asa-client-sdk`, `asatool`, `tools/` | Typed UE 5.8.3 server + client SDKs (`12,345` / `11,743` classes), `<1 s` binary/contract tooling, `manifest -> lint -> ship -> grind`. |

## Quick Commands

```bash
bun tools/check.ts                         # Full offline gate (~8 s): Rust tests, asatool verify/lint, bun tests, tsc, repo-check
bun tools/manifest.ts                      # Refresh .asaindex, validate SDK dumps, lint CVars & stream closure
cargo run --release -p ark-sdk-gen         # Regenerate typed UE 5.8.3 Rust SDKs (<0.4 s)
bun tools/pack-patcher.ts                  # Package standalone ark-patcher Win64 release zip (0 game files)
bun tools/ship.ts [--client] [--server]    # 2 s live hot-shipper
```

See [STATE.md](STATE.md) (Master Phase → Track Board), [AGENTS.md](AGENTS.md), [docs/PRODUCTS.md](docs/PRODUCTS.md), [docs/HACK_AUDIT_SOL.md](docs/HACK_AUDIT_SOL.md), and [docs/HISTORY.md](docs/HISTORY.md).
