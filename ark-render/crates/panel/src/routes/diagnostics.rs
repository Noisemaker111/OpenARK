//! Cluster diagnostics, live deep server telemetry, 158-metric catalog & Stock-vs-Ours comparison routes,
//! server/audit/gate logs, gate status, runtime receipt reader, and `@bob` encyclopedia queries.
use crate::bob;
use crate::config::Config;
use crate::env;
use crate::gate;
use crate::routes::client::{client_reports_dir, load_recent_client_reports};
use crate::routes::gzip_json;
use crate::server;
use crate::state::Shared;
use crate::util;
use ark_contracts::paths::{ARKFIX_LOADED_JSON, CHILD_PID, LIVEMODS_LOADED_JSON, SERVER_DIAG_JSONL};
use ark_metrics::{
    BenchmarkRun, ClientTelemetryFrame, FramePacingStats, HumanOutcome, MetricId, MetricsStore, Pillar, Renderer,
    RunFilter, ScalingPoint, ServerCombatStats, ServerProcessStats, ServerTelemetryFrame, ServerTickStats,
    ServerWorldStats, StoreSummary, TELEMETRY_SCHEMA_VERSION, Variant, by_outcome, by_pillar, capacity_cliff,
    compare_stock_vs_ours, utc_day_from_ms,
};
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const TELEMETRY_LATEST_JSON: &str = "telemetry-latest.json";
const TELEMETRY_DIR: &str = "telemetry";
const TELEMETRY_SPARKLINE_LIMIT: usize = 60;
const TELEMETRY_TAIL_BYTES: u64 = 512 * 1024;
const LEGACY_DIAG_TAIL_BYTES: u64 = 16 * 1024;
const LADDER_TARGETS: [u32; 8] = [1, 10, 30, 70, 100, 250, 500, 1000];

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn read_tail_string(path: &Path, max_bytes: u64) -> Option<String> {
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let skip_first = len > max_bytes;
    if skip_first {
        f.seek(SeekFrom::Start(len - max_bytes)).ok()?;
    }
    let mut buf = Vec::with_capacity(len.min(max_bytes) as usize);
    f.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    if skip_first {
        // Drop the potentially truncated first line after seeking into the middle of a JSONL file.
        text.split_once('\n').map(|(_, rest)| rest.to_string())
    } else {
        Some(text.into_owned())
    }
}

#[cfg(unix)]
fn read_disk_gb(path: &Path) -> (Option<u64>, Option<u64>) {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let probe = if path.exists() { path } else { Path::new("/") };
    let Ok(cpath) = CString::new(probe.as_os_str().as_bytes()) else {
        return (None, None);
    };
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(cpath.as_ptr(), &mut stat) } != 0 {
        return (None, None);
    }
    let frag = stat.f_frsize as u64;
    let avail_gb = (stat.f_bavail as u64).saturating_mul(frag) / (1024 * 1024 * 1024);
    let total_gb = (stat.f_blocks as u64).saturating_mul(frag) / (1024 * 1024 * 1024);
    (Some(avail_gb), Some(total_gb))
}

#[cfg(not(unix))]
fn read_disk_gb(_path: &Path) -> (Option<u64>, Option<u64>) {
    (None, None)
}

fn read_trimmed(path: &str) -> Option<String> {
    let s = std::fs::read_to_string(path).ok()?;
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_string())
}

fn read_host_zswap(fallback_frame: Option<&ServerTelemetryFrame>) -> Value {
    let enabled = read_trimmed("/sys/module/zswap/parameters/enabled").map(|v| v == "Y" || v == "1");
    let compressor = read_trimmed("/sys/module/zswap/parameters/compressor");
    let zpool = read_trimmed("/sys/module/zswap/parameters/zpool");
    let max_pool_percent = read_trimmed("/sys/module/zswap/parameters/max_pool_percent")
        .and_then(|v| v.parse::<u64>().ok());

    let debug_stored_pages = read_trimmed("/sys/kernel/debug/zswap/stored_pages")
        .and_then(|v| v.parse::<u64>().ok());
    let debug_pool_bytes = read_trimmed("/sys/kernel/debug/zswap/pool_total_size")
        .and_then(|v| v.parse::<u64>().ok());

    let (stored_mb, pool_mb, ratio) = match (debug_stored_pages, debug_pool_bytes) {
        (Some(pages), Some(pool_b)) => {
            let stored = (pages as f64 * 4096.0) / (1024.0 * 1024.0);
            let pool = pool_b as f64 / (1024.0 * 1024.0);
            let r = (pool > 0.0).then_some(stored / pool);
            (Some(stored), Some(pool), r)
        }
        _ => match fallback_frame {
            Some(f) => (f.process.zswap_stored_mb, f.process.zswap_pool_mb, f.process.zswap_ratio),
            None => (None, None, None),
        },
    };

    json!({
        "enabled": enabled,
        "compressor": compressor,
        "zpool": zpool,
        "max_pool_percent": max_pool_percent,
        "stored_mb": stored_mb,
        "pool_mb": pool_mb,
        "ratio": ratio,
    })
}

fn read_telemetry_history(map_dir: &Path, day: &str, limit: usize) -> Vec<ServerTelemetryFrame> {
    let path = map_dir.join(TELEMETRY_DIR).join(format!("{day}.jsonl"));
    let Some(raw) = read_tail_string(&path, TELEMETRY_TAIL_BYTES) else {
        return Vec::new();
    };
    let mut frames: Vec<ServerTelemetryFrame> = raw
        .lines()
        .filter_map(|l| {
            let t = l.trim();
            (!t.is_empty()).then(|| serde_json::from_str::<ServerTelemetryFrame>(t).ok()).flatten()
        })
        .collect();
    if frames.len() > limit {
        frames.drain(0..(frames.len() - limit));
    }
    frames
}

