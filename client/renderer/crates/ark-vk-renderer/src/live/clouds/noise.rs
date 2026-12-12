//! Deterministic tileable Perlin/Worley/weather/blue-noise LUT generators.

use super::*;

// ============================================================================
// Deterministic Periodic 3D/2D Noise Math (Perlin, Worley, Weather, Blue Noise)
// ============================================================================

#[inline]
pub(super) fn pcg32_mix(mut x: u32) -> u32 {
    x = x.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
    let word = ((x >> ((x >> 28).wrapping_add(4))) ^ x).wrapping_mul(277_803_737);
    (word >> 22) ^ word
}

#[inline]
pub(super) fn hash3(x: u32, y: u32, z: u32, seed: u32) -> u32 {
    let mut h = seed ^ x.wrapping_mul(374_761_393);
    h = pcg32_mix(h ^ y.wrapping_mul(668_265_263));
    pcg32_mix(h ^ z.wrapping_mul(2_246_822_519))
}

#[inline]
pub(super) fn hash2(x: u32, y: u32, seed: u32) -> u32 {
    let h = seed ^ x.wrapping_mul(374_761_393);
    pcg32_mix(h ^ y.wrapping_mul(668_265_263))
}

#[inline]
pub(super) fn wrap_i32(v: i32, period: i32) -> u32 {
    if period > 0 && (period & (period - 1)) == 0 {
        (v & (period - 1)) as u32
    } else {
        let r = v % period;
        if r < 0 {
            (r + period) as u32
        } else {
            r as u32
        }
    }
}

#[inline]
pub(super) fn fade(t: f32) -> f32 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

#[inline]
pub(super) fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
pub(super) fn remap_clamped(v: f32, old_min: f32, old_max: f32, new_min: f32, new_max: f32) -> f32 {
    let t = ((v - old_min) / (old_max - old_min).max(1e-6)).clamp(0.0, 1.0);
    new_min + t * (new_max - new_min)
}

#[inline]
pub(super) fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// 12 standard Ken Perlin unit-edge 3D gradient vectors (exact zero-mean isotropic distribution).
const GRAD3: [[f32; 3]; 12] = [
    [1.0, 1.0, 0.0],
    [-1.0, 1.0, 0.0],
    [1.0, -1.0, 0.0],
    [-1.0, -1.0, 0.0],
    [1.0, 0.0, 1.0],
    [-1.0, 0.0, 1.0],
    [1.0, 0.0, -1.0],
    [-1.0, 0.0, -1.0],
    [0.0, 1.0, 1.0],
    [0.0, -1.0, 1.0],
    [0.0, 1.0, -1.0],
    [0.0, -1.0, -1.0],
];

