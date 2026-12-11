use std::time::Instant;

use super::*;
use crate::math::{mat3x4_trs, mat4_look_at_rh, mat4_mul, mat4_perspective_rh_zo};
use crate::scene_abi::EngineFlavor;

fn make_test_header() -> SceneFrameHeader {
    let mut h = SceneFrameHeader::new(EngineFlavor::AsaUe58, 1920, 1080);
    let eye = [0.0, 12.0, 0.0];
    let target = [0.0, 10.0, -50.0];
    let view = mat4_look_at_rh(eye, target, [0.0, 1.0, 0.0]);
    let proj = mat4_perspective_rh_zo(60.0_f32.to_radians(), 16.0 / 9.0, 0.5, 2500.0);
    h.camera_pos_near = [eye[0], eye[1], eye[2], 0.5];
    h.view_matrix = view;
    h.proj_matrix = proj;
    h.view_proj_matrix = mat4_mul(&proj, &view);
    h
}

fn make_test_meshes(count: usize) -> Vec<MeshAssetDesc> {
    (0..count)
        .map(|i| MeshAssetDesc {
            mesh_handle: i as u32,
            first_meshlet: (i * 8) as u32,
            meshlet_count: 8,
            index_offset: (i * 360) as u32,
            index_count: 360,
            vertex_offset: (i * 120) as i32,
            lod_count: 4,
            flags: 0,
            local_bounds_min: [-1.0, -1.0, -1.0, 0.0],
            local_bounds_max: [1.0, 1.0, 1.0, 0.0],
            lod_screen_thresholds: [0.15, 0.05, 0.015, 0.0],
        })
        .collect()
}

#[test]
fn frustum_vismask_and_hiz_correctness() {
    let header = make_test_header();
    let meshes = make_test_meshes(4);
    let instances = vec![
        // 0: Inside frustum, in front
        MeshInstance::new(
            mat3x4_trs([0.0, 10.0, -30.0], 0.0, [1.0; 3]),
            [-1.0, 9.0, -31.0],
            [1.0, 11.0, -29.0],
            0,
            0,
            vis_mask::ALL_VISIBLE,
            PipelineBucket::Opaque,
        ),
        // 1: Behind camera -> frustum culled
        MeshInstance::new(
            mat3x4_trs([0.0, 10.0, 30.0], 0.0, [1.0; 3]),
            [-1.0, 9.0, 29.0],
            [1.0, 11.0, 31.0],
            0,
            0,
            vis_mask::ALL_VISIBLE,
            PipelineBucket::Opaque,
        ),
        // 2: Inside frustum, but vis_mask == 0 -> [!CanSee] instant skip
        MeshInstance::new(
            mat3x4_trs([2.0, 10.0, -25.0], 0.0, [1.0; 3]),
            [1.0, 9.0, -26.0],
            [3.0, 11.0, -24.0],
            1,
            1,
            0,
            PipelineBucket::Foliage,
        ),
        // 3: Inside frustum, far behind a near center occluder -> Hi-Z culled
        MeshInstance::new(
            mat3x4_trs([0.0, 10.0, -200.0], 0.0, [1.0; 3]),
            [-1.0, 9.0, -201.0],
            [1.0, 11.0, -199.0],
            2,
            2,
            vis_mask::ALL_VISIBLE,
            PipelineBucket::Opaque,
        ),
    ];

    // Put a solid wall in the center of the screen at depth = 0.5 (closer than z=-200 which has depth ~0.997)
    let mut hiz = HiZPyramid::new(128, 64);
    hiz.stamp_ndc_occluder(-0.6, 0.6, -0.6, 0.6, 0.5);

    let mut ws = CullWorkspace::with_capacity(64, 16, 32);
    // Without Hi-Z: instances 0 and 3 survive
    ws.cull_and_batch(&header, &meshes, &instances, &[], None);
    assert_eq!(ws.stats.visible_instances, 2);
    assert_eq!(ws.stats.skipped_vis_mask, 1);
    assert_eq!(ws.stats.culled_frustum, 1);
    assert_eq!(ws.stats.culled_hiz, 0);

    // With Hi-Z: instance 3 (behind occluder wall) is culled; instance 0 (at z=-30, depth ~0.984? wait check depth!)
    // Check depth of z=-30 with near=0.5, far=2500: z_ndc = (2500*(30 - 0.5)) / (30*(2500 - 0.5)) = 0.9835
    // So stamp occluder at depth 0.990 (behind z=-30 at 0.9835, in front of z=-200 at 0.9977)!
    let mut hiz2 = HiZPyramid::new(128, 64);
    hiz2.stamp_ndc_occluder(-0.6, 0.6, -0.6, 0.6, 0.990);
    ws.cull_and_batch(&header, &meshes, &instances, &[], Some(&hiz2));
    assert_eq!(ws.stats.visible_instances, 1);
    assert_eq!(ws.stats.culled_hiz, 1);
    assert_eq!(ws.visible_instance_indices, vec![0]);
}

