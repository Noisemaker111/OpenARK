//! Agent events (Stage 35). The payload's `ui_*` / `world_*` / `player_*` diag lines
//! (`ark_contracts::agent_ui::diag_kind`) feed the launch/join model here, and
//! [`EventStream`] turns every diag line, stage change, crash and exit into one
//! [`AgentEvent`] stream for `OpenARK.exe game events` / `game wait` / MCP.
//!
//! The diag log is the single source: it is written by the payload on the game thread,
//! survives crashes and hot-swaps, and is already what `game status` replays.

use super::{clean_map, join_failure, replay, GameError, Poll, Snapshot, Stage, Watch, WatchConfig, DIAG_LOG};
use ark_contracts::agent_ui::{diag_kind, AgentEvent, UiDialog};
use serde_json::Value;
use std::time::Instant;

impl Watch {
    /// Folds the agent's diag kinds into the stage model: a `loading` screen is a map load,
    /// `world_connected` is in game (250 ms after the body exists, not the 10 s heartbeat),
    /// and a password / mod / error dialog during a join is the join's failure.
    pub(super) fn apply_agent(&mut self, kind: &str, ev: &Value) {
        match kind {
            diag_kind::SCREEN if ev["screen"] == "loading" => {
                if matches!(self.stage, Stage::Joining | Stage::Menu | Stage::InGame | Stage::PayloadLoaded) {
                    self.stage = Stage::LoadingMap;
                }
            }
            diag_kind::CONNECTED => {
                if let Some(map) = clean_map(ev["map"].as_str()) {
                    self.map = Some(map);
                }
                if self.stage != Stage::Closed {
                    self.stage = Stage::InGame;
                    self.error = None;
                }
            }
            diag_kind::DISCONNECTED if self.stage == Stage::InGame => self.stage = Stage::Menu,
            diag_kind::DIALOG if matches!(self.stage, Stage::Joining | Stage::LoadingMap | Stage::InstallingMods) => {
                let dialog: UiDialog = serde_json::from_value(ev["dialog"].clone()).unwrap_or_default();
                if let Some((message, next_step)) = dialog_failure(&dialog) {
                    self.stage = Stage::Error;
                    self.error = Some(GameError { message, next_step });
                }
            }
            _ => {}
        }
    }
}

/// (message, next step) when a dialog ends a join.
pub fn dialog_failure(d: &UiDialog) -> Option<(String, String)> {
    let text = format!("{} {}", d.title, d.message).trim().to_string();
    let next = match d.kind.as_str() {
        "password" => "Join with the server password: `OpenARK.exe game join <server> --password-stdin`, or save it once in the OpenARK app.",
        "mod_mismatch" => "Update the server's mods (`OpenARK.exe mods install`), then join again.",
        "error" => "Check the server is online (`OpenARK.exe servers`), then join again.",
        _ => return None,
    };
    let shown = if text.is_empty() { d.kind.replace('_', " ") } else { text };
    Some((format!("ARK showed: {shown}"), next.to_string()))
}

/// One diag line as an agent event (`None` for lines that are not events, e.g. heartbeats).
pub fn from_diag(v: &Value) -> Option<AgentEvent> {
    let kind = v["kind"].as_str()?;
    let s = |k: &str| v[k].as_str().filter(|x| !x.is_empty()).map(str::to_string);
    let msg = s("msg");
    let ev = |kind: &str| AgentEvent { t_ms: v["t_ms"].as_u64(), kind: kind.to_string(), ..AgentEvent::default() };
    Some(match kind {
        diag_kind::SCREEN => AgentEvent { value: s("screen"), from: s("from"), text: s("top"), ..ev("screen") },
        diag_kind::DIALOG => {
            let dialog: UiDialog = serde_json::from_value(v["dialog"].clone()).ok()?;
            AgentEvent { value: Some(dialog.kind.clone()), text: Some(format!("{} {}", dialog.title, dialog.message).trim().to_string()), dialog: Some(dialog), ..ev("dialog") }
        }
        diag_kind::DIALOG_CLOSED => AgentEvent { value: s("dialog_kind"), ..ev("dialog_closed") },
        diag_kind::CONNECTED => AgentEvent { map: clean_map(v["map"].as_str()), ..ev("connected") },
        diag_kind::DISCONNECTED => AgentEvent { map: clean_map(v["map"].as_str()), text: s("reason"), ..ev("disconnected") },
        diag_kind::DEATH => AgentEvent { map: clean_map(v["map"].as_str()), ..ev("death") },
        diag_kind::RESPAWN => AgentEvent { map: clean_map(v["map"].as_str()), ..ev("respawn") },
        "travel_failure" | "net_failure" => {
            let (why, _) = join_failure(v["type"].as_str().unwrap_or(""), msg.as_deref().unwrap_or(""));
            AgentEvent { value: s("type"), text: Some(why), ..ev("disconnected") }
        }
        "modsync_start" => {
            let total = msg.as_deref().map(|m| m.split(',').filter(|x| x.trim().parse::<u64>().is_ok()).count() as u64);
            AgentEvent { ready: Some(0), total, text: msg, ..ev("mods") }
        }
        "modsync_progress" => {
            let total = msg.as_deref().and_then(|m| m.split_whitespace().next()?.split_once('/')?.1.parse().ok());
            AgentEvent { ready: v["ready"].as_u64(), total, text: msg, ..ev("mods") }
        }
        "modsync_ready" => AgentEvent { text: msg, ..ev("mods_ready") },
        "modsync_failed" => AgentEvent { text: msg, ..ev("mods_failed") },
        "payload_loaded" | "payload_hotswapped" | "payload_local_swap" | "payload_rollback" => {
            AgentEvent { value: Some(kind.to_string()), text: msg, ..ev("swap") }
        }
        "chat" | "chat_message" => AgentEvent { text: msg, ..ev("chat") },
        ark_contracts::join::DIAG_KIND_JOIN_STAGE => {
            if let Some(snap) = parse_join_snapshot_from_diag(v) {
                AgentEvent {
                    value: Some(snap.stage.as_str().to_string()),
                    map: snap
                        .map
                        .as_deref()
                        .map(ark_contracts::join::clean_map_name)
                        .filter(|m| !m.is_empty()),
                    text: Some(ark_contracts::join::display_line(&snap)),
                    ready: snap.mods.as_ref().map(|m| m.ready as u64),
                    total: snap.mods.as_ref().map(|m| m.total as u64),
                    ..ev("join_stage")
                }
            } else {
                let stage = s("stage")?;
                AgentEvent {
                    value: Some(stage.clone()),
                    map: clean_map(v["map"].as_str()),
                    text: msg.or(Some(stage)),
                    ready: v["mods_ready"].as_u64(),
                    total: v["mods_total"].as_u64(),
                    ..ev("join_stage")
                }
            }
        }
        _ => return None,
    })
}

