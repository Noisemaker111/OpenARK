//! Material PBR channel recovery: placeholder eviction, parent-chain
//! `UMaterialInstance` recovery, and sibling wood inheritance.

use std::collections::{HashMap, HashSet};

use ark_material_bridge::{MaterialFeatureFlags, MaterialTableBuilder};
use ark_ue_bridge::extract::is_valid_user_range;
use ark_ue_bridge::live_mesh::material_vt::{
    OrmChannelLayout, ResolvedMaterialPbr, MAT_INSTANCE_DOUBLE_VECTOR_PARAMS, MAT_INSTANCE_NANITE_OVERRIDE,
    MAT_INSTANCE_PARENT, MAT_INSTANCE_SCALAR_PARAMS, MAT_INSTANCE_TEXTURE_PARAMS, MAT_INSTANCE_VECTOR_PARAMS,
    MAT_INTERFACE_REFERENCED_DEFAULT_TEXTURES, MAT_NANITE_OVERRIDE, SCALAR_PARAM_STRIDE,
};
use ark_ue_bridge::live_mesh::{read_fname, read_object_name};
use ark_ue_bridge::MemoryReader;
use ark_vk_renderer::live::LiveMaterialBinding;

use super::classify::{
    is_cut_surface_material_name, is_solid_wood_material_name, is_tileable_world_aligned_rock_material,
};
use super::decode::{
    read_tex_flags_local, texture_has_decodable_format, DOUBLE_VECTOR_PARAM_STRIDE, TEXTURE_PARAM_STRIDE,
    VECTOR_PARAM_STRIDE,
};
use super::{channel_tex_key, CachedMaterialInfo, EMISSIVE_TEX_KEY_BIT, NORMAL_TEX_KEY_BIT, ORM_TEX_KEY_BIT};

/// Returns `true` if a texture object name is a Runtime Virtual Texture placeholder
/// (`T_RVT_Default`), Pivot Painter 2.0 wind data map (`*_PivotPos_*`, `*_TipPos_*`), landscape
/// utility `Heightmap`/`Weightmap`, UltraDynamicSky weather `Ripple_Sheet`, `UTexture2DArray`
/// (`TA_NewGrass_*`), or engine default utility texture that must never hijack PBR Albedo /
/// Normal / ORM / Emissive channels or count as `E003` `1x1` failures.
pub(in super::super) fn is_non_pbr_placeholder_texture(tex_name: &str) -> bool {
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

pub(super) fn is_non_pbr_placeholder_param(param_name: &str) -> bool {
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

pub(super) fn score_recovery_normal(param_name: &str, tex_name: &str, comp: u8, is_srgb: Option<bool>) -> i32 {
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

pub(super) fn score_recovery_orm(
    param_name: &str,
    tex_name: &str,
    comp: u8,
    is_srgb: Option<bool>,
) -> (i32, OrmChannelLayout) {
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

pub(super) fn score_recovery_albedo(param_name: &str, tex_name: &str, comp: u8, is_srgb: Option<bool>) -> i32 {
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
pub(in super::super) struct RecoveredMaterialExtras {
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

/// Sanitizes placeholder / non-PBR texture bindings (`T_RVT_Default`, Pivot Painter `PivotPos` /
/// `TipPos` HDR float maps, `Heightmap`, `TA_NewGrass_*`, `Ripple_Sheet`) across ALL 5 channels
/// and walks the full `UMaterialInstance` parent chain, `NaniteOverrideMaterial`, and
/// `ReferencedDefaultTextures` to recover real Normal, ORM, Albedo, Subsurface, ColorTint,
/// parent names, and scalar tiling parameters for rock cliffs (`MI_Shared_Rocks`) and palms
/// (`MI_BigPalm_cut_surface`, `MI_BigPalm_Bark`, `MI_BigPalm_Leaves`).
pub(in super::super) fn recover_material_pbr_channels<R: MemoryReader>(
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

/// Pure sibling bark Normal/ORM inheritance pass shared between live mesh loading and offline tests.
/// Returns the `(mat_ptr, LiveMaterialBinding)` entries whose GPU binding needs re-registration.
pub(in super::super) fn apply_sibling_wood_pbr_inheritance(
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
