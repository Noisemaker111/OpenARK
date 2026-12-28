//! Turn one install's new diag lines, app trail lines and crash files into report events.
//!
//! Sources (all local, read after the fact, never touching the running game):
//! - `Win64/ark-render-diag.jsonl` from a byte cursor (only lines written since the last
//!   collection, and never lines from before the player opted in),
//! - `%LOCALAPPDATA%\OpenARK\app.log` from a byte cursor (app steps, errors, UI freezes),
//! - UE4 crash files in `Saved/Logs` (`game_watch::crash`), reported once per crash after the
//!   slow crashstack has landed (or [`crash::PAIR_WINDOW`] passed).
//!
//! Only allow-listed fields are copied; free text (`msg`) is scrubbed later by
//! `DiagReport::sanitize`. Events carry exact UTC `ts` when emitted by the payload (or relative
//! `t_ms` anchored to collection time for older payloads).

use super::queue::StageWatch;
use crate::game_watch::{crash, events::parse_join_snapshot_from_diag, DIAG_LOG};
use ark_contracts::diag_report::DiagEvent;
use ark_contracts::join::{
    to_diag_event, FailureKind, JoinSnapshot, JoinStage, StuckReason, DIAG_KIND_JOIN_PROGRESS, DIAG_KIND_JOIN_STAGE,
};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Never read more than this much new diag per collection (a runaway log stays cheap).
pub const MAX_READ_BYTES: u64 = 8 << 20;
const HITCH_BIG_MS: f64 = 100.0;
const FREEZE_MS: f64 = 500.0;
const LONG_HITCH_MS: f64 = 2_000.0;
/// pdbscan answers in ~0.2 s from its index; this runs off the UI thread.
const SYMBOL_BUDGET: Duration = Duration::from_secs(10);
/// Report mods stalled after this many seconds without progress while ARK runs.
pub const MODS_STALLED_SECS: u64 = 45;
/// Report a pending join stage stuck after this many seconds without advancing while ARK runs.
pub const STAGE_STUCK_SECS: u64 = 90;
/// Minimum repeat interval for ongoing stuck/stalled alerts.
const STUCK_REPEAT_SECS: u64 = 120;

/// Numeric `stream_stats` fields worth sending (matching `prefetch.rs`, <= MAX_STATS=24).
const STREAM_STATS: &[&str] = &[
    "wire_fetched_bytes", "raw_fetched_bytes", "raw_served_bytes", "files_opened", "unique_files",
    "hit_rate_pct", "l1_hits", "l2_hits", "net_misses", "l2_bytes", "l2_fs_bytes",
    "read_net_ms", "read_disk_ms", "read_decode_ms", "p50_us", "p95_us", "max_us",
    "chunk_gets", "chunk_get_failures", "chunk_net_bytes", "chunk_p95_ms", "catalog_wire_bytes",
];

const MILESTONE_KEYS: &[&str] = &[
    "query_ms", "update_ms", "modsync_ms", "connect_ms", "steam_ticket_ms",
    "load_mods_ms", "load_map_ms", "spawn_ms", "total_ms",
];

const PENDING_STAGES: &[&str] = &[
    "querying", "updating_patch", "downloading_mods", "connecting", "steam_ticket",
    "loading_mods", "loading_map", "spawning",
];

/// True when a [`DiagEvent`] from the typed Stage 115 join contract represents a `stuck`,
/// `failed`, or `crashed` condition that must flush immediately instead of waiting 60 s.
pub fn is_join_event_urgent(e: &DiagEvent) -> bool {
    if e.is_urgent() {
        return true;
    }
    if e.kind != DIAG_KIND_JOIN_STAGE {
        return false;
    }
    let Some(detail) = e.detail.as_deref() else { return false };
    if matches!(detail, "stuck" | "failed" | "crashed") {
        return true;
    }
    let Some((lhs, rhs)) = detail.split_once(':') else { return false };
    if matches!(lhs, "failed" | "crashed") {
        return true;
    }
    const URGENT_REASONS: &[&str] = &[
        StuckReason::WaitingOnUserOrOwnership.as_str(),
        StuckReason::NetworkStalled.as_str(),
        StuckReason::PayloadNotLoaded.as_str(),
        StuckReason::ThreadBlocked.as_str(),
        StuckReason::A2sNoReply.as_str(),
        StuckReason::ModDownloadStalled.as_str(),
        StuckReason::HandshakeTimeout.as_str(),
        StuckReason::LoadStalled.as_str(),
        StuckReason::SpawnStalled.as_str(),
        FailureKind::InvalidPassword.as_str(),
        FailureKind::RemovedFromFriends.as_str(),
        FailureKind::ServerFull.as_str(),
        FailureKind::ModMismatch.as_str(),
        FailureKind::ModSyncFailed.as_str(),
        FailureKind::ServerUnreachable.as_str(),
        FailureKind::ConnectionTimeout.as_str(),
        FailureKind::ConnectionLost.as_str(),
        FailureKind::OutdatedClient.as_str(),
        FailureKind::LoadFailed.as_str(),
        FailureKind::PayloadError.as_str(),
        FailureKind::TinySetupFailed.as_str(),
        FailureKind::ProcessExited.as_str(),
        FailureKind::GameCrashed.as_str(),
        FailureKind::Cancelled.as_str(),
        FailureKind::Unknown.as_str(),
    ];
    URGENT_REASONS.contains(&rhs)
}