/// Reads `<map_dir>/telemetry-latest.json` and the last `TELEMETRY_SPARKLINE_LIMIT` frames for sparklines.
pub fn collect_cluster_telemetry(
    c: &Config,
    live_map_states: &HashMap<String, String>,
    now_ms: u64,
) -> Value {
    let today = utc_day_from_ms(now_ms);
    let mut first_zswap_frame: Option<ServerTelemetryFrame> = None;
    let mut maps = Vec::new();

    for info in c.cluster_maps() {
        let map_dir = c.map_dir(&info.map);
        let latest: Option<ServerTelemetryFrame> = std::fs::read_to_string(map_dir.join(TELEMETRY_LATEST_JSON))
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok());

        if first_zswap_frame.is_none()
            && let Some(ref f) = latest
            && (f.process.zswap_ratio.is_some() || f.process.zswap_pool_mb.is_some())
        {
            first_zswap_frame = Some(f.clone());
        }

        let mut hist_frames = read_telemetry_history(&map_dir, &today, TELEMETRY_SPARKLINE_LIMIT);
        if hist_frames.is_empty()
            && let Some(ref f) = latest
        {
            let frame_day = utc_day_from_ms(f.timestamp_ms);
            if frame_day != today {
                hist_frames = read_telemetry_history(&map_dir, &frame_day, TELEMETRY_SPARKLINE_LIMIT);
            }
        }

        let history: Vec<Value> = hist_frames
            .iter()
            .map(|f| {
                json!({
                    "timestamp_ms": f.timestamp_ms,
                    "tick_hz": f.tick.tick_hz,
                    "target_hz": f.tick.target_hz,
                    "mean_ms": f.tick.mean_ms,
                    "p50_ms": f.tick.p50_ms,
                    "p95_ms": f.tick.p95_ms,
                    "p99_ms": f.tick.p99_ms,
                    "max_ms": f.tick.max_ms,
                    "hitches_50ms": f.tick.hitches_50ms,
                    "online_players": f.world.online_players,
                    "rss_mb": f.process.rss_mb,
                    "cpu_total_pct": f.process.cpu_total_pct,
                })
            })
            .collect();

        let legacy_tick = if latest.is_none() {
            read_tail_string(&map_dir.join(SERVER_DIAG_JSONL), LEGACY_DIAG_TAIL_BYTES).and_then(|raw| {
                raw.lines()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .and_then(|l| serde_json::from_str::<Value>(l).ok())
            })
        } else {
            None
        };

        let cached_state = live_map_states.get(&info.map).map(String::as_str);
        let pid_alive = util::read_live_pid(&map_dir.join(CHILD_PID)).is_some();
        let running = match cached_state {
            Some("online" | "starting") => true,
            Some("stopped") => pid_alive,
            _ => pid_alive || latest.as_ref().is_some_and(|f| now_ms.saturating_sub(f.timestamp_ms) <= 60_000),
        };
        let state = cached_state.unwrap_or(if running { "online" } else { "stopped" });
        let age_s = latest
            .as_ref()
            .map(|f| now_ms.saturating_sub(f.timestamp_ms) as f64 / 1000.0);

        maps.push(json!({
            "map": info.map,
            "title": info.title,
            "running": running,
            "state": state,
            "age_s": age_s,
            "latest": latest,
            "history": history,
            "legacy_tick": legacy_tick,
        }));
    }

    let loadavg = std::fs::read_to_string("/proc/loadavg")
        .ok()
        .map(|s| s.split_whitespace().take(3).collect::<Vec<_>>().join(" "))
        .unwrap_or_default();
    let (mem_avail_mb, mem_total_mb, swap_used_mb) = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .map(|s| env::parse_meminfo(&s))
        .unwrap_or((None, None, None));
    let mem_total = mem_total_mb.unwrap_or(0);
    let mem_avail = mem_avail_mb.unwrap_or(0);
    let swap_used = swap_used_mb.unwrap_or(0);
    let (disk_free_gb, disk_total_gb) = read_disk_gb(&c.ark_dir);
    let zswap = read_host_zswap(first_zswap_frame.as_ref());

    json!({
        "generated_at_ms": now_ms,
        "utc_day": today,
        "host": {
            "loadavg": loadavg,
            "mem_total_mb": mem_total,
            "mem_avail_mb": mem_avail,
            "mem_used_mb": mem_total.saturating_sub(mem_avail),
            "swap_used_mb": swap_used,
            "disk_free_gb": disk_free_gb,
            "disk_total_gb": disk_total_gb,
            "zswap": zswap,
        },
        "maps": maps,
    })
}

/// Authenticated, zero-blocking live deep server telemetry endpoint (`GET /api/telemetry`).
pub async fn telemetry(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    let c = app.cfg();
    let live_states: HashMap<String, String> = app
        .live_maps
        .read()
        .unwrap()
        .iter()
        .filter_map(|m| {
            Some((
                m.get("map")?.as_str()?.to_string(),
                m.get("state")?.as_str()?.to_string(),
            ))
        })
        .collect();
    let now_ms = now_unix_ms();
    let body = tokio::task::spawn_blocking(move || collect_cluster_telemetry(&c, &live_states, now_ms))
        .await
        .unwrap_or_else(|_| json!({ "error": "telemetry read failed" }));
    gzip_json(&h, "no-store", &body)
}

/// Derives the exact set of `MetricId`s emitted by `ServerTelemetryFrame::to_metric_map()` so the catalog
/// never drifts from the live collector schema.
fn live_server_metric_ids() -> HashSet<MetricId> {
    let sample = ServerTelemetryFrame {
        schema_version: TELEMETRY_SCHEMA_VERSION,
        timestamp_ms: 0,
        map: String::new(),
        hires: false,
        cadence_s: 10.0,
        tick: ServerTickStats {
            world_clock_rate: Some(1.0),
            ..ServerTickStats::default()
        },
        world: ServerWorldStats {
            wild_dinos: Some(0),
            tamed_dinos: Some(0),
            total_actors: Some(0),
            uobject_count: Some(0),
            open_beds: Some(0),
            ..ServerWorldStats::default()
        },
        combat: ServerCombatStats {
            instant_settles: 1,
            ..ServerCombatStats::default()
        },
        process: ServerProcessStats {
            pss_mb: Some(0.0),
            private_dirty_mb: Some(0.0),
            shared_clean_mb: Some(0.0),
            zswap_stored_mb: Some(0.0),
            zswap_pool_mb: Some(0.0),
            zswap_ratio: Some(1.0),
            save_size_mb: Some(0.0),
            last_autosave_freeze_ms: Some(0.0),
            last_autosave_wall_ms: Some(0.0),
            last_autosave_ok: Some(true),
            ..ServerProcessStats::default()
        },
        telemetry_us_per_min: 0.0,
        telemetry_overhead_pct: 0.0,
    };
    sample.to_metric_map().into_keys().collect()
}

