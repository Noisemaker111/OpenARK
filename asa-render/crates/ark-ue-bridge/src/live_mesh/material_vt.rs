//! UMaterialInterface / UMaterialInstance chain resolution, EPixelFormat lookup,
//! UTexture2D mip extraction, and FVirtualTextureBuiltData tile decoding.

use std::collections::HashSet;

use crate::extract::{is_valid_user_range, TArrayHeader};
use crate::{globals, MemoryReader};

use super::ism::{read_fname, read_object_name};
use super::{BlendModeKind, PixelFormatKind, ReaderExt, ResolvedMaterial, TextureMipData};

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

fn is_subclass_of(reader: &impl MemoryReader, obj_ptr: u64, target_class: u64) -> bool {
    if target_class == 0 || !is_valid_user_range(obj_ptr, 0x18) {
        return false;
    }
    let Some(mut cls) = reader.read_u64(obj_ptr + UOBJECT_CLASS_PRIVATE) else {
        return false;
    };
    for _ in 0..32 {
        if cls == 0 {
            return false;
        }
        if cls == target_class {
            return true;
        }
        cls = match reader.read_u64(cls + USTRUCT_SUPER_STRUCT) {
            Some(next) => next,
            None => return false,
        };
    }
    false
}

fn score_albedo_candidate(param_name: &str, tex_name: &str) -> i32 {
    let p = param_name.to_ascii_lowercase();
    let t = tex_name.to_ascii_lowercase();
    // Strongly reject normal/roughness/ORM/mask/noise/LUT/height/flow/spline maps and default placeholders.
    // Use underscore-delimited tokens for short abbreviations (`_arm`, `_ord`, `_ao`) so words like
    // `Warm`, `Border`, `RiverRock`, or `Rock_Detail_BC` are NEVER falsely rejected!
    for bad in [
        "normal",
        "_nrm",
        "_nor",
        "_nm",
        "bump",
        "rough",
        "metal",
        "spec",
        "_orm",
        "orm_",
        "_arm",
        "arm_",
        "_rma",
        "rma_",
        "_mra",
        "mra_",
        "mrao",
        "_srm",
        "_ao",
        "ao_",
        "ambient",
        "occlusion",
        "mask",
        "_msk",
        "noise",
        "lut",
        "flow",
        "height",
        "disp",
        "emissive",
        "opacity",
        "subsurface",
        "sss",
        "fuzz",
        "aniso",
        "cavity",
        "curv",
        "wind",
        "sdf",
        "cloud",
        "caustic",
        "shadow",
        "lightmap",
        "splat",
        "weight",
        "packed",
        "_comp",
        "composite",
        "_ord",
        "ord_",
        "foam",
        "ripple",
        "wave",
        "wetness",
        "puddle",
        "rainbow",
        "debug",
        "_uv",
        "grid",
        "checker",
        "spline",
        "river_water",
        "riverspline",
        "water_river",
        "ta_default",
        "t_default",
        "default_bc",
        "defaulttexture",
        "defaultdiffuse",
        "white_d",
        "black_d",
        "grayscale",
    ] {
        if p.contains(bad) || t.contains(bad) {
            return -100;
        }
    }
    let param_is_explicit_albedo = p.contains("basecolor")
        || p.contains("base_color")
        || p.contains("albedo")
        || p.contains("diffuse")
        || p == "d"
        || p == "bc"
        || p == "c";
    if t.ends_with("_n")
        || t.ends_with("_r")
        || t.ends_with("_m")
        || t.ends_with("_s")
        || t.ends_with("_e")
        || t.ends_with("_h")
        || t.ends_with("_vt_n")
        || t.ends_with("_ord")
        || t.ends_with("_orm")
        || t.ends_with("_arm")
        || t.ends_with("_ao")
        || t.contains("_n_")
        || t.contains("_orm_")
        || t.contains("_mra_")
        || (t.ends_with("_a") && !param_is_explicit_albedo)
    {
        return -80;
    }
    let mut score = 10;
    for good in [
        "basecolor",
        "base_color",
        "albedo",
        "diffuse",
        "color",
        "colortexture",
        "maintex",
        "foliage",
        "leaf",
        "frond",
        "bark",
        "rock",
        "cliff",
        "stone",
        "sand",
        "boulder",
        "pebble",
        "beach",
        "terrain",
        "palm",
        "atlas",
        "skin",
    ] {
        if p.contains(good) {
            score += 60;
        }
        if t.contains(good) {
            score += 30;
        }
    }
    if t.ends_with("_d")
        || t.ends_with("_bc")
        || t.ends_with("_c")
        || t.ends_with("_vt_d")
        || t.ends_with("_vt_bc")
        || t.ends_with("_vt_c")
        || t.ends_with("_col")
        || t.ends_with("_diff")
        || t.ends_with("_albedo")
        || t.ends_with("_basecolor")
        || t.contains("_d_")
        || t.contains("_bc_")
        || t.contains("_color")
        || (t.ends_with("_a") && param_is_explicit_albedo)
    {
        score += 45;
    }
    if p == "d"
        || p == "bc"
        || p == "c"
        || p == "diffuse"
        || p == "albedo"
        || p == "basecolor"
        || p == "base_color"
        || p == "albedomap"
        || p == "basecolormap"
        || p == "diffusemap"
        || p == "color"
    {
        score += 80;
    }
    // Prefer primary base layer over detail/overlay/secondary blend layers.
    for secondary in [
        "detail", "macro", "micro", "layer2", "layer3", "layer_2", "layer_3", "snow", "moss", "overlay", "blend",
    ] {
        if p.contains(secondary) {
            score -= 25;
        }
    }
    score
}

fn score_normal_candidate(param_name: &str, tex_name: &str, comp: u8, is_srgb: Option<bool>) -> i32 {
    let p = param_name.to_ascii_lowercase();
    let t = tex_name.to_ascii_lowercase();
    if is_srgb == Some(true) && comp != 1 {
        return -150;
    }
    for bad in [
        "basecolor",
        "base_color",
        "albedo",
        "diffuse",
        "_orm",
        "orm_",
        "_ord",
        "ord_",
        "_arm",
        "arm_",
        "_mra",
        "mra_",
        "_rma",
        "rma_",
        "rough",
        "metal",
        "emissive",
        "opacity",
        "subsurface",
        "sss",
        "splat",
        "weight",
        "lut",
        "default_n",
        "flatnormal",
        "defaultnormal",
    ] {
        if p.contains(bad) || t.contains(bad) {
            return -120;
        }
    }
    let mut score = if comp == 1 { 90 } else { 0 };
    if is_srgb == Some(false) {
        score += 15;
    }
    for good in ["normal", "_nrm", "_nor", "_nm", "bump"] {
        if p.contains(good) {
            score += 80;
        }
        if t.contains(good) {
            score += 50;
        }
    }
    if t.ends_with("_n") || t.ends_with("_vt_n") || t.contains("_n_") || p == "n" || p == "normalmap" {
        score += 65;
    }
    for secondary in [
        "detail", "micro", "macro", "layer2", "layer3", "layer_2", "layer_3", "snow", "moss",
    ] {
        if p.contains(secondary) {
            score -= 30;
        }
    }
    score
}

fn detect_orm_layout(p: &str, t: &str) -> OrmChannelLayout {
    if p.contains("_ord") || p.contains("ord_") || t.ends_with("_ord") || t.contains("_ord_") || t.ends_with("_vt_ord")
    {
        OrmChannelLayout::Ord
    } else if p.contains("_mra") || p.contains("mra_") || p.contains("mrao") || t.contains("_mra") || t.contains("mrao")
    {
        OrmChannelLayout::Mra
    } else if p.contains("_rma") || p.contains("rma_") || p.contains("_rmo") || t.contains("_rma") || t.contains("_rmo")
    {
        OrmChannelLayout::Rma
    } else if p.contains("_srm") || p.contains("srm_") || t.contains("_srm") {
        OrmChannelLayout::Srm
    } else {
        OrmChannelLayout::Orm
    }
}

fn score_orm_candidate(param_name: &str, tex_name: &str, comp: u8, is_srgb: Option<bool>) -> (i32, OrmChannelLayout) {
    let p = param_name.to_ascii_lowercase();
    let t = tex_name.to_ascii_lowercase();
    let layout = detect_orm_layout(&p, &t);
    if comp == 1 || is_srgb == Some(true) {
        return (-150, layout);
    }
    for bad in [
        "normal",
        "_nrm",
        "_nor",
        "_nm",
        "basecolor",
        "base_color",
        "albedo",
        "diffuse",
        "emissive",
        "subsurface",
        "sss",
        "splat",
        "weight",
        "lut",
        "default_orm",
        "defaultmask",
    ] {
        if p.contains(bad) || t.contains(bad) {
            return (-120, layout);
        }
    }
    let mut score = if comp == 2 { 70 } else { 0 }; // TC_Masks
    if is_srgb == Some(false) {
        score += 15;
    }
    for good in [
        "_orm",
        "orm_",
        "_ord",
        "ord_",
        "_arm",
        "arm_",
        "_mra",
        "mra_",
        "mrao",
        "_rma",
        "rma_",
        "_rmo",
        "_srm",
        "roughness",
        "rough",
        "metallic",
        "occlusion",
        "packed",
    ] {
        if p.contains(good) {
            score += 75;
        }
        if t.contains(good) {
            score += 55;
        }
    }
    if t.ends_with("_orm")
        || t.ends_with("_ord")
        || t.ends_with("_arm")
        || t.ends_with("_mra")
        || t.ends_with("_rma")
        || t.ends_with("_r")
        || t.ends_with("_vt_orm")
        || t.ends_with("_vt_ord")
        || t.ends_with("_vt_r")
        || p == "orm"
        || p == "ord"
        || p == "arm"
        || p == "mra"
        || p == "roughness"
        || p == "roughnessmap"
    {
        score += 60;
    }
    for secondary in ["detail", "micro", "layer2", "layer3", "layer_2", "layer_3", "snow"] {
        if p.contains(secondary) {
            score -= 25;
        }
    }
    (score, layout)
}

fn score_emissive_candidate(param_name: &str, tex_name: &str, comp: u8) -> i32 {
    if comp == 1 {
        return -150;
    }
    let p = param_name.to_ascii_lowercase();
    let t = tex_name.to_ascii_lowercase();
    for bad in [
        "normal",
        "_nrm",
        "basecolor",
        "albedo",
        "diffuse",
        "_orm",
        "_ord",
        "rough",
        "metal",
    ] {
        if p.contains(bad) || t.contains(bad) {
            return -100;
        }
    }
    let mut score = 0;
    for good in ["emissive", "emission", "glow", "selfillum", "_emi", "_em"] {
        if p.contains(good) {
            score += 90;
        }
        if t.contains(good) {
            score += 65;
        }
    }
    if t.ends_with("_e") || t.ends_with("_vt_e") || t.contains("_e_") || p == "e" {
        score += 55;
    }
    score
}

fn score_subsurface_candidate(param_name: &str, tex_name: &str, comp: u8) -> i32 {
    if comp == 1 {
        return -150;
    }
    let p = param_name.to_ascii_lowercase();
    let t = tex_name.to_ascii_lowercase();
    for bad in ["normal", "_nrm", "_orm", "_ord", "rough", "metal", "emissive"] {
        if p.contains(bad) || t.contains(bad) {
            return -100;
        }
    }
    let mut score = 0;
    for good in ["subsurface", "sss", "translucency", "transmission", "fuzz"] {
        if p.contains(good) {
            score += 90;
        }
        if t.contains(good) {
            score += 65;
        }
    }
    if t.ends_with("_sss") || t.ends_with("_ss") || p == "sss" {
        score += 55;
    }
    score
}

/// Reads `(is_srgb, compression_settings)` from a `UTexture` header.
/// Returns `(None, 0)` when `exe_base == 0` unless non-zero header bytes were explicitly populated in a test.
fn read_texture_flags(reader: &impl MemoryReader, exe_base: u64, tex_ptr: u64) -> (Option<bool>, u8) {
    let comp = reader.read_u8(tex_ptr + TEX_COMPRESSION_SETTINGS).unwrap_or(0);
    let srgb_raw = reader.read_u8(tex_ptr + TEX_SRGB);
    if exe_base == 0 {
        // In offline unit tests without full UTexture headers, zeroed bytes mean "unspecified";
        // if a test explicitly sets SRGB bit or CompressionSettings != 0, honor it!
        match (srgb_raw, comp) {
            (Some(b), _) if (b & 0x01) != 0 => (Some(true), comp),
            (_, c) if c == 1 || c == 2 || c == 3 || c == 8 => (Some(false), c),
            _ => (None, comp),
        }
    } else {
        (srgb_raw.map(|b| (b & 0x01) != 0), comp)
    }
}

/// Verifies UE5 `UTexture::SRGB` (`+0x10E`, bit 0) and `UTexture::CompressionSettings` (`+0x100`)
/// so linear normal maps (`TC_Normalmap=1`), ORM/mask maps (`TC_Masks=2`), grayscale (`TC_Grayscale=3`),
/// and displacement/alpha maps are never mistaken for sRGB base-color albedo textures!
fn texture_is_srgb_albedo(reader: &impl MemoryReader, exe_base: u64, tex_ptr: u64) -> bool {
    let (is_srgb, comp) = read_texture_flags(reader, exe_base, tex_ptr);
    if is_srgb == Some(false) {
        return false;
    }
    if exe_base != 0 && is_srgb.is_none() {
        return false;
    }
    // Accept TC_Default (0), TC_EditorIcon (7), TC_BC7 (11), TC_LQ (13); reject Normalmap (1), Masks (2),
    // Grayscale (3), Displacement (4), VectorDisplacement (5), HDR (6), Alpha (8).
    matches!(comp, 0 | 7 | 11 | 13)
}

fn texture_is_albedo_comp_compatible(comp: u8) -> bool {
    matches!(comp, 0 | 7 | 11 | 13)
}

fn decode_blend_mode(raw: u8) -> BlendModeKind {
    match raw {
        0 => BlendModeKind::Opaque,
        1 => BlendModeKind::Masked,
        _ => BlendModeKind::Translucent,
    }
}

