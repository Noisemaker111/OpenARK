//! Persistent CPU & GPU static mesh, skeletal mesh, far-LOD, and landscape tile caches.

use ark_simd::aligned::AlignedBuf;
use ark_simd::frustum::AabbSoa;
use ark_ue_bridge::live_mesh::{
    decimate_mesh_far_lod, diagnose_chaos_heightfield, diagnose_texture2d,
    read_chaos_heightfield_mesh_step, read_landscape_tile_mesh, read_object_name,
    read_static_mesh_materials, skeletal_mesh_skinned_data, static_mesh_lod_pair, MeshSection,
    MeshTriangles,
};
use ark_ue_bridge::{InstancedStaticMeshBatchPod, LandscapeTilePod, RawProcessMemory};
use ark_vk_renderer::live::{LiveSkinnedVertex, LiveVertex};

use super::cache_tex::{is_foliage_keyword, is_volume_or_sky_name};
use super::{
    compose_ism, world_aabb, Affine, LiveState, FAR_LOD_KEY_BIT, LANDSCAPE_KEY_BIT,
    SKELETAL_KEY_BIT,
};

pub(super) struct CachedMeshMeta {
    pub(super) center: [f32; 3],
    pub(super) extent: [f32; 3],
    pub(super) radius: f32,
    pub(super) near_sections: Vec<MeshSection>,
    pub(super) far_sections: Option<Vec<MeshSection>>,
    pub(super) material_ptrs: Vec<u64>,
    pub(super) mesh_name: String,
    pub(super) skip_as_volume: bool,
    pub(super) is_water_plane: bool,
    pub(super) is_hlod: bool,
    pub(super) is_underwater_prop: bool,
    pub(super) is_foliage_name: bool,
    pub(super) is_rock_name: bool,
    pub(super) is_bark_name: bool,
    pub(super) is_obelisk_name: bool,
}

pub(super) struct CachedSkeletalMeta {
    pub(super) meta: CachedMeshMeta,
    pub(super) inv_bind_matrices: Vec<Affine>,
    pub(super) has_skin_weights: bool,
    pub(super) is_fpv_arms: bool,
}

pub(super) struct CachedLandscapeTile {
    pub(super) heightmap_texture_ptr: u64,
    pub(super) is_chaos_heightfield: bool,
    pub(super) has_far_mesh: bool,
    pub(super) local_center: [f32; 3],
    pub(super) local_extent: [f32; 3],
}

pub(super) struct CachedIsmBatch {
    pub(super) static_mesh_ptr: u64,
    pub(super) instance_data_ptr: u64,
    pub(super) instance_count: u32,
    pub(super) origin: [f64; 3],
    pub(super) parent_rot_scale: [[f32; 3]; 3],
    pub(super) end_cull_distance: f32,
    pub(super) batch_center: [f32; 3],
    pub(super) batch_extent: [f32; 3],
    pub(super) max_rad_sq: f32,
    pub(super) rel_rows: Vec<Affine>,
    pub(super) rad_sq: AlignedBuf<f32>,
    pub(super) aabb_soa: AabbSoa,
    /// Optional 64-instance chunk hierarchy for fast early-reject of large batches (`len >= 128`).
    pub(super) chunk_aabbs: Option<AabbSoa>,
    pub(super) chunk_max_rad_sq: Vec<f32>,
    pub(super) override_mat0: u64,
}

impl LiveState {
    pub(super) fn ensure_static_mesh(
        &mut self,
        mem: &RawProcessMemory,
        exe_base: u64,
        mesh_ptr: u64,
    ) {
        if self.static_meshes.contains_key(&mesh_ptr) {
            return;
        }
        let Some((near_mesh, ue_far_mesh)) = static_mesh_lod_pair(mem, mesh_ptr) else {
            self.static_meshes.insert(mesh_ptr, None);
            return;
        };
        let mesh_name = read_object_name(mem, exe_base, mesh_ptr).unwrap_or_default();
        // Use real UE far LOD or section-safe UV-preserving decimated LOD for distant (>115 m) geometry!
        let far_mesh = ue_far_mesh.or_else(|| decimate_mesh_far_lod(&near_mesh));
        let material_ptrs = read_static_mesh_materials(mem, mesh_ptr);
        for &mat_ptr in &material_ptrs {
            if mat_ptr != 0 {
                self.ensure_material(mem, exe_base, mat_ptr);
            }
        }
        let far_sections = far_mesh.as_ref().map(|m| m.sections.clone());
        let meta = build_mesh_meta(&near_mesh, far_sections, mesh_name, material_ptrs);
        if !meta.skip_as_volume && !meta.is_water_plane {
            let near_verts = pack_vertices(&near_mesh);
            if let Some(backend) = self.backend.as_mut() {
                backend.upload_mesh(mesh_ptr, &near_verts, &near_mesh.indices);
                if let Some(far) = &far_mesh {
                    let far_verts = pack_vertices(far);
                    backend.upload_mesh(mesh_ptr | FAR_LOD_KEY_BIT, &far_verts, &far.indices);
                }
            }
        }
        self.static_meshes.insert(mesh_ptr, Some(meta));
    }