#[test]
fn zero_per_frame_allocations_after_warmup() {
    let header = make_test_header();
    let meshes = make_test_meshes(16);
    let instances: Vec<MeshInstance> = (0..5000)
        .map(|i| {
            let x = ((i % 100) as f32 - 50.0) * 4.0;
            let z = -20.0 - ((i / 100) as f32) * 5.0;
            let bucket = match i % 3 {
                0 => PipelineBucket::Opaque,
                1 => PipelineBucket::AlphaMasked,
                _ => PipelineBucket::Foliage,
            };
            MeshInstance::new(
                mat3x4_trs([x, 5.0, z], 0.0, [1.0; 3]),
                [x - 1.5, 3.5, z - 1.5],
                [x + 1.5, 6.5, z + 1.5],
                (i % 16) as u32,
                (i % 8) as u32,
                vis_mask::ALL_VISIBLE,
                bucket,
            )
        })
        .collect();

    let mut ws = CullWorkspace::with_capacity(8192, 64, 512);
    ws.cull_and_batch(&header, &meshes, &instances, &[], None);

    let caps_before = (
        ws.indirect_commands.capacity(),
        ws.batch_meta.capacity(),
        ws.visible_instance_indices.capacity(),
        ws.accum_batches.capacity(),
        ws.pair_scratch.capacity(),
    );

    for _ in 0..10 {
        ws.cull_and_batch(&header, &meshes, &instances, &[], None);
    }

    let caps_after = (
        ws.indirect_commands.capacity(),
        ws.batch_meta.capacity(),
        ws.visible_instance_indices.capacity(),
        ws.accum_batches.capacity(),
        ws.pair_scratch.capacity(),
    );
    assert_eq!(caps_before, caps_after, "steady-state frames must not reallocate");
}

