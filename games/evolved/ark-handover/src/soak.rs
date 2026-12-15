//! Live multi-round `ark-server <-> ark-server` port-swap + save-handoff soak harness (`src/soak.rs`).
//!
//! Spawns real OS child processes (`arkhandover node`) on identical `(game_port, query_port,
//! rcon_port)` across `N` consecutive handover rounds (default 10) using real `.ark` v9 +
//! `.arkprofile` + `.arktribe` + active Workshop mods:
//! - Measures `standby_boot_ms`, `save_ms`, `verify_ms`, `socket_release_ms`, `resume_ms`,
//!   `a2s_cutover_ms`, total `swap_ms`, and `rss_mb` per round.
//! - Verifies real UDP Steam A2S `OWNINGID` cutover and `MOD0_s..MOD<n>_s` advertisement + real
//!   TCP Source RCON responsiveness on every round.
//! - Verifies 0 lost actors, dinos, structures, items, inventories, profiles, and tribes via
//!   `ark-save` structural diff before releasing the outgoing server AND again after the new
//!   server goes live.
//! - Executes a live mid-soak fault-injected fail-closed rollback proof (injecting a dropped dino
//!   into the staged handoff save, confirming the verifier fails closed, the standby aborts cleanly,
//!   and the outgoing server remains live on the exact same ports with its original `OWNINGID`).

