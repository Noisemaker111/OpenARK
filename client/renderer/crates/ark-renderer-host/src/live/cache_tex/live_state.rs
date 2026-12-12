//! `LiveState` material-cache entry points: single-material `ensure_material`, batch
//! `ensure_materials` (parallel extraction, sequential commit), and sibling-wood
//! inheritance backing the persistent material cache. The pure extraction half lives in
//! `parallel.rs` (`extract_material_work`); this file owns every backend/upload mutation.

use std::collections::HashSet;
use std::sync::Arc;

use ark_ue_bridge::live_mesh::material_vt::{decode_mip_to_rgba8, decode_normal_mip_to_rgba8};
use ark_ue_bridge::live_mesh::{PixelFormatKind, TextureMipData};
use ark_ue_bridge::RawProcessMemory;
use ark_vk_renderer::live::{LiveMaterialBinding, LiveTextureFormat, LiveTextureUpload};

use super::super::cache_mesh::{parallel_extract, parallel_extract_threads};
use super::super::LiveState;
use super::classify::maybe_calibrate_neutral_rock_tint;
use super::decode::{
    lookup_uploaded_tex_meta, record_uploaded_tex_meta, record_uploaded_tex_meta_with_summary, UploadedTexMeta,
};
use super::parallel::{
    extract_material_work, ChanData, ChannelKind, ChannelOutcome, ExtractedMaterial, ExtractedTex, TexDecodeCache,
};
use super::recover::apply_sibling_wood_pbr_inheritance;
use super::shading::{build_cached_material_info, translate_resolved_material, MaterialBridgeChannels};
use super::{material_bind_key, CachedMaterialInfo, MaterialPbrBinding};

/// Result of committing one texture channel sequentially (see `commit_channel`).
struct ChanCommit {
    has: bool,
    gpu_key: u64,
    dims: [u32; 2],
    format: Option<PixelFormatKind>,
    meta: Option<UploadedTexMeta>,
    payload: Option<Arc<ExtractedTex>>,
    uploaded: bool,
}

impl ChanCommit {
    fn absent() -> Self {
        Self {
            has: false,
            gpu_key: 0,
            dims: [0; 2],
            format: None,
            meta: None,
            payload: None,
            uploaded: false,
        }
    }
}

impl LiveState {
    #[allow(dead_code)]
    #[inline]
    pub(in super::super) fn material_info(&self, mat_ptr: u64) -> Option<&CachedMaterialInfo> {
        self.materials.get(&mat_ptr)
    }

    #[allow(dead_code)]
    #[inline]
    pub(in super::super) fn material_pbr_binding(&self, mat_ptr: u64) -> Option<MaterialPbrBinding> {
        self.materials.get(&mat_ptr).map(CachedMaterialInfo::pbr_binding)
    }

    /// GPU keys already uploaded or attempted before the current batch: extracted
    /// channels for these keys skip decoding and resolve from backend/meta at commit.
    fn texture_skip_snapshot(&self) -> HashSet<u64> {
        let mut skip = self.texture_attempted.clone();
        skip.extend(self.orm_summaries.keys().copied());
        skip
    }

    pub(in super::super) fn ensure_material(&mut self, mem: &RawProcessMemory, exe_base: u64, mat_ptr: u64) {
        if mat_ptr == 0 || self.materials.contains_key(&mat_ptr) {
            return;
        }
        let already = self.texture_skip_snapshot();
        let cache = TexDecodeCache::new();
        let extracted = extract_material_work(mem, exe_base, mat_ptr, &already, &cache);
        self.commit_extracted_material(mem, exe_base, extracted);
    }

    /// Batch form of `ensure_material`: dedupes uncached material pointers (skipping
    /// textures already uploaded or attempted), extracts each material - and each unique
    /// `(tex_ptr, channel_kind)` texture - in parallel across scoped worker threads, then
    /// commits sequentially in the caller's original order. Returns wall-clock ms.
    pub(in super::super) fn ensure_materials(
        &mut self,
        mem: &RawProcessMemory,
        exe_base: u64,
        mat_ptrs: &[u64],
    ) -> f64 {
        let mut seen = HashSet::new();
        let pending: Vec<u64> = mat_ptrs
            .iter()
            .copied()
            .filter(|p| *p != 0 && !self.materials.contains_key(p) && seen.insert(*p))
            .collect();
        if pending.is_empty() {
            return 0.0;
        }
        let already = self.texture_skip_snapshot();
        let cache = TexDecodeCache::new();
        let threads = parallel_extract_threads();
        let t0 = std::time::Instant::now();
        let extracted = parallel_extract(&pending, threads, |mat_ptr| {
            extract_material_work(mem, exe_base, mat_ptr, &already, &cache)
        });
        for ex in extracted {
            self.commit_extracted_material(mem, exe_base, ex);
        }
        t0.elapsed().as_secs_f64() * 1000.0
    }

