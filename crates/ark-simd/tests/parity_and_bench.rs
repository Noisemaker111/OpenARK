//! Differential parity tests (Scalar == AVX2+FMA), adversarial edge-case verification,
//! C-ABI safety tests, and release-mode benchmark validation for all 4 `ark-simd` kernels.

use std::hint::black_box;
use std::ptr;
use std::time::Instant;

use ark_simd::aligned::{ark_simd_has_avx2_fma, has_avx2_fma, is_aligned_32, AlignedBuf};
use ark_simd::bones::{
    ark_simd_bones_mul_mat3x4_soa, bones_eval_hierarchy_soa, bones_eval_hierarchy_soa_scalar,
    bones_mul_mat3x4_soa, bones_mul_mat3x4_soa_scalar, BoneMatricesSoa, SoaMat3x4MutPtrs,
    SoaMat3x4Ptrs,
};
use ark_simd::frustum::{
    ark_simd_frustum_cull_soa, frustum_cull_aabb_soa, frustum_cull_soa, frustum_cull_soa_scalar,
    mask_word_count, AabbSoa, FrustumPlanes6,
};
use ark_simd::ray_aabb::{
    ark_simd_ray_vs_aabb8, ark_simd_ray_vs_aabb8_batch, ark_simd_ray_vs_aabb8_hits, ray_vs_aabb8,
    ray_vs_aabb8_batch, ray_vs_aabb8_batch_scalar, ray_vs_aabb8_hits, ray_vs_aabb8_scalar,
    ray_vs_aabb_scalar_one, Aabb8Soa, Ray,
};
use ark_simd::relevancy::{
    ark_simd_relevancy_sweep_any, ark_simd_relevancy_sweep_per_player, relevancy_sweep_any,
    relevancy_sweep_any_scalar, relevancy_sweep_per_player, relevancy_sweep_single_scalar,
    PositionsSoa,
};

#[cfg(target_arch = "x86_64")]
use ark_simd::bones::bones_mul_mat3x4_soa_avx2;
#[cfg(target_arch = "x86_64")]
use ark_simd::frustum::frustum_cull_soa_avx2;
#[cfg(target_arch = "x86_64")]
use ark_simd::ray_aabb::{ray_vs_aabb8_avx2, ray_vs_aabb8_batch_avx2, ray_vs_aabb8_hits_avx2};
#[cfg(target_arch = "x86_64")]
use ark_simd::relevancy::relevancy_sweep_any_avx2;

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_f32(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) * (1.0 / ((1u32 << 24) as f32))
    }

    fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.next_f32()
    }
}

// ===========================================================================
// 0. Alignment, CPUID dispatch, and C-ABI null/zero safety
// ===========================================================================

#[test]
fn test_alignment_and_cpuid_probe() {
    assert_eq!(has_avx2_fma(), ark_simd_has_avx2_fma() == 1);
    for &len in &[0usize, 1, 7, 8, 9, 31, 32, 63, 64, 65, 1000] {
        let buf = AlignedBuf::<f32>::zeroed(len);
        assert_eq!(buf.len(), len);
        assert!(buf.is_aligned_32());
        if len > 0 {
            assert!(is_aligned_32(buf.as_ptr()));
        }
    }
}

