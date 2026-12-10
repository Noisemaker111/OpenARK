//! 8-Wide Ray vs 8-AABB Slab Broadphase (AVX2 with 100% bit-exact scalar parity).
//!
//! Intersects 1 ray (`origin`, `inv_dir`, `t_min`, `t_max`) against 8 AABBs simultaneously
//! in 256-bit AVX2 registers (`Aabb8Soa`, 192 bytes, 32-byte aligned, 3 cache lines).
//!
//! Edge-case guarantees (100% bit-exact hit-mask parity between scalar and AVX2):
//! - Axis-aligned rays (`dir == ±0.0`, i.e. `inv_dir == ±inf`), including rays lying exactly on
//!   an AABB face (`origin == min` or `origin == max`) and `t_max == +inf`: handled cleanly by
//!   exact slab membership (`min <= origin && origin <= max`), avoiding `0.0 * inf = NaN`.
//! - Negative ray directions (`inv_dir < 0.0`): handled via zero-cost sign-swapped min/max slabs.
//! - `NaN` in ray origin, `inv_dir`, `t_min`, `t_max`, or ANY AABB `min`/`max` coordinate:
//!   explicit per-axis ordered-validity tracking (`t_near <= t_far`) guarantees `NaN` is never
//!   silently swallowed by x86 `vminps`/`vmaxps` and always yields a miss (`0`).
//! - Inverted AABBs (`min > max`): guaranteed miss (`0`).

use crate::aligned::has_avx2_fma;

/// Ray with precomputed reciprocal direction `inv_dir = [1.0/dx, 1.0/dy, 1.0/dz]`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Ray {
    pub origin: [f32; 3],
    pub inv_dir: [f32; 3],
    pub t_min: f32,
    pub t_max: f32,
}

impl Ray {
    /// Builds a ray from `(origin, direction, t_min, t_max)`, computing IEEE-754 `1.0 / dir`.
    #[inline(always)]
    pub fn from_dir(origin: [f32; 3], dir: [f32; 3], t_min: f32, t_max: f32) -> Self {
        Self {
            origin,
            inv_dir: [1.0 / dir[0], 1.0 / dir[1], 1.0 / dir[2]],
            t_min,
            t_max,
        }
    }

    /// Builds a ray directly from precomputed `inv_dir` (zero divisions).
    #[inline(always)]
    pub const fn from_inv_dir(origin: [f32; 3], inv_dir: [f32; 3], t_min: f32, t_max: f32) -> Self {
        Self {
            origin,
            inv_dir,
            t_min,
            t_max,
        }
    }
}

/// 8 AABBs packed in 32-byte-aligned SoA format (192 bytes = 3 cache lines).
#[repr(C, align(32))]
#[derive(Clone, Copy, Debug)]
pub struct Aabb8Soa {
    pub min_x: [f32; 8],
    pub max_x: [f32; 8],
    pub min_y: [f32; 8],
    pub max_y: [f32; 8],
    pub min_z: [f32; 8],
    pub max_z: [f32; 8],
}

const _: () = {
    assert!(core::mem::size_of::<Aabb8Soa>() == 192);
    assert!(core::mem::align_of::<Aabb8Soa>() == 32);
};

impl Aabb8Soa {
    /// Packs 8 `(min, max)` AABBs into an aligned 8-wide SoA packet.
    pub fn from_aabbs(boxes: &[([f32; 3], [f32; 3]); 8]) -> Self {
        let mut out = Self {
            min_x: [0.0; 8],
            max_x: [0.0; 8],
            min_y: [0.0; 8],
            max_y: [0.0; 8],
            min_z: [0.0; 8],
            max_z: [0.0; 8],
        };
        for i in 0..8 {
            out.min_x[i] = boxes[i].0[0];
            out.max_x[i] = boxes[i].1[0];
            out.min_y[i] = boxes[i].0[1];
            out.max_y[i] = boxes[i].1[1];
            out.min_z[i] = boxes[i].0[2];
            out.max_z[i] = boxes[i].1[2];
        }
        out
    }
}

