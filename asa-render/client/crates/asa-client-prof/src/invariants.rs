// invariants.rs — Layer 2: Universal runtime conservation & liveness traps emitting structured JSONL
// issue records compatible with `tools/issues.ts` (`~/.4thwall-issues.jsonl` / `.runs/runtime-invariants.jsonl`).
//
// Universal subsystem traps (each gated by reflected/runtime preconditions for 0 false positives on stock play):
//   - `ASSET_FALLBACK_BOUND`: default/fallback texture, material, missing font glyph, or failed indexed read.
//   - `VISIBLE_SIM_FROZEN`: active `VisMask::PRIMARY` Niagara/WPO/foliage sim with 0 ticks while wind/motion is active.
//   - `STREAM_THRASH_OSCILLATION`: same chunk/mip evicted and re-fetched > 2x inside 10 s at < 50 m camera travel.
//   - `VIS_ORACLE_WAKE_MISS`: actor transitioning `Unseen -> PRIMARY` renders before bone/transform refresh.
//   - `WORLD_CLOCK_OR_SAVE_DRIFT`: clock rate outside `1.000 ± 0.005`, SQLite integrity failure, or save/reload count drift.
//   - Plus core runtime traps: `NGX_DLSS_INIT_FAILED`, `VIRTUAL_UCAS_READ_ERROR`, and `CVAR_DRIFT`.

use std::collections::HashMap;
use std::fs::{OpenOptions, create_dir_all};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::hooks::HookTelemetrySnapshot;
use crate::metrics::json_escape;
use crate::virtual_ucas::VirtualUcasStats;

/// Minimum in-world frames before checking live world/DLSS invariants (avoids false positives on splash/loading).
pub const DLSS_CHECK_MIN_FRAMES: u64 = 100;
/// Minimum active frames before declaring a visible simulation frozen.
pub const VISIBLE_SIM_MIN_FRAMES: u64 = 30;
/// Maximum camera travel (meters) for `STREAM_THRASH_OSCILLATION` precondition (fast flight/teleport excluded).
pub const STREAM_THRASH_MAX_CAMERA_TRAVEL_M: f32 = 50.0;
/// Maximum window duration (seconds) for `STREAM_THRASH_OSCILLATION` (> 2x refetch inside 10 s).
pub const STREAM_THRASH_WINDOW_SECS: f32 = 10.5;
/// World clock rate conservation tolerance (`1.000 ± 0.005`).
pub const WORLD_CLOCK_RATE_TOLERANCE: f64 = 0.005;

/// NVIDIA `NVSDK_NGX_Result_Success`.
pub const NVSDK_NGX_RESULT_SUCCESS: u32 = 0x0000_0001;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InvariantCode {
    NgxDlssInitFailed,
    VirtualUcasReadError,
    CvarDrift,
    AssetFallbackBound,
    VisibleSimFrozen,
    StreamThrashOscillation,
    VisOracleWakeMiss,
    WorldClockOrSaveDrift,
}

impl InvariantCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NgxDlssInitFailed => "NGX_DLSS_INIT_FAILED",
            Self::VirtualUcasReadError => "VIRTUAL_UCAS_READ_ERROR",
            Self::CvarDrift => "CVAR_DRIFT",
            Self::AssetFallbackBound => "ASSET_FALLBACK_BOUND",
            Self::VisibleSimFrozen => "VISIBLE_SIM_FROZEN",
            Self::StreamThrashOscillation => "STREAM_THRASH_OSCILLATION",
            Self::VisOracleWakeMiss => "VIS_ORACLE_WAKE_MISS",
            Self::WorldClockOrSaveDrift => "WORLD_CLOCK_OR_SAVE_DRIFT",
        }
    }
}

/// Structured runtime invariant violation record compatible with `tools/issues.ts` (`IssueRecord`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvariantIssue {
    pub id: String,
    pub fingerprint: String,
    pub code: InvariantCode,
    pub kind: &'static str,
    pub where_field: String,
    pub how: String,
    pub why: String,
    pub repro: String,
    pub status: &'static str,
    pub count: u64,
    pub first_seen: String,
    pub last_seen: String,
}

impl InvariantIssue {
    /// Serialize as a single compact JSONL line compatible with `tools/issues.ts` (`loadIssues`).
    pub fn to_jsonl(&self) -> String {
        format!(
            "{{\"id\":\"{}\",\"fingerprint\":\"{}\",\"code\":\"{}\",\"kind\":\"{}\",\"where\":\"{}\",\"how\":\"{}\",\"why\":\"{}\",\"repro\":\"{}\",\"status\":\"{}\",\"count\":{},\"firstSeen\":\"{}\",\"lastSeen\":\"{}\"}}",
            json_escape(&self.id),
            json_escape(&self.fingerprint),
            json_escape(self.code.as_str()),
            json_escape(self.kind),
            json_escape(&self.where_field),
            json_escape(&self.how),
            json_escape(&self.why),
            json_escape(&self.repro),
            json_escape(self.status),
            self.count,
            json_escape(&self.first_seen),
            json_escape(&self.last_seen),
        )
    }
}

