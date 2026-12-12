//! `.utoc` writer: `Utoc::encode` + `Utoc::write_to_file`.
//!
//! Exact port of the `asa-iostore` writer (byte format, header fixups and
//! flag adjustments): forces v8 + 144-byte header, recomputes section
//! counts from the in-memory vectors, sets Indexed when a directory index
//! is present, sets Compressed iff compression methods are present, and
//! always clears Encrypted|Signed. Output round-trips through the
//! fail-closed [`crate::utoc::Utoc::parse`] (version >= 6 seed gate).

use std::fs::File;
use std::io::Write;
use std::path::Path;

use crate::directory::encode_directory_index;
use crate::utoc::{
    COMPRESSED_BLOCK_ENTRY_SIZE, COMPRESSION_METHOD_NAME_LEN, CONTAINER_FLAG_COMPRESSED, CONTAINER_FLAG_ENCRYPTED,
    CONTAINER_FLAG_INDEXED, CONTAINER_FLAG_SIGNED, Error, UTOC_HEADER_SIZE, UTOC_VERSION_V8, Utoc,
};

impl Utoc {
    /// Encode this `Utoc` back into a valid UE 5.8.3 v8 `.utoc` binary buffer.
    pub fn encode(&self) -> Vec<u8> {
        let dir_bytes = encode_directory_index(&self.mount_point, &self.files);
        let mut hdr = self.header.clone();
        hdr.version = UTOC_VERSION_V8;
        hdr.header_size = UTOC_HEADER_SIZE;
        hdr.entry_count = self.chunk_ids.len() as u32;
        hdr.compressed_block_count = self.compression_blocks.len() as u32;
        hdr.compressed_block_entry_size = COMPRESSED_BLOCK_ENTRY_SIZE;
        hdr.compression_method_count = self.compression_methods.len() as u32;
        hdr.compression_method_name_len = COMPRESSION_METHOD_NAME_LEN;
        hdr.directory_index_size = dir_bytes.len() as u32;
        hdr.perfect_hash_seeds_count = self.perfect_hash_seeds.len() as u32;
        hdr.overflow_count = self.overflow_indices.len() as u32;
        if !dir_bytes.is_empty() {
            hdr.container_flags |= CONTAINER_FLAG_INDEXED;
        }
        if !self.compression_methods.is_empty() {
            hdr.container_flags |= CONTAINER_FLAG_COMPRESSED;
        } else {
            hdr.container_flags &= !CONTAINER_FLAG_COMPRESSED;
        }
        hdr.container_flags &= !(CONTAINER_FLAG_ENCRYPTED | CONTAINER_FLAG_SIGNED);

        let mut out = Vec::new();
        out.extend_from_slice(&hdr.encode());
        for id in &self.chunk_ids {
            out.extend_from_slice(&id.raw);
        }
        for ol in &self.offset_lengths {
            out.extend_from_slice(&ol.encode());
        }
        for &s in &self.perfect_hash_seeds {
            out.extend_from_slice(&s.to_le_bytes());
        }
        for &ov in &self.overflow_indices {
            out.extend_from_slice(&ov.to_le_bytes());
        }
        for blk in &self.compression_blocks {
            out.extend_from_slice(&blk.encode());
        }
        for m in &self.compression_methods {
            let mut slot = [0u8; 32];
            let b = m.as_bytes();
            let n = b.len().min(31);
            slot[..n].copy_from_slice(&b[..n]);
            out.extend_from_slice(&slot);
        }
        out.extend_from_slice(&dir_bytes);
        for meta in &self.metas {
            out.extend_from_slice(&meta.io_hash);
            out.push(meta.flags);
            out.extend_from_slice(&[0u8; 3]);
        }
        out
    }

