//! Single typed join contract shared by the OpenARK app, CLI, MCP, in-game payload overlay,
//! and diagnostics collector (Stage 115.1).
//!
//! One owner writes [`JoinSnapshot`] atomically to [`JOIN_STATE_FILE`]: the app while setting up
//! Tiny or launching ARK (`JoinOwner::App`), then the in-game payload (`JoinOwner::Payload`) from
//! boot through `InWorld` / terminal error. Every display and telemetry consumer reads this one
//! contract and uses the shared pure functions here so progress math, ETA, stepper mapping,
//! player-facing text, stuck detection, process reconciliation, and diagnostics projection never
//! diverge across crates.

use std::fmt;

use crate::diag_report::{DiagEvent, KINDS as DIAG_KINDS, MAX_FRAMES, scrub::Scrubber};

pub const JOIN_STATE_SCHEMA: u32 = 1;
/// Atomic live snapshot in `<win64>/` (or `%LOCALAPPDATA%\OpenARK\` before `<win64>` exists).
pub const JOIN_STATE_FILE: &str = "openark-join-state.json";
/// Launch handoff file in `<win64>/` (`DELETE_ON_CLOSE` when password is present).
/// Replaces pipe-delimited `ark-join-now.txt` + `-arkjoin=` split.
pub const JOIN_REQUEST_FILE: &str = "openark-join-request.json";
/// Diag JSONL kinds (`ark-render-diag.jsonl`):
pub const DIAG_KIND_JOIN_STAGE: &str = "join_stage";
pub const DIAG_KIND_JOIN_PROGRESS: &str = "join_progress";

/// Minimum measured byte rate (64 KiB/s) for a byte-bound ETA; below this an ETA is noise.
pub const MIN_ETA_READ_BPS: u64 = 64 * 1024;
/// Minimum measured item rate (1 asset/s) for an item-bound ETA on warm/local loads.
pub const MIN_ETA_ITEMS_PER_SEC: f32 = 1.0;
/// Active progress bar ceiling until the stage actually finishes (`1.0` only when finished).
pub const MAX_ACTIVE_FRACTION: f32 = 0.99;

/// Stuck-detection quiet thresholds (seconds). Detection only: never caps, sleeps, or retries.
pub const STUCK_TINY_UNLOCK_SECS: u64 = 180;
pub const STUCK_NETWORK_SECS: u64 = 30;
pub const STUCK_PAYLOAD_ATTACH_SECS: u64 = 30;
pub const STUCK_BOOT_SECS: u64 = 30;
pub const STUCK_A2S_SECS: u64 = 5;
pub const STUCK_HANDOVER_DEFAULT_SECS: u64 = 15;
pub const STUCK_UPDATE_PAYLOAD_SECS: u64 = 15;
pub const STUCK_MOD_DOWNLOAD_SECS: u64 = 30;
pub const STUCK_HANDSHAKE_SECS: u64 = 20;
pub const STUCK_LOAD_SECS: u64 = 30;
pub const STUCK_SPAWN_SECS: u64 = 30;

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;

/// Compact 5-step UI stepper labels when `SetupTiny` is part of the join.
pub const STEPPER_WITH_SETUP: &[&str] = &["Setup", "Connect", "Mods", "Load", "World"];
/// Compact 5-step UI stepper labels once ARK is launched (or on Full installs).
pub const STEPPER_LAUNCHED: &[&str] = &["Connect", "Mods", "Game Data", "Map", "World"];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(rename_all = "snake_case"))]
pub enum JoinOwner {
    #[default]
    App,
    Payload,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(rename_all = "snake_case"))]
pub enum JoinSource {
    #[default]
    AppButton,
    CliJoin,
    AgentPipe,
    SteamConnect,
    InGameBrowser,
    HandoverReconnect,
    LocalLaunch,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(rename_all = "snake_case"))]
pub enum InstallMode {
    #[default]
    Tiny,
    Full,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(rename_all = "snake_case"))]
pub enum JoinStage {
    #[default]
    Idle,
    SetupTiny,
    LaunchGame,
    BootGame,
    QueryServer,
    UpdatePayload,
    SyncMods,
    ConnectServer,
    LoadGameData,
    LoadMap,
    Spawning,
    InWorld,
    Failed,
    Crashed,
    Closed,
}

impl JoinStage {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::SetupTiny => "setup_tiny",
            Self::LaunchGame => "launch_game",
            Self::BootGame => "boot_game",
            Self::QueryServer => "query_server",
            Self::UpdatePayload => "update_payload",
            Self::SyncMods => "sync_mods",
            Self::ConnectServer => "connect_server",
            Self::LoadGameData => "load_game_data",
            Self::LoadMap => "load_map",
            Self::Spawning => "spawning",
            Self::InWorld => "in_world",
            Self::Failed => "failed",
            Self::Crashed => "crashed",
            Self::Closed => "closed",
        }
    }

    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::InWorld | Self::Failed | Self::Crashed | Self::Closed)
    }

    pub const fn is_active(self) -> bool {
        !matches!(self, Self::Idle | Self::InWorld | Self::Failed | Self::Crashed | Self::Closed)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(rename_all = "snake_case"))]
pub enum StageSubstate {
    #[default]
    None,
    TinyUnlockSteam,
    TinyStopSteamDownload,
    TinyDownloadCore,
    TinyHydrateLocal,
    ConnectOpenSent,
    ConnectBrowseEntered,
    ConnectChallenge,
    ConnectTicketSigned,
    ConnectWelcome,
    ConnectModList,
    HandoverWaitingNewOwner,
    SpawnWaitingPawn,
    SpawnCharacterCreation,
}

impl StageSubstate {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::TinyUnlockSteam => "tiny_unlock_steam",
            Self::TinyStopSteamDownload => "tiny_stop_steam_download",
            Self::TinyDownloadCore => "tiny_download_core",
            Self::TinyHydrateLocal => "tiny_hydrate_local",
            Self::ConnectOpenSent => "connect_open_sent",
            Self::ConnectBrowseEntered => "connect_browse_entered",
            Self::ConnectChallenge => "connect_challenge",
            Self::ConnectTicketSigned => "connect_ticket_signed",
            Self::ConnectWelcome => "connect_welcome",
            Self::ConnectModList => "connect_mod_list",
            Self::HandoverWaitingNewOwner => "handover_waiting_new_owner",
            Self::SpawnWaitingPawn => "spawn_waiting_pawn",
            Self::SpawnCharacterCreation => "spawn_character_creation",
        }
    }

    const fn display_note(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::TinyUnlockSteam => Some("Waiting for Steam install prompt"),
            Self::TinyStopSteamDownload => Some("Stopping Steam download"),
            Self::TinyDownloadCore => Some("Downloading core files"),
            Self::TinyHydrateLocal => Some("Copying local core files"),
            Self::ConnectOpenSent => Some("Opening connection"),
            Self::ConnectBrowseEntered => Some("Starting network travel"),
            Self::ConnectChallenge => Some("Server challenge"),
            Self::ConnectTicketSigned => Some("Signing Steam auth ticket"),
            Self::ConnectWelcome => Some("Server accepted connection"),
            Self::ConnectModList => Some("Verifying server mod list"),
            Self::HandoverWaitingNewOwner => Some("Waiting for handover server"),
            Self::SpawnWaitingPawn => Some("Waiting for player spawn"),
            Self::SpawnCharacterCreation => Some("Waiting for character spawn"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(rename_all = "snake_case"))]
pub enum ModTransferSource {
    #[default]
    AlreadyReady,
    ModCache,
    SteamWorkshop,
    SteamCmd,
    StreamOnDemand,
}

impl ModTransferSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AlreadyReady => "already_ready",
            Self::ModCache => "mod_cache",
            Self::SteamWorkshop => "steam_workshop",
            Self::SteamCmd => "steam_cmd",
            Self::StreamOnDemand => "stream_on_demand",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::AlreadyReady => "local install",
            Self::ModCache => "mod cache",
            Self::SteamWorkshop => "Steam Workshop",
            Self::SteamCmd => "SteamCMD",
            Self::StreamOnDemand => "streaming",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(rename_all = "snake_case"))]
pub enum ModItemPhase {
    #[default]
    Queued,
    Downloading,
    Unpacking,
    Ready,
    Failed,
    Stalled,
}

impl ModItemPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Downloading => "downloading",
            Self::Unpacking => "unpacking",
            Self::Ready => "ready",
            Self::Failed => "failed",
            Self::Stalled => "stalled",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(rename_all = "snake_case"))]
pub enum StuckReason {
    #[default]
    WaitingOnUserOrOwnership,
    NetworkStalled,
    PayloadNotLoaded,
    ThreadBlocked,
    A2sNoReply,
    ModDownloadStalled,
    HandshakeTimeout,
    LoadStalled,
    SpawnStalled,
}

impl StuckReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WaitingOnUserOrOwnership => "waiting_on_user_or_ownership",
            Self::NetworkStalled => "network_stalled",
            Self::PayloadNotLoaded => "payload_not_loaded",
            Self::ThreadBlocked => "thread_blocked",
            Self::A2sNoReply => "a2s_no_reply",
            Self::ModDownloadStalled => "mod_download_stalled",
            Self::HandshakeTimeout => "handshake_timeout",
            Self::LoadStalled => "load_stalled",
            Self::SpawnStalled => "spawn_stalled",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(rename_all = "snake_case"))]
pub enum FailureKind {
    InvalidPassword,
    RemovedFromFriends,
    ServerFull,
    ModMismatch,
    ModSyncFailed,
    ServerUnreachable,
    ConnectionTimeout,
    ConnectionLost,
    OutdatedClient,
    LoadFailed,
    PayloadError,
    TinySetupFailed,
    ProcessExited,
    GameCrashed,
    Cancelled,
    #[default]
    Unknown,
}

impl FailureKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidPassword => "invalid_password",
            Self::RemovedFromFriends => "removed_from_friends",
            Self::ServerFull => "server_full",
            Self::ModMismatch => "mod_mismatch",
            Self::ModSyncFailed => "mod_sync_failed",
            Self::ServerUnreachable => "server_unreachable",
            Self::ConnectionTimeout => "connection_timeout",
            Self::ConnectionLost => "connection_lost",
            Self::OutdatedClient => "outdated_client",
            Self::LoadFailed => "load_failed",
            Self::PayloadError => "payload_error",
            Self::TinySetupFailed => "tiny_setup_failed",
            Self::ProcessExited => "process_exited",
            Self::GameCrashed => "game_crashed",
            Self::Cancelled => "cancelled",
            Self::Unknown => "unknown",
        }
    }
}

