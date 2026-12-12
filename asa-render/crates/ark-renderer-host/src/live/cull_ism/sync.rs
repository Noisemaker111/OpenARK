//! `IsmSceneIndex` synchronization (Stage U4.1 split from `cull_ism.rs`).

use super::*;

impl LiveState {
    /// Stage V3.3: (re)discovers real `ALandscapeProxy::FoliageComponents`
    /// (`+0x06A8`) HISM batches for every landscape tile's owning proxy,
    /// deduplicated by component pointer against actor-discovered `self.ism`
    /// (and across proxies) so nothing is ever double-drawn. Logs one
    /// `landscape_foliage_hism(...)` line per rebuild for live-run visibility.
    fn refresh_landscape_foliage_ism(&mut self, mem: &RawProcessMemory, exe_base: u64) {
        let proxies = landscape_proxy_ptrs_for_tiles(mem, &self.landscapes);
        let mut known: std::collections::HashSet<u64> = self.ism.iter().map(|b| b.component_ptr).collect();
        let mut fresh = Vec::new();
        let mut agg = LandscapeFoliageHismStats::default();
        for proxy in &proxies {
            let (mut batches, stats) = read_landscape_foliage_hism_batches(mem, exe_base, *proxy, &known);
            agg.comps = agg.comps.saturating_add(stats.comps);
            agg.added = agg.added.saturating_add(stats.added);
            agg.dup = agg.dup.saturating_add(stats.dup);
            agg.gpu_only = agg.gpu_only.saturating_add(stats.gpu_only);
            agg.translated = agg.translated.saturating_add(stats.translated);
            agg.total_inst = agg.total_inst.saturating_add(stats.total_inst);
            for b in &batches {
                known.insert(b.component_ptr);
            }
            fresh.append(&mut batches);
        }
        self.landscape_foliage_ism = fresh;
        if !proxies.is_empty() {
            eprintln!(
                "landscape_foliage_hism(comps={} added={} dup={} gpu_only={} total_inst={})",
                agg.comps, agg.added, agg.dup, agg.gpu_only, agg.total_inst
            );
        }
        if !self.landscape_foliage_ism.is_empty() {
            let mesh_ptrs: Vec<u64> = self.landscape_foliage_ism.iter().map(|b| b.static_mesh_ptr).collect();
            self.ensure_static_meshes(mem, exe_base, &mesh_ptrs);
        }
    }

