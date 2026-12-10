//! UMaterialInterface / UMaterialInstance chain resolution, EPixelFormat lookup,
//! UTexture2D mip extraction, and FVirtualTextureBuiltData tile decoding.

use crate::extract::{is_valid_user_range, TArrayHeader};
use crate::{globals, MemoryReader};

use super::ism::{read_fname, read_object_name};
use super::{BlendModeKind, PixelFormatKind, ReaderExt, ResolvedMaterial, TextureMipData};

// FVirtualTextureBuiltData (sizeof = 0x128) & FVirtualTextureDataChunk (stride = 0x90),
// verified against ArkAscended.exe 98.15 (0x036C5DE0, 0x036C7950, 0x03762180, 0x03763720).
pub(super) const PLATFORM_DATA_VT_DATA: u64 = 0x28;
pub(super) const VT_NUM_LAYERS: u64 = 0x00;
pub(super) const VT_NUM_MIPS: u64 = 0x04;
pub(super) const VT_WIDTH: u64 = 0x08;
pub(super) const VT_HEIGHT: u64 = 0x0C;
pub(super) const VT_WIDTH_IN_BLOCKS: u64 = 0x10;
pub(super) const VT_HEIGHT_IN_BLOCKS: u64 = 0x14;
pub(super) const VT_TILE_SIZE: u64 = 0x18;
pub(super) const VT_TILE_BORDER_SIZE: u64 = 0x1C;
pub(super) const VT_LAYER_TYPES: u64 = 0x20;
pub(super) const VT_LAYER_FALLBACK_COLORS: u64 = 0x28;
pub(super) const VT_CHUNKS: u64 = 0xA8;
pub(super) const VT_TILE_DATA_OFFSET_PER_LAYER: u64 = 0xB8;
pub(super) const VT_CHUNK_INDEX_PER_MIP: u64 = 0xC8;
pub(super) const VT_BASE_OFFSET_PER_MIP: u64 = 0xD8;
pub(super) const VT_TILE_OFFSET_DATA: u64 = 0xE8;
pub(super) const VT_TILE_OFFSET_DATA_STRIDE: u64 = 0x30;
pub(super) const VT_TILE_OFFSET_ADDRESSES: u64 = 0x10;
pub(super) const VT_TILE_OFFSET_OFFSETS: u64 = 0x20;
pub(super) const VT_TILE_INDEX_PER_CHUNK: u64 = 0xF8;
pub(super) const VT_TILE_INDEX_PER_MIP: u64 = 0x108;
pub(super) const VT_TILE_OFFSET_IN_CHUNK: u64 = 0x118;
pub(super) const VT_CHUNK_STRIDE: u64 = 0x90;
pub(super) const VT_CHUNK_SIZE_IN_BYTES: u64 = 0x5C;
pub(super) const VT_CHUNK_CODEC_TYPE: u64 = 0x84;

/// Verified `FBulkDataBase::GetCopy` RVA in `ArkAscended.exe` (98.15, TS=0x8B49AECB).
/// Prologue: `48 89 5C 24 18 55 56 57` (`mov [rsp+18h],rbx; push rbp; push rsi; push rdi`).
#[cfg(windows)]
pub(super) const BULK_DATA_GET_COPY_RVA: u64 = 0x017E_C050;
#[cfg(windows)]
pub(super) const BULK_DATA_GET_COPY_PROLOGUE: [u8; 8] = [0x48, 0x89, 0x5C, 0x24, 0x18, 0x55, 0x56, 0x57];

// UObject / UMaterial / UMaterialInstance / UTexture2D offsets (verified against ArkAscended.exe).
pub(super) const UOBJECT_CLASS_PRIVATE: u64 = 0x10;
pub(super) const USTRUCT_SUPER_STRUCT: u64 = 0x40;

