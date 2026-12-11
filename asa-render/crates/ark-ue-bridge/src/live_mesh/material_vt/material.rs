//! `UMaterialInstance` parent-chain resolution: vector/scalar/texture parameters,
//! static switches, PBR material extraction.

use std::collections::HashSet;

use crate::extract::is_valid_user_range;
use crate::{globals, MemoryReader};

use super::scoring::*;
use super::*;
use crate::live_mesh::ism::{read_fname, read_object_name};
use crate::live_mesh::ResolvedMaterial;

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
