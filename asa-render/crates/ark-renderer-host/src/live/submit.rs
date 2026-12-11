//! Per-frame scene sync, camera update, frustum/draw submission, and snapshot dump orchestration.

use super::*;

impl LiveState {
    pub fn render(&mut self) -> Result<(), String> {
        let camera = self.camera.take().ok_or("no fresh live snapshot")?;
        if self.backend.is_none() {
            let mut backend = LiveBackend::new(self.width, self.height)?;
            if std::env::var_os("ASA_RENDERER_DUMP_SCENE").is_some() {
                backend.enable_snapshot_capture();
            }
            backend.set_frame_params(self.active_frame_params);
            eprintln!("ark_renderer_host live Vulkan 2D adapter {}", backend.adapter);
            self.backend = Some(backend);
        }
        self.telemetry.avx2_fma_active = u32::from(has_avx2_fma());

        let project = view_projection(camera);
        let inv_project = mat4_inverse(&project).ok_or("singular view-projection matrix")?;
        let frustum = frustum_from_col_major(&project);
        let mem = RawProcessMemory;
        let exe_base = self.exe_base;

        let upload_prep_start = Instant::now();

        // 1. Ensure static, ISM, skeletal, and landscape assets are cached on CPU & GPU (zero upload in steady state).
        self.sync_ase_parity_to_gpu(&mem);
        let ism_input_instances = if self.is_ase_engine() {
            0
        } else {
            // Batch first-sync: parallel extraction (reads/decode/pack + material/VT
            // decode across up to 16 worker threads), sequential GPU commits in
            // original order. Sequential per-mesh calls measured 35.1 s of
            // game-thread stall on the first cutover frame.
            let mut static_ptrs: Vec<u64> = Vec::new();
            for i in 0..self.statics.len() {
                let pod = self.statics[i];
                if pod.visible == 0 || pod.hidden_in_game != 0 {
                    continue;
                }
                static_ptrs.push(pod.static_mesh_ptr);
            }
            for i in 0..self.ism.len() {
                let batch = self.ism[i];
                if batch.visible == 0 || batch.hidden_in_game != 0 {
                    continue;
                }
                static_ptrs.push(batch.static_mesh_ptr);
            }
            let statics_timing = self.ensure_static_meshes(&mem, exe_base, &static_ptrs);
            let mut skeletal_ptrs: Vec<u64> = Vec::new();
            for i in 0..self.skeletal.len() {
                let pod = self.skeletal[i];
                if pod.visible == 0 || pod.hidden_in_game != 0 {
                    continue;
                }
                skeletal_ptrs.push(pod.skinned_asset_ptr);
            }
            let skel_timing = self.ensure_skeletal_meshes(&mem, exe_base, &skeletal_ptrs);
            // Pre-warm override materials referenced by visible batches (ISM cached
            // batches + static/skeletal override maps) in parallel.
            let mut override_mats: Vec<u64> = Vec::new();
            override_mats.extend(self.ism_batches_vec.iter().map(|b| b.override_mat0));
            override_mats.extend(self.static_override_mat0.values().copied());
            override_mats.extend(self.skel_override_mat0.values().copied());
            let override_ms = self.ensure_materials(&mem, exe_base, &override_mats);
            let mut land_tiles = Vec::new();
            for i in 0..self.landscapes.len() {
                let tile = self.landscapes[i];
                if tile.heightmap_texture_ptr != 0 {
                    land_tiles.push(tile);
                }
            }
            let land_timing = self.ensure_landscape_tiles(&mem, exe_base, &land_tiles);
            if statics_timing.count >= 32 || land_timing.count >= 4 {
                eprintln!(
                    "ark_renderer_host first-sync: meshes={} (extract={:.0} mats={:.0} upload={:.0}) skel={} ({:.0}) landscape={} (extract={:.0} upload={:.0}) threads={}",
                    statics_timing.count,
                    statics_timing.extract_ms,
                    statics_timing.mats_ms + skel_timing.mats_ms + override_ms,
                    statics_timing.upload_ms,
                    skel_timing.count,
                    skel_timing.total_ms(),
                    land_timing.count,
                    land_timing.extract_ms,
                    land_timing.upload_ms,
                    statics_timing.threads.max(skel_timing.threads).max(land_timing.threads),
                );
            }
            let ism_cnt = self.sync_ism_index(&mem, exe_base);
            self.sync_static_index(&mem, exe_base);
            let init_water_z = self.resolve_water_plane_z();
            self.sync_landscape_weightmaps_and_clutter(
                &mem,
                exe_base,
                init_water_z.unwrap_or(camera.origin[2] - 250.0),
            );
            ism_cnt
        };
        let cache_upload_ms = upload_prep_start.elapsed().as_secs_f64() * 1000.0;

        // 2. Extract live Directional Sun + Local Lights BEFORE culling so we can cull behind-camera shadow casters!
        let cull_start = Instant::now();
        let (sun_dir, sun_color, sun_intensity, local_lights) =
            resolve_live_sun_and_lights(&self.scene_lighting, &self.lights, camera.origin);
        let sun_vp = build_sun_ortho_zup(sun_dir, SHADOW_HALF_EXTENT_CM, 22_000.0);
        let sun_frustum = frustum_from_col_major(&sun_vp);

        self.bucket_pool.reset_frame();

        let water_plane_z: Option<f64> = self.resolve_water_plane_z();
        let cull_underwater_rel_z: Option<f32> = water_plane_z
            .filter(|&wz| camera.origin[2] > wz + 20.0)
            .map(|wz| (wz - camera.origin[2]) as f32 - 220.0);

        // 2A + 2B. Run Static culling (`bucket_pool`) and 8-shard Rayon ISM culling (`ism_shards`) IN PARALLEL!
        // `static` (~125 us) hides completely behind `ism` (~890 us), driving steady cull_ms cleanly under 1.3 ms!
        let mut total_input_instances: u32 = ism_input_instances.saturating_add(self.static_index.visible_input_count);
        let num_shards = self.ism_index.shard_ranges.len();
        let num_buckets = self.bucket_pool.keys.len();

        let static_index = &self.static_index;
        let cull_masks = &mut self.cull_masks;
        let sun_cull_masks = &mut self.sun_cull_masks;
        let bucket_pool = &mut self.bucket_pool;
        let ism_index = &self.ism_index;
        let ism_shards = &mut self.ism_shards[..num_shards];

        let ((static_drawn, static_behind_drawn, cull_static_us), (ism_drawn, ism_behind_drawn, cull_ism_us)) =
            rayon::join(
                || {
                    cull_static_scene(
                        static_index,
                        camera,
                        &frustum,
                        &sun_frustum,
                        cull_underwater_rel_z,
                        cull_masks,
                        sun_cull_masks,
                        bucket_pool,
                    )
                },
                || {
                    cull_ism_scene(
                        ism_index,
                        ism_shards,
                        num_buckets,
                        camera,
                        &frustum,
                        &sun_frustum,
                        cull_underwater_rel_z,
                    )
                },
            );
        let mut behind_shadow_drawn = static_behind_drawn + ism_behind_drawn;
        let clutter_drawn = self.submit_landscape_clutter(camera, &frustum, cull_underwater_rel_z);

        // 2C. GPU-Skinned Skeletal Meshes (animated wild dinos + first-person arms!).
        let t_skel = Instant::now();
        let mut skinned_instances = std::mem::take(&mut self.skinned_instances_buf);
        skinned_instances.clear();
        let mut skinned_draws = std::mem::take(&mut self.skinned_draws_buf);
        skinned_draws.clear();
        let mut bone_matrices = std::mem::take(&mut self.bone_matrices_buf);
        bone_matrices.clear();
        let mut near_skel_diags: Vec<String> = Vec::new();
        let (skel_input_count, skeletal_drawn, skel_behind_drawn) = if self.has_ase_parity_skeletal() {
            self.evaluate_ase_skeletal_draws(
                camera,
                &frustum,
                &sun_frustum,
                &mut skinned_instances,
                &mut skinned_draws,
                &mut bone_matrices,
            )
        } else {
            self.evaluate_skeletal_draws(
                &mem,
                exe_base,
                camera,
                &frustum,
                &sun_frustum,
                &mut skinned_instances,
                &mut skinned_draws,
                &mut bone_matrices,
                &mut near_skel_diags,
            )
        };
        total_input_instances = total_input_instances.saturating_add(skel_input_count);
        behind_shadow_drawn += skel_behind_drawn;
        let cull_skel_us = t_skel.elapsed().as_secs_f64() * 1e6;

        // 2D. Flatten ONLY touched flat buckets into warm persistent Vecs (zero page-faults!).
        let t_flat = Instant::now();
        let mut instances = std::mem::take(&mut self.instances_buf);
        instances.clear();
        let mut draws = std::mem::take(&mut self.draws_buf);
        draws.clear();
        let mut landscape_draws = std::mem::take(&mut self.landscape_draws_buf);
        landscape_draws.clear();
        let mut top_draws: Vec<(u64, u32, u32, bool, String)> = Vec::new();
        let mut total_main_tris = 0u64;
        let mut total_shadow_tris = 0u64;
        let static_insts: usize = self
            .bucket_pool
            .touched
            .iter()
            .map(|&b| self.bucket_pool.vecs[b as usize].len())
            .sum();
        let ism_shard_insts: usize = self.ism_shards[..num_shards]
            .iter()
            .flat_map(|sh| sh.touched.iter().map(|&b| sh.bucket_vecs[b as usize].len()))
            .sum();
        let total_touched_buckets = self.bucket_pool.touched.len()
            + self.ism_shards[..num_shards]
                .iter()
                .map(|sh| sh.touched.len())
                .sum::<usize>();
        instances.reserve(static_insts + ism_shard_insts);
        draws.reserve(total_touched_buckets);

        let mut emit_bucket = |bidx: u32, bucket_instances: &[LiveInstance]| {
            if bucket_instances.is_empty() {
                return;
            }
            let key = self.bucket_pool.keys[bidx as usize];
            let start = instances.len() as u32;
            let count = bucket_instances.len() as u32;
            let tris = key.section_index_count / 3;
            let draw_tris = u64::from(tris) * u64::from(count);
            if !key.shadow_only {
                total_main_tris += draw_tris;
            }
            if key.cast_shadow {
                total_shadow_tris += draw_tris;
            }
            if !self.logged_profile {
                let base_ptr = key.mesh_key & !(FAR_LOD_KEY_BIT | SKELETAL_KEY_BIT);
                let lod_tag = if key.shadow_only {
                    "[sh-only]"
                } else if key.mesh_key & FAR_LOD_KEY_BIT != 0 {
                    "[far]"
                } else {
                    "[near]"
                };
                let name = self
                    .static_meshes
                    .get(&base_ptr)
                    .and_then(|m| m.as_ref())
                    .map(|m| format!("{}{lod_tag}", m.mesh_name))
                    .unwrap_or_default();
                top_draws.push((draw_tris, count, tris, key.cast_shadow, name));
            }
            instances.extend_from_slice(bucket_instances);
            draws.push(LiveMeshDraw {
                mesh_key: key.mesh_key,
                texture_key: key.texture_key,
                indices: key.section_first_index..(key.section_first_index + key.section_index_count),
                instances: start..(start + count),
                alpha_masked: key.alpha_masked,
                two_sided: key.two_sided,
                cast_shadow: key.cast_shadow,
                near_shadow: key.near_shadow,
                shadow_only: key.shadow_only,
            });
        };

        for &bidx in &self.bucket_pool.touched {
            emit_bucket(bidx, &self.bucket_pool.vecs[bidx as usize]);
        }
        for sh in &self.ism_shards[..num_shards] {
            for &bidx in &sh.touched {
                emit_bucket(bidx, &sh.bucket_vecs[bidx as usize]);
            }
        }

        for sd in &skinned_draws {
            let tris = u64::from((sd.indices.end - sd.indices.start) / 3);
            if !sd.shadow_only {
                total_main_tris += tris;
            }
            if sd.cast_shadow {
                total_shadow_tris += tris;
            }
        }

        let mut landscape_min_z = f64::INFINITY;
        let mut landscape_max_z = f64::NEG_INFINITY;
        for tile in &self.landscapes {
            let Some(Some(cached)) = self.landscape_tiles.get(&tile.component_ptr) else {
                continue;
            };
            let mut tr = tile.transform;
            if cached.is_chaos_heightfield {
                tr.scale_xyz = [1.0, 1.0, 1.0];
            }
            let rows = transform_rows(tr, camera.origin);
            let (wc, we, _) = world_aabb(rows, cached.local_center, cached.local_extent);
            if !frustum.intersects_aabb_ce(wc[0], wc[1], wc[2], we[0], we[1], we[2]) {
                continue;
            }
            landscape_min_z = landscape_min_z.min(camera.origin[2] + f64::from(wc[2] - we[2]));
            landscape_max_z = landscape_max_z.max(camera.origin[2] + f64::from(wc[2] + we[2]));
            let start = instances.len() as u32;
            instances.push(LiveInstance {
                rows,
                tint: [1.0, 1.0, 1.0, 0.0],
                material_params: [0.85, 0.0, 0.0, 0.0],
            });
            let dist_sq = wc[0] * wc[0] + wc[1] * wc[1] + wc[2] * wc[2];
            let mesh_key = if cached.has_far_mesh && dist_sq >= FAR_LANDSCAPE_DIST_SQ {
                tile.component_ptr | LANDSCAPE_KEY_BIT | FAR_LOD_KEY_BIT
            } else {
                tile.component_ptr | LANDSCAPE_KEY_BIT
            };
            landscape_draws.push(LiveLandscapeDraw {
                mesh_key,
                instances: start..(start + 1),
            });
        }
        let cull_flat_us = t_flat.elapsed().as_secs_f64() * 1e6;
        let cull_us = cull_start.elapsed().as_secs_f64() * 1e6;

        let (water_enabled, water_world_z) = if let Some(wz) = water_plane_z {
            (true, wz)
        } else if !landscape_draws.is_empty() && landscape_min_z < camera.origin[2] - 120.0 {
            let est_z = (landscape_min_z + 250.0).min(camera.origin[2] - 150.0);
            (true, est_z)
        } else {
            (false, 0.0)
        };
        let water_level_rel_z = (water_world_z - camera.origin[2]) as f32;

        let total_drawn = static_drawn + ism_drawn + clutter_drawn + skeletal_drawn + landscape_draws.len() as u32;
        self.telemetry.visible_static_instances = static_drawn;
        self.telemetry.bvh_visible_actors = ism_drawn;
        self.telemetry.visible_skeletal_instances = skeletal_drawn;
        self.telemetry.skinned_skeletal_draws = skinned_draws.len() as u32;
        self.telemetry.evaluated_bones = bone_matrices.len() as u32;
        self.telemetry.indirect_draws = (draws.len() + skinned_draws.len() + landscape_draws.len()) as u32;
        self.telemetry.avx2_cull_and_bvh_us = cull_us;
        self.telemetry.landscape_components = self.landscapes.len() as u32;
        self.telemetry.drawn_landscape_components = landscape_draws.len() as u32;
        self.telemetry.total_input_instances = total_input_instances;
        self.telemetry.total_drawn_instances = total_drawn;

        if draws.is_empty() && skinned_draws.is_empty() && landscape_draws.is_empty() {
            return Err("no CPU-resident UE triangles intersect the view".into());
        }

        let safe_time = if self.time_seconds.is_finite() && self.time_seconds >= 0.0 && self.time_seconds < 1.0e7 {
            (self.time_seconds % 3600.0) as f32
        } else {
            self.start_instant.elapsed().as_secs_f32() % 3600.0
        };

        let packet = LiveFramePacket {
            view_projection: project,
            inv_view_projection: inv_project,
            camera_world_z: camera.origin[2] as f32,
            water_level_rel_z,
            water_enabled,
            time_seconds: safe_time,
            sun_direction: sun_dir,
            sun_color,
            sun_intensity,
            instances,
            skinned_instances,
            bone_matrices,
            lights: local_lights,
            draws,
            skinned_draws,
            landscape_draws,
        };

        self.telemetry.gpu_enabled = 1;
        self.telemetry.gpu_discrete = 1;
        let mat_hash = self.material_table.table_hash();
        let active_params = self.active_frame_params;
        let backend = self.backend.as_mut().unwrap();
        backend.set_frame_params(active_params);
        if mat_hash != self.last_uploaded_material_hash && !self.material_table.is_empty() {
            let mat_bytes = self.material_table.to_gpu_bytes();
            backend.upload_material_table(&mat_bytes, mat_hash);
            self.last_uploaded_material_hash = mat_hash;
        }
        let render_result = backend.render(&packet);

        if should_save_scene_snapshot(
            self.snapshot_saved,
            self.telemetry.frame_index,
            self.interop_frames_rendered,
        ) {
            if let Some(dump_path) = std::env::var_os("ASA_RENDERER_DUMP_SCENE").filter(|p| !p.is_empty()) {
                self.snapshot_saved = true;
                let snap_t0 = Instant::now();
                match backend.save_snapshot(&packet, Path::new(&dump_path)) {
                    Ok(()) => eprintln!(
                        "ark_renderer_host saved live scene snapshot -> {} snapshot_save={:.0}ms",
                        Path::new(&dump_path).display(),
                        snap_t0.elapsed().as_secs_f64() * 1000.0
                    ),
                    Err(e) => eprintln!("ark_renderer_host WARN snapshot save failed: {e}"),
                }
            }
        }

        // Return warm persistent buffers immediately so steady-state culling has zero Vec reallocs!
        self.instances_buf = packet.instances;
        self.draws_buf = packet.draws;
        self.skinned_instances_buf = packet.skinned_instances;
        self.skinned_draws_buf = packet.skinned_draws;
        self.bone_matrices_buf = packet.bone_matrices;
        self.landscape_draws_buf = packet.landscape_draws;

        let frame = render_result?;

        self.telemetry.cached_meshes = backend.cached_mesh_count() as u32;
        self.telemetry.cached_textures = backend.cached_texture_count() as u32;
        self.telemetry.vt_textures_decoded = self.vt_textures_decoded;
        self.telemetry.upload_ms = cache_upload_ms + frame.upload_ms;

        if !self.logged_profile {
            self.logged_profile = true;
            top_draws.sort_by(|a, b| b.0.cmp(&a.0));
            eprintln!(
                "ark_renderer_host 2D profile[cold]: gpu={:.3}ms upload={:.3}ms (cache={:.3}ms) cull={:.3}ms (static={:.0}us ism={:.0}us skel={:.0}us flat={:.0}us) drawn={}/{} (static={} ism={} skel={} skinned_draws={} bones={} behind_sh={} land={}/{}) draws={} main_tris={} shadow_tris={} cached_meshes={} cached_textures={} vt_decoded={} sun={:?}",
                frame.gpu_ms,
                self.telemetry.upload_ms,
                cache_upload_ms,
                cull_us / 1000.0,
                cull_static_us,
                cull_ism_us,
                cull_skel_us,
                cull_flat_us,
                total_drawn,
                total_input_instances,
                static_drawn,
                ism_drawn,
                skeletal_drawn,
                self.telemetry.skinned_skeletal_draws,
                self.telemetry.evaluated_bones,
                behind_shadow_drawn,
                self.telemetry.drawn_landscape_components,
                self.telemetry.landscape_components,
                self.telemetry.indirect_draws,
                total_main_tris,
                total_shadow_tris,
                self.telemetry.cached_meshes,
                self.telemetry.cached_textures,
                self.vt_textures_decoded,
                sun_dir,
            );
            for l in &self.lights {
                let r = transform_rows(l.transform, camera.origin);
                let name = read_object_name(&mem, exe_base, l.component_ptr).unwrap_or_default();
                eprintln!(
                    "  light: {} vis={} pad={} int={:.2} rad={:.0} to_sun=[{:.3},{:.3},{:.3}] col=[{:.2},{:.2},{:.2}]",
                    name,
                    l.visible,
                    l._pad,
                    l.intensity,
                    l.attenuation_radius,
                    -r[0][0],
                    -r[1][0],
                    -r[2][0],
                    l.color_linear[0],
                    l.color_linear[1],
                    l.color_linear[2]
                );
            }
            for s in &near_skel_diags {
                eprintln!("  near-skel: {s}");
            }
            for (tot_tris, insts, tris, sh, name) in top_draws.iter().take(8) {
                eprintln!(
                    "  top-draw: {} total_tris ({} insts x {} tris, shadow={}) mesh={}",
                    tot_tris, insts, tris, sh, name
                );
            }
            let mat_with_tex = self.materials.values().filter(|m| m.albedo_texture_ptr != 0).count();
            let mat_uploaded = self.materials.values().filter(|m| m.has_gpu_texture).count();
            eprintln!(
                "  materials: total={} with_albedo_ptr={} uploaded_gpu={} attempted_tex={} vt_decoded={}",
                self.materials.len(),
                mat_with_tex,
                mat_uploaded,
                self.texture_attempted.len(),
                self.vt_textures_decoded,
            );
            self.log_8_pillar_telemetry("2D[cold]", clutter_drawn);
        } else if !self.logged_steady_profile && self.telemetry.frame_index >= 3 {
            self.logged_steady_profile = true;
            eprintln!(
                "ark_renderer_host 2D profile[steady f{}]: gpu={:.3}ms upload={:.3}ms cull={:.3}ms (static={:.0}us ism={:.0}us skel={:.0}us flat={:.0}us) drawn={}/{} main_tris={} shadow_tris={}",
                self.telemetry.frame_index,
                frame.gpu_ms,
                self.telemetry.upload_ms,
                cull_us / 1000.0,
                cull_static_us,
                cull_ism_us,
                cull_skel_us,
                cull_flat_us,
                total_drawn,
                total_input_instances,
                total_main_tris,
                total_shadow_tris,
            );
            self.log_8_pillar_telemetry("2D[steady]", clutter_drawn);
        }

        if !frame.rgba.chunks_exact(4).any(|pixel| pixel != &frame.rgba[..4]) {
            return Err("live raster contained only the clear color".into());
        }
        if let Some(dir) = std::env::var_os("ASA_RENDERER_FRAME_DIR") {
            let path = std::path::Path::new(&dir).join(format!("renderer-rust-{}.png", self.telemetry.frame_index));
            let mut encoder = png::Encoder::new(
                std::io::BufWriter::new(std::fs::File::create(path).map_err(|e| e.to_string())?),
                self.width,
                self.height,
            );
            encoder.set_color(png::ColorType::Rgba);
            encoder
                .write_header()
                .and_then(|mut writer| writer.write_image_data(&frame.rgba))
                .map_err(|e| e.to_string())?;
        }
        self.telemetry.gpu_render_ms = frame.gpu_ms;
        self.telemetry.total_frame_ms = frame.submit_and_readback_ms;
        self.record_frame_audit_snapshot(sun_dir, sun_color, sun_intensity, water_world_z as f32);
        self.maybe_flush_parity_audit();
        Ok(())
    }

