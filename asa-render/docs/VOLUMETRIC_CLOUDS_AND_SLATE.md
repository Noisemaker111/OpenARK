# Track 5 — 3D Raymarched Volumetric Clouds & Dedicated `R8G8B8A8_UNORM` Slate Offscreen RT

This document specifies the design, GPU bindings, binary-verified D3D12/UE5 hooks, and offline verification for Track 5 in `asa-render`, resolving two visual-parity defects against native UE 5.8.3:

1. **Flat 2D painted sky clouds** -> replaced by **real 3D raymarched volumetric clouds** with planet curvature (`R = 6,371 km`), Reversed-Z scene depth wrapping around landmarks (Obelisks/peaks), Beer-Powder multiple scattering, dual-lobe Henyey-Greenstein silver lining, depth-gated aerial perspective, and reusable ground cloud shadow transmittance.
2. **Missing translucent dark hotbar/menu boxes in native Slate HUD compositing** -> caused by ASA's `DXGI_FORMAT_R10G10B10A2_UNORM` swapchain having only **2-bit alpha** (`0.0, 0.33, 0.67, 1.0`); fixed by redirecting UE5 Slate's `OMSetRenderTargets` onto a dedicated **`DXGI_FORMAT_R8G8B8A8_UNORM`** (`ALLOW_RENDER_TARGET | ALLOW_SIMULTANEOUS_ACCESS`, shared NT handle) offscreen RT cleared to `(0.0, 0.0, 0.0, 0.0)` with full 8-bit alpha (`CW_RGBA`) and zero-`CopyResource` Vulkan handoff.

---

## Part A — Real 3D Raymarched Volumetric Clouds

Files:
- `crates/ark-vk-renderer/src/live/clouds.rs` (pure-Rust deterministic tileable LUT generator, `VolumetricCloudUniforms`, `CloudGpuResources`, offline + `wgpu::naga` validation tests)
- `crates/ark-vk-renderer/src/live/volumetric_clouds.wgsl` (self-contained WGSL shader module)

### 1. Procedural Tileable Lookup Tables (CPU-Generated Once at Startup)

| Asset | Dimensions | Format | Size | Channels & Purpose |
| --- | --- | --- | --- | --- |
| Base Shape 3D | `64 x 64 x 64` | `RGBA8` (`Rgba8Unorm`) | `1,048,576 B` (`1.0 MiB`) | `R`: 4-octave periodic 3D Perlin-Worley FBM (cumulus silhouette); `G`: inverted Worley (`4/8/16`); `B`: inverted Worley (`8/16/32`); `A`: inverted Worley (`16/32`) |
| Detail Erosion 3D | `32 x 32 x 32` | `RGB8` (expanded to `Rgba8Unorm` for GPU) | `98,304 B` RGB8 (`131,072 B` RGBA8) | `R/G/B`: high-frequency periodic 3D inverted Worley (`4/8/16`) carving wispy bottoms and cauliflower tops |
| Weather Map 2D | `256 x 256` | `RGBA8` (`Rgba8Unorm`) | `262,144 B` (`256 KiB`) | `R`: macro cumulus coverage; `G`: cloud type/anvil height (`0` stratus, `0.5` cumulus, `1` anvil); `B`: rain/precipitation absorption; `A`: altitude/shear modulation |
| Blue-Noise Jitter LUT | `64 x 64` | `R8` (`R8Unorm`) | `4,096 B` (`4 KiB`) | Periodic Ulichney void-and-cluster blue noise (`sigma = 1.5`) for spatio-temporal golden-ratio raymarch step dithering |

All four LUTs are deterministic (verified via 64-bit FNV-1a checksums), strictly periodic across all tile boundaries (`Repeat` sampler produces zero seams), and validated offline for full value range, non-degenerate histograms, and blue-noise high-pass spectrum (`4x4` block variance `< 35%` of white noise).

### 2. `VolumetricCloudUniforms` Layout (`#[repr(C)]`, 192 Bytes, std140)

