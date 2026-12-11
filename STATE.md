# OpenARK roadmap

Updated: 2026-12-10
Archived work: [ASA](asa-render/docs/HISTORY.md) and [ASE](ark-render/docs/HISTORY.md).

## Goal (One Product, One Source of Truth)

One small Win32 app (`crates/ark-patcher`, `432×312` px) covering **both ASA and ASE**:
1. **Custom Rust Vulkan 1.3 Renderer:** Runs each game's real compiled shaders (`DXIL -> SPIR-V` for ASA, `DXBC -> SPIR-V` for ASE) on real GPU resources, keeps unmodified native Slate UI/menus/hotbar/mods on top, matches visuals **1:1 first**, then optimizes speed, VRAM, and shader stutter without visual loss.
2. **Separate-Dir Tiny Streaming (`<0.65 GiB`):** Fresh install in its own `<Game> (Stream)` folder — never shrinks, mutates, or deletes an existing Steam install.
3. **Cheap Bare-Metal Dedicated Servers:** Live on `147.135.6.166` (6 ASE maps in `1.39 GiB` total RSS; ASA Wave 11 at `0.91–0.99 GiB` RAM, `15.2k` wild dinos, `14 ms` saves).
4. **Shared Platform & Verification:** Typed SDKs (`ark-sdk-gen`, `pdbscan`), strict pixel-diff gate (`ark-render-lint` `E010`), and offline/GPU grind checks.

## Master Phase & Track Board

Every task must map to an exact `Phase X · Track Y` below. Zero work on frozen legacy code (`ark-renderer-host` / `ark-vk-renderer` / `live.wgsl`).

### Phase 1 · Real-Shader Vulkan Core (`5 / 5` Done — Complete!)
- [x] **Phase 1 · Track 1 — Shader Translators:** ASA `crates/ark-dxil-vk` (`dxil-spirv 2.80.0`, `7/7` GPU `difftest` / `1,555` checks, `3.8 MB` Windows exe) + ASE `../ark-render/crates/dxbc` (`271,200` shaders, `82.2M` identical GPU values).
- [x] **Phase 1 · Track 2 — Vulkan 1.3 Pass Runner & Zero-Copy Import:** `crates/ark-vk-pipeline` (`PassCutoverRouter`, `'ARKV'` C-ABI, `8/8` Lavapipe selftest, `E010` `ΔE=0.0000` / `SSIM=1.000000`) + `crates/ark-swapchain-interop` generic HDR/BC/depth texture & GPU buffer importer (`15/15` tests).
- [x] **Phase 1 · Track 3 — Unmodified Native UI on Top:** `DirectBackbufferBeforeSlate` (ASA `653ce9c`) + synchronized `DirectD3d11BeforeSlate` handoff (ASE `ab53b72`).
- [x] **Phase 1 · Track 4 — Strict Pixel-Diff Regression Gate:** `crates/ark-render-lint` (`E001`–`E010` 8×8 worst-tile `ΔE`/SSIM/JSD/HF gate) + same-camera settlement in `prove-renderer.ts`.
- [x] **Phase 1 · Track 5 — Live ASA Shader Capture (`f581b00`, `island-M29Qkq`):** Live RTX 3070 `TheIsland_WP` capture (`exit 0`) captured **`6,766/6,766` (`100%`)** real UE 5.8.3 DXIL shaders (all translated & `spirv-val` valid, `0` errors), **`6,461`** PSOs, **`255`** root sigs, **`5,641`** GPU resources, **`61`** passes, and **`2`** HDR `R11G11B10_FLOAT` pass-boundary RT PNGs via open-CL & dynamic per-vtable hooks.

### Phase 2 · 1:1 Visual Parity — ASA First, Then ASE (`4 / 5` Done)
- [x] **Phase 2 · Track 1 — Live ASA Pass-by-Pass Bridge (`fe6480f`):** Wired `ASA_REAL_SHADER_CUTOVER=1` (`real_shader_cutover.rs`, zero-copy `ImportedResourceTable`, single COM hook table, fail-closed native D3D12 fallback, `116/116` Wine MSVC tests).
- [x] **Phase 2 · Track 2 — Build & First Live ASA Vulkan Passes (`dc74527`, `island-f0FwAe`):** Live RTX 3070 `ArkAscended.exe` (`TheIsland_WP`, `1920×1080`, `-FPS=60`) registered **`6,383`** real UE 5.8.3 PSOs, executed real Vulkan shadow passes via imported D3D12 shared-heap NT handles (`0.081 ms` GPU, `exitCode=0`, `0` TDRs), and passed strict **`E010`** (`ΔE mean=0.0014`, `p95=0.00`, `SSIM=0.9999`, `0/64` failed tiles; `185/185` client Rust + `35/35` Lavapipe + `27/27` Bun).
- [ ] **Phase 2 · Track 3 — Full ASA 1:1 Parity:** Cut over remaining passes (water, shadows, terrain, Nanite, dinos, mods) pass-by-pass until `E010` holds across all biomes.
- [x] **Phase 2 · Track 4 — Plug ASE into Shared Vulkan Pass Runner (`b5d888a`, passthrough live `1d43e6c`):** Connected ASE's D3D11/DXBC real-shader path to shared `'ARKV'` ABI v2 (`host_bridge/real_shader.rs`, Zero-TDR fail-closed gate, `DirectD3d11BeforeSlate`, `ARK_VK_PSO_FLAG_SPIRV_PASSTHROUGH` live with `ΔE=0.0 / SSIM=1.0`, `269/269` Wine DLL tests + `17/17` checks).
- [x] **Phase 2 · Track 5 — Delete Legacy Renderer (`98a7177`):** Deleted frozen `ark-renderer-host`, `ark-vk-renderer` (`live.wgsl`, `wgpu`), legacy `cutover.rs`/`renderer.rs`, and `render-dev.ts` (**−50,181 lines**); one clean real-shader Vulkan 1.3 renderer remains.

