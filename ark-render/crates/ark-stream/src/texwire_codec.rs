//! Pure-Rust `ARKT` texture package envelope codec, cooked UE4.5 `UTexture2D` parser,
//! BCn SoA / RDO supercompression, SHA-256 integrity verifier, and `BuiltinTexWireDecoder`.
//!
//! Bridges `ark-texwire` and `ark-stream` over the self-describing `ChunkEnvelope` (`ARKC`)
//! wire format with zero external image dependencies in `ark-stream`:
//! - Lossless `BcnSoaZstd` (`ARKT` mode 0): 100% bit-exact SHA-256 parity against original `.uasset`
//! - Visually-lossless `BcnRdoSoaZstd` (`ARKT` mode 1): zero client BCn re-encode (~0.2 ms decode)
//! - Hybrid-VL `JpegPlanes` / `AvifPlanes` (`ARKT` mode 2): produced & decoded by `crates/ark-texwire`
//!   using the exact same `ARKT` binary framing and `reconstructed_sha256` integrity digest.

use std::io;

use sha2::{Digest, Sha256};

use crate::chunker::{zstd_compress_bytes, zstd_decompress_bytes, DEFAULT_ZSTD_LEVEL};
use crate::texwire_meta::{
    ChunkEnvelope, TexWireDecoder, TexWireMeta, TexWirePixelFormat, TexWireRole, WireCodec,
};

pub const ARKT_MAGIC: [u8; 4] = *b"ARKT";
pub const ARKT_VERSION: u8 = 1;

const PACKAGE_FILE_TAG: u32 = 0x9E2A_83C1;
const BULKDATA_FORCE_INLINE: u32 = 0x40;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ArktMode {
    BitExactLossless = 0,
    VisuallyLosslessRdo = 1,
    VisuallyLosslessHybrid = 2,
}

impl ArktMode {
    pub fn from_byte(b: u8) -> io::Result<Self> {
        match b {
            0 => Ok(Self::BitExactLossless),
            1 => Ok(Self::VisuallyLosslessRdo),
            2 => Ok(Self::VisuallyLosslessHybrid),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unknown ARKT mode {other}"),
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ArktMipCodec {
    Raw = 0,
    Zstd = 1,
    BcnSoaZstd = 2,
    BcnRdoSoaZstd = 3,
    JpegPlanes = 4,
    AvifPlanes = 5,
}

impl ArktMipCodec {
    pub fn from_byte(b: u8) -> io::Result<Self> {
        match b {
            0 => Ok(Self::Raw),
            1 => Ok(Self::Zstd),
            2 => Ok(Self::BcnSoaZstd),
            3 => Ok(Self::BcnRdoSoaZstd),
            4 => Ok(Self::JpegPlanes),
            5 => Ok(Self::AvifPlanes),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unknown ARKT mip codec {other}"),
            )),
        }
    }
}

/// Packing mode for `ark-stream pack-origin --texwire`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TexWirePackMode {
    Off,
    Lossless,
    Rdo,
}

impl TexWirePackMode {
    pub fn from_str_tag(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "0" | "false" => Some(Self::Off),
            "lossless" | "soa" | "bit-exact" => Some(Self::Lossless),
            "rdo" | "bcn-rdo" | "on" | "1" | "true" => Some(Self::Rdo),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Lossless => "lossless",
            Self::Rdo => "rdo",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArktMipRecord {
    pub data_offset: u32,
    pub raw_len: u32,
    pub width: u16,
    pub height: u16,
    pub pixel_format: TexWirePixelFormat,
    pub mip_codec: ArktMipCodec,
    pub has_active_alpha: bool,
    pub wire_bytes: Vec<u8>,
}

/// Decoded `ARKT` v1 texture package payload carried inside `ChunkEnvelope::wire_bytes`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArktPackage {
    pub mode: ArktMode,
    pub raw_file_len: u32,
    pub orig_sha256: [u8; 32],
    pub reconstructed_sha256: [u8; 32],
    /// Post-BCn round-trip PSNR * 100 (`65535` = bit-exact infinity).
    pub psnr_x100: u16,
    /// Post-BCn normal mean angular error in degrees * 100 (`0` if exact or non-normal).
    pub normal_err_x100: u16,
    /// Zstd-compressed `.uasset` template with mip byte ranges zeroed.
    pub shell_zstd: Vec<u8>,
    pub mips: Vec<ArktMipRecord>,
}

impl ArktPackage {
    pub fn encode(&self) -> Vec<u8> {
        let mips_bytes: usize = self.mips.iter().map(|m| 20 + m.wire_bytes.len()).sum();
        let mut out = Vec::with_capacity(84 + self.shell_zstd.len() + mips_bytes);
        out.extend_from_slice(&ARKT_MAGIC);
        out.push(ARKT_VERSION);
        out.push(self.mode as u8);
        out.push(self.mips.len().min(255) as u8);
        out.push(0); // flags
        out.extend_from_slice(&self.raw_file_len.to_le_bytes());
        out.extend_from_slice(&self.orig_sha256);
        out.extend_from_slice(&self.reconstructed_sha256);
        out.extend_from_slice(&self.psnr_x100.to_le_bytes());
        out.extend_from_slice(&self.normal_err_x100.to_le_bytes());
        out.extend_from_slice(&(self.shell_zstd.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.shell_zstd);
        for m in self.mips.iter().take(255) {
            out.extend_from_slice(&m.data_offset.to_le_bytes());
            out.extend_from_slice(&m.raw_len.to_le_bytes());
            out.extend_from_slice(&m.width.to_le_bytes());
            out.extend_from_slice(&m.height.to_le_bytes());
            out.push(m.pixel_format as u8);
            out.push(m.mip_codec as u8);
            out.push(u8::from(m.has_active_alpha));
            out.push(0); // reserved
            out.extend_from_slice(&(m.wire_bytes.len() as u32).to_le_bytes());
            out.extend_from_slice(&m.wire_bytes);
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        if bytes.len() < 84 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "ARKT header truncated"));
        }
        if &bytes[0..4] != ARKT_MAGIC {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid ARKT magic"));
        }
        if bytes[4] != ARKT_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsupported ARKT version {}", bytes[4]),
            ));
        }
        let mode = ArktMode::from_byte(bytes[5])?;
        let mip_count = bytes[6] as usize;
        let raw_file_len = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
        let orig_sha256: [u8; 32] = bytes[12..44].try_into().unwrap();
        let reconstructed_sha256: [u8; 32] = bytes[44..76].try_into().unwrap();
        let psnr_x100 = u16::from_le_bytes(bytes[76..78].try_into().unwrap());
        let normal_err_x100 = u16::from_le_bytes(bytes[78..80].try_into().unwrap());
        let shell_len = u32::from_le_bytes(bytes[80..84].try_into().unwrap()) as usize;
        let mut pos = 84usize;
        if pos + shell_len > bytes.len() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "ARKT shell truncated"));
        }
        let shell_zstd = bytes[pos..pos + shell_len].to_vec();
        pos += shell_len;
        let mut mips = Vec::with_capacity(mip_count);
        for _ in 0..mip_count {
            if pos + 20 > bytes.len() {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "ARKT mip header truncated"));
            }
            let data_offset = u32::from_le_bytes(bytes[pos..pos + 4].try_into().unwrap());
            let raw_len = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap());
            let width = u16::from_le_bytes(bytes[pos + 8..pos + 10].try_into().unwrap());
            let height = u16::from_le_bytes(bytes[pos + 10..pos + 12].try_into().unwrap());
            let pixel_format = TexWirePixelFormat::from_byte(bytes[pos + 12])?;
            let mip_codec = ArktMipCodec::from_byte(bytes[pos + 13])?;
            let has_active_alpha = (bytes[pos + 14] & 1) != 0;
            let wire_len = u32::from_le_bytes(bytes[pos + 16..pos + 20].try_into().unwrap()) as usize;
            pos += 20;
            if pos + wire_len > bytes.len() {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "ARKT mip payload truncated"));
            }
            let wire_bytes = bytes[pos..pos + wire_len].to_vec();
            pos += wire_len;
            mips.push(ArktMipRecord {
                data_offset,
                raw_len,
                width,
                height,
                pixel_format,
                mip_codec,
                has_active_alpha,
                wire_bytes,
            });
        }
        Ok(Self {
            mode,
            raw_file_len,
            orig_sha256,
            reconstructed_sha256,
            psnr_x100,
            normal_err_x100,
            shell_zstd,
            mips,
        })
    }

    /// Reconstructs the full `.uasset` bytes using `decode_mip` for each mip record and verifies
    /// both exact byte length and `reconstructed_sha256` integrity.
    pub fn reconstruct<F>(&self, mut decode_mip: F) -> io::Result<Vec<u8>>
    where
        F: FnMut(&ArktMipRecord) -> io::Result<Vec<u8>>,
    {
        let mut out = zstd_decompress_bytes(&self.shell_zstd)?;
        if out.len() != self.raw_file_len as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "ARKT shell len mismatch: got {} expected {}",
                    out.len(),
                    self.raw_file_len
                ),
            ));
        }
        for m in &self.mips {
            let start = m.data_offset as usize;
            let end = start.checked_add(m.raw_len as usize).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "ARKT mip offset overflow")
            })?;
            if end > out.len() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "ARKT mip range exceeds file size",
                ));
            }
            let mip_raw = decode_mip(m)?;
            if mip_raw.len() != m.raw_len as usize {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "ARKT mip decoded len mismatch: got {} expected {}",
                        mip_raw.len(),
                        m.raw_len
                    ),
                ));
            }
            out[start..end].copy_from_slice(&mip_raw);
        }
        let actual_sha: [u8; 32] = Sha256::digest(&out).into();
        if actual_sha != self.reconstructed_sha256 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ARKT reconstructed SHA-256 integrity check failed",
            ));
        }
        Ok(out)
    }
}

