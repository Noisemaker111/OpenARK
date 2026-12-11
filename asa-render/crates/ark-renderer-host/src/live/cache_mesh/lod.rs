//! Distance-LOD tiers, synthesis, and decimation helpers.

use super::*;

/// Minimum triangle count for accepting a coarser Nanite or UE far LOD so distant silhouettes
/// never collapse into PS2 blobs.
pub(crate) const MIN_CLEAN_FAR_LOD_TRIS: usize = 64;

/// Minimum triangle count on non-hero/non-foliage/non-rock classic meshes before spatial
/// vertex-clustering decimation is even considered.
pub(crate) const DESTRUCTIVE_DECIMATE_MIN_TRIS: usize = 20_000;

/// Minimum near triangle count (`> 1,500`) for deterministic distance-LOD tiers to engage.
/// Small props keep their single near LOD (or the legacy `> 95 m` far LOD) because their
/// absolute GPU cost is negligible and extra uploads would only churn VRAM.
pub(crate) const HIGH_TRI_LOD_MIN_TRIS: usize = 1_500;
/// Distance (`55 m`) where high-tri meshes switch near -> mid (`~20%` tris) sections.
/// Stage 3C.3: raised from `25 m` — at `25 m` the mid cut turned close left-cliff
/// sandstone (`UltimateRock_06` at ~25–45 m) into blocky cubes in the proof frame.
pub(crate) const MID_LOD_DIST_CM: f32 = 5_500.0;
pub(crate) const MID_LOD_DIST_SQ: f32 = MID_LOD_DIST_CM * MID_LOD_DIST_CM;
/// Distance (`120 m`) where high-tri meshes with both tiers switch mid -> far (`~4%` tris).
/// Stage 3C.3: raised from `65 m` in step with the mid threshold above.
pub(crate) const FAR_LOD_DIST_CM: f32 = 12_000.0;
pub(crate) const FAR_LOD_DIST_SQ: f32 = FAR_LOD_DIST_CM * FAR_LOD_DIST_CM;

/// Deterministic distance-LOD tier for one instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LodTier {
    Near,
    Mid,
    Far,
}

/// Selects the LOD tier for an instance at `dist_sq` (cm^2, camera-relative).
/// High-tri (`> 1,500`) meshes: near `< 55 m`, mid `55..120 m` (when a mid tier exists),
/// far `> 120 m` (only when BOTH tiers exist). Far-only high-tri meshes (authored UE
/// `2k–7k` `far_mesh`, no mid tier — e.g. `BigPalm_SM`/`Kapok_SM`) switch near -> far at
/// `55 m` instead of `95 m` (Stage U4.1): `0..55 m` keeps 100% full near detail while
/// distant foliage stops rasterizing the full `16k` near mesh. Low-tri meshes keep
/// legacy behaviour: far only at `> 95 m`.
#[inline]
pub(crate) fn lod_tier_for_dist_sq(dist_sq: f32, near_tris: usize, has_mid: bool, has_far: bool) -> LodTier {
    if !dist_sq.is_finite() {
        return LodTier::Near;
    }
    if near_tris > HIGH_TRI_LOD_MIN_TRIS {
        if has_far && has_mid && dist_sq >= FAR_LOD_DIST_SQ {
            return LodTier::Far;
        }
        if has_mid && dist_sq >= MID_LOD_DIST_SQ {
            return LodTier::Mid;
        }
        if has_far && dist_sq >= MID_LOD_DIST_SQ {
            // Far-only high-tri meshes switch at 55 m (Stage U4.1); mid-tier meshes
            // already returned `Mid` above, so this only fires when `has_mid == false`.
            return LodTier::Far;
        }
        return LodTier::Near;
    }
    if has_far && dist_sq >= NEAR_LOD_DIST_SQ {
        LodTier::Far
    } else {
        LodTier::Near
    }
}

/// Total triangle count across mesh sections.
#[inline]
pub(crate) fn section_tri_count(sections: &[MeshSection]) -> usize {
    sections.iter().map(|s| s.num_triangles as usize).sum()
}

