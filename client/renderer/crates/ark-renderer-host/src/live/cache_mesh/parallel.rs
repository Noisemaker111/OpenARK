//! Parallel cold first-sync extraction for static meshes, skeletal meshes, and landscape
//! tiles: CPU/memory/IoStore extraction (reads, Nanite/classic decode, tangent + vertex
//! packing) runs across up to 16 scoped worker threads in chunks of 64, while material
//! pre-warming and GPU uploads commit sequentially in the caller's original order so
//! VRAM-budget decisions stay deterministic. The sequential path measured a 35.1 s
//! (up to 65.6 s) first-cutover `upload=` stall on the game thread; extraction is the
//! bulk of it and parallelizes, uploads stay sequential.

use super::*;

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Chunk size for parallel first-sync extraction: small enough that VRAM budget reads
/// inside concurrent decodes stay within 64 meshes of the sequential commit decisions.
pub(super) const PARALLEL_SYNC_CHUNK: usize = 64;

/// Per-phase wall-clock breakdown of one batch first-sync call (milliseconds).
/// `count` is the number of previously-uncached assets actually processed.
#[derive(Clone, Copy, Debug, Default)]
pub(in super::super) struct PhaseTiming {
    pub(in super::super) count: usize,
    pub(in super::super) extract_ms: f64,
    pub(in super::super) mats_ms: f64,
    pub(in super::super) upload_ms: f64,
    pub(in super::super) threads: usize,
}

impl PhaseTiming {
    pub(in super::super) fn total_ms(&self) -> f64 {
        self.extract_ms + self.mats_ms + self.upload_ms
    }
}

pub(in super::super) fn parallel_extract_threads() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 16)
}

/// Runs `extract` over `keys` preserving exact input order in the output.
/// Sequential for tiny batches (`< 8`); otherwise scoped worker threads pull indices
/// from an atomic counter and report over a channel. NOTE: IoStore fallback decode
/// serializes on the process-global iostore lock inside `extract` - those assets still
/// queue, but in-memory Nanite decode, classic LOD reads, tangent computation, texture
/// mip decode, and packing run fully parallel.
pub(in super::super) fn parallel_extract<T: Send>(
    keys: &[u64],
    threads: usize,
    extract: impl Fn(u64) -> T + Sync + Send,
) -> Vec<T> {
    if threads <= 1 || keys.len() < 8 {
        return keys.iter().map(|&k| extract(k)).collect();
    }
    let next = AtomicUsize::new(0);
    let (tx, rx) = std::sync::mpsc::channel::<(usize, T)>();
    std::thread::scope(|scope| {
        let extract = &extract;
        for _ in 0..threads.min(keys.len()) {
            let tx = tx.clone();
            let next = &next;
            scope.spawn(move || loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= keys.len() {
                    break;
                }
                if tx.send((i, extract(keys[i]))).is_err() {
                    break;
                }
            });
        }
        drop(tx);
        let mut by_index: HashMap<usize, T> = HashMap::new();
        for (i, v) in rx {
            by_index.insert(i, v);
        }
        (0..keys.len())
            .map(|i| by_index.remove(&i).expect("every index reported exactly once"))
            .collect()
    })
}

/// Dedupes pointers preserving first-seen order, dropping `0` and already-cached assets.
fn dedupe_pending(ptrs: &[u64], is_cached: impl Fn(u64) -> bool) -> Vec<u64> {
    let mut seen = HashSet::new();
    ptrs.iter()
        .copied()
        .filter(|p| *p != 0 && !is_cached(*p) && seen.insert(*p))
        .collect()
}

/// Mesh geometry extracted off-thread (reads + decode + pack) awaiting sequential commit
/// (materials + VRAM-budgeted GPU upload). See `ensure_static_meshes`.
pub(super) struct ExtractedStaticMesh {
    pub(super) mesh_ptr: u64,
    pub(super) resolved: ResolvedStaticMeshLods,
    pub(super) meta: CachedMeshMeta,
    pub(super) near_verts: Option<Vec<LiveVertex>>,
    pub(super) mid_verts: Option<Vec<LiveVertex>>,
    pub(super) far_verts: Option<Vec<LiveVertex>>,
}

