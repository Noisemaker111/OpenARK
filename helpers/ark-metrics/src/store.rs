//! Pure-Rust append-only indexed JSONL store for benchmark runs and live server/client telemetry.
use crate::catalog::MetricId;
use crate::schema::{BenchmarkRun, ClientTelemetryFrame, Renderer, ScalingPoint, ServerTelemetryFrame, Variant};
use crate::stats::utc_day_from_ms;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Metadata index entry pointing to one `BenchmarkRun` line inside `runs.jsonl`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunIndexEntry {
    pub id: String,
    pub byte_offset: u64,
    pub byte_len: u64,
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
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct RunsIndexFile {
    runs_file_len: u64,
    entries: Vec<RunIndexEntry>,
}

/// Filter criteria for querying indexed `BenchmarkRun` records.
#[derive(Clone, Debug, Default)]
pub struct RunFilter {
    pub id: Option<String>,
    pub git_sha: Option<String>,
    pub variant: Option<Variant>,
    pub renderer: Option<Renderer>,
    pub map: Option<String>,
    pub scenario: Option<String>,
    pub player_count: Option<u32>,
    pub since_ms: Option<u64>,
    pub until_ms: Option<u64>,
    pub limit: Option<usize>,
}

impl RunFilter {
    fn matches(&self, e: &RunIndexEntry) -> bool {
        if let Some(ref id) = self.id
            && &e.id != id
        {
            return false;
        }
        if let Some(ref sha) = self.git_sha
            && !e.git_sha.starts_with(sha.as_str())
        {
            return false;
        }
        if let Some(v) = self.variant
            && e.variant != v
        {
            return false;
        }
        if let Some(r) = self.renderer
            && e.renderer != r
        {
            return false;
        }
        if let Some(ref map) = self.map
            && !e.map.eq_ignore_ascii_case(map)
        {
            return false;
        }
        if let Some(ref sc) = self.scenario
            && !e.scenario.eq_ignore_ascii_case(sc)
        {
            return false;
        }
        if let Some(p) = self.player_count
            && e.player_count != p
        {
            return false;
        }
        if let Some(since) = self.since_ms
            && e.timestamp_ms < since
        {
            return false;
        }
        if let Some(until) = self.until_ms
            && e.timestamp_ms > until
        {
            return false;
        }
        true
    }
}

/// Summary of everything currently stored in a `MetricsStore` directory.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreSummary {
    pub store_dir: String,
    pub total_runs: usize,
    pub stock_runs: usize,
    pub ours_runs: usize,
    pub server_frames: usize,
    pub client_frames: usize,
    pub maps: Vec<String>,
    pub scenarios: Vec<String>,
    pub latest_run_ms: Option<u64>,
}

/// Counts produced by ingesting a JSON or JSONL file into `MetricsStore`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestReport {
    pub runs_ingested: usize,
    pub server_frames_ingested: usize,
    pub client_frames_ingested: usize,
    pub skipped_lines: usize,
}

/// Append-only indexed JSONL store rooted at a directory (e.g. `/srv/ark/metrics`).
#[derive(Clone, Debug)]
pub struct MetricsStore {
    root: PathBuf,
}