/// App -> Payload handoff. `password` is NEVER copied into [`JoinSnapshot`], logs, or diagnostics.
#[derive(Clone, Default, PartialEq, Eq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(default))]
pub struct JoinRequest {
    pub schema: u32,
    pub join_id: String,
    pub source: JoinSource,
    pub server_label: String,
    pub address: String,
    pub query_port: u16,
    pub expected_map: Option<String>,
    #[cfg_attr(any(feature = "serde", test), serde(skip_serializing_if = "Option::is_none"))]
    pub password: Option<String>,
    pub started_unix_ms: u64,
}

impl JoinRequest {
    /// True when a non-empty server password is attached.
    pub fn has_password(&self) -> bool {
        self.password.as_deref().is_some_and(|p| !p.is_empty())
    }

    /// Overwrites and clears any in-memory password bytes before dropping.
    pub fn scrub_password(&mut self) {
        if let Some(mut pw) = self.password.take() {
            // SAFETY: overwriting UTF-8 string bytes with NUL bytes preserves valid UTF-8.
            unsafe {
                pw.as_bytes_mut().fill(0);
            }
            pw.clear();
        }
    }
}

impl fmt::Debug for JoinRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JoinRequest")
            .field("schema", &self.schema)
            .field("join_id", &self.join_id)
            .field("source", &self.source)
            .field("server_label", &self.server_label)
            .field("address", &self.address)
            .field("query_port", &self.query_port)
            .field("expected_map", &self.expected_map)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("started_unix_ms", &self.started_unix_ms)
            .finish()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(default))]
pub struct ProgressMetric {
    pub bytes_done: u64,
    pub bytes_expected: Option<u64>,
    pub bytes_from_disk: u64,
    pub bytes_from_network: u64,
    pub read_bps: u64,
    pub net_bps: u64,
    pub items_done: u64,
    pub items_expected: Option<u64>,
    pub items_per_sec: f32,
    pub expected_is_estimate: bool,
    pub fraction: Option<f32>,
    pub eta_secs: Option<u64>,
    pub current_item: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(default))]
pub struct ModItemProgress {
    pub id: u64,
    pub title: String,
    pub source: ModTransferSource,
    pub phase: ModItemPhase,
    pub bytes_done: u64,
    pub bytes_total: Option<u64>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(default))]
pub struct ModSyncSummary {
    pub ready: u32,
    pub total: u32,
    pub source: ModTransferSource,
    pub items: Vec<ModItemProgress>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(default))]
pub struct StuckInfo {
    pub reason: StuckReason,
    pub quiet_secs: u64,
    pub summary: String,
    pub next_step: String,
    pub top_frames: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(default))]
pub struct JoinFailure {
    pub kind: FailureKind,
    pub stage: JoinStage,
    pub summary: String,
    pub detail: Option<String>,
    pub next_step: String,
    pub engine_code: Option<String>,
    pub exit_code: Option<i64>,
    /// Local crash file paths; omitted by [`to_diag_event`] (never uploaded).
    pub crash_files: Vec<String>,
    pub frames: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(default))]
pub struct StageTiming {
    pub stage: JoinStage,
    pub duration_ms: u64,
    pub bytes_served: u64,
    pub bytes_network: u64,
    pub assets_opened: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(default))]
pub struct StreamTotals {
    pub served_bytes: u64,
    pub from_steam_bytes: u64,
    pub from_disk_bytes: u64,
    pub network_bytes: u64,
    pub assets_opened: u64,
    pub ram_mb: u64,
    pub gt_quiet_ms: u64,
}

/// The single live snapshot read by the App GUI, in-game overlay, CLI `game status`,
/// `AgentResponse::state`, `game events`, and diagnostics.
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(default))]
pub struct JoinSnapshot {
    pub schema: u32,
    pub join_id: String,
    pub seq: u64,
    pub owner: JoinOwner,
    pub source: JoinSource,
    pub install_mode: InstallMode,
    pub pid: Option<u32>,
    pub payload_version: Option<u64>,
    pub target_label: String,
    /// Server address; omitted by [`to_diag_event`] (never uploaded).
    pub target_address: Option<String>,
    pub map: Option<String>,
    pub stage: JoinStage,
    pub substate: StageSubstate,
    pub started_unix_ms: u64,
    pub stage_started_unix_ms: u64,
    pub updated_unix_ms: u64,
    pub elapsed_ms: u64,
    pub stage_elapsed_ms: u64,
    pub progress: ProgressMetric,
    pub mods: Option<ModSyncSummary>,
    pub stuck: Option<StuckInfo>,
    pub failure: Option<JoinFailure>,
    pub completed_stages: Vec<StageTiming>,
    pub totals: StreamTotals,
}

/// Live probe measurements fed into [`detect_stuck`] for pure, detection-only stuck diagnosis.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StuckProbe {
    /// Whether the game process is currently alive (used in `LaunchGame`).
    pub process_alive: bool,
    /// Seconds with 0 new CDN/network bytes in `SetupTiny::TinyDownloadCore`.
    pub io_quiet_secs: u64,
    /// Seconds with 0 new `ark-stream` bytes served.
    pub stream_quiet_secs: u64,
    /// Seconds with 0 new OS process read bytes (`GetProcessIoCounters`).
    pub os_read_quiet_secs: u64,
    /// Seconds with 0 new `loadfix` `assets_opened`.
    pub assets_quiet_secs: u64,
    /// Seconds with 0 new bytes written during `SyncMods`.
    pub mod_bytes_quiet_secs: u64,
    /// Seconds with 0 new unpacked files during `SyncMods`.
    pub mod_files_quiet_secs: u64,
    /// Seconds with 0 mod status transitions during `SyncMods`.
    pub mod_status_quiet_secs: u64,
    /// Seconds since the last substate advance (`ConnectServer`, `Spawning`).
    pub substate_quiet_secs: u64,
    /// Handover freeze limit + grace (seconds) for `QueryServer::HandoverWaitingNewOwner`.
    /// Defaults to [`STUCK_HANDOVER_DEFAULT_SECS`] when `None`.
    pub handover_timeout_secs: Option<u64>,
    /// Last CDN or download error line, if any (`NetworkStalled`).
    pub last_error: Option<String>,
    /// Mod ID that UE4 `SubscribeAndInstall` waited on during `ConnectServer`, if any.
    pub missing_mod_id: Option<u64>,
    /// Optional spawn diagnostics context (e.g. `net_mode=client has_controller=false`).
    pub spawn_context: Option<String>,
    /// Top stack frames from startup / `LoadProfileScope` sampler.
    pub top_frames: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProgressUnit {
    Bytes(u64),
    Items(u64),
    None,
}

fn select_progress_unit(m: &ProgressMetric) -> ProgressUnit {
    let bytes_exp = m.bytes_expected.filter(|&e| e > 0);
    let items_exp = m.items_expected.filter(|&e| e > 0);
    let bytes_rate_ok = m.read_bps >= MIN_ETA_READ_BPS;
    let items_rate_ok = m.items_per_sec.is_finite() && m.items_per_sec >= MIN_ETA_ITEMS_PER_SEC;

    if let Some(be) = bytes_exp {
        if bytes_rate_ok {
            return ProgressUnit::Bytes(be);
        }
        if let Some(ie) = items_exp {
            if items_rate_ok {
                return ProgressUnit::Items(ie);
            }
            if m.bytes_done == 0 && m.items_done > 0 {
                return ProgressUnit::Items(ie);
            }
        }
        return ProgressUnit::Bytes(be);
    }
    if let Some(ie) = items_exp {
        return ProgressUnit::Items(ie);
    }
    ProgressUnit::None
}

/// Computes `fraction` and `eta_secs` in place from real measured rates without ever changing
/// `bytes_expected` or `items_expected`.
///
/// - Uses bytes when `bytes_expected` is set and `read_bps >= 64 KiB/s` (cold Tiny, mod download,
///   core download).
/// - Automatically falls back to `items_done / items_expected` with `items_per_sec >= 1.0` when
///   local files are already unpacked on disk (warm Tiny or Full install).
/// - Caps active fraction at `0.99`; past expected drops `eta_secs` to `None` so callers show
///   `"almost done"` and totals never creep upward.
pub fn compute_progress(m: &mut ProgressMetric, finished: bool) {
    if finished {
        m.fraction = Some(1.0);
        m.eta_secs = Some(0);
        return;
    }

    match select_progress_unit(m) {
        ProgressUnit::Bytes(expected) => {
            m.fraction = Some((m.bytes_done as f64 / expected as f64).min(MAX_ACTIVE_FRACTION as f64) as f32);
            m.eta_secs = if m.bytes_done < expected && m.read_bps >= MIN_ETA_READ_BPS {
                Some(((expected - m.bytes_done) as f64 / m.read_bps as f64).ceil() as u64)
            } else {
                None
            };
        }
        ProgressUnit::Items(expected) => {
            m.fraction = Some((m.items_done as f64 / expected as f64).min(MAX_ACTIVE_FRACTION as f64) as f32);
            let rate_ok = m.items_per_sec.is_finite() && m.items_per_sec >= MIN_ETA_ITEMS_PER_SEC;
            m.eta_secs = if m.items_done < expected && rate_ok {
                Some(((expected - m.items_done) as f64 / m.items_per_sec as f64).ceil() as u64)
            } else {
                None
            };
        }
        ProgressUnit::None => {
            m.fraction = None;
            m.eta_secs = None;
        }
    }
}

