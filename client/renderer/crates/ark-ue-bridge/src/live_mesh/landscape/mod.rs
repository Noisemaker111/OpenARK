//! Chaos 16-bit `FHeightField`, `ULandscapeComponent` heightmap/weightmap extraction,
//! multi-layer splat packing, `ULandscapeGrassType` / `FGrassVariety` parsing, and
//! deterministic weightmap-driven beach/ground clutter scattering.
//!
//! All struct offsets are binary-verified against `ArkAscended.exe`
//! (ARK 98.15, Steam BuildID 26821536, UE 5.8.3, PE `TimeDateStamp = 0x8B49AECB`)
//! via UHT `FPropertyParams` / `FStructParams` tables and direct x86-64 disassembly.

pub mod clutter;
pub mod grass;
pub mod heightfield;
pub mod weightmap;

#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests_clutter;
#[cfg(test)]
mod tests_weightmap;

/// - `ULandscapeHeightfieldCollisionComponent + 0x768`: `FHeightfieldGeometryRef*` (0x049CAE9F)
/// - `FHeightfieldGeometryRef + 0x30`: `Chaos::FHeightField*` (0x049CB3BF)
/// - `Chaos::FHeightField + 0x20`: `TArray<uint16> Heights` (0x021F7E84 -> 0x0220BFB0)
/// - `Chaos::FHeightField + 0x50`: `FVec3 Scale` (`[f64; 3]`, 0x049CB3FF & 0x021F7E95)
/// - `Chaos::FHeightField + 0x80`: `MinValue: f64`, `+0x88`: `MaxValue: f64` (0x021F7F7D..A8)
/// - `Chaos::FHeightField + 0x90`: `NumRows: u16`, `+0x92`: `NumCols: u16` (0x021F8063..94)
/// - `Chaos::FHeightField + 0x98`: `Range: f64`, `+0xA0`: `HeightPerUnit: f64` (0x021F8143..821D)
pub(super) const HF_REF_GEOMETRY_PTR: u64 = 0x30;
pub(super) const HF_HEIGHTS_TARRAY: u64 = 0x20;
pub(super) const HF_SCALE_XYZ: u64 = 0x50;
pub(super) const HF_MIN_VALUE: u64 = 0x80;
pub(super) const HF_MAX_VALUE: u64 = 0x88;
pub(super) const HF_NUM_ROWS: u64 = 0x90;
pub(super) const HF_NUM_COLS: u64 = 0x92;
pub(super) const HF_HEIGHT_PER_UNIT: u64 = 0xA0;

/// Binary-verified UE 5.8.3 (`ArkAscended.exe`, `TS=0x8B49AECB`) Landscape, Weightmap,

/// Maximum number of landscape paint layers unpacked into the dual `RGBA8` GPU splat maps (`splat0` + `splat1`).
pub const MAX_WEIGHTMAP_LAYERS: usize = 8;

pub mod offsets {
    /// `UObject::OuterPrivate` (`UObject*`; on `ULandscapeComponent`, points to owning `ALandscapeProxy*`, verified at `0x049F5365`).
    pub const UOBJECT_OUTER_PRIVATE: u64 = 0x0020;