pub(super) const MAT_INTERFACE_REFERENCED_DEFAULT_TEXTURES: u64 = 0xB8;
pub(super) const MAT_INSTANCE_PARENT: u64 = 0x170;
pub(super) const MAT_INSTANCE_VECTOR_PARAMS: u64 = 0x200;
pub(super) const MAT_INSTANCE_TEXTURE_PARAMS: u64 = 0x220;
pub(super) const MAT_INSTANCE_BASE_OVERRIDES: u64 = 0x290;
pub(super) const MAT_BLEND_MODE: u64 = 0x189;
pub(super) const MAT_OPACITY_MASK_CLIP: u64 = 0x1DC;
pub(super) const MAT_TWO_SIDED: u64 = 0x1E0;
pub(super) const MAT_TWO_SIDED_MASK: u8 = 0x10;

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

pub(super) const TEXTURE_PARAM_STRIDE: u64 = 0x28;
pub(super) const VECTOR_PARAM_STRIDE: u64 = 0x30;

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
        "normal", "_nrm", "_nor", "_nm", "bump", "rough", "metal", "spec", "_orm", "orm_",
        "_arm", "arm_", "_rma", "rma_", "_mra", "mra_", "mrao", "_srm", "_ao", "ao_", "ambient",
        "occlusion", "mask", "_msk", "noise", "lut", "flow", "height", "disp", "emissive",
        "opacity", "subsurface", "sss", "fuzz", "aniso", "cavity", "curv", "wind", "sdf",
        "cloud", "caustic", "shadow", "lightmap", "splat", "weight", "packed", "_comp",
        "composite", "_ord", "ord_", "foam", "ripple", "wave", "wetness", "puddle", "rainbow",
        "debug", "_uv", "grid", "checker", "spline", "river_water", "riverspline", "water_river",
        "ta_default", "t_default", "default_bc", "defaulttexture", "defaultdiffuse", "white_d",
        "black_d", "grayscale",
    ] {
        if p.contains(bad) || t.contains(bad) {
            return -100;
        }
    }
    if t.ends_with("_n") || t.ends_with("_r") || t.ends_with("_m") || t.ends_with("_s")
        || t.ends_with("_e") || t.ends_with("_h") || t.ends_with("_a") || t.ends_with("_vt_n")
        || t.ends_with("_ord") || t.ends_with("_orm") || t.ends_with("_arm") || t.ends_with("_ao")
        || t.contains("_n_") || t.contains("_orm_") || t.contains("_mra_")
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
    ] {
        if p.contains(good) {
            score += 60;
        }
        if t.contains(good) {
            score += 30;
        }
    }
    if t.ends_with("_d") || t.ends_with("_bc") || t.ends_with("_c") || t.contains("_d_")
        || t.contains("_bc_") || t.contains("_color")
    {
        score += 45;
    }
    if p == "d" || p == "bc" || p == "c" || p == "diffuse" || p == "albedo" || p == "basecolor" {
        score += 80;
    }
    score
}

/// Verifies UE5 `UTexture::SRGB` (`+0x10E`, bit 0) and `UTexture::CompressionSettings` (`+0x100`)
/// so linear normal maps (`TC_Normalmap=1`), ORM/mask maps (`TC_Masks=2`), grayscale (`TC_Grayscale=3`),
/// and displacement/alpha maps are never mistaken for sRGB base-color albedo textures!
fn texture_is_srgb_albedo(reader: &impl MemoryReader, exe_base: u64, tex_ptr: u64) -> bool {
    if exe_base == 0 {
        return true; // Offline unit tests without full UTexture headers
    }
    let Some(srgb_byte) = reader.read_u8(tex_ptr + TEX_SRGB) else {
        return false;
    };
    if (srgb_byte & 0x01) == 0 {
        return false;
    }
    let comp = reader.read_u8(tex_ptr + TEX_COMPRESSION_SETTINGS).unwrap_or(0);
    // Accept TC_Default (0), TC_EditorIcon (7), TC_BC7 (11); reject Normalmap (1), Masks (2),
    // Grayscale (3), Displacement (4), VectorDisplacement (5), HDR (6), Alpha (8).
    matches!(comp, 0 | 7 | 11)
}

