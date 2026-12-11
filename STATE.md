# OpenARK Roadmap (200+ FPS Custom Rust Vulkan 3D Renderer)

Updated: 2026-12-11
Immutable Goal & Physics Floor: **`200+ FPS` (`<= 5.0 ms` GPU, `<= 3.7 GiB` VRAM)**, 1:1 visuals + unmodified native Slate UI on top (see [README.md](README.md)).

## Stage-Based Master Board (`Stage N.1 / N.2 / N.3`)

### Already Shipped & Proven on `main`
- [x] **Core Infrastructure & Companion App:** `OpenARK.exe` (`ark-patcher`, `432×312` px, `575 KB`), `<0.65 GiB` separate-dir Tiny Streaming (`28/28` real-PE64 Steam E2E), `.github/workflows/release.yml` (`10/10` rehearsed -> `v0.1.0`), `147.135.6.166` rollout verifier (`ready_for_go=true`, `0` blockers), `ark-render-lint` `E001–E010`, `ark-simd` AVX2, `ark-swapchain-interop` zero-copy shared swapchain + `DirectBackbufferBeforeSlate`, `263/263` ASA Bun tests + `17/17` ASE checks, and ASE native `ark_payload.dll` (`2.16×` CPU FPS on 3,000-piece base).

### Stage 1 · Restore `3.20 ms` Custom Rust Vulkan 3D Renderer & Lock North Star (`4 / 4` Done — Complete!)
- [x] **Agent 1.1 (`Ember` · `worktree`, `6ea0a05`):** Restored `ark-vk-renderer` (`35/35`), `ark-renderer-host` (`50/50`), `asa-client-prof` (`185/185` Windows), `render-dev.ts` (`84 ms` loop), and `prove-renderer.ts --cutover` (`42/42` Bun, `tsc` exit 0) from `3e59e51` (`north-star-check` GREEN).
- [x] **Agent 1.2 (`Neon` · `main`, `8779cf5` / `46c7620`):** Locked immutable `NORTH_STAR.md` (`200+ FPS` / `<= 5.0 ms` GPU floor), `docs/PLAN_200FPS.md`, and `Stage N.x` plan notation.
- [x] **Agent 1.3 (`Ember` · `worktree`, `85d9fdf`):** Re-wired `ark_renderer_host.dll` into `OpenARK.exe` (`ark-patcher` + `pack-patcher.ts`, reversible refcounted uninstall, `25/25` Rust + `5/5` Bun + isolated-Steam E2E PASS).
- [x] **Agent 1.4 (`Ember` · `worktree`, `8eddb26`):** Added `openark north-star-check` + `openark build-live-dlls --cutover` (`46/46` `openark` tests + `72/72` `bun run check`).

### Stage 2 · First Live RTX 3070 Proof of the Untested Track 9 Fixes (`2 / 2` Done — Complete!)
- [x] **Agent 2.1 (`Ember` · `RTX 3070`, `island-rD4fDj`):** Ran live Track 9 cutover proof (`exitCode=0`, `0` TDRs, `0` fallbacks): Native `40.6 FPS / 20.4 ms` -> Cutover **`52.6 FPS / 15.64 ms`**, Nanite jumped **`0 -> 3,191,018` real tris**, Slate dark hotbar boxes crisp (`DedicatedRgba8Redirect`, `1,204` hits), clutter upload `67.8 s -> 0.41 ms` & cull `39 ms -> 0.95 ms`. Exposed exact Stage 3 targets: `E005` clutter drew `0/89,149`, `water_level_z` `-14460 vs -5000 cm`, cold grey `MI_Shared_Rocks` (`31.1%`), noisy clouds/foliage (`HFx 1.67x`), and `15.64 ms` GPU (needs per-pass timestamps + LOD/cloud optimization for `<= 5.0 ms` / `200+ FPS`).
- [x] **Agent 2.2 (`Ember` · `worktree`, `18577a5`):** Built mandatory fast regional parity + `<= 5.0 ms` GPU / `<= 3.7 GiB` VRAM scorecard (`asa-render/tools/parity-gate.ts`, `19/19` Bun + `tsc` exit 0).

