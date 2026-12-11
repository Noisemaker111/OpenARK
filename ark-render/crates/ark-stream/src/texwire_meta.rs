//! Wire-codec tags, `ark-texwire` (`>40x` texture codec) envelope metadata, self-describing
//! `ChunkEnvelope` framing, and the pluggable `TexWireDecoder` hook for `ark-stream`.
//!
//! Keeps 100% wire backward compatibility with `Raw`/`Zstd`/`Lz4` blocks (zero extra bytes on
//! non-texture blocks) while allowing future Cloudflare R2 and TCP origins to serve AV1 /
//! Per-Role Hybrid-VL / BCn-RDO / Mip-0 residual texture chunks without changing the protocol.

use std::io;

use serde::{Deserialize, Serialize};

use crate::chunker::{compress_chunk, decompress_chunk, DEFAULT_ZSTD_LEVEL};

pub const CHUNK_ENVELOPE_MAGIC: [u8; 4] = *b"ARKC";
pub const CHUNK_ENVELOPE_VERSION: u8 = 1;
const ENVELOPE_FLAG_HAS_TEXWIRE: u8 = 1 << 0;

/// Wire compression / transcoding codec tag sent per block or chunk envelope (1 byte).
/// - `0`  = Raw passthrough (incompressible audio/encrypted blocks)
/// - `1`  = Zstd (RFC 8878, best wire ratio for pre-packed CDN/R2 origin)
/// - `2`  = LZ4 block (1,500+ MB/s live compress, 4,000+ MB/s decompress for live origin serving)
/// - `16` = `ark-texwire` AV1-still intra (`avif-ravif-q82` / `avif-aom`)
/// - `17` = `ark-texwire` Per-Role Visually-Lossless Hybrid (`~40 dB`, `0.98 bpp`)
/// - `18` = `ark-texwire` BCn-native RDO + Zstd (zero GPU re-encode)
/// - `19` = `ark-texwire` Progressive Mip-0 residual predicted from `BilinearUp(Mip 1)`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum WireCodec {
    Raw = 0,
    Zstd = 1,
    Lz4 = 2,
    TexWireAv1 = 16,
    TexWireHybridVl = 17,
    TexWireBcnRdo = 18,
    TexWireMipResidual = 19,
}

impl WireCodec {
    pub fn from_byte(b: u8) -> io::Result<Self> {
        match b {
            0 => Ok(Self::Raw),
            1 => Ok(Self::Zstd),
            2 => Ok(Self::Lz4),
            16 => Ok(Self::TexWireAv1),
            17 => Ok(Self::TexWireHybridVl),
            18 => Ok(Self::TexWireBcnRdo),
            19 => Ok(Self::TexWireMipResidual),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unknown wire codec {other}"),
            )),
        }
    }

    #[inline]
    pub const fn is_texwire(self) -> bool {
        matches!(
            self,
            Self::TexWireAv1
                | Self::TexWireHybridVl
                | Self::TexWireBcnRdo
                | Self::TexWireMipResidual
        )
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Raw => "raw",
            Self::Zstd => "zstd",
            Self::Lz4 => "lz4",
            Self::TexWireAv1 => "texwire-av1",
            Self::TexWireHybridVl => "texwire-hybrid-vl",
            Self::TexWireBcnRdo => "texwire-bcn-rdo",
            Self::TexWireMipResidual => "texwire-mip-residual",
        }
    }

    pub fn from_str_tag(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "raw" => Some(Self::Raw),
            "zstd" => Some(Self::Zstd),
            "lz4" => Some(Self::Lz4),
            "texwire-av1" | "av1" | "avif" => Some(Self::TexWireAv1),
            "texwire-hybrid-vl" | "hybrid-vl" => Some(Self::TexWireHybridVl),
            "texwire-bcn-rdo" | "bcn-rdo" => Some(Self::TexWireBcnRdo),
            "texwire-mip-residual" | "mip-residual" => Some(Self::TexWireMipResidual),
            _ => None,
        }
    }
}

/// GPU pixel format mirrored 1:1 from `ark-texwire::uasset::PixelFormat`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum TexWirePixelFormat {
    Dxt1 = 0,
    Dxt5 = 1,
    Bc5 = 2,
    Bgra8 = 3,
    G8 = 4,
}

