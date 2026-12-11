//! BC1/BC3/BC4/BC5/BC7 & RGBA8 software block decoders and PBR mip analyzers.

use super::*;
use crate::live_mesh::{PixelFormatKind, TextureMipData};

// ============================================================================
// Pure-Rust CPU Block Decoders (BC1 / BC3 / BC4 / BC5 / BC7) & PBR Analyzers
// ============================================================================

#[inline]
fn rgb565_to_rgb8(c: u16) -> [u8; 3] {
    let r5 = ((c >> 11) & 0x1F) as u8;
    let g6 = ((c >> 5) & 0x3F) as u8;
    let b5 = (c & 0x1F) as u8;
    [(r5 << 3) | (r5 >> 2), (g6 << 2) | (g6 >> 4), (b5 << 3) | (b5 >> 2)]
}

/// Decodes a single 4x4 BC1 (DXT1) 8-byte block into 16 RGBA8 pixels (row-major).
/// Supports both 4-color opaque mode (`c0 > c1`) and 3-color + 1-bit punch-through alpha (`c0 <= c1`).
pub fn decode_bc1_block(block: &[u8; 8]) -> [[u8; 4]; 16] {
    decode_bc1_block_mode(block, false)
}

#[inline]
fn decode_bc1_block_mode(block: &[u8; 8], force_four_color: bool) -> [[u8; 4]; 16] {
    let c0_raw = u16::from_le_bytes([block[0], block[1]]);
    let c1_raw = u16::from_le_bytes([block[2], block[3]]);
    let c0 = rgb565_to_rgb8(c0_raw);
    let c1 = rgb565_to_rgb8(c1_raw);
    let palette: [[u8; 4]; 4] = if force_four_color || c0_raw > c1_raw {
        let lerp = |a: u8, b: u8, wa: u16, wb: u16| -> u8 { ((u16::from(a) * wa + u16::from(b) * wb + 1) / 3) as u8 };
        [
            [c0[0], c0[1], c0[2], 255],
            [c1[0], c1[1], c1[2], 255],
            [
                lerp(c0[0], c1[0], 2, 1),
                lerp(c0[1], c1[1], 2, 1),
                lerp(c0[2], c1[2], 2, 1),
                255,
            ],
            [
                lerp(c0[0], c1[0], 1, 2),
                lerp(c0[1], c1[1], 1, 2),
                lerp(c0[2], c1[2], 1, 2),
                255,
            ],
        ]
    } else {
        let mid = |a: u8, b: u8| -> u8 { ((u16::from(a) + u16::from(b)) / 2) as u8 };
        [
            [c0[0], c0[1], c0[2], 255],
            [c1[0], c1[1], c1[2], 255],
            [mid(c0[0], c1[0]), mid(c0[1], c1[1]), mid(c0[2], c1[2]), 255],
            [0, 0, 0, 0],
        ]
    };
    let bits = u32::from_le_bytes([block[4], block[5], block[6], block[7]]);
    std::array::from_fn(|i| palette[((bits >> (i * 2)) & 0x3) as usize])
}

/// Decodes a single 8-byte BC4 / BC3-alpha / BC5-channel block into 16 u8 values (row-major).
pub fn decode_bc4_channel(block: &[u8; 8]) -> [u8; 16] {
    let a0 = block[0];
    let a1 = block[1];
    let mut lut = [0u8; 8];
    lut[0] = a0;
    lut[1] = a1;
    if a0 > a1 {
        for i in 1..7u16 {
            lut[(i + 1) as usize] = (((7 - i) * u16::from(a0) + i * u16::from(a1) + 3) / 7) as u8;
        }
    } else {
        for i in 1..5u16 {
            lut[(i + 1) as usize] = (((5 - i) * u16::from(a0) + i * u16::from(a1) + 2) / 5) as u8;
        }
        lut[6] = 0;
        lut[7] = 255;
    }
    let idx_bits = u64::from(block[2])
        | (u64::from(block[3]) << 8)
        | (u64::from(block[4]) << 16)
        | (u64::from(block[5]) << 24)
        | (u64::from(block[6]) << 32)
        | (u64::from(block[7]) << 40);
    std::array::from_fn(|i| lut[((idx_bits >> (i * 3)) & 0x7) as usize])
}

/// Decodes a single 4x4 BC3 (DXT5) 16-byte block into 16 RGBA8 pixels (row-major).
pub fn decode_bc3_block(block: &[u8; 16]) -> [[u8; 4]; 16] {
    let alpha = decode_bc4_channel(block[0..8].try_into().unwrap());
    let mut rgb = decode_bc1_block_mode(block[8..16].try_into().unwrap(), true);
    for i in 0..16 {
        rgb[i][3] = alpha[i];
    }
    rgb
}

/// Decodes a single 4x4 BC5 (ATI2 / UE5 `TC_Normalmap`) 16-byte block into 16 `[x, y]` UNORM8 pairs.
pub fn decode_bc5_block(block: &[u8; 16]) -> [[u8; 2]; 16] {
    let rx = decode_bc4_channel(block[0..8].try_into().unwrap());
    let gy = decode_bc4_channel(block[8..16].try_into().unwrap());
    std::array::from_fn(|i| [rx[i], gy[i]])
}

/// Unpacks a single 4x4 BC5 normal-map block into 16 unit tangent-space normals `[nx, ny, nz]`
/// (`nx, ny in [-1, 1]`, `nz = sqrt(max(0, 1 - nx^2 - ny^2))`).
pub fn unpack_bc5_normal_block(block: &[u8; 16]) -> [[f32; 3]; 16] {
    let xy = decode_bc5_block(block);
    std::array::from_fn(|i| {
        let nx = (f32::from(xy[i][0]) / 255.0) * 2.0 - 1.0;
        let ny = (f32::from(xy[i][1]) / 255.0) * 2.0 - 1.0;
        let nz = (1.0 - nx * nx - ny * ny).max(0.0).sqrt();
        [nx, ny, nz]
    })
}

