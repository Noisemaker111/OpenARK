//! Universal Black-Box Semantic Inference Engine for UE5 & Workshop Mod materials.
//!
//! Translates ANY [`RawUeMaterialSnapshot`] (base ASA, DLC biomes, or arbitrary unseen
//! Workshop mods) into a standardized [`TranslatedMaterial`] containing:
//! - 7 bindless PBR texture channel bindings (`Albedo`, `Normal`, `ORM`, `Emissive`,
//!   `Subsurface`, `DetailNormal`, `AlphaMask`)
//! - Exact [`OrmChannelSwizzle`] (deduced from acronyms, ordered token semantics, or single-channel formats)
//! - Complete [`MaterialFeatureFlags`]
//! - Sanitized, guaranteed-finite [`UniversalMaterialGpu`] descriptor
//!
//! Zero hardcoded map/mod allowlists, zero unsafe code, 100% deterministic.

use std::collections::{HashMap, HashSet};

use crate::descriptor::{
    pack_blend_and_shading, pack_vt_layers, BindlessTextureIndices, MaterialFeatureFlags, OrmChannelSwizzle,
    UniversalMaterialGpu,
};
use crate::schema::{
    RawUeMaterialSnapshot, ResolvedChannelTexture, ResolvedTextureChannels, StaticSwitchEntry, TextureCompression,
    TexturePixelFormat, TextureSlot, UeBlendMode, UeShadingModel,
};

/// Resolved static-switch feature gates after parent-chain child shadowing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SwitchGates {
    pub use_normal: Option<bool>,
    pub use_detail_normal: Option<bool>,
    pub use_orm: Option<bool>,
    pub use_emissive: Option<bool>,
    pub use_subsurface: Option<bool>,
    pub use_color_tint: Option<bool>,
    pub use_triplanar: Option<bool>,
    pub use_wind: Option<bool>,
    pub use_alpha_mask: Option<bool>,
    pub use_clear_coat: Option<bool>,
    pub use_wetness: Option<bool>,
}

/// Complete output of the universal black-box translator for one UE5 material.
#[derive(Clone, Debug, PartialEq)]
pub struct TranslatedMaterial {
    pub material_id: u64,
    pub material_name: String,
    pub blend_mode: UeBlendMode,
    pub shading_model: UeShadingModel,
    pub channels: ResolvedTextureChannels,
    pub orm_swizzle: OrmChannelSwizzle,
    pub feature_flags: MaterialFeatureFlags,
    pub switch_gates: SwitchGates,
    pub gpu: UniversalMaterialGpu,
}

impl TranslatedMaterial {
    /// Returns a copy of `self.gpu` with concrete bindless texture indices patched in.
    pub fn gpu_with_bindless(&self, indices: BindlessTextureIndices) -> UniversalMaterialGpu {
        self.gpu.with_bindless_indices(indices)
    }
}

/// Sanitizes an `f32` for GPU storage buffers: rejects NaN/Inf, clamps to `[min, max]`,
/// and canonicalizes `-0.0` to `+0.0`.
#[inline]
pub fn sanitize_f32(val: f32, min: f32, max: f32, default: f32) -> f32 {
    if !val.is_finite() {
        return if default == 0.0 { 0.0 } else { default };
    }
    let clamped = val.clamp(min, max);
    if clamped == 0.0 {
        0.0
    } else {
        clamped
    }
}

/// Extracts the leaf asset name from a UE object/package path.
///
/// Examples:
/// - `"/Game/Mods/Crystal/T_Crystal_NRM.T_Crystal_NRM"` -> `"T_Crystal_NRM"`
/// - `"T_Palm_D"` -> `"T_Palm_D"`
pub fn extract_asset_leaf(path: &str) -> &str {
    let after_slash = path.rsplit(['/', '\\']).next().unwrap_or(path);
    if let Some((before_dot, after_dot)) = after_slash.split_once('.') {
        if before_dot.eq_ignore_ascii_case(after_dot) || after_dot.is_empty() {
            before_dot
        } else {
            after_slash
        }
    } else {
        after_slash
    }
}

/// Splits any UE5 parameter or asset identifier into lowercase semantic tokens across
/// underscores, hyphens, dots, slashes, spaces, and `CamelCase` / `ACRONYMWord` boundaries.
///
/// Examples:
/// - `"RoughMetalAO_Map"` -> `["rough", "metal", "ao", "map"]`
/// - `"ModNormMap"` -> `["mod", "norm", "map"]`
/// - `"T_WarmBorder_Cliff_D"` -> `["t", "warm", "border", "cliff", "d"]`
/// - `"WorldScale_CM"` -> `["world", "scale", "cm"]`
pub fn tokenize_ident(raw: &str) -> Vec<String> {
    let leaf = extract_asset_leaf(raw);
    let mut tokens = Vec::new();
    for segment in leaf.split(|c: char| !c.is_ascii_alphanumeric()) {
        if segment.is_empty() {
            continue;
        }
        let bytes = segment.as_bytes();
        let mut start = 0usize;
        for i in 1..bytes.len() {
            let prev = bytes[i - 1];
            let curr = bytes[i];
            let next = bytes.get(i + 1).copied();
            let lower_to_upper = prev.is_ascii_lowercase() && curr.is_ascii_uppercase();
            let acronym_to_word =
                prev.is_ascii_uppercase() && curr.is_ascii_uppercase() && next.is_some_and(|n| n.is_ascii_lowercase());
            let digit_to_upper = prev.is_ascii_digit() && curr.is_ascii_uppercase();
            if lower_to_upper || acronym_to_word || digit_to_upper {
                if start < i {
                    tokens.push(segment[start..i].to_ascii_lowercase());
                }
                start = i;
            }
        }
        if start < bytes.len() {
            tokens.push(segment[start..].to_ascii_lowercase());
        }
    }
    tokens
}

fn has_token(tokens: &[String], target: &str) -> bool {
    tokens.iter().any(|t| t == target)
}

fn has_any_token(tokens: &[String], targets: &[&str]) -> bool {
    tokens.iter().any(|t| targets.iter().any(|w| t == w))
}

/// Matches a word against token prefixes/suffixes so single-token compound UE parameter
/// names (`rockcolor`, `colortint`, `tint01`, `glowtint`) resolve like their CamelCase forms.
fn token_affix_match(tokens: &[String], word: &str) -> bool {
    tokens
        .iter()
        .any(|t| t == word || t.starts_with(word) || t.ends_with(word))
}

fn has_any_affix(tokens: &[String], targets: &[&str]) -> bool {
    targets.iter().any(|w| token_affix_match(tokens, w))
}

/// [`token_affix_match`] plus adjacent-token concatenation, so split-camel names such as
/// `SeaWeedTint` (`sea` + `weed`) still match the `seaweed` semantic word.
fn tok_word_match(tokens: &[String], word: &str) -> bool {
    if token_affix_match(tokens, word) {
        return true;
    }
    tokens.windows(2).any(|pair| {
        let joined = format!("{}{}", pair[0], pair[1]);
        joined == word || joined.starts_with(word)
    })
}

fn has_any_word_match(tokens: &[String], targets: &[&str]) -> bool {
    targets.iter().any(|w| tok_word_match(tokens, w))
}

fn has_prefix_token(tokens: &[String], prefixes: &[&str]) -> bool {
    tokens.iter().any(|t| prefixes.iter().any(|p| t.starts_with(p)))
}

fn strip_asset_prefix(tokens: &[String]) -> &[String] {
    if tokens.len() > 1
        && matches!(
            tokens[0].as_str(),
            "t" | "tx" | "tex" | "vt" | "ta" | "mi" | "m" | "mm" | "mat"
        )
    {
        &tokens[1..]
    } else {
        tokens
    }
}

fn is_placeholder_texture(asset_tokens: &[String], asset_lower: &str) -> bool {
    if asset_tokens.is_empty() {
        return false;
    }
    let body = strip_asset_prefix(asset_tokens);
    if has_any_token(
        body,
        &[
            "checker",
            "checkerboard",
            "debug",
            "grid",
            "flatnormal",
            "defaultnormal",
            "defaultdiffuse",
            "defaulttexture",
            "defaultmask",
            "placeholder",
        ],
    ) {
        return true;
    }
    if has_token(body, "default")
        && (body.len() <= 2
            || has_any_token(
                body,
                &[
                    "bc", "d", "n", "nrm", "normal", "orm", "ord", "diffuse", "albedo", "color", "emissive", "mask",
                    "white", "black", "gray", "grey", "texture", "tex",
                ],
            ))
    {
        return true;
    }
    if has_token(body, "flat") && has_any_token(body, &["n", "nrm", "norm", "normal"]) {
        return true;
    }
    if (body == ["white", "d"] || body == ["black", "d"] || body == ["white"] || body == ["black"])
        && (asset_lower.starts_with("t_") || asset_lower.starts_with("ta_") || body.len() == 2)
    {
        return true;
    }
    false
}

fn is_detail_or_secondary(tokens: &[String]) -> bool {
    has_any_token(
        tokens,
        &[
            "detail", "micro", "macro", "fine", "layer2", "layer3", "overlay", "blend", "snow", "moss", "scratch",
        ],
    )
}

