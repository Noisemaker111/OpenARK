//! 8-Wide SoA Frustum / AABB Visibility Culler (AVX2 + FMA with safe scalar fallback).
//!
//! Layout-compatible with `ark-vk-renderer::culler::FrustumPlanes`: tests 8 AABBs per AVX2
//! iteration in Structure-of-Arrays `(cx, cy, cz, ex, ey, ez)` layout against 6 frustum planes
//! and packs visibility results directly into `u64` bitmask words (1 bit per instance, 1 store
//! per 64 instances, zero read-modify-write traffic).

use crate::aligned::{has_avx2_fma, is_aligned_32, AlignedBuf};

/// Precomputed 6-plane frustum with absolute normal components for branchless center+extent AABB tests.
///
/// Matches the exact field order and semantics of `ark-vk-renderer::culler::FrustumPlanes`:
/// an AABB `(center, extent)` intersects or lies inside the frustum iff for all 6 planes `p`:
/// `cx*nx[p] + cy*ny[p] + cz*nz[p] + d[p] + (ex*ax[p] + ey*ay[p] + ez*az[p]) >= 0.0`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct FrustumPlanes6 {
    pub nx: [f32; 6],
    pub ny: [f32; 6],
    pub nz: [f32; 6],
    pub d: [f32; 6],
    pub ax: [f32; 6],
    pub ay: [f32; 6],
    pub az: [f32; 6],
}

impl FrustumPlanes6 {
    /// Constructs `FrustumPlanes6` from 6 `[nx, ny, nz, d]` plane equations (inward normals).
    /// Planes with non-zero normals are normalized so distances are in world units.
    pub fn from_planes(planes: [[f32; 4]; 6]) -> Self {
        let mut out = Self {
            nx: [0.0; 6],
            ny: [0.0; 6],
            nz: [0.0; 6],
            d: [0.0; 6],
            ax: [0.0; 6],
            ay: [0.0; 6],
            az: [0.0; 6],
        };
        for i in 0..6 {
            let [nx, ny, nz, d] = planes[i];
            let len_sq = nx * nx + ny * ny + nz * nz;
            let inv_len = if len_sq > 0.0 { 1.0 / len_sq.sqrt() } else { 1.0 };
            let nnx = nx * inv_len;
            let nny = ny * inv_len;
            let nnz = nz * inv_len;
            out.nx[i] = nnx;
            out.ny[i] = nny;
            out.nz[i] = nnz;
            out.d[i] = d * inv_len;
            out.ax[i] = nnx.abs();
            out.ay[i] = nny.abs();
            out.az[i] = nnz.abs();
        }
        out
    }

    /// Constructs `FrustumPlanes6` from raw unnormalized plane equations (exact coefficients preserved).
    pub fn from_raw_planes(planes: [[f32; 4]; 6]) -> Self {
        let mut out = Self {
            nx: [0.0; 6],
            ny: [0.0; 6],
            nz: [0.0; 6],
            d: [0.0; 6],
            ax: [0.0; 6],
            ay: [0.0; 6],
            az: [0.0; 6],
        };
        for i in 0..6 {
            let [nx, ny, nz, d] = planes[i];
            out.nx[i] = nx;
            out.ny[i] = ny;
            out.nz[i] = nz;
            out.d[i] = d;
            out.ax[i] = nx.abs();
            out.ay[i] = ny.abs();
            out.az[i] = nz.abs();
        }
        out
    }

    /// Extracts 6 frustum planes from a row-major 4x4 View-Projection matrix using `[0, 1]` Z depth
    /// (Vulkan / D3D12 / Unreal Engine clip space).
    pub fn from_view_proj_zo(vp: &[[f32; 4]; 4]) -> Self {
        let r0 = vp[0];
        let r1 = vp[1];
        let r2 = vp[2];
        let r3 = vp[3];
        let planes = [
            [r3[0] + r0[0], r3[1] + r0[1], r3[2] + r0[2], r3[3] + r0[3]], // Left
            [r3[0] - r0[0], r3[1] - r0[1], r3[2] - r0[2], r3[3] - r0[3]], // Right
            [r3[0] + r1[0], r3[1] + r1[1], r3[2] + r1[2], r3[3] + r1[3]], // Bottom
            [r3[0] - r1[0], r3[1] - r1[1], r3[2] - r1[2], r3[3] - r1[3]], // Top
            [r2[0], r2[1], r2[2], r2[3]],                                 // Near (z >= 0)
            [r3[0] - r2[0], r3[1] - r2[1], r3[2] - r2[2], r3[3] - r2[3]], // Far  (z <= w)
        ];
        Self::from_planes(planes)
    }

    /// Tests a single center+extent AABB against all 6 planes.
    #[inline(always)]
    pub fn intersects_aabb_ce(&self, cx: f32, cy: f32, cz: f32, ex: f32, ey: f32, ez: f32) -> bool {
        let mut p = 0;
        while p < 6 {
            let c = cx * self.nx[p] + cy * self.ny[p] + cz * self.nz[p] + self.d[p];
            let neg_r = -(ex * self.ax[p] + ey * self.ay[p] + ez * self.az[p]);
            if !(c >= neg_r) {
                return false;
            }
            p += 1;
        }
        true
    }
}

