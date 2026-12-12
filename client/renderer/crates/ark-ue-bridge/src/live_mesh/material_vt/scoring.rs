//! Material parameter scoring helpers (albedo/normal/ORM/emissive/subsurface candidates,
//! vector/scalar param classification, static-switch application).

use crate::extract::is_valid_user_range;
use crate::MemoryReader;

use super::*;
use super::{OrmChannelLayout, ResolvedMaterialPbr, ShadingModelKind};
use crate::live_mesh::BlendModeKind;

pub(super) fn is_subclass_of(reader: &impl MemoryReader, obj_ptr: u64, target_class: u64) -> bool {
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

pub(super) fn score_albedo_candidate(param_name: &str, tex_name: &str) -> i32 {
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

pub(super) fn score_normal_candidate(param_name: &str, tex_name: &str, comp: u8, is_srgb: Option<bool>) -> i32 {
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

pub(super) fn detect_orm_layout(p: &str, t: &str) -> OrmChannelLayout {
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

pub(super) fn score_orm_candidate(
    param_name: &str,
    tex_name: &str,
    comp: u8,
    is_srgb: Option<bool>,
) -> (i32, OrmChannelLayout) {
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

pub(super) fn score_emissive_candidate(param_name: &str, tex_name: &str, comp: u8) -> i32 {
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

pub(super) fn score_subsurface_candidate(param_name: &str, tex_name: &str, comp: u8) -> i32 {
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
pub(super) fn read_texture_flags(reader: &impl MemoryReader, exe_base: u64, tex_ptr: u64) -> (Option<bool>, u8) {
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
pub(super) fn texture_is_srgb_albedo(reader: &impl MemoryReader, exe_base: u64, tex_ptr: u64) -> bool {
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

pub(super) fn texture_is_albedo_comp_compatible(comp: u8) -> bool {
    matches!(comp, 0 | 7 | 11 | 13)
}

pub(super) fn decode_blend_mode(raw: u8) -> BlendModeKind {
    match raw {
        0 => BlendModeKind::Opaque,
        1 => BlendModeKind::Masked,
        _ => BlendModeKind::Translucent,
    }
}

pub(super) fn decode_shading_model(raw: u8) -> ShadingModelKind {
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
pub(super) enum VectorTintKind {
    FoliageTint,
    BaseColorTint,
    SubsurfaceColor,
    EmissiveColor,
}

pub(super) fn classify_vector_param(pname: &str) -> Option<(VectorTintKind, i32)> {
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

pub(super) fn apply_static_switch(out: &mut ResolvedMaterialPbr, pname: &str, value: bool) {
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

pub(super) fn apply_scalar_param(out: &mut ResolvedMaterialPbr, pname: &str, val: f32, has_clip_override: &mut bool) {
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
