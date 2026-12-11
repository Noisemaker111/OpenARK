use asa_client_stream::bench::{emit_stage, run_full_benchmark};
use asa_client_stream::cache::PersistentDiskLru;
use asa_client_stream::config::{DEFAULT_LISTEN_ADDR, parse_daemon_args, resolve_daemon_config};
use asa_client_stream::daemon::run_daemon;
use asa_client_stream::origin::HttpOriginClient;
use asa_client_stream::readahead::{ContainerLayout, ReadaheadConfig, replay_offline};
use asa_client_stream::readahead_bench::{
    LINK_BYTES_PER_S, STEAM_CDN_STREAM_BYTES_PER_S, TraceBenchConfig, load_lru_trace_windows, run_trace_bench,
    windows_to_block_reads,
};
use asa_client_stream::server::{LiveIoStoreServer, ProxyBackend, StreamHttpClient, WireCompression};
use asa_client_stream::utoc::{IoStoreContainer, load_paks_dir};
use asa_client_stream::{DEFAULT_PAK99_UTOC, DEFAULT_STREAM_LRU_INDEX};
use std::env;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

fn arg_val(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1).cloned())
}

fn current_exe_dir() -> PathBuf {
    env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from))
        .unwrap_or_else(|| env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

fn print_usage() {
    eprintln!(
        "Usage:\n  \
         asa-client-stream [daemon|proxy] [--from-config [path]] [--origin <url>] [--listen|--bind <addr>]\n    \
           [--cache-dir <dir>] [--cache-mb <MiB>] [--ram-mb <MiB>] [--utoc <path>... | --paks-dir <dir>]\n    \
           [--virtual-container <name>...] [--sidecar-dir <dir>] [--force-origin] [--no-readahead] [--watch-pid <pid>]\n  \
         asa-client-stream <bench|serve|prove-cdn|bench-readahead> [options]\n\n\
         Zero-CLI default: reads sibling <exe_dir>/ark-stream.json (listen_addr defaults to {DEFAULT_LISTEN_ADDR}).\n\
         Precedence: CLI > env (ASA_STREAM_*) > ark-stream.json > defaults."
    );
}

fn blake3_160_hex(bytes: &[u8]) -> String {
    let h = blake3::hash(bytes);
    let mut s = String::with_capacity(40);
    for &b in &h.as_bytes()[..20] {
        use std::fmt::Write as _;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

fn run_prove_cdn(args: &[String]) -> io::Result<()> {
    let utoc_path = arg_val(args, "--utoc").unwrap_or_else(|| {
        r"C:\Program Files (x86)\Steam\steamapps\common\ARK Survival Ascended\ShooterGame\Content\Paks\pakchunk99-Windows.utoc".to_string()
    });
    let verify_ucas = arg_val(args, "--verify-ucas").unwrap_or_else(|| {
        PathBuf::from(&utoc_path)
            .with_extension("ucas")
            .to_string_lossy()
            .to_string()
    });
    let origin_url = arg_val(args, "--origin").unwrap_or_else(|| "http://127.0.0.1:8089".to_string());
    let cache_dir = arg_val(args, "--cache-dir").unwrap_or_else(|| {
        std::env::temp_dir()
            .join(format!("asa_prove_cdn_lru_{}", std::process::id()))
            .to_string_lossy()
            .to_string()
    });
    let cache_mb: u64 = arg_val(args, "--cache-mb").and_then(|s| s.parse().ok()).unwrap_or(2048);
    let max_chunks: usize = arg_val(args, "--chunks").and_then(|s| s.parse().ok()).unwrap_or(10);
    let sidecar_dir = arg_val(args, "--sidecar-dir").map(PathBuf::from);
    let include_headers = args.iter().any(|a| a == "--verify-headers");

    let _ = std::fs::remove_dir_all(&cache_dir);
    let container = IoStoreContainer::open(&utoc_path)?;

    // Select diverse cold BulkData (.ubulk, chunk_type == 2) texture chunks spanning 256 KiB .. 4 MiB
    // (plus optional FIoContainerHeader chunk_type == 6 ranges when --verify-headers is set).
    let mut candidates: Vec<(usize, u64, u64, usize, String)> = Vec::new();
    let mut header_picks: Vec<(usize, u64, u64, usize, String)> = Vec::new();
    let mut entry_to_path: std::collections::HashMap<u32, String> = std::collections::HashMap::new();
    for f in &container.files {
        entry_to_path.insert(f.toc_entry_index, f.path.clone());
    }
    for (ei, cid) in container.chunk_ids.iter().enumerate() {
        let ct = cid.chunk_type();
        if include_headers && ct == 6 {
            if let Some(br) = container.blocks_for_entry(ei) {
                if br.start < br.end {
                    let first = container.compression_blocks[br.start];
                    let last = container.compression_blocks[br.end - 1];
                    let start = first.offset;
                    let end = last.offset + last.compressed_size as u64 - 1;
                    header_picks.push((ei, start, end, br.end - br.start, "FIoContainerHeader".to_string()));
                }
            }
            continue;
        }
        if ct != 2 {
            continue;
        }
        if let Some(br) = container.blocks_for_entry(ei) {
            if br.start >= br.end {
                continue;
            }
            let first = container.compression_blocks[br.start];
            let last = container.compression_blocks[br.end - 1];
            let start = first.offset;
            let end = last.offset + last.compressed_size as u64 - 1;
            let span = end - start + 1;
            if (256 * 1024..=3 * 1024 * 1024).contains(&span) {
                let p = entry_to_path
                    .get(&(ei as u32))
                    .cloned()
                    .unwrap_or_else(|| format!("entry_{ei}"));
                candidates.push((ei, start, end, br.end - br.start, p));
            }
        }
    }
    // Spread picks evenly across the container so we hit distinct cold Steam CDN chunks
    let step = (candidates.len() / max_chunks.max(1)).max(1);
    let mut picks: Vec<_> = header_picks;
    picks.extend(candidates.into_iter().step_by(step).take(max_chunks));
    if picks.is_empty() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no BulkData candidates found"));
    }

    let containers = Arc::new(vec![container]);
    let mut truth_file = File::open(&verify_ucas)?;
    let mut truth_hashes: Vec<(String, usize)> = Vec::with_capacity(picks.len());
    for &(_, start, end, _, _) in &picks {
        let len = (end - start + 1) as usize;
        truth_file.seek(SeekFrom::Start(start))?;
        let mut buf = vec![0u8; len];
        truth_file.read_exact(&mut buf)?;
        truth_hashes.push((blake3_160_hex(&buf), len));
    }

    // Pass 1 (COLD): fetch from Valve $0 Steam CDN via on-demand-cdn.ts -> client-stream proxy -> PersistentDiskLru
    let cap_bytes = cache_mb * 1024 * 1024;
    let ram_bytes = (64 * 1024 * 1024).min(cap_bytes);
    let mut cold_ms = Vec::with_capacity(picks.len());
    let mut warm_ms = Vec::with_capacity(picks.len());
    let mut cold_bytes_total = 0u64;
    let cold_wall_ms: f64;
    let warm_wall_ms: f64;
    let mut bit_exact_matches = 0usize;
    let mut chunk_details = Vec::with_capacity(picks.len());
    let origin_fetches_cold: u64;
    let origin_fetches_warm: u64;
    let mut cas_bytes_after_cold = 0u64;

    {
        let lru = PersistentDiskLru::open(&cache_dir, cap_bytes, ram_bytes)?;
        let origin_client = HttpOriginClient::new(&origin_url)?;
        let proxy = ProxyBackend::with_multi_container_options(
            origin_client,
            lru,
            true,
            containers.clone(),
            None,
            &[],
            sidecar_dir.as_deref(),
        )?;
        let srv = LiveIoStoreServer::start_with_proxy(
            containers.clone(),
            "127.0.0.1:0",
            WireCompression::Passthrough,
            0,
            Some(proxy.clone()),
        )?;

        let mut client = StreamHttpClient::connect(srv.addr)?;

        let t_cold_all = Instant::now();
        for (idx, &(ei, start, end, nblks, ref vpath)) in picks.iter().enumerate() {
            let t0 = Instant::now();
            let (got, _) = client.fetch_ucas_range(0, start, end)?;
            let dt = t0.elapsed().as_secs_f64() * 1000.0;
            let got_hash = blake3_160_hex(&got);
            let (ref exp_hash, exp_len) = truth_hashes[idx];
            let ok = got.len() == exp_len && got_hash == *exp_hash;
            if ok {
                bit_exact_matches += 1;
            }
            cold_ms.push(dt);
            cold_bytes_total += got.len() as u64;
            chunk_details.push(serde_json::json!({
                "entry_idx": ei,
                "path": vpath,
                "blocks": nblks,
                "bytes": got.len(),
                "blake3_160": got_hash,
                "parity_ok": ok,
                "cold_ms": (dt * 100.0).round() / 100.0,
            }));
        }
        cold_wall_ms = t_cold_all.elapsed().as_secs_f64() * 1000.0;
        origin_fetches_cold = srv.counters.origin_fetches.load(Ordering::Relaxed);

        // Pass 2 (WARM IN-PROCESS): verify 0 extra origin fetches
        let t_warm_all = Instant::now();
        for (idx, &(_, start, end, _, _)) in picks.iter().enumerate() {
            let t0 = Instant::now();
            let (got, _) = client.fetch_ucas_range(0, start, end)?;
            let dt = t0.elapsed().as_secs_f64() * 1000.0;
            if blake3_160_hex(&got) != truth_hashes[idx].0 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "warm parity mismatch"));
            }
            warm_ms.push(dt);
        }
        warm_wall_ms = t_warm_all.elapsed().as_secs_f64() * 1000.0;
        origin_fetches_warm = srv.counters.origin_fetches.load(Ordering::Relaxed) - origin_fetches_cold;

        proxy.flush_cache()?;
        if let Some(m) = proxy.cache_metrics() {
            cas_bytes_after_cold = m.cas_file_bytes;
        }
        srv.shutdown();
    }

    // Pass 3 (WARM AFTER RESTART): brand-new server + reopened PersistentDiskLru -> 0 origin fetches!
    let mut restart_ms = Vec::with_capacity(picks.len());
    let origin_fetches_restart;
    let restored_blocks;
    {
        let lru = PersistentDiskLru::open(&cache_dir, cap_bytes, ram_bytes)?;
        restored_blocks = lru.metrics.restored_from_disk;
        let origin_client = HttpOriginClient::new(&origin_url)?;
        let proxy = ProxyBackend::with_multi_container_options(
            origin_client,
            lru,
            true,
            containers.clone(),
            None,
            &[],
            sidecar_dir.as_deref(),
        )?;
        let srv = LiveIoStoreServer::start_with_proxy(
            containers.clone(),
            "127.0.0.1:0",
            WireCompression::Passthrough,
            0,
            Some(proxy),
        )?;
        let mut client = StreamHttpClient::connect(srv.addr)?;
        for (idx, &(_, start, end, _, _)) in picks.iter().enumerate() {
            let t0 = Instant::now();
            let (got, _) = client.fetch_ucas_range(0, start, end)?;
            let dt = t0.elapsed().as_secs_f64() * 1000.0;
            if blake3_160_hex(&got) != truth_hashes[idx].0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "post-restart parity mismatch",
                ));
            }
            restart_ms.push(dt);
        }
        origin_fetches_restart = srv.counters.origin_fetches.load(Ordering::Relaxed);
        srv.shutdown();
    }

    let _ = std::fs::remove_dir_all(&cache_dir);

    let median = |vals: &[f64]| -> f64 {
        let mut s = vals.to_vec();
        s.sort_by(|a, b| a.partial_cmp(b).unwrap());
        s[s.len() / 2]
    };
    let mean = |vals: &[f64]| -> f64 { vals.iter().sum::<f64>() / vals.len().max(1) as f64 };
    let cold_mb_s = (cold_bytes_total as f64 / 1e6) / (cold_wall_ms / 1000.0).max(0.001);
    let warm_mb_s = (cold_bytes_total as f64 / 1e6) / (warm_wall_ms / 1000.0).max(0.001);

    let summary = serde_json::json!({
        "chunks_tested": picks.len(),
        "bit_exact_blake3_160_matches": bit_exact_matches,
        "total_bytes_verified": cold_bytes_total,
        "total_mib_verified": ((cold_bytes_total as f64 / 1_048_576.0) * 100.0).round() / 100.0,
        "cold_wall_ms": (cold_wall_ms * 10.0).round() / 10.0,
        "cold_p50_ms": (median(&cold_ms) * 100.0).round() / 100.0,
        "cold_mean_ms": (mean(&cold_ms) * 100.0).round() / 100.0,
        "cold_bandwidth_mb_s": (cold_mb_s * 100.0).round() / 100.0,
        "warm_ram_p50_ms": (median(&warm_ms) * 100.0).round() / 100.0,
        "warm_ram_mean_ms": (mean(&warm_ms) * 100.0).round() / 100.0,
        "warm_ram_bandwidth_mb_s": (warm_mb_s * 100.0).round() / 100.0,
        "warm_post_restart_disk_p50_ms": (median(&restart_ms) * 100.0).round() / 100.0,
        "warm_post_restart_disk_mean_ms": (mean(&restart_ms) * 100.0).round() / 100.0,
        "origin_fetches_cold": origin_fetches_cold,
        "origin_fetches_warm": origin_fetches_warm,
        "origin_fetches_post_restart": origin_fetches_restart,
        "restored_blocks_after_restart": restored_blocks,
        "cas_bytes_on_disk": cas_bytes_after_cold,
        "cache_cap_mb": cache_mb,
        "chunks": chunk_details,
    });
    println!("{}", serde_json::to_string_pretty(&summary).unwrap());
    if bit_exact_matches != picks.len() || origin_fetches_warm != 0 || origin_fetches_restart != 0 {
        std::process::exit(2);
    }
    Ok(())
}

