//! `CullWorkspace`: zero-allocation frustum/Hi-Z culling and indirect-draw batching.

use super::*;

impl CullWorkspace {
    /// Pre-allocates all buffers for `max_instances` and `max_batches` (rounded up to a power of two).
    /// After construction, repeated calls to `cull_and_batch*` perform **zero heap allocations**.
    pub fn with_capacity(max_instances: usize, max_skeletal: usize, max_batches: usize) -> Self {
        let table_size = (max_batches.max(64) * 2).next_power_of_two();
        let num_chunks = max_instances.div_ceil(PARALLEL_CHUNK_SIZE).max(1);
        let mut chunk_scratch = Vec::with_capacity(num_chunks);
        for _ in 0..num_chunks {
            chunk_scratch.push(ChunkScratch {
                survivors: Vec::with_capacity(PARALLEL_CHUNK_SIZE),
                skipped_vis: 0,
                culled_frustum: 0,
                culled_hiz: 0,
            });
        }

        Self {
            indirect_commands: Vec::with_capacity(max_batches),
            batch_meta: Vec::with_capacity(max_batches),
            visible_instance_indices: Vec::with_capacity(max_instances),
            bucket_ranges: [BucketDrawRange::default(); PipelineBucket::COUNT],
            skeletal_commands: Vec::with_capacity(max_skeletal.min(1024)),
            skeletal_batch_meta: Vec::with_capacity(max_skeletal.min(1024)),
            visible_skeletal_indices: Vec::with_capacity(max_skeletal),
            stats: CullStats::default(),
            batch_table: vec![BatchMapSlot::default(); table_size],
            batch_table_mask: table_size - 1,
            generation: 1,
            accum_batches: Vec::with_capacity(max_batches),
            bucket_order: Vec::with_capacity(max_batches),
            pair_scratch: Vec::with_capacity(max_instances),
            chunk_scratch,
        }
    }

