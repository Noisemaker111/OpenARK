//! Typed server/client telemetry frames, benchmark runs, scaling points, and comparison schemas.
use crate::catalog::{Direction, HumanOutcome, MetricId, Pillar, Unit};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const TELEMETRY_SCHEMA_VERSION: u32 = 1;

/// Whether a run represents stock ARK or our patched engine/server build.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Variant {
    Stock,
    Ours,
}

impl Variant {
    pub fn from_str_loose(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "stock" | "vanilla" | "baseline" => Some(Self::Stock),
            "ours" | "patched" | "arkfix" | "candidate" => Some(Self::Ours),
            _ => None,
        }
    }
}

/// Execution backend for client or server benchmarks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Renderer {
    D3d11,
    Vulkan,
    Headless,
    Server,
}

impl Renderer {
    pub fn from_str_loose(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "d3d11" | "dx11" => Some(Self::D3d11),
            "vulkan" | "vk" => Some(Self::Vulkan),
            "headless" | "cpu" => Some(Self::Headless),
            "server" | "linux" => Some(Self::Server),
            _ => None,
        }
    }
}

/// Summary statistics over a finite numeric distribution.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DistributionStats {
    pub count: usize,
    pub min: f64,
    pub max: f64,
    pub mean: f64,
    pub stddev: f64,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub p99_9: f64,
}

/// PresentMon-grade client frame pacing statistics derived from per-frame durations (ms).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FramePacingStats {
    pub frame_ms: DistributionStats,
    pub avg_fps: f64,
    pub median_fps: f64,
    pub one_pct_low_fps: f64,
    pub point_one_pct_low_fps: f64,
    pub jitter_ms: f64,
    pub stutter_count: u32,
    pub over_33ms: u32,
    pub over_100ms: u32,
    pub over_500ms: u32,
}

/// Rolling server simulation tick timing and hitch buckets.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ServerTickStats {
    pub target_hz: f64,
    pub tick_hz: f64,
    pub sample_count: u32,
    pub mean_ms: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub p99_9_ms: f64,
    pub max_ms: f64,
    pub over_8_33ms: u32,
    pub over_16_67ms: u32,
    pub over_33_33ms: u32,
    pub hitches_50ms: u32,
    pub hitches_100ms: u32,
    pub hitches_250ms: u32,
    pub hitches_500ms: u32,
    pub world_clock_rate: Option<f64>,
    pub uptime_s: f64,
}

/// Cheaply readable live world & entity counts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerWorldStats {
    pub online_players: u32,
    pub capable_players: u32,
    pub wild_dinos: Option<u32>,
    pub tamed_dinos: Option<u32>,
    pub total_actors: Option<u32>,
    pub uobject_count: Option<u32>,
    pub open_beds: Option<u32>,
    pub active_mods: u32,
}

/// Cumulative and per-window combat, hitreg, weapon-sync, and high-rate netrate stats.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ServerCombatStats {
    pub shots_judged: u64,
    pub client_assisted_hits: u64,
    pub server_counted_hits: u64,
    pub redirected_hits: u64,
    pub instant_settles: u64,
    pub multi_arrow_waits: u64,
    pub broken_arrow_fallbacks: u64,
    pub rejected_hits: u64,
    pub reload_lock_resyncs: u64,
    pub weapon_fire_dropped: u64,
    pub weapon_reload_dropped: u64,
    pub netrate_synced_targets: u32,
    pub netrate_animated_targets: u32,
    pub netrate_tick_ms: f64,
}

/// Linux OS process memory, fault, CPU, I/O, zswap, and autosave telemetry.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ServerProcessStats {
    pub pid: u32,
    pub rss_mb: f64,
    pub pss_mb: Option<f64>,
    pub private_dirty_mb: Option<f64>,
    pub shared_clean_mb: Option<f64>,
    pub swap_mb: f64,
    pub zswap_stored_mb: Option<f64>,
    pub zswap_pool_mb: Option<f64>,
    pub zswap_ratio: Option<f64>,
    pub major_faults_per_sec: f64,
    pub minor_faults_per_sec: f64,
    pub voluntary_ctx_switches_per_sec: f64,
    pub involuntary_ctx_switches_per_sec: f64,
    pub threads: u32,
    pub cpu_user_pct: f64,
    pub cpu_sys_pct: f64,
    pub cpu_total_pct: f64,
    pub disk_read_bps: f64,
    pub disk_write_bps: f64,
    pub save_size_mb: Option<f64>,
    pub last_autosave_freeze_ms: Option<f64>,
    pub last_autosave_wall_ms: Option<f64>,
    pub last_autosave_ok: Option<bool>,
}

