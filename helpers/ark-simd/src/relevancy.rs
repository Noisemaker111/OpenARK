//! 8-Wide SoA Distance² / Relevancy Matrix Sweep (AVX2 + FMA + branchless `vpermd` compaction).
//!
//! Designed for server replication (`UNetDriver::ServerReplicateActors`), dino unstasis gating,
//! and `SpatialWorldIndex` relevancy sweeps: tests `50,000+` dinos against `N` player positions
//! and squared relevancy radii, outputting compact active `u32` index lists with ZERO branches
//! in the inner distance² and compaction hot loops.

use crate::aligned::{has_avx2_fma, is_aligned_32, AlignedBuf};

/// 32-byte aligned Structure-of-Arrays position storage for `N` actors/dinos.
pub struct PositionsSoa {
    pub x: AlignedBuf<f32>,
    pub y: AlignedBuf<f32>,
    pub z: AlignedBuf<f32>,
}

impl PositionsSoa {
    pub fn zeroed(count: usize) -> Self {
        Self {
            x: AlignedBuf::zeroed(count),
            y: AlignedBuf::zeroed(count),
            z: AlignedBuf::zeroed(count),
        }
    }

    #[inline(always)]
    pub fn len(&self) -> usize {
        self.x.len()
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.x.is_empty()
    }
}

/// Compile-time 256-entry permutation table for branchless 8-wide `vpermd` index compaction.
///
/// For any 8-bit `mask` from `_mm256_movemask_ps`, `COMPACT_LUT[mask]` holds the lane indices
/// of all set bits packed contiguously into lanes `0..popcnt(mask)` (padded with `0`).
const fn build_compact_lut() -> [[i32; 8]; 256] {
    let mut table = [[0i32; 8]; 256];
    let mut mask = 0usize;
    while mask < 256 {
        let mut out = 0usize;
        let mut bit = 0usize;
        while bit < 8 {
            if (mask & (1 << bit)) != 0 {
                table[mask][out] = bit as i32;
                out += 1;
            }
            bit += 1;
        }
        mask += 1;
    }
    table
}

#[repr(C, align(32))]
struct AlignedCompactLut([[i32; 8]; 256]);

static COMPACT_LUT: AlignedCompactLut = AlignedCompactLut(build_compact_lut());

/// Scalar reference union relevancy sweep: writes every dino index `i` within `player_r2[p]`
/// of AT LEAST ONE player `p in 0..num_players` into `out_indices`.
///
/// Returns total active dinos matched (writes up to `out_indices.len()` indices).
#[inline(never)]
pub fn relevancy_sweep_any_scalar(
    dino_x: &[f32],
    dino_y: &[f32],
    dino_z: &[f32],
    player_x: &[f32],
    player_y: &[f32],
    player_z: &[f32],
    player_r2: &[f32],
    out_indices: &mut [u32],
) -> usize {
    let num_dinos = dino_x.len();
    assert_eq!(dino_y.len(), num_dinos);
    assert_eq!(dino_z.len(), num_dinos);
    let num_players = player_x.len();
    assert_eq!(player_y.len(), num_players);
    assert_eq!(player_z.len(), num_players);
    assert_eq!(player_r2.len(), num_players);

    if num_dinos == 0 || num_players == 0 {
        return 0;
    }

    let out_cap = out_indices.len();
    let mut written = 0usize;
    let mut total_hits = 0usize;

    for i in 0..num_dinos {
        let dx = dino_x[i];
        let dy = dino_y[i];
        let dz = dino_z[i];
        let mut active = false;
        for p in 0..num_players {
            let vx = dx - player_x[p];
            let vy = dy - player_y[p];
            let vz = dz - player_z[p];
            let d2 = vx * vx + vy * vy + vz * vz;
            if d2 <= player_r2[p] {
                active = true;
                break;
            }
        }
        if active {
            if written < out_cap {
                out_indices[written] = i as u32;
                written += 1;
            }
            total_hits += 1;
        }
    }
    total_hits
}