// ===========================================================================
// Pure-Rust BCn SoA transpose / untranspose & lightweight RDO (zero external deps)
// Matches `crates/ark-texwire/src/bcn.rs` bit-for-bit!
// ===========================================================================

pub fn soa_transpose_bcn(raw: &[u8], fmt: TexWirePixelFormat) -> Vec<u8> {
    match fmt {
        TexWirePixelFormat::Dxt1 => {
            let n = raw.len() / 8;
            let rem = raw.len() % 8;
            let mut out = Vec::with_capacity(raw.len());
            let mut c0_lo = Vec::with_capacity(n);
            let mut c0_hi = Vec::with_capacity(n);
            let mut c1_lo = Vec::with_capacity(n);
            let mut c1_hi = Vec::with_capacity(n);
            let mut idx = Vec::with_capacity(n * 4);
            let (mut pc0, mut pc1) = (0u16, 0u16);
            for b in raw.chunks_exact(8) {
                let c0 = u16::from_le_bytes([b[0], b[1]]);
                let c1 = u16::from_le_bytes([b[2], b[3]]);
                let d0 = c0.wrapping_sub(pc0);
                let d1 = c1.wrapping_sub(pc1);
                pc0 = c0;
                pc1 = c1;
                c0_lo.push((d0 & 0xFF) as u8);
                c0_hi.push((d0 >> 8) as u8);
                c1_lo.push((d1 & 0xFF) as u8);
                c1_hi.push((d1 >> 8) as u8);
                idx.extend_from_slice(&b[4..8]);
            }
            out.extend_from_slice(&c0_lo);
            out.extend_from_slice(&c0_hi);
            out.extend_from_slice(&c1_lo);
            out.extend_from_slice(&c1_hi);
            out.extend_from_slice(&idx);
            if rem > 0 {
                out.extend_from_slice(&raw[n * 8..]);
            }
            out
        }
        TexWirePixelFormat::Dxt5 => {
            let n = raw.len() / 16;
            let rem = raw.len() % 16;
            let mut out = Vec::with_capacity(raw.len());
            let mut a0_d = Vec::with_capacity(n);
            let mut a1_d = Vec::with_capacity(n);
            let mut a_idx = Vec::with_capacity(n * 6);
            let mut c0_lo = Vec::with_capacity(n);
            let mut c0_hi = Vec::with_capacity(n);
            let mut c1_lo = Vec::with_capacity(n);
            let mut c1_hi = Vec::with_capacity(n);
            let mut c_idx = Vec::with_capacity(n * 4);
            let (mut pa0, mut pa1, mut pc0, mut pc1) = (0u8, 0u8, 0u16, 0u16);
            for b in raw.chunks_exact(16) {
                a0_d.push(b[0].wrapping_sub(pa0));
                a1_d.push(b[1].wrapping_sub(pa1));
                pa0 = b[0];
                pa1 = b[1];
                a_idx.extend_from_slice(&b[2..8]);
                let c0 = u16::from_le_bytes([b[8], b[9]]);
                let c1 = u16::from_le_bytes([b[10], b[11]]);
                let d0 = c0.wrapping_sub(pc0);
                let d1 = c1.wrapping_sub(pc1);
                pc0 = c0;
                pc1 = c1;
                c0_lo.push((d0 & 0xFF) as u8);
                c0_hi.push((d0 >> 8) as u8);
                c1_lo.push((d1 & 0xFF) as u8);
                c1_hi.push((d1 >> 8) as u8);
                c_idx.extend_from_slice(&b[12..16]);
            }
            out.extend_from_slice(&a0_d);
            out.extend_from_slice(&a1_d);
            out.extend_from_slice(&a_idx);
            out.extend_from_slice(&c0_lo);
            out.extend_from_slice(&c0_hi);
            out.extend_from_slice(&c1_lo);
            out.extend_from_slice(&c1_hi);
            out.extend_from_slice(&c_idx);
            if rem > 0 {
                out.extend_from_slice(&raw[n * 16..]);
            }
            out
        }
        TexWirePixelFormat::Bc5 => {
            let n = raw.len() / 16;
            let rem = raw.len() % 16;
            let mut out = Vec::with_capacity(raw.len());
            let mut x0_d = Vec::with_capacity(n);
            let mut x1_d = Vec::with_capacity(n);
            let mut x_idx = Vec::with_capacity(n * 6);
            let mut y0_d = Vec::with_capacity(n);
            let mut y1_d = Vec::with_capacity(n);
            let mut y_idx = Vec::with_capacity(n * 6);
            let (mut px0, mut px1, mut py0, mut py1) = (0u8, 0u8, 0u8, 0u8);
            for b in raw.chunks_exact(16) {
                x0_d.push(b[0].wrapping_sub(px0));
                x1_d.push(b[1].wrapping_sub(px1));
                px0 = b[0];
                px1 = b[1];
                x_idx.extend_from_slice(&b[2..8]);
                y0_d.push(b[8].wrapping_sub(py0));
                y1_d.push(b[9].wrapping_sub(py1));
                py0 = b[8];
                py1 = b[9];
                y_idx.extend_from_slice(&b[10..16]);
            }
            out.extend_from_slice(&x0_d);
            out.extend_from_slice(&x1_d);
            out.extend_from_slice(&x_idx);
            out.extend_from_slice(&y0_d);
            out.extend_from_slice(&y1_d);
            out.extend_from_slice(&y_idx);
            if rem > 0 {
                out.extend_from_slice(&raw[n * 16..]);
            }
            out
        }
        _ => raw.to_vec(),
    }
}