/// Parse a Stage 115 [`ark_contracts::join::JoinSnapshot`] embedded in a `join_stage` /
/// `join_progress` diag line (either nested under `"snapshot"` or flattened onto the JSON object).
pub(crate) fn parse_join_snapshot_from_diag(v: &Value) -> Option<ark_contracts::join::JoinSnapshot> {
    if let Some(sub) = v.get("snapshot").filter(|s| s.is_object()) {
        return serde_json::from_value(sub.clone()).ok();
    }
    let has_typed_marker = v.get("schema").is_some()
        || v.get("join_id").is_some()
        || v.get("progress").is_some()
        || v.get("stuck").is_some()
        || v.get("failure").is_some()
        || v["kind"].as_str() == Some(ark_contracts::join::DIAG_KIND_JOIN_PROGRESS);
    if has_typed_marker {
        return serde_json::from_value(v.clone()).ok();
    }
    None
}

/// A crash event's text: the headline plus the crash files, so a wait that ends on it names the dump.
pub fn crash_text(c: &super::Crash) -> String {
    let files: Vec<String> = [&c.dump, &c.crashstack].into_iter().flatten().map(|p| p.display().to_string()).collect();
    if files.is_empty() { c.headline() } else { format!("{} (crash files: {})", c.headline(), files.join(", ")) }
}

/// Agent events for one game: diag lines in order, then stage changes, crash and exit.
pub struct EventStream {
    watch: Watch,
    last_stage: Option<Stage>,
}

impl EventStream {
    /// Follow from the diag file's end (only what happens from now on).
    pub fn new(cfg: WatchConfig, pid: Option<u32>) -> Self {
        let mut watch = Watch::new(cfg, pid, None, None);
        watch.mark_running();
        EventStream { watch, last_stage: None }
    }

    pub fn watch_mut(&mut self) -> &mut Watch {
        &mut self.watch
    }

    pub fn poll(&mut self, proc: Poll, now: Instant) -> (Snapshot, Vec<AgentEvent>) {
        let (snap, lines) = self.watch.poll_lines(proc, now);
        let mut out: Vec<AgentEvent> = lines.iter().filter_map(from_diag).collect();
        out.extend(self.stage_events(&snap));
        (snap, out)
    }

    fn stage_events(&mut self, snap: &Snapshot) -> Vec<AgentEvent> {
        if self.last_stage == Some(snap.stage) {
            return Vec::new();
        }
        self.last_stage = Some(snap.stage);
        let base = AgentEvent { map: snap.map.clone(), ..AgentEvent::default() };
        match snap.stage {
            Stage::Crashed => vec![AgentEvent {
                kind: "crash".into(),
                text: Some(snap.crash.as_ref().map_or_else(|| snap.line.clone(), crash_text)),
                ..base
            }],
            Stage::Closed => vec![AgentEvent {
                kind: "closed".into(),
                value: snap.exit_code.map(|c| c.to_string()),
                text: Some(snap.detail.clone().unwrap_or_else(|| snap.line.clone())),
                ..base
            }],
            Stage::Idle | Stage::Starting | Stage::PayloadLoaded => Vec::new(),
            stage => vec![AgentEvent { kind: "join_stage".into(), value: Some(stage.key().into()), text: Some(snap.display_line()), ..base }],
        }
    }
}

/// The current session's events from the diag tail (newest last), at most `max`.
pub fn recent(cfg: &WatchConfig, max: usize) -> Vec<AgentEvent> {
    let (lines, _) = replay::tail_events(&cfg.win64.join(DIAG_LOG));
    let start = replay::session_start(&lines);
    let all: Vec<AgentEvent> = lines[start..].iter().filter_map(from_diag).collect();
    let skip = all.len().saturating_sub(max);
    all.into_iter().skip(skip).collect()
}
