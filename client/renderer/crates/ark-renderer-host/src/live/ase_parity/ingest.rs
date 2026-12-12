//! `LiveState` ASE parity ingestion, GPU sync, and skeletal evaluation.

use super::convert::{
    build_ase_landscape_heightmap_mesh, build_ase_landscape_weightmap_splat, decode_ase_skeletal_lod0,
    map_ue45_blend_mode, translate_ase_material_pod,
};
use super::*;

// ---------------------------------------------------------------------------
// 6. `LiveState` integration: ingestion, GPU sync, and ASE skeletal evaluation
// ---------------------------------------------------------------------------

impl LiveState {
    #[inline]
    pub(crate) fn is_ase_engine(&self) -> bool {
        self.telemetry.engine_flavor == ark_vk_renderer::scene_abi::EngineFlavor::AseUe45 as u32
    }

    #[inline]
    pub(crate) fn has_ase_parity_skeletal(&self) -> bool {
        self.ase_parity.active && (!self.ase_parity.skeletal_palettes.is_empty() || self.is_ase_engine())
    }

    /// Ingests validated `'ARKP'` v1 parity payloads (materials, resident texture mips, landscape
    /// surfaces/layers, skeletal bone palettes, and skeletal LOD0 descriptors) into `LiveState`.
    ///
    /// Runs cleanly both with a live Vulkan `LiveBackend` (uploading textures, `UniversalMaterialGpu`
    /// bindings, and landscape weightmaps immediately) and offline without GPU (populating all CPU
    /// caches & parity audit metadata and marking `gpu_sync_needed` for deferred upload).
    pub(crate) fn ingest_ase_parity(&mut self, pending: &mut PendingAseParityUpdate) {
        if !pending.has_parity {
            return;
        }
        self.ase_parity.active = true;

        // 1. Ingest resident ASE texture mips (`AseTextureMipPod` + `texture_bytes`).
        let mut new_textures = false;
        for tex in &pending.textures {
            if tex.texture_ptr == 0 {
                continue;
            }
            let start = tex.byte_offset as usize;
            let end = start.saturating_add(tex.byte_len as usize);
            let slice = if end <= pending.texture_bytes.len() && tex.byte_len > 0 {
                &pending.texture_bytes[start..end]
            } else {
                &[]
            };
            let should_update = match self.ase_parity.textures.get(&tex.texture_ptr) {
                None => true,
                Some(existing) => {
                    (existing.bytes.is_empty() && !slice.is_empty())
                        || (slice.len() > existing.bytes.len() && tex.mip_size_x >= existing.pod.mip_size_x)
                }
            };
            if should_update {
                self.ase_parity.textures.insert(
                    tex.texture_ptr,
                    CachedAseTexture {
                        pod: *tex,
                        pixel_format: map_ue45_pixel_format(tex.pixel_format),
                        bytes: slice.to_vec(),
                    },
                );
                // Allow newly arrived higher-res bytes to re-upload cleanly.
                self.ase_parity.uploaded_tex_keys.remove(&tex.texture_ptr);
                self.ase_parity
                    .uploaded_tex_keys
                    .remove(&channel_tex_key(tex.texture_ptr, NORMAL_TEX_KEY_BIT, 0));
                self.ase_parity
                    .uploaded_tex_keys
                    .remove(&channel_tex_key(tex.texture_ptr, ORM_TEX_KEY_BIT, 0));
                self.ase_parity
                    .uploaded_tex_keys
                    .remove(&channel_tex_key(tex.texture_ptr, EMISSIVE_TEX_KEY_BIT, 0));
                new_textures = true;
            }
        }

        // 2. Ingest ASE PBR materials -> `ark_material_bridge::translate_material` -> `material_table` + `materials`.
        for mat in &pending.materials {
            if mat.material_ptr == 0 {
                continue;
            }
            let changed = self
                .ase_parity
                .raw_materials
                .get(&mat.material_ptr)
                .is_none_or(|prev| prev != mat);
            if changed || new_textures || !self.materials.contains_key(&mat.material_ptr) {
                self.ase_parity.raw_materials.insert(mat.material_ptr, *mat);
                self.ase_parity.gpu_bound_materials.remove(&mat.material_ptr);
                self.ingest_single_ase_material(*mat);
            }
        }

        // 3. Ingest ASE landscape surfaces & layers -> semantic 4-channel weightmap splats.
        for surf in &pending.landscape_surfaces {
            if surf.component_ptr == 0 {
                continue;
            }
            self.ase_parity.landscape_surfaces.insert(surf.component_ptr, *surf);
            let l_start = surf.layer_offset as usize;
            let l_end = l_start.saturating_add(surf.layer_count as usize);
            let layers = if l_end <= pending.landscape_layers.len() {
                &pending.landscape_layers[l_start..l_end]
            } else {
                &[]
            };
            let needs_splat = new_textures || !self.ase_parity.landscape_weightmaps.contains_key(&surf.component_ptr);
            if needs_splat {
                if let Some(splat) = build_ase_landscape_weightmap_splat(surf, layers, &self.ase_parity.textures) {
                    let tile_audit_key = format!("LandscapeTile_X{}_Y{}", surf.section_base_x, surf.section_base_y);
                    if !self.ase_parity.landscape_weightmaps.contains_key(&surf.component_ptr) {
                        self.weightmap_tiles_real = self.weightmap_tiles_real.saturating_add(1);
                    }
                    self.landscape_audit_meta.insert(
                        surf.component_ptr,
                        LandscapeTileAuditMeta {
                            tile_key: tile_audit_key,
                            weightmap_source: WeightmapSource::RealUeWeightmap,
                            layer_names: splat.layer_names.clone(),
                            missing_layer_textures: Vec::new(),
                            ue_grass_varieties: 0,
                            ue_foliage_instances: 0,
                        },
                    );
                    self.landscape_weightmap_synced
                        .insert(surf.component_ptr, surf.heightmap_texture_ptr);
                    self.ase_parity.landscape_weightmaps.insert(surf.component_ptr, splat);
                    self.ase_parity.gpu_sync_needed = true;
                }
            }
        }

        // 4. Ingest live animated skeletal bone palettes (`AseSkeletalSkinningPod` + `AseBoneMatrixPod`).
        if !pending.skeletal_skins.is_empty() {
            self.ase_parity.skeletal_palettes.clear();
            for skin in &pending.skeletal_skins {
                if skin.component_ptr == 0 {
                    continue;
                }
                let start = skin.bone_matrix_offset as usize;
                let end = start.saturating_add(skin.bone_matrix_count as usize);
                if end > pending.skeletal_bones.len() {
                    continue;
                }
                let bones: Vec<LiveBoneMatrix> = pending.skeletal_bones[start..end]
                    .iter()
                    .map(|m| m.to_live_bone_matrix())
                    .collect();
                self.ase_parity.skeletal_palettes.insert(
                    skin.component_ptr,
                    CachedAseSkeletalPalette {
                        skeletal_mesh_ptr: skin.skeletal_mesh_ptr,
                        source_kind: skin.source_kind,
                        has_inv_bind_matrices: skin.has_inv_bind_matrices != 0,
                        bones,
                    },
                );
            }
        }

        // 5. Ingest skeletal LOD0 buffer descriptors (`AseSkeletalLod0Pod`).
        for lod in &pending.skeletal_lods {
            if lod.skeletal_mesh_ptr == 0 {
                continue;
            }
            let changed = self
                .ase_parity
                .skeletal_lods
                .get(&lod.skeletal_mesh_ptr)
                .is_none_or(|prev| {
                    prev.vertex_data_ptr != lod.vertex_data_ptr
                        || prev.index_data_ptr != lod.index_data_ptr
                        || prev.num_vertices != lod.num_vertices
                        || prev.index_count != lod.index_count
                });
            if changed {
                self.ase_parity.skeletal_lods.insert(lod.skeletal_mesh_ptr, *lod);
                self.ase_parity.skeletal_lods_decoded.remove(&lod.skeletal_mesh_ptr);
                self.ase_parity.gpu_sync_needed = true;
            }
        }

        if new_textures || !pending.materials.is_empty() {
            self.ase_parity.gpu_sync_needed = true;
        }
        pending.has_parity = false;
    }

