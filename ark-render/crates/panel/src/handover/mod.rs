//! Per-map supervisor (`ark supervise <map>`, `ark supervise --testmap <name>`) and its standby slot.
//!
//! `ark-map@<map>.service` runs `start.sh` -> `ark supervise <map>`, which owns the
//! active `ShooterGameServer` child process inside the unit's cgroup (preserving
//! cgroup stats, and `ark-reclaim-cold` without systemd unit flips).
//! For a handover (`switch.rs`: new code, mods or settings with players on) the supervisor
//! spawns a standby `ShooterGameServer` in the background with `ARKFIX_HANDOVER_DIR` and a
//! copy of the live save, and on `swap` sends `SIGUSR2` to the old server (sockets closed in
//! <0.1 ms) and signals `go`, so the standby binds the same ports and loads `delta.ark`.
pub mod boot_mods;
pub mod switch;
pub use switch::handover_map;

use crate::config::Config;
use ark_contracts::kv::kv_get;
#[cfg(unix)]
use {
    crate::gate,
    crate::server::{write_server_files, write_start_script},
    ark_contracts::paths::{CHILD_PID, HANDOVER_ABORT, HANDOVER_ERROR, HANDOVER_GO, HANDOVER_READY},
    std::path::{Path, PathBuf},
    std::time::{Duration, Instant},
};

pub const HANDOVER_LIVE: &str = "live";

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
    let kept: Vec<String> = crate::mods::started_with(&format!("?{}", raw.trim())).into_iter().filter(|id| id != bad_mod).collect();
    let _ = ark_contracts::kv::atomic_write(url_path, &format!("{}\n", boot_mods::url_with_mods(&raw, &kept)));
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
    let _ = ark_contracts::kv::atomic_write(&sup_pid, &format!("{}\n", std::process::id()));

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
    let _ = ark_contracts::kv::atomic_write(&child_pid_file, &format!("{}\n", active.id()));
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
                        let _ = ark_contracts::kv::atomic_write(&child_pid_file, &format!("{}\n", active.id()));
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
                    let _ = ark_contracts::kv::atomic_write(&child_pid_file, &format!("{}\n", active.id()));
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
                    let _ = ark_contracts::kv::atomic_write(&hdir.join(HANDOVER_ERROR), &format!("standby exited early ({status})\n"));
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
            // An empty request is one still being written (a writer without the atomic rename):
            // taking it would boot a cold standby without its warm/delta saves (wd1, Dec 14 2026).
            if let Ok(raw) = std::fs::read_to_string(&req)
                && !raw.trim().is_empty()
            {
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
                        let _ = ark_contracts::kv::atomic_write(&hdir.join("standby.pid"), &format!("{}\n", sb.id()));
                        standby_nice = initial_nice;
                        last_nice_check = Instant::now();
                        standby = Some(sb);
                    }
                    Err(e) => {
                        let _ = ark_contracts::kv::atomic_write(&hdir.join(HANDOVER_ERROR), &format!("{e}\n"));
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
                let _ = ark_contracts::kv::atomic_write(&hdir.join(HANDOVER_GO), "go\n");
                let old = std::mem::replace(&mut active, standby.take().expect("standby checked above"));
                active_since = gate::now_unix();
                reaping.push((old, Instant::now()));
                let _ = std::fs::remove_file(hdir.join("standby.pid"));
                let _ = ark_contracts::kv::atomic_write(&child_pid_file, &format!("{}\n", active.id()));
                let _ = ark_contracts::kv::atomic_write(&hdir.join("swapped"), &format!("{}\n", active.id()));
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The supervisor wakes on the handover dir's inotify events and reads what is there: a plain
    /// `fs::write` shows it an empty file first (a cold standby booted from an empty `request`).
    #[test]
    fn handover_files_are_written_with_an_atomic_rename() {
        for (name, src) in [("mod.rs", include_str!("mod.rs")), ("switch.rs", include_str!("switch.rs")), ("boot_mods.rs", include_str!("boot_mods.rs"))] {
            let code = src.split("#[cfg(test)]").next().unwrap_or(src);
            assert!(!code.contains(concat!("std::fs::", "write(")), "{name}: use ark_contracts::kv::atomic_write");
        }
    }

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
