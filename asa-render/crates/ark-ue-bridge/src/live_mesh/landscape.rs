//! Chaos 16-bit FHeightField, ULandscapeComponent heightmap/weightmap extraction,
//! multi-layer splat packing, ULandscapeGrassType / FGrassVariety parsing, and
//! deterministic weightmap-driven beach/ground clutter scattering.
//!
//! All struct offsets in this module are binary-verified against `ArkAscended.exe`
//! (ARK 98.15, Steam BuildID 26821536, UE 5.8.3, PE `TimeDateStamp = 0x8B49AECB`)
//! via UHT `FPropertyParams` / `FStructParams` tables and direct x86-64 disassembly.

use crate::extract::is_valid_user_range;
use crate::{LandscapeTilePod, MemoryReader, TransformPod};

use super::ism::{read_fname, read_object_name};
use super::material_vt::{decode_mip_to_rgba8, read_texture2d_mip};
use super::{LandscapeMeshData, PixelFormatKind, ReaderExt};

/// Chaos::FHeightField offsets verified against ArkAscended.exe 98.15:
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
/// GrassType, and Foliage/HISM memory offsets.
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

/// Maximum number of landscape paint layers unpacked into the dual `RGBA8` GPU splat maps (`splat0` + `splat1`).
pub const MAX_WEIGHTMAP_LAYERS: usize = 8;

/// Diagnostic summary of a `ULandscapeHeightfieldCollisionComponent`'s `HeightfieldRef -> Chaos::FHeightField`.
pub fn diagnose_chaos_heightfield(reader: &impl MemoryReader, hf_ref_ptr: u64) -> String {
    if !is_valid_user_range(hf_ref_ptr, 0x40) {
        return format!("hf_ref={hf_ref_ptr:#x} invalid");
    }
    let Some(hf_ptr) = reader.read_u64(hf_ref_ptr + HF_REF_GEOMETRY_PTR) else {
        return format!("hf_ref={hf_ref_ptr:#x} unreadable");
    };
    if !is_valid_user_range(hf_ptr, 0xB0) {
        return format!("hf_ptr={hf_ptr:#x} invalid");
    }
    let heights = reader.read_tarray_header(hf_ptr + HF_HEIGHTS_TARRAY);
    let sx = reader.read_f64(hf_ptr + HF_SCALE_XYZ).unwrap_or(f64::NAN);
    let sy = reader.read_f64(hf_ptr + HF_SCALE_XYZ + 8).unwrap_or(f64::NAN);
    let sz = reader.read_f64(hf_ptr + HF_SCALE_XYZ + 16).unwrap_or(f64::NAN);
    let min_v = reader.read_f64(hf_ptr + HF_MIN_VALUE).unwrap_or(f64::NAN);
    let max_v = reader.read_f64(hf_ptr + HF_MAX_VALUE).unwrap_or(f64::NAN);
    let rows = reader.read_u16_le(hf_ptr + HF_NUM_ROWS).unwrap_or(0);
    let cols = reader.read_u16_le(hf_ptr + HF_NUM_COLS).unwrap_or(0);
    let hpu = reader.read_f64(hf_ptr + HF_HEIGHT_PER_UNIT).unwrap_or(f64::NAN);
    format!(
        "hf={hf_ptr:#x} rows={rows} cols={cols} heights={:?} scale=[{sx:.2},{sy:.2},{sz:.4}] min={min_v:.1} max={max_v:.1} hpu={hpu:.6}",
        heights.map(|h| (h.data, h.num))
    )
}

/// Extracts a real terrain triangle mesh from a live `ULandscapeHeightfieldCollisionComponent`'s
/// CPU-resident `Chaos::FHeightField` (16-bit heights, exact world scale, smooth normals).
/// Coordinates are already scaled by `Chaos::FHeightField::Scale`, so the caller transforms by
/// `ComponentToWorld` rotation + translation ONLY (unit scale).
pub fn read_chaos_heightfield_mesh(reader: &impl MemoryReader, tile: &LandscapeTilePod) -> Option<LandscapeMeshData> {
    read_chaos_heightfield_mesh_step(reader, tile, 0)
}

/// Extracts a real terrain triangle mesh from a live `ULandscapeHeightfieldCollisionComponent`'s
/// CPU-resident `Chaos::FHeightField` with an optional grid stride (`0` = auto `1` or `2`).
pub fn read_chaos_heightfield_mesh_step(
    reader: &impl MemoryReader,
    tile: &LandscapeTilePod,
    requested_step: usize,
) -> Option<LandscapeMeshData> {
    let hf_ref_ptr = tile.heightmap_texture_ptr;
    if !is_valid_user_range(hf_ref_ptr, 0x40) {
        return None;
    }
    let hf_ptr = reader.read_u64(hf_ref_ptr + HF_REF_GEOMETRY_PTR)?;
    if !is_valid_user_range(hf_ptr, 0xB0) {
        return None;
    }
    let heights_arr = reader.read_tarray_header(hf_ptr + HF_HEIGHTS_TARRAY)?;
    let num_rows = usize::from(reader.read_u16_le(hf_ptr + HF_NUM_ROWS)?);
    let num_cols = usize::from(reader.read_u16_le(hf_ptr + HF_NUM_COLS)?);
    if !(2..=513).contains(&num_rows) || !(2..=513).contains(&num_cols) {
        return None;
    }
    let total_samples = num_rows.checked_mul(num_cols)?;
    if (heights_arr.num as usize) < total_samples {
        return None;
    }
    let scale_x = reader.read_f64(hf_ptr + HF_SCALE_XYZ)?;
    let scale_y = reader.read_f64(hf_ptr + HF_SCALE_XYZ + 8)?;
    let scale_z = reader.read_f64(hf_ptr + HF_SCALE_XYZ + 16)?;
    if !scale_x.is_finite()
        || !scale_y.is_finite()
        || !scale_z.is_finite()
        || scale_x.abs() < 1e-4
        || scale_y.abs() < 1e-4
    {
        return None;
    }
    let min_val = reader.read_f64(hf_ptr + HF_MIN_VALUE).unwrap_or(-32768.0);
    let height_per_unit = reader.read_f64(hf_ptr + HF_HEIGHT_PER_UNIT).unwrap_or(1.0);
    let use_min_hpu = min_val.is_finite() && height_per_unit.is_finite() && height_per_unit > 0.0;

    let raw_bytes_len = total_samples * 2;
    if !is_valid_user_range(heights_arr.data, raw_bytes_len) {
        return None;
    }
    let mut raw = vec![0u8; raw_bytes_len];
    if !reader.read_bytes(heights_arr.data, &mut raw) {
        return None;
    }

    let step = if requested_step >= 1 {
        requested_step
    } else if num_rows > 96 || num_cols > 96 {
        2
    } else {
        1
    };
    let mut xs: Vec<usize> = (0..num_cols).step_by(step).collect();
    if *xs.last().unwrap() != num_cols - 1 {
        xs.push(num_cols - 1);
    }
    let mut ys: Vec<usize> = (0..num_rows).step_by(step).collect();
    if *ys.last().unwrap() != num_rows - 1 {
        ys.push(num_rows - 1);
    }
    let nx = xs.len();
    let ny = ys.len();

    let mut positions = Vec::with_capacity(nx * ny);
    let mut uvs = Vec::with_capacity(nx * ny);
    let mut min_local = [f32::INFINITY; 3];
    let mut max_local = [f32::NEG_INFINITY; 3];
    for &row in &ys {
        for &col in &xs {
            let idx = row * num_cols + col;
            let h16 = u16::from_le_bytes([raw[idx * 2], raw[idx * 2 + 1]]);
            let unscaled_h = if use_min_hpu {
                min_val + f64::from(h16) * height_per_unit
            } else {
                f64::from(h16) - 32768.0
            };
            let px = (col as f64 * scale_x) as f32;
            let py = (row as f64 * scale_y) as f32;
            let pz = (unscaled_h * scale_z) as f32;
            let p = [px, py, pz];
            for k in 0..3 {
                min_local[k] = min_local[k].min(p[k]);
                max_local[k] = max_local[k].max(p[k]);
            }
            positions.push(p);
            uvs.push([
                (tile.section_base_x as f32 + col as f32) * 0.25,
                (tile.section_base_y as f32 + row as f32) * 0.25,
            ]);
        }
    }

    let mut normals = Vec::with_capacity(nx * ny);
    for iy in 0..ny {
        let y0 = iy.saturating_sub(1);
        let y1 = (iy + 1).min(ny - 1);
        for ix in 0..nx {
            let x0 = ix.saturating_sub(1);
            let x1 = (ix + 1).min(nx - 1);
            let p_x0 = positions[iy * nx + x0];
            let p_x1 = positions[iy * nx + x1];
            let p_y0 = positions[y0 * nx + ix];
            let p_y1 = positions[y1 * nx + ix];
            let dx = (p_x1[0] - p_x0[0]).abs().max(1.0);
            let dy = (p_y1[1] - p_y0[1]).abs().max(1.0);
            let dz_dx = (p_x1[2] - p_x0[2]) / dx;
            let dz_dy = (p_y1[2] - p_y0[2]) / dy;
            let n = [-dz_dx, -dz_dy, 1.0f32];
            let inv = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt().recip();
            normals.push([n[0] * inv, n[1] * inv, n[2] * inv]);
        }
    }

    let mut indices = Vec::with_capacity((nx - 1) * (ny - 1) * 6);
    for iy in 0..(ny - 1) {
        for ix in 0..(nx - 1) {
            let i00 = (iy * nx + ix) as u32;
            let i10 = (iy * nx + ix + 1) as u32;
            let i01 = ((iy + 1) * nx + ix) as u32;
            let i11 = ((iy + 1) * nx + ix + 1) as u32;
            indices.extend_from_slice(&[i00, i01, i10, i10, i01, i11]);
        }
    }

    Some(LandscapeMeshData {
        positions,
        normals,
        uvs,
        indices,
        min_local,
        max_local,
    })
}

/// Extracts a real terrain triangle mesh from a live `ULandscapeComponent` or
/// `ULandscapeHeightfieldCollisionComponent` (`_pad0 == 1` -> Chaos `FHeightField`).
pub fn read_landscape_tile_mesh(
    reader: &impl MemoryReader,
    exe_base: u64,
    tile: &LandscapeTilePod,
) -> Option<LandscapeMeshData> {
    if tile._pad0 == 1 {
        return read_chaos_heightfield_mesh(reader, tile);
    }
    if tile.heightmap_texture_ptr == 0
        || tile.component_size_quads <= 0
        || tile.component_size_quads > 512
        || tile.subsection_size_quads <= 0
        || tile.num_subsections <= 0
        || tile.num_subsections > 4
    {
        return None;
    }
    let mip = read_texture2d_mip(reader, exe_base, tile.heightmap_texture_ptr, 2048)?;
    if !matches!(
        mip.format,
        PixelFormatKind::Bgra8 | PixelFormatKind::Rgba8 | PixelFormatKind::G16
    ) {
        return None;
    }
    let fmt = mip.format;
    let w = mip.width as usize;
    let h = mip.height as usize;

    let comp_quads = tile.component_size_quads as usize;
    let sub_quads = tile.subsection_size_quads as usize;
    let num_subs = tile.num_subsections as usize;
    let sub_verts = sub_quads + 1;

    // HeightmapScaleBias: (ScaleU, ScaleV, BiasU, BiasV) in normalized [0, 1] UV space.
    let [sx, sy, bx, by] = tile.heightmap_scale_bias;
    if !sx.is_finite() || !sy.is_finite() || !bx.is_finite() || !by.is_finite() {
        return None;
    }

    // Downsample step=2 for large 127+ quad components to keep GPU terrain raster <0.3 ms.
    let step = if comp_quads > 64 { 2 } else { 1 };
    let mut xs: Vec<usize> = (0..=comp_quads).step_by(step).collect();
    if *xs.last().unwrap() != comp_quads {
        xs.push(comp_quads);
    }
    let mut ys: Vec<usize> = (0..=comp_quads).step_by(step).collect();
    if *ys.last().unwrap() != comp_quads {
        ys.push(comp_quads);
    }
    let nx = xs.len();
    let ny = ys.len();

    let sample_height = |qx: usize, qy: usize| -> f32 {
        // Map component quad coord -> subsection index + local subsection vertex coord.
        let sub_x = (qx / sub_quads).min(num_subs - 1);
        let sub_y = (qy / sub_quads).min(num_subs - 1);
        let lx = qx - sub_x * sub_quads;
        let ly = qy - sub_y * sub_quads;
        // Subsection UV offset in UE5: each subsection occupies sub_verts texels.
        let tex_x_f = bx * (w as f64) + (sub_x * sub_verts + lx) as f64 * (sx * (w as f64));
        let tex_y_f = by * (h as f64) + (sub_y * sub_verts + ly) as f64 * (sy * (h as f64));
        let tx = (tex_x_f.round() as isize).clamp(0, (w - 1) as isize) as usize;
        let ty = (tex_y_f.round() as isize).clamp(0, (h - 1) as isize) as usize;
        let h16 = match fmt {
            PixelFormatKind::Bgra8 => {
                let off = (ty * w + tx) * 4;
                (u16::from(mip.bytes[off + 2]) << 8) | u16::from(mip.bytes[off + 1])
            }
            PixelFormatKind::Rgba8 => {
                let off = (ty * w + tx) * 4;
                (u16::from(mip.bytes[off]) << 8) | u16::from(mip.bytes[off + 1])
            }
            PixelFormatKind::G16 => {
                let off = (ty * w + tx) * 2;
                u16::from_le_bytes([mip.bytes[off], mip.bytes[off + 1]])
            }
            _ => 32768,
        };
        // UE5 LANDSCAPE_ZSCALE = 1 / 128 in component local units (before ComponentToWorld scale).
        (f32::from(h16) - 32768.0) * (1.0 / 128.0)
    };

    let mut positions = Vec::with_capacity(nx * ny);
    let mut uvs = Vec::with_capacity(nx * ny);
    let mut min_local = [f32::INFINITY; 3];
    let mut max_local = [f32::NEG_INFINITY; 3];
    for &qy in &ys {
        for &qx in &xs {
            let z = sample_height(qx, qy);
            let p = [qx as f32, qy as f32, z];
            for k in 0..3 {
                min_local[k] = min_local[k].min(p[k]);
                max_local[k] = max_local[k].max(p[k]);
            }
            positions.push(p);
            uvs.push([
                (tile.section_base_x as f32 + qx as f32) * 0.25,
                (tile.section_base_y as f32 + qy as f32) * 0.25,
            ]);
        }
    }

    // Smooth finite-difference local normals (accounting for component XYZ scale ratio).
    let scale_x = tile.transform.scale_xyz[0].abs().max(1.0) as f32;
    let scale_y = tile.transform.scale_xyz[1].abs().max(1.0) as f32;
    let scale_z = tile.transform.scale_xyz[2].abs().max(1.0) as f32;
    let mut normals = Vec::with_capacity(nx * ny);
    for iy in 0..ny {
        let y0 = iy.saturating_sub(1);
        let y1 = (iy + 1).min(ny - 1);
        let dy = (ys[y1] - ys[y0]).max(1) as f32 * scale_y;
        for ix in 0..nx {
            let x0 = ix.saturating_sub(1);
            let x1 = (ix + 1).min(nx - 1);
            let dx = (xs[x1] - xs[x0]).max(1) as f32 * scale_x;
            let dz_dx = (positions[iy * nx + x1][2] - positions[iy * nx + x0][2]) * scale_z / dx;
            let dz_dy = (positions[y1 * nx + ix][2] - positions[y0 * nx + ix][2]) * scale_z / dy;
            let n = [-dz_dx, -dz_dy, 1.0f32];
            let inv = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt().recip();
            normals.push([n[0] * inv, n[1] * inv, n[2] * inv]);
        }
    }

    let mut indices = Vec::with_capacity((nx - 1) * (ny - 1) * 6);
    for iy in 0..(ny - 1) {
        for ix in 0..(nx - 1) {
            let i00 = (iy * nx + ix) as u32;
            let i10 = (iy * nx + ix + 1) as u32;
            let i01 = ((iy + 1) * nx + ix) as u32;
            let i11 = ((iy + 1) * nx + ix + 1) as u32;
            // Upward-facing winding in UE left-handed (+X right, +Y forward, +Z up) space.
            indices.extend_from_slice(&[i00, i01, i10, i10, i01, i11]);
        }
    }

    Some(LandscapeMeshData {
        positions,
        normals,
        uvs,
        indices,
        min_local,
        max_local,
    })
}

// ============================================================================
// Multi-Layer Weightmap Extraction & GPU Splat Packing
// ============================================================================

/// Semantic terrain material class derived from a `ULandscapeLayerInfoObject::LayerName`
/// so shaders and clutter rules work consistently across The Island, Scorched Earth,
/// Aberration, Extinction, and mod maps while preserving the exact UE5 layer name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum LandscapeLayerKind {
    DrySand = 0,
    WetSand = 1,
    Grass = 2,
    Rock = 3,
    Dirt = 4,
    Pebbles = 5,
    Snow = 6,
    Other = 7,
}

/// Whether a landscape layer is a UE5 procedural/PCG data mask (`Data_*`,
/// `Mask_*`, `PCG_*`, `bNoWeightBlend`) rather than visual paint. Data masks
/// must stay readable via `splat0`/`splat1` (clutter rules sample e.g.
/// `Data_Wetness`) but never contribute to the visual semantic splat.
pub fn is_data_mask_layer_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("data_") || lower.starts_with("mask_") || lower.starts_with("pcg_")
}

impl LandscapeLayerKind {
    /// Classifies an arbitrary UE5 landscape layer name into a canonical material channel.
    /// Specific material nouns (`wetsand`, `pebble`, `grass`, `dirt`, `rock`, `snow`, `sand`)
    /// take precedence over biome prefixes (`beach`, `shore`, `mountain`, `cliff`) so compound
    /// ARK names like `BeachGrass`, `BeachPebbles`, `CliffDirt`, and `MountainSnow` map cleanly.
    pub fn from_layer_name(name: &str) -> Self {
        // Data masks (`Data_Sandiness`, `Data_Rockiness`, ...) are not visual
        // paint: classify as Other so they never flood a semantic channel.
        // `Data_Wetness` still matches WetSand sampling via the
        // `Other && name.contains("wetness")` arm in `sample_kind_weight`.
        if is_data_mask_layer_name(name) {
            return Self::Other;
        }
        let lower = name.to_ascii_lowercase();
        // Wet/tidal/submerged sand MUST be tested before dry sand.
        if lower.contains("wetsand")
            || lower.contains("wet_sand")
            || lower.contains("sand_wet")
            || lower.contains("tidal")
            || lower.contains("underwater")
            || lower.contains("seabed")
            || lower.contains("oceanfloor")
            || lower.contains("ocean_floor")
            || lower.contains("seafloor")
        {
            return Self::WetSand;
        }
        // Pebbles/gravel/shingle tested before generic rock/sand/beach.
        // Stage 3E.2: The Island coastal paint layers include `Cliff_Talus_Gravel`
        // and `Riverbed` — riverbed/talus gravel is exactly where UE5 places
        // shoreline pebbles/stones, so it must classify as Pebbles (previously
        // `Riverbed` fell through to Other and never matched any clutter kind).
        if lower.contains("pebble")
            || lower.contains("gravel")
            || lower.contains("shingle")
            || lower.contains("cobble")
            || lower.contains("scree")
            || lower.contains("rubble")
            || lower.contains("shell")
            || lower.contains("riverbed")
            || lower.contains("talus")
        {
            return Self::Pebbles;
        }
        if lower.contains("snow")
            || lower.contains("ice")
            || lower.contains("frost")
            || lower.contains("glacier")
            || lower.contains("tundra")
        {
            return Self::Snow;
        }
        if lower.contains("grass")
            || lower.contains("meadow")
            || lower.contains("turf")
            || lower.contains("moss")
            || lower.contains("jungle")
            || lower.contains("fern")
            || lower.contains("foliage")
            || lower.contains("lawn")
        {
            return Self::Grass;
        }
        if lower.contains("dirt")
            || lower.contains("mud")
            || lower.contains("soil")
            || lower.contains("loam")
            || lower.contains("earth")
            || lower.contains("clay")
            || lower.contains("forestfloor")
            || lower.contains("forest_floor")
            || lower.contains("path")
            || lower.contains("trail")
        {
            return Self::Dirt;
        }
        if lower.contains("rock")
            || lower.contains("cliff")
            || lower.contains("stone")
            || lower.contains("crag")
            || lower.contains("slate")
            || lower.contains("granite")
            || lower.contains("boulder")
            || lower.contains("shale")
            || lower.contains("obsidian")
        {
            return Self::Rock;
        }
        if lower.contains("shoreline") || lower.contains("shore") {
            return Self::WetSand;
        }
        if lower.contains("sand") || lower.contains("beach") || lower.contains("dune") {
            return Self::DrySand;
        }
        if lower.contains("mountain") {
            return Self::Rock;
        }
        Self::Other
    }

    /// Maps the semantic layer kind into the compact 4-channel beach/island GPU blend channel:
    /// `0 = R (DrySand/Pebbles)`, `1 = G (WetSand)`, `2 = B (Grass/Dirt)`, `3 = A (Rock/Snow/Other)`.
    #[inline]
    pub const fn semantic_rgba_channel(self) -> usize {
        match self {
            Self::DrySand | Self::Pebbles => 0,
            Self::WetSand => 1,
            Self::Grass | Self::Dirt => 2,
            Self::Rock | Self::Snow | Self::Other => 3,
        }
    }
}

/// Per-layer metadata unpacked from `ULandscapeComponent::WeightmapLayerAllocations`
/// and `ULandscapeLayerInfoObject`.
#[derive(Clone, Debug, PartialEq)]
pub struct WeightmapLayerInfo {
    /// Exact resolved `FName` from `ULandscapeLayerInfoObject::LayerName` (`+0x28`),
    /// or a deterministic fallback `"Layer_<index>"` if `GNamePool` was unavailable.
    pub layer_name: String,
    /// Semantic material class for cross-map shader and clutter rules.
    pub layer_kind: LandscapeLayerKind,
    /// Live `ULandscapeLayerInfoObject*` pointer.
    pub layer_info_ptr: u64,
    /// Live `UPhysicalMaterial*` pointer (`+0x30`), `0` if unset.
    pub phys_material_ptr: u64,
    /// `ULandscapeLayerInfoObject::Hardness` (`+0x38`, `[0.0, 1.0]`).
    pub hardness: f32,
    /// `ULandscapeLayerInfoObject::BlendMethod` (`+0x4C`).
    pub blend_method: u8,
    /// Source index into `ULandscapeComponent::WeightmapTextures` (`+0x7D0`).
    pub texture_index: u8,
    /// Source RGBA channel (`0 = R, 1 = G, 2 = B, 3 = A`) inside the source weightmap texture.
    pub channel: u8,
    /// Whether the source `UTexture2D` had CPU-readable mip data.
    pub source_readable: bool,
}

