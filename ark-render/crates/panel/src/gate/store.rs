//! Disk persistence for gate passes, blocks, known-good snapshots, receipts, SaveWorld, and live-changes log.
use super::plan::{ReceiptCheck, check_hotswap_receipt};
use crate::config::{self, Config};
use crate::util::{now_unix, read_json_file, read_live_pid, stamp};
use crate::wait;
use ark_contracts::gate::pass_is_per_build;
use ark_contracts::kv::{atomic_write, parse_kv};
use ark_contracts::paths::{
    ARKFIX_LOADED_JSON, ARKFIX_PING_REQ, ARKFIX_PING_RES, CHILD_PID, FAST_SPAWNS_MODE,
    LIVE_MODS_TXT, LIVE_SETTINGS_KV, PENDING_CHANGE_JSON, block_file, good_dir,
    good_manifest_file, live_changes_log, pass_file, passes_dir,
};
use ark_contracts::sha256::{hash_spawns_mode, sha256_file as hash_file, short_hash};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const DEFAULT_CRASH_WINDOW_SECS: u64 = 600;
/// Synchronous canary soak on the first empty map after hot-swap + active SaveWorld.
/// Kept short because `watch_canary` triggers SaveWorld actively while the supervisor
/// enforces the passive 10-minute `DEFAULT_CRASH_WINDOW_SECS` auto-rollback on every map.
pub const DEFAULT_CANARY_WINDOW_SECS: u64 = 3;
#[cfg_attr(not(unix), allow(dead_code))]
pub const CRASH_LOOP_WINDOW_SECS: u64 = 300;
#[cfg_attr(not(unix), allow(dead_code))]
pub const CRASH_LOOP_LIMIT: usize = 2;

pub fn crash_window_secs() -> u64 {
    std::env::var("ARK_CRASH_WINDOW_SECS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(DEFAULT_CRASH_WINDOW_SECS)
}

pub fn canary_window_secs() -> u64 {
    std::env::var("ARK_CANARY_WINDOW_SECS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(DEFAULT_CANARY_WINDOW_SECS)
}

pub fn default_actor() -> String {
    std::env::var("ARK_OWNER")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var("ARK_BY").ok().filter(|s| !s.trim().is_empty()))
        .or_else(|| std::env::var("USER").ok().filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| "ark command".into())
}

pub fn atomic_copy(src: &Path, dst: &Path) -> Result<(), String> {
    if let Some(p) = dst.parent() {
        std::fs::create_dir_all(p).map_err(|e| format!("mkdir {}: {e}", p.display()))?;
    }
    let tmp = dst.with_extension(format!("tmp.{}", std::process::id()));
    std::fs::copy(src, &tmp).map_err(|e| format!("copy {} -> {}: {e}", src.display(), tmp.display()))?;
    std::fs::rename(&tmp, dst).map_err(|e| format!("rename {}: {e}", dst.display()))
}

/// Atomically snapshots an immutable file by hardlinking first (<0.1 ms, zero bytes copied)
/// and falling back to `std::fs::copy` across filesystems. Returns `Ok(true)` if hardlinked.
pub fn atomic_hardlink_or_copy(src: &Path, dst: &Path) -> Result<bool, String> {
    if let Some(p) = dst.parent() {
        std::fs::create_dir_all(p).map_err(|e| format!("mkdir {}: {e}", p.display()))?;
    }
    let tmp = dst.with_extension(format!("tmp.{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let linked = match std::fs::hard_link(src, &tmp) {
        Ok(()) => true,
        Err(_) => {
            std::fs::copy(src, &tmp).map_err(|e| format!("copy {} -> {}: {e}", src.display(), tmp.display()))?;
            false
        }
    };
    std::fs::rename(&tmp, dst).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("rename {}: {e}", dst.display())
    })?;
    Ok(linked)
}

