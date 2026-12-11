# ASA Phase 2 live renderer

Set `ASA_RUST_RENDERER=1` when starting the hosted ASA client to observe and submit live world snapshots to `ark_renderer_host.dll`. Set `ASA_RENDERER_HOST_PATH` to the absolute path of the built DLL, or put it beside the executable. A process launched without the flag skips renderer setup.

The profiler verifies the executable on disk with `ark_ue_bridge::verify_pe64_file` and checks the in-memory prologues before requesting the loader's `BeginRenderingViewFamily` vtable observer. The loader owns the callback lease across payload reloads. The callback checks the GameThread ID, gets the current play world through UE, and accepts the single-view family only when it belongs to that world's render scene. It reads the LWC view origin and matrices, loaded levels, actor components and mesh, foliage, skeletal and light descriptors. Counts cover the components discovered through actor roots, child attachments and instance components. Skeletal counts include every recognized skeletal component, including player meshes.

The Layer-4 registry entry is `bridge.subsystem.renderer_3d`. With the process opt-in, change `ASA_RUST_RENDERER=0` or `1` in the file named by `ASA_OPT_OVERRIDE_FILE` to switch capture and Rust rendering during a session. The profiler applies the sidecar at a telemetry window boundary. Each eligible ON frame updates the camera, skeletal component descriptors, and cached mesh/light descriptors referenced by UE's end-of-frame dirty component arrays. Level actor-array headers determine which levels need discovery. Cold and changed-level discovery resumes across GameThread callbacks. The window requests one host submission. A dedicated render worker runs the Vulkan pass and readback while the profiler continues sampling game frames.

The JSONL reports scene counts, steady capture sample count, mean and maximum, discovery slice count and maximum, initial discovery CPU and elapsed times, submit time, GPU raster time, upload/readback wall time, and the render return code. Each complete record is written, synced and closed on its own handle so NTFS publishes the new file size.

## Cutover status

Live ABI 2 drives a persistent-cache 5-pass HDR Vulkan live renderer (`Pass 1A/1B` 2-cascade 2048×2048 directional rotated-Vogel PCF shadows with behind-camera canopy casters within `48–85 m`, `Pass 2` Cook-Torrance GGX PBR + GPU skeletal skinning + live `ALandscape` early-Z terrain + resident & Virtual Texture `UTexture2D` BC1/BC2/BC3/BC4/BC5/BC7/BGRA8/RGBA8 albedo & alpha-tested foliage cutout, `Pass 3` depth-gated atmospheric sky & band-limited Perlin-Worley cumulus clouds, `Pass 4` depth-aware Beer-Lambert/Fresnel Gerstner lagoon water with shoreline surf foam, `Pass 5` ACES filmic tonemapping). The host caches GPU vertex/index buffers (with near 3D LOD0 + section-safe far LODs, rejecting 2D billboard impostors) and decoded UE5 Virtual Textures (`FVirtualTextureBuiltData` v1/v2 Morton tiles + `FBulkDataBase::GetCopy`), runs 8-shard Rayon + `ark-simd` fused 8-wide AVX2+FMA culling (`1.064–1.534 ms` steady across `607k` instances), wires live `USkeletalMeshComponent` bone transforms + `RefBasesInvMatrix` + `LeaderPoseComponent` (`+0x738`) / `LeaderBoneMap` (`+0x830`) for animated wild dinos and `Human_Male_FPV` 1P hands, and extracts 100% CPU-resident 16-bit terrain heightfields from `ULandscapeHeightfieldCollisionComponent` (`HeightfieldRef` `+0x768` -> `Chaos::FHeightField` `+0x30`).

UE still runs its original view family, native Slate draw and DXGI present. Remaining delta for Phase 2E direct swapchain + Slate cutover: alpha-preserving D3D12/Vulkan interop (`crates/ark-swapchain-interop`) on the same adapter, resize-safe DXGI swapchain present, per-frame vsync-paced submission replacing per-window sampling, and closing the remaining byte-parity gaps in `trees_R` (far Nanite foliage LODs / Lumen GI bounce) and `water` (screen-space reflections).