/// Compact GPU-ready per-component landscape weightmap tile supporting up to 8 normalized
/// paint layers across two `RGBA8` splat textures (`splat0_rgba8` for layers `0..4`,
/// `splat1_rgba8` for layers `4..8`) plus a 4-channel semantic splat texture for fast
/// standard shaders (`R=DrySand/Pebbles, G=WetSand, B=Grass/Dirt, A=Rock/Snow`).
#[derive(Clone, Debug)]
pub struct LandscapeWeightmapTile {
    /// Live `ULandscapeComponent*` pointer from which weightmaps were extracted.
    pub landscape_component_ptr: u64,
    /// Owning `ALandscapeProxy*` pointer (`OuterPrivate +0x20`), `0` if unavailable.
    pub landscape_proxy_ptr: u64,
    /// Component `SectionBaseX` / `SectionBaseY` in landscape quad units.
    pub section_base_x: i32,
    pub section_base_y: i32,
    /// Component grid parameters (`component_size_quads = num_subsections * subsection_size_quads`).
    pub component_size_quads: u32,
    pub subsection_size_quads: u32,
    pub num_subsections: u32,
    /// Raw UE5 `WeightmapScaleBias` (`ScaleU, ScaleV, BiasU, BiasV`) and `WeightmapSubsectionOffset`.
    pub weightmap_scale_bias: [f64; 4],
    pub weightmap_subsection_offset: f32,
    /// Output splat map dimensions in texels (`width = height = component_size_quads + 1` or downsampled).
    pub width: u32,
    pub height: u32,
    /// Ordered metadata table for layers `0..layers.len()` (at most `MAX_WEIGHTMAP_LAYERS = 8`).
    pub layers: Vec<WeightmapLayerInfo>,
    /// Tightly packed `RGBA8` (`width * height * 4` bytes) holding normalized weights for layers `0..4`.
    pub splat0_rgba8: Vec<u8>,
    /// Optional tightly packed `RGBA8` (`width * height * 4` bytes) holding normalized weights for layers `4..8`.
    /// Empty when `layers.len() <= 4`.
    pub splat1_rgba8: Vec<u8>,
    /// Tightly packed `RGBA8` (`width * height * 4` bytes) folding all active layers into the
    /// 4 semantic channels (`R=DrySand/Pebbles, G=WetSand, B=Grass/Dirt, A=Rock/Snow`), summing to 255 per texel.
    pub semantic_splat_rgba8: Vec<u8>,
    /// Number of distinct `WeightmapTextures` slots referenced by allocations.
    pub referenced_texture_count: u32,
    /// Number of referenced textures whose CPU/mip bytes were successfully decoded.
    pub readable_texture_count: u32,
    /// `true` if any texel or missing texture required fail-closed fallback normalization.
    pub used_fallback_weights: bool,
}

impl LandscapeWeightmapTile {
    /// Returns normalized weights `[f32; 8]` at integer splat texel `(x, y)` (clamped to bounds).
    pub fn weights_at_texel(&self, x: u32, y: u32) -> [f32; MAX_WEIGHTMAP_LAYERS] {
        let mut out = [0.0f32; MAX_WEIGHTMAP_LAYERS];
        if self.width == 0 || self.height == 0 {
            return out;
        }
        let cx = x.min(self.width - 1) as usize;
        let cy = y.min(self.height - 1) as usize;
        let off = (cy * self.width as usize + cx) * 4;
        if off + 4 <= self.splat0_rgba8.len() {
            for c in 0..4 {
                out[c] = f32::from(self.splat0_rgba8[off + c]) * (1.0 / 255.0);
            }
        }
        if off + 4 <= self.splat1_rgba8.len() {
            for c in 0..4 {
                out[4 + c] = f32::from(self.splat1_rgba8[off + c]) * (1.0 / 255.0);
            }
        }
        out
    }

    /// Bilinearly samples all up-to-8 normalized layer weights at normalized component UV `(u, v) in [0, 1]`.
    pub fn sample_weights_bilinear(&self, u: f32, v: f32) -> [f32; MAX_WEIGHTMAP_LAYERS] {
        if self.width == 0 || self.height == 0 {
            return [0.0; MAX_WEIGHTMAP_LAYERS];
        }
        let fx = u.clamp(0.0, 1.0) * (self.width.saturating_sub(1)) as f32;
        let fy = v.clamp(0.0, 1.0) * (self.height.saturating_sub(1)) as f32;
        let x0 = fx.floor() as u32;
        let y0 = fy.floor() as u32;
        let x1 = (x0 + 1).min(self.width - 1);
        let y1 = (y0 + 1).min(self.height - 1);
        let tx = fx - x0 as f32;
        let ty = fy - y0 as f32;

        let w00 = self.weights_at_texel(x0, y0);
        let w10 = self.weights_at_texel(x1, y0);
        let w01 = self.weights_at_texel(x0, y1);
        let w11 = self.weights_at_texel(x1, y1);

        let mut out = [0.0f32; MAX_WEIGHTMAP_LAYERS];
        let a = (1.0 - tx) * (1.0 - ty);
        let b = tx * (1.0 - ty);
        let c = (1.0 - tx) * ty;
        let d = tx * ty;
        for i in 0..MAX_WEIGHTMAP_LAYERS {
            out[i] = w00[i] * a + w10[i] * b + w01[i] * c + w11[i] * d;
        }
        out
    }

    /// Bilinearly samples the summed normalized weight of all layers matching `kind` at `(u, v) in [0, 1]`.
    ///
    /// Stage 3E.2: `DrySand` samples the whole dry-beach family — `DrySand` **and**
    /// `Pebbles` — because both already share semantic splat channel `R`
    /// (`semantic_rgba_channel`), and The Island's beach pebble/stone clutter lives
    /// on the `Cliff_Talus_Gravel`/`Riverbed` (Pebbles) paint layers, not only on
    /// `Beach_Sands` (DrySand). Exact-kind matching here previously made every
    /// DrySand beach rule miss gravel/riverbed weight entirely (`zero_inst`).
    pub fn sample_kind_weight(&self, u: f32, v: f32, kind: LandscapeLayerKind) -> f32 {
        let w = self.sample_weights_bilinear(u, v);
        let mut sum = 0.0f32;
        for (i, layer) in self.layers.iter().enumerate() {
            if i >= MAX_WEIGHTMAP_LAYERS {
                continue;
            }
            let matches = match kind {
                LandscapeLayerKind::DrySand => {
                    layer.layer_kind == LandscapeLayerKind::DrySand || layer.layer_kind == LandscapeLayerKind::Pebbles
                }
                // Stage 3H.2: The Island paints no `WetSand` layer at all (its
                // shoreline is `Beach_Sands` + `Cliff_Talus_Gravel`/`Riverbed`
                // + the `Data_Wetness` data layer), so an exact-kind WetSand
                // sample is identically 0 on every coastal tile and every
                // shoreline-rock rule zeroed (`zero_inst`). WetSand therefore
                // samples the whole shoreline family: wet sand, gravel/riverbed
                // pebbles, and the wetness data layer. The per-rule height
                // gate still keeps spawns at/above the waterline band.
                LandscapeLayerKind::WetSand => {
                    layer.layer_kind == LandscapeLayerKind::WetSand
                        || layer.layer_kind == LandscapeLayerKind::Pebbles
                        || (layer.layer_kind == LandscapeLayerKind::Other
                            && layer.layer_name.to_ascii_lowercase().contains("wetness"))
                }
                _ => layer.layer_kind == kind,
            };
            if matches {
                sum += w[i];
            }
        }
        sum.clamp(0.0, 1.0)
    }

    /// Bilinearly samples a specific layer by case-insensitive exact or substring name match.
    pub fn sample_layer_weight_by_name(&self, u: f32, v: f32, layer_name: &str) -> f32 {
        let w = self.sample_weights_bilinear(u, v);
        let needle = layer_name.to_ascii_lowercase();
        let mut sum = 0.0f32;
        for (i, layer) in self.layers.iter().enumerate() {
            if i < MAX_WEIGHTMAP_LAYERS {
                let hay = layer.layer_name.to_ascii_lowercase();
                if hay == needle || hay.contains(&needle) {
                    sum += w[i];
                }
            }
        }
        sum.clamp(0.0, 1.0)
    }
}

/// Resolves the live `ULandscapeComponent*` pointer from a `LandscapeTilePod`.
///
/// - When `tile._pad0 == 0`, `tile.component_ptr` is already a `ULandscapeComponent*`.
/// - When `tile._pad0 == 1`, `tile.component_ptr` is a `ULandscapeHeightfieldCollisionComponent*`,
///   and this follows `RenderComponentRef` (`+0x0730`, verified at `0x049B4DD5`) to the paired
///   `ULandscapeComponent*`.
pub fn resolve_landscape_render_component(reader: &impl MemoryReader, tile: &LandscapeTilePod) -> Option<u64> {
    if tile._pad0 == 0 {
        return is_valid_user_range(tile.component_ptr, 0x800).then_some(tile.component_ptr);
    }
    if !is_valid_user_range(tile.component_ptr, 0x770) {
        return None;
    }
    let render_comp = reader.read_u64(tile.component_ptr + offsets::COLLISION_RENDER_COMPONENT_REF)?;
    is_valid_user_range(render_comp, 0x800).then_some(render_comp)
}

/// Reads `ALandscapeProxy::LandscapeComponents` (`+0x0688`) into a `Vec<u64>`.
pub fn read_landscape_proxy_components(reader: &impl MemoryReader, proxy_ptr: u64) -> Vec<u64> {
    read_pointer_tarray(reader, proxy_ptr, offsets::PROXY_LANDSCAPE_COMPONENTS, 4096)
}

/// Reads `ALandscapeProxy::FoliageComponents` (`+0x06A8`, `TArray<UHierarchicalInstancedStaticMeshComponent*>`)
/// so ground-clutter grass/pebble/twig HISM components owned by the landscape proxy are never missed.
pub fn read_landscape_proxy_foliage_components(reader: &impl MemoryReader, proxy_ptr: u64) -> Vec<u64> {
    read_pointer_tarray(reader, proxy_ptr, offsets::PROXY_FOLIAGE_COMPONENTS, 4096)
}

/// Reads `ALandscapeProxy::LandscapeMaterial` (`+0x0650`).
pub fn read_landscape_proxy_material(reader: &impl MemoryReader, proxy_ptr: u64) -> Option<u64> {
    if !is_valid_user_range(proxy_ptr, 0x660) {
        return None;
    }
    let mat = reader.read_u64(proxy_ptr + offsets::PROXY_LANDSCAPE_MATERIAL)?;
    is_valid_user_range(mat, 0x40).then_some(mat)
}

fn read_pointer_tarray(reader: &impl MemoryReader, base_ptr: u64, field_offset: u64, cap: usize) -> Vec<u64> {
    if !is_valid_user_range(base_ptr, (field_offset + 16) as usize) {
        return Vec::new();
    }
    let Some(hdr) = reader.read_tarray_header(base_ptr + field_offset) else {
        return Vec::new();
    };
    let count = (hdr.num as usize).min(cap);
    if count == 0 || !is_valid_user_range(hdr.data, count * 8) {
        return Vec::new();
    }
    let mut raw = vec![0u8; count * 8];
    if !reader.read_bytes(hdr.data, &mut raw) {
        return Vec::new();
    }
    raw.chunks_exact(8)
        .map(|c| u64::from_le_bytes(c.try_into().unwrap()))
        .filter(|&p| is_valid_user_range(p, 0x20))
        .collect()
}

fn read_fvector4d(reader: &impl MemoryReader, addr: u64) -> Option<[f64; 4]> {
    let mut buf = [0u8; 32];
    if !reader.read_bytes(addr, &mut buf) {
        return None;
    }
    let f = |o: usize| f64::from_le_bytes(buf[o..o + 8].try_into().unwrap());
    let v = [f(0), f(8), f(16), f(24)];
    v.iter().all(|x| x.is_finite()).then_some(v)
}

/// Maps a component quad coordinate `(qx, qy)` (`0..=component_size_quads`) into exact
/// subsection-clamped texel coordinates `(px, py)` inside a UE5 weightmap texture of size `(tex_w, tex_h)`.
///
/// UE5 stores each subsection as `(subsection_size_quads + 1)` texels with duplicated shared
/// boundary vertices so adjacent subsections never bleed across seams. `WeightmapScaleBias`
/// encodes `(ScaleU, ScaleV, BiasU, BiasV)` with UE5's half-texel center bias (`+0.5 / tex_dim`),
/// and `WeightmapSubsectionOffset` encodes `(subsection_size_quads + 1) / tex_w`.
///
/// Returns `(px, py, sub_min_x, sub_max_x, sub_min_y, sub_max_y)` in texel-center index space
/// `[0, tex_dim - 1]`, guaranteeing bilinear taps stay strictly inside the owning subsection.
pub fn map_weightmap_subsection_texel(
    qx: f64,
    qy: f64,
    subsection_size_quads: usize,
    num_subsections: usize,
    weightmap_scale_bias: [f64; 4],
    weightmap_subsection_offset: f32,
    tex_w: usize,
    tex_h: usize,
) -> (f64, f64, usize, usize, usize, usize) {
    let sub_q = subsection_size_quads.max(1);
    let n_sub = num_subsections.max(1);
    let max_quad = (sub_q * n_sub) as f64;
    let qx = qx.clamp(0.0, max_quad);
    let qy = qy.clamp(0.0, max_quad);

    let sub_x = ((qx / sub_q as f64).floor() as usize).min(n_sub - 1);
    let sub_y = ((qy / sub_q as f64).floor() as usize).min(n_sub - 1);
    let lx = (qx - (sub_x * sub_q) as f64).clamp(0.0, sub_q as f64);
    let ly = (qy - (sub_y * sub_q) as f64).clamp(0.0, sub_q as f64);

    let [sx, sy, bx, by] = weightmap_scale_bias;
    let wf = tex_w.max(1) as f64;
    let hf = tex_h.max(1) as f64;

    let sub_verts = (sub_q + 1) as f64;
    let sub_off_u = if weightmap_subsection_offset.is_finite() && weightmap_subsection_offset > 0.0 {
        f64::from(weightmap_subsection_offset)
    } else {
        sub_verts * sx
    };
    let sub_off_v = if weightmap_subsection_offset.is_finite() && weightmap_subsection_offset > 0.0 {
        let ratio = if sx.abs() > 1e-12 { sy / sx } else { 1.0 };
        f64::from(weightmap_subsection_offset) * ratio
    } else {
        sub_verts * sy
    };

    // Detect whether BiasU/BiasV already includes UE5's +0.5/W texel-center offset.
    // Real UE5 WeightmapScaleBias.zw = (BaseTexel + 0.5) / Dim -> Bias * Dim has fract ~ 0.5.
    let bx_tex = bx * wf;
    let by_tex = by * hf;
    let half_x = if (bx_tex - bx_tex.floor() - 0.5).abs() < 0.25 {
        0.5
    } else {
        0.0
    };
    let half_y = if (by_tex - by_tex.floor() - 0.5).abs() < 0.25 {
        0.5
    } else {
        0.0
    };

    let u0 = bx + (sub_x as f64) * sub_off_u;
    let v0 = by + (sub_y as f64) * sub_off_v;
    let u1 = u0 + (sub_q as f64) * sx;
    let v1 = v0 + (sub_q as f64) * sy;

    let max_x_idx = tex_w.saturating_sub(1);
    let max_y_idx = tex_h.saturating_sub(1);

    let sub_min_x = ((u0 * wf - half_x).round() as isize).clamp(0, max_x_idx as isize) as usize;
    let sub_max_x = ((u1 * wf - half_x).round() as isize).clamp(0, max_x_idx as isize) as usize;
    let sub_min_y = ((v0 * hf - half_y).round() as isize).clamp(0, max_y_idx as isize) as usize;
    let sub_max_y = ((v1 * hf - half_y).round() as isize).clamp(0, max_y_idx as isize) as usize;

    let (min_x, max_x) = if sub_min_x <= sub_max_x {
        (sub_min_x, sub_max_x)
    } else {
        (sub_max_x, sub_min_x)
    };
    let (min_y, max_y) = if sub_min_y <= sub_max_y {
        (sub_min_y, sub_max_y)
    } else {
        (sub_max_y, sub_min_y)
    };

    let px = ((u0 + lx * sx) * wf - half_x).clamp(min_x as f64, max_x as f64);
    let py = ((v0 + ly * sy) * hf - half_y).clamp(min_y as f64, max_y as f64);

    (px, py, min_x, max_x, min_y, max_y)
}

/// Bilinearly samples a single channel (`0=R, 1=G, 2=B, 3=A`) from a decoded `RGBA8` texture
/// clamped strictly within `[min_x..=max_x] x [min_y..=max_y]` to prevent cross-subsection bleed.
#[inline]
fn sample_rgba8_channel_clamped(
    rgba: &[u8],
    tex_w: usize,
    channel: usize,
    px: f64,
    py: f64,
    min_x: usize,
    max_x: usize,
    min_y: usize,
    max_y: usize,
) -> f32 {
    let ch = channel.min(3);
    let x0 = (px.floor() as usize).clamp(min_x, max_x);
    let y0 = (py.floor() as usize).clamp(min_y, max_y);
    let x1 = (x0 + 1).min(max_x);
    let y1 = (y0 + 1).min(max_y);
    let fx = (px - x0 as f64).clamp(0.0, 1.0) as f32;
    let fy = (py - y0 as f64).clamp(0.0, 1.0) as f32;

    let at = |x: usize, y: usize| -> f32 {
        let off = (y * tex_w + x) * 4 + ch;
        rgba.get(off).copied().map(f32::from).unwrap_or(0.0) * (1.0 / 255.0)
    };
    let v00 = at(x0, y0);
    let v10 = at(x1, y0);
    let v01 = at(x0, y1);
    let v11 = at(x1, y1);

    let top = v00 + (v10 - v00) * fx;
    let bot = v01 + (v11 - v01) * fx;
    top + (bot - top) * fy
}

/// Largest-remainder quantization of normalized weights (`sum == 1.0`) into `u8` values
/// whose exact sum is `255` (zero rounding error across all active channels).
pub fn quantize_normalized_weights_u8(
    weights: &[f32; MAX_WEIGHTMAP_LAYERS],
    count: usize,
) -> [u8; MAX_WEIGHTMAP_LAYERS] {
    let n = count.clamp(1, MAX_WEIGHTMAP_LAYERS);
    let mut sum = 0.0f32;
    let mut clamped = [0.0f32; MAX_WEIGHTMAP_LAYERS];
    for i in 0..n {
        let w = if weights[i].is_finite() && weights[i] > 0.0 {
            weights[i]
        } else {
            0.0
        };
        clamped[i] = w;
        sum += w;
    }

    let mut out = [0u8; MAX_WEIGHTMAP_LAYERS];
    if sum <= 1e-8 {
        out[0] = 255;
        return out;
    }

    let mut fracs = [0.0f32; MAX_WEIGHTMAP_LAYERS];
    let mut total: u32 = 0;
    for i in 0..n {
        let scaled = (clamped[i] / sum) * 255.0;
        let floor = scaled.floor().clamp(0.0, 255.0) as u8;
        out[i] = floor;
        fracs[i] = scaled - f32::from(floor);
        total += u32::from(floor);
    }

    while total < 255 {
        let mut best_idx = 0usize;
        let mut best_frac = -1.0f32;
        for (i, &fr) in fracs.iter().enumerate().take(n) {
            if out[i] < 255 && fr > best_frac {
                best_frac = fr;
                best_idx = i;
            }
        }
        out[best_idx] += 1;
        fracs[best_idx] = -1.0;
        total += 1;
    }
    while total > 255 {
        let mut best_idx = 0usize;
        let mut best_val = 0u8;
        for (i, &val) in out.iter().enumerate().take(n) {
            if val > best_val {
                best_val = val;
                best_idx = i;
            }
        }
        out[best_idx] -= 1;
        total -= 1;
    }
    out
}

