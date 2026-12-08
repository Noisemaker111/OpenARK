//! Continuous <0.1% overhead live server telemetry collector emitting `telemetry-latest.json` and daily JSONL.
use ark_contracts::kv::atomic_write;
use ark_metrics::{
    ServerCombatStats, ServerProcessStats, ServerTelemetryFrame, ServerTickStats, ServerWorldStats,
    TELEMETRY_SCHEMA_VERSION, compute_distribution, utc_day_from_ms,
};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const TELEMETRY_LATEST_JSON: &str = "telemetry-latest.json";
pub const TELEMETRY_HIRES_FILE: &str = "telemetry-hires";
pub const TELEMETRY_DIR: &str = "telemetry";
pub const DEFAULT_CADENCE: Duration = Duration::from_secs(10);
pub const HIRES_CADENCE: Duration = Duration::from_secs(1);
/// Minimum interval between `/proc/self/smaps_rollup` walks on the background thread.
/// Walking page tables on a 14+ GB server costs ~300-480 ms of kernel CPU per call (3-5% of a core
/// at 10 s), while `/proc/self/status` provides O(1) VmRSS/VmSwap on every 10 s / 1 s frame.
pub const SMAPS_MIN_INTERVAL: Duration = Duration::from_secs(120);
pub const DEFAULT_TARGET_HZ: f64 = 30.0;
pub const MIN_TARGET_HZ: i32 = 1;
pub const MAX_TARGET_HZ: i32 = 240;

/// Converts `UNetDriver::NetServerMaxTickRate` (`i32` in UE4, NOT `f32`) into a validated target Hz.
/// Rejects zero, negative, or corrupted values and falls back to `DEFAULT_TARGET_HZ`.
pub fn decode_net_server_max_tick_rate(raw_i32: Option<i32>) -> f64 {
    raw_i32
        .filter(|&hz| (MIN_TARGET_HZ..=MAX_TARGET_HZ).contains(&hz))
        .map(f64::from)
        .unwrap_or(DEFAULT_TARGET_HZ)
}

/// Pre-allocated rolling tick-delta collector (zero per-tick heap allocations after warmup).
pub struct TickWindow {
    deltas_us: Vec<u32>,
    over_8_33ms: u32,
    over_16_67ms: u32,
    over_33_33ms: u32,
    hitches_50ms: u32,
    hitches_100ms: u32,
    hitches_250ms: u32,
    hitches_500ms: u32,
}

impl Default for TickWindow {
    fn default() -> Self {
        Self::with_capacity(2048)
    }
}

impl TickWindow {
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            deltas_us: Vec::with_capacity(cap),
            over_8_33ms: 0,
            over_16_67ms: 0,
            over_33_33ms: 0,
            hitches_50ms: 0,
            hitches_100ms: 0,
            hitches_250ms: 0,
            hitches_500ms: 0,
        }
    }

    #[inline]
    pub fn record_us(&mut self, dt_us: u32) {
        if self.deltas_us.len() < 16_384 {
            self.deltas_us.push(dt_us);
        }
        if dt_us > 8_333 {
            self.over_8_33ms += 1;
        }
        if dt_us > 16_667 {
            self.over_16_67ms += 1;
        }
        if dt_us > 33_333 {
            self.over_33_33ms += 1;
        }
        if dt_us > 50_000 {
            self.hitches_50ms += 1;
        }
        if dt_us > 100_000 {
            self.hitches_100ms += 1;
        }
        if dt_us > 250_000 {
            self.hitches_250ms += 1;
        }
        if dt_us > 500_000 {
            self.hitches_500ms += 1;
        }
    }

    pub fn len(&self) -> usize {
        self.deltas_us.len()
    }

    pub fn is_empty(&self) -> bool {
        self.deltas_us.is_empty()
    }

    /// Resets collected samples and hitch counters while preserving buffer capacity.
    pub fn clear(&mut self) {
        self.deltas_us.clear();
        self.over_8_33ms = 0;
        self.over_16_67ms = 0;
        self.over_33_33ms = 0;
        self.hitches_50ms = 0;
        self.hitches_100ms = 0;
        self.hitches_250ms = 0;
        self.hitches_500ms = 0;
    }

    /// Computes tick percentiles and resets the window while preserving buffer capacity.
    pub fn finish(
        &mut self,
        elapsed_s: f64,
        target_hz: f64,
        world_clock_rate: Option<f64>,
        uptime_s: f64,
    ) -> ServerTickStats {
        let n = self.deltas_us.len();
        let ms_samples: Vec<f64> = self.deltas_us.iter().map(|&u| f64::from(u) / 1000.0).collect();
        let dist = compute_distribution(&ms_samples);
        let tick_hz = if elapsed_s > 0.0 && n > 0 {
            n as f64 / elapsed_s
        } else {
            0.0
        };
        let stats = ServerTickStats {
            target_hz,
            tick_hz,
            sample_count: n as u32,
            mean_ms: dist.mean,
            p50_ms: dist.p50,
            p95_ms: dist.p95,
            p99_ms: dist.p99,
            p99_9_ms: dist.p99_9,
            max_ms: dist.max,
            over_8_33ms: self.over_8_33ms,
            over_16_67ms: self.over_16_67ms,
            over_33_33ms: self.over_33_33ms,
            hitches_50ms: self.hitches_50ms,
            hitches_100ms: self.hitches_100ms,
            hitches_250ms: self.hitches_250ms,
            hitches_500ms: self.hitches_500ms,
            world_clock_rate,
            uptime_s,
        };
        self.clear();
        stats
    }
}

/// Parsed fields from Linux `/proc/self/smaps_rollup` (in MB).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SmapsRollup {
    pub rss_mb: Option<f64>,
    pub pss_mb: Option<f64>,
    pub private_dirty_mb: Option<f64>,
    pub shared_clean_mb: Option<f64>,
    pub swap_mb: Option<f64>,
}

fn parse_kb_line(line: &str, prefix: &str) -> Option<f64> {
    let rest = line.strip_prefix(prefix)?.trim();
    let kb: f64 = rest.split_whitespace().next()?.parse().ok()?;
    kb.is_finite().then_some(kb / 1024.0)
}

/// Parses `/proc/self/smaps_rollup` cleanly without panicking on partial or empty content.
pub fn parse_smaps_rollup(raw: &str) -> SmapsRollup {
    let mut out = SmapsRollup::default();
    for line in raw.lines() {
        if let Some(v) = parse_kb_line(line, "Rss:") {
            out.rss_mb = Some(v);
        } else if let Some(v) = parse_kb_line(line, "Pss:") {
            out.pss_mb = Some(v);
        } else if let Some(v) = parse_kb_line(line, "Private_Dirty:") {
            out.private_dirty_mb = Some(v);
        } else if let Some(v) = parse_kb_line(line, "Shared_Clean:") {
            out.shared_clean_mb = Some(v);
        } else if let Some(v) = parse_kb_line(line, "Swap:") {
            out.swap_mb = Some(v);
        }
    }
    out
}

/// Parsed fields from Linux `/proc/self/stat`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcStat {
    pub minflt: u64,
    pub majflt: u64,
    pub utime_ticks: u64,
    pub stime_ticks: u64,
    pub num_threads: u32,
    pub rss_pages: u64,
}