use crate::gate::{
    A2sProbeResult, HANDOVER_SAVE_DONE, HANDOVER_SAVE_REQ, HANDOVER_THAW_REQ,
    HandoverDirection, HandoverLock, RELEASE_SOCKETS_REQ, SOCKETS_RELEASED, StandbyGate,
    StandbyMode, StandbyRequest, query_a2s_owning_id, wait_for_owning_id_cutover,
};
use crate::handoff::{
    FaultInjection, HandoffPolicy, SaveCensus, census_from_save, stage_handoff_bundle,
    verify_handoff_files,
};
use crate::atomic_write_str;
use ark_native_diag::json::JsonObj;
use ark_server_net::rcon::rcon_client_command;
use std::net::{SocketAddr, TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const BASE_STEAM_ID: u64 = 90200010000000000;

/// Configuration for a live multi-round handover soak.
#[derive(Clone, Debug)]
pub struct SoakConfig {
    pub rounds: usize,
    pub map_name: String,
    pub save_file: PathBuf,
    pub save_dir: Option<PathBuf>,
    pub content_dir: Option<PathBuf>,
    pub config_dir: Option<PathBuf>,
    pub active_mods: Vec<u64>,
    pub work_dir: PathBuf,
    pub bind_ip: String,
    pub port: u16,
    pub query_port: u16,
    pub rcon_port: u16,
    pub rcon_password: String,
    /// Inject a live fault-injection rollback test after this completed round (e.g. `Some(5)`).
    pub inject_fault_after_round: Option<usize>,
    pub fault_kind: FaultInjection,
    pub self_exe: PathBuf,
}

/// Metrics captured for one clean handover round.
#[derive(Clone, Debug)]
pub struct RoundMetrics {
    pub round: usize,
    pub old_pid: u32,
    pub new_pid: u32,
    pub old_owning_id: u64,
    pub new_owning_id: u64,
    pub standby_boot_ms: f64,
    pub save_ms: f64,
    pub pre_verify_ms: f64,
    pub socket_release_ms: f64,
    pub resume_ms: f64,
    pub a2s_cutover_ms: f64,
    pub total_swap_ms: f64,
    pub post_verify_ms: f64,
    pub standby_rss_mb: f64,
    pub live_rss_mb: f64,
    pub mods_advertised: usize,
    pub objects: usize,
    pub dinos: usize,
    pub structures: usize,
    pub items: usize,
    pub inventories: usize,
    pub profiles: usize,
    pub tribes: usize,
    pub byte_identical: bool,
    pub lost_total: usize,
}

impl RoundMetrics {
    pub fn to_json(&self) -> String {
        let mut o = JsonObj::new();
        o.u64("round", self.round as u64)
            .u64("old_pid", u64::from(self.old_pid))
            .u64("new_pid", u64::from(self.new_pid))
            .str("old_owning_id", &self.old_owning_id.to_string())
            .str("new_owning_id", &self.new_owning_id.to_string())
            .f64("standby_boot_ms", r2(self.standby_boot_ms))
            .f64("save_ms", r2(self.save_ms))
            .f64("pre_verify_ms", r2(self.pre_verify_ms))
            .f64("socket_release_ms", r2(self.socket_release_ms))
            .f64("resume_ms", r2(self.resume_ms))
            .f64("a2s_cutover_ms", r2(self.a2s_cutover_ms))
            .f64("total_swap_ms", r2(self.total_swap_ms))
            .f64("post_verify_ms", r2(self.post_verify_ms))
            .f64("standby_rss_mb", r2(self.standby_rss_mb))
            .f64("live_rss_mb", r2(self.live_rss_mb))
            .u64("mods_advertised", self.mods_advertised as u64)
            .u64("objects", self.objects as u64)
            .u64("dinos", self.dinos as u64)
            .u64("structures", self.structures as u64)
            .u64("items", self.items as u64)
            .u64("inventories", self.inventories as u64)
            .u64("profiles", self.profiles as u64)
            .u64("tribes", self.tribes as u64)
            .bool("byte_identical", self.byte_identical)
            .u64("lost_total", self.lost_total as u64);
        o.finish()
    }
}

/// Proof record for the live mid-soak injected-fault fail-closed rollback test.
#[derive(Clone, Debug)]
pub struct RollbackProof {
    pub after_round: usize,
    pub injected_fault: String,
    pub violations: Vec<String>,
    pub standby_pid: u32,
    pub standby_aborted_cleanly: bool,
    pub outgoing_pid_preserved: u32,
    pub outgoing_owning_id_preserved: u64,
    pub rollback_ms: f64,
    pub passed: bool,
}

impl RollbackProof {
    pub fn to_json(&self) -> String {
        let mut o = JsonObj::new();
        o.u64("after_round", self.after_round as u64)
            .str("injected_fault", &self.injected_fault)
            .u64("violation_count", self.violations.len() as u64)
            .str("first_violation", self.violations.first().map(String::as_str).unwrap_or(""))
            .u64("standby_pid", u64::from(self.standby_pid))
            .bool("standby_aborted_cleanly", self.standby_aborted_cleanly)
            .u64("outgoing_pid_preserved", u64::from(self.outgoing_pid_preserved))
            .str("outgoing_owning_id_preserved", &self.outgoing_owning_id_preserved.to_string())
            .f64("rollback_ms", r2(self.rollback_ms))
            .bool("passed", self.passed);
        o.finish()
    }
}

/// Complete report returned by [`run_live_soak`].
#[derive(Clone, Debug)]
pub struct SoakSummary {
    pub passed: bool,
    pub rounds_requested: usize,
    pub rounds_completed: usize,
    pub port: u16,
    pub query_port: u16,
    pub rcon_port: u16,
    pub active_mods: Vec<u64>,
    pub baseline: SaveCensus,
    pub rounds: Vec<RoundMetrics>,
    pub rollback: Option<RollbackProof>,
    pub mean_standby_boot_ms: f64,
    pub max_standby_boot_ms: f64,
    pub mean_swap_ms: f64,
    pub max_swap_ms: f64,
    pub mean_resume_ms: f64,
    pub max_rss_mb: f64,
    pub total_lost_entities: usize,
    pub total_elapsed_ms: f64,
}

impl SoakSummary {
    pub fn to_json(&self) -> String {
        let rounds_json: Vec<String> = self.rounds.iter().map(RoundMetrics::to_json).collect();
        let mut o = JsonObj::new();
        o.bool("passed", self.passed)
            .u64("rounds_requested", self.rounds_requested as u64)
            .u64("rounds_completed", self.rounds_completed as u64)
            .u64("port", u64::from(self.port))
            .u64("query_port", u64::from(self.query_port))
            .u64("rcon_port", u64::from(self.rcon_port))
            .u64("active_mods_count", self.active_mods.len() as u64)
            .raw("baseline", &self.baseline.to_json())
            .f64("mean_standby_boot_ms", r2(self.mean_standby_boot_ms))
            .f64("max_standby_boot_ms", r2(self.max_standby_boot_ms))
            .f64("mean_swap_ms", r2(self.mean_swap_ms))
            .f64("max_swap_ms", r2(self.max_swap_ms))
            .f64("mean_resume_ms", r2(self.mean_resume_ms))
            .f64("max_rss_mb", r2(self.max_rss_mb))
            .u64("total_lost_entities", self.total_lost_entities as u64)
            .f64("total_elapsed_ms", r2(self.total_elapsed_ms))
            .raw("rounds", &format!("[{}]", rounds_json.join(",")));
        if let Some(ref rb) = self.rollback {
            o.raw("rollback_proof", &rb.to_json());
        }
        format!("{}\n", o.finish())
    }
}

struct ChildGuard {
    child: Option<Child>,
}

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    fn pid(&self) -> u32 {
        self.child.as_ref().map_or(0, Child::id)
    }

    fn wait_exit(&mut self, timeout: Duration) -> Result<bool, String> {
        let Some(ref mut ch) = self.child else {
            return Ok(true);
        };
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            match ch.try_wait() {
                Ok(Some(status)) => {
                    self.child = None;
                    return Ok(status.success());
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                Err(e) => return Err(format!("wait child: {e}")),
            }
        }
        let _ = ch.kill();
        let _ = ch.wait();
        self.child = None;
        Ok(false)
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut ch) = self.child.take() {
            let _ = ch.kill();
            let _ = ch.wait();
        }
    }
}