## Fast Dev Loop & Deterministic Byte-Parity Gate (`render-dev.ts`)

Shader, lighting, and visual-parity iterations no longer launch `ArkAscended.exe` or eyeball PNGs. `client/crates/asa-client-prof/render-dev.ts` + `crates/ark-vk-renderer/src/bin/ark_vk_replay.rs` + `crates/ark-vk-renderer/src/parity.rs` provide:

- `bun client/crates/asa-client-prof/render-dev.ts watch`: single persistent warm RTX 3070 process (`ark_vk_replay --stdin`) fed by OS `fs.watch` on `crates/ark-vk-renderer/src/live.wgsl`. Keeps all 797 meshes, 20 skinned meshes, 170 textures, and precomputed `RefParityCache` resident in VRAM/RAM; every WGSL edit compiles shaders (`13.4 ms`), renders 2 warm 1080p frames (`39.7 ms`), and computes Rayon-parallel 1080p `SSIM`, `CIELAB ΔE`, Laplacian `HF` sharpness, Sobel edge correlation, contrast/luma drift, and worst-64×64 tile diagnosis (`36.4 ms`) in **`84–90 ms` total** (**`>1,250×`** faster than the old `112.3 s` LTO rebuild+test cycle and **`>2,050×`** faster than a `184.1 s` live UE5 capture).
- `bun client/crates/asa-client-prof/render-dev.ts replay [--gate] [--bench-hot] [--save-baseline]`: one-shot cold RTX 3070 replay + byte-parity delta vs `.runs/renderer/parity-baseline.json` in **`0.84–1.04 s`** (raw `.rgba` sidecar loads in `3 ms`; fails non-zero if `gpu_ms > 6.5 ms`).
- `bun client/crates/asa-client-prof/render-dev.ts check [--all] [--release]`: uses `[profile.fast]` (`lto = false`, `codegen-units = 16`, `incremental = true`) in parallel across dirty crates (`15.37 s` cold rebuild across all 4 host crates vs `112.3 s` LTO; `1.59 s` `ark_vk_replay` rebuild vs `23.30 s`).
- `bun client/crates/asa-client-prof/render-dev.ts live`: builds production `--release` (LTO) DLLs, runs hidden `prove-renderer.ts` with `ASA_RENDERER_DUMP_SCENE`, and refreshes `.runs/renderer/island-scene.bin` (`200.7 MiB`) + `island-ref.png`.

## Reproduce

```powershell
compute run --need rtx3070 -- 'bun client/crates/asa-client-prof/render-dev.ts check --all'
compute run --need rtx3070 -- 'bun client/crates/asa-client-prof/render-dev.ts replay --bench-hot --gate'
compute run --need rtx3070 -- 'bun client/crates/asa-client-prof/render-dev.ts live'
```

The proof command stages its own test executable tree and save, starts the slim-install loopback proxy when required, and uses `ArkHiddenBench` for gameplay, window input and screenshot capture. It writes the JSONL, native screenshots, completed Vulkan readbacks and the paired window report under `.runs/renderer`. The same command accepts `--smoke` for one OFF and ON sample plus rollback, and `--plan` to check only the isolated tree. Its read-only `--inspect-layout <pid> <profile-jsonl>` mode verifies the live world, owning level and actor array on a hidden test client. `--close-run <pid>` closes an owned hidden test client.

## Phase 2A baseline on the RTX 3070

One `TheIsland_WP` session in `.runs/renderer/island-8Zg3fo`, 1920×1080, with Wave 10 tuning in both conditions. The capture toggled off, on, then back off while UE rendered the same beach. Across 14 checks the game had zero windows on the visible desktop. The session exited with code 0 and had zero crash reports, leftover client processes and test `VERSION.dll` files.