/// `bench-readahead [--utoc <pakchunk99.utoc>] [--trace <lru_index.json>] [--rtt-ms 25] [--segments 4]
/// [--segment-reads 60]`: replay a real session's demand trace (stratified segments) through the proxy
/// against a simulated SteamPipe origin, readahead off vs on, and print both reports as JSON.
fn run_bench_readahead(args: &[String]) -> io::Result<()> {
    let utoc = arg_val(args, "--utoc").unwrap_or_else(|| DEFAULT_PAK99_UTOC.to_string());
    let trace = arg_val(args, "--trace").unwrap_or_else(|| DEFAULT_STREAM_LRU_INDEX.to_string());
    let rtt_ms: u64 = arg_val(args, "--rtt-ms").and_then(|s| s.parse().ok()).unwrap_or(25);
    let segs: usize = arg_val(args, "--segments").and_then(|s| s.parse().ok()).unwrap_or(4);
    let seg: usize = arg_val(args, "--segment-reads")
        .and_then(|s| s.parse().ok())
        .unwrap_or(60);
    let container = IoStoreContainer::open(&utoc)?;
    let windows = load_lru_trace_windows(std::path::Path::new(&trace), &container)?;
    let stride = (windows.len() / segs.max(1)).max(seg);
    let in_sample = |i: usize| (i % stride) < seg && i / stride < segs;
    let sample: Vec<u64> = windows
        .iter()
        .enumerate()
        .filter(|(i, _)| in_sample(*i))
        .map(|(_, w)| *w)
        .collect();
    let train: Vec<u64> = windows
        .iter()
        .enumerate()
        .filter(|(i, _)| !in_sample(*i))
        .map(|(_, w)| *w)
        .collect();
    let hazard = replay_offline(
        &ContainerLayout::build(&container),
        &windows_to_block_reads(&container, &train),
        ReadaheadConfig::default(),
    )
    .hazard;
    let containers = Arc::new(vec![container]);
    let base = TraceBenchConfig {
        rtt: Duration::from_millis(rtt_ms),
        stream_bytes_per_s: STEAM_CDN_STREAM_BYTES_PER_S,
        link_bytes_per_s: LINK_BYTES_PER_S,
        consume: Duration::from_micros(250),
        cache_cap_bytes: 1024 * 1024 * 1024,
        readahead: None,
    };
    let cold = run_trace_bench(containers.clone(), &sample, &base)?;
    let warm = run_trace_bench(
        containers,
        &sample,
        &TraceBenchConfig {
            readahead: Some(ReadaheadConfig {
                hazard_seed: Some(hazard),
                ..Default::default()
            }),
            ..base
        },
    )?;
    for (label, r) in [("cold", &cold), ("readahead", &warm)] {
        emit_stage(
            "readahead-trace",
            &format!("{label}_rtt{rtt_ms}"),
            r.wall_ms,
            r.origin_bytes,
            r.demand_bytes,
            r.reads as u64,
        );
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({ "cold": cold, "readahead": warm })).unwrap()
    );
    Ok(())
}