/// Runs the complete N-round live multi-process handover soak + fail-closed rollback proof.
pub fn run_live_soak(mut cfg: SoakConfig) -> Result<SoakSummary, String> {
    let t_total = Instant::now();
    std::fs::create_dir_all(&cfg.work_dir)
        .map_err(|e| format!("create work dir {}: {e}", cfg.work_dir.display()))?;

    // Resolve ephemeral non-colliding ports if 0 was requested.
    if cfg.port == 0 {
        cfg.port = pick_free_udp_port(&cfg.bind_ip)?;
    }
    if cfg.query_port == 0 {
        cfg.query_port = pick_free_udp_port(&cfg.bind_ip)?;
    }
    if cfg.rcon_port == 0 {
        cfg.rcon_port = pick_free_tcp_port(&cfg.bind_ip)?;
    }

    let src_save_dir = cfg
        .save_dir
        .clone()
        .or_else(|| cfg.save_file.parent().map(PathBuf::from));
    let ark_fname = cfg
        .save_file
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("TheIsland.ark")
        .to_string();

    // Stage immutable baseline save + profiles + tribes into `work_dir/baseline/`.
    let baseline_dir = cfg.work_dir.join("baseline");
    let _ = std::fs::remove_dir_all(&baseline_dir);
    let baseline_bundle = stage_handoff_bundle(
        &cfg.save_file,
        src_save_dir.as_deref(),
        &baseline_dir,
        &ark_fname,
        FaultInjection::None,
    )?;
    let baseline_bytes = std::fs::read(&baseline_bundle.save_path)
        .map_err(|e| format!("read baseline save: {e}"))?;
    let baseline_save = ark_save::read(&baseline_bytes)?;
    let baseline = census_from_save(&baseline_bytes, &baseline_save, Some(&baseline_dir))?;
    drop(baseline_save);
    drop(baseline_bytes);

    let query_addr: SocketAddr = format!("{}:{}", cfg.bind_ip, cfg.query_port)
        .parse()
        .map_err(|e| format!("parse query_addr: {e}"))?;
    let rcon_addr: SocketAddr = format!("{}:{}", cfg.bind_ip, cfg.rcon_port)
        .parse()
        .map_err(|e| format!("parse rcon_addr: {e}"))?;

    // Launch initial active node #0.
    let mut current_steam_id = BASE_STEAM_ID;
    let mut current_ctrl_dir = cfg.work_dir.join("ctrl_0");
    let _ = std::fs::remove_dir_all(&current_ctrl_dir);
    std::fs::create_dir_all(&current_ctrl_dir)
        .map_err(|e| format!("create ctrl_0: {e}"))?;

    let mut active = ChildGuard::new(spawn_node_child(
        &cfg,
        current_steam_id,
        &baseline_bundle.save_path,
        &baseline_dir,
        &current_ctrl_dir,
        None,
    )?);

    // Wait for initial active node #0 to answer A2S and RCON.
    let (_, _) = wait_for_owning_id_cutover(
        query_addr,
        0,
        Some(current_steam_id),
        Duration::from_secs(60),
    )?;
    // RCON may lag the A2S cutover under heavy parallel load: poll instead of one shot.
    wait_for_rcon_reply(
        rcon_addr,
        &cfg.rcon_password,
        "ServerStatus",
        &[format!("owning_id={current_steam_id}")],
        Duration::from_secs(10),
    )?;

    let mut round_metrics = Vec::with_capacity(cfg.rounds);
    let mut rollback_proof: Option<RollbackProof> = None;

    for round in 1..=cfg.rounds {
        // Run mid-soak live injected-fault fail-closed rollback proof if scheduled before this round!
        if cfg.inject_fault_after_round == Some(round - 1) {
            let rb = run_injected_fault_rollback(
                &cfg,
                round - 1,
                active.pid(),
                current_steam_id,
                &current_ctrl_dir,
                &baseline_bundle.save_path,
                &baseline_dir,
                &ark_fname,
                query_addr,
                rcon_addr,
            )?;
            if !rb.passed {
                return Err(format!("fail-closed rollback proof failed: {rb:?}"));
            }
            rollback_proof = Some(rb);
        }

        let old_pid = active.pid();
        let old_owning_id = current_steam_id;
        let next_steam_id = BASE_STEAM_ID + round as u64;

        let hdir = cfg.work_dir.join(format!("hdir_r{round}"));
        let _ = std::fs::remove_dir_all(&hdir);
        let _lock = HandoverLock::acquire(&hdir, &cfg.map_name)?;
        let mut gate = StandbyGate::new(&hdir);

        let next_ctrl_dir = cfg.work_dir.join(format!("ctrl_{round}"));
        let _ = std::fs::remove_dir_all(&next_ctrl_dir);
        std::fs::create_dir_all(&next_ctrl_dir)
            .map_err(|e| format!("create ctrl_{round}: {e}"))?;

        let pre_export_dir = cfg.work_dir.join(format!("export_r{round}"));
        let _ = std::fs::remove_dir_all(&pre_export_dir);
        std::fs::create_dir_all(&pre_export_dir)
            .map_err(|e| format!("create export_r{round}: {e}"))?;
        let pre_export_ark = pre_export_dir.join(&ark_fname);

        // 1. Write `standby.req` + `request` and spawn standby process in background.
        let req = StandbyRequest {
            direction: HandoverDirection::RustToRust,
            mode: StandbyMode::Tick,
            map_name: cfg.map_name.clone(),
            warm_save: Some(baseline_bundle.save_path.clone()),
            delta_save: None,
            full_save: Some(pre_export_ark.clone()),
            save_dir: Some(baseline_dir.clone()),
            port: cfg.port,
            query_port: cfg.query_port,
            rcon_port: Some(cfg.rcon_port),
            active_mods: cfg.active_mods.clone(),
            expected_old_owning_id: Some(old_owning_id),
            requested_steam_id: Some(next_steam_id),
            requested_at_unix_ms: crate::now_unix_ms(),
        };
        gate.write_standby_request(&req)?;

        let mut standby = ChildGuard::new(spawn_node_child(
            &cfg,
            next_steam_id,
            &baseline_bundle.save_path,
            &baseline_dir,
            &next_ctrl_dir,
            Some(&hdir),
        )?);

        // 2. Wait for standby `ready` JSON (while outgoing server stays live on ports!).
        let ready = gate.wait_for_ready(Duration::from_secs(60))?;
        if ready.pid == old_pid || ready.steam_id != next_steam_id {
            gate.signal_abort("standby identity mismatch")?;
            let _ = standby.wait_exit(Duration::from_secs(5));
            return Err(format!(
                "round {round}: unexpected ready identity pid={} (old={old_pid}) steam_id={} (want={next_steam_id})",
                ready.pid, ready.steam_id
            ));
        }

        // 3. Freeze outgoing server & export fresh `.ark` v9 + `.arkprofile` + `.arktribe`.
        let t_save = Instant::now();
        request_node_save(&current_ctrl_dir, &format!("r{round}-pre"), &pre_export_ark, &pre_export_dir)?;
        let save_ms = t_save.elapsed().as_secs_f64() * 1_000.0;

        // 4. Verify 0-loss integrity via `ark-save` structural diff BEFORE releasing outgoing server!
        let pre_rep = verify_handoff_files(
            &baseline_bundle.save_path,
            &pre_export_ark,
            Some(&baseline_dir),
            Some(&pre_export_dir),
            HandoffPolicy::StrictByteIdentical,
        )?;
        if !pre_rep.passed {
            let reason = pre_rep.violations.join("; ");
            gate.signal_abort(&reason)?;
            let _ = standby.wait_exit(Duration::from_secs(5));
            let _ = atomic_write_str(&current_ctrl_dir.join(HANDOVER_THAW_REQ), "thaw\n");
            return Err(format!("round {round} pre-swap integrity failed (aborted): {reason}"));
        }

        // 5. Cutover: release outgoing sockets -> signal `go` -> wait `live` + A2S OWNINGID flip + RCON!
        let t_swap = Instant::now();
        let t_rel = Instant::now();
        request_socket_release(&current_ctrl_dir, Duration::from_secs(10))?;
        let socket_release_ms = t_rel.elapsed().as_secs_f64() * 1_000.0;

        gate.signal_go(Some(&pre_export_ark), Some(&pre_export_dir))?;
        let live = gate.wait_for_live(Duration::from_secs(30))?;

        let (a2s_after, a2s_cutover_ms) = wait_for_owning_id_cutover(
            query_addr,
            old_owning_id,
            Some(next_steam_id),
            Duration::from_secs(15),
        )?;

        // Post-swap RCON may lag the A2S cutover under heavy parallel load: poll both commands.
        wait_for_rcon_reply(
            rcon_addr,
            &cfg.rcon_password,
            "ServerStatus",
            &[format!("owning_id={next_steam_id}")],
            Duration::from_secs(10),
        )?;
        wait_for_rcon_reply(
            rcon_addr,
            &cfg.rcon_password,
            "ListPlayers",
            &[],
            Duration::from_secs(10),
        )?;
        let total_swap_ms = t_swap.elapsed().as_secs_f64() * 1_000.0;

        // Reap old outgoing process cleanly.
        let _ = active.wait_exit(Duration::from_secs(5));

        // 6. Post-swap verification: export fresh save from the NEW active server & verify 0 diffs vs baseline!
        let post_export_dir = cfg.work_dir.join(format!("post_r{round}"));
        let _ = std::fs::remove_dir_all(&post_export_dir);
        std::fs::create_dir_all(&post_export_dir)
            .map_err(|e| format!("create post_r{round}: {e}"))?;
        let post_export_ark = post_export_dir.join(&ark_fname);
        request_node_save(&next_ctrl_dir, &format!("r{round}-post"), &post_export_ark, &post_export_dir)?;
        let _ = atomic_write_str(&next_ctrl_dir.join(HANDOVER_THAW_REQ), "thaw\n");

        let post_rep = verify_handoff_files(
            &baseline_bundle.save_path,
            &post_export_ark,
            Some(&baseline_dir),
            Some(&post_export_dir),
            HandoffPolicy::StrictByteIdentical,
        )?;
        if !post_rep.passed {
            return Err(format!(
                "round {round} post-swap integrity check FAILED: {}",
                post_rep.violations.join("; ")
            ));
        }

        let lost_total = post_rep.lost_actors
            + post_rep.lost_dinos
            + post_rep.lost_structures
            + post_rep.lost_items
            + post_rep.lost_inventories
            + post_rep.lost_profiles
            + post_rep.lost_tribes;

        let rm = RoundMetrics {
            round,
            old_pid,
            new_pid: live.pid,
            old_owning_id,
            new_owning_id: a2s_after.owning_id,
            standby_boot_ms: ready.boot_ms,
            save_ms,
            pre_verify_ms: pre_rep.verify_ms,
            socket_release_ms,
            resume_ms: live.resume_ms,
            a2s_cutover_ms,
            total_swap_ms,
            post_verify_ms: post_rep.verify_ms,
            standby_rss_mb: ready.rss_mb,
            live_rss_mb: live.rss_mb,
            mods_advertised: a2s_after.active_mod_rules.len(),
            objects: post_rep.after.objects_total,
            dinos: post_rep.after.dinos_total,
            structures: post_rep.after.structures_total,
            items: post_rep.after.items_total,
            inventories: post_rep.after.inventories_total,
            profiles: post_rep.after.profiles.len(),
            tribes: post_rep.after.tribes.len(),
            byte_identical: post_rep.byte_identical,
            lost_total,
        };
        round_metrics.push(rm);

        // Clean up bulky per-round save copies to keep disk footprint minimal during 10-round soak.
        let _ = std::fs::remove_dir_all(&pre_export_dir);
        let _ = std::fs::remove_dir_all(&post_export_dir);

        // Promote standby -> active for the next round!
        active = standby;
        current_steam_id = next_steam_id;
        current_ctrl_dir = next_ctrl_dir;
    }

    // Graceful shutdown of final active node.
    let _ = request_socket_release(&current_ctrl_dir, Duration::from_secs(5));
    let _ = active.wait_exit(Duration::from_secs(5));

    let n = round_metrics.len().max(1) as f64;
    let mean_standby_boot_ms = round_metrics.iter().map(|r| r.standby_boot_ms).sum::<f64>() / n;
    let max_standby_boot_ms = round_metrics
        .iter()
        .map(|r| r.standby_boot_ms)
        .fold(0.0f64, f64::max);
    let mean_swap_ms = round_metrics.iter().map(|r| r.total_swap_ms).sum::<f64>() / n;
    let max_swap_ms = round_metrics
        .iter()
        .map(|r| r.total_swap_ms)
        .fold(0.0f64, f64::max);
    let mean_resume_ms = round_metrics.iter().map(|r| r.resume_ms).sum::<f64>() / n;
    let max_rss_mb = round_metrics
        .iter()
        .map(|r| r.live_rss_mb.max(r.standby_rss_mb))
        .fold(0.0f64, f64::max);
    let total_lost_entities: usize = round_metrics.iter().map(|r| r.lost_total).sum();

    let passed = round_metrics.len() == cfg.rounds
        && total_lost_entities == 0
        && round_metrics.iter().all(|r| r.byte_identical)
        && rollback_proof.as_ref().is_none_or(|rb| rb.passed);

    Ok(SoakSummary {
        passed,
        rounds_requested: cfg.rounds,
        rounds_completed: round_metrics.len(),
        port: cfg.port,
        query_port: cfg.query_port,
        rcon_port: cfg.rcon_port,
        active_mods: cfg.active_mods,
        baseline,
        rounds: round_metrics,
        rollback: rollback_proof,
        mean_standby_boot_ms,
        max_standby_boot_ms,
        mean_swap_ms,
        max_swap_ms,
        mean_resume_ms,
        max_rss_mb,
        total_lost_entities,
        total_elapsed_ms: t_total.elapsed().as_secs_f64() * 1_000.0,
    })
}

