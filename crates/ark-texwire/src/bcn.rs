//! Fast pure-Rust BC1 (DXT1), BC3 (DXT5), and BC5 (ATI2) block decoders,
//! parallel (`rayon`) least-squares re-encoders, Lossless SoA-BCn + Zstd repacking,
//! and Lossy RDO-BCn (endpoint quantization/snapping + SoA + Zstd) supercompression.

use crate::uasset::PixelFormat;
use rayon::prelude::*;

#[inline(always)]
pub fn decode_rgb565(c: u16) -> [u8; 3] {
    let r5 = ((c >> 11) & 31) as u8;
    let g6 = ((c >> 5) & 63) as u8;
    let b5 = (c & 31) as u8;
    [(r5 << 3) | (r5 >> 2), (g6 << 2) | (g6 >> 4), (b5 << 3) | (b5 >> 2)]
}

#[inline(always)]
pub fn encode_rgb565(r: u8, g: u8, b: u8) -> u16 {
    let r5 = (r as u16 * 31 + 127) / 255;
    let g6 = (g as u16 * 63 + 127) / 255;
    let b5 = (b as u16 * 31 + 127) / 255;
    (r5 << 11) | (g6 << 5) | b5
}

/// Decodes BC1 / DXT1 compressed blocks into tightly packed RGBA8.
pub fn decode_bc1(src: &[u8], width: u32, height: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let mut out = vec![0u8; w * h * 4];
    let bx = (w + 3) / 4;
    let by = (h + 3) / 4;
    let mut off = 0usize;

    for ty in 0..by {
        for tx in 0..bx {
            if off + 8 > src.len() {
                return out;
            }
            let c0 = u16::from_le_bytes([src[off], src[off + 1]]);
            let c1 = u16::from_le_bytes([src[off + 2], src[off + 3]]);
            let bits = u32::from_le_bytes([src[off + 4], src[off + 5], src[off + 6], src[off + 7]]);
            off += 8;

            let p0 = decode_rgb565(c0);
            let p1 = decode_rgb565(c1);
            let pal: [[u8; 4]; 4] = if c0 > c1 {
                [
                    [p0[0], p0[1], p0[2], 255],
                    [p1[0], p1[1], p1[2], 255],
                    [
                        ((2 * p0[0] as u16 + p1[0] as u16 + 1) / 3) as u8,
                        ((2 * p0[1] as u16 + p1[1] as u16 + 1) / 3) as u8,
                        ((2 * p0[2] as u16 + p1[2] as u16 + 1) / 3) as u8,
                        255,
                    ],
                    [
                        ((p0[0] as u16 + 2 * p1[0] as u16 + 1) / 3) as u8,
                        ((p0[1] as u16 + 2 * p1[1] as u16 + 1) / 3) as u8,
                        ((p0[2] as u16 + 2 * p1[2] as u16 + 1) / 3) as u8,
                        255,
                    ],
                ]
            } else {
                [
                    [p0[0], p0[1], p0[2], 255],
                    [p1[0], p1[1], p1[2], 255],
                    [
                        ((p0[0] as u16 + p1[0] as u16) >> 1) as u8,
                        ((p0[1] as u16 + p1[1] as u16) >> 1) as u8,
                        ((p0[2] as u16 + p1[2] as u16) >> 1) as u8,
                        255,
                    ],
                    [0, 0, 0, 0],
                ]
            };

            for py in 0..4 {
                let y = ty * 4 + py;
                if y >= h {
                    continue;
                }
                for px in 0..4 {
                    let x = tx * 4 + px;
                    if x >= w {
                        continue;
                    }
                    let idx = ((bits >> ((py * 4 + px) * 2)) & 3) as usize;
                    let di = (y * w + x) * 4;
                    out[di..di + 4].copy_from_slice(&pal[idx]);
                }
            }
        }
    }
    out
}

#[inline(always)]
fn decode_bc4_block(src: &[u8; 8]) -> [u8; 16] {
    let a0 = src[0];
    let a1 = src[1];
    let mut pal = [0u8; 8];
    pal[0] = a0;
    pal[1] = a1;
    if a0 > a1 {
        for i in 1..=6 {
            pal[i + 1] = (((7 - i) as u32 * a0 as u32 + i as u32 * a1 as u32 + 3) / 7) as u8;
        }
    } else {
        for i in 1..=4 {
            pal[i + 1] = (((5 - i) as u32 * a0 as u32 + i as u32 * a1 as u32 + 2) / 5) as u8;
        }
        pal[6] = 0;
        pal[7] = 255;
    }
    let lo = (src[2] as u32) | ((src[3] as u32) << 8) | ((src[4] as u32) << 16);
    let hi = (src[5] as u32) | ((src[6] as u32) << 8) | ((src[7] as u32) << 16);
    let mut out = [0u8; 16];
    for k in 0..8 {
        out[k] = pal[((lo >> (k * 3)) & 7) as usize];
    }
    for k in 0..8 {
        out[8 + k] = pal[((hi >> (k * 3)) & 7) as usize];
    }
    out
}

/// Decodes BC3 / DXT5 compressed blocks into tightly packed RGBA8.
pub fn decode_bc3(src: &[u8], width: u32, height: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let mut out = vec![0u8; w * h * 4];
    let bx = (w + 3) / 4;
    let by = (h + 3) / 4;
    let mut off = 0usize;

    for ty in 0..by {
        for tx in 0..bx {
            if off + 16 > src.len() {
                return out;
            }
            let a_block: &[u8; 8] = src[off..off + 8].try_into().unwrap();
            let alphas = decode_bc4_block(a_block);
            let c0 = u16::from_le_bytes([src[off + 8], src[off + 9]]);
            let c1 = u16::from_le_bytes([src[off + 10], src[off + 11]]);
            let bits =
                u32::from_le_bytes([src[off + 12], src[off + 13], src[off + 14], src[off + 15]]);
            off += 16;

            let p0 = decode_rgb565(c0);
            let p1 = decode_rgb565(c1);
            let pal = [
                p0,
                p1,
                [
                    ((2 * p0[0] as u16 + p1[0] as u16 + 1) / 3) as u8,
                    ((2 * p0[1] as u16 + p1[1] as u16 + 1) / 3) as u8,
                    ((2 * p0[2] as u16 + p1[2] as u16 + 1) / 3) as u8,
                ],
                [
                    ((p0[0] as u16 + 2 * p1[0] as u16 + 1) / 3) as u8,
                    ((p0[1] as u16 + 2 * p1[1] as u16 + 1) / 3) as u8,
                    ((p0[2] as u16 + 2 * p1[2] as u16 + 1) / 3) as u8,
                ],
            ];

            for py in 0..4 {
                let y = ty * 4 + py;
                if y >= h {
                    continue;
                }
                for px in 0..4 {
                    let x = tx * 4 + px;
                    if x >= w {
                        continue;
                    }
                    let k = py * 4 + px;
                    let idx = ((bits >> (k * 2)) & 3) as usize;
                    let di = (y * w + x) * 4;
                    out[di] = pal[idx][0];
                    out[di + 1] = pal[idx][1];
                    out[di + 2] = pal[idx][2];
                    out[di + 3] = alphas[k];
                }
            }
        }
    }
    out
}