    fn ingest_single_ase_material(&mut self, pod: AseMaterialPbrPod) {
        if self.material_table.is_empty() {
            self.material_table = new_material_table_with_sentinel();
        }
        let has_albedo = self
            .ase_parity
            .textures
            .get(&pod.albedo_texture_ptr)
            .is_some_and(|t| !t.bytes.is_empty() && t.pixel_format.is_some());
        let has_normal = self
            .ase_parity
            .textures
            .get(&pod.normal_texture_ptr)
            .is_some_and(|t| !t.bytes.is_empty() && t.pixel_format.is_some());
        let has_orm = self
            .ase_parity
            .textures
            .get(&pod.orm_texture_ptr)
            .is_some_and(|t| !t.bytes.is_empty() && t.pixel_format.is_some());
        let has_emissive = self
            .ase_parity
            .textures
            .get(&pod.emissive_texture_ptr)
            .is_some_and(|t| !t.bytes.is_empty() && t.pixel_format.is_some());

        let orm_summary = if has_orm {
            let gpu_key = channel_tex_key(pod.orm_texture_ptr, ORM_TEX_KEY_BIT, 0);
            if let Some(&cached) = self.orm_summaries.get(&gpu_key) {
                Some(cached)
            } else if let Some(mip) = self
                .ase_parity
                .textures
                .get(&pod.orm_texture_ptr)
                .and_then(CachedAseTexture::as_mip_data)
            {
                let sum = summarize_orm_mip(&mip, OrmChannelLayout::Orm);
                if let Some(s) = sum {
                    self.orm_summaries.insert(gpu_key, s);
                }
                sum
            } else {
                None
            }
        } else {
            None
        };

        let emissive_mean = if has_emissive && (pod.param_flags & ASE_MAT_HAS_EMISSIVE_COLOR) == 0 {
            self.ase_parity
                .textures
                .get(&pod.emissive_texture_ptr)
                .and_then(CachedAseTexture::as_mip_data)
                .and_then(|mip| summarize_emissive_mip(&mip))
        } else {
            None
        };

        let bind_key = if map_ue45_blend_mode(pod.blend_mode) == BlendModeKind::Translucent {
            0
        } else {
            material_bind_key(pod.material_ptr)
        };
        let (translated, mut info) = translate_ase_material_pod(
            &pod,
            &self.ase_parity.textures,
            orm_summary,
            emissive_mean,
            has_albedo,
            has_normal,
            has_orm,
            has_emissive,
            0,
            bind_key,
        );
        let slot = self.material_table.insert(pod.material_ptr, translated.gpu);
        info.universal_slot = slot.0;
        self.materials.insert(pod.material_ptr, info);
    }

