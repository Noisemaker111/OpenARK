//! Texture mip decoding, IoStore fallback, and GPU upload format mapping.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use ark_material_bridge::{MaterialSlot, MaterialTableBuilder, UniversalMaterialGpu};
use ark_ue_bridge::extract::is_valid_user_range;
#[cfg(test)]
use ark_ue_bridge::live_mesh::iostore_bulk::IoStoreBulkReader;
use ark_ue_bridge::live_mesh::material_vt::{
    decode_mip_to_rgba8, decode_normal_mip_to_rgba8, read_texture2d_mip_layer_ex, read_texture2d_vt_info,
    resolve_material_pbr, resolve_pixel_format, summarize_albedo_mip, summarize_emissive_mip, summarize_orm_mip,
    AlbedoMipSummary, OrmChannelSummary, PLATFORM_DATA_VT_DATA,
};
use ark_ue_bridge::live_mesh::{PixelFormatKind, TextureMipData};
use ark_ue_bridge::MemoryReader;

use ark_vk_renderer::live::LiveTextureFormat;

use super::super::cache_mesh::oodle_iostore;
use super::classify::classify_material_flags;
use super::classify::{is_warm_island_rock_material, maybe_calibrate_neutral_rock_tint};
use super::recover::recover_material_pbr_channels;
use super::shading::{build_cached_material_info, translate_resolved_material};
use super::{
    new_material_table_with_sentinel, CachedAlbedoPayload, CachedEmissivePayload, CachedMaterialInfo,
    CachedNormalPayload, CachedOrmPayload, MaterialBridgeChannels, MaterialPbrBinding, PbrCacheStats, PbrChannelCache,
    PBR_AUX_CHANNEL_MAX_DIM, PBR_MAX_TEXTURE_DIM,
};

// Binary-verified UE 5.8.3 UTexture / UMaterialInstance parameter offsets (`ArkAscended.exe` 98.15).
pub(super) const TEX_COMPRESSION_SETTINGS: u64 = 0x100;
pub(super) const TEX_SRGB: u64 = 0x10E;
pub(super) const TEX2D_PLATFORM_DATA: u64 = 0x160;
pub(super) const PLATFORM_DATA_PIXEL_FORMAT: u64 = 0x0C;
pub(super) const TEXTURE_PARAM_STRIDE: u64 = 0x28;
pub(super) const VECTOR_PARAM_STRIDE: u64 = 0x30;
pub(super) const DOUBLE_VECTOR_PARAM_STRIDE: u64 = 0x40;

/// Minimum texture dimension below which a CPU-resident mip is considered a degraded mip-tail
/// and eligible for an IoStore 512–1024 px upgrade.
pub(super) const IOSTORE_UPGRADE_MIN_DIM: u32 = 256;

/// Persisted upload metadata keyed by GPU texture key so sibling materials hitting
/// `backend.has_texture(key)` retain exact decoded dimensions, pixel format, VT flag, and
/// optional albedo summary (prevents `[0, 0]` -> `1x1` `MipDegraded` audit regression on shared
/// maps like `T_Rock_01_Albedo`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct UploadedTexMeta {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) format: PixelFormatKind,
    pub(super) is_vt: bool,
    pub(super) albedo_summary: Option<AlbedoMipSummary>,
}

static UPLOADED_TEX_META: OnceLock<Mutex<HashMap<u64, UploadedTexMeta>>> = OnceLock::new();

fn uploaded_tex_meta_map() -> &'static Mutex<HashMap<u64, UploadedTexMeta>> {
    UPLOADED_TEX_META.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn record_uploaded_tex_meta(key: u64, width: u32, height: u32, format: PixelFormatKind, is_vt: bool) {
    record_uploaded_tex_meta_with_summary(key, width, height, format, is_vt, None);
}