/// A single CVar drift observation reported by `hooks.rs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CvarDriftEvent {
    pub name: String,
    pub expected: String,
    pub actual: String,
    pub reason: String,
}

/// Layer 2 telemetry for `ASSET_FALLBACK_BOUND` (guarded by `in_world` precondition).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AssetFallbackProbe {
    pub in_world: bool,
    pub fallback_textures_bound: u64,
    pub fallback_materials_bound: u64,
    pub missing_font_glyphs: u64,
    pub failed_indexed_reads: u64,
}

/// Layer 2 telemetry for `VISIBLE_SIM_FROZEN` (guarded by `world_motion_active` + `primary_visible_sims > 0`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VisibleSimProbe {
    pub world_motion_active: bool,
    pub observed_frames: u64,
    pub primary_visible_sims: u64,
    pub sims_with_zero_ticks: u64,
}

/// Layer 2 telemetry for `STREAM_THRASH_OSCILLATION` (guarded by `camera_travel_m < 50 m` inside `<= 10 s`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct StreamThrashProbe {
    pub active: bool,
    pub window_secs: f32,
    pub camera_travel_m: f32,
    pub max_chunk_refetches: u64,
    pub hot_chunk_offset: u64,
    pub hot_chunk_len: u32,
}

/// Layer 2 telemetry for `VIS_ORACLE_WAKE_MISS` (guarded by `wake_transitions > 0`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VisOracleWakeProbe {
    pub wake_transitions: u64,
    pub rendered_before_bone_refresh: u64,
    pub rendered_before_transform_refresh: u64,
}

/// Layer 2 telemetry for `WORLD_CLOCK_OR_SAVE_DRIFT` (guarded by `!paused_or_loading` & `sample_window_secs >= 2.0`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct WorldClockSaveProbe {
    pub active: bool,
    pub paused_or_loading: bool,
    pub sample_window_secs: f64,
    /// Measured `delta_game_time / delta_wall_time` (expected `1.000 ± 0.005` when unpaused).
    pub clock_rate: f64,
    pub sqlite_integrity_failed: bool,
    pub save_reload_entity_drift: i64,
    pub save_reload_species_drift: i64,
}

/// Universal Layer 2 conservation & liveness telemetry bundle.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct UniversalConservationProbes {
    pub asset_fallback: AssetFallbackProbe,
    pub visible_sim: VisibleSimProbe,
    pub stream_thrash: StreamThrashProbe,
    pub vis_wake: VisOracleWakeProbe,
    pub clock_save: WorldClockSaveProbe,
}

/// Snapshot passed to pure invariant evaluation.
#[derive(Debug, Clone)]
pub struct InvariantCheckInput {
    pub frame_counter: u64,
    pub hooks: HookTelemetrySnapshot,
    pub vucas: VirtualUcasStats,
    pub vucas_last_error: Option<String>,
    pub cvar_drifts: Vec<CvarDriftEvent>,
    pub conservation: UniversalConservationProbes,
}

/// Pure 64-bit FNV-1a fingerprint formatted as 16 lowercase hex chars (matching `tools/issues.ts` 16-hex format).
pub fn compute_fingerprint(code: InvariantCode, where_field: &str, why: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let feed = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= b as u64;
            *h = h.wrapping_mul(0x0000_0100_0000_01B3);
        }
    };
    feed(&mut h, code.as_str().as_bytes());
    feed(&mut h, b"\0");
    feed(&mut h, where_field.as_bytes());
    feed(&mut h, b"\0");
    feed(&mut h, why.as_bytes());
    format!("{h:016x}")
}

/// Format current UTC timestamp as ISO-8601 (`YYYY-MM-DDTHH:MM:SSZ`) without external crates.
pub fn iso_utc_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format_unix_iso8601(secs)
}

pub fn format_unix_iso8601(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let rem = unix_secs % 86_400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;

    // Howard Hinnant civil_from_days algorithm (exact proleptic Gregorian calendar).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z")
}

