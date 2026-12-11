//! Persistent material metadata, multi-channel PBR (`Albedo`/`Normal`/`ORM`/`Emissive`/`Subsurface`)
//! cache, and non-VT + Virtual Texture (`FVirtualTextureBuiltData`) GPU texture upload cache.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

use ark_material_bridge::{
    translate_material, MaterialFeatureFlags, MaterialSlot, MaterialTableBuilder, OrmChannelSwizzle,
    RawUeMaterialSnapshot, TextureCompression, TexturePixelFormat, TextureSlot, TranslatedMaterial, UeBlendMode,
    UeShadingModel, UniversalMaterialGpu,
};
use ark_ue_bridge::extract::is_valid_user_range;
#[cfg(test)]
use ark_ue_bridge::live_mesh::iostore_bulk::IoStoreBulkReader;
use ark_ue_bridge::live_mesh::material_vt::{
    decode_mip_to_rgba8, decode_normal_mip_to_rgba8, read_texture2d_mip_layer_ex, read_texture2d_vt_info,
    resolve_material_pbr, resolve_pixel_format, summarize_albedo_mip, summarize_emissive_mip, summarize_orm_mip,
    AlbedoMipSummary, OrmChannelLayout, OrmChannelSummary, ResolvedMaterialPbr, ShadingModelKind,
    MAT_INSTANCE_DOUBLE_VECTOR_PARAMS, MAT_INSTANCE_NANITE_OVERRIDE, MAT_INSTANCE_PARENT, MAT_INSTANCE_SCALAR_PARAMS,
    MAT_INSTANCE_TEXTURE_PARAMS, MAT_INSTANCE_VECTOR_PARAMS, MAT_INTERFACE_REFERENCED_DEFAULT_TEXTURES,
    MAT_NANITE_OVERRIDE, PLATFORM_DATA_VT_DATA, SCALAR_PARAM_STRIDE,
};
use ark_ue_bridge::live_mesh::{read_fname, read_object_name, BlendModeKind, PixelFormatKind, TextureMipData};
use ark_ue_bridge::{MemoryReader, RawProcessMemory};
use ark_vk_renderer::live::{LiveInstance, LiveMaterialBinding, LiveTextureFormat, LiveTextureUpload};

use super::cache_mesh::oodle_iostore;
use super::cache_mesh::CachedMeshMeta;
use super::{Affine, LiveState, MAX_TEXTURE_DIM};

// Binary-verified UE 5.8.3 UTexture / UMaterialInstance parameter offsets (`ArkAscended.exe` 98.15).
const TEX_COMPRESSION_SETTINGS: u64 = 0x100;
const TEX_SRGB: u64 = 0x10E;
const TEX2D_PLATFORM_DATA: u64 = 0x160;
const PLATFORM_DATA_PIXEL_FORMAT: u64 = 0x0C;
const TEXTURE_PARAM_STRIDE: u64 = 0x28;
const VECTOR_PARAM_STRIDE: u64 = 0x30;
const DOUBLE_VECTOR_PARAM_STRIDE: u64 = 0x40;

/// Minimum texture dimension below which a CPU-resident mip is considered a degraded mip-tail
/// and eligible for an IoStore 512–1024 px upgrade.
const IOSTORE_UPGRADE_MIN_DIM: u32 = 256;

/// Persisted upload metadata keyed by GPU texture key so sibling materials hitting
/// `backend.has_texture(key)` retain exact decoded dimensions, pixel format, VT flag, and
/// optional albedo summary (prevents `[0, 0]` -> `1x1` `MipDegraded` audit regression on shared
/// maps like `T_Rock_01_Albedo`).
#[derive(Clone, Copy, Debug, PartialEq)]
struct UploadedTexMeta {
    width: u32,
    height: u32,
    format: PixelFormatKind,
    is_vt: bool,
    albedo_summary: Option<AlbedoMipSummary>,
}

static UPLOADED_TEX_META: OnceLock<Mutex<HashMap<u64, UploadedTexMeta>>> = OnceLock::new();

fn uploaded_tex_meta_map() -> &'static Mutex<HashMap<u64, UploadedTexMeta>> {
    UPLOADED_TEX_META.get_or_init(|| Mutex::new(HashMap::new()))
}

fn record_uploaded_tex_meta(key: u64, width: u32, height: u32, format: PixelFormatKind, is_vt: bool) {
    record_uploaded_tex_meta_with_summary(key, width, height, format, is_vt, None);
}

fn record_uploaded_tex_meta_with_summary(
    key: u64,
    width: u32,
    height: u32,
    format: PixelFormatKind,
    is_vt: bool,
    albedo_summary: Option<AlbedoMipSummary>,
) {
    if let Ok(mut map) = uploaded_tex_meta_map().lock() {
        map.insert(
            key,
            UploadedTexMeta {
                width,
                height,
                format,
                is_vt,
                albedo_summary,
            },
        );
    }
}

fn lookup_uploaded_tex_meta(key: u64) -> Option<UploadedTexMeta> {
    uploaded_tex_meta_map()
        .lock()
        .ok()
        .and_then(|map| map.get(&key).copied())
}

/// Resolves a `UTexture2D*` mip (CPU-resident fast path -> IoStore `.utoc`/`.ucas` fallback
/// when unreadable or degraded `< 256 px`).
fn resolve_texture_mip_with_fallback<R: MemoryReader, F>(
    reader: &R,
    exe_base: u64,
    tex_ptr: u64,
    layer_index: u32,
    max_dim: u32,
    mut try_iostore: F,
) -> Option<(TextureMipData, bool)>
where
    F: FnMut(&R, u64, u64, u32, u32) -> Option<(TextureMipData, bool)>,
{
    let cpu = read_texture2d_mip_layer_ex(reader, exe_base, tex_ptr, layer_index, max_dim);
    let needs_iostore = match &cpu {
        None => true,
        Some((mip, _)) => mip.width < IOSTORE_UPGRADE_MIN_DIM || mip.height < IOSTORE_UPGRADE_MIN_DIM,
    };
    if !needs_iostore {
        return cpu;
    }
    match (cpu, try_iostore(reader, exe_base, tex_ptr, layer_index, max_dim)) {
        (None, io) => io,
        (Some((cpu_mip, cpu_vt)), Some((io_mip, io_vt))) => {
            if io_mip.width > cpu_mip.width || io_mip.height > cpu_mip.height {
                Some((io_mip, io_vt))
            } else {
                Some((cpu_mip, cpu_vt))
            }
        }
        (cpu_opt, None) => cpu_opt,
    }
}

/// Returns `true` if a texture object name is a Runtime Virtual Texture placeholder
/// (`T_RVT_Default`), Pivot Painter 2.0 wind data map (`*_PivotPos_*`, `*_TipPos_*`), landscape
/// utility `Heightmap`/`Weightmap`, UltraDynamicSky weather `Ripple_Sheet`, `UTexture2DArray`
/// (`TA_NewGrass_*`), or engine default utility texture that must never hijack PBR Albedo /
/// Normal / ORM / Emissive channels or count as `E003` `1x1` failures.
pub(super) fn is_non_pbr_placeholder_texture(tex_name: &str) -> bool {
    let t = tex_name.to_ascii_lowercase();
    if t.is_empty() {
        return false;
    }
    if t.starts_with("ta_") {
        return true;
    }
    for bad in [
        "t_rvt_default",
        "rvt_default",
        "runtimevirtual",
        "vt_landscape",
        "pivotpos",
        "tippos",
        "pivotpainter",
        "parentindex",
        "random0-1",
        "random0_1",
        "eyemidplane",
        "defaulttexture",
        "default_n",
        "defaultnormal",
        "flatnormal",
        "default_orm",
        "defaultmask",
        "defaultdiffuse",
        "blendfunc_",
        "whitetexture",
        "blacktexture",
        "rvt_",
        "_rvt",
        "heightmap",
        "weightmap",
        "ripple_sheet",
        "ripplesheet",
        "rain_ripple",
        "rainripple",
        "texturearray",
        "cloudnoise",
        "cloud_noise",
    ] {
        if t.contains(bad) {
            return true;
        }
    }
    false
}

fn is_non_pbr_placeholder_param(param_name: &str) -> bool {
    let p = param_name.to_ascii_lowercase();
    if p.is_empty() {
        return false;
    }
    for bad in [
        "rvt",
        "runtimevirtual",
        "pivotpos",
        "tippos",
        "pivotpainter",
        "parentindex",
        "wind",
        "flow",
        "weight",
        "splat",
        "lut",
        "sdf",
        "noise",
        "caustic",
        "shadow",
        "lightmap",
        "ripple",
        "rain",
        "puddle",
        "heightmap",
        "weightmap",
        "texturearray",
    ] {
        if p.contains(bad) {
            return true;
        }
    }
    false
}

/// Checks whether a `UTexture2D*` exposes a decodable BC1–BC7 / RGBA8 / BGRA8 / G8 / G16 format
/// (or a valid VT layer format), automatically filtering out HDR float32/float16 Pivot Painter
/// textures (`PF_FloatRGBA` / `PF_A32B32G32R32F`) and null-PlatformData RVT placeholders.
fn texture_has_decodable_format<R: MemoryReader>(reader: &R, exe_base: u64, tex_ptr: u64) -> bool {
    if !is_valid_user_range(tex_ptr, 0x168) {
        return false;
    }
    let Some(platform) = reader
        .read_u64(tex_ptr + TEX2D_PLATFORM_DATA)
        .filter(|&p| is_valid_user_range(p, 0x38))
    else {
        return false;
    };
    let vt_ptr = reader.read_u64(platform + PLATFORM_DATA_VT_DATA).unwrap_or(0);
    if vt_ptr != 0 {
        return read_texture2d_vt_info(reader, exe_base, tex_ptr).is_some_and(|vt| {
            vt.layer_formats
                .iter()
                .take(vt.num_layers.min(8) as usize)
                .any(Option::is_some)
        });
    }
    let Some(fmt_id) = reader.read_u8(platform + PLATFORM_DATA_PIXEL_FORMAT) else {
        return false;
    };
    resolve_pixel_format(reader, exe_base, u32::from(fmt_id)).is_some()
}

fn read_tex_flags_local<R: MemoryReader>(reader: &R, exe_base: u64, tex_ptr: u64) -> (Option<bool>, u8) {
    let comp = reader.read_u8(tex_ptr + TEX_COMPRESSION_SETTINGS).unwrap_or(0);
    let srgb_raw = reader.read_u8(tex_ptr + TEX_SRGB);
    if exe_base == 0 {
        match (srgb_raw, comp) {
            (Some(b), _) if (b & 0x01) != 0 => (Some(true), comp),
            (_, c) if c == 1 || c == 2 || c == 3 || c == 8 => (Some(false), c),
            _ => (None, comp),
        }
    } else {
        (srgb_raw.map(|b| (b & 0x01) != 0), comp)
    }
}

fn detect_recovery_orm_layout(p: &str, t: &str) -> OrmChannelLayout {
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

fn score_recovery_normal(param_name: &str, tex_name: &str, comp: u8, is_srgb: Option<bool>) -> i32 {
    if is_non_pbr_placeholder_texture(tex_name) || is_non_pbr_placeholder_param(param_name) {
        return -200;
    }
    if is_srgb == Some(true) && comp != 1 {
        return -150;
    }
    let p = param_name.to_ascii_lowercase();
    let t = tex_name.to_ascii_lowercase();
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
    ] {
        if p.contains(bad) || t.contains(bad) {
            return -120;
        }
    }
    let mut score = if comp == 1 { 100 } else { 0 };
    for good in ["normal", "_nrm", "_nor", "_nm", "bump"] {
        if p.contains(good) {
            score += 80;
        }
        if t.contains(good) {
            score += 60;
        }
    }
    if t.ends_with("_n") || t.ends_with("_vt_n") || t.contains("_n_") || p == "n" || p == "normalmap" {
        score += 70;
    }
    // Prefer primary rock/bark normals over detail/macro layers, while still allowing
    // DetailNormal / MacroNormal / Layer1_Normal to recover when primary normal is absent.
    for secondary in ["detail", "micro", "macro", "layer2", "layer3", "layer_2", "layer_3"] {
        if p.contains(secondary) {
            score -= 15;
        }
    }
    score
}

fn score_recovery_orm(param_name: &str, tex_name: &str, comp: u8, is_srgb: Option<bool>) -> (i32, OrmChannelLayout) {
    let p = param_name.to_ascii_lowercase();
    let t = tex_name.to_ascii_lowercase();
    let layout = detect_recovery_orm_layout(&p, &t);
    if is_non_pbr_placeholder_texture(tex_name) || is_non_pbr_placeholder_param(param_name) {
        return (-200, layout);
    }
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
        "displacement",
        "height",
        "ripple",
        "rain",
        "puddle",
        "foam",
        "caustic",
        "cloud",
        "noise",
    ] {
        if p.contains(bad) || t.contains(bad) {
            return (-120, layout);
        }
    }
    let mut score = match comp {
        2 => 80, // TC_Masks
        3 => 45, // TC_Grayscale (roughness/AO mask)
        _ => 0,
    };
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
        "layered",
        "_comp",
        "mask",
        "spec",
        "_material",
    ] {
        if p.contains(good) {
            score += 75;
        }
        if t.contains(good) {
            score += 60;
        }
    }
    if t.ends_with("_orm")
        || t.ends_with("_ord")
        || t.ends_with("_arm")
        || t.ends_with("_mra")
        || t.ends_with("_rma")
        || t.ends_with("_r")
        || t.ends_with("_m")
        || t.ends_with("_l")
        || t.ends_with("_s")
        || t.ends_with("_ma")
        || t.ends_with("_material")
        || t.ends_with("_cho")
        || t.ends_with("_ao")
        || t.ends_with("_vt_orm")
        || t.ends_with("_vt_ord")
        || t.ends_with("_vt_r")
        || t.ends_with("_vt_l")
        || p == "orm"
        || p == "ord"
        || p == "arm"
        || p == "mra"
        || p == "roughness"
        || p == "roughnessmap"
    {
        score += 65;
    }
    for secondary in ["detail", "micro", "layer2", "layer3", "layer_2", "layer_3"] {
        if p.contains(secondary) {
            score -= 15;
        }
    }
    (score, layout)
}

fn score_recovery_albedo(param_name: &str, tex_name: &str, comp: u8, is_srgb: Option<bool>) -> i32 {
    if is_non_pbr_placeholder_texture(tex_name) || is_non_pbr_placeholder_param(param_name) {
        return -200;
    }
    if !matches!(comp, 0 | 7 | 11 | 13) || is_srgb == Some(false) {
        return -150;
    }
    let p = param_name.to_ascii_lowercase();
    let t = tex_name.to_ascii_lowercase();
    for bad in [
        "normal",
        "_nrm",
        "_nor",
        "_nm",
        "bump",
        "rough",
        "metal",
        "_orm",
        "_ord",
        "_arm",
        "_mra",
        "_rma",
        "emissive",
        "opacity",
        "subsurface",
        "sss",
        "mask",
    ] {
        if p.contains(bad) || t.contains(bad) {
            return -120;
        }
    }
    let mut score = 20;
    for good in [
        "basecolor",
        "base_color",
        "albedo",
        "diffuse",
        "color",
        "rock",
        "bark",
        "palm",
    ] {
        if p.contains(good) {
            score += 60;
        }
        if t.contains(good) {
            score += 35;
        }
    }
    if t.ends_with("_d") || t.ends_with("_bc") || t.ends_with("_albedo") || t.ends_with("_vt_d") {
        score += 45;
    }
    score
}

/// Additional parent-chain metadata extracted alongside PBR channel recovery so
/// `ark-material-bridge` sees the full `UMaterialInstance` parent hierarchy, scalar tiling /
/// world-aligned parameters, and rock triplanar semantics.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct RecoveredMaterialExtras {
    pub(super) parent_names: Vec<String>,
    pub(super) scalar_params: Vec<(String, f32, u8)>,
    pub(super) force_triplanar: bool,
}

fn score_recovery_color_tint(param_name: &str) -> i32 {
    let p = param_name.to_ascii_lowercase();
    if p.is_empty() {
        return -100;
    }
    for bad in [
        "emissive",
        "emission",
        "glow",
        "subsurface",
        "sss",
        "transluc",
        "scatter",
        "backlit",
        "specular",
        "fresnel",
        "normal",
        "rough",
        "metal",
        "mask",
        "wind",
        "uv",
        "offset",
        "scale",
        "tiling",
        "layer2",
        "layer3",
        "layer_2",
        "layer_3",
        "moss",
        "snow",
        "wet",
        "puddle",
        "detail",
        "rim",
        "fog",
        "water",
        "foam",
        "shadow",
        "ambient",
        "ao",
        "height",
        "pivot",
        "channel",
    ] {
        if p.contains(bad) {
            return -100;
        }
    }
    for high in [
        "basecolor",
        "base_color",
        "albedotint",
        "albedo_tint",
        "colortint",
        "color_tint",
        "rockcolor",
        "rock_color",
        "rocktint",
        "rock_tint",
        "cliffcolor",
        "stonecolor",
        "primarycolor",
        "maincolor",
        "diffusetint",
        "diffuse_tint",
    ] {
        if p.contains(high) {
            return 100;
        }
    }
    for med in [
        "color_01", "color01", "color_1", "color1", "color_a", "tint_01", "tint01", "tint_1", "tint1", "tint_a",
        "albedo", "diffuse",
    ] {
        if p.contains(med) {
            return 75;
        }
    }
    if p == "tint" || p == "color" || p.ends_with("_tint") || p.ends_with("_color") {
        return 55;
    }
    0
}

fn is_achromatic_near_white(c: [f32; 4]) -> bool {
    let max_c = c[0].max(c[1]).max(c[2]);
    let min_c = c[0].min(c[1]).min(c[2]);
    let sat = (max_c - min_c) / max_c.max(1e-4);
    sat < 0.08 && min_c >= 0.85
}

/// Saturation-only achromatic test (any brightness level). Stage 3.1: an authored
/// mid-grey UE5 vector parameter such as `[0.8, 0.8, 0.8]` on `MI_Shared_Rocks` is
/// still neutral — it must not block warm-sandstone calibration the way the
/// near-white-only test did.
fn is_achromatic(c: [f32; 4]) -> bool {
    if !c[0].is_finite() || !c[1].is_finite() || !c[2].is_finite() {
        return false;
    }
    let max_c = c[0].max(c[1]).max(c[2]);
    let min_c = c[0].min(c[1]).min(c[2]);
    (max_c - min_c) / max_c.max(1e-4) < 0.08
}

/// Returns `true` for shared/tileable rock materials (`MI_Shared_Rocks`, `T_Rock_01_Albedo`,
/// `WorldAligned` cliff masters) whose base texture is a repeating tileable surface intended
/// for world-space triplanar mapping rather than stretched 1x cliff UVs.
pub(super) fn is_tileable_world_aligned_rock_material(mat_name: &str, tex_name: &str, parent_names: &[String]) -> bool {
    let m = mat_name.to_ascii_lowercase();
    let t = tex_name.to_ascii_lowercase();
    let any_parent_triplanar = parent_names.iter().any(|p| {
        let lp = p.to_ascii_lowercase();
        lp.contains("worldaligned")
            || lp.contains("world_aligned")
            || lp.contains("triplanar")
            || lp.contains("shared_rock")
            || lp.contains("sharedrock")
    });
    if any_parent_triplanar
        || m.contains("worldaligned")
        || m.contains("world_aligned")
        || m.contains("triplanar")
        || m.contains("shared_rocks")
        || m.contains("shared_beachrocks")
        || m.contains("sharedrock")
        || m.contains("inst_smallrocks")
        || m.contains("riverrocks")
    {
        return true;
    }
    t.contains("t_rock_01_albedo")
        || t.contains("t_rock_02_albedo")
        || t.contains("t_rock_03_albedo")
        || t.contains("t_tiledrock")
}

/// Returns `true` when a material represents warm sunlit Island cliffs/boulders/sandstone
/// (excluding snow/ice/volcanic/obsidian/metal/crystal/coral/ruin surfaces, and underwater
/// surfaces other than the named coastal boulders `UnderWaterRock_*` / `CoastalRock_*`).
pub(super) fn is_warm_island_rock_material(mat_name: &str, tex_name: &str, parent_names: &[String]) -> bool {
    let mut combined = mat_name.to_ascii_lowercase();
    combined.push(' ');
    combined.push_str(&tex_name.to_ascii_lowercase());
    for p in parent_names {
        combined.push(' ');
        combined.push_str(&p.to_ascii_lowercase());
    }
    // Coastal beach boulders (`UnderWaterRock_01` at the Island shoreline) are warm
    // sunlit rock despite the `UnderWater` prefix; only the underwater/ocean exclusions
    // are waived for them — snow/coral/etc. below still reject.
    let is_coastal_warm_rock = combined.contains("underwaterrock")
        || combined.contains("underwater_rock")
        || combined.contains("coastalrock")
        || combined.contains("coastal_rock")
        || combined.contains("rock_0");
    for exclude in [
        "snow",
        "ice",
        "glacier",
        "frost",
        "lava",
        "magma",
        "volcan",
        "obsidian",
        "basalt",
        "ash",
        "charcoal",
        "cave",
        "underwater",
        "ocean",
        "coral",
        "metal",
        "iron",
        "crystal",
        "element",
        "tek",
        "obelisk",
        "boss",
        "ruin",
        "marble",
        "concrete",
        "brick",
        "chalk",
    ] {
        if is_coastal_warm_rock && (exclude == "underwater" || exclude == "ocean") {
            continue;
        }
        if combined.contains(exclude) {
            return false;
        }
    }
    combined.contains("underwaterrock")
        || combined.contains("underwater_rock")
        || combined.contains("coastalrock")
        || combined.contains("coastal_rock")
        || combined.contains("rock_0")
        || combined.contains("shared_rocks")
        || combined.contains("beachrocks")
        || combined.contains("smallrocks")
        || combined.contains("riverrocks")
        || combined.contains("t_rock_01_albedo")
        || combined.contains("t_rock_02_albedo")
        || combined.contains("t_rock_03_albedo")
        || combined.contains("t_tiledrock")
        || combined.contains("sandstone")
        || combined.contains("cliff")
        || combined.contains("boulder")
}

/// Calibrated linear warm sandstone tint for achromatic tileable Island rock bases
/// (`T_Rock_01_Albedo` on `MI_Shared_Rocks`) when UE5's material graph computes its warm
/// world-space blend in shader nodes rather than exposing a chromatic `FVectorParameterValue`.
pub(super) const WARM_ISLAND_SANDSTONE_TINT: [f32; 4] = [1.0, 0.72, 0.42, 1.0];

/// Applies [`WARM_ISLAND_SANDSTONE_TINT`] ONLY when:
/// - the material is a warm Island rock surface (`MI_Shared_Rocks` / `T_Rock_01_Albedo`),
/// - no chromatic UE5 vector tint was authored (either `None` or near-white `[1, 1, 1]`), and
/// - the decoded albedo mip is achromatic grey (`saturation < 0.16`, `mean_luma >= 0.18`).
///
/// Explicitly preserves any chromatic tint authored in UE5 `VectorParameterValues` and never
/// alters already-warm sandstone textures or non-rock materials.
pub(super) fn maybe_calibrate_neutral_rock_tint(
    resolved: &mut ResolvedMaterialPbr,
    extras: &RecoveredMaterialExtras,
    is_foliage: bool,
    is_obelisk: bool,
    albedo_summary: Option<AlbedoMipSummary>,
) -> bool {
    if is_foliage || is_obelisk {
        return false;
    }
    if !is_warm_island_rock_material(
        &resolved.base.material_name,
        &resolved.base.texture_name,
        &extras.parent_names,
    ) {
        return false;
    }
    let tint_is_neutral =
        resolved.color_tint.is_none_or(is_achromatic) && resolved.base.base_color.is_none_or(is_achromatic);
    if !tint_is_neutral {
        return false;
    }
    let albedo_is_neutral_grey = albedo_summary.is_some_and(|s| {
        let luma = 0.299 * s.mean_rgb[0] + 0.587 * s.mean_rgb[1] + 0.114 * s.mean_rgb[2];
        s.saturation < 0.16 && luma >= 0.18
    });
    if !albedo_is_neutral_grey {
        return false;
    }
    resolved.color_tint = Some(WARM_ISLAND_SANDSTONE_TINT);
    true
}