#[derive(Debug)]
struct StreamStage {
    milestone: String,
    at: u64,
    map: Option<String>,
    stats: BTreeMap<String, f64>,
}

/// Summary of one batch window of diag lines.
#[derive(Debug, Default)]
pub struct Window {
    pub events: Vec<DiagEvent>,
    pub map: Option<String>,
    pub payload_version: Option<u64>,
    pub exe_base: Option<u64>,
    hitches: u64,
    hitch_at: u64,
    hitch_max: f64,
    hitch_sum: f64,
    hitch_big: u64,
    freezes: u64,
    long_hitches: u64,
    worst_bottleneck: Option<String>,
    worst_frames: Vec<String>,
    frame_sum: f64,
    heartbeats: u64,
    streams: Vec<StreamStage>,
    // Running join/mods/stream context (seeded from StageWatch and updated as lines arrive).
    stage: String,
    join_started_at: u64,
    stage_entered_at: u64,
    last_progress_at: u64,
    mods_active: bool,
    mods_ready: u64,
    mods_total: u64,
    mods_mb: u64,
    last_bytes_read: u64,
    last_stream_wire: u64,
    last_stream_rate_bps: u64,
    last_stream_at: u64,
    last_mod_emit: Option<(u64, u64)>,
}

impl Window {
    /// Seed running context from the previous tick's [`StageWatch`] so a failure or stuck check
    /// in a later window still knows the active stage, elapsed time, bytes read and mods state.
    pub fn seed_from_watch(&mut self, w: &StageWatch) {
        if self.map.is_none() {
            self.map = w.map.clone();
        }
        self.stage = w.stage.clone();
        self.join_started_at = w.join_started_at;
        self.stage_entered_at = w.entered_at;
        self.last_progress_at = w.last_progress_at;
        self.mods_active = w.mods_active;
        self.mods_ready = w.mods_ready;
        self.mods_total = w.mods_total;
        self.mods_mb = w.mods_mb;
        self.last_bytes_read = w.last_bytes_read;
        self.last_stream_wire = w.last_stream_wire;
        self.last_stream_rate_bps = w.last_stream_rate_bps;
    }

    /// Persist updated join/mods/stream context back to [`StageWatch`].
    pub fn update_watch(&self, w: &mut StageWatch) {
        if w.stage != self.stage {
            w.stuck_reported_at = 0;
        }
        w.stage = self.stage.clone();
        w.map = self.map.clone();
        w.join_started_at = self.join_started_at;
        w.entered_at = self.stage_entered_at;
        w.last_progress_at = self.last_progress_at;
        if !self.mods_active {
            w.mods_stalled_at = 0;
        }
        w.mods_active = self.mods_active;
        w.mods_ready = self.mods_ready;
        w.mods_total = self.mods_total;
        w.mods_mb = self.mods_mb;
        w.last_bytes_read = self.last_bytes_read;
        w.last_stream_wire = self.last_stream_wire;
        w.last_stream_rate_bps = self.last_stream_rate_bps;
    }

    /// Fold parsed diag lines in order; uses each line's UTC `ts` when present, else anchors
    /// `t_ms` relative to `now`.
    pub fn feed(&mut self, lines: &[Value], now: u64) {
        let max_t_ms = lines.iter().filter_map(|v| v["t_ms"].as_u64()).max();
        for ev in lines {
            let at = event_unix(ev, max_t_ms, now);
            self.apply(ev, at);
        }
    }

    fn set_stage(&mut self, stage: &str, at: u64) {
        let is_pending = PENDING_STAGES.contains(&stage);
        let was_pending = PENDING_STAGES.contains(&self.stage.as_str());
        if is_pending && !was_pending {
            self.join_started_at = at;
        }
        if self.stage != stage {
            self.stage = stage.to_string();
            self.stage_entered_at = at;
        }
        self.last_progress_at = at;
        if !is_pending {
            self.mods_active = false;
        }
    }

    fn mods_state_label(&self) -> String {
        if self.mods_active {
            format!("downloading {}/{} ({} MB)", self.mods_ready, self.mods_total, self.mods_mb)
        } else if self.mods_total > 0 {
            if self.mods_ready >= self.mods_total {
                format!("{}/{} ready", self.mods_ready, self.mods_total)
            } else {
                format!("{}/{} ({} MB)", self.mods_ready, self.mods_total, self.mods_mb)
            }
        } else {
            "none".to_string()
        }
    }

