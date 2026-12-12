//! IoStore `.utoc` lookup, LRU cache and container-mount tests.

use super::tests_support::*;
use super::*;
use crate::live_mesh::nanite::PageStreamingState;

#[test]
fn multi_block_slice_and_decompressor_callback_reads_only_overlapping_blocks() {
    let mut builder = SyntheticContainerBuilder::new(1024);
    let oodle_idx = builder.add_method("Oodle");
    let chunk_id = IoChunkId::new(0xABCD_0001, 0, IoChunkType::BulkData);
    // 5 blocks = 5120 bytes
    let payload: Vec<u8> = (0..5120).map(|i| ((i * 31 + 7) & 0xFF) as u8).collect();
    builder.add_chunk(chunk_id, payload.clone(), oodle_idx);

    // Reversible synthetic codec: XOR each byte with 0xA5 and prepend a 4-byte tag.
    let (utoc, ucas) = builder.build_with_encoder(|method, src| {
        assert_eq!(method, "Oodle");
        let mut out = Vec::with_capacity(4 + src.len());
        out.extend_from_slice(b"ODL!");
        out.extend(src.iter().map(|b| b ^ 0xA5));
        out
    });

    let mut reader = IoStoreBulkReader::with_decompressor(
        64 * 1024,
        Box::new(|method, src, expected| {
            if method != "Oodle" || src.get(0..4) != Some(b"ODL!") {
                return Err("bad synthetic Oodle frame".into());
            }
            let dec: Vec<u8> = src[4..].iter().map(|b| b ^ 0xA5).collect();
            if dec.len() != expected {
                return Err("size mismatch".into());
            }
            Ok(dec)
        }),
    );
    reader
        .mount_memory_container("oodle_synth", &utoc, ucas)
        .expect("mount");

    // Request slice spanning blocks 1 and 2 only ([1500..2600], 1100 B)
    let slice = reader
        .read_chunk_slice(chunk_id, 1500, 1100)
        .expect("slice across blocks 1..=2");
    assert_eq!(slice, payload[1500..2600]);
    assert_eq!(reader.stats().disk_block_reads, 2);

    // Second identical read must hit LRU cache with zero additional block reads.
    let slice2 = reader.read_chunk_slice(chunk_id, 1500, 1100).expect("cached slice");
    assert_eq!(slice2, slice);
    assert_eq!(reader.stats().disk_block_reads, 2);
    assert_eq!(reader.stats().hits, 1);
}

