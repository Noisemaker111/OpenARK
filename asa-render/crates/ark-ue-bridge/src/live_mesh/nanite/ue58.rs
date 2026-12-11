//! See `super` module documentation for the UE 5.8.3 Nanite decoder overview.

use super::super::f16_to_f32;
use super::{format::*, hierarchy::*};

/// Binary-verified UE 5.8.3 `FPageDiskHeader` (`20` bytes = `5 x u32`, `NaniteTranscode.usf`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Ue58PageDiskHeader {
    pub(crate) num_clusters: u32,
    pub(crate) num_raw_float4s: u32,
    pub(crate) num_vertex_refs: u32,
    pub(crate) strip_bitmask_offset: u32,
    pub(crate) vertex_ref_bitmask_offset: u32,
}

impl Ue58PageDiskHeader {
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, NaniteDecodeError> {
        if bytes.len() < offsets::UE58_PAGE_DISK_HEADER_SIZE {
            return Err(NaniteDecodeError::TruncatedHeader("UE58 FPageDiskHeader"));
        }
        let num_clusters = rd_u32(bytes, 0x00).unwrap_or(0);
        if num_clusters == 0 || (num_clusters as usize) > offsets::NANITE_MAX_CLUSTERS_PER_PAGE {
            return Err(NaniteDecodeError::InvalidClusterCount(num_clusters));
        }
        Ok(Self {
            num_clusters,
            num_raw_float4s: rd_u32(bytes, 0x04).unwrap_or(0),
            num_vertex_refs: rd_u32(bytes, 0x08).unwrap_or(0),
            strip_bitmask_offset: rd_u32(bytes, 0x0C).unwrap_or(0),
            vertex_ref_bitmask_offset: rd_u32(bytes, 0x10).unwrap_or(0),
        })
    }
}

/// Binary-verified UE 5.8.3 `FClusterDiskHeader` (`40` bytes = `10 x u32`, `NaniteTranscode.usf`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Ue58ClusterDiskHeader {
    pub(crate) decode_info_offset: u32,
    pub(crate) index_data_offset: u32,
    pub(crate) page_cluster_map_offset: u32,
    pub(crate) vertex_ref_data_offset: u32,
    pub(crate) low_bytes_data_offset: u32,
    pub(crate) mid_bytes_data_offset: u32,
    pub(crate) high_bytes_data_offset: u32,
    pub(crate) num_vertex_refs: u32,
    pub(crate) num_prev_ref_vertices_before_dwords: u32,
    pub(crate) num_prev_new_vertices_before_dwords: u32,
}

impl Ue58ClusterDiskHeader {
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, NaniteDecodeError> {
        if bytes.len() < offsets::UE58_CLUSTER_DISK_HEADER_SIZE {
            return Err(NaniteDecodeError::TruncatedHeader("UE58 FClusterDiskHeader"));
        }
        Ok(Self {
            decode_info_offset: rd_u32(bytes, 0x00).unwrap_or(0),
            index_data_offset: rd_u32(bytes, 0x04).unwrap_or(0),
            page_cluster_map_offset: rd_u32(bytes, 0x08).unwrap_or(0),
            vertex_ref_data_offset: rd_u32(bytes, 0x0C).unwrap_or(0),
            low_bytes_data_offset: rd_u32(bytes, 0x10).unwrap_or(0),
            mid_bytes_data_offset: rd_u32(bytes, 0x14).unwrap_or(0),
            high_bytes_data_offset: rd_u32(bytes, 0x18).unwrap_or(0),
            num_vertex_refs: rd_u32(bytes, 0x1C).unwrap_or(0),
            num_prev_ref_vertices_before_dwords: rd_u32(bytes, 0x20).unwrap_or(0),
            num_prev_new_vertices_before_dwords: rd_u32(bytes, 0x24).unwrap_or(0),
        })
    }
}

