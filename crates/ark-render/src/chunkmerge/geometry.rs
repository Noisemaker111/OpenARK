//! Pure 3D vertex/normal/tangent/index merging and 32m chunk-relative transform math.
use super::*;

// Math helpers (verified against ShooterGame.exe `FPackedNormal(FVector)` @ 02bdd730)
// ---------------------------------------------------------------------------
#[inline]
pub(super) fn unpack_normal(p: [u8; 4]) -> [f32; 3] {
    const INV: f32 = 1.0 / 127.5;
    [
        p[0] as f32 * INV - 1.0,
        p[1] as f32 * INV - 1.0,
        p[2] as f32 * INV - 1.0,
    ]
}

#[inline]
pub(super) fn pack_normal(v: [f32; 3], w: u8) -> [u8; 4] {
    let enc = |c: f32| -> u8 {
        let i = ((c + 1.0) * 127.5) as i32;
        i.clamp(0, 255) as u8
    };
    [enc(v[0]), enc(v[1]), enc(v[2]), w]
}

#[inline]
pub(super) fn rotate_vec_by_quat(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let (qx, qy, qz, qw) = (q[0], q[1], q[2], q[3]);
    let tx = 2.0 * (qy * v[2] - qz * v[1]);
    let ty = 2.0 * (qz * v[0] - qx * v[2]);
    let tz = 2.0 * (qx * v[1] - qy * v[0]);
    [
        v[0] + qw * tx + (qy * tz - qz * ty),
        v[1] + qw * ty + (qz * tx - qx * tz),
        v[2] + qw * tz + (qx * ty - qy * tx),
    ]
}

#[inline]
pub(super) fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let len_sq = v[0] * v[0] + v[1] * v[1] + v[2] * v[2];
    if len_sq > 1e-12 {
        let inv = len_sq.sqrt().recip();
        [v[0] * inv, v[1] * inv, v[2] * inv]
    } else {
        [0.0, 0.0, 1.0]
    }
}

#[inline]
pub(super) fn transform_point_rel(xf: &Transform, p: [f32; 3], chunk_origin: [f32; 3]) -> [f32; 3] {
    let scaled = [p[0] * xf.scale[0], p[1] * xf.scale[1], p[2] * xf.scale[2]];
    let rot = rotate_vec_by_quat(xf.rot, scaled);
    [
        rot[0] + (xf.trans[0] - chunk_origin[0]),
        rot[1] + (xf.trans[1] - chunk_origin[1]),
        rot[2] + (xf.trans[2] - chunk_origin[2]),
    ]
}

#[inline]
pub(super) fn transform_tangent_x(xf: &Transform, p: [u8; 4]) -> [u8; 4] {
    let v = unpack_normal(p);
    let scaled = [v[0] * xf.scale[0], v[1] * xf.scale[1], v[2] * xf.scale[2]];
    let rot = normalize3(rotate_vec_by_quat(xf.rot, scaled));
    pack_normal(rot, p[3])
}

#[inline]
pub(super) fn transform_tangent_z(xf: &Transform, p: [u8; 4], flipped: bool) -> [u8; 4] {
    let v = unpack_normal(p);
    let inv_s = |s: f32| if s.abs() > 1e-6 { 1.0 / s } else { 1.0 };
    let scaled = [v[0] * inv_s(xf.scale[0]), v[1] * inv_s(xf.scale[1]), v[2] * inv_s(xf.scale[2])];
    let rot = normalize3(rotate_vec_by_quat(xf.rot, scaled));
    let w = if flipped { 255u8.wrapping_sub(p[3]) } else { p[3] };
    pack_normal(rot, w)
}

#[inline]
pub(super) fn chunk_coords(trans: [f32; 3]) -> (i32, i32, i32) {
    (
        (trans[0] / CHUNK_SIZE_UU).floor() as i32,
        (trans[1] / CHUNK_SIZE_UU).floor() as i32,
        (trans[2] / CHUNK_SIZE_UU).floor() as i32,
    )
}

#[inline]
pub(super) fn chunk_origin(cx: i32, cy: i32, cz: i32) -> [f32; 3] {
    [cx as f32 * CHUNK_SIZE_UU, cy as f32 * CHUNK_SIZE_UU, cz as f32 * CHUNK_SIZE_UU]
}

