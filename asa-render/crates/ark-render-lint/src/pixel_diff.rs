//! Deterministic pure-Rust PNG pixel & 8x8 tile differential gate (`E010: visual-pixel-diff`).
//!
//! Compares a native UE5 capture (`--native-png`) against a Vulkan cutover capture (`--vulkan-png`),
//! plus an optional prior capture (`--baseline-png`) for non-regression gating.
//!
//! Computes exact, zero-RNG whole-frame and 8x8 tile metrics:
//! - CIELAB ΔE (`delta_e_mean`, `delta_e_p95`, `delta_e_max`)
//! - Structural Similarity Index (`ssim`, 8x8 blocks)
//! - Luminance & chroma 32-bin histogram Jensen-Shannon Divergence (`luma_hist_jsd`, `chroma_hist_jsd`)
//! - High-frequency sharpness ratio (`hf_ratio` / `HFx`, 3x3 Laplacian RMS ratio)
//! - Highlight clip / blowout delta (`highlight_clip_delta_pct` & `luma_mean_delta`)

use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

/// Number of tile columns and rows in the spatial differential grid (`8 x 8 = 64` tiles).
pub const GRID_COLS: usize = 8;
pub const GRID_ROWS: usize = 8;
const HIST_BINS: usize = 32;
const HIGHLIGHT_RGB_CLIP: u8 = 250;
const HIGHLIGHT_LUMA_CLIP: f32 = 245.0;

/// Decoded RGB8 image buffer (pure Rust, normalized from any PNG color type).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbImage {
    pub width: u32,
    pub height: u32,
    /// Tightly packed `width * height * 3` sRGB bytes (`R, G, B`).
    pub rgb: Vec<u8>,
}

impl RgbImage {
    /// Creates a validated RGB8 image from raw bytes.
    pub fn from_rgb(width: u32, height: u32, rgb: Vec<u8>) -> Result<Self, String> {
        if width == 0 || height == 0 {
            return Err(format!("invalid zero image dimensions {width}x{height}"));
        }
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(3))
            .ok_or_else(|| "image dimensions overflow".to_string())?;
        if rgb.len() != expected {
            return Err(format!(
                "RGB buffer length {} does not match {width}x{height}x3 ({expected})",
                rgb.len()
            ));
        }
        Ok(Self { width, height, rgb })
    }

    /// Decodes any PNG file on disk into tightly packed `RGB8` bytes using pure Rust `png`.
    pub fn from_png_file(path: &Path) -> Result<Self, String> {
        let file = File::open(path)
            .map_err(|e| format!("failed to open PNG `{}`: {e}", path.display()))?;
        let mut decoder = png::Decoder::new(BufReader::new(file));
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = decoder
            .read_info()
            .map_err(|e| format!("failed to decode PNG header `{}`: {e}", path.display()))?;
        let buf_size = reader
            .output_buffer_size()
            .ok_or_else(|| format!("PNG output buffer size overflow for `{}`", path.display()))?;
        let mut buf = vec![0u8; buf_size];
        let info = reader
            .next_frame(&mut buf)
            .map_err(|e| format!("failed to decode PNG frame `{}`: {e}", path.display()))?;
        let bytes = &buf[..info.buffer_size()];
        let w = info.width as usize;
        let h = info.height as usize;
        // Checked arithmetic: a hostile PNG header can carry near-u32::MAX
        // dimensions whose pixel count overflows `usize` (debug panic /
        // release wrap) before any slice bound is checked.
        let npix = w
            .checked_mul(h)
            .ok_or_else(|| format!("PNG dimensions overflow for `{}`", path.display()))?;
        let need_for = |mul: usize| -> Result<usize, String> {
            npix.checked_mul(mul).ok_or_else(|| {
                format!(
                    "PNG dimensions overflow for `{}`",
                    path.display()
                )
            })
        };
        let mut rgb = Vec::with_capacity(need_for(3)?);
        match info.color_type {
            png::ColorType::Rgb => {
                let need = need_for(3)?;
                let slice = bytes.get(..need).ok_or_else(|| {
                    format!("PNG frame too short for `{}` ({} < {need} bytes)", path.display(), bytes.len())
                })?;
                rgb.extend_from_slice(slice);
            }
            png::ColorType::Rgba => {
                let need = need_for(4)?;
                let slice = bytes.get(..need).ok_or_else(|| {
                    format!("PNG frame too short for `{}` ({} < {need} bytes)", path.display(), bytes.len())
                })?;
                for px in slice.chunks_exact(4) {
                    rgb.push(px[0]);
                    rgb.push(px[1]);
                    rgb.push(px[2]);
                }
            }
            png::ColorType::Grayscale => {
                let slice = bytes.get(..npix).ok_or_else(|| {
                    format!("PNG frame too short for `{}` ({} < {npix} bytes)", path.display(), bytes.len())
                })?;
                for &g in slice {
                    rgb.push(g);
                    rgb.push(g);
                    rgb.push(g);
                }
            }
            png::ColorType::GrayscaleAlpha => {
                let need = need_for(2)?;
                let slice = bytes.get(..need).ok_or_else(|| {
                    format!("PNG frame too short for `{}` ({} < {need} bytes)", path.display(), bytes.len())
                })?;
                for px in slice.chunks_exact(2) {
                    rgb.push(px[0]);
                    rgb.push(px[0]);
                    rgb.push(px[0]);
                }
            }
            other => {
                return Err(format!(
                    "unsupported expanded PNG color type {other:?} in `{}`",
                    path.display()
                ));
            }
        }
        Self::from_rgb(info.width, info.height, rgb)
    }

    /// Encodes this `RgbImage` to a valid PNG byte stream (useful for deterministic tests).
    pub fn to_png_bytes(&self) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, self.width, self.height);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder
                .write_header()
                .map_err(|e| format!("PNG header encode failed: {e}"))?;
            writer
                .write_image_data(&self.rgb)
                .map_err(|e| format!("PNG data encode failed: {e}"))?;
        }
        Ok(out)
    }
}