/// Strictly periodic 3D gradient Perlin noise over `[0, 1)^3` with integer tile `period`, returning `[0, 1]`.
pub(super) fn periodic_perlin3(u: f32, v: f32, w: f32, period: u32, seed: u32) -> f32 {
    let p = period as i32;
    let pf = period as f32;
    let x = u * pf;
    let y = v * pf;
    let z = w * pf;

    let ix = x.floor() as i32;
    let iy = y.floor() as i32;
    let iz = z.floor() as i32;

    let fx = x - ix as f32;
    let fy = y - iy as f32;
    let fz = z - iz as f32;

    let tx = fade(fx);
    let ty = fade(fy);
    let tz = fade(fz);

    let x0 = wrap_i32(ix, p);
    let x1 = wrap_i32(ix + 1, p);
    let y0 = wrap_i32(iy, p);
    let y1 = wrap_i32(iy + 1, p);
    let z0 = wrap_i32(iz, p);
    let z1 = wrap_i32(iz + 1, p);

    let gdot = |cx: u32, cy: u32, cz: u32, dx: f32, dy: f32, dz: f32| -> f32 {
        let g = GRAD3[(hash3(cx, cy, cz, seed) % 12) as usize];
        g[0] * dx + g[1] * dy + g[2] * dz
    };

    let c000 = gdot(x0, y0, z0, fx, fy, fz);
    let c100 = gdot(x1, y0, z0, fx - 1.0, fy, fz);
    let c010 = gdot(x0, y1, z0, fx, fy - 1.0, fz);
    let c110 = gdot(x1, y1, z0, fx - 1.0, fy - 1.0, fz);
    let c001 = gdot(x0, y0, z1, fx, fy, fz - 1.0);
    let c101 = gdot(x1, y0, z1, fx - 1.0, fy, fz - 1.0);
    let c011 = gdot(x0, y1, z1, fx, fy - 1.0, fz - 1.0);
    let c111 = gdot(x1, y1, z1, fx - 1.0, fy - 1.0, fz - 1.0);

    let x00 = lerp(c000, c100, tx);
    let x10 = lerp(c010, c110, tx);
    let x01 = lerp(c001, c101, tx);
    let x11 = lerp(c011, c111, tx);
    let y0v = lerp(x00, x10, ty);
    let y1v = lerp(x01, x11, ty);
    let val = lerp(y0v, y1v, tz);

    // 3D Perlin range is approximately [-0.87, 0.87]; map smoothly into [0, 1].
    (val * 0.58 + 0.5).clamp(0.0, 1.0)
}

/// 4-octave periodic 3D Perlin FBM with base frequency `base_freq`.
pub(super) fn periodic_perlin3_fbm(u: f32, v: f32, w: f32, base_freq: u32, seed: u32) -> f32 {
    let mut sum = 0.0;
    let mut amp = 0.5;
    let mut norm = 0.0;
    let mut freq = base_freq;
    for oct in 0..4u32 {
        sum += amp * periodic_perlin3(u, v, w, freq, seed.wrapping_add(oct.wrapping_mul(1_013_904_223)));
        norm += amp;
        amp *= 0.5;
        freq *= 2;
    }
    sum / norm
}

/// Precomputed periodic 3D Worley cell-point table for fast O(27) voxel evaluation.
pub(super) struct PeriodicWorleyGrid3 {
    period: usize,
    points: Vec<[f32; 3]>,
}

impl PeriodicWorleyGrid3 {
    pub(super) fn new(period: u32, seed: u32) -> Self {
        let p = period as usize;
        let mut points = Vec::with_capacity(p * p * p);
        for z in 0..period {
            for y in 0..period {
                for x in 0..period {
                    let h1 = hash3(x, y, z, seed);
                    let h2 = pcg32_mix(h1 ^ 0x9E37_79B9);
                    let h3 = pcg32_mix(h2 ^ 0x85EB_CA6B);
                    points.push([
                        (h1 & 0xFFFF) as f32 / 65_535.0,
                        (h2 & 0xFFFF) as f32 / 65_535.0,
                        (h3 & 0xFFFF) as f32 / 65_535.0,
                    ]);
                }
            }
        }
        Self { period: p, points }
    }

    /// Evaluates inverted cellular Worley distance (`1.0` at puff center, `0.0` at ridge) at `(u, v, w) in [0, 1)^3`.
    #[inline]
    pub(super) fn sample_inverted(&self, u: f32, v: f32, w: f32) -> f32 {
        let p = self.period as i32;
        let pf = self.period as f32;
        let x = u * pf;
        let y = v * pf;
        let z = w * pf;

        let ix = x.floor() as i32;
        let iy = y.floor() as i32;
        let iz = z.floor() as i32;
        let fx = x - ix as f32;
        let fy = y - iy as f32;
        let fz = z - iz as f32;

        let mut min_d2 = 4.0f32;
        let p_u = self.period;
        for dz in -1..=1 {
            let cz = wrap_i32(iz + dz, p) as usize;
            let z_off = cz * p_u * p_u;
            for dy in -1..=1 {
                let cy = wrap_i32(iy + dy, p) as usize;
                let yz_off = z_off + cy * p_u;
                for dx in -1..=1 {
                    let cx = wrap_i32(ix + dx, p) as usize;
                    let pt = self.points[yz_off + cx];
                    let rx = dx as f32 + pt[0] - fx;
                    let ry = dy as f32 + pt[1] - fy;
                    let rz = dz as f32 + pt[2] - fz;
                    let d2 = rx * rx + ry * ry + rz * rz;
                    if d2 < min_d2 {
                        min_d2 = d2;
                    }
                }
            }
        }
        (1.0 - min_d2.sqrt().min(1.0)).clamp(0.0, 1.0)
    }
}