/// Explicit AVX2 + FMA union relevancy sweep with 4-player register unrolling and branchless
/// `vpermd` (`_mm256_permutevar8x32_epi32`) index compaction.
///
/// Each 8-dino block is loaded ONCE from memory (600 KB total for 50,000 dinos regardless of `N`),
/// tested branchlessly against all `N` players in registers, and compacted into `out_indices`
/// without any data-dependent branches in the hot loop.
///
/// # Safety
/// Caller must ensure the CPU supports `avx2` and `fma`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[inline(never)]
pub unsafe fn relevancy_sweep_any_avx2(
    dino_x: &[f32],
    dino_y: &[f32],
    dino_z: &[f32],
    player_x: &[f32],
    player_y: &[f32],
    player_z: &[f32],
    player_r2: &[f32],
    out_indices: &mut [u32],
) -> usize {
    use std::arch::x86_64::*;

    let num_dinos = dino_x.len();
    assert_eq!(dino_y.len(), num_dinos);
    assert_eq!(dino_z.len(), num_dinos);
    let num_players = player_x.len();
    assert_eq!(player_y.len(), num_players);
    assert_eq!(player_z.len(), num_players);
    assert_eq!(player_r2.len(), num_players);

    if num_dinos == 0 || num_players == 0 {
        return 0;
    }

    let pdx = dino_x.as_ptr();
    let pdy = dino_y.as_ptr();
    let pdz = dino_z.as_ptr();
    let ppx = player_x.as_ptr();
    let ppy = player_y.as_ptr();
    let ppz = player_z.as_ptr();
    let ppr2 = player_r2.as_ptr();
    let out_ptr = out_indices.as_mut_ptr();
    let out_cap = out_indices.len();

    let aligned = is_aligned_32(pdx) && is_aligned_32(pdy) && is_aligned_32(pdz);
    let lane_offsets = _mm256_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7);

    let mut written = 0usize;
    let mut total_hits = 0usize;
    let full_blocks16 = num_dinos / 16;

    // Helper: branchless 8-wide compaction via `vpermd` + LUT.
    #[target_feature(enable = "avx2,fma")]
    #[inline]
    unsafe fn emit_mask8(
        base_idx: usize,
        mask: usize,
        lane_offsets: __m256i,
        out_ptr: *mut u32,
        out_cap: usize,
        written: &mut usize,
        total_hits: &mut usize,
    ) {
        let pop = mask.count_ones() as usize;
        *total_hits += pop;
        if *written + 8 <= out_cap {
            let perm = _mm256_load_si256(COMPACT_LUT.0[mask].as_ptr() as *const __m256i);
            let idxs = _mm256_add_epi32(_mm256_set1_epi32(base_idx as i32), lane_offsets);
            let packed = _mm256_permutevar8x32_epi32(idxs, perm);
            _mm256_storeu_si256(out_ptr.add(*written) as *mut __m256i, packed);
            *written += pop;
        } else if pop > 0 && *written < out_cap {
            let perm = _mm256_load_si256(COMPACT_LUT.0[mask].as_ptr() as *const __m256i);
            let idxs = _mm256_add_epi32(_mm256_set1_epi32(base_idx as i32), lane_offsets);
            let packed = _mm256_permutevar8x32_epi32(idxs, perm);
            let mut tmp = [0u32; 8];
            _mm256_storeu_si256(tmp.as_mut_ptr() as *mut __m256i, packed);
            let copy_n = pop.min(out_cap - *written);
            std::ptr::copy_nonoverlapping(tmp.as_ptr(), out_ptr.add(*written), copy_n);
            *written += copy_n;
        }
    }

    // 2x8 dino register blocking: hold 16 dinos in 6 YMM regs (`dx0..dz1`) + 2 masks (`any0, any1`)
    // and amortize every player broadcast `(px, py, pz, r2)` across 16 pairs (cuts broadcast loads 2x
    // and doubles FMA/add ILP across the 2 independent 8-dino streams!).
    for blk in 0..full_blocks16 {
        let i0 = blk * 16;
        let i1 = i0 + 8;
        let (dx0, dy0, dz0, dx1, dy1, dz1) = if aligned {
            (
                _mm256_load_ps(pdx.add(i0)),
                _mm256_load_ps(pdy.add(i0)),
                _mm256_load_ps(pdz.add(i0)),
                _mm256_load_ps(pdx.add(i1)),
                _mm256_load_ps(pdy.add(i1)),
                _mm256_load_ps(pdz.add(i1)),
            )
        } else {
            (
                _mm256_loadu_ps(pdx.add(i0)),
                _mm256_loadu_ps(pdy.add(i0)),
                _mm256_loadu_ps(pdz.add(i0)),
                _mm256_loadu_ps(pdx.add(i1)),
                _mm256_loadu_ps(pdy.add(i1)),
                _mm256_loadu_ps(pdz.add(i1)),
            )
        };

        let mut any0 = _mm256_setzero_ps();
        let mut any1 = _mm256_setzero_ps();

        for p in 0..num_players {
            let vpx = _mm256_set1_ps(*ppx.add(p));
            let vpy = _mm256_set1_ps(*ppy.add(p));
            let vpz = _mm256_set1_ps(*ppz.add(p));
            let vr2 = _mm256_set1_ps(*ppr2.add(p));

            let vx0 = _mm256_sub_ps(dx0, vpx);
            let vy0 = _mm256_sub_ps(dy0, vpy);
            let vz0 = _mm256_sub_ps(dz0, vpz);
            let vx1 = _mm256_sub_ps(dx1, vpx);
            let vy1 = _mm256_sub_ps(dy1, vpy);
            let vz1 = _mm256_sub_ps(dz1, vpz);

            let d2_0 = _mm256_fmadd_ps(vx0, vx0, _mm256_fmadd_ps(vy0, vy0, _mm256_mul_ps(vz0, vz0)));
            let d2_1 = _mm256_fmadd_ps(vx1, vx1, _mm256_fmadd_ps(vy1, vy1, _mm256_mul_ps(vz1, vz1)));

            any0 = _mm256_or_ps(any0, _mm256_cmp_ps(d2_0, vr2, _CMP_LE_OQ));
            any1 = _mm256_or_ps(any1, _mm256_cmp_ps(d2_1, vr2, _CMP_LE_OQ));
        }

        let m0 = (_mm256_movemask_ps(any0) as u32) as usize;
        let m1 = (_mm256_movemask_ps(any1) as u32) as usize;
        emit_mask8(i0, m0, lane_offsets, out_ptr, out_cap, &mut written, &mut total_hits);
        emit_mask8(i1, m1, lane_offsets, out_ptr, out_cap, &mut written, &mut total_hits);
    }

    // Optional single 8-dino remainder block.
    let mut rem_start = full_blocks16 * 16;
    if rem_start + 8 <= num_dinos {
        let i = rem_start;
        let (dx, dy, dz) = if aligned {
            (
                _mm256_load_ps(pdx.add(i)),
                _mm256_load_ps(pdy.add(i)),
                _mm256_load_ps(pdz.add(i)),
            )
        } else {
            (
                _mm256_loadu_ps(pdx.add(i)),
                _mm256_loadu_ps(pdy.add(i)),
                _mm256_loadu_ps(pdz.add(i)),
            )
        };
        let mut any_mask = _mm256_setzero_ps();
        for p in 0..num_players {
            let vx = _mm256_sub_ps(dx, _mm256_set1_ps(*ppx.add(p)));
            let vy = _mm256_sub_ps(dy, _mm256_set1_ps(*ppy.add(p)));
            let vz = _mm256_sub_ps(dz, _mm256_set1_ps(*ppz.add(p)));
            let d2 = _mm256_fmadd_ps(vx, vx, _mm256_fmadd_ps(vy, vy, _mm256_mul_ps(vz, vz)));
            any_mask = _mm256_or_ps(any_mask, _mm256_cmp_ps(d2, _mm256_set1_ps(*ppr2.add(p)), _CMP_LE_OQ));
        }
        let mask = (_mm256_movemask_ps(any_mask) as u32) as usize;
        emit_mask8(i, mask, lane_offsets, out_ptr, out_cap, &mut written, &mut total_hits);
        rem_start += 8;
    }

    // Scalar tail for final `num_dinos % 8` dinos.
    for i in rem_start..num_dinos {
        let dx = dino_x[i];
        let dy = dino_y[i];
        let dz = dino_z[i];
        let mut active = false;
        for p in 0..num_players {
            let vx = dx - player_x[p];
            let vy = dy - player_y[p];
            let vz = dz - player_z[p];
            let d2 = vx * vx + vy * vy + vz * vz;
            if d2 <= player_r2[p] {
                active = true;
                break;
            }
        }
        if active {
            if written < out_cap {
                out_indices[written] = i as u32;
                written += 1;
            }
            total_hits += 1;
        }
    }

    total_hits
}