/// Thresholds governing `E010` (`visual-pixel-diff`) whole-frame, 8x8 tile, and baseline non-regression gates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PixelDiffThresholds {
    pub max_frame_delta_e_mean: f64,
    pub max_frame_delta_e_p95: f64,
    pub min_frame_ssim: f64,
    pub max_frame_luma_hist_jsd: f64,
    pub max_frame_chroma_hist_jsd: f64,
    pub min_frame_hf_ratio: f64,
    pub max_frame_hf_ratio: f64,
    pub max_frame_highlight_clip_delta_pct: f64,
    pub max_frame_luma_mean_delta: f64,

    pub max_tile_delta_e_mean: f64,
    pub max_tile_delta_e_p95: f64,
    pub min_tile_ssim: f64,
    pub max_tile_luma_hist_jsd: f64,
    pub max_tile_chroma_hist_jsd: f64,
    pub min_tile_hf_ratio: f64,
    pub max_tile_hf_ratio: f64,
    pub max_tile_highlight_clip_delta_pct: f64,
    pub max_tile_luma_mean_delta: f64,
}

impl Default for PixelDiffThresholds {
    fn default() -> Self {
        Self {
            max_frame_delta_e_mean: 6.0,
            max_frame_delta_e_p95: 15.0,
            min_frame_ssim: 0.85,
            max_frame_luma_hist_jsd: 0.08,
            max_frame_chroma_hist_jsd: 0.08,
            min_frame_hf_ratio: 0.70,
            max_frame_hf_ratio: 1.45,
            max_frame_highlight_clip_delta_pct: 2.0,
            max_frame_luma_mean_delta: 10.0,

            max_tile_delta_e_mean: 10.0,
            max_tile_delta_e_p95: 22.0,
            min_tile_ssim: 0.70,
            max_tile_luma_hist_jsd: 0.15,
            max_tile_chroma_hist_jsd: 0.15,
            min_tile_hf_ratio: 0.55,
            max_tile_hf_ratio: 1.65,
            max_tile_highlight_clip_delta_pct: 5.0,
            max_tile_luma_mean_delta: 18.0,
        }
    }
}

/// Core metric bundle computed for the whole frame and for every 8x8 tile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RegionMetrics {
    pub delta_e_mean: f64,
    pub delta_e_p95: f64,
    pub delta_e_max: f64,
    pub ssim: f64,
    pub luma_hist_jsd: f64,
    pub chroma_hist_jsd: f64,
    /// High-frequency sharpness ratio (`HFx = hf_vulkan / hf_native`).
    pub hf_ratio: f64,
    pub hf_native: f64,
    pub hf_vulkan: f64,
    /// Mean Rec.709 luminance delta (`vulkan - native`, in `[-255, +255]`).
    pub luma_mean_delta: f64,
    pub highlight_clip_native_pct: f64,
    pub highlight_clip_vulkan_pct: f64,
    /// Highlight blowout delta (`vulkan_pct - native_pct`, percentage points).
    pub highlight_clip_delta_pct: f64,
}

/// One tile in the 8x8 spatial differential grid.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TileDiffReport {
    pub col: usize,
    pub row: usize,
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
    pub metrics: RegionMetrics,
    pub failed: bool,
    pub failure_reasons: Vec<String>,
    pub severity_score: f64,
}