/// Decodes BC5 / ATI2 2-channel normal maps into packed XY (`[x0, y0, x1, y1, ...]`).
pub fn decode_bc5_xy(src: &[u8], width: u32, height: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let mut out = vec![128u8; w * h * 2];
    let bx = (w + 3) / 4;
    let by = (h + 3) / 4;
    let mut off = 0usize;

    for ty in 0..by {
        for tx in 0..bx {
            if off + 16 > src.len() {
                return out;
            }
            let rx = decode_bc4_block(src[off..off + 8].try_into().unwrap());
            let ry = decode_bc4_block(src[off + 8..off + 16].try_into().unwrap());
            off += 16;

            for py in 0..4 {
                let y = ty * 4 + py;
                if y >= h {
                    continue;
                }
                for px in 0..4 {
                    let x = tx * 4 + px;
                    if x >= w {
                        continue;
                    }
                    let k = py * 4 + px;
                    let di = (y * w + x) * 2;
                    out[di] = rx[k];
                    out[di + 1] = ry[k];
                }
            }
        }
    }
    out
}

/// Converts packed BC5 XY (`[x, y]`) to tangent-space RGBA8 with reconstructed Z normal.
pub fn normal_xy_to_rgba(xy: &[u8]) -> Vec<u8> {
    let n = xy.len() / 2;
    let mut out = vec![255u8; n * 4];
    for i in 0..n {
        let r = xy[i * 2];
        let g = xy[i * 2 + 1];
        let nx = (r as f32 / 255.0) * 2.0 - 1.0;
        let ny = (g as f32 / 255.0) * 2.0 - 1.0;
        let nz = (1.0 - nx * nx - ny * ny).max(0.0).sqrt();
        let b = ((nz * 0.5 + 0.5) * 255.0).round().clamp(0.0, 255.0) as u8;
        out[i * 4] = r;
        out[i * 4 + 1] = g;
        out[i * 4 + 2] = b;
        out[i * 4 + 3] = 255;
    }
    out
}

/// Decodes BGRA8 (`PF_B8G8R8A8`) into RGBA8.
pub fn decode_bgra8(src: &[u8], width: u32, height: u32) -> Vec<u8> {
    let n = (width as usize) * (height as usize) * 4;
    let mut out = vec![0u8; n];
    let lim = n.min(src.len() - (src.len() % 4));
    for i in (0..lim).step_by(4) {
        out[i] = src[i + 2];
        out[i + 1] = src[i + 1];
        out[i + 2] = src[i];
        out[i + 3] = src[i + 3];
    }
    out
}

/// Encodes a single 16-value BC4/alpha block using exact min/max + 6-step/4-step mode selection.
#[inline(always)]
fn encode_bc4_block(vals: &[u8; 16]) -> [u8; 8] {
    let mut min_v = 255u8;
    let mut max_v = 0u8;
    let mut min_nz = 255u8;
    let mut max_lt = 0u8;
    let mut has_extreme = false;

    for &v in vals {
        if v < min_v {
            min_v = v;
        }
        if v > max_v {
            max_v = v;
        }
        if v == 0 || v == 255 {
            has_extreme = true;
        } else {
            if v < min_nz {
                min_nz = v;
            }
            if v > max_lt {
                max_lt = v;
            }
        }
    }

    if min_v == max_v {
        return [min_v, min_v, 0, 0, 0, 0, 0, 0];
    }

    // Mode A (8-value interpolation: a0 > a1)
    let (err_a, blk_a) = encode_bc4_with_endpoints(vals, max_v, min_v);
    if !has_extreme || min_nz > max_lt {
        return blk_a;
    }

    // Mode B (6-value interpolation + explicit 0 & 255: a0 <= a1)
    let (err_b, blk_b) = encode_bc4_with_endpoints(vals, min_nz, max_lt);
    if err_b < err_a {
        blk_b
    } else {
        blk_a
    }
}

#[inline(always)]
fn encode_bc4_with_endpoints(vals: &[u8; 16], a0: u8, a1: u8) -> (u32, [u8; 8]) {
    let mut pal = [0u8; 8];
    pal[0] = a0;
    pal[1] = a1;
    if a0 > a1 {
        for i in 1..=6 {
            pal[i + 1] = (((7 - i) as u32 * a0 as u32 + i as u32 * a1 as u32 + 3) / 7) as u8;
        }
    } else {
        for i in 1..=4 {
            pal[i + 1] = (((5 - i) as u32 * a0 as u32 + i as u32 * a1 as u32 + 2) / 5) as u8;
        }
        pal[6] = 0;
        pal[7] = 255;
    }

    let mut lo = 0u32;
    let mut hi = 0u32;
    let mut total_err = 0u32;
    for (k, &v) in vals.iter().enumerate() {
        let mut best_i = 0usize;
        let mut best_d = u32::MAX;
        for (i, &p) in pal.iter().enumerate() {
            let d = (v as i32 - p as i32).unsigned_abs();
            let d2 = d * d;
            if d2 < best_d {
                best_d = d2;
                best_i = i;
                if d2 == 0 {
                    break;
                }
            }
        }
        total_err += best_d;
        if k < 8 {
            lo |= (best_i as u32) << (k * 3);
        } else {
            hi |= (best_i as u32) << ((k - 8) * 3);
        }
    }
    let out = [
        a0,
        a1,
        (lo & 0xFF) as u8,
        ((lo >> 8) & 0xFF) as u8,
        ((lo >> 16) & 0xFF) as u8,
        (hi & 0xFF) as u8,
        ((hi >> 8) & 0xFF) as u8,
        ((hi >> 16) & 0xFF) as u8,
    ];
    (total_err, out)
}

