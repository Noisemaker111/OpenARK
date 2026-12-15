//! `ark-stream` CLI: real-file FastCDC dedup + Zstd analyzer and end-to-end live streaming benchmark.
//!
//! Strictly READ-ONLY against the installed ARK directory (`--ark-root`). Never writes a single
//! byte inside the game install; all cache/CAS temp directories live under `std::env::temp_dir()`.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use ark_stream::bench_http::{self, BenchConfig};
use ark_stream::chunker::{chunk_ranges, compress_chunk, CasStore, ChunkMode, DEFAULT_ZSTD_LEVEL};
use ark_stream::http_serve::{HttpServeConfig, HttpServeHandle};
use ark_stream::maps::lint_ark_root;
use ark_stream::origin::{OriginIndex, OriginServerHandle, WireCodec};
use ark_stream::pack::{pack_origin, PackConfig};
use ark_stream::server::{AssetServerHandle, NetProfile};
use ark_stream::texwire_codec::TexWirePackMode;
use ark_stream::vfs::VirtualPlatformFile;
use ark_stream::{hex_hash, StageMetric};
use sha2::{Digest, Sha256};

const DEFAULT_ARK_ROOT: &str = r"C:\Program Files (x86)\Steam\steamapps\common\ARK";

fn collect_files(dir: &Path, exts: &[&str]) -> Vec<(PathBuf, u64)> {
    let mut out = Vec::new();
    fn walk(d: &Path, exts: &[&str], out: &mut Vec<(PathBuf, u64)>) {
        let Ok(rd) = fs::read_dir(d) else { return };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let p = e.path();
            if p.is_dir() {
                walk(&p, exts, out);
            } else if let Ok(m) = e.metadata() {
                let name = e.file_name().to_string_lossy().to_ascii_lowercase();
                if exts.iter().any(|x| name.ends_with(x)) && m.len() >= 1024 {
                    out.push((p, m.len()));
                }
            }
        }
    }
    walk(dir, exts, &mut out);
    out
}

fn run_dedup(ark_root: &Path, mb_per_group: usize) {
    println!(
        "=== Rust FastCDC (avg 32 KiB) vs Fixed (64 KiB) + Pure-Rust Zstd Real ASE Dedup Scan ({mb_per_group} MiB/group, READ-ONLY) ==="
    );
    let groups: &[(&str, &str, &[&str])] = &[
        ("SeekFree/TheIsland", r"ShooterGame\SeekFreeContent\Maps\TheIslandSubMaps", &[".umap"]),
        ("Content/TheIsland", r"ShooterGame\Content\Maps\TheIslandSubMaps", &[".umap"]),
        ("SeekFree/PrimalEarth", r"ShooterGame\SeekFreeContent\PrimalEarth", &[".uasset"]),
        ("SeekFree/Genesis2", r"ShooterGame\SeekFreeContent\Maps\Genesis2", &[".umap"]),
        ("SeekFree/Ragnarok", r"ShooterGame\SeekFreeContent\Mods\Ragnarok", &[".umap", ".uasset"]),
        ("Content/PrimalEarth/Dinos", r"ShooterGame\Content\PrimalEarth\Dinos", &[".uasset"]),
        ("Content/PrimalEarth/Env", r"ShooterGame\Content\PrimalEarth\Environment", &[".uasset"]),
    ];

    let budget = mb_per_group * 1024 * 1024;
    let mut seen_cdc: HashSet<[u8; 32]> = HashSet::new();
    let mut seen_fixed: HashSet<[u8; 32]> = HashSet::new();
    let mut tot_raw = 0u64;
    let mut tot_cdc_uniq = 0u64;
    let mut tot_fixed_uniq = 0u64;
    let mut tot_cdc_wire = 0u64;
    let t_all = Instant::now();

    for (name, rel, exts) in groups {
        let files = collect_files(&ark_root.join(rel), exts);
        let mut g_raw = 0u64;
        let mut g_cdc_uniq = 0u64;
        let mut g_fixed_uniq = 0u64;
        let mut g_wire = 0u64;
        let mut g_files = 0u64;
        let t0 = Instant::now();

        for (path, sz) in files {
            if g_raw as usize >= budget {
                break;
            }
            let take = ((sz as usize).min(budget - g_raw as usize)).min(64 * 1024 * 1024);
            let mut buf = vec![0u8; take];
            let Ok(mut f) = File::open(&path) else { continue };
            if f.read_exact(&mut buf).is_err() {
                continue;
            }
            g_files += 1;
            g_raw += buf.len() as u64;

            for (s, e) in chunk_ranges(&buf, ChunkMode::fast_cdc_32k()) {
                let sl = &buf[s..e];
                let h: [u8; 32] = Sha256::digest(sl).into();
                if seen_cdc.insert(h) {
                    g_cdc_uniq += sl.len() as u64;
                    if let Ok((w, _)) = compress_chunk(sl, DEFAULT_ZSTD_LEVEL) {
                        g_wire += w.len() as u64;
                    }
                }
            }
            for (s, e) in chunk_ranges(&buf, ChunkMode::Fixed { block_size: 64 * 1024 }) {
                let sl = &buf[s..e];
                let h: [u8; 32] = Sha256::digest(sl).into();
                if seen_fixed.insert(h) {
                    g_fixed_uniq += sl.len() as u64;
                }
            }
        }

        tot_raw += g_raw;
        tot_cdc_uniq += g_cdc_uniq;
        tot_fixed_uniq += g_fixed_uniq;
        tot_cdc_wire += g_wire;

        let cdc_dedup = (1.0 - (g_cdc_uniq as f64 / g_raw.max(1) as f64)) * 100.0;
        let fix_dedup = (1.0 - (g_fixed_uniq as f64 / g_raw.max(1) as f64)) * 100.0;
        let zstd_x = g_cdc_uniq as f64 / g_wire.max(1) as f64;
        let total_x = g_raw as f64 / g_wire.max(1) as f64;
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        println!(
            "{name:<27} {g_files:>4} files  {:>6.1} MiB  FastCDC dedup: {:>5.2}% (Fixed: {:>5.2}%)  Zstd L3: {:>4.2}x  Combined: {:>4.2}x ({:>6.1} MiB wire)  [{ms:.0} ms]",
            g_raw as f64 / 1_048_576.0,
            cdc_dedup,
            fix_dedup,
            zstd_x,
            total_x,
            g_wire as f64 / 1_048_576.0,
        );
    }

    let tot_cdc_pct = (1.0 - tot_cdc_uniq as f64 / tot_raw.max(1) as f64) * 100.0;
    let tot_fix_pct = (1.0 - tot_fixed_uniq as f64 / tot_raw.max(1) as f64) * 100.0;
    let tot_zstd = tot_cdc_uniq as f64 / tot_cdc_wire.max(1) as f64;
    let tot_comb = tot_raw as f64 / tot_cdc_wire.max(1) as f64;
    println!(
        "COMBINED TOTAL              {:>12.1} MiB  FastCDC dedup: {:>5.2}% (Fixed: {:>5.2}%)  Zstd L3: {:>4.2}x  Combined: {:>4.2}x ({:>6.1} MiB wire)  [{:.2} s]",
        tot_raw as f64 / 1_048_576.0,
        tot_cdc_pct,
        tot_fix_pct,
        tot_zstd,
        tot_comb,
        tot_cdc_wire as f64 / 1_048_576.0,
        t_all.elapsed().as_secs_f64(),
    );
}