/// 32-byte aligned Structure-of-Arrays storage for `N` AABBs (center + half-extents).
pub struct AabbSoa {
    pub cx: AlignedBuf<f32>,
    pub cy: AlignedBuf<f32>,
    pub cz: AlignedBuf<f32>,
    pub ex: AlignedBuf<f32>,
    pub ey: AlignedBuf<f32>,
    pub ez: AlignedBuf<f32>,
}

impl AabbSoa {
    /// Allocates zero-initialized 32-byte aligned SoA buffers for `count` instances.
    pub fn zeroed(count: usize) -> Self {
        Self {
            cx: AlignedBuf::zeroed(count),
            cy: AlignedBuf::zeroed(count),
            cz: AlignedBuf::zeroed(count),
            ex: AlignedBuf::zeroed(count),
            ey: AlignedBuf::zeroed(count),
            ez: AlignedBuf::zeroed(count),
        }
    }

    #[inline(always)]
    pub fn len(&self) -> usize {
        self.cx.len()
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.cx.is_empty()
    }
}

/// Required number of `u64` bitmask words to hold `count` instances (`ceil(count / 64)`).
#[inline(always)]
pub const fn mask_word_count(count: usize) -> usize {
    (count + 63) / 64
}

/// Scalar reference frustum culler: writes packed `u64` bitmask words (1 bit/instance)
/// and returns total visible instance count.
#[inline(never)]
pub fn frustum_cull_soa_scalar(
    planes: &FrustumPlanes6,
    cx: &[f32],
    cy: &[f32],
    cz: &[f32],
    ex: &[f32],
    ey: &[f32],
    ez: &[f32],
    out_masks: &mut [u64],
) -> usize {
    let count = cx.len();
    assert_eq!(cy.len(), count);
    assert_eq!(cz.len(), count);
    assert_eq!(ex.len(), count);
    assert_eq!(ey.len(), count);
    assert_eq!(ez.len(), count);
    let words = mask_word_count(count);
    assert!(
        out_masks.len() >= words,
        "out_masks too small: need {words}, got {}",
        out_masks.len()
    );

    if count == 0 {
        return 0;
    }

    let nx = planes.nx;
    let ny = planes.ny;
    let nz = planes.nz;
    let d = planes.d;
    let neg_ax = [
        -planes.ax[0],
        -planes.ax[1],
        -planes.ax[2],
        -planes.ax[3],
        -planes.ax[4],
        -planes.ax[5],
    ];
    let neg_ay = [
        -planes.ay[0],
        -planes.ay[1],
        -planes.ay[2],
        -planes.ay[3],
        -planes.ay[4],
        -planes.ay[5],
    ];
    let neg_az = [
        -planes.az[0],
        -planes.az[1],
        -planes.az[2],
        -planes.az[3],
        -planes.az[4],
        -planes.az[5],
    ];

    let mut visible = 0usize;
    let full_words = count / 64;

    for w in 0..full_words {
        let base = w * 64;
        let mut word = 0u64;
        for bit in 0..64 {
            let i = base + bit;
            let x = cx[i];
            let y = cy[i];
            let z = cz[i];
            let rx = ex[i];
            let ry = ey[i];
            let rz = ez[i];

            let ok = (x * nx[0] + y * ny[0] + z * nz[0] + d[0] >= rx * neg_ax[0] + ry * neg_ay[0] + rz * neg_az[0])
                & (x * nx[1] + y * ny[1] + z * nz[1] + d[1] >= rx * neg_ax[1] + ry * neg_ay[1] + rz * neg_az[1])
                & (x * nx[2] + y * ny[2] + z * nz[2] + d[2] >= rx * neg_ax[2] + ry * neg_ay[2] + rz * neg_az[2])
                & (x * nx[3] + y * ny[3] + z * nz[3] + d[3] >= rx * neg_ax[3] + ry * neg_ay[3] + rz * neg_az[3])
                & (x * nx[4] + y * ny[4] + z * nz[4] + d[4] >= rx * neg_ax[4] + ry * neg_ay[4] + rz * neg_az[4])
                & (x * nx[5] + y * ny[5] + z * nz[5] + d[5] >= rx * neg_ax[5] + ry * neg_ay[5] + rz * neg_az[5]);

            word |= (ok as u64) << bit;
        }
        out_masks[w] = word;
        visible += word.count_ones() as usize;
    }

    let rem_start = full_words * 64;
    if rem_start < count {
        let mut word = 0u64;
        for bit in 0..(count - rem_start) {
            let i = rem_start + bit;
            let x = cx[i];
            let y = cy[i];
            let z = cz[i];
            let rx = ex[i];
            let ry = ey[i];
            let rz = ez[i];

            let ok = (x * nx[0] + y * ny[0] + z * nz[0] + d[0] >= rx * neg_ax[0] + ry * neg_ay[0] + rz * neg_az[0])
                & (x * nx[1] + y * ny[1] + z * nz[1] + d[1] >= rx * neg_ax[1] + ry * neg_ay[1] + rz * neg_az[1])
                & (x * nx[2] + y * ny[2] + z * nz[2] + d[2] >= rx * neg_ax[2] + ry * neg_ay[2] + rz * neg_az[2])
                & (x * nx[3] + y * ny[3] + z * nz[3] + d[3] >= rx * neg_ax[3] + ry * neg_ay[3] + rz * neg_az[3])
                & (x * nx[4] + y * ny[4] + z * nz[4] + d[4] >= rx * neg_ax[4] + ry * neg_ay[4] + rz * neg_az[4])
                & (x * nx[5] + y * ny[5] + z * nz[5] + d[5] >= rx * neg_ax[5] + ry * neg_ay[5] + rz * neg_az[5]);

            word |= (ok as u64) << bit;
        }
        out_masks[full_words] = word;
        visible += word.count_ones() as usize;
    }

    visible
}

