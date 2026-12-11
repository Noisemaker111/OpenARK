# OpenARK 200+ FPS Micro-Execution Plan (Stage 1 -> Stage 4)

Canonical contract: **[NORTH_STAR.md](../NORTH_STAR.md)** · Board: **[STATE.md](../STATE.md)**

Every stage runs its `N.1`, `N.2`, `N.3`, `N.4` agents **concurrently in isolated worktrees on disjoint files**. `Stage N+1` begins only once every slot in `Stage N` merges green to `main` and prunes its worktree (`openark prune-worktrees --branch <branch> --apply`).

- **Neon Lead:** diagnoses exact failure evidence from `84 ms` `ark_vk_replay` contact sheets, `E001–E010`, and GPU pass timers -> writes exact file-level specs.
- **`$0` Ember (`ember-router/muse-ember-1.1` high):** executes crisp, targeted, single-deliverable specs in parallel (`3–10 min` per slot).

---

## Stage 1 · Restore `3.20 ms` Rust Vulkan Renderer, Patcher Packaging & North Star Guard (~10 min · 4 slots)

| Slot | Agent | Where | Owned Files (Strictly Disjoint) | Exact Deliverable & Pass Gate |
| --- | --- | --- | --- | --- |
| **1.1** | Ember | `worktree` | `asa-render/Cargo.toml`, `crates/ark-vk-renderer/**`, `crates/ark-renderer-host/**`, `client/crates/asa-client-prof/{Cargo.toml,src/{cutover,renderer,host_abi,lib,runtime}.rs,render-dev.ts,prove-renderer*.ts}` | Restore `3.20 ms` / `108–129 FPS` 6-pass Rust Vulkan 3D renderer + all 4 Track 9 fixes + `84 ms` `render-dev.ts` + `--cutover` from `3e59e51`. Gate: `ark-vk-renderer` + `ark-renderer-host` + `asa-client-prof` + `prove-renderer.test.ts` + `tsc` all 0-warning green. |
| **1.2** | Neon | `main` | `NORTH_STAR.md`, `STATE.md`, `AGENTS.md`, `docs/PLAN_200FPS.md` | Lock immutable `200+ FPS` (`<= 5.0 ms` GPU, `<= 3.7 GiB` VRAM) physics floor, `Stage N.x` plan notation, and micro-plan. **DONE (`8779cf5`).** |
| **1.3** | Ember | `worktree` | `asa-render/crates/ark-patcher/**`, `asa-render/tools/pack-patcher.ts`, `asa-render/tools/pack-patcher.test.ts`, `asa-render/docs/ARK_PATCHER.md` | Wire `ark_renderer_host.dll` back into `OpenARK.exe` ASA Perf module (unblock from `FORBIDDEN_LEGACY_FILENAMES`, reversible refcounted uninstall, `<0.65 GiB` Tiny Install untouched). Gate: `26+` Rust + Bun + `14/14` isolated-Steam E2E PASS. |
| **1.4** | Ember | `worktree` | `tools/openark.ts`, `tools/openark.test.ts` | Add `openark north-star-check` (enforces `NORTH_STAR.md` + `ark-vk-renderer`/`ark-renderer-host` present) and extend `openark build-live-dlls` with `--cutover` (`ark_renderer_host.dll` + `ark_vk_replay.exe`). Gate: `openark.test.ts` + `bun run check` green. |

**Stage 1 Barrier:** `1.1`, `1.2`, `1.3`, `1.4` all merged to `main` & pruned.

---

## Stage 2 · First Live RTX 3070 Proof of the Untested Track 9 Fixes (~5–10 min · 1 GPU slot + 1 off-GPU slot)

| Slot | Agent | Where | Owned Files | Exact Deliverable & Pass Gate |
| --- | --- | --- | --- | --- |
| **2.1** | Ember | `RTX 3070` | Read-only proof run (no code edits; outputs `.runs/renderer/island-*` + contact sheet) | Build `ark_renderer_host.dll`, `asa_client_prof.dll`, `asa_client_loader.dll`, `ark_vk_replay.exe` via `openark build-live-dlls --cutover`. Run live hidden-desktop `prove-renderer.ts --cutover` on `TheIsland_WP` (`1920×1080`). Record exact Track 9 post-fix telemetry: **Nanite clusters/tris decoded** (was `0`), **Slate `blend_mode=3` dark hotbar boxes**, **clutter upload & cull ms** (was `67.8 s / 39 ms`, target `<2 s / <1.5 ms`), **live FPS, GPU ms, VRAM GiB**, and **all 8 regional parity scores** (`all`, `sky_clouds`, `obelisk`, `hands_1p`, `rocks_L`, `beach_shadow`, `water`, `trees_R`) + `diff-contact-sheet.png`! |
| **2.2** | Ember | `worktree` (off-GPU) | `asa-render/tools/parity-gate.ts` + `.test.ts` (NEW) | Fast mandatory lint wrapper running `ark_vk_replay --pair` + `ark-render-lint check` + asserting `gpu_ms <= 5.0` and `vram_gb <= 3.7`, emitting a single atomic `--out` JSON scorecard so every Stage 3 agent gets instant pass/fail + worst-region diagnostics. |