    // --- ALandscapeProxy (UHT PropPointers @ 0x0B8A8500, size = 0xA18) ---
    /// `ALandscapeProxy::LandscapeMaterial` (`UMaterialInterface*`, prop `0x0B8A94C0`).
    pub const PROXY_LANDSCAPE_MATERIAL: u64 = 0x0650;
    /// `ALandscapeProxy::LandscapeHoleMaterial` (`UMaterialInterface*`, prop `0x0B8A9290`).
    pub const PROXY_LANDSCAPE_HOLE_MATERIAL: u64 = 0x0658;
    /// `ALandscapeProxy::LandscapeComponents` (`TArray<ULandscapeComponent*>`, prop `0x0B8A9150`).
    pub const PROXY_LANDSCAPE_COMPONENTS: u64 = 0x0688;
    /// `ALandscapeProxy::CollisionComponents` (`TArray<ULandscapeHeightfieldCollisionComponent*>`, prop `0x0B8A90D0`).
    pub const PROXY_COLLISION_COMPONENTS: u64 = 0x0698;
    /// `ALandscapeProxy::FoliageComponents` (`TArray<UHierarchicalInstancedStaticMeshComponent*>`, prop `0x0B8A81E0`).
    pub const PROXY_FOLIAGE_COMPONENTS: u64 = 0x06A8;
    /// `ALandscapeProxy::GrassTypesMaxDiscardDistance` (`f32`, prop `0x0B8A82D8`).
    pub const PROXY_GRASS_MAX_DISCARD_DISTANCE: u64 = 0x0734;
    /// `ALandscapeProxy::GrassTypesOverrides` (`TMap<FGuid, ULandscapeGrassType*>`, prop `0x0B8A7A00`).
    pub const PROXY_GRASS_TYPES_OVERRIDES: u64 = 0x07A0;
    /// `ALandscapeProxy::ComponentSizeQuads` (`i32`, prop `0x0B8A7850`).
    pub const PROXY_COMPONENT_SIZE_QUADS: u64 = 0x0990;
    /// `ALandscapeProxy::SubsectionSizeQuads` (`i32`, prop `0x0B8A7818`).
    pub const PROXY_SUBSECTION_SIZE_QUADS: u64 = 0x0994;
    /// `ALandscapeProxy::NumSubsections` (`i32`, prop `0x0B8A77E0`).
    pub const PROXY_NUM_SUBSECTIONS: u64 = 0x0998;
    /// `ALandscapeProxy::MaxLandscapeGrassSliceCount` (`i32`, prop `0x0B8A7660`, disasm `0x049F53B4`).
    pub const PROXY_MAX_GRASS_SLICE_COUNT: u64 = 0x09A4;
    /// `ALandscapeProxy::bAllowStaticMeshGrass` (`bool`, disasm `0x049F5394`).
    pub const PROXY_ALLOW_STATIC_MESH_GRASS: u64 = 0x09A8;
    /// `ALandscapeProxy::TargetLayers` (`TMap<FName, FLandscapeTargetLayerSettings>`, prop `0x0B8A8880`).
    pub const PROXY_TARGET_LAYERS: u64 = 0x09B8;