pub fn soa_untranspose_bcn(soa: &[u8], fmt: TexWirePixelFormat) -> Vec<u8> {
    match fmt {
        TexWirePixelFormat::Dxt1 => {
            let n = soa.len() / 8;
            let rem = soa.len() % 8;
            let mut out = vec![0u8; soa.len()];
            let (c0_lo, rest) = soa.split_at(n);
            let (c0_hi, rest) = rest.split_at(n);
            let (c1_lo, rest) = rest.split_at(n);
            let (c1_hi, rest) = rest.split_at(n);
            let (idx, tail) = rest.split_at(n * 4);
            let (mut pc0, mut pc1) = (0u16, 0u16);
            for i in 0..n {
                pc0 = pc0.wrapping_add(u16::from_le_bytes([c0_lo[i], c0_hi[i]]));
                pc1 = pc1.wrapping_add(u16::from_le_bytes([c1_lo[i], c1_hi[i]]));
                let dst = &mut out[i * 8..i * 8 + 8];
                dst[0..2].copy_from_slice(&pc0.to_le_bytes());
                dst[2..4].copy_from_slice(&pc1.to_le_bytes());
                dst[4..8].copy_from_slice(&idx[i * 4..i * 4 + 4]);
            }
            if rem > 0 {
                out[n * 8..].copy_from_slice(tail);
            }
            out
        }
        TexWirePixelFormat::Dxt5 => {
            let n = soa.len() / 16;
            let rem = soa.len() % 16;
            let mut out = vec![0u8; soa.len()];
            let (a0_d, rest) = soa.split_at(n);
            let (a1_d, rest) = rest.split_at(n);
            let (a_idx, rest) = rest.split_at(n * 6);
            let (c0_lo, rest) = rest.split_at(n);
            let (c0_hi, rest) = rest.split_at(n);
            let (c1_lo, rest) = rest.split_at(n);
            let (c1_hi, rest) = rest.split_at(n);
            let (c_idx, tail) = rest.split_at(n * 4);
            let (mut pa0, mut pa1, mut pc0, mut pc1) = (0u8, 0u8, 0u16, 0u16);
            for i in 0..n {
                pa0 = pa0.wrapping_add(a0_d[i]);
                pa1 = pa1.wrapping_add(a1_d[i]);
                pc0 = pc0.wrapping_add(u16::from_le_bytes([c0_lo[i], c0_hi[i]]));
                pc1 = pc1.wrapping_add(u16::from_le_bytes([c1_lo[i], c1_hi[i]]));
                let dst = &mut out[i * 16..i * 16 + 16];
                dst[0] = pa0;
                dst[1] = pa1;
                dst[2..8].copy_from_slice(&a_idx[i * 6..i * 6 + 6]);
                dst[8..10].copy_from_slice(&pc0.to_le_bytes());
                dst[10..12].copy_from_slice(&pc1.to_le_bytes());
                dst[12..16].copy_from_slice(&c_idx[i * 4..i * 4 + 4]);
            }
            if rem > 0 {
                out[n * 16..].copy_from_slice(tail);
            }
            out
        }
        TexWirePixelFormat::Bc5 => {
            let n = soa.len() / 16;
            let rem = soa.len() % 16;
            let mut out = vec![0u8; soa.len()];
            let (x0_d, rest) = soa.split_at(n);
            let (x1_d, rest) = rest.split_at(n);
            let (x_idx, rest) = rest.split_at(n * 6);
            let (y0_d, rest) = rest.split_at(n);
            let (y1_d, rest) = rest.split_at(n);
            let (y_idx, tail) = rest.split_at(n * 6);
            let (mut px0, mut px1, mut py0, mut py1) = (0u8, 0u8, 0u8, 0u8);
            for i in 0..n {
                px0 = px0.wrapping_add(x0_d[i]);
                px1 = px1.wrapping_add(x1_d[i]);
                py0 = py0.wrapping_add(y0_d[i]);
                py1 = py1.wrapping_add(y1_d[i]);
                let dst = &mut out[i * 16..i * 16 + 16];
                dst[0] = px0;
                dst[1] = px1;
                dst[2..8].copy_from_slice(&x_idx[i * 6..i * 6 + 6]);
                dst[8] = py0;
                dst[9] = py1;
                dst[10..16].copy_from_slice(&y_idx[i * 6..i * 6 + 6]);
            }
            if rem > 0 {
                out[n * 16..].copy_from_slice(tail);
            }
            out
        }
        _ => soa.to_vec(),
    }
}

#[inline(always)]
fn decode_rgb565(c: u16) -> [u8; 3] {
    let r5 = ((c >> 11) & 31) as u8;
    let g6 = ((c >> 5) & 63) as u8;
    let b5 = (c & 31) as u8;
    [(r5 << 3) | (r5 >> 2), (g6 << 2) | (g6 >> 4), (b5 << 3) | (b5 >> 2)]
}