/// Explicit AVX2 + FMA 8-wide SoA frustum culler.
///
/// # Safety
/// Caller must ensure the CPU supports `avx2` and `fma` (checked via `has_avx2_fma()`).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[inline(never)]
pub unsafe fn frustum_cull_soa_avx2(
    planes: &FrustumPlanes6,
    cx: &[f32],
    cy: &[f32],
    cz: &[f32],
    ex: &[f32],
    ey: &[f32],
    ez: &[f32],
    out_masks: &mut [u64],
) -> usize {
    use std::arch::x86_64::*;

    let count = cx.len();
    assert_eq!(cy.len(), count);
    assert_eq!(cz.len(), count);
    assert_eq!(ex.len(), count);
    assert_eq!(ey.len(), count);
    assert_eq!(ez.len(), count);
    let words = mask_word_count(count);
    assert!(
        out_masks.len() >= words,
        "out_masks too small: need {words}, got {}",
        out_masks.len()
    );

    if count == 0 {
        return 0;
    }

    // Pack all 6 pre-broadcasted planes into ONE 32-byte aligned struct so every plane vector
    // is addressed at a constant offset from one base pointer, enabling micro-fused
    // `vfmadd231ps ymm, ymm, ymmword ptr [base + off]` on both Zen 2 and Kaby Lake!
    #[repr(C, align(32))]
    struct PlanesVec {
        nx: [__m256; 6],
        ny: [__m256; 6],
        nz: [__m256; 6],
        d: [__m256; 6],
        neg_ax: [__m256; 6],
        neg_ay: [__m256; 6],
        neg_az: [__m256; 6],
    }

    let pv = PlanesVec {
        nx: [
            _mm256_set1_ps(planes.nx[0]),
            _mm256_set1_ps(planes.nx[1]),
            _mm256_set1_ps(planes.nx[2]),
            _mm256_set1_ps(planes.nx[3]),
            _mm256_set1_ps(planes.nx[4]),
            _mm256_set1_ps(planes.nx[5]),
        ],
        ny: [
            _mm256_set1_ps(planes.ny[0]),
            _mm256_set1_ps(planes.ny[1]),
            _mm256_set1_ps(planes.ny[2]),
            _mm256_set1_ps(planes.ny[3]),
            _mm256_set1_ps(planes.ny[4]),
            _mm256_set1_ps(planes.ny[5]),
        ],
        nz: [
            _mm256_set1_ps(planes.nz[0]),
            _mm256_set1_ps(planes.nz[1]),
            _mm256_set1_ps(planes.nz[2]),
            _mm256_set1_ps(planes.nz[3]),
            _mm256_set1_ps(planes.nz[4]),
            _mm256_set1_ps(planes.nz[5]),
        ],
        d: [
            _mm256_set1_ps(planes.d[0]),
            _mm256_set1_ps(planes.d[1]),
            _mm256_set1_ps(planes.d[2]),
            _mm256_set1_ps(planes.d[3]),
            _mm256_set1_ps(planes.d[4]),
            _mm256_set1_ps(planes.d[5]),
        ],
        neg_ax: [
            _mm256_set1_ps(-planes.ax[0]),
            _mm256_set1_ps(-planes.ax[1]),
            _mm256_set1_ps(-planes.ax[2]),
            _mm256_set1_ps(-planes.ax[3]),
            _mm256_set1_ps(-planes.ax[4]),
            _mm256_set1_ps(-planes.ax[5]),
        ],
        neg_ay: [
            _mm256_set1_ps(-planes.ay[0]),
            _mm256_set1_ps(-planes.ay[1]),
            _mm256_set1_ps(-planes.ay[2]),
            _mm256_set1_ps(-planes.ay[3]),
            _mm256_set1_ps(-planes.ay[4]),
            _mm256_set1_ps(-planes.ay[5]),
        ],
        neg_az: [
            _mm256_set1_ps(-planes.az[0]),
            _mm256_set1_ps(-planes.az[1]),
            _mm256_set1_ps(-planes.az[2]),
            _mm256_set1_ps(-planes.az[3]),
            _mm256_set1_ps(-planes.az[4]),
            _mm256_set1_ps(-planes.az[5]),
        ],
    };

    let pcx = cx.as_ptr();
    let pcy = cy.as_ptr();
    let pcz = cz.as_ptr();
    let pex = ex.as_ptr();
    let pey = ey.as_ptr();
    let pez = ez.as_ptr();
    let all_aligned = is_aligned_32(pcx)
        && is_aligned_32(pcy)
        && is_aligned_32(pcz)
        && is_aligned_32(pex)
        && is_aligned_32(pey)
        && is_aligned_32(pez);

    #[target_feature(enable = "avx2,fma")]
    #[inline]
    unsafe fn eval_8(vx: __m256, vy: __m256, vz: __m256, rx: __m256, ry: __m256, rz: __m256, pv: &PlanesVec) -> u64 {
        let c0 = _mm256_fmadd_ps(
            vz,
            pv.nz[0],
            _mm256_fmadd_ps(vy, pv.ny[0], _mm256_fmadd_ps(vx, pv.nx[0], pv.d[0])),
        );
        let r0 = _mm256_fmadd_ps(
            rz,
            pv.neg_az[0],
            _mm256_fmadd_ps(ry, pv.neg_ay[0], _mm256_mul_ps(rx, pv.neg_ax[0])),
        );
        let mut vis = _mm256_cmp_ps(c0, r0, _CMP_GE_OQ);

        let c1 = _mm256_fmadd_ps(
            vz,
            pv.nz[1],
            _mm256_fmadd_ps(vy, pv.ny[1], _mm256_fmadd_ps(vx, pv.nx[1], pv.d[1])),
        );
        let r1 = _mm256_fmadd_ps(
            rz,
            pv.neg_az[1],
            _mm256_fmadd_ps(ry, pv.neg_ay[1], _mm256_mul_ps(rx, pv.neg_ax[1])),
        );
        vis = _mm256_and_ps(vis, _mm256_cmp_ps(c1, r1, _CMP_GE_OQ));

        let c2 = _mm256_fmadd_ps(
            vz,
            pv.nz[2],
            _mm256_fmadd_ps(vy, pv.ny[2], _mm256_fmadd_ps(vx, pv.nx[2], pv.d[2])),
        );
        let r2 = _mm256_fmadd_ps(
            rz,
            pv.neg_az[2],
            _mm256_fmadd_ps(ry, pv.neg_ay[2], _mm256_mul_ps(rx, pv.neg_ax[2])),
        );
        vis = _mm256_and_ps(vis, _mm256_cmp_ps(c2, r2, _CMP_GE_OQ));

        let c3 = _mm256_fmadd_ps(
            vz,
            pv.nz[3],
            _mm256_fmadd_ps(vy, pv.ny[3], _mm256_fmadd_ps(vx, pv.nx[3], pv.d[3])),
        );
        let r3 = _mm256_fmadd_ps(
            rz,
            pv.neg_az[3],
            _mm256_fmadd_ps(ry, pv.neg_ay[3], _mm256_mul_ps(rx, pv.neg_ax[3])),
        );
        vis = _mm256_and_ps(vis, _mm256_cmp_ps(c3, r3, _CMP_GE_OQ));

        let c4 = _mm256_fmadd_ps(
            vz,
            pv.nz[4],
            _mm256_fmadd_ps(vy, pv.ny[4], _mm256_fmadd_ps(vx, pv.nx[4], pv.d[4])),
        );
        let r4 = _mm256_fmadd_ps(
            rz,
            pv.neg_az[4],
            _mm256_fmadd_ps(ry, pv.neg_ay[4], _mm256_mul_ps(rx, pv.neg_ax[4])),
        );
        vis = _mm256_and_ps(vis, _mm256_cmp_ps(c4, r4, _CMP_GE_OQ));

        let c5 = _mm256_fmadd_ps(
            vz,
            pv.nz[5],
            _mm256_fmadd_ps(vy, pv.ny[5], _mm256_fmadd_ps(vx, pv.nx[5], pv.d[5])),
        );
        let r5 = _mm256_fmadd_ps(
            rz,
            pv.neg_az[5],
            _mm256_fmadd_ps(ry, pv.neg_ay[5], _mm256_mul_ps(rx, pv.neg_ax[5])),
        );
        vis = _mm256_and_ps(vis, _mm256_cmp_ps(c5, r5, _CMP_GE_OQ));

        (_mm256_movemask_ps(vis) as u32) as u64
    }

    let mut visible = 0usize;
    let full_words = count / 64;

    if all_aligned {
        for w in 0..full_words {
            let base = w * 64;
            let mut word = 0u64;
            let mut sub = 0usize;
            while sub < 8 {
                let off = base + sub * 8;
                let m = eval_8(
                    _mm256_load_ps(pcx.add(off)),
                    _mm256_load_ps(pcy.add(off)),
                    _mm256_load_ps(pcz.add(off)),
                    _mm256_load_ps(pex.add(off)),
                    _mm256_load_ps(pey.add(off)),
                    _mm256_load_ps(pez.add(off)),
                    &pv,
                );
                word |= m << (sub * 8);
                sub += 1;
            }
            *out_masks.get_unchecked_mut(w) = word;
            visible += word.count_ones() as usize;
        }
    } else {
        for w in 0..full_words {
            let base = w * 64;
            let mut word = 0u64;
            let mut sub = 0usize;
            while sub < 8 {
                let off = base + sub * 8;
                let m = eval_8(
                    _mm256_loadu_ps(pcx.add(off)),
                    _mm256_loadu_ps(pcy.add(off)),
                    _mm256_loadu_ps(pcz.add(off)),
                    _mm256_loadu_ps(pex.add(off)),
                    _mm256_loadu_ps(pey.add(off)),
                    _mm256_loadu_ps(pez.add(off)),
                    &pv,
                );
                word |= m << (sub * 8);
                sub += 1;
            }
            *out_masks.get_unchecked_mut(w) = word;
            visible += word.count_ones() as usize;
        }
    }

    // Remainder (< 64 instances): process full 8-wide chunks in AVX2, then final < 8 tail.
    let rem_start = full_words * 64;
    if rem_start < count {
        let rem = count - rem_start;
        let full_chunks = rem / 8;
        let mut word = 0u64;
        for sub in 0..full_chunks {
            let off = rem_start + sub * 8;
            let m = eval_8(
                _mm256_loadu_ps(pcx.add(off)),
                _mm256_loadu_ps(pcy.add(off)),
                _mm256_loadu_ps(pcz.add(off)),
                _mm256_loadu_ps(pex.add(off)),
                _mm256_loadu_ps(pey.add(off)),
                _mm256_loadu_ps(pez.add(off)),
                &pv,
            );
            word |= m << (sub * 8);
        }
        let tail_start = rem_start + full_chunks * 8;
        for i in tail_start..count {
            if planes.intersects_aabb_ce(cx[i], cy[i], cz[i], ex[i], ey[i], ez[i]) {
                word |= 1u64 << (i - rem_start);
            }
        }
        out_masks[full_words] = word;
        visible += word.count_ones() as usize;
    }

    visible
}