    pub(super) fn ensure_skeletal_mesh(
        &mut self,
        mem: &RawProcessMemory,
        exe_base: u64,
        mesh_ptr: u64,
    ) {
        if self.skeletal_meshes.contains_key(&mesh_ptr) {
            return;
        }
        let Some(skel) = skeletal_mesh_skinned_data(mem, mesh_ptr) else {
            self.skeletal_meshes.insert(mesh_ptr, None);
            return;
        };
        let mesh_name = read_object_name(mem, exe_base, mesh_ptr).unwrap_or_default();
        for &mat_ptr in &skel.material_ptrs {
            if mat_ptr != 0 {
                self.ensure_material(mem, exe_base, mat_ptr);
            }
        }
        let meta = build_mesh_meta(&skel.triangles, None, mesh_name, skel.material_ptrs);
        let skinned_verts: Vec<LiveSkinnedVertex> = skel
            .triangles
            .positions
            .iter()
            .zip(&skel.triangles.normals)
            .zip(&skel.triangles.uvs)
            .zip(&skel.joints)
            .zip(&skel.weights)
            .map(|((((&pos, &normal), &uv), &j), &weights)| LiveSkinnedVertex {
                pos,
                normal,
                uv,
                joints: [
                    u32::from(j[0]),
                    u32::from(j[1]),
                    u32::from(j[2]),
                    u32::from(j[3]),
                ],
                weights,
            })
            .collect();
        if let Some(backend) = self.backend.as_mut() {
            backend.upload_skinned_mesh(
                mesh_ptr | SKELETAL_KEY_BIT,
                &skinned_verts,
                &skel.triangles.indices,
            );
        }
        let ln = meta.mesh_name.to_ascii_lowercase();
        let is_fpv_arms =
            ln.contains("fpv") || ln.contains("arms") || ln.contains("1p") || ln.contains("hands");
        self.skeletal_meshes.insert(
            mesh_ptr,
            Some(CachedSkeletalMeta {
                meta,
                inv_bind_matrices: skel.inv_bind_matrices,
                has_skin_weights: skel.has_skin_weights,
                is_fpv_arms,
            }),
        );
    }

    pub(super) fn ensure_landscape_tile(
        &mut self,
        mem: &RawProcessMemory,
        exe_base: u64,
        tile: &LandscapeTilePod,
    ) {
        if let Some(existing) = self.landscape_tiles.get(&tile.component_ptr) {
            if existing
                .as_ref()
                .is_none_or(|c| c.heightmap_texture_ptr == tile.heightmap_texture_ptr)
            {
                return;
            }
        }
        let Some(lmesh) = read_landscape_tile_mesh(mem, exe_base, tile) else {
            if self.land_diag_count < 4 {
                self.land_diag_count += 1;
                if tile._pad0 == 1 {
                    eprintln!(
                        "  landscape-diag[chaos]: comp={:#x} pos={:?} {}",
                        tile.component_ptr,
                        tile.transform.translation_xyz,
                        diagnose_chaos_heightfield(mem, tile.heightmap_texture_ptr)
                    );
                } else {
                    eprintln!(
                        "  landscape-diag[tex]: comp={:#x} quads={} tex={}",
                        tile.component_ptr,
                        tile.component_size_quads,
                        diagnose_texture2d(mem, exe_base, tile.heightmap_texture_ptr)
                    );
                }
            }
            self.landscape_tiles.insert(tile.component_ptr, None);
            return;
        };
        let verts: Vec<LiveVertex> = lmesh
            .positions
            .iter()
            .zip(&lmesh.normals)
            .zip(&lmesh.uvs)
            .map(|((&pos, &normal), &uv)| LiveVertex { pos, normal, uv })
            .collect();
        let mut has_far_mesh = false;
        if let Some(backend) = self.backend.as_mut() {
            backend.upload_mesh(
                tile.component_ptr | LANDSCAPE_KEY_BIT,
                &verts,
                &lmesh.indices,
            );
            if tile._pad0 == 1 {
                if let Some(far_lmesh) = read_chaos_heightfield_mesh_step(mem, tile, 8) {
                    let far_verts: Vec<LiveVertex> = far_lmesh
                        .positions
                        .iter()
                        .zip(&far_lmesh.normals)
                        .zip(&far_lmesh.uvs)
                        .map(|((&pos, &normal), &uv)| LiveVertex { pos, normal, uv })
                        .collect();
                    backend.upload_mesh(
                        tile.component_ptr | LANDSCAPE_KEY_BIT | FAR_LOD_KEY_BIT,
                        &far_verts,
                        &far_lmesh.indices,
                    );
                    has_far_mesh = true;
                }
            }
        }
        let center = std::array::from_fn(|k| 0.5 * (lmesh.min_local[k] + lmesh.max_local[k]));
        let extent = std::array::from_fn(|k| 0.5 * (lmesh.max_local[k] - lmesh.min_local[k]));
        self.landscape_tiles.insert(
            tile.component_ptr,
            Some(CachedLandscapeTile {
                heightmap_texture_ptr: tile.heightmap_texture_ptr,
                is_chaos_heightfield: tile._pad0 == 1,
                has_far_mesh,
                local_center: center,
                local_extent: extent,
            }),
        );
    }
}