/// Resolve output JSONL path: `ASA_INVARIANT_ISSUES_FILE` -> `ASA_ISSUES_FILE` -> `~/.4thwall-issues.jsonl` -> `.runs/runtime-invariants.jsonl`.
pub fn resolve_issues_path_with<F: Fn(&str) -> Option<String>>(get_env: F) -> PathBuf {
    if let Some(p) = get_env("ASA_INVARIANT_ISSUES_FILE").filter(|s| !s.trim().is_empty()) {
        return PathBuf::from(p.trim());
    }
    if let Some(p) = get_env("ASA_ISSUES_FILE").filter(|s| !s.trim().is_empty()) {
        return PathBuf::from(p.trim());
    }
    if let Some(home) = get_env("USERPROFILE")
        .or_else(|| get_env("HOME"))
        .filter(|s| !s.trim().is_empty())
    {
        return PathBuf::from(home.trim()).join(".4thwall-issues.jsonl");
    }
    PathBuf::from(".runs").join("runtime-invariants.jsonl")
}

pub fn default_issues_path() -> PathBuf {
    resolve_issues_path_with(|k| std::env::var(k).ok())
}

/// Pure invariant evaluator: returns all currently violated runtime invariants.
/// Every universal Layer 2 trap is strictly precondition-gated so unmodified stock play fires `0` false positives.
pub fn evaluate_invariants(input: &InvariantCheckInput) -> Vec<(InvariantCode, String, String, String, String)> {
    let mut findings = Vec::new();

    // 1. NGX_DLSS_INIT_FAILED (precondition: DLSS lock active && >= 100 frames)
    if input.hooks.dlss_lock_active && input.frame_counter >= DLSS_CHECK_MIN_FRAMES {
        let ngx_failed = input.hooks.ngx_init_calls > 0
            && input.hooks.ngx_init_rc != 0
            && input.hooks.ngx_init_rc != NVSDK_NGX_RESULT_SUCCESS;
        let tsr_fallback = input.hooks.tsr_add_passes_calls > 0 && input.hooks.dlss_add_passes_calls == 0;
        let missing_nvngx = !input.hooks.nvngx_core_loaded && input.hooks.dlss_add_passes_calls == 0;

        if ngx_failed || tsr_fallback || missing_nvngx {
            let reason = if ngx_failed {
                format!(
                    "NVSDK_NGX_D3D12_Init failed rc=0x{:08X} (calls={}, nvngx_core={}, dlss_passes={}, tsr_passes={}, frames={})",
                    input.hooks.ngx_init_rc,
                    input.hooks.ngx_init_calls,
                    input.hooks.nvngx_core_loaded,
                    input.hooks.dlss_add_passes_calls,
                    input.hooks.tsr_add_passes_calls,
                    input.frame_counter,
                )
            } else if tsr_fallback {
                format!(
                    "DLSS lock active but TSR ran instead of DLSS after {} frames (tsr_passes={}, dlss_passes={}, dlss_sup_enum={}, nvngx_core={})",
                    input.frame_counter,
                    input.hooks.tsr_add_passes_calls,
                    input.hooks.dlss_add_passes_calls,
                    input.hooks.live_dlss_support_enum,
                    input.hooks.nvngx_core_loaded,
                )
            } else {
                format!(
                    "DLSS lock active after {} frames with _nvngx.dll not loaded and 0 DLSS passes (dlss_sup_enum={}, vendor=0x{:x})",
                    input.frame_counter,
                    input.hooks.live_dlss_support_enum,
                    input.hooks.grhi_vendor_id,
                )
            };
            findings.push((
                InvariantCode::NgxDlssInitFailed,
                "asa-client-prof :: NGX_DLSS_INIT_FAILED".to_string(),
                "verify VERSION.dll exports all 17 System32\\version.dll symbols and check NVSDK_NGX_D3D12_Init telemetry".to_string(),
                reason,
                "cargo test -p asa-client-prof --lib covers_100_percent_of_system32_version_dll_exports".to_string(),
            ));
        }
    }

    // 2. VIRTUAL_UCAS_READ_ERROR
    if input.vucas.errors > 0 {
        let detail = input
            .vucas_last_error
            .as_deref()
            .unwrap_or("non-206 / short-read / retry-exhausted HTTP range failure");
        findings.push((
            InvariantCode::VirtualUcasReadError,
            "asa-client-prof :: VIRTUAL_UCAS_READ_ERROR".to_string(),
            "inspect virtual_ucas HTTP range proxy (asa-client-stream / on-demand-cdn.ts) and retry telemetry".to_string(),
            format!(
                "virtual_ucas reported {} error(s) across {} reads ({} bytes): {}",
                input.vucas.errors, input.vucas.reads, input.vucas.bytes, detail
            ),
            "cargo test -p asa-client-prof --lib virtual_ucas::tests".to_string(),
        ));
    }

    // 3. CVAR_DRIFT (explicit drifts + Layer 1A provenance guard on forbidden experimental CVars)
    for drift in &input.cvar_drifts {
        findings.push((
            InvariantCode::CvarDrift,
            format!("asa-client-prof :: CVAR_DRIFT :: {}", drift.name),
            format!("inspect TIER0/TIER1/TIER2 CVar tables for {} in client/crates/asa-client-prof/src/hooks.rs", drift.name),
            format!(
                "CVar '{}' drifted: expected={} actual={} ({})",
                drift.name, drift.expected, drift.actual, drift.reason
            ),
            "cargo test -p asa-client-prof --lib hooks::tests".to_string(),
        ));
    }

    if input.hooks.live_cloud_ess == 1 {
        findings.push((
            InvariantCode::CvarDrift,
            "asa-client-prof :: CVAR_DRIFT :: r.VolumetricCloud.EmptySpaceSkipping".to_string(),
            "ensure r.VolumetricCloud.EmptySpaceSkipping is NOT set in Engine.ini or any CVar table".to_string(),
            "CVar 'r.VolumetricCloud.EmptySpaceSkipping' is 1 (Experimental provenance; causes 4x4 blocky cloud tiles), stock requires 0".to_string(),
            "cargo test -p asa-client-prof --lib hooks::tests::client_cvar_table_passes_zero_downgrade_validator_and_has_unique_rv_as".to_string(),
        ));
    }

    // 4. Layer 2 Universal Trap: ASSET_FALLBACK_BOUND
    let af = input.conservation.asset_fallback;
    if af.in_world && input.frame_counter >= DLSS_CHECK_MIN_FRAMES {
        let total_fallbacks = af.fallback_textures_bound
            + af.fallback_materials_bound
            + af.missing_font_glyphs
            + af.failed_indexed_reads;
        if total_fallbacks > 0 {
            findings.push((
                InvariantCode::AssetFallbackBound,
                "asa-client-prof :: ASSET_FALLBACK_BOUND".to_string(),
                "run `asatool lint stream` to verify transitive asset closure across mounted maps, shaders, fonts, and Niagara".to_string(),
                format!(
                    "bound fallback/missing assets in-world (textures={}, materials={}, font_glyphs={}, failed_reads={})",
                    af.fallback_textures_bound,
                    af.fallback_materials_bound,
                    af.missing_font_glyphs,
                    af.failed_indexed_reads
                ),
                "target/release/asatool.exe lint stream".to_string(),
            ));
        }
    }

    // 5. Layer 2 Universal Trap: VISIBLE_SIM_FROZEN
    let vs = input.conservation.visible_sim;
    if vs.world_motion_active
        && vs.primary_visible_sims > 0
        && vs.observed_frames >= VISIBLE_SIM_MIN_FRAMES
        && vs.sims_with_zero_ticks > 0
    {
        findings.push((
            InvariantCode::VisibleSimFrozen,
            "asa-client-prof :: VISIBLE_SIM_FROZEN".to_string(),
            "check Niagara/WPO/foliage visibility-culling CVars and opt_registry bisection (`ASA_ALL_OPTS=0`)".to_string(),
            format!(
                "{} of {} active VisMask::PRIMARY sims recorded 0 ticks across {} active frames with non-zero wind/player motion",
                vs.sims_with_zero_ticks, vs.primary_visible_sims, vs.observed_frames
            ),
            "cargo test --manifest-path client/Cargo.toml -p asa-client-prof --lib invariants::tests".to_string(),
        ));
    }

    // 6. Layer 2 Universal Trap: STREAM_THRASH_OSCILLATION
    let st = input.conservation.stream_thrash;
    if st.active
        && input.frame_counter >= DLSS_CHECK_MIN_FRAMES
        && st.window_secs > 0.0
        && st.window_secs <= STREAM_THRASH_WINDOW_SECS
        && st.camera_travel_m < STREAM_THRASH_MAX_CAMERA_TRAVEL_M
        && st.max_chunk_refetches > 2
    {
        findings.push((
            InvariantCode::StreamThrashOscillation,
            "asa-client-prof :: STREAM_THRASH_OSCILLATION".to_string(),
            "inspect VRAM streaming pool CVars (`r.Streaming.PoolSize`, `LimitPoolSizeToVRAM=0`, `D3D12.AdjustTexturePoolSizeBasedOnBudget=0`) and CAS cache".to_string(),
            format!(
                "chunk/mip at offset 0x{:X} ({}B) evicted and re-fetched {}x within {:.1}s while camera moved {:.1}m (< 50m)",
                st.hot_chunk_offset,
                st.hot_chunk_len,
                st.max_chunk_refetches,
                st.window_secs,
                st.camera_travel_m
            ),
            "cargo test --manifest-path client/Cargo.toml -p asa-client-prof --lib hooks::tests::streaming_cvars_prevent_vram_budget_oscillation_thrash_loop".to_string(),
        ));
    }

    // 7. Layer 2 Universal Trap: VIS_ORACLE_WAKE_MISS
    let vw = input.conservation.vis_wake;
    if vw.wake_transitions > 0
        && (vw.rendered_before_bone_refresh > 0 || vw.rendered_before_transform_refresh > 0)
    {
        findings.push((
            InvariantCode::VisOracleWakeMiss,
            "asa-client-prof :: VIS_ORACLE_WAKE_MISS".to_string(),
            "verify `a.Budget.ForceTickWhenComponentExitsOffScreen=1` and VisibilityOracle 0-frame wake ordering".to_string(),
            format!(
                "actor(s) transitioning Unseen->PRIMARY rendered stale state across {} wake transitions (bone_miss={}, transform_miss={})",
                vw.wake_transitions,
                vw.rendered_before_bone_refresh,
                vw.rendered_before_transform_refresh
            ),
            "cargo test --manifest-path client/Cargo.toml -p asa-client-prof --lib visibility::tests".to_string(),
        ));
    }

    // 8. Layer 2 Universal Trap: WORLD_CLOCK_OR_SAVE_DRIFT
    let cs = input.conservation.clock_save;
    if cs.active && !cs.paused_or_loading {
        let clock_bad = cs.sample_window_secs >= 2.0
            && cs.clock_rate.is_finite()
            && (cs.clock_rate - 1.0).abs() > WORLD_CLOCK_RATE_TOLERANCE;
        let save_bad = cs.sqlite_integrity_failed
            || cs.save_reload_entity_drift != 0
            || cs.save_reload_species_drift != 0;
        if clock_bad || save_bad {
            findings.push((
                InvariantCode::WorldClockOrSaveDrift,
                "asa-client-prof :: WORLD_CLOCK_OR_SAVE_DRIFT".to_string(),
                "bisect tick/save optimizations via `ASA_ALL_OPTS=0` and inspect SQLite save integrity".to_string(),
                format!(
                    "world clock or save conservation violated (clock_rate={:.4} over {:.1}s, sqlite_fail={}, entity_drift={}, species_drift={})",
                    cs.clock_rate,
                    cs.sample_window_secs,
                    cs.sqlite_integrity_failed,
                    cs.save_reload_entity_drift,
                    cs.save_reload_species_drift
                ),
                "cargo test --manifest-path client/Cargo.toml -p asa-client-prof --lib invariants::tests".to_string(),
            ));
        }
    }

    findings
}

