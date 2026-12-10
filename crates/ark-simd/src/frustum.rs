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
            let inv_len = if len_sq > 0.0 {
                1.0 / len_sq.sqrt()
            } else {
                1.0
            };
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
    pub fn intersects_aabb_ce(
        &self,
        cx: f32,
        cy: f32,
        cz: f32,
        ex: f32,
        ey: f32,
        ez: f32,
    ) -> bool {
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

            let ok = (x * nx[0] + y * ny[0] + z * nz[0] + d[0]
                >= rx * neg_ax[0] + ry * neg_ay[0] + rz * neg_az[0])
                & (x * nx[1] + y * ny[1] + z * nz[1] + d[1]
                    >= rx * neg_ax[1] + ry * neg_ay[1] + rz * neg_az[1])
                & (x * nx[2] + y * ny[2] + z * nz[2] + d[2]
                    >= rx * neg_ax[2] + ry * neg_ay[2] + rz * neg_az[2])
                & (x * nx[3] + y * ny[3] + z * nz[3] + d[3]
                    >= rx * neg_ax[3] + ry * neg_ay[3] + rz * neg_az[3])
                & (x * nx[4] + y * ny[4] + z * nz[4] + d[4]
                    >= rx * neg_ax[4] + ry * neg_ay[4] + rz * neg_az[4])
                & (x * nx[5] + y * ny[5] + z * nz[5] + d[5]
                    >= rx * neg_ax[5] + ry * neg_ay[5] + rz * neg_az[5]);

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

            let ok = (x * nx[0] + y * ny[0] + z * nz[0] + d[0]
                >= rx * neg_ax[0] + ry * neg_ay[0] + rz * neg_az[0])
                & (x * nx[1] + y * ny[1] + z * nz[1] + d[1]
                    >= rx * neg_ax[1] + ry * neg_ay[1] + rz * neg_az[1])
                & (x * nx[2] + y * ny[2] + z * nz[2] + d[2]
                    >= rx * neg_ax[2] + ry * neg_ay[2] + rz * neg_az[2])
                & (x * nx[3] + y * ny[3] + z * nz[3] + d[3]
                    >= rx * neg_ax[3] + ry * neg_ay[3] + rz * neg_az[3])
                & (x * nx[4] + y * ny[4] + z * nz[4] + d[4]
                    >= rx * neg_ax[4] + ry * neg_ay[4] + rz * neg_az[4])
                & (x * nx[5] + y * ny[5] + z * nz[5] + d[5]
                    >= rx * neg_ax[5] + ry * neg_ay[5] + rz * neg_az[5]);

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
    unsafe fn eval_8(
        vx: __m256,
        vy: __m256,
        vz: __m256,
        rx: __m256,
        ry: __m256,
        rz: __m256,
        pv: &PlanesVec,
    ) -> u64 {
        let c0 = _mm256_fmadd_ps(vz, pv.nz[0], _mm256_fmadd_ps(vy, pv.ny[0], _mm256_fmadd_ps(vx, pv.nx[0], pv.d[0])));
        let r0 = _mm256_fmadd_ps(rz, pv.neg_az[0], _mm256_fmadd_ps(ry, pv.neg_ay[0], _mm256_mul_ps(rx, pv.neg_ax[0])));
        let mut vis = _mm256_cmp_ps(c0, r0, _CMP_GE_OQ);

        let c1 = _mm256_fmadd_ps(vz, pv.nz[1], _mm256_fmadd_ps(vy, pv.ny[1], _mm256_fmadd_ps(vx, pv.nx[1], pv.d[1])));
        let r1 = _mm256_fmadd_ps(rz, pv.neg_az[1], _mm256_fmadd_ps(ry, pv.neg_ay[1], _mm256_mul_ps(rx, pv.neg_ax[1])));
        vis = _mm256_and_ps(vis, _mm256_cmp_ps(c1, r1, _CMP_GE_OQ));

        let c2 = _mm256_fmadd_ps(vz, pv.nz[2], _mm256_fmadd_ps(vy, pv.ny[2], _mm256_fmadd_ps(vx, pv.nx[2], pv.d[2])));
        let r2 = _mm256_fmadd_ps(rz, pv.neg_az[2], _mm256_fmadd_ps(ry, pv.neg_ay[2], _mm256_mul_ps(rx, pv.neg_ax[2])));
        vis = _mm256_and_ps(vis, _mm256_cmp_ps(c2, r2, _CMP_GE_OQ));

        let c3 = _mm256_fmadd_ps(vz, pv.nz[3], _mm256_fmadd_ps(vy, pv.ny[3], _mm256_fmadd_ps(vx, pv.nx[3], pv.d[3])));
        let r3 = _mm256_fmadd_ps(rz, pv.neg_az[3], _mm256_fmadd_ps(ry, pv.neg_ay[3], _mm256_mul_ps(rx, pv.neg_ax[3])));
        vis = _mm256_and_ps(vis, _mm256_cmp_ps(c3, r3, _CMP_GE_OQ));

        let c4 = _mm256_fmadd_ps(vz, pv.nz[4], _mm256_fmadd_ps(vy, pv.ny[4], _mm256_fmadd_ps(vx, pv.nx[4], pv.d[4])));
        let r4 = _mm256_fmadd_ps(rz, pv.neg_az[4], _mm256_fmadd_ps(ry, pv.neg_ay[4], _mm256_mul_ps(rx, pv.neg_ax[4])));
        vis = _mm256_and_ps(vis, _mm256_cmp_ps(c4, r4, _CMP_GE_OQ));

        let c5 = _mm256_fmadd_ps(vz, pv.nz[5], _mm256_fmadd_ps(vy, pv.ny[5], _mm256_fmadd_ps(vx, pv.nx[5], pv.d[5])));
        let r5 = _mm256_fmadd_ps(rz, pv.neg_az[5], _mm256_fmadd_ps(ry, pv.neg_ay[5], _mm256_mul_ps(rx, pv.neg_ax[5])));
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
            return unsafe {
                frustum_cull_soa_avx2(planes, cx, cy, cz, ex, ey, ez, out_masks)
            };
        }
    }
    frustum_cull_soa_scalar(planes, cx, cy, cz, ex, ey, ez, out_masks)
}

/// Convenience wrapper for culling an [`AabbSoa`] buffer.
#[inline]
pub fn frustum_cull_aabb_soa(
    planes: &FrustumPlanes6,
    aabbs: &AabbSoa,
    out_masks: &mut [u64],
) -> usize {
    frustum_cull_soa(
        planes,
        &aabbs.cx,
        &aabbs.cy,
        &aabbs.cz,
        &aabbs.ex,
        &aabbs.ey,
        &aabbs.ez,
        out_masks,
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
