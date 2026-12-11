pub mod bench;
pub mod cache;
pub mod config;
pub mod daemon;
pub mod origin;
pub mod prefetch;
pub mod readahead;
pub mod readahead_bench;
pub mod server;
pub mod sidecar;
pub mod utoc;

/// Real slim-install `.utoc` (no `.ucas` on disk) and a real session's LRU index, used by the
/// readahead proofs when present. Override with `ASA_PAK99_UTOC` / `ASA_STREAM_LRU_INDEX`.
pub const DEFAULT_PAK99_UTOC: &str = r"C:\Program Files (x86)\Steam\steamapps\common\ARK Survival Ascended\ShooterGame\Content\Paks\pakchunk99-Windows.utoc";
pub const DEFAULT_STREAM_LRU_INDEX: &str = r"C:\Users\Jk101\asa-server\stream-cache\lru_index.json";

#[cfg(test)]
mod tests {
    use crate::cache::{BlockKey, PersistentDiskLru, SparseLruCache};
    use crate::origin::{HttpOriginClient, coalesce_block_ranges};
    use crate::prefetch::{build_island_wp_cells, run_traversal_experiment};
    use crate::readahead::{ContainerLayout, ReadaheadConfig, replay_offline};
    use crate::readahead_bench::{
        LINK_BYTES_PER_S, READ_WINDOW_BYTES, STEAM_CDN_STREAM_BYTES_PER_S, SimOrigin, TraceBenchConfig,
        load_lru_trace_windows, run_trace_bench, windows_to_block_reads,
    };
    use crate::server::{LiveIoStoreServer, ProxyBackend, StreamHttpClient, WireCompression};
    use crate::utoc::{IoStoreContainer, TOC_MAGIC, load_paks_dir};
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    const REAL_PAKS_DIR: &str = r"C:\Users\Jk101\asa-server\server\ShooterGame\Content\Paks";

    #[test]
    fn sparse_lru_cache_eviction_and_prefetch_metrics() {
        let mut cache = SparseLruCache::new_memory(100);
        let k1 = BlockKey {
            container_idx: 0,
            block_idx: 1,
        };
        let k2 = BlockKey {
            container_idx: 0,
            block_idx: 2,
        };
        let k3 = BlockKey {
            container_idx: 0,
            block_idx: 3,
        };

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
        let k = BlockKey {
            container_idx: 1,
            block_idx: 42,
        };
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
        let srv = LiveIoStoreServer::start(containers.clone(), "127.0.0.1:0", WireCompression::AdaptiveZstd, 0)
            .expect("start server");
        let mut client = StreamHttpClient::connect(srv.addr).expect("connect");

        let p11_idx = containers
            .iter()
            .position(|c| c.name == "pakchunk11-WindowsServer")
            .unwrap();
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
        assert!(
            cells.len() >= 4,
            "expected real TheIsland WP cells, got {}",
            cells.len()
        );
        let rep = run_traversal_experiment(srv.addr, &cells, 256 * 1024 * 1024, 0, 2, 4, 40).expect("traversal");
        assert!(
            rep.hit_rate_pct > 95.0,
            "expected >95% hit rate with prefetch, got {:.2}%",
            rep.hit_rate_pct
        );

        srv.shutdown();
    }

    fn real_trace_inputs() -> Option<(IoStoreContainer, Vec<u64>)> {
        let utoc = std::env::var("ASA_PAK99_UTOC").unwrap_or_else(|_| crate::DEFAULT_PAK99_UTOC.into());
        let idx = std::env::var("ASA_STREAM_LRU_INDEX").unwrap_or_else(|_| crate::DEFAULT_STREAM_LRU_INDEX.into());
        if !Path::new(&utoc).exists() || !Path::new(&idx).exists() {
            eprintln!("skip: real pakchunk99 utoc or stream-cache lru_index.json not present");
            return None;
        }
        let c = IoStoreContainer::open(&utoc).expect("open pakchunk99 utoc");
        let windows = load_lru_trace_windows(Path::new(&idx), &c).expect("load real trace");
        Some((c, windows))
    }

