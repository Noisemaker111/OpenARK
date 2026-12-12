//! UE 5.8.3 IoStore v8 parser/writer — thin re-export of the canonical
//! `helpers/iostore` crate (parser merged in Wave 3C, writer ported in
//! Wave 3E). Every public name the old `asa_iostore::utoc` exposed is
//! re-exported here so `main.rs`/`strip.rs` stay untouched apart from
//! error-type conversions: `parse`/`from_file`/`read_chunk`/
//! `verify_chunk_hash`/`codec_for_method_idx`/`write_to_file` now return
//! `iostore::utoc::Error` instead of `String` (same messages; fail-closed
//! bounds checks added in 3C). `encode`/`encode_directory_index` are
//! byte-identical to the original writer.

pub use iostore::utoc::{
    COMPRESSED_BLOCK_ENTRY_SIZE, COMPRESSION_METHOD_NAME_LEN, CONTAINER_FLAG_COMPRESSED, CONTAINER_FLAG_ENCRYPTED,
    CONTAINER_FLAG_INDEXED, CONTAINER_FLAG_SIGNED, ChunkType, CompressedBlockEntry, DEFAULT_COMPRESSION_BLOCK_SIZE,
    DirectoryFile, IoChunkId, OffsetAndLength, TocEntryMeta, UTOC_HEADER_SIZE, UTOC_MAGIC, UTOC_VERSION_V8, Utoc,
    UtocHeader, build_perfect_hash_reordered, hash_chunk_id_with_seed,
};
pub use iostore::{build_perfect_hash, encode_directory_index};

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::path::Path;

    use super::*;

    #[test]
    fn perfect_hash_reordered_resolves_100_percent() {
        let ids: Vec<IoChunkId> = (0u64..500)
            .map(|i| {
                let mut raw = [0u8; 12];
                raw[0..8].copy_from_slice(&(i.wrapping_mul(0x9e37_79b9_7f4a_7c15)).to_le_bytes());
                raw[11] = 1;
                IoChunkId { raw }
            })
            .collect();
        let (perm, seeds, overflow) = build_perfect_hash_reordered(&ids);
        let reordered: Vec<IoChunkId> = perm.iter().map(|&i| ids[i]).collect();
        let utoc = Utoc {
            header: UtocHeader {
                version: UTOC_VERSION_V8,
                header_size: UTOC_HEADER_SIZE,
                entry_count: reordered.len() as u32,
                compressed_block_count: 0,
                compressed_block_entry_size: COMPRESSED_BLOCK_ENTRY_SIZE,
                compression_method_count: 0,
                compression_method_name_len: COMPRESSION_METHOD_NAME_LEN,
                compression_block_size: DEFAULT_COMPRESSION_BLOCK_SIZE,
                directory_index_size: 0,
                partition_count: 1,
                container_id: 42,
                encryption_key_guid: [0u8; 16],
                container_flags: 0,
                perfect_hash_seeds_count: seeds.len() as u32,
                partition_size: u64::MAX,
                overflow_count: overflow.len() as u32,
            },
            chunk_ids: reordered.clone(),
            offset_lengths: vec![OffsetAndLength { offset: 0, length: 0 }; reordered.len()],
            perfect_hash_seeds: seeds,
            overflow_indices: overflow,
            compression_blocks: Vec::new(),
            compression_methods: Vec::new(),
            mount_point: "../../../".into(),
            files: Vec::new(),
            metas: vec![
                TocEntryMeta {
                    io_hash: [0u8; 20],
                    flags: 0
                };
                reordered.len()
            ],
        };
        for (idx, id) in reordered.iter().enumerate() {
            assert_eq!(utoc.lookup_chunk_index(id), Some(idx));
        }
        // Round-trip binary encode -> parse
        let encoded = utoc.encode();
        let parsed = Utoc::parse(&encoded).expect("parse encoded utoc");
        assert_eq!(parsed.chunk_ids.len(), 500);
        for (idx, id) in reordered.iter().enumerate() {
            assert_eq!(parsed.lookup_chunk_index(id), Some(idx));
        }
    }

    #[test]
    fn real_ue583_pakchunk11_verify_hashes_and_perfect_hash() {
        let utoc_path =
            Path::new(r"C:\Users\Jk101\asa-server\server\ShooterGame\Content\Paks\pakchunk11-WindowsServer.utoc");
        let ucas_path =
            Path::new(r"C:\Users\Jk101\asa-server\server\ShooterGame\Content\Paks\pakchunk11-WindowsServer.ucas");
        if !utoc_path.exists() {
            return; // skip cleanly if local ASA server not present
        }
        let utoc = Utoc::from_file(utoc_path).expect("parse real pakchunk11 utoc");
        assert_eq!(utoc.header.version, 8);
        assert!(!utoc.header.is_encrypted());
        assert!(!utoc.header.is_signed());
        assert!(utoc.header.is_compressed());
        assert_eq!(utoc.compression_methods, vec!["Oodle"]);
        assert_eq!(utoc.chunk_ids.len(), 1152);
        // Verify 100% perfect hash lookup
        for (i, id) in utoc.chunk_ids.iter().enumerate() {
            assert_eq!(utoc.lookup_chunk_index(id), Some(i));
        }
        // Verify real Oodle Kraken decompression + BLAKE3-160 FIoHash match across first 50 chunks!
        let mut ucas = File::open(ucas_path).expect("open real pakchunk11 ucas");
        for i in 0..50 {
            let ok = utoc
                .verify_chunk_hash(&mut ucas, i)
                .expect("decompress & hash real Oodle Kraken chunk");
            assert!(ok, "BLAKE3-160 FIoHash mismatch on real chunk {i}");
        }
    }
}