impl TexWirePixelFormat {
    pub fn from_byte(b: u8) -> io::Result<Self> {
        match b {
            0 => Ok(Self::Dxt1),
            1 => Ok(Self::Dxt5),
            2 => Ok(Self::Bc5),
            3 => Ok(Self::Bgra8),
            4 => Ok(Self::G8),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unknown texwire pixel format {other}"),
            )),
        }
    }

    pub const fn ue_name(self) -> &'static str {
        match self {
            Self::Dxt1 => "PF_DXT1",
            Self::Dxt5 => "PF_DXT5",
            Self::Bc5 => "PF_BC5",
            Self::Bgra8 => "PF_B8G8R8A8",
            Self::G8 => "PF_G8",
        }
    }

    pub fn from_ue_name(s: &str) -> Option<Self> {
        match s.trim() {
            "PF_DXT1" | "DXT1" | "BC1" => Some(Self::Dxt1),
            "PF_DXT5" | "DXT5" | "BC3" => Some(Self::Dxt5),
            "PF_BC5" | "BC5" => Some(Self::Bc5),
            "PF_B8G8R8A8" | "BGRA8" => Some(Self::Bgra8),
            "PF_G8" | "G8" => Some(Self::G8),
            _ => None,
        }
    }
}

/// Semantic ARK texture role mirrored 1:1 from `ark-texwire::uasset::TextureRole`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum TexWireRole {
    AlbedoOpaque = 0,
    AlbedoAlpha = 1,
    NormalBc5 = 2,
    MaskPacked = 3,
}

impl TexWireRole {
    pub fn from_byte(b: u8) -> io::Result<Self> {
        match b {
            0 => Ok(Self::AlbedoOpaque),
            1 => Ok(Self::AlbedoAlpha),
            2 => Ok(Self::NormalBc5),
            3 => Ok(Self::MaskPacked),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unknown texwire role {other}"),
            )),
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::AlbedoOpaque => "albedo-opaque",
            Self::AlbedoAlpha => "albedo-alpha",
            Self::NormalBc5 => "normal-bc5",
            Self::MaskPacked => "mask-packed",
        }
    }

    pub fn from_label(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "albedo-opaque" => Some(Self::AlbedoOpaque),
            "albedo-alpha" => Some(Self::AlbedoAlpha),
            "normal-bc5" => Some(Self::NormalBc5),
            "mask-packed" => Some(Self::MaskPacked),
            _ => None,
        }
    }
}

/// Compact 8-byte texture wire-codec descriptor attached to `ark-texwire` chunks and manifests.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TexWireMeta {
    pub pixel_format: TexWirePixelFormat,
    pub role: TexWireRole,
    pub mip_index: u8,
    pub width: u16,
    pub height: u16,
    pub is_residual: bool,
    pub has_active_alpha: bool,
}

impl TexWireMeta {
    pub const COMPACT_LEN: usize = 8;

    pub fn encode_compact(&self) -> [u8; Self::COMPACT_LEN] {
        let mut flags = 0u8;
        if self.is_residual {
            flags |= 1 << 0;
        }
        if self.has_active_alpha {
            flags |= 1 << 1;
        }
        let w = self.width.to_le_bytes();
        let h = self.height.to_le_bytes();
        [
            self.pixel_format as u8,
            self.role as u8,
            self.mip_index,
            flags,
            w[0],
            w[1],
            h[0],
            h[1],
        ]
    }

    pub fn decode_compact(b: &[u8; Self::COMPACT_LEN]) -> io::Result<Self> {
        let pixel_format = TexWirePixelFormat::from_byte(b[0])?;
        let role = TexWireRole::from_byte(b[1])?;
        let mip_index = b[2];
        let flags = b[3];
        let width = u16::from_le_bytes([b[4], b[5]]);
        let height = u16::from_le_bytes([b[6], b[7]]);
        Ok(Self {
            pixel_format,
            role,
            mip_index,
            width,
            height,
            is_residual: (flags & (1 << 0)) != 0,
            has_active_alpha: (flags & (1 << 1)) != 0,
        })
    }

