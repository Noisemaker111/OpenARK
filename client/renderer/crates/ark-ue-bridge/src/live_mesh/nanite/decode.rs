//! See `super` module documentation for the UE 5.8.3 Nanite decoder overview.

use super::super::compute_mikkt_tangents;
use super::{bitstream::*, cluster::*, format::*, hierarchy::*, ue58::*};

/// Decodes UE 5.8.3 material ranges (`MaterialEncoding < 0xFE00_0000` fast path with `len0 + 1`,
/// or slow-path table relative to `src_packed_cluster_offset`).
pub(crate) fn decode_ue58_material_ranges(
    material_encoding: u32,
    num_tris: u32,
    disk: &[u8],
    src_packed_cluster_offset: usize,
) -> Vec<NaniteMaterialRange> {
    if num_tris == 0 {
        return Vec::new();
    }
    if material_encoding < offsets::UE58_MATERIAL_TABLE_SENTINEL {
        let mat0 = material_encoding & 0x3F;
        let mat1 = (material_encoding >> 6) & 0x3F;
        let mat2 = (material_encoding >> 12) & 0x3F;
        let len0 = (((material_encoding >> 18) & 0x7F) + 1).min(num_tris);
        let len1_raw = (material_encoding >> 25) & 0x7F;
        let mut ranges = Vec::with_capacity(3);
        ranges.push(NaniteMaterialRange {
            tri_start: 0,
            tri_length: len0,
            material_slot: mat0,
        });
        let rem = num_tris.saturating_sub(len0);
        if rem > 0 {
            let len1 = if len1_raw == 0 { rem } else { len1_raw.min(rem) };
            if len1 > 0 {
                ranges.push(NaniteMaterialRange {
                    tri_start: len0,
                    tri_length: len1,
                    material_slot: mat1,
                });
            }
            let used = len0.saturating_add(len1);
            if used < num_tris {
                ranges.push(NaniteMaterialRange {
                    tri_start: used,
                    tri_length: num_tris - used,
                    material_slot: mat2,
                });
            }
        }
        ranges
    } else {
        let dword_offset = (material_encoding & 0x0007_FFFF) as usize;
        let table_len = (((material_encoding >> 19) & 0x3F) as usize) + 1;
        let byte_offset = src_packed_cluster_offset.saturating_add(dword_offset.saturating_mul(4));
        let mut ranges = Vec::with_capacity(table_len);
        if byte_offset.saturating_add(table_len.saturating_mul(4)) <= disk.len() {
            for i in 0..table_len {
                let entry = rd_u32(disk, byte_offset + i * 4).unwrap_or(0);
                let tri_start = entry & 0xFF;
                let tri_length = (entry >> 8) & 0xFF;
                let material_slot = (entry >> 16) & 0x3F;
                // Clamp (don't drop) entries that overrun the cluster so no triangles vanish.
                if tri_length > 0 && tri_start < num_tris {
                    ranges.push(NaniteMaterialRange {
                        tri_start,
                        tri_length: tri_length.min(num_tris - tri_start),
                        material_slot,
                    });
                }
            }
        }
        if ranges.is_empty() {
            ranges.push(NaniteMaterialRange {
                tri_start: 0,
                tri_length: num_tris,
                material_slot: 0,
            });
        }
        ranges
    }
}