/// Generates the `dim^3` RGBA8 strictly tileable 3D Perlin-Worley base shape volume.
///
/// Channel layout (Schneider / Hillaire / UE5 Nubis convention):
/// - `R`: Perlin-Worley FBM (base billow envelope)
/// - `G`: Multi-octave inverted Worley (`freq = 4, 8, 16`)
/// - `B`: Multi-octave inverted Worley (`freq = 8, 16, 32`)
/// - `A`: High-frequency inverted Worley (`freq = 16, 32`)
pub fn generate_base_shape_volume_rgba8(dim: u32) -> Vec<u8> {
    let w4 = PeriodicWorleyGrid3::new(4, 0x1A2B_3C4D);
    let w8 = PeriodicWorleyGrid3::new(8, 0x5E6F_7081);
    let w16 = PeriodicWorleyGrid3::new(16, 0x92A3_B4C5);
    let w32 = PeriodicWorleyGrid3::new(32, 0xD6E7_F809);

    let n = dim as usize;
    let slice_bytes = n * n * 4;
    let mut out = vec![0u8; n * slice_bytes];
    let inv_dim = 1.0 / dim as f32;

    out.par_chunks_exact_mut(slice_bytes)
        .enumerate()
        .for_each(|(z, slice)| {
            let fw = (z as f32 + 0.5) * inv_dim;
            for y in 0..n {
                let fv = (y as f32 + 0.5) * inv_dim;
                for x in 0..n {
                    let fu = (x as f32 + 0.5) * inv_dim;

                    let p_fbm = periodic_perlin3_fbm(fu, fv, fw, 4, 0x3141_5926);
                    let g4 = w4.sample_inverted(fu, fv, fw);
                    let g8 = w8.sample_inverted(fu, fv, fw);
                    let g16 = w16.sample_inverted(fu, fv, fw);
                    let g32 = w32.sample_inverted(fu, fv, fw);

                    let worley_g = g4 * 0.625 + g8 * 0.25 + g16 * 0.125;
                    let worley_b = g8 * 0.625 + g16 * 0.25 + g32 * 0.125;
                    let worley_a = g16 * 0.65 + g32 * 0.35;

                    // Perlin-Worley remap produces rounded cauliflower cumulus silhouettes.
                    let perlin_worley = remap_clamped(p_fbm, 0.0, 1.0, worley_g * 0.55, 1.0);

                    let idx = (y * n + x) * 4;
                    slice[idx] = to_u8(perlin_worley);
                    slice[idx + 1] = to_u8(worley_g);
                    slice[idx + 2] = to_u8(worley_b);
                    slice[idx + 3] = to_u8(worley_a);
                }
            }
        });
    out
}

