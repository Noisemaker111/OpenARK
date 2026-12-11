# OpenARK Roadmap (200+ FPS Custom Rust Vulkan 3D Renderer)

Updated: 2026-12-11
Immutable Goal & Physics Floor: **[NORTH_STAR.md](NORTH_STAR.md)** (`200+ FPS`, `<= 5.0 ms` GPU, `<= 3.7 GiB` VRAM, 1:1 visuals + unmodified native Slate UI on top).
Archived history: [ASA](asa-render/docs/HISTORY.md) and [ASE](ark-render/docs/HISTORY.md).

## Stage-Based Master Board (`Stage N.1 / N.2 / N.3`)

### Already Shipped & Proven on `main`
- [x] **Core Infrastructure & Companion App:** `OpenARK.exe` (`ark-patcher`, `432×312` px, `575 KB`), `<0.65 GiB` separate-dir Tiny Streaming (`28/28` real-PE64 Steam E2E), `.github/workflows/release.yml` (`10/10` rehearsed -> `v0.1.0`), `147.135.6.166` rollout verifier (`ready_for_go=true`, `0` blockers), `ark-render-lint` `E001–E010`, `ark-simd` AVX2, `ark-swapchain-interop` zero-copy shared swapchain + `DirectBackbufferBeforeSlate`, `263/263` ASA Bun tests + `17/17` ASE checks, and ASE native `ark_payload.dll` (`2.16×` CPU FPS on 3,000-piece base).

### Stage 1 · Restore `3.20 ms` Custom Rust Vulkan 3D Renderer & Lock North Star (`In Progress`)
- [ ] **Agent 1.1 (`Ember` · `worktree`):** Restore `ark-vk-renderer` (`live.wgsl`, `volumetric_clouds.wgsl`, `ark_vk_replay`, `parity.rs`), `ark-renderer-host`, `asa-client-prof/{cutover.rs,renderer.rs,host_abi.rs}`, `render-dev.ts` (`84 ms` hot-reload loop), and `prove-renderer.ts --cutover` from `3e59e51` (preserving all new `OpenARK.exe`, `release.yml`, `crash_guard.rs`, `visibility.rs`, and fast Cargo wins).
- [x] **Agent 1.2 (`Neon` · `main`):** Lock immutable `NORTH_STAR.md` (`200+ FPS` / `<= 5.0 ms` GPU physics floor + mandatory `84 ms` regional parity & `5.0 ms` GPU lints) and update `STATE.md` + `AGENTS.md`.

### Stage 2 · First Live RTX 3070 Proof of the Untested Track 9 Fixes (`Waits for 1.1`)
- [ ] **Agent 2.1 (`Ember` · `RTX 3070`):** Build `ark_renderer_host.dll` + `asa_client_prof.dll` and run the **untested Track 9 post-fix live RTX 3070 cutover proof** (Nanite CPU retention `RETAIN_MESH_CPU`, Slate `R8G8B8A8` `blend_mode=3`, clutter cap `24.7M -> 100K`, PBR triplanar/foliage/mist fixes); capture real before/after PNGs, regional parity scores, live FPS, GPU ms, and VRAM!

### Stage 3 · Regional Visual Parity Lift (`84 ms` Loop) & `129 -> 200+ FPS` (`<= 5.0 ms` GPU) (`Waits for 2.1`)
- [ ] **Agent 3.1 (`Neon` diagnoses + `Ember` executes · `worktree + 84 ms replay`):** Fix top geometry/terrain/Nanite/shadow regional parity gaps from Stage 2.1's contact sheet.
- [ ] **Agent 3.2 (`Neon` diagnoses + `Ember` executes · `worktree + 84 ms replay`):** Fix top water/foliage/lighting/Slate regional parity gaps from Stage 2.1's contact sheet.
- [ ] **Agent 3.3 (`Neon` diagnoses + `Ember` executes · `worktree + RTX 3070`):** Drive live RTX 3070 frame time below `<= 5.0 ms` (`200+ FPS`, `<= 3.7 GiB` VRAM, `0` hitches) with paired ABBA proof + `OpenARK.exe` bundling `ark_renderer_host.dll` cleanly!

### Stage 4 · Live Server Rollout & Public Release (`Needs Jon's Go`)
- [ ] **Agent 4.1 (`Ember` · `147.135.6.166`):** Promote ASE Wave 10 + ASA Wave 11 live servers and open `:8792` (`ready_for_go=true`, `0` blockers).
- [ ] **Agent 4.2 (`Ember` · `GitHub`):** Push `main` (fast CI green) and run `openark release --bump minor` -> publish `OpenARK.exe` + `OpenARK.exe.sha256`.

## Live Infrastructure & Waiting on Jon's Go
- **Live Bare-Metal Host (`147.135.6.166`, Xeon E3-1270 v6, `62 GiB` RAM, `$30/mo`):** 6 ASE maps + ASA server active (`ready_for_go=true`).
- **Waiting on Jon's Go:** Live server promotions on `147.135.6.166`, public stream port `:8792`, pushing public `main` / cutting GitHub Release, touching Jon's playable Steam ASE `d3d11.dll`.
