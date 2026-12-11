//! Background-prepared server handover and per-map supervisor (`ark supervise <map>`).
//!
//! `ark-map@<map>.service` runs `start.sh` -> `ark supervise <map>`, which owns the
//! active `ShooterGameServer` child process inside the unit's cgroup (preserving
//! cgroup stats, and `ark-reclaim-cold` without systemd unit flips).
//! When the panel requests a handover (for a mod removal/reorder, restart-only setting,
//! new `libarkfix.so`, or server binary update), the supervisor spawns a standby
//! `ShooterGameServer` in the background with `ARKFIX_HANDOVER_DIR` and a pre-split
//! `warm.ark` (all wild dinos, ~95% of the save). Once the standby warms up and signals
//! `ready`, the panel announces a 5-second warning when players are online, runs
//! `SaveWorld`, splits the fresh ~1 MB `delta.ark` (players, tames, structures, items,
//! world clock), tells players to auto-reconnect, and triggers `swap`: the supervisor
//! sends `SIGUSR2` to close the old server's sockets in <0.1 ms and immediately signals
//! `go`, so the standby swaps sockets via `dup2` (0.2 ms) and loads `delta.ark` in ~0.8 s
//! with zero lost player data.
use crate::arksplit;
use crate::config::{Config, ports};
use crate::gate;
use crate::server::{is_active, job_log, rcon_with_timeout, start, stop, write_server_files, write_start_script};
use crate::util::read_live_pid;
use ark_contracts::kv::{atomic_write, kv_get};
use ark_contracts::paths::{
    ARKFIX_LOADED_JSON, CHILD_PID, HANDOVER_ABORT, HANDOVER_ERROR, HANDOVER_GO, HANDOVER_READY,
    LIVE_RECONNECT_DONE, LIVE_RECONNECT_TXT,
};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const HANDOVER_LIVE: &str = "live";
const HANDOVER_SAVE_REQ: &str = "handover-save.req";
const HANDOVER_SAVE_DONE: &str = "handover-save.done";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HandoverReady {
    pub pid: Option<u32>,
    pub owning_id: Option<u64>,
}

