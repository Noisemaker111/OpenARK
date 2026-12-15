//! Structured boot and runtime diagnostics (`boot-diag`): canonical `ark-server-diag.jsonl` event
//! schema, emitter, and one-screen CLI analyzer with pass/fail exit codes.

use crate::json::{JsonObj, JsonValue, parse as parse_json, push_escaped};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;
use std::time::Instant;

/// Canonical schema identifier for `ark-server-diag.jsonl`.
pub const DIAG_SCHEMA: &str = "ark-server-diag/v1";

/// Status of an individual boot/runtime phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhaseStatus {
    Ok,
    Warn,
    Fail,
}

impl PhaseStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            PhaseStatus::Ok => "ok",
            PhaseStatus::Warn => "warn",
            PhaseStatus::Fail => "fail",
        }
    }

    pub fn from_str_tag(s: &str) -> Result<Self, String> {
        match s {
            "ok" | "pass" => Ok(PhaseStatus::Ok),
            "warn" | "warning" => Ok(PhaseStatus::Warn),
            "fail" | "error" => Ok(PhaseStatus::Fail),
            other => Err(format!("unknown phase status '{other}'")),
        }
    }
}

/// Category of an unhandled symbol encountered during boot or runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum UnhandledKind {
    Class,
    Property,
    Thunk,
    Opcode,
    Rpc,
}

impl UnhandledKind {
    pub fn as_str(self) -> &'static str {
        match self {
            UnhandledKind::Class => "class",
            UnhandledKind::Property => "property",
            UnhandledKind::Thunk => "thunk",
            UnhandledKind::Opcode => "opcode",
            UnhandledKind::Rpc => "rpc",
        }
    }

    pub fn from_str_tag(s: &str) -> Result<Self, String> {
        match s {
            "class" => Ok(UnhandledKind::Class),
            "property" | "prop" => Ok(UnhandledKind::Property),
            "thunk" => Ok(UnhandledKind::Thunk),
            "opcode" => Ok(UnhandledKind::Opcode),
            "rpc" => Ok(UnhandledKind::Rpc),
            other => Err(format!("unknown unhandled kind '{other}'")),
        }
    }
}

/// Severity of an unhandled symbol event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Warn,
    Error,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Warn => "warn",
            Severity::Error => "error",
        }
    }

    pub fn from_str_tag(s: &str) -> Result<Self, String> {
        match s {
            "warn" | "warning" => Ok(Severity::Warn),
            "error" | "fail" | "fatal" => Ok(Severity::Error),
            other => Err(format!("unknown severity '{other}'")),
        }
    }
}

/// Final verdict status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerdictStatus {
    Pass,
    Warn,
    Fail,
}

impl VerdictStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            VerdictStatus::Pass => "pass",
            VerdictStatus::Warn => "warn",
            VerdictStatus::Fail => "fail",
        }
    }

    pub fn from_str_tag(s: &str) -> Result<Self, String> {
        match s {
            "pass" | "ok" => Ok(VerdictStatus::Pass),
            "warn" | "warning" => Ok(VerdictStatus::Warn),
            "fail" | "error" => Ok(VerdictStatus::Fail),
            other => Err(format!("unknown verdict status '{other}'")),
        }
    }
}

/// Boot metadata event.
#[derive(Clone, Debug, PartialEq)]
pub struct BootStartEvent {
    pub map: String,
    pub server_version: String,
    pub build_sha: String,
    pub tick_hz: f64,
    pub pid: u32,
}

/// Phase timing event.
#[derive(Clone, Debug, PartialEq)]
pub struct PhaseEvent {
    pub name: String,
    pub status: PhaseStatus,
    pub duration_ms: f64,
    pub rss_mib: Option<f64>,
    pub detail: Option<String>,
}

/// Process memory RSS sample event.
#[derive(Clone, Debug, PartialEq)]
pub struct RssSampleEvent {
    pub phase: String,
    pub rss_mib: f64,
    pub vss_mib: Option<f64>,
    pub heap_mib: Option<f64>,
    pub objects: Option<u64>,
}

