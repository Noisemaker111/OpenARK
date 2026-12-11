//! 8-Wide SoA 3×4 Affine Bone-Matrix Multiply (AVX2 + FMA with safe scalar fallback).
//!
//! Computes `world[i] = parent[i] * local[i]` for skeletal hierarchies stored in level-ordered
//! Structure-of-Arrays (SoA) row-major 3×4 affine layout (12 `f32` arrays, 8 bones per AVX2
//! instruction, zero YMM register spills: 12 regs for `local` + 3 regs for one `parent` row +
//! 1 renamed accumulator = exact 16-YMM fit).
//!
//! Row-major convention matches `ark-subsystems::math::Mat3x4`:
//! - Row 0: `[m00, m01, m02, m03 (=tx)]`  (indices `0..4`)
//! - Row 1: `[m10, m11, m12, m13 (=ty)]`  (indices `4..8`)
//! - Row 2: `[m20, m21, m22, m23 (=tz)]`  (indices `8..12`)

use crate::aligned::{has_avx2_fma, is_aligned_32, AlignedBuf};

/// Number of `f32` components per 3×4 affine matrix.
pub const MAT3X4_LANES: usize = 12;

/// 32-byte aligned SoA storage for `N` row-major 3×4 affine bone matrices.
///
/// Channel order: `[m00, m01, m02, m03, m10, m11, m12, m13, m20, m21, m22, m23]`.
pub struct BoneMatricesSoa {
    pub m: [AlignedBuf<f32>; MAT3X4_LANES],
}

impl BoneMatricesSoa {
    /// Allocates 12 zeroed 32-byte-aligned arrays of length `count`.
    pub fn zeroed(count: usize) -> Self {
        Self {
            m: std::array::from_fn(|_| AlignedBuf::zeroed(count)),
        }
    }

    /// Allocates `count` identity 3×4 matrices (`m00 = m11 = m22 = 1.0`, others `0.0`).
    pub fn identity(count: usize) -> Self {
        let mut s = Self::zeroed(count);
        s.m[0].fill(1.0);
        s.m[5].fill(1.0);
        s.m[10].fill(1.0);
        s
    }

    #[inline(always)]
    pub fn len(&self) -> usize {
        self.m[0].len()
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.m[0].is_empty()
    }

    /// Writes a single row-major 3×4 matrix at `index`.
    #[inline]
    pub fn set(&mut self, index: usize, rows: [[f32; 4]; 3]) {
        self.m[0][index] = rows[0][0];
        self.m[1][index] = rows[0][1];
        self.m[2][index] = rows[0][2];
        self.m[3][index] = rows[0][3];
        self.m[4][index] = rows[1][0];
        self.m[5][index] = rows[1][1];
        self.m[6][index] = rows[1][2];
        self.m[7][index] = rows[1][3];
        self.m[8][index] = rows[2][0];
        self.m[9][index] = rows[2][1];
        self.m[10][index] = rows[2][2];
        self.m[11][index] = rows[2][3];
    }

    /// Reads a single row-major 3×4 matrix at `index`.
    #[inline]
    pub fn get(&self, index: usize) -> [[f32; 4]; 3] {
        [
            [
                self.m[0][index],
                self.m[1][index],
                self.m[2][index],
                self.m[3][index],
            ],
            [
                self.m[4][index],
                self.m[5][index],
                self.m[6][index],
                self.m[7][index],
            ],
            [
                self.m[8][index],
                self.m[9][index],
                self.m[10][index],
                self.m[11][index],
            ],
        ]
    }

    /// Borrows all 12 channels as const slices.
    #[inline]
    pub fn as_slices(&self) -> [&[f32]; MAT3X4_LANES] {
        [
            &self.m[0],
            &self.m[1],
            &self.m[2],
            &self.m[3],
            &self.m[4],
            &self.m[5],
            &self.m[6],
            &self.m[7],
            &self.m[8],
            &self.m[9],
            &self.m[10],
            &self.m[11],
        ]
    }

    /// Borrows all 12 channels as raw const pointers (for C-ABI calls).
    #[inline]
    pub fn as_const_ptrs(&self) -> SoaMat3x4Ptrs {
        SoaMat3x4Ptrs {
            m: std::array::from_fn(|k| self.m[k].as_ptr()),
        }
    }

    /// Borrows all 12 channels as raw mutable pointers (for C-ABI calls).
    #[inline]
    pub fn as_mut_ptrs(&mut self) -> SoaMat3x4MutPtrs {
        SoaMat3x4MutPtrs {
            m: std::array::from_fn(|k| self.m[k].as_mut_ptr()),
        }
    }

