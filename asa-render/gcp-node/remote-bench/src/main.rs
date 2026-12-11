//! Real-internet WAN benchmark client against the live GCP `asa-client-stream` server.
//! Reuses `asa_client_stream`'s exact `.utoc` parser, `StreamHttpClient`, and `run_traversal_experiment`
//! so every number is 100% apples-to-apples with the local prototype baseline.

use asa_client_stream::bench::{emit_stage, LatencyBenchReport};
use asa_client_stream::prefetch::{
    build_island_wp_cells, percentile, run_traversal_experiment, TraversalReport,
};
use asa_client_stream::server::StreamHttpClient;
use asa_client_stream::utoc::load_paks_dir;
use std::env;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Instant;

#[derive(Debug, serde::Serialize)]
struct RttSummary {
    samples: usize,
    min_ms: f64,
    p50_ms: f64,
    avg_ms: f64,
    p95_ms: f64,
    max_ms: f64,
}

#[derive(Debug, serde::Serialize)]
struct WanBenchSummary {
    target_addr: String,
    utoc_containers: usize,
    integrity_verified_blocks: usize,
    http_ttfb_rtt: RttSummary,
    wan_benchmarks: Vec<LatencyBenchReport>,
    wan_traversals: Vec<TraversalReport>,
    total_egress_mib: f64,
}

fn probe_http_health_rtt(addr: SocketAddr, count: usize) -> io::Result<RttSummary> {
    let stream = TcpStream::connect(addr)?;
    stream.set_nodelay(true)?;
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
    let mut samples = Vec::with_capacity(count);
    let req = b"GET /health HTTP/1.1\r\nHost: gcp\r\nConnection: keep-alive\r\n\r\n";

    // 2 warm-up requests so TCP slow-start / handshake isn't mixed into steady RTT
    for i in 0..(count + 2) {
        let t0 = Instant::now();
        writer.write_all(req)?;
        writer.flush()?;
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let mut content_len = 0usize;
        loop {
            line.clear();
            reader.read_line(&mut line)?;
            if line == "\r\n" || line == "\n" || line.is_empty() {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                if k.trim().eq_ignore_ascii_case("content-length") {
                    content_len = v.trim().parse().unwrap_or(0);
                }
            }
        }
        let mut body = vec![0u8; content_len];
        io::Read::read_exact(&mut reader, &mut body)?;
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        if i >= 2 {
            samples.push(ms);
        }
    }

    samples.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let avg = samples.iter().sum::<f64>() / samples.len().max(1) as f64;
    Ok(RttSummary {
        samples: samples.len(),
        min_ms: samples.first().copied().unwrap_or(0.0),
        p50_ms: percentile(&samples, 0.50),
        avg_ms: avg,
        p95_ms: percentile(&samples, 0.95),
        max_ms: samples.last().copied().unwrap_or(0.0),
    })
}