fn read_weightmap_allocations(
    reader: &impl MemoryReader,
    exe_base: u64,
    comp_ptr: u64,
    alloc_offset: u64,
    tex_array_len: usize,
) -> Vec<WeightmapLayerInfo> {
    let Some(hdr) = reader.read_tarray_header(comp_ptr + alloc_offset) else {
        return Vec::new();
    };
    let count = (hdr.num as usize).min(32);
    if count == 0 || !is_valid_user_range(hdr.data, count * offsets::WLA_STRIDE as usize) {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(count.min(MAX_WEIGHTMAP_LAYERS));
    for i in 0..count {
        if out.len() >= MAX_WEIGHTMAP_LAYERS {
            break;
        }
        let elem = hdr.data + (i as u64) * offsets::WLA_STRIDE;
        let layer_info_ptr = reader.read_u64(elem + offsets::WLA_LAYER_INFO).unwrap_or(0);
        let tex_idx = reader.read_u8(elem + offsets::WLA_TEXTURE_INDEX).unwrap_or(u8::MAX);
        let channel = reader.read_u8(elem + offsets::WLA_TEXTURE_CHANNEL).unwrap_or(u8::MAX);
        // UE5 uses 255 (`INDEX_NONE`) for unassigned weightmap allocations.
        if tex_idx == u8::MAX || channel > 3 || (tex_idx as usize) >= tex_array_len {
            continue;
        }

        let mut layer_name = String::new();
        let mut phys_material_ptr = 0u64;
        let mut hardness = 0.5f32;
        let mut blend_method = 0u8;

        if is_valid_user_range(layer_info_ptr, 0x58) {
            if let Some(name_idx) = reader.read_i32(layer_info_ptr + offsets::LLIO_LAYER_NAME) {
                if let Some(s) = read_fname(reader, exe_base, name_idx as u32) {
                    layer_name = s;
                }
            }
            if layer_name.is_empty() {
                if let Some(obj_name) = read_object_name(reader, exe_base, layer_info_ptr) {
                    layer_name = obj_name;
                }
            }
            phys_material_ptr = reader
                .read_u64(layer_info_ptr + offsets::LLIO_PHYS_MATERIAL)
                .unwrap_or(0);
            if let Some(h) = reader.read_f32(layer_info_ptr + offsets::LLIO_HARDNESS) {
                if h.is_finite() {
                    hardness = h.clamp(0.0, 1.0);
                }
            }
            blend_method = reader.read_u8(layer_info_ptr + offsets::LLIO_BLEND_METHOD).unwrap_or(0);
        }
        if layer_name.is_empty() {
            layer_name = format!("Layer_{i}");
        }
        let layer_kind = LandscapeLayerKind::from_layer_name(&layer_name);
        out.push(WeightmapLayerInfo {
            layer_name,
            layer_kind,
            layer_info_ptr,
            phys_material_ptr,
            hardness,
            blend_method,
            texture_index: tex_idx,
            channel,
            source_readable: false,
        });
    }
    out
}

/// Folds normalized per-layer weights into the 4 semantic channels
/// (`R=DrySand/Pebbles, G=WetSand, B=Grass/Dirt, A=Rock/Snow/Other`).
/// Procedural `Data_*` mask layers are excluded and the result renormalized
/// over the visual paint layers whenever any visual weight exists, so e.g.
/// `Data_Sandiness`/`Data_Rockiness` cannot drown out hillside grass; with no
/// visual weight the data layers still fold in (fail-soft, texel sums to 1).
fn semantic_splat_f32(
    raw_w: &[f32; MAX_WEIGHTMAP_LAYERS],
    layers: &[WeightmapLayerInfo],
) -> [f32; MAX_WEIGHTMAP_LAYERS] {
    let mut visual_sum = 0.0f32;
    for (li, layer) in layers.iter().enumerate() {
        if li >= MAX_WEIGHTMAP_LAYERS {
            break;
        }
        if !is_data_mask_layer_name(&layer.layer_name) && raw_w[li] > 0.0 {
            visual_sum += raw_w[li];
        }
    }
    let include_data = visual_sum <= 1e-6;
    let mut sem_f = [0.0f32; MAX_WEIGHTMAP_LAYERS];
    let mut included_sum = 0.0f32;
    for (li, layer) in layers.iter().enumerate() {
        if li >= MAX_WEIGHTMAP_LAYERS {
            break;
        }
        if !include_data && is_data_mask_layer_name(&layer.layer_name) {
            continue;
        }
        sem_f[layer.layer_kind.semantic_rgba_channel()] += raw_w[li];
        included_sum += raw_w[li];
    }
    if included_sum > 1e-6 {
        for ch in sem_f.iter_mut().take(4) {
            *ch /= included_sum;
        }
    }
    sem_f
}

/// Extracts real UE 5.8.3 multi-layer weightmaps from a live `ULandscapeComponent` (or
/// `ULandscapeHeightfieldCollisionComponent` via `RenderComponentRef` at `+0x0730`).
///
/// - Reads `WeightmapLayerAllocations` (`+0x07C0`) and `WeightmapTextures` (`+0x07D0`),
///   falling back to `MobileWeightmapLayerAllocations` (`+0x08B8`) + `MobileWeightmapTextures`
///   (`+0x08A0`) when desktop arrays are empty.
/// - Resolves every `ULandscapeLayerInfoObject::LayerName` (`+0x28`) through `GNamePool` and
///   assigns a semantic `LandscapeLayerKind`.
/// - Decodes resident CPU/mip weightmap `UTexture2D` data (`RGBA8`, `BGRA8`, `BC1`, `BC3`, `BC7`,
///   `G8`, `G16`, or Virtual Texture), handles `WeightmapScaleBias` (`+0x0710`) +
///   `WeightmapSubsectionOffset` (`+0x0730`) with zero subsection-seam bleed, normalizes up to
///   8 layers so `sum == 1.0`, and packs compact GPU-ready `RGBA8` splat maps.
/// - Fails closed gracefully when weightmap textures are sparse or CPU-stripped.
pub fn read_landscape_weightmap_tile(
    reader: &impl MemoryReader,
    exe_base: u64,
    tile: &LandscapeTilePod,
) -> Option<LandscapeWeightmapTile> {
    let comp_ptr = resolve_landscape_render_component(reader, tile)?;
    read_landscape_weightmap_component(reader, exe_base, comp_ptr)
}

/// Extracts real UE 5.8.3 multi-layer weightmaps directly from a `ULandscapeComponent*`.
pub fn read_landscape_weightmap_component(
    reader: &impl MemoryReader,
    exe_base: u64,
    comp_ptr: u64,
) -> Option<LandscapeWeightmapTile> {
    if !is_valid_user_range(comp_ptr, 0x8D0) {
        return None;
    }
    let section_base_x = reader.read_i32(comp_ptr + offsets::COMP_SECTION_BASE_X)?;
    let section_base_y = reader.read_i32(comp_ptr + offsets::COMP_SECTION_BASE_Y)?;
    let comp_quads = reader.read_i32(comp_ptr + offsets::COMP_SIZE_QUADS)?;
    let sub_quads = reader.read_i32(comp_ptr + offsets::COMP_SUBSECTION_SIZE_QUADS)?;
    let num_subs = reader.read_i32(comp_ptr + offsets::COMP_NUM_SUBSECTIONS)?;
    if !(1..=512).contains(&comp_quads) || !(1..=512).contains(&sub_quads) || !(1..=4).contains(&num_subs) {
        return None;
    }
    let weightmap_scale_bias = read_fvector4d(reader, comp_ptr + offsets::COMP_WEIGHTMAP_SCALE_BIAS)?;
    let weightmap_subsection_offset = reader
        .read_f32(comp_ptr + offsets::COMP_WEIGHTMAP_SUBSECTION_OFFSET)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(0.0);
    let landscape_proxy_ptr = reader
        .read_u64(comp_ptr + offsets::UOBJECT_OUTER_PRIVATE)
        .filter(|&p| is_valid_user_range(p, 0x6A0))
        .unwrap_or(0);

    // Desktop weightmaps first; fall back to MobileWeightmap* if desktop is absent.
    let mut tex_ptrs = read_pointer_tarray(reader, comp_ptr, offsets::COMP_WEIGHTMAP_TEXTURES, 32);
    let mut layers = read_weightmap_allocations(
        reader,
        exe_base,
        comp_ptr,
        offsets::COMP_WEIGHTMAP_LAYER_ALLOCATIONS,
        tex_ptrs.len(),
    );
    if layers.is_empty() {
        let mobile_tex = read_pointer_tarray(reader, comp_ptr, offsets::COMP_MOBILE_WEIGHTMAP_TEXTURES, 32);
        let mobile_layers = read_weightmap_allocations(
            reader,
            exe_base,
            comp_ptr,
            offsets::COMP_MOBILE_WEIGHTMAP_LAYER_ALLOCATIONS,
            mobile_tex.len(),
        );
        if !mobile_layers.is_empty() {
            tex_ptrs = mobile_tex;
            layers = mobile_layers;
        }
    }
    if layers.is_empty() {
        return None;
    }

    // Decode each referenced UTexture2D* at most once into canonical RGBA8.
    let mut decoded_textures: Vec<Option<(usize, usize, Vec<u8>)>> = vec![None; tex_ptrs.len()];
    let mut referenced_mask = 0u64;
    let mut readable_mask = 0u64;
    for layer in &mut layers {
        let idx = usize::from(layer.texture_index);
        if idx >= tex_ptrs.len() {
            continue;
        }
        let bit = 1u64 << (idx.min(63));
        if (referenced_mask & bit) == 0 {
            referenced_mask |= bit;
            let tex_ptr = tex_ptrs[idx];
            if let Some(mip) = read_texture2d_mip(reader, exe_base, tex_ptr, 2048) {
                if let Some(rgba) = decode_mip_to_rgba8(&mip) {
                    decoded_textures[idx] = Some((mip.width as usize, mip.height as usize, rgba));
                    readable_mask |= bit;
                }
            }
        }
        layer.source_readable = decoded_textures[idx].is_some();
    }

    let referenced_texture_count = referenced_mask.count_ones();
    let readable_texture_count = readable_mask.count_ones();

    let comp_q = comp_quads as usize;
    let sub_q = sub_quads as usize;
    let n_sub = num_subs as usize;
    let out_dim = comp_q + 1;
    let num_texels = out_dim * out_dim;
    let layer_count = layers.len();
    let has_splat1 = layer_count > 4;

    let mut splat0_rgba8 = vec![0u8; num_texels * 4];
    let mut splat1_rgba8 = if has_splat1 {
        vec![0u8; num_texels * 4]
    } else {
        Vec::new()
    };
    let mut semantic_splat_rgba8 = vec![0u8; num_texels * 4];
    let mut used_fallback_weights = readable_texture_count < referenced_texture_count;

    for qy in 0..out_dim {
        for qx in 0..out_dim {
            let mut raw_w = [0.0f32; MAX_WEIGHTMAP_LAYERS];
            let mut sum = 0.0f32;
            for (li, layer) in layers.iter().enumerate() {
                if let Some((tw, th, ref rgba)) = decoded_textures[usize::from(layer.texture_index)] {
                    let (px, py, min_x, max_x, min_y, max_y) = map_weightmap_subsection_texel(
                        qx as f64,
                        qy as f64,
                        sub_q,
                        n_sub,
                        weightmap_scale_bias,
                        weightmap_subsection_offset,
                        tw,
                        th,
                    );
                    let v = sample_rgba8_channel_clamped(
                        rgba,
                        tw,
                        usize::from(layer.channel),
                        px,
                        py,
                        min_x,
                        max_x,
                        min_y,
                        max_y,
                    );
                    raw_w[li] = v;
                    sum += v;
                }
            }

            if sum <= 1e-6 {
                used_fallback_weights = true;
                raw_w[0] = 1.0;
                sum = 1.0;
            }
            for w in raw_w.iter_mut().take(layer_count) {
                *w /= sum;
            }

            let q8 = quantize_normalized_weights_u8(&raw_w, layer_count);
            let off = (qy * out_dim + qx) * 4;
            splat0_rgba8[off..off + 4].copy_from_slice(&q8[0..4]);
            if has_splat1 {
                splat1_rgba8[off..off + 4].copy_from_slice(&q8[4..8]);
            }

            // Fold visual paint layers into the 4 semantic channels
            // (R=DrySand/Pebbles, G=WetSand, B=Grass/Dirt, A=Rock/Snow);
            // `Data_*` masks stay in splat0/splat1 only (see semantic_splat_f32).
            let sem_f = semantic_splat_f32(&raw_w, &layers);
            let sem_q8 = quantize_normalized_weights_u8(&sem_f, 4);
            semantic_splat_rgba8[off..off + 4].copy_from_slice(&sem_q8[0..4]);
        }
    }

    Some(LandscapeWeightmapTile {
        landscape_component_ptr: comp_ptr,
        landscape_proxy_ptr,
        section_base_x,
        section_base_y,
        component_size_quads: comp_quads as u32,
        subsection_size_quads: sub_quads as u32,
        num_subsections: num_subs as u32,
        weightmap_scale_bias,
        weightmap_subsection_offset,
        width: out_dim as u32,
        height: out_dim as u32,
        layers,
        splat0_rgba8,
        splat1_rgba8,
        semantic_splat_rgba8,
        referenced_texture_count,
        readable_texture_count,
        used_fallback_weights,
    })
}

/// Synthesizes a physically plausible elevation/slope-driven fallback `LandscapeWeightmapTile`
/// when a `ULandscapeComponent` is unavailable or its cooked weightmaps were GPU-only.
/// Ensures smooth transitions across wet sand -> dry sand -> grass/dirt -> cliff rock.
pub fn synthesize_elevation_slope_weightmap(
    tile: &LandscapeTilePod,
    mesh: &LandscapeMeshData,
    water_level_z: f64,
) -> Option<LandscapeWeightmapTile> {
    let (nx, ny) = infer_mesh_grid_dims(mesh)?;
    let layer_defs = [
        ("DrySand", LandscapeLayerKind::DrySand),
        ("WetSand", LandscapeLayerKind::WetSand),
        ("Grass", LandscapeLayerKind::Grass),
        ("Rock", LandscapeLayerKind::Rock),
        ("Dirt", LandscapeLayerKind::Dirt),
    ];
    let layers: Vec<WeightmapLayerInfo> = layer_defs
        .iter()
        .enumerate()
        .map(|(i, &(name, kind))| WeightmapLayerInfo {
            layer_name: name.to_string(),
            layer_kind: kind,
            layer_info_ptr: 0,
            phys_material_ptr: 0,
            hardness: 0.5,
            blend_method: 0,
            texture_index: (i / 4) as u8,
            channel: (i % 4) as u8,
            source_readable: false,
        })
        .collect();

    let n = nx * ny;
    let mut splat0_rgba8 = vec![0u8; n * 4];
    let mut splat1_rgba8 = vec![0u8; n * 4];
    let mut semantic_splat_rgba8 = vec![0u8; n * 4];
    let is_chaos = tile._pad0 == 1;

    for iy in 0..ny {
        for ix in 0..nx {
            let idx = iy * nx + ix;
            let world_p = transform_landscape_local_point(tile, mesh.positions[idx], is_chaos);
            let normal = mesh.normals.get(idx).copied().unwrap_or([0.0, 0.0, 1.0]);
            let above_water_cm = (world_p[2] - water_level_z) as f32;
            let up_z = normal[2].clamp(0.0, 1.0);

            // Steep slopes become cliff rock + dirt.
            let rock_w = smoothstep(0.86, 0.62, up_z);
            let wet_w = smoothstep(220.0, 40.0, above_water_cm) * (1.0 - rock_w * 0.65);
            let sand_band =
                smoothstep(20.0, 140.0, above_water_cm) * smoothstep(1400.0, 550.0, above_water_cm) * (1.0 - rock_w);
            let grass_w = smoothstep(450.0, 1200.0, above_water_cm) * smoothstep(0.72, 0.90, up_z);
            let dirt_w =
                smoothstep(300.0, 900.0, above_water_cm) * smoothstep(0.92, 0.72, up_z) * (1.0 - rock_w * 0.5) * 0.55;

            let mut w = [0.0f32; MAX_WEIGHTMAP_LAYERS];
            w[0] = sand_band.max(0.0);
            w[1] = wet_w.max(0.0);
            w[2] = grass_w.max(0.0);
            w[3] = rock_w.max(0.0);
            w[4] = dirt_w.max(0.0);
            let sum: f32 = w.iter().take(5).sum();
            if sum <= 1e-6 {
                w[0] = 1.0;
            } else {
                for slot in w.iter_mut().take(5) {
                    *slot /= sum;
                }
            }

            let q8 = quantize_normalized_weights_u8(&w, 5);
            let off = idx * 4;
            splat0_rgba8[off..off + 4].copy_from_slice(&q8[0..4]);
            splat1_rgba8[off..off + 4].copy_from_slice(&q8[4..8]);

            let mut sem = [0.0f32; MAX_WEIGHTMAP_LAYERS];
            sem[0] = w[0];
            sem[1] = w[1];
            sem[2] = w[2] + w[4];
            sem[3] = w[3];
            let sem_q8 = quantize_normalized_weights_u8(&sem, 4);
            semantic_splat_rgba8[off..off + 4].copy_from_slice(&sem_q8[0..4]);
        }
    }

    Some(LandscapeWeightmapTile {
        landscape_component_ptr: tile.component_ptr,
        landscape_proxy_ptr: 0,
        section_base_x: tile.section_base_x,
        section_base_y: tile.section_base_y,
        component_size_quads: tile.component_size_quads.max(1) as u32,
        subsection_size_quads: tile.subsection_size_quads.max(1) as u32,
        num_subsections: tile.num_subsections.max(1) as u32,
        weightmap_scale_bias: tile.weightmap_scale_bias,
        weightmap_subsection_offset: 0.0,
        width: nx as u32,
        height: ny as u32,
        layers,
        splat0_rgba8,
        splat1_rgba8,
        semantic_splat_rgba8,
        referenced_texture_count: 0,
        readable_texture_count: 0,
        used_fallback_weights: true,
    })
}

// ============================================================================
// ULandscapeGrassType / FGrassVariety Parsing & Ground-Clutter Diagnostics
// ============================================================================

/// UE5 `EGrassScaling` (`0=Uniform, 1=Free, 2=LockXY`, verified in `ArkAscended.exe` @ `0x0B88CBA8`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum GrassScalingMode {
    Uniform = 0,
    Free = 1,
    LockXY = 2,
}

impl GrassScalingMode {
    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Free,
            2 => Self::LockXY,
            _ => Self::Uniform,
        }
    }
}

/// UE5 `EGrassSurfaceFilter` (`0=None, 1=UpFacing, 2=DownFacing, 3=All`, verified @ `0x0B88CB30`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum GrassSurfaceFilter {
    None = 0,
    UpFacing = 1,
    DownFacing = 2,
    All = 3,
}

impl GrassSurfaceFilter {
    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::None,
            1 => Self::UpFacing,
            2 => Self::DownFacing,
            _ => Self::All,
        }
    }
}

/// Semantic category for beach/ground procedural clutter meshes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ClutterKind {
    BeachPebble = 0,
    Driftwood = 1,
    Twig = 2,
    ShorelineRock = 3,
    GrassTuft = 4,
    Fern = 5,
    Shell = 6,
    Custom = 7,
}

impl ClutterKind {
    /// Classifies a grass type or static mesh name into a ground-clutter archetype.
    pub fn from_name(name: &str) -> Self {
        let l = name.to_ascii_lowercase();
        if l.contains("pebble") || l.contains("gravel") || l.contains("smallrock") || l.contains("small_rock") {
            Self::BeachPebble
        } else if l.contains("driftwood") || l.contains("log") || l.contains("wood_beach") {
            Self::Driftwood
        } else if l.contains("twig") || l.contains("stick") || l.contains("branch") || l.contains("debris") {
            Self::Twig
        } else if l.contains("shell") || l.contains("clam") || l.contains("starfish") {
            Self::Shell
        } else if l.contains("fern") || l.contains("frond") || l.contains("bush") {
            Self::Fern
        } else if l.contains("rock") || l.contains("stone") || l.contains("boulder") {
            Self::ShorelineRock
        } else if l.contains("grass")
            || l.contains("reed")
            || l.contains("weed")
            || l.contains("clump")
            || l.contains("blade")
        {
            Self::GrassTuft
        } else {
            Self::Custom
        }
    }
}

/// Extracted `FGrassVariety` descriptor from a live `ULandscapeGrassType`.
#[derive(Clone, Debug, PartialEq)]
pub struct LandscapeGrassVarietyDesc {
    pub grass_type_ptr: u64,
    pub grass_type_name: String,
    pub variety_index: u32,
    pub layer_id: i32,
    pub grass_mesh_ptr: u64,
    pub grass_mesh_name: String,
    /// UE5 density in instances per 10m x 10m (`100 m^2`) tile area.
    pub grass_density: f32,
    pub use_grid: bool,
    pub placement_jitter: f32,
    pub min_draw_distance: i32,
    pub start_cull_distance: i32,
    pub end_cull_distance: i32,
    pub allowed_density_range: [f32; 2],
    pub scaling: GrassScalingMode,
    pub scale_x: [f32; 2],
    pub scale_y: [f32; 2],
    pub scale_z: [f32; 2],
    pub weight_attenuates_max_scale: bool,
    pub max_scale_weight_attenuation: f32,
    pub random_rotation: bool,
    pub align_to_surface: bool,
    pub align_to_triangle_normals: bool,
    pub cast_dynamic_shadow: bool,
    pub surface_filter: GrassSurfaceFilter,
    pub clutter_kind: ClutterKind,
}

/// Verified root-cause classification explaining why small beach pebbles, twigs,
/// driftwood, and grass tufts were previously dropped or unextracted from UE5 ISM/HISM scenes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ClutterDropReason {
    /// `PerInstanceSMData.Num == 0` while `HISM::InstanceCountToRender > 0`
    /// (`bKeepInstanceBufferCPUCopy == false` on cooked GPU-instanced landscape grass).
    GpuOnlyEmptyCpuInstanceBuffer,
    /// Component is owned by `ALandscapeProxy::FoliageComponents` (`+0x06A8`) and not attached
    /// to `AActor::RootComponent` / `InstanceComponents`.
    UnattachedProxyFoliageComponent,
    /// Small clutter (`radius < 35 cm`) rejected by host `ISM_MIN_PROJ_RATIO_SQ = 0.011^2` at `~11 m`
    /// despite UE5 `EndCullDistance` permitting `40–80 m` visibility.
    AggressiveProjectedRadiusCull,
    /// `HISM::TranslatedInstanceSpaceOrigin` (`+0x0C70`) is non-zero; ignoring it shifts instances.
    TranslatedInstanceSpaceOriginOffset,
}

/// Diagnostic inspection result for a `UInstancedStaticMeshComponent` / `UHierarchicalInstancedStaticMeshComponent`
/// / `UFoliageInstancedStaticMeshComponent` ground-clutter candidate.
#[derive(Clone, Debug, PartialEq)]
pub struct IsmClutterDiagnostic {
    pub component_ptr: u64,
    pub static_mesh_ptr: u64,
    pub mesh_name: String,
    pub clutter_kind: ClutterKind,
    pub cpu_instance_count: u32,
    pub hism_render_count: i32,
    pub start_cull_cm: i32,
    pub end_cull_cm: i32,
    pub translated_origin: [f64; 3],
    pub drop_reasons: Vec<ClutterDropReason>,
}

/// Diagnoses a live ISM / HISM / `UFoliageInstancedStaticMeshComponent` to identify ground-clutter
/// extraction or culling traps (`bKeepInstanceBufferCPUCopy=false`, translated instance space, or
/// aggressive projected-radius culling on small `< 35 cm` pebbles/twigs/grass tufts).
pub fn diagnose_ism_clutter_component(
    reader: &impl MemoryReader,
    exe_base: u64,
    component_ptr: u64,
    mesh_radius_cm: f32,
) -> Option<IsmClutterDiagnostic> {
    let l = crate::CLIENT_98_15_LAYOUT;
    if !is_valid_user_range(component_ptr, (offsets::HISM_INSTANCE_COUNT_TO_RENDER + 4) as usize) {
        return None;
    }
    let static_mesh_ptr = reader.read_u64(component_ptr + l.static_mesh_asset as u64).unwrap_or(0);
    let inst_hdr = reader.read_tarray_header(component_ptr + l.ism_per_instance_data as u64);
    let cpu_instance_count = inst_hdr.map(|h| h.num).unwrap_or(0);
    let start_cull_cm = reader
        .read_i32(component_ptr + l.ism_instance_start_cull_distance as u64)
        .unwrap_or(0)
        .max(0);
    let end_cull_cm = reader
        .read_i32(component_ptr + l.ism_instance_end_cull_distance as u64)
        .unwrap_or(0)
        .max(0);
    let hism_render_count = reader
        .read_i32(component_ptr + offsets::HISM_INSTANCE_COUNT_TO_RENDER)
        .unwrap_or(0);
    let tx = reader
        .read_f64(component_ptr + offsets::HISM_TRANSLATED_INSTANCE_SPACE_ORIGIN)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let ty = reader
        .read_f64(component_ptr + offsets::HISM_TRANSLATED_INSTANCE_SPACE_ORIGIN + 8)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let tz = reader
        .read_f64(component_ptr + offsets::HISM_TRANSLATED_INSTANCE_SPACE_ORIGIN + 16)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);

    let mesh_name = if static_mesh_ptr != 0 {
        read_object_name(reader, exe_base, static_mesh_ptr).unwrap_or_default()
    } else {
        String::new()
    };
    let clutter_kind = ClutterKind::from_name(&mesh_name);

    let mut drop_reasons = Vec::new();
    if cpu_instance_count == 0 && hism_render_count > 0 {
        drop_reasons.push(ClutterDropReason::GpuOnlyEmptyCpuInstanceBuffer);
    }
    if tx.abs() > 1.0 || ty.abs() > 1.0 || tz.abs() > 1.0 {
        drop_reasons.push(ClutterDropReason::TranslatedInstanceSpaceOriginOffset);
    }
    // Host `ISM_MIN_PROJ_RATIO_SQ = 0.0110^2` at `ISM_PROJ_MIN_DIST_SQ = 1.2e6` (~10.95 m)
    // culls any prop with radius < 12 cm at 11 m and < 35 cm before 32 m.
    const HOST_ISM_MIN_PROJ_RATIO: f32 = 0.0110;
    let effective_end = if end_cull_cm > 100 { end_cull_cm as f32 } else { 4_200.0 };
    if mesh_radius_cm > 0.0
        && mesh_radius_cm < 45.0
        && (mesh_radius_cm / effective_end.min(2_500.0)) < HOST_ISM_MIN_PROJ_RATIO
    {
        drop_reasons.push(ClutterDropReason::AggressiveProjectedRadiusCull);
    }

    Some(IsmClutterDiagnostic {
        component_ptr,
        static_mesh_ptr,
        mesh_name,
        clutter_kind,
        cpu_instance_count,
        hism_render_count,
        start_cull_cm,
        end_cull_cm,
        translated_origin: [tx, ty, tz],
        drop_reasons,
    })
}

/// Computes a safe projected-radius culling threshold (`ratio^2`) for small ground clutter
/// (pebbles, twigs, shells, grass tufts) so they remain visible up to their UE5 `EndCullDistance`
/// rather than disappearing at 11 m under the coarse foliage ratio.
#[inline]
pub fn recommended_clutter_proj_ratio_sq(mesh_radius_cm: f32, end_cull_cm: f32) -> f32 {
    if mesh_radius_cm <= 0.0 || !mesh_radius_cm.is_finite() {
        return 0.0110 * 0.0110;
    }
    let end = if end_cull_cm > 500.0 && end_cull_cm.is_finite() {
        end_cull_cm.min(8_000.0)
    } else {
        3_500.0
    };
    if mesh_radius_cm < 45.0 {
        // Ensure a 6 cm pebble stays visible to ~25 m and a 15 cm grass tuft to ~45 m.
        let r = (mesh_radius_cm / end).clamp(0.0015, 0.0085);
        r * r
    } else if mesh_radius_cm < 120.0 {
        // Stage 3.1: named ground clutter at/above 45 cm (driftwood, shoreline rocks,
        // grass tufts) previously fell back to the coarse `0.011^2` foliage ratio and
        // was projected-size culled well before its UE5 `EndCullDistance` (e.g. a
        // 60 cm driftwood stick vanished at ~55 m despite a 65 m end-cull). Calibrate
        // the ratio to the same radius/end curve so culling lands at `end_cull_cm`.
        let r = (mesh_radius_cm / end).clamp(0.0015, 0.0110);
        r * r
    } else {
        0.0110 * 0.0110
    }
}