/// Stateful deduplicating invariant trap that writes structured JSONL records to disk.
#[derive(Debug, Default)]
pub struct InvariantTrap {
    seen: HashMap<String, InvariantIssue>,
    seq: u64,
}

impl InvariantTrap {
    pub fn new() -> Self {
        Self::default()
    }

    /// Evaluate `input`, deduplicate by fingerprint, and append newly-triggered records to `out_path`.
    /// Returns the newly emitted records (empty if no new violations occurred).
    pub fn check_and_emit(
        &mut self,
        input: &InvariantCheckInput,
        out_path: &Path,
        now_iso: &str,
    ) -> Vec<InvariantIssue> {
        let raw = evaluate_invariants(input);
        let mut emitted = Vec::new();
        for (code, where_field, how, why, repro) in raw {
            let fp = compute_fingerprint(code, &where_field, &why);
            if let Some(existing) = self.seen.get_mut(&fp) {
                existing.count += 1;
                existing.last_seen = now_iso.to_string();
                continue;
            }
            self.seq += 1;
            let issue = InvariantIssue {
                id: format!("RT-{:03}", self.seq),
                fingerprint: fp.clone(),
                code,
                kind: "game-error",
                where_field,
                how,
                why,
                repro,
                status: "open",
                count: 1,
                first_seen: now_iso.to_string(),
                last_seen: now_iso.to_string(),
            };
            self.append_line(out_path, &issue);
            self.seen.insert(fp, issue.clone());
            emitted.push(issue);
        }
        emitted
    }