    /// Returns the maximum absolute element-wise difference against `other`.
    pub fn max_abs_diff(&self, other: &Self) -> f32 {
        assert_eq!(self.len(), other.len());
        let mut max_err = 0.0f32;
        for ch in 0..MAT3X4_LANES {
            let a = &self.m[ch];
            let b = &other.m[ch];
            for i in 0..a.len() {
                let err = (a[i] - b[i]).abs();
                if err > max_err || err.is_nan() {
                    max_err = err;
                }
            }
        }
        max_err
    }
}

/// C-ABI bundle of 12 read-only SoA channel pointers (`[m00..m23]`).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SoaMat3x4Ptrs {
    pub m: [*const f32; MAT3X4_LANES],
}

/// C-ABI bundle of 12 writable SoA channel pointers (`[m00..m23]`).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SoaMat3x4MutPtrs {
    pub m: [*mut f32; MAT3X4_LANES],
}

/// Scalar reference SoA 3×4 affine matrix multiply (`world[i] = parent[i] * local[i]`).
///
/// # Safety
/// Every channel pointer in `parent`, `local`, and `world` must be valid for `count` elements,
/// and `world` must not overlap `parent` or `local`.
#[inline(never)]
pub unsafe fn bones_mul_mat3x4_soa_scalar_raw(
    parent: &SoaMat3x4Ptrs,
    local: &SoaMat3x4Ptrs,
    world: &SoaMat3x4MutPtrs,
    count: usize,
) {
    let pm = parent.m;
    let lm = local.m;
    let wm = world.m;

    for i in 0..count {
        let l00 = *lm[0].add(i);
        let l01 = *lm[1].add(i);
        let l02 = *lm[2].add(i);
        let l03 = *lm[3].add(i);
        let l10 = *lm[4].add(i);
        let l11 = *lm[5].add(i);
        let l12 = *lm[6].add(i);
        let l13 = *lm[7].add(i);
        let l20 = *lm[8].add(i);
        let l21 = *lm[9].add(i);
        let l22 = *lm[10].add(i);
        let l23 = *lm[11].add(i);

        // Row 0
        let p00 = *pm[0].add(i);
        let p01 = *pm[1].add(i);
        let p02 = *pm[2].add(i);
        let p03 = *pm[3].add(i);
        *wm[0].add(i) = p00 * l00 + p01 * l10 + p02 * l20;
        *wm[1].add(i) = p00 * l01 + p01 * l11 + p02 * l21;
        *wm[2].add(i) = p00 * l02 + p01 * l12 + p02 * l22;
        *wm[3].add(i) = (p03 + p00 * l03) + p01 * l13 + p02 * l23;

        // Row 1
        let p10 = *pm[4].add(i);
        let p11 = *pm[5].add(i);
        let p12 = *pm[6].add(i);
        let p13 = *pm[7].add(i);
        *wm[4].add(i) = p10 * l00 + p11 * l10 + p12 * l20;
        *wm[5].add(i) = p10 * l01 + p11 * l11 + p12 * l21;
        *wm[6].add(i) = p10 * l02 + p11 * l12 + p12 * l22;
        *wm[7].add(i) = (p13 + p10 * l03) + p11 * l13 + p12 * l23;

        // Row 2
        let p20 = *pm[8].add(i);
        let p21 = *pm[9].add(i);
        let p22 = *pm[10].add(i);
        let p23 = *pm[11].add(i);
        *wm[8].add(i) = p20 * l00 + p21 * l10 + p22 * l20;
        *wm[9].add(i) = p20 * l01 + p21 * l11 + p22 * l21;
        *wm[10].add(i) = p20 * l02 + p21 * l12 + p22 * l22;
        *wm[11].add(i) = (p23 + p20 * l03) + p21 * l13 + p22 * l23;
    }
}

/// Safe Rust wrapper for scalar SoA 3×4 affine matrix multiply.
pub fn bones_mul_mat3x4_soa_scalar(
    parent: &BoneMatricesSoa,
    local: &BoneMatricesSoa,
    world: &mut BoneMatricesSoa,
) {
    let count = parent.len();
    assert_eq!(local.len(), count);
    assert_eq!(world.len(), count);
    let pp = parent.as_const_ptrs();
    let lp = local.as_const_ptrs();
    let wp = world.as_mut_ptrs();
    // SAFETY: distinct `BoneMatricesSoa` instances of equal length `count`.
    unsafe {
        bones_mul_mat3x4_soa_scalar_raw(&pp, &lp, &wp, count);
    }
}