    fn push_join_failure(&mut self, ev: &Value, ty: &str, reason: &str, at: u64) {
        let stage = ev["stage"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| (!self.stage.is_empty()).then_some(self.stage.as_str()))
            .unwrap_or("unknown");
        let elapsed_ms = ev["elapsed_ms"]
            .as_u64()
            .or_else(|| (self.join_started_at > 0).then(|| at.saturating_sub(self.join_started_at) * 1000))
            .unwrap_or(0);
        let stage_ms = ev["stage_ms"]
            .as_u64()
            .or_else(|| (self.stage_entered_at > 0).then(|| at.saturating_sub(self.stage_entered_at) * 1000))
            .unwrap_or(0);
        let bytes_read = ev["bytes_read"].as_u64().unwrap_or(self.last_bytes_read);
        let stream_wire = ev["stream_wire_bytes"].as_u64().unwrap_or(self.last_stream_wire);
        let rate_bps = ev["stream_rate_bps"].as_u64().unwrap_or(self.last_stream_rate_bps);
        let mods_state = ev["mods_state"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| self.mods_state_label());
        let mods_ready = ev["mods_ready"].as_u64().unwrap_or(self.mods_ready);
        let mods_total = ev["mods_total"].as_u64().unwrap_or(self.mods_total);
        let mods_mb = ev["mods_mb"].as_u64().unwrap_or(self.mods_mb);

        let clean_reason = reason.trim();
        let summary = format!(
            "Join failed ({ty}) at {stage} after {:.1}s: {clean_reason} [read {:.1} MB, stream {:.2} MB/s, mods {mods_state}]",
            elapsed_ms as f64 / 1000.0,
            bytes_read as f64 / 1_048_576.0,
            rate_bps as f64 / 1_048_576.0,
        );
        let mut e = DiagEvent::new("join_failure", at, summary);
        e.detail = Some(ty.to_string());
        e.map = self.map.clone();
        e.stats.insert("elapsed_ms".into(), elapsed_ms as f64);
        e.stats.insert("stage_ms".into(), stage_ms as f64);
        e.stats.insert("bytes_read".into(), bytes_read as f64);
        e.stats.insert("stream_wire_bytes".into(), stream_wire as f64);
        e.stats.insert("stream_rate_bps".into(), rate_bps as f64);
        e.stats.insert("mods_ready".into(), mods_ready as f64);
        e.stats.insert("mods_total".into(), mods_total as f64);
        e.stats.insert("mods_mb".into(), mods_mb as f64);
        if let Some(code) = ev["code"].as_f64() {
            e.stats.insert("code".into(), code);
        }
        for &k in MILESTONE_KEYS {
            if let Some(v) = ev[k].as_f64() {
                e.stats.insert(k.into(), v);
            }
        }
        self.events.push(e);
        self.set_stage("failed", at);
    }