| Byte Offset | WGSL / Rust Field | Contents |
| --- | --- | --- |
| `0..64` | `inv_view_proj: mat4x4f` | Camera-relative Z-up cm inverse view-projection (matching `live.wgsl`) |
| `64..80` | `camera_pos_planet_radius: vec4f` | `[cam_world_x_m, cam_world_y_m, cam_world_z_m, 6_371_000.0]` |
| `80..96` | `sun_dir_intensity: vec4f` | `[sun_dir.x, sun_dir.y, sun_dir.z (unit, toward sun), sun_intensity]` |
| `96..112` | `sun_color_coverage: vec4f` | `[sun_r, sun_g, sun_b, global_coverage (0..1)]` |
| `112..128` | `sky_zenith_bottom_m: vec4f` | `[zenith_r, zenith_g, zenith_b, cloud_bottom_m (default 1200 m)]` |
| `128..144` | `sky_horizon_top_m: vec4f` | `[horizon_r, horizon_g, horizon_b, cloud_top_m (default 4200 m)]` |
| `144..160` | `wind_offset_time: vec4f` | `[wind_x_m, wind_y_m, wind_z_m, time_seconds]` |
| `160..176` | `screen_res_frame_aerial: vec4f` | `[width, height, temporal_frame_index & 63, aerial_perspective_density]` |
| `176..192` | `cloud_params: vec4f` | `[density_scale, detail_erosion_strength, silver_lining_intensity, ambient_bounce_strength]` |

### 3. WGSL Bindings (`@group(0)`) & Entry Points

| Binding | WGSL Declaration | Texture / Resource |
| --- | --- | --- |
| `@binding(0)` | `var<uniform> cloud: VolumetricCloudUniforms;` | `192 B` uniform buffer |
| `@binding(1)` | `var cloud_shape_tex: texture_3d<f32>;` | `64^3` `Rgba8Unorm` |
| `@binding(2)` | `var cloud_detail_tex: texture_3d<f32>;` | `32^3` `Rgba8Unorm` |
| `@binding(3)` | `var cloud_weather_tex: texture_2d<f32>;` | `256^2` `Rgba8Unorm` |
| `@binding(4)` | `var cloud_blue_noise_tex: texture_2d<f32>;` | `64^2` `R8Unorm` (`textureLoad`, non-filtering) |
| `@binding(5)` | `var cloud_linear_sampler: sampler;` | `Linear` + `Repeat` (U/V/W) |
| `@binding(6)` | `var scene_depth_tex: texture_depth_2d;` | Reversed-Z scene depth copy (`depth_copy_view`) |

- **`vs_volumetric_clouds`**: Fullscreen triangle (`3` vertices, no vertex buffer).
- **`fs_volumetric_clouds`**:
  - **Cancellation-free `f32` spherical-shell intersection (`R = 6,371 km`)**: computes `c = (cam_alt - shell_alt) * (2R + cam_alt + shell_alt)` and rationalized point altitude `(2R*z + z^2 + horiz^2) / (sqrt((R+z)^2 + horiz^2) + R)`, avoiding `f32` catastrophic cancellation at planetary radii.
  - **Depth-bounded Obelisk / landmark wrap**: reconstructs camera-relative scene distance in meters from `scene_depth_tex` (`raw_depth > 1e-6`), clamping `t_end = min(shell_t.y, max_scene_dist_m)` and early-outing whenever foreground geometry is closer than `shell_t.x`.
  - **Adaptive 32–48 step primary raymarch**: golden-ratio spatio-temporal blue-noise jitter, `2x` coarse empty-space skipping (`sample_detail = false`), rewind to `1x` fine detail on first density hit, early-out at `transmittance < 0.012`.
  - **6-step sun optical-depth march**: 5 exponentially spaced near/mid taps + 1 distant self-shadow tap, 3-octave energy-conserving Beer-Powder multi-scattering sum + dual-lobe Henyey-Greenstein phase (`g_fwd = 0.78`, `g_back = -0.28`, crisp silver-lining crest `g = 0.90`) + warm tropical ground/ocean bounce + sky-dome ambient.
  - **Depth-gated aerial perspective**: blends transmittance-weighted mean cloud distance smoothly into Rayleigh/Mie tropical coastal haze.
  - **Output**: premultiplied HDR `vec4f(in_scattered_rgb, 1.0 - transmittance)` for blending over Pass 3 sky (`src_factor = One`, `dst_factor = OneMinusSrcAlpha`).
- **`sample_cloud_shadow_transmittance(world_pos_cm: vec3f, sun_dir: vec3f) -> f32`**: Reusable 2-tap volumetric cloud shadow transmittance helper (`[0.38, 1.0]`) for Pass 2 terrain, water, and foliage.

