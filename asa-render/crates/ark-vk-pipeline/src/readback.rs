//! GPU readback serialization (RGBA8 PNG, RGBA32F raw + JSON metadata) and
//! `ark-render-lint E010` exact pixel differential verification.

use std::fs::{self, File};
use std::io::BufWriter;
use std::path::Path;

use ark_render_lint::pixel_diff::{evaluate_pixel_diff, PixelDiffInput, PixelDiffReport};
use ash::vk;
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

/// Decodes tightly packed readback bytes for common color formats into RGBA8
/// (clamping HDR values like the native D3D12 RT unpacker). Returns `None` for
/// unsupported formats or size mismatches.
pub fn decode_packed_to_rgba8(vk_format: vk::Format, bytes: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let count = (width as usize).checked_mul(height as usize)?;
    let mut out = Vec::with_capacity(count.checked_mul(4)?);
    match vk_format {
        vk::Format::R8G8B8A8_UNORM | vk::Format::R8G8B8A8_SRGB => {
            if bytes.len() != count.checked_mul(4)? {
                return None;
            }
            out.extend_from_slice(bytes);
        }
        vk::Format::B8G8R8A8_UNORM | vk::Format::B8G8R8A8_SRGB => {
            if bytes.len() != count.checked_mul(4)? {
                return None;
            }
            let mut swapped = bytes.to_vec();
            bgra8_to_rgba8(&mut swapped);
            out = swapped;
        }
        vk::Format::R16G16B16A16_SFLOAT => {
            if bytes.len() != count.checked_mul(8)? {
                return None;
            }
            for px in bytes.chunks_exact(8) {
                let f = |i: usize| half_to_f32(u16::from_le_bytes([px[i], px[i + 1]]));
                out.extend_from_slice(&[f32_to_u8(f(0)), f32_to_u8(f(2)), f32_to_u8(f(4)), f32_to_u8(f(6))]);
            }
        }
        vk::Format::R32G32B32A32_SFLOAT => {
            if bytes.len() != count.checked_mul(16)? {
                return None;
            }
            for px in bytes.chunks_exact(16) {
                for c in 0..4 {
                    let o = c * 4;
                    out.push(f32_to_u8(f32::from_le_bytes([px[o], px[o + 1], px[o + 2], px[o + 3]])));
                }
            }
        }
        vk::Format::B10G11R11_UFLOAT_PACK32 => {
            // B10G11R11_UFLOAT_PACK32: blue in bits 31..21, green 20..10, red 9..0 (11/11/10-bit float).
            if bytes.len() != count.checked_mul(4)? {
                return None;
            }
            for px in bytes.chunks_exact(4) {
                let bits = u32::from_le_bytes([px[0], px[1], px[2], px[3]]);
                let r = unpack_ufloat(bits & 0x7FF, 6);
                let g = unpack_ufloat((bits >> 11) & 0x7FF, 6);
                let b = unpack_ufloat((bits >> 22) & 0x3FF, 5);
                out.extend_from_slice(&[f32_to_u8(r), f32_to_u8(g), f32_to_u8(b), 255]);
            }
        }
        vk::Format::A2B10G10R10_UNORM_PACK32 => {
            // A2B10G10R10_UNORM_PACK32: R bits 9..0, G 19..10, B 29..20, A 31..30.
            if bytes.len() != count.checked_mul(4)? {
                return None;
            }
            for px in bytes.chunks_exact(4) {
                let bits = u32::from_le_bytes([px[0], px[1], px[2], px[3]]);
                let conv = |v: u32, max: u32, bits_n: u32| -> u8 {
                    // Rounded scaling matching the host D3D12 unpacker
                    // (`dump.rs` `(v*255+511)/1023`) so shadow pairs are bit-exact.
                    let scaled = if max == 1023 {
                        (v as u64 * 255 + 511) / 1023
                    } else {
                        (v as u64 * 255) / (max as u64)
                    };
                    let _ = bits_n;
                    scaled.min(255) as u8
                };
                out.extend_from_slice(&[
                    conv(bits & 0x3FF, 0x3FF, 10),
                    conv((bits >> 10) & 0x3FF, 0x3FF, 10),
                    conv((bits >> 20) & 0x3FF, 0x3FF, 10),
                    conv((bits >> 30) & 0x3, 0x3, 2),
                ]);
            }
        }
        _ => return None,
    }
    Some(out)
}

