//! See `super` module documentation for the UE 5.8.3 Nanite decoder overview.

use super::{format::*, hierarchy::*};

/// Zero-`unsafe`, bounds-checked LSB-first bitstream reader supporting unaligned cross-word reads.
#[derive(Debug, Clone)]
pub struct BitReader<'a> {
    pub(crate) bytes: &'a [u8],
    pub(crate) bit_pos: usize,
    pub(crate) total_bits: usize,
}

impl<'a> BitReader<'a> {
    #[inline]
    pub const fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            bit_pos: 0,
            total_bits: bytes.len().saturating_mul(8),
        }
    }

    #[inline]
    pub const fn new_at_bit(bytes: &'a [u8], bit_pos: usize) -> Self {
        Self {
            bytes,
            bit_pos,
            total_bits: bytes.len().saturating_mul(8),
        }
    }

    #[inline]
    pub const fn bit_pos(&self) -> usize {
        self.bit_pos
    }

    #[inline]
    pub const fn bits_remaining(&self) -> usize {
        self.total_bits.saturating_sub(self.bit_pos)
    }

    #[inline]
    pub fn seek_bit(&mut self, bit_pos: usize) -> Result<(), NaniteDecodeError> {
        if bit_pos > self.total_bits {
            return Err(NaniteDecodeError::BitStreamEof {
                bit_pos,
                requested: 0,
                total_bits: self.total_bits,
            });
        }
        self.bit_pos = bit_pos;
        Ok(())
    }

    /// Reads `count` unsigned LSB-first bits (`0..=32`) across arbitrary byte/word boundaries.
    #[inline]
    pub fn read_bits(&mut self, count: u32) -> Result<u32, NaniteDecodeError> {
        if count == 0 {
            return Ok(0);
        }
        if count > 32 {
            return Err(NaniteDecodeError::InvalidBitWidth(count));
        }
        let end_bit = self
            .bit_pos
            .checked_add(count as usize)
            .ok_or(NaniteDecodeError::BitStreamEof {
                bit_pos: self.bit_pos,
                requested: count,
                total_bits: self.total_bits,
            })?;
        if end_bit > self.total_bits {
            return Err(NaniteDecodeError::BitStreamEof {
                bit_pos: self.bit_pos,
                requested: count,
                total_bits: self.total_bits,
            });
        }

        let byte_idx = self.bit_pos >> 3;
        let bit_shift = (self.bit_pos & 7) as u32;
        let needed_bytes = ((bit_shift + count + 7) >> 3) as usize;

        let mut accum = 0u64;
        for i in 0..needed_bytes {
            accum |= u64::from(self.bytes[byte_idx + i]) << (i * 8);
        }
        let shifted = accum >> bit_shift;
        let mask = if count == 32 {
            u64::from(u32::MAX)
        } else {
            (1u64 << count) - 1
        };
        self.bit_pos = end_bit;
        Ok((shifted & mask) as u32)
    }

    /// Reads a single bit as `bool`.
    #[inline]
    pub fn read_bit(&mut self) -> Result<bool, NaniteDecodeError> {
        Ok(self.read_bits(1)? != 0)
    }

    /// Reads a two's-complement signed `count`-bit integer (`1..=32`).
    #[inline]
    pub fn read_signed_bits(&mut self, count: u32) -> Result<i32, NaniteDecodeError> {
        if count == 0 {
            return Ok(0);
        }
        let raw = self.read_bits(count)?;
        if count == 32 {
            Ok(raw as i32)
        } else {
            let sign_bit = 1u32 << (count - 1);
            if (raw & sign_bit) != 0 {
                Ok((raw | !((1u32 << count) - 1)) as i32)
            } else {
                Ok(raw as i32)
            }
        }
    }

    /// Reads a ZigZag-encoded signed integer (`0 -> 0, 1 -> -1, 2 -> 1, 3 -> -2, ...`).
    #[inline]
    pub fn read_zigzag(&mut self, count: u32) -> Result<i32, NaniteDecodeError> {
        let raw = self.read_bits(count)?;
        Ok(zigzag_decode(raw))
    }

    /// Aligns the cursor forward to the next 32-bit dword boundary.
    #[inline]
    pub fn align_to_dword(&mut self) {
        let rem = self.bit_pos & 31;
        if rem != 0 {
            self.bit_pos = (self.bit_pos + (32 - rem)).min(self.total_bits);
        }
    }
}