fn run_cli() -> io::Result<()> {
    let args: Vec<String> = env::args().collect();
    let first = args.get(1).map(|s| s.as_str());

    match first {
        Some("-h") | Some("--help") | Some("help") => {
            print_usage();
            return Ok(());
        }
        None => {
            let exe_dir = current_exe_dir();
            let cli = parse_daemon_args(&[])?;
            let cfg = resolve_daemon_config(&cli, &exe_dir, |k| env::var(k).ok())?;
            let _ = run_daemon(&cfg, &exe_dir)?;
            return Ok(());
        }
        Some(flag) if flag.starts_with('-') => {
            let daemon_args = &args[1..];
            if daemon_args.iter().any(|a| a == "-h" || a == "--help") {
                print_usage();
                return Ok(());
            }
            let exe_dir = current_exe_dir();
            let cli = parse_daemon_args(daemon_args)?;
            let cfg = resolve_daemon_config(&cli, &exe_dir, |k| env::var(k).ok())?;
            let _ = run_daemon(&cfg, &exe_dir)?;
            return Ok(());
        }
        Some("daemon") | Some("proxy") => {
            let daemon_args = &args[2..];
            if daemon_args.iter().any(|a| a == "-h" || a == "--help") {
                print_usage();
                return Ok(());
            }
            let exe_dir = current_exe_dir();
            let cli = parse_daemon_args(daemon_args)?;
            let cfg = resolve_daemon_config(&cli, &exe_dir, |k| env::var(k).ok())?;
            let _ = run_daemon(&cfg, &exe_dir)?;
            return Ok(());
        }
        Some("bench") => {
            let paks_dir = args
                .get(2)
                .map(|s| s.as_str())
                .unwrap_or(r"C:\Users\Jk101\asa-server\server\ShooterGame\Content\Paks");
            let summary = run_full_benchmark(paks_dir)?;
            println!("{}", serde_json::to_string_pretty(&summary).unwrap());
        }
        Some("serve") => {
            let paks_dir = args
                .get(2)
                .map(|s| s.as_str())
                .unwrap_or(r"C:\Users\Jk101\asa-server\server\ShooterGame\Content\Paks");
            let bind = args.get(3).map(|s| s.as_str()).unwrap_or("127.0.0.1:8088");
            let containers = Arc::new(load_paks_dir(paks_dir)?);
            let srv = LiveIoStoreServer::start(containers.clone(), bind, WireCompression::AdaptiveZstd, 0)?;
            println!(
                "Live UE 5.8.3 IoStore server listening on http://{} ({} containers)",
                srv.addr,
                containers.len()
            );
            loop {
                thread::sleep(Duration::from_secs(60));
            }
        }
        Some("prove-cdn") => {
            run_prove_cdn(&args)?;
        }
        Some("bench-readahead") => {
            run_bench_readahead(&args)?;
        }
        Some(other) => {
            eprintln!("asa-client-stream error: unknown subcommand '{other}'");
            print_usage();
            std::process::exit(1);
        }
    }
    Ok(())
}

fn main() {
    if let Err(e) = run_cli() {
        eprintln!("asa-client-stream error: {e}");
        std::process::exit(1);
    }
}
