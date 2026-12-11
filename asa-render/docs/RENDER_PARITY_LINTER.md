# UE 5.8.3 -> Vulkan Render Parity Linter (`ark-render-lint`)

`crates/ark-render-lint` is a standalone, zero-unsafe (`#![forbid(unsafe_code)]`) Rust linter and CLI that replaces squinting at RGB pixel `ΔE` heatmaps with deterministic, compiler-style diagnostics (`E001`–`E008`, `W001`–`W006`).

Instead of guessing why rocks look blocky or materials look flat, every capture emits a structured `RenderParityAudit` (`schema_version: 1`) recording live UE 5.8.3 `UWorld` ground truth alongside actual Rust Vulkan render state. `ark-render-lint` ranks every silent fallback, degraded Nanite cluster, low-res VT mip, unmapped material channel, synthetic landscape weightmap, dropped clutter batch, drifted lighting/atmosphere uniform, Slate RT alpha fallback, and shader/geometry invariant violation by visual impact severity and exits non-zero under `--strict`.

## Quickstart & CLI Usage

Build and test standalone (never touches root `Cargo.toml` or `Cargo.lock`):

```powershell
$env:CARGO_TARGET_DIR = "crates/ark-render-lint/target"
$env:RUSTFLAGS = "-D warnings"
cargo test --manifest-path crates/ark-render-lint/Cargo.toml
```

Run the CLI:

```powershell
# Lint a captured RenderParityAudit JSON (exit 1 on any E001-E008 error under --strict)
ark-render-lint check <audit.json> --strict
ark-render-lint check <audit.json> --json

# Print reverse-engineered UE 5.8.3 root cause & fix checklist for any code
ark-render-lint explain E001
ark-render-lint explain E006

# Verify all 20 UE 5.8.3 classes/structs & 154 reflected field offsets against sdk-client.json
ark-render-lint verify-offsets --sdk target/asatool-index/sdk-client.json

# Emit built-in diagnostic fixtures (phase2e PS2 failure showcase or clean 1:1 baseline)
ark-render-lint dump-fixture phase2e > phase2e-audit.json
ark-render-lint dump-fixture clean > clean-audit.json
```

## Error & Warning Catalog

Diagnostics are sorted by severity (`error` before `warning`), then descending visual impact score (weighted by instance count, triangle loss ratio, screen coverage, or physical drift magnitude).

### Errors (`E001`–`E008`, fail `--strict` with exit code `1`)