/// Runtime-dispatched SoA frustum culler (selects AVX2+FMA when supported, else safe scalar).
#[inline]
pub fn frustum_cull_soa(
    planes: &FrustumPlanes6,
    cx: &[f32],
    cy: &[f32],
    cz: &[f32],
    ex: &[f32],
    ey: &[f32],
    ez: &[f32],
    out_masks: &mut [u64],
) -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        if has_avx2_fma() {
            // SAFETY: `has_avx2_fma()` verified CPU support for both AVX2 and FMA.
            return unsafe { frustum_cull_soa_avx2(planes, cx, cy, cz, ex, ey, ez, out_masks) };
        }
    }
    frustum_cull_soa_scalar(planes, cx, cy, cz, ex, ey, ez, out_masks)
}

/// Convenience wrapper for culling an [`AabbSoa`] buffer.
#[inline]
pub fn frustum_cull_aabb_soa(planes: &FrustumPlanes6, aabbs: &AabbSoa, out_masks: &mut [u64]) -> usize {
    frustum_cull_soa(
        planes, &aabbs.cx, &aabbs.cy, &aabbs.cz, &aabbs.ex, &aabbs.ey, &aabbs.ez, out_masks,
    )
}

/// Filter parameters for fused frustum + distance + projected-size + underwater culling.
#[derive(Clone, Copy, Debug)]
pub struct CullFilterParams {
    /// Batch origin minus camera origin (`[bx, by, bz]`) added to SoA `(cx, cy, cz)` for camera distance.
    pub cam_offset: [f32; 3],
    /// Maximum squared distance from camera (`f32::INFINITY` = uncapped).
    pub max_dist_sq: f32,
    /// Minimum squared distance before applying projected-size rejection (`f32::INFINITY` = disabled).
    pub proj_min_dist_sq: f32,
    /// Minimum `(radius / dist)^2` ratio when `dist_sq > proj_min_dist_sq` (`0.0` = disabled).
    pub min_proj_ratio_sq: f32,
    /// Minimum allowed `cz + ez` in batch-local coordinates (`f32::NEG_INFINITY` = disabled).
    pub min_top_z: f32,
    /// Minimum allowed `rad_sq` (`0.0` = disabled, e.g. `80.0^2` for shadow-only casters).
    pub min_rad_sq: f32,
}