### 4. Wiring Into Track 1 (`live/mod.rs`, `live/passes.rs`, `live/pipelines.rs`)

`clouds.rs` and `volumetric_clouds.wgsl` are intentionally standalone to keep zero merge conflicts with Track 1. To wire them in:
1. Add `pub mod clouds;` to `crates/ark-vk-renderer/src/live/mod.rs`.
2. Call `CloudGpuResources::upload(&device, &queue, &VolumetricCloudAssets::generate())` once at backend creation and `create_bind_group(&device, &depth_copy_view)` on init/resize.
3. Build a render pipeline from `clouds::VOLUMETRIC_CLOUDS_WGSL` (`vs_volumetric_clouds` / `fs_volumetric_clouds`, `Rgba16Float` color target with premultiplied alpha blend `One / OneMinusSrcAlpha`, depth test disabled) and execute right after Pass 3 sky (before Pass 4 water).

---

## Part B — Dedicated `R8G8B8A8_UNORM` Slate Offscreen RT

File: `client/crates/asa-client-prof/src/cutover.rs`

### 1. Root Cause of Missing Translucent HUD Boxes

ASA's DXGI flip-model swapchain uses **`DXGI_FORMAT_R10G10B10A2_UNORM`** (`DXGI_FORMAT = 24`), which allocates only **2 bits to alpha** (`0.0, 0.333, 0.667, 1.0`). When Phase 2E previously captured native UE5 Slate by letting Slate render into the swapchain backbuffer and copying it to a matching `R10G10B10A2_UNORM` shared texture, translucent dark hotbar/inventory/menu panels (`alpha ~ 0.45..0.75`) lost their alpha precision and vanished or snapped harshly during Vulkan Pass 6 compositing.

### 2. Binary-Verified RVAs, Offsets & COM Vtable Slots (`ArkAscended.exe`, `98.15`, TS `0x8B49AECB`)

All RVAs and offsets were disassembled with `asatool` and are verified byte-for-byte against `ArkAscended.exe` in `cutover::tests::present_checked_and_slate_d3d12_rvas_match_installed_arkascended_exe`:

| Symbol / Site | RVA | Verified Bytes / Offset | Role |
| --- | --- | --- | --- |
| `FD3D12Viewport::PresentChecked` | `0x0499_A9A0` | `40 53 57 48 83 EC 58 48 8B 59 10 48 8B F9` | Initial viewport/swapchain/queue discovery |
| `FSlateRHIRenderer::DrawWindows_Private` | `0x039D_A020` | `48 89 5C 24 18 55 56 57 41 54 41 55 41 56 41 57` | GameThread Slate draw counter (`SLATE_DRAW_COUNT`) |
| `FSlateRHIRenderer::DrawWindow_RenderThread` | `0x039D_8B30` | `48 8B C4 55 53 56 57 41 54 41 55 41 56 41 57 48` | Registers `SlateOutputTexture` into RDG & calls `DrawElements` (`0x039E_1560`) |
| `FD3D12Viewport::GetSwapChainSurface` | `0x0499_8B20` | `BackBuffer%d` creation via `0x0496_1B20` | Allocates `FD3D12Texture` + `FD3D12RenderTargetView` for each swapchain slot |
| `FD3D12Viewport::Resize` | `0x0499_9A0A` | `BackBuffers` inline `+0xC8`, heap `+0xF8`, count `+0xC4`, stride `0x10` | Populates `FD3D12Viewport::BackBuffers[0..N]` |
| `FD3D12RenderTargetView::UpdateDescriptor` | `0x0499_8AA0` | `40 53 48 83 EC 20 48 8B 41 08 48 8B D9` -> `call [rax+0xA0]` at `0x0499_8AC8` | Calls `ID3D12Device::CreateRenderTargetView` (slot **20**) into `[rtv+0x38]` |
| `FD3D12StateCache::ApplyState` | `0x0497_C36F` | `FF 90 70 01 00 00` at `0x0497_C9DA` & `0x0497_CA2B` | Calls `ID3D12GraphicsCommandList::OMSetRenderTargets` (slot **46**) |