/// Reads all `ULandscapeGrassType*` pointers (with their `FName` keys) from a UE5
/// `TMap<FName, ULandscapeGrassType*>` (`TSparseArray` + `TBitArray<TInlineAllocator<4>>`),
/// verified against `ULandscapeComponent::GetGrassTypesBP` (`0x049BBA46..0x049BBAD9`) and
/// `0x015A6B60`.
fn read_named_grass_types_tmap(reader: &impl MemoryReader, exe_base: u64, map_addr: u64) -> Vec<(String, u64)> {
    if !is_valid_user_range(map_addr, 0x38) {
        return Vec::new();
    }
    let Some(elements_data) = reader.read_u64(map_addr + offsets::TMAP_ELEMENTS_DATA) else {
        return Vec::new();
    };
    let Some(elements_num) = reader.read_i32(map_addr + offsets::TMAP_ELEMENTS_NUM) else {
        return Vec::new();
    };
    let Some(num_bits) = reader.read_i32(map_addr + offsets::TMAP_ALLOC_NUM_BITS) else {
        return Vec::new();
    };
    if elements_num <= 0 || num_bits <= 0 {
        return Vec::new();
    }
    let count = (elements_num as usize).min(num_bits as usize).min(256);
    if !is_valid_user_range(elements_data, count * offsets::TMAP_NAME_PTR_STRIDE as usize) {
        return Vec::new();
    }

    // Read AllocationFlags bitmask: SecondaryData (+0x20) if non-null, else InlineData (+0x10..+0x20).
    let secondary_ptr = reader.read_u64(map_addr + offsets::TMAP_ALLOC_SECONDARY).unwrap_or(0);
    let bit_words = count.div_ceil(32);
    let mut alloc_words = vec![0u32; bit_words];
    let bits_src = if secondary_ptr != 0 {
        if !is_valid_user_range(secondary_ptr, bit_words * 4) {
            return Vec::new();
        }
        secondary_ptr
    } else {
        if bit_words > 4 {
            return Vec::new();
        }
        map_addr + offsets::TMAP_ALLOC_INLINE
    };
    for (wi, slot) in alloc_words.iter_mut().enumerate() {
        *slot = reader.read_u32_le(bits_src + (wi * 4) as u64).unwrap_or(0);
    }

    let mut out = Vec::new();
    for idx in 0..count {
        let is_allocated = ((alloc_words[idx / 32] >> (idx % 32)) & 1) != 0;
        if !is_allocated {
            continue;
        }
        let elem = elements_data + (idx as u64) * offsets::TMAP_NAME_PTR_STRIDE;
        let Some(grass_ptr) = reader.read_u64(elem + offsets::TMAP_NAME_PTR_VALUE) else {
            continue;
        };
        if !is_valid_user_range(grass_ptr, 0x60) {
            continue;
        }
        let key_name = reader
            .read_i32(elem + offsets::TMAP_NAME_PTR_KEY)
            .and_then(|ci| read_fname(reader, exe_base, ci as u32))
            .or_else(|| read_object_name(reader, exe_base, grass_ptr))
            .unwrap_or_else(|| format!("GrassType_{idx}"));
        out.push((key_name, grass_ptr));
    }
    out
}

/// Parses all `FGrassVariety` descriptors from a single `ULandscapeGrassType*` (falling back
/// to the legacy single-variety properties at `+0x40..+0x59` if `GrassVarieties` is empty).
pub fn read_grass_type_varieties(
    reader: &impl MemoryReader,
    exe_base: u64,
    grass_type_ptr: u64,
    fallback_name: &str,
) -> Vec<LandscapeGrassVarietyDesc> {
    if !is_valid_user_range(grass_type_ptr, 0x60) {
        return Vec::new();
    }
    let grass_type_name = read_object_name(reader, exe_base, grass_type_ptr)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback_name.to_string());
    let layer_id = reader.read_i32(grass_type_ptr + offsets::LGT_LAYER_ID).unwrap_or(0);

    let mut out = Vec::new();
    if let Some(hdr) = reader.read_tarray_header(grass_type_ptr + offsets::LGT_GRASS_VARIETIES) {
        let count = (hdr.num as usize).min(64);
        if count > 0 && is_valid_user_range(hdr.data, count * offsets::GV_STRIDE as usize) {
            for vi in 0..count {
                let base = hdr.data + (vi as u64) * offsets::GV_STRIDE;
                let grass_mesh_ptr = reader.read_u64(base + offsets::GV_GRASS_MESH).unwrap_or(0);
                let grass_mesh_name = if is_valid_user_range(grass_mesh_ptr, 0x20) {
                    read_object_name(reader, exe_base, grass_mesh_ptr).unwrap_or_default()
                } else {
                    String::new()
                };
                let d0 = reader
                    .read_f32(base + offsets::GV_GRASS_DENSITY)
                    .filter(|v| v.is_finite() && *v > 0.0);
                let d1 = reader
                    .read_f32(base + offsets::GV_GRASS_DENSITY_QUALITY_DEFAULT)
                    .filter(|v| v.is_finite() && *v > 0.0);
                let grass_density = d0.or(d1).unwrap_or(0.0);
                let use_grid = reader.read_u8(base + offsets::GV_USE_GRID).unwrap_or(1) != 0;
                let placement_jitter = reader
                    .read_f32(base + offsets::GV_PLACEMENT_JITTER)
                    .filter(|v| v.is_finite())
                    .unwrap_or(1.0)
                    .clamp(0.0, 1.0);
                let min_draw_distance = reader
                    .read_i32(base + offsets::GV_MIN_DRAW_DISTANCE)
                    .unwrap_or(0)
                    .max(0);
                let start_cull_distance = reader
                    .read_i32(base + offsets::GV_START_CULL_DISTANCE)
                    .unwrap_or(0)
                    .max(0);
                let end_cull_distance = reader
                    .read_i32(base + offsets::GV_END_CULL_DISTANCE)
                    .unwrap_or(0)
                    .max(0);

                let read_interval = |off: u64, def: [f32; 2]| -> [f32; 2] {
                    let lo = reader.read_f32(base + off).filter(|v| v.is_finite()).unwrap_or(def[0]);
                    let hi = reader
                        .read_f32(base + off + 4)
                        .filter(|v| v.is_finite())
                        .unwrap_or(def[1]);
                    if lo <= hi {
                        [lo, hi]
                    } else {
                        [hi, lo]
                    }
                };
                let allowed_density_range = read_interval(offsets::GV_ALLOWED_DENSITY_RANGE, [0.1, 1.0]);
                let scaling = GrassScalingMode::from_u8(reader.read_u8(base + offsets::GV_SCALING).unwrap_or(0));
                let scale_x = read_interval(offsets::GV_SCALE_X, [1.0, 1.0]);
                let scale_y = read_interval(offsets::GV_SCALE_Y, [1.0, 1.0]);
                let scale_z = read_interval(offsets::GV_SCALE_Z, [1.0, 1.0]);
                let weight_attenuates_max_scale = reader
                    .read_u8(base + offsets::GV_WEIGHT_ATTENUATES_MAX_SCALE)
                    .unwrap_or(0)
                    != 0;
                let max_scale_weight_attenuation = reader
                    .read_f32(base + offsets::GV_MAX_SCALE_WEIGHT_ATTENUATION)
                    .filter(|v| v.is_finite())
                    .unwrap_or(1.0)
                    .clamp(0.0, 1.0);
                let random_rotation = reader.read_u8(base + offsets::GV_RANDOM_ROTATION).unwrap_or(1) != 0;
                let align_to_surface = reader.read_u8(base + offsets::GV_ALIGN_TO_SURFACE).unwrap_or(1) != 0;
                let align_to_triangle_normals = reader
                    .read_u8(base + offsets::GV_ALIGN_TO_TRIANGLE_NORMALS)
                    .unwrap_or(0)
                    != 0;
                let cast_dynamic_shadow = reader.read_u8(base + offsets::GV_CAST_DYNAMIC_SHADOW).unwrap_or(0) != 0;
                let surface_filter =
                    GrassSurfaceFilter::from_u8(reader.read_u8(base + offsets::GV_SURFACE_FILTER).unwrap_or(3));
                let clutter_kind = ClutterKind::from_name(if !grass_mesh_name.is_empty() {
                    grass_mesh_name.as_str()
                } else {
                    grass_type_name.as_str()
                });
                out.push(LandscapeGrassVarietyDesc {
                    grass_type_ptr,
                    grass_type_name: grass_type_name.clone(),
                    variety_index: vi as u32,
                    layer_id,
                    grass_mesh_ptr,
                    grass_mesh_name,
                    grass_density,
                    use_grid,
                    placement_jitter,
                    min_draw_distance,
                    start_cull_distance,
                    end_cull_distance,
                    allowed_density_range,
                    scaling,
                    scale_x,
                    scale_y,
                    scale_z,
                    weight_attenuates_max_scale,
                    max_scale_weight_attenuation,
                    random_rotation,
                    align_to_surface,
                    align_to_triangle_normals,
                    cast_dynamic_shadow,
                    surface_filter,
                    clutter_kind,
                });
            }
        }
    }

    // Legacy single-variety fallback on ULandscapeGrassType (+0x40..+0x59).
    if out.is_empty() {
        let grass_mesh_ptr = reader
            .read_u64(grass_type_ptr + offsets::LGT_LEGACY_GRASS_MESH)
            .unwrap_or(0);
        let grass_density = reader
            .read_f32(grass_type_ptr + offsets::LGT_LEGACY_GRASS_DENSITY)
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(0.0);
        if grass_mesh_ptr != 0 || grass_density > 0.0 {
            let grass_mesh_name = if is_valid_user_range(grass_mesh_ptr, 0x20) {
                read_object_name(reader, exe_base, grass_mesh_ptr).unwrap_or_default()
            } else {
                String::new()
            };
            let clutter_kind = ClutterKind::from_name(if !grass_mesh_name.is_empty() {
                grass_mesh_name.as_str()
            } else {
                grass_type_name.as_str()
            });
            out.push(LandscapeGrassVarietyDesc {
                grass_type_ptr,
                grass_type_name,
                variety_index: 0,
                layer_id,
                grass_mesh_ptr,
                grass_mesh_name,
                grass_density,
                use_grid: true,
                placement_jitter: reader
                    .read_f32(grass_type_ptr + offsets::LGT_LEGACY_PLACEMENT_JITTER)
                    .filter(|v| v.is_finite())
                    .unwrap_or(1.0)
                    .clamp(0.0, 1.0),
                min_draw_distance: 0,
                start_cull_distance: reader
                    .read_i32(grass_type_ptr + offsets::LGT_LEGACY_START_CULL_DISTANCE)
                    .unwrap_or(0)
                    .max(0),
                end_cull_distance: reader
                    .read_i32(grass_type_ptr + offsets::LGT_LEGACY_END_CULL_DISTANCE)
                    .unwrap_or(0)
                    .max(0),
                allowed_density_range: [0.1, 1.0],
                scaling: GrassScalingMode::Uniform,
                scale_x: [1.0, 1.0],
                scale_y: [1.0, 1.0],
                scale_z: [1.0, 1.0],
                weight_attenuates_max_scale: false,
                max_scale_weight_attenuation: 1.0,
                random_rotation: reader
                    .read_u8(grass_type_ptr + offsets::LGT_LEGACY_RANDOM_ROTATION)
                    .unwrap_or(1)
                    != 0,
                align_to_surface: reader
                    .read_u8(grass_type_ptr + offsets::LGT_LEGACY_ALIGN_TO_SURFACE)
                    .unwrap_or(1)
                    != 0,
                align_to_triangle_normals: false,
                cast_dynamic_shadow: false,
                surface_filter: GrassSurfaceFilter::UpFacing,
                clutter_kind,
            });
        }
    }

    out
}

/// Extracts all `FGrassVariety` descriptors bound to a `ULandscapeComponent` via
/// `ULandscapeComponent::NamedGrassTypes` (`+0x07F0`, `TMap<FName, ULandscapeGrassType*>`).
pub fn read_landscape_grass_varieties(
    reader: &impl MemoryReader,
    exe_base: u64,
    tile: &LandscapeTilePod,
) -> Vec<LandscapeGrassVarietyDesc> {
    let Some(comp_ptr) = resolve_landscape_render_component(reader, tile) else {
        return Vec::new();
    };
    let entries = read_named_grass_types_tmap(reader, exe_base, comp_ptr + offsets::COMP_NAMED_GRASS_TYPES);
    let mut out = Vec::new();
    for (key_name, gt_ptr) in entries {
        out.extend(read_grass_type_varieties(reader, exe_base, gt_ptr, &key_name));
    }
    out
}

/// Reads the live `FLandscapeComponentGrassData::NumGrassSlices` (`ULandscapeComponent + 0x08C8 -> +0x60`,
/// verified at `0x049D06C5..0x049D06CC`), returning `None` if `GrassData` is null/unreadable.
pub fn read_landscape_grass_slice_count(reader: &impl MemoryReader, tile: &LandscapeTilePod) -> Option<i32> {
    let comp_ptr = resolve_landscape_render_component(reader, tile)?;
    let grass_data_ptr = reader.read_u64(comp_ptr + offsets::COMP_GRASS_DATA_PTR)?;
    if !is_valid_user_range(grass_data_ptr, 0x68) {
        return None;
    }
    reader.read_i32(grass_data_ptr + offsets::GRASS_DATA_SLICE_COUNT)
}

// ============================================================================
// Deterministic Weightmap-Driven Beach & Ground Clutter Scatter Evaluator
// ============================================================================

/// Weightmap mask selector for a clutter scatter rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClutterWeightMask {
    /// Match any layer classified as this semantic `LandscapeLayerKind`.
    Kind(LandscapeLayerKind),
    /// Match a specific layer by case-insensitive name (e.g., `"DrySand"`, `"Beach_Grass"`).
    LayerName(String),
    /// Match an explicit slot index inside `LandscapeWeightmapTile::layers`.
    LayerIndex(usize),
}

/// Minimum clutter visibility distance (cm): small beach pebbles, twigs, and
/// driftwood stay visible to at least 60 m regardless of a tiny/absent UE5
/// `EndCullDistance` (Stage 3H.2: live proof `clutter_drawn=0` with
/// `inst_dist=786` — a 255 m tile's instances were all beyond a ~15-42 m cull
/// radius from the spawn camera even though vanilla UE5 populates the beach
/// foreground and the shoreline across the cove).
pub const MIN_CLUTTER_END_CULL_CM: f32 = 6_000.0;

/// Configuration rule for scattering one clutter variety across a landscape tile.
#[derive(Clone, Debug, PartialEq)]
pub struct ClutterScatterRule {
    pub variety_id: u32,
    pub mesh_ptr: u64,
    pub clutter_kind: ClutterKind,
    pub weight_mask: ClutterWeightMask,
    /// UE5-compatible density: instances per `10 m x 10 m` (`100 m^2`) surface area.
    pub density_per_100m2: f32,
    /// Placement jitter inside each Halton/grid cell (`0.0 = regular grid`, `1.0 = full cell jitter`).
    pub placement_jitter: f32,
    /// Minimum and maximum weightmap mask values `[min_w, max_w]` required to spawn.
    pub allowed_weight_range: [f32; 2],
    /// Maximum surface slope in degrees (`0 = perfectly flat`, `90 = vertical cliff`).
    pub max_slope_deg: f32,
    /// Minimum elevation above `water_level_z` in cm (negative values allow shallow submerged pebbles).
    pub min_height_above_water_cm: f32,
    /// Maximum elevation above `water_level_z` in cm (`f32::INFINITY` = no upper elevation cap).
    pub max_height_above_water_cm: f32,
    pub start_cull_cm: f32,
    pub end_cull_cm: f32,
    pub scaling: GrassScalingMode,
    pub scale_x: [f32; 2],
    pub scale_y: [f32; 2],
    pub scale_z: [f32; 2],
    pub weight_attenuates_max_scale: bool,
    pub max_scale_weight_attenuation: f32,
    pub random_rotation: bool,
    pub align_to_surface: bool,
    pub surface_filter: GrassSurfaceFilter,
    /// Hard safety cap per tile for this rule (prevents runaway allocations on extreme density configs).
    pub max_instances_per_tile: usize,
}

impl ClutterScatterRule {
    /// Builds a `ClutterScatterRule` directly from a live UE5 `LandscapeGrassVarietyDesc`.
    pub fn from_grass_variety(variety: &LandscapeGrassVarietyDesc, weight_mask: ClutterWeightMask) -> Self {
        let max_slope_deg = match variety.clutter_kind {
            ClutterKind::Driftwood | ClutterKind::Shell => 24.0,
            ClutterKind::BeachPebble | ClutterKind::Twig => 34.0,
            ClutterKind::GrassTuft | ClutterKind::Fern => 42.0,
            ClutterKind::ShorelineRock | ClutterKind::Custom => 52.0,
        };
        let min_height_above_water_cm = match variety.clutter_kind {
            ClutterKind::BeachPebble | ClutterKind::ShorelineRock => -15.0,
            ClutterKind::Driftwood | ClutterKind::Twig | ClutterKind::Shell => 5.0,
            ClutterKind::GrassTuft | ClutterKind::Fern | ClutterKind::Custom => 35.0,
        };
        // Stage 3E.2: a degenerate `AllowedDensityRange` (e.g. the unset
        // `FFloatInterval` `[0, 0]` cooked into legacy ARK varieties) would gate
        // every sample to weight == 0 and scatter nothing. UE5 treats an unset
        // interval as ungated, so sanitize it to the full `[0, 1]` range.
        let allowed_weight_range = {
            let lo = variety.allowed_density_range[0].clamp(0.0, 1.0);
            let hi = variety.allowed_density_range[1].clamp(0.0, 1.0);
            if hi <= lo {
                [0.0, 1.0]
            } else {
                [lo, hi]
            }
        };
        // Stage 3H.2: floor every variety's end-cull at 60 m (tiny cooked
        // values like 1500 cm made the tile under the player's feet draw 0:
        // `tile_dist` passed only 1 of 83 tiles and all 786 of its in-range
        // instances failed `inst_dist`). Cap at 65 m like the host builder.
        let raw_end_cull = if variety.end_cull_distance > 100 {
            variety.end_cull_distance as f32
        } else {
            5_500.0
        };
        let end_cull = raw_end_cull.clamp(MIN_CLUTTER_END_CULL_CM, 6_500.0);
        let start_cull = if variety.start_cull_distance > 0 {
            (variety.start_cull_distance as f32).min(end_cull * 0.9)
        } else {
            end_cull * 0.75
        };
        Self {
            variety_id: variety.variety_index,
            mesh_ptr: variety.grass_mesh_ptr,
            clutter_kind: variety.clutter_kind,
            weight_mask,
            density_per_100m2: variety.grass_density.max(0.0),
            placement_jitter: variety.placement_jitter.clamp(0.0, 1.0),
            allowed_weight_range,
            max_slope_deg,
            min_height_above_water_cm,
            max_height_above_water_cm: f32::INFINITY,
            start_cull_cm: start_cull,
            end_cull_cm: end_cull,
            scaling: variety.scaling,
            scale_x: variety.scale_x,
            scale_y: variety.scale_y,
            scale_z: variety.scale_z,
            weight_attenuates_max_scale: variety.weight_attenuates_max_scale,
            max_scale_weight_attenuation: variety.max_scale_weight_attenuation,
            random_rotation: variety.random_rotation,
            align_to_surface: variety.align_to_surface,
            surface_filter: variety.surface_filter,
            max_instances_per_tile: 4_096,
        }
    }
}

/// Returns curated default beach & coastal ground-clutter rules matching The Island beaches:
/// beach pebbles on dry/wet sand, driftwood & twigs along the dry-sand strand line, shoreline
/// rocks near rock/wet-sand borders, and procedural grass tufts on grass weightmap masks.
pub fn default_beach_clutter_rules() -> Vec<ClutterScatterRule> {
    vec![
        // 0: Dry-sand beach pebbles
        ClutterScatterRule {
            variety_id: 0,
            mesh_ptr: 0,
            clutter_kind: ClutterKind::BeachPebble,
            weight_mask: ClutterWeightMask::Kind(LandscapeLayerKind::DrySand),
            density_per_100m2: 18.0,
            placement_jitter: 0.9,
            allowed_weight_range: [0.20, 1.0],
            max_slope_deg: 32.0,
            min_height_above_water_cm: -15.0,
            max_height_above_water_cm: 2_500.0,
            start_cull_cm: 2_800.0,
            end_cull_cm: 6_000.0,
            scaling: GrassScalingMode::Uniform,
            scale_x: [0.6, 1.5],
            scale_y: [0.6, 1.5],
            scale_z: [0.5, 1.2],
            weight_attenuates_max_scale: true,
            max_scale_weight_attenuation: 0.45,
            random_rotation: true,
            align_to_surface: true,
            surface_filter: GrassSurfaceFilter::UpFacing,
            max_instances_per_tile: 2_048,
        },
        // 1: Shoreline wet-sand pebbles & stones
        ClutterScatterRule {
            variety_id: 1,
            mesh_ptr: 0,
            clutter_kind: ClutterKind::ShorelineRock,
            weight_mask: ClutterWeightMask::Kind(LandscapeLayerKind::WetSand),
            density_per_100m2: 10.0,
            placement_jitter: 0.85,
            allowed_weight_range: [0.25, 1.0],
            max_slope_deg: 28.0,
            min_height_above_water_cm: -15.0,
            max_height_above_water_cm: 450.0,
            start_cull_cm: 3_200.0,
            end_cull_cm: 6_000.0,
            scaling: GrassScalingMode::Uniform,
            scale_x: [0.7, 1.8],
            scale_y: [0.7, 1.8],
            scale_z: [0.5, 1.3],
            weight_attenuates_max_scale: false,
            max_scale_weight_attenuation: 1.0,
            random_rotation: true,
            align_to_surface: true,
            surface_filter: GrassSurfaceFilter::UpFacing,
            max_instances_per_tile: 1_024,
        },
        // 2: Beach driftwood & twigs along dry sand
        ClutterScatterRule {
            variety_id: 2,
            mesh_ptr: 0,
            clutter_kind: ClutterKind::Driftwood,
            weight_mask: ClutterWeightMask::Kind(LandscapeLayerKind::DrySand),
            density_per_100m2: 3.5,
            placement_jitter: 0.95,
            allowed_weight_range: [0.35, 1.0],
            max_slope_deg: 22.0,
            min_height_above_water_cm: 25.0,
            max_height_above_water_cm: 1_200.0,
            start_cull_cm: 4_000.0,
            end_cull_cm: 6_000.0,
            scaling: GrassScalingMode::Free,
            scale_x: [0.75, 1.6],
            scale_y: [0.75, 1.4],
            scale_z: [0.7, 1.2],
            weight_attenuates_max_scale: false,
            max_scale_weight_attenuation: 1.0,
            random_rotation: true,
            align_to_surface: true,
            surface_filter: GrassSurfaceFilter::UpFacing,
            max_instances_per_tile: 512,
        },
        // 3: Twigs on dry sand & dirt transitions
        ClutterScatterRule {
            variety_id: 3,
            mesh_ptr: 0,
            clutter_kind: ClutterKind::Twig,
            weight_mask: ClutterWeightMask::Kind(LandscapeLayerKind::Dirt),
            density_per_100m2: 12.0,
            placement_jitter: 0.9,
            allowed_weight_range: [0.20, 1.0],
            max_slope_deg: 35.0,
            min_height_above_water_cm: 25.0,
            max_height_above_water_cm: f32::INFINITY,
            start_cull_cm: 2_500.0,
            end_cull_cm: 6_000.0,
            scaling: GrassScalingMode::Uniform,
            scale_x: [0.7, 1.4],
            scale_y: [0.7, 1.4],
            scale_z: [0.7, 1.3],
            weight_attenuates_max_scale: false,
            max_scale_weight_attenuation: 1.0,
            random_rotation: true,
            align_to_surface: true,
            surface_filter: GrassSurfaceFilter::UpFacing,
            max_instances_per_tile: 1_536,
        },
        // 4: Procedural grass tufts strictly on grass weightmap mask
        ClutterScatterRule {
            variety_id: 4,
            mesh_ptr: 0,
            clutter_kind: ClutterKind::GrassTuft,
            weight_mask: ClutterWeightMask::Kind(LandscapeLayerKind::Grass),
            density_per_100m2: 45.0,
            placement_jitter: 0.9,
            allowed_weight_range: [0.18, 1.0],
            max_slope_deg: 42.0,
            min_height_above_water_cm: 40.0,
            max_height_above_water_cm: f32::INFINITY,
            start_cull_cm: 4_500.0,
            end_cull_cm: 7_500.0,
            scaling: GrassScalingMode::LockXY,
            scale_x: [0.7, 1.35],
            scale_y: [0.7, 1.35],
            scale_z: [0.65, 1.45],
            weight_attenuates_max_scale: true,
            max_scale_weight_attenuation: 0.5,
            random_rotation: true,
            align_to_surface: true,
            surface_filter: GrassSurfaceFilter::UpFacing,
            max_instances_per_tile: 4_096,
        },
    ]
}

