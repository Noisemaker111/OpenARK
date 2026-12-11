//! GPU readback serialization (RGBA8 PNG, RGBA32F raw + JSON metadata) and
//! `ark-render-lint E010` exact pixel differential verification.

use std::fs::{self, File};
use std::io::BufWriter;
use std::path::Path;

use ark_render_lint::pixel_diff::{evaluate_pixel_diff, PixelDiffInput, PixelDiffReport};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ReadbackError {
    #[error("invalid buffer size: expected {expected} bytes for {width}x{height}, got {actual}")]
    InvalidBufferSize {
        width: u32,
        height: u32,
        expected: usize,
        actual: usize,
    },
    #[error("I/O error writing `{path}`: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("PNG encoding error for `{path}`: {message}")]
    PngEncode { path: String, message: String },
    #[error("ark-render-lint E010 evaluation failed: {0}")]
    PixelDiff(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rgba32fSidecar {
    pub width: u32,
    pub height: u32,
    pub format: String,
    pub byte_size: usize,
    pub min_channel: [f32; 4],
    pub max_channel: [f32; 4],
    pub non_finite_values: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct E010VerificationSummary {
    pub reference_png: String,
    pub vulkan_png: String,
    pub passed: bool,
    pub pixel_exact: bool,
    pub delta_e_mean: f64,
    pub delta_e_p95: f64,
    pub delta_e_max: f64,
    pub ssim: f64,
    pub luma_hist_jsd: f64,
    pub chroma_hist_jsd: f64,
    pub hf_ratio: f64,
    pub failing_tile_count: usize,
    pub whole_frame_failures: Vec<String>,
}

/// Convert clamped `[0.0, 1.0]` RGBA32F pixels to tightly packed RGBA8 using round-to-nearest.
pub fn rgba32f_to_rgba8(pixels: &[[f32; 4]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(pixels.len() * 4);
    for &[r, g, b, a] in pixels {
        out.push(f32_to_u8(r));
        out.push(f32_to_u8(g));
        out.push(f32_to_u8(b));
        out.push(f32_to_u8(a));
    }
    out
}

#[inline]
pub fn f32_to_u8(v: f32) -> u8 {
    if !v.is_finite() {
        return 0;
    }
    (v.clamp(0.0, 1.0) * 255.0 + 0.5).floor().clamp(0.0, 255.0) as u8
}

/// Convert tightly packed BGRA8 bytes to RGBA8 in-place.
pub fn bgra8_to_rgba8(bytes: &mut [u8]) {
    for px in bytes.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
}

/// Write tightly packed `RGBA8` (`width * height * 4` bytes) to a PNG file on disk.
pub fn write_rgba8_png(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<(), ReadbackError> {
    let expected = (width as usize) * (height as usize) * 4;
    if rgba.len() != expected {
        return Err(ReadbackError::InvalidBufferSize {
            width,
            height,
            expected,
            actual: rgba.len(),
        });
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| ReadbackError::Io {
            path: parent.display().to_string(),
            source,
        })?;
    }
    let file = File::create(path).map_err(|source| ReadbackError::Io {
        path: path.display().to_string(),
        source,
    })?;
    let writer = BufWriter::new(file);
    let mut encoder = png::Encoder::new(writer, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut png_writer = encoder.write_header().map_err(|e| ReadbackError::PngEncode {
        path: path.display().to_string(),
        message: e.to_string(),
    })?;
    png_writer
        .write_image_data(rgba)
        .map_err(|e| ReadbackError::PngEncode {
            path: path.display().to_string(),
            message: e.to_string(),
        })?;
    Ok(())
}

/// Write raw little-endian `RGBA32F` pixels (`.rgba32f`) and a `.rgba32f.json` metadata sidecar.
pub fn write_rgba32f_buffer(
    path: &Path,
    width: u32,
    height: u32,
    pixels: &[[f32; 4]],
) -> Result<Rgba32fSidecar, ReadbackError> {
    let expected_pixels = (width as usize) * (height as usize);
    if pixels.len() != expected_pixels {
        return Err(ReadbackError::InvalidBufferSize {
            width,
            height,
            expected: expected_pixels * 16,
            actual: pixels.len() * 16,
        });
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| ReadbackError::Io {
            path: parent.display().to_string(),
            source,
        })?;
    }

    let raw_bytes: &[u8] = bytemuck::cast_slice(pixels);
    fs::write(path, raw_bytes).map_err(|source| ReadbackError::Io {
        path: path.display().to_string(),
        source,
    })?;

    let mut min_c = [f32::INFINITY; 4];
    let mut max_c = [f32::NEG_INFINITY; 4];
    let mut non_finite = 0usize;
    for px in pixels {
        for c in 0..4 {
            if px[c].is_finite() {
                min_c[c] = min_c[c].min(px[c]);
                max_c[c] = max_c[c].max(px[c]);
            } else {
                non_finite += 1;
            }
        }
    }
    for c in 0..4 {
        if !min_c[c].is_finite() {
            min_c[c] = 0.0;
        }
        if !max_c[c].is_finite() {
            max_c[c] = 0.0;
        }
    }

    let sidecar = Rgba32fSidecar {
        width,
        height,
        format: "R32G32B32A32_SFLOAT".to_owned(),
        byte_size: raw_bytes.len(),
        min_channel: min_c,
        max_channel: max_c,
        non_finite_values: non_finite,
    };

    let sidecar_path = path.with_extension("rgba32f.json");
    let json = serde_json::to_string_pretty(&sidecar).unwrap_or_default();
    fs::write(&sidecar_path, json).map_err(|source| ReadbackError::Io {
        path: sidecar_path.display().to_string(),
        source,
    })?;

    Ok(sidecar)
}

/// Evaluate `ark-render-lint E010` whole-frame and 8x8 tile pixel differential between a reference
/// PNG and a Vulkan readback PNG.
pub fn verify_png_e010(
    reference_png: &Path,
    vulkan_png: &Path,
) -> Result<(E010VerificationSummary, PixelDiffReport), ReadbackError> {
    let input = PixelDiffInput::from_paths(reference_png, vulkan_png, None)
        .map_err(ReadbackError::PixelDiff)?;
    let report = evaluate_pixel_diff(&input).map_err(ReadbackError::PixelDiff)?;

    let pixel_exact = report.whole_frame.delta_e_mean == 0.0
        && report.whole_frame.delta_e_max == 0.0
        && (report.whole_frame.ssim - 1.0).abs() <= 1e-12
        && report.failing_tile_count == 0
        && !report.has_failures();

    let summary = E010VerificationSummary {
        reference_png: reference_png.display().to_string(),
        vulkan_png: vulkan_png.display().to_string(),
        passed: !report.has_failures(),
        pixel_exact,
        delta_e_mean: report.whole_frame.delta_e_mean,
        delta_e_p95: report.whole_frame.delta_e_p95,
        delta_e_max: report.whole_frame.delta_e_max,
        ssim: report.whole_frame.ssim,
        luma_hist_jsd: report.whole_frame.luma_hist_jsd,
        chroma_hist_jsd: report.whole_frame.chroma_hist_jsd,
        hf_ratio: report.whole_frame.hf_ratio,
        failing_tile_count: report.failing_tile_count,
        whole_frame_failures: report.whole_frame_failures.clone(),
    };
    Ok((summary, report))
}