#[inline(always)]
fn ray_invalid(ray: &Ray) -> bool {
    ray.origin[0].is_nan()
        || ray.origin[1].is_nan()
        || ray.origin[2].is_nan()
        || ray.inv_dir[0].is_nan()
        || ray.inv_dir[1].is_nan()
        || ray.inv_dir[2].is_nan()
        || ray.t_min.is_nan()
        || ray.t_max.is_nan()
        || !(ray.t_max >= ray.t_min)
}

/// Scalar slab test for 1 ray against 1 AABB, returning `(hit, t_enter)`.
///
/// Canonical reference definition with exact IEEE-754 handling of `dir == 0`, negative dirs,
/// NaNs, inverted boxes, and `t_max == +inf`.
#[inline(always)]
pub fn ray_vs_aabb_scalar_one(
    ray: &Ray,
    min_x: f32,
    max_x: f32,
    min_y: f32,
    max_y: f32,
    min_z: f32,
    max_z: f32,
) -> (bool, f32) {
    if ray_invalid(ray) {
        return (false, f32::INFINITY);
    }

    let mut t_enter = ray.t_min;
    let mut t_exit = ray.t_max;

    // Axis X
    let idx = ray.inv_dir[0];
    let ox = ray.origin[0];
    if idx.is_infinite() {
        if !(min_x <= ox && ox <= max_x) {
            return (false, f32::INFINITY);
        }
    } else {
        if idx == 0.0 && !(min_x <= max_x) {
            return (false, f32::INFINITY);
        }
        let (lo, hi) = if idx >= 0.0 {
            (min_x, max_x)
        } else {
            (max_x, min_x)
        };
        let t_near = (lo - ox) * idx;
        let t_far = (hi - ox) * idx;
        if !(t_near <= t_far) {
            return (false, f32::INFINITY);
        }
        if t_near > t_enter {
            t_enter = t_near;
        }
        if t_far < t_exit {
            t_exit = t_far;
        }
    }

    // Axis Y
    let idy = ray.inv_dir[1];
    let oy = ray.origin[1];
    if idy.is_infinite() {
        if !(min_y <= oy && oy <= max_y) {
            return (false, f32::INFINITY);
        }
    } else {
        if idy == 0.0 && !(min_y <= max_y) {
            return (false, f32::INFINITY);
        }
        let (lo, hi) = if idy >= 0.0 {
            (min_y, max_y)
        } else {
            (max_y, min_y)
        };
        let t_near = (lo - oy) * idy;
        let t_far = (hi - oy) * idy;
        if !(t_near <= t_far) {
            return (false, f32::INFINITY);
        }
        if t_near > t_enter {
            t_enter = t_near;
        }
        if t_far < t_exit {
            t_exit = t_far;
        }
    }

    // Axis Z
    let idz = ray.inv_dir[2];
    let oz = ray.origin[2];
    if idz.is_infinite() {
        if !(min_z <= oz && oz <= max_z) {
            return (false, f32::INFINITY);
        }
    } else {
        if idz == 0.0 && !(min_z <= max_z) {
            return (false, f32::INFINITY);
        }
        let (lo, hi) = if idz >= 0.0 {
            (min_z, max_z)
        } else {
            (max_z, min_z)
        };
        let t_near = (lo - oz) * idz;
        let t_far = (hi - oz) * idz;
        if !(t_near <= t_far) {
            return (false, f32::INFINITY);
        }
        if t_near > t_enter {
            t_enter = t_near;
        }
        if t_far < t_exit {
            t_exit = t_far;
        }
    }

    let hit = t_enter <= t_exit;
    (hit, t_enter)
}