/// Decodes all clusters of a live UE 5.8.3 disk page (pass 1: non-ref vertices + strip indices;
/// pass 2: same-page & optional parent-page vertex refs), returning one `Option<DecodedNaniteCluster>`
/// per cluster index in `0..num_clusters`.
pub(crate) fn decode_ue58_page_all_clusters(
    disk: &[u8],
    page_hdr: &Ue58PageDiskHeader,
    disk_headers: &[Ue58ClusterDiskHeader],
    packed_clusters: &[PackedClusterHeader],
    extras: &[Ue58ClusterExtras],
    parent_resolver: Option<
        &dyn Fn(u32, usize, usize) -> Option<([f32; 3], [f32; 3], [f32; 4], [f32; 2], Option<[f32; 2]>)>,
    >,
) -> Vec<Option<DecodedNaniteCluster>> {
    let n = packed_clusters.len();
    let src_packed_cluster_offset = offsets::UE58_PAGE_DISK_HEADER_SIZE + n * offsets::UE58_CLUSTER_DISK_HEADER_SIZE;
    let strip_off = page_hdr.strip_bitmask_offset as usize;
    let vref_bm_off = page_hdr.vertex_ref_bitmask_offset as usize;
    let page_vrefs = page_hdr.num_vertex_refs as usize;

    let mut decoded: Vec<Option<DecodedNaniteCluster>> = Vec::with_capacity(n);

    // Pass 1: decode non-ref vertices, attributes, strip indices, and material ranges.
    for c in 0..n {
        let dh = &disk_headers[c];
        let hdr = &packed_clusters[c];
        let ex = &extras[c];
        let num_verts = hdr.num_verts as usize;
        let num_tris = hdr.num_tris as usize;
        // UE 5.8.3 non-triangle clusters (ASA foliage: palm fronds, kapok canopy, seaweed)
        // carry `NumTris == 0` and `NumVerts` legitimately exceeds
        // `NANITE_MAX_CLUSTER_VERTICES` (256; the vertex-ref bitmask only covers the first
        // 256 verts, `min(NumVerts, 256)` in transcode's `BuildRefTable`). The old gate
        // rejected every such cluster (`None`), and because foliage root pages contain
        // *only* non-triangle clusters, whole meshes (BigPalm_SM, Kapok_SM,
        // UmbrellaTree_SM, ...) collapsed to `Lod0Fallback`. Per CUE4Parse `FCluster`
        // (UE 5.8) these split into *curve* clusters (`NumCurves > 0`, vertices are curve
        // control points) and *voxel* clusters (`NumTris == 0 && NumCurves == 0`, UE 5.5+
        // Nanite foliage: vertices are occupied `4x4x4` brick cells, `PosBits == 0` — the
        // BigPalm/Kapok root-page shape). Both decode their attributes below and emit
        // empty indices (`merge_clusters_to_mesh` skips index-less clusters), so they
        // never poison triangle siblings in the page. Voxel/curve *tessellation* (UE
        // vertex-shader ribbon/quad generation) is not yet verified against
        // `NaniteDataDecode.ush`, so it stays fail-closed: no fabricated geometry, and a
        // voxel cluster whose brick blob is out of bounds is skipped outright below.
        // Triangle clusters keep the strict 256-vert / 128-tri bounds.
        let kind = ue58_cluster_kind(hdr.num_tris, ex.num_curves);
        let non_triangle = kind != Ue58ClusterKind::Triangle;
        if kind == Ue58ClusterKind::Voxel && ex.brick_data_num > 0 {
            let bricks = parse_ue58_bricks(disk, src_packed_cluster_offset, ex.brick_data_offset, ex.brick_data_num);
            if bricks.len() != ex.brick_data_num as usize {
                decoded.push(None);
                continue;
            }
        }
        if num_verts == 0
            || num_verts > offsets::NANITE_MAX_CLUSTER_VERTICES * 32
            || (!non_triangle
                && (num_verts > offsets::NANITE_MAX_CLUSTER_VERTICES
                    || num_tris > offsets::NANITE_MAX_CLUSTER_TRIANGLES))
        {
            decoded.push(None);
            continue;
        }
        let num_vrefs = (dh.num_vertex_refs as usize).min(num_verts);
        let num_non_ref = num_verts - num_vrefs;

        let bm_base = vref_bm_off + c * offsets::UE58_VERTEX_REF_BITMASK_STRIDE;
        if bm_base + offsets::UE58_VERTEX_REF_BITMASK_STRIDE > disk.len() {
            decoded.push(None);
            continue;
        }
        // Vertex-ref bitmask covers only the first `NANITE_MAX_CLUSTER_VERTICES` verts;
        // verts beyond that (curve-cluster control points) are treated as non-ref.
        let bitmask_verts = num_verts.min(offsets::NANITE_MAX_CLUSTER_VERTICES);
        let mut non_ref_to_v = Vec::with_capacity(num_non_ref);
        for v in 0..num_verts {
            let is_ref = v < bitmask_verts && {
                let word = rd_u32(disk, bm_base + (v >> 5) * 4).unwrap_or(0);
                ((word >> (v & 31)) & 1) != 0
            };
            if !is_ref {
                non_ref_to_v.push(v);
            }
        }
        if num_verts <= offsets::NANITE_MAX_CLUSTER_VERTICES && non_ref_to_v.len() != num_non_ref {
            decoded.push(None);
            continue;
        }

        let mut positions = vec![hdr.bounds_center; num_verts];
        let mut normals = vec![[0.0f32, 0.0, 1.0]; num_verts];
        let mut tangents = vec![[1.0f32, 0.0, 0.0, 1.0]; num_verts];
        let mut uv0 = vec![[0.0f32; 2]; num_verts];
        let mut uv1 = (hdr.num_uvs >= 2).then(|| vec![[0.0f32; 2]; num_verts]);

        let mut lmh = [
            dh.low_bytes_data_offset as usize,
            dh.mid_bytes_data_offset as usize,
            dh.high_bytes_data_offset as usize,
        ];
        let inc_lmh = |lmh: &mut [usize; 3], bpv: usize, count: usize| {
            if bpv >= 1 {
                lmh[0] = lmh[0].saturating_add(count);
            }
            if bpv >= 2 {
                lmh[1] = lmh[1].saturating_add(count);
            }
            if bpv >= 3 {
                lmh[2] = lmh[2].saturating_add(count);
            }
        };
        let byte_at = |off: usize| -> u32 { disk.get(off).copied().map(u32::from).unwrap_or(0) };

        // 1. Positions (`PrevPassPosition = (1 << PosBits) >> 1`, ZigZag + prefix sum)
        let pos_bpv = ((hdr.pos_bits[0].max(hdr.pos_bits[1]).max(hdr.pos_bits[2]) + 7) / 8) as usize;
        let mut acc_pos = [
            if hdr.pos_bits[0] > 0 && hdr.pos_bits[0] < 31 {
                (1i32 << hdr.pos_bits[0]) >> 1
            } else {
                0
            },
            if hdr.pos_bits[1] > 0 && hdr.pos_bits[1] < 31 {
                (1i32 << hdr.pos_bits[1]) >> 1
            } else {
                0
            },
            if hdr.pos_bits[2] > 0 && hdr.pos_bits[2] < 31 {
                (1i32 << hdr.pos_bits[2]) >> 1
            } else {
                0
            },
        ];
        let pos_mask = [
            if hdr.pos_bits[0] >= 31 {
                i32::MAX
            } else {
                ((1u32 << hdr.pos_bits[0]) - 1) as i32
            },
            if hdr.pos_bits[1] >= 31 {
                i32::MAX
            } else {
                ((1u32 << hdr.pos_bits[1]) - 1) as i32
            },
            if hdr.pos_bits[2] >= 31 {
                i32::MAX
            } else {
                ((1u32 << hdr.pos_bits[2]) - 1) as i32
            },
        ];
        for (idx, &v) in non_ref_to_v.iter().enumerate() {
            let mut q = [0u32; 3];
            for k in 0..3 {
                let mut packed = 0u32;
                if pos_bpv >= 1 {
                    packed |= byte_at(lmh[0] + idx * 3 + k);
                }
                if pos_bpv >= 2 {
                    packed |= byte_at(lmh[1] + idx * 3 + k) << 8;
                }
                if pos_bpv >= 3 {
                    packed |= byte_at(lmh[2] + idx * 3 + k) << 16;
                }
                acc_pos[k] = acc_pos[k].wrapping_add(zigzag_decode(packed));
                q[k] = (acc_pos[k] & pos_mask[k]) as u32;
            }
            let p = dequantize_position(hdr.pos_start, q, hdr.pos_precision);
            if p[0].is_finite() && p[1].is_finite() && p[2].is_finite() {
                positions[v] = p;
            }
        }
        inc_lmh(&mut lmh, pos_bpv, 3 * num_non_ref);

        // 2. Normals (`NormalBytesPerValue = (NormalPrecision + 7) / 8`, 2 components)
        let norm_bpv = ((hdr.normal_precision + 7) / 8) as usize;
        let norm_mask = if hdr.normal_precision > 0 && hdr.normal_precision < 31 {
            ((1u32 << hdr.normal_precision) - 1) as i32
        } else {
            0
        };
        let mut acc_nrm = [0i32; 2];
        for (idx, &v) in non_ref_to_v.iter().enumerate() {
            for k in 0..2 {
                let mut packed = 0u32;
                if norm_bpv >= 1 {
                    packed |= byte_at(lmh[0] + idx * 2 + k);
                }
                if norm_bpv >= 2 {
                    packed |= byte_at(lmh[1] + idx * 2 + k) << 8;
                }
                acc_nrm[k] = acc_nrm[k].wrapping_add(zigzag_decode(packed));
            }
            let nrm = decode_octahedral_normal(
                (acc_nrm[0] & norm_mask) as u32,
                (acc_nrm[1] & norm_mask) as u32,
                hdr.normal_precision,
            );
            normals[v] = nrm;
            tangents[v] = orthonormal_tangent(nrm);
        }
        inc_lmh(&mut lmh, norm_bpv, 2 * num_non_ref);

        // 3. Optional tangents
        if hdr.has_tangents {
            let num_tan_bits = hdr.tangent_precision + 1;
            let tan_bpv = ((num_tan_bits + 7) / 8) as usize;
            let tan_mask = if num_tan_bits < 31 {
                ((1u32 << num_tan_bits) - 1) as i32
            } else {
                i32::MAX
            };
            let mut acc_tan = 0i32;
            for (idx, &v) in non_ref_to_v.iter().enumerate() {
                let mut packed = 0u32;
                if tan_bpv >= 1 {
                    packed |= byte_at(lmh[0] + idx);
                }
                if tan_bpv >= 2 {
                    packed |= byte_at(lmh[1] + idx) << 8;
                }
                acc_tan = acc_tan.wrapping_add(zigzag_decode(packed));
                let raw = (acc_tan & tan_mask) as u32;
                let sign_neg = (raw & 1) != 0;
                let angle_q = raw >> 1;
                tangents[v] = decode_tangent_from_normal(normals[v], angle_q, hdr.tangent_precision, sign_neg);
            }
            inc_lmh(&mut lmh, tan_bpv, num_non_ref);
        }

        // 4. Optional curve radius
        if ex.has_curve_radius {
            let cr_bpv = ((ex.curve_radius_bits + 7) / 8) as usize;
            inc_lmh(&mut lmh, cr_bpv, num_non_ref);
        }

        // 5. Optional variable vertex color (`NANITE_VERTEX_COLOR_MODE_VARIABLE == 1`)
        if ex.color_mode == 1 {
            inc_lmh(&mut lmh, 1, 4 * num_non_ref);
        }

        // 6. UVs (`0..hdr.num_uvs`, 8-byte `FUVHeader` per channel at `dh.decode_info_offset`)
        let decode_info_off = dh.decode_info_offset as usize;
        for uv_i in 0..(hdr.num_uvs as usize) {
            let hdr_off = decode_info_off.saturating_add(uv_i * offsets::UE58_UV_HEADER_SIZE);
            let d0 = rd_u32(disk, hdr_off).unwrap_or(0);
            let d1 = rd_u32(disk, hdr_off + 4).unwrap_or(0);
            let bits_x = d0 & 0x1F;
            let min_x = d0 >> 5;
            let bits_y = d1 & 0x1F;
            let min_y = d1 >> 5;
            let uv_bpv = ((bits_x.max(bits_y) + 7) / 8) as usize;
            let mask_x = if bits_x >= 31 {
                i32::MAX
            } else {
                ((1u32 << bits_x) - 1) as i32
            };
            let mask_y = if bits_y >= 31 {
                i32::MAX
            } else {
                ((1u32 << bits_y) - 1) as i32
            };
            let mut acc_uv = [0i32; 2];
            for (idx, &v) in non_ref_to_v.iter().enumerate() {
                for k in 0..2 {
                    let mut packed = 0u32;
                    if uv_bpv >= 1 {
                        packed |= byte_at(lmh[0] + idx * 2 + k);
                    }
                    if uv_bpv >= 2 {
                        packed |= byte_at(lmh[1] + idx * 2 + k) << 8;
                    }
                    if uv_bpv >= 3 {
                        packed |= byte_at(lmh[2] + idx * 2 + k) << 16;
                    }
                    acc_uv[k] = acc_uv[k].wrapping_add(zigzag_decode(packed));
                }
                if uv_i == 0 || uv_i == 1 {
                    let u = decode_ue58_uv_float(
                        min_x.wrapping_add((acc_uv[0] & mask_x) as u32),
                        offsets::UE58_UV_FLOAT_MANTISSA_BITS,
                    );
                    let vv = decode_ue58_uv_float(
                        min_y.wrapping_add((acc_uv[1] & mask_y) as u32),
                        offsets::UE58_UV_FLOAT_MANTISSA_BITS,
                    );
                    if uv_i == 0 {
                        uv0[v] = [u, vv];
                    } else if let Some(ref mut uv1_vec) = uv1 {
                        uv1_vec[v] = [u, vv];
                    }
                }
            }
            inc_lmh(&mut lmh, uv_bpv, 2 * num_non_ref);
        }

        // 7. Strip triangle indices
        let idx_off = dh.index_data_offset as usize;
        let mut indices = Vec::with_capacity(num_tris * 3);
        let mut tri_ok = true;
        for t in 0..num_tris as u32 {
            match unpack_ue58_strip_indices(
                disk,
                strip_off,
                idx_off,
                dh.num_prev_ref_vertices_before_dwords,
                dh.num_prev_new_vertices_before_dwords,
                c,
                t,
            ) {
                Ok(tri)
                    if (tri[0] as usize) < num_verts
                        && (tri[1] as usize) < num_verts
                        && (tri[2] as usize) < num_verts =>
                {
                    indices.extend_from_slice(&tri);
                }
                _ => {
                    tri_ok = false;
                    break;
                }
            }
        }
        // Curve/non-triangle clusters legitimately have zero indices; only triangle
        // clusters must produce geometry.
        if !tri_ok || (num_tris > 0 && indices.is_empty()) {
            decoded.push(None);
            continue;
        }

        let material_ranges =
            decode_ue58_material_ranges(hdr.material_encoding, num_tris as u32, disk, src_packed_cluster_offset);

        decoded.push(Some(DecodedNaniteCluster {
            positions,
            normals,
            tangents,
            uv0,
            uv1,
            indices,
            material_ranges,
            lod_error: hdr.lod_error,
            edge_length: hdr.edge_length,
            bounds_center: hdr.bounds_center,
            bounds_radius: hdr.bounds_radius,
            flags: hdr.flags,
            group_index: hdr.group_index,
        }));
    }

    // Pass 2: resolve same-page (RefPageIndex == 0) and parent-page (RefPageIndex > 0) vertex refs.
    // Clusters are ordered coarse -> fine in page order, so resolving 0..n handles chained same-page refs.
    for c in 0..n {
        let dh = &disk_headers[c];
        let num_vrefs = dh.num_vertex_refs as usize;
        if num_vrefs == 0 || decoded[c].is_none() {
            continue;
        }
        let num_verts = decoded[c].as_ref().map(|cl| cl.positions.len()).unwrap_or(0);
        let bm_base = vref_bm_off + c * offsets::UE58_VERTEX_REF_BITMASK_STRIDE;
        let mut ref_to_v = Vec::with_capacity(num_vrefs);
        // Bitmask only covers the first `NANITE_MAX_CLUSTER_VERTICES` verts (see pass 1).
        for v in 0..num_verts.min(offsets::NANITE_MAX_CLUSTER_VERTICES) {
            let word = rd_u32(disk, bm_base + (v >> 5) * 4).unwrap_or(0);
            if ((word >> (v & 31)) & 1) != 0 {
                ref_to_v.push(v);
            }
        }
        let pcm_off = dh.page_cluster_map_offset as usize;
        let vref_off = dh.vertex_ref_data_offset as usize;
        let mut acc_rv = 0i32;
        let mut updates: Vec<(usize, [f32; 3], [f32; 3], [f32; 4], [f32; 2], Option<[f32; 2]>)> =
            Vec::with_capacity(ref_to_v.len());

        for (r, &dst_v) in ref_to_v.iter().enumerate() {
            let pci = disk.get(vref_off.saturating_add(r)).copied().unwrap_or(0) as usize;
            let pcd = rd_u32(disk, pcm_off.saturating_add(pci * 4)).unwrap_or(0);
            let ref_page = pcd >> offsets::NANITE_MAX_CLUSTERS_PER_PAGE_BITS;
            let ref_cl = (pcd & ((1u32 << offsets::NANITE_MAX_CLUSTERS_PER_PAGE_BITS) - 1)) as usize;
            let rv_byte = disk
                .get(vref_off.saturating_add(page_vrefs).saturating_add(r))
                .copied()
                .unwrap_or(0);
            acc_rv = acc_rv.wrapping_add(zigzag_decode(u32::from(rv_byte)));
            let ref_v = (acc_rv & 0xFF) as usize;

            if ref_page == 0 {
                if let Some(Some(src_cl)) = decoded.get(ref_cl) {
                    if ref_v < src_cl.positions.len() {
                        updates.push((
                            dst_v,
                            src_cl.positions[ref_v],
                            src_cl.normals[ref_v],
                            src_cl.tangents[ref_v],
                            src_cl.uv0[ref_v],
                            src_cl.uv1.as_ref().and_then(|u| u.get(ref_v).copied()),
                        ));
                    }
                }
            } else if let Some(resolver) = parent_resolver {
                if let Some((p, nm, t, u0, u1)) = resolver(ref_page, ref_cl, ref_v) {
                    updates.push((dst_v, p, nm, t, u0, u1));
                }
            }
        }

        if let Some(ref mut dst_cl) = decoded[c] {
            for (dst_v, p, nm, t, u0, u1) in updates {
                if dst_v < dst_cl.positions.len() {
                    dst_cl.positions[dst_v] = p;
                    dst_cl.normals[dst_v] = nm;
                    dst_cl.tangents[dst_v] = t;
                    dst_cl.uv0[dst_v] = u0;
                    if let (Some(ref mut dst_uv1), Some(src_u1)) = (&mut dst_cl.uv1, u1) {
                        if dst_v < dst_uv1.len() {
                            dst_uv1[dst_v] = src_u1;
                        }
                    }
                }
            }
        }
    }

    // Pass 3: for clusters without an explicit Nanite tangent stream, generate deterministic
    // UV-aligned MikkTSpace tangents (rather than arbitrary UV-unaligned orthonormal tangents).
    for (c, cl_opt) in decoded.iter_mut().enumerate() {
        let has_explicit = packed_clusters
            .get(c)
            .is_some_and(|h| h.has_tangents && h.tangent_precision > 0);
        if !has_explicit {
            if let Some(cl) = cl_opt.as_mut() {
                cl.tangents = compute_mikkt_tangents(&cl.positions, &cl.normals, &cl.uv0, &cl.indices);
            }
        }
    }

    decoded
}