    /// Formats metadata for an HTTP response header (`X-Ark-Texwire`).
    pub fn to_header_value(&self) -> String {
        format!(
            "fmt={},role={},mip={},w={},h={},res={},alpha={}",
            self.pixel_format.ue_name(),
            self.role.label(),
            self.mip_index,
            self.width,
            self.height,
            u8::from(self.is_residual),
            u8::from(self.has_active_alpha),
        )
    }

    /// Parses an `X-Ark-Texwire` HTTP header value.
    pub fn from_header_value(s: &str) -> io::Result<Self> {
        let mut fmt = None;
        let mut role = None;
        let mut mip = 0u8;
        let mut w = 0u16;
        let mut h = 0u16;
        let mut res = false;
        let mut alpha = false;
        for part in s.split(',') {
            let Some((k, v)) = part.trim().split_once('=') else {
                continue;
            };
            match k.trim() {
                "fmt" => fmt = TexWirePixelFormat::from_ue_name(v),
                "role" => role = TexWireRole::from_label(v),
                "mip" => mip = v.trim().parse().unwrap_or(0),
                "w" => w = v.trim().parse().unwrap_or(0),
                "h" => h = v.trim().parse().unwrap_or(0),
                "res" => res = v.trim() == "1" || v.trim().eq_ignore_ascii_case("true"),
                "alpha" => alpha = v.trim() == "1" || v.trim().eq_ignore_ascii_case("true"),
                _ => {}
            }
        }
        Ok(Self {
            pixel_format: fmt.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing texwire fmt"))?,
            role: role.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing texwire role"))?,
            mip_index: mip,
            width: w,
            height: h,
            is_residual: res,
            has_active_alpha: alpha,
        })
    }
}

/// Self-describing binary chunk envelope for Cloudflare R2 / static HTTP Range stores and CAS blobs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChunkEnvelope {
    pub codec: WireCodec,
    pub raw_len: u32,
    pub texwire: Option<TexWireMeta>,
    pub wire_bytes: Vec<u8>,
}

impl ChunkEnvelope {
    pub const FIXED_HEADER_LEN: usize = 16;

    pub fn encode(&self) -> Vec<u8> {
        let cap = Self::FIXED_HEADER_LEN
            + usize::from(self.texwire.is_some()) * TexWireMeta::COMPACT_LEN
            + self.wire_bytes.len();
        let mut out = Vec::with_capacity(cap);
        Self::encode_parts_into(&mut out, self.codec, self.raw_len, self.texwire.as_ref(), &self.wire_bytes);
        out
    }

    /// Appends one envelope built from borrowed parts (no payload clone), e.g. for `/v1/blocks` streams.
    pub fn encode_parts_into(
        out: &mut Vec<u8>,
        codec: WireCodec,
        raw_len: u32,
        texwire: Option<&TexWireMeta>,
        wire_bytes: &[u8],
    ) {
        let flags = if texwire.is_some() { ENVELOPE_FLAG_HAS_TEXWIRE } else { 0 };
        out.extend_from_slice(&CHUNK_ENVELOPE_MAGIC);
        out.push(CHUNK_ENVELOPE_VERSION);
        out.push(codec as u8);
        out.push(flags);
        out.push(0); // reserved
        out.extend_from_slice(&raw_len.to_le_bytes());
        out.extend_from_slice(&(wire_bytes.len() as u32).to_le_bytes());
        if let Some(tw) = texwire {
            out.extend_from_slice(&tw.encode_compact());
        }
        out.extend_from_slice(wire_bytes);
    }

    /// Decodes the first envelope of a concatenated envelope stream, returning it plus the bytes it used.
    pub fn decode_prefix(bytes: &[u8]) -> io::Result<(Self, usize)> {
        let env = Self::decode(bytes)?;
        let used = Self::FIXED_HEADER_LEN
            + usize::from(env.texwire.is_some()) * TexWireMeta::COMPACT_LEN
            + env.wire_bytes.len();
        Ok((env, used))
    }