/// Scalar reference: intersects 1 ray against 8 AABBs, returning an 8-bit hit mask.
#[inline(never)]
pub fn ray_vs_aabb8_scalar(ray: &Ray, boxes: &Aabb8Soa) -> u8 {
    if ray_invalid(ray) {
        return 0;
    }
    let mut mask = 0u8;
    for i in 0..8 {
        let (hit, _) = ray_vs_aabb_scalar_one(
            ray,
            boxes.min_x[i],
            boxes.max_x[i],
            boxes.min_y[i],
            boxes.max_y[i],
            boxes.min_z[i],
            boxes.max_z[i],
        );
        mask |= (hit as u8) << i;
    }
    mask
}

/// Scalar reference batch: intersects 1 ray against `packets.len()` 8-AABB packets.
#[inline(never)]
pub fn ray_vs_aabb8_batch_scalar(ray: &Ray, packets: &[Aabb8Soa], out_masks: &mut [u8]) -> usize {
    assert!(out_masks.len() >= packets.len());
    if ray_invalid(ray) {
        out_masks[..packets.len()].fill(0);
        return 0;
    }
    let mut hits = 0usize;
    for (idx, pkt) in packets.iter().enumerate() {
        let mut mask = 0u8;
        for i in 0..8 {
            let (hit, _) = ray_vs_aabb_scalar_one(
                ray,
                pkt.min_x[i],
                pkt.max_x[i],
                pkt.min_y[i],
                pkt.max_y[i],
                pkt.min_z[i],
                pkt.max_z[i],
            );
            mask |= (hit as u8) << i;
        }
        out_masks[idx] = mask;
        hits += mask.count_ones() as usize;
    }
    hits
}