/// Derives the exact set of `MetricId`s emitted by `ClientTelemetryFrame::to_metric_map()`.
fn live_client_metric_ids() -> HashSet<MetricId> {
    let sample = ClientTelemetryFrame {
        schema_version: TELEMETRY_SCHEMA_VERSION,
        timestamp_ms: 0,
        map: String::new(),
        renderer: Renderer::D3d11,
        resolution: String::new(),
        quality: String::new(),
        gpu_name: String::new(),
        pacing: FramePacingStats::default(),
        gt_ms: 0.0,
        rt_ms: 0.0,
        rhi_ms: 0.0,
        gpu_ms: 0.0,
        draw_calls: 0,
        triangles: 0,
        occlusion_queries: 0,
        vram_used_mb: 0.0,
        vram_budget_mb: 0.0,
        vram_spill_mb: 0.0,
        gpu_util_pct: 0.0,
        gpu_power_w: 1.0,
        gpu_temp_c: 0.0,
        working_set_mb: 0.0,
        pso_stalls: 0,
        pso_stall_ms: 0.0,
        extra: BTreeMap::new(),
    };
    sample.to_metric_map().into_keys().collect()
}

fn open_existing_store(c: &Config) -> Option<MetricsStore> {
    let dir = c.metrics_dir();
    if !dir.is_dir() {
        return None;
    }
    MetricsStore::open(&dir).ok()
}

/// Verified Stock-vs-Ours baseline runs from `docs/PERF.md` & `docs/server.md` used when `/srv/ark/metrics/runs.jsonl`
/// has no ingested runs yet. Contains only measured points (never synthetic guesses for untested player counts).
pub fn verified_baseline_runs() -> Vec<BenchmarkRun> {
    const BASE_TS: u64 = 1_796_601_600_000;
    let mk = |id: &str,
              variant: Variant,
              renderer: Renderer,
              map: &str,
              scenario: &str,
              player_count: u32,
              notes: &str,
              metrics: &[(MetricId, f64)]| BenchmarkRun {
        id: id.into(),
        timestamp_ms: BASE_TS,
        git_sha: "verified-baseline".into(),
        variant,
        renderer,
        gpu: None,
        resolution: None,
        quality: None,
        map: map.into(),
        scenario: scenario.into(),
        player_count,
        duration_s: 60.0,
        notes: Some(notes.into()),
        metrics: metrics.iter().copied().collect(),
        samples: Vec::new(),
    };

    vec![
        mk(
            "baseline-stock-island-30p",
            Variant::Stock,
            Renderer::Server,
            "TheIsland",
            "player_scaling_ladder",
            30,
            "Verified Stock baseline (docs/PERF.md): 30 players @ 120 Hz target on The Island.",
            &[
                (MetricId::ServerTickTargetHz, 120.0),
                (MetricId::ServerTickAchievedHz, 30.0),
                (MetricId::ServerTickMeanMs, 5.44),
                (MetricId::ServerTickP99Ms, 171.0),
                (MetricId::ServerPmuInstructionsPerTick, 1_300_000.0),
                (MetricId::ServerAutosaveFreezeMs, 1160.0),
                (MetricId::ServerRssMb, 7_697.0),
                (MetricId::ServerCpuPct, 72.0),
                (MetricId::ServerZswapCompressionRatio, 1.0),
                (MetricId::ServerWorldClockRate, 1.0),
                (MetricId::NetSyncHzNear, 7.0),
                (MetricId::CombatHitregSettleMs, 300.0),
            ],
        ),
        mk(
            "baseline-ours-island-30p",
            Variant::Ours,
            Renderer::Server,
            "TheIsland",
            "player_scaling_ladder",
            30,
            "Verified Ours baseline (docs/PERF.md): 30 players @ 120 Hz on The Island.",
            &[
                (MetricId::ServerTickTargetHz, 120.0),
                (MetricId::ServerTickAchievedHz, 120.0),
                (MetricId::ServerTickMeanMs, 1.05),
                (MetricId::ServerTickP99Ms, 13.6),
                (MetricId::ServerPmuInstructionsPerTick, 780_000.0),
                (MetricId::ServerAutosaveFreezeMs, 190.0),
                (MetricId::ServerRssMb, 3_669.0),
                (MetricId::ServerCpuPct, 5.0),
                (MetricId::ServerZswapCompressionRatio, 3.38),
                (MetricId::ServerWorldClockRate, 0.9999),
                (MetricId::NetSyncHzNear, 1000.0),
                (MetricId::CombatHitregSettleMs, 0.0),
            ],
        ),
        mk(
            "baseline-stock-ragnarok-30p",
            Variant::Stock,
            Renderer::Server,
            "Ragnarok",
            "server_tick_30p",
            30,
            "Verified Stock baseline (docs/PERF.md): 30 players @ 120 Hz on Ragnarok.",
            &[(MetricId::ServerTickMeanMs, 6.32)],
        ),
        mk(
            "baseline-ours-ragnarok-30p",
            Variant::Ours,
            Renderer::Server,
            "Ragnarok",
            "server_tick_30p",
            30,
            "Verified Ours baseline (docs/PERF.md): 30 players @ 120 Hz on Ragnarok.",
            &[(MetricId::ServerTickMeanMs, 1.60)],
        ),
        mk(
            "baseline-stock-gen2-30p",
            Variant::Stock,
            Renderer::Server,
            "Gen2",
            "server_tick_30p",
            30,
            "Verified Stock baseline (docs/PERF.md): 30 players @ 120 Hz on Genesis Part 2.",
            &[(MetricId::ServerTickMeanMs, 6.43)],
        ),
        mk(
            "baseline-ours-gen2-30p",
            Variant::Ours,
            Renderer::Server,
            "Gen2",
            "server_tick_30p",
            30,
            "Verified Ours baseline (docs/PERF.md): 30 players @ 120 Hz on Genesis Part 2.",
            &[(MetricId::ServerTickMeanMs, 2.45)],
        ),
        mk(
            "baseline-stock-client-base3000",
            Variant::Stock,
            Renderer::Headless,
            "TheIsland",
            "megabase_3000",
            0,
            "Verified Stock headless CPU FPS next to 3,000-piece base (docs/PERF.md).",
            &[
                (MetricId::ClientAvgFps, 90.0),
                (MetricId::ClientInstancedMergeRatio, 1.0),
            ],
        ),
        mk(
            "baseline-ours-client-base3000",
            Variant::Ours,
            Renderer::Headless,
            "TheIsland",
            "megabase_3000",
            0,
            "Verified Ours headless CPU FPS next to 3,000-piece base (2,903 -> 16 chunks).",
            &[
                (MetricId::ClientAvgFps, 194.0),
                (MetricId::ClientInstancedMergeRatio, 181.4),
            ],
        ),
        mk(
            "baseline-stock-client-tames300",
            Variant::Stock,
            Renderer::Headless,
            "TheIsland",
            "breeding_barn_300",
            0,
            "Verified Stock headless render-thread cost with 300 tames.",
            &[(MetricId::ClientRenderThreadMs, 6.70)],
        ),
        mk(
            "baseline-ours-client-tames300",
            Variant::Ours,
            Renderer::Headless,
            "TheIsland",
            "breeding_barn_300",
            0,
            "Verified Ours headless render-thread cost with 300 tames (-36% / -42% RT).",
            &[(MetricId::ClientRenderThreadMs, 4.32)],
        ),
        mk(
            "baseline-stock-journey-ops",
            Variant::Stock,
            Renderer::Headless,
            "TheIsland",
            "player_journey_ops",
            0,
            "Verified Stock player journey & rollout timings (docs/server.md).",
            &[
                (MetricId::JourneyBrowserDiscoveryS, 60.0),
                (MetricId::JourneyBrowserWorstFrameMs, 690.0),
                (MetricId::JourneyJoinToBodyS, 195.0),
                (MetricId::JourneyCrashRejoinS, 300.0),
                (MetricId::OpsClusterRolloutS, 240.0),
                (MetricId::OpsHotSwapPauseMs, 180_000.0),
                (MetricId::OpsClientDllReloadS, 120.0),
                (MetricId::OpsAutoRollbackS, 180.0),
            ],
        ),
        mk(
            "baseline-ours-journey-ops",
            Variant::Ours,
            Renderer::Headless,
            "TheIsland",
            "player_journey_ops",
            0,
            "Verified Ours player journey & zero-downtime live rollout timings.",
            &[
                (MetricId::JourneyBrowserDiscoveryS, 0.6),
                (MetricId::JourneyBrowserWorstFrameMs, 9.0),
                (MetricId::JourneyJoinToBodyS, 73.0),
                (MetricId::JourneyCrashRejoinS, 0.0),
                (MetricId::OpsClusterRolloutS, 9.7),
                (MetricId::OpsHotSwapPauseMs, 36.0),
                (MetricId::OpsClientDllReloadS, 3.0),
                (MetricId::OpsAutoRollbackS, 1.0),
            ],
        ),
    ]
}