/// Unhandled class / property / thunk / opcode / RPC event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnhandledEvent {
    pub kind: UnhandledKind,
    pub symbol: String,
    pub count: u64,
    pub package: Option<String>,
    pub context: Option<String>,
    pub severity: Severity,
}

/// Save round-trip or parity diff event.
#[derive(Clone, Debug, PartialEq)]
pub struct SaveDiffEvent {
    pub save_path: String,
    pub bytes_checked: u64,
    pub byte_identical: bool,
    pub objects_checked: u64,
    pub diff_count: u64,
    pub first_diff_offset: Option<u64>,
    pub duration_ms: f64,
    pub detail: Option<String>,
}

impl SaveDiffEvent {
    /// Builds a `SaveDiffEvent` by comparing two raw `.ark` v9 saves with `ark-save`.
    pub fn from_save_bytes(save_path: impl Into<String>, expected: &[u8], actual: &[u8]) -> Result<Self, String> {
        let started = Instant::now();
        let first_diff_offset = expected
            .iter()
            .zip(actual)
            .position(|(a, b)| a != b)
            .or_else(|| (expected.len() != actual.len()).then_some(expected.len().min(actual.len())))
            .map(|o| o as u64);
        let save_a = ark_save::read(expected)?;
        let save_b = ark_save::read(actual)?;
        let report = ark_save::diff::diff(&save_a, &save_b);
        let diff_count = (report.changed + report.only_a + report.only_b + report.header.len()) as u64;
        let detail = if report.identical() {
            None
        } else {
            let mut parts = Vec::new();
            if !report.header.is_empty() {
                parts.push(format!("header={}", report.header.join("; ")));
            }
            if report.changed > 0 {
                parts.push(format!("changed={}", report.changed));
            }
            if report.only_a > 0 || report.only_b > 0 {
                parts.push(format!("only_a={} only_b={}", report.only_a, report.only_b));
            }
            Some(parts.join(", "))
        };
        Ok(Self {
            save_path: save_path.into(),
            bytes_checked: expected.len().max(actual.len()) as u64,
            byte_identical: first_diff_offset.is_none() && report.identical(),
            objects_checked: save_a.objects.len().max(save_b.objects.len()) as u64,
            diff_count,
            first_diff_offset,
            duration_ms: started.elapsed().as_secs_f64() * 1_000.0,
            detail,
        })
    }
}

/// Tick-loop latency & throughput summary event.
#[derive(Clone, Debug, PartialEq)]
pub struct TickSummaryEvent {
    pub ticks: u64,
    pub target_hz: f64,
    pub mean_ms: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
    pub overruns: u64,
    pub actors: u64,
    pub timers: u64,
}

/// Explicit final verdict event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerdictEvent {
    pub status: VerdictStatus,
    pub exit_code: i32,
    pub reason: Option<String>,
    pub checks_passed: u64,
    pub checks_failed: u64,
}

/// Typed payload of one `ark-server-diag.jsonl` line.
#[derive(Clone, Debug, PartialEq)]
pub enum DiagPayload {
    BootStart(BootStartEvent),
    Phase(PhaseEvent),
    Rss(RssSampleEvent),
    Unhandled(UnhandledEvent),
    SaveDiff(SaveDiffEvent),
    TickSummary(TickSummaryEvent),
    Verdict(VerdictEvent),
}

/// One timestamped event in `ark-server-diag.jsonl`.
#[derive(Clone, Debug, PartialEq)]
pub struct DiagEvent {
    pub ts_ms: u64,
    pub payload: DiagPayload,
}