/// Pure extraction half of `ensure_static_mesh`: process-memory reads, Nanite/classic LOD
/// resolution, audit-meta record (Mutex-guarded global), meta build, and vertex packing for
/// all three LODs. No `&mut self`, no backend - safe on scoped worker threads against a
/// shared `&RawProcessMemory` because every global it touches is atomic
/// (`NANITE_DECODE_COUNTERS`, `NaniteVramBudget`) or Mutex-guarded (audit map) or
/// `OnceLock` (`nanite_decode_mode`). Returns `None` when LOD resolution fails (caller
/// caches the failure exactly like the sequential path). Packing mid/far eagerly (instead
/// of only after the near upload succeeds) trades a little wasted packing on
/// budget-denied meshes for thread-local simplicity; byte counts and budget decisions
/// are unchanged.
pub(super) fn extract_static_mesh(mem: &RawProcessMemory, exe_base: u64, mesh_ptr: u64) -> Option<ExtractedStaticMesh> {
    let mesh_name = read_object_name(mem, exe_base, mesh_ptr).unwrap_or_default();
    let resolved = resolve_static_mesh_lods(
        mem,
        exe_base,
        mesh_ptr,
        &mesh_name,
        nanite_decode_mode(),
        &NANITE_DECODE_COUNTERS,
    )?;
    record_nanite_mesh_audit_meta(
        mesh_ptr,
        NaniteMeshAuditMeta {
            used_nanite: resolved.used_nanite,
            root_pages_decoded: resolved.nanite_root_pages_decoded,
            streamable_pages_decoded: resolved.nanite_streamable_pages_decoded,
            clusters_decoded: resolved.nanite_clusters_decoded,
            tris_decoded: resolved.nanite_tris_decoded,
            fallback_reason: resolved.nanite_fallback_reason.clone(),
        },
    );
    let material_ptrs = read_static_mesh_materials(mem, mesh_ptr);
    let meta = build_mesh_meta(&resolved.near_mesh, None, mesh_name, material_ptrs);
    let (near_verts, mid_verts, far_verts) = if meta.skip_as_volume || meta.is_water_plane {
        (None, None, None)
    } else {
        (
            Some(pack_vertices(&resolved.near_mesh)),
            resolved.mid_mesh.as_ref().map(|m| pack_vertices(m)),
            resolved.far_mesh.as_ref().map(|m| pack_vertices(m)),
        )
    };
    Some(ExtractedStaticMesh {
        mesh_ptr,
        resolved,
        meta,
        near_verts,
        mid_verts,
        far_verts,
    })
}

/// Mesh data extracted off-thread for skeletal meshes (see `ExtractedStaticMesh`).
pub(super) struct ExtractedSkeletalMesh {
    pub(super) mesh_ptr: u64,
    pub(super) meta: CachedMeshMeta,
    pub(super) inv_bind_matrices: Vec<Affine>,
    pub(super) has_skin_weights: bool,
    pub(super) is_fpv_arms: bool,
    pub(super) skinned_verts: Vec<LiveSkinnedVertex>,
    pub(super) indices: Vec<u32>,
}

/// Pure extraction half of `ensure_skeletal_mesh` (skinned-data read, tangents, vertex pack).
pub(super) fn extract_skeletal_mesh(
    mem: &RawProcessMemory,
    exe_base: u64,
    mesh_ptr: u64,
) -> Option<ExtractedSkeletalMesh> {
    let skel = skeletal_mesh_skinned_data(mem, mesh_ptr)?;
    let mesh_name = read_object_name(mem, exe_base, mesh_ptr).unwrap_or_default();
    let meta = build_mesh_meta(&skel.triangles, None, mesh_name, skel.material_ptrs.clone());
    let skel_tangents = resolve_mesh_tangents(&skel.triangles);
    let skinned_verts: Vec<LiveSkinnedVertex> = skel
        .triangles
        .positions
        .iter()
        .zip(&skel.triangles.normals)
        .zip(&skel.triangles.uvs)
        .zip(skel_tangents.iter())
        .zip(&skel.joints)
        .zip(&skel.weights)
        .map(
            |(((((&pos, &normal), &uv), &tangent), &j), &weights)| LiveSkinnedVertex {
                pos,
                normal,
                uv,
                tangent,
                joints: [u32::from(j[0]), u32::from(j[1]), u32::from(j[2]), u32::from(j[3])],
                weights,
            },
        )
        .collect();
    let ln = meta.mesh_name.to_ascii_lowercase();
    let is_fpv_arms = ln.contains("fpv") || ln.contains("arms") || ln.contains("1p") || ln.contains("hands");
    Some(ExtractedSkeletalMesh {
        mesh_ptr,
        meta,
        inv_bind_matrices: skel.inv_bind_matrices,
        has_skin_weights: skel.has_skin_weights,
        is_fpv_arms,
        skinned_verts,
        indices: skel.triangles.indices,
    })
}