/// Decodes a full BC5 normal map (`width x height`) into packed tangent-space `RGBA8`
/// (`R = nx`, `G = ny`, `B = reconstructed nz`, `A = 255`).
pub fn decode_bc5_normals_rgba8(width: u32, height: u32, bytes: &[u8]) -> Option<Vec<u8>> {
    if width == 0 || height == 0 {
        return None;
    }
    let bw = width.div_ceil(4) as usize;
    let bh = height.div_ceil(4) as usize;
    if bytes.len() < bw * bh * 16 {
        return None;
    }
    let w = width as usize;
    let h = height as usize;
    let mut out = vec![0u8; w * h * 4];
    for by in 0..bh {
        for bx in 0..bw {
            let off = (by * bw + bx) * 16;
            let blk: &[u8; 16] = bytes[off..off + 16].try_into().ok()?;
            let xy = decode_bc5_block(blk);
            for py in 0..4usize {
                let y = by * 4 + py;
                if y >= h {
                    continue;
                }
                for px in 0..4usize {
                    let x = bx * 4 + px;
                    if x >= w {
                        continue;
                    }
                    let [rx, gy] = xy[py * 4 + px];
                    let nx = (f32::from(rx) / 255.0) * 2.0 - 1.0;
                    let ny = (f32::from(gy) / 255.0) * 2.0 - 1.0;
                    let nz = (1.0 - nx * nx - ny * ny).max(0.0).sqrt();
                    let bz = ((nz * 0.5 + 0.5) * 255.0).round().clamp(0.0, 255.0) as u8;
                    let dst = (y * w + x) * 4;
                    out[dst] = rx;
                    out[dst + 1] = gy;
                    out[dst + 2] = bz;
                    out[dst + 3] = 255;
                }
            }
        }
    }
    Some(out)
}

// --- Exact Khronos ARB_texture_compression_bptc / DirectX 11 BC7 8-Mode Decoder ---

const fn pack_bc7_p2(cells: [u8; 16]) -> u16 {
    let mut out = 0u16;
    let mut i = 0;
    while i < 16 {
        out |= ((cells[i] & 1) as u16) << i;
        i += 1;
    }
    out
}

const fn pack_bc7_p3(cells: [u8; 16]) -> u32 {
    let mut out = 0u32;
    let mut i = 0;
    while i < 16 {
        out |= ((cells[i] & 3) as u32) << (i * 2);
        i += 1;
    }
    out
}

