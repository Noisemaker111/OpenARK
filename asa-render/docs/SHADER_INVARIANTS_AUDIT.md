# Shader & Color-Space Invariants Audit (`E008`) & Live UE5 Uniform Pipeline

Audit of the `ark-material-bridge` + `ark-vk-renderer` shading pipeline against UE `5.8.3` (`ArkAscended.exe`, ARK `98.15`, `TS=0x8B49AECB`) conventions and `ark-render-lint` `E006` / `E008` invariants.

## 1. DirectX `-Y` Normal Map Green Channel & TBN Handedness (`E008`)

### Verified Byte & Sign Chain
1. **CPU BC5 decode (`crates/ark-ue-bridge/src/live_mesh/material_vt.rs`):**
   - `decode_bc5_block` & `decode_bc5_normals_rgba8` unpack UE5 `TC_Normalmap` (`PF_BC5`) directly to linear `RGBA8` (`R = nx`, `G = ny_dx`, `B = reconstructed nz`, `A = 255`) without inverting the green channel.
   - This preserves native UE5 DirectX `-Y` normal-map encoding:
     - `R > 0.5` (`nx > 0`): normal tilts along `+U` (right in texture).
     - `G > 0.5` (`ny_dx > 0`): normal tilts along `+V` (down in top-left-origin DirectX/UE5 texture).
     - `G < 0.5` (`ny_dx < 0`): normal tilts along `-V` (up in texture — top edge of a raised pebble/cliff ledge).
2. **UE5 tangent basis (`Engine/Shaders/Private/Common.ush` & `LocalVertexFactory.ush`):**
   - `UnpackNormalMap` computes `NormalXY = TextureSample.rg * 2.0 - 1.0` with no green flip because UE5's `TangentY` (`B = cross(TangentZ, TangentX) * TangentZ.w`) already aligns with `+∂P/∂v` (down in texture space).
   - Therefore, on a vertical surface facing the camera (`N = -X` in UE5 left-handed Z-up where `Forward = +X`, `Right = +Y`, `Up = +Z`), `T = +Y` and `B = -Z`; a raised bump's top slope (`G < 0.5 => ny_dx < 0`) computes `B * ny_dx = (-Z) * (negative) = +Z` (up toward the sun).

### Bugs Found & Fixed (`crates/ark-material-bridge/src/universal_pbr.wgsl`)
- **Bug 1 — Missing `sign(det)` & uneven UV scaling in `compute_cotangent_frame_from_derivs`:**
  - Previously, `t = dp2perp * duv1.x + dp1perp * duv2.x` and `b = dp2perp * duv1.y + dp1perp * duv2.y` omitted `det_sign = select(1.0, -1.0, dot(dp1, dp2perp) < 0.0)`. Whenever `det < 0` (right-handed camera frames, negative-scale/mirrored UE5 instances, or flipped two-sided backfaces), **both `T` and `B` were negated**, inverting crevice lighting.
  - Previously, both axes were scaled by `inverseSqrt(max(dot(t, t), dot(b, b)))`, which crushed normal relief along the shorter axis on stretched UVs (e.g., 10:1 cliff/bark mapping).
  - **Fix:** Multiply `t_raw` and `b_raw` by `det_sign` so `T = +∇_S u` and `B = +∇_S v` unconditionally across all coordinate handednesses, and normalize `T` and `B` independently.
- **Bug 2 — Upside-down cliff triplanar UVs & inverted DirectX `-Y` vertical normal sign (`sample_triplanar_rgba` & `sample_triplanar_normal_world`):**
  - Previously, `uv_x = world_pos.yz * scale` and `uv_y = world_pos.xz * scale` mapped `V = +Z` (hanging top-left-origin UE5 textures upside down on vertical cliffs) and added `+tx.y` / `+ty.y` to `n_world.z`.
  - **Fix:** Map vertical cliff V to `-world_pos.z` (`uv_x = vec2(world_pos.y, -world_pos.z) * scale`, `uv_y = vec2(world_pos.x, -world_pos.z) * scale`) so textures are right-side-up (`∂P/∂v = -Z`), and apply `n_world.z - tx.y` / `n_world.z - ty.y` so DirectX `-Y` bump tops (`G < 0.5 => ty < 0`) tilt `+Z` (up toward the sun) on all four vertical cliff orientations (`±X`, `±Y`).