/// Infers the exact [`OrmChannelSwizzle`] from parameter/asset tokens and pixel format.
///
/// Works for both standard acronyms (`ORM`, `ORD`, `MRAO`, `RMA`, `RMO`, `SRM`) AND
/// arbitrary unseen Workshop mod names (`RoughMetalAO_Map`, `MetalRoughAO`, `BC4` roughness).
pub fn detect_orm_swizzle(
    param_tokens: &[String],
    asset_tokens: &[String],
    pixel_format: TexturePixelFormat,
    compression: TextureCompression,
) -> OrmChannelSwizzle {
    let check_tokens = |toks: &[String]| -> Option<OrmChannelSwizzle> {
        if has_any_token(toks, &["ord"]) {
            return Some(OrmChannelSwizzle::Ord);
        }
        if has_any_token(toks, &["mra", "mrao"]) {
            return Some(OrmChannelSwizzle::Mrao);
        }
        if has_any_token(toks, &["rma", "rmo"]) {
            return Some(OrmChannelSwizzle::Rmo);
        }
        if has_any_token(toks, &["srm"]) {
            return Some(OrmChannelSwizzle::Srm);
        }
        if has_any_token(toks, &["orm", "arm", "ormh"]) {
            return Some(OrmChannelSwizzle::Orm);
        }

        // Order-sensitive deduction for descriptive mod names like `RoughMetalAO_Map` or `MetalRoughAO`.
        let rough_pos = toks.iter().position(|t| t == "r" || t == "rough" || t == "roughness");
        let metal_pos = toks
            .iter()
            .position(|t| t == "m" || t == "metal" || t == "metallic" || t == "metalness");
        let ao_pos = toks
            .iter()
            .position(|t| t == "ao" || t == "occ" || t == "occlusion" || t == "ambient");
        let disp_pos = toks
            .iter()
            .position(|t| t == "disp" || t == "displacement" || t == "height");

        match (ao_pos, rough_pos, metal_pos, disp_pos) {
            (Some(a), Some(r), _, Some(d)) if a < r && r < d => Some(OrmChannelSwizzle::Ord),
            (Some(a), Some(r), Some(m), _) if a < r && r < m => Some(OrmChannelSwizzle::Orm),
            (_, Some(r), Some(m), _) if r < m => Some(OrmChannelSwizzle::Rmo),
            (_, Some(r), Some(m), _) if m < r => Some(OrmChannelSwizzle::Mrao),
            _ => None,
        }
    };

    if let Some(swizzle) = check_tokens(param_tokens).or_else(|| check_tokens(asset_tokens)) {
        return swizzle;
    }

    let is_single = pixel_format.is_single_channel() || compression == TextureCompression::Grayscale;
    let rough_hit = has_any_token(param_tokens, &["r", "rough", "roughness"])
        || has_any_token(asset_tokens, &["r", "rough", "roughness"]);
    let metal_hit = has_any_token(param_tokens, &["m", "metal", "metallic", "metalness"])
        || has_any_token(asset_tokens, &["m", "metal", "metallic", "metalness"]);
    let ao_hit = has_any_token(param_tokens, &["ao", "occ", "occlusion", "ambient"])
        || has_any_token(asset_tokens, &["ao", "occ", "occlusion", "ambient"]);

    if is_single || (rough_hit as u8 + metal_hit as u8 + ao_hit as u8) == 1 {
        if rough_hit && !metal_hit && !ao_hit {
            return OrmChannelSwizzle::SingleChannelRoughness;
        }
        if metal_hit && !rough_hit && !ao_hit {
            return OrmChannelSwizzle::SingleChannelMetallic;
        }
        if ao_hit && !rough_hit && !metal_hit {
            return OrmChannelSwizzle::SingleChannelAo;
        }
        if is_single {
            return OrmChannelSwizzle::SingleChannelRoughness;
        }
    }

    OrmChannelSwizzle::Orm
}

fn score_albedo(slot: &TextureSlot, p_toks: &[String], a_toks: &[String]) -> i32 {
    if slot.pixel_format.is_bc5_normal()
        || slot.pixel_format.is_single_channel()
        || slot.compression.is_normal()
        || slot.compression.is_masks()
        || !slot.compression.is_albedo_compatible()
    {
        return -200;
    }
    let a_body = strip_asset_prefix(a_toks);
    const REJECT: &[&str] = &[
        "normal",
        "norm",
        "nrm",
        "nor",
        "nm",
        "bump",
        "rough",
        "roughness",
        "metal",
        "metallic",
        "metalness",
        "spec",
        "specular",
        "orm",
        "ord",
        "arm",
        "mra",
        "mrao",
        "rma",
        "rmo",
        "srm",
        "ao",
        "occ",
        "occlusion",
        "ambient",
        "mask",
        "msk",
        "noise",
        "lut",
        "flow",
        "height",
        "disp",
        "displacement",
        "emissive",
        "emission",
        "glow",
        "illum",
        "selfillum",
        "opacity",
        "alpha",
        "cutout",
        "subsurface",
        "sss",
        "backlight",
        "translucency",
        "transmission",
        "fuzz",
        "cavity",
        "wind",
        "sdf",
        "splat",
        "weight",
        "packed",
        "wetness",
        "puddle",
        "rain",
    ];
    if has_any_token(p_toks, REJECT) || has_any_token(a_body, REJECT) {
        return -120;
    }

    let explicit_albedo_param = has_any_token(
        p_toks,
        &[
            "basecolor",
            "albedo",
            "alb",
            "diffuse",
            "diff",
            "d",
            "bc",
            "c",
            "col",
            "color",
            "maintex",
        ],
    ) || (has_token(p_toks, "base") && has_token(p_toks, "color"));

    let last_asset = a_body.last().map(String::as_str).unwrap_or("");
    if matches!(last_asset, "n" | "r" | "m" | "s" | "e" | "h" | "ss" | "em" | "emi")
        || (last_asset == "a" && !explicit_albedo_param)
    {
        return -100;
    }

    let mut score = 0;
    if slot.srgb == Some(true) {
        score += 35;
    } else if slot.srgb == Some(false) {
        score -= 45;
    }
    if slot.pixel_format.is_color_capable() {
        score += 10;
    }

    if explicit_albedo_param {
        score += 95;
    }
    if has_any_token(
        a_body,
        &["basecolor", "albedo", "alb", "diffuse", "diff", "col", "color"],
    ) || (has_token(a_body, "base") && has_token(a_body, "color"))
    {
        score += 60;
    }
    if matches!(last_asset, "d" | "bc" | "c" | "alb" | "diff" | "col" | "albedo") {
        score += 55;
    }
    if has_any_token(
        p_toks,
        &[
            "foliage", "leaf", "frond", "bark", "rock", "cliff", "stone", "sand", "terrain", "skin", "crystal",
            "brass", "reef", "basalt",
        ],
    ) {
        score += 20;
    }
    if is_detail_or_secondary(p_toks) || is_detail_or_secondary(a_body) {
        score -= 30;
    }
    score
}

fn score_normal_common(slot: &TextureSlot, p_toks: &[String], a_toks: &[String], want_detail: bool) -> i32 {
    if slot.srgb == Some(true) && !slot.pixel_format.is_bc5_normal() && !slot.compression.is_normal() {
        return -180;
    }
    if slot.pixel_format.is_single_channel() || slot.compression.is_masks() {
        return -150;
    }
    let a_body = strip_asset_prefix(a_toks);
    const REJECT: &[&str] = &[
        "basecolor",
        "albedo",
        "alb",
        "diffuse",
        "diff",
        "orm",
        "ord",
        "arm",
        "mra",
        "mrao",
        "rma",
        "rmo",
        "srm",
        "rough",
        "roughness",
        "metal",
        "metallic",
        "emissive",
        "emission",
        "glow",
        "opacity",
        "alpha",
        "subsurface",
        "sss",
        "backlight",
        "splat",
        "weight",
        "lut",
    ];
    if has_any_token(p_toks, REJECT) || has_any_token(a_body, REJECT) {
        return -140;
    }

    let is_detail = is_detail_or_secondary(p_toks) || is_detail_or_secondary(a_body);
    if want_detail && !is_detail {
        return -100;
    }

    let mut score = 0;
    if slot.pixel_format.is_bc5_normal() {
        score += 110;
    }
    if slot.compression.is_normal() {
        score += 90;
    }
    if slot.srgb == Some(false) {
        score += 15;
    }

    const NORMAL_KW: &[&str] = &["normal", "norm", "nrm", "nor", "nm", "bump", "normalmap"];
    if has_any_token(p_toks, NORMAL_KW) || has_token(p_toks, "n") {
        score += 85;
    }
    if has_any_token(a_body, NORMAL_KW) {
        score += 65;
    }
    let last_asset = a_body.last().map(String::as_str).unwrap_or("");
    if matches!(last_asset, "n" | "nrm" | "norm" | "nm" | "normal" | "bump") {
        score += 60;
    }

    if want_detail {
        if score <= 25 {
            // Require at least one normal signal (format or keyword) for detail normals.
            return -50;
        }
        score += 40;
    } else if is_detail {
        score -= 55;
    }
    score
}

fn score_orm(slot: &TextureSlot, p_toks: &[String], a_toks: &[String]) -> (i32, OrmChannelSwizzle) {
    let a_body = strip_asset_prefix(a_toks);
    let swizzle = detect_orm_swizzle(p_toks, a_body, slot.pixel_format, slot.compression);

    if slot.pixel_format.is_bc5_normal() || slot.compression.is_normal() || slot.srgb == Some(true) {
        return (-180, swizzle);
    }

    const REJECT: &[&str] = &[
        "normal",
        "norm",
        "nrm",
        "nor",
        "nm",
        "bump",
        "basecolor",
        "albedo",
        "alb",
        "diffuse",
        "diff",
        "emissive",
        "emission",
        "glow",
        "subsurface",
        "sss",
        "backlight",
        "opacity",
        "alpha",
        "cutout",
        "splat",
        "weight",
        "lut",
    ];
    if has_any_token(p_toks, REJECT) || has_any_token(a_body, REJECT) {
        return (-140, swizzle);
    }

    let mut score = 0;
    if slot.compression.is_masks() {
        score += 65;
    }
    if slot.srgb == Some(false) {
        score += 15;
    }

    const ORM_KW: &[&str] = &[
        "orm",
        "ord",
        "arm",
        "mra",
        "mrao",
        "rma",
        "rmo",
        "srm",
        "rough",
        "roughness",
        "metal",
        "metallic",
        "metalness",
        "ao",
        "occ",
        "occlusion",
        "packed",
    ];
    let mut keyword_hits = 0;
    for kw in ORM_KW {
        if has_token(p_toks, kw) {
            score += 75;
            keyword_hits += 1;
        }
        if has_token(a_body, kw) {
            score += 55;
            keyword_hits += 1;
        }
    }
    let last_asset = a_body.last().map(String::as_str).unwrap_or("");
    if matches!(
        last_asset,
        "orm" | "ord" | "arm" | "mra" | "mrao" | "rma" | "rmo" | "srm" | "r" | "m" | "ao"
    ) {
        score += 55;
        keyword_hits += 1;
    }
    if slot.pixel_format.is_single_channel() && keyword_hits > 0 {
        score += 35;
    }
    if keyword_hits == 0 && !slot.compression.is_masks() {
        return (-40, swizzle);
    }
    if is_detail_or_secondary(p_toks) || is_detail_or_secondary(a_body) {
        score -= 25;
    }
    (score, swizzle)
}