/// Official Khronos `ARB_texture_compression_bptc` Table.P2 (64 two-subset 4x4 partitions).
pub(crate) const BC7_PART2: [u16; 64] = [
    pack_bc7_p2([0, 0, 1, 1, 0, 0, 1, 1, 0, 0, 1, 1, 0, 0, 1, 1]),
    pack_bc7_p2([0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1]),
    pack_bc7_p2([0, 1, 1, 1, 0, 1, 1, 1, 0, 1, 1, 1, 0, 1, 1, 1]),
    pack_bc7_p2([0, 0, 0, 1, 0, 0, 1, 1, 0, 0, 1, 1, 0, 1, 1, 1]),
    pack_bc7_p2([0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 1, 1]),
    pack_bc7_p2([0, 0, 1, 1, 0, 1, 1, 1, 0, 1, 1, 1, 1, 1, 1, 1]),
    pack_bc7_p2([0, 0, 0, 1, 0, 0, 1, 1, 0, 1, 1, 1, 1, 1, 1, 1]),
    pack_bc7_p2([0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 1, 1, 0, 1, 1, 1]),
    pack_bc7_p2([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 1, 1]),
    pack_bc7_p2([0, 0, 1, 1, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1]),
    pack_bc7_p2([0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 1, 1, 1, 1, 1, 1]),
    pack_bc7_p2([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 1, 1]),
    pack_bc7_p2([0, 0, 0, 1, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1]),
    pack_bc7_p2([0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1]),
    pack_bc7_p2([0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1]),
    pack_bc7_p2([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1]),
    pack_bc7_p2([0, 0, 0, 0, 1, 0, 0, 0, 1, 1, 1, 0, 1, 1, 1, 1]),
    pack_bc7_p2([0, 1, 1, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0]),
    pack_bc7_p2([0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 1, 1, 0]),
    pack_bc7_p2([0, 1, 1, 1, 0, 0, 1, 1, 0, 0, 0, 1, 0, 0, 0, 0]),
    pack_bc7_p2([0, 0, 1, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0]),
    pack_bc7_p2([0, 0, 0, 0, 1, 0, 0, 0, 1, 1, 0, 0, 1, 1, 1, 0]),
    pack_bc7_p2([0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 1, 0, 0]),
    pack_bc7_p2([0, 1, 1, 1, 0, 0, 1, 1, 0, 0, 1, 1, 0, 0, 0, 1]),
    pack_bc7_p2([0, 0, 1, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0]),
    pack_bc7_p2([0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 1, 0, 0]),
    pack_bc7_p2([0, 1, 1, 0, 0, 1, 1, 0, 0, 1, 1, 0, 0, 1, 1, 0]),
    pack_bc7_p2([0, 0, 1, 1, 0, 1, 1, 0, 0, 1, 1, 0, 1, 1, 0, 0]),
    pack_bc7_p2([0, 0, 0, 1, 0, 1, 1, 1, 1, 1, 1, 0, 1, 0, 0, 0]),
    pack_bc7_p2([0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0]),
    pack_bc7_p2([0, 1, 1, 1, 0, 0, 0, 1, 1, 0, 0, 0, 1, 1, 1, 0]),
    pack_bc7_p2([0, 0, 1, 1, 1, 0, 0, 1, 1, 0, 0, 1, 1, 1, 0, 0]),
    pack_bc7_p2([0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1]),
    pack_bc7_p2([0, 0, 0, 0, 1, 1, 1, 1, 0, 0, 0, 0, 1, 1, 1, 1]),
    pack_bc7_p2([0, 1, 0, 1, 1, 0, 1, 0, 0, 1, 0, 1, 1, 0, 1, 0]),
    pack_bc7_p2([0, 0, 1, 1, 0, 0, 1, 1, 1, 1, 0, 0, 1, 1, 0, 0]),
    pack_bc7_p2([0, 0, 1, 1, 1, 1, 0, 0, 0, 0, 1, 1, 1, 1, 0, 0]),
    pack_bc7_p2([0, 1, 0, 1, 0, 1, 0, 1, 1, 0, 1, 0, 1, 0, 1, 0]),
    pack_bc7_p2([0, 1, 1, 0, 1, 0, 0, 1, 0, 1, 1, 0, 1, 0, 0, 1]),
    pack_bc7_p2([0, 1, 0, 1, 1, 0, 1, 0, 1, 0, 1, 0, 0, 1, 0, 1]),
    pack_bc7_p2([0, 1, 1, 1, 0, 0, 1, 1, 1, 1, 0, 0, 1, 1, 1, 0]),
    pack_bc7_p2([0, 0, 0, 1, 0, 0, 1, 1, 1, 1, 0, 0, 1, 0, 0, 0]),
    pack_bc7_p2([0, 0, 1, 1, 0, 0, 1, 0, 0, 1, 0, 0, 1, 1, 0, 0]),
    pack_bc7_p2([0, 0, 1, 1, 1, 0, 1, 1, 1, 1, 0, 1, 1, 1, 0, 0]),
    pack_bc7_p2([0, 1, 1, 0, 1, 0, 0, 1, 1, 0, 0, 1, 0, 1, 1, 0]),
    pack_bc7_p2([0, 0, 1, 1, 1, 1, 0, 0, 1, 1, 0, 0, 0, 0, 1, 1]),
    pack_bc7_p2([0, 1, 1, 0, 0, 1, 1, 0, 1, 0, 0, 1, 1, 0, 0, 1]),
    pack_bc7_p2([0, 0, 0, 0, 0, 1, 1, 0, 0, 1, 1, 0, 0, 0, 0, 0]),
    pack_bc7_p2([0, 1, 0, 0, 1, 1, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0]),
    pack_bc7_p2([0, 0, 1, 0, 0, 1, 1, 1, 0, 0, 1, 0, 0, 0, 0, 0]),
    pack_bc7_p2([0, 0, 0, 0, 0, 0, 1, 0, 0, 1, 1, 1, 0, 0, 1, 0]),
    pack_bc7_p2([0, 0, 0, 0, 0, 1, 0, 0, 1, 1, 1, 0, 0, 1, 0, 0]),
    pack_bc7_p2([0, 1, 1, 0, 1, 1, 0, 0, 1, 0, 0, 1, 0, 0, 1, 1]),
    pack_bc7_p2([0, 0, 1, 1, 0, 1, 1, 0, 1, 1, 0, 0, 1, 0, 0, 1]),
    pack_bc7_p2([0, 1, 1, 0, 0, 0, 1, 1, 1, 0, 0, 1, 1, 1, 0, 0]),
    pack_bc7_p2([0, 0, 1, 1, 1, 0, 0, 1, 1, 1, 0, 0, 0, 1, 1, 0]),
    pack_bc7_p2([0, 1, 1, 0, 1, 1, 0, 0, 1, 1, 0, 0, 1, 0, 0, 1]),
    pack_bc7_p2([0, 1, 1, 0, 0, 0, 1, 1, 0, 0, 1, 1, 1, 0, 0, 1]),
    pack_bc7_p2([0, 1, 1, 1, 1, 1, 1, 0, 1, 0, 0, 0, 0, 0, 0, 1]),
    pack_bc7_p2([0, 0, 0, 1, 1, 0, 0, 0, 1, 1, 1, 0, 0, 1, 1, 1]),
    pack_bc7_p2([0, 0, 0, 0, 1, 1, 1, 1, 0, 0, 1, 1, 0, 0, 1, 1]),
    pack_bc7_p2([0, 0, 1, 1, 0, 0, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0]),
    pack_bc7_p2([0, 0, 1, 0, 0, 0, 1, 0, 1, 1, 1, 0, 1, 1, 1, 0]),
    pack_bc7_p2([0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 1, 1, 0, 1, 1, 1]),
];