/// Decodes an unsigned ZigZag value (`(v >> 1) ^ -(v & 1)`).
#[inline]
pub const fn zigzag_decode(raw: u32) -> i32 {
    ((raw >> 1) as i32) ^ (-((raw & 1) as i32))
}

/// Encodes a signed integer into ZigZag representation (useful for delta codecs and tests).
#[inline]
pub const fn zigzag_encode(val: i32) -> u32 {
    ((val << 1) ^ (val >> 31)) as u32
}

// ---------------------------------------------------------------------------
// Quantized geometry / normal / tangent / UV / material decoders
// ---------------------------------------------------------------------------

/// Dequantizes a Nanite cluster vertex position: `(PosStart + q) * 2^(-PositionPrecision)`.
#[inline]
pub fn dequantize_position(pos_start: [i32; 3], q: [u32; 3], pos_precision: i32) -> [f32; 3] {
    let clamped_prec = pos_precision.clamp(-30, 30);
    let scale = 2.0_f32.powi(-clamped_prec);
    [
        (pos_start[0] as f64 + q[0] as f64) as f32 * scale,
        (pos_start[1] as f64 + q[1] as f64) as f32 * scale,
        (pos_start[2] as f64 + q[2] as f64) as f32 * scale,
    ]
}

/// Decodes a UE5 octahedral-encoded unit normal (`oct_x`, `oct_y` in `0..(1 << bits)`).
///
/// Matches UE5 `NaniteAttributeDecode.ush` (`UnpackNormal` / `OctahedronToUnitVector`).
#[inline]
pub fn decode_octahedral_normal(oct_x: u32, oct_y: u32, bits: u32) -> [f32; 3] {
    if bits == 0 || bits > offsets::NANITE_MAX_NORMAL_QUANTIZATION_BITS {
        return [0.0, 0.0, 1.0];
    }
    let max_val = ((1u32 << bits) - 1) as f32;
    let inv = 2.0 / max_val;
    let u = (oct_x as f32) * inv - 1.0;
    let v = (oct_y as f32) * inv - 1.0;
    let z = 1.0 - u.abs() - v.abs();
    let (x, y) = if z < 0.0 {
        let t = -z;
        (u + if u >= 0.0 { -t } else { t }, v + if v >= 0.0 { -t } else { t })
    } else {
        (u, v)
    };
    let len_sq = x * x + y * y + z * z;
    if len_sq > 1e-12 && len_sq.is_finite() {
        let rcp = len_sq.sqrt().recip();
        [x * rcp, y * rcp, z * rcp]
    } else {
        [0.0, 0.0, 1.0]
    }
}

/// Constructs an arbitrary stable orthonormal tangent `[tx, ty, tz, +1.0]` for a unit normal.
#[inline]
pub fn orthonormal_tangent(normal: [f32; 3]) -> [f32; 4] {
    let up = if normal[2].abs() < 0.999 {
        [0.0f32, 0.0, 1.0]
    } else {
        [1.0f32, 0.0, 0.0]
    };
    // t = normalize(cross(up, normal))
    let tx = up[1] * normal[2] - up[2] * normal[1];
    let ty = up[2] * normal[0] - up[0] * normal[2];
    let tz = up[0] * normal[1] - up[1] * normal[0];
    let len_sq = tx * tx + ty * ty + tz * tz;
    if len_sq > 1e-12 && len_sq.is_finite() {
        let rcp = len_sq.sqrt().recip();
        [tx * rcp, ty * rcp, tz * rcp, 1.0]
    } else {
        [1.0, 0.0, 0.0, 1.0]
    }
}

/// Decodes a UE5 quantized tangent angle + binormal sign around a decoded unit normal.
#[inline]
pub fn decode_tangent_from_normal(
    normal: [f32; 3],
    angle_quantized: u32,
    tangent_bits: u32,
    binormal_sign_negative: bool,
) -> [f32; 4] {
    let base = orthonormal_tangent(normal);
    let sign = if binormal_sign_negative { -1.0 } else { 1.0 };
    if tangent_bits == 0 || tangent_bits > offsets::NANITE_MAX_TANGENT_QUANTIZATION_BITS {
        return [base[0], base[1], base[2], sign];
    }
    // Bitangent = cross(normal, base)
    let bx = normal[1] * base[2] - normal[2] * base[1];
    let by = normal[2] * base[0] - normal[0] * base[2];
    let bz = normal[0] * base[1] - normal[1] * base[0];

    let max_val = (1u32 << tangent_bits) as f32;
    let angle = (angle_quantized as f32 / max_val) * std::f32::consts::TAU;
    let (s, c) = angle.sin_cos();
    let tx = base[0] * c + bx * s;
    let ty = base[1] * c + by * s;
    let tz = base[2] * c + bz * s;
    let len_sq = tx * tx + ty * ty + tz * tz;
    if len_sq > 1e-12 && len_sq.is_finite() {
        let rcp = len_sq.sqrt().recip();
        [tx * rcp, ty * rcp, tz * rcp, sign]
    } else {
        [base[0], base[1], base[2], sign]
    }
}