/// Decodes a UE 5.8.3 Nanite page (with or without leading `FFixupChunk`) into high-detail
/// [`DecodedNaniteCluster`] geometry, selecting clusters cleanly according to `target_lod_error`.
///
/// Automatically detects live UE 5.8.3 disk pages (`20 B FPageDiskHeader`, `40 B FClusterDiskHeader`,
/// `16 B FPageHeader`, `128 B` 8-stripe `FPackedCluster`, ZigZag-delta `Low/Mid/High` vertex streams,
/// and 48 B strip bitmasks) as well as legacy 28 B / 44 B / 64 B synthetic test pages.
///
/// - `target_lod_error <= 0.0`: near-camera full detail (prefers leaf / finest-error clusters,
///   avoiding overlapping parent + child LOD shells).
/// - `target_lod_error > 0.0`: selects clusters whose `lod_error <= target_lod_error` (preferring
///   the coarsest valid cut within budget while never collapsing to 0 clusters).
pub fn decode_nanite_page(
    page_bytes: &[u8],
    position_precision: i32,
    normal_precision: i32,
    target_lod_error: f32,
) -> Result<Vec<DecodedNaniteCluster>, NaniteDecodeError> {
    let (fixup_opt, disk) = strip_fixup_chunk(page_bytes)?;

    if is_ue58_disk_page(disk) {
        let page_hdr = Ue58PageDiskHeader::parse(disk)?;
        if let Some(fixup) = fixup_opt {
            if fixup.num_clusters != 0 && u32::from(fixup.num_clusters) != page_hdr.num_clusters {
                return Err(NaniteDecodeError::InvalidClusterCount(page_hdr.num_clusters));
            }
        }
        let n = page_hdr.num_clusters as usize;
        let mut disk_headers = Vec::with_capacity(n);
        for c in 0..n {
            let off = offsets::UE58_PAGE_DISK_HEADER_SIZE + c * offsets::UE58_CLUSTER_DISK_HEADER_SIZE;
            disk_headers.push(Ue58ClusterDiskHeader::parse(&disk[off..])?);
        }
        let cl_base = offsets::UE58_PAGE_DISK_HEADER_SIZE
            + n * offsets::UE58_CLUSTER_DISK_HEADER_SIZE
            + offsets::UE58_PAGE_GPU_HEADER_SIZE;
        let mut packed_clusters = Vec::with_capacity(n);
        let mut extras = Vec::with_capacity(n);
        for c in 0..n {
            let mut words = [0u32; 32];
            for stripe in 0..8 {
                let base = cl_base + (stripe * n + c) * 16;
                for lane in 0..4 {
                    words[stripe * 4 + lane] = rd_u32(disk, base + lane * 4)
                        .ok_or(NaniteDecodeError::TruncatedHeader("UE58 FPackedCluster"))?;
                }
            }
            let (hdr, ex) = unpack_ue58_cluster(words, position_precision, normal_precision);
            packed_clusters.push(hdr);
            extras.push(ex);
        }
        let selected_indices = select_page_clusters(&packed_clusters, target_lod_error);
        let mut all_decoded =
            decode_ue58_page_all_clusters(disk, &page_hdr, &disk_headers, &packed_clusters, &extras, None);
        let mut out = Vec::with_capacity(selected_indices.len());
        for c in selected_indices {
            if let Some(cl) = all_decoded.get_mut(c).and_then(Option::take) {
                out.push(cl);
            }
        }
        return Ok(out);
    }

    let page_hdr = PageDiskHeader::parse(disk)?;

    if let Some(fixup) = fixup_opt {
        if fixup.num_clusters != 0 && u32::from(fixup.num_clusters) != page_hdr.num_clusters {
            return Err(NaniteDecodeError::InvalidClusterCount(page_hdr.num_clusters));
        }
    }

    let num_clusters = page_hdr.num_clusters as usize;
    let cluster_hdrs_off = offsets::FPAGE_DISK_HEADER_SIZE;
    let cluster_hdrs_end = cluster_hdrs_off
        .checked_add(
            num_clusters
                .checked_mul(offsets::FCLUSTER_DISK_HEADER_SIZE)
                .ok_or(NaniteDecodeError::InvalidClusterCount(page_hdr.num_clusters))?,
        )
        .ok_or(NaniteDecodeError::TruncatedHeader("FClusterDiskHeader[]"))?;
    if cluster_hdrs_end > disk.len() {
        return Err(NaniteDecodeError::TruncatedHeader("FClusterDiskHeader[]"));
    }

    let mut disk_headers = Vec::with_capacity(num_clusters);
    for c in 0..num_clusters {
        let off = cluster_hdrs_off + c * offsets::FCLUSTER_DISK_HEADER_SIZE;
        disk_headers.push(ClusterDiskHeader::parse(&disk[off..])?);
    }

    // SOA FPackedCluster stripes: 4 float4 stripes * num_clusters * 16 bytes.
    let raw_float4_base = cluster_hdrs_end;
    let required_cluster_bytes = num_clusters.saturating_mul(offsets::FPACKED_CLUSTER_SIZE);
    let raw_float4_end = raw_float4_base
        .checked_add(required_cluster_bytes)
        .ok_or(NaniteDecodeError::TruncatedHeader("FPackedCluster[]"))?;
    if raw_float4_end > disk.len() {
        return Err(NaniteDecodeError::TruncatedHeader("FPackedCluster[]"));
    }

    let mut packed_clusters = Vec::with_capacity(num_clusters);
    for c in 0..num_clusters {
        let mut words = [0u32; 16];
        for stripe in 0..4 {
            let base = raw_float4_base + (stripe * num_clusters + c) * 16;
            for lane in 0..4 {
                words[stripe * 4 + lane] =
                    rd_u32(disk, base + lane * 4).ok_or(NaniteDecodeError::TruncatedHeader("FPackedCluster"))?;
            }
        }
        packed_clusters.push(PackedClusterHeader::unpack_from_words(
            words,
            position_precision,
            normal_precision,
        ));
    }

    // Determine which cluster indices satisfy `target_lod_error` before decoding streams.
    let selected_indices = select_page_clusters(&packed_clusters, target_lod_error);

    let mut decoded = Vec::with_capacity(selected_indices.len());
    for c in selected_indices {
        let cluster = decode_single_cluster(c, disk, &page_hdr, &disk_headers[c], &packed_clusters[c])?;
        decoded.push(cluster);
    }

    Ok(decoded)
}