#[allow(clippy::too_many_arguments)]
fn run_injected_fault_rollback(
    cfg: &SoakConfig,
    after_round: usize,
    outgoing_pid: u32,
    outgoing_owning_id: u64,
    outgoing_ctrl_dir: &Path,
    baseline_ark: &Path,
    baseline_dir: &Path,
    ark_fname: &str,
    query_addr: SocketAddr,
    rcon_addr: SocketAddr,
) -> Result<RollbackProof, String> {
    let t0 = Instant::now();
    let hdir = cfg.work_dir.join("hdir_fault_rollback");
    let _ = std::fs::remove_dir_all(&hdir);
    let _lock = HandoverLock::acquire(&hdir, &cfg.map_name)?;
    let mut gate = StandbyGate::new(&hdir);

    let fault_steam_id = BASE_STEAM_ID + 999_999;
    let fault_ctrl_dir = cfg.work_dir.join("ctrl_fault_rollback");
    let _ = std::fs::remove_dir_all(&fault_ctrl_dir);
    std::fs::create_dir_all(&fault_ctrl_dir)
        .map_err(|e| format!("create ctrl_fault: {e}"))?;

    let req = StandbyRequest {
        direction: HandoverDirection::RustToRust,
        mode: StandbyMode::Tick,
        map_name: cfg.map_name.clone(),
        warm_save: Some(baseline_ark.to_path_buf()),
        delta_save: None,
        full_save: None,
        save_dir: Some(baseline_dir.to_path_buf()),
        port: cfg.port,
        query_port: cfg.query_port,
        rcon_port: Some(cfg.rcon_port),
        active_mods: cfg.active_mods.clone(),
        expected_old_owning_id: Some(outgoing_owning_id),
        requested_steam_id: Some(fault_steam_id),
        requested_at_unix_ms: crate::now_unix_ms(),
    };
    gate.write_standby_request(&req)?;

    let mut standby = ChildGuard::new(spawn_node_child(
        cfg,
        fault_steam_id,
        baseline_ark,
        baseline_dir,
        &fault_ctrl_dir,
        Some(&hdir),
    )?);
    let ready = gate.wait_for_ready(Duration::from_secs(60))?;

    // Export outgoing save, then inject fault into staged handoff bundle.
    let export_dir = cfg.work_dir.join("fault_export");
    let staged_dir = cfg.work_dir.join("fault_staged");
    let _ = std::fs::remove_dir_all(&export_dir);
    let _ = std::fs::remove_dir_all(&staged_dir);
    std::fs::create_dir_all(&export_dir).map_err(|e| format!("create fault_export: {e}"))?;
    let export_ark = export_dir.join(ark_fname);
    request_node_save(outgoing_ctrl_dir, "fault-pre", &export_ark, &export_dir)?;

    let bad_bundle = stage_handoff_bundle(
        &export_ark,
        Some(&export_dir),
        &staged_dir,
        ark_fname,
        cfg.fault_kind,
    )?;

    // Run integrity verifier: MUST FAIL CLOSED!
    let verify_res = verify_handoff_files(
        baseline_ark,
        &bad_bundle.save_path,
        Some(baseline_dir),
        Some(&bad_bundle.save_dir),
        HandoffPolicy::StrictByteIdentical,
    );
    let violations = match verify_res {
        Ok(rep) if !rep.passed => rep.violations,
        Ok(_) => {
            gate.signal_abort("fault unexpectedly passed")?;
            let _ = standby.wait_exit(Duration::from_secs(5));
            return Err(format!(
                "injected fault {:?} unexpectedly passed integrity check!",
                cfg.fault_kind
            ));
        }
        Err(e) => vec![e],
    };

    // Fail closed: abort standby, thaw outgoing server, NEVER touch outgoing sockets!
    let reason = violations.first().cloned().unwrap_or_else(|| "fault detected".into());
    gate.signal_abort(&reason)?;
    let standby_aborted_cleanly = standby.wait_exit(Duration::from_secs(10))?;
    let _ = atomic_write_str(&outgoing_ctrl_dir.join(HANDOVER_THAW_REQ), "thaw\n");

    // Verify outgoing server is STILL live on (port, query_port, rcon_port) with original OWNINGID & PID!
    // The thaw above is only a control-dir file: the outgoing child polls it asynchronously
    // (and may be descheduled under heavy parallel `check.ts` load), so a single immediate
    // `ServerStatus` query can still report `frozen=true`. Poll with a bounded retry until the
    // child observes the thaw and reports `frozen=false` under its original identity.
    let rcon_result = wait_for_rcon_reply(
        rcon_addr,
        &cfg.rcon_password,
        "ServerStatus",
        &[
            format!("pid={outgoing_pid}"),
            format!("owning_id={outgoing_owning_id}"),
            "frozen=false".to_string(),
        ],
        Duration::from_secs(2),
    );
    if let Err(e) = &rcon_result {
        eprintln!("rollback RCON check: {e}");
    }
    // A loopback UDP packet can likewise drop or lag under load: poll A2S the same way.
    let (a2s_probe, a2s_err) =
        wait_for_a2s_owning_id(query_addr, outgoing_owning_id, Duration::from_secs(2));
    if !a2s_err.is_empty() {
        eprintln!("rollback A2S check: {a2s_err}");
    }
    let still_same_owner = rcon_result.is_ok()
        && matches!(&a2s_probe, Some(p) if p.owning_id == outgoing_owning_id);
    let a2s_still_owning_id = a2s_probe.as_ref().map_or(0, |p| p.owning_id);

    let _ = std::fs::remove_dir_all(&export_dir);
    let _ = std::fs::remove_dir_all(&staged_dir);

    Ok(RollbackProof {
        after_round,
        injected_fault: cfg.fault_kind.as_str().to_string(),
        violations,
        standby_pid: ready.pid,
        standby_aborted_cleanly,
        outgoing_pid_preserved: outgoing_pid,
        outgoing_owning_id_preserved: a2s_still_owning_id,
        rollback_ms: t0.elapsed().as_secs_f64() * 1_000.0,
        passed: standby_aborted_cleanly && still_same_owner,
    })
}

