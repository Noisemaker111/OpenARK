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
- [x] **Stages P1.1–P1.6 (Fast `prove-renderer`, Durable Progress Archive & Regression Gate):**
  - Lock-free concurrent `IoStoreBulkReader` (`File` positional `seek_read`/`read_at`, zero outer mutex on `GLOBAL_IOSTORE`), 16-thread parallel first-sync extraction (static/skeletal meshes, materials/textures/VTs with per-key dedup, landscape tiles) with phase timing logs, zero-clone 4 MiB buffered `ARKVKSP2` writer (`752 MB` dump `15–64 s -> 0.46 s`), `500 ms` telemetry cadence (`ASA_PROF_WINDOW_MS`), in-process Win32 click/screenshot/`WM_CLOSE`, level-1 PNG encode, and single-spawn `ark-render-lint`. Cut clean live proof wall time from **`150–213 s` -> `~71.9 s`** (cold `upload=` `35–65 s -> 16.1 s`; remaining `~10 s` in `cull_ism`/`cull_static` override mats + clutter scatter).
  - Durable progress archive at `~/.cache/openark/progress/`: auto-numbered `test-image-001.png`…`test-image-(N).png` (+ `-vanilla.png` + `.json`), `progress-history.jsonl` with **146 canonical metrics** per run, historical `.runs/renderer/` backfill, and automatic prev/best regression alarm.
- [x] **Stage V1 · Visual Parity Architecture Pivot & Falsification Gates (`3 / 3` Done — All Gates Passed!):**
  - **Test 1A (`f077710`, `4b77871`, `island-eH66g2` + `island-U61C7g`):** Added zero-leak COM `SetPrivateDataInterface` resource lifetime tracking, lossless raw MRT/DSV/UAV readback, `ResourceBarrier` LUT readback, and opaque PNG previews; archived permanent UE 5.8.3 ground-truth AOV reference set at `~/.cache/openark/aov-ref/` (`scene_color_hdr` 1920×1080 FP16, `post_tonemap_ldr`, `final_slate_ldr`, `sky_view_lut` 192×104, `transmittance_lut` 256×64, `multi_scattering_lut` 32×32, `gbuffer_a_normal`, `gbuffer_c_basecolor`, `scene_depth`).
  - **Test 1B (`ark-dxil-vk` + Khronos `spirv-val` v2026.4):** **`7,120 / 7,120` PASS (`0` FAIL)** under true Vulkan 1.3 semantic `spirv-val --target-env vulkan1.3 --scalar-block-layout` (32.7 s) — including `19/19` GBuffer BasePass VS+PS (explicit `range=1` non-bindless bindings, 5–6 `SV_Target`), `112/112` Nanite MS+PS, and `4,907/4,907` CS.
  - **Test 2 (`b772aca`, `combine_lut_test` on real UE5 `p460` HDR → `p461` LDR):** Exact UE 5.8.3 ACES filmic pipeline (transcribed from pass-461 SPIR-V) passed by 2× margin on RTX 3070 Vulkan: **mean CIE ΔE = `0.467`** (`p95 0.95`, gate `< 1.0`), **SSIM = `0.9992`** (gate `>= 0.995`); direct per-pixel evaluation hits **`0.00027` mean sRGB error** (10-bit quantization floor).
- [ ] **Stage V2 · Wire Exact UE 5.8.3 ACES Tonemap, Auto-Exposure & 4-LUT Physical `SkyAtmosphere` (Active — visuals first, FPS held):**
  - [ ] **Agent V2.1 (`Ember` · `worktree`):** Physical Hillaire/UE5 4-LUT `SkyAtmosphere` (`TransmittanceLUT 256×64`, `MultiScatteringLUT 32×32`, `SkyViewLUT 192×104`, 9-coeff Sky SH) gated directly against captured UE5 LUTs in `~/.cache/openark/aov-ref/`.
  - [ ] **Agent V2.2 (`Ember` · `worktree`):** Replace Narkowicz ACES + `pow(1/2.2)` in `live.wgsl` (`fs_post`/`fs_post_composite`) with exact UE 5.8.3 ACES filmic pipeline + IEC sRGB OETF, verified on `island-snapshot.arkvksp2` (`render-dev.ts once`).
  - [ ] **Stage V3 (Next):** Compact G-Buffer (`~28 MiB`) + UE5 `BRDF.ush`/`ShadingModels.ush` + Master-Material SPIR-V or real Landscape RVT/PBR bake, shadow frustum fix (behind-camera palms on beach/hands), remaining 12 Nanite fallbacks, and `E005` beach clutter (`0/61,570`), verified across decoupled AOVs + multi-biome/TOD.
