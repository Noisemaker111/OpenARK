//! Persistent CPU & GPU static mesh, skeletal mesh, far-LOD, and landscape tile caches.

mod budget;
mod decode;
mod iostore;
mod lod;

#[cfg(test)]
mod tests_budget;
#[cfg(test)]
mod tests_mesh;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use ark_render_lint::audit::MeshGeometrySource;
use ark_simd::aligned::AlignedBuf;
use ark_simd::frustum::AabbSoa;
#[cfg(test)]
use ark_ue_bridge::live_mesh::iostore_bulk::IoStoreBulkReader;
#[cfg(test)]
use ark_ue_bridge::live_mesh::landscape::{
    default_beach_clutter_rules, generate_landscape_clutter, read_landscape_grass_varieties,
    read_landscape_weightmap_tile, synthesize_elevation_slope_weightmap, ClutterKind, ClutterScatterRule,
    ClutterWeightMask, LandscapeClutterBatch, LandscapeLayerKind, LandscapeWeightmapTile,
};
use ark_ue_bridge::live_mesh::nanite::{
    decode_static_mesh_nanite_budgeted_diag, read_static_mesh_nanite_header, DecodedNaniteMesh, NaniteFallbackReason,
    NaniteResourcesMeta,
};
#[cfg(test)]
use ark_ue_bridge::live_mesh::LandscapeMeshData;
use ark_ue_bridge::live_mesh::{
    compute_mikkt_tangents, decimate_mesh_far_lod, diagnose_chaos_heightfield, diagnose_texture2d,
    read_chaos_heightfield_mesh_step, read_landscape_tile_mesh, read_object_name, read_static_mesh_materials,
    skeletal_mesh_skinned_data, static_mesh_lod_pair, MeshSection, MeshTriangles,
};
use ark_ue_bridge::{InstancedStaticMeshBatchPod, LandscapeTilePod, MemoryReader, RawProcessMemory};
use ark_vk_renderer::live::{LiveSkinnedVertex, LiveVertex};

use super::cache_tex::{is_foliage_keyword, is_volume_or_sky_name};
use super::{
    compose_ism, world_aabb, Affine, LiveState, FAR_LOD_KEY_BIT, LANDSCAPE_KEY_BIT, MID_LOD_KEY_BIT, NEAR_LOD_DIST_SQ,
    SKELETAL_KEY_BIT,
};

#[allow(unused_imports)]
pub(super) use budget::*;
#[allow(unused_imports)]
pub(super) use decode::*;
pub(super) use iostore::oodle_iostore;
#[allow(unused_imports)]
pub(super) use lod::*;

