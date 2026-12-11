//! Static mesh LOD/vertex/index/section extraction, material slot reads, and far-LOD decimation.

use crate::extract::{is_valid_user_range, MAX_SAFE_ARRAY_ELEMENTS};
use crate::{MemoryReader, CLIENT_98_15_LAYOUT};

use super::{
    array_data, compute_mikkt_tangents, compute_smooth_normals, f16_to_f32, position_buffer,
    vertex_data_buffer, MeshBuffers, MeshSection, MeshTriangles,
};

// FStaticMeshLODResources (verified via GetSectionFromStaticMesh 0x056B7A4E and Serialize 0x0364331A).
pub(super) const STATIC_RENDER_DATA: u64 = 0xF0;
pub(super) const STATIC_SECTIONS_INLINE: u64 = 0x10;
pub(super) const STATIC_SECTIONS_DATA: u64 = 0x30;
pub(super) const STATIC_SECTIONS_NUM: u64 = 0x38;
pub(super) const STATIC_SECTION_STRIDE: u64 = 0x1C;
// FStaticMeshVertexBuffer sits at lod + 0xD0 (verified at 0x0364332A and 0x056B7CF5..0x056B7DB7).
pub(super) const SMVB_TANGENTS_STORAGE: u64 = 0x110; // 0xD0 + 0x40
pub(super) const SMVB_TEXCOORD_STORAGE: u64 = 0x120; // 0xD0 + 0x50
pub(super) const SMVB_TANGENTS_PTR: u64 = 0x130; // 0xD0 + 0x60
pub(super) const SMVB_TEXCOORD_PTR: u64 = 0x138; // 0xD0 + 0x68
pub(super) const SMVB_NUM_TEXCOORDS: u64 = 0x148; // 0xD0 + 0x78
pub(super) const SMVB_NUM_VERTICES: u64 = 0x14C; // 0xD0 + 0x7C
pub(super) const SMVB_FULL_PRECISION_UVS: u64 = 0x150; // 0xD0 + 0x80
pub(super) const SMVB_HIGH_PRECISION_TANGENTS: u64 = 0x151; // 0xD0 + 0x81

pub(super) const POSITION_STORAGE: u64 = 0x178;
pub(super) const POSITION_DATA: u64 = 0x180;
pub(super) const POSITION_STRIDE: u64 = 0x188;
pub(super) const POSITION_COUNT: u64 = 0x18C;
pub(super) const INDEX_DATA: u64 = 0x1F8;
pub(super) const INDEX_BYTES: u64 = 0x200;
pub(super) const INDEX_WIDE: u64 = 0x214;

const STATIC_MATERIAL_STRIDE: u64 = 0x40;

/// Maximum preferred vertex count when selecting a crisp near-camera static mesh LOD
/// (high enough that detailed 3D trees/palms/rocks always keep real 3D geometry instead of 2D billboard LODs).
const PREFERRED_MAX_NEAR_LOD_VERTICES: usize = 49_152;

fn static_buffers(reader: &impl MemoryReader, lod: u64) -> Option<MeshBuffers> {
    if reader.read_i32(lod + POSITION_STRIDE)? != 12 {
        return None;
    }
    let vertex_count = usize::try_from(reader.read_i32(lod + POSITION_COUNT)?).ok()?;
    let positions = position_buffer(
        reader,
        lod + POSITION_STORAGE,
        lod + POSITION_DATA,
        vertex_count,
    )?;
    let indices = array_data(reader, lod + INDEX_DATA)?;
    let index_bytes = usize::try_from(reader.read_i32(lod + INDEX_BYTES)?).ok()?;
    let index_stride = match reader.read_u8(lod + INDEX_WIDE)? {
        0 => 2,
        1 => 4,
        _ => return None,
    };

    // Optionally decode StaticMeshVertexBuffer (tangents + UVs) when CPU-resident.
    let smvb_verts = reader
        .read_i32(lod + SMVB_NUM_VERTICES)
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(0);
    let num_texcoords = reader
        .read_i32(lod + SMVB_NUM_TEXCOORDS)
        .and_then(|v| usize::try_from(v).ok())
        .filter(|&n| (1..=8).contains(&n))
        .unwrap_or(0);
    let full_precision_uvs = reader.read_u8(lod + SMVB_FULL_PRECISION_UVS).unwrap_or(0) != 0;
    let high_precision_tangents =
        reader.read_u8(lod + SMVB_HIGH_PRECISION_TANGENTS).unwrap_or(0) != 0;

    let tangents_ptr = if smvb_verts == vertex_count {
        vertex_data_buffer(
            reader,
            lod + SMVB_TANGENTS_STORAGE,
            lod + SMVB_TANGENTS_PTR,
            vertex_count,
        )
        .unwrap_or(0)
    } else {
        0
    };
    let texcoords_ptr = if smvb_verts == vertex_count && num_texcoords > 0 {
        vertex_data_buffer(
            reader,
            lod + SMVB_TEXCOORD_STORAGE,
            lod + SMVB_TEXCOORD_PTR,
            vertex_count.saturating_mul(num_texcoords),
        )
        .unwrap_or(0)
    } else {
        0
    };

    Some(MeshBuffers {
        positions,
        vertex_count,
        indices,
        index_bytes,
        index_stride,
        tangents_ptr,
        high_precision_tangents,
        texcoords_ptr,
        num_texcoords,
        full_precision_uvs,
        lod_ptr: lod,
    })
}