/// Runtime-dispatched union relevancy sweep (AVX2+FMA with safe scalar fallback).
#[inline]
pub fn relevancy_sweep_any(
    dino_x: &[f32],
    dino_y: &[f32],
    dino_z: &[f32],
    player_x: &[f32],
    player_y: &[f32],
    player_z: &[f32],
    player_r2: &[f32],
    out_indices: &mut [u32],
) -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        if has_avx2_fma() {
            // SAFETY: `has_avx2_fma()` verified CPU support.
            return unsafe {
                relevancy_sweep_any_avx2(
                    dino_x,
                    dino_y,
                    dino_z,
                    player_x,
                    player_y,
                    player_z,
                    player_r2,
                    out_indices,
                )
            };
        }
    }
    relevancy_sweep_any_scalar(
        dino_x,
        dino_y,
        dino_z,
        player_x,
        player_y,
        player_z,
        player_r2,
        out_indices,
    )
}

/// Scalar single-player relevancy sweep: writes all dino indices `i` within `r2` of `(px, py, pz)`.
#[inline(never)]
pub fn relevancy_sweep_single_scalar(
    dino_x: &[f32],
    dino_y: &[f32],
    dino_z: &[f32],
    px: f32,
    py: f32,
    pz: f32,
    r2: f32,
    out_indices: &mut [u32],
) -> usize {
    let n = dino_x.len();
    assert_eq!(dino_y.len(), n);
    assert_eq!(dino_z.len(), n);
    let out_cap = out_indices.len();
    let mut written = 0usize;
    let mut hits = 0usize;
    for i in 0..n {
        let vx = dino_x[i] - px;
        let vy = dino_y[i] - py;
        let vz = dino_z[i] - pz;
        let d2 = vx * vx + vy * vy + vz * vz;
        if d2 <= r2 {
            if written < out_cap {
                out_indices[written] = i as u32;
                written += 1;
            }
            hits += 1;
        }
    }
    hits
}