/// Explicit AVX2 + FMA 8-wide SoA 3×4 affine matrix multiply (`world[i] = parent[i] * local[i]`).
///
/// Uses an exact 16-YMM register allocation (12 regs for `local`, 3 regs for one row of `parent`,
/// 1 renamed output accumulator) for minimum memory traffic (24 loads + 12 stores per 8 bones).
///
/// # Safety
/// - CPU must support `avx2` and `fma`.
/// - All pointers in `parent`, `local`, and `world` must be valid for `count` `f32` elements
///   and `world` must not alias `parent` or `local`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[inline(never)]
pub unsafe fn bones_mul_mat3x4_soa_avx2_raw(
    parent: &SoaMat3x4Ptrs,
    local: &SoaMat3x4Ptrs,
    world: &SoaMat3x4MutPtrs,
    count: usize,
) {
    use std::arch::x86_64::*;

    if count == 0 {
        return;
    }

    let pm = parent.m;
    let lm = local.m;
    let wm = world.m;

    let mut all_aligned = true;
    for k in 0..MAT3X4_LANES {
        if !is_aligned_32(pm[k]) || !is_aligned_32(lm[k]) || !is_aligned_32(wm[k]) {
            all_aligned = false;
            break;
        }
    }

    let vec_end = count & !7usize;
    let mut i = 0usize;

    if all_aligned {
        while i < vec_end {
            let l00 = _mm256_load_ps(lm[0].add(i));
            let l01 = _mm256_load_ps(lm[1].add(i));
            let l02 = _mm256_load_ps(lm[2].add(i));
            let l03 = _mm256_load_ps(lm[3].add(i));
            let l10 = _mm256_load_ps(lm[4].add(i));
            let l11 = _mm256_load_ps(lm[5].add(i));
            let l12 = _mm256_load_ps(lm[6].add(i));
            let l13 = _mm256_load_ps(lm[7].add(i));
            let l20 = _mm256_load_ps(lm[8].add(i));
            let l21 = _mm256_load_ps(lm[9].add(i));
            let l22 = _mm256_load_ps(lm[10].add(i));
            let l23 = _mm256_load_ps(lm[11].add(i));

            // Row 0
            let p00 = _mm256_load_ps(pm[0].add(i));
            let p01 = _mm256_load_ps(pm[1].add(i));
            let p02 = _mm256_load_ps(pm[2].add(i));
            _mm256_store_ps(
                wm[0].add(i),
                _mm256_fmadd_ps(p02, l20, _mm256_fmadd_ps(p01, l10, _mm256_mul_ps(p00, l00))),
            );
            _mm256_store_ps(
                wm[1].add(i),
                _mm256_fmadd_ps(p02, l21, _mm256_fmadd_ps(p01, l11, _mm256_mul_ps(p00, l01))),
            );
            _mm256_store_ps(
                wm[2].add(i),
                _mm256_fmadd_ps(p02, l22, _mm256_fmadd_ps(p01, l12, _mm256_mul_ps(p00, l02))),
            );
            let p03 = _mm256_load_ps(pm[3].add(i));
            _mm256_store_ps(
                wm[3].add(i),
                _mm256_fmadd_ps(p02, l23, _mm256_fmadd_ps(p01, l13, _mm256_fmadd_ps(p00, l03, p03))),
            );

            // Row 1
            let p10 = _mm256_load_ps(pm[4].add(i));
            let p11 = _mm256_load_ps(pm[5].add(i));
            let p12 = _mm256_load_ps(pm[6].add(i));
            _mm256_store_ps(
                wm[4].add(i),
                _mm256_fmadd_ps(p12, l20, _mm256_fmadd_ps(p11, l10, _mm256_mul_ps(p10, l00))),
            );
            _mm256_store_ps(
                wm[5].add(i),
                _mm256_fmadd_ps(p12, l21, _mm256_fmadd_ps(p11, l11, _mm256_mul_ps(p10, l01))),
            );
            _mm256_store_ps(
                wm[6].add(i),
                _mm256_fmadd_ps(p12, l22, _mm256_fmadd_ps(p11, l12, _mm256_mul_ps(p10, l02))),
            );
            let p13 = _mm256_load_ps(pm[7].add(i));
            _mm256_store_ps(
                wm[7].add(i),
                _mm256_fmadd_ps(p12, l23, _mm256_fmadd_ps(p11, l13, _mm256_fmadd_ps(p10, l03, p13))),
            );

            // Row 2
            let p20 = _mm256_load_ps(pm[8].add(i));
            let p21 = _mm256_load_ps(pm[9].add(i));
            let p22 = _mm256_load_ps(pm[10].add(i));
            _mm256_store_ps(
                wm[8].add(i),
                _mm256_fmadd_ps(p22, l20, _mm256_fmadd_ps(p21, l10, _mm256_mul_ps(p20, l00))),
            );
            _mm256_store_ps(
                wm[9].add(i),
                _mm256_fmadd_ps(p22, l21, _mm256_fmadd_ps(p21, l11, _mm256_mul_ps(p20, l01))),
            );
            _mm256_store_ps(
                wm[10].add(i),
                _mm256_fmadd_ps(p22, l22, _mm256_fmadd_ps(p21, l12, _mm256_mul_ps(p20, l02))),
            );
            let p23 = _mm256_load_ps(pm[11].add(i));
            _mm256_store_ps(
                wm[11].add(i),
                _mm256_fmadd_ps(p22, l23, _mm256_fmadd_ps(p21, l13, _mm256_fmadd_ps(p20, l03, p23))),
            );

            i += 8;
        }
    } else {
        while i < vec_end {
            let l00 = _mm256_loadu_ps(lm[0].add(i));
            let l01 = _mm256_loadu_ps(lm[1].add(i));
            let l02 = _mm256_loadu_ps(lm[2].add(i));
            let l03 = _mm256_loadu_ps(lm[3].add(i));
            let l10 = _mm256_loadu_ps(lm[4].add(i));
            let l11 = _mm256_loadu_ps(lm[5].add(i));
            let l12 = _mm256_loadu_ps(lm[6].add(i));
            let l13 = _mm256_loadu_ps(lm[7].add(i));
            let l20 = _mm256_loadu_ps(lm[8].add(i));
            let l21 = _mm256_loadu_ps(lm[9].add(i));
            let l22 = _mm256_loadu_ps(lm[10].add(i));
            let l23 = _mm256_loadu_ps(lm[11].add(i));

            // Row 0
            let p00 = _mm256_loadu_ps(pm[0].add(i));
            let p01 = _mm256_loadu_ps(pm[1].add(i));
            let p02 = _mm256_loadu_ps(pm[2].add(i));
            _mm256_storeu_ps(
                wm[0].add(i),
                _mm256_fmadd_ps(p02, l20, _mm256_fmadd_ps(p01, l10, _mm256_mul_ps(p00, l00))),
            );
            _mm256_storeu_ps(
                wm[1].add(i),
                _mm256_fmadd_ps(p02, l21, _mm256_fmadd_ps(p01, l11, _mm256_mul_ps(p00, l01))),
            );
            _mm256_storeu_ps(
                wm[2].add(i),
                _mm256_fmadd_ps(p02, l22, _mm256_fmadd_ps(p01, l12, _mm256_mul_ps(p00, l02))),
            );
            let p03 = _mm256_loadu_ps(pm[3].add(i));
            _mm256_storeu_ps(
                wm[3].add(i),
                _mm256_fmadd_ps(p02, l23, _mm256_fmadd_ps(p01, l13, _mm256_fmadd_ps(p00, l03, p03))),
            );

            // Row 1
            let p10 = _mm256_loadu_ps(pm[4].add(i));
            let p11 = _mm256_loadu_ps(pm[5].add(i));
            let p12 = _mm256_loadu_ps(pm[6].add(i));
            _mm256_storeu_ps(
                wm[4].add(i),
                _mm256_fmadd_ps(p12, l20, _mm256_fmadd_ps(p11, l10, _mm256_mul_ps(p10, l00))),
            );
            _mm256_storeu_ps(
                wm[5].add(i),
                _mm256_fmadd_ps(p12, l21, _mm256_fmadd_ps(p11, l11, _mm256_mul_ps(p10, l01))),
            );
            _mm256_storeu_ps(
                wm[6].add(i),
                _mm256_fmadd_ps(p12, l22, _mm256_fmadd_ps(p11, l12, _mm256_mul_ps(p10, l02))),
            );
            let p13 = _mm256_loadu_ps(pm[7].add(i));
            _mm256_storeu_ps(
                wm[7].add(i),
                _mm256_fmadd_ps(p12, l23, _mm256_fmadd_ps(p11, l13, _mm256_fmadd_ps(p10, l03, p13))),
            );

            // Row 2
            let p20 = _mm256_loadu_ps(pm[8].add(i));
            let p21 = _mm256_loadu_ps(pm[9].add(i));
            let p22 = _mm256_loadu_ps(pm[10].add(i));
            _mm256_storeu_ps(
                wm[8].add(i),
                _mm256_fmadd_ps(p22, l20, _mm256_fmadd_ps(p21, l10, _mm256_mul_ps(p20, l00))),
            );
            _mm256_storeu_ps(
                wm[9].add(i),
                _mm256_fmadd_ps(p22, l21, _mm256_fmadd_ps(p21, l11, _mm256_mul_ps(p20, l01))),
            );
            _mm256_storeu_ps(
                wm[10].add(i),
                _mm256_fmadd_ps(p22, l22, _mm256_fmadd_ps(p21, l12, _mm256_mul_ps(p20, l02))),
            );
            let p23 = _mm256_loadu_ps(pm[11].add(i));
            _mm256_storeu_ps(
                wm[11].add(i),
                _mm256_fmadd_ps(p22, l23, _mm256_fmadd_ps(p21, l13, _mm256_fmadd_ps(p20, l03, p23))),
            );

            i += 8;
        }
    }

    // Scalar tail for `count % 8`.
    if i < count {
        let tail_parent = SoaMat3x4Ptrs {
            m: std::array::from_fn(|k| pm[k].add(i)),
        };
        let tail_local = SoaMat3x4Ptrs {
            m: std::array::from_fn(|k| lm[k].add(i)),
        };
        let tail_world = SoaMat3x4MutPtrs {
            m: std::array::from_fn(|k| wm[k].add(i)),
        };
        bones_mul_mat3x4_soa_scalar_raw(&tail_parent, &tail_local, &tail_world, count - i);
    }
}