#[test]
fn truncated_and_corrupt_inputs_fail_closed_without_panicking() {
    // 1. Truncated & invalid .utoc headers
    assert!(matches!(
        UtocIndex::parse(&[0u8; 32]),
        Err(IoStoreBulkError::TruncatedUtoc(_))
    ));
    assert!(matches!(
        UtocIndex::parse(&[0u8; 144]),
        Err(IoStoreBulkError::InvalidUtocHeader(_))
    ));

    // 2. Encrypted .utoc rejected fail-closed
    let mut enc_hdr = [0u8; 144];
    enc_hdr[0..16].copy_from_slice(&format::UTOC_MAGIC);
    enc_hdr[0x10] = format::UTOC_VERSION_V8;
    enc_hdr[0x14..0x18].copy_from_slice(&144u32.to_le_bytes());
    enc_hdr[0x2C..0x30].copy_from_slice(&65536u32.to_le_bytes());
    enc_hdr[0x50] = format::CONTAINER_FLAG_ENCRYPTED;
    assert_eq!(
        UtocIndex::parse(&enc_hdr).unwrap_err(),
        IoStoreBulkError::EncryptedContainer
    );

    // 3. Truncated .ucas backing & out-of-bounds slices
    let cid = IoChunkId::new(0x1234, 0, IoChunkType::BulkData);
    let mut builder = SyntheticContainerBuilder::new(1024);
    let oodle_idx = builder.add_method("Oodle");
    builder.add_chunk(cid, vec![0x42u8; 512], oodle_idx);
    let (utoc, ucas) = builder.build_with_encoder(|_, s| s.to_vec());

    // 3a. Missing decompressor for Oodle block fails closed
    let mut no_decomp = IoStoreBulkReader::new(64 * 1024);
    no_decomp
        .mount_memory_container("no_decomp", &utoc, ucas.clone())
        .expect("mount");
    assert!(matches!(
        no_decomp.read_chunk_slice(cid, 0, 128),
        Err(IoStoreBulkError::UnsupportedCompressionMethod(_))
    ));

    // 3b. Truncated .ucas buffer fails closed
    let mut trunc_io = IoStoreBulkReader::with_decompressor(64 * 1024, Box::new(|_, s, _| Ok(s.to_vec())));
    trunc_io
        .mount_memory_container("trunc_ucas", &utoc, ucas[..100].to_vec())
        .expect("mount");
    assert!(matches!(
        trunc_io.read_chunk_slice(cid, 0, 512),
        Err(IoStoreBulkError::TruncatedBlock { .. })
    ));

    // 3c. Corrupt decompressor length fails closed
    let mut bad_decomp = IoStoreBulkReader::with_decompressor(64 * 1024, Box::new(|_, _, _| Ok(vec![0u8; 7])));
    bad_decomp
        .mount_memory_container("bad_decomp", &utoc, ucas.clone())
        .expect("mount");
    assert!(matches!(
        bad_decomp.read_chunk_slice(cid, 0, 128),
        Err(IoStoreBulkError::DecompressionFailed { .. })
    ));

    // 3d. Out-of-bounds Nanite leaf slice & corrupt fixup magic fail closed
    let mut raw_builder = SyntheticContainerBuilder::new(1024);
    raw_builder.add_chunk(cid, vec![0xAAu8; 256], 0);
    let (utoc_raw, ucas_raw) = raw_builder.build_with_encoder(|_, s| s.to_vec());
    let mut io = IoStoreBulkReader::new(64 * 1024);
    io.mount_memory_container("corrupt_payload", &utoc_raw, ucas_raw)
        .expect("mount");

    let desc = BulkDataDescriptor::from_iostore(cid, 0, 256, 0);
    let oob_state = PageStreamingState {
        bulk_offset: 200,
        bulk_size: 100,
        page_size: 76,
        dependencies_start: 0,
        dependencies_num: 0,
        max_hierarchy_depth: 0,
        flags: 0,
    };
    assert!(matches!(
        io.decode_nanite_leaf_page(&desc, &oob_state, 4, 8, 0.0),
        Err(IoStoreBulkError::SliceOutOfBounds { .. })
    ));

    let corrupt_state = PageStreamingState {
        bulk_offset: 0,
        bulk_size: 64,
        page_size: 40,
        dependencies_start: 0,
        dependencies_num: 0,
        max_hierarchy_depth: 0,
        flags: 0,
    };
    assert!(matches!(
        io.decode_nanite_leaf_page(&desc, &corrupt_state, 4, 8, 0.0),
        Err(IoStoreBulkError::NaniteDecode(_))
    ));

    // 3e. Non-RawGPU VT codec fails closed
    let bad_vt_req = VtChunkRequest {
        chunk_id: cid,
        chunk_offset: 0,
        chunk_size: 128,
        codec_type: 2, // solid white, not RawGPU
    };
    assert!(matches!(
        io.read_vt_chunk_bytes(&bad_vt_req),
        Err(IoStoreBulkError::VirtualTextureDecode(_))
    ));
}