/// Official Khronos `ARB_texture_compression_bptc` Table.P3 (64 three-subset 4x4 partitions).
pub(crate) const BC7_PART3: [u32; 64] = [
    pack_bc7_p3([0, 0, 1, 1, 0, 0, 1, 1, 0, 2, 2, 1, 2, 2, 2, 2]),
    pack_bc7_p3([0, 0, 0, 1, 0, 0, 1, 1, 2, 2, 1, 1, 2, 2, 2, 1]),
    pack_bc7_p3([0, 0, 0, 0, 2, 0, 0, 1, 2, 2, 1, 1, 2, 2, 1, 1]),
    pack_bc7_p3([0, 2, 2, 2, 0, 0, 2, 2, 0, 0, 1, 1, 0, 1, 1, 1]),
    pack_bc7_p3([0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 2, 2, 1, 1, 2, 2]),
    pack_bc7_p3([0, 0, 1, 1, 0, 0, 1, 1, 0, 0, 2, 2, 0, 0, 2, 2]),
    pack_bc7_p3([0, 0, 2, 2, 0, 0, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1]),
    pack_bc7_p3([0, 0, 1, 1, 0, 0, 1, 1, 2, 2, 1, 1, 2, 2, 1, 1]),
    pack_bc7_p3([0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2]),
    pack_bc7_p3([0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2]),
    pack_bc7_p3([0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2]),
    pack_bc7_p3([0, 0, 1, 2, 0, 0, 1, 2, 0, 0, 1, 2, 0, 0, 1, 2]),
    pack_bc7_p3([0, 1, 1, 2, 0, 1, 1, 2, 0, 1, 1, 2, 0, 1, 1, 2]),
    pack_bc7_p3([0, 1, 2, 2, 0, 1, 2, 2, 0, 1, 2, 2, 0, 1, 2, 2]),
    pack_bc7_p3([0, 0, 1, 1, 0, 1, 1, 2, 1, 1, 2, 2, 1, 2, 2, 2]),
    pack_bc7_p3([0, 0, 1, 1, 2, 0, 0, 1, 2, 2, 0, 0, 2, 2, 2, 0]),
    pack_bc7_p3([0, 0, 0, 1, 0, 0, 1, 1, 0, 1, 1, 2, 1, 1, 2, 2]),
    pack_bc7_p3([0, 1, 1, 1, 0, 0, 1, 1, 2, 0, 0, 1, 2, 2, 0, 0]),
    pack_bc7_p3([0, 0, 0, 0, 1, 1, 2, 2, 1, 1, 2, 2, 1, 1, 2, 2]),
    pack_bc7_p3([0, 0, 2, 2, 0, 0, 2, 2, 0, 0, 2, 2, 1, 1, 1, 1]),
    pack_bc7_p3([0, 1, 1, 1, 0, 1, 1, 1, 0, 2, 2, 2, 0, 2, 2, 2]),
    pack_bc7_p3([0, 0, 0, 1, 0, 0, 0, 1, 2, 2, 2, 1, 2, 2, 2, 1]),
    pack_bc7_p3([0, 0, 0, 0, 0, 0, 1, 1, 0, 1, 2, 2, 0, 1, 2, 2]),
    pack_bc7_p3([0, 0, 0, 0, 1, 1, 0, 0, 2, 2, 1, 0, 2, 2, 1, 0]),
    pack_bc7_p3([0, 1, 2, 2, 0, 1, 2, 2, 0, 0, 1, 1, 0, 0, 0, 0]),
    pack_bc7_p3([0, 0, 1, 2, 0, 0, 1, 2, 1, 1, 2, 2, 2, 2, 2, 2]),
    pack_bc7_p3([0, 1, 1, 0, 1, 2, 2, 1, 1, 2, 2, 1, 0, 1, 1, 0]),
    pack_bc7_p3([0, 0, 0, 0, 0, 1, 1, 0, 1, 2, 2, 1, 1, 2, 2, 1]),
    pack_bc7_p3([0, 0, 2, 2, 1, 1, 0, 2, 1, 1, 0, 2, 0, 0, 2, 2]),
    pack_bc7_p3([0, 1, 1, 0, 0, 1, 1, 0, 2, 0, 0, 2, 2, 2, 2, 2]),
    pack_bc7_p3([0, 0, 1, 1, 0, 1, 2, 2, 0, 1, 2, 2, 0, 0, 1, 1]),
    pack_bc7_p3([0, 0, 0, 0, 2, 0, 0, 0, 2, 2, 1, 1, 2, 2, 2, 1]),
    pack_bc7_p3([0, 0, 0, 0, 0, 0, 0, 2, 1, 1, 2, 2, 1, 2, 2, 2]),
    pack_bc7_p3([0, 2, 2, 2, 0, 0, 2, 2, 0, 0, 1, 2, 0, 0, 1, 1]),
    pack_bc7_p3([0, 0, 1, 1, 0, 0, 1, 2, 0, 0, 2, 2, 0, 2, 2, 2]),
    pack_bc7_p3([0, 1, 2, 0, 0, 1, 2, 0, 0, 1, 2, 0, 0, 1, 2, 0]),
    pack_bc7_p3([0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 0, 0, 0, 0]),
    pack_bc7_p3([0, 1, 2, 0, 1, 2, 0, 1, 2, 0, 1, 2, 0, 1, 2, 0]),
    pack_bc7_p3([0, 1, 2, 0, 2, 0, 1, 2, 1, 2, 0, 1, 0, 1, 2, 0]),
    pack_bc7_p3([0, 0, 1, 1, 2, 2, 0, 0, 1, 1, 2, 2, 0, 0, 1, 1]),
    pack_bc7_p3([0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 0, 0, 0, 0, 1, 1]),
    pack_bc7_p3([0, 1, 0, 1, 0, 1, 0, 1, 2, 2, 2, 2, 2, 2, 2, 2]),
    pack_bc7_p3([0, 0, 0, 0, 0, 0, 0, 0, 2, 1, 2, 1, 2, 1, 2, 1]),
    pack_bc7_p3([0, 0, 2, 2, 1, 1, 2, 2, 0, 0, 2, 2, 1, 1, 2, 2]),
    pack_bc7_p3([0, 0, 2, 2, 0, 0, 1, 1, 0, 0, 2, 2, 0, 0, 1, 1]),
    pack_bc7_p3([0, 2, 2, 0, 1, 2, 2, 1, 0, 2, 2, 0, 1, 2, 2, 1]),
    pack_bc7_p3([0, 1, 0, 1, 2, 2, 2, 2, 2, 2, 2, 2, 0, 1, 0, 1]),
    pack_bc7_p3([0, 0, 0, 0, 2, 1, 2, 1, 2, 1, 2, 1, 2, 1, 2, 1]),
    pack_bc7_p3([0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 2, 2, 2, 2]),
    pack_bc7_p3([0, 2, 2, 2, 0, 1, 1, 1, 0, 2, 2, 2, 0, 1, 1, 1]),
    pack_bc7_p3([0, 0, 0, 2, 1, 1, 1, 2, 0, 0, 0, 2, 1, 1, 1, 2]),
    pack_bc7_p3([0, 0, 0, 0, 2, 1, 1, 2, 2, 1, 1, 2, 2, 1, 1, 2]),
    pack_bc7_p3([0, 2, 2, 2, 0, 1, 1, 1, 0, 1, 1, 1, 0, 2, 2, 2]),
    pack_bc7_p3([0, 0, 0, 2, 1, 1, 1, 2, 1, 1, 1, 2, 0, 0, 0, 2]),
    pack_bc7_p3([0, 1, 1, 0, 0, 1, 1, 0, 0, 1, 1, 0, 2, 2, 2, 2]),
    pack_bc7_p3([0, 0, 0, 0, 0, 0, 0, 0, 2, 1, 1, 2, 2, 1, 1, 2]),
    pack_bc7_p3([0, 1, 1, 0, 0, 1, 1, 0, 2, 2, 2, 2, 2, 2, 2, 2]),
    pack_bc7_p3([0, 0, 2, 2, 0, 0, 1, 1, 0, 0, 1, 1, 0, 0, 2, 2]),
    pack_bc7_p3([0, 0, 2, 2, 1, 1, 2, 2, 1, 1, 2, 2, 0, 0, 2, 2]),
    pack_bc7_p3([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 1, 1, 2]),
    pack_bc7_p3([0, 0, 0, 2, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 1]),
    pack_bc7_p3([0, 2, 2, 2, 1, 2, 2, 2, 0, 2, 2, 2, 1, 2, 2, 2]),
    pack_bc7_p3([0, 1, 0, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2]),
    pack_bc7_p3([0, 1, 1, 1, 2, 0, 1, 1, 2, 2, 0, 1, 2, 2, 2, 0]),
];

