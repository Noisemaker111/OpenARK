//! Whole-frame and 8x8-tile evaluation orchestration for `E010`.

use super::metrics::{
    build_srgb_lut, compute_ssim_region, jensen_shannon_divergence, metrics_all_finite, validate_image,
    validate_thresholds, ImagePlanes,
};
use super::*;

/// Evaluates whole-frame and 8x8 tile pixel differentials (plus optional baseline non-regression).
pub fn evaluate_pixel_diff(input: &PixelDiffInput) -> Result<PixelDiffReport, String> {
    validate_thresholds(&input.thresholds)?;
    validate_image(&input.native, "native")?;
    validate_image(&input.vulkan, "vulkan")?;
    if let Some((_, bimg)) = &input.baseline {
        validate_image(bimg, "baseline")?;
    }
    if input.native.width != input.vulkan.width || input.native.height != input.vulkan.height {
        return Err(format!(
            "PNG dimension mismatch: native={}x{} vs vulkan={}x{}",
            input.native.width, input.native.height, input.vulkan.width, input.vulkan.height
        ));
    }
    if let Some((bpath, bimg)) = &input.baseline {
        if bimg.width != input.native.width || bimg.height != input.native.height {
            return Err(format!(
                "baseline PNG dimension mismatch: native={}x{} vs baseline `{bpath}`={}x{}",
                input.native.width, input.native.height, bimg.width, bimg.height
            ));
        }
    }

    let lut = build_srgb_lut();
    let native_planes = ImagePlanes::from_image(&input.native, &lut);
    let vulkan_planes = ImagePlanes::from_image(&input.vulkan, &lut);

    let (whole_frame, mut tiles) = compare_planes(&native_planes, &vulkan_planes, &input.thresholds);
    // Fail closed rather than emit a report whose NaN metric would compare
    // false against every threshold and read as PASS downstream.
    if !metrics_all_finite(&whole_frame) || !tiles.iter().all(|t| metrics_all_finite(&t.metrics)) {
        return Err("non-finite pixel-diff metric computed for native vs vulkan".to_string());
    }

    let whole_frame_failures = eval_frame_failures(&whole_frame, &input.thresholds);

    let baseline = if let Some((bpath, bimg)) = &input.baseline {
        let base_planes = ImagePlanes::from_image(bimg, &lut);
        let (base_frame, base_tiles) = compare_planes(&native_planes, &base_planes, &input.thresholds);
        if !metrics_all_finite(&base_frame) || !base_tiles.iter().all(|t| metrics_all_finite(&t.metrics)) {
            return Err("non-finite pixel-diff metric computed for native vs baseline".to_string());
        }
        let regressions = evaluate_baseline_regressions(&whole_frame, &tiles, &base_frame, &base_tiles);
        Some(BaselineComparison {
            baseline_path: bpath.clone(),
            delta_e_mean_change: whole_frame.delta_e_mean - base_frame.delta_e_mean,
            delta_e_p95_change: whole_frame.delta_e_p95 - base_frame.delta_e_p95,
            ssim_change: whole_frame.ssim - base_frame.ssim,
            luma_hist_jsd_change: whole_frame.luma_hist_jsd - base_frame.luma_hist_jsd,
            chroma_hist_jsd_change: whole_frame.chroma_hist_jsd - base_frame.chroma_hist_jsd,
            hf_ratio_error_change: (whole_frame.hf_ratio - 1.0).abs() - (base_frame.hf_ratio - 1.0).abs(),
            highlight_clip_delta_abs_change: whole_frame.highlight_clip_delta_pct.abs()
                - base_frame.highlight_clip_delta_pct.abs(),
            baseline_frame: base_frame,
            regressions,
        })
    } else {
        None
    };

    let failing_tile_count = tiles.iter().filter(|t| t.failed).count();
    let mut worst_tiles = tiles.clone();
    worst_tiles.sort_by(|a, b| {
        b.failed
            .cmp(&a.failed)
            .then_with(|| {
                b.severity_score
                    .partial_cmp(&a.severity_score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.row.cmp(&b.row))
            .then_with(|| a.col.cmp(&b.col))
    });
    worst_tiles.truncate(12);

    // Keep full tiles sorted deterministically by (row, col).
    tiles.sort_by_key(|t| (t.row, t.col));

    Ok(PixelDiffReport {
        native_path: input.native_path.clone(),
        vulkan_path: input.vulkan_path.clone(),
        width: input.native.width,
        height: input.native.height,
        grid: [GRID_COLS, GRID_ROWS],
        whole_frame,
        whole_frame_failures,
        failing_tile_count,
        worst_tiles,
        tiles,
        baseline,
    })
}

fn compare_planes(
    native: &ImagePlanes,
    vulkan: &ImagePlanes,
    thresholds: &PixelDiffThresholds,
) -> (RegionMetrics, Vec<TileDiffReport>) {
    let w = native.w;
    let h = native.h;
    let whole_frame = eval_region(native, vulkan, 0, 0, w, h);

    let mut tiles = Vec::with_capacity(GRID_COLS * GRID_ROWS);
    for row in 0..GRID_ROWS {
        let y0 = (row * h) / GRID_ROWS;
        let y1 = ((row + 1) * h) / GRID_ROWS;
        for col in 0..GRID_COLS {
            let x0 = (col * w) / GRID_COLS;
            let x1 = ((col + 1) * w) / GRID_COLS;
            if x1 <= x0 || y1 <= y0 {
                continue;
            }
            let metrics = eval_region(native, vulkan, x0, y0, x1, y1);
            let failure_reasons = eval_tile_failures(&metrics, thresholds);
            let failed = !failure_reasons.is_empty();
            let severity_score = tile_severity_score(&metrics);
            tiles.push(TileDiffReport {
                col,
                row,
                x0: x0 as u32,
                y0: y0 as u32,
                x1: x1 as u32,
                y1: y1 as u32,
                metrics,
                failed,
                failure_reasons,
                severity_score,
            });
        }
    }

    (whole_frame, tiles)
}

fn eval_region(
    native: &ImagePlanes,
    vulkan: &ImagePlanes,
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
) -> RegionMetrics {
    let w = native.w;
    let count = (x1 - x0) * (y1 - y0);
    let mut delta_es = Vec::with_capacity(count);
    let mut de_sum = 0.0f64;
    let mut de_max = 0.0f64;
    let mut luma_nat_sum = 0.0f64;
    let mut luma_vk_sum = 0.0f64;
    let mut lap_nat_sq = 0.0f64;
    let mut lap_vk_sq = 0.0f64;
    let mut hi_nat = 0usize;
    let mut hi_vk = 0usize;

    let mut luma_hist_nat = [0u64; HIST_BINS];
    let mut luma_hist_vk = [0u64; HIST_BINS];
    let mut chroma_hist_nat = [0u64; HIST_BINS];
    let mut chroma_hist_vk = [0u64; HIST_BINS];

    for y in y0..y1 {
        let row = y * w;
        for x in x0..x1 {
            let idx = row + x;
            let [l1, a1, b1] = native.lab[idx];
            let [l2, a2, b2] = vulkan.lab[idx];
            let dl = f64::from(l1 - l2);
            let da = f64::from(a1 - a2);
            let db = f64::from(b1 - b2);
            let de = (dl * dl + da * da + db * db).sqrt();
            de_sum += de;
            if de > de_max {
                de_max = de;
            }
            delta_es.push(de as f32);

            let yn = f64::from(native.luma[idx]);
            let yv = f64::from(vulkan.luma[idx]);
            luma_nat_sum += yn;
            luma_vk_sum += yv;

            let ln = f64::from(native.lap[idx]);
            let lv = f64::from(vulkan.lap[idx]);
            lap_nat_sq += ln * ln;
            lap_vk_sq += lv * lv;

            if native.highlight[idx] {
                hi_nat += 1;
            }
            if vulkan.highlight[idx] {
                hi_vk += 1;
            }

            let lb_n = ((yn / 256.0) * (HIST_BINS as f64)).clamp(0.0, (HIST_BINS - 1) as f64) as usize;
            let lb_v = ((yv / 256.0) * (HIST_BINS as f64)).clamp(0.0, (HIST_BINS - 1) as f64) as usize;
            luma_hist_nat[lb_n] += 1;
            luma_hist_vk[lb_v] += 1;

            let cb_n = ((f64::from(native.chroma[idx]) / 130.0) * (HIST_BINS as f64)).clamp(0.0, (HIST_BINS - 1) as f64)
                as usize;
            let cb_v = ((f64::from(vulkan.chroma[idx]) / 130.0) * (HIST_BINS as f64)).clamp(0.0, (HIST_BINS - 1) as f64)
                as usize;
            chroma_hist_nat[cb_n] += 1;
            chroma_hist_vk[cb_v] += 1;
        }
    }

    let n_f64 = (count.max(1)) as f64;
    let delta_e_mean = de_sum / n_f64;
    let delta_e_p95 = if delta_es.is_empty() {
        0.0
    } else {
        let p95_idx = ((delta_es.len() - 1) * 95) / 100;
        let (_, nth, _) = delta_es.select_nth_unstable_by(p95_idx, |a, b| a.total_cmp(b));
        f64::from(*nth)
    };

    let hf_native = (lap_nat_sq / n_f64).sqrt();
    let hf_vulkan = (lap_vk_sq / n_f64).sqrt();
    let hf_ratio = if hf_native > 1e-3 {
        (hf_vulkan / hf_native).clamp(0.0, 10.0)
    } else if hf_vulkan <= 1e-3 {
        1.0
    } else {
        5.0
    };

    let luma_mean_delta = (luma_vk_sum - luma_nat_sum) / n_f64;
    let highlight_clip_native_pct = (hi_nat as f64) * 100.0 / n_f64;
    let highlight_clip_vulkan_pct = (hi_vk as f64) * 100.0 / n_f64;
    let highlight_clip_delta_pct = highlight_clip_vulkan_pct - highlight_clip_native_pct;

    let luma_hist_jsd = jensen_shannon_divergence(&luma_hist_nat, &luma_hist_vk);
    let chroma_hist_jsd = jensen_shannon_divergence(&chroma_hist_nat, &chroma_hist_vk);
    let ssim = compute_ssim_region(&native.luma, &vulkan.luma, w, x0, y0, x1, y1);

    RegionMetrics {
        delta_e_mean,
        delta_e_p95,
        delta_e_max: de_max,
        ssim,
        luma_hist_jsd,
        chroma_hist_jsd,
        hf_ratio,
        hf_native,
        hf_vulkan,
        luma_mean_delta,
        highlight_clip_native_pct,
        highlight_clip_vulkan_pct,
        highlight_clip_delta_pct,
    }
}

fn eval_frame_failures(m: &RegionMetrics, t: &PixelDiffThresholds) -> Vec<String> {
    let mut reasons = Vec::new();
    // Every comparison is paired with an explicit finiteness check: a NaN
    // metric would otherwise make `>`/`<` false and silently PASS.
    if !m.delta_e_mean.is_finite() || m.delta_e_mean > t.max_frame_delta_e_mean {
        reasons.push(format!(
            "deltaE_mean={:.2} > {:.2}",
            m.delta_e_mean, t.max_frame_delta_e_mean
        ));
    }
    if !m.delta_e_p95.is_finite() || m.delta_e_p95 > t.max_frame_delta_e_p95 {
        reasons.push(format!(
            "deltaE_p95={:.2} > {:.2}",
            m.delta_e_p95, t.max_frame_delta_e_p95
        ));
    }
    if !m.ssim.is_finite() || m.ssim < t.min_frame_ssim {
        reasons.push(format!("ssim={:.4} < {:.2}", m.ssim, t.min_frame_ssim));
    }
    if !m.luma_hist_jsd.is_finite() || m.luma_hist_jsd > t.max_frame_luma_hist_jsd {
        reasons.push(format!(
            "luma_jsd={:.4} > {:.2}",
            m.luma_hist_jsd, t.max_frame_luma_hist_jsd
        ));
    }
    if !m.chroma_hist_jsd.is_finite() || m.chroma_hist_jsd > t.max_frame_chroma_hist_jsd {
        reasons.push(format!(
            "chroma_jsd={:.4} > {:.2}",
            m.chroma_hist_jsd, t.max_frame_chroma_hist_jsd
        ));
    }
    if !m.hf_ratio.is_finite() {
        reasons.push(format!("HFx={:.3}x non-finite", m.hf_ratio));
    } else if m.hf_ratio < t.min_frame_hf_ratio {
        reasons.push(format!(
            "HFx={:.3}x < {:.2}x (blurry/missing detail)",
            m.hf_ratio, t.min_frame_hf_ratio
        ));
    } else if m.hf_ratio > t.max_frame_hf_ratio {
        reasons.push(format!(
            "HFx={:.3}x > {:.2}x (noisy/oversharpened)",
            m.hf_ratio, t.max_frame_hf_ratio
        ));
    }
    if !m.highlight_clip_delta_pct.is_finite()
        || m.highlight_clip_delta_pct.abs() > t.max_frame_highlight_clip_delta_pct
    {
        reasons.push(format!(
            "highlight_clip_delta={:+.2}pp (|delta| > {:.2}pp; nat={:.2}% vk={:.2}%)",
            m.highlight_clip_delta_pct,
            t.max_frame_highlight_clip_delta_pct,
            m.highlight_clip_native_pct,
            m.highlight_clip_vulkan_pct
        ));
    }
    if !m.luma_mean_delta.is_finite() || m.luma_mean_delta.abs() > t.max_frame_luma_mean_delta {
        reasons.push(format!(
            "luma_mean_delta={:+.2} (|delta| > {:.1}; exposure shift)",
            m.luma_mean_delta, t.max_frame_luma_mean_delta
        ));
    }
    reasons
}

fn eval_tile_failures(m: &RegionMetrics, t: &PixelDiffThresholds) -> Vec<String> {
    let mut reasons = Vec::new();
    // Same fail-closed rule as whole-frame: NaN must never compare PASS.
    if !m.delta_e_mean.is_finite() || m.delta_e_mean > t.max_tile_delta_e_mean {
        reasons.push(format!(
            "deltaE_mean={:.2}>{:.1}",
            m.delta_e_mean, t.max_tile_delta_e_mean
        ));
    }
    if !m.delta_e_p95.is_finite() || m.delta_e_p95 > t.max_tile_delta_e_p95 {
        reasons.push(format!("deltaE_p95={:.2}>{:.1}", m.delta_e_p95, t.max_tile_delta_e_p95));
    }
    if !m.ssim.is_finite() || m.ssim < t.min_tile_ssim {
        reasons.push(format!("ssim={:.4}<{:.2}", m.ssim, t.min_tile_ssim));
    }
    if !m.luma_hist_jsd.is_finite() || m.luma_hist_jsd > t.max_tile_luma_hist_jsd {
        reasons.push(format!(
            "luma_jsd={:.4}>{:.2}",
            m.luma_hist_jsd, t.max_tile_luma_hist_jsd
        ));
    }
    if !m.chroma_hist_jsd.is_finite() || m.chroma_hist_jsd > t.max_tile_chroma_hist_jsd {
        reasons.push(format!(
            "chroma_jsd={:.4}>{:.2}",
            m.chroma_hist_jsd, t.max_tile_chroma_hist_jsd
        ));
    }
    if !m.hf_ratio.is_finite() {
        reasons.push(format!("HFx={:.3}x non-finite", m.hf_ratio));
    } else if m.hf_ratio < t.min_tile_hf_ratio {
        reasons.push(format!("HFx={:.3}x<{:.2}x(blurry)", m.hf_ratio, t.min_tile_hf_ratio));
    } else if m.hf_ratio > t.max_tile_hf_ratio {
        reasons.push(format!("HFx={:.3}x>{:.2}x(noisy)", m.hf_ratio, t.max_tile_hf_ratio));
    }
    if !m.highlight_clip_delta_pct.is_finite() || m.highlight_clip_delta_pct.abs() > t.max_tile_highlight_clip_delta_pct
    {
        reasons.push(format!(
            "highlight_blowout={:+.2}pp(nat={:.2}%,vk={:.2}%)",
            m.highlight_clip_delta_pct, m.highlight_clip_native_pct, m.highlight_clip_vulkan_pct
        ));
    }
    if !m.luma_mean_delta.is_finite() || m.luma_mean_delta.abs() > t.max_tile_luma_mean_delta {
        reasons.push(format!("exposure_delta={:+.1}", m.luma_mean_delta));
    }
    reasons
}

fn tile_severity_score(m: &RegionMetrics) -> f64 {
    // A NaN/inf input must sort as maximally severe, never vanish into NaN
    // sort keys (partial_cmp falls back to Equal and hides the worst tile).
    if !metrics_all_finite(m) {
        return f64::MAX;
    }
    let s_de = m.delta_e_mean * 1.6 + m.delta_e_p95 * 0.4;
    let s_ssim = (1.0 - m.ssim).max(0.0) * 45.0;
    let s_hist = (m.luma_hist_jsd + m.chroma_hist_jsd) * 60.0;
    let s_hf = m.hf_ratio.max(0.05).ln().abs() * 20.0;
    let s_clip = m.highlight_clip_delta_pct.abs() * 1.5;
    let s_exp = m.luma_mean_delta.abs() * 0.35;
    let total = s_de + s_ssim + s_hist + s_hf + s_clip + s_exp;
    if total.is_finite() {
        total
    } else {
        f64::MAX
    }
}

/// `cur` metric regressed vs `base` when it is non-finite, or exceeds
/// `base + margin`. A NaN `cur` with a finite `base` must fail closed;
/// a NaN `base` alone cannot prove regression (handled by caller finiteness gate).
fn worse_higher(cur: f64, base: f64, margin: f64) -> bool {
    !cur.is_finite() || (base.is_finite() && cur > base + margin)
}
fn worse_lower(cur: f64, base: f64, margin: f64) -> bool {
    !cur.is_finite() || (base.is_finite() && cur < base - margin)
}
fn hf_err(v: f64) -> f64 {
    // NaN/inf hf_ratio -> infinite error (maximally regressed), never 0.
    if !v.is_finite() {
        f64::INFINITY
    } else {
        v.max(0.05).ln().abs()
    }
}

fn evaluate_baseline_regressions(
    cur_frame: &RegionMetrics,
    cur_tiles: &[TileDiffReport],
    base_frame: &RegionMetrics,
    base_tiles: &[TileDiffReport],
) -> Vec<BaselineRegression> {
    let mut regs = Vec::new();

    if worse_higher(cur_frame.delta_e_mean, base_frame.delta_e_mean, 0.5) {
        regs.push(BaselineRegression {
            scope: "whole_frame".to_string(),
            reason: format!(
                "deltaE_mean regressed {:.2} -> {:.2} ({:+.2})",
                base_frame.delta_e_mean,
                cur_frame.delta_e_mean,
                cur_frame.delta_e_mean - base_frame.delta_e_mean
            ),
            severity_score: (cur_frame.delta_e_mean - base_frame.delta_e_mean) * 10.0,
        });
    }
    if worse_lower(cur_frame.ssim, base_frame.ssim, 0.01) {
        regs.push(BaselineRegression {
            scope: "whole_frame".to_string(),
            reason: format!(
                "ssim regressed {:.4} -> {:.4} ({:+.4})",
                base_frame.ssim,
                cur_frame.ssim,
                cur_frame.ssim - base_frame.ssim
            ),
            severity_score: (base_frame.ssim - cur_frame.ssim) * 100.0,
        });
    }
    if worse_higher(cur_frame.luma_hist_jsd, base_frame.luma_hist_jsd, 0.01) {
        regs.push(BaselineRegression {
            scope: "whole_frame".to_string(),
            reason: format!(
                "luma_jsd regressed {:.4} -> {:.4}",
                base_frame.luma_hist_jsd, cur_frame.luma_hist_jsd
            ),
            severity_score: (cur_frame.luma_hist_jsd - base_frame.luma_hist_jsd) * 120.0,
        });
    }
    if worse_higher(cur_frame.chroma_hist_jsd, base_frame.chroma_hist_jsd, 0.01) {
        regs.push(BaselineRegression {
            scope: "whole_frame".to_string(),
            reason: format!(
                "chroma_jsd regressed {:.4} -> {:.4}",
                base_frame.chroma_hist_jsd, cur_frame.chroma_hist_jsd
            ),
            severity_score: (cur_frame.chroma_hist_jsd - base_frame.chroma_hist_jsd) * 120.0,
        });
    }
    let cur_hf_err = hf_err(cur_frame.hf_ratio);
    let base_hf_err = hf_err(base_frame.hf_ratio);
    if cur_hf_err > base_hf_err + 0.08 {
        regs.push(BaselineRegression {
            scope: "whole_frame".to_string(),
            reason: format!(
                "HFx regressed {:.3}x -> {:.3}x",
                base_frame.hf_ratio, cur_frame.hf_ratio
            ),
            severity_score: (cur_hf_err - base_hf_err) * 60.0,
        });
    }
    if worse_higher(
        cur_frame.highlight_clip_delta_pct.abs(),
        base_frame.highlight_clip_delta_pct.abs(),
        0.5,
    ) {
        regs.push(BaselineRegression {
            scope: "whole_frame".to_string(),
            reason: format!(
                "highlight_clip_delta regressed {:+.2}pp -> {:+.2}pp",
                base_frame.highlight_clip_delta_pct, cur_frame.highlight_clip_delta_pct
            ),
            severity_score: (cur_frame.highlight_clip_delta_pct.abs() - base_frame.highlight_clip_delta_pct.abs())
                * 8.0,
        });
    }

    for (cur, base) in cur_tiles.iter().zip(base_tiles.iter()) {
        let mut tile_regs = Vec::new();
        let mut score = 0.0_f64;
        if worse_higher(cur.metrics.delta_e_mean, base.metrics.delta_e_mean, 2.0) {
            let d = cur.metrics.delta_e_mean - base.metrics.delta_e_mean;
            tile_regs.push(format!(
                "deltaE_mean {:.2}->{:.2} (+{d:.2})",
                base.metrics.delta_e_mean, cur.metrics.delta_e_mean
            ));
            score += d * 3.0;
        }
        if worse_lower(cur.metrics.ssim, base.metrics.ssim, 0.05) {
            let d = base.metrics.ssim - cur.metrics.ssim;
            tile_regs.push(format!(
                "ssim {:.4}->{:.4} (-{d:.4})",
                base.metrics.ssim, cur.metrics.ssim
            ));
            score += d * 60.0;
        }
        if worse_higher(
            cur.metrics.highlight_clip_delta_pct.abs(),
            base.metrics.highlight_clip_delta_pct.abs(),
            2.0,
        ) {
            let d = cur.metrics.highlight_clip_delta_pct.abs() - base.metrics.highlight_clip_delta_pct.abs();
            tile_regs.push(format!(
                "highlight_clip {:+.2}pp->{:+.2}pp",
                base.metrics.highlight_clip_delta_pct, cur.metrics.highlight_clip_delta_pct
            ));
            score += d * 2.5;
        }
        let c_hf = hf_err(cur.metrics.hf_ratio);
        let b_hf = hf_err(base.metrics.hf_ratio);
        if c_hf > b_hf + 0.20 {
            tile_regs.push(format!(
                "HFx {:.3}x->{:.3}x",
                base.metrics.hf_ratio, cur.metrics.hf_ratio
            ));
            score += (c_hf - b_hf) * 30.0;
        }
        if !tile_regs.is_empty() {
            regs.push(BaselineRegression {
                scope: cur.locator(),
                reason: tile_regs.join(", "),
                severity_score: score,
            });
        }
    }

    // Non-finite severity (from non-finite inputs) must sort first, not hide.
    for r in &mut regs {
        if !r.severity_score.is_finite() {
            r.severity_score = f64::MAX;
        }
    }
    regs.sort_by(|a, b| {
        b.severity_score
            .partial_cmp(&a.severity_score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.scope.cmp(&b.scope))
    });
    regs
}