impl MetricsStore {
    /// Opens (or creates) a `MetricsStore` at `root`.
    pub fn open(root: impl AsRef<Path>) -> Result<Self, String> {
        let root = root.as_ref().to_path_buf();
        fs::create_dir_all(&root).map_err(|e| format!("create store {}: {e}", root.display()))?;
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn runs_path(&self) -> PathBuf {
        self.root.join("runs.jsonl")
    }

    fn index_path(&self) -> PathBuf {
        self.root.join("runs.index.json")
    }

    fn server_dir(&self) -> PathBuf {
        self.root.join("server-telemetry")
    }

    fn client_dir(&self) -> PathBuf {
        self.root.join("client-telemetry")
    }

    /// Appends a `BenchmarkRun` and updates the byte-offset index atomically.
    pub fn append_run(&self, run: &BenchmarkRun) -> Result<RunIndexEntry, String> {
        let mut line = serde_json::to_string(run).map_err(|e| format!("serialize run: {e}"))?;
        line.push('\n');
        let mut idx = self.load_or_rebuild_index()?;

        let runs_path = self.runs_path();
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&runs_path)
            .map_err(|e| format!("open {}: {e}", runs_path.display()))?;
        let offset = f
            .metadata()
            .map_err(|e| format!("stat {}: {e}", runs_path.display()))?
            .len();
        f.write_all(line.as_bytes())
            .map_err(|e| format!("write {}: {e}", runs_path.display()))?;
        let byte_len = line.len() as u64;

        let entry = RunIndexEntry {
            id: run.id.clone(),
            byte_offset: offset,
            byte_len,
            timestamp_ms: run.timestamp_ms,
            git_sha: run.git_sha.clone(),
            variant: run.variant,
            renderer: run.renderer,
            gpu: run.gpu.clone(),
            resolution: run.resolution.clone(),
            quality: run.quality.clone(),
            map: run.map.clone(),
            scenario: run.scenario.clone(),
            player_count: run.player_count,
        };
        idx.runs_file_len = offset + byte_len;
        idx.entries.push(entry.clone());
        self.write_index(&idx)?;
        Ok(entry)
    }

    /// Appends a live `ServerTelemetryFrame` into `<root>/server-telemetry/<map>/<UTC-day>.jsonl`.
    pub fn append_server_frame(&self, frame: &ServerTelemetryFrame) -> Result<PathBuf, String> {
        let safe_map = sanitize_segment(&frame.map);
        let dir = self.server_dir().join(safe_map);
        fs::create_dir_all(&dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
        let path = dir.join(format!("{}.jsonl", utc_day_from_ms(frame.timestamp_ms)));
        let mut line = serde_json::to_string(frame).map_err(|e| format!("serialize server frame: {e}"))?;
        line.push('\n');
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| format!("open {}: {e}", path.display()))?;
        f.write_all(line.as_bytes())
            .map_err(|e| format!("write {}: {e}", path.display()))?;
        Ok(path)
    }

    /// Appends a live `ClientTelemetryFrame` into `<root>/client-telemetry/<UTC-day>.jsonl`.
    pub fn append_client_frame(&self, frame: &ClientTelemetryFrame) -> Result<PathBuf, String> {
        let dir = self.client_dir();
        fs::create_dir_all(&dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
        let path = dir.join(format!("{}.jsonl", utc_day_from_ms(frame.timestamp_ms)));
        let mut line = serde_json::to_string(frame).map_err(|e| format!("serialize client frame: {e}"))?;
        line.push('\n');
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| format!("open {}: {e}", path.display()))?;
        f.write_all(line.as_bytes())
            .map_err(|e| format!("write {}: {e}", path.display()))?;
        Ok(path)
    }

    /// Queries indexed `BenchmarkRun` records, returning newest first up to `filter.limit`.
    pub fn query_runs(&self, filter: &RunFilter) -> Result<Vec<BenchmarkRun>, String> {
        let idx = self.load_or_rebuild_index()?;
        let mut matched: Vec<&RunIndexEntry> = idx.entries.iter().filter(|e| filter.matches(e)).collect();
        matched.sort_by(|a, b| b.timestamp_ms.cmp(&a.timestamp_ms));
        if let Some(limit) = filter.limit {
            matched.truncate(limit);
        }
        if matched.is_empty() {
            return Ok(Vec::new());
        }
        let runs_path = self.runs_path();
        let mut f = File::open(&runs_path).map_err(|e| format!("open {}: {e}", runs_path.display()))?;
        let mut out = Vec::with_capacity(matched.len());
        let mut buf = Vec::new();
        for e in matched {
            f.seek(SeekFrom::Start(e.byte_offset))
                .map_err(|err| format!("seek {}: {err}", runs_path.display()))?;
            buf.resize(e.byte_len as usize, 0);
            f.read_exact(&mut buf)
                .map_err(|err| format!("read {}: {err}", runs_path.display()))?;
            let run: BenchmarkRun =
                serde_json::from_slice(&buf).map_err(|err| format!("decode run '{}': {err}", e.id))?;
            out.push(run);
        }
        Ok(out)
    }

