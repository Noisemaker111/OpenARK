//! Pure, thread-safe material extraction for parallel cold first-sync: UE memory reads
//! (`resolve_material_pbr`, `recover_material_pbr_channels`), texture mip resolution
//! (`resolve_texture_mip_with_fallback` + IoStore), RGBA8 fallback payload preparation,
//! and albedo/ORM/emissive mip summaries - with NO `&mut self` and NO backend access.
//! GPU uploads, `record_uploaded_tex_meta*`, binding registration, and `self.materials`
//! population happen later in the sequential `commit_extracted_material` (live_state.rs).
//!
//! Shared `(tex_ptr, channel_kind)` textures decode at most once per batch: every
//! channel key goes through a per-key claim slot, so the first worker to need a texture
//! decodes it and concurrent siblings block on that slot then share the `Arc` payload
//! instead of redundantly decoding the same VT twice.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use ark_ue_bridge::live_mesh::material_vt::{
    decode_mip_to_rgba8, decode_normal_mip_to_rgba8, read_texture2d_vt_info, resolve_material_pbr,
    summarize_albedo_mip, summarize_emissive_mip, summarize_orm_mip, AlbedoMipSummary, OrmChannelSummary,
    ResolvedMaterialPbr,
};
use ark_ue_bridge::live_mesh::PixelFormatKind;
use ark_ue_bridge::RawProcessMemory;
use ark_vk_renderer::live::LiveTextureFormat;

use super::super::cache_mesh::oodle_iostore;
use super::classify::{classify_material_flags, is_warm_island_rock_material};
use super::decode::{
    lookup_uploaded_tex_meta, map_albedo_pixel_format_for_dims, map_linear_normal_pixel_format,
    map_linear_orm_pixel_format, resolve_texture_mip_with_fallback,
};
use super::recover::{recover_material_pbr_channels, RecoveredMaterialExtras};
use super::{
    channel_tex_key, EMISSIVE_TEX_KEY_BIT, NORMAL_TEX_KEY_BIT, ORM_TEX_KEY_BIT, PBR_AUX_CHANNEL_MAX_DIM,
    PBR_MAX_TEXTURE_DIM,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ChannelKind {
    Albedo,
    Normal,
    Orm,
    Emissive,
}

/// Decoded texture payload prepared off-thread, ready for the sequential GPU upload.
/// `bytes` holds native BC/RGBA mip bytes when `native_format` is `Some` (the commit
/// can then reconstruct the mip and run the RGBA8 fallback decode if the native upload
/// fails, exactly like the sequential path), otherwise `bytes` already holds the
/// CPU-decoded RGBA8 fallback and `upload_format` is its format.
pub(in super::super) struct ExtractedTex {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) mip_format: PixelFormatKind,
    pub(super) is_vt: bool,
    pub(super) native_format: Option<LiveTextureFormat>,
    pub(super) upload_format: LiveTextureFormat,
    /// Format recorded in uploaded-tex meta on a successful first-try upload.
    pub(super) record_format: PixelFormatKind,
    pub(super) bytes: Vec<u8>,
    pub(super) albedo_summary: Option<AlbedoMipSummary>,
    pub(super) orm_summary: Option<OrmChannelSummary>,
    pub(super) emissive_mean: Option<[f32; 3]>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) enum ChannelOutcome {
    /// Channel not applicable (null pointer / skipped / obelisk albedo).
    Absent,
    /// Already uploaded or attempted before this batch; commit resolves dims/format
    /// from the backend + uploaded-tex meta exactly like the sequential path.
    Preexisting,
    /// Decoded in this batch (possibly by a sibling material sharing the texture).
    Decoded,
    /// Attempted in this batch but no mip could be resolved.
    Failed,
}

pub(in super::super) struct ChanData {
    pub(in super::super) gpu_key: u64,
    pub(in super::super) outcome: ChannelOutcome,
    pub(in super::super) payload: Option<Arc<ExtractedTex>>,
}

impl ChanData {
    fn absent() -> Self {
        Self {
            gpu_key: 0,
            outcome: ChannelOutcome::Absent,
            payload: None,
        }
    }
}

/// Everything the sequential commit needs for one material: resolved PBR + recovered
/// extras + per-channel extracted payloads. No backend, no `&mut self` state.
pub(in super::super) struct ExtractedMaterial {
    pub(in super::super) mat_ptr: u64,
    pub(in super::super) resolved: ResolvedMaterialPbr,
    pub(in super::super) extras: RecoveredMaterialExtras,
    pub(in super::super) skip_material: bool,
    pub(in super::super) is_foliage: bool,
    pub(in super::super) is_obelisk: bool,
    pub(in super::super) albedo_tex_ptr: u64,
    pub(in super::super) albedo_is_vt: bool,
    pub(in super::super) albedo_vt_layers: Vec<PixelFormatKind>,
    pub(in super::super) albedo: ChanData,
    pub(in super::super) normal_ptr: u64,
    pub(in super::super) normal_vt_layer: Option<u32>,
    pub(in super::super) normal: ChanData,
    pub(in super::super) orm_ptr: u64,
    pub(in super::super) orm_vt_layer: Option<u32>,
    pub(in super::super) orm: ChanData,
    pub(in super::super) emissive: ChanData,
}