pub(super) struct CachedMeshMeta {
    pub(super) center: [f32; 3],
    pub(super) extent: [f32; 3],
    pub(super) radius: f32,
    pub(super) near_sections: Vec<MeshSection>,
    /// Stage 3B mid distance LOD sections (`55..120 m`, `~20%` tris), uploaded under
    /// `MID_LOD_KEY_BIT` when present.
    pub(super) mid_sections: Option<Vec<MeshSection>>,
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
    #[allow(dead_code)]
    pub(super) has_tangents: bool,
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
    pub(super) fn ensure_static_mesh(&mut self, mem: &RawProcessMemory, exe_base: u64, mesh_ptr: u64) {
        if self.static_meshes.contains_key(&mesh_ptr) {
            return;
        }
        if self.static_meshes.is_empty() {
            global_nanite_vram_budget().reset();
            clear_nanite_mesh_audit_meta();
        }
        let mesh_name = read_object_name(mem, exe_base, mesh_ptr).unwrap_or_default();
        let Some(resolved) = resolve_static_mesh_lods(
            mem,
            exe_base,
            mesh_ptr,
            &mesh_name,
            nanite_decode_mode(),
            &NANITE_DECODE_COUNTERS,
        ) else {
            self.static_meshes.insert(mesh_ptr, None);
            return;
        };
        let used_nanite = resolved.used_nanite;
        record_nanite_mesh_audit_meta(
            mesh_ptr,
            NaniteMeshAuditMeta {
                used_nanite,
                root_pages_decoded: resolved.nanite_root_pages_decoded,
                streamable_pages_decoded: resolved.nanite_streamable_pages_decoded,
                clusters_decoded: resolved.nanite_clusters_decoded,
                tris_decoded: resolved.nanite_tris_decoded,
                fallback_reason: resolved.nanite_fallback_reason.clone(),
            },
        );
        let near_mesh = resolved.near_mesh;
        let mid_mesh = resolved.mid_mesh;
        let far_mesh = resolved.far_mesh;
        let material_ptrs = read_static_mesh_materials(mem, mesh_ptr);
        for &mat_ptr in &material_ptrs {
            if mat_ptr != 0 {
                self.ensure_material(mem, exe_base, mat_ptr);
            }
        }
        self.inherit_sibling_wood_pbr_channels(mem, exe_base, &material_ptrs);
        let mut uploaded_far = false;
        let mut uploaded_mid = false;
        let mut meta = build_mesh_meta(&near_mesh, None, mesh_name, material_ptrs);
        if !meta.skip_as_volume && !meta.is_water_plane {
            let near_verts = pack_vertices(&near_mesh);
            let near_bytes = mesh_gpu_vram_bytes(near_verts.len(), near_mesh.indices.len());
            if let Some(backend) = self.backend.as_mut() {
                let budget = global_nanite_vram_budget();
                let near_allowed = !used_nanite || budget.try_reserve(near_bytes);
                if near_allowed {
                    if backend.upload_mesh(mesh_ptr, &near_verts, &near_mesh.indices) {
                        if let Some(mid) = &mid_mesh {
                            let mid_verts = pack_vertices(mid);
                            let mid_bytes = mesh_gpu_vram_bytes(mid_verts.len(), mid.indices.len());
                            let mid_allowed = !used_nanite || budget.try_reserve(mid_bytes);
                            if mid_allowed {
                                if backend.upload_mesh(mesh_ptr | MID_LOD_KEY_BIT, &mid_verts, &mid.indices) {
                                    uploaded_mid = true;
                                } else if used_nanite {
                                    budget.release(mid_bytes);
                                }
                            }
                        }
                        if let Some(far) = &far_mesh {
                            let far_verts = pack_vertices(far);
                            let far_bytes = mesh_gpu_vram_bytes(far_verts.len(), far.indices.len());
                            let far_allowed = !used_nanite || (budget.allow_far_lod() && budget.try_reserve(far_bytes));
                            if far_allowed {
                                if backend.upload_mesh(mesh_ptr | FAR_LOD_KEY_BIT, &far_verts, &far.indices) {
                                    uploaded_far = true;
                                } else if used_nanite {
                                    budget.release(far_bytes);
                                }
                            }
                        }
                    } else if used_nanite {
                        budget.release(near_bytes);
                    }
                }
            }
        }
        if uploaded_mid {
            meta.mid_sections = mid_mesh.map(|m| m.sections);
        }
        if uploaded_far {
            meta.far_sections = far_mesh.map(|m| m.sections);
        }
        self.static_meshes.insert(mesh_ptr, Some(meta));
    }