/// Dequantizes a UE5 gap-encoded `FUVRange` texcoord pair `(qu, qv)`.
#[inline]
pub fn dequantize_uv(range: &UvRange, qu: u32, qv: u32) -> [f32; 2] {
    let adj_u = if qu >= range.gap_start[0] {
        qu.saturating_add(range.gap_length[0])
    } else {
        qu
    };
    let adj_v = if qv >= range.gap_start[1] {
        qv.saturating_add(range.gap_length[1])
    } else {
        qv
    };
    let clamped_prec = range.precision.clamp(-24, 24);
    let scale = 2.0_f32.powi(-clamped_prec);
    let u = (range.min[0] as f64 + adj_u as f64) as f32 * scale;
    let v = (range.min[1] as f64 + adj_v as f64) as f32 * scale;
    [if u.is_finite() { u } else { 0.0 }, if v.is_finite() { v } else { 0.0 }]
}

/// Decodes UE5 cluster material ranges (both fast-path <=3 inline ranges and slow-path table).
pub fn decode_material_ranges(
    cluster_index: usize,
    material_encoding: u32,
    num_tris: u32,
    page_disk_bytes: &[u8],
) -> Result<Vec<NaniteMaterialRange>, NaniteDecodeError> {
    if num_tris == 0 {
        return Ok(Vec::new());
    }
    if material_encoding < offsets::NANITE_MATERIAL_TABLE_SENTINEL {
        // Fast path: up to 3 contiguous ranges packed directly inside MaterialEncoding:
        // bits 0..6: Mat0, 6..12: Mat1, 12..18: Mat2, 18..25: Mat0Len (0 => all tris), 25..32: Mat1Len.
        let mat0 = material_encoding & 0x3F;
        let mat1 = (material_encoding >> 6) & 0x3F;
        let mat2 = (material_encoding >> 12) & 0x3F;
        let len0_raw = (material_encoding >> 18) & 0x7F;
        let len1_raw = (material_encoding >> 25) & 0x7F;

        if len0_raw == 0 || len0_raw >= num_tris {
            return Ok(vec![NaniteMaterialRange {
                tri_start: 0,
                tri_length: num_tris,
                material_slot: mat0,
            }]);
        }

        let mut ranges = Vec::with_capacity(3);
        ranges.push(NaniteMaterialRange {
            tri_start: 0,
            tri_length: len0_raw,
            material_slot: mat0,
        });
        let rem_after_0 = num_tris - len0_raw;
        let len1 = if len1_raw == 0 {
            rem_after_0
        } else {
            len1_raw.min(rem_after_0)
        };
        if len1 > 0 {
            ranges.push(NaniteMaterialRange {
                tri_start: len0_raw,
                tri_length: len1,
                material_slot: mat1,
            });
        }
        let used = len0_raw + len1;
        if used < num_tris {
            ranges.push(NaniteMaterialRange {
                tri_start: used,
                tri_length: num_tris - used,
                material_slot: mat2,
            });
        }
        Ok(ranges)
    } else {
        // Slow path: material table of `FMaterialRange` dwords inside `page_disk_bytes`.
        // bits 0..19: dword offset from page start; bits 19..25: (table_len - 1).
        // Multi-material foliage/tree clusters (trunk + fronds + cut surface, >3 ranges) take
        // this path while single-material rocks use the fast path above. A table offset/length
        // misread must never drop the cluster's real geometry (the old `InvalidMaterialTable`
        // error propagated out of `decode_single_cluster`, losing every such cluster and
        // collapsing the mesh to `Lod0Fallback`); degrade to slot 0 like the UE 5.8.3 path.
        let _ = cluster_index;
        let dword_offset = (material_encoding & 0x0007_FFFF) as usize;
        let table_len = (((material_encoding >> 19) & 0x3F) as usize) + 1;
        let byte_offset = dword_offset.saturating_mul(4);
        let byte_end = byte_offset.saturating_add(table_len.saturating_mul(4));
        let mut ranges = Vec::with_capacity(table_len);
        if byte_end <= page_disk_bytes.len() {
            for i in 0..table_len {
                let entry = rd_u32(page_disk_bytes, byte_offset + i * 4).unwrap_or(0);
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
        Ok(ranges)
    }
}

/// Decodes strip-compressed + delta-referenced triangle indices (UE5 disk strip format).
///
/// Each triangle consumes 3 control bits from `strip_reader` (`is_start`, `is_left`, `is_prev`):
/// - `is_start == true`: reads 3 vertex indices (`v0`, `v1`, `v2`) from `index_reader` using
///   `bits_per_index` for `v0` and ZigZag deltas from `v0` for `v1` and `v2`.
/// - `is_start == false`: reuses 2 vertices of the previous triangle according to `(is_left, is_prev)`
///   and reads 1 ZigZag delta relative to the previous triangle's anchor vertex.
pub fn decode_strip_indices(
    cluster_index: usize,
    strip_bytes: &[u8],
    index_bytes: &[u8],
    num_tris: u32,
    num_verts: u32,
    bits_per_index: u32,
) -> Result<Vec<u32>, NaniteDecodeError> {
    let mut strip_r = BitReader::new(strip_bytes);
    let mut idx_r = BitReader::new(index_bytes);
    let mut indices = Vec::with_capacity((num_tris as usize) * 3);
    let mut prev = [0u32; 3];
    let mut have_prev = false;

    for t in 0..num_tris {
        let is_start = strip_r.read_bit()?;
        let is_left = strip_r.read_bit()?;
        let is_prev = strip_r.read_bit()?;

        let tri = if is_start || !have_prev {
            let v0 = idx_r.read_bits(bits_per_index)?;
            let d1 = idx_r.read_zigzag(bits_per_index)?;
            let d2 = idx_r.read_zigzag(bits_per_index)?;
            let v1 = apply_delta_checked(cluster_index, v0, d1, num_verts)?;
            let v2 = apply_delta_checked(cluster_index, v0, d2, num_verts)?;
            [v0, v1, v2]
        } else {
            let (e0, e1) = if is_left {
                (prev[0], prev[2])
            } else if is_prev {
                (prev[1], prev[2])
            } else {
                (prev[2], prev[1])
            };
            let delta = idx_r.read_zigzag(bits_per_index)?;
            let v_new = apply_delta_checked(cluster_index, e1, delta, num_verts)?;
            [e0, e1, v_new]
        };

        for &v in &tri {
            if v >= num_verts {
                return Err(NaniteDecodeError::InvalidVertexIndex {
                    cluster_index,
                    vertex: v,
                    num_verts,
                });
            }
        }
        prev = tri;
        have_prev = true;
        indices.extend_from_slice(&tri);
        let _ = t;
    }

    Ok(indices)
}

/// Decodes packed ref-delta triangle indices (`v0`, `ZigZag(v1 - v0)`, `ZigZag(v2 - v0)` per triangle).
pub fn decode_packed_indices(
    cluster_index: usize,
    index_bytes: &[u8],
    num_tris: u32,
    num_verts: u32,
    bits_per_index: u32,
) -> Result<Vec<u32>, NaniteDecodeError> {
    let mut r = BitReader::new(index_bytes);
    let mut indices = Vec::with_capacity((num_tris as usize) * 3);

    for _ in 0..num_tris {
        let v0 = r.read_bits(bits_per_index)?;
        if v0 >= num_verts {
            return Err(NaniteDecodeError::InvalidVertexIndex {
                cluster_index,
                vertex: v0,
                num_verts,
            });
        }
        let d1 = r.read_zigzag(bits_per_index)?;
        let d2 = r.read_zigzag(bits_per_index)?;
        let v1 = apply_delta_checked(cluster_index, v0, d1, num_verts)?;
        let v2 = apply_delta_checked(cluster_index, v0, d2, num_verts)?;
        indices.push(v0);
        indices.push(v1);
        indices.push(v2);
    }

    Ok(indices)
}

#[inline]
pub(crate) fn apply_delta_checked(
    cluster_index: usize,
    base: u32,
    delta: i32,
    num_verts: u32,
) -> Result<u32, NaniteDecodeError> {
    let signed = i64::from(base) + i64::from(delta);
    if signed < 0 || signed >= i64::from(num_verts) {
        return Err(NaniteDecodeError::InvalidVertexIndex {
            cluster_index,
            vertex: signed.max(0) as u32,
            num_verts,
        });
    }
    Ok(signed as u32)
}

// ---------------------------------------------------------------------------
// Public Decoded Cluster & Merged Mesh API
// ---------------------------------------------------------------------------
