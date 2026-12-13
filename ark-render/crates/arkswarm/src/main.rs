//! CLI entry point for `arkswarm run` and `arkswarm ladder`.
use ark_metrics::Variant;
use arkswarm::protocol::ARK_DEFAULT_BUILD_ID;
use arkswarm::runner::{LadderConfig, SwarmConfig, run_ladder, run_swarm};
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

fn usage() -> ! {
    eprintln!(
        "Usage:
  arkswarm run --addr <host:port> --bots <N> [--ramp-ms <ms>] [--duration <s>, 0 = until SIGINT/SIGTERM]
               [--ready-file <path>] [--password <pw>] [--netspeed <bps>] [--build-id <361>]
               [--map <TheIsland>] [--map-path <path>] [--variant <ours|stock>]
               [--keepalive-ms <250>] [--handshake-timeout <s>] [--out <run.json>] [--verbose]

  arkswarm ladder --addr <host:port> --steps <1,10,30,70,100> [--step-s <30>]
                  [--ramp-ms <25>] [--cooldown-s <3>] [--password <pw>]
                  [--netspeed <bps>] [--build-id <361>] [--map <TheIsland>]
                  [--variant <ours|stock>] [--out <ladder.json>] [--verbose]"
    );
    std::process::exit(2);
}

fn resolve_addr(raw: &str) -> Result<SocketAddr, String> {
    raw.to_socket_addrs()
        .map_err(|e| format!("failed to resolve '{raw}': {e}"))?
        .next()
        .ok_or_else(|| format!("no socket address resolved for '{raw}'"))
}