| Code | Slug | Pillar | Trigger Condition | Visible Symptom | Primary Fix |
| --- | --- | --- | --- | --- | --- |
| `E001` | `nanite-fallback` | Nanite & Geometry | Any `has_nanite_resources` mesh uses `NaniteRootOnly`, `Lod0Fallback`, or `Missing` (or any mesh is `Missing`) | Blocky PS2 boulders, cliffs, palm trunks | Decode full `FNaniteResources` leaf cluster pages (`crates/ark-ue-bridge/src/live_mesh/nanite.rs`) |
| `E002` | `material-fallback` | Materials | Any `fallback_reason`, degraded `albedo`, degraded `normal`/`orm` on lit shaders, degraded `subsurface` on SSS/foliage shaders, or degraded `opacity` on `Masked`/`Translucent` | Flat plastic rocks, solid foliage cards, matte surfaces | Walk full `UMaterialInstance` parent chain in `crates/ark-material-bridge/` without silent `FallbackConstant` defaults |
| `E003` | `texture-degradation` | Textures & VT | `MipDegraded` with `decoded < 256px` for `source >= 512px`, `Neutral1x1Fallback`, `GpuOnlyUnreadable`, or `is_srgb_gpu == true` on any normal map / `BC5` | Blurry sand/bark or skewed normal lighting | Decode VT mips at `>=512–1024px` with gutter stripping; force linear `UNORM` views for normal/BC5 textures |
| `E004` | `landscape-weightmap` | Landscape | Any tile uses `SyntheticSlopeFallback` or `Missing` weightmap, or has non-empty `missing_layer_textures` | Smooth PS2 beach sand and slope banding | Decode real `ULandscapeComponent::WeightmapTextures` (`+0x07D0`) and `WeightmapScaleBias` (`+0x0710`) |
| `E005` | `clutter-dropped` | Foliage & Clutter | `>10%` loss vs UE5 `ue_foliage_instances`, `0` clutter drawn when UE5 has foliage, or `0` clutter on any tile with `ue_grass_varieties > 0` | Barren beaches & jungle floors missing pebbles/grass | Extract `ULandscapeGrassType` + HISM `PerInstanceSMData` (`+0x0800`) and match UE5 cull distances |
| `E006` | `lighting-atmosphere-drift` | Lighting & Atmosphere | Live UE5 `UWorld` vs Vulkan `FrameUniforms` exceeds tolerance (`sun_dir > 2°`, `sun_intensity > 10%`, `sun_color > 0.05`, `sky_intensity/fog_density/fog_height_falloff > 15%`, `cloud_bottom > 0.25 km`, `cloud_height > 0.50 km`, `exposure > 0.25 EV`, `water_level_z > 5 cm`) | Wrong sun angle/exposure, flat haze, wrong cloud shell, floating/submerged ocean | Wire live UE5 component values via `ue5_scene_truth.rs` offsets into `FrameUniforms` every frame |
| `E007` | `slate-cutover-fallback` | Slate & Cutover | `slate_rt_mode != DedicatedRgba8Redirect`, `slate_format` uses `R10G10B10A2` (or non-`R8G8B8A8`), `slate_draws_redirected == 0`, or `interop_errors > 0` | Opaque grey/black boxes around hotbar, inventory, tooltips | Redirect Slate D3D12 `OMSetRenderTargets` to a dedicated `DXGI_FORMAT_R8G8B8A8_UNORM` shared RT |
| `E008` | `shader-geometry-invariants` | Shader Invariants | `NormalYConvention != DirectXMinusY`, `!srgb_albedo_decoded_linear`, `!linear_orm_no_srgb`, any `NaN`/`Inf` uniform/lighting scalar, `unskinned_skeletal_draws > 0`, or any normal-mapped mesh missing vertex tangents | Inverted rock bumps, washed-out colors, T-pose dinos/1P hands, NaN fireflies | Flip normal green channel (`n.y = -n.y`), upload vertex tangents, keep ORM linear, skin via `ComponentSpaceTransformsArray` (`+0x07A0`) |

### Warnings (`W001`–`W006`, non-fatal under `--strict`)

- `W001` (`nanite-triangle-budget`): `NaniteLeafPages` active, but `decoded_tris < 50%` of `nanite_input_tris`.
- `W002` (`material-unmapped-params`): Primary PBR channels mapped, but secondary `unmapped_params` remain.
- `W003` (`texture-mild-mip-cap`): `MipDegraded` with `decoded_dim >= 256px` but below native `source_dim`.
- `W004` (`landscape-high-proj-cull`): Tile `culled_by_proj_ratio > 35%`.
- `W005` (`lighting-minor-drift`): Lighting/atmosphere/fog/cloud/exposure parameter is within `50%–100%` of `E006` limit.
- `W006` (`minor-scene-invariants`): Capture resolution `[0, 0]` or non-normal-mapped mesh missing tangents.

## Verified UE 5.8.3 Client Scene Ground-Truth Offsets (`src/ue5_scene_truth.rs`)

All offsets below were extracted from `target/asatool-index/sdk-client.json` (`ArkAscended.exe`, UE `5.8.3`, ARK `98.15`, `TS=0x8B49AECB`, `SizeOfImage=0x0EE81000`, `11,743` classes, `9,167` structs, `155,482` properties) and are verified offline (**20/20 classes/structs, 154/154 reflected fields, 0 mismatches**) via `ark-render-lint verify-offsets`.

> **Critical Client-vs-Server Shift Caught:** `UDirectionalLightComponent::LightSourceAngle` is **`+0x0498`** on the client (`+0x20` shifted vs server `+0x0478`, which is `CascadeDistributionExponent` on `ArkAscended.exe`). Always verify offsets against `sdk-client.json` after any client patch.

