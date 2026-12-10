//! Persistent material metadata, multi-channel PBR (`Albedo`/`Normal`/`ORM`/`Emissive`/`Subsurface`)
//! cache, and non-VT + Virtual Texture (`FVirtualTextureBuiltData`) GPU texture upload cache.

use std::collections::{HashMap, HashSet};

use ark_material_bridge::{
    translate_material, MaterialFeatureFlags, MaterialSlot, MaterialTableBuilder,
    OrmChannelSwizzle, RawUeMaterialSnapshot, TextureCompression, TexturePixelFormat, TextureSlot,
    TranslatedMaterial, UeBlendMode, UeShadingModel, UniversalMaterialGpu,
};
use ark_ue_bridge::live_mesh::material_vt::{
    decode_mip_to_rgba8, decode_normal_mip_to_rgba8, read_texture2d_mip_layer_ex,
    read_texture2d_vt_info, resolve_material_pbr, summarize_emissive_mip, summarize_orm_mip,
    OrmChannelLayout, OrmChannelSummary, ResolvedMaterialPbr, ShadingModelKind,
};
use ark_ue_bridge::live_mesh::{read_texture2d_mip_ex, BlendModeKind, PixelFormatKind};
use ark_ue_bridge::{MemoryReader, RawProcessMemory};
use ark_vk_renderer::live::{
    LiveInstance, LiveMaterialBinding, LiveTextureFormat, LiveTextureUpload,
};

use super::cache_mesh::CachedMeshMeta;
use super::{Affine, LiveState, MAX_TEXTURE_DIM};