- **Bug 3 — Unclamped `strength` in `decode_tangent_normal`:**
  - Clamped `strength` to `[0.0, 4.0]` so negative or out-of-range material scalars can never invert or produce `NaN` normals.

### Offline Invariant Proof
- Locked in `ark_material_bridge::shader_eval::tests::e008_directx_minus_y_normal_and_tbn_handedness_never_invert_lighting` (verifying UE5 LH `det > 0`, RH `det < 0`, explicit UE5 vertex tangent parity `< 1e-4`, 10:1 stretched UVs, all 4 triplanar cliff faces `±X`/`±Y`, and negative strength clamping).

---

## 2. Linear vs sRGB GPU Texture Format Audit (`resources.rs` & `clouds.rs`)

| Resource / Channel Role | File | GPU `wgpu::TextureFormat` | Color Space | Status |
| --- | --- | --- | --- | --- |
| HDR Scene Render Target | `resources.rs` | `Rgba16Float` | Linear HDR | Verified |
| LDR Offscreen Output Target | `resources.rs` | `Rgba8UnormSrgb` | Hardware sRGB encode | Verified |
| Depth / Shadow Maps | `resources.rs` | `Depth32Float` | Linear Depth | Verified |
| Fallback White Albedo (`1x1`) | `resources.rs` | `Rgba8UnormSrgb` | sRGB -> Linear | Verified |
| Fallback Flat Normal (`1x1`) | `resources.rs` | `Rgba8Unorm` | Linear | Verified |
| Fallback Default ORM (`1x1`) | `resources.rs` | `Rgba8Unorm` | Linear | Verified |
| **Fallback Black Emissive (`1x1`)** | `resources.rs` | **`Rgba8Unorm` -> `Rgba8UnormSrgb`** | **sRGB -> Linear** | **Fixed** |
| Fallback & Live Landscape Weightmaps | `resources.rs` | `Rgba8Unorm` | Linear | Verified |
| Uploaded Albedo / Emissive (`BC1/2/3/7`, `RGBA8/BGRA8`) | `resources.rs` | `*UnormSrgb` | sRGB -> Linear | Verified |
| Uploaded Normal / ORM (`RGBA8`, `R8`) | `resources.rs` | `Rgba8Unorm` / `R8Unorm` | Linear | Verified + Guarded |
| Cloud 64³ Base Shape Volume | `clouds.rs` | `Rgba8Unorm` | Linear | Verified |
| Cloud 32³ Detail Erosion Volume | `clouds.rs` | `Rgba8Unorm` | Linear | Verified |
| Cloud 256² Weather Map | `clouds.rs` | `Rgba8Unorm` | Linear | Verified |
| Cloud 64² Blue-Noise Jitter LUT | `clouds.rs` | `R8Unorm` | Linear | Verified |

### Hardening Added
- Added `TextureChannelRole`, `wgpu_format_for_live_texture`, `is_wgpu_format_valid_for_role`, and `fallback_pbr_texture_formats()` in `crates/ark-vk-renderer/src/live/resources.rs`, plus `cloud_lut_texture_formats()` in `crates/ark-vk-renderer/src/live/clouds.rs`.
- `CachedGpuTexture` now records its exact `wgpu::TextureFormat`, and `register_material_binding` refuses to bind any sRGB texture into the `normal_tex` (`@binding(2)`) or `orm_tex` (`@binding(3)`) slots (falling back to linear neutral textures instead of silently corrupting tangent vectors or roughness/metallic/AO).
- Locked by offline unit tests: `live::resources::tests::e008_fallback_and_channel_texture_formats_enforce_srgb_vs_linear_contract` and `live::clouds::tests::cloud_luts_are_strictly_linear_and_uniforms_wire_live_ue5_params`.