impl Default for CullFilterParams {
    fn default() -> Self {
        Self {
            cam_offset: [0.0; 3],
            max_dist_sq: f32::INFINITY,
            proj_min_dist_sq: f32::INFINITY,
            min_proj_ratio_sq: 0.0,
            min_top_z: f32::NEG_INFINITY,
            min_rad_sq: 0.0,
        }
    }
}

/// Scalar reference for fused frustum + distance + projected-size + underwater culling.
#[inline(never)]
pub fn frustum_cull_filtered_soa_scalar(
    planes: &FrustumPlanes6,
    cx: &[f32],
    cy: &[f32],
    cz: &[f32],
    ex: &[f32],
    ey: &[f32],
    ez: &[f32],
    rad_sq: &[f32],
    filter: &CullFilterParams,
    out_masks: &mut [u64],
) -> usize {
    let count = cx.len();
    assert_eq!(cy.len(), count);
    assert_eq!(cz.len(), count);
    assert_eq!(ex.len(), count);
    assert_eq!(ey.len(), count);
    assert_eq!(ez.len(), count);
    assert_eq!(rad_sq.len(), count);
    let words = mask_word_count(count);
    assert!(out_masks.len() >= words);
    if count == 0 {
        return 0;
    }

    let [bx, by, bz] = filter.cam_offset;
    let max_d2 = filter.max_dist_sq;
    let proj_d2 = filter.proj_min_dist_sq;
    let proj_r2 = filter.min_proj_ratio_sq;
    let min_z = filter.min_top_z;
    let min_r2 = filter.min_rad_sq;

    let mut visible = 0usize;
    for w in 0..words {
        let base = w * 64;
        let end = (base + 64).min(count);
        let mut word = 0u64;
        for i in base..end {
            if !planes.intersects_aabb_ce(cx[i], cy[i], cz[i], ex[i], ey[i], ez[i]) {
                continue;
            }
            if cz[i] + ez[i] < min_z {
                continue;
            }
            let r2 = rad_sq[i];
            if r2 < min_r2 {
                continue;
            }
            let dx = cx[i] + bx;
            let dy = cy[i] + by;
            let dz = cz[i] + bz;
            let d2 = dx * dx + dy * dy + dz * dz;
            if d2 > max_d2 {
                continue;
            }
            if d2 > proj_d2 && r2 < d2 * proj_r2 {
                continue;
            }
            word |= 1u64 << (i - base);
        }
        out_masks[w] = word;
        visible += word.count_ones() as usize;
    }
    visible
}

