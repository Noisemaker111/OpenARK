//! Material shading translation: `ark-material-bridge` translation,
//! cached material info construction, and per-instance tint/shading.

use ark_material_bridge::{
    translate_material, MaterialFeatureFlags, OrmChannelSwizzle, RawUeMaterialSnapshot, TextureCompression,
    TexturePixelFormat, TextureSlot, TranslatedMaterial, UeBlendMode, UeShadingModel,
};
use ark_ue_bridge::live_mesh::material_vt::{
    OrmChannelLayout, OrmChannelSummary, ResolvedMaterialPbr, ShadingModelKind,
};
use ark_ue_bridge::live_mesh::{BlendModeKind, PixelFormatKind};
use ark_vk_renderer::live::LiveInstance;

use super::super::cache_mesh::CachedMeshMeta;
use super::super::Affine;
use super::recover::RecoveredMaterialExtras;
use super::{channel_tex_key, CachedMaterialInfo, EMISSIVE_TEX_KEY_BIT, NORMAL_TEX_KEY_BIT, ORM_TEX_KEY_BIT};

pub(in super::super) struct MaterialBridgeChannels {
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
pub(in super::super) fn translate_resolved_material(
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

#[allow(clippy::too_many_arguments)]
pub(super) fn build_cached_material_info(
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

pub(in super::super) fn build_instance_shading(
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
