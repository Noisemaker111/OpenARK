//! Oodle/IoStore offline tests (path discovery, decompressor fail-closed, virtual proxy HTTP Range).

use std::net::TcpListener;
use std::thread;

use ark_ue_bridge::live_mesh::iostore_bulk::{CompressedBlockEntry, OffsetAndLength};

use super::*;

fn build_uncompressed_utoc(chunk_id: IoChunkId, payload: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let block_size = format::DEFAULT_COMPRESSION_BLOCK_SIZE;
    let mut blocks = Vec::new();
    let mut ucas = Vec::new();
    let mut pos = 0usize;
    while pos < payload.len() {
        let take = (payload.len() - pos).min(block_size as usize);
        blocks.push(CompressedBlockEntry {
            offset: ucas.len() as u64,
            compressed_size: take as u32,
            uncompressed_size: take as u32,
            compression_method_index: 0,
        });
        ucas.extend_from_slice(&payload[pos..pos + take]);
        pos += take;
    }
    let mut utoc = vec![0u8; format::UTOC_HEADER_SIZE];
    utoc[0..16].copy_from_slice(&format::UTOC_MAGIC);
    utoc[0x10] = format::UTOC_VERSION_V8;
    utoc[0x14..0x18].copy_from_slice(&(format::UTOC_HEADER_SIZE as u32).to_le_bytes());
    utoc[0x18..0x1C].copy_from_slice(&1u32.to_le_bytes()); // entry_count
    utoc[0x1C..0x20].copy_from_slice(&(blocks.len() as u32).to_le_bytes());
    utoc[0x20..0x24].copy_from_slice(&(format::COMPRESSED_BLOCK_ENTRY_SIZE as u32).to_le_bytes());
    utoc[0x24..0x28].copy_from_slice(&0u32.to_le_bytes());
    utoc[0x28..0x2C].copy_from_slice(&(format::COMPRESSION_METHOD_NAME_LEN as u32).to_le_bytes());
    utoc[0x2C..0x30].copy_from_slice(&block_size.to_le_bytes());
    utoc[0x34..0x38].copy_from_slice(&1u32.to_le_bytes());
    utoc[0x54..0x58].copy_from_slice(&0u32.to_le_bytes()); // linear lookup (no seeds)
    utoc[0x58..0x60].copy_from_slice(&u64::MAX.to_le_bytes());
    utoc[0x60..0x64].copy_from_slice(&0u32.to_le_bytes());

    utoc.extend_from_slice(&chunk_id.raw);
    let ol = OffsetAndLength {
        offset: 0,
        length: payload.len() as u64,
    };
    utoc.extend_from_slice(&ol.encode());
    for blk in &blocks {
        utoc.extend_from_slice(&blk.encode());
    }
    (utoc, ucas)
}

#[test]
fn oodle_search_candidates_include_exe_dir_and_thirdparty_oodle() {
    let exe_dir = Path::new("/game/ShooterGame/Binaries/Win64");
    let paks_dir = Path::new("/game/ShooterGame/Content/Paks");
    let env_dll = Path::new("/custom/oo2core_9_win64.dll");
    let cands = oodle_dll_search_candidates(Some(exe_dir), Some(paks_dir), Some(env_dll));
    assert_eq!(cands[0], env_dll);
    assert!(cands.iter().any(|p| p == &exe_dir.join("oo2core_9_win64.dll")));
    assert!(cands
        .iter()
        .any(|p| p == Path::new("/game/Engine/Binaries/ThirdParty/Oodle/Win64/oo2core_9_win64.dll")));
    assert!(cands
        .iter()
        .any(|p| p == Path::new("/game/Engine/Binaries/ThirdParty/Oodle/oo2core_9_win64.dll")));
}

#[test]
fn decompress_iostore_block_handles_none_and_fails_closed_on_unknown() {
    let raw = vec![0xAAu8, 0xBB, 0xCC, 0xDD];
    assert_eq!(decompress_iostore_block("None", &raw, 4).unwrap(), raw);
    assert_eq!(decompress_iostore_block("", &raw, 4).unwrap(), raw);
    assert!(decompress_iostore_block("None", &raw, 8).is_err());
    assert!(decompress_iostore_block("Zstd", &raw, 4).is_err());
    assert!(decompress_iostore_block("Oodle", &[], 4).is_err());
    assert!(decompress_iostore_block("Oodle", &raw, 0).is_err());
}

#[test]
fn discover_paks_dir_respects_env_override_and_relative_layout() {
    let base = std::env::temp_dir().join(format!("ark_oodle_iostore_test_{}", std::process::id()));
    let exe_dir = base.join("ShooterGame").join("Binaries").join("Win64");
    let paks_dir = base.join("ShooterGame").join("Content").join("Paks");
    let override_dir = base.join("CustomPaks");
    let _ = std::fs::create_dir_all(&exe_dir);
    let _ = std::fs::create_dir_all(&paks_dir);
    let _ = std::fs::create_dir_all(&override_dir);

    assert_eq!(
        discover_paks_dir_from(Some(&exe_dir), Some(&override_dir), false),
        Some(override_dir.clone())
    );
    let rel = discover_paks_dir_from(Some(&exe_dir), None, false).expect("relative ShooterGame/Content/Paks");
    assert_eq!(rel.canonicalize().unwrap(), paks_dir.canonicalize().unwrap());
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn virtual_stream_proxy_serves_http_206_range_slice() {
    let chunk_id = IoChunkId::new(0x1122_3344_5566_7788, 0, IoChunkType::BulkData);
    let payload: Vec<u8> = (0..4096u32).map(|i| ((i * 31 + 7) & 0xFF) as u8).collect();
    let (utoc, ucas) = build_uncompressed_utoc(chunk_id, &payload);

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral localhost");
    let addr = listener.local_addr().unwrap();
    let ucas_srv = ucas.clone();
    let handle = thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        let mut req_buf = [0u8; 1024];
        let n = sock.read(&mut req_buf).unwrap();
        let req = String::from_utf8_lossy(&req_buf[..n]);
        assert!(req.contains("GET /ucas/pakchunk99-Windows HTTP/1.1"));
        assert!(req.contains("Range: bytes=0-4095"));
        let resp_hdr = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            ucas_srv.len()
        );
        sock.write_all(resp_hdr.as_bytes()).unwrap();
        sock.write_all(&ucas_srv).unwrap();
        sock.flush().unwrap();
    });

    let ep = VirtualStreamEndpoint::parse(&format!("http://{addr}")).unwrap();
    let mut proxy = VirtualStreamProxy::new(ep);
    proxy
        .mount_utoc_bytes("pakchunk99-Windows", &utoc)
        .expect("mount virtual utoc");

    let desc = BulkDataDescriptor::from_iostore(chunk_id, 128, 1024, format::BULKDATA_PAYLOAD_IN_SEPARATE_FILE);
    let slice = proxy
        .read_bulk_descriptor_slice(&desc, 64, 256)
        .expect("HTTP 206 slice");
    assert_eq!(slice, payload[192..448]);
    handle.join().unwrap();
}