/// Extra UE 5.8.3 `FPackedCluster` fields not stored in [`PackedClusterHeader`].
///
/// Stripe 6 (`w[24..28]`, UE 5.5+; curve word UE 5.8+) is verified against CUE4Parse
/// `FCluster` (FabianFG/CUE4Parse `master`, UE 5.8 branch), which mirrors
/// `NaniteDefinitions.h`/`NaniteDataDecode.ush`:
/// - `w[24]`: `ExtendedDataOffset` (22b @0) | `ExtendedDataNum` (10b @22)
/// - `w[25]`: `BrickDataOffset` (22b @0) | `BrickDataNum` (10b @22); for curve clusters
///   aliased as `CurveSkinningIndex` (low 16b) / `CurveFadingIndex` (`BrickDataNum`),
///   since curve and voxel clusters are mutually exclusive.
/// - `w[26]` (UE 5.8): `NumCurves` (8b @0) | `NumPointsPerCurve` (8b @8) |
///   `CurveRadiusScale = Unpack10F` (10b @16) | `CurveRadiusBits` (4b @26) |
///   `bHasCurveRadius` (1b @30, only when `NumCurves > 0`).
/// - `w[27]`: `ParentLODError` (f16 low) | `ParentSphereBoundRadius` (f16 high).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Ue58ClusterExtras {
    pub(crate) color_mode: u32,
    pub(crate) has_curve_radius: bool,
    pub(crate) curve_radius_bits: u32,
    pub(crate) num_curves: u32,
    pub(crate) num_points_per_curve: u32,
    pub(crate) curve_radius_scale: f32,
    pub(crate) extended_data_offset: u32,
    pub(crate) extended_data_num: u32,
    pub(crate) brick_data_offset: u32,
    pub(crate) brick_data_num: u32,
    pub(crate) parent_lod_error: f32,
    pub(crate) parent_sphere_bound_radius: f32,
}

/// UE 5.8.3 `FPackedCluster` kind (CUE4Parse `FCluster`, UE 5.8: `bCurve = NumCurves > 0`,
/// `bVoxel = NumTris == 0 && NumCurves == 0`; curve and voxel are mutually exclusive).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ue58ClusterKind {
    /// Ordinary strip-triangle cluster (`NumTris > 0`, `NumCurves == 0`).
    Triangle,
    /// Nanite curve cluster (`NumCurves > 0`): vertices are curve control points,
    /// tessellated into ribbons by UE's vertex shader — no strip triangles.
    Curve,
    /// Nanite foliage voxel cluster (`NumTris == 0 && NumCurves == 0`, UE 5.5+):
    /// vertices are occupied cells of `4x4x4` [`Ue58Brick`]s, `PosBits == 0`.
    Voxel,
}

/// Classifies a UE 5.8.3 cluster from its packed `NumTris` / `NumCurves` fields
/// (CUE4Parse `FCluster` UE 5.8 semantics, see [`Ue58ClusterKind`]).
#[inline]
pub const fn ue58_cluster_kind(num_tris: u32, num_curves: u32) -> Ue58ClusterKind {
    if num_curves > 0 {
        Ue58ClusterKind::Curve
    } else if num_tris == 0 {
        Ue58ClusterKind::Voxel
    } else {
        Ue58ClusterKind::Triangle
    }
}

/// UE `Unpack10F`: reinterprets a 10-bit value as the low bits of an `f16`
/// (`(v << 5) & 0x7FE0`, CUE4Parse `NaniteUtils::Unpack10F`).
#[inline]
pub(crate) fn unpack10f(v: u32) -> f32 {
    f16_to_f32(((v << 5) & 0x7FE0) as u16)
}

