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
pub(super) const HIST_BINS: usize = 32;
pub(super) const HIGHLIGHT_RGB_CLIP: u8 = 250;
pub(super) const HIGHLIGHT_LUMA_CLIP: f32 = 245.0;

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
        let file = File::open(path).map_err(|e| format!("failed to open PNG `{}`: {e}", path.display()))?;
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
            npix.checked_mul(mul)
                .ok_or_else(|| format!("PNG dimensions overflow for `{}`", path.display()))
        };
        let mut rgb = Vec::with_capacity(need_for(3)?);
        match info.color_type {
            png::ColorType::Rgb => {
                let need = need_for(3)?;
                let slice = bytes.get(..need).ok_or_else(|| {
                    format!(
                        "PNG frame too short for `{}` ({} < {need} bytes)",
                        path.display(),
                        bytes.len()
                    )
                })?;
                rgb.extend_from_slice(slice);
            }
            png::ColorType::Rgba => {
                let need = need_for(4)?;
                let slice = bytes.get(..need).ok_or_else(|| {
                    format!(
                        "PNG frame too short for `{}` ({} < {need} bytes)",
                        path.display(),
                        bytes.len()
                    )
                })?;
                for px in slice.chunks_exact(4) {
                    rgb.push(px[0]);
                    rgb.push(px[1]);
                    rgb.push(px[2]);
                }
            }
            png::ColorType::Grayscale => {
                let slice = bytes.get(..npix).ok_or_else(|| {
                    format!(
                        "PNG frame too short for `{}` ({} < {npix} bytes)",
                        path.display(),
                        bytes.len()
                    )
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
                    format!(
                        "PNG frame too short for `{}` ({} < {need} bytes)",
                        path.display(),
                        bytes.len()
                    )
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
            || self.baseline.as_ref().is_some_and(|b| !b.regressions.is_empty())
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
    pub fn from_paths(native_path: &Path, vulkan_path: &Path, baseline_path: Option<&Path>) -> Result<Self, String> {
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

mod metrics;
mod tiles;

pub use self::tiles::evaluate_pixel_diff;