    pub(super) fn ensure_skeletal_mesh(&mut self, mem: &RawProcessMemory, exe_base: u64, mesh_ptr: u64) {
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
        if let Some(backend) = self.backend.as_mut() {
            backend.upload_skinned_mesh(mesh_ptr | SKELETAL_KEY_BIT, &skinned_verts, &skel.triangles.indices);
        }
        let ln = meta.mesh_name.to_ascii_lowercase();
        let is_fpv_arms = ln.contains("fpv") || ln.contains("arms") || ln.contains("1p") || ln.contains("hands");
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

    pub(super) fn ensure_landscape_tile(&mut self, mem: &RawProcessMemory, exe_base: u64, tile: &LandscapeTilePod) {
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
        let near_tangents = compute_mikkt_tangents(&lmesh.positions, &lmesh.normals, &lmesh.uvs, &lmesh.indices);
        let verts: Vec<LiveVertex> = lmesh
            .positions
            .iter()
            .zip(&lmesh.normals)
            .zip(&lmesh.uvs)
            .zip(&near_tangents)
            .map(|(((&pos, &normal), &uv), &tangent)| LiveVertex {
                pos,
                normal,
                uv,
                tangent,
            })
            .collect();
        let mut has_far_mesh = false;
        if let Some(backend) = self.backend.as_mut() {
            backend.upload_mesh(tile.component_ptr | LANDSCAPE_KEY_BIT, &verts, &lmesh.indices);
            if tile._pad0 == 1 {
                if let Some(far_lmesh) = read_chaos_heightfield_mesh_step(mem, tile, 8) {
                    let far_tangents = compute_mikkt_tangents(
                        &far_lmesh.positions,
                        &far_lmesh.normals,
                        &far_lmesh.uvs,
                        &far_lmesh.indices,
                    );
                    let far_verts: Vec<LiveVertex> = far_lmesh
                        .positions
                        .iter()
                        .zip(&far_lmesh.normals)
                        .zip(&far_lmesh.uvs)
                        .zip(&far_tangents)
                        .map(|(((&pos, &normal), &uv), &tangent)| LiveVertex {
                            pos,
                            normal,
                            uv,
                            tangent,
                        })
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
        || lower.contains("watermesh")
        // Stage 3.1: ASA ocean surface assets named e.g. `SM_Ocean` / `OceanSurface`
        // match none of the substrings above; recognize a huge, near-flat ocean-named
        // sheet geometrically so `static_index.water_plane_z` finds the true ocean
        // (`-14460.2 cm`) instead of falling back to the `-5000.0 cm` zone plane.
        || (lower.contains("ocean")
            && lower.contains("surface")
            && extent[0] > 100_000.0
            && extent[1] > 100_000.0
            && extent[2] < 1_000.0)
        || (lower.contains("ocean")
            && extent[0] > 100_000.0
            && extent[1] > 100_000.0
            && extent[2] < 100.0);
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
    let has_tangents = mesh_has_valid_tangents(mesh);
    CachedMeshMeta {
        center,
        extent,
        radius,
        near_sections: mesh.sections.clone(),
        mid_sections: None,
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
        has_tangents,
    }
}

/// Returns `true` when `mesh` carries a complete, finite, non-zero per-vertex tangent stream
/// (`dot(T.xyz, T.xyz) > 0.25`) ready for `LiveVertex` / `LiveSkinnedVertex` GPU TBN upload.
#[inline]
pub(super) fn mesh_has_valid_tangents(mesh: &MeshTriangles) -> bool {
    !mesh.positions.is_empty()
        && mesh.tangents.len() == mesh.positions.len()
        && mesh.tangents.iter().all(|t| {
            let len_sq = t[0] * t[0] + t[1] * t[1] + t[2] * t[2];
            len_sq.is_finite() && len_sq > 0.25 && t[3].is_finite()
        })
}

fn resolve_mesh_tangents(mesh: &MeshTriangles) -> std::borrow::Cow<'_, [[f32; 4]]> {
    if mesh_has_valid_tangents(mesh) {
        std::borrow::Cow::Borrowed(&mesh.tangents)
    } else {
        std::borrow::Cow::Owned(compute_mikkt_tangents(
            &mesh.positions,
            &mesh.normals,
            &mesh.uvs,
            &mesh.indices,
        ))
    }
}

pub(super) fn pack_vertices(mesh: &MeshTriangles) -> Vec<LiveVertex> {
    let tangents = resolve_mesh_tangents(mesh);
    mesh.positions
        .iter()
        .zip(&mesh.normals)
        .zip(&mesh.uvs)
        .zip(tangents.iter())
        .map(|(((&pos, &normal), &uv), &tangent)| LiveVertex {
            pos,
            normal,
            uv,
            tangent,
        })
        .collect()
}