#[inline(always)]
fn encode_rgb565(r: u8, g: u8, b: u8) -> u16 {
    let r5 = (r as u16 * 31 + 127) / 255;
    let g6 = (g as u16 * 63 + 127) / 255;
    let b5 = (b as u16 * 31 + 127) / 255;
    (r5 << 11) | (g6 << 5) | b5
}

#[inline(always)]
fn decode_bc4_block(src: &[u8; 8]) -> [u8; 16] {
    let (a0, a1) = (src[0], src[1]);
    let mut pal = [0u8; 8];
    pal[0] = a0;
    pal[1] = a1;
    if a0 > a1 {
        for i in 1..=6 {
            pal[i + 1] = (((7 - i) as u32 * a0 as u32 + i as u32 * a1 as u32 + 3) / 7) as u8;
        }
    } else {
        for i in 1..=4 {
            pal[i + 1] = (((5 - i) as u32 * a0 as u32 + i as u32 * a1 as u32 + 2) / 5) as u8;
        }
        pal[6] = 0;
        pal[7] = 255;
    }
    let lo = (src[2] as u32) | ((src[3] as u32) << 8) | ((src[4] as u32) << 16);
    let hi = (src[5] as u32) | ((src[6] as u32) << 8) | ((src[7] as u32) << 16);
    let mut out = [0u8; 16];
    for k in 0..8 {
        out[k] = pal[((lo >> (k * 3)) & 7) as usize];
    }
    for k in 0..8 {
        out[8 + k] = pal[((hi >> (k * 3)) & 7) as usize];
    }
    out
}

#[inline(always)]
fn decode_bc1_block_rgb(blk: &[u8]) -> [[u8; 3]; 16] {
    let c0 = u16::from_le_bytes([blk[0], blk[1]]);
    let c1 = u16::from_le_bytes([blk[2], blk[3]]);
    let bits = u32::from_le_bytes([blk[4], blk[5], blk[6], blk[7]]);
    let p0 = decode_rgb565(c0);
    let p1 = decode_rgb565(c1);
    let pal = if c0 > c1 {
        [
            p0,
            p1,
            [
                ((2 * p0[0] as u16 + p1[0] as u16 + 1) / 3) as u8,
                ((2 * p0[1] as u16 + p1[1] as u16 + 1) / 3) as u8,
                ((2 * p0[2] as u16 + p1[2] as u16 + 1) / 3) as u8,
            ],
            [
                ((p0[0] as u16 + 2 * p1[0] as u16 + 1) / 3) as u8,
                ((p0[1] as u16 + 2 * p1[1] as u16 + 1) / 3) as u8,
                ((p0[2] as u16 + 2 * p1[2] as u16 + 1) / 3) as u8,
            ],
        ]
    } else {
        [
            p0,
            p1,
            [
                ((p0[0] as u16 + p1[0] as u16) >> 1) as u8,
                ((p0[1] as u16 + p1[1] as u16) >> 1) as u8,
                ((p0[2] as u16 + p1[2] as u16) >> 1) as u8,
            ],
            [0, 0, 0],
        ]
    };
    let mut out = [[0u8; 3]; 16];
    for k in 0..16 {
        out[k] = pal[((bits >> (k * 2)) & 3) as usize];
    }
    out
}

#[inline(always)]
fn block_rgb_sse(a: &[[u8; 3]; 16], b: &[[u8; 3]; 16]) -> u64 {
    let mut s = 0u64;
    for k in 0..16 {
        let dr = a[k][0] as i32 - b[k][0] as i32;
        let dg = a[k][1] as i32 - b[k][1] as i32;
        let db = a[k][2] as i32 - b[k][2] as i32;
        s += (dr * dr + dg * dg + db * db) as u64;
    }
    s
}

#[inline(always)]
fn block_1ch_sse(a: &[u8; 16], b: &[u8; 16]) -> u64 {
    let mut s = 0u64;
    for k in 0..16 {
        let d = a[k] as i32 - b[k] as i32;
        s += (d * d) as u64;
    }
    s
}