| UE 5.8.3 Class / Struct | Size | Key Verified Client Offsets |
| --- | --- | --- |
| `USceneComponent` | `0x0298` | `RelativeLocation` `+0x0180` (`Vector`), `RelativeRotation` `+0x0198` (`Rotator`), `RelativeScale3D` `+0x01B0`, `ComponentToWorld` `+0x0230` (non-reflected 96B LWC `FTransform`, disasm `0x028D4495`) |
| `ULightComponentBase` | `0x0310` | `Brightness` `+0x02B8`, `Intensity` `+0x02BC`, `IntensityScale` `+0x02C0`, `FinalIntensityScale` `+0x02C4`, `ColorIntensity` `+0x02C8` (`LinearColor`), `LightColor` `+0x02D8` (`Color`), `bAffectsWorld` `+0x02DC:0x01`, `CastShadows` `+0x02DC:0x04`, `IndirectLightingIntensity` `+0x02F4`, `VolumetricScatteringIntensity` `+0x02F8` |
| `ULightComponent` | `0x0440` | `Temperature` `+0x0310`, `MaxDrawDistance` `+0x0314`, `bUseTemperature` `+0x031C:0x01`, `SpecularScale` `+0x032C`, `ShadowBias` `+0x0338` |
| `UDirectionalLightComponent` | `0x0518` | `DynamicShadowDistanceMovableLight` `+0x046C`, `DynamicShadowCascades` `+0x0474`, `CascadeDistributionExponent` `+0x0478`, `ForwardShadingPriority` `+0x0494`, `LightSourceAngle` `+0x0498`, `bUsedAsAtmosphereSunLight` `+0x04A8:0x01`, `bAtmosphereSunLight` `+0x04A8:0x02`, `AtmosphereSunLightIndex` `+0x04AC`, `AtmosphereSunDiskColorScale` `+0x04B0`, `bCastCloudShadows` `+0x04C0:0x08`, `CloudShadowStrength` `+0x04C4` |
| `USkyLightComponent` | `0x04F0` | Inherited `Intensity` `+0x02BC`, `LightColor` `+0x02D8`; own `bRealTimeCapture` `+0x0310` (native bool), `SourceType` `+0x0311`, `Cubemap` `+0x0318`, `bLowerHemisphereIsBlack` `+0x032D`, `LowerHemisphereColor` `+0x0330`, `OcclusionMaxDistance` `+0x0340`, `MinOcclusion` `+0x034C` |
| `USkyAtmosphereComponent` | `0x03C0` | `BottomRadius` `+0x029C`, `GroundAlbedo` `+0x02A0`, `AtmosphereHeight` `+0x02A4`, `MultiScatteringFactor` `+0x02A8`, `RayleighScatteringScale` `+0x02B0`, `RayleighScattering` `+0x02BC`, `RayleighExponentialDistribution` `+0x02CC`, `MieScatteringScale` `+0x02D0`, `MieScattering` `+0x02DC`, `MieAbsorptionScale` `+0x02EC`, `MieAbsorption` `+0x02F8`, `MieAnisotropy` `+0x0308`, `MieExponentialDistribution` `+0x030C`, `OtherAbsorptionScale` `+0x0310`, `OtherAbsorption` `+0x0314`, `SkyLuminanceFactor` `+0x0330`, `AerialPespectiveViewDistanceScale` `+0x0350` |
| `UVolumetricCloudComponent` | `0x0338` | `LayerBottomAltitude` `+0x0298`, `LayerHeight` `+0x029C`, `TracingStartMaxDistance` `+0x02A0`, `TracingMaxDistance` `+0x02AC`, `PlanetRadius` `+0x02B0`, `GroundAlbedo` `+0x02B4`, `Material` `+0x02B8` (`SoftObjectPtr`), `bUsePerSampleAtmosphericLightTransmittance` `+0x02E0:0x01`, `SkyLightCloudBottomOcclusion` `+0x02E4`, `StopTracingTransmittanceThreshold` `+0x030C`, `MaterialLifetimePtr` `+0x0330` |
| `UExponentialHeightFogComponent` | `0x0398` | `FogDensity` `+0x029C`, `FogHeightFalloff` `+0x02A0`, `SecondFogData` `+0x02A4`, `FogInscatteringColor` `+0x02B0`, `FogInscatteringLuminance` `+0x02C0`, `DirectionalInscatteringExponent` `+0x030C`, `DirectionalInscatteringStartDistance` `+0x0310`, `DirectionalInscatteringColor` `+0x0314`, `DirectionalInscatteringLuminance` `+0x0324`, `FogMaxOpacity` `+0x0334`, `StartDistance` `+0x0338`, `FogCutoffDistance` `+0x0340`, `bEnableVolumetricFog` `+0x0344`, `VolumetricFogScatteringDistribution` `+0x034C`, `VolumetricFogAlbedo` `+0x0350`, `VolumetricFogExtinctionScale` `+0x0364`, `VolumetricFogDistance` `+0x0368` |
| `APostProcessVolume` | `0x2030` | `Settings` `+0x04F0`, `HDR_Override_Settings` `+0x0DC0`, `Priority` `+0x1690`, `BlendRadius` `+0x1694`, `BlendWeight` `+0x1698`, `bEnabled` `+0x169C:0x01`, `bUnbound` `+0x169C:0x02`, `GlobalExposureCompensationOffset` `+0x1720`, `bWaterPP` `+0x1748:0x02`, `MaterialWaterLineParameterValue` `+0x1758` |
| `FPostProcessSettings` | `0x08D0` | `AutoExposureMethod` `+0x0036`, `WhiteTemp` `+0x0038`, `WhiteTint` `+0x003C`, `FilmSlope` `+0x02DC`, `FilmToe` `+0x02E0`, `FilmShoulder` `+0x02E4`, `FilmBlackClip` `+0x02E8`, `FilmWhiteClip` `+0x02EC`, `BloomIntensity` `+0x0308`, `BloomThreshold` `+0x0310`, `AutoExposureBias` `+0x04BC`, `AutoExposureMinBrightness` `+0x04E8`, `AutoExposureMaxBrightness` `+0x04EC`, `AutoExposureSpeedUp` `+0x04F0`, `AutoExposureSpeedDown` `+0x04F4`, `VignetteIntensity` `+0x0618`, `AmbientOcclusionIntensity` `+0x0688`, `AmbientOcclusionRadius` `+0x0690` |
| `AWaterBody` / `UWaterBodyComponent` / `UWaterBodyOceanComponent` / `UWaterMeshComponent` / `AWaterZone` | `0x0508` / `0x1AB0` / `0x1B10` / `0x0950` / `0x0530` | `WaterBody::WaterBodyComponent` `+0x04B0`, `WaterBody::WaterBodyType` `+0x04BC`, `WaterBodyComponent::WaterMaterial` `+0x0FD0`, `UnderwaterPostProcessSettings` `+0x06C0`, `CurrentPostProcessSettings` `+0x11C0`, `FixedWaterDepth` `+0x1A98`, `WaterBodyOceanComponent::HeightOffset` `+0x1B0C`, `WaterMeshComponent::FarDistanceMeshHeightWithoutOcean` `+0x0930` (`f64`), `TileSize` `+0x0724`, `TessellationFactor` `+0x0948`, `WaterZone::WaterMesh` `+0x04C0` |
| `UCameraComponent` / `APlayerCameraManager` / `FCameraCacheEntry` / `FMinimalViewInfo` | `0x0C50` / — / `0x0A50` / `0x0A40` | `CameraComponent::FieldOfView` `+0x0298`, `PostProcessSettings` `+0x0380`; `PlayerCameraManager::CameraCachePrivate` `+0x1A20` -> `POV` `+0x0010` -> `Location` `+0x0000`, `Rotation` `+0x0018`, `FOV` `+0x0030`, `PostProcessSettings` `+0x0090` |

