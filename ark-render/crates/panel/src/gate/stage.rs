//! `ark stage`: verifies artifacts on a staging testmap copy with a client connected and records pass hashes.
use super::store::{
    PassRecord, atomic_copy, block_artifact, check_blocked, default_actor, find_fatal_log_lines,
    ping_arkfix, read_log_from, read_pass, read_tail_crash_reason, record_live_change, record_pass,
    target_supports_hotswap, testmap_pid_for_entry, wait_hotswap_receipt,
};
use crate::config::{self, Config};
use crate::testmap;
use crate::util::{now_unix, read_json_file, stage_testmap_name};
use crate::wait::{self, DirWatch, wait_until_in_dir};
use ark_contracts::kv::atomic_write;
use ark_contracts::paths::{
    ARKFIX_LOADED_JSON, FAST_SPAWNS_MODE, LIVE_MOD_RELOAD_REQ, LIVE_MOD_RELOAD_RES, LIVE_MODS_JSON,
    LIVE_MODS_TXT, LIVEMODS_LOADED_JSON, SPAWN_DIAG_JSON, SPAWN_DIAG_REQ, staging_dir,
};
use ark_contracts::sha256::{
    hash_mod, hash_spawns_mode, normalize_spawns_mode, sha256_file as hash_file, short_hash,
};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const SWARM_STAGE_BOTS: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageClientMode {
    Auto,
    Swarm,
    Warm,
    None,
}

impl StageClientMode {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "swarm" | "arkswarm" => Ok(Self::Swarm),
            "warm" | "wine" | "client" => Ok(Self::Warm),
            "none" => Ok(Self::None),
            other => Err(format!("invalid --client-mode '{other}'; expected swarm, warm, none, or auto")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedClientMode {
    Swarm,
    Warm,
    None,
}

impl ResolvedClientMode {
    pub const fn as_client_kind(&self) -> &'static str {
        match self {
            Self::Swarm => "swarm",
            Self::Warm => "warm",
            Self::None => "none",
        }
    }
}

/// Pure policy deciding how `ark stage` proves client connectivity for `kind`.
/// - Data mods (`mod`) always require a real `ShooterGame.exe` (`Warm`) — `arkswarm` does not load `.uasset`s.
/// - Server libraries (`livemods`, `arkfix`) and `spawns` default to `Swarm` when `arkswarm` is installed,
///   falling back cleanly to `Warm` when `arkswarm` is absent.
pub fn select_client_mode(
    requested: StageClientMode,
    kind: &str,
    arkswarm_available: bool,
) -> Result<ResolvedClientMode, String> {
    match requested {
        StageClientMode::None => Ok(ResolvedClientMode::None),
        StageClientMode::Warm => Ok(ResolvedClientMode::Warm),
        StageClientMode::Swarm => {
            if kind == "mod" {
                return Err(
                    "REFUSED: data mods ('mod') cannot be staged with --client-mode swarm (arkswarm does not load .uasset files); use --client-mode warm"
                        .into(),
                );
            }
            if !arkswarm_available {
                return Err(
                    "REFUSED: --client-mode swarm requested, but arkswarm binary was not found (/srv/ark/bin/arkswarm)"
                        .into(),
                );
            }
            Ok(ResolvedClientMode::Swarm)
        }
        StageClientMode::Auto => {
            if kind == "mod" {
                Ok(ResolvedClientMode::Warm)
            } else if arkswarm_available {
                Ok(ResolvedClientMode::Swarm)
            } else {
                Ok(ResolvedClientMode::Warm)
            }
        }
    }
}

pub fn find_arkswarm_bin(ark_dir: &Path) -> Option<PathBuf> {
    if let Ok(p) = std::env::var("ARK_SWARM_BIN") {
        let pb = PathBuf::from(p.trim());
        if pb.is_file() {
            return Some(pb);
        }
    }
    // The arkswarm built with this `ark` (`vps live` copies both into one folder) speaks the
    // same flags as this gate; an older /srv/ark/bin/arkswarm may not.
    if let Some(sib) = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("arkswarm")))
        && sib.is_file()
    {
        return Some(sib);
    }
    for rel in [
        "bin/arkswarm",
        "release-target/release/arkswarm",
        "cargo-target/release/arkswarm",
    ] {
        let cand = ark_dir.join(rel);
        if cand.is_file() {
            return Some(cand);
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join("arkswarm");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq)]
pub struct SwarmCheckSummary {
    pub sustained_in_world: u32,
    pub handshake_p50_ms: f64,
    pub ack_rtt_p50_ms: f64,
    pub replication_bunches: u64,
    pub peak_open_actor_channels: u32,
}

/// Validates an `arkswarm run --out <json>` report for real UDP handshake + actor replication health.
pub fn validate_arkswarm_report(report: &Value, expected_bots: u32) -> Result<SwarmCheckSummary, String> {
    let stats = report.get("stats").ok_or("arkswarm report missing 'stats'")?;
    let sustained = stats["sustained_in_world"].as_u64().unwrap_or(0) as u32;
    let failed = stats["failed_bots"].as_u64().unwrap_or(0) as u32;
    let closed_early = stats["closed_early_bots"].as_u64().unwrap_or(0) as u32;
    let repl_bunches = stats["total_replication_bunches"].as_u64().unwrap_or(0);
    let peak_ch = stats["peak_open_actor_channels"].as_u64().unwrap_or(0) as u32;
    let hs_p50 = stats["handshake_in_world_ms"]["p50"].as_f64().unwrap_or(0.0);
    let rtt_p50 = stats["ack_rtt_ms"]["p50"].as_f64().unwrap_or(0.0);

    if failed > 0 || closed_early > 0 || sustained < expected_bots {
        let reasons = stats["failure_reasons"]
            .as_object()
            .map(|m| {
                m.iter()
                    .map(|(k, v)| format!("{k} ({}x)", v.as_u64().unwrap_or(1)))
                    .collect::<Vec<_>>()
                    .join("; ")
            })
            .unwrap_or_default();
        // Bots own no DLC: a DLC map's copy (Extinction, Aberration, Genesis) refuses them at login.
        let hint = if reasons.contains("own this DLC") {
            "; arkswarm bots own no DLC, so stage libraries on a free map's copy (--stage-map TheIsland or Ragnarok)"
        } else {
            ""
        };
        return Err(format!(
            "arkswarm staging failed: sustained={sustained}/{expected_bots} failed={failed} closed_early={closed_early}{}{hint}",
            if reasons.is_empty() { String::new() } else { format!(" [{reasons}]") }
        ));
    }
    if repl_bunches == 0 || peak_ch == 0 {
        return Err(format!(
            "arkswarm staging failed: bots reached InWorld but observed no actor replication (bunches={repl_bunches}, peak_actor_channels={peak_ch})"
        ));
    }
    Ok(SwarmCheckSummary {
        sustained_in_world: sustained,
        handshake_p50_ms: hs_p50,
        ack_rtt_p50_ms: rtt_p50,
        replication_bunches: repl_bunches,
        peak_open_actor_channels: peak_ch,
    })
}

/// How long the swarm may take to get every bot InWorld before the gate gives up. A staging
/// copy that sat empty has its memory paged out (arkfix ram/cold), so the first join refaults.
const SWARM_JOIN_TIMEOUT: Duration = Duration::from_secs(45);

/// arkswarm bots held connected across the whole check: they join first (`wait_in_world`),
/// stay through the swap and soak, and leave when `finish` signals them. A fixed `--duration`
/// counted bots still mid-handshake when it ran out as neither InWorld nor failed
/// (sustained=0/2 failed=0 on Dec 13 2026, a 2 s hold that started before the hot-swaps).
struct SwarmSession {
    child: Option<Child>,
    out_path: PathBuf,
    ready_path: PathBuf,
    expected_bots: u32,
}