/// Explicit AVX2 8-wide Ray vs 8-AABB slab test, returning `(hit_mask, t_enter_vec)`.
///
/// # Safety
/// Caller must ensure CPU supports `avx2` (and `fma` if dispatched via `has_avx2_fma()`).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[inline]
unsafe fn ray_vs_aabb8_avx2_core(
    ox: std::arch::x86_64::__m256,
    oy: std::arch::x86_64::__m256,
    oz: std::arch::x86_64::__m256,
    inv_dx: std::arch::x86_64::__m256,
    inv_dy: std::arch::x86_64::__m256,
    inv_dz: std::arch::x86_64::__m256,
    t_min: std::arch::x86_64::__m256,
    t_max: std::arch::x86_64::__m256,
    x_inf: bool,
    y_inf: bool,
    z_inf: bool,
    x_zero: bool,
    y_zero: bool,
    z_zero: bool,
    x_neg: bool,
    y_neg: bool,
    z_neg: bool,
    boxes: &Aabb8Soa,
) -> (u8, std::arch::x86_64::__m256) {
    use std::arch::x86_64::*;

    let mut t_enter = t_min;
    let mut t_exit = t_max;
    let mut valid = _mm256_castsi256_ps(_mm256_set1_epi32(-1));

    // Axis X
    let min_x = _mm256_load_ps(boxes.min_x.as_ptr());
    let max_x = _mm256_load_ps(boxes.max_x.as_ptr());
    if x_inf {
        let ok = _mm256_and_ps(
            _mm256_cmp_ps(min_x, ox, _CMP_LE_OQ),
            _mm256_cmp_ps(ox, max_x, _CMP_LE_OQ),
        );
        valid = _mm256_and_ps(valid, ok);
    } else {
        if x_zero {
            valid = _mm256_and_ps(valid, _mm256_cmp_ps(min_x, max_x, _CMP_LE_OQ));
        }
        let (lo, hi) = if x_neg { (max_x, min_x) } else { (min_x, max_x) };
        let t_near = _mm256_mul_ps(_mm256_sub_ps(lo, ox), inv_dx);
        let t_far = _mm256_mul_ps(_mm256_sub_ps(hi, ox), inv_dx);
        // Ordered comparison guarantees neither `t_near` nor `t_far` is NaN and `t_near <= t_far`.
        // Putting `t_enter`/`t_exit` as 2nd arg also preserves `+0.0` sign parity with `if t_near > t_enter`.
        valid = _mm256_and_ps(valid, _mm256_cmp_ps(t_near, t_far, _CMP_LE_OQ));
        t_enter = _mm256_max_ps(t_near, t_enter);
        t_exit = _mm256_min_ps(t_far, t_exit);
    }

    // Axis Y
    let min_y = _mm256_load_ps(boxes.min_y.as_ptr());
    let max_y = _mm256_load_ps(boxes.max_y.as_ptr());
    if y_inf {
        let ok = _mm256_and_ps(
            _mm256_cmp_ps(min_y, oy, _CMP_LE_OQ),
            _mm256_cmp_ps(oy, max_y, _CMP_LE_OQ),
        );
        valid = _mm256_and_ps(valid, ok);
    } else {
        if y_zero {
            valid = _mm256_and_ps(valid, _mm256_cmp_ps(min_y, max_y, _CMP_LE_OQ));
        }
        let (lo, hi) = if y_neg { (max_y, min_y) } else { (min_y, max_y) };
        let t_near = _mm256_mul_ps(_mm256_sub_ps(lo, oy), inv_dy);
        let t_far = _mm256_mul_ps(_mm256_sub_ps(hi, oy), inv_dy);
        valid = _mm256_and_ps(valid, _mm256_cmp_ps(t_near, t_far, _CMP_LE_OQ));
        t_enter = _mm256_max_ps(t_near, t_enter);
        t_exit = _mm256_min_ps(t_far, t_exit);
    }

    // Axis Z
    let min_z = _mm256_load_ps(boxes.min_z.as_ptr());
    let max_z = _mm256_load_ps(boxes.max_z.as_ptr());
    if z_inf {
        let ok = _mm256_and_ps(
            _mm256_cmp_ps(min_z, oz, _CMP_LE_OQ),
            _mm256_cmp_ps(oz, max_z, _CMP_LE_OQ),
        );
        valid = _mm256_and_ps(valid, ok);
    } else {
        if z_zero {
            valid = _mm256_and_ps(valid, _mm256_cmp_ps(min_z, max_z, _CMP_LE_OQ));
        }
        let (lo, hi) = if z_neg { (max_z, min_z) } else { (min_z, max_z) };
        let t_near = _mm256_mul_ps(_mm256_sub_ps(lo, oz), inv_dz);
        let t_far = _mm256_mul_ps(_mm256_sub_ps(hi, oz), inv_dz);
        valid = _mm256_and_ps(valid, _mm256_cmp_ps(t_near, t_far, _CMP_LE_OQ));
        t_enter = _mm256_max_ps(t_near, t_enter);
        t_exit = _mm256_min_ps(t_far, t_exit);
    }

    let hit = _mm256_and_ps(_mm256_cmp_ps(t_enter, t_exit, _CMP_LE_OQ), valid);
    (_mm256_movemask_ps(hit) as u8, t_enter)
}

/// Explicit AVX2 single-packet Ray vs 8-AABB test.
///
/// # Safety
/// Caller must ensure CPU supports `avx2` and `fma`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[inline(never)]
pub unsafe fn ray_vs_aabb8_avx2(ray: &Ray, boxes: &Aabb8Soa) -> u8 {
    use std::arch::x86_64::*;

    if ray_invalid(ray) {
        return 0;
    }

    let ox = _mm256_set1_ps(ray.origin[0]);
    let oy = _mm256_set1_ps(ray.origin[1]);
    let oz = _mm256_set1_ps(ray.origin[2]);
    let inv_dx = _mm256_set1_ps(ray.inv_dir[0]);
    let inv_dy = _mm256_set1_ps(ray.inv_dir[1]);
    let inv_dz = _mm256_set1_ps(ray.inv_dir[2]);
    let t_min = _mm256_set1_ps(ray.t_min);
    let t_max = _mm256_set1_ps(ray.t_max);

    let (mask, _) = ray_vs_aabb8_avx2_core(
        ox,
        oy,
        oz,
        inv_dx,
        inv_dy,
        inv_dz,
        t_min,
        t_max,
        ray.inv_dir[0].is_infinite(),
        ray.inv_dir[1].is_infinite(),
        ray.inv_dir[2].is_infinite(),
        ray.inv_dir[0] == 0.0,
        ray.inv_dir[1] == 0.0,
        ray.inv_dir[2] == 0.0,
        ray.inv_dir[0] < 0.0,
        ray.inv_dir[1] < 0.0,
        ray.inv_dir[2] < 0.0,
        boxes,
    );
    mask
}