    fn apply(&mut self, ev: &Value, at: u64) {
        let kind = ev["kind"].as_str().unwrap_or("");
        let msg = ev["msg"].as_str().unwrap_or("").trim();
        let num = |k: &str| ev[k].as_f64();
        if let Some(m) = ev["map"].as_str().map(clean_map).filter(|m| !m.is_empty()) {
            self.map = Some(m);
        }
        match kind {
            "travel_failure" | "net_failure" => {
                let ty = ev["type"].as_str().unwrap_or(kind).trim();
                let reason = ev["reason"].as_str().filter(|s| !s.trim().is_empty()).unwrap_or(msg);
                self.push_join_failure(ev, ty, reason, at);
            }
            "steam_ticket_failed" => {
                self.push_join_failure(ev, "SteamTicketFailed", msg, at);
            }
            "ui_dialog" => {
                let dkind = ev["dialog"]["kind"].as_str().unwrap_or("");
                let title = ev["dialog"]["title"].as_str().unwrap_or("").trim();
                let body = ev["dialog"]["message"].as_str().unwrap_or("").trim();
                let text = format!("{title} {body}").trim().to_string();
                match dkind {
                    "error" | "mod_mismatch" => {
                        let shown = if text.is_empty() { dkind.to_string() } else { text };
                        self.push_join_failure(ev, dkind, &shown, at);
                    }
                    "password" => {
                        let mut e = DiagEvent::new("join_stage", at, format!("password dialog: {text}"));
                        e.detail = Some("password_dialog".into());
                        e.map = self.map.clone();
                        self.events.push(e);
                    }
                    _ => {}
                }
            }
            "payload_refused" | "payload_rollback" | "payload_none" | "self_update_failed" | "exception" | "exit_requested" => {
                let mut e = DiagEvent::new("payload_error", at, format!("{kind}: {msg}"));
                e.detail = Some(kind.to_string());
                e.map = self.map.clone();
                if let Some(w) = num("wanted") {
                    e.stats.insert("wanted".into(), w);
                }
                self.events.push(e);
            }
            "modsync_failed" | "livemods_failed" => {
                self.mods_active = false;
                let mut e = DiagEvent::new("mods_failed", at, msg.to_string());
                e.detail = Some(kind.to_string());
                e.map = self.map.clone();
                self.events.push(e);
            }
            "stream_failed" => {
                let mut e = DiagEvent::new("stream_failed", at, msg.to_string());
                e.detail = ev["origin"].as_str().map(str::to_string);
                e.map = self.map.clone();
                self.events.push(e);
            }
            DIAG_KIND_JOIN_STAGE | DIAG_KIND_JOIN_PROGRESS => {
                if let Some(snap) = parse_join_snapshot_from_diag(ev) {
                    if let Some(m) = snap
                        .map
                        .as_deref()
                        .map(clean_map)
                        .filter(|m| !m.is_empty())
                    {
                        self.map = Some(m);
                    }
                    self.payload_version = snap.payload_version.or(self.payload_version);
                    self.last_bytes_read = self.last_bytes_read.max(snap.progress.bytes_done);
                    if snap.progress.read_bps > 0 {
                        self.last_stream_rate_bps = snap.progress.read_bps;
                    }
                    if let Some(m) = &snap.mods {
                        self.mods_ready = m.ready as u64;
                        self.mods_total = m.total as u64;
                        self.mods_active = snap.stage == JoinStage::SyncMods && m.ready < m.total;
                    }
                    self.set_stage(snap.stage.as_str(), at);
                    self.events.push(to_diag_event(&snap, kind, at));
                    return;
                }
                if kind == DIAG_KIND_JOIN_PROGRESS {
                    return;
                }
                let stage = ev["stage"].as_str().unwrap_or("unknown");
                if let Some(b) = ev["bytes_read"].as_u64() {
                    self.last_bytes_read = self.last_bytes_read.max(b);
                }
                if let Some(w) = ev["stream_wire_bytes"].as_u64() {
                    self.last_stream_wire = self.last_stream_wire.max(w);
                }
                if let Some(r) = ev["stream_rate_bps"].as_u64() {
                    self.last_stream_rate_bps = r;
                }
                if let Some(r) = ev["mods_ready"].as_u64() {
                    self.mods_ready = r;
                }
                if let Some(t) = ev["mods_total"].as_u64().filter(|&t| t > 0) {
                    self.mods_total = t;
                }
                if let Some(mb) = ev["mods_mb"].as_u64() {
                    self.mods_mb = mb;
                }
                let pending = ev["pending"].as_bool().unwrap_or(false);
                if !pending {
                    self.set_stage(stage, at);
                } else if self.stage != stage {
                    self.set_stage(stage, at);
                }
                let summary = if msg.is_empty() { stage.to_string() } else { msg.to_string() };
                let mut e = DiagEvent::new("join_stage", at, summary);
                e.detail = Some(stage.to_string());
                e.map = self.map.clone();
                for k in [
                    "elapsed_ms", "prev_ms", "stage_ms", "bytes_read", "stream_wire_bytes",
                    "stream_rate_bps", "mods_ready", "mods_total", "mods_mb",
                ] {
                    if let Some(v) = num(k) {
                        e.stats.insert(k.into(), v);
                    }
                }
                if pending {
                    e.stats.insert("pending".into(), 1.0);
                }
                for &k in MILESTONE_KEYS {
                    if let Some(v) = num(k) {
                        e.stats.insert(k.into(), v);
                    }
                }
                self.events.push(e);
            }
            "boot" | "payload_boot" => {
                self.exe_base = ev["exe_base"].as_u64().filter(|b| *b != 0).or(self.exe_base);
                self.payload_version = ev["payload_version"].as_u64().or(self.payload_version);
                self.set_stage(kind, at);
                let mut e = DiagEvent::new("join_stage", at, if msg.is_empty() { kind.to_string() } else { msg.to_string() });
                e.detail = Some(kind.to_string());
                if let Some(v) = self.payload_version {
                    e.stats.insert("payload_version".into(), v as f64);
                }
                self.events.push(e);
            }
            "payload_loaded" | "payload_hotswapped" | "payload_local_swap" => {
                self.payload_version = ev["version"].as_u64().or_else(|| ev["active_version"].as_u64()).or(self.payload_version);
                let mut e = DiagEvent::new(
                    "join_stage",
                    at,
                    if msg.is_empty() {
                        format!("{kind} v{}", self.payload_version.unwrap_or(0))
                    } else {
                        msg.to_string()
                    },
                );
                e.detail = Some(kind.to_string());
                e.map = self.map.clone();
                if let Some(v) = self.payload_version {
                    e.stats.insert("version".into(), v as f64);
                }
                self.events.push(e);
            }
            "payload_offline" => {
                self.payload_version = ev["version"].as_u64().or_else(|| ev["active_version"].as_u64()).or(self.payload_version);
                self.set_stage("closed", at);
            }
            "join" | "arkjoin_ipc" => {
                self.set_stage("connecting", at);
                let mut e = DiagEvent::new("join_stage", at, if msg.is_empty() { "connecting".into() } else { msg.to_string() });
                e.detail = Some("connecting".into());
                e.map = self.map.clone();
                self.events.push(e);
            }
            "steam_ticket" => {
                self.set_stage("steam_ticket", at);
                let mut e = DiagEvent::new("join_stage", at, if msg.is_empty() { "steam_ticket".into() } else { msg.to_string() });
                e.detail = Some("steam_ticket".into());
                e.map = self.map.clone();
                if let Some(ms) = num("ms") {
                    e.stats.insert("ms".into(), ms);
                }
                self.events.push(e);
            }
            "world_connected" => {
                self.set_stage("in_world", at);
                let map_label = self.map.as_deref().unwrap_or("world");
                let mut e = DiagEvent::new("join_stage", at, format!("connected to {map_label}"));
                e.detail = Some("in_world".into());
                e.map = self.map.clone();
                self.events.push(e);
            }
            "world_disconnected" => {
                self.set_stage("disconnected", at);
                let reason = ev["reason"].as_str().unwrap_or(msg);
                let mut e = DiagEvent::new("join_stage", at, format!("disconnected: {reason}"));
                e.detail = Some("disconnected".into());
                e.map = self.map.clone();
                self.events.push(e);
            }
            "ui_screen" => {
                let screen = ev["screen"].as_str().unwrap_or("");
                if matches!(screen, "main_menu" | "loading" | "world" | "character_create" | "respawn") {
                    if screen == "loading" {
                        self.set_stage("loading_map", at);
                    } else if screen == "main_menu" && !PENDING_STAGES.contains(&self.stage.as_str()) {
                        self.set_stage("main_menu", at);
                    }
                    let from = ev["from"].as_str().unwrap_or("");
                    let summary = if from.is_empty() {
                        format!("screen {screen}")
                    } else {
                        format!("screen {from} -> {screen}")
                    };
                    let mut e = DiagEvent::new("join_stage", at, summary);
                    e.detail = Some(screen.to_string());
                    e.map = self.map.clone();
                    self.events.push(e);
                }
            }
            "modsync_start" => {
                let total = msg.split(',').filter(|s| s.trim().parse::<u64>().is_ok()).count() as u64;
                self.mods_active = true;
                self.mods_ready = 0;
                self.mods_total = total;
                self.mods_mb = 0;
                self.last_mod_emit = None;
                self.set_stage("downloading_mods", at);
                let mut e = DiagEvent::new("mods_progress", at, format!("mods start ({total}): {msg}"));
                e.detail = Some("start".into());
                e.map = self.map.clone();
                e.stats.insert("ready".into(), 0.0);
                e.stats.insert("total".into(), total as f64);
                self.events.push(e);
            }
            "modsync_progress" => {
                let ready = ev["ready"]
                    .as_u64()
                    .or_else(|| msg.split_whitespace().next()?.split_once('/')?.0.parse().ok())
                    .unwrap_or(self.mods_ready);
                let total = ev["total"]
                    .as_u64()
                    .or_else(|| msg.split_whitespace().next()?.split_once('/')?.1.parse().ok())
                    .unwrap_or(self.mods_total);
                let mb = ev["mb"].as_u64().unwrap_or(self.mods_mb);
                self.mods_active = true;
                self.mods_ready = ready;
                self.mods_total = total;
                self.mods_mb = mb;
                self.last_progress_at = at;
                // Coalesce high-frequency progress lines when ready count is unchanged and <10 MB moved.
                let noisy = self.last_mod_emit.is_some_and(|(pr, pmb)| pr == ready && mb.saturating_sub(pmb) < 10);
                if !noisy {
                    self.last_mod_emit = Some((ready, mb));
                    let mut e = DiagEvent::new("mods_progress", at, msg.to_string());
                    e.detail = Some("progress".into());
                    e.map = self.map.clone();
                    e.stats.insert("ready".into(), ready as f64);
                    if total > 0 {
                        e.stats.insert("total".into(), total as f64);
                    }
                    e.stats.insert("mb".into(), mb as f64);
                    self.events.push(e);
                }
            }
            "modsync_ready" => {
                self.mods_active = false;
                if self.mods_total > 0 {
                    self.mods_ready = self.mods_total;
                }
                self.last_progress_at = at;
                let mut e = DiagEvent::new("mods_progress", at, msg.to_string());
                e.detail = Some("ready".into());
                e.map = self.map.clone();
                if let Some(secs) = num("seconds") {
                    e.stats.insert("seconds".into(), secs);
                }
                if self.mods_total > 0 {
                    e.stats.insert("ready".into(), self.mods_ready as f64);
                    e.stats.insert("total".into(), self.mods_total as f64);
                }
                self.events.push(e);
            }
            "livemods_get" | "livemods_mounted" | "livemods_reconnect" => {
                let mut e = DiagEvent::new("mods_progress", at, format!("{kind}: {msg}"));
                e.detail = Some(kind.to_string());
                e.map = self.map.clone();
                if let Some(ms) = num("ms") {
                    e.stats.insert("ms".into(), ms);
                }
                self.events.push(e);
            }
            "hitch" => {
                let ms = num("frame_ms").unwrap_or(0.0);
                self.hitches += 1;
                self.hitch_sum += ms;
                self.hitch_big += u64::from(ms >= HITCH_BIG_MS);
                self.freezes += u64::from(ms >= FREEZE_MS);
                self.long_hitches += u64::from(ms >= LONG_HITCH_MS);
                if ms >= self.hitch_max {
                    self.hitch_max = ms;
                    self.hitch_at = at;
                    if let Some(b) = ev["bottleneck"].as_str().filter(|s| !s.is_empty()) {
                        self.worst_bottleneck = Some(b.to_string());
                    }
                    if ms >= LONG_HITCH_MS {
                        let chains = ev["gt_chains"].as_array().or_else(|| ev["top_gt"].as_array());
                        self.worst_frames = chains
                            .into_iter()
                            .flatten()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .take(6)
                            .collect();
                    }
                }
            }
            "heartbeat" => {
                if let Some(ms) = num("frame_ms") {
                    self.frame_sum += ms;
                    self.heartbeats += 1;
                }
            }
            "stream_stats" => {
                let stats: BTreeMap<String, f64> =
                    STREAM_STATS.iter().filter_map(|k| Some((k.to_string(), num(k)?))).collect();
                let milestone = ev["milestone"].as_str().unwrap_or("").to_string();
                if let Some(served) = ev["raw_served_bytes"].as_u64() {
                    self.last_bytes_read = self.last_bytes_read.max(served);
                }
                if let Some(wire) = ev["wire_fetched_bytes"].as_u64() {
                    if self.last_stream_at > 0 && at > self.last_stream_at && wire >= self.last_stream_wire {
                        self.last_stream_rate_bps = (wire - self.last_stream_wire) / (at - self.last_stream_at);
                    }
                    self.last_stream_wire = wire;
                    self.last_stream_at = at;
                }
                if let Some(existing) = self.streams.iter_mut().find(|s| s.milestone == milestone) {
                    existing.at = at;
                    existing.map = self.map.clone();
                    existing.stats = stats;
                } else {
                    self.streams.push(StreamStage { milestone, at, map: self.map.clone(), stats });
                }
            }
            _ => {}
        }
    }

