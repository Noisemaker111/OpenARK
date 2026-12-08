//! Production safety gate for live ARK maps: content-hashed staging passes, artifact
//! blocklist, known-good snapshots, save-before-change, canary rollout (empty maps first),
//! one-command rollback (map or website), and structured live-change audit log.
//!
//! Directory layout under `<ark_dir>/gate/` (overridable with `ARKFIX_GATE_DIR`):
//! - `passes/<kind>-<map>-<sha256>.pass`   verified staging passes (key=value, readable without JSON)
//! - `blocked/<sha256>.block`              blocked artifact hashes after crash/failure
//! - `good/<map>/`                         last known-good libraries, mods, settings, and `manifest.kv`
//! - `staging/`                            freshly built libraries from `git push ark` (never auto-loaded)
//! - `live-changes.jsonl`                  append-only audit log (who, what, map, hash, result, detail)
use crate::config::{self, Config};
use crate::testmap;
use crate::util::{Sha256, hex};
use crate::wait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const DEFAULT_CRASH_WINDOW_SECS: u64 = 600; // 10 minutes (passive supervisor auto-rollback watch on every map)
/// Synchronous canary soak on the first empty map after hot-swap + active SaveWorld.
/// Kept to a few seconds (3 s default) because `watch_canary` triggers `SaveWorld`
/// actively and verifies exact loaded hash + real advancing ticks, while the supervisor
/// still enforces the full `DEFAULT_CRASH_WINDOW_SECS` (10 min) auto-rollback watch
/// passively in the background on every map.
pub const DEFAULT_CANARY_WINDOW_SECS: u64 = 3;
#[cfg_attr(not(unix), allow(dead_code))]
pub const CRASH_LOOP_WINDOW_SECS: u64 = 300; // 5 minutes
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

pub fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub fn default_actor() -> String {
    std::env::var("ARK_OWNER")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var("ARK_BY").ok().filter(|s| !s.trim().is_empty()))
        .or_else(|| std::env::var("USER").ok().filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| "ark command".into())
}

pub fn short_hash(h: &str) -> &str {
    h.get(..12).unwrap_or(h)
}

// ---------------------------------------------------------------------------
// Content hashing (exact same algorithms as crates/arkfix and crates/livemods)
// ---------------------------------------------------------------------------

pub fn hash_bytes(data: &[u8]) -> String {
    let mut s = Sha256::new();
    s.update(data);
    hex(&s.finish())
}

pub fn hash_file(path: &Path) -> Result<String, String> {
    let mut f = std::fs::File::open(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let mut s = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = f.read(&mut buf).map_err(|e| format!("read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        s.update(&buf[..n]);
    }
    Ok(hex(&s.finish()))
}

/// Deterministic content SHA-256 of an unpacked Workshop mod (`<mods_dir>/<id>.mod` +
/// every file under `<mods_dir>/<id>/` in sorted relative-path order). Matches the exact
/// hasher inside `crates/livemods/src/lib.rs`.
pub fn hash_mod(mods_dir: &Path, mod_id: &str) -> Result<String, String> {
    let dot_mod = mods_dir.join(format!("{mod_id}.mod"));
    let dot_bytes = std::fs::read(&dot_mod).map_err(|e| format!("read {}: {e}", dot_mod.display()))?;
    let mut s = Sha256::new();
    s.update(b"ark-mod-v1\0");
    s.update(mod_id.as_bytes());
    s.update(b"\0modfile\0");
    s.update(&(dot_bytes.len() as u64).to_le_bytes());
    s.update(&dot_bytes);

    let root = mods_dir.join(mod_id);
    if !root.is_dir() {
        return Err(format!("mod folder {} is missing", root.display()));
    }
    let mut rels: Vec<String> = Vec::new();
    collect_mod_files(&root, &root, &mut rels)?;
    rels.sort();
    let mut buf = [0u8; 65536];
    for rel in rels {
        let full = root.join(&rel);
        let mut f = std::fs::File::open(&full).map_err(|e| format!("read {}: {e}", full.display()))?;
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        s.update(b"file\0");
        s.update(rel.as_bytes());
        s.update(b"\0");
        s.update(&len.to_le_bytes());
        loop {
            let n = f.read(&mut buf).map_err(|e| format!("read {}: {e}", full.display()))?;
            if n == 0 {
                break;
            }
            s.update(&buf[..n]);
        }
    }
    Ok(hex(&s.finish()))
}

fn collect_mod_files(root: &Path, dir: &Path, out: &mut Vec<String>) -> Result<(), String> {
    for entry in std::fs::read_dir(dir).map_err(|e| format!("readdir {}: {e}", dir.display()))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".tmp") || name.ends_with(".uncompressed_size") {
            continue;
        }
        let ft = entry.file_type().map_err(|e| e.to_string())?;
        if ft.is_dir() {
            collect_mod_files(root, &path, out)?;
        } else if ft.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| e.to_string())?
                .to_string_lossy()
                .replace('\\', "/");
            out.push(rel);
        }
    }
    Ok(())
}

/// Deterministic content SHA-256 of `fast-spawns.mode` content (whitespace-normalized).
/// Matches the exact hasher inside `crates/livemods/src/spawns.rs`.
pub fn hash_spawns_mode(spec: &str) -> String {
    let norm = normalize_spawns_mode(spec);
    let mut s = Sha256::new();
    s.update(b"ark-spawns-v1\0");
    s.update(norm.as_bytes());
    hex(&s.finish())
}

pub fn normalize_spawns_mode(spec: &str) -> String {
    spec.split_whitespace().collect::<Vec<_>>().join(" ")
}

// ---------------------------------------------------------------------------
// Gate file paths & key=value records (readable by arkfix/livemods without serde)
// ---------------------------------------------------------------------------

pub fn passes_dir(gate_dir: &Path) -> PathBuf {
    gate_dir.join("passes")
}

pub fn blocked_dir(gate_dir: &Path) -> PathBuf {
    gate_dir.join("blocked")
}

pub fn good_dir(gate_dir: &Path, map: &str) -> PathBuf {
    gate_dir.join("good").join(map)
}

pub fn staging_dir(gate_dir: &Path) -> PathBuf {
    gate_dir.join("staging")
}

pub fn live_changes_log(gate_dir: &Path) -> PathBuf {
    gate_dir.join("live-changes.jsonl")
}

pub fn pass_file(gate_dir: &Path, kind: &str, map: &str, hash: &str) -> PathBuf {
    passes_dir(gate_dir).join(format!("{kind}-{map}-{hash}.pass"))
}

pub fn block_file(gate_dir: &Path, hash: &str) -> PathBuf {
    blocked_dir(gate_dir).join(format!("{hash}.block"))
}

fn parse_kv(raw: &str) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = t.split_once('=') {
            m.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    m
}

fn atomic_write(path: &Path, body: &str) -> Result<(), String> {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).map_err(|e| format!("mkdir {}: {e}", p.display()))?;
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    std::fs::write(&tmp, body).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("rename {}: {e}", path.display()))
}

pub fn atomic_copy(src: &Path, dst: &Path) -> Result<(), String> {
    if let Some(p) = dst.parent() {
        std::fs::create_dir_all(p).map_err(|e| format!("mkdir {}: {e}", p.display()))?;
    }
    let tmp = dst.with_extension(format!("tmp.{}", std::process::id()));
    std::fs::copy(src, &tmp).map_err(|e| format!("copy {} -> {}: {e}", src.display(), tmp.display()))?;
    std::fs::rename(&tmp, dst).map_err(|e| format!("rename {}: {e}", dst.display()))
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
    /// True when `arkfix` was hot-swapped in place (no process restart), so the supervisor's
    /// crash window starts immediately at `ts` instead of waiting for a newer process PID.
    #[serde(default)]
    pub hot_swapped: bool,
    /// The other parts of a combined change (`ark promote all` putting arkfix and livemods
    /// down together, several mods mounted at once). A crash blocks every part, not just
    /// `kind`/`hash`, since any of them may be the cause and all of them are rolled back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also: Vec<ChangePart>,
}

/// One artifact of a combined pending change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChangePart {
    pub kind: String,
    pub hash: String,
    #[serde(default)]
    pub mod_id: Option<String>,
}

impl PendingChange {
    /// Every artifact this change put on the map, the primary one first, each hash once.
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

/// Blocks every part of `pc` after a crash or rollback; returns the hashes blocked.
pub fn block_pending_change(gate_dir: &Path, pc: &PendingChange, map: &str, reason: &str, crash_uptime_s: u64) -> Vec<String> {
    pc.parts()
        .into_iter()
        .filter(|p| block_artifact(gate_dir, &p.kind, &p.hash, map, reason, crash_uptime_s).is_ok())
        .map(|p| p.hash)
        .collect()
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct KnownGoodManifest {
    pub map: String,
    pub livemods_hash: String,
    pub arkfix_hash: String,
    pub spawns_hash: String,
    pub mods: Vec<String>,
    pub captured_at: u64,
}

pub fn record_pass(gate_dir: &Path, rec: &PassRecord) -> Result<PathBuf, String> {
    let p = pass_file(gate_dir, &rec.kind, &rec.map, &rec.hash);
    let clean = |s: &str| s.replace(['\r', '\n'], " ");
    let body = format!(
        "kind={}\nmap={}\nhash={}\nmod_id={}\nclient_connected={}\nsave_copied={}\ntestmap={}\npassed_at={}\nby={}\ndetail={}\n",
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
    );
    atomic_write(&p, &body)?;
    Ok(p)
}

pub fn check_blocked(gate_dir: &Path, hash: &str) -> Option<BlockRecord> {
    let raw = std::fs::read_to_string(block_file(gate_dir, hash)).ok()?;
    let kv = parse_kv(&raw);
    Some(BlockRecord {
        kind: kv.get("kind").cloned().unwrap_or_default(),
        hash: kv.get("hash").cloned().unwrap_or_else(|| hash.to_string()),
        map: kv.get("map").cloned().unwrap_or_default(),
        reason: kv.get("reason").cloned().unwrap_or_else(|| "blocked after crash".into()),
        blocked_at: kv.get("blocked_at").and_then(|v| v.parse().ok()).unwrap_or(0),
        crash_uptime_s: kv.get("crash_uptime_s").and_then(|v| v.parse().ok()).unwrap_or(0),
    })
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

pub fn unblock_artifact(gate_dir: &Path, hash: &str) -> Result<bool, String> {
    let p = block_file(gate_dir, hash);
    if !p.exists() {
        return Ok(false);
    }
    std::fs::remove_file(&p).map_err(|e| format!("remove {}: {e}", p.display()))?;
    Ok(true)
}

/// The server libraries (livemods, arkfix) are the same bytes on every map, so one pass of
/// a build, on any map's staging copy with a client, proves it for all of them; promote
/// then goes to an empty map first and rolls back on a crash. Mods and spawn modes act on
/// the map's own world, so theirs stay per map.
pub fn pass_is_per_build(kind: &str) -> bool {
    matches!(kind, "livemods" | "arkfix")
}

pub fn read_pass(gate_dir: &Path, kind: &str, map: &str, hash: &str) -> Option<PassRecord> {
    let own = pass_file(gate_dir, kind, map, hash);
    let path = if own.exists() || !pass_is_per_build(kind) {
        own
    } else {
        let suffix = format!("-{hash}.pass");
        std::fs::read_dir(passes_dir(gate_dir))
            .ok()?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(&format!("{kind}-")) && n.ends_with(&suffix)))
            .min()?
    };
    let raw = std::fs::read_to_string(path).ok()?;
    let kv = parse_kv(&raw);
    Some(PassRecord {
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
    })
}

/// Checks whether `(kind, map, hash)` is allowed onto a production map:
/// 1. Never allowed if `hash` is in `blocked/`.
/// 2. Must have a recorded pass in `passes/` with `client_connected=true` and `save_copied=true`.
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
        // The build's pass from another map, written under this map's name too: arkfix
        // builds before this change look a livemods pass up by map before loading it.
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

// ---------------------------------------------------------------------------
// Known-good snapshots, pending-change tracking & structured audit log
// ---------------------------------------------------------------------------

pub fn load_known_good_manifest(gate_dir: &Path, map: &str) -> Option<KnownGoodManifest> {
    let raw = std::fs::read_to_string(good_dir(gate_dir, map).join("manifest.kv")).ok()?;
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
    map_dir.join("pending-change.json")
}

/// Since when the running server has been running a pending change: livemods, mods and
/// spawns take effect in the running process when applied, arkfix only in a process
/// started after it. None while the running process predates an arkfix change.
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

/// Ensures per-map `liblivemods.so` and `libarkfix.so` exist in `maps/<map>/`, seeded
/// from `/srv/ark/bin/` if absent, and seeds `gate/good/<map>/` if no known-good exists yet.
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

/// Snapshots the map's current working libraries, mods list, spawn mode, and live settings
/// into `gate/good/<map>/`. Skips overwriting known-good when an unconfirmed `pending-change.json`
/// is still inside the crash window (unless `force` is true), so consecutive changes can never
/// overwrite the last proven-healthy snapshot.
pub fn snapshot_known_good(
    gate_dir: &Path,
    map_dir: &Path,
    map: &str,
    fallback_mods: &[String],
    force: bool,
) -> Result<KnownGoodManifest, String> {
    // An unproven change stays out of known-good until the supervisor sees it survive; its
    // age alone proves nothing (a preloaded library may not have run yet).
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
        atomic_copy(&lm, &dst.join("liblivemods.so"))?;
        manifest.livemods_hash = hash_file(&lm).unwrap_or_default();
    }
    let af = map_dir.join("libarkfix.so");
    if af.exists() {
        atomic_copy(&af, &dst.join("libarkfix.so"))?;
        manifest.arkfix_hash = hash_file(&af).unwrap_or_default();
    }
    let live_mods_path = map_dir.join("live-mods.txt");
    if let Ok(raw) = std::fs::read_to_string(&live_mods_path) {
        atomic_write(&dst.join("live-mods.txt"), &raw)?;
        manifest.mods = raw
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()))
            .map(String::from)
            .collect();
    } else {
        manifest.mods = fallback_mods.to_vec();
        let body = if fallback_mods.is_empty() {
            String::new()
        } else {
            format!("{}\n", fallback_mods.join("\n"))
        };
        atomic_write(&dst.join("live-mods.txt"), &body)?;
    }
    let spawns_path = map_dir.join("fast-spawns.mode");
    if let Ok(raw) = std::fs::read_to_string(&spawns_path) {
        atomic_write(&dst.join("fast-spawns.mode"), &raw)?;
        manifest.spawns_hash = hash_spawns_mode(&raw);
    } else {
        let _ = std::fs::remove_file(dst.join("fast-spawns.mode"));
    }
    let kv_path = map_dir.join("live-settings.kv");
    if kv_path.exists() {
        let _ = atomic_copy(&kv_path, &dst.join("live-settings.kv"));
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
    atomic_write(&dst.join("manifest.kv"), &body)?;
    Ok(manifest)
}