    // --- ULandscapeComponent (UHT PropPointers @ 0x0B8954F0; client +0x18/+0x10 vs server SDK) ---
    /// `ULandscapeComponent::SectionBaseX` (`i32`, prop `0x0B896080`).
    pub const COMP_SECTION_BASE_X: u64 = 0x06B0;
    /// `ULandscapeComponent::SectionBaseY` (`i32`, prop `0x0B896048`).
    pub const COMP_SECTION_BASE_Y: u64 = 0x06B4;
    /// `ULandscapeComponent::ComponentSizeQuads` (`i32`, prop `0x0B896010`).
    pub const COMP_SIZE_QUADS: u64 = 0x06B8;
    /// `ULandscapeComponent::SubsectionSizeQuads` (`i32`, prop `0x0B896178`).
    pub const COMP_SUBSECTION_SIZE_QUADS: u64 = 0x06BC;
    /// `ULandscapeComponent::NumSubsections` (`i32`, prop `0x0B896140`).
    pub const COMP_NUM_SUBSECTIONS: u64 = 0x06C0;
    /// `ULandscapeComponent::OverrideMaterial` (`UMaterialInterface*`, prop `0x0B896100`).
    pub const COMP_OVERRIDE_MATERIAL: u64 = 0x06C8;
    /// `ULandscapeComponent::MaterialInstances` (`TArray<UMaterialInstanceConstant*>`, prop `0x0B895EA0`).
    pub const COMP_MATERIAL_INSTANCES: u64 = 0x06D8;
    /// `ULandscapeComponent::MaterialInstancesDynamic` (`TArray<UMaterialInstanceDynamic*>`, prop `0x0B895E28`).
    pub const COMP_MATERIAL_INSTANCES_DYNAMIC: u64 = 0x06E8;
    /// `ULandscapeComponent::WeightmapScaleBias` (`FVector4d` 32B, prop `0x0B895F20`).
    pub const COMP_WEIGHTMAP_SCALE_BIAS: u64 = 0x0710;
    /// `ULandscapeComponent::WeightmapSubsectionOffset` (`f32`, prop `0x0B895CF0`).
    pub const COMP_WEIGHTMAP_SUBSECTION_OFFSET: u64 = 0x0730;
    /// `ULandscapeComponent::HeightmapScaleBias` (`FVector4d` 32B, prop `0x0B895CB0`).
    pub const COMP_HEIGHTMAP_SCALE_BIAS: u64 = 0x0740;
    /// `ULandscapeComponent::CollisionComponentRef` (`ULandscapeHeightfieldCollisionComponent*`, prop `0x0B895DB0`).
    pub const COMP_COLLISION_COMPONENT_REF: u64 = 0x07A8;
    /// `ULandscapeComponent::bNaniteActive` (`bool`, SetBitFunc `0x049D0BC0`: `mov byte ptr [rcx+7B1h], 1`).
    pub const COMP_B_NANITE_ACTIVE: u64 = 0x07B1;
    /// `ULandscapeComponent::HeightmapTexture` (`UTexture2D*`, prop `0x0B895B00`).
    pub const COMP_HEIGHTMAP_TEXTURE: u64 = 0x07B8;
    /// `ULandscapeComponent::WeightmapLayerAllocations` (`TArray<FWeightmapLayerAllocationInfo>`, prop `0x0B895A80`).
    pub const COMP_WEIGHTMAP_LAYER_ALLOCATIONS: u64 = 0x07C0;
    /// `ULandscapeComponent::WeightmapTextures` (`TArray<UTexture2D*>`, prop `0x0B895C00`).
    pub const COMP_WEIGHTMAP_TEXTURES: u64 = 0x07D0;
    /// `ULandscapeComponent::NamedGrassTypes` (`TMap<FName, ULandscapeGrassType*>`, prop `0x0B8958E8`, disasm `0x049BBA46`).
    pub const COMP_NAMED_GRASS_TYPES: u64 = 0x07F0;
    /// `ULandscapeComponent::GrassMapZScale` (`f32`, prop `0x0B8958B0`).
    pub const COMP_GRASS_MAP_Z_SCALE: u64 = 0x0850;
    /// `ULandscapeComponent::MobileWeightmapTextures` (`TArray<UTexture2D*>`, prop `0x0B895778`).
    pub const COMP_MOBILE_WEIGHTMAP_TEXTURES: u64 = 0x08A0;
    /// `ULandscapeComponent::MobileWeightmapTextureArray` (`UTexture2DArray*`, prop `0x0B895470`).
    pub const COMP_MOBILE_WEIGHTMAP_TEXTURE_ARRAY: u64 = 0x08B0;
    /// `ULandscapeComponent::MobileWeightmapLayerAllocations` (`TArray<FWeightmapLayerAllocationInfo>`, prop `0x0B8953F0`).
    pub const COMP_MOBILE_WEIGHTMAP_LAYER_ALLOCATIONS: u64 = 0x08B8;
    /// `ULandscapeComponent::GrassData` (`TSharedRef<FLandscapeComponentGrassData>::Object`, disasm `0x049D06C5`: `mov rax, [rcx+8C8h]`).
    pub const COMP_GRASS_DATA_PTR: u64 = 0x08C8;
    /// `FLandscapeComponentGrassData::NumGrassSlices` (`i32`, disasm `0x049D06CC`: `mov ecx, [rax+60h]`).
    pub const GRASS_DATA_SLICE_COUNT: u64 = 0x0060;