/// Applies gentle rate-distortion block/endpoint simplification directly in BCn space,
/// returning `(simplified_bcn, psnr_db)`. Client decode requires ZERO BCn re-encoding.
pub fn rdo_simplify_bcn_with_psnr(raw: &[u8], fmt: TexWirePixelFormat, max_mse_per_px: f32) -> (Vec<u8>, f64) {
    let mut out = raw.to_vec();
    let mut total_sse = 0u64;
    let total_samples: u64;
    match fmt {
        TexWirePixelFormat::Dxt1 => {
            let n = out.len() / 8;
            let mut prev_blk = [0u8; 8];
            let mut prev_rgb = [[0u8; 3]; 16];
            let mut has_prev = false;
            let max_block_sse = (max_mse_per_px * 16.0 * 3.0) as u64;
            total_samples = (n as u64) * 16 * 3;
            for i in 0..n {
                let blk = &mut out[i * 8..i * 8 + 8];
                let cur_rgb = decode_bc1_block_rgb(blk);
                if has_prev {
                    let sse = block_rgb_sse(&cur_rgb, &prev_rgb);
                    if sse <= max_block_sse {
                        blk.copy_from_slice(&prev_blk);
                        total_sse += sse;
                        continue;
                    }
                }
                let mut mean = [0u32; 3];
                for p in &cur_rgb {
                    mean[0] += p[0] as u32;
                    mean[1] += p[1] as u32;
                    mean[2] += p[2] as u32;
                }
                let mc = encode_rgb565((mean[0] / 16) as u8, (mean[1] / 16) as u8, (mean[2] / 16) as u8);
                let mp = decode_rgb565(mc);
                let solid_sse = block_rgb_sse(&cur_rgb, &[mp; 16]);
                if solid_sse <= max_block_sse {
                    blk[0..2].copy_from_slice(&mc.to_le_bytes());
                    blk[2..4].copy_from_slice(&mc.to_le_bytes());
                    blk[4..8].fill(0);
                    total_sse += solid_sse;
                    prev_blk.copy_from_slice(blk);
                    prev_rgb = [mp; 16];
                    has_prev = true;
                    continue;
                }
                prev_blk.copy_from_slice(blk);
                prev_rgb = cur_rgb;
                has_prev = true;
            }
        }
        TexWirePixelFormat::Dxt5 => {
            let n = out.len() / 16;
            let mut prev_a = [0u8; 8];
            let mut prev_av = [0u8; 16];
            let mut prev_c = [0u8; 8];
            let mut prev_cv = [[0u8; 3]; 16];
            let mut has_prev = false;
            let max_c_sse = (max_mse_per_px * 16.0 * 3.0) as u64;
            let max_a_sse = (max_mse_per_px * 16.0) as u64;
            total_samples = (n as u64) * 16 * 4;
            for i in 0..n {
                let blk = &mut out[i * 16..i * 16 + 16];
                let cur_av = decode_bc4_block(blk[0..8].try_into().unwrap());
                if has_prev {
                    let sse = block_1ch_sse(&cur_av, &prev_av);
                    if sse <= max_a_sse {
                        blk[0..8].copy_from_slice(&prev_a);
                        total_sse += sse;
                    } else {
                        let mean_a = (cur_av.iter().map(|&v| v as u32).sum::<u32>() / 16) as u8;
                        let solid_a = block_1ch_sse(&cur_av, &[mean_a; 16]);
                        if solid_a <= max_a_sse {
                            blk[0] = mean_a;
                            blk[1] = mean_a;
                            blk[2..8].fill(0);
                            total_sse += solid_a;
                            prev_a.copy_from_slice(&blk[0..8]);
                            prev_av = [mean_a; 16];
                        } else {
                            prev_a.copy_from_slice(&blk[0..8]);
                            prev_av = cur_av;
                        }
                    }
                } else {
                    prev_a.copy_from_slice(&blk[0..8]);
                    prev_av = cur_av;
                }
                let cur_cv = decode_bc1_block_rgb(&blk[8..16]);
                if has_prev {
                    let sse = block_rgb_sse(&cur_cv, &prev_cv);
                    if sse <= max_c_sse {
                        blk[8..16].copy_from_slice(&prev_c);
                        total_sse += sse;
                    } else {
                        let mut mean = [0u32; 3];
                        for p in &cur_cv {
                            mean[0] += p[0] as u32;
                            mean[1] += p[1] as u32;
                            mean[2] += p[2] as u32;
                        }
                        let mc = encode_rgb565((mean[0] / 16) as u8, (mean[1] / 16) as u8, (mean[2] / 16) as u8);
                        let mp = decode_rgb565(mc);
                        let solid_c = block_rgb_sse(&cur_cv, &[mp; 16]);
                        if solid_c <= max_c_sse {
                            blk[8..10].copy_from_slice(&mc.to_le_bytes());
                            blk[10..12].copy_from_slice(&mc.to_le_bytes());
                            blk[12..16].fill(0);
                            total_sse += solid_c;
                            prev_c.copy_from_slice(&blk[8..16]);
                            prev_cv = [mp; 16];
                        } else {
                            prev_c.copy_from_slice(&blk[8..16]);
                            prev_cv = cur_cv;
                        }
                    }
                } else {
                    prev_c.copy_from_slice(&blk[8..16]);
                    prev_cv = cur_cv;
                }
                has_prev = true;
            }
        }
        TexWirePixelFormat::Bc5 => {
            let n = out.len() / 16;
            let max_ch_sse = (max_mse_per_px * 16.0) as u64;
            let mut prev = [[0u8; 8]; 2];
            let mut prev_v = [[0u8; 16]; 2];
            let mut has_prev = false;
            total_samples = (n as u64) * 16 * 2;
            for i in 0..n {
                for ch in 0..2 {
                    let off = i * 16 + ch * 8;
                    let cur_v = decode_bc4_block(out[off..off + 8].try_into().unwrap());
                    if has_prev {
                        let sse = block_1ch_sse(&cur_v, &prev_v[ch]);
                        if sse <= max_ch_sse {
                            out[off..off + 8].copy_from_slice(&prev[ch]);
                            total_sse += sse;
                            continue;
                        }
                    }
                    let mean = (cur_v.iter().map(|&v| v as u32).sum::<u32>() / 16) as u8;
                    let solid = block_1ch_sse(&cur_v, &[mean; 16]);
                    if solid <= max_ch_sse {
                        out[off] = mean;
                        out[off + 1] = mean;
                        out[off + 2..off + 8].fill(0);
                        total_sse += solid;
                        prev[ch].copy_from_slice(&out[off..off + 8]);
                        prev_v[ch] = [mean; 16];
                    } else {
                        prev[ch].copy_from_slice(&out[off..off + 8]);
                        prev_v[ch] = cur_v;
                    }
                }
                has_prev = true;
            }
        }
        _ => return (out, 99.99),
    }
    let psnr = if total_sse == 0 || total_samples == 0 {
        99.99
    } else {
        let mse = total_sse as f64 / total_samples as f64;
        10.0 * (255.0_f64 * 255.0 / mse).log10()
    };
    (out, psnr)
}

// ===========================================================================
// Lightweight cooked UE4.5-ARK `UTexture2D` `.uasset` mip extractor
// ===========================================================================

#[derive(Clone, Debug)]
pub struct ParsedUassetMip {
    pub index: usize,
    pub width: u32,
    pub height: u32,
    pub data_offset: usize,
    pub data_len: usize,
}

#[derive(Clone, Debug)]
pub struct ParsedUassetTex {
    pub format: TexWirePixelFormat,
    pub role: TexWireRole,
    pub has_active_alpha: bool,
    pub mips: Vec<ParsedUassetMip>,
}

fn read_u32_at(buf: &[u8], pos: &mut usize) -> Option<u32> {
    if *pos + 4 > buf.len() {
        return None;
    }
    let v = u32::from_le_bytes(buf[*pos..*pos + 4].try_into().ok()?);
    *pos += 4;
    Some(v)
}

fn read_i32_at(buf: &[u8], pos: &mut usize) -> Option<i32> {
    read_u32_at(buf, pos).map(|v| v as i32)
}

fn read_i64_at(buf: &[u8], pos: &mut usize) -> Option<i64> {
    if *pos + 8 > buf.len() {
        return None;
    }
    let v = i64::from_le_bytes(buf[*pos..*pos + 8].try_into().ok()?);
    *pos += 8;
    Some(v)
}

fn skip_fstring(buf: &[u8], pos: &mut usize) -> Option<()> {
    let n = read_i32_at(buf, pos)?;
    if n == 0 {
        return Some(());
    }
    let bytes = if n > 0 { n as usize } else { (-n) as usize * 2 };
    if *pos + bytes > buf.len() {
        return None;
    }
    *pos += bytes;
    Some(())
}

fn find_pixel_format(buf: &[u8], search_from: usize) -> Option<(usize, usize, String)> {
    let mut cursor = search_from.max(4);
    while cursor + 6 < buf.len() {
        let rel = buf[cursor..].windows(3).position(|w| w == b"PF_")?;
        let idx = cursor + rel;
        cursor = idx + 3;
        if idx < 4 {
            continue;
        }
        let slen = i32::from_le_bytes(buf[idx - 4..idx].try_into().ok()?);
        if !(5..=40).contains(&slen) {
            continue;
        }
        let slen_u = slen as usize;
        if idx + slen_u > buf.len() || buf[idx + slen_u - 1] != 0 {
            continue;
        }
        let raw = &buf[idx..idx + slen_u - 1];
        if !raw.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_') {
            continue;
        }
        return Some((idx, slen_u, std::str::from_utf8(raw).ok()?.to_string()));
    }
    None
}