/// Per-batch texture decode dedupe: one claim slot per GPU texture key. The first
/// worker to decode a key fills its slot while holding the slot lock; siblings sharing
/// the same `(tex_ptr, channel_kind)` block on the slot and reuse the decoded payload.
pub(super) struct TexDecodeCache {
    slots: Mutex<HashMap<u64, Arc<Mutex<Option<Option<Arc<ExtractedTex>>>>>>>,
}

impl TexDecodeCache {
    pub(super) fn new() -> Self {
        Self {
            slots: Mutex::new(HashMap::new()),
        }
    }

    fn get_or_decode(
        &self,
        gpu_key: u64,
        decode: impl FnOnce() -> Option<Arc<ExtractedTex>>,
    ) -> Option<Arc<ExtractedTex>> {
        let slot = {
            let mut map = self.slots.lock().ok()?;
            map.entry(gpu_key).or_insert_with(|| Arc::new(Mutex::new(None))).clone()
        };
        let mut guard = slot.lock().ok()?;
        if let Some(cached) = guard.as_ref() {
            return cached.clone();
        }
        let decoded = decode();
        *guard = Some(decoded.clone());
        decoded
    }
}

fn channel_max_dim(kind: ChannelKind) -> u32 {
    match kind {
        ChannelKind::Albedo => PBR_MAX_TEXTURE_DIM,
        _ => PBR_AUX_CHANNEL_MAX_DIM,
    }
}

fn fallback_format(kind: ChannelKind) -> LiveTextureFormat {
    match kind {
        ChannelKind::Albedo | ChannelKind::Emissive => LiveTextureFormat::Rgba8Srgb,
        ChannelKind::Normal | ChannelKind::Orm => LiveTextureFormat::Rgba8Unorm,
    }
}

/// Resolves + decodes one texture channel payload off-thread (native mip bytes or the
/// RGBA8 fallback), computing the same summaries the sequential path computes before
/// its upload attempt. Returns `None` when no mip resolves.
fn decode_channel_payload(
    mem: &RawProcessMemory,
    exe_base: u64,
    tex_ptr: u64,
    layer: u32,
    kind: ChannelKind,
    orm_layout: ark_ue_bridge::live_mesh::material_vt::OrmChannelLayout,
    check_warm_rock: bool,
) -> Option<Arc<ExtractedTex>> {
    let (mip, is_vt) = resolve_texture_mip_with_fallback(
        mem,
        exe_base,
        tex_ptr,
        layer,
        channel_max_dim(kind),
        |r, base, ptr, l, dim| oodle_iostore::try_read_texture_mip_iostore(r, base, ptr, l, dim),
    )?;
    let albedo_summary = if kind == ChannelKind::Albedo && check_warm_rock {
        summarize_albedo_mip(&mip)
    } else {
        None
    };
    let orm_summary = if kind == ChannelKind::Orm {
        summarize_orm_mip(&mip, orm_layout)
    } else {
        None
    };
    let emissive_mean = if kind == ChannelKind::Emissive {
        summarize_emissive_mip(&mip)
    } else {
        None
    };
    let native_format = match kind {
        ChannelKind::Albedo | ChannelKind::Emissive => {
            map_albedo_pixel_format_for_dims(mip.format, mip.width, mip.height)
        }
        ChannelKind::Normal => map_linear_normal_pixel_format(mip.format, mip.width, mip.height),
        ChannelKind::Orm => map_linear_orm_pixel_format(mip.format, mip.width, mip.height),
    };
    let (upload_format, record_format, bytes) = if let Some(fmt) = native_format {
        (fmt, mip.format, mip.bytes)
    } else {
        let rgba8 = match kind {
            ChannelKind::Normal => decode_normal_mip_to_rgba8(&mip)?,
            _ => decode_mip_to_rgba8(&mip)?,
        };
        (fallback_format(kind), PixelFormatKind::Rgba8, rgba8)
    };
    Some(Arc::new(ExtractedTex {
        width: mip.width,
        height: mip.height,
        mip_format: mip.format,
        is_vt,
        native_format,
        upload_format,
        record_format,
        bytes,
        albedo_summary,
        orm_summary,
        emissive_mean,
    }))
}

#[allow(clippy::too_many_arguments)]
fn decode_channel(
    mem: &RawProcessMemory,
    exe_base: u64,
    tex_ptr: u64,
    layer: u32,
    gpu_key: u64,
    kind: ChannelKind,
    orm_layout: ark_ue_bridge::live_mesh::material_vt::OrmChannelLayout,
    check_warm_rock: bool,
    already_uploaded: &HashSet<u64>,
    cache: &TexDecodeCache,
) -> ChanData {
    if already_uploaded.contains(&gpu_key) {
        return ChanData {
            gpu_key,
            outcome: ChannelOutcome::Preexisting,
            payload: None,
        };
    }
    let payload = cache.get_or_decode(gpu_key, || {
        decode_channel_payload(mem, exe_base, tex_ptr, layer, kind, orm_layout, check_warm_rock)
    });
    match payload {
        Some(payload) => ChanData {
            gpu_key,
            outcome: ChannelOutcome::Decoded,
            payload: Some(payload),
        },
        None => ChanData {
            gpu_key,
            outcome: ChannelOutcome::Failed,
            payload: None,
        },
    }
}

