//! UMaterialInterface / UMaterialInstance chain resolution, EPixelFormat lookup,
//! UTexture2D mip extraction, and FVirtualTextureBuiltData tile decoding.

pub mod bc_decode;
pub mod material;
pub mod mip;
pub mod scoring;
pub mod vt;

pub use bc_decode::*;
pub use material::*;
pub use mip::*;
pub use vt::*;

use super::{PixelFormatKind, ResolvedMaterial};

// FVirtualTextureBuiltData (sizeof = 0x128) & FVirtualTextureDataChunk (stride = 0x90),
// verified against ArkAscended.exe 98.15 (0x036C5DE0, 0x036C7950, 0x03762180, 0x03763720).
pub const PLATFORM_DATA_VT_DATA: u64 = 0x28;
pub const VT_NUM_LAYERS: u64 = 0x00;
pub const VT_NUM_MIPS: u64 = 0x04;
pub const VT_WIDTH: u64 = 0x08;
pub const VT_HEIGHT: u64 = 0x0C;
pub const VT_WIDTH_IN_BLOCKS: u64 = 0x10;
pub const VT_HEIGHT_IN_BLOCKS: u64 = 0x14;
pub const VT_TILE_SIZE: u64 = 0x18;
pub const VT_TILE_BORDER_SIZE: u64 = 0x1C;
pub const VT_LAYER_TYPES: u64 = 0x20;
pub const VT_LAYER_FALLBACK_COLORS: u64 = 0x28;
pub const VT_CHUNKS: u64 = 0xA8;
pub const VT_TILE_DATA_OFFSET_PER_LAYER: u64 = 0xB8;
pub const VT_CHUNK_INDEX_PER_MIP: u64 = 0xC8;
pub const VT_BASE_OFFSET_PER_MIP: u64 = 0xD8;
pub const VT_TILE_OFFSET_DATA: u64 = 0xE8;
pub const VT_TILE_OFFSET_DATA_STRIDE: u64 = 0x30;
pub const VT_TILE_OFFSET_ADDRESSES: u64 = 0x10;
pub const VT_TILE_OFFSET_OFFSETS: u64 = 0x20;
pub const VT_TILE_INDEX_PER_CHUNK: u64 = 0xF8;
pub const VT_TILE_INDEX_PER_MIP: u64 = 0x108;
pub const VT_TILE_OFFSET_IN_CHUNK: u64 = 0x118;
pub const VT_CHUNK_STRIDE: u64 = 0x90;
pub const VT_CHUNK_SIZE_IN_BYTES: u64 = 0x5C;
pub const VT_CHUNK_CODEC_TYPE: u64 = 0x84;

/// Verified `FBulkDataBase::GetCopy` RVA in `ArkAscended.exe` (98.15, TS=0x8B49AECB).
/// Prologue: `48 89 5C 24 18 55 56 57` (`mov [rsp+18h],rbx; push rbp; push rsi; push rdi`).
#[cfg(windows)]
pub(super) const BULK_DATA_GET_COPY_RVA: u64 = 0x017E_C050;
#[cfg(windows)]
pub(super) const BULK_DATA_GET_COPY_PROLOGUE: [u8; 8] = [0x48, 0x89, 0x5C, 0x24, 0x18, 0x55, 0x56, 0x57];

// UObject / UMaterial / UMaterialInstance / UTexture2D offsets (verified against ArkAscended.exe).
pub(super) const UOBJECT_CLASS_PRIVATE: u64 = 0x10;
pub(super) const USTRUCT_SUPER_STRUCT: u64 = 0x40;

pub const MAT_INTERFACE_REFERENCED_DEFAULT_TEXTURES: u64 = 0xB8;
pub const MAT_INSTANCE_PARENT: u64 = 0x170;
pub const MAT_INSTANCE_NANITE_OVERRIDE: u64 = 0x178; // +0x00 bEnableOverride, +0x08 OverrideMaterial
pub const MAT_INSTANCE_SCALAR_PARAMS: u64 = 0x1F0;
pub const MAT_INSTANCE_VECTOR_PARAMS: u64 = 0x200;
pub const MAT_INSTANCE_DOUBLE_VECTOR_PARAMS: u64 = 0x210;
pub const MAT_INSTANCE_TEXTURE_PARAMS: u64 = 0x220;
pub const MAT_INSTANCE_BASE_OVERRIDES: u64 = 0x290;
pub const MAT_INSTANCE_STATIC_SWITCH_PARAMS: u64 = 0x2C8; // StaticParametersRuntime.StaticSwitchParameters
pub const MAT_BLEND_MODE: u64 = 0x189;
pub const MAT_NANITE_OVERRIDE: u64 = 0x190;
pub const MAT_SHADING_MODEL: u64 = 0x1D8;
pub const MAT_OPACITY_MASK_CLIP: u64 = 0x1DC;
pub const MAT_TWO_SIDED: u64 = 0x1E0;
pub const MAT_TWO_SIDED_MASK: u8 = 0x10;