impl DiagEvent {
    /// Serializes this event as one canonical JSONL line (without trailing newline).
    pub fn to_jsonl_line(&self) -> String {
        let mut obj = JsonObj::new();
        obj.str("schema", DIAG_SCHEMA).u64("ts_ms", self.ts_ms);
        match &self.payload {
            DiagPayload::BootStart(e) => {
                obj.str("event", "boot_start")
                    .str("map", &e.map)
                    .str("server_version", &e.server_version)
                    .str("build_sha", &e.build_sha)
                    .f64("tick_hz", e.tick_hz)
                    .u64("pid", e.pid as u64);
            }
            DiagPayload::Phase(e) => {
                obj.str("event", "phase")
                    .str("name", &e.name)
                    .str("status", e.status.as_str())
                    .f64("duration_ms", e.duration_ms)
                    .opt_f64("rss_mib", e.rss_mib)
                    .opt_str("detail", e.detail.as_deref());
            }
            DiagPayload::Rss(e) => {
                obj.str("event", "rss")
                    .str("phase", &e.phase)
                    .f64("rss_mib", e.rss_mib)
                    .opt_f64("vss_mib", e.vss_mib)
                    .opt_f64("heap_mib", e.heap_mib)
                    .opt_u64("objects", e.objects);
            }
            DiagPayload::Unhandled(e) => {
                obj.str("event", "unhandled")
                    .str("kind", e.kind.as_str())
                    .str("symbol", &e.symbol)
                    .u64("count", e.count)
                    .opt_str("package", e.package.as_deref())
                    .opt_str("context", e.context.as_deref())
                    .str("severity", e.severity.as_str());
            }
            DiagPayload::SaveDiff(e) => {
                obj.str("event", "save_diff")
                    .str("save_path", &e.save_path)
                    .u64("bytes_checked", e.bytes_checked)
                    .bool("byte_identical", e.byte_identical)
                    .u64("objects_checked", e.objects_checked)
                    .u64("diff_count", e.diff_count)
                    .opt_u64("first_diff_offset", e.first_diff_offset)
                    .f64("duration_ms", e.duration_ms)
                    .opt_str("detail", e.detail.as_deref());
            }
            DiagPayload::TickSummary(e) => {
                obj.str("event", "tick_summary")
                    .u64("ticks", e.ticks)
                    .f64("target_hz", e.target_hz)
                    .f64("mean_ms", e.mean_ms)
                    .f64("p50_ms", e.p50_ms)
                    .f64("p95_ms", e.p95_ms)
                    .f64("p99_ms", e.p99_ms)
                    .f64("max_ms", e.max_ms)
                    .u64("overruns", e.overruns)
                    .u64("actors", e.actors)
                    .u64("timers", e.timers);
            }
            DiagPayload::Verdict(e) => {
                obj.str("event", "verdict")
                    .str("status", e.status.as_str())
                    .i64("exit_code", e.exit_code as i64)
                    .opt_str("reason", e.reason.as_deref())
                    .u64("checks_passed", e.checks_passed)
                    .u64("checks_failed", e.checks_failed);
            }
        }
        obj.finish()
    }