fn read_static_sections(
    reader: &impl MemoryReader,
    lod: u64,
    total_indices: u32,
) -> Vec<MeshSection> {
    if lod == 0 {
        return Vec::new();
    }
    let Some(num) = reader
        .read_i32(lod + STATIC_SECTIONS_NUM)
        .and_then(|n| usize::try_from(n).ok())
        .filter(|&n| (1..=64).contains(&n))
    else {
        return Vec::new();
    };
    let heap_ptr = reader.read_u64(lod + STATIC_SECTIONS_DATA).unwrap_or(0);
    // TInlineAllocator<1>: when heap pointer is null, element 0 sits inline at lod + 0x10.
    let base = if heap_ptr != 0 {
        heap_ptr
    } else if num == 1 {
        lod + STATIC_SECTIONS_INLINE
    } else {
        return Vec::new();
    };
    let byte_len = num * STATIC_SECTION_STRIDE as usize;
    if !is_valid_user_range(base, byte_len) {
        return Vec::new();
    }
    let mut raw = vec![0u8; byte_len];
    if !reader.read_bytes(base, &mut raw) {
        return Vec::new();
    }
    let mut sections = Vec::with_capacity(num);
    for chunk in raw.chunks_exact(STATIC_SECTION_STRIDE as usize) {
        let material_index = i32::from_le_bytes(chunk[0..4].try_into().unwrap()).max(0) as u32;
        let first_index = u32::from_le_bytes(chunk[4..8].try_into().unwrap());
        let num_triangles = u32::from_le_bytes(chunk[8..12].try_into().unwrap());
        let end = first_index.saturating_add(num_triangles.saturating_mul(3));
        if num_triangles > 0 && end <= total_indices {
            sections.push(MeshSection {
                material_index,
                first_index,
                num_triangles,
            });
        }
    }
    sections
}

