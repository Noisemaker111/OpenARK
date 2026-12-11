//! Skeletal mesh LOD, bone-map sections, skin weights/indices, RefBasesInvMatrix, and LeaderPoseComponent extraction.

use crate::extract::is_valid_user_range;
use crate::{MemoryReader, CLIENT_98_15_LAYOUT};

use super::static_mesh::{mesh_triangles, read_triangles};
use super::{
    array_data, position_buffer, vertex_data_buffer, MeshBuffers, MeshSection, MeshTriangles,
    ReaderExt, SkeletalMeshData,
};

// USkeletalMesh resource sizing (0x0356043B, 0x03577F90), LOD serialization
// (0x0357A028, 0x0357A1A6), Materials (+0x230, stride 0x38, 0x02916850),
// RefBasesInvMatrix (+0x4F0, 0x03574880), RenderSections (+0x38, stride 0x108, 0x03577500),
// StaticMeshVertexBuffer (+0x58), PositionVertexBuffer (+0xE0), SkinWeightVertexBuffer (+0x160).
pub(super) const SKELETAL_RENDER_DATA: u64 = 0x180;
pub(super) const SKELETAL_MATERIALS: u64 = 0x230;
pub(super) const SKELETAL_MATERIAL_STRIDE: u64 = 0x38;
pub(super) const SKELETAL_REF_BASES_INV_MATRIX: u64 = 0x4F0;
pub(super) const SKELETAL_SECTIONS: u64 = 0x38;
pub(super) const SKELETAL_SECTION_STRIDE: u64 = 0x108;
pub(super) const SKELETAL_SECTION_MATERIAL_INDEX: u64 = 0x00;
pub(super) const SKELETAL_SECTION_BASE_INDEX: u64 = 0x04;
pub(super) const SKELETAL_SECTION_NUM_TRIANGLES: u64 = 0x08;
pub(super) const SKELETAL_SECTION_BASE_VERTEX: u64 = 0x14;
pub(super) const SKELETAL_SECTION_BONE_MAP: u64 = 0x38;
pub(super) const SKELETAL_SECTION_NUM_VERTICES: u64 = 0x48;
pub(super) const SKELETAL_INDEX_STRIDE: u64 = 0x48;
pub(super) const SKELETAL_INDEX_BUFFER: u64 = 0x50;
pub(super) const SKELETAL_INDEX_DATA: u64 = 0x28;
pub(super) const SKELETAL_INDEX_COUNT: u64 = 0x30;
pub(super) const SKELETAL_INDEX_CPU_ACCESS: u64 = 0x38;
// StaticVertexBuffers.StaticMeshVertexBuffer sits at skeletal lod + 0x58.
pub(super) const SKELETAL_SMVB_TANGENTS_STORAGE: u64 = 0x98; // 0x58 + 0x40
pub(super) const SKELETAL_SMVB_TEXCOORD_STORAGE: u64 = 0xA8; // 0x58 + 0x50
pub(super) const SKELETAL_SMVB_TANGENTS_PTR: u64 = 0xB8; // 0x58 + 0x60
pub(super) const SKELETAL_SMVB_TEXCOORD_PTR: u64 = 0xC0; // 0x58 + 0x68
pub(super) const SKELETAL_SMVB_NUM_TEXCOORDS: u64 = 0xD0; // 0x58 + 0x78
pub(super) const SKELETAL_SMVB_NUM_VERTICES: u64 = 0xD4; // 0x58 + 0x7C
pub(super) const SKELETAL_SMVB_FULL_PRECISION_UVS: u64 = 0xD8; // 0x58 + 0x80
pub(super) const SKELETAL_SMVB_HIGH_PRECISION_TANGENTS: u64 = 0xD9; // 0x58 + 0x81
pub(super) const SKELETAL_POSITIONS: u64 = 0x108;
pub(super) const SKELETAL_POSITION_STRIDE: u64 = 0x110;
pub(super) const SKELETAL_POSITION_COUNT: u64 = 0x114;
// SkinWeightVertexBuffer.DataVertexBuffer at lod + 0x160; LookupVertexBuffer at lod + 0x1A8.
pub(super) const SKELETAL_SW_VARIABLE_BONES: u64 = 0x181;
pub(super) const SKELETAL_SW_MAX_INFLUENCES: u64 = 0x184;
pub(super) const SKELETAL_SW_USE_16BIT_INDEX: u64 = 0x188;
pub(super) const SKELETAL_SW_USE_16BIT_WEIGHT: u64 = 0x189;
pub(super) const SKELETAL_SW_WEIGHT_STORAGE: u64 = 0x190;
pub(super) const SKELETAL_SW_WEIGHT_DATA_PTR: u64 = 0x198;
pub(super) const SKELETAL_SW_NUM_VERTICES: u64 = 0x1A0;
pub(super) const SKELETAL_SW_NUM_WEIGHTS: u64 = 0x1A4;
pub(super) const SKELETAL_SW_LOOKUP_STORAGE: u64 = 0x1D0;
pub(super) const SKELETAL_SW_LOOKUP_DATA_PTR: u64 = 0x1D8;
pub(super) const SKELETAL_SW_LOOKUP_NUM_VERTS: u64 = 0x1E0;
pub(super) const PREFERRED_MAX_SKELETAL_LOD_VERTICES: usize = 24_576;

