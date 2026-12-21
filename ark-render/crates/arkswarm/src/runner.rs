//! Multi-bot swarm runner (`run` & `ladder`) emitting `ark_metrics::BenchmarkRun` and `ScalingPoint` JSON.
use crate::bot::{BotConfig, BotLiveMetrics, BotResult, BotStage, GapLog, run_bot};
use ark_metrics::{
    BenchmarkRun, BenchmarkSample, DistributionStats, MetricId, Renderer, ScalingPoint, Variant,
    compute_distribution,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Configuration for a single `arkswarm run` execution.
#[derive(Clone, Debug)]
pub struct SwarmConfig {
    pub addr: SocketAddr,
    pub bots: u32,
    pub ramp_ms: u64,
    pub duration_s: u64,
    pub password: Option<String>,
    pub netspeed: i32,
    pub build_id: u32,
    pub map: String,
    pub map_path: String,
    pub variant: Variant,
    pub scenario: String,
    pub git_sha: String,
    pub keepalive_ms: u64,
    pub handshake_timeout_s: u64,
    pub steam_id_base: u64,
    pub verbose: bool,
    pub quiet: bool,
    /// Written once (atomically) when every bot is InWorld, so a caller can wait for the
    /// swarm to be connected before it changes the server.
    pub ready_file: Option<PathBuf>,
}

impl SwarmConfig {
    pub fn default_for(addr: SocketAddr, bots: u32) -> Self {
        Self {
            addr,
            bots,
            ramp_ms: 25,
            duration_s: 30,
            password: None,
            netspeed: 60_000,
            build_id: crate::protocol::ARK_DEFAULT_BUILD_ID,
            map: "TheIsland".into(),
            map_path: "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
            variant: Variant::Ours,
            scenario: "player_scaling_ladder".into(),
            git_sha: "unknown".into(),
            keepalive_ms: 250,
            handshake_timeout_s: 15,
            steam_id_base: 7656_1199_0000_0000_0,
            verbose: false,
            quiet: false,
            ready_file: None,
        }
    }
}

/// Configuration for a stepped `arkswarm ladder` sweep (`1 -> 10 -> 30 -> 70 -> 100`).
#[derive(Clone, Debug)]
pub struct LadderConfig {
    pub base: SwarmConfig,
    pub steps: Vec<u32>,
    pub step_s: u64,
    pub cooldown_s: u64,
}

/// Aggregated client-observed swarm metrics for one run.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SwarmStats {
    pub target_bots: u32,
    pub connected_in_world: u32,
    pub sustained_in_world: u32,
    pub failed_bots: u32,
    pub closed_early_bots: u32,
    pub stage_counts: BTreeMap<String, u32>,
    pub failure_reasons: BTreeMap<String, u32>,
    pub handshake_challenge_ms: DistributionStats,
    pub handshake_welcome_ms: DistributionStats,
    pub handshake_in_world_ms: DistributionStats,
    pub ack_rtt_ms: DistributionStats,
    pub elapsed_s: f64,
    pub total_packets_in: u64,
    pub total_packets_out: u64,
    pub total_bytes_in: u64,
    pub total_bytes_out: u64,
    pub packets_in_per_sec: f64,
    pub packets_out_per_sec: f64,
    pub inbound_mbps: f64,
    pub outbound_mbps: f64,
    pub inbound_kbps_per_bot: f64,
    pub outbound_kbps_per_bot: f64,
    pub packet_loss_in_pct: f64,
    pub packet_loss_out_pct: f64,
    pub total_replication_bunches: u64,
    pub replication_bunches_per_sec: f64,
    pub replication_bunches_per_sec_per_bot: f64,
    pub avg_max_open_actor_channels: f64,
    pub peak_open_actor_channels: u32,
}

/// Full structured output written by `arkswarm run --out <file>`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SwarmReport {
    pub addr: String,
    pub stats: SwarmStats,
    pub scaling_point: ScalingPoint,
    pub benchmark_run: BenchmarkRun,
    /// Each bot's end state and inbound gaps.
    #[serde(default)]
    pub bots: Vec<BotGaps>,
}

/// One bot's end state and how long the server went quiet for it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BotGaps {
    pub bot_id: u32,
    pub final_stage: BotStage,
    pub failure_reason: Option<String>,
    pub gaps_in: GapLog,
}