/// Sanitizes placeholder / non-PBR texture bindings (`T_RVT_Default`, Pivot Painter `PivotPos` /
/// `TipPos` HDR float maps, `Heightmap`, `TA_NewGrass_*`, `Ripple_Sheet`) across ALL 5 channels
/// and walks the full `UMaterialInstance` parent chain, `NaniteOverrideMaterial`, and
/// `ReferencedDefaultTextures` to recover real Normal, ORM, Albedo, Subsurface, ColorTint,
/// parent names, and scalar tiling parameters for rock cliffs (`MI_Shared_Rocks`) and palms
/// (`MI_BigPalm_cut_surface`, `MI_BigPalm_Bark`, `MI_BigPalm_Leaves`).
pub(super) fn recover_material_pbr_channels<R: MemoryReader>(
    reader: &R,
    exe_base: u64,
    mat_ptr: u64,
    resolved: &mut ResolvedMaterialPbr,
) -> RecoveredMaterialExtras {
    // 1. Evict non-PBR placeholder / unreadable HDR float maps from ALL 5 channels so they
    //    never hijack PBR bindings or register as E003 1x1 texture failures.
    if resolved.normal_texture_ptr != 0
        && (is_non_pbr_placeholder_texture(&resolved.normal_texture_name)
            || !texture_has_decodable_format(reader, exe_base, resolved.normal_texture_ptr))
    {
        resolved.normal_texture_ptr = 0;
        resolved.normal_texture_name.clear();
    }
    if resolved.orm_texture_ptr != 0
        && (is_non_pbr_placeholder_texture(&resolved.orm_texture_name)
            || !texture_has_decodable_format(reader, exe_base, resolved.orm_texture_ptr))
    {
        resolved.orm_texture_ptr = 0;
        resolved.orm_texture_name.clear();
    }
    if resolved.base.albedo_texture_ptr != 0
        && (is_non_pbr_placeholder_texture(&resolved.base.texture_name)
            || !texture_has_decodable_format(reader, exe_base, resolved.base.albedo_texture_ptr))
    {
        resolved.base.albedo_texture_ptr = 0;
        resolved.base.texture_name.clear();
    }
    if resolved.emissive_texture_ptr != 0
        && (is_non_pbr_placeholder_texture(&resolved.emissive_texture_name)
            || !texture_has_decodable_format(reader, exe_base, resolved.emissive_texture_ptr))
    {
        resolved.emissive_texture_ptr = 0;
        resolved.emissive_texture_name.clear();
    }
    if resolved.subsurface_texture_ptr != 0
        && (is_non_pbr_placeholder_texture(&resolved.subsurface_texture_name)
            || !texture_has_decodable_format(reader, exe_base, resolved.subsurface_texture_ptr))
    {
        resolved.subsurface_texture_ptr = 0;
        resolved.subsurface_texture_name.clear();
    }

    let need_albedo = resolved.base.albedo_texture_ptr == 0;
    let need_normal = resolved.normal_texture_ptr == 0 && resolved.switch_use_normal != Some(false);
    let need_orm = resolved.orm_texture_ptr == 0 && resolved.switch_use_orm != Some(false);
    let need_sss = resolved.subsurface_color.is_none() && resolved.switch_use_subsurface != Some(false);
    let need_tint =
        resolved.color_tint.is_none_or(is_achromatic_near_white) && resolved.switch_use_color_tint != Some(false);

    let mut extras = RecoveredMaterialExtras::default();
    let mut best_albedo = (0i32, 0u64, String::new());
    let mut best_normal = (0i32, 0u64, String::new());
    let mut best_orm = (0i32, 0u64, String::new(), OrmChannelLayout::Orm);
    let mut best_sss: Option<(i32, [f32; 4])> = None;
    let mut best_tint: Option<(i32, [f32; 4])> = None;

    let mut visited: HashSet<u64> = HashSet::new();
    let mut queue: Vec<(u64, u32)> = vec![(mat_ptr, 0)];

    let mut qi = 0usize;
    while qi < queue.len() && visited.len() < 24 {
        let (cur, depth) = queue[qi];
        qi += 1;
        if !is_valid_user_range(cur, 0x1E8) || !visited.insert(cur) {
            continue;
        }
        if depth > 0 {
            if let Some(name) = read_object_name(reader, exe_base, cur).filter(|s| !s.is_empty()) {
                extras.parent_names.push(name);
            }
        }
        let depth_bonus = (16 - depth as i32).max(0) * 6;
        let chain_depth_u8 = depth.min(u8::MAX as u32) as u8;

        // Collect ScalarParameterValues (+0x1F0, stride 0x24) for triplanar/world-scale/tiling.
        if is_valid_user_range(cur, (MAT_INSTANCE_SCALAR_PARAMS + 0x10) as usize) {
            if let Some(sc_arr) = reader.read_tarray_header(cur + MAT_INSTANCE_SCALAR_PARAMS) {
                let count = (sc_arr.num as usize).min(128);
                for i in 0..count {
                    let elem = sc_arr.data + (i as u64) * SCALAR_PARAM_STRIDE;
                    let param_idx = reader.read_i32(elem).unwrap_or(0) as u32;
                    let Some(pname) = read_fname(reader, exe_base, param_idx) else {
                        continue;
                    };
                    if let Some(val) = reader.read_f32(elem + 0x10) {
                        if val.is_finite() && extras.scalar_params.len() < 96 {
                            extras.scalar_params.push((pname, val, chain_depth_u8));
                        }
                    }
                }
            }
        }

        // Inspect TextureParameterValues (+0x220) if present on this UMaterialInstance.
        if (need_albedo || need_normal || need_orm)
            && is_valid_user_range(cur, (MAT_INSTANCE_TEXTURE_PARAMS + 0x10) as usize)
        {
            if let Some(tex_arr) = reader.read_tarray_header(cur + MAT_INSTANCE_TEXTURE_PARAMS) {
                let count = (tex_arr.num as usize).min(128);
                for i in 0..count {
                    let elem = tex_arr.data + (i as u64) * TEXTURE_PARAM_STRIDE;
                    let Some(tex_ptr) = reader.read_u64(elem + 0x10) else {
                        continue;
                    };
                    if !texture_has_decodable_format(reader, exe_base, tex_ptr) {
                        continue;
                    }
                    let param_idx = reader.read_i32(elem).unwrap_or(0) as u32;
                    let param_name = read_fname(reader, exe_base, param_idx).unwrap_or_default();
                    let tex_name = read_object_name(reader, exe_base, tex_ptr).unwrap_or_default();
                    let (is_srgb, comp) = read_tex_flags_local(reader, exe_base, tex_ptr);

                    if need_albedo {
                        let s = score_recovery_albedo(&param_name, &tex_name, comp, is_srgb);
                        if s > 0 && s + depth_bonus > best_albedo.0 {
                            best_albedo = (s + depth_bonus, tex_ptr, tex_name.clone());
                        }
                    }
                    if need_normal {
                        let s = score_recovery_normal(&param_name, &tex_name, comp, is_srgb);
                        if s > 0 && s + depth_bonus > best_normal.0 {
                            best_normal = (s + depth_bonus, tex_ptr, tex_name.clone());
                        }
                    }
                    if need_orm {
                        let (s, layout) = score_recovery_orm(&param_name, &tex_name, comp, is_srgb);
                        if s > 0 && s + depth_bonus > best_orm.0 {
                            best_orm = (s + depth_bonus, tex_ptr, tex_name, layout);
                        }
                    }
                }
            }
        }

        // Inspect ReferencedDefaultTextures (+0xB8) on both UMaterialInstance and base UMaterial.
        if need_albedo || need_normal || need_orm {
            if let Some(ref_arr) = reader.read_tarray_header(cur + MAT_INTERFACE_REFERENCED_DEFAULT_TEXTURES) {
                let count = (ref_arr.num as usize).min(64);
                for i in 0..count {
                    let Some(tex_ptr) = reader.read_u64(ref_arr.data + (i as u64) * 8) else {
                        continue;
                    };
                    if !texture_has_decodable_format(reader, exe_base, tex_ptr) {
                        continue;
                    }
                    let tex_name = read_object_name(reader, exe_base, tex_ptr).unwrap_or_default();
                    let (is_srgb, comp) = read_tex_flags_local(reader, exe_base, tex_ptr);
                    // Slight tie-breaker below explicit TextureParameterValues at the same depth.
                    let ref_bonus = depth_bonus.saturating_sub(4);

                    if need_albedo {
                        let s = score_recovery_albedo("", &tex_name, comp, is_srgb);
                        if s > 0 && s + ref_bonus > best_albedo.0 {
                            best_albedo = (s + ref_bonus, tex_ptr, tex_name.clone());
                        }
                    }
                    if need_normal {
                        let s = score_recovery_normal("", &tex_name, comp, is_srgb);
                        if s > 0 && s + ref_bonus > best_normal.0 {
                            best_normal = (s + ref_bonus, tex_ptr, tex_name.clone());
                        }
                    }
                    if need_orm {
                        let (s, layout) = score_recovery_orm("", &tex_name, comp, is_srgb);
                        if s > 0 && s + ref_bonus > best_orm.0 {
                            best_orm = (s + ref_bonus, tex_ptr, tex_name, layout);
                        }
                    }
                }
            }
        }

        // Recover Subsurface & primary Albedo/Rock ColorTint vectors across parent chain & NaniteOverride.
        if (need_sss || need_tint) && is_valid_user_range(cur, (MAT_INSTANCE_DOUBLE_VECTOR_PARAMS + 0x10) as usize) {
            let mut consider_vec = |pname: &str, c: [f32; 4]| {
                if !c.iter().all(|v| v.is_finite() && *v >= 0.0 && *v <= 4.0) || (c[0] + c[1] + c[2]) <= 0.02 {
                    return;
                }
                let p = pname.to_ascii_lowercase();
                if need_sss
                    && (p.contains("subsurface")
                        || p.contains("sss")
                        || p.contains("transluc")
                        || p.contains("transmission")
                        || p.contains("scatter")
                        || p.contains("backlit"))
                {
                    let s = 100 + depth_bonus;
                    if best_sss.is_none_or(|(bs, _)| s > bs) {
                        best_sss = Some((s, c));
                    }
                }
                if need_tint {
                    let base_score = score_recovery_color_tint(pname);
                    if base_score > 0 && !is_achromatic_near_white(c) {
                        let s = base_score + depth_bonus;
                        if best_tint.is_none_or(|(bt, _)| s > bt) {
                            best_tint = Some((s, c));
                        }
                    }
                }
            };

            if let Some(vec_arr) = reader.read_tarray_header(cur + MAT_INSTANCE_VECTOR_PARAMS) {
                let count = (vec_arr.num as usize).min(128);
                for i in 0..count {
                    let elem = vec_arr.data + (i as u64) * VECTOR_PARAM_STRIDE;
                    let param_idx = reader.read_i32(elem).unwrap_or(0) as u32;
                    let Some(pname) = read_fname(reader, exe_base, param_idx) else {
                        continue;
                    };
                    let mut raw = [0u8; 16];
                    if !reader.read_bytes(elem + 0x10, &mut raw) {
                        continue;
                    }
                    let c = std::array::from_fn(|k| f32::from_le_bytes(raw[k * 4..k * 4 + 4].try_into().unwrap()));
                    consider_vec(&pname, c);
                }
            }
            if let Some(dvec_arr) = reader.read_tarray_header(cur + MAT_INSTANCE_DOUBLE_VECTOR_PARAMS) {
                let count = (dvec_arr.num as usize).min(64);
                for i in 0..count {
                    let elem = dvec_arr.data + (i as u64) * DOUBLE_VECTOR_PARAM_STRIDE;
                    let param_idx = reader.read_i32(elem).unwrap_or(0) as u32;
                    let Some(pname) = read_fname(reader, exe_base, param_idx) else {
                        continue;
                    };
                    let mut raw = [0u8; 32];
                    if !reader.read_bytes(elem + 0x10, &mut raw) {
                        continue;
                    }
                    let c =
                        std::array::from_fn(|k| f64::from_le_bytes(raw[k * 8..k * 8 + 8].try_into().unwrap()) as f32);
                    consider_vec(&pname, c);
                }
            }
        }

        // Enqueue Parent (+0x170) and enabled NaniteOverrideMaterial (+0x178 / +0x190).
        if let Some(parent) = reader.read_u64(cur + MAT_INSTANCE_PARENT) {
            if parent != 0 && parent != cur && is_valid_user_range(parent, 0x1E8) {
                queue.push((parent, depth + 1));
            }
        }
        if reader.read_u8(cur + MAT_INSTANCE_NANITE_OVERRIDE).unwrap_or(0) != 0 {
            if let Some(ov) = reader.read_u64(cur + MAT_INSTANCE_NANITE_OVERRIDE + 0x08) {
                if ov != 0 && ov != cur && is_valid_user_range(ov, 0x1E8) {
                    queue.push((ov, depth + 1));
                }
            }
        }
        if reader.read_u8(cur + MAT_NANITE_OVERRIDE).unwrap_or(0) != 0 {
            if let Some(ov) = reader.read_u64(cur + MAT_NANITE_OVERRIDE + 0x08) {
                if ov != 0 && ov != cur && is_valid_user_range(ov, 0x1E8) {
                    queue.push((ov, depth + 1));
                }
            }
        }
    }

    if need_albedo && best_albedo.1 != 0 {
        resolved.base.albedo_texture_ptr = best_albedo.1;
        resolved.base.texture_name = best_albedo.2;
    }
    if need_normal && best_normal.1 != 0 {
        resolved.normal_texture_ptr = best_normal.1;
        resolved.normal_texture_name = best_normal.2;
    }
    if need_orm && best_orm.1 != 0 {
        resolved.orm_texture_ptr = best_orm.1;
        resolved.orm_texture_name = best_orm.2;
        resolved.orm_layout = best_orm.3;
    }
    if need_sss {
        if let Some((_, c)) = best_sss {
            resolved.subsurface_color = Some(c);
        }
    }
    if need_tint {
        if let Some((_, c)) = best_tint {
            resolved.color_tint = Some(c);
        }
    }

    extras.force_triplanar = is_tileable_world_aligned_rock_material(
        &resolved.base.material_name,
        &resolved.base.texture_name,
        &extras.parent_names,
    );
    extras
}

/// Target maximum decoded dimension for high-res resident Virtual Textures & hero albedo maps
/// (upgrades from coarse `64x64`/`128x128` mip-tails to crisp `512x512`/`1024x1024` tiles).
pub(super) const PBR_MAX_TEXTURE_DIM: u32 = if MAX_TEXTURE_DIM < 1024 { 1024 } else { MAX_TEXTURE_DIM };
/// Maximum decoded dimension for auxiliary Normal / ORM / Emissive channel textures (`1024x1024`).
pub(super) const PBR_AUX_CHANNEL_MAX_DIM: u32 = 1024;
/// Fast summary decode cap used on cold material load to extract mean ORM roughness/metallic/AO.
#[allow(dead_code)]
pub(super) const PBR_ORM_SUMMARY_MAX_DIM: u32 = 256;

/// High-bit namespaces for persistent GPU texture/material keys (Windows 64-bit user pointers use
/// bits `0..47`, so high bits `53..60` guarantee zero key collisions even on multi-layer VTs).
pub(super) const MATERIAL_BIND_KEY_BIT: u64 = 1u64 << 60;
pub(super) const NORMAL_TEX_KEY_BIT: u64 = 1u64 << 59;
pub(super) const ORM_TEX_KEY_BIT: u64 = 1u64 << 58;
pub(super) const EMISSIVE_TEX_KEY_BIT: u64 = 1u64 << 57;

#[inline]
pub(super) const fn material_bind_key(mat_ptr: u64) -> u64 {
    mat_ptr | MATERIAL_BIND_KEY_BIT
}

#[inline]
pub(super) const fn channel_tex_key(tex_ptr: u64, channel_bit: u64, vt_layer: u32) -> u64 {
    tex_ptr | channel_bit | (((vt_layer & 0x7) as u64) << 53)
}

/// Creates a `MaterialTableBuilder` with slot `0` reserved as the neutral legacy sentinel
/// (`UniversalMaterialGpu::default()`), so every translated UE5 material gets slot `1..N`.
pub(super) fn new_material_table_with_sentinel() -> MaterialTableBuilder {
    let mut table = MaterialTableBuilder::with_capacity(256);
    let _ = table.insert(0, UniversalMaterialGpu::default());
    table
}

#[derive(Clone, Debug)]
pub(super) struct CachedMaterialInfo {
    pub(super) blend_mode: BlendModeKind,
    pub(super) two_sided: bool,
    pub(super) opacity_mask_clip: f32,
    pub(super) base_color: Option<[f32; 4]>,
    pub(super) albedo_texture_ptr: u64,
    pub(super) has_gpu_texture: bool,
    pub(super) skip_material: bool,
    pub(super) is_foliage: bool,
    pub(super) is_obelisk: bool,

    // Multi-channel PBR metadata (zero-alloc steady-state consumption by Track B passes/shaders)
    #[allow(dead_code)]
    pub(super) shading_model: ShadingModelKind,
    #[allow(dead_code)]
    pub(super) normal_texture_ptr: u64,
    #[allow(dead_code)]
    pub(super) normal_vt_layer: Option<u32>,
    #[allow(dead_code)]
    pub(super) orm_texture_ptr: u64,
    #[allow(dead_code)]
    pub(super) orm_vt_layer: Option<u32>,
    #[allow(dead_code)]
    pub(super) orm_layout: OrmChannelLayout,
    #[allow(dead_code)]
    pub(super) emissive_texture_ptr: u64,
    #[allow(dead_code)]
    pub(super) subsurface_texture_ptr: u64,
    #[allow(dead_code)]
    pub(super) has_normal_texture: bool,
    #[allow(dead_code)]
    pub(super) has_orm_texture: bool,
    #[allow(dead_code)]
    pub(super) has_emissive_texture: bool,
    #[allow(dead_code)]
    pub(super) albedo_dims: [u32; 2],
    #[allow(dead_code)]
    pub(super) albedo_is_vt: bool,
    pub(super) color_tint: Option<[f32; 4]>,
    pub(super) foliage_tint: Option<[f32; 4]>,
    pub(super) subsurface_color: Option<[f32; 4]>,
    #[allow(dead_code)]
    pub(super) emissive_color: Option<[f32; 4]>,
    pub(super) roughness: f32,
    pub(super) metallic: f32,
    #[allow(dead_code)]
    pub(super) ao: f32,
    pub(super) subsurface: f32,
    #[allow(dead_code)]
    pub(super) emissive_intensity: f32,
    #[allow(dead_code)]
    pub(super) normal_strength: f32,

    // Universal black-box material bridge GPU descriptor slot & persistent multi-channel bind key
    #[allow(dead_code)]
    pub(super) universal_slot: u32,
    #[allow(dead_code)]
    pub(super) universal_flags: u32,
    #[allow(dead_code)]
    pub(super) orm_swizzle: OrmChannelSwizzle,
    pub(super) gpu_material_bind_key: u64,
}

/// Zero-allocation `Copy` PBR channel & shading descriptor ready for Track B (`passes.rs`/`live.wgsl`).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct MaterialPbrBinding {
    pub(super) albedo_key: u64,
    pub(super) normal_key: u64,
    pub(super) orm_key: u64,
    pub(super) emissive_key: u64,
    pub(super) subsurface_key: u64,
    pub(super) albedo_dims: [u32; 2],
    pub(super) tint_rgb: [f32; 3],
    pub(super) subsurface_rgb: [f32; 3],
    pub(super) emissive_rgb: [f32; 3],
    pub(super) roughness: f32,
    pub(super) metallic: f32,
    pub(super) ao: f32,
    pub(super) subsurface: f32,
    pub(super) emissive_intensity: f32,
    pub(super) normal_strength: f32,
    pub(super) alpha_clip: f32,
    pub(super) orm_layout: OrmChannelLayout,
    pub(super) shading_model: ShadingModelKind,
    pub(super) has_gpu_albedo: bool,
    pub(super) has_normal: bool,
    pub(super) has_orm: bool,
    pub(super) has_emissive: bool,
    pub(super) is_foliage: bool,
    pub(super) is_obelisk: bool,
    pub(super) two_sided: bool,
    pub(super) alpha_masked: bool,
}

impl CachedMaterialInfo {
    #[allow(dead_code)]
    #[inline]
    pub(super) fn pbr_binding(&self) -> MaterialPbrBinding {
        let tint_rgb = self
            .foliage_tint
            .or(self.color_tint)
            .or(self.base_color)
            .map(|c| [c[0], c[1], c[2]])
            .unwrap_or([1.0, 1.0, 1.0]);
        let subsurface_rgb = self
            .subsurface_color
            .map(|c| [c[0], c[1], c[2]])
            .unwrap_or(if self.is_foliage {
                [0.42, 0.62, 0.16]
            } else {
                [0.0, 0.0, 0.0]
            });
        let emissive_rgb = self
            .emissive_color
            .map(|c| [c[0], c[1], c[2]])
            .unwrap_or([0.0, 0.0, 0.0]);
        MaterialPbrBinding {
            albedo_key: if self.has_gpu_texture {
                self.albedo_texture_ptr
            } else {
                0
            },
            normal_key: if self.has_normal_texture {
                self.normal_texture_ptr
            } else {
                0
            },
            orm_key: if self.has_orm_texture { self.orm_texture_ptr } else { 0 },
            emissive_key: if self.has_emissive_texture {
                self.emissive_texture_ptr
            } else {
                0
            },
            subsurface_key: self.subsurface_texture_ptr,
            albedo_dims: self.albedo_dims,
            tint_rgb,
            subsurface_rgb,
            emissive_rgb,
            roughness: self.roughness,
            metallic: self.metallic,
            ao: self.ao,
            subsurface: self.subsurface,
            emissive_intensity: self.emissive_intensity,
            normal_strength: self.normal_strength,
            alpha_clip: self.opacity_mask_clip,
            orm_layout: self.orm_layout,
            shading_model: self.shading_model,
            has_gpu_albedo: self.has_gpu_texture,
            has_normal: self.has_normal_texture,
            has_orm: self.has_orm_texture,
            has_emissive: self.has_emissive_texture,
            is_foliage: self.is_foliage,
            is_obelisk: self.is_obelisk,
            two_sided: self.two_sided,
            alpha_masked: self.blend_mode == BlendModeKind::Masked || self.is_foliage,
        }
    }
}

/// Persistently cached decoded high-res Albedo texture payload (native BC/RGBA bytes).
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(super) struct CachedAlbedoPayload {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) format: PixelFormatKind,
    pub(super) bytes: Vec<u8>,
    pub(super) is_vt: bool,
}

/// Persistently cached unpacked tangent-space Normal map (`RGBA8`, unit Z reconstructed from BC5/RGBA8).
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(super) struct CachedNormalPayload {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) rgba8: Vec<u8>,
    pub(super) is_vt: bool,
}

/// Persistently cached linear ORM/ORD/MRA/RMA texture (`RGBA8` + precomputed channel averages).
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(super) struct CachedOrmPayload {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) rgba8: Vec<u8>,
    pub(super) layout: OrmChannelLayout,
    pub(super) summary: OrmChannelSummary,
    pub(super) is_vt: bool,
}

/// Persistently cached Emissive texture (`RGBA8` + precomputed mean emission RGB).
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(super) struct CachedEmissivePayload {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) rgba8: Vec<u8>,
    pub(super) mean_rgb: [f32; 3],
    pub(super) is_vt: bool,
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PbrCacheStats {
    pub(super) materials: usize,
    pub(super) albedos: usize,
    pub(super) normals: usize,
    pub(super) orms: usize,
    pub(super) emissives: usize,
    pub(super) vt_decoded: u32,
    pub(super) material_hits: u64,
}

/// Persistent CPU-side PBR material & decoded channel texture cache (zero per-frame re-reads,
/// zero heap allocations in steady state). Ready for Track B (`passes.rs`/`live.wgsl`) to query
/// decoded high-res Albedo + Normal + ORM + Emissive channels directly by material/texture pointer.
#[allow(dead_code)]
#[derive(Default)]
pub(super) struct PbrChannelCache {
    materials: HashMap<u64, CachedMaterialInfo>,
    material_table: MaterialTableBuilder,
    albedos: HashMap<u64, CachedAlbedoPayload>,
    normals: HashMap<u64, CachedNormalPayload>,
    orms: HashMap<u64, CachedOrmPayload>,
    emissives: HashMap<u64, CachedEmissivePayload>,
    attempted_albedo: HashSet<u64>,
    attempted_normal: HashSet<u64>,
    attempted_orm: HashSet<u64>,
    attempted_emissive: HashSet<u64>,
    vt_decoded: u32,
    material_hits: u64,
}

#[allow(dead_code)]
impl PbrChannelCache {
    pub(super) fn new() -> Self {
        Self {
            material_table: new_material_table_with_sentinel(),
            ..Self::default()
        }
    }

    /// Resolves & caches a material and all available PBR channels once per unique `mat_ptr`.
    /// Steady-state calls for an already-cached `mat_ptr` perform zero memory reads and zero heap allocations.
    pub(super) fn ensure_material(
        &mut self,
        reader: &impl MemoryReader,
        exe_base: u64,
        mat_ptr: u64,
    ) -> Option<&CachedMaterialInfo> {
        self.ensure_material_with_fallback(reader, exe_base, mat_ptr, |r, base, ptr, layer, dim| {
            oodle_iostore::try_read_texture_mip_iostore(r, base, ptr, layer, dim)
        })
    }

    #[cfg(test)]
    pub(super) fn ensure_material_with_iostore(
        &mut self,
        reader: &impl MemoryReader,
        exe_base: u64,
        mat_ptr: u64,
        iostore: &mut IoStoreBulkReader,
    ) -> Option<&CachedMaterialInfo> {
        self.ensure_material_with_fallback(reader, exe_base, mat_ptr, |r, base, ptr, layer, dim| {
            oodle_iostore::read_texture_mip_with_reader(iostore, None, r, base, ptr, layer, dim)
        })
    }