fn pack_landscape_verts(lmesh: &ark_ue_bridge::live_mesh::LandscapeMeshData) -> Vec<LiveVertex> {
    let tangents = compute_mikkt_tangents(&lmesh.positions, &lmesh.normals, &lmesh.uvs, &lmesh.indices);
    lmesh
        .positions
        .iter()
        .zip(&lmesh.normals)
        .zip(&lmesh.uvs)
        .zip(&tangents)
        .map(|(((&pos, &normal), &uv), &tangent)| LiveVertex {
            pos,
            normal,
            uv,
            tangent,
        })
        .collect()
}

/// Landscape tile geometry extracted off-thread (heightmap mesh + packed verts, plus the
/// decimated chaos far mesh when present). The far mesh is read eagerly here instead of
/// only after the near upload succeeds (sequential-path behaviour); with no backend the
/// packed verts are simply dropped at commit, byte counts and uploads are unchanged.
pub(super) struct ExtractedLandscapeTile {
    pub(super) tile: LandscapeTilePod,
    pub(super) near_verts: Option<Vec<LiveVertex>>,
    pub(super) near_indices: Vec<u32>,
    pub(super) far_verts: Option<Vec<LiveVertex>>,
    pub(super) far_indices: Vec<u32>,
    pub(super) local_center: [f32; 3],
    pub(super) local_extent: [f32; 3],
}

/// Pure extraction half of `ensure_landscape_tile` (heightmap read + tangent/vertex pack;
/// touches no `self.backend`).
pub(super) fn extract_landscape_tile(
    mem: &RawProcessMemory,
    exe_base: u64,
    tile: &LandscapeTilePod,
) -> ExtractedLandscapeTile {
    let lmesh = read_landscape_tile_mesh(mem, exe_base, tile);
    let Some(lmesh) = lmesh else {
        return ExtractedLandscapeTile {
            tile: *tile,
            near_verts: None,
            near_indices: Vec::new(),
            far_verts: None,
            far_indices: Vec::new(),
            local_center: [0.0; 3],
            local_extent: [0.0; 3],
        };
    };
    let center = std::array::from_fn(|k| 0.5 * (lmesh.min_local[k] + lmesh.max_local[k]));
    let extent = std::array::from_fn(|k| 0.5 * (lmesh.max_local[k] - lmesh.min_local[k]));
    let (far_verts, far_indices) = if tile._pad0 == 1 {
        match read_chaos_heightfield_mesh_step(mem, tile, 8) {
            Some(far) => (Some(pack_landscape_verts(&far)), far.indices),
            None => (None, Vec::new()),
        }
    } else {
        (None, Vec::new())
    };
    ExtractedLandscapeTile {
        tile: *tile,
        near_verts: Some(pack_landscape_verts(&lmesh)),
        near_indices: lmesh.indices,
        far_verts,
        far_indices,
        local_center: center,
        local_extent: extent,
    }
}