#[test]
fn test_c_abi_null_and_empty_safety() {
    unsafe {
        assert_eq!(
            ark_simd_frustum_cull_soa(
                ptr::null(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                100,
                ptr::null_mut(),
            ),
            0
        );
        assert_eq!(
            ark_simd_relevancy_sweep_any(
                ptr::null(),
                ptr::null(),
                ptr::null(),
                10,
                ptr::null(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                1,
                ptr::null_mut(),
                0,
            ),
            0
        );
        assert_eq!(
            ark_simd_relevancy_sweep_per_player(
                ptr::null(),
                ptr::null(),
                ptr::null(),
                10,
                ptr::null(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                1,
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                ptr::null_mut(),
            ),
            0
        );
        ark_simd_bones_mul_mat3x4_soa(ptr::null(), ptr::null(), ptr::null(), 10);
        assert_eq!(ark_simd_ray_vs_aabb8(ptr::null(), ptr::null()), 0);
        assert_eq!(
            ark_simd_ray_vs_aabb8_hits(ptr::null(), ptr::null(), ptr::null_mut()),
            0
        );
        assert_eq!(
            ark_simd_ray_vs_aabb8_batch(ptr::null(), ptr::null(), 10, ptr::null_mut()),
            0
        );
    }
}

// ===========================================================================
// 1. Frustum Culler Parity & Edge Cases
// ===========================================================================

#[test]
fn test_frustum_cull_exact_geometry_and_nans() {
    // Axis-aligned unit cube frustum: [-10, 10]^3
    let planes = FrustumPlanes6::from_raw_planes([
        [1.0, 0.0, 0.0, 10.0],  // x >= -10
        [-1.0, 0.0, 0.0, 10.0], // x <= 10
        [0.0, 1.0, 0.0, 10.0],  // y >= -10
        [0.0, -1.0, 0.0, 10.0], // y <= 10
        [0.0, 0.0, 1.0, 10.0],  // z >= -10
        [0.0, 0.0, -1.0, 10.0], // z <= 10
    ]);

    let cases: [([f32; 3], [f32; 3], bool); 12] = [
        ([0.0, 0.0, 0.0], [1.0, 1.0, 1.0], true),          // strictly inside
        ([11.0, 0.0, 0.0], [1.0, 1.0, 1.0], true),         // exact touch on +X boundary
        ([11.5, 0.0, 0.0], [1.0, 1.0, 1.0], false),        // outside +X
        ([-11.0, 0.0, 0.0], [1.0, 1.0, 1.0], true),        // exact touch on -X
        ([-11.5, 0.0, 0.0], [1.0, 1.0, 1.0], false),       // outside -X
        ([0.0, 0.0, 0.0], [100.0, 100.0, 100.0], true),    // encloses frustum
        ([10.0, 10.0, 10.0], [0.0, 0.0, 0.0], true),       // point on corner
        ([10.001, 10.0, 10.0], [0.0, 0.0, 0.0], false),    // point just outside
        ([f32::NAN, 0.0, 0.0], [1.0, 1.0, 1.0], false),    // NaN center
        ([0.0, 0.0, 0.0], [f32::NAN, 1.0, 1.0], false),    // NaN extent
        ([0.0, -12.0, 0.0], [1.0, 2.0, 1.0], true),        // touch -Y
        ([0.0, 0.0, -15.0], [1.0, 1.0, 4.0], false),       // outside -Z
    ];

    let n = cases.len();
    let mut aabbs = AabbSoa::zeroed(n);
    let mut expected_word = 0u64;
    for (i, &(c, e, vis)) in cases.iter().enumerate() {
        aabbs.cx[i] = c[0];
        aabbs.cy[i] = c[1];
        aabbs.cz[i] = c[2];
        aabbs.ex[i] = e[0];
        aabbs.ey[i] = e[1];
        aabbs.ez[i] = e[2];
        if vis {
            expected_word |= 1u64 << i;
        }
    }

    let mut ms = [0xFFFF_FFFF_FFFF_FFFFu64; 1];
    let mut md = [0xFFFF_FFFF_FFFF_FFFFu64; 1];
    let vs = frustum_cull_soa_scalar(
        &planes, &aabbs.cx, &aabbs.cy, &aabbs.cz, &aabbs.ex, &aabbs.ey, &aabbs.ez, &mut ms,
    );
    let vd = frustum_cull_aabb_soa(&planes, &aabbs, &mut md);
    assert_eq!(ms[0], expected_word);
    assert_eq!(md[0], expected_word);
    assert_eq!(vs, expected_word.count_ones() as usize);
    assert_eq!(vd, vs);
}

#[test]
fn test_frustum_cull_parity_3d_cave_space_tails_and_unaligned() {
    let mut rng = Rng::new(0x1111_2222_3333_4444);
    // Perspective-like tilted view-projection matrix (row-major, [0,1] Z)
    let vp: [[f32; 4]; 4] = [
        [1.1, 0.3, -0.2, 1200.0],
        [-0.25, 1.2, 0.15, -800.0],
        [0.05, -0.05, 0.0001, 50.0],
        [0.15, 0.08, 0.98, 2500.0],
    ];
    let planes = FrustumPlanes6::from_view_proj_zo(&vp);

    // 100,000 instances spanning Island, deep Aberration caves, and Genesis Zero-G Space (±400k)
    let n = 100_000usize;
    let mut aabbs = AabbSoa::zeroed(n);
    for i in 0..n {
        let regime = i % 3;
        let span = match regime {
            0 => 50_000.0,  // Island outdoor
            1 => 80_000.0,  // Aberration multi-layer cave
            _ => 400_000.0, // Genesis Zero-G Space
        };
        aabbs.cx[i] = rng.range(-span, span);
        aabbs.cy[i] = rng.range(-span, span);
        aabbs.cz[i] = rng.range(-span, span);
        aabbs.ex[i] = rng.range(5.0, 1500.0);
        aabbs.ey[i] = rng.range(5.0, 1500.0);
        aabbs.ez[i] = rng.range(5.0, 1500.0);
    }

    let words = mask_word_count(n);
    let mut m_scalar = vec![0u64; words];
    let mut m_dispatch = vec![0u64; words];
    let mut m_cabi = vec![0u64; words];

    let vs = frustum_cull_soa_scalar(
        &planes, &aabbs.cx, &aabbs.cy, &aabbs.cz, &aabbs.ex, &aabbs.ey, &aabbs.ez, &mut m_scalar,
    );
    let vd = frustum_cull_aabb_soa(&planes, &aabbs, &mut m_dispatch);
    let vc = unsafe {
        ark_simd_frustum_cull_soa(
            &planes,
            aabbs.cx.as_ptr(),
            aabbs.cy.as_ptr(),
            aabbs.cz.as_ptr(),
            aabbs.ex.as_ptr(),
            aabbs.ey.as_ptr(),
            aabbs.ez.as_ptr(),
            n,
            m_cabi.as_mut_ptr(),
        )
    };
    assert_eq!(vs, vd);
    assert_eq!(vs, vc);
    assert_eq!(m_scalar, m_dispatch);
    assert_eq!(m_scalar, m_cabi);

    // Tail lengths & unaligned slice offsets (1..=3 elements shifted)
    for &len in &[0usize, 1, 2, 7, 8, 9, 15, 16, 17, 63, 64, 65, 127, 128, 129, 333] {
        for &off in &[0usize, 1, 3] {
            let w = mask_word_count(len);
            let mut ms = vec![0xAAAA_AAAA_AAAA_AAAAu64; w];
            let mut md = vec![0x5555_5555_5555_5555u64; w];
            let vs = frustum_cull_soa_scalar(
                &planes,
                &aabbs.cx[off..off + len],
                &aabbs.cy[off..off + len],
                &aabbs.cz[off..off + len],
                &aabbs.ex[off..off + len],
                &aabbs.ey[off..off + len],
                &aabbs.ez[off..off + len],
                &mut ms,
            );
            let vd = frustum_cull_soa(
                &planes,
                &aabbs.cx[off..off + len],
                &aabbs.cy[off..off + len],
                &aabbs.cz[off..off + len],
                &aabbs.ex[off..off + len],
                &aabbs.ey[off..off + len],
                &aabbs.ez[off..off + len],
                &mut md,
            );
            assert_eq!(vs, vd, "len={len} off={off}");
            assert_eq!(ms, md, "len={len} off={off}");
        }
    }
}

// ===========================================================================
// 2. Relevancy Matrix Sweep Parity & Edge Cases
// ===========================================================================

#[test]
fn test_relevancy_sweep_edges_and_capacity_guard() {
    // Exact 3-4-5 right triangle boundary + NaN + negative radius + coincidence
    let dx = [3.0f32, 3.0, 0.0, f32::NAN, 100.0, -400_000.0, 10.0, 5.0, 0.0];
    let dy = [4.0, 4.01, 0.0, 0.0, 100.0, -400_000.0, 0.0, 0.0, 0.0];
    let dz = [0.0, 0.0, 0.0, 0.0, 100.0, -400_000.0, 0.0, 0.0, 0.0];
    let px = [0.0f32, -400_000.0, f32::NAN];
    let py = [0.0, -400_000.0, 0.0];
    let pz = [0.0, -400_000.0, 0.0];
    let pr2 = [25.0, 0.0, 1e12];

    // Expected hits: 0 (d2=25==25), 2 (d2=0<=25), 5 (exact match at -400k, d2=0<=0), 7 (d2=25==25), 8 (d2=0<=25)
    let expected = [0u32, 2, 5, 7, 8];
    let mut out_s = vec![0xDEAD_BEEFu32; 16];
    let mut out_d = vec![0xDEAD_BEEFu32; 16];
    let hs = relevancy_sweep_any_scalar(&dx, &dy, &dz, &px, &py, &pz, &pr2, &mut out_s);
    let hd = relevancy_sweep_any(&dx, &dy, &dz, &px, &py, &pz, &pr2, &mut out_d);
    assert_eq!(hs, expected.len());
    assert_eq!(hd, expected.len());
    assert_eq!(&out_s[..hs], &expected);
    assert_eq!(&out_d[..hd], &expected);

    // Truncated output buffer with canary sentinel after capacity
    for cap in 0..=6 {
        let mut buf_s = vec![0xCAFE_BABEu32; cap + 4];
        let mut buf_d = vec![0xCAFE_BABEu32; cap + 4];
        let hs = relevancy_sweep_any_scalar(&dx, &dy, &dz, &px, &py, &pz, &pr2, &mut buf_s[..cap]);
        let hd = relevancy_sweep_any(&dx, &dy, &dz, &px, &py, &pz, &pr2, &mut buf_d[..cap]);
        assert_eq!(hs, expected.len());
        assert_eq!(hd, expected.len());
        let written = expected.len().min(cap);
        assert_eq!(&buf_s[..written], &expected[..written]);
        assert_eq!(&buf_d[..written], &expected[..written]);
        // Canary bytes untouched
        assert!(buf_d[cap..].iter().all(|&v| v == 0xCAFE_BABE));
    }
}

#[test]
fn test_relevancy_sweep_50k_parity_and_per_player() {
    let mut rng = Rng::new(0x5555_6666_7777_8888);
    let n_dinos = 50_005usize; // intentionally non-multiple of 8!
    let mut dinos = PositionsSoa::zeroed(n_dinos);
    for i in 0..n_dinos {
        dinos.x[i] = rng.range(-400_000.0, 400_000.0);
        dinos.y[i] = rng.range(-400_000.0, 400_000.0);
        dinos.z[i] = rng.range(-80_000.0, 80_000.0);
    }

    for &n_players in &[1usize, 3, 4, 5, 7, 16, 64] {
        let mut px = AlignedBuf::<f32>::zeroed(n_players);
        let mut py = AlignedBuf::<f32>::zeroed(n_players);
        let mut pz = AlignedBuf::<f32>::zeroed(n_players);
        let mut pr2 = AlignedBuf::<f32>::zeroed(n_players);
        for p in 0..n_players {
            px[p] = rng.range(-350_000.0, 350_000.0);
            py[p] = rng.range(-350_000.0, 350_000.0);
            pz[p] = rng.range(-60_000.0, 60_000.0);
            let r = rng.range(10_000.0, 45_000.0);
            pr2[p] = r * r;
        }
        let mut out_s = vec![0u32; n_dinos + 8];
        let mut out_d = vec![0u32; n_dinos + 8];
        let mut out_c = vec![0u32; n_dinos + 8];
        let hs = relevancy_sweep_any_scalar(
            &dinos.x, &dinos.y, &dinos.z, &px, &py, &pz, &pr2, &mut out_s,
        );
        let hd = relevancy_sweep_any(
            &dinos.x, &dinos.y, &dinos.z, &px, &py, &pz, &pr2, &mut out_d,
        );
        let hc = unsafe {
            ark_simd_relevancy_sweep_any(
                dinos.x.as_ptr(),
                dinos.y.as_ptr(),
                dinos.z.as_ptr(),
                n_dinos,
                px.as_ptr(),
                py.as_ptr(),
                pz.as_ptr(),
                pr2.as_ptr(),
                n_players,
                out_c.as_mut_ptr(),
                out_c.len(),
            )
        };
        assert_eq!(hs, hd, "n_players={n_players}");
        assert_eq!(hs, hc, "n_players={n_players}");
        assert_eq!(&out_s[..hs], &out_d[..hd], "n_players={n_players}");
        assert_eq!(&out_s[..hs], &out_c[..hc], "n_players={n_players}");
    }

    // Per-player matrix sweep parity (1,005 dinos x 7 players)
    let sub = 1_005usize;
    let np = 7usize;
    let px: Vec<f32> = (0..np).map(|_| rng.range(-300_000.0, 300_000.0)).collect();
    let py: Vec<f32> = (0..np).map(|_| rng.range(-300_000.0, 300_000.0)).collect();
    let pz: Vec<f32> = (0..np).map(|_| rng.range(-50_000.0, 50_000.0)).collect();
    let pr2: Vec<f32> = (0..np).map(|_| 120_000.0f32 * 120_000.0).collect();

    let mut out_pp = vec![0u32; sub * np];
    let mut off_pp = vec![0u32; np];
    let mut cnt_pp = vec![0u32; np];
    let total_pp = relevancy_sweep_per_player(
        &dinos.x[..sub],
        &dinos.y[..sub],
        &dinos.z[..sub],
        &px,
        &py,
        &pz,
        &pr2,
        &mut out_pp,
        &mut off_pp,
        &mut cnt_pp,
    );

    let mut out_c = vec![0u32; sub * np];
    let mut off_c = vec![0u32; np];
    let mut cnt_c = vec![0u32; np];
    let total_c = unsafe {
        ark_simd_relevancy_sweep_per_player(
            dinos.x.as_ptr(),
            dinos.y.as_ptr(),
            dinos.z.as_ptr(),
            sub,
            px.as_ptr(),
            py.as_ptr(),
            pz.as_ptr(),
            pr2.as_ptr(),
            np,
            out_c.as_mut_ptr(),
            out_c.len(),
            off_c.as_mut_ptr(),
            cnt_c.as_mut_ptr(),
        )
    };
    assert_eq!(total_pp, total_c);
    assert_eq!(off_pp, off_c);
    assert_eq!(cnt_pp, cnt_c);
    assert_eq!(&out_pp[..total_pp], &out_c[..total_c]);

    for p in 0..np {
        let mut ref_buf = vec![0u32; sub];
        let rcnt = relevancy_sweep_single_scalar(
            &dinos.x[..sub],
            &dinos.y[..sub],
            &dinos.z[..sub],
            px[p],
            py[p],
            pz[p],
            pr2[p],
            &mut ref_buf,
        );
        let o = off_pp[p] as usize;
        let c = cnt_pp[p] as usize;
        assert_eq!(c, rcnt);
        assert_eq!(&out_pp[o..o + c], &ref_buf[..rcnt]);
    }
}

// ===========================================================================
// 3. 8-Wide SoA 3×4 Affine Bone-Matrix Multiply Parity
// ===========================================================================

#[test]
fn test_bones_mat3x4_algebra_and_60k_parity() {
    // 1) Exact known transform: 90-deg Z rotation + translation (10, 20, 30) composed with local (1, 2, 3)
    let mut p = BoneMatricesSoa::identity(11); // non-multiple of 8
    let mut l = BoneMatricesSoa::identity(11);
    for i in 0..11 {
        p.set(
            i,
            [
                [0.0, -1.0, 0.0, 10.0],
                [1.0, 0.0, 0.0, 20.0],
                [0.0, 0.0, 1.0, 30.0],
            ],
        );
        l.set(
            i,
            [
                [2.0, 0.0, 0.0, 1.0],
                [0.0, 2.0, 0.0, 2.0],
                [0.0, 0.0, 2.0, 3.0],
            ],
        );
    }
    let mut ws = BoneMatricesSoa::zeroed(11);
    let mut wd = BoneMatricesSoa::zeroed(11);
    bones_mul_mat3x4_soa_scalar(&p, &l, &mut ws);
    bones_mul_mat3x4_soa(&p, &l, &mut wd);
    for i in 0..11 {
        let m = wd.get(i);
        // Expected: rotZ(90) * scale(2) + rotZ(90)*(1,2,3) + (10,20,30) = (-2+10, 1+20, 3+30) = (8, 21, 33)
        assert_eq!(m[0], [0.0, -2.0, 0.0, 8.0]);
        assert_eq!(m[1], [2.0, 0.0, 0.0, 21.0]);
        assert_eq!(m[2], [0.0, 0.0, 2.0, 33.0]);
    }
    assert_eq!(ws.max_abs_diff(&wd), 0.0);

    // 2) 60,000 random bones differential parity (max_abs_err < 1e-5) + C-ABI + unaligned offset
    let mut rng = Rng::new(0x9999_AAAA_BBBB_CCCC);
    let n = 60_003usize; // 60k + 3 tail
    let mut parent = BoneMatricesSoa::zeroed(n);
    let mut local = BoneMatricesSoa::zeroed(n);
    for ch in 0..12 {
        let scale = if ch % 4 == 3 { 10.0 } else { 1.0 };
        for i in 0..n {
            parent.m[ch][i] = rng.range(-scale, scale);
            local.m[ch][i] = rng.range(-scale, scale);
        }
    }
    let mut w_s = BoneMatricesSoa::zeroed(n);
    let mut w_d = BoneMatricesSoa::zeroed(n);
    let mut w_c = BoneMatricesSoa::zeroed(n);
    bones_mul_mat3x4_soa_scalar(&parent, &local, &mut w_s);
    bones_mul_mat3x4_soa(&parent, &local, &mut w_d);
    let pp = parent.as_const_ptrs();
    let lp = local.as_const_ptrs();
    let wp = w_c.as_mut_ptrs();
    unsafe {
        ark_simd_bones_mul_mat3x4_soa(&pp, &lp, &wp, n);
    }
    let err_d = w_s.max_abs_diff(&w_d);
    let err_c = w_s.max_abs_diff(&w_c);
    assert!(err_d < 1e-5, "bones dispatch max_abs_err = {err_d}");
    assert!(err_c < 1e-5, "bones C-ABI max_abs_err = {err_c}");

    // Unaligned offset (+1 f32) C-ABI check
    let mut w_u = BoneMatricesSoa::zeroed(n);
    let pp_u = SoaMat3x4Ptrs {
        m: std::array::from_fn(|k| unsafe { parent.m[k].as_ptr().add(1) }),
    };
    let lp_u = SoaMat3x4Ptrs {
        m: std::array::from_fn(|k| unsafe { local.m[k].as_ptr().add(1) }),
    };
    let wp_u = SoaMat3x4MutPtrs {
        m: std::array::from_fn(|k| unsafe { w_u.m[k].as_mut_ptr().add(1) }),
    };
    unsafe {
        ark_simd_bones_mul_mat3x4_soa(&pp_u, &lp_u, &wp_u, n - 1);
    }
    for ch in 0..12 {
        for i in 1..n {
            assert!((w_u.m[ch][i] - w_s.m[ch][i]).abs() < 1e-5);
        }
    }

    // 3) Full 1,000 dinos x 60 bones branching hierarchy parity
    let mut skel = vec![-1i16; 60];
    for b in 1..60 {
        skel[b] = if b <= 8 {
            (b - 1) as i16
        } else if b == 9 {
            8
        } else if b < 17 {
            (b - 1) as i16
        } else if b == 17 {
            0
        } else if b < 29 {
            (b - 1) as i16
        } else {
            ((b - 29) % 8 == 0)
                .then_some(if b < 45 { 0 } else { 8 })
                .unwrap_or((b - 1) as i16)
        };
    }
    let dinos = 1_000usize;
    let total = dinos * 60;
    let mut h_local = BoneMatricesSoa::identity(total);
    for b in 0..60 {
        for d in 0..dinos {
            let slot = b * dinos + d;
            let ang = rng.range(-0.1, 0.1);
            let (s, c) = ang.sin_cos();
            h_local.set(
                slot,
                [
                    [c, -s, 0.0, rng.range(-5.0, 5.0)],
                    [s, c, 0.0, rng.range(-5.0, 5.0)],
                    [0.0, 0.0, 1.0, rng.range(1.0, 10.0)],
                ],
            );
        }
    }
    let mut hw_s = BoneMatricesSoa::zeroed(total);
    let mut hw_d = BoneMatricesSoa::zeroed(total);
    bones_eval_hierarchy_soa_scalar(&skel, &h_local, &mut hw_s, dinos);
    bones_eval_hierarchy_soa(&skel, &h_local, &mut hw_d, dinos);
    let herr = hw_s.max_abs_diff(&hw_d);
    assert!(herr < 1e-4, "60-bone hierarchy accumulated max_abs_err = {herr}");
}

// ===========================================================================
// 4. 8-Wide Ray vs 8-AABB 100% Bit-Exact Edge-Case & Fuzz Parity
// ===========================================================================

#[test]
fn test_ray_aabb8_adversarial_edge_cases_bit_exact() {
    let boxes = Aabb8Soa::from_aabbs(&[
        ([0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),                  // 0: standard box
        ([-10.0, -10.0, -10.0], [-1.0, -1.0, -1.0]),            // 1: negative octant
        ([5.0, 5.0, 5.0], [5.0, 10.0, 10.0]),                   // 2: zero-thickness X plane
        ([10.0, 0.0, 0.0], [0.0, 10.0, 10.0]),                  // 3: inverted X (min > max -> miss!)
        ([f32::NAN, 0.0, 0.0], [10.0, 10.0, 10.0]),             // 4: NaN min_x -> miss!
        ([0.0, 0.0, 0.0], [10.0, f32::NAN, 10.0]),              // 5: NaN max_y -> miss!
        ([0.0, 0.0, f32::NAN], [10.0, 10.0, 10.0]),             // 6: NaN min_z -> miss!
        ([-400_000.0, -400_000.0, -80_000.0], [-399_900.0, -399_900.0, -79_900.0]), // 7: Genesis Space
    ]);

    let adversarial_rays = [
        // Axis-aligned +X/+Y/+Z and -X/-Y/-Z with both +0.0 and -0.0
        Ray::from_dir([-5.0, 5.0, 5.0], [1.0, 0.0, 0.0], 0.0, 100.0),
        Ray::from_dir([-5.0, 5.0, 5.0], [1.0, -0.0, -0.0], 0.0, 100.0),
        Ray::from_dir([15.0, 5.0, 5.0], [-1.0, 0.0, -0.0], 0.0, 100.0),
        // Axis-aligned ray lying EXACTLY on box 0 faces & edges (0.0 * inf = NaN trap!)
        Ray::from_dir([-5.0, 0.0, 0.0], [1.0, 0.0, 0.0], 0.0, 100.0),
        Ray::from_dir([-5.0, 10.0, 10.0], [1.0, -0.0, 0.0], 0.0, 100.0),
        Ray::from_dir([0.0, -5.0, 10.0], [0.0, 1.0, -0.0], 0.0, f32::INFINITY),
        Ray::from_dir([0.0, 0.0, -5.0], [-0.0, 0.0, 1.0], 0.0, f32::INFINITY),
        // Axis-aligned strictly outside with t_max = +inf (must MISS!)
        Ray::from_dir([-5.0, 10.0001, 5.0], [1.0, 0.0, 0.0], 0.0, f32::INFINITY),
        Ray::from_dir([-5.0, -0.0001, 5.0], [1.0, -0.0, 0.0], 0.0, f32::INFINITY),
        // All-zero direction (origin inside box 0 -> hit only boxes containing origin!)
        Ray::from_dir([5.0, 5.0, 5.0], [0.0, 0.0, 0.0], 0.0, 10.0),
        Ray::from_dir([5.0, 5.0, 5.0], [-0.0, -0.0, -0.0], 0.0, 10.0),
        Ray::from_dir([0.0, 0.0, 0.0], [0.0, 0.0, 0.0], 0.0, 0.0),
        // Negative directions across all octants
        Ray::from_dir([20.0, 20.0, 20.0], [-1.0, -1.0, -1.0], 0.0, 100.0),
        Ray::from_dir([20.0, -20.0, 20.0], [-1.0, 1.0, -1.0], 0.0, 100.0),
        Ray::from_dir([0.0, 0.0, 0.0], [-1.0, -1.0, -1.0], 0.0, 20.0),
        // Grazing exact corner & t_max boundary
        Ray::from_dir([-5.0, 5.0, 5.0], [1.0, 0.0, 0.0], 0.0, 5.0),
        Ray::from_dir([-5.0, 5.0, 5.0], [1.0, 0.0, 0.0], 0.0, 4.9999),
        Ray::from_dir([-5.0, 5.0, 5.0], [1.0, 0.0, 0.0], 15.0, 20.0),
        Ray::from_dir([-5.0, 5.0, 5.0], [1.0, 0.0, 0.0], 15.0001, 20.0),
        // Genesis Space large coordinates
        Ray::from_dir([-400_500.0, -399_950.0, -79_950.0], [1.0, 0.0, 0.0], 0.0, 1000.0),
        Ray::from_dir([-399_000.0, -399_000.0, -79_000.0], [-1.0, -1.0, -1.0], 0.0, 2000.0),
        // NaN ray inputs (all must return 0!)
        Ray::from_inv_dir([f32::NAN, 5.0, 5.0], [1.0, 1.0, 1.0], 0.0, 100.0),
        Ray::from_inv_dir([5.0, 5.0, 5.0], [1.0, f32::NAN, 1.0], 0.0, 100.0),
        Ray::from_inv_dir([5.0, 5.0, 5.0], [1.0, 1.0, 1.0], f32::NAN, 100.0),
        Ray::from_inv_dir([5.0, 5.0, 5.0], [1.0, 1.0, 1.0], 0.0, f32::NAN),
        // Invalid t interval (t_max < t_min)
        Ray::from_dir([-5.0, 5.0, 5.0], [1.0, 0.0, 0.0], 10.0, 5.0),
        // inv_dir == 0.0 edge case
        Ray::from_inv_dir([5.0, 5.0, 5.0], [0.0, 1.0, 1.0], 0.0, 100.0),
    ];

    for (idx, ray) in adversarial_rays.iter().enumerate() {
        let ms = ray_vs_aabb8_scalar(ray, &boxes);
        let md = ray_vs_aabb8(ray, &boxes);
        let mc = unsafe { ark_simd_ray_vs_aabb8(ray, &boxes) };
        assert_eq!(ms, md, "ray #{idx} ({ray:?}): scalar={ms:#010b} vs dispatch={md:#010b}");
        assert_eq!(ms, mc, "ray #{idx} ({ray:?}): scalar={ms:#010b} vs C-ABI={mc:#010b}");

        // Lanes 3, 4, 5, 6 (inverted / NaN boxes) MUST NEVER HIT!
        assert_eq!(
            ms & 0b0111_1000,
            0,
            "ray #{idx} falsely hit inverted or NaN lane: {ms:#010b}"
        );

        // Also check batch & hits APIs
        let mut bm_s = [0u8; 1];
        let mut bm_d = [0u8; 1];
        let mut bm_c = [0u8; 1];
        assert_eq!(
            ray_vs_aabb8_batch_scalar(ray, &[boxes], &mut bm_s),
            ray_vs_aabb8_batch(ray, &[boxes], &mut bm_d)
        );
        assert_eq!(
            unsafe { ark_simd_ray_vs_aabb8_batch(ray, &boxes, 1, bm_c.as_mut_ptr()) },
            bm_s[0].count_ones() as usize
        );
        assert_eq!(bm_s, bm_d);
        assert_eq!(bm_s, bm_c);

        let mut te_d = [0.0f32; 8];
        let mut te_c = [0.0f32; 8];
        let mh_d = ray_vs_aabb8_hits(ray, &boxes, &mut te_d);
        let mh_c = unsafe { ark_simd_ray_vs_aabb8_hits(ray, &boxes, &mut te_c) };
        assert_eq!(mh_d, ms);
        assert_eq!(mh_c, ms);
        for lane in 0..8 {
            if (ms & (1 << lane)) != 0 {
                let (h, te_ref) = ray_vs_aabb_scalar_one(
                    ray,
                    boxes.min_x[lane],
                    boxes.max_x[lane],
                    boxes.min_y[lane],
                    boxes.max_y[lane],
                    boxes.min_z[lane],
                    boxes.max_z[lane],
                );
                assert!(h);
                assert_eq!(
                    te_d[lane].to_bits(),
                    te_ref.to_bits(),
                    "ray #{idx} lane {lane} t_enter mismatch: {} vs {}",
                    te_d[lane],
                    te_ref
                );
            }
        }
    }
}

#[test]
fn test_ray_aabb8_200k_random_3d_bit_exact_parity() {
    let mut rng = Rng::new(0xDEAD_BEEF_1337_CAFE);
    let n_packets = 25_000usize; // 200,000 AABB tests across multiple rays
    let mut packets = Vec::with_capacity(n_packets);
    for p in 0..n_packets {
        let span = match p % 3 {
            0 => 5_000.0,
            1 => 80_000.0,
            _ => 400_000.0,
        };
        let mut boxes = [([0.0f32; 3], [0.0f32; 3]); 8];
        for lane in 0..8 {
            let cx = rng.range(-span, span);
            let cy = rng.range(-span, span);
            let cz = rng.range(-span, span);
            let hx = rng.range(10.0, 2000.0);
            let hy = rng.range(10.0, 2000.0);
            let hz = rng.range(10.0, 2000.0);
            boxes[lane] = ([cx - hx, cy - hy, cz - hz], [cx + hx, cy + hy, cz + hz]);
        }
        packets.push(Aabb8Soa::from_aabbs(&boxes));
    }

    let test_rays = [
        Ray::from_dir([-10_000.0, -5_000.0, -2_000.0], [0.7, 0.5, 0.3], 0.0, 1_000_000.0),
        Ray::from_dir([50_000.0, 50_000.0, 50_000.0], [-0.6, -0.7, -0.4], 0.0, 1_000_000.0),
        Ray::from_dir([0.0, 0.0, 0.0], [1.0, 0.0, -0.0], 0.0, 500_000.0),
        Ray::from_dir([1000.0, -2000.0, 3000.0], [-0.0, -1.0, 0.5], 10.0, 500_000.0),
    ];

    let mut ms = vec![0u8; n_packets];
    let mut ma = vec![0u8; n_packets];
    for ray in &test_rays {
        let hs = ray_vs_aabb8_batch_scalar(ray, &packets, &mut ms);
        let ha = ray_vs_aabb8_batch(ray, &packets, &mut ma);
        assert_eq!(hs, ha);
        assert_eq!(ms, ma);
    }

    #[cfg(target_arch = "x86_64")]
    if has_avx2_fma() {
        for i in 0..1024 {
            let m1 = ray_vs_aabb8_scalar(&test_rays[i % test_rays.len()], &packets[i]);
            let m2 = unsafe { ray_vs_aabb8_avx2(&test_rays[i % test_rays.len()], &packets[i]) };
            assert_eq!(m1, m2);
            let mut te = [0.0f32; 8];
            let m3 = unsafe {
                ray_vs_aabb8_hits_avx2(&test_rays[i % test_rays.len()], &packets[i], &mut te)
            };
            assert_eq!(m1, m3);
        }
    }
}

// ===========================================================================
// 5. Release-Mode Benchmark Verification (runs inside `cargo test --release`)
// ===========================================================================

#[test]
fn test_release_benchmark_speedups_and_floor_report() {
    if !has_avx2_fma() {
        eprintln!("Skipping AVX2 benchmark assertions on non-AVX2 host.");
        return;
    }

    #[cfg(target_arch = "x86_64")]
    {
        let mut rng = Rng::new(0xA4C0_51BD_2026_1209);

        // 1. Frustum 100k
        let n_frustum = 100_000usize;
        let mut aabbs = AabbSoa::zeroed(n_frustum);
        for i in 0..n_frustum {
            aabbs.cx[i] = rng.range(-50_000.0, 50_000.0);
            aabbs.cy[i] = rng.range(-50_000.0, 50_000.0);
            aabbs.cz[i] = rng.range(-10_000.0, 10_000.0);
            aabbs.ex[i] = rng.range(10.0, 400.0);
            aabbs.ey[i] = rng.range(10.0, 400.0);
            aabbs.ez[i] = rng.range(10.0, 400.0);
        }
        let planes = FrustumPlanes6::from_planes([
            [0.70710678, 0.70710678, 0.0, 5000.0],
            [0.70710678, -0.70710678, 0.0, 5000.0],
            [0.70710678, 0.0, 0.70710678, 5000.0],
            [0.70710678, 0.0, -0.70710678, 5000.0],
            [1.0, 0.0, 0.0, 100.0],
            [-1.0, 0.0, 0.0, 45_000.0],
        ]);
        let mut ms = AlignedBuf::<u64>::zeroed(mask_word_count(n_frustum));
        let mut ma = AlignedBuf::<u64>::zeroed(mask_word_count(n_frustum));
        let t0 = Instant::now();
        for _ in 0..10 {
            black_box(frustum_cull_soa_scalar(
                &planes, &aabbs.cx, &aabbs.cy, &aabbs.cz, &aabbs.ex, &aabbs.ey, &aabbs.ez, &mut ms,
            ));
        }
        let f_s_us = t0.elapsed().as_secs_f64() * 1e6 / 10.0;
        let t1 = Instant::now();
        for _ in 0..20 {
            black_box(unsafe {
                frustum_cull_soa_avx2(
                    &planes, &aabbs.cx, &aabbs.cy, &aabbs.cz, &aabbs.ex, &aabbs.ey, &aabbs.ez,
                    &mut ma,
                )
            });
        }
        let f_a_us = t1.elapsed().as_secs_f64() * 1e6 / 20.0;
        assert_eq!(&*ms, &*ma);

        // 2. Relevancy 50k x 64
        let n_dinos = 50_000usize;
        let n_players = 64usize;
        let mut dinos = PositionsSoa::zeroed(n_dinos);
        for i in 0..n_dinos {
            dinos.x[i] = rng.range(-200_000.0, 200_000.0);
            dinos.y[i] = rng.range(-200_000.0, 200_000.0);
            dinos.z[i] = rng.range(-15_000.0, 15_000.0);
        }
        let mut px = AlignedBuf::<f32>::zeroed(n_players);
        let mut py = AlignedBuf::<f32>::zeroed(n_players);
        let mut pz = AlignedBuf::<f32>::zeroed(n_players);
        let mut pr2 = AlignedBuf::<f32>::zeroed(n_players);
        for p in 0..n_players {
            px[p] = rng.range(-180_000.0, 180_000.0);
            py[p] = rng.range(-180_000.0, 180_000.0);
            pz[p] = rng.range(-10_000.0, 10_000.0);
            pr2[p] = 15_000.0 * 15_000.0;
        }
        let mut rs = AlignedBuf::<u32>::zeroed(n_dinos + 8);
        let mut ra = AlignedBuf::<u32>::zeroed(n_dinos + 8);
        let t0 = Instant::now();
        let mut hs = 0;
        for _ in 0..3 {
            hs = black_box(relevancy_sweep_any_scalar(
                &dinos.x, &dinos.y, &dinos.z, &px, &py, &pz, &pr2, &mut rs,
            ));
        }
        let r_s_us = t0.elapsed().as_secs_f64() * 1e6 / 3.0;
        let t1 = Instant::now();
        let mut ha = 0;
        for _ in 0..10 {
            ha = black_box(unsafe {
                relevancy_sweep_any_avx2(
                    &dinos.x, &dinos.y, &dinos.z, &px, &py, &pz, &pr2, &mut ra,
                )
            });
        }
        let r_a_us = t1.elapsed().as_secs_f64() * 1e6 / 10.0;
        assert_eq!(hs, ha);
        assert_eq!(&rs[..hs], &ra[..ha]);

        // 3. Bones 60k
        let n_bones = 60_000usize;
        let mut pm = BoneMatricesSoa::zeroed(n_bones);
        let mut lm = BoneMatricesSoa::zeroed(n_bones);
        for ch in 0..12 {
            for i in 0..n_bones {
                pm.m[ch][i] = rng.range(-1.0, 1.0);
                lm.m[ch][i] = rng.range(-1.0, 1.0);
            }
        }
        let mut ws = BoneMatricesSoa::zeroed(n_bones);
        let mut wa = BoneMatricesSoa::zeroed(n_bones);
        let t0 = Instant::now();
        for _ in 0..5 {
            bones_mul_mat3x4_soa_scalar(&pm, &lm, &mut ws);
            black_box(ws.m[0][0]);
        }
        let b_s_us = t0.elapsed().as_secs_f64() * 1e6 / 5.0;
        let t1 = Instant::now();
        for _ in 0..15 {
            unsafe {
                bones_mul_mat3x4_soa_avx2(&pm, &lm, &mut wa);
            }
            black_box(wa.m[0][0]);
        }
        let b_a_us = t1.elapsed().as_secs_f64() * 1e6 / 15.0;
        assert!(ws.max_abs_diff(&wa) < 1e-5);

        // 4. Ray vs 8-AABB (100,000 AABBs)
        let n_pkts = 12_500usize;
        let mut pv = Vec::with_capacity(n_pkts);
        for _ in 0..n_pkts {
            let mut boxes = [([0.0f32; 3], [0.0f32; 3]); 8];
            for lane in 0..8 {
                let cx = rng.range(-5_000.0, 5_000.0);
                let cy = rng.range(-5_000.0, 5_000.0);
                let cz = rng.range(-2_000.0, 2_000.0);
                boxes[lane] = ([cx - 100.0, cy - 100.0, cz - 100.0], [cx + 100.0, cy + 100.0, cz + 100.0]);
            }
            pv.push(Aabb8Soa::from_aabbs(&boxes));
        }
        let pkts = AlignedBuf::from_slice(&pv);
        let ray = Ray::from_dir([-6_000.0, -4_000.0, -500.0], [0.78, 0.59, 0.21], 0.0, 25_000.0);
        let mut rms = AlignedBuf::<u8>::zeroed(n_pkts);
        let mut rma = AlignedBuf::<u8>::zeroed(n_pkts);
        let t0 = Instant::now();
        for _ in 0..10 {
            black_box(ray_vs_aabb8_batch_scalar(&ray, &pkts, &mut rms));
        }
        let ray_s_us = t0.elapsed().as_secs_f64() * 1e6 / 10.0;
        let t1 = Instant::now();
        for _ in 0..25 {
            black_box(unsafe { ray_vs_aabb8_batch_avx2(&ray, &pkts, &mut rma) });
        }
        let ray_a_us = t1.elapsed().as_secs_f64() * 1e6 / 25.0;
        assert_eq!(&*rms, &*rma);

        println!(
            "BENCH frustum_100k: scalar={f_s_us:.1}us avx2={f_a_us:.1}us ({:.2}x)",
            f_s_us / f_a_us
        );
        println!(
            "BENCH relevancy_50kx64: scalar={r_s_us:.1}us avx2={r_a_us:.1}us ({:.2}x)",
            r_s_us / r_a_us
        );
        println!(
            "BENCH bones_60k: scalar={b_s_us:.1}us avx2={b_a_us:.1}us ({:.2}x)",
            b_s_us / b_a_us
        );
        println!(
            "BENCH ray_aabb8_100k: scalar={ray_s_us:.1}us avx2={ray_a_us:.1}us ({:.2}x)",
            ray_s_us / ray_a_us
        );

        // In release mode, AVX2+FMA must substantially beat scalar on every kernel.
        #[cfg(not(debug_assertions))]
        {
            assert!(f_a_us < f_s_us, "frustum AVX2 should beat scalar");
            assert!(r_a_us < r_s_us, "relevancy AVX2 should beat scalar");
            assert!(b_a_us < b_s_us, "bones AVX2 should beat scalar");
            assert!(ray_a_us < ray_s_us, "ray_aabb8 AVX2 should beat scalar");
        }
    }
}