/// Maps any join stage onto the compact 5-step UI stepper.
///
/// Returns `None` for `Idle` and terminal failure states (`Failed`, `Crashed`, `Closed`).
pub fn stepper_index(stage: JoinStage, include_setup: bool) -> Option<(usize, &'static [&'static str])> {
    if include_setup {
        let idx = match stage {
            JoinStage::SetupTiny | JoinStage::LaunchGame | JoinStage::BootGame => 0,
            JoinStage::QueryServer | JoinStage::UpdatePayload | JoinStage::ConnectServer => 1,
            JoinStage::SyncMods => 2,
            JoinStage::LoadGameData | JoinStage::LoadMap => 3,
            JoinStage::Spawning | JoinStage::InWorld => 4,
            JoinStage::Idle | JoinStage::Failed | JoinStage::Crashed | JoinStage::Closed => return None,
        };
        Some((idx, STEPPER_WITH_SETUP))
    } else {
        let idx = match stage {
            JoinStage::SetupTiny
            | JoinStage::LaunchGame
            | JoinStage::BootGame
            | JoinStage::QueryServer
            | JoinStage::UpdatePayload
            | JoinStage::ConnectServer => 0,
            JoinStage::SyncMods => 1,
            JoinStage::LoadGameData => 2,
            JoinStage::LoadMap => 3,
            JoinStage::Spawning | JoinStage::InWorld => 4,
            JoinStage::Idle | JoinStage::Failed | JoinStage::Crashed | JoinStage::Closed => return None,
        };
        Some((idx, STEPPER_LAUNCHED))
    }
}

/// Single player-facing title for `snap`, shared by App GUI, in-game overlay, and CLI.
pub fn display_title(snap: &JoinSnapshot) -> String {
    let map_or = |fallback: &str| {
        snap.map
            .as_deref()
            .map(map_display_name)
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| fallback.to_string())
    };
    match snap.stage {
        JoinStage::Idle => "Idle".to_string(),
        JoinStage::SetupTiny => "Setting up Tiny Install".to_string(),
        JoinStage::LaunchGame | JoinStage::BootGame => "Starting ARK".to_string(),
        JoinStage::QueryServer => "Finding server".to_string(),
        JoinStage::UpdatePayload => "Updating OpenARK".to_string(),
        JoinStage::SyncMods => match &snap.mods {
            Some(m) if m.total > 0 => format!("Downloading mods ({}/{})", m.ready, m.total),
            _ => "Downloading mods".to_string(),
        },
        JoinStage::ConnectServer => "Connecting to server".to_string(),
        JoinStage::LoadGameData => match &snap.mods {
            Some(m) if m.total > 0 => {
                let word = if m.total == 1 { "mod" } else { "mods" };
                format!("Loading game data & {} {word}", m.total)
            }
            _ => "Loading game data".to_string(),
        },
        JoinStage::LoadMap => format!("Loading {}", map_or("map")),
        JoinStage::Spawning => {
            if snap.substate == StageSubstate::SpawnCharacterCreation {
                "Choose a spawn point in ARK".to_string()
            } else {
                format!("Entering {}", map_or("world"))
            }
        }
        JoinStage::InWorld => format!("In {}", map_or("world")),
        JoinStage::Failed => match &snap.failure {
            Some(f) if !f.summary.is_empty() => format!("Join failed: {}", f.summary),
            _ => "Join failed".to_string(),
        },
        JoinStage::Crashed => match &snap.failure {
            Some(f) if !f.summary.is_empty() => format!("ARK crashed: {}", f.summary),
            _ => "ARK crashed".to_string(),
        },
        JoinStage::Closed => "ARK closed".to_string(),
    }
}

/// Single one-line human projection of `snap` combining title, live progress/rate/ETA, stuck
/// reason, or terminal next step. Never includes `target_address` or `crash_files`.
pub fn display_line(snap: &JoinSnapshot) -> String {
    match snap.stage {
        JoinStage::Idle => return "Idle".to_string(),
        JoinStage::InWorld => {
            let map = snap
                .map
                .as_deref()
                .map(map_display_name)
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| "the world".to_string());
            return format!("Welcome to {map} · joined in {}", fmt_duration(snap.elapsed_ms / 1000));
        }
        JoinStage::Failed | JoinStage::Crashed | JoinStage::Closed => {
            let title = display_title(snap);
            if let Some(f) = &snap.failure
                && !f.next_step.is_empty()
            {
                return format!("{title} · {}", f.next_step);
            }
            return title;
        }
        _ => {}
    }

    let title = display_title(snap);
    if let Some(stuck) = &snap.stuck {
        if !stuck.next_step.is_empty() {
            return format!("{title} · {} — {}", stuck.summary, stuck.next_step);
        }
        return format!("{title} · {}", stuck.summary);
    }

    let p = &snap.progress;
    let est = if p.expected_is_estimate { "~" } else { "" };
    let mut parts = vec![title];

    match select_progress_unit(p) {
        ProgressUnit::Bytes(expected) => {
            if p.bytes_done >= expected {
                parts.push(fmt_bytes(p.bytes_done));
                if p.read_bps >= MIN_ETA_READ_BPS {
                    parts.push(fmt_rate_bps(p.read_bps));
                }
                parts.push("almost done".to_string());
            } else {
                parts.push(format!("{} / {est}{}", fmt_bytes(p.bytes_done), fmt_bytes(expected)));
                if let Some(frac) = p.fraction {
                    parts.push(format!("{:.0}%", (frac.clamp(0.0, 1.0) * 100.0).round()));
                }
                if p.read_bps >= MIN_ETA_READ_BPS {
                    parts.push(fmt_rate_bps(p.read_bps));
                }
                if let Some(eta) = p.eta_secs {
                    parts.push(format!("{est}{} left", fmt_duration(eta)));
                }
            }
        }
        ProgressUnit::Items(expected) => {
            if p.items_done >= expected {
                parts.push(format!("{} assets", p.items_done));
                if p.items_per_sec.is_finite() && p.items_per_sec >= MIN_ETA_ITEMS_PER_SEC {
                    parts.push(format!("{:.0} assets/s", p.items_per_sec));
                }
                parts.push("almost done".to_string());
            } else {
                parts.push(format!("{} / {est}{} assets", p.items_done, expected));
                if let Some(frac) = p.fraction {
                    parts.push(format!("{:.0}%", (frac.clamp(0.0, 1.0) * 100.0).round()));
                }
                if p.items_per_sec.is_finite() && p.items_per_sec >= MIN_ETA_ITEMS_PER_SEC {
                    parts.push(format!("{:.0} assets/s", p.items_per_sec));
                }
                if let Some(eta) = p.eta_secs {
                    parts.push(format!("{est}{} left", fmt_duration(eta)));
                }
            }
        }
        ProgressUnit::None => {
            if p.bytes_done > 0 {
                parts.push(fmt_bytes(p.bytes_done));
                if p.read_bps >= MIN_ETA_READ_BPS {
                    parts.push(fmt_rate_bps(p.read_bps));
                }
            } else if let Some(note) = stage_note(snap)
                && (snap.stage != JoinStage::Spawning || snap.substate != StageSubstate::SpawnCharacterCreation)
            {
                parts.push(note.to_string());
            }
            if snap.stage_elapsed_ms >= 1000 && snap.substate != StageSubstate::SpawnCharacterCreation {
                parts.push(fmt_duration(snap.stage_elapsed_ms / 1000));
            }
        }
    }

    parts.join(" · ")
}

/// The game's own thread has been busy this long: it is loading files, not talking to a server.
const GAME_LOADING_MS: u64 = 3_000;

/// True while a join waits on ARK itself. Join loads ARK's core files before it contacts the server.
pub fn game_is_loading(snap: &JoinSnapshot) -> bool {
    snap.stage == JoinStage::ConnectServer && snap.totals.gt_quiet_ms >= GAME_LOADING_MS
}

/// The short note for where a stage is, when no byte or item count says more.
pub fn stage_note(snap: &JoinSnapshot) -> Option<&'static str> {
    if game_is_loading(snap) { Some("Loading ARK's game files") } else { snap.substate.display_note() }
}