    /// Sequentially uploads one extracted texture channel, mirroring the original
    /// `ensure_material` branch-for-branch: backend-resident textures resolve dims/format
    /// from uploaded-tex meta; freshly decoded payloads mark the key attempted, upload
    /// native BC/RGBA first, fall back to CPU-decoded RGBA8 when the native upload fails,
    /// and record uploaded-tex meta on success.
    fn commit_channel(&mut self, chan: &ChanData, kind: ChannelKind) -> ChanCommit {
        let mut result = ChanCommit::absent();
        if chan.outcome == ChannelOutcome::Absent || chan.gpu_key == 0 {
            return result;
        }
        let Some(backend) = self.backend.as_mut() else {
            return result;
        };
        let gpu_key = chan.gpu_key;
        if backend.has_texture(gpu_key) {
            result.has = true;
            result.gpu_key = gpu_key;
            result.meta = lookup_uploaded_tex_meta(gpu_key);
            if let Some(meta) = result.meta {
                result.dims = [meta.width, meta.height];
                result.format = Some(meta.format);
            }
            return result;
        }
        match (&chan.outcome, &chan.payload) {
            (ChannelOutcome::Decoded, Some(payload)) => {
                self.texture_attempted.insert(gpu_key);
                result.dims = [payload.width, payload.height];
                result.payload = Some(payload.clone());
                // Albedo format is recorded before the upload attempt (sequential semantics);
                // aux channels only report a format once an upload actually succeeds.
                if kind == ChannelKind::Albedo {
                    result.format = Some(payload.mip_format);
                }
                let mut uploaded = backend.upload_texture(
                    gpu_key,
                    LiveTextureUpload {
                        width: payload.width,
                        height: payload.height,
                        format: payload.upload_format,
                        bytes: &payload.bytes,
                    },
                );
                let mut record_format = payload.record_format;
                if !uploaded && payload.native_format.is_some() {
                    let mip = TextureMipData {
                        width: payload.width,
                        height: payload.height,
                        format: payload.mip_format,
                        bytes: payload.bytes.clone(),
                    };
                    let fallback: Option<(Vec<u8>, LiveTextureFormat)> = match kind {
                        ChannelKind::Normal => {
                            decode_normal_mip_to_rgba8(&mip).map(|b| (b, LiveTextureFormat::Rgba8Unorm))
                        }
                        ChannelKind::Orm => decode_mip_to_rgba8(&mip).map(|b| (b, LiveTextureFormat::Rgba8Unorm)),
                        ChannelKind::Albedo | ChannelKind::Emissive => {
                            decode_mip_to_rgba8(&mip).map(|b| (b, LiveTextureFormat::Rgba8Srgb))
                        }
                    };
                    if let Some((rgba8, fmt)) = fallback {
                        uploaded = backend.upload_texture(
                            gpu_key,
                            LiveTextureUpload {
                                width: payload.width,
                                height: payload.height,
                                format: fmt,
                                bytes: &rgba8,
                            },
                        );
                        if uploaded {
                            record_format = PixelFormatKind::Rgba8;
                        }
                    }
                }
                if uploaded {
                    result.has = true;
                    result.uploaded = true;
                    result.gpu_key = gpu_key;
                    if kind != ChannelKind::Albedo {
                        result.format = Some(record_format);
                    }
                    match kind {
                        ChannelKind::Albedo => {
                            let summary = payload.albedo_summary;
                            record_uploaded_tex_meta_with_summary(
                                gpu_key,
                                payload.width,
                                payload.height,
                                record_format,
                                payload.is_vt,
                                summary,
                            );
                            if payload.is_vt {
                                self.vt_textures_decoded = self.vt_textures_decoded.saturating_add(1);
                            }
                        }
                        _ => record_uploaded_tex_meta(
                            gpu_key,
                            payload.width,
                            payload.height,
                            record_format,
                            payload.is_vt,
                        ),
                    }
                }
            }
            (ChannelOutcome::Failed, _) => {
                self.texture_attempted.insert(gpu_key);
            }
            _ => {}
        }
        result
    }