/// Parses `/proc/self/stat`, safely handling process names containing spaces or nested parentheses.
pub fn parse_proc_stat(raw: &str) -> Option<ProcStat> {
    let rparen = raw.rfind(')')?;
    let after = raw.get(rparen + 1..)?.trim();
    // Fields after `)` start at field #3 (`state`, index 0 here).
    // Field 10=minflt (idx 7), 12=majflt (idx 9), 14=utime (idx 11),
    // 15=stime (idx 12), 20=num_threads (idx 17), 24=rss (idx 21).
    let fields: Vec<&str> = after.split_whitespace().collect();
    if fields.len() < 22 {
        return None;
    }
    Some(ProcStat {
        minflt: fields[7].parse().ok()?,
        majflt: fields[9].parse().ok()?,
        utime_ticks: fields[11].parse().ok()?,
        stime_ticks: fields[12].parse().ok()?,
        num_threads: fields[17].parse::<i64>().ok()?.max(0) as u32,
        rss_pages: fields[21].parse::<i64>().ok()?.max(0) as u64,
    })
}

/// Parsed fields from Linux `/proc/self/status`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ProcStatus {
    pub threads: Option<u32>,
    pub vm_rss_mb: Option<f64>,
    pub vm_swap_mb: Option<f64>,
    pub voluntary_ctxt_switches: Option<u64>,
    pub nonvoluntary_ctxt_switches: Option<u64>,
}

/// Parses `/proc/self/status` for thread count, fallback RSS/Swap, and context switches.
pub fn parse_proc_status(raw: &str) -> ProcStatus {
    let mut out = ProcStatus::default();
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("Threads:") {
            out.threads = rest.trim().parse().ok();
        } else if let Some(v) = parse_kb_line(line, "VmRSS:") {
            out.vm_rss_mb = Some(v);
        } else if let Some(v) = parse_kb_line(line, "VmSwap:") {
            out.vm_swap_mb = Some(v);
        } else if let Some(rest) = line.strip_prefix("voluntary_ctxt_switches:") {
            out.voluntary_ctxt_switches = rest.trim().parse().ok();
        } else if let Some(rest) = line.strip_prefix("nonvoluntary_ctxt_switches:") {
            out.nonvoluntary_ctxt_switches = rest.trim().parse().ok();
        }
    }
    out
}

/// Parsed byte counters from Linux `/proc/self/io`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcIo {
    pub read_bytes: u64,
    pub write_bytes: u64,
}

/// Parses `/proc/self/io` for storage read/write byte counters.
pub fn parse_proc_io(raw: &str) -> ProcIo {
    let mut out = ProcIo::default();
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("read_bytes:")
            && let Ok(v) = rest.trim().parse()
        {
            out.read_bytes = v;
        } else if let Some(rest) = line.strip_prefix("write_bytes:")
            && let Ok(v) = rest.trim().parse()
        {
            out.write_bytes = v;
        }
    }
    out
}

/// Optional host-level zswap telemetry from `/sys/kernel/debug/zswap` (when readable).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ZswapStats {
    pub stored_mb: f64,
    pub pool_mb: f64,
    pub ratio: Option<f64>,
}

/// Reads zswap counters from `dir` (`stored_pages`, `pool_total_size`); returns `None` if unavailable.
pub fn read_zswap_from_dir(dir: &Path, page_size: u64) -> Option<ZswapStats> {
    let stored_pages: u64 = fs::read_to_string(dir.join("stored_pages")).ok()?.trim().parse().ok()?;
    let pool_bytes: u64 = fs::read_to_string(dir.join("pool_total_size")).ok()?.trim().parse().ok()?;
    let stored_bytes = stored_pages.saturating_mul(page_size.max(4096));
    let stored_mb = stored_bytes as f64 / (1024.0 * 1024.0);
    let pool_mb = pool_bytes as f64 / (1024.0 * 1024.0);
    let ratio = (pool_bytes > 0).then_some(stored_bytes as f64 / pool_bytes as f64);
    Some(ZswapStats {
        stored_mb,
        pool_mb,
        ratio,
    })
}

/// Parsed fields from `<state_dir>/background-save.json`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BackgroundSaveInfo {
    pub file: Option<String>,
    pub bytes: Option<u64>,
    pub game_thread_ms: Option<f64>,
    pub written_after_ms: Option<f64>,
    pub ok: Option<bool>,
}

/// Parses `background-save.json` emitted by `arkfix::save`.
pub fn parse_background_save(raw: &str) -> Option<BackgroundSaveInfo> {
    let v: serde_json::Value = serde_json::from_str(raw).ok()?;
    let obj = v.as_object()?;
    Some(BackgroundSaveInfo {
        file: obj.get("file").and_then(|x| x.as_str()).map(str::to_string),
        bytes: obj.get("bytes").and_then(|x| x.as_u64()),
        game_thread_ms: obj.get("game_thread_ms").and_then(|x| x.as_f64()),
        written_after_ms: obj.get("written_after_ms").and_then(|x| x.as_f64()),
        ok: obj.get("ok").and_then(|x| x.as_bool()),
    })
}

/// Tracks cumulative Linux `/proc` counters across windows to compute per-second rates & CPU%.
#[derive(Clone, Copy, Debug, Default)]
pub struct ProcDeltaTracker {
    prev_stat: Option<ProcStat>,
    prev_vol_ctx: Option<u64>,
    prev_invol_ctx: Option<u64>,
    prev_io: Option<ProcIo>,
}

/// Snapshot of raw Linux proc/sys inputs passed into `ProcDeltaTracker::build_stats`.
#[derive(Clone, Debug, Default)]
pub struct ProcSample {
    pub pid: u32,
    pub stat: Option<ProcStat>,
    pub smaps: SmapsRollup,
    pub status: ProcStatus,
    pub io: Option<ProcIo>,
    pub zswap: Option<ZswapStats>,
    pub save: Option<BackgroundSaveInfo>,
    pub save_file_bytes: Option<u64>,
    pub clk_tck: f64,
    pub page_size: u64,
}

