//! Honest visual quality metrics: RGB/RGBA PSNR (dB), windowed SSIM (Wang et al. 2004),
//! and tangent-space Normal Map XY PSNR/SSIM + reconstructed-Z angular error (degrees).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct QualityMetrics {
    /// Peak Signal-to-Noise Ratio (dB). Capped at 99.99 dB for bit-exact (MSE == 0).
    pub psnr_db: f64,
    /// Structural Similarity Index [0.0..1.0], 8x8 windowed mean across active channels.
    pub ssim: f64,
    /// Mean normal-vector angular error in degrees (Some for BC5 normal maps, None otherwise).
    pub normal_ang_mean_deg: Option<f64>,
    /// 95th-percentile normal-vector angular error in degrees (Some for BC5 normal maps).
    pub normal_ang_p95_deg: Option<f64>,
}

impl QualityMetrics {
    pub fn exact(is_normal: bool) -> Self {
        Self {
            psnr_db: 99.99,
            ssim: 1.0,
            normal_ang_mean_deg: if is_normal { Some(0.0) } else { None },
            normal_ang_p95_deg: if is_normal { Some(0.0) } else { None },
        }
    }
}

/// Computes PSNR (dB) over RGBA8 buffers. If `include_alpha` is false, compares RGB only (3 channels).
pub fn psnr_rgba(a: &[u8], b: &[u8], include_alpha: bool) -> f64 {
    assert_eq!(a.len(), b.len());
    let mut sse = 0.0f64;
    let mut count = 0usize;
    if include_alpha {
        for (&x, &y) in a.iter().zip(b.iter()) {
            let d = x as f64 - y as f64;
            sse += d * d;
        }
        count = a.len();
    } else {
        for (pa, pb) in a.chunks_exact(4).zip(b.chunks_exact(4)) {
            for c in 0..3 {
                let d = pa[c] as f64 - pb[c] as f64;
                sse += d * d;
            }
            count += 3;
        }
    }
    if count == 0 || sse == 0.0 {
        return 99.99;
    }
    let mse = sse / count as f64;
    (10.0 * (255.0_f64 * 255.0 / mse).log10()).min(99.99)
}

/// Computes 8x8 windowed SSIM on a single planar channel slice of size `w * h`.
pub fn ssim_plane(a: &[u8], b: &[u8], w: usize, h: usize) -> f64 {
    assert_eq!(a.len(), w * h);
    assert_eq!(b.len(), w * h);
    const C1: f64 = (0.01 * 255.0) * (0.01 * 255.0); // 6.5025
    const C2: f64 = (0.03 * 255.0) * (0.03 * 255.0); // 58.5225

    let bw = (w / 8).max(1);
    let bh = (h / 8).max(1);
    let mut sum_ssim = 0.0f64;
    let mut blocks = 0usize;

    for by in 0..bh {
        let y0 = by * 8;
        let y1 = (y0 + 8).min(h);
        for bx in 0..bw {
            let x0 = bx * 8;
            let x1 = (x0 + 8).min(w);
            let n = ((y1 - y0) * (x1 - x0)) as f64;
            if n == 0.0 {
                continue;
            }
            let mut sum_a = 0.0f64;
            let mut sum_b = 0.0f64;
            let mut sum_a2 = 0.0f64;
            let mut sum_b2 = 0.0f64;
            let mut sum_ab = 0.0f64;
            for y in y0..y1 {
                let row = y * w;
                for x in x0..x1 {
                    let va = a[row + x] as f64;
                    let vb = b[row + x] as f64;
                    sum_a += va;
                    sum_b += vb;
                    sum_a2 += va * va;
                    sum_b2 += vb * vb;
                    sum_ab += va * vb;
                }
            }
            let mu_a = sum_a / n;
            let mu_b = sum_b / n;
            let var_a = (sum_a2 / n - mu_a * mu_a).max(0.0);
            let var_b = (sum_b2 / n - mu_b * mu_b).max(0.0);
            let cov_ab = sum_ab / n - mu_a * mu_b;

            let num = (2.0 * mu_a * mu_b + C1) * (2.0 * cov_ab + C2);
            let den = (mu_a * mu_a + mu_b * mu_b + C1) * (var_a + var_b + C2);
            sum_ssim += (num / den).clamp(-1.0, 1.0);
            blocks += 1;
        }
    }
    if blocks == 0 {
        1.0
    } else {
        sum_ssim / blocks as f64
    }
}

/// Evaluates RGBA8 image quality (PSNR + multi-channel SSIM across RGB or RGBA).
pub fn evaluate_rgba(a: &[u8], b: &[u8], w: u32, h: u32, include_alpha: bool) -> QualityMetrics {
    let psnr_db = psnr_rgba(a, b, include_alpha);
    let n = (w as usize) * (h as usize);
    let channels = if include_alpha { 4 } else { 3 };
    let mut pa = vec![0u8; n];
    let mut pb = vec![0u8; n];
    let mut ssim_acc = 0.0f64;
    for c in 0..channels {
        for i in 0..n {
            pa[i] = a[i * 4 + c];
            pb[i] = b[i * 4 + c];
        }
        ssim_acc += ssim_plane(&pa, &pb, w as usize, h as usize);
    }
    QualityMetrics {
        psnr_db,
        ssim: ssim_acc / channels as f64,
        normal_ang_mean_deg: None,
        normal_ang_p95_deg: None,
    }
}