    #[test]
    fn real_session_trace_offline_predictor_coverage_and_usefulness() {
        let Some((c, windows)) = real_trace_inputs() else {
            return;
        };
        let layout = ContainerLayout::build(&c);
        let reads = windows_to_block_reads(&c, &windows);
        // Window-level shape of the real trace (what any client-side predictor can see coming).
        let plus_one = windows.windows(2).filter(|w| w[1] == w[0] + 1).count();
        println!(
            "TRACE_SHAPE reads={} plus_one_transitions={:.1}%",
            windows.len(),
            plus_one as f64 * 100.0 / (windows.len() - 1) as f64
        );
        // Ground truth the predictor has to learn: P(next read is the next window | run length so far).
        let mut by_run = [(0u32, 0u32); 6];
        let mut run = 1usize;
        for i in 0..windows.len() - 1 {
            let next = windows[i + 1] == windows[i] + 1;
            by_run[run.min(5)].0 += 1;
            by_run[run.min(5)].1 += next as u32;
            run = if next { run + 1 } else { 1 };
        }
        for (k, v) in by_run.iter().enumerate().skip(1) {
            println!(
                "P_NEXT after_run_len>={k}: {:.1}% of {}",
                v.1 as f64 * 100.0 / v.0.max(1) as f64,
                v.0
            );
        }
        let variants: Vec<(&str, ReadaheadConfig)> = vec![
            ("default", ReadaheadConfig::default()),
            (
                "theta_0.5",
                ReadaheadConfig {
                    continue_threshold: 0.5,
                    ..Default::default()
                },
            ),
            (
                "theta_0.55",
                ReadaheadConfig {
                    continue_threshold: 0.55,
                    ..Default::default()
                },
            ),
            (
                "theta_0.6",
                ReadaheadConfig {
                    continue_threshold: 0.6,
                    ..Default::default()
                },
            ),
            (
                "theta_0.7",
                ReadaheadConfig {
                    continue_threshold: 0.7,
                    ..Default::default()
                },
            ),
        ];
        let mut default_report = None;
        for (name, cfg) in variants {
            let t0 = std::time::Instant::now();
            let r = replay_offline(&layout, &reads, cfg);
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            println!(
                "OFFLINE_REPLAY {name} {} ({ms:.1} ms)",
                serde_json::to_string(&r).unwrap()
            );
            if name.starts_with("default") {
                default_report = Some(r);
            }
        }
        let r = default_report.unwrap();
        assert!(reads.len() > 1000, "real trace too short: {}", reads.len());
        assert!(r.usefulness_pct >= 70.0, "{r:?}");
        assert!(r.covered_reads_pct >= 50.0, "{r:?}");
    }

    /// The proof: the same real cold-traversal demand trace through the full proxy over a 25 ms RTT origin
    /// at measured Steam CDN bandwidth, with readahead off vs on, bit-exact both ways.
    #[test]
    fn real_trace_25ms_rtt_cold_traversal_readahead_cuts_demand_stall() {
        let Some((c, windows)) = real_trace_inputs() else {
            return;
        };
        let containers = Arc::new(vec![c]);
        // Stratified sample of the whole session: one contiguous 60-read segment from each quarter, so the
        // sample has the session's own mix of jumps, short assets and bulk streams.
        let (segs, seg) = (4usize, 60usize);
        let stride = windows.len() / segs;
        let in_sample = |i: usize| (i % stride) < seg && i / stride < segs;
        let slice: Vec<u64> = (0..segs)
            .flat_map(|k| windows[k * stride..k * stride + seg].iter().copied())
            .collect();
        // "Previous session": learn the hazard on everything except the sampled segments (held out), the
        // way the proxy starts from the `readahead_hazard.json` its last session persisted.
        let train: Vec<u64> = windows
            .iter()
            .enumerate()
            .filter(|(i, _)| !in_sample(*i))
            .map(|(_, w)| *w)
            .collect();
        let hazard = replay_offline(
            &ContainerLayout::build(&containers[0]),
            &windows_to_block_reads(&containers[0], &train),
            ReadaheadConfig::default(),
        )
        .hazard;
        println!("HELD_OUT_HAZARD {hazard:?}");
        let plus_one = slice.windows(2).filter(|w| w[1] == w[0] + 1).count();
        println!(
            "SAMPLE reads={} plus_one={:.1}% (session 63.2%)",
            slice.len(),
            plus_one as f64 * 100.0 / (slice.len() - 1) as f64
        );
        let base = TraceBenchConfig {
            rtt: Duration::from_millis(25),
            stream_bytes_per_s: STEAM_CDN_STREAM_BYTES_PER_S,
            link_bytes_per_s: LINK_BYTES_PER_S,
            consume: Duration::from_micros(250),
            cache_cap_bytes: 256 * 1024 * 1024,
            readahead: None,
        };
        let cold = run_trace_bench(containers.clone(), &slice, &base).expect("cold run");
        let ra_cfg = TraceBenchConfig {
            readahead: Some(ReadaheadConfig {
                hazard_seed: Some(hazard),
                ..Default::default()
            }),
            ..base.clone()
        };
        let warm = run_trace_bench(containers.clone(), &slice, &ra_cfg).expect("readahead run");
        // Same trace under a tight LRU cap: prefetch must never push the cache past its bound.
        let tight_cap = 24 * 1024 * 1024u64;
        let tight = run_trace_bench(
            containers,
            &slice,
            &TraceBenchConfig {
                cache_cap_bytes: tight_cap,
                ..ra_cfg
            },
        )
        .expect("tight-cap run");
        for (label, r) in [("cold", &cold), ("readahead", &warm), ("readahead_tight_cap", &tight)] {
            println!("TRACE_BENCH {label} {}", serde_json::to_string(r).unwrap());
            crate::bench::emit_stage(
                "readahead-trace",
                &format!("{label}_rtt25"),
                r.wall_ms,
                r.origin_bytes,
                r.demand_bytes,
                r.reads as u64,
            );
        }

        assert!(cold.parity_ok && warm.parity_ok && tight.parity_ok, "byte parity");
        assert_eq!(cold.origin_duplicate_bytes, 0, "cold path refetched bytes");
        assert_eq!(
            warm.origin_duplicate_bytes, 0,
            "prefetch and demand fetched the same bytes twice"
        );
        assert!(cold.stall_p50_ms >= 25.0, "cold reads must pay the RTT: {cold:?}");
        // Predictable (sequential) reads: the round trip disappears.
        assert!(
            warm.seq_stall_p50_ms * 10.0 <= cold.seq_stall_p50_ms,
            "seq p50 {warm:?} vs {cold:?}"
        );
        assert!(
            warm.stall_mean_ms * 1.5 <= cold.stall_mean_ms,
            "mean {warm:?} vs {cold:?}"
        );
        assert!(warm.stall_p50_ms < cold.stall_p50_ms, "p50 {warm:?} vs {cold:?}");
        assert!(
            warm.reads_stalled_over_5ms * 4 <= cold.reads_stalled_over_5ms * 3,
            "stalled reads {warm:?} vs {cold:?}"
        );
        // Unpredictable jumps still pay one round trip; demand priority keeps them from getting slower.
        assert!(
            warm.stall_p95_ms <= cold.stall_p95_ms * 1.15,
            "p95 {warm:?} vs {cold:?}"
        );
        assert!(warm.settled_usefulness_pct >= 70.0, "usefulness {warm:?}");
        assert!(tight.cache_used_bytes <= tight_cap, "{tight:?}");
        assert!(
            tight.cache_file_bytes <= tight_cap + tight_cap / 5 + 64 * 1024,
            "{tight:?}"
        );
        assert!(tight.cache_evictions > 0, "tight cap run must actually evict");
    }