impl ProcDeltaTracker {
    /// Produces a complete `ServerProcessStats` from current proc/sys readings and elapsed seconds.
    pub fn build_stats(&mut self, sample: &ProcSample, elapsed_s: f64) -> ServerProcessStats {
        let dt = elapsed_s.max(1e-6);
        let clk = if sample.clk_tck > 0.0 { sample.clk_tck } else { 100.0 };
        let page_size = sample.page_size.max(4096);

        let (mut minflt_s, mut majflt_s, mut cpu_user_pct, mut cpu_sys_pct) = (0.0, 0.0, 0.0, 0.0);
        if let Some(cur) = sample.stat {
            if let Some(prev) = self.prev_stat {
                minflt_s = cur.minflt.saturating_sub(prev.minflt) as f64 / dt;
                majflt_s = cur.majflt.saturating_sub(prev.majflt) as f64 / dt;
                let du = cur.utime_ticks.saturating_sub(prev.utime_ticks) as f64 / clk;
                let ds = cur.stime_ticks.saturating_sub(prev.stime_ticks) as f64 / clk;
                cpu_user_pct = (du / dt) * 100.0;
                cpu_sys_pct = (ds / dt) * 100.0;
            }
            self.prev_stat = Some(cur);
        }

        let vol_ctx_s = match (sample.status.voluntary_ctxt_switches, self.prev_vol_ctx) {
            (Some(cur), Some(prev)) => cur.saturating_sub(prev) as f64 / dt,
            _ => 0.0,
        };
        if sample.status.voluntary_ctxt_switches.is_some() {
            self.prev_vol_ctx = sample.status.voluntary_ctxt_switches;
        }

        let invol_ctx_s = match (sample.status.nonvoluntary_ctxt_switches, self.prev_invol_ctx) {
            (Some(cur), Some(prev)) => cur.saturating_sub(prev) as f64 / dt,
            _ => 0.0,
        };
        if sample.status.nonvoluntary_ctxt_switches.is_some() {
            self.prev_invol_ctx = sample.status.nonvoluntary_ctxt_switches;
        }

        let (mut disk_read_bps, mut disk_write_bps) = (0.0, 0.0);
        if let Some(cur) = sample.io {
            if let Some(prev) = self.prev_io {
                disk_read_bps = cur.read_bytes.saturating_sub(prev.read_bytes) as f64 / dt;
                disk_write_bps = cur.write_bytes.saturating_sub(prev.write_bytes) as f64 / dt;
            }
            self.prev_io = Some(cur);
        }

        let stat_rss_mb = sample
            .stat
            .map(|s| (s.rss_pages.saturating_mul(page_size)) as f64 / (1024.0 * 1024.0));
        let rss_mb = sample
            .smaps
            .rss_mb
            .or(sample.status.vm_rss_mb)
            .or(stat_rss_mb)
            .unwrap_or(0.0);
        let swap_mb = sample.smaps.swap_mb.or(sample.status.vm_swap_mb).unwrap_or(0.0);
        let threads = sample
            .status
            .threads
            .or_else(|| sample.stat.map(|s| s.num_threads))
            .unwrap_or(0);

        let save_bytes = sample
            .save_file_bytes
            .or_else(|| sample.save.as_ref().and_then(|s| s.bytes));
        let save_size_mb = save_bytes.map(|b| b as f64 / (1024.0 * 1024.0));

        ServerProcessStats {
            pid: sample.pid,
            rss_mb,
            pss_mb: sample.smaps.pss_mb,
            private_dirty_mb: sample.smaps.private_dirty_mb,
            shared_clean_mb: sample.smaps.shared_clean_mb,
            swap_mb,
            zswap_stored_mb: sample.zswap.map(|z| z.stored_mb),
            zswap_pool_mb: sample.zswap.map(|z| z.pool_mb),
            zswap_ratio: sample.zswap.and_then(|z| z.ratio),
            major_faults_per_sec: majflt_s,
            minor_faults_per_sec: minflt_s,
            voluntary_ctx_switches_per_sec: vol_ctx_s,
            involuntary_ctx_switches_per_sec: invol_ctx_s,
            threads,
            cpu_user_pct,
            cpu_sys_pct,
            cpu_total_pct: cpu_user_pct + cpu_sys_pct,
            disk_read_bps,
            disk_write_bps,
            save_size_mb,
            last_autosave_freeze_ms: sample.save.as_ref().and_then(|s| s.game_thread_ms),
            last_autosave_wall_ms: sample.save.as_ref().and_then(|s| s.written_after_ms),
            last_autosave_ok: sample.save.as_ref().and_then(|s| s.ok),
        }
    }
}

/// Atomically writes `<state_dir>/telemetry-latest.json` and appends `<state_dir>/telemetry/<UTC-day>.jsonl`.
pub fn write_frame(state_dir: &Path, frame: &ServerTelemetryFrame) -> Result<(), String> {
    let mut line = serde_json::to_string(frame).map_err(|e| format!("serialize telemetry: {e}"))?;
    line.push('\n');
    atomic_write(&state_dir.join(TELEMETRY_LATEST_JSON), &line)?;

    let hist_dir = state_dir.join(TELEMETRY_DIR);
    fs::create_dir_all(&hist_dir).map_err(|e| format!("mkdir {}: {e}", hist_dir.display()))?;
    let day_path = hist_dir.join(format!("{}.jsonl", utc_day_from_ms(frame.timestamp_ms)));
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&day_path)
        .map_err(|e| format!("open {}: {e}", day_path.display()))?;
    f.write_all(line.as_bytes())
        .map_err(|e| format!("append {}: {e}", day_path.display()))
}

/// Throttles `/proc/self/smaps_rollup` page-table walks on the background thread so 1 s hires
/// mode reuses `pss_mb`/`private_dirty_mb`/`shared_clean_mb` while reading O(1) `VmRSS`/`VmSwap`.
#[derive(Clone, Copy, Debug, Default)]
pub struct SmapsCache {
    last_read: Option<Instant>,
    cached: SmapsRollup,
}

impl SmapsCache {
    pub fn sample_or_cached<F>(&mut self, now: Instant, read_smaps: F) -> SmapsRollup
    where
        F: FnOnce() -> SmapsRollup,
    {
        let due = self
            .last_read
            .is_none_or(|t| now.saturating_duration_since(t) >= SMAPS_MIN_INTERVAL);
        if due {
            let fresh = read_smaps();
            self.last_read = Some(now);
            self.cached = fresh;
            fresh
        } else {
            SmapsRollup {
                rss_mb: None,
                swap_mb: None,
                ..self.cached
            }
        }
    }
}

/// Game-thread counter snapshot handed off to the background telemetry worker.
/// Contains only in-memory counters and raw tick deltas (zero `/proc`, `/sys`, or disk I/O).
pub struct TelemetrySnapshot {
    pub timestamp_ms: u64,
    pub elapsed_s: f64,
    pub cadence_s: f64,
    pub hires: bool,
    pub target_hz: f64,
    pub world_clock_rate: Option<f64>,
    pub uptime_s: f64,
    pub ticks: TickWindow,
    pub world: ServerWorldStats,
    pub combat: ServerCombatStats,
    pub telemetry_us_per_min: f64,
    pub telemetry_overhead_pct: f64,
}

struct Mailbox {
    pending: Option<TelemetrySnapshot>,
    recycled_ticks: Option<TickWindow>,
    stop: bool,
}

struct Shared {
    mailbox: Mutex<Mailbox>,
    cv: Condvar,
}

/// Dedicated background OS thread owning all `/proc/self/*`, `/sys/kernel/debug/zswap`, `.ark`
/// `stat()`, tick percentile sorting, JSON serialization, and disk writes so the game thread
/// never blocks on kernel page-table walks (`smaps_rollup`) or filesystem I/O.
pub struct TelemetryWorker {
    shared: Arc<Shared>,
    handle: Option<JoinHandle<()>>,
}