## 1-Step `ark-renderer-host` / `prove-renderer.ts` Telemetry Hookup

Once Track 9 finishes on `main`, wire live parity auditing into capture runs in two minimal lines:

1. **In `ark-renderer-host` (on snapshot/capture dump):** populate `RenderParityAudit` (`schema_version: 1`) from the live frame's mesh/material/texture/landscape/lighting/cutover counters and write `render-parity-audit.json` next to the capture PNG:

```rust
// Inside capture export path in ark-renderer-host (once integrated into workspace):
let audit = build_render_parity_audit(&frame_snapshot, &vk_stats, &cutover_state);
std::fs::write(out_dir.join("render-parity-audit.json"), serde_json::to_string_pretty(&audit)?)?;
```

2. **In `client/crates/asa-client-prof/prove-renderer.ts` (post-capture parity gate):** run `ark-render-lint check` automatically so any silent fallback fails the proof run with exact offending asset names instead of requiring visual inspection:

```ts
const lintProc = Bun.spawnSync([
  "crates/ark-render-lint/target/release/ark-render-lint.exe",
  "check",
  join(captureDir, "render-parity-audit.json"),
  "--strict",
]);
if (lintProc.exitCode !== 0) {
  throw new Error(`Render parity lint failed:\n${lintProc.stdout.toString()}`);
}
```