    /// Direct one-shot report (e.g. immediately upon retry-exhausted `VIRTUAL_UCAS_READ_ERROR`).
    pub fn report_direct(
        &mut self,
        code: InvariantCode,
        where_field: String,
        how: String,
        why: String,
        repro: String,
        out_path: &Path,
        now_iso: &str,
    ) -> Option<InvariantIssue> {
        let fp = compute_fingerprint(code, &where_field, &why);
        if let Some(existing) = self.seen.get_mut(&fp) {
            existing.count += 1;
            existing.last_seen = now_iso.to_string();
            return None;
        }
        self.seq += 1;
        let issue = InvariantIssue {
            id: format!("RT-{:03}", self.seq),
            fingerprint: fp.clone(),
            code,
            kind: "game-error",
            where_field,
            how,
            why,
            repro,
            status: "open",
            count: 1,
            first_seen: now_iso.to_string(),
            last_seen: now_iso.to_string(),
        };
        self.append_line(out_path, &issue);
        self.seen.insert(fp, issue.clone());
        Some(issue)
    }

    pub fn recorded_count(&self) -> usize {
        self.seen.len()
    }

    pub fn reset(&mut self) {
        self.seen.clear();
        self.seq = 0;
    }

    fn append_line(&self, out_path: &Path, issue: &InvariantIssue) {
        if let Some(parent) = out_path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = create_dir_all(parent);
            }
        }
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(out_path) {
            let _ = writeln!(f, "{}", issue.to_jsonl());
            let _ = f.flush();
        }
    }
}