pub(super) fn read_triangles(
    reader: &impl MemoryReader,
    buffers: MeshBuffers,
    render_data_ptr: u64,
    lod_index: u32,
) -> Option<MeshTriangles> {
    let MeshBuffers {
        positions,
        vertex_count,
        indices,
        index_bytes,
        index_stride,
        tangents_ptr,
        high_precision_tangents,
        texcoords_ptr,
        num_texcoords,
        full_precision_uvs,
        lod_ptr,
    } = buffers;
    if vertex_count == 0
        || vertex_count > MAX_SAFE_ARRAY_ELEMENTS
        || index_bytes == 0
        || index_bytes / index_stride > MAX_SAFE_ARRAY_ELEMENTS
        || index_bytes % (index_stride * 3) != 0
        || !is_valid_user_range(positions, vertex_count * 12)
        || !is_valid_user_range(indices, index_bytes)
    {
        return None;
    }
    let mut vertex_bytes = vec![0; vertex_count * 12];
    let mut index_data = vec![0; index_bytes];
    if !reader.read_bytes(positions, &mut vertex_bytes)
        || !reader.read_bytes(indices, &mut index_data)
    {
        return None;
    }
    let positions: Vec<[f32; 3]> = vertex_bytes
        .chunks_exact(12)
        .map(|v| {
            std::array::from_fn(|i| f32::from_le_bytes(v[i * 4..i * 4 + 4].try_into().unwrap()))
        })
        .collect();
    let indices: Vec<u32> = index_data
        .chunks_exact(index_stride)
        .map(|i| match i {
            [a, b] => u32::from(u16::from_le_bytes([*a, *b])),
            [a, b, c, d] => u32::from_le_bytes([*a, *b, *c, *d]),
            _ => unreachable!(),
        })
        .collect();
    if indices.iter().any(|&i| i as usize >= positions.len())
        || positions.iter().flatten().any(|p| !p.is_finite())
    {
        return None;
    }

    // Decode real UE5 vertex normals (TangentZ.xyz) and tangents (TangentX.xyz + TangentZ.w
    // bitangent handedness sign) if CPU-resident, else smooth computed normals + MikkTSpace tangents.
    let mut normals = Vec::new();
    let mut tangents = Vec::new();
    let mut has_degenerate_tangent = false;
    if tangents_ptr != 0 {
        let stride = if high_precision_tangents { 16 } else { 8 };
        let byte_len = vertex_count * stride;
        if is_valid_user_range(tangents_ptr, byte_len) {
            let mut raw = vec![0u8; byte_len];
            if reader.read_bytes(tangents_ptr, &mut raw) {
                normals.reserve(vertex_count);
                tangents.reserve(vertex_count);
                if high_precision_tangents {
                    for chunk in raw.chunks_exact(16) {
                        let tx_raw = i16::from_le_bytes([chunk[0], chunk[1]]) as f32 / 32767.0;
                        let ty_raw = i16::from_le_bytes([chunk[2], chunk[3]]) as f32 / 32767.0;
                        let tz_raw = i16::from_le_bytes([chunk[4], chunk[5]]) as f32 / 32767.0;
                        let nx = i16::from_le_bytes([chunk[8], chunk[9]]) as f32 / 32767.0;
                        let ny = i16::from_le_bytes([chunk[10], chunk[11]]) as f32 / 32767.0;
                        let nz = i16::from_le_bytes([chunk[12], chunk[13]]) as f32 / 32767.0;
                        let w_raw = i16::from_le_bytes([chunk[14], chunk[15]]);
                        let n = {
                            let len_sq = nx * nx + ny * ny + nz * nz;
                            if len_sq > 1e-6 && len_sq.is_finite() {
                                let inv = len_sq.sqrt().recip();
                                [nx * inv, ny * inv, nz * inv]
                            } else {
                                [0.0, 0.0, 1.0]
                            }
                        };
                        normals.push(n);
                        let ndt = n[0] * tx_raw + n[1] * ty_raw + n[2] * tz_raw;
                        let ox = tx_raw - n[0] * ndt;
                        let oy = ty_raw - n[1] * ndt;
                        let oz = tz_raw - n[2] * ndt;
                        let o_len_sq = ox * ox + oy * oy + oz * oz;
                        if o_len_sq > 1e-6 && o_len_sq.is_finite() {
                            let inv = o_len_sq.sqrt().recip();
                            let sign_w = if w_raw < 0 { -1.0 } else { 1.0 };
                            tangents.push([ox * inv, oy * inv, oz * inv, sign_w]);
                        } else {
                            has_degenerate_tangent = true;
                            tangents.push([0.0; 4]);
                        }
                    }
                } else {
                    for chunk in raw.chunks_exact(8) {
                        let tx_raw = (chunk[0] as i8) as f32 / 127.0;
                        let ty_raw = (chunk[1] as i8) as f32 / 127.0;
                        let tz_raw = (chunk[2] as i8) as f32 / 127.0;
                        let nx = (chunk[4] as i8) as f32 / 127.0;
                        let ny = (chunk[5] as i8) as f32 / 127.0;
                        let nz = (chunk[6] as i8) as f32 / 127.0;
                        let w_raw = chunk[7] as i8;
                        let n = {
                            let len_sq = nx * nx + ny * ny + nz * nz;
                            if len_sq > 1e-6 && len_sq.is_finite() {
                                let inv = len_sq.sqrt().recip();
                                [nx * inv, ny * inv, nz * inv]
                            } else {
                                [0.0, 0.0, 1.0]
                            }
                        };
                        normals.push(n);
                        let ndt = n[0] * tx_raw + n[1] * ty_raw + n[2] * tz_raw;
                        let ox = tx_raw - n[0] * ndt;
                        let oy = ty_raw - n[1] * ndt;
                        let oz = tz_raw - n[2] * ndt;
                        let o_len_sq = ox * ox + oy * oy + oz * oz;
                        if o_len_sq > 1e-6 && o_len_sq.is_finite() {
                            let inv = o_len_sq.sqrt().recip();
                            let sign_w = if w_raw < 0 { -1.0 } else { 1.0 };
                            tangents.push([ox * inv, oy * inv, oz * inv, sign_w]);
                        } else {
                            has_degenerate_tangent = true;
                            tangents.push([0.0; 4]);
                        }
                    }
                }
            }
        }
    }
    if normals.len() != positions.len() {
        normals = compute_smooth_normals(&positions, &indices);
        tangents.clear();
    }

    // Decode real UE5 UV0 channel if CPU-resident, else planar box-projected UVs from positions.
    let mut uvs = Vec::new();
    if texcoords_ptr != 0 && num_texcoords > 0 {
        let uv_elem = if full_precision_uvs { 8 } else { 4 };
        let stride = uv_elem * num_texcoords;
        let byte_len = vertex_count * stride;
        if is_valid_user_range(texcoords_ptr, byte_len) {
            let mut raw = vec![0u8; byte_len];
            if reader.read_bytes(texcoords_ptr, &mut raw) {
                uvs.reserve(vertex_count);
                if full_precision_uvs {
                    for chunk in raw.chunks_exact(stride) {
                        let u = f32::from_le_bytes(chunk[0..4].try_into().unwrap());
                        let v = f32::from_le_bytes(chunk[4..8].try_into().unwrap());
                        uvs.push([
                            if u.is_finite() { u } else { 0.0 },
                            if v.is_finite() { v } else { 0.0 },
                        ]);
                    }
                } else {
                    for chunk in raw.chunks_exact(stride) {
                        let u = f16_to_f32(u16::from_le_bytes([chunk[0], chunk[1]]));
                        let v = f16_to_f32(u16::from_le_bytes([chunk[2], chunk[3]]));
                        uvs.push([u, v]);
                    }
                }
            }
        }
    }
    if uvs.len() != positions.len() {
        uvs = positions
            .iter()
            .map(|p| [p[0] * 0.005, p[1] * 0.005])
            .collect();
    }

    // Populate deterministic UV-aligned MikkTSpace tangents when the packed UE5 tangent stream is
    // absent, or repair any individual vertex whose packed TangentX was zero/collinear with N.
    if tangents.len() != positions.len() {
        tangents = compute_mikkt_tangents(&positions, &normals, &uvs, &indices);
    } else if has_degenerate_tangent {
        let fallback = compute_mikkt_tangents(&positions, &normals, &uvs, &indices);
        for (dst, src) in tangents.iter_mut().zip(fallback) {
            if dst[0] * dst[0] + dst[1] * dst[1] + dst[2] * dst[2] <= 0.25 {
                *dst = src;
            }
        }
    }

    let mut sections = read_static_sections(reader, lod_ptr, indices.len() as u32);
    if sections.is_empty() {
        sections.push(MeshSection {
            material_index: 0,
            first_index: 0,
            num_triangles: (indices.len() / 3) as u32,
        });
    }

    Some(MeshTriangles {
        positions,
        normals,
        tangents,
        uvs,
        indices,
        sections,
        render_data_ptr,
        lod_index,
    })
}