- [ ] **Performance (`<= 5.0 ms` / `200+ FPS` — Held until Jon says visuals match):** Currently at `8.09–8.23 ms` live/offline (`~121–124 FPS` GPU, `2.94 GiB` VRAM).

### Stage 4 · Live Server Rollout & Public Release (`Needs Jon's Go`)
- [ ] **Agent 4.1 (`Ember` · `147.135.6.166`):** Promote ASE Wave 10 + ASA Wave 11 live servers and open `:8792` (`ready_for_go=true`, `0` blockers).
- [ ] **Agent 4.2 (`Ember` · `GitHub`):** Push `main` (fast CI green) and run `openark release --bump minor` -> publish `OpenARK.exe` + `OpenARK.exe.sha256`.

### Stage 5 · Product-First Rebuild: two products, both games, plain names (`Go` 2026-12-11 8:56 PM)
Why: the repo is split by game (`asa-render/` vs `ark-render/`), so most features exist twice (two SDKs, two renderer coordinators, two streaming stacks, two fix registries, 105k code lines in near-copies). Audit: `850,581` tracked lines, `275,554` generated SDK. Pilot proved copy-dedupe alone saves only `5.5%` (branch `t3/841a63fa`, not merged) — real savings come from one product core per job with thin per-game adapters, then typed helpers.
"No loss" = nothing players or server owners see changes (renderer pixels/FPS via `render-dev.ts once` + `ark-render-lint`, server behavior/saves, installer flow). Internal tools and report formats may be redesigned or dropped.