fn default_map_path(map: &str) -> String {
    match map.to_ascii_lowercase().as_str() {
        "theisland" | "island" => "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
        "ragnarok" => "/Game/Mods/Ragnarok/Ragnarok".into(),
        "aberration" | "aberration_p" => "/Game/Maps/Aberration/Aberration_P".into(),
        "extinction" => "/Game/Maps/Extinction/Extinction".into(),
        "genesis" => "/Game/Maps/Genesis/Genesis".into(),
        "gen2" => "/Game/Maps/Gen2/Gen2".into(),
        other => format!("/Game/Maps/{other}/{other}"),
    }
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        usage();
    }

    let sub = args[0].as_str();
    let mut addr_str: Option<String> = None;
    let mut bots: u32 = 1;
    let mut steps: Vec<u32> = vec![1, 10, 30];
    let mut ramp_ms: u64 = 25;
    let mut duration_s: u64 = 30;
    let mut step_s: u64 = 30;
    let mut cooldown_s: u64 = 3;
    let mut password: Option<String> = None;
    let mut netspeed: i32 = 60_000;
    let mut build_id: u32 = ARK_DEFAULT_BUILD_ID;
    let mut map = "TheIsland".to_string();
    let mut map_path: Option<String> = None;
    let mut variant = Variant::Ours;
    let mut keepalive_ms: u64 = 250;
    let mut handshake_timeout_s: u64 = 15;
    let mut out_path: Option<PathBuf> = None;
    let mut ready_file: Option<PathBuf> = None;
    let mut verbose = false;
    let mut quiet = false;

    let mut i = 1;
    while i < args.len() {
        let flag = args[i].as_str();
        let next = |idx: usize| -> String {
            args.get(idx + 1).cloned().unwrap_or_else(|| {
                eprintln!("missing value for {flag}");
                usage();
            })
        };
        match flag {
            "--addr" => {
                addr_str = Some(next(i));
                i += 2;
            }
            "--bots" => {
                bots = next(i).parse().unwrap_or_else(|_| usage());
                i += 2;
            }
            "--steps" => {
                steps = next(i)
                    .split(',')
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| s.trim().parse::<u32>().unwrap_or_else(|_| usage()))
                    .collect();
                i += 2;
            }
            "--ramp-ms" => {
                ramp_ms = next(i).parse().unwrap_or_else(|_| usage());
                i += 2;
            }
            "--duration" => {
                duration_s = next(i).parse().unwrap_or_else(|_| usage());
                i += 2;
            }
            "--step-s" => {
                step_s = next(i).parse().unwrap_or_else(|_| usage());
                i += 2;
            }
            "--cooldown-s" => {
                cooldown_s = next(i).parse().unwrap_or_else(|_| usage());
                i += 2;
            }
            "--password" => {
                password = Some(next(i));
                i += 2;
            }
            "--netspeed" => {
                netspeed = next(i).parse().unwrap_or_else(|_| usage());
                i += 2;
            }
            "--build-id" => {
                build_id = next(i).parse().unwrap_or_else(|_| usage());
                i += 2;
            }
            "--map" => {
                map = next(i);
                i += 2;
            }
            "--map-path" => {
                map_path = Some(next(i));
                i += 2;
            }
            "--variant" => {
                variant = Variant::from_str_loose(&next(i)).unwrap_or_else(|| usage());
                i += 2;
            }
            "--keepalive-ms" => {
                keepalive_ms = next(i).parse().unwrap_or_else(|_| usage());
                i += 2;
            }
            "--handshake-timeout" => {
                handshake_timeout_s = next(i).parse().unwrap_or_else(|_| usage());
                i += 2;
            }
            "--out" => {
                out_path = Some(PathBuf::from(next(i)));
                i += 2;
            }
            "--ready-file" => {
                ready_file = Some(PathBuf::from(next(i)));
                i += 2;
            }
            "--verbose" => {
                verbose = true;
                i += 1;
            }
            "--quiet" => {
                quiet = true;
                i += 1;
            }
            "-h" | "--help" => usage(),
            other => {
                eprintln!("unknown option: {other}");
                usage();
            }
        }
    }

    let addr = match addr_str.as_deref().map(resolve_addr) {
        Some(Ok(a)) => a,
        Some(Err(e)) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
        None => {
            eprintln!("error: --addr <host:port> is required");
            usage();
        }
    };

    let stop = Arc::new(AtomicBool::new(false));
    {
        let s = stop.clone();
        // SIGINT or SIGTERM ends the hold; bots disconnect and the report is still written
        // (the staging gate stops a `--duration 0` run this way).
        tokio::spawn(async move {
            #[cfg(unix)]
            {
                use tokio::signal::unix::{SignalKind, signal};
                match signal(SignalKind::terminate()) {
                    Ok(mut term) => {
                        tokio::select! {
                            _ = tokio::signal::ctrl_c() => {}
                            _ = term.recv() => {}
                        }
                    }
                    Err(_) => {
                        let _ = tokio::signal::ctrl_c().await;
                    }
                }
            }
            #[cfg(not(unix))]
            let _ = tokio::signal::ctrl_c().await;
            s.store(true, Ordering::Relaxed);
        });
    }

    let mut base = SwarmConfig::default_for(addr, bots);
    base.ramp_ms = ramp_ms;
    base.duration_s = duration_s;
    base.password = password;
    base.netspeed = netspeed;
    base.build_id = build_id;
    base.map = map.clone();
    base.map_path = map_path.unwrap_or_else(|| default_map_path(&map));
    base.variant = variant;
    base.keepalive_ms = keepalive_ms;
    base.handshake_timeout_s = handshake_timeout_s;
    base.verbose = verbose;
    base.quiet = quiet;
    base.ready_file = ready_file;

    match sub {
        "run" => {
            let report = run_swarm(base, Some(stop)).await;
            let json = serde_json::to_string_pretty(&report).expect("serialize swarm report");
            if let Some(path) = out_path {
                if let Some(parent) = path.parent() {
                    if !parent.as_os_str().is_empty() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                }
                std::fs::write(&path, format!("{json}\n")).unwrap_or_else(|e| {
                    eprintln!("failed to write {}: {e}", path.display());
                    std::process::exit(1);
                });
                eprintln!("wrote swarm report to {}", path.display());
            }
            println!(
                "arkswarm run: target={} connected={} sustained={} failed={} handshake_p50={:.1}ms ack_rtt_p50={:.2}ms ack_rtt_p95={:.2}ms ack_rtt_p99={:.2}ms loss_in={:.2}% rx={:.1}KB/s/bot repl={:.1}bunches/s/bot peak_ch={}",
                report.stats.target_bots,
                report.stats.connected_in_world,
                report.stats.sustained_in_world,
                report.stats.failed_bots,
                report.stats.handshake_in_world_ms.p50,
                report.stats.ack_rtt_ms.p50,
                report.stats.ack_rtt_ms.p95,
                report.stats.ack_rtt_ms.p99,
                report.stats.packet_loss_in_pct,
                report.stats.inbound_kbps_per_bot,
                report.stats.replication_bunches_per_sec_per_bot,
                report.stats.peak_open_actor_channels,
            );
            if !report.stats.failure_reasons.is_empty() {
                for (reason, count) in &report.stats.failure_reasons {
                    eprintln!("  failure ({count}x): {reason}");
                }
            }
        }
        "ladder" => {
            if steps.is_empty() {
                eprintln!("error: --steps must contain at least one bot count");
                std::process::exit(2);
            }
            let report = run_ladder(
                LadderConfig {
                    base,
                    steps,
                    step_s,
                    cooldown_s,
                },
                Some(stop),
            )
            .await;
            let json = serde_json::to_string_pretty(&report).expect("serialize ladder report");
            if let Some(path) = out_path {
                if let Some(parent) = path.parent() {
                    if !parent.as_os_str().is_empty() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                }
                std::fs::write(&path, format!("{json}\n")).unwrap_or_else(|e| {
                    eprintln!("failed to write {}: {e}", path.display());
                    std::process::exit(1);
                });
                eprintln!("wrote ladder report to {}", path.display());
            }
            for step in &report.steps {
                println!(
                    "step bots={:<4} connected={:<4} sustained={:<4} failed={:<3} hs_p50={:>6.1}ms rtt_p50={:>5.2}ms rtt_p99={:>5.2}ms loss={:>5.2}% rx={:>6.1}KB/s/bot repl={:>6.1}/s/bot ch={}",
                    step.stats.target_bots,
                    step.stats.connected_in_world,
                    step.stats.sustained_in_world,
                    step.stats.failed_bots,
                    step.stats.handshake_in_world_ms.p50,
                    step.stats.ack_rtt_ms.p50,
                    step.stats.ack_rtt_ms.p99,
                    step.stats.packet_loss_in_pct,
                    step.stats.inbound_kbps_per_bot,
                    step.stats.replication_bunches_per_sec_per_bot,
                    step.stats.peak_open_actor_channels,
                );
            }
        }
        other => {
            eprintln!("unknown subcommand: {other}");
            usage();
        }
    }
}
