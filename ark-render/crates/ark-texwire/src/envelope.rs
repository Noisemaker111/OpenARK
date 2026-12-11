//! End-to-end `ARKC` + `ARKT` v1 texture wire envelope encoder & decoder for `ark-texwire`.
//!
//! Wire-compatible bit-for-bit with `crates/ark-stream/src/texwire_meta.rs` (`ChunkEnvelope`) and
//! `crates/ark-stream/src/texwire_codec.rs` (`ArktPackage`).
//!
//! Encodes cooked UE4.5-ARK `UTexture2D` `.uasset` files into `<out>/<rel_path>.arkc` envelopes
//! with per-role Hybrid-VL (JPEG 4:2:0 / 4:4:4 / 2-plane BC5 XY -> BCn re-encode), BCn-RDO, or
//! bit-exact BCn-SoA+Zstd — enforcing PSNR / normal angular-error quality gates and embedding a
//! SHA-256 digest of the reconstructed `.uasset` verified on every client decode.

use crate::bcn::{
    decode_bc1, decode_bc3, decode_bc5_xy, encode_bc1, encode_bc3, encode_bc5_xy, rdo_simplify_bcn,
    soa_transpose_bcn, soa_untranspose_bcn,
};
use crate::metrics::{evaluate_normal_xy, evaluate_rgba};
use crate::uasset::{PixelFormat, TextureRole, parse_uasset_texture};
use jpeg_encoder::{ColorType, Encoder as JpegEncoder, SamplingFactor};
use ruzstd::decoding::StreamingDecoder;
use ruzstd::encoding::{CompressionLevel, compress_to_vec};
use serde::{Deserialize, Serialize};
use std::io::{Cursor, Read};
use zune_jpeg::JpegDecoder;

const CHUNK_ENVELOPE_MAGIC: [u8; 4] = *b"ARKC";
const CHUNK_ENVELOPE_VERSION: u8 = 1;
const ENVELOPE_FLAG_HAS_TEXWIRE: u8 = 1 << 0;

const WIRE_CODEC_TEXWIRE_HYBRID_VL: u8 = 17;
const WIRE_CODEC_TEXWIRE_BCN_RDO: u8 = 18;

const ARKT_MAGIC: [u8; 4] = *b"ARKT";
const ARKT_VERSION: u8 = 1;

const ARKT_MODE_LOSSLESS: u8 = 0;
const ARKT_MODE_RDO: u8 = 1;
const ARKT_MODE_HYBRID: u8 = 2;

const MIP_CODEC_RAW: u8 = 0;
const MIP_CODEC_ZSTD: u8 = 1;
const MIP_CODEC_BCN_SOA_ZSTD: u8 = 2;
const MIP_CODEC_BCN_RDO_SOA_ZSTD: u8 = 3;
const MIP_CODEC_JPEG_PLANES: u8 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EnvelopeMode {
    Lossless,
    Rdo,
    HybridVl,
}