impl SwarmSession {
    fn start(bin: &Path, tm: &testmap::TestMapEntry, map: &str, bots: u32) -> Result<Self, String> {
        let stem = format!("arkswarm-stage-{}-{}", std::process::id(), now_unix());
        let out_path = tm.dir.join(format!("{stem}.json"));
        let ready_path = tm.dir.join(format!("{stem}.ready"));
        let _ = std::fs::remove_file(&out_path);
        let _ = std::fs::remove_file(&ready_path);
        let addr = format!("127.0.0.1:{}", tm.game_port);
        let mut cmd = Command::new(bin);
        cmd.args([
            "run",
            "--addr",
            &addr,
            "--bots",
            &bots.to_string(),
            "--ramp-ms",
            "15",
            "--duration",
            "0",
            "--map",
            map,
            "--handshake-timeout",
            &SWARM_JOIN_TIMEOUT.as_secs().to_string(),
            "--quiet",
            "--ready-file",
        ])
        .arg(&ready_path)
        .arg("--out")
        .arg(&out_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
        if !tm.server_password.is_empty() {
            cmd.args(["--password", &tm.server_password]);
        }
        let child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn arkswarm ({}): {e}", bin.display()))?;
        Ok(Self {
            child: Some(child),
            out_path,
            ready_path,
            expected_bots: bots,
        })
    }

    /// Blocks until every bot is InWorld (arkswarm's ready file), so the change is made with
    /// the swarm already connected. On exit or timeout the swarm's own report says why.
    fn wait_in_world(&mut self) -> Result<u64, String> {
        let t0 = Instant::now();
        loop {
            if self.ready_path.is_file() {
                let _ = std::fs::remove_file(&self.ready_path);
                return Ok(t0.elapsed().as_millis() as u64);
            }
            let exited = self.child.as_mut().is_none_or(|c| matches!(c.try_wait(), Ok(Some(_))));
            if exited || t0.elapsed() >= SWARM_JOIN_TIMEOUT {
                let why = match self.stop_and_report() {
                    Ok(s) => format!("{}/{} bots InWorld", s.sustained_in_world, self.expected_bots),
                    Err(e) => e,
                };
                return Err(format!(
                    "arkswarm bots did not all reach InWorld {} ({why}); nothing was changed",
                    if exited { "before arkswarm exited".to_string() } else { format!("within {} s", SWARM_JOIN_TIMEOUT.as_secs()) }
                ));
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn finish(mut self) -> Result<SwarmCheckSummary, String> {
        self.stop_and_report()
    }

    /// Signals the swarm to disconnect (SIGTERM), waits for it, and validates its report.
    fn stop_and_report(&mut self) -> Result<SwarmCheckSummary, String> {
        let child = self.child.take().ok_or("arkswarm child already consumed")?;
        #[cfg(unix)]
        unsafe {
            libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
        }
        #[cfg(not(unix))]
        let mut child = child;
        #[cfg(not(unix))]
        let _ = child.kill();
        let output = child
            .wait_with_output()
            .map_err(|e| format!("waiting for arkswarm: {e}"))?;
        let report = read_json_file(&self.out_path);
        let _ = std::fs::remove_file(&self.out_path);
        let _ = std::fs::remove_file(&self.ready_path);
        if !output.status.success() && report.is_none() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!(
                "arkswarm exited with {}: {}",
                output.status,
                stderr.trim()
            ));
        }
        let report = report.ok_or_else(|| {
            format!(
                "arkswarm exited cleanly but did not write report {}",
                self.out_path.display()
            )
        })?;
        validate_arkswarm_report(&report, self.expected_bots)
    }
}

impl Drop for SwarmSession {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        let _ = std::fs::remove_file(&self.out_path);
        let _ = std::fs::remove_file(&self.ready_path);
    }
}

fn send_warm_client_ping(win64_dir: &Path) -> Result<String, String> {
    let id = format!("stage-{}-{}", std::process::id(), now_unix());
    atomic_write(&win64_dir.join("ark-bench-req.txt"), &format!("#id={id}\n"))
        .map_err(|e| format!("write warm client ping: {e}"))?;
    Ok(id)
}

fn wait_warm_client_ping(win64_dir: &Path, id: &str, timeout: Duration) -> Result<Value, String> {
    let res = win64_dir.join("ark-bench-res.json");
    wait_until_in_dir(win64_dir, &["ark-bench-res.json"], timeout, || {
        let v = read_json_file(&res)?;
        (v["id"].as_str() == Some(id)).then_some(v)
    })
    .ok_or_else(|| format!("warm client in {} did not answer ping within {} s", win64_dir.display(), timeout.as_secs()))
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

fn build_passed(gate_dir: &Path, kind: &str, hash: &str) -> bool {
    read_pass(gate_dir, kind, "", hash).is_some_and(|p| p.client_connected && p.save_copied)
}

pub(crate) fn stage_all_todo(gate_dir: &Path, libs: &[(&str, String)]) -> Result<Vec<(String, String, String)>, String> {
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

fn cmd_stage_all(c: &Config, args: &[&str]) -> Result<(), String> {
    let t0 = Instant::now();
    let staging = staging_dir(&c.gate_dir());
    let mut livemods = staging.join("liblivemods.so").display().to_string();
    let mut arkfix = staging.join("libarkfix.so").display().to_string();
    let mut dry_run = false;
    let mut map_arg: Option<String> = None;
    let mut testmap_name: Option<String> = None;
    let mut wait_client = false;
    let mut soak_secs: u64 = 1;
    let mut client_dir: Option<PathBuf> = None;
    let mut client_mode = StageClientMode::Auto;
    let mut by = default_actor();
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
            ("--map", Some(v)) => {
                map_arg = Some(v.to_string());
                forward.push(args[i]);
                forward.push(v);
                i += 2;
            }
            ("--testmap", Some(v)) => {
                testmap_name = Some(v.to_string());
                forward.push(args[i]);
                forward.push(v);
                i += 2;
            }
            ("--wait-client", _) => {
                wait_client = true;
                forward.push(args[i]);
                i += 1;
            }
            ("--soak", Some(v)) => {
                soak_secs = v.parse().map_err(|_| "invalid --soak seconds")?;
                forward.push(args[i]);
                forward.push(v);
                i += 2;
            }
            ("--client-dir", Some(v)) => {
                client_dir = Some(PathBuf::from(v));
                forward.push(args[i]);
                forward.push(v);
                i += 2;
            }
            ("--client-mode", Some(v)) => {
                client_mode = StageClientMode::parse(v)?;
                forward.push(args[i]);
                forward.push(v);
                i += 2;
            }
            ("--by", Some(v)) => {
                by = v.to_string();
                forward.push(args[i]);
                forward.push(v);
                i += 2;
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
        println!(
            "[stage] {}",
            if todo.is_empty() {
                "nothing to stage: every staged library already passed"
            } else {
                "--dry-run: nothing changed"
            }
        );
        return Ok(());
    }

    // Fast combined single-pass staging when both livemods + arkfix need staging on a hot-swap host:
    // ONE arkswarm/warm check, back-to-back hot-swaps, ONE shared 1.0 s soak + arkfix-ping (~1.5-2.0 s).
    if todo.len() == 2 {
        let map = c.resolve_map(map_arg.as_deref().ok_or("missing --map <Map>")?)?.map;
        let tm_name = resolve_stage_testmap_name(&c.ark_dir, &map, testmap_name.as_deref());
        let tm = require_running_staging_testmap(c, &tm_name, &map)?;
        let pid_before = testmap_pid_for_entry(&tm);
        if target_supports_hotswap(&tm.state_dir, pid_before) {
            return stage_combined_libraries(
                c,
                &tm,
                &map,
                &todo,
                client_mode,
                client_dir,
                wait_client,
                soak_secs,
                &by,
                t0,
            );
        }
    }

    for (kind, path, _) in &todo {
        let mut a: Vec<&str> = vec![kind.as_str(), path.as_str()];
        a.extend(forward.iter().copied());
        cmd_stage(c, &a)?;
    }
    println!(
        "[stage] all: {} librar{} passed in {} ms",
        todo.len(),
        if todo.len() == 1 { "y" } else { "ies" },
        t0.elapsed().as_millis()
    );
    Ok(())
}

fn resolve_stage_testmap_name(ark_dir: &Path, map: &str, explicit: Option<&str>) -> String {
    if let Some(n) = explicit {
        return n.to_string();
    }
    let canonical = stage_testmap_name(map);
    let legacy = format!("stage-{}", map.to_ascii_lowercase());
    if testmap::find(ark_dir, &canonical).is_some() || testmap::find(ark_dir, &legacy).is_none() {
        canonical
    } else {
        legacy
    }
}

fn require_running_staging_testmap(
    c: &Config,
    tm_name: &str,
    map: &str,
) -> Result<testmap::TestMapEntry, String> {
    let tm = testmap::find(&c.ark_dir, tm_name).ok_or_else(|| {
        format!(
            "staging testmap '{tm_name}' is not running. Start resident staging first:\n  ark staging up --map {map}"
        )
    })?;
    if !tm.is_running() {
        let unit_st = testmap::user_unit_state(&tm.unit);
        return Err(format!(
            "staging testmap '{tm_name}' is {unit_st}. Start it first: ark staging up --map {map}"
        ));
    }
    if tm.source_save_map.as_deref() != Some(map) {
        return Err(format!(
            "REFUSED: staging testmap '{tm_name}' was NOT initialized from {map}'s save (source_save_map={:?}). Recreate with:\n  ark staging refresh --map {map} --force",
            tm.source_save_map
        ));
    }
    Ok(tm)
}

#[allow(clippy::too_many_arguments)]
fn stage_combined_libraries(
    c: &Config,
    tm: &testmap::TestMapEntry,
    map: &str,
    todo: &[(String, String, String)],
    requested_mode: StageClientMode,
    client_dir: Option<PathBuf>,
    wait_client: bool,
    soak_secs: u64,
    by: &str,
    t_stage_start: Instant,
) -> Result<(), String> {
    if !tm.arkfix_so.starts_with(&tm.dir) {
        return Err(format!(
            "REFUSED: testmap '{}' loads the shared {}; recreate with `ark staging refresh --map {map} --force`",
            tm.name,
            tm.arkfix_so.display()
        ));
    }

    let swarm_bin = find_arkswarm_bin(&c.ark_dir);
    let resolved_mode = select_client_mode(requested_mode, "arkfix", swarm_bin.is_some())?;
    let target = wait::target_from_testmap(c, tm);
    let gdir = c.gate_dir();
    let resolved_client_dir = client_dir
        .clone()
        .or_else(|| discover_warm_client_dir(&c.ark_dir, &tm.name));

    let swarm_session = match resolved_mode {
        ResolvedClientMode::Swarm => {
            let bin = swarm_bin.as_ref().ok_or("arkswarm binary disappeared")?;
            println!(
                "[stage] combined fast gate: connecting {} arkswarm UDP bots to '{}' (127.0.0.1:{})...",
                SWARM_STAGE_BOTS, tm.name, tm.game_port
            );
            let mut s = SwarmSession::start(bin, tm, map, SWARM_STAGE_BOTS)?;
            let ms = s.wait_in_world().map_err(|e| format!("STAGING FAILED: {e}"))?;
            println!("[stage] arkswarm: {SWARM_STAGE_BOTS}/{SWARM_STAGE_BOTS} bots InWorld in {ms} ms, before the swaps");
            Some(s)
        }
        ResolvedClientMode::Warm => {
            let mut players = check_warm_or_rcon_players(c, tm, client_dir.as_deref())
                .map_err(|e| format!("staging testmap '{}' RCON unavailable: {e}", tm.name))?;
            if players.is_empty() && wait_client {
                println!(
                    "[stage] waiting for a real client to connect to staging testmap '{}' (game port {}, query {})...",
                    tm.name, tm.game_port, tm.query_port
                );
                wait::wait_players(&target, 1, false)?;
                players = check_warm_or_rcon_players(c, tm, client_dir.as_deref())?;
            }
            if players.is_empty() {
                return Err(format!(
                    "REFUSED: staging gate requires a client connected to testmap '{}' (0 players on port {}).",
                    tm.name, tm.game_port
                ));
            }
            println!(
                "[stage] combined gate on '{}' ({} save, {} warm client(s) connected)",
                tm.name,
                map,
                players.len()
            );
            None
        }
        ResolvedClientMode::None => {
            println!("[stage] combined check on '{}' (--client-mode none; non-prod dry check)", tm.name);
            None
        }
    };

    let log_offset = std::fs::metadata(&target.log_path).map(|m| m.len()).unwrap_or(0);
    let pid_before = testmap_pid_for_entry(&tm);
    let t_load0 = Instant::now();
    let mut loaded_ticks: Option<u64> = None;
    let mut lm_hash = String::new();
    let mut af_hash = String::new();
    let mut swap_notes: Vec<String> = Vec::new();

    for (kind, path, hash) in todo {
        let (dst, receipt_file) = if kind == "arkfix" {
            af_hash = hash.clone();
            (&tm.arkfix_so, ARKFIX_LOADED_JSON)
        } else {
            lm_hash = hash.clone();
            (&tm.livemods_so, LIVEMODS_LOADED_JSON)
        };
        let receipt_path = tm.state_dir.join(receipt_file);
        let prev_receipt = read_json_file(&receipt_path);
        atomic_copy(Path::new(path), dst)?;
        match wait_hotswap_receipt(&tm.state_dir, receipt_file, hash, pid_before, prev_receipt.as_ref(), Duration::from_secs(10)) {
            Ok((new_gen, ms)) => {
                if let Some(t) = read_json_file(&receipt_path).and_then(|v| v["ticks"].as_u64()) {
                    loaded_ticks = Some(t);
                }
                swap_notes.push(format!("{kind} {} gen {new_gen} ({ms}ms)", short_hash(hash)));
            }
            Err(e) => {
                if !tm.is_running() {
                    let why = read_tail_crash_reason(&target.log_path);
                    let _ = block_artifact(&gdir, kind, hash, map, &format!("crashed combined staging {kind}: {why}"), 0);
                    return Err(format!("STAGING CRASH: testmap '{}' died loading {kind} {} (blocked): {why}", tm.name, short_hash(hash)));
                }
                return Err(format!("STAGING FAILED ({kind}): {e}"));
            }
        }
    }
    let load_ms = t_load0.elapsed().as_millis() as u64;

    let wait_s = soak_secs.max(1);
    let pending_ping_id = if matches!(resolved_mode, ResolvedClientMode::Warm) {
        resolved_client_dir
            .as_ref()
            .and_then(|d| send_warm_client_ping(d).ok())
    } else {
        None
    };

    let t_soak0 = Instant::now();
    let deadline = t_soak0 + Duration::from_secs(wait_s);
    let log_watch = target.log_path.parent().and_then(DirWatch::open);
    while Instant::now() < deadline {
        if !tm.is_running() {
            let why = read_tail_crash_reason(&target.log_path);
            for (kind, _, hash) in todo {
                let _ = block_artifact(&gdir, kind, hash, map, &format!("crashed combined staging: {why}"), 0);
            }
            return Err(format!("STAGING CRASH: testmap '{}' died during combined soak: {why}", tm.name));
        }
        let delta = read_log_from(&target.log_path, log_offset);
        let fatals = find_fatal_log_lines(&delta);
        if !fatals.is_empty() {
            let why = fatals.into_iter().take(3).collect::<Vec<_>>().join(" | ");
            for (kind, _, hash) in todo {
                let _ = block_artifact(&gdir, kind, hash, map, &format!("staging fatal error: {why}"), 0);
            }
            return Err(format!("STAGING FAILED: fatal log error during combined soak: {why}"));
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            break;
        }
        if let Some(ref w) = log_watch {
            let _ = w.poll_names(rem.min(Duration::from_millis(250)));
        } else {
            std::thread::sleep(rem.min(Duration::from_millis(50)));
        }
    }
    let soak_ms = t_soak0.elapsed().as_millis() as u64;

    let ping = ping_arkfix(&tm.state_dir, Duration::from_secs(3))
        .ok_or_else(|| "STAGING FAILED: server game thread stopped answering arkfix-ping after combined hot-swap".to_string())?;
    if !lm_hash.is_empty() && ping["livemods_sha256"].as_str() != Some(lm_hash.as_str()) {
        return Err("STAGING FAILED: active livemods hash mismatch after combined soak".into());
    }
    if !af_hash.is_empty() && ping["arkfix_sha256"].as_str() != Some(af_hash.as_str()) {
        return Err("STAGING FAILED: active arkfix hash mismatch after combined soak".into());
    }
    let t1 = ping["ticks"].as_u64().unwrap_or(0);
    if let Some(t0_ticks) = loaded_ticks
        && t1 <= t0_ticks
    {
        return Err(format!("STAGING FAILED: server tick counter did not advance ({t0_ticks} -> {t1})"));
    }

    let delta = read_log_from(&target.log_path, log_offset);
    let fatals = find_fatal_log_lines(&delta);
    if !fatals.is_empty() {
        let why = fatals.into_iter().take(3).collect::<Vec<_>>().join(" | ");
        for (kind, _, hash) in todo {
            let _ = block_artifact(&gdir, kind, hash, map, &format!("staging log errors: {why}"), 0);
        }
        return Err(format!("STAGING FAILED: fatal/linker errors in staging log: {why}"));
    }
    let pid_after = testmap_pid_for_entry(&tm);
    if pid_before.is_some() && pid_after != pid_before {
        let why = format!("staging PID changed ({pid_before:?} -> {pid_after:?})");
        for (kind, _, hash) in todo {
            let _ = block_artifact(&gdir, kind, hash, map, &why, 0);
        }
        return Err(format!("STAGING FAILED: {why}"));
    }

    let t_client0 = Instant::now();
    let client_note = match resolved_mode {
        ResolvedClientMode::Swarm => {
            let summary = swarm_session.unwrap().finish()?;
            println!(
                "[stage] arkswarm verified: {}/{} bots InWorld (hs={:.1}ms, rtt={:.2}ms, {} repl bunches, {} peak actor ch)",
                summary.sustained_in_world,
                SWARM_STAGE_BOTS,
                summary.handshake_p50_ms,
                summary.ack_rtt_p50_ms,
                summary.replication_bunches,
                summary.peak_open_actor_channels
            );
            format!(
                "arkswarm {}/{} bots ({} repl bunches, {} actor ch)",
                summary.sustained_in_world, SWARM_STAGE_BOTS, summary.replication_bunches, summary.peak_open_actor_channels
            )
        }
        ResolvedClientMode::Warm => {
            let players_after = check_warm_or_rcon_players(c, tm, client_dir.as_deref())
                .map_err(|e| format!("staging RCON died after combined change: {e}"))?;
            if players_after.is_empty() {
                return Err("STAGING FAILED: connected warm client dropped during combined staging".into());
            }
            if let Some(ref cdir) = resolved_client_dir {
                let ping_id = match pending_ping_id {
                    Some(id) => id,
                    None => send_warm_client_ping(cdir)?,
                };
                let res = wait_warm_client_ping(cdir, &ping_id, Duration::from_secs(5))?;
                if res["ok"].as_bool() != Some(true)
                    || res["connected"].as_bool() != Some(true)
                    || res["in_body"].as_bool() != Some(true)
                {
                    return Err("STAGING FAILED: warm client unhealthy after combined hot-swap".into());
                }
            }
            "warm client in_body=true".into()
        }
        ResolvedClientMode::None => "no client (--client-mode none)".into(),
    };
    let client_ms = t_client0.elapsed().as_millis() as u64;
    let client_connected = !matches!(resolved_mode, ResolvedClientMode::None);
    let client_kind = resolved_mode.as_client_kind().to_string();

    for (kind, path, hash) in todo {
        let detail = format!(
            "combined stage [{}] soaked {wait_s}s ({client_note}) on {}",
            swap_notes.join(" + "),
            tm.name
        );
        let pass = PassRecord {
            kind: kind.clone(),
            map: map.to_string(),
            hash: hash.clone(),
            mod_id: None,
            client_connected,
            save_copied: true,
            testmap: tm.name.clone(),
            passed_at: now_unix(),
            by: by.to_string(),
            detail: detail.clone(),
            client_kind: client_kind.clone(),
        };
        let pass_path = record_pass(&gdir, &pass)?;
        record_live_change(
            c,
            by,
            map,
            "stage_pass",
            &format!("stage {kind} {path}"),
            hash,
            "passed",
            &detail,
        );
        println!("[stage] PASS recorded: {} ({})", pass_path.display(), short_hash(hash));
    }

    let total_ms = t_stage_start.elapsed().as_millis() as u64;
    println!(
        "[stage] combined all: 2 libraries passed in {total_ms}ms (swap={load_ms}ms soak={soak_ms}ms client={client_ms}ms mode={})",
        resolved_mode.as_client_kind()
    );
    Ok(())
}

fn check_warm_or_rcon_players(
    c: &Config,
    tm: &testmap::TestMapEntry,
    client_dir: Option<&Path>,
) -> Result<Vec<(String, String)>, String> {
    let r = arkrcon::command_at("127.0.0.1", tm.rcon_port, &tm.admin_password, "ListPlayers", Duration::from_secs(5))?;
    let rcon_players = arkrcon::parse_players(&r);
    if !rcon_players.is_empty() {
        return Ok(rcon_players);
    }
    let cdir = client_dir
        .map(Path::to_path_buf)
        .or_else(|| discover_warm_client_dir(&c.ark_dir, &tm.name));
    if let Some(ref dir) = cdir
        && warm_client_status_ok(dir)
        && let Some(lm) = read_json_file(&tm.state_dir.join(LIVE_MODS_JSON))
    {
        let server_players: Vec<(String, String)> = lm["players"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| {
                let name = p["name"].as_str()?.trim();
                (!name.is_empty()).then(|| (name.to_string(), "warm-client".to_string()))
            })
            .collect();
        if !server_players.is_empty() {
            return Ok(server_players);
        }
    }
    Ok(Vec::new())
}

pub fn cmd_stage(c: &Config, args: &[&str]) -> Result<(), String> {
    if let ["all", rest @ ..] = args {
        return cmd_stage_all(c, rest);
    }
    if args.len() < 2 {
        return Err(
            "usage:\n  ark stage all [--livemods <so>] [--arkfix <so>] --map <Map> [--testmap <name>] [--wait-client] [--dry-run]\n  ark stage livemods <path.so> --map <Map> [--testmap <name>] [--wait-client] [--soak <secs>] [--client-dir <win64>] [--by <who>]\n  ark stage arkfix <path.so> --map <Map> [--testmap <name>] [--wait-client] [--soak <secs>] [--client-dir <win64>] [--by <who>]\n  ark stage mod <workshop-id> --map <Map> [--testmap <name>] [--wait-client] [--soak <secs>] [--client-dir <win64>] [--by <who>]\n  ark stage spawns <mode-spec> --map <Map> [--testmap <name>] [--wait-client] [--soak <secs>] [--client-dir <win64>] [--by <who>]"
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
    let mut client_mode = StageClientMode::Auto;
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
            "--client-mode" if i + 1 < args.len() => {
                client_mode = StageClientMode::parse(args[i + 1])?;
                i += 2;
            }
            "--by" if i + 1 < args.len() => {
                by = args[i + 1].to_string();
                i += 2;
            }
            other => return Err(format!("unknown option '{other}' for 'ark stage'")),
        }
    }

    let map = c.resolve_map(map_arg.as_deref().ok_or("missing --map <Map>")?)?.map;
    let tm_name = resolve_stage_testmap_name(&c.ark_dir, &map, testmap_name.as_deref());
    let tm = require_running_staging_testmap(c, &tm_name, &map)?;

    let swarm_bin = find_arkswarm_bin(&c.ark_dir);
    let resolved_mode = select_client_mode(client_mode, kind, swarm_bin.is_some())?;
    let target = wait::target_from_testmap(c, &tm);
    let resolved_client_dir = client_dir.clone().or_else(|| discover_warm_client_dir(&c.ark_dir, &tm.name));
    let check_tm_players = || check_warm_or_rcon_players(c, &tm, client_dir.as_deref());

    let swarm_session = match resolved_mode {
        ResolvedClientMode::Swarm => {
            let bin = swarm_bin.as_ref().ok_or("arkswarm binary disappeared")?;
            println!(
                "[stage] staging testmap '{}' ({} save): launching {} arkswarm UDP bots on 127.0.0.1:{}...",
                tm.name, map, SWARM_STAGE_BOTS, tm.game_port
            );
            let mut s = SwarmSession::start(bin, &tm, &map, SWARM_STAGE_BOTS)?;
            let ms = s.wait_in_world().map_err(|e| format!("STAGING FAILED: {e}"))?;
            println!("[stage] arkswarm: {SWARM_STAGE_BOTS}/{SWARM_STAGE_BOTS} bots InWorld in {ms} ms, before the change");
            Some(s)
        }
        ResolvedClientMode::Warm => {
            let mut players = check_tm_players().map_err(|e| format!("staging testmap '{tm_name}' RCON unavailable: {e}"))?;
            if players.is_empty() && wait_client {
                println!("[stage] waiting for a real client to connect to staging testmap '{tm_name}' (game port {}, query {})...", tm.game_port, tm.query_port);
                wait::wait_players(&target, 1, false)?;
                players = check_tm_players()?;
            }
            if players.is_empty() {
                return Err(format!(
                    "REFUSED: staging gate requires a client connected to testmap '{tm_name}' (0 players connected on port {}). Connect a client (or pass --wait-client / run `bun tools/vps.ts stage ...`).",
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
            None
        }
        ResolvedClientMode::None => {
            println!("[stage] staging testmap '{}' ({} save, --client-mode none)", tm.name, map);
            None
        }
    };

    let mods_dir = c.server_dir().join("ShooterGame/Content/Mods");
    let (hash, mod_id_opt, what_desc) = match kind {
        "livemods" => {
            let p = Path::new(artifact);
            (hash_file(p)?, None, format!("stage livemods {}", p.display()))
        }
        "arkfix" => {
            let p = Path::new(artifact);
            (hash_file(p)?, None, format!("stage arkfix {}", p.display()))
        }
        "mod" => {
            if !config::valid_mod_id(artifact) {
                return Err(format!("invalid mod id '{artifact}'"));
            }
            (hash_mod(&mods_dir, artifact)?, Some(artifact.to_string()), format!("stage mod {artifact}"))
        }
        "spawns" => {
            let norm = normalize_spawns_mode(artifact);
            (hash_spawns_mode(&norm), None, format!("stage spawns '{norm}'"))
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
    let pid_before = testmap_pid_for_entry(&tm);
    let arkfix_receipt_before = read_json_file(&tm.state_dir.join(ARKFIX_LOADED_JSON));
    let supports_hotswap = target_supports_hotswap(&tm.state_dir, pid_before);
    let mut arkfix_restarted = false;
    let mut load_ms: u64 = 0;
    let soak_ms: u64;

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
        let log_watch = target.log_path.parent().and_then(DirWatch::open);
        while Instant::now() < deadline {
            if !tm.is_running() {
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
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                break;
            }
            if let Some(ref w) = log_watch {
                let _ = w.poll_names(rem.min(Duration::from_millis(250)));
            } else {
                std::thread::sleep(rem.min(Duration::from_millis(50)));
            }
        }
        Ok(t0.elapsed().as_millis() as u64)
    };

    let apply_res: Result<String, String> = match kind {
        "livemods" => {
            let t_load0 = Instant::now();
            let lm_receipt_path = tm.state_dir.join(LIVEMODS_LOADED_JSON);
            let prev_receipt = read_json_file(&lm_receipt_path);
            atomic_copy(Path::new(artifact), &tm.livemods_so)?;
            let mut loaded_ticks: Option<u64> = None;
            if supports_hotswap {
                match wait_hotswap_receipt(&tm.state_dir, LIVEMODS_LOADED_JSON, &hash, pid_before, prev_receipt.as_ref(), Duration::from_secs(10)) {
                    Ok(_) => {
                        loaded_ticks = read_json_file(&lm_receipt_path).and_then(|v| v["ticks"].as_u64());
                    }
                    Err(e) => {
                        if !tm.is_running() {
                            let why = read_tail_crash_reason(&target.log_path);
                            let _ = block_artifact(&gdir, kind, &hash, &map, &format!("crashed staging livemods: {why}"), 0);
                            return Err(format!("STAGING CRASH: testmap '{tm_name}' died loading livemods {} (blocked): {why}", short_hash(&hash)));
                        }
                        return Err(format!("STAGING FAILED: {e}"));
                    }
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
                    return Err("STAGING FAILED: active livemods hash mismatch after soak".into());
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
            let live_mods_path = tm.state_dir.join(LIVE_MODS_TXT);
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
                let _ = atomic_write(&tm.state_dir.join(LIVE_MOD_RELOAD_REQ), &format!("{rid}\n"));
                Some(rid)
            } else {
                None
            };
            println!("[stage] live-{} mod {artifact} (hash {}) on staging testmap '{}'...", if already_listed { "reloading" } else { "mounting" }, short_hash(&hash), tm.name);
            let watch_files = if reload_id.is_some() { [LIVE_MOD_RELOAD_RES] } else { [LIVE_MODS_JSON] };
            let mount_res = wait_until_in_dir(&tm.state_dir, &watch_files, Duration::from_secs(60), || {
                if !tm.is_running() {
                    let why = read_tail_crash_reason(&target.log_path);
                    let _ = block_artifact(&gdir, kind, &hash, &map, &format!("crashed staging mounting mod {artifact}: {why}"), 0);
                    return Some(Err(format!("STAGING CRASH: testmap '{tm_name}' crashed while live-mounting mod {artifact} (hash {} BLOCKED): {why}", short_hash(&hash))));
                }
                let delta = read_log_from(&target.log_path, log_offset);
                let fatals = find_fatal_log_lines(&delta);
                if !fatals.is_empty() {
                    let why = fatals.into_iter().take(3).collect::<Vec<_>>().join(" | ");
                    let _ = block_artifact(&gdir, kind, &hash, &map, &format!("staging fatal error mounting mod {artifact}: {why}"), 0);
                    return Some(Err(format!("STAGING FAILED: fatal log error mounting mod {artifact} (hash {} BLOCKED): {why}", short_hash(&hash))));
                }
                if let Some(ref rid) = reload_id {
                    if let Some(rv) = read_json_file(&tm.state_dir.join(LIVE_MOD_RELOAD_RES)) {
                        if rv["id"].as_str() == Some(rid.as_str()) {
                            return if rv["ok"].as_bool() == Some(true) {
                                Some(Ok(()))
                            } else {
                                let why = rv["error"].as_str().unwrap_or("live mod reload failed");
                                Some(Err(format!("STAGING FAILED: mod {artifact} reload failed ({why})")))
                            };
                        }
                    }
                } else if let Some(v) = read_json_file(&tm.state_dir.join(LIVE_MODS_JSON)) {
                    let phase = v["phase"].as_str().unwrap_or("");
                    let has_mod = v["mods"].as_array().is_some_and(|a| a.iter().any(|x| x.as_str() == Some(artifact)));
                    if has_mod && phase == "done" {
                        return Some(Ok(()));
                    }
                    if matches!(phase, "failed" | "blocked" | "gate_refused") {
                        let why = v["why"].as_str().unwrap_or("live mount failed");
                        return Some(Err(format!("STAGING FAILED: mod {artifact} live-mount phase={phase} ({why})")));
                    }
                }
                None
            });
            match mount_res {
                Some(Ok(())) => {}
                Some(Err(e)) => return Err(e),
                None => return Err(format!("STAGING FAILED: timed out waiting for mod {artifact} to mount on '{tm_name}'")),
            }
            load_ms = t_load0.elapsed().as_millis() as u64;
            let pre_ticks = if supports_hotswap {
                ping_arkfix(&tm.state_dir, Duration::from_secs(2)).and_then(|v| v["ticks"].as_u64())
            } else {
                None
            };
            soak_ms = soak_and_watch(soak_secs.clamp(1, 10), &format!("mod {artifact}"))?;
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
            atomic_write(&tm.state_dir.join(FAST_SPAWNS_MODE), &format!("{norm}\n"))?;
            let diag_path = tm.state_dir.join(SPAWN_DIAG_JSON);
            let prev_diag = std::fs::read_to_string(&diag_path).ok();
            let _ = std::fs::write(tm.state_dir.join(SPAWN_DIAG_REQ), "1\n");
            let diag_res = wait_until_in_dir(&tm.state_dir, &[SPAWN_DIAG_JSON], Duration::from_secs(soak_secs.max(3)), || {
                if !tm.is_running() {
                    let why = read_tail_crash_reason(&target.log_path);
                    let _ = block_artifact(&gdir, kind, &hash, &map, &format!("crashed staging spawns '{norm}': {why}"), 0);
                    return Some(Err(format!("STAGING CRASH: testmap '{tm_name}' died after spawns change (hash {} BLOCKED): {why}", short_hash(&hash))));
                }
                let cur = std::fs::read_to_string(&diag_path).ok()?;
                (prev_diag.as_deref() != Some(cur.as_str())).then_some(Ok(()))
            });
            match diag_res {
                Some(Ok(())) => {}
                Some(Err(e)) => return Err(e),
                None => return Err(format!("STAGING FAILED: testmap '{tm_name}' did not acknowledge spawns change (spawn-diag.json did not update)")),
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
                let receipt_path = tm.state_dir.join(ARKFIX_LOADED_JSON);
                atomic_copy(Path::new(artifact), &tm.arkfix_so)?;
                let (new_gen, _) = match wait_hotswap_receipt(&tm.state_dir, ARKFIX_LOADED_JSON, &hash, pid_before, arkfix_receipt_before.as_ref(), Duration::from_secs(10)) {
                    Ok(v) => v,
                    Err(e) => {
                        if !tm.is_running() {
                            let why = read_tail_crash_reason(&target.log_path);
                            let _ = block_artifact(&gdir, kind, &hash, &map, &format!("crashed staging arkfix hot-swap: {why}"), 0);
                            return Err(format!("STAGING CRASH: testmap '{tm_name}' crashed hot-swapping arkfix {} (blocked): {why}", short_hash(&hash)));
                        }
                        return Err(format!("STAGING FAILED: {e}"));
                    }
                };
                let rec = read_json_file(&receipt_path).unwrap_or_default();
                let loaded_ticks = rec["ticks"].as_u64().unwrap_or(0);
                let swap_ms = rec["swap_ms"].as_f64().unwrap_or(0.0);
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
                arkfix_restarted = true;
                atomic_copy(Path::new(artifact), &tm.arkfix_so)?;
                let _ = testmap::TestMapEntry::systemctl_user_cmd().args(["restart", &tm.unit]).stdin(Stdio::null()).status();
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

    let delta = read_log_from(&target.log_path, log_offset);
    let fatals = find_fatal_log_lines(&delta);
    if !fatals.is_empty() {
        let why = fatals.into_iter().take(3).collect::<Vec<_>>().join(" | ");
        let _ = block_artifact(&gdir, kind, &hash, &map, &format!("staging log errors: {why}"), 0);
        record_live_change(c, &by, &map, "stage_fail", &what_desc, &hash, "blocked", &why);
        return Err(format!("STAGING FAILED (hash {} BLOCKED): fatal/linker errors in staging log: {why}", short_hash(&hash)));
    }
    if !arkfix_restarted {
        let pid_after = testmap_pid_for_entry(&tm);
        if pid_before.is_some() && pid_after != pid_before {
            let why = format!("staging PID changed ({pid_before:?} -> {pid_after:?})");
            let _ = block_artifact(&gdir, kind, &hash, &map, &why, 0);
            record_live_change(c, &by, &map, "stage_fail", &what_desc, &hash, "blocked", &why);
            return Err(format!("STAGING FAILED (hash {} BLOCKED): {why}", short_hash(&hash)));
        }
    }
    let mut client_ping_ms: u64 = 0;
    match resolved_mode {
        ResolvedClientMode::Swarm => {
            let tp = Instant::now();
            let summary = match swarm_session.unwrap().finish() {
                Ok(s) => s,
                Err(why) => {
                    record_live_change(c, &by, &map, "stage_fail", &what_desc, &hash, "failed", &why);
                    return Err(format!("STAGING FAILED: {why}"));
                }
            };
            client_ping_ms = tp.elapsed().as_millis() as u64;
            println!(
                "[stage] arkswarm confirmed {}/{} bots InWorld (hs={:.1}ms, rtt={:.2}ms, {} repl bunches, {} actor ch)",
                summary.sustained_in_world,
                SWARM_STAGE_BOTS,
                summary.handshake_p50_ms,
                summary.ack_rtt_p50_ms,
                summary.replication_bunches,
                summary.peak_open_actor_channels
            );
        }
        ResolvedClientMode::Warm => {
            let players_after = check_tm_players().map_err(|e| format!("staging RCON died after applying change: {e}"))?;
            if players_after.is_empty() {
                let why = "connected client dropped during staging test";
                record_live_change(c, &by, &map, "stage_fail", &what_desc, &hash, "failed", why);
                return Err(format!("STAGING FAILED: {why}"));
            }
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
        }
        ResolvedClientMode::None => {}
    }

    let pass = PassRecord {
        kind: kind.to_string(),
        map: map.clone(),
        hash: hash.clone(),
        mod_id: mod_id_opt,
        client_connected: !matches!(resolved_mode, ResolvedClientMode::None),
        save_copied: true,
        testmap: tm.name.clone(),
        passed_at: now_unix(),
        by: by.clone(),
        detail: detail.clone(),
        client_kind: resolved_mode.as_client_kind().to_string(),
    };
    let path = record_pass(&gdir, &pass)?;
    record_live_change(c, &by, &map, "stage_pass", &what_desc, &hash, "passed", &detail);
    let total_ms = t_stage_start.elapsed().as_millis() as u64;
    println!("[stage] timing: load={load_ms}ms soak={soak_ms}ms client_ping={client_ping_ms}ms total={total_ms}ms");
    println!("[stage] PASS recorded: {} ({})", path.display(), short_hash(&hash));
    Ok(())
}

/// Finds a running resident staging testmap (preferring `stage-theisland`, then any target map's
/// `stage-<map>`, then any running `stage-*` testmap initialized from a cluster save).
fn find_running_staging_testmap(
    c: &Config,
    target_maps: &[String],
) -> Result<(testmap::TestMapEntry, String), String> {
    let mut candidates: Vec<&str> = Vec::new();
    if target_maps.iter().any(|m| m == "TheIsland") {
        candidates.push("TheIsland");
    }
    for m in target_maps {
        if !candidates.contains(&m.as_str()) {
            candidates.push(m.as_str());
        }
    }
    if !candidates.contains(&"TheIsland") {
        candidates.push("TheIsland");
    }

    for map in candidates {
        let tm_name = resolve_stage_testmap_name(&c.ark_dir, map, None);
        if let Some(tm) = testmap::find(&c.ark_dir, &tm_name)
            && tm.is_running()
            && tm.source_save_map.as_deref() == Some(map)
        {
            return Ok((tm, map.to_string()));
        }
    }

    let reg = testmap::load_registry(&c.ark_dir);
    for tm in reg.maps.values() {
        if tm.name.starts_with("stage-")
            && tm.is_running()
            && let Some(src_map) = tm.source_save_map.clone()
        {
            return Ok((tm.clone(), src_map));
        }
    }

    let hint_map = target_maps.first().map(String::as_str).unwrap_or("TheIsland");
    Err(format!(
        "no resident staging testmap (e.g. stage-theisland) is running. Start it with: ark staging up --map {hint_map}"
    ))
}

/// Programmatic one-click mod staging used by the panel (`PUT /api/settings`):
/// verifies an unpacked Workshop mod on the resident staging testmap (`stage-theisland` or any
/// running `stage-*` copy) with a connected warm client or `arkswarm` UDP bots (~2-4 s),
/// fails closed (and blocks known crashers) on any crash/fatal/handshake failure, and records
/// valid `PassRecord`s for the staging map and every requested `target_maps`.
pub fn stage_mod_live(
    c: &Config,
    mod_id: &str,
    target_maps: &[String],
    by: &str,
) -> Result<PassRecord, String> {
    if !config::valid_mod_id(mod_id) {
        return Err(format!("invalid mod id '{mod_id}'"));
    }
    let mods_dir = c.server_dir().join("ShooterGame/Content/Mods");
    let hash = hash_mod(&mods_dir, mod_id)?;
    let gdir = c.gate_dir();
    if let Some(blk) = check_blocked(&gdir, &hash) {
        return Err(format!(
            "REFUSED: mod {mod_id} ({}) is already BLOCKED (crashed {} after {}s: {}). Fix the mod before re-staging.",
            short_hash(&hash),
            blk.map,
            blk.crash_uptime_s,
            blk.reason
        ));
    }

    let (tm, stage_map) = find_running_staging_testmap(c, target_maps)?;
    let target = wait::target_from_testmap(c, &tm);
    let resolved_client_dir = discover_warm_client_dir(&c.ark_dir, &tm.name);
    let warm_players = check_warm_or_rcon_players(c, &tm, None).unwrap_or_default();
    let swarm_bin = find_arkswarm_bin(&c.ark_dir);
    let resolved_mode = if !warm_players.is_empty() {
        ResolvedClientMode::Warm
    } else if swarm_bin.is_some() {
        ResolvedClientMode::Swarm
    } else {
        return Err(format!(
            "auto-staging mod {mod_id} requires either a warm client connected to '{}' or arkswarm (/srv/ark/bin/arkswarm)",
            tm.name
        ));
    };

    let t_stage_start = Instant::now();
    let log_offset = std::fs::metadata(&target.log_path).map(|m| m.len()).unwrap_or(0);
    let pid_before = testmap_pid_for_entry(&tm);
    let supports_hotswap = target_supports_hotswap(&tm.state_dir, pid_before);
    let what_desc = format!("auto-stage mod {mod_id}");

    // Mount or reload the mod on the resident staging testmap.
    let t_load0 = Instant::now();
    let live_mods_path = tm.state_dir.join(LIVE_MODS_TXT);
    let mut list: Vec<String> = std::fs::read_to_string(&live_mods_path)
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    let already_listed = list.iter().any(|x| x == mod_id);
    if !already_listed {
        list.push(mod_id.to_string());
    }
    atomic_write(&live_mods_path, &format!("{}\n", list.join("\n")))?;
    let reload_id = if already_listed {
        let rid = format!("r-{}-{}", std::process::id(), now_unix());
        let _ = atomic_write(&tm.state_dir.join(LIVE_MOD_RELOAD_REQ), &format!("{rid}\n"));
        Some(rid)
    } else {
        None
    };

    let watch_files = if reload_id.is_some() { [LIVE_MOD_RELOAD_RES] } else { [LIVE_MODS_JSON] };
    let mount_res = wait_until_in_dir(&tm.state_dir, &watch_files, Duration::from_secs(60), || {
        if !tm.is_running() {
            let why = read_tail_crash_reason(&target.log_path);
            let _ = block_artifact(&gdir, "mod", &hash, &stage_map, &format!("crashed auto-staging mod {mod_id}: {why}"), 0);
            return Some(Err(format!(
                "STAGING CRASH: '{}' died mounting mod {mod_id} (hash {} BLOCKED): {why}",
                tm.name,
                short_hash(&hash)
            )));
        }
        let delta = read_log_from(&target.log_path, log_offset);
        let fatals = find_fatal_log_lines(&delta);
        if !fatals.is_empty() {
            let why = fatals.into_iter().take(3).collect::<Vec<_>>().join(" | ");
            let _ = block_artifact(&gdir, "mod", &hash, &stage_map, &format!("fatal error auto-staging mod {mod_id}: {why}"), 0);
            return Some(Err(format!(
                "STAGING FAILED: fatal log error mounting mod {mod_id} (hash {} BLOCKED): {why}",
                short_hash(&hash)
            )));
        }
        if let Some(ref rid) = reload_id {
            if let Some(rv) = read_json_file(&tm.state_dir.join(LIVE_MOD_RELOAD_RES))
                && rv["id"].as_str() == Some(rid.as_str())
            {
                return if rv["ok"].as_bool() == Some(true) {
                    Some(Ok(()))
                } else {
                    let why = rv["error"].as_str().unwrap_or("live mod reload failed");
                    Some(Err(format!("STAGING FAILED: mod {mod_id} reload failed ({why})")))
                };
            }
        } else if let Some(v) = read_json_file(&tm.state_dir.join(LIVE_MODS_JSON)) {
            let phase = v["phase"].as_str().unwrap_or("");
            let has_mod = v["mods"].as_array().is_some_and(|a| a.iter().any(|x| x.as_str() == Some(mod_id)));
            if has_mod && phase == "done" {
                return Some(Ok(()));
            }
            if matches!(phase, "failed" | "blocked" | "gate_refused") {
                let why = v["why"].as_str().unwrap_or("live mount failed");
                return Some(Err(format!("STAGING FAILED: mod {mod_id} live-mount phase={phase} ({why})")));
            }
        }
        None
    });
    match mount_res {
        Some(Ok(())) => {}
        Some(Err(e)) => {
            record_live_change(c, by, &stage_map, "stage_fail", &what_desc, &hash, "failed", &e);
            return Err(e);
        }
        None => {
            let e = format!("STAGING FAILED: timed out waiting for mod {mod_id} to mount on '{}'", tm.name);
            record_live_change(c, by, &stage_map, "stage_fail", &what_desc, &hash, "failed", &e);
            return Err(e);
        }
    }
    let load_ms = t_load0.elapsed().as_millis() as u64;

    let soak_secs: u64 = 2;
    let swarm_session = if matches!(resolved_mode, ResolvedClientMode::Swarm) {
        let bin = swarm_bin.as_ref().ok_or("arkswarm binary disappeared")?;
        let mut s = SwarmSession::start(bin, &tm, &stage_map, SWARM_STAGE_BOTS)?;
        // After the mount: bots that join now prove the server still takes new players.
        if let Err(why) = s.wait_in_world() {
            let e = format!("STAGING FAILED: {why}");
            record_live_change(c, by, &stage_map, "stage_fail", &what_desc, &hash, "failed", &e);
            return Err(e);
        }
        Some(s)
    } else {
        None
    };

    let pre_ticks = if supports_hotswap {
        ping_arkfix(&tm.state_dir, Duration::from_secs(2)).and_then(|v| v["ticks"].as_u64())
    } else {
        None
    };
    let pending_ping_id = if matches!(resolved_mode, ResolvedClientMode::Warm) {
        resolved_client_dir.as_ref().and_then(|d| send_warm_client_ping(d).ok())
    } else {
        None
    };

    let deadline = Instant::now() + Duration::from_secs(soak_secs);
    let log_watch = target.log_path.parent().and_then(DirWatch::open);
    while Instant::now() < deadline {
        if !tm.is_running() {
            let why = read_tail_crash_reason(&target.log_path);
            let _ = block_artifact(&gdir, "mod", &hash, &stage_map, &format!("crashed during mod {mod_id} soak: {why}"), 0);
            let e = format!("STAGING CRASH: '{}' died during mod {mod_id} soak (hash {} BLOCKED): {why}", tm.name, short_hash(&hash));
            record_live_change(c, by, &stage_map, "stage_fail", &what_desc, &hash, "blocked", &e);
            return Err(e);
        }
        let delta = read_log_from(&target.log_path, log_offset);
        let fatals = find_fatal_log_lines(&delta);
        if !fatals.is_empty() {
            let why = fatals.into_iter().take(3).collect::<Vec<_>>().join(" | ");
            let _ = block_artifact(&gdir, "mod", &hash, &stage_map, &format!("fatal error during mod {mod_id} soak: {why}"), 0);
            let e = format!("STAGING FAILED: fatal log error during mod {mod_id} soak (hash {} BLOCKED): {why}", short_hash(&hash));
            record_live_change(c, by, &stage_map, "stage_fail", &what_desc, &hash, "blocked", &e);
            return Err(e);
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            break;
        }
        if let Some(ref w) = log_watch {
            let _ = w.poll_names(rem.min(Duration::from_millis(250)));
        } else {
            std::thread::sleep(rem.min(Duration::from_millis(50)));
        }
    }

    if let Some(t0) = pre_ticks {
        let ping = ping_arkfix(&tm.state_dir, Duration::from_secs(3))
            .ok_or_else(|| "STAGING FAILED: server stopped answering ping after mod mount".to_string())?;
        let t1 = ping["ticks"].as_u64().unwrap_or(0);
        if t1 <= t0 {
            let e = format!("STAGING FAILED: server tick counter did not advance after mod mount ({t0} -> {t1})");
            record_live_change(c, by, &stage_map, "stage_fail", &what_desc, &hash, "failed", &e);
            return Err(e);
        }
    }

    let delta = read_log_from(&target.log_path, log_offset);
    let fatals = find_fatal_log_lines(&delta);
    if !fatals.is_empty() {
        let why = fatals.into_iter().take(3).collect::<Vec<_>>().join(" | ");
        let _ = block_artifact(&gdir, "mod", &hash, &stage_map, &format!("staging log errors: {why}"), 0);
        record_live_change(c, by, &stage_map, "stage_fail", &what_desc, &hash, "blocked", &why);
        return Err(format!("STAGING FAILED (hash {} BLOCKED): fatal/linker errors in staging log: {why}", short_hash(&hash)));
    }
    let pid_after = testmap_pid_for_entry(&tm);
    if pid_before.is_some() && pid_after != pid_before {
        let why = format!("staging PID changed ({pid_before:?} -> {pid_after:?})");
        let _ = block_artifact(&gdir, "mod", &hash, &stage_map, &why, 0);
        record_live_change(c, by, &stage_map, "stage_fail", &what_desc, &hash, "blocked", &why);
        return Err(format!("STAGING FAILED (hash {} BLOCKED): {why}", short_hash(&hash)));
    }

    let client_note = match resolved_mode {
        ResolvedClientMode::Swarm => {
            let summary = match swarm_session.unwrap().finish() {
                Ok(s) => s,
                Err(why) => {
                    record_live_change(c, by, &stage_map, "stage_fail", &what_desc, &hash, "failed", &why);
                    return Err(format!("STAGING FAILED: {why}"));
                }
            };
            format!(
                "arkswarm {}/{} bots ({} repl bunches, {} actor ch)",
                summary.sustained_in_world, SWARM_STAGE_BOTS, summary.replication_bunches, summary.peak_open_actor_channels
            )
        }
        ResolvedClientMode::Warm => {
            let players_after = check_warm_or_rcon_players(c, &tm, None)
                .map_err(|e| format!("staging RCON died after mod mount: {e}"))?;
            if players_after.is_empty() {
                let why = "connected client dropped during auto-staging";
                record_live_change(c, by, &stage_map, "stage_fail", &what_desc, &hash, "failed", why);
                return Err(format!("STAGING FAILED: {why}"));
            }
            if let Some(ref cdir) = resolved_client_dir {
                let ping_id = match pending_ping_id {
                    Some(id) => id,
                    None => send_warm_client_ping(cdir)?,
                };
                let res = wait_warm_client_ping(cdir, &ping_id, Duration::from_secs(5))?;
                if res["ok"].as_bool() != Some(true)
                    || res["connected"].as_bool() != Some(true)
                    || res["in_body"].as_bool() != Some(true)
                {
                    let why = format!(
                        "warm client unhealthy after mod mount (connected={}, in_body={})",
                        res["connected"], res["in_body"]
                    );
                    record_live_change(c, by, &stage_map, "stage_fail", &what_desc, &hash, "failed", &why);
                    return Err(format!("STAGING FAILED: {why}"));
                }
            }
            "warm client in_body=true".to_string()
        }
        ResolvedClientMode::None => unreachable!(),
    };

    let total_ms = t_stage_start.elapsed().as_millis() as u64;
    let detail = format!(
        "auto-staged mod {mod_id} ({}) on {} ({load_ms}ms mount, {total_ms}ms total, {client_note})",
        short_hash(&hash),
        tm.name
    );
    let primary_pass = PassRecord {
        kind: "mod".into(),
        map: stage_map.clone(),
        hash: hash.clone(),
        mod_id: Some(mod_id.to_string()),
        client_connected: true,
        save_copied: true,
        testmap: tm.name.clone(),
        passed_at: now_unix(),
        by: by.to_string(),
        detail: detail.clone(),
        client_kind: resolved_mode.as_client_kind().to_string(),
    };
    record_pass(&gdir, &primary_pass)?;
    for m in target_maps {
        if m != &stage_map {
            let mut per_map = primary_pass.clone();
            per_map.map = m.clone();
            record_pass(&gdir, &per_map)?;
        }
    }
    record_live_change(c, by, &stage_map, "stage_pass", &what_desc, &hash, "passed", &detail);
    Ok(primary_pass)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_all_skips_builds_that_already_passed() {
        let g = std::env::temp_dir().join(format!("ark-stage-all-{}-{}", std::process::id(), now_unix()));
        let _ = std::fs::remove_dir_all(&g);
        std::fs::create_dir_all(&g).unwrap();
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
                client_kind: "swarm".into(),
            },
        )
        .unwrap();
        let todo = stage_all_todo(&g, &libs).unwrap();
        assert_eq!(todo.iter().map(|t| t.0.as_str()).collect::<Vec<_>>(), vec!["arkfix"]);
        block_artifact(&g, "arkfix", &todo[0].2, "Gen2", "crashed", 3).unwrap();
        assert!(stage_all_todo(&g, &libs).unwrap_err().contains("BLOCKED"));
        let _ = std::fs::remove_dir_all(&g);
    }

    #[test]
    fn stage_client_mode_selects_swarm_for_libs_with_warm_fallback_and_forces_warm_for_mods() {
        assert_eq!(StageClientMode::parse("swarm").unwrap(), StageClientMode::Swarm);
        assert_eq!(StageClientMode::parse("warm").unwrap(), StageClientMode::Warm);
        assert_eq!(StageClientMode::parse("none").unwrap(), StageClientMode::None);
        assert!(StageClientMode::parse("bogus").is_err());

        // Auto prefers swarm for server libs when binary is installed, falls back cleanly to warm when absent.
        assert_eq!(select_client_mode(StageClientMode::Auto, "arkfix", true), Ok(ResolvedClientMode::Swarm));
        assert_eq!(select_client_mode(StageClientMode::Auto, "livemods", true), Ok(ResolvedClientMode::Swarm));
        assert_eq!(select_client_mode(StageClientMode::Auto, "arkfix", false), Ok(ResolvedClientMode::Warm));
        assert_eq!(select_client_mode(StageClientMode::Auto, "livemods", false), Ok(ResolvedClientMode::Warm));

        // Data mods ALWAYS require real ShooterGame.exe (Warm) even if arkswarm is installed.
        assert_eq!(select_client_mode(StageClientMode::Auto, "mod", true), Ok(ResolvedClientMode::Warm));
        assert!(select_client_mode(StageClientMode::Swarm, "mod", true).unwrap_err().contains("uasset"));

        // Explicit --client-mode swarm without binary fails clearly.
        assert!(select_client_mode(StageClientMode::Swarm, "arkfix", false).is_err());
        assert_eq!(select_client_mode(StageClientMode::None, "arkfix", true), Ok(ResolvedClientMode::None));
    }

    #[test]
    fn arkswarm_report_validation_checks_in_world_and_actor_replication() {
        let ok = serde_json::json!({
            "stats": {
                "target_bots": 2,
                "connected_in_world": 2,
                "sustained_in_world": 2,
                "failed_bots": 0,
                "closed_early_bots": 0,
                "total_replication_bunches": 148,
                "peak_open_actor_channels": 24,
                "handshake_in_world_ms": { "p50": 42.5 },
                "ack_rtt_ms": { "p50": 1.15 },
                "failure_reasons": {}
            }
        });
        let s = validate_arkswarm_report(&ok, 2).unwrap();
        assert_eq!(s.sustained_in_world, 2);
        assert_eq!(s.replication_bunches, 148);
        assert_eq!(s.peak_open_actor_channels, 24);

        let no_repl = serde_json::json!({
            "stats": {
                "sustained_in_world": 2,
                "failed_bots": 0,
                "closed_early_bots": 0,
                "total_replication_bunches": 0,
                "peak_open_actor_channels": 0,
                "failure_reasons": {}
            }
        });
        assert!(validate_arkswarm_report(&no_repl, 2).unwrap_err().contains("replication"));

        let dropped = serde_json::json!({
            "stats": {
                "sustained_in_world": 1,
                "failed_bots": 1,
                "closed_early_bots": 0,
                "total_replication_bunches": 50,
                "peak_open_actor_channels": 10,
                "failure_reasons": { "handshake timeout": 1 }
            }
        });
        let err = validate_arkswarm_report(&dropped, 2).unwrap_err();
        assert!(err.contains("handshake timeout"), "{err}");
        assert!(!err.contains("own no DLC"), "{err}");

        // Dec 13 2026: Extinction's staging copy refused both bots at login.
        let dlc = serde_json::json!({
            "stats": {
                "sustained_in_world": 0,
                "failed_bots": 2,
                "closed_early_bots": 0,
                "failure_reasons": { "NMT_Failure: You don't own this DLC.": 2 }
            }
        });
        let err = validate_arkswarm_report(&dlc, 2).unwrap_err();
        assert!(err.contains("--stage-map TheIsland"), "{err}");
    }
}