/// One placed clutter instance with exact world coordinates, terrain-aligned orientation,
/// scale, and GPU-ready 3x4 affine matrix.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClutterInstance {
    pub variety_id: u32,
    pub mesh_ptr: u64,
    pub clutter_kind: ClutterKind,
    /// LWC double-precision world position (cm) seated directly on the heightfield surface.
    pub world_position: [f64; 3],
    /// Unit quaternion `[x, y, z, w]` (surface-aligned + optional random yaw).
    pub rotation_xyzw: [f32; 4],
    /// Non-uniform or uniform scale `[sx, sy, sz]`.
    pub scale_xyz: [f32; 3],
    /// Interpolated world-space terrain unit normal at `world_position`.
    pub surface_normal: [f32; 3],
    /// Weightmap layer weight `[0.0, 1.0]` at this placement point.
    pub layer_weight: f32,
    pub start_cull_cm: f32,
    pub end_cull_cm: f32,
    /// Row-major 3x4 local-to-tile-origin affine transform ready for GPU `LiveInstance`.
    pub tile_relative_rows: [[f32; 4]; 3],
}

/// Deterministic batch of ground-clutter instances scattered across one landscape tile.
#[derive(Clone, Debug)]
pub struct LandscapeClutterBatch {
    pub component_ptr: u64,
    pub section_base_x: i32,
    pub section_base_y: i32,
    pub tile_origin: [f64; 3],
    pub water_level_z: f64,
    pub instances: Vec<ClutterInstance>,
}

/// Deterministically scatters beach pebbles, driftwood, twigs, shoreline rocks, and grass tufts
/// across a landscape tile using the real heightfield surface (`mesh`) and real weightmap masks
/// (`weightmap`).
///
/// Uses a deterministic Halton(2, 3) / SplitMix64 jittered grid keyed by
/// `(seed, section_base_x, section_base_y, variety_id, cell_x, cell_y)` so placements are
/// 100% frame-stable, respect `GrassDensity`, `AllowedDensityRange`, slope threshold,
/// `water_level_z` cutoff, `StartCullDistance`/`EndCullDistance`, `AlignToSurface`, and exact
/// bilinearly interpolated heightfield positions and normals.
pub fn generate_landscape_clutter(
    tile: &LandscapeTilePod,
    mesh: &LandscapeMeshData,
    weightmap: &LandscapeWeightmapTile,
    rules: &[ClutterScatterRule],
    water_level_z: f64,
    seed: u64,
) -> Option<LandscapeClutterBatch> {
    let (nx, ny) = infer_mesh_grid_dims(mesh)?;
    let is_chaos = tile._pad0 == 1;

    // Measure tile world footprint along X and Y from the real heightfield corner vertices.
    let p00 = transform_landscape_local_point(tile, mesh.positions[0], is_chaos);
    let p10 = transform_landscape_local_point(tile, mesh.positions[nx - 1], is_chaos);
    let p01 = transform_landscape_local_point(tile, mesh.positions[(ny - 1) * nx], is_chaos);
    let span_x_cm = dist_xy(p00, p10);
    let span_y_cm = dist_xy(p00, p01);
    if !span_x_cm.is_finite() || !span_y_cm.is_finite() || span_x_cm < 1.0 || span_y_cm < 1.0 {
        return None;
    }

    let tile_origin = tile.transform.translation_xyz;
    let mut instances = Vec::new();

    for rule in rules {
        // Stage 3E.2: UE5 `EGrassSurfaceFilter::None` (0) means "no surface
        // filtering" (same acceptance as `All`), NOT "reject everything".
        // Legacy ARK beach varieties cook `None`; skipping them here zeroed
        // every rule on coastal tiles (`zero_inst=26`, Stage 3C.5 proof).
        if !rule.density_per_100m2.is_finite() || rule.density_per_100m2 <= 0.0 || rule.max_instances_per_tile == 0 {
            continue;
        }
        // UE5 density is instances per 100 m^2 = 1000 cm x 1000 cm.
        // Cap per-rule grid dims to 128x128 (16,384 cells) so multi-variety tiles scatter in <1 ms instead of 60+ s.
        let cell_cm = (1_000.0 / f64::from(rule.density_per_100m2).sqrt()).clamp(25.0, 5_000.0);
        let cells_x = ((span_x_cm / cell_cm).ceil() as usize).clamp(1, 128);
        let cells_y = ((span_y_cm / cell_cm).ceil() as usize).clamp(1, 128);
        let min_cos_slope = rule.max_slope_deg.clamp(0.0, 90.0).to_radians().cos();
        let jitter = rule.placement_jitter.clamp(0.0, 1.0) as f64;
        let min_w = rule.allowed_weight_range[0].clamp(0.0, 1.0);
        let max_w = rule.allowed_weight_range[1].clamp(min_w, 1.0);

        let mut spawned_for_rule = 0usize;
        let rule_seed = splitmix64(
            seed ^ (u64::from(rule.variety_id).wrapping_mul(0x9E37_79B9_7F4A_7C15))
                ^ ((tile.section_base_x as i64 as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9))
                ^ ((tile.section_base_y as i64 as u64).wrapping_mul(0x94D0_49BB_1331_11EB)),
        );

        'outer: for cy in 0..cells_y {
            for cx in 0..cells_x {
                if spawned_for_rule >= rule.max_instances_per_tile {
                    break 'outer;
                }
                let cell_idx = (cy * cells_x + cx) as u64;
                let h0 = splitmix64(rule_seed ^ cell_idx.wrapping_mul(0xD1B5_4A32_D192_ED03));
                let h1 = splitmix64(h0 ^ 0x517C_C1B7_2722_0A95);
                let h2 = splitmix64(h1 ^ 0x2545_F491_4F6C_DD1D);

                // Low-discrepancy Halton(2, 3) base offset blended with SplitMix64 Cranley-Patterson shift.
                let halton_x = halton_base2(cell_idx + 1);
                let halton_y = halton_base3(cell_idx + 1);
                let shift_x = u64_to_unit_f64(h0);
                let shift_y = u64_to_unit_f64(h1);
                let jx = ((halton_x + shift_x).fract() - 0.5) * jitter;
                let jy = ((halton_y + shift_y).fract() - 0.5) * jitter;

                let u = ((cx as f64 + 0.5 + jx) * cell_cm / span_x_cm) as f32;
                let v = ((cy as f64 + 0.5 + jy) * cell_cm / span_y_cm) as f32;
                if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
                    continue;
                }

                // 1. Evaluate real weightmap mask at (u, v).
                let weight = match &rule.weight_mask {
                    ClutterWeightMask::Kind(kind) => weightmap.sample_kind_weight(u, v, *kind),
                    ClutterWeightMask::LayerName(name) => weightmap.sample_layer_weight_by_name(u, v, name),
                    ClutterWeightMask::LayerIndex(idx) => {
                        let ws = weightmap.sample_weights_bilinear(u, v);
                        ws.get(*idx).copied().unwrap_or(0.0)
                    }
                };
                if weight < min_w || weight > max_w {
                    continue;
                }
                // Deterministic density thinning proportional to weight for natural feathering.
                let accept_roll = u64_to_unit_f32(h2);
                if accept_roll > weight {
                    continue;
                }

                // 2. Interpolate exact local heightfield position + normal, then map to world space.
                let (local_pos, local_normal) = sample_heightfield_mesh(mesh, nx, ny, u, v);
                let world_position = transform_landscape_local_point(tile, local_pos, is_chaos);
                let surface_normal = transform_landscape_normal(tile, local_normal);

                // 3. Water-level elevation cutoff.
                let above_water = (world_position[2] - water_level_z) as f32;
                if above_water < rule.min_height_above_water_cm || above_water > rule.max_height_above_water_cm {
                    continue;
                }

                // 4. Surface orientation filter + slope threshold.
                // Stage 3E.2: `None` (UE5 "no filtering") accepts any orientation,
                // exactly like `All` below; the per-kind slope gate still applies.
                match rule.surface_filter {
                    GrassSurfaceFilter::None | GrassSurfaceFilter::All => {
                        if surface_normal[2].abs() < min_cos_slope {
                            continue;
                        }
                    }
                    GrassSurfaceFilter::UpFacing => {
                        if surface_normal[2] < min_cos_slope {
                            continue;
                        }
                    }
                    GrassSurfaceFilter::DownFacing => {
                        if -surface_normal[2] < min_cos_slope {
                            continue;
                        }
                    }
                }

                // 5. Deterministic scale (respecting EGrassScaling and weight attenuation).
                let h3 = splitmix64(h2 ^ 0x94D0_49BB_1331_11EB);
                let h4 = splitmix64(h3 ^ 0xBF58_476D_1CE4_E5B9);
                let r_yaw = u64_to_unit_f32(h3);
                let r_sx = u64_to_unit_f32(h4);
                let r_sy = u64_to_unit_f32(h4.rotate_left(21));
                let r_sz = u64_to_unit_f32(h4.rotate_left(42));

                let scale_factor = if rule.weight_attenuates_max_scale {
                    let att = rule.max_scale_weight_attenuation.clamp(0.0, 1.0);
                    (1.0 - att) + att * weight
                } else {
                    1.0
                };
                let lerp_scale = |range: [f32; 2], t: f32| -> f32 {
                    let hi = range[0] + (range[1] - range[0]) * scale_factor;
                    (range[0] + (hi - range[0]) * t).max(0.05)
                };
                let scale_xyz = match rule.scaling {
                    GrassScalingMode::Uniform => {
                        let s = lerp_scale(rule.scale_x, r_sx);
                        [s, s, s]
                    }
                    GrassScalingMode::LockXY => {
                        let sxy = lerp_scale(rule.scale_x, r_sx);
                        let sz = lerp_scale(rule.scale_z, r_sz);
                        [sxy, sxy, sz]
                    }
                    GrassScalingMode::Free => [
                        lerp_scale(rule.scale_x, r_sx),
                        lerp_scale(rule.scale_y, r_sy),
                        lerp_scale(rule.scale_z, r_sz),
                    ],
                };

                // 6. Orthonormal basis aligned to terrain normal + optional random yaw.
                let yaw = if rule.random_rotation {
                    r_yaw * std::f32::consts::TAU
                } else {
                    0.0
                };
                let up = if rule.align_to_surface {
                    surface_normal
                } else {
                    [0.0, 0.0, 1.0]
                };
                let (rot_basis, rotation_xyzw) = build_aligned_yaw_frame(up, yaw);

                let rx = (world_position[0] - tile_origin[0]) as f32;
                let ry = (world_position[1] - tile_origin[1]) as f32;
                let rz = (world_position[2] - tile_origin[2]) as f32;
                let tile_relative_rows = [
                    [
                        rot_basis[0][0] * scale_xyz[0],
                        rot_basis[1][0] * scale_xyz[1],
                        rot_basis[2][0] * scale_xyz[2],
                        rx,
                    ],
                    [
                        rot_basis[0][1] * scale_xyz[0],
                        rot_basis[1][1] * scale_xyz[1],
                        rot_basis[2][1] * scale_xyz[2],
                        ry,
                    ],
                    [
                        rot_basis[0][2] * scale_xyz[0],
                        rot_basis[1][2] * scale_xyz[1],
                        rot_basis[2][2] * scale_xyz[2],
                        rz,
                    ],
                ];

                instances.push(ClutterInstance {
                    variety_id: rule.variety_id,
                    mesh_ptr: rule.mesh_ptr,
                    clutter_kind: rule.clutter_kind,
                    world_position,
                    rotation_xyzw,
                    scale_xyz,
                    surface_normal,
                    layer_weight: weight,
                    start_cull_cm: rule.start_cull_cm.min(rule.end_cull_cm.max(MIN_CLUTTER_END_CULL_CM)),
                    // Stage 3H.2: instance-level 60 m floor (see
                    // `MIN_CLUTTER_END_CULL_CM`) so no rule source can stamp
                    // a sub-60 m cull radius onto beach foreground clutter.
                    end_cull_cm: rule.end_cull_cm.max(MIN_CLUTTER_END_CULL_CM),
                    tile_relative_rows,
                });
                spawned_for_rule += 1;
            }
        }
    }

    Some(LandscapeClutterBatch {
        component_ptr: tile.component_ptr,
        section_base_x: tile.section_base_x,
        section_base_y: tile.section_base_y,
        tile_origin,
        water_level_z,
        instances,
    })
}

// ============================================================================
// Pure Math & Sampling Helpers
// ============================================================================

/// Infers regular `(nx, ny)` grid dimensions from a `LandscapeMeshData` emitted by
/// `read_chaos_heightfield_mesh` or `read_landscape_tile_mesh`.
fn infer_mesh_grid_dims(mesh: &LandscapeMeshData) -> Option<(usize, usize)> {
    let n = mesh.positions.len();
    if n < 4 || mesh.normals.len() != n {
        return None;
    }
    // Find row stride from the first row's monotonic X sweep.
    let y0 = mesh.positions[0][1];
    let mut nx = 1usize;
    while nx < n && (mesh.positions[nx][1] - y0).abs() < 1e-3 && mesh.positions[nx][0] > mesh.positions[nx - 1][0] {
        nx += 1;
    }
    if nx >= 2 && n % nx == 0 {
        let ny = n / nx;
        if ny >= 2 {
            return Some((nx, ny));
        }
    }
    let side = (n as f64).sqrt().round() as usize;
    (side >= 2 && side * side == n).then_some((side, side))
}

/// Bilinearly interpolates position and re-normalized surface normal from a regular `(nx, ny)` heightfield mesh.
fn sample_heightfield_mesh(mesh: &LandscapeMeshData, nx: usize, ny: usize, u: f32, v: f32) -> ([f32; 3], [f32; 3]) {
    let fx = u.clamp(0.0, 1.0) * (nx - 1) as f32;
    let fy = v.clamp(0.0, 1.0) * (ny - 1) as f32;
    let x0 = (fx.floor() as usize).min(nx - 1);
    let y0 = (fy.floor() as usize).min(ny - 1);
    let x1 = (x0 + 1).min(nx - 1);
    let y1 = (y0 + 1).min(ny - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;

    let i00 = y0 * nx + x0;
    let i10 = y0 * nx + x1;
    let i01 = y1 * nx + x0;
    let i11 = y1 * nx + x1;

    let a = (1.0 - tx) * (1.0 - ty);
    let b = tx * (1.0 - ty);
    let c = (1.0 - tx) * ty;
    let d = tx * ty;

    let mut pos = [0.0f32; 3];
    let mut nrm = [0.0f32; 3];
    for k in 0..3 {
        pos[k] = mesh.positions[i00][k] * a
            + mesh.positions[i10][k] * b
            + mesh.positions[i01][k] * c
            + mesh.positions[i11][k] * d;
        nrm[k] =
            mesh.normals[i00][k] * a + mesh.normals[i10][k] * b + mesh.normals[i01][k] * c + mesh.normals[i11][k] * d;
    }
    (pos, normalize3(nrm))
}

fn transform_landscape_local_point(tile: &LandscapeTilePod, local: [f32; 3], is_chaos: bool) -> [f64; 3] {
    let s = if is_chaos {
        [1.0, 1.0, 1.0]
    } else {
        tile.transform.scale_xyz
    };
    let scaled = [
        f64::from(local[0]) * s[0],
        f64::from(local[1]) * s[1],
        f64::from(local[2]) * s[2],
    ];
    let rotated = rotate_vec3_quat_f64(tile.transform.rotation_xyzw, scaled);
    [
        rotated[0] + tile.transform.translation_xyz[0],
        rotated[1] + tile.transform.translation_xyz[1],
        rotated[2] + tile.transform.translation_xyz[2],
    ]
}

fn transform_landscape_normal(tile: &LandscapeTilePod, local_normal: [f32; 3]) -> [f32; 3] {
    let r = rotate_vec3_quat_f64(
        tile.transform.rotation_xyzw,
        [
            f64::from(local_normal[0]),
            f64::from(local_normal[1]),
            f64::from(local_normal[2]),
        ],
    );
    normalize3([r[0] as f32, r[1] as f32, r[2] as f32])
}

#[inline]
fn rotate_vec3_quat_f64(q: [f64; 4], v: [f64; 3]) -> [f64; 3] {
    let len_sq = q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3];
    if !len_sq.is_finite() || len_sq < 1e-12 {
        return v;
    }
    let inv = len_sq.sqrt().recip();
    let (qx, qy, qz, qw) = (q[0] * inv, q[1] * inv, q[2] * inv, q[3] * inv);
    let tx = 2.0 * (qy * v[2] - qz * v[1]);
    let ty = 2.0 * (qz * v[0] - qx * v[2]);
    let tz = 2.0 * (qx * v[1] - qy * v[0]);
    [
        v[0] + qw * tx + (qy * tz - qz * ty),
        v[1] + qw * ty + (qz * tx - qx * tz),
        v[2] + qw * tz + (qx * ty - qy * tx),
    ]
}

#[inline]
fn dist_xy(a: [f64; 3], b: [f64; 3]) -> f64 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    (dx * dx + dy * dy).sqrt()
}

#[inline]
fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let len_sq = v[0] * v[0] + v[1] * v[1] + v[2] * v[2];
    if len_sq > 1e-12 && len_sq.is_finite() {
        let inv = len_sq.sqrt().recip();
        [v[0] * inv, v[1] * inv, v[2] * inv]
    } else {
        [0.0, 0.0, 1.0]
    }
}

#[inline]
fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// Builds a right-handed orthonormal `[basis_x, basis_y, basis_z]` frame whose `+Z` axis matches
/// `up_axis` and whose tangent plane is rotated by `yaw_rad`, returning `(basis_cols, quat_xyzw)`.
fn build_aligned_yaw_frame(up_axis: [f32; 3], yaw_rad: f32) -> ([[f32; 3]; 3], [f32; 4]) {
    let z = normalize3(up_axis);
    let ref_x = if z[2].abs() < 0.999 {
        [1.0f32, 0.0, 0.0]
    } else {
        [0.0f32, 1.0, 0.0]
    };
    let t0 = normalize3(cross3(z, ref_x));
    let b0 = normalize3(cross3(z, t0));
    let (sy, cy) = yaw_rad.sin_cos();
    let x = normalize3([
        t0[0] * cy + b0[0] * sy,
        t0[1] * cy + b0[1] * sy,
        t0[2] * cy + b0[2] * sy,
    ]);
    let y = normalize3(cross3(z, x));
    let q = basis_to_quat(x, y, z);
    ([x, y, z], q)
}