    /// Parses one JSONL line into a [`DiagEvent`].
    pub fn from_jsonl_line(line: &str) -> Result<Self, String> {
        let val = parse_json(line)?;
        let ts_ms = val.get_u64("ts_ms").unwrap_or(0);
        let event = val.get_str("event").ok_or_else(|| "missing 'event' field".to_string())?;
        let payload = match event {
            "boot_start" => DiagPayload::BootStart(BootStartEvent {
                map: val.get_str("map").unwrap_or("unknown").to_string(),
                server_version: val.get_str("server_version").unwrap_or("unknown").to_string(),
                build_sha: val.get_str("build_sha").unwrap_or("").to_string(),
                tick_hz: val.get_f64("tick_hz").unwrap_or(30.0),
                pid: val.get_u64("pid").unwrap_or(0) as u32,
            }),
            "phase" => DiagPayload::Phase(PhaseEvent {
                name: req_str(&val, "name")?,
                status: PhaseStatus::from_str_tag(val.get_str("status").unwrap_or("ok"))?,
                duration_ms: val.get_f64("duration_ms").unwrap_or(0.0),
                rss_mib: val.get_f64("rss_mib"),
                detail: val.get_str("detail").map(str::to_string),
            }),
            "rss" => DiagPayload::Rss(RssSampleEvent {
                phase: val.get_str("phase").unwrap_or("runtime").to_string(),
                rss_mib: val.get_f64("rss_mib").ok_or_else(|| "rss event missing 'rss_mib'".to_string())?,
                vss_mib: val.get_f64("vss_mib"),
                heap_mib: val.get_f64("heap_mib"),
                objects: val.get_u64("objects"),
            }),
            "unhandled" => DiagPayload::Unhandled(UnhandledEvent {
                kind: UnhandledKind::from_str_tag(val.get_str("kind").unwrap_or("thunk"))?,
                symbol: req_str(&val, "symbol")?,
                count: val.get_u64("count").unwrap_or(1),
                package: val.get_str("package").map(str::to_string),
                context: val.get_str("context").map(str::to_string),
                severity: Severity::from_str_tag(val.get_str("severity").unwrap_or("warn"))?,
            }),
            "save_diff" => DiagPayload::SaveDiff(SaveDiffEvent {
                save_path: val.get_str("save_path").unwrap_or("unknown.ark").to_string(),
                bytes_checked: val.get_u64("bytes_checked").unwrap_or(0),
                byte_identical: val.get_bool("byte_identical").unwrap_or(false),
                objects_checked: val.get_u64("objects_checked").unwrap_or(0),
                diff_count: val.get_u64("diff_count").unwrap_or(0),
                first_diff_offset: val.get_u64("first_diff_offset"),
                duration_ms: val.get_f64("duration_ms").unwrap_or(0.0),
                detail: val.get_str("detail").map(str::to_string),
            }),
            "tick_summary" => DiagPayload::TickSummary(TickSummaryEvent {
                ticks: val.get_u64("ticks").unwrap_or(0),
                target_hz: val.get_f64("target_hz").unwrap_or(30.0),
                mean_ms: val.get_f64("mean_ms").unwrap_or(0.0),
                p50_ms: val.get_f64("p50_ms").unwrap_or(0.0),
                p95_ms: val.get_f64("p95_ms").unwrap_or(0.0),
                p99_ms: val.get_f64("p99_ms").unwrap_or(0.0),
                max_ms: val.get_f64("max_ms").unwrap_or(0.0),
                overruns: val.get_u64("overruns").unwrap_or(0),
                actors: val.get_u64("actors").unwrap_or(0),
                timers: val.get_u64("timers").unwrap_or(0),
            }),
            "verdict" => DiagPayload::Verdict(VerdictEvent {
                status: VerdictStatus::from_str_tag(val.get_str("status").unwrap_or("fail"))?,
                exit_code: val.get_i64("exit_code").unwrap_or(0) as i32,
                reason: val.get_str("reason").map(str::to_string),
                checks_passed: val.get_u64("checks_passed").unwrap_or(0),
                checks_failed: val.get_u64("checks_failed").unwrap_or(0),
            }),
            other => return Err(format!("unknown diag event '{other}'")),
        };
        Ok(Self { ts_ms, payload })
    }
}

fn req_str(val: &JsonValue, key: &str) -> Result<String, String> {
    val.get_str(key)
        .map(str::to_string)
        .ok_or_else(|| format!("missing string field '{key}'"))
}

/// Encodes a slice of [`DiagEvent`]s to canonical `ark-server-diag.jsonl`.
pub fn encode_jsonl(events: &[DiagEvent]) -> String {
    let mut out = String::new();
    for ev in events {
        out.push_str(&ev.to_jsonl_line());
        out.push('\n');
    }
    out
}

/// Analysis thresholds for `boot-summary`.
#[derive(Clone, Copy, Debug, Default)]
pub struct BootSummaryOptions {
    pub top_unhandled: usize,
    pub max_rss_mib: Option<f64>,
    pub fail_on_warn: bool,
}

/// Aggregated entry for one unhandled symbol.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RankedUnhandled {
    pub kind: UnhandledKind,
    pub symbol: String,
    pub total_count: u64,
    pub events: u64,
    pub error_count: u64,
    pub warn_count: u64,
    pub sample_package: Option<String>,
}

