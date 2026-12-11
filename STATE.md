# OpenARK Roadmap (200+ FPS Custom Rust Vulkan 3D Renderer)

Updated: 2026-12-11
Immutable Goal & Physics Floor: **[NORTH_STAR.md](NORTH_STAR.md)** (`200+ FPS`, `<= 5.0 ms` GPU, `<= 3.7 GiB` VRAM, 1:1 visuals + unmodified native Slate UI on top).
Archived history: [ASA](asa-render/docs/HISTORY.md) and [ASE](ark-render/docs/HISTORY.md).

## Stage-Based Master Board (`Stage N.1 / N.2 / N.3`)

### Already Shipped & Proven on `main`
- [x] **Core Infrastructure & Companion App:** `OpenARK.exe` (`ark-patcher`, `432×312` px, `575 KB`), `<0.65 GiB` separate-dir Tiny Streaming (`28/28` real-PE64 Steam E2E), `.github/workflows/release.yml` (`10/10` rehearsed -> `v0.1.0`), `147.135.6.166` rollout verifier (`ready_for_go=true`, `0` blockers), `ark-render-lint` `E001–E010`, `ark-simd` AVX2, `ark-swapchain-interop` zero-copy shared swapchain + `DirectBackbufferBeforeSlate`, `263/263` ASA Bun tests + `17/17` ASE checks, and ASE native `ark_payload.dll` (`2.16×` CPU FPS on 3,000-piece base).

### Stage 1 · Restore `3.20 ms` Custom Rust Vulkan 3D Renderer & Lock North Star (`4 / 4` Done — Complete!)
- [x] **Agent 1.1 (`Ember` · `worktree`, `6ea0a05`):** Restored `ark-vk-renderer` (`35/35`), `ark-renderer-host` (`50/50`), `asa-client-prof` (`185/185` Windows), `render-dev.ts` (`84 ms` loop), and `prove-renderer.ts --cutover` (`42/42` Bun, `tsc` exit 0) from `3e59e51` (`north-star-check` GREEN).
- [x] **Agent 1.2 (`Neon` · `main`, `8779cf5` / `46c7620`):** Locked immutable `NORTH_STAR.md` (`200+ FPS` / `<= 5.0 ms` GPU floor), `docs/PLAN_200FPS.md`, and `Stage N.x` plan notation.
- [x] **Agent 1.3 (`Ember` · `worktree`, `85d9fdf`):** Re-wired `ark_renderer_host.dll` into `OpenARK.exe` (`ark-patcher` + `pack-patcher.ts`, reversible refcounted uninstall, `25/25` Rust + `5/5` Bun + isolated-Steam E2E PASS).
- [x] **Agent 1.4 (`Ember` · `worktree`, `8eddb26`):** Added `openark north-star-check` + `openark build-live-dlls --cutover` (`46/46` `openark` tests + `72/72` `bun run check`).

### Stage 2 · First Live RTX 3070 Proof of the Untested Track 9 Fixes (`1 / 2` Done — `2.1` Running!)
- [ ] **Agent 2.1 (`Ember` · `RTX 3070`):** Build `ark_renderer_host.dll` + `asa_client_prof.dll` and run the **untested Track 9 post-fix live RTX 3070 cutover proof** (Nanite CPU retention `RETAIN_MESH_CPU`, Slate `R8G8B8A8` `blend_mode=3`, clutter cap `24.7M -> 100K`, PBR triplanar/foliage/mist fixes); capture real before/after PNGs, regional parity scores, live FPS, GPU ms, and VRAM!
- [x] **Agent 2.2 (`Ember` · `worktree`, `18577a5`):** Built mandatory fast regional parity + `<= 5.0 ms` GPU / `<= 3.7 GiB` VRAM scorecard (`asa-render/tools/parity-gate.ts`, `19/19` Bun + `tsc` exit 0).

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