/// Snapshots an immutable `.so` into `dst` by caching it once under `gate/blobs/<sha256>`
/// and hardlinking (`std::fs::hard_link` with copy fallback) into `dst`.
///
/// Hardlinking from the immutable content-addressed blob makes snapshots across all 6 maps
/// take <1 ms with 0 extra disk usage AND prevents accidental in-place writes to `src` from
/// ever corrupting `gate/good/<map>/`.
pub fn snapshot_immutable_so(gate_dir: &Path, src: &Path, dst: &Path) -> Result<(String, bool), String> {
    let hash = hash_file(src)?;
    let blob = gate_dir.join("blobs").join(&hash);
    if !blob.exists() {
        atomic_copy(src, &blob)?;
    }
    let linked = atomic_hardlink_or_copy(&blob, dst)?;
    Ok((hash, linked))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PassRecord {
    pub kind: String,
    pub map: String,
    pub hash: String,
    pub mod_id: Option<String>,
    pub client_connected: bool,
    pub save_copied: bool,
    pub testmap: String,
    pub passed_at: u64,
    pub by: String,
    pub detail: String,
    #[serde(default)]
    pub client_kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlockRecord {
    pub kind: String,
    pub hash: String,
    pub map: String,
    pub reason: String,
    pub blocked_at: u64,
    pub crash_uptime_s: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingChange {
    pub ts: u64,
    pub kind: String,
    pub what: String,
    pub hash: String,
    #[serde(default)]
    pub mod_id: Option<String>,
    pub by: String,
    pub prev_good_dir: String,
    #[serde(default)]
    pub hot_swapped: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also: Vec<ChangePart>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChangePart {
    pub kind: String,
    pub hash: String,
    #[serde(default)]
    pub mod_id: Option<String>,
}

impl PendingChange {
    pub fn parts(&self) -> Vec<ChangePart> {
        let mut out = vec![ChangePart { kind: self.kind.clone(), hash: self.hash.clone(), mod_id: self.mod_id.clone() }];
        for p in &self.also {
            if !out.iter().any(|o| o.hash == p.hash) {
                out.push(p.clone());
            }
        }
        out
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveChangeEntry {
    pub ts: String,
    pub ts_unix: u64,
    pub who: String,
    pub map: String,
    pub kind: String,
    pub what: String,
    pub hash: String,
    pub result: String,
    pub detail: String,
}

/// One structured record for every real or test library swap (ask 75):
/// when, from/to shas, duration, players before/after, drops, worst lag spike,
/// errors, fallback, rollback. Written append-only to `gate/swap-log.jsonl`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SwapRecord {
    pub ts: String,
    pub ts_unix: u64,
    pub actor: String,
    pub map: String,
    /// `"live"` (real release on cluster), `"testmap"` (staging/testmap promote), or `"reload-check"`.
    pub source: String,
    /// `"hotswap"`, `"handover"`, or `"restart"`.
    pub mode: String,
    pub from_arkfix: Option<String>,
    pub to_arkfix: Option<String>,
    pub from_livemods: Option<String>,
    pub to_livemods: Option<String>,
    pub duration_ms: u64,
    pub players_before: Option<u32>,
    pub players_after: Option<u32>,
    pub drops: Option<u32>,
    pub worst_gap_ms: Option<f64>,
    pub errors: Vec<String>,
    pub fell_back: bool,
    pub rolled_back: bool,
    pub ok: bool,
    pub detail: String,
}

pub fn swap_log_file(gate_dir: &Path) -> PathBuf {
    gate_dir.join("swap-log.jsonl")
}

/// Extracts the largest `arkfix: frame gap X.Y ms ...` reported in `log_slice` (preferring lines tagged `hot swap`).
pub fn parse_worst_frame_gap_ms(log_slice: &str) -> Option<f64> {
    let mut swap_max: Option<f64> = None;
    let mut any_max: Option<f64> = None;
    for line in log_slice.lines() {
        let Some(rest) = line.split("arkfix: frame gap ").nth(1) else { continue };
        let Some(num) = rest.split(" ms").next() else { continue };
        let Ok(ms) = num.trim().parse::<f64>() else { continue };
        if !ms.is_finite() {
            continue;
        }
        any_max = Some(any_max.map_or(ms, |p| p.max(ms)));
        if line.contains("hot swap") {
            swap_max = Some(swap_max.map_or(ms, |p| p.max(ms)));
        }
    }
    swap_max.or(any_max)
}

pub fn append_swap_record(gate_dir: &Path, rec: &SwapRecord) {
    let _ = std::fs::create_dir_all(gate_dir);
    if let Ok(line) = serde_json::to_string(rec) {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(swap_log_file(gate_dir)) {
            let _ = writeln!(f, "{line}");
        }
    }
}

#[cfg(test)]
pub fn read_swap_records(gate_dir: &Path, limit: usize) -> Vec<SwapRecord> {
    let raw = std::fs::read_to_string(swap_log_file(gate_dir)).unwrap_or_default();
    let mut rows: Vec<SwapRecord> = raw.lines().filter_map(|l| serde_json::from_str::<SwapRecord>(l).ok()).collect();
    if rows.len() > limit {
        rows.drain(..rows.len() - limit);
    }
    rows
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct KnownGoodManifest {
    pub map: String,
    pub livemods_hash: String,
    pub arkfix_hash: String,
    pub spawns_hash: String,
    pub mods: Vec<String>,
    pub captured_at: u64,
}

pub(crate) fn parse_pass_record(raw: &str) -> PassRecord {
    let kv = parse_kv(raw);
    PassRecord {
        kind: kv.get("kind").cloned().unwrap_or_default(),
        map: kv.get("map").cloned().unwrap_or_default(),
        hash: kv.get("hash").cloned().unwrap_or_default(),
        mod_id: kv.get("mod_id").filter(|s| !s.is_empty()).cloned(),
        client_connected: kv.get("client_connected").is_some_and(|v| v == "true"),
        save_copied: kv.get("save_copied").is_some_and(|v| v == "true"),
        testmap: kv.get("testmap").cloned().unwrap_or_default(),
        passed_at: kv.get("passed_at").and_then(|v| v.parse().ok()).unwrap_or(0),
        by: kv.get("by").cloned().unwrap_or_default(),
        detail: kv.get("detail").cloned().unwrap_or_default(),
        client_kind: kv.get("client_kind").cloned().unwrap_or_default(),
    }
}

pub(crate) fn parse_block_record(raw: &str, fallback_hash: &str) -> BlockRecord {
    let kv = parse_kv(raw);
    BlockRecord {
        kind: kv.get("kind").cloned().unwrap_or_default(),
        hash: kv.get("hash").cloned().unwrap_or_else(|| fallback_hash.to_string()),
        map: kv.get("map").cloned().unwrap_or_default(),
        reason: kv.get("reason").cloned().unwrap_or_else(|| "blocked after crash".into()),
        blocked_at: kv.get("blocked_at").and_then(|v| v.parse().ok()).unwrap_or(0),
        crash_uptime_s: kv.get("crash_uptime_s").and_then(|v| v.parse().ok()).unwrap_or(0),
    }
}

pub fn record_pass(gate_dir: &Path, rec: &PassRecord) -> Result<PathBuf, String> {
    let p = pass_file(gate_dir, &rec.kind, &rec.map, &rec.hash);
    let clean = |s: &str| s.replace(['\r', '\n'], " ");
    let body = format!(
        "kind={}\nmap={}\nhash={}\nmod_id={}\nclient_connected={}\nsave_copied={}\ntestmap={}\npassed_at={}\nby={}\ndetail={}\nclient_kind={}\n",
        clean(&rec.kind),
        clean(&rec.map),
        clean(&rec.hash),
        clean(rec.mod_id.as_deref().unwrap_or("")),
        rec.client_connected,
        rec.save_copied,
        clean(&rec.testmap),
        rec.passed_at,
        clean(&rec.by),
        clean(&rec.detail),
        clean(&rec.client_kind),
    );
    atomic_write(&p, &body)?;
    Ok(p)
}

pub fn check_blocked(gate_dir: &Path, hash: &str) -> Option<BlockRecord> {
    let raw = std::fs::read_to_string(block_file(gate_dir, hash)).ok()?;
    Some(parse_block_record(&raw, hash))
}

pub fn block_artifact(
    gate_dir: &Path,
    kind: &str,
    hash: &str,
    map: &str,
    reason: &str,
    crash_uptime_s: u64,
) -> Result<PathBuf, String> {
    let p = block_file(gate_dir, hash);
    let clean = |s: &str| s.replace(['\r', '\n'], " ");
    let body = format!(
        "kind={}\nhash={}\nmap={}\nreason={}\nblocked_at={}\ncrash_uptime_s={}\n",
        clean(kind),
        clean(hash),
        clean(map),
        clean(reason),
        now_unix(),
        crash_uptime_s,
    );
    atomic_write(&p, &body)?;
    Ok(p)
}

pub fn block_pending_change(gate_dir: &Path, pc: &PendingChange, map: &str, reason: &str, crash_uptime_s: u64) -> Vec<String> {
    pc.parts()
        .into_iter()
        .filter(|p| block_artifact(gate_dir, &p.kind, &p.hash, map, reason, crash_uptime_s).is_ok())
        .map(|p| p.hash)
        .collect()
}

pub fn unblock_artifact(gate_dir: &Path, hash: &str) -> Result<bool, String> {
    let p = block_file(gate_dir, hash);
    if !p.exists() {
        return Ok(false);
    }
    std::fs::remove_file(&p).map_err(|e| format!("remove {}: {e}", p.display()))?;
    Ok(true)
}

pub fn read_pass(gate_dir: &Path, kind: &str, map: &str, hash: &str) -> Option<PassRecord> {
    let own = pass_file(gate_dir, kind, map, hash);
    let path = if own.exists() || !pass_is_per_build(kind) {
        own
    } else {
        let prefix = format!("{kind}-");
        let suffix = format!("-{hash}.pass");
        std::fs::read_dir(passes_dir(gate_dir))
            .ok()?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(&prefix) && n.ends_with(&suffix)))
            .min()?
    };
    let raw = std::fs::read_to_string(path).ok()?;
    Some(parse_pass_record(&raw))
}

pub fn check_pass(
    gate_dir: &Path,
    kind: &str,
    map: &str,
    hash: &str,
    expected_mod_id: Option<&str>,
) -> Result<PassRecord, String> {
    if let Some(blk) = check_blocked(gate_dir, hash) {
        return Err(format!(
            "REFUSED: {kind} artifact {} is BLOCKED (crashed {} after {}s: {}). Fix the issue and pass staging with a new build.",
            short_hash(hash),
            blk.map,
            blk.crash_uptime_s,
            blk.reason
        ));
    }
    let Some(pass) = read_pass(gate_dir, kind, map, hash) else {
        let hint = match (kind, expected_mod_id) {
            ("mod", Some(id)) => format!("ark stage mod {id} --map {map}"),
            ("arkfix" | "livemods", _) => format!("ark gate verify {kind} <artifact>"),
            _ => format!("ark stage {kind} <artifact> --map {map}"),
        };
        return Err(format!(
            "REFUSED: {kind} artifact {} has no staging pass for {map} (must pass on a staging copy of {map}'s save with a client connected). Run: {hint}",
            short_hash(hash)
        ));
    };
    if !pass.client_connected || !pass.save_copied {
        return Err(format!(
            "REFUSED: staging pass for {kind} {} on {map} is incomplete (client_connected={}, save_copied={})",
            short_hash(hash),
            pass.client_connected,
            pass.save_copied
        ));
    }
    if pass.map != map && !pass_file(gate_dir, kind, map, hash).exists() {
        // Mirror per-build pass under this map's name for older pre-per-build arkfix hosts.
        let mut here = pass.clone();
        here.map = map.to_string();
        here.detail = format!("build passed on {} ({}): {}", pass.map, pass.testmap, pass.detail);
        record_pass(gate_dir, &here)?;
    }
    if let Some(want_id) = expected_mod_id {
        if pass.mod_id.as_deref() != Some(want_id) {
            return Err(format!(
                "REFUSED: staging pass for mod {want_id} {} on {map} has mismatched mod_id {:?}",
                short_hash(hash),
                pass.mod_id
            ));
        }
    }
    Ok(pass)
}

pub fn load_known_good_manifest(gate_dir: &Path, map: &str) -> Option<KnownGoodManifest> {
    let raw = std::fs::read_to_string(good_manifest_file(gate_dir, map)).ok()?;
    let kv = parse_kv(&raw);
    Some(KnownGoodManifest {
        map: kv.get("map").cloned().unwrap_or_else(|| map.to_string()),
        livemods_hash: kv.get("livemods_hash").cloned().unwrap_or_default(),
        arkfix_hash: kv.get("arkfix_hash").cloned().unwrap_or_default(),
        spawns_hash: kv.get("spawns_hash").cloned().unwrap_or_default(),
        mods: kv
            .get("mods")
            .map(|s| s.split(',').map(str::trim).filter(|x| !x.is_empty()).map(String::from).collect())
            .unwrap_or_default(),
        captured_at: kv.get("captured_at").and_then(|v| v.parse().ok()).unwrap_or(0),
    })
}

pub fn pending_change_path(map_dir: &Path) -> PathBuf {
    map_dir.join(PENDING_CHANGE_JSON)
}

/// Since when the running server has been running a pending change: livemods, mods and
/// spawns take effect immediately, arkfix only in a process started after it unless hot-swapped.
pub fn change_running_since(pc: &PendingChange, process_started: u64) -> Option<u64> {
    if pc.kind == "arkfix" && !pc.hot_swapped && process_started < pc.ts {
        return None;
    }
    Some(pc.ts.max(process_started))
}

pub fn read_pending_change(map_dir: &Path) -> Option<PendingChange> {
    let raw = std::fs::read_to_string(pending_change_path(map_dir)).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn write_pending_change(map_dir: &Path, pc: &PendingChange) -> Result<(), String> {
    let body = serde_json::to_string_pretty(pc).map_err(|e| e.to_string())?;
    atomic_write(&pending_change_path(map_dir), &format!("{body}\n"))
}

/// Written by `ark stop` before `DoExit` so the supervisor ends instead of restarting.
pub fn stop_marker(map_dir: &Path) -> PathBuf {
    map_dir.join("stop-requested")
}

pub fn clear_pending_change(map_dir: &Path) {
    let _ = std::fs::remove_file(pending_change_path(map_dir));
}

pub fn seed_map_libraries(c: &Config, map: &str) -> Result<(), String> {
    let map_dir = c.map_dir(map);
    std::fs::create_dir_all(&map_dir).map_err(|e| e.to_string())?;
    let bin_lm = c.ark_dir.join("bin/liblivemods.so");
    let map_lm = c.map_livemods_so(map);
    if !map_lm.exists() && bin_lm.exists() {
        atomic_copy(&bin_lm, &map_lm)?;
    }
    let bin_af = c.ark_dir.join("bin/libarkfix.so");
    let map_af = c.map_arkfix_so(map);
    if !map_af.exists() && bin_af.exists() {
        atomic_copy(&bin_af, &map_af)?;
    }
    let gdir = c.gate_dir();
    if load_known_good_manifest(&gdir, map).is_none() {
        let _ = snapshot_known_good(&gdir, &map_dir, map, &c.mods.clone(), true);
    }
    Ok(())
}

/// Snapshots the map's current working libraries, mods, spawns mode, and live settings.
/// Refuses to overwrite known-good while an unconfirmed `pending-change.json` is active unless `force`.
pub fn snapshot_known_good(
    gate_dir: &Path,
    map_dir: &Path,
    map: &str,
    fallback_mods: &[String],
    force: bool,
) -> Result<KnownGoodManifest, String> {
    if !force && read_pending_change(map_dir).is_some() {
        if let Some(existing) = load_known_good_manifest(gate_dir, map) {
            return Ok(existing);
        }
    }
    let dst = good_dir(gate_dir, map);
    std::fs::create_dir_all(&dst).map_err(|e| format!("mkdir {}: {e}", dst.display()))?;

    let mut manifest = KnownGoodManifest {
        map: map.to_string(),
        captured_at: now_unix(),
        ..Default::default()
    };

    let lm = map_dir.join("liblivemods.so");
    if lm.exists() {
        let (h, _) = snapshot_immutable_so(gate_dir, &lm, &dst.join("liblivemods.so"))?;
        manifest.livemods_hash = h;
    }
    let af = map_dir.join("libarkfix.so");
    if af.exists() {
        let (h, _) = snapshot_immutable_so(gate_dir, &af, &dst.join("libarkfix.so"))?;
        manifest.arkfix_hash = h;
    }
    let live_mods_path = map_dir.join(LIVE_MODS_TXT);
    if let Ok(raw) = std::fs::read_to_string(&live_mods_path) {
        atomic_write(&dst.join(LIVE_MODS_TXT), &raw)?;
        manifest.mods = raw
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()))
            .map(String::from)
            .collect();
    } else {
        manifest.mods = fallback_mods.to_vec();
        let body = if fallback_mods.is_empty() { String::new() } else { format!("{}\n", fallback_mods.join("\n")) };
        atomic_write(&dst.join(LIVE_MODS_TXT), &body)?;
    }
    let spawns_path = map_dir.join(FAST_SPAWNS_MODE);
    if let Ok(raw) = std::fs::read_to_string(&spawns_path) {
        atomic_write(&dst.join(FAST_SPAWNS_MODE), &raw)?;
        manifest.spawns_hash = hash_spawns_mode(&raw);
    } else {
        let _ = std::fs::remove_file(dst.join(FAST_SPAWNS_MODE));
    }
    let kv_path = map_dir.join(LIVE_SETTINGS_KV);
    if kv_path.exists() {
        let _ = atomic_copy(&kv_path, &dst.join(LIVE_SETTINGS_KV));
    }

    let body = format!(
        "map={}\nlivemods_hash={}\narkfix_hash={}\nspawns_hash={}\nmods={}\ncaptured_at={}\n",
        manifest.map,
        manifest.livemods_hash,
        manifest.arkfix_hash,
        manifest.spawns_hash,
        manifest.mods.join(","),
        manifest.captured_at,
    );
    atomic_write(&good_manifest_file(gate_dir, map), &body)?;
    Ok(manifest)
}

pub fn restore_known_good(gate_dir: &Path, map_dir: &Path, map: &str) -> Result<KnownGoodManifest, String> {
    let src = good_dir(gate_dir, map);
    let manifest = load_known_good_manifest(gate_dir, map)
        .ok_or_else(|| format!("no known-good snapshot for {map} in {}", src.display()))?;
    std::fs::create_dir_all(map_dir).map_err(|e| e.to_string())?;

    for name in ["liblivemods.so", "libarkfix.so", LIVE_MODS_TXT, LIVE_SETTINGS_KV] {
        let s = src.join(name);
        if s.exists() {
            atomic_copy(&s, &map_dir.join(name))?;
        }
    }
    if src.join(FAST_SPAWNS_MODE).exists() {
        atomic_copy(&src.join(FAST_SPAWNS_MODE), &map_dir.join(FAST_SPAWNS_MODE))?;
    } else {
        let _ = std::fs::remove_file(map_dir.join(FAST_SPAWNS_MODE));
    }
    Ok(manifest)
}

pub fn append_live_change(ark_dir: &Path, gate_dir: &Path, entry: &LiveChangeEntry) {
    let _ = std::fs::create_dir_all(gate_dir);
    let log_path = live_changes_log(gate_dir);
    if let Ok(line) = serde_json::to_string(entry) {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&log_path) {
            let _ = writeln!(f, "{line}");
        }
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(ark_dir.join("audit.log")) {
        let h = if entry.hash.is_empty() { String::new() } else { format!(" [{}]", short_hash(&entry.hash)) };
        let _ = writeln!(
            f,
            "{}\t{}\tgate\t[{}] {}{h} -> {} ({})",
            entry.ts, entry.who, entry.map, entry.what, entry.result, entry.detail
        );
    }
}

pub fn read_live_changes(gate_dir: &Path, limit: usize) -> Vec<LiveChangeEntry> {
    let raw = std::fs::read_to_string(live_changes_log(gate_dir)).unwrap_or_default();
    let mut entries: Vec<LiveChangeEntry> = raw
        .lines()
        .filter_map(|l| serde_json::from_str::<LiveChangeEntry>(l).ok())
        .collect();
    if entries.len() > limit {
        entries.drain(..entries.len() - limit);
    }
    entries.reverse();
    entries
}

pub fn record_live_change(
    c: &Config,
    who: &str,
    map: &str,
    kind: &str,
    what: &str,
    hash: &str,
    result: &str,
    detail: &str,
) {
    let entry = LiveChangeEntry {
        ts: stamp(),
        ts_unix: now_unix(),
        who: who.to_string(),
        map: map.to_string(),
        kind: kind.to_string(),
        what: what.to_string(),
        hash: hash.to_string(),
        result: result.to_string(),
        detail: detail.to_string(),
    };
    append_live_change(&c.ark_dir, &c.gate_dir(), &entry);
}

#[derive(Debug, Clone)]
pub enum SaveOutcome {
    Empty,
    Saved { players: usize, ms: u64, reply: String },
}

pub fn list_players_sync(c: &Config, map: &str) -> Result<Vec<(String, String)>, String> {
    let info = c.map_info(map).ok_or_else(|| format!("unknown cluster map '{map}'"))?;
    let (_, _, rcon_port) = config::ports(&c.game, info.index);
    let reply = arkrcon::command_at("127.0.0.1", rcon_port, &c.game.admin_password, "ListPlayers", Duration::from_secs(5))?;
    Ok(arkrcon::parse_players(&reply))
}

/// If players are online on `map`, runs `SaveWorld` over RCON and waits for disk confirmation.
/// Returns `Err` if players are online and `SaveWorld` fails (callers MUST abort the live change).
pub fn save_world_and_wait_sync(c: &Config, map: &str) -> Result<SaveOutcome, String> {
    let players = list_players_sync(c, map)?;
    if players.is_empty() {
        return Ok(SaveOutcome::Empty);
    }
    let before = c.map_save_file(map).map(|p| wait::snapshot_save_files(&[p])).unwrap_or_default();
    let info = c.map_info(map).ok_or_else(|| format!("unknown cluster map '{map}'"))?;
    let (_, _, rcon_port) = config::ports(&c.game, info.index);
    let t0 = Instant::now();
    let reply = arkrcon::command_at("127.0.0.1", rcon_port, &c.game.admin_password, "SaveWorld", Duration::from_secs(45))
        .map_err(|e| format!("SaveWorld failed on {map} with {} player(s) online: {e}", players.len()))?;
    if !before.is_empty() && !reply.to_ascii_lowercase().contains("saved") {
        let _ = wait::wait_save_file_advanced(&before, Duration::from_secs(3));
    }
    Ok(SaveOutcome::Saved {
        players: players.len(),
        ms: t0.elapsed().as_millis() as u64,
        reply: reply.trim().to_string(),
    })
}

pub async fn save_world_and_wait(c: &Config, map: &str) -> Result<SaveOutcome, String> {
    let c2 = c.clone();
    let map2 = map.to_string();
    tokio::task::spawn_blocking(move || save_world_and_wait_sync(&c2, &map2))
        .await
        .map_err(|e| e.to_string())?
}

pub fn find_fatal_log_lines(text: &str) -> Vec<String> {
    let mut hits = Vec::new();
    for line in text.lines() {
        let clean = line.trim();
        if clean.is_empty() {
            continue;
        }
        let low = clean.to_ascii_lowercase();
        if low.contains("lowlevelfatalerror")
            || low.contains("fatal error")
            || low.contains("signal 11 caught")
            || low.contains("assertion failed")
            || low.contains("bad name index")
            || low.contains("loglinker:warning")
            || low.contains("mount failed")
            || low.contains("gate refused")
        {
            hits.push(clean.to_string());
        }
    }
    hits
}

pub(crate) fn read_log_from(path: &Path, offset: u64) -> String {
    let Ok(mut f) = std::fs::File::open(path) else { return String::new() };
    let Ok(len) = f.metadata().map(|m| m.len()) else { return String::new() };
    if len <= offset || f.seek(SeekFrom::Start(offset)).is_err() {
        return String::new();
    }
    let mut s = String::new();
    let _ = f.read_to_string(&mut s);
    s
}

pub fn read_tail_crash_reason(log_path: &Path) -> String {
    let raw = std::fs::read(log_path).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    let tail: Vec<&str> = raw.lines().rev().take(40).collect();
    let joined: String = tail.into_iter().rev().collect::<Vec<_>>().join("\n");
    let fatals = find_fatal_log_lines(&joined);
    if !fatals.is_empty() {
        fatals.into_iter().take(3).collect::<Vec<_>>().join(" | ")
    } else {
        raw.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("unexpected server exit").trim().to_string()
    }
}

pub(crate) fn unit_active_sync(unit: &str) -> bool {
    Command::new("systemctl")
        .args(["is-active", "--quiet", unit])
        .stdin(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub(crate) fn map_pid_sync(c: &Config, map: &str) -> Option<u32> {
    if let Some(p) = read_live_pid(&c.map_dir(map).join(CHILD_PID)) {
        return Some(p);
    }
    let out = Command::new("systemctl")
        .args(["show", "-p", "MainPID", "--value", &c.unit(map)])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse::<u32>().ok().filter(|&p| p > 0)
}

pub(crate) fn testmap_pid_sync(unit: &str) -> Option<u32> {
    let out = crate::testmap::TestMapEntry::systemctl_user_cmd()
        .args(["show", "-p", "MainPID", "--value", unit])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse::<u32>().ok().filter(|&p| p > 0)
}

pub(crate) fn testmap_pid_for_entry(tm: &crate::testmap::TestMapEntry) -> Option<u32> {
    testmap_pid_sync(&tm.unit).or_else(|| tm.receipt_live_pid())
}

/// Sends a one-shot game-thread ping (`arkfix-ping.req`) and waits via inotify for `arkfix-ping.res`.
pub fn ping_arkfix(state_dir: &Path, timeout: Duration) -> Option<Value> {
    let req = state_dir.join(ARKFIX_PING_REQ);
    let res = state_dir.join(ARKFIX_PING_RES);
    let prev = std::fs::read_to_string(&res).ok();
    let _ = std::fs::write(&req, format!("{}\n", now_unix()));
    wait::wait_until_in_dir(state_dir, &[ARKFIX_PING_RES, ARKFIX_PING_REQ], timeout, || {
        if req.exists() {
            return None;
        }
        let cur = std::fs::read_to_string(&res).ok()?;
        if prev.as_deref() == Some(cur.as_str()) {
            return None;
        }
        serde_json::from_str::<Value>(&cur).ok()
    })
}

pub fn target_supports_hotswap(map_dir: &Path, pid: Option<u32>) -> bool {
    let Some(v) = read_json_file(&map_dir.join(ARKFIX_LOADED_JSON)) else { return false };
    v["hot_swap"].as_bool() == Some(true) && pid.is_none_or(|p| v["pid"].as_u64() == Some(p as u64))
}

/// Waits via inotify for `arkfix-loaded.json` or `livemods-loaded.json` to confirm an in-process
/// hot-swap to `hash` in the same PID; returns `(gen, elapsed_ms)`.
pub fn wait_hotswap_receipt(
    map_dir: &Path,
    receipt_file: &str,
    hash: &str,
    pid: Option<u32>,
    prev_receipt: Option<&Value>,
    timeout: Duration,
) -> Result<(u64, u64), String> {
    let t0 = Instant::now();
    let path = map_dir.join(receipt_file);
    let outcome = wait::wait_until_in_dir(map_dir, &[receipt_file], timeout, || {
        let v = read_json_file(&path)?;
        match check_hotswap_receipt(&v, prev_receipt, hash, pid) {
            ReceiptCheck::Loaded { generation } => Some(Ok((generation, t0.elapsed().as_millis() as u64))),
            ReceiptCheck::Failed(why) => Some(Err(format!("{receipt_file} reported failure for {}: {why}", short_hash(hash)))),
            ReceiptCheck::Pending => None,
        }
    });
    outcome.unwrap_or_else(|| {
        Err(format!("timed out after {} s waiting for {receipt_file} to confirm {}", timeout.as_secs(), short_hash(hash)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_contracts::sha256::{hash_mod, sha256_bytes as hash_bytes};

    fn tmp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ark-gate-{tag}-{}-{}", std::process::id(), now_unix()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn staging_gate_requires_pass_and_respects_blocklist() {
        let g = tmp_dir("pass-block");
        let h = hash_bytes(b"fake-liblivemods-bytes");
        assert!(check_pass(&g, "livemods", "TheIsland", &h, None).is_err());

        record_pass(
            &g,
            &PassRecord {
                kind: "livemods".into(),
                map: "TheIsland".into(),
                hash: h.clone(),
                mod_id: None,
                client_connected: false,
                save_copied: true,
                testmap: "stage-island".into(),
                passed_at: 100,
                by: "test".into(),
                detail: "no client".into(),
                client_kind: "none".into(),
            },
        )
        .unwrap();
        assert!(check_pass(&g, "livemods", "TheIsland", &h, None).is_err());

        record_pass(
            &g,
            &PassRecord {
                kind: "livemods".into(),
                map: "TheIsland".into(),
                hash: h.clone(),
                mod_id: None,
                client_connected: true,
                save_copied: true,
                testmap: "stage-island".into(),
                passed_at: 101,
                by: "test".into(),
                detail: "ok".into(),
                client_kind: "swarm".into(),
            },
        )
        .unwrap();
        let got = check_pass(&g, "livemods", "TheIsland", &h, None).unwrap();
        assert_eq!(got.client_kind, "swarm");
        assert!(check_pass(&g, "livemods", "Ragnarok", &h, None).is_ok());
        assert!(pass_file(&g, "livemods", "Ragnarok", &h).exists());

        record_pass(
            &g,
            &PassRecord {
                kind: "spawns".into(),
                map: "TheIsland".into(),
                hash: h.clone(),
                mod_id: None,
                client_connected: true,
                save_copied: true,
                testmap: "stage-island".into(),
                passed_at: 101,
                by: "test".into(),
                detail: "ok".into(),
                client_kind: "warm".into(),
            },
        )
        .unwrap();
        assert!(check_pass(&g, "spawns", "TheIsland", &h, None).is_ok());
        assert!(check_pass(&g, "spawns", "Ragnarok", &h, None).is_err());

        block_artifact(&g, "livemods", &h, "TheIsland", "Signal 11", 12).unwrap();
        let err = check_pass(&g, "livemods", "TheIsland", &h, None).unwrap_err();
        assert!(err.contains("BLOCKED"));
        let _ = std::fs::remove_dir_all(&g);
    }

    #[test]
    fn known_good_snapshot_and_restore_roundtrips_without_clobbering_pending() {
        let root = tmp_dir("good");
        let g = root.join("gate");
        let mdir = root.join("maps/TheIsland");
        std::fs::create_dir_all(&mdir).unwrap();
        std::fs::write(mdir.join("liblivemods.so"), b"good-v1").unwrap();
        std::fs::write(mdir.join("live-mods.txt"), "1404697612\n").unwrap();

        let snap = snapshot_known_good(&g, &mdir, "TheIsland", &[], true).unwrap();
        assert_eq!(snap.livemods_hash, hash_bytes(b"good-v1"));
        assert_eq!(snap.mods, vec!["1404697612"]);

        write_pending_change(
            &mdir,
            &PendingChange {
                ts: now_unix(),
                kind: "livemods".into(),
                what: "v2".into(),
                hash: hash_bytes(b"bad-v2"),
                mod_id: None,
                by: "agent".into(),
                prev_good_dir: good_dir(&g, "TheIsland").display().to_string(),
                hot_swapped: false,
                also: vec![],
            },
        )
        .unwrap();
        std::fs::write(mdir.join("liblivemods.so"), b"bad-v2").unwrap();
        std::fs::write(mdir.join("live-mods.txt"), "1404697612\n2863707757\n").unwrap();

        let snap2 = snapshot_known_good(&g, &mdir, "TheIsland", &[], false).unwrap();
        assert_eq!(snap2.livemods_hash, hash_bytes(b"good-v1"));

        restore_known_good(&g, &mdir, "TheIsland").unwrap();
        assert_eq!(std::fs::read(mdir.join("liblivemods.so")).unwrap(), b"good-v1");
        assert_eq!(std::fs::read_to_string(mdir.join("live-mods.txt")).unwrap(), "1404697612\n");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_unrun_arkfix_never_becomes_known_good_by_age() {
        let root = tmp_dir("unrun");
        let g = root.join("gate");
        let mdir = root.join("maps/Extinction");
        std::fs::create_dir_all(&mdir).unwrap();
        std::fs::write(mdir.join("libarkfix.so"), b"arkfix-good").unwrap();
        snapshot_known_good(&g, &mdir, "Extinction", &[], true).unwrap();
        let win = crash_window_secs();
        let promoted = now_unix() - 2 * win;
        let pc = PendingChange {
            ts: promoted,
            kind: "arkfix".into(),
            what: "promote arkfix".into(),
            hash: hash_bytes(b"arkfix-new"),
            mod_id: None,
            by: "test".into(),
            prev_good_dir: String::new(),
            hot_swapped: false,
            also: vec![],
        };
        write_pending_change(&mdir, &pc).unwrap();
        std::fs::write(mdir.join("libarkfix.so"), b"arkfix-new").unwrap();

        assert_eq!(change_running_since(&pc, promoted - 100), None);
        let restarted = now_unix() - 120;
        assert_eq!(change_running_since(&pc, restarted), Some(restarted));
        let snap = snapshot_known_good(&g, &mdir, "Extinction", &[], false).unwrap();
        assert_eq!(snap.arkfix_hash, hash_bytes(b"arkfix-good"));
        let hs = PendingChange { hot_swapped: true, ..pc.clone() };
        assert_eq!(change_running_since(&hs, promoted - 100), Some(promoted));
        let lm = PendingChange { kind: "livemods".into(), ..pc };
        assert_eq!(change_running_since(&lm, promoted - 100), Some(promoted));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mod_hash_is_deterministic_and_changes_on_asset_edit() {
        let root = tmp_dir("modhash");
        std::fs::create_dir_all(root.join("999/Sub")).unwrap();
        std::fs::write(root.join("999.mod"), b"mod-header").unwrap();
        std::fs::write(root.join("999/mod.info"), b"info").unwrap();
        std::fs::write(root.join("999/Sub/asset.uasset"), b"v1").unwrap();
        let h1 = hash_mod(&root, "999").unwrap();
        let h2 = hash_mod(&root, "999").unwrap();
        assert_eq!(h1, h2);
        std::fs::write(root.join("999/Sub/asset.uasset"), b"v2").unwrap();
        let h3 = hash_mod(&root, "999").unwrap();
        assert_ne!(h1, h3);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn snapshot_known_good_hardlinks_immutable_so_blobs_across_maps() {
        let root = tmp_dir("hardlink");
        let g = root.join("gate");
        let m1 = root.join("maps/TheIsland");
        let m2 = root.join("maps/Ragnarok");
        std::fs::create_dir_all(&m1).unwrap();
        std::fs::create_dir_all(&m2).unwrap();
        let bytes = b"\x7fELF-shared-libarkfix-bytes";
        std::fs::write(m1.join("libarkfix.so"), bytes).unwrap();
        std::fs::write(m2.join("libarkfix.so"), bytes).unwrap();

        let s1 = snapshot_known_good(&g, &m1, "TheIsland", &[], true).unwrap();
        let s2 = snapshot_known_good(&g, &m2, "Ragnarok", &[], true).unwrap();
        assert_eq!(s1.arkfix_hash, s2.arkfix_hash);

        let g1 = good_dir(&g, "TheIsland").join("libarkfix.so");
        let blob = g.join("blobs").join(&s1.arkfix_hash);
        assert!(blob.exists());
        #[cfg(unix)]
        {
            let g2 = good_dir(&g, "Ragnarok").join("libarkfix.so");
            use std::os::unix::fs::MetadataExt;
            let ino_b = std::fs::metadata(&blob).unwrap().ino();
            let ino_1 = std::fs::metadata(&g1).unwrap().ino();
            let ino_2 = std::fs::metadata(&g2).unwrap().ino();
            assert_eq!(ino_1, ino_b, "map 1 snapshot must hardlink blob");
            assert_eq!(ino_2, ino_b, "map 2 snapshot must share the same blob inode");
        }
        // In-place write to m1 must NOT corrupt the immutable good snapshot.
        std::fs::write(m1.join("libarkfix.so"), b"mutated-in-place").unwrap();
        assert_eq!(std::fs::read(&g1).unwrap(), bytes);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn swap_record_persists_and_parses_arkfix_frame_gap_lines() {
        let root = tmp_dir("swaplog");
        let log = "arkfix: frame gap 140.0 ms (median 33.0 ms)\narkfix: frame gap 42.5 ms (median 33.0 ms) [arkfix + livemods hot swap]\n";
        assert_eq!(parse_worst_frame_gap_ms(log), Some(42.5));
        assert_eq!(parse_worst_frame_gap_ms("arkfix: frame gap 88.2 ms (median 33.0 ms)"), Some(88.2));
        assert_eq!(parse_worst_frame_gap_ms("unrelated line"), None);

        let rec = SwapRecord {
            ts: "20261221-230000".into(),
            ts_unix: 1000,
            actor: "test".into(),
            map: "TheIsland".into(),
            source: "reload-check".into(),
            mode: "hotswap".into(),
            from_arkfix: Some("aaaa".into()),
            to_arkfix: Some("bbbb".into()),
            from_livemods: Some("cccc".into()),
            to_livemods: Some("dddd".into()),
            duration_ms: 420,
            players_before: Some(4),
            players_after: Some(4),
            drops: Some(0),
            worst_gap_ms: Some(42.5),
            errors: vec![],
            fell_back: false,
            rolled_back: false,
            ok: true,
            detail: "smooth".into(),
        };
        append_swap_record(&root, &rec);
        let read = read_swap_records(&root, 10);
        assert_eq!(read, vec![rec]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