/// One UE 5.5+ Nanite voxel brick (`20` bytes, CUE4Parse `FBrick` layout):
/// a `4x4x4` cell block whose occupied cells map to consecutive cluster vertices
/// starting at `vert_offset`. `start_pos` components are raw unsigned 19-bit
/// quantized coordinates (mirroring CUE4Parse, which does not sign-extend);
/// UE's shader-side cell size/orientation is not yet verified against
/// `NaniteDataDecode.ush`, so voxel tessellation stays fail-closed (vertex-only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ue58Brick {
    /// `u64` occupancy mask over the `4x4x4` grid (bit-reversed cell order).
    pub reverse_brick_bits: u64,
    /// Cells per axis (`1..=4` each): 2-bit fields at `z` bits 0/2/4, plus 1.
    pub brick_max: [u32; 3],
    /// Raw 19-bit quantized brick origin: x = `z` bits 6..25, y = `zw` bits 25..44,
    /// z = `w` bits 12..31.
    pub start_pos: [u32; 3],
    /// First cluster vertex occupied by this brick (low 16b of last word).
    pub vert_offset: u32,
    /// Bone index for skinned voxel meshes (high 16b of last word).
    pub bone_index: u32,
}

impl Ue58Brick {
    /// Parses one `20`-byte `FBrick` (CUE4Parse `FBrick` field-for-field).
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < offsets::UE58_FBRICK_SIZE {
            return None;
        }
        let lo = rd_u32(bytes, 0x08)?;
        let hi = rd_u32(bytes, 0x0C)?;
        let zw = (u64::from(hi) << 32) | u64::from(lo);
        let offset_index = rd_u32(bytes, 0x10)?;
        Some(Self {
            reverse_brick_bits: (u64::from(rd_u32(bytes, 0x04)?) << 32) | u64::from(rd_u32(bytes, 0x00)?),
            brick_max: [bfe_u32(lo, 2, 0) + 1, bfe_u32(lo, 2, 2) + 1, bfe_u32(lo, 2, 4) + 1],
            start_pos: [bfe_u32(lo, 19, 6), ((zw >> 25) & 0x7_FFFF) as u32, bfe_u32(hi, 19, 12)],
            vert_offset: offset_index & 0xFFFF,
            bone_index: offset_index >> 16,
        })
    }

    /// Number of occupied voxels in this brick (`popcount(ReverseBrickBits)`).
    #[inline]
    pub const fn occupied_count(&self) -> u32 {
        self.reverse_brick_bits.count_ones()
    }
}

/// Parses `brick_data_num` [`Ue58Brick`]s from a UE 5.8.3 disk page. `brick_data_offset`
/// is a dword offset from the GPU page header (`FPageHeader` at
/// `gpu_page_header_offset`), matching `MaterialTableOffset` semantics; each brick is
/// [`offsets::UE58_FBRICK_SIZE`] bytes. Fail-closed: stops at the first out-of-bounds
/// brick and caps the count to bytes actually present (never panics, never fabricates).
pub fn parse_ue58_bricks(
    disk: &[u8],
    gpu_page_header_offset: usize,
    brick_data_offset: u32,
    brick_data_num: u32,
) -> Vec<Ue58Brick> {
    let base = gpu_page_header_offset.saturating_add((brick_data_offset as usize).saturating_mul(4));
    let available = disk.len().saturating_sub(base) / offsets::UE58_FBRICK_SIZE;
    let count = (brick_data_num as usize).min(available);
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let off = base + i * offsets::UE58_FBRICK_SIZE;
        match Ue58Brick::parse(&disk[off..off + offsets::UE58_FBRICK_SIZE]) {
            Some(brick) => out.push(brick),
            None => break,
        }
    }
    out
}