    // --- ULandscapeHeightfieldCollisionComponent (UHT PropPointers @ 0x0B88E980) ---
    /// `ULandscapeHeightfieldCollisionComponent::ComponentLayerInfos` (`TArray<ULandscapeLayerInfoObject*>`, prop `0x0B88ED20`).
    pub const COLLISION_COMPONENT_LAYER_INFOS: u64 = 0x06B0;
    /// `ULandscapeHeightfieldCollisionComponent::SectionBaseX` (`i32`, prop `0x0B88EBF0`).
    pub const COLLISION_SECTION_BASE_X: u64 = 0x06C0;
    /// `ULandscapeHeightfieldCollisionComponent::SectionBaseY` (`i32`, prop `0x0B88EC28`).
    pub const COLLISION_SECTION_BASE_Y: u64 = 0x06C4;
    /// `ULandscapeHeightfieldCollisionComponent::CollisionSizeQuads` (`i32`, prop `0x0B88EC60`).
    pub const COLLISION_SIZE_QUADS: u64 = 0x06C8;
    /// `ULandscapeHeightfieldCollisionComponent::CollisionScale` (`f32`, prop `0x0B88EC98`).
    pub const COLLISION_SCALE: u64 = 0x06CC;
    /// `ULandscapeHeightfieldCollisionComponent::RenderComponentRef` (`ULandscapeComponent*`, prop `0x0B88EA40`, disasm `0x049B4DD5`: `mov rax, [rcx+730h]`).
    pub const COLLISION_RENDER_COMPONENT_REF: u64 = 0x0730;
    /// `ULandscapeHeightfieldCollisionComponent::HeightfieldRef` (`FHeightfieldGeometryRef*`, disasm `0x049CAE9F`).
    pub const COLLISION_HEIGHTFIELD_REF: u64 = 0x0768;

    // --- FWeightmapLayerAllocationInfo (FStructParams @ 0x0DAE4A08, sizeof = 0x10, align = 8) ---
    /// `sizeof(FWeightmapLayerAllocationInfo)` (verified @ `0x0DAE4A08` `+0x28 = 0x0010_0003` and `0x049CECD4`: `mov ecx, 10h`).
    pub const WLA_STRIDE: u64 = 0x0010;
    /// `FWeightmapLayerAllocationInfo::LayerInfo` (`ULandscapeLayerInfoObject*`, prop `0x0B8973A0`).
    pub const WLA_LAYER_INFO: u64 = 0x0000;
    /// `FWeightmapLayerAllocationInfo::WeightmapTextureIndex` (`u8`, prop `0x0B897440`).
    pub const WLA_TEXTURE_INDEX: u64 = 0x0008;
    /// `FWeightmapLayerAllocationInfo::WeightmapTextureChannel` (`u8`, `0=R, 1=G, 2=B, 3=A`, prop `0x0B897400`).
    pub const WLA_TEXTURE_CHANNEL: u64 = 0x0009;

    // --- ULandscapeLayerInfoObject (UHT PropPointers @ 0x0B8A9CA8, size = 0x58) ---
    /// `ULandscapeLayerInfoObject::LayerName` (`FName` 8B, prop `0x0B8AA190`).
    pub const LLIO_LAYER_NAME: u64 = 0x0028;
    /// `ULandscapeLayerInfoObject::PhysMaterial` (`UPhysicalMaterial*`, prop `0x0B8AA150`).
    pub const LLIO_PHYS_MATERIAL: u64 = 0x0030;
    /// `ULandscapeLayerInfoObject::Hardness` (`f32`, prop `0x0B8AA110`).
    pub const LLIO_HARDNESS: u64 = 0x0038;
    /// `ULandscapeLayerInfoObject::LayerUsageDebugColor` (`FLinearColor` 16B, prop `0x0B8AA0D0`).
    pub const LLIO_DEBUG_COLOR: u64 = 0x003C;
    /// `ULandscapeLayerInfoObject::BlendMethod` (`u8`, prop `0x0B8A9D20`).
    pub const LLIO_BLEND_METHOD: u64 = 0x004C;
    /// `ULandscapeLayerInfoObject::BlendGroup` (`FName` 8B, prop `0x0B8A9CE0`).
    pub const LLIO_BLEND_GROUP: u64 = 0x0050;