### Stage 3 · Parallel Visual Parity Lift & `15.64 ms -> <= 5.0 ms` (`200+ FPS`) (`3A–3J` Shipped · Awaiting Clean Idle RTX 3070 Capture)
- [x] **Stages 3A–3E (Visuals, Speed, Observability & `@anomaly/tear` #1–#2):** Live RTX 3070 GPU time cut `-30%` (`16.39 -> 11.54 ms`, `3.68 GiB` VRAM via Early-Z `Pass 2A`, half-res `960×540` clouds, 3-tier rock LOD); built `frame-profiler.ts`, `parity-gate.ts`, `visual-diff-explorer.ts`, upgraded `parity.rs`, saved permanent `752 MB` `island-snapshot.arkvksp2` (`2.1 s` offline replay loop), and killed `14` gate bugs via `@anomaly/tear`.
- [x] **Stages 3F–3G (Hardening, Split Timestamps & Canonical `rustfmt.toml`):** Killed `20` more real bugs (`34` total across 4 `@anomaly/tear` hunts + `ark-render-lint` `33/33`), split `Pass 2A` Z-prepass (`11%`) vs `Pass 2B` opaque shading (`89%`) + `DrawStateCache`, verified UE 5.8 Nanite voxel `FBrick` format, and landed canonical `rustfmt.toml` across all 247 Rust files (`cargo fmt --all --check` exit 0).
- [x] **Stages 3H–3J (7 Major Visual + Speed Upgrades on `main` at `01c1fea`):**
  - `2.1 s` offline shader grind (`live.wgsl` + `--clouds-wgsl` hot-load) lifted the existing snapshot **`67.2% -> 72.1%`**: **`sky_clouds 80.9%` (`SSIM 0.797`, `CLOSE_MATCH`, zero zebra stripes)**, **`obelisk 65.4%`** (veiled silver spire), **`rocks_L 65.3%`** (`+15.8%`, golden sandstone + moss preserve), **`hands_1p 68.1%` (`CLOSE_MATCH`)**, **`water 63.2%`**, **`beach_shadow 62.6%`** (`dE 22.2 -> 18.3`).
  - Merged **5 upstream geometry/material/clutter fixes** ready for the next clean capture: beach pebbles/driftwood `clutter_drawn=0` fix (`60 m` floor + `Data_Wetness` mask), UE 5.8 Nanite foliage root voxel -> real leaf triangle pages (`BigPalm_SM` / `Kapok_SM` / `UmbrellaTree_SM`), brown bark palm trunks + `Data_*` hillside grass fix, character/skin `Masked -> is_foliage` + `UnderWaterRock` fix, and `32k` near Nanite budget for crack-free foreground cliffs.
  - Merged **4 Pass 1/2B GPU speed wins** toward `<= 5.0 ms` (`200+ FPS`): gated unused ORM/emissive/normal fetches, 7-tap zero-trig hex near shadow PCF + 1-tap `>140 m` far shadow, dead terrain layer noise/Worley/triplanar skip (`-75%` beach ALU), half-rate far shadow cascade (`FarShadowCache`, Pass 1B), and `0.01 ms` split Pass 2A/2B timestamps in `ark_vk_replay` + `frame-profiler.ts`.
- [x] **Stages U1–U4 (Full Codebase Untangle & Hygiene Gate, `64b0789`):** Consolidated to 3 root markdown files (`README.md`, `AGENTS.md`, `STATE.md` — `-11,112` lines of stale docs removed); decomposed `nanite.rs` (9.7k), `landscape.rs` (4.4k), `cache_tex.rs` (4.7k), `ark-renderer-host/live` + `cache_mesh` + `cull_ism` + `ase_parity` + `cabi` + `oodle_iostore`, `ark-vk-renderer/src`, `ark-render-lint`, `ark-patcher`, `prove-renderer.ts`, and `tools/openark.ts` into **182 cohesive `<= 954`-line domain modules** enforced by `openark hygiene-check`; upgraded `ark-render-lint` & `hygiene-check` to actionable `Fix these: / How to do that:` output; fixed `PageDependencies` `wrapping_sub` bug (sealed cliff holes & fixed `BigPalm_SM` fronds) and biome clutter starvation (`build_clutter_rules_from_varieties`).
- [ ] **Visual Parity Polish (Active Focus — visuals first, performance after Jon calls for it):** Verify live beach pebbles/driftwood (`c182510`), capture settled crisp high-res vanilla reference, and close remaining visual gaps against vanilla UE 5.8.3.
- [ ] **Performance (`<= 5.0 ms` / `200+ FPS` — Held until Jon says visuals match):** Currently at `8.23 ms` (`~121 FPS` GPU, `shadow=0.57`, `z_prepass=1.53`, `opaque_shade=5.46`, `sky_clouds=0.35`, `water=0.01`, `post=0.24`).

### Stage 4 · Live Server Rollout & Public Release (`Needs Jon's Go`)
- [ ] **Agent 4.1 (`Ember` · `147.135.6.166`):** Promote ASE Wave 10 + ASA Wave 11 live servers and open `:8792` (`ready_for_go=true`, `0` blockers).
- [ ] **Agent 4.2 (`Ember` · `GitHub`):** Push `main` (fast CI green) and run `openark release --bump minor` -> publish `OpenARK.exe` + `OpenARK.exe.sha256`.

## Live Infrastructure & Waiting on Jon's Go
- **Live Bare-Metal Host (`147.135.6.166`, Xeon E3-1270 v6, `62 GiB` RAM, `$30/mo`):** 6 ASE maps + ASA server active (`ready_for_go=true`).
- **Waiting on Jon's Go:** Live server promotions on `147.135.6.166`, public stream port `:8792`, pushing public `main` / cutting GitHub Release, touching Jon's playable Steam ASE `d3d11.dll`.