Struct offsets verified from `0x0499_9A0A`, `0x0496_1C14`, `0x0499_8AA0`, and `0x0497_C930`:
- `FD3D12Viewport + 0xC4`: `NumBackBuffers` (`u32`)
- `FD3D12Viewport + 0xC8` / `+0xF8`: `BackBuffers` `TArray<TInlineAllocator<3>>` (`stride = 0x10`, `+0x00 = FD3D12Texture*`)
- `FD3D12Texture + 0x198` / `+0x1A8`: `RenderTargetViews` `TArray<TInlineAllocator<1>>` (`+0x00 = FD3D12RenderTargetView*`)
- `FD3D12RenderTargetView + 0x38`: `D3D12_CPU_DESCRIPTOR_HANDLE` (`OfflineCpuHandle`)

COM vtable hooks installed on the live `ID3D12Device` / `CGraphicsCommandList` vtables:
- `ID3D12Device::CreateRenderTargetView` (slot **20**, `+0xA0`): tracks any post-resize backbuffer RTV descriptor handle whenever `pResource` matches `SwapChain->GetBuffer(0..N)`.
- `ID3D12GraphicsCommandList::OMSetRenderTargets` (slot **46**, `+0x170`): lock-free hot-path redirect swapping slot 0 to our dedicated `R8G8B8A8_UNORM` RTV whenever `SLATE_REDIRECT_ARMED` is true and slot 0 targets a tracked swapchain backbuffer RTV.
- `ID3D12GraphicsCommandList::ClearRenderTargetView` (slot **48**, `+0x180`): redirects any UE5 backbuffer clear while armed onto our dedicated `R8G8B8A8_UNORM` RTV (skipping our own internal command list pointer).

### 3. Dedicated `R8G8B8A8_UNORM` Lifecycle, Resize & Fail-Closed Safety

1. **Allocation (`build_and_configure_exports`)**:
   - Allocates a dedicated shared `DXGI_FORMAT_R8G8B8A8_UNORM` texture (`D3D12_HEAP_FLAG_SHARED`, `D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS`) via `create_shared_slate_overlay` and exports its NT handle to `ark-vk-renderer` (`slate_dxgi_format = 28`, 8-bit alpha `CW_RGBA`).
   - Creates a private 1-slot `D3D12_DESCRIPTOR_HEAP_TYPE_RTV` + explicit `DXGI_FORMAT_R8G8B8A8_UNORM` RTV and lightweight 4-slot ring command recorder (`DedicatedSlateRt`).
   - Seeds the initial backbuffer RTV registry directly from `FD3D12Viewport::BackBuffers[0..N]` so redirect works on Frame 1 even though UE5 created its initial RTVs prior to `PresentChecked`.
2. **Per-Frame Clear & Zero-Copy Vulkan Handoff (`detour_dxgi_present`)**:
   - Post-`Present`: transitions dedicated `R8G8B8A8_UNORM` RT `COMMON -> RENDER_TARGET`, clears to `(0.0, 0.0, 0.0, 0.0)` (or `alpha = 1.0` if `ASA_SLATE_BLEND_MODE=3`), leaves it in `RENDER_TARGET` state, and arms `SLATE_REDIRECT_ARMED = true`.
   - During frame: UE5 skips 3D (`PerFrameCleanupIfSkipRenderer`) and Slate renders directly into the `R8G8B8A8_UNORM` RT with full 8-bit alpha (`0..255`).
   - Pre-`Present`: disarms `SLATE_REDIRECT_ARMED`, transitions `RENDER_TARGET -> COMMON`, and signals the shared timeline fence `d3d_to_vk` — **zero `CopyResource` overhead**!
3. **Resize & Teardown (`detour_dxgi_resize_buffers` / `detach`)**:
   - Disarms redirect, clears tracked backbuffer resource/RTV tables, drains GPU queues (`DedicatedSlateRt::drain` + `D3d12PresentCopier::drain`), drops all COM objects and NT handles via RAII BEFORE DXGI resizes, then re-allocates & re-seeds after resize completes.
   - `detach()` restores all patched COM vtable slots (`CreateRenderTargetView`, `OMSetRenderTargets`, `ClearRenderTargetView`, `Present`, `ResizeBuffers`) and drains before releasing COM handles (`0` leaks).