    fn ensure_material_with_fallback<R: MemoryReader, F>(
        &mut self,
        reader: &R,
        exe_base: u64,
        mat_ptr: u64,
        mut try_iostore: F,
    ) -> Option<&CachedMaterialInfo>
    where
        F: FnMut(&R, u64, u64, u32, u32) -> Option<(TextureMipData, bool)>,
    {
        if mat_ptr == 0 {
            return None;
        }
        if self.materials.contains_key(&mat_ptr) {
            self.material_hits = self.material_hits.saturating_add(1);
            return self.materials.get(&mat_ptr);
        }

        let mut resolved = resolve_material_pbr(reader, exe_base, mat_ptr);
        let extras = recover_material_pbr_channels(reader, exe_base, mat_ptr, &mut resolved);
        let (skip_material, is_foliage, is_obelisk) = classify_material_flags(&resolved);
        if is_foliage && resolved.subsurface_color.is_none() && resolved.switch_use_subsurface != Some(false) {
            resolved.subsurface_color = resolved
                .foliage_tint
                .or(resolved.color_tint)
                .or(resolved.base.base_color)
                .or(Some([0.42, 0.62, 0.16, 1.0]));
        }

        let albedo_ptr = resolved.base.albedo_texture_ptr;
        let allow_albedo = !skip_material && albedo_ptr != 0 && !is_obelisk;
        let mut albedo_dims = [0u32; 2];
        let mut albedo_format: Option<PixelFormatKind> = None;
        let mut albedo_is_vt = false;
        let mut albedo_vt_layers: Vec<PixelFormatKind> = Vec::new();
        let mut has_albedo = false;
        let mut albedo_summary: Option<AlbedoMipSummary> = None;
        let check_warm_rock = !is_foliage
            && !is_obelisk
            && is_warm_island_rock_material(
                &resolved.base.material_name,
                &resolved.base.texture_name,
                &extras.parent_names,
            );

        // Detect multi-layer VT channels (e.g. layer 1 = BC5 normal, layer 2 = ORM) when separate
        // normal/ORM UTexture2D params weren't bound explicitly.
        let mut normal_ptr = resolved.normal_texture_ptr;
        let mut normal_vt_layer: Option<u32> = None;
        let mut normal_dims = [0u32; 2];
        let mut normal_format: Option<PixelFormatKind> = None;
        let mut orm_ptr = resolved.orm_texture_ptr;
        let mut orm_vt_layer: Option<u32> = None;
        let mut orm_dims = [0u32; 2];
        let mut orm_format: Option<PixelFormatKind> = None;
        let orm_layout = resolved.orm_layout;
        let emissive_ptr = resolved.emissive_texture_ptr;
        let mut emissive_dims = [0u32; 2];
        let mut emissive_format: Option<PixelFormatKind> = None;

        if allow_albedo {
            if let Some(existing) = self.albedos.get(&albedo_ptr) {
                albedo_dims = [existing.width, existing.height];
                albedo_format = Some(existing.format);
                albedo_is_vt = existing.is_vt;
                has_albedo = true;
            } else if self.attempted_albedo.insert(albedo_ptr) {
                if let Some((mip, is_vt)) = resolve_texture_mip_with_fallback(
                    reader,
                    exe_base,
                    albedo_ptr,
                    0,
                    PBR_MAX_TEXTURE_DIM,
                    &mut try_iostore,
                ) {
                    albedo_dims = [mip.width, mip.height];
                    albedo_format = Some(mip.format);
                    albedo_is_vt = is_vt;
                    has_albedo = true;
                    if check_warm_rock {
                        albedo_summary = summarize_albedo_mip(&mip);
                    }
                    if is_vt {
                        self.vt_decoded = self.vt_decoded.saturating_add(1);
                    }
                    self.albedos.insert(
                        albedo_ptr,
                        CachedAlbedoPayload {
                            width: mip.width,
                            height: mip.height,
                            format: mip.format,
                            bytes: mip.bytes,
                            is_vt,
                        },
                    );
                }
            }
            if albedo_is_vt {
                if let Some(vt_info) = read_texture2d_vt_info(reader, exe_base, albedo_ptr) {
                    for layer in 0..vt_info.num_layers.min(4) {
                        if let Some(fmt) = vt_info.layer_formats[layer as usize] {
                            albedo_vt_layers.push(fmt);
                        }
                    }
                    if (normal_ptr == 0 || orm_ptr == 0) && vt_info.num_layers >= 2 {
                        for layer in 1..vt_info.num_layers.min(4) {
                            match vt_info.layer_formats[layer as usize] {
                                Some(PixelFormatKind::Bc5) if normal_ptr == 0 => {
                                    normal_ptr = albedo_ptr;
                                    normal_vt_layer = Some(layer);
                                }
                                Some(
                                    PixelFormatKind::Bc1
                                    | PixelFormatKind::Bc3
                                    | PixelFormatKind::Bc7
                                    | PixelFormatKind::Rgba8
                                    | PixelFormatKind::Bgra8,
                                ) if orm_ptr == 0 => {
                                    orm_ptr = albedo_ptr;
                                    orm_vt_layer = Some(layer);
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
        }

        // Decode & cache Normal map (BC5 / RGBA8 -> unpacked RGBA8 tangent-space normals)
        let mut has_normal = false;
        if !skip_material && normal_ptr != 0 {
            let n_layer = normal_vt_layer.unwrap_or(0);
            if let Some(existing) = self.normals.get(&normal_ptr) {
                normal_dims = [existing.width, existing.height];
                normal_format = Some(PixelFormatKind::Rgba8);
                has_normal = true;
            } else if self.attempted_normal.insert(normal_ptr) {
                if let Some((mip, is_vt)) = resolve_texture_mip_with_fallback(
                    reader,
                    exe_base,
                    normal_ptr,
                    n_layer,
                    PBR_AUX_CHANNEL_MAX_DIM,
                    &mut try_iostore,
                ) {
                    normal_format = Some(mip.format);
                    if let Some(rgba8) = decode_normal_mip_to_rgba8(&mip) {
                        normal_dims = [mip.width, mip.height];
                        has_normal = true;
                        self.normals.insert(
                            normal_ptr,
                            CachedNormalPayload {
                                width: mip.width,
                                height: mip.height,
                                rgba8,
                                is_vt,
                            },
                        );
                    }
                }
            }
        }

        // Decode & cache ORM/ORD/MRA/RMA map (RGBA8 + mean [ao, roughness, metallic])
        let mut has_orm = false;
        let mut orm_summary: Option<OrmChannelSummary> = None;
        if !skip_material && orm_ptr != 0 {
            let o_layer = orm_vt_layer.unwrap_or(0);
            if let Some(existing) = self.orms.get(&orm_ptr) {
                orm_dims = [existing.width, existing.height];
                orm_format = Some(PixelFormatKind::Rgba8);
                has_orm = true;
                orm_summary = Some(existing.summary);
            } else if self.attempted_orm.insert(orm_ptr) {
                if let Some((mip, is_vt)) = resolve_texture_mip_with_fallback(
                    reader,
                    exe_base,
                    orm_ptr,
                    o_layer,
                    PBR_AUX_CHANNEL_MAX_DIM,
                    &mut try_iostore,
                ) {
                    orm_format = Some(mip.format);
                    if let (Some(rgba8), Some(summary)) =
                        (decode_mip_to_rgba8(&mip), summarize_orm_mip(&mip, orm_layout))
                    {
                        orm_dims = [mip.width, mip.height];
                        has_orm = true;
                        orm_summary = Some(summary);
                        self.orms.insert(
                            orm_ptr,
                            CachedOrmPayload {
                                width: mip.width,
                                height: mip.height,
                                rgba8,
                                layout: orm_layout,
                                summary,
                                is_vt,
                            },
                        );
                    }
                }
            }
        }

        // Decode & cache Emissive map (RGBA8 + mean emission RGB)
        let mut has_emissive = false;
        let mut emissive_color = resolved.emissive_color;
        if !skip_material && emissive_ptr != 0 {
            if let Some(existing) = self.emissives.get(&emissive_ptr) {
                emissive_dims = [existing.width, existing.height];
                emissive_format = Some(PixelFormatKind::Rgba8);
                has_emissive = true;
                if emissive_color.is_none() {
                    emissive_color = Some([existing.mean_rgb[0], existing.mean_rgb[1], existing.mean_rgb[2], 1.0]);
                }
            } else if self.attempted_emissive.insert(emissive_ptr) {
                if let Some((mip, is_vt)) = resolve_texture_mip_with_fallback(
                    reader,
                    exe_base,
                    emissive_ptr,
                    0,
                    PBR_AUX_CHANNEL_MAX_DIM,
                    &mut try_iostore,
                ) {
                    emissive_format = Some(mip.format);
                    if let (Some(rgba8), Some(mean_rgb)) = (decode_mip_to_rgba8(&mip), summarize_emissive_mip(&mip)) {
                        emissive_dims = [mip.width, mip.height];
                        has_emissive = true;
                        if emissive_color.is_none() {
                            emissive_color = Some([mean_rgb[0], mean_rgb[1], mean_rgb[2], 1.0]);
                        }
                        self.emissives.insert(
                            emissive_ptr,
                            CachedEmissivePayload {
                                width: mip.width,
                                height: mip.height,
                                rgba8,
                                mean_rgb,
                                is_vt,
                            },
                        );
                    }
                }
            }
        }

        maybe_calibrate_neutral_rock_tint(&mut resolved, &extras, is_foliage, is_obelisk, albedo_summary);

        let translated = translate_resolved_material(
            mat_ptr,
            &resolved,
            is_foliage,
            is_obelisk,
            &extras,
            &MaterialBridgeChannels {
                albedo_dims,
                albedo_format,
                albedo_is_vt,
                albedo_vt_layers,
                has_albedo,
                normal_ptr,
                normal_vt_layer,
                normal_dims,
                normal_format,
                has_normal,
                orm_ptr,
                orm_vt_layer,
                orm_dims,
                orm_format,
                has_orm,
                orm_summary,
                emissive_dims,
                emissive_format,
                has_emissive,
                emissive_color,
            },
        );
        if self.material_table.is_empty() {
            let _ = self.material_table.insert(0, UniversalMaterialGpu::default());
        }
        let slot = self.material_table.insert(mat_ptr, translated.gpu);

        let info = build_cached_material_info(
            resolved,
            skip_material,
            is_foliage,
            is_obelisk,
            has_albedo,
            albedo_dims,
            albedo_is_vt,
            normal_ptr,
            normal_vt_layer,
            has_normal,
            orm_ptr,
            orm_vt_layer,
            has_orm,
            orm_summary,
            has_emissive,
            emissive_color,
            slot.0,
            translated.feature_flags.bits(),
            translated.orm_swizzle,
            0,
        );
        self.materials.insert(mat_ptr, info);
        self.materials.get(&mat_ptr)
    }

    #[inline]
    pub(super) fn material_table(&self) -> &MaterialTableBuilder {
        &self.material_table
    }

    #[inline]
    pub(super) fn get_material_slot(&self, mat_ptr: u64) -> Option<MaterialSlot> {
        self.material_table.lookup_key(mat_ptr)
    }

    #[inline]
    pub(super) fn get_gpu_descriptor(&self, mat_ptr: u64) -> Option<&UniversalMaterialGpu> {
        self.material_table
            .lookup_key(mat_ptr)
            .and_then(|s| self.material_table.get(s))
    }

    #[inline]
    pub(super) fn get_material(&self, mat_ptr: u64) -> Option<&CachedMaterialInfo> {
        self.materials.get(&mat_ptr)
    }

    #[inline]
    pub(super) fn get_binding(&self, mat_ptr: u64) -> Option<MaterialPbrBinding> {
        self.materials.get(&mat_ptr).map(CachedMaterialInfo::pbr_binding)
    }

    #[inline]
    pub(super) fn get_albedo(&self, tex_ptr: u64) -> Option<&CachedAlbedoPayload> {
        self.albedos.get(&tex_ptr)
    }

    #[inline]
    pub(super) fn get_normal(&self, tex_ptr: u64) -> Option<&CachedNormalPayload> {
        self.normals.get(&tex_ptr)
    }

    #[inline]
    pub(super) fn get_orm(&self, tex_ptr: u64) -> Option<&CachedOrmPayload> {
        self.orms.get(&tex_ptr)
    }

    #[inline]
    pub(super) fn get_emissive(&self, tex_ptr: u64) -> Option<&CachedEmissivePayload> {
        self.emissives.get(&tex_ptr)
    }

    #[inline]
    pub(super) fn stats(&self) -> PbrCacheStats {
        PbrCacheStats {
            materials: self.materials.len(),
            albedos: self.albedos.len(),
            normals: self.normals.len(),
            orms: self.orms.len(),
            emissives: self.emissives.len(),
            vt_decoded: self.vt_decoded,
            material_hits: self.material_hits,
        }
    }

    pub(super) fn clear(&mut self) {
        self.materials.clear();
        self.material_table = new_material_table_with_sentinel();
        self.albedos.clear();
        self.normals.clear();
        self.orms.clear();
        self.emissives.clear();
        self.attempted_albedo.clear();
        self.attempted_normal.clear();
        self.attempted_orm.clear();
        self.attempted_emissive.clear();
        self.vt_decoded = 0;
        self.material_hits = 0;
    }
}

pub(super) struct MaterialBridgeChannels {
    pub(super) albedo_dims: [u32; 2],
    pub(super) albedo_format: Option<PixelFormatKind>,
    pub(super) albedo_is_vt: bool,
    pub(super) albedo_vt_layers: Vec<PixelFormatKind>,
    pub(super) has_albedo: bool,
    pub(super) normal_ptr: u64,
    pub(super) normal_vt_layer: Option<u32>,
    pub(super) normal_dims: [u32; 2],
    pub(super) normal_format: Option<PixelFormatKind>,
    pub(super) has_normal: bool,
    pub(super) orm_ptr: u64,
    pub(super) orm_vt_layer: Option<u32>,
    pub(super) orm_dims: [u32; 2],
    pub(super) orm_format: Option<PixelFormatKind>,
    pub(super) has_orm: bool,
    pub(super) orm_summary: Option<OrmChannelSummary>,
    pub(super) emissive_dims: [u32; 2],
    pub(super) emissive_format: Option<PixelFormatKind>,
    pub(super) has_emissive: bool,
    pub(super) emissive_color: Option<[f32; 4]>,
}

fn map_pixel_format_to_bridge(fmt: Option<PixelFormatKind>) -> TexturePixelFormat {
    match fmt {
        Some(PixelFormatKind::Bgra8) => TexturePixelFormat::Bgra8,
        Some(PixelFormatKind::Rgba8) => TexturePixelFormat::Rgba8,
        Some(PixelFormatKind::Bc1) => TexturePixelFormat::Bc1,
        Some(PixelFormatKind::Bc2) => TexturePixelFormat::Bc2,
        Some(PixelFormatKind::Bc3) => TexturePixelFormat::Bc3,
        Some(PixelFormatKind::Bc4) => TexturePixelFormat::Bc4,
        Some(PixelFormatKind::Bc5) => TexturePixelFormat::Bc5,
        Some(PixelFormatKind::Bc7) => TexturePixelFormat::Bc7,
        Some(PixelFormatKind::G8) => TexturePixelFormat::G8,
        Some(PixelFormatKind::G16) => TexturePixelFormat::G16,
        None => TexturePixelFormat::Unknown,
    }
}

fn map_blend_mode_to_bridge(mode: BlendModeKind) -> UeBlendMode {
    match mode {
        BlendModeKind::Opaque => UeBlendMode::Opaque,
        BlendModeKind::Masked => UeBlendMode::Masked,
        BlendModeKind::Translucent => UeBlendMode::Translucent,
    }
}

fn map_shading_model_to_bridge(model: ShadingModelKind) -> UeShadingModel {
    match model {
        ShadingModelKind::Unlit => UeShadingModel::Unlit,
        ShadingModelKind::DefaultLit => UeShadingModel::DefaultLit,
        ShadingModelKind::Subsurface => UeShadingModel::Subsurface,
        ShadingModelKind::TwoSidedFoliage => UeShadingModel::TwoSidedFoliage,
        ShadingModelKind::ClearCoat => UeShadingModel::ClearCoat,
        ShadingModelKind::Other(raw) => UeShadingModel::from_ue_raw(raw),
    }
}

fn orm_param_name_for_layout(layout: OrmChannelLayout) -> &'static str {
    match layout {
        OrmChannelLayout::Orm => "ORM",
        OrmChannelLayout::Ord => "ORD",
        OrmChannelLayout::Mra => "MRAO",
        OrmChannelLayout::Rma => "RMO",
        OrmChannelLayout::Srm => "SRM",
    }
}

/// Converts Track A's extracted [`ResolvedMaterialPbr`] + decoded channel info into a
/// [`RawUeMaterialSnapshot`] and runs `ark-material-bridge`'s universal black-box
/// [`translate_material`] classifier to produce a GPU-aligned 144-byte [`UniversalMaterialGpu`].
pub(super) fn translate_resolved_material(
    mat_ptr: u64,
    resolved: &ResolvedMaterialPbr,
    is_foliage: bool,
    is_obelisk: bool,
    extras: &RecoveredMaterialExtras,
    ch: &MaterialBridgeChannels,
) -> TranslatedMaterial {
    let mut snap = RawUeMaterialSnapshot::new(&resolved.base.material_name)
        .with_id(mat_ptr)
        .with_parent_chain(&extras.parent_names)
        .with_blend_mode(map_blend_mode_to_bridge(resolved.base.blend_mode))
        .with_shading_model(map_shading_model_to_bridge(resolved.shading_model))
        .with_two_sided(resolved.base.two_sided || is_foliage)
        .with_opacity_mask_clip(resolved.base.opacity_mask_clip);

    for (name, val, depth) in &extras.scalar_params {
        snap = snap.with_scalar_at_depth(name, *val, *depth);
    }

    if let Some(v) = resolved.switch_use_color_tint {
        snap = snap.with_switch("UseColorTint", v);
    }
    if let Some(v) = resolved.switch_use_normal {
        snap = snap.with_switch("UseNormal", v);
    }
    if let Some(v) = resolved.switch_use_orm {
        snap = snap.with_switch("UseORM", v);
    }
    if let Some(v) = resolved.switch_use_emissive {
        snap = snap.with_switch("UseEmissive", v);
    }
    if let Some(v) = resolved.switch_use_subsurface {
        snap = snap.with_switch("UseSubsurface", v);
    }

    if let Some(c) = resolved.foliage_tint {
        snap = snap.with_vector("FoliageTint", c);
    }
    if let Some(c) = resolved.color_tint {
        snap = snap.with_vector("ColorTint", c);
    }
    if let Some(c) = resolved.base.base_color {
        snap = snap.with_vector("BaseColor", c);
    }
    if let Some(c) = resolved.subsurface_color {
        snap = snap.with_vector("SubsurfaceColor", c);
    }
    if let Some(c) = ch.emissive_color {
        snap = snap.with_vector("EmissiveColor", c);
    }

    if let Some(r) = resolved
        .roughness_scalar
        .or_else(|| ch.orm_summary.map(|s| s.mean_roughness))
    {
        snap = snap.with_scalar("Roughness", r);
    }
    if let Some(m) = resolved
        .metallic_scalar
        .or_else(|| ch.orm_summary.map(|s| s.mean_metallic))
    {
        snap = snap.with_scalar("Metallic", m);
    }
    if let Some(s) = ch.orm_summary {
        snap = snap.with_scalar("AO", s.mean_ao);
    }
    if let Some(e) = resolved.emissive_intensity {
        snap = snap.with_scalar("EmissiveIntensity", e);
    }
    if let Some(s) = resolved.subsurface_intensity {
        snap = snap.with_scalar("SubsurfaceIntensity", s);
    }
    if let Some(n) = resolved.normal_strength {
        snap = snap.with_scalar("NormalStrength", n);
    }

    if ch.has_albedo && resolved.base.albedo_texture_ptr != 0 && !is_obelisk {
        let mut slot = TextureSlot::new(
            "BaseColor",
            &resolved.base.texture_name,
            resolved.base.albedo_texture_ptr,
            map_pixel_format_to_bridge(ch.albedo_format),
            Some(true),
            ch.albedo_dims[0],
            ch.albedo_dims[1],
        );
        if ch.albedo_is_vt && !ch.albedo_vt_layers.is_empty() {
            let layers = ch
                .albedo_vt_layers
                .iter()
                .map(|&f| map_pixel_format_to_bridge(Some(f)))
                .collect();
            slot = slot.with_virtual_texture(layers);
        }
        snap = snap.with_texture(slot);
    }

    if ch.has_normal && ch.normal_ptr != 0 {
        let n_name = if resolved.normal_texture_name.is_empty() {
            "T_Normal_N"
        } else {
            &resolved.normal_texture_name
        };
        let n_key = channel_tex_key(ch.normal_ptr, NORMAL_TEX_KEY_BIT, ch.normal_vt_layer.unwrap_or(0));
        snap = snap.with_texture(
            TextureSlot::new(
                "Normal",
                n_name,
                n_key,
                map_pixel_format_to_bridge(ch.normal_format),
                Some(false),
                ch.normal_dims[0],
                ch.normal_dims[1],
            )
            .with_compression(TextureCompression::Normalmap),
        );
    }

    if ch.has_orm && ch.orm_ptr != 0 {
        let o_key = channel_tex_key(ch.orm_ptr, ORM_TEX_KEY_BIT, ch.orm_vt_layer.unwrap_or(0));
        // For single-channel BC4/G8 roughness/AO maps, omit the synthetic "ORM" param tag so
        // `detect_orm_swizzle` selects `SingleChannel*` (reading `.r`) instead of 3-channel ORM.
        let orm_param_name = if matches!(
            ch.orm_format,
            Some(PixelFormatKind::Bc4 | PixelFormatKind::G8 | PixelFormatKind::G16)
        ) {
            ""
        } else {
            orm_param_name_for_layout(resolved.orm_layout)
        };
        let orm_comp = if matches!(
            ch.orm_format,
            Some(PixelFormatKind::Bc4 | PixelFormatKind::G8 | PixelFormatKind::G16)
        ) {
            TextureCompression::Grayscale
        } else {
            TextureCompression::Masks
        };
        snap = snap.with_texture(
            TextureSlot::new(
                orm_param_name,
                &resolved.orm_texture_name,
                o_key,
                map_pixel_format_to_bridge(ch.orm_format),
                Some(false),
                ch.orm_dims[0],
                ch.orm_dims[1],
            )
            .with_compression(orm_comp),
        );
    }

    if ch.has_emissive && resolved.emissive_texture_ptr != 0 {
        let e_key = channel_tex_key(resolved.emissive_texture_ptr, EMISSIVE_TEX_KEY_BIT, 0);
        snap = snap.with_texture(TextureSlot::new(
            "Emissive",
            &resolved.emissive_texture_name,
            e_key,
            map_pixel_format_to_bridge(ch.emissive_format),
            Some(true),
            ch.emissive_dims[0],
            ch.emissive_dims[1],
        ));
    }

    if resolved.subsurface_texture_ptr != 0 {
        snap = snap.with_texture(TextureSlot::new(
            "Subsurface",
            &resolved.subsurface_texture_name,
            resolved.subsurface_texture_ptr,
            TexturePixelFormat::Rgba8,
            Some(true),
            0,
            0,
        ));
    }

    let mut translated = translate_material(&snap);

    // Reconcile GPU texture flags strictly against the resident uploaded channels so the shader
    // never samples an absent channel and falls back cleanly to neutral defaults.
    let mut flags = translated.feature_flags;
    if ch.has_albedo && !is_obelisk {
        flags.insert(MaterialFeatureFlags::HAS_ALBEDO_TEX);
    } else {
        flags.remove(MaterialFeatureFlags::HAS_ALBEDO_TEX);
    }
    if ch.has_normal && translated.switch_gates.use_normal != Some(false) {
        flags.insert(MaterialFeatureFlags::HAS_NORMAL_TEX);
    } else {
        flags.remove(MaterialFeatureFlags::HAS_NORMAL_TEX);
    }
    if ch.has_orm && translated.switch_gates.use_orm != Some(false) {
        flags.insert(MaterialFeatureFlags::HAS_ORM_TEX);
    } else {
        flags.remove(MaterialFeatureFlags::HAS_ORM_TEX);
    }
    if ch.has_emissive && translated.switch_gates.use_emissive != Some(false) {
        flags.insert(MaterialFeatureFlags::HAS_EMISSIVE_TEX);
    } else {
        flags.remove(MaterialFeatureFlags::HAS_EMISSIVE_TEX);
    }
    // Subsurface & alpha-mask dedicated textures are not bound as separate textures yet;
    // keep albedo alpha + scalar subsurface color active.
    flags.remove(MaterialFeatureFlags::HAS_SUBSURFACE_TEX);
    flags.remove(MaterialFeatureFlags::HAS_ALPHA_MASK_TEX);

    if is_foliage {
        flags.insert(MaterialFeatureFlags::TWO_SIDED_FOLIAGE);
        flags.insert(MaterialFeatureFlags::TWO_SIDED);
        if translated.switch_gates.use_subsurface != Some(false) {
            flags.insert(MaterialFeatureFlags::HAS_SUBSURFACE);
            if translated.gpu.subsurface_color_strength[3] <= 0.01 {
                translated.gpu.subsurface_color_strength = [0.42, 0.62, 0.16, 0.62];
            }
        }
        if ch.has_albedo {
            flags.insert(MaterialFeatureFlags::ALPHA_MASKED);
            flags.insert(MaterialFeatureFlags::ALPHA_TO_COVERAGE);
        }
    }
    if is_obelisk {
        if resolved.metallic_scalar.is_none() {
            translated.gpu.pbr_scalars[1] = 0.75;
        }
        if resolved.roughness_scalar.is_none() {
            translated.gpu.pbr_scalars[0] = 0.28;
        }
        if !ch.has_albedo && resolved.color_tint.is_none() && resolved.base.base_color.is_none() {
            translated.gpu.base_color_alpha_clip[0] = 0.58;
            translated.gpu.base_color_alpha_clip[1] = 0.65;
            translated.gpu.base_color_alpha_clip[2] = 0.72;
        }
    }

    if extras.force_triplanar && !is_foliage && !is_obelisk {
        flags.insert(MaterialFeatureFlags::TRIPLANAR_WORLD_ALIGNED);
        if translated.gpu.detail_triplanar_wind[2] < 0.05 {
            translated.gpu.detail_triplanar_wind[2] = 0.45;
        }
    }

    translated.feature_flags = flags;
    translated.gpu.flags_and_swizzle[0] = flags.bits();
    translated.gpu.flags_and_swizzle[1] = translated.orm_swizzle.pack_u32();
    translated
}

fn is_solid_wood_material_name(lower: &str) -> bool {
    let has_wood = lower.contains("cut_surface")
        || lower.contains("cutsurface")
        || lower.contains("bark")
        || lower.contains("trunk")
        || lower.contains("stump")
        || lower.contains("wood")
        || lower.contains("log")
        || lower.contains("root")
        || lower.contains("stem");
    if !has_wood {
        return false;
    }
    // UE5's `FoliageInteraction` (dino-walk bend) rides on wood/trunk masters
    // (`MI_cut_surface_FoliageInteraction`); it is not leaf material, so strip
    // it before the foliage rejection below.
    let without_interaction = lower
        .replace("foliageinteraction", "")
        .replace("foliage_interaction", "");
    !(lower.contains("leaf")
        || lower.contains("leaves")
        || lower.contains("frond")
        || without_interaction.contains("foliage")
        || lower.contains("needle")
        || lower.contains("canopy")
        || lower.contains("bush")
        || lower.contains("grass")
        || lower.contains("fern"))
}

/// Returns `true` for character/skin/dino surfaces (`MID_Human_Female_FPV_*`,
/// `Female_Underwear_MIC`, `MI_EyeRefractive_*`, saddles/armor/clothing) whose
/// `Masked` blend or `TwoSidedFoliage` shading model must never promote them to
/// foliage leaf shading. `lower` must already be ASCII-lowercased (matching
/// [`is_solid_wood_material_name`]).
fn is_character_or_skin_material_name(lower: &str) -> bool {
    // `eyebright` is a plant name, not an eye; strip it before the `eye` check.
    let without_eyebright = lower.replace("eyebright", "");
    for kw in [
        "human",
        "fpv",
        "skin",
        "facial",
        "character",
        "underwear",
        "implant",
        "hair",
        "dino",
        "saddle",
        "armor",
        "cloth",
        "player",
    ] {
        if lower.contains(kw) {
            return true;
        }
    }
    without_eyebright.contains("eye")
}

fn classify_material_flags(resolved: &ResolvedMaterialPbr) -> (bool, bool, bool) {
    let lower_mat = resolved.base.material_name.to_ascii_lowercase();
    let lower_tex = resolved.base.texture_name.to_ascii_lowercase();
    let skip_material = resolved.base.blend_mode == BlendModeKind::Translucent
        || is_volume_or_sky_name(&lower_mat)
        || is_volume_or_sky_name(&lower_tex);
    let solid_wood =
        is_solid_wood_material_name(&lower_mat) || (lower_mat.is_empty() && is_solid_wood_material_name(&lower_tex));
    // Character/skin/dino surfaces (1P hands, eyes, underwear, implants) are
    // often `Masked` and sometimes borrow the `TwoSidedFoliage` shading model;
    // that must never give them two-sided backlit leaf shading / canopy normals.
    let character_surface =
        is_character_or_skin_material_name(&lower_mat) || is_character_or_skin_material_name(&lower_tex);
    let is_non_foliage_surface =
        solid_wood || character_surface || resolved.shading_model == ShadingModelKind::Subsurface;
    // Solid wood, character/skin, and `Subsurface` (skin SSS, not leaf SSS) never
    // take the foliage leaf tint or SSS, even when Masked / TwoSidedFoliage lends
    // it foliage signals. `Masked` still preserves alpha-masking via blend_mode;
    // it just must not set `is_foliage` for these surfaces.
    let is_foliage = !character_surface
        && !solid_wood
        && !(is_non_foliage_surface && resolved.shading_model != ShadingModelKind::TwoSidedFoliage)
        && (resolved.shading_model == ShadingModelKind::TwoSidedFoliage
            || resolved.base.blend_mode == BlendModeKind::Masked
            || is_foliage_keyword(&lower_mat)
            || is_foliage_keyword(&lower_tex));
    let is_obelisk = lower_mat.contains("obelisk") || lower_tex.contains("obelisk");
    (skip_material, is_foliage, is_obelisk)
}

#[allow(clippy::too_many_arguments)]
fn build_cached_material_info(
    resolved: ResolvedMaterialPbr,
    skip_material: bool,
    is_foliage: bool,
    is_obelisk: bool,
    has_gpu_texture: bool,
    albedo_dims: [u32; 2],
    albedo_is_vt: bool,
    normal_texture_ptr: u64,
    normal_vt_layer: Option<u32>,
    has_normal_texture: bool,
    orm_texture_ptr: u64,
    orm_vt_layer: Option<u32>,
    has_orm_texture: bool,
    orm_summary: Option<OrmChannelSummary>,
    has_emissive_texture: bool,
    emissive_color: Option<[f32; 4]>,
    universal_slot: u32,
    universal_flags: u32,
    orm_swizzle: OrmChannelSwizzle,
    gpu_material_bind_key: u64,
) -> CachedMaterialInfo {
    let default_roughness = if is_obelisk {
        0.28
    } else if is_foliage {
        0.58
    } else {
        0.84
    };
    let roughness = resolved
        .roughness_scalar
        .or_else(|| orm_summary.map(|s| s.mean_roughness))
        .unwrap_or(default_roughness)
        .clamp(0.08, 0.98);
    let metallic = resolved
        .metallic_scalar
        .or_else(|| orm_summary.map(|s| s.mean_metallic))
        .unwrap_or(if is_obelisk { 0.75 } else { 0.0 })
        .clamp(0.0, 1.0);
    let ao = orm_summary.map(|s| s.mean_ao).unwrap_or(1.0);
    let subsurface = resolved
        .subsurface_intensity
        .unwrap_or(
            if is_foliage || resolved.shading_model == ShadingModelKind::TwoSidedFoliage {
                0.62
            } else if resolved.shading_model == ShadingModelKind::Subsurface || resolved.subsurface_color.is_some() {
                0.35
            } else {
                0.0
            },
        )
        .clamp(0.0, 2.0);
    let emissive_intensity =
        resolved
            .emissive_intensity
            .unwrap_or(if has_emissive_texture || emissive_color.is_some() {
                1.0
            } else {
                0.0
            });
    let normal_strength = resolved.normal_strength.unwrap_or(1.0).clamp(0.0, 4.0);

    CachedMaterialInfo {
        blend_mode: resolved.base.blend_mode,
        two_sided: resolved.base.two_sided || is_foliage,
        opacity_mask_clip: resolved.base.opacity_mask_clip,
        base_color: resolved.base.base_color,
        albedo_texture_ptr: resolved.base.albedo_texture_ptr,
        has_gpu_texture,
        skip_material,
        is_foliage,
        is_obelisk,
        shading_model: resolved.shading_model,
        normal_texture_ptr,
        normal_vt_layer,
        orm_texture_ptr,
        orm_vt_layer,
        orm_layout: resolved.orm_layout,
        emissive_texture_ptr: resolved.emissive_texture_ptr,
        subsurface_texture_ptr: resolved.subsurface_texture_ptr,
        has_normal_texture,
        has_orm_texture,
        has_emissive_texture,
        albedo_dims,
        albedo_is_vt,
        color_tint: resolved.color_tint,
        foliage_tint: resolved.foliage_tint,
        subsurface_color: resolved.subsurface_color,
        emissive_color,
        roughness,
        metallic,
        ao,
        subsurface,
        emissive_intensity,
        normal_strength,
        universal_slot,
        universal_flags,
        orm_swizzle,
        gpu_material_bind_key,
    }
}

impl LiveState {
    #[allow(dead_code)]
    #[inline]
    pub(super) fn material_info(&self, mat_ptr: u64) -> Option<&CachedMaterialInfo> {
        self.materials.get(&mat_ptr)
    }

    #[allow(dead_code)]
    #[inline]
    pub(super) fn material_pbr_binding(&self, mat_ptr: u64) -> Option<MaterialPbrBinding> {
        self.materials.get(&mat_ptr).map(CachedMaterialInfo::pbr_binding)
    }

    pub(super) fn ensure_material(&mut self, mem: &RawProcessMemory, exe_base: u64, mat_ptr: u64) {
        if mat_ptr == 0 || self.materials.contains_key(&mat_ptr) {
            return;
        }
        let mut resolved: ResolvedMaterialPbr = resolve_material_pbr(mem, exe_base, mat_ptr);
        let extras = recover_material_pbr_channels(mem, exe_base, mat_ptr, &mut resolved);
        let (skip_material, is_foliage, is_obelisk) = classify_material_flags(&resolved);
        if is_foliage && resolved.subsurface_color.is_none() && resolved.switch_use_subsurface != Some(false) {
            resolved.subsurface_color = resolved
                .foliage_tint
                .or(resolved.color_tint)
                .or(resolved.base.base_color)
                .or(Some([0.42, 0.62, 0.16, 1.0]));
        }

        let mut has_gpu_texture = false;
        let mut albedo_dims = [0u32; 2];
        let mut albedo_format: Option<PixelFormatKind> = None;
        let mut albedo_is_vt = false;
        let mut albedo_vt_layers: Vec<PixelFormatKind> = Vec::new();
        let mut albedo_summary: Option<AlbedoMipSummary> = None;
        let check_warm_rock = !is_foliage
            && !is_obelisk
            && is_warm_island_rock_material(
                &resolved.base.material_name,
                &resolved.base.texture_name,
                &extras.parent_names,
            );
        let tex_ptr = resolved.base.albedo_texture_ptr;
        // Obelisk materials store RGB channel masks (not direct sRGB albedo); use clean metallic PBR on Obelisk!
        let allow_tex = !skip_material && tex_ptr != 0 && !is_obelisk;
        if allow_tex {
            if let Some(backend) = self.backend.as_mut() {
                if backend.has_texture(tex_ptr) {
                    has_gpu_texture = true;
                    if let Some(meta) = lookup_uploaded_tex_meta(tex_ptr) {
                        albedo_dims = [meta.width, meta.height];
                        albedo_format = Some(meta.format);
                        albedo_is_vt = meta.is_vt;
                        albedo_summary = meta.albedo_summary;
                    }
                } else if self.texture_attempted.insert(tex_ptr) {
                    if let Some((mip, is_vt)) = resolve_texture_mip_with_fallback(
                        mem,
                        exe_base,
                        tex_ptr,
                        0,
                        PBR_MAX_TEXTURE_DIM,
                        |r, base, ptr, layer, dim| {
                            oodle_iostore::try_read_texture_mip_iostore(r, base, ptr, layer, dim)
                        },
                    ) {
                        albedo_dims = [mip.width, mip.height];
                        albedo_format = Some(mip.format);
                        albedo_is_vt = is_vt;
                        if check_warm_rock {
                            albedo_summary = summarize_albedo_mip(&mip);
                        }
                        if let Some(live_fmt) = map_albedo_pixel_format_for_dims(mip.format, mip.width, mip.height) {
                            has_gpu_texture = backend.upload_texture(
                                tex_ptr,
                                LiveTextureUpload {
                                    width: mip.width,
                                    height: mip.height,
                                    format: live_fmt,
                                    bytes: &mip.bytes,
                                },
                            );
                        }
                        if !has_gpu_texture {
                            if let Some(rgba8) = decode_mip_to_rgba8(&mip) {
                                has_gpu_texture = backend.upload_texture(
                                    tex_ptr,
                                    LiveTextureUpload {
                                        width: mip.width,
                                        height: mip.height,
                                        format: LiveTextureFormat::Rgba8Srgb,
                                        bytes: &rgba8,
                                    },
                                );
                            }
                        }
                        if has_gpu_texture {
                            record_uploaded_tex_meta_with_summary(
                                tex_ptr,
                                mip.width,
                                mip.height,
                                mip.format,
                                is_vt,
                                albedo_summary,
                            );
                            if is_vt {
                                self.vt_textures_decoded = self.vt_textures_decoded.saturating_add(1);
                            }
                        }
                    }
                }
            }
        }

        // Detect multi-layer VT normal/ORM channels when albedo is a multi-layer VT.
        let mut normal_ptr = resolved.normal_texture_ptr;
        let mut normal_vt_layer: Option<u32> = None;
        let mut orm_ptr = resolved.orm_texture_ptr;
        let mut orm_vt_layer: Option<u32> = None;
        if allow_tex && albedo_is_vt {
            if let Some(vt_info) = read_texture2d_vt_info(mem, exe_base, tex_ptr) {
                for layer in 0..vt_info.num_layers.min(4) {
                    if let Some(fmt) = vt_info.layer_formats[layer as usize] {
                        albedo_vt_layers.push(fmt);
                    }
                }
                if (normal_ptr == 0 || orm_ptr == 0) && vt_info.num_layers >= 2 {
                    for layer in 1..vt_info.num_layers.min(4) {
                        match vt_info.layer_formats[layer as usize] {
                            Some(PixelFormatKind::Bc5) if normal_ptr == 0 => {
                                normal_ptr = tex_ptr;
                                normal_vt_layer = Some(layer);
                            }
                            Some(
                                PixelFormatKind::Bc1
                                | PixelFormatKind::Bc3
                                | PixelFormatKind::Bc4
                                | PixelFormatKind::Bc7
                                | PixelFormatKind::Rgba8
                                | PixelFormatKind::Bgra8,
                            ) if orm_ptr == 0 => {
                                orm_ptr = tex_ptr;
                                orm_vt_layer = Some(layer);
                            }
                            _ => {}
                        }
                    }
                }
            }
        }

        // Upload resident/IoStore 512–1024 px Normal map directly via hardware linear BC
        // (`Bc5Unorm`/`Bc7Unorm`/`Bc3Unorm`/`Bc1Unorm`, 4x VRAM cut + zero CPU unpack),
        // falling back cleanly to CPU-unpacked `Rgba8Unorm` if non-aligned or BC unsupported.
        let mut has_normal_texture = false;
        let mut normal_dims = [0u32; 2];
        let mut normal_format: Option<PixelFormatKind> = None;
        let mut normal_gpu_key = 0u64;
        if !skip_material && normal_ptr != 0 {
            let n_layer = normal_vt_layer.unwrap_or(0);
            let gpu_key = channel_tex_key(normal_ptr, NORMAL_TEX_KEY_BIT, n_layer);
            if let Some(backend) = self.backend.as_mut() {
                if backend.has_texture(gpu_key) {
                    has_normal_texture = true;
                    normal_gpu_key = gpu_key;
                    if let Some(meta) = lookup_uploaded_tex_meta(gpu_key) {
                        normal_dims = [meta.width, meta.height];
                        normal_format = Some(meta.format);
                    }
                } else if self.texture_attempted.insert(gpu_key) {
                    if let Some((mip, is_vt)) = resolve_texture_mip_with_fallback(
                        mem,
                        exe_base,
                        normal_ptr,
                        n_layer,
                        PBR_AUX_CHANNEL_MAX_DIM,
                        |r, base, ptr, layer, dim| {
                            oodle_iostore::try_read_texture_mip_iostore(r, base, ptr, layer, dim)
                        },
                    ) {
                        normal_dims = [mip.width, mip.height];
                        let mut uploaded_fmt = mip.format;
                        let mut uploaded = false;
                        if let Some(live_fmt) = map_linear_normal_pixel_format(mip.format, mip.width, mip.height) {
                            uploaded = backend.upload_texture(
                                gpu_key,
                                LiveTextureUpload {
                                    width: mip.width,
                                    height: mip.height,
                                    format: live_fmt,
                                    bytes: &mip.bytes,
                                },
                            );
                        }
                        if !uploaded {
                            if let Some(rgba8) = decode_normal_mip_to_rgba8(&mip) {
                                uploaded = backend.upload_texture(
                                    gpu_key,
                                    LiveTextureUpload {
                                        width: mip.width,
                                        height: mip.height,
                                        format: LiveTextureFormat::Rgba8Unorm,
                                        bytes: &rgba8,
                                    },
                                );
                                uploaded_fmt = PixelFormatKind::Rgba8;
                            }
                        }
                        if uploaded {
                            normal_format = Some(uploaded_fmt);
                            record_uploaded_tex_meta(gpu_key, mip.width, mip.height, uploaded_fmt, is_vt);
                            has_normal_texture = true;
                            normal_gpu_key = gpu_key;
                        }
                    }
                }
            }
        }

        // Upload resident/IoStore 512–1024 px ORM/ORD/MRAO/RMO map directly via hardware linear BC
        // (`Bc1Unorm`/`Bc3Unorm`/`Bc4Unorm`/`Bc5Unorm`/`Bc7Unorm`/`R8Unorm`, 4–8x VRAM cut),
        // falling back cleanly to CPU-unpacked `Rgba8Unorm` when non-aligned or BC unsupported.
        let mut has_orm_texture = false;
        let mut orm_dims = [0u32; 2];
        let mut orm_format: Option<PixelFormatKind> = None;
        let mut orm_gpu_key = 0u64;
        let mut orm_summary: Option<OrmChannelSummary> = None;
        if !skip_material && orm_ptr != 0 {
            let o_layer = orm_vt_layer.unwrap_or(0);
            let gpu_key = channel_tex_key(orm_ptr, ORM_TEX_KEY_BIT, o_layer);
            if let Some(backend) = self.backend.as_mut() {
                if backend.has_texture(gpu_key) {
                    has_orm_texture = true;
                    orm_gpu_key = gpu_key;
                    orm_summary = self.orm_summaries.get(&gpu_key).copied();
                    if let Some(meta) = lookup_uploaded_tex_meta(gpu_key) {
                        orm_dims = [meta.width, meta.height];
                        orm_format = Some(meta.format);
                    }
                } else if self.texture_attempted.insert(gpu_key) {
                    if let Some((mip, is_vt)) = resolve_texture_mip_with_fallback(
                        mem,
                        exe_base,
                        orm_ptr,
                        o_layer,
                        PBR_AUX_CHANNEL_MAX_DIM,
                        |r, base, ptr, layer, dim| {
                            oodle_iostore::try_read_texture_mip_iostore(r, base, ptr, layer, dim)
                        },
                    ) {
                        orm_dims = [mip.width, mip.height];
                        orm_summary = summarize_orm_mip(&mip, resolved.orm_layout);
                        if let Some(sum) = orm_summary {
                            self.orm_summaries.insert(gpu_key, sum);
                        }
                        let mut uploaded_fmt = mip.format;
                        let mut uploaded = false;
                        if let Some(live_fmt) = map_linear_orm_pixel_format(mip.format, mip.width, mip.height) {
                            uploaded = backend.upload_texture(
                                gpu_key,
                                LiveTextureUpload {
                                    width: mip.width,
                                    height: mip.height,
                                    format: live_fmt,
                                    bytes: &mip.bytes,
                                },
                            );
                        }
                        if !uploaded {
                            if let Some(rgba8) = decode_mip_to_rgba8(&mip) {
                                uploaded = backend.upload_texture(
                                    gpu_key,
                                    LiveTextureUpload {
                                        width: mip.width,
                                        height: mip.height,
                                        format: LiveTextureFormat::Rgba8Unorm,
                                        bytes: &rgba8,
                                    },
                                );
                                uploaded_fmt = PixelFormatKind::Rgba8;
                            }
                        }
                        if uploaded {
                            orm_format = Some(uploaded_fmt);
                            record_uploaded_tex_meta(gpu_key, mip.width, mip.height, uploaded_fmt, is_vt);
                            has_orm_texture = true;
                            orm_gpu_key = gpu_key;
                        }
                    }
                }
            }
        }

        // Upload resident/IoStore 512–1024 px Emissive map (hardware sRGB BC or Rgba8Srgb fallback).
        let mut has_emissive_texture = false;
        let mut emissive_dims = [0u32; 2];
        let mut emissive_format: Option<PixelFormatKind> = None;
        let mut emissive_gpu_key = 0u64;
        let mut emissive_color = resolved.emissive_color;
        if !skip_material && resolved.emissive_texture_ptr != 0 {
            let gpu_key = channel_tex_key(resolved.emissive_texture_ptr, EMISSIVE_TEX_KEY_BIT, 0);
            if let Some(backend) = self.backend.as_mut() {
                if backend.has_texture(gpu_key) {
                    has_emissive_texture = true;
                    emissive_gpu_key = gpu_key;
                    if let Some(meta) = lookup_uploaded_tex_meta(gpu_key) {
                        emissive_dims = [meta.width, meta.height];
                        emissive_format = Some(meta.format);
                    }
                } else if self.texture_attempted.insert(gpu_key) {
                    if let Some((mip, is_vt)) = resolve_texture_mip_with_fallback(
                        mem,
                        exe_base,
                        resolved.emissive_texture_ptr,
                        0,
                        PBR_AUX_CHANNEL_MAX_DIM,
                        |r, base, ptr, layer, dim| {
                            oodle_iostore::try_read_texture_mip_iostore(r, base, ptr, layer, dim)
                        },
                    ) {
                        emissive_dims = [mip.width, mip.height];
                        if emissive_color.is_none() {
                            if let Some(mean_rgb) = summarize_emissive_mip(&mip) {
                                emissive_color = Some([mean_rgb[0], mean_rgb[1], mean_rgb[2], 1.0]);
                            }
                        }
                        let mut uploaded_fmt = mip.format;
                        let mut uploaded = false;
                        if let Some(live_fmt) = map_albedo_pixel_format_for_dims(mip.format, mip.width, mip.height) {
                            uploaded = backend.upload_texture(
                                gpu_key,
                                LiveTextureUpload {
                                    width: mip.width,
                                    height: mip.height,
                                    format: live_fmt,
                                    bytes: &mip.bytes,
                                },
                            );
                        }
                        if !uploaded {
                            if let Some(rgba8) = decode_mip_to_rgba8(&mip) {
                                uploaded = backend.upload_texture(
                                    gpu_key,
                                    LiveTextureUpload {
                                        width: mip.width,
                                        height: mip.height,
                                        format: LiveTextureFormat::Rgba8Srgb,
                                        bytes: &rgba8,
                                    },
                                );
                                uploaded_fmt = PixelFormatKind::Rgba8;
                            }
                        }
                        if uploaded {
                            emissive_format = Some(uploaded_fmt);
                            record_uploaded_tex_meta(gpu_key, mip.width, mip.height, uploaded_fmt, is_vt);
                            has_emissive_texture = true;
                            emissive_gpu_key = gpu_key;
                        }
                    }
                }
            }
        }

        maybe_calibrate_neutral_rock_tint(&mut resolved, &extras, is_foliage, is_obelisk, albedo_summary);

        // Run Universal Black-Box Material Bridge (`ark-material-bridge`) -> 144 B `UniversalMaterialGpu`
        // + register persistent per-material GPU texture binding (Albedo + Normal + ORM + Emissive).
        let translated = translate_resolved_material(
            mat_ptr,
            &resolved,
            is_foliage,
            is_obelisk,
            &extras,
            &MaterialBridgeChannels {
                albedo_dims,
                albedo_format,
                albedo_is_vt,
                albedo_vt_layers,
                has_albedo: has_gpu_texture,
                normal_ptr,
                normal_vt_layer,
                normal_dims,
                normal_format,
                has_normal: has_normal_texture,
                orm_ptr,
                orm_vt_layer,
                orm_dims,
                orm_format,
                has_orm: has_orm_texture,
                orm_summary,
                emissive_dims,
                emissive_format,
                has_emissive: has_emissive_texture,
                emissive_color,
            },
        );
        let slot = self.material_table.insert(mat_ptr, translated.gpu);
        let mut gpu_material_bind_key = 0u64;
        if !skip_material {
            if let Some(backend) = self.backend.as_mut() {
                let bind_key = material_bind_key(mat_ptr);
                backend.register_material_binding(
                    bind_key,
                    LiveMaterialBinding {
                        material_slot: slot.0,
                        feature_flags: translated.feature_flags.bits(),
                        albedo_tex_key: if has_gpu_texture { tex_ptr } else { 0 },
                        normal_tex_key: normal_gpu_key,
                        orm_tex_key: orm_gpu_key,
                        emissive_tex_key: emissive_gpu_key,
                    },
                );
                gpu_material_bind_key = bind_key;
            }
        }

        let info = build_cached_material_info(
            resolved,
            skip_material,
            is_foliage,
            is_obelisk,
            has_gpu_texture,
            albedo_dims,
            albedo_is_vt,
            normal_ptr,
            normal_vt_layer,
            has_normal_texture,
            orm_ptr,
            orm_vt_layer,
            has_orm_texture,
            orm_summary,
            has_emissive_texture,
            emissive_color,
            slot.0,
            translated.feature_flags.bits(),
            translated.orm_swizzle,
            gpu_material_bind_key,
        );
        self.materials.insert(mat_ptr, info);
    }

    /// Shares resident bark Normal + ORM maps from a sibling wood material on the same
    /// `UStaticMesh` (e.g. `MI_BigPalm_Bark` -> `MI_BigPalm_cut_surface` / `MI_cut_surface`)
    /// when a tree cut-surface cap material only authors an albedo texture (`0` extra VRAM).
    pub(super) fn inherit_sibling_wood_pbr_channels(
        &mut self,
        mem: &RawProcessMemory,
        exe_base: u64,
        material_ptrs: &[u64],
    ) {
        if material_ptrs.len() < 2 {
            return;
        }
        let mut named: Vec<(u64, String)> = Vec::with_capacity(material_ptrs.len());
        for &ptr in material_ptrs {
            if ptr == 0 || !self.materials.contains_key(&ptr) {
                continue;
            }
            let name = read_object_name(mem, exe_base, ptr).unwrap_or_default();
            named.push((ptr, name));
        }
        let updated = apply_sibling_wood_pbr_inheritance(&named, &mut self.materials, &mut self.material_table);
        if let Some(backend) = self.backend.as_mut() {
            for (mat_ptr, binding) in updated {
                let bind_key = material_bind_key(mat_ptr);
                backend.register_material_binding(bind_key, binding);
            }
        }
    }
}

pub(super) fn is_cut_surface_material_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("cut_surface")
        || lower.contains("cutsurface")
        || lower.contains("stumpcap")
        || lower.contains("stump_cap")
        || lower.contains("trunk_cap")
        || lower.contains("bark_cap")
}

/// Pure sibling bark Normal/ORM inheritance pass shared between live mesh loading and offline tests.
/// Returns the `(mat_ptr, LiveMaterialBinding)` entries whose GPU binding needs re-registration.
pub(super) fn apply_sibling_wood_pbr_inheritance(
    named_materials: &[(u64, String)],
    materials: &mut HashMap<u64, CachedMaterialInfo>,
    material_table: &mut MaterialTableBuilder,
) -> Vec<(u64, LiveMaterialBinding)> {
    // Pick the best opaque wood/bark donor on this mesh that already has Normal and/or ORM.
    let mut best_donor: Option<(i32, CachedMaterialInfo)> = None;
    for (ptr, name) in named_materials {
        let Some(info) = materials.get(ptr) else {
            continue;
        };
        if info.skip_material || info.is_foliage || info.is_obelisk {
            continue;
        }
        if !info.has_normal_texture && !info.has_orm_texture {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        let mut score = 0i32;
        if info.has_normal_texture {
            score += 40;
        }
        if info.has_orm_texture {
            score += 40;
        }
        if is_solid_wood_material_name(&lower) && !is_cut_surface_material_name(&lower) {
            score += 50;
        }
        if lower.contains("bark") || lower.contains("trunk") {
            score += 25;
        }
        if best_donor.as_ref().is_none_or(|(bs, _)| score > *bs) {
            best_donor = Some((score, info.clone()));
        }
    }
    let Some((_, donor)) = best_donor else {
        return Vec::new();
    };

    let mut rebind = Vec::new();
    for (ptr, name) in named_materials {
        if !is_cut_surface_material_name(name) {
            continue;
        }
        let Some(target) = materials.get_mut(ptr) else {
            continue;
        };
        if target.skip_material || target.is_foliage || target.is_obelisk {
            continue;
        }
        let mut changed = false;
        let mut flags = MaterialFeatureFlags::from_bits_truncate(target.universal_flags);
        if !target.has_normal_texture && donor.has_normal_texture && donor.normal_texture_ptr != 0 {
            target.normal_texture_ptr = donor.normal_texture_ptr;
            target.normal_vt_layer = donor.normal_vt_layer;
            target.has_normal_texture = true;
            flags.insert(MaterialFeatureFlags::HAS_NORMAL_TEX);
            let donor_flags = MaterialFeatureFlags::from_bits_truncate(donor.universal_flags);
            if donor_flags.contains(MaterialFeatureFlags::NORMAL_IS_BC5) {
                flags.insert(MaterialFeatureFlags::NORMAL_IS_BC5);
            } else {
                flags.remove(MaterialFeatureFlags::NORMAL_IS_BC5);
            }
            changed = true;
        }
        if !target.has_orm_texture && donor.has_orm_texture && donor.orm_texture_ptr != 0 {
            target.orm_texture_ptr = donor.orm_texture_ptr;
            target.orm_vt_layer = donor.orm_vt_layer;
            target.orm_layout = donor.orm_layout;
            target.orm_swizzle = donor.orm_swizzle;
            target.has_orm_texture = true;
            target.roughness = donor.roughness;
            target.ao = donor.ao;
            flags.insert(MaterialFeatureFlags::HAS_ORM_TEX);
            changed = true;
        }
        if !changed {
            continue;
        }

        let mut gpu_desc = material_table
            .lookup_key(*ptr)
            .and_then(|s| material_table.get(s))
            .copied()
            .unwrap_or_default();
        gpu_desc.flags_and_swizzle[0] = flags.bits();
        gpu_desc.flags_and_swizzle[1] = target.orm_swizzle.pack_u32();
        gpu_desc.pbr_scalars[0] = target.roughness;
        gpu_desc.pbr_scalars[2] = target.ao;
        let new_slot = material_table.insert(*ptr, gpu_desc);
        target.universal_slot = new_slot.0;
        target.universal_flags = flags.bits();

        let normal_tex_key = if target.has_normal_texture && target.normal_texture_ptr != 0 {
            channel_tex_key(
                target.normal_texture_ptr,
                NORMAL_TEX_KEY_BIT,
                target.normal_vt_layer.unwrap_or(0),
            )
        } else {
            0
        };
        let orm_tex_key = if target.has_orm_texture && target.orm_texture_ptr != 0 {
            channel_tex_key(
                target.orm_texture_ptr,
                ORM_TEX_KEY_BIT,
                target.orm_vt_layer.unwrap_or(0),
            )
        } else {
            0
        };
        let emissive_tex_key = if target.has_emissive_texture && target.emissive_texture_ptr != 0 {
            channel_tex_key(target.emissive_texture_ptr, EMISSIVE_TEX_KEY_BIT, 0)
        } else {
            0
        };
        rebind.push((
            *ptr,
            LiveMaterialBinding {
                material_slot: new_slot.0,
                feature_flags: flags.bits(),
                albedo_tex_key: if target.has_gpu_texture {
                    target.albedo_texture_ptr
                } else {
                    0
                },
                normal_tex_key,
                orm_tex_key,
                emissive_tex_key,
            },
        ));
    }
    rebind
}

#[inline]
const fn is_bc_block_aligned(width: u32, height: u32) -> bool {
    width >= 4 && height >= 4 && width % 4 == 0 && height % 4 == 0
}

pub(super) fn map_albedo_pixel_format(fmt: PixelFormatKind) -> Option<LiveTextureFormat> {
    match fmt {
        PixelFormatKind::Bgra8 => Some(LiveTextureFormat::Bgra8Srgb),
        PixelFormatKind::Rgba8 => Some(LiveTextureFormat::Rgba8Srgb),
        PixelFormatKind::Bc1 => Some(LiveTextureFormat::Bc1Srgb),
        PixelFormatKind::Bc2 => Some(LiveTextureFormat::Bc2Srgb),
        PixelFormatKind::Bc3 => Some(LiveTextureFormat::Bc3Srgb),
        PixelFormatKind::Bc7 => Some(LiveTextureFormat::Bc7Srgb),
        PixelFormatKind::G8 | PixelFormatKind::G16 | PixelFormatKind::Bc4 | PixelFormatKind::Bc5 => None,
    }
}

/// Dimension-checked sRGB Albedo / Emissive GPU upload format mapper (rejects unaligned BC mips
/// so they fall back cleanly to CPU-unpacked `Rgba8Srgb`).
pub(super) fn map_albedo_pixel_format_for_dims(
    fmt: PixelFormatKind,
    width: u32,
    height: u32,
) -> Option<LiveTextureFormat> {
    match fmt {
        PixelFormatKind::Bgra8 => Some(LiveTextureFormat::Bgra8Srgb),
        PixelFormatKind::Rgba8 => Some(LiveTextureFormat::Rgba8Srgb),
        PixelFormatKind::Bc1 if is_bc_block_aligned(width, height) => Some(LiveTextureFormat::Bc1Srgb),
        PixelFormatKind::Bc2 if is_bc_block_aligned(width, height) => Some(LiveTextureFormat::Bc2Srgb),
        PixelFormatKind::Bc3 if is_bc_block_aligned(width, height) => Some(LiveTextureFormat::Bc3Srgb),
        PixelFormatKind::Bc7 if is_bc_block_aligned(width, height) => Some(LiveTextureFormat::Bc7Srgb),
        _ => None,
    }
}

/// Hardware linear GPU upload format mapper for tangent-space Normal maps (`Bc5Unorm` /
/// `Bc7Unorm` / `Bc3Unorm` / `Bc1Unorm` when 4x4 block-aligned, or `Rgba8Unorm`).
/// Avoids 4x larger CPU RGBA8 unpacking and feeds `universal_pbr.wgsl::decode_tangent_normal`
/// directly.
pub(super) fn map_linear_normal_pixel_format(
    fmt: PixelFormatKind,
    width: u32,
    height: u32,
) -> Option<LiveTextureFormat> {
    match fmt {
        PixelFormatKind::Rgba8 => Some(LiveTextureFormat::Rgba8Unorm),
        PixelFormatKind::Bc5 if is_bc_block_aligned(width, height) => Some(LiveTextureFormat::Bc5Unorm),
        PixelFormatKind::Bc7 if is_bc_block_aligned(width, height) => Some(LiveTextureFormat::Bc7Unorm),
        PixelFormatKind::Bc3 if is_bc_block_aligned(width, height) => Some(LiveTextureFormat::Bc3Unorm),
        PixelFormatKind::Bc1 if is_bc_block_aligned(width, height) => Some(LiveTextureFormat::Bc1Unorm),
        _ => None,
    }
}

/// Hardware linear GPU upload format mapper for ORM / ORD / MRAO / RMO / single-channel
/// roughness maps (`Bc1Unorm` / `Bc3Unorm` / `Bc4Unorm` / `Bc5Unorm` / `Bc7Unorm` when
/// 4x4 block-aligned, `R8Unorm` for `G8`, or `Rgba8Unorm`).
pub(super) fn map_linear_orm_pixel_format(fmt: PixelFormatKind, width: u32, height: u32) -> Option<LiveTextureFormat> {
    match fmt {
        PixelFormatKind::Rgba8 => Some(LiveTextureFormat::Rgba8Unorm),
        PixelFormatKind::G8 => Some(LiveTextureFormat::R8Unorm),
        PixelFormatKind::Bc1 if is_bc_block_aligned(width, height) => Some(LiveTextureFormat::Bc1Unorm),
        PixelFormatKind::Bc3 if is_bc_block_aligned(width, height) => Some(LiveTextureFormat::Bc3Unorm),
        PixelFormatKind::Bc4 if is_bc_block_aligned(width, height) => Some(LiveTextureFormat::Bc4Unorm),
        PixelFormatKind::Bc5 if is_bc_block_aligned(width, height) => Some(LiveTextureFormat::Bc5Unorm),
        PixelFormatKind::Bc7 if is_bc_block_aligned(width, height) => Some(LiveTextureFormat::Bc7Unorm),
        _ => None,
    }
}

pub(super) fn is_volume_or_sky_name(lower: &str) -> bool {
    for kw in [
        "skysphere",
        "sky_sphere",
        "skydome",
        "sky_dome",
        "skybox",
        "sky_box",
        "volumetriccloud",
        "cloudvolume",
        "heightfog",
        "fogsheet",
        "fog_sheet",
        "godray",
        "lightshaft",
        "blockingvolume",
        "collision",
        "trigger",
        "postprocess",
        "waterbody",
        "watermesh",
        "oceanplane",
        "ocean_plane",
        "water_plane",
        "waterplane",
        "riverspline",
        "river_water",
        "water_river",
        "spline",
        "shoreline_foam",
        "foam_decal",
        "worldbounds",
        "killz",
        "decal",
        "caustic",
        "dome_sky",
        "atmosphere",
        "proxy",
        "blocker",
        "navmesh",
    ] {
        if lower.contains(kw) {
            return true;
        }
    }
    false
}

pub(super) fn is_foliage_keyword(lower: &str) -> bool {
    for kw in [
        "leaf", "leaves", "frond", "foliage", "fern", "bush", "grass", "canopy", "palm", "vine", "ivy", "shrub",
        "weed", "hedge", "plant", "reed", "kelp", "seaweed", "branch", "needle", "tree", "jungle", "flora", "clover",
        "moss", "bamboo",
    ] {
        if lower.contains(kw) {
            return true;
        }
    }
    false
}

/// Computes the per-instance linear RGB multiplier from extracted `UMaterialInstance` `FLinearColor`
/// tint parameters (`FoliageTint`, `BaseColorTint`, `SubsurfaceColor`) so distant tropical palm
/// crowns (`trees_R`) match UE5's warm sunlit lime-green instead of dark olive.
fn compute_instance_tint_rgb(
    has_tex: bool,
    is_foliage: bool,
    is_obelisk: bool,
    meta: &CachedMeshMeta,
    mat: Option<&CachedMaterialInfo>,
    is_ism: bool,
) -> [f32; 3] {
    if has_tex {
        if is_foliage {
            let mut rgb = if let Some(c) = mat.and_then(|m| m.foliage_tint.or(m.color_tint).or(m.base_color)) {
                let mx = c[0].max(c[1]).max(c[2]);
                if mx >= 0.15 {
                    [c[0].clamp(0.22, 2.2), c[1].clamp(0.22, 2.2), c[2].clamp(0.18, 2.0)]
                } else {
                    [1.0, 1.0, 1.0]
                }
            } else {
                [1.0, 1.0, 1.0]
            };
            // Blend subtle warm sunlit lime-green transmission when SubsurfaceColor is authored on palm/foliage MIs.
            if let Some(sss) = mat.and_then(|m| m.subsurface_color) {
                let sss_max = sss[0].max(sss[1]).max(sss[2]);
                if sss_max >= 0.15 && sss[1] >= sss[2] * 1.1 {
                    let norm = [
                        (sss[0] / sss_max).clamp(0.25, 1.35),
                        (sss[1] / sss_max).clamp(0.45, 1.45),
                        (sss[2] / sss_max).clamp(0.12, 1.0),
                    ];
                    for k in 0..3 {
                        rgb[k] = (rgb[k] * 0.82 + (rgb[k] * norm[k] * 1.28) * 0.18).clamp(0.22, 2.2);
                    }
                }
            }
            rgb
        } else if let Some(c) = mat.and_then(|m| m.color_tint) {
            let mx = c[0].max(c[1]).max(c[2]);
            if mx >= 0.15 {
                [c[0].clamp(0.25, 1.8), c[1].clamp(0.25, 1.8), c[2].clamp(0.25, 1.8)]
            } else {
                [1.0, 1.0, 1.0]
            }
        } else {
            [1.0, 1.0, 1.0]
        }
    } else if let Some(c) = mat.and_then(|m| {
        if is_foliage {
            m.foliage_tint.or(m.color_tint).or(m.subsurface_color).or(m.base_color)
        } else {
            m.color_tint.or(m.base_color)
        }
    }) {
        [c[0].clamp(0.05, 1.25), c[1].clamp(0.05, 1.25), c[2].clamp(0.04, 1.25)]
    } else if is_obelisk {
        [0.58, 0.65, 0.72]
    } else if meta.is_rock_name {
        [0.62, 0.36, 0.14]
    } else if meta.is_bark_name {
        [0.24, 0.15, 0.08]
    } else if is_foliage {
        // Warm sunlit tropical lime-green fallback (instead of dark olive [0.14, 0.28, 0.05]).
        [0.24, 0.42, 0.08]
    } else if is_ism {
        [0.48, 0.30, 0.14]
    } else {
        [0.54, 0.34, 0.15]
    }
}

pub(super) fn build_instance_shading(
    rows: Affine,
    meta: &CachedMeshMeta,
    mat: Option<&CachedMaterialInfo>,
    is_ism: bool,
) -> (LiveInstance, bool, bool, u64) {
    let has_tex = mat.is_some_and(|m| m.has_gpu_texture);
    let tex_key = if let Some(m) = mat {
        if m.gpu_material_bind_key != 0 {
            m.gpu_material_bind_key
        } else if m.has_gpu_texture {
            m.albedo_texture_ptr
        } else {
            0
        }
    } else {
        0
    };
    // The resolved material wins: a bark material on a foliage-named mesh
    // (BigPalm_SM, Kapok_SM, ...) must not inherit the mesh's foliage tint.
    let is_foliage = mat.map(|m| m.is_foliage).unwrap_or(meta.is_foliage_name);
    let is_obelisk = mat.is_some_and(|m| m.is_obelisk) || meta.is_obelisk_name;
    let alpha_masked = has_tex && (mat.is_some_and(|m| m.blend_mode == BlendModeKind::Masked) || is_foliage);
    let two_sided = mat.is_some_and(|m| m.two_sided) || is_foliage;
    let raw_clip = mat.map(|m| m.opacity_mask_clip).unwrap_or(0.333);
    let alpha_clip = if alpha_masked {
        raw_clip.clamp(0.15, 0.85)
    } else {
        raw_clip
    };

    let rgb = compute_instance_tint_rgb(has_tex, is_foliage, is_obelisk, meta, mat, is_ism);

    let roughness = mat.map(|m| m.roughness).unwrap_or(if is_obelisk {
        0.28
    } else if is_foliage {
        0.58
    } else {
        0.84
    });
    let metallic = mat.map(|m| m.metallic).unwrap_or(if is_obelisk { 0.75 } else { 0.0 });
    let subsurface = mat.map(|m| m.subsurface).unwrap_or(if is_foliage { 0.62 } else { 0.0 });

    let mut flags = 0u32;
    if alpha_masked {
        flags |= 1;
    }
    if two_sided {
        flags |= 2;
    }
    if is_obelisk {
        flags |= 4;
    }
    if !has_tex {
        flags |= 8;
    }

    (
        LiveInstance {
            rows,
            tint: [rgb[0], rgb[1], rgb[2], alpha_clip],
            material_params: [roughness, metallic, subsurface, flags as f32],
        },
        alpha_masked,
        two_sided,
        tex_key,
    )
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use ark_ue_bridge::live_mesh::material_vt::{
        MAT_INSTANCE_BASE_OVERRIDES, MAT_INSTANCE_PARENT, MAT_INSTANCE_TEXTURE_PARAMS, VT_BASE_OFFSET_PER_MIP,
        VT_CHUNKS, VT_CHUNK_CODEC_TYPE, VT_CHUNK_INDEX_PER_MIP, VT_CHUNK_SIZE_IN_BYTES, VT_HEIGHT, VT_LAYER_TYPES,
        VT_NUM_LAYERS, VT_NUM_MIPS, VT_TILE_BORDER_SIZE, VT_TILE_DATA_OFFSET_PER_LAYER, VT_TILE_OFFSET_ADDRESSES,
        VT_TILE_OFFSET_DATA, VT_TILE_OFFSET_OFFSETS, VT_TILE_SIZE, VT_WIDTH,
    };
    use ark_ue_bridge::live_mesh::morton_encode_2d;
    use ark_ue_bridge::SliceMemory;

    use super::*;

    struct CountingReader<'a> {
        inner: SliceMemory<'a>,
        reads: Cell<u64>,
    }

    impl<'a> CountingReader<'a> {
        fn new(base: u64, bytes: &'a [u8]) -> Self {
            Self {
                inner: SliceMemory::new(base, bytes),
                reads: Cell::new(0),
            }
        }
    }

    impl MemoryReader for CountingReader<'_> {
        fn read_bytes(&self, address: u64, out: &mut [u8]) -> bool {
            self.reads.set(self.reads.get() + 1);
            self.inner.read_bytes(address, out)
        }
    }

    fn set(buf: &mut [u8], base: u64, addr: u64, val: &[u8]) {
        let off = (addr - base) as usize;
        buf[off..off + val.len()].copy_from_slice(val);
    }

    fn put_tarray(buf: &mut [u8], base: u64, addr: u64, data: u64, num: u32) {
        set(buf, base, addr, &data.to_le_bytes());
        set(buf, base, addr + 8, &num.to_le_bytes());
        set(buf, base, addr + 12, &num.to_le_bytes());
    }

    fn make_meta(foliage: bool) -> CachedMeshMeta {
        CachedMeshMeta {
            center: [0.0; 3],
            extent: [100.0; 3],
            radius: 173.0,
            near_sections: Vec::new(),
            mid_sections: None,
            far_sections: None,
            material_ptrs: Vec::new(),
            mesh_name: if foliage {
                "SM_PalmTree_Fronds".into()
            } else {
                "SM_Cliff_Rock".into()
            },
            skip_as_volume: false,
            is_water_plane: false,
            is_hlod: false,
            is_underwater_prop: false,
            is_foliage_name: foliage,
            is_rock_name: !foliage,
            is_bark_name: false,
            is_obelisk_name: false,
            has_tangents: true,
        }
    }

    #[test]
    fn pbr_channel_cache_decodes_multi_channel_material_and_is_zero_read_in_steady_state() {
        // Synthesize a UMaterialInstance with:
        // - Albedo VT (256x256 BC1, 2x2 Morton tiles, border=4)
        // - Normal texture (4x4 BC5 -> unpacked RGBA8 tangent-space normal)
        // - ORM texture (4x4 RGBA8: AO=0.90, Roughness=0.45, Metallic=0.80)
        const BASE: u64 = 0x10_0000;
        const MAT_MI: u64 = BASE;
        const MAT_BASE: u64 = BASE + 0x400;
        const TEX_ALB: u64 = BASE + 0x800;
        const TEX_NRM: u64 = BASE + 0xA00;
        const TEX_ORM: u64 = BASE + 0xC00;
        const PLAT_ALB: u64 = BASE + 0x1000;
        const PLAT_NRM: u64 = BASE + 0x1100;
        const PLAT_ORM: u64 = BASE + 0x1200;
        const VT: u64 = BASE + 0x1400;
        const CHUNKS: u64 = BASE + 0x1600;
        const CHUNK_IDX: u64 = BASE + 0x1700;
        const BASE_OFF: u64 = BASE + 0x1720;
        const LAYER_OFF: u64 = BASE + 0x1740;
        const TOD_ARR: u64 = BASE + 0x1780;
        const TOD_ADDRS: u64 = BASE + 0x1800;
        const TOD_OFFS: u64 = BASE + 0x1820;
        const MIPS_NRM_PTRS: u64 = BASE + 0x1900;
        const MIP_NRM: u64 = BASE + 0x1940;
        const MIPS_ORM_PTRS: u64 = BASE + 0x1A00;
        const MIP_ORM: u64 = BASE + 0x1A40;
        const TEX_PARAMS: u64 = BASE + 0x1B00;
        const PIX_NRM: u64 = BASE + 0x1D00;
        const PIX_ORM: u64 = BASE + 0x1E00;
        const VT_PAYLOAD: u64 = BASE + 0x2000;

        let tile_bytes: usize = 34 * 34 * 8; // 136x136 padded BC1 tile
        let total_vt = 4 * tile_bytes;
        let mut mem = vec![0u8; 0x2000 + total_vt + 0x200];

        // UMaterialInstance -> Parent = MAT_BASE, Masked + TwoSided + TwoSidedFoliage (6)
        set(&mut mem, BASE, MAT_MI + MAT_INSTANCE_PARENT, &MAT_BASE.to_le_bytes());
        set(&mut mem, BASE, MAT_MI + MAT_INSTANCE_BASE_OVERRIDES, &[0x27]);
        set(&mut mem, BASE, MAT_MI + MAT_INSTANCE_BASE_OVERRIDES + 0x08, &[0x04]); // TwoSided=1
        set(&mut mem, BASE, MAT_MI + MAT_INSTANCE_BASE_OVERRIDES + 0x0A, &[1u8]); // Masked
        set(&mut mem, BASE, MAT_MI + MAT_INSTANCE_BASE_OVERRIDES + 0x0B, &[6u8]); // TwoSidedFoliage
        set(
            &mut mem,
            BASE,
            MAT_MI + MAT_INSTANCE_BASE_OVERRIDES + 0x0C,
            &0.42f32.to_le_bytes(),
        );

        // TextureParameterValues: Albedo VT (sRGB), Normal BC5 (TC_Normalmap=1), ORM (TC_Masks=2)
        put_tarray(&mut mem, BASE, MAT_MI + MAT_INSTANCE_TEXTURE_PARAMS, TEX_PARAMS, 3);
        set(&mut mem, BASE, TEX_PARAMS + 0x10, &TEX_ALB.to_le_bytes());
        set(&mut mem, BASE, TEX_PARAMS + 0x28 + 0x10, &TEX_NRM.to_le_bytes());
        set(&mut mem, BASE, TEX_PARAMS + 0x50 + 0x10, &TEX_ORM.to_le_bytes());

        set(&mut mem, BASE, TEX_ALB + 0x100, &[0u8]); // TC_Default
        set(&mut mem, BASE, TEX_ALB + 0x10E, &[1u8]); // SRGB=1
        set(&mut mem, BASE, TEX_ALB + 0x160, &PLAT_ALB.to_le_bytes());

        set(&mut mem, BASE, TEX_NRM + 0x100, &[1u8]); // TC_Normalmap
        set(&mut mem, BASE, TEX_NRM + 0x10E, &[0u8]); // linear
        set(&mut mem, BASE, TEX_NRM + 0x160, &PLAT_NRM.to_le_bytes());

        set(&mut mem, BASE, TEX_ORM + 0x100, &[2u8]); // TC_Masks
        set(&mut mem, BASE, TEX_ORM + 0x10E, &[0u8]); // linear
        set(&mut mem, BASE, TEX_ORM + 0x160, &PLAT_ORM.to_le_bytes());

        // Albedo VT (256x256 BC1, 2x2 tiles, border=4)
        set(&mut mem, BASE, PLAT_ALB + 0x28, &VT.to_le_bytes());
        set(&mut mem, BASE, VT + VT_NUM_LAYERS, &1u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_NUM_MIPS, &1u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_WIDTH, &256u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_HEIGHT, &256u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_TILE_SIZE, &128u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_TILE_BORDER_SIZE, &4u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_LAYER_TYPES, &[5u8]); // PF_DXT1
        put_tarray(&mut mem, BASE, VT + VT_CHUNKS, CHUNKS, 1);
        put_tarray(&mut mem, BASE, VT + VT_CHUNK_INDEX_PER_MIP, CHUNK_IDX, 1);
        put_tarray(&mut mem, BASE, VT + VT_BASE_OFFSET_PER_MIP, BASE_OFF, 1);
        put_tarray(&mut mem, BASE, VT + VT_TILE_DATA_OFFSET_PER_LAYER, LAYER_OFF, 1);
        put_tarray(&mut mem, BASE, VT + VT_TILE_OFFSET_DATA, TOD_ARR, 1);
        set(&mut mem, BASE, CHUNK_IDX, &0u32.to_le_bytes());
        set(&mut mem, BASE, BASE_OFF, &0u32.to_le_bytes());
        set(&mut mem, BASE, LAYER_OFF, &(tile_bytes as u32).to_le_bytes());
        put_tarray(&mut mem, BASE, TOD_ARR + VT_TILE_OFFSET_ADDRESSES, TOD_ADDRS, 1);
        put_tarray(&mut mem, BASE, TOD_ARR + VT_TILE_OFFSET_OFFSETS, TOD_OFFS, 1);
        set(&mut mem, BASE, TOD_ADDRS, &0u32.to_le_bytes());
        set(&mut mem, BASE, TOD_OFFS, &0u32.to_le_bytes());
        set(&mut mem, BASE, CHUNKS + 0x20, &VT_PAYLOAD.to_le_bytes());
        set(&mut mem, BASE, CHUNKS + 0x28, &(total_vt as u64).to_le_bytes()[..5]);
        set(
            &mut mem,
            BASE,
            CHUNKS + VT_CHUNK_SIZE_IN_BYTES,
            &(total_vt as u32).to_le_bytes(),
        );
        set(&mut mem, BASE, CHUNKS + VT_CHUNK_CODEC_TYPE, &[4u8]);
        for ty in 0..2u32 {
            for tx in 0..2u32 {
                let m = morton_encode_2d(tx, ty) as usize;
                let off = VT_PAYLOAD + (m * tile_bytes) as u64;
                set(&mut mem, BASE, off, &vec![0x55u8; tile_bytes]);
            }
        }

        // Normal 4x4 BC5 (flat upward normal: X=128, Y=128 -> nx≈0, ny≈0, nz≈1.0 -> B=255)
        set(&mut mem, BASE, PLAT_NRM + 0x0C, &[21u8]); // PF_BC5
        put_tarray(&mut mem, BASE, PLAT_NRM + 0x18, MIPS_NRM_PTRS, 1);
        set(&mut mem, BASE, MIPS_NRM_PTRS, &MIP_NRM.to_le_bytes());
        set(&mut mem, BASE, MIP_NRM + 0x20, &PIX_NRM.to_le_bytes());
        set(&mut mem, BASE, MIP_NRM + 0x28, &[16, 0, 0, 0, 0]);
        set(&mut mem, BASE, MIP_NRM + 0x48, &4u16.to_le_bytes());
        set(&mut mem, BASE, MIP_NRM + 0x4A, &4u16.to_le_bytes());
        let bc5_flat = [128u8, 128, 0, 0, 0, 0, 0, 0, 128, 128, 0, 0, 0, 0, 0, 0];
        set(&mut mem, BASE, PIX_NRM, &bc5_flat);

        // ORM 4x4 RGBA8: R=AO(230≈0.90), G=Roughness(115≈0.45), B=Metallic(204≈0.80)
        set(&mut mem, BASE, PLAT_ORM + 0x0C, &[37u8]); // PF_R8G8B8A8
        put_tarray(&mut mem, BASE, PLAT_ORM + 0x18, MIPS_ORM_PTRS, 1);
        set(&mut mem, BASE, MIPS_ORM_PTRS, &MIP_ORM.to_le_bytes());
        set(&mut mem, BASE, MIP_ORM + 0x20, &PIX_ORM.to_le_bytes());
        set(&mut mem, BASE, MIP_ORM + 0x28, &[64, 0, 0, 0, 0]);
        set(&mut mem, BASE, MIP_ORM + 0x48, &4u16.to_le_bytes());
        set(&mut mem, BASE, MIP_ORM + 0x4A, &4u16.to_le_bytes());
        let orm_px: Vec<u8> = [230u8, 115, 204, 255].repeat(16);
        set(&mut mem, BASE, PIX_ORM, &orm_px);

        let reader = CountingReader::new(BASE, &mem);
        let mut cache = PbrChannelCache::new();
        let info = cache
            .ensure_material(&reader, 0, MAT_MI)
            .expect("decode cold material")
            .clone();

        assert!(info.has_gpu_texture);
        assert!(info.albedo_is_vt);
        assert_eq!(info.albedo_dims, [256, 256]);
        assert!(info.is_foliage);
        assert_eq!(info.shading_model, ShadingModelKind::TwoSidedFoliage);
        assert!((info.opacity_mask_clip - 0.42).abs() < 1e-4);
        assert!(info.has_normal_texture);
        assert!(info.has_orm_texture);
        assert!((info.ao - 230.0 / 255.0).abs() < 0.02);
        assert!((info.roughness - 115.0 / 255.0).abs() < 0.02);
        assert!((info.metallic - 204.0 / 255.0).abs() < 0.02);

        // Verify unpacked BC5 normal payload is cached with reconstructed Z=255
        let alb_ptr_before = cache.get_albedo(TEX_ALB).unwrap().bytes.as_ptr();
        let nrm_ptr_before = cache.get_normal(TEX_NRM).unwrap().rgba8.as_ptr();
        let orm_ptr_before = cache.get_orm(TEX_ORM).unwrap().rgba8.as_ptr();
        assert_eq!(&cache.get_normal(TEX_NRM).unwrap().rgba8[0..4], &[128, 128, 255, 255]);

        // Verify Track B MaterialPbrBinding & Track 6 UniversalMaterialGpu slot
        let binding = cache.get_binding(MAT_MI).expect("pbr binding");
        assert_eq!(binding.albedo_key, TEX_ALB);
        assert_eq!(binding.normal_key, TEX_NRM);
        assert_eq!(binding.orm_key, TEX_ORM);
        assert!(binding.has_normal && binding.has_orm && binding.has_gpu_albedo);
        let mat_slot = cache.get_material_slot(MAT_MI).expect("universal slot");
        assert!(mat_slot.0 >= 1, "slot 0 is reserved for neutral sentinel");
        let gpu_desc = cache.get_gpu_descriptor(MAT_MI).expect("universal gpu desc");
        let gpu_flags = gpu_desc.feature_flags();
        assert!(gpu_flags.contains(MaterialFeatureFlags::HAS_ALBEDO_TEX));
        assert!(gpu_flags.contains(MaterialFeatureFlags::HAS_NORMAL_TEX));
        assert!(gpu_flags.contains(MaterialFeatureFlags::HAS_ORM_TEX));
        assert!(gpu_flags.contains(MaterialFeatureFlags::TWO_SIDED_FOLIAGE));
        assert_eq!(
            cache.material_table().to_gpu_bytes().len(),
            cache.material_table().len() * UniversalMaterialGpu::SIZE_BYTES
        );

        // Steady-state lookup proof: 1,000 consecutive lookups perform ZERO memory reads & ZERO buffer reallocations!
        let reads_after_cold = reader.reads.get();
        assert!(reads_after_cold > 0);
        for _ in 0..1_000 {
            let steady = cache.ensure_material(&reader, 0, MAT_MI).unwrap();
            assert_eq!(steady.albedo_texture_ptr, TEX_ALB);
            let b = cache.get_binding(MAT_MI).unwrap();
            assert_eq!(b.normal_key, TEX_NRM);
        }
        assert_eq!(
            reader.reads.get(),
            reads_after_cold,
            "steady-state cache lookups must perform ZERO memory re-reads"
        );
        assert_eq!(cache.get_albedo(TEX_ALB).unwrap().bytes.as_ptr(), alb_ptr_before);
        assert_eq!(cache.get_normal(TEX_NRM).unwrap().rgba8.as_ptr(), nrm_ptr_before);
        assert_eq!(cache.get_orm(TEX_ORM).unwrap().rgba8.as_ptr(), orm_ptr_before);
        assert_eq!(cache.stats().material_hits, 1_000);
        assert_eq!(cache.stats().vt_decoded, 1);

        // Clear evicts all channels cleanly
        cache.clear();
        assert_eq!(cache.stats(), PbrCacheStats::default());
    }

    #[test]
    fn pbr_channel_cache_auto_extracts_multilayer_vt_normal_layer() {
        // 2-layer VT (Layer 0 = BC1 albedo, Layer 1 = BC5 normal) bound ONLY as albedo on MI ->
        // PbrChannelCache automatically extracts Layer 1 BC5 normal without separate normal param!
        const BASE: u64 = 0x30_0000;
        const MAT_MI: u64 = BASE;
        const MAT_BASE: u64 = BASE + 0x400;
        const TEX_VT: u64 = BASE + 0x800;
        const PLAT_VT: u64 = BASE + 0x1000;
        const VT: u64 = BASE + 0x1200;
        const CHUNKS: u64 = BASE + 0x1400;
        const CHUNK_IDX: u64 = BASE + 0x1500;
        const BASE_OFF: u64 = BASE + 0x1520;
        const LAYER_OFF: u64 = BASE + 0x1540;
        const TOD_ARR: u64 = BASE + 0x1580;
        const TOD_ADDRS: u64 = BASE + 0x1600;
        const TOD_OFFS: u64 = BASE + 0x1620;
        const TEX_PARAMS: u64 = BASE + 0x1700;
        const PAYLOAD: u64 = BASE + 0x2000;

        let l0_bytes = 6 * 6 * 8; // 24x24 padded BC1
        let l1_bytes = 6 * 6 * 16; // 24x24 padded BC5
        let stride = l0_bytes + l1_bytes;
        let mut mem = vec![0u8; 0x2000 + stride + 0x200];

        set(&mut mem, BASE, MAT_MI + MAT_INSTANCE_PARENT, &MAT_BASE.to_le_bytes());
        put_tarray(&mut mem, BASE, MAT_MI + MAT_INSTANCE_TEXTURE_PARAMS, TEX_PARAMS, 1);
        set(&mut mem, BASE, TEX_PARAMS + 0x10, &TEX_VT.to_le_bytes());
        set(&mut mem, BASE, TEX_VT + 0x100, &[0u8]);
        set(&mut mem, BASE, TEX_VT + 0x10E, &[1u8]);
        set(&mut mem, BASE, TEX_VT + 0x160, &PLAT_VT.to_le_bytes());
        set(&mut mem, BASE, PLAT_VT + 0x28, &VT.to_le_bytes());
        set(&mut mem, BASE, VT + VT_NUM_LAYERS, &2u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_NUM_MIPS, &1u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_WIDTH, &16u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_HEIGHT, &16u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_TILE_SIZE, &16u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_TILE_BORDER_SIZE, &4u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_LAYER_TYPES, &[5u8, 21u8]); // BC1 + BC5
        put_tarray(&mut mem, BASE, VT + VT_CHUNKS, CHUNKS, 1);
        put_tarray(&mut mem, BASE, VT + VT_CHUNK_INDEX_PER_MIP, CHUNK_IDX, 1);
        put_tarray(&mut mem, BASE, VT + VT_BASE_OFFSET_PER_MIP, BASE_OFF, 1);
        put_tarray(&mut mem, BASE, VT + VT_TILE_DATA_OFFSET_PER_LAYER, LAYER_OFF, 2);
        put_tarray(&mut mem, BASE, VT + VT_TILE_OFFSET_DATA, TOD_ARR, 1);
        set(&mut mem, BASE, CHUNK_IDX, &0u32.to_le_bytes());
        set(&mut mem, BASE, BASE_OFF, &0u32.to_le_bytes());
        set(&mut mem, BASE, LAYER_OFF, &(l0_bytes as u32).to_le_bytes());
        set(&mut mem, BASE, LAYER_OFF + 4, &(stride as u32).to_le_bytes());
        put_tarray(&mut mem, BASE, TOD_ARR + VT_TILE_OFFSET_ADDRESSES, TOD_ADDRS, 1);
        put_tarray(&mut mem, BASE, TOD_ARR + VT_TILE_OFFSET_OFFSETS, TOD_OFFS, 1);
        set(&mut mem, BASE, TOD_ADDRS, &0u32.to_le_bytes());
        set(&mut mem, BASE, TOD_OFFS, &0u32.to_le_bytes());
        set(&mut mem, BASE, CHUNKS + 0x20, &PAYLOAD.to_le_bytes());
        set(&mut mem, BASE, CHUNKS + 0x28, &(stride as u64).to_le_bytes()[..5]);
        set(
            &mut mem,
            BASE,
            CHUNKS + VT_CHUNK_SIZE_IN_BYTES,
            &(stride as u32).to_le_bytes(),
        );
        set(&mut mem, BASE, CHUNKS + VT_CHUNK_CODEC_TYPE, &[4u8, 4u8]);

        let tilted_bc5 = [192u8, 192, 0, 0, 0, 0, 0, 0, 128, 128, 0, 0, 0, 0, 0, 0];
        for b in 0..36usize {
            set(&mut mem, BASE, PAYLOAD + (l0_bytes + b * 16) as u64, &tilted_bc5);
        }

        let reader = SliceMemory::new(BASE, &mem);
        let mut cache = PbrChannelCache::new();
        let info = cache.ensure_material(&reader, 0, MAT_MI).unwrap();
        assert!(info.has_gpu_texture);
        assert!(info.has_normal_texture);
        assert_eq!(info.normal_vt_layer, Some(1));
        let nrm = cache.get_normal(TEX_VT).expect("decoded VT layer 1 normal");
        assert_eq!((nrm.width, nrm.height), (16, 16));
        assert!(nrm.is_vt);
        assert_eq!(nrm.rgba8[0], 192);
        assert_eq!(nrm.rgba8[1], 128);
        assert!(nrm.rgba8[2] > 200 && nrm.rgba8[2] < 255); // tilted Z < 1.0!
    }

    #[test]
    fn trees_r_foliage_tint_and_subsurface_produce_warm_sunlit_lime_green() {
        let meta = make_meta(true);
        let ident = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]];
        let mat = CachedMaterialInfo {
            blend_mode: BlendModeKind::Masked,
            two_sided: true,
            opacity_mask_clip: 0.38,
            base_color: Some([0.85, 1.25, 0.42, 1.0]),
            albedo_texture_ptr: 0xABCD,
            has_gpu_texture: true,
            skip_material: false,
            is_foliage: true,
            is_obelisk: false,
            shading_model: ShadingModelKind::TwoSidedFoliage,
            normal_texture_ptr: 0xBCDE,
            normal_vt_layer: None,
            orm_texture_ptr: 0,
            orm_vt_layer: None,
            orm_layout: OrmChannelLayout::Orm,
            emissive_texture_ptr: 0,
            subsurface_texture_ptr: 0,
            has_normal_texture: true,
            has_orm_texture: false,
            has_emissive_texture: false,
            albedo_dims: [1024, 1024],
            albedo_is_vt: true,
            color_tint: None,
            foliage_tint: Some([0.85, 1.25, 0.42, 1.0]),
            subsurface_color: Some([0.65, 0.95, 0.20, 1.0]),
            emissive_color: None,
            roughness: 0.56,
            metallic: 0.0,
            ao: 1.0,
            subsurface: 0.72,
            emissive_intensity: 0.0,
            normal_strength: 1.0,
            universal_slot: 1,
            universal_flags: 0,
            orm_swizzle: OrmChannelSwizzle::Orm,
            gpu_material_bind_key: 0,
        };
        let (inst, alpha_masked, two_sided, tex_key) = build_instance_shading(ident, &meta, Some(&mat), true);
        assert!(alpha_masked);
        assert!(two_sided);
        assert_eq!(tex_key, 0xABCD);
        assert!(
            inst.tint[1] > 1.15,
            "green channel should be sunlit lime: {:?}",
            inst.tint
        );
        assert!(
            inst.tint[0] > inst.tint[2] * 1.5,
            "warm yellow-green > blue: {:?}",
            inst.tint
        );
        assert!((inst.tint[3] - 0.38).abs() < 1e-5);
        assert!((inst.material_params[0] - 0.56).abs() < 1e-5);
        assert!((inst.material_params[2] - 0.72).abs() < 1e-5);

        // Untextured foliage fallback should also be warm sunlit lime-green (not dark olive)
        let (fallback, _, _, _) = build_instance_shading(ident, &meta, None, true);
        assert!(fallback.tint[1] >= 0.40 && fallback.tint[0] > fallback.tint[2] * 2.0);
    }

    /// Stage 3H.4 regression: palm trunks rendered bright green because
    /// (a) `MI_cut_surface_FoliageInteraction` was rejected as solid wood by
    /// its "foliage" substring, (b) Masked/TwoSidedFoliage forced bark to
    /// foliage, and (c) `build_instance_shading` OR-ed the mesh's
    /// `is_foliage_name` over the bark material's own classification.
    #[test]
    fn palm_bark_and_cut_surface_never_classify_as_foliage_even_on_foliage_meshes() {
        // (a) FoliageInteraction is dino-walk bend on wood, not leaves.
        assert!(is_solid_wood_material_name("mi_cut_surface_foliageinteraction"));
        assert!(is_solid_wood_material_name("mi_cut_surface_foliage_interaction"));
        assert!(is_solid_wood_material_name("mi_bigpalm_bark"));
        assert!(!is_solid_wood_material_name("mi_bigpalm_leaves"));

        // (b) Solid wood stays non-foliage even when Masked + TwoSidedFoliage.
        for name in [
            "MI_cut_surface_FoliageInteraction",
            "MI_BigPalm_cut_surface",
            "MI_BigPalm_Bark",
        ] {
            let mut resolved = ResolvedMaterialPbr::default();
            resolved.base.material_name = name.into();
            resolved.base.blend_mode = BlendModeKind::Masked;
            resolved.shading_model = ShadingModelKind::TwoSidedFoliage;
            let (_, is_foliage, _) = classify_material_flags(&resolved);
            assert!(!is_foliage, "{name} is solid wood, not foliage");
        }
        // Real leaves still classify as foliage.
        let mut leaves = ResolvedMaterialPbr::default();
        leaves.base.material_name = "MI_BigPalm_Leaves".into();
        leaves.base.blend_mode = BlendModeKind::Masked;
        leaves.shading_model = ShadingModelKind::TwoSidedFoliage;
        let (_, is_foliage_leaves, _) = classify_material_flags(&leaves);
        assert!(is_foliage_leaves);

        // (c) The resolved material wins over the mesh's foliage name.
        let mut meta = make_meta(true);
        meta.mesh_name = "BigPalm_SM".into();
        assert!(meta.is_foliage_name);
        let ident = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]];
        let bark = CachedMaterialInfo {
            blend_mode: BlendModeKind::Opaque,
            two_sided: false,
            opacity_mask_clip: 0.333,
            base_color: None,
            albedo_texture_ptr: 0,
            has_gpu_texture: false,
            skip_material: false,
            is_foliage: false,
            is_obelisk: false,
            shading_model: ShadingModelKind::DefaultLit,
            normal_texture_ptr: 0,
            normal_vt_layer: None,
            orm_texture_ptr: 0,
            orm_vt_layer: None,
            orm_layout: OrmChannelLayout::Orm,
            emissive_texture_ptr: 0,
            subsurface_texture_ptr: 0,
            has_normal_texture: false,
            has_orm_texture: false,
            has_emissive_texture: false,
            albedo_dims: [0, 0],
            albedo_is_vt: false,
            color_tint: None,
            foliage_tint: None,
            subsurface_color: None,
            emissive_color: None,
            roughness: 0.84,
            metallic: 0.0,
            ao: 1.0,
            subsurface: 0.0,
            emissive_intensity: 0.0,
            normal_strength: 1.0,
            universal_slot: 0,
            universal_flags: 0,
            orm_swizzle: OrmChannelSwizzle::Orm,
            gpu_material_bind_key: 0,
        };
        let (bark_inst, _, bark_two_sided, _) = build_instance_shading(ident, &meta, Some(&bark), true);
        assert!(!bark_two_sided, "bark on BigPalm_SM must not become two-sided foliage");
        assert_eq!(
            bark_inst.material_params[2], 0.0,
            "bark must not get foliage subsurface"
        );
        assert!(
            bark_inst.tint[1] < bark_inst.tint[0],
            "bark tint must be brown, not foliage lime-green: {:?}",
            bark_inst.tint
        );