    /// Finds a single run by exact `id`.
    pub fn get_run(&self, id: &str) -> Result<Option<BenchmarkRun>, String> {
        let mut found = self.query_runs(&RunFilter {
            id: Some(id.to_string()),
            limit: Some(1),
            ..RunFilter::default()
        })?;
        Ok(found.pop())
    }

    /// Returns the newest `(Stock, Ours)` run pair for a scenario (optionally filtered by map & player count).
    pub fn latest_pair(
        &self,
        scenario: &str,
        map: Option<&str>,
        player_count: Option<u32>,
    ) -> Result<Option<(BenchmarkRun, BenchmarkRun)>, String> {
        let base = |variant| RunFilter {
            variant: Some(variant),
            scenario: Some(scenario.to_string()),
            map: map.map(str::to_string),
            player_count,
            limit: Some(1),
            ..RunFilter::default()
        };
        let mut stock = self.query_runs(&base(Variant::Stock))?;
        let mut ours = self.query_runs(&base(Variant::Ours))?;
        match (stock.pop(), ours.pop()) {
            (Some(s), Some(o)) => Ok(Some((s, o))),
            _ => Ok(None),
        }
    }

    /// Builds a sorted player-count scaling curve from stored runs for `(scenario, map, variant)`.
    pub fn scaling_curve(
        &self,
        scenario: &str,
        map: Option<&str>,
        variant: Variant,
    ) -> Result<Vec<ScalingPoint>, String> {
        let runs = self.query_runs(&RunFilter {
            variant: Some(variant),
            scenario: Some(scenario.to_string()),
            map: map.map(str::to_string),
            ..RunFilter::default()
        })?;
        // Keep the newest run per player_count (runs are already sorted newest-first).
        let mut seen = BTreeSet::new();
        let mut points = Vec::new();
        for r in runs {
            if !seen.insert(r.player_count) {
                continue;
            }
            points.push(ScalingPoint {
                player_count: r.player_count,
                variant: r.variant,
                achieved_hz: r.metrics.get(&MetricId::ServerTickAchievedHz).copied().unwrap_or(0.0),
                tick_mean_ms: r.metrics.get(&MetricId::ServerTickMeanMs).copied().unwrap_or(0.0),
                tick_p99_ms: r.metrics.get(&MetricId::ServerTickP99Ms).copied().unwrap_or(0.0),
                rss_mb: r.metrics.get(&MetricId::ServerRssMb).copied().unwrap_or(0.0),
                net_kbps_per_player: r.metrics.get(&MetricId::NetKbpsPerPlayer).copied().unwrap_or(0.0),
                cpu_pct: r.metrics.get(&MetricId::ServerCpuPct).copied().unwrap_or(0.0),
            });
        }
        points.sort_by_key(|p| p.player_count);
        Ok(points)
    }