    /// Close the window: append the hitch summary and one stream summary per stage.
    /// Empty windows (or heartbeats alone with no hitches/events) give no events.
    pub fn finish(mut self, now: u64) -> Window {
        if self.hitches > 0 {
            let at = if self.hitch_at > 0 { self.hitch_at } else { now };
            let mut summary = format!("{} hitches, worst {:.0} ms", self.hitches, self.hitch_max);
            if let Some(first) = self.worst_frames.first() {
                summary.push_str(&format!(" ({first})"));
            }
            let mut e = DiagEvent::new("hitches", at, summary);
            e.detail = self.worst_bottleneck.clone();
            e.map = self.map.clone();
            e.frames = self.worst_frames.clone();
            let mut put = |k: &str, v: f64| {
                e.stats.insert(k.into(), (v * 10.0).round() / 10.0);
            };
            put("count", self.hitches as f64);
            put("max_ms", self.hitch_max);
            put("over_100ms", self.hitch_big as f64);
            put("over_500ms", self.freezes as f64);
            if self.long_hitches > 0 {
                put("over_2000ms", self.long_hitches as f64);
            }
            put("mean_ms", self.hitch_sum / self.hitches as f64);
            if self.heartbeats > 0 {
                put("avg_frame_ms", self.frame_sum / self.heartbeats as f64);
                put("minutes", self.heartbeats as f64 / 6.0);
            }
            self.events.push(e);
        }
        for s in std::mem::take(&mut self.streams) {
            if !s.stats.values().any(|v| *v != 0.0) {
                continue;
            }
            let wire_mb = s.stats.get("wire_fetched_bytes").copied().unwrap_or(0.0) / 1_048_576.0;
            let served_mb = s.stats.get("raw_served_bytes").copied().unwrap_or(0.0) / 1_048_576.0;
            let files = s.stats.get("files_opened").copied().unwrap_or(0.0) as u64;
            let summary = if served_mb > 0.0 {
                let hit = s.stats.get("hit_rate_pct").copied().unwrap_or(0.0);
                if s.milestone.is_empty() {
                    format!("streamed {wire_mb:.1} MB wire ({served_mb:.1} MB served, {files} files, {hit:.0}% hit)")
                } else {
                    format!("{}: streamed {wire_mb:.1} MB wire ({served_mb:.1} MB served, {files} files, {hit:.0}% hit)", s.milestone)
                }
            } else if s.milestone.is_empty() {
                format!("streamed {wire_mb:.1} MB")
            } else {
                format!("{}: streamed {wire_mb:.1} MB ({files} files)", s.milestone)
            };
            let mut e = DiagEvent::new("stream", s.at, summary);
            e.detail = (!s.milestone.is_empty()).then_some(s.milestone);
            e.map = s.map.or_else(|| self.map.clone());
            e.stats = s.stats;
            self.events.push(e);
        }
        self.events.sort_by_key(|e| e.at);
        self
    }
}

