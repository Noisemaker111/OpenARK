//! Deterministic byte-level visual parity verifier (`SSIM`, `CIELAB ΔE`, `Laplacian HF` texture sharpness,
//! `Sobel` structural edge correlation, contrast/luma/chroma drift, shift-invariant color-histogram
//! similarity, and worst-64×64 tile localization).
//!
//! Rayon-parallelized over rows, regions, and 64×64 tiles with precomputed `RefParityCache` (~15 ms on 1080p!).
//! Replaces subjective PNG eyeballing with objective, reproducible byte math directly over RGBA buffers.

use std::fmt::Write as _;

use rayon::prelude::*;

#[derive(Debug, Clone, Copy)]
pub struct RegionBox {
    pub name: &'static str,
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

/// Canonical `TheIsland_WP` semantic regions matching the live beach spawn camera.
pub const ISLAND_REGIONS: &[RegionBox] = &[
    RegionBox {
        name: "all",
        x0: 0.00,
        y0: 0.00,
        x1: 1.00,
        y1: 1.00,
    },
    RegionBox {
        name: "sky_clouds",
        x0: 0.15,
        y0: 0.00,
        x1: 0.85,
        y1: 0.28,
    },
    RegionBox {
        name: "obelisk",
        x0: 0.45,
        y0: 0.08,
        x1: 0.55,
        y1: 0.34,
    },
    RegionBox {
        name: "rocks_L",
        x0: 0.00,
        y0: 0.34,
        x1: 0.34,
        y1: 0.68,
    },
    RegionBox {
        name: "trees_R",
        x0: 0.36,
        y0: 0.18,
        x1: 1.00,
        y1: 0.48,
    },
    RegionBox {
        name: "water",
        x0: 0.38,
        y0: 0.48,
        x1: 0.96,
        y1: 0.62,
    },
    RegionBox {
        name: "beach_shadow",
        x0: 0.15,
        y0: 0.62,
        x1: 0.85,
        y1: 0.84,
    },
    RegionBox {
        name: "hands_1p",
        x0: 0.14,
        y0: 0.78,
        x1: 0.84,
        y1: 1.00,
    },
];

#[derive(Debug, Clone)]
pub struct RegionParity {
    pub name: String,
    pub ssim: f64,
    pub delta_e: f64,
    pub hf_ratio: f64,
    pub edge_corr: f64,
    pub contrast_ratio: f64,
    pub luma_delta: f64,
    pub chroma_ratio: f64,
    /// Shift-invariant color-palette similarity: `1.0 - Jensen-Shannon divergence` (bits, `0.0..=1.0`)
    /// between soft 4×4×4 RGB histograms. `1.0` = identical palette (any pixel permutation / cloud drift).
    pub hist_sim: f64,
    pub mae_rgb: f64,
    pub score_100: f64,
    pub diagnosis: &'static str,
}

#[derive(Debug, Clone)]
pub struct WorstTile {
    pub x: u32,
    pub y: u32,
    pub region: &'static str,
    pub ssim: f64,
    pub delta_e: f64,
    pub hf_ratio: f64,
    pub edge_corr: f64,
    pub luma_delta: f64,
    pub diagnosis: &'static str,
}

#[derive(Debug, Clone)]
pub struct ParityReport {
    pub width: u32,
    pub height: u32,
    pub regions: Vec<RegionParity>,
    pub worst_tiles: Vec<WorstTile>,
}

/// Precomputed reference image planes (computed ONCE per reference image, reused across hot-reloads!).
pub struct RefParityCache {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub luma: Vec<f32>,
    pub sobel: Vec<f32>,
    pub lap: Vec<f32>,
    /// Precomputed CIELAB `(L*, a*, b*)` per pixel for zero-redundant Lab math in hot loops.
    pub lab: Vec<[f32; 3]>,
    pub lut: [f32; 256],
}

#[inline]
pub(super) fn srgb_to_linear_u8(c: u8) -> f32 {
    let x = f32::from(c) / 255.0;
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
pub(super) fn lab_f(t: f32) -> f32 {
    const EPS: f32 = 216.0 / 24389.0;
    const KAPPA: f32 = 24389.0 / 27.0;
    if t > EPS {
        t.cbrt()
    } else {
        (KAPPA * t + 16.0) / 116.0
    }
}

#[inline]
pub(super) fn rgb_to_lab_f32(r: u8, g: u8, b: u8, lut: &[f32; 256]) -> [f32; 3] {
    let rl = lut[r as usize];
    let gl = lut[g as usize];
    let bl = lut[b as usize];
    let x = (0.4124564 * rl + 0.3575761 * gl + 0.1804375 * bl) / 0.95047;
    let y = 0.2126729 * rl + 0.7151522 * gl + 0.0721750 * bl;
    let z = (0.0193339 * rl + 0.1191920 * gl + 0.9503041 * bl) / 1.08883;
    let fx = lab_f(x);
    let fy = lab_f(y);
    let fz = lab_f(z);
    [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}

pub(super) fn classify_diagnosis(
    ssim: f64,
    delta_e: f64,
    hf_ratio: f64,
    edge_corr: f64,
    luma_delta: f64,
    contrast_ratio: f64,
) -> &'static str {
    if hf_ratio < 0.55 {
        "BLURRY_OR_UNTEXTURED"
    } else if edge_corr < 0.22 && ssim < 0.45 {
        "MISALIGNED_OR_MISSING_GEO"
    } else if luma_delta.abs() > 26.0 {
        if luma_delta > 0.0 {
            "OVEREXPOSED_OR_MISSING_SHADOW"
        } else {
            "UNDEREXPOSED_OR_CRUSHED"
        }
    } else if delta_e > 22.0 {
        "COLOR_OR_LIGHTING_MISMATCH"
    } else if contrast_ratio < 0.62 || contrast_ratio > 1.55 {
        "CONTRAST_RANGE_MISMATCH"
    } else if hf_ratio > 1.65 {
        "NOISY_OR_OVERSHARPENED"
    } else if ssim < 0.55 {
        "STRUCTURAL_DRIFT"
    } else {
        "CLOSE_MATCH"
    }
}

/// Soft (triangular-kernel) 4-bins-per-channel RGB histogram: 64 bins total.
/// Splatting each channel onto its two neighbouring bins keeps `hist_sim` smooth under small
/// color/exposure drift instead of jumping at hard bin edges, while a pixel permutation
/// (drifting clouds, swaying fronds) leaves the distribution exactly unchanged.
pub(super) const HIST_BINS_PER_CHANNEL: usize = 4;
pub(super) const HIST_BINS: usize = HIST_BINS_PER_CHANNEL * HIST_BINS_PER_CHANNEL * HIST_BINS_PER_CHANNEL;

#[inline]
pub(super) fn hist_axis(v: u8) -> [(usize, f64); 2] {
    let x = f64::from(v) / 255.0 * (HIST_BINS_PER_CHANNEL - 1) as f64;
    let lo = (x.floor() as usize).min(HIST_BINS_PER_CHANNEL - 2);
    let frac = (x - lo as f64).clamp(0.0, 1.0);
    [(lo, 1.0 - frac), (lo + 1, frac)]
}

#[inline]
pub(super) fn hist_splat(hist: &mut [f64; HIST_BINS], r: u8, g: u8, b: u8) {
    for (ri, rw) in hist_axis(r) {
        for (gi, gw) in hist_axis(g) {
            for (bi, bw) in hist_axis(b) {
                hist[(ri * HIST_BINS_PER_CHANNEL + gi) * HIST_BINS_PER_CHANNEL + bi] += rw * gw * bw;
            }
        }
    }
}

/// Palette similarity `1.0 - JSD(p || q)` (Jensen-Shannon divergence in bits, `0.0..=1.0`).
/// Identical palettes score exactly `1.0`; disjoint palettes approach `0.0`.
/// Shift-invariant by construction: only the color multiset matters, never pixel positions.
pub(super) fn histogram_similarity(got: &[f64; HIST_BINS], refer: &[f64; HIST_BINS]) -> f64 {
    let got_total: f64 = got.iter().sum();
    let ref_total: f64 = refer.iter().sum();
    if got_total <= 0.0 || ref_total <= 0.0 {
        return if got_total <= 0.0 && ref_total <= 0.0 { 1.0 } else { 0.0 };
    }
    let mut jsd = 0.0f64;
    for i in 0..HIST_BINS {
        let p = got[i] / got_total;
        let q = refer[i] / ref_total;
        let m = 0.5 * (p + q);
        if p > 0.0 {
            jsd += 0.5 * p * (p / m).log2();
        }
        if q > 0.0 {
            jsd += 0.5 * q * (q / m).log2();
        }
    }
    (1.0 - jsd).clamp(0.0, 1.0)
}

pub(super) fn composite_score(
    ssim: f64,
    delta_e: f64,
    hf_ratio: f64,
    edge_corr: f64,
    contrast_ratio: f64,
    luma_delta: f64,
    chroma_ratio: f64,
    hist_sim: f64,
) -> f64 {
    let s_ssim = ssim.clamp(0.0, 1.0);
    let s_de = (1.0 - (delta_e / 45.0)).clamp(0.0, 1.0);
    let s_hf = (1.0 - (hf_ratio.max(0.05).ln().abs() / 1.2)).clamp(0.0, 1.0);
    let s_edge = edge_corr.clamp(0.0, 1.0);
    let s_con = (1.0 - (contrast_ratio.max(0.05).ln().abs() / 0.9)).clamp(0.0, 1.0);
    // Exposure and saturation were previously measured (`luma_delta` / `chroma_ratio`) but weighted
    // at exactly `0.00`, so grey-ing out warm sandstone or darkening by -60 luma barely moved the score.
    let s_luma = (1.0 - (luma_delta.abs() / 64.0)).clamp(0.0, 1.0);
    let s_chroma = (1.0 - (chroma_ratio.max(0.05).ln().abs() / 0.85)).clamp(0.0, 1.0);
    // Shift-invariant palette term: only 0.28 of the score is pixel-position-locked (`s_ssim` +
    // `s_edge`, down from 0.49), so drifting clouds / swaying fronds cannot collapse a
    // palette-matched sky, while `s_hist` still catches a wrong-but-aligned palette.
    let s_hist = hist_sim.clamp(0.0, 1.0);
    (0.20 * s_ssim
        + 0.18 * s_de
        + 0.10 * s_hf
        + 0.08 * s_edge
        + 0.06 * s_con
        + 0.12 * s_luma
        + 0.12 * s_chroma
        + 0.14 * s_hist)
        * 100.0
}

pub(super) fn compute_luma_plane_par(rgba: &[u8], n: usize) -> Vec<f32> {
    let mut out = vec![0.0f32; n];
    out.par_chunks_mut(4096).enumerate().for_each(|(ci, chunk)| {
        let base = ci * 4096;
        for (j, slot) in chunk.iter_mut().enumerate() {
            let bi = (base + j) * 4;
            *slot = 0.299 * rgba[bi] as f32 + 0.587 * rgba[bi + 1] as f32 + 0.114 * rgba[bi + 2] as f32;
        }
    });
    out
}

pub(super) fn compute_sobel_and_lap_par(luma: &[f32], w: usize, h: usize) -> (Vec<f32>, Vec<f32>) {
    let mut sobel = vec![0.0f32; w * h];
    let mut lap = vec![0.0f32; w * h];
    if w < 3 || h < 3 {
        return (sobel, lap);
    }
    sobel
        .par_chunks_mut(w)
        .zip(lap.par_chunks_mut(w))
        .enumerate()
        .for_each(|(y, (s_row, l_row))| {
            if y == 0 || y + 1 >= h {
                return;
            }
            let row_m = (y - 1) * w;
            let row_0 = y * w;
            let row_p = (y + 1) * w;
            for x in 1..(w - 1) {
                let tl = luma[row_m + x - 1];
                let tc = luma[row_m + x];
                let tr = luma[row_m + x + 1];
                let ml = luma[row_0 + x - 1];
                let mc = luma[row_0 + x];
                let mr = luma[row_0 + x + 1];
                let bl = luma[row_p + x - 1];
                let bc = luma[row_p + x];
                let br = luma[row_p + x + 1];
                let gx = -tl + tr - 2.0 * ml + 2.0 * mr - bl + br;
                let gy = -tl - 2.0 * tc - tr + bl + 2.0 * bc + br;
                s_row[x] = (gx * gx + gy * gy).sqrt();
                l_row[x] = (4.0 * mc - tc - bc - ml - mr).abs();
            }
        });
    (sobel, lap)
}

impl RefParityCache {
    pub fn from_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Self {
        let w = width as usize;
        let h = height as usize;
        let n = w * h;
        assert!(rgba.len() >= n * 4);
        let mut lut = [0.0f32; 256];
        for (i, slot) in lut.iter_mut().enumerate() {
            *slot = srgb_to_linear_u8(i as u8);
        }
        let luma = compute_luma_plane_par(&rgba, n);
        let ((sobel, lap), lab) = rayon::join(
            || compute_sobel_and_lap_par(&luma, w, h),
            || {
                let mut lab = vec![[0.0f32; 3]; n];
                lab.par_chunks_mut(4096).enumerate().for_each(|(ci, chunk)| {
                    let base = ci * 4096;
                    for (j, slot) in chunk.iter_mut().enumerate() {
                        let bi = (base + j) * 4;
                        *slot = rgb_to_lab_f32(rgba[bi], rgba[bi + 1], rgba[bi + 2], &lut);
                    }
                });
                lab
            },
        );
        Self {
            width,
            height,
            rgba,
            luma,
            sobel,
            lap,
            lab,
            lut,
        }
    }
}

mod metrics;

#[cfg(test)]
mod tests;

pub use metrics::{analyze_parity, analyze_parity_cached, build_parity_diff_contact_sheet, delta_e_heatmap_rgb};