fn verified_baseline_scaling() -> (Vec<ScalingPoint>, Vec<ScalingPoint>) {
    let stock = vec![ScalingPoint {
        player_count: 30,
        variant: Variant::Stock,
        achieved_hz: 30.0,
        tick_mean_ms: 5.44,
        tick_p99_ms: 171.0,
        rss_mb: 7_697.0,
        net_kbps_per_player: 15.0,
        cpu_pct: 100.0,
    }];
    let ours = vec![ScalingPoint {
        player_count: 30,
        variant: Variant::Ours,
        achieved_hz: 120.0,
        tick_mean_ms: 1.05,
        tick_p99_ms: 13.6,
        rss_mb: 3_669.0,
        net_kbps_per_player: 0.0,
        cpu_pct: 38.0,
    }];
    (stock, ours)
}

/// Builds the full compile-time `ark_metrics` catalog grouped by the 6 Human Outcomes and 7 Pillars,
/// annotated with live server/client/benchmark status.
pub fn build_metrics_catalog(c: &Config) -> Value {
    let server_live = live_server_metric_ids();
    let client_live = live_client_metric_ids();

    let mut live_now_keys: HashSet<MetricId> = HashSet::new();
    for info in c.cluster_maps() {
        let p = c.map_dir(&info.map).join(TELEMETRY_LATEST_JSON);
        if let Ok(raw) = std::fs::read_to_string(&p)
            && let Ok(frame) = serde_json::from_str::<ServerTelemetryFrame>(&raw)
        {
            live_now_keys.extend(frame.to_metric_map().into_keys());
        }
    }

    let mut bench_keys: HashSet<MetricId> = HashSet::new();
    for r in verified_baseline_runs() {
        bench_keys.extend(r.metrics.keys().copied());
    }
    if let Some(store) = open_existing_store(c)
        && let Ok(runs) = store.query_runs(&RunFilter { limit: Some(100), ..RunFilter::default() })
    {
        for r in runs {
            bench_keys.extend(r.metrics.keys().copied());
        }
    }

    let classify = |id: MetricId| -> &'static str {
        if server_live.contains(&id) {
            "live_server"
        } else if client_live.contains(&id) {
            "live_client"
        } else if bench_keys.contains(&id) {
            "benchmark"
        } else {
            "planned"
        }
    };

    let mut count_live_server = 0usize;
    let mut count_live_client = 0usize;
    let mut count_benchmark = 0usize;
    let mut count_planned = 0usize;
    for &id in MetricId::ALL {
        match classify(id) {
            "live_server" => count_live_server += 1,
            "live_client" => count_live_client += 1,
            "benchmark" => count_benchmark += 1,
            _ => count_planned += 1,
        }
    }

    let outcomes: Vec<Value> = HumanOutcome::ALL
        .iter()
        .map(|&outcome| {
            let metas = by_outcome(outcome);
            let mut live_count = 0usize;
            let metrics: Vec<Value> = metas
                .iter()
                .map(|m| {
                    let status = classify(m.id);
                    let live_now = live_now_keys.contains(&m.id);
                    if status != "planned" {
                        live_count += 1;
                    }
                    json!({
                        "key": m.key,
                        "label": m.label,
                        "pillar": m.pillar,
                        "pillar_label": m.pillar.label(),
                        "outcome": m.outcome,
                        "outcome_label": m.outcome.label(),
                        "direction": m.direction,
                        "unit": m.unit,
                        "unit_suffix": m.unit.suffix(),
                        "why_it_matters": m.why_it_matters,
                        "status": status,
                        "live_now": live_now,
                    })
                })
                .collect();
            json!({
                "id": outcome,
                "label": outcome.label(),
                "question": outcome.question(),
                "metric_count": metrics.len(),
                "live_count": live_count,
                "metrics": metrics,
            })
        })
        .collect();

    let pillars: Vec<Value> = Pillar::ALL
        .iter()
        .map(|&pillar| {
            let metas = by_pillar(pillar);
            let live_count = metas.iter().filter(|m| classify(m.id) != "planned").count();
            json!({
                "id": pillar,
                "label": pillar.label(),
                "metric_count": metas.len(),
                "live_count": live_count,
            })
        })
        .collect();

    json!({
        "total_metrics": MetricId::ALL.len(),
        "live_now_count": live_now_keys.len(),
        "counts": {
            "live_server": count_live_server,
            "live_client": count_live_client,
            "benchmark": count_benchmark,
            "planned": count_planned,
        },
        "outcomes": outcomes,
        "pillars": pillars,
    })
}

#[derive(Deserialize, Default)]
pub struct MetricsCompareQuery {
    pub scenario: Option<String>,
    pub map: Option<String>,
    pub player_count: Option<u32>,
}

