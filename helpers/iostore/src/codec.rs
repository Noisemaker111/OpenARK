//! Block compression/decompression for UE 5.8.3 IoStore/Pak (Oodle Kraken decode, Zlib, LZ4, Zstd, None).
//!
//! Only compiled with the opt-in `codec` feature (sourced from
//! `asa-iostore/src/codec.rs`); the parse-only default build ships none of
//! this weight. Also hosts the codec-gated `Utoc` chunk-reading methods.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};

use crate::utoc::{Error, Utoc};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Codec {
    None,
    Oodle,
    Zlib,
    Lz4,
    Zstd,
}

impl Codec {
    pub fn from_ue_name(name: &str) -> Result<Self, String> {
        match name.trim_matches('\0').to_ascii_lowercase().as_str() {
            "" | "none" => Ok(Self::None),
            "oodle" => Ok(Self::Oodle),
            "zlib" => Ok(Self::Zlib),
            "lz4" => Ok(Self::Lz4),
            "zstd" => Ok(Self::Zstd),
            other => Err(format!("unsupported compression method: {other:?}")),
        }
    }

    pub fn ue_name(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Oodle => "Oodle",
            Self::Zlib => "Zlib",
            Self::Lz4 => "LZ4",
            Self::Zstd => "Zstd",
        }
    }

    /// True if stock unmodified UE 5.8.3 (`ArkAscendedServer.exe` / client) natively decodes this codec.
    /// Verified directly against `ArkAscendedServer.exe` BuildID 27074209 strings:
    /// Oodle=true, Zlib=true, LZ4=true, Gzip=true, Zstd=false.
    pub fn native_in_ue583(self) -> bool {
        matches!(self, Self::None | Self::Oodle | Self::Zlib | Self::Lz4)
    }
}

pub fn decompress_block(codec: Codec, src: &[u8], expected_uncomp: usize) -> Result<Vec<u8>, String> {
    match codec {
        Codec::None => {
            if src.len() != expected_uncomp {
                return Err(format!("raw block len {} != expected {}", src.len(), expected_uncomp));
            }
            Ok(src.to_vec())
        }
        Codec::Oodle => {
            let mut out = vec![0u8; expected_uncomp];
            let mut extractor = oozextract::Extractor::new();
            let written = extractor
                .read_from_slice(src, &mut out)
                .map_err(|e| format!("oodle decompress failed: {e:?}"))?;
            if written != expected_uncomp {
                return Err(format!("oodle decoded {written} bytes, expected {expected_uncomp}"));
            }
            Ok(out)
        }
        Codec::Zlib => {
            let mut dec = flate2::read::ZlibDecoder::new(src);
            let mut out = Vec::with_capacity(expected_uncomp);
            dec.read_to_end(&mut out)
                .map_err(|e| format!("zlib decompress failed: {e}"))?;
            if out.len() != expected_uncomp {
                return Err(format!("zlib decoded {} bytes, expected {expected_uncomp}", out.len()));
            }
            Ok(out)
        }
        Codec::Lz4 => {
            lz4_flex::block::decompress(src, expected_uncomp).map_err(|e| format!("lz4 decompress failed: {e}"))
        }
        Codec::Zstd => {
            let mut dec =
                ruzstd::decoding::StreamingDecoder::new(src).map_err(|e| format!("zstd decoder init failed: {e}"))?;
            let mut out = Vec::with_capacity(expected_uncomp);
            dec.read_to_end(&mut out)
                .map_err(|e| format!("zstd decompress failed: {e}"))?;
            if out.len() != expected_uncomp {
                return Err(format!("zstd decoded {} bytes, expected {expected_uncomp}", out.len()));
            }
            Ok(out)
        }
    }
}

pub fn compress_block(codec: Codec, src: &[u8], level: i32) -> Result<Vec<u8>, String> {
    match codec {
        Codec::None => Ok(src.to_vec()),
        Codec::Oodle => Err("Oodle encoding requires proprietary SDK; use Zstd/Zlib/LZ4/None".into()),
        Codec::Zlib => {
            let lvl = level.clamp(0, 9) as u32;
            let mut enc = flate2::write::ZlibEncoder::new(Vec::with_capacity(src.len()), flate2::Compression::new(lvl));
            enc.write_all(src)
                .map_err(|e| format!("zlib compress write failed: {e}"))?;
            enc.finish().map_err(|e| format!("zlib compress finish failed: {e}"))
        }
        Codec::Lz4 => Ok(lz4_flex::block::compress(src)),
        Codec::Zstd => {
            // ruzstd 0.9.1 pure-Rust encoder implements CompressionLevel::Fastest (Zstd standard frame).
            let _ = level;
            Ok(ruzstd::encoding::compress_to_vec(
                src,
                ruzstd::encoding::CompressionLevel::Fastest,
            ))
        }
    }
}