**Stage 2 Barrier:** Neon reads Stage `2.1`'s live before/after PNGs, contact sheet, and per-pass GPU breakdown -> writes exact surgical fix specs for Stage `3.1`, `3.2`, `3.3`, `3.4`.

---

## Stage 3 · Parallel Visual Parity Lift (`84 ms` Replay Loop) & `129 -> 200+ FPS` (`<= 5.0 ms` GPU) (~25–40 min · up to 4 parallel slots!)

Each slot works on a **strictly disjoint subsystem**, verified in **`84 ms` via `render-dev.ts` / `ark_vk_replay`** before touching the live game:

| Slot | Agent | Where | Owned Files (Strictly Disjoint) | Exact Micro-Target |
| --- | --- | --- | --- | --- |
| **3.1** | Ember (Neon spec) | `worktree` | `crates/ark-ue-bridge/src/live_mesh/{nanite,landscape}.rs`, `crates/ark-renderer-host/src/live/{cache_mesh,cull_static,cull_ism}.rs` | **Geometry, Nanite & Terrain (`rocks_L`, `beach_shadow`, `obelisk`):** Fix any remaining Nanite cluster LOD/UV/normal decode or landscape weightmap splat drift surfaced in `2.1`; keep CPU cull `<1.0 ms` via `ark-simd` AVX2. |
| **3.2** | Ember (Neon spec) | `worktree` | `crates/ark-vk-renderer/src/{live.wgsl,live/clouds.rs,live/volumetric_clouds.wgsl}` | **Shading, Water, Foliage & Sky (`water`, `trees_R`, `hands_1p`, `sky_clouds`):** Tune SSR water reflection/refraction, palm foliage SSS/roughness, sun shadow penumbra, aerial mist, and 1P hand bounce using `84 ms` `render-dev.ts` until every region clears parity target (`SSIM >= 0.85+`, `dLuma` & `HFx` matched) with zero visual downgrades. |
| **3.3** | Ember (Neon spec) | `worktree` | `crates/ark-vk-renderer/src/live/{passes,pipelines,resources,mod}.rs`, `crates/ark-renderer-host/src/live/mod.rs` | **`200+ FPS` (`<= 5.0 ms` GPU, `<= 3.7 GiB` VRAM):** Profile per-pass Vulkan GPU timestamps (`Pass 1..6`); eliminate redundant barriers/clears, wire Hi-Z + `[!CanSee]` occlusion cull, half-res volumetric cloud temporal reprojection (`Pass 3B`), and push total GPU from `~5.4 ms` down to **`<= 4.2 ms` (`200+ FPS` headroom on RTX 3070)** with `<= 3.7 GiB` VRAM and `0` hitches! |
| **3.4** | Ember (Neon spec) | `worktree` | `client/crates/asa-client-prof/src/cutover.rs`, `crates/ark-swapchain-interop/**` | **Slate HUD & Resize/Menu Soak:** Verify `DedicatedRgba8Redirect` (`blend_mode=3`) crisp dark hotbar/inventory/mod UI, instant `HotToggle` rollback, and zero-crash Alt-Tab / resolution resize soak. |

**Stage 3.5 (Verification Gate — `RTX 3070`, ~10 min):**
- **Agent `3.5`** (`Ember` · `RTX 3070`): Run paired ABBA live RTX 3070 proof (`Stock UE5` vs `OpenARK Custom Rust Vulkan`) -> verify **real `>= 200 FPS` (or exact measured `<= 5.0 ms` GPU)**, **`<= 3.7 GiB` VRAM**, **`0` hitches**, **real before/after screenshots + `diff-contact-sheet.png`**, and `OpenARK.exe` real-PE64 clean separate-dir Steam E2E (`0` leftovers)!

---

## Stage 4 · Live Server Rollout & Public `OpenARK.exe` Ship (~5 min · Needs Jon's Go)

| Slot | Agent | Where | Deliverable & Proof |
| --- | --- | --- | --- |
| **4.1** | Ember (Your Go) | `147.135.6.166` | Promote live ASE Wave 10 + ASA Wave 11 servers and open `:8792` (`verify-rollout-readiness.ts` already proven `ready_for_go=true`, `0` blockers). |
| **4.2** | Ember (Your Go) | `GitHub Actions` | Push `main` (fast `check.yml` green), run `openark release --bump minor` -> publish **`OpenARK.exe` + `OpenARK.exe.sha256`** to `github.com/Noisemaker111/OpenARK/releases/latest` (`rehearse-release.ts` already proven `10/10` steps). |