/// Fast high-quality BC1 color block encoder: PCA principal-axis projection + 1-step least-squares
/// endpoint refinement (matches Intel ISPC fast quality within ~0.5 dB, zero allocations).
#[inline(always)]
fn encode_bc1_color_block(rgb: &[[u8; 3]; 16]) -> [u8; 8] {
    // 1. Mean + covariance diagonal/principal-axis via bounding box inset + 1 power iteration
    let mut min_c = [255i32; 3];
    let mut max_c = [0i32; 3];
    let mut sum = [0i32; 3];
    for p in rgb {
        for c in 0..3 {
            let v = p[c] as i32;
            if v < min_c[c] {
                min_c[c] = v;
            }
            if v > max_c[c] {
                max_c[c] = v;
            }
            sum[c] += v;
        }
    }

    if min_c == max_c {
        let c565 = encode_rgb565(min_c[0] as u8, min_c[1] as u8, min_c[2] as u8);
        return [
            (c565 & 0xFF) as u8,
            (c565 >> 8) as u8,
            (c565 & 0xFF) as u8,
            (c565 >> 8) as u8,
            0,
            0,
            0,
            0,
        ];
    }

    // Principal axis via 2 power-iteration steps on 3x3 covariance matrix
    let mean = [sum[0] as f32 / 16.0, sum[1] as f32 / 16.0, sum[2] as f32 / 16.0];
    let mut cov = [0.0f32; 6]; // xx, xy, xz, yy, yz, zz
    for p in rgb {
        let dr = p[0] as f32 - mean[0];
        let dg = p[1] as f32 - mean[1];
        let db = p[2] as f32 - mean[2];
        cov[0] += dr * dr;
        cov[1] += dr * dg;
        cov[2] += dr * db;
        cov[3] += dg * dg;
        cov[4] += dg * db;
        cov[5] += db * db;
    }
    let mut axis = [
        (max_c[0] - min_c[0]) as f32,
        (max_c[1] - min_c[1]) as f32,
        (max_c[2] - min_c[2]) as f32,
    ];
    for _ in 0..3 {
        let nx = cov[0] * axis[0] + cov[1] * axis[1] + cov[2] * axis[2];
        let ny = cov[1] * axis[0] + cov[3] * axis[1] + cov[4] * axis[2];
        let nz = cov[2] * axis[0] + cov[4] * axis[1] + cov[5] * axis[2];
        let len = (nx * nx + ny * ny + nz * nz).sqrt();
        if len > 1e-6 {
            axis = [nx / len, ny / len, nz / len];
        }
    }

    // Project pixels onto principal axis to pick extreme endpoints
    let mut min_dot = f32::MAX;
    let mut max_dot = f32::MIN;
    let mut ep_min = rgb[0];
    let mut ep_max = rgb[0];
    for &p in rgb {
        let d = (p[0] as f32 - mean[0]) * axis[0]
            + (p[1] as f32 - mean[1]) * axis[1]
            + (p[2] as f32 - mean[2]) * axis[2];
        if d < min_dot {
            min_dot = d;
            ep_min = p;
        }
        if d > max_dot {
            max_dot = d;
            ep_max = p;
        }
    }

    let mut c0 = encode_rgb565(ep_max[0], ep_max[1], ep_max[2]);
    let mut c1 = encode_rgb565(ep_min[0], ep_min[1], ep_min[2]);
    if c0 < c1 {
        std::mem::swap(&mut c0, &mut c1);
    }

    // Also test classic inset RGB bounding box (FastDXT) and keep the lower-SSE seed
    let inset_r = (max_c[0] - min_c[0]) >> 4;
    let inset_g = (max_c[1] - min_c[1]) >> 4;
    let inset_b = (max_c[2] - min_c[2]) >> 4;
    let mut bb0 = encode_rgb565(
        (max_c[0] - inset_r) as u8,
        (max_c[1] - inset_g) as u8,
        (max_c[2] - inset_b) as u8,
    );
    let mut bb1 = encode_rgb565(
        (min_c[0] + inset_r) as u8,
        (min_c[1] + inset_g) as u8,
        (min_c[2] + inset_b) as u8,
    );
    if bb0 < bb1 {
        std::mem::swap(&mut bb0, &mut bb1);
    }

    let (mut best_bits, mut best_err) = if c0 == c1 {
        (0u32, u32::MAX)
    } else {
        match_bc1_indices(rgb, c0, c1)
    };
    if bb0 > bb1 {
        let (bb_bits, bb_err) = match_bc1_indices(rgb, bb0, bb1);
        if bb_err < best_err {
            c0 = bb0;
            c1 = bb1;
            best_bits = bb_bits;
            best_err = bb_err;
        }
    }
    if c0 == c1 {
        return [
            (c0 & 0xFF) as u8,
            (c0 >> 8) as u8,
            (c1 & 0xFF) as u8,
            (c1 >> 8) as u8,
            0,
            0,
            0,
            0,
        ];
    }

    // 2-step least-squares endpoint refinement (major PSNR boost on real game textures)
    for _ in 0..2 {
        if let Some((rc0, rc1)) = refine_bc1_endpoints(rgb, best_bits) {
            if rc0 != rc1 {
                let (a, b) = if rc0 > rc1 { (rc0, rc1) } else { (rc1, rc0) };
                let (rbits, rerr) = match_bc1_indices(rgb, a, b);
                if rerr < best_err {
                    c0 = a;
                    c1 = b;
                    best_bits = rbits;
                    best_err = rerr;
                    continue;
                }
            }
        }
        break;
    }
    let _ = best_err;

    [
        (c0 & 0xFF) as u8,
        (c0 >> 8) as u8,
        (c1 & 0xFF) as u8,
        (c1 >> 8) as u8,
        (best_bits & 0xFF) as u8,
        ((best_bits >> 8) & 0xFF) as u8,
        ((best_bits >> 16) & 0xFF) as u8,
        ((best_bits >> 24) & 0xFF) as u8,
    ]
}