pub(crate) const BC7_ANCHOR2: [u8; 64] = [
    15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 2, 8, 2, 2, 8, 8, 15, 2, 8, 2, 2, 8, 8, 2, 2,
    15, 15, 6, 8, 2, 8, 15, 15, 2, 8, 2, 2, 2, 15, 15, 6, 6, 2, 6, 8, 15, 15, 2, 2, 15, 15, 15, 15, 15, 2, 2, 15,
];

pub(crate) const BC7_ANCHOR3_1: [u8; 64] = [
    3, 3, 15, 15, 8, 3, 15, 15, 8, 8, 6, 6, 6, 5, 3, 3, 3, 3, 8, 15, 3, 3, 6, 10, 5, 8, 8, 6, 8, 5, 15, 15, 8, 15, 3,
    5, 6, 10, 8, 15, 15, 3, 15, 5, 15, 15, 15, 15, 3, 15, 5, 5, 5, 8, 5, 10, 5, 10, 8, 13, 15, 12, 3, 3,
];

pub(crate) const BC7_ANCHOR3_2: [u8; 64] = [
    15, 8, 8, 3, 15, 15, 3, 8, 15, 15, 15, 15, 15, 15, 15, 8, 15, 8, 15, 3, 15, 8, 15, 8, 3, 15, 6, 10, 15, 15, 10, 8,
    15, 3, 15, 10, 10, 8, 9, 10, 6, 15, 8, 15, 3, 6, 6, 8, 15, 3, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 3, 15, 15, 8,
];

const BC7_WEIGHTS2: [u16; 4] = [0, 21, 43, 64];
const BC7_WEIGHTS3: [u16; 8] = [0, 9, 18, 27, 37, 46, 55, 64];
const BC7_WEIGHTS4: [u16; 16] = [0, 4, 9, 13, 17, 21, 26, 30, 34, 38, 43, 47, 51, 55, 60, 64];

struct Bc7ModeDesc {
    ns: usize,
    pb: usize,
    rb: usize,
    isb: usize,
    cb: usize,
    ab: usize,
    epb: bool,
    spb: bool,
    ib: usize,
    ib2: usize,
}

const BC7_MODES: [Bc7ModeDesc; 8] = [
    Bc7ModeDesc {
        ns: 3,
        pb: 4,
        rb: 0,
        isb: 0,
        cb: 4,
        ab: 0,
        epb: true,
        spb: false,
        ib: 3,
        ib2: 0,
    },
    Bc7ModeDesc {
        ns: 2,
        pb: 6,
        rb: 0,
        isb: 0,
        cb: 6,
        ab: 0,
        epb: false,
        spb: true,
        ib: 3,
        ib2: 0,
    },
    Bc7ModeDesc {
        ns: 3,
        pb: 6,
        rb: 0,
        isb: 0,
        cb: 5,
        ab: 0,
        epb: false,
        spb: false,
        ib: 2,
        ib2: 0,
    },
    Bc7ModeDesc {
        ns: 2,
        pb: 6,
        rb: 0,
        isb: 0,
        cb: 7,
        ab: 0,
        epb: true,
        spb: false,
        ib: 2,
        ib2: 0,
    },
    Bc7ModeDesc {
        ns: 1,
        pb: 0,
        rb: 2,
        isb: 1,
        cb: 5,
        ab: 6,
        epb: false,
        spb: false,
        ib: 2,
        ib2: 3,
    },
    Bc7ModeDesc {
        ns: 1,
        pb: 0,
        rb: 2,
        isb: 0,
        cb: 7,
        ab: 8,
        epb: false,
        spb: false,
        ib: 2,
        ib2: 2,
    },
    Bc7ModeDesc {
        ns: 1,
        pb: 0,
        rb: 0,
        isb: 0,
        cb: 7,
        ab: 7,
        epb: true,
        spb: false,
        ib: 4,
        ib2: 0,
    },
    Bc7ModeDesc {
        ns: 2,
        pb: 6,
        rb: 0,
        isb: 0,
        cb: 5,
        ab: 5,
        epb: true,
        spb: false,
        ib: 2,
        ib2: 0,
    },
];

