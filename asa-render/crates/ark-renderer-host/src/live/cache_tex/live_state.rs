//! `LiveState` material-cache entry points (`ensure_material` and
//! sibling-wood inheritance) backing the persistent material cache.

use ark_ue_bridge::live_mesh::material_vt::{
    decode_mip_to_rgba8, decode_normal_mip_to_rgba8, read_texture2d_vt_info, resolve_material_pbr,
    summarize_albedo_mip, summarize_emissive_mip, summarize_orm_mip, AlbedoMipSummary, OrmChannelSummary,
    ResolvedMaterialPbr,
};
use ark_ue_bridge::live_mesh::{read_object_name, PixelFormatKind};
use ark_ue_bridge::RawProcessMemory;
use ark_vk_renderer::live::{LiveMaterialBinding, LiveTextureFormat, LiveTextureUpload};

use super::super::cache_mesh::oodle_iostore;
use super::super::LiveState;
use super::classify::{classify_material_flags, is_warm_island_rock_material, maybe_calibrate_neutral_rock_tint};
use super::decode::{
    lookup_uploaded_tex_meta, map_albedo_pixel_format_for_dims, map_linear_normal_pixel_format,
    map_linear_orm_pixel_format, record_uploaded_tex_meta, record_uploaded_tex_meta_with_summary,
    resolve_texture_mip_with_fallback,
};
use super::recover::{apply_sibling_wood_pbr_inheritance, recover_material_pbr_channels};
use super::shading::{build_cached_material_info, translate_resolved_material, MaterialBridgeChannels};
use super::{
    channel_tex_key, material_bind_key, CachedMaterialInfo, MaterialPbrBinding, EMISSIVE_TEX_KEY_BIT,
    NORMAL_TEX_KEY_BIT, ORM_TEX_KEY_BIT, PBR_AUX_CHANNEL_MAX_DIM, PBR_MAX_TEXTURE_DIM,
};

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

    pub(in super::super) fn ensure_material(&mut self, mem: &RawProcessMemory, exe_base: u64, mat_ptr: u64) {
        if mat_ptr == 0 || self.materials.contains_key(&mat_ptr) {
            return;
        }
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

        let mut has_gpu_texture = false;
        let mut albedo_dims = [0u32; 2];
        let mut albedo_format: Option<PixelFormatKind> = None;
        let mut albedo_is_vt = false;
        let mut albedo_vt_layers: Vec<PixelFormatKind> = Vec::new();
        let mut albedo_summary: Option<AlbedoMipSummary> = None;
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
        if allow_tex {
            if let Some(backend) = self.backend.as_mut() {
                if backend.has_texture(tex_ptr) {
                    has_gpu_texture = true;
                    if let Some(meta) = lookup_uploaded_tex_meta(tex_ptr) {
                        albedo_dims = [meta.width, meta.height];
                        albedo_format = Some(meta.format);
                        albedo_is_vt = meta.is_vt;
                        albedo_summary = meta.albedo_summary;
                    }
                } else if self.texture_attempted.insert(tex_ptr) {
                    if let Some((mip, is_vt)) = resolve_texture_mip_with_fallback(
                        mem,
                        exe_base,
                        tex_ptr,
                        0,
                        PBR_MAX_TEXTURE_DIM,
                        |r, base, ptr, layer, dim| {
                            oodle_iostore::try_read_texture_mip_iostore(r, base, ptr, layer, dim)
                        },
                    ) {
                        albedo_dims = [mip.width, mip.height];
                        albedo_format = Some(mip.format);
                        albedo_is_vt = is_vt;
                        if check_warm_rock {
                            albedo_summary = summarize_albedo_mip(&mip);
                        }
                        if let Some(live_fmt) = map_albedo_pixel_format_for_dims(mip.format, mip.width, mip.height) {
                            has_gpu_texture = backend.upload_texture(
                                tex_ptr,
                                LiveTextureUpload {
                                    width: mip.width,
                                    height: mip.height,
                                    format: live_fmt,
                                    bytes: &mip.bytes,
                                },
                            );
                        }
                        if !has_gpu_texture {
                            if let Some(rgba8) = decode_mip_to_rgba8(&mip) {
                                has_gpu_texture = backend.upload_texture(
                                    tex_ptr,
                                    LiveTextureUpload {
                                        width: mip.width,
                                        height: mip.height,
                                        format: LiveTextureFormat::Rgba8Srgb,
                                        bytes: &rgba8,
                                    },
                                );
                            }
                        }
                        if has_gpu_texture {
                            record_uploaded_tex_meta_with_summary(
                                tex_ptr,
                                mip.width,
                                mip.height,
                                mip.format,
                                is_vt,
                                albedo_summary,
                            );
                            if is_vt {
                                self.vt_textures_decoded = self.vt_textures_decoded.saturating_add(1);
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

        // Upload resident/IoStore 512–1024 px Normal map directly via hardware linear BC
        // (`Bc5Unorm`/`Bc7Unorm`/`Bc3Unorm`/`Bc1Unorm`, 4x VRAM cut + zero CPU unpack),
        // falling back cleanly to CPU-unpacked `Rgba8Unorm` if non-aligned or BC unsupported.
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
                    if let Some(meta) = lookup_uploaded_tex_meta(gpu_key) {
                        normal_dims = [meta.width, meta.height];
                        normal_format = Some(meta.format);
                    }
                } else if self.texture_attempted.insert(gpu_key) {
                    if let Some((mip, is_vt)) = resolve_texture_mip_with_fallback(
                        mem,
                        exe_base,
                        normal_ptr,
                        n_layer,
                        PBR_AUX_CHANNEL_MAX_DIM,
                        |r, base, ptr, layer, dim| {
                            oodle_iostore::try_read_texture_mip_iostore(r, base, ptr, layer, dim)
                        },
                    ) {
                        normal_dims = [mip.width, mip.height];
                        let mut uploaded_fmt = mip.format;
                        let mut uploaded = false;
                        if let Some(live_fmt) = map_linear_normal_pixel_format(mip.format, mip.width, mip.height) {
                            uploaded = backend.upload_texture(
                                gpu_key,
                                LiveTextureUpload {
                                    width: mip.width,
                                    height: mip.height,
                                    format: live_fmt,
                                    bytes: &mip.bytes,
                                },
                            );
                        }
                        if !uploaded {
                            if let Some(rgba8) = decode_normal_mip_to_rgba8(&mip) {
                                uploaded = backend.upload_texture(
                                    gpu_key,
                                    LiveTextureUpload {
                                        width: mip.width,
                                        height: mip.height,
                                        format: LiveTextureFormat::Rgba8Unorm,
                                        bytes: &rgba8,
                                    },
                                );
                                uploaded_fmt = PixelFormatKind::Rgba8;
                            }
                        }
                        if uploaded {
                            normal_format = Some(uploaded_fmt);
                            record_uploaded_tex_meta(gpu_key, mip.width, mip.height, uploaded_fmt, is_vt);
                            has_normal_texture = true;
                            normal_gpu_key = gpu_key;
                        }
                    }
                }
            }
        }

        // Upload resident/IoStore 512–1024 px ORM/ORD/MRAO/RMO map directly via hardware linear BC
        // (`Bc1Unorm`/`Bc3Unorm`/`Bc4Unorm`/`Bc5Unorm`/`Bc7Unorm`/`R8Unorm`, 4–8x VRAM cut),
        // falling back cleanly to CPU-unpacked `Rgba8Unorm` when non-aligned or BC unsupported.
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
                    if let Some(meta) = lookup_uploaded_tex_meta(gpu_key) {
                        orm_dims = [meta.width, meta.height];
                        orm_format = Some(meta.format);
                    }
                } else if self.texture_attempted.insert(gpu_key) {
                    if let Some((mip, is_vt)) = resolve_texture_mip_with_fallback(
                        mem,
                        exe_base,
                        orm_ptr,
                        o_layer,
                        PBR_AUX_CHANNEL_MAX_DIM,
                        |r, base, ptr, layer, dim| {
                            oodle_iostore::try_read_texture_mip_iostore(r, base, ptr, layer, dim)
                        },
                    ) {
                        orm_dims = [mip.width, mip.height];
                        orm_summary = summarize_orm_mip(&mip, resolved.orm_layout);
                        if let Some(sum) = orm_summary {
                            self.orm_summaries.insert(gpu_key, sum);
                        }
                        let mut uploaded_fmt = mip.format;
                        let mut uploaded = false;
                        if let Some(live_fmt) = map_linear_orm_pixel_format(mip.format, mip.width, mip.height) {
                            uploaded = backend.upload_texture(
                                gpu_key,
                                LiveTextureUpload {
                                    width: mip.width,
                                    height: mip.height,
                                    format: live_fmt,
                                    bytes: &mip.bytes,
                                },
                            );
                        }
                        if !uploaded {
                            if let Some(rgba8) = decode_mip_to_rgba8(&mip) {
                                uploaded = backend.upload_texture(
                                    gpu_key,
                                    LiveTextureUpload {
                                        width: mip.width,
                                        height: mip.height,
                                        format: LiveTextureFormat::Rgba8Unorm,
                                        bytes: &rgba8,
                                    },
                                );
                                uploaded_fmt = PixelFormatKind::Rgba8;
                            }
                        }
                        if uploaded {
                            orm_format = Some(uploaded_fmt);
                            record_uploaded_tex_meta(gpu_key, mip.width, mip.height, uploaded_fmt, is_vt);
                            has_orm_texture = true;
                            orm_gpu_key = gpu_key;
                        }
                    }
                }
            }
        }

        // Upload resident/IoStore 512–1024 px Emissive map (hardware sRGB BC or Rgba8Srgb fallback).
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
                    if let Some(meta) = lookup_uploaded_tex_meta(gpu_key) {
                        emissive_dims = [meta.width, meta.height];
                        emissive_format = Some(meta.format);
                    }
                } else if self.texture_attempted.insert(gpu_key) {
                    if let Some((mip, is_vt)) = resolve_texture_mip_with_fallback(
                        mem,
                        exe_base,
                        resolved.emissive_texture_ptr,
                        0,
                        PBR_AUX_CHANNEL_MAX_DIM,
                        |r, base, ptr, layer, dim| {
                            oodle_iostore::try_read_texture_mip_iostore(r, base, ptr, layer, dim)
                        },
                    ) {
                        emissive_dims = [mip.width, mip.height];
                        if emissive_color.is_none() {
                            if let Some(mean_rgb) = summarize_emissive_mip(&mip) {
                                emissive_color = Some([mean_rgb[0], mean_rgb[1], mean_rgb[2], 1.0]);
                            }
                        }
                        let mut uploaded_fmt = mip.format;
                        let mut uploaded = false;
                        if let Some(live_fmt) = map_albedo_pixel_format_for_dims(mip.format, mip.width, mip.height) {
                            uploaded = backend.upload_texture(
                                gpu_key,
                                LiveTextureUpload {
                                    width: mip.width,
                                    height: mip.height,
                                    format: live_fmt,
                                    bytes: &mip.bytes,
                                },
                            );
                        }
                        if !uploaded {
                            if let Some(rgba8) = decode_mip_to_rgba8(&mip) {
                                uploaded = backend.upload_texture(
                                    gpu_key,
                                    LiveTextureUpload {
                                        width: mip.width,
                                        height: mip.height,
                                        format: LiveTextureFormat::Rgba8Srgb,
                                        bytes: &rgba8,
                                    },
                                );
                                uploaded_fmt = PixelFormatKind::Rgba8;
                            }
                        }
                        if uploaded {
                            emissive_format = Some(uploaded_fmt);
                            record_uploaded_tex_meta(gpu_key, mip.width, mip.height, uploaded_fmt, is_vt);
                            has_emissive_texture = true;
                            emissive_gpu_key = gpu_key;
                        }
                    }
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
            let name = read_object_name(mem, exe_base, ptr).unwrap_or_default();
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