/// Detects whether `disk` (the payload immediately following `FFixupChunk`) uses the live
/// UE 5.8.3 disk page format (`20 B FPageDiskHeader + N*40 B FClusterDiskHeader + 16 B FPageHeader
/// + N*128 B SOA FPackedCluster`) vs the legacy 28 B / 44 B / 64 B synthetic test layout.
pub(crate) fn is_ue58_disk_page(disk: &[u8]) -> bool {
    if disk.len() < offsets::UE58_PAGE_DISK_HEADER_SIZE {
        return false;
    }
    let Some(n_u32) = rd_u32(disk, 0) else {
        return false;
    };
    let n = n_u32 as usize;
    if n == 0 || n > offsets::NANITE_MAX_CLUSTERS_PER_PAGE {
        return false;
    }
    let num_raw_f4 = rd_u32(disk, 4).unwrap_or(0) as usize;
    if num_raw_f4 < 1 + 8 * n {
        return false;
    }
    let Some(raw_f4_off) =
        offsets::UE58_PAGE_DISK_HEADER_SIZE.checked_add(n.saturating_mul(offsets::UE58_CLUSTER_DISK_HEADER_SIZE))
    else {
        return false;
    };
    let Some(raw_f4_end) = raw_f4_off
        .checked_add(offsets::UE58_PAGE_GPU_HEADER_SIZE)
        .and_then(|v| v.checked_add(n.saturating_mul(offsets::UE58_PACKED_CLUSTER_SIZE)))
    else {
        return false;
    };
    if raw_f4_end > disk.len() {
        return false;
    }
    if rd_u32(disk, raw_f4_off) != Some(n_u32) {
        return false;
    }
    let strip_off = rd_u32(disk, 12).unwrap_or(0) as usize;
    let vref_bm_off = rd_u32(disk, 16).unwrap_or(0) as usize;
    strip_off.saturating_add(n * offsets::UE58_STRIP_BITMASK_STRIDE) <= disk.len()
        && vref_bm_off.saturating_add(n * offsets::UE58_VERTEX_REF_BITMASK_STRIDE) <= disk.len()
}

#[inline]
pub(crate) fn bfe_u32(data: u32, size: u32, offset: u32) -> u32 {
    let s = size & 31;
    let o = offset & 31;
    (data >> o) & ((1u32 << s) - 1)
}

#[inline]
pub(crate) fn bfe_i32(data: u32, size: u32, offset: u32) -> i32 {
    let s = size & 31;
    let o = offset & 31;
    let shift = (32 - s) & 31;
    let val = ((data >> o) & ((1u32 << s) - 1)) as i32;
    (val << shift) >> shift
}