    /// Queries stored `ServerTelemetryFrame` records, newest first.
    pub fn query_server_frames(
        &self,
        map: Option<&str>,
        since_ms: Option<u64>,
        until_ms: Option<u64>,
        limit: Option<usize>,
    ) -> Result<Vec<ServerTelemetryFrame>, String> {
        let base = self.server_dir();
        if !base.is_dir() {
            return Ok(Vec::new());
        }
        let mut files = Vec::new();
        if let Some(m) = map {
            collect_jsonl_files(&base.join(sanitize_segment(m)), &mut files);
        } else {
            collect_jsonl_files(&base, &mut files);
        }
        let mut out = Vec::new();
        for path in files {
            let Ok(f) = File::open(&path) else { continue };
            for line in BufReader::new(f).lines().map_while(Result::ok) {
                let t = line.trim();
                if t.is_empty() {
                    continue;
                }
                let Ok(frame) = serde_json::from_str::<ServerTelemetryFrame>(t) else {
                    continue;
                };
                if since_ms.is_some_and(|s| frame.timestamp_ms < s) {
                    continue;
                }
                if until_ms.is_some_and(|u| frame.timestamp_ms > u) {
                    continue;
                }
                out.push(frame);
            }
        }
        out.sort_by(|a, b| b.timestamp_ms.cmp(&a.timestamp_ms));
        if let Some(n) = limit {
            out.truncate(n);
        }
        Ok(out)
    }

    /// Ingests a single JSON object file or JSONL stream of runs / server frames / client frames.
    pub fn ingest_file(&self, path: &Path) -> Result<IngestReport, String> {
        let raw = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let trimmed = raw.trim();
        let mut report = IngestReport::default();
        if trimmed.is_empty() {
            return Ok(report);
        }
        // Try parsing whole document first (handles pretty-printed single JSON files like telemetry-latest.json).
        if trimmed.starts_with('{') && serde_json::from_str::<serde_json::Value>(trimmed).is_ok() {
            self.ingest_json_record(trimmed, &mut report)?;
            return Ok(report);
        }
        for line in raw.lines() {
            let t = line.trim();
            if t.is_empty() {
                continue;
            }
            self.ingest_json_record(t, &mut report)?;
        }
        Ok(report)
    }

    fn ingest_json_record(&self, raw: &str, report: &mut IngestReport) -> Result<(), String> {
        let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) else {
            report.skipped_lines += 1;
            return Ok(());
        };
        let Some(obj) = val.as_object() else {
            report.skipped_lines += 1;
            return Ok(());
        };
        if obj.contains_key("scenario") && obj.contains_key("variant") && obj.contains_key("metrics") {
            match serde_json::from_value::<BenchmarkRun>(val) {
                Ok(run) => {
                    self.append_run(&run)?;
                    report.runs_ingested += 1;
                }
                Err(_) => report.skipped_lines += 1,
            }
        } else if obj.contains_key("tick") && obj.contains_key("world") && obj.contains_key("process") {
            match serde_json::from_value::<ServerTelemetryFrame>(val) {
                Ok(frame) => {
                    self.append_server_frame(&frame)?;
                    report.server_frames_ingested += 1;
                }
                Err(_) => report.skipped_lines += 1,
            }
        } else if obj.contains_key("pacing") && obj.contains_key("renderer") && obj.contains_key("gpu_name") {
            match serde_json::from_value::<ClientTelemetryFrame>(val) {
                Ok(frame) => {
                    self.append_client_frame(&frame)?;
                    report.client_frames_ingested += 1;
                }
                Err(_) => report.skipped_lines += 1,
            }
        } else {
            report.skipped_lines += 1;
        }
        Ok(())
    }

    /// Returns a high-level inventory of everything stored in this directory.
    pub fn summary(&self) -> Result<StoreSummary, String> {
        let idx = self.load_or_rebuild_index()?;
        let mut maps = BTreeSet::new();
        let mut scenarios = BTreeSet::new();
        let mut stock_runs = 0usize;
        let mut ours_runs = 0usize;
        let mut latest_run_ms: Option<u64> = None;

        for e in &idx.entries {
            maps.insert(e.map.clone());
            scenarios.insert(e.scenario.clone());
            match e.variant {
                Variant::Stock => stock_runs += 1,
                Variant::Ours => ours_runs += 1,
            }
            latest_run_ms = Some(latest_run_ms.map_or(e.timestamp_ms, |cur| cur.max(e.timestamp_ms)));
        }

        let mut server_files = Vec::new();
        collect_jsonl_files(&self.server_dir(), &mut server_files);
        let server_frames = count_nonempty_lines(&server_files);
        if let Ok(entries) = fs::read_dir(self.server_dir()) {
            for ent in entries.flatten() {
                if ent.path().is_dir()
                    && let Some(name) = ent.file_name().to_str()
                {
                    maps.insert(name.to_string());
                }
            }
        }

        let mut client_files = Vec::new();
        collect_jsonl_files(&self.client_dir(), &mut client_files);
        let client_frames = count_nonempty_lines(&client_files);

        Ok(StoreSummary {
            store_dir: self.root.display().to_string(),
            total_runs: idx.entries.len(),
            stock_runs,
            ours_runs,
            server_frames,
            client_frames,
            maps: maps.into_iter().collect(),
            scenarios: scenarios.into_iter().collect(),
            latest_run_ms,
        })
    }

    fn load_or_rebuild_index(&self) -> Result<RunsIndexFile, String> {
        let runs_path = self.runs_path();
        let file_len = fs::metadata(&runs_path).map(|m| m.len()).unwrap_or(0);
        if file_len == 0 {
            return Ok(RunsIndexFile::default());
        }
        let idx_path = self.index_path();
        if let Ok(raw) = fs::read_to_string(&idx_path)
            && let Ok(parsed) = serde_json::from_str::<RunsIndexFile>(&raw)
            && parsed.runs_file_len == file_len
        {
            return Ok(parsed);
        }
        let rebuilt = rebuild_index(&runs_path, file_len)?;
        self.write_index(&rebuilt)?;
        Ok(rebuilt)
    }

    fn write_index(&self, idx: &RunsIndexFile) -> Result<(), String> {
        let body = serde_json::to_string_pretty(idx).map_err(|e| format!("serialize index: {e}"))?;
        let path = self.index_path();
        let tmp = path.with_file_name(format!(".runs.index.json.tmp.{}", std::process::id()));
        fs::write(&tmp, body).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        fs::rename(&tmp, &path).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("rename {} -> {}: {e}", tmp.display(), path.display())
        })
    }
}

