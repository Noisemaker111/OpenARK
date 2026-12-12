use super::*;

fn make_textured_image(w: u32, h: u32, shift_x: i32, blur: bool, tint_r: i32) -> Vec<u8> {
    let mut img = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let sx = (x as i32 + shift_x).clamp(0, w as i32 - 1) as u32;
            let base = if sx > w / 2 { 190 } else { 70 };
            let detail = if blur {
                0
            } else {
                ((((sx * 37) ^ (y * 73)) & 31) as i32) * 3 - 45
            };
            let r = (base + detail + tint_r).clamp(0, 255) as u8;
            let g = (base + detail).clamp(0, 255) as u8;
            let b = (base + detail - tint_r / 2).clamp(0, 255) as u8;
            let i = ((y * w + x) * 4) as usize;
            img[i] = r;
            img[i + 1] = g;
            img[i + 2] = b;
            img[i + 3] = 255;
        }
    }
    img
}

/// Warm, saturated, textured image (channels well separated, every channel `> 60` so a
/// `-60` luma darkening never clamps) for the scoring property tests below.
fn make_colorful_image(w: u32, h: u32) -> Vec<u8> {
    let mut img = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let detail = ((((x * 37) ^ (y * 73)) & 31) as i32) * 3 - 45;
            let r = (175 + (x as i32 * 40) / w as i32 + detail).clamp(0, 255) as u8;
            let g = (115 + (y as i32 * 70) / h as i32 + detail / 2).clamp(0, 255) as u8;
            let b = (95 + ((x + y) as i32 * 30) / (w + h) as i32 + detail / 3).clamp(0, 255) as u8;
            let i = ((y * w + x) * 4) as usize;
            img[i] = r;
            img[i + 1] = g;
            img[i + 2] = b;
            img[i + 3] = 255;
        }
    }
    img
}

/// Smooth blue-sky / white-cloud blobs. `shift_x` wrap-shifts the SOURCE sampling, i.e. a pure
/// pixel permutation (identical palette, displaced clouds). `wrong_palette` keeps the exact
/// same cloud geometry aligned but swaps in a magenta/orange palette.
fn make_cloud_sky(w: u32, h: u32, shift_x: i32, wrong_palette: bool) -> Vec<u8> {
    const CENTERS: [(f32, f32, f32); 4] = [
        (16.0, 14.0, 13.0),
        (42.0, 26.0, 11.0),
        (24.0, 46.0, 12.0),
        (52.0, 50.0, 9.0),
    ];
    let (sky, cloud) = if wrong_palette {
        ([222.0, 92.0, 52.0], [246.0, 214.0, 78.0])
    } else {
        ([64.0, 128.0, 218.0], [242.0, 246.0, 250.0])
    };
    let mut img = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let sx = (x as i32 + shift_x).rem_euclid(w as i32);
            let mut c = 0.0f32;
            for &(cx, cy, cr) in &CENTERS {
                let d = ((sx as f32 - cx).powi(2) + (y as f32 - cy).powi(2)).sqrt();
                let t = (1.0 - d / cr).clamp(0.0, 1.0);
                c = c.max(t * t * (3.0 - 2.0 * t));
            }
            let detail = ((((sx as u32 * 29) ^ (y * 41)) & 15) as i32 - 7) as f32;
            let i = ((y * w + x) * 4) as usize;
            for ch in 0..3 {
                img[i + ch] = (sky[ch] + (cloud[ch] - sky[ch]) * c + detail).clamp(0.0, 255.0) as u8;
            }
            img[i + 3] = 255;
        }
    }
    img
}

fn overall_score(got: &[u8], refer: &[u8]) -> RegionParity {
    analyze_parity(64, 64, got, refer, &ISLAND_REGIONS[..1])
        .overall()
        .unwrap()
        .clone()
}