    pub fn write_to_file(&self, path: &Path) -> Result<(), Error> {
        let bytes = self.encode();
        let mut f = File::create(path).map_err(|e| Error::Io(format!("create {}: {e}", path.display())))?;
        f.write_all(&bytes)
            .map_err(|e| Error::Io(format!("write {}: {e}", path.display())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::build_perfect_hash_reordered;
    use crate::utoc::{
        ChunkType, DEFAULT_COMPRESSION_BLOCK_SIZE, DirectoryFile, IoChunkId, OffsetAndLength, TocEntryMeta, UTOC_MAGIC,
        UtocHeader,
    };

    fn sample_ids(n: u64) -> Vec<IoChunkId> {
        (0..n)
            .map(|i| {
                IoChunkId::new(
                    i.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(1),
                    0,
                    ChunkType::BulkData,
                )
            })
            .collect()
    }

    fn header(entry_count: u32, seeds: u32, overflow: u32) -> UtocHeader {
        UtocHeader {
            version: UTOC_VERSION_V8,
            header_size: UTOC_HEADER_SIZE,
            entry_count,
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
            perfect_hash_seeds_count: seeds,
            partition_size: u64::MAX,
            overflow_count: overflow,
        }
    }

    #[test]
    fn encode_parse_round_trip_with_directory() {
        let ids = sample_ids(32);
        let (perm, seeds, overflow) = build_perfect_hash_reordered(&ids);
        let reordered: Vec<IoChunkId> = perm.iter().map(|&i| ids[i]).collect();
        let files = vec![
            DirectoryFile {
                path: "ShooterGame/Content/Maps/TheIsland/TheIsland.umap".into(),
                toc_entry_index: 0,
            },
            DirectoryFile {
                path: "ShooterGame/Content/Maps/TheIsland/sublevel.umap".into(),
                toc_entry_index: 5,
            },
            DirectoryFile {
                path: "Engine/Content/BasicShapes/Cube".into(),
                toc_entry_index: 31,
            },
        ];
        let metas: Vec<TocEntryMeta> = (0..reordered.len())
            .map(|i| TocEntryMeta {
                io_hash: [i as u8; 20],
                flags: 1,
            })
            .collect();
        let utoc = Utoc {
            header: header(reordered.len() as u32, seeds.len() as u32, overflow.len() as u32),
            chunk_ids: reordered.clone(),
            offset_lengths: (0..reordered.len() as u64)
                .map(|i| OffsetAndLength {
                    offset: i * 64,
                    length: 64,
                })
                .collect(),
            perfect_hash_seeds: seeds,
            overflow_indices: overflow,
            compression_blocks: Vec::new(),
            compression_methods: Vec::new(),
            mount_point: "../../../".into(),
            files: files.clone(),
            metas,
        };
        let bytes = utoc.encode();
        assert_eq!(&bytes[0..16], &UTOC_MAGIC[..]);
        let parsed = Utoc::parse(&bytes).expect("writer output must parse (fail-closed parser)");
        assert_eq!(parsed.header.version, UTOC_VERSION_V8);
        assert!(parsed.header.is_indexed(), "writer sets Indexed when directory present");
        assert!(!parsed.header.is_compressed(), "no methods -> Compressed cleared");
        assert_eq!(parsed.chunk_ids, reordered);
        for (idx, id) in reordered.iter().enumerate() {
            assert_eq!(parsed.lookup_chunk_index(id), Some(idx));
        }
        let mut got: Vec<(String, u32)> = parsed
            .files
            .iter()
            .map(|f| (f.path.clone(), f.toc_entry_index))
            .collect();
        let mut want: Vec<(String, u32)> = files.iter().map(|f| (f.path.clone(), f.toc_entry_index)).collect();
        got.sort();
        want.sort();
        assert_eq!(got, want);
        assert_eq!(parsed.mount_point, "../../../");
        assert_eq!(parsed.metas.len(), reordered.len());
        assert_eq!(parsed.metas[3].io_hash, [3u8; 20]);
        assert_eq!(parsed.metas[3].flags, 1);
    }

    /// Writer -> `.utoc` file -> parser -> perfect-hash lookup -> `.ucas`
    /// block decompress + BLAKE3-160 verify, for every chunk (incl. a
    /// multi-block chunk and an empty chunk).
    #[cfg(feature = "codec")]
    #[test]
    fn write_parse_lookup_decompress_round_trip() {
        use crate::codec::{Codec, compress_block, io_hash_blake3_160};
        use crate::utoc::CompressedBlockEntry;

        let bs = DEFAULT_COMPRESSION_BLOCK_SIZE as usize;
        let payloads: Vec<Vec<u8>> = vec![
            Vec::new(),
            b"hello iostore".to_vec(),
            (0..70_000u32).map(|i| ((i * 31 + (i >> 7)) & 0xff) as u8).collect(),
            (0..4096u32).map(|i| (i & 0xff) as u8).collect(),
        ];
        let ids = sample_ids(payloads.len() as u64);
        let (perm, seeds, overflow) = build_perfect_hash_reordered(&ids);
        let ordered: Vec<(IoChunkId, Vec<u8>)> = perm.iter().map(|&i| (ids[i], payloads[i].clone())).collect();

        let dir = std::env::temp_dir().join(format!("iostore-write-roundtrip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let ucas_path = dir.join("roundtrip.ucas");
        let utoc_path = dir.join("roundtrip.utoc");

        let mut ucas_bytes: Vec<u8> = Vec::new();
        let mut blocks: Vec<CompressedBlockEntry> = Vec::new();
        let mut offset_lengths: Vec<OffsetAndLength> = Vec::new();
        let mut metas: Vec<TocEntryMeta> = Vec::new();
        let mut logical_offset = 0u64;
        for (_, data) in &ordered {
            let chunk_logical = logical_offset;
            let mut cursor = 0usize;
            while cursor < data.len() {
                let end = (cursor + bs).min(data.len());
                let slice = &data[cursor..end];
                let comp = compress_block(Codec::Zlib, slice, 6).expect("compress block");
                let (payload, method_idx) = if comp.len() < slice.len() {
                    (comp, 1u8)
                } else {
                    (slice.to_vec(), 0u8)
                };
                blocks.push(CompressedBlockEntry {
                    offset: ucas_bytes.len() as u64,
                    compressed_size: payload.len() as u32,
                    uncompressed_size: slice.len() as u32,
                    compression_method_index: method_idx,
                });
                ucas_bytes.extend_from_slice(&payload);
                logical_offset += bs as u64;
                cursor = end;
            }
            offset_lengths.push(OffsetAndLength {
                offset: chunk_logical,
                length: data.len() as u64,
            });
            metas.push(TocEntryMeta {
                io_hash: io_hash_blake3_160(data),
                flags: 1,
            });
        }
        std::fs::write(&ucas_path, &ucas_bytes).expect("write ucas");

        let utoc = Utoc {
            header: header(ordered.len() as u32, seeds.len() as u32, overflow.len() as u32),
            chunk_ids: ordered.iter().map(|(id, _)| *id).collect(),
            offset_lengths,
            perfect_hash_seeds: seeds,
            overflow_indices: overflow,
            compression_blocks: blocks,
            compression_methods: vec!["Zlib".into()],
            mount_point: "../../../".into(),
            files: vec![DirectoryFile {
                path: "ShooterGame/Content/Maps/TheIsland/TheIsland.umap".into(),
                toc_entry_index: 1,
            }],
            metas,
        };
        utoc.write_to_file(&utoc_path).expect("write utoc");

        let parsed = Utoc::from_file(&utoc_path).expect("parse written utoc");
        assert!(parsed.header.is_compressed());
        assert_eq!(parsed.compression_methods, vec!["Zlib".to_string()]);
        let mut ucas = File::open(&ucas_path).expect("open ucas");
        for (idx, (id, data)) in ordered.iter().enumerate() {
            assert_eq!(parsed.lookup_chunk_index(id), Some(idx), "lookup chunk {idx}");
            let got = parsed.read_chunk(&mut ucas, idx).expect("read chunk");
            assert_eq!(&got, data, "payload mismatch chunk {idx}");
            assert!(
                parsed.verify_chunk_hash(&mut ucas, idx).expect("verify"),
                "hash chunk {idx}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