static GLOBAL_TRAP: Mutex<Option<InvariantTrap>> = Mutex::new(None);

/// Check runtime invariants against the process-global deduplicating trap and emit to default path.
pub fn check_and_emit_global(input: &InvariantCheckInput) -> Vec<InvariantIssue> {
    let out = default_issues_path();
    let now = iso_utc_now();
    if let Ok(mut g) = GLOBAL_TRAP.lock() {
        g.get_or_insert_with(InvariantTrap::new)
            .check_and_emit(input, &out, &now)
    } else {
        Vec::new()
    }
}

/// Immediately trap a `VIRTUAL_UCAS_READ_ERROR` (e.g. non-206, short read, or retries exhausted).
pub fn trap_vucas_read_error(detail: &str) {
    let out = default_issues_path();
    let now = iso_utc_now();
    if let Ok(mut g) = GLOBAL_TRAP.lock() {
        g.get_or_insert_with(InvariantTrap::new).report_direct(
            InvariantCode::VirtualUcasReadError,
            "asa-client-prof :: VIRTUAL_UCAS_READ_ERROR".to_string(),
            "inspect virtual_ucas HTTP range proxy (asa-client-stream / on-demand-cdn.ts) and retry telemetry".to_string(),
            format!("virtual_ucas read failed after retries: {detail}"),
            "cargo test -p asa-client-prof --lib virtual_ucas::tests".to_string(),
            &out,
            &now,
        );
    }
}