impl LiveState {
    /// Sequential half of `ensure_static_mesh`: materials (cache hit after the batch
    /// pre-warm in `ensure_static_meshes`), sibling-wood inheritance, and VRAM-budgeted
    /// GPU uploads in the caller's original order.
    pub(super) fn commit_static_mesh(&mut self, mem: &RawProcessMemory, exe_base: u64, ex: ExtractedStaticMesh) {
        let ExtractedStaticMesh {
            mesh_ptr,
            resolved,
            mut meta,
            near_verts,
            mid_verts,
            far_verts,
        } = ex;
        if self.static_meshes.contains_key(&mesh_ptr) {
            return;
        }
        for &mat_ptr in &meta.material_ptrs.clone() {
            if mat_ptr != 0 {
                self.ensure_material(mem, exe_base, mat_ptr);
            }
        }
        self.inherit_sibling_wood_pbr_channels(mem, exe_base, &meta.material_ptrs);
        let mut uploaded_far = false;
        let mut uploaded_mid = false;
        if !meta.skip_as_volume && !meta.is_water_plane {
            if let (Some(backend), Some(near_verts)) = (self.backend.as_mut(), &near_verts) {
                let budget = global_nanite_vram_budget();
                let near_bytes = mesh_gpu_vram_bytes(near_verts.len(), resolved.near_mesh.indices.len());
                let near_allowed = !resolved.used_nanite || budget.try_reserve(near_bytes);
                if near_allowed {
                    if backend.upload_mesh(mesh_ptr, near_verts, &resolved.near_mesh.indices) {
                        if let (Some(mid), Some(mid_verts)) = (&resolved.mid_mesh, &mid_verts) {
                            let mid_bytes = mesh_gpu_vram_bytes(mid_verts.len(), mid.indices.len());
                            let mid_allowed = !resolved.used_nanite || budget.try_reserve(mid_bytes);
                            if mid_allowed {
                                if backend.upload_mesh(mesh_ptr | MID_LOD_KEY_BIT, mid_verts, &mid.indices) {
                                    uploaded_mid = true;
                                } else if resolved.used_nanite {
                                    budget.release(mid_bytes);
                                }
                            }
                        }
                        if let (Some(far), Some(far_verts)) = (&resolved.far_mesh, &far_verts) {
                            let far_bytes = mesh_gpu_vram_bytes(far_verts.len(), far.indices.len());
                            let far_allowed =
                                !resolved.used_nanite || (budget.allow_far_lod() && budget.try_reserve(far_bytes));
                            if far_allowed {
                                if backend.upload_mesh(mesh_ptr | FAR_LOD_KEY_BIT, far_verts, &far.indices) {
                                    uploaded_far = true;
                                } else if resolved.used_nanite {
                                    budget.release(far_bytes);
                                }
                            }
                        }
                    } else if resolved.used_nanite {
                        budget.release(near_bytes);
                    }
                }
            }
        }
        if uploaded_mid {
            meta.mid_sections = resolved.mid_mesh.map(|m| m.sections);
        }
        if uploaded_far {
            meta.far_sections = resolved.far_mesh.map(|m| m.sections);
        }
        self.static_meshes.insert(mesh_ptr, Some(meta));
    }

    /// Batch form of `ensure_static_mesh`: dedupes uncached pointers, extracts geometry
    /// across scoped worker threads in chunks of 64, pre-warms the chunk's materials in
    /// parallel (`ensure_materials`), then commits (VRAM-budgeted GPU uploads) sequentially
    /// in the caller's original order so budget decisions stay deterministic.
    pub(in super::super) fn ensure_static_meshes(
        &mut self,
        mem: &RawProcessMemory,
        exe_base: u64,
        ptrs: &[u64],
    ) -> PhaseTiming {
        let mut timing = PhaseTiming {
            threads: parallel_extract_threads(),
            ..PhaseTiming::default()
        };
        let pending = dedupe_pending(ptrs, |p| self.static_meshes.contains_key(&p));
        if pending.is_empty() {
            return timing;
        }
        if self.static_meshes.is_empty() {
            global_nanite_vram_budget().reset();
            clear_nanite_mesh_audit_meta();
        }
        timing.count = pending.len();
        for chunk in pending.chunks(PARALLEL_SYNC_CHUNK) {
            let t0 = std::time::Instant::now();
            let extracted = parallel_extract(chunk, timing.threads, |p| extract_static_mesh(mem, exe_base, p));
            timing.extract_ms += t0.elapsed().as_secs_f64() * 1000.0;
            // Pre-warm every unique material referenced by this chunk in parallel so the
            // sequential commits below hit `self.materials` in O(1) instead of blocking
            // on hundreds of sequential texture/VT decodes.
            let mut chunk_mats: Vec<u64> = Vec::new();
            for ex in extracted.iter().flatten() {
                chunk_mats.extend_from_slice(&ex.meta.material_ptrs);
            }
            timing.mats_ms += self.ensure_materials(mem, exe_base, &chunk_mats);
            let t1 = std::time::Instant::now();
            for (ptr, ex) in chunk.iter().zip(extracted) {
                match ex {
                    Some(ex) => self.commit_static_mesh(mem, exe_base, ex),
                    None => {
                        self.static_meshes.insert(*ptr, None);
                    }
                }
            }
            timing.upload_ms += t1.elapsed().as_secs_f64() * 1000.0;
        }
        if timing.count >= 64 {
            eprintln!(
                "ark_renderer_host first-sync statics: {} meshes extract={:.0}ms mats={:.0}ms commit={:.0}ms threads={}",
                timing.count, timing.extract_ms, timing.mats_ms, timing.upload_ms, timing.threads
            );
        }
        timing
    }