/// Unpacks one UE 5.8.3 `FPackedCluster` (`8 x uint4` = 32 dwords) matching `NaniteDataDecode.ush`.
pub(crate) fn unpack_ue58_cluster(
    w: [u32; 32],
    default_pos_prec: i32,
    default_norm_prec: i32,
) -> (PackedClusterHeader, Ue58ClusterExtras) {
    let num_verts = bfe_u32(w[0], 14, 0);
    let position_offset = bfe_u32(w[0], 18, 14);
    let num_tris = bfe_u32(w[1], 8, 0);
    let index_offset = bfe_u32(w[1], 24, 8);

    let color_min = w[2].to_le_bytes();
    let color_bits = [
        (w[3] & 0xF) as u8,
        ((w[3] >> 4) & 0xF) as u8,
        ((w[3] >> 8) & 0xF) as u8,
        ((w[3] >> 12) & 0xF) as u8,
    ];
    let group_index = w[3] >> 16;

    let pos_start = [w[4] as i32, w[5] as i32, w[6] as i32];
    let bits_per_index = bfe_u32(w[7], 3, 0) + 1;
    let pos_prec_encoded = bfe_u32(w[7], 6, 3) as i32;
    let pos_precision = if w[7] == 0 {
        default_pos_prec
    } else {
        pos_prec_encoded + offsets::NANITE_MIN_POSITION_PRECISION
    };
    let pos_bits = [bfe_u32(w[7], 5, 9), bfe_u32(w[7], 5, 14), bfe_u32(w[7], 5, 19)];
    let norm_raw = bfe_u32(w[7], 4, 24);
    let normal_precision = if norm_raw == 0 {
        default_norm_prec.clamp(0, offsets::NANITE_MAX_NORMAL_QUANTIZATION_BITS as i32) as u32
    } else {
        norm_raw.min(offsets::NANITE_MAX_NORMAL_QUANTIZATION_BITS)
    };
    let tangent_precision = bfe_u32(w[7], 4, 28).min(offsets::NANITE_MAX_TANGENT_QUANTIZATION_BITS);

    let lod_bounds = [
        f32::from_bits(w[8]),
        f32::from_bits(w[9]),
        f32::from_bits(w[10]),
        f32::from_bits(w[11]),
    ];
    let box_center = [f32::from_bits(w[12]), f32::from_bits(w[13]), f32::from_bits(w[14])];
    let lod_error = f16_to_f32((w[15] & 0xFFFF) as u16);
    let edge_length = f16_to_f32(((w[15] >> 16) & 0xFFFF) as u16);
    let box_extent = [f32::from_bits(w[16]), f32::from_bits(w[17]), f32::from_bits(w[18])];
    let bounds_radius = if lod_bounds[3].is_finite() && lod_bounds[3] > 0.0 {
        lod_bounds[3]
    } else {
        (box_extent[0] * box_extent[0] + box_extent[1] * box_extent[1] + box_extent[2] * box_extent[2]).sqrt()
    };
    let flags = bfe_u32(w[19], 4, 0);

    let attribute_offset = bfe_u32(w[20], 22, 0);
    let bits_per_attribute = bfe_u32(w[20], 10, 22);
    let has_tangents = bfe_u32(w[21], 1, 22) != 0;
    let num_uvs = bfe_u32(w[21], 3, 24).min(offsets::NANITE_MAX_TEXCOORDS as u32);
    let color_mode = bfe_u32(w[21], 1, 27);
    let material_encoding = w[23];

    // Stripe 6 (UE 5.5+ voxel/extended data; UE 5.8 curve word) — see `Ue58ClusterExtras`.
    let extended_data_offset = bfe_u32(w[24], 22, 0);
    let extended_data_num = bfe_u32(w[24], 10, 22);
    let brick_data_offset = bfe_u32(w[25], 22, 0);
    let brick_data_num = bfe_u32(w[25], 10, 22);
    let num_curves = bfe_u32(w[26], 8, 0);
    let num_points_per_curve = bfe_u32(w[26], 8, 8);
    let curve_radius_scale = unpack10f(bfe_u32(w[26], 10, 16));
    let curve_radius_bits = bfe_u32(w[26], 4, 26);
    let has_curve_radius = bfe_u32(w[26], 1, 30) != 0 && num_curves > 0;
    let parent_lod_error = f16_to_f32((w[27] & 0xFFFF) as u16);
    let parent_sphere_bound_radius = f16_to_f32(((w[27] >> 16) & 0xFFFF) as u16);

    let hdr = PackedClusterHeader {
        num_verts,
        position_offset,
        num_tris,
        index_offset,
        color_min,
        color_bits,
        group_index,
        pos_start,
        bits_per_index,
        pos_precision,
        pos_bits,
        normal_precision,
        tangent_precision,
        bounds_center: box_center,
        bounds_radius,
        lod_error,
        edge_length,
        flags,
        attribute_offset,
        bits_per_attribute,
        num_uvs,
        has_tangents,
        use_strip_indices: true,
        material_encoding,
    };
    let extras = Ue58ClusterExtras {
        color_mode,
        has_curve_radius,
        curve_radius_bits,
        num_curves,
        num_points_per_curve,
        curve_radius_scale,
        extended_data_offset,
        extended_data_num,
        brick_data_offset,
        brick_data_num,
        parent_lod_error,
        parent_sphere_bound_radius,
    };
    (hdr, extras)
}

