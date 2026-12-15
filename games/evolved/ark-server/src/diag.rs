//! Structured `ark-server-diag/v1` diagnostics recorder and Linux `/proc/self/status` OS memory sampler.

use ark_native_diag::boot_diag::{
    BootStartEvent, DiagEvent, DiagPayload, PhaseEvent, PhaseStatus, RssSampleEvent, SaveDiffEvent,
    Severity, TickSummaryEvent, UnhandledEvent, UnhandledKind, VerdictEvent, VerdictStatus,
    encode_jsonl,
};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

/// OS process memory snapshot sampled from `/proc/self/status` (`VmRSS` / `VmSize`) on Linux,
/// falling back to `ark_world::process_memory()` on other platforms.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OsMemSample {
    pub rss_mib: f64,
    pub vss_mib: Option<f64>,
}

/// Samples current OS resident set size (`VmRSS`) and virtual size (`VmSize`) in MiB.
pub fn sample_os_memory() -> OsMemSample {
    #[cfg(target_os = "linux")]
    {
        if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
            let mut rss_kb: Option<u64> = None;
            let mut vss_kb: Option<u64> = None;
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("VmRSS:") {
                    rss_kb = rest
                        .split_whitespace()
                        .next()
                        .and_then(|n| n.parse::<u64>().ok());
                } else if let Some(rest) = line.strip_prefix("VmSize:") {
                    vss_kb = rest
                        .split_whitespace()
                        .next()
                        .and_then(|n| n.parse::<u64>().ok());
                }
            }
            if let Some(kb) = rss_kb {
                return OsMemSample {
                    rss_mib: kb as f64 / 1024.0,
                    vss_mib: vss_kb.map(|v| v as f64 / 1024.0),
                };
            }
        }
    }

    if let Some(pm) = ark_world::process_memory() {
        OsMemSample {
            rss_mib: pm.rss_mib(),
            vss_mib: pm.private_bytes.map(|b| b as f64 / (1024.0 * 1024.0)),
        }
    } else {
        OsMemSample::default()
    }
}

/// Accumulated metadata for one unhandled symbol.
struct UnhandledEntry {
    count: u64,
    package: Option<String>,
    context: Option<String>,
    severity: Severity,
}

/// Accumulates structured `ark-server-diag/v1` events across boot, ticking, and shutdown.
pub struct DiagRecorder {
    started_at: Instant,
    events: Vec<DiagEvent>,
    unhandled: BTreeMap<(UnhandledKind, String), UnhandledEntry>,
    pub checks_passed: u64,
    pub checks_failed: u64,
}

impl DiagRecorder {
    pub fn new(map: &str, server_version: &str, build_sha: &str, tick_hz: f64) -> Self {
        let started_at = Instant::now();
        let mut rec = Self {
            started_at,
            events: Vec::with_capacity(64),
            unhandled: BTreeMap::new(),
            checks_passed: 0,
            checks_failed: 0,
        };
        rec.push(DiagPayload::BootStart(BootStartEvent {
            map: map.to_string(),
            server_version: server_version.to_string(),
            build_sha: build_sha.to_string(),
            tick_hz,
            pid: std::process::id(),
        }));
        rec
    }

    pub fn elapsed_ms(&self) -> u64 {
        self.started_at.elapsed().as_millis() as u64
    }

    pub fn push(&mut self, payload: DiagPayload) {
        self.events.push(DiagEvent {
            ts_ms: self.elapsed_ms(),
            payload,
        });
    }

    pub fn record_phase(
        &mut self,
        name: &str,
        status: PhaseStatus,
        duration_ms: f64,
        detail: Option<String>,
        heap_mib: Option<f64>,
        objects: Option<u64>,
    ) -> OsMemSample {
        let mem = sample_os_memory();
        match status {
            PhaseStatus::Ok | PhaseStatus::Warn => self.checks_passed += 1,
            PhaseStatus::Fail => self.checks_failed += 1,
        }
        self.push(DiagPayload::Phase(PhaseEvent {
            name: name.to_string(),
            status,
            duration_ms,
            rss_mib: Some(mem.rss_mib),
            detail,
        }));
        self.push(DiagPayload::Rss(RssSampleEvent {
            phase: name.to_string(),
            rss_mib: mem.rss_mib,
            vss_mib: mem.vss_mib,
            heap_mib,
            objects,
        }));
        mem
    }