/// Explicit AVX2+FMA single-player relevancy sweep with branchless `vpermd` compaction.
///
/// # Safety
/// Caller must ensure the CPU supports `avx2` and `fma`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[inline(never)]
pub unsafe fn relevancy_sweep_single_avx2(
    dino_x: &[f32],
    dino_y: &[f32],
    dino_z: &[f32],
    px: f32,
    py: f32,
    pz: f32,
    r2: f32,
    out_indices: &mut [u32],
) -> usize {
    use std::arch::x86_64::*;

    let n = dino_x.len();
    assert_eq!(dino_y.len(), n);
    assert_eq!(dino_z.len(), n);

    let vpx = _mm256_set1_ps(px);
    let vpy = _mm256_set1_ps(py);
    let vpz = _mm256_set1_ps(pz);
    let vr2 = _mm256_set1_ps(r2);
    let lane_offsets = _mm256_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7);

    let pdx = dino_x.as_ptr();
    let pdy = dino_y.as_ptr();
    let pdz = dino_z.as_ptr();
    let out_ptr = out_indices.as_mut_ptr();
    let out_cap = out_indices.len();
    let aligned = is_aligned_32(pdx) && is_aligned_32(pdy) && is_aligned_32(pdz);

    let full_blocks = n / 8;
    let mut written = 0usize;
    let mut hits = 0usize;

    for blk in 0..full_blocks {
        let i = blk * 8;
        let (dx, dy, dz) = if aligned {
            (
                _mm256_load_ps(pdx.add(i)),
                _mm256_load_ps(pdy.add(i)),
                _mm256_load_ps(pdz.add(i)),
            )
        } else {
            (
                _mm256_loadu_ps(pdx.add(i)),
                _mm256_loadu_ps(pdy.add(i)),
                _mm256_loadu_ps(pdz.add(i)),
            )
        };

        let vx = _mm256_sub_ps(dx, vpx);
        let vy = _mm256_sub_ps(dy, vpy);
        let vz = _mm256_sub_ps(dz, vpz);
        let d2 = _mm256_fmadd_ps(vx, vx, _mm256_fmadd_ps(vy, vy, _mm256_mul_ps(vz, vz)));
        let cmp = _mm256_cmp_ps(d2, vr2, _CMP_LE_OQ);
        let mask = (_mm256_movemask_ps(cmp) as u32) as usize;
        let pop = mask.count_ones() as usize;
        hits += pop;

        if written + 8 <= out_cap {
            let perm = _mm256_load_si256(COMPACT_LUT.0[mask].as_ptr() as *const __m256i);
            let idxs = _mm256_add_epi32(_mm256_set1_epi32(i as i32), lane_offsets);
            let packed = _mm256_permutevar8x32_epi32(idxs, perm);
            _mm256_storeu_si256(out_ptr.add(written) as *mut __m256i, packed);
            written += pop;
        } else if pop > 0 && written < out_cap {
            let perm = _mm256_load_si256(COMPACT_LUT.0[mask].as_ptr() as *const __m256i);
            let idxs = _mm256_add_epi32(_mm256_set1_epi32(i as i32), lane_offsets);
            let packed = _mm256_permutevar8x32_epi32(idxs, perm);
            let mut tmp = [0u32; 8];
            _mm256_storeu_si256(tmp.as_mut_ptr() as *mut __m256i, packed);
            let copy_n = pop.min(out_cap - written);
            std::ptr::copy_nonoverlapping(tmp.as_ptr(), out_ptr.add(written), copy_n);
            written += copy_n;
        }
    }

    for i in (full_blocks * 8)..n {
        let vx = dino_x[i] - px;
        let vy = dino_y[i] - py;
        let vz = dino_z[i] - pz;
        let d2 = vx * vx + vy * vy + vz * vz;
        if d2 <= r2 {
            if written < out_cap {
                out_indices[written] = i as u32;
                written += 1;
            }
            hits += 1;
        }
    }

    hits
}