/// Check if an install's active join stage or mod download has been stuck while ARK runs.
pub fn check_stuck(w: &mut StageWatch, ark_running: bool, now: u64) -> Vec<DiagEvent> {
    if !ark_running {
        return Vec::new();
    }
    let mut out = Vec::new();
    if w.mods_active && w.last_progress_at > 0 {
        let stalled_s = now.saturating_sub(w.last_progress_at);
        if stalled_s >= MODS_STALLED_SECS && now.saturating_sub(w.mods_stalled_at) >= STUCK_REPEAT_SECS {
            w.mods_stalled_at = now;
            let mut e = DiagEvent::new(
                "mods_progress",
                now,
                format!("mods stalled at {}/{} ({} MB) for {stalled_s}s", w.mods_ready, w.mods_total, w.mods_mb),
            );
            e.detail = Some("stalled".into());
            e.map = w.map.clone();
            e.stats.insert("ready".into(), w.mods_ready as f64);
            e.stats.insert("total".into(), w.mods_total as f64);
            e.stats.insert("mb".into(), w.mods_mb as f64);
            e.stats.insert("stalled_secs".into(), stalled_s as f64);
            out.push(e);
        }
    }
    if PENDING_STAGES.contains(&w.stage.as_str()) && w.entered_at > 0 {
        let stuck_s = now.saturating_sub(w.entered_at);
        if stuck_s >= STAGE_STUCK_SECS && now.saturating_sub(w.stuck_reported_at) >= STUCK_REPEAT_SECS {
            w.stuck_reported_at = now;
            let elapsed_s = if w.join_started_at > 0 { now.saturating_sub(w.join_started_at) } else { stuck_s };
            let mut e = DiagEvent::new(
                "join_stage",
                now,
                format!(
                    "stuck in {} for {stuck_s}s (total {elapsed_s}s, read {:.1} MB, stream {:.2} MB/s)",
                    w.stage,
                    w.last_bytes_read as f64 / 1_048_576.0,
                    w.last_stream_rate_bps as f64 / 1_048_576.0,
                ),
            );
            e.detail = Some("stuck".into());
            e.map = w.map.clone();
            e.stats.insert("stage_ms".into(), (stuck_s * 1000) as f64);
            e.stats.insert("elapsed_ms".into(), (elapsed_s * 1000) as f64);
            e.stats.insert("bytes_read".into(), w.last_bytes_read as f64);
            e.stats.insert("stream_rate_bps".into(), w.last_stream_rate_bps as f64);
            out.push(e);
        }
    }
    out
}

