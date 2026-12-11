//! Per-pixel planes, validation, and color/SSIM metric math for `E010`.

use super::*;

/// Precomputed per-pixel luminance, Laplacian high-frequency, and CIELAB planes for an image.
pub(super) struct ImagePlanes {
    pub(super) w: usize,
    pub(super) h: usize,
    pub(super) luma: Vec<f32>,
    pub(super) lap: Vec<f32>,
    pub(super) lab: Vec<[f32; 3]>,
    pub(super) chroma: Vec<f32>,
    pub(super) highlight: Vec<bool>,
}

impl ImagePlanes {
    pub(super) fn from_image(img: &RgbImage, srgb_lut: &[f64; 256]) -> Self {
        let w = img.width as usize;
        let h = img.height as usize;
        let n = w * h;
        let mut luma = vec![0.0f32; n];
        let mut lab = vec![[0.0f32; 3]; n];
        let mut chroma = vec![0.0f32; n];
        let mut highlight = vec![false; n];

        for i in 0..n {
            let bi = i * 3;
            let r = img.rgb[bi];
            let g = img.rgb[bi + 1];
            let b = img.rgb[bi + 2];
            let y = 0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b);
            luma[i] = y;
            let c_lab = rgb_to_lab(r, g, b, srgb_lut);
            lab[i] = c_lab;
            chroma[i] = (c_lab[1] * c_lab[1] + c_lab[2] * c_lab[2]).sqrt();
            highlight[i] = r >= HIGHLIGHT_RGB_CLIP
                || g >= HIGHLIGHT_RGB_CLIP
                || b >= HIGHLIGHT_RGB_CLIP
                || y >= HIGHLIGHT_LUMA_CLIP;
        }

        let mut lap = vec![0.0f32; n];
        if w >= 3 && h >= 3 {
            for y in 1..(h - 1) {
                let r_m = (y - 1) * w;
                let r_0 = y * w;
                let r_p = (y + 1) * w;
                for x in 1..(w - 1) {
                    let c = luma[r_0 + x];
                    let v = (4.0 * c - luma[r_m + x] - luma[r_p + x] - luma[r_0 + x - 1] - luma[r_0 + x + 1]).abs();
                    lap[r_0 + x] = v;
                }
            }
        }

        Self {
            w,
            h,
            luma,
            lap,
            lab,
            chroma,
            highlight,
        }
    }
}

/// Validates one image bypassing `RgbImage::from_rgb` (its fields are pub, so a
/// caller can hand-build a `0x0` or truncated image that `ImagePlanes` would
/// otherwise panic on — or, for `0x0`, silently score as a perfect match).
pub(super) fn validate_image(img: &RgbImage, label: &str) -> Result<(), String> {
    if img.width == 0 || img.height == 0 {
        return Err(format!(
            "invalid zero image dimensions for {label}: {}x{}",
            img.width, img.height
        ));
    }
    let expected = (img.width as usize)
        .checked_mul(img.height as usize)
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(|| format!("image dimensions overflow for {label}"))?;
    if img.rgb.len() != expected {
        return Err(format!(
            "RGB buffer length {} does not match {label} {}x{}x3 ({expected})",
            img.rgb.len(),
            img.width,
            img.height
        ));
    }
    Ok(())
}