/// Generates the `dim^3` RGB8 strictly tileable 3D high-frequency Worley detail erosion volume.
///
/// Channel layout:
/// - `R`: Inverted Worley FBM (`freq = 4, 8`)
/// - `G`: Inverted Worley FBM (`freq = 8, 16`)
/// - `B`: Inverted Worley (`freq = 16`)
pub fn generate_detail_erosion_volume_rgb8(dim: u32) -> Vec<u8> {
    let w4 = PeriodicWorleyGrid3::new(4, 0x4242_1337);
    let w8 = PeriodicWorleyGrid3::new(8, 0x7331_2424);
    let w16 = PeriodicWorleyGrid3::new(16, 0xCAFE_BABE);

    let n = dim as usize;
    let slice_bytes = n * n * 3;
    let mut out = vec![0u8; n * slice_bytes];
    let inv_dim = 1.0 / dim as f32;

    out.par_chunks_exact_mut(slice_bytes)
        .enumerate()
        .for_each(|(z, slice)| {
            let fw = (z as f32 + 0.5) * inv_dim;
            for y in 0..n {
                let fv = (y as f32 + 0.5) * inv_dim;
                for x in 0..n {
                    let fu = (x as f32 + 0.5) * inv_dim;
                    let a = w4.sample_inverted(fu, fv, fw);
                    let b = w8.sample_inverted(fu, fv, fw);
                    let c = w16.sample_inverted(fu, fv, fw);

                    let r = a * 0.72 + b * 0.28;
                    let g = b * 0.72 + c * 0.28;

                    let idx = (y * n + x) * 3;
                    slice[idx] = to_u8(r);
                    slice[idx + 1] = to_u8(g);
                    slice[idx + 2] = to_u8(c);
                }
            }
        });
    out
}

/// 8 isotropic 2D gradient vectors for periodic 2D Perlin weather fields.
const GRAD2: [[f32; 2]; 8] = [
    [1.0, 0.0],
    [-1.0, 0.0],
    [0.0, 1.0],
    [0.0, -1.0],
    [0.707_106_77, 0.707_106_77],
    [-0.707_106_77, 0.707_106_77],
    [0.707_106_77, -0.707_106_77],
    [-0.707_106_77, -0.707_106_77],
];

pub(super) fn periodic_perlin2(u: f32, v: f32, period: u32, seed: u32) -> f32 {
    let p = period as i32;
    let pf = period as f32;
    let x = u * pf;
    let y = v * pf;
    let ix = x.floor() as i32;
    let iy = y.floor() as i32;
    let fx = x - ix as f32;
    let fy = y - iy as f32;
    let tx = fade(fx);
    let ty = fade(fy);

    let x0 = wrap_i32(ix, p);
    let x1 = wrap_i32(ix + 1, p);
    let y0 = wrap_i32(iy, p);
    let y1 = wrap_i32(iy + 1, p);

    let gdot = |cx: u32, cy: u32, dx: f32, dy: f32| -> f32 {
        let g = GRAD2[(hash2(cx, cy, seed) & 7) as usize];
        g[0] * dx + g[1] * dy
    };

    let d00 = gdot(x0, y0, fx, fy);
    let d10 = gdot(x1, y0, fx - 1.0, fy);
    let d01 = gdot(x0, y1, fx, fy - 1.0);
    let d11 = gdot(x1, y1, fx - 1.0, fy - 1.0);
    let nx0 = lerp(d00, d10, tx);
    let nx1 = lerp(d01, d11, tx);
    (lerp(nx0, nx1, ty) * 0.70 + 0.5).clamp(0.0, 1.0)
}

pub(super) fn periodic_perlin2_fbm(u: f32, v: f32, base_freq: u32, seed: u32) -> f32 {
    let mut sum = 0.0;
    let mut amp = 0.5;
    let mut norm = 0.0;
    let mut freq = base_freq;
    for oct in 0..4u32 {
        sum += amp * periodic_perlin2(u, v, freq, seed.wrapping_add(oct.wrapping_mul(2_654_435_761)));
        norm += amp;
        amp *= 0.5;
        freq *= 2;
    }
    sum / norm
}