/// Pure, detection-only stuck predicates matching Section 1 of the Stage 115 design.
///
/// Names what is stuck and the next step; never enforces caps, sleeps, or retries.
pub fn detect_stuck(snap: &JoinSnapshot, probe: &StuckProbe) -> Option<StuckInfo> {
    let stage_elapsed_secs = snap.stage_elapsed_ms / 1000;
    let frames = || probe.top_frames.iter().take(MAX_FRAMES).cloned().collect::<Vec<_>>();

    match snap.stage {
        JoinStage::SetupTiny => match snap.substate {
            StageSubstate::TinyUnlockSteam if stage_elapsed_secs >= STUCK_TINY_UNLOCK_SECS => Some(StuckInfo {
                reason: StuckReason::WaitingOnUserOrOwnership,
                quiet_secs: stage_elapsed_secs,
                summary: format!("Waiting on Steam install prompt or ARK ownership ({stage_elapsed_secs}s)"),
                next_step: "Click Install in Steam for ARK: Survival Evolved, or verify Steam login and ownership".into(),
                top_frames: Vec::new(),
            }),
            StageSubstate::TinyDownloadCore if probe.io_quiet_secs >= STUCK_NETWORK_SECS => {
                let summary = match probe.last_error.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(err) => format!("Tiny core download stalled for {}s: {err}", probe.io_quiet_secs),
                    None => format!("Tiny core download stalled (no bytes for {}s)", probe.io_quiet_secs),
                };
                Some(StuckInfo {
                    reason: StuckReason::NetworkStalled,
                    quiet_secs: probe.io_quiet_secs,
                    summary,
                    next_step: "Check internet connection and Steam CDN access".into(),
                    top_frames: Vec::new(),
                })
            }
            _ => None,
        },
        JoinStage::LaunchGame => {
            if snap.owner == JoinOwner::App && probe.process_alive && stage_elapsed_secs >= STUCK_PAYLOAD_ATTACH_SECS {
                Some(StuckInfo {
                    reason: StuckReason::PayloadNotLoaded,
                    quiet_secs: stage_elapsed_secs,
                    summary: format!("ARK is running ({stage_elapsed_secs}s) but OpenARK payload has not attached"),
                    next_step: "Check for a Steam startup dialog, verify d3d11.dll, or run OpenARK.exe repair".into(),
                    top_frames: Vec::new(),
                })
            } else {
                None
            }
        }
        JoinStage::BootGame => {
            let gt_quiet_secs = snap.totals.gt_quiet_ms / 1000;
            let all_quiet = gt_quiet_secs >= STUCK_BOOT_SECS
                && probe.stream_quiet_secs >= STUCK_BOOT_SECS
                && probe.os_read_quiet_secs >= STUCK_BOOT_SECS
                && probe.assets_quiet_secs >= STUCK_BOOT_SECS;
            all_quiet.then(|| {
                let quiet_secs = gt_quiet_secs
                    .min(probe.stream_quiet_secs)
                    .min(probe.os_read_quiet_secs)
                    .min(probe.assets_quiet_secs);
                StuckInfo {
                    reason: StuckReason::ThreadBlocked,
                    quiet_secs,
                    summary: format!("ARK startup blocked for {quiet_secs}s (no frame tick, I/O, or asset progress)"),
                    next_step: "Inspect top frames or restart ARK if it does not recover".into(),
                    top_frames: frames(),
                }
            })
        }
        JoinStage::QueryServer => {
            let limit = if snap.substate == StageSubstate::HandoverWaitingNewOwner {
                probe.handover_timeout_secs.unwrap_or(STUCK_HANDOVER_DEFAULT_SECS)
            } else {
                STUCK_A2S_SECS
            };
            (stage_elapsed_secs >= limit).then(|| {
                let summary = if snap.substate == StageSubstate::HandoverWaitingNewOwner {
                    format!("Handover server did not advertise new session within {stage_elapsed_secs}s")
                } else {
                    format!("Server did not reply to A2S query after {stage_elapsed_secs}s")
                };
                StuckInfo {
                    reason: StuckReason::A2sNoReply,
                    quiet_secs: stage_elapsed_secs,
                    summary,
                    next_step: "Check that the server is online and its query port is reachable".into(),
                    top_frames: Vec::new(),
                }
            })
        }
        JoinStage::SyncMods => {
            let has_remaining = snap.mods.as_ref().is_some_and(|m| m.ready < m.total);
            let stalled = has_remaining
                && probe.mod_bytes_quiet_secs >= STUCK_MOD_DOWNLOAD_SECS
                && probe.mod_files_quiet_secs >= STUCK_MOD_DOWNLOAD_SECS
                && probe.mod_status_quiet_secs >= STUCK_MOD_DOWNLOAD_SECS;
            if !stalled {
                return None;
            }
            let quiet_secs = probe
                .mod_bytes_quiet_secs
                .min(probe.mod_files_quiet_secs)
                .min(probe.mod_status_quiet_secs);
            let (source, stuck_ids) = match &snap.mods {
                Some(m) => {
                    let ids: Vec<String> = m
                        .items
                        .iter()
                        .filter(|i| !matches!(i.phase, ModItemPhase::Ready | ModItemPhase::Failed))
                        .take(4)
                        .map(|i| i.id.to_string())
                        .collect();
                    (m.source, ids)
                }
                None => (ModTransferSource::SteamCmd, Vec::new()),
            };
            let id_part = if stuck_ids.is_empty() {
                String::new()
            } else {
                format!(" (mod {})", stuck_ids.join(", "))
            };
            let next_step = match source {
                ModTransferSource::SteamCmd => "Check network/disk space or retry the join to restart SteamCMD",
                ModTransferSource::SteamWorkshop => "Check Steam downloads or retry the join",
                _ => "Check disk space and retry the join",
            };
            Some(StuckInfo {
                reason: StuckReason::ModDownloadStalled,
                quiet_secs,
                summary: format!("Mod download stalled via {}{id_part} for {quiet_secs}s", source.display_name()),
                next_step: next_step.into(),
                top_frames: Vec::new(),
            })
        }
        JoinStage::ConnectServer if !game_is_loading(snap) => {
            if snap.substate == StageSubstate::None || probe.substate_quiet_secs < STUCK_HANDSHAKE_SECS {
                return None;
            }
            let summary = if let Some(mod_id) = probe.missing_mod_id {
                format!("UE4 waiting on missing mod {mod_id} ({}s)", probe.substate_quiet_secs)
            } else {
                let after = match snap.substate {
                    StageSubstate::ConnectOpenSent => "opening connection",
                    StageSubstate::ConnectBrowseEntered => "entering travel",
                    StageSubstate::ConnectChallenge => "server challenge",
                    StageSubstate::ConnectTicketSigned => "Steam auth ticket",
                    StageSubstate::ConnectWelcome => "server welcome",
                    StageSubstate::ConnectModList => "server mod list",
                    _ => snap.substate.as_str(),
                };
                format!("Waiting on server after {after} ({}s)", probe.substate_quiet_secs)
            };
            Some(StuckInfo {
                reason: StuckReason::HandshakeTimeout,
                quiet_secs: probe.substate_quiet_secs,
                summary,
                next_step: "Check server availability, password, and required mods".into(),
                top_frames: Vec::new(),
            })
        }
        JoinStage::ConnectServer | JoinStage::LoadGameData | JoinStage::LoadMap => {
            // GameThread is legitimately blocked inside synchronous LoadGameMods / LoadMap;
            // only flag LoadStalled when stream bytes, OS read bytes, AND assets_opened all stop.
            let stalled = probe.stream_quiet_secs >= STUCK_LOAD_SECS
                && probe.os_read_quiet_secs >= STUCK_LOAD_SECS
                && probe.assets_quiet_secs >= STUCK_LOAD_SECS;
            stalled.then(|| {
                let quiet_secs = probe
                    .stream_quiet_secs
                    .min(probe.os_read_quiet_secs)
                    .min(probe.assets_quiet_secs);
                let item = snap
                    .progress
                    .current_item
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let summary = match item {
                    Some(asset) => format!("Load stalled in {} for {quiet_secs}s at {asset}", snap.stage.as_str()),
                    None => format!("Load stalled in {} for {quiet_secs}s (no I/O or asset progress)", snap.stage.as_str()),
                };
                StuckInfo {
                    reason: StuckReason::LoadStalled,
                    quiet_secs,
                    summary,
                    next_step: "Inspect top stack frames or restart ARK if loading does not resume".into(),
                    top_frames: frames(),
                }
            })
        }
        JoinStage::Spawning => {
            // SpawnCharacterCreation is player-paced and must NEVER be flagged stuck.
            if snap.substate != StageSubstate::SpawnWaitingPawn || probe.substate_quiet_secs < STUCK_SPAWN_SECS {
                return None;
            }
            let summary = match probe.spawn_context.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(ctx) => format!("Waiting for player pawn for {}s ({ctx})", probe.substate_quiet_secs),
                None => format!("Waiting for player pawn for {}s", probe.substate_quiet_secs),
            };
            Some(StuckInfo {
                reason: StuckReason::SpawnStalled,
                quiet_secs: probe.substate_quiet_secs,
                summary,
                next_step: "Wait briefly or reconnect if the server stopped replicating".into(),
                top_frames: Vec::new(),
            })
        }
        JoinStage::Idle
        | JoinStage::UpdatePayload
        | JoinStage::InWorld
        | JoinStage::Failed
        | JoinStage::Crashed
        | JoinStage::Closed => None,
    }
}

/// True when `UpdatePayload` has made no progress past the fail-open timeout (15 s).
pub const fn is_update_payload_stalled(quiet_secs: u64) -> bool {
    quiet_secs >= STUCK_UPDATE_PAYLOAD_SECS
}

/// Reconciles the latest snapshot with real OS process liveness and any detected UE4 crash.
///
/// Used by both the App GUI and CLI `game status`. Preserves `join_id`, the `stage` where ARK
/// died, and `completed_stages`.
pub fn reconcile_process(
    snap: Option<JoinSnapshot>,
    running: bool,
    exit_code: Option<i64>,
    crash: Option<JoinFailure>,
    now_unix_ms: u64,
) -> JoinSnapshot {
    if running {
        return snap.unwrap_or_else(|| JoinSnapshot {
            schema: JOIN_STATE_SCHEMA,
            stage: JoinStage::Idle,
            updated_unix_ms: now_unix_ms,
            ..Default::default()
        });
    }

    let mut s = snap.unwrap_or_else(|| JoinSnapshot {
        schema: JOIN_STATE_SCHEMA,
        stage: JoinStage::Idle,
        updated_unix_ms: now_unix_ms,
        ..Default::default()
    });
    if s.schema == 0 {
        s.schema = JOIN_STATE_SCHEMA;
    }

    // Pre-launch Tiny setup runs before ShooterGame.exe is spawned; not running is normal.
    if s.stage == JoinStage::SetupTiny && s.owner == JoinOwner::App {
        return s;
    }

    // If ARK was already marked Closed and a slow crashstack/dump landed later, upgrade to Crashed.
    if s.stage == JoinStage::Closed {
        if let Some(mut c) = crash {
            let died_in = s.failure.as_ref().map_or(JoinStage::Closed, |f| f.stage);
            c.kind = FailureKind::GameCrashed;
            if c.stage == JoinStage::Idle {
                c.stage = died_in;
            }
            c.exit_code = c.exit_code.or(exit_code);
            if c.summary.is_empty() {
                c.summary = "ARK crashed".to_string();
            }
            if c.next_step.is_empty() {
                c.next_step = "Run OpenARK.exe game crash for details".to_string();
            }
            s.stage = JoinStage::Crashed;
            s.stuck = None;
            s.failure = Some(c);
            s.updated_unix_ms = now_unix_ms;
            s.seq = s.seq.saturating_add(1);
        }
        return s;
    }

    // Existing terminal Failed / Crashed stays authoritative.
    if matches!(s.stage, JoinStage::Failed | JoinStage::Crashed) {
        return s;
    }

    // Idle with no crash stays Idle; Idle with an unattached crash surfaces Crashed.
    if s.stage == JoinStage::Idle {
        if let Some(mut c) = crash {
            c.kind = FailureKind::GameCrashed;
            c.exit_code = c.exit_code.or(exit_code);
            if c.summary.is_empty() {
                c.summary = "ARK crashed".to_string();
            }
            if c.next_step.is_empty() {
                c.next_step = "Run OpenARK.exe game crash for details".to_string();
            }
            s.stage = JoinStage::Crashed;
            s.failure = Some(c);
            s.updated_unix_ms = now_unix_ms;
            s.seq = s.seq.saturating_add(1);
        }
        return s;
    }

    // Active stage (`LaunchGame..=Spawning`) or `InWorld` when the process exited.
    let died_in = s.stage;
    s.stuck = None;
    s.updated_unix_ms = now_unix_ms;
    if s.started_unix_ms > 0 {
        s.elapsed_ms = now_unix_ms.saturating_sub(s.started_unix_ms);
    }
    s.seq = s.seq.saturating_add(1);

    if let Some(mut c) = crash {
        c.kind = FailureKind::GameCrashed;
        if c.stage == JoinStage::Idle {
            c.stage = died_in;
        }
        c.exit_code = c.exit_code.or(exit_code);
        if c.summary.is_empty() {
            c.summary = "ARK crashed".to_string();
        }
        if c.next_step.is_empty() {
            c.next_step = "Run OpenARK.exe game crash for details".to_string();
        }
        s.stage = JoinStage::Crashed;
        s.failure = Some(c);
    } else {
        s.stage = JoinStage::Closed;
        if died_in != JoinStage::InWorld || exit_code.is_some_and(|code| code != 0) {
            let summary = match exit_code {
                Some(code) if code != 0 => format!("ARK exited during {} (code {code})", died_in.as_str()),
                _ => format!("ARK closed during {}", died_in.as_str()),
            };
            s.failure = Some(JoinFailure {
                kind: FailureKind::ProcessExited,
                stage: died_in,
                summary,
                detail: None,
                next_step: "Rejoin the server or run OpenARK.exe game crash if it exited unexpectedly".into(),
                engine_code: None,
                exit_code,
                crash_files: Vec::new(),
                frames: Vec::new(),
            });
        }
    }
    s
}