/// Complete analyzed summary of an `ark-server-diag.jsonl` log.
#[derive(Clone, Debug)]
pub struct BootSummary {
    pub events_parsed: u64,
    pub parse_errors: Vec<String>,
    pub boot_start: Option<BootStartEvent>,
    pub phases: Vec<PhaseEvent>,
    pub total_phase_ms: f64,
    pub failed_phases: u64,
    pub warn_phases: u64,
    pub rss_samples: u64,
    pub rss_peak_mib: f64,
    pub rss_peak_phase: String,
    pub rss_last_mib: f64,
    pub unhandled_ranked: Vec<RankedUnhandled>,
    pub unhandled_by_kind: BTreeMap<UnhandledKind, (u64, u64)>, // (unique_symbols, total_hits)
    pub unhandled_error_hits: u64,
    pub unhandled_warn_hits: u64,
    pub save_diffs: Vec<SaveDiffEvent>,
    pub tick_summary: Option<TickSummaryEvent>,
    pub explicit_verdict: Option<VerdictEvent>,
    pub verdict: VerdictStatus,
    pub failure_reasons: Vec<String>,
    pub warning_reasons: Vec<String>,
    pub elapsed_ms: f64,
}

/// Parses and summarizes an `ark-server-diag.jsonl` stream.
pub fn analyze_jsonl(text: &str, opts: &BootSummaryOptions) -> BootSummary {
    let started = Instant::now();
    let mut events_parsed = 0u64;
    let mut parse_errors = Vec::new();
    let mut boot_start = None;
    let mut phases = Vec::new();
    let mut total_phase_ms = 0.0f64;
    let mut failed_phases = 0u64;
    let mut warn_phases = 0u64;
    let mut rss_samples = 0u64;
    let mut rss_peak_mib = 0.0f64;
    let mut rss_peak_phase = String::new();
    let mut rss_last_mib = 0.0f64;
    let mut unhandled_map: BTreeMap<(UnhandledKind, String), RankedUnhandled> = BTreeMap::new();
    let mut unhandled_error_hits = 0u64;
    let mut unhandled_warn_hits = 0u64;
    let mut save_diffs = Vec::new();
    let mut tick_summary = None;
    let mut explicit_verdict = None;

    for (line_no, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let ev = match DiagEvent::from_jsonl_line(trimmed) {
            Ok(e) => e,
            Err(err) => {
                parse_errors.push(format!("line {}: {err}", line_no + 1));
                continue;
            }
        };
        events_parsed += 1;
        match ev.payload {
            DiagPayload::BootStart(b) => boot_start = Some(b),
            DiagPayload::Phase(p) => {
                total_phase_ms += p.duration_ms;
                match p.status {
                    PhaseStatus::Ok => {}
                    PhaseStatus::Warn => warn_phases += 1,
                    PhaseStatus::Fail => failed_phases += 1,
                }
                if let Some(rss) = p.rss_mib {
                    rss_samples += 1;
                    rss_last_mib = rss;
                    if rss >= rss_peak_mib {
                        rss_peak_mib = rss;
                        rss_peak_phase = p.name.clone();
                    }
                }
                phases.push(p);
            }
            DiagPayload::Rss(r) => {
                rss_samples += 1;
                rss_last_mib = r.rss_mib;
                if r.rss_mib >= rss_peak_mib {
                    rss_peak_mib = r.rss_mib;
                    rss_peak_phase = r.phase;
                }
            }
            DiagPayload::Unhandled(u) => {
                let entry = unhandled_map
                    .entry((u.kind, u.symbol.clone()))
                    .or_insert_with(|| RankedUnhandled {
                        kind: u.kind,
                        symbol: u.symbol,
                        total_count: 0,
                        events: 0,
                        error_count: 0,
                        warn_count: 0,
                        sample_package: u.package.clone(),
                    });
                entry.total_count += u.count;
                entry.events += 1;
                if entry.sample_package.is_none() {
                    entry.sample_package = u.package;
                }
                match u.severity {
                    Severity::Error => {
                        entry.error_count += u.count;
                        unhandled_error_hits += u.count;
                    }
                    Severity::Warn => {
                        entry.warn_count += u.count;
                        unhandled_warn_hits += u.count;
                    }
                }
            }
            DiagPayload::SaveDiff(sd) => save_diffs.push(sd),
            DiagPayload::TickSummary(ts) => tick_summary = Some(ts),
            DiagPayload::Verdict(v) => explicit_verdict = Some(v),
        }
    }

    let mut unhandled_by_kind: BTreeMap<UnhandledKind, (u64, u64)> = BTreeMap::new();
    let mut unhandled_ranked: Vec<RankedUnhandled> = unhandled_map
        .into_values()
        .inspect(|item| {
            let entry = unhandled_by_kind.entry(item.kind).or_default();
            entry.0 += 1;
            entry.1 += item.total_count;
        })
        .collect();
    unhandled_ranked.sort_by(|a, b| {
        b.error_count
            .cmp(&a.error_count)
            .then_with(|| b.total_count.cmp(&a.total_count))
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| a.symbol.cmp(&b.symbol))
    });

    let mut failure_reasons = Vec::new();
    let mut warning_reasons = Vec::new();

    if !parse_errors.is_empty() {
        failure_reasons.push(format!("{} malformed diag JSONL line(s)", parse_errors.len()));
    }
    if failed_phases > 0 {
        let names: Vec<&str> = phases
            .iter()
            .filter(|p| p.status == PhaseStatus::Fail)
            .map(|p| p.name.as_str())
            .collect();
        failure_reasons.push(format!("failed phase(s): {}", names.join(", ")));
    }
    if warn_phases > 0 {
        warning_reasons.push(format!("{warn_phases} phase warning(s)"));
    }
    if unhandled_error_hits > 0 {
        failure_reasons.push(format!("{unhandled_error_hits} unhandled error hit(s)"));
    }
    if unhandled_warn_hits > 0 {
        warning_reasons.push(format!("{unhandled_warn_hits} unhandled warning hit(s)"));
    }
    for sd in &save_diffs {
        if !sd.byte_identical || sd.diff_count > 0 {
            failure_reasons.push(format!(
                "save_diff '{}' failed (byte_identical={}, diffs={}, first_off={:?})",
                sd.save_path, sd.byte_identical, sd.diff_count, sd.first_diff_offset
            ));
        }
    }
    if let Some(limit) = opts.max_rss_mib
        && rss_peak_mib > limit
    {
        failure_reasons.push(format!(
            "peak RSS {:.1} MiB exceeded limit {:.1} MiB (at phase '{}')",
            rss_peak_mib, limit, rss_peak_phase
        ));
    }
    if let Some(v) = &explicit_verdict {
        match v.status {
            VerdictStatus::Fail => {
                let extra = v.reason.as_deref().unwrap_or("explicit fail verdict");
                failure_reasons.push(format!("verdict=fail (exit {}): {extra}", v.exit_code));
            }
            VerdictStatus::Warn => {
                let extra = v.reason.as_deref().unwrap_or("explicit warn verdict");
                warning_reasons.push(format!("verdict=warn: {extra}"));
            }
            VerdictStatus::Pass => {
                if v.exit_code != 0 || v.checks_failed > 0 {
                    failure_reasons.push(format!(
                        "verdict reported exit_code={} checks_failed={}",
                        v.exit_code, v.checks_failed
                    ));
                }
            }
        }
    }

    let verdict = if !failure_reasons.is_empty() || (opts.fail_on_warn && !warning_reasons.is_empty()) {
        VerdictStatus::Fail
    } else if !warning_reasons.is_empty() {
        VerdictStatus::Warn
    } else {
        VerdictStatus::Pass
    };

    BootSummary {
        events_parsed,
        parse_errors,
        boot_start,
        phases,
        total_phase_ms,
        failed_phases,
        warn_phases,
        rss_samples,
        rss_peak_mib,
        rss_peak_phase,
        rss_last_mib,
        unhandled_ranked,
        unhandled_by_kind,
        unhandled_error_hits,
        unhandled_warn_hits,
        save_diffs,
        tick_summary,
        explicit_verdict,
        verdict,
        failure_reasons,
        warning_reasons,
        elapsed_ms: started.elapsed().as_secs_f64() * 1_000.0,
    }
}