/// Restores `map_dir` from `gate/good/<map>/` (libraries, live-mods.txt, fast-spawns.mode,
/// live-settings.kv) and returns the restored manifest.
pub fn restore_known_good(gate_dir: &Path, map_dir: &Path, map: &str) -> Result<KnownGoodManifest, String> {
    let src = good_dir(gate_dir, map);
    let manifest = load_known_good_manifest(gate_dir, map)
        .ok_or_else(|| format!("no known-good snapshot for {map} in {}", src.display()))?;
    std::fs::create_dir_all(map_dir).map_err(|e| e.to_string())?;

    if src.join("liblivemods.so").exists() {
        atomic_copy(&src.join("liblivemods.so"), &map_dir.join("liblivemods.so"))?;
    }
    if src.join("libarkfix.so").exists() {
        atomic_copy(&src.join("libarkfix.so"), &map_dir.join("libarkfix.so"))?;
    }
    if src.join("live-mods.txt").exists() {
        atomic_copy(&src.join("live-mods.txt"), &map_dir.join("live-mods.txt"))?;
    }
    if src.join("fast-spawns.mode").exists() {
        atomic_copy(&src.join("fast-spawns.mode"), &map_dir.join("fast-spawns.mode"))?;
    } else {
        let _ = std::fs::remove_file(map_dir.join("fast-spawns.mode"));
    }
    if src.join("live-settings.kv").exists() {
        let _ = atomic_copy(&src.join("live-settings.kv"), &map_dir.join("live-settings.kv"));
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
    // Mirror a concise line into audit.log so the existing Activity view sees it too.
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
        ts: crate::stamp(),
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

// ---------------------------------------------------------------------------
// Save-before-change (blocks until SaveWorld completes when players are on)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum SaveOutcome {
    Empty,
    Saved { players: usize, ms: u64, reply: String },
}

fn save_file_stamp(c: &Config, map: &str) -> Option<(PathBuf, (u64, u32), u64)> {
    let p = c.map_save_file(map)?;
    let meta = std::fs::metadata(&p).ok()?;
    let dur = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some((p, (dur.as_secs(), dur.subsec_nanos()), meta.len()))
}

pub fn list_players_sync(c: &Config, map: &str) -> Result<Vec<(String, String)>, String> {
    let info = c.map_info(map).ok_or_else(|| format!("unknown cluster map '{map}'"))?;
    let (_, _, rcon_port) = config::ports(&c.game, info.index);
    let reply = arkrcon::command_at("127.0.0.1", rcon_port, &c.game.admin_password, "ListPlayers", Duration::from_secs(5))?;
    Ok(arkrcon::parse_players(&reply))
}

/// If players are online on `map`, runs `SaveWorld` over RCON and waits for the save to
/// complete on disk. Returns `Err` if players are online and `SaveWorld` fails (callers
/// MUST abort the live change).
pub fn save_world_and_wait_sync(c: &Config, map: &str) -> Result<SaveOutcome, String> {
    let players = list_players_sync(c, map)?;
    if players.is_empty() {
        return Ok(SaveOutcome::Empty);
    }
    let before = save_file_stamp(c, map);
    let info = c.map_info(map).ok_or_else(|| format!("unknown cluster map '{map}'"))?;
    let (_, _, rcon_port) = config::ports(&c.game, info.index);
    let t0 = Instant::now();
    let reply = arkrcon::command_at("127.0.0.1", rcon_port, &c.game.admin_password, "SaveWorld", Duration::from_secs(45))
        .map_err(|e| format!("SaveWorld failed on {map} with {} player(s) online: {e}", players.len()))?;
    // Wait up to 3s for the save file's mtime/size to reflect the flush if it was already there.
    if let Some((ref path, before_mt, _)) = before {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if let Ok(meta) = std::fs::metadata(path) {
                let mt = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| (d.as_secs(), d.subsec_nanos()))
                    .unwrap_or((0, 0));
                if mt > before_mt {
                    break;
                }
            }
            if reply.to_ascii_lowercase().contains("saved") {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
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

// ---------------------------------------------------------------------------
// Fatal log detection & health checks
// ---------------------------------------------------------------------------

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

fn read_log_from(path: &Path, offset: u64) -> String {
    let Ok(mut f) = std::fs::File::open(path) else {
        return String::new();
    };
    let Ok(len) = f.metadata().map(|m| m.len()) else {
        return String::new();
    };
    if len <= offset {
        return String::new();
    }
    if f.seek(SeekFrom::Start(offset)).is_err() {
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

fn resolve_cluster_map(c: &Config, name: &str) -> Result<String, String> {
    let norm = |x: &str| x.to_lowercase().replace([' ', '_', '-'], "");
    let want = norm(name);
    let maps = c.cluster_maps();
    if let Some(m) = maps.iter().find(|m| norm(&m.map) == want || norm(&m.title) == want) {
        return Ok(m.map.clone());
    }
    let hits: Vec<_> = maps.iter().filter(|m| norm(&m.map).contains(&want) || norm(&m.title).contains(&want)).collect();
    match hits[..] {
        [one] => Ok(one.map.clone()),
        [] => Err(format!("no cluster map called '{name}'")),
        _ => Err(format!("'{name}' could be {}", hits.iter().map(|m| m.title.as_str()).collect::<Vec<_>>().join(" or "))),
    }
}

fn unit_active_sync(unit: &str) -> bool {
    Command::new("systemctl")
        .args(["is-active", "--quiet", unit])
        .stdin(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn map_pid_sync(c: &Config, map: &str) -> Option<u32> {
    let cp = c.map_dir(map).join("child.pid");
    if let Ok(raw) = std::fs::read_to_string(&cp) {
        if let Ok(p) = raw.trim().parse::<u32>() {
            if Path::new(&format!("/proc/{p}")).exists() {
                return Some(p);
            }
        }
    }
    let out = Command::new("systemctl")
        .args(["show", "-p", "MainPID", "--value", &c.unit(map)])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse::<u32>().ok().filter(|&p| p > 0)
}

fn testmap_pid_sync(unit: &str) -> Option<u32> {
    let out = Command::new("systemctl")
        .args(["--user", "show", "-p", "MainPID", "--value", unit])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse::<u32>().ok().filter(|&p| p > 0)
}

// ---------------------------------------------------------------------------
// CLI: ark stage <livemods|arkfix|mod|spawns> <artifact> --map <Map> ...
// ---------------------------------------------------------------------------

fn read_json_file(path: &Path) -> Option<Value> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<Value>(&raw).ok()
}

/// Sends a one-shot game-thread ping (`arkfix-ping.req`) to a running server with our
/// hot-swap `libarkfix.so` and waits for `arkfix-ping.res` (answered on the next tick).
fn ping_arkfix(state_dir: &Path, timeout: Duration) -> Option<Value> {
    let req = state_dir.join("arkfix-ping.req");
    let res = state_dir.join("arkfix-ping.res");
    let prev = std::fs::read_to_string(&res).ok();
    let _ = std::fs::write(&req, format!("{}\n", now_unix()));
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !req.exists() {
            if let Ok(cur) = std::fs::read_to_string(&res) {
                if prev.as_deref() != Some(cur.as_str()) {
                    if let Ok(v) = serde_json::from_str::<Value>(&cur) {
                        return Some(v);
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    None
}

/// Writes a one-shot ping request (`ark-bench-req.txt`) to a warm client running `Step::Serve`.
fn send_warm_client_ping(win64_dir: &Path) -> Result<String, String> {
    let id = format!("stage-{}-{}", std::process::id(), now_unix());
    let req = win64_dir.join("ark-bench-req.txt");
    let req_tmp = win64_dir.join("ark-bench-req.txt.tmp");
    std::fs::write(&req_tmp, format!("#id={id}\n")).map_err(|e| format!("write warm client ping: {e}"))?;
    std::fs::rename(&req_tmp, &req).map_err(|e| format!("rename warm client ping: {e}"))?;
    Ok(id)
}

/// Waits for `ark-bench-res.json` to answer a previously sent ping id.
fn wait_warm_client_ping(win64_dir: &Path, id: &str, timeout: Duration) -> Result<Value, String> {
    let res = win64_dir.join("ark-bench-res.json");
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Some(v) = read_json_file(&res) {
            if v["id"].as_str() == Some(id) {
                return Ok(v);
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Err(format!("warm client in {} did not answer ping within {} s", win64_dir.display(), timeout.as_secs()))
}

fn warm_client_status_ok(win64_dir: &Path) -> bool {
    let Some(st) = read_json_file(&win64_dir.join("ark-bench-status.json")) else { return false };
    let unix_s = st["unix_s"].as_u64().unwrap_or(0);
    st["serving"].as_bool() == Some(true)
        && st["connected"].as_bool() == Some(true)
        && st["in_body"].as_bool() == Some(true)
        && now_unix().saturating_sub(unix_s) <= 20
}

fn discover_warm_client_dir(ark_dir: &Path, tm_name: &str) -> Option<PathBuf> {
    let meta = ark_dir.join("winclient/warm").join(format!("{tm_name}.json"));
    let v = read_json_file(&meta)?;
    let dir = PathBuf::from(v["win64"].as_str()?);
    let st = read_json_file(&dir.join("ark-bench-status.json"))?;
    let unix_s = st["unix_s"].as_u64().unwrap_or(0);
    if st["serving"].as_bool() == Some(true) && now_unix().saturating_sub(unix_s) <= 20 {
        Some(dir)
    } else {
        None
    }
}

/// A complete staging pass for a library build on any map (library passes are per build,
/// so `read_pass` finds one under any map name).
fn build_passed(gate_dir: &Path, kind: &str, hash: &str) -> bool {
    read_pass(gate_dir, kind, "", hash).is_some_and(|p| p.client_connected && p.save_copied)
}

/// Which staged libraries still need a staging pass: (kind, path, hash). A build already
/// passed (on any map: library passes are per build) or blocked is not staged again; a
/// blocked one is an error, since promote would refuse it anyway.
fn stage_all_todo(gate_dir: &Path, libs: &[(&str, String)]) -> Result<Vec<(String, String, String)>, String> {
    let mut todo = Vec::new();
    for (kind, path) in libs {
        let hash = hash_file(Path::new(path))?;
        if let Some(blk) = check_blocked(gate_dir, &hash) {
            return Err(format!("REFUSED: {kind} {} is BLOCKED ({}); build a fixed one first", short_hash(&hash), blk.reason));
        }
        if build_passed(gate_dir, kind, &hash) {
            println!("[stage] {kind} {} already passed staging; skipped", short_hash(&hash));
        } else {
            todo.push((kind.to_string(), path.clone(), hash));
        }
    }
    Ok(todo)
}

/// `ark stage all [--livemods <so>] [--arkfix <so>] --map <Map> ...`: stages both staged
/// libraries on one testmap and client in one command, livemods first (arkfix may restart an
/// older testmap), skipping any build that already has a pass.
fn cmd_stage_all(c: &Config, args: &[&str]) -> Result<(), String> {
    let t0 = Instant::now();
    let staging = staging_dir(&c.gate_dir());
    let mut livemods = staging.join("liblivemods.so").display().to_string();
    let mut arkfix = staging.join("libarkfix.so").display().to_string();
    let mut dry_run = false;
    let mut forward: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match (args[i], args.get(i + 1)) {
            ("--livemods", Some(v)) => {
                livemods = v.to_string();
                i += 2;
            }
            ("--arkfix", Some(v)) => {
                arkfix = v.to_string();
                i += 2;
            }
            ("--dry-run", _) => {
                dry_run = true;
                i += 1;
            }
            (a, _) => {
                forward.push(a);
                i += 1;
            }
        }
    }
    let todo = stage_all_todo(&c.gate_dir(), &[("livemods", livemods), ("arkfix", arkfix)])?;
    if dry_run || todo.is_empty() {
        for (kind, _, hash) in &todo {
            println!("[stage] would stage {kind} {}", short_hash(hash));
        }
        println!("[stage] {}", if todo.is_empty() { "nothing to stage: every staged library already passed" } else { "--dry-run: nothing changed" });
        return Ok(());
    }
    for (kind, path, _) in &todo {
        let mut a: Vec<&str> = vec![kind.as_str(), path.as_str()];
        a.extend(forward.iter().copied());
        cmd_stage(c, &a)?;
    }
    println!("[stage] all: {} librar{} passed in {} ms", todo.len(), if todo.len() == 1 { "y" } else { "ies" }, t0.elapsed().as_millis());
    Ok(())
}

pub fn cmd_stage(c: &Config, args: &[&str]) -> Result<(), String> {
    if let ["all", rest @ ..] = args {
        return cmd_stage_all(c, rest);
    }
    if args.len() < 2 {
        return Err(
            "usage:\n  ark stage all [--livemods <so>] [--arkfix <so>] --map <Map> [--testmap <name>] [--wait-client] [--dry-run]   (both staged libraries; skips builds that already passed)\n  ark stage livemods <path.so> --map <Map> [--testmap <name>] [--wait-client] [--soak <secs>] [--client-dir <win64>] [--by <who>]\n  ark stage arkfix <path.so> --map <Map> [--testmap <name>] [--wait-client] [--soak <secs>] [--client-dir <win64>] [--by <who>]\n  ark stage mod <workshop-id> --map <Map> [--testmap <name>] [--wait-client] [--soak <secs>] [--client-dir <win64>] [--by <who>]\n  ark stage spawns <mode-spec> --map <Map> [--testmap <name>] [--wait-client] [--soak <secs>] [--client-dir <win64>] [--by <who>]"
                .into(),
        );
    }
    let t_stage_start = Instant::now();
    let kind = args[0];
    let artifact = args[1];
    if !matches!(kind, "livemods" | "arkfix" | "mod" | "spawns") {
        return Err(format!("unknown stage kind '{kind}'; expected livemods, arkfix, mod, or spawns"));
    }
    let mut map_arg: Option<String> = None;
    let mut testmap_name: Option<String> = None;
    let mut wait_client = false;
    let mut soak_secs: u64 = 1;
    let mut soak_explicit = false;
    let mut client_dir: Option<PathBuf> = None;
    let mut by = default_actor();

    let mut i = 2;
    while i < args.len() {
        match args[i] {
            "--map" if i + 1 < args.len() => {
                map_arg = Some(args[i + 1].to_string());
                i += 2;
            }
            "--testmap" if i + 1 < args.len() => {
                testmap_name = Some(args[i + 1].to_string());
                i += 2;
            }
            "--wait-client" => {
                wait_client = true;
                i += 1;
            }
            "--soak" if i + 1 < args.len() => {
                soak_secs = args[i + 1].parse().map_err(|_| "invalid --soak seconds")?;
                soak_explicit = true;
                i += 2;
            }
            "--client-dir" if i + 1 < args.len() => {
                client_dir = Some(PathBuf::from(args[i + 1]));
                i += 2;
            }
            "--by" if i + 1 < args.len() => {
                by = args[i + 1].to_string();
                i += 2;
            }
            other => return Err(format!("unknown option '{other}' for 'ark stage'")),
        }
    }

    let map = resolve_cluster_map(c, map_arg.as_deref().ok_or("missing --map <Map>")?)?;
    let tm_name = testmap_name.unwrap_or_else(|| format!("stage-{}", map.to_ascii_lowercase()));

    let tm = testmap::find(&c.ark_dir, &tm_name).ok_or_else(|| {
        format!(
            "staging testmap '{tm_name}' is not running. Start a staging copy of {map}'s save first:\n  ark testmap up {tm_name} --from-save {map} --wait"
        )
    })?;
    let unit_st = testmap::user_unit_state(&tm.unit);
    if !testmap::is_unit_running_state(&unit_st) {
        return Err(format!(
            "staging testmap '{tm_name}' is {unit_st}. Start it first: ark testmap up {tm_name} --from-save {map} --wait"
        ));
    }
    if tm.source_save_map.as_deref() != Some(map.as_str()) {
        return Err(format!(
            "REFUSED: staging testmap '{tm_name}' was NOT initialized from {map}'s save (source_save_map={:?}). Recreate with:\n  ark testmap down {tm_name} --purge && ark testmap up {tm_name} --from-save {map} --wait",
            tm.source_save_map
        ));
    }

    let target = wait::target_from_testmap(c, &tm);
    let resolved_client_dir = client_dir.clone().or_else(|| discover_warm_client_dir(&c.ark_dir, &tm.name));
    let check_tm_players = || -> Result<Vec<(String, String)>, String> {
        let r = arkrcon::command_at("127.0.0.1", tm.rcon_port, &tm.admin_password, "ListPlayers", Duration::from_secs(5))?;
        let rcon_players = arkrcon::parse_players(&r);
        if !rcon_players.is_empty() {
            return Ok(rcon_players);
        }
        // Off-PC emulated-Steam clients (`--offpc-client`) stay in AGameState::PlayerArray
        // and spawn a real body even when AShooterGameMode::PlayerDatas (ListPlayers) omits
        // them after a failed Steam auth ticket. Only accept this fallback when BOTH the
        // server's own `live-mods.json` (PlayerArray) AND the warm client's fresh live status
        // agree that the client is connected and in a body (post-change we also do a full
        // active round-trip ping).
        let cdir = client_dir.clone().or_else(|| discover_warm_client_dir(&c.ark_dir, &tm.name));
        if let Some(ref dir) = cdir {
            if warm_client_status_ok(dir) {
                if let Some(lm) = read_json_file(&tm.state_dir.join("live-mods.json")) {
                    let server_players: Vec<(String, String)> = lm["players"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|p| {
                            let name = p["name"].as_str()?.trim();
                            if name.is_empty() { None } else { Some((name.to_string(), "warm-client".to_string())) }
                        })
                        .collect();
                    if !server_players.is_empty() {
                        return Ok(server_players);
                    }
                }
            }
        }
        Ok(Vec::new())
    };

    let mut players = check_tm_players().map_err(|e| format!("staging testmap '{tm_name}' RCON unavailable: {e}"))?;
    if players.is_empty() {
        if wait_client {
            println!("[stage] waiting for a real client to connect to staging testmap '{tm_name}' (game port {}, query {})...", tm.game_port, tm.query_port);
            wait::wait_players(&target, 1, false)?;
            players = check_tm_players()?;
        }
    }
    if players.is_empty() {
        return Err(format!(
            "REFUSED: staging gate requires a client connected to testmap '{tm_name}' (0 players connected on port {}). Connect a client (or pass --wait-client / run `bun tools/vps.ts stage ...` which connects the headless client automatically).",
            tm.game_port
        ));
    }
    println!(
        "[stage] staging testmap '{}' verified: copy of {} save, {} client(s) connected ({})",
        tm.name,
        map,
        players.len(),
        players.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", ")
    );

    // Compute artifact content hash.
    let mods_dir = c.server_dir().join("ShooterGame/Content/Mods");
    let (hash, mod_id_opt, what_desc) = match kind {
        "livemods" => {
            let p = Path::new(artifact);
            let h = hash_file(p)?;
            (h, None, format!("stage livemods {}", p.display()))
        }
        "arkfix" => {
            let p = Path::new(artifact);
            let h = hash_file(p)?;
            (h, None, format!("stage arkfix {}", p.display()))
        }
        "mod" => {
            if !config::valid_mod_id(artifact) {
                return Err(format!("invalid mod id '{artifact}'"));
            }
            let h = hash_mod(&mods_dir, artifact)?;
            (h, Some(artifact.to_string()), format!("stage mod {artifact}"))
        }
        "spawns" => {
            let norm = normalize_spawns_mode(artifact);
            let h = hash_spawns_mode(&norm);
            (h, None, format!("stage spawns '{norm}'"))
        }
        _ => unreachable!(),
    };

    let gdir = c.gate_dir();
    if let Some(blk) = check_blocked(&gdir, &hash) {
        return Err(format!(
            "REFUSED: {kind} artifact {} is already BLOCKED ({}). Fix the artifact so its content hash changes before re-staging.",
            short_hash(&hash),
            blk.reason
        ));
    }

    let log_offset = std::fs::metadata(&target.log_path).map(|m| m.len()).unwrap_or(0);
    let pid_before = testmap_pid_sync(&tm.unit);
    let arkfix_receipt_before = read_json_file(&tm.state_dir.join("arkfix-loaded.json"));
    let supports_hotswap = arkfix_receipt_before.as_ref().is_some_and(|v| {
        v["hot_swap"].as_bool() == Some(true)
            && pid_before.is_none_or(|p| v["pid"].as_u64() == Some(p as u64))
    });
    let mut arkfix_restarted = false;
    let mut load_ms: u64 = 0;
    let soak_ms: u64;

    // Helper: soak for `secs` while watching for crashes and fatal log errors every 50 ms.
    // Also fires the post-change warm-client ping at the start of soak (after the new artifact
    // is active) so the client's game-thread frame runs in parallel with the server soak.
    let pending_ping_id = std::cell::RefCell::new(None::<String>);
    let soak_and_watch = |secs: u64, what: &str| -> Result<u64, String> {
        if pending_ping_id.borrow().is_none() {
            if let Some(ref cdir) = resolved_client_dir {
                if let Ok(id) = send_warm_client_ping(cdir) {
                    *pending_ping_id.borrow_mut() = Some(id);
                }
            }
        }
        let t0 = Instant::now();
        let deadline = t0 + Duration::from_secs(secs);
        while Instant::now() < deadline {
            if !testmap::is_unit_running_state(&testmap::user_unit_state(&tm.unit)) {
                let why = read_tail_crash_reason(&target.log_path);
                let _ = block_artifact(&gdir, kind, &hash, &map, &format!("crashed staging {what}: {why}"), 0);
                return Err(format!("STAGING CRASH: testmap '{tm_name}' died after {what} (hash {} BLOCKED): {why}", short_hash(&hash)));
            }
            let delta = read_log_from(&target.log_path, log_offset);
            let fatals = find_fatal_log_lines(&delta);
            if !fatals.is_empty() {
                let why = fatals.into_iter().take(3).collect::<Vec<_>>().join(" | ");
                let _ = block_artifact(&gdir, kind, &hash, &map, &format!("staging fatal error {what}: {why}"), 0);
                return Err(format!("STAGING FAILED: fatal log error after {what} (hash {} BLOCKED): {why}", short_hash(&hash)));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(t0.elapsed().as_millis() as u64)
    };

    // Apply the artifact to the staging testmap and verify it does not crash or error.
    let apply_res: Result<String, String> = match kind {
        "livemods" => {
            let t_load0 = Instant::now();
            let lm_receipt_path = tm.state_dir.join("livemods-loaded.json");
            let prev_gen = read_json_file(&lm_receipt_path).and_then(|v| v["gen"].as_u64()).unwrap_or(0);
            let already_loaded = read_json_file(&lm_receipt_path).is_some_and(|v| {
                v["sha256"].as_str() == Some(hash.as_str())
                    && v["ok"].as_bool() == Some(true)
                    && pid_before.is_none_or(|p| v["pid"].as_u64() == Some(p as u64))
            });
            atomic_copy(Path::new(artifact), &tm.livemods_so)?;
            let mut loaded_ticks: Option<u64> = None;
            if supports_hotswap {
                let deadline = Instant::now() + Duration::from_secs(10);
                while Instant::now() < deadline {
                    if !testmap::is_unit_running_state(&testmap::user_unit_state(&tm.unit)) {
                        let why = read_tail_crash_reason(&target.log_path);
                        let _ = block_artifact(&gdir, kind, &hash, &map, &format!("crashed staging livemods: {why}"), 0);
                        return Err(format!("STAGING CRASH: testmap '{tm_name}' died loading livemods {} (blocked): {why}", short_hash(&hash)));
                    }
                    if let Some(v) = read_json_file(&lm_receipt_path) {
                        let same_pid = pid_before.is_none_or(|p| v["pid"].as_u64() == Some(p as u64));
                        let same_hash = v["sha256"].as_str() == Some(hash.as_str());
                        let newer_gen = v["gen"].as_u64().unwrap_or(0) > prev_gen;
                        if same_pid && same_hash && (newer_gen || already_loaded) {
                            if v["ok"].as_bool() != Some(true) {
                                let why = v["error"].as_str().unwrap_or("dlopen failed");
                                return Err(format!("STAGING FAILED: livemods {} failed to load: {why}", short_hash(&hash)));
                            }
                            loaded_ticks = v["ticks"].as_u64();
                            break;
                        }
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                if loaded_ticks.is_none() {
                    return Err(format!("STAGING FAILED: server did not confirm loading livemods {} within 10 s", short_hash(&hash)));
                }
            }
            load_ms = t_load0.elapsed().as_millis() as u64;
            let wait_s = if supports_hotswap { soak_secs.max(1) } else if soak_explicit { soak_secs } else { 6 };
            println!("[stage] livemods {} active in {} ms; verifying {}s of live ticks...", short_hash(&hash), load_ms, wait_s);
            soak_ms = soak_and_watch(wait_s, "livemods load")?;
            let tick_note = if let Some(t0) = loaded_ticks {
                let ping = ping_arkfix(&tm.state_dir, Duration::from_secs(3))
                    .ok_or_else(|| "STAGING FAILED: server game thread stopped answering ping after livemods load".to_string())?;
                if ping["livemods_sha256"].as_str() != Some(hash.as_str()) {
                    return Err(format!("STAGING FAILED: active livemods hash mismatch after soak"));
                }
                let t1 = ping["ticks"].as_u64().unwrap_or(0);
                if t1 <= t0 {
                    return Err(format!("STAGING FAILED: server tick counter did not advance after livemods load ({t0} -> {t1})"));
                }
                format!(", {} ticks verified", t1 - t0)
            } else {
                String::new()
            };
            Ok(format!("livemods {} loaded ({load_ms}ms) & soaked {wait_s}s{tick_note} on {} with client connected", short_hash(&hash), tm.name))
        }
        "mod" => {
            let t_load0 = Instant::now();
            let live_mods_path = tm.state_dir.join("live-mods.txt");
            let mut list: Vec<String> = std::fs::read_to_string(&live_mods_path)
                .unwrap_or_default()
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect();
            let already_listed = list.iter().any(|x| x == artifact);
            if !already_listed {
                list.push(artifact.to_string());
            }
            atomic_write(&live_mods_path, &format!("{}\n", list.join("\n")))?;
            let reload_id = if already_listed {
                let rid = format!("r-{}-{}", std::process::id(), now_unix());
                let _ = atomic_write(&tm.state_dir.join("live-mod-reload.req"), &format!("{rid}\n"));
                Some(rid)
            } else {
                None
            };
            println!("[stage] live-{} mod {artifact} (hash {}) on staging testmap '{}'...", if already_listed { "reloading" } else { "mounting" }, short_hash(&hash), tm.name);
            let deadline = Instant::now() + Duration::from_secs(60);
            let mut mounted = false;
            while Instant::now() < deadline {
                if !testmap::is_unit_running_state(&testmap::user_unit_state(&tm.unit)) {
                    let why = read_tail_crash_reason(&target.log_path);
                    let _ = block_artifact(&gdir, kind, &hash, &map, &format!("crashed staging mounting mod {artifact}: {why}"), 0);
                    return Err(format!("STAGING CRASH: testmap '{tm_name}' crashed while live-mounting mod {artifact} (hash {} BLOCKED): {why}", short_hash(&hash)));
                }
                let delta = read_log_from(&target.log_path, log_offset);
                let fatals = find_fatal_log_lines(&delta);
                if !fatals.is_empty() {
                    let why = fatals.into_iter().take(3).collect::<Vec<_>>().join(" | ");
                    let _ = block_artifact(&gdir, kind, &hash, &map, &format!("staging fatal error mounting mod {artifact}: {why}"), 0);
                    return Err(format!("STAGING FAILED: fatal log error mounting mod {artifact} (hash {} BLOCKED): {why}", short_hash(&hash)));
                }
                if let Some(ref rid) = reload_id {
                    if let Some(rv) = read_json_file(&tm.state_dir.join("live-mod-reload.res")) {
                        if rv["id"].as_str() == Some(rid.as_str()) {
                            if rv["ok"].as_bool() == Some(true) {
                                mounted = true;
                                break;
                            }
                            let why = rv["error"].as_str().unwrap_or("live mod reload failed");
                            return Err(format!("STAGING FAILED: mod {artifact} reload failed ({why})"));
                        }
                    }
                } else if let Some(v) = read_json_file(&tm.state_dir.join("live-mods.json")) {
                    let phase = v["phase"].as_str().unwrap_or("");
                    let has_mod = v["mods"].as_array().is_some_and(|a| a.iter().any(|x| x.as_str() == Some(artifact)));
                    if has_mod && phase == "done" {
                        mounted = true;
                        break;
                    }
                    if matches!(phase, "failed" | "blocked" | "gate_refused") {
                        let why = v["why"].as_str().unwrap_or("live mount failed");
                        return Err(format!("STAGING FAILED: mod {artifact} live-mount phase={phase} ({why})"));
                    }
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            if !mounted {
                return Err(format!("STAGING FAILED: timed out waiting for mod {artifact} to mount on '{tm_name}'"));
            }
            load_ms = t_load0.elapsed().as_millis() as u64;
            let pre_ticks = if supports_hotswap {
                ping_arkfix(&tm.state_dir, Duration::from_secs(2)).and_then(|v| v["ticks"].as_u64())
            } else {
                None
            };
            soak_ms = soak_and_watch(soak_secs.min(10).max(1), &format!("mod {artifact}"))?;
            let tick_note = if let Some(t0) = pre_ticks {
                let ping = ping_arkfix(&tm.state_dir, Duration::from_secs(3))
                    .ok_or_else(|| "STAGING FAILED: server stopped answering ping after mod mount".to_string())?;
                let t1 = ping["ticks"].as_u64().unwrap_or(0);
                if t1 <= t0 {
                    return Err(format!("STAGING FAILED: server tick counter did not advance after mod mount ({t0} -> {t1})"));
                }
                format!(", {} ticks verified", t1 - t0)
            } else {
                String::new()
            };
            Ok(format!("mod {artifact} ({}) live-mounted ({load_ms}ms{tick_note}) cleanly on {} with client connected", short_hash(&hash), tm.name))
        }
        "spawns" => {
            let norm = normalize_spawns_mode(artifact);
            let mode_path = tm.state_dir.join("fast-spawns.mode");
            atomic_write(&mode_path, &format!("{norm}\n"))?;
            let diag_path = tm.state_dir.join("spawn-diag.json");
            let prev_diag = std::fs::read_to_string(&diag_path).ok();
            let _ = std::fs::write(tm.state_dir.join("spawn-diag.req"), "1\n");
            let deadline = Instant::now() + Duration::from_secs(soak_secs.max(3));
            let mut saw_diag = false;
            while Instant::now() < deadline {
                if !testmap::is_unit_running_state(&testmap::user_unit_state(&tm.unit)) {
                    let why = read_tail_crash_reason(&target.log_path);
                    let _ = block_artifact(&gdir, kind, &hash, &map, &format!("crashed staging spawns '{norm}': {why}"), 0);
                    return Err(format!("STAGING CRASH: testmap '{tm_name}' died after spawns change (hash {} BLOCKED): {why}", short_hash(&hash)));
                }
                if let Ok(cur) = std::fs::read_to_string(&diag_path) {
                    if prev_diag.as_deref() != Some(cur.as_str()) {
                        saw_diag = true;
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            if !saw_diag {
                return Err(format!("STAGING FAILED: testmap '{tm_name}' did not acknowledge spawns change (spawn-diag.json did not update)"));
            }
            soak_ms = soak_and_watch(soak_secs.max(1), "spawns change")?;
            Ok(format!("spawns '{norm}' ({}) verified on {} with client connected", short_hash(&hash), tm.name))
        }
        "arkfix" => {
            if !tm.arkfix_so.starts_with(&tm.dir) {
                return Err(format!(
                    "REFUSED: testmap '{tm_name}' loads the shared {} (made before testmaps had their own copy); staging would change it for every testmap. Recreate it: ark testmap down {tm_name} --purge && ark testmap up {tm_name} --from-save {map} --offpc-client --wait",
                    tm.arkfix_so.display()
                ));
            }
            if supports_hotswap {
                let t_load0 = Instant::now();
                let receipt_path = tm.state_dir.join("arkfix-loaded.json");
                let prev_gen = arkfix_receipt_before.as_ref().and_then(|v| v["gen"].as_u64()).unwrap_or(0);
                let already_loaded = arkfix_receipt_before.as_ref().is_some_and(|v| v["sha256"].as_str() == Some(hash.as_str()));
                atomic_copy(Path::new(artifact), &tm.arkfix_so)?;
                let mut loaded: Option<(u64, u64, f64)> = None;
                let deadline = Instant::now() + Duration::from_secs(10);
                while Instant::now() < deadline {
                    if !testmap::is_unit_running_state(&testmap::user_unit_state(&tm.unit)) {
                        let why = read_tail_crash_reason(&target.log_path);
                        let _ = block_artifact(&gdir, kind, &hash, &map, &format!("crashed staging arkfix hot-swap: {why}"), 0);
                        return Err(format!("STAGING CRASH: testmap '{tm_name}' crashed hot-swapping arkfix {} (blocked): {why}", short_hash(&hash)));
                    }
                    if let Some(v) = read_json_file(&receipt_path) {
                        let same_pid = pid_before.is_none_or(|p| v["pid"].as_u64() == Some(p as u64));
                        let same_hash = v["sha256"].as_str() == Some(hash.as_str());
                        let newer_gen = v["gen"].as_u64().unwrap_or(0) > prev_gen;
                        if same_pid && same_hash && (newer_gen || already_loaded) {
                            if v["ok"].as_bool() != Some(true) {
                                let why = v["error"].as_str().unwrap_or("arkfix hot-swap failed");
                                return Err(format!("STAGING FAILED: arkfix {} hot-swap failed: {why}", short_hash(&hash)));
                            }
                            loaded = Some((
                                v["gen"].as_u64().unwrap_or(0),
                                v["ticks"].as_u64().unwrap_or(0),
                                v["swap_ms"].as_f64().unwrap_or(0.0),
                            ));
                            break;
                        }
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                let Some((new_gen, loaded_ticks, swap_ms)) = loaded else {
                    return Err(format!("STAGING FAILED: server did not confirm hot-swap of arkfix {} within 10 s", short_hash(&hash)));
                };
                load_ms = t_load0.elapsed().as_millis() as u64;
                let wait_s = soak_secs.max(1);
                println!(
                    "[stage] hot-swapped arkfix {} -> gen {new_gen} ({swap_ms:.1} ms in-proc, {load_ms} ms wall, zero restart); verifying {wait_s}s of live ticks...",
                    short_hash(&hash)
                );
                soak_ms = soak_and_watch(wait_s, "arkfix hot-swap")?;
                let ping = ping_arkfix(&tm.state_dir, Duration::from_secs(3))
                    .ok_or_else(|| "STAGING FAILED: server game thread stopped answering ping after arkfix hot-swap".to_string())?;
                if ping["arkfix_sha256"].as_str() != Some(hash.as_str()) {
                    return Err("STAGING FAILED: active arkfix hash mismatch after soak".into());
                }
                let t1 = ping["ticks"].as_u64().unwrap_or(0);
                if t1 <= loaded_ticks {
                    return Err(format!("STAGING FAILED: server tick counter did not advance after arkfix hot-swap ({loaded_ticks} -> {t1})"));
                }
                Ok(format!(
                    "arkfix {} hot-swapped to gen {new_gen} ({swap_ms:.1}ms, 0 restart, {} ticks verified) on {} with client connected",
                    short_hash(&hash),
                    t1 - loaded_ticks,
                    tm.name
                ))
            } else {
                // Fallback for testmaps booted with an older pre-hotswap libarkfix.so.
                arkfix_restarted = true;
                atomic_copy(Path::new(artifact), &tm.arkfix_so)?;
                let _ = Command::new("systemctl").args(["--user", "restart", &tm.unit]).stdin(Stdio::null()).status();
                wait::wait_ready(&target)?;
                if wait_client {
                    wait::wait_players(&target, 1, false)?;
                }
                soak_ms = soak_and_watch(soak_secs.max(3), "arkfix restart")?;
                Ok(format!("arkfix {} booted & soaked {}s on {} with client connected", short_hash(&hash), soak_secs, tm.name))
            }
        }
        _ => unreachable!(),
    };

    let detail = match apply_res {
        Ok(d) => d,
        Err(e) => {
            record_live_change(c, &by, &map, "stage_fail", &what_desc, &hash, "failed", &e);
            return Err(e);
        }
    };

    // Post-soak invariant checks: still alive, same PID (even for hot-swapped arkfix!), 0 fatal log errors, client still connected & in body.
    let delta = read_log_from(&target.log_path, log_offset);
    let fatals = find_fatal_log_lines(&delta);
    if !fatals.is_empty() {
        let why = fatals.into_iter().take(3).collect::<Vec<_>>().join(" | ");
        let _ = block_artifact(&gdir, kind, &hash, &map, &format!("staging log errors: {why}"), 0);
        record_live_change(c, &by, &map, "stage_fail", &what_desc, &hash, "blocked", &why);
        return Err(format!("STAGING FAILED (hash {} BLOCKED): fatal/linker errors in staging log: {why}", short_hash(&hash)));
    }
    if !arkfix_restarted {
        let pid_after = testmap_pid_sync(&tm.unit);
        if pid_before.is_some() && pid_after != pid_before {
            let why = format!("staging PID changed ({pid_before:?} -> {pid_after:?})");
            let _ = block_artifact(&gdir, kind, &hash, &map, &why, 0);
            record_live_change(c, &by, &map, "stage_fail", &what_desc, &hash, "blocked", &why);
            return Err(format!("STAGING FAILED (hash {} BLOCKED): {why}", short_hash(&hash)));
        }
    }
    let players_after = check_tm_players().map_err(|e| format!("staging RCON died after applying change: {e}"))?;
    if players_after.is_empty() {
        let why = "connected client dropped during staging test";
        record_live_change(c, &by, &map, "stage_fail", &what_desc, &hash, "failed", why);
        return Err(format!("STAGING FAILED: {why}"));
    }

    let mut client_ping_ms: u64 = 0;
    let resolved_client_dir = resolved_client_dir.or_else(|| discover_warm_client_dir(&c.ark_dir, &tm.name));
    if let Some(ref cdir) = resolved_client_dir {
        let tp = Instant::now();
        let pid_opt = pending_ping_id.borrow_mut().take();
        let ping_id = match pid_opt {
            Some(id) => id,
            None => send_warm_client_ping(cdir)?,
        };
        let res = wait_warm_client_ping(cdir, &ping_id, Duration::from_secs(5))?;
        client_ping_ms = tp.elapsed().as_millis() as u64;
        if res["ok"].as_bool() != Some(true) || res["connected"].as_bool() != Some(true) || res["in_body"].as_bool() != Some(true) {
            let why = format!(
                "warm client unhealthy after change (connected={}, in_body={}, map={})",
                res["connected"], res["in_body"], res["map"]
            );
            record_live_change(c, &by, &map, "stage_fail", &what_desc, &hash, "failed", &why);
            return Err(format!("STAGING FAILED: {why}"));
        }
        println!(
            "[stage] warm client confirmed in_body=true on {} (tick {}, ping {client_ping_ms} ms)",
            res["map"].as_str().unwrap_or(&map),
            res["ticks"].as_u64().unwrap_or(0)
        );
    }

    let pass = PassRecord {
        kind: kind.to_string(),
        map: map.clone(),
        hash: hash.clone(),
        mod_id: mod_id_opt,
        client_connected: true,
        save_copied: true,
        testmap: tm.name.clone(),
        passed_at: now_unix(),
        by: by.clone(),
        detail: detail.clone(),
    };
    let path = record_pass(&gdir, &pass)?;
    record_live_change(c, &by, &map, "stage_pass", &what_desc, &hash, "passed", &detail);
    let total_ms = t_stage_start.elapsed().as_millis() as u64;
    println!("[stage] timing: load={load_ms}ms soak={soak_ms}ms client_ping={client_ping_ms}ms total={total_ms}ms");
    println!("[stage] PASS recorded: {} ({})", path.display(), short_hash(&hash));
    Ok(())
}

// ---------------------------------------------------------------------------
// Canary ordering helper (pure & unit-tested)
// ---------------------------------------------------------------------------

/// Orders target maps so empty maps always come first (canary first), then populated maps.
/// Refuses if populated maps are targeted with zero empty maps available to canary on.
pub fn plan_canary_order(
    targets: &[(String, usize)],
    explicit_canary: Option<&str>,
) -> Result<(Vec<String>, Vec<String>), String> {
    let mut empty: Vec<String> = targets.iter().filter(|(_, p)| *p == 0).map(|(m, _)| m.clone()).collect();
    let populated: Vec<String> = targets.iter().filter(|(_, p)| *p > 0).map(|(m, _)| m.clone()).collect();
    if let Some(can) = explicit_canary {
        if let Some(pos) = empty.iter().position(|m| m == can) {
            let chosen = empty.remove(pos);
            empty.insert(0, chosen);
        } else if populated.iter().any(|m| m == can) {
            return Err(format!("REFUSED: canary map '{can}' currently has players online; pick an empty map"));
        } else {
            return Err(format!("REFUSED: canary map '{can}' is not among the running target maps"));
        }
    }
    if !populated.is_empty() && empty.is_empty() {
        return Err(format!(
            "REFUSED: canary required before touching populated map(s) [{}], but no empty running map is available. Start an empty map or wait for a map to empty.",
            populated.join(", ")
        ));
    }
    Ok((empty, populated))
}

// ---------------------------------------------------------------------------
// CLI: ark promote <livemods|arkfix|mod|spawns> <artifact> ...
// ---------------------------------------------------------------------------

/// Where `ark promote` applies a change: a cluster map, or a `--prod-gate` testmap that
/// stands in for one (own gate store in `<testmap>/gate`) so the full path can be proven
/// without touching a map people play on.
struct PromoteTarget {
    /// Map name passes and known-good snapshots are keyed by.
    key: String,
    label: String,
    map_dir: PathBuf,
    gate_dir: PathBuf,
    log_path: PathBuf,
    livemods_dst: PathBuf,
    arkfix_dst: PathBuf,
    tm: Option<testmap::TestMapEntry>,
}

impl PromoteTarget {
    fn cluster(c: &Config, map: &str) -> Self {
        Self {
            key: map.to_string(),
            label: map.to_string(),
            map_dir: c.map_dir(map),
            gate_dir: c.gate_dir(),
            log_path: c.server_log(map),
            livemods_dst: c.map_livemods_so(map),
            arkfix_dst: c.map_arkfix_so(map),
            tm: None,
        }
    }

    fn testmap(c: &Config, tm: testmap::TestMapEntry) -> Self {
        Self {
            key: tm.map.clone(),
            label: format!("testmap:{}", tm.name),
            map_dir: tm.state_dir.clone(),
            gate_dir: tm.dir.join("gate"),
            log_path: c.server_dir().join("ShooterGame/Saved/Logs").join(&tm.log_file),
            livemods_dst: tm.livemods_so.clone(),
            arkfix_dst: tm.arkfix_so.clone(),
            tm: Some(tm),
        }
    }

    fn active(&self, c: &Config) -> bool {
        match &self.tm {
            Some(tm) => testmap::is_unit_running_state(&testmap::user_unit_state(&tm.unit)),
            None => unit_active_sync(&c.unit(&self.key)),
        }
    }

    /// The game server's pid (not the supervisor's), so a restart under the supervisor shows.
    fn pid(&self, c: &Config) -> Option<u32> {
        let from_file = std::fs::read_to_string(self.map_dir.join("child.pid"))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .filter(|p| Path::new(&format!("/proc/{p}")).exists());
        match &self.tm {
            Some(tm) => from_file.or_else(|| testmap_pid_sync(&tm.unit)),
            None => from_file.or_else(|| map_pid_sync(c, &self.key)),
        }
    }

    fn rcon(&self, c: &Config, cmd: &str, timeout: Duration) -> Result<String, String> {
        match &self.tm {
            Some(tm) => arkrcon::command_at("127.0.0.1", tm.rcon_port, &tm.admin_password, cmd, timeout),
            None => {
                let info = c.map_info(&self.key).ok_or_else(|| format!("unknown cluster map '{}'", self.key))?;
                let (_, _, rcon_port) = config::ports(&c.game, info.index);
                arkrcon::command_at("127.0.0.1", rcon_port, &c.game.admin_password, cmd, timeout)
            }
        }
    }

    fn players(&self, c: &Config) -> Result<usize, String> {
        self.rcon(c, "ListPlayers", Duration::from_secs(5)).map(|r| arkrcon::parse_players(&r).len())
    }

    fn save_if_players(&self, c: &Config) -> Result<SaveOutcome, String> {
        if self.tm.is_none() {
            return save_world_and_wait_sync(c, &self.key);
        }
        let players = self.players(c)?;
        if players == 0 {
            return Ok(SaveOutcome::Empty);
        }
        let t0 = Instant::now();
        let reply = self
            .rcon(c, "SaveWorld", Duration::from_secs(45))
            .map_err(|e| format!("SaveWorld failed on {} with {players} player(s) online: {e}", self.label))?;
        Ok(SaveOutcome::Saved { players, ms: t0.elapsed().as_millis() as u64, reply: reply.trim().to_string() })
    }

    fn record(&self, c: &Config, by: &str, kind: &str, what: &str, hash: &str, result: &str, detail: &str) {
        let entry = LiveChangeEntry {
            ts: crate::stamp(),
            ts_unix: now_unix(),
            who: by.to_string(),
            map: self.label.clone(),
            kind: kind.to_string(),
            what: what.to_string(),
            hash: hash.to_string(),
            result: result.to_string(),
            detail: detail.to_string(),
        };
        append_live_change(&c.ark_dir, &self.gate_dir, &entry);
    }
}

/// One change `ark promote` rolls out: a library build, a Workshop mod or a spawn mode.
#[derive(Debug, Clone)]
struct Change {
    kind: String,
    artifact: String,
    hash: String,
    mod_id: Option<String>,
    what: String,
}

impl Change {
    fn resolve(c: &Config, kind: &str, artifact: &str) -> Result<Self, String> {
        let (hash, mod_id, what) = match kind {
            "livemods" | "arkfix" => (hash_file(Path::new(artifact))?, None, format!("promote {kind} {}", Path::new(artifact).display())),
            "mod" => {
                if !config::valid_mod_id(artifact) {
                    return Err(format!("invalid mod id '{artifact}'"));
                }
                let mods_dir = c.server_dir().join("ShooterGame/Content/Mods");
                (hash_mod(&mods_dir, artifact)?, Some(artifact.to_string()), format!("promote mod {artifact}"))
            }
            "spawns" => {
                let norm = normalize_spawns_mode(artifact);
                (hash_spawns_mode(&norm), None, format!("promote spawns '{norm}'"))
            }
            _ => return Err(format!("unknown promote kind '{kind}'; expected livemods, arkfix, mod, spawns, or all")),
        };
        Ok(Self { kind: kind.to_string(), artifact: artifact.to_string(), hash, mod_id, what })
    }

    fn is_library(&self) -> bool {
        pass_is_per_build(&self.kind)
    }

    /// Order within one map: arkfix last, since it may hand the map over to a new process.
    fn order(&self) -> u8 {
        match self.kind.as_str() {
            "livemods" => 0,
            "mod" => 1,
            "spawns" => 2,
            _ => 3,
        }
    }

    fn receipt_file(&self) -> &'static str {
        if self.kind == "arkfix" { "arkfix-loaded.json" } else { "livemods-loaded.json" }
    }

    fn ping_key(&self) -> &'static str {
        if self.kind == "arkfix" { "arkfix_sha256" } else { "livemods_sha256" }
    }
}

#[derive(Debug, Default)]
struct PromoteOpts {
    maps_spec: Option<String>,
    canary: Option<String>,
    testmap: Option<String>,
    soak_secs: u64,
    window: Option<u64>,
    by: String,
    /// Touch only maps nobody is on, checked again right before each map; the rest wait.
    empty_only: bool,
    /// Print the plan (what differs, passes, canary, waves) and change nothing.
    dry_run: bool,
    json: bool,
    arkfix: Option<String>,
    livemods: Option<String>,
}

fn parse_promote_opts(c: &Config, args: &[&str], allow_libs: bool) -> Result<PromoteOpts, String> {
    let mut o = PromoteOpts { soak_secs: 1, by: default_actor(), ..Default::default() };
    let mut i = 0;
    while i < args.len() {
        let val = args.get(i + 1).map(|v| v.to_string());
        match (args[i], val) {
            ("--maps", Some(v)) => o.maps_spec = Some(v),
            ("--testmap", Some(v)) => o.testmap = Some(v),
            ("--by", Some(v)) => o.by = v,
            ("--arkfix", Some(v)) if allow_libs => o.arkfix = Some(v),
            ("--livemods", Some(v)) if allow_libs => o.livemods = Some(v),
            ("--canary", Some(v)) => o.canary = Some(resolve_cluster_map(c, &v)?),
            ("--soak", Some(v)) => o.soak_secs = v.parse().map_err(|_| "invalid --soak seconds")?,
            ("--window", Some(v)) => o.window = Some(v.parse().map_err(|_| "invalid --window seconds")?),
            (flag @ ("--empty-only" | "--dry-run" | "--json"), _) => {
                match flag {
                    "--empty-only" => o.empty_only = true,
                    "--dry-run" => o.dry_run = true,
                    _ => o.json = true,
                }
                i += 1;
                continue;
            }
            (other, _) => return Err(format!("unknown option '{other}' for 'ark promote'")),
        }
        i += 2;
    }
    Ok(o)
}

const PROMOTE_USAGE: &str = "usage:
  ark promote all [--livemods <so>] [--arkfix <so>] [--maps <m1,m2>|all] [--canary <empty-map>] [--empty-only] [--dry-run [--json]] [--by <who>]
      both libraries (default /srv/ark/gate/staging/), only on maps not already running them: one canary, then every other map at once
  ark promote <livemods|arkfix|mod|spawns> <artifact> [--maps <m1,m2>|all] [--canary <empty-map>] [--soak <secs>] [--window <secs>] [--empty-only] [--dry-run] [--by <who>]
  ark promote <kind> <artifact> | all --testmap <prod-gate testmap> [--soak <secs>] [--window <secs>]   (proof on a stand-in live map)";

pub fn cmd_promote(c: &Config, args: &[&str]) -> Result<(), String> {
    match args {
        ["all", rest @ ..] => {
            let o = parse_promote_opts(c, rest, true)?;
            let staging = staging_dir(&c.gate_dir());
            let path = |given: &Option<String>, file: &str| given.clone().unwrap_or_else(|| staging.join(file).display().to_string());
            let changes = vec![
                Change::resolve(c, "livemods", &path(&o.livemods, "liblivemods.so"))?,
                Change::resolve(c, "arkfix", &path(&o.arkfix, "libarkfix.so"))?,
            ];
            run_promote(c, changes, &o)
        }
        [kind, artifact, rest @ ..] if !kind.starts_with('-') => {
            let o = parse_promote_opts(c, rest, false)?;
            run_promote(c, vec![Change::resolve(c, kind, artifact)?], &o)
        }
        _ => Err(PROMOTE_USAGE.into()),
    }
}

fn promote_targets(c: &Config, o: &PromoteOpts) -> Result<Vec<PromoteTarget>, String> {
    let targets: Vec<PromoteTarget> = if let Some(name) = &o.testmap {
        if o.maps_spec.is_some() || o.canary.is_some() {
            return Err("--testmap cannot be combined with --maps or --canary".into());
        }
        let tm = testmap::find(&c.ark_dir, name).ok_or_else(|| format!("no testmap called '{name}'"))?;
        if !tm.prod_gate || !tm.supervised {
            return Err(format!(
                "testmap '{name}' must run with --prod-gate --supervised to stand in for a live map (ark testmap up {name} --from-save <Map> --prod-gate --supervised)"
            ));
        }
        vec![PromoteTarget::testmap(c, tm)]
    } else {
        let names: Vec<String> = match o.maps_spec.as_deref() {
            None | Some("all") => c.cluster_maps().into_iter().map(|m| m.map).filter(|m| unit_active_sync(&c.unit(m))).collect(),
            Some(list) => {
                let mut v = Vec::new();
                for item in list.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    let m = resolve_cluster_map(c, item)?;
                    if !v.contains(&m) {
                        v.push(m);
                    }
                }
                v
            }
        };
        names.iter().map(|m| PromoteTarget::cluster(c, m)).collect()
    };
    if targets.is_empty() {
        return Err("no running cluster maps matched".into());
    }
    for t in &targets {
        if !t.active(c) {
            return Err(format!("{} is not running", t.label));
        }
    }
    Ok(targets)
}

/// The staging gate's answer without writing anything (for `--dry-run`).
fn pass_refusal(gate_dir: &Path, ch: &Change, map: &str) -> Option<String> {
    if let Some(blk) = check_blocked(gate_dir, &ch.hash) {
        return Some(format!("{} {} is BLOCKED ({})", ch.kind, short_hash(&ch.hash), blk.reason));
    }
    match read_pass(gate_dir, &ch.kind, map, &ch.hash) {
        None => Some(format!("{} {} has no staging pass", ch.kind, short_hash(&ch.hash))),
        Some(p) if !p.client_connected || !p.save_copied => Some(format!("{} {} staging pass is incomplete", ch.kind, short_hash(&ch.hash))),
        Some(p) if ch.mod_id.is_some() && p.mod_id != ch.mod_id => Some(format!("mod pass for {} has another mod id", short_hash(&ch.hash))),
        Some(_) => None,
    }
}

/// Writes a change's files into a target (libraries, the mod list, the spawn mode).
fn apply_change_files(c: &Config, t: &PromoteTarget, ch: &Change) -> Result<(), String> {
    let map_dir = &t.map_dir;
    match ch.kind.as_str() {
        "livemods" => {
            atomic_copy(Path::new(&ch.artifact), &t.livemods_dst)?;
            if t.tm.is_some() {
                let _ = atomic_copy(Path::new(&ch.artifact), &map_dir.join("liblivemods.so"));
            }
        }
        "arkfix" => atomic_copy(Path::new(&ch.artifact), &t.arkfix_dst)?,
        "mod" => match &t.tm {
            Some(_) => {
                let path = map_dir.join("live-mods.txt");
                let mut list: Vec<String> =
                    std::fs::read_to_string(&path).unwrap_or_default().lines().map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect();
                if !list.iter().any(|x| *x == ch.artifact) {
                    list.push(ch.artifact.clone());
                }
                atomic_write(&path, &format!("{}\n", list.join("\n")))?;
            }
            None => {
                let mut list = c.mods.clone();
                if !list.iter().any(|x| *x == ch.artifact) {
                    list.push(ch.artifact.clone());
                }
                crate::modinstall::write_live_mods(c, &t.key, &list)?;
            }
        },
        "spawns" => {
            let norm = normalize_spawns_mode(&ch.artifact);
            atomic_write(&map_dir.join("fast-spawns.mode"), &format!("{norm}\n"))?;
        }
        other => return Err(format!("unknown change kind '{other}'")),
    }
    Ok(())
}

/// Why a target's change failed, and whether its hash earned a block (a crash, a failed
/// load, a dead server) or only a rollback (the server never confirmed in time).
struct Failure {
    why: String,
    block: bool,
}

fn run_promote(c: &Config, mut changes: Vec<Change>, o: &PromoteOpts) -> Result<(), String> {
    let t_start = Instant::now();
    changes.sort_by_key(Change::order);
    let targets = promote_targets(c, o)?;
    let new_arkfix_hotswap = changes.iter().find(|ch| ch.kind == "arkfix").is_none_or(|ch| arkfix_so_supports_hotswap(Path::new(&ch.artifact)));

    // 1. What each target already runs, how it would take the change, and who is on (in parallel).
    let states: Vec<TargetState> = std::thread::scope(|s| {
        let handles: Vec<_> = targets
            .iter()
            .map(|t| {
                let changes = &changes;
                s.spawn(move || {
                    let pid = t.pid(c);
                    let needed: Vec<String> = changes
                        .iter()
                        .filter(|ch| {
                            !ch.is_library() || {
                                let dst = if ch.kind == "arkfix" { &t.arkfix_dst } else { &t.livemods_dst };
                                let receipt = read_json_file(&t.map_dir.join(ch.receipt_file()));
                                !library_is_current(&ch.hash, hash_file(dst).ok().as_deref(), receipt.as_ref(), pid)
                            }
                        })
                        .map(|ch| ch.kind.clone())
                        .collect();
                    let kinds: Vec<&str> = needed.iter().map(String::as_str).collect();
                    let mode = plan_apply_mode(&kinds, target_supports_hotswap(&t.map_dir, pid), new_arkfix_hotswap);
                    let players = if needed.is_empty() { 0 } else { t.players(c).unwrap_or(0) };
                    TargetState { label: t.label.clone(), players, needed, mode }
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });

    // 2. Staging gate for every change on every target that needs it, before touching any.
    let mut refusals: Vec<String> = Vec::new();
    for (t, st) in targets.iter().zip(&states) {
        for ch in changes.iter().filter(|ch| st.needed.contains(&ch.kind)) {
            if o.dry_run {
                if let Some(why) = pass_refusal(&t.gate_dir, ch, &t.key) {
                    if !refusals.contains(&why) {
                        refusals.push(why);
                    }
                }
            } else if let Err(e) = check_pass(&t.gate_dir, &ch.kind, &t.key, &ch.hash, ch.mod_id.as_deref()) {
                t.record(c, &o.by, "gate_refused", &ch.what, &ch.hash, "refused", &e);
                return Err(e);
            }
        }
    }

    // 3. Canaries that together cover every changing kind (usually one map), then the rest.
    let explicit = o.canary.as_deref().filter(|m| states.iter().any(|s| s.label == *m && !s.needed.is_empty()));
    let plan = plan_rollout(&states, explicit, o.testmap.is_none());
    let t_plan = t_start.elapsed().as_millis() as u64;
    let maps_for = |kind: &str| states.iter().filter(|s| s.needed.iter().any(|k| k == kind)).map(|s| s.label.clone()).collect::<Vec<_>>();
    let describe = |ch: &Change| {
        let maps = maps_for(&ch.kind);
        format!(
            "{} {}: {}",
            ch.kind,
            short_hash(&ch.hash),
            if maps.is_empty() { "every target already runs it".to_string() } else { format!("changes on [{}]", maps.join(", ")) }
        )
    };
    if o.dry_run {
        let (plan_ok, plan_err) = match &plan {
            Ok(p) => (Some(p), None),
            Err(e) => (None, Some(e.clone())),
        };
        if o.json {
            let gdir = targets.first().map(|t| t.gate_dir.clone()).unwrap_or_else(|| c.gate_dir());
            let v = json!({
                "changes": changes.iter().map(|ch| json!({
                    "kind": ch.kind,
                    "artifact": ch.artifact,
                    "hash": ch.hash,
                    "maps": maps_for(&ch.kind),
                    "blocked": check_blocked(&gdir, &ch.hash).is_some(),
                    "passed": maps_for(&ch.kind).first().is_none_or(|m| pass_refusal(&gdir, ch, m).is_none()),
                })).collect::<Vec<_>>(),
                "canaries": plan_ok.map(|p| p.canaries.clone()).unwrap_or_default(),
                "in_place": plan_ok.map(|p| p.in_place.clone()).unwrap_or_default(),
                "handover": plan_ok.map(|p| p.handover.clone()).unwrap_or_default(),
                "current": plan_ok.map(|p| p.current.clone()).unwrap_or_default(),
                "refusals": refusals.iter().cloned().chain(plan_err.clone()).collect::<Vec<_>>(),
                "plan_ms": t_plan,
            });
            println!("{v}");
        } else {
            for ch in &changes {
                println!("[promote] {}", describe(ch));
            }
            if let Some(p) = plan_ok {
                print_plan(p);
            }
            for r in refusals.iter().chain(plan_err.iter()) {
                println!("[promote] REFUSED: {r}");
            }
            println!("[promote] --dry-run: nothing changed (planned in {t_plan} ms)");
        }
        return Ok(());
    }
    let plan = plan?;
    for ch in &changes {
        println!("[promote] {}", describe(ch));
    }
    print_plan(&plan);

    let started = now_unix();
    let apply_target = |label: &str, is_canary: bool| -> Result<Option<String>, String> {
        let (t, st) = targets.iter().zip(&states).find(|(t, _)| t.label == label).ok_or_else(|| format!("no target {label}"))?;
        let needed: Vec<&Change> = changes.iter().filter(|ch| st.needed.contains(&ch.kind)).collect();
        let has_players = st.players > 0;
        // A rollback anywhere in the rollout (by the supervisor or by hand) stops it here.
        if let Some((m, why)) = targets.iter().find_map(|x| rolled_back_since(&x.map_dir, started).map(|w| (x.label.clone(), w))) {
            return Err(format!("PROMOTE HALTED before {}: {m} rolled back during this rollout ({why})", t.label));
        }
        let save_note = if o.empty_only {
            if t.players(c).map_or(true, |n| n > 0) {
                println!("[promote] {}: skipped, players on (--empty-only); promote it again once empty", t.label);
                return Ok(Some(t.label.clone()));
            }
            "empty map".to_string()
        } else {
            // Save before change when players are on; a failed save aborts.
            match t.save_if_players(c)? {
                SaveOutcome::Empty => "empty map".to_string(),
                SaveOutcome::Saved { players, ms, reply } => {
                    println!("[promote] {}: saved world ({players} player(s) online) in {ms} ms ({reply})", t.label);
                    format!("saved world ({players} on, {ms}ms)")
                }
            }
        };
        if t.tm.is_none() {
            seed_map_libraries(c, &t.key)?;
        }
        let map_dir = &t.map_dir;
        let pid_before = t.pid(c);
        let mut active_log = wait::resolve_active_log_path(&t.log_path, pid_before);
        let mut log_off = std::fs::metadata(&active_log).map(|m| m.len()).unwrap_or(0);
        let arkfix_before = read_json_file(&map_dir.join("arkfix-loaded.json"));
        let livemods_before = read_json_file(&map_dir.join("livemods-loaded.json"));
        let host_hotswap = target_supports_hotswap(map_dir, pid_before);
        let has_arkfix = needed.iter().any(|ch| ch.kind == "arkfix");
        let library = needed.iter().any(|ch| ch.is_library());
        let what = needed.iter().map(|ch| ch.what.as_str()).collect::<Vec<_>>().join(" + ");
        let primary = needed.iter().find(|ch| ch.kind == "arkfix").or(needed.first()).copied().ok_or("nothing to apply")?;

        // Known-good snapshot + pending change, which the supervisor rolls back on a crash.
        snapshot_known_good(&t.gate_dir, map_dir, &t.key, &c.mods.clone(), false)?;
        write_pending_change(
            map_dir,
            &PendingChange {
                ts: now_unix(),
                kind: primary.kind.clone(),
                what: what.clone(),
                hash: primary.hash.clone(),
                mod_id: primary.mod_id.clone(),
                by: o.by.clone(),
                prev_good_dir: good_dir(&t.gate_dir, &t.key).display().to_string(),
                hot_swapped: has_arkfix && st.mode == ApplyMode::InPlace,
                also: needed
                    .iter()
                    .filter(|ch| ch.hash != primary.hash)
                    .map(|ch| ChangePart { kind: ch.kind.clone(), hash: ch.hash.clone(), mod_id: ch.mod_id.clone() })
                    .collect(),
            },
        )?;

        // Apply: in place (hot-reload / hot-swap, each library's receipt confirmed), or one
        // handover onto all the new files when either arkfix side can't hot-swap.
        let mut failure: Option<Failure> = None;
        let restarted = st.mode == ApplyMode::Handover;
        if restarted {
            for ch in &needed {
                apply_change_files(c, t, ch)?;
            }
            hand_over_or_restore(c, t)?;
            // Handover may rotate UE's log to `<Map>_2.log`; re-resolve active log for post-switch checks.
            active_log = wait::resolve_active_log_path(&t.log_path, t.pid(c));
            log_off = std::fs::metadata(&active_log).map(|m| m.len()).unwrap_or(0);
            println!("[promote] {}: handed over to a new server on the new files (hot-swappable from now on)", t.label);
        } else {
            for ch in &needed {
                apply_change_files(c, t, ch)?;
                if !(ch.is_library() && host_hotswap) {
                    continue;
                }
                let before = if ch.kind == "arkfix" { arkfix_before.as_ref() } else { livemods_before.as_ref() };
                match wait_hotswap_receipt(map_dir, ch.receipt_file(), &ch.hash, pid_before, before, Duration::from_secs(8)) {
                    Ok((new_gen, ms)) => println!("[promote] {}: {} {} live in gen {new_gen} after {ms} ms (0 restart)", t.label, ch.kind, short_hash(&ch.hash)),
                    Err(e) => {
                        // A load the server reported failing is the build's fault; silence is
                        // not proof against it, so a timeout rolls back without blocking.
                        let block = !e.starts_with("timed out");
                        failure = Some(Failure { why: e, block });
                        break;
                    }
                }
            }
        }

        // Health proof: the canary saves and watches a short live window; every map checks it
        // stayed up, kept its pid, logged nothing fatal, runs the new hashes and answers RCON.
        let wait_s = if is_canary { o.soak_secs.max(1) } else if host_hotswap { 0 } else { 1 };
        let deadline = Instant::now() + Duration::from_secs(wait_s);
        let fail = |why: String| Some(Failure { why, block: true });
        if failure.is_none() && is_canary && library {
            let wt = match &t.tm {
                Some(tm) => wait::target_from_testmap(c, tm),
                None => wait::target_from_cluster_map(c, &t.key)?,
            };
            let win_s = o.window.unwrap_or_else(canary_window_secs);
            println!("[promote] {}: canary triggers SaveWorld + {win_s} s live check (passive {} s supervisor rollback active)", t.label, crash_window_secs());
            if let Err(e) = wait::watch_canary(&wt, Duration::from_secs(win_s), Duration::from_secs(CANARY_AUTOSAVE_LIMIT_SECS), true) {
                failure = fail(e);
            }
        }
        while failure.is_none() && Instant::now() < deadline {
            if !t.active(c) {
                failure = fail(read_tail_crash_reason(&active_log));
                break;
            }
            if !restarted {
                if let (Some(b), Some(a)) = (pid_before, t.pid(c)) {
                    if a != b {
                        failure = fail(format!("server process restarted during rollout ({b} -> {a})"));
                        break;
                    }
                }
            }
            let fatals = find_fatal_log_lines(&read_log_from(&active_log, log_off));
            if !fatals.is_empty() {
                failure = fail(fatals.into_iter().take(2).collect::<Vec<_>>().join(" | "));
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if failure.is_none() && host_hotswap && library && !restarted {
            match ping_arkfix(map_dir, Duration::from_secs(3)) {
                Some(ping) => {
                    if let Some(ch) = needed.iter().find(|ch| ch.is_library() && ping[ch.ping_key()].as_str() != Some(ch.hash.as_str())) {
                        failure = fail(format!("active {} hash mismatch after hot-swap", ch.kind));
                    }
                }
                None => failure = fail("server game thread did not answer arkfix-ping after hot-swap".into()),
            }
        }
        // The supervisor rolls a crash back and restarts before this loop looks, so the map
        // is up again on known-good (Ragnarok on 297c2874, 2026-12-07, was logged "applied").
        if failure.is_none() {
            failure = rolled_back_since(map_dir, started).map(|w| Failure { why: format!("crashed and was rolled back by its supervisor: {w}"), block: true });
        }
        // RCON last, after the receipts confirmed the load, with retries: a 6 s page-in or an
        // autosave must not roll back a healthy build (Gen2, 2026-12-07).
        if failure.is_none() {
            if let Err(e) = retry_rcon(RCON_CHECK_ATTEMPTS, RCON_CHECK_GAP, std::thread::sleep, |_| t.players(c)) {
                failure = fail(format!("RCON stopped answering after live change: {e}"));
            }
        }

        if let Some(Failure { why, block }) = failure {
            if block {
                // The supervisor may already have rolled back and restarted; blocking twice is harmless.
                for ch in &needed {
                    let _ = block_artifact(&t.gate_dir, &ch.kind, &ch.hash, &t.key, &why, wait_s);
                }
            }
            if read_pending_change(map_dir).is_some() {
                let active_now = t.active(c);
                let pid_now = t.pid(c);
                let host_now = active_now && target_supports_hotswap(map_dir, pid_now);
                let arkfix_now = read_json_file(&map_dir.join("arkfix-loaded.json"));
                let restored = restore_known_good(&t.gate_dir, map_dir, &t.key).ok();
                if t.tm.is_some() {
                    let good = good_dir(&t.gate_dir, &t.key);
                    if good.join("liblivemods.so").exists() {
                        let _ = atomic_copy(&good.join("liblivemods.so"), &t.livemods_dst);
                    }
                    if good.join("libarkfix.so").exists() {
                        let _ = atomic_copy(&good.join("libarkfix.so"), &t.arkfix_dst);
                    }
                }
                clear_pending_change(map_dir);
                if has_arkfix {
                    let restored_hash = restored.as_ref().map(|m| m.arkfix_hash.as_str()).unwrap_or("");
                    let restored_hotswap = !restored_hash.is_empty() && arkfix_so_supports_hotswap(&t.arkfix_dst);
                    let mut rolled_back_live = false;
                    match plan_arkfix_rollback(active_now, true, host_now, restored_hotswap) {
                        RollbackAction::NoRestartNeeded => rolled_back_live = true,
                        RollbackAction::TryHotSwapThenRestart => {
                            if wait_hotswap_receipt(map_dir, "arkfix-loaded.json", restored_hash, pid_now, arkfix_now.as_ref(), Duration::from_secs(5)).is_ok() {
                                rolled_back_live = ping_arkfix(map_dir, Duration::from_secs(3)).is_some_and(|p| p["arkfix_sha256"].as_str() == Some(restored_hash));
                            }
                        }
                        RollbackAction::Restart => {}
                    }
                    if !rolled_back_live {
                        println!("[promote] {}: restored libarkfix.so ({}) cannot hot-swap in place; restarting cleanly", t.label, short_hash(restored_hash));
                        let _ = restart_promote_target(c, t);
                        if !restored_hotswap {
                            let _ = std::fs::remove_file(map_dir.join("arkfix-loaded.json"));
                        }
                    }
                }
            }
            let (tag, note) = if block {
                ("rolled_back_and_blocked", "rolled back & blocked")
            } else {
                ("rolled_back", "rolled back, not blocked (retry once the map is healthy)")
            };
            for ch in &needed {
                t.record(c, &o.by, &ch.kind, &ch.what, &ch.hash, tag, &why);
            }
            return Err(format!(
                "PROMOTE HALTED on {} ({}): {why} — {note}: {}. Maps with players untouched.",
                t.label,
                if is_canary { "CANARY" } else { "map" },
                needed.iter().map(|ch| short_hash(&ch.hash)).collect::<Vec<_>>().join(" + ")
            ));
        }

        let res_tag = if is_canary { "canary_ok" } else if has_players { "saved_and_applied" } else { "applied" };
        for ch in &needed {
            t.record(c, &o.by, &ch.kind, &ch.what, &ch.hash, res_tag, &save_note);
        }
        println!("[promote] {}: {res_tag} ({save_note})", t.label);
        Ok(None)
    };

    // 4. Canaries one by one; a failure stops everything before any populated map.
    let mut applied = 0usize;
    for label in &plan.canaries {
        if let Some(s) = apply_target(label, true)? {
            return Err(format!("PROMOTE HALTED: canary {s} got players before its change (--empty-only); nothing else was touched"));
        }
        applied += 1;
    }
    let t_canary = t_start.elapsed().as_millis() as u64;

    // 5. Every other map at once: in-place swaps all together, handovers (a second server
    //    booting beside each) at most HANDOVER_CONCURRENCY at a time.
    let results: Vec<Result<Option<String>, String>> = std::thread::scope(|s| {
        let apply_target = &apply_target;
        let in_place: Vec<_> = plan.in_place.iter().map(|l| s.spawn(move || apply_target(l, false))).collect();
        let handovers = run_bounded(&plan.handover, HANDOVER_CONCURRENCY, |l| apply_target(l, false));
        in_place.into_iter().map(|h| h.join().unwrap()).chain(handovers).collect()
    });
    let mut skipped: Vec<String> = Vec::new();
    let mut first_err: Option<String> = None;
    for r in results {
        match r {
            Ok(Some(label)) => skipped.push(label),
            Ok(None) => applied += 1,
            Err(e) => {
                first_err.get_or_insert(e);
            }
        }
    }
    let total = t_start.elapsed().as_millis() as u64;
    println!("[promote] timing: plan={t_plan}ms canary={}ms rollout={}ms total={total}ms", t_canary - t_plan, total - t_canary);
    if let Some(e) = first_err {
        return Err(e);
    }
    if !skipped.is_empty() {
        println!("[promote] complete on {applied} map(s); waiting for players to leave: {}", skipped.join(", "));
        return Ok(());
    }
    // A cluster-wide library promote also becomes the default for maps started later.
    if o.testmap.is_none() && o.maps_spec.as_deref().is_none_or(|m| m == "all") {
        for ch in changes.iter().filter(|ch| ch.is_library()) {
            let _ = atomic_copy(Path::new(&ch.artifact), &c.ark_dir.join("bin").join(format!("lib{}.so", ch.kind)));
        }
    }
    println!(
        "[promote] complete: {} applied on {applied} map(s), {} already current",
        changes.iter().map(|ch| format!("{} {}", ch.kind, short_hash(&ch.hash))).collect::<Vec<_>>().join(" + "),
        plan.current.len()
    );
    Ok(())
}

fn print_plan(p: &RolloutPlan) {
    let list = |v: &[String]| if v.is_empty() { "-".to_string() } else { v.join(", ") };
    println!(
        "[promote] plan: canary [{}] -> in place at once [{}], handover {HANDOVER_CONCURRENCY} at a time [{}]; already current [{}]",
        list(&p.canaries),
        list(&p.in_place),
        list(&p.handover),
        list(&p.current)
    );
}

// ---------------------------------------------------------------------------
// Rollout planning (pure & unit-tested)
// ---------------------------------------------------------------------------

/// Handovers boot a second server beside each map being switched; two at a time keeps the
/// 47 GiB box out of swap with six maps up.
pub const HANDOVER_CONCURRENCY: usize = 2;
/// RCON health check after a live change: 3 tries of up to 5 s each, 500 ms apart.
pub const RCON_CHECK_ATTEMPTS: usize = 3;
pub const RCON_CHECK_GAP: Duration = Duration::from_millis(500);

/// How a target takes its changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyMode {
    /// Hot-reload / hot-swap inside the running process (~100 ms, no restart).
    InPlace,
    /// A new server process on the new files: the running arkfix, or the new one, can't hot-swap.
    Handover,
}

/// What `ark promote` found on one target.
#[derive(Debug, Clone)]
pub struct TargetState {
    pub label: String,
    pub players: usize,
    /// Kinds of change this target doesn't already run.
    pub needed: Vec<String>,
    pub mode: ApplyMode,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RolloutPlan {
    /// Empty maps proven one by one first; together they cover every changing kind.
    pub canaries: Vec<String>,
    /// After the canaries, all at once.
    pub in_place: Vec<String>,
    /// After the canaries, `HANDOVER_CONCURRENCY` at a time.
    pub handover: Vec<String>,
    /// Already running everything; untouched.
    pub current: Vec<String>,
}

/// A library build is current on a map when the map's file is that build and the running
/// process confirmed loading it (`ok: true` in its receipt, same pid).
pub fn library_is_current(staged_hash: &str, on_disk_hash: Option<&str>, receipt: Option<&Value>, pid: Option<u32>) -> bool {
    on_disk_hash == Some(staged_hash) && hotswap_receipt_matches(receipt, staged_hash, pid)
}

/// A handover only when arkfix changes and either side can't hot-swap: the running host
/// (pre-hotswap build) or the new file (no `arkfix_activate_v1`, which the host refuses).
pub fn plan_apply_mode(needed: &[&str], host_hotswap: bool, new_arkfix_hotswap: bool) -> ApplyMode {
    if needed.contains(&"arkfix") && !(host_hotswap && new_arkfix_hotswap) { ApplyMode::Handover } else { ApplyMode::InPlace }
}

/// Orders a rollout: targets already current are left alone; empty maps go first and the
/// fewest of them that cover every changing kind are canaries; the rest split into in-place
/// and handover waves. With `require_canary`, a populated map never gets a kind no canary
/// proved first.
pub fn plan_rollout(targets: &[TargetState], explicit_canary: Option<&str>, require_canary: bool) -> Result<RolloutPlan, String> {
    let mut plan = RolloutPlan::default();
    let mut active: Vec<&TargetState> = Vec::new();
    for t in targets {
        if t.needed.is_empty() {
            plan.current.push(t.label.clone());
        } else {
            active.push(t);
        }
    }
    if active.is_empty() {
        return Ok(plan);
    }
    let counts: Vec<(String, usize)> = active.iter().map(|t| (t.label.clone(), t.players)).collect();
    let (empty, populated) = if require_canary {
        plan_canary_order(&counts, explicit_canary)?
    } else {
        let (e, p): (Vec<_>, Vec<_>) = counts.into_iter().partition(|(_, n)| *n == 0);
        (e.into_iter().map(|(m, _)| m).collect(), p.into_iter().map(|(m, _)| m).collect())
    };
    let by_label = |l: &str| active.iter().find(|t| t.label == l).copied();
    let mut uncovered: Vec<&str> = Vec::new();
    for t in &active {
        for k in &t.needed {
            if !uncovered.contains(&k.as_str()) {
                uncovered.push(k);
            }
        }
    }
    let mut rest: Vec<String> = Vec::new();
    for label in &empty {
        let Some(t) = by_label(label) else { continue };
        if t.needed.iter().any(|k| uncovered.contains(&k.as_str())) {
            uncovered.retain(|k| !t.needed.iter().any(|n| n == k));
            plan.canaries.push(label.clone());
        } else {
            rest.push(label.clone());
        }
    }
    if require_canary {
        if let Some(t) = populated.iter().filter_map(|l| by_label(l)).find(|t| t.needed.iter().any(|k| uncovered.contains(&k.as_str()))) {
            return Err(format!(
                "REFUSED: no empty map to canary {} on before {} (players online). Start an empty map or wait for one to empty.",
                uncovered.join(" + "),
                t.label
            ));
        }
    }
    rest.extend(populated);
    for label in rest {
        match by_label(&label).map(|t| t.mode) {
            Some(ApplyMode::Handover) => plan.handover.push(label),
            _ => plan.in_place.push(label),
        }
    }
    Ok(plan)
}

/// Runs `f` over `items` on at most `limit` threads at once; results keep the items' order.
pub fn run_bounded<T: Sync, R: Send>(items: &[T], limit: usize, f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let out: std::sync::Mutex<Vec<Option<R>>> = std::sync::Mutex::new((0..items.len()).map(|_| None).collect());
    std::thread::scope(|s| {
        for _ in 0..limit.max(1).min(items.len()) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(item) = items.get(i) else { break };
                    let r = f(item);
                    out.lock().unwrap()[i] = Some(r);
                }
            });
        }
    });
    out.into_inner().unwrap().into_iter().map(|r| r.expect("every item ran")).collect()
}

/// Tries an RCON check up to `attempts` times, `gap` apart, so one slow answer (a page-in,
/// an autosave) is not read as a dead server.
pub fn retry_rcon<T>(attempts: usize, gap: Duration, mut sleep: impl FnMut(Duration), mut f: impl FnMut(usize) -> Result<T, String>) -> Result<T, String> {
    let attempts = attempts.max(1);
    let mut last = String::new();
    for i in 0..attempts {
        match f(i) {
            Ok(v) => return Ok(v),
            Err(e) => last = e,
        }
        if i + 1 < attempts {
            sleep(gap);
        }
    }
    Err(format!("{attempts} attempt(s) failed, last: {last}"))
}

// ---------------------------------------------------------------------------
// CLI: ark rollback web | <map>
// ---------------------------------------------------------------------------

pub fn cmd_rollback(c: &Config, args: &[&str]) -> Result<(), String> {
    let by = default_actor();
    match args {
        ["web"] => rollback_web(c, &by),
        [map_arg] => rollback_map(c, map_arg, &by),
        _ => Err("usage:\n  ark rollback web      roll back the website binary to the previous release\n  ark rollback <map>    restore a map to its last known-good library/mod set".into()),
    }
}

pub fn rollback_web(c: &Config, by: &str) -> Result<(), String> {
    let rel_dir = c.releases_dir();
    let prev = rel_dir.join("ark.prev");
    if !prev.exists() {
        return Err(format!("no previous website build found at {}", prev.display()));
    }
    let bin = c.ark_dir.join("bin/ark");
    let prev_hash = hash_file(&prev).unwrap_or_default();
    let failed_backup = rel_dir.join("ark.rolled-back");
    if bin.exists() {
        let _ = atomic_copy(&bin, &failed_backup);
    }
    atomic_copy(&prev, &bin)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755));
    }
    let st = Command::new("systemctl").args(["restart", "ark-panel"]).stdin(Stdio::null()).status().map_err(|e| e.to_string())?;
    if !st.success() {
        return Err("systemctl restart ark-panel failed after rollback".into());
    }
    // Wait up to 8s for ark-panel health endpoint.
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut healthy = false;
    while Instant::now() < deadline {
        if Command::new("curl")
            .args(["-sf", "--max-time", "2", &format!("http://{}/api/auth/info", c.listen)])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
        {
            healthy = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    if !healthy {
        return Err("ark-panel did not answer /api/auth/info after rollback".into());
    }
    // Swap prev.json -> current.json if present.
    if rel_dir.join("prev.json").exists() {
        let _ = atomic_copy(&rel_dir.join("prev.json"), &rel_dir.join("current.json"));
    }
    record_live_change(c, by, "web", "web_rollback", "rollback website to previous build", &prev_hash, "rolled_back", "ark-panel healthy");
    println!("website rolled back to {} ({}) and ark-panel is healthy", prev.display(), short_hash(&prev_hash));
    Ok(())
}

/// `watch_canary` triggers RCON `SaveWorld` actively right after attaching log/journal streams;
/// 90 s is plenty for a forked or stock save without waiting 15 min on a passive timer.
const CANARY_AUTOSAVE_LIMIT_SECS: u64 = 90;

/// Hands a promote target over to a new server process on the files now on disk; on
/// failure brings it back on known-good and stops the promote.
fn hand_over_or_restore(c: &Config, t: &PromoteTarget) -> Result<(), String> {
    let ark = c.ark_dir.join("bin/ark");
    let run = |args: &[&str]| Command::new(&ark).args(args).stdin(Stdio::null()).status().is_ok_and(|s| s.success());
    if run(&["restart", &t.key]) && run(&["wait", &t.key, "ready"]) {
        return Ok(());
    }
    let _ = restore_known_good(&t.gate_dir, &t.map_dir, &t.key);
    clear_pending_change(&t.map_dir);
    let _ = run(&["restart", &t.key]);
    Err(format!("PROMOTE HALTED on {}: the server did not come back on the new files; restored known-good", t.label))
}

pub struct RolledBack {
    pub manifest: KnownGoodManifest,
    /// The running server runs another arkfix than the restored one.
    pub needs_restart: bool,
}

/// The file side of a rollback, which nothing may block: cancels a handover in progress (it
/// would bring up a server on the libraries being rolled back), blocks the pending change,
/// restores known-good, and leaves `last-rollback.json`, which stops a running promote.
/// `running_maps` is the server's /proc/<pid>/maps, to tell whether it runs the arkfix on disk.
pub fn rollback_files(gate_dir: &Path, map_dir: &Path, map: &str, why: &str, running_maps: Option<&str>) -> Result<RolledBack, String> {
    let hdir = map_dir.join("handover");
    if hdir.join("standby.pid").exists() || hdir.join("request").exists() {
        let _ = std::fs::remove_file(hdir.join("request"));
        atomic_write(&hdir.join("abort"), "abort\n")?;
    }
    let arkfix = map_dir.join("libarkfix.so");
    let disk_before = hash_file(&arkfix).unwrap_or_default();
    let running_replaced = running_maps.is_some_and(|m| m.lines().any(|l| l.contains(&*arkfix.to_string_lossy()) && l.ends_with("(deleted)")));
    let pending = read_pending_change(map_dir);
    let blocked = pending.as_ref().map(|pc| block_pending_change(gate_dir, pc, map, why, now_unix().saturating_sub(pc.ts))).unwrap_or_default();
    let manifest = restore_known_good(gate_dir, map_dir, map)?;
    clear_pending_change(map_dir);
    let _ = std::fs::remove_file(map_dir.join("crash-breaker.json"));
    let note = json!({
        "ts_unix": now_unix(),
        "map": map,
        "reason": why,
        "blocked_hash": pending.as_ref().map(|p| p.hash.clone()).unwrap_or_default(),
        "blocked_hashes": blocked,
        "restored_livemods_hash": manifest.livemods_hash,
        "restored_arkfix_hash": manifest.arkfix_hash,
    });
    atomic_write(&map_dir.join("last-rollback.json"), &format!("{note:#}\n"))?;
    let needs_restart = running_replaced || (!manifest.arkfix_hash.is_empty() && disk_before != manifest.arkfix_hash);
    Ok(RolledBack { manifest, needs_restart })
}

/// A rollback on any target map since the promote began, which stops the rollout.
fn rolled_back_since(map_dir: &Path, since: u64) -> Option<String> {
    let raw = std::fs::read_to_string(map_dir.join("last-rollback.json")).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    (v["ts_unix"].as_u64()? >= since).then(|| v["reason"].as_str().unwrap_or("rolled back").to_string())
}

/// Restarts a promote target onto the libraries now on disk (handover first for cluster maps,
/// with cold `systemctl restart` fallback so rollback always loads the restored binary).
fn restart_promote_target(c: &Config, t: &PromoteTarget) -> Result<(), String> {
    if let Some(ref tm) = t.tm {
        let st = Command::new("systemctl")
            .args(["--user", "restart", &tm.unit])
            .stdin(Stdio::null())
            .status()
            .map_err(|e| e.to_string())?;
        if !st.success() {
            return Err(format!("systemctl --user restart {} failed", tm.unit));
        }
        return Ok(());
    }
    let ark = c.ark_dir.join("bin/ark");
    if Command::new(&ark).args(["restart", &t.key]).stdin(Stdio::null()).status().is_ok_and(|s| s.success()) {
        return Ok(());
    }
    let st = Command::new("systemctl")
        .args(["restart", &c.unit(&t.key)])
        .stdin(Stdio::null())
        .status()
        .map_err(|e| e.to_string())?;
    if !st.success() {
        return Err(format!("systemctl restart {} failed", c.unit(&t.key)));
    }
    Ok(())
}

/// Returns true when a `libarkfix.so` binary exports the hot-swap entry points
/// (`arkfix_activate_v1` and `arkfix_deactivate_v1`) required for in-process reload.
/// Pre-hotswap snapshots lack these symbols and must be loaded via a server restart.
pub fn bytes_have_hotswap_symbols(bytes: &[u8]) -> bool {
    let has = |needle: &[u8]| bytes.windows(needle.len()).any(|w| w == needle);
    has(b"\0arkfix_activate_v1\0") && has(b"\0arkfix_deactivate_v1\0")
}

pub fn arkfix_so_supports_hotswap(path: &Path) -> bool {
    std::fs::read(path).is_ok_and(|b| bytes_have_hotswap_symbols(&b))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RollbackAction {
    /// Running server already has the restored `libarkfix.so` active.
    NoRestartNeeded,
    /// Running host and restored `.so` both support hot-swap: verify receipt + ping, falling
    /// back to a clean restart if hot-swap fails or times out.
    TryHotSwapThenRestart,
    /// Server is stopped, pre-hotswap, or the restored `.so` cannot hot-swap (e.g. rolling
    /// back from a hot-swap host to a pre-hotswap snapshot): restart cleanly so it loads.
    Restart,
}

/// Decides how rollback activates the restored `libarkfix.so`.
pub fn plan_arkfix_rollback(
    server_running: bool,
    arkfix_needs_reload: bool,
    host_supports_hotswap: bool,
    restored_supports_hotswap: bool,
) -> RollbackAction {
    if !server_running {
        return RollbackAction::Restart;
    }
    if !arkfix_needs_reload {
        return RollbackAction::NoRestartNeeded;
    }
    if host_supports_hotswap && restored_supports_hotswap {
        RollbackAction::TryHotSwapThenRestart
    } else {
        RollbackAction::Restart
    }
}

/// True only when a receipt JSON confirms `pid` cleanly loaded `expected_hash` (`ok == true`).
pub fn hotswap_receipt_matches(receipt: Option<&Value>, expected_hash: &str, pid: Option<u32>) -> bool {
    let Some(v) = receipt else { return false };
    if expected_hash.is_empty() {
        return false;
    }
    let same_pid = pid.is_none_or(|p| v["pid"].as_u64() == Some(p as u64));
    same_pid && v["ok"].as_bool() == Some(true) && v["sha256"].as_str() == Some(expected_hash)
}

/// True when `arkfix-loaded.json` for `pid` shows the server is NOT cleanly running
/// `expected_hash` (e.g. a previous failed hot-swap left `ok: false`, or a different hash).
pub fn hotswap_receipt_needs_reload(receipt: Option<&Value>, expected_hash: &str, pid: Option<u32>) -> bool {
    if expected_hash.is_empty() {
        return false;
    }
    receipt.is_some_and(|v| {
        pid.is_none_or(|p| v["pid"].as_u64() == Some(p as u64))
            && (v["ok"].as_bool() != Some(true) || v["sha256"].as_str() != Some(expected_hash))
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReceiptCheck {
    Pending,
    Loaded { generation: u64 },
    Failed(String),
}

/// Evaluates `arkfix-loaded.json` / `livemods-loaded.json` against an expected hot-swap hash.
/// Fails immediately when the host writes `ok: false` for `expected_hash` (even when `gen`
/// does not increment on failure).
pub fn check_hotswap_receipt(
    receipt: &Value,
    prev_receipt: Option<&Value>,
    expected_hash: &str,
    pid: Option<u32>,
) -> ReceiptCheck {
    let same_pid = pid.is_none_or(|p| receipt["pid"].as_u64() == Some(p as u64));
    if !same_pid || receipt["sha256"].as_str() != Some(expected_hash) {
        return ReceiptCheck::Pending;
    }
    if receipt["ok"].as_bool() == Some(false) {
        if prev_receipt == Some(receipt) {
            return ReceiptCheck::Pending;
        }
        let why = receipt["error"].as_str().unwrap_or("hot-swap failed");
        return ReceiptCheck::Failed(why.to_string());
    }
    let prev_gen = prev_receipt.and_then(|v| v["gen"].as_u64()).unwrap_or(0);
    let already_loaded = hotswap_receipt_matches(prev_receipt, expected_hash, pid);
    let generation = receipt["gen"].as_u64().unwrap_or(0);
    // A rewritten receipt for the running generation (same gen, new `ticks`/`at`) also counts:
    // arkfix refreshes it when promote copies the build it already runs, e.g. after a failed
    // rollback left `ok: false` for that same hash (TheIsland, 2026-12-07).
    let rewritten = prev_receipt != Some(receipt);
    if receipt["ok"].as_bool() == Some(true) && (generation > prev_gen || already_loaded || rewritten) {
        return ReceiptCheck::Loaded { generation };
    }
    ReceiptCheck::Pending
}

/// Returns true when the running server process in `map_dir` runs hot-swappable `libarkfix.so`.
fn target_supports_hotswap(map_dir: &Path, pid: Option<u32>) -> bool {
    let Some(v) = read_json_file(&map_dir.join("arkfix-loaded.json")) else { return false };
    v["hot_swap"].as_bool() == Some(true) && pid.is_none_or(|p| v["pid"].as_u64() == Some(p as u64))
}

/// Waits for `arkfix-loaded.json` or `livemods-loaded.json` to confirm an in-process hot-swap
/// to `hash` in the same PID; returns `(gen, elapsed_ms)`.
fn wait_hotswap_receipt(
    map_dir: &Path,
    receipt_file: &str,
    hash: &str,
    pid: Option<u32>,
    prev_receipt: Option<&Value>,
    timeout: Duration,
) -> Result<(u64, u64), String> {
    let t0 = Instant::now();
    let path = map_dir.join(receipt_file);
    let deadline = t0 + timeout;
    while Instant::now() < deadline {
        if let Some(v) = read_json_file(&path) {
            match check_hotswap_receipt(&v, prev_receipt, hash, pid) {
                ReceiptCheck::Loaded { generation } => return Ok((generation, t0.elapsed().as_millis() as u64)),
                ReceiptCheck::Failed(why) => {
                    return Err(format!("{receipt_file} reported failure for {}: {why}", short_hash(hash)));
                }
                ReceiptCheck::Pending => {}
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Err(format!("timed out after {} s waiting for {receipt_file} to confirm {}", timeout.as_secs(), short_hash(hash)))
}

pub fn rollback_map(c: &Config, map_arg: &str, by: &str) -> Result<(), String> {
    let map = resolve_cluster_map(c, map_arg)?;
    let map_dir = c.map_dir(&map);
    let gdir = c.gate_dir();

    // A map that needs a rollback is often crashing, mid-boot or mid-handover, when RCON
    // doesn't answer; that must not stop the rollback itself.
    if unit_active_sync(&c.unit(&map)) {
        match save_world_and_wait_sync(c, &map) {
            Ok(SaveOutcome::Saved { players, ms, .. }) => println!("saved {map} ({players} player(s) online) in {ms} ms before rollback"),
            Ok(SaveOutcome::Empty) => {}
            Err(e) => println!("no save before rollback ({e}); rolling back anyway"),
        }
    }
    let pid_before = map_pid_sync(c, &map);
    let active_before = unit_active_sync(&c.unit(&map));
    let host_hotswap = active_before && target_supports_hotswap(&map_dir, pid_before);
    let arkfix_before = read_json_file(&map_dir.join("arkfix-loaded.json"));
    let running_maps = pid_before.and_then(|p| std::fs::read_to_string(format!("/proc/{p}/maps")).ok());
    let rb = rollback_files(&gdir, &map_dir, &map, "manual rollback", running_maps.as_deref())?;
    let manifest = rb.manifest;

    let arkfix_needs_reload = rb.needs_restart
        || hotswap_receipt_needs_reload(arkfix_before.as_ref(), &manifest.arkfix_hash, pid_before);
    let restored_hotswap = !manifest.arkfix_hash.is_empty() && arkfix_so_supports_hotswap(&map_dir.join("libarkfix.so"));

    // Fast path: when both the running host and the restored `libarkfix.so` support in-process
    // hot-swap, verify `arkfix-loaded.json` + ping (~80 ms, zero restart). If the restored `.so`
    // is a pre-hotswap build (or hot-swap fails), fall back to a clean server restart so the
    // rollback binary is guaranteed to load.
    let mut hotswapped_back = false;
    match plan_arkfix_rollback(active_before, arkfix_needs_reload, host_hotswap, restored_hotswap) {
        RollbackAction::NoRestartNeeded => {
            hotswapped_back = true;
        }
        RollbackAction::TryHotSwapThenRestart => {
            if let Ok((new_gen, ms)) = wait_hotswap_receipt(&map_dir, "arkfix-loaded.json", &manifest.arkfix_hash, pid_before, arkfix_before.as_ref(), Duration::from_secs(5)) {
                let confirmed = ping_arkfix(&map_dir, Duration::from_secs(3))
                    .is_some_and(|p| p["arkfix_sha256"].as_str() == Some(manifest.arkfix_hash.as_str()));
                if confirmed {
                    println!("hot-swapped {map} back to known-good arkfix (gen {new_gen}) in {ms} ms (no restart)");
                    hotswapped_back = true;
                }
            }
        }
        RollbackAction::Restart => {
            if active_before && arkfix_needs_reload && host_hotswap && !restored_hotswap {
                println!(
                    "{map}: restored libarkfix.so ({}) is a pre-hotswap build; restarting cleanly so it loads",
                    short_hash(&manifest.arkfix_hash)
                );
            }
        }
    }
    // Cold restart when stopped, pre-hotswap, restored `.so` lacks hot-swap, or hot-swap failed.
    if !hotswapped_back || !unit_active_sync(&c.unit(&map)) {
        println!("restarting {map} on the restored libraries");
        let st = Command::new("systemctl").args(["restart", &c.unit(&map)]).stdin(Stdio::null()).status().map_err(|e| e.to_string())?;
        if !st.success() {
            return Err(format!("restored {map}'s files, but systemctl restart {} failed", c.unit(&map)));
        }
        if !restored_hotswap {
            let _ = std::fs::remove_file(map_dir.join("arkfix-loaded.json"));
        }
    }
    record_live_change(
        c,
        by,
        &map,
        "rollback",
        &format!("restore known-good (livemods={}, mods=[{}])", short_hash(&manifest.livemods_hash), manifest.mods.join(",")),
        &manifest.livemods_hash,
        "rolled_back",
        "manual rollback",
    );
    println!(
        "restored {map} to known-good (livemods {}, mods [{}])",
        short_hash(&manifest.livemods_hash),
        manifest.mods.join(",")
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// CLI: ark gate status|log|unblock|reset-breaker
// ---------------------------------------------------------------------------

pub fn cmd_gate(c: &Config, args: &[&str]) -> Result<(), String> {
    let gdir = c.gate_dir();
    match args {
        [] | ["status"] => {
            let v = gate_status_json(c);
            let passes = v["passes"].as_array().map(|a| a.len()).unwrap_or(0);
            let blocked = v["blocked"].as_array().cloned().unwrap_or_default();
            println!("Safety gate: {}", gdir.display());
            println!("  Staging passes: {passes}");
            println!("  Blocked hashes: {}", blocked.len());
            for b in &blocked {
                println!(
                    "    BLOCKED {} ({}, {}): {}",
                    short_hash(b["hash"].as_str().unwrap_or("")),
                    b["kind"].as_str().unwrap_or(""),
                    b["map"].as_str().unwrap_or(""),
                    b["reason"].as_str().unwrap_or("")
                );
            }
            if let Some(wr) = v["web_release"].as_object() {
                let cur = wr.get("current").and_then(|x| x["sha"].as_str()).unwrap_or("unknown");
                let prev = wr.get("prev_available").and_then(|x| x.as_bool()).unwrap_or(false);
                println!("  Website build:  current={cur}  rollback_ready={prev}");
            }
            if let Some(changes) = v["live_changes"].as_array() {
                println!("\nRecent live changes ({}):", changes.len().min(12));
                for ch in changes.iter().take(12) {
                    println!(
                        "  {}  {:<12} {:<14} {:<12} {:<20} {}",
                        ch["ts"].as_str().unwrap_or(""),
                        ch["who"].as_str().unwrap_or(""),
                        ch["map"].as_str().unwrap_or(""),
                        short_hash(ch["hash"].as_str().unwrap_or("")),
                        ch["result"].as_str().unwrap_or(""),
                        ch["what"].as_str().unwrap_or("")
                    );
                }
            }
            Ok(())
        }
        ["log", rest @ ..] => {
            let n = rest.first().and_then(|s| s.parse::<usize>().ok()).unwrap_or(30);
            for ch in read_live_changes(&gdir, n) {
                println!(
                    "{}  {:<12} {:<14} {:<12} {:<22} {} ({})",
                    ch.ts,
                    ch.who,
                    ch.map,
                    short_hash(&ch.hash),
                    ch.result,
                    ch.what,
                    ch.detail
                );
            }
            Ok(())
        }
        ["unblock", hash] => {
            let removed = unblock_artifact(&gdir, hash)?;
            if removed {
                record_live_change(c, &default_actor(), "cluster", "unblock", "unblocked artifact hash", hash, "unblocked", "manual owner unblock");
                println!("unblocked {}", short_hash(hash));
            } else {
                println!("hash {} was not blocked", short_hash(hash));
            }
            Ok(())
        }
        ["reset-breaker", map_arg] => {
            let map = resolve_cluster_map(c, map_arg)?;
            let p = c.map_dir(&map).join("crash-breaker.json");
            let _ = std::fs::remove_file(&p);
            record_live_change(c, &default_actor(), &map, "reset_breaker", "cleared crash-loop circuit breaker", "", "cleared", "ready to start");
            println!("cleared crash-loop breaker for {map}");
            Ok(())
        }
        _ => Err("usage: ark gate [status | log [N] | unblock <sha256> | reset-breaker <map>]".into()),
    }
}

pub fn gate_status_json(c: &Config) -> Value {
    let gdir = c.gate_dir();
    let mut passes: Vec<PassRecord> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(passes_dir(&gdir)) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) == Some("pass") {
                if let Ok(raw) = std::fs::read_to_string(&p) {
                    let kv = parse_kv(&raw);
                    passes.push(PassRecord {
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
                    });
                }
            }
        }
    }
    passes.sort_by(|a, b| b.passed_at.cmp(&a.passed_at));

    let mut blocked: Vec<BlockRecord> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(blocked_dir(&gdir)) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) == Some("block") {
                if let Ok(raw) = std::fs::read_to_string(&p) {
                    let kv = parse_kv(&raw);
                    blocked.push(BlockRecord {
                        kind: kv.get("kind").cloned().unwrap_or_default(),
                        hash: kv.get("hash").cloned().unwrap_or_default(),
                        map: kv.get("map").cloned().unwrap_or_default(),
                        reason: kv.get("reason").cloned().unwrap_or_default(),
                        blocked_at: kv.get("blocked_at").and_then(|v| v.parse().ok()).unwrap_or(0),
                        crash_uptime_s: kv.get("crash_uptime_s").and_then(|v| v.parse().ok()).unwrap_or(0),
                    });
                }
            }
        }
    }
    blocked.sort_by(|a, b| b.blocked_at.cmp(&a.blocked_at));

    let mut map_alerts: Vec<Value> = Vec::new();
    for m in c.cluster_maps() {
        let mdir = c.map_dir(&m.map);
        let refusal = std::fs::read_to_string(mdir.join("gate-refusal.json")).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok());
        let rollback = std::fs::read_to_string(mdir.join("last-rollback.json")).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok());
        let breaker = std::fs::read_to_string(mdir.join("crash-breaker.json")).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok());
        if refusal.is_some() || rollback.is_some() || breaker.is_some() {
            map_alerts.push(json!({
                "map": m.map,
                "title": m.title,
                "refusal": refusal,
                "last_rollback": rollback,
                "crash_breaker": breaker,
            }));
        }
    }

    let rel_dir = c.releases_dir();
    let cur_rel = std::fs::read_to_string(rel_dir.join("current.json")).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok());
    let prev_rel = std::fs::read_to_string(rel_dir.join("prev.json")).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok());

    json!({
        "passes": passes,
        "blocked": blocked,
        "live_changes": read_live_changes(&gdir, 100),
        "alerts": map_alerts,
        "web_release": {
            "current": cur_rel,
            "previous": prev_rel,
            "prev_available": rel_dir.join("ark.prev").exists(),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
        // Refused without pass.
        assert!(check_pass(&g, "livemods", "TheIsland", &h, None).is_err());

        // Incomplete pass (no client connected) is refused.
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
            },
        )
        .unwrap();
        assert!(check_pass(&g, "livemods", "TheIsland", &h, None).is_err());

        // Valid pass succeeds for TheIsland, still refused for Ragnarok.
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
            },
        )
        .unwrap();
        assert!(check_pass(&g, "livemods", "TheIsland", &h, None).is_ok());
        // A library is the same bytes on every map: one pass covers them all, and the
        // other map gets its own pass file (the live arkfix looks for that name).
        assert!(check_pass(&g, "livemods", "Ragnarok", &h, None).is_ok());
        assert!(pass_file(&g, "livemods", "Ragnarok", &h).exists());
        // Mods and spawns stay per map.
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
            },
        )
        .unwrap();
        assert!(check_pass(&g, "spawns", "TheIsland", &h, None).is_ok());
        assert!(check_pass(&g, "spawns", "Ragnarok", &h, None).is_err());

        // Blocking the hash overrides an earlier pass immediately.
        block_artifact(&g, "livemods", &h, "TheIsland", "Signal 11", 12).unwrap();
        let err = check_pass(&g, "livemods", "TheIsland", &h, None).unwrap_err();
        assert!(err.contains("BLOCKED"));
        let _ = std::fs::remove_dir_all(&g);
    }

    #[test]
    fn canary_planner_puts_empty_maps_first_and_blocks_populated_without_canary() {
        let targets = vec![("TheIsland".into(), 2), ("Ragnarok".into(), 0), ("Extinction".into(), 0)];
        let (empty, pop) = plan_canary_order(&targets, None).unwrap();
        assert_eq!(empty, vec!["Ragnarok", "Extinction"]);
        assert_eq!(pop, vec!["TheIsland"]);

        let (empty2, _) = plan_canary_order(&targets, Some("Extinction")).unwrap();
        assert_eq!(empty2, vec!["Extinction", "Ragnarok"]);

        assert!(plan_canary_order(&targets, Some("TheIsland")).is_err());
        assert!(plan_canary_order(&[("TheIsland".into(), 1)], None).is_err());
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

        // Simulate a pending change that mutates map_dir.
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

        // Another snapshot call while pending is active MUST NOT clobber good-v1!
        let snap2 = snapshot_known_good(&g, &mdir, "TheIsland", &[], false).unwrap();
        assert_eq!(snap2.livemods_hash, hash_bytes(b"good-v1"));

        // Restore brings back good-v1 and the original mod list.
        restore_known_good(&g, &mdir, "TheIsland").unwrap();
        assert_eq!(std::fs::read(mdir.join("liblivemods.so")).unwrap(), b"good-v1");
        assert_eq!(std::fs::read_to_string(mdir.join("live-mods.txt")).unwrap(), "1404697612\n");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_crash_after_a_combined_promote_blocks_every_library_it_put_down() {
        // Track A, 2026-12-07: `promote all` put arkfix and livemods down together, and a crash
        // blocked only the arkfix hash although both were rolled back.
        let root = tmp_dir("combined");
        let g = root.join("gate");
        let mdir = root.join("maps/Ragnarok");
        std::fs::create_dir_all(&mdir).unwrap();
        std::fs::write(mdir.join("libarkfix.so"), b"arkfix-good").unwrap();
        std::fs::write(mdir.join("liblivemods.so"), b"livemods-good").unwrap();
        snapshot_known_good(&g, &mdir, "Ragnarok", &[], true).unwrap();
        let (af, lm) = (hash_bytes(b"arkfix-new"), hash_bytes(b"livemods-new"));
        let pc = PendingChange {
            ts: now_unix(),
            kind: "arkfix".into(),
            what: "promote livemods + promote arkfix".into(),
            hash: af.clone(),
            mod_id: None,
            by: "test".into(),
            prev_good_dir: String::new(),
            hot_swapped: false,
            also: vec![ChangePart { kind: "livemods".into(), hash: lm.clone(), mod_id: None }],
        };
        write_pending_change(&mdir, &pc).unwrap();
        let back = read_pending_change(&mdir).unwrap();
        assert_eq!(back.parts().iter().map(|p| p.hash.as_str()).collect::<Vec<_>>(), [af.as_str(), lm.as_str()]);

        // The supervisor's crash path.
        let blocked = block_pending_change(&g, &back, "Ragnarok", "SIGSEGV", 5);
        assert_eq!(blocked, [af.clone(), lm.clone()]);
        assert_eq!(check_blocked(&g, &lm).unwrap().kind, "livemods");
        assert!(check_blocked(&g, &af).is_some());

        // A manual rollback blocks every part too, and says so.
        unblock_artifact(&g, &af).unwrap();
        unblock_artifact(&g, &lm).unwrap();
        rollback_files(&g, &mdir, "Ragnarok", "manual rollback", None).unwrap();
        assert!(check_blocked(&g, &af).is_some() && check_blocked(&g, &lm).is_some());
        let note: Value = serde_json::from_str(&std::fs::read_to_string(mdir.join("last-rollback.json")).unwrap()).unwrap();
        assert_eq!(note["blocked_hashes"].as_array().unwrap().len(), 2);

        // A pending change written before `also` existed still reads, as one part.
        let old = r#"{"ts":1,"kind":"mod","what":"m","hash":"h","mod_id":"42","by":"x","prev_good_dir":"","hot_swapped":false}"#;
        let pc_old: PendingChange = serde_json::from_str(old).unwrap();
        assert_eq!(pc_old.parts(), [ChangePart { kind: "mod".into(), hash: "h".into(), mod_id: Some("42".into()) }]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rollback_during_a_handover_succeeds_and_stops_the_rollout() {
        // Wave 1, 2026-12-07: `ark rollback` failed with EAGAIN while a handover ran.
        let root = tmp_dir("rbhandover");
        let g = root.join("gate");
        let mdir = root.join("maps/Extinction");
        std::fs::create_dir_all(mdir.join("handover")).unwrap();
        std::fs::write(mdir.join("libarkfix.so"), b"arkfix-good").unwrap();
        std::fs::write(mdir.join("liblivemods.so"), b"livemods-good").unwrap();
        snapshot_known_good(&g, &mdir, "Extinction", &[], true).unwrap();
        let started = now_unix();
        assert_eq!(rolled_back_since(&mdir, started), None);

        // A promote put new libraries down and a standby is booting on them.
        write_pending_change(
            &mdir,
            &PendingChange {
                ts: started,
                kind: "arkfix".into(),
                what: "promote arkfix".into(),
                hash: hash_bytes(b"arkfix-bad"),
                mod_id: None,
                by: "test".into(),
                prev_good_dir: String::new(),
                hot_swapped: false,
                also: vec![],
            },
        )
        .unwrap();
        std::fs::write(mdir.join("libarkfix.so"), b"arkfix-bad").unwrap();
        std::fs::write(mdir.join("liblivemods.so"), b"livemods-bad").unwrap();
        std::fs::write(mdir.join("handover/standby.pid"), "4242\n").unwrap();
        std::fs::write(mdir.join("handover/ready"), "").unwrap();
        // The running server maps the arkfix that was on disk when it started.
        let maps = format!("7f00-7f01 r-xp 0 08:01 1 {} (deleted)\n", mdir.join("libarkfix.so").display());

        let rb = rollback_files(&g, &mdir, "Extinction", "manual rollback", Some(&maps)).unwrap();
        assert!(mdir.join("handover/abort").exists(), "the standby on the bad files is cancelled");
        assert_eq!(std::fs::read(mdir.join("libarkfix.so")).unwrap(), b"arkfix-good");
        assert_eq!(std::fs::read(mdir.join("liblivemods.so")).unwrap(), b"livemods-good");
        assert!(read_pending_change(&mdir).is_none());
        assert!(check_blocked(&g, &hash_bytes(b"arkfix-bad")).is_some());
        assert!(rb.needs_restart, "the running server still runs the bad arkfix");
        assert!(rolled_back_since(&mdir, started).is_some(), "a running promote sees the rollback and stops");

        // Rolling back a map already on known-good, running it, needs no restart.
        let clean = format!("7f00-7f01 r-xp 0 08:01 1 {}\n", mdir.join("libarkfix.so").display());
        let rb2 = rollback_files(&g, &mdir, "Extinction", "manual rollback", Some(&clean)).unwrap();
        assert!(!rb2.needs_restart);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_unrun_arkfix_never_becomes_known_good_by_age() {
        // Wave 1, 2026-12-07: arkfix promoted at 14:36, first run by a restart at 14:45,
        // crashed at 14:47. Counting from the promote, it "survived" at 14:46 and the
        // crashing build became known-good.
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

        // The process running before the promote never loaded it: no clock runs at all.
        assert_eq!(change_running_since(&pc, promoted - 100), None);
        // A restart starts the clock, so a crash 2 minutes after it is still the change's.
        let restarted = now_unix() - 120;
        assert_eq!(change_running_since(&pc, restarted), Some(restarted));
        // Restarts and handovers snapshot without force; old as it is, the change stays out.
        let snap = snapshot_known_good(&g, &mdir, "Extinction", &[], false).unwrap();
        assert_eq!(snap.arkfix_hash, hash_bytes(b"arkfix-good"));
        // Hot-loaded kinds and hot-swapped arkfix run immediately from when applied.
        let hs = PendingChange { hot_swapped: true, ..pc.clone() };
        assert_eq!(change_running_since(&hs, promoted - 100), Some(promoted));
        let lm = PendingChange { kind: "livemods".into(), ..pc };
        assert_eq!(change_running_since(&lm, promoted - 100), Some(promoted));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn canary_window_is_fast_while_supervisor_crash_window_stays_ten_minutes() {
        assert_eq!(DEFAULT_CANARY_WINDOW_SECS, 3);
        assert_eq!(DEFAULT_CRASH_WINDOW_SECS, 600);
        assert_eq!(CANARY_AUTOSAVE_LIMIT_SECS, 90);
    }

    #[test]
    fn arkfix_rollback_decision_restarts_when_restored_binary_lacks_hotswap() {
        // ELF .dynstr symbol detection: only binaries exporting both entry points can hot-swap.
        let hotswap_so = b"\x7fELF\0arkfix_host_v1\0arkfix_activate_v1\0arkfix_deactivate_v1\0";
        let pre_hotswap_so = b"\x7fELF\0arkfix_enabled\0arkfix_mask\0";
        assert!(bytes_have_hotswap_symbols(hotswap_so));
        assert!(!bytes_have_hotswap_symbols(pre_hotswap_so));
        assert!(!bytes_have_hotswap_symbols(b"\0arkfix_activate_v1\0"));

        // Rolling back a hot-swap host to a pre-hotswap snapshot MUST restart cleanly.
        assert_eq!(plan_arkfix_rollback(true, true, true, false), RollbackAction::Restart);
        // Rolling back between two hot-swap-capable builds tries hot-swap first.
        assert_eq!(plan_arkfix_rollback(true, true, true, true), RollbackAction::TryHotSwapThenRestart);
        // Pre-hotswap host or stopped server always restarts.
        assert_eq!(plan_arkfix_rollback(true, true, false, true), RollbackAction::Restart);
        assert_eq!(plan_arkfix_rollback(false, false, true, true), RollbackAction::Restart);
        // Livemods/mod-only rollback with unchanged arkfix needs no restart.
        assert_eq!(plan_arkfix_rollback(true, false, true, false), RollbackAction::NoRestartNeeded);

        // Receipt evaluation: a failed hot-swap writes `ok: false` without bumping `gen`, and
        // must fail fast rather than waiting out the timeout, AND trigger reload on rollback.
        let prev = json!({"pid": 1234, "sha256": "94240a161a18", "gen": 1, "ok": true, "hot_swap": true});
        let failed = json!({
            "pid": 1234,
            "sha256": "1f219f89",
            "gen": 1,
            "ok": false,
            "hot_swap": true,
            "error": "missing arkfix_activate_v1 / arkfix_deactivate_v1"
        });
        assert!(hotswap_receipt_needs_reload(Some(&failed), "1f219f89", Some(1234)));
        assert!(!hotswap_receipt_matches(Some(&failed), "1f219f89", Some(1234)));
        assert_eq!(
            check_hotswap_receipt(&failed, Some(&prev), "1f219f89", Some(1234)),
            ReceiptCheck::Failed("missing arkfix_activate_v1 / arkfix_deactivate_v1".into())
        );
        // Stale identical failure receipt before a new swap attempt stays Pending.
        assert_eq!(check_hotswap_receipt(&failed, Some(&failed), "1f219f89", Some(1234)), ReceiptCheck::Pending);
        // Clean hot-swap to gen 2 succeeds.
        let ok_gen2 = json!({"pid": 1234, "sha256": "abcdef012345", "gen": 2, "ok": true, "hot_swap": true});
        assert_eq!(check_hotswap_receipt(&ok_gen2, Some(&prev), "abcdef012345", Some(1234)), ReceiptCheck::Loaded { generation: 2 });
        assert!(hotswap_receipt_matches(Some(&ok_gen2), "abcdef012345", Some(1234)));
        assert!(!hotswap_receipt_needs_reload(Some(&ok_gen2), "abcdef012345", Some(1234)));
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

    fn st(label: &str, players: usize, needed: &[&str], mode: ApplyMode) -> TargetState {
        TargetState { label: label.into(), players, needed: needed.iter().map(|s| s.to_string()).collect(), mode }
    }

    #[test]
    fn unchanged_libraries_are_skipped_only_when_the_running_process_confirmed_them() {
        let receipt = json!({"pid": 77, "sha256": "aaa", "gen": 3, "ok": true});
        // Same file on disk and the running pid loaded it: nothing to do on this map.
        assert!(library_is_current("aaa", Some("aaa"), Some(&receipt), Some(77)));
        // New build staged: changes.
        assert!(!library_is_current("bbb", Some("aaa"), Some(&receipt), Some(77)));
        // File already copied but the process never confirmed (failed rollback left ok:false).
        let failed = json!({"pid": 77, "sha256": "aaa", "gen": 3, "ok": false});
        assert!(!library_is_current("aaa", Some("aaa"), Some(&failed), Some(77)));
        // Receipt from an older process: the new one hasn't confirmed anything yet.
        assert!(!library_is_current("aaa", Some("aaa"), Some(&receipt), Some(78)));
        // No receipt (pre-hotswap host) or no file: can't call it current.
        assert!(!library_is_current("aaa", Some("aaa"), None, Some(77)));
        assert!(!library_is_current("aaa", None, Some(&receipt), Some(77)));
    }

    #[test]
    fn only_arkfix_without_hotswap_on_both_sides_needs_a_handover() {
        assert_eq!(plan_apply_mode(&["livemods"], false, false), ApplyMode::InPlace);
        assert_eq!(plan_apply_mode(&["livemods", "arkfix"], true, true), ApplyMode::InPlace);
        assert_eq!(plan_apply_mode(&["arkfix"], false, true), ApplyMode::Handover);
        // A pre-hotswap new build is never dlopened live; it goes in with a handover.
        assert_eq!(plan_apply_mode(&["arkfix"], true, false), ApplyMode::Handover);
        assert_eq!(plan_apply_mode(&[], false, false), ApplyMode::InPlace);
    }

    #[test]
    fn unified_rollout_one_canary_then_everything_else_at_once() {
        let targets = vec![
            st("TheIsland", 0, &["livemods", "arkfix"], ApplyMode::InPlace),
            st("Ragnarok", 3, &["livemods", "arkfix"], ApplyMode::InPlace),
            st("Aberration", 0, &[], ApplyMode::InPlace),
            st("Extinction", 1, &["livemods"], ApplyMode::InPlace),
            st("Genesis", 0, &["arkfix"], ApplyMode::Handover),
            st("Gen2", 2, &["arkfix", "livemods"], ApplyMode::Handover),
        ];
        let p = plan_rollout(&targets, None, true).unwrap();
        // One empty map proves both libraries; the map already current is untouched.
        assert_eq!(p.canaries, vec!["TheIsland"]);
        assert_eq!(p.current, vec!["Aberration"]);
        // Empty maps before populated ones in each wave.
        assert_eq!(p.in_place, vec!["Ragnarok", "Extinction"]);
        assert_eq!(p.handover, vec!["Genesis", "Gen2"]);

        // An explicit canary wins when it is empty and changing.
        let p = plan_rollout(&targets, Some("Genesis"), true).unwrap();
        // Genesis proves arkfix first, TheIsland then proves livemods.
        assert_eq!(p.canaries, vec!["Genesis", "TheIsland"]);
        assert!(p.handover.iter().all(|m| m != "Genesis"));
    }

    #[test]
    fn canaries_cover_every_changing_kind_or_populated_maps_are_refused() {
        // No single empty map changes both: two canaries, one per library.
        let targets = vec![
            st("TheIsland", 0, &["livemods"], ApplyMode::InPlace),
            st("Genesis", 0, &["arkfix"], ApplyMode::InPlace),
            st("Ragnarok", 4, &["livemods", "arkfix"], ApplyMode::InPlace),
        ];
        let p = plan_rollout(&targets, None, true).unwrap();
        assert_eq!(p.canaries, vec!["TheIsland", "Genesis"]);
        assert_eq!(p.in_place, vec!["Ragnarok"]);

        // arkfix changes only on a populated map: nothing proved it first, so refuse.
        let targets = vec![
            st("TheIsland", 0, &["livemods"], ApplyMode::InPlace),
            st("Ragnarok", 4, &["livemods", "arkfix"], ApplyMode::InPlace),
        ];
        let err = plan_rollout(&targets, None, true).unwrap_err();
        assert!(err.contains("arkfix") && err.contains("Ragnarok"), "{err}");

        // A stand-in testmap with a player has no canary requirement.
        let targets = vec![st("testmap:tm", 1, &["arkfix"], ApplyMode::InPlace)];
        let p = plan_rollout(&targets, None, false).unwrap();
        assert!(p.canaries.is_empty());
        assert_eq!(p.in_place, vec!["testmap:tm"]);

        // Everything already current: nothing to do and no canary needed even with players.
        let targets = vec![st("Ragnarok", 4, &[], ApplyMode::InPlace)];
        assert_eq!(plan_rollout(&targets, None, true).unwrap().current, vec!["Ragnarok"]);
    }

    #[test]
    fn handovers_run_at_most_two_at_a_time_and_hotswaps_all_together() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let peak = |limit: usize, n: usize| {
            let live = AtomicUsize::new(0);
            let max = AtomicUsize::new(0);
            let items: Vec<usize> = (0..n).collect();
            let out = run_bounded(&items, limit, |i| {
                let now = live.fetch_add(1, Ordering::SeqCst) + 1;
                max.fetch_max(now, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(30));
                live.fetch_sub(1, Ordering::SeqCst);
                i * 10
            });
            assert_eq!(out, items.iter().map(|i| i * 10).collect::<Vec<_>>(), "results keep item order");
            max.load(Ordering::SeqCst)
        };
        let t0 = Instant::now();
        assert_eq!(peak(HANDOVER_CONCURRENCY, 5), 2);
        // 5 handovers in 3 waves instead of 5 serial ones.
        assert!(t0.elapsed() < Duration::from_millis(5 * 30), "{:?}", t0.elapsed());
        assert_eq!(peak(usize::MAX, 5), 5);
        assert_eq!(peak(2, 0), 0);
    }

    #[test]
    fn rcon_check_retries_a_slow_answer_before_calling_the_server_dead() {
        let mut slept = Vec::new();
        // Two timeouts (page-in, autosave), then an answer: healthy.
        let mut calls = 0;
        let r = retry_rcon(RCON_CHECK_ATTEMPTS, RCON_CHECK_GAP, |d| slept.push(d), |_| {
            calls += 1;
            if calls < 3 { Err("timed out".to_string()) } else { Ok(2usize) }
        });
        assert_eq!(r, Ok(2));
        assert_eq!(slept, vec![RCON_CHECK_GAP, RCON_CHECK_GAP]);
        // Dead for all three: fails with the last error, no sleep after the last try.
        slept.clear();
        let r: Result<usize, String> = retry_rcon(RCON_CHECK_ATTEMPTS, RCON_CHECK_GAP, |d| slept.push(d), |i| Err(format!("refused {i}")));
        assert_eq!(r.unwrap_err(), "3 attempt(s) failed, last: refused 2");
        assert_eq!(slept.len(), 2);
        // Worst case stays within 15 s of RCON timeouts plus 1 s of gaps.
        assert!(RCON_CHECK_GAP * (RCON_CHECK_ATTEMPTS as u32 - 1) <= Duration::from_secs(1));
    }

    #[test]
    fn rewritten_receipt_for_the_running_build_confirms_a_same_hash_promote() {
        // TheIsland 2026-12-07: a failed rollback left ok:false for the running 94240a161a18;
        // promoting it again made arkfix rewrite the receipt (same gen, new ticks/at).
        let prev = json!({"pid": 9, "sha256": "94240a161a18", "gen": 4, "ok": false, "ticks": 100, "at": 1});
        let refreshed = json!({"pid": 9, "sha256": "94240a161a18", "gen": 4, "ok": true, "ticks": 180, "at": 2});
        assert_eq!(check_hotswap_receipt(&refreshed, Some(&prev), "94240a161a18", Some(9)), ReceiptCheck::Loaded { generation: 4 });
        // The unchanged receipt is still waiting, and another pid's receipt never counts.
        assert_eq!(check_hotswap_receipt(&prev, Some(&prev), "94240a161a18", Some(9)), ReceiptCheck::Pending);
        assert_eq!(check_hotswap_receipt(&refreshed, Some(&prev), "94240a161a18", Some(10)), ReceiptCheck::Pending);
    }

    #[test]
    fn stage_all_skips_builds_that_already_passed() {
        let g = tmp_dir("stage-all");
        let lm = g.join("liblivemods.so");
        let af = g.join("libarkfix.so");
        std::fs::write(&lm, b"livemods-build").unwrap();
        std::fs::write(&af, b"arkfix-build").unwrap();
        let lm_hash = hash_file(&lm).unwrap();
        let libs = [("livemods", lm.display().to_string()), ("arkfix", af.display().to_string())];
        assert_eq!(stage_all_todo(&g, &libs).unwrap().len(), 2);
        record_pass(
            &g,
            &PassRecord {
                kind: "livemods".into(),
                map: "Gen2".into(),
                hash: lm_hash,
                mod_id: None,
                client_connected: true,
                save_copied: true,
                testmap: "stage-gen2".into(),
                passed_at: 1,
                by: "test".into(),
                detail: "ok".into(),
            },
        )
        .unwrap();
        let todo = stage_all_todo(&g, &libs).unwrap();
        assert_eq!(todo.iter().map(|t| t.0.as_str()).collect::<Vec<_>>(), vec!["arkfix"]);
        // A blocked build is refused outright.
        block_artifact(&g, "arkfix", &todo[0].2, "Gen2", "crashed", 3).unwrap();
        assert!(stage_all_todo(&g, &libs).unwrap_err().contains("BLOCKED"));
        let _ = std::fs::remove_dir_all(&g);
    }
}