fn basis_to_quat(x: [f32; 3], y: [f32; 3], z: [f32; 3]) -> [f32; 4] {
    let m00 = x[0];
    let m01 = y[0];
    let m02 = z[0];
    let m10 = x[1];
    let m11 = y[1];
    let m12 = z[1];
    let m20 = x[2];
    let m21 = y[2];
    let m22 = z[2];
    let tr = m00 + m11 + m22;
    let q = if tr > 0.0 {
        let s = (tr + 1.0).sqrt() * 2.0;
        [(m21 - m12) / s, (m02 - m20) / s, (m10 - m01) / s, 0.25 * s]
    } else if m00 > m11 && m00 > m22 {
        let s = (1.0 + m00 - m11 - m22).sqrt() * 2.0;
        [0.25 * s, (m01 + m10) / s, (m02 + m20) / s, (m21 - m12) / s]
    } else if m11 > m22 {
        let s = (1.0 + m11 - m00 - m22).sqrt() * 2.0;
        [(m01 + m10) / s, 0.25 * s, (m12 + m21) / s, (m02 - m20) / s]
    } else {
        let s = (1.0 + m22 - m00 - m11).sqrt() * 2.0;
        [(m02 + m20) / s, (m12 + m21) / s, 0.25 * s, (m10 - m01) / s]
    };
    let len = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if len > 1e-6 && len.is_finite() {
        [q[0] / len, q[1] / len, q[2] / len, q[3] / len]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    if (edge1 - edge0).abs() < 1e-6 {
        return if x >= edge1 { 1.0 } else { 0.0 };
    }
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

#[inline]
fn u64_to_unit_f64(v: u64) -> f64 {
    ((v >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
}

#[inline]
fn u64_to_unit_f32(v: u64) -> f32 {
    ((v >> 40) as f32) * (1.0 / ((1u32 << 24) as f32))
}

#[inline]
fn halton_base2(index: u64) -> f64 {
    let rev = index.reverse_bits();
    (rev >> 11) as f64 * (1.0 / ((1u64 << 53) as f64))
}

#[inline]
fn halton_base3(mut index: u64) -> f64 {
    let mut f = 1.0f64;
    let mut r = 0.0f64;
    while index > 0 {
        f /= 3.0;
        r += f * (index % 3) as f64;
        index /= 3;
    }
    r
}

/// Ensures `TransformPod` stays referenced even if callers import only heightfield APIs.
#[inline]
#[allow(dead_code)]
fn _assert_transform_pod_align(_: &TransformPod) {}

#[cfg(test)]
mod weightmap_tests {
    use super::*;
    use crate::live_mesh::material_vt::{
        MIP_BULK_DATA, MIP_BULK_SIZE_5B, MIP_SIZE_X, MIP_SIZE_Y, PLATFORM_DATA_MIPS, PLATFORM_DATA_PIXEL_FORMAT,
        TEX2D_PLATFORM_DATA,
    };
    use crate::{globals, SliceMemory, CLIENT_98_15_LAYOUT};

    fn write_bytes(buf: &mut [u8], base: u64, addr: u64, val: &[u8]) {
        let off = (addr - base) as usize;
        buf[off..off + val.len()].copy_from_slice(val);
    }

    fn write_tarray(buf: &mut [u8], base: u64, addr: u64, data: u64, num: u32) {
        write_bytes(buf, base, addr, &data.to_le_bytes());
        write_bytes(buf, base, addr + 8, &num.to_le_bytes());
        write_bytes(buf, base, addr + 12, &num.to_le_bytes());
    }

    fn write_fname_pool_entry(
        buf: &mut [u8],
        base: u64,
        exe_base: u64,
        block_ptr: u64,
        byte_offset: u64,
        name: &str,
    ) -> u32 {
        // Store block 0 pointer in GNamePool + 0x10.
        write_bytes(
            buf,
            base,
            exe_base + u64::from(globals::GNAME_POOL_RVA) + 0x10,
            &block_ptr.to_le_bytes(),
        );
        let hdr = ((name.len() as u16) << 6) | 0; // ANSI, non-wide
        write_bytes(buf, base, block_ptr + byte_offset, &hdr.to_le_bytes());
        write_bytes(buf, base, block_ptr + byte_offset + 2, name.as_bytes());
        (byte_offset / 2) as u32
    }

    fn write_rgba8_texture(
        buf: &mut [u8],
        base: u64,
        tex_addr: u64,
        platform_addr: u64,
        mip_ptrs_addr: u64,
        mip_addr: u64,
        pixels_addr: u64,
        width: u16,
        height: u16,
        pixels_rgba: &[u8],
    ) {
        write_bytes(buf, base, tex_addr + TEX2D_PLATFORM_DATA, &platform_addr.to_le_bytes());
        // PF_R8G8B8A8 = 37 (fallback ID in resolve_pixel_format when exe_base == 0 or table zeroed).
        write_bytes(buf, base, platform_addr + PLATFORM_DATA_PIXEL_FORMAT, &[37u8, 0, 0, 0]);
        write_tarray(buf, base, platform_addr + PLATFORM_DATA_MIPS, mip_ptrs_addr, 1);
        write_bytes(buf, base, mip_ptrs_addr, &mip_addr.to_le_bytes());
        write_bytes(buf, base, mip_addr + MIP_BULK_DATA, &pixels_addr.to_le_bytes());
        let len_le = (pixels_rgba.len() as u64).to_le_bytes();
        write_bytes(buf, base, mip_addr + MIP_BULK_SIZE_5B, &len_le[..5]);
        write_bytes(buf, base, mip_addr + MIP_SIZE_X, &width.to_le_bytes());
        write_bytes(buf, base, mip_addr + MIP_SIZE_Y, &height.to_le_bytes());
        write_bytes(buf, base, pixels_addr, pixels_rgba);
    }

    #[test]
    fn ue583_landscape_and_grass_offsets_match_verified_client_layout() {
        let l = CLIENT_98_15_LAYOUT;
        // Cross-check ULandscapeComponent offsets against CLIENT_98_15_LAYOUT.
        assert_eq!(offsets::PROXY_LANDSCAPE_MATERIAL as usize, l.landscape_proxy_material);
        assert_eq!(
            offsets::PROXY_LANDSCAPE_COMPONENTS as usize,
            l.landscape_proxy_components
        );
        assert_eq!(offsets::COMP_SECTION_BASE_X as usize, l.landscape_comp_section_base_x);
        assert_eq!(offsets::COMP_SECTION_BASE_Y as usize, l.landscape_comp_section_base_y);
        assert_eq!(offsets::COMP_SIZE_QUADS as usize, l.landscape_comp_size_quads);
        assert_eq!(
            offsets::COMP_SUBSECTION_SIZE_QUADS as usize,
            l.landscape_comp_subsection_size_quads
        );
        assert_eq!(offsets::COMP_NUM_SUBSECTIONS as usize, l.landscape_comp_num_subsections);
        assert_eq!(
            offsets::COMP_WEIGHTMAP_SCALE_BIAS as usize,
            l.landscape_comp_weightmap_scale_bias
        );
        assert_eq!(
            offsets::COMP_HEIGHTMAP_SCALE_BIAS as usize,
            l.landscape_comp_heightmap_scale_bias
        );
        assert_eq!(
            offsets::COMP_HEIGHTMAP_TEXTURE as usize,
            l.landscape_comp_heightmap_texture
        );
        assert_eq!(
            offsets::COMP_WEIGHTMAP_TEXTURES as usize,
            l.landscape_comp_weightmap_textures
        );

        // Verify exact UE 5.8.3 client struct alignment/stride invariants from ArkAscended.exe (0x8B49AECB).
        assert_eq!(offsets::COMP_WEIGHTMAP_SUBSECTION_OFFSET, 0x0730);
        assert_eq!(offsets::COMP_WEIGHTMAP_LAYER_ALLOCATIONS, 0x07C0);
        assert_eq!(offsets::COMP_NAMED_GRASS_TYPES, 0x07F0);
        assert_eq!(offsets::COMP_MOBILE_WEIGHTMAP_TEXTURES, 0x08A0);
        assert_eq!(offsets::COMP_MOBILE_WEIGHTMAP_LAYER_ALLOCATIONS, 0x08B8);
        assert_eq!(offsets::COMP_GRASS_DATA_PTR, 0x08C8);
        assert_eq!(offsets::COLLISION_RENDER_COMPONENT_REF, 0x0730);
        assert_eq!(offsets::WLA_STRIDE, 0x0010);
        assert_eq!(offsets::WLA_LAYER_INFO, 0x0000);
        assert_eq!(offsets::WLA_TEXTURE_INDEX, 0x0008);
        assert_eq!(offsets::WLA_TEXTURE_CHANNEL, 0x0009);
        assert_eq!(offsets::LLIO_LAYER_NAME, 0x0028);
        assert_eq!(offsets::LLIO_PHYS_MATERIAL, 0x0030);
        assert_eq!(offsets::LLIO_HARDNESS, 0x0038);
        assert_eq!(offsets::LGT_GRASS_VARIETIES, 0x0028);
        assert_eq!(offsets::GV_STRIDE, 0x0230);
        assert_eq!(offsets::GV_SCALE_X, 0x01F0);
        assert_eq!(offsets::GV_SCALE_Y, 0x01F8);
        assert_eq!(offsets::GV_SCALE_Z, 0x0200);
        assert_eq!(offsets::GV_RANDOM_ROTATION, 0x0210);
        assert_eq!(offsets::GV_ALIGN_TO_SURFACE, 0x0211);
        assert_eq!(offsets::TMAP_NAME_PTR_STRIDE, 0x18);
    }

    #[test]
    fn weightmap_scale_bias_multi_subsection_has_zero_seam_discontinuity() {
        // 2x2 subsections of 3 quads each -> component_size_quads = 6, sub_verts = 4, texture = 8x8.
        // Real UE5 WeightmapScaleBias = [1/8, 1/8, 0.5/8, 0.5/8], WeightmapSubsectionOffset = 4/8 = 0.5.
        let sb = [0.125, 0.125, 0.0625, 0.0625];
        let sub_off = 0.5f32;
        let tex_w = 8usize;
        let tex_h = 8usize;

        // Paint a smooth ramp along world quad coord X = 0..=6, duplicating the shared boundary
        // at quad X=3 into BOTH texel 3 (right edge of sub 0) AND texel 4 (left edge of sub 1),
        // exactly as UE5 cooks landscape weightmaps!
        let mut rgba = vec![0u8; tex_w * tex_h * 4];
        for sy in 0..2usize {
            for ly in 0..4usize {
                let ty = sy * 4 + ly;
                for sx in 0..2usize {
                    for lx in 0..4usize {
                        let tx = sx * 4 + lx;
                        let world_qx = sx * 3 + lx; // 0..=6
                        let val = ((world_qx as f32 / 6.0) * 255.0).round() as u8;
                        let off = (ty * tex_w + tx) * 4;
                        rgba[off] = val;
                        rgba[off + 1] = 255 - val;
                        rgba[off + 2] = 0;
                        rgba[off + 3] = 0;
                    }
                }
            }
        }

        // Check exact endpoints & boundary continuity across the seam at qx = 3.0!
        let sample = |qx: f64, qy: f64| -> f32 {
            let (px, py, min_x, max_x, min_y, max_y) =
                map_weightmap_subsection_texel(qx, qy, 3, 2, sb, sub_off, tex_w, tex_h);
            sample_rgba8_channel_clamped(&rgba, tex_w, 0, px, py, min_x, max_x, min_y, max_y)
        };

        let left_of_seam = sample(2.9999, 3.0);
        let at_seam = sample(3.0, 3.0);
        let right_of_seam = sample(3.0001, 3.0);
        assert!(
            (left_of_seam - at_seam).abs() < 1e-3 && (right_of_seam - at_seam).abs() < 1e-3,
            "seam discontinuity: left={left_of_seam} at={at_seam} right={right_of_seam}"
        );
        assert!((sample(0.0, 0.0) - 0.0).abs() < 1e-3);
        assert!((sample(6.0, 6.0) - 1.0).abs() < 1e-3);

        // Verify subsection clamp prevents bleeding if sub 1 had a different color than sub 0.
        let (px0, _, min_x0, max_x0, _, _) = map_weightmap_subsection_texel(2.9, 1.0, 3, 2, sb, sub_off, tex_w, tex_h);
        assert_eq!((min_x0, max_x0), (0, 3));
        assert!(px0 >= 0.0 && px0 <= 3.0);
        let (px1, _, min_x1, max_x1, _, _) = map_weightmap_subsection_texel(3.1, 1.0, 3, 2, sb, sub_off, tex_w, tex_h);
        assert_eq!((min_x1, max_x1), (4, 7));
        assert!(px1 >= 4.0 && px1 <= 7.0);
    }

    #[test]
    fn weightmap_extracts_and_normalizes_4_and_8_layers_plus_fail_closed_fallback() {
        // Place exe_base inside our synthetic memory slice so GNamePool resolves real FName strings!
        const BASE: u64 = 0x01_0000_0000;
        // Choose exe_base so exe_base + GNAME_POOL_RVA + 0x10 lands at BASE + 0x100.
        let exe_base = (BASE + 0x100) - u64::from(globals::GNAME_POOL_RVA) - 0x10;
        const FNAME_BLOCK: u64 = BASE + 0x200;
        const COLLISION_COMP: u64 = BASE + 0x1000;
        const LANDSCAPE_COMP: u64 = BASE + 0x2000;
        const ALLOC_ARR: u64 = BASE + 0x3000;
        const TEX_ARR: u64 = BASE + 0x3200;
        const LAYER_INFOS: u64 = BASE + 0x3400;
        const TEX0: u64 = BASE + 0x4000;
        const TEX1: u64 = BASE + 0x4400;

        let mut mem = vec![0u8; 0x8000];

        // Wire CollisionComponent -> RenderComponentRef -> LandscapeComponent.
        write_bytes(
            &mut mem,
            BASE,
            COLLISION_COMP + offsets::COLLISION_RENDER_COMPONENT_REF,
            &LANDSCAPE_COMP.to_le_bytes(),
        );

        // Configure 3x3 quads (4x4 vertices, 1 subsection) on LandscapeComponent.
        write_bytes(
            &mut mem,
            BASE,
            LANDSCAPE_COMP + offsets::COMP_SECTION_BASE_X,
            &12i32.to_le_bytes(),
        );
        write_bytes(
            &mut mem,
            BASE,
            LANDSCAPE_COMP + offsets::COMP_SECTION_BASE_Y,
            &24i32.to_le_bytes(),
        );
        write_bytes(
            &mut mem,
            BASE,
            LANDSCAPE_COMP + offsets::COMP_SIZE_QUADS,
            &3i32.to_le_bytes(),
        );
        write_bytes(
            &mut mem,
            BASE,
            LANDSCAPE_COMP + offsets::COMP_SUBSECTION_SIZE_QUADS,
            &3i32.to_le_bytes(),
        );
        write_bytes(
            &mut mem,
            BASE,
            LANDSCAPE_COMP + offsets::COMP_NUM_SUBSECTIONS,
            &1i32.to_le_bytes(),
        );
        for (k, v) in [0.25f64, 0.25, 0.125, 0.125].iter().enumerate() {
            write_bytes(
                &mut mem,
                BASE,
                LANDSCAPE_COMP + offsets::COMP_WEIGHTMAP_SCALE_BIAS + (k * 8) as u64,
                &v.to_le_bytes(),
            );
        }
        write_bytes(
            &mut mem,
            BASE,
            LANDSCAPE_COMP + offsets::COMP_WEIGHTMAP_SUBSECTION_OFFSET,
            &1.0f32.to_le_bytes(),
        );

        // 8 layers across 2 RGBA8 weightmap textures (4 channels each).
        let names = [
            "DrySand",
            "WetSand",
            "BeachGrass",
            "CliffRock",
            "ForestDirt",
            "BeachPebbles",
            "MountainSnow",
            "CustomModLayer",
        ];
        let mut fname_off = 2u64;
        for (i, &name) in names.iter().enumerate() {
            let ci = write_fname_pool_entry(&mut mem, BASE, exe_base, FNAME_BLOCK, fname_off, name);
            fname_off += (2 + name.len() as u64 + 1) & !1;
            let li_ptr = LAYER_INFOS + (i as u64) * 0x60;
            write_bytes(&mut mem, BASE, li_ptr + offsets::LLIO_LAYER_NAME, &ci.to_le_bytes());
            write_bytes(&mut mem, BASE, li_ptr + offsets::LLIO_HARDNESS, &0.75f32.to_le_bytes());
            let alloc = ALLOC_ARR + (i as u64) * offsets::WLA_STRIDE;
            write_bytes(&mut mem, BASE, alloc + offsets::WLA_LAYER_INFO, &li_ptr.to_le_bytes());
            write_bytes(&mut mem, BASE, alloc + offsets::WLA_TEXTURE_INDEX, &[(i / 4) as u8]);
            write_bytes(&mut mem, BASE, alloc + offsets::WLA_TEXTURE_CHANNEL, &[(i % 4) as u8]);
        }

        // Write 4x4 RGBA8 pixels for TEX0 and TEX1 (unnormalized raw values to prove exact normalization).
        let mut pix0 = vec![0u8; 4 * 4 * 4];
        let mut pix1 = vec![0u8; 4 * 4 * 4];
        for y in 0..4usize {
            for x in 0..4usize {
                let o = (y * 4 + x) * 4;
                // Deliberately unnormalized sum = 100+60+40+20 + 20+10+5+5 = 260 (>255)
                pix0[o..o + 4].copy_from_slice(&[100, 60, 40, 20]);
                pix1[o..o + 4].copy_from_slice(&[20, 10, 5, 5]);
            }
        }
        write_rgba8_texture(
            &mut mem,
            BASE,
            TEX0,
            TEX0 + 0x200,
            TEX0 + 0x260,
            TEX0 + 0x280,
            TEX0 + 0x300,
            4,
            4,
            &pix0,
        );
        write_rgba8_texture(
            &mut mem,
            BASE,
            TEX1,
            TEX1 + 0x200,
            TEX1 + 0x260,
            TEX1 + 0x280,
            TEX1 + 0x300,
            4,
            4,
            &pix1,
        );

        write_bytes(&mut mem, BASE, TEX_ARR, &TEX0.to_le_bytes());
        write_bytes(&mut mem, BASE, TEX_ARR + 8, &TEX1.to_le_bytes());
        write_tarray(
            &mut mem,
            BASE,
            LANDSCAPE_COMP + offsets::COMP_WEIGHTMAP_TEXTURES,
            TEX_ARR,
            2,
        );

        // --- Case A: 4-layer extraction via Chaos collision component back-pointer ---
        write_tarray(
            &mut mem,
            BASE,
            LANDSCAPE_COMP + offsets::COMP_WEIGHTMAP_LAYER_ALLOCATIONS,
            ALLOC_ARR,
            4,
        );
        let tile = LandscapeTilePod {
            component_ptr: COLLISION_COMP,
            _pad0: 1,
            ..Default::default()
        };
        let reader = SliceMemory::new(BASE, &mem);
        let wm4 = read_landscape_weightmap_tile(&reader, exe_base, &tile).expect("4-layer tile");
        assert_eq!(wm4.landscape_component_ptr, LANDSCAPE_COMP);
        assert_eq!(wm4.layers.len(), 4);
        assert!(wm4.splat1_rgba8.is_empty());
        assert_eq!(wm4.layers[0].layer_name, "DrySand");
        assert_eq!(wm4.layers[0].layer_kind, LandscapeLayerKind::DrySand);
        assert_eq!(wm4.layers[1].layer_kind, LandscapeLayerKind::WetSand);
        assert_eq!(wm4.layers[2].layer_kind, LandscapeLayerKind::Grass);
        assert_eq!(wm4.layers[3].layer_kind, LandscapeLayerKind::Rock);
        assert!(!wm4.used_fallback_weights);
        let sum4: u32 = wm4.splat0_rgba8[0..4].iter().map(|&b| u32::from(b)).sum();
        assert_eq!(sum4, 255);

        // --- Case B: 8-layer extraction across 2 textures ---
        write_tarray(
            &mut mem,
            BASE,
            LANDSCAPE_COMP + offsets::COMP_WEIGHTMAP_LAYER_ALLOCATIONS,
            ALLOC_ARR,
            8,
        );
        let reader8 = SliceMemory::new(BASE, &mem);
        let wm8 = read_landscape_weightmap_tile(&reader8, exe_base, &tile).expect("8-layer tile");
        assert_eq!(wm8.layers.len(), 8);
        assert_eq!(wm8.splat1_rgba8.len(), 4 * 4 * 4);
        assert_eq!(wm8.layers[4].layer_kind, LandscapeLayerKind::Dirt);
        assert_eq!(wm8.layers[5].layer_kind, LandscapeLayerKind::Pebbles);
        assert_eq!(wm8.layers[6].layer_kind, LandscapeLayerKind::Snow);
        assert_eq!(wm8.layers[7].layer_kind, LandscapeLayerKind::Other);
        assert_eq!(wm8.referenced_texture_count, 2);
        assert_eq!(wm8.readable_texture_count, 2);
        for t in 0..(4 * 4) {
            let s0: u32 = wm8.splat0_rgba8[t * 4..t * 4 + 4].iter().map(|&b| u32::from(b)).sum();
            let s1: u32 = wm8.splat1_rgba8[t * 4..t * 4 + 4].iter().map(|&b| u32::from(b)).sum();
            assert_eq!(s0 + s1, 255, "8-layer weights must sum to exact 255");
            let sem_s: u32 = wm8.semantic_splat_rgba8[t * 4..t * 4 + 4]
                .iter()
                .map(|&b| u32::from(b))
                .sum();
            assert_eq!(sem_s, 255, "semantic splat must sum to exact 255");
        }

        // --- Case C: Sparse/unreadable TEX1 fail-closed fallback ---
        write_bytes(&mut mem, BASE, TEX1 + TEX2D_PLATFORM_DATA, &0u64.to_le_bytes());
        let reader_sparse = SliceMemory::new(BASE, &mem);
        let wm_sparse = read_landscape_weightmap_tile(&reader_sparse, exe_base, &tile).expect("sparse fallback tile");
        assert_eq!(wm_sparse.referenced_texture_count, 2);
        assert_eq!(wm_sparse.readable_texture_count, 1);
        assert!(wm_sparse.used_fallback_weights);
        assert!(wm_sparse.layers[0].source_readable);
        assert!(!wm_sparse.layers[4].source_readable);
        let w = wm_sparse.weights_at_texel(1, 1);
        let sum_f: f32 = w.iter().sum();
        assert!((sum_f - 1.0).abs() < 0.01);
        assert_eq!(w[4], 0.0);
    }

    #[test]
    fn grass_type_and_variety_extraction_reads_tmap_and_struct_fields() {
        const BASE: u64 = 0x01_0000_0000;
        let exe_base = (BASE + 0x100) - u64::from(globals::GNAME_POOL_RVA) - 0x10;
        const FNAME_BLOCK: u64 = BASE + 0x200;
        const COMP: u64 = BASE + 0x1000;
        const MAP_ELEMS: u64 = BASE + 0x2000;
        const GRASS_TYPE: u64 = BASE + 0x2400;
        const VARIETIES: u64 = BASE + 0x2600;
        const MESH_OBJ: u64 = BASE + 0x3000;

        let mut mem = vec![0u8; 0x4000];
        let key_ci = write_fname_pool_entry(&mut mem, BASE, exe_base, FNAME_BLOCK, 2, "BeachPebbles");
        let mesh_ci = write_fname_pool_entry(&mut mem, BASE, exe_base, FNAME_BLOCK, 32, "SM_BeachPebble_01");
        let gt_ci = write_fname_pool_entry(&mut mem, BASE, exe_base, FNAME_BLOCK, 64, "LGT_IslandBeach");

        // UObject::NamePrivate (+0x18) on Mesh & GrassType
        write_bytes(&mut mem, BASE, MESH_OBJ + 0x18, &mesh_ci.to_le_bytes());
        write_bytes(&mut mem, BASE, GRASS_TYPE + 0x18, &gt_ci.to_le_bytes());

        // Populate ULandscapeComponent::NamedGrassTypes TMap (+0x07F0) with 2 slots, only slot 1 allocated!
        let map_addr = COMP + offsets::COMP_NAMED_GRASS_TYPES;
        write_bytes(
            &mut mem,
            BASE,
            map_addr + offsets::TMAP_ELEMENTS_DATA,
            &MAP_ELEMS.to_le_bytes(),
        );
        write_bytes(
            &mut mem,
            BASE,
            map_addr + offsets::TMAP_ELEMENTS_NUM,
            &2i32.to_le_bytes(),
        );
        write_bytes(
            &mut mem,
            BASE,
            map_addr + offsets::TMAP_ALLOC_INLINE,
            &0b10u32.to_le_bytes(),
        );
        write_bytes(
            &mut mem,
            BASE,
            map_addr + offsets::TMAP_ALLOC_NUM_BITS,
            &2i32.to_le_bytes(),
        );
        let elem1 = MAP_ELEMS + offsets::TMAP_NAME_PTR_STRIDE;
        write_bytes(
            &mut mem,
            BASE,
            elem1 + offsets::TMAP_NAME_PTR_KEY,
            &key_ci.to_le_bytes(),
        );
        write_bytes(
            &mut mem,
            BASE,
            elem1 + offsets::TMAP_NAME_PTR_VALUE,
            &GRASS_TYPE.to_le_bytes(),
        );

        // Populate ULandscapeGrassType -> 1 FGrassVariety
        write_tarray(&mut mem, BASE, GRASS_TYPE + offsets::LGT_GRASS_VARIETIES, VARIETIES, 1);
        write_bytes(&mut mem, BASE, GRASS_TYPE + offsets::LGT_LAYER_ID, &3i32.to_le_bytes());
        write_bytes(
            &mut mem,
            BASE,
            VARIETIES + offsets::GV_GRASS_MESH,
            &MESH_OBJ.to_le_bytes(),
        );
        write_bytes(
            &mut mem,
            BASE,
            VARIETIES + offsets::GV_GRASS_DENSITY,
            &24.5f32.to_le_bytes(),
        );
        write_bytes(&mut mem, BASE, VARIETIES + offsets::GV_USE_GRID, &[1u8]);
        write_bytes(
            &mut mem,
            BASE,
            VARIETIES + offsets::GV_PLACEMENT_JITTER,
            &0.85f32.to_le_bytes(),
        );
        write_bytes(
            &mut mem,
            BASE,
            VARIETIES + offsets::GV_START_CULL_DISTANCE,
            &3500i32.to_le_bytes(),
        );
        write_bytes(
            &mut mem,
            BASE,
            VARIETIES + offsets::GV_END_CULL_DISTANCE,
            &5500i32.to_le_bytes(),
        );
        write_bytes(
            &mut mem,
            BASE,
            VARIETIES + offsets::GV_ALLOWED_DENSITY_RANGE,
            &0.25f32.to_le_bytes(),
        );
        write_bytes(
            &mut mem,
            BASE,
            VARIETIES + offsets::GV_ALLOWED_DENSITY_RANGE + 4,
            &0.95f32.to_le_bytes(),
        );
        write_bytes(&mut mem, BASE, VARIETIES + offsets::GV_SCALING, &[2u8]); // LockXY
        write_bytes(&mut mem, BASE, VARIETIES + offsets::GV_SCALE_X, &0.6f32.to_le_bytes());
        write_bytes(
            &mut mem,
            BASE,
            VARIETIES + offsets::GV_SCALE_X + 4,
            &1.4f32.to_le_bytes(),
        );
        write_bytes(&mut mem, BASE, VARIETIES + offsets::GV_SCALE_Z, &0.5f32.to_le_bytes());
        write_bytes(
            &mut mem,
            BASE,
            VARIETIES + offsets::GV_SCALE_Z + 4,
            &1.2f32.to_le_bytes(),
        );
        write_bytes(&mut mem, BASE, VARIETIES + offsets::GV_RANDOM_ROTATION, &[1u8]);
        write_bytes(&mut mem, BASE, VARIETIES + offsets::GV_ALIGN_TO_SURFACE, &[1u8]);
        write_bytes(&mut mem, BASE, VARIETIES + offsets::GV_SURFACE_FILTER, &[1u8]); // UpFacing

        let tile = LandscapeTilePod {
            component_ptr: COMP,
            _pad0: 0,
            ..Default::default()
        };
        let varieties = read_landscape_grass_varieties(&SliceMemory::new(BASE, &mem), exe_base, &tile);
        assert_eq!(varieties.len(), 1);
        let v = &varieties[0];
        assert_eq!(v.grass_type_name, "LGT_IslandBeach");
        assert_eq!(v.grass_mesh_name, "SM_BeachPebble_01");
        assert_eq!(v.clutter_kind, ClutterKind::BeachPebble);
        assert!((v.grass_density - 24.5).abs() < 1e-4);
        assert_eq!(v.start_cull_distance, 3500);
        assert_eq!(v.end_cull_distance, 5500);
        assert_eq!(v.scaling, GrassScalingMode::LockXY);
        assert!(v.random_rotation && v.align_to_surface);
        assert_eq!(v.surface_filter, GrassSurfaceFilter::UpFacing);
    }

    #[test]
    fn deterministic_clutter_scatter_respects_masks_slope_water_and_normals() {
        // Build a 17x17 (1600 cm x 1600 cm = 16m x 16m) sloping beach heightfield:
        // - y in [0..4] (0..400 cm): underwater (z = -200..0 cm), painted WetSand
        // - y in [4..10] (400..1000 cm): gentle dry beach slope (+15 deg, z = 0..+160 cm), painted DrySand
        // - y in [10..17] (1000..1600 cm): steep cliff (+60 deg, z = 160..+1200 cm), painted DrySand + Rock
        let n = 17usize;
        let step_cm = 100.0f32;
        let mut positions = Vec::with_capacity(n * n);
        let mut uvs = Vec::with_capacity(n * n);
        for iy in 0..n {
            let y = iy as f32 * step_cm;
            let z = if iy <= 4 {
                -200.0 + (iy as f32) * 50.0
            } else if iy <= 10 {
                (iy - 4) as f32 * 26.8 // ~15 deg gentle beach slope
            } else {
                6.0 * 26.8 + (iy - 10) as f32 * 173.2 // ~60 deg cliff!
            };
            for ix in 0..n {
                positions.push([ix as f32 * step_cm, y, z]);
                uvs.push([ix as f32 / 16.0, iy as f32 / 16.0]);
            }
        }
        let mut normals = Vec::with_capacity(n * n);
        for iy in 0..n {
            let y0 = iy.saturating_sub(1);
            let y1 = (iy + 1).min(n - 1);
            for ix in 0..n {
                let x0 = ix.saturating_sub(1);
                let x1 = (ix + 1).min(n - 1);
                let dz_dx =
                    (positions[iy * n + x1][2] - positions[iy * n + x0][2]) / ((x1 - x0).max(1) as f32 * step_cm);
                let dz_dy =
                    (positions[y1 * n + ix][2] - positions[y0 * n + ix][2]) / ((y1 - y0).max(1) as f32 * step_cm);
                normals.push(normalize3([-dz_dx, -dz_dy, 1.0]));
            }
        }
        let mesh = LandscapeMeshData {
            positions,
            normals,
            uvs,
            indices: Vec::new(),
            min_local: [0.0, 0.0, -200.0],
            max_local: [1600.0, 1600.0, 1200.0],
        };

        // Construct a 17x17 real weightmap:
        //   y < 4: 100% WetSand (layer 1)
        //   y in 4..17: 100% DrySand (layer 0) on x < 12, 100% Grass (layer 2) on x >= 12
        let mut splat0 = vec![0u8; n * n * 4];
        for iy in 0..n {
            for ix in 0..n {
                let o = (iy * n + ix) * 4;
                if iy < 4 {
                    splat0[o..o + 4].copy_from_slice(&[0, 255, 0, 0]);
                } else if ix < 12 {
                    splat0[o..o + 4].copy_from_slice(&[255, 0, 0, 0]);
                } else {
                    splat0[o..o + 4].copy_from_slice(&[0, 0, 255, 0]);
                }
            }
        }
        let wm = LandscapeWeightmapTile {
            landscape_component_ptr: 0x5000,
            landscape_proxy_ptr: 0,
            section_base_x: 0,
            section_base_y: 0,
            component_size_quads: 16,
            subsection_size_quads: 16,
            num_subsections: 1,
            weightmap_scale_bias: [1.0 / 17.0, 1.0 / 17.0, 0.5 / 17.0, 0.5 / 17.0],
            weightmap_subsection_offset: 1.0,
            width: n as u32,
            height: n as u32,
            layers: vec![
                WeightmapLayerInfo {
                    layer_name: "DrySand".into(),
                    layer_kind: LandscapeLayerKind::DrySand,
                    layer_info_ptr: 0,
                    phys_material_ptr: 0,
                    hardness: 0.5,
                    blend_method: 0,
                    texture_index: 0,
                    channel: 0,
                    source_readable: true,
                },
                WeightmapLayerInfo {
                    layer_name: "WetSand".into(),
                    layer_kind: LandscapeLayerKind::WetSand,
                    layer_info_ptr: 0,
                    phys_material_ptr: 0,
                    hardness: 0.5,
                    blend_method: 0,
                    texture_index: 0,
                    channel: 1,
                    source_readable: true,
                },
                WeightmapLayerInfo {
                    layer_name: "Grass".into(),
                    layer_kind: LandscapeLayerKind::Grass,
                    layer_info_ptr: 0,
                    phys_material_ptr: 0,
                    hardness: 0.5,
                    blend_method: 0,
                    texture_index: 0,
                    channel: 2,
                    source_readable: true,
                },
            ],
            splat0_rgba8: splat0.clone(),
            splat1_rgba8: Vec::new(),
            semantic_splat_rgba8: splat0,
            referenced_texture_count: 1,
            readable_texture_count: 1,
            used_fallback_weights: false,
        };

        let tile = LandscapeTilePod {
            component_ptr: 0x5000,
            transform: TransformPod {
                rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
                translation_xyz: [1000.0, 2000.0, 0.0],
                scale_xyz: [1.0, 1.0, 1.0],
            },
            component_size_quads: 16,
            subsection_size_quads: 16,
            num_subsections: 1,
            _pad0: 1,
            ..Default::default()
        };

        let rules = default_beach_clutter_rules();
        let b1 = generate_landscape_clutter(&tile, &mesh, &wm, &rules, 0.0, 42).expect("batch 1");
        let b2 = generate_landscape_clutter(&tile, &mesh, &wm, &rules, 0.0, 42).expect("batch 2");
        // 100% deterministic across runs!
        assert_eq!(b1.instances, b2.instances);
        assert!(
            !b1.instances.is_empty(),
            "beach pebbles and grass tufts must spawn on valid dry sand / grass bands"
        );

        let mut saw_pebble = false;
        let mut saw_grass = false;
        for inst in &b1.instances {
            // Underwater cutoff: water_level_z = 0.0, all default rules require z >= +2 cm.
            assert!(
                inst.world_position[2] >= 2.0,
                "underwater clutter leaked at z={}",
                inst.world_position[2]
            );
            // Steep cliff (~60 deg, y > 1050 cm) must reject all beach pebbles/driftwood/grass (max_slope <= 42 deg).
            let local_y = inst.world_position[1] - tile.transform.translation_xyz[1];
            assert!(
                local_y <= 1060.0,
                "clutter spawned on 60 deg cliff at local_y={local_y}, normal={:?}",
                inst.surface_normal
            );
            // DrySand pebbles must stay on DrySand (local_x < 1220 cm); Grass tufts on Grass (local_x > 1100 cm).
            let local_x = inst.world_position[0] - tile.transform.translation_xyz[0];
            if inst.clutter_kind == ClutterKind::BeachPebble {
                saw_pebble = true;
                assert!(local_x < 1220.0, "pebble spawned outside DrySand at local_x={local_x}");
            }
            if inst.clutter_kind == ClutterKind::GrassTuft {
                saw_grass = true;
                assert!(
                    local_x > 1080.0,
                    "grass tuft spawned outside Grass mask at local_x={local_x}"
                );
            }
            // Verify surface normal alignment: transformed +Z column of tile_relative_rows must align with surface_normal!
            let col_z = normalize3([
                inst.tile_relative_rows[0][2],
                inst.tile_relative_rows[1][2],
                inst.tile_relative_rows[2][2],
            ]);
            let dot = col_z[0] * inst.surface_normal[0]
                + col_z[1] * inst.surface_normal[1]
                + col_z[2] * inst.surface_normal[2];
            assert!(
                dot > 0.999,
                "instance +Z axis {col_z:?} misaligned with terrain normal {:?} (dot={dot})",
                inst.surface_normal
            );
        }
        assert!(saw_pebble, "expected DrySand BeachPebble instances");
        assert!(saw_grass, "expected Grass GrassTuft instances");
    }

    /// Stage 3E.2 regression: the camera's real beach tile (Stage 3C.5 proof,
    /// `zero_inst=26`) — Island paint layers
    /// `["Data_Wetness","Beach_Sands","Cliff_Talus_Gravel","Riverbed",
    /// "Grass_and_UW_Grass","Jungle_and_Coral","Data_Rockiness","Data_Fertility"]`,
    /// sand-dominant splat, camera ground Z = -14293.64 cm with
    /// `water_level_z = -14460.235 cm` (+166 cm above water) — must scatter
    /// >50 above-water shoreline pebbles/driftwood instead of 0 instances.
    #[test]
    fn beach_sands_coastal_tile_scatters_shoreline_clutter_not_zero() {
        // Real Island layer-name classification (root cause #2: gravel/riverbed).
        assert_eq!(
            LandscapeLayerKind::from_layer_name("Beach_Sands"),
            LandscapeLayerKind::DrySand
        );
        assert_eq!(
            LandscapeLayerKind::from_layer_name("Cliff_Talus_Gravel"),
            LandscapeLayerKind::Pebbles
        );
        assert_eq!(
            LandscapeLayerKind::from_layer_name("Riverbed"),
            LandscapeLayerKind::Pebbles
        );
        assert_eq!(
            LandscapeLayerKind::from_layer_name("Data_Wetness"),
            LandscapeLayerKind::Other
        );
        assert_eq!(
            LandscapeLayerKind::from_layer_name("Grass_and_UW_Grass"),
            LandscapeLayerKind::Grass
        );

        let water_level_z = -14_460.235f64;
        let n = 33usize; // 33x33 verts, 100 cm steps -> 3200x3200 cm coastal tile
        let mut positions = Vec::with_capacity(n * n);
        let mut uvs = Vec::with_capacity(n * n);
        for iy in 0..n {
            // Local Z 166..422 cm == +166..+422 cm above water (camera beach +166 cm).
            let z = 166.0 + (iy as f32) * 8.0;
            for ix in 0..n {
                positions.push([ix as f32 * 100.0, iy as f32 * 100.0, z]);
                uvs.push([ix as f32 / 32.0, iy as f32 / 32.0]);
            }
        }
        let mut normals = Vec::with_capacity(n * n);
        for iy in 0..n {
            let y0 = iy.saturating_sub(1);
            let y1 = (iy + 1).min(n - 1);
            for ix in 0..n {
                let x0 = ix.saturating_sub(1);
                let x1 = (ix + 1).min(n - 1);
                let dz_dx = (positions[iy * n + x1][2] - positions[iy * n + x0][2]) / ((x1 - x0).max(1) as f32 * 100.0);
                let dz_dy = (positions[y1 * n + ix][2] - positions[y0 * n + ix][2]) / ((y1 - y0).max(1) as f32 * 100.0);
                normals.push(normalize3([-dz_dx, -dz_dy, 1.0]));
            }
        }
        let mesh = LandscapeMeshData {
            positions,
            normals,
            uvs,
            indices: Vec::new(),
            min_local: [0.0, 0.0, 166.0],
            max_local: [3200.0, 3200.0, 422.0],
        };

        // 8 real Island layers; splat0 = layers 0..4 = 85% Beach_Sands,
        // 10% Cliff_Talus_Gravel, 5% Riverbed (217+25+13 = 255).
        let layer_names = [
            "Data_Wetness",
            "Beach_Sands",
            "Cliff_Talus_Gravel",
            "Riverbed",
            "Grass_and_UW_Grass",
            "Jungle_and_Coral",
            "Data_Rockiness",
            "Data_Fertility",
        ];
        let layers: Vec<WeightmapLayerInfo> = layer_names
            .iter()
            .enumerate()
            .map(|(i, name)| WeightmapLayerInfo {
                layer_name: (*name).to_string(),
                layer_kind: LandscapeLayerKind::from_layer_name(name),
                layer_info_ptr: 0,
                phys_material_ptr: 0,
                hardness: 0.5,
                blend_method: 0,
                texture_index: (i / 4) as u8,
                channel: (i % 4) as u8,
                source_readable: true,
            })
            .collect();
        let mut splat0 = vec![0u8; n * n * 4];
        for px in splat0.chunks_exact_mut(4) {
            px.copy_from_slice(&[0, 217, 25, 13]);
        }
        let wm = LandscapeWeightmapTile {
            landscape_component_ptr: 0x6000,
            landscape_proxy_ptr: 0,
            section_base_x: 0,
            section_base_y: 0,
            component_size_quads: 32,
            subsection_size_quads: 32,
            num_subsections: 1,
            weightmap_scale_bias: [1.0 / 33.0, 1.0 / 33.0, 0.5 / 33.0, 0.5 / 33.0],
            weightmap_subsection_offset: 1.0,
            width: n as u32,
            height: n as u32,
            layers,
            splat0_rgba8: splat0.clone(),
            splat1_rgba8: vec![0u8; n * n * 4],
            semantic_splat_rgba8: splat0,
            referenced_texture_count: 2,
            readable_texture_count: 2,
            used_fallback_weights: false,
        };
        // DrySand family weight = Beach_Sands + gravel + riverbed = 1.0 (root cause #2).
        let dry_w = wm.sample_kind_weight(0.5, 0.5, LandscapeLayerKind::DrySand);
        assert!(dry_w > 0.99, "DrySand family weight at beach center = {dry_w}");
        let pebble_w = wm.sample_kind_weight(0.5, 0.5, LandscapeLayerKind::Pebbles);
        assert!((pebble_w - 38.0 / 255.0).abs() < 0.01, "Pebbles weight = {pebble_w}");

        let tile = LandscapeTilePod {
            component_ptr: 0x6000,
            transform: TransformPod {
                rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
                translation_xyz: [10_000.0, 20_000.0, water_level_z],
                scale_xyz: [1.0, 1.0, 1.0],
            },
            component_size_quads: 32,
            subsection_size_quads: 32,
            num_subsections: 1,
            _pad0: 1,
            ..Default::default()
        };

        let rules = default_beach_clutter_rules();
        let batch =
            generate_landscape_clutter(&tile, &mesh, &wm, &rules, water_level_z, 42).expect("beach clutter batch");
        assert!(
            batch.instances.len() > 50,
            "sand-dominant beach tile must scatter >50 shoreline instances, got {}",
            batch.instances.len()
        );
        let mut saw_pebble = false;
        let mut saw_driftwood = false;
        for inst in &batch.instances {
            let above = inst.world_position[2] - water_level_z;
            assert!(
                above >= 160.0,
                "instance below the +166 cm beach band at above_water={above}"
            );
            saw_pebble |= inst.clutter_kind == ClutterKind::BeachPebble;
            saw_driftwood |= inst.clutter_kind == ClutterKind::Driftwood;
        }
        assert!(saw_pebble, "expected BeachPebble instances on Beach_Sands");
        assert!(saw_driftwood, "expected Driftwood instances on Beach_Sands");

        // Root causes #1+#3: a legacy variety cooking `SurfaceFilter=None` and a
        // degenerate `[0, 0]` AllowedDensityRange must still scatter (UE5: None =
        // no filtering; unset interval = ungated), not zero the whole tile.
        let variety = LandscapeGrassVarietyDesc {
            grass_type_ptr: 0xAA01,
            grass_type_name: "GT_Island_Beach".into(),
            variety_index: 0,
            layer_id: 1,
            grass_mesh_ptr: 0xBEEF,
            grass_mesh_name: "SM_BeachPebble_01".into(),
            grass_density: 18.0,
            use_grid: true,
            placement_jitter: 0.9,
            min_draw_distance: 0,
            start_cull_distance: 2800,
            end_cull_distance: 4200,
            allowed_density_range: [0.0, 0.0],
            scaling: GrassScalingMode::Uniform,
            scale_x: [0.6, 1.5],
            scale_y: [0.6, 1.5],
            scale_z: [0.5, 1.2],
            weight_attenuates_max_scale: false,
            max_scale_weight_attenuation: 1.0,
            random_rotation: true,
            align_to_surface: true,
            align_to_triangle_normals: false,
            cast_dynamic_shadow: false,
            surface_filter: GrassSurfaceFilter::None,
            clutter_kind: ClutterKind::BeachPebble,
        };
        let rule =
            ClutterScatterRule::from_grass_variety(&variety, ClutterWeightMask::Kind(LandscapeLayerKind::DrySand));
        assert_eq!(rule.allowed_weight_range, [0.0, 1.0]);
        let legacy =
            generate_landscape_clutter(&tile, &mesh, &wm, &[rule], water_level_z, 7).expect("legacy-variety batch");
        assert!(
            legacy.instances.len() > 50,
            "SurfaceFilter=None + degenerate range variety must scatter >50, got {}",
            legacy.instances.len()
        );
        assert!(legacy.instances.iter().all(|i| i.mesh_ptr == 0xBEEF));
    }

    /// Stage 3H.2 regression on the real spawn geometry: a full 256 m Island
    /// coastal tile (camera `(-105183, 225079, -14294)`, ocean
    /// `water_level_z = -14460.235`, +166 cm above water) painted with the 8
    /// real layers must scatter hundreds of beach instances — not `zero_inst`
    /// — including WetSand-masked shoreline rocks (Island has no WetSand
    /// paint layer; the shoreline family is gravel/riverbed/`Data_Wetness`)
    /// and a variety cooking a tiny 15 m `EndCullDistance` (floored to 60 m).
    #[test]
    fn real_island_255m_beach_tile_scatters_hundreds_not_zero() {
        let water_level_z = -14_460.235f64;
        let n = 65usize; // 65x65 verts, 400 cm steps -> 25600x25600 cm tile
        let mut positions = Vec::with_capacity(n * n);
        let mut uvs = Vec::with_capacity(n * n);
        for iy in 0..n {
            // Above-water elevation sweeps the shoreline: -300 cm (ocean floor)
            // through the waterline at iy=12 to +1300 cm (upper beach) at iy=64.
            let above = -300.0 + (iy as f32) * 25.0;
            for ix in 0..n {
                positions.push([ix as f32 * 400.0, iy as f32 * 400.0, above]);
                uvs.push([ix as f32 / 64.0, iy as f32 / 64.0]);
            }
        }
        let mut normals = Vec::with_capacity(n * n);
        for iy in 0..n {
            let y0 = iy.saturating_sub(1);
            let y1 = (iy + 1).min(n - 1);
            for ix in 0..n {
                let x0 = ix.saturating_sub(1);
                let x1 = (ix + 1).min(n - 1);
                let dz_dx = (positions[iy * n + x1][2] - positions[iy * n + x0][2]) / ((x1 - x0).max(1) as f32 * 400.0);
                let dz_dy = (positions[y1 * n + ix][2] - positions[y0 * n + ix][2]) / ((y1 - y0).max(1) as f32 * 400.0);
                normals.push(normalize3([-dz_dx, -dz_dy, 1.0]));
            }
        }
        let mesh = LandscapeMeshData {
            positions,
            normals,
            uvs,
            indices: Vec::new(),
            min_local: [0.0, 0.0, -300.0],
            max_local: [25_600.0, 25_600.0, 1_300.0],
        };

        let layer_names = [
            "Data_Wetness",
            "Beach_Sands",
            "Cliff_Talus_Gravel",
            "Riverbed",
            "Grass_and_UW_Grass",
            "Jungle_and_Coral",
            "Data_Rockiness",
            "Data_Fertility",
        ];
        let layers: Vec<WeightmapLayerInfo> = layer_names
            .iter()
            .enumerate()
            .map(|(i, name)| WeightmapLayerInfo {
                layer_name: (*name).to_string(),
                layer_kind: LandscapeLayerKind::from_layer_name(name),
                layer_info_ptr: 0,
                phys_material_ptr: 0,
                hardness: 0.5,
                blend_method: 0,
                texture_index: (i / 4) as u8,
                channel: (i % 4) as u8,
                source_readable: true,
            })
            .collect();
        let mut splat0 = vec![0u8; n * n * 4];
        for px in splat0.chunks_exact_mut(4) {
            px.copy_from_slice(&[60, 120, 45, 30]);
        }
        let wm = LandscapeWeightmapTile {
            landscape_component_ptr: 0x6000,
            landscape_proxy_ptr: 0,
            section_base_x: 0,
            section_base_y: 0,
            component_size_quads: 64,
            subsection_size_quads: 64,
            num_subsections: 1,
            weightmap_scale_bias: [1.0 / 65.0, 1.0 / 65.0, 0.5 / 65.0, 0.5 / 65.0],
            weightmap_subsection_offset: 1.0,
            width: n as u32,
            height: n as u32,
            layers,
            splat0_rgba8: splat0.clone(),
            splat1_rgba8: vec![0u8; n * n * 4],
            semantic_splat_rgba8: splat0,
            referenced_texture_count: 2,
            readable_texture_count: 2,
            used_fallback_weights: false,
        };
        // WetSand family on Island = Data_Wetness(60) + gravel(45) + riverbed(30).
        let wet_w = wm.sample_kind_weight(0.5, 0.5, LandscapeLayerKind::WetSand);
        assert!(
            wet_w > 0.5,
            "WetSand shoreline family weight at beach = {wet_w} (Island has no WetSand paint layer)"
        );

        // Chaos-style tile (unit scale, positions already cm) positioned so the
        // real spawn camera sits inside it at local (10000, 7200) cm, +150 cm
        // above water on the beach band (camera ground is +166 cm).
        let tile = LandscapeTilePod {
            component_ptr: 0x6000,
            transform: TransformPod {
                rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
                translation_xyz: [-115_183.0, 217_879.0, water_level_z],
                scale_xyz: [1.0, 1.0, 1.0],
            },
            component_size_quads: 64,
            subsection_size_quads: 64,
            num_subsections: 1,
            _pad0: 1,
            ..Default::default()
        };

        let mut rules = default_beach_clutter_rules();
        // Shoreline-rock variety masked WetSand with a tiny cooked 15 m cull.
        let shore_variety = LandscapeGrassVarietyDesc {
            grass_type_ptr: 0xAA77,
            grass_type_name: "GT_Island_ShoreRocks".into(),
            variety_index: 9,
            layer_id: 1,
            grass_mesh_ptr: 0xBEEF,
            grass_mesh_name: "SM_SmallRock_01".into(),
            grass_density: 10.0,
            use_grid: true,
            placement_jitter: 0.85,
            min_draw_distance: 0,
            start_cull_distance: 900,
            end_cull_distance: 1500,
            allowed_density_range: [0.1, 1.0],
            scaling: GrassScalingMode::Uniform,
            scale_x: [0.7, 1.8],
            scale_y: [0.7, 1.8],
            scale_z: [0.5, 1.3],
            weight_attenuates_max_scale: false,
            max_scale_weight_attenuation: 1.0,
            random_rotation: true,
            align_to_surface: true,
            align_to_triangle_normals: false,
            cast_dynamic_shadow: false,
            surface_filter: GrassSurfaceFilter::UpFacing,
            clutter_kind: ClutterKind::ShorelineRock,
        };
        let shore_rule = ClutterScatterRule::from_grass_variety(
            &shore_variety,
            ClutterWeightMask::Kind(LandscapeLayerKind::WetSand),
        );
        assert_eq!(
            shore_rule.end_cull_cm, MIN_CLUTTER_END_CULL_CM,
            "tiny 1500 cm cooked EndCullDistance must floor to 60 m"
        );
        rules.push(shore_rule);

        let batch = generate_landscape_clutter(&tile, &mesh, &wm, &rules, water_level_z, 42).expect("beach batch");
        assert!(
            batch.instances.len() > 200,
            "256 m Island beach tile must scatter hundreds of instances, got {}",
            batch.instances.len()
        );
        assert!(
            batch.instances.iter().all(|i| i.end_cull_cm >= MIN_CLUTTER_END_CULL_CM),
            "every instance must carry the 60 m end-cull floor"
        );
        assert!(
            batch.instances.iter().any(|i| i.mesh_ptr == 0xBEEF),
            "WetSand-masked shoreline rocks must scatter on gravel/riverbed/wetness shoreline"
        );
        // Instances exist in the camera's real foreground (spawn point inside
        // the tile), not only on distant tile corners.
        let near = batch
            .instances
            .iter()
            .filter(|i| {
                let dx = i.world_position[0] - (-105_183.0);
                let dy = i.world_position[1] - 225_079.0;
                dx * dx + dy * dy < 6_000.0 * 6_000.0
            })
            .count();
        assert!(near > 0, "expected clutter within 60 m of the spawn camera, got {near}");
        // No pebble spawned below the -15 cm shoreline band.
        assert!(
            batch
                .instances
                .iter()
                .filter(|i| i.clutter_kind == ClutterKind::BeachPebble)
                .all(|i| i.world_position[2] - water_level_z >= -15.1),
            "beach pebbles must not scatter below the -15 cm waterline band"
        );
    }

    /// Stage 3H.4 regression: UE5 `Data_*` procedural masks (`bNoWeightBlend`)
    /// flooded the semantic splat — `Data_Sandiness=1.0` painted the jungle
    /// hillside bare sand and `Data_Rockiness` added rock — even where the
    /// visual paint is grass. Data masks must not classify as DrySand/Rock
    /// nor contribute to `semantic_splat`, while staying readable in
    /// `splat0`/`splat1` (3H.2 `Data_Wetness` shoreline sampling).
    #[test]
    fn data_mask_layers_do_not_drown_visual_grass_in_semantic_splat() {
        // Classification: every Data_* layer is Other, never a visual kind.
        for name in ["Data_Sandiness", "Data_Rockiness", "Data_Fertility", "Data_Wetness"] {
            assert!(is_data_mask_layer_name(name), "{name} is a data mask");
            assert_eq!(
                LandscapeLayerKind::from_layer_name(name),
                LandscapeLayerKind::Other,
                "{name} must not classify as a visual layer"
            );
        }
        assert!(is_data_mask_layer_name("Mask_Slope"));
        assert!(is_data_mask_layer_name("PCG_Density"));
        assert!(!is_data_mask_layer_name("Grass_and_UW_Grass"));
        assert!(!is_data_mask_layer_name("Beach_Sands"));
        assert_eq!(
            LandscapeLayerKind::from_layer_name("Data_Sandiness"),
            LandscapeLayerKind::Other
        );
        assert_eq!(
            LandscapeLayerKind::from_layer_name("Grass_and_UW_Grass"),
            LandscapeLayerKind::Grass
        );

        // Exact 8 Island layers, hillside paint drowned by data masks.
        let layer_names = [
            "Cliff_Talus_Gravel",
            "Grass_and_UW_Grass",
            "Data_Rockiness",
            "Data_Fertility",
            "Data_Sandiness",
            "Jungle_and_Coral",
            "Riverbed",
            "Beach_Sands",
        ];
        let layers: Vec<WeightmapLayerInfo> = layer_names
            .iter()
            .enumerate()
            .map(|(i, name)| WeightmapLayerInfo {
                layer_name: (*name).to_string(),
                layer_kind: LandscapeLayerKind::from_layer_name(name),
                layer_info_ptr: 0,
                phys_material_ptr: 0,
                hardness: 0.5,
                blend_method: 0,
                texture_index: (i / 4) as u8,
                channel: (i % 4) as u8,
                source_readable: true,
            })
            .collect();
        // Grass_and_UW_Grass=0.35, Jungle_and_Coral=0.15 (both Grass),
        // Data_Sandiness=Data_Fertility=Data_Rockiness=1.0.
        let raw_w: [f32; MAX_WEIGHTMAP_LAYERS] = [0.0, 0.35, 1.0, 1.0, 1.0, 0.15, 0.0, 0.0];
        let sem_f = semantic_splat_f32(&raw_w, &layers);
        let sem_q8 = quantize_normalized_weights_u8(&sem_f, 4);
        assert_eq!(
            sem_q8[0..4],
            [0, 0, 255, 0],
            "hillside must be 100% Grass (B=255, R=0, A=0), got {:?}",
            &sem_q8[0..4]
        );

        // No visual weight at all: data layers still fold in (Other -> A)
        // instead of collapsing the texel to the quantizer's R=255 fallback.
        let data_only: [f32; MAX_WEIGHTMAP_LAYERS] = [0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0];
        let sem_q8 = quantize_normalized_weights_u8(&semantic_splat_f32(&data_only, &layers), 4);
        assert_eq!(sem_q8[0..4], [0, 0, 0, 255]);

        // 3H.2 preserved: `Data_Wetness` stays readable via splat0 for
        // WetSand shoreline sampling (kind Other + "wetness" name).
        let wet_layers: Vec<WeightmapLayerInfo> = [
            "Data_Wetness",
            "Beach_Sands",
            "Cliff_Talus_Gravel",
            "Riverbed",
            "Grass_and_UW_Grass",
            "Jungle_and_Coral",
            "Data_Rockiness",
            "Data_Fertility",
        ]
        .iter()
        .enumerate()
        .map(|(i, name)| WeightmapLayerInfo {
            layer_name: (*name).to_string(),
            layer_kind: LandscapeLayerKind::from_layer_name(name),
            layer_info_ptr: 0,
            phys_material_ptr: 0,
            hardness: 0.5,
            blend_method: 0,
            texture_index: (i / 4) as u8,
            channel: (i % 4) as u8,
            source_readable: true,
        })
        .collect();
        let wm = LandscapeWeightmapTile {
            landscape_component_ptr: 0x6000,
            landscape_proxy_ptr: 0,
            section_base_x: 0,
            section_base_y: 0,
            component_size_quads: 0,
            subsection_size_quads: 0,
            num_subsections: 1,
            weightmap_scale_bias: [0.0; 4],
            weightmap_subsection_offset: 0.0,
            width: 1,
            height: 1,
            layers: wet_layers,
            splat0_rgba8: vec![60, 120, 45, 30],
            splat1_rgba8: vec![0, 0, 0, 0],
            semantic_splat_rgba8: vec![0, 0, 255, 0],
            referenced_texture_count: 2,
            readable_texture_count: 2,
            used_fallback_weights: false,
        };
        // WetSand family = Data_Wetness(60) + gravel(45) + riverbed(30).
        let wet_w = wm.sample_kind_weight(0.5, 0.5, LandscapeLayerKind::WetSand);
        assert!(wet_w > 0.5, "Data_Wetness shoreline weight must survive: {wet_w}");
    }

    #[test]
    fn ism_clutter_diagnostic_flags_gpu_only_hism_and_projected_radius_drop() {
        const BASE: u64 = 0x01_0000_0000;
        let exe_base = (BASE + 0x100) - u64::from(globals::GNAME_POOL_RVA) - 0x10;
        const FNAME_BLOCK: u64 = BASE + 0x200;
        const COMP: u64 = BASE + 0x1000;
        const MESH: u64 = BASE + 0x2000;
        let mut mem = vec![0u8; 0x3000];
        let l = CLIENT_98_15_LAYOUT;

        let mesh_ci = write_fname_pool_entry(&mut mem, BASE, exe_base, FNAME_BLOCK, 2, "SM_BeachTwig_02");
        write_bytes(&mut mem, BASE, MESH + 0x18, &mesh_ci.to_le_bytes());
        write_bytes(&mut mem, BASE, COMP + l.static_mesh_asset as u64, &MESH.to_le_bytes());
        // Empty CPU PerInstanceSMData (0 instances) while HISM has 480 GPU instances to render!
        write_tarray(&mut mem, BASE, COMP + l.ism_per_instance_data as u64, 0, 0);
        write_bytes(
            &mut mem,
            BASE,
            COMP + offsets::HISM_INSTANCE_COUNT_TO_RENDER,
            &480i32.to_le_bytes(),
        );
        write_bytes(
            &mut mem,
            BASE,
            COMP + l.ism_instance_end_cull_distance as u64,
            &4500i32.to_le_bytes(),
        );
        write_bytes(
            &mut mem,
            BASE,
            COMP + offsets::HISM_TRANSLATED_INSTANCE_SPACE_ORIGIN,
            &250.0f64.to_le_bytes(),
        );

        let diag = diagnose_ism_clutter_component(&SliceMemory::new(BASE, &mem), exe_base, COMP, 10.0)
            .expect("diagnose HISM clutter");
        assert_eq!(diag.clutter_kind, ClutterKind::Twig);
        assert_eq!(diag.cpu_instance_count, 0);
        assert_eq!(diag.hism_render_count, 480);
        assert!(diag
            .drop_reasons
            .contains(&ClutterDropReason::GpuOnlyEmptyCpuInstanceBuffer));
        assert!(diag
            .drop_reasons
            .contains(&ClutterDropReason::TranslatedInstanceSpaceOriginOffset));
        assert!(diag
            .drop_reasons
            .contains(&ClutterDropReason::AggressiveProjectedRadiusCull));
        assert!(recommended_clutter_proj_ratio_sq(10.0, 4500.0) < 0.0110 * 0.0110);
    }

    #[test]
    fn clutter_ratio_curve_covers_driftwood_sized_props_to_end_cull() {
        // Stage 3.1: 45..120 cm ground clutter (driftwood, tufts, shoreline rocks)
        // must use the calibrated radius/end curve so projected-size culling lands
        // at EndCullDistance (65 m), not at the coarse 0.011^2 foliage ratio (~55 m).
        let coarse = 0.0110 * 0.0110;
        let driftwood = recommended_clutter_proj_ratio_sq(60.0, 6_500.0);
        assert!(driftwood < coarse && driftwood > 0.0);
        // 60 cm prop at 55 m survives: rad^2 >= d^2 * ratio  (3600 >= 30.25e6 * ratio).
        assert!(60.0 * 60.0 >= 5_500.0 * 5_500.0 * driftwood);
        let tuft = recommended_clutter_proj_ratio_sq(45.0, 4_500.0);
        assert!(tuft < coarse && 45.0 * 45.0 >= 4_400.0 * 4_400.0 * tuft);
        // Large props (>= 120 cm) keep the coarse foliage ratio.
        assert_eq!(recommended_clutter_proj_ratio_sq(200.0, 6_500.0), coarse);
    }

    #[test]
    fn weightmap_decodes_bgra8_and_bc3_compressed_textures_with_exact_channel_swizzle() {
        const BASE: u64 = 0x40_0000;
        const COMP: u64 = BASE + 0x1000;
        const ALLOC_ARR: u64 = BASE + 0x2000;
        const TEX_ARR: u64 = BASE + 0x2200;
        const TEX_BGRA: u64 = BASE + 0x2400;
        const TEX_BC3: u64 = BASE + 0x2C00;
        let mut mem = vec![0u8; 0x4000];

        write_bytes(&mut mem, BASE, COMP + offsets::COMP_SIZE_QUADS, &3i32.to_le_bytes());
        write_bytes(
            &mut mem,
            BASE,
            COMP + offsets::COMP_SUBSECTION_SIZE_QUADS,
            &3i32.to_le_bytes(),
        );
        write_bytes(
            &mut mem,
            BASE,
            COMP + offsets::COMP_NUM_SUBSECTIONS,
            &1i32.to_le_bytes(),
        );
        for (k, v) in [0.25f64, 0.25, 0.125, 0.125].iter().enumerate() {
            write_bytes(
                &mut mem,
                BASE,
                COMP + offsets::COMP_WEIGHTMAP_SCALE_BIAS + (k * 8) as u64,
                &v.to_le_bytes(),
            );
        }
        write_bytes(
            &mut mem,
            BASE,
            COMP + offsets::COMP_WEIGHTMAP_SUBSECTION_OFFSET,
            &1.0f32.to_le_bytes(),
        );

        // TEX0 = 4x4 PF_B8G8R8A8 (ID 2): B=0, G=51, R=204, A=0 -> decoded RGBA = [204, 51, 0, 0] (80% R, 20% G).
        let mut bgra = vec![0u8; 4 * 4 * 4];
        for px in bgra.chunks_exact_mut(4) {
            px.copy_from_slice(&[0u8, 51, 204, 0]);
        }
        write_bytes(
            &mut mem,
            BASE,
            TEX_BGRA + TEX2D_PLATFORM_DATA,
            &(TEX_BGRA + 0x200).to_le_bytes(),
        );
        write_bytes(
            &mut mem,
            BASE,
            TEX_BGRA + 0x200 + PLATFORM_DATA_PIXEL_FORMAT,
            &[2u8, 0, 0, 0],
        );
        write_tarray(
            &mut mem,
            BASE,
            TEX_BGRA + 0x200 + PLATFORM_DATA_MIPS,
            TEX_BGRA + 0x260,
            1,
        );
        write_bytes(&mut mem, BASE, TEX_BGRA + 0x260, &(TEX_BGRA + 0x280).to_le_bytes());
        write_bytes(
            &mut mem,
            BASE,
            TEX_BGRA + 0x280 + MIP_BULK_DATA,
            &(TEX_BGRA + 0x300).to_le_bytes(),
        );
        write_bytes(&mut mem, BASE, TEX_BGRA + 0x280 + MIP_BULK_SIZE_5B, &[64, 0, 0, 0, 0]);
        write_bytes(&mut mem, BASE, TEX_BGRA + 0x280 + MIP_SIZE_X, &4u16.to_le_bytes());
        write_bytes(&mut mem, BASE, TEX_BGRA + 0x280 + MIP_SIZE_Y, &4u16.to_le_bytes());
        write_bytes(&mut mem, BASE, TEX_BGRA + 0x300, &bgra);

        // TEX1 = 4x4 PF_DXT5 / BC3 (ID 7): 1 block (16 bytes) encoding solid Alpha = 255, RGB = (0, 0, 0).
        // BC3 alpha block: a0=255, a1=255, indices=0 -> alpha=255 everywhere. Color block: c0=0, c1=0, indices=0 -> RGB=0.
        let bc3_block: [u8; 16] = [255, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        write_bytes(
            &mut mem,
            BASE,
            TEX_BC3 + TEX2D_PLATFORM_DATA,
            &(TEX_BC3 + 0x200).to_le_bytes(),
        );
        write_bytes(
            &mut mem,
            BASE,
            TEX_BC3 + 0x200 + PLATFORM_DATA_PIXEL_FORMAT,
            &[7u8, 0, 0, 0],
        );
        write_tarray(&mut mem, BASE, TEX_BC3 + 0x200 + PLATFORM_DATA_MIPS, TEX_BC3 + 0x260, 1);
        write_bytes(&mut mem, BASE, TEX_BC3 + 0x260, &(TEX_BC3 + 0x280).to_le_bytes());
        write_bytes(
            &mut mem,
            BASE,
            TEX_BC3 + 0x280 + MIP_BULK_DATA,
            &(TEX_BC3 + 0x300).to_le_bytes(),
        );
        write_bytes(&mut mem, BASE, TEX_BC3 + 0x280 + MIP_BULK_SIZE_5B, &[16, 0, 0, 0, 0]);
        write_bytes(&mut mem, BASE, TEX_BC3 + 0x280 + MIP_SIZE_X, &4u16.to_le_bytes());
        write_bytes(&mut mem, BASE, TEX_BC3 + 0x280 + MIP_SIZE_Y, &4u16.to_le_bytes());
        write_bytes(&mut mem, BASE, TEX_BC3 + 0x300, &bc3_block);

        // Allocations: Layer 0 = TEX0.R (204), Layer 1 = TEX0.G (51), Layer 2 = TEX1.A (255).
        // Normalized weights: 204/510 = 0.40, 51/510 = 0.10, 255/510 = 0.50!
        for (i, (ti, ch)) in [(0u8, 0u8), (0, 1), (1, 3)].iter().enumerate() {
            let a = ALLOC_ARR + (i as u64) * offsets::WLA_STRIDE;
            write_bytes(&mut mem, BASE, a + offsets::WLA_TEXTURE_INDEX, &[*ti]);
            write_bytes(&mut mem, BASE, a + offsets::WLA_TEXTURE_CHANNEL, &[*ch]);
        }
        write_bytes(&mut mem, BASE, TEX_ARR, &TEX_BGRA.to_le_bytes());
        write_bytes(&mut mem, BASE, TEX_ARR + 8, &TEX_BC3.to_le_bytes());
        // Place in MobileWeightmap* arrays to also prove automatic Mobile fallback when desktop arrays are empty!
        write_tarray(
            &mut mem,
            BASE,
            COMP + offsets::COMP_MOBILE_WEIGHTMAP_TEXTURES,
            TEX_ARR,
            2,
        );
        write_tarray(
            &mut mem,
            BASE,
            COMP + offsets::COMP_MOBILE_WEIGHTMAP_LAYER_ALLOCATIONS,
            ALLOC_ARR,
            3,
        );

        let wm = read_landscape_weightmap_component(&SliceMemory::new(BASE, &mem), 0, COMP)
            .expect("mobile BGRA8+BC3 weightmap");
        assert_eq!(wm.layers.len(), 3);
        assert_eq!(wm.readable_texture_count, 2);
        let w = wm.weights_at_texel(2, 2);
        assert!((w[0] - 0.40).abs() < 0.01, "expected 0.40 got {}", w[0]);
        assert!((w[1] - 0.10).abs() < 0.01, "expected 0.10 got {}", w[1]);
        assert!((w[2] - 0.50).abs() < 0.01, "expected 0.50 got {}", w[2]);
    }

    #[test]
    fn proxy_helpers_grass_slice_count_and_elevation_slope_fallback_work() {
        const BASE: u64 = 0x50_0000;
        const PROXY: u64 = BASE + 0x1000;
        const COMP: u64 = BASE + 0x2000;
        const FOLIAGE: u64 = BASE + 0x3000;
        const MAT: u64 = BASE + 0x3400;
        const GRASS_DATA: u64 = BASE + 0x3800;
        const PTR_LIST_COMP: u64 = BASE + 0x3A00;
        const PTR_LIST_FOL: u64 = BASE + 0x3B00;
        let mut mem = vec![0u8; 0x4000];

        write_bytes(
            &mut mem,
            BASE,
            PROXY + offsets::PROXY_LANDSCAPE_MATERIAL,
            &MAT.to_le_bytes(),
        );
        write_bytes(&mut mem, BASE, PTR_LIST_COMP, &COMP.to_le_bytes());
        write_bytes(&mut mem, BASE, PTR_LIST_FOL, &FOLIAGE.to_le_bytes());
        write_tarray(
            &mut mem,
            BASE,
            PROXY + offsets::PROXY_LANDSCAPE_COMPONENTS,
            PTR_LIST_COMP,
            1,
        );
        write_tarray(
            &mut mem,
            BASE,
            PROXY + offsets::PROXY_FOLIAGE_COMPONENTS,
            PTR_LIST_FOL,
            1,
        );
        write_bytes(
            &mut mem,
            BASE,
            COMP + offsets::COMP_GRASS_DATA_PTR,
            &GRASS_DATA.to_le_bytes(),
        );
        write_bytes(
            &mut mem,
            BASE,
            GRASS_DATA + offsets::GRASS_DATA_SLICE_COUNT,
            &7i32.to_le_bytes(),
        );

        let reader = SliceMemory::new(BASE, &mem);
        assert_eq!(read_landscape_proxy_material(&reader, PROXY), Some(MAT));
        assert_eq!(read_landscape_proxy_components(&reader, PROXY), vec![COMP]);
        assert_eq!(read_landscape_proxy_foliage_components(&reader, PROXY), vec![FOLIAGE]);
        let tile = LandscapeTilePod {
            component_ptr: COMP,
            _pad0: 0,
            ..Default::default()
        };
        assert_eq!(read_landscape_grass_slice_count(&reader, &tile), Some(7));

        // Verify elevation/slope fallback produces wet sand near water, dry sand mid-beach, grass inland, rock on cliffs.
        let mesh = LandscapeMeshData {
            positions: vec![
                [0.0, 0.0, 10.0],      // shoreline -> WetSand
                [100.0, 0.0, 300.0],   // beach -> DrySand
                [0.0, 100.0, 1500.0],  // upland flat -> Grass
                [100.0, 100.0, 800.0], // cliff -> Rock
            ],
            normals: vec![
                [0.0, 0.0, 1.0],
                [0.0, 0.0, 1.0],
                [0.0, 0.0, 1.0],
                [0.85, 0.0, 0.52], // steep ~59 deg slope
            ],
            uvs: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]],
            indices: Vec::new(),
            min_local: [0.0, 0.0, 10.0],
            max_local: [100.0, 100.0, 1500.0],
        };
        let chaos_tile = LandscapeTilePod {
            component_ptr: COMP,
            transform: TransformPod {
                rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
                translation_xyz: [0.0, 0.0, 0.0],
                scale_xyz: [1.0, 1.0, 1.0],
            },
            _pad0: 1,
            ..Default::default()
        };
        let fb = synthesize_elevation_slope_weightmap(&chaos_tile, &mesh, 0.0).expect("fallback wm");
        assert!(fb.used_fallback_weights);
        assert!(fb.weights_at_texel(0, 0)[1] > 0.7, "shoreline should be WetSand");
        assert!(fb.weights_at_texel(1, 0)[0] > 0.7, "mid-beach should be DrySand");
        assert!(fb.weights_at_texel(0, 1)[2] > 0.7, "upland flat should be Grass");
        assert!(fb.weights_at_texel(1, 1)[3] > 0.5, "steep cliff should be Rock");
    }
}