fn decode_blend_mode(raw: u8) -> BlendModeKind {
    match raw {
        0 => BlendModeKind::Opaque,
        1 => BlendModeKind::Masked,
        _ => BlendModeKind::Translucent,
    }
}

/// Resolves blend mode, two-sidedness, base color tint, and best albedo `UTexture2D*`
/// by walking a `UMaterialInterface` (`UMaterialInstance` parent chain -> base `UMaterial`).
pub fn resolve_material(
    reader: &impl MemoryReader,
    exe_base: u64,
    material_ptr: u64,
) -> ResolvedMaterial {
    let mut out = ResolvedMaterial::default();
    if !is_valid_user_range(material_ptr, 0x1E8) {
        return out;
    }
    if let Some(name) = read_object_name(reader, exe_base, material_ptr) {
        out.material_name = name;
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

    let mut best_tex_score = i32::MIN;
    let mut has_blend_override = false;
    let mut has_two_sided_override = false;
    let mut has_clip_override = false;

    let mut cur = material_ptr;
    for _ in 0..8 {
        if !is_valid_user_range(cur, 0x1E8) {
            break;
        }
        let is_instance = if mi_class != 0 {
            is_subclass_of(reader, cur, mi_class)
        } else {
            false
        };
        let is_base_mat = if mat_class != 0 {
            is_subclass_of(reader, cur, mat_class)
        } else {
            !is_instance
        };

        if is_instance && is_valid_user_range(cur, (MAT_INSTANCE_BASE_OVERRIDES + 0x20) as usize) {
            // BasePropertyOverrides (+0x290)
            if let Some(b0) = reader.read_u8(cur + MAT_INSTANCE_BASE_OVERRIDES) {
                if !has_clip_override && (b0 & 0x01) != 0 {
                    if let Some(clip) = reader.read_f32(cur + MAT_INSTANCE_BASE_OVERRIDES + 0x0C) {
                        if clip.is_finite() && (0.0..=1.0).contains(&clip) {
                            out.opacity_mask_clip = clip;
                            has_clip_override = true;
                        }
                    }
                }
                if !has_blend_override && (b0 & 0x02) != 0 {
                    if let Some(bm) = reader.read_u8(cur + MAT_INSTANCE_BASE_OVERRIDES + 0x0A) {
                        out.blend_mode = decode_blend_mode(bm);
                        has_blend_override = true;
                    }
                }
                if !has_two_sided_override && (b0 & 0x20) != 0 {
                    if let Some(flags8) = reader.read_u8(cur + MAT_INSTANCE_BASE_OVERRIDES + 0x08) {
                        out.two_sided = (flags8 & 0x04) != 0;
                        has_two_sided_override = true;
                    }
                }
            }

            // TextureParameterValues (+0x220, stride 0x28: +0x00 FName, +0x10 UTexture*)
            if let Some(tex_arr) = reader.read_tarray_header(cur + MAT_INSTANCE_TEXTURE_PARAMS) {
                let count = (tex_arr.num as usize).min(64);
                for i in 0..count {
                    let elem = tex_arr.data + (i as u64) * TEXTURE_PARAM_STRIDE;
                    let Some(tex_ptr) = reader.read_u64(elem + 0x10) else {
                        continue;
                    };
                    if !is_valid_user_range(tex_ptr, 0x168) {
                        continue;
                    }
                    let param_idx = reader.read_i32(elem).unwrap_or(0) as u32;
                    let param_name =
                        read_fname(reader, exe_base, param_idx).unwrap_or_default();
                    let tex_name =
                        read_object_name(reader, exe_base, tex_ptr).unwrap_or_default();
                    if !texture_is_srgb_albedo(reader, exe_base, tex_ptr) {
                        continue;
                    }
                    let score = score_albedo_candidate(&param_name, &tex_name);
                    if score > best_tex_score && score > 0 {
                        best_tex_score = score;
                        out.albedo_texture_ptr = tex_ptr;
                        out.texture_name = tex_name;
                    }
                }
            }

            // VectorParameterValues (+0x200, stride 0x30: +0x00 FName, +0x10 FLinearColor)
            if out.base_color.is_none() {
                if let Some(vec_arr) = reader.read_tarray_header(cur + MAT_INSTANCE_VECTOR_PARAMS) {
                    let count = (vec_arr.num as usize).min(64);
                    for i in 0..count {
                        let elem = vec_arr.data + (i as u64) * VECTOR_PARAM_STRIDE;
                        let param_idx = reader.read_i32(elem).unwrap_or(0) as u32;
                        let pname = read_fname(reader, exe_base, param_idx)
                            .unwrap_or_default()
                            .to_ascii_lowercase();
                        if pname.contains("color")
                            || pname.contains("tint")
                            || pname.contains("albedo")
                            || pname.contains("diffuse")
                        {
                            let mut raw = [0u8; 16];
                            if reader.read_bytes(elem + 0x10, &mut raw) {
                                let c = std::array::from_fn(|k| {
                                    f32::from_le_bytes(raw[k * 4..k * 4 + 4].try_into().unwrap())
                                });
                                if c.iter().all(|v| v.is_finite() && *v >= 0.0 && *v <= 4.0)
                                    && (c[0] + c[1] + c[2]) > 0.02
                                {
                                    out.base_color = Some(c);
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }

        // ReferencedDefaultTextures (+0xB8) fallback on any UMaterialInterface
        if out.albedo_texture_ptr == 0 {
            if let Some(ref_arr) =
                reader.read_tarray_header(cur + MAT_INTERFACE_REFERENCED_DEFAULT_TEXTURES)
            {
                let count = (ref_arr.num as usize).min(32);
                for i in 0..count {
                    let Some(tex_ptr) = reader.read_u64(ref_arr.data + (i as u64) * 8) else {
                        continue;
                    };
                    if !is_valid_user_range(tex_ptr, 0x168) {
                        continue;
                    }
                    let tex_name =
                        read_object_name(reader, exe_base, tex_ptr).unwrap_or_default();
                    if !texture_is_srgb_albedo(reader, exe_base, tex_ptr) {
                        continue;
                    }
                    let score = score_albedo_candidate("", &tex_name);
                    if score > best_tex_score && score > 0 {
                        best_tex_score = score;
                        out.albedo_texture_ptr = tex_ptr;
                        out.texture_name = tex_name;
                    }
                }
            }
        }

        if is_base_mat {
            if !has_blend_override {
                if let Some(bm) = reader.read_u8(cur + MAT_BLEND_MODE) {
                    out.blend_mode = decode_blend_mode(bm);
                }
            }
            if !has_two_sided_override {
                if let Some(b) = reader.read_u8(cur + MAT_TWO_SIDED) {
                    out.two_sided = (b & MAT_TWO_SIDED_MASK) != 0;
                }
            }
            if !has_clip_override {
                if let Some(clip) = reader.read_f32(cur + MAT_OPACITY_MASK_CLIP) {
                    if clip.is_finite() && (0.0..=1.0).contains(&clip) {
                        out.opacity_mask_clip = clip;
                    }
                }
            }
            break;
        }

        if is_instance {
            let next = reader.read_u64(cur + MAT_INSTANCE_PARENT).unwrap_or(0);
            if next == 0 || next == cur {
                break;
            }
            cur = next;
        } else {
            break;
        }
    }

    out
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
pub fn resolve_pixel_format(
    reader: &impl MemoryReader,
    exe_base: u64,
    pixel_format: u32,
) -> Option<PixelFormatKind> {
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
        PixelFormatKind::Bc2
        | PixelFormatKind::Bc3
        | PixelFormatKind::Bc5
        | PixelFormatKind::Bc7 => w.div_ceil(4) * h.div_ceil(4) * 16,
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
    (size > 0 && size <= 16 * 1024 * 1024).then_some(size)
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
                type BulkGetCopy = unsafe extern "system" fn(
                    *const core::ffi::c_void,
                    *mut *mut core::ffi::c_void,
                    u8,
                );
                let get_copy: BulkGetCopy = unsafe { core::mem::transmute(fn_addr as usize) };
                let mut dst_ptr = out.as_mut_ptr().cast::<core::ffi::c_void>();
                unsafe {
                    get_copy(bulk_base as *const core::ffi::c_void, &mut dst_ptr, 0);
                }
                let untouched = out.len() >= 4
                    && out
                        .chunks_exact(4)
                        .all(|c| c == [0xDE, 0xAD, 0xBE, 0xEF]);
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
        Some(lookup(tile_index.saturating_add(layer_index)))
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
        PixelFormatKind::Bc2
        | PixelFormatKind::Bc3
        | PixelFormatKind::Bc5
        | PixelFormatKind::Bc7 => Some((4, 16)),
        PixelFormatKind::Bgra8 | PixelFormatKind::Rgba8 => Some((1, 4)),
        PixelFormatKind::G8 => Some((1, 1)),
        PixelFormatKind::G16 => Some((1, 2)),
    }
}

/// Decodes layer 0 (albedo) of a UE5 Virtual Texture (`FVirtualTextureBuiltData` at
/// `FTexturePlatformData + 0x28`), stitching border-cropped Morton-ordered tiles into a
/// contiguous BC1/BC2/BC3/BC7/RGBA8/BGRA8 mip up to `max_dim`.
pub fn read_virtual_texture_mip(
    reader: &impl MemoryReader,
    exe_base: u64,
    vt_ptr: u64,
    max_dim: u32,
) -> Option<TextureMipData> {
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
    // For multi-block UDIM VTs (e.g. T_Human_Male_BC 20480x8192 = 5x2 blocks of 4096x4096),
    // decode UDIM block (0, 0) which corresponds to standard UV [0..1, 0..1].
    let block_w = (width / w_blocks).max(1);
    let block_h = (height / h_blocks).max(1);

    let layer0_fmt_id = u32::from(reader.read_u8(vt_ptr + VT_LAYER_TYPES)?);
    let format = resolve_pixel_format(reader, exe_base, layer0_fmt_id)?;
    let (block_dim, block_bytes) = pixel_format_block_layout(format)?;
    let padded_tile = tile_size.checked_add(tile_border.checked_mul(2)?)?;
    if tile_size % block_dim != 0 || tile_border % block_dim != 0 || padded_tile % block_dim != 0 {
        return None;
    }

    let chunks_hdr = reader.read_tarray_header(vt_ptr + VT_CHUNKS)?;
    if !(1..=64).contains(&chunks_hdr.num) {
        return None;
    }
    let chunk_index_per_mip = read_u32_tarray(reader, vt_ptr + VT_CHUNK_INDEX_PER_MIP, 32)?;
    let tile_offset_in_chunk = read_u32_tarray(reader, vt_ptr + VT_TILE_OFFSET_IN_CHUNK, 1 << 18)
        .unwrap_or_default();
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
    let border_blocks = (tile_border / block_dim) as usize;

    // Try mips from highest-res <= max_dim downward so we pick the crispest available mip.
    for v_level in 0..num_mips {
        let mip_w = (block_w >> v_level).max(1);
        let mip_h = (block_h >> v_level).max(1);
        if mip_w > max_dim || mip_h > max_dim {
            continue;
        }
        if mip_w < block_dim || mip_h < block_dim || mip_w % block_dim != 0 || mip_h % block_dim != 0 {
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
        let chunk_size_in_bytes = reader.read_u32_le(chunk_addr + VT_CHUNK_SIZE_IN_BYTES)?;
        let codec0 = reader.read_u8(chunk_addr + VT_CHUNK_CODEC_TYPE).unwrap_or(4);

        // Handle solid-color VT codecs (0=Black, 1=OpaqueBlack, 2=White, 3=Flat).
        if codec0 <= 3 {
            let rgba: [u8; 4] = match codec0 {
                0 => [0, 0, 0, 0],
                1 => [0, 0, 0, 255],
                2 => [255, 255, 255, 255],
                _ => {
                    let mut raw = [0u8; 16];
                    if reader.read_bytes(vt_ptr + VT_LAYER_FALLBACK_COLORS, &mut raw) {
                        let to_srgb = |lin: f32| -> u8 {
                            (lin.clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0).round() as u8
                        };
                        let f = |i: usize| f32::from_le_bytes(raw[i * 4..i * 4 + 4].try_into().unwrap());
                        [to_srgb(f(0)), to_srgb(f(1)), to_srgb(f(2)), (f(3).clamp(0.0, 1.0) * 255.0).round() as u8]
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
        if codec0 != 4 {
            continue;
        }
        let Some(chunk_bytes) = read_bulk_data_bytes(reader, exe_base, chunk_addr, 8 * 1024 * 1024)
        else {
            continue;
        };

        let (v2_addresses, v2_offsets) = if tile_offset_in_chunk.is_empty() {
            if v_level >= tile_offset_data_hdr.num {
                continue;
            }
            let tod = tile_offset_data_hdr.data + u64::from(v_level) * VT_TILE_OFFSET_DATA_STRIDE;
            let Some(addrs) = read_u32_tarray(reader, tod + VT_TILE_OFFSET_ADDRESSES, 1 << 16)
            else {
                continue;
            };
            let Some(offs) = read_u32_tarray(reader, tod + VT_TILE_OFFSET_OFFSETS, 1 << 16) else {
                continue;
            };
            (addrs, offs)
        } else {
            (Vec::new(), Vec::new())
        };

        let tiles_x = mip_w.div_ceil(tile_size);
        let tiles_y = mip_h.div_ceil(tile_size);
        let dst_blocks_x = (mip_w / block_dim) as usize;
        let dst_blocks_y = (mip_h / block_dim) as usize;
        let dst_row_bytes = dst_blocks_x * block_bytes;
        let mut out_bytes = vec![0u8; dst_blocks_y * dst_row_bytes];
        let mut valid_tiles = 0u32;

        for ty in 0..tiles_y {
            for tx in 0..tiles_x {
                let v_addr = morton_encode_2d(tx, ty);
                let Some(tile_off) = vt_get_tile_offset(
                    num_layers,
                    v_level,
                    v_addr,
                    0,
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
                let copy_w = (mip_w - tx * tile_size).min(tile_size);
                let copy_h = (mip_h - ty * tile_size).min(tile_size);
                let copy_bx = (copy_w / block_dim) as usize;
                let copy_by = (copy_h / block_dim) as usize;
                let copy_row_bytes = copy_bx * block_bytes;
                let dst_bx0 = ((tx * tile_size) / block_dim) as usize;
                let dst_by0 = ((ty * tile_size) / block_dim) as usize;

                for by in 0..copy_by {
                    let src_off = tile_off
                        + (border_blocks + by) * src_row_bytes
                        + border_blocks * block_bytes;
                    let dst_off = (dst_by0 + by) * dst_row_bytes + dst_bx0 * block_bytes;
                    out_bytes[dst_off..dst_off + copy_row_bytes]
                        .copy_from_slice(&chunk_bytes[src_off..src_off + copy_row_bytes]);
                }
                valid_tiles += 1;
            }
        }
        if valid_tiles > 0 {
            return Some(TextureMipData {
                width: mip_w,
                height: mip_h,
                format,
                bytes: out_bytes,
            });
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
        if let Some(vt_mip) = read_virtual_texture_mip(reader, exe_base, vt_ptr, max_dim) {
            return Some((vt_mip, true));
        }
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
            if let Some(mut bytes) = read_bulk_data_bytes(reader, exe_base, mip, 4 * 1024 * 1024) {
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
        if let Some(mut bytes) = read_bulk_data_bytes(reader, exe_base, mip, 8 * 1024 * 1024) {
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
