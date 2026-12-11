//! End-to-end integration proof for `ark-renderer-host`:
//! 1. Full headless `1920×1080` GPU pipeline (`25,000` static/foliage instances + `200 × 60`-bone
//!    dinos = `12,000` bones + `32` lights + native Slate HUD overlay) through
//!    `Extract -> AVX2 Cull & 3D Cave/Space BVH -> AVX2 Bones & [!CanSee] Wake -> Zero-Copy ScenePacketAbi -> Vulkan/DX12 6-Pass Render + Slate Composite`.
//! 2. Full drop-in C-ABI lifecycle (`ark_host_create`, `ark_host_submit_world`,
//!    `ark_host_render_frame`, `ark_host_toggle_subsystem`, `ark_host_get_telemetry`,
//!    `ark_host_destroy`) for both ASA (`VERSION.dll`) and ASE (`d3d11.dll`).

use ark_renderer_host::cabi::{
    ark_host_abi_version, ark_host_create, ark_host_destroy, ark_host_get_telemetry,
    ark_host_render_frame, ark_host_submit_world, ark_host_toggle_subsystem, ArkHostConfigC,
    ArkHostHandle, ARK_HOST_ERR_ABI_MISMATCH, ARK_HOST_ERR_INVALID_ARG, ARK_HOST_ERR_NULL_PTR,
    ARK_HOST_OK,
};
use ark_renderer_host::synthetic::SyntheticArkWorld;
use ark_renderer_host::{
    EngineFlavor, HostConfig, HostTelemetry, RendererHost, SubsystemId, HOST_ABI_VERSION,
};