/// Builds live Stock-vs-Ours comparisons and player-scaling curves from `MetricsStore`,
/// gracefully falling back to verified baseline measurements when `runs.jsonl` is empty.
pub fn build_metrics_compare(c: &Config, q: &MetricsCompareQuery) -> Value {
    let store = open_existing_store(c);
    let summary = store
        .as_ref()
        .and_then(|s| s.summary().ok())
        .unwrap_or_else(|| StoreSummary {
            store_dir: c.metrics_dir().display().to_string(),
            ..StoreSummary::default()
        });

    let store_runs = store
        .as_ref()
        .and_then(|s| {
            s.query_runs(&RunFilter {
                scenario: q.scenario.clone(),
                map: q.map.clone(),
                player_count: q.player_count,
                limit: Some(120),
                ..RunFilter::default()
            })
            .ok()
        })
        .unwrap_or_default();

    let using_store_runs = !store_runs.is_empty();
    let active_runs: Vec<BenchmarkRun> = if using_store_runs {
        store_runs
    } else {
        verified_baseline_runs()
            .into_iter()
            .filter(|r| {
                q.scenario.as_ref().is_none_or(|s| r.scenario.eq_ignore_ascii_case(s))
                    && q.map.as_ref().is_none_or(|m| r.map.eq_ignore_ascii_case(m))
                    && q.player_count.is_none_or(|p| r.player_count == p)
            })
            .collect()
    };

    // Build newest (Stock, Ours) comparison reports per (scenario, map, player_count).
    let mut newest_by_key: BTreeMap<(String, String, u32, Variant), BenchmarkRun> = BTreeMap::new();
    for r in &active_runs {
        let key = (r.scenario.clone(), r.map.clone(), r.player_count, r.variant);
        newest_by_key
            .entry(key)
            .and_modify(|cur| {
                if r.timestamp_ms > cur.timestamp_ms {
                    *cur = r.clone();
                }
            })
            .or_insert_with(|| r.clone());
    }

    let mut pair_keys: Vec<(String, String, u32)> = newest_by_key
        .keys()
        .map(|(sc, mp, pc, _)| (sc.clone(), mp.clone(), *pc))
        .collect();
    pair_keys.sort();
    pair_keys.dedup();

    let mut comparisons = Vec::new();
    let mut rows_by_outcome: BTreeMap<&'static str, Vec<Value>> = BTreeMap::new();
    for &o in HumanOutcome::ALL {
        rows_by_outcome.insert(o.as_str(), Vec::new());
    }

    for (sc, mp, pc) in pair_keys {
        let stock = newest_by_key.get(&(sc.clone(), mp.clone(), pc, Variant::Stock));
        let ours = newest_by_key.get(&(sc.clone(), mp.clone(), pc, Variant::Ours));
        if let (Some(s), Some(o)) = (stock, ours) {
            let report = compare_stock_vs_ours(s, o);
            for row in &report.rows {
                if let Some(bucket) = rows_by_outcome.get_mut(row.outcome.as_str()) {
                    bucket.push(json!({
                        "scenario": report.scenario,
                        "map": report.map,
                        "player_count": report.player_count,
                        "metric": row.metric,
                        "label": row.label,
                        "pillar": row.pillar,
                        "outcome": row.outcome,
                        "direction": row.direction,
                        "unit": row.unit,
                        "unit_suffix": row.unit.suffix(),
                        "stock": row.stock,
                        "ours": row.ours,
                        "delta": row.delta,
                        "pct_change": row.pct_change,
                        "gain_factor": row.gain_factor,
                        "status": row.status,
                        "summary": row.summary,
                    }));
                }
            }
            comparisons.push(report);
        }
    }

    // Scaling ladder (`1 -> 1,000` players): prefer live store curves, fall back to verified baseline.
    let scaling_scenario = q.scenario.as_deref().unwrap_or("player_scaling_ladder");
    let store_stock_curve = store
        .as_ref()
        .and_then(|s| s.scaling_curve(scaling_scenario, q.map.as_deref(), Variant::Stock).ok())
        .unwrap_or_default();
    let store_ours_curve = store
        .as_ref()
        .and_then(|s| s.scaling_curve(scaling_scenario, q.map.as_deref(), Variant::Ours).ok())
        .unwrap_or_default();

    let (scaling_source, stock_curve, ours_curve) = if !store_stock_curve.is_empty() || !store_ours_curve.is_empty() {
        ("store", store_stock_curve, store_ours_curve)
    } else {
        let (s, o) = verified_baseline_scaling();
        ("verified_baseline", s, o)
    };

    let cliffs = json!({
        "stock": {
            "hz30": capacity_cliff(&stock_curve, 30.0),
            "hz60": capacity_cliff(&stock_curve, 60.0),
            "hz120": capacity_cliff(&stock_curve, 120.0),
        },
        "ours": {
            "hz30": capacity_cliff(&ours_curve, 30.0),
            "hz60": capacity_cliff(&ours_curve, 60.0),
            "hz120": capacity_cliff(&ours_curve, 120.0),
        },
    });

    // Client GPU / CPU matrix runs (D3D11, Vulkan, Headless).
    let client_runs: Vec<Value> = active_runs
        .iter()
        .filter(|r| matches!(r.renderer, Renderer::D3d11 | Renderer::Vulkan | Renderer::Headless))
        .map(|r| {
            json!({
                "id": r.id,
                "variant": r.variant,
                "renderer": r.renderer,
                "gpu": r.gpu,
                "resolution": r.resolution,
                "quality": r.quality,
                "map": r.map,
                "scenario": r.scenario,
                "avg_fps": r.metrics.get(&MetricId::ClientAvgFps),
                "one_pct_low_fps": r.metrics.get(&MetricId::ClientOnePctLowFps),
                "point_one_pct_low_fps": r.metrics.get(&MetricId::ClientPointOnePctLowFps),
                "gt_ms": r.metrics.get(&MetricId::ClientGameThreadMs),
                "rt_ms": r.metrics.get(&MetricId::ClientRenderThreadMs),
                "gpu_ms": r.metrics.get(&MetricId::ClientGpuFrameMs),
                "vram_used_mb": r.metrics.get(&MetricId::ClientVramUsedMb),
                "draw_calls": r.metrics.get(&MetricId::ClientDrawCalls),
                "merge_ratio": r.metrics.get(&MetricId::ClientInstancedMergeRatio),
            })
        })
        .collect();

    json!({
        "source": if using_store_runs { "store" } else { "verified_baseline" },
        "store": summary,
        "scaling": {
            "scenario": scaling_scenario,
            "source": scaling_source,
            "ladder_targets": LADDER_TARGETS,
            "stock": stock_curve,
            "ours": ours_curve,
            "cliffs": cliffs,
        },
        "comparisons": comparisons,
        "by_outcome": rows_by_outcome,
        "client_matrix": client_runs,
        "runs_count": active_runs.len(),
    })
}

