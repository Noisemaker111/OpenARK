//! `SceneSnapshot` / `SceneSnapshotV2` save-load impls and v1->v2 replay packet build.

use super::*;

use super::io::*;

impl SceneSnapshot {
    pub fn save_to_file(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let file = File::create(path).map_err(|e| format!("create {}: {e}", path.display()))?;
        let mut w = BufWriter::with_capacity(1 << 20, file);
        let io = |e: std::io::Error| format!("write {}: {e}", path.display());

        w.write_all(MAGIC_V1).map_err(io)?;
        write_base_payload(self, &mut w).map_err(io)?;
        w.flush().map_err(io)?;
        Ok(())
    }

    /// Reads both `ARKVKSP1` and `ARKVKSP2` files (returning the base v1 `SceneSnapshot`).
    pub fn load_from_file(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
        let mut r = BufReader::with_capacity(1 << 20, file);
        let io = |e: std::io::Error| format!("read {}: {e}", path.display());

        let mut magic = [0u8; 8];
        r.read_exact(&mut magic).map_err(io)?;
        if &magic != MAGIC_V1 && &magic != MAGIC_V2 {
            return Err(format!("bad snapshot magic in {}", path.display()));
        }
        read_base_payload(&mut r, path)
    }
}

impl SceneSnapshotV2 {
    pub fn from_v1(base: SceneSnapshot) -> Self {
        Self {
            version: 2,
            base,
            materials: Vec::new(),
            nanite_meshes: Vec::new(),
            landscape_weightmaps: Vec::new(),
            clutter_batches: Vec::new(),
            slate_overlay: None,
            universal_materials: Vec::new(),
            material_table_hash: 0,
            material_bindings: Vec::new(),
            frame_params: None,
        }
    }