    /// Sequential commit half of `ensure_material`: uploads extracted textures, records
    /// uploaded-tex meta, registers the material GPU binding, and populates
    /// `self.materials`. Runs in the caller's original material order.
    pub(in super::super) fn commit_extracted_material(
        &mut self,
        _mem: &RawProcessMemory,
        _exe_base: u64,
        extracted: ExtractedMaterial,
    ) {
        let ExtractedMaterial {
            mat_ptr,
            mut resolved,
            extras,
            skip_material,
            is_foliage,
            is_obelisk,
            albedo_tex_ptr,
            albedo_is_vt: _extract_is_vt,
            albedo_vt_layers,
            albedo,
            normal_ptr,
            normal_vt_layer,
            normal,
            orm_ptr,
            orm_vt_layer,
            orm,
            emissive,
        } = extracted;
        if self.materials.contains_key(&mat_ptr) {
            return;
        }

        let albedo_commit = self.commit_channel(&albedo, ChannelKind::Albedo);
        let has_gpu_texture = albedo_commit.has;
        // Sequential semantics: albedo_summary is known after a decode attempt even when
        // the upload itself failed (warm-rock tint calibration below consumes it).
        let albedo_summary = if let Some(payload) = &albedo_commit.payload {
            payload.albedo_summary
        } else {
            albedo_commit.meta.and_then(|m| m.albedo_summary)
        };
        let albedo_is_vt = match (albedo_commit.meta, &albedo_commit.payload) {
            (Some(meta), _) => meta.is_vt,
            (None, Some(payload)) => payload.is_vt,
            (None, None) => false,
        };
        let albedo_vt_layers = if albedo_is_vt { albedo_vt_layers } else { Vec::new() };

        let normal_commit = self.commit_channel(&normal, ChannelKind::Normal);

        let orm_commit = self.commit_channel(&orm, ChannelKind::Orm);
        let mut orm_summary = if orm_commit.meta.is_some() {
            self.orm_summaries.get(&orm_commit.gpu_key).copied()
        } else {
            None
        };
        if let Some(payload) = &orm_commit.payload {
            // Sequential semantics: the ORM summary is cached before the upload attempt
            // result is known (only in the freshly-decoded branch).
            if let Some(sum) = payload.orm_summary {
                orm_summary = Some(sum);
                self.orm_summaries.insert(orm.gpu_key, sum);
            }
        }

        let emissive_commit = self.commit_channel(&emissive, ChannelKind::Emissive);
        let mut emissive_color = resolved.emissive_color;
        if emissive_color.is_none() {
            if let Some(payload) = &emissive_commit.payload {
                if let Some(mean_rgb) = payload.emissive_mean {
                    emissive_color = Some([mean_rgb[0], mean_rgb[1], mean_rgb[2], 1.0]);
                }
            }
        }

        maybe_calibrate_neutral_rock_tint(&mut resolved, &extras, is_foliage, is_obelisk, albedo_summary);

        // Run Universal Black-Box Material Bridge (`ark-material-bridge`) -> 144 B `UniversalMaterialGpu`
        // + register persistent per-material GPU texture binding (Albedo + Normal + ORM + Emissive).
        let translated = translate_resolved_material(
            mat_ptr,
            &resolved,
            is_foliage,
            is_obelisk,
            &extras,
            &MaterialBridgeChannels {
                albedo_dims: albedo_commit.dims,
                albedo_format: albedo_commit.format,
                albedo_is_vt,
                albedo_vt_layers,
                has_albedo: has_gpu_texture,
                normal_ptr,
                normal_vt_layer,
                normal_dims: normal_commit.dims,
                normal_format: normal_commit.format,
                has_normal: normal_commit.has,
                orm_ptr,
                orm_vt_layer,
                orm_dims: orm_commit.dims,
                orm_format: orm_commit.format,
                has_orm: orm_commit.has,
                orm_summary,
                emissive_dims: emissive_commit.dims,
                emissive_format: emissive_commit.format,
                has_emissive: emissive_commit.has,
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
                        albedo_tex_key: if has_gpu_texture { albedo_tex_ptr } else { 0 },
                        normal_tex_key: normal_commit.gpu_key,
                        orm_tex_key: orm_commit.gpu_key,
                        emissive_tex_key: emissive_commit.gpu_key,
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
            albedo_commit.dims,
            albedo_is_vt,
            normal_ptr,
            normal_vt_layer,
            normal_commit.has,
            orm_ptr,
            orm_vt_layer,
            orm_commit.has,
            orm_summary,
            emissive_commit.has,
            emissive_color,
            slot.0,
            translated.feature_flags.bits(),
            translated.orm_swizzle,
            gpu_material_bind_key,
        );
        self.materials.insert(mat_ptr, info);
    }

    /// Shares resident bark Normal + ORM maps from a sibling wood material on the same
    /// `UStaticMesh` (e.g. `MI_BigPalm_Bark` -> `MI_BigPalm_cut_surface` / `MI_cut_surface`)
    /// when a tree cut-surface cap material only authors an albedo texture (`0` extra VRAM).
    pub(in super::super) fn inherit_sibling_wood_pbr_channels(
        &mut self,
        mem: &RawProcessMemory,
        exe_base: u64,
        material_ptrs: &[u64],
    ) {
        if material_ptrs.len() < 2 {
            return;
        }
        let mut named: Vec<(u64, String)> = Vec::with_capacity(material_ptrs.len());
        for &ptr in material_ptrs {
            if ptr == 0 || !self.materials.contains_key(&ptr) {
                continue;
            }
            let name = ark_ue_bridge::live_mesh::read_object_name(mem, exe_base, ptr).unwrap_or_default();
            named.push((ptr, name));
        }
        let updated = apply_sibling_wood_pbr_inheritance(&named, &mut self.materials, &mut self.material_table);
        if let Some(backend) = self.backend.as_mut() {
            for (mat_ptr, binding) in updated {
                let bind_key = material_bind_key(mat_ptr);
                backend.register_material_binding(bind_key, binding);
            }
        }
    }
}
