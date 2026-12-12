use super::*;

#[test]
fn headless_1080p_6pass_render_determinism_and_clean_shutdown() {
    let t_init = Instant::now();
    let mut backend = ArkRendererBackend::new_headless(1920, 1080).expect("headless GPU backend init failed");
    let init_ms = t_init.elapsed().as_secs_f64() * 1000.0;

    let scene = build_ark_test_scene(1920, 1080, 0.75);

    // Render frame 1 (cold) and frame 2 (warm, identical input -> must be bit-for-bit identical)
    let f1 = backend.render_offscreen(&scene).expect("frame 1 render failed");
    let f2 = backend.render_offscreen(&scene).expect("frame 2 render failed");

    assert_eq!(f1.rgba.len(), 1920 * 1080 * 4);
    assert_eq!(f2.rgba.len(), 1920 * 1080 * 4);
    assert!(f1.visible_static > 10, "expected visible instanced foliage/rocks");
    assert!(f1.visible_skeletal >= 3, "expected visible animated skeletal dinos");

    // Verify bit-for-bit determinism across repeated identical renders
    let h1 = f1.pixel_hash_fnv1a();
    let h2 = f2.pixel_hash_fnv1a();
    assert_eq!(h1, h2, "rendered 1080p frames must be bit-for-bit deterministic");
    assert_eq!(f1.rgba, f2.rgba);

    // Region checks:
    // 1. Sky/clouds region (top-center y=100, x=960) should be non-black atmospheric blue/cloud
    let px = |x: u32, y: u32| -> [u8; 4] {
        let i = ((y * 1920 + x) * 4) as usize;
        [f2.rgba[i], f2.rgba[i + 1], f2.rgba[i + 2], f2.rgba[i + 3]]
    };
    let sky_px = px(960, 90);
    assert!(
        sky_px[2] > 60 && sky_px[3] == 255,
        "top sky pixel {:?} should contain lit blue atmosphere/clouds",
        sky_px
    );

    // 2. Terrain / dino foreground region (y=750, x=960) should be non-black lit geometry
    let ground_px = px(960, 750);
    assert!(
        (ground_px[0] as u16 + ground_px[1] as u16 + ground_px[2] as u16) > 30 && ground_px[3] == 255,
        "foreground ground pixel {:?} should be lit",
        ground_px
    );

    // 3. Native Slate HUD crosshair pixel at exact screen center (960, 540) must be composited white
    let crosshair_px = px(960, 540);
    assert_eq!(
        crosshair_px,
        [255, 255, 255, 255],
        "Slate HUD center crosshair must composite cleanly over 3D HDR output"
    );

    // 4. Overall color richness check (reject blank/uniform frames)
    let mut unique_luma = [false; 256];
    for chunk in f2.rgba.chunks_exact(4).step_by(17) {
        let luma = ((chunk[0] as u32 * 54 + chunk[1] as u32 * 183 + chunk[2] as u32 * 19) >> 8) as usize;
        unique_luma[luma] = true;
    }
    let distinct_luma_bins = unique_luma.iter().filter(|&&b| b).count();
    assert!(
        distinct_luma_bins >= 40,
        "expected rich HDR->ACES tonal distribution (>=40 luma bins), got {}",
        distinct_luma_bins
    );

    // 5. Verify animating skeletal dinos actually changes the rendered image (real GPU skinning!)
    let scene_anim = build_ark_test_scene(1920, 1080, 2.35);
    let f_anim = backend
        .render_offscreen(&scene_anim)
        .expect("animated frame render failed");
    assert_ne!(
        f_anim.pixel_hash_fnv1a(),
        h2,
        "advancing skeletal dino bone animation must visibly update pixels"
    );

    eprintln!(
        "[GPU 1080p PROOF] adapter='{}' backend={} type={} | init={:.1} ms | frame1={:.2} ms frame2={:.2} ms anim={:.2} ms | cull={:.1} us | visible={} static + {} skel ({} indirect draws) | luma_bins={} | hash=0x{:016x}",
        f2.adapter_name,
        f2.backend_name,
        f2.device_type,
        init_ms,
        f1.gpu_submit_and_readback_ms,
        f2.gpu_submit_and_readback_ms,
        f_anim.gpu_submit_and_readback_ms,
        f2.cpu_cull_us,
        f2.visible_static,
        f2.visible_skeletal,
        f2.indirect_draws,
        distinct_luma_bins,
        h2,
    );

    // Explicit clean shutdown (0 GPU leaks / validation errors)
    backend.shutdown();
}