/// Safe Rust wrapper for explicit AVX2+FMA SoA 3×4 affine matrix multiply.
///
/// # Safety
/// Caller must ensure CPU supports `avx2` and `fma`.
#[cfg(target_arch = "x86_64")]
pub unsafe fn bones_mul_mat3x4_soa_avx2(
    parent: &BoneMatricesSoa,
    local: &BoneMatricesSoa,
    world: &mut BoneMatricesSoa,
) {
    let count = parent.len();
    assert_eq!(local.len(), count);
    assert_eq!(world.len(), count);
    let pp = parent.as_const_ptrs();
    let lp = local.as_const_ptrs();
    let wp = world.as_mut_ptrs();
    bones_mul_mat3x4_soa_avx2_raw(&pp, &lp, &wp, count);
}

/// Runtime-dispatched SoA 3×4 affine matrix multiply (`world[i] = parent[i] * local[i]`).
#[inline]
pub fn bones_mul_mat3x4_soa(
    parent: &BoneMatricesSoa,
    local: &BoneMatricesSoa,
    world: &mut BoneMatricesSoa,
) {
    #[cfg(target_arch = "x86_64")]
    {
        if has_avx2_fma() {
            // SAFETY: `has_avx2_fma()` verified CPU support.
            unsafe {
                bones_mul_mat3x4_soa_avx2(parent, local, world);
            }
            return;
        }
    }
    bones_mul_mat3x4_soa_scalar(parent, local, world);
}