/// Structured live telemetry frame emitted continuously by every Linux ARK server map.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ServerTelemetryFrame {
    pub schema_version: u32,
    pub timestamp_ms: u64,
    pub map: String,
    pub hires: bool,
    pub cadence_s: f64,
    pub tick: ServerTickStats,
    pub world: ServerWorldStats,
    pub combat: ServerCombatStats,
    pub process: ServerProcessStats,
    pub telemetry_us_per_min: f64,
    pub telemetry_overhead_pct: f64,
}

impl ServerTelemetryFrame {
    /// Projects this live server snapshot into the canonical `MetricId` map.
    pub fn to_metric_map(&self) -> BTreeMap<MetricId, f64> {
        let mut m = BTreeMap::new();
        m.insert(MetricId::ServerTickTargetHz, self.tick.target_hz);
        m.insert(MetricId::ServerTickAchievedHz, self.tick.tick_hz);
        m.insert(MetricId::ServerTickMeanMs, self.tick.mean_ms);
        m.insert(MetricId::ServerTickP50Ms, self.tick.p50_ms);
        m.insert(MetricId::ServerTickP95Ms, self.tick.p95_ms);
        m.insert(MetricId::ServerTickP99Ms, self.tick.p99_ms);
        m.insert(MetricId::ServerTickP999Ms, self.tick.p99_9_ms);
        m.insert(MetricId::ServerTickMaxMs, self.tick.max_ms);
        m.insert(MetricId::ServerTicksOver8Ms, f64::from(self.tick.over_8_33ms));
        m.insert(MetricId::ServerTicksOver16Ms, f64::from(self.tick.over_16_67ms));
        m.insert(MetricId::ServerTicksOver33Ms, f64::from(self.tick.over_33_33ms));
        m.insert(MetricId::ServerHitchesOver50Ms, f64::from(self.tick.hitches_50ms));
        m.insert(MetricId::ServerHitchesOver100Ms, f64::from(self.tick.hitches_100ms));
        m.insert(MetricId::ServerHitchesOver250Ms, f64::from(self.tick.hitches_250ms));
        m.insert(MetricId::ServerHitchesOver500Ms, f64::from(self.tick.hitches_500ms));
        if let Some(rate) = self.tick.world_clock_rate {
            m.insert(MetricId::ServerWorldClockRate, rate);
        }

        m.insert(MetricId::CapacityOnlinePlayers, f64::from(self.world.online_players));
        if let Some(n) = self.world.wild_dinos {
            m.insert(MetricId::ServerActiveWildDinos, f64::from(n));
        }
        if let Some(n) = self.world.tamed_dinos {
            m.insert(MetricId::ServerActiveTames, f64::from(n));
        }
        if let Some(n) = self.world.total_actors {
            m.insert(MetricId::ServerTotalActors, f64::from(n));
        }
        if let Some(n) = self.world.uobject_count {
            m.insert(MetricId::ServerUObjectCount, f64::from(n));
        }
        if let Some(n) = self.world.open_beds {
            m.insert(MetricId::ServerOpenBedCount, f64::from(n));
        }

        m.insert(MetricId::CombatShotsJudged, self.combat.shots_judged as f64);
        m.insert(
            MetricId::CombatClientAssistedHits,
            self.combat.client_assisted_hits as f64,
        );
        let settles_total = self.combat.instant_settles + self.combat.multi_arrow_waits;
        if settles_total > 0 {
            m.insert(
                MetricId::CombatInstantSettlePct,
                (self.combat.instant_settles as f64 / settles_total as f64) * 100.0,
            );
        }
        m.insert(
            MetricId::CombatBrokenArrowFallbacks,
            self.combat.broken_arrow_fallbacks as f64,
        );
        m.insert(
            MetricId::CombatReloadLockResyncs,
            self.combat.reload_lock_resyncs as f64,
        );
        m.insert(
            MetricId::CombatNetrateSyncedTargets,
            f64::from(self.combat.netrate_synced_targets),
        );
        m.insert(MetricId::CombatNetrateTickMs, self.combat.netrate_tick_ms);

        m.insert(MetricId::ServerRssMb, self.process.rss_mb);
        if let Some(v) = self.process.pss_mb {
            m.insert(MetricId::ServerPssMb, v);
        }
        if let Some(v) = self.process.private_dirty_mb {
            m.insert(MetricId::ServerPrivateDirtyMb, v);
        }
        if let Some(v) = self.process.shared_clean_mb {
            m.insert(MetricId::ServerSharedCleanMb, v);
        }
        m.insert(MetricId::ServerSwapMb, self.process.swap_mb);
        if let Some(v) = self.process.zswap_stored_mb {
            m.insert(MetricId::ServerZswapStoredMb, v);
        }
        if let Some(v) = self.process.zswap_pool_mb {
            m.insert(MetricId::ServerZswapPoolMb, v);
        }
        if let Some(v) = self.process.zswap_ratio {
            m.insert(MetricId::ServerZswapCompressionRatio, v);
        }
        m.insert(MetricId::ServerMajorFaultsPerSec, self.process.major_faults_per_sec);
        m.insert(MetricId::ServerMinorFaultsPerSec, self.process.minor_faults_per_sec);
        m.insert(
            MetricId::ServerCtxSwitchesPerSec,
            self.process.voluntary_ctx_switches_per_sec + self.process.involuntary_ctx_switches_per_sec,
        );
        m.insert(MetricId::ServerThreadsCount, f64::from(self.process.threads));
        m.insert(MetricId::ServerCpuPct, self.process.cpu_total_pct);
        m.insert(MetricId::ServerDiskReadBps, self.process.disk_read_bps);
        m.insert(MetricId::ServerDiskWriteBps, self.process.disk_write_bps);
        if let Some(v) = self.process.save_size_mb {
            m.insert(MetricId::ServerSaveSizeMb, v);
        }
        if let Some(v) = self.process.last_autosave_freeze_ms {
            m.insert(MetricId::ServerAutosaveFreezeMs, v);
        }
        if let Some(v) = self.process.last_autosave_wall_ms {
            m.insert(MetricId::ServerAutosaveWallMs, v);
        }
        m.insert(MetricId::ServerTelemetryCostUsPerMin, self.telemetry_us_per_min);
        m
    }
}