#[test]
fn bounded_lru_cache_enforces_byte_budget_and_evicts_least_recently_used() {
    let mut builder = SyntheticContainerBuilder::new(1024);
    let ids: Vec<IoChunkId> = (1u64..=4)
        .map(|i| IoChunkId::new(i, 0, IoChunkType::BulkData))
        .collect();
    for (i, &id) in ids.iter().enumerate() {
        builder.add_chunk(id, vec![(i + 1) as u8; 256], 0);
    }
    let (utoc, ucas) = builder.build_with_encoder(|_, s| s.to_vec());

    // Budget holds exactly 2 entries (512 bytes).
    let mut io = IoStoreBulkReader::new(512);
    io.mount_memory_container("lru_test", &utoc, ucas).expect("mount");

    // Load chunk 0 and chunk 1 -> cache full (512/512), 2 disk reads.
    assert_eq!(io.read_chunk_slice(ids[0], 0, 256).unwrap()[0], 1);
    assert_eq!(io.read_chunk_slice(ids[1], 0, 256).unwrap()[0], 2);
    assert_eq!(io.stats().cached_bytes, 512);
    assert_eq!(io.stats().disk_block_reads, 2);
    assert_eq!(io.stats().evictions, 0);

    // Touch chunk 0 -> cache hit, refreshes chunk 0 so chunk 1 is now LRU!
    assert_eq!(io.read_chunk_slice(ids[0], 0, 256).unwrap()[0], 1);
    assert_eq!(io.stats().hits, 1);
    assert_eq!(io.stats().disk_block_reads, 2);

    // Load chunk 2 -> must evict chunk 1 (not chunk 0!), budget stays <= 512.
    assert_eq!(io.read_chunk_slice(ids[2], 0, 256).unwrap()[0], 3);
    assert_eq!(io.stats().cached_bytes, 512);
    assert_eq!(io.stats().evictions, 1);
    assert_eq!(io.stats().disk_block_reads, 3);

    // Chunk 0 must STILL be cached (hit, zero disk reads).
    assert_eq!(io.read_chunk_slice(ids[0], 0, 256).unwrap()[0], 1);
    assert_eq!(io.stats().hits, 2);
    assert_eq!(io.stats().disk_block_reads, 3);

    // Chunk 1 was evicted -> must re-read from container and evict chunk 2!
    assert_eq!(io.read_chunk_slice(ids[1], 0, 256).unwrap()[0], 2);
    assert_eq!(io.stats().evictions, 2);
    assert_eq!(io.stats().disk_block_reads, 4);
    assert!(io.stats().cached_bytes <= io.stats().max_cache_bytes);
}

