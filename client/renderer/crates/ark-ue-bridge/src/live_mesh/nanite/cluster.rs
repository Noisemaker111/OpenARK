//! See `super` module documentation for the UE 5.8.3 Nanite decoder overview.

use super::super::{compute_mikkt_tangents, compute_smooth_normals, MeshSection};
use super::{bitstream::*, format::*, hierarchy::*};
use std::collections::BTreeMap;

/// Decodes a single cluster's positions, normals, tangents, UV0/UV1, indices, and material ranges.
pub(crate) fn decode_single_cluster(
    cluster_index: usize,
    disk: &[u8],
    page_hdr: &PageDiskHeader,
    disk_hdr: &ClusterDiskHeader,
    hdr: &PackedClusterHeader,
) -> Result<DecodedNaniteCluster, NaniteDecodeError> {
    let num_verts = hdr.num_verts;
    let num_tris = hdr.num_tris;
    if num_verts == 0
        || (num_verts as usize) > offsets::NANITE_MAX_CLUSTER_VERTICES
        || num_tris == 0
        || (num_tris as usize) > offsets::NANITE_MAX_CLUSTER_TRIANGLES
    {
        return Err(NaniteDecodeError::InvalidClusterGeometry {
            cluster_index,
            num_verts,
            num_tris,
        });
    }

    // 1. Decode quantized positions from PositionDataOffset.
    let pos_off = disk_hdr.position_data_offset as usize;
    if pos_off >= disk.len() {
        return Err(NaniteDecodeError::InvalidOffset {
            field: "PositionDataOffset",
            offset: pos_off,
            limit: disk.len(),
        });
    }
    let mut pos_r = BitReader::new(&disk[pos_off..]);
    let mut positions = Vec::with_capacity(num_verts as usize);
    for _ in 0..num_verts {
        let qx = pos_r.read_bits(hdr.pos_bits[0])?;
        let qy = pos_r.read_bits(hdr.pos_bits[1])?;
        let qz = pos_r.read_bits(hdr.pos_bits[2])?;
        let p = dequantize_position(hdr.pos_start, [qx, qy, qz], hdr.pos_precision);
        if !p[0].is_finite() || !p[1].is_finite() || !p[2].is_finite() {
            return Err(NaniteDecodeError::NonFiniteGeometry { cluster_index });
        }
        positions.push(p);
    }

    // 2. Decode triangle indices (strip-compressed or packed ref-delta).
    let idx_off = disk_hdr.index_data_offset as usize;
    if idx_off >= disk.len() {
        return Err(NaniteDecodeError::InvalidOffset {
            field: "IndexDataOffset",
            offset: idx_off,
            limit: disk.len(),
        });
    }
    let indices = if hdr.use_strip_indices {
        // Each cluster gets ceil(num_tris * 3 / 32) dwords (4 dwords = 16 bytes max for 128 tris).
        let strip_base = page_hdr.strip_bitmask_offset as usize;
        let strip_off = strip_base.saturating_add(cluster_index.saturating_mul(16));
        if strip_off >= disk.len() {
            return Err(NaniteDecodeError::InvalidOffset {
                field: "StripBitmaskOffset",
                offset: strip_off,
                limit: disk.len(),
            });
        }
        decode_strip_indices(
            cluster_index,
            &disk[strip_off..],
            &disk[idx_off..],
            num_tris,
            num_verts,
            hdr.bits_per_index,
        )?
    } else {
        decode_packed_indices(cluster_index, &disk[idx_off..], num_tris, num_verts, hdr.bits_per_index)?
    };

    // 3. Parse optional per-cluster FUVRange headers from DecodeInfoOffset.
    let num_uvs = hdr.num_uvs.min(page_hdr.num_tex_coords) as usize;
    let mut uv_ranges = Vec::with_capacity(num_uvs);
    if num_uvs > 0 {
        let decode_base = page_hdr.decode_info_offset as usize;
        let cluster_uv_base = decode_base.saturating_add(
            cluster_index
                .saturating_mul(page_hdr.num_tex_coords as usize)
                .saturating_mul(offsets::FUV_RANGE_SIZE),
        );
        for tc in 0..num_uvs {
            let off = cluster_uv_base.saturating_add(tc * offsets::FUV_RANGE_SIZE);
            // UV-range metadata must never drop real geometry: multi-UV foliage clusters whose
            // later channels fall outside the resident page slice previously hard-errored here,
            // losing the whole cluster. Keep the ranges parsed so far; missing UV0 falls back to
            // the synthetic position-derived UVs below and bad normals to smooth normals.
            let Some(range) = disk.get(off..off + offsets::FUV_RANGE_SIZE).and_then(UvRange::parse) else {
                break;
            };
            uv_ranges.push(range);
        }
    }

    // 4. Decode per-vertex attributes (octahedral normal, optional tangent, optional color, UV0..UVn).
    let attr_off = disk_hdr.attribute_data_offset as usize;
    let mut normals = Vec::with_capacity(num_verts as usize);
    let mut tangents = Vec::with_capacity(num_verts as usize);
    let mut uv0 = Vec::with_capacity(num_verts as usize);
    let mut uv1 = (num_uvs >= 2).then(|| Vec::with_capacity(num_verts as usize));

    if attr_off > 0 && attr_off < disk.len() && (hdr.normal_precision > 0 || num_uvs > 0) {
        let mut attr_r = BitReader::new(&disk[attr_off..]);
        let has_color_bits = hdr.color_bits.iter().any(|&b| b > 0);

        // Stage 3B.3: tolerance instead of `?`. Foliage clusters carry extra attribute fields
        // (wind UVs, color, curve radius) that can legitimately run past the resident page
        // slice; hard-erroring on the *attribute* stream dropped whole clusters (and, when
        // every selected cluster did this, whole meshes) to Lod0Fallback. Truncation now
        // stops attribute decoding and falls through to the smooth-normal / synthetic-UV /
        // MikkT-tangent fallbacks below — real position/index geometry is never discarded.
        let mut attr_truncated = false;
        for vi in 0..(num_verts as usize) {
            let vert_start_bit = attr_r.bit_pos();

            let n = if hdr.normal_precision > 0 {
                let (Ok(oct_x), Ok(oct_y)) = (
                    attr_r.read_bits(hdr.normal_precision),
                    attr_r.read_bits(hdr.normal_precision),
                ) else {
                    attr_truncated = true;
                    break;
                };
                decode_octahedral_normal(oct_x, oct_y, hdr.normal_precision)
            } else {
                [0.0, 0.0, 1.0]
            };
            normals.push(n);

            let t = if hdr.has_tangents && hdr.tangent_precision > 0 {
                let (Ok(binormal_neg), Ok(angle_q)) = (attr_r.read_bit(), attr_r.read_bits(hdr.tangent_precision))
                else {
                    tangents.truncate(vi);
                    attr_truncated = true;
                    break;
                };
                decode_tangent_from_normal(n, angle_q, hdr.tangent_precision, binormal_neg)
            } else {
                orthonormal_tangent(n)
            };
            tangents.push(t);

            if has_color_bits {
                let mut color_ok = true;
                for &cb in &hdr.color_bits {
                    if attr_r.read_bits(u32::from(cb)).is_err() {
                        color_ok = false;
                        break;
                    }
                }
                if !color_ok {
                    tangents.truncate(vi + 1);
                    attr_truncated = true;
                    break;
                }
            }

            if let Some(r0) = uv_ranges.first() {
                // `Ok` short-circuits: on EOF we never push a partial UV0 for this vertex.
                let uv_bits = (
                    attr_r.read_bits(u32::from(r0.num_bits[0])),
                    attr_r.read_bits(u32::from(r0.num_bits[1])),
                );
                match uv_bits {
                    (Ok(qu), Ok(qv)) => uv0.push(dequantize_uv(r0, qu, qv)),
                    _ => {
                        tangents.truncate(vi + 1);
                        attr_truncated = true;
                        break;
                    }
                }
            } else {
                let p = positions[vi];
                uv0.push([p[0] * 0.005, p[1] * 0.005]);
            }

            if let (Some(r1), Some(ref mut uv1_vec)) = (uv_ranges.get(1), &mut uv1) {
                match (
                    attr_r.read_bits(u32::from(r1.num_bits[0])),
                    attr_r.read_bits(u32::from(r1.num_bits[1])),
                ) {
                    (Ok(qu), Ok(qv)) => uv1_vec.push(dequantize_uv(r1, qu, qv)),
                    _ => {
                        tangents.truncate(vi + 1);
                        // Roll back the partial UV1 row so uv1 length stays consistent (resize below).
                        attr_truncated = true;
                        break;
                    }
                }
            }

            // Skip any extra UV2/UV3 channels present in the stream to keep vertex alignment intact.
            let mut extra_ok = true;
            for extra in uv_ranges.iter().skip(2) {
                if attr_r.read_bits(u32::from(extra.num_bits[0])).is_err()
                    || attr_r.read_bits(u32::from(extra.num_bits[1])).is_err()
                {
                    extra_ok = false;
                    break;
                }
            }
            if !extra_ok {
                tangents.truncate(vi + 1);
                attr_truncated = true;
                break;
            }

            // If BitsPerAttribute specifies a fixed per-vertex stride wider than what we read, advance.
            if hdr.bits_per_attribute > 0 {
                let target_bit = vert_start_bit.saturating_add(hdr.bits_per_attribute as usize);
                if target_bit > attr_r.bit_pos() && target_bit <= attr_r.total_bits {
                    if attr_r.seek_bit(target_bit).is_err() {
                        attr_truncated = true;
                        break;
                    }
                }
            }
        }
        if attr_truncated {
            // Restore the strict `len == positions.len()` invariants the fallbacks check:
            // partial attribute arrays are discarded wholesale (smooth normals regenerate,
            // uv0 synth + MikkT tangents below). Geometry/index data is unaffected.
            normals.clear();
            tangents.clear();
            uv0.clear();
            if let Some(ref mut v) = uv1 {
                v.clear();
            }
        }
    }

    // Fallback to smooth face-weighted normals when attribute normals were omitted, zero-precision,
    // or any decoded normal was degenerate/non-finite.
    let normals_valid = normals.len() == positions.len()
        && hdr.normal_precision > 0
        && normals.iter().all(|n| {
            let len_sq = n[0] * n[0] + n[1] * n[1] + n[2] * n[2];
            len_sq.is_finite() && len_sq > 0.25
        });
    if !normals_valid {
        normals = compute_smooth_normals(&positions, &indices);
    }
    if uv0.len() != positions.len() {
        uv0 = positions.iter().map(|p| [p[0] * 0.005, p[1] * 0.005]).collect();
    } else {
        for uv in &mut uv0 {
            if !uv[0].is_finite() {
                uv[0] = 0.0;
            }
            if !uv[1].is_finite() {
                uv[1] = 0.0;
            }
        }
    }
    if !normals_valid || !(hdr.has_tangents && hdr.tangent_precision > 0) || tangents.len() != positions.len() {
        tangents = compute_mikkt_tangents(&positions, &normals, &uv0, &indices);
    }

    // 5. Decode material ranges (fast-path inline or slow-path table).
    let material_ranges = decode_material_ranges(cluster_index, hdr.material_encoding, num_tris, disk)?;

    Ok(DecodedNaniteCluster {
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
    })
}