impl TelemetryWorker {
    pub fn spawn<F>(state_dir: PathBuf, map: String, mut sample_proc: F) -> std::io::Result<Self>
    where
        F: FnMut(&Path) -> ProcSample + Send + 'static,
    {
        let shared = Arc::new(Shared {
            mailbox: Mutex::new(Mailbox {
                pending: None,
                recycled_ticks: Some(TickWindow::default()),
                stop: false,
            }),
            cv: Condvar::new(),
        });
        let bg = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("livemods-telemetry".into())
            .spawn(move || {
                let mut proc_delta = ProcDeltaTracker::default();
                loop {
                    let snap = {
                        let mut guard = match bg.mailbox.lock() {
                            Ok(g) => g,
                            Err(e) => e.into_inner(),
                        };
                        while guard.pending.is_none() && !guard.stop {
                            guard = match bg.cv.wait(guard) {
                                Ok(g) => g,
                                Err(e) => e.into_inner(),
                            };
                        }
                        match guard.pending.take() {
                            Some(s) => s,
                            None => break,
                        }
                    };

                    let mut ticks = snap.ticks;
                    let tick_stats = ticks.finish(
                        snap.elapsed_s,
                        snap.target_hz,
                        snap.world_clock_rate,
                        snap.uptime_s,
                    );
                    if let Ok(mut guard) = bg.mailbox.lock()
                        && guard.recycled_ticks.is_none()
                    {
                        guard.recycled_ticks = Some(ticks);
                    }

                    let sample = sample_proc(&state_dir);
                    let process_stats = proc_delta.build_stats(&sample, snap.elapsed_s);
                    let frame = ServerTelemetryFrame {
                        schema_version: TELEMETRY_SCHEMA_VERSION,
                        timestamp_ms: snap.timestamp_ms,
                        map: map.clone(),
                        hires: snap.hires,
                        cadence_s: snap.cadence_s,
                        tick: tick_stats,
                        world: snap.world,
                        combat: snap.combat,
                        process: process_stats,
                        telemetry_us_per_min: snap.telemetry_us_per_min,
                        telemetry_overhead_pct: snap.telemetry_overhead_pct,
                    };
                    if let Err(e) = write_frame(&state_dir, &frame) {
                        eprintln!("livemods: telemetry write failed: {e}");
                    }
                }
            })?;
        Ok(Self {
            shared,
            handle: Some(handle),
        })
    }

    /// Non-blocking handoff from the game thread via `try_lock`. Never waits on the worker;
    /// returns `Ok(recycled_tick_window)` on success or `Err(snap)` if the mailbox is busy/stopped.
    pub fn try_submit(&self, snap: TelemetrySnapshot) -> Result<Option<TickWindow>, TelemetrySnapshot> {
        let Ok(mut guard) = self.shared.mailbox.try_lock() else {
            return Err(snap);
        };
        if guard.stop {
            return Err(snap);
        }
        let mut recycled = guard.recycled_ticks.take();
        if let Some(mut old) = guard.pending.replace(snap)
            && recycled.is_none()
        {
            old.ticks.clear();
            recycled = Some(old.ticks);
        }
        drop(guard);
        self.shared.cv.notify_one();
        Ok(recycled)
    }

    /// Signals the background worker to stop without blocking on `join`.
    /// When `drain` is true, any queued snapshot is flushed before exit; when false (hot-swap
    /// deactivate), queued snapshots are discarded immediately.
    pub fn request_shutdown(&self, drain: bool) {
        {
            let mut guard = match self.shared.mailbox.lock() {
                Ok(g) => g,
                Err(e) => e.into_inner(),
            };
            if !drain {
                guard.pending = None;
            }
            guard.stop = true;
        }
        self.shared.cv.notify_all();
    }