    /// Synchronizes all pending ASE parity textures, material bind groups, landscape heightmap/weightmap
    /// splats, and skeletal LOD0 vertex/index buffers onto `LiveBackend` once initialized (zero steady-state work).
    pub(crate) fn sync_ase_parity_to_gpu<R: MemoryReader>(&mut self, reader: &R) {
        if !self.ase_parity.active || !self.ase_parity.gpu_sync_needed {
            return;
        }

        // 1. Decode any pending ASE skeletal LOD0 buffers into `self.skeletal_meshes` & upload to GPU.
        let pending_lods: Vec<AseSkeletalLod0Pod> = self
            .ase_parity
            .skeletal_lods
            .values()
            .filter(|lod| !self.ase_parity.skeletal_lods_decoded.contains(&lod.skeletal_mesh_ptr))
            .copied()
            .collect();
        for lod in pending_lods {
            self.ase_parity.skeletal_lods_decoded.insert(lod.skeletal_mesh_ptr);
            if let Some((verts, indices, center, extent)) = decode_ase_skeletal_lod0(reader, &lod) {
                let radius = (extent[0] * extent[0] + extent[1] * extent[1] + extent[2] * extent[2]).sqrt();
                let num_tris = (indices.len() / 3) as u32;
                if let Some(backend) = self.backend.as_mut() {
                    backend.upload_skinned_mesh(lod.skeletal_mesh_ptr | SKELETAL_KEY_BIT, &verts, &indices);
                }
                let meta = CachedMeshMeta {
                    center,
                    extent,
                    radius,
                    near_sections: vec![MeshSection {
                        material_index: 0,
                        first_index: 0,
                        num_triangles: num_tris,
                    }],
                    mid_sections: None,
                    far_sections: None,
                    material_ptrs: Vec::new(),
                    mesh_name: format!("ASE_SkelMesh_{:#x}", lod.skeletal_mesh_ptr),
                    skip_as_volume: false,
                    is_water_plane: false,
                    is_hlod: false,
                    is_underwater_prop: false,
                    is_foliage_name: false,
                    is_rock_name: false,
                    is_bark_name: false,
                    is_obelisk_name: false,
                    has_tangents: true,
                };
                self.skeletal_meshes.insert(
                    lod.skeletal_mesh_ptr,
                    Some(CachedSkeletalMeta {
                        meta,
                        inv_bind_matrices: Vec::new(),
                        has_skin_weights: true,
                        is_fpv_arms: false,
                    }),
                );
            }
        }

        // 2. Synthesize ASE landscape heightmap meshes when resident heightmap bytes are available.
        let landscape_surfaces: Vec<AseLandscapeSurfacePod> =
            self.ase_parity.landscape_surfaces.values().copied().collect();
        for surf in &landscape_surfaces {
            if !self.landscape_tiles.contains_key(&surf.component_ptr) && surf.heightmap_texture_ptr != 0 {
                if let Some((verts, indices, center, extent)) =
                    build_ase_landscape_heightmap_mesh(surf, &self.ase_parity.textures)
                {
                    if let Some(backend) = self.backend.as_mut() {
                        backend.upload_mesh(surf.component_ptr | LANDSCAPE_KEY_BIT, &verts, &indices);
                    }
                    self.landscape_tiles.insert(
                        surf.component_ptr,
                        Some(CachedLandscapeTile {
                            heightmap_texture_ptr: surf.heightmap_texture_ptr,
                            is_chaos_heightfield: false,
                            has_far_mesh: false,
                            local_center: center,
                            local_extent: extent,
                        }),
                    );
                }
            }
        }

        // Remaining steps require an initialized Vulkan `LiveBackend`.
        if self.backend.is_none() {
            return;
        }

        // 3. Upload resident ASE PBR channel textures (Albedo, Normal, ORM, Emissive) & register material bindings.
        let mat_pods: Vec<AseMaterialPbrPod> = self
            .ase_parity
            .raw_materials
            .values()
            .filter(|m| !self.ase_parity.gpu_bound_materials.contains(&m.material_ptr))
            .copied()
            .collect();
        for pod in mat_pods {
            let albedo_ok = self.upload_ase_channel_texture(pod.albedo_texture_ptr, AseTexRole::Albedo);
            let normal_key = channel_tex_key(pod.normal_texture_ptr, NORMAL_TEX_KEY_BIT, 0);
            let normal_ok = self.upload_ase_channel_texture(pod.normal_texture_ptr, AseTexRole::Normal);
            let orm_key = channel_tex_key(pod.orm_texture_ptr, ORM_TEX_KEY_BIT, 0);
            let orm_ok = self.upload_ase_channel_texture(pod.orm_texture_ptr, AseTexRole::Orm);
            let emissive_key = channel_tex_key(pod.emissive_texture_ptr, EMISSIVE_TEX_KEY_BIT, 0);
            let emissive_ok = self.upload_ase_channel_texture(pod.emissive_texture_ptr, AseTexRole::Emissive);

            if let Some(info) = self.materials.get_mut(&pod.material_ptr) {
                info.has_gpu_texture = albedo_ok;
                info.has_normal_texture = normal_ok;
                info.has_orm_texture = orm_ok;
                info.has_emissive_texture = emissive_ok;
                if !info.skip_material {
                    let bind_key = material_bind_key(pod.material_ptr);
                    if let Some(backend) = self.backend.as_mut() {
                        backend.register_material_binding(
                            bind_key,
                            LiveMaterialBinding {
                                material_slot: info.universal_slot,
                                feature_flags: info.universal_flags,
                                albedo_tex_key: if albedo_ok { pod.albedo_texture_ptr } else { 0 },
                                normal_tex_key: if normal_ok { normal_key } else { 0 },
                                orm_tex_key: if orm_ok { orm_key } else { 0 },
                                emissive_tex_key: if emissive_ok { emissive_key } else { 0 },
                            },
                        );
                    }
                    info.gpu_material_bind_key = bind_key;
                }
            }
            self.ase_parity.gpu_bound_materials.insert(pod.material_ptr);
        }

        // 4. Upload any standalone resident ASE textures not referenced by a material slot.
        let standalone_tex_ptrs: Vec<(u64, u8, u32)> = self
            .ase_parity
            .textures
            .values()
            .filter(|t| !t.bytes.is_empty() && t.pixel_format.is_some())
            .map(|t| (t.pod.texture_ptr, t.pod.compression_settings, t.pod.pixel_format))
            .collect();
        for (ptr, comp, pf) in standalone_tex_ptrs {
            let role = if comp == 1 || pf == 23 {
                AseTexRole::Normal
            } else if comp == 2 {
                AseTexRole::Orm
            } else {
                AseTexRole::Albedo
            };
            let _ = self.upload_ase_channel_texture(ptr, role);
        }

        // 5. Upload semantic 4-channel landscape weightmap splat textures to `LiveBackend`.
        if let Some(backend) = self.backend.as_mut() {
            for (&comp_ptr, splat) in &mut self.ase_parity.landscape_weightmaps {
                if !splat.gpu_uploaded {
                    let tile_key = comp_ptr | LANDSCAPE_KEY_BIT;
                    if backend.upload_landscape_weightmap(
                        tile_key,
                        splat.width,
                        splat.height,
                        &splat.semantic_splat_rgba8,
                    ) {
                        splat.gpu_uploaded = true;
                    }
                }
            }
        }

        self.ase_parity.gpu_sync_needed = false;
    }

