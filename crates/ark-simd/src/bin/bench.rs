//! Standalone `$speed` release benchmark binary for `ark-simd`.
//!
//! Run with:
//! `cargo run --manifest-path crates/ark-simd/Cargo.toml --release --bin ark-simd-bench`
//!
//! Measures host L3/DRAM streaming bandwidth first, then benchmarks all 4 kernels
//! (Scalar vs Explicit AVX2+FMA) and prints both a Markdown `$speed` table and JSONL records.

use std::hint::black_box;
use std::time::Instant;

use ark_simd::aligned::{has_avx2_fma, AlignedBuf};
use ark_simd::bones::{
    bones_eval_hierarchy_soa, bones_eval_hierarchy_soa_scalar, bones_mul_mat3x4_soa_scalar,
    BoneMatricesSoa,
};
use ark_simd::frustum::{frustum_cull_soa_scalar, mask_word_count, AabbSoa, FrustumPlanes6};
use ark_simd::ray_aabb::{ray_vs_aabb8_batch_scalar, Aabb8Soa, Ray};
use ark_simd::relevancy::{relevancy_sweep_any_scalar, PositionsSoa};

#[cfg(target_arch = "x86_64")]
use ark_simd::bones::bones_mul_mat3x4_soa_avx2;
#[cfg(target_arch = "x86_64")]
use ark_simd::frustum::frustum_cull_soa_avx2;
#[cfg(target_arch = "x86_64")]
use ark_simd::ray_aabb::ray_vs_aabb8_batch_avx2;
#[cfg(target_arch = "x86_64")]
use ark_simd::relevancy::relevancy_sweep_any_avx2;

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    #[inline]
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    #[inline]
    fn next_f32(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) * (1.0 / ((1u32 << 24) as f32))
    }

    #[inline]
    fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.next_f32()
    }
}

fn measure_best_us<F: FnMut() -> usize>(warmup: usize, trials: usize, iters_per_trial: usize, mut f: F) -> (f64, f64, usize) {
    let mut acc = 0usize;
    for _ in 0..warmup {
        acc ^= black_box(f());
    }
    let mut samples = Vec::with_capacity(trials);
    for _ in 0..trials {
        let t0 = Instant::now();
        for _ in 0..iters_per_trial {
            acc ^= black_box(f());
        }
        let us = t0.elapsed().as_secs_f64() * 1e6 / (iters_per_trial as f64);
        samples.push(us);
    }
    samples.sort_by(|a, b| a.total_cmp(b));
    let best = samples[0];
    let median = samples[samples.len() / 2];
    (best, median, acc)
}

/// Measures single-core streaming read bandwidth (GB/s) at a given buffer size in bytes.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn stream_read_avx2(buf: &[f32]) -> f32 {
    use std::arch::x86_64::*;
    let ptr = buf.as_ptr();
    let n = buf.len() & !31usize;
    let mut s0 = _mm256_setzero_ps();
    let mut s1 = _mm256_setzero_ps();
    let mut s2 = _mm256_setzero_ps();
    let mut s3 = _mm256_setzero_ps();
    let mut i = 0usize;
    while i < n {
        s0 = _mm256_add_ps(s0, _mm256_load_ps(ptr.add(i)));
        s1 = _mm256_add_ps(s1, _mm256_load_ps(ptr.add(i + 8)));
        s2 = _mm256_add_ps(s2, _mm256_load_ps(ptr.add(i + 16)));
        s3 = _mm256_add_ps(s3, _mm256_load_ps(ptr.add(i + 24)));
        i += 32;
    }
    let sum = _mm256_add_ps(_mm256_add_ps(s0, s1), _mm256_add_ps(s2, s3));
    let mut out = [0.0f32; 8];
    _mm256_storeu_ps(out.as_mut_ptr(), sum);
    out.iter().sum()
}

fn probe_read_bw_gbs(bytes: usize, iters: usize) -> f64 {
    let count = (bytes / 4) & !31usize;
    let mut buf = AlignedBuf::<f32>::zeroed(count);
    for (i, v) in buf.iter_mut().enumerate() {
        *v = (i & 255) as f32 * 0.001;
    }
    let (us, _, _) = measure_best_us(3, 15, iters, || {
        #[cfg(target_arch = "x86_64")]
        if has_avx2_fma() {
            let s = unsafe { stream_read_avx2(black_box(&buf)) };
            return s.to_bits() as usize;
        }
        buf.iter().copied().sum::<f32>().to_bits() as usize
    });
    ((count * 4) as f64) / (us * 1e-6) / 1e9
}