/// Fused 8-wide AVX2 + FMA frustum + distance + projected-size + underwater culler.
///
/// # Safety
/// Caller must verify CPU support for `avx2` and `fma`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[inline(never)]
pub unsafe fn frustum_cull_filtered_soa_avx2(
    planes: &FrustumPlanes6,
    cx: &[f32],
    cy: &[f32],
    cz: &[f32],
    ex: &[f32],
    ey: &[f32],
    ez: &[f32],
    rad_sq: &[f32],
    filter: &CullFilterParams,
    out_masks: &mut [u64],
) -> usize {
    use std::arch::x86_64::*;

    let count = cx.len();
    assert_eq!(cy.len(), count);
    assert_eq!(cz.len(), count);
    assert_eq!(ex.len(), count);
    assert_eq!(ey.len(), count);
    assert_eq!(ez.len(), count);
    assert_eq!(rad_sq.len(), count);
    let words = mask_word_count(count);
    assert!(out_masks.len() >= words);
    if count == 0 {
        return 0;
    }

    #[repr(C, align(32))]
    struct FusedVec {
        nx: [__m256; 6],
        ny: [__m256; 6],
        nz: [__m256; 6],
        d: [__m256; 6],
        neg_ax: [__m256; 6],
        neg_ay: [__m256; 6],
        neg_az: [__m256; 6],
        bx: __m256,
        by: __m256,
        bz: __m256,
        max_d2: __m256,
        proj_d2: __m256,
        proj_r2: __m256,
        min_z: __m256,
        min_r2: __m256,
    }

    let fv = FusedVec {
        nx: std::array::from_fn(|i| _mm256_set1_ps(planes.nx[i])),
        ny: std::array::from_fn(|i| _mm256_set1_ps(planes.ny[i])),
        nz: std::array::from_fn(|i| _mm256_set1_ps(planes.nz[i])),
        d: std::array::from_fn(|i| _mm256_set1_ps(planes.d[i])),
        neg_ax: std::array::from_fn(|i| _mm256_set1_ps(-planes.ax[i])),
        neg_ay: std::array::from_fn(|i| _mm256_set1_ps(-planes.ay[i])),
        neg_az: std::array::from_fn(|i| _mm256_set1_ps(-planes.az[i])),
        bx: _mm256_set1_ps(filter.cam_offset[0]),
        by: _mm256_set1_ps(filter.cam_offset[1]),
        bz: _mm256_set1_ps(filter.cam_offset[2]),
        max_d2: _mm256_set1_ps(filter.max_dist_sq),
        proj_d2: _mm256_set1_ps(filter.proj_min_dist_sq),
        proj_r2: _mm256_set1_ps(filter.min_proj_ratio_sq),
        min_z: _mm256_set1_ps(filter.min_top_z),
        min_r2: _mm256_set1_ps(filter.min_rad_sq),
    };

    #[target_feature(enable = "avx2,fma")]
    #[inline]
    unsafe fn eval_8_fused(
        vx: __m256,
        vy: __m256,
        vz: __m256,
        rx: __m256,
        ry: __m256,
        rz: __m256,
        vr2: __m256,
        fv: &FusedVec,
    ) -> u64 {
        let c0 = _mm256_fmadd_ps(
            vz,
            fv.nz[0],
            _mm256_fmadd_ps(vy, fv.ny[0], _mm256_fmadd_ps(vx, fv.nx[0], fv.d[0])),
        );
        let r0 = _mm256_fmadd_ps(
            rz,
            fv.neg_az[0],
            _mm256_fmadd_ps(ry, fv.neg_ay[0], _mm256_mul_ps(rx, fv.neg_ax[0])),
        );
        let mut vis = _mm256_cmp_ps(c0, r0, _CMP_GE_OQ);

        let c1 = _mm256_fmadd_ps(
            vz,
            fv.nz[1],
            _mm256_fmadd_ps(vy, fv.ny[1], _mm256_fmadd_ps(vx, fv.nx[1], fv.d[1])),
        );
        let r1 = _mm256_fmadd_ps(
            rz,
            fv.neg_az[1],
            _mm256_fmadd_ps(ry, fv.neg_ay[1], _mm256_mul_ps(rx, fv.neg_ax[1])),
        );
        vis = _mm256_and_ps(vis, _mm256_cmp_ps(c1, r1, _CMP_GE_OQ));

        let c2 = _mm256_fmadd_ps(
            vz,
            fv.nz[2],
            _mm256_fmadd_ps(vy, fv.ny[2], _mm256_fmadd_ps(vx, fv.nx[2], fv.d[2])),
        );
        let r2 = _mm256_fmadd_ps(
            rz,
            fv.neg_az[2],
            _mm256_fmadd_ps(ry, fv.neg_ay[2], _mm256_mul_ps(rx, fv.neg_ax[2])),
        );
        vis = _mm256_and_ps(vis, _mm256_cmp_ps(c2, r2, _CMP_GE_OQ));

        let c3 = _mm256_fmadd_ps(
            vz,
            fv.nz[3],
            _mm256_fmadd_ps(vy, fv.ny[3], _mm256_fmadd_ps(vx, fv.nx[3], fv.d[3])),
        );
        let r3 = _mm256_fmadd_ps(
            rz,
            fv.neg_az[3],
            _mm256_fmadd_ps(ry, fv.neg_ay[3], _mm256_mul_ps(rx, fv.neg_ax[3])),
        );
        vis = _mm256_and_ps(vis, _mm256_cmp_ps(c3, r3, _CMP_GE_OQ));

        let c4 = _mm256_fmadd_ps(
            vz,
            fv.nz[4],
            _mm256_fmadd_ps(vy, fv.ny[4], _mm256_fmadd_ps(vx, fv.nx[4], fv.d[4])),
        );
        let r4 = _mm256_fmadd_ps(
            rz,
            fv.neg_az[4],
            _mm256_fmadd_ps(ry, fv.neg_ay[4], _mm256_mul_ps(rx, fv.neg_ax[4])),
        );
        vis = _mm256_and_ps(vis, _mm256_cmp_ps(c4, r4, _CMP_GE_OQ));

        let c5 = _mm256_fmadd_ps(
            vz,
            fv.nz[5],
            _mm256_fmadd_ps(vy, fv.ny[5], _mm256_fmadd_ps(vx, fv.nx[5], fv.d[5])),
        );
        let r5 = _mm256_fmadd_ps(
            rz,
            fv.neg_az[5],
            _mm256_fmadd_ps(ry, fv.neg_ay[5], _mm256_mul_ps(rx, fv.neg_ax[5])),
        );
        vis = _mm256_and_ps(vis, _mm256_cmp_ps(c5, r5, _CMP_GE_OQ));

        if _mm256_movemask_ps(vis) == 0 {
            return 0;
        }

        // Underwater check: cz + ez >= min_top_z
        let top_z = _mm256_add_ps(vz, rz);
        vis = _mm256_and_ps(vis, _mm256_cmp_ps(top_z, fv.min_z, _CMP_GE_OQ));

        // Min radius check: rad_sq >= min_rad_sq
        vis = _mm256_and_ps(vis, _mm256_cmp_ps(vr2, fv.min_r2, _CMP_GE_OQ));

        // Distance & projected-size checks: dist_sq <= max_d2 && (dist_sq <= proj_d2 || rad_sq >= dist_sq * proj_r2)
        let dx = _mm256_add_ps(vx, fv.bx);
        let dy = _mm256_add_ps(vy, fv.by);
        let dz = _mm256_add_ps(vz, fv.bz);
        let d2 = _mm256_fmadd_ps(dz, dz, _mm256_fmadd_ps(dy, dy, _mm256_mul_ps(dx, dx)));
        vis = _mm256_and_ps(vis, _mm256_cmp_ps(d2, fv.max_d2, _CMP_LE_OQ));

        let near_ok = _mm256_cmp_ps(d2, fv.proj_d2, _CMP_LE_OQ);
        let proj_ok = _mm256_cmp_ps(vr2, _mm256_mul_ps(d2, fv.proj_r2), _CMP_GE_OQ);
        vis = _mm256_and_ps(vis, _mm256_or_ps(near_ok, proj_ok));

        (_mm256_movemask_ps(vis) as u32) as u64
    }

    let pcx = cx.as_ptr();
    let pcy = cy.as_ptr();
    let pcz = cz.as_ptr();
    let pex = ex.as_ptr();
    let pey = ey.as_ptr();
    let pez = ez.as_ptr();
    let pr2 = rad_sq.as_ptr();

    let mut visible = 0usize;
    let full_words = count / 64;
    for w in 0..full_words {
        let base = w * 64;
        let mut word = 0u64;
        let mut sub = 0usize;
        while sub < 8 {
            let off = base + sub * 8;
            let m = eval_8_fused(
                _mm256_loadu_ps(pcx.add(off)),
                _mm256_loadu_ps(pcy.add(off)),
                _mm256_loadu_ps(pcz.add(off)),
                _mm256_loadu_ps(pex.add(off)),
                _mm256_loadu_ps(pey.add(off)),
                _mm256_loadu_ps(pez.add(off)),
                _mm256_loadu_ps(pr2.add(off)),
                &fv,
            );
            word |= m << (sub * 8);
            sub += 1;
        }
        *out_masks.get_unchecked_mut(w) = word;
        visible += word.count_ones() as usize;
    }

    let rem_start = full_words * 64;
    if rem_start < count {
        let rem = count - rem_start;
        let full_chunks = rem / 8;
        let mut word = 0u64;
        for sub in 0..full_chunks {
            let off = rem_start + sub * 8;
            let m = eval_8_fused(
                _mm256_loadu_ps(pcx.add(off)),
                _mm256_loadu_ps(pcy.add(off)),
                _mm256_loadu_ps(pcz.add(off)),
                _mm256_loadu_ps(pex.add(off)),
                _mm256_loadu_ps(pey.add(off)),
                _mm256_loadu_ps(pez.add(off)),
                _mm256_loadu_ps(pr2.add(off)),
                &fv,
            );
            word |= m << (sub * 8);
        }
        let tail_start = rem_start + full_chunks * 8;
        let [bx, by, bz] = filter.cam_offset;
        for i in tail_start..count {
            if !planes.intersects_aabb_ce(cx[i], cy[i], cz[i], ex[i], ey[i], ez[i]) {
                continue;
            }
            if cz[i] + ez[i] < filter.min_top_z || rad_sq[i] < filter.min_rad_sq {
                continue;
            }
            let dx = cx[i] + bx;
            let dy = cy[i] + by;
            let dz = cz[i] + bz;
            let d2 = dx * dx + dy * dy + dz * dz;
            if d2 > filter.max_dist_sq {
                continue;
            }
            if d2 > filter.proj_min_dist_sq && rad_sq[i] < d2 * filter.min_proj_ratio_sq {
                continue;
            }
            word |= 1u64 << (i - rem_start);
        }
        out_masks[full_words] = word;
        visible += word.count_ones() as usize;
    }

    visible
}