| Capture state | Windows | Mean FPS | Mean of window 1% lows | Mean local VRAM |
| --- | ---: | ---: | ---: | ---: |
| OFF | 3 | 39.13 | 22.39 | 6,437.8 MiB |
| ON | 4 | 42.47 | 21.39 | 6,241.7 MiB |
| OFF after rollback | 1 | 45.34 | 39.10 | 6,218.3 MiB |

World streaming and frame pacing were still settling over these short windows. These measurements verify the live observer and rollback. Both conditions use UE presentation.

ON windows submitted 2,159–2,160 static mesh components, 17,268 instanced batches with 611,101 instances, 90 skeletal components and 7 lights. Capture took 50.822–69.407 ms and `ark_host_submit_world` took 0.078–0.137 ms. The GameThread capture can still cause a hitch. In-game Rust render time is unavailable because the host returned `-6` for every ON window. The two PNGs show the native Slate hotbar and status HUD over the 3D scene.

The NTFS test signaled on all four records in 0.79–2.72 ms from write start through sync and notification. In the live session the watcher saw 14 window events with a 0.37 ms median and a 37.37 ms maximum from the writer timestamp. The separate-handle test verified both the bytes and length immediately after every write returned.

The Windows client workspace passed 90 tests, plus the explicit shipped-DLL loader test. The bridge passed 11 tests, including 36 hook prologues and 20 vtable slots on the installed executable. The host passed all 4 tests, including the separately run headless Vulkan fixture and the 41-frame zero-allocation proof. The fixture averaged 0.247 ms for CPU preparation with zero heap allocations.

## Phase 2B proof on the RTX 3070

The run in `.runs/renderer/island-fJiHbE` used the hidden `TheIsland_WP` save at 1920×1080. All 15 checks found zero windows on the visible desktop. The client exited with code 0 and left zero game processes and zero test `VERSION.dll` files.

The Phase 2A full capture took 50.822–69.407 ms. Phase 2B initial discovery took 6.623 s elapsed and 105.355 ms across its discovery slices. The longest callback in the cold window was 2.390 ms. A later level rebuild peaked at 3.764 ms. Across 796 steady capture frames the window means were 0.327–0.353 ms, with a 0.815 ms maximum. Submission took 0.256–0.405 ms.

Four live frames returned 0 on the NVIDIA GeForce RTX 3070 Vulkan adapter. GPU timestamps measured 52.144–58.109 ms for the pass. Upload and readback took 69.866–78.140 ms wall time. Each snapshot counted 2,159 static components, 17,268 ISM batches with 611,101 instances, 95 skeletal components and 7 lights. The diagnostic pass issued 187–188 draws containing 658 static instances, 96,650 ISM instances, and 17–18 skeletal bind poses per frame. Compare `renderer-rust-3.png` and `renderer-on.png` in that run directory. The rocks, trees and obelisk line up with the native camera. The Vulkan preview has diagnostic shading and visible gaps where UE renders terrain, water, materials and the first-person pose.

| Capture and Vulkan preview | Windows | Mean FPS | Mean of window 1% lows | Mean local VRAM | Mean GameThread time |
| --- | ---: | ---: | ---: | ---: | ---: |
| OFF | 3 | 46.91 | 34.47 | 6,479.7 MiB | 10.08 ms |
| ON | 4 | 45.16 | 28.71 | 6,444.9 MiB | 10.13 ms |
| OFF after rollback | 1 | 46.34 | 39.37 | 6,167.1 MiB | 10.46 ms |

Both conditions presented through UE. The combined application still recorded frames over 25 ms, with 82 OFF and 34 ON across the windows in the table. The per-callback measurements establish the extraction bound for this run. The FPS and VRAM measurements cover concurrent UE presentation and the sampled Vulkan preview.

