//! Persistent material metadata and non-VT + Virtual Texture (`FVirtualTextureBuiltData`) GPU texture cache.

use ark_ue_bridge::live_mesh::{
    read_texture2d_mip_ex, resolve_material, BlendModeKind, PixelFormatKind, ResolvedMaterial,
};
use ark_ue_bridge::RawProcessMemory;
use ark_vk_renderer::live::{LiveInstance, LiveTextureFormat, LiveTextureUpload};

use super::cache_mesh::CachedMeshMeta;
use super::{Affine, LiveState, MAX_TEXTURE_DIM};

#[derive(Clone)]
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
}

impl LiveState {
    pub(super) fn ensure_material(
        &mut self,
        mem: &RawProcessMemory,
        exe_base: u64,
        mat_ptr: u64,
    ) {
        if mat_ptr == 0 || self.materials.contains_key(&mat_ptr) {
            return;
        }
        let resolved: ResolvedMaterial = resolve_material(mem, exe_base, mat_ptr);
        let lower_mat = resolved.material_name.to_ascii_lowercase();
        let lower_tex = resolved.texture_name.to_ascii_lowercase();

        let skip_material = resolved.blend_mode == BlendModeKind::Translucent
            || is_volume_or_sky_name(&lower_mat)
            || is_volume_or_sky_name(&lower_tex);
        let is_foliage = resolved.blend_mode == BlendModeKind::Masked
            || is_foliage_keyword(&lower_mat)
            || is_foliage_keyword(&lower_tex);
        let is_obelisk = lower_mat.contains("obelisk") || lower_tex.contains("obelisk");

        let mut has_gpu_texture = false;
        let tex_ptr = resolved.albedo_texture_ptr;
        // Obelisk materials store RGB channel masks (not direct sRGB albedo); use clean metallic PBR on Obelisk!
        let allow_tex = !skip_material && tex_ptr != 0 && !is_obelisk;
        if allow_tex {
            if let Some(backend) = self.backend.as_mut() {
                if backend.has_texture(tex_ptr) {
                    has_gpu_texture = true;
                } else if self.texture_attempted.insert(tex_ptr) {
                    if let Some((mip, is_vt)) =
                        read_texture2d_mip_ex(mem, exe_base, tex_ptr, MAX_TEXTURE_DIM)
                    {
                        if let Some(live_fmt) = map_albedo_pixel_format(mip.format) {
                            has_gpu_texture = backend.upload_texture(
                                tex_ptr,
                                LiveTextureUpload {
                                    width: mip.width,
                                    height: mip.height,
                                    format: live_fmt,
                                    bytes: &mip.bytes,
                                },
                            );
                            if has_gpu_texture && is_vt {
                                self.vt_textures_decoded =
                                    self.vt_textures_decoded.saturating_add(1);
                            }
                        }
                    }
                }
            }
        }

        self.materials.insert(
            mat_ptr,
            CachedMaterialInfo {
                blend_mode: resolved.blend_mode,
                two_sided: resolved.two_sided || is_foliage,
                opacity_mask_clip: resolved.opacity_mask_clip,
                base_color: resolved.base_color,
                albedo_texture_ptr: tex_ptr,
                has_gpu_texture,
                skip_material,
                is_foliage,
                is_obelisk,
            },
        );
    }
}

pub(super) fn map_albedo_pixel_format(fmt: PixelFormatKind) -> Option<LiveTextureFormat> {
    match fmt {
        PixelFormatKind::Bgra8 => Some(LiveTextureFormat::Bgra8Srgb),
        PixelFormatKind::Rgba8 => Some(LiveTextureFormat::Rgba8Srgb),
        PixelFormatKind::Bc1 => Some(LiveTextureFormat::Bc1Srgb),
        PixelFormatKind::Bc2 => Some(LiveTextureFormat::Bc2Srgb),
        PixelFormatKind::Bc3 => Some(LiveTextureFormat::Bc3Srgb),
        PixelFormatKind::Bc7 => Some(LiveTextureFormat::Bc7Srgb),
        PixelFormatKind::G8
        | PixelFormatKind::G16
        | PixelFormatKind::Bc4
        | PixelFormatKind::Bc5 => None,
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
        "leaf", "leaves", "frond", "foliage", "fern", "bush", "grass", "canopy", "palm", "vine",
        "ivy", "shrub", "weed", "hedge", "plant", "reed", "kelp", "seaweed", "branch", "needle",
        "tree", "jungle", "flora", "clover", "moss", "bamboo",
    ] {
        if lower.contains(kw) {
            return true;
        }
    }
    false
}

pub(super) fn build_instance_shading(
    rows: Affine,
    meta: &CachedMeshMeta,
    mat: Option<&CachedMaterialInfo>,
    is_ism: bool,
) -> (LiveInstance, bool, bool, u64) {
    let has_tex = mat.is_some_and(|m| m.has_gpu_texture);
    let tex_key = if has_tex {
        mat.unwrap().albedo_texture_ptr
    } else {
        0
    };
    let is_foliage = mat.is_some_and(|m| m.is_foliage) || meta.is_foliage_name;
    let is_obelisk = mat.is_some_and(|m| m.is_obelisk) || meta.is_obelisk_name;
    let alpha_masked =
        has_tex && (mat.is_some_and(|m| m.blend_mode == BlendModeKind::Masked) || is_foliage);
    let two_sided = mat.is_some_and(|m| m.two_sided) || is_foliage;
    let alpha_clip = mat.map(|m| m.opacity_mask_clip).unwrap_or(0.333);

    let rgb = if has_tex {
        [1.0, 1.0, 1.0]
    } else if let Some(c) = mat.and_then(|m| m.base_color) {
        [
            c[0].clamp(0.03, 0.95),
            c[1].clamp(0.03, 0.95),
            c[2].clamp(0.03, 0.95),
        ]
    } else if is_obelisk {
        [0.58, 0.65, 0.72]
    } else if meta.is_rock_name {
        [0.62, 0.36, 0.14]
    } else if meta.is_bark_name {
        [0.24, 0.15, 0.08]
    } else if is_foliage {
        [0.14, 0.28, 0.05]
    } else if is_ism {
        [0.48, 0.30, 0.14]
    } else {
        [0.54, 0.34, 0.15]
    };

    let roughness = if is_obelisk {
        0.28
    } else if is_foliage {
        0.62
    } else {
        0.84
    };
    let metallic = if is_obelisk { 0.75 } else { 0.0 };
    let subsurface = if is_foliage { 0.55 } else { 0.0 };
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