/// Copy both a crisp near-camera 3D LOD (`<= 49,152` verts) and a fast distant 3D LOD (skipping 2D billboard impostors).
pub fn static_mesh_lod_pair(
    reader: &impl MemoryReader,
    mesh: u64,
) -> Option<(MeshTriangles, Option<MeshTriangles>)> {
    let field = mesh.checked_add(STATIC_RENDER_DATA)?;
    let render = reader.read_u64(field)?;
    let lods = reader.read_tarray_header(render)?;
    if !(1..=32).contains(&lods.num) {
        return None;
    }

    let mut valid: Vec<(u32, u64, u64, MeshBuffers)> = Vec::with_capacity(lods.num as usize);
    for index in 0..lods.num {
        let slot = lods.data + u64::from(index) * 8;
        let Some(lod) = reader
            .read_u64(slot)
            .filter(|&p| is_valid_user_range(p, 0x218))
        else {
            continue;
        };
        let Some(buffers) = static_buffers(reader, lod) else {
            continue;
        };
        valid.push((index, slot, lod, buffers));
    }
    if valid.is_empty() {
        return None;
    }
    let primary = valid
        .iter()
        .copied()
        .find(|(_, _, _, b)| b.vertex_count <= PREFERRED_MAX_NEAR_LOD_VERTICES)
        .unwrap_or(*valid.last().unwrap());

    // Pick coarsest *real 3D* LOD for distant rendering, skipping final 2D cross-card billboard impostors!
    let far_cand = valid
        .iter()
        .copied()
        .enumerate()
        .rev()
        .find(|&(pos, (idx, _, _, b))| {
            if idx == primary.0 || b.index_bytes >= primary.3.index_bytes {
                return false;
            }
            let is_final_impostor = valid.len() >= 3
                && pos + 1 == valid.len()
                && (b.vertex_count < 240 || b.vertex_count.saturating_mul(12) < primary.3.vertex_count);
            !is_final_impostor
        })
        .map(|(_, c)| c);

    let read_checked = |(idx, slot, lod, buffers): (u32, u64, u64, MeshBuffers)| {
        let tri = read_triangles(reader, buffers, render, idx)?;
        if reader.read_u64(field) == Some(render)
            && reader.read_tarray_header(render) == Some(lods)
            && reader.read_u64(slot) == Some(lod)
            && static_buffers(reader, lod) == Some(buffers)
        {
            Some(tri)
        } else {
            None
        }
    };
    let near_mesh = read_checked(primary)?;
    let far_mesh = far_cand.and_then(read_checked);
    Some((near_mesh, far_mesh))
}

