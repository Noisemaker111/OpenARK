#![forbid(unsafe_code)]

use ark_render_lint::fixtures::clean_strict_1to1_scene_fixture;
use ark_render_lint::pixel_diff::{evaluate_pixel_diff, PixelDiffInput, PixelDiffThresholds, RgbImage};
use ark_render_lint::report::format_human_report;
use ark_render_lint::rules::lint_strict_audit;

fn make_textured_image(w: u32, h: u32) -> RgbImage {
    let mut rgb = vec![0u8; (w as usize) * (h as usize) * 3];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 3) as usize;
            let checker = (((x / 4) + (y / 4)) % 2) as u8;
            let r = (40 + (x * 140 / w.max(1)) as u8).saturating_add(checker * 28);
            let g = (50 + (y * 120 / h.max(1)) as u8).saturating_add(checker * 20);
            let b = (60 + (((x + y) * 80) / (w + h).max(1)) as u8).saturating_add(checker * 16);
            rgb[idx] = r;
            rgb[idx + 1] = g;
            rgb[idx + 2] = b;
        }
    }
    RgbImage::from_rgb(w, h, rgb).unwrap()
}

fn solid_image(w: u32, h: u32, v: u8) -> RgbImage {
    RgbImage::from_rgb(w, h, vec![v; (w as usize) * (h as usize) * 3]).unwrap()
}

fn pixel_input(native: RgbImage, vulkan: RgbImage) -> PixelDiffInput {
    PixelDiffInput {
        native_path: "nat.png".to_string(),
        vulkan_path: "vk.png".to_string(),
        native,
        vulkan,
        baseline: None,
        thresholds: PixelDiffThresholds::default(),
    }
}

#[test]
fn e010_detects_blurry_tile_blown_out_obelisk_and_baseline_regression() {
    let native = make_textured_image(128, 128);

    // 1. Round-trip pure-Rust PNG encode/decode.
    let tmp = std::env::temp_dir().join("ark-render-lint-e010-tests");
    std::fs::create_dir_all(&tmp).unwrap();
    let nat_path = tmp.join("nat.png");
    let vk_path = tmp.join("vk.png");
    let base_path = tmp.join("base.png");
    std::fs::write(&nat_path, native.to_png_bytes().unwrap()).unwrap();

    // 2. Construct a Vulkan image with:
    //    - Tile (2, 1) [32..48, 16..32]: blown-out obelisk emissive (pure white 255,255,255)
    //    - Tile (5, 6) [80..96, 96..112]: blurred shadow/surface (average color of the tile -> HFx ~ 0)
    //    - Tile (6, 2) [96..112, 32..48]: noisy static (high-frequency salt-and-pepper -> HFx >> 1.65)
    let mut vulkan = native.clone();
    for y in 16..32 {
        for x in 32..48 {
            let idx = ((y * 128 + x) * 3) as usize;
            vulkan.rgb[idx] = 255;
            vulkan.rgb[idx + 1] = 255;
            vulkan.rgb[idx + 2] = 255;
        }
    }
    // Smooth blur over [78..98, 94..114] (including 2px margin so tile boundary has no artificial step)
    let mut sum_rgb = [0u64; 3];
    let mut cnt = 0u64;
    for y in 94..114 {
        for x in 78..98 {
            let idx = ((y * 128 + x) * 3) as usize;
            sum_rgb[0] += u64::from(native.rgb[idx]);
            sum_rgb[1] += u64::from(native.rgb[idx + 1]);
            sum_rgb[2] += u64::from(native.rgb[idx + 2]);
            cnt += 1;
        }
    }
    let avg = [
        (sum_rgb[0] / cnt) as u8,
        (sum_rgb[1] / cnt) as u8,
        (sum_rgb[2] / cnt) as u8,
    ];
    for y in 94..114 {
        for x in 78..98 {
            let idx = ((y * 128 + x) * 3) as usize;
            vulkan.rgb[idx] = avg[0];
            vulkan.rgb[idx + 1] = avg[1];
            vulkan.rgb[idx + 2] = avg[2];
        }
    }
    for y in 32..48 {
        for x in 96..112 {
            let idx = ((y * 128 + x) * 3) as usize;
            let noise = if (x + y) % 2 == 0 { 90i32 } else { -90i32 };
            for c in 0..3 {
                vulkan.rgb[idx + c] = (i32::from(native.rgb[idx + c]) + noise).clamp(0, 255) as u8;
            }
        }
    }
    std::fs::write(&vk_path, vulkan.to_png_bytes().unwrap()).unwrap();
    // Baseline matches native cleanly -> vulkan must trigger baseline_regression!
    std::fs::write(&base_path, native.to_png_bytes().unwrap()).unwrap();

    let p_in = PixelDiffInput::from_paths(&nat_path, &vk_path, Some(&base_path)).unwrap();
    let report = evaluate_pixel_diff(&p_in).unwrap();
    assert_eq!(report.width, 128);
    assert_eq!(report.height, 128);
    assert_eq!(report.tiles.len(), 64);
    assert!(report.failing_tile_count >= 3);

    let obelisk_tile = report.tiles.iter().find(|t| t.col == 2 && t.row == 1).unwrap();
    assert!(obelisk_tile.failed);
    assert!(
        obelisk_tile.metrics.highlight_clip_delta_pct > 90.0,
        "expected highlight blowout in tile(2,1), got {}",
        obelisk_tile.metrics.highlight_clip_delta_pct
    );
    assert!(obelisk_tile
        .failure_reasons
        .iter()
        .any(|r| r.contains("highlight_blowout")));

    let shadow_tile = report.tiles.iter().find(|t| t.col == 5 && t.row == 6).unwrap();
    assert!(shadow_tile.failed);
    assert!(
        shadow_tile.metrics.hf_ratio < 0.25,
        "expected low HFx blur in tile(5,6), got {}",
        shadow_tile.metrics.hf_ratio
    );
    assert!(shadow_tile.failure_reasons.iter().any(|r| r.contains("blurry")));

    let noisy_tile = report.tiles.iter().find(|t| t.col == 6 && t.row == 2).unwrap();
    assert!(noisy_tile.failed);
    assert!(
        noisy_tile.metrics.hf_ratio > 2.0,
        "expected high HFx noise in tile(6,2), got {}",
        noisy_tile.metrics.hf_ratio
    );
    assert!(noisy_tile.failure_reasons.iter().any(|r| r.contains("noisy")));

    let base = report.baseline.as_ref().unwrap();
    assert!(!base.regressions.is_empty());

    let strict = clean_strict_1to1_scene_fixture();
    let res = lint_strict_audit(&strict, Some(&p_in));
    assert_eq!(res.error_count, 1);
    assert_eq!(res.diagnostics[0].code, "E010");
    let human = format_human_report(&res);
    assert!(human.contains("tile(2, 1) [32..48, 16..32]"));
    assert!(human.contains("tile(6, 2) [96..112, 32..48]"));
    assert!(human.contains("baseline_regression"));

    let _ = std::fs::remove_dir_all(&tmp);
}