    /// Phase 2E direct swapchain cutover render: runs the exact same `<1.5 ms` AVX2+Rayon cull &
    /// persistent mesh/VT cache sync, then submits Passes 1–4 + Pass 6 (ACES + native Slate HUD)
    /// directly into `backbuffer_index` with ZERO CPU staging readback!
    pub fn render_interop(
        &mut self,
        backbuffer_index: u32,
        wait_fence_value: u64,
        signal_fence_value: u64,
    ) -> Result<(), String> {
        let camera = self
            .camera
            .take()
            .or(self.last_camera)
            .ok_or("no live snapshot submitted yet")?;
        if self.backend.is_none() {
            return Err("interop backend not configured".into());
        }
        self.telemetry.avx2_fma_active = u32::from(has_avx2_fma());

        let project = view_projection(camera);
        let inv_project = mat4_inverse(&project).ok_or("singular view-projection matrix")?;
        let frustum = frustum_from_col_major(&project);
        let mem = RawProcessMemory;
        let exe_base = self.exe_base;

        let upload_prep_start = Instant::now();
        self.sync_ase_parity_to_gpu(&mem);
        let ism_input_instances = if self.is_ase_engine() {
            self.scene_dirty = false;
            0
        } else if self.scene_dirty {
            let statics_topo_dirty = self.static_index.source_keys.len() != self.statics.len()
                || self
                    .statics
                    .iter()
                    .zip(&self.static_index.source_keys)
                    .any(|(pod, key)| {
                        let vis_flags = (pod.visible & 1) | ((pod.hidden_in_game & 1) << 1);
                        key.component_ptr != pod.component_ptr
                            || key.static_mesh_ptr != pod.static_mesh_ptr
                            || key.vis_flags != vis_flags
                    });
            // Batch first-sync (parallel extract, sequential commit) - see render().
            let mut static_ptrs: Vec<u64> = Vec::new();
            if statics_topo_dirty {
                for i in 0..self.statics.len() {
                    let pod = self.statics[i];
                    if pod.visible == 0 || pod.hidden_in_game != 0 {
                        continue;
                    }
                    static_ptrs.push(pod.static_mesh_ptr);
                }
            }
            let ism_topo_dirty = self.ism_index.source_keys.len() != self.ism.len()
                || self.ism.iter().zip(&self.ism_index.source_keys).any(|(batch, key)| {
                    let vis_flags = (batch.visible & 1) | ((batch.hidden_in_game & 1) << 1);
                    key.component_ptr != batch.component_ptr
                        || key.static_mesh_ptr != batch.static_mesh_ptr
                        || key.instance_data_ptr != batch.instance_data_ptr
                        || key.instance_count != batch.instance_count
                        || key.vis_flags != vis_flags
                });
            if ism_topo_dirty {
                for i in 0..self.ism.len() {
                    let batch = self.ism[i];
                    if batch.visible == 0 || batch.hidden_in_game != 0 {
                        continue;
                    }
                    static_ptrs.push(batch.static_mesh_ptr);
                }
            }
            let statics_timing = self.ensure_static_meshes(&mem, exe_base, &static_ptrs);
            let mut skeletal_ptrs: Vec<u64> = Vec::new();
            for i in 0..self.skeletal.len() {
                let pod = self.skeletal[i];
                if pod.visible == 0 || pod.hidden_in_game != 0 {
                    continue;
                }
                skeletal_ptrs.push(pod.skinned_asset_ptr);
            }
            let skel_timing = self.ensure_skeletal_meshes(&mem, exe_base, &skeletal_ptrs);
            // Pre-warm override materials from visible batches if present.
            let mut override_mats: Vec<u64> = Vec::new();
            override_mats.extend(self.ism_batches_vec.iter().map(|b| b.override_mat0));
            override_mats.extend(self.static_override_mat0.values().copied());
            override_mats.extend(self.skel_override_mat0.values().copied());
            let override_ms = self.ensure_materials(&mem, exe_base, &override_mats);
            let mut land_tiles = Vec::new();
            if self.landscape_tiles.len() != self.landscapes.len() {
                for i in 0..self.landscapes.len() {
                    let tile = self.landscapes[i];
                    if tile.heightmap_texture_ptr != 0 {
                        land_tiles.push(tile);
                    }
                }
            }
            let land_timing = self.ensure_landscape_tiles(&mem, exe_base, &land_tiles);
            if statics_timing.count >= 32 || land_timing.count >= 4 {
                eprintln!(
                    "ark_renderer_host first-sync: meshes={} (extract={:.0} mats={:.0} upload={:.0}) skel={} ({:.0}) landscape={} (extract={:.0} upload={:.0}) threads={}",
                    statics_timing.count,
                    statics_timing.extract_ms,
                    statics_timing.mats_ms + skel_timing.mats_ms + override_ms,
                    statics_timing.upload_ms,
                    skel_timing.count,
                    skel_timing.total_ms(),
                    land_timing.count,
                    land_timing.extract_ms,
                    land_timing.upload_ms,
                    statics_timing.threads.max(skel_timing.threads).max(land_timing.threads),
                );
            }
            let ism_count = self.sync_ism_index(&mem, exe_base);
            self.sync_static_index(&mem, exe_base);
            let init_water_z = self.resolve_water_plane_z();
            self.sync_landscape_weightmaps_and_clutter(
                &mem,
                exe_base,
                init_water_z.unwrap_or(camera.origin[2] - 250.0),
            );
            self.cached_ism_input_instances = ism_count;
            self.scene_dirty = false;
            ism_count
        } else {
            self.cached_ism_input_instances
        };
        let cache_upload_ms = upload_prep_start.elapsed().as_secs_f64() * 1000.0;

        let cull_start = Instant::now();
        let (sun_dir, sun_color, sun_intensity, local_lights) =
            resolve_live_sun_and_lights(&self.scene_lighting, &self.lights, camera.origin);
        let sun_vp = build_sun_ortho_zup(sun_dir, SHADOW_HALF_EXTENT_CM, 22_000.0);
        let sun_frustum = frustum_from_col_major(&sun_vp);

        self.bucket_pool.reset_frame();

        let water_plane_z: Option<f64> = self.resolve_water_plane_z();
        let cull_underwater_rel_z: Option<f32> = water_plane_z
            .filter(|&wz| camera.origin[2] > wz + 20.0)
            .map(|wz| (wz - camera.origin[2]) as f32 - 220.0);

        let mut total_input_instances: u32 = ism_input_instances.saturating_add(self.static_index.visible_input_count);
        let num_shards = self.ism_index.shard_ranges.len();
        let num_buckets = self.bucket_pool.keys.len();

        let static_index = &self.static_index;
        let cull_masks = &mut self.cull_masks;
        let sun_cull_masks = &mut self.sun_cull_masks;
        let bucket_pool = &mut self.bucket_pool;
        let ism_index = &self.ism_index;
        let ism_shards = &mut self.ism_shards[..num_shards];

        let ((static_drawn, _, _), (ism_drawn, _, _)) = rayon::join(
            || {
                cull_static_scene(
                    static_index,
                    camera,
                    &frustum,
                    &sun_frustum,
                    cull_underwater_rel_z,
                    cull_masks,
                    sun_cull_masks,
                    bucket_pool,
                )
            },
            || {
                cull_ism_scene(
                    ism_index,
                    ism_shards,
                    num_buckets,
                    camera,
                    &frustum,
                    &sun_frustum,
                    cull_underwater_rel_z,
                )
            },
        );
        let clutter_drawn = self.submit_landscape_clutter(camera, &frustum, cull_underwater_rel_z);

        let mut skinned_instances = std::mem::take(&mut self.skinned_instances_buf);
        skinned_instances.clear();
        let mut skinned_draws = std::mem::take(&mut self.skinned_draws_buf);
        skinned_draws.clear();
        let mut bone_matrices = std::mem::take(&mut self.bone_matrices_buf);
        bone_matrices.clear();
        let mut near_skel_diags: Vec<String> = Vec::new();
        let (skel_input_count, skeletal_drawn, _) = if self.has_ase_parity_skeletal() {
            self.evaluate_ase_skeletal_draws(
                camera,
                &frustum,
                &sun_frustum,
                &mut skinned_instances,
                &mut skinned_draws,
                &mut bone_matrices,
            )
        } else {
            self.evaluate_skeletal_draws(
                &mem,
                exe_base,
                camera,
                &frustum,
                &sun_frustum,
                &mut skinned_instances,
                &mut skinned_draws,
                &mut bone_matrices,
                &mut near_skel_diags,
            )
        };
        total_input_instances = total_input_instances.saturating_add(skel_input_count);

        let mut instances = std::mem::take(&mut self.instances_buf);
        instances.clear();
        let mut draws = std::mem::take(&mut self.draws_buf);
        draws.clear();
        let mut landscape_draws = std::mem::take(&mut self.landscape_draws_buf);
        landscape_draws.clear();

        let static_insts: usize = self
            .bucket_pool
            .touched
            .iter()
            .map(|&b| self.bucket_pool.vecs[b as usize].len())
            .sum();
        let ism_shard_insts: usize = self.ism_shards[..num_shards]
            .iter()
            .flat_map(|sh| sh.touched.iter().map(|&b| sh.bucket_vecs[b as usize].len()))
            .sum();
        instances.reserve(static_insts + ism_shard_insts);

        let mut emit_bucket = |bidx: u32, bucket_instances: &[LiveInstance]| {
            if bucket_instances.is_empty() {
                return;
            }
            let key = self.bucket_pool.keys[bidx as usize];
            let start = instances.len() as u32;
            let count = bucket_instances.len() as u32;
            instances.extend_from_slice(bucket_instances);
            draws.push(LiveMeshDraw {
                mesh_key: key.mesh_key,
                texture_key: key.texture_key,
                indices: key.section_first_index..(key.section_first_index + key.section_index_count),
                instances: start..(start + count),
                alpha_masked: key.alpha_masked,
                two_sided: key.two_sided,
                cast_shadow: key.cast_shadow,
                near_shadow: key.near_shadow,
                shadow_only: key.shadow_only,
            });
        };

        for &bidx in &self.bucket_pool.touched {
            emit_bucket(bidx, &self.bucket_pool.vecs[bidx as usize]);
        }
        for sh in &self.ism_shards[..num_shards] {
            for &bidx in &sh.touched {
                emit_bucket(bidx, &sh.bucket_vecs[bidx as usize]);
            }
        }

        let mut landscape_min_z = f64::INFINITY;
        for tile in &self.landscapes {
            let Some(Some(cached)) = self.landscape_tiles.get(&tile.component_ptr) else {
                continue;
            };
            let mut tr = tile.transform;
            if cached.is_chaos_heightfield {
                tr.scale_xyz = [1.0, 1.0, 1.0];
            }
            let rows = transform_rows(tr, camera.origin);
            let (wc, we, _) = world_aabb(rows, cached.local_center, cached.local_extent);
            if !frustum.intersects_aabb_ce(wc[0], wc[1], wc[2], we[0], we[1], we[2]) {
                continue;
            }
            landscape_min_z = landscape_min_z.min(camera.origin[2] + f64::from(wc[2] - we[2]));
            let start = instances.len() as u32;
            instances.push(LiveInstance {
                rows,
                tint: [1.0, 1.0, 1.0, 0.0],
                material_params: [0.85, 0.0, 0.0, 0.0],
            });
            let dist_sq = wc[0] * wc[0] + wc[1] * wc[1] + wc[2] * wc[2];
            let mesh_key = if cached.has_far_mesh && dist_sq >= FAR_LANDSCAPE_DIST_SQ {
                tile.component_ptr | LANDSCAPE_KEY_BIT | FAR_LOD_KEY_BIT
            } else {
                tile.component_ptr | LANDSCAPE_KEY_BIT
            };
            landscape_draws.push(LiveLandscapeDraw {
                mesh_key,
                instances: start..(start + 1),
            });
        }
        let cull_us = cull_start.elapsed().as_secs_f64() * 1e6;

        let (water_enabled, water_world_z) = if let Some(wz) = water_plane_z {
            (true, wz)
        } else if !landscape_draws.is_empty() && landscape_min_z < camera.origin[2] - 120.0 {
            let est_z = (landscape_min_z + 250.0).min(camera.origin[2] - 150.0);
            (true, est_z)
        } else {
            (false, 0.0)
        };
        let water_level_rel_z = (water_world_z - camera.origin[2]) as f32;

        let total_drawn = static_drawn + ism_drawn + clutter_drawn + skeletal_drawn + landscape_draws.len() as u32;
        self.telemetry.visible_static_instances = static_drawn;
        self.telemetry.bvh_visible_actors = ism_drawn;
        self.telemetry.visible_skeletal_instances = skeletal_drawn;
        self.telemetry.skinned_skeletal_draws = skinned_draws.len() as u32;
        self.telemetry.evaluated_bones = bone_matrices.len() as u32;
        self.telemetry.indirect_draws = (draws.len() + skinned_draws.len() + landscape_draws.len()) as u32;
        self.telemetry.avx2_cull_and_bvh_us = cull_us;
        self.telemetry.landscape_components = self.landscapes.len() as u32;
        self.telemetry.drawn_landscape_components = landscape_draws.len() as u32;
        self.telemetry.total_input_instances = total_input_instances;
        self.telemetry.total_drawn_instances = total_drawn;

        if draws.is_empty() && skinned_draws.is_empty() && landscape_draws.is_empty() {
            self.instances_buf = instances;
            self.draws_buf = draws;
            self.skinned_instances_buf = skinned_instances;
            self.skinned_draws_buf = skinned_draws;
            self.bone_matrices_buf = bone_matrices;
            self.landscape_draws_buf = landscape_draws;
            return Err("no CPU-resident UE triangles intersect the view".into());
        }

        let safe_time = if self.time_seconds.is_finite() && self.time_seconds >= 0.0 && self.time_seconds < 1.0e7 {
            (self.time_seconds % 3600.0) as f32
        } else {
            self.start_instant.elapsed().as_secs_f32() % 3600.0
        };

        let packet = LiveFramePacket {
            view_projection: project,
            inv_view_projection: inv_project,
            camera_world_z: camera.origin[2] as f32,
            water_level_rel_z,
            water_enabled,
            time_seconds: safe_time,
            sun_direction: sun_dir,
            sun_color,
            sun_intensity,
            instances,
            skinned_instances,
            bone_matrices,
            lights: local_lights,
            draws,
            skinned_draws,
            landscape_draws,
        };

        self.telemetry.gpu_enabled = 1;
        self.telemetry.gpu_discrete = 1;
        let blend_mode = self.slate_blend_mode;
        let mat_hash = self.material_table.table_hash();
        let active_params = self.active_frame_params;
        let backend = self.backend.as_mut().unwrap();
        backend.set_frame_params(active_params);
        if mat_hash != self.last_uploaded_material_hash && !self.material_table.is_empty() {
            let mat_bytes = self.material_table.to_gpu_bytes();
            backend.upload_material_table(&mat_bytes, mat_hash);
            self.last_uploaded_material_hash = mat_hash;
        }
        let render_result = backend.render_to_interop_swapchain(
            &packet,
            backbuffer_index,
            wait_fence_value,
            signal_fence_value,
            blend_mode,
        );

        let next_interop_frame = self.interop_frames_rendered.saturating_add(1);
        if should_save_scene_snapshot(self.snapshot_saved, self.telemetry.frame_index, next_interop_frame) {
            if let Some(dump_path) = std::env::var_os("ASA_RENDERER_DUMP_SCENE").filter(|p| !p.is_empty()) {
                self.snapshot_saved = true;
                let snap_t0 = Instant::now();
                match backend.save_snapshot(&packet, Path::new(&dump_path)) {
                    Ok(()) => eprintln!(
                        "ark_renderer_host saved live cutover scene snapshot -> {} snapshot_save={:.0}ms",
                        Path::new(&dump_path).display(),
                        snap_t0.elapsed().as_secs_f64() * 1000.0
                    ),
                    Err(e) => eprintln!("ark_renderer_host WARN cutover snapshot save failed: {e}"),
                }
            }
        }

        self.instances_buf = packet.instances;
        self.draws_buf = packet.draws;
        self.skinned_instances_buf = packet.skinned_instances;
        self.skinned_draws_buf = packet.skinned_draws;
        self.bone_matrices_buf = packet.bone_matrices;
        self.landscape_draws_buf = packet.landscape_draws;

        let res = render_result?;
        self.telemetry.cached_meshes = backend.cached_mesh_count() as u32;
        self.telemetry.cached_textures = backend.cached_texture_count() as u32;
        self.telemetry.vt_textures_decoded = self.vt_textures_decoded;
        self.telemetry.upload_ms = cache_upload_ms + res.upload_ms;
        self.telemetry.gpu_render_ms = res.gpu_ms;
        self.telemetry.total_frame_ms = res.submit_ms;

        if !self.logged_profile {
            self.logged_profile = true;
            eprintln!(
                "ark_renderer_host 2E cutover[cold]: gpu={:.3}ms upload={:.3}ms cull={:.3}ms submit={:.3}ms drawn={}/{} meshes={} tex={} vt={}",
                res.gpu_ms,
                self.telemetry.upload_ms,
                cull_us / 1000.0,
                res.submit_ms,
                total_drawn,
                total_input_instances,
                self.telemetry.cached_meshes,
                self.telemetry.cached_textures,
                self.vt_textures_decoded,
            );
            self.log_8_pillar_telemetry("2E[cold]", clutter_drawn);
        } else if !self.logged_steady_profile && self.telemetry.frame_index >= 10 {
            self.logged_steady_profile = true;
            eprintln!(
                "ark_renderer_host 2E cutover[steady f{}]: gpu={:.3}ms upload={:.3}ms cull={:.3}ms submit={:.3}ms drawn={}/{}",
                self.telemetry.frame_index,
                res.gpu_ms,
                self.telemetry.upload_ms,
                cull_us / 1000.0,
                res.submit_ms,
                total_drawn,
                total_input_instances,
            );
            self.log_8_pillar_telemetry("2E[steady]", clutter_drawn);
        }
        self.interop_frames_rendered = self.interop_frames_rendered.saturating_add(1);
        self.record_frame_audit_snapshot(sun_dir, sun_color, sun_intensity, water_world_z as f32);
        self.maybe_flush_parity_audit();
        Ok(())
    }

    /// Saves a full `ARKVKSP2` scene snapshot if capture criteria are met (shared by `render`,
    /// `render_interop`, and offline unit tests).
    #[cfg(test)]
    pub(crate) fn maybe_save_scene_snapshot_at(
        &mut self,
        packet: &LiveFramePacket,
        path: &Path,
    ) -> Result<bool, String> {
        if !should_save_scene_snapshot(
            self.snapshot_saved,
            self.telemetry.frame_index,
            self.interop_frames_rendered,
        ) {
            return Ok(false);
        }
        let Some(backend) = self.backend.as_ref() else {
            return Err("no backend initialized".into());
        };
        backend.save_snapshot(packet, path)?;
        self.snapshot_saved = true;
        Ok(true)
    }
}
