//! ASE UE 4.5 POD conversion: pixel-format/blend mapping, material PBR translation, landscape weightmap/heightmap, and skeletal LOD0 decode.

use super::*;

/// Maps PDB-verified UE 4.5 `EPixelFormat` (`ShooterGame.pdb`) into `PixelFormatKind`.
///
/// Notable UE 4.5 vs UE 5.8 differences:
/// - `23` = `PF_BC5` (UE 5.8 uses `21`)
/// - `39` = `PF_BC4` (UE 5.8 uses `20`, and `39` in UE 5.8 is `PF_BC7`)
#[inline]
pub(crate) const fn map_ue45_pixel_format(epf: u32) -> Option<PixelFormatKind> {
    match epf {
        2 => Some(PixelFormatKind::Bgra8),   // PF_B8G8R8A8
        3 | 27 => Some(PixelFormatKind::G8), // PF_G8 / PF_A8
        4 => Some(PixelFormatKind::G16),     // PF_G16
        5 => Some(PixelFormatKind::Bc1),     // PF_DXT1
        6 => Some(PixelFormatKind::Bc2),     // PF_DXT3
        7 => Some(PixelFormatKind::Bc3),     // PF_DXT5
        23 => Some(PixelFormatKind::Bc5),    // PF_BC5
        37 => Some(PixelFormatKind::Rgba8),  // PF_R8G8B8A8
        39 => Some(PixelFormatKind::Bc4),    // PF_BC4
        _ => None,
    }
}