#[test]
fn mount_paks_dir_reads_paired_utoc_ucas_files_readonly() {
    let dir = std::env::temp_dir().join(format!("ark_iostore_bulk_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("mkdir temp");

    let cid_a = IoChunkId::new(0xAA01, 0, IoChunkType::BulkData);
    let cid_b = IoChunkId::new(0xBB02, 0, IoChunkType::OptionalBulkData);

    let mut b0 = SyntheticContainerBuilder::new(2048);
    b0.add_chunk(cid_a, b"nanite-leaf-stream-bytes".to_vec(), 0);
    let (utoc0, ucas0) = b0.build_with_encoder(|_, s| s.to_vec());

    let mut b1 = SyntheticContainerBuilder::new(2048);
    b1.add_chunk(cid_b, b"vt-2048px-optional-bytes".to_vec(), 0);
    let (utoc1, ucas1) = b1.build_with_encoder(|_, s| s.to_vec());

    std::fs::write(dir.join("pakchunk0-Windows.utoc"), &utoc0).expect("write utoc0");
    std::fs::write(dir.join("pakchunk0-Windows.ucas"), &ucas0).expect("write ucas0");
    std::fs::write(dir.join("pakchunk1-Windows.utoc"), &utoc1).expect("write utoc1");
    std::fs::write(dir.join("pakchunk1-Windows.ucas"), &ucas1).expect("write ucas1");

    let mut io = IoStoreBulkReader::new(1024 * 1024);
    let report = io.mount_paks_dir(&dir).expect("mount paks dir");
    assert_eq!(report.containers_mounted, 2);
    assert_eq!(report.containers_skipped, 0);
    assert_eq!(report.total_chunks_indexed, 2);

    assert_eq!(
        io.read_chunk_slice(cid_a, 0, 24).expect("read cid_a"),
        b"nanite-leaf-stream-bytes"
    );
    assert_eq!(
        io.read_chunk_slice(cid_b, 0, 24).expect("read cid_b"),
        b"vt-2048px-optional-bytes"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn multi_partition_ucas_reads_across_s1_partition_file() {
    let dir = std::env::temp_dir().join(format!("ark_iostore_multipart_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("mkdir temp");

    // Build a 2-block container where block 0 sits in partition 0 (<stem>.ucas) and
    // block 1 sits in partition 1 (<stem>_s1.ucas) with partition_size = 1024.
    let cid = IoChunkId::new(0xF00D_CAFE, 0, IoChunkType::BulkData);
    let payload: Vec<u8> = (0..1536).map(|i| ((i * 17 + 3) & 0xFF) as u8).collect();
    let part0 = payload[0..1024].to_vec();
    let part1 = payload[1024..1536].to_vec();

    let mut hdr = [0u8; format::UTOC_HEADER_SIZE];
    hdr[0..16].copy_from_slice(&format::UTOC_MAGIC);
    hdr[0x10] = format::UTOC_VERSION_V8;
    hdr[0x14..0x18].copy_from_slice(&(format::UTOC_HEADER_SIZE as u32).to_le_bytes());
    hdr[0x18..0x1C].copy_from_slice(&1u32.to_le_bytes()); // entry_count = 1
    hdr[0x1C..0x20].copy_from_slice(&2u32.to_le_bytes()); // compressed_block_count = 2
    hdr[0x20..0x24].copy_from_slice(&(format::COMPRESSED_BLOCK_ENTRY_SIZE as u32).to_le_bytes());
    hdr[0x24..0x28].copy_from_slice(&0u32.to_le_bytes());
    hdr[0x28..0x2C].copy_from_slice(&(format::COMPRESSION_METHOD_NAME_LEN as u32).to_le_bytes());
    hdr[0x2C..0x30].copy_from_slice(&1024u32.to_le_bytes()); // block_size = 1024
    hdr[0x34..0x38].copy_from_slice(&2u32.to_le_bytes()); // partition_count = 2
    hdr[0x54..0x58].copy_from_slice(&1u32.to_le_bytes()); // seeds = 1
    hdr[0x58..0x60].copy_from_slice(&1024u64.to_le_bytes()); // partition_size = 1024

    let mut utoc = Vec::new();
    utoc.extend_from_slice(&hdr);
    utoc.extend_from_slice(&cid.raw);
    utoc.extend_from_slice(
        &OffsetAndLength {
            offset: 0,
            length: payload.len() as u64,
        }
        .encode(),
    );
    utoc.extend_from_slice(&(-1i32).to_le_bytes()); // single-entry seed -> slot 0
    utoc.extend_from_slice(
        &CompressedBlockEntry {
            offset: 0,
            compressed_size: 1024,
            uncompressed_size: 1024,
            compression_method_index: 0,
        }
        .encode(),
    );
    utoc.extend_from_slice(
        &CompressedBlockEntry {
            offset: 1024, // partition 1 offset 0!
            compressed_size: 512,
            uncompressed_size: 512,
            compression_method_index: 0,
        }
        .encode(),
    );
    utoc.extend_from_slice(&[0u8; 24]); // v8 meta

    let utoc_path = dir.join("pakchunk0-Windows.utoc");
    std::fs::write(&utoc_path, &utoc).expect("write utoc");
    std::fs::write(dir.join("pakchunk0-Windows.ucas"), &part0).expect("write ucas p0");
    std::fs::write(dir.join("pakchunk0-Windows_s1.ucas"), &part1).expect("write ucas p1");

    let mut io = IoStoreBulkReader::new(1024 * 1024);
    io.mount_utoc_file(&utoc_path).expect("mount multi-part");

    let got = io.read_chunk_slice(cid, 512, 1024).expect("read spanning p0 and p1");
    assert_eq!(got, payload[512..1536]);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn utoc_perfect_hash_and_overflow_chunk_lookup() {
    let mut builder = SyntheticContainerBuilder::new(4096);
    let mut expected = Vec::new();
    for i in 0u64..128 {
        let ty = if i % 2 == 0 {
            IoChunkType::BulkData
        } else {
            IoChunkType::OptionalBulkData
        };
        let id = IoChunkId::new(i.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(1), 0, ty);
        let payload: Vec<u8> = (0..64).map(|k| (i as u8).wrapping_add(k)).collect();
        expected.push((id, payload.clone()));
        builder.add_chunk(id, payload, 0);
    }

    let (utoc, ucas) = builder.build_with_encoder(|_, s| s.to_vec());
    let mut reader = IoStoreBulkReader::new(1024 * 1024);
    let count = reader
        .mount_memory_container("synth_v8", &utoc, ucas)
        .expect("mount v8 container");
    assert_eq!(count, 128);
    assert_eq!(reader.total_indexed_chunks(), 128);

    for (id, payload) in &expected {
        assert!(reader.contains_chunk(id));
        assert_eq!(reader.chunk_length(id), Some(payload.len() as u64));
        let got = reader.read_chunk_slice(*id, 0, payload.len()).expect("read chunk");
        assert_eq!(&got, payload);
    }

    let missing = IoChunkId::new(0xDEAD_BEEF_CAFE_BABEu64, 0, IoChunkType::BulkData);
    assert!(!reader.contains_chunk(&missing));
    assert_eq!(
        reader.read_chunk_slice(missing, 0, 16),
        Err(IoStoreBulkError::ChunkNotFound(missing))
    );
}