fn skeletal_buffers(reader: &impl MemoryReader, lod: u64) -> Option<MeshBuffers> {
    let index_stride = usize::from(reader.read_u8(lod + SKELETAL_INDEX_STRIDE)?);
    let index_buffer = reader.read_u64(lod + SKELETAL_INDEX_BUFFER)?;
    if !matches!(index_stride, 2 | 4)
        || reader.read_u8(index_buffer + SKELETAL_INDEX_CPU_ACCESS)? != 1
        || reader.read_i32(lod + SKELETAL_POSITION_STRIDE)? != 12
    {
        return None;
    }
    let count = usize::try_from(reader.read_i32(index_buffer + SKELETAL_INDEX_COUNT)?).ok()?;
    let vertex_count = usize::try_from(reader.read_i32(lod + SKELETAL_POSITION_COUNT)?).ok()?;

    // Read StaticVertexBuffers.StaticMeshVertexBuffer (tangents + UVs) at skeletal lod + 0x58.
    let smvb_verts = reader
        .read_i32(lod + SKELETAL_SMVB_NUM_VERTICES)
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(0);
    let num_texcoords = reader
        .read_i32(lod + SKELETAL_SMVB_NUM_TEXCOORDS)
        .and_then(|v| usize::try_from(v).ok())
        .filter(|&n| (1..=8).contains(&n))
        .unwrap_or(0);
    let full_precision_uvs =
        reader.read_u8(lod + SKELETAL_SMVB_FULL_PRECISION_UVS).unwrap_or(0) != 0;
    let high_precision_tangents = reader
        .read_u8(lod + SKELETAL_SMVB_HIGH_PRECISION_TANGENTS)
        .unwrap_or(0)
        != 0;
    let tangents_ptr = if smvb_verts == vertex_count {
        vertex_data_buffer(
            reader,
            lod + SKELETAL_SMVB_TANGENTS_STORAGE,
            lod + SKELETAL_SMVB_TANGENTS_PTR,
            vertex_count,
        )
        .unwrap_or(0)
    } else {
        0
    };
    let texcoords_ptr = if smvb_verts == vertex_count && num_texcoords > 0 {
        vertex_data_buffer(
            reader,
            lod + SKELETAL_SMVB_TEXCOORD_STORAGE,
            lod + SKELETAL_SMVB_TEXCOORD_PTR,
            vertex_count.saturating_mul(num_texcoords),
        )
        .unwrap_or(0)
    } else {
        0
    };

    Some(MeshBuffers {
        positions: position_buffer(
            reader,
            lod + SKELETAL_POSITIONS - 8,
            lod + SKELETAL_POSITIONS,
            vertex_count,
        )?,
        vertex_count,
        indices: array_data(reader, index_buffer + SKELETAL_INDEX_DATA)?,
        index_bytes: count.checked_mul(index_stride)?,
        index_stride,
        tangents_ptr,
        high_precision_tangents,
        texcoords_ptr,
        num_texcoords,
        full_precision_uvs,
        lod_ptr: 0, // Skeletal sections are decoded separately via read_skeletal_sections.
    })
}

/// Copy a CPU-resident skeletal LOD in its bind pose. The live bone palette and
/// inverse bind transforms must be applied separately to reproduce the animated pose.
pub fn skeletal_mesh_triangles(reader: &impl MemoryReader, mesh: u64) -> Option<MeshTriangles> {
    mesh_triangles(reader, mesh, SKELETAL_RENDER_DATA, false, |lod| {
        skeletal_buffers(reader, lod)
    })
}