/// Structured live or benchmark telemetry frame emitted by the Windows ARK client DLL.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClientTelemetryFrame {
    pub schema_version: u32,
    pub timestamp_ms: u64,
    pub map: String,
    pub renderer: Renderer,
    pub resolution: String,
    pub quality: String,
    pub gpu_name: String,
    pub pacing: FramePacingStats,
    pub gt_ms: f64,
    pub rt_ms: f64,
    pub rhi_ms: f64,
    pub gpu_ms: f64,
    pub draw_calls: u32,
    pub triangles: u64,
    pub occlusion_queries: u32,
    pub vram_used_mb: f64,
    pub vram_budget_mb: f64,
    pub vram_spill_mb: f64,
    pub gpu_util_pct: f64,
    pub gpu_power_w: f64,
    pub gpu_temp_c: f64,
    pub working_set_mb: f64,
    pub pso_stalls: u32,
    pub pso_stall_ms: f64,
    #[serde(default)]
    pub extra: BTreeMap<MetricId, f64>,
}

impl ClientTelemetryFrame {
    /// Projects this client telemetry frame into the canonical `MetricId` map.
    pub fn to_metric_map(&self) -> BTreeMap<MetricId, f64> {
        let mut m = self.extra.clone();
        m.insert(MetricId::ClientAvgFps, self.pacing.avg_fps);
        m.insert(MetricId::ClientMedianFps, self.pacing.median_fps);
        m.insert(MetricId::ClientOnePctLowFps, self.pacing.one_pct_low_fps);
        m.insert(MetricId::ClientPointOnePctLowFps, self.pacing.point_one_pct_low_fps);
        m.insert(MetricId::ClientFrameTimeP50Ms, self.pacing.frame_ms.p50);
        m.insert(MetricId::ClientFrameTimeP95Ms, self.pacing.frame_ms.p95);
        m.insert(MetricId::ClientFrameTimeP99Ms, self.pacing.frame_ms.p99);
        m.insert(MetricId::ClientFrameTimeP999Ms, self.pacing.frame_ms.p99_9);
        m.insert(MetricId::ClientFrameTimeMaxMs, self.pacing.frame_ms.max);
        m.insert(MetricId::ClientFrameJitterMs, self.pacing.jitter_ms);
        m.insert(MetricId::ClientMicroHitches33Ms, f64::from(self.pacing.over_33ms));
        m.insert(MetricId::ClientMacroHitches100Ms, f64::from(self.pacing.over_100ms));
        m.insert(MetricId::ClientFreezes500Ms, f64::from(self.pacing.over_500ms));
        m.insert(MetricId::ClientGameThreadMs, self.gt_ms);
        m.insert(MetricId::ClientRenderThreadMs, self.rt_ms);
        m.insert(MetricId::ClientRhiThreadMs, self.rhi_ms);
        m.insert(MetricId::ClientGpuFrameMs, self.gpu_ms);
        m.insert(MetricId::ClientDrawCalls, f64::from(self.draw_calls));
        m.insert(MetricId::ClientTriangles, self.triangles as f64);
        m.insert(MetricId::ClientOcclusionQueries, f64::from(self.occlusion_queries));
        m.insert(MetricId::ClientVramUsedMb, self.vram_used_mb);
        m.insert(MetricId::ClientVramSpillMb, self.vram_spill_mb);
        m.insert(MetricId::ClientGpuUtilPct, self.gpu_util_pct);
        m.insert(MetricId::ClientGpuPowerW, self.gpu_power_w);
        if self.gpu_power_w > 0.0 {
            m.insert(MetricId::ClientFpsPerWatt, self.pacing.avg_fps / self.gpu_power_w);
        }
        m.insert(MetricId::ClientGpuTempC, self.gpu_temp_c);
        m.insert(MetricId::ClientWorkingSetMb, self.working_set_mb);
        m.insert(MetricId::ClientPsoStallCount, f64::from(self.pso_stalls));
        m.insert(MetricId::ClientPsoStallMs, self.pso_stall_ms);
        m
    }
}