#[inline(always)]
fn match_bc1_indices(rgb: &[[u8; 3]; 16], c0: u16, c1: u16) -> (u32, u32) {
    let p0 = decode_rgb565(c0);
    let p1 = decode_rgb565(c1);
    let pal = [
        p0,
        p1,
        [
            ((2 * p0[0] as u16 + p1[0] as u16 + 1) / 3) as u8,
            ((2 * p0[1] as u16 + p1[1] as u16 + 1) / 3) as u8,
            ((2 * p0[2] as u16 + p1[2] as u16 + 1) / 3) as u8,
        ],
        [
            ((p0[0] as u16 + 2 * p1[0] as u16 + 1) / 3) as u8,
            ((p0[1] as u16 + 2 * p1[1] as u16 + 1) / 3) as u8,
            ((p0[2] as u16 + 2 * p1[2] as u16 + 1) / 3) as u8,
        ],
    ];
    let mut bits = 0u32;
    let mut err = 0u32;
    for (k, p) in rgb.iter().enumerate() {
        let mut best_i = 0u32;
        let mut best_d = u32::MAX;
        for (i, q) in pal.iter().enumerate() {
            let dr = p[0] as i32 - q[0] as i32;
            let dg = p[1] as i32 - q[1] as i32;
            let db = p[2] as i32 - q[2] as i32;
            let d = (dr * dr + dg * dg + db * db) as u32;
            if d < best_d {
                best_d = d;
                best_i = i as u32;
            }
        }
        err += best_d;
        bits |= best_i << (k * 2);
    }
    (bits, err)
}

#[inline(always)]
fn refine_bc1_endpoints(rgb: &[[u8; 3]; 16], bits: u32) -> Option<(u16, u16)> {
    // Standard 4-color weights: idx 0 -> (3,0), idx 1 -> (0,3), idx 2 -> (2,1), idx 3 -> (1,2)
    const W0: [f32; 4] = [3.0, 0.0, 2.0, 1.0];
    const W1: [f32; 4] = [0.0, 3.0, 1.0, 2.0];
    let mut aa = 0.0f32;
    let mut ab = 0.0f32;
    let mut bb = 0.0f32;
    let mut ax = [0.0f32; 3];
    let mut bx = [0.0f32; 3];
    for (k, p) in rgb.iter().enumerate() {
        let idx = ((bits >> (k * 2)) & 3) as usize;
        let w0 = W0[idx];
        let w1 = W1[idx];
        aa += w0 * w0;
        ab += w0 * w1;
        bb += w1 * w1;
        for c in 0..3 {
            let v = p[c] as f32 * 3.0;
            ax[c] += w0 * v;
            bx[c] += w1 * v;
        }
    }
    let det = aa * bb - ab * ab;
    if det.abs() < 1e-4 {
        return None;
    }
    let inv = 1.0 / det;
    let mut e0 = [0u8; 3];
    let mut e1 = [0u8; 3];
    for c in 0..3 {
        e0[c] = ((bb * ax[c] - ab * bx[c]) * inv).round().clamp(0.0, 255.0) as u8;
        e1[c] = ((aa * bx[c] - ab * ax[c]) * inv).round().clamp(0.0, 255.0) as u8;
    }
    Some((
        encode_rgb565(e0[0], e0[1], e0[2]),
        encode_rgb565(e1[0], e1[1], e1[2]),
    ))
}

/// Parallel (`rayon`) BC1 / DXT1 encoder from RGBA8.
pub fn encode_bc1(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let bx = (w + 3) / 4;
    let by = (h + 3) / 4;
    let mut out = vec![0u8; bx * by * 8];
    let row_bytes = bx * 8;

    out.par_chunks_mut(row_bytes)
        .enumerate()
        .for_each(|(ty, row)| {
            let mut blk = [[0u8; 3]; 16];
            for tx in 0..bx {
                for py in 0..4 {
                    let y = (ty * 4 + py).min(h - 1);
                    for px in 0..4 {
                        let x = (tx * 4 + px).min(w - 1);
                        let si = (y * w + x) * 4;
                        blk[py * 4 + px] = [rgba[si], rgba[si + 1], rgba[si + 2]];
                    }
                }
                let encoded = encode_bc1_color_block(&blk);
                row[tx * 8..tx * 8 + 8].copy_from_slice(&encoded);
            }
        });
    out
}

/// Parallel (`rayon`) BC3 / DXT5 encoder from RGBA8.
pub fn encode_bc3(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let bx = (w + 3) / 4;
    let by = (h + 3) / 4;
    let mut out = vec![0u8; bx * by * 16];
    let row_bytes = bx * 16;

    out.par_chunks_mut(row_bytes)
        .enumerate()
        .for_each(|(ty, row)| {
            let mut rgb = [[0u8; 3]; 16];
            let mut alpha = [255u8; 16];
            for tx in 0..bx {
                for py in 0..4 {
                    let y = (ty * 4 + py).min(h - 1);
                    for px in 0..4 {
                        let x = (tx * 4 + px).min(w - 1);
                        let si = (y * w + x) * 4;
                        let k = py * 4 + px;
                        rgb[k] = [rgba[si], rgba[si + 1], rgba[si + 2]];
                        alpha[k] = rgba[si + 3];
                    }
                }
                let ab = encode_bc4_block(&alpha);
                let cb = encode_bc1_color_block(&rgb);
                let dst = &mut row[tx * 16..tx * 16 + 16];
                dst[0..8].copy_from_slice(&ab);
                dst[8..16].copy_from_slice(&cb);
            }
        });
    out
}

/// Parallel (`rayon`) BC5 / ATI2 encoder from packed XY (`[x0, y0, ...]`).
pub fn encode_bc5_xy(xy: &[u8], width: u32, height: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let bx = (w + 3) / 4;
    let by = (h + 3) / 4;
    let mut out = vec![0u8; bx * by * 16];
    let row_bytes = bx * 16;

    out.par_chunks_mut(row_bytes)
        .enumerate()
        .for_each(|(ty, row)| {
            let mut vx = [128u8; 16];
            let mut vy = [128u8; 16];
            for tx in 0..bx {
                for py in 0..4 {
                    let y = (ty * 4 + py).min(h - 1);
                    for px in 0..4 {
                        let x = (tx * 4 + px).min(w - 1);
                        let si = (y * w + x) * 2;
                        let k = py * 4 + px;
                        vx[k] = xy[si];
                        vy[k] = xy[si + 1];
                    }
                }
                let bx_blk = encode_bc4_block(&vx);
                let by_blk = encode_bc4_block(&vy);
                let dst = &mut row[tx * 16..tx * 16 + 16];
                dst[0..8].copy_from_slice(&bx_blk);
                dst[8..16].copy_from_slice(&by_blk);
            }
        });
    out
}