    pub fn save_to_file(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let file = File::create(path).map_err(|e| format!("create {}: {e}", path.display()))?;
        let mut w = BufWriter::with_capacity(1 << 20, file);
        let io = |e: std::io::Error| format!("write {}: {e}", path.display());

        w.write_all(MAGIC_V2).map_err(io)?;
        write_base_payload(&self.base, &mut w).map_err(io)?;

        // Section 1: Rich PBR material descriptors
        write_u32(&mut w, self.materials.len() as u32).map_err(io)?;
        for m in &self.materials {
            write_u64(&mut w, m.material_key).map_err(io)?;
            write_string(&mut w, &m.name).map_err(io)?;
            write_u64(&mut w, m.albedo_tex_key).map_err(io)?;
            write_u64(&mut w, m.normal_tex_key).map_err(io)?;
            write_u64(&mut w, m.orm_tex_key).map_err(io)?;
            write_u64(&mut w, m.emissive_tex_key).map_err(io)?;
            w.write_all(cast_slice(&m.base_tint)).map_err(io)?;
            w.write_all(cast_slice(&m.emissive_tint)).map_err(io)?;
            w.write_all(cast_slice(&m.pbr_scalars)).map_err(io)?;
            write_f32(&mut w, m.alpha_cutoff).map_err(io)?;
            write_u32(&mut w, m.flags).map_err(io)?;
        }

        // Section 2: Decoded Nanite cluster meshes
        write_u32(&mut w, self.nanite_meshes.len() as u32).map_err(io)?;
        for nm in &self.nanite_meshes {
            write_u64(&mut w, nm.key).map_err(io)?;
            write_u32(&mut w, nm.cluster_count).map_err(io)?;
            write_f32(&mut w, nm.lod_error_px).map_err(io)?;
            let legacy: Vec<LegacyLiveVertex> = nm
                .vertices
                .iter()
                .map(|v| LegacyLiveVertex {
                    pos: v.pos,
                    normal: v.normal,
                    uv: v.uv,
                })
                .collect();
            write_pod_vec(&mut w, &legacy).map_err(io)?;
            write_pod_vec(&mut w, &nm.indices).map_err(io)?;
            write_pod_vec(&mut w, &nm.material_keys).map_err(io)?;
        }

        // Section 3: Landscape multi-layer weightmap splat masks
        write_u32(&mut w, self.landscape_weightmaps.len() as u32).map_err(io)?;
        for lw in &self.landscape_weightmaps {
            write_u64(&mut w, lw.tile_mesh_key).map_err(io)?;
            write_u32(&mut w, lw.width).map_err(io)?;
            write_u32(&mut w, lw.height).map_err(io)?;
            write_u32(&mut w, lw.layer_count).map_err(io)?;
            write_u32(&mut w, lw.layer_names.len() as u32).map_err(io)?;
            for name in &lw.layer_names {
                write_string(&mut w, name).map_err(io)?;
            }
            write_pod_vec(&mut w, &lw.layer_albedo_keys).map_err(io)?;
            write_pod_vec(&mut w, &lw.layer_normal_keys).map_err(io)?;
            write_bytes(&mut w, &lw.splat_weights).map_err(io)?;
        }

        // Section 4: Clutter instance batches
        write_u32(&mut w, self.clutter_batches.len() as u32).map_err(io)?;
        for cb in &self.clutter_batches {
            write_u64(&mut w, cb.mesh_key).map_err(io)?;
            write_u64(&mut w, cb.material_key).map_err(io)?;
            write_u64(&mut w, cb.texture_key).map_err(io)?;
            write_pod_vec(&mut w, &cb.instances).map_err(io)?;
            let flags = u8::from(cb.alpha_masked) | (u8::from(cb.two_sided) << 1) | (u8::from(cb.cast_shadow) << 2);
            w.write_all(&[flags]).map_err(io)?;
        }

        // Section 5: Optional Slate HUD overlay buffer
        match &self.slate_overlay {
            Some(slate) => {
                w.write_all(&[1u8]).map_err(io)?;
                write_u32(&mut w, slate.width).map_err(io)?;
                write_u32(&mut w, slate.height).map_err(io)?;
                write_u32(&mut w, slate.blend_mode).map_err(io)?;
                write_bytes(&mut w, &slate.rgba8).map_err(io)?;
            }
            None => {
                w.write_all(&[0u8]).map_err(io)?;
            }
        }

        // Trailing v2 live PBR/environment sections (EOF-safe for earlier 5-section v2 files):
        w.write_all(&[V2_LIVE_EXT_TAG]).map_err(io)?;

        // Section 6: UniversalMaterialGpu storage-buffer table
        write_u64(&mut w, self.material_table_hash).map_err(io)?;
        write_u32(&mut w, self.universal_materials.len() as u32).map_err(io)?;
        for um in &self.universal_materials {
            w.write_all(&universal_material_to_exact_le_bytes(um)).map_err(io)?;
        }

        // Section 7: Per-material texture & slot bindings
        write_u32(&mut w, self.material_bindings.len() as u32).map_err(io)?;
        for mb in &self.material_bindings {
            write_u64(&mut w, mb.key).map_err(io)?;
            write_u32(&mut w, mb.binding.material_slot).map_err(io)?;
            write_u32(&mut w, mb.binding.feature_flags).map_err(io)?;
            write_u64(&mut w, mb.binding.albedo_tex_key).map_err(io)?;
            write_u64(&mut w, mb.binding.normal_tex_key).map_err(io)?;
            write_u64(&mut w, mb.binding.orm_tex_key).map_err(io)?;
            write_u64(&mut w, mb.binding.emissive_tex_key).map_err(io)?;
        }

        // Section 8: Active UE5 LiveFrameParams
        match &self.frame_params {
            Some(fp) => {
                w.write_all(&[1u8]).map_err(io)?;
                write_f32(&mut w, fp.sun_intensity).map_err(io)?;
                write_f32x3(&mut w, fp.sun_color_rgb).map_err(io)?;
                write_f32(&mut w, fp.sky_intensity).map_err(io)?;
                write_f32x3(&mut w, fp.sky_zenith_rgb).map_err(io)?;
                write_f32x3(&mut w, fp.sky_horizon_rgb).map_err(io)?;
                write_f32x3(&mut w, fp.lower_hemisphere_rgb).map_err(io)?;
                write_f32(&mut w, fp.fog_density).map_err(io)?;
                write_f32(&mut w, fp.fog_height_falloff).map_err(io)?;
                write_f32x3(&mut w, fp.fog_inscattering_rgb).map_err(io)?;
                write_f32(&mut w, fp.fog_start_distance).map_err(io)?;
                write_f32(&mut w, fp.cloud_bottom_km).map_err(io)?;
                write_f32(&mut w, fp.cloud_height_km).map_err(io)?;
                write_f32(&mut w, fp.exposure_ev100).map_err(io)?;
                write_f32(&mut w, fp.bloom_intensity).map_err(io)?;
                write_f32(&mut w, fp.ao_intensity).map_err(io)?;
            }
            None => {
                w.write_all(&[0u8]).map_err(io)?;
            }
        }

        // Section 9: Exact per-vertex [f32; 4] tangents (EOF-safe for earlier 5-/8-section v2 files)
        w.write_all(&[V2_TANGENT_EXT_TAG]).map_err(io)?;
        write_u32(&mut w, self.base.meshes.len() as u32).map_err(io)?;
        for m in &self.base.meshes {
            let tans: Vec<[f32; 4]> = m.vertices.iter().map(|v| v.tangent).collect();
            write_pod_vec(&mut w, &tans).map_err(io)?;
        }
        write_u32(&mut w, self.base.skinned_meshes.len() as u32).map_err(io)?;
        for m in &self.base.skinned_meshes {
            let tans: Vec<[f32; 4]> = m.vertices.iter().map(|v| v.tangent).collect();
            write_pod_vec(&mut w, &tans).map_err(io)?;
        }
        write_u32(&mut w, self.nanite_meshes.len() as u32).map_err(io)?;
        for nm in &self.nanite_meshes {
            let tans: Vec<[f32; 4]> = nm.vertices.iter().map(|v| v.tangent).collect();
            write_pod_vec(&mut w, &tans).map_err(io)?;
        }

        w.flush().map_err(io)?;
        Ok(())
    }