    /// Parses only the header of an envelope (codec, raw_len, texwire, header_len, wire_len)
    /// so origins can index on-disk `.arkc` objects without loading their payloads.
    pub fn decode_header(bytes: &[u8]) -> io::Result<(WireCodec, u32, Option<TexWireMeta>, usize, usize)> {
        if bytes.len() < Self::FIXED_HEADER_LEN || bytes[0..4] != CHUNK_ENVELOPE_MAGIC {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "not a chunk envelope"));
        }
        if bytes[4] != CHUNK_ENVELOPE_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsupported chunk envelope version {}", bytes[4]),
            ));
        }
        let codec = WireCodec::from_byte(bytes[5])?;
        let raw_len = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
        let wire_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        if (bytes[6] & ENVELOPE_FLAG_HAS_TEXWIRE) == 0 {
            return Ok((codec, raw_len, None, Self::FIXED_HEADER_LEN, wire_len));
        }
        let end = Self::FIXED_HEADER_LEN + TexWireMeta::COMPACT_LEN;
        if bytes.len() < end {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated texwire metadata"));
        }
        let raw_meta: [u8; TexWireMeta::COMPACT_LEN] = bytes[Self::FIXED_HEADER_LEN..end].try_into().unwrap();
        Ok((codec, raw_len, Some(TexWireMeta::decode_compact(&raw_meta)?), end, wire_len))
    }

    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        if bytes.len() < Self::FIXED_HEADER_LEN {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "chunk envelope shorter than 16-byte header",
            ));
        }
        if &bytes[0..4] != CHUNK_ENVELOPE_MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid chunk envelope magic",
            ));
        }
        if bytes[4] != CHUNK_ENVELOPE_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsupported chunk envelope version {}", bytes[4]),
            ));
        }
        let codec = WireCodec::from_byte(bytes[5])?;
        let flags = bytes[6];
        let raw_len = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
        let wire_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        let mut pos = Self::FIXED_HEADER_LEN;
        let texwire = if (flags & ENVELOPE_FLAG_HAS_TEXWIRE) != 0 {
            if bytes.len() < pos + TexWireMeta::COMPACT_LEN {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated texwire metadata in chunk envelope",
                ));
            }
            let raw_meta: [u8; TexWireMeta::COMPACT_LEN] =
                bytes[pos..pos + TexWireMeta::COMPACT_LEN].try_into().unwrap();
            pos += TexWireMeta::COMPACT_LEN;
            Some(TexWireMeta::decode_compact(&raw_meta)?)
        } else {
            None
        };
        if bytes.len() < pos + wire_len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!(
                    "truncated chunk envelope payload: need {} bytes, have {}",
                    pos + wire_len,
                    bytes.len()
                ),
            ));
        }
        Ok(Self {
            codec,
            raw_len,
            texwire,
            wire_bytes: bytes[pos..pos + wire_len].to_vec(),
        })
    }
}

/// Pluggable decoder hook allowing `ark-texwire` (AV1/Hybrid-VL/BCn-RDO/Mip-Residual -> GPU BCn)
/// to plug directly into `OriginClient` without changing the `ark-stream` wire protocol.
pub trait TexWireDecoder: Send + Sync {
    fn decode_to_raw(
        &self,
        codec: WireCodec,
        wire_bytes: &[u8],
        raw_len: usize,
        meta: &TexWireMeta,
    ) -> io::Result<Vec<u8>>;
}

/// Compresses a block with the requested codec, falling back to `WireCodec::Raw` if <2% saved.
pub fn compress_block_with(raw: &[u8], preferred: WireCodec) -> io::Result<(Vec<u8>, WireCodec)> {
    match preferred {
        WireCodec::Raw => Ok((raw.to_vec(), WireCodec::Raw)),
        WireCodec::Zstd => {
            let (wire, is_zstd) = compress_chunk(raw, DEFAULT_ZSTD_LEVEL)?;
            Ok((wire, if is_zstd { WireCodec::Zstd } else { WireCodec::Raw }))
        }
        WireCodec::Lz4 => {
            let compressed = lz4_flex::block::compress(raw);
            if compressed.len() + (raw.len() / 50) < raw.len() {
                Ok((compressed, WireCodec::Lz4))
            } else {
                Ok((raw.to_vec(), WireCodec::Raw))
            }
        }
        other => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("live block encoder does not synthesize offline texwire codec {other:?}"),
        )),
    }
}

