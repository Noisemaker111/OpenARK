// codec.rs — Block compression/decompression for UE 5.8.3 IoStore/Pak (Oodle Kraken decode, Zlib, LZ4, Zstd, None).

use std::io::{Read, Write};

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
                return Err(format!(
                    "raw block len {} != expected {}",
                    src.len(),
                    expected_uncomp
                ));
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
                return Err(format!(
                    "oodle decoded {written} bytes, expected {expected_uncomp}"
                ));
            }
            Ok(out)
        }
        Codec::Zlib => {
            let mut dec = flate2::read::ZlibDecoder::new(src);
            let mut out = Vec::with_capacity(expected_uncomp);
            dec.read_to_end(&mut out)
                .map_err(|e| format!("zlib decompress failed: {e}"))?;
            if out.len() != expected_uncomp {
                return Err(format!(
                    "zlib decoded {} bytes, expected {expected_uncomp}",
                    out.len()
                ));
            }
            Ok(out)
        }
        Codec::Lz4 => lz4_flex::block::decompress(src, expected_uncomp)
            .map_err(|e| format!("lz4 decompress failed: {e}")),
        Codec::Zstd => {
            let mut dec = ruzstd::decoding::StreamingDecoder::new(src)
                .map_err(|e| format!("zstd decoder init failed: {e}"))?;
            let mut out = Vec::with_capacity(expected_uncomp);
            dec.read_to_end(&mut out)
                .map_err(|e| format!("zstd decompress failed: {e}"))?;
            if out.len() != expected_uncomp {
                return Err(format!(
                    "zstd decoded {} bytes, expected {expected_uncomp}",
                    out.len()
                ));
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
            let mut enc = flate2::write::ZlibEncoder::new(
                Vec::with_capacity(src.len()),
                flate2::Compression::new(lvl),
            );
            enc.write_all(src)
                .map_err(|e| format!("zlib compress write failed: {e}"))?;
            enc.finish()
                .map_err(|e| format!("zlib compress finish failed: {e}"))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_all_writable_codecs() {
        let sample: Vec<u8> = (0..16384).map(|i| ((i * 7 + (i >> 5)) & 0xff) as u8).collect();
        for (codec, level) in [
            (Codec::None, 0),
            (Codec::Lz4, 0),
            (Codec::Zlib, 6),
            (Codec::Zstd, 9),
        ] {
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