/// Picks the closest valid kind in [`crate::diag_report::KINDS`] when `join_stage` / `join_progress`
/// are not yet listed in `diag_report::KINDS` (until Stage 111 adds them).
fn fallback_diag_kind(snap: &JoinSnapshot) -> &'static str {
    if snap.stage == JoinStage::Crashed {
        return "crash";
    }
    if let Some(f) = &snap.failure {
        return match f.kind {
            FailureKind::GameCrashed => "crash",
            FailureKind::ModSyncFailed | FailureKind::ModMismatch => "mods_failed",
            FailureKind::PayloadError => "payload_error",
            _ => "join_failure",
        };
    }
    if let Some(s) = &snap.stuck {
        return match s.reason {
            StuckReason::ModDownloadStalled => "mods_failed",
            StuckReason::NetworkStalled => "stream_failed",
            _ => "join_failure",
        };
    }
    "stream"
}

/// Deterministic conversion from [`JoinSnapshot`] into a scrubbed [`DiagEvent`].
///
/// Privacy invariants enforced by construction:
/// - `snap.target_address` and `snap.failure.crash_files` are never copied.
/// - `map` is stripped to the bare map name (URL options such as `?Password=...` or `?Name=...`
///   are dropped).
/// - `summary` and `frames` are scrubbed via [`Scrubber`] so any incidental IPs, passwords,
///   emails, SteamIDs, or user-folder paths never survive.
/// - Uses `kind` directly whenever it is in [`crate::diag_report::KINDS`]; for
///   [`DIAG_KIND_JOIN_STAGE`] / [`DIAG_KIND_JOIN_PROGRESS`] before Stage 111 adds them to
///   `diag_report::KINDS`, maps to a valid existing kind so `DiagReport::validate()` succeeds.
pub fn to_diag_event(snap: &JoinSnapshot, kind: &str, at: u64) -> DiagEvent {
    let effective_kind = if DIAG_KINDS.contains(&kind) {
        kind
    } else if matches!(kind, DIAG_KIND_JOIN_STAGE | DIAG_KIND_JOIN_PROGRESS) {
        fallback_diag_kind(snap)
    } else {
        kind
    };

    let scrubber = Scrubber::default();
    let raw_summary = display_line(snap);
    let summary = scrubber.scrub(&raw_summary);

    let mut ev = DiagEvent::new(effective_kind, at, summary);
    ev.map = snap
        .map
        .as_deref()
        .map(clean_map_name)
        .map(|m| scrubber.scrub(&m))
        .filter(|m| !m.is_empty());

    let detail = if let Some(f) = &snap.failure {
        let stage = if f.stage != JoinStage::Idle { f.stage } else { snap.stage };
        format!("{}:{}", stage.as_str(), f.kind.as_str())
    } else if let Some(s) = &snap.stuck {
        format!("{}:{}", snap.stage.as_str(), s.reason.as_str())
    } else if snap.substate != StageSubstate::None {
        format!("{}:{}", snap.stage.as_str(), snap.substate.as_str())
    } else {
        snap.stage.as_str().to_string()
    };
    ev.detail = Some(detail);

    let raw_frames: &[String] = match (&snap.failure, &snap.stuck) {
        (Some(f), _) if !f.frames.is_empty() => &f.frames,
        (_, Some(s)) if !s.top_frames.is_empty() => &s.top_frames,
        _ => &[],
    };
    ev.frames = raw_frames.iter().take(MAX_FRAMES).map(|f| scrubber.scrub(f)).collect();

    let mut put = |k: &str, v: f64| {
        if v.is_finite() {
            ev.stats.insert(k.to_string(), v);
        }
    };
    put("elapsed_ms", snap.elapsed_ms as f64);
    put("stage_elapsed_ms", snap.stage_elapsed_ms as f64);
    put("bytes_done", snap.progress.bytes_done as f64);
    if let Some(expected) = snap.progress.bytes_expected {
        put("bytes_expected", expected as f64);
    }
    put("read_bps", snap.progress.read_bps as f64);
    put("net_bps", snap.progress.net_bps as f64);
    if let Some(eta) = snap.progress.eta_secs {
        put("eta_secs", eta as f64);
    }
    if let Some(mods) = &snap.mods {
        put("mods_ready", mods.ready as f64);
        put("mods_total", mods.total as f64);
    }
    let assets_opened = if snap.totals.assets_opened > 0 {
        snap.totals.assets_opened
    } else if matches!(snap.stage, JoinStage::BootGame | JoinStage::LoadGameData | JoinStage::LoadMap) {
        snap.progress.items_done
    } else {
        0
    };
    put("assets_opened", assets_opened as f64);
    put("ram_mb", snap.totals.ram_mb as f64);
    put("gt_quiet_ms", snap.totals.gt_quiet_ms as f64);

    ev
}

struct ColdMapSpec {
    key: &'static str,
    display_name: &'static str,
    aliases: &'static [&'static str],
    bytes: u64,
    assets: u64,
}

/// Cold Tiny `(bytes, assets)` baselines for all 13 official ASE maps.
/// Derived from `site/ase-sample.json` footprints × `0.16` travel fraction (`tools/tiny-assumptions.ts`)
/// with shared-pool floors for custom maps whose bulk lives in `PrimalEarth`.
const ALL_13_MAP_BASELINES: &[ColdMapSpec] = &[
    ColdMapSpec {
        key: "theisland",
        display_name: "The Island",
        aliases: &["theisland", "theislandsubmaps", "theisland_sharedassets", "island"],
        bytes: 2_960 * MIB,
        assets: 12_000,
    },
    ColdMapSpec {
        key: "thecenter",
        display_name: "The Center",
        aliases: &["thecenter", "center"],
        bytes: 1_800 * MIB,
        assets: 9_500,
    },
    ColdMapSpec {
        key: "scorchedearth",
        display_name: "Scorched Earth",
        aliases: &["scorchedearth", "scorchedearth_p", "scorched", "se"],
        bytes: 1_400 * MIB,
        assets: 8_000,
    },
    ColdMapSpec {
        key: "ragnarok",
        display_name: "Ragnarok",
        aliases: &["ragnarok", "rag"],
        bytes: 4_290 * MIB,
        assets: 15_000,
    },
    ColdMapSpec {
        key: "aberration",
        display_name: "Aberration",
        aliases: &["aberration", "aberration_p", "ab"],
        bytes: 4_060 * MIB,
        assets: 14_500,
    },
    ColdMapSpec {
        key: "extinction",
        display_name: "Extinction",
        aliases: &["extinction", "ext"],
        bytes: 5_150 * MIB,
        assets: 16_500,
    },
    ColdMapSpec {
        key: "valguero",
        display_name: "Valguero",
        aliases: &["valguero", "valguero_p", "val"],
        bytes: 1_900 * MIB,
        assets: 10_000,
    },
    ColdMapSpec {
        key: "genesis",
        display_name: "Genesis: Part 1",
        aliases: &["genesis", "genesis1", "gen1", "genesis_p"],
        bytes: 5_830 * MIB,
        assets: 18_000,
    },
    ColdMapSpec {
        key: "crystalisles",
        display_name: "Crystal Isles",
        aliases: &["crystalisles", "crystal", "ci"],
        bytes: 2_100 * MIB,
        assets: 10_500,
    },
    ColdMapSpec {
        key: "gen2",
        display_name: "Genesis: Part 2",
        aliases: &["gen2", "genesis2", "genesis_2", "genesispart2"],
        bytes: 10_570 * MIB,
        assets: 24_000,
    },
    ColdMapSpec {
        key: "lostisland",
        display_name: "Lost Island",
        aliases: &["lostisland", "lost"],
        bytes: 2_400 * MIB,
        assets: 11_500,
    },
    ColdMapSpec {
        key: "fjordur",
        display_name: "Fjordur",
        aliases: &["fjordur", "fjordurofficial", "fjord"],
        bytes: 2_500 * MIB,
        assets: 12_000,
    },
    ColdMapSpec {
        key: "aquatica",
        display_name: "Aquatica (Abyss)",
        aliases: &["aquatica", "abyss", "aq"],
        bytes: 7_500 * MIB,
        assets: 20_000,
    },
];

/// Shipped cold `(bytes, assets)` baselines for a first-ever cold Tiny join before
/// `stage-sizes.json` has recorded an exact run.
///
/// Callers must set `ProgressMetric::expected_is_estimate = true` when using these baselines,
/// and replace them with exact recorded numbers from `stage-sizes.json` once available.
pub fn cold_baseline(stage: JoinStage, map_key: Option<&str>) -> Option<(u64, u64)> {
    match stage {
        JoinStage::BootGame => Some((235 * MIB, 200)),
        JoinStage::LoadGameData => Some((4_608 * MIB, 40_500)),
        JoinStage::LoadMap => {
            let key = map_key.and_then(canonical_map_key)?;
            ALL_13_MAP_BASELINES
                .iter()
                .find(|m| m.key == key)
                .map(|m| (m.bytes, m.assets))
        }
        _ => None,
    }
}