/// Target maximum decoded dimension for high-res resident Virtual Textures & hero albedo maps
/// (upgrades from coarse `64x64`/`128x128` mip-tails to crisp `512x512`/`1024x1024` tiles).
pub(super) const PBR_MAX_TEXTURE_DIM: u32 = if MAX_TEXTURE_DIM < 1024 {
    1024
} else {
    MAX_TEXTURE_DIM
};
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
            orm_key: if self.has_orm_texture {
                self.orm_texture_ptr
            } else {
                0
            },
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
        if mat_ptr == 0 {
            return None;
        }
        if self.materials.contains_key(&mat_ptr) {
            self.material_hits = self.material_hits.saturating_add(1);
            return self.materials.get(&mat_ptr);
        }

        let resolved = resolve_material_pbr(reader, exe_base, mat_ptr);
        let (skip_material, is_foliage, is_obelisk) = classify_material_flags(&resolved);

        let albedo_ptr = resolved.base.albedo_texture_ptr;
        let allow_albedo = !skip_material && albedo_ptr != 0 && !is_obelisk;
        let mut albedo_dims = [0u32; 2];
        let mut albedo_format: Option<PixelFormatKind> = None;
        let mut albedo_is_vt = false;
        let mut albedo_vt_layers: Vec<PixelFormatKind> = Vec::new();
        let mut has_albedo = false;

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
                if let Some((mip, is_vt)) =
                    read_texture2d_mip_ex(reader, exe_base, albedo_ptr, PBR_MAX_TEXTURE_DIM)
                {
                    albedo_dims = [mip.width, mip.height];
                    albedo_format = Some(mip.format);
                    albedo_is_vt = is_vt;
                    has_albedo = true;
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
                if let Some((mip, is_vt)) = read_texture2d_mip_layer_ex(
                    reader,
                    exe_base,
                    normal_ptr,
                    n_layer,
                    PBR_AUX_CHANNEL_MAX_DIM,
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
                if let Some((mip, is_vt)) = read_texture2d_mip_layer_ex(
                    reader,
                    exe_base,
                    orm_ptr,
                    o_layer,
                    PBR_AUX_CHANNEL_MAX_DIM,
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
                    emissive_color = Some([
                        existing.mean_rgb[0],
                        existing.mean_rgb[1],
                        existing.mean_rgb[2],
                        1.0,
                    ]);
                }
            } else if self.attempted_emissive.insert(emissive_ptr) {
                if let Some((mip, is_vt)) = read_texture2d_mip_ex(
                    reader,
                    exe_base,
                    emissive_ptr,
                    PBR_AUX_CHANNEL_MAX_DIM,
                ) {
                    emissive_format = Some(mip.format);
                    if let (Some(rgba8), Some(mean_rgb)) =
                        (decode_mip_to_rgba8(&mip), summarize_emissive_mip(&mip))
                    {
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

        let translated = translate_resolved_material(
            mat_ptr,
            &resolved,
            is_foliage,
            is_obelisk,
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
    ch: &MaterialBridgeChannels,
) -> TranslatedMaterial {
    let mut snap = RawUeMaterialSnapshot::new(&resolved.base.material_name)
        .with_id(mat_ptr)
        .with_blend_mode(map_blend_mode_to_bridge(resolved.base.blend_mode))
        .with_shading_model(map_shading_model_to_bridge(resolved.shading_model))
        .with_two_sided(resolved.base.two_sided || is_foliage)
        .with_opacity_mask_clip(resolved.base.opacity_mask_clip);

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
        let n_key = channel_tex_key(
            ch.normal_ptr,
            NORMAL_TEX_KEY_BIT,
            ch.normal_vt_layer.unwrap_or(0),
        );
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
        snap = snap.with_texture(
            TextureSlot::new(
                orm_param_name_for_layout(resolved.orm_layout),
                &resolved.orm_texture_name,
                o_key,
                map_pixel_format_to_bridge(ch.orm_format),
                Some(false),
                ch.orm_dims[0],
                ch.orm_dims[1],
            )
            .with_compression(TextureCompression::Masks),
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

    translated.feature_flags = flags;
    translated.gpu.flags_and_swizzle[0] = flags.bits();
    translated.gpu.flags_and_swizzle[1] = translated.orm_swizzle.pack_u32();
    translated
}

fn classify_material_flags(resolved: &ResolvedMaterialPbr) -> (bool, bool, bool) {
    let lower_mat = resolved.base.material_name.to_ascii_lowercase();
    let lower_tex = resolved.base.texture_name.to_ascii_lowercase();
    let skip_material = resolved.base.blend_mode == BlendModeKind::Translucent
        || is_volume_or_sky_name(&lower_mat)
        || is_volume_or_sky_name(&lower_tex);
    let is_foliage = resolved.shading_model == ShadingModelKind::TwoSidedFoliage
        || resolved.base.blend_mode == BlendModeKind::Masked
        || is_foliage_keyword(&lower_mat)
        || is_foliage_keyword(&lower_tex);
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
        .unwrap_or(if is_foliage || resolved.shading_model == ShadingModelKind::TwoSidedFoliage {
            0.62
        } else if resolved.shading_model == ShadingModelKind::Subsurface
            || resolved.subsurface_color.is_some()
        {
            0.35
        } else {
            0.0
        })
        .clamp(0.0, 2.0);
    let emissive_intensity = resolved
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
        self.materials
            .get(&mat_ptr)
            .map(CachedMaterialInfo::pbr_binding)
    }

    pub(super) fn ensure_material(
        &mut self,
        mem: &RawProcessMemory,
        exe_base: u64,
        mat_ptr: u64,
    ) {
        if mat_ptr == 0 || self.materials.contains_key(&mat_ptr) {
            return;
        }
        let resolved: ResolvedMaterialPbr = resolve_material_pbr(mem, exe_base, mat_ptr);
        let (skip_material, is_foliage, is_obelisk) = classify_material_flags(&resolved);

        let mut has_gpu_texture = false;
        let mut albedo_dims = [0u32; 2];
        let mut albedo_format: Option<PixelFormatKind> = None;
        let mut albedo_is_vt = false;
        let mut albedo_vt_layers: Vec<PixelFormatKind> = Vec::new();
        let tex_ptr = resolved.base.albedo_texture_ptr;
        // Obelisk materials store RGB channel masks (not direct sRGB albedo); use clean metallic PBR on Obelisk!
        let allow_tex = !skip_material && tex_ptr != 0 && !is_obelisk;
        if allow_tex {
            if let Some(backend) = self.backend.as_mut() {
                if backend.has_texture(tex_ptr) {
                    has_gpu_texture = true;
                } else if self.texture_attempted.insert(tex_ptr) {
                    if let Some((mip, is_vt)) =
                        read_texture2d_mip_ex(mem, exe_base, tex_ptr, PBR_MAX_TEXTURE_DIM)
                    {
                        albedo_dims = [mip.width, mip.height];
                        albedo_format = Some(mip.format);
                        albedo_is_vt = is_vt;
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

        // Upload resident 1024x1024 decoded Normal map (BC5/RGBA8 -> linear Rgba8Unorm tangent-space).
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
                } else if self.texture_attempted.insert(gpu_key) {
                    if let Some((mip, _is_vt)) = read_texture2d_mip_layer_ex(
                        mem,
                        exe_base,
                        normal_ptr,
                        n_layer,
                        PBR_AUX_CHANNEL_MAX_DIM,
                    ) {
                        normal_dims = [mip.width, mip.height];
                        normal_format = Some(mip.format);
                        if let Some(rgba8) = decode_normal_mip_to_rgba8(&mip) {
                            if backend.upload_texture(
                                gpu_key,
                                LiveTextureUpload {
                                    width: mip.width,
                                    height: mip.height,
                                    format: LiveTextureFormat::Rgba8Unorm,
                                    bytes: &rgba8,
                                },
                            ) {
                                has_normal_texture = true;
                                normal_gpu_key = gpu_key;
                            }
                        }
                    }
                }
            }
        }

        // Upload resident 1024x1024 decoded ORM/ORD/MRAO/RMO map (linear Rgba8Unorm) + extract mean scalars.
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
                } else if self.texture_attempted.insert(gpu_key) {
                    if let Some((mip, _is_vt)) = read_texture2d_mip_layer_ex(
                        mem,
                        exe_base,
                        orm_ptr,
                        o_layer,
                        PBR_AUX_CHANNEL_MAX_DIM,
                    ) {
                        orm_dims = [mip.width, mip.height];
                        orm_format = Some(mip.format);
                        orm_summary = summarize_orm_mip(&mip, resolved.orm_layout);
                        if let Some(sum) = orm_summary {
                            self.orm_summaries.insert(gpu_key, sum);
                        }
                        if let Some(rgba8) = decode_mip_to_rgba8(&mip) {
                            if backend.upload_texture(
                                gpu_key,
                                LiveTextureUpload {
                                    width: mip.width,
                                    height: mip.height,
                                    format: LiveTextureFormat::Rgba8Unorm,
                                    bytes: &rgba8,
                                },
                            ) {
                                has_orm_texture = true;
                                orm_gpu_key = gpu_key;
                            }
                        }
                    }
                }
            }
        }

        // Upload resident 1024x1024 decoded Emissive map (sRGB Rgba8Srgb) + extract mean color.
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
                } else if self.texture_attempted.insert(gpu_key) {
                    if let Some((mip, _is_vt)) = read_texture2d_mip_ex(
                        mem,
                        exe_base,
                        resolved.emissive_texture_ptr,
                        PBR_AUX_CHANNEL_MAX_DIM,
                    ) {
                        emissive_dims = [mip.width, mip.height];
                        emissive_format = Some(mip.format);
                        if let Some(rgba8) = decode_mip_to_rgba8(&mip) {
                            if emissive_color.is_none() {
                                if let Some(mean_rgb) = summarize_emissive_mip(&mip) {
                                    emissive_color =
                                        Some([mean_rgb[0], mean_rgb[1], mean_rgb[2], 1.0]);
                                }
                            }
                            if backend.upload_texture(
                                gpu_key,
                                LiveTextureUpload {
                                    width: mip.width,
                                    height: mip.height,
                                    format: LiveTextureFormat::Rgba8Srgb,
                                    bytes: &rgba8,
                                },
                            ) {
                                has_emissive_texture = true;
                                emissive_gpu_key = gpu_key;
                            }
                        }
                    }
                }
            }
        }

        // Run Universal Black-Box Material Bridge (`ark-material-bridge`) -> 144 B `UniversalMaterialGpu`
        // + register persistent per-material GPU texture binding (Albedo + Normal + ORM + Emissive).
        let translated = translate_resolved_material(
            mat_ptr,
            &resolved,
            is_foliage,
            is_obelisk,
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
            let mut rgb = if let Some(c) =
                mat.and_then(|m| m.foliage_tint.or(m.color_tint).or(m.base_color))
            {
                let mx = c[0].max(c[1]).max(c[2]);
                if mx >= 0.15 {
                    [
                        c[0].clamp(0.22, 2.2),
                        c[1].clamp(0.22, 2.2),
                        c[2].clamp(0.18, 2.0),
                    ]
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
                [
                    c[0].clamp(0.25, 1.8),
                    c[1].clamp(0.25, 1.8),
                    c[2].clamp(0.25, 1.8),
                ]
            } else {
                [1.0, 1.0, 1.0]
            }
        } else {
            [1.0, 1.0, 1.0]
        }
    } else if let Some(c) = mat.and_then(|m| {
        if is_foliage {
            m.foliage_tint
                .or(m.color_tint)
                .or(m.subsurface_color)
                .or(m.base_color)
        } else {
            m.color_tint.or(m.base_color)
        }
    }) {
        [
            c[0].clamp(0.05, 1.25),
            c[1].clamp(0.05, 1.25),
            c[2].clamp(0.04, 1.25),
        ]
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
    let is_foliage = mat.is_some_and(|m| m.is_foliage) || meta.is_foliage_name;
    let is_obelisk = mat.is_some_and(|m| m.is_obelisk) || meta.is_obelisk_name;
    let alpha_masked =
        has_tex && (mat.is_some_and(|m| m.blend_mode == BlendModeKind::Masked) || is_foliage);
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
    let metallic = mat
        .map(|m| m.metallic)
        .unwrap_or(if is_obelisk { 0.75 } else { 0.0 });
    let subsurface = mat
        .map(|m| m.subsurface)
        .unwrap_or(if is_foliage { 0.62 } else { 0.0 });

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
        MAT_INSTANCE_BASE_OVERRIDES, MAT_INSTANCE_PARENT, MAT_INSTANCE_TEXTURE_PARAMS,
        VT_BASE_OFFSET_PER_MIP, VT_CHUNKS, VT_CHUNK_CODEC_TYPE, VT_CHUNK_INDEX_PER_MIP,
        VT_CHUNK_SIZE_IN_BYTES, VT_HEIGHT, VT_LAYER_TYPES, VT_NUM_LAYERS, VT_NUM_MIPS,
        VT_TILE_BORDER_SIZE, VT_TILE_DATA_OFFSET_PER_LAYER, VT_TILE_OFFSET_ADDRESSES,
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
        set(&mut mem, BASE, MAT_MI + MAT_INSTANCE_BASE_OVERRIDES + 0x0C, &0.42f32.to_le_bytes());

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
        set(&mut mem, BASE, CHUNKS + VT_CHUNK_SIZE_IN_BYTES, &(total_vt as u32).to_le_bytes());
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
        set(&mut mem, BASE, CHUNKS + VT_CHUNK_SIZE_IN_BYTES, &(stride as u32).to_le_bytes());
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
        let ident = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ];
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
        let (inst, alpha_masked, two_sided, tex_key) =
            build_instance_shading(ident, &meta, Some(&mat), true);
        assert!(alpha_masked);
        assert!(two_sided);
        assert_eq!(tex_key, 0xABCD);
        assert!(inst.tint[1] > 1.15, "green channel should be sunlit lime: {:?}", inst.tint);
        assert!(inst.tint[0] > inst.tint[2] * 1.5, "warm yellow-green > blue: {:?}", inst.tint);
        assert!((inst.tint[3] - 0.38).abs() < 1e-5);
        assert!((inst.material_params[0] - 0.56).abs() < 1e-5);
        assert!((inst.material_params[2] - 0.72).abs() < 1e-5);

        // Untextured foliage fallback should also be warm sunlit lime-green (not dark olive)
        let (fallback, _, _, _) = build_instance_shading(ident, &meta, None, true);
        assert!(fallback.tint[1] >= 0.40 && fallback.tint[0] > fallback.tint[2] * 2.0);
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
        assert!(tr_cliff
            .feature_flags
            .contains(MaterialFeatureFlags::HAS_NORMAL_TEX));
        assert!(tr_cliff
            .feature_flags
            .contains(MaterialFeatureFlags::HAS_ORM_TEX));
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
        assert!(tr_tek
            .feature_flags
            .contains(MaterialFeatureFlags::HAS_EMISSIVE_TEX));
        assert!(!tr_tek
            .feature_flags
            .contains(MaterialFeatureFlags::HAS_ALBEDO_TEX));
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
}