    pub fn record_rss(&mut self, phase: &str, heap_mib: Option<f64>, objects: Option<u64>) -> OsMemSample {
        let mem = sample_os_memory();
        self.push(DiagPayload::Rss(RssSampleEvent {
            phase: phase.to_string(),
            rss_mib: mem.rss_mib,
            vss_mib: mem.vss_mib,
            heap_mib,
            objects,
        }));
        mem
    }

    /// Aggregates an unhandled symbol occurrence (flushed as ranked `UnhandledEvent`s on finalize).
    pub fn record_unhandled(
        &mut self,
        kind: UnhandledKind,
        symbol: impl Into<String>,
        count: u64,
        package: Option<String>,
        context: Option<String>,
        severity: Severity,
    ) {
        if count == 0 {
            return;
        }
        let key = (kind, symbol.into());
        let entry = self.unhandled.entry(key).or_insert_with(|| UnhandledEntry {
            count: 0,
            package: None,
            context: None,
            severity,
        });
        entry.count += count;
        if entry.package.is_none() {
            entry.package = package;
        }
        if entry.context.is_none() {
            entry.context = context;
        }
        if severity == Severity::Error {
            entry.severity = Severity::Error;
        }
    }

    /// Emits all accumulated unhandled symbols sorted by descending hit count (top `limit`).
    pub fn flush_unhandled(&mut self, limit: usize) {
        let mut items: Vec<_> = std::mem::take(&mut self.unhandled).into_iter().collect();
        items.sort_by(|a, b| {
            b.1.count
                .cmp(&a.1.count)
                .then_with(|| a.0.0.cmp(&b.0.0))
                .then_with(|| a.0.1.cmp(&b.0.1))
        });
        for ((kind, symbol), entry) in items.into_iter().take(limit) {
            self.push(DiagPayload::Unhandled(UnhandledEvent {
                kind,
                symbol,
                count: entry.count,
                package: entry.package,
                context: entry.context,
                severity: entry.severity,
            }));
        }
    }

    pub fn record_save_diff(&mut self, ev: SaveDiffEvent) {
        if ev.byte_identical && ev.diff_count == 0 {
            self.checks_passed += 1;
        } else {
            self.checks_failed += 1;
        }
        self.push(DiagPayload::SaveDiff(ev));
    }

    pub fn record_tick_summary(&mut self, ev: TickSummaryEvent) {
        self.checks_passed += 1;
        self.push(DiagPayload::TickSummary(ev));
    }

    pub fn record_verdict(&mut self, status: VerdictStatus, exit_code: i32, reason: Option<String>) {
        self.push(DiagPayload::Verdict(VerdictEvent {
            status,
            exit_code,
            reason,
            checks_passed: self.checks_passed,
            checks_failed: self.checks_failed,
        }));
    }

    pub fn events(&self) -> &[DiagEvent] {
        &self.events
    }

    pub fn to_jsonl(&self) -> String {
        encode_jsonl(&self.events)
    }

    pub fn write_to_file(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create dir {}: {e}", parent.display()))?;
        }
        std::fs::write(path, self.to_jsonl())
            .map_err(|e| format!("write diag {}: {e}", path.display()))
    }
}

/// Computes exact tick-latency summary statistics from per-tick durations in milliseconds.
pub fn summarize_ticks(
    tick_ms: &[f64],
    target_hz: f64,
    actors: u64,
    timers: u64,
) -> TickSummaryEvent {
    if tick_ms.is_empty() {
        return TickSummaryEvent {
            ticks: 0,
            target_hz,
            mean_ms: 0.0,
            p50_ms: 0.0,
            p95_ms: 0.0,
            p99_ms: 0.0,
            max_ms: 0.0,
            overruns: 0,
            actors,
            timers,
        };
    }
    let budget_ms = if target_hz > 0.0 {
        1_000.0 / target_hz
    } else {
        33.333
    };
    let mut sorted = tick_ms.to_vec();
    sorted.sort_by(f64::total_cmp);
    let n = sorted.len();
    let sum: f64 = sorted.iter().sum();
    let mean_ms = sum / n as f64;
    let pct = |p: f64| -> f64 {
        let idx = ((n as f64 - 1.0) * p).round().clamp(0.0, (n - 1) as f64) as usize;
        sorted[idx]
    };
    let overruns = sorted.iter().filter(|&&ms| ms > budget_ms).count() as u64;
    TickSummaryEvent {
        ticks: n as u64,
        target_hz,
        mean_ms,
        p50_ms: pct(0.50),
        p95_ms: pct(0.95),
        p99_ms: pct(0.99),
        max_ms: sorted[n - 1],
        overruns,
        actors,
        timers,
    }
}