#[test]
fn bench_100k_instances_and_500_skeletal_dinos_under_1ms() {
    const INSTANCE_COUNT: usize = 100_000;
    const SKELETAL_COUNT: usize = 500;
    const ITERATIONS: usize = 25;

    let header = make_test_header();
    let meshes = make_test_meshes(64);

    // Realistic 360-degree ARK island distribution around the camera (radius 20..1200 m).
    let mut instances = Vec::with_capacity(INSTANCE_COUNT);
    for i in 0..INSTANCE_COUNT {
        let angle = (i as f32) * 2.399_963_2; // golden angle
        let r = 15.0 + ((i as f32) / (INSTANCE_COUNT as f32)).sqrt() * 1400.0;
        let x = r * angle.cos();
        let z = r * angle.sin();
        let y = 4.0 + ((i % 37) as f32) * 0.6;
        let bucket = match i % 5 {
            0 | 1 => PipelineBucket::Opaque,
            2 | 3 => PipelineBucket::Foliage,
            _ => PipelineBucket::AlphaMasked,
        };
        instances.push(MeshInstance::new(
            mat3x4_trs([x, y, z], angle, [1.5; 3]),
            [x - 2.0, y - 2.0, z - 2.0],
            [x + 2.0, y + 4.0, z + 2.0],
            (i % 48) as u32,
            (i % 32) as u32,
            vis_mask::ALL_VISIBLE,
            bucket,
        ));
    }

    let mut skeletal = Vec::with_capacity(SKELETAL_COUNT);
    for i in 0..SKELETAL_COUNT {
        let angle = (i as f32) * 0.47;
        let r = 20.0 + (i as f32) * 1.6;
        let x = r * angle.cos();
        let z = -r * angle.sin().abs() - 10.0; // spread in front & sides
        skeletal.push(SkeletalInstance::new(
            mat3x4_trs([x, 5.0, z], angle, [1.2; 3]),
            [x - 2.5, 3.0, z - 2.5],
            [x + 2.5, 9.0, z + 2.5],
            48 + (i % 16) as u32,
            (i % 16) as u32,
            vis_mask::ALL_VISIBLE,
            (i * 64) as u32,
            64,
        ));
    }

    // Build a real 256×128 Hi-Z pyramid with a terrain ridge occluding the lower-mid horizon.
    let mut hiz = HiZPyramid::new(256, 128);
    hiz.stamp_ndc_occluder(-0.9, 0.9, -0.5, 0.15, 0.992);

    let soa = CullBoundsSoA::from_instances(&instances);
    let mut ws = CullWorkspace::with_capacity(INSTANCE_COUNT, SKELETAL_COUNT, 4096);

    // Warmup
    for _ in 0..5 {
        ws.cull_and_batch(&header, &meshes, &instances, &skeletal, Some(&hiz));
        ws.cull_and_batch_soa(&header, &meshes, &soa, &skeletal, Some(&hiz));
    }

    // Measure direct AoS ABI path (frustum + Hi-Z + LOD + indirect batching)
    let mut aos_times_us = Vec::with_capacity(ITERATIONS);
    for _ in 0..ITERATIONS {
        let t0 = Instant::now();
        ws.cull_and_batch(&header, &meshes, &instances, &skeletal, Some(&hiz));
        aos_times_us.push(t0.elapsed().as_secs_f64() * 1e6);
    }
    aos_times_us.sort_by(|a, b| a.total_cmp(b));
    let aos_p50_us = aos_times_us[ITERATIONS / 2];
    let aos_min_us = aos_times_us[0];
    let aos_stats = ws.stats;

    // Measure compact SoA path (frustum + Hi-Z + indirect batching)
    let mut soa_times_us = Vec::with_capacity(ITERATIONS);
    for _ in 0..ITERATIONS {
        let t0 = Instant::now();
        ws.cull_and_batch_soa(&header, &meshes, &soa, &skeletal, Some(&hiz));
        soa_times_us.push(t0.elapsed().as_secs_f64() * 1e6);
    }
    soa_times_us.sort_by(|a, b| a.total_cmp(b));
    let soa_p50_us = soa_times_us[ITERATIONS / 2];
    let soa_min_us = soa_times_us[0];
    let soa_stats = ws.stats;

    eprintln!(
        "[BENCH 100k+500skel] AoS: p50={:.1} us ({:.3} ms), min={:.1} us | visible={}/{} static, {}/{} skel, hiz_culled={}, batches={} static + {} skel",
        aos_p50_us,
        aos_p50_us / 1000.0,
        aos_min_us,
        aos_stats.visible_instances,
        aos_stats.input_instances,
        aos_stats.visible_skeletal,
        aos_stats.input_skeletal,
        aos_stats.culled_hiz,
        aos_stats.indirect_batch_count,
        aos_stats.skeletal_batch_count,
    );
    eprintln!(
        "[BENCH 100k+500skel] SoA: p50={:.1} us ({:.3} ms), min={:.1} us | visible={}/{} static, {}/{} skel, hiz_culled={}, batches={} static + {} skel",
        soa_p50_us,
        soa_p50_us / 1000.0,
        soa_min_us,
        soa_stats.visible_instances,
        soa_stats.input_instances,
        soa_stats.visible_skeletal,
        soa_stats.input_skeletal,
        soa_stats.culled_hiz,
        soa_stats.indirect_batch_count,
        soa_stats.skeletal_batch_count,
    );

    assert!(aos_stats.visible_instances > 1_000);
    assert!(aos_stats.visible_skeletal > 50);
    assert!(aos_stats.culled_frustum > 50_000);
    assert!(aos_stats.indirect_batch_count > 10);

    // Enforce < 1.0 ms (1000 us) hard performance proof in release builds!
    #[cfg(not(debug_assertions))]
    {
        assert!(
            soa_p50_us < 1000.0,
            "SoA 100k+500skel cull/batch p50 {:.1} us exceeded 1000 us (1.0 ms) budget",
            soa_p50_us
        );
        assert!(
            aos_p50_us < 1000.0,
            "AoS 100k+500skel cull/batch p50 {:.1} us exceeded 1000 us (1.0 ms) budget",
            aos_p50_us
        );
    }
}