/// Explicit AVX2 single-packet Ray vs 8-AABB test returning both the 8-bit hit mask and
/// the entry distance `t_enter[i]` for every hitting lane (ideal for ordered BVH8 traversal).
///
/// # Safety
/// Caller must ensure CPU supports `avx2` and `fma`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[inline(never)]
pub unsafe fn ray_vs_aabb8_hits_avx2(
    ray: &Ray,
    boxes: &Aabb8Soa,
    out_t_enter: &mut [f32; 8],
) -> u8 {
    use std::arch::x86_64::*;

    if ray_invalid(ray) {
        *out_t_enter = [f32::INFINITY; 8];
        return 0;
    }

    let ox = _mm256_set1_ps(ray.origin[0]);
    let oy = _mm256_set1_ps(ray.origin[1]);
    let oz = _mm256_set1_ps(ray.origin[2]);
    let inv_dx = _mm256_set1_ps(ray.inv_dir[0]);
    let inv_dy = _mm256_set1_ps(ray.inv_dir[1]);
    let inv_dz = _mm256_set1_ps(ray.inv_dir[2]);
    let t_min = _mm256_set1_ps(ray.t_min);
    let t_max = _mm256_set1_ps(ray.t_max);

    let (mask, t_enter) = ray_vs_aabb8_avx2_core(
        ox,
        oy,
        oz,
        inv_dx,
        inv_dy,
        inv_dz,
        t_min,
        t_max,
        ray.inv_dir[0].is_infinite(),
        ray.inv_dir[1].is_infinite(),
        ray.inv_dir[2].is_infinite(),
        ray.inv_dir[0] == 0.0,
        ray.inv_dir[1] == 0.0,
        ray.inv_dir[2] == 0.0,
        ray.inv_dir[0] < 0.0,
        ray.inv_dir[1] < 0.0,
        ray.inv_dir[2] < 0.0,
        boxes,
    );
    _mm256_storeu_ps(out_t_enter.as_mut_ptr(), t_enter);
    mask
}