    // --- ULandscapeGrassType (UHT PropPointers @ 0x0B88F240, size = 0x60) ---
    /// `ULandscapeGrassType::GrassVarieties` (`TArray<FGrassVariety>`, prop `0x0B88F380`).
    pub const LGT_GRASS_VARIETIES: u64 = 0x0028;
    /// `ULandscapeGrassType::bEnableDensityScaling` (bit `0x01`, SetBitFunc `0x024E6680`: `or dword ptr [rcx+38h], 1`).
    pub const LGT_ENABLE_DENSITY_SCALING: u64 = 0x0038;
    /// `ULandscapeGrassType::StateHash` (`u32`, prop `0x0B88F400`).
    pub const LGT_STATE_HASH: u64 = 0x003C;
    /// `ULandscapeGrassType::GrassMesh` (legacy single-variety `UStaticMesh*`, prop `0x0B88F440`).
    pub const LGT_LEGACY_GRASS_MESH: u64 = 0x0040;
    /// `ULandscapeGrassType::GrassDensity` (legacy `f32`, prop `0x0B88F2A0`).
    pub const LGT_LEGACY_GRASS_DENSITY: u64 = 0x0048;
    /// `ULandscapeGrassType::PlacementJitter` (legacy `f32`, prop `0x0B88F2D8`).
    pub const LGT_LEGACY_PLACEMENT_JITTER: u64 = 0x004C;
    /// `ULandscapeGrassType::StartCullDistance` (legacy `i32`, prop `0x0B88F310`).
    pub const LGT_LEGACY_START_CULL_DISTANCE: u64 = 0x0050;
    /// `ULandscapeGrassType::EndCullDistance` (legacy `i32`, prop `0x0B88F348`).
    pub const LGT_LEGACY_END_CULL_DISTANCE: u64 = 0x0054;
    /// `ULandscapeGrassType::RandomRotation` (legacy `bool`, SetBitFunc `0x02004200`).
    pub const LGT_LEGACY_RANDOM_ROTATION: u64 = 0x0058;
    /// `ULandscapeGrassType::AlignToSurface` (legacy `bool`, SetBitFunc `0x030A6030`).
    pub const LGT_LEGACY_ALIGN_TO_SURFACE: u64 = 0x0059;
    /// `ULandscapeGrassType::LayerID` (`i32`, prop `0x0B88F200`).
    pub const LGT_LAYER_ID: u64 = 0x005C;

