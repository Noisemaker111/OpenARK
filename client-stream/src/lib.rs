pub mod bench;
pub mod cache;
pub mod origin;
pub mod prefetch;
pub mod server;
pub mod utoc;

#[cfg(test)]
mod tests {
    use crate::cache::{BlockKey, PersistentDiskLru, SparseLruCache};
    use crate::origin::{coalesce_block_ranges, HttpOriginClient};
    use crate::prefetch::{build_island_wp_cells, run_traversal_experiment};
    use crate::server::{LiveIoStoreServer, ProxyBackend, StreamHttpClient, WireCompression};
    use crate::utoc::{load_paks_dir, IoStoreContainer, TOC_MAGIC};
    use std::path::Path;
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    const REAL_PAKS_DIR: &str = r"C:\Users\Jk101\asa-server\server\ShooterGame\Content\Paks";

    #[test]
    fn sparse_lru_cache_eviction_and_prefetch_metrics() {
        let mut cache = SparseLruCache::new_memory(100);
        let k1 = BlockKey { container_idx: 0, block_idx: 1 };
        let k2 = BlockKey { container_idx: 0, block_idx: 2 };
        let k3 = BlockKey { container_idx: 0, block_idx: 3 };

        cache.insert(k1, vec![1u8; 40], true);
        cache.insert(k2, vec![2u8; 40], true);
        assert_eq!(cache.get(k1).unwrap().len(), 40);
        assert_eq!(cache.metrics.hits, 1);
        assert_eq!(cache.metrics.prefetch_hits, 1);

        // Inserting k3 (40B) must evict LRU (k2, since k1 was just touched!)
        cache.insert(k3, vec![3u8; 40], false);
        assert_eq!(cache.metrics.evictions, 1);
        assert!(cache.contains(k1));
        assert!(!cache.contains(k2));
        assert!(cache.contains(k3));
        assert!(cache.get(k2).is_none());
        assert_eq!(cache.metrics.misses, 1);
    }