/// Merges decoded Nanite clusters into a single render-ready [`DecodedNaniteMesh`], grouping
/// triangles cleanly by `material_slot` into minimal contiguous [`MeshSection`] spans.
pub fn merge_clusters_to_mesh(clusters: &[DecodedNaniteCluster]) -> DecodedNaniteMesh {
    let total_verts: usize = clusters.iter().map(|c| c.positions.len()).sum();
    let total_indices: usize = clusters.iter().map(|c| c.indices.len()).sum();
    let has_uv1 = !clusters.is_empty() && clusters.iter().any(|c| c.uv1.is_some());

    let mut positions = Vec::with_capacity(total_verts);
    let mut normals = Vec::with_capacity(total_verts);
    let mut tangents = Vec::with_capacity(total_verts);
    let mut uv0 = Vec::with_capacity(total_verts);
    let mut uv1 = has_uv1.then(|| Vec::with_capacity(total_verts));

    // Bucket triangles by material_slot so every material slot becomes one contiguous MeshSection.
    let mut by_material: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    let mut min_lod_error = f32::INFINITY;
    let mut max_lod_error = 0.0f32;

    for cluster in clusters {
        if cluster.positions.is_empty() || cluster.indices.len() < 3 {
            continue;
        }
        let base_vertex = positions.len() as u32;
        positions.extend_from_slice(&cluster.positions);

        if cluster.normals.len() == cluster.positions.len() {
            normals.extend_from_slice(&cluster.normals);
        } else {
            let computed = compute_smooth_normals(&cluster.positions, &cluster.indices);
            normals.extend_from_slice(&computed);
        }

        if cluster.uv0.len() == cluster.positions.len() {
            uv0.extend_from_slice(&cluster.uv0);
        } else {
            for p in &cluster.positions {
                uv0.push([p[0] * 0.005, p[1] * 0.005]);
            }
        }

        if cluster.tangents.len() == cluster.positions.len() {
            tangents.extend_from_slice(&cluster.tangents);
        } else {
            let computed = compute_mikkt_tangents(
                &cluster.positions,
                &normals[base_vertex as usize..],
                &uv0[base_vertex as usize..],
                &cluster.indices,
            );
            tangents.extend_from_slice(&computed);
        }

        if let Some(ref mut uv1_dst) = uv1 {
            if let Some(ref c_uv1) = cluster.uv1 {
                if c_uv1.len() == cluster.positions.len() {
                    uv1_dst.extend_from_slice(c_uv1);
                } else {
                    uv1_dst.resize(positions.len(), [0.0, 0.0]);
                }
            } else {
                uv1_dst.resize(positions.len(), [0.0, 0.0]);
            }
        }

        min_lod_error = min_lod_error.min(cluster.lod_error.max(0.0));
        max_lod_error = max_lod_error.max(cluster.lod_error.max(0.0));

        let num_tris = (cluster.indices.len() / 3) as u32;
        if cluster.material_ranges.is_empty() {
            let bucket = by_material.entry(0).or_default();
            for &idx in &cluster.indices[..(num_tris as usize) * 3] {
                bucket.push(base_vertex + idx);
            }
        } else {
            for range in &cluster.material_ranges {
                let start = (range.tri_start as usize).saturating_mul(3);
                let end = (range.tri_start.saturating_add(range.tri_length) as usize)
                    .saturating_mul(3)
                    .min(cluster.indices.len());
                if start >= end {
                    continue;
                }
                let bucket = by_material.entry(range.material_slot).or_default();
                for &idx in &cluster.indices[start..end] {
                    bucket.push(base_vertex + idx);
                }
            }
        }
    }

    let mut indices = Vec::with_capacity(total_indices);
    let mut sections = Vec::with_capacity(by_material.len());
    for (material_index, mat_indices) in by_material {
        let num_triangles = (mat_indices.len() / 3) as u32;
        if num_triangles == 0 {
            continue;
        }
        let first_index = indices.len() as u32;
        indices.extend_from_slice(&mat_indices[..(num_triangles as usize) * 3]);
        sections.push(MeshSection {
            material_index,
            first_index,
            num_triangles,
        });
    }

    if !min_lod_error.is_finite() {
        min_lod_error = 0.0;
    }

    DecodedNaniteMesh {
        positions,
        normals,
        tangents,
        uv0,
        uv1,
        indices,
        sections,
        source_cluster_count: clusters.len(),
        selected_cluster_count: clusters.len(),
        root_pages_decoded: 0,
        streamable_pages_decoded: 0,
        min_lod_error,
        max_lod_error,
    }
}