impl TileDiffReport {
    /// Human-readable tile locator with exact pixel bounds.
    #[must_use]
    pub fn locator(&self) -> String {
        format!(
            "tile({}, {}) [{}..{}, {}..{}]",
            self.col, self.row, self.x0, self.x1, self.y0, self.y1
        )
    }
}

/// Non-regression diff entry emitted when `--baseline-png` is supplied and Vulkan regressed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BaselineRegression {
    pub scope: String,
    pub reason: String,
    pub severity_score: f64,
}

/// Summary of comparing current `--vulkan-png` against optional `--baseline-png` (both vs `--native-png`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BaselineComparison {
    pub baseline_path: String,
    pub baseline_frame: RegionMetrics,
    pub delta_e_mean_change: f64,
    pub delta_e_p95_change: f64,
    pub ssim_change: f64,
    pub luma_hist_jsd_change: f64,
    pub chroma_hist_jsd_change: f64,
    pub hf_ratio_error_change: f64,
    pub highlight_clip_delta_abs_change: f64,
    pub regressions: Vec<BaselineRegression>,
}

/// Full deterministic pixel diff report attached to `LintResult` when PNG inputs are supplied.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PixelDiffReport {
    pub native_path: String,
    pub vulkan_path: String,
    pub width: u32,
    pub height: u32,
    pub grid: [usize; 2],
    pub whole_frame: RegionMetrics,
    pub whole_frame_failures: Vec<String>,
    pub failing_tile_count: usize,
    pub worst_tiles: Vec<TileDiffReport>,
    pub tiles: Vec<TileDiffReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baseline: Option<BaselineComparison>,
}

impl PixelDiffReport {
    #[must_use]
    pub fn has_failures(&self) -> bool {
        !self.whole_frame_failures.is_empty()
            || self.failing_tile_count > 0
            || self
                .baseline
                .as_ref()
                .is_some_and(|b| !b.regressions.is_empty())
    }
}

/// Inputs for `E010` (`visual-pixel-diff`).
#[derive(Debug, Clone)]
pub struct PixelDiffInput {
    pub native_path: String,
    pub vulkan_path: String,
    pub native: RgbImage,
    pub vulkan: RgbImage,
    pub baseline: Option<(String, RgbImage)>,
    pub thresholds: PixelDiffThresholds,
}

impl PixelDiffInput {
    /// Loads native, vulkan, and optional baseline PNG files from disk in pure Rust.
    pub fn from_paths(
        native_path: &Path,
        vulkan_path: &Path,
        baseline_path: Option<&Path>,
    ) -> Result<Self, String> {
        let native = RgbImage::from_png_file(native_path)?;
        let vulkan = RgbImage::from_png_file(vulkan_path)?;
        let baseline = match baseline_path {
            Some(bp) => Some((bp.display().to_string(), RgbImage::from_png_file(bp)?)),
            None => None,
        };
        Ok(Self {
            native_path: native_path.display().to_string(),
            vulkan_path: vulkan_path.display().to_string(),
            native,
            vulkan,
            baseline,
            thresholds: PixelDiffThresholds::default(),
        })
    }
}

/// Precomputed per-pixel luminance, Laplacian high-frequency, and CIELAB planes for an image.
struct ImagePlanes {
    w: usize,
    h: usize,
    luma: Vec<f32>,
    lap: Vec<f32>,
    lab: Vec<[f32; 3]>,
    chroma: Vec<f32>,
    highlight: Vec<bool>,
}