/// Evaluates a full level-ordered skeletal hierarchy for `dino_count` dinos × `parents.len()` bones
/// stored in bone-major SoA layout (`slot = bone * dino_count + dino`).
///
/// For every root bone (`parents[b] < 0`), copies `local[b]` directly to `world[b]`.
/// For every child bone (`p = parents[b]`, with topological invariant `0 <= p < b`), multiplies
/// `world[p] * local[b] -> world[b]` contiguously across all `dino_count` dinos with zero gathers.
pub fn bones_eval_hierarchy_soa(
    parents: &[i16],
    local: &BoneMatricesSoa,
    world: &mut BoneMatricesSoa,
    dino_count: usize,
) {
    let bone_count = parents.len();
    let total = bone_count.checked_mul(dino_count).expect("bone count overflow");
    assert_eq!(local.len(), total);
    assert_eq!(world.len(), total);
    if total == 0 {
        return;
    }

    #[cfg(target_arch = "x86_64")]
    let use_avx2 = has_avx2_fma();
    let lm = local.as_const_ptrs();
    let wm = world.as_mut_ptrs();

    for (b, &p) in parents.iter().enumerate() {
        assert!(
            p < b as i16 && p >= -1,
            "skeleton must be topologically sorted: bone {b} has parent {p}"
        );
        let dst_off = b * dino_count;
        if p < 0 {
            for k in 0..MAT3X4_LANES {
                // SAFETY: non-overlapping buffers of size `total`.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        lm.m[k].add(dst_off),
                        wm.m[k].add(dst_off),
                        dino_count,
                    );
                }
            }
        } else {
            let par_off = (p as usize) * dino_count;
            let parent_ptrs = SoaMat3x4Ptrs {
                m: std::array::from_fn(|k| unsafe { wm.m[k].add(par_off) as *const f32 }),
            };
            let local_ptrs = SoaMat3x4Ptrs {
                m: std::array::from_fn(|k| unsafe { lm.m[k].add(dst_off) }),
            };
            let world_ptrs = SoaMat3x4MutPtrs {
                m: std::array::from_fn(|k| unsafe { wm.m[k].add(dst_off) }),
            };
            // SAFETY: `par_off != dst_off` because `p < b`, so parent and world slices are disjoint.
            unsafe {
                #[cfg(target_arch = "x86_64")]
                if use_avx2 {
                    bones_mul_mat3x4_soa_avx2_raw(&parent_ptrs, &local_ptrs, &world_ptrs, dino_count);
                    continue;
                }
                bones_mul_mat3x4_soa_scalar_raw(&parent_ptrs, &local_ptrs, &world_ptrs, dino_count);
            }
        }
    }
}