/// Decodes a UE 5.8.3 custom-float UV component (`NaniteAttributeDecode.ush::DecodeUVFloat`).
#[inline]
pub fn decode_ue58_uv_float(encoded: u32, mantissa_bits: u32) -> f32 {
    let total_bits = offsets::UE58_UV_FLOAT_EXPONENT_BITS.saturating_add(mantissa_bits);
    let mask = if total_bits >= 32 {
        u32::MAX
    } else {
        (1u32 << total_bits) - 1
    };
    let neg = encoded <= mask;
    let exp_mant = (if neg { !encoded } else { encoded }) & mask;
    let shift = 23u32.saturating_sub(mantissa_bits);
    let mut result = f32::from_bits(0x3F00_0000u32.wrapping_add(exp_mant << shift));
    result = (result * 2.0 - 1.0).min(result);
    let val = if neg { -result } else { result };
    if val.is_finite() {
        val
    } else {
        0.0
    }
}

/// Reads an unaligned 32-bit word from `bytes` at `base + bit_offset` (supporting negative
/// `bit_offset`, matching `NaniteTranscode.usf::ReadUnalignedDword`).
#[inline]
pub(crate) fn read_unaligned_dword_signed(bytes: &[u8], base: usize, bit_offset: i32) -> u32 {
    let byte_addr = base as isize + ((bit_offset >> 3) as isize);
    let aligned = byte_addr & !3isize;
    let shift = ((((byte_addr & 3) as u32) << 3) | ((bit_offset & 7) as u32)) & 31;
    let rd = |off: isize| -> u32 {
        let mut tmp = [0u8; 4];
        for i in 0..4isize {
            let p = off + i;
            if p >= 0 && (p as usize) < bytes.len() {
                tmp[i as usize] = bytes[p as usize];
            }
        }
        u32::from_le_bytes(tmp)
    };
    let lo = rd(aligned);
    let hi = rd(aligned + 4);
    if shift == 0 {
        lo
    } else {
        (lo >> shift) | (hi << (32 - shift))
    }
}