pub(super) fn build_mesh_meta(
    mesh: &MeshTriangles,
    far_sections: Option<Vec<MeshSection>>,
    mesh_name: String,
    material_ptrs: Vec<u64>,
) -> CachedMeshMeta {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for p in &mesh.positions {
        for i in 0..3 {
            min[i] = min[i].min(p[i]);
            max[i] = max[i].max(p[i]);
        }
    }
    let center = std::array::from_fn(|i| 0.5 * (max[i] + min[i]));
    let extent = std::array::from_fn(|i| 0.5 * (max[i] - min[i]));
    let radius = (extent[0] * extent[0] + extent[1] * extent[1] + extent[2] * extent[2]).sqrt();
    let lower = mesh_name.to_ascii_lowercase();
    let is_water_plane = lower.contains("oceanplane")
        || lower.contains("waterplane")
        || lower.contains("water_plane")
        || lower.contains("ocean_plane")
        || lower.contains("waterbody")
        || lower.contains("watermesh");
    let skip_as_volume = is_volume_or_sky_name(&lower);
    let is_hlod = lower.contains("hlod") || lower.contains("impostor");
    let is_underwater_prop = lower.contains("sponge")
        || lower.contains("coral")
        || lower.contains("seaweed")
        || lower.contains("kelp")
        || lower.contains("anemone")
        || lower.contains("barnacle")
        || lower.contains("underwater");
    let is_foliage_name = is_foliage_keyword(&lower);
    let is_rock_name = lower.contains("rock")
        || lower.contains("stone")
        || lower.contains("boulder")
        || lower.contains("cliff")
        || lower.contains("pebble")
        || lower.contains("sand")
        || lower.contains("crag");
    let is_bark_name = lower.contains("trunk")
        || lower.contains("bark")
        || lower.contains("wood")
        || lower.contains("log")
        || lower.contains("driftwood")
        || lower.contains("stump");
    let is_obelisk_name = lower.contains("obelisk") || lower.contains("beacon");
    CachedMeshMeta {
        center,
        extent,
        radius,
        near_sections: mesh.sections.clone(),
        far_sections,
        material_ptrs,
        mesh_name,
        skip_as_volume,
        is_water_plane,
        is_hlod,
        is_underwater_prop,
        is_foliage_name,
        is_rock_name,
        is_bark_name,
        is_obelisk_name,
    }
}

pub(super) fn pack_vertices(mesh: &MeshTriangles) -> Vec<LiveVertex> {
    mesh.positions
        .iter()
        .zip(&mesh.normals)
        .zip(&mesh.uvs)
        .map(|((&pos, &normal), &uv)| LiveVertex { pos, normal, uv })
        .collect()
}