// =============================================================================
// Individual Warning Tests (W001–W006) & Catalog Test (16 rules)
// =============================================================================

#[test]
fn e010_rejects_zero_size_truncated_and_mismatched_images_without_panicking() {
    // Hand-built 0x0 (pub fields bypass from_rgb): previously scored as a
    // perfect match (empty region => delta 0, SSIM 1.0). Must Err, not PASS.
    let zero = RgbImage {
        width: 0,
        height: 0,
        rgb: Vec::new(),
    };
    let err = evaluate_pixel_diff(&pixel_input(zero.clone(), zero)).unwrap_err();
    assert!(err.contains("zero"), "zero-size must fail closed: {err}");

    // Truncated buffer (pub fields): previously panicked indexing img.rgb.
    let truncated = RgbImage {
        width: 4,
        height: 4,
        rgb: vec![0u8; 10],
    };
    let err = evaluate_pixel_diff(&pixel_input(truncated, solid_image(4, 4, 0))).unwrap_err();
    assert!(err.contains("does not match"), "truncated buffer must Err: {err}");

    // Dimension mismatch (including baseline) must Err, never compare.
    let err = evaluate_pixel_diff(&pixel_input(solid_image(8, 8, 0), solid_image(16, 16, 0))).unwrap_err();
    assert!(err.contains("dimension mismatch"), "{err}");
    let mut with_bad_baseline = pixel_input(solid_image(16, 16, 7), solid_image(16, 16, 7));
    with_bad_baseline.baseline = Some(("base.png".to_string(), solid_image(8, 8, 7)));
    let err = evaluate_pixel_diff(&with_bad_baseline).unwrap_err();
    assert!(err.contains("baseline PNG dimension mismatch"), "{err}");
}

