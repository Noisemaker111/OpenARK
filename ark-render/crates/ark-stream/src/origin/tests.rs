use super::*;
use sha2::{Digest, Sha256};

#[test]
fn origin_server_and_client_bit_exact_sha256_dir_listing_and_hard_lru_cap() {
    let base = std::env::temp_dir().join(format!("ark-origin-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let root = base.join("ARK");
    let cache_dir = base.join("Cache");
    let sub_dir = root.join("ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps");
    fs::create_dir_all(&sub_dir).unwrap();

    // Create 3 files: small header, medium multi-block asset (~650 KiB), and incompressible noise (~400 KiB)
    let small: Vec<u8> = b"UE4_PACKAGE_HEADER_TEST_DATA".repeat(128);
    let mut medium = vec![0u8; 650 * 1024 + 37];
    for (i, b) in medium.iter_mut().enumerate() {
        *b = ((i.wrapping_mul(13) ^ (i >> 4)) & 0xff) as u8;
    }
    let mut noisy = vec![0u8; 400 * 1024];
    let mut rng: u64 = 0xfeed_face_cafe_1234;
    for b in &mut noisy {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        *b = (rng & 0xff) as u8;
    }

    fs::write(sub_dir.join("A1_Far_WIP.umap"), &medium).unwrap();
    fs::write(sub_dir.join("B2_Near_WIP.umap"), &noisy).unwrap();
    fs::write(root.join("ShooterGame/Content/PrimalEarth/Small.uasset"), &small).ok();
    fs::create_dir_all(root.join("ShooterGame/Content/PrimalEarth")).unwrap();
    fs::write(root.join("ShooterGame/Content/PrimalEarth/Small.uasset"), &small).unwrap();

    let idx = Arc::new(OriginIndex::scan(&root, true).unwrap());
    assert_eq!(idx.files.len(), 3);
    let mut srv = OriginServerHandle::start(idx, "127.0.0.1:0", NetProfile::LAN, 8 * 1024 * 1024).unwrap();

    // Hard 300 KiB disk cache cap (< total ~1.05 MiB streamed -> forces real disk LRU evictions!)
    let cap_bytes = 300 * 1024;
    let client = OriginClient::connect(OriginClientConfig {
        server_addr: srv.addr.to_string(),
        base_dir: Some(format!(r"{}\ShooterGame\Binaries\Win64", root.display())),
        disk_cache_dir: Some(cache_dir.clone()),
        max_ram_bytes: 4 * 1024 * 1024,
        max_disk_bytes: cap_bytes,
        read_ahead_blocks: 2,
        enable_bg_prefetch: true,
        ..Default::default()
    })
    .unwrap();

    // Verify FileExists, DirExists, FileSize, GetTimeStamp, and original-case IterateDirectory
    let rel_a1 = "../../../ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/A1_Far_WIP.umap";
    assert!(client.file_exists(rel_a1));
    assert!(client.dir_exists("../../../ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps"));
    assert_eq!(client.file_size(rel_a1), medium.len() as i64);
    assert!(client.get_timestamp(rel_a1).unwrap() > UE4_UNIX_EPOCH_TICKS);

    let children = client
        .list_dir("../../../ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps")
        .unwrap();
    let names: Vec<&str> = children.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, vec!["A1_Far_WIP.umap", "B2_Near_WIP.umap"]);

    // Stream all 3 files in 4 KiB UE4 slices and verify exact SHA-256 parity
    for (path, expected) in [
        (rel_a1, &medium[..]),
        ("../../../ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/B2_Near_WIP.umap", &noisy[..]),
        ("../../../ShooterGame/Content/PrimalEarth/Small.uasset", &small[..]),
    ] {
        let mut fh = client.open_read(path).unwrap();
        assert_eq!(fh.size(), expected.len() as i64);
        let mut got = Vec::with_capacity(expected.len());
        let mut buf = [0u8; 4096];
        while (fh.tell() as usize) < expected.len() {
            let rem = expected.len() - fh.tell() as usize;
            let n = rem.min(buf.len());
            assert!(fh.read(&mut buf[..n]));
            got.extend_from_slice(&buf[..n]);
        }
        assert!(!fh.read(&mut [0u8; 1]));
        assert_eq!(Sha256::digest(&got), Sha256::digest(expected));
    }

    // Verify strict disk LRU hard cap on real filesystem
    let on_fs = client.measure_disk_bytes_on_fs();
    assert!(
        on_fs <= cap_bytes as u64,
        "L2 disk cache exceeded cap: {on_fs} > {cap_bytes}"
    );
    let m = client.metrics();
    assert!(m.l2_evictions > 0, "expected real L2 disk evictions under 300 KiB cap");

    client.shutdown();
    srv.stop();
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn infers_theisland_grid_coordinates_and_map_group() {
    assert_eq!(
        infer_world_xy("shootergame/seekfreecontent/maps/theislandsubmaps/a1_far_wip.umap"),
        Some((-300_000, -300_000))
    );
    assert_eq!(
        infer_world_xy("shootergame/seekfreecontent/maps/theislandsubmaps/d4_near_wip.umap"),
        Some((300_000, 300_000))
    );
    assert_eq!(
        map_group_from_path("shootergame/seekfreecontent/maps/theisland.umap").as_deref(),
        Some("theisland")
    );
    assert_eq!(
        map_group_from_path("shootergame/seekfreecontent/maps/theislandsubmaps/a1_far_wip.umap").as_deref(),
        Some("theisland")
    );
    assert_eq!(
        map_group_from_path("shootergame/seekfreecontent/maps/genesis2/gen2.umap").as_deref(),
        Some("gen2")
    );
    assert_eq!(
        map_group_from_path("shootergame/content/maps/mainmenu.umap"),
        None
    );
}

fn make_test_corpus(root: &Path) -> Vec<(String, Vec<u8>)> {
    let sub_dir = root.join("ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps");
    let content_dir = root.join("ShooterGame/Content/PrimalEarth");
    fs::create_dir_all(&sub_dir).unwrap();
    fs::create_dir_all(&content_dir).unwrap();

    let small: Vec<u8> = b"UE4_PACKAGE_HEADER_PERSIST_TEST".repeat(128);
    let mut medium = vec![0u8; 320 * 1024 + 91];
    for (i, b) in medium.iter_mut().enumerate() {
        *b = ((i.wrapping_mul(29) ^ (i >> 3)) & 0xff) as u8;
    }
    let mut noisy = vec![0u8; 256 * 1024 + 17];
    let mut rng: u64 = 0x1234_5678_9abc_def1;
    for b in &mut noisy {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        *b = (rng & 0xff) as u8;
    }

    fs::write(sub_dir.join("A1_Far_WIP.umap"), &medium).unwrap();
    fs::write(sub_dir.join("B2_Near_WIP.umap"), &noisy).unwrap();
    fs::write(content_dir.join("Small.uasset"), &small).unwrap();

    vec![
        ("ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/A1_Far_WIP.umap".into(), medium),
        ("ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/B2_Near_WIP.umap".into(), noisy),
        ("ShooterGame/Content/PrimalEarth/Small.uasset".into(), small),
    ]
}

fn read_all_4k(client: &Arc<OriginClient>, path: &str) -> Vec<u8> {
    let mut fh = client.open_read(path).expect("missing virtual file");
    let expected_len = fh.size() as usize;
    let mut out = Vec::with_capacity(expected_len);
    let mut buf = [0u8; 4096];
    while (fh.tell() as usize) < expected_len {
        let rem = expected_len - fh.tell() as usize;
        let n = rem.min(buf.len());
        assert!(fh.read(&mut buf[..n]), "read failed for {path} at {}", fh.tell());
        out.extend_from_slice(&buf[..n]);
    }
    assert!(!fh.read(&mut [0u8; 1]));
    out
}

#[test]
fn persistent_l2_ring_index_reloads_100pct_warm_hit_zero_origin_fetches_and_enforces_cap() {
    let base = std::env::temp_dir().join(format!("ark-l2-persist-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let root = base.join("ARK");
    let cache_dir = base.join("L2Cache");
    let corpus = make_test_corpus(&root);

    let idx = Arc::new(OriginIndex::scan(&root, true).unwrap());
    let mut srv1 = OriginServerHandle::start(Arc::clone(&idx), "127.0.0.1:0", NetProfile::LAN, 4 * 1024 * 1024).unwrap();

    // Run 1 (cold): stream full corpus into a 2 MiB L2 cap, persist index on shutdown.
    let cap_full = 2 * 1024 * 1024;
    {
        let c1 = OriginClient::connect(OriginClientConfig {
            server_addr: srv1.addr.to_string(),
            disk_cache_dir: Some(cache_dir.clone()),
            max_ram_bytes: 4 * 1024 * 1024,
            max_disk_bytes: cap_full,
            read_ahead_blocks: 2,
            enable_bg_prefetch: false,
            ..Default::default()
        })
        .unwrap();
        for (path, expected) in &corpus {
            let got = read_all_4k(&c1, path);
            assert_eq!(Sha256::digest(&got), Sha256::digest(expected));
        }
        assert!(c1.measure_disk_bytes_on_fs() <= cap_full as u64);
        c1.shutdown();
    }
    assert!(cache_dir.join(L2_INDEX_FILE_NAME).exists(), "ark-stream-l2.idx must be persisted");
    assert!(cache_dir.join(L2_RING_FILE_NAME).exists(), "ark-stream-l2.bin must exist");
    srv1.stop();

    // Run 2 (simulated fresh process restart against a fresh OriginServer):
    // Expect 100% warm cache hit rate, ZERO origin block fetches, and bit-exact SHA-256!
    let idx2 = Arc::new(OriginIndex::scan(&root, true).unwrap());
    let mut srv2 = OriginServerHandle::start(idx2, "127.0.0.1:0", NetProfile::LAN, 4 * 1024 * 1024).unwrap();
    {
        let c2 = OriginClient::connect(OriginClientConfig {
            server_addr: srv2.addr.to_string(),
            disk_cache_dir: Some(cache_dir.clone()),
            max_ram_bytes: 4 * 1024 * 1024,
            // Growing the allowance must not invalidate a warm installation.
            max_disk_bytes: cap_full * 4,
            read_ahead_blocks: 2,
            enable_bg_prefetch: false,
            ..Default::default()
        })
        .unwrap();
        let pre = c2.metrics();
        assert!(pre.l2_restored_blocks >= 10, "expected persisted L2 blocks, got {}", pre.l2_restored_blocks);
        assert_eq!(pre.l2_corrupt_recoveries, 0);

        for (path, expected) in &corpus {
            let got = read_all_4k(&c2, path);
            assert_eq!(Sha256::digest(&got), Sha256::digest(expected));
        }
        let m2 = c2.metrics();
        assert_eq!(m2.net_misses, 0, "warm restart must have 0 net misses");
        assert_eq!(m2.hit_rate_pct(), 100.0, "warm restart must hit 100% cache");
        assert!(m2.l2_disk_hits >= 10, "must serve persisted blocks from L2 disk");
        assert_eq!(
            srv2.stats.blocks_sent.load(Ordering::Relaxed),
            0,
            "warm restart must perform ZERO origin block fetches"
        );
        assert!(c2.measure_disk_bytes_on_fs() <= cap_full as u64);
        c2.shutdown();
    }

    // Run 3: Shrinking hard disk cap below existing ring size cleanly resets & enforces new cap.
    let small_cap = 160 * 1024;
    {
        let c3 = OriginClient::connect(OriginClientConfig {
            server_addr: srv2.addr.to_string(),
            disk_cache_dir: Some(cache_dir.clone()),
            max_ram_bytes: 4 * 1024 * 1024,
            max_disk_bytes: small_cap,
            read_ahead_blocks: 0,
            enable_bg_prefetch: false,
            ..Default::default()
        })
        .unwrap();
        for (path, expected) in &corpus {
            let got = read_all_4k(&c3, path);
            assert_eq!(Sha256::digest(&got), Sha256::digest(expected));
        }
        let on_fs = c3.measure_disk_bytes_on_fs();
        assert!(on_fs <= small_cap as u64, "hard cap violated: {on_fs} > {small_cap}");
        c3.shutdown();
    }

    srv2.stop();
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn corrupt_l2_index_recovers_cleanly_without_dropping_reads() {
    let base = std::env::temp_dir().join(format!("ark-l2-corrupt-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let root = base.join("ARK");
    let cache_dir = base.join("L2Cache");
    let corpus = make_test_corpus(&root);

    let idx = Arc::new(OriginIndex::scan(&root, true).unwrap());
    let mut srv = OriginServerHandle::start(idx, "127.0.0.1:0", NetProfile::LAN, 4 * 1024 * 1024).unwrap();

    let cap = 2 * 1024 * 1024;
    // Seed valid L2 index first.
    {
        let c = OriginClient::connect(OriginClientConfig {
            server_addr: srv.addr.to_string(),
            disk_cache_dir: Some(cache_dir.clone()),
            max_ram_bytes: 4 * 1024 * 1024,
            max_disk_bytes: cap,
            read_ahead_blocks: 0,
            enable_bg_prefetch: false,
            ..Default::default()
        })
        .unwrap();
        let got = read_all_4k(&c, &corpus[0].0);
        assert_eq!(Sha256::digest(&got), Sha256::digest(&corpus[0].1));
        c.shutdown();
    }

    let idx_path = cache_dir.join(L2_INDEX_FILE_NAME);

    // Corrupt mode A: single-bit flip in index body (SHA-256 mismatch)
    {
        let mut raw = fs::read(&idx_path).unwrap();
        let last = raw.len() - 1;
        raw[last] ^= 0x04;
        fs::write(&idx_path, &raw).unwrap();

        let c = OriginClient::connect(OriginClientConfig {
            server_addr: srv.addr.to_string(),
            disk_cache_dir: Some(cache_dir.clone()),
            max_ram_bytes: 4 * 1024 * 1024,
            max_disk_bytes: cap,
            read_ahead_blocks: 0,
            enable_bg_prefetch: false,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(c.metrics().l2_corrupt_recoveries, 1);
        assert_eq!(c.metrics().l2_restored_blocks, 0);
        let got = read_all_4k(&c, &corpus[0].0);
        assert_eq!(Sha256::digest(&got), Sha256::digest(&corpus[0].1));
        c.shutdown();
    }

    // Corrupt mode B: truncated garbage index
    {
        fs::write(&idx_path, b"BADMAGIC_TRUNCATED").unwrap();
        let c = OriginClient::connect(OriginClientConfig {
            server_addr: srv.addr.to_string(),
            disk_cache_dir: Some(cache_dir.clone()),
            max_ram_bytes: 4 * 1024 * 1024,
            max_disk_bytes: cap,
            read_ahead_blocks: 0,
            enable_bg_prefetch: false,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(c.metrics().l2_corrupt_recoveries, 1);
        let got = read_all_4k(&c, &corpus[1].0);
        assert_eq!(Sha256::digest(&got), Sha256::digest(&corpus[1].1));
        c.shutdown();
    }

    srv.stop();
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn tcp_auto_reconnects_after_mid_stream_server_restart_with_zero_dropped_reads() {
    let base = std::env::temp_dir().join(format!("ark-tcp-reconnect-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let root = base.join("ARK");
    let sub_dir = root.join("ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps");
    fs::create_dir_all(&sub_dir).unwrap();

    // 768 KiB multi-block payload (12 distinct 64 KiB blocks)
    let payload: Vec<u8> = (0usize..(768 * 1024 + 55))
        .map(|i| ((i.wrapping_mul(37) ^ (i >> 6)) & 0xff) as u8)
        .collect();
    fs::write(sub_dir.join("A1_Reconnect.umap"), &payload).unwrap();

    let idx = Arc::new(OriginIndex::scan(&root, true).unwrap());
    let mut srv1 = OriginServerHandle::start(Arc::clone(&idx), "127.0.0.1:0", NetProfile::LAN, 4 * 1024 * 1024).unwrap();
    let bound_addr = srv1.addr;

    let client = OriginClient::connect(OriginClientConfig {
        server_addr: bound_addr.to_string(),
        disk_cache_dir: None,
        max_ram_bytes: 4 * 1024 * 1024,
        max_disk_bytes: 0,
        read_ahead_blocks: 0, // force distinct RPCs across halves
        enable_bg_prefetch: false,
        retry_policy: RetryPolicy {
            max_retries: 6,
            initial_backoff_ms: 40,
            max_backoff_ms: 400,
            connect_timeout: Duration::from_secs(2),
            io_timeout: Duration::from_secs(5),
        },
        ..Default::default()
    })
    .unwrap();

    let path = "ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/A1_Reconnect.umap";
    let mut fh = client.open_read(path).unwrap();
    let first_half = 256 * 1024usize;
    let mut got = vec![0u8; payload.len()];
    assert!(fh.read(&mut got[..first_half]));

    // Kill the server completely mid-stream (breaks the persistent TCP socket!).
    srv1.stop();

    // Restart a brand-new server on the exact same port 90 ms later while the client is retrying!
    let idx_bg = Arc::clone(&idx);
    let restart_thread = thread::spawn(move || {
        thread::sleep(Duration::from_millis(90));
        OriginServerHandle::start(idx_bg, &bound_addr.to_string(), NetProfile::LAN, 4 * 1024 * 1024)
            .expect("failed to restart origin server on same port")
    });

    // Continue reading the rest of the file in 16 KiB slices -> MUST transparently reconnect with ZERO dropped reads!
    let mut pos = first_half;
    while pos < payload.len() {
        let n = (payload.len() - pos).min(16 * 1024);
        assert!(
            fh.read(&mut got[pos..pos + n]),
            "read dropped at offset {pos} during mid-stream server restart!"
        );
        pos += n;
    }
    assert_eq!(Sha256::digest(&got), Sha256::digest(&payload));

    let m = client.metrics();
    assert!(
        m.tcp_reconnects >= 1,
        "expected >=1 automatic TCP reconnect, got {}",
        m.tcp_reconnects
    );

    let mut srv2 = restart_thread.join().unwrap();
    client.shutdown();
    srv2.stop();
    let _ = fs::remove_dir_all(&base);
}

struct MockTexWireDecoder;
impl TexWireDecoder for MockTexWireDecoder {
    fn decode_to_raw(
        &self,
        codec: WireCodec,
        wire_bytes: &[u8],
        raw_len: usize,
        meta: &TexWireMeta,
    ) -> io::Result<Vec<u8>> {
        assert_eq!(codec, WireCodec::TexWireHybridVl);
        assert_eq!(meta.pixel_format, TexWirePixelFormat::Bc5);
        assert_eq!(meta.role, TexWireRole::NormalBc5);
        let mut out = zstd_decompress_bytes(wire_bytes)?;
        for b in &mut out {
            *b ^= 0x5A;
        }
        if out.len() != raw_len {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "len mismatch"));
        }
        Ok(out)
    }
}

#[test]
fn http_206_range_origin_client_bit_exact_parity_and_texwire_envelope() {
    use crate::http_origin::HttpOriginServerHandle;

    let base = std::env::temp_dir().join(format!("ark-http-range-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let root = base.join("ARK");
    let cache_dir = base.join("HttpL2Cache");
    let mut corpus = make_test_corpus(&root);

    // Add a real-sized Texture2D placeholder whose R2 object is served as an `ark-texwire` ChunkEnvelope!
    let tex_rel = "ShooterGame/Content/PrimalEarth/T_Rex_N.uasset";
    let tex_raw: Vec<u8> = (0usize..(128 * 1024))
        .map(|i| ((i.wrapping_mul(11) ^ (i >> 2)) & 0xff) as u8)
        .collect();
    fs::write(root.join(tex_rel), &tex_raw).unwrap();

    let tex_transformed: Vec<u8> = tex_raw.iter().map(|b| b ^ 0x5A).collect();
    let tex_wire = zstd_compress_bytes(&tex_transformed, DEFAULT_ZSTD_LEVEL).unwrap();
    let tex_env = ChunkEnvelope {
        codec: WireCodec::TexWireHybridVl,
        raw_len: tex_raw.len() as u32,
        texwire: Some(TexWireMeta {
            pixel_format: TexWirePixelFormat::Bc5,
            role: TexWireRole::NormalBc5,
            mip_index: 0,
            width: 512,
            height: 256,
            is_residual: false,
            has_active_alpha: false,
        }),
        wire_bytes: tex_wire,
    };
    let mut envelopes = HashMap::new();
    envelopes.insert(tex_rel.to_ascii_lowercase(), tex_env);

    let idx = Arc::new(OriginIndex::scan(&root, true).unwrap());
    let mut http_srv = HttpOriginServerHandle::start_with_envelopes(idx, "127.0.0.1:0", envelopes).unwrap();

    let cap = 2 * 1024 * 1024;
    {
        let client = OriginClient::connect(OriginClientConfig {
            server_addr: http_srv.url.clone(),
            disk_cache_dir: Some(cache_dir.clone()),
            max_ram_bytes: 4 * 1024 * 1024,
            max_disk_bytes: cap,
            read_ahead_blocks: 4,
            enable_bg_prefetch: false,
            texwire_decoder: Some(Arc::new(MockTexWireDecoder)),
            ..Default::default()
        })
        .unwrap();

        // 1) Bit-exact HTTP 206 Range parity for regular multi-block assets
        for (path, expected) in &corpus {
            let got = read_all_4k(&client, path);
            assert_eq!(Sha256::digest(&got), Sha256::digest(expected));
        }
        // Random Seek + SeekFromEnd on HTTP Range asset
        let mut fh = client.open_read(&corpus[0].0).unwrap();
        assert!(fh.seek_from_end(-2048));
        let mut tail = vec![0u8; 2048];
        assert!(fh.read(&mut tail));
        assert_eq!(tail, corpus[0].1[corpus[0].1.len() - 2048..]);

        // 2) `ark-texwire` ChunkEnvelope decode + bit-exact parity
        let got_tex = read_all_4k(&client, tex_rel);
        assert_eq!(Sha256::digest(&got_tex), Sha256::digest(&tex_raw));

        let m = client.metrics();
        assert!(http_srv.stats.range_206_requests.load(Ordering::Relaxed) >= 3);
        assert!(m.http_range_requests >= 4);
        assert_eq!(m.texwire_decoded_blocks, 1);
        client.shutdown();
    }

    // 3) Restart HTTP client against same cache dir -> 100% warm L2 hit, 0 new HTTP Range GETs!
    corpus.push((tex_rel.to_string(), tex_raw));
    let before_reqs = http_srv.stats.requests.load(Ordering::Relaxed);
    {
        let client2 = OriginClient::connect(OriginClientConfig {
            server_addr: http_srv.url.clone(),
            disk_cache_dir: Some(cache_dir.clone()),
            max_ram_bytes: 4 * 1024 * 1024,
            max_disk_bytes: cap,
            read_ahead_blocks: 4,
            enable_bg_prefetch: false,
            texwire_decoder: Some(Arc::new(MockTexWireDecoder)),
            ..Default::default()
        })
        .unwrap();
        for (path, expected) in &corpus {
            let got = read_all_4k(&client2, path);
            assert_eq!(Sha256::digest(&got), Sha256::digest(expected));
        }
        let m2 = client2.metrics();
        assert_eq!(m2.net_misses, 0);
        assert_eq!(m2.hit_rate_pct(), 100.0);
        assert_eq!(m2.http_range_requests, 0);
        // Only the catalog + one `/healthz` capability probe on connect, 0 block range requests!
        assert_eq!(http_srv.stats.requests.load(Ordering::Relaxed), before_reqs + 2);
        client2.shutdown();
    }

    http_srv.stop();
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn production_http_origin_serves_zstd_blocks_with_bit_exact_parity_and_range_fallback() {
    use crate::http_serve::{HttpServeConfig, HttpServeHandle};

    let base = std::env::temp_dir().join(format!("ark-http-blocks-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let root = base.join("ARK");
    let corpus = make_test_corpus(&root);
    let idx = Arc::new(OriginIndex::scan(&root, true).unwrap());
    let mut srv = HttpServeHandle::start(Arc::clone(&idx), "127.0.0.1:0", HttpServeConfig::default()).unwrap();

    let client = OriginClient::connect(OriginClientConfig {
        server_addr: srv.url.clone(),
        max_ram_bytes: 4 * 1024 * 1024,
        max_disk_bytes: 0,
        read_ahead_blocks: 4,
        enable_bg_prefetch: false,
        ..Default::default()
    })
    .unwrap();
    for (path, expected) in &corpus {
        let got = read_all_4k(&client, path);
        assert_eq!(Sha256::digest(&got), Sha256::digest(expected), "{path}");
    }
    let m = client.metrics();
    let blocks_reqs = srv.stats.blocks_requests.load(Ordering::Relaxed);
    assert!(blocks_reqs >= 3, "client must use /v1/blocks, got {blocks_reqs}");
    assert_eq!(srv.stats.range_206_requests.load(Ordering::Relaxed), 0, "no Range fallback needed");
    // The patterned 320 KiB umap compresses; Zstd blocks cut wire below raw.
    assert!(m.wire_bytes_fetched < m.raw_bytes_fetched, "wire {} raw {}", m.wire_bytes_fetched, m.raw_bytes_fetched);
    let raw = srv.stats.blocks_raw_bytes.load(Ordering::Relaxed);
    let wire = srv.stats.blocks_wire_bytes.load(Ordering::Relaxed);
    assert!(raw > 0 && wire < raw);
    client.shutdown();

    // A static mirror never advertises blocks: the same client falls back to pure 206 Range.
    let mut mirror = HttpServeHandle::start(Arc::clone(&idx), "127.0.0.1:0", HttpServeConfig::static_mirror()).unwrap();
    let fp = catalog_fingerprint(&idx.files);
    let url = HttpOriginUrl::parse(&mirror.url).unwrap();
    // One transport per origin: a keep-alive transport pins its socket to the first host it dials.
    let mirror_t = Http1KeepAliveTransport::new(RetryPolicy::default(), Arc::new(AtomicBool::new(false)));
    assert_eq!(probe_blocks_caps(&url, &mirror_t, fp), None);
    let t = Http1KeepAliveTransport::new(RetryPolicy::default(), Arc::new(AtomicBool::new(false)));
    let prod_url = HttpOriginUrl::parse(&srv.url).unwrap();
    assert_eq!(probe_blocks_caps(&prod_url, &t, fp), Some(BlocksCaps { fp, max_blocks: 64 }));
    assert_eq!(probe_blocks_caps(&prod_url, &t, fp ^ 1), None, "fingerprint mismatch disables blocks");

    // A stale fingerprint gets 409 and `fetch_http_run` silently falls back to Range.
    let reqs = AtomicU64::new(0);
    let meta = &idx.files[0];
    let stale = BlocksCaps { fp: fp ^ 1, max_blocks: 64 };
    let got = fetch_http_run(&prod_url, &t, Some(stale), meta, 0, 0, &reqs).unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(reqs.load(Ordering::Relaxed), 2, "one 409 then one Range GET");
    assert_eq!(srv.stats.range_206_requests.load(Ordering::Relaxed), 1);

    mirror.stop();
    srv.stop();
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn default_keeps_downloads() {
    assert_eq!(OriginClientConfig::default().max_disk_bytes, KEEP_DOWNLOADS_BYTES);
}

/// Finite-cap regression: a handle opened before its blocks are evicted keeps
/// reading bit-exact bytes (re-fetched from origin), the on-disk ring stays
/// within cap, and the persisted index reloads cleanly after evictions.
#[test]
fn live_handle_survives_l2_eviction_refetches_bit_exact_and_index_reloads() {
    let base = std::env::temp_dir().join(format!("ark-origin-evict-refetch-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let root = base.join("ARK");
    let cache_dir = base.join("Cache");
    let content = root.join("ShooterGame/Content/PrimalEarth");
    fs::create_dir_all(&content).unwrap();

    let noise = |seed: u64, len: usize| {
        let mut rng = seed;
        (0..len)
            .map(|_| {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                (rng & 0xff) as u8
            })
            .collect::<Vec<u8>>()
    };
    let a_data = noise(0xa11ce, 3 * 1024 * 1024);
    // B alone exceeds the 4 MiB RAM floor, so streaming it evicts A from L1 too.
    let b_data = noise(0xb0b, 5 * 1024 * 1024);
    fs::write(content.join("A.uasset"), &a_data).unwrap();
    fs::write(content.join("B.uasset"), &b_data).unwrap();

    let idx = Arc::new(OriginIndex::scan(&root, true).unwrap());
    let mut srv = OriginServerHandle::start(idx, "127.0.0.1:0", NetProfile::LAN, 8 * 1024 * 1024).unwrap();
    let cap = 1024 * 1024;
    let connect = |c: &Path| {
        OriginClient::connect(OriginClientConfig {
            server_addr: srv.addr.to_string(),
            disk_cache_dir: Some(c.to_path_buf()),
            max_ram_bytes: 4 * 1024 * 1024,
            max_disk_bytes: cap,
            read_ahead_blocks: 0,
            enable_bg_prefetch: false,
            ..Default::default()
        })
        .unwrap()
    };

    let client = connect(&cache_dir);
    let mut ha = client.open_read("ShooterGame/Content/PrimalEarth/A.uasset").unwrap();
    let mut first = vec![0u8; ORIGIN_BLOCK_SIZE];
    assert!(ha.read(&mut first));
    assert_eq!(first.as_slice(), &a_data[..ORIGIN_BLOCK_SIZE]);

    // Stream B fully: A's oldest blocks leave both RAM (LRU) and the L2 ring (FIFO).
    let got_b = read_all_4k(&client, "ShooterGame/Content/PrimalEarth/B.uasset");
    assert_eq!(Sha256::digest(&got_b), Sha256::digest(&b_data));
    let m = client.metrics();
    assert!(m.l2_evictions > 0, "expected L2 evictions under the 1 MiB cap");
    assert!(client.measure_disk_bytes_on_fs() <= cap as u64, "ring file exceeded cap");
    let misses_before = m.net_misses;

    // The still-open A handle re-reads its first block bit-exact via re-fetch.
    assert!(ha.seek(0));
    let mut again = vec![0u8; ORIGIN_BLOCK_SIZE];
    assert!(ha.read(&mut again));
    assert_eq!(again.as_slice(), &a_data[..ORIGIN_BLOCK_SIZE]);
    assert!(
        client.metrics().net_misses > misses_before,
        "evicted block must be re-fetched from origin, not served stale"
    );
    drop(ha);
    client.shutdown();

    // Index persisted after evictions reloads cleanly under the same cap.
    let client2 = connect(&cache_dir);
    let pre = client2.metrics();
    assert!(pre.l2_restored_blocks > 0, "expected restored blocks after evictions");
    assert_eq!(pre.l2_corrupt_recoveries, 0);
    let got_b2 = read_all_4k(&client2, "ShooterGame/Content/PrimalEarth/B.uasset");
    assert_eq!(Sha256::digest(&got_b2), Sha256::digest(&b_data));
    assert!(client2.measure_disk_bytes_on_fs() <= cap as u64);
    client2.shutdown();

    srv.stop();
    let _ = fs::remove_dir_all(&base);
}

/// A disk snapshot taken before newer inserts still loads its exact bytes
/// after older ring entries are evicted; the flushed index reopens valid.
#[test]
fn disk_snapshot_survives_eviction_of_older_ring_entries() {
    let dir = std::env::temp_dir().join(format!("ark-ring-snapshot-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let cap = 256 * 1024; // exactly four 64 KiB wire blocks
    let fp = 0x5eed_1234;
    let noise_block = |seed: u64| {
        let mut rng = seed;
        (0..ORIGIN_BLOCK_SIZE)
            .map(|_| {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                (rng & 0xff) as u8
            })
            .collect::<Vec<u8>>()
    };
    let put = |c: &mut BlockLruCache, key: u64, seed: u64| {
        let raw = noise_block(seed);
        let (wire, codec) = compress_block_with(&raw, WireCodec::Lz4).unwrap();
        c.put_decompressed(key, Arc::new(raw), &wire, codec, false).unwrap();
    };

    let mut c = BlockLruCache::open_with_fingerprint(Some(dir.clone()), 4 * 1024 * 1024, cap, fp).unwrap();
    for k in 1..=4u64 {
        put(&mut c, k, 0x1000 + k);
    }
    // Force the disk path, then snapshot the newest (back-of-ring) entry.
    c.ram.clear();
    c.ram_lru.clear();
    c.ram_bytes = 0;
    let snap = c.snapshot_block(4).expect("key 4 is on disk");
    let (sfile, soff, swlen, sraw_len, scodec) = match &snap {
        BlockSnapshot::Disk { file, offset, wire_len, raw_len, codec, .. } => {
            (Arc::clone(file), *offset, *wire_len, *raw_len, *codec)
        }
        BlockSnapshot::Ram(_) => panic!("ram was cleared; expected a disk snapshot"),
    };

    // Two newer blocks wrap the ring and evict the two oldest entries.
    put(&mut c, 5, 0x1005);
    put(&mut c, 6, 0x1006);
    assert!(c.l2_evictions >= 2, "expected FIFO evictions, got {}", c.l2_evictions);
    assert!(!c.contains_any(1) && !c.contains_any(2), "oldest entries must be gone");
    assert!(c.measure_disk_bytes_on_fs() <= cap as u64, "ring file exceeded cap");

    // The in-flight snapshot still loads its exact original bytes.
    let loaded = BlockLruCache::load_disk_snapshot(&sfile, soff, swlen, sraw_len, scodec).unwrap();
    assert_eq!(loaded.as_slice(), noise_block(0x1004).as_slice());

    c.flush_index().unwrap();
    drop(c);

    // Reopen: index written after evictions is valid and still within cap.
    let mut c2 = BlockLruCache::open_with_fingerprint(Some(dir.clone()), 4 * 1024 * 1024, cap, fp).unwrap();
    assert_eq!(c2.l2_corrupt_recoveries, 0);
    assert!(c2.l2_restored_blocks > 0);
    assert!(!c2.contains_any(1));
    let got = c2.get(4).unwrap().expect("key 4 restored from disk");
    assert_eq!(got.as_slice(), noise_block(0x1004).as_slice());
    assert!(c2.measure_disk_bytes_on_fs() <= cap as u64);
    drop(c2);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn all_13_maps_and_workshop_mods_stream_discover_and_resolve_sublevels() {
    let base = std::env::temp_dir().join(format!("ark-origin-all13-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let root = base.join("ARK");

    // Build synthetic files representing every one of the 13 official maps + Workshop mod + .sm4 dead weight
    let map_entries: &[(&str, &str, &str)] = &[
        ("TheIsland", "ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/TheIsland.umap", "ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/A1_Near_WIP.umap"),
        ("TheCenter", "ShooterGame/Content/Mods/TheCenter/TheCenter.umap", "ShooterGame/Content/Mods/TheCenter/TheCenter_A2_Near.umap"),
        ("ScorchedEarth_P", "ShooterGame/Content/Maps/ScorchedEarth/ScorchedEarth_P.umap", "ShooterGame/Content/Maps/ScorchedEarth/SE_B2_Near.umap"),
        ("Ragnarok", "ShooterGame/SeekFreeContent/Mods/Ragnarok/Ragnarok.umap", "ShooterGame/SeekFreeContent/Mods/Ragnarok/Ragnarok_G5_UW_Near_1.umap"),
        ("Aberration_P", "ShooterGame/SeekFreeContent/Maps/Aberration/Aberration_P.umap", "ShooterGame/SeekFreeContent/Maps/Aberration/AB_A1_Near.umap"),
        ("Extinction", "ShooterGame/SeekFreeContent/Maps/Extinction/Extinction.umap", "ShooterGame/SeekFreeContent/Maps/Extinction/A3_Near.umap"),
        ("Valguero_P", "ShooterGame/Content/Mods/Valguero/Valguero_P.umap", "ShooterGame/Content/Mods/Valguero/Valguero_C2_Near.umap"),
        ("Genesis", "ShooterGame/SeekFreeContent/Maps/Genesis/Genesis.umap", "ShooterGame/SeekFreeContent/Maps/Genesis/A1_Near_Lunar.umap"),
        ("CrystalIsles", "ShooterGame/Content/Mods/CrystalIsles/CrystalIsles.umap", "ShooterGame/Content/Mods/CrystalIsles/CI_A4_Far.umap"),
        ("Gen2", "ShooterGame/SeekFreeContent/Maps/Genesis2/Gen2.umap", "ShooterGame/SeekFreeContent/Maps/Genesis2/A10_Near_Eden_2.umap"),
        ("LostIsland", "ShooterGame/Content/Mods/LostIsland/LostIsland.umap", "ShooterGame/Content/Mods/LostIsland/LI_B1_Near.umap"),
        ("Fjordur", "ShooterGame/SeekFreeContent/Mods/FjordurOfficial/Fjordur.umap", "ShooterGame/SeekFreeContent/Mods/FjordurOfficial/FJ_A2_Near.umap"),
        ("Aquatica", "ShooterGame/SeekFreeContent/Maps/Abyss/Aquatica.umap", "ShooterGame/SeekFreeContent/Maps/Abyss/AQ_A5_Near.umap"),
    ];

    for (idx, (_, main_p, sub_p)) in map_entries.iter().enumerate() {
        for p in [main_p, sub_p] {
            let full = root.join(p);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(&full, vec![(idx as u8).wrapping_add(0x21); 8192]).unwrap();
        }
        // Add a dead DX10 .sm4 next to each map that must be excluded by skip_sm4=true.
        let sm4 = root.join(format!("{sub_p}.sm4"));
        fs::write(sm4, b"DEAD_SM4_DX10").unwrap();
    }
    // Add a Workshop mod descriptor + mod assets.
    let mod_dir = root.join("ShooterGame/Content/Mods/1404697612");
    fs::create_dir_all(&mod_dir).unwrap();
    fs::write(root.join("ShooterGame/Content/Mods/1404697612.mod"), b"MODDESC_1404697612").unwrap();
    fs::write(mod_dir.join("mod.info"), b"MODINFO").unwrap();
    fs::write(mod_dir.join("PrimalGameData_BP_Mod.uasset"), vec![0x55u8; 4096]).unwrap();

    let idx = Arc::new(OriginIndex::scan(&root, true).unwrap());
    let mut srv = OriginServerHandle::start(idx, "127.0.0.1:0", NetProfile::LAN, 4 * 1024 * 1024).unwrap();
    let base_dir = format!(r"{}\ShooterGame\Binaries\Win64", root.display());
    let client = OriginClient::connect(OriginClientConfig {
        server_addr: srv.addr.to_string(),
        base_dir: Some(base_dir),
        disk_cache_dir: None,
        max_ram_bytes: 8 * 1024 * 1024,
        max_disk_bytes: 0,
        read_ahead_blocks: 0,
        enable_bg_prefetch: false,
        ..Default::default()
    })
    .unwrap();

    // 1) Every single one of the 13 maps resolves via UE4 package name, relative path, extended \\?\C:\ path,
    //    has >=1 spatial sublevel candidate, excludes .sm4, and reads bit-exact!
    for &(pkg, main_p, sub_p) in map_entries {
        let rel = format!("../../../{main_p}");
        assert!(client.file_exists(&rel), "missing {pkg} via {rel}");
        let ext = format!("\\\\?\\C:\\ARK\\{}", sub_p.replace('/', "\\"));
        assert!(client.file_exists(&ext), "missing {pkg} via extended path {ext}");
        assert!(!client.file_exists(&format!("../../../{sub_p}.sm4")), ".sm4 must be excluded for {pkg}");

        let cands = client.sublevel_candidates(pkg);
        assert_eq!(cands.len(), 1, "expected 1 spatial sublevel candidate for {pkg}, got {}", cands.len());
        let got = read_all_4k(&client, &rel);
        assert_eq!(got.len(), 8192);
    }

    // 2) Directory listing on Content/Mods discovers both official DLC map dirs AND numeric Workshop .mod descriptors!
    let mods_children = client.list_dir("../../../ShooterGame/Content/Mods").unwrap();
    assert!(mods_children.iter().any(|c| c.name == "1404697612.mod" && !c.is_dir));
    assert!(mods_children.iter().any(|c| c.name == "1404697612" && c.is_dir));
    assert!(mods_children.iter().any(|c| c.name == "TheCenter" && c.is_dir));
    assert!(mods_children.iter().any(|c| c.name == "Valguero" && c.is_dir));
    assert!(mods_children.iter().any(|c| c.name == "CrystalIsles" && c.is_dir));
    assert!(mods_children.iter().any(|c| c.name == "LostIsland" && c.is_dir));

    // 3) Workshop mod prefetch queues descriptor + mod.info + tiny uassets cleanly
    assert!(client.prefetch_mod_ids(&[1_404_697_612]) >= 3);

    client.shutdown();
    srv.stop();
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn repeated_spatial_hint_does_not_redownload_cached_blocks() {
    let base = std::env::temp_dir().join(format!("ark-spatial-dedup-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let root = base.join("ARK");
    let sub_dir = root.join("ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps");
    fs::create_dir_all(&sub_dir).unwrap();
    // A1_Far_WIP -> world_xy (-300_000, -300_000); >2 blocks to prove 2-block/file cap.
    let payload: Vec<u8> = (0usize..(256 * 1024 + 7))
        .map(|i| ((i.wrapping_mul(17) ^ (i >> 5)) & 0xff) as u8)
        .collect();
    fs::write(sub_dir.join("A1_Far_WIP.umap"), &payload).unwrap();
    let idx = Arc::new(OriginIndex::scan(&root, true).unwrap());
    let fid = idx.files[0].file_id;
    assert_eq!(idx.files[0].world_xy, Some((-300_000, -300_000)));
    let mut srv = OriginServerHandle::start(Arc::clone(&idx), "127.0.0.1:0", NetProfile::LAN, 4 * 1024 * 1024).unwrap();
    let client = OriginClient::connect(OriginClientConfig {
        server_addr: srv.addr.to_string(),
        disk_cache_dir: None,
        max_ram_bytes: 4 * 1024 * 1024,
        max_disk_bytes: 0,
        read_ahead_blocks: 0,
        enable_bg_prefetch: true,
        ..Default::default()
    })
    .unwrap();
    let cached = |c: &Arc<OriginClient>| {
        let cache = c.cache.lock().unwrap();
        cache.contains_any(block_key(fid, 0)) && cache.contains_any(block_key(fid, 1))
    };
    let wait_cached = |c: &Arc<OriginClient>| {
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(5) {
            if cached(c) { return true; }
            thread::sleep(Duration::from_millis(10));
        }
        cached(c)
    };

    // Hint 1: downloads nearest 2 blocks (server cap) in background.
    client.enqueue_spatial_hint(-300_000, -300_000, 0, 0, 1_000, 64, "theisland".into());
    assert!(wait_cached(&client), "first spatial hint must prefetch blocks 0-1");
    let sent1 = srv.stats.blocks_sent.load(Ordering::Relaxed);
    assert_eq!(sent1, 2, "first hint must send exactly 2 blocks, got {sent1}");

    // Hint 2 (same position, as tick_spatial_prefetch re-sends ~every 2s): must send 0.
    let wire1 = srv.stats.wire_bytes_sent.load(Ordering::Relaxed);
    client.enqueue_spatial_hint(-300_000, -300_000, 0, 0, 1_000, 64, "theisland".into());
    // A trailing seven-byte block is a FIFO barrier for the background worker.
    client.enqueue_prefetch_blocks(vec![(fid, 4)]);
    let deadline = Instant::now() + Duration::from_secs(5);
    // Server accounting follows socket flush, so the client can finish first.
    while !client.cache.lock().unwrap().contains_any(block_key(fid, 4))
        || srv.stats.wire_bytes_sent.load(Ordering::Relaxed) < wire1 + 7
        || srv.stats.blocks_sent.load(Ordering::Relaxed) < sent1 + 1
    {
        assert!(Instant::now() < deadline, "background queue did not drain");
        thread::yield_now();
    }
    assert_eq!(srv.stats.blocks_sent.load(Ordering::Relaxed), sent1 + 1,
        "repeated spatial hint re-downloaded cached blocks");
    assert_eq!(srv.stats.wire_bytes_sent.load(Ordering::Relaxed), wire1 + 7);

    // Parity: prefetched blocks serve exact bytes.
    let mut fh = client.open_read("ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/A1_Far_WIP.umap").unwrap();
    let mut head = vec![0u8; 128 * 1024];
    assert!(fh.read(&mut head));
    assert_eq!(head, payload[..128 * 1024]);

    client.shutdown();
    srv.stop();
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn l2_grown_cap_reopen_preserves_blocks_shrink_and_bad_catalog_fail_closed() {
    // Real-disk BlockLruCache reopen with NO server/network: growth must keep indexed
    // blocks written under the old (exactly filled) ring cap; shrink, wrong catalog
    // fingerprint, and a corrupt index must all fail closed (restore 0, recover 1).
    let base = std::env::temp_dir().join(format!("ark-l2-grow-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let dir = base.join("L2Cache");
    let fp = 0x1122_3344_5566_7788u64;
    let blk = 32 * 1024usize;
    let old_cap = 8 * blk; // ring exactly full after seeding: bin_len == ring_write_pos == old_cap
    let grown_cap = 32 * blk;
    let raw_block = |i: u32| -> Vec<u8> {
        (0..blk).map(|j| ((i.wrapping_mul(131) + (j as u32).wrapping_mul(17) + ((j >> 5) as u32)) & 0xff) as u8).collect()
    };
    let put = |c: &mut BlockLruCache, i: u32| {
        let raw = raw_block(i);
        c.put_decompressed(block_key(7, i), Arc::new(raw.clone()), &raw, WireCodec::Raw, false).unwrap();
    };
    let get = |c: &mut BlockLruCache, i: u32| c.get(block_key(7, i)).unwrap().map(|v| (*v).clone());

    // Seed under the old cap and checkpoint.
    {
        let mut c = BlockLruCache::open_with_fingerprint(Some(dir.clone()), 4 * 1024 * 1024, old_cap, fp).unwrap();
        for i in 0..8 { put(&mut c, i); }
        c.flush_index().unwrap();
        assert_eq!(c.measure_disk_bytes_on_fs(), old_cap as u64);
    }
    // Growth reopen: every block restored from disk, bit-exact, served as L2 hits.
    {
        let mut c = BlockLruCache::open_with_fingerprint(Some(dir.clone()), 4 * 1024 * 1024, grown_cap, fp).unwrap();
        assert_eq!(c.l2_restored_blocks, 8);
        assert_eq!(c.l2_corrupt_recoveries, 0);
        for i in 0..8 { assert_eq!(get(&mut c, i), Some(raw_block(i)), "grown reopen lost block {i}"); }
        assert_eq!(c.l2_disk_hits, 8);
        // Writes now extend past the old cap instead of wrapping/evicting.
        for i in 8..10 { put(&mut c, i); }
        c.flush_index().unwrap();
        assert_eq!(c.measure_disk_bytes_on_fs(), (10 * blk) as u64);
    }
    {
        let mut c = BlockLruCache::open_with_fingerprint(Some(dir.clone()), 4 * 1024 * 1024, grown_cap, fp).unwrap();
        assert_eq!(c.l2_restored_blocks, 10);
        assert_eq!(c.l2_corrupt_recoveries, 0);
        for i in 0..10 { assert_eq!(get(&mut c, i), Some(raw_block(i)), "post-growth block {i}"); }
    }
    // Shrink below the on-disk ring length: fail closed, reseed for the next phases.
    {
        let mut c = BlockLruCache::open_with_fingerprint(Some(dir.clone()), 4 * 1024 * 1024, 2 * blk, fp).unwrap();
        assert_eq!(c.l2_restored_blocks, 0);
        assert_eq!(c.l2_corrupt_recoveries, 1);
        assert_eq!(get(&mut c, 0), None);
        put(&mut c, 0);
        c.flush_index().unwrap();
    }
    // Wrong catalog fingerprint at the grown cap: fail closed.
    {
        let mut c = BlockLruCache::open_with_fingerprint(Some(dir.clone()), 4 * 1024 * 1024, grown_cap, fp ^ 1).unwrap();
        assert_eq!(c.l2_restored_blocks, 0);
        assert_eq!(c.l2_corrupt_recoveries, 1);
        assert_eq!(get(&mut c, 0), None);
        put(&mut c, 0);
        c.flush_index().unwrap();
    }
    // Corrupt index (SHA mismatch) at the grown cap: fail closed.
    {
        let idx_path = dir.join(L2_INDEX_FILE_NAME);
        let mut raw = fs::read(&idx_path).unwrap();
        let last = raw.len() - 1;
        raw[last] ^= 0x04;
        fs::write(&idx_path, &raw).unwrap();
        let mut c = BlockLruCache::open_with_fingerprint(Some(dir.clone()), 4 * 1024 * 1024, grown_cap, fp).unwrap();
        assert_eq!(c.l2_restored_blocks, 0);
        assert_eq!(c.l2_corrupt_recoveries, 1);
        assert_eq!(get(&mut c, 0), None);
    }
    let _ = fs::remove_dir_all(&base);
}

#[test]
#[ignore = "checkpoint cost probe: cargo test -p ark-stream --lib l2_checkpoint_cost -- --ignored --nocapture"]
fn l2_checkpoint_cost_grows_with_entry_count() {
    let base = std::env::temp_dir().join(format!("ark-l2-ckpt-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let dir = base.join("L2Cache");
    let raw = vec![0xA5u8; 1024];
    let mut c = BlockLruCache::open_with_fingerprint(Some(dir.clone()), 4 * 1024 * 1024, 64 * 1024 * 1024, 1).unwrap();
    let mut inserted = 0u32;
    for target in [1_024u32, 4_096, 16_384, 32_768] {
        while inserted < target {
            c.put_decompressed(block_key(9, inserted), Arc::new(raw.clone()), &raw, WireCodec::Raw, false).unwrap();
            inserted += 1;
        }
        let mut times = [0.0_f64; 11];
        for elapsed in &mut times {
            let t0 = Instant::now();
            c.flush_index().unwrap();
            *elapsed = t0.elapsed().as_secs_f64() * 1000.0;
        }
        times.sort_by(f64::total_cmp);
        let idx_bytes = fs::metadata(dir.join(L2_INDEX_FILE_NAME)).unwrap().len();
        eprintln!("checkpoint entries={target} disk_bytes={} idx_bytes={idx_bytes} median_ms={:.3} max_ms={:.3}",
            c.disk_bytes, times[5], times[10]);
    }
    drop(c);
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn keep_all_appends_after_wrapped_data_and_restores_every_block() {
    let dir = std::env::temp_dir().join(format!("keep-all-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let open = |limit| BlockLruCache::open_with_fingerprint(Some(dir.clone()), 0, limit, 123).unwrap();
    let put = |c: &mut BlockLruCache, i: u8| {
        let raw = vec![i; 1024];
        c.put_decompressed(i as u64, Arc::new(raw.clone()), &raw, WireCodec::Raw, false).unwrap();
    };
    {
        let mut c = open(4096);
        for i in 0..5 { put(&mut c, i); }
        c.flush_index().unwrap();
    }
    {
        let mut c = open(KEEP_DOWNLOADS_BYTES);
        assert_eq!(c.l2_restored_blocks, 4);
        for i in 5..100 { put(&mut c, i); }
        assert_eq!(c.l2_evictions, 0);
        assert_eq!(c.ring_write_pos, 99 * 1024);
        c.flush_index().unwrap();
    }
    let mut c = open(KEEP_DOWNLOADS_BYTES);
    assert_eq!(c.l2_restored_blocks, 99);
    for i in 1..100 {
        assert_eq!(c.get(i).unwrap().unwrap().as_slice(), &[i as u8; 1024]);
    }
    drop(c);
    fs::remove_dir_all(dir).unwrap();
}

/// The unpack-to-disk workers read every loaded file in full; the Tiny panel must not show
/// that as the game loading (Jon, Dec 14 2026: the panel sat over the world "downloading").
#[test]
fn background_reads_stay_out_of_the_games_live_counters() {
    let base = std::env::temp_dir().join(format!("ark-bg-read-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let corpus = make_test_corpus(&base.join("ARK"));
    let idx = Arc::new(OriginIndex::scan(&base.join("ARK"), true).unwrap());
    let mut srv = OriginServerHandle::start(idx, "127.0.0.1:0", NetProfile::LAN, 4 * 1024 * 1024).unwrap();
    let client = OriginClient::connect(OriginClientConfig {
        server_addr: srv.addr.to_string(),
        max_ram_bytes: 4 * 1024 * 1024,
        max_disk_bytes: 0,
        read_ahead_blocks: 0,
        enable_bg_prefetch: false,
        ..Default::default()
    })
    .unwrap();
    let (umap, bytes) = &corpus[0];
    let before = client.live_counters();
    let mut fh = client.open_read_background(umap).expect("background open");
    let mut got = vec![0u8; bytes.len()];
    assert!(fh.read(&mut got));
    assert_eq!(&got, bytes, "background reads return the same bytes");
    let after = client.live_counters();
    assert_eq!((after.raw_bytes_served, after.files_opened, after.umap_opens), (before.raw_bytes_served, before.files_opened, before.umap_opens));
    assert_eq!(client.last_opened_path(), None, "the newest-path line shows only the game's opens");
    assert_eq!(after.background_from_origin, bytes.len() as u64, "fetched blocks are counted apart");

    // The game's own read of the same file counts as served (now from the cache).
    assert_eq!(read_all_4k(&client, umap), *bytes);
    let game = client.live_counters();
    assert_eq!((game.raw_bytes_served, game.umap_opens), (bytes.len() as u64, 1));
    assert_eq!(game.background_from_origin, bytes.len() as u64);
    client.shutdown();
    srv.stop();
    let _ = fs::remove_dir_all(&base);
}