---

## 3. Photometric Root-Cause Fixes (`hands_1p`, `trees_R`, `obelisk`)

1. **`trees_R` (`COLOR_OR_LIGHTING_MISMATCH`, `dE = 22.8`, `HFx = 1.77x` in Track 9):**
   - **Root Cause:** `eval_universal_pbr_lighting` computed `surf.subsurface_color * albedo` (squaring linear green albedo, e.g. `0.2 * 0.2 = 0.04`) without dividing by `PI`, AND `live.wgsl` applied a second hardcoded yellow-green tint `vec3f(1.12, 1.18, 0.68)` on top of `ark-material-bridge`'s already-resolved UE5 `FoliageTint`.
   - **Fix:** Switched two-sided foliage transmission in `universal_pbr.wgsl` to energy-conserving UE5 `TwoSidedBxDF` scaling (`mix(albedo, surf.subsurface_color, 0.65) / PI` with view-dependent backlit lobe + wrap + two-sided transmission), removed the duplicate yellow-green tint hack in `live.wgsl`, and clamped foliage card roughness to `[0.44, 0.92]` to suppress high-frequency grazing sparkle.
2. **`hands_1p` (`dLuma = -12.9`, `ContrastX = 1.31x` in Track 9):**
   - **Root Cause:** Three compounding darkeners hit the 1P character arms: (a) aggressive `rear_sun_block` (`0.22`) with no skin subsurface wrap on the Universal PBR path, (b) weak `0.34x` hardcoded diffuse IBL + ad-hoc specular IBL, and (c) full-strength screen-space `eval_ssao` multiplying both direct and ambient light inside `< 1.3 m` viewmodel depth.
   - **Fix:** Upgraded `eval_ibl_ambient` to UE5 `USkyLightComponent` upper + lower hemisphere irradiance + Brian Karis analytical `env_brdf_approx` split-sum specular IBL; added skin wrap diffuse + live hemisphere Lumen GI bounce on `is_1p_mesh`; eased `rear_sun_block` to `0.42`; and gently moderated close-range `< 1.3 m` SSAO (`mix(0.38, 1.0, smoothstep(45.0, 140.0, cam_dist))`) scaled by live `ao_intensity`.
3. **`obelisk` (`dLuma = -21.4`, `HFx = 1.70x` in Track 9):**
   - **Root Cause:** `apply_aerial_fog` used an exponential height-decay scalar that killed fog on the `200–400 m` tall distant Obelisk (`obelisk_mist` capped at `0.36` muted gray) and ignored UE5 `UExponentialHeightFogComponent` line-integral + `USkyAtmosphereComponent` high-altitude Rayleigh/Mie aerial perspective.
   - **Fix:** Implemented UE5's analytical height-fog line integral `(1 - exp(-x)) / x` driven by live `fog_density`, `fog_height_falloff`, `fog_start_distance`, and `fog_inscattering_rgb`, combined with `USkyAtmosphereComponent` Rayleigh/Mie aerial perspective (`2.4 km` effective scale height) scattering luminous `sky_gradient(ray_dir)` onto distant elevated landmarks while keeping foreground `< fog_start_distance` (`35 m` default) crystal clear.

---

## 4. Live UE5 `FrameUniform` (`416 B`) & `VolumetricCloudUniforms` (`192 B`) Mapping

`LiveFrameParams` (in `crates/ark-vk-renderer/src/live/mod.rs`) accepts all 15 live UE5 parameters extracted by Track 11 via `LiveBackend::set_frame_params` / `render_with_params` / `render_to_interop_swapchain_with_params` while keeping `LiveFramePacket` 100% backward-compatible for `snapshot.rs` and `ark-renderer-host`. Every field sanitizes `NaN` / `±Inf` and falls back cleanly to physical `TheIsland_WP` defaults when `0.0` / unset.