/// Strips UE4 package prefixes, `.umap` suffix, and URL query parameters (`?Password=...`).
pub fn clean_map_name(raw: &str) -> String {
    let without_query = raw.trim().split('?').next().unwrap_or("");
    let tail = without_query.rsplit(['/', '\\']).next().unwrap_or(without_query);
    let trimmed = tail.strip_suffix(".umap").or_else(|| tail.strip_suffix(".UMAP")).unwrap_or(tail);
    trimmed.trim().to_string()
}

/// Resolves an official ASE map name, UE path, or alias to its canonical lowercase key.
pub fn canonical_map_key(name: &str) -> Option<&'static str> {
    let clean = clean_map_name(name).to_ascii_lowercase();
    if clean.is_empty() {
        return None;
    }
    ALL_13_MAP_BASELINES
        .iter()
        .find(|m| m.key == clean || m.aliases.contains(&clean.as_str()))
        .map(|m| m.key)
}

fn map_display_name(raw: &str) -> String {
    let clean = clean_map_name(raw);
    if clean.is_empty() {
        return String::new();
    }
    if let Some(key) = canonical_map_key(&clean)
        && let Some(spec) = ALL_13_MAP_BASELINES.iter().find(|m| m.key == key)
    {
        return spec.display_name.to_string();
    }
    clean
}

/// Formats bytes for player-facing text (`1.47 GB`, `412 MB`, `23.0 MB`).
pub fn fmt_bytes(bytes: u64) -> String {
    if bytes >= GIB {
        let gb = bytes as f64 / GIB as f64;
        if gb >= 10.0 {
            format!("{gb:.1} GB")
        } else {
            format!("{gb:.2} GB")
        }
    } else {
        let mb = bytes as f64 / MIB as f64;
        if mb >= 100.0 {
            format!("{mb:.0} MB")
        } else {
            format!("{mb:.1} MB")
        }
    }
}

fn fmt_rate_bps(bps: u64) -> String {
    format!("{:.1} MB/s", bps as f64 / MIB as f64)
}

/// Formats durations (`2:15`, `1:05:03`).
pub fn fmt_duration(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, (secs / 60) % 60, secs % 60)
    } else {
        format!("{}:{:02}", secs / 60, secs % 60)
    }
}

#[cfg(test)]
mod tests {
    /// The bytes `openark-blood-ui` writes (its `app_tests.blood` pins the same string): one unknown
    /// field value and the payload deletes the request, password included.
    #[test]
    fn blood_app_join_request_is_accepted() {
        let json = r#"{"schema":1,"join_id":"jid-1","source":"app_button","server_label":"Fjordur","address":"203.0.113.11:7783","query_port":27018,"expected_map":"Fjordur","password":"hunter2!","started_unix_ms":1700000000000}"#;
        let req: super::JoinRequest = serde_json::from_str(json).unwrap();
        assert_eq!(req.source, super::JoinSource::AppButton);
        assert_eq!(req.password.as_deref(), Some("hunter2!"));
        assert_eq!(serde_json::to_string(&req).unwrap(), json);
        let cli = r#"{"schema":1,"join_id":"c","source":"cli_join","server_label":"Old haunt","address":"203.0.113.9:0","query_port":27015,"expected_map":null,"started_unix_ms":5}"#;
        assert_eq!(serde_json::from_str::<super::JoinRequest>(cli).unwrap().source, super::JoinSource::CliJoin);
    }

    use super::*;
    use crate::diag_report::{DiagReport, SCHEMA as DIAG_SCHEMA};

    #[test]
    fn cold_byte_bound_eta_and_fraction() {
        let mut m = ProgressMetric {
            bytes_done: 1_500 * MIB,
            bytes_expected: Some(4_500 * MIB),
            read_bps: 25 * MIB,
            items_done: 5_000,
            items_expected: Some(30_800),
            items_per_sec: 100.0,
            expected_is_estimate: true,
            ..Default::default()
        };
        compute_progress(&mut m, false);
        let frac = m.fraction.expect("byte fraction");
        assert!((frac - (1.0 / 3.0)).abs() < 0.001, "got {frac}");
        // Remaining 3000 MiB at 25 MiB/s = 120 s.
        assert_eq!(m.eta_secs, Some(120));

        // Below 64 KiB/s floor with no item rate drops ETA while keeping byte fraction.
        let mut slow = ProgressMetric {
            bytes_done: 100 * MIB,
            bytes_expected: Some(400 * MIB),
            read_bps: MIN_ETA_READ_BPS - 1,
            ..Default::default()
        };
        compute_progress(&mut slow, false);
        assert_eq!(slow.fraction, Some(0.25));
        assert_eq!(slow.eta_secs, None);
    }

    #[test]
    fn warm_asset_bound_eta_falls_back_when_local_files_unpacked() {
        // Warm Tiny / Full: stream read_bps is 0 (files unpacked on disk), items_per_sec drives ETA.
        let mut m = ProgressMetric {
            bytes_done: 0,
            bytes_expected: Some(4_608 * MIB),
            read_bps: 0,
            items_done: 15_400,
            items_expected: Some(30_800),
            items_per_sec: 308.0,
            ..Default::default()
        };
        compute_progress(&mut m, false);
        assert_eq!(m.fraction, Some(0.5));
        assert_eq!(m.eta_secs, Some(50));

        // Finished forces 1.0 and 0s ETA.
        compute_progress(&mut m, true);
        assert_eq!(m.fraction, Some(1.0));
        assert_eq!(m.eta_secs, Some(0));

        // NaN/Inf item rate never produces an ETA.
        let mut bad = ProgressMetric {
            items_done: 10,
            items_expected: Some(100),
            items_per_sec: f32::NAN,
            ..Default::default()
        };
        compute_progress(&mut bad, false);
        assert_eq!(bad.fraction, Some(0.1));
        assert_eq!(bad.eta_secs, None);
    }

    #[test]
    fn almost_done_caps_fraction_drops_eta_and_never_jumps_expected_up() {
        let expected = 4_608 * MIB;
        let mut m = ProgressMetric {
            bytes_done: expected + 250 * MIB,
            bytes_expected: Some(expected),
            read_bps: 20 * MIB,
            expected_is_estimate: true,
            ..Default::default()
        };
        compute_progress(&mut m, false);
        assert_eq!(m.fraction, Some(MAX_ACTIVE_FRACTION));
        assert_eq!(m.eta_secs, None);
        assert_eq!(m.bytes_expected, Some(expected), "expected must never creep upward");

        let snap = JoinSnapshot {
            stage: JoinStage::LoadGameData,
            progress: m,
            mods: Some(ModSyncSummary { ready: 8, total: 8, ..Default::default() }),
            ..Default::default()
        };
        let line = display_line(&snap);
        assert!(line.contains("almost done"), "line={line}");
        assert!(!line.contains(" / "), "past expected must drop total: {line}");

        // Same invariant in item-bound mode.
        let mut items = ProgressMetric {
            items_done: 31_200,
            items_expected: Some(30_800),
            items_per_sec: 250.0,
            ..Default::default()
        };
        compute_progress(&mut items, false);
        assert_eq!(items.fraction, Some(MAX_ACTIVE_FRACTION));
        assert_eq!(items.eta_secs, None);
        assert_eq!(items.items_expected, Some(30_800));
        let item_snap = JoinSnapshot { stage: JoinStage::LoadMap, map: Some("TheIsland".into()), progress: items, ..Default::default() };
        let item_line = display_line(&item_snap);
        assert!(item_line.contains("almost done"), "item_line={item_line}");
        assert!(!item_line.contains(" / "), "past expected must drop item total: {item_line}");
    }

    #[test]
    fn stepper_mapping_and_cold_baselines_cover_all_stages_and_13_maps() {
        assert_eq!(stepper_index(JoinStage::SetupTiny, true), Some((0, STEPPER_WITH_SETUP)));
        assert_eq!(stepper_index(JoinStage::ConnectServer, true), Some((1, STEPPER_WITH_SETUP)));
        assert_eq!(stepper_index(JoinStage::SyncMods, true), Some((2, STEPPER_WITH_SETUP)));
        assert_eq!(stepper_index(JoinStage::LoadGameData, true), Some((3, STEPPER_WITH_SETUP)));
        assert_eq!(stepper_index(JoinStage::LoadMap, true), Some((3, STEPPER_WITH_SETUP)));
        assert_eq!(stepper_index(JoinStage::InWorld, true), Some((4, STEPPER_WITH_SETUP)));
        assert_eq!(stepper_index(JoinStage::Failed, true), None);

        assert_eq!(stepper_index(JoinStage::ConnectServer, false), Some((0, STEPPER_LAUNCHED)));
        assert_eq!(stepper_index(JoinStage::SyncMods, false), Some((1, STEPPER_LAUNCHED)));
        assert_eq!(stepper_index(JoinStage::LoadGameData, false), Some((2, STEPPER_LAUNCHED)));
        assert_eq!(stepper_index(JoinStage::LoadMap, false), Some((3, STEPPER_LAUNCHED)));
        assert_eq!(stepper_index(JoinStage::Spawning, false), Some((4, STEPPER_LAUNCHED)));
        assert_eq!(stepper_index(JoinStage::Idle, false), None);

        assert_eq!(cold_baseline(JoinStage::BootGame, None), Some((235 * MIB, 200)));
        assert_eq!(cold_baseline(JoinStage::LoadGameData, None), Some((4_608 * MIB, 40_500)));
        assert_eq!(cold_baseline(JoinStage::ConnectServer, None), None);
        assert_eq!(cold_baseline(JoinStage::LoadMap, Some("CustomWorkshopMap")), None);

        let all_13 = [
            "TheIsland", "TheCenter", "ScorchedEarth_P", "Ragnarok", "Aberration_P", "Extinction",
            "Valguero_P", "Genesis", "CrystalIsles", "Gen2", "LostIsland", "FjordurOfficial", "Abyss",
        ];
        for map in all_13 {
            let (b, a) = cold_baseline(JoinStage::LoadMap, Some(map)).unwrap_or_else(|| panic!("missing baseline for {map}"));
            assert!(b >= 1_000 * MIB && a >= 5_000, "{map}: ({b}, {a})");
        }
        assert_eq!(
            cold_baseline(JoinStage::LoadMap, Some("/Game/Maps/TheIslandSubMaps/TheIsland.umap?Password=x")),
            cold_baseline(JoinStage::LoadMap, Some("theisland"))
        );
    }