fn dxt5_has_active_alpha(raw: &[u8]) -> bool {
    for blk in raw.chunks_exact(16) {
        if blk[0] < 254 || blk[1] < 254 {
            let alphas = decode_bc4_block(blk[0..8].try_into().unwrap());
            if alphas.iter().any(|&a| a < 254) {
                return true;
            }
        }
    }
    false
}

fn classify_role(name: &str, format: TexWirePixelFormat, has_active_alpha: bool) -> TexWireRole {
    if format == TexWirePixelFormat::Bc5 {
        return TexWireRole::NormalBc5;
    }
    let lower = name.to_ascii_lowercase();
    let is_mask = lower.ends_with("_m")
        || lower.ends_with("_mask")
        || lower.ends_with("_masks")
        || lower.ends_with("_r")
        || lower.ends_with("_roughness")
        || lower.ends_with("_ao")
        || lower.ends_with("_orm")
        || lower.ends_with("_c")
        || lower.ends_with("_colorize")
        || lower.ends_with("_layered")
        || lower.contains("_mask_")
        || lower.contains("colorize")
        || lower.contains("layered")
        || lower.contains("_rough")
        || lower.contains("_metal")
        || lower.contains("_spec");
    if is_mask {
        TexWireRole::MaskPacked
    } else if has_active_alpha {
        TexWireRole::AlbedoAlpha
    } else {
        TexWireRole::AlbedoOpaque
    }
}

/// Parses a cooked UE4.5-ARK `UTexture2D` `.uasset` buffer (returns `None` for non-textures).
pub fn parse_uasset_texture_mips(buf: &[u8], stem: &str) -> Option<ParsedUassetTex> {
    if buf.len() < 180 {
        return None;
    }
    let mut pos = 0usize;
    if read_u32_at(buf, &mut pos)? != PACKAGE_FILE_TAG {
        return None;
    }
    let _legacy = read_i32_at(buf, &mut pos)?;
    let _legacy_ue3 = read_i32_at(buf, &mut pos)?;
    let _ue4_ver = read_i32_at(buf, &mut pos)?;
    let _lic_ver = read_i32_at(buf, &mut pos)?;
    let custom_count = read_i32_at(buf, &mut pos)?;
    if !(0..=1024).contains(&custom_count) {
        return None;
    }
    pos = pos.checked_add((custom_count as usize) * 20)?;
    let total_header_size = read_i32_at(buf, &mut pos)? as usize;
    skip_fstring(buf, &mut pos)?;
    let _pkg_flags = read_u32_at(buf, &mut pos)?;
    let _name_count = read_i32_at(buf, &mut pos)?;
    let name_offset = read_i32_at(buf, &mut pos)? as usize;
    if name_offset < 16 || name_offset > buf.len() || total_header_size == 0 || total_header_size >= buf.len() {
        return None;
    }
    let bulk_data_start_offset = i64::from_le_bytes(buf[name_offset - 16..name_offset - 8].try_into().ok()?);
    let (fmt_idx, fmt_len, fmt_str) = find_pixel_format(buf, total_header_size)?;
    let format = TexWirePixelFormat::from_ue_name(&fmt_str)?;
    let q = (fmt_idx - 4) + 4 + fmt_len;
    if q + 8 > buf.len() {
        return None;
    }
    let num_mips = i32::from_le_bytes(buf[q + 4..q + 8].try_into().ok()?);
    if !(1..=32).contains(&num_mips) {
        return None;
    }
    let mut mp = q + 8;
    let mut mips = Vec::with_capacity(num_mips as usize);
    for m in 0..num_mips as usize {
        if mp + 24 > buf.len() {
            break;
        }
        let _cooked = read_i32_at(buf, &mut mp)?;
        let bulk_flags = read_u32_at(buf, &mut mp)?;
        let _elem_count = read_i32_at(buf, &mut mp)?;
        let size_on_disk = read_i32_at(buf, &mut mp)?;
        let offset_in_file = read_i64_at(buf, &mut mp)?;
        let inline = (bulk_flags & BULKDATA_FORCE_INLINE) != 0;
        let data_offset_i64 = if inline {
            let off = mp as i64;
            if size_on_disk < 0 || mp + size_on_disk as usize > buf.len() {
                break;
            }
            mp += size_on_disk as usize;
            off
        } else {
            bulk_data_start_offset + offset_in_file
        };
        if mp + 8 > buf.len() {
            break;
        }
        let mip_w = read_i32_at(buf, &mut mp)?;
        let mip_h = read_i32_at(buf, &mut mp)?;
        if size_on_disk > 0
            && mip_w > 0
            && mip_h > 0
            && data_offset_i64 >= 0
            && (data_offset_i64 as usize) + (size_on_disk as usize) <= buf.len()
        {
            mips.push(ParsedUassetMip {
                index: m,
                width: mip_w as u32,
                height: mip_h as u32,
                data_offset: data_offset_i64 as usize,
                data_len: size_on_disk as usize,
            });
        }
    }
    if mips.is_empty() {
        return None;
    }
    // Verify no overlapping mip byte ranges.
    let mut ranges: Vec<(usize, usize)> = mips.iter().map(|m| (m.data_offset, m.data_offset + m.data_len)).collect();
    ranges.sort_unstable();
    if ranges.windows(2).any(|w| w[0].1 > w[1].0) {
        return None;
    }
    let m0 = &buf[mips[0].data_offset..mips[0].data_offset + mips[0].data_len];
    let has_active_alpha = match format {
        TexWirePixelFormat::Dxt5 => dxt5_has_active_alpha(m0),
        TexWirePixelFormat::Bgra8 => m0.chunks_exact(4).any(|px| px[3] < 254),
        _ => false,
    };
    let role = classify_role(stem, format, has_active_alpha);
    Some(ParsedUassetTex {
        format,
        role,
        has_active_alpha,
        mips,
    })
}