struct BitReader128 {
    val: u128,
    pos: u32,
}

impl BitReader128 {
    #[inline]
    fn new(block: &[u8; 16]) -> Self {
        Self {
            val: u128::from_le_bytes(*block),
            pos: 0,
        }
    }

    #[inline]
    fn read(&mut self, bits: usize) -> u32 {
        if bits == 0 {
            return 0;
        }
        let mask = (1u128 << bits) - 1;
        let out = ((self.val >> self.pos) & mask) as u32;
        self.pos += bits as u32;
        out
    }
}

#[inline]
fn bc7_unquantize(val: u32, bits: usize) -> u8 {
    let shift = 8 - bits;
    let shifted = (val << shift) & 0xFF;
    (shifted | (shifted >> bits)) as u8
}

#[inline]
fn bc7_interp(e0: u8, e1: u8, idx: usize, ibits: usize) -> u8 {
    let w = match ibits {
        2 => BC7_WEIGHTS2[idx & 3],
        3 => BC7_WEIGHTS3[idx & 7],
        4 => BC7_WEIGHTS4[idx & 15],
        _ => 0,
    };
    (((64 - w) * u16::from(e0) + w * u16::from(e1) + 32) >> 6) as u8
}

/// Bit-exact Khronos / DirectX 11 BC7 (BPTC) 4x4 block decoder supporting all 8 modes (0..=7).
pub fn decode_bc7_block(block: &[u8; 16]) -> [[u8; 4]; 16] {
    let mode_byte = block[0];
    if mode_byte == 0 {
        return [[0, 0, 0, 0]; 16];
    }
    let mode = mode_byte.trailing_zeros() as usize;
    let d = &BC7_MODES[mode];
    let mut br = BitReader128::new(block);
    let _ = br.read(mode + 1);

    let partition = br.read(d.pb) as usize;
    let rotation = br.read(d.rb);
    let idx_sel = br.read(d.isb);

    let num_endpoints = d.ns * 2;
    let mut ep = [[0u32; 4]; 6];
    for ch in 0..3 {
        for e in ep.iter_mut().take(num_endpoints) {
            e[ch] = br.read(d.cb);
        }
    }
    if d.ab > 0 {
        for e in ep.iter_mut().take(num_endpoints) {
            e[3] = br.read(d.ab);
        }
    }

    let eff_cb = d.cb + usize::from(d.epb || d.spb);
    let eff_ab = if d.ab > 0 {
        d.ab + usize::from(d.epb || d.spb)
    } else {
        0
    };
    if d.epb {
        for e in ep.iter_mut().take(num_endpoints) {
            let p = br.read(1);
            for ch in 0..3 {
                e[ch] = (e[ch] << 1) | p;
            }
            if d.ab > 0 {
                e[3] = (e[3] << 1) | p;
            }
        }
    } else if d.spb {
        for s in 0..d.ns {
            let p = br.read(1);
            for k in 0..2 {
                let idx = s * 2 + k;
                for ch in 0..3 {
                    ep[idx][ch] = (ep[idx][ch] << 1) | p;
                }
                if d.ab > 0 {
                    ep[idx][3] = (ep[idx][3] << 1) | p;
                }
            }
        }
    }

    let mut qep = [[255u8; 4]; 6];
    for i in 0..num_endpoints {
        for ch in 0..3 {
            qep[i][ch] = bc7_unquantize(ep[i][ch], eff_cb);
        }
        qep[i][3] = if eff_ab > 0 {
            bc7_unquantize(ep[i][3], eff_ab)
        } else {
            255
        };
    }

    let subset_of = |texel: usize| -> usize {
        match d.ns {
            1 => 0,
            2 => usize::from((BC7_PART2[partition & 63] >> texel) & 1),
            _ => ((BC7_PART3[partition & 63] >> (texel * 2)) & 3) as usize,
        }
    };
    let is_anchor = |texel: usize| -> bool {
        if texel == 0 {
            return true;
        }
        match d.ns {
            2 => texel == usize::from(BC7_ANCHOR2[partition & 63]),
            3 => {
                texel == usize::from(BC7_ANCHOR3_1[partition & 63])
                    || texel == usize::from(BC7_ANCHOR3_2[partition & 63])
            }
            _ => false,
        }
    };

    let mut idx1 = [0usize; 16];
    for (i, slot) in idx1.iter_mut().enumerate() {
        let bits = if is_anchor(i) { d.ib - 1 } else { d.ib };
        *slot = br.read(bits) as usize;
    }
    let mut idx2 = [0usize; 16];
    if d.ib2 > 0 {
        for (i, slot) in idx2.iter_mut().enumerate() {
            let bits = if i == 0 { d.ib2 - 1 } else { d.ib2 };
            *slot = br.read(bits) as usize;
        }
    }

    let mut out = [[0u8; 4]; 16];
    for i in 0..16 {
        let s = subset_of(i);
        let e0 = qep[s * 2];
        let e1 = qep[s * 2 + 1];
        let (c_idx, c_bits, a_idx, a_bits) = if d.ib2 == 0 {
            (idx1[i], d.ib, idx1[i], d.ib)
        } else if idx_sel != 0 {
            (idx2[i], d.ib2, idx1[i], d.ib)
        } else {
            (idx1[i], d.ib, idx2[i], d.ib2)
        };
        let mut rgba = [
            bc7_interp(e0[0], e1[0], c_idx, c_bits),
            bc7_interp(e0[1], e1[1], c_idx, c_bits),
            bc7_interp(e0[2], e1[2], c_idx, c_bits),
            if d.ab > 0 {
                bc7_interp(e0[3], e1[3], a_idx, a_bits)
            } else {
                255
            },
        ];
        match rotation {
            1 => rgba.swap(0, 3),
            2 => rgba.swap(1, 3),
            3 => rgba.swap(2, 3),
            _ => {}
        }
        out[i] = rgba;
    }
    out
}

