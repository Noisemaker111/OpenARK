//! Reproducible benchmarks with JSONL stage telemetry for UE 5.8.3 IoStore streaming.

use crate::prefetch::{TraversalReport, build_island_wp_cells, percentile, run_traversal_experiment};
use crate::server::{LiveIoStoreServer, StreamHttpClient, WireCompression};
use crate::utoc::{IoStoreContainer, load_paks_dir, normalize_virtual_path};
use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

#[derive(Debug, Clone, serde::Serialize)]
pub struct StageTelemetry {
    pub run: String,
    pub stage: String,
    pub ms: f64,
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub items: u64,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ZstdSampleStats {
    pub category: String,
    pub blocks_sampled: usize,
    pub input_bytes: u64,
    pub zstd_level3_bytes: u64,
    pub ratio: f64,
    pub encode_mb_s: f64,
    pub decode_mb_s: f64,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct LatencyBenchReport {
    pub label: String,
    pub blocks: usize,
    pub total_mb: f64,
    pub wall_ms: f64,
    pub throughput_mb_s: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct FullBenchSummary {
    pub total_containers: usize,
    pub total_utoc_mb: f64,
    pub total_ucas_mb: f64,
    pub total_entries: usize,
    pub total_blocks: usize,
    pub oodle_blocks: usize,
    pub uncompressed_blocks: usize,
    pub top_working_sets: Vec<BucketStats>,
    pub zstd_benchmarks: Vec<ZstdSampleStats>,
    pub localhost_benchmarks: Vec<LatencyBenchReport>,
    pub traversal_benchmarks: Vec<TraversalReport>,
}

pub fn emit_stage(run: &str, stage: &str, ms: f64, bytes_in: u64, bytes_out: u64, items: u64) {
    let rec = StageTelemetry {
        run: run.to_string(),
        stage: stage.to_string(),
        ms: (ms * 1000.0).round() / 1000.0,
        bytes_in,
        bytes_out,
        items,
    };
    eprintln!("{}", serde_json::to_string(&rec).unwrap());
}

/// Measure real Zstd (level 3) compression ratio + encode/decode MB/s on:
/// 1. Real Oodle-compressed `.ucas` blocks (method == 1)
/// 2. Real uncompressed `.ucas` blocks (method == 0)
/// 3. Real `.utoc` manifest files (sent once on client boot!)
pub fn benchmark_zstd_on_real_iostore(containers: &[IoStoreContainer]) -> io::Result<Vec<ZstdSampleStats>> {
    let mut results = Vec::new();

    // 1. Sample 512 real Oodle-compressed `.ucas` blocks across pakchunk0 + pakchunk8
    let mut oodle_samples: Vec<Vec<u8>> = Vec::new();
    let mut uncomp_samples: Vec<Vec<u8>> = Vec::new();

    for c in containers {
        if !c.ucas_path.exists() {
            continue;
        }
        let mut f = File::open(&c.ucas_path)?;
        let step_oodle = (c.compression_blocks.len() / 64).max(1);
        for (bi, blk) in c.compression_blocks.iter().enumerate() {
            if blk.compression_method_index != 0 {
                if oodle_samples.len() < 512 && bi % step_oodle == 0 {
                    oodle_samples.push(c.read_raw_block(&mut f, bi)?);
                }
            } else if uncomp_samples.len() < 512 {
                uncomp_samples.push(c.read_raw_block(&mut f, bi)?);
            }
        }
    }

    if !oodle_samples.is_empty() {
        results.push(measure_zstd_slice(
            "ucas_oodle_blocks_already_compressed",
            &oodle_samples,
        )?);
    }
    if !uncomp_samples.is_empty() {
        results.push(measure_zstd_slice("ucas_uncompressed_blocks_raw", &uncomp_samples)?);
    }

    // 3. All `.utoc` manifest files (client boot metadata!)
    let mut utoc_blobs = Vec::new();
    for c in containers {
        utoc_blobs.push(std::fs::read(&c.utoc_path)?);
    }
    results.push(measure_zstd_slice("utoc_boot_manifests_all_12", &utoc_blobs)?);

    Ok(results)
}

fn measure_zstd_slice(category: &str, blobs: &[Vec<u8>]) -> io::Result<ZstdSampleStats> {
    let input_bytes: u64 = blobs.iter().map(|b| b.len() as u64).sum();
    let t_enc = Instant::now();
    let mut compressed = Vec::with_capacity(blobs.len());
    let mut out_bytes = 0u64;
    for b in blobs {
        let c = zenzstd::compress(b, zenzstd::CompressionLevel::Default);
        out_bytes += c.len() as u64;
        compressed.push(c);
    }
    let enc_s = t_enc.elapsed().as_secs_f64();

    let t_dec = Instant::now();
    let mut dec_check = 0u64;
    for c in &compressed {
        let d = zenzstd::decompress(c, 64 * 1024 * 1024)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
        dec_check += d.len() as u64;
    }
    let dec_s = t_dec.elapsed().as_secs_f64();
    assert_eq!(dec_check, input_bytes);

    let mb = input_bytes as f64 / (1024.0 * 1024.0);
    Ok(ZstdSampleStats {
        category: category.to_string(),
        blocks_sampled: blobs.len(),
        input_bytes,
        zstd_level3_bytes: out_bytes,
        ratio: input_bytes as f64 / out_bytes.max(1) as f64,
        encode_mb_s: mb / enc_s.max(1e-9),
        decode_mb_s: mb / dec_s.max(1e-9),
    })
}

pub fn run_full_benchmark(paks_dir: impl AsRef<Path>) -> io::Result<FullBenchSummary> {
    let run_id = "asa-stream-bench";
    let t0 = Instant::now();
    let containers = Arc::new(load_paks_dir(&paks_dir)?);
    let total_utoc_bytes: u64 = containers.iter().map(|c| c.utoc_size).sum();
    let total_ucas_bytes: u64 = containers.iter().map(|c| c.ucas_size).sum();
    let total_entries: usize = containers.iter().map(|c| c.header.entry_count as usize).sum();
    let total_blocks: usize = containers.iter().map(|c| c.compression_blocks.len()).sum();
    let oodle_blocks: usize = containers
        .iter()
        .flat_map(|c| c.compression_blocks.iter())
        .filter(|b| b.compression_method_index != 0)
        .count();
    let uncompressed_blocks = total_blocks - oodle_blocks;
    emit_stage(
        run_id,
        "parse_all_utoc_v8",
        t0.elapsed().as_secs_f64() * 1000.0,
        total_utoc_bytes,
        0,
        total_entries as u64,
    );

    let t1 = Instant::now();
    let (_tot, mut working_sets) = analyze_working_sets(&containers);
    working_sets.truncate(24);
    emit_stage(
        run_id,
        "analyze_working_sets",
        t1.elapsed().as_secs_f64() * 1000.0,
        total_ucas_bytes,
        0,
        working_sets.len() as u64,
    );

    let t2 = Instant::now();
    let zstd_benchmarks = benchmark_zstd_on_real_iostore(&containers)?;
    emit_stage(
        run_id,
        "zstd_wire_compression_probe",
        t2.elapsed().as_secs_f64() * 1000.0,
        zstd_benchmarks.iter().map(|z| z.input_bytes).sum(),
        zstd_benchmarks.iter().map(|z| z.zstd_level3_bytes).sum(),
        zstd_benchmarks.iter().map(|z| z.blocks_sampled as u64).sum(),
    );

    // Build real TheIsland_WP / TheIslandSubMaps WorldPartition cell traversal workload (20 cells)
    let wp_cells = build_island_wp_cells(&containers, 20);
    let sample_blocks: Vec<(u16, u32)> = wp_cells
        .iter()
        .flat_map(|c| c.blocks.iter().map(|k| (k.container_idx, k.block_idx)))
        .take(2048)
        .collect();

    // 1. Localhost (0 ms RTT) hardware/protocol floor benchmarks
    let server_local = LiveIoStoreServer::start(containers.clone(), "127.0.0.1:0", WireCompression::Passthrough, 0)?;
    let addr_local = server_local.addr;

    let mut localhost_benchmarks = Vec::new();

    // 1a. Single-block sequential HTTP/1.1 keep-alive GET /block
    {
        let mut client = StreamHttpClient::connect(addr_local)?;
        let mut lats = Vec::with_capacity(sample_blocks.len());
        let mut total_bytes = 0usize;
        let t = Instant::now();
        for &(ci, bi) in &sample_blocks {
            let (_buf, st) = client.fetch_block(ci as usize, bi as usize)?;
            lats.push(st.latency_us as f64 / 1000.0);
            total_bytes += st.raw_bytes;
        }
        let wall_ms = t.elapsed().as_secs_f64() * 1000.0;
        lats.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let mb = total_bytes as f64 / (1024.0 * 1024.0);
        emit_stage(
            run_id,
            "http_localhost_single_block",
            wall_ms,
            total_bytes as u64,
            total_bytes as u64,
            sample_blocks.len() as u64,
        );
        localhost_benchmarks.push(LatencyBenchReport {
            label: "localhost_http_keepalive_single_block".to_string(),
            blocks: sample_blocks.len(),
            total_mb: mb,
            wall_ms,
            throughput_mb_s: mb / (wall_ms / 1000.0),
            p50_ms: percentile(&lats, 0.50),
            p95_ms: percentile(&lats, 0.95),
            p99_ms: percentile(&lats, 0.99),
            max_ms: lats.last().copied().unwrap_or(0.0),
        });
    }

    // 1b. HTTP Range request (`GET /ucas/<c>` with `Range: bytes=s-e`) matching UE5 FOnDemandHttpIoDispatcher
    {
        let mut client = StreamHttpClient::connect(addr_local)?;
        let mut lats = Vec::with_capacity(sample_blocks.len());
        let mut total_bytes = 0usize;
        let t = Instant::now();
        for &(ci, bi) in &sample_blocks {
            let blk = containers[ci as usize].compression_blocks[bi as usize];
            let (_buf, st) =
                client.fetch_ucas_range(ci as usize, blk.offset, blk.offset + blk.compressed_size as u64 - 1)?;
            lats.push(st.latency_us as f64 / 1000.0);
            total_bytes += st.raw_bytes;
        }
        let wall_ms = t.elapsed().as_secs_f64() * 1000.0;
        lats.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let mb = total_bytes as f64 / (1024.0 * 1024.0);
        emit_stage(
            run_id,
            "http_localhost_range_206",
            wall_ms,
            total_bytes as u64,
            total_bytes as u64,
            sample_blocks.len() as u64,
        );
        localhost_benchmarks.push(LatencyBenchReport {
            label: "localhost_http_range_206_ue5_ias_style".to_string(),
            blocks: sample_blocks.len(),
            total_mb: mb,
            wall_ms,
            throughput_mb_s: mb / (wall_ms / 1000.0),
            p50_ms: percentile(&lats, 0.50),
            p95_ms: percentile(&lats, 0.95),
            p99_ms: percentile(&lats, 0.99),
            max_ms: lats.last().copied().unwrap_or(0.0),
        });
    }

    // 1c. Coalesced 32-block batch (`POST /batch`)
    {
        let mut client = StreamHttpClient::connect(addr_local)?;
        let mut lats = Vec::new();
        let mut total_bytes = 0usize;
        let t = Instant::now();
        for chunk in sample_blocks.chunks(32) {
            let (_bufs, st) = client.fetch_batch(chunk)?;
            lats.push(st.latency_us as f64 / 1000.0);
            total_bytes += st.raw_bytes;
        }
        let wall_ms = t.elapsed().as_secs_f64() * 1000.0;
        lats.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let mb = total_bytes as f64 / (1024.0 * 1024.0);
        emit_stage(
            run_id,
            "http_localhost_batch32",
            wall_ms,
            total_bytes as u64,
            total_bytes as u64,
            sample_blocks.len() as u64,
        );
        localhost_benchmarks.push(LatencyBenchReport {
            label: "localhost_http_coalesced_batch32".to_string(),
            blocks: sample_blocks.len(),
            total_mb: mb,
            wall_ms,
            throughput_mb_s: mb / (wall_ms / 1000.0),
            p50_ms: percentile(&lats, 0.50),
            p95_ms: percentile(&lats, 0.95),
            p99_ms: percentile(&lats, 0.99),
            max_ms: lats.last().copied().unwrap_or(0.0),
        });
    }

    // 1d. Parallel 8-connection keep-alive coalesced batch32 (matching ias.HttpConnectionCount = 8)
    {
        let num_workers = 8usize;
        let per_w = (sample_blocks.len() + num_workers - 1) / num_workers;
        let t = Instant::now();
        let mut handles = Vec::new();
        for chunk in sample_blocks.chunks(per_w.max(1)) {
            let owned = chunk.to_vec();
            handles.push(std::thread::spawn(move || -> io::Result<(usize, Vec<f64>)> {
                let mut client = StreamHttpClient::connect(addr_local)?;
                let mut bytes = 0usize;
                let mut lats = Vec::new();
                for sub in owned.chunks(32) {
                    let (_bufs, st) = client.fetch_batch(sub)?;
                    bytes += st.raw_bytes;
                    lats.push(st.latency_us as f64 / 1000.0);
                }
                Ok((bytes, lats))
            }));
        }
        let mut total_bytes = 0usize;
        let mut lats = Vec::new();
        for h in handles {
            let (b, mut l) = h.join().unwrap()?;
            total_bytes += b;
            lats.append(&mut l);
        }
        let wall_ms = t.elapsed().as_secs_f64() * 1000.0;
        lats.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let mb = total_bytes as f64 / (1024.0 * 1024.0);
        emit_stage(
            run_id,
            "http_localhost_parallel8_batch32",
            wall_ms,
            total_bytes as u64,
            total_bytes as u64,
            sample_blocks.len() as u64,
        );
        localhost_benchmarks.push(LatencyBenchReport {
            label: "localhost_http_parallel8_coalesced_batch32".to_string(),
            blocks: sample_blocks.len(),
            total_mb: mb,
            wall_ms,
            throughput_mb_s: mb / (wall_ms / 1000.0),
            p50_ms: percentile(&lats, 0.50),
            p95_ms: percentile(&lats, 0.95),
            p99_ms: percentile(&lats, 0.99),
            max_ms: lats.last().copied().unwrap_or(0.0),
        });
    }

    server_local.shutdown();

    // 2. Real-Network RTT Profiles: Cold Demand Fetch vs Game-Server Predictive Spatial Prefetch
    // Profiles measured directly from Jon's PC (Detroit):
    // - 0 ms (LAN / localhost)
    // - 13 ms (Detroit -> AWS us-east-2 Columbus OH)
    // - 22 ms (Detroit -> AWS us-east-1 Ashburn VA)
    // - 136 ms (Detroit -> Contabo EU VPS 77.216.152.253)
    // Note: Crossing a 512 m WorldPartition cell at 60 m/s fast flyer takes ~8,500 ms;
    // using 150-500 ms cell intervals here is a 17x-56x accelerated stress test!
    let mut traversal_benchmarks = Vec::new();
    let cache_quota_bytes = 256 * 1024 * 1024; // 256 MB hot LRU tier (subset of 4-8 GB disk quota)

    for &(rtt_ms, travel_ms) in &[(0u64, 15u64), (13, 150), (22, 200), (136, 500)] {
        let srv = LiveIoStoreServer::start(containers.clone(), "127.0.0.1:0", WireCompression::Passthrough, rtt_ms)?;
        let addr = srv.addr;

        // Cold on-demand (no prefetch)
        let t_cold = Instant::now();
        let cold = run_traversal_experiment(addr, &wp_cells, cache_quota_bytes, rtt_ms, 0, 1, 0)?;
        emit_stage(
            run_id,
            &format!("traversal_cold_rtt_{rtt_ms}ms"),
            t_cold.elapsed().as_secs_f64() * 1000.0,
            cold.wire_bytes_fetched,
            0,
            cold.total_block_reads as u64,
        );
        traversal_benchmarks.push(cold);

        // Game-server predictive spatial prefetch (lookahead = 2 cells, 4 parallel keep-alive HTTP conns)
        let t_pref = Instant::now();
        let pref = run_traversal_experiment(addr, &wp_cells, cache_quota_bytes, rtt_ms, 2, 4, travel_ms)?;
        emit_stage(
            run_id,
            &format!("traversal_prefetch_rtt_{rtt_ms}ms"),
            t_pref.elapsed().as_secs_f64() * 1000.0,
            pref.wire_bytes_fetched,
            0,
            pref.total_block_reads as u64,
        );
        traversal_benchmarks.push(pref);

        srv.shutdown();
    }

    Ok(FullBenchSummary {
        total_containers: containers.len(),
        total_utoc_mb: total_utoc_bytes as f64 / (1024.0 * 1024.0),
        total_ucas_mb: total_ucas_bytes as f64 / (1024.0 * 1024.0),
        total_entries,
        total_blocks,
        oodle_blocks,
        uncompressed_blocks,
        top_working_sets: working_sets,
        zstd_benchmarks,
        localhost_benchmarks,
        traversal_benchmarks,
    })
}

// Working-set analysis (moved from `utoc.rs` in Wave 3I so the container shim
// stays <=250 lines; re-exported as `crate::utoc::*` for API compatibility).

/// Categorize a virtual asset path into a high-level map/subsystem bucket for working-set analysis.
pub fn classify_asset_bucket(path: &str) -> String {
    let p = normalize_virtual_path(path);
    let parts: Vec<&str> = p.split('/').collect();
    const TOP: [&str; 9] = [
        "Maps",
        "Mods",
        "PrimalEarth",
        "Genesis",
        "Genesis2",
        "Aberration",
        "Extinction",
        "ScorchedEarth",
        "Plugins",
    ];
    if parts.len() >= 2 && TOP.iter().any(|b| parts[0].eq_ignore_ascii_case(b)) {
        return format!("{}/{}", parts[0], parts[1]);
    }
    if !parts.is_empty() {
        parts[0].to_string()
    } else {
        "Other".to_string()
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct BucketStats {
    pub bucket: String,
    pub files: usize,
    pub unique_blocks: usize,
    pub compressed_bytes: u64,
    pub uncompressed_bytes: u64,
    pub pct_of_total_ucas: f64,
}

/// Compute per-bucket working-set size across all loaded containers.
pub fn analyze_working_sets(containers: &[IoStoreContainer]) -> (u64, Vec<BucketStats>) {
    let total_ucas: u64 = containers.iter().map(|c| c.ucas_size).sum();
    let mut per_bucket: HashMap<String, HashMap<usize, Vec<usize>>> = HashMap::new();
    let mut file_counts: HashMap<String, usize> = HashMap::new();
    for (c_idx, c) in containers.iter().enumerate() {
        for f in &c.files {
            let bucket = classify_asset_bucket(&f.path);
            *file_counts.entry(bucket.clone()).or_default() += 1;
            per_bucket
                .entry(bucket)
                .or_default()
                .entry(c_idx)
                .or_default()
                .push(f.toc_entry_index as usize);
        }
    }
    let mut stats: Vec<BucketStats> = per_bucket
        .into_iter()
        .map(|(bucket, by_c)| {
            let (mut blocks, mut comp, mut uncomp) = (0usize, 0u64, 0u64);
            for (c_idx, entries) in by_c {
                let (b, cb, ub) = containers[c_idx].unique_block_bytes(&entries);
                blocks += b;
                comp += cb;
                uncomp += ub;
            }
            let pct = if total_ucas > 0 {
                (comp as f64 / total_ucas as f64) * 100.0
            } else {
                0.0
            };
            BucketStats {
                files: file_counts.get(&bucket).copied().unwrap_or(0),
                bucket,
                unique_blocks: blocks,
                compressed_bytes: comp,
                uncompressed_bytes: uncomp,
                pct_of_total_ucas: pct,
            }
        })
        .collect();
    stats.sort_by(|a, b| b.compressed_bytes.cmp(&a.compressed_bytes));
    (total_ucas, stats)
}