/// Pure extraction half of `ensure_material`: PBR resolution, channel recovery, texture
/// mip decode (deduped through `cache`), VT layer detection, and mip summaries.
/// `already_uploaded_textures` holds GPU keys already uploaded/attempted in earlier
/// batches; those channels are not re-decoded.
pub(super) fn extract_material_work(
    mem: &RawProcessMemory,
    exe_base: u64,
    mat_ptr: u64,
    already_uploaded_textures: &HashSet<u64>,
    cache: &TexDecodeCache,
) -> ExtractedMaterial {
    let mut resolved: ResolvedMaterialPbr = resolve_material_pbr(mem, exe_base, mat_ptr);
    let extras = recover_material_pbr_channels(mem, exe_base, mat_ptr, &mut resolved);
    let (skip_material, is_foliage, is_obelisk) = classify_material_flags(&resolved);
    if is_foliage && resolved.subsurface_color.is_none() && resolved.switch_use_subsurface != Some(false) {
        resolved.subsurface_color = resolved
            .foliage_tint
            .or(resolved.color_tint)
            .or(resolved.base.base_color)
            .or(Some([0.42, 0.62, 0.16, 1.0]));
    }
    let check_warm_rock = !is_foliage
        && !is_obelisk
        && is_warm_island_rock_material(
            &resolved.base.material_name,
            &resolved.base.texture_name,
            &extras.parent_names,
        );
    let tex_ptr = resolved.base.albedo_texture_ptr;
    // Obelisk materials store RGB channel masks (not direct sRGB albedo); use clean metallic PBR on Obelisk!
    let allow_tex = !skip_material && tex_ptr != 0 && !is_obelisk;
    let albedo = if allow_tex {
        decode_channel(
            mem,
            exe_base,
            tex_ptr,
            0,
            tex_ptr,
            ChannelKind::Albedo,
            resolved.orm_layout,
            check_warm_rock,
            already_uploaded_textures,
            cache,
        )
    } else {
        ChanData::absent()
    };
    let albedo_is_vt = match (&albedo.outcome, &albedo.payload) {
        (ChannelOutcome::Decoded, Some(payload)) => payload.is_vt,
        (ChannelOutcome::Preexisting, _) => lookup_uploaded_tex_meta(tex_ptr).is_some_and(|m| m.is_vt),
        _ => false,
    };

    // Detect multi-layer VT normal/ORM channels when albedo is a multi-layer VT.
    let mut normal_ptr = resolved.normal_texture_ptr;
    let mut normal_vt_layer: Option<u32> = None;
    let mut orm_ptr = resolved.orm_texture_ptr;
    let mut orm_vt_layer: Option<u32> = None;
    let mut albedo_vt_layers: Vec<PixelFormatKind> = Vec::new();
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
                            | PixelFormatKind::Bc4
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

    let normal = if !skip_material && normal_ptr != 0 {
        let n_layer = normal_vt_layer.unwrap_or(0);
        decode_channel(
            mem,
            exe_base,
            normal_ptr,
            n_layer,
            channel_tex_key(normal_ptr, NORMAL_TEX_KEY_BIT, n_layer),
            ChannelKind::Normal,
            resolved.orm_layout,
            false,
            already_uploaded_textures,
            cache,
        )
    } else {
        ChanData::absent()
    };
    let orm = if !skip_material && orm_ptr != 0 {
        let o_layer = orm_vt_layer.unwrap_or(0);
        decode_channel(
            mem,
            exe_base,
            orm_ptr,
            o_layer,
            channel_tex_key(orm_ptr, ORM_TEX_KEY_BIT, o_layer),
            ChannelKind::Orm,
            resolved.orm_layout,
            false,
            already_uploaded_textures,
            cache,
        )
    } else {
        ChanData::absent()
    };
    let emissive = if !skip_material && resolved.emissive_texture_ptr != 0 {
        decode_channel(
            mem,
            exe_base,
            resolved.emissive_texture_ptr,
            0,
            channel_tex_key(resolved.emissive_texture_ptr, EMISSIVE_TEX_KEY_BIT, 0),
            ChannelKind::Emissive,
            resolved.orm_layout,
            false,
            already_uploaded_textures,
            cache,
        )
    } else {
        ChanData::absent()
    };

    ExtractedMaterial {
        mat_ptr,
        resolved,
        extras,
        skip_material,
        is_foliage,
        is_obelisk,
        albedo_tex_ptr: tex_ptr,
        albedo_is_vt,
        albedo_vt_layers,
        albedo,
        normal_ptr,
        normal_vt_layer,
        normal,
        orm_ptr,
        orm_vt_layer,
        orm,
        emissive,
    }
}