/// Exact UE 5.8.3 strip index decoder matching `NaniteTranscode.usf::UnpackStripIndices`.
pub(crate) fn unpack_ue58_strip_indices(
    disk: &[u8],
    strip_bitmask_offset: usize,
    index_data_offset: usize,
    num_prev_ref_before: u32,
    num_prev_new_before: u32,
    cluster_idx: usize,
    tri_idx: u32,
) -> Result<[u32; 3], NaniteDecodeError> {
    let dword_idx = tri_idx >> 5;
    let bit_idx = tri_idx & 31;
    let bm_off = strip_bitmask_offset.saturating_add((cluster_idx * 4 + dword_idx as usize) * 12);
    let s_mask = rd_u32(disk, bm_off).ok_or(NaniteDecodeError::InvalidOffset {
        field: "StripBitmaskOffset",
        offset: bm_off,
        limit: disk.len(),
    })?;
    let l_mask = rd_u32(disk, bm_off + 4).unwrap_or(0);
    let w_mask = rd_u32(disk, bm_off + 8).unwrap_or(0);
    let sl_mask = s_mask & l_mask;
    let head_ref_mask = (sl_mask | !s_mask) & w_mask;

    let prev_bits_mask = (1u32 << bit_idx).wrapping_sub(1);
    let prev_ref_before = if dword_idx != 0 {
        bfe_u32(num_prev_ref_before, 10, dword_idx * 10 - 10)
    } else {
        0
    };
    let prev_new_before = if dword_idx != 0 {
        bfe_u32(num_prev_new_before, 10, dword_idx * 10 - 10)
    } else {
        0
    };

    let cur_prev_ref = (((sl_mask & prev_bits_mask).count_ones() << 1) + (w_mask & prev_bits_mask).count_ones()) as i32;
    let cur_prev_new = (((s_mask & prev_bits_mask).count_ones() << 1) + bit_idx) as i32 - cur_prev_ref;

    let num_prev_ref = prev_ref_before as i32 + cur_prev_ref;
    let num_prev_new = prev_new_before as i32 + cur_prev_new;

    let is_start = bfe_i32(s_mask, 1, bit_idx); // -1 or 0
    let is_left = bfe_i32(l_mask, 1, bit_idx);
    let is_ref = bfe_i32(w_mask, 1, bit_idx);

    let base_vertex = (num_prev_new as u32).wrapping_sub(1);
    let mut index_data = read_unaligned_dword_signed(disk, index_data_offset, (num_prev_ref + !is_start) * 5);

    if is_start != 0 || bit_idx == 0 {
        let minus_num_refs = (is_left << 1) + is_ref;
        let mut next_v = num_prev_new as u32;
        let mut out = [0u32; 3];
        if minus_num_refs <= -1 {
            out[0] = base_vertex.wrapping_sub(index_data & 31);
            index_data >>= 5;
        } else {
            out[0] = next_v;
            next_v = next_v.wrapping_add(1);
        }
        if minus_num_refs <= -2 {
            out[1] = base_vertex.wrapping_sub(index_data & 31);
            index_data >>= 5;
        } else {
            out[1] = next_v;
            next_v = next_v.wrapping_add(1);
        }
        if minus_num_refs <= -3 {
            out[2] = base_vertex.wrapping_sub(index_data & 31);
        } else {
            out[2] = next_v;
        }
        Ok(out)
    } else {
        let prev_bit_idx = bit_idx - 1;
        let is_prev_start = bfe_i32(s_mask, 1, prev_bit_idx);
        let is_prev_head_ref = bfe_i32(head_ref_mask, 1, prev_bit_idx);
        let num_prev_new_in_tri = is_prev_start
            & (3i32 - (((bfe_u32(l_mask, 1, prev_bit_idx) << 1) | bfe_u32(w_mask, 1, prev_bit_idx)) as i32));

        let mut out = [0u32; 3];
        out[1] = (base_vertex as i32 + (is_prev_head_ref & (num_prev_new_in_tri - (index_data & 31) as i32))) as u32;
        out[2] = (num_prev_new + (is_ref & (-1 - bfe_u32(index_data, 5, 5) as i32))) as u32;

        let search_mask = s_mask | (l_mask ^ (is_left as u32));
        let found_bits = search_mask & prev_bits_mask;
        let found_bit_idx = if found_bits != 0 {
            31 - found_bits.leading_zeros()
        } else {
            0
        };
        let is_found_s = bfe_i32(s_mask, 1, found_bit_idx);

        let found_prev_mask = (1u32 << found_bit_idx).wrapping_sub(1);
        let found_cur_ref =
            (((sl_mask & found_prev_mask).count_ones() << 1) + (w_mask & found_prev_mask).count_ones()) as i32;
        let found_cur_new = (((s_mask & found_prev_mask).count_ones() << 1) + found_bit_idx) as i32 - found_cur_ref;

        let found_num_prev_new = prev_new_before as i32 + found_cur_new;
        let found_num_prev_ref = prev_ref_before as i32 + found_cur_ref;

        let found_num_refs = (bfe_u32(l_mask, 1, found_bit_idx) << 1) + bfe_u32(w_mask, 1, found_bit_idx);
        let is_before_found_ref = if found_bit_idx > 0 {
            bfe_u32(head_ref_mask, 1, found_bit_idx - 1)
        } else {
            0
        };

        let read_offset = if is_found_s != 0 { is_left } else { 1 };
        let found_idx_data =
            read_unaligned_dword_signed(disk, index_data_offset, (found_num_prev_ref - read_offset) * 5);
        let found_index = ((found_num_prev_new - 1) as u32).wrapping_sub(bfe_u32(found_idx_data, 5, 0));

        let cond = if is_found_s != 0 {
            (found_num_refs as i32) >= 1 - is_left
        } else {
            is_before_found_ref != 0
        };
        let found_new_v = found_num_prev_new
            + if is_found_s != 0 {
                is_left & i32::from(found_num_refs == 0)
            } else {
                -1
            };
        out[0] = if cond { found_index } else { found_new_v as u32 };

        if is_left != 0 {
            out.swap(1, 2);
        }
        Ok(out)
    }
}