fn spawn_node_child(
    cfg: &SoakConfig,
    steam_id: u64,
    save_file: &Path,
    save_dir: &Path,
    control_dir: &Path,
    standby_dir: Option<&Path>,
) -> Result<Child, String> {
    let mut cmd = Command::new(&cfg.self_exe);
    cmd.arg("node")
        .arg("--map")
        .arg(&cfg.map_name)
        .arg("--bind")
        .arg(&cfg.bind_ip)
        .arg("--port")
        .arg(cfg.port.to_string())
        .arg("--query-port")
        .arg(cfg.query_port.to_string())
        .arg("--rcon-port")
        .arg(cfg.rcon_port.to_string())
        .arg("--rcon-password")
        .arg(&cfg.rcon_password)
        .arg("--steam-id")
        .arg(steam_id.to_string())
        .arg("--save-file")
        .arg(save_file)
        .arg("--save-dir")
        .arg(save_dir)
        .arg("--control-dir")
        .arg(control_dir)
        .arg("--max-idle-secs")
        .arg("600");

    if !cfg.active_mods.is_empty() {
        let csv: Vec<String> = cfg.active_mods.iter().map(ToString::to_string).collect();
        cmd.arg("--active-mods").arg(csv.join(","));
    }
    if let Some(ref cdir) = cfg.content_dir {
        cmd.arg("--content-dir").arg(cdir);
    }
    if let Some(ref cfgdir) = cfg.config_dir {
        cmd.arg("--config-dir").arg(cfgdir);
    }
    if let Some(hdir) = standby_dir {
        cmd.arg("--standby-dir").arg(hdir);
    }

    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    cmd.spawn()
        .map_err(|e| format!("spawn node {}: {e}", cfg.self_exe.display()))
}