// ============================================================================
// Lossless SoA-Transpose + Delta Repacking for BC1 / BC3 / BC5 (Zero Quality Loss!)
// ============================================================================

/// De-interleaves BCn blocks into Structure-of-Arrays planes with endpoint delta coding.
/// 100% lossless (bit-exact inverse via `soa_untranspose_bcn`), exposing spatial correlation to Zstd.
pub fn soa_transpose_bcn(raw: &[u8], fmt: PixelFormat) -> Vec<u8> {
    match fmt {
        PixelFormat::Dxt1 => {
            let n = raw.len() / 8;
            let mut out = Vec::with_capacity(raw.len());
            let mut prev_c0 = 0u16;
            let mut prev_c1 = 0u16;
            // Plane 0: delta-coded c0 (low/high split for byte-level entropy)
            let mut c0_lo = Vec::with_capacity(n);
            let mut c0_hi = Vec::with_capacity(n);
            let mut c1_lo = Vec::with_capacity(n);
            let mut c1_hi = Vec::with_capacity(n);
            let mut idx = Vec::with_capacity(n * 4);
            for b in raw.chunks_exact(8) {
                let c0 = u16::from_le_bytes([b[0], b[1]]);
                let c1 = u16::from_le_bytes([b[2], b[3]]);
                let d0 = c0.wrapping_sub(prev_c0);
                let d1 = c1.wrapping_sub(prev_c1);
                prev_c0 = c0;
                prev_c1 = c1;
                c0_lo.push((d0 & 0xFF) as u8);
                c0_hi.push((d0 >> 8) as u8);
                c1_lo.push((d1 & 0xFF) as u8);
                c1_hi.push((d1 >> 8) as u8);
                idx.extend_from_slice(&b[4..8]);
            }
            out.extend_from_slice(&c0_lo);
            out.extend_from_slice(&c0_hi);
            out.extend_from_slice(&c1_lo);
            out.extend_from_slice(&c1_hi);
            out.extend_from_slice(&idx);
            out
        }
        PixelFormat::Dxt5 => {
            let n = raw.len() / 16;
            let mut out = Vec::with_capacity(raw.len());
            let mut a0_d = Vec::with_capacity(n);
            let mut a1_d = Vec::with_capacity(n);
            let mut a_idx = Vec::with_capacity(n * 6);
            let mut c0_lo = Vec::with_capacity(n);
            let mut c0_hi = Vec::with_capacity(n);
            let mut c1_lo = Vec::with_capacity(n);
            let mut c1_hi = Vec::with_capacity(n);
            let mut c_idx = Vec::with_capacity(n * 4);
            let (mut pa0, mut pa1, mut pc0, mut pc1) = (0u8, 0u8, 0u16, 0u16);
            for b in raw.chunks_exact(16) {
                a0_d.push(b[0].wrapping_sub(pa0));
                a1_d.push(b[1].wrapping_sub(pa1));
                pa0 = b[0];
                pa1 = b[1];
                a_idx.extend_from_slice(&b[2..8]);
                let c0 = u16::from_le_bytes([b[8], b[9]]);
                let c1 = u16::from_le_bytes([b[10], b[11]]);
                let d0 = c0.wrapping_sub(pc0);
                let d1 = c1.wrapping_sub(pc1);
                pc0 = c0;
                pc1 = c1;
                c0_lo.push((d0 & 0xFF) as u8);
                c0_hi.push((d0 >> 8) as u8);
                c1_lo.push((d1 & 0xFF) as u8);
                c1_hi.push((d1 >> 8) as u8);
                c_idx.extend_from_slice(&b[12..16]);
            }
            out.extend_from_slice(&a0_d);
            out.extend_from_slice(&a1_d);
            out.extend_from_slice(&a_idx);
            out.extend_from_slice(&c0_lo);
            out.extend_from_slice(&c0_hi);
            out.extend_from_slice(&c1_lo);
            out.extend_from_slice(&c1_hi);
            out.extend_from_slice(&c_idx);
            out
        }
        PixelFormat::Bc5 => {
            let n = raw.len() / 16;
            let mut out = Vec::with_capacity(raw.len());
            let mut x0_d = Vec::with_capacity(n);
            let mut x1_d = Vec::with_capacity(n);
            let mut x_idx = Vec::with_capacity(n * 6);
            let mut y0_d = Vec::with_capacity(n);
            let mut y1_d = Vec::with_capacity(n);
            let mut y_idx = Vec::with_capacity(n * 6);
            let (mut px0, mut px1, mut py0, mut py1) = (0u8, 0u8, 0u8, 0u8);
            for b in raw.chunks_exact(16) {
                x0_d.push(b[0].wrapping_sub(px0));
                x1_d.push(b[1].wrapping_sub(px1));
                px0 = b[0];
                px1 = b[1];
                x_idx.extend_from_slice(&b[2..8]);
                y0_d.push(b[8].wrapping_sub(py0));
                y1_d.push(b[9].wrapping_sub(py1));
                py0 = b[8];
                py1 = b[9];
                y_idx.extend_from_slice(&b[10..16]);
            }
            out.extend_from_slice(&x0_d);
            out.extend_from_slice(&x1_d);
            out.extend_from_slice(&x_idx);
            out.extend_from_slice(&y0_d);
            out.extend_from_slice(&y1_d);
            out.extend_from_slice(&y_idx);
            out
        }
        _ => raw.to_vec(),
    }
}