### Phase 3 · Speed, VRAM & Stutter Optimization (Locked Behind 1:1 Parity)
- [x] **Phase 3 · Track 1 — Zero-Stutter Pipeline Cache & Async Compute (`1d43e6c`):** Added persistent warm `VkPipelineCache` (`100%` disk hit / `0` cold compiles on restart), dedicated async compute queue + `vkQueueSubmit2` timeline-semaphore handoff (`async_compute.rs`), and `ARK_VK_PSO_FLAG_SPIRV_PASSTHROUGH` unlocking live ASE `DXBC -> SPIR-V` execution (`25/25` Lavapipe tests incl. `ΔE=0.0 / SSIM=1.0` passthrough E010, `12/12` ASE `real_shader`, Windows MSVC release clean).
- [x] **Phase 3 · Track 2 — Unified `[!CanSee] -> Zero Work` (`0b33117`):** Added deterministic `GpuPassVisCuller` in `visibility.rs` + opt-in `ASA_REAL_SHADER_VIS_CULL=1` in `real_shader_cutover.rs` (culls zero-count draws/dispatches, proven `VisMask::NONE` off-frustum passes & duplicate noop compute; Slate/sky/post/water/Lumen/Nanite fail closed to `Keep`; `150/150` `asa-client-prof` tests, `0` warnings).
- [x] **Phase 3 · Track 3 — Hot Shader SPIR-V Optimization (`e0f4630`):** Added fail-closed `spirv-opt` (`--scalar-block-layout` + pure-Rust fallback + mandatory `spirv-val`) in `ark-dxil-vk/src/spirv_opt.rs`; `7/7` optimized Lavapipe `difftest` value-exact (`1,555` checks, `11/11` tests, `xwin` clean) and `250/250` real UE 5.8.3 shaders **−8.7%** smaller with `0` validation failures.
- [ ] **Phase 3 · Track 4 — Paired RTX 3070 Speed & VRAM Proof:** Before/after FPS, 1% low, VRAM, RAM, and hitches with `E010` green.

### Phase 4 · Unified App & Live Rollout (Servers & Streaming Ready)
- [x] **Phase 4 · Track 1 — Unified `ark-patcher` Packaging (`3aa4b46`):** Bundled `ark_vk_pipeline.dll` into ASA + ASE modules (`0.55 MB` release exe, `FORBIDDEN_LEGACY_FILENAMES` blocking `ark_renderer_host.dll`, separate-dir Tiny Install verified untouched, `26/26` Rust + `5/5` Bun + `14/14` isolated-Steam E2E green).
- [x] **Phase 4 · Track 2 — Clean Separate-Dir Steam E2E (`5b7ca98`):** Proven install/dry-launch/selective-remove on both ASA and ASE with **100% real compiled PE64 binaries** (`ark-patcher.exe`, `VERSION.dll`, `asa_client_prof.dll`, `ark_vk_pipeline.dll`, `asa-client-stream.exe`, ASE `d3d11.dll` + Ed25519-signed `ark_payload.dll`; `28/28` E2E checks + `12/12` Bun tests + `tsc` clean, zero synthetic fallback, original Steam trees & `localconfig.vdf` byte-identical).
- [ ] **Phase 4 · Track 3 — Live Server & Origin Rollout (Needs Jon's Go):** Promote ASE Wave 10 + ASA Wave 11 to `147.135.6.166` and open `:8792`.
- [ ] **Phase 4 · Track 4 — Push & Release (Needs Jon's Go):** Push branches and cut final release.

## Live Infrastructure & Key Paths

- **Live Bare-Metal Host (`147.135.6.166`, Xeon E3-1270 v6, `62 GiB` RAM, `22–23 ms` Detroit RTT, `$0.00/mo` GCP):**
  - ASA server (`:7877`, RCON `:27120`, modsync `:8790`, `/srv/asa`): `11.57 s` boot, `15.1k` wild dinos, `1.48 GB` RSS (`0.91–0.99 GiB` Wave 11 built & proven locally), `2.1%` CPU, `3 ms` hot-reload.
  - [ASE cluster status](ark-render/STATE.md).
- **Local Paths:** ASA server `C:\Users\Jk101\asa-server\server`; slim ASA client `C:\Program Files (x86)\Steam\steamapps\common\ARK Survival Ascended` (`25.59 GiB`, `$0` SteamPipe CDN).
- **Waiting on Jon's Go:** Live server promotions on `147.135.6.166`, public stream port `:8792`, pushing local ASE `rust-renderer` commits, touching Jon's playable Steam ASE `d3d11.dll`.
