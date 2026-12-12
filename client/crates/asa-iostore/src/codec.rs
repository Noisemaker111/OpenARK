//! Block compression/decompression — thin re-export of the canonical
//! `helpers/iostore` codec (the `asa-iostore` implementation moved there
//! verbatim in Wave 3E; signatures unchanged, errors stay `String`).

pub use iostore::codec::{Codec, compress_block, decompress_block, io_hash_blake3_160};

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