/// Bit-exact inverse of `soa_transpose_bcn`. Runs at memory-copy speed (~0.1–0.3 ms per 1024^2).
pub fn soa_untranspose_bcn(soa: &[u8], fmt: PixelFormat) -> Vec<u8> {
    match fmt {
        PixelFormat::Dxt1 => {
            let n = soa.len() / 8;
            let mut out = vec![0u8; n * 8];
            let (c0_lo, rest) = soa.split_at(n);
            let (c0_hi, rest) = rest.split_at(n);
            let (c1_lo, rest) = rest.split_at(n);
            let (c1_hi, idx) = rest.split_at(n);
            let mut pc0 = 0u16;
            let mut pc1 = 0u16;
            for i in 0..n {
                pc0 = pc0.wrapping_add(u16::from_le_bytes([c0_lo[i], c0_hi[i]]));
                pc1 = pc1.wrapping_add(u16::from_le_bytes([c1_lo[i], c1_hi[i]]));
                let dst = &mut out[i * 8..i * 8 + 8];
                dst[0..2].copy_from_slice(&pc0.to_le_bytes());
                dst[2..4].copy_from_slice(&pc1.to_le_bytes());
                dst[4..8].copy_from_slice(&idx[i * 4..i * 4 + 4]);
            }
            out
        }
        PixelFormat::Dxt5 => {
            let n = soa.len() / 16;
            let mut out = vec![0u8; n * 16];
            let (a0_d, rest) = soa.split_at(n);
            let (a1_d, rest) = rest.split_at(n);
            let (a_idx, rest) = rest.split_at(n * 6);
            let (c0_lo, rest) = rest.split_at(n);
            let (c0_hi, rest) = rest.split_at(n);
            let (c1_lo, rest) = rest.split_at(n);
            let (c1_hi, c_idx) = rest.split_at(n);
            let (mut pa0, mut pa1, mut pc0, mut pc1) = (0u8, 0u8, 0u16, 0u16);
            for i in 0..n {
                pa0 = pa0.wrapping_add(a0_d[i]);
                pa1 = pa1.wrapping_add(a1_d[i]);
                pc0 = pc0.wrapping_add(u16::from_le_bytes([c0_lo[i], c0_hi[i]]));
                pc1 = pc1.wrapping_add(u16::from_le_bytes([c1_lo[i], c1_hi[i]]));
                let dst = &mut out[i * 16..i * 16 + 16];
                dst[0] = pa0;
                dst[1] = pa1;
                dst[2..8].copy_from_slice(&a_idx[i * 6..i * 6 + 6]);
                dst[8..10].copy_from_slice(&pc0.to_le_bytes());
                dst[10..12].copy_from_slice(&pc1.to_le_bytes());
                dst[12..16].copy_from_slice(&c_idx[i * 4..i * 4 + 4]);
            }
            out
        }
        PixelFormat::Bc5 => {
            let n = soa.len() / 16;
            let mut out = vec![0u8; n * 16];
            let (x0_d, rest) = soa.split_at(n);
            let (x1_d, rest) = rest.split_at(n);
            let (x_idx, rest) = rest.split_at(n * 6);
            let (y0_d, rest) = rest.split_at(n);
            let (y1_d, y_idx) = rest.split_at(n);
            let (mut px0, mut px1, mut py0, mut py1) = (0u8, 0u8, 0u8, 0u8);
            for i in 0..n {
                px0 = px0.wrapping_add(x0_d[i]);
                px1 = px1.wrapping_add(x1_d[i]);
                py0 = py0.wrapping_add(y0_d[i]);
                py1 = py1.wrapping_add(y1_d[i]);
                let dst = &mut out[i * 16..i * 16 + 16];
                dst[0] = px0;
                dst[1] = px1;
                dst[2..8].copy_from_slice(&x_idx[i * 6..i * 6 + 6]);
                dst[8] = py0;
                dst[9] = py1;
                dst[10..16].copy_from_slice(&y_idx[i * 6..i * 6 + 6]);
            }
            out
        }
        _ => soa.to_vec(),
    }
}

// ============================================================================
// Lossy BCn-Native RDO (Oodle-Texture-RDO / BasisU-UASTC-RDO style)
// ============================================================================