Target tree (folder names say what the code does; `ascended` = ASA, `evolved` = ASE; one root Cargo workspace):
```
installer/                 OpenARK.exe                       <- asa-render/crates/ark-patcher
client/
  loader/                  proxy DLLs + signed hot reload    <- asa-client-loader, asa-loader, ark-loader(-abi), ark-hotreload
  renderer/                Rust Vulkan renderer core         <- ark-vk-renderer, ark-renderer-host, ark-material-bridge, ark-swapchain-interop, ark-subsystems
    ascended/              UE5 scene reading + cutover        <- ark-ue-bridge, asa-client-prof/{cutover,real_shader_cutover,renderer,visibility,d3d12_capture}
    evolved/               UE4 scene reading + cutover        <- ark-render/src/{host_bridge,vulkan,sampler,graphics}, dxbc, vkrhi
    game-shaders/          run the game's own shaders         <- ark-vk-pipeline, ark-dxil-vk (decision pending)
  fixes/                   the Performance button             <- asa-client-prof/{hooks,gpu_opts,mem_*,vram,crash_guard,opt_registry}, ark-render/src/*fix + opt_registry
  server-browser/          fixed server list                  <- ark-render/src/browserfix
  streaming/               client side of the streaming toggle<- asa-client-prof/virtual_ucas, asa-client-loader/vucas_bridge, ark-render/src/stream_config
  in-game-ui/              map, minimap, pings, HUD           <- ark-render/src/{map,hud,pings,join_overlay} (keep? Jon to confirm)
server/
  fixes/                   automatic bug + speed fixes        <- asa-payload, arkfix, arkhook
  mods/                    live Workshop mods                 <- livemods, ark-modsync, modharness
  network/                 fast UDP                           <- ark-net-fast
  streaming/               server side of the streaming toggle<- ark-stream, client-stream, ark-texwire, client-seed, gcp-node
games/
  ascended/                generated SDK, offsets, ABI, binary scanner <- asa-sdk + asa-client-sdk (merged), ark-sdk-gen, asa-sdk-dump, asa-abi, asatool
  evolved/                 symbols, server ABI                <- arkpdb, ark-server-abi
helpers/                   small generic helpers only         <- one function-hook helper (VirtualProtect/vtable/thunk code copied in 8 asa-client-prof files), ark-simd, ark-metrics, ark-contracts
proof/                     parity and load checks             <- ark-render-lint, difftest, vkcheck, arkswarm, ark-render/src/{vis_oracle,bench,invariants}
tools/                     one bun CLI                        <- tools/, asa-render/tools, ark-render/tools (+vps, bench, mod), asa-render/lib
```
Not moving: `ark-render/crates/panel` (Jon's private panel, not released; private-repo question open).

- [x] **5.1 Move map (Ember, read-only):** one root workspace (resolver 3) for client, installer, games, helpers, proof, and cross-platform streaming; a separate `server/` Linux workspace for `arkfix`, `arkhook`, `livemods`, `modharness`, `offpc`, `ark-net-fast` (Linux-only crates + unconditional-Windows crates can't share one `--workspace` check). Kept standalone for now: installer (`panic=abort`/`opt-level=z` profile), `ark-dxil-vk` (cmake `build.rs`), panel. Lockfiles: no forced version unification; real risk is resolver 2->3 feature unification. Slice order: games+helpers -> client+installer -> server -> proof+tools.
- [x] **5.2 Slice 1 + Wave 1 cleanups + 10-scout repo audit (merged on `main`):**
  - **Slice 1 (`092b46c`):** moved 11 crates into `games/{ascended,evolved}` + `helpers/` with new root `Cargo.toml` (resolver 3); all 4 workspaces check clean, `hygiene-check` + `bun run check` + `render-dev.ts once` (`SSIM 0.425`, `6.96 ms`) green.
  - **F1 (`da518bc`):** deleted 14 dead files (`-2,752` lines: `preview_html.rs`, unused examples, dead bench scripts).
  - **F2 (`be6ed55`):** replaced hand-written JSON parser in `virtual_ucas.rs` with `serde_json` (`-257` prod lines, `+3` equivalence tests).
  - **F3 (`5481bb3`):** single `code_patch.rs` for `VirtualProtect`/vtable/thunk helpers across 6 `asa-client-prof` files (`213/213` tests pass).
  - **10 read-only scouts (`r1–r10`) complete:** full ranked map across ASA client (`-5.2k`), ASE client (`-9k` + `19.5k` test tails), renderer core (`-9.6k`), UE5 bridge/shaders (`-9k`, or `-35.6k` if `game-shaders/` retired), server fixes (`-2.6k` via `fix!` + `ism_physx`), streaming (`54.2k -> 10.4k`), TS tooling (`-6.1k`), logging/metrics/flags (`-2.9k`), tests/mocks (`-10.4k`), and game toolkit API (`3,800+` call sites).
- [x] **5.2/5.3b Wave 2 (merged on `main`):**
  - **2A (`helpers/game-toolkit`, `03b672c`):** core typed game rails (`GamePtr<T>`, `TArray<T>`, `GameFn<F>`/`OrigSlot<F>`/`game_fn!`/`vcall`, RAII `ProtectGuard`/`patch_bytes`, `HookSpec`, `fix!`/`counters!`, `glam` re-export; `+2,014` lines, `25/25` tests, Windows+Linux clean) — unblocks `ism_physx.rs` pilot and ASA/ASE hook rewrites.
  - **2B (`helpers/ark-metrics` + `helpers/ark-contracts`, `600be3e` + `5a88975`):** `metric_catalog!` macro (`catalog.rs` `1,766 -> 491`, `-1,275` lines), zero-dep `flags.rs` typed env-flag registry, and shared `log_sink.rs` file+ring logger (`28+8` tests pass).
  - **2C (`ark-vk-renderer` + `ark-material-bridge`, `c11e2aa`):** `wgpu_helpers` pipeline/BGL table builders, shared `aces.wgsl` + `fullscreen_vs()` snippet, data-driven `RoleSpec` classifier, compact `mod_compat` corpus (`-1,264` net; `103/103` tests pass; `render-dev.ts once` pixel-identical `SSIM 0.4254`, `61.4%`).
  - **2D (`tools/kit/` TS consolidation, `fac9237`):** single `tools/kit/hidden-launch.ts` split into 3 modules (`-943` lines), plus `tools/kit/{fs,args,paths}.ts` deduping `writeJsonAtomic`/`sha256File` across 7 ASA proof tools (`93/93` `bun run check`, `12/12` hidden-launch tests).
  - **2F (`ark-render-lint`, `80a895f`):** compact one-line-per-entry reflected field table (`reflected_a+b.rs` 1,570 -> `reflected.rs` 179), shared `sort_offenders`/`OffenderItem::new`/`Diagnostic::new` rule helpers, table-driven rule tests (`-2,036` lines, `36/36` tests pass).
  - **2E (`ark-sdk-gen` allowlist, `fbc0eea`):** per-field allowlist is now the default (`--preset`/`--classes`/`--full`/`--all-classes` clear it, last flag wins); regenerated SDKs `276,022 -> 2,397` lines (server: 9 classes/49 fields/2 ufuncs + full CVars; client: zero in-repo consumers found, so no classes/ufuncs and 1 CVar kept -- `r_hzb_occlusion` -- with `--preset renderer`/`--full` restoring the full tables on demand). Generator output is now rustfmt-canonical and `--check` passes byte-for-byte against the real index. `12/12` SDK tests + `213/213` client tests pass. Judgment accepted by Lead: client SDK stays near-empty until a real consumer appears (widening `DEFAULT_CLIENT_ALLOWLIST` later costs ~1,400 lines).
- [ ] **5.2/5.3b Wave 3 (running):**
  - **3A (`ism_physx.rs` pilot):** rewrite the 4,782-line Evolved physics query file on `helpers/game-toolkit` (`GamePtr`/`OrigSlot`/`glam`/`counters!` + deduped raycast/sweep + BVH search), target `<= 2,400` lines, all 9 tests green on Linux dev-box.
  - **3B (TS twins, `ed313be`):** extracted `tools/kit/{grind-core,parity,parity-png,parity-bisect,thin-core,run}.ts` shared cores from the ASA/ASE grind, parity-oracle, and install-thin twins (`-1,066` net incl. cores+tests, `-3,577` gross from twins; remaining duplication is genuinely divergent -- Layer2 trap shapes, OPT-registry ASA-fallback vs ASE-throw, seed collectors -- and stayed local). `bun run check` green (`103` tests); 2 ASE grind failures pre-existing on HEAD (stash-verified).
  - **3C (`helpers/iostore` step 1, `5446cc3`):** canonical `helpers/iostore` crate (parse-only by default, codec behind optional `codec` feature; parser merged from asa-iostore original + bridge fail-closed rules); bridge `iostore_bulk/utoc.rs` 727 -> 250 thin adapter, public API preserved (2 disclosed deltas: `decode(&[u8])` signatures, trailing sections now validated fail-closed). Bridge `94/94` + iostore `6/6` codec tests pass, host checks clean.
  - **3E (`helpers/iostore` step 2):** port writer (`encode`/`write_to_file`) into `helpers/iostore/src/write.rs`, collapse `asa-iostore` utoc/codec to shims (target `~1,400` net lines). Later steps: `asatool`, `client-stream` parsers.
  - **3D (rails ratchet, `959ef10` + `b6d01d1`):** `hygiene-check` gains per-file ceilings for `transmute`/`ptr_cast`/`<0x10000` outside `helpers/`+`games/` (239 baselined files; counts at landing: transmute 1,221 / ptr_cast 4,563 / validity 822; new files must be zero; `--tighten` lowers ceilings and is now reachable via CLI dispatch). Probe-verified: a temporary transmute fails the gate. Ceilings only shrink from here.
  - **3F (ASE toolkit pilot):** migrate ASE `browserfix/rows.rs` vtable wrappers + `host.rs` nine wrappers onto `game-toolkit` (`vmethod!`/`GamePtr::vcall`), signatures and null semantics unchanged.
  - Queued next when slots free: Slice 2 (`client/` + `installer/` pure moves).
- [ ] **5.3 Plain crate names:** rename packages to match folders (e.g. `openark-renderer`, `openark-client-fixes`); rename `ascended`/`evolved` DLL artifacts only where the installer is updated in the same commit.
- [ ] **5.3b Rails lints:** after `helpers/game-toolkit` lands, add lints banning raw `transmute`/pointer casts/hex offsets outside `helpers/` + `games/`, and `println!` in libraries.
- [ ] **5.4 One core per job (the real cut):** one SDK (`-270k`, per-field allowlist in the generator, client fixes read client 98.15 tables, hand-typed CVar/RVA mirrors in `hooks.rs:577-990` deleted); one renderer coordinator for both games (38% exact overlap today); one streaming protocol with a client and server half (`54k -> 10.4k`); one fix registry; one windows-hooks helper.
- [ ] **5.5 Types and helpers pass:** tests out of production files, mocks behind `cfg(test)`/`test-support`, `serde` instead of hand JSON/HTTP/binary parsers, typed tables instead of repeated match blocks; ratchet shrinks every merge.
- [ ] **Decisions open:** `game-shaders/` (`ark-vk-pipeline` + `ark-dxil-vk`, 28.9k lines) live or retired; `in-game-ui/` (map, pings, HUD inspector, ESP, 29k lines) keep or drop; panel (38k lines) to a private repo.

## Live Infrastructure & Waiting on Jon's Go
- **Live Bare-Metal Host (`147.135.6.166`, Xeon E3-1270 v6, `62 GiB` RAM, `$30/mo`):** 6 ASE maps + ASA server active (`ready_for_go=true`).
- **Waiting on Jon's Go:** Live server promotions on `147.135.6.166`, public stream port `:8792`, pushing public `main` / cutting GitHub Release, touching Jon's playable Steam ASE `d3d11.dll`.