/// Decompresses a wire block verifying exact `raw_len`.
pub fn decompress_block_with(wire: &[u8], raw_len: usize, codec: WireCodec) -> io::Result<Vec<u8>> {
    decompress_or_decode_block(wire, raw_len, codec, None, None)
}

/// Decompresses a standard block or dispatches an `ark-texwire` texture chunk to `decoder`.
pub fn decompress_or_decode_block(
    wire: &[u8],
    raw_len: usize,
    codec: WireCodec,
    texwire: Option<&TexWireMeta>,
    decoder: Option<&dyn TexWireDecoder>,
) -> io::Result<Vec<u8>> {
    match codec {
        WireCodec::Raw => decompress_chunk(wire, raw_len, false),
        WireCodec::Zstd => decompress_chunk(wire, raw_len, true),
        WireCodec::Lz4 => {
            let out = lz4_flex::block::decompress(wire, raw_len)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("lz4 decode: {e}")))?;
            if out.len() != raw_len {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("lz4 len mismatch: got {} expected {raw_len}", out.len()),
                ));
            }
            Ok(out)
        }
        tw_codec => {
            let dec = decoder.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::Unsupported,
                    format!("no TexWireDecoder registered for codec {}", tw_codec.as_str()),
                )
            })?;
            let meta = texwire.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("missing TexWireMeta for codec {}", tw_codec.as_str()),
                )
            })?;
            let out = dec.decode_to_raw(tw_codec, wire, raw_len, meta)?;
            if out.len() != raw_len {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "texwire {} len mismatch: got {} expected {raw_len}",
                        tw_codec.as_str(),
                        out.len()
                    ),
                ));
            }
            Ok(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct XorTexDecoder;
    impl TexWireDecoder for XorTexDecoder {
        fn decode_to_raw(
            &self,
            codec: WireCodec,
            wire_bytes: &[u8],
            raw_len: usize,
            meta: &TexWireMeta,
        ) -> io::Result<Vec<u8>> {
            assert_eq!(codec, WireCodec::TexWireHybridVl);
            assert_eq!(meta.pixel_format, TexWirePixelFormat::Bc5);
            assert_eq!(meta.role, TexWireRole::NormalBc5);
            let out: Vec<u8> = wire_bytes.iter().map(|b| b ^ 0xA5).collect();
            assert_eq!(out.len(), raw_len);
            Ok(out)
        }
    }

    #[test]
    fn chunk_envelope_round_trip_and_texwire_decoder_dispatch() {
        let meta = TexWireMeta {
            pixel_format: TexWirePixelFormat::Bc5,
            role: TexWireRole::NormalBc5,
            mip_index: 0,
            width: 1024,
            height: 1024,
            is_residual: true,
            has_active_alpha: false,
        };
        let hdr = meta.to_header_value();
        assert_eq!(TexWireMeta::from_header_value(&hdr).unwrap(), meta);

        let raw = vec![0x33u8; 4096];
        let encoded_wire: Vec<u8> = raw.iter().map(|b| b ^ 0xA5).collect();
        let env = ChunkEnvelope {
            codec: WireCodec::TexWireHybridVl,
            raw_len: raw.len() as u32,
            texwire: Some(meta),
            wire_bytes: encoded_wire,
        };
        let bytes = env.encode();
        let decoded_env = ChunkEnvelope::decode(&bytes).unwrap();
        assert_eq!(decoded_env, env);

        // Without decoder -> clear Unsupported error
        let err = decompress_or_decode_block(
            &decoded_env.wire_bytes,
            decoded_env.raw_len as usize,
            decoded_env.codec,
            decoded_env.texwire.as_ref(),
            None,
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Unsupported);

        // With decoder -> exact BCn bytes restored
        let dec = XorTexDecoder;
        let out = decompress_or_decode_block(
            &decoded_env.wire_bytes,
            decoded_env.raw_len as usize,
            decoded_env.codec,
            decoded_env.texwire.as_ref(),
            Some(&dec),
        )
        .unwrap();
        assert_eq!(out, raw);
    }
}