    /// Reads both `ARKVKSP1` (returning `version = 1` and empty v2 sections) and `ARKVKSP2`.
    pub fn load_from_file(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
        let mut r = BufReader::with_capacity(1 << 20, file);
        let io = |e: std::io::Error| format!("read {}: {e}", path.display());

        let mut magic = [0u8; 8];
        r.read_exact(&mut magic).map_err(io)?;
        let version = if &magic == MAGIC_V1 {
            1
        } else if &magic == MAGIC_V2 {
            2
        } else {
            return Err(format!("bad snapshot magic in {}", path.display()));
        };

        let mut base = read_base_payload(&mut r, path)?;
        if version == 1 {
            return Ok(Self {
                version: 1,
                base,
                materials: Vec::new(),
                nanite_meshes: Vec::new(),
                landscape_weightmaps: Vec::new(),
                clutter_batches: Vec::new(),
                slate_overlay: None,
                universal_materials: Vec::new(),
                material_table_hash: 0,
                material_bindings: Vec::new(),
                frame_params: None,
            });
        }

        // Section 1: PBR materials
        let mat_count = read_u32(&mut r).map_err(io)? as usize;
        let mut materials = Vec::with_capacity(mat_count);
        for _ in 0..mat_count {
            let material_key = read_u64(&mut r).map_err(io)?;
            let name = read_string(&mut r).map_err(io)?;
            let albedo_tex_key = read_u64(&mut r).map_err(io)?;
            let normal_tex_key = read_u64(&mut r).map_err(io)?;
            let orm_tex_key = read_u64(&mut r).map_err(io)?;
            let emissive_tex_key = read_u64(&mut r).map_err(io)?;
            let mut base_tint = [0.0f32; 4];
            let mut emissive_tint = [0.0f32; 4];
            let mut pbr_scalars = [0.0f32; 4];
            r.read_exact(bytemuck::cast_slice_mut(&mut base_tint)).map_err(io)?;
            r.read_exact(bytemuck::cast_slice_mut(&mut emissive_tint)).map_err(io)?;
            r.read_exact(bytemuck::cast_slice_mut(&mut pbr_scalars)).map_err(io)?;
            let alpha_cutoff = read_f32(&mut r).map_err(io)?;
            let flags = read_u32(&mut r).map_err(io)?;
            materials.push(SavedPbrMaterial {
                material_key,
                name,
                albedo_tex_key,
                normal_tex_key,
                orm_tex_key,
                emissive_tex_key,
                base_tint,
                emissive_tint,
                pbr_scalars,
                alpha_cutoff,
                flags,
            });
        }

        // Section 2: Decoded Nanite meshes
        let nanite_count = read_u32(&mut r).map_err(io)? as usize;
        let mut nanite_meshes = Vec::with_capacity(nanite_count);
        for _ in 0..nanite_count {
            let key = read_u64(&mut r).map_err(io)?;
            let cluster_count = read_u32(&mut r).map_err(io)?;
            let lod_error_px = read_f32(&mut r).map_err(io)?;
            let legacy_vertices = read_pod_vec::<LegacyLiveVertex>(&mut r).map_err(io)?;
            let indices = read_pod_vec::<u32>(&mut r).map_err(io)?;
            let material_keys = read_pod_vec::<u64>(&mut r).map_err(io)?;
            let vertices = upgrade_legacy_vertices(legacy_vertices, &indices);
            nanite_meshes.push(SavedNaniteMesh {
                key,
                cluster_count,
                lod_error_px,
                vertices,
                indices,
                material_keys,
            });
        }

        // Section 3: Landscape weightmaps
        let lw_count = read_u32(&mut r).map_err(io)? as usize;
        let mut landscape_weightmaps = Vec::with_capacity(lw_count);
        for _ in 0..lw_count {
            let tile_mesh_key = read_u64(&mut r).map_err(io)?;
            let width = read_u32(&mut r).map_err(io)?;
            let height = read_u32(&mut r).map_err(io)?;
            let layer_count = read_u32(&mut r).map_err(io)?;
            let name_count = read_u32(&mut r).map_err(io)? as usize;
            let mut layer_names = Vec::with_capacity(name_count);
            for _ in 0..name_count {
                layer_names.push(read_string(&mut r).map_err(io)?);
            }
            let layer_albedo_keys = read_pod_vec::<u64>(&mut r).map_err(io)?;
            let layer_normal_keys = read_pod_vec::<u64>(&mut r).map_err(io)?;
            let splat_weights = read_bytes(&mut r).map_err(io)?;
            landscape_weightmaps.push(SavedLandscapeWeightmap {
                tile_mesh_key,
                width,
                height,
                layer_count,
                layer_names,
                layer_albedo_keys,
                layer_normal_keys,
                splat_weights,
            });
        }

        // Section 4: Clutter batches
        let cb_count = read_u32(&mut r).map_err(io)? as usize;
        let mut clutter_batches = Vec::with_capacity(cb_count);
        for _ in 0..cb_count {
            let mesh_key = read_u64(&mut r).map_err(io)?;
            let material_key = read_u64(&mut r).map_err(io)?;
            let texture_key = read_u64(&mut r).map_err(io)?;
            let instances = read_pod_vec::<LiveInstance>(&mut r).map_err(io)?;
            let flags = read_u8(&mut r).map_err(io)?;
            clutter_batches.push(SavedClutterBatch {
                mesh_key,
                material_key,
                texture_key,
                instances,
                alpha_masked: (flags & 1) != 0,
                two_sided: (flags & 2) != 0,
                cast_shadow: (flags & 4) != 0,
            });
        }

        // Section 5: Optional Slate HUD overlay
        let has_slate = read_u8(&mut r).map_err(io)? != 0;
        let slate_overlay = if has_slate {
            let width = read_u32(&mut r).map_err(io)?;
            let height = read_u32(&mut r).map_err(io)?;
            let blend_mode = read_u32(&mut r).map_err(io)?;
            let rgba8 = read_bytes(&mut r).map_err(io)?;
            Some(SavedSlateOverlay {
                width,
                height,
                blend_mode,
                rgba8,
            })
        } else {
            None
        };

        // Optional trailing Sections 6–8 (EOF-safe for earlier 5-section ARKVKSP2 files)
        let (universal_materials, material_table_hash, material_bindings, frame_params) = match read_u8(&mut r) {
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => (Vec::new(), 0, Vec::new(), None),
            Err(e) => return Err(io(e)),
            Ok(V2_LIVE_EXT_TAG) => {
                // Section 6: UniversalMaterialGpu table
                let table_hash = read_u64(&mut r).map_err(io)?;
                let um_count = read_u32(&mut r).map_err(io)? as usize;
                let mut u_mats = Vec::with_capacity(um_count);
                let mut raw = [0u8; UniversalMaterialGpu::SIZE_BYTES];
                for _ in 0..um_count {
                    r.read_exact(&mut raw).map_err(io)?;
                    u_mats.push(universal_material_from_le_bytes(&raw));
                }

                // Section 7: Per-material texture & slot bindings
                let mb_count = read_u32(&mut r).map_err(io)? as usize;
                let mut m_binds = Vec::with_capacity(mb_count);
                for _ in 0..mb_count {
                    let key = read_u64(&mut r).map_err(io)?;
                    let material_slot = read_u32(&mut r).map_err(io)?;
                    let feature_flags = read_u32(&mut r).map_err(io)?;
                    let albedo_tex_key = read_u64(&mut r).map_err(io)?;
                    let normal_tex_key = read_u64(&mut r).map_err(io)?;
                    let orm_tex_key = read_u64(&mut r).map_err(io)?;
                    let emissive_tex_key = read_u64(&mut r).map_err(io)?;
                    m_binds.push(SavedMaterialBinding {
                        key,
                        binding: LiveMaterialBinding {
                            material_slot,
                            feature_flags,
                            albedo_tex_key,
                            normal_tex_key,
                            orm_tex_key,
                            emissive_tex_key,
                        },
                    });
                }

                // Section 8: Active LiveFrameParams
                let has_fp = read_u8(&mut r).map_err(io)? != 0;
                let fp = if has_fp {
                    Some(LiveFrameParams {
                        sun_intensity: read_f32(&mut r).map_err(io)?,
                        sun_color_rgb: read_f32x3(&mut r).map_err(io)?,
                        sky_intensity: read_f32(&mut r).map_err(io)?,
                        sky_zenith_rgb: read_f32x3(&mut r).map_err(io)?,
                        sky_horizon_rgb: read_f32x3(&mut r).map_err(io)?,
                        lower_hemisphere_rgb: read_f32x3(&mut r).map_err(io)?,
                        fog_density: read_f32(&mut r).map_err(io)?,
                        fog_height_falloff: read_f32(&mut r).map_err(io)?,
                        fog_inscattering_rgb: read_f32x3(&mut r).map_err(io)?,
                        fog_start_distance: read_f32(&mut r).map_err(io)?,
                        cloud_bottom_km: read_f32(&mut r).map_err(io)?,
                        cloud_height_km: read_f32(&mut r).map_err(io)?,
                        exposure_ev100: read_f32(&mut r).map_err(io)?,
                        bloom_intensity: read_f32(&mut r).map_err(io)?,
                        ao_intensity: read_f32(&mut r).map_err(io)?,
                    })
                } else {
                    None
                };
                (u_mats, table_hash, m_binds, fp)
            }
            Ok(other) => {
                return Err(format!(
                    "unknown ARKVKSP2 extension tag 0x{other:02x} in {}",
                    path.display()
                ));
            }
        };

        // Optional trailing Section 9: exact recorded per-vertex tangents (EOF-safe for earlier
        // 5-section and 8-section ARKVKSP2 files, which retain UV-synthesized tangents).
        match read_u8(&mut r) {
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {}
            Err(e) => return Err(io(e)),
            Ok(V2_TANGENT_EXT_TAG) => {
                let mesh_tan_count = read_u32(&mut r).map_err(io)? as usize;
                for i in 0..mesh_tan_count {
                    let tans = read_pod_vec::<[f32; 4]>(&mut r).map_err(io)?;
                    if let Some(m) = base.meshes.get_mut(i) {
                        if tans.len() == m.vertices.len() {
                            for (v, t) in m.vertices.iter_mut().zip(tans) {
                                v.tangent = t;
                            }
                        }
                    }
                }
                let skel_tan_count = read_u32(&mut r).map_err(io)? as usize;
                for i in 0..skel_tan_count {
                    let tans = read_pod_vec::<[f32; 4]>(&mut r).map_err(io)?;
                    if let Some(m) = base.skinned_meshes.get_mut(i) {
                        if tans.len() == m.vertices.len() {
                            for (v, t) in m.vertices.iter_mut().zip(tans) {
                                v.tangent = t;
                            }
                        }
                    }
                }
                let nanite_tan_count = read_u32(&mut r).map_err(io)? as usize;
                for i in 0..nanite_tan_count {
                    let tans = read_pod_vec::<[f32; 4]>(&mut r).map_err(io)?;
                    if let Some(nm) = nanite_meshes.get_mut(i) {
                        if tans.len() == nm.vertices.len() {
                            for (v, t) in nm.vertices.iter_mut().zip(tans) {
                                v.tangent = t;
                            }
                        }
                    }
                }
            }
            Ok(other) => {
                return Err(format!(
                    "unknown ARKVKSP2 tangent extension tag 0x{other:02x} in {}",
                    path.display()
                ));
            }
        }

        Ok(Self {
            version: 2,
            base,
            materials,
            nanite_meshes,
            landscape_weightmaps,
            clutter_batches,
            slate_overlay,
            universal_materials,
            material_table_hash,
            material_bindings,
            frame_params,
        })
    }