/// Explicit AVX2 batch Ray vs `N` × 8-AABB packets: hoists all ray broadcasts and axis flags
/// outside the loop, with a branch-free specialized inner loop for the 99.9% finite-`inv_dir` case.
///
/// # Safety
/// Caller must ensure CPU supports `avx2` and `fma`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[inline(never)]
pub unsafe fn ray_vs_aabb8_batch_avx2(
    ray: &Ray,
    packets: &[Aabb8Soa],
    out_masks: &mut [u8],
) -> usize {
    use std::arch::x86_64::*;

    assert!(out_masks.len() >= packets.len());
    if packets.is_empty() {
        return 0;
    }
    if ray_invalid(ray) {
        out_masks[..packets.len()].fill(0);
        return 0;
    }

    let ox = _mm256_set1_ps(ray.origin[0]);
    let oy = _mm256_set1_ps(ray.origin[1]);
    let oz = _mm256_set1_ps(ray.origin[2]);
    let inv_dx = _mm256_set1_ps(ray.inv_dir[0]);
    let inv_dy = _mm256_set1_ps(ray.inv_dir[1]);
    let inv_dz = _mm256_set1_ps(ray.inv_dir[2]);
    let t_min = _mm256_set1_ps(ray.t_min);
    let t_max = _mm256_set1_ps(ray.t_max);

    let x_inf = ray.inv_dir[0].is_infinite();
    let y_inf = ray.inv_dir[1].is_infinite();
    let z_inf = ray.inv_dir[2].is_infinite();
    let x_zero = ray.inv_dir[0] == 0.0;
    let y_zero = ray.inv_dir[1] == 0.0;
    let z_zero = ray.inv_dir[2] == 0.0;
    let x_neg = ray.inv_dir[0] < 0.0;
    let y_neg = ray.inv_dir[1] < 0.0;
    let z_neg = ray.inv_dir[2] < 0.0;

    let mut hits = 0usize;

    if !(x_inf || y_inf || z_inf || x_zero || y_zero || z_zero) {
        // Common fast path: all 3 axes finite & non-zero, precompute slab offsets once!
        let base_lo_x = if x_neg { 1usize } else { 0usize };
        let base_hi_x = 1 - base_lo_x;
        let base_lo_y = if y_neg { 3usize } else { 2usize };
        let base_hi_y = 5 - base_lo_y;
        let base_lo_z = if z_neg { 5usize } else { 4usize };
        let base_hi_z = 9 - base_lo_z;

        let out_ptr = out_masks.as_mut_ptr();
        for (idx, pkt) in packets.iter().enumerate() {
            let p = pkt as *const Aabb8Soa as *const f32;
            let lo_x = _mm256_load_ps(p.add(base_lo_x * 8));
            let hi_x = _mm256_load_ps(p.add(base_hi_x * 8));
            let lo_y = _mm256_load_ps(p.add(base_lo_y * 8));
            let hi_y = _mm256_load_ps(p.add(base_hi_y * 8));
            let lo_z = _mm256_load_ps(p.add(base_lo_z * 8));
            let hi_z = _mm256_load_ps(p.add(base_hi_z * 8));

            let tx0 = _mm256_mul_ps(_mm256_sub_ps(lo_x, ox), inv_dx);
            let tx1 = _mm256_mul_ps(_mm256_sub_ps(hi_x, ox), inv_dx);
            let ty0 = _mm256_mul_ps(_mm256_sub_ps(lo_y, oy), inv_dy);
            let ty1 = _mm256_mul_ps(_mm256_sub_ps(hi_y, oy), inv_dy);
            let tz0 = _mm256_mul_ps(_mm256_sub_ps(lo_z, oz), inv_dz);
            let tz1 = _mm256_mul_ps(_mm256_sub_ps(hi_z, oz), inv_dz);

            let t_enter = _mm256_max_ps(
                _mm256_max_ps(t_min, tx0),
                _mm256_max_ps(ty0, tz0),
            );
            let t_exit = _mm256_min_ps(
                _mm256_min_ps(t_max, tx1),
                _mm256_min_ps(ty1, tz1),
            );

            let vx = _mm256_cmp_ps(tx0, tx1, _CMP_LE_OQ);
            let vy = _mm256_cmp_ps(ty0, ty1, _CMP_LE_OQ);
            let vz = _mm256_cmp_ps(tz0, tz1, _CMP_LE_OQ);
            let hit = _mm256_and_ps(
                _mm256_and_ps(_mm256_cmp_ps(t_enter, t_exit, _CMP_LE_OQ), vx),
                _mm256_and_ps(vy, vz),
            );

            let mask = _mm256_movemask_ps(hit) as u8;
            *out_ptr.add(idx) = mask;
            hits += mask.count_ones() as usize;
        }
    } else {
        for (idx, pkt) in packets.iter().enumerate() {
            let (mask, _) = ray_vs_aabb8_avx2_core(
                ox, oy, oz, inv_dx, inv_dy, inv_dz, t_min, t_max, x_inf, y_inf, z_inf, x_zero,
                y_zero, z_zero, x_neg, y_neg, z_neg, pkt,
            );
            out_masks[idx] = mask;
            hits += mask.count_ones() as usize;
        }
    }

    hits
}