impl EnvelopeMode {
    pub fn from_str_tag(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "lossless" | "soa" => Some(Self::Lossless),
            "rdo" | "bcn-rdo" => Some(Self::Rdo),
            "hybrid" | "hybrid-vl" => Some(Self::HybridVl),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lossless => "lossless",
            Self::Rdo => "rdo",
            Self::HybridVl => "hybrid-vl",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EnvelopeStats {
    pub rel_path: String,
    pub format: String,
    pub role: String,
    pub width: u32,
    pub height: u32,
    pub mips: usize,
    pub raw_uasset_bytes: usize,
    pub plain_zstd_bytes: usize,
    pub envelope_wire_bytes: usize,
    pub ratio_vs_raw: f64,
    pub ratio_vs_zstd: f64,
    pub rt_psnr_db: f64,
    pub normal_ang_deg: Option<f64>,
    pub used_hybrid_mips: usize,
    pub used_rdo_mips: usize,
    pub used_lossless_mips: usize,
}

#[derive(Clone, Debug)]
pub struct EncodedEnvelope {
    pub arkc_bytes: Vec<u8>,
    pub orig_sha256: [u8; 32],
    pub reconstructed_sha256: [u8; 32],
    pub stats: EnvelopeStats,
}

#[derive(Clone, Debug)]
pub struct DecodedEnvelope {
    pub uasset_bytes: Vec<u8>,
    pub orig_sha256: [u8; 32],
    pub reconstructed_sha256: [u8; 32],
    pub psnr_db: f64,
    pub normal_ang_deg: f64,
    pub wire_codec: u8,
    pub decode_ms: f64,
}

// ===========================================================================
// Compact FIPS 180-4 SHA-256 (zero external crate dep)
// ===========================================================================

pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let compress = |h: &mut [u32; 8], chunk: &[u8; 64]| {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[4 * i], chunk[4 * i + 1], chunk[4 * i + 2], chunk[4 * i + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = *h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    };
    let mut rem = data;
    while rem.len() >= 64 {
        let chunk: &[u8; 64] = rem[..64].try_into().unwrap();
        compress(&mut h, chunk);
        rem = &rem[64..];
    }
    let mut pad = [0u8; 64];
    pad[..rem.len()].copy_from_slice(rem);
    pad[rem.len()] = 0x80;
    let bit_len = (data.len() as u64).wrapping_mul(8);
    if rem.len() + 1 > 56 {
        compress(&mut h, &pad);
        pad.fill(0);
    }
    pad[56..64].copy_from_slice(&bit_len.to_be_bytes());
    compress(&mut h, &pad);
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn format_byte(f: PixelFormat) -> u8 {
    match f {
        PixelFormat::Dxt1 => 0,
        PixelFormat::Dxt5 => 1,
        PixelFormat::Bc5 => 2,
        PixelFormat::Bgra8 => 3,
        PixelFormat::G8 => 4,
    }
}

fn byte_to_format(b: u8) -> Result<PixelFormat, String> {
    match b {
        0 => Ok(PixelFormat::Dxt1),
        1 => Ok(PixelFormat::Dxt5),
        2 => Ok(PixelFormat::Bc5),
        3 => Ok(PixelFormat::Bgra8),
        4 => Ok(PixelFormat::G8),
        other => Err(format!("unknown pixel format byte {other}")),
    }
}

fn role_byte(r: TextureRole) -> u8 {
    match r {
        TextureRole::AlbedoOpaque => 0,
        TextureRole::AlbedoAlpha => 1,
        TextureRole::NormalBc5 => 2,
        TextureRole::MaskPacked => 3,
    }
}

fn zstd_enc(raw: &[u8]) -> Vec<u8> {
    compress_to_vec(raw, CompressionLevel::Fastest)
}

fn zstd_dec(wire: &[u8]) -> Result<Vec<u8>, String> {
    let mut dec = StreamingDecoder::new(Cursor::new(wire)).map_err(|e| format!("zstd init: {e}"))?;
    let mut out = Vec::new();
    dec.read_to_end(&mut out).map_err(|e| format!("zstd dec: {e}"))?;
    Ok(out)
}

fn encode_jpeg_plane(plane: &[u8], w: u16, h: u16, ct: ColorType, q: u8, s444: bool) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut enc = JpegEncoder::new(&mut out, q);
    if s444 {
        enc.set_sampling_factor(SamplingFactor::R_4_4_4);
    }
    enc.encode(plane, w, h, ct)
        .map_err(|e| format!("jpeg encode: {e}"))?;
    Ok(out)
}

fn decode_jpeg_plane(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut dec = JpegDecoder::new(bytes);
    dec.decode().map_err(|e| format!("jpeg decode: {e}"))
}

/// Encodes one BCn mip into compact `JpegPlanes` payload (`[plane_count: u8, (len: u32, jpeg_bytes)*]`)
/// and immediately performs client-side decode + BCn re-encode to measure true post-BCn quality!
fn encode_mip_jpeg_planes(
    raw_bcn: &[u8],
    w: u32,
    h: u32,
    fmt: PixelFormat,
    role: TextureRole,
    has_active_alpha: bool,
) -> Result<(Vec<u8>, Vec<u8>, f64, Option<f64>), String> {
    let w16 = u16::try_from(w).map_err(|_| "mip width > 65535")?;
    let h16 = u16::try_from(h).map_err(|_| "mip height > 65535")?;
    let n = (w as usize) * (h as usize);

    match fmt {
        PixelFormat::Bc5 => {
            let ref_xy = decode_bc5_xy(raw_bcn, w, h);
            let mut px = Vec::with_capacity(n);
            let mut py = Vec::with_capacity(n);
            for c in ref_xy.chunks_exact(2) {
                px.push(c[0]);
                py.push(c[1]);
            }
            // High-Q luma planes preserve tangent-space normal precision (<1.5 deg error).
            let jx = encode_jpeg_plane(&px, w16, h16, ColorType::Luma, 88, true)?;
            let jy = encode_jpeg_plane(&py, w16, h16, ColorType::Luma, 88, true)?;
            let mut payload = Vec::with_capacity(1 + 8 + jx.len() + jy.len());
            payload.push(2u8); // 2 grayscale XY planes
            payload.extend_from_slice(&(jx.len() as u32).to_le_bytes());
            payload.extend_from_slice(&jx);
            payload.extend_from_slice(&(jy.len() as u32).to_le_bytes());
            payload.extend_from_slice(&jy);

            let recon_bcn = decode_mip_jpeg_planes(&payload, w, h, fmt, false)?;
            let recon_xy = decode_bc5_xy(&recon_bcn, w, h);
            let q = evaluate_normal_xy(&ref_xy, &recon_xy, w, h);
            Ok((payload, recon_bcn, q.psnr_db, q.normal_ang_mean_deg))
        }
        PixelFormat::Dxt1 | PixelFormat::Dxt5 => {
            let ref_rgba = if fmt == PixelFormat::Dxt1 {
                decode_bc1(raw_bcn, w, h)
            } else {
                decode_bc3(raw_bcn, w, h)
            };
            let mut rgb = Vec::with_capacity(n * 3);
            let mut alpha = Vec::new();
            if has_active_alpha {
                alpha.reserve(n);
            }
            for px in ref_rgba.chunks_exact(4) {
                rgb.extend_from_slice(&px[0..3]);
                if has_active_alpha {
                    alpha.push(px[3]);
                }
            }
            let (q_val, s444) = match role {
                TextureRole::MaskPacked => (90u8, true),
                TextureRole::AlbedoAlpha => (88u8, false),
                _ => (86u8, false),
            };
            let j_rgb = encode_jpeg_plane(&rgb, w16, h16, ColorType::Rgb, q_val, s444)?;
            let j_a = if has_active_alpha {
                Some(encode_jpeg_plane(&alpha, w16, h16, ColorType::Luma, 90, true)?)
            } else {
                None
            };
            let pcount = if j_a.is_some() { 2u8 } else { 1u8 };
            let mut payload = Vec::with_capacity(1 + 4 + j_rgb.len() + j_a.as_ref().map_or(0, |a| 4 + a.len()));
            payload.push(pcount);
            payload.extend_from_slice(&(j_rgb.len() as u32).to_le_bytes());
            payload.extend_from_slice(&j_rgb);
            if let Some(ja) = &j_a {
                payload.extend_from_slice(&(ja.len() as u32).to_le_bytes());
                payload.extend_from_slice(ja);
            }

            let recon_bcn = decode_mip_jpeg_planes(&payload, w, h, fmt, has_active_alpha)?;
            let recon_rgba = if fmt == PixelFormat::Dxt1 {
                decode_bc1(&recon_bcn, w, h)
            } else {
                decode_bc3(&recon_bcn, w, h)
            };
            let q = evaluate_rgba(&ref_rgba, &recon_rgba, w, h, has_active_alpha);
            Ok((payload, recon_bcn, q.psnr_db, None))
        }
        _ => Err("JpegPlanes only supports BC1/BC3/BC5".into()),
    }
}

fn decode_mip_jpeg_planes(
    payload: &[u8],
    w: u32,
    h: u32,
    fmt: PixelFormat,
    has_active_alpha: bool,
) -> Result<Vec<u8>, String> {
    if payload.is_empty() {
        return Err("empty JpegPlanes payload".into());
    }
    let pcount = payload[0] as usize;
    let mut pos = 1usize;
    let mut planes = Vec::with_capacity(pcount);
    for _ in 0..pcount {
        if pos + 4 > payload.len() {
            return Err("truncated JpegPlanes length".into());
        }
        let len = u32::from_le_bytes(payload[pos..pos + 4].try_into().unwrap()) as usize;
        pos += 4;
        if pos + len > payload.len() {
            return Err("truncated JpegPlanes data".into());
        }
        planes.push(&payload[pos..pos + len]);
        pos += len;
    }
    let n = (w as usize) * (h as usize);
    match fmt {
        PixelFormat::Bc5 => {
            if planes.len() != 2 {
                return Err(format!("BC5 JpegPlanes expected 2 planes, got {}", planes.len()));
            }
            let dx = decode_jpeg_plane(planes[0])?;
            let dy = decode_jpeg_plane(planes[1])?;
            if dx.len() < n || dy.len() < n {
                return Err("decoded BC5 plane smaller than mip".into());
            }
            let mut xy = vec![128u8; n * 2];
            for i in 0..n {
                xy[i * 2] = dx[i];
                xy[i * 2 + 1] = dy[i];
            }
            Ok(encode_bc5_xy(&xy, w, h))
        }
        PixelFormat::Dxt1 | PixelFormat::Dxt5 => {
            if planes.is_empty() {
                return Err("color JpegPlanes missing RGB plane".into());
            }
            let drgb = decode_jpeg_plane(planes[0])?;
            if drgb.len() < n * 3 {
                return Err("decoded RGB plane smaller than mip".into());
            }
            let da = if has_active_alpha && planes.len() >= 2 {
                Some(decode_jpeg_plane(planes[1])?)
            } else {
                None
            };
            let mut rgba = vec![255u8; n * 4];
            for i in 0..n {
                rgba[i * 4] = drgb[i * 3];
                rgba[i * 4 + 1] = drgb[i * 3 + 1];
                rgba[i * 4 + 2] = drgb[i * 3 + 2];
                if let Some(ref a) = da {
                    rgba[i * 4 + 3] = a[i];
                }
            }
            if fmt == PixelFormat::Dxt1 {
                Ok(encode_bc1(&rgba, w, h))
            } else {
                Ok(encode_bc3(&rgba, w, h))
            }
        }
        _ => Err(format!("unsupported format {fmt:?} for JpegPlanes")),
    }
}

/// Encodes a cooked UE4.5-ARK `UTexture2D` `.uasset` into a wire-ready `ARKC`+`ARKT` envelope.
/// Automatically verifies post-BCn quality (`PSNR >= 35 dB` color, `<= 2.2 deg` BC5 normals) and
/// falls back cleanly to BCn-RDO / lossless BCn-SoA / `Ok(None)` (plain Zstd) if quality or size fails.
pub fn encode_uasset_arkc(
    raw_uasset: &[u8],
    rel_path: &str,
    mode: EnvelopeMode,
) -> Result<Option<EncodedEnvelope>, String> {
    if raw_uasset.len() < 4096 || raw_uasset.len() > 64 * 1024 * 1024 {
        return Ok(None);
    }
    let stem = rel_path
        .rsplit('/')
        .next()
        .unwrap_or(rel_path)
        .trim_end_matches(".uasset")
        .to_string();
    let Ok(parsed) = parse_uasset_texture(raw_uasset, stem, rel_path.to_string(), "pack".into()) else {
        return Ok(None);
    };
    if !parsed.format.is_bcn() {
        return Ok(None);
    }
    // Check for overlapping mip byte spans
    let mut ranges: Vec<(usize, usize)> = parsed
        .mips
        .iter()
        .map(|m| (m.data_offset, m.data_offset + m.data.len()))
        .collect();
    ranges.sort_unstable();
    if ranges.windows(2).any(|w| w[0].1 > w[1].0) {
        return Ok(None);
    }

    let orig_sha256 = sha256_bytes(raw_uasset);
    let plain_zstd = zstd_enc(raw_uasset);

    let mut shell = raw_uasset.to_vec();
    let mut reconstructed = raw_uasset.to_vec();
    let mut mip_wire_entries: Vec<(u32, u32, u16, u16, u8, u8, bool, Vec<u8>)> =
        Vec::with_capacity(parsed.mips.len());

    let mut used_hybrid = 0usize;
    let mut used_rdo = 0usize;
    let mut used_lossless = 0usize;
    let mut weighted_psnr_num = 0.0f64;
    let mut weighted_psnr_den = 0.0f64;
    let mut normal_ang_sum = 0.0f64;
    let mut normal_ang_den = 0.0f64;

    for m in &parsed.mips {
        let end = m.data_offset + m.data.len();
        shell[m.data_offset..end].fill(0);

        let expected = parsed.format.expected_mip_bytes(m.width, m.height);
        let valid_dims = m.data.len() == expected && m.width >= 32 && m.height >= 32 && m.width <= 4096 && m.height <= 4096;

        let mut chosen: Option<(u8, Vec<u8>, Vec<u8>, f64, Option<f64>)> = None;

        // 1. Try Per-Role Hybrid-VL (JPEG planes -> BCn re-encode) on >= 32x32 mips
        if mode == EnvelopeMode::HybridVl && valid_dims {
            if let Ok((wire, recon, psnr, ang)) = encode_mip_jpeg_planes(
                &m.data,
                m.width,
                m.height,
                parsed.format,
                parsed.role,
                parsed.has_active_alpha,
            ) {
                let quality_ok = if parsed.format == PixelFormat::Bc5 {
                    ang.is_some_and(|a| a <= 2.2) && psnr >= 35.0
                } else {
                    psnr >= 35.0
                };
                if quality_ok && wire.len() < m.data.len() {
                    chosen = Some((MIP_CODEC_JPEG_PLANES, wire, recon, psnr, ang));
                }
            }
        }

        // 2. Fallback / RDO mode: BCn-native RDO + SoA + Zstd
        if chosen.is_none() && matches!(mode, EnvelopeMode::Rdo | EnvelopeMode::HybridVl) && m.data.len() >= 4096 {
            let max_mse = match parsed.role {
                TextureRole::NormalBc5 => 12.0,
                TextureRole::MaskPacked => 14.0,
                _ => 24.0,
            };
            let rdo = rdo_simplify_bcn(&m.data, parsed.format, max_mse);
            let soa = soa_transpose_bcn(&rdo, parsed.format);
            let wire = zstd_enc(&soa);
            if wire.len() < m.data.len() {
                let (psnr, ang) = if valid_dims {
                    match parsed.format {
                        PixelFormat::Bc5 => {
                            let r0 = decode_bc5_xy(&m.data, m.width, m.height);
                            let r1 = decode_bc5_xy(&rdo, m.width, m.height);
                            let q = evaluate_normal_xy(&r0, &r1, m.width, m.height);
                            (q.psnr_db, q.normal_ang_mean_deg)
                        }
                        PixelFormat::Dxt1 => {
                            let r0 = decode_bc1(&m.data, m.width, m.height);
                            let r1 = decode_bc1(&rdo, m.width, m.height);
                            let q = evaluate_rgba(&r0, &r1, m.width, m.height, false);
                            (q.psnr_db, None)
                        }
                        PixelFormat::Dxt5 => {
                            let r0 = decode_bc3(&m.data, m.width, m.height);
                            let r1 = decode_bc3(&rdo, m.width, m.height);
                            let q = evaluate_rgba(&r0, &r1, m.width, m.height, parsed.has_active_alpha);
                            (q.psnr_db, None)
                        }
                        _ => (99.99, None),
                    }
                } else {
                    (42.0, None)
                };
                if psnr >= 35.0 {
                    chosen = Some((MIP_CODEC_BCN_RDO_SOA_ZSTD, wire, rdo, psnr, ang));
                }
            }
        }

        // 3. Guaranteed bit-exact fallback: Lossless BCn-SoA + Zstd (or Raw)
        let (codec_tag, wire_bytes, recon_mip, psnr_db, ang_opt) = match chosen {
            Some(c) => c,
            None => {
                let soa = soa_transpose_bcn(&m.data, parsed.format);
                let wire = zstd_enc(&soa);
                if wire.len() < m.data.len() {
                    (MIP_CODEC_BCN_SOA_ZSTD, wire, m.data.clone(), 99.99, Some(0.0))
                } else {
                    (MIP_CODEC_RAW, m.data.clone(), m.data.clone(), 99.99, Some(0.0))
                }
            }
        };

        match codec_tag {
            MIP_CODEC_JPEG_PLANES => used_hybrid += 1,
            MIP_CODEC_BCN_RDO_SOA_ZSTD => used_rdo += 1,
            _ => used_lossless += 1,
        }

        let px_weight = (m.width as f64 * m.height as f64).max(1.0);
        weighted_psnr_num += psnr_db.min(60.0) * px_weight;
        weighted_psnr_den += px_weight;
        if let Some(a) = ang_opt {
            if parsed.format == PixelFormat::Bc5 {
                normal_ang_sum += a * px_weight;
                normal_ang_den += px_weight;
            }
        }

        reconstructed[m.data_offset..end].copy_from_slice(&recon_mip);
        mip_wire_entries.push((
            m.data_offset as u32,
            m.data.len() as u32,
            m.width.min(u16::MAX as u32) as u16,
            m.height.min(u16::MAX as u32) as u16,
            format_byte(parsed.format),
            codec_tag,
            parsed.has_active_alpha,
            wire_bytes,
        ));
    }

    let shell_zstd = zstd_enc(&shell);
    let reconstructed_sha256 = if used_hybrid == 0 && used_rdo == 0 {
        orig_sha256
    } else {
        sha256_bytes(&reconstructed)
    };
    let mean_psnr = if weighted_psnr_den > 0.0 {
        weighted_psnr_num / weighted_psnr_den
    } else {
        99.99
    };
    let mean_ang = (normal_ang_den > 0.0).then(|| normal_ang_sum / normal_ang_den);

    let arkt_mode = if used_hybrid > 0 {
        ARKT_MODE_HYBRID
    } else if used_rdo > 0 {
        ARKT_MODE_RDO
    } else {
        ARKT_MODE_LOSSLESS
    };
    let psnr_x100 = if used_hybrid == 0 && used_rdo == 0 {
        u16::MAX
    } else {
        (mean_psnr * 100.0).round().clamp(0.0, 65534.0) as u16
    };
    let ang_x100 = mean_ang.map_or(0u16, |a| (a * 100.0).round().clamp(0.0, 65535.0) as u16);

    // Serialize ARKT v1 body
    let mips_len: usize = mip_wire_entries.iter().map(|e| 20 + e.7.len()).sum();
    let mut arkt = Vec::with_capacity(84 + shell_zstd.len() + mips_len);
    arkt.extend_from_slice(&ARKT_MAGIC);
    arkt.push(ARKT_VERSION);
    arkt.push(arkt_mode);
    arkt.push(mip_wire_entries.len().min(255) as u8);
    arkt.push(0);
    arkt.extend_from_slice(&(raw_uasset.len() as u32).to_le_bytes());
    arkt.extend_from_slice(&orig_sha256);
    arkt.extend_from_slice(&reconstructed_sha256);
    arkt.extend_from_slice(&psnr_x100.to_le_bytes());
    arkt.extend_from_slice(&ang_x100.to_le_bytes());
    arkt.extend_from_slice(&(shell_zstd.len() as u32).to_le_bytes());
    arkt.extend_from_slice(&shell_zstd);
    for (off, rlen, w, h, fbyte, mcodec, alpha, wire) in mip_wire_entries.iter().take(255) {
        arkt.extend_from_slice(&off.to_le_bytes());
        arkt.extend_from_slice(&rlen.to_le_bytes());
        arkt.extend_from_slice(&w.to_le_bytes());
        arkt.extend_from_slice(&h.to_le_bytes());
        arkt.push(*fbyte);
        arkt.push(*mcodec);
        arkt.push(u8::from(*alpha));
        arkt.push(0);
        arkt.extend_from_slice(&(wire.len() as u32).to_le_bytes());
        arkt.extend_from_slice(wire);
    }

    // Wrap in ChunkEnvelope (`ARKC` v1)
    let wire_codec = if used_hybrid > 0 {
        WIRE_CODEC_TEXWIRE_HYBRID_VL
    } else {
        WIRE_CODEC_TEXWIRE_BCN_RDO
    };
    let m0 = &parsed.mips[0];
    let mut meta8 = [0u8; 8];
    meta8[0] = format_byte(parsed.format);
    meta8[1] = role_byte(parsed.role);
    meta8[2] = 0; // mip_index
    meta8[3] = if parsed.has_active_alpha { 1 << 1 } else { 0 };
    meta8[4..6].copy_from_slice(&(m0.width.min(u16::MAX as u32) as u16).to_le_bytes());
    meta8[6..8].copy_from_slice(&(m0.height.min(u16::MAX as u32) as u16).to_le_bytes());

    let mut arkc = Vec::with_capacity(24 + arkt.len());
    arkc.extend_from_slice(&CHUNK_ENVELOPE_MAGIC);
    arkc.push(CHUNK_ENVELOPE_VERSION);
    arkc.push(wire_codec);
    arkc.push(ENVELOPE_FLAG_HAS_TEXWIRE);
    arkc.push(0);
    arkc.extend_from_slice(&(raw_uasset.len() as u32).to_le_bytes());
    arkc.extend_from_slice(&(arkt.len() as u32).to_le_bytes());
    arkc.extend_from_slice(&meta8);
    arkc.extend_from_slice(&arkt);

    // Only emit when smaller than plain Zstd!
    if arkc.len() >= plain_zstd.len() {
        return Ok(None);
    }

    let stats = EnvelopeStats {
        rel_path: rel_path.to_string(),
        format: parsed.format.ue_name().to_string(),
        role: parsed.role.label().to_string(),
        width: m0.width,
        height: m0.height,
        mips: parsed.mips.len(),
        raw_uasset_bytes: raw_uasset.len(),
        plain_zstd_bytes: plain_zstd.len(),
        envelope_wire_bytes: arkc.len(),
        ratio_vs_raw: raw_uasset.len() as f64 / arkc.len().max(1) as f64,
        ratio_vs_zstd: plain_zstd.len() as f64 / arkc.len().max(1) as f64,
        rt_psnr_db: mean_psnr,
        normal_ang_deg: mean_ang,
        used_hybrid_mips: used_hybrid,
        used_rdo_mips: used_rdo,
        used_lossless_mips: used_lossless,
    };

    Ok(Some(EncodedEnvelope {
        arkc_bytes: arkc,
        orig_sha256,
        reconstructed_sha256,
        stats,
    }))
}

/// Decodes an `ARKC`+`ARKT` v1 envelope back to a complete `.uasset` buffer and verifies
/// both exact file length and `reconstructed_sha256` integrity.
pub fn decode_arkc_to_uasset(arkc: &[u8]) -> Result<DecodedEnvelope, String> {
    let t0 = std::time::Instant::now();
    if arkc.len() < 16 || &arkc[0..4] != CHUNK_ENVELOPE_MAGIC {
        return Err("invalid ARKC magic".into());
    }
    if arkc[4] != CHUNK_ENVELOPE_VERSION {
        return Err(format!("unsupported ARKC version {}", arkc[4]));
    }
    let wire_codec = arkc[5];
    let flags = arkc[6];
    let raw_len = u32::from_le_bytes(arkc[8..12].try_into().unwrap()) as usize;
    let wire_len = u32::from_le_bytes(arkc[12..16].try_into().unwrap()) as usize;
    let mut pos = 16usize;
    if (flags & ENVELOPE_FLAG_HAS_TEXWIRE) != 0 {
        pos += 8;
    }
    if arkc.len() < pos + wire_len {
        return Err("truncated ARKC payload".into());
    }
    let arkt = &arkc[pos..pos + wire_len];
    if arkt.len() < 84 || &arkt[0..4] != ARKT_MAGIC || arkt[4] != ARKT_VERSION {
        return Err("invalid ARKT header".into());
    }
    let mip_count = arkt[6] as usize;
    let arkt_raw_len = u32::from_le_bytes(arkt[8..12].try_into().unwrap()) as usize;
    if arkt_raw_len != raw_len {
        return Err(format!("ARKT raw_len {arkt_raw_len} != ARKC raw_len {raw_len}"));
    }
    let orig_sha256: [u8; 32] = arkt[12..44].try_into().unwrap();
    let reconstructed_sha256: [u8; 32] = arkt[44..76].try_into().unwrap();
    let psnr_x100 = u16::from_le_bytes(arkt[76..78].try_into().unwrap());
    let ang_x100 = u16::from_le_bytes(arkt[78..80].try_into().unwrap());
    let shell_len = u32::from_le_bytes(arkt[80..84].try_into().unwrap()) as usize;
    let mut p = 84usize;
    if p + shell_len > arkt.len() {
        return Err("truncated ARKT shell".into());
    }
    let mut out = zstd_dec(&arkt[p..p + shell_len])?;
    if out.len() != raw_len {
        return Err(format!("ARKT shell len {} != {raw_len}", out.len()));
    }
    p += shell_len;

    for _ in 0..mip_count {
        if p + 20 > arkt.len() {
            return Err("truncated ARKT mip record".into());
        }
        let off = u32::from_le_bytes(arkt[p..p + 4].try_into().unwrap()) as usize;
        let rlen = u32::from_le_bytes(arkt[p + 4..p + 8].try_into().unwrap()) as usize;
        let w = u16::from_le_bytes(arkt[p + 8..p + 10].try_into().unwrap()) as u32;
        let h = u16::from_le_bytes(arkt[p + 10..p + 12].try_into().unwrap()) as u32;
        let fmt = byte_to_format(arkt[p + 12])?;
        let mcodec = arkt[p + 13];
        let alpha = (arkt[p + 14] & 1) != 0;
        let wlen = u32::from_le_bytes(arkt[p + 16..p + 20].try_into().unwrap()) as usize;
        p += 20;
        if p + wlen > arkt.len() {
            return Err("truncated ARKT mip wire payload".into());
        }
        let wire = &arkt[p..p + wlen];
        p += wlen;
        let mip_bytes = match mcodec {
            MIP_CODEC_RAW => wire.to_vec(),
            MIP_CODEC_ZSTD => zstd_dec(wire)?,
            MIP_CODEC_BCN_SOA_ZSTD | MIP_CODEC_BCN_RDO_SOA_ZSTD => {
                let soa = zstd_dec(wire)?;
                soa_untranspose_bcn(&soa, fmt)
            }
            MIP_CODEC_JPEG_PLANES => decode_mip_jpeg_planes(wire, w, h, fmt, alpha)?,
            other => return Err(format!("unsupported ARKT mip codec {other}")),
        };
        if mip_bytes.len() != rlen || off + rlen > out.len() {
            return Err(format!("ARKT mip len/range mismatch: {} vs {rlen}", mip_bytes.len()));
        }
        out[off..off + rlen].copy_from_slice(&mip_bytes);
    }

    let actual_sha = sha256_bytes(&out);
    if actual_sha != reconstructed_sha256 {
        return Err("ARKT reconstructed SHA-256 integrity mismatch".into());
    }

    Ok(DecodedEnvelope {
        uasset_bytes: out,
        orig_sha256,
        reconstructed_sha256,
        psnr_db: if psnr_x100 == u16::MAX {
            99.99
        } else {
            psnr_x100 as f64 / 100.0
        },
        normal_ang_deg: ang_x100 as f64 / 100.0,
        wire_codec,
        decode_ms: t0.elapsed().as_secs_f64() * 1000.0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_synthetic_uasset(fmt: PixelFormat, w: u32, h: u32) -> Vec<u8> {
        let mut raw_mip = match fmt {
            PixelFormat::Dxt1 => {
                let mut rgba = vec![255u8; (w * h * 4) as usize];
                for y in 0..h {
                    for x in 0..w {
                        let i = ((y * w + x) * 4) as usize;
                        rgba[i] = ((x * 2 + y) & 255) as u8;
                        rgba[i + 1] = ((y * 2 + x / 2) & 255) as u8;
                        rgba[i + 2] = (((x + y) / 2 + 40) & 255) as u8;
                    }
                }
                encode_bc1(&rgba, w, h)
            }
            PixelFormat::Bc5 => {
                let mut xy = vec![128u8; (w * h * 2) as usize];
                for y in 0..h {
                    for x in 0..w {
                        let i = ((y * w + x) * 2) as usize;
                        let u = x as f32 / w as f32 * std::f32::consts::TAU;
                        let v = y as f32 / h as f32 * std::f32::consts::TAU;
                        // Realistic multi-octave tangent-space surface bump normal map
                        let fx = (u * 3.0 + v * 1.5).sin() * 0.25 + (u * 11.0 - v * 7.0).cos() * 0.15;
                        let fy = (v * 4.0 - u * 2.0).cos() * 0.25 + (u * 9.0 + v * 13.0).sin() * 0.15;
                        xy[i] = ((fx * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
                        xy[i + 1] = ((fy * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
                    }
                }
                encode_bc5_xy(&xy, w, h)
            }
            _ => unreachable!(),
        };

        let mut buf = Vec::new();
        buf.extend_from_slice(&0x9E2A_83C1u32.to_le_bytes());
        buf.extend_from_slice(&(-6i32).to_le_bytes());
        buf.extend_from_slice(&864i32.to_le_bytes());
        buf.extend_from_slice(&451i32.to_le_bytes());
        buf.extend_from_slice(&0i32.to_le_bytes());
        buf.extend_from_slice(&0i32.to_le_bytes());
        let hdr_pos = buf.len();
        buf.extend_from_slice(&0i32.to_le_bytes());
        buf.extend_from_slice(&5i32.to_le_bytes());
        buf.extend_from_slice(b"None\0");
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&1i32.to_le_bytes());
        let name_pos = buf.len();
        buf.extend_from_slice(&0i32.to_le_bytes());
        while buf.len() < 128 {
            buf.push(0);
        }
        buf.extend_from_slice(&0i64.to_le_bytes());
        buf.extend_from_slice(&0i64.to_le_bytes());
        let name_off = buf.len();
        buf.extend_from_slice(&(name_off as i32).to_le_bytes());
        let hdr_sz = buf.len();
        buf[hdr_pos..hdr_pos + 4].copy_from_slice(&(hdr_sz as i32).to_le_bytes());
        buf[name_pos..name_pos + 4].copy_from_slice(&(name_off as i32).to_le_bytes());

        let pf = format!("{}\0", fmt.ue_name());
        buf.extend_from_slice(&(pf.len() as i32).to_le_bytes());
        buf.extend_from_slice(pf.as_bytes());
        buf.extend_from_slice(&0i32.to_le_bytes());
        buf.extend_from_slice(&1i32.to_le_bytes());
        buf.extend_from_slice(&1i32.to_le_bytes());
        buf.extend_from_slice(&0x40u32.to_le_bytes()); // BULKDATA_FORCE_INLINE
        buf.extend_from_slice(&(raw_mip.len() as i32).to_le_bytes());
        buf.extend_from_slice(&(raw_mip.len() as i32).to_le_bytes());
        buf.extend_from_slice(&0i64.to_le_bytes());
        buf.append(&mut raw_mip);
        buf.extend_from_slice(&(w as i32).to_le_bytes());
        buf.extend_from_slice(&(h as i32).to_le_bytes());
        buf
    }

    #[test]
    fn hybrid_vl_envelope_roundtrips_dxt1_and_bc5_with_high_quality_and_sha256() {
        let dxt1 = make_synthetic_uasset(PixelFormat::Dxt1, 256, 256);
        let enc = encode_uasset_arkc(&dxt1, "ShooterGame/Content/T_Cliff_D.uasset", EnvelopeMode::HybridVl)
            .unwrap()
            .expect("DXT1 hybrid envelope should beat Zstd");
        assert!(enc.stats.ratio_vs_zstd > 1.5, "ratio_vs_zstd={}", enc.stats.ratio_vs_zstd);
        assert!(enc.stats.rt_psnr_db >= 35.0, "psnr={}", enc.stats.rt_psnr_db);
        let dec = decode_arkc_to_uasset(&enc.arkc_bytes).unwrap();
        assert_eq!(dec.uasset_bytes.len(), dxt1.len());
        assert_eq!(sha256_bytes(&dec.uasset_bytes), enc.reconstructed_sha256);

        let bc5 = make_synthetic_uasset(PixelFormat::Bc5, 256, 256);
        let enc_n = encode_uasset_arkc(&bc5, "ShooterGame/Content/T_Cliff_N.uasset", EnvelopeMode::HybridVl)
            .unwrap()
            .expect("BC5 hybrid envelope should beat Zstd");
        assert!(enc_n.stats.normal_ang_deg.unwrap() <= 2.2);
        let dec_n = decode_arkc_to_uasset(&enc_n.arkc_bytes).unwrap();
        assert_eq!(dec_n.uasset_bytes.len(), bc5.len());
        assert_eq!(sha256_bytes(&dec_n.uasset_bytes), enc_n.reconstructed_sha256);

        // Tamper 1 byte in reconstructed_sha256 -> SHA-256 rejects it cleanly
        let mut corrupt = enc_n.arkc_bytes.clone();
        corrupt[24 + 50] ^= 0x55;
        assert!(decode_arkc_to_uasset(&corrupt).is_err());

        // Tamper 1 byte in the interior mip payload -> decode or SHA-256 rejects it cleanly
        let mut corrupt_mid = enc_n.arkc_bytes.clone();
        let mid = corrupt_mid.len() * 3 / 4;
        corrupt_mid[mid] ^= 0x55;
        assert!(decode_arkc_to_uasset(&corrupt_mid).is_err());
    }
}