/// Loads and analyzes an `ark-server-diag.jsonl` file from disk.
pub fn analyze_file(path: &Path, opts: &BootSummaryOptions) -> Result<BootSummary, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    Ok(analyze_jsonl(&text, opts))
}

impl BootSummary {
    /// Exit code convention: `0` on pass/warn (unless `--fail-on-warn` made it `Fail`), `1` on fail.
    pub fn exit_code(&self) -> i32 {
        match self.verdict {
            VerdictStatus::Fail => 1,
            VerdictStatus::Pass | VerdictStatus::Warn => 0,
        }
    }

    /// Renders a crisp one-screen summary for terminal inspection.
    pub fn to_one_screen(&self, top_unhandled: usize) -> String {
        let mut out = String::new();
        let banner = match self.verdict {
            VerdictStatus::Pass => "PASS",
            VerdictStatus::Warn => "WARN",
            VerdictStatus::Fail => "FAIL",
        };
        let hdr = match &self.boot_start {
            Some(b) => format!(
                "map={} ver={} sha={} target={:.0}Hz pid={}",
                b.map,
                b.server_version,
                if b.build_sha.is_empty() { "-" } else { &b.build_sha },
                b.tick_hz,
                b.pid
            ),
            None => "map=<unknown>".to_string(),
        };
        let _ = writeln!(
            out,
            "boot-summary [{banner}] {hdr} ({} events in {:.2} ms)",
            self.events_parsed, self.elapsed_ms
        );

        if !self.phases.is_empty() {
            let phase_parts: Vec<String> = self
                .phases
                .iter()
                .map(|p| {
                    let tag = match p.status {
                        PhaseStatus::Ok => "",
                        PhaseStatus::Warn => "[WARN]",
                        PhaseStatus::Fail => "[FAIL]",
                    };
                    format!("{}{}={:.1}ms", p.name, tag, p.duration_ms)
                })
                .collect();
            let _ = writeln!(
                out,
                "  phases ({:.1} ms total): {}",
                self.total_phase_ms,
                phase_parts.join(" | ")
            );
        }

        if self.rss_samples > 0 {
            let _ = writeln!(
                out,
                "  memory: peak={:.1} MiB (at {}) | last={:.1} MiB ({} samples)",
                self.rss_peak_mib, self.rss_peak_phase, self.rss_last_mib, self.rss_samples
            );
        }

        if let Some(ts) = &self.tick_summary {
            let _ = writeln!(
                out,
                "  ticks:  {} @ {:.0}Hz | mean={:.2}ms p50={:.2}ms p95={:.2}ms p99={:.2}ms max={:.2}ms | overruns={} actors={} timers={}",
                ts.ticks, ts.target_hz, ts.mean_ms, ts.p50_ms, ts.p95_ms, ts.p99_ms, ts.max_ms, ts.overruns, ts.actors, ts.timers
            );
        }

        for sd in &self.save_diffs {
            let state = if sd.byte_identical && sd.diff_count == 0 {
                "IDENTICAL"
            } else {
                "DIFF"
            };
            let _ = writeln!(
                out,
                "  save:   [{state}] {} ({:.2} MB, {} objs, diffs={}, {:.1} ms){}",
                sd.save_path,
                sd.bytes_checked as f64 / 1e6,
                sd.objects_checked,
                sd.diff_count,
                sd.duration_ms,
                sd.detail.as_deref().map(|d| format!(" — {d}")).unwrap_or_default(),
            );
        }

        if !self.unhandled_by_kind.is_empty() {
            let summary: Vec<String> = self
                .unhandled_by_kind
                .iter()
                .map(|(k, (uniq, hits))| format!("{}={uniq}({hits})", k.as_str()))
                .collect();
            let _ = writeln!(
                out,
                "  unhandled: {} [errors={}, warns={}]",
                summary.join(" "),
                self.unhandled_error_hits,
                self.unhandled_warn_hits,
            );
            let limit = if top_unhandled == 0 { 8 } else { top_unhandled };
            for (rank, u) in self.unhandled_ranked.iter().take(limit).enumerate() {
                let sev = if u.error_count > 0 { "ERR" } else { "WRN" };
                let pkg = u.sample_package.as_deref().map(|p| format!(" ({p})")).unwrap_or_default();
                let _ = writeln!(
                    out,
                    "    #{:<2} [{sev}] {:<8} {:>6}x  {}{pkg}",
                    rank + 1,
                    u.kind.as_str(),
                    u.total_count,
                    u.symbol
                );
            }
        }

        for r in &self.failure_reasons {
            let _ = writeln!(out, "  FAIL: {r}");
        }
        for r in &self.warning_reasons {
            let _ = writeln!(out, "  WARN: {r}");
        }
        out
    }

