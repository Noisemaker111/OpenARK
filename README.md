# OpenARK

One small Win32 app (`OpenARK.exe`, `432×312` px) covering **ARK: Survival Ascended (ASA, UE `5.8.3`)** and **ARK: Survival Evolved (ASE, UE `4.5`)** with:

- **Vanilla-grade visuals first, then `200+ FPS` (`<= 5.0 ms` GPU, `<= 3.7 GiB` VRAM on RTX 3070 1080p):** Custom 6-pass Rust Vulkan 3D renderer with unmodified native Slate HUD, menus, and mods composited on top (`DirectBackbufferBeforeSlate`). Current active focus is matching vanilla ARK visuals 1:1 (current GPU time is already good enough for now — further FPS optimization waits until visuals look right). Any path executing UE5's 250–400 RDG passes has a 16–20 ms GPU floor and cannot reach `200+ FPS`.
- **Optional `<0.65 GiB` Tiny Streaming** in a separate install folder (never modifies Steam installs; cleanly reversible).
- **Low-RAM bare-metal dedicated servers** (`147.135.6.166`, 6 ASE maps + ASA server).

## Architecture

| Path | Responsibility |
|---|---|
| `asa-render/crates/ark-vk-renderer` | Custom 6-pass Rust Vulkan 3D renderer (`live.wgsl`, `volumetric_clouds.wgsl`, Early-Z `Pass 2A` + `Pass 2B`, half-res clouds, `FarShadowCache`, `DrawStateCache`, `ark_vk_replay` `~2 s` offline snapshot loop) |
| `asa-render/crates/ark-renderer-host` | Live scene sync, Nanite VRAM/LOD budgets, `cache_tex/` PBR material & VT cache, beach clutter, C-ABI host DLL (`ark_renderer_host.dll`) |
| `asa-render/crates/ark-ue-bridge` | Read-only UE `5.8.3` memory extraction (`nanite/`, `landscape/`, `iostore_bulk`, `material_vt`, `live_scene`) |
| `asa-render/crates/ark-material-bridge` | Universal PBR material descriptor & WGSL surface assembly (`universal_pbr.wgsl`) |
| `asa-render/crates/ark-swapchain-interop` | Zero-copy D3D12 <-> Vulkan shared swapchain & `DedicatedRgba8Redirect` Slate HUD bridge |
| `asa-render/client/crates/asa-client-prof` | Live `VERSION.dll` client hooks (`cutover.rs`, `renderer.rs`), `prove-renderer.ts` live proof, `render-dev.ts` `~2 s` offline shader loop |
| `asa-render/crates/ark-render-lint` | Strict 8-pillar + 8×8 worst-tile pixel parity gate (`E001–E010`) |
| `asa-render/crates/ark-patcher` | Standalone Win32 companion app (`OpenARK.exe`, `432×312` px, reversible patcher + Tiny Streaming) |
| `asa-render/client-stream` | `<0.65 GiB` separate-folder HTTP range streaming daemon (`asa-client-stream.exe`) |
| `asa-render/crates/ark-vk-pipeline`, `ark-dxil-vk` | Offline research/reference only (never on the live `200+ FPS` path) |
| `ark-render/` | ASE (UE `4.5`) thin adapter, `ark_payload.dll` server/client optimizations, and streaming origin |
| `tools/` | Shared root CLI (`openark.ts`, `openark-ops.ts`, `openark-hygiene.ts`, `check.ts`) |

## Commands

```sh
bun tools/openark.ts commands               # List all CLI commands
bun tools/openark.ts north-star-check       # Verify 200+ FPS (<= 5.0 ms) renderer contract
bun tools/openark.ts hygiene-check          # Verify 3-file root docs & clean module structure
bun tools/openark.ts build-live-dlls --cutover
bun tools/check.ts                          # Fast offline CLI + hygiene + repo-check gate
bun asa-render/client/crates/asa-client-prof/render-dev.ts once   # ~2 s offline shader replay
```

See [STATE.md](STATE.md) for current roadmap progress and [AGENTS.md](AGENTS.md) for contributor/agent rules.