/// One time-series sample inside a `BenchmarkRun`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BenchmarkSample {
    pub t_offset_s: f64,
    pub metrics: BTreeMap<MetricId, f64>,
}

/// A complete indexed benchmark run stored in `MetricsStore`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BenchmarkRun {
    pub id: String,
    pub timestamp_ms: u64,
    pub git_sha: String,
    pub variant: Variant,
    pub renderer: Renderer,
    pub gpu: Option<String>,
    pub resolution: Option<String>,
    pub quality: Option<String>,
    pub map: String,
    pub scenario: String,
    pub player_count: u32,
    pub duration_s: f64,
    pub notes: Option<String>,
    pub metrics: BTreeMap<MetricId, f64>,
    #[serde(default)]
    pub samples: Vec<BenchmarkSample>,
}

/// One point on a player-count scaling ladder (`1 -> 1,000` players).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScalingPoint {
    pub player_count: u32,
    pub variant: Variant,
    pub achieved_hz: f64,
    pub tick_mean_ms: f64,
    pub tick_p99_ms: f64,
    pub rss_mb: f64,
    pub net_kbps_per_player: f64,
    pub cpu_pct: f64,
}

/// Regression classification for a single metric comparison.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegressionStatus {
    Improved,
    Neutral,
    Regressed,
}

/// One metric row in a Stock-vs-Ours or baseline-vs-candidate comparison.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ComparisonRow {
    pub metric: MetricId,
    pub label: String,
    pub pillar: Pillar,
    pub outcome: HumanOutcome,
    pub direction: Direction,
    pub unit: Unit,
    pub stock: f64,
    pub ours: f64,
    pub delta: f64,
    pub pct_change: Option<f64>,
    pub gain_factor: Option<f64>,
    pub status: RegressionStatus,
    pub summary: String,
}

/// Full comparison report comparing a Stock run against Ours across all shared metrics.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ComparisonReport {
    pub stock_id: String,
    pub ours_id: String,
    pub scenario: String,
    pub map: String,
    pub player_count: u32,
    pub improved_count: usize,
    pub neutral_count: usize,
    pub regressed_count: usize,
    pub rows: Vec<ComparisonRow>,
}

/// Regression diff between any two benchmark runs against a configurable tolerance.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RegressionDiff {
    pub baseline_id: String,
    pub candidate_id: String,
    pub threshold_pct: f64,
    pub passed: bool,
    pub regressions: Vec<ComparisonRow>,
    pub improvements: Vec<ComparisonRow>,
    pub neutral: Vec<ComparisonRow>,
}