fn dino_skeleton_60() -> Vec<i16> {
    let mut parents = Vec::with_capacity(60);
    parents.push(-1); // 0: pelvis
    for i in 1..=8 {
        parents.push((i - 1) as i16); // spine
    }
    let chest = 8i16;
    for i in 9..17 {
        parents.push(if i == 9 { chest } else { (i - 1) as i16 }); // neck/head/jaw
    }
    for i in 17..29 {
        parents.push(if i == 17 { 0 } else { (i - 1) as i16 }); // tail
    }
    for limb in 0..4 {
        let anchor = if limb < 2 { 0 } else { chest };
        for step in 0..8 {
            if parents.len() >= 60 {
                break;
            }
            let idx = parents.len();
            parents.push(if step == 0 { anchor } else { (idx - 1) as i16 });
        }
    }
    assert_eq!(parents.len(), 60);
    parents
}

fn main() {
    let avx2 = has_avx2_fma();
    println!("=== ark-simd $speed Benchmark ===");
    println!("CPU AVX2+FMA detected: {avx2}");
    if !avx2 {
        println!("WARNING: host CPU lacks AVX2+FMA; only scalar path available.");
        return;
    }

    // 0. Measure actual single-core L2 / L3 / DRAM read bandwidth on this host.
    let bw_l2_gbs = probe_read_bw_gbs(256 * 1024, 120);
    let bw_l3_gbs = probe_read_bw_gbs(2_457_600, 30); // ~2.46 MB (matches 100k frustum working set)
    let bw_l3_9mb_gbs = probe_read_bw_gbs(9 * 1024 * 1024, 10); // ~9 MB (matches 60k bones working set)
    let bw_dram_gbs = probe_read_bw_gbs(64 * 1024 * 1024, 3); // 64 MB (> 16 MB CCX L3 -> DRAM)
    println!(
        "Measured single-core AVX2 read BW: L2 (256 KB) = {bw_l2_gbs:.1} GB/s | L3 (2.4 MB) = {bw_l3_gbs:.1} GB/s | L3-edge (9 MB) = {bw_l3_9mb_gbs:.1} GB/s | DRAM (64 MB) = {bw_dram_gbs:.1} GB/s"
    );
    println!();

    let mut rng = Rng::new(0xA4C0_51BD_2026_1209);

    // -----------------------------------------------------------------------
    // 1. 8-Wide SoA Frustum / AABB Visibility Culler (100,000 instances)
    // -----------------------------------------------------------------------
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
    // Realistic 90-deg FOV camera frustum looking along +X, ~15-20% visible.
    let planes = FrustumPlanes6::from_planes([
        [0.70710678, 0.70710678, 0.0, 5000.0],
        [0.70710678, -0.70710678, 0.0, 5000.0],
        [0.70710678, 0.0, 0.70710678, 5000.0],
        [0.70710678, 0.0, -0.70710678, 5000.0],
        [1.0, 0.0, 0.0, 100.0],
        [-1.0, 0.0, 0.0, 45_000.0],
    ]);
    let mut masks_scalar = AlignedBuf::<u64>::zeroed(mask_word_count(n_frustum));
    let mut masks_avx2 = AlignedBuf::<u64>::zeroed(mask_word_count(n_frustum));

    let vis_s = frustum_cull_soa_scalar(
        &planes, &aabbs.cx, &aabbs.cy, &aabbs.cz, &aabbs.ex, &aabbs.ey, &aabbs.ez, &mut masks_scalar,
    );
    let vis_a = unsafe {
        frustum_cull_soa_avx2(
            &planes, &aabbs.cx, &aabbs.cy, &aabbs.cz, &aabbs.ex, &aabbs.ey, &aabbs.ez, &mut masks_avx2,
        )
    };
    assert_eq!(vis_s, vis_a);
    assert_eq!(&*masks_scalar, &*masks_avx2);

    let (frustum_scalar_us, _, _) = measure_best_us(5, 15, 10, || {
        frustum_cull_soa_scalar(
            black_box(&planes),
            black_box(&aabbs.cx),
            black_box(&aabbs.cy),
            black_box(&aabbs.cz),
            black_box(&aabbs.ex),
            black_box(&aabbs.ey),
            black_box(&aabbs.ez),
            black_box(&mut masks_scalar),
        )
    });
    let (frustum_avx2_us, _, _) = measure_best_us(5, 15, 20, || unsafe {
        frustum_cull_soa_avx2(
            black_box(&planes),
            black_box(&aabbs.cx),
            black_box(&aabbs.cy),
            black_box(&aabbs.cz),
            black_box(&aabbs.ex),
            black_box(&aabbs.ey),
            black_box(&aabbs.ez),
            black_box(&mut masks_avx2),
        )
    });
    let frustum_bytes = (n_frustum * 6 * 4 + mask_word_count(n_frustum) * 8) as f64;
    let frustum_gbs = frustum_bytes / (frustum_avx2_us * 1e-6) / 1e9;
    let frustum_floor_l3_us = frustum_bytes / (bw_l3_gbs * 1e9) * 1e6;
    // Branchless 6-plane FMA floor: 12,500 chunks x 36 mul/FMA / 2 pipes / 4.2 GHz = 53.57 us.
    let frustum_floor_compute_us = (n_frustum as f64 / 8.0) * 18.0 / 4.2e9 * 1e6;
    let frustum_floor_eff_us = frustum_floor_l3_us.max(frustum_floor_compute_us);

    // -----------------------------------------------------------------------
    // 2. 8-Wide SoA Distance² / Relevancy Matrix Sweep (50,000 dinos x 64 players)
    // -----------------------------------------------------------------------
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
        let r = 15_000.0f32; // standard ARK relevancy bubble (~150m)
        pr2[p] = r * r;
    }
    let mut out_rel_s = AlignedBuf::<u32>::zeroed(n_dinos + 8);
    let mut out_rel_a = AlignedBuf::<u32>::zeroed(n_dinos + 8);

    let hits_s = relevancy_sweep_any_scalar(
        &dinos.x, &dinos.y, &dinos.z, &px, &py, &pz, &pr2, &mut out_rel_s,
    );
    let hits_a = unsafe {
        relevancy_sweep_any_avx2(
            &dinos.x, &dinos.y, &dinos.z, &px, &py, &pz, &pr2, &mut out_rel_a,
        )
    };
    assert_eq!(hits_s, hits_a);
    assert_eq!(&out_rel_s[..hits_s], &out_rel_a[..hits_a]);

    let (rel_scalar_us, _, _) = measure_best_us(3, 11, 3, || {
        relevancy_sweep_any_scalar(
            black_box(&dinos.x),
            black_box(&dinos.y),
            black_box(&dinos.z),
            black_box(&px),
            black_box(&py),
            black_box(&pz),
            black_box(&pr2),
            black_box(&mut out_rel_s),
        )
    });
    let (rel_avx2_us, _, _) = measure_best_us(5, 15, 15, || unsafe {
        relevancy_sweep_any_avx2(
            black_box(&dinos.x),
            black_box(&dinos.y),
            black_box(&dinos.z),
            black_box(&px),
            black_box(&py),
            black_box(&pz),
            black_box(&pr2),
            black_box(&mut out_rel_a),
        )
    });
    let rel_pairs = (n_dinos * n_players) as f64;
    let rel_bytes = (n_dinos * 3 * 4 + n_players * 4 * 4 + hits_a * 4) as f64;
    let rel_gbs = rel_bytes / (rel_avx2_us * 1e-6) / 1e9;
    let rel_compute_floor_us = (rel_pairs / 8.0) * 2.5 / 4.2e9 * 1e6;

    // -----------------------------------------------------------------------
    // 3. 8-Wide SoA 3×4 Affine Bone-Matrix Multiply (60,000 bones = 1,000 dinos × 60)
    // -----------------------------------------------------------------------
    let n_dinos_bones = 1_000usize;
    let n_bones_per_dino = 60usize;
    let n_bones = n_dinos_bones * n_bones_per_dino;
    let mut parent_m = BoneMatricesSoa::zeroed(n_bones);
    let mut local_m = BoneMatricesSoa::zeroed(n_bones);
    for ch in 0..12 {
        for i in 0..n_bones {
            // Realistic local-space skeletal bone offsets (meters) & orthonormal-scale 3x3 basis
            let scale = if ch % 4 == 3 { 10.0 } else { 1.0 };
            parent_m.m[ch][i] = rng.range(-scale, scale);
            local_m.m[ch][i] = rng.range(-scale, scale);
        }
    }
    let mut world_s = BoneMatricesSoa::zeroed(n_bones);
    let mut world_a = BoneMatricesSoa::zeroed(n_bones);

    bones_mul_mat3x4_soa_scalar(&parent_m, &local_m, &mut world_s);
    unsafe {
        bones_mul_mat3x4_soa_avx2(&parent_m, &local_m, &mut world_a);
    }
    let bones_max_err = world_s.max_abs_diff(&world_a);
    assert!(bones_max_err < 1e-5, "bones max_abs_err = {bones_max_err}");

    let (bones_scalar_us, _, _) = measure_best_us(3, 11, 5, || {
        bones_mul_mat3x4_soa_scalar(
            black_box(&parent_m),
            black_box(&local_m),
            black_box(&mut world_s),
        );
        world_s.m[0][0].to_bits() as usize
    });
    let (bones_avx2_us, _, _) = measure_best_us(5, 15, 15, || {
        unsafe {
            bones_mul_mat3x4_soa_avx2(
                black_box(&parent_m),
                black_box(&local_m),
                black_box(&mut world_a),
            );
        }
        world_a.m[0][0].to_bits() as usize
    });
    let bones_bytes = (n_bones * 12 * 4 * 3) as f64; // read parent + read local + write world = 8.64 MB
    let bones_gbs = bones_bytes / (bones_avx2_us * 1e-6) / 1e9;
    let bones_floor_l3_us = bones_bytes / (bw_l3_9mb_gbs * 1e9) * 1e6;

    // Also benchmark full hierarchical 1,000 dinos x 60 bones evaluation (L2-warm parent reuse!).
    let skel = dino_skeleton_60();
    let mut hier_local = BoneMatricesSoa::identity(n_bones);
    for b in 0..n_bones_per_dino {
        for d in 0..n_dinos_bones {
            let slot = b * n_dinos_bones + d;
            let ang = rng.range(-0.15, 0.15);
            let (s, c) = ang.sin_cos();
            hier_local.set(
                slot,
                [
                    [c, -s, 0.0, rng.range(-10.0, 10.0)],
                    [s, c, 0.0, rng.range(-10.0, 10.0)],
                    [0.0, 0.0, 1.0, rng.range(5.0, 25.0)],
                ],
            );
        }
    }
    let mut hier_world_s = BoneMatricesSoa::zeroed(n_bones);
    let mut hier_world_a = BoneMatricesSoa::zeroed(n_bones);
    bones_eval_hierarchy_soa_scalar(&skel, &hier_local, &mut hier_world_s, n_dinos_bones);
    bones_eval_hierarchy_soa(&skel, &hier_local, &mut hier_world_a, n_dinos_bones);
    let hier_max_err = hier_world_s.max_abs_diff(&hier_world_a);

    let (hier_scalar_us, _, _) = measure_best_us(3, 11, 5, || {
        bones_eval_hierarchy_soa_scalar(
            black_box(&skel),
            black_box(&hier_local),
            black_box(&mut hier_world_s),
            n_dinos_bones,
        );
        hier_world_s.m[3][n_bones - 1].to_bits() as usize
    });
    let (hier_avx2_us, _, _) = measure_best_us(5, 15, 15, || {
        bones_eval_hierarchy_soa(
            black_box(&skel),
            black_box(&hier_local),
            black_box(&mut hier_world_a),
            n_dinos_bones,
        );
        hier_world_a.m[3][n_bones - 1].to_bits() as usize
    });
    let hier_gbs = bones_bytes / (hier_avx2_us * 1e-6) / 1e9;

    // -----------------------------------------------------------------------
    // 4. 8-Wide Ray vs 8-AABB Slab Broadphase (100,000 AABBs = 12,500 packets)
    // -----------------------------------------------------------------------
    let n_packets = 12_500usize;
    let n_ray_aabbs = n_packets * 8;
    let mut pkt_vec = Vec::with_capacity(n_packets);
    for _ in 0..n_packets {
        let mut boxes = [([0.0f32; 3], [0.0f32; 3]); 8];
        for lane in 0..8 {
            let cx = rng.range(-5_000.0, 5_000.0);
            let cy = rng.range(-5_000.0, 5_000.0);
            let cz = rng.range(-2_000.0, 2_000.0);
            let hx = rng.range(20.0, 300.0);
            let hy = rng.range(20.0, 300.0);
            let hz = rng.range(20.0, 300.0);
            boxes[lane] = ([cx - hx, cy - hy, cz - hz], [cx + hx, cy + hy, cz + hz]);
        }
        pkt_vec.push(Aabb8Soa::from_aabbs(&boxes));
    }
    let packets = AlignedBuf::from_slice(&pkt_vec);
    let ray = Ray::from_dir([-6_000.0, -4_000.0, -500.0], [0.78, 0.59, 0.21], 0.0, 25_000.0);
    let mut rmasks_s = AlignedBuf::<u8>::zeroed(n_packets);
    let mut rmasks_a = AlignedBuf::<u8>::zeroed(n_packets);

    let rhits_s = ray_vs_aabb8_batch_scalar(&ray, &packets, &mut rmasks_s);
    let rhits_a = unsafe { ray_vs_aabb8_batch_avx2(&ray, &packets, &mut rmasks_a) };
    assert_eq!(rhits_s, rhits_a);
    assert_eq!(&*rmasks_s, &*rmasks_a);

    let (ray_scalar_us, _, _) = measure_best_us(5, 15, 10, || {
        ray_vs_aabb8_batch_scalar(black_box(&ray), black_box(&packets), black_box(&mut rmasks_s))
    });
    let (ray_avx2_us, _, _) = measure_best_us(5, 15, 25, || unsafe {
        ray_vs_aabb8_batch_avx2(black_box(&ray), black_box(&packets), black_box(&mut rmasks_a))
    });
    let ray_bytes = (n_packets * std::mem::size_of::<Aabb8Soa>() + n_packets) as f64;
    let ray_gbs = ray_bytes / (ray_avx2_us * 1e-6) / 1e9;
    let ray_floor_l3_us = ray_bytes / (bw_l3_gbs * 1e9) * 1e6;
    let ray_mtests_s = (n_ray_aabbs as f64) / (ray_scalar_us * 1e-6) / 1e6;
    let ray_mtests_a = (n_ray_aabbs as f64) / (ray_avx2_us * 1e-6) / 1e6;

    // Print Markdown table
    println!("| Kernel | Workload | Scalar (us) | AVX2+FMA (us) | Speedup | Physical Floor (us) | Gap | Achieved BW | Extra Metric |");
    println!("|---|---|---:|---:|---:|---:|---:|---:|---|");
    println!(
        "| 1. Frustum Cull SoA | 100,000 AABBs (2.41 MB) | {frustum_scalar_us:.2} | {frustum_avx2_us:.2} | {:.2}x | {frustum_floor_eff_us:.2} (FMA) / {frustum_floor_l3_us:.2} (L3) | {:.2}x | {frustum_gbs:.1} GB/s | {:.2} ns/inst ({vis_a} vis) |",
        frustum_scalar_us / frustum_avx2_us,
        frustum_avx2_us / frustum_floor_eff_us,
        frustum_avx2_us * 1000.0 / (n_frustum as f64),
    );
    println!(
        "| 2. Relevancy Sweep Any | 50k dinos x 64 players (3.2M pairs) | {rel_scalar_us:.2} | {rel_avx2_us:.2} | {:.2}x | {rel_compute_floor_us:.2} (FMA/add) | {:.2}x | {rel_gbs:.1} GB/s | {:.2} B pairs/s ({hits_a} active) |",
        rel_scalar_us / rel_avx2_us,
        rel_avx2_us / rel_compute_floor_us,
        rel_pairs / (rel_avx2_us * 1e-6) / 1e9,
    );
    println!(
        "| 3a. Bones Mat3x4 Flat | 60,000 bones (8.64 MB) | {bones_scalar_us:.2} | {bones_avx2_us:.2} | {:.2}x | {bones_floor_l3_us:.2} (L3-edge) | {:.2}x | {bones_gbs:.1} GB/s | max_err = {bones_max_err:.2e} |",
        bones_scalar_us / bones_avx2_us,
        bones_avx2_us / bones_floor_l3_us,
    );
    println!(
        "| 3b. Bones Hierarchy | 1,000 dinos x 60 bones (L2 parent) | {hier_scalar_us:.2} | {hier_avx2_us:.2} | {:.2}x | {bones_floor_l3_us:.2} (L3-edge) | {:.2}x | {hier_gbs:.1} GB/s | max_err = {hier_max_err:.2e} |",
        hier_scalar_us / hier_avx2_us,
        hier_avx2_us / bones_floor_l3_us,
    );
    println!(
        "| 4. Ray vs 8-AABB Batch | 100,000 AABBs (2.41 MB) | {ray_scalar_us:.2} | {ray_avx2_us:.2} | {:.2}x | {ray_floor_l3_us:.2} (L3) | {:.2}x | {ray_gbs:.1} GB/s | {ray_mtests_a:.1}M/s (scalar {ray_mtests_s:.1}M/s, {rhits_a} hits) |",
        ray_scalar_us / ray_avx2_us,
        ray_avx2_us / ray_floor_l3_us,
    );

    println!();
    println!("--- JSONL ---");
    println!(
        "{{\"stage\":\"bw_probe\",\"l2_gbs\":{bw_l2_gbs:.2},\"l3_2mb_gbs\":{bw_l3_gbs:.2},\"l3_9mb_gbs\":{bw_l3_9mb_gbs:.2},\"dram_64mb_gbs\":{bw_dram_gbs:.2}}}"
    );
    println!(
        "{{\"stage\":\"frustum_cull_100k\",\"scalar_us\":{frustum_scalar_us:.2},\"avx2_us\":{frustum_avx2_us:.2},\"speedup\":{:.2},\"floor_l3_us\":{frustum_floor_l3_us:.2},\"bytes\":{},\"gbs\":{frustum_gbs:.2},\"items\":{n_frustum},\"visible\":{vis_a}}}",
        frustum_scalar_us / frustum_avx2_us,
        frustum_bytes as u64,
    );
    println!(
        "{{\"stage\":\"relevancy_50kx64\",\"scalar_us\":{rel_scalar_us:.2},\"avx2_us\":{rel_avx2_us:.2},\"speedup\":{:.2},\"floor_compute_us\":{rel_compute_floor_us:.2},\"bytes\":{},\"pairs\":{},\"gpairs_s\":{:.3},\"active\":{hits_a}}}",
        rel_scalar_us / rel_avx2_us,
        rel_bytes as u64,
        rel_pairs as u64,
        rel_pairs / (rel_avx2_us * 1e-6) / 1e9,
    );
    println!(
        "{{\"stage\":\"bones_mat3x4_60k\",\"scalar_us\":{bones_scalar_us:.2},\"avx2_us\":{bones_avx2_us:.2},\"speedup\":{:.2},\"floor_l3_us\":{bones_floor_l3_us:.2},\"bytes\":{},\"gbs\":{bones_gbs:.2},\"max_abs_err\":{bones_max_err:.3e}}}",
        bones_scalar_us / bones_avx2_us,
        bones_bytes as u64,
    );
    println!(
        "{{\"stage\":\"bones_hierarchy_1kx60\",\"scalar_us\":{hier_scalar_us:.2},\"avx2_us\":{hier_avx2_us:.2},\"speedup\":{:.2},\"floor_l3_us\":{bones_floor_l3_us:.2},\"bytes\":{},\"gbs\":{hier_gbs:.2},\"max_abs_err\":{hier_max_err:.3e}}}",
        hier_scalar_us / hier_avx2_us,
        bones_bytes as u64,
    );
    println!(
        "{{\"stage\":\"ray_vs_aabb8_100k\",\"scalar_us\":{ray_scalar_us:.2},\"avx2_us\":{ray_avx2_us:.2},\"speedup\":{:.2},\"floor_l3_us\":{ray_floor_l3_us:.2},\"bytes\":{},\"gbs\":{ray_gbs:.2},\"mtests_s\":{ray_mtests_a:.2},\"hits\":{rhits_a}}}",
        ray_scalar_us / ray_avx2_us,
        ray_bytes as u64,
    );
}