pub(super) struct MergedChunkData {
    pub(super) positions: Vec<[f32; 3]>,
    pub(super) tangents_x: Vec<[u8; 4]>,
    pub(super) tangents_z: Vec<[u8; 4]>,
    pub(super) num_uvs: u32,
    pub(super) full_precision_uvs: bool,
    pub(super) uvs: Vec<u8>,
    pub(super) colors: Option<Vec<[u8; 4]>>,
    pub(super) indices: Vec<u32>,
    pub(super) sections: Vec<FStaticMeshSection>,
    pub(super) materials: Vec<usize>,
    pub(super) bounds: FBoxSphereBounds,
    pub(super) included_comps: Vec<usize>,
}

/// Pure-Rust geometry merge: combines all member meshes into one chunk-local mesh with
/// triangles grouped by `(UMaterialInterface*, bCastShadow)` so each material is 1 draw.
pub(super) fn merge_chunk_geometry(
    origin: [f32; 3],
    full_uvs: bool,
    items: &[(&MemberEntry, &CachedLod0)],
) -> Option<MergedChunkData> {
    if items.is_empty() {
        return None;
    }
    let mut max_uvs = 1u32;
    let mut any_colors = false;
    let mut total_verts = 0usize;
    let mut kept_count = 0usize;

    for &(_, lod) in items {
        if total_verts + lod.positions.len() > MAX_CHUNK_VERTS {
            break;
        }
        total_verts += lod.positions.len();
        max_uvs = max_uvs.max(lod.num_uvs.clamp(1, 4));
        any_colors |= lod.colors.is_some();
        kept_count += 1;
    }
    if total_verts == 0 || kept_count == 0 {
        return None;
    }

    let uv_elem_bytes = if full_uvs { 8usize } else { 4usize };
    let dst_uv_stride = uv_elem_bytes * max_uvs as usize;

    let mut positions = Vec::with_capacity(total_verts);
    let mut tangents_x = Vec::with_capacity(total_verts);
    let mut tangents_z = Vec::with_capacity(total_verts);
    let mut uvs = vec![0u8; total_verts * dst_uv_stride];
    let mut colors = if any_colors { Some(Vec::with_capacity(total_verts)) } else { None };

    // Group triangles by (material_ptr, cast_shadow) so each unique material becomes 1 section.
    let mut buckets: HashMap<(usize, bool), Vec<u32>> = HashMap::new();
    let mut bucket_order: Vec<(usize, bool)> = Vec::new();
    let mut included_comps = Vec::with_capacity(kept_count);

    let mut min_p = [f32::INFINITY; 3];
    let mut max_p = [f32::NEG_INFINITY; 3];

    for &(member, lod) in &items[..kept_count] {
        let base_vert = positions.len() as u32;
        let xf = &member.transform;
        let det = xf.scale[0] * xf.scale[1] * xf.scale[2];
        let flipped = det < 0.0;

        for (vi, &p) in lod.positions.iter().enumerate() {
            let wp = transform_point_rel(xf, p, origin);
            for a in 0..3 {
                if wp[a] < min_p[a] {
                    min_p[a] = wp[a];
                }
                if wp[a] > max_p[a] {
                    max_p[a] = wp[a];
                }
            }
            positions.push(wp);
            tangents_x.push(transform_tangent_x(xf, lod.tangents_x[vi]));
            tangents_z.push(transform_tangent_z(xf, lod.tangents_z[vi], flipped));

            let dst_off = (base_vert as usize + vi) * dst_uv_stride;
            let src_off = vi * lod.uv_bytes_per_vert;
            let copy_len = lod.uv_bytes_per_vert.min(dst_uv_stride);
            uvs[dst_off..dst_off + copy_len].copy_from_slice(&lod.uvs[src_off..src_off + copy_len]);
        }

        if let Some(ref mut cols) = colors {
            if let Some(ref src_cols) = lod.colors {
                cols.extend_from_slice(src_cols);
            } else {
                cols.resize(cols.len() + lod.positions.len(), [255, 255, 255, 255]);
            }
        }

        for (si, sec) in lod.sections.iter().enumerate() {
            let mat_ptr = member.materials.get(si).copied().unwrap_or(0);
            if mat_ptr == 0 || sec.num_triangles == 0 {
                continue;
            }
            let start = sec.first_index as usize;
            let count = (sec.num_triangles as usize) * 3;
            if start + count > lod.indices.len() {
                continue;
            }
            let key = (mat_ptr, sec.cast_shadow);
            let list = buckets.entry(key).or_insert_with(|| {
                bucket_order.push(key);
                Vec::with_capacity(count)
            });
            if !flipped {
                for &idx in &lod.indices[start..start + count] {
                    list.push(base_vert + idx);
                }
            } else {
                for tri in lod.indices[start..start + count].chunks_exact(3) {
                    list.push(base_vert + tri[0]);
                    list.push(base_vert + tri[2]);
                    list.push(base_vert + tri[1]);
                }
            }
        }
        included_comps.push(member.comp);
    }

    if bucket_order.is_empty() {
        return None;
    }

    let total_indices: usize = buckets.values().map(|v| v.len()).sum();
    let mut indices = Vec::with_capacity(total_indices);
    let mut sections = Vec::with_capacity(bucket_order.len());
    let mut materials = Vec::with_capacity(bucket_order.len());

    for key in bucket_order.into_iter() {
        let list = buckets.remove(&key).unwrap();
        if list.is_empty() {
            continue;
        }
        let mat_idx = materials.len() as i32;
        let first_index = indices.len() as u32;
        let mut min_v = u32::MAX;
        let mut max_v = 0u32;
        for &i in &list {
            if i < min_v {
                min_v = i;
            }
            if i > max_v {
                max_v = i;
            }
        }
        let num_tris = (list.len() / 3) as u32;
        indices.extend_from_slice(&list);
        materials.push(key.0);
        sections.push(FStaticMeshSection {
            material_index: mat_idx,
            first_index,
            num_triangles: num_tris,
            min_vertex_index: min_v,
            max_vertex_index: max_v,
            enable_collision: 0,
            cast_shadow: if key.1 { 1 } else { 0 },
            _pad: [0, 0],
        });
    }

    if sections.is_empty() || indices.is_empty() {
        return None;
    }

    let b_origin = [
        0.5 * (min_p[0] + max_p[0]),
        0.5 * (min_p[1] + max_p[1]),
        0.5 * (min_p[2] + max_p[2]),
    ];
    let b_extent = [
        (0.5 * (max_p[0] - min_p[0])).max(1.0),
        (0.5 * (max_p[1] - min_p[1])).max(1.0),
        (0.5 * (max_p[2] - min_p[2])).max(1.0),
    ];
    let b_radius = (b_extent[0] * b_extent[0] + b_extent[1] * b_extent[1] + b_extent[2] * b_extent[2]).sqrt();

    Some(MergedChunkData {
        positions,
        tangents_x,
        tangents_z,
        num_uvs: max_uvs,
        full_precision_uvs: full_uvs,
        uvs,
        colors,
        indices,
        sections,
        materials,
        bounds: FBoxSphereBounds {
            origin: b_origin,
            box_extent: b_extent,
            sphere_radius: b_radius,
        },
        included_comps,
    })
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_normal_roundtrip_matches_ue45() {
        assert_eq!(pack_normal([0.0, 0.0, 1.0], 255), [127, 127, 255, 255]);
        assert_eq!(pack_normal([-1.0, 1.0, 0.0], 128), [0, 255, 127, 128]);
        let u = unpack_normal([128, 128, 255, 255]);
        assert!((u[0]).abs() < 0.01 && (u[1]).abs() < 0.01 && (u[2] - 1.0).abs() < 0.01);
    }

    #[test]
    fn transform_rotates_90deg_z_and_keeps_chunk_relative_precision() {
        // 90 deg rotation around +Z: q = (0, 0, sin(45°), cos(45°))
        let s = core::f32::consts::FRAC_1_SQRT_2;
        let xf = Transform {
            rot: [0.0, 0.0, s, s],
            trans: [320_100.0, -320_200.0, 50.0],
            scale: [2.0, 1.0, 1.0],
        };
        let (cx, cy, cz) = chunk_coords(xf.trans);
        assert_eq!((cx, cy, cz), (100, -101, 0));
        let orig = chunk_origin(cx, cy, cz);
        let p = transform_point_rel(&xf, [10.0, 0.0, 5.0], orig);
        // Scale -> (20, 0, 5), rot90Z -> (0, 20, 5), + (100, 3000, 50) = (100, 3020, 55)
        assert!((p[0] - 100.0).abs() < 1e-3);
        assert!((p[1] - 3020.0).abs() < 1e-3);
        assert!((p[2] - 55.0).abs() < 1e-3);

        // Normal (1, 0, 0) scaled by inv(2,1,1) -> (0.5, 0, 0) -> rot90Z -> (0, 1, 0)
        let n = transform_tangent_z(&xf, pack_normal([1.0, 0.0, 0.0], 255), false);
        let nu = unpack_normal(n);
        assert!(nu[0].abs() < 0.02 && (nu[1] - 1.0).abs() < 0.02 && nu[2].abs() < 0.02);
        assert_eq!(n[3], 255);
    }

    #[test]
    fn merge_groups_materials_and_flips_negative_scale_winding() {
        let lod = CachedLod0 {
            positions: vec![[0.0, 0.0, 0.0], [100.0, 0.0, 0.0], [0.0, 100.0, 0.0]],
            tangents_x: vec![pack_normal([1.0, 0.0, 0.0], 128); 3],
            tangents_z: vec![pack_normal([0.0, 0.0, 1.0], 255); 3],
            num_uvs: 1,
            full_precision_uvs: false,
            uv_bytes_per_vert: 4,
            uvs: vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12],
            colors: None,
            indices: vec![0, 1, 2],
            sections: vec![CachedSection {
                material_index: 0,
                first_index: 0,
                num_triangles: 1,
                cast_shadow: true,
            }],
            approx_bytes: 128,
        };
        let key = ChunkKey { world: 1, cx: 0, cy: 0, cz: 0, cast_shadow: true, full_uvs: false };
        let m1 = MemberEntry {
            comp: 100,
            static_mesh: 1,
            transform: Transform { rot: [0.0, 0.0, 0.0, 1.0], trans: [0.0, 0.0, 0.0], scale: [1.0, 1.0, 1.0] },
            materials: vec![0xA000],
            chunk_key: key,
            hidden_in_chunk: false,
        };
        let m2 = MemberEntry {
            comp: 101,
            static_mesh: 1,
            transform: Transform { rot: [0.0, 0.0, 0.0, 1.0], trans: [300.0, 0.0, 0.0], scale: [-1.0, 1.0, 1.0] },
            materials: vec![0xA000],
            chunk_key: key,
            hidden_in_chunk: false,
        };
        let m3 = MemberEntry {
            comp: 102,
            static_mesh: 1,
            transform: Transform { rot: [0.0, 0.0, 0.0, 1.0], trans: [600.0, 0.0, 0.0], scale: [1.0, 1.0, 1.0] },
            materials: vec![0xB000],
            chunk_key: key,
            hidden_in_chunk: false,
        };

        let merged = merge_chunk_geometry([0.0, 0.0, 0.0], false, &[(&m1, &lod), (&m2, &lod), (&m3, &lod)]).unwrap();
        // 3 structures with 2 unique materials -> 2 sections (1 draw per material!)
        assert_eq!(merged.sections.len(), 2);
        assert_eq!(merged.materials, vec![0xA000, 0xB000]);
        assert_eq!(merged.sections[0].num_triangles, 2);
        assert_eq!(merged.sections[1].num_triangles, 1);
        // m2 has negative scale -> triangle (3, 4, 5) must be wound (3, 5, 4) and TangentZ.w flipped 255 -> 0
        assert_eq!(&merged.indices[0..6], &[0, 1, 2, 3, 5, 4]);
        assert_eq!(merged.tangents_z[3][3], 0);
        assert_eq!(merged.included_comps, vec![100, 101, 102]);
    }
}