#[test]
fn e010_rejects_non_finite_thresholds_instead_of_silently_passing() {
    // NaN threshold: `metric > NaN` is always false => unconditional PASS.
    // +Inf minimum SSIM bound: `ssim < Inf` is always true (always FAIL) —
    // either way a non-finite gate config is malformed and must Err.
    for mutate in [
        (|t: &mut PixelDiffThresholds| t.max_frame_delta_e_mean = f64::NAN) as fn(&mut _),
        (|t: &mut PixelDiffThresholds| t.min_frame_ssim = f64::INFINITY),
        (|t: &mut PixelDiffThresholds| t.max_tile_hf_ratio = f64::NEG_INFINITY),
        (|t: &mut PixelDiffThresholds| t.min_tile_ssim = f64::NAN),
    ] {
        let mut input = pixel_input(make_textured_image(32, 32), make_textured_image(32, 32));
        mutate(&mut input.thresholds);
        // Identical images: with finite thresholds this PASSES, proving the
        // Err below comes from the threshold gate, not image divergence.
        let err = evaluate_pixel_diff(&input).unwrap_err();
        assert!(err.contains("non-finite E010 threshold"), "{err}");
    }
}

#[test]
fn e010_identical_tiny_images_pass_with_finite_metrics() {
    // Sub-8x8 regions exercise the SSIM fallback and empty-tile skipping.
    for (w, h) in [(1u32, 1u32), (4, 4), (7, 7), (8, 8), (3, 5)] {
        let img = make_textured_image(w, h);
        let report = evaluate_pixel_diff(&pixel_input(img.clone(), img)).unwrap();
        assert!(
            !report.has_failures(),
            "{w}x{h} identical must PASS: {:?}",
            report.whole_frame
        );
        let m = &report.whole_frame;
        assert_eq!(m.delta_e_mean, 0.0, "{w}x{h}");
        assert_eq!(m.ssim, 1.0, "{w}x{h}");
        for v in [
            m.delta_e_mean,
            m.delta_e_p95,
            m.delta_e_max,
            m.ssim,
            m.luma_hist_jsd,
            m.chroma_hist_jsd,
            m.hf_ratio,
            m.hf_native,
            m.hf_vulkan,
            m.luma_mean_delta,
            m.highlight_clip_delta_pct,
        ] {
            assert!(v.is_finite(), "{w}x{h} metric must be finite, got {v}");
        }
        assert!(report
            .tiles
            .iter()
            .all(|t| t.metrics.ssim.is_finite() && t.metrics.hf_ratio.is_finite()));
    }
}

#[test]
fn e010_inverted_and_solid_color_shift_always_fail() {
    // All-black vs all-white: maximal luma/chroma divergence.
    let report = evaluate_pixel_diff(&pixel_input(solid_image(64, 64, 0), solid_image(64, 64, 255))).unwrap();
    assert!(report.has_failures(), "black vs white must fail E010");
    assert!(
        report.whole_frame.delta_e_mean > 50.0,
        "deltaE={}",
        report.whole_frame.delta_e_mean
    );
    assert!(report.whole_frame.ssim < 0.5, "ssim={}", report.whole_frame.ssim);

    // Photometric inversion of a textured frame.
    let native = make_textured_image(64, 64);
    let mut inverted = native.clone();
    for b in &mut inverted.rgb {
        *b = 255 - *b;
    }
    let report = evaluate_pixel_diff(&pixel_input(native, inverted)).unwrap();
    assert!(report.has_failures(), "inverted image must fail E010");
    assert!(report.whole_frame.delta_e_mean.is_finite() && report.whole_frame.hf_ratio.is_finite());
}

#[test]
fn e010_metrics_are_monotonic_identical_zero_shifted_positive() {
    let native = make_textured_image(64, 64);
    let identical = evaluate_pixel_diff(&pixel_input(native.clone(), native.clone())).unwrap();
    assert_eq!(identical.whole_frame.delta_e_mean, 0.0);
    assert_eq!(identical.whole_frame.hf_ratio, 1.0);

    let mut shifted = native.clone();
    for b in &mut shifted.rgb {
        *b = b.saturating_add(30);
    }
    let shifted_r = evaluate_pixel_diff(&pixel_input(native.clone(), shifted)).unwrap();
    assert!(shifted_r.whole_frame.delta_e_mean > 0.0, "shift must raise deltaE");

    let mut inverted = native.clone();
    for b in &mut inverted.rgb {
        *b = 255 - *b;
    }
    let inverted_r = evaluate_pixel_diff(&pixel_input(native, inverted)).unwrap();
    assert!(
        inverted_r.whole_frame.delta_e_mean > shifted_r.whole_frame.delta_e_mean,
        "inversion ({}) must diverge more than small shift ({})",
        inverted_r.whole_frame.delta_e_mean,
        shifted_r.whole_frame.delta_e_mean
    );
}