#[test]
fn end_to_end_1080p_gpu_pipeline_25k_static_12k_bones_32_lights_and_slate_hud() {
    let cfg = HostConfig {
        engine_flavor: EngineFlavor::AsaUe58,
        width: 1920,
        height: 1080,
        enable_gpu: true,
        ..HostConfig::default()
    };

    let mut host = RendererHost::new(cfg).expect("headless GPU host init failed");
    let (adapter_name, backend_name, device_type) = {
        let info = host.gpu_adapter_info().expect("GPU adapter info missing");
        (info.0.to_string(), info.1.to_string(), info.2.to_string())
    };

    let world = SyntheticArkWorld::generate_island_cave_space(1920, 1080, EngineFlavor::AsaUe58);
    assert_eq!(world.static_instances.len(), 25_000);
    assert_eq!(world.skeletal_instances.len(), 200);
    assert_eq!(world.lights.len(), 32);

    host.build_spatial_bvh(&world.bvh_aabbs, 2.5);

    // Frame 1 (cold GPU submit + Slate HUD upload)
    let sub1 = world.as_submission(1.0 / 200.0, Some(0.75), true);
    let t1 = host.submit_and_render(&sub1).expect("frame 1 failed");
    assert_eq!(t1.input_static_instances, 25_000);
    assert_eq!(t1.input_skeletal_instances, 200);
    assert_eq!(t1.active_lights, 32);
    assert_eq!(t1.verified_bridge_hooks, 36);
    assert!(
        t1.visible_static_instances > 100 && t1.visible_static_instances < 12_000,
        "AVX2 frustum cull should retain visible Island instances and reject Cave/Space/off-frustum ({})",
        t1.visible_static_instances
    );
    assert!(
        t1.bvh_visible_actors > 100 && t1.bvh_visible_actors < 12_000,
        "3D Cave/Space BVH query returned unexpected visible count {}",
        t1.bvh_visible_actors
    );
    assert!(
        t1.skipped_hidden_skeletal >= 100,
        "expected >= 100 Cave/behind-camera dinos skipped via [!CanSee], got {}",
        t1.skipped_hidden_skeletal
    );
    assert!(
        t1.visible_skeletal_instances >= 8,
        "expected >= 8 visible hero dinos, got {}",
        t1.visible_skeletal_instances
    );
    let hash1 = t1.pixel_hash_fnv1a;

    // Frame 2 (warm GPU submit with identical anim timestamp -> bit-for-bit deterministic!)
    // Use same anim_time_override=0.75; ensure all visible dinos have identical cached poses.
    let sub2 = world.as_submission(1.0 / 200.0, Some(0.75), false);
    let t2 = host.submit_and_render(&sub2).expect("frame 2 failed");
    assert_eq!(
        t2.pixel_hash_fnv1a, hash1,
        "repeated identical 1080p frames must be bit-for-bit deterministic"
    );

    // Inspect rendered 1080p RGBA8 pixels
    {
        let frame = host
            .last_rendered_frame()
            .expect("rendered frame must be cached");
        assert_eq!(frame.width, 1920);
        assert_eq!(frame.height, 1080);
        assert_eq!(frame.rgba.len(), 1920 * 1080 * 4);

        let px = |x: u32, y: u32| -> [u8; 4] {
            let i = ((y * 1920 + x) * 4) as usize;
            [
                frame.rgba[i],
                frame.rgba[i + 1],
                frame.rgba[i + 2],
                frame.rgba[i + 3],
            ]
        };

        // 1. Sky / atmosphere region (top-center)
        let sky = px(960, 90);
        assert!(
            sky[2] > 55 && sky[3] == 255,
            "top sky pixel {:?} should contain lit atmospheric blue/clouds",
            sky
        );

        // 2. Lit foreground terrain/geometry (lower-center)
        let ground = px(960, 750);
        assert!(
            (ground[0] as u16 + ground[1] as u16 + ground[2] as u16) > 30 && ground[3] == 255,
            "foreground ground pixel {:?} should be lit",
            ground
        );

        // 3. Native Slate HUD center crosshair (960, 540) must be pure white
        assert_eq!(
            px(960, 540),
            [255, 255, 255, 255],
            "Slate HUD center crosshair must composite cleanly over 3D HDR output"
        );

        // 4. Native Slate HUD top-left status pill cyan border at (24, 20)
        let pill_border = px(24, 20);
        assert!(
            pill_border[1] > 170 && pill_border[2] > 180,
            "Slate HUD cyan status pill border {:?} must be intact",
            pill_border
        );

        // 5. Native Slate HUD bottom active hotbar slot gold border
        let hotbar_x = (1920 - (10 * 52 + 9 * 8)) / 2;
        let hotbar_y = 1080 - 74;
        assert_eq!(
            px(hotbar_x, hotbar_y),
            [245, 200, 72, 255],
            "Slate HUD active hotbar slot gold border must be intact"
        );

        // 6. Tonal richness check (reject blank/uniform output)
        let mut luma_bins = [false; 256];
        for chunk in frame.rgba.chunks_exact(4).step_by(17) {
            let l = ((chunk[0] as u32 * 54 + chunk[1] as u32 * 183 + chunk[2] as u32 * 19) >> 8)
                as usize;
            luma_bins[l] = true;
        }
        let distinct_bins = luma_bins.iter().filter(|&&b| b).count();
        assert!(
            distinct_bins >= 40,
            "expected rich ACES HDR tonal distribution (>=40 bins), got {}",
            distinct_bins
        );
    }

    // Frame 3: Advance skeletal animation -> proves AVX2 60-bone evaluation visibly animates GPU dinos!
    let sub_anim = world.as_submission(1.0 / 200.0, Some(2.45), false);
    let t_anim = host
        .submit_and_render(&sub_anim)
        .expect("animated frame failed");
    assert_ne!(
        t_anim.pixel_hash_fnv1a, hash1,
        "advancing AVX2 skeletal dino animation must visibly update 1080p pixels"
    );

    // Frame 4: Live Layer-4 HotToggle verification (disable SlateUi -> crosshair disappears!)
    host.toggle_subsystem(SubsystemId::SlateUi, false);
    assert!(!host.is_subsystem_enabled(SubsystemId::SlateUi));
    let t_no_ui = host
        .submit_and_render(&sub2)
        .expect("slate-off frame failed");
    {
        let frame = host.last_rendered_frame().unwrap();
        let i = ((540 * 1920 + 960) * 4) as usize;
        let center = [
            frame.rgba[i],
            frame.rgba[i + 1],
            frame.rgba[i + 2],
            frame.rgba[i + 3],
        ];
        assert_ne!(
            center,
            [255, 255, 255, 255],
            "disabling SlateUi hot-toggle must remove HUD overlay cleanly"
        );
    }
    assert_ne!(t_no_ui.pixel_hash_fnv1a, hash1);

    // Re-enable SlateUi -> bit-exact restoration of Frame 1/2!
    host.toggle_subsystem(SubsystemId::SlateUi, true);
    let t_restored = host
        .submit_and_render(&sub2)
        .expect("slate-restored frame failed");
    assert_eq!(
        t_restored.pixel_hash_fnv1a, hash1,
        "re-enabling SlateUi hot-toggle must restore bit-exact 1080p frame"
    );

    // Toggle Renderer3D OFF -> stock UE pass-through (0.0 ms Rust GPU submit)
    host.toggle_subsystem(SubsystemId::Renderer3D, false);
    let t_bypass = host
        .submit_and_render(&sub2)
        .expect("renderer bypass failed");
    assert_eq!(t_bypass.gpu_render_ms, 0.0);
    assert_eq!(t_bypass.indirect_draws, 0);

    eprintln!(
        "[E2E 1080p PIPELINE PROOF] adapter='{}' backend={} type={} avx2={} | 25k static ({} vis, BVH {} vis) + 200x60=12k bones ({} vis, {} skipped [!CanSee]) + 32 lights | Warm Frame: extract={:.1} us, avx2_cull+bvh={:.1} us, avx2_bones={:.1} us, packet_build={:.1} us, cpu_prep_total={:.1} us ({:.3} ms), gpu_render={:.2} ms, total={:.2} ms ({:.1} FPS equiv) | cold_gpu={:.2} ms anim_gpu={:.2} ms | hash=0x{:016x}",
        adapter_name,
        backend_name,
        device_type,
        t2.avx2_fma_active,
        t2.visible_static_instances,
        t2.bvh_visible_actors,
        t2.visible_skeletal_instances,
        t2.skipped_hidden_skeletal,
        t2.extract_us,
        t2.avx2_cull_and_bvh_us,
        t2.avx2_bones_us,
        t2.packet_build_us,
        t2.cpu_prep_total_us,
        t2.cpu_prep_total_us * 1e-3,
        t2.gpu_render_ms,
        t2.total_frame_ms,
        t2.equivalent_fps,
        t1.gpu_render_ms,
        t_anim.gpu_render_ms,
        t2.pixel_hash_fnv1a,
    );

    // Clean zero-leak GPU shutdown
    host.shutdown();
}