/// Scalar reference hierarchy evaluator (for differential parity and benchmarking).
pub fn bones_eval_hierarchy_soa_scalar(
    parents: &[i16],
    local: &BoneMatricesSoa,
    world: &mut BoneMatricesSoa,
    dino_count: usize,
) {
    let bone_count = parents.len();
    let total = bone_count.checked_mul(dino_count).expect("bone count overflow");
    assert_eq!(local.len(), total);
    assert_eq!(world.len(), total);
    if total == 0 {
        return;
    }

    let lm = local.as_const_ptrs();
    let wm = world.as_mut_ptrs();

    for (b, &p) in parents.iter().enumerate() {
        assert!(p < b as i16 && p >= -1);
        let dst_off = b * dino_count;
        if p < 0 {
            for k in 0..MAT3X4_LANES {
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        lm.m[k].add(dst_off),
                        wm.m[k].add(dst_off),
                        dino_count,
                    );
                }
            }
        } else {
            let par_off = (p as usize) * dino_count;
            let parent_ptrs = SoaMat3x4Ptrs {
                m: std::array::from_fn(|k| unsafe { wm.m[k].add(par_off) as *const f32 }),
            };
            let local_ptrs = SoaMat3x4Ptrs {
                m: std::array::from_fn(|k| unsafe { lm.m[k].add(dst_off) }),
            };
            let world_ptrs = SoaMat3x4MutPtrs {
                m: std::array::from_fn(|k| unsafe { wm.m[k].add(dst_off) }),
            };
            unsafe {
                bones_mul_mat3x4_soa_scalar_raw(&parent_ptrs, &local_ptrs, &world_ptrs, dino_count);
            }
        }
    }
}

/// C-ABI entry point for 8-wide AVX2+FMA SoA 3×4 affine bone-matrix multiply.
///
/// # Safety
/// - `parent`, `local`, `world` must be non-null and every channel pointer valid for `count` floats.
/// - `world` channels must not overlap `parent` or `local` channels.
#[no_mangle]
pub unsafe extern "C" fn ark_simd_bones_mul_mat3x4_soa(
    parent: *const SoaMat3x4Ptrs,
    local: *const SoaMat3x4Ptrs,
    world: *const SoaMat3x4MutPtrs,
    count: usize,
) {
    if count == 0 || parent.is_null() || local.is_null() || world.is_null() {
        return;
    }
    let p = &*parent;
    let l = &*local;
    let w = &*world;
    for k in 0..MAT3X4_LANES {
        if p.m[k].is_null() || l.m[k].is_null() || w.m[k].is_null() {
            return;
        }
    }
    #[cfg(target_arch = "x86_64")]
    {
        if has_avx2_fma() {
            bones_mul_mat3x4_soa_avx2_raw(p, l, w, count);
            return;
        }
    }
    bones_mul_mat3x4_soa_scalar_raw(p, l, w, count);
}