/// Generates the `dim x dim` RGBA8 strictly tileable 2D weather map.
///
/// Channel layout:
/// - `R`: Macro cloud coverage (patchy tropical cumulus banks with open blue sky gaps)
/// - `G`: Cloud height / type (`0` = stratus, `0.5` = cumulus, `1` = tall cumulonimbus anvil)
/// - `B`: Precipitation / rain absorption density (strongest inside thick high-coverage cores)
/// - `A`: Macro altitude offset / shear modulation
pub fn generate_weather_map_rgba8(dim: u32) -> Vec<u8> {
    let n = dim as usize;
    let row_bytes = n * 4;
    let mut out = vec![0u8; n * row_bytes];
    let inv_dim = 1.0 / dim as f32;

    out.par_chunks_exact_mut(row_bytes).enumerate().for_each(|(y, row)| {
        let fv = (y as f32 + 0.5) * inv_dim;
        for x in 0..n {
            let fu = (x as f32 + 0.5) * inv_dim;

            // Gentle periodic domain warp breaks grid alignment while remaining 100% seamless.
            let wx = (periodic_perlin2(fu, fv, 3, 0x1111_2222) - 0.5) * 0.08;
            let wy = (periodic_perlin2(fu, fv, 3, 0x3333_4444) - 0.5) * 0.08;
            let u = (fu + wx).rem_euclid(1.0);
            let v = (fv + wy).rem_euclid(1.0);

            let macro_cov = periodic_perlin2_fbm(u, v, 4, 0xA1B2_C3D4);
            let patch_cov = periodic_perlin2_fbm(u, v, 8, 0x5566_7788);
            // Stretch contrast so coverage spans clean blue sky (0.0) to dense cumulus banks (1.0).
            let coverage = remap_clamped(macro_cov * 0.72 + patch_cov * 0.28, 0.26, 0.78, 0.0, 1.0);

            let raw_type = periodic_perlin2_fbm(u, v, 3, 0x99AA_BBCC);
            let cloud_type = remap_clamped(raw_type, 0.24, 0.76, 0.15, 0.98);

            let raw_rain = periodic_perlin2_fbm(u, v, 5, 0xDDEE_FF00);
            let rain_density = (remap_clamped(raw_rain, 0.35, 0.80, 0.0, 1.0) * coverage.powf(0.75)).clamp(0.0, 1.0);

            let height_mod = periodic_perlin2_fbm(fu, fv, 4, 0x0F1E_2D3C);

            let idx = x * 4;
            row[idx] = to_u8(coverage);
            row[idx + 1] = to_u8(cloud_type);
            row[idx + 2] = to_u8(rain_density);
            row[idx + 3] = to_u8(height_mod);
        }
    });
    out
}