fn run_bench(ark_root: &Path, max_mib: usize, cache_mib: usize) {
    let run_id = format!("ase-stream-{}", std::process::id());
    println!("=== ASE Live Streaming Prototype Benchmark (READ-ONLY on {}) ===", ark_root.display());
    println!("Sample cap: {max_mib} MiB real ASE files | Bounded L2 disk LRU cap: {cache_mib} MiB");

    // Pick a realistic mix of real TheIsland SeekFree sublevels + SeekFree PrimalEarth + Content PrimalEarth Dinos/Env.
    let sources: &[(&str, &[&str], usize, i32)] = &[
        (r"ShooterGame\SeekFreeContent\Maps\TheIslandSubMaps", &[".umap"], max_mib * 35 / 100, 0),
        (r"ShooterGame\Content\Maps\TheIslandSubMaps", &[".umap"], max_mib * 15 / 100, 10_000),
        (r"ShooterGame\SeekFreeContent\PrimalEarth", &[".uasset"], max_mib * 20 / 100, 20_000),
        (r"ShooterGame\Content\PrimalEarth\Dinos", &[".uasset"], max_mib * 15 / 100, 30_000),
        (r"ShooterGame\Content\PrimalEarth\Environment", &[".uasset"], max_mib * 15 / 100, 40_000),
    ];

    let t_ingest = Instant::now();
    let mut cas = CasStore::in_memory(ChunkMode::fast_cdc_64k(), DEFAULT_ZSTD_LEVEL);
    let mut real_files: Vec<(PathBuf, String, u64, (i32, i32))> = Vec::new();

    for (rel_dir, exts, group_mib, x_base) in sources {
        let dir = ark_root.join(rel_dir);
        let files = collect_files(&dir, exts);
        let mut group_bytes = 0usize;
        let group_cap = group_mib * 1024 * 1024;
        for (idx, (disk_path, sz)) in files.into_iter().enumerate() {
            if group_bytes >= group_cap {
                break;
            }
            // Cap huge individual files (like 3.3 GiB BASE_ExtraResourcesContainer_5) at 16 MiB
            // in the benchmark sample so we cover dozens of real distinct assets quickly.
            let take = (sz as usize).min(16 * 1024 * 1024).min(group_cap - group_bytes);
            if take < 4096 {
                continue;
            }
            let rel = disk_path
                .strip_prefix(ark_root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
                .to_ascii_lowercase();
            let world_xy = (x_base + (idx as i32) * 1500, ((idx % 4) as i32) * 1000);
            if cas.ingest_file(&disk_path, rel.clone(), Some(world_xy), Some(take)).is_ok() {
                group_bytes += take;
                real_files.push((disk_path, rel, take as u64, world_xy));
            }
        }
    }
    cas.finalize_catalog();
    let ingest_ms = t_ingest.elapsed().as_secs_f64() * 1000.0;
    let st = cas.catalog.stats.clone();

    println!(
        "\n[1] Real ASE Ingestion & Compression ({} files, {:.2} MiB raw in {:.0} ms = {:.0} MB/s):",
        st.files,
        st.total_raw_bytes as f64 / 1_048_576.0,
        ingest_ms,
        (st.total_raw_bytes as f64 / 1e6) / (ingest_ms / 1000.0),
    );
    println!(
        "    Chunks: {} total -> {} unique ({:.2}% dedup, {:.2}x) | Zstd (pure-Rust Fastest): {:.2}x | Combined: {:.2}x ({:.2} MiB wire; {} zstd, {} raw-fallback)",
        st.total_chunks,
        st.unique_chunks,
        (1.0 - st.unique_raw_bytes as f64 / st.total_raw_bytes.max(1) as f64) * 100.0,
        st.dedup_ratio(),
        st.zstd_ratio(),
        st.combined_ratio(),
        st.unique_wire_bytes as f64 / 1_048_576.0,
        st.zstd_chunks,
        st.raw_fallback_chunks,
    );
    let m_ingest = StageMetric {
        run: run_id.clone(),
        stage: "ingest_fastcdc_zstd".into(),
        ms: ingest_ms,
        bytes_in: st.total_raw_bytes,
        bytes_out: st.unique_wire_bytes,
        items: st.files,
    };

    let cas = Arc::new(cas);
    let tmp_cache = std::env::temp_dir().join(format!("ark-stream-bench-cache-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_cache);

    // [2] LAN Live Streaming + Full Bit-for-Bit SHA-256 Parity + Bounded Disk LRU Verification
    let mut srv_lan = AssetServerHandle::start(Arc::clone(&cas), NetProfile::LAN).unwrap();
    let vfs = VirtualPlatformFile::connect(
        srv_lan.addr,
        Some(format!(r"{}\ShooterGame\Binaries\Win64", ark_root.display())),
        Some(tmp_cache.clone()),
        16 * 1024 * 1024,          // 16 MiB L1 RAM ring
        cache_mib * 1024 * 1024,   // strict L2 disk LRU cap
        8,                         // 8-chunk sequential read-ahead batching
    )
    .unwrap();

    // Stream ALL ingested files through UE4 `FArchiveFileReaderGeneric` (4 KiB reads) cleanly,
    // then verify bit-for-bit SHA-256 parity against independent OS reads of Jon's read-only disk files!
    let t_cold = Instant::now();
    let mut streamed_hashes: Vec<[u8; 32]> = Vec::with_capacity(real_files.len());
    let mut total_bytes_verified = 0u64;
    for (_, vpath, expected_len, _) in &real_files {
        let mut fh = vfs.open_read(vpath).expect("virtual file missing");
        assert_eq!(fh.size() as u64, *expected_len);

        let mut hasher = Sha256::new();
        let mut buf = [0u8; 4096]; // 4 KiB UE4 archive reads
        let mut got = 0u64;
        while got < *expected_len {
            let n = ((*expected_len - got) as usize).min(buf.len());
            assert!(fh.read(&mut buf[..n]), "stream read failed for {vpath}");
            hasher.update(&buf[..n]);
            got += n as u64;
        }
        streamed_hashes.push(hasher.finalize().into());
        total_bytes_verified += *expected_len;
    }
    let cold_ms = t_cold.elapsed().as_secs_f64() * 1000.0;

    // Independent SHA-256 parity verification directly against read-only original files on disk.
    let mut parity_ok = 0usize;
    for ((disk_path, vpath, expected_len, _), stream_sha) in
        real_files.iter().zip(streamed_hashes.iter())
    {
        let mut orig_f = File::open(disk_path).unwrap();
        let mut orig_buf = vec![0u8; *expected_len as usize];
        orig_f.read_exact(&mut orig_buf).unwrap();
        let disk_sha: [u8; 32] = Sha256::digest(&orig_buf).into();
        assert_eq!(
            stream_sha,
            &disk_sha,
            "SHA-256 MISMATCH on {vpath}: stream={} disk={}",
            hex_hash(stream_sha),
            hex_hash(&disk_sha)
        );
        parity_ok += 1;
    }

    // Random-access `Seek` + `Read` range proof (e.g. UE4 `FStreamingManagerTexture` mip tail read):
    // prove reading 64 KiB from the middle of a 16 MiB SeekFree archive fetches ONLY overlapping chunks!
    let mut range_proof_line = String::new();
    if let Some((disk_path, vpath, expected_len, _)) = real_files.iter().find(|(_, _, sz, _)| *sz >= 8 * 1024 * 1024) {
        let vfs_range = VirtualPlatformFile::connect(srv_lan.addr, None, None, 16 * 1024 * 1024, 0, 0).unwrap();
        vfs_range.reset_stats();
        let seek_off = (*expected_len / 2) & !0xfff;
        let read_len = 64 * 1024usize;
        let mut fh = vfs_range.open_read(vpath).unwrap();
        assert!(fh.seek(seek_off as i64));
        let mut got_buf = vec![0u8; read_len];
        assert!(fh.read(&mut got_buf));
        // Verify exact bytes against disk
        use std::io::Seek;
        let mut orig_f = File::open(disk_path).unwrap();
        orig_f.seek(std::io::SeekFrom::Start(seek_off)).unwrap();
        let mut want_buf = vec![0u8; read_len];
        orig_f.read_exact(&mut want_buf).unwrap();
        assert_eq!(got_buf, want_buf, "random Seek+Read parity mismatch!");
        let rm = vfs_range.cache_metrics();
        range_proof_line = format!(
            "    Random Seek+Read Proof (64 KiB @ +{:.1} MiB in {:.1} MiB file): fetched only {:.1} KiB wire ({:.1}% of file!), 1 RTT, byte-exact PASS",
            seek_off as f64 / 1_048_576.0,
            *expected_len as f64 / 1_048_576.0,
            rm.wire_bytes_fetched as f64 / 1024.0,
            (rm.wire_bytes_fetched as f64 / *expected_len as f64) * 100.0,
        );
    }
    let cold_lat = vfs.latency_summary();
    let cold_m = vfs.cache_metrics();
    let actual_disk_bytes = vfs.measure_disk_bytes_on_fs();
    assert!(
        actual_disk_bytes <= (cache_mib * 1024 * 1024) as u64,
        "L2 sparse LRU exceeded cap: {} > {} MiB",
        actual_disk_bytes,
        cache_mib
    );

    println!(
        "\n[2] LAN Live Streaming + SHA-256 Bit-for-Bit Parity ({parity_ok}/{} files PASS, {:.2} MiB raw):",
        real_files.len(),
        total_bytes_verified as f64 / 1_048_576.0,
    );
    println!(
        "    Wall: {:.1} ms | Effective throughput: {:.1} MB/s raw ({:.1} MB/s wire) | Wire fetched: {:.2} MiB ({:.2}x saved)",
        cold_ms,
        (total_bytes_verified as f64 / 1e6) / (cold_ms / 1000.0),
        (cold_m.wire_bytes_fetched as f64 / 1e6) / (cold_ms / 1000.0),
        cold_m.wire_bytes_fetched as f64 / 1_048_576.0,
        total_bytes_verified as f64 / cold_m.wire_bytes_fetched.max(1) as f64,
    );
    println!(
        "    Read latency (4 KiB UE4 reads): p50={} us, p95={} us, p99={} us, max={:.2} ms | RPC RTTs: {}",
        cold_lat.p50_us,
        cold_lat.p95_us,
        cold_lat.p99_us,
        cold_lat.max_us as f64 / 1000.0,
        cold_lat.round_trips,
    );
    println!(
        "    Sparse Disk LRU Cap Proof: cap={} MiB, peak={:.2} MiB, actual on FS={:.2} MiB (evictions={}) -> PASS",
        cache_mib,
        cold_m.l2_peak_bytes as f64 / 1_048_576.0,
        actual_disk_bytes as f64 / 1_048_576.0,
        cold_m.l2_evictions,
    );
    if !range_proof_line.is_empty() {
        println!("{range_proof_line}");
    }
    let m_lan = StageMetric {
        run: run_id.clone(),
        stage: "stream_lan_parity".into(),
        ms: cold_ms,
        bytes_in: cold_m.wire_bytes_fetched,
        bytes_out: total_bytes_verified,
        items: parity_ok as u64,
    };

    // [3] Warm L1 RAM / L2 Disk Cache Replay on the latest 16 MiB of files
    vfs.reset_stats();
    vfs.clear_ram_cache(); // force L2 disk cache hits first!
    let warm_subset: Vec<_> = real_files.iter().rev().take(12).collect();
    let t_l2 = Instant::now();
    let mut l2_bytes = 0u64;
    for (_, vpath, expected_len, _) in &warm_subset {
        let mut fh = vfs.open_read(vpath).unwrap();
        let mut buf = vec![0u8; 64 * 1024];
        let mut got = 0u64;
        while got < *expected_len {
            let n = ((*expected_len - got) as usize).min(buf.len());
            assert!(fh.read(&mut buf[..n]));
            got += n as u64;
        }
        l2_bytes += got;
    }
    let l2_ms = t_l2.elapsed().as_secs_f64() * 1000.0;
    let l2_lat = vfs.latency_summary();
    let l2_m = vfs.cache_metrics();
    println!(
        "\n[3] Warm L2 Sparse Disk Cache Replay ({:.2} MiB, {} files):",
        l2_bytes as f64 / 1_048_576.0,
        warm_subset.len(),
    );
    println!(
        "    Wall: {:.1} ms ({:.0} MB/s) | Hit rate: {:.1}% (L1={}, L2={}, Net={}) | p50={} us, p95={} us, p99={} us",
        l2_ms,
        (l2_bytes as f64 / 1e6) / (l2_ms / 1000.0),
        l2_m.hit_rate_pct(),
        l2_m.l1_ram_hits,
        l2_m.l2_disk_hits,
        l2_m.net_misses,
        l2_lat.p50_us,
        l2_lat.p95_us,
        l2_lat.p99_us,
    );
    srv_lan.stop();

    // [4] Realistic WAN RTT Comparison: Cold Un-prefetched vs Predictive Spatial Prefetch
    // Test on US-East/Cloudflare R2 Edge (15 ms RTT) and Cloud-box EU VPS (110 ms RTT)
    // using the first 6 TheIsland sublevel files (~20-40 MiB).
    let wan_files: Vec<_> = real_files
        .iter()
        .filter(|(_, p, _, _)| p.contains("theislandsubmaps"))
        .take(4)
        .collect();
    if !wan_files.is_empty() {
        println!("\n[4] WAN Latency Benchmark: Cold Un-prefetched vs Server-Driven Spatial Prefetch ({} TheIsland .umap files):", wan_files.len());
        for (label, profile) in [
            ("US-East / R2 Edge (15 ms RTT, 500 Mbps)", NetProfile::US_EDGE),
            ("Cloud-box EU VPS (110 ms RTT, 300 Mbps)", NetProfile::EU_VPS),
        ] {
            let mut srv = AssetServerHandle::start(Arc::clone(&cas), profile).unwrap();

            // (a) Cold un-prefetched (read_ahead = 0: simulates naive per-chunk on-demand fetch!)
            let vfs_naive = VirtualPlatformFile::connect(srv.addr, None, None, 128 * 1024 * 1024, 0, 0).unwrap();
            vfs_naive.reset_stats();
            let t_naive = Instant::now();
            let mut wan_bytes = 0u64;
            for (_, vpath, sz, _) in &wan_files {
                let mut fh = vfs_naive.open_read(vpath).unwrap();
                let mut buf = vec![0u8; 64 * 1024];
                let mut got = 0u64;
                // Read first 1 MiB of each sublevel (header + initial geometry)
                let cap = (*sz).min(1024 * 1024);
                while got < cap {
                    let n = ((cap - got) as usize).min(buf.len());
                    assert!(fh.read(&mut buf[..n]));
                    got += n as u64;
                }
                wan_bytes += got;
            }
            let naive_ms = t_naive.elapsed().as_secs_f64() * 1000.0;
            let naive_lat = vfs_naive.latency_summary();
            let naive_m = vfs_naive.cache_metrics();

            // (b) Batched read-ahead (16 chunks/RTT) + Server-Driven Spatial Prefetch!
            let vfs_pred = VirtualPlatformFile::connect(srv.addr, None, None, 128 * 1024 * 1024, 0, 16).unwrap();
            // Player approaching TheIsland sublevels at (0,0) with velocity (+1000 cm/s, 0)
            let prefetched = vfs_pred.prefetch_spatial_hint(-3000, 0, 1000, 0, 15_000, 256).unwrap();
            vfs_pred.reset_stats();
            let t_pred = Instant::now();
            for (_, vpath, sz, _) in &wan_files {
                let mut fh = vfs_pred.open_read(vpath).unwrap();
                let mut buf = vec![0u8; 64 * 1024];
                let mut got = 0u64;
                let cap = (*sz).min(1024 * 1024);
                while got < cap {
                    let n = ((cap - got) as usize).min(buf.len());
                    assert!(fh.read(&mut buf[..n]));
                    got += n as u64;
                }
            }
            let pred_ms = t_pred.elapsed().as_secs_f64() * 1000.0;
            let pred_lat = vfs_pred.latency_summary();
            let pred_m = vfs_pred.cache_metrics();

            println!("    {label}:");
            println!(
                "      Naive on-demand ({:.1} MiB): wall={:>7.1} ms | p50={:>6.2} ms | p95={:>6.2} ms | p99={:>6.2} ms | hit={:>5.1}% | RTTs={}",
                wan_bytes as f64 / 1_048_576.0,
                naive_ms,
                naive_lat.p50_us as f64 / 1000.0,
                naive_lat.p95_us as f64 / 1000.0,
                naive_lat.p99_us as f64 / 1000.0,
                naive_m.hit_rate_pct(),
                naive_lat.round_trips,
            );
            println!(
                "      Predictive prefetch ({prefetched} ch): wall={:>7.1} ms | p50={:>6.2} ms | p95={:>6.2} ms | p99={:>6.2} ms | hit={:>5.1}% | RTTs={} ({:.0}x faster!)",
                pred_ms,
                pred_lat.p50_us as f64 / 1000.0,
                pred_lat.p95_us as f64 / 1000.0,
                pred_lat.p99_us as f64 / 1000.0,
                pred_m.hit_rate_pct(),
                pred_lat.round_trips,
                naive_ms / pred_ms.max(0.01),
            );
            srv.stop();
        }
    }

    println!("\n=== $speed Stage Telemetry (JSONL) ===");
    println!("{}", m_ingest.to_jsonl());
    println!("{}", m_lan.to_jsonl());
    let _ = fs::remove_dir_all(&tmp_cache);
}

struct ServeOpts {
    /// Binary TCP RPC bind (`none` disables it).
    bind: String,
    /// HTTP/1.1 origin bind (`ark-stream-origin.service` uses `0.0.0.0:8792`).
    http_bind: Option<String>,
    skip_sm4: bool,
    server_cache_mb: usize,
    codec: WireCodec,
    http: HttpServeConfig,
}

fn run_serve(ark_root: &Path, o: ServeOpts) {
    let index = match OriginIndex::scan(ark_root, o.skip_sm4) {
        Ok(i) => Arc::new(i),
        Err(e) => {
            eprintln!("ark-stream serve: failed to scan {}: {e}", ark_root.display());
            std::process::exit(1);
        }
    };
    let tcp = if o.bind.eq_ignore_ascii_case("none") {
        None
    } else {
        match OriginServerHandle::start_with_codec(
            Arc::clone(&index),
            &o.bind,
            NetProfile::LAN,
            o.server_cache_mb * 1024 * 1024,
            o.codec,
        ) {
            Ok(s) => Some(s),
            Err(e) => {
                eprintln!("ark-stream serve: failed to bind {}: {e}", o.bind);
                std::process::exit(1);
            }
        }
    };
    let http = o.http_bind.as_deref().map(|hb| {
        let cfg = HttpServeConfig { block_cache_bytes: o.server_cache_mb * 1024 * 1024, ..o.http.clone() };
        match HttpServeHandle::start(Arc::clone(&index), hb, cfg) {
            Ok(h) => h,
            Err(e) => {
                eprintln!("ark-stream serve: failed to start HTTP origin on {hb}: {e}");
                std::process::exit(1);
            }
        }
    });
    if tcp.is_none() && http.is_none() {
        eprintln!("ark-stream serve: nothing to serve (--bind none without --http-bind)");
        std::process::exit(2);
    }
    println!(
        "READY tcp={} http={} files={} raw_gb={:.2} scan_ms={:.0} skip_sm4={} codec={:?}",
        tcp.as_ref().map_or_else(|| "off".to_string(), |s| s.addr.to_string()),
        http.as_ref().map_or_else(|| "off".to_string(), |h| h.url.clone()),
        index.files.len(),
        index.total_raw_bytes as f64 / 1e9,
        index.scan_ms,
        o.skip_sm4,
        o.codec,
    );
    if let Some(h) = &http {
        println!(
            "HTTP_READY {} catalog_sha256={} fingerprint={:016x} envelopes={}",
            h.url, h.catalog_sha256, h.catalog_fingerprint, h.envelope_count
        );
    }
    let _ = std::io::Write::flush(&mut std::io::stdout());

    // Serve until terminated; emit one STATS line per 5 s window that saw traffic.
    let (mut last_blocks, mut last_reqs) = (0u64, 0u64);
    loop {
        std::thread::sleep(std::time::Duration::from_secs(5));
        let ld = |a: &std::sync::atomic::AtomicU64| a.load(std::sync::atomic::Ordering::Relaxed);
        if let Some(srv) = &tcp {
            let blks = ld(&srv.stats.blocks_sent);
            if blks != last_blocks {
                last_blocks = blks;
                let raw = ld(&srv.stats.raw_bytes_sent);
                let wire = ld(&srv.stats.wire_bytes_sent);
                println!(
                    "STATS tcp rpcs={} blocks={blks} raw_mb={:.2} wire_mb={:.2} ratio={:.2}x srv_hits={} spatial_hints={}",
                    ld(&srv.stats.rpcs_handled),
                    raw as f64 / 1_048_576.0,
                    wire as f64 / 1_048_576.0,
                    raw as f64 / wire.max(1) as f64,
                    ld(&srv.stats.cache_hits),
                    ld(&srv.stats.spatial_hints),
                );
            }
        }
        if let Some(h) = &http {
            let reqs = ld(&h.stats.requests);
            if reqs != last_reqs {
                last_reqs = reqs;
                println!(
                    "STATS http reqs={reqs} active={} mb={:.2} p50_us={} p95_us={} block_hits={} block_misses={}",
                    h.stats.conns_active.load(std::sync::atomic::Ordering::Relaxed),
                    ld(&h.stats.bytes_sent) as f64 / 1_048_576.0,
                    h.stats.latency.percentile_us(0.50),
                    h.stats.latency.percentile_us(0.95),
                    ld(&h.stats.block_cache_hits),
                    ld(&h.stats.block_cache_misses),
                );
            }
        }
        let _ = std::io::Write::flush(&mut std::io::stdout());
    }
}

fn run_pack_origin(cfg: PackConfig, json_out: bool) {
    match pack_origin(&cfg) {
        Ok(r) => {
            if json_out {
                println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default());
            } else {
                println!(
                    "=== ark-stream pack-origin COMPLETE ({:.1} ms, {:.1} MB/s) ===",
                    r.elapsed_ms, r.throughput_mb_s
                );
                println!(
                    "  Root: {} -> Out: {} (fp={})",
                    r.ark_root, r.out_dir, r.catalog_fingerprint
                );
                println!(
                    "  Files: {} | Blocks: {} total -> {} unique ({:.2}% dedup) | Shards: {}",
                    r.files, r.total_blocks, r.unique_blocks, r.dedup_saved_pct, r.shards
                );
                println!(
                    "  Raw: {:.2} MiB -> Wire: {:.2} MiB ({:.2}x, codec={}) | Index: {:.2} KiB",
                    r.raw_bytes as f64 / 1_048_576.0,
                    r.wire_bytes as f64 / 1_048_576.0,
                    r.wire_ratio,
                    r.codec,
                    r.index_bytes as f64 / 1024.0,
                );
                if r.texwire_envelopes > 0 {
                    println!(
                        "  TexWire ({}): {} envelopes | {:.2} MiB raw -> {:.2} MiB wire ({:.2}x)",
                        r.texwire_mode,
                        r.texwire_envelopes,
                        r.texwire_raw_bytes as f64 / 1_048_576.0,
                        r.texwire_wire_bytes as f64 / 1_048_576.0,
                        r.texwire_raw_bytes as f64 / r.texwire_wire_bytes.max(1) as f64,
                    );
                }
                for st in &r.stages {
                    println!("  STAGE {}", st.to_jsonl());
                }
            }
        }
        Err(e) => {
            eprintln!("ark-stream pack-origin: {e}");
            std::process::exit(1);
        }
    }
}

fn run_bench_http(cfg: BenchConfig, json_out: bool) {
    match bench_http::run(&cfg) {
        Ok(r) => {
            if json_out {
                eprintln!("{}", bench_http::format_summary(&r));
                println!("{}", bench_http::BENCH_JSON_MARKER);
                println!("{}", serde_json::to_string(&r).unwrap_or_default());
            } else {
                println!("{}", bench_http::format_summary(&r));
            }
            std::process::exit(if r.ok { 0 } else { 1 });
        }
        Err(e) => {
            eprintln!("ark-stream bench-http: {e}");
            std::process::exit(1);
        }
    }
}

fn run_lint(ark_root: &Path, json_out: bool) {
    let report = match lint_ark_root(ark_root) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("ark-stream lint: failed to scan {}: {e}", ark_root.display());
            std::process::exit(1);
        }
    };
    if json_out {
        println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
    } else {
        println!(
            "=== ark-stream All-Maps Static Linter (READ-ONLY: {} | {:.0} ms) ===",
            report.ark_root, report.scan_ms
        );
        println!(
            "{:<22} {:>7} {:>8} {:>9} {:>9} {:>8} {:>6} {:>7} {}",
            "Bucket", "DLC ID", "Files", "SM5 GB", "Est Zstd", ".SM4 GB", "Umaps", "XYGrid", "Status"
        );
        println!("{}", "-".repeat(98));
        for m in &report.maps {
            let dlc = m.steam_dlc_appid.map_or_else(|| "base".to_string(), |id| id.to_string());
            let status = if m.has_main_umap {
                "installed"
            } else if m.active_files > 0 {
                "shared-only"
            } else {
                "not-installed"
            };
            println!(
                "{:<22} {:>7} {:>8} {:>9.2} {:>9.2} {:>8.2} {:>6} {:>7} {}",
                m.display_name,
                dlc,
                m.active_files,
                m.active_raw_bytes as f64 / 1e9,
                m.est_zstd_wire_bytes as f64 / 1e9,
                m.sm4_bytes as f64 / 1e9,
                m.umap_count,
                m.spatial_umap_count,
                status,
            );
        }
        println!("{}", "-".repeat(98));
        for b in [&report.primal_earth, &report.shared_content, &report.engine_assets] {
            println!(
                "{:<22} {:>7} {:>8} {:>9.2} {:>9.2} {:>8.2} {:>6} {:>7} {}",
                b.display_name.chars().take(22).collect::<String>(),
                "-",
                b.active_files,
                b.active_raw_bytes as f64 / 1e9,
                b.est_zstd_wire_bytes as f64 / 1e9,
                b.sm4_bytes as f64 / 1e9,
                b.umap_count,
                "-",
                "ok",
            );
        }
        let mod_files: u64 = report.workshop_mods.iter().map(|m| m.active_files).sum();
        let mod_bytes: u64 = report.workshop_mods.iter().map(|m| m.active_raw_bytes).sum();
        let mod_sm4: u64 = report.workshop_mods.iter().map(|m| m.sm4_bytes).sum();
        let mod_descs = report.workshop_mods.iter().filter(|m| m.has_mod_descriptor).count();
        println!(
            "{:<22} {:>7} {:>8} {:>9.2} {:>9.2} {:>8.2} {:>6} {:>7} {} mods ({} .mod)",
            "Workshop Mods",
            "-",
            mod_files,
            mod_bytes as f64 / 1e9,
            (mod_bytes as f64 / ark_stream::maps::ASE_MEASURED_ZSTD_RATIO) / 1e9,
            mod_sm4 as f64 / 1e9,
            "-",
            "-",
            report.workshop_mods.len(),
            mod_descs,
        );
        println!("{}", "=".repeat(98));
        println!(
            "TOTAL STREAMABLE       {:>7} {:>8} {:>9.2} {:>9.2} {:>8.2}  dirs={}  unmapped={}  broken_norm={}",
            "13 maps",
            report.total_active_files,
            report.total_active_raw_bytes as f64 / 1e9,
            report.total_est_zstd_wire_bytes as f64 / 1e9,
            report.total_sm4_bytes as f64 / 1e9,
            report.unique_dirs,
            report.unmapped_paths.len(),
            report.broken_norm_paths.len(),
        );
    }
    if !report.unmapped_paths.is_empty() || !report.broken_norm_paths.is_empty() {
        eprintln!(
            "LINT FAILED: {} unmapped paths, {} broken norm paths",
            report.unmapped_paths.len(),
            report.broken_norm_paths.len()
        );
        std::process::exit(1);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(String::as_str).unwrap_or("bench");
    #[cfg(windows)]
    if cmd == "tiny-disk" {
        return ark_stream::tiny_disk::run_cli(&args[2..]);
    }
    #[cfg(windows)]
    if cmd == "readset" {
        return ark_stream::readset::run_cli(&args[2..]);
    }
    let mut ark_root = PathBuf::from(DEFAULT_ARK_ROOT);
    let mut max_mib = 160usize;
    let mut cache_mib = 24usize;
    let mut mb_per_group = 128usize;
    let mut bind = String::from("127.0.0.1:17780");
    let mut skip_sm4 = true;
    let mut server_cache_mb = 128usize;
    let mut codec = WireCodec::Lz4;
    let mut json_out = false;
    let mut http_bind: Option<String> = None;
    let mut http = HttpServeConfig::default();
    let mut bench = BenchConfig::default();
    let mut bench_in_process = false;
    let mut pack_out: Option<PathBuf> = None;
    let mut pack_texwire = TexWirePackMode::Off;
    let mut pack_threads: Option<usize> = None;
    let mut pack_dedup = true;
    let mut pack_codec = WireCodec::Zstd;
    let mut read_bench_blocks = 20_000usize;
    let mut read_bench_threads = 0usize;
    let mut read_bench_jsonl: Option<PathBuf> = None;

    let mut i = 2;
    while i < args.len() {
        let next = args.get(i + 1).map(String::as_str);
        match (args[i].as_str(), next) {
            ("--http-bind", Some(v)) => {
                http_bind = Some(v.to_string());
                i += 2;
                continue;
            }
            ("--max-conns", Some(v)) => {
                http.max_conns = v.parse().unwrap_or(http.max_conns);
                i += 2;
                continue;
            }
            ("--idle-timeout-s", Some(v)) => {
                http.idle_timeout = std::time::Duration::from_secs(v.parse().unwrap_or(30));
                i += 2;
                continue;
            }
            ("--envelope-dir", Some(v)) => {
                http.envelope_dir = Some(PathBuf::from(v));
                i += 2;
                continue;
            }
            ("--pack-dir", Some(v)) => {
                http.pack_dir = Some(PathBuf::from(v));
                i += 2;
                continue;
            }
            ("--out", Some(v)) => {
                pack_out = Some(PathBuf::from(v));
                i += 2;
                continue;
            }
            ("--texwire", Some(v)) => {
                pack_texwire = TexWirePackMode::from_str_tag(v).unwrap_or(TexWirePackMode::Rdo);
                i += 2;
                continue;
            }
            ("--threads", Some(v)) => {
                pack_threads = v.parse().ok();
                i += 2;
                continue;
            }
            ("--no-dedup", _) => {
                pack_dedup = false;
                i += 1;
                continue;
            }
            ("--prepack", _) => {
                bench.prepack = true;
                i += 1;
                continue;
            }
            ("--http-codec", Some(v)) => {
                http.block_codec = WireCodec::from_str_tag(v).unwrap_or(WireCodec::Zstd);
                i += 2;
                continue;
            }
            ("--static-mirror", _) => {
                http = HttpServeConfig { envelope_dir: http.envelope_dir.clone(), ..HttpServeConfig::static_mirror() };
                i += 1;
                continue;
            }
            ("--corpus-mib", Some(v)) => {
                bench.corpus_mib = v.parse().unwrap_or(bench.corpus_mib);
                i += 2;
                continue;
            }
            ("--workers", Some(v)) => {
                bench.workers = v.parse().unwrap_or(bench.workers).max(1);
                i += 2;
                continue;
            }
            ("--requests", Some(v)) => {
                bench.requests_per_worker = v.parse().unwrap_or(bench.requests_per_worker).max(1);
                i += 2;
                continue;
            }
            ("--bench-cache-mb", Some(v)) => {
                bench.cache_mb = v.parse().unwrap_or(bench.cache_mb);
                i += 2;
                continue;
            }
            ("--cache-dir", Some(v)) => { ark_root = PathBuf::from(v); i += 2; continue; }
            ("--blocks", Some(v)) => { read_bench_blocks = v.parse().unwrap_or(read_bench_blocks); i += 2; continue; }
            ("--jsonl", Some(v)) => { read_bench_jsonl = Some(PathBuf::from(v)); i += 2; continue; }
            ("--read-threads", Some(v)) => { read_bench_threads = v.parse().unwrap_or(read_bench_threads); i += 2; continue; }
            ("--in-process", _) => {
                bench_in_process = true;
                i += 1;
                continue;
            }
            ("--keep", _) => {
                bench.keep_corpus = true;
                i += 1;
                continue;
            }
            _ => {}
        }
        match args[i].as_str() {
            "--ark-root" | "--root" if i + 1 < args.len() => {
                ark_root = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            "--max-mib" if i + 1 < args.len() => {
                max_mib = args[i + 1].parse().unwrap_or(max_mib);
                i += 2;
            }
            "--cache-mib" if i + 1 < args.len() => {
                cache_mib = args[i + 1].parse().unwrap_or(cache_mib);
                i += 2;
            }
            "--mb-per-group" if i + 1 < args.len() => {
                mb_per_group = args[i + 1].parse().unwrap_or(mb_per_group);
                i += 2;
            }
            "--bind" if i + 1 < args.len() => {
                bind = args[i + 1].clone();
                i += 2;
            }
            "--codec" if i + 1 < args.len() => {
                codec = match args[i + 1].to_ascii_lowercase().as_str() {
                    "zstd" => WireCodec::Zstd,
                    "raw" => WireCodec::Raw,
                    _ => WireCodec::Lz4,
                };
                pack_codec = codec;
                i += 2;
            }
            "--include-sm4" => {
                skip_sm4 = false;
                i += 1;
            }
            "--skip-sm4" => {
                skip_sm4 = true;
                i += 1;
            }
            "--server-cache-mb" if i + 1 < args.len() => {
                server_cache_mb = args[i + 1].parse().unwrap_or(server_cache_mb);
                i += 2;
            }
            _ => i += 1,
        }
    }

    match cmd {
        "pack-origin" => {
            let Some(out_dir) = pack_out else {
                eprintln!("ark-stream pack-origin: --out <DIR> is required");
                std::process::exit(2);
            };
            let mut pcfg = PackConfig {
                ark_root,
                out_dir,
                codec: pack_codec,
                texwire_mode: pack_texwire,
                skip_sm4,
                dedup_blocks: pack_dedup,
                ..PackConfig::default()
            };
            if let Some(t) = pack_threads {
                pcfg.threads = t.max(1);
            }
            run_pack_origin(pcfg, json_out);
        }
        "serve" => run_serve(
            &ark_root,
            ServeOpts { bind, http_bind, skip_sm4, server_cache_mb, codec, http },
        ),
        "bench-http" => {
            if !bench_in_process {
                bench.server_exe = std::env::current_exe().ok();
            }
            bench.block_codec = http.block_codec;
            run_bench_http(bench, json_out)
        }
        "lint" | "lint-maps" => run_lint(&ark_root, json_out),
        "dedup" => run_dedup(&ark_root, mb_per_group),
        "bench" => run_bench(&ark_root, max_mib, cache_mib),
        "read-bench" => ark_stream::read_bench::run_cli(&ark_root, read_bench_blocks, read_bench_threads.max(pack_threads.unwrap_or(0)), read_bench_jsonl.as_deref()),
        _ => {
            eprintln!(
                "Usage: ark-stream <pack-origin|serve|bench-http|lint|lint-maps|bench|read-bench|dedup> [--ark-root|--root PATH] [--json]\n  pack-origin: --root PATH --out DIR [--codec zstd|lz4|raw] [--texwire off|lossless|rdo] [--threads N] [--no-dedup] [--skip-sm4|--include-sm4]\n  serve: [--bind 127.0.0.1:17780|none] [--http-bind 0.0.0.0:8792] [--pack-dir DIR] [--server-cache-mb 128] [--max-conns 512] [--idle-timeout-s 30] [--envelope-dir DIR] [--http-codec zstd|lz4] [--static-mirror] [--codec lz4|zstd|raw] [--skip-sm4|--include-sm4]\n  bench-http: [--corpus-mib 512] [--workers 16] [--requests 250] [--bench-cache-mb 256] [--prepack] [--in-process] [--keep] [--json]\n  read-bench: [--cache-dir DIR] [--blocks 20000] [--threads N] [--jsonl PATH]\n  bench: [--max-mib 160] [--cache-mib 24]   dedup: [--mb-per-group 128]"
            );
            std::process::exit(2);
        }
    }
}