#[inline]
pub(super) const fn map_pixel_format_to_bridge(fmt: Option<PixelFormatKind>) -> TexturePixelFormat {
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

#[inline]
pub(super) const fn map_ue45_blend_mode(raw: u8) -> BlendModeKind {
    match raw {
        0 => BlendModeKind::Opaque,
        1 => BlendModeKind::Masked,
        _ => BlendModeKind::Translucent,
    }
}

#[inline]
const fn map_ue45_shading_model(raw: u8) -> ShadingModelKind {
    match raw {
        0 => ShadingModelKind::Unlit,
        1 => ShadingModelKind::DefaultLit,
        2 | 3 | 5 => ShadingModelKind::Subsurface,
        4 => ShadingModelKind::ClearCoat,
        6 => ShadingModelKind::TwoSidedFoliage,
        other => ShadingModelKind::Other(other),
    }
}

#[inline]
fn finite_rgba(c: [f32; 4]) -> Option<[f32; 4]> {
    c.iter().all(|v| v.is_finite()).then_some(c)
}

#[inline]
fn sanitize_positive_f32(v: f32) -> Option<f32> {
    (v.is_finite() && v >= 0.0).then_some(v)
}

/// Converts an ASE UE 4.5 [`AseMaterialPbrPod`] + optional resident texture metadata through
/// [`ark_material_bridge::translate_material`] into a 144-byte [`UniversalMaterialGpu`] descriptor
/// and [`CachedMaterialInfo`] matching ASA's exact PBR pipeline.
#[allow(clippy::too_many_arguments)]
pub(crate) fn translate_ase_material_pod(
    pod: &AseMaterialPbrPod,
    textures: &HashMap<u64, CachedAseTexture>,
    orm_summary: Option<OrmChannelSummary>,
    emissive_mean: Option<[f32; 3]>,
    has_albedo: bool,
    has_normal: bool,
    has_orm: bool,
    has_emissive: bool,
    universal_slot: u32,
    gpu_material_bind_key: u64,
) -> (TranslatedMaterial, CachedMaterialInfo) {
    let blend_mode = map_ue45_blend_mode(pod.blend_mode);
    let shading_model = map_ue45_shading_model(pod.shading_model);
    let is_foliage = shading_model == ShadingModelKind::TwoSidedFoliage || blend_mode == BlendModeKind::Masked;
    let skip_material = blend_mode == BlendModeKind::Translucent;
    let two_sided = pod.two_sided != 0 || is_foliage;
    let clip = if pod.opacity_mask_clip_value.is_finite() {
        pod.opacity_mask_clip_value.clamp(0.0, 1.0)
    } else {
        0.3333
    };

    let mut snap = ark_material_bridge::RawUeMaterialSnapshot::new(format!("ASE_Mat_{:#x}", pod.material_ptr))
        .with_id(pod.material_ptr)
        .with_blend_mode(UeBlendMode::from_ue_raw(pod.blend_mode))
        .with_shading_model(UeShadingModel::from_ue_raw(pod.shading_model))
        .with_two_sided(two_sided)
        .with_opacity_mask_clip(clip);

    let base_color = if (pod.param_flags & ASE_MAT_HAS_BASE_COLOR_TINT) != 0 {
        finite_rgba(pod.base_color_tint)
    } else {
        None
    };
    if let Some(c) = base_color {
        snap = snap.with_vector("BaseColor", c);
    }

    let subsurface_color = if (pod.param_flags & ASE_MAT_HAS_SUBSURFACE_COLOR) != 0 {
        finite_rgba(pod.subsurface_color)
    } else if is_foliage {
        Some([0.42, 0.62, 0.16, 1.0])
    } else {
        None
    };
    if let Some(c) = subsurface_color {
        snap = snap.with_vector("SubsurfaceColor", c);
    }

    let emissive_color = if (pod.param_flags & ASE_MAT_HAS_EMISSIVE_COLOR) != 0 {
        finite_rgba(pod.emissive_color)
    } else {
        emissive_mean.map(|rgb| [rgb[0], rgb[1], rgb[2], 1.0])
    };
    if let Some(c) = emissive_color {
        snap = snap.with_vector("EmissiveColor", c);
    }

    let roughness_override = if (pod.param_flags & ASE_MAT_HAS_ROUGHNESS_SCALAR) != 0 {
        sanitize_positive_f32(pod.roughness_scalar).map(|v| v.clamp(0.0, 1.0))
    } else {
        None
    };
    if let Some(r) = roughness_override.or_else(|| orm_summary.map(|s| s.mean_roughness)) {
        snap = snap.with_scalar("Roughness", r);
    }

    let metallic_override = if (pod.param_flags & ASE_MAT_HAS_METALLIC_SCALAR) != 0 {
        sanitize_positive_f32(pod.metallic_scalar).map(|v| v.clamp(0.0, 1.0))
    } else {
        None
    };
    if let Some(m) = metallic_override.or_else(|| orm_summary.map(|s| s.mean_metallic)) {
        snap = snap.with_scalar("Metallic", m);
    }

    if let Some(sum) = orm_summary {
        snap = snap.with_scalar("AO", sum.mean_ao);
    }

    let emissive_intensity_override = if (pod.param_flags & ASE_MAT_HAS_EMISSIVE_INTENSITY) != 0 {
        sanitize_positive_f32(pod.emissive_intensity)
    } else {
        None
    };
    if let Some(ei) = emissive_intensity_override {
        snap = snap.with_scalar("EmissiveIntensity", ei);
    }

    let normal_strength_override = if (pod.param_flags & ASE_MAT_HAS_NORMAL_STRENGTH) != 0 {
        sanitize_positive_f32(pod.normal_strength).map(|v| v.clamp(0.0, 4.0))
    } else {
        None
    };
    if let Some(ns) = normal_strength_override {
        snap = snap.with_scalar("NormalStrength", ns);
    }

    let tex_dims_and_fmt = |ptr: u64| -> ([u32; 2], TexturePixelFormat, TextureCompression) {
        if let Some(t) = textures.get(&ptr) {
            (
                [t.pod.mip_size_x.max(t.pod.size_x), t.pod.mip_size_y.max(t.pod.size_y)],
                map_pixel_format_to_bridge(t.pixel_format),
                TextureCompression::from_ue_raw(t.pod.compression_settings),
            )
        } else {
            ([0, 0], TexturePixelFormat::Unknown, TextureCompression::Default)
        }
    };

    let (albedo_dims, albedo_fmt, _) = tex_dims_and_fmt(pod.albedo_texture_ptr);
    if has_albedo && pod.albedo_texture_ptr != 0 {
        snap = snap.with_texture(TextureSlot::new(
            "BaseColor",
            format!("T_ASE_Albedo_{:#x}_D", pod.albedo_texture_ptr),
            pod.albedo_texture_ptr,
            albedo_fmt,
            Some(true),
            albedo_dims[0],
            albedo_dims[1],
        ));
    }

    if has_normal && pod.normal_texture_ptr != 0 {
        let (ndims, nfmt, _) = tex_dims_and_fmt(pod.normal_texture_ptr);
        let n_key = channel_tex_key(pod.normal_texture_ptr, NORMAL_TEX_KEY_BIT, 0);
        snap = snap.with_texture(
            TextureSlot::new(
                "Normal",
                format!("T_ASE_Normal_{:#x}_N", pod.normal_texture_ptr),
                n_key,
                nfmt,
                Some(false),
                ndims[0],
                ndims[1],
            )
            .with_compression(TextureCompression::Normalmap),
        );
    }

    if has_orm && pod.orm_texture_ptr != 0 {
        let (odims, ofmt, _) = tex_dims_and_fmt(pod.orm_texture_ptr);
        let o_key = channel_tex_key(pod.orm_texture_ptr, ORM_TEX_KEY_BIT, 0);
        snap = snap.with_texture(
            TextureSlot::new(
                "ORM",
                format!("T_ASE_ORM_{:#x}_ORM", pod.orm_texture_ptr),
                o_key,
                ofmt,
                Some(false),
                odims[0],
                odims[1],
            )
            .with_compression(TextureCompression::Masks),
        );
    }

    if has_emissive && pod.emissive_texture_ptr != 0 {
        let (edims, efmt, _) = tex_dims_and_fmt(pod.emissive_texture_ptr);
        let e_key = channel_tex_key(pod.emissive_texture_ptr, EMISSIVE_TEX_KEY_BIT, 0);
        snap = snap.with_texture(TextureSlot::new(
            "Emissive",
            format!("T_ASE_Emissive_{:#x}_E", pod.emissive_texture_ptr),
            e_key,
            efmt,
            Some(true),
            edims[0],
            edims[1],
        ));
    }

    if pod.subsurface_texture_ptr != 0 {
        let (sdims, sfmt, _) = tex_dims_and_fmt(pod.subsurface_texture_ptr);
        snap = snap.with_texture(TextureSlot::new(
            "Subsurface",
            format!("T_ASE_SSS_{:#x}", pod.subsurface_texture_ptr),
            pod.subsurface_texture_ptr,
            sfmt,
            Some(true),
            sdims[0],
            sdims[1],
        ));
    }

    let mut translated = translate_material(&snap);
    let mut flags = translated.feature_flags;
    if has_albedo && pod.albedo_texture_ptr != 0 {
        flags.insert(MaterialFeatureFlags::HAS_ALBEDO_TEX);
    } else {
        flags.remove(MaterialFeatureFlags::HAS_ALBEDO_TEX);
    }
    if has_normal && pod.normal_texture_ptr != 0 {
        flags.insert(MaterialFeatureFlags::HAS_NORMAL_TEX);
    } else {
        flags.remove(MaterialFeatureFlags::HAS_NORMAL_TEX);
    }
    if has_orm && pod.orm_texture_ptr != 0 {
        flags.insert(MaterialFeatureFlags::HAS_ORM_TEX);
    } else {
        flags.remove(MaterialFeatureFlags::HAS_ORM_TEX);
    }
    if has_emissive && pod.emissive_texture_ptr != 0 {
        flags.insert(MaterialFeatureFlags::HAS_EMISSIVE_TEX);
    } else {
        flags.remove(MaterialFeatureFlags::HAS_EMISSIVE_TEX);
    }
    flags.remove(MaterialFeatureFlags::HAS_SUBSURFACE_TEX);
    flags.remove(MaterialFeatureFlags::HAS_ALPHA_MASK_TEX);
    if is_foliage {
        flags.insert(MaterialFeatureFlags::TWO_SIDED_FOLIAGE);
        flags.insert(MaterialFeatureFlags::TWO_SIDED);
        flags.insert(MaterialFeatureFlags::HAS_SUBSURFACE);
        if translated.gpu.subsurface_color_strength[3] <= 0.01 {
            translated.gpu.subsurface_color_strength = [0.42, 0.62, 0.16, 0.62];
        }
        if has_albedo {
            flags.insert(MaterialFeatureFlags::ALPHA_MASKED);
            flags.insert(MaterialFeatureFlags::ALPHA_TO_COVERAGE);
        }
    }
    translated.feature_flags = flags;
    translated.gpu.flags_and_swizzle[0] = flags.bits();
    translated.gpu.flags_and_swizzle[1] = translated.orm_swizzle.pack_u32();

    let default_roughness = if is_foliage { 0.58 } else { 0.84 };
    let roughness = roughness_override
        .or_else(|| orm_summary.map(|s| s.mean_roughness))
        .unwrap_or(default_roughness)
        .clamp(0.08, 0.98);
    let metallic = metallic_override
        .or_else(|| orm_summary.map(|s| s.mean_metallic))
        .unwrap_or(0.0)
        .clamp(0.0, 1.0);
    let ao = orm_summary.map(|s| s.mean_ao).unwrap_or(1.0);
    let subsurface = if is_foliage || shading_model == ShadingModelKind::TwoSidedFoliage {
        0.62
    } else if shading_model == ShadingModelKind::Subsurface || subsurface_color.is_some() {
        0.35
    } else {
        0.0
    };
    let emissive_intensity = emissive_intensity_override.unwrap_or(if has_emissive || emissive_color.is_some() {
        1.0
    } else {
        0.0
    });
    let normal_strength = normal_strength_override.unwrap_or(1.0);

    let info = CachedMaterialInfo {
        blend_mode,
        two_sided,
        opacity_mask_clip: clip,
        base_color,
        albedo_texture_ptr: pod.albedo_texture_ptr,
        has_gpu_texture: has_albedo,
        skip_material,
        is_foliage,
        is_obelisk: false,
        shading_model,
        normal_texture_ptr: pod.normal_texture_ptr,
        normal_vt_layer: None,
        orm_texture_ptr: pod.orm_texture_ptr,
        orm_vt_layer: None,
        orm_layout: OrmChannelLayout::Orm,
        emissive_texture_ptr: pod.emissive_texture_ptr,
        subsurface_texture_ptr: pod.subsurface_texture_ptr,
        has_normal_texture: has_normal,
        has_orm_texture: has_orm,
        has_emissive_texture: has_emissive,
        albedo_dims,
        albedo_is_vt: false,
        color_tint: base_color,
        foliage_tint: if is_foliage { base_color } else { None },
        subsurface_color,
        emissive_color,
        roughness,
        metallic,
        ao,
        subsurface,
        emissive_intensity,
        normal_strength,
        universal_slot,
        universal_flags: translated.feature_flags.bits(),
        orm_swizzle: translated.orm_swizzle,
        gpu_material_bind_key,
    };

    (translated, info)
}

// ---------------------------------------------------------------------------
// 4. Semantic Landscape Weightmap Splat & Heightmap Mesh Synthesis
// ---------------------------------------------------------------------------

#[inline]
pub(super) const fn fnv1a_64_const(s: &str) -> u64 {
    let bytes = s.as_bytes();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut i = 0;
    while i < bytes.len() {
        h ^= bytes[i] as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
        i += 1;
    }
    h
}

/// Classifies an ASE [`AseLandscapeLayerPod`] into one of the 4 canonical semantic terrain
/// channels (`0=DrySand/Pebbles, 1=WetSand, 2=Grass/Dirt, 3=Rock/Cliff/Snow`) using well-known
/// ARK/UE4 FNV-1a layer name hashes first, then `LayerUsageDebugColor` heuristics, then a
/// deterministic slot fallback.
pub(crate) fn classify_ase_landscape_layer_channel(
    layer: &AseLandscapeLayerPod,
    layer_index: usize,
) -> (usize, String) {
    const KNOWN_LAYERS: &[(&str, LandscapeLayerKind)] = &[
        ("Sand", LandscapeLayerKind::DrySand),
        ("sand", LandscapeLayerKind::DrySand),
        ("DrySand", LandscapeLayerKind::DrySand),
        ("BeachSand", LandscapeLayerKind::DrySand),
        ("Beach", LandscapeLayerKind::DrySand),
        ("Pebbles", LandscapeLayerKind::Pebbles),
        ("BeachPebbles", LandscapeLayerKind::Pebbles),
        ("WetSand", LandscapeLayerKind::WetSand),
        ("wet_sand", LandscapeLayerKind::WetSand),
        ("Shoreline", LandscapeLayerKind::WetSand),
        ("Underwater", LandscapeLayerKind::WetSand),
        ("Grass", LandscapeLayerKind::Grass),
        ("grass", LandscapeLayerKind::Grass),
        ("Meadow", LandscapeLayerKind::Grass),
        ("Jungle", LandscapeLayerKind::Grass),
        ("Dirt", LandscapeLayerKind::Dirt),
        ("dirt", LandscapeLayerKind::Dirt),
        ("Mud", LandscapeLayerKind::Dirt),
        ("Soil", LandscapeLayerKind::Dirt),
        ("ForestFloor", LandscapeLayerKind::Dirt),
        ("Rock", LandscapeLayerKind::Rock),
        ("rock", LandscapeLayerKind::Rock),
        ("Cliff", LandscapeLayerKind::Rock),
        ("CliffRock", LandscapeLayerKind::Rock),
        ("Mountain", LandscapeLayerKind::Rock),
        ("Snow", LandscapeLayerKind::Snow),
        ("snow", LandscapeLayerKind::Snow),
    ];
    for &(name, kind) in KNOWN_LAYERS {
        if layer.layer_name_hash == fnv1a_64_const(name) {
            return (kind.semantic_rgba_channel(), name.to_string());
        }
    }

    // Use `ULandscapeLayerInfoObject::LayerUsageDebugColor` when authored to a non-neutral color.
    let [r, g, b, _] = layer.debug_color;
    let valid_color = r.is_finite() && g.is_finite() && b.is_finite();
    let is_neutral_white = (r - 1.0).abs() < 1e-3 && (g - 1.0).abs() < 1e-3 && (b - 1.0).abs() < 1e-3;
    let is_neutral_black = r <= 1e-3 && g <= 1e-3 && b <= 1e-3;
    if valid_color && !is_neutral_white && !is_neutral_black {
        let ch = if g > r * 1.15 && g > b * 1.15 {
            2 // Grass/foliage green
        } else if b > r * 1.15 && b >= g * 0.9 {
            1 // WetSand / shoreline blue-cyan
        } else if r > 0.6 && g > 0.45 && b < 0.45 {
            0 // DrySand warm tan/yellow
        } else {
            3 // Rock/cliff/snow neutral/cool
        };
        return (ch, format!("ASE_Layer_{layer_index}_{:#x}", layer.layer_name_hash));
    }

    (
        layer_index % 4,
        format!("ASE_Layer_{layer_index}_{:#x}", layer.layer_name_hash),
    )
}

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

/// Builds a normalized 4-channel semantic landscape weightmap splat (`R=DrySand/Pebbles,
/// G=WetSand, B=Grass/Dirt, A=Rock/Cliff`, `R+G+B+A == 255` at every texel) from an ASE
/// [`AseLandscapeSurfacePod`], its [`AseLandscapeLayerPod`] slice, and resident ASE textures.
pub(crate) fn build_ase_landscape_weightmap_splat(
    surface: &AseLandscapeSurfacePod,
    layers: &[AseLandscapeLayerPod],
    textures: &HashMap<u64, CachedAseTexture>,
) -> Option<CachedAseWeightmapSplat> {
    if layers.is_empty() {
        return None;
    }
    let active_layers = &layers[..layers.len().min(MAX_WEIGHTMAP_LAYERS)];

    // Decode each referenced weightmap texture once.
    let mut decoded_tex: HashMap<u64, (u32, u32, Vec<u8>)> = HashMap::new();
    let mut layer_entries: Vec<(u64, usize, usize, String)> = Vec::with_capacity(active_layers.len());
    for (idx, layer) in active_layers.iter().enumerate() {
        let tex_ptr = if layer.weightmap_texture_ptr != 0 {
            layer.weightmap_texture_ptr
        } else {
            surface
                .weightmap_texture_ptrs
                .get(layer.texture_index as usize)
                .copied()
                .unwrap_or(0)
        };
        let (sem_ch, name) = classify_ase_landscape_layer_channel(layer, idx);
        if tex_ptr != 0 && !decoded_tex.contains_key(&tex_ptr) {
            if let Some(cached) = textures.get(&tex_ptr) {
                if let Some(mip) = cached.as_mip_data() {
                    if let Some(rgba) = decode_mip_to_rgba8(&mip) {
                        decoded_tex.insert(tex_ptr, (mip.width, mip.height, rgba));
                    }
                }
            }
        }
        layer_entries.push((tex_ptr, usize::from(layer.texture_channel.min(3)), sem_ch, name));
    }

    let readable_texture_count = decoded_tex.len() as u32;
    if readable_texture_count == 0 {
        return None;
    }

    let first_dim = decoded_tex.values().next().map(|&(w, h, _)| w.max(h)).unwrap_or(64);
    let comp_quads = if surface.component_size_quads > 0 {
        surface.component_size_quads as u32
    } else {
        first_dim.saturating_sub(1).max(1)
    };
    let out_dim = (comp_quads + 1).clamp(2, 256);
    let num_sub = surface.num_subsections.max(1) as usize;
    let sub_quads = if surface.subsection_size_quads > 0 {
        surface.subsection_size_quads as usize
    } else {
        (comp_quads as usize / num_sub).max(1)
    };
    let has_valid_scale_bias = surface.weightmap_scale_bias.iter().all(|v| v.is_finite())
        && surface.weightmap_scale_bias[0] > 0.0
        && surface.weightmap_scale_bias[1] > 0.0;

    let mut semantic_splat_rgba8 = vec![0u8; (out_dim as usize) * (out_dim as usize) * 4];
    let inv_max = 1.0 / f64::from((out_dim - 1).max(1));
    for y in 0..out_dim {
        let v_norm = f64::from(y) * inv_max;
        let qy = v_norm * f64::from(comp_quads);
        for x in 0..out_dim {
            let u_norm = f64::from(x) * inv_max;
            let qx = u_norm * f64::from(comp_quads);
            let mut sem_w = [0.0f32; MAX_WEIGHTMAP_LAYERS];
            for &(tex_ptr, src_ch, sem_ch, _) in &layer_entries {
                let Some((tw, th, rgba)) = decoded_tex.get(&tex_ptr) else {
                    continue;
                };
                let (px, py, min_x, max_x, min_y, max_y) = if has_valid_scale_bias {
                    map_weightmap_subsection_texel(
                        qx,
                        qy,
                        sub_quads,
                        num_sub,
                        surface.weightmap_scale_bias,
                        surface.weightmap_subsection_offset,
                        *tw as usize,
                        *th as usize,
                    )
                } else {
                    let mx = (*tw as usize).saturating_sub(1);
                    let my = (*th as usize).saturating_sub(1);
                    (u_norm * mx as f64, v_norm * my as f64, 0, mx, 0, my)
                };
                let w = sample_rgba8_channel_clamped(rgba, *tw as usize, src_ch, px, py, min_x, max_x, min_y, max_y);
                sem_w[sem_ch] += w;
            }
            let q = quantize_normalized_weights_u8(&sem_w, 4);
            let off = ((y as usize) * (out_dim as usize) + (x as usize)) * 4;
            semantic_splat_rgba8[off] = q[0];
            semantic_splat_rgba8[off + 1] = q[1];
            semantic_splat_rgba8[off + 2] = q[2];
            semantic_splat_rgba8[off + 3] = q[3];
        }
    }

    let layer_names = layer_entries.into_iter().map(|(_, _, _, n)| n).collect();
    Some(CachedAseWeightmapSplat {
        width: out_dim,
        height: out_dim,
        semantic_splat_rgba8,
        layer_names,
        readable_texture_count,
        gpu_uploaded: false,
    })
}

/// Builds a `LiveVertex` terrain mesh from a resident ASE heightmap texture (`BGRA8` / `RGBA8` / `G16`)
/// using UE4/UE5's identical 16-bit height encoding `(h16 - 32768) / 128`.
pub(super) fn build_ase_landscape_heightmap_mesh(
    surface: &AseLandscapeSurfacePod,
    textures: &HashMap<u64, CachedAseTexture>,
) -> Option<(Vec<LiveVertex>, Vec<u32>, [f32; 3], [f32; 3])> {
    let cached = textures.get(&surface.heightmap_texture_ptr)?;
    let mip = cached.as_mip_data()?;
    if !matches!(
        mip.format,
        PixelFormatKind::Bgra8 | PixelFormatKind::Rgba8 | PixelFormatKind::G16
    ) {
        return None;
    }
    let w = mip.width as usize;
    let h = mip.height as usize;
    let bpp = if mip.format == PixelFormatKind::G16 { 2 } else { 4 };
    if w < 2 || h < 2 || mip.bytes.len() < w * h * bpp {
        return None;
    }

    let comp_quads = surface.component_size_quads.clamp(1, 255) as usize;
    let step = (comp_quads / 64).max(1);
    let mut coords: Vec<usize> = (0..=comp_quads).step_by(step).collect();
    if *coords.last().unwrap_or(&0) != comp_quads {
        coords.push(comp_quads);
    }
    let n = coords.len();
    let has_sb = surface.heightmap_scale_bias.iter().all(|v| v.is_finite())
        && surface.heightmap_scale_bias[0] > 0.0
        && surface.heightmap_scale_bias[1] > 0.0;

    let sample_h = |qx: usize, qy: usize| -> f32 {
        let (tx, ty) = if has_sb {
            let u = (qx as f64) * surface.heightmap_scale_bias[0] + surface.heightmap_scale_bias[2];
            let v = (qy as f64) * surface.heightmap_scale_bias[1] + surface.heightmap_scale_bias[3];
            (
                ((u * w as f64).floor() as isize).clamp(0, (w - 1) as isize) as usize,
                ((v * h as f64).floor() as isize).clamp(0, (h - 1) as isize) as usize,
            )
        } else {
            ((qx * (w - 1)) / comp_quads, (qy * (h - 1)) / comp_quads)
        };
        let h16 = match mip.format {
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
        (f32::from(h16) - 32768.0) * (1.0 / 128.0)
    };

    let mut positions = Vec::with_capacity(n * n);
    let mut uvs = Vec::with_capacity(n * n);
    let mut min_local = [f32::INFINITY; 3];
    let mut max_local = [f32::NEG_INFINITY; 3];
    for &qy in &coords {
        for &qx in &coords {
            let z = sample_h(qx, qy);
            let p = [qx as f32, qy as f32, z];
            for k in 0..3 {
                min_local[k] = min_local[k].min(p[k]);
                max_local[k] = max_local[k].max(p[k]);
            }
            positions.push(p);
            uvs.push([
                (surface.section_base_x as f32 + qx as f32) * 0.25,
                (surface.section_base_y as f32 + qy as f32) * 0.25,
            ]);
        }
    }

    let mut verts = Vec::with_capacity(n * n);
    for iy in 0..n {
        let y0 = iy.saturating_sub(1);
        let y1 = (iy + 1).min(n - 1);
        let dy = (coords[y1] - coords[y0]).max(1) as f32;
        for ix in 0..n {
            let x0 = ix.saturating_sub(1);
            let x1 = (ix + 1).min(n - 1);
            let dx = (coords[x1] - coords[x0]).max(1) as f32;
            let dz_dx = (positions[iy * n + x1][2] - positions[iy * n + x0][2]) / dx;
            let dz_dy = (positions[y1 * n + ix][2] - positions[y0 * n + ix][2]) / dy;
            let mut nrm = [-dz_dx, -dz_dy, 1.0f32];
            let len = (nrm[0] * nrm[0] + nrm[1] * nrm[1] + nrm[2] * nrm[2]).sqrt();
            if len > 1e-6 {
                nrm[0] /= len;
                nrm[1] /= len;
                nrm[2] /= len;
            } else {
                nrm = [0.0, 0.0, 1.0];
            }
            verts.push(LiveVertex {
                pos: positions[iy * n + ix],
                normal: nrm,
                uv: uvs[iy * n + ix],
                tangent: ark_ue_bridge::live_mesh::orthonormal_tangent(nrm),
            });
        }
    }

    let mut indices = Vec::with_capacity((n - 1) * (n - 1) * 6);
    for iy in 0..(n - 1) {
        for ix in 0..(n - 1) {
            let i00 = (iy * n + ix) as u32;
            let i10 = i00 + 1;
            let i01 = ((iy + 1) * n + ix) as u32;
            let i11 = i01 + 1;
            indices.extend_from_slice(&[i00, i01, i10, i10, i01, i11]);
        }
    }

    let center = std::array::from_fn(|k| 0.5 * (min_local[k] + max_local[k]));
    let extent = std::array::from_fn(|k| 0.5 * (max_local[k] - min_local[k]));
    Some((verts, indices, center, extent))
}

// ---------------------------------------------------------------------------
// 5. UE 4.5 `AseSkeletalLod0Pod` GPU-Skin Vertex & Index Buffer Decoder
// ---------------------------------------------------------------------------

/// Decodes PDB-verified UE 4.5 `TGPUSkinVertexBase<0|1>` + `FMultiSizeIndexContainer` buffers
/// referenced by [`AseSkeletalLod0Pod`] into `LiveSkinnedVertex` + `u32` indices for GPU skinning.
pub(crate) fn decode_ase_skeletal_lod0<R: MemoryReader>(
    reader: &R,
    lod: &AseSkeletalLod0Pod,
) -> Option<(Vec<LiveSkinnedVertex>, Vec<u32>, [f32; 3], [f32; 3])> {
    if lod.vertex_data_ptr == 0
        || lod.index_data_ptr == 0
        || lod.num_vertices == 0
        || lod.index_count < 3
        || !matches!(lod.index_stride, 2 | 4)
    {
        return None;
    }
    let extra = lod.extra_bone_influences != 0;
    let pos_off: usize = if extra { 24 } else { 16 };
    let uv_off: usize = pos_off + 12;
    let uv_elem_bytes: usize = if lod.full_precision_uvs != 0 { 8 } else { 4 };
    let stride = lod.vertex_stride as usize;
    if stride < uv_off {
        return None;
    }

    let vcount = (lod.num_vertices as usize).min(65_536);
    let vb_bytes = vcount.checked_mul(stride)?;
    let mut raw_vb = vec![0u8; vb_bytes];
    if !reader.read_bytes(lod.vertex_data_ptr, &mut raw_vb) {
        return None;
    }

    let icount = ((lod.index_count as usize) / 3) * 3;
    let ib_bytes = icount.checked_mul(lod.index_stride as usize)?;
    let mut raw_ib = vec![0u8; ib_bytes];
    if !reader.read_bytes(lod.index_data_ptr, &mut raw_ib) {
        return None;
    }

    let mut indices = Vec::with_capacity(icount);
    if lod.index_stride == 2 {
        for chunk in raw_ib.chunks_exact(2) {
            let idx = u32::from(u16::from_le_bytes([chunk[0], chunk[1]]));
            if (idx as usize) >= vcount {
                return None;
            }
            indices.push(idx);
        }
    } else {
        for chunk in raw_ib.chunks_exact(4) {
            let idx = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            if (idx as usize) >= vcount {
                return None;
            }
            indices.push(idx);
        }
    }

    let has_uv0 = lod.num_tex_coords > 0 && stride >= uv_off + uv_elem_bytes;
    let mut vertices = Vec::with_capacity(vcount);
    let mut min_p = [f32::INFINITY; 3];
    let mut max_p = [f32::NEG_INFINITY; 3];

    for v in 0..vcount {
        let base = v * stride;
        let sl = &raw_vb[base..base + stride];

        // UE 4.5 `FPackedNormal` (`TangentZ` at +0x04): uint8 bias-128 -> `[-1, 1]`.
        let mut nrm = [
            f32::from(sl[4]) * (1.0 / 127.5) - 1.0,
            f32::from(sl[5]) * (1.0 / 127.5) - 1.0,
            f32::from(sl[6]) * (1.0 / 127.5) - 1.0,
        ];
        let nlen = (nrm[0] * nrm[0] + nrm[1] * nrm[1] + nrm[2] * nrm[2]).sqrt();
        if nlen > 1e-4 && nlen.is_finite() {
            nrm[0] /= nlen;
            nrm[1] /= nlen;
            nrm[2] /= nlen;
        } else {
            nrm = [0.0, 0.0, 1.0];
        }

        // Skinning influences: 4-bone (`+8..+12`, `+12..+16`) or 8-bone (`+8..+16`, `+16..+24`).
        let (joints, weights) = if !extra {
            let j = [u32::from(sl[8]), u32::from(sl[9]), u32::from(sl[10]), u32::from(sl[11])];
            let mut w = [
                f32::from(sl[12]) * (1.0 / 255.0),
                f32::from(sl[13]) * (1.0 / 255.0),
                f32::from(sl[14]) * (1.0 / 255.0),
                f32::from(sl[15]) * (1.0 / 255.0),
            ];
            let sum = w[0] + w[1] + w[2] + w[3];
            if sum > 1e-5 {
                let inv = 1.0 / sum;
                for x in &mut w {
                    *x *= inv;
                }
            } else {
                w = [1.0, 0.0, 0.0, 0.0];
            }
            (j, w)
        } else {
            // Select top-4 strongest weights from 8 influences and renormalize.
            let mut pairs: [(u8, u8); 8] = core::array::from_fn(|k| (sl[8 + k], sl[16 + k]));
            pairs.sort_unstable_by(|a, b| b.1.cmp(&a.1));
            let j = [
                u32::from(pairs[0].0),
                u32::from(pairs[1].0),
                u32::from(pairs[2].0),
                u32::from(pairs[3].0),
            ];
            let mut w = [
                f32::from(pairs[0].1) * (1.0 / 255.0),
                f32::from(pairs[1].1) * (1.0 / 255.0),
                f32::from(pairs[2].1) * (1.0 / 255.0),
                f32::from(pairs[3].1) * (1.0 / 255.0),
            ];
            let sum = w[0] + w[1] + w[2] + w[3];
            if sum > 1e-5 {
                let inv = 1.0 / sum;
                for x in &mut w {
                    *x *= inv;
                }
            } else {
                w = [1.0, 0.0, 0.0, 0.0];
            }
            (j, w)
        };

        let pos = [
            f32::from_le_bytes(sl[pos_off..pos_off + 4].try_into().ok()?),
            f32::from_le_bytes(sl[pos_off + 4..pos_off + 8].try_into().ok()?),
            f32::from_le_bytes(sl[pos_off + 8..pos_off + 12].try_into().ok()?),
        ];
        if !pos.iter().all(|v| v.is_finite()) {
            return None;
        }
        for k in 0..3 {
            min_p[k] = min_p[k].min(pos[k]);
            max_p[k] = max_p[k].max(pos[k]);
        }

        let uv = if has_uv0 {
            if lod.full_precision_uvs != 0 {
                let u = f32::from_le_bytes(sl[uv_off..uv_off + 4].try_into().ok()?);
                let v_coord = f32::from_le_bytes(sl[uv_off + 4..uv_off + 8].try_into().ok()?);
                [
                    if u.is_finite() { u } else { 0.0 },
                    if v_coord.is_finite() { v_coord } else { 0.0 },
                ]
            } else {
                let u = f16_to_f32(u16::from_le_bytes([sl[uv_off], sl[uv_off + 1]]));
                let v_coord = f16_to_f32(u16::from_le_bytes([sl[uv_off + 2], sl[uv_off + 3]]));
                [u, v_coord]
            }
        } else {
            [0.0, 0.0]
        };

        vertices.push(LiveSkinnedVertex {
            pos,
            normal: nrm,
            uv,
            tangent: ark_ue_bridge::live_mesh::orthonormal_tangent(nrm),
            joints,
            weights,
        });
    }

    let center = if min_p[0].is_finite() {
        std::array::from_fn(|k| 0.5 * (min_p[k] + max_p[k]))
    } else {
        lod.mesh_origin
    };
    let extent = if min_p[0].is_finite() {
        std::array::from_fn(|k| 0.5 * (max_p[k] - min_p[k]))
    } else {
        lod.mesh_extension
    };
    Some((vertices, indices, center, extent))
}