pub(super) fn record_uploaded_tex_meta_with_summary(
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

pub(super) fn lookup_uploaded_tex_meta(key: u64) -> Option<UploadedTexMeta> {
    uploaded_tex_meta_map()
        .lock()
        .ok()
        .and_then(|map| map.get(&key).copied())
}

/// Resolves a `UTexture2D*` mip (CPU-resident fast path -> IoStore `.utoc`/`.ucas` fallback
/// when unreadable or degraded `< 256 px`).
pub(super) fn resolve_texture_mip_with_fallback<R: MemoryReader, F>(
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

/// Checks whether a `UTexture2D*` exposes a decodable BC1–BC7 / RGBA8 / BGRA8 / G8 / G16 format
/// (or a valid VT layer format), automatically filtering out HDR float32/float16 Pivot Painter
/// textures (`PF_FloatRGBA` / `PF_A32B32G32R32F`) and null-PlatformData RVT placeholders.
pub(super) fn texture_has_decodable_format<R: MemoryReader>(reader: &R, exe_base: u64, tex_ptr: u64) -> bool {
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

pub(super) fn read_tex_flags_local<R: MemoryReader>(reader: &R, exe_base: u64, tex_ptr: u64) -> (Option<bool>, u8) {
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

#[allow(dead_code)]
impl PbrChannelCache {
    pub(in super::super) fn new() -> Self {
        Self {
            material_table: new_material_table_with_sentinel(),
            ..Self::default()
        }
    }

    /// Resolves & caches a material and all available PBR channels once per unique `mat_ptr`.
    /// Steady-state calls for an already-cached `mat_ptr` perform zero memory reads and zero heap allocations.
    pub(in super::super) fn ensure_material(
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
    pub(in super::super) fn ensure_material_with_iostore(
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
    pub(in super::super) fn material_table(&self) -> &MaterialTableBuilder {
        &self.material_table
    }

    #[inline]
    pub(in super::super) fn get_material_slot(&self, mat_ptr: u64) -> Option<MaterialSlot> {
        self.material_table.lookup_key(mat_ptr)
    }

    #[inline]
    pub(in super::super) fn get_gpu_descriptor(&self, mat_ptr: u64) -> Option<&UniversalMaterialGpu> {
        self.material_table
            .lookup_key(mat_ptr)
            .and_then(|s| self.material_table.get(s))
    }

    #[inline]
    pub(in super::super) fn get_material(&self, mat_ptr: u64) -> Option<&CachedMaterialInfo> {
        self.materials.get(&mat_ptr)
    }

    #[inline]
    pub(in super::super) fn get_binding(&self, mat_ptr: u64) -> Option<MaterialPbrBinding> {
        self.materials.get(&mat_ptr).map(CachedMaterialInfo::pbr_binding)
    }

    #[inline]
    pub(in super::super) fn get_albedo(&self, tex_ptr: u64) -> Option<&CachedAlbedoPayload> {
        self.albedos.get(&tex_ptr)
    }

    #[inline]
    pub(in super::super) fn get_normal(&self, tex_ptr: u64) -> Option<&CachedNormalPayload> {
        self.normals.get(&tex_ptr)
    }

    #[inline]
    pub(in super::super) fn get_orm(&self, tex_ptr: u64) -> Option<&CachedOrmPayload> {
        self.orms.get(&tex_ptr)
    }

    #[inline]
    pub(in super::super) fn get_emissive(&self, tex_ptr: u64) -> Option<&CachedEmissivePayload> {
        self.emissives.get(&tex_ptr)
    }

    #[inline]
    pub(in super::super) fn stats(&self) -> PbrCacheStats {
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

    pub(in super::super) fn clear(&mut self) {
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

#[inline]
const fn is_bc_block_aligned(width: u32, height: u32) -> bool {
    width >= 4 && height >= 4 && width % 4 == 0 && height % 4 == 0
}

pub(in super::super) fn map_albedo_pixel_format(fmt: PixelFormatKind) -> Option<LiveTextureFormat> {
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
pub(in super::super) fn map_albedo_pixel_format_for_dims(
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
pub(in super::super) fn map_linear_normal_pixel_format(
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
pub(in super::super) fn map_linear_orm_pixel_format(
    fmt: PixelFormatKind,
    width: u32,
    height: u32,
) -> Option<LiveTextureFormat> {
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