    /// Synchronizes `self.ism_index` and `self.ism_batches_vec` when ISM topology changes;
    /// `<0.03 ms` sequential scan with zero allocations or HashMap lookups in steady state.
    pub(in crate::live) fn sync_ism_index(&mut self, mem: &RawProcessMemory, exe_base: u64) -> u32 {
        let mut total_ism_instances = 0u32;
        let same_len = self.ism_index.source_keys.len() == self.ism.len() + self.landscape_foliage_ism.len();
        let mut dirty = !same_len;
        if !dirty {
            for (batch, key) in self
                .ism
                .iter()
                .chain(self.landscape_foliage_ism.iter())
                .zip(&self.ism_index.source_keys)
            {
                let vis_flags = (batch.visible & 1) | ((batch.hidden_in_game & 1) << 1);
                if batch.visible != 0 && batch.hidden_in_game == 0 {
                    total_ism_instances = total_ism_instances.saturating_add(batch.instance_count);
                }
                if key.component_ptr != batch.component_ptr
                    || key.static_mesh_ptr != batch.static_mesh_ptr
                    || key.instance_data_ptr != batch.instance_data_ptr
                    || key.instance_count != batch.instance_count
                    || key.vis_flags != vis_flags
                {
                    dirty = true;
                    break;
                }
            }
        }
        if !dirty {
            return total_ism_instances;
        }

        self.refresh_landscape_foliage_ism(mem, exe_base);
        let all_batches: Vec<ark_ue_bridge::InstancedStaticMeshBatchPod> = self
            .ism
            .iter()
            .chain(self.landscape_foliage_ism.iter())
            .copied()
            .collect();
        let foliage_ptrs: std::collections::HashSet<u64> =
            self.landscape_foliage_ism.iter().map(|b| b.component_ptr).collect();

        total_ism_instances = 0;
        self.ism_index.source_keys.clear();
        self.ism_index.source_keys.reserve(all_batches.len());
        self.ism_index.entries.clear();
        self.ism_index.entries.reserve(all_batches.len());
        self.ism_index.batch_eff_cull_sq.clear();
        self.ism_index.batch_max_rad_sq.clear();
        self.ism_index.batch_proj_min_dist_sq.clear();
        self.ism_index.batch_min_proj_ratio_sq.clear();
        self.ism_index.batch_flags.clear();

        let mut table_origin = [0.0f64; 3];
        let mut has_origin = false;
        struct PendingIsmBatch {
            mesh_key: u64,
            batch_idx: usize,
            eff_cull_sq: f32,
            max_rad_sq: f32,
            proj_min_dist_sq: f32,
            min_proj_ratio_sq: f32,
            flags: u8,
            inst_len: usize,
            n_chunks: usize,
            has_far_lod: bool,
            has_mid_lod: bool,
            near_tri_count: u32,
            close_shadow_buckets: Vec<PrecomputedBucketRef>,
            near_shadow_buckets: Vec<PrecomputedBucketRef>,
            mid_shadow_buckets: Vec<PrecomputedBucketRef>,
            mid_noshadow_buckets: Vec<PrecomputedBucketRef>,
            far_shadow_buckets: Vec<PrecomputedBucketRef>,
            far_noshadow_buckets: Vec<PrecomputedBucketRef>,
            shadow_only_near_buckets: Vec<PrecomputedBucketRef>,
            shadow_only_mid_buckets: Vec<PrecomputedBucketRef>,
            shadow_only_far_buckets: Vec<PrecomputedBucketRef>,
        }
        let mut pending: Vec<PendingIsmBatch> = Vec::with_capacity(all_batches.len());

        for i in 0..all_batches.len() {
            let batch = all_batches[i];
            let vis_flags = (batch.visible & 1) | ((batch.hidden_in_game & 1) << 1);
            self.ism_index.source_keys.push(IsmSourceKey {
                component_ptr: batch.component_ptr,
                static_mesh_ptr: batch.static_mesh_ptr,
                instance_data_ptr: batch.instance_data_ptr,
                instance_count: batch.instance_count,
                vis_flags,
            });
            if batch.visible == 0 || batch.hidden_in_game != 0 {
                continue;
            }
            total_ism_instances = total_ism_instances.saturating_add(batch.instance_count);
            let Some(Some(meta)) = self.static_meshes.get(&batch.static_mesh_ptr) else {
                continue;
            };
            if meta.skip_as_volume || meta.is_water_plane {
                continue;
            }
            let local_center = meta.center;
            let local_extent = meta.extent;
            let meta_radius = meta.radius;
            let is_underwater_prop = meta.is_underwater_prop;
            let is_ground_clutter = is_ground_clutter_name(&meta.mesh_name.to_ascii_lowercase());

            let parent_rs = rotation_scale_3x3(batch.transform);
            let existing_idx = self.ism_batch_map.get(&batch.component_ptr).copied();
            let needs_rebuild = match existing_idx {
                Some(idx) => {
                    let cached = &self.ism_batches_vec[idx];
                    cached.static_mesh_ptr != batch.static_mesh_ptr
                        || cached.instance_data_ptr != batch.instance_data_ptr
                        || cached.instance_count != batch.instance_count
                        || cached.origin != batch.transform.translation_xyz
                        || cached.parent_rot_scale != parent_rs
                }
                None => true,
            };
            let batch_idx = if needs_rebuild {
                if !read_ism_batch(mem, &batch, &mut self.raw_ism_scratch) {
                    continue;
                }
                let (_, end_cull) = read_ism_cull_distances(mem, batch.component_ptr);
                let override_mat0 = read_override_materials(mem, batch.component_ptr)
                    .first()
                    .copied()
                    .unwrap_or(0);
                if override_mat0 != 0 {
                    self.ensure_material(mem, exe_base, override_mat0);
                }
                let built = build_cached_ism_batch(
                    &batch,
                    parent_rs,
                    &self.raw_ism_scratch,
                    local_center,
                    local_extent,
                    end_cull as f32,
                    override_mat0,
                );
                if let Some(idx) = existing_idx {
                    self.ism_batches_vec[idx] = built;
                    idx
                } else {
                    let idx = self.ism_batches_vec.len();
                    self.ism_batches_vec.push(built);
                    self.ism_batch_map.insert(batch.component_ptr, idx);
                    idx
                }
            } else {
                existing_idx.unwrap()
            };

            let cached = &self.ism_batches_vec[batch_idx];
            let inst_len = cached.aabb_soa.len();
            if inst_len == 0 {
                continue;
            }
            if !has_origin {
                table_origin = cached.origin;
                has_origin = true;
            }
            let (effective_cull_dist, proj_min_dist_sq, min_proj_ratio_sq) = compute_ism_batch_cull_policy(
                meta_radius,
                cached.max_rad_sq.sqrt(),
                cached.end_cull_distance,
                is_underwater_prop,
                is_ground_clutter,
                foliage_ptrs.contains(&batch.component_ptr),
            );

            let Some(Some(meta)) = self.static_meshes.get(&batch.static_mesh_ptr) else {
                continue;
            };
            let has_far_lod = meta.far_sections.is_some();
            let has_mid_lod = meta.mid_sections.is_some();
            let near_tri_count = section_tri_count(&meta.near_sections) as u32;
            let override_mat0 = cached.override_mat0;
            let n_chunks = cached.chunk_aabbs.as_ref().map(|c| c.len()).unwrap_or(0);

            let close_shadow_buckets = Self::precompute_buckets(
                &mut self.bucket_pool,
                &self.materials,
                meta,
                batch.static_mesh_ptr,
                &meta.near_sections,
                override_mat0,
                true,
                true,
                false,
            );
            let near_shadow_buckets = Self::precompute_buckets(
                &mut self.bucket_pool,
                &self.materials,
                meta,
                batch.static_mesh_ptr,
                &meta.near_sections,
                override_mat0,
                true,
                false,
                false,
            );
            let shadow_only_near_buckets = Self::precompute_buckets(
                &mut self.bucket_pool,
                &self.materials,
                meta,
                batch.static_mesh_ptr,
                &meta.near_sections,
                override_mat0,
                true,
                true,
                true,
            );
            let (mid_shadow_buckets, mid_noshadow_buckets, shadow_only_mid_buckets) =
                if let Some(mid_secs) = meta.mid_sections.as_deref() {
                    let mid_key = batch.static_mesh_ptr | MID_LOD_KEY_BIT;
                    (
                        Self::precompute_buckets(
                            &mut self.bucket_pool,
                            &self.materials,
                            meta,
                            mid_key,
                            mid_secs,
                            override_mat0,
                            true,
                            false,
                            false,
                        ),
                        Self::precompute_buckets(
                            &mut self.bucket_pool,
                            &self.materials,
                            meta,
                            mid_key,
                            mid_secs,
                            override_mat0,
                            false,
                            false,
                            false,
                        ),
                        Self::precompute_buckets(
                            &mut self.bucket_pool,
                            &self.materials,
                            meta,
                            mid_key,
                            mid_secs,
                            override_mat0,
                            true,
                            false,
                            true,
                        ),
                    )
                } else {
                    (Vec::new(), Vec::new(), Vec::new())
                };
            let (far_shadow_buckets, far_noshadow_buckets, shadow_only_far_buckets) =
                if let Some(far_secs) = meta.far_sections.as_deref() {
                    let far_key = batch.static_mesh_ptr | FAR_LOD_KEY_BIT;
                    (
                        Self::precompute_buckets(
                            &mut self.bucket_pool,
                            &self.materials,
                            meta,
                            far_key,
                            far_secs,
                            override_mat0,
                            true,
                            false,
                            false,
                        ),
                        Self::precompute_buckets(
                            &mut self.bucket_pool,
                            &self.materials,
                            meta,
                            far_key,
                            far_secs,
                            override_mat0,
                            false,
                            false,
                            false,
                        ),
                        Self::precompute_buckets(
                            &mut self.bucket_pool,
                            &self.materials,
                            meta,
                            far_key,
                            far_secs,
                            override_mat0,
                            true,
                            false,
                            true,
                        ),
                    )
                } else {
                    (
                        Vec::new(),
                        Self::precompute_buckets(
                            &mut self.bucket_pool,
                            &self.materials,
                            meta,
                            batch.static_mesh_ptr,
                            &meta.near_sections,
                            override_mat0,
                            false,
                            false,
                            false,
                        ),
                        Self::precompute_buckets(
                            &mut self.bucket_pool,
                            &self.materials,
                            meta,
                            batch.static_mesh_ptr,
                            &meta.near_sections,
                            override_mat0,
                            true,
                            false,
                            true,
                        ),
                    )
                };

            pending.push(PendingIsmBatch {
                mesh_key: batch.static_mesh_ptr,
                batch_idx,
                eff_cull_sq: effective_cull_dist * effective_cull_dist,
                max_rad_sq: cached.max_rad_sq,
                proj_min_dist_sq,
                min_proj_ratio_sq,
                flags: u8::from(is_underwater_prop),
                inst_len,
                n_chunks,
                has_far_lod,
                has_mid_lod,
                near_tri_count,
                close_shadow_buckets,
                near_shadow_buckets,
                mid_shadow_buckets,
                mid_noshadow_buckets,
                far_shadow_buckets,
                far_noshadow_buckets,
                shadow_only_near_buckets,
                shadow_only_mid_buckets,
                shadow_only_far_buckets,
            });
        }

        // Group batches by `static_mesh_ptr` for L2 bucket locality, then split into 8 balanced shards by total instance count!
        pending.sort_unstable_by_key(|p| p.mesh_key);

        let n_batches = pending.len();
        let total_insts_all: usize = pending.iter().map(|p| p.inst_len).sum();
        let mut shard_ranges = Vec::with_capacity(NUM_ISM_SHARDS);
        if n_batches > 0 {
            let target_per_shard = (total_insts_all / NUM_ISM_SHARDS).max(1);
            let mut cur_start = 0usize;
            let mut acc_insts = 0usize;
            for (bi, p) in pending.iter().enumerate() {
                acc_insts += p.inst_len;
                if shard_ranges.len() + 1 < NUM_ISM_SHARDS && acc_insts >= target_per_shard && bi + 1 < n_batches {
                    shard_ranges.push((cur_start, bi + 1));
                    cur_start = bi + 1;
                    acc_insts = 0;
                }
            }
            if cur_start < n_batches {
                shard_ranges.push((cur_start, n_batches));
            }
        }

        let mut total_packed_insts = 0usize;
        let mut total_packed_chunks = 0usize;
        let mut pending_batch_indices: Vec<usize> = Vec::with_capacity(n_batches);
        for p in pending {
            let inst_start = total_packed_insts;
            total_packed_insts += p.inst_len;
            let chunk_start = total_packed_chunks;
            total_packed_chunks += p.n_chunks;
            self.ism_index.batch_eff_cull_sq.push(p.eff_cull_sq);
            self.ism_index.batch_max_rad_sq.push(p.max_rad_sq);
            self.ism_index.batch_proj_min_dist_sq.push(p.proj_min_dist_sq);
            self.ism_index.batch_min_proj_ratio_sq.push(p.min_proj_ratio_sq);
            self.ism_index.batch_flags.push(p.flags);
            pending_batch_indices.push(p.batch_idx);
            self.ism_index.entries.push(IsmIndexEntry {
                inst_start,
                inst_end: total_packed_insts,
                chunk_start,
                chunk_end: total_packed_chunks,
                has_far_lod: p.has_far_lod,
                has_mid_lod: p.has_mid_lod,
                near_tri_count: p.near_tri_count,
                close_shadow_buckets: p.close_shadow_buckets,
                near_shadow_buckets: p.near_shadow_buckets,
                mid_shadow_buckets: p.mid_shadow_buckets,
                mid_noshadow_buckets: p.mid_noshadow_buckets,
                far_shadow_buckets: p.far_shadow_buckets,
                far_noshadow_buckets: p.far_noshadow_buckets,
                shadow_only_near_buckets: p.shadow_only_near_buckets,
                shadow_only_mid_buckets: p.shadow_only_mid_buckets,
                shadow_only_far_buckets: p.shadow_only_far_buckets,
            });
        }

        // Pack ALL batch bounds, ALL instances, and ALL 64-instance chunks into contiguous table_origin SoAs!
        self.ism_index.table_origin = table_origin;
        self.ism_index.shard_ranges = shard_ranges;
        let mut batch_aabbs = AabbSoa::zeroed(n_batches);
        let mut all_aabbs = AabbSoa::zeroed(total_packed_insts);
        let mut all_rad_sq = AlignedBuf::zeroed(total_packed_insts);
        let mut all_rel_rows = Vec::with_capacity(total_packed_insts);
        let mut chunk_aabbs = AabbSoa::zeroed(total_packed_chunks);
        let mut chunk_max_rad_sq = Vec::with_capacity(total_packed_chunks);

        for (bidx, &batch_idx) in pending_batch_indices.iter().enumerate() {
            let cached = &self.ism_batches_vec[batch_idx];
            let entry = &self.ism_index.entries[bidx];
            let ox = (cached.origin[0] - table_origin[0]) as f32;
            let oy = (cached.origin[1] - table_origin[1]) as f32;
            let oz = (cached.origin[2] - table_origin[2]) as f32;
            batch_aabbs.cx[bidx] = cached.batch_center[0] + ox;
            batch_aabbs.cy[bidx] = cached.batch_center[1] + oy;
            batch_aabbs.cz[bidx] = cached.batch_center[2] + oz;
            batch_aabbs.ex[bidx] = cached.batch_extent[0];
            batch_aabbs.ey[bidx] = cached.batch_extent[1];
            batch_aabbs.ez[bidx] = cached.batch_extent[2];

            let s = entry.inst_start;
            let len = entry.inst_end - s;
            for k in 0..len {
                let d = s + k;
                all_aabbs.cx[d] = cached.aabb_soa.cx[k] + ox;
                all_aabbs.cy[d] = cached.aabb_soa.cy[k] + oy;
                all_aabbs.cz[d] = cached.aabb_soa.cz[k] + oz;
                all_aabbs.ex[d] = cached.aabb_soa.ex[k];
                all_aabbs.ey[d] = cached.aabb_soa.ey[k];
                all_aabbs.ez[d] = cached.aabb_soa.ez[k];
                all_rad_sq[d] = cached.rad_sq[k];
                let mut rows = cached.rel_rows[k];
                rows[0][3] += ox;
                rows[1][3] += oy;
                rows[2][3] += oz;
                all_rel_rows.push(rows);
            }
            if let Some(ca) = &cached.chunk_aabbs {
                let cs = entry.chunk_start;
                for c in 0..ca.len() {
                    let cd = cs + c;
                    chunk_aabbs.cx[cd] = ca.cx[c] + ox;
                    chunk_aabbs.cy[cd] = ca.cy[c] + oy;
                    chunk_aabbs.cz[cd] = ca.cz[c] + oz;
                    chunk_aabbs.ex[cd] = ca.ex[c];
                    chunk_aabbs.ey[cd] = ca.ey[c];
                    chunk_aabbs.ez[cd] = ca.ez[c];
                }
                chunk_max_rad_sq.extend_from_slice(&cached.chunk_max_rad_sq);
            }
        }

        self.ism_index.batch_aabbs = batch_aabbs;
        self.ism_index.all_aabbs = all_aabbs;
        self.ism_index.all_rad_sq = all_rad_sq;
        self.ism_index.all_rel_rows = all_rel_rows;
        self.ism_index.chunk_aabbs = chunk_aabbs;
        self.ism_index.chunk_max_rad_sq = chunk_max_rad_sq;
        total_ism_instances
    }
}