/// Every threshold must be finite: a `NaN`/`±Inf` threshold silently disables
/// its comparison (`x > NaN` and `x < Inf`-minimum are always false), which
/// would turn `E010` into an unconditional PASS.
pub(super) fn validate_thresholds(t: &PixelDiffThresholds) -> Result<(), String> {
    let fields: [(&str, f64); 18] = [
        ("max_frame_delta_e_mean", t.max_frame_delta_e_mean),
        ("max_frame_delta_e_p95", t.max_frame_delta_e_p95),
        ("min_frame_ssim", t.min_frame_ssim),
        ("max_frame_luma_hist_jsd", t.max_frame_luma_hist_jsd),
        ("max_frame_chroma_hist_jsd", t.max_frame_chroma_hist_jsd),
        ("min_frame_hf_ratio", t.min_frame_hf_ratio),
        ("max_frame_hf_ratio", t.max_frame_hf_ratio),
        (
            "max_frame_highlight_clip_delta_pct",
            t.max_frame_highlight_clip_delta_pct,
        ),
        ("max_frame_luma_mean_delta", t.max_frame_luma_mean_delta),
        ("max_tile_delta_e_mean", t.max_tile_delta_e_mean),
        ("max_tile_delta_e_p95", t.max_tile_delta_e_p95),
        ("min_tile_ssim", t.min_tile_ssim),
        ("max_tile_luma_hist_jsd", t.max_tile_luma_hist_jsd),
        ("max_tile_chroma_hist_jsd", t.max_tile_chroma_hist_jsd),
        ("min_tile_hf_ratio", t.min_tile_hf_ratio),
        ("max_tile_hf_ratio", t.max_tile_hf_ratio),
        ("max_tile_highlight_clip_delta_pct", t.max_tile_highlight_clip_delta_pct),
        ("max_tile_luma_mean_delta", t.max_tile_luma_mean_delta),
    ];
    for (name, v) in fields {
        if !v.is_finite() {
            return Err(format!("non-finite E010 threshold `{name}`={v}"));
        }
    }
    Ok(())
}

pub(super) fn metrics_all_finite(m: &RegionMetrics) -> bool {
    m.delta_e_mean.is_finite()
        && m.delta_e_p95.is_finite()
        && m.delta_e_max.is_finite()
        && m.ssim.is_finite()
        && m.luma_hist_jsd.is_finite()
        && m.chroma_hist_jsd.is_finite()
        && m.hf_ratio.is_finite()
        && m.hf_native.is_finite()
        && m.hf_vulkan.is_finite()
        && m.luma_mean_delta.is_finite()
        && m.highlight_clip_native_pct.is_finite()
        && m.highlight_clip_vulkan_pct.is_finite()
        && m.highlight_clip_delta_pct.is_finite()
}

// =============================================================================
// Color Space, Histogram Divergence & SSIM Math
// =============================================================================

pub(super) fn build_srgb_lut() -> [f64; 256] {
    let mut lut = [0.0f64; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
        let s = (i as f64) / 255.0;
        *slot = if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        };
    }
    lut
}

#[inline]
pub(super) fn lab_f(t: f64) -> f64 {
    const DELTA: f64 = 6.0 / 29.0;
    const DELTA3: f64 = DELTA * DELTA * DELTA;
    if t > DELTA3 {
        t.cbrt()
    } else {
        t / (3.0 * DELTA * DELTA) + 4.0 / 29.0
    }
}

#[inline]
pub(super) fn rgb_to_lab(r: u8, g: u8, b: u8, lut: &[f64; 256]) -> [f32; 3] {
    let rl = lut[r as usize];
    let gl = lut[g as usize];
    let bl = lut[b as usize];

    // Linear sRGB -> CIE XYZ (D65 reference white: Xn=0.95047, Yn=1.0, Zn=1.08883)
    let x = (0.412_456_4 * rl + 0.357_576_1 * gl + 0.180_437_5 * bl) / 0.950_47;
    let y = 0.212_672_9 * rl + 0.715_152_2 * gl + 0.072_175_0 * bl;
    let z = (0.019_333_9 * rl + 0.119_192_0 * gl + 0.950_304_1 * bl) / 1.088_83;

    let fx = lab_f(x);
    let fy = lab_f(y);
    let fz = lab_f(z);

    let l = (116.0 * fy - 16.0) as f32;
    let a = (500.0 * (fx - fy)) as f32;
    let b_ch = (200.0 * (fy - fz)) as f32;
    [l, a, b_ch]
}

