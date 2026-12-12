use super::*;

fn approx(a: f32, b: f32, eps: f32) {
    assert!((a - b).abs() <= eps, "{a} vs {b}");
}

#[test]
fn exact_bit_decoders() {
    approx(f16_to_f32(0x3c00), 1.0, 0.0);
    approx(f16_to_f32(0xc000), -2.0, 0.0);
    approx(f16_to_f32(0x0001), 5.960_464_5e-8, 1e-12);
    assert!(f16_to_f32(0x7c00).is_infinite() && f16_to_f32(0x7e00).is_nan());
    assert_eq!((f32_to_f16(1.0), f32_to_f16(0.5)), (0x3c00, 0x3800));
    let c = r11g11b10_to_rgb((0x3c0u32 << 21) | (0x3c0u32 << 10) | 0x1c0);
    assert_eq!(c, [1.0, 1.0, 0.5]);
    approx(r11g11b10_to_rgb(1 << 21)[0], 2f32.powi(-20), 1e-12);
    assert_eq!(r10g10b10a2_to_rgba(0xffff_ffff), [1.0, 1.0, 1.0, 1.0]);
    let c = r10g10b10a2_to_rgba((3u32 << 30) | (512 << 20) | (256 << 10) | 128);
    approx(c[0], 512.0 / 1023.0, 1e-7);
    approx(c[2], 128.0 / 1023.0, 1e-7);
}

#[test]
fn log_meta_decode_and_film() {
    for x in [0.01f32, 0.18, 1.0, 16.0, 40.0] {
        assert!((log_to_lin(lin_to_log(x)) - x).abs() / x < 1e-5, "x={x}");
    }
    let m = parse_meta_json(r#"{"dxgi_format":10,"width":1920,"height":1080,"row_pitch":15360}"#).unwrap();
    assert_eq!((m.width, m.row_pitch, m.bytes_per_pixel), (1920, 15360, 8));
    let mut raw = vec![0u8; 20];
    raw[0..2].copy_from_slice(&f32_to_f16(1.0).to_le_bytes());
    raw[8..10].copy_from_slice(&f32_to_f16(2.0).to_le_bytes());
    let meta = RawMeta {
        dxgi_format: 10,
        width: 2,
        height: 1,
        depth: 1,
        row_pitch: 20,
        slice_pitch: 20,
        bytes_per_pixel: 8,
    };
    let px = decode_raw(&raw, &meta).unwrap();
    approx(px[1][0], 2.0, 0.0);
    let pp = parse_film_settings_json(r#"{"FilmSlope":0.9}"#);
    approx(pp.film_slope, 0.9, 0.0);
    let a = film_tonemap([0.01, 0.02, 0.03], &pp);
    let b = film_tonemap([10.0, 10.0, 10.0], &pp);
    assert!(a[0] < b[0] && b[0] <= 1.0);
    for c in film_tonemap([0.0; 3], &pp) {
        approx(c, 0.0, 1e-6);
    }
}

/// Exact UE5.8 spline tables: neutral anchors measured from the captured
/// shader constants (grey 0.18 -> 0.10406, 1.0 -> 0.62432 linear out).
#[test]
fn ue5_exact_neutral_anchors() {
    let pp = FilmSettings::default();
    for (grey, expect) in [(0.01f32, 0.000994f32), (0.18, 0.10406), (1.0, 0.62432)] {
        let out = film_tonemap([grey; 3], &pp);
        for c in out {
            approx(c, expect, 0.0015);
        }
    }
    // Monotonic neutral ramp; linear out exceeds 1.0 slightly past white
    // (stage-2 extension slope keeps rising; clamped by the sRGB encode).
    let mut prev = 0.0f32;
    let mut x = 1e-4f32;
    while x <= 64.0 {
        let v = film_tonemap([x; 3], &pp)[1];
        assert!(v >= prev && v <= 1.05, "x={x} v={v} prev={prev}");
        prev = v;
        x *= 1.35;
    }
}

#[test]
fn scorer_self_test() {
    let img = vec![128u8; 16 * 16 * 4];
    let s = score_images(&img, &img.clone(), 16, 16).unwrap();
    assert_eq!(s.mean_de, 0.0);
    approx(s.ssim, 1.0, 1e-6);
    let s = score_images(&vec![0u8; 16 * 16 * 4], &vec![255u8; 16 * 16 * 4], 16, 16).unwrap();
    approx(s.mean_de, 100.0, 0.5);
    assert!(!s.gate_pass());
    // Residual report: identical images -> zero bias; uniform +10 offset -> +10/255 bias.
    let r = residual_report(&img, &img, 16, 16).unwrap();
    assert_eq!(r.bias_rgb, [0.0; 3]);
    let bright: Vec<u8> = img.iter().map(|v| v.saturating_add(10)).collect();
    let r = residual_report(&bright, &img, 16, 16).unwrap();
    for c in r.bias_rgb {
        approx(c, 10.0 / 255.0, 1e-6);
    }
    assert_eq!(r.bucket_counts.iter().sum::<u32>(), 16 * 16);
}

#[test]
fn gpu_matches_cpu_reference() {
    let (w, h) = (64u32, 48u32);
    let mut hdr = Vec::with_capacity((w * h) as usize);
    for y in 0..h {
        for x in 0..w {
            let (u, v) = (x as f32 / w as f32, y as f32 / h as f32);
            // Smooth gradient + checker detail (real SceneColor is textured, not flat).
            let det = if (x + y) % 2 == 0 { 1.35 } else { 0.65 };
            hdr.push([u * 8.0 * det, v * 4.0 * det, (u + v) * 2.0 * det, 1.0]);
        }
    }
    let lut = build_lut(&FilmSettings::default(), LutEncoding::Ue5Log);
    // GPU uploads Rgba16Float textures: compare against the same f16-quantized inputs.
    let q = |v: f32| f16_to_f32(f32_to_f16(v));
    let hdr_q: Vec<[f32; 4]> = hdr.iter().map(|p| p.map(|c| q(c))).collect();
    let lut_q: Vec<f32> = lut.iter().map(|v| q(*v)).collect();
    let cpu = apply_lut_cpu(&hdr_q, &lut_q, LutEncoding::Ue5Log, 1.0, false);
    match run_lut_gpu(&hdr, w, h, &lut, LutEncoding::Ue5Log, 1.0, false) {
        Ok(gpu) => {
            let (mut ndiff, mut maxd) = (0u32, 0i32);
            for (a, b) in cpu.iter().zip(&gpu) {
                let d = (*a as i32 - *b as i32).abs();
                if d > 0 {
                    ndiff += 1;
                }
                maxd = maxd.max(d);
            }
            eprintln!(
                "gpu-vs-cpu byte diffs: {} / {} channels differ, max={}",
                ndiff,
                cpu.len(),
                maxd
            );
            let s = score_images(&cpu, &gpu, w, h).unwrap();
            assert!(
                s.mean_de < 0.10 && s.ssim > 0.9999,
                "mean_de={} ssim={}",
                s.mean_de,
                s.ssim
            );
        }
        Err(e) => eprintln!("SKIP gpu test (no Vulkan adapter): {e}"),
    }
}