    /// Emits a structured JSON summary.
    pub fn to_json(&self) -> String {
        let mut phases_json = String::from("[");
        for (i, p) in self.phases.iter().enumerate() {
            if i > 0 {
                phases_json.push(',');
            }
            let mut o = JsonObj::new();
            o.str("name", &p.name)
                .str("status", p.status.as_str())
                .f64("duration_ms", p.duration_ms)
                .opt_f64("rss_mib", p.rss_mib)
                .opt_str("detail", p.detail.as_deref());
            phases_json.push_str(&o.finish());
        }
        phases_json.push(']');

        let mut unhandled_json = String::from("[");
        for (i, u) in self.unhandled_ranked.iter().enumerate() {
            if i > 0 {
                unhandled_json.push(',');
            }
            let mut o = JsonObj::new();
            o.str("kind", u.kind.as_str())
                .str("symbol", &u.symbol)
                .u64("total_count", u.total_count)
                .u64("error_count", u.error_count)
                .u64("warn_count", u.warn_count)
                .opt_str("sample_package", u.sample_package.as_deref());
            unhandled_json.push_str(&o.finish());
        }
        unhandled_json.push(']');

        let mut fail_json = String::from("[");
        for (i, r) in self.failure_reasons.iter().enumerate() {
            if i > 0 {
                fail_json.push(',');
            }
            push_escaped(&mut fail_json, r);
        }
        fail_json.push(']');

        let mut root = JsonObj::new();
        root.str("schema", DIAG_SCHEMA)
            .str("verdict", self.verdict.as_str())
            .i64("exit_code", self.exit_code() as i64)
            .u64("events_parsed", self.events_parsed)
            .f64("total_phase_ms", self.total_phase_ms)
            .u64("failed_phases", self.failed_phases)
            .f64("rss_peak_mib", self.rss_peak_mib)
            .str("rss_peak_phase", &self.rss_peak_phase)
            .u64("unhandled_error_hits", self.unhandled_error_hits)
            .u64("unhandled_warn_hits", self.unhandled_warn_hits)
            .f64("elapsed_ms", (self.elapsed_ms * 1000.0).round() / 1000.0)
            .raw("phases", &phases_json)
            .raw("unhandled", &unhandled_json)
            .raw("failure_reasons", &fail_json);
        root.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fail_on_warn_and_malformed_lines_fail_verdict() {
        let warn_line = DiagEvent {
            ts_ms: 10,
            payload: DiagPayload::Unhandled(UnhandledEvent {
                kind: UnhandledKind::Opcode,
                symbol: "EX_Unknown66".into(),
                count: 2,
                package: None,
                context: None,
                severity: Severity::Warn,
            }),
        }
        .to_jsonl_line();

        let default_sum = analyze_jsonl(&warn_line, &BootSummaryOptions::default());
        assert_eq!(default_sum.verdict, VerdictStatus::Warn);
        assert_eq!(default_sum.exit_code(), 0);

        let strict_sum = analyze_jsonl(
            &warn_line,
            &BootSummaryOptions { top_unhandled: 5, max_rss_mib: None, fail_on_warn: true },
        );
        assert_eq!(strict_sum.verdict, VerdictStatus::Fail);
        assert_eq!(strict_sum.exit_code(), 1);

        let bad_sum = analyze_jsonl("{not-valid-json}\n", &BootSummaryOptions::default());
        assert_eq!(bad_sum.verdict, VerdictStatus::Fail);
        assert_eq!(bad_sum.parse_errors.len(), 1);
    }
}