    #[test]
    fn sparse_disk_cas_roundtrip() {
        let tmp = std::env::temp_dir().join("asa_client_stream_cas_test.bin");
        let mut cache = SparseLruCache::new_with_disk_cas(1024, &tmp).unwrap();
        let k = BlockKey { container_idx: 1, block_idx: 42 };
        let payload = b"UE5.8.3 IoStore block payload test".to_vec();
        cache.insert(k, payload.clone(), true);
        let got = cache.get(k).expect("disk CAS hit");
        assert_eq!(got, payload);
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn parse_real_ue583_utoc_and_stream_over_http() {
        if !Path::new(REAL_PAKS_DIR).exists() {
            return;
        }
        let containers = Arc::new(load_paks_dir(REAL_PAKS_DIR).expect("load real UE 5.8.3 paks"));
        assert!(containers.len() >= 12, "expected 12 .utoc containers");

        // Verify global.utoc & pakchunk11-WindowsServer.utoc exact v8 headers
        let global = containers.iter().find(|c| c.name == "global").unwrap();
        assert_eq!(global.header.version, 8);
        assert_eq!(global.header.compression_block_size, 65536);
        assert_eq!(global.header.entry_count, 1);

        let p11 = containers
            .iter()
            .find(|c| c.name == "pakchunk11-WindowsServer")
            .unwrap();
        assert_eq!(p11.header.version, 8);
        assert_eq!(p11.compression_methods.first().map(|s| s.as_str()), Some("Oodle"));
        assert_eq!(p11.files.len(), 1151);

        // Start real live HTTP server and verify exact byte-for-byte match vs direct disk read
        let srv = LiveIoStoreServer::start(
            containers.clone(),
            "127.0.0.1:0",
            WireCompression::AdaptiveZstd,
            0,
        )
        .expect("start server");
        let mut client = StreamHttpClient::connect(srv.addr).expect("connect");

        let p11_idx = containers.iter().position(|c| c.name == "pakchunk11-WindowsServer").unwrap();
        let (http_bytes, stat) = client.fetch_block(p11_idx, 0).expect("fetch block 0");
        let mut f = std::fs::File::open(&containers[p11_idx].ucas_path).unwrap();
        let disk_bytes = containers[p11_idx].read_raw_block(&mut f, 0).unwrap();
        assert_eq!(http_bytes, disk_bytes);
        assert_eq!(stat.raw_bytes, disk_bytes.len());

        // Verify HTTP 206 Range request (UE5 FOnDemandHttpIoDispatcher format)
        let blk = containers[p11_idx].compression_blocks[1];
        let (range_bytes, _) = client
            .fetch_ucas_range(p11_idx, blk.offset, blk.offset + blk.compressed_size as u64 - 1)
            .expect("fetch range");
        let disk_bytes_1 = containers[p11_idx].read_raw_block(&mut f, 1).unwrap();
        assert_eq!(range_bytes, disk_bytes_1);

        // Verify predictive prefetch eliminates frame stalls vs cold demand fetch
        let cells = build_island_wp_cells(&containers, 6);
        assert!(cells.len() >= 4, "expected real TheIsland WP cells, got {}", cells.len());
        let rep = run_traversal_experiment(srv.addr, &cells, 256 * 1024 * 1024, 0, 2, 4, 40)
            .expect("traversal");
        assert!(
            rep.hit_rate_pct > 95.0,
            "expected >95% hit rate with prefetch, got {:.2}%",
            rep.hit_rate_pct
        );

        srv.shutdown();
    }

    #[test]
    fn reject_bad_utoc_magic() {
        let tmp = std::env::temp_dir().join("bad_magic.utoc");
        std::fs::write(&tmp, [0u8; 200]).unwrap();
        let err = IoStoreContainer::open(&tmp).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(TOC_MAGIC.len(), 16);
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn persistent_disk_lru_survives_restart_evicts_and_compacts() {
        let dir = std::env::temp_dir().join(format!(
            "asa_persistent_lru_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);

        // Cap = 200 bytes, RAM budget = 100 bytes
        {
            let mut lru = PersistentDiskLru::open(&dir, 200, 100).unwrap();
            lru.insert("pakchunk99-Windows", 1, &[0x11u8; 80]).unwrap();
            lru.insert("pakchunk99-Windows", 2, &[0x22u8; 80]).unwrap();
            // Touch block 1 so block 2 becomes LRU
            assert_eq!(lru.get("pakchunk99-Windows", 1).unwrap(), vec![0x11u8; 80]);
            // Inserting block 3 (80B) must evict block 2 (80 + 80 + 80 > 200)
            lru.insert("pakchunk99-Windows", 3, &[0x33u8; 80]).unwrap();
            assert_eq!(lru.metrics.evictions, 1);
            assert!(lru.contains("pakchunk99-Windows", 1));
            assert!(!lru.contains("pakchunk99-Windows", 2));
            assert!(lru.contains("pakchunk99-Windows", 3));
            lru.compact().unwrap();
            assert_eq!(lru.metrics.compactions, 1);
            assert_eq!(lru.metrics.cas_file_bytes, 160);
            lru.flush_index().unwrap();
            let bin_bytes = std::fs::read(dir.join("lru_index.bin")).expect("lru_index.bin written");
            assert!(bin_bytes.len() > 48);
            assert_eq!(&bin_bytes[0..8], b"ASACAS01");
            assert_eq!(u32::from_le_bytes(bin_bytes[8..12].try_into().unwrap()), 1);
            assert_eq!(u32::from_le_bytes(bin_bytes[12..16].try_into().unwrap()), 2);
        }

        // Reopen from disk (simulates process restart) and verify warm disk hits with BLAKE3-160 check
        {
            let mut lru2 = PersistentDiskLru::open(&dir, 200, 100).unwrap();
            assert_eq!(lru2.metrics.restored_from_disk, 2);
            assert_eq!(lru2.get("pakchunk99-Windows", 1).unwrap(), vec![0x11u8; 80]);
            assert_eq!(lru2.get("pakchunk99-Windows", 3).unwrap(), vec![0x33u8; 80]);
            assert_eq!(lru2.metrics.disk_hits, 2);
            assert!(lru2.get("pakchunk99-Windows", 2).is_none());
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn coalesce_block_ranges_merges_adjacent_and_respects_gap_and_cap() {
        let blocks = vec![
            (0usize, 0u64, 100u32),
            (1, 112, 100),        // 12B alignment gap <= 64B -> merge
            (2, 1000, 100),       // 788B gap > 64B -> split
            (3, 1104, 100),       // 4B gap <= 64B -> merge with block 2
        ];
        let groups = coalesce_block_ranges(&blocks, 64, 1024);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].start, 0);
        assert_eq!(groups[0].end, 211);
        assert_eq!(groups[0].blocks.len(), 2);
        assert_eq!(groups[1].start, 1000);
        assert_eq!(groups[1].end, 1203);
        assert_eq!(groups[1].blocks.len(), 2);
    }

    #[test]
    fn proxy_origin_mode_populates_persistent_lru_and_survives_restart() {
        if !Path::new(REAL_PAKS_DIR).exists() {
            return;
        }
        let containers = Arc::new(load_paks_dir(REAL_PAKS_DIR).expect("load paks"));
        let p11_idx = containers
            .iter()
            .position(|c| c.name == "pakchunk11-WindowsServer")
            .unwrap();
        let p11 = &containers[p11_idx];

        // Start a mock upstream HTTP origin backed by local paks
        let origin_srv = LiveIoStoreServer::start(
            containers.clone(),
            "127.0.0.1:0",
            WireCompression::Passthrough,
            0,
        )
        .unwrap();
        let origin_url = format!("http://{}", origin_srv.addr);

        let cache_dir = std::env::temp_dir().join(format!(
            "asa_proxy_origin_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&cache_dir);

        // Compute multi-block range covering blocks 0..3
        let b0 = p11.compression_blocks[0];
        let b2 = p11.compression_blocks[2];
        let range_start = b0.offset;
        let range_end = b2.offset + b2.compressed_size as u64 - 1;

        // Read ground truth directly from disk
        let mut f = std::fs::File::open(&p11.ucas_path).unwrap();
        use std::io::{Read, Seek, SeekFrom};
        f.seek(SeekFrom::Start(range_start)).unwrap();
        let mut expected = vec![0u8; (range_end - range_start + 1) as usize];
        f.read_exact(&mut expected).unwrap();

        // Pass 1: Cold proxy fetch -> hits origin once (coalesced), populates persistent LRU
        {
            let cache = PersistentDiskLru::open(&cache_dir, 16 * 1024 * 1024, 4 * 1024 * 1024).unwrap();
            let origin_client = HttpOriginClient::new(&origin_url).unwrap();
            let proxy = Arc::new(ProxyBackend::new(origin_client, cache, true));
            let proxy_srv = LiveIoStoreServer::start_with_proxy(
                containers.clone(),
                "127.0.0.1:0",
                WireCompression::Passthrough,
                0,
                Some(proxy),
            )
            .unwrap();

            let mut client = StreamHttpClient::connect(proxy_srv.addr).unwrap();
            let (cold_bytes, _) = client.fetch_ucas_range(p11_idx, range_start, range_end).unwrap();
            assert_eq!(cold_bytes, expected);
            assert_eq!(proxy_srv.counters.origin_fetches.load(Ordering::Relaxed), 1);

            // Pass 2: Warm in-process fetch -> 0 extra origin fetches!
            let (warm_bytes, _) = client.fetch_ucas_range(p11_idx, range_start, range_end).unwrap();
            assert_eq!(warm_bytes, expected);
            assert_eq!(proxy_srv.counters.origin_fetches.load(Ordering::Relaxed), 1);
            assert!(proxy_srv.counters.cache_hits.load(Ordering::Relaxed) >= 3);

            proxy_srv.shutdown();
        }

        // Pass 3: Restart proxy against same cache_dir -> 0 origin fetches even after restart!
        {
            let cache = PersistentDiskLru::open(&cache_dir, 16 * 1024 * 1024, 4 * 1024 * 1024).unwrap();
            assert!(cache.metrics.restored_from_disk >= 3);
            let origin_client = HttpOriginClient::new(&origin_url).unwrap();
            let proxy = Arc::new(ProxyBackend::new(origin_client, cache, true));
            let proxy_srv = LiveIoStoreServer::start_with_proxy(
                containers.clone(),
                "127.0.0.1:0",
                WireCompression::Passthrough,
                0,
                Some(proxy),
            )
            .unwrap();

            let mut client = StreamHttpClient::connect(proxy_srv.addr).unwrap();
            let (restart_bytes, _) = client.fetch_ucas_range(p11_idx, range_start, range_end).unwrap();
            assert_eq!(restart_bytes, expected);
            assert_eq!(proxy_srv.counters.origin_fetches.load(Ordering::Relaxed), 0);
            proxy_srv.shutdown();
        }

        origin_srv.shutdown();
        let _ = std::fs::remove_dir_all(&cache_dir);
    }
}