    fn upload_ase_channel_texture(&mut self, tex_ptr: u64, role: AseTexRole) -> bool {
        if tex_ptr == 0 {
            return false;
        }
        let gpu_key = match role {
            AseTexRole::Albedo => tex_ptr,
            AseTexRole::Normal => channel_tex_key(tex_ptr, NORMAL_TEX_KEY_BIT, 0),
            AseTexRole::Orm => channel_tex_key(tex_ptr, ORM_TEX_KEY_BIT, 0),
            AseTexRole::Emissive => channel_tex_key(tex_ptr, EMISSIVE_TEX_KEY_BIT, 0),
        };
        if self.ase_parity.uploaded_tex_keys.contains(&gpu_key) {
            return self.backend.as_ref().is_some_and(|b| b.has_texture(gpu_key));
        }
        let Some(mip) = self
            .ase_parity
            .textures
            .get(&tex_ptr)
            .and_then(CachedAseTexture::as_mip_data)
        else {
            return false;
        };
        let Some(backend) = self.backend.as_mut() else {
            return false;
        };
        let uploaded = match role {
            AseTexRole::Albedo => {
                let mut ok = false;
                if let Some(live_fmt) = map_albedo_pixel_format(mip.format) {
                    ok = backend.upload_texture(
                        gpu_key,
                        LiveTextureUpload {
                            width: mip.width,
                            height: mip.height,
                            format: live_fmt,
                            bytes: &mip.bytes,
                        },
                    );
                }
                if !ok {
                    if let Some(rgba8) = decode_mip_to_rgba8(&mip) {
                        ok = backend.upload_texture(
                            gpu_key,
                            LiveTextureUpload {
                                width: mip.width,
                                height: mip.height,
                                format: LiveTextureFormat::Rgba8Srgb,
                                bytes: &rgba8,
                            },
                        );
                    }
                }
                ok
            }
            AseTexRole::Normal => decode_normal_mip_to_rgba8(&mip).is_some_and(|rgba8| {
                backend.upload_texture(
                    gpu_key,
                    LiveTextureUpload {
                        width: mip.width,
                        height: mip.height,
                        format: LiveTextureFormat::Rgba8Unorm,
                        bytes: &rgba8,
                    },
                )
            }),
            AseTexRole::Orm => decode_mip_to_rgba8(&mip).is_some_and(|rgba8| {
                backend.upload_texture(
                    gpu_key,
                    LiveTextureUpload {
                        width: mip.width,
                        height: mip.height,
                        format: LiveTextureFormat::Rgba8Unorm,
                        bytes: &rgba8,
                    },
                )
            }),
            AseTexRole::Emissive => decode_mip_to_rgba8(&mip).is_some_and(|rgba8| {
                backend.upload_texture(
                    gpu_key,
                    LiveTextureUpload {
                        width: mip.width,
                        height: mip.height,
                        format: LiveTextureFormat::Rgba8Srgb,
                        bytes: &rgba8,
                    },
                )
            }),
        };
        if uploaded {
            self.ase_parity.uploaded_tex_keys.insert(gpu_key);
        }
        uploaded
    }