/// Base-2 Jensen-Shannon Divergence between two non-negative histograms (`[0.0, 1.0]`).
pub(super) fn jensen_shannon_divergence(a: &[u64; HIST_BINS], b: &[u64; HIST_BINS]) -> f64 {
    let sa: u64 = a.iter().sum();
    let sb: u64 = b.iter().sum();
    if sa == 0 || sb == 0 {
        return 0.0;
    }
    let fa = sa as f64;
    let fb = sb as f64;
    let mut jsd = 0.0f64;
    for i in 0..HIST_BINS {
        let p = (a[i] as f64) / fa;
        let q = (b[i] as f64) / fb;
        let m = 0.5 * (p + q);
        if p > 0.0 && m > 0.0 {
            jsd += 0.5 * p * (p / m).log2();
        }
        if q > 0.0 && m > 0.0 {
            jsd += 0.5 * q * (q / m).log2();
        }
    }
    jsd.clamp(0.0, 1.0)
}

/// Wang et al. (2004) luminance SSIM averaged over 8x8 blocks inside `[x0..x1, y0..y1]`.
pub(super) fn compute_ssim_region(
    luma_a: &[f32],
    luma_b: &[f32],
    w: usize,
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
) -> f64 {
    const C1: f64 = (0.01 * 255.0) * (0.01 * 255.0);
    const C2: f64 = (0.03 * 255.0) * (0.03 * 255.0);

    let mut sum = 0.0f64;
    let mut blocks = 0u64;

    let mut by = y0;
    while by + 8 <= y1 {
        let mut bx = x0;
        while bx + 8 <= x1 {
            let mut sx = 0.0f64;
            let mut sy = 0.0f64;
            let mut sxx = 0.0f64;
            let mut syy = 0.0f64;
            let mut sxy = 0.0f64;
            for dy in 0..8 {
                let row = (by + dy) * w + bx;
                for dx in 0..8 {
                    let gx = f64::from(luma_a[row + dx]);
                    let gy = f64::from(luma_b[row + dx]);
                    sx += gx;
                    sy += gy;
                    sxx += gx * gx;
                    syy += gy * gy;
                    sxy += gx * gy;
                }
            }
            let mx = sx / 64.0;
            let my = sy / 64.0;
            let vx = (sxx / 64.0 - mx * mx).max(0.0);
            let vy = (syy / 64.0 - my * my).max(0.0);
            let cov = sxy / 64.0 - mx * my;
            let num = (2.0 * mx * my + C1) * (2.0 * cov + C2);
            let den = (mx * mx + my * my + C1) * (vx + vy + C2);
            sum += if den > 1e-9 { num / den } else { 1.0 };
            blocks += 1;
            bx += 8;
        }
        by += 8;
    }

    if blocks > 0 {
        return (sum / (blocks as f64)).clamp(-1.0, 1.0);
    }

    // Fallback for sub-8px regions.
    let mut sx = 0.0f64;
    let mut sy = 0.0f64;
    let mut sxx = 0.0f64;
    let mut syy = 0.0f64;
    let mut sxy = 0.0f64;
    let mut n = 0.0f64;
    for y in y0..y1 {
        let row = y * w;
        for x in x0..x1 {
            let gx = f64::from(luma_a[row + x]);
            let gy = f64::from(luma_b[row + x]);
            sx += gx;
            sy += gy;
            sxx += gx * gx;
            syy += gy * gy;
            sxy += gx * gy;
            n += 1.0;
        }
    }
    if n <= 0.0 {
        return 1.0;
    }
    let mx = sx / n;
    let my = sy / n;
    let vx = (sxx / n - mx * mx).max(0.0);
    let vy = (syy / n - my * my).max(0.0);
    let cov = sxy / n - mx * my;
    let num = (2.0 * mx * my + C1) * (2.0 * cov + C2);
    let den = (mx * mx + my * my + C1) * (vx + vy + C2);
    if den > 1e-9 {
        (num / den).clamp(-1.0, 1.0)
    } else {
        1.0
    }
}