pub(super) fn build_cached_ism_batch(
    batch: &InstancedStaticMeshBatchPod,
    parent_rs: [[f32; 3]; 3],
    raw_bytes: &[u8],
    local_center: [f32; 3],
    local_extent: [f32; 3],
    end_cull_distance: f32,
    override_mat0: u64,
) -> CachedIsmBatch {
    let count = raw_bytes.len() / 64;
    let mut rel_rows = Vec::with_capacity(count);
    let mut aabb_soa = AabbSoa::zeroed(count);
    let mut rad_sq = AlignedBuf::zeroed(count);
    let parent_rel: Affine = [
        [parent_rs[0][0], parent_rs[0][1], parent_rs[0][2], 0.0],
        [parent_rs[1][0], parent_rs[1][1], parent_rs[1][2], 0.0],
        [parent_rs[2][0], parent_rs[2][1], parent_rs[2][2], 0.0],
    ];
    let mut bmin = [f32::INFINITY; 3];
    let mut bmax = [f32::NEG_INFINITY; 3];
    let mut max_rad_sq = 0.0f32;
    let mut written = 0usize;
    for chunk in raw_bytes.chunks_exact(64) {
        let rows = compose_ism(parent_rel, chunk);
        let (wc, we, rad) = world_aabb(rows, local_center, local_extent);
        if !wc[0].is_finite() || !wc[1].is_finite() || !wc[2].is_finite() || !rad.is_finite() {
            continue;
        }
        let r2 = rad * rad;
        aabb_soa.cx[written] = wc[0];
        aabb_soa.cy[written] = wc[1];
        aabb_soa.cz[written] = wc[2];
        aabb_soa.ex[written] = we[0];
        aabb_soa.ey[written] = we[1];
        aabb_soa.ez[written] = we[2];
        rad_sq[written] = r2;
        max_rad_sq = max_rad_sq.max(r2);
        for k in 0..3 {
            bmin[k] = bmin[k].min(wc[k] - we[k]);
            bmax[k] = bmax[k].max(wc[k] + we[k]);
        }
        rel_rows.push(rows);
        written += 1;
    }
    if written < count {
        let mut trimmed = AabbSoa::zeroed(written);
        let mut trimmed_r2 = AlignedBuf::zeroed(written);
        trimmed.cx[..written].copy_from_slice(&aabb_soa.cx[..written]);
        trimmed.cy[..written].copy_from_slice(&aabb_soa.cy[..written]);
        trimmed.cz[..written].copy_from_slice(&aabb_soa.cz[..written]);
        trimmed.ex[..written].copy_from_slice(&aabb_soa.ex[..written]);
        trimmed.ey[..written].copy_from_slice(&aabb_soa.ey[..written]);
        trimmed.ez[..written].copy_from_slice(&aabb_soa.ez[..written]);
        trimmed_r2[..written].copy_from_slice(&rad_sq[..written]);
        aabb_soa = trimmed;
        rad_sq = trimmed_r2;
    }

    let (chunk_aabbs, chunk_max_rad_sq) = if written >= 128 {
        let n_chunks = written.div_ceil(64);
        let mut ca = AabbSoa::zeroed(n_chunks);
        let mut cr = vec![0.0f32; n_chunks];
        for c in 0..n_chunks {
            let start = c * 64;
            let end = (start + 64).min(written);
            let mut cmin = [f32::INFINITY; 3];
            let mut cmax = [f32::NEG_INFINITY; 3];
            let mut cmr2 = 0.0f32;
            for i in start..end {
                cmin[0] = cmin[0].min(aabb_soa.cx[i] - aabb_soa.ex[i]);
                cmin[1] = cmin[1].min(aabb_soa.cy[i] - aabb_soa.ey[i]);
                cmin[2] = cmin[2].min(aabb_soa.cz[i] - aabb_soa.ez[i]);
                cmax[0] = cmax[0].max(aabb_soa.cx[i] + aabb_soa.ex[i]);
                cmax[1] = cmax[1].max(aabb_soa.cy[i] + aabb_soa.ey[i]);
                cmax[2] = cmax[2].max(aabb_soa.cz[i] + aabb_soa.ez[i]);
                cmr2 = cmr2.max(rad_sq[i]);
            }
            ca.cx[c] = 0.5 * (cmin[0] + cmax[0]);
            ca.cy[c] = 0.5 * (cmin[1] + cmax[1]);
            ca.cz[c] = 0.5 * (cmin[2] + cmax[2]);
            ca.ex[c] = 0.5 * (cmax[0] - cmin[0]);
            ca.ey[c] = 0.5 * (cmax[1] - cmin[1]);
            ca.ez[c] = 0.5 * (cmax[2] - cmin[2]);
            cr[c] = cmr2;
        }
        (Some(ca), cr)
    } else {
        (None, Vec::new())
    };

    let batch_center = if written > 0 {
        std::array::from_fn(|k| 0.5 * (bmin[k] + bmax[k]))
    } else {
        [0.0; 3]
    };
    let batch_extent = if written > 0 {
        std::array::from_fn(|k| 0.5 * (bmax[k] - bmin[k]))
    } else {
        [0.0; 3]
    };
    CachedIsmBatch {
        static_mesh_ptr: batch.static_mesh_ptr,
        instance_data_ptr: batch.instance_data_ptr,
        instance_count: batch.instance_count,
        origin: batch.transform.translation_xyz,
        parent_rot_scale: parent_rs,
        end_cull_distance,
        batch_center,
        batch_extent,
        max_rad_sq,
        rel_rows,
        rad_sq,
        aabb_soa,
        chunk_aabbs,
        chunk_max_rad_sq,
        override_mat0,
    }
}