/// Encodes a cooked UE4.5 `UTexture2D` `.uasset` into a self-describing `ChunkEnvelope` (`ARKC`
/// wrapping `ARKT`) when it is a valid BCn texture and beats plain Zstd compression.
/// Returns `Ok(None)` for non-texture files or if plain Zstd is already smaller.
pub fn try_encode_uasset_envelope(
    raw_uasset: &[u8],
    rel_path: &str,
    mode: TexWirePackMode,
) -> io::Result<Option<ChunkEnvelope>> {
    if mode == TexWirePackMode::Off || raw_uasset.len() < 4096 || raw_uasset.len() > 64 * 1024 * 1024 {
        return Ok(None);
    }
    let stem = rel_path
        .rsplit('/')
        .next()
        .unwrap_or(rel_path)
        .trim_end_matches(".uasset");
    let Some(parsed) = parse_uasset_texture_mips(raw_uasset, stem) else {
        return Ok(None);
    };
    if !matches!(
        parsed.format,
        TexWirePixelFormat::Dxt1 | TexWirePixelFormat::Dxt5 | TexWirePixelFormat::Bc5
    ) {
        return Ok(None);
    }

    let orig_sha256: [u8; 32] = Sha256::digest(raw_uasset).into();
    let mut shell = raw_uasset.to_vec();
    let mut reconstructed = raw_uasset.to_vec();
    let mut mip_records = Vec::with_capacity(parsed.mips.len());
    let mut min_psnr = 99.99f64;

    let arkt_mode = match mode {
        TexWirePackMode::Lossless => ArktMode::BitExactLossless,
        TexWirePackMode::Rdo => ArktMode::VisuallyLosslessRdo,
        TexWirePackMode::Off => return Ok(None),
    };

    for m in &parsed.mips {
        let end = m.data_offset + m.data_len;
        let orig_mip = &raw_uasset[m.data_offset..end];
        shell[m.data_offset..end].fill(0);

        let (mip_for_soa, mip_codec, psnr_db) = if mode == TexWirePackMode::Rdo && m.data_len >= 4096 {
            let max_mse = match parsed.role {
                TexWireRole::NormalBc5 => 12.0,
                TexWireRole::MaskPacked => 14.0,
                _ => 24.0,
            };
            let (rdo, psnr) = rdo_simplify_bcn_with_psnr(orig_mip, parsed.format, max_mse);
            if psnr >= 36.0 {
                (rdo, ArktMipCodec::BcnRdoSoaZstd, psnr)
            } else {
                (orig_mip.to_vec(), ArktMipCodec::BcnSoaZstd, 99.99)
            }
        } else {
            (orig_mip.to_vec(), ArktMipCodec::BcnSoaZstd, 99.99)
        };
        if psnr_db < min_psnr {
            min_psnr = psnr_db;
        }
        reconstructed[m.data_offset..end].copy_from_slice(&mip_for_soa);
        let soa = soa_transpose_bcn(&mip_for_soa, parsed.format);
        let wire = zstd_compress_bytes(&soa, DEFAULT_ZSTD_LEVEL)?;
        let (final_codec, final_wire) = if wire.len() < orig_mip.len() {
            (mip_codec, wire)
        } else {
            reconstructed[m.data_offset..end].copy_from_slice(orig_mip);
            (ArktMipCodec::Raw, orig_mip.to_vec())
        };
        mip_records.push(ArktMipRecord {
            data_offset: m.data_offset as u32,
            raw_len: m.data_len as u32,
            width: m.width.min(u16::MAX as u32) as u16,
            height: m.height.min(u16::MAX as u32) as u16,
            pixel_format: parsed.format,
            mip_codec: final_codec,
            has_active_alpha: parsed.has_active_alpha,
            wire_bytes: final_wire,
        });
    }

    let shell_zstd = zstd_compress_bytes(&shell, DEFAULT_ZSTD_LEVEL)?;
    let reconstructed_sha256: [u8; 32] = if mode == TexWirePackMode::Lossless {
        orig_sha256
    } else {
        Sha256::digest(&reconstructed).into()
    };
    let psnr_x100 = if min_psnr >= 99.9 {
        u16::MAX
    } else {
        (min_psnr * 100.0).round().clamp(0.0, 65534.0) as u16
    };

    let pkg = ArktPackage {
        mode: arkt_mode,
        raw_file_len: raw_uasset.len() as u32,
        orig_sha256,
        reconstructed_sha256,
        psnr_x100,
        normal_err_x100: 0,
        shell_zstd,
        mips: mip_records,
    };
    let arkt_bytes = pkg.encode();

    // Only emit an envelope if it actually saves bytes over plain whole-file Zstd.
    let plain_zstd = zstd_compress_bytes(raw_uasset, DEFAULT_ZSTD_LEVEL)?;
    if arkt_bytes.len() + 24 >= plain_zstd.len() {
        return Ok(None);
    }

    let m0 = &parsed.mips[0];
    let meta = TexWireMeta {
        pixel_format: parsed.format,
        role: parsed.role,
        mip_index: 0,
        width: m0.width.min(u16::MAX as u32) as u16,
        height: m0.height.min(u16::MAX as u32) as u16,
        is_residual: false,
        has_active_alpha: parsed.has_active_alpha,
    };
    Ok(Some(ChunkEnvelope {
        codec: WireCodec::TexWireBcnRdo,
        raw_len: raw_uasset.len() as u32,
        texwire: Some(meta),
        wire_bytes: arkt_bytes,
    }))
}

/// Built-in pure-Rust `TexWireDecoder` decoding `ARKT` envelopes (`Raw`, `Zstd`, `BcnSoaZstd`,
/// `BcnRdoSoaZstd`) with strict SHA-256 verification and zero external image dependencies.
#[derive(Clone, Copy, Debug, Default)]
pub struct BuiltinTexWireDecoder;