/// Authenticated 158-metric catalog route (`GET /api/metrics/catalog`).
pub async fn metrics_catalog(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    let c = app.cfg();
    let body = tokio::task::spawn_blocking(move || build_metrics_catalog(&c))
        .await
        .unwrap_or_else(|_| json!({ "error": "metrics catalog failed" }));
    gzip_json(&h, "no-cache", &body)
}

/// Authenticated Stock-vs-Ours benchmark comparison & scaling curve route (`GET /api/metrics/compare`).
pub async fn metrics_compare(
    State(app): State<Shared>,
    h: HeaderMap,
    Query(q): Query<MetricsCompareQuery>,
) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    let c = app.cfg();
    let body = tokio::task::spawn_blocking(move || build_metrics_compare(&c, &q))
        .await
        .unwrap_or_else(|_| json!({ "error": "metrics compare failed" }));
    gzip_json(&h, "no-cache", &body)
}

pub async fn logs(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    let c = app.cfg();
    let mut server_logs = vec![];
    for m in server::running(&c).await {
        let title = c.map_info(&m).map(|i| i.title).unwrap_or_else(|| m.clone());
        server_logs.push(json!({ "map": title, "lines": server::tail(&c.server_log(&m), 60) }));
    }
    Json(json!({
        "server": server_logs,
        "activity": server::tail(&c.audit_log(), 100),
        "live_changes": gate::read_live_changes(&c.gate_dir(), 100),
    }))
    .into_response()
}

pub async fn gate_status(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    Json(gate::gate_status_json(&app.cfg())).into_response()
}

pub fn read_map_runtime_status(map_dir: &Path, gate_dir: &Path, map: &str) -> Value {
    let arkfix = util::read_json_file(&map_dir.join(ARKFIX_LOADED_JSON));
    let livemods = util::read_json_file(&map_dir.join(LIVEMODS_LOADED_JSON));
    let known_good = gate::load_known_good_manifest(gate_dir, map).map(|m| {
        json!({
            "arkfix_hash": m.arkfix_hash,
            "livemods_hash": m.livemods_hash,
            "captured_at": m.captured_at,
        })
    });
    let pending = gate::read_pending_change(map_dir).map(|p| {
        json!({
            "kind": p.kind,
            "what": p.what,
            "hash": p.hash,
            "ts": p.ts,
            "hot_swapped": p.hot_swapped,
        })
    });
    json!({
        "arkfix": arkfix,
        "livemods": livemods,
        "known_good": known_good,
        "pending": pending,
    })
}

pub async fn diagnostics(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    let c = app.cfg();
    let loadavg = std::fs::read_to_string("/proc/loadavg")
        .ok()
        .map(|s| s.split_whitespace().take(3).collect::<Vec<_>>().join(" "))
        .unwrap_or_default();
    let (mem_avail_mb, mem_total_mb, swap_used_mb) = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .map(|s| env::parse_meminfo(&s))
        .unwrap_or((None, None, None));
    let mem_total = mem_total_mb.unwrap_or(0);
    let mem_avail = mem_avail_mb.unwrap_or(0);
    let swap_used = swap_used_mb.unwrap_or(0);
    let disk_free_gb = tokio::process::Command::new("df")
        .args(["-BG", "--output=avail", "/"])
        .output()
        .await
        .ok()
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .nth(1)
                .and_then(|l| l.trim().trim_end_matches('G').parse::<u64>().ok())
        });

    let running = server::running(&c).await;
    let mut handles = Vec::new();
    for info in c.cluster_maps() {
        let c2 = c.clone();
        let is_up = running.iter().any(|m| m == &info.map);
        handles.push(tokio::spawn(async move {
            let unit = c2.unit(&info.map);
            let rcon_ms = if is_up {
                let t0 = Instant::now();
                match server::rcon(&c2, &info.map, "ListPlayers").await {
                    Ok(_) => Some(t0.elapsed().as_millis() as u64),
                    Err(_) => None,
                }
            } else {
                None
            };
            let jlog = tokio::process::Command::new("journalctl")
                .args(["-u", &unit, "-n", "25", "--no-pager", "-o", "short-iso"])
                .output()
                .await
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).lines().map(String::from).collect::<Vec<_>>())
                .unwrap_or_default();
            let map_dir = c2.map_dir(&info.map);
            let server_diag = std::fs::read_to_string(map_dir.join(SERVER_DIAG_JSONL))
                .ok()
                .and_then(|raw| raw.lines().rev().find(|l| !l.trim().is_empty()).and_then(|l| serde_json::from_str::<Value>(l).ok()));
            let runtime = read_map_runtime_status(&map_dir, &c2.gate_dir(), &info.map);
            json!({
                "map": info.map,
                "title": info.title,
                "running": is_up,
                "rcon_ms": rcon_ms,
                "tick": server_diag,
                "runtime": runtime,
                "journal": jlog,
            })
        }));
    }
    let mut maps = Vec::new();
    for h in handles {
        if let Ok(v) = h.await {
            maps.push(v);
        }
    }
    let client_reports = load_recent_client_reports(&client_reports_dir(&c), 20);
    Json(json!({
        "host": {
            "loadavg": loadavg,
            "mem_total_mb": mem_total,
            "mem_used_mb": mem_total.saturating_sub(mem_avail),
            "swap_used_mb": swap_used,
            "disk_free_gb": disk_free_gb,
        },
        "maps": maps,
        "client_reports": client_reports,
    }))
    .into_response()
}

#[derive(Deserialize)]
pub struct BobQuery {
    q: String,
    #[serde(default)]
    map: String,
}