    /// Sequential half of `ensure_skeletal_mesh` (materials + skinned GPU upload).
    pub(super) fn commit_skeletal_mesh(&mut self, mem: &RawProcessMemory, exe_base: u64, ex: ExtractedSkeletalMesh) {
        let ExtractedSkeletalMesh {
            mesh_ptr,
            meta,
            inv_bind_matrices,
            has_skin_weights,
            is_fpv_arms,
            skinned_verts,
            indices,
        } = ex;
        if self.skeletal_meshes.contains_key(&mesh_ptr) {
            return;
        }
        for &mat_ptr in &meta.material_ptrs.clone() {
            if mat_ptr != 0 {
                self.ensure_material(mem, exe_base, mat_ptr);
            }
        }
        if let Some(backend) = self.backend.as_mut() {
            backend.upload_skinned_mesh(mesh_ptr | SKELETAL_KEY_BIT, &skinned_verts, &indices);
        }
        self.skeletal_meshes.insert(
            mesh_ptr,
            Some(CachedSkeletalMeta {
                meta,
                inv_bind_matrices,
                has_skin_weights,
                is_fpv_arms,
            }),
        );
    }

    /// Batch form of `ensure_skeletal_mesh` (parallel extract + material pre-warm,
    /// sequential commit in the caller's original order).
    pub(in super::super) fn ensure_skeletal_meshes(
        &mut self,
        mem: &RawProcessMemory,
        exe_base: u64,
        ptrs: &[u64],
    ) -> PhaseTiming {
        let mut timing = PhaseTiming {
            threads: parallel_extract_threads(),
            ..PhaseTiming::default()
        };
        let pending = dedupe_pending(ptrs, |p| self.skeletal_meshes.contains_key(&p));
        if pending.is_empty() {
            return timing;
        }
        timing.count = pending.len();
        for chunk in pending.chunks(PARALLEL_SYNC_CHUNK) {
            let t0 = std::time::Instant::now();
            let extracted = parallel_extract(chunk, timing.threads, |p| extract_skeletal_mesh(mem, exe_base, p));
            timing.extract_ms += t0.elapsed().as_secs_f64() * 1000.0;
            let mut chunk_mats: Vec<u64> = Vec::new();
            for ex in extracted.iter().flatten() {
                chunk_mats.extend_from_slice(&ex.meta.material_ptrs);
            }
            timing.mats_ms += self.ensure_materials(mem, exe_base, &chunk_mats);
            let t1 = std::time::Instant::now();
            for (ptr, ex) in chunk.iter().zip(extracted) {
                match ex {
                    Some(ex) => self.commit_skeletal_mesh(mem, exe_base, ex),
                    None => {
                        self.skeletal_meshes.insert(*ptr, None);
                    }
                }
            }
            timing.upload_ms += t1.elapsed().as_secs_f64() * 1000.0;
        }
        timing
    }