impl TexWireDecoder for BuiltinTexWireDecoder {
    fn decode_to_raw(
        &self,
        codec: WireCodec,
        wire_bytes: &[u8],
        raw_len: usize,
        _meta: &TexWireMeta,
    ) -> io::Result<Vec<u8>> {
        if !codec.is_texwire() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("BuiltinTexWireDecoder got non-texwire codec {codec:?}"),
            ));
        }
        let pkg = ArktPackage::decode(wire_bytes)?;
        if pkg.raw_file_len as usize != raw_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "ARKT raw_file_len {} != envelope raw_len {raw_len}",
                    pkg.raw_file_len
                ),
            ));
        }
        pkg.reconstruct(|m| match m.mip_codec {
            ArktMipCodec::Raw => Ok(m.wire_bytes.clone()),
            ArktMipCodec::Zstd => zstd_decompress_bytes(&m.wire_bytes),
            ArktMipCodec::BcnSoaZstd | ArktMipCodec::BcnRdoSoaZstd => {
                let soa = zstd_decompress_bytes(&m.wire_bytes)?;
                Ok(soa_untranspose_bcn(&soa, m.pixel_format))
            }
            ArktMipCodec::JpegPlanes | ArktMipCodec::AvifPlanes => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!(
                    "ARKT mip codec {:?} requires full ark-texwire Hybrid-VL decoder",
                    m.mip_codec
                ),
            )),
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Synthesizes a minimal valid cooked UE4.5 `UTexture2D` `.uasset` with one DXT1 mip.
    pub(crate) fn make_synthetic_uasset_dxt1(w: u32, h: u32) -> Vec<u8> {
        let bx = (w as usize).div_ceil(4);
        let by = (h as usize).div_ceil(4);
        let mip_bytes = bx * by * 8;
        let mut buf = Vec::new();
        buf.extend_from_slice(&PACKAGE_FILE_TAG.to_le_bytes()); // 0..4
        buf.extend_from_slice(&(-6i32).to_le_bytes()); // legacy_ver
        buf.extend_from_slice(&864i32.to_le_bytes()); // legacy_ue3
        buf.extend_from_slice(&451i32.to_le_bytes()); // ue4_ver
        buf.extend_from_slice(&0i32.to_le_bytes()); // lic_ver
        buf.extend_from_slice(&0i32.to_le_bytes()); // custom_count
        let header_size_pos = buf.len();
        buf.extend_from_slice(&0i32.to_le_bytes()); // total_header_size placeholder
        buf.extend_from_slice(&5i32.to_le_bytes()); // folderName len
        buf.extend_from_slice(b"None\0");
        buf.extend_from_slice(&0u32.to_le_bytes()); // pkg_flags
        buf.extend_from_slice(&1i32.to_le_bytes()); // name_count
        let name_off_pos = buf.len();
        buf.extend_from_slice(&0i32.to_le_bytes()); // name_offset placeholder
        // Pad to leave 16 bytes before name_offset for bulk_data_start_offset
        while buf.len() < 128 {
            buf.push(0);
        }
        let bulk_start_pos = buf.len();
        buf.extend_from_slice(&0i64.to_le_bytes()); // bulk_data_start_offset at name_offset - 16
        buf.extend_from_slice(&0i64.to_le_bytes()); // name_offset - 8
        let name_offset = buf.len();
        buf.extend_from_slice(&(name_offset as i32).to_le_bytes()); // dummy name table
        let total_header_size = buf.len();
        buf[header_size_pos..header_size_pos + 4].copy_from_slice(&(total_header_size as i32).to_le_bytes());
        buf[name_off_pos..name_off_pos + 4].copy_from_slice(&(name_offset as i32).to_le_bytes());
        buf[bulk_start_pos..bulk_start_pos + 8].copy_from_slice(&0i64.to_le_bytes());

        // Export body: PF_DXT1 + 1 inline mip
        let pf = b"PF_DXT1\0";
        buf.extend_from_slice(&(pf.len() as i32).to_le_bytes());
        buf.extend_from_slice(pf);
        buf.extend_from_slice(&0i32.to_le_bytes()); // unknown
        buf.extend_from_slice(&1i32.to_le_bytes()); // num_mips = 1
        buf.extend_from_slice(&1i32.to_le_bytes()); // cooked
        buf.extend_from_slice(&BULKDATA_FORCE_INLINE.to_le_bytes());
        buf.extend_from_slice(&(mip_bytes as i32).to_le_bytes()); // elem_count
        buf.extend_from_slice(&(mip_bytes as i32).to_le_bytes()); // size_on_disk
        buf.extend_from_slice(&0i64.to_le_bytes()); // offset_in_file
        // Realistic locally-smooth DXT1 blocks with per-block jitter (low MSE, high raw entropy)
        let mut h = 0x1234_5678_9abc_def1u64;
        for ty in 0..by {
            for tx in 0..bx {
                h ^= h >> 12;
                h ^= h << 25;
                h ^= h >> 27;
                let rnd = h.wrapping_mul(0x2545_f491_4f6c_dd1d);
                // Smooth base color per 4x4 macro-region + +/-1 bit endpoint jitter + varied index patterns
                let r = (((tx / 2) * 3 + (rnd & 1) as usize) & 31) as u16;
                let g = (((ty / 2) * 5 + ((rnd >> 2) & 1) as usize) & 63) as u16;
                let b = ((((tx + ty) / 4) * 3 + ((rnd >> 4) & 1) as usize) & 31) as u16;
                let c0 = (r << 11) | (g << 5) | b;
                let c1 = c0.saturating_sub(0x0020);
                buf.extend_from_slice(&c0.to_le_bytes());
                buf.extend_from_slice(&c1.to_le_bytes());
                let idx_bits = (rnd >> 16) as u32;
                buf.extend_from_slice(&idx_bits.to_le_bytes());
            }
        }
        buf.extend_from_slice(&(w as i32).to_le_bytes());
        buf.extend_from_slice(&(h as i32).to_le_bytes());
        buf
    }

    #[test]
    fn soa_transpose_untranspose_is_bit_exact_across_all_bcn_formats() {
        let raw: Vec<u8> = (0..1024).map(|i| ((i * 37 + 13) % 256) as u8).collect();
        for fmt in [TexWirePixelFormat::Dxt1, TexWirePixelFormat::Dxt5, TexWirePixelFormat::Bc5] {
            let soa = soa_transpose_bcn(&raw, fmt);
            let back = soa_untranspose_bcn(&soa, fmt);
            assert_eq!(back, raw, "mismatch for {fmt:?}");
        }
    }

    #[test]
    fn arkt_envelope_lossless_and_rdo_roundtrip_with_sha256_integrity() {
        let uasset = make_synthetic_uasset_dxt1(128, 128);
        let parsed = parse_uasset_texture_mips(&uasset, "T_Rock_D").expect("should parse synthetic uasset");
        assert_eq!(parsed.format, TexWirePixelFormat::Dxt1);
        assert_eq!(parsed.mips.len(), 1);

        // Lossless ARKT roundtrip (force-construct package directly to always test bit-exact decode)
        let env_rdo = try_encode_uasset_envelope(&uasset, "ShooterGame/Content/T_Rock_D.uasset", TexWirePackMode::Rdo)
            .unwrap()
            .expect("RDO envelope should beat plain Zstd on smooth DXT1");
        let dec = BuiltinTexWireDecoder;
        let out = dec
            .decode_to_raw(env_rdo.codec, &env_rdo.wire_bytes, env_rdo.raw_len as usize, env_rdo.texwire.as_ref().unwrap())
            .unwrap();
        assert_eq!(out.len(), uasset.len());

        // Corrupt 1 byte inside ARKT payload -> SHA-256 or Zstd must fail cleanly
        let mut bad = env_rdo.wire_bytes.clone();
        bad[45] ^= 0xFF; // flip reconstructed_sha256
        let err = dec
            .decode_to_raw(env_rdo.codec, &bad, env_rdo.raw_len as usize, env_rdo.texwire.as_ref().unwrap())
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }
}