    #[inline]
    fn bump_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            for slot in &mut self.batch_table {
                slot.generation = 0;
            }
            self.generation = 1;
        }
    }

    #[inline]
    fn ensure_table_capacity(&mut self, required_batches: usize) {
        if required_batches * 2 > self.batch_table.len() {
            let new_len = (required_batches * 4).next_power_of_two();
            self.batch_table.resize(new_len, BatchMapSlot::default());
            self.batch_table_mask = new_len - 1;
            self.bump_generation();
            // Re-insert active accumulated batches
            let gen = self.generation;
            let mask = self.batch_table_mask;
            for (idx, b) in self.accum_batches.iter().enumerate() {
                let mut pos = hash_key(b.key) & mask;
                while self.batch_table[pos].generation == gen {
                    pos = (pos + 1) & mask;
                }
                self.batch_table[pos] = BatchMapSlot {
                    key: b.key,
                    batch_id: idx as u32,
                    generation: gen,
                };
            }
        }
    }

    #[inline(always)]
    fn get_or_insert_batch(
        &mut self,
        key: u64,
        bucket: u8,
        lod_level: u8,
        material_handle: u32,
        mesh_handle: u32,
    ) -> u32 {
        if (self.accum_batches.len() + 1) * 2 > self.batch_table.len() {
            self.ensure_table_capacity(self.accum_batches.len() + 1);
        }
        let gen = self.generation;
        let mask = self.batch_table_mask;
        let mut pos = hash_key(key) & mask;
        loop {
            let slot = &self.batch_table[pos];
            if slot.generation != gen {
                let id = self.accum_batches.len() as u32;
                self.batch_table[pos] = BatchMapSlot {
                    key,
                    batch_id: id,
                    generation: gen,
                };
                self.accum_batches.push(BatchAccum {
                    key,
                    bucket,
                    lod_level,
                    material_handle,
                    mesh_handle,
                    count: 1,
                    write_cursor: 0,
                });
                return id;
            }
            if slot.key == key {
                let id = slot.batch_id;
                self.accum_batches[id as usize].count += 1;
                return id;
            }
            pos = (pos + 1) & mask;
        }
    }

    /// Culls & batches raw AoS `MeshInstance` + `SkeletalInstance` slices directly from the shared Scene ABI.
    /// Automatically fans out across Rayon worker threads when `instances.len() >= PARALLEL_CHUNK_SIZE`.
    pub fn cull_and_batch(
        &mut self,
        header: &SceneFrameHeader,
        meshes: &[MeshAssetDesc],
        instances: &[MeshInstance],
        skeletal: &[SkeletalInstance],
        hiz: Option<&HiZPyramid>,
    ) {
        let frustum = FrustumPlanes::from_view_proj(&header.view_proj_matrix);
        let vp = &header.view_proj_matrix;
        let cam_pos = [
            header.camera_pos_near[0],
            header.camera_pos_near[1],
            header.camera_pos_near[2],
        ];
        let focal_y = header.proj_matrix[1][1].abs().max(0.5);

        self.reset_outputs(instances.len() as u32, skeletal.len() as u32);

        if instances.len() >= PARALLEL_CHUNK_SIZE {
            let num_chunks = instances.len().div_ceil(PARALLEL_CHUNK_SIZE);
            if self.chunk_scratch.len() < num_chunks {
                self.chunk_scratch.resize_with(num_chunks, || ChunkScratch {
                    survivors: Vec::with_capacity(PARALLEL_CHUNK_SIZE),
                    skipped_vis: 0,
                    culled_frustum: 0,
                    culled_hiz: 0,
                });
            }

            self.chunk_scratch[..num_chunks]
                .par_iter_mut()
                .enumerate()
                .for_each(|(chunk_idx, scratch)| {
                    scratch.survivors.clear();
                    scratch.skipped_vis = 0;
                    scratch.culled_frustum = 0;
                    scratch.culled_hiz = 0;

                    let base = chunk_idx * PARALLEL_CHUNK_SIZE;
                    let end = (base + PARALLEL_CHUNK_SIZE).min(instances.len());
                    for (local_i, inst) in instances[base..end].iter().enumerate() {
                        if (inst.vis_mask & vis_mask::MAIN_VIEW) == 0 {
                            scratch.skipped_vis += 1;
                            continue;
                        }
                        let min = [inst.aabb_min[0], inst.aabb_min[1], inst.aabb_min[2]];
                        let max = [inst.aabb_max[0], inst.aabb_max[1], inst.aabb_max[2]];
                        if !frustum.intersects_aabb_minmax(min, max) {
                            scratch.culled_frustum += 1;
                            continue;
                        }
                        if let Some(pyramid) = hiz {
                            if pyramid.is_aabb_occluded(vp, min, max) {
                                scratch.culled_hiz += 1;
                                continue;
                            }
                        }
                        let lod = select_lod(inst.aabb_min, inst.aabb_max, cam_pos, focal_y, meshes, inst.mesh_handle);
                        let bucket = unpack_bucket(inst.lod_flags) as u8;
                        let key = pack_batch_key(bucket, lod, inst.material_handle, inst.mesh_handle);
                        scratch.survivors.push(ChunkSurvivor {
                            batch_key: key,
                            instance_idx: (base + local_i) as u32,
                        });
                    }
                });

            self.merge_chunk_survivors(num_chunks, meshes);
        } else {
            // Single-threaded fast path for small scenes (avoids thread-pool wakeup overhead).
            self.bump_generation();
            self.accum_batches.clear();
            self.pair_scratch.clear();
            for (idx, inst) in instances.iter().enumerate() {
                if (inst.vis_mask & vis_mask::MAIN_VIEW) == 0 {
                    self.stats.skipped_vis_mask += 1;
                    continue;
                }
                let min = [inst.aabb_min[0], inst.aabb_min[1], inst.aabb_min[2]];
                let max = [inst.aabb_max[0], inst.aabb_max[1], inst.aabb_max[2]];
                if !frustum.intersects_aabb_minmax(min, max) {
                    self.stats.culled_frustum += 1;
                    continue;
                }
                if let Some(pyramid) = hiz {
                    if pyramid.is_aabb_occluded(vp, min, max) {
                        self.stats.culled_hiz += 1;
                        continue;
                    }
                }
                let lod = select_lod(inst.aabb_min, inst.aabb_max, cam_pos, focal_y, meshes, inst.mesh_handle);
                let bucket = unpack_bucket(inst.lod_flags) as u8;
                let key = pack_batch_key(bucket, lod, inst.material_handle, inst.mesh_handle);
                let batch_id = self.get_or_insert_batch(key, bucket, lod, inst.material_handle, inst.mesh_handle);
                self.pair_scratch.push((batch_id, idx as u32));
            }
            self.emit_static_batches(meshes);
        }

        // Cull & batch skeletal dino instances (typically 50–1,000 dinos).
        self.cull_skeletal_instances(&frustum, vp, hiz, meshes, skeletal);
    }

    /// Ultra-fast SoA culling path for persistent worlds where bounds are stored in `CullBoundsSoA`
    /// (4.5× smaller memory footprint than AoS `MeshInstance`).
    pub fn cull_and_batch_soa(
        &mut self,
        header: &SceneFrameHeader,
        meshes: &[MeshAssetDesc],
        soa: &CullBoundsSoA,
        skeletal: &[SkeletalInstance],
        hiz: Option<&HiZPyramid>,
    ) {
        let n = soa.len();
        let frustum = FrustumPlanes::from_view_proj(&header.view_proj_matrix);
        let vp = &header.view_proj_matrix;

        self.reset_outputs(n as u32, skeletal.len() as u32);

        let num_chunks = n.div_ceil(PARALLEL_CHUNK_SIZE).max(1);
        if self.chunk_scratch.len() < num_chunks {
            self.chunk_scratch.resize_with(num_chunks, || ChunkScratch {
                survivors: Vec::with_capacity(PARALLEL_CHUNK_SIZE),
                skipped_vis: 0,
                culled_frustum: 0,
                culled_hiz: 0,
            });
        }

        let cx = &soa.cx;
        let cy = &soa.cy;
        let cz = &soa.cz;
        let ex = &soa.ex;
        let ey = &soa.ey;
        let ez = &soa.ez;
        let meta = &soa.packed_meta;

        self.chunk_scratch[..num_chunks]
            .par_iter_mut()
            .enumerate()
            .for_each(|(chunk_idx, scratch)| {
                scratch.survivors.clear();
                scratch.skipped_vis = 0;
                scratch.culled_frustum = 0;
                scratch.culled_hiz = 0;

                let base = chunk_idx * PARALLEL_CHUNK_SIZE;
                let end = (base + PARALLEL_CHUNK_SIZE).min(n);
                for i in base..end {
                    let m = meta[i];
                    if (m & 1) == 0 {
                        scratch.skipped_vis += 1;
                        continue;
                    }
                    let x = cx[i];
                    let y = cy[i];
                    let z = cz[i];
                    let hx = ex[i];
                    let hy = ey[i];
                    let hz = ez[i];
                    if !frustum.intersects_aabb_ce(x, y, z, hx, hy, hz) {
                        scratch.culled_frustum += 1;
                        continue;
                    }
                    if let Some(pyramid) = hiz {
                        let min = [x - hx, y - hy, z - hz];
                        let max = [x + hx, y + hy, z + hz];
                        if pyramid.is_aabb_occluded(vp, min, max) {
                            scratch.culled_hiz += 1;
                            continue;
                        }
                    }
                    let bucket = ((m >> 1) & 0x7) as u8;
                    let material = ((m >> 8) & 0x00FF_FFFF) as u32;
                    let mesh = (m >> 32) as u32;
                    let key = pack_batch_key(bucket, 0, material, mesh);
                    scratch.survivors.push(ChunkSurvivor {
                        batch_key: key,
                        instance_idx: i as u32,
                    });
                }
            });

        self.merge_chunk_survivors(num_chunks, meshes);
        self.cull_skeletal_instances(&frustum, vp, hiz, meshes, skeletal);
    }

    fn reset_outputs(&mut self, input_instances: u32, input_skeletal: u32) {
        self.indirect_commands.clear();
        self.batch_meta.clear();
        self.visible_instance_indices.clear();
        for (i, r) in self.bucket_ranges.iter_mut().enumerate() {
            *r = BucketDrawRange {
                bucket: i as u8,
                command_offset: 0,
                command_count: 0,
                total_instances: 0,
            };
        }
        self.skeletal_commands.clear();
        self.skeletal_batch_meta.clear();
        self.visible_skeletal_indices.clear();
        self.stats = CullStats {
            input_instances,
            input_skeletal,
            ..CullStats::default()
        };
    }

    fn merge_chunk_survivors(&mut self, num_chunks: usize, meshes: &[MeshAssetDesc]) {
        self.bump_generation();
        self.accum_batches.clear();
        self.pair_scratch.clear();

        let mut skipped_vis = 0u32;
        let mut culled_frustum = 0u32;
        let mut culled_hiz = 0u32;

        // Avoid borrowing `self.chunk_scratch` while mutating `self.batch_table` via index loop.
        for c in 0..num_chunks {
            skipped_vis += self.chunk_scratch[c].skipped_vis;
            culled_frustum += self.chunk_scratch[c].culled_frustum;
            culled_hiz += self.chunk_scratch[c].culled_hiz;
            let len = self.chunk_scratch[c].survivors.len();
            for s in 0..len {
                let surv = self.chunk_scratch[c].survivors[s];
                let key = surv.batch_key;
                let bucket = ((key >> 60) & 0x7) as u8;
                let lod = ((key >> 56) & 0xF) as u8;
                let mat = ((key >> 32) & 0x00FF_FFFF) as u32;
                let mesh = key as u32;
                let batch_id = self.get_or_insert_batch(key, bucket, lod, mat, mesh);
                self.pair_scratch.push((batch_id, surv.instance_idx));
            }
        }

        self.stats.skipped_vis_mask += skipped_vis;
        self.stats.culled_frustum += culled_frustum;
        self.stats.culled_hiz += culled_hiz;

        self.emit_static_batches(meshes);
    }

    fn emit_static_batches(&mut self, meshes: &[MeshAssetDesc]) {
        let total_visible = self.pair_scratch.len();
        self.stats.visible_instances = total_visible as u32;
        if total_visible == 0 {
            return;
        }

        // Order batches by PipelineBucket (0..PipelineBucket::COUNT) using a 6-bucket counting pass.
        let mut bucket_counts = [0u32; PipelineBucket::COUNT];
        for b in &self.accum_batches {
            let idx = (b.bucket as usize).min(PipelineBucket::COUNT - 1);
            bucket_counts[idx] += 1;
        }

        let mut bucket_offsets = [0u32; PipelineBucket::COUNT];
        let mut cmd_cursor = 0u32;
        for b in 0..PipelineBucket::COUNT {
            bucket_offsets[b] = cmd_cursor;
            self.bucket_ranges[b] = BucketDrawRange {
                bucket: b as u8,
                command_offset: cmd_cursor,
                command_count: bucket_counts[b],
                total_instances: 0,
            };
            cmd_cursor += bucket_counts[b];
        }

        self.bucket_order.clear();
        self.bucket_order.resize(self.accum_batches.len(), 0);
        let mut bucket_write = bucket_offsets;
        for (batch_id, b) in self.accum_batches.iter().enumerate() {
            let b_idx = (b.bucket as usize).min(PipelineBucket::COUNT - 1);
            let dst = bucket_write[b_idx] as usize;
            self.bucket_order[dst] = batch_id as u32;
            bucket_write[b_idx] += 1;
        }

        // Assign contiguous `first_instance` offsets and build `DrawIndexedIndirectCommand` array.
        let mut inst_cursor = 0u32;
        for &batch_id in &self.bucket_order {
            let acc = &mut self.accum_batches[batch_id as usize];
            acc.write_cursor = inst_cursor;
            let (index_count, first_index, base_vertex) = meshes
                .get(acc.mesh_handle as usize)
                .map(|m| (m.index_count, m.index_offset, m.vertex_offset))
                .unwrap_or((0, 0, 0));

            self.indirect_commands.push(DrawIndexedIndirectCommand {
                index_count,
                instance_count: acc.count,
                first_index,
                base_vertex,
                first_instance: inst_cursor,
            });
            self.batch_meta.push(DrawBatchMeta {
                bucket: acc.bucket,
                lod_level: acc.lod_level,
                material_handle: acc.material_handle,
                mesh_handle: acc.mesh_handle,
            });
            let b_idx = (acc.bucket as usize).min(PipelineBucket::COUNT - 1);
            self.bucket_ranges[b_idx].total_instances += acc.count;
            inst_cursor += acc.count;
        }

        // Scatter visible instance indices into their batch's contiguous slot (zero allocs).
        self.visible_instance_indices.resize(total_visible, 0);
        for &(batch_id, inst_idx) in &self.pair_scratch {
            let acc = &mut self.accum_batches[batch_id as usize];
            let slot = acc.write_cursor as usize;
            self.visible_instance_indices[slot] = inst_idx;
            acc.write_cursor += 1;
        }

        self.stats.indirect_batch_count = self.indirect_commands.len() as u32;
    }

    fn cull_skeletal_instances(
        &mut self,
        frustum: &FrustumPlanes,
        vp: &Mat4,
        hiz: Option<&HiZPyramid>,
        meshes: &[MeshAssetDesc],
        skeletal: &[SkeletalInstance],
    ) {
        if skeletal.is_empty() {
            return;
        }

        self.bump_generation();
        self.accum_batches.clear();
        self.pair_scratch.clear();

        for (idx, inst) in skeletal.iter().enumerate() {
            if (inst.vis_mask & vis_mask::MAIN_VIEW) == 0 {
                self.stats.skipped_vis_mask += 1;
                continue;
            }
            let min = [inst.aabb_min[0], inst.aabb_min[1], inst.aabb_min[2]];
            let max = [inst.aabb_max[0], inst.aabb_max[1], inst.aabb_max[2]];
            if !frustum.intersects_aabb_minmax(min, max) {
                self.stats.culled_frustum += 1;
                continue;
            }
            if let Some(pyramid) = hiz {
                if pyramid.is_aabb_occluded(vp, min, max) {
                    self.stats.culled_hiz += 1;
                    continue;
                }
            }
            let bucket = PipelineBucket::Skeletal as u8;
            let key = pack_batch_key(bucket, 0, inst.material_handle, inst.mesh_handle);
            let batch_id = self.get_or_insert_batch(key, bucket, 0, inst.material_handle, inst.mesh_handle);
            self.pair_scratch.push((batch_id, idx as u32));
        }

        let total_skel = self.pair_scratch.len();
        self.stats.visible_skeletal = total_skel as u32;
        if total_skel == 0 {
            return;
        }

        let mut cursor = 0u32;
        for acc in &mut self.accum_batches {
            acc.write_cursor = cursor;
            let (index_count, first_index, base_vertex) = meshes
                .get(acc.mesh_handle as usize)
                .map(|m| (m.index_count, m.index_offset, m.vertex_offset))
                .unwrap_or((0, 0, 0));

            self.skeletal_commands.push(DrawIndexedIndirectCommand {
                index_count,
                instance_count: acc.count,
                first_index,
                base_vertex,
                first_instance: cursor,
            });
            self.skeletal_batch_meta.push(DrawBatchMeta {
                bucket: PipelineBucket::Skeletal as u8,
                lod_level: 0,
                material_handle: acc.material_handle,
                mesh_handle: acc.mesh_handle,
            });
            cursor += acc.count;
        }

        self.visible_skeletal_indices.resize(total_skel, 0);
        for &(batch_id, skel_idx) in &self.pair_scratch {
            let acc = &mut self.accum_batches[batch_id as usize];
            let slot = acc.write_cursor as usize;
            self.visible_skeletal_indices[slot] = skel_idx;
            acc.write_cursor += 1;
        }

        self.stats.skeletal_batch_count = self.skeletal_commands.len() as u32;
    }
}