fn rebuild_index(runs_path: &Path, file_len: u64) -> Result<RunsIndexFile, String> {
    let f = File::open(runs_path).map_err(|e| format!("open {}: {e}", runs_path.display()))?;
    let mut reader = BufReader::new(f);
    let mut entries = Vec::new();
    let mut offset = 0u64;
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| format!("read {}: {e}", runs_path.display()))?;
        if n == 0 {
            break;
        }
        let t = line.trim();
        if !t.is_empty()
            && let Ok(run) = serde_json::from_str::<BenchmarkRun>(t)
        {
            entries.push(RunIndexEntry {
                id: run.id,
                byte_offset: offset,
                byte_len: n as u64,
                timestamp_ms: run.timestamp_ms,
                git_sha: run.git_sha,
                variant: run.variant,
                renderer: run.renderer,
                gpu: run.gpu,
                resolution: run.resolution,
                quality: run.quality,
                map: run.map,
                scenario: run.scenario,
                player_count: run.player_count,
            });
        }
        offset += n as u64;
    }
    Ok(RunsIndexFile {
        runs_file_len: file_len,
        entries,
    })
}

fn sanitize_segment(s: &str) -> String {
    let out: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if out.is_empty() { "unknown".into() } else { out }
}

fn collect_jsonl_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_jsonl_files(&p, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some("jsonl") {
            out.push(p);
        }
    }
}

fn count_nonempty_lines(files: &[PathBuf]) -> usize {
    let mut total = 0usize;
    for path in files {
        let Ok(f) = File::open(path) else { continue };
        for line in BufReader::new(f).lines().map_while(Result::ok) {
            if !line.trim().is_empty() {
                total += 1;
            }
        }
    }
    total
}