fn request_node_save(
    ctrl_dir: &Path,
    req_id: &str,
    out_save: &Path,
    out_dir: &Path,
) -> Result<(), String> {
    let done_p = ctrl_dir.join(HANDOVER_SAVE_DONE);
    let _ = std::fs::remove_file(&done_p);
    let body = format!(
        "id={req_id}\nsave={}\nsave_dir={}\n",
        out_save.display(),
        out_dir.display()
    );
    atomic_write_str(&ctrl_dir.join(HANDOVER_SAVE_REQ), &body)?;

    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if let Ok(raw) = std::fs::read_to_string(&done_p)
            && raw.contains(&format!("id={req_id}"))
        {
            let _ = std::fs::remove_file(&done_p);
            if raw.contains("ok=true") {
                return Ok(());
            }
            return Err(format!("node save failed: {}", raw.trim()));
        }
        std::thread::sleep(Duration::from_millis(3));
    }
    Err(format!("timed out waiting for node save {req_id}"))
}

fn request_socket_release(ctrl_dir: &Path, timeout: Duration) -> Result<(), String> {
    let rel_done = ctrl_dir.join(SOCKETS_RELEASED);
    let _ = std::fs::remove_file(&rel_done);
    atomic_write_str(&ctrl_dir.join(RELEASE_SOCKETS_REQ), "release\n")?;

    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if rel_done.exists() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    Err(format!(
        "outgoing node did not release sockets within {:.1} s",
        timeout.as_secs_f64()
    ))
}