/// Returns `true` if destructive spatial vertex-clustering decimation (`decimate_mesh_far_lod`)
/// MUST be skipped so palm crowns, trees, cliffs, boulders, and Nanite meshes never collapse
/// into PS2 blobs past 90 m.
#[inline]
pub(crate) fn should_avoid_destructive_far_lod(mesh_name: &str, used_nanite: bool, near_tris: usize) -> bool {
    if used_nanite || near_tris < DESTRUCTIVE_DECIMATE_MIN_TRIS {
        return true;
    }
    let lower = mesh_name.to_ascii_lowercase();
    is_foliage_keyword(&lower)
        || lower.contains("palm")
        || lower.contains("tree")
        || lower.contains("crown")
        || lower.contains("frond")
        || lower.contains("trunk")
        || lower.contains("bark")
        || lower.contains("cliff")
        || lower.contains("rock")
        || lower.contains("boulder")
        || lower.contains("stone")
        || lower.contains("crag")
}

/// Deterministic section-safe spatial vertex-clustering decimation at a fixed grid
/// resolution (Stage 3B distance LODs). The representative vertex of each cell is its
/// FIRST source vertex (an actual surface vertex), so silhouettes and UVs stay anchored
/// to real geometry instead of shrinking toward cell centroids. Vertices are never merged
/// across material sections. Returns `None` when the grid does not reduce the mesh.
pub(crate) fn decimate_mesh_grid(src: &MeshTriangles, grid: f32) -> Option<MeshTriangles> {
    let src_tris = src.indices.len() / 3;
    if src_tris < 220 || src.positions.len() < 64 || !grid.is_finite() || grid <= 0.0 {
        return None;
    }
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for p in &src.positions {
        for k in 0..3 {
            min[k] = min[k].min(p[k]);
            max[k] = max[k].max(p[k]);
        }
    }
    let span: [f32; 3] = std::array::from_fn(|k| (max[k] - min[k]).max(1e-3));
    let max_span = span[0].max(span[1]).max(span[2]);
    let inv_cell = grid / max_span;

    let mut vert_sec = vec![0u16; src.positions.len()];
    for (si, sec) in src.sections.iter().enumerate() {
        let first = sec.first_index as usize;
        let end = first
            .saturating_add(sec.num_triangles as usize * 3)
            .min(src.indices.len());
        let tag = (si as u16).min(u16::MAX - 1);
        for &idx in &src.indices[first..end] {
            if let Some(slot) = vert_sec.get_mut(idx as usize) {
                *slot = tag;
            }
        }
    }

    let mut cell_to_vid: std::collections::BTreeMap<(u16, u32, u32, u32), u32> = std::collections::BTreeMap::new();
    let mut vert_remap = vec![0u32; src.positions.len()];
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut normals: Vec<[f32; 3]> = Vec::new();
    let mut uvs: Vec<[f32; 2]> = Vec::new();

    for (vi, &p) in src.positions.iter().enumerate() {
        let gx = ((p[0] - min[0]) * inv_cell).clamp(0.0, grid) as u32;
        let gy = ((p[1] - min[1]) * inv_cell).clamp(0.0, grid) as u32;
        let gz = ((p[2] - min[2]) * inv_cell).clamp(0.0, grid) as u32;
        let key = (vert_sec[vi], gx, gy, gz);
        let id = match cell_to_vid.get(&key) {
            Some(&id) => id,
            None => {
                let id = positions.len() as u32;
                cell_to_vid.insert(key, id);
                positions.push(p);
                normals.push(src.normals.get(vi).copied().unwrap_or([0.0, 0.0, 1.0]));
                uvs.push(src.uvs.get(vi).copied().unwrap_or([0.0, 0.0]));
                id
            }
        };
        vert_remap[vi] = id;
    }

    let mut indices: Vec<u32> = Vec::new();
    let mut sections: Vec<MeshSection> = Vec::new();
    for sec in &src.sections {
        let first_src = sec.first_index as usize;
        let end_src = first_src
            .saturating_add(sec.num_triangles as usize * 3)
            .min(src.indices.len());
        let new_first = indices.len() as u32;
        let mut seen: std::collections::BTreeSet<(u32, u32, u32)> = std::collections::BTreeSet::new();
        for tri in src.indices[first_src..end_src].chunks_exact(3) {
            let a = vert_remap[tri[0] as usize];
            let b = vert_remap[tri[1] as usize];
            let c = vert_remap[tri[2] as usize];
            if a == b || b == c || a == c {
                continue;
            }
            let key = if a < b && a < c {
                (a, b, c)
            } else if b < c {
                (b, c, a)
            } else {
                (c, a, b)
            };
            if seen.insert(key) {
                indices.push(a);
                indices.push(b);
                indices.push(c);
            }
        }
        let emitted = (indices.len() as u32 - new_first) / 3;
        if emitted > 0 {
            sections.push(MeshSection {
                material_index: sec.material_index,
                first_index: new_first,
                num_triangles: emitted,
            });
        }
    }

    let tris = indices.len() / 3;
    if tris == 0 || tris >= src_tris {
        return None;
    }
    let tangents = compute_mikkt_tangents(&positions, &normals, &uvs, &indices);
    Some(MeshTriangles {
        positions,
        normals,
        tangents,
        uvs,
        indices,
        sections,
        render_data_ptr: src.render_data_ptr,
        lod_index: src.lod_index.saturating_add(1),
    })
}

