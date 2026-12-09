//! Head-to-head texture wire codec suite + round-trip BCn re-encode benchmarker.
//!
//! Every codec is evaluated on the EXACT SAME decoded ground-truth pixels and original
//! GPU BCn blocks, recording:
//!   - Exact wire bytes, ratio vs Raw BCn, and ratio vs Zstd-on-BCn
//!   - Encode time (server-side offline), Wire Decode time (client-side), BCn Re-encode time (client-side)
//!   - Pre-reencode quality AND TRUE Post-BCn-roundtrip quality (PSNR dB, SSIM, Normal angular error deg)

use crate::bcn::{
    decode_bc1, decode_bc3, decode_bc5_xy, encode_bc1, encode_bc3, encode_bc5_xy,
    normal_xy_to_rgba, rdo_simplify_bcn, soa_transpose_bcn, soa_untranspose_bcn,
};
use crate::metrics::{QualityMetrics, evaluate_normal_xy, evaluate_rgba};
use crate::uasset::{PixelFormat, TextureRole};
use image_webp::WebPDecoder;
use jpeg_encoder::{ColorType, Encoder as JpegEncoder, SamplingFactor};
use jxl_oxide::JxlImage;
use ruzstd::decoding::StreamingDecoder;
use ruzstd::encoding::{CompressionLevel, compress_to_vec};
use serde::{Deserialize, Serialize};
use std::io::{Cursor, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Instant;
use zune_jpeg::JpegDecoder;

/// One extracted real ARK texture mip prepared for head-to-head codec evaluation.
#[derive(Debug, Clone)]
pub struct BenchMip {
    pub name: String,
    pub rel_path: String,
    pub category: String,
    pub format: PixelFormat,
    pub role: TextureRole,
    pub has_active_alpha: bool,
    pub width: u32,
    pub height: u32,
    pub raw_bcn: Vec<u8>,
    /// Ground-truth decoded pixels: RGBA8 (4 B/px) for DXT1/DXT5/BGRA8, or packed XY (2 B/px) for BC5.
    pub ref_pixels: Vec<u8>,
}

impl BenchMip {
    pub fn from_raw_mip(
        name: String,
        rel_path: String,
        category: String,
        format: PixelFormat,
        role: TextureRole,
        has_active_alpha: bool,
        width: u32,
        height: u32,
        raw_bcn: Vec<u8>,
    ) -> Self {
        let ref_pixels = match format {
            PixelFormat::Dxt1 => decode_bc1(&raw_bcn, width, height),
            PixelFormat::Dxt5 => decode_bc3(&raw_bcn, width, height),
            PixelFormat::Bc5 => decode_bc5_xy(&raw_bcn, width, height),
            PixelFormat::Bgra8 => crate::bcn::decode_bgra8(&raw_bcn, width, height),
            PixelFormat::G8 => {
                let mut out = vec![255u8; (width as usize) * (height as usize) * 4];
                for (i, &g) in raw_bcn.iter().take((width * height) as usize).enumerate() {
                    out[i * 4] = g;
                    out[i * 4 + 1] = g;
                    out[i * 4 + 2] = g;
                }
                out
            }
        };
        Self {
            name,
            rel_path,
            category,
            format,
            role,
            has_active_alpha,
            width,
            height,
            raw_bcn,
            ref_pixels,
        }
    }

    pub fn pixels(&self) -> usize {
        (self.width as usize) * (self.height as usize)
    }

    pub fn is_normal(&self) -> bool {
        self.format == PixelFormat::Bc5
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CodecId {
    RawBcn,
    ZstdBcnDefault,
    BcnSoaZstd,
    BcnRdoSoftZstd,
    BcnRdoMedZstd,
    PngZstd,
    JpegQ92,
    JpegQ84,
    JpegNaiveRgbOnBc5,
    WebpQ90,
    WebpQ80,
    JxlD10,
    JxlD20,
    JxlD30,
    AvifRavifQ82,
    AvifAomCrf18,
    AvifAomCrf24,
    AvifAomCrf30,
    AvifAomCrf36,
}

impl CodecId {
    pub fn name(self) -> &'static str {
        match self {
            Self::RawBcn => "raw-bcn",
            Self::ZstdBcnDefault => "zstd-bcn",
            Self::BcnSoaZstd => "bcn-soa-zstd",
            Self::BcnRdoSoftZstd => "bcn-rdo-soft",
            Self::BcnRdoMedZstd => "bcn-rdo-med",
            Self::PngZstd => "png-filter-zstd",
            Self::JpegQ92 => "jpeg-q92",
            Self::JpegQ84 => "jpeg-q84",
            Self::JpegNaiveRgbOnBc5 => "jpeg-naive-rgb-bc5",
            Self::WebpQ90 => "webp-q90",
            Self::WebpQ80 => "webp-q80",
            Self::JxlD10 => "jxl-d1.0",
            Self::JxlD20 => "jxl-d2.0",
            Self::JxlD30 => "jxl-d3.0",
            Self::AvifRavifQ82 => "avif-ravif-q82",
            Self::AvifAomCrf18 => "avif-aom-crf18",
            Self::AvifAomCrf24 => "avif-aom-crf24",
            Self::AvifAomCrf30 => "avif-aom-crf30",
            Self::AvifAomCrf36 => "avif-aom-crf36",
        }
    }

    pub fn requires_ffmpeg(self) -> bool {
        matches!(
            self,
            Self::WebpQ90
                | Self::WebpQ80
                | Self::JxlD10
                | Self::JxlD20
                | Self::JxlD30
                | Self::AvifRavifQ82
                | Self::AvifAomCrf18
                | Self::AvifAomCrf24
                | Self::AvifAomCrf30
                | Self::AvifAomCrf36
        )
    }

    pub fn all_standard() -> Vec<Self> {
        vec![
            Self::RawBcn,
            Self::ZstdBcnDefault,
            Self::BcnSoaZstd,
            Self::BcnRdoSoftZstd,
            Self::BcnRdoMedZstd,
            Self::PngZstd,
            Self::JpegQ92,
            Self::JpegQ84,
            Self::WebpQ90,
            Self::WebpQ80,
            Self::JxlD10,
            Self::JxlD20,
            Self::JxlD30,
            Self::AvifRavifQ82,
            Self::AvifAomCrf18,
            Self::AvifAomCrf24,
            Self::AvifAomCrf30,
            Self::AvifAomCrf36,
        ]
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodecEval {
    pub codec: String,
    pub texture: String,
    pub format: String,
    pub role: String,
    pub width: u32,
    pub height: u32,
    pub raw_bcn_bytes: usize,
    pub wire_bytes: usize,
    pub ratio_vs_raw: f64,
    pub bpp: f64,
    pub encode_ms: f64,
    pub wire_decode_ms: f64,
    pub bcn_reencode_ms: f64,
    pub total_client_ms: f64,
    pub pre_reencode_quality: QualityMetrics,
    pub roundtrip_quality: QualityMetrics,
}

/// Helper: Zstd compress using real `libzstd` L3 (via Bun if available, matching `docs/ASE_100X_STREAMING.md`),
/// falling back cleanly to pure-Rust `ruzstd::encoding::CompressionLevel::Fastest` in offline/test builds.
pub fn zstd_compress(data: &[u8], _level: CompressionLevel) -> Vec<u8> {
    #[cfg(not(test))]
    if let Ok(out) = libzstd_compress_via_bun(data, 3) {
        return out;
    }
    compress_to_vec(data, CompressionLevel::Fastest)
}

#[cfg(not(test))]
fn libzstd_compress_via_bun(data: &[u8], level: i32) -> Result<Vec<u8>, String> {
    let script = format!(
        "const b = Buffer.from(await Bun.stdin.arrayBuffer()); const c = Bun.zstdCompressSync(b, {{ level: {level} }}); process.stdout.write(c);"
    );
    let mut child = Command::new("bun")
        .args(["-e", &script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(data).map_err(|e| e.to_string())?;
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() && !out.stdout.is_empty() {
        Ok(out.stdout)
    } else {
        Err("bun zstd failed".into())
    }
}

/// Helper: Zstd decompress using pure-Rust `ruzstd`.
pub fn zstd_decompress(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut dec = StreamingDecoder::new(Cursor::new(data))
        .map_err(|e| format!("zstd init failed: {e}"))?;
    let mut out = Vec::new();
    dec.read_to_end(&mut out)
        .map_err(|e| format!("zstd decode failed: {e}"))?;
    Ok(out)
}

/// Runs a single codec end-to-end on one `BenchMip` and measures BOTH pre-reencode and
/// TRUE post-BCn-roundtrip visual quality + client decode & BCn re-encode timings.
pub fn evaluate_codec(mip: &BenchMip, codec: CodecId, tmp_dir: &PathBuf) -> Result<CodecEval, String> {
    let raw_bytes = mip.raw_bcn.len();
    let pixels = mip.pixels() as f64;

    match codec {
        CodecId::RawBcn => {
            let q = QualityMetrics::exact(mip.is_normal());
            Ok(build_eval(
                codec,
                mip,
                raw_bytes,
                0.0,
                0.0,
                0.0,
                q,
                q,
            ))
        }
        CodecId::ZstdBcnDefault => {
            let t0 = Instant::now();
            let wire = zstd_compress(&mip.raw_bcn, CompressionLevel::Default);
            let enc_ms = t0.elapsed().as_secs_f64() * 1000.0;

            let t1 = Instant::now();
            let decoded_bcn = zstd_decompress(&wire)?;
            let dec_ms = t1.elapsed().as_secs_f64() * 1000.0;
            if decoded_bcn != mip.raw_bcn {
                return Err("zstd roundtrip mismatch".into());
            }
            let q = QualityMetrics::exact(mip.is_normal());
            Ok(build_eval(codec, mip, wire.len(), enc_ms, dec_ms, 0.0, q, q))
        }
        CodecId::BcnSoaZstd => {
            let t0 = Instant::now();
            let soa = soa_transpose_bcn(&mip.raw_bcn, mip.format);
            let wire = zstd_compress(&soa, CompressionLevel::Default);
            let enc_ms = t0.elapsed().as_secs_f64() * 1000.0;

            let t1 = Instant::now();
            let dec_soa = zstd_decompress(&wire)?;
            let dec_bcn = soa_untranspose_bcn(&dec_soa, mip.format);
            let dec_ms = t1.elapsed().as_secs_f64() * 1000.0;
            if dec_bcn != mip.raw_bcn {
                return Err("bcn-soa-zstd roundtrip mismatch".into());
            }
            let q = QualityMetrics::exact(mip.is_normal());
            Ok(build_eval(codec, mip, wire.len(), enc_ms, dec_ms, 0.0, q, q))
        }
        CodecId::BcnRdoSoftZstd | CodecId::BcnRdoMedZstd => {
            let max_mse = if codec == CodecId::BcnRdoSoftZstd {
                20.0
            } else {
                65.0
            };
            let t0 = Instant::now();
            let rdo = rdo_simplify_bcn(&mip.raw_bcn, mip.format, max_mse);
            let soa = soa_transpose_bcn(&rdo, mip.format);
            let wire = zstd_compress(&soa, CompressionLevel::Default);
            let enc_ms = t0.elapsed().as_secs_f64() * 1000.0;

            let t1 = Instant::now();
            let dec_soa = zstd_decompress(&wire)?;
            let dec_bcn = soa_untranspose_bcn(&dec_soa, mip.format);
            let dec_ms = t1.elapsed().as_secs_f64() * 1000.0;

            let rt_q = eval_bcn_quality(mip, &dec_bcn);
            Ok(build_eval(
                codec,
                mip,
                wire.len(),
                enc_ms,
                dec_ms,
                0.0,
                rt_q,
                rt_q,
            ))
        }
        CodecId::PngZstd => {
            // Lossless Paeth/Sub filtered pixel buffer + Zstd -> BCn re-encode
            let t0 = Instant::now();
            let filtered = png_sub_filter_encode(mip);
            let wire = zstd_compress(&filtered, CompressionLevel::Default);
            let enc_ms = t0.elapsed().as_secs_f64() * 1000.0;

            let t1 = Instant::now();
            let dec_filt = zstd_decompress(&wire)?;
            let dec_px = png_sub_filter_decode(&dec_filt, mip);
            let dec_ms = t1.elapsed().as_secs_f64() * 1000.0;

            let pre_q = eval_pixel_quality(mip, &dec_px);
            let (rt_q, reenc_ms) = reencode_and_eval(mip, &dec_px);
            Ok(build_eval(
                codec,
                mip,
                wire.len(),
                enc_ms,
                dec_ms,
                reenc_ms,
                pre_q,
                rt_q,
            ))
        }
        CodecId::JpegQ92 | CodecId::JpegQ84 => {
            let q_val = if codec == CodecId::JpegQ92 { 92 } else { 84 };
            let use_444 = mip.role == TextureRole::MaskPacked;
            let (wire_bytes, enc_ms, dec_ms, dec_px) = eval_jpeg(mip, q_val, use_444)?;
            let pre_q = eval_pixel_quality(mip, &dec_px);
            let (rt_q, reenc_ms) = reencode_and_eval(mip, &dec_px);
            Ok(build_eval(
                codec,
                mip,
                wire_bytes,
                enc_ms,
                dec_ms,
                reenc_ms,
                pre_q,
                rt_q,
            ))
        }
        CodecId::JpegNaiveRgbOnBc5 => {
            if !mip.is_normal() {
                return Err("JpegNaiveRgbOnBc5 only applies to BC5 normal maps".into());
            }
            let (wire_bytes, enc_ms, dec_ms, dec_xy) = eval_jpeg_naive_rgb_bc5(mip, 84)?;
            let pre_q = eval_pixel_quality(mip, &dec_xy);
            let (rt_q, reenc_ms) = reencode_and_eval(mip, &dec_xy);
            Ok(build_eval(
                codec,
                mip,
                wire_bytes,
                enc_ms,
                dec_ms,
                reenc_ms,
                pre_q,
                rt_q,
            ))
        }
        CodecId::WebpQ90 | CodecId::WebpQ80 => {
            let q_val = if codec == CodecId::WebpQ90 { 90 } else { 80 };
            let (wire_bytes, enc_ms, dec_ms, dec_px) = eval_webp(mip, q_val, tmp_dir)?;
            let pre_q = eval_pixel_quality(mip, &dec_px);
            let (rt_q, reenc_ms) = reencode_and_eval(mip, &dec_px);
            Ok(build_eval(
                codec,
                mip,
                wire_bytes,
                enc_ms,
                dec_ms,
                reenc_ms,
                pre_q,
                rt_q,
            ))
        }
        CodecId::JxlD10 | CodecId::JxlD20 | CodecId::JxlD30 => {
            let dist = match codec {
                CodecId::JxlD10 => 1.0,
                CodecId::JxlD20 => 2.0,
                _ => 3.0,
            };
            let (wire_bytes, enc_ms, dec_ms, dec_px) = eval_jxl(mip, dist, tmp_dir)?;
            let pre_q = eval_pixel_quality(mip, &dec_px);
            let (rt_q, reenc_ms) = reencode_and_eval(mip, &dec_px);
            Ok(build_eval(
                codec,
                mip,
                wire_bytes,
                enc_ms,
                dec_ms,
                reenc_ms,
                pre_q,
                rt_q,
            ))
        }
        CodecId::AvifRavifQ82 => {
            let (wire_bytes, enc_ms, dec_ms, dec_px) = eval_avif_ravif(mip, 82.0, tmp_dir)?;
            let pre_q = eval_pixel_quality(mip, &dec_px);
            let (rt_q, reenc_ms) = reencode_and_eval(mip, &dec_px);
            Ok(build_eval(
                codec,
                mip,
                wire_bytes,
                enc_ms,
                dec_ms,
                reenc_ms,
                pre_q,
                rt_q,
            ))
        }
        CodecId::AvifAomCrf18 | CodecId::AvifAomCrf24 | CodecId::AvifAomCrf30 | CodecId::AvifAomCrf36 => {
            let crf = match codec {
                CodecId::AvifAomCrf18 => 18,
                CodecId::AvifAomCrf24 => 24,
                CodecId::AvifAomCrf30 => 30,
                _ => 36,
            };
            let (wire_bytes, enc_ms, dec_ms, dec_px) = eval_avif_aom(mip, crf, tmp_dir)?;
            let pre_q = eval_pixel_quality(mip, &dec_px);
            let (rt_q, reenc_ms) = reencode_and_eval(mip, &dec_px);
            Ok(build_eval(
                codec,
                mip,
                wire_bytes,
                enc_ms,
                dec_ms,
                reenc_ms,
                pre_q,
                rt_q,
            ))
        }
    }
    .map(|mut ev| {
        ev.bpp = (ev.wire_bytes as f64 * 8.0) / pixels;
        ev
    })
}

fn build_eval(
    codec: CodecId,
    mip: &BenchMip,
    wire_bytes: usize,
    encode_ms: f64,
    wire_decode_ms: f64,
    bcn_reencode_ms: f64,
    pre_reencode_quality: QualityMetrics,
    roundtrip_quality: QualityMetrics,
) -> CodecEval {
    let raw_bcn_bytes = mip.raw_bcn.len();
    let ratio_vs_raw = raw_bcn_bytes as f64 / wire_bytes.max(1) as f64;
    let bpp = (wire_bytes as f64 * 8.0) / (mip.pixels() as f64);
    CodecEval {
        codec: codec.name().to_string(),
        texture: mip.name.clone(),
        format: mip.format.ue_name().to_string(),
        role: mip.role.label().to_string(),
        width: mip.width,
        height: mip.height,
        raw_bcn_bytes,
        wire_bytes,
        ratio_vs_raw,
        bpp,
        encode_ms,
        wire_decode_ms,
        bcn_reencode_ms,
        total_client_ms: wire_decode_ms + bcn_reencode_ms,
        pre_reencode_quality,
        roundtrip_quality,
    }
}

fn eval_pixel_quality(mip: &BenchMip, dec_px: &[u8]) -> QualityMetrics {
    if mip.is_normal() {
        evaluate_normal_xy(&mip.ref_pixels, dec_px, mip.width, mip.height)
    } else {
        evaluate_rgba(&mip.ref_pixels, dec_px, mip.width, mip.height, mip.has_active_alpha)
    }
}

fn eval_bcn_quality(mip: &BenchMip, bcn: &[u8]) -> QualityMetrics {
    match mip.format {
        PixelFormat::Dxt1 => {
            let dec = decode_bc1(bcn, mip.width, mip.height);
            evaluate_rgba(&mip.ref_pixels, &dec, mip.width, mip.height, false)
        }
        PixelFormat::Dxt5 => {
            let dec = decode_bc3(bcn, mip.width, mip.height);
            evaluate_rgba(&mip.ref_pixels, &dec, mip.width, mip.height, mip.has_active_alpha)
        }
        PixelFormat::Bc5 => {
            let dec = decode_bc5_xy(bcn, mip.width, mip.height);
            evaluate_normal_xy(&mip.ref_pixels, &dec, mip.width, mip.height)
        }
        _ => eval_pixel_quality(mip, bcn),
    }
}

fn reencode_and_eval(mip: &BenchMip, dec_px: &[u8]) -> (QualityMetrics, f64) {
    let t0 = Instant::now();
    let reencoded = match mip.format {
        PixelFormat::Dxt1 => encode_bc1(dec_px, mip.width, mip.height),
        PixelFormat::Dxt5 => encode_bc3(dec_px, mip.width, mip.height),
        PixelFormat::Bc5 => encode_bc5_xy(dec_px, mip.width, mip.height),
        _ => dec_px.to_vec(),
    };
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    let q = eval_bcn_quality(mip, &reencoded);
    (q, ms)
}

// ============================================================================
// PNG-Sub-Filter + Zstd (Lossless pixel-domain baseline)
// ============================================================================

fn png_sub_filter_encode(mip: &BenchMip) -> Vec<u8> {
    let w = mip.width as usize;
    let h = mip.height as usize;
    let (src, bpp) = if mip.is_normal() {
        (mip.ref_pixels.clone(), 2usize)
    } else if mip.has_active_alpha {
        (mip.ref_pixels.clone(), 4usize)
    } else {
        // Strip constant 255 alpha
        let mut rgb = Vec::with_capacity(w * h * 3);
        for px in mip.ref_pixels.chunks_exact(4) {
            rgb.extend_from_slice(&px[0..3]);
        }
        (rgb, 3usize)
    };
    let stride = w * bpp;
    let mut out = vec![0u8; src.len()];
    for y in 0..h {
        let row = y * stride;
        for x in 0..stride {
            let left = if x >= bpp { src[row + x - bpp] } else { 0 };
            let up = if y > 0 { src[row - stride + x] } else { 0 };
            let pred = ((left as u16 + up as u16) >> 1) as u8;
            out[row + x] = src[row + x].wrapping_sub(pred);
        }
    }
    out
}

fn png_sub_filter_decode(filt: &[u8], mip: &BenchMip) -> Vec<u8> {
    let w = mip.width as usize;
    let h = mip.height as usize;
    let bpp = if mip.is_normal() {
        2usize
    } else if mip.has_active_alpha {
        4usize
    } else {
        3usize
    };
    let stride = w * bpp;
    let mut dec = vec![0u8; filt.len()];
    for y in 0..h {
        let row = y * stride;
        for x in 0..stride {
            let left = if x >= bpp { dec[row + x - bpp] } else { 0 };
            let up = if y > 0 { dec[row - stride + x] } else { 0 };
            let pred = ((left as u16 + up as u16) >> 1) as u8;
            dec[row + x] = filt[row + x].wrapping_add(pred);
        }
    }
    if bpp == 3 {
        let mut rgba = vec![255u8; w * h * 4];
        for (i, rgb) in dec.chunks_exact(3).enumerate() {
            rgba[i * 4] = rgb[0];
            rgba[i * 4 + 1] = rgb[1];
            rgba[i * 4 + 2] = rgb[2];
        }
        rgba
    } else {
        dec
    }
}

// ============================================================================
// Pure-Rust SIMD JPEG (`jpeg-encoder` + `zune-jpeg`)
// ============================================================================

fn encode_jpeg_plane(plane: &[u8], w: u16, h: u16, color: ColorType, q: u8, s444: bool) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut enc = JpegEncoder::new(&mut out, q);
    if s444 {
        enc.set_sampling_factor(SamplingFactor::R_4_4_4);
    }
    enc.encode(plane, w, h, color)
        .map_err(|e| format!("jpeg encode error: {e}"))?;
    Ok(out)
}

fn decode_jpeg_bytes(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut dec = JpegDecoder::new(bytes);
    dec.decode().map_err(|e| format!("zune-jpeg decode error: {e}"))
}

fn eval_jpeg(mip: &BenchMip, q: u8, s444: bool) -> Result<(usize, f64, f64, Vec<u8>), String> {
    let w = mip.width as u16;
    let h = mip.height as u16;
    let n = mip.pixels();

    if mip.is_normal() {
        // Specialized BC5 normal mode: 2 independent full-res grayscale luma planes (X, Y)
        let mut px = Vec::with_capacity(n);
        let mut py = Vec::with_capacity(n);
        for c in mip.ref_pixels.chunks_exact(2) {
            px.push(c[0]);
            py.push(c[1]);
        }
        let t0 = Instant::now();
        let bx = encode_jpeg_plane(&px, w, h, ColorType::Luma, q, true)?;
        let by = encode_jpeg_plane(&py, w, h, ColorType::Luma, q, true)?;
        let enc_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = Instant::now();
        let dx = decode_jpeg_bytes(&bx)?;
        let dy = decode_jpeg_bytes(&by)?;
        let mut xy = vec![128u8; n * 2];
        for i in 0..n {
            xy[i * 2] = dx[i];
            xy[i * 2 + 1] = dy[i];
        }
        let dec_ms = t1.elapsed().as_secs_f64() * 1000.0;
        return Ok((bx.len() + by.len(), enc_ms, dec_ms, xy));
    }

    let mut rgb = Vec::with_capacity(n * 3);
    let mut alpha = Vec::new();
    if mip.has_active_alpha {
        alpha.reserve(n);
    }
    for px in mip.ref_pixels.chunks_exact(4) {
        rgb.extend_from_slice(&px[0..3]);
        if mip.has_active_alpha {
            alpha.push(px[3]);
        }
    }

    let t0 = Instant::now();
    let b_rgb = encode_jpeg_plane(&rgb, w, h, ColorType::Rgb, q, s444)?;
    let b_a = if mip.has_active_alpha {
        Some(encode_jpeg_plane(&alpha, w, h, ColorType::Luma, q, true)?)
    } else {
        None
    };
    let enc_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    let d_rgb = decode_jpeg_bytes(&b_rgb)?;
    let d_a = match &b_a {
        Some(ba) => Some(decode_jpeg_bytes(ba)?),
        None => None,
    };
    let mut rgba = vec![255u8; n * 4];
    for i in 0..n {
        rgba[i * 4] = d_rgb[i * 3];
        rgba[i * 4 + 1] = d_rgb[i * 3 + 1];
        rgba[i * 4 + 2] = d_rgb[i * 3 + 2];
        if let Some(ref da) = d_a {
            rgba[i * 4 + 3] = da[i];
        }
    }
    let dec_ms = t1.elapsed().as_secs_f64() * 1000.0;
    let total_bytes = b_rgb.len() + b_a.as_ref().map_or(0, Vec::len);
    Ok((total_bytes, enc_ms, dec_ms, rgba))
}

/// Control experiment: encodes BC5 normal as standard 4:2:0 RGB photo JPEG to prove why
/// standard chroma-subsampled RGB codecs mangle tangent-space normal maps!
fn eval_jpeg_naive_rgb_bc5(mip: &BenchMip, q: u8) -> Result<(usize, f64, f64, Vec<u8>), String> {
    let w = mip.width as u16;
    let h = mip.height as u16;
    let n = mip.pixels();
    let rgba = normal_xy_to_rgba(&mip.ref_pixels);
    let mut rgb = Vec::with_capacity(n * 3);
    for px in rgba.chunks_exact(4) {
        rgb.extend_from_slice(&px[0..3]);
    }
    let t0 = Instant::now();
    let b = encode_jpeg_plane(&rgb, w, h, ColorType::Rgb, q, false)?;
    let enc_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    let d = decode_jpeg_bytes(&b)?;
    let mut xy = vec![128u8; n * 2];
    for i in 0..n {
        xy[i * 2] = d[i * 3];
        xy[i * 2 + 1] = d[i * 3 + 1];
    }
    let dec_ms = t1.elapsed().as_secs_f64() * 1000.0;
    Ok((b.len(), enc_ms, dec_ms, xy))
}

// ============================================================================
// PNG helper for piping lossless input frames into ffmpeg (libwebp / libjxl / libaom-av1)
// ============================================================================

fn write_png_bytes(data: &[u8], w: u32, h: u32, ct: png::ColorType) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut buf, w, h);
        enc.set_color(ct);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        let mut writer = enc.write_header().map_err(|e| format!("png hdr: {e}"))?;
        writer.write_image_data(data).map_err(|e| format!("png write: {e}"))?;
    }
    Ok(buf)
}

fn run_ffmpeg_encode(input_png: &[u8], out_path: &PathBuf, extra_args: &[&str]) -> Result<Vec<u8>, String> {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-hide_banner", "-loglevel", "error", "-y", "-f", "png_pipe", "-i", "pipe:0"]);
    cmd.args(extra_args);
    cmd.arg(out_path);
    cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| format!("spawn ffmpeg: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(input_png)
            .map_err(|e| format!("write png to ffmpeg: {e}"))?;
    }
    let output = child.wait_with_output().map_err(|e| format!("wait ffmpeg: {e}"))?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(format!("ffmpeg encode failed: {err}"));
    }
    std::fs::read(out_path).map_err(|e| format!("read ffmpeg output: {e}"))
}

// ============================================================================
// WebP: `ffmpeg -c:v libwebp` encode + in-process pure-Rust `image-webp` decode
// ============================================================================

fn decode_webp_inprocess(bytes: &[u8], expect_alpha: bool) -> Result<Vec<u8>, String> {
    let mut dec = WebPDecoder::new(Cursor::new(bytes))
        .map_err(|e| format!("image-webp init: {e:?}"))?;
    let (w, h) = dec.dimensions();
    let has_a = dec.has_alpha();
    let buf_sz = dec
        .output_buffer_size()
        .ok_or_else(|| "webp size overflow".to_string())?;
    let mut raw = vec![0u8; buf_sz];
    dec.read_image(&mut raw)
        .map_err(|e| format!("image-webp decode: {e:?}"))?;
    let n = (w as usize) * (h as usize);
    if has_a {
        Ok(raw)
    } else if expect_alpha {
        let mut rgba = vec![255u8; n * 4];
        for i in 0..n {
            rgba[i * 4] = raw[i * 3];
            rgba[i * 4 + 1] = raw[i * 3 + 1];
            rgba[i * 4 + 2] = raw[i * 3 + 2];
        }
        Ok(rgba)
    } else {
        let mut rgba = vec![255u8; n * 4];
        for i in 0..n {
            rgba[i * 4] = raw[i * 3];
            rgba[i * 4 + 1] = raw[i * 3 + 1];
            rgba[i * 4 + 2] = raw[i * 3 + 2];
        }
        Ok(rgba)
    }
}

fn eval_webp(mip: &BenchMip, q: u32, tmp_dir: &PathBuf) -> Result<(usize, f64, f64, Vec<u8>), String> {
    let q_str = q.to_string();
    let n = mip.pixels();
    if mip.is_normal() {
        // 2-plane grayscale XY encoded as two independent WebP luma images (avoids 4:2:0 normal corruption!)
        let mut px = Vec::with_capacity(n);
        let mut py = Vec::with_capacity(n);
        for c in mip.ref_pixels.chunks_exact(2) {
            px.push(c[0]);
            py.push(c[1]);
        }
        let png_x = write_png_bytes(&px, mip.width, mip.height, png::ColorType::Grayscale)?;
        let png_y = write_png_bytes(&py, mip.width, mip.height, png::ColorType::Grayscale)?;
        let out_x = tmp_dir.join("tmp_x.webp");
        let out_y = tmp_dir.join("tmp_y.webp");
        let t0 = Instant::now();
        let bx = run_ffmpeg_encode(
            &png_x,
            &out_x,
            &["-c:v", "libwebp", "-quality", &q_str, "-compression_level", "3"],
        )?;
        let by = run_ffmpeg_encode(
            &png_y,
            &out_y,
            &["-c:v", "libwebp", "-quality", &q_str, "-compression_level", "3"],
        )?;
        let enc_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = Instant::now();
        let dx = decode_webp_inprocess(&bx, false)?;
        let dy = decode_webp_inprocess(&by, false)?;
        let mut xy = vec![128u8; n * 2];
        for i in 0..n {
            xy[i * 2] = dx[i * 4];
            xy[i * 2 + 1] = dy[i * 4];
        }
        let dec_ms = t1.elapsed().as_secs_f64() * 1000.0;
        return Ok((bx.len() + by.len(), enc_ms, dec_ms, xy));
    }

    // Encode RGB and Alpha as independent WebP streams when alpha is active so libwebp NEVER
    // zeroes/corrupts RGB under alpha==0 (critical for ARK packed roughness/mask & foliage dilation!).
    let mut rgb = Vec::with_capacity(n * 3);
    let mut alpha = Vec::new();
    if mip.has_active_alpha {
        alpha.reserve(n);
    }
    for p in mip.ref_pixels.chunks_exact(4) {
        rgb.extend_from_slice(&p[0..3]);
        if mip.has_active_alpha {
            alpha.push(p[3]);
        }
    }
    let png_rgb = write_png_bytes(&rgb, mip.width, mip.height, png::ColorType::Rgb)?;
    let out_rgb = tmp_dir.join("tmp_rgb.webp");
    let out_a = tmp_dir.join("tmp_a.webp");
    let t0 = Instant::now();
    let b_rgb = run_ffmpeg_encode(
        &png_rgb,
        &out_rgb,
        &["-c:v", "libwebp", "-quality", &q_str, "-compression_level", "3"],
    )?;
    let b_a = if mip.has_active_alpha {
        let png_a = write_png_bytes(&alpha, mip.width, mip.height, png::ColorType::Grayscale)?;
        Some(run_ffmpeg_encode(
            &png_a,
            &out_a,
            &["-c:v", "libwebp", "-quality", &q_str, "-compression_level", "3"],
        )?)
    } else {
        None
    };
    let enc_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    let mut rgba = decode_webp_inprocess(&b_rgb, false)?;
    if let Some(ref ba) = b_a {
        let da = decode_webp_inprocess(ba, false)?;
        for i in 0..n {
            rgba[i * 4 + 3] = da[i * 4];
        }
    }
    let dec_ms = t1.elapsed().as_secs_f64() * 1000.0;
    Ok((b_rgb.len() + b_a.as_ref().map_or(0, Vec::len), enc_ms, dec_ms, rgba))
}

// ============================================================================
// JPEG XL: `ffmpeg -c:v libjxl` encode + in-process pure-Rust `jxl-oxide` decode
// ============================================================================

fn decode_jxl_inprocess(bytes: &[u8]) -> Result<(Vec<u8>, usize), String> {
    let image = JxlImage::builder()
        .read(Cursor::new(bytes))
        .map_err(|e| format!("jxl-oxide header: {e:?}"))?;
    let render = image
        .render_frame(0)
        .map_err(|e| format!("jxl-oxide render: {e:?}"))?;
    let fb = render.image_all_channels();
    let ch = fb.channels();
    let buf = fb.buf();
    let mut out = Vec::with_capacity(buf.len());
    for &v in buf {
        out.push((v.clamp(0.0, 1.0) * 255.0).round() as u8);
    }
    Ok((out, ch))
}

fn eval_jxl(mip: &BenchMip, distance: f32, tmp_dir: &PathBuf) -> Result<(usize, f64, f64, Vec<u8>), String> {
    let d_str = format!("{distance:.2}");
    let n = mip.pixels();
    if mip.is_normal() {
        let mut px = Vec::with_capacity(n);
        let mut py = Vec::with_capacity(n);
        for c in mip.ref_pixels.chunks_exact(2) {
            px.push(c[0]);
            py.push(c[1]);
        }
        let png_x = write_png_bytes(&px, mip.width, mip.height, png::ColorType::Grayscale)?;
        let png_y = write_png_bytes(&py, mip.width, mip.height, png::ColorType::Grayscale)?;
        let out_x = tmp_dir.join("tmp_x.jxl");
        let out_y = tmp_dir.join("tmp_y.jxl");
        let t0 = Instant::now();
        let bx = run_ffmpeg_encode(
            &png_x,
            &out_x,
            &["-c:v", "libjxl", "-distance", &d_str, "-effort", "5"],
        )?;
        let by = run_ffmpeg_encode(
            &png_y,
            &out_y,
            &["-c:v", "libjxl", "-distance", &d_str, "-effort", "5"],
        )?;
        let enc_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = Instant::now();
        let (dx, chx) = decode_jxl_inprocess(&bx)?;
        let (dy, chy) = decode_jxl_inprocess(&by)?;
        let mut xy = vec![128u8; n * 2];
        for i in 0..n {
            xy[i * 2] = dx[i * chx];
            xy[i * 2 + 1] = dy[i * chy];
        }
        let dec_ms = t1.elapsed().as_secs_f64() * 1000.0;
        return Ok((bx.len() + by.len(), enc_ms, dec_ms, xy));
    }

    // Encode RGB and Alpha as independent JXL streams so libjxl NEVER premultiplies/zeroes RGB
    // under alpha==0 (ARK DXT5 stores non-premultiplied foliage dilation & packed PBR roughness!).
    let mut rgb = Vec::with_capacity(n * 3);
    let mut alpha = Vec::new();
    if mip.has_active_alpha {
        alpha.reserve(n);
    }
    for p in mip.ref_pixels.chunks_exact(4) {
        rgb.extend_from_slice(&p[0..3]);
        if mip.has_active_alpha {
            alpha.push(p[3]);
        }
    }
    let png_rgb = write_png_bytes(&rgb, mip.width, mip.height, png::ColorType::Rgb)?;
    let out_rgb = tmp_dir.join("tmp_rgb.jxl");
    let out_a = tmp_dir.join("tmp_a.jxl");
    let t0 = Instant::now();
    let b_rgb = run_ffmpeg_encode(
        &png_rgb,
        &out_rgb,
        &["-c:v", "libjxl", "-distance", &d_str, "-effort", "5"],
    )?;
    let b_a = if mip.has_active_alpha {
        let png_a = write_png_bytes(&alpha, mip.width, mip.height, png::ColorType::Grayscale)?;
        Some(run_ffmpeg_encode(
            &png_a,
            &out_a,
            &["-c:v", "libjxl", "-distance", &d_str, "-effort", "5"],
        )?)
    } else {
        None
    };
    let enc_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    let (raw_rgb, ch_rgb) = decode_jxl_inprocess(&b_rgb)?;
    let mut rgba = vec![255u8; n * 4];
    for i in 0..n {
        rgba[i * 4] = raw_rgb[i * ch_rgb];
        rgba[i * 4 + 1] = raw_rgb[i * ch_rgb + 1.min(ch_rgb - 1)];
        rgba[i * 4 + 2] = raw_rgb[i * ch_rgb + 2.min(ch_rgb - 1)];
    }
    if let Some(ref ba) = b_a {
        let (raw_a, ch_a) = decode_jxl_inprocess(ba)?;
        for i in 0..n {
            rgba[i * 4 + 3] = raw_a[i * ch_a];
        }
    }
    let dec_ms = t1.elapsed().as_secs_f64() * 1000.0;
    Ok((b_rgb.len() + b_a.as_ref().map_or(0, Vec::len), enc_ms, dec_ms, rgba))
}

// ============================================================================
// AVIF / AV1-Still: `ravif` (pure-Rust encode) + `libaom-av1` (ffmpeg) + `libdav1d` decode
// ============================================================================

fn decode_av1_with_dav1d(path: &PathBuf, pix_fmt: &str, expected_bytes: usize) -> Result<(Vec<u8>, f64), String> {
    // Measure pure decode time by running libdav1d (note: we also measure amortized batch decode
    // separately in `benchmark_av1_decode_throughput` to remove ~25 ms Windows CreateProcess overhead!).
    let t0 = Instant::now();
    let out = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-c:v",
            "libdav1d",
            "-i",
        ])
        .arg(path)
        .args(["-f", "rawvideo", "-pix_fmt", pix_fmt, "pipe:1"])
        .output()
        .map_err(|e| format!("ffmpeg dav1d: {e}"))?;
    let wall_ms = t0.elapsed().as_secs_f64() * 1000.0;
    if !out.status.success() {
        return Err(format!(
            "dav1d decode failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    if out.stdout.len() < expected_bytes {
        return Err(format!(
            "dav1d short read: got {}, expected {}",
            out.stdout.len(),
            expected_bytes
        ));
    }
    Ok((out.stdout[..expected_bytes].to_vec(), wall_ms))
}

fn eval_avif_ravif(mip: &BenchMip, quality: f32, tmp_dir: &PathBuf) -> Result<(usize, f64, f64, Vec<u8>), String> {
    let n = mip.pixels();
    let w = mip.width as usize;
    let h = mip.height as usize;

    if mip.is_normal() {
        // Pack X and Y into RGB with 4:4:4 (ColorModel::RGB) -> ravif
        let rgb_px: Vec<rgb::RGB8> = mip
            .ref_pixels
            .chunks_exact(2)
            .map(|c| rgb::RGB8::new(c[0], c[1], 128))
            .collect();
        let t0 = Instant::now();
        let enc = ravif::Encoder::new()
            .with_quality(quality)
            .with_speed(8)
            .with_internal_color_model(ravif::ColorModel::RGB)
            .encode_rgb(ravif::Img::new(&rgb_px, w, h))
            .map_err(|e| format!("ravif encode: {e:?}"))?;
        let enc_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let out_p = tmp_dir.join("tmp_ravif_n.avif");
        std::fs::write(&out_p, &enc.avif_file).map_err(|e| e.to_string())?;
        let (rgb_dec, dec_ms) = decode_av1_with_dav1d(&out_p, "rgb24", n * 3)?;
        let mut xy = vec![128u8; n * 2];
        for i in 0..n {
            xy[i * 2] = rgb_dec[i * 3];
            xy[i * 2 + 1] = rgb_dec[i * 3 + 1];
        }
        return Ok((enc.avif_file.len(), enc_ms, dec_ms, xy));
    }

    let t0 = Instant::now();
    let color_model = if mip.role == TextureRole::MaskPacked {
        ravif::ColorModel::RGB
    } else {
        ravif::ColorModel::YCbCr
    };
    let enc = if mip.has_active_alpha {
        let px: Vec<rgb::RGBA8> = mip
            .ref_pixels
            .chunks_exact(4)
            .map(|c| rgb::RGBA8::new(c[0], c[1], c[2], c[3]))
            .collect();
        ravif::Encoder::new()
            .with_quality(quality)
            .with_alpha_quality(quality)
            .with_speed(8)
            .with_alpha_color_mode(ravif::AlphaColorMode::UnassociatedDirty)
            .with_internal_color_model(color_model)
            .encode_rgba(ravif::Img::new(&px, w, h))
            .map_err(|e| format!("ravif rgba encode: {e:?}"))?
    } else {
        let px: Vec<rgb::RGB8> = mip
            .ref_pixels
            .chunks_exact(4)
            .map(|c| rgb::RGB8::new(c[0], c[1], c[2]))
            .collect();
        ravif::Encoder::new()
            .with_quality(quality)
            .with_speed(8)
            .with_internal_color_model(color_model)
            .encode_rgb(ravif::Img::new(&px, w, h))
            .map_err(|e| format!("ravif rgb encode: {e:?}"))?
    };
    let enc_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let out_p = tmp_dir.join("tmp_ravif.avif");
    std::fs::write(&out_p, &enc.avif_file).map_err(|e| e.to_string())?;
    if mip.has_active_alpha {
        // AVIF alpha is stored as a separate auxiliary item; decode via ffmpeg default demuxer
        let (rgba, dec_ms) = decode_av1_with_dav1d(&out_p, "rgba", n * 4)?;
        Ok((enc.avif_file.len(), enc_ms, dec_ms, rgba))
    } else {
        let (rgb, dec_ms) = decode_av1_with_dav1d(&out_p, "rgb24", n * 3)?;
        let mut rgba = vec![255u8; n * 4];
        for i in 0..n {
            rgba[i * 4] = rgb[i * 3];
            rgba[i * 4 + 1] = rgb[i * 3 + 1];
            rgba[i * 4 + 2] = rgb[i * 3 + 2];
        }
        Ok((enc.avif_file.len(), enc_ms, dec_ms, rgba))
    }
}

fn eval_avif_aom(mip: &BenchMip, crf: u32, tmp_dir: &PathBuf) -> Result<(usize, f64, f64, Vec<u8>), String> {
    let crf_str = crf.to_string();
    let n = mip.pixels();
    let vf_gray = "scale=in_range=full:out_range=full,format=gray,setparams=colorspace=bt709:color_primaries=bt709:color_trc=bt709:range=pc";

    if mip.is_normal() {
        // 2 independent full-res AV1 grayscale luma frames (X and Y) in IVF container (minimal 32B header!)
        let mut px = Vec::with_capacity(n);
        let mut py = Vec::with_capacity(n);
        for c in mip.ref_pixels.chunks_exact(2) {
            px.push(c[0]);
            py.push(c[1]);
        }
        let png_x = write_png_bytes(&px, mip.width, mip.height, png::ColorType::Grayscale)?;
        let png_y = write_png_bytes(&py, mip.width, mip.height, png::ColorType::Grayscale)?;
        let out_x = tmp_dir.join("tmp_aom_x.ivf");
        let out_y = tmp_dir.join("tmp_aom_y.ivf");
        let t0 = Instant::now();
        let bx = run_ffmpeg_encode(
            &png_x,
            &out_x,
            &[
                "-vf", vf_gray,
                "-c:v", "libaom-av1", "-still-picture", "1", "-crf", &crf_str, "-b:v", "0",
                "-cpu-used", "6", "-row-mt", "1", "-tiles", "2x2",
            ],
        )?;
        let by = run_ffmpeg_encode(
            &png_y,
            &out_y,
            &[
                "-vf", vf_gray,
                "-c:v", "libaom-av1", "-still-picture", "1", "-crf", &crf_str, "-b:v", "0",
                "-cpu-used", "6", "-row-mt", "1", "-tiles", "2x2",
            ],
        )?;
        let enc_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let (dx, dmx) = decode_av1_with_dav1d(&out_x, "gray", n)?;
        let (dy, dmy) = decode_av1_with_dav1d(&out_y, "gray", n)?;
        let mut xy = vec![128u8; n * 2];
        for i in 0..n {
            xy[i * 2] = dx[i];
            xy[i * 2 + 1] = dy[i];
        }
        return Ok((bx.len() + by.len(), enc_ms, dmx + dmy, xy));
    }

    let vf_color = if mip.role == TextureRole::MaskPacked {
        "scale=in_range=full:out_range=full,format=yuv444p,setparams=colorspace=bt709:color_primaries=bt709:color_trc=bt709:range=pc"
    } else {
        "scale=in_range=full:out_range=full,format=yuv420p,setparams=colorspace=bt709:color_primaries=bt709:color_trc=bt709:range=pc"
    };
    let mut rgb = Vec::with_capacity(n * 3);
    let mut alpha = Vec::new();
    if mip.has_active_alpha {
        alpha.reserve(n);
    }
    for p in mip.ref_pixels.chunks_exact(4) {
        rgb.extend_from_slice(&p[0..3]);
        if mip.has_active_alpha {
            alpha.push(p[3]);
        }
    }
    let png_rgb = write_png_bytes(&rgb, mip.width, mip.height, png::ColorType::Rgb)?;
    let out_rgb = tmp_dir.join("tmp_aom_rgb.ivf");
    let out_a = tmp_dir.join("tmp_aom_a.ivf");

    let t0 = Instant::now();
    let b_rgb = run_ffmpeg_encode(
        &png_rgb,
        &out_rgb,
        &[
            "-vf", vf_color,
            "-c:v", "libaom-av1", "-still-picture", "1", "-crf", &crf_str, "-b:v", "0",
            "-cpu-used", "6", "-row-mt", "1", "-tiles", "2x2",
        ],
    )?;
    let b_a = if mip.has_active_alpha {
        let png_a = write_png_bytes(&alpha, mip.width, mip.height, png::ColorType::Grayscale)?;
        Some(run_ffmpeg_encode(
            &png_a,
            &out_a,
            &[
                "-vf", vf_gray,
                "-c:v", "libaom-av1", "-still-picture", "1", "-crf", &crf_str, "-b:v", "0",
                "-cpu-used", "6", "-row-mt", "1", "-tiles", "2x2",
            ],
        )?)
    } else {
        None
    };
    let enc_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let (d_rgb, dm_rgb) = decode_av1_with_dav1d(&out_rgb, "rgb24", n * 3)?;
    let (d_a, dm_a) = if b_a.is_some() {
        let (da, dma) = decode_av1_with_dav1d(&out_a, "gray", n)?;
        (Some(da), dma)
    } else {
        (None, 0.0)
    };
    let mut rgba = vec![255u8; n * 4];
    for i in 0..n {
        rgba[i * 4] = d_rgb[i * 3];
        rgba[i * 4 + 1] = d_rgb[i * 3 + 1];
        rgba[i * 4 + 2] = d_rgb[i * 3 + 2];
        if let Some(ref da) = d_a {
            rgba[i * 4 + 3] = da[i];
        }
    }
    let total_bytes = b_rgb.len() + b_a.as_ref().map_or(0, Vec::len);
    Ok((total_bytes, enc_ms, dm_rgb + dm_a, rgba))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_dxt1_mip() -> BenchMip {
        let (w, h) = (128u32, 128u32);
        let mut rgba = vec![255u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                rgba[i] = ((x * 2 + (y / 4) * 3) % 256) as u8;
                rgba[i + 1] = ((y * 2) % 256) as u8;
                rgba[i + 2] = (((x ^ y) * 2) % 256) as u8;
            }
        }
        let raw_bcn = encode_bc1(&rgba, w, h);
        BenchMip::from_raw_mip(
            "synth_dxt1".into(),
            "synth_dxt1.uasset".into(),
            "Test".into(),
            PixelFormat::Dxt1,
            TextureRole::AlbedoOpaque,
            false,
            w,
            h,
            raw_bcn,
        )
    }

    fn synthetic_bc5_mip() -> BenchMip {
        let (w, h) = (128u32, 128u32);
        let mut xy = vec![128u8; (w * h * 2) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 2) as usize;
                let fx = (x as f32 / 32.0 * std::f32::consts::TAU).sin() * 0.4;
                let fy = (y as f32 / 32.0 * std::f32::consts::TAU).cos() * 0.4;
                xy[i] = ((fx * 0.5 + 0.5) * 255.0).round() as u8;
                xy[i + 1] = ((fy * 0.5 + 0.5) * 255.0).round() as u8;
            }
        }
        let raw_bcn = encode_bc5_xy(&xy, w, h);
        BenchMip::from_raw_mip(
            "synth_bc5".into(),
            "synth_bc5.uasset".into(),
            "Test".into(),
            PixelFormat::Bc5,
            TextureRole::NormalBc5,
            false,
            w,
            h,
            raw_bcn,
        )
    }

    #[test]
    fn pure_rust_codecs_roundtrip_cleanly_on_dxt1_and_bc5() {
        let tmp = std::env::temp_dir();
        let dxt1 = synthetic_dxt1_mip();
        for c in [
            CodecId::RawBcn,
            CodecId::ZstdBcnDefault,
            CodecId::BcnSoaZstd,
            CodecId::BcnRdoSoftZstd,
            CodecId::PngZstd,
            CodecId::JpegQ92,
        ] {
            let ev = evaluate_codec(&dxt1, c, &tmp).expect("codec eval");
            assert!(ev.wire_bytes > 0);
            assert!(ev.roundtrip_quality.ssim > 0.90, "{c:?} ssim={}", ev.roundtrip_quality.ssim);
        }

        let bc5 = synthetic_bc5_mip();
        let ev_soa = evaluate_codec(&bc5, CodecId::BcnSoaZstd, &tmp).unwrap();
        assert_eq!(ev_soa.roundtrip_quality.psnr_db, 99.99);
        let ev_jpg = evaluate_codec(&bc5, CodecId::JpegQ92, &tmp).unwrap();
        assert!(ev_jpg.roundtrip_quality.ssim > 0.98);
        assert!(ev_jpg.roundtrip_quality.normal_ang_mean_deg.unwrap() < 1.0);
    }
}