/// Per-player relevancy matrix sweep: populates packed per-player active dino lists into
/// `out_indices`, recording each player's `(offset, count)` in `out_offsets` / `out_counts`.
/// Returns total written pairs across all players.
pub fn relevancy_sweep_per_player(
    dino_x: &[f32],
    dino_y: &[f32],
    dino_z: &[f32],
    player_x: &[f32],
    player_y: &[f32],
    player_z: &[f32],
    player_r2: &[f32],
    out_indices: &mut [u32],
    out_offsets: &mut [u32],
    out_counts: &mut [u32],
) -> usize {
    let num_players = player_x.len();
    assert_eq!(player_y.len(), num_players);
    assert_eq!(player_z.len(), num_players);
    assert_eq!(player_r2.len(), num_players);
    assert!(out_offsets.len() >= num_players);
    assert!(out_counts.len() >= num_players);

    let use_avx2 = has_avx2_fma();
    let mut cursor = 0usize;

    for p in 0..num_players {
        out_offsets[p] = cursor as u32;
        let rem_slice = if cursor < out_indices.len() {
            &mut out_indices[cursor..]
        } else {
            &mut []
        };
        let found = if use_avx2 {
            #[cfg(target_arch = "x86_64")]
            {
                // SAFETY: `use_avx2` checked `has_avx2_fma()`.
                unsafe {
                    relevancy_sweep_single_avx2(
                        dino_x,
                        dino_y,
                        dino_z,
                        player_x[p],
                        player_y[p],
                        player_z[p],
                        player_r2[p],
                        rem_slice,
                    )
                }
            }
            #[cfg(not(target_arch = "x86_64"))]
            {
                relevancy_sweep_single_scalar(
                    dino_x,
                    dino_y,
                    dino_z,
                    player_x[p],
                    player_y[p],
                    player_z[p],
                    player_r2[p],
                    rem_slice,
                )
            }
        } else {
            relevancy_sweep_single_scalar(
                dino_x,
                dino_y,
                dino_z,
                player_x[p],
                player_y[p],
                player_z[p],
                player_r2[p],
                rem_slice,
            )
        };
        let written = found.min(rem_slice.len());
        out_counts[p] = written as u32;
        cursor += written;
    }

    cursor
}