pub(super) const TEX_COMPRESSION_SETTINGS: u64 = 0x100; // UTexture::CompressionSettings (u8, SDK +0x100)
pub(super) const TEX_SRGB: u64 = 0x10E; // UTexture::SRGB (bit 0x01, right after Availability at +0x10D verified at 0x036BCF0A)
pub(super) const TEX2D_PLATFORM_DATA: u64 = 0x160; // execBlueprint_GetCPUCopy 0x036BCF13
pub(super) const PLATFORM_DATA_PIXEL_FORMAT: u64 = 0x0C;
pub(super) const PLATFORM_DATA_MIPS: u64 = 0x18; // FinalizeMips 0x03698FFC / 0x049F1F53
pub(super) const MIP_BULK_DATA: u64 = 0x20; // 0x049F1F43
pub(super) const MIP_BULK_SIZE_5B: u64 = 0x28; // 40-bit LE byte count at +0x28..0x2C
pub(super) const MIP_BULK_FLAGS: u64 = 0x34; // 0x036C5B91 (0x40000000 = MemoryMapped / FOwnedBulkDataPtr)
pub(super) const MIP_SIZE_X: u64 = 0x48; // 0x03699012 (u16)
pub(super) const MIP_SIZE_Y: u64 = 0x4A; // 0x0369900D (u16)

pub const SCALAR_PARAM_STRIDE: u64 = 0x24;
pub(super) const TEXTURE_PARAM_STRIDE: u64 = 0x28;
pub(super) const VECTOR_PARAM_STRIDE: u64 = 0x30;
pub const DOUBLE_VECTOR_PARAM_STRIDE: u64 = 0x40;
pub const STATIC_SWITCH_PARAM_STRIDE: u64 = 0x28;
pub const STATIC_SWITCH_OVERRIDE_OFF: u64 = 0x10;
pub const STATIC_SWITCH_VALUE_OFF: u64 = 0x24;

/// UE5 `EMaterialShadingModel` subset relevant to PBR & tropical foliage transmission.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ShadingModelKind {
    Unlit,
    #[default]
    DefaultLit,
    Subsurface,
    TwoSidedFoliage,
    ClearCoat,
    Other(u8),
}

/// Packed linear channel layout for UE5 Roughness / Metallic / AO masks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum OrmChannelLayout {
    /// R=AO, G=Roughness, B=Metallic (standard UE5 / ARK ORM / ARM).
    #[default]
    Orm,
    /// R=AO, G=Roughness, B=Displacement (Megascans ORD; metallic = 0).
    Ord,
    /// R=Metallic, G=Roughness, B=AO (MRA / MRAO).
    Mra,
    /// R=Roughness, G=Metallic, B=AO (RMA / RMO).
    Rma,
    /// R=Specular, G=Roughness, B=Metallic (SRM).
    Srm,
}

/// Complete multi-channel PBR material resolution extracted from a `UMaterialInstance` ->
/// base `UMaterial` parent chain, including Normal, ORM, Emissive, Subsurface textures,
/// `FLinearColor` foliage/albedo/SSS/emissive tints, scalar overrides, and `StaticSwitchParameter` gates.
#[derive(Clone, Debug, Default)]
pub struct ResolvedMaterialPbr {
    pub base: ResolvedMaterial,
    pub shading_model: ShadingModelKind,
    pub normal_texture_ptr: u64,
    pub normal_texture_name: String,
    pub orm_texture_ptr: u64,
    pub orm_texture_name: String,
    pub orm_layout: OrmChannelLayout,
    pub emissive_texture_ptr: u64,
    pub emissive_texture_name: String,
    pub subsurface_texture_ptr: u64,
    pub subsurface_texture_name: String,
    pub color_tint: Option<[f32; 4]>,
    pub foliage_tint: Option<[f32; 4]>,
    pub subsurface_color: Option<[f32; 4]>,
    pub emissive_color: Option<[f32; 4]>,
    pub roughness_scalar: Option<f32>,
    pub metallic_scalar: Option<f32>,
    pub emissive_intensity: Option<f32>,
    pub subsurface_intensity: Option<f32>,
    pub normal_strength: Option<f32>,
    pub switch_use_color_tint: Option<bool>,
    pub switch_use_normal: Option<bool>,
    pub switch_use_orm: Option<bool>,
    pub switch_use_emissive: Option<bool>,
    pub switch_use_subsurface: Option<bool>,
}

/// Header summary of a UE5 `FVirtualTextureBuiltData` struct (multi-layer VT inspection).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VirtualTextureInfo {
    pub num_layers: u32,
    pub num_mips: u32,
    pub width: u32,
    pub height: u32,
    pub block_width: u32,
    pub block_height: u32,
    pub tile_size: u32,
    pub tile_border: u32,
    pub layer_formats: [Option<PixelFormatKind>; 8],
}

/// Mean linear PBR channel values extracted from a decoded ORM/ORD/MRA/RMA/SRM mip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OrmChannelSummary {
    pub mean_ao: f32,
    pub mean_roughness: f32,
    pub mean_metallic: f32,
}

/// Summary statistics of a decoded albedo mip (mean RGB, saturation, alpha coverage).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AlbedoMipSummary {
    pub mean_rgb: [f32; 3],
    pub mean_alpha: f32,
    pub saturation: f32,
    pub luma_stddev: f32,
}
