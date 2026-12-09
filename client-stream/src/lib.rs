pub mod bench;
pub mod cache;
pub mod prefetch;
pub mod server;
pub mod utoc;

#[cfg(test)]
mod tests {
    use crate::cache::{BlockKey, SparseLruCache};
    use crate::prefetch::{build_island_wp_cells, run_traversal_experiment};
    use crate::server::{LiveIoStoreServer, StreamHttpClient, WireCompression};
    use crate::utoc::{load_paks_dir, IoStoreContainer, TOC_MAGIC};
    use std::path::Path;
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
}