    /// Merges any v2 clutter instance batches into a cloned `LiveFramePacket` so offline replay
    /// can draw them through the existing mesh pipelines alongside base draws.
    pub fn build_replay_packet(&self) -> LiveFramePacket {
        let mut pkt = LiveFramePacket {
            view_projection: self.base.packet.view_projection,
            inv_view_projection: self.base.packet.inv_view_projection,
            camera_world_z: self.base.packet.camera_world_z,
            water_level_rel_z: self.base.packet.water_level_rel_z,
            water_enabled: self.base.packet.water_enabled,
            time_seconds: self.base.packet.time_seconds,
            sun_direction: self.base.packet.sun_direction,
            sun_color: self.base.packet.sun_color,
            sun_intensity: self.base.packet.sun_intensity,
            instances: self.base.packet.instances.clone(),
            skinned_instances: self.base.packet.skinned_instances.clone(),
            bone_matrices: self.base.packet.bone_matrices.clone(),
            lights: self.base.packet.lights.clone(),
            draws: self.base.packet.draws.clone(),
            skinned_draws: self.base.packet.skinned_draws.clone(),
            landscape_draws: self.base.packet.landscape_draws.clone(),
        };
        for batch in &self.clutter_batches {
            if batch.instances.is_empty() {
                continue;
            }
            let mesh_idx_count = self
                .base
                .meshes
                .iter()
                .find(|m| m.key == batch.mesh_key)
                .map(|m| m.indices.len() as u32)
                .or_else(|| {
                    self.nanite_meshes
                        .iter()
                        .find(|m| m.key == batch.mesh_key)
                        .map(|m| m.indices.len() as u32)
                })
                .unwrap_or(0);
            if mesh_idx_count == 0 {
                continue;
            }
            let start = pkt.instances.len() as u32;
            pkt.instances.extend_from_slice(&batch.instances);
            let end = pkt.instances.len() as u32;
            pkt.draws.push(LiveMeshDraw {
                mesh_key: batch.mesh_key,
                texture_key: batch.texture_key,
                indices: 0..mesh_idx_count,
                instances: start..end,
                alpha_masked: batch.alpha_masked,
                two_sided: batch.two_sided,
                cast_shadow: batch.cast_shadow,
                near_shadow: batch.cast_shadow,
                shadow_only: false,
            });
        }
        pkt
    }
}
