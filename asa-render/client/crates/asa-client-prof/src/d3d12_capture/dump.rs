//! Atomic manifest & artifact flush, pure-Rust RT row-pitch unpacking & RGBA8 PNG encoding,
//! and bounded Windows D3D12 pass-boundary color RT readback (`ASA_CAPTURE_RT_READBACK=1`).

use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::metrics::json_escape;

use super::{CaptureStore, CapturedFrame, MANIFEST_SCHEMA_VERSION, dxgi_format_name};

/// Per-RT staging buffer ceiling (64 MiB — fits 4K `R16G16B16A16_FLOAT`).
pub const MAX_RT_READBACK_BYTES: usize = 64 * 1024 * 1024;
/// Total per-frame staging budget across all captured RDG passes (256 MiB).
pub const MAX_FRAME_RT_READBACK_BYTES: usize = 256 * 1024 * 1024;
/// Hard cap on the number of RT readbacks recorded in a single captured frame.
pub const MAX_RT_READBACKS_PER_FRAME: usize = 32;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

// =============================================================================
// 1. RT Readback Error, Metadata, Format Unpacking & Pure-Rust PNG Encoder
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RtReadbackError {
    ZeroDimensions,
    MsaaNotSupported(u32),
    UnsupportedFormat(u32),
    ExceedsByteBudget { required: usize, budget: usize },
    InvalidRowPitch { row_pitch: usize, min_bytes: usize },
    BufferTooSmall { actual: usize, needed: usize },
    InvalidRgbaLength { actual: usize, expected: usize },
}

impl fmt::Display for RtReadbackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroDimensions => write!(f, "render target has zero width or height"),
            Self::MsaaNotSupported(c) => write!(f, "MSAA sample count {c} not supported"),
            Self::UnsupportedFormat(id) => write!(f, "unsupported DXGI format {id} ({})", dxgi_format_name(*id)),
            Self::ExceedsByteBudget { required, budget } => write!(f, "readback size {required} > budget {budget}"),
            Self::InvalidRowPitch { row_pitch, min_bytes } => {
                write!(f, "row_pitch {row_pitch} < tight row {min_bytes}")
            }
            Self::BufferTooSmall { actual, needed } => write!(f, "readback slice {actual} < required {needed}"),
            Self::InvalidRgbaLength { actual, expected } => write!(f, "RGBA8 length {actual} != expected {expected}"),
        }
    }
}

impl std::error::Error for RtReadbackError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtReadbackMetadata {
    pub pass_index: usize,
    pub pass_name: String,
    pub pass_path: String,
    pub png_rel_path: String,
    pub meta_rel_path: String,
    pub width: u32,
    pub height: u32,
    pub dxgi_format: u32,
    pub sample_count: u32,
    /// Tight row pitch of the packed `.raw.bin` (`width * bytes_per_pixel`).
    pub row_pitch: u32,
    pub raw_byte_size: usize,
    pub rgba8_sha256: String,
    pub resource_id: Option<u64>,
    pub status: String,
    /// AOV slot (`rtv0`, `dsv`, `uav0`, ...).
    pub binding_slot: String,
    pub resource_ptr: usize,
    /// `"Texture2D"` or `"Texture3D"`.
    pub dimension: String,
    pub depth: u32,
    pub slice_pitch: u32,
    pub bytes_per_pixel: u32,
    pub raw_rel_path: String,
    pub raw_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtReadbackCapture {
    pub meta: RtReadbackMetadata,
    pub rgba8: Vec<u8>,
    /// Tightly packed lossless raw bytes (empty for legacy PNG-only captures).
    pub raw_tight: Vec<u8>,
}

/// Returns tight bytes-per-pixel for supported color RT formats (`None` = fail closed).
pub const fn dxgi_format_bpp(dxgi_format: u32) -> Option<usize> {
    match dxgi_format {
        61 => Some(1),      // R8_UNORM
        49 | 54 => Some(2), // R8G8_UNORM, R16_FLOAT
        23 | 24 | 26 | 27 | 28 | 29 | 34 | 41 | 87 | 90 | 91 => Some(4),
        9 | 10 | 11 | 16 => Some(8), // R16G16B16A16_*, R32G32_FLOAT
        2 => Some(16),               // R32G32B32A32_FLOAT
        _ => None,
    }
}

/// Sanitizes an RDG/PIX pass name into a safe cross-platform filename stem: `<idx>_<pass>`.
pub fn sanitize_pass_filename(pass_index: usize, pass_name: &str) -> String {
    let mut clean = String::with_capacity(pass_name.len().min(64));
    let mut prev_underscore = false;
    for ch in pass_name.chars() {
        if clean.len() >= 64 {
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '.' {
            clean.push(ch);
            prev_underscore = false;
        } else if !prev_underscore {
            clean.push('_');
            prev_underscore = true;
        }
    }
    let trimmed = clean.trim_matches('_');
    let stem = if trimmed.is_empty() { "pass" } else { trimmed };
    format!("{pass_index}_{stem}")
}

#[inline]
fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from((bits >> 15) & 1) << 31;
    let exp = u32::from((bits >> 10) & 0x1F);
    let mant = u32::from(bits & 0x03FF);
    let f32_bits = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            let (mut m, mut e) = (mant, -14i32);
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            sign | (((e + 127) as u32) << 23) | ((m & 0x03FF) << 13)
        }
    } else if exp == 31 {
        sign | (0xFF << 23) | (mant << 13)
    } else {
        sign | ((exp + 112) << 23) | (mant << 13)
    };
    f32::from_bits(f32_bits)
}

#[inline]
fn unpack_unsigned_fp(bits: u32, exp_bits: u32, mant_bits: u32) -> f32 {
    let exp_mask = (1u32 << exp_bits) - 1;
    let mant_mask = (1u32 << mant_bits) - 1;
    let exp = (bits >> mant_bits) & exp_mask;
    let mant = bits & mant_mask;
    if exp == 0 {
        if mant == 0 {
            0.0
        } else {
            (mant as f32) / ((1u32 << mant_bits) as f32) * 2.0f32.powi(-14)
        }
    } else if exp == exp_mask {
        if mant == 0 { f32::INFINITY } else { f32::NAN }
    } else {
        (1.0 + (mant as f32) / ((1u32 << mant_bits) as f32)) * 2.0f32.powi((exp as i32) - 15)
    }
}

#[inline]
fn norm_f32_to_u8(v: f32) -> u8 {
    if !v.is_finite() || v <= 0.0 {
        0
    } else if v >= 1.0 {
        255
    } else {
        (v * 255.0 + 0.5) as u8
    }
}