fn event_unix(ev: &Value, max_t_ms: Option<u64>, now: u64) -> u64 {
    if let Some(ts) = ev["ts"].as_u64().filter(|&t| t > 0) {
        return ts;
    }
    if let (Some(max_t), Some(t_ms)) = (max_t_ms, ev["t_ms"].as_u64()) {
        return now.saturating_sub(max_t.saturating_sub(t_ms) / 1000);
    }
    now
}

/// Map names arrive bare or as UE paths with URL options (`/Game/Maps/TheIsland?Name=…`).
fn clean_map(m: &str) -> String {
    let bare = m.trim().rsplit('/').next().unwrap_or("");
    bare.split('?').next().unwrap_or("").to_string()
}

/// Parse complete JSON lines; a trailing partial line is left for next time.
/// Returns the events and how many bytes were consumed.
pub fn parse_lines(buf: &[u8]) -> (Vec<Value>, usize) {
    let end = buf.iter().rposition(|&b| b == b'\n').map_or(0, |p| p + 1);
    let lines = buf[..end]
        .split(|&b| b == b'\n')
        .filter_map(|l| serde_json::from_slice::<Value>(l).ok())
        .collect();
    (lines, end)
}

/// Read new diag bytes from `cursor`. A shrunken file (new session truncated it) restarts at 0.
pub fn read_new_diag(win64: &Path, cursor: u64) -> (Vec<Value>, u64) {
    let (buf, start, jumped) = read_tail_bytes(&win64.join(DIAG_LOG), cursor);
    if buf.is_empty() {
        return (Vec::new(), start);
    }
    let skip = if jumped { buf.iter().position(|&b| b == b'\n').map_or(buf.len(), |p| p + 1) } else { 0 };
    let (lines, used) = parse_lines(&buf[skip..]);
    (lines, start + (skip + used) as u64)
}

/// Read new lines from `%LOCALAPPDATA%\OpenARK\app.log` into `app_step`, `app_error`, `app_freeze`.
pub fn read_new_app_log(path: &Path, cursor: u64, now: u64) -> (Vec<DiagEvent>, u64) {
    let (buf, start, jumped) = read_tail_bytes(path, cursor);
    if buf.is_empty() {
        return (Vec::new(), start);
    }
    let skip = if jumped { buf.iter().position(|&b| b == b'\n').map_or(buf.len(), |p| p + 1) } else { 0 };
    let slice = &buf[skip..];
    let end = slice.iter().rposition(|&b| b == b'\n').map_or(0, |p| p + 1);
    let mut events = Vec::new();
    for raw in slice[..end].split(|&b| b == b'\n') {
        let line = String::from_utf8_lossy(raw).trim().to_string();
        if line.is_empty() {
            continue;
        }
        if let Some(ev) = parse_app_log_line(&line, now) {
            events.push(ev);
        }
    }
    (events, start + (skip + end) as u64)
}