fn score_emissive(slot: &TextureSlot, p_toks: &[String], a_toks: &[String]) -> i32 {
    if slot.pixel_format.is_bc5_normal() || slot.compression.is_normal() {
        return -180;
    }
    let a_body = strip_asset_prefix(a_toks);
    const REJECT: &[&str] = &[
        "normal",
        "norm",
        "nrm",
        "basecolor",
        "albedo",
        "diffuse",
        "orm",
        "ord",
        "mra",
        "mrao",
        "rma",
        "rmo",
        "rough",
        "roughness",
        "metal",
        "metallic",
        "opacity",
        "alpha",
    ];
    if has_any_token(p_toks, REJECT) || has_any_token(a_body, REJECT) {
        return -120;
    }
    let mut score = 0;
    const KW: &[&str] = &[
        "emissive",
        "emission",
        "glow",
        "selfillum",
        "illum",
        "emi",
        "em",
        "neon",
    ];
    if has_any_token(p_toks, KW) || has_token(p_toks, "e") {
        score += 95;
    }
    if has_any_token(a_body, KW) {
        score += 75;
    }
    let last_asset = a_body.last().map(String::as_str).unwrap_or("");
    if matches!(last_asset, "e" | "em" | "emi" | "emissive" | "glow") {
        score += 65;
    }
    if score > 0
        && (slot.pixel_format.is_hdr()
            || matches!(
                slot.compression,
                TextureCompression::Hdr | TextureCompression::HdrCompressed
            ))
    {
        score += 40;
    }
    score
}

fn score_subsurface(slot: &TextureSlot, p_toks: &[String], a_toks: &[String]) -> i32 {
    if slot.pixel_format.is_bc5_normal() || slot.compression.is_normal() {
        return -180;
    }
    let a_body = strip_asset_prefix(a_toks);
    const REJECT: &[&str] = &[
        "normal",
        "norm",
        "nrm",
        "orm",
        "ord",
        "rough",
        "roughness",
        "metal",
        "metallic",
        "emissive",
        "emission",
        "glow",
    ];
    if has_any_token(p_toks, REJECT) || has_any_token(a_body, REJECT) {
        return -120;
    }
    let mut score = 0;
    const KW: &[&str] = &[
        "subsurface",
        "sss",
        "ss",
        "translucency",
        "transmission",
        "backlight",
        "thickness",
        "fuzz",
    ];
    if has_any_token(p_toks, KW) {
        score += 95;
    }
    if has_any_token(a_body, KW) {
        score += 75;
    }
    let last_asset = a_body.last().map(String::as_str).unwrap_or("");
    if matches!(last_asset, "sss" | "ss" | "subsurface" | "backlight") {
        score += 60;
    }
    score
}

fn score_alpha_mask(slot: &TextureSlot, p_toks: &[String], a_toks: &[String]) -> i32 {
    if slot.pixel_format.is_bc5_normal() || slot.compression.is_normal() {
        return -180;
    }
    let a_body = strip_asset_prefix(a_toks);
    const REJECT: &[&str] = &[
        "normal",
        "norm",
        "nrm",
        "basecolor",
        "albedo",
        "diffuse",
        "orm",
        "ord",
        "mra",
        "mrao",
        "rma",
        "rmo",
        "rough",
        "roughness",
        "metal",
        "metallic",
        "emissive",
        "emission",
        "glow",
        "wet",
        "wetness",
        "rain",
        "puddle",
    ];
    if has_any_token(p_toks, REJECT) || has_any_token(a_body, REJECT) {
        return -120;
    }
    let mut score = 0;
    const KW: &[&str] = &["opacity", "alpha", "cutout", "clip", "alphamask", "opacitymask"];
    if has_any_token(p_toks, KW) {
        score += 95;
    }
    if has_any_token(a_body, KW) {
        score += 75;
    }
    if has_token(p_toks, "mask") && !has_any_token(p_toks, &["color", "tint", "layer", "splat"]) {
        score += 55;
    }
    if has_token(a_body, "mask") && !has_any_token(a_body, &["color", "tint", "layer", "splat"]) {
        score += 40;
    }
    let last_asset = a_body.last().map(String::as_str).unwrap_or("");
    if matches!(last_asset, "opacity" | "alpha" | "mask" | "msk" | "a") && score > 0 {
        score += 45;
    }
    if score > 0
        && (slot.pixel_format.is_single_channel()
            || matches!(
                slot.compression,
                TextureCompression::Alpha | TextureCompression::Grayscale
            ))
    {
        score += 40;
    }
    score
}