/// Copy one crisp CPU-resident static LOD, preferring detailed LODs (`<= 8,192` verts)
/// while falling back cleanly to coarser resident LODs.
pub fn static_mesh_triangles(reader: &impl MemoryReader, mesh: u64) -> Option<MeshTriangles> {
    static_mesh_lod_pair(reader, mesh).map(|(near, _)| near)
}

pub(super) fn mesh_triangles(
    reader: &impl MemoryReader,
    mesh: u64,
    render_offset: u64,
    prefer_detailed: bool,
    describe: impl Fn(u64) -> Option<MeshBuffers>,
) -> Option<MeshTriangles> {
    let field = mesh.checked_add(render_offset)?;
    let render = reader.read_u64(field)?;
    let lods = reader.read_tarray_header(render)?;
    if !(1..=32).contains(&lods.num) {
        return None;
    }

    // Collect available resident LOD candidates.
    let mut best: Option<(u32, u64, u64, MeshBuffers)> = None;
    let mut fallback: Option<(u32, u64, u64, MeshBuffers)> = None;
    let indices_iter: Vec<u32> = if prefer_detailed {
        (0..lods.num).collect()
    } else {
        (0..lods.num).rev().collect()
    };
    for index in indices_iter {
        let slot = lods.data + u64::from(index) * 8;
        let Some(lod) = reader
            .read_u64(slot)
            .filter(|&p| is_valid_user_range(p, 0x218))
        else {
            continue;
        };
        let Some(buffers) = describe(lod) else {
            continue;
        };
        if !prefer_detailed {
            best = Some((index, slot, lod, buffers));
            break;
        }
        if buffers.vertex_count <= PREFERRED_MAX_NEAR_LOD_VERTICES {
            best = Some((index, slot, lod, buffers));
            break;
        }
        // Keep coarsest fallback if all LODs exceed PREFERRED_MAX_LOD_VERTICES.
        fallback = Some((index, slot, lod, buffers));
    }
    let (index, slot, lod, buffers) = best.or(fallback)?;
    let triangles = read_triangles(reader, buffers, render, index)?;
    if reader.read_u64(field) == Some(render)
        && reader.read_tarray_header(render) == Some(lods)
        && reader.read_u64(slot) == Some(lod)
        && describe(lod) == Some(buffers)
    {
        Some(triangles)
    } else {
        None
    }
}

/// Reads `UStaticMesh::StaticMaterials` (`+0x168`) material pointers.
pub fn read_static_mesh_materials(reader: &impl MemoryReader, static_mesh_ptr: u64) -> Vec<u64> {
    let mut out = Vec::new();
    let Some(hdr) =
        reader.read_tarray_header(static_mesh_ptr + CLIENT_98_15_LAYOUT.static_mesh_materials as u64)
    else {
        return out;
    };
    let count = (hdr.num as usize).min(32);
    for i in 0..count {
        let ptr = reader
            .read_u64(hdr.data + (i as u64) * STATIC_MATERIAL_STRIDE)
            .unwrap_or(0);
        out.push(ptr);
    }
    out
}

/// Reads `UMeshComponent::OverrideMaterials` (`+0x6B0`) material pointers.
pub fn read_override_materials(reader: &impl MemoryReader, component_ptr: u64) -> Vec<u64> {
    let mut out = Vec::new();
    let Some(hdr) = reader
        .read_tarray_header(component_ptr + CLIENT_98_15_LAYOUT.mesh_override_materials as u64)
    else {
        return out;
    };
    let count = (hdr.num as usize).min(32);
    for i in 0..count {
        let ptr = reader.read_u64(hdr.data + (i as u64) * 8).unwrap_or(0);
        out.push(ptr);
    }
    out
}