    /// Evaluates visible ASE GPU-skinned skeletal draws using pre-extracted `'ARKP'` bone palettes
    /// (`AseSkeletalSkinningPod` + `AseBoneMatrixPod`), avoiding any UE 5.8 raw memory reads while
    /// feeding the exact same `LiveSkinnedInstance` / `LiveSkinnedDraw` / `LiveBoneMatrix` pipeline.
    pub(crate) fn evaluate_ase_skeletal_draws(
        &self,
        camera: CameraSnapshot,
        frustum: &FrustumPlanes6,
        sun_frustum: &FrustumPlanes6,
        skinned_instances: &mut Vec<LiveSkinnedInstance>,
        skinned_draws: &mut Vec<LiveSkinnedDraw>,
        bone_matrices: &mut Vec<LiveBoneMatrix>,
    ) -> (u32, u32, u32) {
        let mut skeletal_input_count = 0u32;
        let mut skeletal_drawn = 0u32;
        let mut behind_shadow_drawn = 0u32;

        for pod in &self.skeletal {
            if pod.visible == 0 || pod.hidden_in_game != 0 {
                continue;
            }
            skeletal_input_count = skeletal_input_count.saturating_add(1);
            let owner_no_see = (pod._pad & SKEL_FLAG_OWNER_NO_SEE) != 0;
            let only_owner_see = (pod._pad & SKEL_FLAG_ONLY_OWNER_SEE) != 0;

            let Some(Some(skel_meta)) = self.skeletal_meshes.get(&pod.skinned_asset_ptr) else {
                continue;
            };
            let rows = transform_rows(pod.transform, camera.origin);
            let (wc, we, radius) = world_aabb(rows, skel_meta.meta.center, skel_meta.meta.extent);
            let dist_sq = wc[0] * wc[0] + wc[1] * wc[1] + wc[2] * wc[2];

            if owner_no_see && dist_sq < 250.0 * 250.0 {
                continue;
            }
            let is_fpv_arms = only_owner_see || skel_meta.is_fpv_arms;
            let near_bound = radius + 50.0;
            if !is_fpv_arms
                && dist_sq <= near_bound * near_bound
                && contains_camera(rows, skel_meta.meta.center, skel_meta.meta.extent)
            {
                continue;
            }
            let in_cam = is_fpv_arms || frustum.intersects_aabb_ce(wc[0], wc[1], wc[2], we[0], we[1], we[2]);
            let in_sun = !is_fpv_arms
                && dist_sq <= SHADOW_CASCADE_DIST_SQ
                && radius >= 60.0
                && sun_frustum.intersects_aabb_ce(wc[0], wc[1], wc[2], we[0], we[1], we[2]);
            if !in_cam && !in_sun {
                continue;
            }
            if in_cam && !is_fpv_arms && dist_sq > 250_000.0 && radius * radius < dist_sq * STATIC_MIN_PROJ_RATIO_SQ {
                continue;
            }

            let bone_base = bone_matrices.len() as u32;
            let bone_count = if is_fpv_arms || dist_sq <= SKEL_SKIN_MAX_DIST_SQ {
                if let Some(pal) = self.ase_parity.skeletal_palettes.get(&pod.component_ptr) {
                    if !pal.bones.is_empty() {
                        bone_matrices.extend_from_slice(&pal.bones);
                        pal.bones.len() as u32
                    } else {
                        0
                    }
                } else {
                    0
                }
            } else {
                0
            };

            let mesh_key = pod.skinned_asset_ptr | SKELETAL_KEY_BIT;
            let cast_shadow = !is_fpv_arms && dist_sq <= SHADOW_CASCADE_DIST_SQ;
            let shadow_only = !in_cam;

            let mut emitted_any = false;
            for sec in &skel_meta.meta.near_sections {
                let mat_ptr = skel_meta
                    .meta
                    .material_ptrs
                    .get(sec.material_index as usize)
                    .copied()
                    .unwrap_or(0);
                let mat_info = self.materials.get(&mat_ptr);
                if mat_info.is_some_and(|m| m.skip_material) {
                    continue;
                }
                let (inst, alpha_masked, two_sided, tex_key) =
                    build_instance_shading(rows, &skel_meta.meta, mat_info, false);
                let inst_idx = skinned_instances.len() as u32;
                skinned_instances.push(LiveSkinnedInstance {
                    rows: inst.rows,
                    tint: inst.tint,
                    material_params: inst.material_params,
                    bone_base,
                    bone_count,
                    _pad: [0; 2],
                });
                skinned_draws.push(LiveSkinnedDraw {
                    mesh_key,
                    texture_key: tex_key,
                    indices: sec.first_index..(sec.first_index + sec.num_triangles * 3),
                    instances: inst_idx..(inst_idx + 1),
                    alpha_masked,
                    two_sided,
                    cast_shadow,
                    shadow_only,
                });
                emitted_any = true;
            }
            if emitted_any {
                if shadow_only {
                    behind_shadow_drawn += 1;
                } else {
                    skeletal_drawn += 1;
                }
            }
        }

        (skeletal_input_count, skeletal_drawn, behind_shadow_drawn)
    }
}