    /// Signals the background worker to stop and joins its OS thread.
    /// When `drain` is true, any queued snapshot is flushed before exit; when false (hot-swap
    /// deactivate), queued snapshots are discarded so shutdown returns immediately.
    pub fn shutdown(&mut self, drain: bool) {
        self.request_shutdown(drain);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for TelemetryWorker {
    fn drop(&mut self) {
        self.shutdown(false);
    }
}

#[cfg(target_os = "linux")]
pub use live::{deactivate, on_tick, tick};

#[cfg(target_os = "linux")]
mod live {
    use super::*;
    use crate::{census, hitreg, map_beds, netrate, weapons};
    use ark_contracts::kv::now_unix_ms;
    use ark_contracts::paths::{BACKGROUND_SAVE_JSON, map_name};
    use ark_server_abi::offsets::{GUOBJECT_NUM, LEVEL_ACTORS, WORLD_TIME_SECONDS};
    use ark_server_abi::reflect;
    use ark_server_abi::ue::read_tarray;
    use ark_server_abi::watch::Changed;
    use ark_server_abi::world::{active_mod_ids, game_world, world_levels};
    use std::cell::RefCell;

    const ZSWAP_DEBUG_DIR: &str = "/sys/kernel/debug/zswap";

    struct State {
        boot: Instant,
        window_start: Instant,
        last_tick: Option<Instant>,
        ticks: TickWindow,
        prev_world_time: Option<f64>,
        hires: bool,
        hires_checked: bool,
        cost_ns: u64,
        clk_tck: f64,
        page_size: u64,
        worker: Option<TelemetryWorker>,
        worker_failed: bool,
    }

    impl State {
        fn new(now: Instant) -> Self {
            let clk_tck = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
            let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
            Self {
                boot: now,
                window_start: now,
                last_tick: None,
                ticks: TickWindow::default(),
                prev_world_time: None,
                hires: false,
                hires_checked: false,
                cost_ns: 0,
                clk_tck: if clk_tck > 0 { clk_tck as f64 } else { 100.0 },
                page_size: if page_size > 0 { page_size as u64 } else { 4096 },
                worker: None,
                worker_failed: false,
            }
        }
    }

    thread_local! {
        static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    }

    /// Cleanly signals and joins the background telemetry worker before `liblivemods.so` hot-swap.
    pub fn deactivate() {
        STATE.with(|cell| {
            if let Ok(mut guard) = cell.try_borrow_mut()
                && let Some(mut st) = guard.take()
                && let Some(mut worker) = st.worker.take()
            {
                worker.shutdown(false);
            }
        });
    }

    /// Hot-path per-tick recorder (reuses `now` already captured in `livemods_tick_v2`; zero syscalls, zero allocs).
    #[inline]
    pub fn on_tick(now: Instant) {
        STATE.with(|cell| {
            let Ok(mut guard) = cell.try_borrow_mut() else { return };
            let st = guard.get_or_insert_with(|| State::new(now));
            if let Some(prev) = st.last_tick {
                let dt_us = now.duration_since(prev).as_micros().min(u32::MAX as u128) as u32;
                st.ticks.record_us(dt_us);
            }
            st.last_tick = Some(now);
        });
    }

    fn read_uobject_count() -> Option<u32> {
        let n = unsafe { *(GUOBJECT_NUM as *const i32) };
        (n > 0).then_some(n as u32)
    }

    /// O(levels) sum of `ULevel::Actors.Num()` (typically ~10-30 pointer reads; never walks actors).
    fn count_level_actors(world: usize) -> Option<u32> {
        let (levels, lnum) = world_levels(world)?;
        let mut total = 0u32;
        for li in 0..lnum {
            let level = unsafe { *levels.add(li) };
            if level < 0x10000 {
                continue;
            }
            let (_, anum) = unsafe { read_tarray(level + LEVEL_ACTORS) };
            total = total.saturating_add(anum as u32);
        }
        Some(total)
    }

    fn read_target_hz(world: usize) -> f64 {
        let Some(driver) = (world >= 0x10000)
            .then(|| reflect::get::<usize>(world, "NetDriver"))
            .flatten()
            .filter(|&d| d >= 0x10000)
        else {
            return DEFAULT_TARGET_HZ;
        };
        // UNetDriver::NetServerMaxTickRate (+0x48) is an I32 in UE4, not F32.
        decode_net_server_max_tick_rate(reflect::get::<i32>(driver, "NetServerMaxTickRate"))
    }

    /// Runs exclusively on the background telemetry OS thread (never on the game thread).
    fn sample_proc(dir: &Path, clk_tck: f64, page_size: u64, smaps_cache: &mut SmapsCache) -> ProcSample {
        let stat = fs::read_to_string("/proc/self/stat")
            .ok()
            .and_then(|s| parse_proc_stat(&s));
        let smaps = smaps_cache.sample_or_cached(Instant::now(), || {
            fs::read_to_string("/proc/self/smaps_rollup")
                .ok()
                .map(|s| parse_smaps_rollup(&s))
                .unwrap_or_default()
        });
        let status = fs::read_to_string("/proc/self/status")
            .ok()
            .map(|s| parse_proc_status(&s))
            .unwrap_or_default();
        let io = fs::read_to_string("/proc/self/io").ok().map(|s| parse_proc_io(&s));
        let zswap = read_zswap_from_dir(Path::new(ZSWAP_DEBUG_DIR), page_size);
        let save = fs::read_to_string(dir.join(BACKGROUND_SAVE_JSON))
            .ok()
            .and_then(|s| parse_background_save(&s));
        let save_file_bytes = save
            .as_ref()
            .and_then(|s| s.file.as_deref())
            .and_then(|p| fs::metadata(p).ok())
            .map(|m| m.len());

        ProcSample {
            pid: std::process::id(),
            stat,
            smaps,
            status,
            io,
            zswap,
            save,
            save_file_bytes,
            clk_tck,
            page_size,
        }
    }

    /// Called on the 100 ms `livemods` pass; snapshots in-memory counters once every 10 s
    /// (or 1 s when `<state_dir>/telemetry-hires` exists) and hands off to the background thread.
    pub fn tick(
        dir: &Path,
        gm: usize,
        online_players: u32,
        capable_players: u32,
        now: Instant,
        ch: &Changed,
    ) {
        let t0 = Instant::now();
        STATE.with(|cell| {
            let Ok(mut guard) = cell.try_borrow_mut() else { return };
            let st = guard.get_or_insert_with(|| State::new(now));

            if st.worker.is_none() && !st.worker_failed {
                let clk_tck = st.clk_tck;
                let page_size = st.page_size;
                let mut smaps_cache = SmapsCache::default();
                match TelemetryWorker::spawn(dir.to_path_buf(), map_name(Some(dir)), move |d| {
                    sample_proc(d, clk_tck, page_size, &mut smaps_cache)
                }) {
                    Ok(w) => st.worker = Some(w),
                    Err(e) => {
                        st.worker_failed = true;
                        eprintln!("livemods: telemetry worker spawn failed: {e}");
                    }
                }
            }

            if !st.hires_checked || ch.has(TELEMETRY_HIRES_FILE) {
                st.hires_checked = true;
                st.hires = dir.join(TELEMETRY_HIRES_FILE).exists();
            }

            let cadence = if st.hires { HIRES_CADENCE } else { DEFAULT_CADENCE };
            let elapsed = now.duration_since(st.window_start);
            if elapsed < cadence {
                st.cost_ns += t0.elapsed().as_nanos() as u64;
                return;
            }
            let elapsed_s = elapsed.as_secs_f64();
            st.window_start = now;

            let world = game_world();
            let world_time = (world >= 0x10000)
                .then(|| unsafe { *((world + WORLD_TIME_SECONDS) as *const f64) })
                .filter(|t| t.is_finite() && *t > 0.0);
            let world_clock_rate = match (world_time, st.prev_world_time) {
                (Some(cur), Some(prev)) if cur >= prev && elapsed_s > 0.0 => Some((cur - prev) / elapsed_s),
                _ => None,
            };
            st.prev_world_time = world_time;

            let target_hz = read_target_hz(world);
            let uptime_s = now.duration_since(st.boot).as_secs_f64();

            let census_snap = census::telemetry_snapshot();
            let total_actors = count_level_actors(world).or(census_snap.total_actors);
            let world_stats = ServerWorldStats {
                online_players,
                capable_players,
                wild_dinos: census_snap.wild_dinos,
                tamed_dinos: census_snap.tamed_dinos,
                total_actors,
                uobject_count: read_uobject_count(),
                open_beds: map_beds::bed_count(gm),
                active_mods: active_mod_ids().len() as u32,
            };

            let hr = hitreg::telemetry_snapshot();
            let wp = weapons::telemetry_snapshot();
            let nr = netrate::telemetry_snapshot();
            let combat_stats = ServerCombatStats {
                shots_judged: hr.shots_judged,
                client_assisted_hits: hr.client_assisted_hits,
                server_counted_hits: hr.server_counted_hits,
                redirected_hits: hr.redirected_hits,
                instant_settles: hr.instant_settles,
                multi_arrow_waits: hr.multi_arrow_waits,
                broken_arrow_fallbacks: hr.broken_arrow_fallbacks,
                rejected_hits: hr.rejected_hits,
                reload_lock_resyncs: wp.corrections,
                weapon_fire_dropped: wp.fire_dropped,
                weapon_reload_dropped: wp.reload_dropped,
                netrate_synced_targets: nr.synced_targets,
                netrate_animated_targets: nr.animated_targets,
                netrate_tick_ms: nr.last_tick_ms,
            };

            let emit_ns = t0.elapsed().as_nanos() as u64;
            let total_window_ns = st.cost_ns.saturating_add(emit_ns);
            st.cost_ns = 0;

            let telemetry_us_per_min = if elapsed_s > 0.0 {
                (total_window_ns as f64 / 1000.0) * (60.0 / elapsed_s)
            } else {
                0.0
            };
            let telemetry_overhead_pct = if elapsed_s > 0.0 {
                (total_window_ns as f64 / (elapsed_s * 1e9)) * 100.0
            } else {
                0.0
            };

            let ticks = std::mem::replace(&mut st.ticks, TickWindow::with_capacity(0));
            let snap = TelemetrySnapshot {
                timestamp_ms: now_unix_ms(),
                elapsed_s,
                cadence_s: cadence.as_secs_f64(),
                hires: st.hires,
                target_hz,
                world_clock_rate,
                uptime_s,
                ticks,
                world: world_stats,
                combat: combat_stats,
                telemetry_us_per_min,
                telemetry_overhead_pct,
            };

            if let Some(ref worker) = st.worker {
                st.ticks = worker.try_submit(snap).ok().flatten().unwrap_or_default();
            } else {
                st.ticks = TickWindow::default();
            }
            // Fold non-blocking try_submit cost into the next window's self-accounting.
            st.cost_ns += t0.elapsed().as_nanos().saturating_sub(emit_ns as u128) as u64;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp_dir(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("livemods_telemetry_{tag}_{}_{nanos}", std::process::id()));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn parses_smaps_rollup_cleanly_and_handles_missing_fields() {
        let raw = "\
555555554000-7ffffffff000 ---p 00000000 00:00 0 [rollup]
Rss:            10485760 kB
Pss:            10223616 kB
Pss_Anon:        9961472 kB
Shared_Clean:     262144 kB
Private_Dirty:   9961472 kB
Swap:             524288 kB
";
        let s = parse_smaps_rollup(raw);
        assert!((s.rss_mb.unwrap() - 10240.0).abs() < 1e-6);
        assert!((s.pss_mb.unwrap() - 9984.0).abs() < 1e-6);
        assert!((s.shared_clean_mb.unwrap() - 256.0).abs() < 1e-6);
        assert!((s.private_dirty_mb.unwrap() - 9728.0).abs() < 1e-6);
        assert!((s.swap_mb.unwrap() - 512.0).abs() < 1e-6);

        // Partial / garbage input never panics.
        let empty = parse_smaps_rollup("not valid smaps\nRss: nope\n");
        assert_eq!(empty, SmapsRollup::default());
    }

    #[test]
    fn parses_proc_stat_even_with_spaces_and_parens_in_comm() {
        // Real Linux /proc/self/stat layout: pid (comm) state ppid pgrp session tty tpgid flags minflt cminflt majflt cmajflt utime stime cutime cstime priority nice num_threads itrealvalue starttime vsize rss ...
        let raw = "4242 (ShooterGame (Server)) S 1 4242 4242 0 -1 4194304 123456 0 78 0 9000 1500 0 0 20 0 28 0 5555 21474836480 2621440 18446744073709551615\n";
        let st = parse_proc_stat(raw).expect("parse stat");
        assert_eq!(st.minflt, 123_456);
        assert_eq!(st.majflt, 78);
        assert_eq!(st.utime_ticks, 9_000);
        assert_eq!(st.stime_ticks, 1_500);
        assert_eq!(st.num_threads, 28);
        assert_eq!(st.rss_pages, 2_621_440);

        assert!(parse_proc_stat("").is_none());
        assert!(parse_proc_stat("4242 (truncated) S 1 2 3").is_none());
    }

    #[test]
    fn parses_proc_status_io_and_background_save() {
        let status_raw = "\
Name:\tShooterGameServ
Threads:\t32
VmRSS:\t 8388608 kB
VmSwap:\t  131072 kB
voluntary_ctxt_switches:\t50000
nonvoluntary_ctxt_switches:\t1200
";
        let st = parse_proc_status(status_raw);
        assert_eq!(st.threads, Some(32));
        assert!((st.vm_rss_mb.unwrap() - 8192.0).abs() < 1e-6);
        assert!((st.vm_swap_mb.unwrap() - 128.0).abs() < 1e-6);
        assert_eq!(st.voluntary_ctxt_switches, Some(50_000));
        assert_eq!(st.nonvoluntary_ctxt_switches, Some(1_200));

        let io_raw = "rchar: 999\nwchar: 888\nread_bytes: 10485760\nwrite_bytes: 20971520\n";
        let io = parse_proc_io(io_raw);
        assert_eq!(io.read_bytes, 10_485_760);
        assert_eq!(io.write_bytes, 20_971_520);

        let save_raw = "{\"at\":1796601600,\"ok\":true,\"result\":\"ok\",\"file\":\"/srv/ark/maps/TheIsland/TheIsland.ark\",\"bytes\":104857600,\"game_thread_ms\":11.25,\"written_after_ms\":4320}\n";
        let save = parse_background_save(save_raw).expect("parse background-save");
        assert_eq!(save.ok, Some(true));
        assert_eq!(save.bytes, Some(104_857_600));
        assert!((save.game_thread_ms.unwrap() - 11.25).abs() < 1e-6);
        assert!((save.written_after_ms.unwrap() - 4320.0).abs() < 1e-6);
    }

    #[test]
    fn proc_delta_tracker_computes_exact_rates_and_never_underflows() {
        let mut tracker = ProcDeltaTracker::default();
        let s1 = ProcSample {
            pid: 100,
            stat: Some(ProcStat {
                minflt: 1000,
                majflt: 10,
                utime_ticks: 500,
                stime_ticks: 100,
                num_threads: 16,
                rss_pages: 1024,
            }),
            smaps: SmapsRollup {
                rss_mb: Some(9000.0),
                pss_mb: Some(8800.0),
                private_dirty_mb: Some(8600.0),
                shared_clean_mb: Some(200.0),
                swap_mb: Some(128.0),
            },
            status: ProcStatus {
                threads: Some(16),
                vm_rss_mb: Some(9000.0),
                vm_swap_mb: Some(128.0),
                voluntary_ctxt_switches: Some(10_000),
                nonvoluntary_ctxt_switches: Some(500),
            },
            io: Some(ProcIo {
                read_bytes: 1_000_000,
                write_bytes: 2_000_000,
            }),
            zswap: None,
            save: None,
            save_file_bytes: Some(50 * 1024 * 1024),
            clk_tck: 100.0,
            page_size: 4096,
        };
        let first = tracker.build_stats(&s1, 10.0);
        assert_eq!(first.cpu_total_pct, 0.0);
        assert!((first.save_size_mb.unwrap() - 50.0).abs() < 1e-6);

        let s2 = ProcSample {
            stat: Some(ProcStat {
                minflt: 1500,
                majflt: 30,
                utime_ticks: 1100, // +600 ticks / 100 Hz = 6 s over 10 s = 60% user CPU
                stime_ticks: 200,  // +100 ticks / 100 Hz = 1 s over 10 s = 10% sys CPU
                num_threads: 18,
                rss_pages: 1024,
            }),
            status: ProcStatus {
                threads: Some(18),
                voluntary_ctxt_switches: Some(12_000),
                nonvoluntary_ctxt_switches: Some(750),
                ..s1.status
            },
            io: Some(ProcIo {
                read_bytes: 2_000_000,
                write_bytes: 7_000_000,
            }),
            ..s1.clone()
        };
        let second = tracker.build_stats(&s2, 10.0);
        assert!((second.minor_faults_per_sec - 50.0).abs() < 1e-6);
        assert!((second.major_faults_per_sec - 2.0).abs() < 1e-6);
        assert!((second.cpu_user_pct - 60.0).abs() < 1e-6);
        assert!((second.cpu_sys_pct - 10.0).abs() < 1e-6);
        assert!((second.cpu_total_pct - 70.0).abs() < 1e-6);
        assert!((second.voluntary_ctx_switches_per_sec - 200.0).abs() < 1e-6);
        assert!((second.involuntary_ctx_switches_per_sec - 25.0).abs() < 1e-6);
        assert!((second.disk_read_bps - 100_000.0).abs() < 1e-6);
        assert!((second.disk_write_bps - 500_000.0).abs() < 1e-6);

        // Missing proc/sys files never panic and degrade to zeros/None cleanly.
        let empty = tracker.build_stats(&ProcSample::default(), 10.0);
        assert_eq!(empty.rss_mb, 0.0);
        assert_eq!(empty.zswap_stored_mb, None);
    }

    #[test]
    fn tick_window_computes_percentiles_hitch_buckets_and_resets() {
        let mut win = TickWindow::with_capacity(128);
        for _ in 0..95 {
            win.record_us(8_000); // 8.0 ms
        }
        win.record_us(10_000);  // >8.33
        win.record_us(20_000);  // >8.33, >16.67
        win.record_us(60_000);  // >8.33, >16.67, >33.33, >50
        win.record_us(150_000); // + >100
        win.record_us(600_000); // + >250, >500

        let stats = win.finish(10.0, 120.0, Some(0.998), 42.0);
        assert_eq!(stats.sample_count, 100);
        assert!((stats.tick_hz - 10.0).abs() < 1e-6);
        assert!((stats.p50_ms - 8.0).abs() < 1e-6);
        assert!((stats.max_ms - 600.0).abs() < 1e-6);
        assert_eq!(stats.over_8_33ms, 5);
        assert_eq!(stats.over_16_67ms, 4);
        assert_eq!(stats.over_33_33ms, 3);
        assert_eq!(stats.hitches_50ms, 3);
        assert_eq!(stats.hitches_100ms, 2);
        assert_eq!(stats.hitches_250ms, 1);
        assert_eq!(stats.hitches_500ms, 1);
        assert_eq!(stats.world_clock_rate, Some(0.998));
        assert!(win.is_empty());
    }

    #[test]
    fn missing_zswap_dir_returns_none_and_present_dir_parses_ratio() {
        let missing = Path::new("/nonexistent-zswap-test-path-xyz");
        assert_eq!(read_zswap_from_dir(missing, 4096), None);

        let dir = tmp_dir("zswap");
        fs::write(dir.join("stored_pages"), "4096\n").unwrap(); // 16 MB @ 4KB
        fs::write(dir.join("pool_total_size"), "4194304\n").unwrap(); // 4 MB
        let z = read_zswap_from_dir(&dir, 4096).expect("parse zswap");
        assert!((z.stored_mb - 16.0).abs() < 1e-6);
        assert!((z.pool_mb - 4.0).abs() < 1e-6);
        assert!((z.ratio.unwrap() - 4.0).abs() < 1e-6);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_latest_and_daily_jsonl_roundtrip_into_ark_metrics() {
        let dir = tmp_dir("write");
        let frame = ServerTelemetryFrame {
            schema_version: TELEMETRY_SCHEMA_VERSION,
            timestamp_ms: 1_796_601_600_000, // 2026-12-07
            map: "TheIsland".into(),
            hires: true,
            cadence_s: 1.0,
            tick: ServerTickStats {
                target_hz: 120.0,
                tick_hz: 120.0,
                sample_count: 120,
                mean_ms: 2.1,
                p50_ms: 2.0,
                p95_ms: 3.1,
                p99_ms: 4.2,
                p99_9_ms: 5.5,
                max_ms: 6.0,
                world_clock_rate: Some(1.0),
                uptime_s: 120.0,
                ..ServerTickStats::default()
            },
            world: ServerWorldStats {
                online_players: 4,
                capable_players: 4,
                wild_dinos: Some(18_500),
                tamed_dinos: Some(60),
                total_actors: Some(42_000),
                uobject_count: Some(310_000),
                open_beds: Some(15),
                active_mods: 2,
            },
            combat: ServerCombatStats::default(),
            process: ServerProcessStats::default(),
            telemetry_us_per_min: 850.0,
            telemetry_overhead_pct: 0.0014,
        };

        write_frame(&dir, &frame).expect("write first frame");
        write_frame(&dir, &frame).expect("write second frame");

        let latest_raw = fs::read_to_string(dir.join(TELEMETRY_LATEST_JSON)).expect("read latest");
        let decoded: ServerTelemetryFrame = serde_json::from_str(&latest_raw).expect("decode latest");
        assert_eq!(decoded, frame);

        let hist_raw = fs::read_to_string(dir.join(TELEMETRY_DIR).join("2026-12-07.jsonl")).expect("read jsonl");
        let lines: Vec<&str> = hist_raw.lines().collect();
        assert_eq!(lines.len(), 2);
        for l in lines {
            let row: ServerTelemetryFrame = serde_json::from_str(l).expect("decode jsonl line");
            assert_eq!(row, frame);
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn net_server_max_tick_rate_decodes_i32_and_never_emits_subnormal_f32_bits() {
        // Reproduces the live TheIsland bug: reading i32(120) as f32 produced 1.6815581571897805e-43.
        let buggy_f32 = f32::from_bits(120u32) as f64;
        assert!(buggy_f32 < 1e-40);

        for raw in [3i32, 30, 60, 120, 240] {
            let hz = decode_net_server_max_tick_rate(Some(raw));
            assert!((1.0..=240.0).contains(&hz), "expected sane Hz for {raw}, got {hz}");
            assert!((hz - f64::from(raw)).abs() < 1e-9);
        }

        // Invalid / missing / float-bit-garbage values fall back cleanly to 30.0 Hz.
        for bad in [None, Some(0), Some(-10), Some(1_123_024_896), Some(500)] {
            let hz = decode_net_server_max_tick_rate(bad);
            assert!((1.0..=240.0).contains(&hz));
            assert!((hz - DEFAULT_TARGET_HZ).abs() < 1e-9);
        }
    }

    fn make_test_snapshot(timestamp_ms: u64, tick_us: u32) -> TelemetrySnapshot {
        let mut ticks = TickWindow::with_capacity(64);
        for _ in 0..20 {
            ticks.record_us(tick_us);
        }
        TelemetrySnapshot {
            timestamp_ms,
            elapsed_s: 10.0,
            cadence_s: 10.0,
            hires: false,
            target_hz: 120.0,
            world_clock_rate: Some(1.0),
            uptime_s: 60.0,
            ticks,
            world: ServerWorldStats {
                online_players: 2,
                capable_players: 2,
                wild_dinos: Some(27_000),
                tamed_dinos: Some(1),
                total_actors: Some(52_000),
                uobject_count: Some(1_600_000),
                open_beds: Some(3),
                active_mods: 4,
            },
            combat: ServerCombatStats::default(),
            telemetry_us_per_min: 120.0,
            telemetry_overhead_pct: 0.0002,
        }
    }

    #[test]
    fn background_worker_runs_off_game_thread_writes_frames_and_shuts_down_cleanly() {
        let dir = tmp_dir("bg_worker");
        let caller_tid = thread::current().id();
        let worker_tids = Arc::new(Mutex::new(Vec::new()));
        let worker_tids_bg = Arc::clone(&worker_tids);
        let (tx, rx) = std::sync::mpsc::channel::<usize>();
        let mut call_idx = 0usize;

        let mut worker = TelemetryWorker::spawn(dir.clone(), "TheIsland".into(), move |_d| {
            call_idx += 1;
            worker_tids_bg.lock().unwrap().push(thread::current().id());
            let sample = ProcSample {
                pid: 4242,
                stat: Some(ProcStat {
                    minflt: 1000 * call_idx as u64,
                    majflt: 5 * call_idx as u64,
                    utime_ticks: 500 * call_idx as u64,
                    stime_ticks: 100 * call_idx as u64,
                    num_threads: 20,
                    rss_pages: 524_288,
                }),
                smaps: SmapsRollup {
                    rss_mb: Some(2048.0),
                    pss_mb: Some(2000.0),
                    private_dirty_mb: Some(1950.0),
                    shared_clean_mb: Some(50.0),
                    swap_mb: Some(128.0),
                },
                status: ProcStatus {
                    threads: Some(20),
                    vm_rss_mb: Some(2048.0),
                    vm_swap_mb: Some(128.0),
                    voluntary_ctxt_switches: Some(1000 * call_idx as u64),
                    nonvoluntary_ctxt_switches: Some(100 * call_idx as u64),
                },
                io: Some(ProcIo {
                    read_bytes: 0,
                    write_bytes: 4096 * call_idx as u64,
                }),
                zswap: None,
                save: None,
                save_file_bytes: Some(36 * 1024 * 1024),
                clk_tck: 100.0,
                page_size: 4096,
            };
            let _ = tx.send(call_idx);
            sample
        })
        .expect("spawn telemetry worker");

        let submit = |w: &TelemetryWorker, mut snap: TelemetrySnapshot| -> Option<TickWindow> {
            loop {
                match w.try_submit(snap) {
                    Ok(recycled) => return recycled,
                    Err(returned) => {
                        snap = returned;
                        thread::yield_now();
                    }
                }
            }
        };

        // Frame 1: verify non-blocking submit + recycled TickWindow buffer.
        let recycled1 = submit(&worker, make_test_snapshot(1_796_688_000_000, 8_000));
        assert!(recycled1.is_some());
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).expect("frame 1 sampled"), 1);

        // Frame 2: drained cleanly by shutdown(true).
        let _ = submit(&worker, make_test_snapshot(1_796_688_010_000, 8_500));
        worker.shutdown(true);
        // Second shutdown is a safe no-op.
        worker.shutdown(false);
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).expect("frame 2 sampled"), 2);

        let tids = worker_tids.lock().unwrap();
        assert_eq!(tids.len(), 2);
        assert!(tids.iter().all(|&tid| tid != caller_tid), "sampling must run off the game thread");

        let latest_raw = fs::read_to_string(dir.join(TELEMETRY_LATEST_JSON)).expect("read latest");
        let latest: ServerTelemetryFrame = serde_json::from_str(&latest_raw).expect("decode latest");
        assert_eq!(latest.map, "TheIsland");
        assert_eq!(latest.tick.sample_count, 20);
        assert!((latest.tick.p50_ms - 8.5).abs() < 1e-6);
        assert!((latest.process.cpu_user_pct - 50.0).abs() < 1e-6);
        assert!((latest.process.cpu_sys_pct - 10.0).abs() < 1e-6);
        assert!(latest.telemetry_overhead_pct < 0.1);

        let hist_raw = fs::read_to_string(dir.join(TELEMETRY_DIR).join("2026-12-08.jsonl")).expect("read jsonl");
        assert_eq!(hist_raw.lines().count(), 2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn background_worker_try_submit_never_blocks_and_fast_shutdown_discards_pending() {
        let dir = tmp_dir("bg_nonblock");
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_bg = Arc::clone(&calls);
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();

        let mut worker = TelemetryWorker::spawn(dir.clone(), "TheIsland".into(), move |_d| {
            let n = calls_bg.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            if n == 1 {
                let _ = entered_tx.send(());
                let _ = release_rx.recv_timeout(Duration::from_secs(5));
            }
            ProcSample::default()
        })
        .expect("spawn telemetry worker");

        // While mailbox mutex is held, try_submit returns Err immediately without blocking.
        {
            let _guard = worker.shared.mailbox.lock().unwrap();
            assert!(worker.try_submit(make_test_snapshot(1_796_688_000_000, 8_000)).is_err());
        }

        // Submit frame 1 and wait until the worker is parked inside sampler #1 (mailbox unlocked).
        let submit = |w: &TelemetryWorker, mut snap: TelemetrySnapshot| -> Option<TickWindow> {
            loop {
                match w.try_submit(snap) {
                    Ok(recycled) => return recycled,
                    Err(returned) => {
                        snap = returned;
                        thread::yield_now();
                    }
                }
            }
        };
        let _ = submit(&worker, make_test_snapshot(1_796_688_000_000, 8_000));
        entered_rx.recv_timeout(Duration::from_secs(5)).expect("worker entered sampler #1");

        // Submit frame 2 & frame 3 while sampler #1 is blocked: coalesces cleanly and recycles TickWindow.
        let _ = submit(&worker, make_test_snapshot(1_796_688_010_000, 8_000));
        let recycled3 = submit(&worker, make_test_snapshot(1_796_688_020_000, 8_000));
        assert!(recycled3.is_some());

        // Fast shutdown discards queued frame 3 before releasing sampler #1; thread joins cleanly.
        worker.request_shutdown(false);
        let _ = release_tx.send(());
        worker.shutdown(false);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        // After shutdown, try_submit refuses new snapshots cleanly.
        assert!(worker.try_submit(make_test_snapshot(1_796_688_030_000, 8_000)).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn smaps_cache_throttles_hires_reads_while_preserving_pss_and_fresh_status_rss() {
        let mut cache = SmapsCache::default();
        let t0 = Instant::now();
        let mut reads = 0usize;

        let first = cache.sample_or_cached(t0, || {
            reads += 1;
            SmapsRollup {
                rss_mb: Some(4096.0),
                pss_mb: Some(3900.0),
                private_dirty_mb: Some(3800.0),
                shared_clean_mb: Some(100.0),
                swap_mb: Some(512.0),
            }
        });
        assert_eq!(reads, 1);
        assert_eq!(first.rss_mb, Some(4096.0));
        assert_eq!(first.pss_mb, Some(3900.0));

        // 1 s later (hires mode): skips smaps_rollup walk, clears rss/swap so /proc/self/status fills them.
        let cached = cache.sample_or_cached(t0 + Duration::from_secs(1), || {
            reads += 1;
            SmapsRollup::default()
        });
        assert_eq!(reads, 1);
        assert_eq!(cached.rss_mb, None);
        assert_eq!(cached.swap_mb, None);
        assert_eq!(cached.pss_mb, Some(3900.0));
        assert_eq!(cached.private_dirty_mb, Some(3800.0));

        // At SMAPS_MIN_INTERVAL (10 s): refreshes smaps_rollup.
        let refreshed = cache.sample_or_cached(t0 + SMAPS_MIN_INTERVAL, || {
            reads += 1;
            SmapsRollup {
                rss_mb: Some(4200.0),
                pss_mb: Some(4050.0),
                private_dirty_mb: Some(3950.0),
                shared_clean_mb: Some(100.0),
                swap_mb: Some(256.0),
            }
        });
        assert_eq!(reads, 2);
        assert_eq!(refreshed.rss_mb, Some(4200.0));
        assert_eq!(refreshed.pss_mb, Some(4050.0));
    }
}