/// Polls an RCON command every 10 ms until its reply contains every needle, bounded by
/// `timeout`. A single-shot query races a child that has not yet polled its control dir (or
/// whose RCON thread is descheduled under parallel load) and intermittently fails the soak on
/// a healthy server. Each attempt gets at most 500 ms of connect/read timeout.
fn wait_for_rcon_reply(
    rcon_addr: SocketAddr,
    password: &str,
    cmd: &str,
    needles: &[String],
    timeout: Duration,
) -> Result<String, String> {
    let deadline = Instant::now() + timeout;
    let mut last = String::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let attempt = remaining.min(Duration::from_millis(500));
        match rcon_client_command(rcon_addr, password, cmd, attempt) {
            Ok(reply) => {
                if needles.iter().all(|n| reply.contains(n.as_str())) {
                    return Ok(reply);
                }
                last = format!("{cmd} reply missing expected text: {reply}");
            }
            Err(e) => last = e,
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10).min(remaining));
    }
    Err(format!(
        "timed out after {:.1} s waiting for RCON {cmd}: {last}",
        timeout.as_secs_f64()
    ))
}

/// Polls A2S every 10 ms until `OWNINGID == expected`, bounded by `timeout`, so a single
/// dropped or delayed loopback UDP reply under parallel load cannot fail a healthy server.
/// Returns the last probe seen (`None` if every query failed) and the last diagnostic
/// (empty when the expected owning id was observed).
fn wait_for_a2s_owning_id(
    query_addr: SocketAddr,
    expected: u64,
    timeout: Duration,
) -> (Option<A2sProbeResult>, String) {
    let deadline = Instant::now() + timeout;
    let mut last_probe: Option<A2sProbeResult> = None;
    let mut last_err = String::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let attempt = Duration::from_millis(150).min(remaining);
        match query_a2s_owning_id(query_addr, attempt) {
            Ok(probe) => {
                if probe.owning_id == expected {
                    return (Some(probe), String::new());
                }
                last_err = format!("OWNINGID still {} (want {expected})", probe.owning_id);
                last_probe = Some(probe);
            }
            Err(e) => last_err = e,
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10).min(remaining));
    }
    if last_err.is_empty() {
        last_err = format!(
            "no A2S reply from {query_addr} within {:.1} s",
            timeout.as_secs_f64()
        );
    }
    (last_probe, last_err)
}

fn pick_free_udp_port(bind_ip: &str) -> Result<u16, String> {
    let sock = UdpSocket::bind(format!("{bind_ip}:0")).map_err(|e| e.to_string())?;
    Ok(sock.local_addr().map_err(|e| e.to_string())?.port())
}

fn pick_free_tcp_port(bind_ip: &str) -> Result<u16, String> {
    let l = TcpListener::bind(format!("{bind_ip}:0")).map_err(|e| e.to_string())?;
    Ok(l.local_addr().map_err(|e| e.to_string())?.port())
}

fn r2(v: f64) -> f64 {
    if v.is_finite() {
        (v * 100.0).round() / 100.0
    } else {
        0.0
    }
}