/// Converts an IEEE 754 binary16 value to binary32.
fn half_to_f32(h: u16) -> f32 {
    let sign = ((h >> 15) & 1) as u32;
    let exp = (h >> 10) & 0x1F;
    let mant = (h & 0x3FF) as u32;
    let bits = if exp == 0 {
        if mant == 0 {
            sign << 31
        } else {
            // Subnormal half: normalize.
            let mut e = 0i32;
            let mut m = mant;
            while m & 0x400 == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x3FF;
            (sign << 31) | (((112 + e) as u32) << 23) | (m << 13)
        }
    } else if exp == 31 {
        (sign << 31) | (0xFF << 23) | (mant << 13)
    } else {
        (sign << 31) | (((exp + 112) as u32) << 23) | (mant << 13)
    };
    f32::from_bits(bits)
}

/// Unpacks an unsigned-float field (5 exponent bits, bias 15, `mantissa_bits`
/// mantissa bits) from `B10G11R11_UFLOAT_PACK32`.
fn unpack_ufloat(field: u32, mantissa_bits: u32) -> f32 {
    let exp = (field >> mantissa_bits) & 0x1F;
    let mant = (field & ((1u32 << mantissa_bits) - 1)) as f32 / (1u32 << mantissa_bits) as f32;
    if field == 0 {
        return 0.0;
    }
    if exp == 0 {
        return mant * (2.0f32).powi(-14);
    }
    if exp == 31 {
        return if mant == 0.0 { f32::INFINITY } else { f32::NAN };
    }
    (1.0 + mant) * (2.0f32).powi(exp as i32 - 15)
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
    let input = PixelDiffInput::from_paths(reference_png, vulkan_png, None).map_err(ReadbackError::PixelDiff)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn pack_ufloat_field(exp: u32, mant: u32, mantissa_bits: u32) -> u32 {
        ((exp & 0x1F) << mantissa_bits) | (mant & ((1u32 << mantissa_bits) - 1))
    }

    #[test]
    fn decode_packed_to_rgba8_handles_rgba8_bgra8_and_rgba16f() {
        // R8G8B8A8 passthrough.
        assert_eq!(
            decode_packed_to_rgba8(vk::Format::R8G8B8A8_UNORM, &[10, 20, 30, 40], 1, 1),
            Some(vec![10, 20, 30, 40])
        );
        // B8G8R8A8 swaps R/B.
        assert_eq!(
            decode_packed_to_rgba8(vk::Format::B8G8R8A8_UNORM, &[30, 20, 10, 40], 1, 1),
            Some(vec![10, 20, 30, 40])
        );
        // R16G16B16A16_SFLOAT clamps HDR (2.0 -> 255, -1.0 -> 0, 0.5 -> 128).
        let mut bytes = Vec::new();
        for v in [0x4000u16, 0xBC00, 0x3800, 0x3C00] {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        assert_eq!(
            decode_packed_to_rgba8(vk::Format::R16G16B16A16_SFLOAT, &bytes, 1, 1),
            Some(vec![255, 0, 128, 255])
        );
        // Size mismatch and unsupported formats fail closed.
        assert_eq!(
            decode_packed_to_rgba8(vk::Format::R8G8B8A8_UNORM, &[1, 2, 3], 1, 1),
            None
        );
        assert_eq!(decode_packed_to_rgba8(vk::Format::D32_SFLOAT, &[0; 4], 1, 1), None);
        assert_eq!(decode_packed_to_rgba8(vk::Format::UNDEFINED, &[], 0, 0), None);
    }

    #[test]
    fn decode_packed_to_rgba8_handles_b10g11r11_and_a2b10g10r10() {
        // B10G11R11: R=1.0 (exp15,mant0), G=0.5 (exp14,mant0), B=0.0 -> [255,128,0,255].
        let r = pack_ufloat_field(15, 0, 6);
        let g = pack_ufloat_field(14, 0, 6);
        let b = pack_ufloat_field(0, 0, 5);
        let packed = r | (g << 11) | (b << 22);
        assert_eq!(
            decode_packed_to_rgba8(vk::Format::B10G11R11_UFLOAT_PACK32, &packed.to_le_bytes(), 1, 1),
            Some(vec![255, 128, 0, 255])
        );
        // A2B10G10R10: full R/B, zero G, full A.
        let packed = 0x3FFu32 | (0x3FFu32 << 20) | (0x3u32 << 30);
        assert_eq!(
            decode_packed_to_rgba8(vk::Format::A2B10G10R10_UNORM_PACK32, &packed.to_le_bytes(), 1, 1),
            Some(vec![255, 0, 255, 255])
        );
    }
}