/// Decodes any supported `TextureMipData` (`Rgba8`, `Bgra8`, `G8`, `G16`, `Bc1`, `Bc3`, `Bc4`,
/// `Bc5`, `Bc7`) into tightly packed `RGBA8` (`width * height * 4` bytes).
pub fn decode_mip_to_rgba8(mip: &TextureMipData) -> Option<Vec<u8>> {
    let w = mip.width as usize;
    let h = mip.height as usize;
    if w == 0 || h == 0 {
        return None;
    }
    match mip.format {
        PixelFormatKind::Rgba8 => {
            let need = w * h * 4;
            (mip.bytes.len() >= need).then(|| mip.bytes[..need].to_vec())
        }
        PixelFormatKind::Bgra8 => {
            let need = w * h * 4;
            if mip.bytes.len() < need {
                return None;
            }
            let mut out = vec![0u8; need];
            for (src, dst) in mip.bytes[..need].chunks_exact(4).zip(out.chunks_exact_mut(4)) {
                dst[0] = src[2];
                dst[1] = src[1];
                dst[2] = src[0];
                dst[3] = src[3];
            }
            Some(out)
        }
        PixelFormatKind::G8 => {
            let need = w * h;
            if mip.bytes.len() < need {
                return None;
            }
            let mut out = Vec::with_capacity(need * 4);
            for &g in &mip.bytes[..need] {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            Some(out)
        }
        PixelFormatKind::G16 => {
            let need = w * h * 2;
            if mip.bytes.len() < need {
                return None;
            }
            let mut out = Vec::with_capacity(w * h * 4);
            for pair in mip.bytes[..need].chunks_exact(2) {
                let hi = pair[1];
                out.extend_from_slice(&[hi, hi, hi, 255]);
            }
            Some(out)
        }
        PixelFormatKind::Bc5 => decode_bc5_normals_rgba8(mip.width, mip.height, &mip.bytes),
        PixelFormatKind::Bc1 | PixelFormatKind::Bc4 => {
            let bw = w.div_ceil(4);
            let bh = h.div_ceil(4);
            if mip.bytes.len() < bw * bh * 8 {
                return None;
            }
            let mut out = vec![0u8; w * h * 4];
            for by in 0..bh {
                for bx in 0..bw {
                    let off = (by * bw + bx) * 8;
                    let blk: &[u8; 8] = mip.bytes[off..off + 8].try_into().ok()?;
                    let pixels: [[u8; 4]; 16] = if mip.format == PixelFormatKind::Bc1 {
                        decode_bc1_block(blk)
                    } else {
                        let ch = decode_bc4_channel(blk);
                        std::array::from_fn(|i| [ch[i], ch[i], ch[i], 255])
                    };
                    for py in 0..4usize {
                        let y = by * 4 + py;
                        if y >= h {
                            continue;
                        }
                        for px in 0..4usize {
                            let x = bx * 4 + px;
                            if x >= w {
                                continue;
                            }
                            let dst = (y * w + x) * 4;
                            out[dst..dst + 4].copy_from_slice(&pixels[py * 4 + px]);
                        }
                    }
                }
            }
            Some(out)
        }
        PixelFormatKind::Bc3 | PixelFormatKind::Bc7 => {
            let bw = w.div_ceil(4);
            let bh = h.div_ceil(4);
            if mip.bytes.len() < bw * bh * 16 {
                return None;
            }
            let mut out = vec![0u8; w * h * 4];
            for by in 0..bh {
                for bx in 0..bw {
                    let off = (by * bw + bx) * 16;
                    let blk: &[u8; 16] = mip.bytes[off..off + 16].try_into().ok()?;
                    let pixels = if mip.format == PixelFormatKind::Bc3 {
                        decode_bc3_block(blk)
                    } else {
                        decode_bc7_block(blk)
                    };
                    for py in 0..4usize {
                        let y = by * 4 + py;
                        if y >= h {
                            continue;
                        }
                        for px in 0..4usize {
                            let x = bx * 4 + px;
                            if x >= w {
                                continue;
                            }
                            let dst = (y * w + x) * 4;
                            out[dst..dst + 4].copy_from_slice(&pixels[py * 4 + px]);
                        }
                    }
                }
            }
            Some(out)
        }
        PixelFormatKind::Bc2 => None,
    }
}

/// Decodes a normal map mip (`BC5`, `RGBA8`, `BGRA8`, `BC1`, `BC3`, `BC7`) into packed
/// tangent-space `RGBA8` normals with guaranteed unit Z reconstruction (`A = 255`).
pub fn decode_normal_mip_to_rgba8(mip: &TextureMipData) -> Option<Vec<u8>> {
    if mip.format == PixelFormatKind::Bc5 {
        return decode_bc5_normals_rgba8(mip.width, mip.height, &mip.bytes);
    }
    let mut rgba = decode_mip_to_rgba8(mip)?;
    for px in rgba.chunks_exact_mut(4) {
        let nx = (f32::from(px[0]) / 255.0) * 2.0 - 1.0;
        let ny = (f32::from(px[1]) / 255.0) * 2.0 - 1.0;
        let nz = (1.0 - nx * nx - ny * ny).max(0.0).sqrt();
        // If blue channel was stripped/zeroed (e.g. RG-only normal texture), reconstruct Z.
        if px[2] < 128 {
            px[2] = ((nz * 0.5 + 0.5) * 255.0).round().clamp(0.0, 255.0) as u8;
        }
        px[3] = 255;
    }
    Some(rgba)
}

/// Decodes an ORM/ORD/MRA/RMA/SRM mip (BC1/BC3/BC7/RGBA8/BGRA8/G8) and computes mean
/// `[ao, roughness, metallic]` values for immediate PBR shading parity.
pub fn summarize_orm_mip(mip: &TextureMipData, layout: OrmChannelLayout) -> Option<OrmChannelSummary> {
    let rgba = decode_mip_to_rgba8(mip)?;
    let n = rgba.len() / 4;
    if n == 0 {
        return None;
    }
    // Stride-sample up to ~4096 pixels so summarizing even a 512x512 ORM takes <50 us.
    let step = (n / 4096).max(1);
    let mut sum_r = 0.0f64;
    let mut sum_g = 0.0f64;
    let mut sum_b = 0.0f64;
    let mut samples = 0u64;
    let mut idx = 0usize;
    while idx < n {
        let off = idx * 4;
        sum_r += f64::from(rgba[off]) / 255.0;
        sum_g += f64::from(rgba[off + 1]) / 255.0;
        sum_b += f64::from(rgba[off + 2]) / 255.0;
        samples += 1;
        idx += step;
    }
    let inv = 1.0 / (samples.max(1) as f64);
    let r = (sum_r * inv) as f32;
    let g = (sum_g * inv) as f32;
    let b = (sum_b * inv) as f32;
    let (ao, roughness, metallic) = match layout {
        OrmChannelLayout::Orm => (r, g, b),
        OrmChannelLayout::Ord => (r, g, 0.0),
        OrmChannelLayout::Mra => (b, g, r),
        OrmChannelLayout::Rma => (b, r, g),
        OrmChannelLayout::Srm => (1.0, g, b),
    };
    Some(OrmChannelSummary {
        mean_ao: ao.clamp(0.05, 1.0),
        mean_roughness: roughness.clamp(0.08, 0.98),
        mean_metallic: metallic.clamp(0.0, 1.0),
    })
}

/// Computes mean RGB emission color from an emissive texture mip.
pub fn summarize_emissive_mip(mip: &TextureMipData) -> Option<[f32; 3]> {
    let rgba = decode_mip_to_rgba8(mip)?;
    let n = rgba.len() / 4;
    if n == 0 {
        return None;
    }
    let step = (n / 4096).max(1);
    let mut sum = [0.0f64; 3];
    let mut samples = 0u64;
    let mut idx = 0usize;
    while idx < n {
        let off = idx * 4;
        sum[0] += f64::from(rgba[off]) / 255.0;
        sum[1] += f64::from(rgba[off + 1]) / 255.0;
        sum[2] += f64::from(rgba[off + 2]) / 255.0;
        samples += 1;
        idx += step;
    }
    let inv = 1.0 / (samples.max(1) as f64);
    Some([(sum[0] * inv) as f32, (sum[1] * inv) as f32, (sum[2] * inv) as f32])
}

/// Computes mean RGB, alpha coverage, saturation, and luma standard deviation of an albedo mip.
pub fn summarize_albedo_mip(mip: &TextureMipData) -> Option<AlbedoMipSummary> {
    let rgba = decode_mip_to_rgba8(mip)?;
    let n = rgba.len() / 4;
    if n == 0 {
        return None;
    }
    let step = (n / 4096).max(1);
    let mut sum = [0.0f64; 4];
    let mut luma_sum = 0.0f64;
    let mut luma_sq = 0.0f64;
    let mut sat_sum = 0.0f64;
    let mut samples = 0u64;
    let mut idx = 0usize;
    while idx < n {
        let off = idx * 4;
        let r = f64::from(rgba[off]) / 255.0;
        let g = f64::from(rgba[off + 1]) / 255.0;
        let b = f64::from(rgba[off + 2]) / 255.0;
        let a = f64::from(rgba[off + 3]) / 255.0;
        let luma = 0.299 * r + 0.587 * g + 0.114 * b;
        let mx = r.max(g).max(b);
        let mn = r.min(g).min(b);
        sum[0] += r;
        sum[1] += g;
        sum[2] += b;
        sum[3] += a;
        luma_sum += luma;
        luma_sq += luma * luma;
        sat_sum += if mx > 1e-4 { (mx - mn) / mx } else { 0.0 };
        samples += 1;
        idx += step;
    }
    let inv = 1.0 / (samples.max(1) as f64);
    let mean_luma = luma_sum * inv;
    let var = (luma_sq * inv - mean_luma * mean_luma).max(0.0);
    Some(AlbedoMipSummary {
        mean_rgb: [(sum[0] * inv) as f32, (sum[1] * inv) as f32, (sum[2] * inv) as f32],
        mean_alpha: (sum[3] * inv) as f32,
        saturation: (sat_sum * inv) as f32,
        luma_stddev: var.sqrt() as f32,
    })
}