        // Leaves on the same mesh still shade as foliage.
        let mut leaf_mat = bark.clone();
        leaf_mat.is_foliage = true;
        leaf_mat.subsurface = 0.62;
        let (leaf_inst, _, leaf_two_sided, _) = build_instance_shading(ident, &meta, Some(&leaf_mat), true);
        assert!(leaf_two_sided, "leaves on BigPalm_SM must stay two-sided foliage");
        assert_eq!(leaf_inst.material_params[2], 0.62);

        // No material at all: the mesh-name fallback still applies.
        let (fallback, _, fallback_two_sided, _) = build_instance_shading(ident, &meta, None, true);
        assert!(fallback_two_sided);
        assert!(
            fallback.tint[1] >= 0.40,
            "foliage-name fallback tint: {:?}",
            fallback.tint
        );
    }

    /// Stage 3J.1 regression: 1P character hands/skin/dinos are `Masked`
    /// (and sometimes borrow `TwoSidedFoliage`), but must never classify as
    /// foliage; real masked leaves still must.
    #[test]
    fn character_skin_masked_and_subsurface_never_classify_as_foliage() {
        assert!(is_character_or_skin_material_name(
            "mid_human_female_fpv_colorized_basemic"
        ));
        assert!(is_character_or_skin_material_name("female_underwear_mic"));
        assert!(is_character_or_skin_material_name("female_implant_mic"));
        assert!(is_character_or_skin_material_name(
            "mi_eyerefractive_femalehuman_customization"
        ));
        assert!(!is_character_or_skin_material_name("mi_bigpalm_leaves"));
        assert!(!is_character_or_skin_material_name("mi_eyebright_leaves"));

        for (name, shading_model) in [
            ("MID_Human_Female_FPV_Colorized_BASEMIC", ShadingModelKind::Subsurface),
            ("Human_Female_FPV_Colorized_BASEMIC", ShadingModelKind::Subsurface),
            ("MI_Human_Female_FacialCustomization", ShadingModelKind::Subsurface),
            (
                "MI_EyeRefractive_FemaleHuman_Customization",
                ShadingModelKind::DefaultLit,
            ),
            // UE shading model came through as TwoSidedFoliage; the character
            // name must still force non-foliage.
            ("Female_Underwear_MIC", ShadingModelKind::TwoSidedFoliage),
            ("Female_implant_MIC", ShadingModelKind::TwoSidedFoliage),
            ("Female_implant_MIC", ShadingModelKind::Subsurface),
        ] {
            let mut resolved = ResolvedMaterialPbr::default();
            resolved.base.material_name = name.into();
            resolved.base.blend_mode = BlendModeKind::Masked;
            resolved.shading_model = shading_model;
            let (_, is_foliage, _) = classify_material_flags(&resolved);
            assert!(!is_foliage, "{name} ({shading_model:?}) is character/skin, not foliage");
        }

        // `Subsurface` shading alone (character skin SSS, not leaf SSS) blocks
        // the Masked -> foliage promotion even without a character keyword.
        let mut subsurface_only = ResolvedMaterialPbr::default();
        subsurface_only.base.material_name = "MI_GenericSurface_01".into();
        subsurface_only.base.blend_mode = BlendModeKind::Masked;
        subsurface_only.shading_model = ShadingModelKind::Subsurface;
        let (_, is_foliage_subsurface, _) = classify_material_flags(&subsurface_only);
        assert!(!is_foliage_subsurface);

        // Real masked leaves still classify as foliage.
        for name in ["MI_BigPalm_Leaves", "MI_Jungle_Fern"] {
            let mut leaves = ResolvedMaterialPbr::default();
            leaves.base.material_name = name.into();
            leaves.base.blend_mode = BlendModeKind::Masked;
            leaves.shading_model = ShadingModelKind::DefaultLit;
            let (_, is_foliage_leaves, _) = classify_material_flags(&leaves);
            assert!(is_foliage_leaves, "{name} masked leaves must stay foliage");
        }
        let mut palm = ResolvedMaterialPbr::default();
        palm.base.material_name = "MI_BigPalm_Leaves".into();
        palm.base.blend_mode = BlendModeKind::Masked;
        palm.shading_model = ShadingModelKind::TwoSidedFoliage;
        let (_, is_foliage_palm, _) = classify_material_flags(&palm);
        assert!(is_foliage_palm);
    }

    /// Stage 3J.1: coastal `UnderWaterRock_01` boulders match the warm Island
    /// rock calibration (neutral-grey albedo gets the warm sandstone tint),
    /// while snow/coral exclusions still reject.
    #[test]
    fn underwater_and_coastal_rocks_match_warm_island_rock_and_calibrate() {
        assert!(is_warm_island_rock_material("UnderWaterRock_01", "", &[]));
        assert!(is_warm_island_rock_material(
            "MI_UnderWaterRock_01",
            "T_Rock_01_Albedo",
            &[]
        ));
        assert!(is_warm_island_rock_material("MI_CoastalRock_01", "", &[]));
        assert!(is_warm_island_rock_material("MI_Rock_01", "", &[]));
        assert!(!is_warm_island_rock_material("MI_UnderWaterCoralRock", "", &[]));
        assert!(!is_warm_island_rock_material("MI_Snow_Rocks", "T_Rock_01_Albedo", &[]));

        let mut rock = ResolvedMaterialPbr::default();
        rock.base.material_name = "UnderWaterRock_01".into();
        let neutral_grey = AlbedoMipSummary {
            mean_rgb: [0.58, 0.57, 0.56],
            mean_alpha: 1.0,
            saturation: 0.03,
            luma_stddev: 0.11,
        };
        assert!(maybe_calibrate_neutral_rock_tint(
            &mut rock,
            &RecoveredMaterialExtras::default(),
            false,
            false,
            Some(neutral_grey),
        ));
        assert_eq!(rock.color_tint, Some(WARM_ISLAND_SANDSTONE_TINT));
    }

    #[test]
    fn translate_resolved_material_routes_ord_triplanar_emissive_and_vt_key_namespaces() {
        // 1. Collision-free GPU texture keys even on same multi-layer VT pointer!
        const VT_PTR: u64 = 0x0000_0234_5678_9000;
        let k_alb = VT_PTR;
        let k_nrm_l1 = channel_tex_key(VT_PTR, NORMAL_TEX_KEY_BIT, 1);
        let k_orm_l2 = channel_tex_key(VT_PTR, ORM_TEX_KEY_BIT, 2);
        let k_emi = channel_tex_key(VT_PTR, EMISSIVE_TEX_KEY_BIT, 0);
        let k_mat = material_bind_key(VT_PTR);
        let keys = [k_alb, k_nrm_l1, k_orm_l2, k_emi, k_mat];
        let unique: HashSet<u64> = keys.into_iter().collect();
        assert_eq!(unique.len(), 5, "all channel/material GPU keys must be distinct");

        // 2. World-aligned cliff rock with Megascans ORD layout -> TRIPLANAR + Ord swizzle
        let mut cliff = ResolvedMaterialPbr::default();
        cliff.base.material_name = "MI_WorldAligned_CliffRock_01".into();
        cliff.base.texture_name = "T_CliffRock_D".into();
        cliff.base.albedo_texture_ptr = 0x1111;
        cliff.normal_texture_ptr = 0x2222;
        cliff.normal_texture_name = "T_CliffRock_N".into();
        cliff.orm_texture_ptr = 0x3333;
        cliff.orm_texture_name = "T_CliffRock_ORD".into();
        cliff.orm_layout = OrmChannelLayout::Ord;
        let tr_cliff = translate_resolved_material(
            0xAAAA,
            &cliff,
            false,
            false,
            &RecoveredMaterialExtras::default(),
            &MaterialBridgeChannels {
                albedo_dims: [1024, 1024],
                albedo_format: Some(PixelFormatKind::Bc7),
                albedo_is_vt: true,
                albedo_vt_layers: vec![PixelFormatKind::Bc7],
                has_albedo: true,
                normal_ptr: 0x2222,
                normal_vt_layer: None,
                normal_dims: [1024, 1024],
                normal_format: Some(PixelFormatKind::Bc5),
                has_normal: true,
                orm_ptr: 0x3333,
                orm_vt_layer: None,
                orm_dims: [1024, 1024],
                orm_format: Some(PixelFormatKind::Bc1),
                has_orm: true,
                orm_summary: Some(OrmChannelSummary {
                    mean_ao: 0.85,
                    mean_roughness: 0.78,
                    mean_metallic: 0.0,
                }),
                emissive_dims: [0, 0],
                emissive_format: None,
                has_emissive: false,
                emissive_color: None,
            },
        );
        assert!(tr_cliff
            .feature_flags
            .contains(MaterialFeatureFlags::TRIPLANAR_WORLD_ALIGNED));
        assert!(tr_cliff.feature_flags.contains(MaterialFeatureFlags::HAS_NORMAL_TEX));
        assert!(tr_cliff.feature_flags.contains(MaterialFeatureFlags::HAS_ORM_TEX));
        assert_eq!(tr_cliff.orm_swizzle, OrmChannelSwizzle::Ord);
        assert_eq!(tr_cliff.gpu.orm_swizzle(), OrmChannelSwizzle::Ord);
        assert!(tr_cliff.gpu.all_scalars_finite());

        // 3. Emissive Obelisk / Workshop mod glowing rune material
        let mut tek = ResolvedMaterialPbr::default();
        tek.base.material_name = "MI_Obelisk_TekRunes".into();
        tek.emissive_texture_ptr = 0x4444;
        tek.emissive_texture_name = "T_Obelisk_Glow_E".into();
        tek.emissive_color = Some([0.2, 0.8, 1.0, 1.0]);
        tek.emissive_intensity = Some(6.0);
        let tr_tek = translate_resolved_material(
            0xBBBB,
            &tek,
            false,
            true,
            &RecoveredMaterialExtras::default(),
            &MaterialBridgeChannels {
                albedo_dims: [0, 0],
                albedo_format: None,
                albedo_is_vt: false,
                albedo_vt_layers: Vec::new(),
                has_albedo: false,
                normal_ptr: 0,
                normal_vt_layer: None,
                normal_dims: [0, 0],
                normal_format: None,
                has_normal: false,
                orm_ptr: 0,
                orm_vt_layer: None,
                orm_dims: [0, 0],
                orm_format: None,
                has_orm: false,
                orm_summary: None,
                emissive_dims: [1024, 1024],
                emissive_format: Some(PixelFormatKind::Rgba8),
                has_emissive: true,
                emissive_color: Some([0.2, 0.8, 1.0, 1.0]),
            },
        );
        assert!(tr_tek.feature_flags.contains(MaterialFeatureFlags::HAS_EMISSIVE_TEX));
        assert!(!tr_tek.feature_flags.contains(MaterialFeatureFlags::HAS_ALBEDO_TEX));
        assert!((tr_tek.gpu.emissive_color_intensity[3] - 6.0).abs() < 1e-4);
        assert!((tr_tek.gpu.pbr_scalars[1] - 0.75).abs() < 1e-4);

        // 4. Table builder deduplication + sentinel slot 0
        let mut table = new_material_table_with_sentinel();
        let s1 = table.insert(0xAAAA, tr_cliff.gpu);
        let s2 = table.insert(0xBBBB, tr_tek.gpu);
        let s1_dup = table.insert(0xCCCC, tr_cliff.gpu);
        assert_eq!(s1.0, 1);
        assert_eq!(s2.0, 2);
        assert_eq!(s1_dup, s1);
        assert_eq!(table.len(), 3);
        assert_eq!(table.to_gpu_bytes().len(), 3 * 144);
    }

    fn build_synthetic_iostore(
        entries: &[(ark_ue_bridge::live_mesh::iostore_bulk::IoChunkId, Vec<u8>)],
    ) -> IoStoreBulkReader {
        use ark_ue_bridge::live_mesh::iostore_bulk::{format as iofmt, CompressedBlockEntry, OffsetAndLength};

        let block_size = iofmt::DEFAULT_COMPRESSION_BLOCK_SIZE;
        let mut ucas = Vec::new();
        let mut blocks = Vec::new();
        let mut ols = Vec::new();
        let mut logical_offset = 0u64;

        for (_, payload) in entries {
            ols.push(OffsetAndLength {
                offset: logical_offset,
                length: payload.len() as u64,
            });
            let mut pos = 0usize;
            while pos < payload.len() {
                let take = (payload.len() - pos).min(block_size as usize);
                blocks.push(CompressedBlockEntry {
                    offset: ucas.len() as u64,
                    compressed_size: take as u32,
                    uncompressed_size: take as u32,
                    compression_method_index: 0,
                });
                ucas.extend_from_slice(&payload[pos..pos + take]);
                pos += take;
            }
            // Pad logical stream to compression_block_size boundary between chunks
            let rem = payload.len() % (block_size as usize);
            let padded_len = if rem == 0 {
                payload.len()
            } else {
                payload.len() + (block_size as usize - rem)
            };
            logical_offset += padded_len as u64;
        }

        let mut utoc = vec![0u8; iofmt::UTOC_HEADER_SIZE];
        utoc[0..16].copy_from_slice(&iofmt::UTOC_MAGIC);
        utoc[0x10] = iofmt::UTOC_VERSION_V8;
        utoc[0x14..0x18].copy_from_slice(&(iofmt::UTOC_HEADER_SIZE as u32).to_le_bytes());
        utoc[0x18..0x1C].copy_from_slice(&(entries.len() as u32).to_le_bytes());
        utoc[0x1C..0x20].copy_from_slice(&(blocks.len() as u32).to_le_bytes());
        utoc[0x20..0x24].copy_from_slice(&(iofmt::COMPRESSED_BLOCK_ENTRY_SIZE as u32).to_le_bytes());
        utoc[0x28..0x2C].copy_from_slice(&(iofmt::COMPRESSION_METHOD_NAME_LEN as u32).to_le_bytes());
        utoc[0x2C..0x30].copy_from_slice(&block_size.to_le_bytes());
        utoc[0x34..0x38].copy_from_slice(&1u32.to_le_bytes());
        utoc[0x58..0x60].copy_from_slice(&u64::MAX.to_le_bytes());

        for (cid, _) in entries {
            utoc.extend_from_slice(&cid.raw);
        }
        for ol in &ols {
            utoc.extend_from_slice(&ol.encode());
        }
        for blk in &blocks {
            utoc.extend_from_slice(&blk.encode());
        }

        let mut iostore = IoStoreBulkReader::default();
        iostore
            .mount_memory_container("tex_iostore_test", &utoc, ucas)
            .expect("mount synthetic tex container");
        iostore
    }

    #[test]
    fn iostore_vt_and_bc7_mip_fallback_decodes_512px_when_cpu_ptr_is_null() {
        use ark_ue_bridge::live_mesh::iostore_bulk::{format as iofmt, IoChunkId, IoChunkType};

        // Synthesize a material with:
        // - Albedo: non-VT BC7 512x512 (like T_Rock_01_Albedo) with BulkData.Data == 0 -> IoStore!
        // - Normal: GPU-only 512x512 BC5 Virtual Texture with Chunk.BulkData.Data == 0 -> IoStore!
        // - ORM: non-VT BC3 512x512 with BulkData.Data == 0 -> IoStore!
        const BASE: u64 = 0x80_0000;
        const MAT_MI: u64 = BASE;
        const MAT_BASE: u64 = BASE + 0x400;
        const TEX_ALB: u64 = BASE + 0x800;
        const TEX_NRM: u64 = BASE + 0xA00;
        const TEX_ORM: u64 = BASE + 0xC00;
        const PLAT_ALB: u64 = BASE + 0x1000;
        const PLAT_NRM: u64 = BASE + 0x1100;
        const PLAT_ORM: u64 = BASE + 0x1200;
        const MIPS_ALB_PTRS: u64 = BASE + 0x1300;
        const MIP_ALB: u64 = BASE + 0x1340;
        const MIPS_ORM_PTRS: u64 = BASE + 0x1400;
        const MIP_ORM: u64 = BASE + 0x1440;
        const VT: u64 = BASE + 0x1600;
        const CHUNKS: u64 = BASE + 0x1800;
        const CHUNK_IDX: u64 = BASE + 0x1900;
        const BASE_OFF: u64 = BASE + 0x1920;
        const LAYER_OFF: u64 = BASE + 0x1940;
        const TOD_ARR: u64 = BASE + 0x1980;
        const TOD_ADDRS: u64 = BASE + 0x1A00;
        const TOD_OFFS: u64 = BASE + 0x1A20;
        const TEX_PARAMS: u64 = BASE + 0x1B00;

        let mut mem = vec![0u8; 0x3000];

        // 1. Non-VT 512x512 BC7 Albedo payload (128*128*16 = 262,144 bytes) in IoStore
        let cid_alb = IoChunkId::new(0xA1B2_0001, 0, IoChunkType::BulkData);
        // Valid BC7 mode 6 solid block (16 bytes): mode bit 6 (0x40), solid warm rock color
        let mut bc7_block = [0u8; 16];
        bc7_block[0] = 0x40;
        bc7_block[1] = 0xAA;
        bc7_block[2] = 0x88;
        bc7_block[3] = 0x66;
        let alb_bytes: Vec<u8> = bc7_block.repeat(128 * 128);

        // 2. GPU-only 512x512 BC5 Normal VT (4x4 Morton tiles, tile_size=128, border=4 -> 136x136 = 34x34*16 = 18,496 B/tile)
        let cid_nrm = IoChunkId::new(0xA1B2_0002, 0, IoChunkType::BulkData);
        let tile_bytes: usize = 34 * 34 * 16;
        let total_vt_bytes = 16 * tile_bytes;
        let bc5_tilted = [160u8, 160, 0, 0, 0, 0, 0, 0, 128, 128, 0, 0, 0, 0, 0, 0];
        let mut vt_bytes = vec![0u8; total_vt_bytes];
        for ty in 0..4u32 {
            for tx in 0..4u32 {
                let m = morton_encode_2d(tx, ty) as usize;
                let off = m * tile_bytes;
                for b in 0..(34 * 34) {
                    vt_bytes[off + b * 16..off + (b + 1) * 16].copy_from_slice(&bc5_tilted);
                }
            }
        }

        // 3. Non-VT 512x512 BC3 ORM payload (128*128*16 = 262,144 bytes) in IoStore
        let cid_orm = IoChunkId::new(0xA1B2_0003, 0, IoChunkType::BulkData);
        // BC3 block: alpha0=255, alpha1=255, color0=RGB565(24,48,16), color1=same -> uniform AO/Roughness/Metallic
        let bc3_block: [u8; 16] = [
            255, 255, 0, 0, 0, 0, 0, 0, // alpha
            0x10, 0xC6, 0x10, 0xC6, 0, 0, 0, 0, // RGB565 uniform
        ];
        let orm_bytes: Vec<u8> = bc3_block.repeat(128 * 128);

        let mut iostore = build_synthetic_iostore(&[
            (cid_alb, alb_bytes.clone()),
            (cid_nrm, vt_bytes.clone()),
            (cid_orm, orm_bytes.clone()),
        ]);

        // Material Instance wiring
        set(&mut mem, BASE, MAT_MI + MAT_INSTANCE_PARENT, &MAT_BASE.to_le_bytes());
        put_tarray(&mut mem, BASE, MAT_MI + MAT_INSTANCE_TEXTURE_PARAMS, TEX_PARAMS, 3);
        set(&mut mem, BASE, TEX_PARAMS + 0x10, &TEX_ALB.to_le_bytes());
        set(&mut mem, BASE, TEX_PARAMS + 0x28 + 0x10, &TEX_NRM.to_le_bytes());
        set(&mut mem, BASE, TEX_PARAMS + 0x50 + 0x10, &TEX_ORM.to_le_bytes());

        // Albedo UTexture2D (non-VT BC7 512x512, BulkData.Data == 0!)
        set(&mut mem, BASE, TEX_ALB + 0x100, &[0u8]); // TC_Default
        set(&mut mem, BASE, TEX_ALB + 0x10E, &[1u8]); // SRGB=1
        set(&mut mem, BASE, TEX_ALB + 0x160, &PLAT_ALB.to_le_bytes());
        set(&mut mem, BASE, PLAT_ALB + 0x0C, &[39u8]); // PF_BC7
        put_tarray(&mut mem, BASE, PLAT_ALB + 0x18, MIPS_ALB_PTRS, 1);
        set(&mut mem, BASE, MIPS_ALB_PTRS, &MIP_ALB.to_le_bytes());
        // BulkData at +0x20: Data = 0 (evicted), Size, Offset = 0, Flags, ChunkId
        set(
            &mut mem,
            BASE,
            MIP_ALB + 0x28,
            &(alb_bytes.len() as u64).to_le_bytes()[..5],
        );
        set(&mut mem, BASE, MIP_ALB + 0x2D, &0u64.to_le_bytes()[..5]);
        set(
            &mut mem,
            BASE,
            MIP_ALB + 0x34,
            &iofmt::BULKDATA_PAYLOAD_IN_SEPARATE_FILE.to_le_bytes(),
        );
        set(&mut mem, BASE, MIP_ALB + 0x38, &cid_alb.raw);
        set(&mut mem, BASE, MIP_ALB + 0x48, &512u16.to_le_bytes());
        set(&mut mem, BASE, MIP_ALB + 0x4A, &512u16.to_le_bytes());

        // Normal UTexture2D (GPU-only VT 512x512 BC5, Chunk.BulkData.Data == 0!)
        set(&mut mem, BASE, TEX_NRM + 0x100, &[1u8]); // TC_Normalmap
        set(&mut mem, BASE, TEX_NRM + 0x10E, &[0u8]); // linear
        set(&mut mem, BASE, TEX_NRM + 0x160, &PLAT_NRM.to_le_bytes());
        set(&mut mem, BASE, PLAT_NRM + 0x28, &VT.to_le_bytes());
        set(&mut mem, BASE, VT + VT_NUM_LAYERS, &1u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_NUM_MIPS, &1u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_WIDTH, &512u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_HEIGHT, &512u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_TILE_SIZE, &128u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_TILE_BORDER_SIZE, &4u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_LAYER_TYPES, &[21u8]); // PF_BC5
        put_tarray(&mut mem, BASE, VT + VT_CHUNKS, CHUNKS, 1);
        put_tarray(&mut mem, BASE, VT + VT_CHUNK_INDEX_PER_MIP, CHUNK_IDX, 1);
        put_tarray(&mut mem, BASE, VT + VT_BASE_OFFSET_PER_MIP, BASE_OFF, 1);
        put_tarray(&mut mem, BASE, VT + VT_TILE_DATA_OFFSET_PER_LAYER, LAYER_OFF, 1);
        put_tarray(&mut mem, BASE, VT + VT_TILE_OFFSET_DATA, TOD_ARR, 1);
        set(&mut mem, BASE, CHUNK_IDX, &0u32.to_le_bytes());
        set(&mut mem, BASE, BASE_OFF, &0u32.to_le_bytes());
        set(&mut mem, BASE, LAYER_OFF, &(tile_bytes as u32).to_le_bytes());
        put_tarray(&mut mem, BASE, TOD_ARR + VT_TILE_OFFSET_ADDRESSES, TOD_ADDRS, 1);
        put_tarray(&mut mem, BASE, TOD_ARR + VT_TILE_OFFSET_OFFSETS, TOD_OFFS, 1);
        set(&mut mem, BASE, TOD_ADDRS, &0u32.to_le_bytes());
        set(&mut mem, BASE, TOD_OFFS, &0u32.to_le_bytes());
        // Chunk BulkData: Data == 0 (GPU-only!), IoStore ChunkId set
        set(
            &mut mem,
            BASE,
            CHUNKS + 0x28,
            &(total_vt_bytes as u64).to_le_bytes()[..5],
        );
        set(&mut mem, BASE, CHUNKS + 0x2D, &0u64.to_le_bytes()[..5]);
        set(
            &mut mem,
            BASE,
            CHUNKS + 0x34,
            &iofmt::BULKDATA_PAYLOAD_IN_SEPARATE_FILE.to_le_bytes(),
        );
        set(&mut mem, BASE, CHUNKS + 0x38, &cid_nrm.raw);
        set(
            &mut mem,
            BASE,
            CHUNKS + VT_CHUNK_SIZE_IN_BYTES,
            &(total_vt_bytes as u32).to_le_bytes(),
        );
        set(&mut mem, BASE, CHUNKS + VT_CHUNK_CODEC_TYPE, &[4u8]);

        // ORM UTexture2D (non-VT BC3 512x512, BulkData.Data == 0!)
        set(&mut mem, BASE, TEX_ORM + 0x100, &[2u8]); // TC_Masks
        set(&mut mem, BASE, TEX_ORM + 0x10E, &[0u8]); // linear
        set(&mut mem, BASE, TEX_ORM + 0x160, &PLAT_ORM.to_le_bytes());
        set(&mut mem, BASE, PLAT_ORM + 0x0C, &[7u8]); // PF_DXT5 (BC3)
        put_tarray(&mut mem, BASE, PLAT_ORM + 0x18, MIPS_ORM_PTRS, 1);
        set(&mut mem, BASE, MIPS_ORM_PTRS, &MIP_ORM.to_le_bytes());
        set(
            &mut mem,
            BASE,
            MIP_ORM + 0x28,
            &(orm_bytes.len() as u64).to_le_bytes()[..5],
        );
        set(&mut mem, BASE, MIP_ORM + 0x2D, &0u64.to_le_bytes()[..5]);
        set(
            &mut mem,
            BASE,
            MIP_ORM + 0x34,
            &iofmt::BULKDATA_PAYLOAD_IN_SEPARATE_FILE.to_le_bytes(),
        );
        set(&mut mem, BASE, MIP_ORM + 0x38, &cid_orm.raw);
        set(&mut mem, BASE, MIP_ORM + 0x48, &512u16.to_le_bytes());
        set(&mut mem, BASE, MIP_ORM + 0x4A, &512u16.to_le_bytes());

        let reader = SliceMemory::new(BASE, &mem);
        // Confirm RAM-only reads return None for all three textures!
        assert!(read_texture2d_mip_layer_ex(&reader, 0, TEX_ALB, 0, 1024).is_none());
        assert!(read_texture2d_mip_layer_ex(&reader, 0, TEX_NRM, 0, 1024).is_none());
        assert!(read_texture2d_mip_layer_ex(&reader, 0, TEX_ORM, 0, 1024).is_none());

        // Now resolve via PbrChannelCache + IoStore -> all 3 decode at 512x512!
        let mut cache = PbrChannelCache::new();
        let info = cache
            .ensure_material_with_iostore(&reader, 0, MAT_MI, &mut iostore)
            .expect("decode material via IoStore")
            .clone();

        assert!(info.has_gpu_texture);
        assert_eq!(info.albedo_dims, [512, 512]);
        assert!(info.has_normal_texture);
        assert!(info.has_orm_texture);

        let nrm = cache.get_normal(TEX_NRM).expect("512x512 VT BC5 normal");
        assert_eq!((nrm.width, nrm.height), (512, 512));
        assert!(nrm.is_vt);
        assert_eq!(nrm.rgba8[0], 160);
        assert_eq!(nrm.rgba8[1], 128);
        assert!(nrm.rgba8[2] > 200);

        let orm = cache.get_orm(TEX_ORM).expect("512x512 non-VT BC3 ORM");
        assert_eq!((orm.width, orm.height), (512, 512));
        assert_eq!(orm.rgba8.len(), 512 * 512 * 4);
    }

    #[test]
    fn mi_shared_rocks_and_bigpalm_recover_normal_orm_past_rvt_default_and_pivot_painter() {
        // Synthesize MI_Shared_Rocks -> Parent (MI_Rocks_Base):
        // - Child binds unreadable RVT placeholder (PlatformData == 0, SRGB == 0) AND Pivot Painter
        //   HDR float texture (EPixelFormat == 10 = PF_FloatRGBA, SRGB == 0) that previously
        //   hijacked normal_texture_ptr / orm_texture_ptr!
        // - Parent binds real BC5 Normal (TC_Normalmap) and BC1 ORM (TC_Masks) + NaniteOverrideMaterial.
        const BASE: u64 = 0x90_0000;
        const MI_CHILD: u64 = BASE;
        const MI_PARENT: u64 = BASE + 0x400;
        const MAT_BASE: u64 = BASE + 0x800;
        const TEX_RVT_BAD: u64 = BASE + 0xC00;
        const TEX_PIVOT_HDR: u64 = BASE + 0xE00;
        const TEX_ROCK_ALB: u64 = BASE + 0x1000;
        const TEX_ROCK_NRM: u64 = BASE + 0x1200;
        const TEX_ROCK_ORM: u64 = BASE + 0x1400;
        const PLAT_PIVOT: u64 = BASE + 0x1600;
        const PLAT_ALB: u64 = BASE + 0x1700;
        const PLAT_NRM: u64 = BASE + 0x1800;
        const PLAT_ORM: u64 = BASE + 0x1900;
        const MIPS_ALB_PTRS: u64 = BASE + 0x1A00;
        const MIP_ALB: u64 = BASE + 0x1A40;
        const MIPS_NRM_PTRS: u64 = BASE + 0x1B00;
        const MIP_NRM: u64 = BASE + 0x1B40;
        const MIPS_ORM_PTRS: u64 = BASE + 0x1C00;
        const MIP_ORM: u64 = BASE + 0x1C40;
        const CHILD_PARAMS: u64 = BASE + 0x1D00;
        const PARENT_PARAMS: u64 = BASE + 0x1E00;
        const PIX_ALB: u64 = BASE + 0x2000;
        const PIX_NRM: u64 = BASE + 0x2100;
        const PIX_ORM: u64 = BASE + 0x2200;

        let mut mem = vec![0u8; 0x3000];

        // Child MI_Shared_Rocks -> Parent MI_Rocks_Base -> Base MAT_BASE
        set(&mut mem, BASE, MI_CHILD + MAT_INSTANCE_PARENT, &MI_PARENT.to_le_bytes());
        set(&mut mem, BASE, MI_PARENT + MAT_INSTANCE_PARENT, &MAT_BASE.to_le_bytes());

        // Child params: Albedo + RVT placeholder (null PlatformData) + Pivot Painter HDR float (PF_FloatRGBA=10)
        put_tarray(&mut mem, BASE, MI_CHILD + MAT_INSTANCE_TEXTURE_PARAMS, CHILD_PARAMS, 3);
        set(&mut mem, BASE, CHILD_PARAMS + 0x10, &TEX_ROCK_ALB.to_le_bytes());
        set(&mut mem, BASE, CHILD_PARAMS + 0x28 + 0x10, &TEX_RVT_BAD.to_le_bytes());
        set(&mut mem, BASE, CHILD_PARAMS + 0x50 + 0x10, &TEX_PIVOT_HDR.to_le_bytes());

        // Parent params: real BC5 Normal + real RGBA8 ORM
        put_tarray(
            &mut mem,
            BASE,
            MI_PARENT + MAT_INSTANCE_TEXTURE_PARAMS,
            PARENT_PARAMS,
            2,
        );
        set(&mut mem, BASE, PARENT_PARAMS + 0x10, &TEX_ROCK_NRM.to_le_bytes());
        set(&mut mem, BASE, PARENT_PARAMS + 0x28 + 0x10, &TEX_ROCK_ORM.to_le_bytes());

        // TEX_RVT_BAD: linear TC_Normalmap placeholder with PlatformData == 0 (unreadable!)
        set(&mut mem, BASE, TEX_RVT_BAD + 0x100, &[1u8]);
        set(&mut mem, BASE, TEX_RVT_BAD + 0x10E, &[0u8]);
        set(&mut mem, BASE, TEX_RVT_BAD + 0x160, &0u64.to_le_bytes());

        // TEX_PIVOT_HDR: linear TC_Masks HDR float32/float16 PivotPos texture (EPixelFormat = 10 -> undecodable!)
        set(&mut mem, BASE, TEX_PIVOT_HDR + 0x100, &[2u8]);
        set(&mut mem, BASE, TEX_PIVOT_HDR + 0x10E, &[0u8]);
        set(&mut mem, BASE, TEX_PIVOT_HDR + 0x160, &PLAT_PIVOT.to_le_bytes());
        set(&mut mem, BASE, PLAT_PIVOT + 0x0C, &[10u8]); // PF_FloatRGBA

        // TEX_ROCK_ALB: 4x4 RGBA8 sRGB
        set(&mut mem, BASE, TEX_ROCK_ALB + 0x100, &[0u8]);
        set(&mut mem, BASE, TEX_ROCK_ALB + 0x10E, &[1u8]);
        set(&mut mem, BASE, TEX_ROCK_ALB + 0x160, &PLAT_ALB.to_le_bytes());
        set(&mut mem, BASE, PLAT_ALB + 0x0C, &[37u8]); // PF_R8G8B8A8
        put_tarray(&mut mem, BASE, PLAT_ALB + 0x18, MIPS_ALB_PTRS, 1);
        set(&mut mem, BASE, MIPS_ALB_PTRS, &MIP_ALB.to_le_bytes());
        set(&mut mem, BASE, MIP_ALB + 0x20, &PIX_ALB.to_le_bytes());
        set(&mut mem, BASE, MIP_ALB + 0x28, &[64, 0, 0, 0, 0]);
        set(&mut mem, BASE, MIP_ALB + 0x48, &4u16.to_le_bytes());
        set(&mut mem, BASE, MIP_ALB + 0x4A, &4u16.to_le_bytes());
        set(&mut mem, BASE, PIX_ALB, &[140u8, 128, 112, 255].repeat(16));

        // TEX_ROCK_NRM: 4x4 BC5 Normal on Parent
        set(&mut mem, BASE, TEX_ROCK_NRM + 0x100, &[1u8]); // TC_Normalmap
        set(&mut mem, BASE, TEX_ROCK_NRM + 0x10E, &[0u8]);
        set(&mut mem, BASE, TEX_ROCK_NRM + 0x160, &PLAT_NRM.to_le_bytes());
        set(&mut mem, BASE, PLAT_NRM + 0x0C, &[21u8]); // PF_BC5
        put_tarray(&mut mem, BASE, PLAT_NRM + 0x18, MIPS_NRM_PTRS, 1);
        set(&mut mem, BASE, MIPS_NRM_PTRS, &MIP_NRM.to_le_bytes());
        set(&mut mem, BASE, MIP_NRM + 0x20, &PIX_NRM.to_le_bytes());
        set(&mut mem, BASE, MIP_NRM + 0x28, &[16, 0, 0, 0, 0]);
        set(&mut mem, BASE, MIP_NRM + 0x48, &4u16.to_le_bytes());
        set(&mut mem, BASE, MIP_NRM + 0x4A, &4u16.to_le_bytes());
        set(
            &mut mem,
            BASE,
            PIX_NRM,
            &[128u8, 128, 0, 0, 0, 0, 0, 0, 128, 128, 0, 0, 0, 0, 0, 0],
        );

        // TEX_ROCK_ORM: 4x4 RGBA8 ORM on Parent
        set(&mut mem, BASE, TEX_ROCK_ORM + 0x100, &[2u8]); // TC_Masks
        set(&mut mem, BASE, TEX_ROCK_ORM + 0x10E, &[0u8]);
        set(&mut mem, BASE, TEX_ROCK_ORM + 0x160, &PLAT_ORM.to_le_bytes());
        set(&mut mem, BASE, PLAT_ORM + 0x0C, &[37u8]); // PF_R8G8B8A8
        put_tarray(&mut mem, BASE, PLAT_ORM + 0x18, MIPS_ORM_PTRS, 1);
        set(&mut mem, BASE, MIPS_ORM_PTRS, &MIP_ORM.to_le_bytes());
        set(&mut mem, BASE, MIP_ORM + 0x20, &PIX_ORM.to_le_bytes());
        set(&mut mem, BASE, MIP_ORM + 0x28, &[64, 0, 0, 0, 0]);
        set(&mut mem, BASE, MIP_ORM + 0x48, &4u16.to_le_bytes());
        set(&mut mem, BASE, MIP_ORM + 0x4A, &4u16.to_le_bytes());
        set(&mut mem, BASE, PIX_ORM, &[210u8, 196, 0, 255].repeat(16));

        let reader = SliceMemory::new(BASE, &mem);
        // Without recovery, resolve_material_pbr picks the child's unreadable RVT & PivotPos!
        let raw = resolve_material_pbr(&reader, 0, MI_CHILD);
        assert_eq!(raw.normal_texture_ptr, TEX_RVT_BAD);
        assert_eq!(raw.orm_texture_ptr, TEX_PIVOT_HDR);

        // With recovery in PbrChannelCache::ensure_material, placeholders are evicted and parent
        // Normal & ORM maps bind and decode cleanly!
        let mut cache = PbrChannelCache::new();
        let info = cache.ensure_material(&reader, 0, MI_CHILD).unwrap().clone();
        assert!(info.has_gpu_texture);
        assert_eq!(info.normal_texture_ptr, TEX_ROCK_NRM);
        assert!(info.has_normal_texture);
        assert_eq!(info.orm_texture_ptr, TEX_ROCK_ORM);
        assert!(info.has_orm_texture);
        let flags = cache.get_gpu_descriptor(MI_CHILD).unwrap().feature_flags();
        assert!(flags.contains(MaterialFeatureFlags::HAS_ALBEDO_TEX));
        assert!(flags.contains(MaterialFeatureFlags::HAS_NORMAL_TEX));
        assert!(flags.contains(MaterialFeatureFlags::HAS_ORM_TEX));

        // Verify placeholder classifier and wood/bark vs foliage classification:
        assert!(is_non_pbr_placeholder_texture("T_RVT_Default"));
        assert!(is_non_pbr_placeholder_texture(
            "BigPalm_SM_RGB_PivotPos_A_ParentIndexInt_UV2"
        ));
        assert!(is_non_pbr_placeholder_texture("BigPalm_SM_RGB_TipPos_A_Random0-1_UV2"));
        assert!(!is_non_pbr_placeholder_texture("T_Rock_01_Albedo"));
        assert!(!is_non_pbr_placeholder_texture("T_Rock_01_N"));

        let mut cut_surface = ResolvedMaterialPbr::default();
        cut_surface.base.material_name = "MI_BigPalm_cut_surface".into();
        let (_, is_foliage_cut, _) = classify_material_flags(&cut_surface);
        assert!(
            !is_foliage_cut,
            "MI_BigPalm_cut_surface is opaque wood, not TwoSidedFoliage"
        );

        let mut palm_leaves = ResolvedMaterialPbr::default();
        palm_leaves.base.material_name = "MI_BigPalm_Leaves".into();
        let (_, is_foliage_leaves, _) = classify_material_flags(&palm_leaves);
        assert!(is_foliage_leaves);

        // Verify shared-texture metadata cache preserves dims/VT flag across sibling materials:
        const SHARED_KEY: u64 = 0x0000_00AA_BBCC_DD00;
        record_uploaded_tex_meta(SHARED_KEY, 1024, 1024, PixelFormatKind::Bc7, false);
        let meta = lookup_uploaded_tex_meta(SHARED_KEY).expect("shared tex meta");
        assert_eq!(
            (meta.width, meta.height, meta.format, meta.is_vt),
            (1024, 1024, PixelFormatKind::Bc7, false)
        );
    }

    #[test]
    fn hardware_linear_bc_format_mappers_cover_bc1_bc3_bc4_bc5_bc7_and_reject_unaligned() {
        // Normal maps: hardware linear BC5/BC7/BC3/BC1 when 4x4 aligned; None when unaligned or BGRA8.
        assert_eq!(
            map_linear_normal_pixel_format(PixelFormatKind::Bc5, 1024, 1024),
            Some(LiveTextureFormat::Bc5Unorm)
        );
        assert_eq!(
            map_linear_normal_pixel_format(PixelFormatKind::Bc7, 512, 512),
            Some(LiveTextureFormat::Bc7Unorm)
        );
        assert_eq!(
            map_linear_normal_pixel_format(PixelFormatKind::Bc3, 256, 256),
            Some(LiveTextureFormat::Bc3Unorm)
        );
        assert_eq!(
            map_linear_normal_pixel_format(PixelFormatKind::Bc1, 128, 128),
            Some(LiveTextureFormat::Bc1Unorm)
        );
        assert_eq!(
            map_linear_normal_pixel_format(PixelFormatKind::Rgba8, 64, 64),
            Some(LiveTextureFormat::Rgba8Unorm)
        );
        assert_eq!(
            map_linear_normal_pixel_format(PixelFormatKind::Bgra8, 64, 64),
            None,
            "BGRA8 linear normals must fall back to CPU RGBA8 unpack"
        );
        assert_eq!(
            map_linear_normal_pixel_format(PixelFormatKind::Bc5, 6, 6),
            None,
            "non-4x4-aligned BC5 mip must fall back cleanly"
        );

        // ORM maps: hardware linear BC1/BC3/BC4/BC5/BC7 + R8Unorm for G8.
        assert_eq!(
            map_linear_orm_pixel_format(PixelFormatKind::Bc1, 1024, 1024),
            Some(LiveTextureFormat::Bc1Unorm)
        );
        assert_eq!(
            map_linear_orm_pixel_format(PixelFormatKind::Bc3, 512, 512),
            Some(LiveTextureFormat::Bc3Unorm)
        );
        assert_eq!(
            map_linear_orm_pixel_format(PixelFormatKind::Bc4, 512, 512),
            Some(LiveTextureFormat::Bc4Unorm)
        );
        assert_eq!(
            map_linear_orm_pixel_format(PixelFormatKind::Bc5, 512, 512),
            Some(LiveTextureFormat::Bc5Unorm)
        );
        assert_eq!(
            map_linear_orm_pixel_format(PixelFormatKind::Bc7, 1024, 1024),
            Some(LiveTextureFormat::Bc7Unorm)
        );
        assert_eq!(
            map_linear_orm_pixel_format(PixelFormatKind::G8, 256, 256),
            Some(LiveTextureFormat::R8Unorm)
        );
        assert_eq!(map_linear_orm_pixel_format(PixelFormatKind::Bc7, 3, 3), None);

        // Single-channel BC4 ORM translates to SingleChannelRoughness (reading `.r`, matching Bc4Unorm)
        // and BC5 normal sets NORMAL_IS_BC5!
        let mut rock = ResolvedMaterialPbr::default();
        rock.base.material_name = "MI_TestRock".into();
        rock.base.texture_name = "T_TestRock_D".into();
        rock.base.albedo_texture_ptr = 0x1001;
        rock.normal_texture_ptr = 0x1002;
        rock.normal_texture_name = "T_TestRock_N".into();
        rock.orm_texture_ptr = 0x1003;
        rock.orm_texture_name = "T_TestRock_R".into();
        let tr = translate_resolved_material(
            0x2000,
            &rock,
            false,
            false,
            &RecoveredMaterialExtras::default(),
            &MaterialBridgeChannels {
                albedo_dims: [1024, 1024],
                albedo_format: Some(PixelFormatKind::Bc7),
                albedo_is_vt: false,
                albedo_vt_layers: Vec::new(),
                has_albedo: true,
                normal_ptr: 0x1002,
                normal_vt_layer: None,
                normal_dims: [1024, 1024],
                normal_format: Some(PixelFormatKind::Bc5),
                has_normal: true,
                orm_ptr: 0x1003,
                orm_vt_layer: None,
                orm_dims: [1024, 1024],
                orm_format: Some(PixelFormatKind::Bc4),
                has_orm: true,
                orm_summary: None,
                emissive_dims: [0, 0],
                emissive_format: None,
                has_emissive: false,
                emissive_color: None,
            },
        );
        assert!(tr.feature_flags.contains(MaterialFeatureFlags::NORMAL_IS_BC5));
        assert_eq!(tr.orm_swizzle, OrmChannelSwizzle::SingleChannelRoughness);
    }

    #[test]
    fn mi_shared_rocks_evicts_ripple_sheet_binds_rock_material_triplanar_and_warm_sandstone_tint() {
        // 1. Weather/utility placeholders rejected from ORM and E003.
        assert!(is_non_pbr_placeholder_texture("Ripple_Sheet"));
        assert!(is_non_pbr_placeholder_texture("Heightmap"));
        assert!(is_non_pbr_placeholder_texture("TA_NewGrass_BCR"));
        assert!(is_non_pbr_placeholder_texture(
            "SM_Coral_Table_E_RGB_PivotPos_A_ParentIndexInt_UV2"
        ));
        let (ripple_score, _) = score_recovery_orm("RainRipples", "Ripple_Sheet", 2, Some(false));
        assert!(ripple_score < 0, "Ripple_Sheet must never score positive as ORM");

        // 2. T_Rock_01_Material scores strongly as rock ORM.
        let (rock_mat_score, _) = score_recovery_orm("", "T_Rock_01_Material", 2, Some(false));
        assert!(
            rock_mat_score >= 120,
            "T_Rock_01_Material must score strongly as ORM (got {rock_mat_score})"
        );

        // 3. MI_Shared_Rocks with neutral-grey T_Rock_01_Albedo enables triplanar world-aligned
        //    sampling AND warm Island sandstone calibration when no chromatic UE5 tint exists.
        let mut rocks = ResolvedMaterialPbr::default();
        rocks.base.material_name = "MI_Shared_Rocks".into();
        rocks.base.texture_name = "T_Rock_01_Albedo".into();
        rocks.base.albedo_texture_ptr = 0x5001;
        rocks.normal_texture_ptr = 0x5002;
        rocks.normal_texture_name = "T_Rock_01_Normal".into();
        rocks.orm_texture_ptr = 0x5003;
        rocks.orm_texture_name = "T_Rock_01_Material".into();
        let mut extras = RecoveredMaterialExtras::default();
        extras.force_triplanar = is_tileable_world_aligned_rock_material(
            &rocks.base.material_name,
            &rocks.base.texture_name,
            &extras.parent_names,
        );
        assert!(extras.force_triplanar);

        let neutral_grey = AlbedoMipSummary {
            mean_rgb: [0.58, 0.57, 0.56],
            mean_alpha: 1.0,
            saturation: 0.03,
            luma_stddev: 0.11,
        };
        assert!(maybe_calibrate_neutral_rock_tint(
            &mut rocks,
            &extras,
            false,
            false,
            Some(neutral_grey),
        ));
        assert_eq!(rocks.color_tint, Some(WARM_ISLAND_SANDSTONE_TINT));

        let tr = translate_resolved_material(
            0x5000,
            &rocks,
            false,
            false,
            &extras,
            &MaterialBridgeChannels {
                albedo_dims: [1024, 1024],
                albedo_format: Some(PixelFormatKind::Bc7),
                albedo_is_vt: false,
                albedo_vt_layers: Vec::new(),
                has_albedo: true,
                normal_ptr: 0x5002,
                normal_vt_layer: None,
                normal_dims: [1024, 1024],
                normal_format: Some(PixelFormatKind::Bc5),
                has_normal: true,
                orm_ptr: 0x5003,
                orm_vt_layer: None,
                orm_dims: [1024, 1024],
                orm_format: Some(PixelFormatKind::Bc7),
                has_orm: true,
                orm_summary: Some(OrmChannelSummary {
                    mean_ao: 0.88,
                    mean_roughness: 0.84,
                    mean_metallic: 0.0,
                }),
                emissive_dims: [0, 0],
                emissive_format: None,
                has_emissive: false,
                emissive_color: None,
            },
        );
        assert!(tr.feature_flags.contains(MaterialFeatureFlags::TRIPLANAR_WORLD_ALIGNED));
        assert!(tr.gpu.detail_triplanar_wind[2] >= 0.35);
        assert!(tr.gpu.base_color_alpha_clip[0] > tr.gpu.base_color_alpha_clip[2] * 1.8);

        // 4. Explicit chromatic UE5 vector tint is preserved untouched, and snow/obsidian rocks are skipped.
        let mut custom_rock = rocks.clone();
        custom_rock.color_tint = Some([0.35, 0.52, 0.28, 1.0]);
        assert!(!maybe_calibrate_neutral_rock_tint(
            &mut custom_rock,
            &extras,
            false,
            false,
            Some(neutral_grey),
        ));
        assert_eq!(custom_rock.color_tint, Some([0.35, 0.52, 0.28, 1.0]));

        let mut snow_rock = ResolvedMaterialPbr::default();
        snow_rock.base.material_name = "MI_Snow_Rocks".into();
        snow_rock.base.texture_name = "T_Rock_01_Albedo".into();
        assert!(!maybe_calibrate_neutral_rock_tint(
            &mut snow_rock,
            &RecoveredMaterialExtras::default(),
            false,
            false,
            Some(neutral_grey),
        ));
        assert!(snow_rock.color_tint.is_none());
    }

    #[test]
    fn mi_shared_rocks_grey_vector_param_still_calibrates_warm_sandstone() {
        // Stage 3.1: an authored mid-grey UE5 base-color vector parameter
        // ([0.8, 0.8, 0.8]) is achromatic and must not block warm calibration.
        let mut rocks = ResolvedMaterialPbr::default();
        rocks.base.material_name = "MI_Shared_Rocks".into();
        rocks.base.texture_name = "T_Rock_01_Albedo".into();
        rocks.base.base_color = Some([0.8, 0.8, 0.8, 1.0]);
        let neutral_grey = AlbedoMipSummary {
            mean_rgb: [0.58, 0.57, 0.56],
            mean_alpha: 1.0,
            saturation: 0.03,
            luma_stddev: 0.11,
        };
        assert!(maybe_calibrate_neutral_rock_tint(
            &mut rocks,
            &RecoveredMaterialExtras::default(),
            false,
            false,
            Some(neutral_grey),
        ));
        assert_eq!(rocks.color_tint, Some(WARM_ISLAND_SANDSTONE_TINT));
    }

    #[test]
    fn non_pbr_utility_textures_evicted_from_all_channels_for_e003() {
        let mem = SliceMemory::new(0x10_0000, &[0u8; 0x1000]);
        let mut resolved = ResolvedMaterialPbr::default();
        resolved.base.material_name = "MI_Coral_Table".into();
        resolved.base.albedo_texture_ptr = 0x10_0100;
        resolved.base.texture_name = "TA_NewGrass_BCR".into();
        resolved.normal_texture_ptr = 0x10_0200;
        resolved.normal_texture_name = "Heightmap".into();
        resolved.orm_texture_ptr = 0x10_0300;
        resolved.orm_texture_name = "Ripple_Sheet".into();
        resolved.emissive_texture_ptr = 0x10_0400;
        resolved.emissive_texture_name = "SM_Coral_Table_E_RGB_PivotPos_A_ParentIndexInt_UV2".into();
        resolved.subsurface_texture_ptr = 0x10_0500;
        resolved.subsurface_texture_name = "T_RVT_Default".into();

        let _ = recover_material_pbr_channels(&mem, 0, 0, &mut resolved);
        assert_eq!(resolved.base.albedo_texture_ptr, 0);
        assert_eq!(resolved.normal_texture_ptr, 0);
        assert_eq!(resolved.orm_texture_ptr, 0);
        assert_eq!(resolved.emissive_texture_ptr, 0);
        assert_eq!(resolved.subsurface_texture_ptr, 0);
    }

    #[test]
    fn sibling_wood_pbr_inheritance_binds_bark_normal_and_orm_onto_bigpalm_cut_surface() {
        const BARK_MAT: u64 = 0x0000_0100_0000_1000;
        const CUT_MAT: u64 = 0x0000_0100_0000_2000;
        const BARK_NRM_TEX: u64 = 0x0000_0200_0000_0010;
        const BARK_ORM_TEX: u64 = 0x0000_0200_0000_0020;
        const CUT_ALB_TEX: u64 = 0x0000_0200_0000_0030;

        let mut table = new_material_table_with_sentinel();
        let mut bark_gpu = UniversalMaterialGpu::default();
        let bark_flags = MaterialFeatureFlags::HAS_ALBEDO_TEX
            .union(MaterialFeatureFlags::HAS_NORMAL_TEX)
            .union(MaterialFeatureFlags::NORMAL_IS_BC5)
            .union(MaterialFeatureFlags::HAS_ORM_TEX);
        bark_gpu.flags_and_swizzle[0] = bark_flags.bits();
        bark_gpu.flags_and_swizzle[1] = OrmChannelSwizzle::Ord.pack_u32();
        let bark_slot = table.insert(BARK_MAT, bark_gpu);

        let mut cut_gpu = UniversalMaterialGpu::default();
        cut_gpu.flags_and_swizzle[0] = MaterialFeatureFlags::HAS_ALBEDO_TEX.bits();
        let cut_slot = table.insert(CUT_MAT, cut_gpu);

        let mut bark_resolved = ResolvedMaterialPbr::default();
        bark_resolved.base.material_name = "MI_BigPalm_Bark".into();
        bark_resolved.base.albedo_texture_ptr = 0x0000_0200_0000_0001;
        bark_resolved.orm_layout = OrmChannelLayout::Ord;
        let bark_info = build_cached_material_info(
            bark_resolved,
            false,
            false,
            false,
            true,
            [1024, 1024],
            false,
            BARK_NRM_TEX,
            None,
            true,
            BARK_ORM_TEX,
            None,
            true,
            Some(OrmChannelSummary {
                mean_ao: 0.82,
                mean_roughness: 0.88,
                mean_metallic: 0.0,
            }),
            false,
            None,
            bark_slot.0,
            bark_flags.bits(),
            OrmChannelSwizzle::Ord,
            material_bind_key(BARK_MAT),
        );

        let mut cut_resolved = ResolvedMaterialPbr::default();
        cut_resolved.base.material_name = "MI_BigPalm_cut_surface".into();
        cut_resolved.base.albedo_texture_ptr = CUT_ALB_TEX;
        let cut_info = build_cached_material_info(
            cut_resolved,
            false,
            false,
            false,
            true,
            [1024, 1024],
            false,
            0,
            None,
            false,
            0,
            None,
            false,
            None,
            false,
            None,
            cut_slot.0,
            MaterialFeatureFlags::HAS_ALBEDO_TEX.bits(),
            OrmChannelSwizzle::Orm,
            material_bind_key(CUT_MAT),
        );

        let mut materials = HashMap::new();
        materials.insert(BARK_MAT, bark_info);
        materials.insert(CUT_MAT, cut_info);

        let named = vec![
            (BARK_MAT, "MI_BigPalm_Bark".to_string()),
            (CUT_MAT, "MI_BigPalm_cut_surface".to_string()),
        ];
        let rebinds = apply_sibling_wood_pbr_inheritance(&named, &mut materials, &mut table);
        assert_eq!(rebinds.len(), 1);
        let (rebound_ptr, binding) = rebinds[0];
        assert_eq!(rebound_ptr, CUT_MAT);
        assert_eq!(binding.albedo_tex_key, CUT_ALB_TEX);
        assert_eq!(
            binding.normal_tex_key,
            channel_tex_key(BARK_NRM_TEX, NORMAL_TEX_KEY_BIT, 0)
        );
        assert_eq!(binding.orm_tex_key, channel_tex_key(BARK_ORM_TEX, ORM_TEX_KEY_BIT, 0));

        let updated_cut = &materials[&CUT_MAT];
        assert!(updated_cut.has_normal_texture);
        assert!(updated_cut.has_orm_texture);
        assert_eq!(updated_cut.normal_texture_ptr, BARK_NRM_TEX);
        assert_eq!(updated_cut.orm_texture_ptr, BARK_ORM_TEX);
        assert_eq!(updated_cut.orm_swizzle, OrmChannelSwizzle::Ord);
        let flags = MaterialFeatureFlags::from_bits_truncate(updated_cut.universal_flags);
        assert!(flags.contains(MaterialFeatureFlags::HAS_NORMAL_TEX));
        assert!(flags.contains(MaterialFeatureFlags::NORMAL_IS_BC5));
        assert!(flags.contains(MaterialFeatureFlags::HAS_ORM_TEX));
    }
}