pub async fn bob_ask(State(app): State<Shared>, h: HeaderMap, Query(q): Query<BobQuery>) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    let c = app.cfg();
    let map = if q.map.is_empty() {
        c.maps.first().map(String::as_str).unwrap_or("TheIsland")
    } else {
        q.map.as_str()
    };
    let lines = bob::answer(&c, map, &q.q);
    Json(json!({ "map": map, "query": q.q, "lines": lines })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_contracts::paths::PENDING_CHANGE_JSON;

    #[test]
    fn read_map_runtime_status_reads_receipts_known_good_and_pending() {
        let root = std::env::temp_dir().join(format!("ark-panel-runtime-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let map_dir = root.join("maps/TheIsland");
        let gate_dir = root.join("gate");
        let good_dir = gate_dir.join("good/TheIsland");
        std::fs::create_dir_all(&map_dir).unwrap();
        std::fs::create_dir_all(&good_dir).unwrap();

        let empty = read_map_runtime_status(&map_dir, &gate_dir, "TheIsland");
        assert!(empty["arkfix"].is_null());
        assert!(empty["livemods"].is_null());
        assert!(empty["known_good"].is_null());
        assert!(empty["pending"].is_null());

        std::fs::write(
            map_dir.join(ARKFIX_LOADED_JSON),
            r#"{"sha256":"a1b2c3d4e5f60000","gen":3,"pid":4242,"ok":true,"hooks":32,"taps":8,"hot_swap":true,"hot_swapped":true,"swap_ms":36.2,"ticks":900,"at":1796600100}"#,
        )
        .unwrap();
        std::fs::write(
            map_dir.join(LIVEMODS_LOADED_JSON),
            r#"{"sha256":"1122334455667788","gen":2,"pid":4242,"ok":true,"load_ms":145.5,"ticks":900,"at":1796600105}"#,
        )
        .unwrap();
        std::fs::write(
            good_dir.join("manifest.kv"),
            "map=TheIsland\narkfix_hash=a1b2c3d4e5f60000\nlivemods_hash=1122334455667788\ncaptured_at=1796600000\n",
        )
        .unwrap();
        std::fs::write(
            map_dir.join(PENDING_CHANGE_JSON),
            r#"{"ts":1796600100,"kind":"arkfix","what":"promote arkfix","hash":"a1b2c3d4e5f60000","by":"jon","prev_good_dir":"/srv/ark/gate/good/TheIsland","hot_swapped":true}"#,
        )
        .unwrap();

        let st = read_map_runtime_status(&map_dir, &gate_dir, "TheIsland");
        assert_eq!(st["arkfix"]["sha256"], "a1b2c3d4e5f60000");
        assert_eq!(st["arkfix"]["gen"], 3);
        assert_eq!(st["arkfix"]["hot_swap"], true);
        assert_eq!(st["livemods"]["sha256"], "1122334455667788");
        assert_eq!(st["livemods"]["gen"], 2);
        assert_eq!(st["known_good"]["arkfix_hash"], "a1b2c3d4e5f60000");
        assert_eq!(st["known_good"]["livemods_hash"], "1122334455667788");
        assert_eq!(st["pending"]["kind"], "arkfix");
        assert_eq!(st["pending"]["hot_swapped"], true);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn sample_telemetry_frame(map: &str, ts_ms: u64, mean_ms: f64, p99_ms: f64) -> ServerTelemetryFrame {
        ServerTelemetryFrame {
            schema_version: TELEMETRY_SCHEMA_VERSION,
            timestamp_ms: ts_ms,
            map: map.into(),
            hires: false,
            cadence_s: 10.0,
            tick: ServerTickStats {
                target_hz: 120.0,
                tick_hz: 119.5,
                sample_count: 1195,
                mean_ms,
                p50_ms: mean_ms * 0.9,
                p95_ms: p99_ms * 0.85,
                p99_ms,
                p99_9_ms: p99_ms * 1.2,
                max_ms: p99_ms * 1.4,
                over_8_33ms: 2,
                over_16_67ms: 0,
                over_33_33ms: 0,
                hitches_50ms: 0,
                hitches_100ms: 0,
                hitches_250ms: 0,
                hitches_500ms: 0,
                world_clock_rate: Some(1.0),
                uptime_s: 1200.0,
            },
            world: ServerWorldStats {
                online_players: 4,
                capable_players: 4,
                wild_dinos: Some(21_400),
                tamed_dinos: Some(120),
                total_actors: Some(48_900),
                uobject_count: Some(390_000),
                open_beds: Some(19),
                active_mods: 4,
            },
            combat: ServerCombatStats {
                shots_judged: 28,
                client_assisted_hits: 9,
                instant_settles: 27,
                multi_arrow_waits: 1,
                broken_arrow_fallbacks: 2,
                reload_lock_resyncs: 1,
                netrate_synced_targets: 14,
                netrate_animated_targets: 14,
                netrate_tick_ms: 0.24,
                ..ServerCombatStats::default()
            },
            process: ServerProcessStats {
                pid: 4242,
                rss_mb: 3_620.0,
                pss_mb: Some(3_410.0),
                private_dirty_mb: Some(3_320.0),
                shared_clean_mb: Some(280.0),
                swap_mb: 840.0,
                zswap_stored_mb: Some(1_690.0),
                zswap_pool_mb: Some(500.0),
                zswap_ratio: Some(3.38),
                major_faults_per_sec: 0.0,
                minor_faults_per_sec: 120.0,
                voluntary_ctx_switches_per_sec: 410.0,
                involuntary_ctx_switches_per_sec: 12.0,
                threads: 24,
                cpu_user_pct: 18.2,
                cpu_sys_pct: 3.1,
                cpu_total_pct: 21.3,
                disk_read_bps: 4096.0,
                disk_write_bps: 8192.0,
                save_size_mb: Some(48.5),
                last_autosave_freeze_ms: Some(11.8),
                last_autosave_wall_ms: Some(3_420.0),
                last_autosave_ok: Some(true),
            },
            telemetry_us_per_min: 950.0,
            telemetry_overhead_pct: 0.0016,
        }
    }

    #[test]
    fn collect_cluster_telemetry_reads_latest_and_caps_sparkline_to_60() {
        let root = std::env::temp_dir().join(format!("ark-panel-telemetry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut cfg = crate::config::tests::sample_config();
        cfg.ark_dir = root.clone();
        cfg.maps = vec!["TheIsland".into(), "Ragnarok".into()];

        let island_dir = cfg.map_dir("TheIsland");
        let hist_dir = island_dir.join(TELEMETRY_DIR);
        std::fs::create_dir_all(&hist_dir).unwrap();
        std::fs::create_dir_all(cfg.map_dir("Ragnarok")).unwrap();

        let base_ts = 1_796_601_600_000u64; // 2026-12-07 UTC
        let day = utc_day_from_ms(base_ts);
        let mut jsonl = String::new();
        for i in 0..75u64 {
            let f = sample_telemetry_frame("TheIsland", base_ts + i * 10_000, 1.0 + i as f64 * 0.01, 4.0 + i as f64 * 0.05);
            jsonl.push_str(&serde_json::to_string(&f).unwrap());
            jsonl.push('\n');
        }
        std::fs::write(hist_dir.join(format!("{day}.jsonl")), jsonl).unwrap();
        let latest = sample_telemetry_frame("TheIsland", base_ts + 74 * 10_000, 1.74, 7.70);
        std::fs::write(island_dir.join(TELEMETRY_LATEST_JSON), serde_json::to_string(&latest).unwrap()).unwrap();

        let mut states = HashMap::new();
        states.insert("TheIsland".into(), "online".into());
        states.insert("Ragnarok".into(), "stopped".into());

        let resp = collect_cluster_telemetry(&cfg, &states, base_ts + 74 * 10_000 + 2_000);
        assert_eq!(resp["utc_day"], day);
        let maps = resp["maps"].as_array().unwrap();
        assert_eq!(maps.len(), 2);

        // TheIsland has live latest + exactly last 60 sparkline points (indices 15..75).
        assert_eq!(maps[0]["map"], "TheIsland");
        assert_eq!(maps[0]["latest"]["tick"]["tick_hz"], 119.5);
        assert_eq!(maps[0]["latest"]["world"]["open_beds"], 19);
        assert_eq!(maps[0]["latest"]["combat"]["instant_settles"], 27);
        let hist = maps[0]["history"].as_array().unwrap();
        assert_eq!(hist.len(), TELEMETRY_SPARKLINE_LIMIT);
        assert_eq!(hist[0]["timestamp_ms"], base_ts + 15 * 10_000);
        assert_eq!(hist[59]["timestamp_ms"], base_ts + 74 * 10_000);

        // Ragnarok gracefully returns null latest when not yet promoted.
        assert_eq!(maps[1]["map"], "Ragnarok");
        assert!(maps[1]["latest"].is_null());
        assert_eq!(maps[1]["history"].as_array().unwrap().len(), 0);
        assert!(resp["host"]["zswap"].is_object());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn metrics_catalog_covers_all_158_metrics_across_6_outcomes_and_7_pillars() {
        let root = std::env::temp_dir().join(format!("ark-panel-catalog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut cfg = crate::config::tests::sample_config();
        cfg.ark_dir = root.clone();
        cfg.maps = vec!["TheIsland".into()];
        std::fs::create_dir_all(cfg.map_dir("TheIsland")).unwrap();

        let cat = build_metrics_catalog(&cfg);
        assert_eq!(cat["total_metrics"].as_u64(), Some(MetricId::ALL.len() as u64));
        assert!(cat["total_metrics"].as_u64().unwrap() >= 150);

        let outcomes = cat["outcomes"].as_array().unwrap();
        assert_eq!(outcomes.len(), 6);
        let outcome_sum: usize = outcomes.iter().map(|o| o["metrics"].as_array().unwrap().len()).sum();
        assert_eq!(outcome_sum, MetricId::ALL.len());

        let pillars = cat["pillars"].as_array().unwrap();
        assert_eq!(pillars.len(), 7);
        let pillar_sum: usize = pillars.iter().map(|p| p["metric_count"].as_u64().unwrap() as usize).sum();
        assert_eq!(pillar_sum, MetricId::ALL.len());

        assert!(cat["counts"]["live_server"].as_u64().unwrap() >= 35);
        assert!(cat["counts"]["live_client"].as_u64().unwrap() >= 25);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn metrics_compare_falls_back_to_verified_baseline_and_reads_live_store_curves() {
        let root = std::env::temp_dir().join(format!("ark-panel-compare-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut cfg = crate::config::tests::sample_config();
        cfg.ark_dir = root.clone();

        // Empty store -> graceful verified_baseline fallback.
        let fallback = build_metrics_compare(&cfg, &MetricsCompareQuery::default());
        assert_eq!(fallback["source"], "verified_baseline");
        assert_eq!(fallback["scaling"]["source"], "verified_baseline");
        assert_eq!(fallback["scaling"]["ours"][0]["player_count"], 30);
        assert_eq!(fallback["scaling"]["cliffs"]["ours"]["hz60"], 30);
        assert!(fallback["comparisons"].as_array().unwrap().len() >= 4);
        assert!(fallback["by_outcome"]["player_capacity"].as_array().unwrap().len() >= 2);
        assert!(fallback["by_outcome"]["time_to_fun"].as_array().unwrap().len() >= 4);

        // Ingest real scaling ladder runs into MetricsStore -> live store curves win immediately.
        let store = MetricsStore::open(cfg.metrics_dir()).unwrap();
        for (variant, p, hz, mean, p99) in [
            (Variant::Stock, 30u32, 30.0, 12.0, 31.0),
            (Variant::Stock, 70u32, 18.0, 48.0, 95.0),
            (Variant::Ours, 30u32, 120.0, 1.5, 5.2),
            (Variant::Ours, 70u32, 118.0, 4.1, 11.4),
            (Variant::Ours, 100u32, 92.0, 9.2, 21.0),
        ] {
            store
                .append_run(&BenchmarkRun {
                    id: format!("{variant:?}-{p}"),
                    timestamp_ms: 1_796_601_600_000 + u64::from(p) * 1000,
                    git_sha: "abc1234".into(),
                    variant,
                    renderer: Renderer::Server,
                    gpu: None,
                    resolution: None,
                    quality: None,
                    map: "TheIsland".into(),
                    scenario: "player_scaling_ladder".into(),
                    player_count: p,
                    duration_s: 60.0,
                    notes: None,
                    metrics: [
                        (MetricId::ServerTickAchievedHz, hz),
                        (MetricId::ServerTickMeanMs, mean),
                        (MetricId::ServerTickP99Ms, p99),
                        (MetricId::ServerRssMb, 4_200.0 + f64::from(p) * 12.0),
                        (MetricId::ServerCpuPct, 40.0 + f64::from(p) * 0.8),
                    ]
                    .into_iter()
                    .collect(),
                    samples: Vec::new(),
                })
                .unwrap();
        }

        let live = build_metrics_compare(&cfg, &MetricsCompareQuery::default());
        assert_eq!(live["source"], "store");
        assert_eq!(live["scaling"]["source"], "store");
        assert_eq!(live["scaling"]["stock"].as_array().unwrap().len(), 2);
        assert_eq!(live["scaling"]["ours"].as_array().unwrap().len(), 3);
        assert_eq!(live["scaling"]["cliffs"]["stock"]["hz30"], 30);
        assert_eq!(live["scaling"]["cliffs"]["ours"]["hz120"], 30);
        assert_eq!(live["scaling"]["cliffs"]["ours"]["hz60"], 70);
        assert_eq!(live["scaling"]["cliffs"]["ours"]["hz30"], 100);
        let _ = std::fs::remove_dir_all(&root);
    }
}