    #[test]
    fn every_stuck_predicate_fires_only_on_exact_condition() {
        // 1. SetupTiny / TinyUnlockSteam -> WaitingOnUserOrOwnership at 180s
        let mut s = JoinSnapshot {
            stage: JoinStage::SetupTiny,
            substate: StageSubstate::TinyUnlockSteam,
            stage_elapsed_ms: 179_000,
            ..Default::default()
        };
        assert!(detect_stuck(&s, &StuckProbe::default()).is_none());
        s.stage_elapsed_ms = 180_000;
        let st = detect_stuck(&s, &StuckProbe::default()).expect("unlock stuck");
        assert_eq!(st.reason, StuckReason::WaitingOnUserOrOwnership);

        // 2. SetupTiny / TinyDownloadCore -> NetworkStalled at 30s quiet
        let s = JoinSnapshot { stage: JoinStage::SetupTiny, substate: StageSubstate::TinyDownloadCore, ..Default::default() };
        assert!(detect_stuck(&s, &StuckProbe { io_quiet_secs: 29, ..Default::default() }).is_none());
        let st = detect_stuck(
            &s,
            &StuckProbe { io_quiet_secs: 30, last_error: Some("CDN 503".into()), ..Default::default() },
        )
        .expect("network stalled");
        assert_eq!(st.reason, StuckReason::NetworkStalled);
        assert!(st.summary.contains("CDN 503"));

        // 3. LaunchGame -> PayloadNotLoaded when App owns & alive > 30s
        let s = JoinSnapshot {
            owner: JoinOwner::App,
            stage: JoinStage::LaunchGame,
            stage_elapsed_ms: 30_000,
            ..Default::default()
        };
        assert!(detect_stuck(&s, &StuckProbe { process_alive: false, ..Default::default() }).is_none());
        let st = detect_stuck(&s, &StuckProbe { process_alive: true, ..Default::default() }).expect("payload not loaded");
        assert_eq!(st.reason, StuckReason::PayloadNotLoaded);

        // 4. BootGame -> ThreadBlocked only when gt_quiet AND stream AND os_read AND assets all >= 30s
        let s = JoinSnapshot {
            stage: JoinStage::BootGame,
            totals: StreamTotals { gt_quiet_ms: 30_000, ..Default::default() },
            ..Default::default()
        };
        let active_io = StuckProbe {
            stream_quiet_secs: 30,
            os_read_quiet_secs: 5,
            assets_quiet_secs: 30,
            ..Default::default()
        };
        assert!(detect_stuck(&s, &active_io).is_none());
        let blocked = StuckProbe {
            stream_quiet_secs: 30,
            os_read_quiet_secs: 35,
            assets_quiet_secs: 32,
            top_frames: vec!["ShooterGame.exe+0x1234".into()],
            ..Default::default()
        };
        let st = detect_stuck(&s, &blocked).expect("boot blocked");
        assert_eq!(st.reason, StuckReason::ThreadBlocked);
        assert_eq!(st.top_frames, vec!["ShooterGame.exe+0x1234"]);

        // 5. QueryServer -> A2sNoReply at 5s (normal) or handover_timeout_secs (handover)
        let s = JoinSnapshot { stage: JoinStage::QueryServer, stage_elapsed_ms: 5_000, ..Default::default() };
        let st = detect_stuck(&s, &StuckProbe::default()).expect("a2s");
        assert_eq!(st.reason, StuckReason::A2sNoReply);
        let h = JoinSnapshot {
            stage: JoinStage::QueryServer,
            substate: StageSubstate::HandoverWaitingNewOwner,
            stage_elapsed_ms: 10_000,
            ..Default::default()
        };
        assert!(detect_stuck(&h, &StuckProbe { handover_timeout_secs: Some(15), ..Default::default() }).is_none());
        assert_eq!(
            detect_stuck(&h, &StuckProbe { handover_timeout_secs: Some(10), ..Default::default() }).unwrap().reason,
            StuckReason::A2sNoReply
        );

        // 6. SyncMods -> ModDownloadStalled naming mod ID and source
        let s = JoinSnapshot {
            stage: JoinStage::SyncMods,
            mods: Some(ModSyncSummary {
                ready: 2,
                total: 3,
                source: ModTransferSource::SteamCmd,
                items: vec![
                    ModItemProgress { id: 111, phase: ModItemPhase::Ready, ..Default::default() },
                    ModItemProgress { id: 731604991, phase: ModItemPhase::Downloading, ..Default::default() },
                ],
            }),
            ..Default::default()
        };
        let moving = StuckProbe { mod_bytes_quiet_secs: 30, mod_files_quiet_secs: 2, mod_status_quiet_secs: 30, ..Default::default() };
        assert!(detect_stuck(&s, &moving).is_none());
        let stuck_mods = StuckProbe { mod_bytes_quiet_secs: 30, mod_files_quiet_secs: 30, mod_status_quiet_secs: 30, ..Default::default() };
        let st = detect_stuck(&s, &stuck_mods).expect("mod stalled");
        assert_eq!(st.reason, StuckReason::ModDownloadStalled);
        assert!(st.summary.contains("SteamCMD") && st.summary.contains("731604991"), "{}", st.summary);

        // 7. ConnectServer -> HandshakeTimeout at 20s naming last substate or missing mod
        let s = JoinSnapshot { stage: JoinStage::ConnectServer, substate: StageSubstate::ConnectTicketSigned, ..Default::default() };
        assert!(detect_stuck(&s, &StuckProbe { substate_quiet_secs: 19, ..Default::default() }).is_none());
        let st = detect_stuck(&s, &StuckProbe { substate_quiet_secs: 20, ..Default::default() }).expect("handshake");
        assert_eq!(st.reason, StuckReason::HandshakeTimeout);
        assert!(st.summary.contains("Steam auth ticket"), "{}", st.summary);
        let st_mod = detect_stuck(&s, &StuckProbe { substate_quiet_secs: 20, missing_mod_id: Some(889745138), ..Default::default() }).unwrap();
        assert!(st_mod.summary.contains("889745138"), "{}", st_mod.summary);

        // Join loads ARK's own files before it contacts the server: say so.
        let s = JoinSnapshot {
            totals: StreamTotals { gt_quiet_ms: 20_000, ..Default::default() },
            stage: JoinStage::ConnectServer,
            substate: StageSubstate::ConnectOpenSent,
            ..Default::default()
        };
        assert!(detect_stuck(&s, &StuckProbe { substate_quiet_secs: 20, ..Default::default() }).is_none());
        assert!(display_line(&s).contains("Loading ARK's game files"), "{}", display_line(&s));

        // 8. LoadGameData & LoadMap -> LoadStalled ignores gt_quiet_ms alone; needs all 3 quiet >= 30s
        let s = JoinSnapshot {
            stage: JoinStage::LoadGameData,
            totals: StreamTotals { gt_quiet_ms: 400_000, ..Default::default() },
            progress: ProgressMetric { current_item: Some("PrimalGameData_BP.uasset".into()), ..Default::default() },
            ..Default::default()
        };
        let active_assets = StuckProbe { stream_quiet_secs: 60, os_read_quiet_secs: 60, assets_quiet_secs: 0, ..Default::default() };
        assert!(detect_stuck(&s, &active_assets).is_none(), "warm CPU-bound load opening assets is NOT stuck");
        let stalled_load = StuckProbe {
            stream_quiet_secs: 30,
            os_read_quiet_secs: 30,
            assets_quiet_secs: 30,
            top_frames: vec!["UShooterEngine::LoadGameMods+0x40".into()],
            ..Default::default()
        };
        let st = detect_stuck(&s, &stalled_load).expect("load stalled");
        assert_eq!(st.reason, StuckReason::LoadStalled);
        assert!(st.summary.contains("PrimalGameData_BP.uasset"), "{}", st.summary);
        assert_eq!(st.top_frames.len(), 1);

        // 9. Spawning -> SpawnStalled for SpawnWaitingPawn at 30s, NEVER for SpawnCharacterCreation
        let waiting = JoinSnapshot { stage: JoinStage::Spawning, substate: StageSubstate::SpawnWaitingPawn, ..Default::default() };
        let st = detect_stuck(
            &waiting,
            &StuckProbe { substate_quiet_secs: 30, spawn_context: Some("has_controller=false".into()), ..Default::default() },
        )
        .expect("spawn stalled");
        assert_eq!(st.reason, StuckReason::SpawnStalled);
        assert!(st.summary.contains("has_controller=false"));

        let char_create = JoinSnapshot { stage: JoinStage::Spawning, substate: StageSubstate::SpawnCharacterCreation, ..Default::default() };
        assert!(detect_stuck(&char_create, &StuckProbe { substate_quiet_secs: 600, ..Default::default() }).is_none());
    }

    #[test]
    fn reconcile_process_preserves_join_id_stage_and_completed_stages() {
        let base = JoinSnapshot {
            schema: JOIN_STATE_SCHEMA,
            join_id: "join-42".into(),
            seq: 7,
            owner: JoinOwner::Payload,
            stage: JoinStage::LoadGameData,
            started_unix_ms: 1_000,
            completed_stages: vec![StageTiming { stage: JoinStage::SyncMods, duration_ms: 12_000, ..Default::default() }],
            ..Default::default()
        };

        // Running keeps live snapshot untouched.
        assert_eq!(reconcile_process(Some(base.clone()), true, None, None, 50_000), base);

        // Clean exit mid-load records Closed + ProcessExited with died stage.
        let closed = reconcile_process(Some(base.clone()), false, Some(0), None, 50_000);
        assert_eq!(closed.stage, JoinStage::Closed);
        assert_eq!(closed.join_id, "join-42");
        assert_eq!(closed.completed_stages.len(), 1);
        assert_eq!(closed.seq, 8);
        assert_eq!(closed.elapsed_ms, 49_000);
        let f = closed.failure.as_ref().expect("process exited failure");
        assert_eq!(f.kind, FailureKind::ProcessExited);
        assert_eq!(f.stage, JoinStage::LoadGameData);

        // Late crash arrival upgrades Closed -> Crashed while preserving died stage.
        let crash = JoinFailure {
            summary: "Access violation".into(),
            frames: vec!["ShooterGame.exe+0x22a45f8".into()],
            crash_files: vec![r"C:\Users\jdoe\Saved\Logs\Dump.dmp".into()], // public-leak: ok
            ..Default::default()
        };
        let upgraded = reconcile_process(Some(closed), false, Some(-1073741819), Some(crash.clone()), 52_000);
        assert_eq!(upgraded.stage, JoinStage::Crashed);
        assert_eq!(upgraded.join_id, "join-42");
        assert_eq!(upgraded.failure.as_ref().unwrap().stage, JoinStage::LoadGameData);
        assert_eq!(upgraded.failure.as_ref().unwrap().exit_code, Some(-1073741819));

        // Direct crash from active stage records Crashed + died stage.
        let crashed = reconcile_process(Some(base), false, Some(-1073741819), Some(crash), 55_000);
        assert_eq!(crashed.stage, JoinStage::Crashed);
        assert_eq!(crashed.failure.as_ref().unwrap().stage, JoinStage::LoadGameData);

        // App-owned SetupTiny with ARK not running yet is normal (must NOT mark Closed).
        let setup = JoinSnapshot {
            schema: JOIN_STATE_SCHEMA,
            join_id: "join-setup".into(),
            owner: JoinOwner::App,
            stage: JoinStage::SetupTiny,
            substate: StageSubstate::TinyDownloadCore,
            ..Default::default()
        };
        assert_eq!(reconcile_process(Some(setup.clone()), false, None, None, 60_000), setup);
    }