Offline checks passed for the Windows client workspace (90 tests plus the shipped-DLL load), UE bridge (13), renderer host (5), and Vulkan renderer (8). The bridge test covers dirty transform refresh and streamed-level removal. The host CPU preparation and Vulkan culler retained their zero-allocation test coverage.

## Phase 2C proof on the RTX 3070

The run in `.runs/renderer/island-ZXNLe7` (`TheIsland_WP`, 1920×1080, hidden `ArkHiddenBench`, 0 visible desktop windows, exit code 0, 0 leftover `ArkAscended.exe` or `VERSION.dll`) proved `<6 ms` steady-state GPU raster on all steady frames while rendering real terrain, water, shadows, clouds, UVs/normals, and resident UE5 textures.

| Metric | Phase 2B (`island-fJiHbE`) | Phase 2C (`island-ZXNLe7`, steady frames 2–4) |
| --- | ---: | ---: |
| GPU raster (`render_ms`) | 52.144–58.109 ms | **5.643–5.697 ms** (8.831 ms cold frame 1) |
| Upload (`upload_ms`) | re-uploaded every frame | **0.576–1.213 ms** (237.7 ms cold cache fill; 0 static mesh/tex uploads steady) |
| AVX2 frustum cull (`cull_ms`) | unculled (all 96,650 ISM) | **5.993–10.842 ms** (119.3 ms cold ISM SoA build) |
| GameThread extract (`steady_mean_ms`) | 0.327–0.353 ms | **0.329–0.361 ms** (`0.326–0.485 ms` latest sample) |
| Drawn / total instances | 97,326 / 613,355 | **12,409–12,412 / 607,218–607,222** (98.0% culled) |
| Triangles submitted (`main` / `shadow`) | ~120M / 0 | **4.39M / 0.46M** across 285–286 draws |
| Live `ALandscape` tiles drawn / total | 0 / 0 | **52 / 108** (`ULandscapeHeightfieldCollisionComponent` Chaos 16-bit heightfields) |
| Persistent GPU mesh / texture cache | 0 / 0 | **793–795 meshes** (near+far LODs + terrain) / **16 unique `UTexture2D`s** (44 materials bound; 410/416 resolved albedo ptrs, remaining misses are cooked Virtual Textures `mips=0, vt != 0`) |
| Live water plane | none | `UWaterBodyComponent` / `UWaterMeshComponent` (`z = -14455.2 cm`, `cam_z = -14293.6 cm`) |
| Concurrent UE5 FPS / VRAM (ON windows) | 45.16 FPS / 6,444.9 MiB | **44.53 FPS / 6,609 MiB** (44.26 FPS / 6,159.8 MiB after rollback) |

Visual inspection comparing `.runs/renderer/island-ZXNLe7/renderer-rust-3.png` against `renderer-on.png` confirms pixel-aligned beach geometry, real `ALandscape` foreground sand and far grassy hills occluding buried rock undersides, rippling turquoise lagoon with shoreline surf foam, smooth C2 Perlin cumulus clouds framing the Red Obelisk, crisp alpha-cutout foreground palm fronds, PCF shadows, and live coastal wildlife.

Offline checks passed across all crates (126 total): Windows client workspace (90 tests + 1 shipped-DLL dynamic loader test), `ark-ue-bridge` (17 tests, including live PE64 verify, `FStaticMeshVertexBuffer` normals/UVs/sections, `u8` `EPixelFormat`, Chaos `FHeightField` 16-bit terrain extraction, and far-LOD decimation), `ark-vk-renderer` (11 tests, including headless RTX 3070 5-pass Vulkan render & C2-smooth sky regression), and `ark-renderer-host` (7 tests, including AVX2 reversed-Z frustum parity, e2e C-ABI pipeline, and zero-alloc CPU prep).

## Phase 2D proof on the RTX 3070