impl ImagePlanes {
    fn from_image(img: &RgbImage, srgb_lut: &[f64; 256]) -> Self {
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
                    let v = (4.0 * c
                        - luma[r_m + x]
                        - luma[r_p + x]
                        - luma[r_0 + x - 1]
                        - luma[r_0 + x + 1])
                        .abs();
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
fn validate_image(img: &RgbImage, label: &str) -> Result<(), String> {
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
fn validate_thresholds(t: &PixelDiffThresholds) -> Result<(), String> {
    let fields: [(&str, f64); 18] = [
        ("max_frame_delta_e_mean", t.max_frame_delta_e_mean),
        ("max_frame_delta_e_p95", t.max_frame_delta_e_p95),
        ("min_frame_ssim", t.min_frame_ssim),
        ("max_frame_luma_hist_jsd", t.max_frame_luma_hist_jsd),
        ("max_frame_chroma_hist_jsd", t.max_frame_chroma_hist_jsd),
        ("min_frame_hf_ratio", t.min_frame_hf_ratio),
        ("max_frame_hf_ratio", t.max_frame_hf_ratio),
        ("max_frame_highlight_clip_delta_pct", t.max_frame_highlight_clip_delta_pct),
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

fn metrics_all_finite(m: &RegionMetrics) -> bool {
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

    let (whole_frame, mut tiles) =
        compare_planes(&native_planes, &vulkan_planes, &input.thresholds);
    // Fail closed rather than emit a report whose NaN metric would compare
    // false against every threshold and read as PASS downstream.
    if !metrics_all_finite(&whole_frame) || !tiles.iter().all(|t| metrics_all_finite(&t.metrics)) {
        return Err("non-finite pixel-diff metric computed for native vs vulkan".to_string());
    }

    let whole_frame_failures = eval_frame_failures(&whole_frame, &input.thresholds);

    let baseline = if let Some((bpath, bimg)) = &input.baseline {
        let base_planes = ImagePlanes::from_image(bimg, &lut);
        let (base_frame, base_tiles) =
            compare_planes(&native_planes, &base_planes, &input.thresholds);
        if !metrics_all_finite(&base_frame)
            || !base_tiles.iter().all(|t| metrics_all_finite(&t.metrics))
        {
            return Err("non-finite pixel-diff metric computed for native vs baseline".to_string());
        }
        let regressions =
            evaluate_baseline_regressions(&whole_frame, &tiles, &base_frame, &base_tiles);
        Some(BaselineComparison {
            baseline_path: bpath.clone(),
            delta_e_mean_change: whole_frame.delta_e_mean - base_frame.delta_e_mean,
            delta_e_p95_change: whole_frame.delta_e_p95 - base_frame.delta_e_p95,
            ssim_change: whole_frame.ssim - base_frame.ssim,
            luma_hist_jsd_change: whole_frame.luma_hist_jsd - base_frame.luma_hist_jsd,
            chroma_hist_jsd_change: whole_frame.chroma_hist_jsd - base_frame.chroma_hist_jsd,
            hf_ratio_error_change: (whole_frame.hf_ratio - 1.0).abs()
                - (base_frame.hf_ratio - 1.0).abs(),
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

            let cb_n = ((f64::from(native.chroma[idx]) / 130.0) * (HIST_BINS as f64))
                .clamp(0.0, (HIST_BINS - 1) as f64) as usize;
            let cb_v = ((f64::from(vulkan.chroma[idx]) / 130.0) * (HIST_BINS as f64))
                .clamp(0.0, (HIST_BINS - 1) as f64) as usize;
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
        reasons.push(format!(
            "deltaE_p95={:.2}>{:.1}",
            m.delta_e_p95, t.max_tile_delta_e_p95
        ));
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
        reasons.push(format!(
            "HFx={:.3}x<{:.2}x(blurry)",
            m.hf_ratio, t.min_tile_hf_ratio
        ));
    } else if m.hf_ratio > t.max_tile_hf_ratio {
        reasons.push(format!(
            "HFx={:.3}x>{:.2}x(noisy)",
            m.hf_ratio, t.max_tile_hf_ratio
        ));
    }
    if !m.highlight_clip_delta_pct.is_finite()
        || m.highlight_clip_delta_pct.abs() > t.max_tile_highlight_clip_delta_pct
    {
        reasons.push(format!(
            "highlight_blowout={:+.2}pp(nat={:.2}%,vk={:.2}%)",
            m.highlight_clip_delta_pct,
            m.highlight_clip_native_pct,
            m.highlight_clip_vulkan_pct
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
    if total.is_finite() { total } else { f64::MAX }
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
            severity_score: (cur_frame.highlight_clip_delta_pct.abs()
                - base_frame.highlight_clip_delta_pct.abs())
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
            let d = cur.metrics.highlight_clip_delta_pct.abs()
                - base.metrics.highlight_clip_delta_pct.abs();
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

// =============================================================================
// Color Space, Histogram Divergence & SSIM Math
// =============================================================================

fn build_srgb_lut() -> [f64; 256] {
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
fn lab_f(t: f64) -> f64 {
    const DELTA: f64 = 6.0 / 29.0;
    const DELTA3: f64 = DELTA * DELTA * DELTA;
    if t > DELTA3 {
        t.cbrt()
    } else {
        t / (3.0 * DELTA * DELTA) + 4.0 / 29.0
    }
}

#[inline]
fn rgb_to_lab(r: u8, g: u8, b: u8, lut: &[f64; 256]) -> [f32; 3] {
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
fn jensen_shannon_divergence(a: &[u64; HIST_BINS], b: &[u64; HIST_BINS]) -> f64 {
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
fn compute_ssim_region(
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