/// C-ABI union relevancy sweep: tests `num_dinos` against `num_players` and writes compact
/// active dino `u32` indices into `out_indices` (up to `out_cap`). Returns total active dinos.
///
/// # Safety
/// All non-zero-length input/output pointers must be valid for their declared lengths.
#[no_mangle]
pub unsafe extern "C" fn ark_simd_relevancy_sweep_any(
    dino_x: *const f32,
    dino_y: *const f32,
    dino_z: *const f32,
    num_dinos: usize,
    player_x: *const f32,
    player_y: *const f32,
    player_z: *const f32,
    player_r2: *const f32,
    num_players: usize,
    out_indices: *mut u32,
    out_cap: usize,
) -> usize {
    if num_dinos == 0
        || num_players == 0
        || dino_x.is_null()
        || dino_y.is_null()
        || dino_z.is_null()
        || player_x.is_null()
        || player_y.is_null()
        || player_z.is_null()
        || player_r2.is_null()
    {
        return 0;
    }
    let sdx = std::slice::from_raw_parts(dino_x, num_dinos);
    let sdy = std::slice::from_raw_parts(dino_y, num_dinos);
    let sdz = std::slice::from_raw_parts(dino_z, num_dinos);
    let spx = std::slice::from_raw_parts(player_x, num_players);
    let spy = std::slice::from_raw_parts(player_y, num_players);
    let spz = std::slice::from_raw_parts(player_z, num_players);
    let spr2 = std::slice::from_raw_parts(player_r2, num_players);
    let sout = if out_indices.is_null() || out_cap == 0 {
        &mut []
    } else {
        std::slice::from_raw_parts_mut(out_indices, out_cap)
    };
    relevancy_sweep_any(sdx, sdy, sdz, spx, spy, spz, spr2, sout)
}

/// C-ABI per-player relevancy sweep: writes packed per-player active dino index lists into
/// `out_indices` and records `(offset, count)` per player. Returns total indices written.
///
/// # Safety
/// All pointers must be valid for their declared lengths.
#[no_mangle]
pub unsafe extern "C" fn ark_simd_relevancy_sweep_per_player(
    dino_x: *const f32,
    dino_y: *const f32,
    dino_z: *const f32,
    num_dinos: usize,
    player_x: *const f32,
    player_y: *const f32,
    player_z: *const f32,
    player_r2: *const f32,
    num_players: usize,
    out_indices: *mut u32,
    out_cap: usize,
    out_offsets: *mut u32,
    out_counts: *mut u32,
) -> usize {
    if num_dinos == 0
        || num_players == 0
        || dino_x.is_null()
        || dino_y.is_null()
        || dino_z.is_null()
        || player_x.is_null()
        || player_y.is_null()
        || player_z.is_null()
        || player_r2.is_null()
        || out_offsets.is_null()
        || out_counts.is_null()
    {
        return 0;
    }
    let sdx = std::slice::from_raw_parts(dino_x, num_dinos);
    let sdy = std::slice::from_raw_parts(dino_y, num_dinos);
    let sdz = std::slice::from_raw_parts(dino_z, num_dinos);
    let spx = std::slice::from_raw_parts(player_x, num_players);
    let spy = std::slice::from_raw_parts(player_y, num_players);
    let spz = std::slice::from_raw_parts(player_z, num_players);
    let spr2 = std::slice::from_raw_parts(player_r2, num_players);
    let sout = if out_indices.is_null() || out_cap == 0 {
        &mut []
    } else {
        std::slice::from_raw_parts_mut(out_indices, out_cap)
    };
    let soff = std::slice::from_raw_parts_mut(out_offsets, num_players);
    let scnt = std::slice::from_raw_parts_mut(out_counts, num_players);
    relevancy_sweep_per_player(sdx, sdy, sdz, spx, spy, spz, spr2, sout, soff, scnt)
}