4. **Fail-Closed Fallback**:
   - Opt-out via `ASA_SLATE_RGBA8_REDIRECT=0` or blend override via `ASA_SLATE_BLEND_MODE=0..3`.
   - Automatically falls back to `BackbufferCopyFallback` (matching swapchain format) if D3D12 vtable hooking fails, if `0` backbuffer RTV handles can be seeded, if `DedicatedSlateRt::new` fails, or if `>= 4` consecutive active Slate frames register `0` `OMSetRenderTargets` redirect hits.

---

## Part C — Root Cause of Missing Hotbar Boxes & 3D-Before-Slate Direct Backbuffer Compositing

### 1. Binary-Verified Root Cause (`ArkAscended.exe`, `98.15`, BuildID `26821536`, TS `0x8B49AECB`)

Live cutover captures (`.runs/renderer/island-bQY4z7` with `blend_mode=3` and `.runs/renderer/island-rYESx4` with `blend_mode=2`) revealed two distinct UE 5.8.3 blend-state facts that make offscreen Slate alpha re-compositing inherently non-1:1:

1. **`r.PostProcessing.PropagateAlpha` (`0x011C_F4B0`, `.data` `0x0DDC_9FB8`) is unrelated to Slate/Canvas**: all 32 xrefs in `ArkAscended.exe` are 3D post-processing/TSR/DLSS passes (`0` xrefs from Slate or `FCanvas`).
2. **Slate `DrawElements` writes coverage alpha `(BF_One, BF_InverseSourceAlpha)`, NOT transmittance `(BF_Zero, BF_InverseSourceAlpha)`**:
   - `FSlateRHIRenderingPolicy::DrawElements` (`0x039E_1560`, blend selector `0x039E_2671..0x039E_2698`, execute `0x039F_BFF0`) binds static blend states:
     - `0x0DA7_1D28` (default translucent, `InitRHI` `0x02BB_2A00`, bytes at `0x02BB_2AA8..0x02BB_2AB5`): Color `(BO_Add, BF_SourceAlpha, BF_InverseSourceAlpha)`, **Alpha `(BO_Add, BF_One, BF_InverseSourceAlpha)`**, Mask `CW_RGBA (0x0F)`.
     - `0x0DA7_1CF8` (`PreMultipliedAlpha`, `InitRHI` `0x02BB_2D00`, `0x02BB_2DA8..0x02BB_2DB5`): Color `(BO_Add, BF_One, BF_InverseSourceAlpha)`, **Alpha `(BO_Add, BF_One, BF_InverseSourceAlpha)`**, Mask `CW_RGBA (0x0F)`.
     - `0x0DAC_1B10` (`BLEND_Modulate`, selector `0x039D_FA40`, `InitRHI` `0x039F_CE90`): Color `(BO_Add, BF_Zero, BF_SourceColor)`, Alpha `(BO_Add, BF_One, BF_Zero)`, Mask **`CW_RGB (0x07)`**.
   - Verified via `TranslateBlendFactor` (`0x0491_8640`) & `FD3D12DynamicRHI::RHICreateBlendState` (`0x0497_9520`): clearing the dedicated RT to `[0, 0, 0, 1]` under `blend_mode=3` produces `out.a = src.a * 1 + 1.0 * (1 - src.a) == 1.0` identically, causing `fs_post_composite` to miss `sa < 0.996` and fall into the opaque `max_rgb > 0.001` fallback.
3. **`FCanvas` / `AHUD::DrawHUD` SDR translucent draws (hotbar backing boxes + 6 right status icons) disable alpha writes completely (`CW_RGB`)**:
   - `FBatchedElements::PrepareShaders` (`0x02B9_78C0`, jump table `0x02B9_7A64`) binds `0x0DA7_1CB0` (`InitRHI` `0x02BB_3180`, bytes at `0x02BB_3228..0x02BB_3235`) for `SE_BLEND_Translucent (2, 7, 8, 12)` whenever SDR (`0x0DDB_E92C == 0`): Color `(BO_Add, BF_SourceAlpha, BF_InverseSourceAlpha)`, **Alpha `(BO_Add, BF_Zero, BF_One)`**, Mask **`CW_RGB (0x07)`**.
   - `FCanvasTileRendererItem::DrawTileMesh` (`0x03FA_1583`) likewise gates `0x0DAC_4018` (`CW_RGBA`, `BF_InverseDestAlpha / BF_One`) behind `IsHDREnabled() && r.HDR.UI.CompositeMode != 0`.
   - Even with `[0, 0, 0, 0]` clear (`blend_mode=2`), any dark translucent `FCanvas` box (`rgb ≈ 0`, `CW_RGB` leaving `dst.a == 0.0`) leaves `[0, 0, 0, 0]` on an offscreen RT and vanishes completely!