fn decode_shading_model(raw: u8) -> ShadingModelKind {
    match raw {
        0 => ShadingModelKind::Unlit,
        1 => ShadingModelKind::DefaultLit,
        2 | 3 | 5 => ShadingModelKind::Subsurface,
        4 => ShadingModelKind::ClearCoat,
        6 => ShadingModelKind::TwoSidedFoliage,
        other => ShadingModelKind::Other(other),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VectorTintKind {
    FoliageTint,
    BaseColorTint,
    SubsurfaceColor,
    EmissiveColor,
}

fn classify_vector_param(pname: &str) -> Option<(VectorTintKind, i32)> {
    let p = pname.to_ascii_lowercase();
    // Subsurface color
    if p.contains("subsurface") || p.contains("sss") || p.contains("translucency") || p.contains("transmission") {
        let mut s = 90;
        if p.contains("color") || p.contains("tint") {
            s += 40;
        }
        if p.contains("foliage") || p.contains("leaf") {
            s += 25;
        }
        return Some((VectorTintKind::SubsurfaceColor, s));
    }
    // Emissive color
    if p.contains("emissive")
        || p.contains("emission")
        || p.contains("glow")
        || p.contains("beamcolor")
        || p.contains("corecolor")
    {
        let mut s = 90;
        if p.contains("color") || p.contains("tint") {
            s += 40;
        }
        return Some((VectorTintKind::EmissiveColor, s));
    }
    // Reject non-albedo auxiliary vector parameters that would otherwise falsely match "color"/"tint"!
    for bad in [
        "shadow",
        "fresnel",
        "specular",
        "fog",
        "snow",
        "wet",
        "puddle",
        "water",
        "foam",
        "outline",
        "rim",
        "wound",
        "blood",
        "burn",
        "debug",
        "highlight",
        "uv",
        "tiling",
        "scale",
        "offset",
        "wind",
        "mask",
        "channel",
        "noise",
        "dirt",
        "dust",
        "layer2",
        "layer3",
        "layer_2",
        "layer_3",
        "detail",
    ] {
        if p.contains(bad) {
            return None;
        }
    }
    // Foliage-specific tint (palm crowns, leaves, fronds, grass, canopy!)
    for fkw in [
        "foliage", "leaf", "leaves", "frond", "canopy", "palm", "grass", "plant", "fern", "bush",
    ] {
        if p.contains(fkw)
            && (p.contains("tint") || p.contains("color") || p.contains("albedo") || p.contains("diffuse"))
        {
            let mut s = 120;
            if p.contains("tint") {
                s += 30;
            }
            if p.contains("base") || p.contains("main") || p.contains("top") || p.contains("tip") {
                s += 20;
            }
            return Some((VectorTintKind::FoliageTint, s));
        }
    }
    // Primary base color / albedo tint
    if p.contains("basecolor")
        || p.contains("base_color")
        || p.contains("albedo")
        || p.contains("diffuse")
        || p.contains("colortint")
        || p.contains("color_tint")
        || p.contains("maintint")
        || p.contains("maincolor")
        || p == "tint"
        || p == "color"
        || p.ends_with("tint")
        || p.ends_with("color")
    {
        let mut s = 60;
        if p.contains("basecolor") || p.contains("base_color") || p.contains("albedo") || p.contains("diffuse") {
            s += 60;
        }
        if p.contains("tint") {
            s += 30;
        }
        return Some((VectorTintKind::BaseColorTint, s));
    }
    None
}

fn apply_static_switch(out: &mut ResolvedMaterialPbr, pname: &str, value: bool) {
    let p = pname.to_ascii_lowercase();
    if out.switch_use_normal.is_none()
        && (p.contains("usenormal")
            || p.contains("use_normal")
            || p.contains("enablenormal")
            || p.contains("hasnormal")
            || p == "normalmap")
    {
        out.switch_use_normal = Some(value);
    }
    if out.switch_use_orm.is_none()
        && (p.contains("useorm")
            || p.contains("use_orm")
            || p.contains("useord")
            || p.contains("use_ord")
            || p.contains("usearm")
            || p.contains("useroughnessmap")
            || p.contains("use_roughness_map")
            || p.contains("usepacked"))
    {
        out.switch_use_orm = Some(value);
    }
    if out.switch_use_emissive.is_none()
        && (p.contains("useemissive")
            || p.contains("use_emissive")
            || p.contains("enableemissive")
            || p.contains("hasemissive")
            || p == "emissive")
    {
        out.switch_use_emissive = Some(value);
    }
    if out.switch_use_subsurface.is_none()
        && (p.contains("usesubsurface")
            || p.contains("use_subsurface")
            || p.contains("usesss")
            || p.contains("use_sss")
            || p.contains("enablesubsurface"))
    {
        out.switch_use_subsurface = Some(value);
    }
    if out.switch_use_color_tint.is_none()
        && (p.contains("usebasetint")
            || p.contains("usecolortint")
            || p.contains("use_color_tint")
            || p.contains("usefoliagetint")
            || p.contains("use_foliage_tint")
            || p.contains("enabletint")
            || p.contains("usetint")
            || p.contains("use_tint")
            || p.contains("tintalbedo"))
    {
        out.switch_use_color_tint = Some(value);
    }
}

fn apply_scalar_param(out: &mut ResolvedMaterialPbr, pname: &str, val: f32, has_clip_override: &mut bool) {
    if !val.is_finite() {
        return;
    }
    let p = pname.to_ascii_lowercase();
    if p.contains("detail") || p.contains("wet") || p.contains("layer2") || p.contains("layer3") {
        return;
    }
    if out.roughness_scalar.is_none()
        && (p == "roughness"
            || p == "roughnessvalue"
            || p == "baseroughness"
            || p == "roughness_value"
            || p == "roughness_base")
        && (0.0..=1.0).contains(&val)
    {
        out.roughness_scalar = Some(val);
    } else if out.metallic_scalar.is_none()
        && (p == "metallic" || p == "metalness" || p == "metallicvalue" || p == "basemetallic")
        && (0.0..=1.0).contains(&val)
    {
        out.metallic_scalar = Some(val);
    } else if out.emissive_intensity.is_none()
        && (p.contains("emissiveintensity")
            || p.contains("emissive_intensity")
            || p.contains("emissivestrength")
            || p.contains("emissivepower")
            || p.contains("emissivemult")
            || p.contains("glowintensity"))
        && (0.0..=64.0).contains(&val)
    {
        out.emissive_intensity = Some(val);
    } else if out.subsurface_intensity.is_none()
        && (p.contains("subsurfaceintensity")
            || p.contains("subsurface_intensity")
            || p.contains("subsurfaceopacity")
            || p.contains("sssintensity")
            || p.contains("sss_intensity")
            || p.contains("sssstrength")
            || p.contains("foliagesss"))
        && (0.0..=4.0).contains(&val)
    {
        out.subsurface_intensity = Some(val);
    } else if out.normal_strength.is_none()
        && (p.contains("normalintensity")
            || p.contains("normal_intensity")
            || p.contains("normalstrength")
            || p.contains("normal_strength")
            || p.contains("normalscale"))
        && (0.0..=4.0).contains(&val)
    {
        out.normal_strength = Some(val);
    } else if !*has_clip_override
        && (p == "opacitymaskclipvalue" || p == "alphaclip" || p == "maskclip")
        && (0.05..=0.95).contains(&val)
    {
        out.base.opacity_mask_clip = val;
        *has_clip_override = true;
    }
}

/// Resolves complete multi-channel PBR properties (Albedo, Normal, ORM, Emissive, Subsurface
/// textures, `FLinearColor` foliage/albedo/SSS/emissive tints, scalar overrides, `ShadingModel`,
/// and `StaticSwitchParameter` channel gates) across a `UMaterialInstance` -> base `UMaterial`
/// parent chain with child-overrides-parent shadowing.
pub fn resolve_material_pbr(reader: &impl MemoryReader, exe_base: u64, material_ptr: u64) -> ResolvedMaterialPbr {
    let mut out = ResolvedMaterialPbr::default();
    if !is_valid_user_range(material_ptr, 0x1E8) {
        return out;
    }
    if let Some(name) = read_object_name(reader, exe_base, material_ptr) {
        out.base.material_name = name;
    }
    let mat_class = if exe_base != 0 {
        reader
            .read_u64(exe_base + u64::from(globals::CLASS_MATERIAL_RVA))
            .unwrap_or(0)
    } else {
        0
    };
    let mi_class = if exe_base != 0 {
        reader
            .read_u64(exe_base + u64::from(globals::CLASS_MATERIAL_INSTANCE_RVA))
            .unwrap_or(0)
    } else {
        0
    };

    let mut best_albedo_score = i32::MIN;
    let mut best_albedo_fallback_score = i32::MIN;
    let mut fallback_albedo_ptr = 0u64;
    let mut fallback_albedo_name = String::new();
    let mut best_normal_score = i32::MIN;
    let mut best_orm_score = i32::MIN;
    let mut best_emissive_score = i32::MIN;
    let mut best_subsurface_score = i32::MIN;
    let mut best_foliage_tint_score = i32::MIN;
    let mut best_color_tint_score = i32::MIN;
    let mut best_sss_color_score = i32::MIN;
    let mut best_emissive_color_score = i32::MIN;

    let mut has_blend_override = false;
    let mut has_two_sided_override = false;
    let mut has_clip_override = false;
    let mut has_shading_model_override = false;

    let mut seen_tex_params: HashSet<String> = HashSet::new();
    let mut seen_vec_params: HashSet<String> = HashSet::new();
    let mut seen_scalar_params: HashSet<String> = HashSet::new();
    let mut seen_switches: HashSet<String> = HashSet::new();
    let mut visited_mats: HashSet<u64> = HashSet::new();
    let mut nanite_override_candidate = 0u64;

    let mut cur = material_ptr;
    for depth in 0..16u32 {
        if !is_valid_user_range(cur, 0x1E8) || !visited_mats.insert(cur) {
            break;
        }
        let depth_bonus = (16 - depth as i32).max(0) * 6;
        let is_instance = if mi_class != 0 {
            is_subclass_of(reader, cur, mi_class)
        } else {
            // In offline tests (`exe_base == 0`), detect UMaterialInstance by non-zero Parent or param arrays.
            let has_parent = reader.read_u64(cur + MAT_INSTANCE_PARENT).unwrap_or(0) != 0;
            let has_tex_arr = reader
                .read_tarray_header(cur + MAT_INSTANCE_TEXTURE_PARAMS)
                .is_some_and(|h| h.num > 0);
            let has_vec_arr = reader
                .read_tarray_header(cur + MAT_INSTANCE_VECTOR_PARAMS)
                .is_some_and(|h| h.num > 0);
            let has_sc_arr = reader
                .read_tarray_header(cur + MAT_INSTANCE_SCALAR_PARAMS)
                .is_some_and(|h| h.num > 0);
            let has_sw_arr = reader
                .read_tarray_header(cur + MAT_INSTANCE_STATIC_SWITCH_PARAMS)
                .is_some_and(|h| h.num > 0);
            has_parent || has_tex_arr || has_vec_arr || has_sc_arr || has_sw_arr
        };
        let is_base_mat = if mat_class != 0 {
            is_subclass_of(reader, cur, mat_class)
        } else {
            !is_instance
        };

        if is_instance && is_valid_user_range(cur, (MAT_INSTANCE_BASE_OVERRIDES + 0x20) as usize) {
            // Record NaniteOverrideMaterial if enabled (fallback when primary chain misses albedo).
            if nanite_override_candidate == 0 {
                if reader.read_u8(cur + MAT_INSTANCE_NANITE_OVERRIDE).unwrap_or(0) != 0 {
                    let ov = reader.read_u64(cur + MAT_INSTANCE_NANITE_OVERRIDE + 0x08).unwrap_or(0);
                    if is_valid_user_range(ov, 0x1E8) {
                        nanite_override_candidate = ov;
                    }
                }
            }

            // BasePropertyOverrides (+0x290)
            if let Some(b0) = reader.read_u8(cur + MAT_INSTANCE_BASE_OVERRIDES) {
                if !has_clip_override && (b0 & 0x01) != 0 {
                    if let Some(clip) = reader.read_f32(cur + MAT_INSTANCE_BASE_OVERRIDES + 0x0C) {
                        if clip.is_finite() && (0.0..=1.0).contains(&clip) {
                            out.base.opacity_mask_clip = clip;
                            has_clip_override = true;
                        }
                    }
                }
                if !has_blend_override && (b0 & 0x02) != 0 {
                    if let Some(bm) = reader.read_u8(cur + MAT_INSTANCE_BASE_OVERRIDES + 0x0A) {
                        out.base.blend_mode = decode_blend_mode(bm);
                        has_blend_override = true;
                    }
                }
                if !has_shading_model_override && (b0 & 0x04) != 0 {
                    if let Some(sm) = reader.read_u8(cur + MAT_INSTANCE_BASE_OVERRIDES + 0x0B) {
                        out.shading_model = decode_shading_model(sm);
                        has_shading_model_override = true;
                    }
                }
                if !has_two_sided_override && (b0 & 0x20) != 0 {
                    if let Some(flags8) = reader.read_u8(cur + MAT_INSTANCE_BASE_OVERRIDES + 0x08) {
                        out.base.two_sided = (flags8 & 0x04) != 0;
                        has_two_sided_override = true;
                    }
                }
            }

            // StaticParametersRuntime.StaticSwitchParameters (+0x2C8, stride 0x28)
            if is_valid_user_range(cur, (MAT_INSTANCE_STATIC_SWITCH_PARAMS + 0x10) as usize) {
                if let Some(sw_arr) = reader.read_tarray_header(cur + MAT_INSTANCE_STATIC_SWITCH_PARAMS) {
                    let count = (sw_arr.num as usize).min(128);
                    for i in 0..count {
                        let elem = sw_arr.data + (i as u64) * STATIC_SWITCH_PARAM_STRIDE;
                        if reader.read_u8(elem + STATIC_SWITCH_OVERRIDE_OFF).unwrap_or(0) == 0 {
                            continue;
                        }
                        let param_idx = reader.read_i32(elem).unwrap_or(0) as u32;
                        let Some(pname) = read_fname(reader, exe_base, param_idx) else {
                            continue;
                        };
                        let key = pname.to_ascii_lowercase();
                        if !seen_switches.insert(key) {
                            continue;
                        }
                        let val = reader.read_u8(elem + STATIC_SWITCH_VALUE_OFF).unwrap_or(0) != 0;
                        apply_static_switch(&mut out, &pname, val);
                    }
                }
            }

            // TextureParameterValues (+0x220, stride 0x28: +0x00 FName, +0x10 UTexture*)
            if let Some(tex_arr) = reader.read_tarray_header(cur + MAT_INSTANCE_TEXTURE_PARAMS) {
                let count = (tex_arr.num as usize).min(128);
                for i in 0..count {
                    let elem = tex_arr.data + (i as u64) * TEXTURE_PARAM_STRIDE;
                    let Some(tex_ptr) = reader.read_u64(elem + 0x10) else {
                        continue;
                    };
                    if !is_valid_user_range(tex_ptr, 0x168) {
                        continue;
                    }
                    let param_idx = reader.read_i32(elem).unwrap_or(0) as u32;
                    let param_name = read_fname(reader, exe_base, param_idx).unwrap_or_default();
                    if !param_name.is_empty() {
                        let pkey = param_name.to_ascii_lowercase();
                        if !seen_tex_params.insert(pkey) {
                            continue; // Shadowed by child MI override!
                        }
                    }
                    let tex_name = read_object_name(reader, exe_base, tex_ptr).unwrap_or_default();
                    let (is_srgb, comp) = read_texture_flags(reader, exe_base, tex_ptr);

                    // 1. Albedo
                    let alb_score = score_albedo_candidate(&param_name, &tex_name);
                    if alb_score > 0 {
                        let total = alb_score + depth_bonus;
                        if texture_is_srgb_albedo(reader, exe_base, tex_ptr) {
                            if total > best_albedo_score {
                                best_albedo_score = total;
                                out.base.albedo_texture_ptr = tex_ptr;
                                out.base.texture_name = tex_name.clone();
                            }
                        } else if texture_is_albedo_comp_compatible(comp)
                            && alb_score >= 60
                            && total > best_albedo_fallback_score
                        {
                            // Fallback for rare linear-flagged albedo/atlas VTs (fixes remaining 6/416 missed materials).
                            best_albedo_fallback_score = total;
                            fallback_albedo_ptr = tex_ptr;
                            fallback_albedo_name = tex_name.clone();
                        }
                    }

                    // 2. Normal map
                    let nrm_score = score_normal_candidate(&param_name, &tex_name, comp, is_srgb);
                    if nrm_score > 0 && nrm_score + depth_bonus > best_normal_score {
                        best_normal_score = nrm_score + depth_bonus;
                        out.normal_texture_ptr = tex_ptr;
                        out.normal_texture_name = tex_name.clone();
                    }

                    // 3. Roughness / Metallic / AO (ORM / ORD / MRA / RMA / SRM)
                    let (orm_score, orm_layout) = score_orm_candidate(&param_name, &tex_name, comp, is_srgb);
                    if orm_score > 0 && orm_score + depth_bonus > best_orm_score {
                        best_orm_score = orm_score + depth_bonus;
                        out.orm_texture_ptr = tex_ptr;
                        out.orm_texture_name = tex_name.clone();
                        out.orm_layout = orm_layout;
                    }

                    // 4. Emissive
                    let em_score = score_emissive_candidate(&param_name, &tex_name, comp);
                    if em_score > 0 && em_score + depth_bonus > best_emissive_score {
                        best_emissive_score = em_score + depth_bonus;
                        out.emissive_texture_ptr = tex_ptr;
                        out.emissive_texture_name = tex_name.clone();
                    }

                    // 5. Subsurface
                    let sss_score = score_subsurface_candidate(&param_name, &tex_name, comp);
                    if sss_score > 0 && sss_score + depth_bonus > best_subsurface_score {
                        best_subsurface_score = sss_score + depth_bonus;
                        out.subsurface_texture_ptr = tex_ptr;
                        out.subsurface_texture_name = tex_name;
                    }
                }
            }

            // VectorParameterValues (+0x200, stride 0x30: +0x00 FName, +0x10 FLinearColor)
            if let Some(vec_arr) = reader.read_tarray_header(cur + MAT_INSTANCE_VECTOR_PARAMS) {
                let count = (vec_arr.num as usize).min(128);
                for i in 0..count {
                    let elem = vec_arr.data + (i as u64) * VECTOR_PARAM_STRIDE;
                    let param_idx = reader.read_i32(elem).unwrap_or(0) as u32;
                    let Some(pname) = read_fname(reader, exe_base, param_idx) else {
                        continue;
                    };
                    let pkey = pname.to_ascii_lowercase();
                    if !seen_vec_params.insert(pkey) {
                        continue;
                    }
                    let Some((kind, base_score)) = classify_vector_param(&pname) else {
                        continue;
                    };
                    let mut raw = [0u8; 16];
                    if !reader.read_bytes(elem + 0x10, &mut raw) {
                        continue;
                    }
                    let c = std::array::from_fn(|k| f32::from_le_bytes(raw[k * 4..k * 4 + 4].try_into().unwrap()));
                    let max_val = match kind {
                        VectorTintKind::EmissiveColor => 64.0,
                        _ => 4.0,
                    };
                    if !c.iter().all(|v| v.is_finite() && *v >= 0.0 && *v <= max_val) || (c[0] + c[1] + c[2]) <= 0.02 {
                        continue;
                    }
                    let score = base_score + depth_bonus;
                    match kind {
                        VectorTintKind::FoliageTint if score > best_foliage_tint_score => {
                            best_foliage_tint_score = score;
                            out.foliage_tint = Some(c);
                        }
                        VectorTintKind::BaseColorTint if score > best_color_tint_score => {
                            best_color_tint_score = score;
                            out.color_tint = Some(c);
                        }
                        VectorTintKind::SubsurfaceColor if score > best_sss_color_score => {
                            best_sss_color_score = score;
                            out.subsurface_color = Some(c);
                        }
                        VectorTintKind::EmissiveColor if score > best_emissive_color_score => {
                            best_emissive_color_score = score;
                            out.emissive_color = Some(c);
                        }
                        _ => {}
                    }
                }
            }

            // DoubleVectorParameterValues (+0x210, stride 0x40: +0x00 FName, +0x10 FVector4d)
            if let Some(dvec_arr) = reader.read_tarray_header(cur + MAT_INSTANCE_DOUBLE_VECTOR_PARAMS) {
                let count = (dvec_arr.num as usize).min(64);
                for i in 0..count {
                    let elem = dvec_arr.data + (i as u64) * DOUBLE_VECTOR_PARAM_STRIDE;
                    let param_idx = reader.read_i32(elem).unwrap_or(0) as u32;
                    let Some(pname) = read_fname(reader, exe_base, param_idx) else {
                        continue;
                    };
                    let pkey = pname.to_ascii_lowercase();
                    if !seen_vec_params.insert(pkey) {
                        continue;
                    }
                    let Some((kind, base_score)) = classify_vector_param(&pname) else {
                        continue;
                    };
                    let mut raw = [0u8; 32];
                    if !reader.read_bytes(elem + 0x10, &mut raw) {
                        continue;
                    }
                    let c =
                        std::array::from_fn(|k| f64::from_le_bytes(raw[k * 8..k * 8 + 8].try_into().unwrap()) as f32);
                    let max_val = match kind {
                        VectorTintKind::EmissiveColor => 64.0,
                        _ => 4.0,
                    };
                    if !c.iter().all(|v| v.is_finite() && *v >= 0.0 && *v <= max_val) || (c[0] + c[1] + c[2]) <= 0.02 {
                        continue;
                    }
                    let score = base_score + depth_bonus;
                    match kind {
                        VectorTintKind::FoliageTint if score > best_foliage_tint_score => {
                            best_foliage_tint_score = score;
                            out.foliage_tint = Some(c);
                        }
                        VectorTintKind::BaseColorTint if score > best_color_tint_score => {
                            best_color_tint_score = score;
                            out.color_tint = Some(c);
                        }
                        VectorTintKind::SubsurfaceColor if score > best_sss_color_score => {
                            best_sss_color_score = score;
                            out.subsurface_color = Some(c);
                        }
                        VectorTintKind::EmissiveColor if score > best_emissive_color_score => {
                            best_emissive_color_score = score;
                            out.emissive_color = Some(c);
                        }
                        _ => {}
                    }
                }
            }

            // ScalarParameterValues (+0x1F0, stride 0x24: +0x00 FName, +0x10 f32)
            if let Some(sc_arr) = reader.read_tarray_header(cur + MAT_INSTANCE_SCALAR_PARAMS) {
                let count = (sc_arr.num as usize).min(128);
                for i in 0..count {
                    let elem = sc_arr.data + (i as u64) * SCALAR_PARAM_STRIDE;
                    let param_idx = reader.read_i32(elem).unwrap_or(0) as u32;
                    let Some(pname) = read_fname(reader, exe_base, param_idx) else {
                        continue;
                    };
                    let pkey = pname.to_ascii_lowercase();
                    if !seen_scalar_params.insert(pkey) {
                        continue;
                    }
                    if let Some(val) = reader.read_f32(elem + 0x10) {
                        apply_scalar_param(&mut out, &pname, val, &mut has_clip_override);
                    }
                }
            }
        }

        // ReferencedDefaultTextures (+0xB8) fallback on any UMaterialInterface for any missing channel
        if out.base.albedo_texture_ptr == 0
            || out.normal_texture_ptr == 0
            || out.orm_texture_ptr == 0
            || out.emissive_texture_ptr == 0
        {
            if let Some(ref_arr) = reader.read_tarray_header(cur + MAT_INTERFACE_REFERENCED_DEFAULT_TEXTURES) {
                let count = (ref_arr.num as usize).min(64);
                for i in 0..count {
                    let Some(tex_ptr) = reader.read_u64(ref_arr.data + (i as u64) * 8) else {
                        continue;
                    };
                    if !is_valid_user_range(tex_ptr, 0x168) {
                        continue;
                    }
                    let tex_name = read_object_name(reader, exe_base, tex_ptr).unwrap_or_default();
                    let (is_srgb, comp) = read_texture_flags(reader, exe_base, tex_ptr);

                    if out.base.albedo_texture_ptr == 0 {
                        let alb_score = score_albedo_candidate("", &tex_name);
                        if alb_score > 0 {
                            if texture_is_srgb_albedo(reader, exe_base, tex_ptr) {
                                if alb_score > best_albedo_score {
                                    best_albedo_score = alb_score;
                                    out.base.albedo_texture_ptr = tex_ptr;
                                    out.base.texture_name = tex_name.clone();
                                }
                            } else if texture_is_albedo_comp_compatible(comp)
                                && alb_score >= 40
                                && alb_score > best_albedo_fallback_score
                            {
                                best_albedo_fallback_score = alb_score;
                                fallback_albedo_ptr = tex_ptr;
                                fallback_albedo_name = tex_name.clone();
                            }
                        }
                    }
                    if out.normal_texture_ptr == 0 {
                        let ns = score_normal_candidate("", &tex_name, comp, is_srgb);
                        if ns > 0 && ns > best_normal_score {
                            best_normal_score = ns;
                            out.normal_texture_ptr = tex_ptr;
                            out.normal_texture_name = tex_name.clone();
                        }
                    }
                    if out.orm_texture_ptr == 0 {
                        let (os, ol) = score_orm_candidate("", &tex_name, comp, is_srgb);
                        if os > 0 && os > best_orm_score {
                            best_orm_score = os;
                            out.orm_texture_ptr = tex_ptr;
                            out.orm_texture_name = tex_name.clone();
                            out.orm_layout = ol;
                        }
                    }
                    if out.emissive_texture_ptr == 0 {
                        let es = score_emissive_candidate("", &tex_name, comp);
                        if es > 0 && es > best_emissive_score {
                            best_emissive_score = es;
                            out.emissive_texture_ptr = tex_ptr;
                            out.emissive_texture_name = tex_name;
                        }
                    }
                }
            }
        }

        if is_base_mat {
            if nanite_override_candidate == 0 && reader.read_u8(cur + MAT_NANITE_OVERRIDE).unwrap_or(0) != 0 {
                let ov = reader.read_u64(cur + MAT_NANITE_OVERRIDE + 0x08).unwrap_or(0);
                if is_valid_user_range(ov, 0x1E8) {
                    nanite_override_candidate = ov;
                }
            }
            if !has_blend_override {
                if let Some(bm) = reader.read_u8(cur + MAT_BLEND_MODE) {
                    out.base.blend_mode = decode_blend_mode(bm);
                }
            }
            if !has_shading_model_override {
                if let Some(sm) = reader.read_u8(cur + MAT_SHADING_MODEL) {
                    out.shading_model = decode_shading_model(sm);
                }
            }
            if !has_two_sided_override {
                if let Some(b) = reader.read_u8(cur + MAT_TWO_SIDED) {
                    out.base.two_sided = (b & MAT_TWO_SIDED_MASK) != 0;
                }
            }
            if !has_clip_override {
                if let Some(clip) = reader.read_f32(cur + MAT_OPACITY_MASK_CLIP) {
                    if clip.is_finite() && (0.0..=1.0).contains(&clip) {
                        out.base.opacity_mask_clip = clip;
                    }
                }
            }
            // If primary chain still lacks albedo but NaniteOverrideMaterial was enabled, follow it once!
            if out.base.albedo_texture_ptr == 0
                && nanite_override_candidate != 0
                && !visited_mats.contains(&nanite_override_candidate)
            {
                cur = nanite_override_candidate;
                nanite_override_candidate = 0;
                continue;
            }
            break;
        }

        if is_instance {
            let next = reader.read_u64(cur + MAT_INSTANCE_PARENT).unwrap_or(0);
            if next != 0 && next != cur && !visited_mats.contains(&next) {
                cur = next;
                continue;
            }
            if out.base.albedo_texture_ptr == 0
                && nanite_override_candidate != 0
                && !visited_mats.contains(&nanite_override_candidate)
            {
                cur = nanite_override_candidate;
                nanite_override_candidate = 0;
                continue;
            }
            break;
        } else {
            break;
        }
    }

    // Apply fallback albedo candidate if no strict-sRGB albedo was found (closes remaining missed materials).
    if out.base.albedo_texture_ptr == 0 && fallback_albedo_ptr != 0 {
        out.base.albedo_texture_ptr = fallback_albedo_ptr;
        out.base.texture_name = fallback_albedo_name;
    }

    // Honor StaticSwitchParameter gates when explicitly disabled in the MI hierarchy.
    if out.switch_use_normal == Some(false) {
        out.normal_texture_ptr = 0;
        out.normal_texture_name.clear();
    }
    if out.switch_use_orm == Some(false) {
        out.orm_texture_ptr = 0;
        out.orm_texture_name.clear();
    }
    if out.switch_use_emissive == Some(false) {
        out.emissive_texture_ptr = 0;
        out.emissive_texture_name.clear();
        out.emissive_color = None;
        out.emissive_intensity = None;
    }
    if out.switch_use_subsurface == Some(false) {
        out.subsurface_texture_ptr = 0;
        out.subsurface_texture_name.clear();
        out.subsurface_color = None;
        out.subsurface_intensity = None;
    }
    if out.switch_use_color_tint == Some(false) {
        out.color_tint = None;
        out.foliage_tint = None;
    }

    // Mirror best primary tint onto `base.base_color` for backwards-compatible callers.
    out.base.base_color = out.foliage_tint.or(out.color_tint);
    out
}

/// Resolves blend mode, two-sidedness, base color tint, and best albedo `UTexture2D*`
/// by walking a `UMaterialInterface` (`UMaterialInstance` parent chain -> base `UMaterial`).
pub fn resolve_material(reader: &impl MemoryReader, exe_base: u64, material_ptr: u64) -> ResolvedMaterial {
    resolve_material_pbr(reader, exe_base, material_ptr).base
}

fn read_utf16_zstring(reader: &impl MemoryReader, addr: u64, max_chars: usize) -> Option<String> {
    if !is_valid_user_range(addr, 2) {
        return None;
    }
    let mut raw = vec![0u8; max_chars * 2];
    if !reader.read_bytes(addr, &mut raw) {
        return None;
    }
    let mut units = Vec::new();
    for c in raw.chunks_exact(2) {
        let u = u16::from_le_bytes([c[0], c[1]]);
        if u == 0 {
            break;
        }
        units.push(u);
    }
    Some(String::from_utf16_lossy(&units))
}

/// Resolves an Unreal `EPixelFormat` ID by reading `GPixelFormats[fmt].Name` from `ArkAscended.exe`,
/// with standard UE5 fallback IDs when `exe_base == 0` (offline tests).
pub fn resolve_pixel_format(reader: &impl MemoryReader, exe_base: u64, pixel_format: u32) -> Option<PixelFormatKind> {
    if exe_base != 0 && pixel_format < 128 {
        let entry = exe_base
            .checked_add(u64::from(globals::GPIXEL_FORMATS_RVA))?
            .checked_add(u64::from(pixel_format) * 0x30)?;
        if let Some(name_ptr) = reader.read_u64(entry) {
            if let Some(name) = read_utf16_zstring(reader, name_ptr, 32) {
                return match name.as_str() {
                    "B8G8R8A8" | "PF_B8G8R8A8" => Some(PixelFormatKind::Bgra8),
                    "R8G8B8A8" | "PF_R8G8B8A8" => Some(PixelFormatKind::Rgba8),
                    "DXT1" | "PF_DXT1" => Some(PixelFormatKind::Bc1),
                    "DXT3" | "PF_DXT3" => Some(PixelFormatKind::Bc2),
                    "DXT5" | "PF_DXT5" => Some(PixelFormatKind::Bc3),
                    "BC4" | "PF_BC4" => Some(PixelFormatKind::Bc4),
                    "BC5" | "PF_BC5" => Some(PixelFormatKind::Bc5),
                    "BC7" | "PF_BC7" => Some(PixelFormatKind::Bc7),
                    "G8" | "PF_G8" => Some(PixelFormatKind::G8),
                    "G16" | "PF_G16" => Some(PixelFormatKind::G16),
                    _ => None,
                };
            }
        }
    }
    // Standard UE5 EPixelFormat fallback for offline tests (exe_base == 0).
    match pixel_format {
        2 => Some(PixelFormatKind::Bgra8),
        3 => Some(PixelFormatKind::G8),
        4 => Some(PixelFormatKind::G16),
        5 => Some(PixelFormatKind::Bc1),
        6 => Some(PixelFormatKind::Bc2),
        7 => Some(PixelFormatKind::Bc3),
        20 => Some(PixelFormatKind::Bc4),
        21 => Some(PixelFormatKind::Bc5),
        37 => Some(PixelFormatKind::Rgba8),
        39 => Some(PixelFormatKind::Bc7),
        _ => None,
    }
}

pub fn expected_mip_bytes(width: u32, height: u32, format: PixelFormatKind) -> usize {
    let w = width as usize;
    let h = height as usize;
    match format {
        PixelFormatKind::Bgra8 | PixelFormatKind::Rgba8 => w * h * 4,
        PixelFormatKind::G8 => w * h,
        PixelFormatKind::G16 => w * h * 2,
        PixelFormatKind::Bc1 | PixelFormatKind::Bc4 => w.div_ceil(4) * h.div_ceil(4) * 8,
        PixelFormatKind::Bc2 | PixelFormatKind::Bc3 | PixelFormatKind::Bc5 | PixelFormatKind::Bc7 => {
            w.div_ceil(4) * h.div_ceil(4) * 16
        }
    }
}

fn read_bulk_data_size(reader: &impl MemoryReader, bulk_owner: u64) -> Option<usize> {
    let mut size_raw = [0u8; 5];
    if !reader.read_bytes(bulk_owner + MIP_BULK_SIZE_5B, &mut size_raw) {
        return None;
    }
    let size = (u64::from(size_raw[0]))
        | (u64::from(size_raw[1]) << 8)
        | (u64::from(size_raw[2]) << 16)
        | (u64::from(size_raw[3]) << 24)
        | (u64::from(size_raw[4]) << 32);
    let size = usize::try_from(size).ok()?;
    (size > 0 && size <= 64 * 1024 * 1024).then_some(size)
}

fn read_bulk_data_ptr(reader: &impl MemoryReader, bulk_owner: u64) -> Option<(u64, usize)> {
    let size = read_bulk_data_size(reader, bulk_owner)?;
    let flags = reader.read_u32_le(bulk_owner + MIP_BULK_FLAGS)?;
    let raw_ptr = reader.read_u64(bulk_owner + MIP_BULK_DATA)?;
    if raw_ptr == 0 {
        return None;
    }
    let data_ptr = if (flags & 0x4000_0000) != 0 {
        // FOwnedBulkDataPtr*: [+0x00] = direct heap buffer, else [+0x10]->[+0x08] = mapped file ptr.
        if !is_valid_user_range(raw_ptr, 0x18) {
            return None;
        }
        let direct = reader.read_u64(raw_ptr)?;
        if direct != 0 {
            direct
        } else {
            let mapped = reader.read_u64(raw_ptr + 0x10)?;
            if !is_valid_user_range(mapped, 0x10) {
                return None;
            }
            reader.read_u64(mapped + 0x08)?
        }
    } else {
        raw_ptr
    };
    if !is_valid_user_range(data_ptr, size) {
        return None;
    }
    Some((data_ptr, size))
}

/// Reads `FBulkDataBase` payload bytes from an owner (`FTexture2DMipMap` or `FVirtualTextureDataChunk`,
/// both having `FBulkDataBase` at `+0x20`). First tries zero-call CPU-resident RAM (`read_bulk_data_ptr`),
/// then falls back to `FBulkDataBase::GetCopy` (`exe_base + 0x017EC050`, synchronous thread-safe
/// `FIoDispatcher::LoadDataDirectly` into caller-owned buffer without mutating `BulkData`).
fn read_bulk_data_bytes(
    reader: &impl MemoryReader,
    #[allow(unused_variables)] exe_base: u64,
    bulk_owner: u64,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    let size = read_bulk_data_size(reader, bulk_owner)?;
    if size > max_bytes {
        return None;
    }
    if let Some((data_ptr, ram_size)) = read_bulk_data_ptr(reader, bulk_owner) {
        let len = ram_size.min(max_bytes);
        let mut out = vec![0u8; len];
        if reader.read_bytes(data_ptr, &mut out) {
            return Some(out);
        }
    }
    #[cfg(windows)]
    {
        if exe_base != 0 {
            let fn_addr = exe_base.checked_add(BULK_DATA_GET_COPY_RVA)?;
            let mut pro = [0u8; 8];
            if reader.read_bytes(fn_addr, &mut pro) && pro == BULK_DATA_GET_COPY_PROLOGUE {
                let bulk_base = bulk_owner.checked_add(MIP_BULK_DATA)?;
                if !is_valid_user_range(bulk_base, 0x28) {
                    return None;
                }
                let flags = reader.read_u32_le(bulk_owner + MIP_BULK_FLAGS).unwrap_or(0);
                // Reject BULKDATA_Unused (0x20000) or completely zeroed bulk headers.
                if flags == 0 || (flags & 0x0002_0000) != 0 {
                    return None;
                }
                // Fill with an unmistakable 4-byte sentinel so we can verify GetCopy wrote real bytes.
                let mut out = vec![0u8; size];
                for chunk in out.chunks_mut(4) {
                    for (i, b) in chunk.iter_mut().enumerate() {
                        *b = [0xDE, 0xAD, 0xBE, 0xEF][i];
                    }
                }
                type BulkGetCopy = unsafe extern "system" fn(*const core::ffi::c_void, *mut *mut core::ffi::c_void, u8);
                let get_copy: BulkGetCopy = unsafe { core::mem::transmute(fn_addr as usize) };
                let mut dst_ptr = out.as_mut_ptr().cast::<core::ffi::c_void>();
                unsafe {
                    get_copy(bulk_base as *const core::ffi::c_void, &mut dst_ptr, 0);
                }
                let untouched = out.len() >= 4 && out.chunks_exact(4).all(|c| c == [0xDE, 0xAD, 0xBE, 0xEF]);
                if !untouched {
                    return Some(out);
                }
            }
        }
    }
    None
}

/// 2D Morton Z-order encoder matching UE5 `FMath::MortonCode2` (`tx`, `ty` -> interleaved bits).
#[inline]
pub fn morton_encode_2d(x: u32, y: u32) -> u32 {
    #[inline]
    fn part1by1(mut n: u32) -> u32 {
        n &= 0x0000_FFFF;
        n = (n ^ (n << 8)) & 0x00FF_00FF;
        n = (n ^ (n << 4)) & 0x0F0F_0F0F;
        n = (n ^ (n << 2)) & 0x3333_3333;
        n = (n ^ (n << 1)) & 0x5555_5555;
        n
    }
    part1by1(x) | (part1by1(y) << 1)
}

fn read_u32_tarray(reader: &impl MemoryReader, addr: u64, max_elems: usize) -> Option<Vec<u32>> {
    let hdr = reader.read_tarray_header(addr)?;
    let count = hdr.num as usize;
    if count == 0 {
        return Some(Vec::new());
    }
    if count > max_elems || !is_valid_user_range(hdr.data, count * 4) {
        return None;
    }
    let mut raw = vec![0u8; count * 4];
    if !reader.read_bytes(hdr.data, &mut raw) {
        return None;
    }
    Some(
        raw.chunks_exact(4)
            .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
            .collect(),
    )
}

/// Exact port of `FVirtualTextureBuiltData::GetTileOffset` (`0x03762180..0x03762368`).
/// Returns byte offset inside `Chunks[chunk_idx]` for `(v_level, v_address, layer_index)`,
/// or `None` if the tile is empty (`0xFFFFFFFF`) or out of bounds.
pub fn vt_get_tile_offset(
    num_layers: u32,
    v_level: u32,
    v_address: u32,
    layer_index: u32,
    chunk_size_in_bytes: u32,
    tile_offset_in_chunk: &[u32],
    tile_index_per_mip: &[u32],
    tile_index_per_chunk: &[u32],
    chunk_index_per_mip: &[u32],
    base_offset_per_mip: &[u32],
    tile_data_offset_per_layer: &[u32],
    v2_addresses: &[u32],
    v2_offsets: &[u32],
) -> Option<u32> {
    if layer_index >= num_layers {
        return None;
    }
    let level = v_level as usize;
    if !tile_offset_in_chunk.is_empty() {
        // Path A (v1): TileOffsetInChunk table
        let mip_start = *tile_index_per_mip.get(level)?;
        let mip_end = *tile_index_per_mip.get(level + 1)?;
        let tile_index = mip_start.checked_add(v_address.checked_mul(num_layers)?)?;
        if tile_index >= mip_end {
            return None;
        }
        let chunk_idx = *chunk_index_per_mip.get(level)? as usize;
        let end_tile = *tile_index_per_chunk.get(chunk_idx + 1)?;
        let lookup = |idx: u32| -> u32 {
            if idx < end_tile {
                tile_offset_in_chunk
                    .get(idx as usize)
                    .copied()
                    .unwrap_or(chunk_size_in_bytes)
            } else {
                chunk_size_in_bytes
            }
        };
        let start_off = lookup(tile_index);
        let end_off = lookup(tile_index.saturating_add(num_layers));
        if start_off == end_off {
            return None;
        }
        let layer_start = lookup(tile_index.saturating_add(layer_index));
        let layer_end = lookup(tile_index.saturating_add(layer_index + 1));
        if layer_start == layer_end {
            return None;
        }
        Some(layer_start)
    } else {
        // Path B (v2): BaseOffsetPerMip + TileOffsetData run-length binary search + TileDataOffsetPerLayer
        let base_offset = *base_offset_per_mip.get(level)?;
        if v2_addresses.is_empty() || v2_addresses.len() != v2_offsets.len() {
            return None;
        }
        // Upper bound of v_address in sorted v2_addresses, minus 1
        let ub = v2_addresses.partition_point(|&a| a <= v_address);
        if ub == 0 {
            return None;
        }
        let run_idx = ub - 1;
        let run_off = v2_offsets[run_idx];
        if run_off == u32::MAX {
            return None;
        }
        let tile_idx = run_off.checked_add(v_address.checked_sub(v2_addresses[run_idx])?)?;
        let tile_stride = *tile_data_offset_per_layer.last()?;
        let layer_off = if layer_index == 0 {
            0
        } else {
            *tile_data_offset_per_layer.get((layer_index - 1) as usize)?
        };
        base_offset
            .checked_add(tile_idx.checked_mul(tile_stride)?)?
            .checked_add(layer_off)
    }
}

fn pixel_format_block_layout(format: PixelFormatKind) -> Option<(u32, usize)> {
    match format {
        PixelFormatKind::Bc1 | PixelFormatKind::Bc4 => Some((4, 8)),
        PixelFormatKind::Bc2 | PixelFormatKind::Bc3 | PixelFormatKind::Bc5 | PixelFormatKind::Bc7 => Some((4, 16)),
        PixelFormatKind::Bgra8 | PixelFormatKind::Rgba8 => Some((1, 4)),
        PixelFormatKind::G8 => Some((1, 1)),
        PixelFormatKind::G16 => Some((1, 2)),
    }
}

/// Reads header metadata and per-layer pixel formats from a UE5 `FVirtualTextureBuiltData`.
pub fn read_virtual_texture_info(reader: &impl MemoryReader, exe_base: u64, vt_ptr: u64) -> Option<VirtualTextureInfo> {
    if !is_valid_user_range(vt_ptr, 0x128) {
        return None;
    }
    let num_layers = reader.read_u32_le(vt_ptr + VT_NUM_LAYERS)?;
    let num_mips = reader.read_u32_le(vt_ptr + VT_NUM_MIPS)?;
    let width = reader.read_u32_le(vt_ptr + VT_WIDTH)?;
    let height = reader.read_u32_le(vt_ptr + VT_HEIGHT)?;
    let w_blocks = reader
        .read_u32_le(vt_ptr + VT_WIDTH_IN_BLOCKS)
        .filter(|&b| (1..=16).contains(&b))
        .unwrap_or(1);
    let h_blocks = reader
        .read_u32_le(vt_ptr + VT_HEIGHT_IN_BLOCKS)
        .filter(|&b| (1..=16).contains(&b))
        .unwrap_or(1);
    let tile_size = reader.read_u32_le(vt_ptr + VT_TILE_SIZE)?;
    let tile_border = reader.read_u32_le(vt_ptr + VT_TILE_BORDER_SIZE)?;

    if !(1..=8).contains(&num_layers)
        || !(1..=16).contains(&num_mips)
        || width == 0
        || height == 0
        || width > 65536
        || height > 65536
        || tile_size == 0
        || tile_size > 1024
        || tile_border > 32
    {
        return None;
    }

    let mut layer_formats = [None; 8];
    for l in 0..(num_layers as usize) {
        if let Some(fmt_id) = reader.read_u8(vt_ptr + VT_LAYER_TYPES + l as u64) {
            layer_formats[l] = resolve_pixel_format(reader, exe_base, u32::from(fmt_id));
        }
    }

    Some(VirtualTextureInfo {
        num_layers,
        num_mips,
        width,
        height,
        block_width: (width / w_blocks).max(1),
        block_height: (height / h_blocks).max(1),
        tile_size,
        tile_border,
        layer_formats,
    })
}

/// Inspects whether a `UTexture2D*` is backed by a UE5 Virtual Texture and returns its metadata.
pub fn read_texture2d_vt_info(reader: &impl MemoryReader, exe_base: u64, tex_ptr: u64) -> Option<VirtualTextureInfo> {
    if !is_valid_user_range(tex_ptr, 0x168) {
        return None;
    }
    let platform = reader.read_u64(tex_ptr + TEX2D_PLATFORM_DATA)?;
    if !is_valid_user_range(platform, 0x38) {
        return None;
    }
    let vt_ptr = reader.read_u64(platform + PLATFORM_DATA_VT_DATA).unwrap_or(0);
    if vt_ptr == 0 {
        return None;
    }
    read_virtual_texture_info(reader, exe_base, vt_ptr)
}

/// Fills missing tile slots in a partially-resident high-res VT mip using block/pixel replication
/// from a complete coarser mip of the same format (zero black holes, zero gutter bleed).
fn fill_missing_vt_tiles_from_coarse(
    high: &mut TextureMipData,
    tile_size: u32,
    tiles_x: u32,
    tiles_y: u32,
    present: &[bool],
    coarse: &TextureMipData,
) {
    if high.format != coarse.format || coarse.width == 0 || coarse.height == 0 {
        return;
    }
    let Some((block_dim, block_bytes)) = pixel_format_block_layout(high.format) else {
        return;
    };
    let hi_bx = (high.width / block_dim) as usize;
    let hi_by = (high.height / block_dim) as usize;
    let lo_bx = (coarse.width / block_dim) as usize;
    let lo_by = (coarse.height / block_dim) as usize;
    if hi_bx == 0 || hi_by == 0 || lo_bx == 0 || lo_by == 0 {
        return;
    }
    let hi_row = hi_bx * block_bytes;
    let lo_row = lo_bx * block_bytes;
    if high.bytes.len() < hi_by * hi_row || coarse.bytes.len() < lo_by * lo_row {
        return;
    }
    for ty in 0..tiles_y {
        for tx in 0..tiles_x {
            let tidx = (ty * tiles_x + tx) as usize;
            if present.get(tidx).copied().unwrap_or(true) {
                continue;
            }
            let copy_w = (high.width - tx * tile_size).min(tile_size);
            let copy_h = (high.height - ty * tile_size).min(tile_size);
            let bx0 = ((tx * tile_size) / block_dim) as usize;
            let by0 = ((ty * tile_size) / block_dim) as usize;
            let cbx = (copy_w / block_dim) as usize;
            let cby = (copy_h / block_dim) as usize;
            for dy in 0..cby {
                let hy = by0 + dy;
                let ly = (hy * lo_by / hi_by).min(lo_by - 1);
                for dx in 0..cbx {
                    let hx = bx0 + dx;
                    let lx = (hx * lo_bx / hi_bx).min(lo_bx - 1);
                    let src = ly * lo_row + lx * block_bytes;
                    let dst = hy * hi_row + hx * block_bytes;
                    high.bytes[dst..dst + block_bytes].copy_from_slice(&coarse.bytes[src..src + block_bytes]);
                }
            }
        }
    }
}

/// Decodes an arbitrary layer (`0` = albedo, `1` = normal, `2` = ORM, etc.) of a UE5 Virtual Texture
/// (`FVirtualTextureBuiltData` at `FTexturePlatformData + 0x28`), selecting the highest crisp
/// resident mip up to `max_dim` (e.g. `512` or `1024`), stitching Morton-ordered tiles with exact
/// tile-gutter stripping (native block-aligned fast path + pixel-crop fallback for unaligned borders),
/// and compositing sparse partial high-res mips cleanly from coarser complete mips.
pub fn read_virtual_texture_layer_mip(
    reader: &impl MemoryReader,
    exe_base: u64,
    vt_ptr: u64,
    layer_index: u32,
    max_dim: u32,
) -> Option<TextureMipData> {
    let info = read_virtual_texture_info(reader, exe_base, vt_ptr)?;
    if layer_index >= info.num_layers || layer_index >= 8 {
        return None;
    }
    let format = info.layer_formats[layer_index as usize]?;
    let (block_dim, block_bytes) = pixel_format_block_layout(format)?;
    let padded_tile = info.tile_size.checked_add(info.tile_border.checked_mul(2)?)?;
    if padded_tile == 0 {
        return None;
    }
    // Block-aligned gutter stripping preserves native BC1/BC2/BC3/BC5/BC7 blocks losslessly;
    // unaligned borders on BC formats fall back to per-tile RGBA8 decode + exact pixel crop.
    let block_aligned_gutter =
        info.tile_size % block_dim == 0 && info.tile_border % block_dim == 0 && padded_tile % block_dim == 0;
    if !block_aligned_gutter && padded_tile % block_dim != 0 {
        return None;
    }

    let chunks_hdr = reader.read_tarray_header(vt_ptr + VT_CHUNKS)?;
    if !(1..=64).contains(&chunks_hdr.num) {
        return None;
    }
    let chunk_index_per_mip = read_u32_tarray(reader, vt_ptr + VT_CHUNK_INDEX_PER_MIP, 32)?;
    let tile_offset_in_chunk = read_u32_tarray(reader, vt_ptr + VT_TILE_OFFSET_IN_CHUNK, 1 << 18).unwrap_or_default();
    let tile_index_per_mip = if !tile_offset_in_chunk.is_empty() {
        read_u32_tarray(reader, vt_ptr + VT_TILE_INDEX_PER_MIP, 32)?
    } else {
        Vec::new()
    };
    let tile_index_per_chunk = if !tile_offset_in_chunk.is_empty() {
        read_u32_tarray(reader, vt_ptr + VT_TILE_INDEX_PER_CHUNK, 128)?
    } else {
        Vec::new()
    };
    let base_offset_per_mip = if tile_offset_in_chunk.is_empty() {
        read_u32_tarray(reader, vt_ptr + VT_BASE_OFFSET_PER_MIP, 32)?
    } else {
        Vec::new()
    };
    let tile_data_offset_per_layer = if tile_offset_in_chunk.is_empty() {
        read_u32_tarray(reader, vt_ptr + VT_TILE_DATA_OFFSET_PER_LAYER, 16)?
    } else {
        Vec::new()
    };
    let tile_offset_data_hdr = if tile_offset_in_chunk.is_empty() {
        reader.read_tarray_header(vt_ptr + VT_TILE_OFFSET_DATA)?
    } else {
        TArrayHeader::default()
    };

    let tile_blocks = (padded_tile / block_dim) as usize;
    let src_row_bytes = tile_blocks * block_bytes;
    let one_tile_bytes = tile_blocks * src_row_bytes;
    let border_blocks = (info.tile_border / block_dim) as usize;

    struct PartialMip {
        mip: TextureMipData,
        tiles_x: u32,
        tiles_y: u32,
        present: Vec<bool>,
        valid_tiles: u32,
        total_tiles: u32,
    }
    let mut best_partial: Option<PartialMip> = None;

    // Walk mips from highest-res <= max_dim downward so we pick the crispest resident mip.
    for v_level in 0..info.num_mips {
        let mip_w = (info.block_width >> v_level).max(1);
        let mip_h = (info.block_height >> v_level).max(1);
        if mip_w > max_dim || mip_h > max_dim {
            continue;
        }
        if block_aligned_gutter
            && (mip_w < block_dim || mip_h < block_dim || mip_w % block_dim != 0 || mip_h % block_dim != 0)
        {
            continue;
        }
        let Some(&chunk_idx) = chunk_index_per_mip.get(v_level as usize) else {
            continue;
        };
        if chunk_idx >= chunks_hdr.num {
            continue;
        }
        let chunk_addr = chunks_hdr.data + u64::from(chunk_idx) * VT_CHUNK_STRIDE;
        if !is_valid_user_range(chunk_addr, VT_CHUNK_STRIDE as usize) {
            continue;
        }
        let Some(chunk_size_in_bytes) = reader.read_u32_le(chunk_addr + VT_CHUNK_SIZE_IN_BYTES) else {
            continue;
        };
        let codec = reader
            .read_u8(chunk_addr + VT_CHUNK_CODEC_TYPE + u64::from(layer_index))
            .unwrap_or(4);

        // Handle solid-color VT codecs (0=Black, 1=OpaqueBlack, 2=White, 3=Flat).
        if codec <= 3 {
            let linear_layer = layer_index > 0 || format == PixelFormatKind::Bc5 || format == PixelFormatKind::Bc4;
            let rgba: [u8; 4] = match codec {
                0 => [0, 0, 0, 0],
                1 => [0, 0, 0, 255],
                2 => [255, 255, 255, 255],
                _ => {
                    let mut raw = [0u8; 16];
                    if reader.read_bytes(
                        vt_ptr + VT_LAYER_FALLBACK_COLORS + u64::from(layer_index) * 16,
                        &mut raw,
                    ) {
                        let f = |i: usize| f32::from_le_bytes(raw[i * 4..i * 4 + 4].try_into().unwrap());
                        let conv = |lin: f32| -> u8 {
                            let c = lin.clamp(0.0, 1.0);
                            let v = if linear_layer { c } else { c.powf(1.0 / 2.2) };
                            (v * 255.0).round() as u8
                        };
                        [
                            conv(f(0)),
                            conv(f(1)),
                            conv(f(2)),
                            (f(3).clamp(0.0, 1.0) * 255.0).round() as u8,
                        ]
                    } else if format == PixelFormatKind::Bc5 {
                        [128, 128, 255, 255]
                    } else {
                        [128, 128, 128, 255]
                    }
                }
            };
            return Some(TextureMipData {
                width: 4,
                height: 4,
                format: PixelFormatKind::Rgba8,
                bytes: rgba.repeat(16),
            });
        }
        // Only RawGPU (4) is stitched directly as GPU BC/RGBA blocks.
        if codec != 4 {
            continue;
        }
        // Allow up to 32 MB VT chunks so high-res 512x512 / 1024x1024 multi-layer chunks are never skipped!
        let Some(chunk_bytes) = read_bulk_data_bytes(reader, exe_base, chunk_addr, 32 * 1024 * 1024) else {
            continue;
        };

        let (v2_addresses, v2_offsets) = if tile_offset_in_chunk.is_empty() {
            if v_level >= tile_offset_data_hdr.num {
                continue;
            }
            let tod = tile_offset_data_hdr.data + u64::from(v_level) * VT_TILE_OFFSET_DATA_STRIDE;
            let Some(addrs) = read_u32_tarray(reader, tod + VT_TILE_OFFSET_ADDRESSES, 1 << 16) else {
                continue;
            };
            let Some(offs) = read_u32_tarray(reader, tod + VT_TILE_OFFSET_OFFSETS, 1 << 16) else {
                continue;
            };
            (addrs, offs)
        } else {
            (Vec::new(), Vec::new())
        };

        let tiles_x = mip_w.div_ceil(info.tile_size);
        let tiles_y = mip_h.div_ceil(info.tile_size);
        let total_tiles = tiles_x.saturating_mul(tiles_y);
        let mut present = vec![false; total_tiles as usize];
        let mut valid_tiles = 0u32;

        let out_mip = if block_aligned_gutter {
            let dst_blocks_x = (mip_w / block_dim) as usize;
            let dst_blocks_y = (mip_h / block_dim) as usize;
            let dst_row_bytes = dst_blocks_x * block_bytes;
            let mut out_bytes = vec![0u8; dst_blocks_y * dst_row_bytes];

            for ty in 0..tiles_y {
                for tx in 0..tiles_x {
                    let v_addr = morton_encode_2d(tx, ty);
                    let Some(tile_off) = vt_get_tile_offset(
                        info.num_layers,
                        v_level,
                        v_addr,
                        layer_index,
                        chunk_size_in_bytes,
                        &tile_offset_in_chunk,
                        &tile_index_per_mip,
                        &tile_index_per_chunk,
                        &chunk_index_per_mip,
                        &base_offset_per_mip,
                        &tile_data_offset_per_layer,
                        &v2_addresses,
                        &v2_offsets,
                    ) else {
                        continue;
                    };
                    let tile_off = tile_off as usize;
                    if tile_off.saturating_add(one_tile_bytes) > chunk_bytes.len() {
                        continue;
                    }
                    let copy_w = (mip_w - tx * info.tile_size).min(info.tile_size);
                    let copy_h = (mip_h - ty * info.tile_size).min(info.tile_size);
                    let copy_bx = (copy_w / block_dim) as usize;
                    let copy_by = (copy_h / block_dim) as usize;
                    let copy_row_bytes = copy_bx * block_bytes;
                    let dst_bx0 = ((tx * info.tile_size) / block_dim) as usize;
                    let dst_by0 = ((ty * info.tile_size) / block_dim) as usize;

                    for by in 0..copy_by {
                        let src_off = tile_off + (border_blocks + by) * src_row_bytes + border_blocks * block_bytes;
                        let dst_off = (dst_by0 + by) * dst_row_bytes + dst_bx0 * block_bytes;
                        out_bytes[dst_off..dst_off + copy_row_bytes]
                            .copy_from_slice(&chunk_bytes[src_off..src_off + copy_row_bytes]);
                    }
                    present[(ty * tiles_x + tx) as usize] = true;
                    valid_tiles += 1;
                }
            }
            TextureMipData {
                width: mip_w,
                height: mip_h,
                format,
                bytes: out_bytes,
            }
        } else {
            // Unaligned border pixel-crop fallback: decode each padded tile to RGBA8, crop exact tile_border pixels!
            let dst_row_bytes = (mip_w as usize) * 4;
            let mut out_bytes = vec![0u8; (mip_h as usize) * dst_row_bytes];
            let pad_stride = (padded_tile as usize) * 4;
            let b_px = info.tile_border as usize;

            for ty in 0..tiles_y {
                for tx in 0..tiles_x {
                    let v_addr = morton_encode_2d(tx, ty);
                    let Some(tile_off) = vt_get_tile_offset(
                        info.num_layers,
                        v_level,
                        v_addr,
                        layer_index,
                        chunk_size_in_bytes,
                        &tile_offset_in_chunk,
                        &tile_index_per_mip,
                        &tile_index_per_chunk,
                        &chunk_index_per_mip,
                        &base_offset_per_mip,
                        &tile_data_offset_per_layer,
                        &v2_addresses,
                        &v2_offsets,
                    ) else {
                        continue;
                    };
                    let tile_off = tile_off as usize;
                    if tile_off.saturating_add(one_tile_bytes) > chunk_bytes.len() {
                        continue;
                    }
                    let tile_mip = TextureMipData {
                        width: padded_tile,
                        height: padded_tile,
                        format,
                        bytes: chunk_bytes[tile_off..tile_off + one_tile_bytes].to_vec(),
                    };
                    let Some(rgba) = decode_mip_to_rgba8(&tile_mip) else {
                        continue;
                    };
                    let copy_w = (mip_w - tx * info.tile_size).min(info.tile_size) as usize;
                    let copy_h = (mip_h - ty * info.tile_size).min(info.tile_size) as usize;
                    let dst_x0 = (tx * info.tile_size) as usize;
                    let dst_y0 = (ty * info.tile_size) as usize;
                    for py in 0..copy_h {
                        let src_off = (b_px + py) * pad_stride + b_px * 4;
                        let dst_off = (dst_y0 + py) * dst_row_bytes + dst_x0 * 4;
                        out_bytes[dst_off..dst_off + copy_w * 4].copy_from_slice(&rgba[src_off..src_off + copy_w * 4]);
                    }
                    present[(ty * tiles_x + tx) as usize] = true;
                    valid_tiles += 1;
                }
            }
            TextureMipData {
                width: mip_w,
                height: mip_h,
                format: PixelFormatKind::Rgba8,
                bytes: out_bytes,
            }
        };

        if valid_tiles == 0 {
            continue;
        }
        if valid_tiles == total_tiles {
            // If we already decoded a higher-res mip with >=50% resident tiles, composite its missing tiles
            // from this complete coarser mip so we keep maximum crispness with zero black holes!
            if let Some(mut hi) = best_partial.take() {
                if hi.valid_tiles * 2 >= hi.total_tiles && hi.mip.format == out_mip.format {
                    fill_missing_vt_tiles_from_coarse(
                        &mut hi.mip,
                        info.tile_size,
                        hi.tiles_x,
                        hi.tiles_y,
                        &hi.present,
                        &out_mip,
                    );
                    return Some(hi.mip);
                }
            }
            return Some(out_mip);
        }
        if best_partial.is_none() {
            best_partial = Some(PartialMip {
                mip: out_mip,
                tiles_x,
                tiles_y,
                present,
                valid_tiles,
                total_tiles,
            });
        }
    }
    best_partial.map(|p| p.mip)
}

/// Decodes layer 0 (albedo) of a UE5 Virtual Texture (`FVirtualTextureBuiltData` at
/// `FTexturePlatformData + 0x28`), stitching border-cropped Morton-ordered tiles into a
/// contiguous BC1/BC2/BC3/BC5/BC7/RGBA8/BGRA8 mip up to `max_dim`.
pub fn read_virtual_texture_mip(
    reader: &impl MemoryReader,
    exe_base: u64,
    vt_ptr: u64,
    max_dim: u32,
) -> Option<TextureMipData> {
    read_virtual_texture_layer_mip(reader, exe_base, vt_ptr, 0, max_dim)
}

/// Reads the highest-resolution mip (up to `max_dim`) from a `UTexture2D*` for a specific
/// Virtual Texture layer (`layer_index = 0` also falls back to standard non-VT mip chains).
/// Returns `(mip_data, was_virtual_texture)`.
pub fn read_texture2d_mip_layer_ex(
    reader: &impl MemoryReader,
    exe_base: u64,
    tex_ptr: u64,
    layer_index: u32,
    max_dim: u32,
) -> Option<(TextureMipData, bool)> {
    if !is_valid_user_range(tex_ptr, 0x168) {
        return None;
    }
    let platform = reader.read_u64(tex_ptr + TEX2D_PLATFORM_DATA)?;
    if !is_valid_user_range(platform, 0x38) {
        return None;
    }

    // Check Virtual Texture path first when VTData != 0.
    let vt_ptr = reader.read_u64(platform + PLATFORM_DATA_VT_DATA).unwrap_or(0);
    if vt_ptr != 0 {
        if let Some(vt_mip) = read_virtual_texture_layer_mip(reader, exe_base, vt_ptr, layer_index, max_dim) {
            return Some((vt_mip, true));
        }
    }
    if layer_index > 0 {
        return None;
    }

    // Standard mip chain path.
    // EPixelFormat at FTexturePlatformData + 0x0C is a 1-byte uint8 enum (upper 3 bytes are uninitialized padding!).
    let fmt_id = u32::from(reader.read_u8(platform + PLATFORM_DATA_PIXEL_FORMAT)?);
    let format = resolve_pixel_format(reader, exe_base, fmt_id)?;
    let mips = reader.read_tarray_header(platform + PLATFORM_DATA_MIPS)?;
    if !(1..=16).contains(&mips.num) {
        return None;
    }

    let is_bc = matches!(
        format,
        PixelFormatKind::Bc1
            | PixelFormatKind::Bc2
            | PixelFormatKind::Bc3
            | PixelFormatKind::Bc4
            | PixelFormatKind::Bc5
            | PixelFormatKind::Bc7
    );

    let mut fallback_mip: Option<(u32, u32, u64, usize)> = None;
    for i in 0..mips.num {
        let Some(mip) = reader
            .read_u64(mips.data + u64::from(i) * 8)
            .filter(|&p| is_valid_user_range(p, 0x50))
        else {
            continue;
        };
        let width = u32::from(reader.read_u16_le(mip + MIP_SIZE_X)?);
        let height = u32::from(reader.read_u16_le(mip + MIP_SIZE_Y)?);
        if width == 0 || height == 0 || width > 4096 || height > 4096 {
            continue;
        }
        if is_bc && (width < 4 || height < 4 || width % 4 != 0 || height % 4 != 0) {
            continue;
        }
        let expected = expected_mip_bytes(width, height, format);
        if width <= max_dim && height <= max_dim {
            if let Some(mut bytes) = read_bulk_data_bytes(reader, exe_base, mip, 16 * 1024 * 1024) {
                if bytes.len() >= expected {
                    bytes.truncate(expected);
                    return Some((
                        TextureMipData {
                            width,
                            height,
                            format,
                            bytes,
                        },
                        false,
                    ));
                }
            }
        } else if fallback_mip.is_none() {
            fallback_mip = Some((width, height, mip, expected));
        }
    }
    if let Some((width, height, mip, expected)) = fallback_mip {
        if let Some(mut bytes) = read_bulk_data_bytes(reader, exe_base, mip, 16 * 1024 * 1024) {
            if bytes.len() >= expected {
                bytes.truncate(expected);
                return Some((
                    TextureMipData {
                        width,
                        height,
                        format,
                        bytes,
                    },
                    false,
                ));
            }
        }
    }
    None
}

/// Reads the highest-resolution mip (up to `max_dim`) from a `UTexture2D*`, supporting
/// both standard mip chains (`Mips` inline RAM + `FBulkDataBase::GetCopy` IoStore fallback)
/// and UE5 Virtual Textures (`FVirtualTextureBuiltData` at `platform + 0x28`).
/// Returns `(mip_data, was_virtual_texture)`.
pub fn read_texture2d_mip_ex(
    reader: &impl MemoryReader,
    exe_base: u64,
    tex_ptr: u64,
    max_dim: u32,
) -> Option<(TextureMipData, bool)> {
    read_texture2d_mip_layer_ex(reader, exe_base, tex_ptr, 0, max_dim)
}

/// Reads the highest-resolution mip (up to `max_dim`) from a `UTexture2D*`.
pub fn read_texture2d_mip(
    reader: &impl MemoryReader,
    exe_base: u64,
    tex_ptr: u64,
    max_dim: u32,
) -> Option<TextureMipData> {
    read_texture2d_mip_ex(reader, exe_base, tex_ptr, max_dim).map(|(m, _)| m)
}

/// Diagnostic summary of a `UTexture2D*`'s `PlatformData`, pixel format, VTData, and mip bulk data.
pub fn diagnose_texture2d(reader: &impl MemoryReader, exe_base: u64, tex_ptr: u64) -> String {
    let name = read_object_name(reader, exe_base, tex_ptr).unwrap_or_else(|| "?".into());
    let Some(platform) = reader.read_u64(tex_ptr + TEX2D_PLATFORM_DATA) else {
        return format!("{name}: unreadable platform ptr");
    };
    if !is_valid_user_range(platform, 0x38) {
        return format!("{name}: platform={platform:#x} invalid");
    }
    let sx = reader.read_i32(platform).unwrap_or(-1);
    let sy = reader.read_i32(platform + 4).unwrap_or(-1);
    let packed = reader.read_u32_le(platform + 8).unwrap_or(0);
    let fmt_id = u32::from(reader.read_u8(platform + PLATFORM_DATA_PIXEL_FORMAT).unwrap_or(0));
    let fmt_name = if exe_base != 0 && fmt_id < 128 {
        reader
            .read_u64(exe_base + u64::from(globals::GPIXEL_FORMATS_RVA) + u64::from(fmt_id) * 0x30)
            .and_then(|p| read_utf16_zstring(reader, p, 32))
            .unwrap_or_else(|| format!("id={fmt_id}"))
    } else {
        format!("id={fmt_id}")
    };
    let vt = reader.read_u64(platform + 0x28).unwrap_or(0);
    let cpu_copy = reader.read_u64(platform + 0x30).unwrap_or(0);
    let mips_hdr = reader.read_tarray_header(platform + PLATFORM_DATA_MIPS);
    let mut mip_info = String::new();
    if let Some(m) = mips_hdr {
        for idx in [0u32, m.num.saturating_sub(1)] {
            if idx < m.num {
                if let Some(mip) = reader.read_u64(m.data + u64::from(idx) * 8) {
                    let mw = reader.read_u16_le(mip + MIP_SIZE_X).unwrap_or(0);
                    let mh = reader.read_u16_le(mip + MIP_SIZE_Y).unwrap_or(0);
                    let raw_ptr = reader.read_u64(mip + MIP_BULK_DATA).unwrap_or(0);
                    let flags = reader.read_u32_le(mip + MIP_BULK_FLAGS).unwrap_or(0);
                    let mut s5 = [0u8; 5];
                    let _ = reader.read_bytes(mip + MIP_BULK_SIZE_5B, &mut s5);
                    let sz = u64::from(s5[0])
                        | (u64::from(s5[1]) << 8)
                        | (u64::from(s5[2]) << 16)
                        | (u64::from(s5[3]) << 24)
                        | (u64::from(s5[4]) << 32);
                    mip_info.push_str(&format!(
                        " mip[{idx}]={mw}x{mh}(ptr={raw_ptr:#x},sz={sz},fl={flags:#x})"
                    ));
                }
            }
        }
    }
    let mut vt_info = String::new();
    if vt != 0 && is_valid_user_range(vt, 0x128) {
        let nl = reader.read_u32_le(vt + VT_NUM_LAYERS).unwrap_or(0);
        let nm = reader.read_u32_le(vt + VT_NUM_MIPS).unwrap_or(0);
        let ts = reader.read_u32_le(vt + VT_TILE_SIZE).unwrap_or(0);
        let tb = reader.read_u32_le(vt + VT_TILE_BORDER_SIZE).unwrap_or(0);
        let l0 = reader.read_u8(vt + VT_LAYER_TYPES).unwrap_or(0);
        let chunks = reader.read_tarray_header(vt + VT_CHUNKS);
        let v1_len = reader
            .read_tarray_header(vt + VT_TILE_OFFSET_IN_CHUNK)
            .map(|h| h.num)
            .unwrap_or(0);
        let mut c0_info = String::new();
        if let Some(ch) = chunks {
            if ch.num > 0 && is_valid_user_range(ch.data, VT_CHUNK_STRIDE as usize) {
                let csz = reader.read_u32_le(ch.data + VT_CHUNK_SIZE_IN_BYTES).unwrap_or(0);
                let codec = reader.read_u8(ch.data + VT_CHUNK_CODEC_TYPE).unwrap_or(255);
                let bfl = reader.read_u32_le(ch.data + MIP_BULK_FLAGS).unwrap_or(0);
                let bptr = reader.read_u64(ch.data + MIP_BULK_DATA).unwrap_or(0);
                c0_info = format!(" c0(sz={csz},codec={codec},fl={bfl:#x},ptr={bptr:#x})");
            }
        }
        vt_info = format!(
            " VT[L={nl} M={nm} tile={ts}+{tb} fmt0={l0} chunks={} v1={v1_len}{c0_info}]",
            chunks.map(|c| c.num).unwrap_or(0)
        );
    }
    format!(
        "{name}: {sx}x{sy} fmt={fmt_name} packed={packed:#x} mips={} vt={vt:#x} cpu={cpu_copy:#x}{mip_info}{vt_info}",
        mips_hdr.map(|m| m.num).unwrap_or(0)
    )
}

// ============================================================================
// Pure-Rust CPU Block Decoders (BC1 / BC3 / BC4 / BC5 / BC7) & PBR Analyzers
// ============================================================================

#[inline]
fn rgb565_to_rgb8(c: u16) -> [u8; 3] {
    let r5 = ((c >> 11) & 0x1F) as u8;
    let g6 = ((c >> 5) & 0x3F) as u8;
    let b5 = (c & 0x1F) as u8;
    [(r5 << 3) | (r5 >> 2), (g6 << 2) | (g6 >> 4), (b5 << 3) | (b5 >> 2)]
}

/// Decodes a single 4x4 BC1 (DXT1) 8-byte block into 16 RGBA8 pixels (row-major).
/// Supports both 4-color opaque mode (`c0 > c1`) and 3-color + 1-bit punch-through alpha (`c0 <= c1`).
pub fn decode_bc1_block(block: &[u8; 8]) -> [[u8; 4]; 16] {
    decode_bc1_block_mode(block, false)
}

#[inline]
fn decode_bc1_block_mode(block: &[u8; 8], force_four_color: bool) -> [[u8; 4]; 16] {
    let c0_raw = u16::from_le_bytes([block[0], block[1]]);
    let c1_raw = u16::from_le_bytes([block[2], block[3]]);
    let c0 = rgb565_to_rgb8(c0_raw);
    let c1 = rgb565_to_rgb8(c1_raw);
    let palette: [[u8; 4]; 4] = if force_four_color || c0_raw > c1_raw {
        let lerp = |a: u8, b: u8, wa: u16, wb: u16| -> u8 { ((u16::from(a) * wa + u16::from(b) * wb + 1) / 3) as u8 };
        [
            [c0[0], c0[1], c0[2], 255],
            [c1[0], c1[1], c1[2], 255],
            [
                lerp(c0[0], c1[0], 2, 1),
                lerp(c0[1], c1[1], 2, 1),
                lerp(c0[2], c1[2], 2, 1),
                255,
            ],
            [
                lerp(c0[0], c1[0], 1, 2),
                lerp(c0[1], c1[1], 1, 2),
                lerp(c0[2], c1[2], 1, 2),
                255,
            ],
        ]
    } else {
        let mid = |a: u8, b: u8| -> u8 { ((u16::from(a) + u16::from(b)) / 2) as u8 };
        [
            [c0[0], c0[1], c0[2], 255],
            [c1[0], c1[1], c1[2], 255],
            [mid(c0[0], c1[0]), mid(c0[1], c1[1]), mid(c0[2], c1[2]), 255],
            [0, 0, 0, 0],
        ]
    };
    let bits = u32::from_le_bytes([block[4], block[5], block[6], block[7]]);
    std::array::from_fn(|i| palette[((bits >> (i * 2)) & 0x3) as usize])
}

/// Decodes a single 8-byte BC4 / BC3-alpha / BC5-channel block into 16 u8 values (row-major).
pub fn decode_bc4_channel(block: &[u8; 8]) -> [u8; 16] {
    let a0 = block[0];
    let a1 = block[1];
    let mut lut = [0u8; 8];
    lut[0] = a0;
    lut[1] = a1;
    if a0 > a1 {
        for i in 1..7u16 {
            lut[(i + 1) as usize] = (((7 - i) * u16::from(a0) + i * u16::from(a1) + 3) / 7) as u8;
        }
    } else {
        for i in 1..5u16 {
            lut[(i + 1) as usize] = (((5 - i) * u16::from(a0) + i * u16::from(a1) + 2) / 5) as u8;
        }
        lut[6] = 0;
        lut[7] = 255;
    }
    let idx_bits = u64::from(block[2])
        | (u64::from(block[3]) << 8)
        | (u64::from(block[4]) << 16)
        | (u64::from(block[5]) << 24)
        | (u64::from(block[6]) << 32)
        | (u64::from(block[7]) << 40);
    std::array::from_fn(|i| lut[((idx_bits >> (i * 3)) & 0x7) as usize])
}

/// Decodes a single 4x4 BC3 (DXT5) 16-byte block into 16 RGBA8 pixels (row-major).
pub fn decode_bc3_block(block: &[u8; 16]) -> [[u8; 4]; 16] {
    let alpha = decode_bc4_channel(block[0..8].try_into().unwrap());
    let mut rgb = decode_bc1_block_mode(block[8..16].try_into().unwrap(), true);
    for i in 0..16 {
        rgb[i][3] = alpha[i];
    }
    rgb
}

/// Decodes a single 4x4 BC5 (ATI2 / UE5 `TC_Normalmap`) 16-byte block into 16 `[x, y]` UNORM8 pairs.
pub fn decode_bc5_block(block: &[u8; 16]) -> [[u8; 2]; 16] {
    let rx = decode_bc4_channel(block[0..8].try_into().unwrap());
    let gy = decode_bc4_channel(block[8..16].try_into().unwrap());
    std::array::from_fn(|i| [rx[i], gy[i]])
}

/// Unpacks a single 4x4 BC5 normal-map block into 16 unit tangent-space normals `[nx, ny, nz]`
/// (`nx, ny in [-1, 1]`, `nz = sqrt(max(0, 1 - nx^2 - ny^2))`).
pub fn unpack_bc5_normal_block(block: &[u8; 16]) -> [[f32; 3]; 16] {
    let xy = decode_bc5_block(block);
    std::array::from_fn(|i| {
        let nx = (f32::from(xy[i][0]) / 255.0) * 2.0 - 1.0;
        let ny = (f32::from(xy[i][1]) / 255.0) * 2.0 - 1.0;
        let nz = (1.0 - nx * nx - ny * ny).max(0.0).sqrt();
        [nx, ny, nz]
    })
}

/// Decodes a full BC5 normal map (`width x height`) into packed tangent-space `RGBA8`
/// (`R = nx`, `G = ny`, `B = reconstructed nz`, `A = 255`).
pub fn decode_bc5_normals_rgba8(width: u32, height: u32, bytes: &[u8]) -> Option<Vec<u8>> {
    if width == 0 || height == 0 {
        return None;
    }
    let bw = width.div_ceil(4) as usize;
    let bh = height.div_ceil(4) as usize;
    if bytes.len() < bw * bh * 16 {
        return None;
    }
    let w = width as usize;
    let h = height as usize;
    let mut out = vec![0u8; w * h * 4];
    for by in 0..bh {
        for bx in 0..bw {
            let off = (by * bw + bx) * 16;
            let blk: &[u8; 16] = bytes[off..off + 16].try_into().ok()?;
            let xy = decode_bc5_block(blk);
            for py in 0..4usize {
                let y = by * 4 + py;
                if y >= h {
                    continue;
                }
                for px in 0..4usize {
                    let x = bx * 4 + px;
                    if x >= w {
                        continue;
                    }
                    let [rx, gy] = xy[py * 4 + px];
                    let nx = (f32::from(rx) / 255.0) * 2.0 - 1.0;
                    let ny = (f32::from(gy) / 255.0) * 2.0 - 1.0;
                    let nz = (1.0 - nx * nx - ny * ny).max(0.0).sqrt();
                    let bz = ((nz * 0.5 + 0.5) * 255.0).round().clamp(0.0, 255.0) as u8;
                    let dst = (y * w + x) * 4;
                    out[dst] = rx;
                    out[dst + 1] = gy;
                    out[dst + 2] = bz;
                    out[dst + 3] = 255;
                }
            }
        }
    }
    Some(out)
}

// --- Exact Khronos ARB_texture_compression_bptc / DirectX 11 BC7 8-Mode Decoder ---

const fn pack_bc7_p2(cells: [u8; 16]) -> u16 {
    let mut out = 0u16;
    let mut i = 0;
    while i < 16 {
        out |= ((cells[i] & 1) as u16) << i;
        i += 1;
    }
    out
}

const fn pack_bc7_p3(cells: [u8; 16]) -> u32 {
    let mut out = 0u32;
    let mut i = 0;
    while i < 16 {
        out |= ((cells[i] & 3) as u32) << (i * 2);
        i += 1;
    }
    out
}

/// Official Khronos `ARB_texture_compression_bptc` Table.P2 (64 two-subset 4x4 partitions).
pub(super) const BC7_PART2: [u16; 64] = [
    pack_bc7_p2([0, 0, 1, 1, 0, 0, 1, 1, 0, 0, 1, 1, 0, 0, 1, 1]),
    pack_bc7_p2([0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1]),
    pack_bc7_p2([0, 1, 1, 1, 0, 1, 1, 1, 0, 1, 1, 1, 0, 1, 1, 1]),
    pack_bc7_p2([0, 0, 0, 1, 0, 0, 1, 1, 0, 0, 1, 1, 0, 1, 1, 1]),
    pack_bc7_p2([0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 1, 1]),
    pack_bc7_p2([0, 0, 1, 1, 0, 1, 1, 1, 0, 1, 1, 1, 1, 1, 1, 1]),
    pack_bc7_p2([0, 0, 0, 1, 0, 0, 1, 1, 0, 1, 1, 1, 1, 1, 1, 1]),
    pack_bc7_p2([0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 1, 1, 0, 1, 1, 1]),
    pack_bc7_p2([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 1, 1]),
    pack_bc7_p2([0, 0, 1, 1, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1]),
    pack_bc7_p2([0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 1, 1, 1, 1, 1, 1]),
    pack_bc7_p2([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 1, 1]),
    pack_bc7_p2([0, 0, 0, 1, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1]),
    pack_bc7_p2([0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1]),
    pack_bc7_p2([0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1]),
    pack_bc7_p2([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1]),
    pack_bc7_p2([0, 0, 0, 0, 1, 0, 0, 0, 1, 1, 1, 0, 1, 1, 1, 1]),
    pack_bc7_p2([0, 1, 1, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0]),
    pack_bc7_p2([0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 1, 1, 0]),
    pack_bc7_p2([0, 1, 1, 1, 0, 0, 1, 1, 0, 0, 0, 1, 0, 0, 0, 0]),
    pack_bc7_p2([0, 0, 1, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0]),
    pack_bc7_p2([0, 0, 0, 0, 1, 0, 0, 0, 1, 1, 0, 0, 1, 1, 1, 0]),
    pack_bc7_p2([0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 1, 0, 0]),
    pack_bc7_p2([0, 1, 1, 1, 0, 0, 1, 1, 0, 0, 1, 1, 0, 0, 0, 1]),
    pack_bc7_p2([0, 0, 1, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0]),
    pack_bc7_p2([0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 1, 0, 0]),
    pack_bc7_p2([0, 1, 1, 0, 0, 1, 1, 0, 0, 1, 1, 0, 0, 1, 1, 0]),
    pack_bc7_p2([0, 0, 1, 1, 0, 1, 1, 0, 0, 1, 1, 0, 1, 1, 0, 0]),
    pack_bc7_p2([0, 0, 0, 1, 0, 1, 1, 1, 1, 1, 1, 0, 1, 0, 0, 0]),
    pack_bc7_p2([0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0]),
    pack_bc7_p2([0, 1, 1, 1, 0, 0, 0, 1, 1, 0, 0, 0, 1, 1, 1, 0]),
    pack_bc7_p2([0, 0, 1, 1, 1, 0, 0, 1, 1, 0, 0, 1, 1, 1, 0, 0]),
    pack_bc7_p2([0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1]),
    pack_bc7_p2([0, 0, 0, 0, 1, 1, 1, 1, 0, 0, 0, 0, 1, 1, 1, 1]),
    pack_bc7_p2([0, 1, 0, 1, 1, 0, 1, 0, 0, 1, 0, 1, 1, 0, 1, 0]),
    pack_bc7_p2([0, 0, 1, 1, 0, 0, 1, 1, 1, 1, 0, 0, 1, 1, 0, 0]),
    pack_bc7_p2([0, 0, 1, 1, 1, 1, 0, 0, 0, 0, 1, 1, 1, 1, 0, 0]),
    pack_bc7_p2([0, 1, 0, 1, 0, 1, 0, 1, 1, 0, 1, 0, 1, 0, 1, 0]),
    pack_bc7_p2([0, 1, 1, 0, 1, 0, 0, 1, 0, 1, 1, 0, 1, 0, 0, 1]),
    pack_bc7_p2([0, 1, 0, 1, 1, 0, 1, 0, 1, 0, 1, 0, 0, 1, 0, 1]),
    pack_bc7_p2([0, 1, 1, 1, 0, 0, 1, 1, 1, 1, 0, 0, 1, 1, 1, 0]),
    pack_bc7_p2([0, 0, 0, 1, 0, 0, 1, 1, 1, 1, 0, 0, 1, 0, 0, 0]),
    pack_bc7_p2([0, 0, 1, 1, 0, 0, 1, 0, 0, 1, 0, 0, 1, 1, 0, 0]),
    pack_bc7_p2([0, 0, 1, 1, 1, 0, 1, 1, 1, 1, 0, 1, 1, 1, 0, 0]),
    pack_bc7_p2([0, 1, 1, 0, 1, 0, 0, 1, 1, 0, 0, 1, 0, 1, 1, 0]),
    pack_bc7_p2([0, 0, 1, 1, 1, 1, 0, 0, 1, 1, 0, 0, 0, 0, 1, 1]),
    pack_bc7_p2([0, 1, 1, 0, 0, 1, 1, 0, 1, 0, 0, 1, 1, 0, 0, 1]),
    pack_bc7_p2([0, 0, 0, 0, 0, 1, 1, 0, 0, 1, 1, 0, 0, 0, 0, 0]),
    pack_bc7_p2([0, 1, 0, 0, 1, 1, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0]),
    pack_bc7_p2([0, 0, 1, 0, 0, 1, 1, 1, 0, 0, 1, 0, 0, 0, 0, 0]),
    pack_bc7_p2([0, 0, 0, 0, 0, 0, 1, 0, 0, 1, 1, 1, 0, 0, 1, 0]),
    pack_bc7_p2([0, 0, 0, 0, 0, 1, 0, 0, 1, 1, 1, 0, 0, 1, 0, 0]),
    pack_bc7_p2([0, 1, 1, 0, 1, 1, 0, 0, 1, 0, 0, 1, 0, 0, 1, 1]),
    pack_bc7_p2([0, 0, 1, 1, 0, 1, 1, 0, 1, 1, 0, 0, 1, 0, 0, 1]),
    pack_bc7_p2([0, 1, 1, 0, 0, 0, 1, 1, 1, 0, 0, 1, 1, 1, 0, 0]),
    pack_bc7_p2([0, 0, 1, 1, 1, 0, 0, 1, 1, 1, 0, 0, 0, 1, 1, 0]),
    pack_bc7_p2([0, 1, 1, 0, 1, 1, 0, 0, 1, 1, 0, 0, 1, 0, 0, 1]),
    pack_bc7_p2([0, 1, 1, 0, 0, 0, 1, 1, 0, 0, 1, 1, 1, 0, 0, 1]),
    pack_bc7_p2([0, 1, 1, 1, 1, 1, 1, 0, 1, 0, 0, 0, 0, 0, 0, 1]),
    pack_bc7_p2([0, 0, 0, 1, 1, 0, 0, 0, 1, 1, 1, 0, 0, 1, 1, 1]),
    pack_bc7_p2([0, 0, 0, 0, 1, 1, 1, 1, 0, 0, 1, 1, 0, 0, 1, 1]),
    pack_bc7_p2([0, 0, 1, 1, 0, 0, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0]),
    pack_bc7_p2([0, 0, 1, 0, 0, 0, 1, 0, 1, 1, 1, 0, 1, 1, 1, 0]),
    pack_bc7_p2([0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 1, 1, 0, 1, 1, 1]),
];

/// Official Khronos `ARB_texture_compression_bptc` Table.P3 (64 three-subset 4x4 partitions).
pub(super) const BC7_PART3: [u32; 64] = [
    pack_bc7_p3([0, 0, 1, 1, 0, 0, 1, 1, 0, 2, 2, 1, 2, 2, 2, 2]),
    pack_bc7_p3([0, 0, 0, 1, 0, 0, 1, 1, 2, 2, 1, 1, 2, 2, 2, 1]),
    pack_bc7_p3([0, 0, 0, 0, 2, 0, 0, 1, 2, 2, 1, 1, 2, 2, 1, 1]),
    pack_bc7_p3([0, 2, 2, 2, 0, 0, 2, 2, 0, 0, 1, 1, 0, 1, 1, 1]),
    pack_bc7_p3([0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 2, 2, 1, 1, 2, 2]),
    pack_bc7_p3([0, 0, 1, 1, 0, 0, 1, 1, 0, 0, 2, 2, 0, 0, 2, 2]),
    pack_bc7_p3([0, 0, 2, 2, 0, 0, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1]),
    pack_bc7_p3([0, 0, 1, 1, 0, 0, 1, 1, 2, 2, 1, 1, 2, 2, 1, 1]),
    pack_bc7_p3([0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2]),
    pack_bc7_p3([0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2]),
    pack_bc7_p3([0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2]),
    pack_bc7_p3([0, 0, 1, 2, 0, 0, 1, 2, 0, 0, 1, 2, 0, 0, 1, 2]),
    pack_bc7_p3([0, 1, 1, 2, 0, 1, 1, 2, 0, 1, 1, 2, 0, 1, 1, 2]),
    pack_bc7_p3([0, 1, 2, 2, 0, 1, 2, 2, 0, 1, 2, 2, 0, 1, 2, 2]),
    pack_bc7_p3([0, 0, 1, 1, 0, 1, 1, 2, 1, 1, 2, 2, 1, 2, 2, 2]),
    pack_bc7_p3([0, 0, 1, 1, 2, 0, 0, 1, 2, 2, 0, 0, 2, 2, 2, 0]),
    pack_bc7_p3([0, 0, 0, 1, 0, 0, 1, 1, 0, 1, 1, 2, 1, 1, 2, 2]),
    pack_bc7_p3([0, 1, 1, 1, 0, 0, 1, 1, 2, 0, 0, 1, 2, 2, 0, 0]),
    pack_bc7_p3([0, 0, 0, 0, 1, 1, 2, 2, 1, 1, 2, 2, 1, 1, 2, 2]),
    pack_bc7_p3([0, 0, 2, 2, 0, 0, 2, 2, 0, 0, 2, 2, 1, 1, 1, 1]),
    pack_bc7_p3([0, 1, 1, 1, 0, 1, 1, 1, 0, 2, 2, 2, 0, 2, 2, 2]),
    pack_bc7_p3([0, 0, 0, 1, 0, 0, 0, 1, 2, 2, 2, 1, 2, 2, 2, 1]),
    pack_bc7_p3([0, 0, 0, 0, 0, 0, 1, 1, 0, 1, 2, 2, 0, 1, 2, 2]),
    pack_bc7_p3([0, 0, 0, 0, 1, 1, 0, 0, 2, 2, 1, 0, 2, 2, 1, 0]),
    pack_bc7_p3([0, 1, 2, 2, 0, 1, 2, 2, 0, 0, 1, 1, 0, 0, 0, 0]),
    pack_bc7_p3([0, 0, 1, 2, 0, 0, 1, 2, 1, 1, 2, 2, 2, 2, 2, 2]),
    pack_bc7_p3([0, 1, 1, 0, 1, 2, 2, 1, 1, 2, 2, 1, 0, 1, 1, 0]),
    pack_bc7_p3([0, 0, 0, 0, 0, 1, 1, 0, 1, 2, 2, 1, 1, 2, 2, 1]),
    pack_bc7_p3([0, 0, 2, 2, 1, 1, 0, 2, 1, 1, 0, 2, 0, 0, 2, 2]),
    pack_bc7_p3([0, 1, 1, 0, 0, 1, 1, 0, 2, 0, 0, 2, 2, 2, 2, 2]),
    pack_bc7_p3([0, 0, 1, 1, 0, 1, 2, 2, 0, 1, 2, 2, 0, 0, 1, 1]),
    pack_bc7_p3([0, 0, 0, 0, 2, 0, 0, 0, 2, 2, 1, 1, 2, 2, 2, 1]),
    pack_bc7_p3([0, 0, 0, 0, 0, 0, 0, 2, 1, 1, 2, 2, 1, 2, 2, 2]),
    pack_bc7_p3([0, 2, 2, 2, 0, 0, 2, 2, 0, 0, 1, 2, 0, 0, 1, 1]),
    pack_bc7_p3([0, 0, 1, 1, 0, 0, 1, 2, 0, 0, 2, 2, 0, 2, 2, 2]),
    pack_bc7_p3([0, 1, 2, 0, 0, 1, 2, 0, 0, 1, 2, 0, 0, 1, 2, 0]),
    pack_bc7_p3([0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 0, 0, 0, 0]),
    pack_bc7_p3([0, 1, 2, 0, 1, 2, 0, 1, 2, 0, 1, 2, 0, 1, 2, 0]),
    pack_bc7_p3([0, 1, 2, 0, 2, 0, 1, 2, 1, 2, 0, 1, 0, 1, 2, 0]),
    pack_bc7_p3([0, 0, 1, 1, 2, 2, 0, 0, 1, 1, 2, 2, 0, 0, 1, 1]),
    pack_bc7_p3([0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 0, 0, 0, 0, 1, 1]),
    pack_bc7_p3([0, 1, 0, 1, 0, 1, 0, 1, 2, 2, 2, 2, 2, 2, 2, 2]),
    pack_bc7_p3([0, 0, 0, 0, 0, 0, 0, 0, 2, 1, 2, 1, 2, 1, 2, 1]),
    pack_bc7_p3([0, 0, 2, 2, 1, 1, 2, 2, 0, 0, 2, 2, 1, 1, 2, 2]),
    pack_bc7_p3([0, 0, 2, 2, 0, 0, 1, 1, 0, 0, 2, 2, 0, 0, 1, 1]),
    pack_bc7_p3([0, 2, 2, 0, 1, 2, 2, 1, 0, 2, 2, 0, 1, 2, 2, 1]),
    pack_bc7_p3([0, 1, 0, 1, 2, 2, 2, 2, 2, 2, 2, 2, 0, 1, 0, 1]),
    pack_bc7_p3([0, 0, 0, 0, 2, 1, 2, 1, 2, 1, 2, 1, 2, 1, 2, 1]),
    pack_bc7_p3([0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 2, 2, 2, 2]),
    pack_bc7_p3([0, 2, 2, 2, 0, 1, 1, 1, 0, 2, 2, 2, 0, 1, 1, 1]),
    pack_bc7_p3([0, 0, 0, 2, 1, 1, 1, 2, 0, 0, 0, 2, 1, 1, 1, 2]),
    pack_bc7_p3([0, 0, 0, 0, 2, 1, 1, 2, 2, 1, 1, 2, 2, 1, 1, 2]),
    pack_bc7_p3([0, 2, 2, 2, 0, 1, 1, 1, 0, 1, 1, 1, 0, 2, 2, 2]),
    pack_bc7_p3([0, 0, 0, 2, 1, 1, 1, 2, 1, 1, 1, 2, 0, 0, 0, 2]),
    pack_bc7_p3([0, 1, 1, 0, 0, 1, 1, 0, 0, 1, 1, 0, 2, 2, 2, 2]),
    pack_bc7_p3([0, 0, 0, 0, 0, 0, 0, 0, 2, 1, 1, 2, 2, 1, 1, 2]),
    pack_bc7_p3([0, 1, 1, 0, 0, 1, 1, 0, 2, 2, 2, 2, 2, 2, 2, 2]),
    pack_bc7_p3([0, 0, 2, 2, 0, 0, 1, 1, 0, 0, 1, 1, 0, 0, 2, 2]),
    pack_bc7_p3([0, 0, 2, 2, 1, 1, 2, 2, 1, 1, 2, 2, 0, 0, 2, 2]),
    pack_bc7_p3([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 1, 1, 2]),
    pack_bc7_p3([0, 0, 0, 2, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 1]),
    pack_bc7_p3([0, 2, 2, 2, 1, 2, 2, 2, 0, 2, 2, 2, 1, 2, 2, 2]),
    pack_bc7_p3([0, 1, 0, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2]),
    pack_bc7_p3([0, 1, 1, 1, 2, 0, 1, 1, 2, 2, 0, 1, 2, 2, 2, 0]),
];

pub(super) const BC7_ANCHOR2: [u8; 64] = [
    15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 2, 8, 2, 2, 8, 8, 15, 2, 8, 2, 2, 8, 8, 2, 2,
    15, 15, 6, 8, 2, 8, 15, 15, 2, 8, 2, 2, 2, 15, 15, 6, 6, 2, 6, 8, 15, 15, 2, 2, 15, 15, 15, 15, 15, 2, 2, 15,
];

pub(super) const BC7_ANCHOR3_1: [u8; 64] = [
    3, 3, 15, 15, 8, 3, 15, 15, 8, 8, 6, 6, 6, 5, 3, 3, 3, 3, 8, 15, 3, 3, 6, 10, 5, 8, 8, 6, 8, 5, 15, 15, 8, 15, 3,
    5, 6, 10, 8, 15, 15, 3, 15, 5, 15, 15, 15, 15, 3, 15, 5, 5, 5, 8, 5, 10, 5, 10, 8, 13, 15, 12, 3, 3,
];

pub(super) const BC7_ANCHOR3_2: [u8; 64] = [
    15, 8, 8, 3, 15, 15, 3, 8, 15, 15, 15, 15, 15, 15, 15, 8, 15, 8, 15, 3, 15, 8, 15, 8, 3, 15, 6, 10, 15, 15, 10, 8,
    15, 3, 15, 10, 10, 8, 9, 10, 6, 15, 8, 15, 3, 6, 6, 8, 15, 3, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 3, 15, 15, 8,
];

const BC7_WEIGHTS2: [u16; 4] = [0, 21, 43, 64];
const BC7_WEIGHTS3: [u16; 8] = [0, 9, 18, 27, 37, 46, 55, 64];
const BC7_WEIGHTS4: [u16; 16] = [0, 4, 9, 13, 17, 21, 26, 30, 34, 38, 43, 47, 51, 55, 60, 64];

struct Bc7ModeDesc {
    ns: usize,
    pb: usize,
    rb: usize,
    isb: usize,
    cb: usize,
    ab: usize,
    epb: bool,
    spb: bool,
    ib: usize,
    ib2: usize,
}

const BC7_MODES: [Bc7ModeDesc; 8] = [
    Bc7ModeDesc {
        ns: 3,
        pb: 4,
        rb: 0,
        isb: 0,
        cb: 4,
        ab: 0,
        epb: true,
        spb: false,
        ib: 3,
        ib2: 0,
    },
    Bc7ModeDesc {
        ns: 2,
        pb: 6,
        rb: 0,
        isb: 0,
        cb: 6,
        ab: 0,
        epb: false,
        spb: true,
        ib: 3,
        ib2: 0,
    },
    Bc7ModeDesc {
        ns: 3,
        pb: 6,
        rb: 0,
        isb: 0,
        cb: 5,
        ab: 0,
        epb: false,
        spb: false,
        ib: 2,
        ib2: 0,
    },
    Bc7ModeDesc {
        ns: 2,
        pb: 6,
        rb: 0,
        isb: 0,
        cb: 7,
        ab: 0,
        epb: true,
        spb: false,
        ib: 2,
        ib2: 0,
    },
    Bc7ModeDesc {
        ns: 1,
        pb: 0,
        rb: 2,
        isb: 1,
        cb: 5,
        ab: 6,
        epb: false,
        spb: false,
        ib: 2,
        ib2: 3,
    },
    Bc7ModeDesc {
        ns: 1,
        pb: 0,
        rb: 2,
        isb: 0,
        cb: 7,
        ab: 8,
        epb: false,
        spb: false,
        ib: 2,
        ib2: 2,
    },
    Bc7ModeDesc {
        ns: 1,
        pb: 0,
        rb: 0,
        isb: 0,
        cb: 7,
        ab: 7,
        epb: true,
        spb: false,
        ib: 4,
        ib2: 0,
    },
    Bc7ModeDesc {
        ns: 2,
        pb: 6,
        rb: 0,
        isb: 0,
        cb: 5,
        ab: 5,
        epb: true,
        spb: false,
        ib: 2,
        ib2: 0,
    },
];

struct BitReader128 {
    val: u128,
    pos: u32,
}

impl BitReader128 {
    #[inline]
    fn new(block: &[u8; 16]) -> Self {
        Self {
            val: u128::from_le_bytes(*block),
            pos: 0,
        }
    }

    #[inline]
    fn read(&mut self, bits: usize) -> u32 {
        if bits == 0 {
            return 0;
        }
        let mask = (1u128 << bits) - 1;
        let out = ((self.val >> self.pos) & mask) as u32;
        self.pos += bits as u32;
        out
    }
}

#[inline]
fn bc7_unquantize(val: u32, bits: usize) -> u8 {
    let shift = 8 - bits;
    let shifted = (val << shift) & 0xFF;
    (shifted | (shifted >> bits)) as u8
}

#[inline]
fn bc7_interp(e0: u8, e1: u8, idx: usize, ibits: usize) -> u8 {
    let w = match ibits {
        2 => BC7_WEIGHTS2[idx & 3],
        3 => BC7_WEIGHTS3[idx & 7],
        4 => BC7_WEIGHTS4[idx & 15],
        _ => 0,
    };
    (((64 - w) * u16::from(e0) + w * u16::from(e1) + 32) >> 6) as u8
}

/// Bit-exact Khronos / DirectX 11 BC7 (BPTC) 4x4 block decoder supporting all 8 modes (0..=7).
pub fn decode_bc7_block(block: &[u8; 16]) -> [[u8; 4]; 16] {
    let mode_byte = block[0];
    if mode_byte == 0 {
        return [[0, 0, 0, 0]; 16];
    }
    let mode = mode_byte.trailing_zeros() as usize;
    let d = &BC7_MODES[mode];
    let mut br = BitReader128::new(block);
    let _ = br.read(mode + 1);

    let partition = br.read(d.pb) as usize;
    let rotation = br.read(d.rb);
    let idx_sel = br.read(d.isb);

    let num_endpoints = d.ns * 2;
    let mut ep = [[0u32; 4]; 6];
    for ch in 0..3 {
        for e in ep.iter_mut().take(num_endpoints) {
            e[ch] = br.read(d.cb);
        }
    }
    if d.ab > 0 {
        for e in ep.iter_mut().take(num_endpoints) {
            e[3] = br.read(d.ab);
        }
    }

    let eff_cb = d.cb + usize::from(d.epb || d.spb);
    let eff_ab = if d.ab > 0 {
        d.ab + usize::from(d.epb || d.spb)
    } else {
        0
    };
    if d.epb {
        for e in ep.iter_mut().take(num_endpoints) {
            let p = br.read(1);
            for ch in 0..3 {
                e[ch] = (e[ch] << 1) | p;
            }
            if d.ab > 0 {
                e[3] = (e[3] << 1) | p;
            }
        }
    } else if d.spb {
        for s in 0..d.ns {
            let p = br.read(1);
            for k in 0..2 {
                let idx = s * 2 + k;
                for ch in 0..3 {
                    ep[idx][ch] = (ep[idx][ch] << 1) | p;
                }
                if d.ab > 0 {
                    ep[idx][3] = (ep[idx][3] << 1) | p;
                }
            }
        }
    }

    let mut qep = [[255u8; 4]; 6];
    for i in 0..num_endpoints {
        for ch in 0..3 {
            qep[i][ch] = bc7_unquantize(ep[i][ch], eff_cb);
        }
        qep[i][3] = if eff_ab > 0 {
            bc7_unquantize(ep[i][3], eff_ab)
        } else {
            255
        };
    }

    let subset_of = |texel: usize| -> usize {
        match d.ns {
            1 => 0,
            2 => usize::from((BC7_PART2[partition & 63] >> texel) & 1),
            _ => ((BC7_PART3[partition & 63] >> (texel * 2)) & 3) as usize,
        }
    };
    let is_anchor = |texel: usize| -> bool {
        if texel == 0 {
            return true;
        }
        match d.ns {
            2 => texel == usize::from(BC7_ANCHOR2[partition & 63]),
            3 => {
                texel == usize::from(BC7_ANCHOR3_1[partition & 63])
                    || texel == usize::from(BC7_ANCHOR3_2[partition & 63])
            }
            _ => false,
        }
    };

    let mut idx1 = [0usize; 16];
    for (i, slot) in idx1.iter_mut().enumerate() {
        let bits = if is_anchor(i) { d.ib - 1 } else { d.ib };
        *slot = br.read(bits) as usize;
    }
    let mut idx2 = [0usize; 16];
    if d.ib2 > 0 {
        for (i, slot) in idx2.iter_mut().enumerate() {
            let bits = if i == 0 { d.ib2 - 1 } else { d.ib2 };
            *slot = br.read(bits) as usize;
        }
    }

    let mut out = [[0u8; 4]; 16];
    for i in 0..16 {
        let s = subset_of(i);
        let e0 = qep[s * 2];
        let e1 = qep[s * 2 + 1];
        let (c_idx, c_bits, a_idx, a_bits) = if d.ib2 == 0 {
            (idx1[i], d.ib, idx1[i], d.ib)
        } else if idx_sel != 0 {
            (idx2[i], d.ib2, idx1[i], d.ib)
        } else {
            (idx1[i], d.ib, idx2[i], d.ib2)
        };
        let mut rgba = [
            bc7_interp(e0[0], e1[0], c_idx, c_bits),
            bc7_interp(e0[1], e1[1], c_idx, c_bits),
            bc7_interp(e0[2], e1[2], c_idx, c_bits),
            if d.ab > 0 {
                bc7_interp(e0[3], e1[3], a_idx, a_bits)
            } else {
                255
            },
        ];
        match rotation {
            1 => rgba.swap(0, 3),
            2 => rgba.swap(1, 3),
            3 => rgba.swap(2, 3),
            _ => {}
        }
        out[i] = rgba;
    }
    out
}

/// Decodes any supported `TextureMipData` (`Rgba8`, `Bgra8`, `G8`, `G16`, `Bc1`, `Bc3`, `Bc4`,
/// `Bc5`, `Bc7`) into tightly packed `RGBA8` (`width * height * 4` bytes).
pub fn decode_mip_to_rgba8(mip: &TextureMipData) -> Option<Vec<u8>> {
    let w = mip.width as usize;
    let h = mip.height as usize;
    if w == 0 || h == 0 {
        return None;
    }
    match mip.format {
        PixelFormatKind::Rgba8 => {
            let need = w * h * 4;
            (mip.bytes.len() >= need).then(|| mip.bytes[..need].to_vec())
        }
        PixelFormatKind::Bgra8 => {
            let need = w * h * 4;
            if mip.bytes.len() < need {
                return None;
            }
            let mut out = vec![0u8; need];
            for (src, dst) in mip.bytes[..need].chunks_exact(4).zip(out.chunks_exact_mut(4)) {
                dst[0] = src[2];
                dst[1] = src[1];
                dst[2] = src[0];
                dst[3] = src[3];
            }
            Some(out)
        }
        PixelFormatKind::G8 => {
            let need = w * h;
            if mip.bytes.len() < need {
                return None;
            }
            let mut out = Vec::with_capacity(need * 4);
            for &g in &mip.bytes[..need] {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            Some(out)
        }
        PixelFormatKind::G16 => {
            let need = w * h * 2;
            if mip.bytes.len() < need {
                return None;
            }
            let mut out = Vec::with_capacity(w * h * 4);
            for pair in mip.bytes[..need].chunks_exact(2) {
                let hi = pair[1];
                out.extend_from_slice(&[hi, hi, hi, 255]);
            }
            Some(out)
        }
        PixelFormatKind::Bc5 => decode_bc5_normals_rgba8(mip.width, mip.height, &mip.bytes),
        PixelFormatKind::Bc1 | PixelFormatKind::Bc4 => {
            let bw = w.div_ceil(4);
            let bh = h.div_ceil(4);
            if mip.bytes.len() < bw * bh * 8 {
                return None;
            }
            let mut out = vec![0u8; w * h * 4];
            for by in 0..bh {
                for bx in 0..bw {
                    let off = (by * bw + bx) * 8;
                    let blk: &[u8; 8] = mip.bytes[off..off + 8].try_into().ok()?;
                    let pixels: [[u8; 4]; 16] = if mip.format == PixelFormatKind::Bc1 {
                        decode_bc1_block(blk)
                    } else {
                        let ch = decode_bc4_channel(blk);
                        std::array::from_fn(|i| [ch[i], ch[i], ch[i], 255])
                    };
                    for py in 0..4usize {
                        let y = by * 4 + py;
                        if y >= h {
                            continue;
                        }
                        for px in 0..4usize {
                            let x = bx * 4 + px;
                            if x >= w {
                                continue;
                            }
                            let dst = (y * w + x) * 4;
                            out[dst..dst + 4].copy_from_slice(&pixels[py * 4 + px]);
                        }
                    }
                }
            }
            Some(out)
        }
        PixelFormatKind::Bc3 | PixelFormatKind::Bc7 => {
            let bw = w.div_ceil(4);
            let bh = h.div_ceil(4);
            if mip.bytes.len() < bw * bh * 16 {
                return None;
            }
            let mut out = vec![0u8; w * h * 4];
            for by in 0..bh {
                for bx in 0..bw {
                    let off = (by * bw + bx) * 16;
                    let blk: &[u8; 16] = mip.bytes[off..off + 16].try_into().ok()?;
                    let pixels = if mip.format == PixelFormatKind::Bc3 {
                        decode_bc3_block(blk)
                    } else {
                        decode_bc7_block(blk)
                    };
                    for py in 0..4usize {
                        let y = by * 4 + py;
                        if y >= h {
                            continue;
                        }
                        for px in 0..4usize {
                            let x = bx * 4 + px;
                            if x >= w {
                                continue;
                            }
                            let dst = (y * w + x) * 4;
                            out[dst..dst + 4].copy_from_slice(&pixels[py * 4 + px]);
                        }
                    }
                }
            }
            Some(out)
        }
        PixelFormatKind::Bc2 => None,
    }
}

/// Decodes a normal map mip (`BC5`, `RGBA8`, `BGRA8`, `BC1`, `BC3`, `BC7`) into packed
/// tangent-space `RGBA8` normals with guaranteed unit Z reconstruction (`A = 255`).
pub fn decode_normal_mip_to_rgba8(mip: &TextureMipData) -> Option<Vec<u8>> {
    if mip.format == PixelFormatKind::Bc5 {
        return decode_bc5_normals_rgba8(mip.width, mip.height, &mip.bytes);
    }
    let mut rgba = decode_mip_to_rgba8(mip)?;
    for px in rgba.chunks_exact_mut(4) {
        let nx = (f32::from(px[0]) / 255.0) * 2.0 - 1.0;
        let ny = (f32::from(px[1]) / 255.0) * 2.0 - 1.0;
        let nz = (1.0 - nx * nx - ny * ny).max(0.0).sqrt();
        // If blue channel was stripped/zeroed (e.g. RG-only normal texture), reconstruct Z.
        if px[2] < 128 {
            px[2] = ((nz * 0.5 + 0.5) * 255.0).round().clamp(0.0, 255.0) as u8;
        }
        px[3] = 255;
    }
    Some(rgba)
}

/// Decodes an ORM/ORD/MRA/RMA/SRM mip (BC1/BC3/BC7/RGBA8/BGRA8/G8) and computes mean
/// `[ao, roughness, metallic]` values for immediate PBR shading parity.
pub fn summarize_orm_mip(mip: &TextureMipData, layout: OrmChannelLayout) -> Option<OrmChannelSummary> {
    let rgba = decode_mip_to_rgba8(mip)?;
    let n = rgba.len() / 4;
    if n == 0 {
        return None;
    }
    // Stride-sample up to ~4096 pixels so summarizing even a 512x512 ORM takes <50 us.
    let step = (n / 4096).max(1);
    let mut sum_r = 0.0f64;
    let mut sum_g = 0.0f64;
    let mut sum_b = 0.0f64;
    let mut samples = 0u64;
    let mut idx = 0usize;
    while idx < n {
        let off = idx * 4;
        sum_r += f64::from(rgba[off]) / 255.0;
        sum_g += f64::from(rgba[off + 1]) / 255.0;
        sum_b += f64::from(rgba[off + 2]) / 255.0;
        samples += 1;
        idx += step;
    }
    let inv = 1.0 / (samples.max(1) as f64);
    let r = (sum_r * inv) as f32;
    let g = (sum_g * inv) as f32;
    let b = (sum_b * inv) as f32;
    let (ao, roughness, metallic) = match layout {
        OrmChannelLayout::Orm => (r, g, b),
        OrmChannelLayout::Ord => (r, g, 0.0),
        OrmChannelLayout::Mra => (b, g, r),
        OrmChannelLayout::Rma => (b, r, g),
        OrmChannelLayout::Srm => (1.0, g, b),
    };
    Some(OrmChannelSummary {
        mean_ao: ao.clamp(0.05, 1.0),
        mean_roughness: roughness.clamp(0.08, 0.98),
        mean_metallic: metallic.clamp(0.0, 1.0),
    })
}

/// Computes mean RGB emission color from an emissive texture mip.
pub fn summarize_emissive_mip(mip: &TextureMipData) -> Option<[f32; 3]> {
    let rgba = decode_mip_to_rgba8(mip)?;
    let n = rgba.len() / 4;
    if n == 0 {
        return None;
    }
    let step = (n / 4096).max(1);
    let mut sum = [0.0f64; 3];
    let mut samples = 0u64;
    let mut idx = 0usize;
    while idx < n {
        let off = idx * 4;
        sum[0] += f64::from(rgba[off]) / 255.0;
        sum[1] += f64::from(rgba[off + 1]) / 255.0;
        sum[2] += f64::from(rgba[off + 2]) / 255.0;
        samples += 1;
        idx += step;
    }
    let inv = 1.0 / (samples.max(1) as f64);
    Some([(sum[0] * inv) as f32, (sum[1] * inv) as f32, (sum[2] * inv) as f32])
}

/// Computes mean RGB, alpha coverage, saturation, and luma standard deviation of an albedo mip.
pub fn summarize_albedo_mip(mip: &TextureMipData) -> Option<AlbedoMipSummary> {
    let rgba = decode_mip_to_rgba8(mip)?;
    let n = rgba.len() / 4;
    if n == 0 {
        return None;
    }
    let step = (n / 4096).max(1);
    let mut sum = [0.0f64; 4];
    let mut luma_sum = 0.0f64;
    let mut luma_sq = 0.0f64;
    let mut sat_sum = 0.0f64;
    let mut samples = 0u64;
    let mut idx = 0usize;
    while idx < n {
        let off = idx * 4;
        let r = f64::from(rgba[off]) / 255.0;
        let g = f64::from(rgba[off + 1]) / 255.0;
        let b = f64::from(rgba[off + 2]) / 255.0;
        let a = f64::from(rgba[off + 3]) / 255.0;
        let luma = 0.299 * r + 0.587 * g + 0.114 * b;
        let mx = r.max(g).max(b);
        let mn = r.min(g).min(b);
        sum[0] += r;
        sum[1] += g;
        sum[2] += b;
        sum[3] += a;
        luma_sum += luma;
        luma_sq += luma * luma;
        sat_sum += if mx > 1e-4 { (mx - mn) / mx } else { 0.0 };
        samples += 1;
        idx += step;
    }
    let inv = 1.0 / (samples.max(1) as f64);
    let mean_luma = luma_sum * inv;
    let var = (luma_sq * inv - mean_luma * mean_luma).max(0.0);
    Some(AlbedoMipSummary {
        mean_rgb: [(sum[0] * inv) as f32, (sum[1] * inv) as f32, (sum[2] * inv) as f32],
        mean_alpha: (sum[3] * inv) as f32,
        saturation: (sat_sum * inv) as f32,
        luma_stddev: var.sqrt() as f32,
    })
}
