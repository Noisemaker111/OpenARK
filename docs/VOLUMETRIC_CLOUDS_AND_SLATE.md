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