/// Walks a descending grid ladder (finest first) and returns the FIRST decimation whose
/// triangle count is `<= max_ratio` of the source — i.e. the crispest tier that meets the
/// ratio budget, deterministically, regardless of source density.
pub(crate) fn decimate_to_ratio(src: &MeshTriangles, max_ratio: f32) -> Option<MeshTriangles> {
    let src_tris = src.indices.len() / 3;
    if src_tris == 0 {
        return None;
    }
    const GRIDS: &[f32] = &[
        28.0, 24.0, 20.0, 17.0, 14.0, 12.0, 10.0, 8.5, 7.0, 6.0, 5.0, 4.0, 3.2, 2.5,
    ];
    for &grid in GRIDS {
        if let Some(cand) = decimate_mesh_grid(src, grid) {
            let tris = cand.indices.len() / 3;
            if tris > 0 && (tris as f32) <= (src_tris as f32) * max_ratio {
                return Some(cand);
            }
        }
    }
    None
}

/// Builds deterministic `(mid, far)` distance-LOD tiers for high-tri (`> 1,500`) meshes
/// (Stage 3B: rocks drew all ~15,374 tris at every distance because
/// [`should_avoid_destructive_far_lod`] vetoed decimation for rock names and UE/Nanite
/// far cuts were filtered out or never uploaded, leaving `has_far_lod == false`).
/// An existing far cut at `<= 8%` of near tris is kept as far; at `8..=40%` it becomes
/// the mid tier; otherwise mid (`<= 25%`) and far (`<= 8%`) are synthesized by adaptive
/// vertex clustering. Thin foliage/fronds/trunks are never synthesized (clustering
/// destroys them); closed solid props (rocks, boulders, cliffs, generic high-tri meshes)
/// are silhouette-safe at `>= 25 m`.
pub(crate) fn synthesize_distance_lods(
    mesh_name: &str,
    near: &MeshTriangles,
    far: Option<MeshTriangles>,
) -> (Option<MeshTriangles>, Option<MeshTriangles>) {
    let near_tris = near.indices.len() / 3;
    if near_tris <= HIGH_TRI_LOD_MIN_TRIS {
        return (None, far);
    }
    let lower = mesh_name.to_ascii_lowercase();
    let thin_foliage = is_foliage_keyword(&lower)
        || lower.contains("palm")
        || lower.contains("frond")
        || lower.contains("crown")
        || lower.contains("trunk")
        || lower.contains("bark")
        || lower.contains("branch")
        || lower.contains("leaf")
        || lower.contains("leaves");
    if thin_foliage {
        return (None, far);
    }

    let (mut mid, mut far_out): (Option<MeshTriangles>, Option<MeshTriangles>) = (None, None);
    if let Some(f) = far {
        let ft = f.indices.len() / 3;
        let ratio = ft as f32 / near_tris.max(1) as f32;
        if ft > 0 && ratio <= 0.08 {
            far_out = Some(f);
        } else if ft > 0 && ratio <= 0.40 {
            mid = Some(f);
        }
        // Denser existing cuts (> 40%) are dropped as tiers: synthesized tiers are
        // strictly smaller and the near LOD remains authoritative below 55 m.
    }
    if mid.is_none() {
        mid = decimate_to_ratio(near, 0.25);
    }
    if far_out.is_none() {
        far_out = decimate_to_ratio(near, 0.08).or_else(|| mid.as_ref().and_then(|m| decimate_to_ratio(m, 0.35)));
    }
    if let (Some(m), Some(f)) = (&mid, &far_out) {
        let mt = m.indices.len() / 3;
        let ft = f.indices.len() / 3;
        if ft >= mt {
            far_out = decimate_to_ratio(m, 0.35);
        }
    }
    (mid, far_out)
}