/// Runtime-dispatched fused frustum + distance + projected-size + underwater SoA culler.
#[inline]
pub fn frustum_cull_aabb_filtered_soa(
    planes: &FrustumPlanes6,
    aabbs: &AabbSoa,
    rad_sq: &[f32],
    filter: &CullFilterParams,
    out_masks: &mut [u64],
) -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        if has_avx2_fma() {
            return unsafe {
                frustum_cull_filtered_soa_avx2(
                    planes, &aabbs.cx, &aabbs.cy, &aabbs.cz, &aabbs.ex, &aabbs.ey, &aabbs.ez, rad_sq, filter, out_masks,
                )
            };
        }
    }
    frustum_cull_filtered_soa_scalar(
        planes, &aabbs.cx, &aabbs.cy, &aabbs.cz, &aabbs.ex, &aabbs.ey, &aabbs.ez, rad_sq, filter, out_masks,
    )
}

/// C-ABI entry point for 8-wide AVX2+FMA frustum culling (with automatic scalar fallback).
///
/// Writes `ceil(count / 64)` `u64` words into `out_masks` (unused high bits in the last word
/// are guaranteed zero) and returns the number of visible instances.
///
/// # Safety
/// - `planes` must point to a valid [`FrustumPlanes6`].
/// - `cx, cy, cz, ex, ey, ez` must each point to at least `count` readable `f32` elements
///   (32-byte alignment enables the aligned `vmovaps` fast path).
/// - `out_masks` must point to at least `(count + 63) / 64` writable `u64` elements.
#[no_mangle]
pub unsafe extern "C" fn ark_simd_frustum_cull_soa(
    planes: *const FrustumPlanes6,
    cx: *const f32,
    cy: *const f32,
    cz: *const f32,
    ex: *const f32,
    ey: *const f32,
    ez: *const f32,
    count: usize,
    out_masks: *mut u64,
) -> usize {
    if count == 0
        || planes.is_null()
        || cx.is_null()
        || cy.is_null()
        || cz.is_null()
        || ex.is_null()
        || ey.is_null()
        || ez.is_null()
        || out_masks.is_null()
    {
        return 0;
    }
    let words = mask_word_count(count);
    let planes_ref = &*planes;
    let scx = std::slice::from_raw_parts(cx, count);
    let scy = std::slice::from_raw_parts(cy, count);
    let scz = std::slice::from_raw_parts(cz, count);
    let sex = std::slice::from_raw_parts(ex, count);
    let sey = std::slice::from_raw_parts(ey, count);
    let sez = std::slice::from_raw_parts(ez, count);
    let sout = std::slice::from_raw_parts_mut(out_masks, words);
    frustum_cull_soa(planes_ref, scx, scy, scz, sex, sey, sez, sout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fused_avx2_culler_matches_scalar_across_distance_proj_underwater_and_rad() {
        let vp = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ];
        let planes = FrustumPlanes6::from_view_proj_zo(&vp);
        let n = 197; // Non-multiple of 64 and 8 to exercise all AVX2 + tail paths!
        let mut aabbs = AabbSoa::zeroed(n);
        let mut rad_sq = vec![0.0f32; n];
        for i in 0..n {
            let z = 100.0 + (i as f32) * 35.0;
            let x = ((i % 9) as f32 - 4.0) * 80.0;
            let y = ((i % 7) as f32 - 3.0) * 60.0;
            let r = 20.0 + ((i % 13) as f32) * 25.0;
            aabbs.cx[i] = x;
            aabbs.cy[i] = y;
            aabbs.cz[i] = z;
            aabbs.ex[i] = r;
            aabbs.ey[i] = r;
            aabbs.ez[i] = r;
            rad_sq[i] = r * r;
        }
        let filter = CullFilterParams {
            cam_offset: [15.0, -25.0, 50.0],
            max_dist_sq: 4_500.0 * 4_500.0,
            proj_min_dist_sq: 800.0 * 800.0,
            min_proj_ratio_sq: 0.02 * 0.02,
            min_top_z: 220.0,
            min_rad_sq: 45.0 * 45.0,
        };
        let words = mask_word_count(n);
        let mut mask_simd = vec![0u64; words];
        let mut mask_scalar = vec![0u64; words];
        let c_simd = frustum_cull_aabb_filtered_soa(&planes, &aabbs, &rad_sq, &filter, &mut mask_simd);
        let c_scalar = frustum_cull_filtered_soa_scalar(
            &planes,
            &aabbs.cx,
            &aabbs.cy,
            &aabbs.cz,
            &aabbs.ex,
            &aabbs.ey,
            &aabbs.ez,
            &rad_sq,
            &filter,
            &mut mask_scalar,
        );
        assert_eq!(c_simd, c_scalar);
        assert_eq!(mask_simd, mask_scalar);
        assert!(c_simd > 0 && c_simd < n);
    }
}