/// Parses `hdir/ready` written by `arkfix`: supports both `pid=<pid>\nowning_id=<id>\n`
/// and the legacy single-line `<pid>\n` format.
pub fn parse_handover_ready(raw: &str) -> HandoverReady {
    let mut out = HandoverReady::default();
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = t.split_once('=') {
            let k = k.trim();
            let v = v.trim();
            if k == "pid" {
                out.pid = v.parse::<u32>().ok().filter(|&p| p > 0);
            } else if k == "owning_id" {
                out.owning_id = v.parse::<u64>().ok().filter(|&id| id > 0);
            }
        } else if out.pid.is_none() {
            out.pid = t.parse::<u32>().ok().filter(|&p| p > 0);
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct HandoverLive {
    pub pid: Option<u32>,
    pub owning_id: Option<u64>,
    pub resume_ms: Option<f64>,
}

/// Parses `hdir/live` written by `arkfix` immediately after socket takeover + delta load.
pub fn parse_handover_live(raw: &str) -> HandoverLive {
    HandoverLive {
        pid: kv_get(raw, "pid").and_then(|v| v.parse::<u32>().ok()).filter(|&p| p > 0),
        owning_id: kv_get(raw, "owning_id").and_then(|v| v.parse::<u64>().ok()).filter(|&id| id > 0),
        resume_ms: kv_get(raw, "resume_ms").and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite()),
    }
}

/// Formats `live-reconnect.txt` for `livemods` -> `arkmods reconnect`: embeds `owning_id` when
/// known from `hdir/ready` so clients skip the 5 s A2S query race.
pub fn format_reconnect_line(host: &str, port: u16, qport: u16, pw: &str, owning_id: Option<u64>) -> String {
    match owning_id {
        Some(id) => format!("{host}:{port}|{qport}|{pw}|{id}\n"),
        None => format!("{host}:{port}|{qport}|{pw}\n"),
    }
}

/// Chooses standby process `nice` priority from `/proc/loadavg` 1-minute load and logical CPU
/// count: `nice 0` when VPS CPU utilization is `< 60%` (saving 10-15 s on standby boot),
/// yielding back to `nice 10` when loaded or if load cannot be read.
#[cfg_attr(not(unix), allow(dead_code))]
pub fn choose_standby_nice(loadavg_text: &str, cpu_count: usize) -> i32 {
    if cpu_count == 0 {
        return 10;
    }
    let Some(load1) = loadavg_text
        .split_whitespace()
        .next()
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
    else {
        return 10;
    };
    if (load1 / cpu_count as f64) < 0.60 { 0 } else { 10 }
}

#[cfg(unix)]
fn current_standby_nice() -> i32 {
    let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    let raw = std::fs::read_to_string("/proc/loadavg").unwrap_or_default();
    choose_standby_nice(&raw, cpus)
}

#[cfg(unix)]
struct SuperviseTarget {
    map: String,
    map_dir: PathBuf,
    run_script: PathBuf,
    hdir: PathBuf,
    log_path: PathBuf,
    gate_dir: PathBuf,
    /// Optional separate path for liblivemods.so (testmaps place it in dir/liblivemods.so).
    livemods_override: Option<PathBuf>,
    arkfix_override: Option<PathBuf>,
    /// Testmap url.txt path (used to strip a crashed mod on rollback).
    testmap_url: Option<PathBuf>,
    is_prod: bool,
    config_path: Option<PathBuf>,
}

#[cfg(unix)]
pub fn supervise(c: &Config, map: &str) -> ! {
    let cfg_path = std::env::var_os("ARK_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|| c.ark_dir.join("panel.json"));
    let _ = gate::seed_map_libraries(c, map);
    let target = SuperviseTarget {
        map: map.to_string(),
        map_dir: c.map_dir(map),
        run_script: c.run_server_script(map),
        hdir: c.handover_dir(map),
        log_path: c.server_log(map),
        gate_dir: c.gate_dir(),
        livemods_override: None,
        arkfix_override: None,
        testmap_url: None,
        is_prod: true,
        config_path: Some(cfg_path),
    };
    supervise_loop(c, target)
}

#[cfg(unix)]
pub fn supervise_testmap(c: &Config, name: &str) -> ! {
    let Some(tm) = crate::testmap::find(&c.ark_dir, name) else {
        eprintln!("ark supervise --testmap {name}: testmap not registered");
        std::process::exit(1);
    };
    let target = SuperviseTarget {
        map: tm.map.clone(),
        map_dir: tm.state_dir.clone(),
        run_script: tm.dir.join("run-inner.sh"),
        hdir: tm.dir.join("handover"),
        log_path: c.server_dir().join("ShooterGame/Saved/Logs").join(&tm.log_file),
        gate_dir: tm.dir.join("gate"),
        livemods_override: Some(tm.livemods_so.clone()),
        arkfix_override: Some(tm.arkfix_so.clone()),
        testmap_url: Some(tm.dir.join("url.txt")),
        is_prod: false,
        config_path: None,
    };
    supervise_loop(c, target)
}

#[cfg(unix)]
fn sync_testmap_libs_to_state(t: &SuperviseTarget) {
    if let Some(ref lm) = t.livemods_override {
        if lm.exists() && !t.map_dir.join("liblivemods.so").exists() {
            let _ = gate::atomic_copy(lm, &t.map_dir.join("liblivemods.so"));
        }
    }
    if let Some(ref af) = t.arkfix_override {
        if af.exists() && !t.map_dir.join("libarkfix.so").exists() {
            let _ = gate::atomic_copy(af, &t.map_dir.join("libarkfix.so"));
        }
    }
}

#[cfg(unix)]
fn strip_mod_from_url_file(url_path: &Path, bad_mod: &str) {
    let Ok(raw) = std::fs::read_to_string(url_path) else { return };
    let mut parts: Vec<String> = Vec::new();
    for seg in raw.trim().split('?') {
        if let Some(ids) = seg.strip_prefix("ActiveMods=") {
            let kept: Vec<&str> = ids.split(',').filter(|&id| !id.is_empty() && id != bad_mod).collect();
            if !kept.is_empty() {
                parts.push(format!("ActiveMods={}", kept.join(",")));
            }
        } else if let Some(ids) = seg.strip_prefix("GameModIds=") {
            let kept: Vec<&str> = ids.split(',').filter(|&id| !id.is_empty() && id != bad_mod).collect();
            if !kept.is_empty() {
                parts.push(format!("GameModIds={}", kept.join(",")));
            }
        } else {
            parts.push(seg.to_string());
        }
    }
    let _ = std::fs::write(url_path, format!("{}\n", parts.join("?")));
}

#[cfg(unix)]
fn supervise_loop(c: &Config, t: SuperviseTarget) -> ! {
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};
    use std::sync::atomic::{AtomicBool, Ordering};

    static STOP: AtomicBool = AtomicBool::new(false);
    extern "C" fn on_sig(_: libc::c_int) {
        STOP.store(true, Ordering::SeqCst);
    }
    unsafe {
        libc::signal(libc::SIGINT, on_sig as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, on_sig as *const () as libc::sighandler_t);
    }

    let map = &t.map;
    let map_dir = &t.map_dir;
    let _ = std::fs::create_dir_all(map_dir);
    let _ = std::fs::create_dir_all(&t.gate_dir);

    // Circuit-breaker check: never enter a crash loop even across systemd restarts.
    let breaker_path = map_dir.join("crash-breaker.json");
    if breaker_path.exists() {
        eprintln!(
            "ark supervise {map}: CRASH-LOOP BREAKER TRIPPED ({}); refusing to start until cleared with 'ark gate reset-breaker {map}'",
            breaker_path.display()
        );
        std::process::exit(0);
    }

    let _ = std::fs::remove_file(gate::stop_marker(map_dir));
    sync_testmap_libs_to_state(&t);
    if gate::load_known_good_manifest(&t.gate_dir, map).is_none() {
        let _ = gate::snapshot_known_good(&t.gate_dir, map_dir, map, &c.mods.clone(), true);
    }

    let sup_pid = map_dir.join("supervisor.pid");
    let child_pid_file = map_dir.join(CHILD_PID);
    let run_script = &t.run_script;
    let hdir = &t.hdir;
    let _ = std::fs::write(&sup_pid, format!("{}\n", std::process::id()));

    let spawn_server = |standby_spec: Option<(&str, Option<&str>, Option<&str>, i32)>| -> Result<Child, String> {
        let mut cmd = Command::new("/bin/sh");
        cmd.arg(run_script);
        if let Some((mode, warm, delta, nice)) = standby_spec {
            cmd.env("ARKFIX_HANDOVER_DIR", hdir);
            cmd.env("ARKFIX_HANDOVER_AT", mode);
            if let Some(w) = warm {
                cmd.env("ARKFIX_HANDOVER_WARM", w);
            } else {
                cmd.env_remove("ARKFIX_HANDOVER_WARM");
            }
            if let Some(d) = delta {
                cmd.env("ARKFIX_HANDOVER_DELTA", d);
            } else {
                cmd.env_remove("ARKFIX_HANDOVER_DELTA");
            }
            unsafe {
                cmd.pre_exec(move || {
                    libc::setpriority(libc::PRIO_PROCESS, 0, nice);
                    Ok(())
                });
            }
        } else {
            cmd.env_remove("ARKFIX_HANDOVER_DIR");
            cmd.env_remove("ARKFIX_HANDOVER_AT");
            cmd.env_remove("ARKFIX_HANDOVER_WARM");
            cmd.env_remove("ARKFIX_HANDOVER_DELTA");
        }
        cmd.spawn().map_err(|e| format!("spawn {}: {e}", run_script.display()))
    };

    let _ = std::fs::create_dir_all(hdir);
    let hdir_watch = crate::wait::DirWatch::open(hdir);
    let mut active = match spawn_server(None) {
        Ok(ch) => ch,
        Err(e) => {
            eprintln!("ark supervise {map}: {e}");
            let _ = std::fs::remove_file(&sup_pid);
            std::process::exit(1);
        }
    };
    let _ = std::fs::write(&child_pid_file, format!("{}\n", active.id()));
    // When the running server process started, so a pending change counts from when it ran.
    let mut active_since = gate::now_unix();
    let mut standby: Option<Child> = None;
    let mut standby_nice: i32 = 10;
    let mut last_nice_check = Instant::now();
    let mut reaping: Vec<(Child, Instant)> = Vec::new();
    let mut recent_crashes: Vec<Instant> = Vec::new();
    let mut last_rollback_at: Option<Instant> = None;
    let mut last_good_check = Instant::now();
    let crash_win = gate::crash_window_secs();

    loop {
        reaping.retain_mut(|(ch, sent_at)| match ch.try_wait() {
            Ok(Some(_)) => false,
            Ok(None) => {
                if sent_at.elapsed() > Duration::from_secs(2) {
                    let _ = ch.kill();
                }
                true
            }
            Err(_) => false,
        });

        // Promote a pending change into known-good once it has survived past the crash window.
        if last_good_check.elapsed() >= Duration::from_secs(5) {
            last_good_check = Instant::now();
            if let Some(pc) = gate::read_pending_change(map_dir) {
                if gate::change_running_since(&pc, active_since).is_some_and(|s| gate::now_unix().saturating_sub(s) > crash_win) {
                    if let Some(ref lm) = t.livemods_override {
                        if lm.exists() {
                            let _ = gate::atomic_copy(lm, &map_dir.join("liblivemods.so"));
                        }
                    }
                    gate::clear_pending_change(map_dir);
                    let _ = gate::snapshot_known_good(&t.gate_dir, map_dir, map, &c.mods.clone(), true);
                    eprintln!("ark supervise {map}: live change {} survived {crash_win}s — promoted to known-good", gate::short_hash(&pc.hash));
                }
            }
        }

        if STOP.load(Ordering::SeqCst) {
            if let Some(mut sb) = standby.take() {
                let _ = sb.kill();
                let _ = sb.wait();
            }
            for (mut old, _) in reaping.drain(..) {
                let _ = old.kill();
                let _ = old.wait();
            }
            unsafe { libc::kill(active.id() as libc::pid_t, libc::SIGINT) };
            let _ = active.wait();
            let _ = std::fs::remove_file(&child_pid_file);
            let _ = std::fs::remove_file(&sup_pid);
            std::process::exit(0);
        }

        if let Ok(Some(status)) = active.try_wait() {
            if let Some(mut sb) = standby.take() {
                let _ = sb.kill();
                let _ = sb.wait();
            }
            if std::fs::remove_file(gate::stop_marker(map_dir)).is_ok() {
                eprintln!("ark supervise {map}: server exited on request ({status})");
                let _ = std::fs::remove_file(&child_pid_file);
                let _ = std::fs::remove_file(&sup_pid);
                std::process::exit(0);
            }
            let now = Instant::now();
            recent_crashes.retain(|at| now.duration_since(*at) < Duration::from_secs(gate::CRASH_LOOP_WINDOW_SECS));
            recent_crashes.push(now);

            let crash_reason = format!("{} (exit {status})", gate::read_tail_crash_reason(&t.log_path));
            let pending = gate::read_pending_change(map_dir);
            let within_window = pending
                .as_ref()
                .and_then(|pc| gate::change_running_since(pc, active_since))
                .is_some_and(|s| gate::now_unix().saturating_sub(s) <= crash_win);

            if within_window {
                let pc = pending.unwrap();
                let dt = gate::now_unix().saturating_sub(gate::change_running_since(&pc, active_since).unwrap_or(pc.ts));
                eprintln!(
                    "ark supervise {map}: CRASH CONTAINMENT triggered {dt}s after {} ({}): {crash_reason}",
                    pc.what,
                    gate::short_hash(&pc.hash)
                );
                // 1. Block every artifact of the change (all parts of a combined promote) so
                //    none can be re-applied until fixed.
                let blocked = gate::block_pending_change(&t.gate_dir, &pc, map, &crash_reason, dt);

                // 2. Restore last known-good library/mod/settings set.
                let restored = gate::restore_known_good(&t.gate_dir, map_dir, map);
                if let Some(ref lm_dst) = t.livemods_override {
                    let good_lm = gate::good_dir(&t.gate_dir, map).join("liblivemods.so");
                    if good_lm.exists() {
                        let _ = gate::atomic_copy(&good_lm, lm_dst);
                    }
                }
                if let Some(ref af_dst) = t.arkfix_override {
                    let good_af = gate::good_dir(&t.gate_dir, map).join("libarkfix.so");
                    if good_af.exists() {
                        let _ = gate::atomic_copy(&good_af, af_dst);
                    }
                }

                // 3. If the crashing change mounted mods, remove them from boot args / panel.json so the respawn does not reload them.
                for bad_mod in pc.parts().iter().filter_map(|p| p.mod_id.as_ref()) {
                    if let Some(ref url_p) = t.testmap_url {
                        strip_mod_from_url_file(url_p, bad_mod);
                    }
                    if t.is_prod {
                        if let Some(ref cp) = t.config_path {
                            if let Ok(mut live_cfg) = Config::load(cp) {
                                live_cfg.mods.retain(|x| x != bad_mod);
                                let _ = live_cfg.save(cp);
                                let _ = write_server_files(&live_cfg, map);
                                let _ = write_start_script(&live_cfg, map);
                            }
                        }
                    }
                }

                gate::clear_pending_change(map_dir);

                let (restored_lm, restored_af, restored_mods) = match &restored {
                    Ok(m) => (m.livemods_hash.clone(), m.arkfix_hash.clone(), m.mods.clone()),
                    Err(_) => (String::new(), String::new(), vec![]),
                };
                let rb_json = serde_json::json!({
                    "ts": crate::util::stamp(),
                    "ts_unix": gate::now_unix(),
                    "map": map,
                    "kind": pc.kind,
                    "what": pc.what,
                    "blocked_hash": pc.hash,
                    "blocked_hashes": blocked,
                    "reason": crash_reason,
                    "crash_uptime_s": dt,
                    "restored_livemods_hash": restored_lm,
                    "restored_arkfix_hash": restored_af,
                    "restored_mods": restored_mods,
                });
                let _ = ark_contracts::kv::atomic_write(
                    &map_dir.join("last-rollback.json"),
                    &format!("{}\n", serde_json::to_string_pretty(&rb_json).unwrap_or_default()),
                );

                let entry = gate::LiveChangeEntry {
                    ts: crate::util::stamp(),
                    ts_unix: gate::now_unix(),
                    who: "supervisor".into(),
                    map: map.clone(),
                    kind: "rollback".into(),
                    what: format!("auto-rollback {} (blocked {})", pc.what, blocked.iter().map(|h| gate::short_hash(h)).collect::<Vec<_>>().join(", ")),
                    hash: pc.hash.clone(),
                    result: "rolled_back_and_blocked".into(),
                    detail: format!("crashed {dt}s after change: {crash_reason}"),
                };
                gate::append_live_change(&c.ark_dir, &t.gate_dir, &entry);
                last_rollback_at = Some(now);

                // Respawn cleanly on the restored known-good set!
                match spawn_server(None) {
                    Ok(ch) => {
                        active = ch;
                        active_since = gate::now_unix();
                        let _ = std::fs::write(&child_pid_file, format!("{}\n", active.id()));
                        eprintln!("ark supervise {map}: brought map back on last known-good (pid {})", active.id());
                        continue;
                    }
                    Err(e) => {
                        eprintln!("ark supervise {map}: respawn after rollback failed: {e}");
                    }
                }
            }

            // Crash-loop containment: if we crashed again shortly after a rollback, OR hit
            // CRASH_LOOP_LIMIT crashes in 5 min, trip the circuit breaker and halt cleanly (exit 0).
            let crashed_after_rollback = last_rollback_at.is_some_and(|at| now.duration_since(at) < Duration::from_secs(180));
            if crashed_after_rollback || recent_crashes.len() >= gate::CRASH_LOOP_LIMIT {
                let breaker = serde_json::json!({
                    "ts": crate::util::stamp(),
                    "ts_unix": gate::now_unix(),
                    "map": map,
                    "crashes_in_window": recent_crashes.len(),
                    "crashed_after_rollback": crashed_after_rollback,
                    "reason": crash_reason,
                });
                let _ = ark_contracts::kv::atomic_write(
                    &breaker_path,
                    &format!("{}\n", serde_json::to_string_pretty(&breaker).unwrap_or_default()),
                );
                let entry = gate::LiveChangeEntry {
                    ts: crate::util::stamp(),
                    ts_unix: gate::now_unix(),
                    who: "supervisor".into(),
                    map: map.clone(),
                    kind: "crash_breaker".into(),
                    what: "crash-loop circuit breaker tripped".into(),
                    hash: String::new(),
                    result: "crash_loop_halted".into(),
                    detail: crash_reason.clone(),
                };
                gate::append_live_change(&c.ark_dir, &t.gate_dir, &entry);
                eprintln!("ark supervise {map}: CRASH LOOP PREVENTED ({} crashes in {}s): {crash_reason}", recent_crashes.len(), gate::CRASH_LOOP_WINDOW_SECS);
                let _ = std::fs::remove_file(&child_pid_file);
                let _ = std::fs::remove_file(&sup_pid);
                // Exit 0 so systemd Restart=on-failure does NOT loop.
                std::process::exit(0);
            }

            // Single unexpected crash outside a pending change: one guarded restart attempt.
            eprintln!("ark supervise {map}: unexpected exit ({crash_reason}); restarting once");
            std::thread::sleep(Duration::from_secs(2));
            match spawn_server(None) {
                Ok(ch) => {
                    active = ch;
                    active_since = gate::now_unix();
                    let _ = std::fs::write(&child_pid_file, format!("{}\n", active.id()));
                    continue;
                }
                Err(e) => {
                    eprintln!("ark supervise {map}: respawn failed: {e}");
                    let _ = std::fs::remove_file(&child_pid_file);
                    let _ = std::fs::remove_file(&sup_pid);
                    std::process::exit(1);
                }
            }
        }

        if let Some(sb) = standby.as_mut() {
            if let Ok(Some(status)) = sb.try_wait() {
                standby = None;
                let _ = std::fs::remove_file(hdir.join("standby.pid"));
                if !hdir.join(HANDOVER_ERROR).exists() {
                    let _ = std::fs::write(hdir.join(HANDOVER_ERROR), format!("standby exited early ({status})\n"));
                }
            } else if last_nice_check.elapsed() >= Duration::from_secs(2) {
                last_nice_check = Instant::now();
                let desired = current_standby_nice();
                if desired != standby_nice {
                    unsafe { libc::setpriority(libc::PRIO_PROCESS, sb.id() as libc::id_t, desired) };
                    standby_nice = desired;
                }
            }
        }

        if standby.is_none() {
            let req = hdir.join("request");
            if let Ok(raw) = std::fs::read_to_string(&req) {
                let _ = std::fs::remove_file(&req);
                for f in [HANDOVER_READY, HANDOVER_GO, HANDOVER_LIVE, "swap", "swapped", HANDOVER_ERROR, HANDOVER_ABORT, "standby.pid"] {
                    let _ = std::fs::remove_file(hdir.join(f));
                }
                let mut mode = "loadworld";
                let mut warm: Option<String> = None;
                let mut delta: Option<String> = None;
                for (i, line) in raw.lines().enumerate() {
                    let t = line.trim();
                    if i == 0 {
                        mode = if t.eq_ignore_ascii_case("tick") { "tick" } else { "loadworld" };
                    } else if let Some(v) = t.strip_prefix("warm=") {
                        if !v.is_empty() {
                            warm = Some(v.to_string());
                        }
                    } else if let Some(v) = t.strip_prefix("delta=") {
                        if !v.is_empty() {
                            delta = Some(v.to_string());
                        }
                    }
                }
                let initial_nice = current_standby_nice();
                match spawn_server(Some((mode, warm.as_deref(), delta.as_deref(), initial_nice))) {
                    Ok(sb) => {
                        let _ = std::fs::write(hdir.join("standby.pid"), format!("{}\n", sb.id()));
                        standby_nice = initial_nice;
                        last_nice_check = Instant::now();
                        standby = Some(sb);
                    }
                    Err(e) => {
                        let _ = std::fs::write(hdir.join(HANDOVER_ERROR), format!("{e}\n"));
                    }
                }
            }
        } else {
            if hdir.join(HANDOVER_ABORT).exists() {
                let _ = std::fs::remove_file(hdir.join(HANDOVER_ABORT));
                if let Some(mut sb) = standby.take() {
                    let _ = sb.kill();
                    let _ = sb.wait();
                }
                let _ = std::fs::remove_file(hdir.join("standby.pid"));
            } else if hdir.join("swap").exists() {
                let _ = std::fs::remove_file(hdir.join("swap"));
                // SIGUSR2 triggers arkfix's async-signal-safe fast exit: closes all bound
                // server sockets in <0.1 ms before _exit(0), so we signal `go` immediately
                // and reap the old process's 6.8 GB exit_mmap asynchronously.
                unsafe { libc::kill(active.id() as libc::pid_t, libc::SIGUSR2) };
                let _ = std::fs::write(hdir.join(HANDOVER_GO), "go\n");
                let old = std::mem::replace(&mut active, standby.take().expect("standby checked above"));
                active_since = gate::now_unix();
                reaping.push((old, Instant::now()));
                let _ = std::fs::remove_file(hdir.join("standby.pid"));
                let _ = std::fs::write(&child_pid_file, format!("{}\n", active.id()));
                let _ = std::fs::write(hdir.join("swapped"), format!("{}\n", active.id()));
            }
        }

        // Block on inotify events for handover/ (waking immediately on request/swap/abort,
        // and periodically at 200 ms to reap children / check pending-change survival).
        if let Some(ref w) = hdir_watch {
            let _ = w.poll_names(Duration::from_millis(200));
        } else {
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

#[cfg(not(unix))]
pub fn supervise(_c: &Config, _map: &str) -> ! {
    eprintln!("ark supervise is only supported on Linux");
    std::process::exit(1);
}

#[cfg(not(unix))]
pub fn supervise_testmap(_c: &Config, _name: &str) -> ! {
    eprintln!("ark supervise --testmap is only supported on Linux");
    std::process::exit(1);
}

fn pid_alive(path: &Path) -> bool {
    read_live_pid(path).is_some()
}

async fn has_players_online(c: &Config, map: &str) -> bool {
    rcon_with_timeout(c, map, "ListPlayers", Duration::from_secs(5))
        .await
        .map(|s| !s.contains("No Players Connected") && s.lines().any(|l| l.contains(". ")))
        .unwrap_or(false)
}

async fn announce_handover(c: &Config, map: &str, msg: &str) {
    if !has_players_online(c, map).await {
        return;
    }
    let _ = rcon_with_timeout(c, map, &format!("Broadcast {msg}"), Duration::from_secs(5)).await;
    job_log(format!("{map}: announced update to online players (5 s countdown before SaveWorld)"));
    tokio::time::sleep(Duration::from_secs(5)).await;
}

/// Runs a forked background pre-swap `SaveWorld` via `arkfix`'s `handover-save.req`/`done`
/// (~15 ms game-thread pause instead of 1.3-2.5 s freeze), falling back seamlessly to RCON
/// `gate::save_world_and_wait` when the live process doesn't consume the request within 300 ms.
async fn save_world_for_handover(c: &Config, map: &str) -> Result<gate::SaveOutcome, String> {
    let map_dir = c.map_dir(map);
    if map_dir.join(ARKFIX_LOADED_JSON).exists() {
        let players = rcon_with_timeout(c, map, "ListPlayers", Duration::from_secs(5))
            .await
            .map(|r| arkrcon::parse_players(&r).len())
            .unwrap_or(0);
        if players > 0 {
            let req_id = format!("hs-{}-{}", std::process::id(), gate::now_unix());
            let req_path = map_dir.join(HANDOVER_SAVE_REQ);
            let done_path = map_dir.join(HANDOVER_SAVE_DONE);
            let _ = std::fs::remove_file(&done_path);
            if atomic_write(&req_path, &format!("{req_id}\n")).is_ok() {
                let t0 = Instant::now();
                let md = map_dir.clone();
                let rp = req_path.clone();
                let dp = done_path.clone();
                let rid = req_id.clone();
                let forked = tokio::task::spawn_blocking(move || {
                    // Fail fast in 300 ms if an older arkfix doesn't watch handover-save.req.
                    let acked = crate::wait::wait_until_in_dir(
                        &md,
                        &[HANDOVER_SAVE_REQ, HANDOVER_SAVE_DONE],
                        Duration::from_millis(300),
                        || (!rp.exists() || dp.exists()).then_some(()),
                    )
                    .is_some();
                    if !acked {
                        return None;
                    }
                    crate::wait::wait_until_in_dir(&md, &[HANDOVER_SAVE_DONE], Duration::from_secs(15), || {
                        let raw = std::fs::read_to_string(&dp).ok()?;
                        (kv_get(&raw, "id") == Some(rid.as_str())).then_some(raw)
                    })
                })
                .await
                .unwrap_or(None);
                if let Some(raw) = forked {
                    let _ = std::fs::remove_file(&done_path);
                    if kv_get(&raw, "ok") == Some("true") {
                        let mode = kv_get(&raw, "mode").unwrap_or("fork");
                        let fork_ms = kv_get(&raw, "fork_ms").unwrap_or("?");
                        return Ok(gate::SaveOutcome::Saved {
                            players,
                            ms: t0.elapsed().as_millis() as u64,
                            reply: format!("{mode} handover save ({fork_ms} ms GT)"),
                        });
                    }
                } else {
                    let _ = std::fs::remove_file(&req_path);
                }
            }
        }
    }
    gate::save_world_and_wait(c, map).await
}

/// Switches a running map to a freshly prepared server process in the background,
/// keeping players playing during warm-up and handing over cleanly in <1 second after a
/// 5 s in-game warning and `SaveWorld` (zero data lost). Empty maps skip the warning.
pub async fn handover_map(c: &Config, map: &str) -> Result<(), String> {
    if !is_active(&c.unit(map)).await {
        return start(c, map).await;
    }

    // Download any missing mods in the background before spawning standby so the standby
    // never blocks on SteamCMD (and `run_server_script` can omit redundant `-automanagedmods`).
    let wanted_ids: Vec<u64> = c.all_mod_ids().iter().filter_map(|s| s.parse().ok()).collect();
    if !wanted_ids.is_empty() {
        crate::modinstall::ensure_installed(c, &wanted_ids).await?;
    }
    gate::seed_map_libraries(c, map)?;
    let _ = gate::snapshot_known_good(&c.gate_dir(), &c.map_dir(map), map, &c.mods.clone(), false);
    write_server_files(c, map)?;
    write_start_script(c, map)?;

    let sup_pid = c.ark_dir.join("maps").join(map).join("supervisor.pid");
    if !pid_alive(&sup_pid) {
        job_log(format!("{map}: upgrading from legacy start to supervised mode (one-time restart)"));
        announce_handover(c, map, "Server update in 5 seconds - saving world (no data lost), back up shortly.").await;
        stop(c, map).await?;
        crate::server::backup(c, &format!("restart-{map}")).await?;
        return start(c, map).await;
    }

    let hdir = c.handover_dir(map);
    std::fs::create_dir_all(&hdir).map_err(|e| e.to_string())?;
    for f in [
        HANDOVER_READY,
        HANDOVER_GO,
        HANDOVER_LIVE,
        "swap",
        "swapped",
        HANDOVER_ERROR,
        HANDOVER_ABORT,
        "warm.ark",
        "delta.ark",
    ] {
        let _ = std::fs::remove_file(hdir.join(f));
    }

    // Populated maps snapshot the FULL pre-warmup SaveVersion 9 world into `warm.ark` so the
    // standby pre-loads all wild dinos, structures, tames, and foliage; at switch-over we emit
    // a tiny binary-diff `delta.ark` (~30-150 KB) carrying only what changed during warm-up.
    // Empty maps boot directly on the live save with 0 ms delta at switch-over.
    let save_file = c.map_save_file(map);
    let save_sig_before = save_file
        .as_ref()
        .and_then(|p| std::fs::metadata(p).ok())
        .and_then(|m| Some((m.len(), m.modified().ok()?)));
    let warm_path = hdir.join("warm.ark");
    let delta_path = hdir.join("delta.ark");
    let initial_players = has_players_online(c, map).await;
    let mut diff_mode = false;
    let mode = if initial_players {
        if let Some(ref src) = save_file {
            if arksplit::is_v9_save(src) {
                let src_c = src.clone();
                let warm_c = warm_path.clone();
                match tokio::task::spawn_blocking(move || {
                    gate::atomic_copy(&src_c, &warm_c)?;
                    Ok::<u64, String>(std::fs::metadata(&warm_c).map(|m| m.len()).unwrap_or(0))
                })
                .await
                {
                    Ok(Ok(bytes)) => {
                        diff_mode = true;
                        job_log(format!(
                            "{map}: full-save standby warm-up ({:.1} MB pre-loaded; switch-over will binary-diff only changes)",
                            bytes as f64 / (1024.0 * 1024.0)
                        ));
                        "tick"
                    }
                    Ok(Err(e)) => {
                        job_log(format!("{map}: pre-warmup snapshot failed ({e}); falling back to standard gate"));
                        "loadworld"
                    }
                    Err(e) => {
                        job_log(format!("{map}: pre-warmup snapshot task failed ({e}); falling back to standard gate"));
                        "loadworld"
                    }
                }
            } else {
                job_log(format!("{map}: save is not SaveVersion 9; falling back to standard gate"));
                "loadworld"
            }
        } else {
            "loadworld"
        }
    } else {
        job_log(format!("{map}: empty map — full-save standby warm-up (0 ms delta at switch-over)"));
        "tick"
    };

    let req_body = if diff_mode {
        format!("tick\nwarm={}\ndelta={}\n", warm_path.display(), delta_path.display())
    } else {
        format!("{mode}\n")
    };
    std::fs::write(hdir.join("request"), req_body).map_err(|e| e.to_string())?;
    job_log(format!(
        "{map}: preparing new server in background ({} gate); current map stays online",
        if diff_mode { "diff-tick" } else { mode }
    ));

    // Wait for standby to signal ready via inotify (fail fast if standby exits or reports error).
    let standby_pid = hdir.join("standby.pid");
    let ready_file = hdir.join(HANDOVER_READY);
    let error_file = hdir.join(HANDOVER_ERROR);
    let warm_start = Instant::now();
    let hdir_w = hdir.clone();
    let map_owned = map.to_string();
    let spid_w = standby_pid.clone();
    let ready_w = ready_file.clone();
    let err_w = error_file.clone();
    let ready_info = tokio::task::spawn_blocking(move || -> Result<HandoverReady, String> {
        let watch = crate::wait::DirWatch::open(&hdir_w);
        let mut saw_pid = false;
        loop {
            if let Ok(err) = std::fs::read_to_string(&err_w) {
                return Err(format!("{map_owned} standby failed: {}", err.trim()));
            }
            if ready_w.exists() {
                let raw = std::fs::read_to_string(&ready_w).unwrap_or_default();
                return Ok(parse_handover_ready(&raw));
            }
            if spid_w.exists() {
                saw_pid = true;
                if !pid_alive(&spid_w) {
                    return Err(format!("{map_owned} standby exited before reaching ready"));
                }
            } else if saw_pid || warm_start.elapsed() > Duration::from_secs(15) {
                return Err(format!("{map_owned} supervisor did not start standby"));
            }
            if let Some(ref w) = watch {
                let _ = w.poll_names(Duration::from_millis(250));
            } else {
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    })
    .await
    .map_err(|e| e.to_string())??;
    let standby_owning_id = ready_info.owning_id;
    job_log(format!(
        "{map}: standby ready after {:.1} s (pid={}, owning_id={}); saving world and switching over",
        warm_start.elapsed().as_secs_f64(),
        ready_info.pid.map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
        standby_owning_id.map(|v| v.to_string()).unwrap_or_else(|| "none".into())
    ));

    // Check players once after standby is ready: if an empty-map standby got a player (or a
    // player joined, saved, and left) during warm-up, abort and re-run with zero-loss handover.
    let players_now = has_players_online(c, map).await;
    let save_changed = save_file
        .as_ref()
        .and_then(|p| std::fs::metadata(p).ok())
        .and_then(|m| Some((m.len(), m.modified().ok()?)))
        != save_sig_before;
    if !diff_mode && mode == "tick" && (players_now || save_changed) {
        job_log(format!("{map}: world state changed during empty-map warm-up; switching to zero-loss handover"));
        let _ = std::fs::write(hdir.join(HANDOVER_ABORT), "abort\n");
        let hd = hdir.clone();
        let sp = standby_pid.clone();
        let _ = tokio::task::spawn_blocking(move || {
            crate::wait::wait_until_in_dir(&hd, &["standby.pid"], Duration::from_secs(10), || {
                (!sp.exists()).then_some(())
            })
        })
        .await;
        return Box::pin(handover_map(c, map)).await;
    }

    // If players are online, announce a 5-second countdown before SaveWorld so nobody is
    // surprised and zero data is lost. Empty maps skip directly to switch-over.
    if players_now {
        let _ = rcon_with_timeout(
            c,
            map,
            "Broadcast Server update in 5 seconds - saving world (no data lost), reconnecting automatically.",
            Duration::from_secs(5),
        )
        .await;
        job_log(format!("{map}: announced update to online players (5 s countdown before SaveWorld)"));
        tokio::time::sleep(Duration::from_secs(5)).await;
    }

    // Save the world while players are still connected and wait for save completion.
    let had_players_at_save = if players_now || diff_mode {
        match save_world_for_handover(c, map).await {
            Ok(gate::SaveOutcome::Saved { players, ms, reply }) => {
                job_log(format!("{map}: SaveWorld completed ({players} player(s) online, {ms} ms): {reply}"));
                true
            }
            Ok(gate::SaveOutcome::Empty) => {
                job_log(format!("{map}: empty map (skipped SaveWorld)"));
                false
            }
            Err(e) => {
                let _ = std::fs::write(hdir.join(HANDOVER_ABORT), "abort\n");
                return Err(format!("{map}: aborted handover because SaveWorld failed with players online: {e}"));
            }
        }
    } else {
        job_log(format!("{map}: empty map (skipped SaveWorld)"));
        false
    };

    // In diff mode, binary-diff the fresh save against our pre-warmup snapshot (~50 KB delta),
    // falling back cleanly to non-wild split_save if diffing fails.
    if diff_mode {
        let src = c.map_save_file(map).ok_or_else(|| format!("{map}: save file vanished after SaveWorld"))?;
        let base_c = warm_path.clone();
        let src_c = src.clone();
        let delta_c = delta_path.clone();
        let t_sp = Instant::now();
        match tokio::task::spawn_blocking(move || arksplit::diff_save(&base_c, &src_c, &delta_c)).await {
            Ok(Ok(st)) => {
                job_log(format!(
                    "{map}: binary-diff delta ready in {:.0} ms ({}/{} objects: {} changed, {} added, {} deleted, {} unchanged, {} KB)",
                    t_sp.elapsed().as_secs_f64() * 1000.0,
                    st.delta_objects,
                    st.total_objects,
                    st.changed_objects,
                    st.added_objects,
                    st.deleted_objects,
                    st.unchanged_objects,
                    st.delta_bytes / 1024
                ));
            }
            Ok(Err(e)) => {
                job_log(format!("{map}: binary-diff failed ({e}); falling back to non-wild split delta"));
                let delta_fb = delta_path.clone();
                let st = tokio::task::spawn_blocking(move || arksplit::split_save(&src, None, Some(&delta_fb)))
                    .await
                    .map_err(|je| format!("{map}: fallback delta split panicked: {je}"))??;
                job_log(format!(
                    "{map}: fallback split delta ready in {:.0} ms ({} objects, {} KB)",
                    t_sp.elapsed().as_secs_f64() * 1000.0,
                    st.delta_objects,
                    st.delta_bytes / 1024
                ));
            }
            Err(e) => {
                job_log(format!("{map}: binary-diff task panicked ({e}); falling back to non-wild split delta"));
                let delta_fb = delta_path.clone();
                let st = tokio::task::spawn_blocking(move || arksplit::split_save(&src, None, Some(&delta_fb)))
                    .await
                    .map_err(|je| format!("{map}: fallback delta split panicked: {je}"))??;
                job_log(format!(
                    "{map}: fallback split delta ready in {:.0} ms ({} objects, {} KB)",
                    t_sp.elapsed().as_secs_f64() * 1000.0,
                    st.delta_objects,
                    st.delta_bytes / 1024
                ));
            }
        }
    }

    // Tell any connected players to auto-reconnect right before switch-over, embedding the
    // standby's pre-seeded Steam `owning_id` from `hdir/ready` so clients skip the 5 s A2S race.
    if had_players_at_save && let Some(info) = c.map_info(map) {
        let (port, qport, _) = ports(&c.game, info.index);
        let host = if c.public_host.is_empty() { "play.ark.noisemakerjon.com" } else { &c.public_host };
        let line = format_reconnect_line(host, port, qport, &c.game.server_password, standby_owning_id);
        let map_dir = c.map_dir(map);
        let done_path = map_dir.join(LIVE_RECONNECT_DONE);
        let _ = std::fs::remove_file(&done_path);
        let req_path = map_dir.join(LIVE_RECONNECT_TXT);
        if atomic_write(&req_path, &line).is_ok() {
            let md = map_dir.clone();
            let dp = done_path.clone();
            let got_done = tokio::task::spawn_blocking(move || {
                crate::wait::wait_until_in_dir(&md, &[LIVE_RECONNECT_DONE], Duration::from_secs(1), || {
                    dp.exists().then_some(())
                })
                .is_some()
            })
            .await
            .unwrap_or(false);
            if got_done {
                // Give NetDriver::TickFlush ~150 ms to flush the reliable RPC packets over UDP.
                tokio::time::sleep(Duration::from_millis(150)).await;
                let _ = std::fs::remove_file(&done_path);
            } else {
                let _ = std::fs::remove_file(&req_path);
            }
        }
    }

    let t_swap = Instant::now();
    std::fs::write(hdir.join("swap"), "swap\n").map_err(|e| e.to_string())?;
    let swapped_file = hdir.join("swapped");
    let hd = hdir.clone();
    let sf = swapped_file.clone();
    let swapped = tokio::task::spawn_blocking(move || {
        crate::wait::wait_until_in_dir(&hd, &["swapped"], Duration::from_secs(10), || sf.exists().then_some(())).is_some()
    })
    .await
    .unwrap_or(false);
    if !swapped {
        return Err(format!("{map}: supervisor did not confirm swap within 10 s"));
    }

    // Wait via inotify for `hdir/live` (sockets bound + delta applied) before hitting RCON so we
    // avoid burning 1.5-2.0 s inside a failed RCON retry window.
    let live_file = hdir.join(HANDOVER_LIVE);
    let live_wait = Duration::from_secs(if mode == "tick" { 15 } else { 5 });
    let hd2 = hdir.clone();
    let lf = live_file.clone();
    let ef = error_file.clone();
    let live_sig = tokio::task::spawn_blocking(move || -> Result<Option<HandoverLive>, String> {
        let res = crate::wait::wait_until_in_dir(&hd2, &[HANDOVER_LIVE, HANDOVER_ERROR], live_wait, || {
            if let Ok(err) = std::fs::read_to_string(&ef) {
                return Some(Err(err));
            }
            let raw = std::fs::read_to_string(&lf).ok()?;
            Some(Ok(parse_handover_live(&raw)))
        });
        match res {
            Some(Ok(info)) => Ok(Some(info)),
            Some(Err(e)) => Err(e),
            None => Ok(None),
        }
    })
    .await
    .map_err(|e| e.to_string())?;
    match live_sig {
        Ok(Some(info)) => {
            job_log(format!(
                "{map}: standby live signal in {:.2} s (pid={}, resume={:.0} ms, owning_id={}); confirming RCON",
                t_swap.elapsed().as_secs_f64(),
                info.pid.map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
                info.resume_ms.unwrap_or(0.0),
                info.owning_id.map(|v| v.to_string()).unwrap_or_else(|| "none".into())
            ));
        }
        Ok(None) => {}
        Err(e) => return Err(format!("{map} handover failed after swap: {}", e.trim())),
    }

    // Confirm the new process answers RCON.
    let live_deadline = Instant::now() + Duration::from_secs(90);
    while Instant::now() < live_deadline {
        if rcon_with_timeout(c, map, "ListPlayers", Duration::from_secs(2)).await.is_ok() {
            let elapsed = t_swap.elapsed().as_secs_f64();
            job_log(format!("{map}: handover complete in {elapsed:.2} s (RCON live)"));
            let h = gate::hash_file(&c.map_arkfix_so(map)).unwrap_or_default();
            gate::record_live_change(
                c,
                &gate::default_actor(),
                map,
                "handover",
                "background handover",
                &h,
                "applied",
                &format!("RCON live in {elapsed:.2}s"),
            );
            let _ = std::fs::remove_file(&warm_path);
            let _ = std::fs::remove_file(&delta_path);
            let _ = std::fs::remove_file(&live_file);
            return Ok(());
        }
        if let Ok(err) = std::fs::read_to_string(&error_file) {
            return Err(format!("{map} handover failed after swap: {}", err.trim()));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    Err(format!("{map}: new server did not answer RCON after handover"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_handover_ready_and_live_receipts_with_owning_id_and_legacy_pid() {
        let ready_kv = "pid=12345\nowning_id=90200012345678901\n";
        assert_eq!(
            parse_handover_ready(ready_kv),
            HandoverReady { pid: Some(12345), owning_id: Some(90200012345678901) }
        );

        // Key=value without owning_id (e.g. offline/pre-logon standby)
        assert_eq!(
            parse_handover_ready("pid=54321\n"),
            HandoverReady { pid: Some(54321), owning_id: None }
        );

        // Legacy single-line `<pid>` format remains backwards-compatible
        assert_eq!(
            parse_handover_ready("7777\n"),
            HandoverReady { pid: Some(7777), owning_id: None }
        );

        let live_kv = "pid=12345\nowning_id=90200012345678901\nresume_ms=385.4\n";
        assert_eq!(
            parse_handover_live(live_kv),
            HandoverLive {
                pid: Some(12345),
                owning_id: Some(90200012345678901),
                resume_ms: Some(385.4),
            }
        );
    }

    #[test]
    fn formats_reconnect_line_with_and_without_owning_id() {
        assert_eq!(
            format_reconnect_line("play.ark.noisemakerjon.com", 7777, 27015, "pw123", Some(90200012345678901)),
            "play.ark.noisemakerjon.com:7777|27015|pw123|90200012345678901\n"
        );
        assert_eq!(
            format_reconnect_line("play.ark.noisemakerjon.com", 7777, 27015, "", Some(90200012345678901)),
            "play.ark.noisemakerjon.com:7777|27015||90200012345678901\n"
        );
        assert_eq!(
            format_reconnect_line("play.ark.noisemakerjon.com", 7777, 27015, "pw123", None),
            "play.ark.noisemakerjon.com:7777|27015|pw123\n"
        );
    }

    #[test]
    fn dynamic_standby_nice_uses_zero_when_idle_and_ten_when_loaded() {
        // 8-core box at 25% load (load1 = 2.0) -> nice 0
        assert_eq!(choose_standby_nice("2.00 1.85 1.70 2/412 9876\n", 8), 0);
        // 8-core box at 59% load (load1 = 4.72) -> nice 0
        assert_eq!(choose_standby_nice("4.72 3.10 2.50 5/412 9876\n", 8), 0);
        // 8-core box at 60% load (load1 = 4.80) -> nice 10
        assert_eq!(choose_standby_nice("4.80 4.00 3.20 6/412 9876\n", 8), 10);
        // 8-core box heavily loaded (load1 = 7.50) -> nice 10
        assert_eq!(choose_standby_nice("7.50 6.20 5.10 9/412 9876\n", 8), 10);
        // Unreadable or zero CPUs -> fail-safe nice 10
        assert_eq!(choose_standby_nice("", 8), 10);
        assert_eq!(choose_standby_nice("bad", 8), 10);
        assert_eq!(choose_standby_nice("0.50 0.50 0.50", 0), 10);
    }
}