#[test]
fn cabi_dropin_lifecycle_asa_and_ase_handshake_and_hot_toggle() {
    assert_eq!(ark_host_abi_version(), HOST_ABI_VERSION);

    // 1. Fail-closed null & ABI handshake checks
    unsafe {
        let mut handle: *mut ArkHostHandle = core::ptr::null_mut();
        assert_eq!(
            ark_host_create(core::ptr::null(), &mut handle),
            ARK_HOST_ERR_NULL_PTR
        );
        assert_eq!(
            ark_host_create(
                &ArkHostConfigC::new(EngineFlavor::AsaUe58, 1920, 1080, false),
                core::ptr::null_mut()
            ),
            ARK_HOST_ERR_NULL_PTR
        );

        let mut bad_abi = ArkHostConfigC::new(EngineFlavor::AsaUe58, 1920, 1080, false);
        bad_abi.abi_version = HOST_ABI_VERSION + 99;
        assert_eq!(
            ark_host_create(&bad_abi, &mut handle),
            ARK_HOST_ERR_ABI_MISMATCH
        );
        assert!(handle.is_null());

        let mut bad_magic = ArkHostConfigC::new(EngineFlavor::AseUe45, 1920, 1080, false);
        bad_magic.magic = 0xDEAD_BEEF;
        assert_eq!(
            ark_host_create(&bad_magic, &mut handle),
            ARK_HOST_ERR_ABI_MISMATCH
        );
        assert!(handle.is_null());

        // Null destroy is a safe no-op
        assert_eq!(ark_host_destroy(core::ptr::null_mut()), ARK_HOST_OK);
    }

    // 2. Full C-ABI roundtrip for BOTH ASA (UE 5.8.3) and ASE (UE 4.5) flavors
    for flavor in [EngineFlavor::AsaUe58, EngineFlavor::AseUe45] {
        let world = SyntheticArkWorld::generate_island_cave_space(1280, 720, flavor);
        let cfg = ArkHostConfigC::new(flavor, 1280, 720, false);

        unsafe {
            let mut handle: *mut ArkHostHandle = core::ptr::null_mut();
            assert_eq!(ark_host_create(&cfg, &mut handle), ARK_HOST_OK);
            assert!(!handle.is_null());

            let c_sub = world.as_c_submission(1.0 / 200.0, Some(1.0), false);
            assert_eq!(ark_host_submit_world(handle, &c_sub), ARK_HOST_OK);

            let mut tel = HostTelemetry::default();
            assert_eq!(ark_host_render_frame(handle, &mut tel), ARK_HOST_OK);
            assert_eq!(tel.abi_version, HOST_ABI_VERSION);
            assert_eq!(tel.engine_flavor, flavor as u32);
            assert_eq!(tel.input_static_instances, 25_000);
            assert_eq!(tel.input_skeletal_instances, 200);
            assert_eq!(tel.active_lights, 32);
            assert!(tel.visible_static_instances > 100);
            assert!(tel.visible_skeletal_instances >= 8);

            // Toggle SubsystemId::SlateUi (1) off and invalid ID (99) rejected
            assert_eq!(
                ark_host_toggle_subsystem(handle, 99, 1),
                ARK_HOST_ERR_INVALID_ARG
            );
            assert_eq!(
                ark_host_toggle_subsystem(handle, SubsystemId::SlateUi as u8, 0),
                ARK_HOST_OK
            );

            let mut tel2 = HostTelemetry::default();
            assert_eq!(ark_host_get_telemetry(handle, &mut tel2), ARK_HOST_OK);
            assert_eq!(tel2.active_subsystem_mask & SubsystemId::SlateUi.bit(), 0);

            // Clean destroy
            assert_eq!(ark_host_destroy(handle), ARK_HOST_OK);
        }
    }
}