    #[test]
    fn concurrent_demand_reads_of_one_window_hit_origin_once() {
        let Some((c, windows)) = real_trace_inputs() else {
            return;
        };
        let containers = Arc::new(vec![c]);
        let origin = SimOrigin::start(Duration::from_millis(25), 1e9, 1e9).unwrap();
        let dir = std::env::temp_dir().join(format!("asa_single_flight_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lru = PersistentDiskLru::open(&dir, 64 << 20, 16 << 20).unwrap();
        let oc = HttpOriginClient::new(&format!("http://{}", origin.addr)).unwrap();
        let proxy = Arc::new(ProxyBackend::new(oc, lru, true));
        let srv = LiveIoStoreServer::start_with_proxy(
            containers.clone(),
            "127.0.0.1:0",
            WireCompression::Passthrough,
            0,
            Some(proxy.clone()),
        )
        .unwrap();
        let start = windows[0] * READ_WINDOW_BYTES;
        let end = start + READ_WINDOW_BYTES - 1;
        let addr = srv.addr;
        let handles: Vec<_> = (0..8)
            .map(|_| {
                std::thread::spawn(move || {
                    let mut cl = StreamHttpClient::connect(addr).unwrap();
                    cl.fetch_ucas_range(0, start, end).unwrap().0
                })
            })
            .collect();
        let bodies: Vec<Vec<u8>> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert!(bodies.windows(2).all(|w| w[0] == w[1]));
        assert_eq!(origin.duplicate_bytes.load(Ordering::Relaxed), 0);
        assert!(proxy.counters.demand_joined_demand.load(Ordering::Relaxed) > 0);
        srv.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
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
        let dir = std::env::temp_dir().join(format!("asa_persistent_lru_test_{}", std::process::id()));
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
            (1, 112, 100),  // 12B alignment gap <= 64B -> merge
            (2, 1000, 100), // 788B gap > 64B -> split
            (3, 1104, 100), // 4B gap <= 64B -> merge with block 2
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
        let origin_srv =
            LiveIoStoreServer::start(containers.clone(), "127.0.0.1:0", WireCompression::Passthrough, 0).unwrap();
        let origin_url = format!("http://{}", origin_srv.addr);

        let cache_dir = std::env::temp_dir().join(format!("asa_proxy_origin_test_{}", std::process::id()));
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