/// Unpacks a D3D12 readback staging buffer (with `row_pitch` padding) into tightly packed RGBA8
/// pixels, failing closed cleanly on MSAA, unsupported formats, or out-of-bounds layouts.
pub fn unpack_rt_to_rgba8(
    raw: &[u8],
    width: u32,
    height: u32,
    row_pitch: usize,
    dxgi_format: u32,
    sample_count: u32,
) -> Result<Vec<u8>, RtReadbackError> {
    if width == 0 || height == 0 {
        return Err(RtReadbackError::ZeroDimensions);
    }
    if sample_count > 1 {
        return Err(RtReadbackError::MsaaNotSupported(sample_count));
    }
    let Some(bpp) = dxgi_format_bpp(dxgi_format) else {
        return Err(RtReadbackError::UnsupportedFormat(dxgi_format));
    };
    let (w, h) = (width as usize, height as usize);
    let over = || RtReadbackError::ExceedsByteBudget {
        required: usize::MAX,
        budget: MAX_RT_READBACK_BYTES,
    };
    let tight_row = w.checked_mul(bpp).ok_or_else(over)?;
    if row_pitch < tight_row {
        return Err(RtReadbackError::InvalidRowPitch {
            row_pitch,
            min_bytes: tight_row,
        });
    }
    let needed = (h - 1)
        .checked_mul(row_pitch)
        .and_then(|n| n.checked_add(tight_row))
        .ok_or_else(over)?;
    if raw.len() < needed {
        return Err(RtReadbackError::BufferTooSmall {
            actual: raw.len(),
            needed,
        });
    }
    let out_len = w.checked_mul(h).and_then(|px| px.checked_mul(4)).ok_or_else(over)?;
    let mut rgba = vec![0u8; out_len];

    for y in 0..h {
        let src_row = &raw[y * row_pitch..y * row_pitch + tight_row];
        let dst_row = &mut rgba[y * w * 4..(y + 1) * w * 4];
        match dxgi_format {
            // PNG previews are forced opaque (`a=255`, color RTs carry no meaningful
            // alpha — `R10G10B10A2` alpha is 0 for HDR scene color and renders black
            // in viewers). `.raw.bin` stays bit-exact lossless.
            27 | 28 | 29 => {
                for (s, d) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
                    d.copy_from_slice(&[s[0], s[1], s[2], 255]);
                }
            }
            87 | 90 | 91 => {
                for (s, d) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
                    d.copy_from_slice(&[s[2], s[1], s[0], 255]);
                }
            }
            23 | 24 => {
                for (s, d) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
                    let v = u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
                    d[0] = (((v & 0x3FF) * 255 + 511) / 1023) as u8;
                    d[1] = ((((v >> 10) & 0x3FF) * 255 + 511) / 1023) as u8;
                    d[2] = ((((v >> 20) & 0x3FF) * 255 + 511) / 1023) as u8;
                    d[3] = 255;
                }
            }
            26 => {
                for (s, d) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
                    let v = u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
                    d[0] = norm_f32_to_u8(unpack_unsigned_fp(v & 0x7FF, 5, 6));
                    d[1] = norm_f32_to_u8(unpack_unsigned_fp((v >> 11) & 0x7FF, 5, 6));
                    d[2] = norm_f32_to_u8(unpack_unsigned_fp((v >> 22) & 0x3FF, 5, 5));
                    d[3] = 255;
                }
            }
            9 | 10 => {
                for (s, d) in src_row.chunks_exact(8).zip(dst_row.chunks_exact_mut(4)) {
                    for ch in 0..3 {
                        d[ch] = norm_f32_to_u8(f16_to_f32(u16::from_le_bytes([s[ch * 2], s[ch * 2 + 1]])));
                    }
                    d[3] = 255;
                }
            }
            11 => {
                for (s, d) in src_row.chunks_exact(8).zip(dst_row.chunks_exact_mut(4)) {
                    d.copy_from_slice(&[s[1], s[3], s[5], 255]);
                }
            }
            2 => {
                for (s, d) in src_row.chunks_exact(16).zip(dst_row.chunks_exact_mut(4)) {
                    for ch in 0..3 {
                        let o = ch * 4;
                        d[ch] = norm_f32_to_u8(f32::from_le_bytes([s[o], s[o + 1], s[o + 2], s[o + 3]]));
                    }
                    d[3] = 255;
                }
            }
            61 => {
                for (&v, d) in src_row.iter().zip(dst_row.chunks_exact_mut(4)) {
                    d.copy_from_slice(&[v, v, v, 255]);
                }
            }
            49 => {
                for (s, d) in src_row.chunks_exact(2).zip(dst_row.chunks_exact_mut(4)) {
                    d.copy_from_slice(&[s[0], s[1], 0, 255]);
                }
            }
            // Single/dual-channel float previews: grayscale from channel 0 (raw stays lossless).
            41 => {
                for (s, d) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
                    let g = norm_f32_to_u8(f32::from_le_bytes([s[0], s[1], s[2], s[3]]));
                    d.copy_from_slice(&[g, g, g, 255]);
                }
            }
            54 => {
                for (s, d) in src_row.chunks_exact(2).zip(dst_row.chunks_exact_mut(4)) {
                    let g = norm_f32_to_u8(f16_to_f32(u16::from_le_bytes([s[0], s[1]])));
                    d.copy_from_slice(&[g, g, g, 255]);
                }
            }
            34 => {
                for (s, d) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
                    let g = norm_f32_to_u8(f16_to_f32(u16::from_le_bytes([s[0], s[1]])));
                    let b = norm_f32_to_u8(f16_to_f32(u16::from_le_bytes([s[2], s[3]])));
                    d.copy_from_slice(&[g, b, 0, 255]);
                }
            }
            16 => {
                for (s, d) in src_row.chunks_exact(8).zip(dst_row.chunks_exact_mut(4)) {
                    let r = norm_f32_to_u8(f32::from_le_bytes([s[0], s[1], s[2], s[3]]));
                    let g = norm_f32_to_u8(f32::from_le_bytes([s[4], s[5], s[6], s[7]]));
                    d.copy_from_slice(&[r, g, 0, 255]);
                }
            }
            other => return Err(RtReadbackError::UnsupportedFormat(other)),
        }
    }
    Ok(rgba)
}

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let (mut a, mut b) = (1u32, 0u32);
    for chunk in data.chunks(5552) {
        for &byte in chunk {
            a += u32::from(byte);
            b += a;
        }
        a %= MOD;
        b %= MOD;
    }
    (b << 16) | a
}

fn push_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], payload: &[u8]) {
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    let crc_start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out.extend_from_slice(&crc32_ieee(&out[crc_start..]).to_be_bytes());
}

/// Encodes tightly packed `RGBA8` pixels into a standards-compliant PNG file (zero external crates).
/// Uses RFC 1950 zlib framing with stored DEFLATE blocks (<=65,535 bytes each).
pub fn encode_rgba8_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, RtReadbackError> {
    if width == 0 || height == 0 {
        return Err(RtReadbackError::ZeroDimensions);
    }
    let row_bytes = (width as usize).checked_mul(4).ok_or(RtReadbackError::ZeroDimensions)?;
    let expected = row_bytes
        .checked_mul(height as usize)
        .ok_or(RtReadbackError::ZeroDimensions)?;
    if rgba.len() != expected {
        return Err(RtReadbackError::InvalidRgbaLength {
            actual: rgba.len(),
            expected,
        });
    }

    let mut raw_scanlines = Vec::with_capacity((row_bytes + 1) * (height as usize));
    for row in rgba.chunks_exact(row_bytes) {
        raw_scanlines.push(0u8);
        raw_scanlines.extend_from_slice(row);
    }

    let num_blocks = raw_scanlines.len().div_ceil(65_535).max(1);
    let mut zlib = Vec::with_capacity(6 + raw_scanlines.len() + num_blocks * 5);
    zlib.extend_from_slice(&[0x78, 0x01]);
    for (idx, block) in raw_scanlines.chunks(65_535).enumerate() {
        let len = block.len() as u16;
        zlib.push(u8::from(idx + 1 == num_blocks));
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(block);
    }
    zlib.extend_from_slice(&adler32(&raw_scanlines).to_be_bytes());

    let mut png = Vec::with_capacity(64 + zlib.len());
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8;
    ihdr[9] = 6;
    push_png_chunk(&mut png, b"IHDR", &ihdr);
    push_png_chunk(&mut png, b"IDAT", &zlib);
    push_png_chunk(&mut png, b"IEND", &[]);
    Ok(png)
}

// =============================================================================
// 2. Atomic Manifest & Artifact Flush
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlushReport {
    pub out_dir: PathBuf,
    pub manifest_path: PathBuf,
    pub shaders_written: usize,
    pub shaders_reused: usize,
    pub rootsigs_written: usize,
    pub rootsigs_reused: usize,
    pub pso_count: usize,
    pub pass_count: usize,
    pub total_draws: u64,
    pub total_dispatches: u64,
    pub rt_readbacks_written: usize,
    pub raw_readbacks_written: usize,
}