4. **D3D12 PSO creation path**: UE 5.8.3 loads PSOs via `ID3D12PipelineLibrary1::LoadPipeline` (`[rax+0x68]` at `0x049A_9E2E`) and `ID3D12Device2::CreatePipelineState` (`[rax+0x178]` slot 47 at `0x049A_9E4F` in `0x049A_97E0`), not `CreateGraphicsPipelineState`.

### 2. Primary Architecture: 3D-Before-Slate Direct Backbuffer Compositing (`SlateCapturePath::DirectBackbufferBeforeSlate`)

Instead of fighting offscreen alpha reconstruction, Phase 2E now renders our Rust Vulkan 3D scene **directly into the live DXGI swapchain backbuffer BEFORE UE5's unmodified Slate + `FCanvas` pass draws on top** (default ON when `ASA_RUST_RENDERER_CUTOVER=1`; opt-out via `ASA_SLATE_DIRECT_BACKBUFFER=0`).

This guarantees **100% mathematically 1:1** compositing by construction for every UI primitive — dark translucent hotbar slot boxes, right-hand status icons, fonts, inventory, Escape menu, `SBackgroundBlur`, `BLEND_Modulate`, and Workshop mod UIs — with **zero per-frame Slate clears, zero Slate `CopyResource`, and zero Slate composite shader work**.

### 3. Binary-Verified UE5 Threading, Clear Behavior & D3D12 Submission Timeline

Verified in `ArkAscended.exe` (`98.15`, TS `0x8B49AECB`):

| Site | RVA | Verified Bytes / Behavior |
| --- | --- | --- |
| `FSlateRHIRenderer::DrawWindows_Private` | `0x039D_A020` | GameThread entry; enqueues `SlateDrawWindowsCommand` to RenderThread |
| `FSlateRHIRenderer::DrawWindow_RenderThread` | `0x039D_8B30` | `[rsp+64h]` (`bClear`, set at `0x039D_8CF3..0x039D_8D0B` / `0x039D_8E11`) drives `LoadAction` at `0x039D_9126..0x039D_9144`: `0 -> ELoad (1)` (normal 3D SDR viewport does not clear), `1 -> EClear (2)` (issues `ClearRenderTargetView`) |
| `FD3D12DynamicRHI::ProcessSubmissionQueue` | `0x0497_EFF0` | Single dedicated D3D12 Submission Thread pops `FD3D12Payload`s in strict FIFO order, calls `SubmitCommandLists` (`0x0497_FAC0`), then calls `FD3D12Viewport::PresentChecked` (`0x0499_A9A0` at `0x0497_F848`) and advances `BackBufferIndex` (`+0x120`) |
| `D3D12Submission::SubmitCommandLists` | `0x0498_01CE` | `FF 50 50` — `call qword ptr [rax+50h]` (`ID3D12CommandQueue::ExecuteCommandLists`, slot **10**) |
| `FD3D12ResidencyManager::ExecuteCommandLists` | `0x0498_ED12` | `FF 50 50` — `call qword ptr [rax+50h]` (`ID3D12CommandQueue::ExecuteCommandLists`, slot **10**) |
| `D3D12RHI` render-target clear sites | `0x0494_5BEF`, `0x0496_81CA` | `FF 90 80 01 00 00` — `call qword ptr [rax+180h]` (`ID3D12GraphicsCommandList::ClearRenderTargetView`, slot **48**) |

### 4. Exact Per-Frame Synchronization (Zero GameThread/SubmissionThread Races)

Because UE5's GameThread (`DrawWindows_Private`) can run up to 1 frame ahead of `Present` (`r.OneFrameThreadLag = 1`), injecting Vulkan 3D on the **D3D12 Submission Thread** inside `ID3D12CommandQueue::ExecuteCommandLists` (vtable slot **10**, filtered strictly to UE5's main Direct queue `dev0 + 0xB50` and guarded by thread-local `InternalQueueSubmitGuard`) eliminates all cross-thread swapchain index and command-queue races:

1. **Epoch Setup (`build_and_configure_exports`)**:
   - Allocates a matching `R8G8B8A8_UNORM` shared Slate texture, clears it **once** to `[0, 0, 0, 0]` in `D3D12_RESOURCE_STATE_COMMON`, and configures `ark_renderer_host` with `slate_blend_mode = 1` so Pass 6 `fs_post_composite` outputs `vec4f(scene_col, 1.0)` (100% pure 3D RGB) with zero shader/ABI changes.
   - Seeds `TRACKED_BB_RESOURCES` and `TRACKED_BB_RTVS` from `FD3D12Viewport::BackBuffers[0..N]` and hooks `ID3D12CommandQueue::ExecuteCommandLists` (slot 10), `ID3D12Device::CreateRenderTargetView` (slot 20), and `ID3D12GraphicsCommandList::ClearRenderTargetView` (slot 48).
2. **Post-`Present` of Frame N-1 (Submission Thread)**:
   - Arms `DirectBackbufferPhase::WaitingForFirstSubmit`, `DIRECT_3D_BEFORE_SLATE_NEEDED = true`, `SUPPRESS_BACKBUFFER_CLEAR = true` (kept continuously armed across active cutover frames so RenderThread recording Frame N's command list cannot race with Frame N-1's `Present`), and `BACKBUFFER_CLEARED_FOR_SLATE = true`.
3. **Frame N GameThread & RenderThread**:
   - `BeginRenderingViewFamily` submits Frame N's live world snapshot and skips UE5's 3D pass via `PerFrameCleanupIfSkipRenderer`.
   - `DrawWindows_Private` -> `DrawWindow_RenderThread` records UE5's unmodified Slate + `FCanvas` D3D12 command lists targeting the real swapchain backbuffer.
   - `detour_cmdlist_clear_rtv` suppresses **only** UE5 `ClearRenderTargetView` calls targeting a tracked swapchain backbuffer RTV (`TRACKED_BB_RTVS`), leaving all intermediate/blur/widget RTVs untouched.
4. **Frame N First Direct-Queue `ExecuteCommandLists` (Submission Thread)**:
   - Atomically claims `DIRECT_3D_BEFORE_SLATE_NEEDED` (`true -> false`; all subsequent `ExecuteCommandLists` in Frame N pass straight through).
   - Queries `bb_idx = SwapChain->GetCurrentBackBufferIndex()`, signals `shared_fence = d3d_to_vk` on `bound.queue`, invokes `host.render_interop_frame(bb_idx, d3d_to_vk, vk_to_d3d)`, then runs `copier.wait_and_copy_composite_to_backbuffer(&bound.queue, ..., vk_to_d3d, direct_share)` which GPU-waits on `vk_to_d3d` and leaves `bb_res` in `D3D12_RESOURCE_STATE_PRESENT` (`0` / `COMMON`).
   - Forwards UE5's unmodified Slate + `FCanvas` command lists to `orig(ExecuteCommandLists)` on the exact same queue; strict D3D12 GPU FIFO order executes Vulkan 3D -> copyback -> UE5 Slate + `FCanvas` directly onto `bb_res` (`PRESENT -> RENDER_TARGET -> PRESENT`).
5. **Frame N `IDXGISwapChain3::Present` (Submission Thread)**:
   - Sees `DirectPrePresentAction::PresentSlateCompositedBackbuffer` and **does not overwrite the backbuffer** — records `ark_interop_begin_present` / `ark_interop_complete_present(OK)` and calls `orig(Present)` cleanly!
   - If a frame had `0` UE5 direct-queue submits (`Render3dFallbackBeforePresent`), renders Vulkan 3D right before `orig(Present)` as a fail-safe.
6. **Clean Rollback, Resize & Teardown**:
   - `HotToggle -> StockUe` (`set_cutover_desired(false)`), `ResizeBuffers`, any interop/render error, or `detach()` immediately disarms `DIRECT_3D_BEFORE_SLATE_NEEDED` and `SUPPRESS_BACKBUFFER_CLEAR`, drains GPU queues under `InternalQueueSubmitGuard`, and restores every patched COM vtable slot (including `ID3D12CommandQueue::ExecuteCommandLists` slot 10) with zero leaks or residual side effects.