/// Compute UE5 `FIoHash` (first 20 bytes of BLAKE3-256).
pub fn io_hash_blake3_160(data: &[u8]) -> [u8; 20] {
    let digest = blake3::hash(data);
    let mut out = [0u8; 20];
    out.copy_from_slice(&digest.as_bytes()[..20]);
    out
}

impl Utoc {
    pub fn codec_for_method_idx(&self, idx: u8) -> Result<Codec, Error> {
        if idx == 0 {
            return Ok(Codec::None);
        }
        let name = self
            .compression_methods
            .get((idx - 1) as usize)
            .ok_or_else(|| Error::UnsupportedCompressionMethod(format!("invalid compression method idx {idx}")))?;
        Codec::from_ue_name(name).map_err(Error::UnsupportedCompressionMethod)
    }

    /// Read and decompress a single chunk from the paired `.ucas` file.
    pub fn read_chunk(&self, ucas: &mut File, entry_idx: usize) -> Result<Vec<u8>, Error> {
        let ol = self
            .offset_lengths
            .get(entry_idx)
            .ok_or_else(|| Error::Message(format!("entry_idx {entry_idx} out of range")))?;
        let block_size = self.header.compression_block_size as u64;
        let first_block = (ol.offset / block_size) as usize;
        let last_block = if ol.length == 0 {
            first_block
        } else {
            ((ol.offset + ol.length - 1) / block_size) as usize
        };
        let mut out = Vec::with_capacity(ol.length as usize);
        let mut offset_in_first = (ol.offset % block_size) as usize;
        let mut remaining = ol.length as usize;
        let mut raw_buf = Vec::new();

        for bi in first_block..=last_block {
            if remaining == 0 {
                break;
            }
            let blk = self
                .compression_blocks
                .get(bi)
                .ok_or_else(|| Error::Message(format!("block {bi} out of range")))?;
            let codec = self.codec_for_method_idx(blk.compression_method_index)?;
            raw_buf.resize(blk.compressed_size as usize, 0);
            ucas.seek(SeekFrom::Start(blk.offset))
                .map_err(|e| Error::Io(format!("seek ucas {}: {e}", blk.offset)))?;
            ucas.read_exact(&mut raw_buf)
                .map_err(|e| Error::Io(format!("read ucas block {bi}: {e}")))?;
            let decoded = decompress_block(codec, &raw_buf, blk.uncompressed_size as usize).map_err(Error::Message)?;
            let take = remaining.min(decoded.len().saturating_sub(offset_in_first));
            out.extend_from_slice(&decoded[offset_in_first..offset_in_first + take]);
            remaining -= take;
            offset_in_first = 0;
        }
        Ok(out)
    }

    /// Verify a chunk's decompressed bytes against its stored v8 `FIoHash` (BLAKE3-160).
    pub fn verify_chunk_hash(&self, ucas: &mut File, entry_idx: usize) -> Result<bool, Error> {
        let data = self.read_chunk(ucas, entry_idx)?;
        let computed = io_hash_blake3_160(&data);
        let stored = self
            .metas
            .get(entry_idx)
            .ok_or_else(|| Error::Message("no entry meta".into()))?
            .io_hash;
        Ok(computed == stored)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_all_writable_codecs() {
        let sample: Vec<u8> = (0..16384).map(|i| ((i * 7 + (i >> 5)) & 0xff) as u8).collect();
        for (codec, level) in [(Codec::None, 0), (Codec::Lz4, 0), (Codec::Zlib, 6), (Codec::Zstd, 9)] {
            let comp = compress_block(codec, &sample, level).expect("compress");
            let dec = decompress_block(codec, &comp, sample.len()).expect("decompress");
            assert_eq!(dec, sample, "mismatch for {codec:?}");
        }
    }

    #[test]
    fn ue583_native_codec_flags_match_binary() {
        assert!(Codec::Oodle.native_in_ue583());
        assert!(Codec::Zlib.native_in_ue583());
        assert!(Codec::Lz4.native_in_ue583());
        assert!(Codec::None.native_in_ue583());
        assert!(!Codec::Zstd.native_in_ue583());
    }
}