/// Generates a deterministic, strictly tileable `dim x dim` R8 blue-noise LUT via Robert Ulichney's
/// periodic void-and-cluster algorithm (`sigma = 1.5`, uniform `[0..=255]` distribution, strongly
/// suppressed low-frequency energy for artifact-free raymarch jitter).
pub fn generate_blue_noise_lut_r8(dim: u32) -> Vec<u8> {
    let n = dim as usize;
    let total = n * n;
    let radius: i32 = 4;
    let sigma2 = 2.0 * 1.5_f32 * 1.5_f32;

    // Precompute 9x9 toroidal Gaussian kernel.
    let ksize = (radius * 2 + 1) as usize;
    let mut kernel = vec![0.0f32; ksize * ksize];
    for dy in -radius..=radius {
        for dx in -radius..=radius {
            let d2 = (dx * dx + dy * dy) as f32;
            let ki = ((dy + radius) as usize) * ksize + ((dx + radius) as usize);
            kernel[ki] = (-d2 / sigma2).exp();
        }
    }

    let add_splat = |energy: &mut [f32], px: usize, py: usize, sign: f32| {
        let p = n as i32;
        for dy in -radius..=radius {
            let y = wrap_i32(py as i32 + dy, p) as usize;
            let row = y * n;
            let krow = ((dy + radius) as usize) * ksize;
            for dx in -radius..=radius {
                let x = wrap_i32(px as i32 + dx, p) as usize;
                energy[row + x] += sign * kernel[krow + ((dx + radius) as usize)];
            }
        }
    };

    // Phase 0: Seed initial ~10% binary prototype via deterministic stratified hash.
    let init_ones = (total / 10).max(1);
    let mut pattern = vec![false; total];
    let mut energy = vec![0.0f32; total];
    let mut placed = 0usize;
    let mut rng = 0x1234_5678u32;
    while placed < init_ones {
        rng = pcg32_mix(rng.wrapping_add(0x9E37_79B9));
        let idx = (rng as usize) % total;
        if !pattern[idx] {
            pattern[idx] = true;
            add_splat(&mut energy, idx % n, idx / n, 1.0);
            placed += 1;
        }
    }

    // Phase 1: Relax initial prototype by moving the tightest cluster pixel to the largest void.
    for _ in 0..(init_ones * 2) {
        let mut max_cluster_idx = 0usize;
        let mut max_cluster_e = f32::NEG_INFINITY;
        for (i, &is_one) in pattern.iter().enumerate() {
            if is_one && energy[i] > max_cluster_e {
                max_cluster_e = energy[i];
                max_cluster_idx = i;
            }
        }
        pattern[max_cluster_idx] = false;
        add_splat(&mut energy, max_cluster_idx % n, max_cluster_idx / n, -1.0);

        let mut min_void_idx = 0usize;
        let mut min_void_e = f32::INFINITY;
        for (i, &is_one) in pattern.iter().enumerate() {
            if !is_one && energy[i] < min_void_e {
                min_void_e = energy[i];
                min_void_idx = i;
            }
        }
        pattern[min_void_idx] = true;
        add_splat(&mut energy, min_void_idx % n, min_void_idx / n, 1.0);
        if min_void_idx == max_cluster_idx {
            break;
        }
    }

    // Phase 2A: Rank initial ones downwards (init_ones - 1 .. 0).
    let mut rank = vec![0u32; total];
    let mut pat_down = pattern.clone();
    let mut eng_down = energy.clone();
    for r in (0..init_ones).rev() {
        let mut best_idx = 0usize;
        let mut best_e = f32::NEG_INFINITY;
        for (i, &is_one) in pat_down.iter().enumerate() {
            if is_one && eng_down[i] > best_e {
                best_e = eng_down[i];
                best_idx = i;
            }
        }
        pat_down[best_idx] = false;
        add_splat(&mut eng_down, best_idx % n, best_idx / n, -1.0);
        rank[best_idx] = r as u32;
    }

    // Phase 2B: Rank remaining pixels upwards (init_ones .. total / 2) by inserting into largest void.
    let half = total / 2;
    let mut pat_up = pattern;
    let mut eng_up = energy;
    for r in init_ones..half {
        let mut best_idx = 0usize;
        let mut best_e = f32::INFINITY;
        for (i, &is_one) in pat_up.iter().enumerate() {
            if !is_one && eng_up[i] < best_e {
                best_e = eng_up[i];
                best_idx = i;
            }
        }
        pat_up[best_idx] = true;
        add_splat(&mut eng_up, best_idx % n, best_idx / n, 1.0);
        rank[best_idx] = r as u32;
    }

    // Phase 2C: Invert remaining zeros (half .. total) by finding tightest cluster among zeros.
    let mut eng_inv = vec![0.0f32; total];
    for (i, &is_one) in pat_up.iter().enumerate() {
        if !is_one {
            add_splat(&mut eng_inv, i % n, i / n, 1.0);
        }
    }
    for r in half..total {
        let mut best_idx = 0usize;
        let mut best_e = f32::NEG_INFINITY;
        for (i, &is_one) in pat_up.iter().enumerate() {
            if !is_one && eng_inv[i] > best_e {
                best_e = eng_inv[i];
                best_idx = i;
            }
        }
        pat_up[best_idx] = true;
        add_splat(&mut eng_inv, best_idx % n, best_idx / n, -1.0);
        rank[best_idx] = r as u32;
    }

    let denom = (total - 1).max(1) as f32;
    rank.into_iter().map(|r| to_u8(r as f32 / denom)).collect()
}

/// Deterministic 64-bit FNV-1a checksum for offline LUT reproducibility checks.
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xCBF2_9CE4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    h
}