    // --- FGrassVariety (FStructParams @ 0x0DAE4278, sizeof = 0x230, align = 8) ---
    /// `sizeof(FGrassVariety)` (verified @ `0x0DAE4278` `+0x28 = 0x0230_002A`).
    pub const GV_STRIDE: u64 = 0x0230;
    /// `FGrassVariety::GrassMesh` (`UStaticMesh*`, prop `0x0B88CA30`).
    pub const GV_GRASS_MESH: u64 = 0x0000;
    /// `FGrassVariety::OverrideMaterials` (`TArray<UMaterialInterface*>`, prop `0x0B88CAB0`).
    pub const GV_OVERRIDE_MATERIALS: u64 = 0x0008;
    /// `FGrassVariety::GrassDensity.Default` (`FPerPlatformFloat` `f32`, prop `0x0B88CAF0`).
    pub const GV_GRASS_DENSITY: u64 = 0x0018;
    /// `FGrassVariety::GrassDensityQuality.Default` (`FPerQualityLevelFloat` `+0x20` + `Default` `+0x10`).
    pub const GV_GRASS_DENSITY_QUALITY_DEFAULT: u64 = 0x0030;
    /// `FGrassVariety::bUseGrid` (`bool`, SetBitFunc `0x01BD7280`: `mov byte ptr [rcx+88h], 1`).
    pub const GV_USE_GRID: u64 = 0x0088;
    /// `FGrassVariety::PlacementJitter` (`f32`, prop `0x0B88C9B0`).
    pub const GV_PLACEMENT_JITTER: u64 = 0x008C;
    /// `FGrassVariety::MinDrawDistance.Default` (`FPerPlatformInt` `i32`, prop `0x0B88C9F0`).
    pub const GV_MIN_DRAW_DISTANCE: u64 = 0x0090;
    /// `FGrassVariety::StartCullDistance.Default` (`FPerPlatformInt` `i32`, prop `0x0B88C870`).
    pub const GV_START_CULL_DISTANCE: u64 = 0x0100;
    /// `FGrassVariety::EndCullDistance.Default` (`FPerPlatformInt` `i32`, prop `0x0B88C8F0`).
    pub const GV_END_CULL_DISTANCE: u64 = 0x0170;
    /// `FGrassVariety::MinLOD` (`i32`, prop `0x0B88C770`).
    pub const GV_MIN_LOD: u64 = 0x01E0;
    /// `FGrassVariety::AllowedDensityRange` (`FFloatInterval` `[f32; 2]`, prop `0x0B88C7B0`).
    pub const GV_ALLOWED_DENSITY_RANGE: u64 = 0x01E4;
    /// `FGrassVariety::Scaling` (`EGrassScaling` u8: `0=Uniform, 1=Free, 2=LockXY`, prop `0x0B88C630`).
    pub const GV_SCALING: u64 = 0x01EC;
    /// `FGrassVariety::ScaleX` (`FFloatInterval` `[f32; 2]`, prop `0x0B88C670`).
    pub const GV_SCALE_X: u64 = 0x01F0;
    /// `FGrassVariety::ScaleY` (`FFloatInterval` `[f32; 2]`, prop `0x0B88C6B0`).
    pub const GV_SCALE_Y: u64 = 0x01F8;
    /// `FGrassVariety::ScaleZ` (`FFloatInterval` `[f32; 2]`, prop `0x0B88C6F0`).
    pub const GV_SCALE_Z: u64 = 0x0200;
    /// `FGrassVariety::bWeightAttenuatesMaxScale` (`bool`, SetBitFunc `0x047FBF50`).
    pub const GV_WEIGHT_ATTENUATES_MAX_SCALE: u64 = 0x0208;
    /// `FGrassVariety::MaxScaleWeightAttenuation` (`f32`, prop `0x0B88C570`).
    pub const GV_MAX_SCALE_WEIGHT_ATTENUATION: u64 = 0x020C;
    /// `FGrassVariety::RandomRotation` (`bool`, SetBitFunc `0x04420BB0`).
    pub const GV_RANDOM_ROTATION: u64 = 0x0210;
    /// `FGrassVariety::AlignToSurface` (`bool`, SetBitFunc `0x04420BC0`).
    pub const GV_ALIGN_TO_SURFACE: u64 = 0x0211;
    /// `FGrassVariety::bAlignToTriangleNormals` (`bool`, SetBitFunc `0x049B4900`).
    pub const GV_ALIGN_TO_TRIANGLE_NORMALS: u64 = 0x0212;
    /// `FGrassVariety::bCastDynamicShadow` (`bool`, SetBitFunc `0x04443760`).
    pub const GV_CAST_DYNAMIC_SHADOW: u64 = 0x0217;
    /// `FGrassVariety::SurfaceFilter` (`EGrassSurfaceFilter` u8: `0=None, 1=UpFacing, 2=DownFacing, 3=All`, prop `0x0B88F510`).
    pub const GV_SURFACE_FILTER: u64 = 0x022C;