The live hidden run in `.runs/renderer/island-KAcY9n` (`TheIsland_WP`, 1920×1080, hidden `ArkHiddenBench`, 0 visible desktop windows, exit code 0, `forcedExit: false`, `versionDllPresent: false`) plus deterministic standalone RTX 3070 replay (`ark_vk_replay` on `.runs/renderer/island-scene.bin`, `200.7 MiB`) proved real UE5 Virtual Texture decoding, animated GPU skeletal skinning (wild dinos + `LeaderPoseComponent` 1P hands), 2-cascade foreground beach palm shadows, `<1.5 ms` steady CPU culling, and `<= 6.5 ms` standalone Vulkan GPU raster:

| Metric | Phase 2C (`island-ZXNLe7`) | Phase 2D (`island-KAcY9n` + `ark_vk_replay`) |
| --- | ---: | ---: |
| GPU raster (`gpu_ms`, standalone RTX 3070) | 5.643–5.697 ms | **6.360–6.427 ms** (`8.684–9.739 ms` sharing RTX 3070 with UE5's `19.5–20.6 ms` frame) |
| CPU culling (`cull_ms`, steady) | 5.993–10.842 ms | **1.064–1.534 ms** (`static=124us` overlapped with 8-shard Rayon `ism=806us`, `skel=174us`) |
| Upload (`upload_ms`, steady) | 0.576–1.213 ms | **0.831–0.926 ms** (zero per-frame mesh/VT re-uploads) |
| GameThread extract (`steady_mean_ms`) | 0.329–0.361 ms | **0.295–0.321 ms** (`0.283–0.299 ms` latest sample) |
| Cached textures / VT decoded | 16 / 0 | **170–174 cached / 154–158 real UE5 VTs decoded** (`FVirtualTextureBuiltData` v1/v2 + `GetCopy`) |
| Skinned skeletal draws / drawn meshes | 0 / 0 | **85–88 skinned draws / 30–31 drawn skeletal meshes** (wild dinos + `Human_Male_FPV` 1P hands via `LeaderPoseComponent` `+0x738` & `LeaderBoneMap` `+0x830`) |
| Behind-camera shadow casters / 2-cascade shadows | 0 (1 cascade) | **2-cascade (`±28 m` near + `±80 m` far) rotated-Vogel PCF** casting foreground palm shadows across beach & 1P hands |
| Concurrent UE5 FPS / VRAM (ON -> rollback) | 44.53 FPS / 6,609 MiB | **43.75 FPS / 6,708.9 MiB** (`43.98 FPS / 6,255.7 MiB` after rollback) |
| Shader-edit -> GPU -> 1080p byte-parity loop | ~184 s live / 112.3 s LTO | **`84–90 ms` hot (`render-dev.ts watch`), `0.84–1.04 s` cold (`render-dev.ts replay`)** |

Deterministic byte-level RGBA parity (`crates/ark-vk-renderer/src/parity.rs` against UE5 `island-ref.png`, Rayon `35.8 ms` at 1080p):
- `all`: `55.2%` (`SSIM=0.457`, `CIELAB ΔE=19.2`, `HF=1.47x`, `edge=0.379`, `con=0.93x`, `dLuma=+0.6`)
- `sky_clouds`: `76.1%` (`SSIM=0.847`, `ΔE=10.9`, `CLOSE_MATCH`)
- `obelisk`: `69.3%` (`SSIM=0.642`, `ΔE=10.6`, `CLOSE_MATCH`)
- `rocks_L`: `56.2%` (`SSIM=0.388`, `ΔE=18.8`, `dLuma=-1.5`)
- `hands_1p`: `53.1%` (`SSIM=0.552`, `ΔE=16.8`, `CLOSE_MATCH`)
- `beach_shadow`: `50.6%` (`SSIM=0.396`, `ΔE=20.3`, `con=0.98x`)
- `water`: `44.8%` (`SSIM=0.222`, `ΔE=21.0`, `HF=1.09x`, `dLuma=+2.0`)
- `trees_R`: `41.4%` (`SSIM=0.265`, `ΔE=25.8`, `dLuma=-8.4` — primary remaining gap: far Nanite canopy LODs + Lumen bounce)

Offline checks passed across all 146 tests: `ark-simd` (11), `ark-ue-bridge` (20, including VT v1/v2 Morton decoding, skeletal skinning, Chaos heightfields, PE64 verify), `ark-vk-renderer` (14, including `parity.rs` SSIM/HF/ΔE tests & 5-pass Vulkan render), `ark-renderer-host` (10, including `<1.5 ms` 607k/17k culling, behind-camera sun frustum, bone skinning, e2e GPU, zero-alloc CPU), and Windows client workspace (90 + 1 shipped-DLL loader test).

## Phase 2E proof on the RTX 3070 (Direct D3D12↔Vulkan SwapChain + Native Slate Cutover)

Opt-in `ASA_RUST_RENDERER=1` + `ASA_RUST_RENDERER_CUTOVER=1` (default OFF, instant `HotToggle` rollback) connects `crates/ark-swapchain-interop` to `ark-vk-renderer`, `ark-renderer-host`, `asa-client-loader`, and `asa-client-prof` so our 5-pass HDR Vulkan scene + Pass 6 ACES & native UE5 Slate HUD composite present directly onto `ArkAscended.exe`'s live `1920×1080` swapchain (`direct_swapchain_share=true`, shared `ID3D12Fence` timeline sync, **zero CPU staging readback**) while UE5's 3D renderer is skipped via `FRendererModule::PerFrameCleanupIfSkipRenderer` (`0x04028230`). See [`docs/PHASE2E_SWAPCHAIN_INTEROP.md`](PHASE2E_SWAPCHAIN_INTEROP.md) for full architecture and telemetry.

Live hidden RTX 3070 `TheIsland_WP` OFF → ON (`FullCutoverWithSlate`) → Rollback proof (`.runs/renderer/island-qMqUNg`, `0` visible desktop windows, `exitCode: 0`, `forcedExit: false`, `versionDllPresent: false`):

| Metric | Stock UE5 OFF (Win 10–12) | Rust Vulkan Cutover ON (Win 15–17 steady) | Live Rollback OFF (Win 19) |
| --- | ---: | ---: | ---: |
| Live FPS (`1920×1080`) | **30.43–33.84** (mean **32.43**) | **102.71–113.05** (mean **108.44**, **3.34×**) | **25.30** (RDG re-warm) |
| 1% Low FPS | **19.22–27.81** (mean **23.80**) | **45.94–57.66** (mean **50.96**, **2.14×**) | **2.13** (transition) |
| GT / RT / RHI (`ms`) | 9.84–14.75 / 5.62–8.56 / 4.75–6.59 | **7.49–7.97 / 0.90–0.98 / 1.10–1.18** | 10.37 / 29.32 / 11.20 |
| UE5 D3D12 GPU / Rust Vulkan GPU | 25.77–28.27 ms / — | **0.737 ms** (Slate-only) / **3.195–3.199 ms** | 28.78 ms / — |
| VRAM (`vram_local_mb`) | 6,418–6,709 MiB | **3,716.7 MiB** (**−2.70 GB** steady) | 6,518.1 MiB |
| UE5 3D skipped / fallbacks | 0 / 0 | **2,145 / 2,145** (`dlss_passes=0`, **0 fallbacks**) | resumed (`dlss=129`) |

*(Uncontended steady soak `.runs/renderer/island-uacdxd` hit **125.94–129.02 FPS**, **80.19–92.58 FPS** 1% low, **6.72–6.80 ms** GT, **0.62 ms** UE5 Slate GPU, **3.35–3.38 ms** Rust Vulkan GPU, and **3,308–3,977 MiB** VRAM across **21,134** frames with `0` fallbacks.)*

All **161 tests** passed (`--release`, `-D warnings`, `0` warnings): `ark-swapchain-interop` (9 offline + 1 RTX 3070 5-resize roundtrip), `ark-simd` (11), `ark-ue-bridge` (20), `ark-vk-renderer` (15, incl. RTX 3070 Pass 6 interop composite), `ark-renderer-host` (12, incl. C-ABI interop + `ark_host_update_camera`), and `client/` workspace (92 + 1 shipped-DLL dynamic loader test). Remaining gaps before default-on: dedicated `R8G8B8A8_UNORM` Slate offscreen RT override to restore translucent dark hotbar slot boxes/menus on `R10G10B10A2_UNORM` swapchains, Track A/B 3D visual parity, and interactive menu/alt-tab resize soak validation.

## Track 9: Unified 8-Pillar Build, Live RTX 3070 Cutover Proof & First-Contact Root-Cause Fixes

Following the 8-track merge (`83c3142`), we unified `ark-renderer-host`'s landscape weightmap/clutter caching, fixed the debug integer-overflow in `clouds.rs` (`periodic_perlin2_fbm`) plus Linux `-D warnings` dead-code issues in `ark-swapchain-interop` and `asa-client-loader`, added direct PNG-pair parity + 3-panel `ΔE` contact-sheet support (`--pair`) to `ark_vk_replay`, and ran a live hidden RTX 3070 cutover proof (`TheIsland_WP`, `1920×1080`, `.runs/renderer/island-rYESx4`, `0` visible windows on `Default`, `exitCode: 0`, `forcedExit: false`, `versionDllPresent: false`).

### Live First-Contact 8-Pillar Telemetry (`.runs/renderer/island-rYESx4`)

| Pillar | Live First-Contact Measurement | Status |
| --- | --- | --- |
| Nanite cluster decoder | `meshes=0`, `clusters=0`, `tris=0`, `fallback=0`, `root_pages=0`, `streamable_pages=0` | Root-caused via `0x0349E6B8..0x0349E70C` disasm: UE5 `Nanite::FStreamingManager::Add` frees `RootData` & `HierarchyNodes` on CPU immediately after GPU upload! |
| Universal PBR bridge + 1024px maps | `universal_mats=194`, `albedo=334`, `normal=291`, `orm=160`, `emissive=3`, `vt_decoded=168` | Active live (`471` cached GPU textures, `675` cached meshes) |
| Landscape weightmaps & clutter | `weightmap_real=108` (`synth=0`), `clutter_batches=87`, `clutter_cached=24,718,462`, `clutter_drawn=39,762` | All `108/108` real UE5 weightmaps extracted; uncapped `70 × 4,096` per-variety clutter caused `upload=67.8 s`, `cull=39.0 ms`, `gpu=27.9 ms` |
| 3D Volumetric Clouds (Pass 3B) | `pass3b_active=true` | Active live (`sky_clouds` `73.1%` parity, `SSIM=0.784`, `CLOSE_MATCH`) |
| Dedicated `R8G8B8A8_UNORM` Slate RT | `path=DedicatedRgba8Redirect`, `slate_dxgi_format=28` (8-bit alpha), `seeded_rtvs=3`, `redirect_hits=850`, `fallback_events=0`, `cutover_frames=424`, `skip_cleanup_acks=424` | Active live with `0` fallbacks; `blend_mode=2` (`clear_alpha=0.0`) zeroed UE5 Slate's `(BF_Zero, BF_InverseSourceAlpha)` transmittance and hid dark hotbar boxes |

### First-Contact Regional Parity (`.runs/renderer/island-rYESx4/renderer-cutover-on.png` vs `renderer-off.png`, `diff-contact-sheet.png`)

| Region | Score | SSIM | CIELAB `ΔE` | HFx | Edge Corr | ContrastX | `dLuma` | Diagnosis |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `all` | `54.1%` | `0.411` | `18.4` | `1.53x` | `0.392` | `1.02x` | `+0.2` | `STRUCTURAL_DRIFT` |
| `sky_clouds` | `73.1%` | `0.784` | `12.3` | `1.49x` | `0.540` | `1.01x` | `-2.9` | `CLOSE_MATCH` |
| `obelisk` | `60.8%` | `0.571` | `16.7` | `1.70x` | `0.580` | `1.14x` | `-21.4` | `NOISY_OR_OVERSHARPENED` |
| `hands_1p` | `57.1%` | `0.417` | `14.3` | `0.87x` | `0.278` | `1.31x` | `-12.9` | `STRUCTURAL_DRIFT` |
| `rocks_L` | `56.9%` | `0.405` | `21.4` | `1.15x` | `0.411` | `1.00x` | `-6.4` | `STRUCTURAL_DRIFT` |
| `beach_shadow` | `46.7%` | `0.332` | `19.6` | `0.79x` | `0.049` | `1.28x` | `+12.6` | `MISALIGNED_OR_MISSING_GEO` |
| `water` | `44.0%` | `0.224` | `16.2` | `1.61x` | `0.133` | `1.06x` | `-1.6` | `MISALIGNED_OR_MISSING_GEO` |
| `trees_R` | `42.9%` | `0.258` | `22.8` | `1.77x` | `0.323` | `1.05x` | `+2.7` | `COLOR_OR_LIGHTING_MISMATCH` |

### First-Contact Root-Cause Fixes Landed & Verified Offline

1. **Nanite CPU Retention (`client/crates/asa-client-prof/src/renderer.rs`, `crates/ark-ue-bridge/src/live_mesh/nanite.rs`):** Added 4 binary-verified patches to `RETAIN_MESH_CPU` (`0x0349E6C0`, `0x0349E6C8`, `0x0349E6E6`, `0x0349E6EE` in `Nanite::FStreamingManager::Add`, verified byte-for-byte against `ArkAscended.exe` `98.15`) so `RootData` & `HierarchyNodes` remain CPU-resident, and relaxed `NaniteResourcesMeta::has_nanite_data()` so `StreamablePages` / registered resources decode even when `RootData` is released.
2. **Slate `R8G8B8A8_UNORM` Dark Hotbar Boxes (`client/crates/asa-client-prof/src/cutover.rs`):** Changed `DedicatedRgba8Redirect` default policy from `blend_mode=2` (`clear_alpha=0.0`) to `blend_mode=3` (`clear_alpha=1.0`), matching UE5 Slate's D3D12 `(BF_Zero, BF_InverseSourceAlpha)` transmittance blend with full 8-bit (`256`-level) alpha precision.
3. **Landscape Clutter Budget (`crates/ark-ue-bridge/src/live_mesh/landscape.rs`, `crates/ark-renderer-host/src/live/mod.rs`):** Capped scatter grid to `128×128`, deduplicated `ULandscapeGrassType` varieties by `(mesh_ptr, weight_mask)`, and bounded total per-tile clutter to `MAX_CLUTTER_PER_TILE = 1,536` (`<= 65 m` cull distance) to bring cached clutter from `24.7M` down to `~100K` (`<2 s` upload, `<1.5 ms` cull).
4. **Universal PBR Visual Parity (`crates/ark-vk-renderer/src/live.wgsl`):** Guarded triplanar world scale against `0.01` cm-scale double-division on meter-scale positions, ported calibrated sandstone micro-relief & crevice AO onto untextured/flat rough boulders, added warm beach/sky ambient bounce fill for `is_1p_mesh` hands, warmed sunlit palm foliage SSS, and increased elevated distant atmospheric mist over the Obelisk.

*(Note: All offline regression tests passed across all crates with `-D warnings` and `0` warnings; the post-fix RTX 3070 release rebuild + second live hidden cutover re-proof run is queued for when Jon's PC exits Marathon gaming mode.)*