/// Selects a non-overlapping set of clusters within a single page for `target_lod_error`.
pub(crate) fn select_page_clusters(clusters: &[PackedClusterHeader], target_lod_error: f32) -> Vec<usize> {
    if clusters.is_empty() {
        return Vec::new();
    }
    let threshold = target_lod_error.max(0.0);

    if threshold <= 0.0 {
        // Near camera: prefer leaf clusters (FULL_LEAF or ROOT_LEAF) if the page mixes LODs.
        let leaves: Vec<usize> = clusters
            .iter()
            .enumerate()
            .filter(|(_, c)| {
                (c.flags & (offsets::NANITE_CLUSTER_FLAG_FULL_LEAF | offsets::NANITE_CLUSTER_FLAG_ROOT_LEAF)) != 0
            })
            .map(|(i, _)| i)
            .collect();
        if !leaves.is_empty() {
            return leaves;
        }
        // Otherwise pick the minimum LOD-error tier present in the page.
        let min_err = clusters
            .iter()
            .map(|c| c.lod_error.max(0.0))
            .fold(f32::INFINITY, f32::min);
        let tol = (min_err * 0.05).max(1e-4);
        let finest: Vec<usize> = clusters
            .iter()
            .enumerate()
            .filter(|(_, c)| c.lod_error <= min_err + tol)
            .map(|(i, _)| i)
            .collect();
        return if finest.is_empty() {
            (0..clusters.len()).collect()
        } else {
            finest
        };
    }

    // Distance/budget selection: group clusters by distinct quantized LOD error tiers and pick
    // the coarsest tier whose error <= threshold (never collapsing below the minimum-error tier).
    let mut best_tier_err: Option<f32> = None;
    for c in clusters {
        let e = c.lod_error.max(0.0);
        if e <= threshold {
            best_tier_err = Some(match best_tier_err {
                Some(prev) => prev.max(e),
                None => e,
            });
        }
    }
    let chosen_err = best_tier_err.unwrap_or_else(|| {
        clusters
            .iter()
            .map(|c| c.lod_error.max(0.0))
            .fold(f32::INFINITY, f32::min)
    });
    let tol = (chosen_err * 0.05).max(1e-4);
    let selected: Vec<usize> = clusters
        .iter()
        .enumerate()
        .filter(|(_, c)| (c.lod_error.max(0.0) - chosen_err).abs() <= tol)
        .map(|(i, _)| i)
        .collect();
    if selected.is_empty() {
        (0..clusters.len()).collect()
    } else {
        selected
    }
}