    // --- TMap<FName, ULandscapeGrassType*> layout (disasm 0x049BBA0E..0x049BBAD9 & 0x015A6B60) ---
    /// `TSet::Elements.Data` (`TSetElement*`, stride `0x18`).
    pub const TMAP_ELEMENTS_DATA: u64 = 0x00;
    /// `TSet::Elements.ArrayNum` (`i32`, disasm `0x049BBA0E`).
    pub const TMAP_ELEMENTS_NUM: u64 = 0x08;
    /// `TSet::Elements.AllocationFlags.InlineData[4]` (128 bits inline, disasm `0x015A6B6C`).
    pub const TMAP_ALLOC_INLINE: u64 = 0x10;
    /// `TSet::Elements.AllocationFlags.SecondaryData` (`u32*` if non-null, disasm `0x015A6B85`).
    pub const TMAP_ALLOC_SECONDARY: u64 = 0x20;
    /// `TSet::Elements.AllocationFlags.NumBits` (`i32`, disasm `0x049BBA5A`).
    pub const TMAP_ALLOC_NUM_BITS: u64 = 0x28;
    /// `TSet::Elements.NumFreeIndices` (`i32`, disasm `0x049BBA15`).
    pub const TMAP_NUM_FREE_INDICES: u64 = 0x34;
    /// `sizeof(TSetElement<TPair<FName, ULandscapeGrassType*>>)` (`3 * 8 = 0x18`, disasm `0x049BBA8B..92`).
    pub const TMAP_NAME_PTR_STRIDE: u64 = 0x18;
    /// Offset of `FName Key` inside `TSetElement`.
    pub const TMAP_NAME_PTR_KEY: u64 = 0x00;
    /// Offset of `ULandscapeGrassType* Value` inside `TSetElement` (disasm `0x049BBA92`).
    pub const TMAP_NAME_PTR_VALUE: u64 = 0x08;

    // --- UHierarchicalInstancedStaticMeshComponent (client-verified +0x10 vs server SDK) ---
    /// `UHierarchicalInstancedStaticMeshComponent::TranslatedInstanceSpaceOrigin` (`FVector3d`, prop `0x0AFD2850`).
    pub const HISM_TRANSLATED_INSTANCE_SPACE_ORIGIN: u64 = 0x0C70;
    /// `UHierarchicalInstancedStaticMeshComponent::InstanceCountToRender` (`i32`, prop `0x0AFD11A8`).
    pub const HISM_INSTANCE_COUNT_TO_RENDER: u64 = 0x0D68;
}

pub use clutter::{
    default_beach_clutter_rules, diagnose_ism_clutter_component, generate_landscape_clutter, ClutterDropReason,
    ClutterInstance, ClutterKind, ClutterScatterRule, ClutterWeightMask, IsmClutterDiagnostic, LandscapeClutterBatch,
    MIN_CLUTTER_END_CULL_CM,
};
pub use grass::{
    read_grass_type_varieties, read_landscape_grass_slice_count, read_landscape_grass_varieties,
    recommended_clutter_proj_ratio_sq, GrassScalingMode, GrassSurfaceFilter, LandscapeGrassVarietyDesc,
};
pub use heightfield::{
    diagnose_chaos_heightfield, read_chaos_heightfield_mesh, read_chaos_heightfield_mesh_step,
    read_landscape_proxy_components, read_landscape_proxy_foliage_components, read_landscape_proxy_material,
    read_landscape_tile_mesh, resolve_landscape_render_component,
};
pub use weightmap::{
    is_data_mask_layer_name, map_weightmap_subsection_texel, quantize_normalized_weights_u8,
    read_landscape_weightmap_component, read_landscape_weightmap_tile, synthesize_elevation_slope_weightmap,
    LandscapeLayerKind, LandscapeWeightmapTile, WeightmapLayerInfo,
};
