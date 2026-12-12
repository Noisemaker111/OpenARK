//! Persistent material metadata, multi-channel PBR (`Albedo`/`Normal`/`ORM`/`Emissive`/`Subsurface`)
//! cache, and non-VT + Virtual Texture (`FVirtualTextureBuiltData`) GPU texture upload cache.

mod classify;
mod decode;
mod live_state;
mod parallel;
mod recover;
mod shading;

#[cfg(test)]
mod tests_classify;
#[cfg(test)]
mod tests_pbr;

use std::collections::{HashMap, HashSet};

use ark_material_bridge::{MaterialTableBuilder, OrmChannelSwizzle, UniversalMaterialGpu};
use ark_ue_bridge::live_mesh::material_vt::{OrmChannelLayout, OrmChannelSummary, ShadingModelKind};
use ark_ue_bridge::live_mesh::{BlendModeKind, PixelFormatKind};

use super::MAX_TEXTURE_DIM;

#[allow(unused_imports)]
pub(super) use classify::is_cut_surface_material_name;
pub(super) use classify::is_foliage_keyword;
pub(super) use classify::is_volume_or_sky_name;
#[cfg(test)]
pub(super) use classify::{
    is_tileable_world_aligned_rock_material, is_warm_island_rock_material, maybe_calibrate_neutral_rock_tint,
    WARM_ISLAND_SANDSTONE_TINT,
};
pub(super) use decode::map_albedo_pixel_format;
#[allow(unused_imports)]
pub(super) use decode::map_albedo_pixel_format_for_dims;
#[cfg(test)]
pub(super) use decode::{map_linear_normal_pixel_format, map_linear_orm_pixel_format};
#[cfg(test)]
pub(super) use recover::{
    apply_sibling_wood_pbr_inheritance, is_non_pbr_placeholder_texture, recover_material_pbr_channels,
    RecoveredMaterialExtras,
};
#[cfg(test)]
pub(super) use shading::translate_resolved_material;
pub(super) use shading::{build_instance_shading, MaterialBridgeChannels};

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