fn main() -> io::Result<()> {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        eprintln!("Usage: gcp-remote-bench <ip:port> [local_paks_dir]");
        std::process::exit(2);
    }
    let addr: SocketAddr = args[1]
        .parse()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("bad addr: {e}")))?;
    let paks_dir = args
        .get(2)
        .map(|s| s.as_str())
        .unwrap_or(r"C:\Users\Jk101\asa-server\server\ShooterGame\Content\Paks");

    let run_id = "gcp-wan-bench";
    let t_utoc = Instant::now();
    let containers = load_paks_dir(paks_dir)?;
    emit_stage(
        run_id,
        "load_local_utoc_manifests",
        t_utoc.elapsed().as_secs_f64() * 1000.0,
        containers.iter().map(|c| c.utoc_size).sum(),
        0,
        containers.len() as u64,
    );

    // 1. Real HTTP/1.1 keep-alive TTFB RTT (20 steady samples)
    let t_rtt = Instant::now();
    let http_ttfb_rtt = probe_http_health_rtt(addr, 20)?;
    emit_stage(
        run_id,
        "http_health_ttfb_rtt_20x",
        t_rtt.elapsed().as_secs_f64() * 1000.0,
        0,
        0,
        20,
    );

    // Build exact same 20-cell TheIslandSubMaps workload (2,423 unique blocks, 56.79 MiB)
    let wp_cells = build_island_wp_cells(&containers, 20);
    let sample_2048: Vec<(u16, u32)> = wp_cells
        .iter()
        .flat_map(|c| c.blocks.iter().map(|k| (k.container_idx, k.block_idx)))
        .take(2048)
        .collect();
    let sample_128: Vec<(u16, u32)> = sample_2048.iter().take(128).copied().collect();

    // 2. Byte-for-byte integrity check: remote GCP `.ucas` blocks MUST match local disk `.ucas` verbatim!
    let mut verified_blocks = 0usize;
    {
        let mut client = StreamHttpClient::connect(addr)?;
        for &(ci, bi) in sample_128.iter().take(16) {
            let (remote_bytes, _) = client.fetch_block(ci as usize, bi as usize)?;
            let mut f = File::open(&containers[ci as usize].ucas_path)?;
            let local_bytes = containers[ci as usize].read_raw_block(&mut f, bi as usize)?;
            if remote_bytes != local_bytes {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "integrity mismatch on container {ci} block {bi}: remote {}B != local {}B",
                        remote_bytes.len(),
                        local_bytes.len()
                    ),
                ));
            }
            verified_blocks += 1;
        }
    }

    let mut total_egress_bytes: u64 = 0;
    let mut wan_benchmarks = Vec::new();

    // 3a. Single-block sequential HTTP/1.1 keep-alive GET /block (128 blocks over real WAN)
    {
        let mut client = StreamHttpClient::connect(addr)?;
        let mut lats = Vec::with_capacity(sample_128.len());
        let mut bytes = 0usize;
        let t = Instant::now();
        for &(ci, bi) in &sample_128 {
            let (_buf, st) = client.fetch_block(ci as usize, bi as usize)?;
            lats.push(st.latency_us as f64 / 1000.0);
            bytes += st.raw_bytes;
            total_egress_bytes += st.wire_bytes as u64;
        }
        let wall_ms = t.elapsed().as_secs_f64() * 1000.0;
        lats.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let mb = bytes as f64 / (1024.0 * 1024.0);
        emit_stage(run_id, "wan_single_block_128", wall_ms, bytes as u64, 0, sample_128.len() as u64);
        wan_benchmarks.push(LatencyBenchReport {
            label: "wan_http_keepalive_single_block_128".to_string(),
            blocks: sample_128.len(),
            total_mb: mb,
            wall_ms,
            throughput_mb_s: mb / (wall_ms / 1000.0),
            p50_ms: percentile(&lats, 0.50),
            p95_ms: percentile(&lats, 0.95),
            p99_ms: percentile(&lats, 0.99),
            max_ms: lats.last().copied().unwrap_or(0.0),
        });
    }

    // 3b. UE5 IAS-style HTTP 206 Range GET /ucas/<c> (128 blocks over real WAN)
    {
        let mut client = StreamHttpClient::connect(addr)?;
        let mut lats = Vec::with_capacity(sample_128.len());
        let mut bytes = 0usize;
        let t = Instant::now();
        for &(ci, bi) in &sample_128 {
            let blk = containers[ci as usize].compression_blocks[bi as usize];
            let (_buf, st) = client.fetch_ucas_range(
                ci as usize,
                blk.offset,
                blk.offset + blk.compressed_size as u64 - 1,
            )?;
            lats.push(st.latency_us as f64 / 1000.0);
            bytes += st.raw_bytes;
            total_egress_bytes += st.wire_bytes as u64;
        }
        let wall_ms = t.elapsed().as_secs_f64() * 1000.0;
        lats.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let mb = bytes as f64 / (1024.0 * 1024.0);
        emit_stage(run_id, "wan_range_206_128", wall_ms, bytes as u64, 0, sample_128.len() as u64);
        wan_benchmarks.push(LatencyBenchReport {
            label: "wan_http_range_206_ue5_ias_128".to_string(),
            blocks: sample_128.len(),
            total_mb: mb,
            wall_ms,
            throughput_mb_s: mb / (wall_ms / 1000.0),
            p50_ms: percentile(&lats, 0.50),
            p95_ms: percentile(&lats, 0.95),
            p99_ms: percentile(&lats, 0.99),
            max_ms: lats.last().copied().unwrap_or(0.0),
        });
    }

    // 3c. 1-Connection coalesced 32-block batch POST /batch (2,048 blocks = 47.08 MiB)
    {
        let mut client = StreamHttpClient::connect(addr)?;
        let mut lats = Vec::new();
        let mut bytes = 0usize;
        let t = Instant::now();
        for chunk in sample_2048.chunks(32) {
            let (_bufs, st) = client.fetch_batch(chunk)?;
            lats.push(st.latency_us as f64 / 1000.0);
            bytes += st.raw_bytes;
            total_egress_bytes += st.wire_bytes as u64;
        }
        let wall_ms = t.elapsed().as_secs_f64() * 1000.0;
        lats.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let mb = bytes as f64 / (1024.0 * 1024.0);
        emit_stage(run_id, "wan_1conn_batch32_2048", wall_ms, bytes as u64, 0, sample_2048.len() as u64);
        wan_benchmarks.push(LatencyBenchReport {
            label: "wan_http_1conn_coalesced_batch32_2048".to_string(),
            blocks: sample_2048.len(),
            total_mb: mb,
            wall_ms,
            throughput_mb_s: mb / (wall_ms / 1000.0),
            p50_ms: percentile(&lats, 0.50),
            p95_ms: percentile(&lats, 0.95),
            p99_ms: percentile(&lats, 0.99),
            max_ms: lats.last().copied().unwrap_or(0.0),
        });
    }

    // 3d. 8-Connection parallel coalesced 32-block batch POST /batch (ias.HttpConnectionCount=8, 2,048 blocks = 47.08 MiB)
    {
        let num_workers = 8usize;
        let per_w = (sample_2048.len() + num_workers - 1) / num_workers;
        let t = Instant::now();
        let mut handles = Vec::new();
        for chunk in sample_2048.chunks(per_w.max(1)) {
            let owned = chunk.to_vec();
            handles.push(std::thread::spawn(move || -> io::Result<(usize, u64, Vec<f64>)> {
                let mut client = StreamHttpClient::connect(addr)?;
                let mut bytes = 0usize;
                let mut wire = 0u64;
                let mut lats = Vec::new();
                for sub in owned.chunks(32) {
                    let (_bufs, st) = client.fetch_batch(sub)?;
                    bytes += st.raw_bytes;
                    wire += st.wire_bytes as u64;
                    lats.push(st.latency_us as f64 / 1000.0);
                }
                Ok((bytes, wire, lats))
            }));
        }
        let mut bytes = 0usize;
        let mut lats = Vec::new();
        for h in handles {
            let (b, w, mut l) = h.join().unwrap()?;
            bytes += b;
            total_egress_bytes += w;
            lats.append(&mut l);
        }
        let wall_ms = t.elapsed().as_secs_f64() * 1000.0;
        lats.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let mb = bytes as f64 / (1024.0 * 1024.0);
        emit_stage(run_id, "wan_8conn_batch32_2048", wall_ms, bytes as u64, 0, sample_2048.len() as u64);
        wan_benchmarks.push(LatencyBenchReport {
            label: "wan_http_8conn_parallel_batch32_2048".to_string(),
            blocks: sample_2048.len(),
            total_mb: mb,
            wall_ms,
            throughput_mb_s: mb / (wall_ms / 1000.0),
            p50_ms: percentile(&lats, 0.50),
            p95_ms: percentile(&lats, 0.95),
            p99_ms: percentile(&lats, 0.99),
            max_ms: lats.last().copied().unwrap_or(0.0),
        });
    }

    // 4. Real-internet 20-cell TheIslandSubMaps traversal (2,423 unique blocks, 56.79 MiB):
    //    (a) Cold on-demand fetch (no prefetch)
    //    (b) Game-server predictive spatial prefetch (lookahead=2 cells, 4 keep-alive workers, 250ms accelerated travel)
    //    (c) Game-server predictive spatial prefetch (lookahead=2 cells, 4 keep-alive workers, 500ms travel — still 17x faster than real 8.5s flyer!)
    let rtt_rounded = http_ttfb_rtt.p50_ms.round() as u64;
    let cache_quota = 256 * 1024 * 1024;
    let mut wan_traversals = Vec::new();

    let t_cold = Instant::now();
    let cold = run_traversal_experiment(addr, &wp_cells, cache_quota, rtt_rounded, 0, 1, 0)?;
    total_egress_bytes += cold.wire_bytes_fetched;
    emit_stage(
        run_id,
        "wan_traversal_20cell_cold",
        t_cold.elapsed().as_secs_f64() * 1000.0,
        cold.wire_bytes_fetched,
        0,
        cold.total_block_reads as u64,
    );
    wan_traversals.push(cold);

    let t_pref250 = Instant::now();
    let mut pref250 = run_traversal_experiment(addr, &wp_cells, cache_quota, rtt_rounded, 2, 4, 250)?;
    pref250.mode = "wan_predictive_lookahead_2_workers_4_travel250ms".to_string();
    total_egress_bytes += pref250.wire_bytes_fetched;
    emit_stage(
        run_id,
        "wan_traversal_20cell_prefetch_250ms",
        t_pref250.elapsed().as_secs_f64() * 1000.0,
        pref250.wire_bytes_fetched,
        0,
        pref250.total_block_reads as u64,
    );
    wan_traversals.push(pref250);

    let t_pref500 = Instant::now();
    let mut pref500 = run_traversal_experiment(addr, &wp_cells, cache_quota, rtt_rounded, 2, 4, 500)?;
    pref500.mode = "wan_predictive_lookahead_2_workers_4_travel500ms".to_string();
    total_egress_bytes += pref500.wire_bytes_fetched;
    emit_stage(
        run_id,
        "wan_traversal_20cell_prefetch_500ms",
        t_pref500.elapsed().as_secs_f64() * 1000.0,
        pref500.wire_bytes_fetched,
        0,
        pref500.total_block_reads as u64,
    );
    wan_traversals.push(pref500);

    let summary = WanBenchSummary {
        target_addr: addr.to_string(),
        utoc_containers: containers.len(),
        integrity_verified_blocks: verified_blocks,
        http_ttfb_rtt,
        wan_benchmarks,
        wan_traversals,
        total_egress_mib: total_egress_bytes as f64 / (1024.0 * 1024.0),
    };
    println!("{}", serde_json::to_string_pretty(&summary).unwrap());
    Ok(())
}