#[test]
fn identical_images_score_perfect_parity() {
    let img = make_textured_image(64, 64, 0, false, 0);
    let rep = analyze_parity(64, 64, &img, &img, &ISLAND_REGIONS[..1]);
    let all = rep.overall().unwrap();
    assert!((all.ssim - 1.0).abs() < 1e-6);
    assert!(all.delta_e < 1e-6);
    assert!((all.hf_ratio - 1.0).abs() < 1e-6);
    assert!((all.edge_corr - 1.0).abs() < 1e-6);
    assert!((all.score_100 - 100.0).abs() < 1e-4);
    assert_eq!(all.diagnosis, "CLOSE_MATCH");
}

#[test]
fn blurred_smooth_surface_is_caught_by_hf_ratio() {
    let ref_img = make_textured_image(64, 64, 0, false, 0);
    let smooth_img = make_textured_image(64, 64, 0, true, 0);
    let rep = analyze_parity(64, 64, &smooth_img, &ref_img, &ISLAND_REGIONS[..1]);
    let all = rep.overall().unwrap();
    assert!(all.hf_ratio < 0.30, "expected low HF ratio, got {}", all.hf_ratio);
    assert_eq!(all.diagnosis, "BLURRY_OR_UNTEXTURED");
}

#[test]
fn color_shifted_image_is_caught_by_delta_e() {
    let ref_img = make_textured_image(64, 64, 0, false, 0);
    let tinted_img = make_textured_image(64, 64, 0, false, 70);
    let rep = analyze_parity(64, 64, &tinted_img, &ref_img, &ISLAND_REGIONS[..1]);
    let all = rep.overall().unwrap();
    assert!(all.delta_e > 22.0, "expected high delta_e, got {}", all.delta_e);
    assert_eq!(all.diagnosis, "COLOR_OR_LIGHTING_MISMATCH");
}

#[test]
fn diff_contact_sheet_builds_three_panels_and_amplifies_delta_e() {
    let ref_img = make_textured_image(64, 64, 0, false, 0);
    let tinted_img = make_textured_image(64, 64, 0, false, 70);
    let cache = RefParityCache::from_rgba(64, 64, ref_img.clone());

    // Identical -> dark navy heatmap on panel 2
    let rep_same = analyze_parity_cached(&cache, &ref_img, &ISLAND_REGIONS[..1]);
    let (sw, sh, sheet_same) = build_parity_diff_contact_sheet(&cache, &ref_img, &rep_same, 2);
    assert_eq!(sw, 32 * 3 + 8);
    assert_eq!(sh, 32);
    assert_eq!(sheet_same.len(), (sw * sh * 4) as usize);
    let hm_same = &sheet_same[((16 * sw + 32 * 2 + 8 + 16) * 4) as usize..][..3];
    assert_eq!(hm_same, &[8, 12, 24]);

    // Strongly shifted -> warm/hot heatmap on panel 2
    let rep_diff = analyze_parity_cached(&cache, &tinted_img, &ISLAND_REGIONS[..1]);
    let (_, _, sheet_diff) = build_parity_diff_contact_sheet(&cache, &tinted_img, &rep_diff, 2);
    let hm_diff = &sheet_diff[((16 * sw + 32 * 2 + 8 + 16) * 4) as usize..][..3];
    assert!(
        hm_diff[0] > 150,
        "expected hot ΔE heatmap pixel on shifted image, got {:?}",
        hm_diff
    );
}

#[test]
fn identical_image_scores_100() {
    let img = make_colorful_image(64, 64);
    let all = overall_score(&img, &img);
    assert!(
        (all.score_100 - 100.0).abs() < 1e-4,
        "identical scored {}",
        all.score_100
    );
    assert!((all.hist_sim - 1.0).abs() < 1e-9, "identical hist_sim {}", all.hist_sim);
    assert!((all.luma_delta).abs() < 1e-9);
    assert!((all.chroma_ratio - 1.0).abs() < 1e-6);
}