// GUObjectArray.ObjObjects verified against ArkAscended.exe 98.15 (0x02D39A42..0x02D39A82):
// Objects at exe_base + 0x0DA3_F740, NumElements at exe_base + 0x0DA3_F748,
// FUObjectItem stride = 0x18 (24 B), Object* at +0x08, SerialNumber at +0x10.
const GOBJECTS_ITEMS_RVA: u64 = 0x0DA3_F740;
const GOBJECTS_NUM_ELEMENTS_RVA: u64 = 0x0DA3_F748;
const SKINNED_LEADER_POSE_COMPONENT: u64 = 0x0738;
const SKINNED_LEADER_BONE_MAP: u64 = 0x0830;

/// Resolves an Unreal `FWeakObjectPtr` (`[ObjectIndex: i32, ObjectSerialNumber: i32]`) at `weak_addr`
/// via `GUObjectArray.ObjObjects` (`0x0DA3_F740`, verified at client `0x02D39A42..0x02D39A82`).
pub fn resolve_weak_object(reader: &impl MemoryReader, exe_base: u64, weak_addr: u64) -> Option<u64> {
    if exe_base == 0 || !is_valid_user_range(weak_addr, 8) {
        return None;
    }
    let idx = reader.read_i32(weak_addr)?;
    let serial = reader.read_i32(weak_addr + 4)?;
    if idx < 0 || serial == 0 {
        return None;
    }
    let num_elements = reader.read_i32(exe_base + GOBJECTS_NUM_ELEMENTS_RVA)?;
    if idx >= num_elements {
        return None;
    }
    let objects_ptr = reader.read_u64(exe_base + GOBJECTS_ITEMS_RVA)?;
    let chunk = (idx as u64) >> 16;
    let within = (idx as u64) & 0xFFFF;
    let chunk_ptr = reader.read_u64(objects_ptr.checked_add(chunk * 8)?)?;
    if !is_valid_user_range(chunk_ptr, ((within + 1) * 24) as usize) {
        return None;
    }
    let item = chunk_ptr + within * 24;
    let item_serial = reader.read_i32(item + 0x10)?;
    if item_serial != serial {
        return None;
    }
    let obj = reader.read_u64(item + 0x08)?;
    (obj != 0 && is_valid_user_range(obj, 0x20)).then_some(obj)
}

/// Resolves a follower `USkinnedMeshComponent`'s `LeaderPoseComponent` (`+0x738`) and
/// `LeaderBoneMap` (`+0x830`, `TArray<int32>`, verified at client `0x02D3A553`) once for caching.
pub fn read_leader_pose_binding(
    reader: &impl MemoryReader,
    exe_base: u64,
    comp_ptr: u64,
) -> Option<(u64, Vec<i32>)> {
    let leader_ptr = resolve_weak_object(reader, exe_base, comp_ptr + SKINNED_LEADER_POSE_COMPONENT)?;
    let mut bone_map = Vec::new();
    if let Some(map_hdr) = reader.read_tarray_header(comp_ptr + SKINNED_LEADER_BONE_MAP) {
        let count = (map_hdr.num as usize).min(1024);
        if count > 0 && is_valid_user_range(map_hdr.data, count * 4) {
            let mut raw = vec![0u8; count * 4];
            if reader.read_bytes(map_hdr.data, &mut raw) {
                bone_map = raw
                    .chunks_exact(4)
                    .map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                    .collect();
            }
        }
    }
    Some((leader_ptr, bone_map))
}

/// For follower `USkinnedMeshComponent`s (e.g. `AShooterCharacter::Mesh1P` 1P arms, armor, hair)
/// whose own `ComponentSpaceTransformsArray` is empty (`bone_count == 0`), resolves
/// `LeaderPoseComponent` (`+0x738`) -> leader's `ComponentSpaceTransformsArray[read_idx]` and
/// reads `LeaderBoneMap` (`+0x830`, `TArray<int32>`, verified at client `0x02D3A553`).
pub fn read_leader_pose_bones(
    reader: &impl MemoryReader,
    exe_base: u64,
    comp_ptr: u64,
) -> Option<(u64, u32, Vec<i32>)> {
    let (leader_ptr, bone_map) = read_leader_pose_binding(reader, exe_base, comp_ptr)?;
    let l = CLIENT_98_15_LAYOUT;
    let read_idx = reader.read_i32(leader_ptr + l.skinned_current_read_transforms as u64)?;
    if !(0..=1).contains(&read_idx) {
        return None;
    }
    let mut bone_hdr = reader.read_tarray_header(
        leader_ptr + (l.skinned_bone_transforms_array + (read_idx as usize) * 16) as u64,
    )?;
    if bone_hdr.num == 0 || bone_hdr.data == 0 {
        let alt_hdr = reader.read_tarray_header(
            leader_ptr + (l.skinned_bone_transforms_array + ((read_idx ^ 1) as usize) * 16) as u64,
        )?;
        if alt_hdr.num > 0 && alt_hdr.data != 0 {
            bone_hdr = alt_hdr;
        }
    }
    if bone_hdr.num == 0 || bone_hdr.data == 0 || bone_hdr.num > 2048 {
        return None;
    }
    Some((bone_hdr.data, bone_hdr.num, bone_map))
}