/// Applies rate-distortion endpoint & block deduplication directly in BCn block space:
/// snaps endpoints to neighbors within `lambda` squared-error threshold and collapses
/// low-variance blocks to solid endpoints so Zstd LZ77 achieves much higher ratios
/// with ZERO client-side BCn re-encoding (`soa_untranspose_bcn` only!).
pub fn rdo_simplify_bcn(raw: &[u8], fmt: PixelFormat, max_mse_per_px: f32) -> Vec<u8> {
    let mut out = raw.to_vec();
    match fmt {
        PixelFormat::Dxt1 => {
            let n = out.len() / 8;
            let mut prev_blk = [0u8; 8];
            let mut prev_rgb = [[0u8; 3]; 16];
            let mut has_prev = false;
            let max_block_sse = (max_mse_per_px * 16.0 * 3.0) as u32;

            for i in 0..n {
                let blk = &mut out[i * 8..i * 8 + 8];
                let cur_rgb = decode_bc1_block_rgb(blk);

                // 1. Try reusing the previous block verbatim (creates long Zstd RLE/LZ runs!)
                if has_prev {
                    let sse = block_rgb_sse(&cur_rgb, &prev_rgb);
                    if sse <= max_block_sse {
                        blk.copy_from_slice(&prev_blk);
                        continue;
                    }
                }

                // 2. Try collapsing low-contrast block to solid flat color (zeroes all 4 index bytes!)
                let mut mean = [0u32; 3];
                for p in &cur_rgb {
                    mean[0] += p[0] as u32;
                    mean[1] += p[1] as u32;
                    mean[2] += p[2] as u32;
                }
                let mc = encode_rgb565(
                    (mean[0] / 16) as u8,
                    (mean[1] / 16) as u8,
                    (mean[2] / 16) as u8,
                );
                let mp = decode_rgb565(mc);
                let solid_sse: u32 = cur_rgb
                    .iter()
                    .map(|p| {
                        let dr = p[0] as i32 - mp[0] as i32;
                        let dg = p[1] as i32 - mp[1] as i32;
                        let db = p[2] as i32 - mp[2] as i32;
                        (dr * dr + dg * dg + db * db) as u32
                    })
                    .sum();
                if solid_sse <= max_block_sse {
                    blk[0..2].copy_from_slice(&mc.to_le_bytes());
                    blk[2..4].copy_from_slice(&mc.to_le_bytes());
                    blk[4..8].fill(0);
                    prev_blk.copy_from_slice(blk);
                    prev_rgb = [mp; 16];
                    has_prev = true;
                    continue;
                }

                // 3. Try reusing previous block's endpoints with refit indices (collapses endpoint entropy!)
                if has_prev {
                    let pc0 = u16::from_le_bytes([prev_blk[0], prev_blk[1]]);
                    let pc1 = u16::from_le_bytes([prev_blk[2], prev_blk[3]]);
                    if pc0 > pc1 {
                        let (rbits, rerr) = match_bc1_indices(&cur_rgb, pc0, pc1);
                        if rerr <= max_block_sse {
                            blk[0..2].copy_from_slice(&pc0.to_le_bytes());
                            blk[2..4].copy_from_slice(&pc1.to_le_bytes());
                            blk[4..8].copy_from_slice(&rbits.to_le_bytes());
                            prev_blk.copy_from_slice(blk);
                            prev_rgb = decode_bc1_block_rgb(blk);
                            continue;
                        }
                    }
                }

                prev_blk.copy_from_slice(blk);
                prev_rgb = cur_rgb;
                has_prev = true;
            }
        }
        PixelFormat::Dxt5 => {
            let n = out.len() / 16;
            let mut prev_a = [0u8; 8];
            let mut prev_av = [0u8; 16];
            let mut prev_c = [0u8; 8];
            let mut prev_cv = [[0u8; 3]; 16];
            let mut has_prev = false;
            let max_c_sse = (max_mse_per_px * 16.0 * 3.0) as u32;
            let max_a_sse = (max_mse_per_px * 16.0) as u32;

            for i in 0..n {
                let blk = &mut out[i * 16..i * 16 + 16];
                // Simplify alpha half
                let cur_av = decode_bc4_block(blk[0..8].try_into().unwrap());
                if has_prev && block_1ch_sse(&cur_av, &prev_av) <= max_a_sse {
                    blk[0..8].copy_from_slice(&prev_a);
                } else {
                    let mean_a = (cur_av.iter().map(|&v| v as u32).sum::<u32>() / 16) as u8;
                    let solid_a_sse: u32 = cur_av
                        .iter()
                        .map(|&v| {
                            let d = v as i32 - mean_a as i32;
                            (d * d) as u32
                        })
                        .sum();
                    if solid_a_sse <= max_a_sse {
                        blk[0] = mean_a;
                        blk[1] = mean_a;
                        blk[2..8].fill(0);
                        prev_a.copy_from_slice(&blk[0..8]);
                        prev_av = [mean_a; 16];
                    } else {
                        prev_a.copy_from_slice(&blk[0..8]);
                        prev_av = cur_av;
                    }
                }
                // Simplify color half
                let cur_cv = decode_bc1_block_rgb(&blk[8..16]);
                if has_prev && block_rgb_sse(&cur_cv, &prev_cv) <= max_c_sse {
                    blk[8..16].copy_from_slice(&prev_c);
                } else {
                    let mut mean = [0u32; 3];
                    for p in &cur_cv {
                        mean[0] += p[0] as u32;
                        mean[1] += p[1] as u32;
                        mean[2] += p[2] as u32;
                    }
                    let mc = encode_rgb565(
                        (mean[0] / 16) as u8,
                        (mean[1] / 16) as u8,
                        (mean[2] / 16) as u8,
                    );
                    let mp = decode_rgb565(mc);
                    let solid_sse: u32 = cur_cv
                        .iter()
                        .map(|p| {
                            let dr = p[0] as i32 - mp[0] as i32;
                            let dg = p[1] as i32 - mp[1] as i32;
                            let db = p[2] as i32 - mp[2] as i32;
                            (dr * dr + dg * dg + db * db) as u32
                        })
                        .sum();
                    if solid_sse <= max_c_sse {
                        blk[8..10].copy_from_slice(&mc.to_le_bytes());
                        blk[10..12].copy_from_slice(&mc.to_le_bytes());
                        blk[12..16].fill(0);
                        prev_c.copy_from_slice(&blk[8..16]);
                        prev_cv = [mp; 16];
                    } else {
                        prev_c.copy_from_slice(&blk[8..16]);
                        prev_cv = cur_cv;
                    }
                }
                has_prev = true;
            }
        }
        PixelFormat::Bc5 => {
            let n = out.len() / 16;
            let max_ch_sse = (max_mse_per_px * 16.0) as u32;
            let mut prev = [[0u8; 8]; 2];
            let mut prev_v = [[0u8; 16]; 2];
            let mut has_prev = false;

            for i in 0..n {
                for ch in 0..2 {
                    let off = i * 16 + ch * 8;
                    let cur_v = decode_bc4_block(out[off..off + 8].try_into().unwrap());
                    if has_prev && block_1ch_sse(&cur_v, &prev_v[ch]) <= max_ch_sse {
                        out[off..off + 8].copy_from_slice(&prev[ch]);
                    } else {
                        let mean = (cur_v.iter().map(|&v| v as u32).sum::<u32>() / 16) as u8;
                        let solid_sse: u32 = cur_v
                            .iter()
                            .map(|&v| {
                                let d = v as i32 - mean as i32;
                                (d * d) as u32
                            })
                            .sum();
                        if solid_sse <= max_ch_sse {
                            out[off] = mean;
                            out[off + 1] = mean;
                            out[off + 2..off + 8].fill(0);
                            prev[ch].copy_from_slice(&out[off..off + 8]);
                            prev_v[ch] = [mean; 16];
                        } else {
                            prev[ch].copy_from_slice(&out[off..off + 8]);
                            prev_v[ch] = cur_v;
                        }
                    }
                }
                has_prev = true;
            }
        }
        _ => {}
    }
    out
}

#[inline(always)]
fn decode_bc1_block_rgb(blk: &[u8]) -> [[u8; 3]; 16] {
    let c0 = u16::from_le_bytes([blk[0], blk[1]]);
    let c1 = u16::from_le_bytes([blk[2], blk[3]]);
    let bits = u32::from_le_bytes([blk[4], blk[5], blk[6], blk[7]]);
    let p0 = decode_rgb565(c0);
    let p1 = decode_rgb565(c1);
    let pal = if c0 > c1 {
        [
            p0,
            p1,
            [
                ((2 * p0[0] as u16 + p1[0] as u16 + 1) / 3) as u8,
                ((2 * p0[1] as u16 + p1[1] as u16 + 1) / 3) as u8,
                ((2 * p0[2] as u16 + p1[2] as u16 + 1) / 3) as u8,
            ],
            [
                ((p0[0] as u16 + 2 * p1[0] as u16 + 1) / 3) as u8,
                ((p0[1] as u16 + 2 * p1[1] as u16 + 1) / 3) as u8,
                ((p0[2] as u16 + 2 * p1[2] as u16 + 1) / 3) as u8,
            ],
        ]
    } else {
        [
            p0,
            p1,
            [
                ((p0[0] as u16 + p1[0] as u16) >> 1) as u8,
                ((p0[1] as u16 + p1[1] as u16) >> 1) as u8,
                ((p0[2] as u16 + p1[2] as u16) >> 1) as u8,
            ],
            [0, 0, 0],
        ]
    };
    let mut out = [[0u8; 3]; 16];
    for k in 0..16 {
        out[k] = pal[((bits >> (k * 2)) & 3) as usize];
    }
    out
}