fn apply_switch_gate(gates: &mut SwitchGates, name: &str, value: bool) {
    let toks = tokenize_ident(name);
    if toks.is_empty() {
        return;
    }

    if (has_any_token(&toks, &["detail", "micro"]) && has_any_token(&toks, &["normal", "norm", "bump"]))
        && gates.use_detail_normal.is_none()
    {
        gates.use_detail_normal = Some(value);
        return;
    }
    if gates.use_normal.is_none()
        && has_any_token(&toks, &["normal", "norm", "normalmap"])
        && !has_any_token(&toks, &["detail", "micro"])
    {
        gates.use_normal = Some(value);
    }
    if gates.use_orm.is_none()
        && (has_any_token(&toks, &["orm", "ord", "arm", "mra", "mrao", "rma", "rmo", "packed"])
            || (has_any_token(&toks, &["use", "enable", "has"]) && has_any_token(&toks, &["roughness", "rough"])))
    {
        gates.use_orm = Some(value);
    }
    if gates.use_emissive.is_none() && has_any_token(&toks, &["emissive", "emission", "glow", "selfillum"]) {
        gates.use_emissive = Some(value);
    }
    if gates.use_subsurface.is_none()
        && has_any_token(
            &toks,
            &["subsurface", "sss", "backlight", "translucency", "transmission"],
        )
    {
        gates.use_subsurface = Some(value);
    }
    if gates.use_color_tint.is_none()
        && toks.iter().any(|t| t.ends_with("tint"))
        && !has_any_affix(&toks, &["emissive", "glow"])
        && !has_any_token(&toks, &["sss", "subsurface"])
    {
        gates.use_color_tint = Some(value);
    }
    if gates.use_triplanar.is_none()
        && (has_token(&toks, "triplanar")
            || (has_token(&toks, "world") && has_any_token(&toks, &["aligned", "align", "proj", "projection"])))
    {
        gates.use_triplanar = Some(value);
    }
    if gates.use_wind.is_none() && has_any_token(&toks, &["wind", "sway", "wpo", "flutter"]) {
        gates.use_wind = Some(value);
    }
    if gates.use_alpha_mask.is_none()
        && has_any_token(&toks, &["opacity", "alpha", "cutout"])
        && has_any_token(&toks, &["mask", "clip", "test", "use", "enable"])
    {
        gates.use_alpha_mask = Some(value);
    }
    if gates.use_clear_coat.is_none()
        && (has_token(&toks, "clearcoat") || (has_token(&toks, "clear") && has_token(&toks, "coat")))
    {
        gates.use_clear_coat = Some(value);
    }
    if gates.use_wetness.is_none() && has_any_token(&toks, &["wet", "wetness", "rain", "puddle"]) {
        gates.use_wetness = Some(value);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VectorRole {
    FoliageTint,
    BaseColorTint,
    SubsurfaceColor,
    EmissiveColor,
}

fn classify_vector_param(name: &str) -> Option<(VectorRole, i32)> {
    let toks = tokenize_ident(name);
    if toks.is_empty() {
        return None;
    }

    let has_tint_or_color = has_any_affix(&toks, &["tint", "color"]);

    if has_any_token(
        &toks,
        &["subsurface", "sss", "backlight", "translucency", "transmission"],
    ) || has_any_affix(&toks, &["subsurface", "backlight", "translucency", "transmission"])
    {
        let mut s = 100;
        if has_tint_or_color {
            s += 35;
        }
        if has_any_word_match(&toks, &["foliage", "leaf", "frond"]) {
            s += 25;
        }
        return Some((VectorRole::SubsurfaceColor, s));
    }

    if (has_any_affix(&toks, &["emissive", "emission", "glow", "neon", "selfillum"])
        || has_any_token(&toks, &["beam", "core"]))
        && !has_any_token(&toks, &["uv", "scale", "offset", "speed"])
    {
        let mut s = 100;
        if has_tint_or_color {
            s += 35;
        }
        return Some((VectorRole::EmissiveColor, s));
    }

    // Hard-reject auxiliary channels that must never become the albedo tint.
    const AUX_REJECT: &[&str] = &[
        "shadow",
        "fresnel",
        "specular",
        "fog",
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
        "wind",
        "mask",
        "channel",
        "noise",
        "layer2",
        "layer3",
        "detail",
    ];
    if has_any_token(&toks, AUX_REJECT) {
        return None;
    }

    // Layer-style tints (wet/snow/moss/dirt) are secondary unless a strong albedo signal
    // (explicit albedo word, or a tint/color word bound to a surface substrate) is present.
    const SOFT_REJECT: &[&str] = &[
        "snow", "wet", "puddle", "rain", "scale", "offset", "dirt", "dust", "moss",
    ];
    const SUBSTRATE_KW: &[&str] = &[
        "rock", "sand", "stone", "cliff", "terrain", "ground", "soil", "wood", "bark", "concrete", "marble", "crystal",
        "coral", "reef", "metal", "foliage", "leaf", "leaves", "frond", "canopy", "palm", "grass", "fern", "bush",
        "plant", "vine", "shrub", "hedge", "tree", "pine", "kelp", "seaweed", "algae",
    ];
    let strong_albedo_signal = has_any_affix(&toks, &["basecolor", "albedo", "diffuse"])
        || (has_tint_or_color && has_any_word_match(&toks, SUBSTRATE_KW));
    if has_any_token(&toks, SOFT_REJECT) && !strong_albedo_signal {
        return None;
    }

    const FOLIAGE_KW: &[&str] = &[
        "foliage", "leaf", "leaves", "frond", "canopy", "palm", "grass", "plant", "fern", "bush", "seaweed", "algae",
        "kelp", "moss", "vine", "shrub", "hedge", "tree", "pine",
    ];
    if has_any_word_match(&toks, FOLIAGE_KW) && (has_tint_or_color || has_any_affix(&toks, &["albedo", "diffuse"])) {
        let mut s = 125;
        if token_affix_match(&toks, "tint") {
            s += 25;
        }
        return Some((VectorRole::FoliageTint, s));
    }

    if has_any_affix(&toks, &["basecolor", "albedo", "diffuse", "tint", "color"]) {
        let mut s = 65;
        if has_any_affix(&toks, &["basecolor", "albedo", "diffuse"])
            || (has_token(&toks, "base") && has_token(&toks, "color"))
        {
            s += 55;
        }
        if token_affix_match(&toks, "tint") {
            s += 25;
        }
        return Some((VectorRole::BaseColorTint, s));
    }

    None
}

#[derive(Default)]
struct ResolvedScalars {
    roughness: Option<f32>,
    roughness_min: Option<f32>,
    roughness_max: Option<f32>,
    metallic: Option<f32>,
    ao: Option<f32>,
    normal_strength: Option<f32>,
    detail_normal_strength: Option<f32>,
    detail_normal_scale: Option<f32>,
    emissive_intensity: Option<f32>,
    subsurface_strength: Option<f32>,
    opacity_mask_clip: Option<f32>,
    triplanar_world_scale: Option<f32>,
    wind_wpo_strength: Option<f32>,
    clear_coat: Option<f32>,
    clear_coat_roughness: Option<f32>,
    wetness_response: Option<f32>,
    uv_tiling_scale: Option<f32>,
    saw_triplanar_hint: bool,
    saw_wind_hint: bool,
    saw_wetness_hint: bool,
    saw_clear_coat_hint: bool,
}

fn apply_scalar_semantic(out: &mut ResolvedScalars, name: &str, raw_val: f32) {
    if !raw_val.is_finite() {
        return;
    }
    let toks = tokenize_ident(name);
    if toks.is_empty() {
        return;
    }

    // Detail normal parameters
    if has_any_token(&toks, &["detail", "micro"]) {
        if has_any_token(&toks, &["tiling", "tile", "scale", "uv"])
            && !has_any_token(&toks, &["strength", "intensity", "weight"])
            && out.detail_normal_scale.is_none()
            && raw_val > 0.0
        {
            out.detail_normal_scale = Some(sanitize_f32(raw_val, 0.01, 256.0, 8.0));
        } else if has_any_token(&toks, &["normal", "norm", "bump", "strength", "intensity", "weight"])
            && out.detail_normal_strength.is_none()
            && raw_val >= 0.0
        {
            out.detail_normal_strength = Some(sanitize_f32(raw_val, 0.0, 2.0, 0.5));
        }
        return;
    }

    // Clear coat parameters
    if has_token(&toks, "clearcoat") || (has_token(&toks, "clear") && has_token(&toks, "coat")) {
        out.saw_clear_coat_hint = true;
        if has_any_token(&toks, &["rough", "roughness"]) {
            if out.clear_coat_roughness.is_none() && (0.0..=1.0).contains(&raw_val) {
                out.clear_coat_roughness = Some(sanitize_f32(raw_val, 0.04, 1.0, 0.1));
            }
        } else if out.clear_coat.is_none() && (0.0..=1.0).contains(&raw_val) {
            out.clear_coat = Some(sanitize_f32(raw_val, 0.0, 1.0, 0.65));
        }
        return;
    }

    // Wetness parameters
    if has_any_token(&toks, &["wet", "wetness", "rain", "puddle"]) {
        out.saw_wetness_hint = true;
        if out.wetness_response.is_none() && (0.0..=2.0).contains(&raw_val) {
            out.wetness_response = Some(sanitize_f32(raw_val, 0.0, 1.0, 0.65));
        }
        return;
    }

    // World-aligned triplanar scale (handles `WorldScale_CM`, `TriplanarScale`, `WorldAlignedSize`, etc.)
    if has_token(&toks, "triplanar")
        || (has_token(&toks, "world") && has_any_token(&toks, &["scale", "size", "tiling", "aligned"]))
    {
        out.saw_triplanar_hint = true;
        if out.triplanar_world_scale.is_none() && raw_val > 0.0 {
            let is_cm = has_any_token(&toks, &["cm", "centimeter", "centimeters"]) || raw_val > 10.0;
            let uv_per_meter = if is_cm { 100.0 / raw_val } else { raw_val };
            out.triplanar_world_scale = Some(sanitize_f32(uv_per_meter, 0.0001, 100.0, 0.5));
        }
        return;
    }

    // Wind / WPO foliage sway parameters
    if has_any_token(&toks, &["wind", "sway", "wpo", "flutter"]) {
        out.saw_wind_hint = true;
        if out.wind_wpo_strength.is_none() && raw_val >= 0.0 {
            out.wind_wpo_strength = Some(sanitize_f32(raw_val, 0.0, 4.0, 0.2));
        }
        return;
    }

    // Emissive intensity / HDR boost
    if has_any_token(&toks, &["emissive", "emission", "glow", "hdr", "selfillum", "neon"])
        && (has_any_token(
            &toks,
            &[
                "intensity",
                "strength",
                "power",
                "mult",
                "multiplier",
                "boost",
                "scale",
                "factor",
            ],
        ) || toks.len() == 1)
    {
        if out.emissive_intensity.is_none() && raw_val >= 0.0 {
            out.emissive_intensity = Some(sanitize_f32(raw_val, 0.0, 64.0, 1.0));
        }
        return;
    }

    // Subsurface / backlight strength
    if has_any_token(
        &toks,
        &["subsurface", "sss", "backlight", "translucency", "transmission"],
    ) && !has_any_token(&toks, &["color", "tint"])
    {
        if out.subsurface_strength.is_none() && raw_val >= 0.0 {
            out.subsurface_strength = Some(sanitize_f32(raw_val, 0.0, 4.0, 0.5));
        }
        return;
    }

    // Normal strength
    if has_any_token(&toks, &["normal", "norm", "bump"])
        && has_any_token(&toks, &["intensity", "strength", "scale", "power", "factor"])
    {
        if out.normal_strength.is_none() && raw_val >= 0.0 {
            out.normal_strength = Some(sanitize_f32(raw_val, 0.0, 4.0, 1.0));
        }
        return;
    }

    // Alpha / Opacity mask clip
    if (has_any_token(&toks, &["opacity", "alpha", "mask", "cutout"])
        && has_any_token(&toks, &["clip", "cutoff", "threshold", "opacity"]))
        || (toks.last().map(String::as_str) == Some("opacity") && !has_token(&toks, "subsurface"))
    {
        if out.opacity_mask_clip.is_none() && (0.01..=0.99).contains(&raw_val) {
            out.opacity_mask_clip = Some(sanitize_f32(raw_val, 0.01, 0.99, 0.333));
        }
        return;
    }

    // Roughness (direct or min/max)
    if (has_token(&toks, "rough") || token_affix_match(&toks, "roughness"))
        && !has_any_token(&toks, &["layer2", "layer3"])
    {
        if has_token(&toks, "min") {
            if out.roughness_min.is_none() && (0.0..=1.0).contains(&raw_val) {
                out.roughness_min = Some(sanitize_f32(raw_val, 0.04, 1.0, 0.2));
            }
        } else if has_token(&toks, "max") {
            if out.roughness_max.is_none() && (0.0..=1.0).contains(&raw_val) {
                out.roughness_max = Some(sanitize_f32(raw_val, 0.04, 1.0, 0.9));
            }
        } else if out.roughness.is_none()
            && (0.0..=1.0).contains(&raw_val)
            && !has_any_token(&toks, &["contrast", "bias"])
        {
            out.roughness = Some(sanitize_f32(raw_val, 0.04, 1.0, 0.8));
        }
        return;
    }

    // Metallic
    if (has_token(&toks, "metal") || token_affix_match(&toks, "metallic") || token_affix_match(&toks, "metalness"))
        && !has_any_token(&toks, &["layer2", "layer3"])
    {
        if out.metallic.is_none() && (0.0..=1.0).contains(&raw_val) {
            out.metallic = Some(sanitize_f32(raw_val, 0.0, 1.0, 0.0));
        }
        return;
    }

    // AO
    if (has_token(&toks, "ao") || token_affix_match(&toks, "occlusion")) && !has_any_token(&toks, &["layer2", "layer3"])
    {
        if out.ao.is_none() && (0.0..=1.0).contains(&raw_val) {
            out.ao = Some(sanitize_f32(raw_val, 0.0, 1.0, 1.0));
        }
        return;
    }

    // Base UV tiling
    if has_any_token(&toks, &["tiling", "uvtiling", "uvscale"]) || (has_token(&toks, "uv") && has_token(&toks, "scale"))
    {
        if out.uv_tiling_scale.is_none() && raw_val > 0.0 {
            out.uv_tiling_scale = Some(sanitize_f32(raw_val, 0.01, 256.0, 1.0));
        }
    }
}

fn collect_name_tokens(snapshot: &RawUeMaterialSnapshot) -> Vec<String> {
    let mut all = tokenize_ident(&snapshot.material_name);
    for parent in &snapshot.parent_chain {
        all.extend(tokenize_ident(parent));
    }
    all
}

fn has_foliage_semantics(name_tokens: &[String], snapshot: &RawUeMaterialSnapshot) -> bool {
    snapshot.shading_model == UeShadingModel::TwoSidedFoliage
        || has_any_token(
            name_tokens,
            &[
                "foliage", "leaf", "leaves", "frond", "canopy", "palm", "grass", "fern", "bush",
                "vine", "shrub", "hedge", "tree", "pine", "kelp", "seaweed", "algae", "moss",
            ],
        )
        // Split-camel names (`MI_SeaWeed07` -> `sea` + `weed07`) and compound tokens.
        || has_any_word_match(
            name_tokens,
            &["foliage", "canopy", "seaweed", "leaves", "algae", "shrub", "hedge"],
        )
}

fn has_triplanar_semantics(name_tokens: &[String]) -> bool {
    has_token(name_tokens, "triplanar")
        || (has_token(name_tokens, "world") && has_any_token(name_tokens, &["aligned", "align"]))
        || (has_any_token(name_tokens, &["cliff", "megastructure", "basalt", "cave"])
            && has_prefix_token(name_tokens, &["world", "tri"]))
}

fn has_wetness_semantics(name_tokens: &[String], snapshot: &RawUeMaterialSnapshot) -> bool {
    snapshot.shading_model == UeShadingModel::Water
        || has_any_token(
            name_tokens,
            &[
                "wet", "wetness", "rain", "puddle", "shore", "beach", "swamp", "water", "coral", "reef",
            ],
        )
}

/// Universally translates any UE5 `RawUeMaterialSnapshot` into a standardized GPU PBR descriptor
/// and 7-channel bindless texture assignment.
pub fn translate_material(snapshot: &RawUeMaterialSnapshot) -> TranslatedMaterial {
    // 1. Resolve static switches with child-shadows-parent priority (deterministic sort).
    let mut all_switches: Vec<StaticSwitchEntry> =
        Vec::with_capacity(snapshot.static_switches.len() + snapshot.layered_static_switches.len());
    for (k, &v) in &snapshot.static_switches {
        all_switches.push(StaticSwitchEntry::new(k.clone(), v, 0));
    }
    for entry in &snapshot.layered_static_switches {
        if entry.override_enabled {
            all_switches.push(entry.clone());
        }
    }
    all_switches.sort_by(|a, b| {
        a.chain_depth
            .cmp(&b.chain_depth)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });

    let mut seen_switches: HashSet<String> = HashSet::new();
    let mut gates = SwitchGates::default();
    for sw in &all_switches {
        let key = sw.name.to_ascii_lowercase();
        if seen_switches.insert(key) {
            apply_switch_gate(&mut gates, &sw.name, sw.value);
        }
    }

    // 2. Resolve texture slots with child-shadows-parent priority and deterministic ordering.
    let mut sorted_tex: Vec<&TextureSlot> = snapshot.texture_slots.iter().collect();
    sorted_tex.sort_by(|a, b| {
        a.chain_depth
            .cmp(&b.chain_depth)
            .then_with(|| {
                a.param_name
                    .to_ascii_lowercase()
                    .cmp(&b.param_name.to_ascii_lowercase())
            })
            .then_with(|| a.asset_path.cmp(&b.asset_path))
            .then_with(|| a.texture_id.cmp(&b.texture_id))
    });

    let mut seen_tex_params: HashSet<String> = HashSet::new();
    let mut active_textures: Vec<&TextureSlot> = Vec::with_capacity(sorted_tex.len());
    for slot in sorted_tex {
        if !slot.param_name.is_empty() {
            let key = slot.param_name.to_ascii_lowercase();
            if !seen_tex_params.insert(key) {
                continue; // Shadowed by child MI override!
            }
        }
        active_textures.push(slot);
    }

    // Score each active non-placeholder texture slot across all 7 canonical bindless channels.
    struct ScoredCandidate<'a> {
        slot_idx: usize,
        slot: &'a TextureSlot,
        /// Informational total (raw + depth bonus) recorded on the resolved binding.
        score: i32,
        raw_score: i32,
        chain_depth: u8,
        swizzle: OrmChannelSwizzle,
    }

    // UE parent-chain semantics are depth-dominant: a child texture binding for a role
    // always beats a parent binding for the same role, however the parameters are named.
    // Name strength only breaks ties within the same chain depth.
    fn consider_candidate<'a>(
        target: &mut Option<ScoredCandidate<'a>>,
        slot_idx: usize,
        slot: &'a TextureSlot,
        raw_score: i32,
        depth_bonus: i32,
        swizzle: OrmChannelSwizzle,
    ) {
        if raw_score > 0 {
            let replace = match target {
                None => true,
                Some(prev) => {
                    slot.chain_depth < prev.chain_depth
                        || (slot.chain_depth == prev.chain_depth && raw_score > prev.raw_score)
                }
            };
            if replace {
                *target = Some(ScoredCandidate {
                    slot_idx,
                    slot,
                    score: raw_score + depth_bonus,
                    raw_score,
                    chain_depth: slot.chain_depth,
                    swizzle,
                });
            }
        }
    }

    let mut best_albedo: Option<ScoredCandidate<'_>> = None;
    let mut best_normal: Option<ScoredCandidate<'_>> = None;
    let mut best_detail_normal: Option<ScoredCandidate<'_>> = None;
    let mut best_orm: Option<ScoredCandidate<'_>> = None;
    let mut best_emissive: Option<ScoredCandidate<'_>> = None;
    let mut best_subsurface: Option<ScoredCandidate<'_>> = None;
    let mut best_alpha_mask: Option<ScoredCandidate<'_>> = None;

    let mut saw_wetness_tex = false;

    for (slot_idx, &slot) in active_textures.iter().enumerate() {
        let p_toks = tokenize_ident(&slot.param_name);
        let a_toks = tokenize_ident(&slot.asset_path);
        let asset_lower = extract_asset_leaf(&slot.asset_path).to_ascii_lowercase();

        if has_any_token(&p_toks, &["wet", "wetness", "rain", "puddle"])
            || has_any_token(&a_toks, &["wet", "wetness", "rain", "puddle"])
        {
            saw_wetness_tex = true;
        }

        if is_placeholder_texture(&a_toks, &asset_lower) {
            continue;
        }

        let depth_bonus = if slot.chain_depth == u8::MAX {
            -20 // Untyped ReferencedDefaultTextures fallback
        } else {
            (16i32 - i32::from(slot.chain_depth.min(16))) * 6
        };

        let alb_s = score_albedo(slot, &p_toks, &a_toks);
        consider_candidate(
            &mut best_albedo,
            slot_idx,
            slot,
            alb_s,
            depth_bonus,
            OrmChannelSwizzle::Orm,
        );

        let nrm_s = score_normal_common(slot, &p_toks, &a_toks, false);
        consider_candidate(
            &mut best_normal,
            slot_idx,
            slot,
            nrm_s,
            depth_bonus,
            OrmChannelSwizzle::Orm,
        );

        let det_nrm_s = score_normal_common(slot, &p_toks, &a_toks, true);
        consider_candidate(
            &mut best_detail_normal,
            slot_idx,
            slot,
            det_nrm_s,
            depth_bonus,
            OrmChannelSwizzle::Orm,
        );

        let (orm_s, orm_swizzle) = score_orm(slot, &p_toks, &a_toks);
        consider_candidate(&mut best_orm, slot_idx, slot, orm_s, depth_bonus, orm_swizzle);

        let em_s = score_emissive(slot, &p_toks, &a_toks);
        consider_candidate(
            &mut best_emissive,
            slot_idx,
            slot,
            em_s,
            depth_bonus,
            OrmChannelSwizzle::Orm,
        );

        let sss_s = score_subsurface(slot, &p_toks, &a_toks);
        consider_candidate(
            &mut best_subsurface,
            slot_idx,
            slot,
            sss_s,
            depth_bonus,
            OrmChannelSwizzle::Orm,
        );

        let alpha_s = score_alpha_mask(slot, &p_toks, &a_toks);
        consider_candidate(
            &mut best_alpha_mask,
            slot_idx,
            slot,
            alpha_s,
            depth_bonus,
            OrmChannelSwizzle::Orm,
        );
    }

    // Prevent the exact same texture slot from claiming both primary Normal and DetailNormal.
    if let (Some(n), Some(d)) = (&best_normal, &best_detail_normal) {
        if n.slot_idx == d.slot_idx {
            let detail_wins =
                d.chain_depth < n.chain_depth || (d.chain_depth == n.chain_depth && d.raw_score >= n.raw_score);
            if detail_wins {
                best_normal = None;
            } else {
                best_detail_normal = None;
            }
        }
    }

    // Prevent the same texture slot from double-claiming two mutually exclusive roles
    // (e.g., an unlabeled texture with ambiguous tokens). Keep the highest-scoring role.
    let mut claimed_slots: HashMap<usize, (u8, i32)> = HashMap::new();
    let mut register_claim = |cand: &mut Option<ScoredCandidate<'_>>, _role: &'static str| {
        if let Some(c) = cand {
            if let Some(&(prev_depth, prev_raw)) = claimed_slots.get(&c.slot_idx) {
                if c.chain_depth > prev_depth || (c.chain_depth == prev_depth && c.raw_score <= prev_raw) {
                    *cand = None;
                    return;
                }
            }
            claimed_slots.insert(c.slot_idx, (c.chain_depth, c.raw_score));
        }
    };
    register_claim(&mut best_albedo, "albedo");
    register_claim(&mut best_normal, "normal");
    register_claim(&mut best_orm, "orm");
    register_claim(&mut best_emissive, "emissive");
    register_claim(&mut best_subsurface, "subsurface");
    register_claim(&mut best_detail_normal, "detail_normal");
    register_claim(&mut best_alpha_mask, "alpha_mask");

    // Apply StaticSwitchParameter disable gates (e.g., child MI turned off master's UseEmissive).
    if gates.use_normal == Some(false) {
        best_normal = None;
    }
    if gates.use_detail_normal == Some(false) {
        best_detail_normal = None;
    }
    if gates.use_orm == Some(false) {
        best_orm = None;
    }
    if gates.use_emissive == Some(false) {
        best_emissive = None;
    }
    if gates.use_subsurface == Some(false) {
        best_subsurface = None;
    }
    if gates.use_alpha_mask == Some(false) {
        best_alpha_mask = None;
    }

    let to_resolved = |c: &ScoredCandidate<'_>, vt_layer: u8| ResolvedChannelTexture {
        texture_id: c.slot.texture_id,
        param_name: c.slot.param_name.clone(),
        asset_path: c.slot.asset_path.clone(),
        pixel_format: c.slot.pixel_format,
        srgb: c.slot.srgb,
        width: c.slot.width,
        height: c.slot.height,
        vt_layer,
        score: c.score,
    };

    let mut channels = ResolvedTextureChannels {
        albedo: best_albedo.as_ref().map(|c| to_resolved(c, 0)),
        normal: best_normal.as_ref().map(|c| to_resolved(c, 0)),
        orm: best_orm.as_ref().map(|c| to_resolved(c, 0)),
        emissive: best_emissive.as_ref().map(|c| to_resolved(c, 0)),
        subsurface: best_subsurface.as_ref().map(|c| to_resolved(c, 0)),
        detail_normal: best_detail_normal.as_ref().map(|c| to_resolved(c, 0)),
        alpha_mask: best_alpha_mask.as_ref().map(|c| to_resolved(c, 0)),
    };

    let mut orm_swizzle = best_orm.as_ref().map(|c| c.swizzle).unwrap_or(OrmChannelSwizzle::Orm);

    // Multi-layer Virtual Texture auto-routing (matches Track A `cache_tex.rs` lines 329-353).
    if let Some(alb_cand) = &best_albedo {
        if alb_cand.slot.is_virtual_texture && alb_cand.slot.vt_layers.len() >= 2 {
            for (layer_idx, &fmt) in alb_cand.slot.vt_layers.iter().enumerate().skip(1).take(4) {
                if fmt.is_bc5_normal() && channels.normal.is_none() && gates.use_normal != Some(false) {
                    let mut n = to_resolved(alb_cand, layer_idx as u8);
                    n.pixel_format = fmt;
                    n.srgb = Some(false);
                    channels.normal = Some(n);
                } else if fmt.is_packed_mask_capable() && channels.orm.is_none() && gates.use_orm != Some(false) {
                    let mut o = to_resolved(alb_cand, layer_idx as u8);
                    o.pixel_format = fmt;
                    o.srgb = Some(false);
                    channels.orm = Some(o);
                    orm_swizzle = OrmChannelSwizzle::Orm;
                }
            }
        }
    }

    // 3. Resolve Vector + DoubleVector parameters with child-shadows-parent priority.
    struct UnifiedVec<'a> {
        name: &'a str,
        value: [f32; 4],
        chain_depth: u8,
    }
    let mut vecs: Vec<UnifiedVec<'_>> =
        Vec::with_capacity(snapshot.vector_params.len() + snapshot.double_vector_params.len());
    for v in &snapshot.vector_params {
        vecs.push(UnifiedVec {
            name: &v.name,
            value: v.value,
            chain_depth: v.chain_depth,
        });
    }
    for dv in &snapshot.double_vector_params {
        vecs.push(UnifiedVec {
            name: &dv.name,
            value: [
                dv.value[0] as f32,
                dv.value[1] as f32,
                dv.value[2] as f32,
                dv.value[3] as f32,
            ],
            chain_depth: dv.chain_depth,
        });
    }
    vecs.sort_by(|a, b| {
        a.chain_depth
            .cmp(&b.chain_depth)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });

    let mut seen_vecs: HashSet<String> = HashSet::new();
    // `(rgb, name_score, chain_depth)` per role. Resolution is depth-dominant like the
    // texture/scalar paths: the closest MI in the parent chain that binds a tint for a
    // role wins, even when a deeper ancestor's parameter has a stronger name. Name
    // strength only breaks ties at equal depth.
    let mut foliage_tint: Option<([f32; 3], i32, u8)> = None;
    let mut color_tint: Option<([f32; 3], i32, u8)> = None;
    let mut subsurface_color: Option<([f32; 3], i32, u8)> = None;
    let mut emissive_color: Option<([f32; 3], i32, u8)> = None;

    for v in &vecs {
        let key = v.name.to_ascii_lowercase();
        if !seen_vecs.insert(key) {
            continue;
        }
        let Some((role, base_score)) = classify_vector_param(v.name) else {
            continue;
        };
        let max_c = match role {
            VectorRole::EmissiveColor => 64.0,
            _ => 4.0,
        };
        if !v.value.iter().all(|x| x.is_finite() && *x >= 0.0 && *x <= max_c) {
            continue;
        }
        let rgb = [
            sanitize_f32(v.value[0], 0.0, max_c, 0.0),
            sanitize_f32(v.value[1], 0.0, max_c, 0.0),
            sanitize_f32(v.value[2], 0.0, max_c, 0.0),
        ];
        if (rgb[0] + rgb[1] + rgb[2]) <= 0.01 {
            continue;
        }
        let slot = match role {
            VectorRole::FoliageTint => &mut foliage_tint,
            VectorRole::BaseColorTint => &mut color_tint,
            VectorRole::SubsurfaceColor => &mut subsurface_color,
            VectorRole::EmissiveColor => &mut emissive_color,
        };
        let better = match slot.as_ref() {
            None => true,
            Some((_, prev_score, prev_depth)) => {
                v.chain_depth < *prev_depth || (v.chain_depth == *prev_depth && base_score > *prev_score)
            }
        };
        if better {
            *slot = Some((rgb, base_score, v.chain_depth));
        }
    }

    // 4. Resolve Scalar parameters with child-shadows-parent priority.
    let mut sorted_scalars = snapshot.scalar_params.iter().collect::<Vec<_>>();
    sorted_scalars.sort_by(|a, b| {
        a.chain_depth
            .cmp(&b.chain_depth)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });
    let mut seen_scalars: HashSet<String> = HashSet::new();
    let mut scalars = ResolvedScalars::default();
    for sc in sorted_scalars {
        let key = sc.name.to_ascii_lowercase();
        if seen_scalars.insert(key) {
            apply_scalar_semantic(&mut scalars, &sc.name, sc.value);
        }
    }

    // 5. Synthesize MaterialFeatureFlags and sanitized GPU scalar parameters.
    let name_tokens = collect_name_tokens(snapshot);
    let is_foliage = has_foliage_semantics(&name_tokens, snapshot);
    let is_unlit = snapshot.shading_model == UeShadingModel::Unlit;

    let mut flags = MaterialFeatureFlags::NONE;
    if channels.albedo.is_some() {
        flags.insert(MaterialFeatureFlags::HAS_ALBEDO_TEX);
    }
    if let Some(n) = &channels.normal {
        flags.insert(MaterialFeatureFlags::HAS_NORMAL_TEX);
        if n.pixel_format.is_bc5_normal() {
            flags.insert(MaterialFeatureFlags::NORMAL_IS_BC5);
        }
    }
    if channels.orm.is_some() {
        flags.insert(MaterialFeatureFlags::HAS_ORM_TEX);
    }
    if channels.emissive.is_some() {
        flags.insert(MaterialFeatureFlags::HAS_EMISSIVE_TEX);
    }
    if channels.subsurface.is_some() {
        flags.insert(MaterialFeatureFlags::HAS_SUBSURFACE_TEX);
        flags.insert(MaterialFeatureFlags::HAS_SUBSURFACE);
    }
    if let Some(dn) = &channels.detail_normal {
        flags.insert(MaterialFeatureFlags::DETAIL_NORMAL);
        if dn.pixel_format.is_bc5_normal() {
            flags.insert(MaterialFeatureFlags::DETAIL_NORMAL_IS_BC5);
        }
    }
    if channels.alpha_mask.is_some() {
        flags.insert(MaterialFeatureFlags::HAS_ALPHA_MASK_TEX);
    }

    if is_foliage {
        flags.insert(MaterialFeatureFlags::TWO_SIDED_FOLIAGE);
        flags.insert(MaterialFeatureFlags::TWO_SIDED);
        if gates.use_subsurface != Some(false) {
            flags.insert(MaterialFeatureFlags::HAS_SUBSURFACE);
        }
    }
    if snapshot.two_sided {
        flags.insert(MaterialFeatureFlags::TWO_SIDED);
    }
    if snapshot.shading_model == UeShadingModel::Subsurface
        || ((subsurface_color.is_some() || scalars.subsurface_strength.is_some_and(|s| s > 0.0))
            && gates.use_subsurface != Some(false))
    {
        flags.insert(MaterialFeatureFlags::HAS_SUBSURFACE);
    }
    if gates.use_subsurface == Some(false) {
        flags.remove(MaterialFeatureFlags::HAS_SUBSURFACE);
        flags.remove(MaterialFeatureFlags::HAS_SUBSURFACE_TEX);
    }

    let alpha_masked = (snapshot.blend_mode == UeBlendMode::Masked
        || channels.alpha_mask.is_some()
        || gates.use_alpha_mask == Some(true))
        && gates.use_alpha_mask != Some(false)
        && !snapshot.blend_mode.is_translucent_family();
    if alpha_masked {
        flags.insert(MaterialFeatureFlags::ALPHA_MASKED);
        if is_foliage {
            flags.insert(MaterialFeatureFlags::ALPHA_TO_COVERAGE);
        }
    }
    if snapshot.blend_mode.is_translucent_family() {
        flags.insert(MaterialFeatureFlags::TRANSLUCENT);
    }

    let triplanar = match gates.use_triplanar {
        Some(v) => v,
        None => scalars.saw_triplanar_hint || has_triplanar_semantics(&name_tokens),
    };
    if triplanar {
        flags.insert(MaterialFeatureFlags::TRIPLANAR_WORLD_ALIGNED);
    }

    let wind_wpo = match gates.use_wind {
        Some(v) => v,
        None => scalars.saw_wind_hint || is_foliage,
    };
    if wind_wpo {
        flags.insert(MaterialFeatureFlags::WIND_WPO);
    }

    let clear_coat_enabled = match gates.use_clear_coat {
        Some(v) => v,
        None => snapshot.shading_model == UeShadingModel::ClearCoat || scalars.saw_clear_coat_hint,
    };
    if clear_coat_enabled {
        flags.insert(MaterialFeatureFlags::CLEAR_COAT);
    }

    if is_unlit {
        flags.insert(MaterialFeatureFlags::UNLIT);
    }

    let wetness_enabled = match gates.use_wetness {
        Some(v) => v,
        None => scalars.saw_wetness_hint || saw_wetness_tex || has_wetness_semantics(&name_tokens, snapshot),
    };
    if wetness_enabled {
        flags.insert(MaterialFeatureFlags::WETNESS_RESPONSE);
    }

    // Final sanitized colors & PBR scalars. The foliage/base role winner is chosen by
    // parent-chain depth first (then name score), so a child base tint authored on a
    // rock MI beats a deeper foliage-role default inherited from a shared master.
    let base_tint = if gates.use_color_tint == Some(false) {
        [1.0, 1.0, 1.0]
    } else {
        match (&foliage_tint, &color_tint) {
            (Some((frgb, fscore, fdepth)), Some((crgb, cscore, cdepth))) => {
                if *cdepth < *fdepth || (*cdepth == *fdepth && *cscore > *fscore) {
                    *crgb
                } else {
                    *frgb
                }
            }
            (Some((frgb, _, _)), None) => *frgb,
            (None, Some((crgb, _, _))) => *crgb,
            (None, None) => [1.0, 1.0, 1.0],
        }
    };

    let opacity_clip = sanitize_f32(
        scalars.opacity_mask_clip.unwrap_or(snapshot.opacity_mask_clip),
        0.01,
        0.99,
        0.333,
    );

    let metallic = sanitize_f32(scalars.metallic.unwrap_or(0.0), 0.0, 1.0, 0.0);
    let default_roughness = if snapshot.shading_model == UeShadingModel::Water {
        0.08
    } else if is_foliage {
        0.58
    } else if metallic > 0.5 {
        0.30
    } else {
        0.82
    };
    let inferred_roughness = scalars
        .roughness
        .or_else(|| match (scalars.roughness_min, scalars.roughness_max) {
            (Some(lo), Some(hi)) => Some(0.5 * (lo + hi)),
            (Some(lo), None) => Some(lo),
            (None, Some(hi)) => Some(hi),
            (None, None) => None,
        });
    let roughness = sanitize_f32(
        inferred_roughness.unwrap_or(default_roughness),
        0.04,
        1.0,
        default_roughness,
    );
    let ao = sanitize_f32(scalars.ao.unwrap_or(1.0), 0.0, 1.0, 1.0);
    let normal_strength = sanitize_f32(scalars.normal_strength.unwrap_or(1.0), 0.0, 4.0, 1.0);

    let (emissive_rgb, emissive_intensity) = if gates.use_emissive == Some(false) {
        ([0.0, 0.0, 0.0], 0.0)
    } else {
        let rgb = emissive_color
            .map(|(c, _, _)| c)
            .unwrap_or(if channels.emissive.is_some() {
                [1.0, 1.0, 1.0]
            } else {
                [0.0, 0.0, 0.0]
            });
        let has_em = channels.emissive.is_some() || emissive_color.is_some();
        let default_int = if has_em { 1.0 } else { 0.0 };
        let intensity = sanitize_f32(
            scalars.emissive_intensity.unwrap_or(default_int),
            0.0,
            64.0,
            default_int,
        );
        (rgb, intensity)
    };

    let (sss_rgb, sss_strength) = if !flags.contains(MaterialFeatureFlags::HAS_SUBSURFACE) {
        ([0.0, 0.0, 0.0], 0.0)
    } else {
        let rgb = subsurface_color.map(|(c, _, _)| c).unwrap_or(if is_foliage {
            [0.42, 0.62, 0.16]
        } else {
            [0.85, 0.35, 0.25]
        });
        let default_sss = if is_foliage { 0.62 } else { 0.38 };
        let strength = sanitize_f32(
            scalars.subsurface_strength.unwrap_or(default_sss),
            0.0,
            4.0,
            default_sss,
        );
        (rgb, strength)
    };

    let detail_scale = sanitize_f32(scalars.detail_normal_scale.unwrap_or(8.0), 0.01, 256.0, 8.0);
    let detail_strength = if flags.contains(MaterialFeatureFlags::DETAIL_NORMAL) {
        sanitize_f32(scalars.detail_normal_strength.unwrap_or(0.5), 0.0, 2.0, 0.5)
    } else {
        0.0
    };
    let triplanar_scale = sanitize_f32(scalars.triplanar_world_scale.unwrap_or(0.5), 0.0001, 100.0, 0.5);
    let wind_strength = if flags.contains(MaterialFeatureFlags::WIND_WPO) {
        sanitize_f32(scalars.wind_wpo_strength.unwrap_or(0.18), 0.0, 4.0, 0.18)
    } else {
        0.0
    };

    let clear_coat = if flags.contains(MaterialFeatureFlags::CLEAR_COAT) {
        sanitize_f32(scalars.clear_coat.unwrap_or(0.65), 0.0, 1.0, 0.65)
    } else {
        0.0
    };
    let clear_coat_roughness = sanitize_f32(scalars.clear_coat_roughness.unwrap_or(0.10), 0.04, 1.0, 0.10);
    let wetness_response = if flags.contains(MaterialFeatureFlags::WETNESS_RESPONSE) {
        sanitize_f32(scalars.wetness_response.unwrap_or(0.65), 0.0, 1.0, 0.65)
    } else {
        0.0
    };
    let uv_tiling_scale = sanitize_f32(scalars.uv_tiling_scale.unwrap_or(1.0), 0.01, 256.0, 1.0);

    let vt_layers_pack = pack_vt_layers(
        channels.albedo.as_ref().map(|c| c.vt_layer).unwrap_or(0),
        channels.normal.as_ref().map(|c| c.vt_layer).unwrap_or(0),
        channels.orm.as_ref().map(|c| c.vt_layer).unwrap_or(0),
        channels.emissive.as_ref().map(|c| c.vt_layer).unwrap_or(0),
    );

    let mut gpu = UniversalMaterialGpu {
        tex_primary: [crate::descriptor::INVALID_TEXTURE_INDEX; 4],
        tex_secondary: [
            crate::descriptor::INVALID_TEXTURE_INDEX,
            crate::descriptor::INVALID_TEXTURE_INDEX,
            crate::descriptor::INVALID_TEXTURE_INDEX,
            pack_blend_and_shading(snapshot.blend_mode, snapshot.shading_model),
        ],
        flags_and_swizzle: [flags.bits(), orm_swizzle.pack_u32(), vt_layers_pack, 0],
        base_color_alpha_clip: [base_tint[0], base_tint[1], base_tint[2], opacity_clip],
        pbr_scalars: [roughness, metallic, ao, normal_strength],
        emissive_color_intensity: [emissive_rgb[0], emissive_rgb[1], emissive_rgb[2], emissive_intensity],
        subsurface_color_strength: [sss_rgb[0], sss_rgb[1], sss_rgb[2], sss_strength],
        detail_triplanar_wind: [detail_scale, detail_strength, triplanar_scale, wind_strength],
        coat_wetness_uv: [clear_coat, clear_coat_roughness, wetness_response, uv_tiling_scale],
    };
    let hash = gpu.content_hash();
    gpu.flags_and_swizzle[3] = (hash & 0xFFFF_FFFF) as u32;

    TranslatedMaterial {
        material_id: snapshot.material_id,
        material_name: snapshot.material_name.clone(),
        blend_mode: snapshot.blend_mode,
        shading_model: snapshot.shading_model,
        channels,
        orm_swizzle,
        feature_flags: flags,
        switch_gates: gates,
        gpu,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizer_splits_camelcase_acronyms_and_ue_paths() {
        assert_eq!(tokenize_ident("RoughMetalAO_Map"), vec!["rough", "metal", "ao", "map"]);
        assert_eq!(tokenize_ident("ModNormMap"), vec!["mod", "norm", "map"]);
        assert_eq!(
            tokenize_ident("/Game/Mods/Crystal/T_WarmBorder_Cliff_D.T_WarmBorder_Cliff_D"),
            vec!["t", "warm", "border", "cliff", "d"]
        );
        assert_eq!(tokenize_ident("WorldScale_CM"), vec!["world", "scale", "cm"]);
        assert_eq!(tokenize_ident("HDRBoost"), vec!["hdr", "boost"]);
    }

    #[test]
    fn orm_swizzle_inference_handles_acronyms_word_order_and_single_channel() {
        let check = |param: &str, asset: &str, fmt: TexturePixelFormat| {
            detect_orm_swizzle(
                &tokenize_ident(param),
                strip_asset_prefix(&tokenize_ident(asset)),
                fmt,
                TextureCompression::Default,
            )
        };
        assert_eq!(
            check("ORM", "T_Rock_ORM", TexturePixelFormat::Bc1),
            OrmChannelSwizzle::Orm
        );
        assert_eq!(
            check("Mask", "T_Cliff_ORD", TexturePixelFormat::Bc1),
            OrmChannelSwizzle::Ord
        );
        assert_eq!(
            check("MRAO_Map", "T_Armor_PBR", TexturePixelFormat::Bc7),
            OrmChannelSwizzle::Mrao
        );
        assert_eq!(
            check("RoughMetalAO_Map", "T_Mod_Packed", TexturePixelFormat::Bc7),
            OrmChannelSwizzle::Rmo
        );
        assert_eq!(
            check("MetalRoughAO", "T_Cyber_PBR", TexturePixelFormat::Bc7),
            OrmChannelSwizzle::Mrao
        );
        assert_eq!(
            check("RoughnessMap", "T_Wood_R", TexturePixelFormat::Bc4),
            OrmChannelSwizzle::SingleChannelRoughness
        );
        assert_eq!(
            check("MetallicMap", "T_Iron_M", TexturePixelFormat::Bc4),
            OrmChannelSwizzle::SingleChannelMetallic
        );
        assert_eq!(
            check("AmbientOcclusion", "T_Cave_AO", TexturePixelFormat::G8),
            OrmChannelSwizzle::SingleChannelAo
        );
    }

    #[test]
    fn sanitize_f32_strips_nan_inf_and_neg_zero() {
        assert_eq!(sanitize_f32(f32::NAN, 0.0, 1.0, 0.5), 0.5);
        assert_eq!(sanitize_f32(f32::INFINITY, 0.0, 1.0, 0.5), 0.5);
        assert_eq!(sanitize_f32(f32::NEG_INFINITY, 0.0, 1.0, 0.5), 0.5);
        assert_eq!(sanitize_f32(-0.0, 0.0, 1.0, 0.5).to_bits(), 0.0f32.to_bits());
        assert_eq!(sanitize_f32(2.5, 0.0, 1.0, 0.5), 1.0);
    }

    #[test]
    fn static_switch_disables_inherited_channels_and_tints() {
        let snap = RawUeMaterialSnapshot::new("MI_Gated_Test")
            .with_switch("UseNormal", false)
            .with_switch("UseORM", false)
            .with_switch("UseColorTint", false)
            .with_switch("UseSubsurface", false)
            .with_shading_model(UeShadingModel::Subsurface)
            .with_vector("BaseColorTint", [0.2, 0.9, 0.1, 1.0])
            .with_texture(TextureSlot::new(
                "BaseColor",
                "T_Test_D",
                1,
                TexturePixelFormat::Bc7,
                Some(true),
                512,
                512,
            ))
            .with_texture(TextureSlot::new(
                "Normal",
                "T_Test_N",
                2,
                TexturePixelFormat::Bc5,
                Some(false),
                512,
                512,
            ))
            .with_texture(TextureSlot::new(
                "ORM",
                "T_Test_ORM",
                3,
                TexturePixelFormat::Bc1,
                Some(false),
                512,
                512,
            ));

        let t = translate_material(&snap);
        assert!(t.channels.albedo.is_some());
        assert!(t.channels.normal.is_none());
        assert!(t.channels.orm.is_none());
        assert!(!t.feature_flags.contains(MaterialFeatureFlags::HAS_NORMAL_TEX));
        assert!(!t.feature_flags.contains(MaterialFeatureFlags::HAS_ORM_TEX));
        assert!(!t.feature_flags.contains(MaterialFeatureFlags::HAS_SUBSURFACE));
        assert_eq!(t.gpu.base_color_alpha_clip[0..3], [1.0, 1.0, 1.0]);
    }

    #[test]
    fn disabled_static_switch_override_is_ignored_and_referenced_defaults_work_as_fallback() {
        let mut snap = RawUeMaterialSnapshot::new("MI_Fallback_Test");
        // override_enabled = false should NOT disable emissive!
        snap.layered_static_switches.push(StaticSwitchEntry {
            name: "UseEmissive".to_string(),
            value: false,
            override_enabled: false,
            chain_depth: 0,
        });
        // Untyped ReferencedDefaultTextures fallback (param_name = "", chain_depth = u8::MAX)
        snap.texture_slots.push(
            TextureSlot::new("", "T_CaveWall_D", 50, TexturePixelFormat::Bc7, Some(true), 512, 512).with_depth(u8::MAX),
        );
        snap.texture_slots.push(
            TextureSlot::new(
                "",
                "T_CaveWall_Emissive",
                51,
                TexturePixelFormat::Bc1,
                Some(true),
                512,
                512,
            )
            .with_depth(u8::MAX),
        );

        let t = translate_material(&snap);
        assert_eq!(t.channels.albedo.as_ref().map(|c| c.texture_id), Some(50));
        assert_eq!(t.channels.emissive.as_ref().map(|c| c.texture_id), Some(51));
        assert!(t.feature_flags.contains(MaterialFeatureFlags::HAS_EMISSIVE_TEX));
    }

    const WARM_SANDSTONE: [f32; 4] = [0.92, 0.58, 0.30, 1.0];
    const WARM_RGB: [f32; 3] = [0.92, 0.58, 0.30];
    const GREY_DEFAULT: [f32; 4] = [0.85, 0.85, 0.85, 1.0];

    fn base_tint_of(snap: &RawUeMaterialSnapshot) -> [f32; 3] {
        let t = translate_material(snap);
        [
            t.gpu.base_color_alpha_clip[0],
            t.gpu.base_color_alpha_clip[1],
            t.gpu.base_color_alpha_clip[2],
        ]
    }

    #[test]
    fn mi_shared_rocks_child_rockcolor_beats_parent_basecolortint_default() {
        // Child MI authors its warm sandstone tint under `RockColor`; the parent master
        // carries a neutral-grey default under the stronger-named `BaseColorTint`.
        // UE semantics: the child override must win regardless of parameter-name strength.
        let snap = RawUeMaterialSnapshot::new("MI_Shared_Rocks")
            .with_parent_chain(["MI_Rocks_Base", "M_Rock_WorldAligned_Master"])
            .with_vector_at_depth("RockColor", WARM_SANDSTONE, 0)
            .with_vector_at_depth("BaseColorTint", GREY_DEFAULT, 1);
        assert_eq!(base_tint_of(&snap), WARM_RGB);
    }

    #[test]
    fn mi_shared_rocks_parent_tint_inherited_when_child_silent() {
        let snap = RawUeMaterialSnapshot::new("MI_Shared_Rocks")
            .with_parent_chain(["MI_Rocks_Base", "M_Rock_WorldAligned_Master"])
            .with_vector_at_depth("RockTint", WARM_SANDSTONE, 1);
        assert_eq!(base_tint_of(&snap), WARM_RGB);

        // Same-name child override still shadows the parent (dedup path).
        let snap = RawUeMaterialSnapshot::new("MI_Shared_Rocks")
            .with_vector_at_depth("RockColor", WARM_SANDSTONE, 0)
            .with_vector_at_depth("RockColor", GREY_DEFAULT, 1);
        assert_eq!(base_tint_of(&snap), WARM_RGB);

        // DoubleVector parent tint inherited through the unified vector path.
        let snap =
            RawUeMaterialSnapshot::new("MI_Shared_Rocks").with_double_vector("RockColor", [0.92, 0.58, 0.30, 1.0]);
        // `with_double_vector` records depth 0; move it to the parent layer manually.
        let mut snap = snap;
        snap.double_vector_params[0].chain_depth = 1;
        assert_eq!(base_tint_of(&snap), WARM_RGB);
    }

    #[test]
    fn child_base_tint_beats_parent_foliage_tint_across_roles() {
        // Cross-role depth dominance: a child rock tint must beat a deeper parent
        // foliage-role tint instead of losing to unconditional foliage priority.
        let snap = RawUeMaterialSnapshot::new("MI_Shared_Rocks")
            .with_vector_at_depth("RockColor", WARM_SANDSTONE, 0)
            .with_vector_at_depth("FoliageTint", [0.4, 0.8, 0.3, 1.0], 2);
        assert_eq!(base_tint_of(&snap), WARM_RGB);
    }

    #[test]
    fn tint_aliases_bind_as_base_tint() {
        for name in [
            "Tint",
            "Color",
            "ColorTint",
            "TintColor",
            "Tint01",
            "Color01",
            "Tint_01",
            "RockColor",
            "RockTint",
            "RockTint01",
            "SandColor",
            "SandTint",
            "StoneColor",
            "CliffTint",
            "AlbedoTint",
            "AlbedoColor",
            "DiffuseColor",
            "DiffuseTint",
            "BaseColor",
            "BaseColorTint",
            "TopLayerTint",
            "LayerColor",
            "MainColor",
            "PrimaryTint",
            "rockcolor",
            "colortint",
            "albedotint",
            "sandtint",
            "diffusecolor",
        ] {
            let snap = RawUeMaterialSnapshot::new("MI_Shared_Rocks").with_vector(name, WARM_SANDSTONE);
            assert_eq!(base_tint_of(&snap), WARM_RGB, "alias `{name}` must bind as base tint");
        }
    }

    #[test]
    fn auxiliary_tint_aliases_stay_rejected() {
        for name in [
            "ShadowTint",
            "SpecularColor",
            "DetailTint",
            "WetTint",
            "SnowTint",
            "MossTint",
            "FogColor",
            "FresnelTint",
        ] {
            let snap = RawUeMaterialSnapshot::new("MI_Shared_Rocks").with_vector(name, WARM_SANDSTONE);
            assert_eq!(
                base_tint_of(&snap),
                [1.0, 1.0, 1.0],
                "auxiliary alias `{name}` must not become the base tint"
            );
        }
    }

    #[test]
    fn wet_sand_and_snow_albedo_strong_signals_override_soft_reject() {
        for name in ["WetSandTint", "SnowAlbedo", "WetLeafTint"] {
            let snap = RawUeMaterialSnapshot::new("MI_Shared_Rocks").with_vector(name, WARM_SANDSTONE);
            assert_eq!(
                base_tint_of(&snap),
                WARM_RGB,
                "strong-signal alias `{name}` must override the soft reject"
            );
        }
    }

    #[test]
    fn foliage_tint_aliases_bind_for_cut_surface_and_seaweed() {
        let snap = RawUeMaterialSnapshot::new("MI_cut_surface_FoliageInteraction")
            .with_vector_at_depth("LeafColor", [0.35, 0.72, 0.22, 1.0], 0)
            .with_vector_at_depth("BaseColorTint", GREY_DEFAULT, 1);
        assert_eq!(base_tint_of(&snap), [0.35, 0.72, 0.22]);

        let snap = RawUeMaterialSnapshot::new("MI_SeaWeed07").with_vector("SeaweedTint", [0.30, 0.68, 0.40, 1.0]);
        let t = translate_material(&snap);
        assert_eq!(
            [
                t.gpu.base_color_alpha_clip[0],
                t.gpu.base_color_alpha_clip[1],
                t.gpu.base_color_alpha_clip[2]
            ],
            [0.30, 0.68, 0.40]
        );
        assert!(
            t.feature_flags.contains(MaterialFeatureFlags::TWO_SIDED_FOLIAGE),
            "MI_SeaWeed07 must resolve foliage semantics from its name"
        );
    }

    #[test]
    fn parent_chain_scalar_child_roughness_wins_over_parent() {
        let snap = RawUeMaterialSnapshot::new("MI_Shared_Rocks")
            .with_scalar_at_depth("RockRoughness", 0.35, 0)
            .with_scalar_at_depth("Roughness", 0.95, 1);
        let t = translate_material(&snap);
        assert!((t.gpu.pbr_scalars[0] - 0.35).abs() < 1e-5);

        let snap = RawUeMaterialSnapshot::new("MI_Shared_Rocks")
            .with_scalar_at_depth("SandRoughness", 0.62, 0)
            .with_scalar_at_depth("Roughness", 0.95, 1);
        let t = translate_material(&snap);
        assert!((t.gpu.pbr_scalars[0] - 0.62).abs() < 1e-5);
    }

    #[test]
    fn child_texture_binding_same_role_beats_parent_regardless_of_param_name_strength() {
        let snap = RawUeMaterialSnapshot::new("MI_Shared_Rocks")
            .with_texture(
                TextureSlot::new(
                    "Tex0",
                    "T_Rock_01_Albedo",
                    7001,
                    TexturePixelFormat::Bc7,
                    Some(true),
                    1024,
                    1024,
                )
                .with_depth(0),
            )
            .with_texture(
                TextureSlot::new(
                    "BaseColor",
                    "T_GreyRock_D",
                    7002,
                    TexturePixelFormat::Bc7,
                    Some(true),
                    1024,
                    1024,
                )
                .with_depth(2),
            );
        let t = translate_material(&snap);
        assert_eq!(
            t.channels.albedo.as_ref().map(|c| c.texture_id),
            Some(7001),
            "child albedo binding must beat the stronger-named parent binding"
        );
    }
}