#[inline(always)]
fn select_lod(
    aabb_min: [f32; 4],
    aabb_max: [f32; 4],
    cam_pos: [f32; 3],
    focal_y: f32,
    meshes: &[MeshAssetDesc],
    mesh_handle: u32,
) -> u8 {
    let Some(mesh) = meshes.get(mesh_handle as usize) else {
        return 0;
    };
    if mesh.lod_count <= 1 {
        return 0;
    }
    let cx = 0.5 * (aabb_min[0] + aabb_max[0]) - cam_pos[0];
    let cy = 0.5 * (aabb_min[1] + aabb_max[1]) - cam_pos[1];
    let cz = 0.5 * (aabb_min[2] + aabb_max[2]) - cam_pos[2];
    let dist_sq = (cx * cx + cy * cy + cz * cz).max(1.0);
    let radius = aabb_min[3].max(0.25);
    let screen_size_sq = (radius * focal_y) * (radius * focal_y) / dist_sq;
    let t = mesh.lod_screen_thresholds;
    let max_lod = (mesh.lod_count - 1).min(3) as u8;
    if screen_size_sq >= t[0] * t[0] {
        0
    } else if screen_size_sq >= t[1] * t[1] {
        1.min(max_lod)
    } else if screen_size_sq >= t[2] * t[2] {
        2.min(max_lod)
    } else {
        max_lod
    }
}
