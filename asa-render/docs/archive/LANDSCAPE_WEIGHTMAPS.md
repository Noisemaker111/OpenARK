# UE 5.8.3 `ALandscape` Weightmaps, Multi-Layer Blend & Beach Clutter Extraction

This document specifies the binary-verified UE 5.8.3 (`ArkAscended.exe`, ARK `98.15`, Steam BuildID `26821536`, PE `TimeDateStamp = 0x8B49AECB`) memory layouts, subsection UV & weight-normalization math, ground-clutter recovery rules, and Vulkan shader binding contract implemented in [landscape.rs](file:///C:/Users/Jk101/.t3/worktrees/Projects/t3-d3f70a9c-e89b354dcb8e5798/asa-render/crates/ark-ue-bridge/src/live_mesh/landscape.rs).

---

## 1. Binary-Verified Client Struct Offsets (`ArkAscended.exe`, `TS=0x8B49AECB`)

Every offset below was extracted directly from `ArkAscended.exe`'s compiled UHT `UECodeGen_Private::FPropertyParams` / `FStructParams` tables in `.rdata`/`.data` and cross-checked against live x86-64 disassembly via `asatool`.

> [!IMPORTANT]
> Client `ULandscapeComponent` and `ULandscapeHeightfieldCollisionComponent` carry a **`+0x18`** shift from `UPrimitiveComponent` relative to `sdk-server.json` (and **`+0x10`** after `ULandscapeComponent::OverrideMaterial`). Never use server SDK offsets directly on client memory.

### 1.1 `ALandscapeProxy` (`UHT PropPointers @ 0x0B8A8500`, size `0x0A18`)

| Field | Type | Client Offset | Verification Anchor (`ArkAscended.exe`) |
| --- | --- | --- | --- |
| `LandscapeMaterial` | `UMaterialInterface*` | `+0x0650` | prop `0x0B8A94C0` |
| `LandscapeHoleMaterial` | `UMaterialInterface*` | `+0x0658` | prop `0x0B8A9290` |
| `LandscapeComponents` | `TArray<ULandscapeComponent*>` | `+0x0688` | prop `0x0B8A9150` |
| `CollisionComponents` | `TArray<ULandscapeHeightfieldCollisionComponent*>` | `+0x0698` | prop `0x0B8A90D0` |
| `FoliageComponents` | `TArray<UHierarchicalInstancedStaticMeshComponent*>` | `+0x06A8` | prop `0x0B8A81E0` |
| `GrassTypesMaxDiscardDistance` | `f32` | `+0x0734` | prop `0x0B8A82D8` |
| `GrassTypesOverrides` | `TMap<FGuid, ULandscapeGrassType*>` | `+0x07A0` | prop `0x0B8A7A00` |
| `ComponentSizeQuads` | `i32` | `+0x0990` | prop `0x0B8A7850` |
| `SubsectionSizeQuads` | `i32` | `+0x0994` | prop `0x0B8A7818` |
| `NumSubsections` | `i32` | `+0x0998` | prop `0x0B8A77E0` |
| `MaxLandscapeGrassSliceCount` | `i32` | `+0x09A4` | prop `0x0B8A7660`, disasm `0x049F53B4` |
| `bAllowStaticMeshGrass` | `bool` | `+0x09A8` | disasm `0x049F5394` (`cmp byte ptr [rbx+9A8h], 0`) |
| `TargetLayers` | `TMap<FName, FLandscapeTargetLayerSettings>` | `+0x09B8` | prop `0x0B8A8880` |

### 1.2 `ULandscapeComponent` (`UHT PropPointers @ 0x0B8954F0`)

| Field | Type | Client Offset | Server SDK | Verification Anchor (`ArkAscended.exe`) |
| --- | --- | --- | --- | --- |
| `OuterPrivate` | `ALandscapeProxy*` | `+0x0020` | `+0x0020` | disasm `0x049F5365` (`mov rcx, [rsi+20h]`) |
| `SectionBaseX` | `i32` | `+0x06B0` | `+0x0698` | prop `0x0B896080` |
| `SectionBaseY` | `i32` | `+0x06B4` | `+0x069C` | prop `0x0B896048` |
| `ComponentSizeQuads` | `i32` | `+0x06B8` | `+0x06A0` | prop `0x0B896010` |
| `SubsectionSizeQuads` | `i32` | `+0x06BC` | `+0x06A4` | prop `0x0B896178` |
| `NumSubsections` | `i32` | `+0x06C0` | `+0x06A8` | prop `0x0B896140` |
| `OverrideMaterial` | `UMaterialInterface*` | `+0x06C8` | `+0x06B0` | prop `0x0B896100` |
| `MaterialInstances` | `TArray<UMaterialInstanceConstant*>` | `+0x06D8` | `+0x06C0` | prop `0x0B895EA0` |
| `MaterialInstancesDynamic` | `TArray<UMaterialInstanceDynamic*>` | `+0x06E8` | `+0x06D0` | prop `0x0B895E28` |
| `WeightmapScaleBias` | `FVector4d` (32 B) | `+0x0710` | `+0x0700` | prop `0x0B895F20` |
| `WeightmapSubsectionOffset` | `f32` | `+0x0730` | `+0x0720` | prop `0x0B895CF0` |
| `HeightmapScaleBias` | `FVector4d` (32 B) | `+0x0740` | `+0x0730` | prop `0x0B895CB0` |
| `CollisionComponentRef` | `ULandscapeHeightfieldCollisionComponent*` | `+0x07A8` | `+0x0798` | prop `0x0B895DB0` |
| `bNaniteActive` | `bool` | `+0x07B1` | `+0x07A1` | SetBitFunc `0x049D0BC0` (`mov byte ptr [rcx+7B1h], 1`) |
| `HeightmapTexture` | `UTexture2D*` | `+0x07B8` | `+0x07A8` | prop `0x0B895B00` |
| `WeightmapLayerAllocations` | `TArray<FWeightmapLayerAllocationInfo>` | `+0x07C0` | `+0x07B0` | prop `0x0B895A80` |
| `WeightmapTextures` | `TArray<UTexture2D*>` | `+0x07D0` | `+0x07C0` | prop `0x0B895C00` |
| `NamedGrassTypes` | `TMap<FName, ULandscapeGrassType*>` | `+0x07F0` | `+0x07E0` | prop `0x0B8958E8`, disasm `0x049BBA46` |
| `GrassMapZScale` | `f32` | `+0x0850` | `+0x0840` | prop `0x0B8958B0` |
| `MobileWeightmapTextures` | `TArray<UTexture2D*>` | `+0x08A0` | `+0x0890` | prop `0x0B895778` |
| `MobileWeightmapTextureArray` | `UTexture2DArray*` | `+0x08B0` | `+0x08A0` | prop `0x0B895470` |
| `MobileWeightmapLayerAllocations` | `TArray<FWeightmapLayerAllocationInfo>` | `+0x08B8` | `+0x08A8` | prop `0x0B8953F0` |
| `GrassData` | `TSharedRef<FLandscapeComponentGrassData>` | `+0x08C8` | non-reflected | disasm `0x049D06C5` (`mov rax, [rcx+8C8h]`; `NumGrassSlices` at `+0x60` @ `0x049D06CC`) |

### 1.3 `ULandscapeHeightfieldCollisionComponent` (`UHT PropPointers @ 0x0B88E980`)

| Field | Type | Client Offset | Server SDK | Verification Anchor (`ArkAscended.exe`) |
| --- | --- | --- | --- | --- |
| `ComponentLayerInfos` | `TArray<ULandscapeLayerInfoObject*>` | `+0x06B0` | `+0x0698` | prop `0x0B88ED20` |
| `SectionBaseX` | `i32` | `+0x06C0` | `+0x06A8` | prop `0x0B88EBF0` |
| `SectionBaseY` | `i32` | `+0x06C4` | `+0x06AC` | prop `0x0B88EC28` |
| `CollisionSizeQuads` | `i32` | `+0x06C8` | `+0x06B0` | prop `0x0B88EC60` |
| `CollisionScale` | `f32` | `+0x06CC` | `+0x06B4` | prop `0x0B88EC98` |
| `RenderComponentRef` | `ULandscapeComponent*` | `+0x0730` | `+0x0718` | prop `0x0B88EA40`, disasm `0x049B4DD5` (`mov rax, [rcx+730h]`) |
| `HeightfieldRef` | `TRefCountPtr<FHeightfieldGeometryRef>` | `+0x0768` | non-reflected | disasm `0x049CAE9F` |

> [!TIP]
> When `live_scene.rs` emits a `LandscapeTilePod` in Chaos mode (`_pad0 == 1`, where `component_ptr` is a `ULandscapeHeightfieldCollisionComponent*`), `resolve_landscape_render_component` automatically follows `RenderComponentRef` (`+0x0730`) to reach the paired `ULandscapeComponent*` with its live weightmaps and `NamedGrassTypes`.

### 1.4 `FWeightmapLayerAllocationInfo` & `ULandscapeLayerInfoObject`

- **`FWeightmapLayerAllocationInfo`** (`FStructParams @ 0x0DAE4A08`, **`sizeof = 0x10`**, align `8`, verified via `operator new(0x10)` at `0x049CECD4`):
  - `+0x0000`: `LayerInfo` (`ULandscapeLayerInfoObject*`, prop `0x0B8973A0`)
  - `+0x0008`: `WeightmapTextureIndex` (`u8`, `0xFF` = unassigned, prop `0x0B897440`)
  - `+0x0009`: `WeightmapTextureChannel` (`u8`, `0=R, 1=G, 2=B, 3=A`, prop `0x0B897400`)
- **`ULandscapeLayerInfoObject`** (`UHT PropPointers @ 0x0B8A9CA8`, size `0x58`):
  - `+0x0028`: `LayerName` (`FName`, 8 B, prop `0x0B8AA190`)
  - `+0x0030`: `PhysMaterial` (`UPhysicalMaterial*`, prop `0x0B8AA150`)
  - `+0x0038`: `Hardness` (`f32`, prop `0x0B8AA110`)
  - `+0x003C`: `LayerUsageDebugColor` (`FLinearColor`, 16 B, prop `0x0B8AA0D0`)
  - `+0x004C`: `BlendMethod` (`u8`, prop `0x0B8A9D20`)
  - `+0x0050`: `BlendGroup` (`FName`, 8 B, prop `0x0B8A9CE0`)

### 1.5 `ULandscapeGrassType`, `FGrassVariety`, `TMap<FName, ULandscapeGrassType*>`, and `HISM`

- **`ULandscapeGrassType`** (`UHT PropPointers @ 0x0B88F240`, size `0x60`):
  - `+0x0028`: `GrassVarieties` (`TArray<FGrassVariety>`, prop `0x0B88F380`)
  - `+0x0038`: `bEnableDensityScaling` (`bit 0x01`, SetBitFunc `0x024E6680`)
  - `+0x003C`: `StateHash` (`u32`, prop `0x0B88F400`)
  - `+0x0040..+0x0059`: Legacy single-variety fallback (`GrassMesh` `+0x40`, `GrassDensity` `+0x48`, `PlacementJitter` `+0x4C`, `StartCullDistance` `+0x50`, `EndCullDistance` `+0x54`, `RandomRotation` `+0x58` @ `0x02004200`, `AlignToSurface` `+0x59` @ `0x030A6030`)
  - `+0x005C`: `LayerID` (`i32`, prop `0x0B88F200`)
- **`FGrassVariety`** (`FStructParams @ 0x0DAE4278`, **`sizeof = 0x230`**, align `8`):
  - `+0x0000`: `GrassMesh` (`UStaticMesh*`, prop `0x0B88CA30`)
  - `+0x0008`: `OverrideMaterials` (`TArray<UMaterialInterface*>`, prop `0x0B88CAB0`)
  - `+0x0018`: `GrassDensity.Default` (`FPerPlatformFloat` `f32`, prop `0x0B88CAF0`)
  - `+0x0030`: `GrassDensityQuality.Default` (`FPerQualityLevelFloat` `+0x20` + `Default` `+0x10`)
  - `+0x0088`: `bUseGrid` (`bool`, SetBitFunc `0x01BD7280`)
  - `+0x008C`: `PlacementJitter` (`f32`, prop `0x0B88C9B0`)
  - `+0x0090` / `+0x0100` / `+0x0170`: `MinDrawDistance` / `StartCullDistance` / `EndCullDistance` (`FPerPlatformInt::Default` `i32`)
  - `+0x01E4`: `AllowedDensityRange` (`FFloatInterval` `[f32; 2]`, prop `0x0B88C7B0`)
  - `+0x01EC`: `Scaling` (`EGrassScaling`: `0=Uniform, 1=Free, 2=LockXY`, enum @ `0x0B88CBA8`)
  - `+0x01F0` / `+0x01F8` / `+0x0200`: `ScaleX` / `ScaleY` / `ScaleZ` (`FFloatInterval` `[f32; 2]`)
  - `+0x0208` / `+0x020C`: `bWeightAttenuatesMaxScale` (`0x047FBF50`) / `MaxScaleWeightAttenuation` (`f32`)
  - `+0x0210` / `+0x0211` / `+0x0212`: `RandomRotation` (`0x04420BB0`) / `AlignToSurface` (`0x04420BC0`) / `bAlignToTriangleNormals` (`0x049B4900`)
  - `+0x0217`: `bCastDynamicShadow` (`0x04443760`)
  - `+0x022C`: `SurfaceFilter` (`EGrassSurfaceFilter`: `0=None, 1=UpFacing, 2=DownFacing, 3=All`, enum @ `0x0B88CB30`)
- **`TMap<FName, ULandscapeGrassType*>`** (verified in `ULandscapeComponent::GetGrassTypesBP` @ `0x049BBA0E..0x049BBAD9` & `0x015A6B60`):
  - `+0x00`: `Elements.Data` (`TSetElement*`, **stride `0x18`**: `+0x00` `FName Key`, `+0x08` `ULandscapeGrassType* Value`, `+0x10` `HashNextId`, `+0x14` `HashIndex`)
  - `+0x08`: `Elements.ArrayNum` (`i32`)
  - `+0x10`: `AllocationFlags.InlineData[4]` (128 bits inline); `+0x20`: `SecondaryData*` (used when non-null); `+0x28`: `NumBits` (`i32`); `+0x34`: `NumFreeIndices` (`i32`)
- **`UHierarchicalInstancedStaticMeshComponent`** (client `+0x10` shift vs server SDK):
  - `+0x0C70`: `TranslatedInstanceSpaceOrigin` (`FVector3d`, prop `0x0AFD2850`)
  - `+0x0D68`: `InstanceCountToRender` (`i32`, prop `0x0AFD11A8`)

---

## 2. Subsection UV Mapping & Seam-Free Weightmap Blending Math

In UE5, a `ULandscapeComponent` is partitioned into `NumSubsections x NumSubsections` subsections, each of `SubsectionSizeQuads` quads (`SubVerts = SubsectionSizeQuads + 1` texels). Adjacent subsections **duplicate** their shared boundary vertex in the weightmap texture so GPU bilinear filtering never bleeds across subsection boundaries.

Given a component quad coordinate `(qx, qy) in [0, ComponentSizeQuads]^2`:

```text
sub_x = min(floor(qx / SubsectionSizeQuads), NumSubsections - 1)
sub_y = min(floor(qy / SubsectionSizeQuads), NumSubsections - 1)
lx    = qx - sub_x * SubsectionSizeQuads        // in [0, SubsectionSizeQuads]
ly    = qy - sub_y * SubsectionSizeQuads        // in [0, SubsectionSizeQuads]

u_sub_min = WeightmapScaleBias.z + sub_x * WeightmapSubsectionOffset
v_sub_min = WeightmapScaleBias.w + sub_y * WeightmapSubsectionOffset * (ScaleV / ScaleU)
u         = u_sub_min + lx * WeightmapScaleBias.x
v         = v_sub_min + ly * WeightmapScaleBias.y

px = clamp(u * TexW - 0.5, sub_min_x, sub_max_x)
py = clamp(v * TexH - 0.5, sub_min_y, sub_max_y)
```

1. **Decoding:** Each referenced `UTexture2D*` in `WeightmapTextures` (`+0x07D0`, with automatic fallback to `MobileWeightmapTextures` `+0x08A0`) is decoded once through `read_texture2d_mip` + `decode_mip_to_rgba8` (`RGBA8`, `BGRA8`, `BC1`, `BC3`, `BC7`, `G8`, `G16`, and Virtual Textures), automatically swizzling `BGRA8` into canonical `RGBA8` so channel indices `0..3` always map to `R, G, B, A`.
2. **Normalization & Exact Largest-Remainder Packing:** Up to `8` layers are sampled per texel, normalized to `sum(w_i) == 1.0`, and quantized via `quantize_normalized_weights_u8` so `sum(splat0_rgba8 + splat1_rgba8) == 255` on every texel with zero rounding drift.
3. **Fail-Closed Fallback:** If a texture is CPU-stripped or a texel sums to `0`, `read_landscape_weightmap_tile` normalizes across readable layers (or assigns weight `1.0` to layer `0`) and flags `used_fallback_weights = true`. When no `ULandscapeComponent` weightmaps are resident, `synthesize_elevation_slope_weightmap` generates a smooth elevation/slope splat map (`WetSand`, `DrySand`, `Grass`, `Rock`, `Dirt`) from the real Chaos heightfield.

---

## 3. Why Small Beach Clutter Was Dropped & Deterministic Scatter Design

Analysis of `live_scene.rs` and `ark-renderer-host/src/live/cull_ism.rs` identified four concrete mechanisms that previously dropped beach pebbles, twigs, driftwood, and procedural grass tufts:

1. **GPU-only landscape grass (`ClutterDropReason::GpuOnlyEmptyCpuInstanceBuffer`):** Cooked `ULandscapeGrassType` HISMs set `bKeepInstanceBufferCPUCopy = false` (`FGrassVariety + 0x0219`), leaving `PerInstanceSMData.Num == 0` while `HISM::InstanceCountToRender` (`+0x0D68`) `> 0`. `live_scene.rs` filters `p.instance_count != 0`, dropping these batches completely.
2. **Unattached proxy foliage (`ClutterDropReason::UnattachedProxyFoliageComponent`):** Runtime landscape foliage HISMs are tracked in `ALandscapeProxy::FoliageComponents` (`+0x06A8`) rather than `AActor::RootComponent` / `InstanceComponents`.
3. **Aggressive projected-radius culling (`ClutterDropReason::AggressiveProjectedRadiusCull`):** Host `ISM_MIN_PROJ_RATIO_SQ = 0.0110^2` (active past `11 m`) culls an `8 cm` pebble or `12 cm` twig at `11–12 m`, well before its UE5 `EndCullDistance` (`35–60 m`). Use `recommended_clutter_proj_ratio_sq(radius_cm, end_cull_cm)` for small ground clutter (`radius < 45 cm`).
4. **Translated HISM space (`ClutterDropReason::TranslatedInstanceSpaceOriginOffset`):** Large world HISMs store an LWC offset in `TranslatedInstanceSpaceOrigin` (`+0x0C70`).

To restore dense, authentic beach clutter even when UE5 strips GPU grass instance buffers, `generate_landscape_clutter` evaluates `ClutterScatterRule`s (from live `read_landscape_grass_varieties` or `default_beach_clutter_rules`) over a deterministic Halton(2, 3) + SplitMix64 jittered grid:
- Cell spacing matches UE5's `GrassDensity` units (`cell_cm = 1000 / sqrt(density_per_100m2)`).
- Samples the real weightmap mask (`DrySand`, `WetSand`, `Grass`, `Dirt`, `Rock`, `Pebbles`, or custom layer name) with probabilistic feathering across layer edges.
- Bilinearly interpolates exact local position and unit normal from the real heightfield `LandscapeMeshData`.
- Enforces `water_level_z` elevation cutoffs, `max_slope_deg` + `EGrassSurfaceFilter`, `ScaleX/Y/Z` + `bWeightAttenuatesMaxScale`, `RandomRotation`, and exact orthonormal `AlignToSurface` framing.

---

## 4. Vulkan Renderer Integration & Shader Binding Contract

`LandscapeWeightmapTile` and `LandscapeClutterBatch` are designed for direct, zero-translation upload to `ark-vk-renderer`:

### 4.1 Per-Tile Landscape Weightmap Descriptor Layout (`Set = 2`, Landscape Pass)

| Binding | Vulkan Resource | Format / Struct | Source Field |
| --- | --- | --- | --- |
| `0` | `COMBINED_IMAGE_SAMPLER` | `VK_FORMAT_R8G8B8A8_UNORM` (`width x height`, `CLAMP_TO_EDGE`, `LINEAR`) | `tile.splat0_rgba8` (layers `0..3`) |
| `1` | `COMBINED_IMAGE_SAMPLER` | `VK_FORMAT_R8G8B8A8_UNORM` (`width x height`, `CLAMP_TO_EDGE`, `LINEAR`; 1x1 black when `layers.len() <= 4`) | `tile.splat1_rgba8` (layers `4..7`) |
| `2` | `COMBINED_IMAGE_SAMPLER` | `VK_FORMAT_R8G8B8A8_UNORM` (`width x height`, `CLAMP_TO_EDGE`, `LINEAR`) | `tile.semantic_splat_rgba8` (`R=DrySand/Pebbles, G=WetSand, B=Grass/Dirt, A=Rock/Snow`) |
| `3` | `UNIFORM_BUFFER` | `LandscapeLayerTableUbo` (see below) | `tile.layers` metadata |
| `4` | `COMBINED_IMAGE_SAMPLER[8]` | Layer albedo / normal / ORM texture arrays (or bindless indices) | Resolved per `layer.layer_name` / `layer.layer_kind` |

```glsl
// std140 UBO bound at set = 2, binding = 3
struct LandscapeLayerMetaGpu {
    uint  layer_kind;       // LandscapeLayerKind as u32 (0..7)
    float hardness;         // ULandscapeLayerInfoObject::Hardness (height-blend sharpness)
    float uv_tile_scale;    // world-space tiling scale (cm^-1)
    uint  material_slot;    // index into landscape PBR layer array
};

layout(set = 2, binding = 3, std140) uniform LandscapeLayerTableUbo {
    vec4  tile_uv_scale_bias;     // maps component local XY -> [0, 1] splat UV
    uint  active_layer_count;     // 1..=8
    uint  has_splat1;             // 0 or 1
    uint  used_fallback_weights;  // 0 = live UE5 weightmap, 1 = fallback
    float water_level_z_rel;      // camera-relative water elevation for wet-shoreline sheen
    LandscapeLayerMetaGpu layers[8];
};
```

### 4.2 Fragment Multi-Layer Blending Equation

1. Compute component-local normalized UV `uv = clamp(in_local_xy * tile_uv_scale_bias.xy + tile_uv_scale_bias.zw, 0.0, 1.0)`.
2. Sample `vec4 w0 = texture(u_splat0, uv)` and `vec4 w1 = (has_splat1 != 0u) ? texture(u_splat1, uv) : vec4(0.0)`.
   - Fast 4-layer path: sample `vec4 ws = texture(u_semantic_splat, uv)` directly (`ws.r = DrySand/Pebbles`, `ws.g = WetSand`, `ws.b = Grass/Dirt`, `ws.a = Rock/Snow`).
3. Optional height-modulated sharp transition using `layers[i].hardness`:
   - `h_w[i] = max(w[i] + height[i] * (0.25 + 0.5 * hardness[i]), 0.0)` re-normalized over active layers.
4. Blend linear albedo, tangent-space normals (RNM/whiteout blend), roughness, and AO; apply low roughness (`0.12–0.22`) and darkened albedo (`0.55x`) on `WetSand` (`ws.g`) within `0..150 cm` above `water_level_z_rel`.

### 4.3 Clutter Instance Buffer Integration (`LandscapeClutterBatch`)

Each `ClutterInstance` provides `tile_relative_rows: [[f32; 4]; 3]` already pre-composed with terrain-normal alignment, yaw, and scale relative to `batch.tile_origin`:
- Shift translation column `rows[0..3][3]` by `(batch.tile_origin - camera.origin) as f32` and push directly into `LiveInstance` buckets grouped by `(inst.mesh_ptr, inst.clutter_kind)`.
- Cull per-instance against `inst.end_cull_cm` (smooth dither/scale fade between `start_cull_cm` and `end_cull_cm`), using `recommended_clutter_proj_ratio_sq` so small beach pebbles and twigs stay crisp across the beach foreground.