pub fn parse_app_log_line(line: &str, fallback_at: u64) -> Option<DiagEvent> {
    let (at, body) = match line.split_once(' ') {
        Some((ts, rest)) if ts.bytes().all(|b| b.is_ascii_digit()) => (ts.parse::<u64>().unwrap_or(fallback_at), rest.trim()),
        _ => (fallback_at, line.trim()),
    };
    if body.is_empty() || body.starts_with("CRASH ") {
        return None;
    }
    if let Some(json) = body.strip_prefix("JOIN_STAGE ") {
        if let Ok(snap) = serde_json::from_str::<JoinSnapshot>(json.trim()) {
            return Some(to_diag_event(&snap, DIAG_KIND_JOIN_STAGE, at));
        }
    }
    if let Some(json) = body.strip_prefix("JOIN_PROGRESS ") {
        if let Ok(snap) = serde_json::from_str::<JoinSnapshot>(json.trim()) {
            return Some(to_diag_event(&snap, DIAG_KIND_JOIN_PROGRESS, at));
        }
    }
    if let Some(rest) = body.strip_prefix("FREEZE ") {
        let mut blocked_ms = 0u64;
        let mut ongoing = false;
        let mut last = None;
        if let Some((head, tail)) = rest.split_once(" last=") {
            last = Some(tail.trim().to_string());
            for tok in head.split_whitespace() {
                if let Some(v) = tok.strip_prefix("blocked_ms=") {
                    blocked_ms = v.parse().unwrap_or(0);
                } else if let Some(v) = tok.strip_prefix("ongoing=") {
                    ongoing = v == "1";
                }
            }
        } else {
            for tok in rest.split_whitespace() {
                if let Some(v) = tok.strip_prefix("blocked_ms=") {
                    blocked_ms = v.parse().unwrap_or(0);
                } else if let Some(v) = tok.strip_prefix("ongoing=") {
                    ongoing = v == "1";
                }
            }
        }
        let suffix = if ongoing { " (ongoing)" } else { "" };
        let mut e = DiagEvent::new("app_freeze", at, format!("UI thread blocked {:.1} s{suffix}", blocked_ms as f64 / 1000.0));
        e.detail = last.filter(|s| !s.is_empty());
        e.stats.insert("blocked_ms".into(), blocked_ms as f64);
        e.stats.insert("ongoing".into(), if ongoing { 1.0 } else { 0.0 });
        return Some(e);
    }
    if let Some(rest) = body.strip_prefix("ERROR ") {
        let (src, msg) = if let Some(inner) = rest.strip_prefix('[') {
            inner.split_once("] ").map(|(s, m)| (Some(s.to_string()), m.trim())).unwrap_or((Some("app".into()), rest))
        } else {
            (Some("app".into()), rest)
        };
        let mut e = DiagEvent::new("app_error", at, msg.to_string());
        e.detail = src;
        return Some(e);
    }
    if body.starts_with("GUI error:") || body.starts_with("tiny step failed:") {
        let mut e = DiagEvent::new("app_error", at, body.to_string());
        e.detail = Some(if body.starts_with("tiny") { "tiny" } else { "gui" }.into());
        return Some(e);
    }
    let cat = if body.starts_with("start ") {
        "start"
    } else if body.starts_with("click ") {
        "click"
    } else if body.starts_with("tiny ") {
        "tiny"
    } else if body.starts_with("busy ") {
        "busy"
    } else {
        "step"
    };
    let mut e = DiagEvent::new("app_step", at, body.to_string());
    e.detail = Some(cat.into());
    Some(e)
}

fn read_tail_bytes(path: &Path, cursor: u64) -> (Vec<u8>, u64, bool) {
    let Ok(mut f) = std::fs::File::open(path) else { return (Vec::new(), cursor, false) };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = if cursor > len { 0 } else { cursor };
    let start = start.max(len.saturating_sub(MAX_READ_BYTES));
    if start == len || f.seek(SeekFrom::Start(start)).is_err() {
        return (Vec::new(), start, false);
    }
    let mut buf = Vec::with_capacity((len - start) as usize);
    if f.take(len - start).read_to_end(&mut buf).is_err() {
        return (Vec::new(), cursor, false);
    }
    let jumped = start != cursor && start != 0;
    (buf, start, jumped)
}

/// Current end of the diag file (opt-in starts here: nothing older is ever sent).
pub fn diag_len(win64: &Path) -> u64 {
    std::fs::metadata(win64.join(DIAG_LOG)).map(|m| m.len()).unwrap_or(0)
}

pub fn unix(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// The newest crash in this install's `Saved/Logs` that is newer than `after` (unix secs) and
/// settled (both files written, or [`crash::PAIR_WINDOW`] passed). Returns the event and its time.
pub fn new_crash(win64: &Path, after: u64, exe_base: Option<u64>, now: SystemTime) -> Option<(DiagEvent, u64)> {
    let logs = crash::logs_dir(win64)?;
    // Dates first: this runs every few seconds, and the crash of last week can be a large dump.
    let (stack, dump) = crash::newest_files(&logs, UNIX_EPOCH);
    if [&stack, &dump].into_iter().flatten().all(|(_, t)| unix(*t) <= after) {
        return None;
    }
    let (mut c, newest) = crash::read_latest(&logs, exe_base)?;
    let at = unix(newest);
    let settled = (c.crashstack.is_some() && c.dump.is_some())
        || now.duration_since(newest).unwrap_or(Duration::ZERO) >= crash::PAIR_WINDOW;
    if !settled {
        return None;
    }
    // Named frames where this PC has pdbscan + a matching ShooterGame.pdb; module+RVA otherwise.
    let _ = crash::symbolize_here(&mut c, win64, SYMBOL_BUDGET);
    Some((crash_event(&c, at), at))
}

/// Crash -> event: headline, exception code, frame labels. File paths are not copied.
pub fn crash_event(c: &crash::Crash, at: u64) -> DiagEvent {
    let mut e = DiagEvent::new("crash", at, c.headline());
    e.detail = c.exception_code.map(|code| format!("{code:#010X}"));
    e.frames = c.frames.iter().map(crash::Frame::label).collect();
    e.stats.insert("frames".into(), c.frames.len() as f64);
    if c.symbolized {
        e.stats.insert("symbolized".into(), 1.0);
    }
    e
}