#[test]
fn desaturating_to_grey_strictly_drops_score_by_at_least_12pp() {
    let refer = make_colorful_image(64, 64);
    let mut grey = refer.clone();
    for px in grey.chunks_exact_mut(4) {
        let luma = (0.299 * f32::from(px[0]) + 0.587 * f32::from(px[1]) + 0.114 * f32::from(px[2])).round() as u8;
        px[0] = luma;
        px[1] = luma;
        px[2] = luma;
    }
    let identical = overall_score(&refer, &refer);
    let desat = overall_score(&grey, &refer);
    assert!(desat.chroma_ratio < 0.15, "grey chroma_ratio {}", desat.chroma_ratio);
    assert!(
        identical.score_100 - desat.score_100 >= 12.0,
        "desaturation drop {:.2}pp < 12pp (identical={:.2} desat={:.2} chroma={:.3} hist_sim={:.3} dE={:.1})",
        identical.score_100 - desat.score_100,
        identical.score_100,
        desat.score_100,
        desat.chroma_ratio,
        desat.hist_sim,
        desat.delta_e
    );
}

#[test]
fn darkening_luma_by_60_strictly_drops_score_by_at_least_15pp() {
    let refer = make_colorful_image(64, 64);
    let mut dark = refer.clone();
    for px in dark.chunks_exact_mut(4) {
        for ch in px[..3].iter_mut() {
            *ch = ch.saturating_sub(60);
        }
    }
    let identical = overall_score(&refer, &refer);
    let darkened = overall_score(&dark, &refer);
    assert!(
        darkened.luma_delta < -55.0,
        "expected ~-60 luma_delta, got {}",
        darkened.luma_delta
    );
    assert!(
        identical.score_100 - darkened.score_100 >= 15.0,
        "darkening drop {:.2}pp < 15pp (identical={:.2} darkened={:.2} dLuma={:.1} hist_sim={:.3} dE={:.1})",
        identical.score_100 - darkened.score_100,
        identical.score_100,
        darkened.score_100,
        darkened.luma_delta,
        darkened.hist_sim,
        darkened.delta_e
    );
}

#[test]
fn linear_blend_toward_reference_is_monotonically_increasing() {
    let refer = make_colorful_image(64, 64);
    // Start far away on every axis the score measures: desaturated and darkened.
    let mut base = refer.clone();
    for px in base.chunks_exact_mut(4) {
        let luma = ((0.299 * f32::from(px[0]) + 0.587 * f32::from(px[1]) + 0.114 * f32::from(px[2])).round() - 40.0)
            .clamp(0.0, 255.0) as u8;
        px[0] = luma;
        px[1] = luma;
        px[2] = luma;
    }
    let mut scores = Vec::new();
    for t in [0.0f32, 0.25, 0.5, 0.75, 1.0] {
        let mut got = base.clone();
        for ((gpx, bpx), rpx) in got
            .chunks_exact_mut(4)
            .zip(base.chunks_exact(4))
            .zip(refer.chunks_exact(4))
        {
            for ch in 0..3 {
                gpx[ch] = (f32::from(bpx[ch]) * (1.0 - t) + f32::from(rpx[ch]) * t).round() as u8;
            }
        }
        scores.push(overall_score(&got, &refer).score_100);
    }
    for pair in scores.windows(2) {
        assert!(pair[1] > pair[0], "blend score not strictly increasing: {scores:?}");
    }
    assert!((scores[4] - 100.0).abs() < 1e-4, "t=1.0 must be identical: {scores:?}");
}

#[test]
fn shifted_clouds_with_matching_palette_outscore_wrong_color_aligned_image() {
    let refer = make_cloud_sky(64, 64, 0, false);
    let shifted = make_cloud_sky(64, 64, 4, false);
    let wrong = make_cloud_sky(64, 64, 0, true);
    let shifted_parity = overall_score(&shifted, &refer);
    let wrong_parity = overall_score(&wrong, &refer);
    assert!(
        shifted_parity.hist_sim > 0.99,
        "wrap-shifted palette must be (near-)identical, hist_sim={}",
        shifted_parity.hist_sim
    );
    assert!(
        shifted_parity.score_100 > wrong_parity.score_100,
        "palette-matched shifted clouds ({:.2}, hist={:.3}) must outscore wrong-color aligned ({:.2}, hist={:.3})",
        shifted_parity.score_100,
        shifted_parity.hist_sim,
        wrong_parity.score_100,
        wrong_parity.hist_sim
    );
}