/// Full structured output written by `arkswarm ladder --out <file>`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LadderReport {
    pub addr: String,
    pub map: String,
    pub variant: Variant,
    pub steps: Vec<SwarmReport>,
    pub scaling_curve: Vec<ScalingPoint>,
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Hold-loop slice: the longest a stop or the all-InWorld moment waits to be noticed.
const HOLD_SLICE: Duration = Duration::from_millis(50);

async fn all_in_world(slots: &[Arc<tokio::sync::RwLock<BotLiveMetrics>>], bots: u32) -> bool {
    if slots.len() < bots as usize {
        return false;
    }
    for slot in slots {
        if !matches!(slot.read().await.stage, Some(BotStage::InWorld)) {
            return false;
        }
    }
    true
}

/// `{"in_world":N,"ms":T}` via tmp + rename, so a reader never sees a partial file.
pub fn write_ready_file(path: &Path, in_world: u32, elapsed: Duration) {
    let tmp = path.with_extension("tmp");
    let body = format!("{{\"in_world\":{in_world},\"ms\":{}}}\n", elapsed.as_millis());
    if std::fs::write(&tmp, body).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

/// Runs a single swarm step of `cfg.bots` real UDP connections against `cfg.addr`.
pub async fn run_swarm(cfg: SwarmConfig, external_stop: Option<Arc<AtomicBool>>) -> SwarmReport {
    let stop_flag = external_stop.unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
    let run_start = Instant::now();
    let ts_ms = now_unix_ms();

    let mut handles = Vec::with_capacity(cfg.bots as usize);
    let mut live_slots = Vec::with_capacity(cfg.bots as usize);

    for i in 0..cfg.bots {
        if stop_flag.load(Ordering::Relaxed) {
            break;
        }
        let slot = Arc::new(tokio::sync::RwLock::new(BotLiveMetrics::default()));
        live_slots.push(slot.clone());

        let bot_cfg = BotConfig {
            bot_id: i + 1,
            server_addr: cfg.addr,
            player_name: format!("SwarmBot{:04}", i + 1),
            steam_id: format!("{}", cfg.steam_id_base + u64::from(i + 1)),
            map_path: cfg.map_path.clone(),
            password: cfg.password.clone(),
            netspeed: cfg.netspeed,
            build_id: cfg.build_id,
            keepalive_interval: Duration::from_millis(cfg.keepalive_ms),
            handshake_timeout: Duration::from_secs(cfg.handshake_timeout_s),
            verbose: cfg.verbose,
        };
        let stop = stop_flag.clone();
        handles.push(tokio::spawn(async move { run_bot(bot_cfg, stop, slot).await }));

        if cfg.ramp_ms > 0 && i + 1 < cfg.bots {
            tokio::time::sleep(Duration::from_millis(cfg.ramp_ms)).await;
        }
    }

    // Hold bots connected for `duration_s` (0 = until the stop flag, i.e. SIGINT/SIGTERM) while
    // recording 1 Hz live samples. The hold runs in short slices so a stop lands within one slice
    // and `ready_file` appears as soon as every bot is InWorld.
    let hold_start = Instant::now();
    let hold_duration = (cfg.duration_s > 0).then(|| Duration::from_secs(cfg.duration_s));
    let mut samples: Vec<BenchmarkSample> = Vec::with_capacity(cfg.duration_s.min(3600) as usize + 2);
    let mut next_sample = hold_start + Duration::from_secs(1);
    let mut ready_pending = cfg.ready_file.is_some();
    let mut prev_bytes_in = 0u64;
    let mut prev_bytes_out = 0u64;
    let mut prev_pkts_in = 0u64;
    let mut prev_pkts_out = 0u64;
    let mut prev_t = Instant::now();

    while !stop_flag.load(Ordering::Relaxed) && hold_duration.is_none_or(|d| hold_start.elapsed() < d) {
        let slice = hold_duration.map_or(HOLD_SLICE, |d| d.saturating_sub(hold_start.elapsed()).min(HOLD_SLICE));
        tokio::time::sleep(slice).await;

        if ready_pending && all_in_world(&live_slots, cfg.bots).await {
            ready_pending = false;
            if let Some(path) = &cfg.ready_file {
                write_ready_file(path, cfg.bots, run_start.elapsed());
            }
        }
        let now = Instant::now();
        let hold_over = hold_duration.is_some_and(|d| hold_start.elapsed() >= d);
        if now < next_sample && !hold_over {
            continue;
        }
        next_sample = now + Duration::from_secs(1);
        let dt = now.duration_since(prev_t).as_secs_f64().max(0.001);
        prev_t = now;

        let mut in_world_now = 0u32;
        let mut failed_now = 0u32;
        let mut sum_bytes_in = 0u64;
        let mut sum_bytes_out = 0u64;
        let mut sum_pkts_in = 0u64;
        let mut sum_pkts_out = 0u64;
        let mut sum_channels = 0u64;
        let mut sum_repl = 0u64;

        for slot in &live_slots {
            let s = slot.read().await;
            match s.stage {
                Some(BotStage::InWorld) => in_world_now += 1,
                Some(BotStage::Failed) => failed_now += 1,
                _ => {}
            }
            sum_bytes_in += s.bytes_in;
            sum_bytes_out += s.bytes_out;
            sum_pkts_in += s.packets_in;
            sum_pkts_out += s.packets_out;
            sum_channels += u64::from(s.open_actor_channels);
            sum_repl += s.replication_bunches;
        }

        let d_in = sum_bytes_in.saturating_sub(prev_bytes_in) as f64;
        let d_out = sum_bytes_out.saturating_sub(prev_bytes_out) as f64;
        let dp_in = sum_pkts_in.saturating_sub(prev_pkts_in) as f64;
        let dp_out = sum_pkts_out.saturating_sub(prev_pkts_out) as f64;
        prev_bytes_in = sum_bytes_in;
        prev_bytes_out = sum_bytes_out;
        prev_pkts_in = sum_pkts_in;
        prev_pkts_out = sum_pkts_out;

        let mut m = BTreeMap::new();
        m.insert(MetricId::CapacityOnlinePlayers, f64::from(in_world_now));
        // From server's perspective: server outbound == client inbound; server inbound == client outbound.
        m.insert(MetricId::NetOutboundMbps, (d_in * 8.0) / (dt * 1_000_000.0));
        m.insert(MetricId::NetInboundMbps, (d_out * 8.0) / (dt * 1_000_000.0));
        m.insert(MetricId::NetPacketsOutPerSec, dp_in / dt);
        m.insert(MetricId::NetPacketsInPerSec, dp_out / dt);
        if in_world_now > 0 {
            m.insert(
                MetricId::NetKbpsPerPlayer,
                (d_in / 1024.0) / (dt * f64::from(in_world_now)),
            );
            m.insert(
                MetricId::NetOpenChannelsPerPlayer,
                sum_channels as f64 / f64::from(in_world_now),
            );
        }

        let t_offset_s = run_start.elapsed().as_secs_f64();
        samples.push(BenchmarkSample { t_offset_s, metrics: m });

        if !cfg.quiet {
            eprintln!(
                "[arkswarm t={:4.1}s] in_world={}/{} failed={} rx={:.1} KB/s tx={:.1} KB/s repl_bunches={} ch={}",
                t_offset_s,
                in_world_now,
                cfg.bots,
                failed_now,
                d_in / (dt * 1024.0),
                d_out / (dt * 1024.0),
                sum_repl,
                sum_channels,
            );
        }
    }

    // Signal all bots to disconnect cleanly and collect results.
    stop_flag.store(true, Ordering::Relaxed);
    let mut results: Vec<BotResult> = Vec::with_capacity(handles.len());
    for h in handles {
        if let Ok(r) = h.await {
            results.push(r);
        }
    }

    let elapsed_s = run_start.elapsed().as_secs_f64().max(0.001);
    build_report(&cfg, ts_ms, elapsed_s, &results, samples)
}

/// Runs a multi-step scaling ladder (`steps`, e.g., `[1, 10, 30, 70, 100]`).
pub async fn run_ladder(cfg: LadderConfig, external_stop: Option<Arc<AtomicBool>>) -> LadderReport {
    let global_stop = external_stop.unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
    let mut step_reports = Vec::with_capacity(cfg.steps.len());
    let mut curve = Vec::with_capacity(cfg.steps.len());

    for (idx, &bot_count) in cfg.steps.iter().enumerate() {
        if global_stop.load(Ordering::Relaxed) {
            break;
        }
        let mut step_cfg = cfg.base.clone();
        step_cfg.bots = bot_count;
        step_cfg.duration_s = cfg.step_s;
        // Distinct SteamIDs per ladder step so prior-step cleanup never collides with next step.
        step_cfg.steam_id_base = cfg.base.steam_id_base + (idx as u64 + 1) * 100_000;

        if !step_cfg.quiet {
            eprintln!(
                "=== arkswarm ladder step {}/{}: {} bots for {}s ===",
                idx + 1,
                cfg.steps.len(),
                bot_count,
                cfg.step_s
            );
        }

        let step_stop = Arc::new(AtomicBool::new(false));
        let stop_watcher = {
            let g = global_stop.clone();
            let s = step_stop.clone();
            tokio::spawn(async move {
                while !s.load(Ordering::Relaxed) {
                    if g.load(Ordering::Relaxed) {
                        s.store(true, Ordering::Relaxed);
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            })
        };

        let report = run_swarm(step_cfg, Some(step_stop.clone())).await;
        step_stop.store(true, Ordering::Relaxed);
        let _ = stop_watcher.await;

        curve.push(report.scaling_point);
        step_reports.push(report);

        if idx + 1 < cfg.steps.len() && cfg.cooldown_s > 0 && !global_stop.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_secs(cfg.cooldown_s)).await;
        }
    }

    LadderReport {
        addr: cfg.base.addr.to_string(),
        map: cfg.base.map,
        variant: cfg.base.variant,
        steps: step_reports,
        scaling_curve: curve,
    }
}

pub fn build_report(
    cfg: &SwarmConfig,
    timestamp_ms: u64,
    elapsed_s: f64,
    results: &[BotResult],
    samples: Vec<BenchmarkSample>,
) -> SwarmReport {
    let mut stage_counts: BTreeMap<String, u32> = BTreeMap::new();
    let mut failure_reasons: BTreeMap<String, u32> = BTreeMap::new();
    let mut challenge_samples = Vec::new();
    let mut welcome_samples = Vec::new();
    let mut in_world_samples = Vec::new();
    let mut all_rtts = Vec::new();

    let mut connected_in_world = 0u32;
    let mut sustained_in_world = 0u32;
    let mut failed_bots = 0u32;
    let mut closed_early_bots = 0u32;
    let mut total_packets_in = 0u64;
    let mut total_packets_out = 0u64;
    let mut total_bytes_in = 0u64;
    let mut total_bytes_out = 0u64;
    let mut total_lost_in = 0u64;
    let mut total_lost_out = 0u64;
    let mut total_replication_bunches = 0u64;
    let mut sum_max_channels = 0u64;
    let mut peak_open_actor_channels = 0u32;

    for r in results {
        *stage_counts.entry(r.final_stage.as_str().to_string()).or_insert(0) += 1;
        if r.reached_in_world {
            connected_in_world += 1;
        }
        match r.final_stage {
            BotStage::InWorld => sustained_in_world += 1,
            BotStage::Failed => failed_bots += 1,
            BotStage::Closed => closed_early_bots += 1,
            _ => {}
        }
        if let Some(ref reason) = r.failure_reason {
            *failure_reasons.entry(reason.clone()).or_insert(0) += 1;
        }
        if let Some(ms) = r.challenge_ms {
            challenge_samples.push(ms);
        }
        if let Some(ms) = r.welcome_ms {
            welcome_samples.push(ms);
        }
        if let Some(ms) = r.in_world_ms {
            in_world_samples.push(ms);
        }
        all_rtts.extend_from_slice(&r.rtt_samples_ms);
        total_packets_in += r.packets_in;
        total_packets_out += r.packets_out;
        total_bytes_in += r.bytes_in;
        total_bytes_out += r.bytes_out;
        total_lost_in += r.packets_lost_in;
        total_lost_out += r.packets_lost_out;
        total_replication_bunches += r.replication_bunches;
        sum_max_channels += u64::from(r.max_open_actor_channels);
        if r.max_open_actor_channels > peak_open_actor_channels {
            peak_open_actor_channels = r.max_open_actor_channels;
        }
    }

    let denom_bots = f64::from(connected_in_world.max(1));
    let packets_in_per_sec = total_packets_in as f64 / elapsed_s;
    let packets_out_per_sec = total_packets_out as f64 / elapsed_s;
    let inbound_mbps = (total_bytes_in as f64 * 8.0) / (elapsed_s * 1_000_000.0);
    let outbound_mbps = (total_bytes_out as f64 * 8.0) / (elapsed_s * 1_000_000.0);
    let inbound_kbps_per_bot = (total_bytes_in as f64 / 1024.0) / (elapsed_s * denom_bots);
    let outbound_kbps_per_bot = (total_bytes_out as f64 / 1024.0) / (elapsed_s * denom_bots);
    let packet_loss_in_pct = if total_packets_in + total_lost_in > 0 {
        (total_lost_in as f64 / (total_packets_in + total_lost_in) as f64) * 100.0
    } else {
        0.0
    };
    let packet_loss_out_pct = if total_packets_out + total_lost_out > 0 {
        (total_lost_out as f64 / (total_packets_out + total_lost_out) as f64) * 100.0
    } else {
        0.0
    };
    let replication_bunches_per_sec = total_replication_bunches as f64 / elapsed_s;
    let replication_bunches_per_sec_per_bot = replication_bunches_per_sec / denom_bots;
    let avg_max_open_actor_channels = if results.is_empty() {
        0.0
    } else {
        sum_max_channels as f64 / results.len() as f64
    };

    let stats = SwarmStats {
        target_bots: cfg.bots,
        connected_in_world,
        sustained_in_world,
        failed_bots,
        closed_early_bots,
        stage_counts,
        failure_reasons,
        handshake_challenge_ms: compute_distribution(&challenge_samples),
        handshake_welcome_ms: compute_distribution(&welcome_samples),
        handshake_in_world_ms: compute_distribution(&in_world_samples),
        ack_rtt_ms: compute_distribution(&all_rtts),
        elapsed_s,
        total_packets_in,
        total_packets_out,
        total_bytes_in,
        total_bytes_out,
        packets_in_per_sec,
        packets_out_per_sec,
        inbound_mbps,
        outbound_mbps,
        inbound_kbps_per_bot,
        outbound_kbps_per_bot,
        packet_loss_in_pct,
        packet_loss_out_pct,
        total_replication_bunches,
        replication_bunches_per_sec,
        replication_bunches_per_sec_per_bot,
        avg_max_open_actor_channels,
        peak_open_actor_channels,
    };

    let mut metrics = BTreeMap::new();
    metrics.insert(MetricId::CapacityOnlinePlayers, f64::from(sustained_in_world));
    // From the server's viewpoint: client RX == server outbound, client TX == server inbound.
    metrics.insert(MetricId::NetOutboundMbps, stats.inbound_mbps);
    metrics.insert(MetricId::NetInboundMbps, stats.outbound_mbps);
    metrics.insert(MetricId::NetKbpsPerPlayer, stats.inbound_kbps_per_bot);
    metrics.insert(MetricId::NetPacketsOutPerSec, stats.packets_in_per_sec);
    metrics.insert(MetricId::NetPacketsInPerSec, stats.packets_out_per_sec);
    metrics.insert(MetricId::NetOpenChannelsPerPlayer, stats.avg_max_open_actor_channels);
    if stats.handshake_in_world_ms.count > 0 {
        metrics.insert(
            MetricId::JourneyJoinToBodyS,
            stats.handshake_in_world_ms.mean / 1000.0,
        );
    }
    if stats.replication_bunches_per_sec_per_bot > 0.0 {
        metrics.insert(MetricId::NetSyncHzNear, stats.replication_bunches_per_sec_per_bot);
    }

    let scaling_point = ScalingPoint {
        player_count: sustained_in_world,
        variant: cfg.variant,
        achieved_hz: 0.0,
        tick_mean_ms: 0.0,
        tick_p99_ms: 0.0,
        rss_mb: 0.0,
        net_kbps_per_player: stats.inbound_kbps_per_bot,
        cpu_pct: 0.0,
    };

    let benchmark_run = BenchmarkRun {
        id: format!("arkswarm-{}-{}-{}", cfg.map.to_ascii_lowercase(), cfg.bots, timestamp_ms),
        timestamp_ms,
        git_sha: cfg.git_sha.clone(),
        variant: cfg.variant,
        renderer: Renderer::Server,
        gpu: None,
        resolution: None,
        quality: None,
        map: cfg.map.clone(),
        scenario: cfg.scenario.clone(),
        player_count: sustained_in_world,
        duration_s: elapsed_s,
        notes: Some(format!(
            "arkswarm target={} connected={} sustained={} failed={} ack_rtt_p50={:.2}ms ack_rtt_p99={:.2}ms loss_in={:.2}%",
            stats.target_bots,
            stats.connected_in_world,
            stats.sustained_in_world,
            stats.failed_bots,
            stats.ack_rtt_ms.p50,
            stats.ack_rtt_ms.p99,
            stats.packet_loss_in_pct,
        )),
        metrics,
        samples,
    };

    SwarmReport {
        addr: cfg.addr.to_string(),
        stats,
        scaling_point,
        benchmark_run,
        bots: results
            .iter()
            .map(|r| BotGaps { bot_id: r.bot_id, final_stage: r.final_stage, failure_reason: r.failure_reason.clone(), gaps_in: r.gaps_in.clone() })
            .collect(),
    }
}