    /// Sequential half of `ensure_landscape_tile`: failure diagnostics (rate-limited,
    /// `land_diag_count`) for unreadable tiles, otherwise GPU terrain uploads in tile order.
    pub(super) fn commit_landscape_tile(&mut self, mem: &RawProcessMemory, exe_base: u64, ex: ExtractedLandscapeTile) {
        let ExtractedLandscapeTile {
            tile,
            near_verts,
            near_indices,
            far_verts,
            far_indices,
            local_center,
            local_extent,
        } = ex;
        let Some(near_verts) = near_verts else {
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
        let mut has_far_mesh = false;
        if let Some(backend) = self.backend.as_mut() {
            backend.upload_mesh(tile.component_ptr | LANDSCAPE_KEY_BIT, &near_verts, &near_indices);
            if let Some(far_verts) = &far_verts {
                backend.upload_mesh(
                    tile.component_ptr | LANDSCAPE_KEY_BIT | FAR_LOD_KEY_BIT,
                    far_verts,
                    &far_indices,
                );
                has_far_mesh = true;
            }
        }
        self.landscape_tiles.insert(
            tile.component_ptr,
            Some(CachedLandscapeTile {
                heightmap_texture_ptr: tile.heightmap_texture_ptr,
                is_chaos_heightfield: tile._pad0 == 1,
                has_far_mesh,
                local_center,
                local_extent,
            }),
        );
    }

    fn landscape_tile_pending(&self, tile: &LandscapeTilePod) -> bool {
        // Mirrors the `ensure_landscape_tile` early return: a cached failure (`None`)
        // or a cached tile with the same heightmap is never re-extracted.
        match self.landscape_tiles.get(&tile.component_ptr) {
            Some(None) => false,
            Some(Some(cached)) => cached.heightmap_texture_ptr != tile.heightmap_texture_ptr,
            None => true,
        }
    }

    /// Batch form of `ensure_landscape_tile`: extracts uncached tiles (heightmap read +
    /// tangent/vertex pack, no backend access) in parallel across scoped worker threads,
    /// then uploads GPU terrain meshes sequentially in tile order.
    pub(in super::super) fn ensure_landscape_tiles(
        &mut self,
        mem: &RawProcessMemory,
        exe_base: u64,
        tiles: &[LandscapeTilePod],
    ) -> PhaseTiming {
        let mut timing = PhaseTiming {
            threads: parallel_extract_threads(),
            ..PhaseTiming::default()
        };
        let mut seen = HashSet::new();
        let pending: Vec<LandscapeTilePod> = tiles
            .iter()
            .copied()
            .filter(|t| t.heightmap_texture_ptr != 0 && seen.insert(t.component_ptr) && self.landscape_tile_pending(t))
            .collect();
        if pending.is_empty() {
            return timing;
        }
        timing.count = pending.len();
        let keys: Vec<u64> = (0..pending.len() as u64).collect();
        for chunk in keys.chunks(PARALLEL_SYNC_CHUNK) {
            let t0 = std::time::Instant::now();
            let extracted = parallel_extract(chunk, timing.threads, |i| {
                extract_landscape_tile(mem, exe_base, &pending[i as usize])
            });
            timing.extract_ms += t0.elapsed().as_secs_f64() * 1000.0;
            let t1 = std::time::Instant::now();
            for ex in extracted {
                self.commit_landscape_tile(mem, exe_base, ex);
            }
            timing.upload_ms += t1.elapsed().as_secs_f64() * 1000.0;
        }
        timing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sequential<T: Clone>(keys: &[u64], f: impl Fn(u64) -> T) -> Vec<T> {
        keys.iter().map(|&k| f(k)).collect()
    }

    #[test]
    fn parallel_extract_preserves_order_empty_and_small() {
        for n in [0usize, 1, 2, 7] {
            let keys: Vec<u64> = (0..n as u64).collect();
            let expected = sequential(&keys, |k| k * 3 + 1);
            let got = parallel_extract(&keys, 4, |k| k * 3 + 1);
            assert_eq!(got, expected, "n={n}");
            // Single-thread path must agree too.
            let got1 = parallel_extract(&keys, 1, |k| k * 3 + 1);
            assert_eq!(got1, expected, "n={n} threads=1");
        }
    }

    #[test]
    fn parallel_extract_preserves_order_large_batch() {
        for n in [8usize, 63, 64, 65, 200] {
            let keys: Vec<u64> = (0..n as u64).map(|i| 0x1000 + i * 8).collect();
            let expected = sequential(&keys, |k| k ^ (k >> 3));
            let got = parallel_extract(&keys, 16, |k| k ^ (k >> 3));
            assert_eq!(got, expected, "n={n}");
        }
    }

    #[test]
    fn dedupe_pending_drops_cached_zero_and_duplicates() {
        let cached: HashSet<u64> = HashSet::from([0x20u64, 0x50]);
        let got = dedupe_pending(&[0x10, 0x20, 0x10, 0, 0x30, 0x20, 0x50, 0x30], |p| cached.contains(&p));
        assert_eq!(got, vec![0x10, 0x30]);
        assert!(dedupe_pending(&[], |_| false).is_empty());
        assert!(dedupe_pending(&[0, 0], |_| false).is_empty());
    }

    #[test]
    fn parallel_extract_threads_clamped() {
        let t = parallel_extract_threads();
        assert!((1..=16).contains(&t), "threads={t}");
    }
}