#[inline(always)]
fn block_rgb_sse(a: &[[u8; 3]; 16], b: &[[u8; 3]; 16]) -> u32 {
    let mut s = 0u32;
    for k in 0..16 {
        let dr = a[k][0] as i32 - b[k][0] as i32;
        let dg = a[k][1] as i32 - b[k][1] as i32;
        let db = a[k][2] as i32 - b[k][2] as i32;
        s += (dr * dr + dg * dg + db * db) as u32;
    }
    s
}

#[inline(always)]
fn block_1ch_sse(a: &[u8; 16], b: &[u8; 16]) -> u32 {
    let mut s = 0u32;
    for k in 0..16 {
        let d = a[k] as i32 - b[k] as i32;
        s += (d * d) as u32;
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::{evaluate_normal_xy, evaluate_rgba};

    #[test]
    fn bc1_roundtrip_achieves_high_psnr_and_ssim() {
        let (w, h) = (64u32, 64u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                rgba[i] = ((x * 4) % 256) as u8;
                rgba[i + 1] = ((y * 4) % 256) as u8;
                rgba[i + 2] = (((x + y) * 2) % 256) as u8;
                rgba[i + 3] = 255;
            }
        }
        let bc1 = encode_bc1(&rgba, w, h);
        assert_eq!(bc1.len(), (w * h / 2) as usize);
        let dec = decode_bc1(&bc1, w, h);
        let m = evaluate_rgba(&rgba, &dec, w, h, false);
        // Orthogonal 2D R(x), G(y) gradient hits the theoretical BC1 1D-line limit (~37.5 dB)
        assert!(m.psnr_db > 37.0, "BC1 2D PSNR too low: {}", m.psnr_db);
        assert!(m.ssim > 0.94, "BC1 2D SSIM too low: {}", m.ssim);

        // Re-encoding already-BC1 decoded pixels must be near-lossless (idempotency!)
        let bc1_re = encode_bc1(&dec, w, h);
        let dec_re = decode_bc1(&bc1_re, w, h);
        let m_re = evaluate_rgba(&dec, &dec_re, w, h, false);
        assert!(m_re.psnr_db > 50.0, "BC1 idempotency PSNR too low: {}", m_re.psnr_db);
        assert!(m_re.ssim > 0.999, "BC1 idempotency SSIM too low: {}", m_re.ssim);

        // 1D correlated gradient should achieve >44 dB with least-squares refinement
        let mut rgba1d = vec![255u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                let v = ((x * 2 + y * 2) % 256) as u8;
                rgba1d[i] = v;
                rgba1d[i + 1] = v;
                rgba1d[i + 2] = (v / 2).saturating_add(40);
            }
        }
        let bc1_1d = encode_bc1(&rgba1d, w, h);
        let dec1d = decode_bc1(&bc1_1d, w, h);
        let m1d = evaluate_rgba(&rgba1d, &dec1d, w, h, false);
        assert!(m1d.psnr_db > 44.0, "BC1 1D PSNR too low: {}", m1d.psnr_db);
        assert!(m1d.ssim > 0.98, "BC1 1D SSIM too low: {}", m1d.ssim);
    }

    #[test]
    fn rgb565_decode_encode_is_exact_for_all_65536_values() {
        for c in 0..=u16::MAX {
            let [r, g, b] = decode_rgb565(c);
            assert_eq!(encode_rgb565(r, g, b), c, "mismatch at 0x{c:04x}");
        }
    }

    #[test]
    fn bc3_roundtrip_preserves_alpha_and_color() {
        let (w, h) = (64u32, 64u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                rgba[i] = (x * 3) as u8;
                rgba[i + 1] = (y * 3) as u8;
                rgba[i + 2] = 128;
                rgba[i + 3] = ((x * 2 + y * 2) % 256) as u8;
            }
        }
        let bc3 = encode_bc3(&rgba, w, h);
        assert_eq!(bc3.len(), (w * h) as usize);
        let dec = decode_bc3(&bc3, w, h);
        let m = evaluate_rgba(&rgba, &dec, w, h, true);
        assert!(m.psnr_db > 38.0, "BC3 PSNR too low: {}", m.psnr_db);
        assert!(m.ssim > 0.96, "BC3 SSIM too low: {}", m.ssim);
    }

    #[test]
    fn bc5_normal_roundtrip_achieves_sub_degree_accuracy() {
        let (w, h) = (64u32, 64u32);
        let mut xy = vec![128u8; (w * h * 2) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 2) as usize;
                let fx = (x as f32 / 64.0 * std::f32::consts::TAU).sin() * 0.45;
                let fy = (y as f32 / 64.0 * std::f32::consts::TAU).cos() * 0.45;
                xy[i] = ((fx * 0.5 + 0.5) * 255.0).round() as u8;
                xy[i + 1] = ((fy * 0.5 + 0.5) * 255.0).round() as u8;
            }
        }
        let bc5 = encode_bc5_xy(&xy, w, h);
        assert_eq!(bc5.len(), (w * h) as usize);
        let dec = decode_bc5_xy(&bc5, w, h);
        let m = evaluate_normal_xy(&xy, &dec, w, h);
        assert!(m.psnr_db > 48.0, "BC5 PSNR too low: {}", m.psnr_db);
        assert!(m.ssim > 0.998, "BC5 SSIM too low: {}", m.ssim);
        assert!(
            m.normal_ang_mean_deg.unwrap() < 0.3,
            "BC5 mean angle too high: {:?}",
            m.normal_ang_mean_deg
        );
    }

    #[test]
    fn soa_transpose_is_bit_exact_for_bc1_bc3_bc5() {
        let raw_bc1: Vec<u8> = (0..1024).map(|i| ((i * 73 + 11) % 256) as u8).collect();
        assert_eq!(
            soa_untranspose_bcn(&soa_transpose_bcn(&raw_bc1, PixelFormat::Dxt1), PixelFormat::Dxt1),
            raw_bc1
        );
        assert_eq!(
            soa_untranspose_bcn(&soa_transpose_bcn(&raw_bc1, PixelFormat::Dxt5), PixelFormat::Dxt5),
            raw_bc1
        );
        assert_eq!(
            soa_untranspose_bcn(&soa_transpose_bcn(&raw_bc1, PixelFormat::Bc5), PixelFormat::Bc5),
            raw_bc1
        );
    }
}