fn write_file_atomic(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let fname = target.file_name().and_then(|s| s.to_str()).unwrap_or("artifact");
    let tmp_path = parent.join(format!(".{fname}.tmp.{}.{seq}", std::process::id()));
    {
        let mut f = fs::File::create(&tmp_path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    if let Err(err) = fs::rename(&tmp_path, target) {
        if target.exists() {
            let _ = fs::remove_file(target);
            fs::rename(&tmp_path, target).map_err(|e2| {
                let _ = fs::remove_file(&tmp_path);
                e2
            })?;
        } else {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
    }
    Ok(())
}

#[inline]
fn json_f32(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

fn fmt_opt_str(v: Option<&str>) -> String {
    v.map(|s| format!("\"{}\"", json_escape(s)))
        .unwrap_or_else(|| "null".to_owned())
}

fn fmt_opt_u64(v: Option<u64>) -> String {
    v.map(|n| n.to_string()).unwrap_or_else(|| "null".to_owned())
}

fn push_str_array<'a>(s: &mut String, items: impl Iterator<Item = &'a str>) {
    use std::fmt::Write as _;
    s.push('[');
    for (i, item) in items.enumerate() {
        if i > 0 {
            s.push_str(", ");
        }
        let _ = write!(s, "\"{}\"", json_escape(item));
    }
    s.push(']');
}

fn push_dxgi_array(s: &mut String, fmts: &[u32]) {
    use std::fmt::Write as _;
    s.push('[');
    for (i, &fmt) in fmts.iter().enumerate() {
        if i > 0 {
            s.push_str(", ");
        }
        let _ = write!(s, "{{\"dxgi\": {fmt}, \"name\": \"{}\"}}", dxgi_format_name(fmt));
    }
    s.push(']');
}

fn fmt_dsv_json(dsv: Option<u32>) -> String {
    match dsv {
        Some(fmt) if fmt != 0 => format!("{{\"dxgi\": {fmt}, \"name\": \"{}\"}}", dxgi_format_name(fmt)),
        _ => "null".to_owned(),
    }
}

fn rel_basename(rel: &str) -> String {
    rel.rsplit('/').next().unwrap_or(rel).to_owned()
}

/// Serializes a single AOV readback sidecar (`passes/<idx>_<pass>_<slot>.meta.json`).
/// Shared schema for Stage V1 Test 2 consumers, with legacy fields (`png_path`,
/// `dxgi_format_detail` object, `raw_byte_size`, ...) preserved for older tooling.
pub fn serialize_rt_meta_json(meta: &RtReadbackMetadata) -> String {
    let fmt_name = dxgi_format_name(meta.dxgi_format);
    let png_file = if meta.png_rel_path.is_empty() {
        "null".to_owned()
    } else {
        format!("\"{}\"", json_escape(&rel_basename(&meta.png_rel_path)))
    };
    format!(
        "{{\n  \"pass_index\": {},\n  \"pass_name\": \"{}\",\n  \"pass_path\": \"{}\",\n  \"binding_slot\": \"{}\",\n  \"resource_ptr\": \"0x{:x}\",\n  \"dxgi_format\": {},\n  \"dxgi_format_name\": \"DXGI_FORMAT_{}\",\n  \"dxgi_format_detail\": {{\"dxgi\": {}, \"name\": \"{}\"}},\n  \"dimension\": \"{}\",\n  \"width\": {},\n  \"height\": {},\n  \"depth\": {},\n  \"row_pitch\": {},\n  \"slice_pitch\": {},\n  \"bytes_per_pixel\": {},\n  \"raw_file\": \"{}\",\n  \"raw_path\": \"{}\",\n  \"png_file\": {},\n  \"png_path\": \"{}\",\n  \"sample_count\": {},\n  \"raw_byte_size\": {},\n  \"rgba8_sha256\": \"{}\",\n  \"raw_sha256\": \"{}\",\n  \"resource_id\": {},\n  \"status\": \"{}\"\n}}\n",
        meta.pass_index,
        json_escape(&meta.pass_name),
        json_escape(&meta.pass_path),
        json_escape(&meta.binding_slot),
        meta.resource_ptr,
        meta.dxgi_format,
        fmt_name,
        meta.dxgi_format,
        fmt_name,
        json_escape(&meta.dimension),
        meta.width,
        meta.height,
        meta.depth,
        meta.row_pitch,
        meta.slice_pitch,
        meta.bytes_per_pixel,
        json_escape(&rel_basename(&meta.raw_rel_path)),
        json_escape(&meta.raw_rel_path),
        png_file,
        json_escape(&meta.png_rel_path),
        meta.sample_count,
        meta.raw_byte_size,
        json_escape(&meta.rgba8_sha256),
        json_escape(&meta.raw_sha256),
        fmt_opt_u64(meta.resource_id),
        json_escape(&meta.status),
    )
}

/// Serializes the captured frame manifest to deterministic, pretty-printed JSON.
pub fn serialize_manifest_json(
    frame_index: u64,
    world_active: bool,
    store: &CaptureStore,
    frame: &CapturedFrame,
) -> String {
    use std::fmt::Write as _;

    let total_draws = frame.total_draw_instanced + frame.total_draw_indexed + frame.total_dispatch_mesh;
    let mut s = String::with_capacity(12_288);
    let _ = writeln!(
        s,
        "{{\n  \"schema_version\": {MANIFEST_SCHEMA_VERSION},\n  \"frame_index\": {frame_index},\n  \"world_active\": {world_active},"
    );
    let _ = writeln!(
        s,
        "  \"summary\": {{\n    \"total_passes\": {},\n    \"total_draws\": {total_draws},\n    \"total_draw_instanced\": {},\n    \"total_draw_indexed_instanced\": {},\n    \"total_dispatches\": {},\n    \"total_dispatch_mesh\": {},\n    \"total_execute_indirect\": {},\n    \"unique_shaders\": {},\n    \"unique_root_signatures\": {},\n    \"unique_psos\": {},\n    \"shader_dedup_hits\": {},\n    \"rootsig_dedup_hits\": {},\n    \"pso_dedup_hits\": {},\n    \"unresolved_pso_binds\": {},\n    \"tracked_resources\": {},\n    \"tracked_samplers\": {},\n    \"rt_readbacks_captured\": {},\n    \"rt_readbacks_skipped\": {},\n    \"pass_filter\": {},\n    \"events_truncated\": {}\n  }},",
        frame.passes.len(),
        frame.total_draw_instanced,
        frame.total_draw_indexed,
        frame.total_dispatches,
        frame.total_dispatch_mesh,
        frame.total_execute_indirect,
        store.shaders.len(),
        store.root_sigs.len(),
        store.psos.len(),
        store.shader_dedup_hits,
        store.rootsig_dedup_hits,
        store.pso_dedup_hits,
        frame.unresolved_pso_binds,
        store.resources.resources.len(),
        store.resources.samplers.len(),
        frame.rt_readbacks.len(),
        frame.rt_readbacks_skipped.len(),
        fmt_opt_str(frame.pass_filter.as_str()),
        frame.events_truncated,
    );

    s.push_str("  \"shaders\": [\n");
    for (i, (hash, sh)) in store.shaders.iter().enumerate() {
        let p = &sh.parsed;
        let comma = if i + 1 < store.shaders.len() { "," } else { "" };
        let dxil_v = p
            .dxil_version
            .map(|(a, b)| format!("\"{a}.{b}\""))
            .unwrap_or_else(|| "null".into());
        let part_names: Vec<String> = p.parts.iter().map(|pt| pt.fourcc_str()).collect();
        let _ = write!(
            s,
            "    {{\n      \"sha256\": \"{}\",\n      \"path\": \"shaders/{}.dxil\",\n      \"format\": \"{}\",\n      \"stage\": \"{}\",\n      \"shader_model\": \"{}_{}\",\n      \"dxil_version\": {dxil_v},\n      \"byte_size\": {},\n      \"container_size\": {},\n      \"has_bitcode\": {},\n      \"bitcode_size\": {},\n      \"has_embedded_root_signature\": {},\n      \"feature_flags\": {},\n      \"parts\": ",
            json_escape(hash),
            json_escape(hash),
            p.format.as_str(),
            p.stage.as_str(),
            p.stage.profile_prefix(),
            p.shader_model,
            p.blob_size,
            p.container_size,
            p.has_bitcode,
            p.bitcode_size,
            p.has_embedded_root_signature,
            fmt_opt_u64(p.feature_flags),
        );
        push_str_array(&mut s, part_names.iter().map(String::as_str));
        let _ = writeln!(s, "\n    }}{comma}");
    }
    s.push_str("  ],\n  \"root_signatures\": [\n");
    for (i, (hash, rs)) in store.root_sigs.iter().enumerate() {
        let p = &rs.parsed;
        let comma = if i + 1 < store.root_sigs.len() { "," } else { "" };
        let _ = writeln!(
            s,
            "    {{\n      \"sha256\": \"{}\",\n      \"path\": \"rootsigs/{}.rts0\",\n      \"byte_size\": {},\n      \"wrapped_in_dxbc\": {},\n      \"version\": {},\n      \"num_parameters\": {},\n      \"num_static_samplers\": {},\n      \"flags\": {}\n    }}{comma}",
            json_escape(hash),
            json_escape(hash),
            p.byte_size,
            p.wrapped_in_dxbc,
            p.version,
            p.num_parameters,
            p.num_static_samplers,
            p.flags,
        );
    }
    s.push_str("  ],\n  \"psos\": [\n");
    for (i, (hash, pso)) in store.psos.iter().enumerate() {
        let comma = if i + 1 < store.psos.len() { "," } else { "" };
        let _ = write!(
            s,
            "    {{\n      \"pso_hash\": \"{}\",\n      \"kind\": \"{}\",\n      \"root_signature_sha256\": {},\n      \"shaders\": {{",
            json_escape(hash),
            pso.kind.as_str(),
            fmt_opt_str(pso.root_signature_sha256.as_deref()),
        );
        for (si, (stage, shash)) in pso.shaders.iter().enumerate() {
            if si > 0 {
                s.push_str(", ");
            }
            let _ = write!(s, "\"{}\": \"{}\"", json_escape(stage), json_escape(shash));
        }
        s.push_str("},\n      \"rt_formats\": ");
        push_dxgi_array(&mut s, &pso.rt_formats);
        let sd_json = pso
            .sample_desc
            .map(|sd| format!("{{\"count\": {}, \"quality\": {}}}", sd.count, sd.quality))
            .unwrap_or_else(|| "null".into());
        let bl_json = pso.blend.as_ref().map(|b| {
            let rt0 = b.render_targets[0];
            format!(
                "{{\"alpha_to_coverage\": {}, \"independent_blend\": {}, \"rt0_blend_enable\": {}, \"rt0_src_blend\": {}, \"rt0_dest_blend\": {}, \"rt0_blend_op\": {}, \"rt0_src_blend_alpha\": {}, \"rt0_dest_blend_alpha\": {}, \"rt0_blend_op_alpha\": {}, \"rt0_write_mask\": {}}}",
                b.alpha_to_coverage_enable, b.independent_blend_enable, rt0.blend_enable,
                rt0.src_blend, rt0.dest_blend, rt0.blend_op, rt0.src_blend_alpha,
                rt0.dest_blend_alpha, rt0.blend_op_alpha, rt0.write_mask
            )
        }).unwrap_or_else(|| "null".into());
        let rs_json = pso.rasterizer.map(|r| {
            format!(
                "{{\"fill_mode\": {}, \"cull_mode\": {}, \"front_ccw\": {}, \"depth_bias\": {}, \"depth_bias_clamp\": {}, \"slope_scaled_depth_bias\": {}, \"depth_clip_enable\": {}, \"conservative_raster\": {}}}",
                r.fill_mode, r.cull_mode, r.front_counter_clockwise, json_f32(r.depth_bias),
                json_f32(r.depth_bias_clamp), json_f32(r.slope_scaled_depth_bias),
                r.depth_clip_enable, r.conservative_raster
            )
        }).unwrap_or_else(|| "null".into());
        let ds_json = pso.depth_stencil.map(|ds| {
            format!(
                "{{\"depth_enable\": {}, \"depth_write_mask\": {}, \"depth_func\": {}, \"stencil_enable\": {}, \"depth_bounds_test_enable\": {}}}",
                ds.depth_enable, ds.depth_write_mask, ds.depth_func, ds.stencil_enable, ds.depth_bounds_test_enable
            )
        }).unwrap_or_else(|| "null".into());
        let _ = writeln!(
            s,
            ",\n      \"dsv_format\": {},\n      \"sample_desc\": {sd_json},\n      \"blend\": {bl_json},\n      \"rasterizer\": {rs_json},\n      \"depth_stencil\": {ds_json}\n    }}{comma}",
            fmt_dsv_json(pso.dsv_format),
        );
    }

    s.push_str("  ],\n  \"resources\": [\n");
    for (i, r) in store.resources.resources.values().enumerate() {
        let comma = if i + 1 < store.resources.resources.len() {
            ","
        } else {
            ""
        };
        let va_str = r
            .gpu_va_start
            .map(|v| format!("\"0x{v:x}\""))
            .unwrap_or_else(|| "null".into());
        let _ = writeln!(
            s,
            "    {{\"id\": {}, \"origin\": \"{}\", \"dimension\": \"{}\", \"width\": {}, \"height\": {}, \"depth_or_array\": {}, \"mip_levels\": {}, \"dxgi_format\": {{\"dxgi\": {}, \"name\": \"{}\"}}, \"sample_count\": {}, \"flags\": {}, \"gpu_va\": {va_str}}}{comma}",
            r.resource_id,
            r.origin.as_str(),
            r.dimension.as_str(),
            r.width,
            r.height,
            r.depth_or_array_size,
            r.mip_levels,
            r.dxgi_format,
            dxgi_format_name(r.dxgi_format),
            r.sample_count,
            r.flags,
        );
    }

    s.push_str("  ],\n  \"samplers\": [\n");
    for (i, sm) in store.resources.samplers.values().enumerate() {
        let comma = if i + 1 < store.resources.samplers.len() {
            ","
        } else {
            ""
        };
        let _ = writeln!(
            s,
            "    {{\"id\": {}, \"filter\": {}, \"address_u\": {}, \"address_v\": {}, \"address_w\": {}, \"mip_lod_bias\": {}, \"max_anisotropy\": {}, \"comparison_func\": {}, \"min_lod\": {}, \"max_lod\": {}}}{comma}",
            sm.sampler_id,
            sm.filter,
            sm.address_u,
            sm.address_v,
            sm.address_w,
            json_f32(sm.mip_lod_bias),
            sm.max_anisotropy,
            sm.comparison_func,
            json_f32(sm.min_lod),
            json_f32(sm.max_lod),
        );
    }

    let total_rb = frame.rt_readbacks.len() + frame.rt_readbacks_skipped.len();
    s.push_str("  ],\n  \"rt_readbacks\": [\n");
    for (i, meta) in frame
        .rt_readbacks
        .iter()
        .map(|c| &c.meta)
        .chain(frame.rt_readbacks_skipped.iter())
        .enumerate()
    {
        let comma = if i + 1 < total_rb { "," } else { "" };
        let _ = writeln!(
            s,
            "    {{\"pass_index\": {}, \"pass_name\": \"{}\", \"binding_slot\": \"{}\", \"png_path\": \"{}\", \"raw_path\": \"{}\", \"meta_path\": \"{}\", \"dimension\": \"{}\", \"width\": {}, \"height\": {}, \"depth\": {}, \"dxgi_format\": {{\"dxgi\": {}, \"name\": \"{}\"}}, \"sample_count\": {}, \"rgba8_sha256\": \"{}\", \"status\": \"{}\"}}{comma}",
            meta.pass_index,
            json_escape(&meta.pass_name),
            json_escape(&meta.binding_slot),
            json_escape(&meta.png_rel_path),
            json_escape(&meta.raw_rel_path),
            json_escape(&meta.meta_rel_path),
            json_escape(&meta.dimension),
            meta.width,
            meta.height,
            meta.depth,
            meta.dxgi_format,
            dxgi_format_name(meta.dxgi_format),
            meta.sample_count,
            json_escape(&meta.rgba8_sha256),
            json_escape(&meta.status),
        );
    }

    s.push_str("  ],\n  \"passes\": [\n");
    for (i, pass) in frame.passes.iter().enumerate() {
        let comma = if i + 1 < frame.passes.len() { "," } else { "" };
        let _ = write!(
            s,
            "    {{\n      \"pass_index\": {},\n      \"name\": \"{}\",\n      \"path\": \"{}\",\n      \"depth\": {},\n      \"matched_filter\": {},\n      \"draw_count\": {},\n      \"draw_instanced_count\": {},\n      \"draw_indexed_count\": {},\n      \"dispatch_count\": {},\n      \"dispatch_mesh_count\": {},\n      \"execute_indirect_count\": {},\n      \"pso_hashes\": ",
            pass.pass_index,
            json_escape(&pass.name),
            json_escape(&pass.path),
            pass.depth,
            pass.matched_filter,
            pass.total_draws(),
            pass.draw_instanced_count,
            pass.draw_indexed_count,
            pass.dispatch_count,
            pass.dispatch_mesh_count,
            pass.execute_indirect_count,
        );
        push_str_array(&mut s, pass.pso_hashes.iter().map(String::as_str));
        s.push_str(",\n      \"root_signature_hashes\": ");
        push_str_array(&mut s, pass.root_signature_hashes.iter().map(String::as_str));
        s.push_str(",\n      \"rt_formats\": ");
        push_dxgi_array(&mut s, &pass.rt_formats);
        let _ = write!(
            s,
            ",\n      \"dsv_format\": {},\n      \"rt_readback_png\": {},\n      \"bound_resource_ids\": [",
            fmt_dsv_json(pass.dsv_format),
            fmt_opt_str(pass.rt_readback_png.as_deref()),
        );
        for (ri, id) in pass.bindings.bound_resource_ids.iter().enumerate() {
            if ri > 0 {
                s.push_str(", ");
            }
            let _ = write!(s, "{id}");
        }
        s.push_str("],\n      \"root_bindings\": [");
        for (bi, rb) in pass.bindings.root_bindings.iter().enumerate() {
            if bi > 0 {
                s.push_str(", ");
            }
            let _ = write!(
                s,
                "{{\"kind\": \"{}\", \"param\": {}, \"addr\": \"0x{:x}\", \"resource_id\": {}, \"const_count\": {}}}",
                rb.kind.as_str(),
                rb.root_param_index,
                rb.gpu_va_or_handle,
                fmt_opt_u64(rb.resource_id),
                rb.const_count,
            );
        }
        s.push_str("],\n      \"vertex_buffers\": [");
        for (vi, vb) in pass.bindings.vertex_buffers.iter().enumerate() {
            if vi > 0 {
                s.push_str(", ");
            }
            let _ = write!(
                s,
                "{{\"slot\": {}, \"gpu_va\": \"0x{:x}\", \"size\": {}, \"stride\": {}, \"resource_id\": {}}}",
                vb.slot,
                vb.gpu_va,
                vb.size_in_bytes,
                vb.stride_in_bytes,
                fmt_opt_u64(vb.resource_id),
            );
        }
        let ib_json = pass
            .bindings
            .index_buffer
            .map(|ib| {
                format!(
                    "{{\"gpu_va\": \"0x{:x}\", \"size\": {}, \"dxgi_format\": {}, \"resource_id\": {}}}",
                    ib.gpu_va,
                    ib.size_in_bytes,
                    ib.dxgi_format,
                    fmt_opt_u64(ib.resource_id),
                )
            })
            .unwrap_or_else(|| "null".into());
        let _ = write!(s, "],\n      \"index_buffer\": {ib_json},\n      \"events\": [");
        for (ei, ev) in pass.events.iter().enumerate() {
            if ei > 0 {
                s.push_str(", ");
            }
            let _ = write!(
                s,
                "{{\"op\": \"{}\", \"pso\": {}, \"rs\": {}, \"rt_count\": {}, \"has_dsv\": {}, \"args\": [{}, {}, {}, {}]}}",
                ev.op.as_str(),
                fmt_opt_str(ev.pso_hash.as_deref()),
                fmt_opt_str(ev.root_signature_sha256.as_deref()),
                ev.rt_count,
                ev.has_dsv,
                ev.args[0],
                ev.args[1],
                ev.args[2],
                ev.args[3],
            );
        }
        let _ = writeln!(s, "]\n    }}{comma}");
    }
    s.push_str("  ]\n}\n");
    s
}

/// Atomically flushes deduplicated `shaders/<sha256>.dxil`, `rootsigs/<sha256>.rts0`,
/// optional pass-boundary RT readbacks (`passes/<idx>_<pass>.png` + `.meta.json`), and
/// `manifest.json` (written last!) into `out_dir`.
pub fn flush_capture_atomic(
    out_dir: &Path,
    frame_index: u64,
    world_active: bool,
    store: &CaptureStore,
    frame: &CapturedFrame,
) -> std::io::Result<FlushReport> {
    let shaders_dir = out_dir.join("shaders");
    let rootsigs_dir = out_dir.join("rootsigs");
    fs::create_dir_all(&shaders_dir)?;
    fs::create_dir_all(&rootsigs_dir)?;

    let (mut shaders_written, mut shaders_reused) = (0usize, 0usize);
    for (hash, sh) in &store.shaders {
        let dst = shaders_dir.join(format!("{hash}.dxil"));
        if dst.metadata().is_ok_and(|m| m.len() == sh.bytes.len() as u64) {
            shaders_reused += 1;
        } else {
            write_file_atomic(&dst, &sh.bytes)?;
            shaders_written += 1;
        }
    }

    let (mut rootsigs_written, mut rootsigs_reused) = (0usize, 0usize);
    for (hash, rs) in &store.root_sigs {
        let dst = rootsigs_dir.join(format!("{hash}.rts0"));
        if dst.metadata().is_ok_and(|m| m.len() == rs.bytes.len() as u64) {
            rootsigs_reused += 1;
        } else {
            write_file_atomic(&dst, &rs.bytes)?;
            rootsigs_written += 1;
        }
    }

    let mut rt_readbacks_written = 0usize;
    let mut raw_readbacks_written = 0usize;
    if !frame.rt_readbacks.is_empty() {
        fs::create_dir_all(out_dir.join("passes"))?;
        for cap in &frame.rt_readbacks {
            let mut wrote_any = false;
            if !cap.meta.raw_rel_path.is_empty() && !cap.raw_tight.is_empty() {
                write_file_atomic(&out_dir.join(&cap.meta.raw_rel_path), &cap.raw_tight)?;
                raw_readbacks_written += 1;
                wrote_any = true;
            }
            if !cap.meta.png_rel_path.is_empty() && !cap.rgba8.is_empty() {
                if let Ok(png_bytes) = encode_rgba8_png(cap.meta.width, cap.meta.height, &cap.rgba8) {
                    write_file_atomic(&out_dir.join(&cap.meta.png_rel_path), &png_bytes)?;
                    wrote_any = true;
                }
            }
            if wrote_any {
                write_file_atomic(
                    &out_dir.join(&cap.meta.meta_rel_path),
                    serialize_rt_meta_json(&cap.meta).as_bytes(),
                )?;
                rt_readbacks_written += 1;
            }
        }
    }

    let manifest_json = serialize_manifest_json(frame_index, world_active, store, frame);
    let manifest_path = out_dir.join("manifest.json");
    write_file_atomic(&manifest_path, manifest_json.as_bytes())?;

    let total_draws = frame.total_draw_instanced + frame.total_draw_indexed + frame.total_dispatch_mesh;
    Ok(FlushReport {
        out_dir: out_dir.to_path_buf(),
        manifest_path,
        shaders_written,
        shaders_reused,
        rootsigs_written,
        rootsigs_reused,
        pso_count: store.psos.len(),
        pass_count: frame.passes.len(),
        total_draws,
        total_dispatches: frame.total_dispatches,
        rt_readbacks_written,
        raw_readbacks_written,
    })
}

// =============================================================================
// 3. Windows Bounded GPU RT Readback (`D3D12_HEAP_TYPE_READBACK` + Fence Wait)
// =============================================================================

#[cfg(windows)]
pub(crate) mod win_readback {
    use std::ffi::c_void;
    use std::mem::ManuallyDrop;

    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_COMMAND_LIST_TYPE_COMPUTE, D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
        D3D12_FENCE_FLAG_NONE, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_READBACK,
        D3D12_MEMORY_POOL_UNKNOWN, D3D12_PLACED_SUBRESOURCE_FOOTPRINT, D3D12_RANGE, D3D12_RESOURCE_BARRIER,
        D3D12_RESOURCE_BARRIER_0, D3D12_RESOURCE_BARRIER_FLAG_NONE, D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        D3D12_RESOURCE_BARRIER_TYPE_UAV, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
        D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_DIMENSION_TEXTURE3D, D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_DEPTH_WRITE,
        D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATES,
        D3D12_RESOURCE_TRANSITION_BARRIER, D3D12_RESOURCE_UAV_BARRIER, D3D12_TEXTURE_COPY_LOCATION,
        D3D12_TEXTURE_COPY_LOCATION_0, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ID3D12CommandQueue, ID3D12Device,
        ID3D12Fence, ID3D12GraphicsCommandList, ID3D12Resource,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
    use windows_core::{IUnknown, Interface};

    use super::{RtReadbackCapture, RtReadbackMetadata, sanitize_pass_filename, unpack_rt_to_rgba8};
    use crate::d3d12_capture::container::sha256_hex;
    use crate::d3d12_capture::readback_aov::{
        AovBinding, AovKind, ReadbackCaps, aov_filenames, depth_to_rgba8, footprint_plane_bpp, is_depth_format,
        pack_tightly_packed,
    };
    use crate::d3d12_capture::{CaptureStore, CapturedFrame};

    const WAIT_OBJECT_0: u32 = 0;
    const FENCE_WAIT_TIMEOUT_MS: u32 = 5_000;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateEventW(attrs: *const c_void, manual: i32, initial: i32, name: *const u16) -> *mut c_void;
        fn WaitForSingleObject(handle: *mut c_void, ms: u32) -> u32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    pub(crate) struct PendingRtReadback {
        readback_buf: ID3D12Resource,
        meta: RtReadbackMetadata,
        src_row_pitch: usize,
        src_slice_pitch: usize,
        total_bytes: usize,
    }

    pub(crate) struct ReadbackQueueState {
        pub(crate) pending: Vec<PendingRtReadback>,
        pub(crate) total_staged_bytes: usize,
    }

    impl ReadbackQueueState {
        pub(crate) fn new() -> Self {
            Self {
                pending: Vec::new(),
                total_staged_bytes: 0,
            }
        }
        pub(crate) fn clear(&mut self) {
            self.pending.clear();
            self.total_staged_bytes = 0;
        }
    }

    unsafe fn emit_transition(
        cl: &ID3D12GraphicsCommandList,
        res: &ID3D12Resource,
        subresource: u32,
        before: D3D12_RESOURCE_STATES,
        after: D3D12_RESOURCE_STATES,
    ) {
        let mut barrier = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: ManuallyDrop::new(Some(res.clone())),
                    Subresource: subresource,
                    StateBefore: before,
                    StateAfter: after,
                }),
            },
        };
        unsafe { cl.ResourceBarrier(std::slice::from_ref(&barrier)) };
        let tr = unsafe { ManuallyDrop::take(&mut barrier.Anonymous.Transition) };
        let _ = ManuallyDrop::into_inner(tr.pResource);
    }

    unsafe fn emit_uav_barrier(cl: &ID3D12GraphicsCommandList, res: &ID3D12Resource) {
        let mut barrier = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                    pResource: ManuallyDrop::new(Some(res.clone())),
                }),
            },
        };
        unsafe { cl.ResourceBarrier(std::slice::from_ref(&barrier)) };
        let uav = unsafe { ManuallyDrop::take(&mut barrier.Anonymous.UAV) };
        let _ = ManuallyDrop::into_inner(uav.pResource);
    }

    /// Records bounded `CopyTextureRegion` copies of every bound AOV (all MRT RTVs, the
    /// bound DSV plane 0, and bound UAV textures incl. Texture3D) inline on `cmd_list`,
    /// failing closed per binding on MSAA, unsupported formats, or caps with zero COM leaks.
    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn record_rt_readback(
        device: &ID3D12Device,
        cmd_list_raw: *mut c_void,
        store: &CaptureStore,
        frame: &mut CapturedFrame,
        rb_state: &mut ReadbackQueueState,
        caps: &ReadbackCaps,
        pass_index: usize,
        pass_name: String,
        pass_path: String,
        bindings: &[AovBinding],
    ) {
        let cl_b = ManuallyDrop::new(unsafe { IUnknown::from_raw(cmd_list_raw) });
        let Ok(cl) = cl_b.cast::<ID3D12GraphicsCommandList>() else {
            return;
        };
        if !matches!(
            unsafe { cl.GetType() },
            D3D12_COMMAND_LIST_TYPE_DIRECT | D3D12_COMMAND_LIST_TYPE_COMPUTE
        ) {
            return;
        }
        let stem = sanitize_pass_filename(pass_index, &pass_name);
        for binding in bindings {
            let slot = binding.binding_slot.clone();
            let (raw_rel, png_rel_all, meta_rel) = aov_filenames(&stem, &slot);
            let view = match binding.kind {
                AovKind::Rtv => store.resources.lookup_rtv(binding.cpu_handle),
                AovKind::Dsv => store.resources.lookup_dsv(binding.cpu_handle),
                AovKind::Uav => store.resources.lookup_uav_by_resource_ptr(binding.resource_ptr),
            };
            let resource_ptr = view
                .map(|v| v.resource_ptr)
                .filter(|&p| p != 0)
                .unwrap_or(binding.resource_ptr);
            let resource_id = view.and_then(|v| v.resource_id).or(binding.resource_id);
            let view_fmt = view
                .filter(|v| v.dxgi_format != 0)
                .map(|v| v.dxgi_format)
                .unwrap_or(binding.view_format);
            let mip_slice = view.map(|v| v.mip_slice).unwrap_or(binding.mip_slice);
            let first_array = view.map(|v| v.first_array_slice).unwrap_or(binding.first_array_slice);
            let skip = |frame: &mut CapturedFrame, reason: &str, fmt: u32, samples: u32, w: u32, h: u32| {
                frame.rt_readbacks_skipped.push(RtReadbackMetadata {
                    pass_index,
                    pass_name: pass_name.clone(),
                    pass_path: pass_path.clone(),
                    png_rel_path: String::new(),
                    meta_rel_path: meta_rel.clone(),
                    width: w,
                    height: h,
                    dxgi_format: fmt,
                    sample_count: samples,
                    row_pitch: 0,
                    raw_byte_size: 0,
                    rgba8_sha256: String::new(),
                    resource_id,
                    status: format!("skipped:{reason}"),
                    binding_slot: slot.clone(),
                    resource_ptr,
                    dimension: String::new(),
                    depth: 0,
                    slice_pitch: 0,
                    bytes_per_pixel: 0,
                    raw_rel_path: raw_rel.clone(),
                    raw_sha256: String::new(),
                });
            };
            if resource_ptr < 0x1_0000 {
                skip(frame, "no_resource", view_fmt, 1, 0, 0);
                continue;
            }
            // Fail-closed lifetime gate BEFORE any COM touch of resource_ptr: a stale
            // view (destroyed resource, or ABA-reused address with a newer generation)
            // must never reach from_raw/cast, which dereferences the dangling pointer.
            // Unstamped views (resource_gen == 0) require any live registration.
            let resource_gen = view.map(|v| v.resource_gen).unwrap_or(0);
            let resource_alive = if resource_gen != 0 {
                super::super::lifetime::is_resource_alive_gen(resource_ptr, resource_gen)
            } else {
                super::super::lifetime::is_resource_alive(resource_ptr)
            };
            if !resource_alive {
                frame.skipped_stale_bindings += 1;
                skip(frame, "stale_resource", view_fmt, 1, 0, 0);
                continue;
            }
            // Borrow only: ManuallyDrop wraps from_raw so dropping never Releases UE5's
            // refcount; cast::<ID3D12Resource> AddRefs its own ref, released at loop end.
            let rb_holder = ManuallyDrop::new(unsafe { IUnknown::from_raw(resource_ptr as *mut c_void) });
            let Ok(res) = rb_holder.cast::<ID3D12Resource>() else {
                skip(frame, "no_resource", view_fmt, 1, 0, 0);
                continue;
            };
            let desc = unsafe { res.GetDesc() };
            if desc.Width == 0 || desc.Height == 0 {
                skip(frame, "invalid_desc", view_fmt, 1, 0, 0);
                continue;
            }
            let fmt = if view_fmt != 0 { view_fmt } else { desc.Format.0 as u32 };
            let (dimension, depth) = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D {
                ("Texture2D", 1u32)
            } else if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
                ("Texture3D", u32::from(desc.DepthOrArraySize.max(1)))
            } else {
                skip(
                    frame,
                    "non_texture2d_3d",
                    fmt,
                    desc.SampleDesc.Count,
                    desc.Width as u32,
                    desc.Height,
                );
                continue;
            };
            if desc.SampleDesc.Count > 1 {
                skip(
                    frame,
                    "msaa_unsupported",
                    fmt,
                    desc.SampleDesc.Count,
                    desc.Width as u32,
                    desc.Height,
                );
                continue;
            }
            // DSV: plane 0 only (subresource 0, single-sample only per D3D12 safety).
            let subresource = if binding.kind == AovKind::Dsv {
                0
            } else if dimension == "Texture3D" {
                mip_slice
            } else {
                mip_slice.saturating_add(first_array.saturating_mul(u32::from(desc.MipLevels.max(1))))
            };
            let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut total_bytes_u64 = 0u64;
            unsafe {
                device.GetCopyableFootprints(
                    &desc,
                    subresource,
                    1,
                    0,
                    Some(&mut footprint),
                    None,
                    None,
                    Some(&mut total_bytes_u64),
                );
            }
            let Some(bpp) = footprint_plane_bpp(
                fmt,
                footprint.Footprint.Format.0 as u32,
                footprint.Footprint.Width,
                footprint.Footprint.RowPitch,
            ) else {
                skip(
                    frame,
                    "format_unsupported",
                    fmt,
                    desc.SampleDesc.Count,
                    desc.Width as u32,
                    desc.Height,
                );
                continue;
            };
            let total_bytes = total_bytes_u64 as usize;
            if total_bytes == 0 || !caps.allows(rb_state.pending.len(), rb_state.total_staged_bytes, total_bytes) {
                skip(
                    frame,
                    "budget_exceeded",
                    fmt,
                    desc.SampleDesc.Count,
                    footprint.Footprint.Width,
                    footprint.Footprint.Height,
                );
                continue;
            }
            let heap_props = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_READBACK,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
                MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
                CreationNodeMask: 1,
                VisibleNodeMask: 1,
            };
            let buf_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Alignment: 0,
                Width: total_bytes_u64,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_UNKNOWN,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_NONE,
            };
            let mut rb_opt: Option<ID3D12Resource> = None;
            if unsafe {
                device.CreateCommittedResource(
                    &heap_props,
                    D3D12_HEAP_FLAG_NONE,
                    &buf_desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut rb_opt,
                )
            }
            .is_err()
            {
                skip(
                    frame,
                    "readback_create_failed",
                    fmt,
                    desc.SampleDesc.Count,
                    desc.Width as u32,
                    desc.Height,
                );
                continue;
            }
            let Some(readback_buf) = rb_opt else {
                skip(
                    frame,
                    "readback_create_failed",
                    fmt,
                    desc.SampleDesc.Count,
                    desc.Width as u32,
                    desc.Height,
                );
                continue;
            };
            // Bindless LUT captures carry the barrier's `StateAfter` (shader-read):
            // transition `StateAfter -> COPY_SOURCE -> StateAfter`, no UAV barrier.
            let lut_restore = binding.restore_state.map(|s| D3D12_RESOURCE_STATES(s as i32));
            let (before_state, after_state) = match lut_restore {
                Some(s) => (s, s),
                None => match binding.kind {
                    AovKind::Rtv => (D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_RENDER_TARGET),
                    AovKind::Dsv => (D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_DEPTH_WRITE),
                    AovKind::Uav => (
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    ),
                },
            };
            let use_uav_barrier = binding.kind == AovKind::Uav && lut_restore.is_none();
            unsafe {
                if use_uav_barrier {
                    emit_uav_barrier(&cl, &res);
                }
                emit_transition(&cl, &res, subresource, before_state, D3D12_RESOURCE_STATE_COPY_SOURCE);
                let mut dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: ManuallyDrop::new(Some(readback_buf.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: footprint,
                    },
                };
                let mut src_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: ManuallyDrop::new(Some(res.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        SubresourceIndex: subresource,
                    },
                };
                cl.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
                let _ = ManuallyDrop::take(&mut dst_loc.pResource);
                let _ = ManuallyDrop::take(&mut src_loc.pResource);
                emit_transition(&cl, &res, subresource, D3D12_RESOURCE_STATE_COPY_SOURCE, after_state);
                if use_uav_barrier {
                    emit_uav_barrier(&cl, &res);
                }
            }
            let src_row_pitch = footprint.Footprint.RowPitch as usize;
            let src_slice_pitch = src_row_pitch.saturating_mul(footprint.Footprint.Height as usize);
            let tight_row = (footprint.Footprint.Width as usize) * bpp;
            rb_state.total_staged_bytes = rb_state.total_staged_bytes.saturating_add(total_bytes);
            rb_state.pending.push(PendingRtReadback {
                readback_buf,
                meta: RtReadbackMetadata {
                    pass_index,
                    pass_name: pass_name.clone(),
                    pass_path: pass_path.clone(),
                    png_rel_path: if dimension == "Texture2D" {
                        png_rel_all
                    } else {
                        String::new()
                    },
                    meta_rel_path: meta_rel.clone(),
                    width: footprint.Footprint.Width,
                    height: footprint.Footprint.Height,
                    dxgi_format: fmt,
                    sample_count: desc.SampleDesc.Count,
                    row_pitch: tight_row as u32,
                    raw_byte_size: 0,
                    rgba8_sha256: String::new(),
                    resource_id,
                    status: "ok".to_owned(),
                    binding_slot: slot,
                    resource_ptr,
                    dimension: dimension.to_owned(),
                    depth,
                    slice_pitch: (tight_row * footprint.Footprint.Height as usize) as u32,
                    bytes_per_pixel: bpp as u32,
                    raw_rel_path: raw_rel,
                    raw_sha256: String::new(),
                },
                src_row_pitch,
                src_slice_pitch,
                total_bytes,
            });
        }
    }

    /// Signals a one-shot fence on `queue`, waits with a bounded timeout, unpacks every staged RT
    /// to RGBA8, and drops every readback buffer immediately.
    pub(crate) unsafe fn finish_rt_readbacks_with_fence(
        device: &ID3D12Device,
        queue: &ID3D12CommandQueue,
        rb_state: &mut ReadbackQueueState,
        frame: &mut CapturedFrame,
    ) {
        let pending = std::mem::take(&mut rb_state.pending);
        rb_state.total_staged_bytes = 0;
        if pending.is_empty() {
            return;
        }
        let Ok(fence): Result<ID3D12Fence, _> = (unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }) else {
            return;
        };
        if unsafe { queue.Signal(&fence, 1) }.is_err() {
            return;
        }
        let ev = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if ev.is_null() {
            return;
        }
        let wait_ok = unsafe { fence.SetEventOnCompletion(1, HANDLE(ev)) }.is_ok()
            && unsafe { WaitForSingleObject(ev, FENCE_WAIT_TIMEOUT_MS) } == WAIT_OBJECT_0;
        unsafe { CloseHandle(ev) };
        if !wait_ok {
            for mut item in pending {
                item.meta.status = "skipped:fence_timeout".to_owned();
                frame.rt_readbacks_skipped.push(item.meta);
            }
            return;
        }
        for mut item in pending {
            let read_range = D3D12_RANGE {
                Begin: 0,
                End: item.total_bytes,
            };
            let mut mapped: *mut c_void = std::ptr::null_mut();
            if unsafe { item.readback_buf.Map(0, Some(&read_range), Some(&mut mapped)) }.is_err() || mapped.is_null() {
                item.meta.status = "skipped:map_failed".to_owned();
                frame.rt_readbacks_skipped.push(item.meta);
                continue;
            }
            let slice = unsafe { std::slice::from_raw_parts(mapped.cast::<u8>(), item.total_bytes) };
            let packed = pack_tightly_packed(
                slice,
                item.meta.width,
                item.meta.height,
                item.meta.depth,
                item.src_row_pitch,
                item.src_slice_pitch,
                item.meta.bytes_per_pixel as usize,
            );
            unsafe { item.readback_buf.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 })) };
            match packed {
                Ok(raw_tight) => {
                    item.meta.raw_byte_size = raw_tight.len();
                    item.meta.raw_sha256 = sha256_hex(&raw_tight);
                    // PNG preview: 2D color via RGBA8 unpack, 2D depth via normalized
                    // grayscale; Texture3D is raw+meta only.
                    let rgba8 = if item.meta.depth != 1 {
                        Vec::new()
                    } else if is_depth_format(item.meta.dxgi_format) {
                        depth_to_rgba8(
                            &raw_tight,
                            item.meta.width,
                            item.meta.height,
                            item.meta.dxgi_format,
                            item.meta.bytes_per_pixel as usize,
                        )
                        .unwrap_or_default()
                    } else {
                        unpack_rt_to_rgba8(
                            &raw_tight,
                            item.meta.width,
                            item.meta.height,
                            item.meta.row_pitch as usize,
                            item.meta.dxgi_format,
                            1,
                        )
                        .unwrap_or_default()
                    };
                    if !rgba8.is_empty() {
                        item.meta.rgba8_sha256 = sha256_hex(&rgba8);
                    }
                    if item.meta.binding_slot == "rtv0" && !item.meta.png_rel_path.is_empty() && !rgba8.is_empty() {
                        if let Some(pass) = frame.passes.get_mut(item.meta.pass_index) {
                            pass.rt_readback_png = Some(item.meta.png_rel_path.clone());
                        }
                    }
                    frame.rt_readbacks.push(RtReadbackCapture {
                        meta: item.meta,
                        rgba8,
                        raw_tight,
                    });
                }
                Err(err) => {
                    item.meta.status = format!("skipped:{err}");
                    frame.rt_readbacks_skipped.push(item.meta);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::d3d12_capture::container::sha256_hex;
    use crate::d3d12_capture::container::test_helpers::{build_dxbc_container, build_dxil_part, build_rts0_blob};
    use crate::d3d12_capture::{
        BlendStateSummary, DepthStencilStateSummary, DescriptorViewKind, DescriptorViewRecord, DrawOpKind, PsoKind,
        PsoRecord, RasterizerStateSummary, ResourceDescRecord, ResourceDimension, ResourceOrigin, RootBindKind,
        SampleDescSummary, SamplerDescRecord,
    };

    fn verify_and_decode_stored_png(png: &[u8]) -> (u32, u32, Vec<u8>) {
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let (mut cursor, mut width, mut height, mut saw_iend) = (8usize, 0u32, 0u32, false);
        let mut idat = Vec::new();
        while cursor < png.len() {
            let len = u32::from_be_bytes(png[cursor..cursor + 4].try_into().unwrap()) as usize;
            let kind = &png[cursor + 4..cursor + 8];
            let payload = &png[cursor + 8..cursor + 8 + len];
            let stored_crc = u32::from_be_bytes(png[cursor + 8 + len..cursor + 12 + len].try_into().unwrap());
            assert_eq!(stored_crc, crc32_ieee(&png[cursor + 4..cursor + 8 + len]));
            match kind {
                b"IHDR" => {
                    width = u32::from_be_bytes(payload[0..4].try_into().unwrap());
                    height = u32::from_be_bytes(payload[4..8].try_into().unwrap());
                    assert_eq!((payload[8], payload[9]), (8, 6));
                }
                b"IDAT" => idat.extend_from_slice(payload),
                b"IEND" => saw_iend = true,
                _ => {}
            }
            cursor += 12 + len;
        }
        assert!(saw_iend);
        assert_eq!((idat[0], idat[1]), (0x78, 0x01));
        let (mut z, mut raw) = (2usize, Vec::new());
        loop {
            let bfinal = idat[z];
            let blen = u16::from_le_bytes([idat[z + 1], idat[z + 2]]) as usize;
            assert_eq!(blen as u16, !u16::from_le_bytes([idat[z + 3], idat[z + 4]]));
            raw.extend_from_slice(&idat[z + 5..z + 5 + blen]);
            z += 5 + blen;
            if (bfinal & 1) != 0 {
                break;
            }
        }
        assert_eq!(u32::from_be_bytes(idat[z..z + 4].try_into().unwrap()), adler32(&raw));
        let stride = (width as usize) * 4;
        let mut rgba = Vec::with_capacity(stride * (height as usize));
        for row in raw.chunks_exact(stride + 1) {
            assert_eq!(row[0], 0);
            rgba.extend_from_slice(&row[1..]);
        }
        (width, height, rgba)
    }

    #[test]
    fn unpack_rt_handles_row_pitch_padding_bgra_hdr_r10g10b10a2_and_fail_closed() {
        let mut bgra_padded = vec![0xEEu8; 256 * 2];
        bgra_padded[0..8].copy_from_slice(&[10, 20, 30, 255, 40, 50, 60, 128]);
        bgra_padded[256..264].copy_from_slice(&[70, 80, 90, 64, 1, 2, 3, 4]);
        let rgba = unpack_rt_to_rgba8(&bgra_padded, 2, 2, 256, 87, 1).expect("bgra8");
        // PNG preview alpha is forced opaque (255) for every color format; `.raw.bin`
        // remains the bit-exact source of truth.
        assert_eq!(
            rgba,
            vec![30, 20, 10, 255, 60, 50, 40, 255, 90, 80, 70, 255, 3, 2, 1, 255]
        );

        let mut f16_buf = Vec::new();
        for bits in [0x3C00u16, 0x3800, 0x0000, 0x4000] {
            f16_buf.extend_from_slice(&bits.to_le_bytes());
        }
        assert_eq!(
            unpack_rt_to_rgba8(&f16_buf, 1, 1, 8, 10, 1).unwrap(),
            vec![255, 128, 0, 255]
        );

        let packed = 1023u32 | (512u32 << 10) | (3u32 << 30);
        assert_eq!(
            unpack_rt_to_rgba8(&packed.to_le_bytes(), 1, 1, 4, 24, 1).unwrap(),
            vec![255, 128, 0, 255]
        );

        // Alpha=0 sources (live `461_rt_...png` black-preview bug): preview alpha is
        // forced to 255 while the raw input bytes stay bit-exact/untouched.
        let zero_alpha10 = (1023u32) | (512u32 << 10); // A2 bits = 0
        let raw10 = zero_alpha10.to_le_bytes();
        assert_eq!(
            unpack_rt_to_rgba8(&raw10, 1, 1, 4, 24, 1).unwrap(),
            vec![255, 128, 0, 255]
        );
        assert_eq!(raw10, zero_alpha10.to_le_bytes(), "raw preview input untouched");
        let tight_rgba8 = [200u8, 100, 50, 0];
        assert_eq!(
            unpack_rt_to_rgba8(&tight_rgba8, 1, 1, 4, 28, 1).unwrap(),
            vec![200, 100, 50, 255]
        );
        let f16_zero_a: Vec<u8> = [0x3C00u16, 0x3800, 0, 0].iter().flat_map(|b| b.to_le_bytes()).collect();
        assert_eq!(
            unpack_rt_to_rgba8(&f16_zero_a, 1, 1, 8, 10, 1).unwrap(),
            vec![255, 128, 0, 255]
        );

        let r11 = (15u32 << 6) | ((14u32 << 6) << 11);
        assert_eq!(
            unpack_rt_to_rgba8(&r11.to_le_bytes(), 1, 1, 4, 26, 1).unwrap(),
            vec![255, 128, 0, 255]
        );

        assert_eq!(
            unpack_rt_to_rgba8(&bgra_padded, 2, 2, 256, 28, 4),
            Err(RtReadbackError::MsaaNotSupported(4))
        );
        assert_eq!(
            unpack_rt_to_rgba8(&bgra_padded, 2, 2, 256, 40, 1),
            Err(RtReadbackError::UnsupportedFormat(40))
        );
        assert!(matches!(
            unpack_rt_to_rgba8(&bgra_padded, 2, 2, 4, 28, 1),
            Err(RtReadbackError::InvalidRowPitch { .. })
        ));
        assert!(matches!(
            unpack_rt_to_rgba8(&[0u8; 4], 2, 2, 8, 28, 1),
            Err(RtReadbackError::BufferTooSmall { .. })
        ));
    }

    #[test]
    fn pure_png_encoder_roundtrips_small_and_multi_block_images() {
        let (w, h) = (200u32, 100u32);
        let mut pixels = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                pixels.extend_from_slice(&[(x & 0xFF) as u8, (y & 0xFF) as u8, ((x ^ y) & 0xFF) as u8, 255]);
            }
        }
        let png = encode_rgba8_png(w, h, &pixels).expect("encode multi-block PNG");
        let (dw, dh, decoded) = verify_and_decode_stored_png(&png);
        assert_eq!((dw, dh), (w, h));
        assert_eq!(decoded, pixels);
        assert_eq!(
            sanitize_pass_filename(14, "Scene/Nanite::VisBuffer (Main)"),
            "14_Scene_Nanite_VisBuffer_Main"
        );
    }

    #[test]
    fn deduplication_store_and_atomic_manifest_flush_roundtrip() {
        let mut store = CaptureStore::new();
        let vs_blob = build_dxbc_container(&[(b"DXIL", &build_dxil_part(1, 6, 6, 1, 6))]);
        let ps_blob = build_dxbc_container(&[(b"DXIL", &build_dxil_part(0, 6, 6, 1, 6))]);
        let cs_blob = build_dxbc_container(&[(b"DXIL", &build_dxil_part(5, 6, 6, 1, 6))]);
        let rs_blob = build_rts0_blob(2, 5, 2, 0x3, true);

        let vs_h1 = store.register_shader_blob(&vs_blob).unwrap();
        assert_eq!(vs_h1, store.register_shader_blob(&vs_blob).unwrap());
        let ps_h = store.register_shader_blob(&ps_blob).unwrap();
        let cs_h = store.register_shader_blob(&cs_blob).unwrap();
        assert_eq!((store.shaders.len(), store.shader_dedup_hits), (3, 1));

        let rs_h1 = store.register_root_signature(0xAA00, &rs_blob);
        assert_eq!(rs_h1, store.register_root_signature(0xAA10, &rs_blob));
        assert_eq!((store.root_sigs.len(), store.rootsig_dedup_hits), (1, 1));

        let rt_id = store
            .resources
            .register_resource(ResourceDescRecord {
                resource_id: 0,
                ptr: 0xEE00,
                origin: ResourceOrigin::Committed,
                dimension: ResourceDimension::Texture2D,
                width: 4,
                height: 2,
                depth_or_array_size: 1,
                mip_levels: 1,
                dxgi_format: 28,
                sample_count: 1,
                sample_quality: 0,
                flags: 1,
                heap_type: Some(1),
                heap_flags: 0,
                gpu_va_start: None,
                gpu_va_size: None,
            })
            .unwrap();
        store.resources.register_view(DescriptorViewRecord {
            kind: DescriptorViewKind::Rtv,
            cpu_handle: 0xD001,
            resource_ptr: 0xEE00,
            resource_gen: 0,
            resource_id: Some(rt_id),
            dxgi_format: 28,
            view_dimension: 4,
            mip_slice: 0,
            first_array_slice: 0,
            buffer_gpu_va: None,
            buffer_size: None,
        });
        store.resources.register_sampler(SamplerDescRecord {
            sampler_id: 0,
            cpu_handle: 0xD900,
            filter: 0x15,
            address_u: 1,
            address_v: 1,
            address_w: 1,
            mip_lod_bias: 0.0,
            max_anisotropy: 8,
            comparison_func: 1,
            border_color: [0.0; 4],
            min_lod: 0.0,
            max_lod: 12.0,
        });

        let mut gfx_shaders = BTreeMap::from([("VS".into(), vs_h1.clone()), ("PS".into(), ps_h)]);
        let gfx_pso_hash = store.register_pso(
            0xBB00,
            PsoRecord {
                pso_hash: String::new(),
                kind: PsoKind::Graphics,
                root_signature_sha256: Some(rs_h1.clone()),
                shaders: std::mem::take(&mut gfx_shaders),
                rt_formats: vec![10, 28],
                dsv_format: Some(20),
                sample_desc: Some(SampleDescSummary { count: 1, quality: 0 }),
                blend: Some(BlendStateSummary::default()),
                rasterizer: Some(RasterizerStateSummary {
                    fill_mode: 3,
                    cull_mode: 3,
                    depth_clip_enable: true,
                    ..Default::default()
                }),
                depth_stencil: Some(DepthStencilStateSummary {
                    depth_enable: true,
                    depth_write_mask: 1,
                    depth_func: 6,
                    ..Default::default()
                }),
                primitive_topology_type: Some(3),
                sample_mask: Some(u32::MAX),
            },
        );
        let comp_pso_hash = store.register_pso(
            0xBB10,
            PsoRecord {
                pso_hash: String::new(),
                kind: PsoKind::Compute,
                root_signature_sha256: Some(rs_h1.clone()),
                shaders: BTreeMap::from([("CS".into(), cs_h)]),
                rt_formats: Vec::new(),
                dsv_format: None,
                sample_desc: None,
                blend: None,
                rasterizer: None,
                depth_stencil: None,
                primitive_topology_type: None,
                sample_mask: None,
            },
        );

        let mut frame = CapturedFrame::new();
        let cl_id = 0xCC00;
        frame.on_begin_event(cl_id, "Scene".into());
        frame.on_begin_event(cl_id, "BasePass".into());
        frame.on_set_graphics_root_signature(cl_id, 0xAA00);
        frame.on_set_pipeline_state(cl_id, 0xBB00);
        frame.on_set_root_descriptor_table(&store, cl_id, RootBindKind::GraphicsDescriptorTable, 0, 0x5555);
        frame.on_om_set_render_targets(cl_id, &[0xD001, 0xD002], Some(0xD100));
        frame.on_draw_or_dispatch(&store, cl_id, DrawOpKind::DrawIndexedInstanced, [36, 4, 0, 0]);
        frame.on_draw_or_dispatch(&store, cl_id, DrawOpKind::DrawInstanced, [3, 1, 0, 0]);
        frame.on_end_event(cl_id);

        let rgba8 = vec![128u8; 4 * 2 * 4];
        let raw_tight = vec![128u8; 4 * 2 * 4];
        let (png_rel, meta_rel, raw_rel) = (
            "passes/1_BasePass_rtv0.png".to_owned(),
            "passes/1_BasePass_rtv0.meta.json".to_owned(),
            "passes/1_BasePass_rtv0.raw.bin".to_owned(),
        );
        frame.passes[1].rt_readback_png = Some(png_rel.clone());
        frame.rt_readbacks.push(RtReadbackCapture {
            meta: RtReadbackMetadata {
                pass_index: 1,
                pass_name: "BasePass".into(),
                pass_path: "Scene/BasePass".into(),
                png_rel_path: png_rel.clone(),
                meta_rel_path: meta_rel.clone(),
                width: 4,
                height: 2,
                dxgi_format: 28,
                sample_count: 1,
                row_pitch: 16,
                raw_byte_size: raw_tight.len(),
                rgba8_sha256: sha256_hex(&rgba8),
                resource_id: Some(rt_id),
                status: "ok".into(),
                binding_slot: "rtv0".into(),
                resource_ptr: 0xEE00,
                dimension: "Texture2D".into(),
                depth: 1,
                slice_pitch: 32,
                bytes_per_pixel: 4,
                raw_rel_path: raw_rel.clone(),
                raw_sha256: sha256_hex(&raw_tight),
            },
            rgba8: rgba8.clone(),
            raw_tight: raw_tight.clone(),
        });

        frame.on_begin_event(cl_id, "LumenGI".into());
        frame.on_set_compute_root_signature(cl_id, 0xAA10);
        frame.on_set_pipeline_state(cl_id, 0xBB10);
        frame.on_draw_or_dispatch(&store, cl_id, DrawOpKind::Dispatch, [64, 36, 1, 0]);
        frame.on_draw_or_dispatch(&store, cl_id, DrawOpKind::ExecuteIndirect, [128, 1, 0, 0]);
        frame.on_end_event(cl_id);
        frame.on_end_event(cl_id);

        let tmp_dir = std::env::temp_dir().join(format!(
            "asa-d3d12-capture-test-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let rep1 = flush_capture_atomic(&tmp_dir, 7, true, &store, &frame).unwrap();
        assert_eq!(
            (
                rep1.shaders_written,
                rep1.shaders_reused,
                rep1.rootsigs_written,
                rep1.rootsigs_reused
            ),
            (3, 0, 1, 0)
        );
        assert_eq!(
            (
                rep1.pso_count,
                rep1.pass_count,
                rep1.total_draws,
                rep1.total_dispatches,
                rep1.rt_readbacks_written
            ),
            (2, 3, 2, 1, 1)
        );

        assert_eq!(
            fs::read(tmp_dir.join("shaders").join(format!("{vs_h1}.dxil"))).unwrap(),
            vs_blob
        );
        assert_eq!(
            fs::read(tmp_dir.join("rootsigs").join(format!("{rs_h1}.rts0"))).unwrap(),
            rs_blob
        );
        let (pw, ph, decoded) = verify_and_decode_stored_png(&fs::read(tmp_dir.join(&png_rel)).unwrap());
        assert_eq!((pw, ph, decoded), (4, 2, rgba8));
        assert!(
            fs::read_to_string(tmp_dir.join(&meta_rel))
                .unwrap()
                .contains("\"pass_name\": \"BasePass\"")
        );
        assert_eq!(fs::read(tmp_dir.join(&raw_rel)).unwrap(), raw_tight);
        assert_eq!(rep1.raw_readbacks_written, 1);

        let manifest = fs::read_to_string(&rep1.manifest_path).unwrap();
        for needle in [
            "\"schema_version\": 1",
            "\"frame_index\": 7",
            "\"world_active\": true",
            "\"path\": \"Scene/BasePass\"",
            "\"path\": \"Scene/LumenGI\"",
            &gfx_pso_hash,
            &comp_pso_hash,
            "R16G16B16A16_FLOAT",
            "D32_FLOAT_S8X24_UINT",
            "\"shader_model\": \"vs_6_6\"",
            "\"shader_model\": \"ps_6_6\"",
            "\"shader_model\": \"cs_6_6\"",
            "\"tracked_resources\": 1",
            "\"tracked_samplers\": 1",
            "\"rt_readbacks_captured\": 1",
            "\"rt_readback_png\": \"passes/1_BasePass_rtv0.png\"",
        ] {
            assert!(manifest.contains(needle), "manifest missing {needle}");
        }

        let rep2 = flush_capture_atomic(&tmp_dir, 8, true, &store, &frame).unwrap();
        assert_eq!(
            (
                rep2.shaders_written,
                rep2.shaders_reused,
                rep2.rootsigs_written,
                rep2.rootsigs_reused
            ),
            (0, 3, 0, 1)
        );
        for entry in fs::read_dir(&tmp_dir).unwrap() {
            assert!(!entry.unwrap().file_name().to_string_lossy().contains(".tmp."));
        }
        let _ = fs::remove_dir_all(&tmp_dir);
    }
}