    #[test]
    fn serde_defaults_tolerate_older_minimal_json_and_redact_password_in_debug() {
        let minimal_snap = r#"{"join_id":"old-1","stage":"load_game_data"}"#;
        let parsed: JoinSnapshot = serde_json::from_str(minimal_snap).expect("older snapshot");
        assert_eq!(parsed.join_id, "old-1");
        assert_eq!(parsed.stage, JoinStage::LoadGameData);
        assert_eq!(parsed.owner, JoinOwner::App);
        assert_eq!(parsed.substate, StageSubstate::None);
        assert_eq!(parsed.progress.bytes_done, 0);
        assert!(parsed.completed_stages.is_empty());

        let minimal_stuck = r#"{"quiet_secs":45}"#;
        let stuck: StuckInfo = serde_json::from_str(minimal_stuck).expect("older stuck");
        assert_eq!(stuck.quiet_secs, 45);

        let req = JoinRequest {
            schema: JOIN_STATE_SCHEMA,
            join_id: "j-1".into(),
            address: "203.0.113.166:7777".into(),
            query_port: 27015,
            password: Some("hunter2".into()),
            ..Default::default()
        };
        let dbg = format!("{req:?}");
        assert!(!dbg.contains("hunter2"), "Debug leaked password: {dbg}");
        assert!(dbg.contains("<redacted>"), "{dbg}");

        let no_pw = JoinRequest { password: None, ..req.clone() };
        let json = serde_json::to_string(&no_pw).unwrap();
        assert!(!json.contains("password"), "None password must skip serializing: {json}");
        assert_eq!(serde_json::from_str::<JoinRequest>(&json).unwrap(), no_pw);
    }

    #[test]
    fn to_diag_event_scrubs_address_password_and_crash_files_and_validates() {
        let snap = JoinSnapshot {
            schema: JOIN_STATE_SCHEMA,
            join_id: "j-priv".into(),
            owner: JoinOwner::Payload,
            target_label: "NoisemakerJon".into(),
            target_address: Some("203.0.113.166:7777".into()),
            map: Some("/Game/Maps/TheIslandSubMaps/TheIsland?Password=SuperSecretPw?Name=Jon".into()),
            stage: JoinStage::Crashed,
            substate: StageSubstate::ConnectTicketSigned,
            elapsed_ms: 95_000,
            stage_elapsed_ms: 12_000,
            progress: ProgressMetric {
                bytes_done: 1_500 * MIB,
                bytes_expected: Some(4_608 * MIB),
                read_bps: 20 * MIB,
                net_bps: 10 * MIB,
                eta_secs: Some(150),
                ..Default::default()
            },
            mods: Some(ModSyncSummary { ready: 7, total: 8, ..Default::default() }),
            failure: Some(JoinFailure {
                kind: FailureKind::GameCrashed,
                stage: JoinStage::LoadGameData,
                summary: r"Fault at 203.0.113.166 password=SuperSecretPw in C:\Users\jdoe\dump.dmp".into(), // public-leak: ok
                next_step: "Check crash".into(),
                crash_files: vec![r"C:\Users\jdoe\Saved\Logs\Crash_12345.dmp".into()], // public-leak: ok
                frames: vec![r"ShooterGame.exe+0x10 (C:\Users\jdoe\src\main.cpp)".into()], // public-leak: ok
                ..Default::default()
            }),
            totals: StreamTotals { assets_opened: 12_345, ram_mb: 6_400, gt_quiet_ms: 42_000, ..Default::default() },
            ..Default::default()
        };

        for kind in [DIAG_KIND_JOIN_STAGE, DIAG_KIND_JOIN_PROGRESS] {
            let ev = to_diag_event(&snap, kind, 1_700_000_000);
            let rendered = format!("{ev:?}");
            assert!(!rendered.contains("203.0.113.166"), "address leaked: {rendered}");
            assert!(!rendered.contains("SuperSecretPw"), "password leaked: {rendered}");
            assert!(!rendered.contains("Crash_12345.dmp"), "crash_files leaked: {rendered}");
            assert!(!rendered.contains("jdoe"), "user path leaked: {rendered}");
            #[cfg(feature = "serde")]
            {
                let serialized = serde_json::to_string(&ev).unwrap();
                assert!(!serialized.contains("203.0.113.166"), "address leaked in json: {serialized}");
                assert!(!serialized.contains("SuperSecretPw"), "password leaked in json: {serialized}");
                assert!(!serialized.contains("Crash_12345.dmp"), "crash_files leaked in json: {serialized}");
                assert!(!serialized.contains("jdoe"), "user path leaked in json: {serialized}");
            }
            assert_eq!(ev.map.as_deref(), Some("TheIsland"));
            assert_eq!(ev.detail.as_deref(), Some("load_game_data:game_crashed"));
            assert_eq!(ev.stats.get("elapsed_ms"), Some(&95_000.0));
            assert_eq!(ev.stats.get("mods_ready"), Some(&7.0));
            assert_eq!(ev.stats.get("mods_total"), Some(&8.0));
            assert_eq!(ev.stats.get("assets_opened"), Some(&12_345.0));
            assert_eq!(ev.stats.get("ram_mb"), Some(&6_400.0));
            assert_eq!(ev.stats.get("gt_quiet_ms"), Some(&42_000.0));

            let report = DiagReport {
                schema: DIAG_SCHEMA,
                source: "client".into(),
                install_id: "dr-0123456789abcdef".into(),
                app_version: "v0.1.17".into(),
                mode: "tiny".into(),
                sent_at: 1_700_000_001,
                events: vec![ev],
                ..Default::default()
            };
            assert_eq!(report.validate(), Ok(()), "kind={kind} must produce a valid DiagReport");
        }

        // Active, stuck, failed, and in-world snapshots all produce valid DiagReports.
        let cases = [
            JoinSnapshot { stage: JoinStage::LoadGameData, map: Some("TheIsland".into()), ..Default::default() },
            JoinSnapshot {
                stage: JoinStage::SyncMods,
                stuck: Some(StuckInfo { reason: StuckReason::ModDownloadStalled, summary: "stalled".into(), ..Default::default() }),
                ..Default::default()
            },
            JoinSnapshot {
                stage: JoinStage::Failed,
                failure: Some(JoinFailure { kind: FailureKind::InvalidPassword, stage: JoinStage::ConnectServer, summary: "bad pw".into(), ..Default::default() }),
                ..Default::default()
            },
            JoinSnapshot {
                stage: JoinStage::Failed,
                failure: Some(JoinFailure { kind: FailureKind::PayloadError, stage: JoinStage::UpdatePayload, summary: "bad sig".into(), ..Default::default() }),
                ..Default::default()
            },
            JoinSnapshot { stage: JoinStage::InWorld, map: Some("TheIsland".into()), elapsed_ms: 65_000, ..Default::default() },
        ];
        for case in &cases {
            let ev = to_diag_event(case, DIAG_KIND_JOIN_STAGE, 1_700_000_000);
            let report = DiagReport {
                schema: DIAG_SCHEMA,
                source: "client".into(),
                install_id: "dr-0123456789abcdef".into(),
                app_version: "v0.1.17".into(),
                mode: "tiny".into(),
                sent_at: 1_700_000_001,
                events: vec![ev],
                ..Default::default()
            };
            assert_eq!(report.validate(), Ok(()), "stage={:?}", case.stage);
        }
    }

    #[test]
    fn display_title_and_line_cover_cold_warm_spawn_and_in_world() {
        let mut cold_prog = ProgressMetric {
            bytes_done: 1_505 * MIB,
            bytes_expected: Some(4_608 * MIB),
            read_bps: 23 * MIB,
            expected_is_estimate: true,
            ..Default::default()
        };
        compute_progress(&mut cold_prog, false);
        let cold = JoinSnapshot {
            stage: JoinStage::LoadGameData,
            mods: Some(ModSyncSummary { ready: 8, total: 8, ..Default::default() }),
            progress: cold_prog,
            ..Default::default()
        };
        assert_eq!(display_title(&cold), "Loading game data & 8 mods");
        let line = display_line(&cold);
        assert!(line.contains("Loading game data & 8 mods"), "{line}");
        assert!(line.contains("~4.50 GB"), "{line}");
        assert!(line.contains("33%"), "{line}");
        assert!(line.contains("23.0 MB/s"), "{line}");
        assert!(line.contains("left"), "{line}");

        let char_create = JoinSnapshot {
            stage: JoinStage::Spawning,
            substate: StageSubstate::SpawnCharacterCreation,
            map: Some("TheIsland".into()),
            ..Default::default()
        };
        assert_eq!(display_title(&char_create), "Choose a spawn point in ARK");
        assert_eq!(display_line(&char_create), "Choose a spawn point in ARK");

        let in_world = JoinSnapshot {
            stage: JoinStage::InWorld,
            map: Some("TheIsland".into()),
            elapsed_ms: 135_000,
            ..Default::default()
        };
        assert_eq!(display_title(&in_world), "In The Island");
        assert_eq!(display_line(&in_world), "Welcome to The Island · joined in 2:15");
    }
}