/// Reads `USkeletalMesh::Materials` (`+0x230`, `FSkeletalMaterial` stride `0x38`).
pub fn read_skeletal_mesh_materials(reader: &impl MemoryReader, skel_mesh_ptr: u64) -> Vec<u64> {
    let mut out = Vec::new();
    let Some(hdr) = reader.read_tarray_header(skel_mesh_ptr + SKELETAL_MATERIALS) else {
        return out;
    };
    let count = (hdr.num as usize).min(32);
    for i in 0..count {
        let ptr = reader
            .read_u64(hdr.data + (i as u64) * SKELETAL_MATERIAL_STRIDE)
            .unwrap_or(0);
        out.push(ptr);
    }
    out
}

/// Reads `USkeletalMesh::RefBasesInvMatrix` (`+0x4F0`, `TArray<FMatrix44f>`) and transposes
/// each UE row-vector 4x4 matrix into a 3x4 column-vector affine matrix (`[[f32; 4]; 3]`).
pub fn read_skeletal_ref_bases_inv_matrix(
    reader: &impl MemoryReader,
    skel_mesh_ptr: u64,
) -> Vec<[[f32; 4]; 3]> {
    let Some(hdr) = reader.read_tarray_header(skel_mesh_ptr + SKELETAL_REF_BASES_INV_MATRIX) else {
        return Vec::new();
    };
    let count = (hdr.num as usize).min(1024);
    if count == 0 || !is_valid_user_range(hdr.data, count * 64) {
        return Vec::new();
    }
    let mut raw = vec![0u8; count * 64];
    if !reader.read_bytes(hdr.data, &mut raw) {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(count);
    for chunk in raw.chunks_exact(64) {
        let f = |idx: usize| -> f32 {
            let o = idx * 4;
            f32::from_le_bytes(chunk[o..o + 4].try_into().unwrap())
        };
        // UE row-vector FMatrix44f: translation sits in row 3 (m[12], m[13], m[14]).
        // Transpose to column-vector 3x4 rows: row[r] = [m[r], m[4+r], m[8+r], m[12+r]].
        let mat = [
            [f(0), f(4), f(8), f(12)],
            [f(1), f(5), f(9), f(13)],
            [f(2), f(6), f(10), f(14)],
        ];
        if mat.iter().flatten().all(|v| v.is_finite()) {
            out.push(mat);
        } else {
            out.push([
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
            ]);
        }
    }
    out
}

struct SkeletalSectionRaw {
    section: MeshSection,
    base_vertex: u32,
    num_vertices: u32,
    bone_map: Vec<u16>,
}

fn read_skeletal_sections(
    reader: &impl MemoryReader,
    lod: u64,
    total_indices: u32,
) -> Vec<SkeletalSectionRaw> {
    let Some(hdr) = reader.read_tarray_header(lod + SKELETAL_SECTIONS) else {
        return Vec::new();
    };
    let count = (hdr.num as usize).min(64);
    if count == 0 || !is_valid_user_range(hdr.data, count * SKELETAL_SECTION_STRIDE as usize) {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let base = hdr.data + (i as u64) * SKELETAL_SECTION_STRIDE;
        let Some(mat_idx) = reader.read_u16_le(base + SKELETAL_SECTION_MATERIAL_INDEX) else {
            continue;
        };
        let Some(first_index) = reader.read_u32_le(base + SKELETAL_SECTION_BASE_INDEX) else {
            continue;
        };
        let Some(num_triangles) = reader.read_u32_le(base + SKELETAL_SECTION_NUM_TRIANGLES) else {
            continue;
        };
        let base_vertex = reader.read_u32_le(base + SKELETAL_SECTION_BASE_VERTEX).unwrap_or(0);
        let num_vertices = reader.read_u32_le(base + SKELETAL_SECTION_NUM_VERTICES).unwrap_or(0);
        let end = first_index.saturating_add(num_triangles.saturating_mul(3));
        if num_triangles == 0 || end > total_indices {
            continue;
        }
        let mut bone_map = Vec::new();
        if let Some(bm_hdr) = reader.read_tarray_header(base + SKELETAL_SECTION_BONE_MAP) {
            let bm_count = (bm_hdr.num as usize).min(1024);
            if bm_count > 0 && is_valid_user_range(bm_hdr.data, bm_count * 2) {
                let mut raw = vec![0u8; bm_count * 2];
                if reader.read_bytes(bm_hdr.data, &mut raw) {
                    bone_map = raw
                        .chunks_exact(2)
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                        .collect();
                }
            }
        }
        out.push(SkeletalSectionRaw {
            section: MeshSection {
                material_index: u32::from(mat_idx),
                first_index,
                num_triangles,
            },
            base_vertex,
            num_vertices,
            bone_map,
        });
    }
    out
}

fn read_skeletal_skin_weights(
    reader: &impl MemoryReader,
    lod: u64,
    vertex_count: usize,
    sections: &[SkeletalSectionRaw],
) -> Option<(Vec<[u16; 4]>, Vec<[f32; 4]>)> {
    let sw_num_verts = reader.read_u32_le(lod + SKELETAL_SW_NUM_VERTICES)? as usize;
    if sw_num_verts != vertex_count || vertex_count == 0 {
        return None;
    }
    let variable_bones = reader.read_u8(lod + SKELETAL_SW_VARIABLE_BONES).unwrap_or(0) != 0;
    let max_influences = reader.read_u32_le(lod + SKELETAL_SW_MAX_INFLUENCES).unwrap_or(4) as usize;
    if !(1..=16).contains(&max_influences) {
        return None;
    }
    let use_16bit_idx = reader.read_u8(lod + SKELETAL_SW_USE_16BIT_INDEX).unwrap_or(0) != 0;
    let use_16bit_wgt = reader.read_u8(lod + SKELETAL_SW_USE_16BIT_WEIGHT).unwrap_or(0) != 0;
    let idx_size = if use_16bit_idx { 2usize } else { 1usize };
    let wgt_size = if use_16bit_wgt { 2usize } else { 1usize };
    let num_bone_weights = reader.read_u32_le(lod + SKELETAL_SW_NUM_WEIGHTS).unwrap_or(0) as usize;

    // Resolve weight data buffer (CPU array in TStaticMeshVertexData<uint8> at +0x190, or cached ptr at +0x198).
    let (weight_ptr, weight_bytes_len) = {
        let storage_obj = reader.read_u64(lod + SKELETAL_SW_WEIGHT_STORAGE).unwrap_or(0);
        let cached_ptr = reader.read_u64(lod + SKELETAL_SW_WEIGHT_DATA_PTR).unwrap_or(0);
        if is_valid_user_range(storage_obj, 0x24) {
            let data = array_data(reader, storage_obj + 0x10).unwrap_or(0);
            let cnt = reader
                .read_i32(storage_obj + 0x18)
                .and_then(|n| usize::try_from(n).ok())
                .unwrap_or(0);
            if data != 0 && cnt > 0 && (cached_ptr == 0 || cached_ptr == data) {
                (data, cnt)
            } else {
                return None;
            }
        } else if cached_ptr != 0 {
            let est = if variable_bones {
                num_bone_weights.saturating_mul(idx_size + wgt_size)
            } else {
                vertex_count.saturating_mul(max_influences * (idx_size + wgt_size))
            };
            (cached_ptr, est)
        } else {
            return None;
        }
    };
    if weight_bytes_len == 0 || weight_bytes_len > 64 * 1024 * 1024 || !is_valid_user_range(weight_ptr, weight_bytes_len) {
        return None;
    }
    let mut weight_raw = vec![0u8; weight_bytes_len];
    if !reader.read_bytes(weight_ptr, &mut weight_raw) {
        return None;
    }

    // Optional variable-bones lookup buffer (uint32 per vertex: (byte_offset << 8) | num_influences).
    let lookup_raw: Vec<u32> = if variable_bones {
        let lverts = reader.read_u32_le(lod + SKELETAL_SW_LOOKUP_NUM_VERTS).unwrap_or(0) as usize;
        if lverts != vertex_count {
            return None;
        }
        let lptr = vertex_data_buffer(
            reader,
            lod + SKELETAL_SW_LOOKUP_STORAGE,
            lod + SKELETAL_SW_LOOKUP_DATA_PTR,
            vertex_count,
        )
        .or_else(|| {
            reader
                .read_u64(lod + SKELETAL_SW_LOOKUP_DATA_PTR)
                .filter(|&p| is_valid_user_range(p, vertex_count * 4))
        })?;
        let mut raw = vec![0u8; vertex_count * 4];
        if !reader.read_bytes(lptr, &mut raw) {
            return None;
        }
        raw.chunks_exact(4)
            .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
            .collect()
    } else {
        Vec::new()
    };

    // Map each vertex index -> section index for fast local-bone -> global-skeleton remapping.
    let mut vert_to_sec = vec![u16::MAX; vertex_count];
    for (si, s) in sections.iter().enumerate() {
        let start = (s.base_vertex as usize).min(vertex_count);
        let end = start.saturating_add(s.num_vertices as usize).min(vertex_count);
        for slot in &mut vert_to_sec[start..end] {
            *slot = si as u16;
        }
    }

    let fixed_stride = max_influences * (idx_size + wgt_size);
    let mut joints = Vec::with_capacity(vertex_count);
    let mut weights = Vec::with_capacity(vertex_count);

    for v in 0..vertex_count {
        let (base_off, n_inf) = if variable_bones {
            let packed = lookup_raw[v];
            ((packed >> 8) as usize, (packed & 0xFF) as usize)
        } else {
            (v * fixed_stride, max_influences)
        };
        let sec_bone_map = if vert_to_sec[v] != u16::MAX {
            sections
                .get(vert_to_sec[v] as usize)
                .map(|s| s.bone_map.as_slice())
        } else {
            None
        };

        let need = n_inf.saturating_mul(idx_size + wgt_size);
        let mut top_j = [0u16; 4];
        let mut top_w = [0.0f32; 4];
        if n_inf > 0 && base_off.saturating_add(need) <= weight_raw.len() {
            let idx_base = base_off;
            let wgt_base = base_off + n_inf * idx_size;
            let n_clamped = n_inf.min(16);
            for k in 0..n_clamped {
                let local_b = if use_16bit_idx {
                    let o = idx_base + k * 2;
                    u16::from_le_bytes([weight_raw[o], weight_raw[o + 1]])
                } else {
                    u16::from(weight_raw[idx_base + k])
                };
                let w = if use_16bit_wgt {
                    let o = wgt_base + k * 2;
                    f32::from(u16::from_le_bytes([weight_raw[o], weight_raw[o + 1]])) / 65535.0
                } else {
                    f32::from(weight_raw[wgt_base + k]) / 255.0
                };
                if w <= 0.0 {
                    continue;
                }
                let global_b = sec_bone_map
                    .and_then(|bm| bm.get(local_b as usize).copied())
                    .unwrap_or(local_b);
                // Insert into top-4 influences by weight.
                let mut min_slot = 0usize;
                for s in 1..4 {
                    if top_w[s] < top_w[min_slot] {
                        min_slot = s;
                    }
                }
                if w > top_w[min_slot] {
                    top_w[min_slot] = w;
                    top_j[min_slot] = global_b;
                }
            }
        }
        let sum = top_w[0] + top_w[1] + top_w[2] + top_w[3];
        if sum > 1e-5 {
            let inv = 1.0 / sum;
            for w in &mut top_w {
                *w *= inv;
            }
        } else {
            top_j = [0, 0, 0, 0];
            top_w = [1.0, 0.0, 0.0, 0.0];
        }
        joints.push(top_j);
        weights.push(top_w);
    }

    Some((joints, weights))
}

/// Extracts a complete CPU-resident skeletal LOD with normals, UVs, material sections,
/// remapped global skeleton skin weights, `RefBasesInvMatrix`, and `FSkeletalMaterial`s.
pub fn skeletal_mesh_skinned_data(
    reader: &impl MemoryReader,
    mesh: u64,
) -> Option<SkeletalMeshData> {
    let field = mesh.checked_add(SKELETAL_RENDER_DATA)?;
    let render = reader.read_u64(field)?;
    let lods = reader.read_tarray_header(render)?;
    if !(1..=32).contains(&lods.num) {
        return None;
    }

    // Prefer detailed LOD (<= 24,576 verts) so 1P arms and dinos have crisp silhouettes & UVs.
    let mut best: Option<(u32, u64, u64, MeshBuffers)> = None;
    let mut fallback: Option<(u32, u64, u64, MeshBuffers)> = None;
    for index in 0..lods.num {
        let slot = lods.data + u64::from(index) * 8;
        let Some(lod) = reader
            .read_u64(slot)
            .filter(|&p| is_valid_user_range(p, 0x200))
        else {
            continue;
        };
        let Some(buffers) = skeletal_buffers(reader, lod) else {
            continue;
        };
        if best.is_none() && buffers.vertex_count <= PREFERRED_MAX_SKELETAL_LOD_VERTICES {
            best = Some((index, slot, lod, buffers));
            break;
        }
        fallback = Some((index, slot, lod, buffers));
    }
    let (index, slot, lod, buffers) = best.or(fallback)?;
    let mut triangles = read_triangles(reader, buffers, render, index)?;

    let raw_sections = read_skeletal_sections(reader, lod, triangles.indices.len() as u32);
    if !raw_sections.is_empty() {
        triangles.sections = raw_sections.iter().map(|s| s.section).collect();
    }

    let (joints, weights, has_skin_weights) =
        match read_skeletal_skin_weights(reader, lod, triangles.positions.len(), &raw_sections) {
            Some((j, w)) => (j, w, true),
            None => (
                vec![[0u16; 4]; triangles.positions.len()],
                vec![[1.0f32, 0.0, 0.0, 0.0]; triangles.positions.len()],
                false,
            ),
        };

    // Re-verify LOD pointers did not change mid-copy.
    if reader.read_u64(field) != Some(render)
        || reader.read_tarray_header(render) != Some(lods)
        || reader.read_u64(slot) != Some(lod)
        || skeletal_buffers(reader, lod) != Some(buffers)
    {
        return None;
    }

    let inv_bind_matrices = read_skeletal_ref_bases_inv_matrix(reader, mesh);
    let material_ptrs = read_skeletal_mesh_materials(reader, mesh);

    Some(SkeletalMeshData {
        triangles,
        joints,
        weights,
        inv_bind_matrices,
        material_ptrs,
        has_skin_weights,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SliceMemory;

    #[test]
    fn skeletal_mesh_extracts_packed_tangents_and_falls_back_to_mikkt_uv_tangents() {
        const BASE: u64 = 0x30_0000;
        const MESH: u64 = BASE;
        const RENDER_DATA: u64 = BASE + 0x600;
        const LOD_ARR: u64 = BASE + 0x640;
        const LOD: u64 = BASE + 0x700;
        const IDX_BUF: u64 = BASE + 0x980;
        const POS_STOR: u64 = BASE + 0xA00;
        const POS_DATA: u64 = BASE + 0xA40;
        const IDX_DATA: u64 = BASE + 0xAA0;
        const TAN_STOR: u64 = BASE + 0xB00;
        const TAN_DATA: u64 = BASE + 0xB40;
        const UV_STOR: u64 = BASE + 0xC00;
        const UV_DATA: u64 = BASE + 0xC40;

        let build = |with_packed_tangents: bool| -> Vec<u8> {
            let mut buf = vec![0u8; 0x1000];
            let mut put = |addr: u64, bytes: &[u8]| {
                let off = (addr - BASE) as usize;
                buf[off..off + bytes.len()].copy_from_slice(bytes);
            };
            put(MESH + SKELETAL_RENDER_DATA, &RENDER_DATA.to_le_bytes());
            put(RENDER_DATA, &LOD_ARR.to_le_bytes());
            put(RENDER_DATA + 8, &1i32.to_le_bytes());
            put(RENDER_DATA + 12, &1i32.to_le_bytes());
            put(LOD_ARR, &LOD.to_le_bytes());

            let positions: [[f32; 3]; 3] = [[0.0, 0.0, 10.0], [10.0, 0.0, 10.0], [0.0, 0.0, 0.0]];
            for (i, p) in positions.iter().enumerate() {
                for k in 0..3 {
                    put(POS_DATA + (i * 12 + k * 4) as u64, &p[k].to_le_bytes());
                }
            }
            for (i, idx) in [0u16, 1, 2].iter().enumerate() {
                put(IDX_DATA + (i * 2) as u64, &idx.to_le_bytes());
            }
            put(POS_STOR + 0x10, &POS_DATA.to_le_bytes());
            put(POS_STOR + 0x18, &3i32.to_le_bytes());
            put(LOD + SKELETAL_POSITIONS - 8, &POS_STOR.to_le_bytes());
            put(LOD + SKELETAL_POSITIONS, &POS_DATA.to_le_bytes());
            put(LOD + SKELETAL_POSITION_STRIDE, &12i32.to_le_bytes());
            put(LOD + SKELETAL_POSITION_COUNT, &3i32.to_le_bytes());

            put(LOD + SKELETAL_INDEX_STRIDE, &[2u8]);
            put(LOD + SKELETAL_INDEX_BUFFER, &IDX_BUF.to_le_bytes());
            put(IDX_BUF + SKELETAL_INDEX_DATA, &IDX_DATA.to_le_bytes());
            put(IDX_BUF + SKELETAL_INDEX_COUNT, &3i32.to_le_bytes());
            put(IDX_BUF + SKELETAL_INDEX_CPU_ACCESS, &[1u8]);

            put(LOD + SKELETAL_SMVB_NUM_VERTICES, &3i32.to_le_bytes());
            let uvs: [[f32; 2]; 3] = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
            for (i, uv) in uvs.iter().enumerate() {
                put(UV_DATA + (i * 8) as u64, &uv[0].to_le_bytes());
                put(UV_DATA + (i * 8 + 4) as u64, &uv[1].to_le_bytes());
            }
            put(UV_STOR + 0x10, &UV_DATA.to_le_bytes());
            put(UV_STOR + 0x18, &3i32.to_le_bytes());
            put(LOD + SKELETAL_SMVB_TEXCOORD_STORAGE, &UV_STOR.to_le_bytes());
            put(LOD + SKELETAL_SMVB_TEXCOORD_PTR, &UV_DATA.to_le_bytes());
            put(LOD + SKELETAL_SMVB_NUM_TEXCOORDS, &1i32.to_le_bytes());
            put(LOD + SKELETAL_SMVB_FULL_PRECISION_UVS, &[1u8]);

            if with_packed_tangents {
                // TangentX = (+1, 0, 0), TangentZ = (0, -1, 0), TangentZ.w = -127 (-1.0 handedness)
                let mut raw8 = Vec::new();
                for _ in 0..3 {
                    raw8.extend_from_slice(&[127u8, 0, 0, 0, 0, (-127i8) as u8, 0, (-127i8) as u8]);
                }
                put(TAN_DATA, &raw8);
                put(TAN_STOR + 0x10, &TAN_DATA.to_le_bytes());
                put(TAN_STOR + 0x18, &3i32.to_le_bytes());
                put(LOD + SKELETAL_SMVB_TANGENTS_STORAGE, &TAN_STOR.to_le_bytes());
                put(LOD + SKELETAL_SMVB_TANGENTS_PTR, &TAN_DATA.to_le_bytes());
            }
            buf
        };

        // 1. Packed UE5 TangentX + TangentZ.w path
        let buf_packed = build(true);
        let skel_packed = skeletal_mesh_skinned_data(&SliceMemory::new(BASE, &buf_packed), MESH)
            .expect("skeletal packed tangents");
        assert_eq!(skel_packed.triangles.tangents.len(), 3);
        for t in &skel_packed.triangles.tangents {
            assert!((t[0] - 1.0).abs() < 1e-4 && t[1].abs() < 1e-4 && t[2].abs() < 1e-4, "t={t:?}");
            assert_eq!(t[3], -1.0);
        }

        // 2. Fallback MikkTSpace UV-aligned path when tangents_ptr == 0
        let buf_fb = build(false);
        let skel_fb = skeletal_mesh_skinned_data(&SliceMemory::new(BASE, &buf_fb), MESH)
            .expect("skeletal fallback tangents");
        assert_eq!(skel_fb.triangles.tangents.len(), 3);
        for t in &skel_fb.triangles.tangents {
            assert!((t[0] - 1.0).abs() < 1e-4 && t[1].abs() < 1e-4 && t[2].abs() < 1e-4, "t={t:?}");
            let len_sq = t[0] * t[0] + t[1] * t[1] + t[2] * t[2];
            assert!((len_sq - 1.0).abs() < 1e-4);
            assert_eq!(t[3].abs(), 1.0);
        }
    }
}