/// Fast O(V + T) 3D spatial vertex-clustering far-LOD decimator for high-poly Nanite fallback
/// meshes (`LODResources.Num() == 1`). Runs once per unique mesh at cache load time (0.00 ms
/// steady state), preserving material sections, smooth normals, and UVs while cutting distant
/// triangle counts by 10x–100x.
pub fn decimate_mesh_far_lod(src: &MeshTriangles) -> Option<MeshTriangles> {
    let src_tris = src.indices.len() / 3;
    if src_tris < 220 || src.positions.len() < 64 {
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
    // Pick balanced section-safe grid resolution for distant (>110 m) meshes so main_tris stays ~5.5M (~5 ms GPU)
    // while everything within 110 m stays 100% undecimated full 3D LOD0!
    let grid: f32 = if src_tris > 25_000 {
        13.0
    } else if src_tris > 6_000 {
        13.5
    } else if src_tris > 1_500 {
        14.0
    } else {
        15.0
    };
    let max_span = span[0].max(span[1]).max(span[2]);
    let inv_cell = grid / max_span;

    // Tag each vertex with its material section index so bark & foliage UVs NEVER merge across sections!
    let mut vert_sec = vec![0u16; src.positions.len()];
    for (si, sec) in src.sections.iter().enumerate() {
        let first = sec.first_index as usize;
        let end = first.saturating_add(sec.num_triangles as usize * 3).min(src.indices.len());
        let tag = (si as u16).min(u16::MAX - 1);
        for &idx in &src.indices[first..end] {
            if let Some(slot) = vert_sec.get_mut(idx as usize) {
                *slot = tag;
            }
        }
    }

    let mut cell_to_vid: std::collections::HashMap<(u16, u32, u32, u32), u32> =
        std::collections::HashMap::with_capacity((src.positions.len() / 4).max(64));
    let mut vert_remap = vec![0u32; src.positions.len()];
    let mut sum_pos: Vec<[f32; 3]> = Vec::new();
    let mut sum_nrm: Vec<[f32; 3]> = Vec::new();
    let mut rep_uv: Vec<[f32; 2]> = Vec::new();
    let mut counts: Vec<u32> = Vec::new();

    for (vi, &p) in src.positions.iter().enumerate() {
        let gx = ((p[0] - min[0]) * inv_cell).clamp(0.0, grid) as u32;
        let gy = ((p[1] - min[1]) * inv_cell).clamp(0.0, grid) as u32;
        let gz = ((p[2] - min[2]) * inv_cell).clamp(0.0, grid) as u32;
        let sec_tag = vert_sec[vi];
        let n = src.normals.get(vi).copied().unwrap_or([0.0, 0.0, 1.0]);
        let uv = src.uvs.get(vi).copied().unwrap_or([0.0, 0.0]);
        let new_id = match cell_to_vid.get(&(sec_tag, gx, gy, gz)) {
            Some(&id) => {
                let u = id as usize;
                sum_pos[u][0] += p[0];
                sum_pos[u][1] += p[1];
                sum_pos[u][2] += p[2];
                sum_nrm[u][0] += n[0];
                sum_nrm[u][1] += n[1];
                sum_nrm[u][2] += n[2];
                counts[u] += 1;
                id
            }
            None => {
                let id = sum_pos.len() as u32;
                cell_to_vid.insert((sec_tag, gx, gy, gz), id);
                sum_pos.push(p);
                sum_nrm.push(n);
                rep_uv.push(uv);
                counts.push(1);
                id
            }
        };
        vert_remap[vi] = new_id;
    }

    let mut positions = Vec::with_capacity(sum_pos.len());
    let mut normals = Vec::with_capacity(sum_nrm.len());
    for i in 0..sum_pos.len() {
        let inv_c = 1.0 / (counts[i].max(1) as f32);
        positions.push([
            sum_pos[i][0] * inv_c,
            sum_pos[i][1] * inv_c,
            sum_pos[i][2] * inv_c,
        ]);
        let n = sum_nrm[i];
        let len_sq = n[0] * n[0] + n[1] * n[1] + n[2] * n[2];
        if len_sq > 1e-10 {
            let inv = len_sq.sqrt().recip();
            normals.push([n[0] * inv, n[1] * inv, n[2] * inv]);
        } else {
            normals.push([0.0, 0.0, 1.0]);
        }
    }

    let mut indices = Vec::with_capacity(src.indices.len() / 4);
    let mut sections = Vec::with_capacity(src.sections.len());
    let mut seen_tris: std::collections::HashSet<(u32, u32, u32)> =
        std::collections::HashSet::with_capacity(1024);

    for sec in &src.sections {
        let first_src = sec.first_index as usize;
        let end_src = first_src.saturating_add(sec.num_triangles as usize * 3);
        if end_src > src.indices.len() {
            continue;
        }
        let new_first = indices.len() as u32;
        seen_tris.clear();
        for tri in src.indices[first_src..end_src].chunks_exact(3) {
            let a = vert_remap[tri[0] as usize];
            let b = vert_remap[tri[1] as usize];
            let c = vert_remap[tri[2] as usize];
            if a == b || b == c || a == c {
                continue;
            }
            // Canonicalize cyclic winding key so duplicate collapsed faces are emitted once.
            let key = if a < b && a < c {
                (a, b, c)
            } else if b < c {
                (b, c, a)
            } else {
                (c, a, b)
            };
            if seen_tris.insert(key) {
                indices.push(a);
                indices.push(b);
                indices.push(c);
            }
        }
        let emitted_tris = (indices.len() as u32 - new_first) / 3;
        if emitted_tris > 0 {
            sections.push(MeshSection {
                material_index: sec.material_index,
                first_index: new_first,
                num_triangles: emitted_tris,
            });
        }
    }

    if indices.len() < 12 || indices.len() * 10 >= src.indices.len() * 8 {
        return None;
    }
    let tangents = compute_mikkt_tangents(&positions, &normals, &rep_uv, &indices);
    Some(MeshTriangles {
        positions,
        normals,
        tangents,
        uvs: rep_uv,
        indices,
        sections,
        render_data_ptr: src.render_data_ptr,
        lod_index: src.lod_index.saturating_add(1),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SliceMemory;

    fn build_static_mesh_mem(
        tangents_raw: Option<(&[u8], bool)>,
        uvs_raw: Option<&[[f32; 2]]>,
    ) -> (u64, u64, Vec<u8>) {
        const BASE: u64 = 0x20_0000;
        const MESH: u64 = BASE;
        const RENDER_DATA: u64 = BASE + 0x200;
        const LOD_ARR: u64 = BASE + 0x240;
        const LOD: u64 = BASE + 0x300;
        const POS_STOR: u64 = BASE + 0x600;
        const POS_DATA: u64 = BASE + 0x640;
        const IDX_DATA: u64 = BASE + 0x6A0;
        const TAN_STOR: u64 = BASE + 0x700;
        const TAN_DATA: u64 = BASE + 0x740;
        const UV_STOR: u64 = BASE + 0x800;
        const UV_DATA: u64 = BASE + 0x840;

        let mut buf = vec![0u8; 0x1000];
        let mut put = |addr: u64, bytes: &[u8]| {
            let off = (addr - BASE) as usize;
            buf[off..off + bytes.len()].copy_from_slice(bytes);
        };

        put(MESH + STATIC_RENDER_DATA, &RENDER_DATA.to_le_bytes());
        put(RENDER_DATA, &LOD_ARR.to_le_bytes());
        put(RENDER_DATA + 8, &1i32.to_le_bytes());
        put(RENDER_DATA + 12, &1i32.to_le_bytes());
        put(LOD_ARR, &LOD.to_le_bytes());

        // UE5 Z-up wall facing -X: p0=(0,0,10), p1=(0,10,10), p2=(0,0,0), winding [0,2,1] -> N=(-1,0,0).
        // With standard top-left UVs (0,0), (1,0), (0,1): T = +Y (0,1,0), B = -Z (0,0,-1).
        let positions: [[f32; 3]; 3] = [[0.0, 0.0, 10.0], [0.0, 10.0, 10.0], [0.0, 0.0, 0.0]];
        for (i, p) in positions.iter().enumerate() {
            for k in 0..3 {
                put(POS_DATA + (i * 12 + k * 4) as u64, &p[k].to_le_bytes());
            }
        }
        for (i, idx) in [0u16, 2, 1].iter().enumerate() {
            put(IDX_DATA + (i * 2) as u64, &idx.to_le_bytes());
        }
        put(POS_STOR + 0x10, &POS_DATA.to_le_bytes());
        put(POS_STOR + 0x18, &3i32.to_le_bytes());
        put(LOD + POSITION_STORAGE, &POS_STOR.to_le_bytes());
        put(LOD + POSITION_DATA, &POS_DATA.to_le_bytes());
        put(LOD + POSITION_STRIDE, &12i32.to_le_bytes());
        put(LOD + POSITION_COUNT, &3i32.to_le_bytes());
        put(LOD + INDEX_DATA, &IDX_DATA.to_le_bytes());
        put(LOD + INDEX_BYTES, &6i32.to_le_bytes());
        put(LOD + INDEX_WIDE, &[0u8]);
        put(LOD + SMVB_NUM_VERTICES, &3i32.to_le_bytes());

        if let Some((raw, high_prec)) = tangents_raw {
            put(TAN_DATA, raw);
            put(TAN_STOR + 0x10, &TAN_DATA.to_le_bytes());
            put(TAN_STOR + 0x18, &3i32.to_le_bytes());
            put(LOD + SMVB_TANGENTS_STORAGE, &TAN_STOR.to_le_bytes());
            put(LOD + SMVB_TANGENTS_PTR, &TAN_DATA.to_le_bytes());
            put(LOD + SMVB_HIGH_PRECISION_TANGENTS, &[u8::from(high_prec)]);
        }

        if let Some(uvs) = uvs_raw {
            for (i, uv) in uvs.iter().enumerate() {
                put(UV_DATA + (i * 8) as u64, &uv[0].to_le_bytes());
                put(UV_DATA + (i * 8 + 4) as u64, &uv[1].to_le_bytes());
            }
            put(UV_STOR + 0x10, &UV_DATA.to_le_bytes());
            put(UV_STOR + 0x18, &3i32.to_le_bytes());
            put(LOD + SMVB_TEXCOORD_STORAGE, &UV_STOR.to_le_bytes());
            put(LOD + SMVB_TEXCOORD_PTR, &UV_DATA.to_le_bytes());
            put(LOD + SMVB_NUM_TEXCOORDS, &1i32.to_le_bytes());
            put(LOD + SMVB_FULL_PRECISION_UVS, &[1u8]);
        }

        (BASE, MESH, buf)
    }

    #[test]
    fn static_mesh_extracts_packed_8b_and_16b_tangent_x_and_handedness_w() {
        // 8-byte FPackedNormal: TangentX = (0, +1, 0), TangentZ = (-1, 0, 0) with alternating w = +1 / -1.
        let mut raw8 = Vec::new();
        for &w in &[127i8, -127i8, 127i8] {
            raw8.extend_from_slice(&[0u8, 127u8, 0u8, 0u8, (-127i8) as u8, 0u8, 0u8, w as u8]);
        }
        let (base8, mesh8, buf8) = build_static_mesh_mem(Some((&raw8, false)), None);
        let tri8 = static_mesh_triangles(&SliceMemory::new(base8, &buf8), mesh8)
            .expect("decode 8-byte packed tangents");
        assert_eq!(tri8.tangents.len(), 3);
        for (i, &exp_w) in [1.0f32, -1.0, 1.0].iter().enumerate() {
            let t = tri8.tangents[i];
            assert!(t[0].abs() < 1e-4 && (t[1] - 1.0).abs() < 1e-4 && t[2].abs() < 1e-4, "t[{i}]={t:?}");
            assert_eq!(t[3], exp_w, "handedness sign mismatch at vertex {i}");
        }

        // 16-byte FPackedRGBA16N: TangentX = (0, 0, +1), TangentZ = (-1, 0, 0), w = -32767.
        let mut raw16 = Vec::new();
        for _ in 0..3 {
            for v in [0i16, 0, 32767, 0, -32767, 0, 0, -32767] {
                raw16.extend_from_slice(&v.to_le_bytes());
            }
        }
        let (base16, mesh16, buf16) = build_static_mesh_mem(Some((&raw16, true)), None);
        let tri16 = static_mesh_triangles(&SliceMemory::new(base16, &buf16), mesh16)
            .expect("decode 16-byte packed tangents");
        assert_eq!(tri16.tangents.len(), 3);
        for t in &tri16.tangents {
            assert!(t[0].abs() < 1e-4 && t[1].abs() < 1e-4 && (t[2] - 1.0).abs() < 1e-4, "t={t:?}");
            assert_eq!(t[3], -1.0);
        }
    }

    #[test]
    fn static_mesh_synthesizes_mikkt_uv_tangents_and_mirrored_handedness_when_unpacked() {
        // Unmirrored UVs: +u -> +Y, +v -> -Z, N -> -X => T = (0, 1, 0), B = cross(N, T) * (+1) = (0, 0, -1).
        let uvs_std = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
        let (base, mesh, buf) = build_static_mesh_mem(None, Some(&uvs_std));
        let tri = static_mesh_triangles(&SliceMemory::new(base, &buf), mesh)
            .expect("synthesize MikkTSpace tangents");
        assert_eq!(tri.tangents.len(), 3);
        for t in &tri.tangents {
            assert!(t[0].abs() < 1e-4 && (t[1] - 1.0).abs() < 1e-4 && t[2].abs() < 1e-4, "t={t:?}");
            assert_eq!(t[3], 1.0);
        }

        // Mirrored UVs: +u -> -Y, +v -> -Z, N -> -X => T = (0, -1, 0), cross(N, T) = (0, 0, +1) => w = -1.0!
        let uvs_mir = [[1.0, 0.0], [0.0, 0.0], [1.0, 1.0]];
        let (base_m, mesh_m, buf_m) = build_static_mesh_mem(None, Some(&uvs_mir));
        let tri_m = static_mesh_triangles(&SliceMemory::new(base_m, &buf_m), mesh_m)
            .expect("synthesize mirrored MikkTSpace tangents");
        for t in &tri_m.tangents {
            assert!(t[0].abs() < 1e-4 && (t[1] + 1.0).abs() < 1e-4 && t[2].abs() < 1e-4, "t={t:?}");
            assert_eq!(t[3], -1.0);
        }
    }
}