/// Runtime-dispatched 1-ray vs 8-AABB test (AVX2 with bit-exact scalar fallback).
#[inline]
pub fn ray_vs_aabb8(ray: &Ray, boxes: &Aabb8Soa) -> u8 {
    #[cfg(target_arch = "x86_64")]
    {
        if has_avx2_fma() {
            // SAFETY: `has_avx2_fma()` verified CPU support.
            return unsafe { ray_vs_aabb8_avx2(ray, boxes) };
        }
    }
    ray_vs_aabb8_scalar(ray, boxes)
}

/// Runtime-dispatched 1-ray vs 8-AABB test writing per-lane entry distances `out_t_enter`.
#[inline]
pub fn ray_vs_aabb8_hits(ray: &Ray, boxes: &Aabb8Soa, out_t_enter: &mut [f32; 8]) -> u8 {
    #[cfg(target_arch = "x86_64")]
    {
        if has_avx2_fma() {
            // SAFETY: `has_avx2_fma()` verified CPU support.
            return unsafe { ray_vs_aabb8_hits_avx2(ray, boxes, out_t_enter) };
        }
    }
    if ray_invalid(ray) {
        *out_t_enter = [f32::INFINITY; 8];
        return 0;
    }
    let mut mask = 0u8;
    for i in 0..8 {
        let (hit, te) = ray_vs_aabb_scalar_one(
            ray,
            boxes.min_x[i],
            boxes.max_x[i],
            boxes.min_y[i],
            boxes.max_y[i],
            boxes.min_z[i],
            boxes.max_z[i],
        );
        out_t_enter[i] = te;
        mask |= (hit as u8) << i;
    }
    mask
}

/// Runtime-dispatched batch 1-ray vs `N` × 8-AABB packets.
#[inline]
pub fn ray_vs_aabb8_batch(ray: &Ray, packets: &[Aabb8Soa], out_masks: &mut [u8]) -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        if has_avx2_fma() {
            // SAFETY: `has_avx2_fma()` verified CPU support.
            return unsafe { ray_vs_aabb8_batch_avx2(ray, packets, out_masks) };
        }
    }
    ray_vs_aabb8_batch_scalar(ray, packets, out_masks)
}

/// C-ABI entry point: intersects 1 ray against 1 `Aabb8Soa` packet, returning an 8-bit hit mask.
///
/// # Safety
/// `ray` and `boxes` must be valid, properly aligned non-null pointers.
#[no_mangle]
pub unsafe extern "C" fn ark_simd_ray_vs_aabb8(ray: *const Ray, boxes: *const Aabb8Soa) -> u8 {
    if ray.is_null() || boxes.is_null() {
        return 0;
    }
    ray_vs_aabb8(&*ray, &*boxes)
}

/// C-ABI entry point: intersects 1 ray against 1 `Aabb8Soa` packet and writes `t_enter[8]`.
///
/// # Safety
/// `ray`, `boxes`, and `out_t_enter` must be valid non-null pointers.
#[no_mangle]
pub unsafe extern "C" fn ark_simd_ray_vs_aabb8_hits(
    ray: *const Ray,
    boxes: *const Aabb8Soa,
    out_t_enter: *mut [f32; 8],
) -> u8 {
    if ray.is_null() || boxes.is_null() || out_t_enter.is_null() {
        return 0;
    }
    ray_vs_aabb8_hits(&*ray, &*boxes, &mut *out_t_enter)
}

/// C-ABI entry point: intersects 1 ray against `count` `Aabb8Soa` packets (`8 * count` AABBs).
///
/// # Safety
/// `ray`, `packets` (`count` elements), and `out_masks` (`count` bytes) must be valid pointers.
#[no_mangle]
pub unsafe extern "C" fn ark_simd_ray_vs_aabb8_batch(
    ray: *const Ray,
    packets: *const Aabb8Soa,
    count: usize,
    out_masks: *mut u8,
) -> usize {
    if count == 0 || ray.is_null() || packets.is_null() || out_masks.is_null() {
        return 0;
    }
    let pkts = std::slice::from_raw_parts(packets, count);
    let masks = std::slice::from_raw_parts_mut(out_masks, count);
    ray_vs_aabb8_batch(&*ray, pkts, masks)
}