| UE5 Source Component | `LiveFrameParams` Field | Default (`TheIsland_WP`) | `FrameUniform` Slot (Byte Offset) | `VolumetricCloudUniforms` Slot |
| --- | --- | --- | --- | --- |
| `UDirectionalLightComponent` | `sun_intensity` | `packet.sun_intensity` / `4.0` | `sun_dir_intensity.w` (`+268`) | `sun_dir_intensity.w` (`+92`) |
| `UDirectionalLightComponent` | `sun_color_rgb` | `packet.sun_color` / `[1.0, 0.94, 0.84]` | `sun_color_exposure.xyz` (`+272`) | `sun_color_coverage.xyz` (`+96`) |
| `USkyLightComponent` | `sky_intensity` | `1.20` | `sky_lower_hemi_intensity.w` (`+364`) | `cloud_params.w` (`+188`, `0.95x`) |
| `USkyAtmosphereComponent` | `sky_zenith_rgb` | `[0.15, 0.44, 0.61]` | `sky_zenith_time.xyz` (`+288`) | `sky_zenith_bottom_m.xyz` (`+112`) |
| `USkyAtmosphereComponent` | `sky_horizon_rgb` | `[0.84, 0.88, 0.80]` | `sky_horizon_fog.xyz` (`+304`) | `sky_horizon_top_m.xyz` (`+128`) |
| `USkyLightComponent` | `lower_hemisphere_rgb` | `[0.46, 0.34, 0.21]` | `sky_lower_hemi_intensity.xyz` (`+352`) | *(sky-coupled lower bounce)* |
| `UExponentialHeightFogComponent` | `fog_density` | `0.018` | `sky_horizon_fog.w` (`+316`) | `screen_res_frame_aerial.w` (`+172`) |
| `UExponentialHeightFogComponent` | `fog_height_falloff` | `0.20` | `fog_inscatter_falloff.w` (`+380`) | — |
| `UExponentialHeightFogComponent` | `fog_inscattering_rgb` | `[0.66, 0.78, 0.82]` | `fog_inscatter_falloff.xyz` (`+368`) | — |
| `UExponentialHeightFogComponent` | `fog_start_distance` | `3500.0` cm (`35 m`) | `fog_start_cloud_bounds.x` (`+384`) | — |
| `UVolumetricCloudComponent` | `cloud_bottom_km` | `1.20` km (`1200 m`) | `fog_start_cloud_bounds.y` (`+388`, meters) | `sky_zenith_bottom_m.w` (`+124`, meters) |
| `UVolumetricCloudComponent` | `cloud_height_km` | `3.00` km (`top = 4200 m`) | `fog_start_cloud_bounds.z` (`+392`, top meters) | `sky_horizon_top_m.w` (`+140`, top meters) |
| `APostProcessVolume` | `exposure_ev100` | `0.0` EV (`1.08x` ACES) | `post_params.x` (`+400`) & `sun_color_exposure.w` (`+284`) | — |
| `FPostProcessSettings` | `bloom_intensity` | `0.14` | `post_params.y` (`+404`) | — |
| `FPostProcessSettings` | `ao_intensity` | `1.0` | `post_params.z` (`+408`) | — |

## 5. Offline Proof Summary (Pure-CPU Linux VPS, `RUSTFLAGS="-D warnings"`)

- `ark-material-bridge`: `21/21` tests passing (including `naga` `ValidationFlags::all()` on `universal_pbr.wgsl`, byte-exact `UniversalMaterialGpu` `144 B` layout, and `E008` DirectX `-Y` / TBN handedness / triplanar cliff normal tests).
- `ark-vk-renderer` (`--lib`): `30/30` tests passing (including `naga` `ValidationFlags::all()` on composed `live.wgsl` + `volumetric_clouds.wgsl`, byte-exact `FrameUniform` `416 B` and `VolumetricCloudUniforms` `192 B` layouts, sRGB-vs-linear format role contracts, and `NaN`/`±Inf` uniform sanitization).
- `ark-vk-renderer --bins` & `ark-renderer-host`: `cargo check` clean with `0` warnings and `0` modifications to `snapshot.rs` or `ark-renderer-host`.