/// Reset process-global trap state on payload detach.
pub fn reset_global_trap() {
    if let Ok(mut g) = GLOBAL_TRAP.lock() {
        if let Some(t) = g.as_mut() {
            t.reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean_hook_snap() -> HookTelemetrySnapshot {
        HookTelemetrySnapshot {
            hooks_installed: 4,
            dlss_lock_active: true,
            frame_gen_active: false,
            apply_settings_calls: 1,
            res_scale_overrides: 1,
            dlss_disable_blocked: 0,
            fsr_fi_disable_blocked: 0,
            cvar_enforcements: 32,
            live_screen_pct: 66.7,
            live_dlss_enable: 1,
            live_dlss_supported: true,
            live_fsr_enable: 0,
            live_fsr_fi_enable: 0,
            live_reflex_enable: 0,
            live_reflex_mode: 1,
            live_avg_fps_engine: 60.0,
            live_avg_ms_engine: 16.6,
            live_ffx_fi_fps: 0.0,
            live_ffx_fi_ms: 0.0,
            live_aa_method: 2,
            live_hzb_occlusion: 1,
            live_cloud_ess: 0,
            live_cloud_async: 1,
            live_lumen_refl_async: 1,
            live_lumen_cull_ug: 1,
            live_anim_budget: 1,
            live_mesh_pool_mb: 768,
            live_ngx_enable: 1,
            live_tex_pool_mb: 2048,
            live_drop_mips: 0,
            live_hidden_prim_scale: 0.75,
            live_io_cache_mb: 64,
            live_limit_to_vram: 0,
            live_d3d12_adj_pool: 0,
            live_frames_full_upd: 5,
            live_fixed_pool: 0,
            live_vt_pool_scale: 1.0,
            live_nanite_pool_mb: 512,
            live_eff_tex_pool_mb: 2048,
            live_alloc_tex_pool_mb: 1200,
            live_pool_vram_pct: 70,
            live_dlss_support_enum: 0,
            live_dlss_mode_enum: 3,
            grhi_vendor_id: 0x10DE,
            d3d12_enhanced_barriers: 1,
            ngx_proton_flag: 0,
            dlss_d3d12_setting: 1,
            ngx_init_calls: 1,
            ngx_init_rc: NVSDK_NGX_RESULT_SUCCESS,
            nvngx_core_loaded: true,
            nvngx_dlss_loaded: true,
            sl_interposer_loaded: true,
            sl_dlss_loaded: true,
            sl_reflex_loaded: true,
            amd_ffx_fg_loaded: false,
            dlss_is_active_calls: 150,
            dlss_begin_view_calls: 150,
            dlss_add_passes_calls: 150,
            ngx_exec_dlss_calls: 150,
            tsr_add_passes_calls: 0,
            vram_hyst_active: true,
            vram_hyst_pool_mb: 1200,
            vram_hyst_pressure_pct: 83.5,
            vram_hyst_shrinks: 1,
            vram_hyst_grows: 0,
        }
    }

    #[test]
    fn clean_healthy_and_stock_unmodified_play_emit_zero_false_positives() {
        // Healthy patched run
        let healthy = InvariantCheckInput {
            frame_counter: 250,
            hooks: clean_hook_snap(),
            vucas: VirtualUcasStats {
                active: true,
                reads: 42,
                bytes: 1_048_576,
                p50_us: 320,
                p95_us: 900,
                errors: 0,
            },
            vucas_last_error: None,
            cvar_drifts: vec![],
            conservation: UniversalConservationProbes {
                asset_fallback: AssetFallbackProbe {
                    in_world: true,
                    ..Default::default()
                },
                visible_sim: VisibleSimProbe {
                    world_motion_active: true,
                    observed_frames: 60,
                    primary_visible_sims: 24,
                    sims_with_zero_ticks: 0,
                },
                stream_thrash: StreamThrashProbe {
                    active: true,
                    window_secs: 5.0,
                    camera_travel_m: 12.0,
                    max_chunk_refetches: 1,
                    hot_chunk_offset: 0x10000,
                    hot_chunk_len: 65536,
                },
                vis_wake: VisOracleWakeProbe {
                    wake_transitions: 18,
                    rendered_before_bone_refresh: 0,
                    rendered_before_transform_refresh: 0,
                },
                clock_save: WorldClockSaveProbe {
                    active: true,
                    paused_or_loading: false,
                    sample_window_secs: 5.0,
                    clock_rate: 1.001,
                    sqlite_integrity_failed: false,
                    save_reload_entity_drift: 0,
                    save_reload_species_drift: 0,
                },
            },
        };
        assert!(evaluate_invariants(&healthy).is_empty());

        // Fast Wyvern flight (>50m travel in 5s) + paused game + still wind -> 0 false positives!
        let mut stock_flight = healthy;
        stock_flight.hooks.dlss_lock_active = false;
        stock_flight.conservation.stream_thrash.camera_travel_m = 250.0;
        stock_flight.conservation.stream_thrash.max_chunk_refetches = 6;
        stock_flight.conservation.visible_sim.world_motion_active = false;
        stock_flight.conservation.visible_sim.sims_with_zero_ticks = 3;
        stock_flight.conservation.clock_save.paused_or_loading = true;
        stock_flight.conservation.clock_save.clock_rate = 0.0;
        assert!(
            evaluate_invariants(&stock_flight).is_empty(),
            "precondition gates must prevent false positives during stock flight/pause/stillness"
        );
    }

    #[test]
    fn traps_all_universal_layer2_conservation_and_liveness_violations() {
        let input = InvariantCheckInput {
            frame_counter: 300,
            hooks: clean_hook_snap(),
            vucas: VirtualUcasStats::default(),
            vucas_last_error: None,
            cvar_drifts: vec![],
            conservation: UniversalConservationProbes {
                asset_fallback: AssetFallbackProbe {
                    in_world: true,
                    fallback_textures_bound: 2,
                    fallback_materials_bound: 1,
                    missing_font_glyphs: 0,
                    failed_indexed_reads: 0,
                },
                visible_sim: VisibleSimProbe {
                    world_motion_active: true,
                    observed_frames: 45,
                    primary_visible_sims: 12,
                    sims_with_zero_ticks: 4,
                },
                stream_thrash: StreamThrashProbe {
                    active: true,
                    window_secs: 5.0,
                    camera_travel_m: 8.5,
                    max_chunk_refetches: 5,
                    hot_chunk_offset: 0x0450_0000,
                    hot_chunk_len: 262_144,
                },
                vis_wake: VisOracleWakeProbe {
                    wake_transitions: 10,
                    rendered_before_bone_refresh: 2,
                    rendered_before_transform_refresh: 0,
                },
                clock_save: WorldClockSaveProbe {
                    active: true,
                    paused_or_loading: false,
                    sample_window_secs: 5.0,
                    clock_rate: 0.92,
                    sqlite_integrity_failed: false,
                    save_reload_entity_drift: 0,
                    save_reload_species_drift: 0,
                },
            },
        };

        let findings = evaluate_invariants(&input);
        let codes: Vec<InvariantCode> = findings.iter().map(|f| f.0).collect();
        assert_eq!(codes.len(), 5, "expected all 5 universal Layer 2 traps, got {codes:?}");
        assert!(codes.contains(&InvariantCode::AssetFallbackBound));
        assert!(codes.contains(&InvariantCode::VisibleSimFrozen));
        assert!(codes.contains(&InvariantCode::StreamThrashOscillation));
        assert!(codes.contains(&InvariantCode::VisOracleWakeMiss));
        assert!(codes.contains(&InvariantCode::WorldClockOrSaveDrift));
    }

    #[test]
    fn traps_all_three_core_invariants_and_writes_tools_issues_compatible_jsonl() {
        let tmp = std::env::temp_dir().join(format!(
            "asa_invariant_trap_test_{}.jsonl",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&tmp);

        let mut hooks = clean_hook_snap();
        hooks.ngx_init_rc = 0xBAD0_0002; // PlatformError
        hooks.dlss_add_passes_calls = 0;
        hooks.tsr_add_passes_calls = 120;
        hooks.live_cloud_ess = 1; // violates stock=0 cloud contract!

        let input = InvariantCheckInput {
            frame_counter: 150,
            hooks,
            vucas: VirtualUcasStats {
                active: true,
                reads: 10,
                bytes: 65536,
                p50_us: 500,
                p95_us: 1200,
                errors: 2,
            },
            vucas_last_error: Some("HTTP 502 after 3 retries at offset 0x10000".into()),
            cvar_drifts: vec![CvarDriftEvent {
                name: "r.ScreenPercentage".into(),
                expected: "66.70".into(),
                actual: "100.00".into(),
                reason: "reset by ApplySettings".into(),
            }],
            conservation: UniversalConservationProbes::default(),
        };

        let mut trap = InvariantTrap::new();
        let emitted = trap.check_and_emit(&input, &tmp, "2026-12-09T23:00:00Z");
        assert_eq!(emitted.len(), 4);
        assert!(emitted.iter().any(|i| i.code == InvariantCode::NgxDlssInitFailed));
        assert!(emitted.iter().any(|i| i.code == InvariantCode::VirtualUcasReadError));
        assert_eq!(
            emitted.iter().filter(|i| i.code == InvariantCode::CvarDrift).count(),
            2
        );

        // Second check with identical input must deduplicate (0 new lines written).
        let emitted2 = trap.check_and_emit(&input, &tmp, "2026-12-09T23:00:05Z");
        assert!(emitted2.is_empty());

        let content = std::fs::read_to_string(&tmp).expect("read jsonl");
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 4);
        for line in &lines {
            assert!(line.contains("\"kind\":\"game-error\""));
            assert!(line.contains("\"where\":"));
            assert!(line.contains("\"how\":"));
            assert!(line.contains("\"why\":"));
            assert!(line.contains("\"repro\":"));
            assert!(line.contains("\"fingerprint\":"));
            assert!(line.contains("\"status\":\"open\""));
        }

        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn dlss_check_waits_until_100_frames() {
        let mut hooks = clean_hook_snap();
        hooks.dlss_add_passes_calls = 0;
        hooks.tsr_add_passes_calls = 5;
        let early = InvariantCheckInput {
            frame_counter: 99,
            hooks,
            vucas: VirtualUcasStats::default(),
            vucas_last_error: None,
            cvar_drifts: vec![],
            conservation: UniversalConservationProbes::default(),
        };
        assert!(evaluate_invariants(&early).is_empty());

        let late = InvariantCheckInput {
            frame_counter: 100,
            ..early
        };
        let findings = evaluate_invariants(&late);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].0, InvariantCode::NgxDlssInitFailed);
    }

    #[test]
    fn resolves_issues_path_priority_correctly() {
        let p1 = resolve_issues_path_with(|k| match k {
            "ASA_INVARIANT_ISSUES_FILE" => Some(r"C:\tmp\custom.jsonl".into()),
            "USERPROFILE" => Some(r"C:\Users\Jon".into()),
            _ => None,
        });
        assert_eq!(p1, PathBuf::from(r"C:\tmp\custom.jsonl"));

        let p2 = resolve_issues_path_with(|k| match k {
            "USERPROFILE" => Some(r"C:\Users\Jon".into()),
            _ => None,
        });
        // Build the expectation with `join` (the same operation production
        // code uses) so the assertion holds on Linux cloud hosts too,
        // where `\` is not a path separator; on Windows this is exactly
        // `C:\Users\Jon\.4thwall-issues.jsonl`.
        assert_eq!(
            p2,
            PathBuf::from(r"C:\Users\Jon").join(".4thwall-issues.jsonl")
        );

        let p3 = resolve_issues_path_with(|_| None);
        assert_eq!(p3, PathBuf::from(".runs").join("runtime-invariants.jsonl"));
    }
}