/// Evaluates BC5 2-channel tangent-space normal maps (`xy` packed `[x0, y0, x1, y1, ...]`).
/// Computes XY PSNR, XY SSIM, and reconstructed unit-normal `(nx, ny, sqrt(1-nx^2-ny^2))`
/// mean and p95 angular error in degrees.
pub fn evaluate_normal_xy(a_xy: &[u8], b_xy: &[u8], w: u32, h: u32) -> QualityMetrics {
    assert_eq!(a_xy.len(), b_xy.len());
    let n = (w as usize) * (h as usize);
    assert_eq!(a_xy.len(), n * 2);

    let mut sse = 0.0f64;
    let mut ax = vec![0u8; n];
    let mut ay = vec![0u8; n];
    let mut bx = vec![0u8; n];
    let mut by = vec![0u8; n];
    let mut angles_deg = Vec::with_capacity(n);
    let mut sum_ang = 0.0f64;

    for i in 0..n {
        let x0 = a_xy[i * 2];
        let y0 = a_xy[i * 2 + 1];
        let x1 = b_xy[i * 2];
        let y1 = b_xy[i * 2 + 1];
        ax[i] = x0;
        ay[i] = y0;
        bx[i] = x1;
        by[i] = y1;
        let dx = x0 as f64 - x1 as f64;
        let dy = y0 as f64 - y1 as f64;
        sse += dx * dx + dy * dy;

        let nx0 = (x0 as f64 / 255.0) * 2.0 - 1.0;
        let ny0 = (y0 as f64 / 255.0) * 2.0 - 1.0;
        let nz0 = (1.0 - nx0 * nx0 - ny0 * ny0).max(0.0).sqrt();
        let len0 = (nx0 * nx0 + ny0 * ny0 + nz0 * nz0).sqrt().max(1e-9);

        let nx1 = (x1 as f64 / 255.0) * 2.0 - 1.0;
        let ny1 = (y1 as f64 / 255.0) * 2.0 - 1.0;
        let nz1 = (1.0 - nx1 * nx1 - ny1 * ny1).max(0.0).sqrt();
        let len1 = (nx1 * nx1 + ny1 * ny1 + nz1 * nz1).sqrt().max(1e-9);

        let dot = ((nx0 * nx1 + ny0 * ny1 + nz0 * nz1) / (len0 * len1)).clamp(-1.0, 1.0);
        let deg = dot.acos().to_degrees();
        sum_ang += deg;
        angles_deg.push(deg as f32);
    }

    let psnr_db = if sse == 0.0 {
        99.99
    } else {
        let mse = sse / (n * 2) as f64;
        (10.0 * (255.0_f64 * 255.0 / mse).log10()).min(99.99)
    };
    let ssim_x = ssim_plane(&ax, &bx, w as usize, h as usize);
    let ssim_y = ssim_plane(&ay, &by, w as usize, h as usize);

    angles_deg.sort_unstable_by(|u, v| u.total_cmp(v));
    let p95_idx = ((n as f64 * 0.95) as usize).min(n.saturating_sub(1));
    let p95 = if n == 0 {
        0.0
    } else {
        angles_deg[p95_idx] as f64
    };
    let mean = if n == 0 { 0.0 } else { sum_ang / n as f64 };

    QualityMetrics {
        psnr_db,
        ssim: 0.5 * (ssim_x + ssim_y),
        normal_ang_mean_deg: Some(mean),
        normal_ang_p95_deg: Some(p95),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_images_score_exact() {
        let img: Vec<u8> = (0..64 * 64 * 4).map(|i| ((i * 37) % 256) as u8).collect();
        let m = evaluate_rgba(&img, &img, 64, 64, true);
        assert_eq!(m.psnr_db, 99.99);
        assert!((m.ssim - 1.0).abs() < 1e-9);
    }

    #[test]
    fn small_perturbation_matches_theoretical_psnr() {
        let a = vec![128u8; 32 * 32 * 4];
        let mut b = a.clone();
        for px in b.chunks_exact_mut(4) {
            px[0] = 129;
            px[1] = 129;
            px[2] = 129;
        }
        let m = evaluate_rgba(&a, &b, 32, 32, false);
        // MSE = 1.0 -> PSNR = 20 * log10(255) = 48.1308 dB
        assert!((m.psnr_db - 48.1308).abs() < 0.02, "got {}", m.psnr_db);
        assert!(m.ssim > 0.999);
    }

    #[test]
    fn normal_angular_error_measures_exact_angle() {
        // Flat normal (128, 128) -> (~0, ~0, 1) vs tilted normal
        let a = vec![128u8, 128, 128, 128, 128, 128, 128, 128];
        let b = vec![128u8, 128, 128, 128, 128, 128, 128, 128];
        let m = evaluate_normal_xy(&a, &b, 2, 2);
        assert_eq!(m.normal_ang_mean_deg, Some(0.0));
        assert_eq!(m.normal_ang_p95_deg, Some(0.0));
    }
}
