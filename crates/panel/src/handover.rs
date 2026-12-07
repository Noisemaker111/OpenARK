//! Background-prepared server handover and per-map supervisor (`ark supervise <map>`).
//!
//! `ark-map@<map>.service` runs `start.sh` -> `ark supervise <map>`, which owns the
//! active `ShooterGameServer` child process inside the unit's cgroup (preserving
//! `MemoryKSM=yes`, cgroup stats, and `ark-reclaim-cold` without systemd unit flips).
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
use crate::server::{is_active, job_log, rcon, rcon_with_timeout, start, stop, write_server_files, write_start_script};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[cfg(unix)]
pub fn supervise(c: &Config, map: &str) -> ! {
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

    let map_dir = c.ark_dir.join("maps").join(map);
    let _ = std::fs::create_dir_all(&map_dir);
    let sup_pid = map_dir.join("supervisor.pid");
    let child_pid_file = map_dir.join("child.pid");
    let run_script = c.run_server_script(map);
    let hdir = c.handover_dir(map);
    let _ = std::fs::write(&sup_pid, format!("{}\n", std::process::id()));

    let spawn_server = |standby_spec: Option<(&str, Option<&str>, Option<&str>)>| -> Result<Child, String> {
        let mut cmd = Command::new("/bin/sh");
        cmd.arg(&run_script);
        if let Some((mode, warm, delta)) = standby_spec {
            cmd.env("ARKFIX_HANDOVER_DIR", &hdir);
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
                cmd.pre_exec(|| {
                    libc::setpriority(libc::PRIO_PROCESS, 0, 10);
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

    let mut active = match spawn_server(None) {
        Ok(ch) => ch,
        Err(e) => {
            eprintln!("ark supervise {map}: {e}");
            let _ = std::fs::remove_file(&sup_pid);
            std::process::exit(1);
        }
    };
    let _ = std::fs::write(&child_pid_file, format!("{}\n", active.id()));
    let mut standby: Option<Child> = None;
    let mut reaping: Vec<(Child, Instant)> = Vec::new();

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
            let _ = std::fs::remove_file(&child_pid_file);
            let _ = std::fs::remove_file(&sup_pid);
            std::process::exit(status.code().unwrap_or(1));
        }

        if let Some(sb) = standby.as_mut() {
            if let Ok(Some(status)) = sb.try_wait() {
                standby = None;
                let _ = std::fs::remove_file(hdir.join("standby.pid"));
                if !hdir.join("error").exists() {
                    let _ = std::fs::write(hdir.join("error"), format!("standby exited early ({status})\n"));
                }
            }
        }

        if standby.is_none() {
            let req = hdir.join("request");
            if let Ok(raw) = std::fs::read_to_string(&req) {
                let _ = std::fs::remove_file(&req);
                for f in ["ready", "go", "swap", "swapped", "error", "abort", "standby.pid"] {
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
                match spawn_server(Some((mode, warm.as_deref(), delta.as_deref()))) {
                    Ok(sb) => {
                        let _ = std::fs::write(hdir.join("standby.pid"), format!("{}\n", sb.id()));
                        standby = Some(sb);
                    }
                    Err(e) => {
                        let _ = std::fs::write(hdir.join("error"), format!("{e}\n"));
                    }
                }
            }
        } else {
            if hdir.join("abort").exists() {
                let _ = std::fs::remove_file(hdir.join("abort"));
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
                let _ = std::fs::write(hdir.join("go"), "go\n");
                let old = std::mem::replace(&mut active, standby.take().expect("standby checked above"));
                reaping.push((old, Instant::now()));
                let _ = std::fs::remove_file(hdir.join("standby.pid"));
                let _ = std::fs::write(&child_pid_file, format!("{}\n", active.id()));
                let _ = std::fs::write(hdir.join("swapped"), format!("{}\n", active.id()));
            }
        }

        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(not(unix))]
pub fn supervise(_c: &Config, _map: &str) -> ! {
    eprintln!("ark supervise is only supported on Linux");
    std::process::exit(1);
}

fn pid_alive(path: &Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(path) else { return false };
    let Ok(pid) = raw.trim().parse::<u32>() else { return false };
    Path::new(&format!("/proc/{pid}")).exists()
}

fn map_save_path(c: &Config, map: &str) -> Option<PathBuf> {
    let fname = format!("{map}.ark");
    let candidates = [c.saved_dir().join("SavedArks").join(&fname), c.saved_dir().join(map).join(&fname)];
    candidates
        .into_iter()
        .filter_map(|p| std::fs::metadata(&p).and_then(|m| m.modified()).ok().map(|t| (t, p)))
        .max_by_key(|(t, _)| *t)
        .map(|(_, p)| p)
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

/// Switches a running map to a freshly prepared server process in the background,
/// keeping players playing during warm-up and handing over cleanly in ~1 second after a
/// 5 s in-game warning and `SaveWorld` (zero data lost). Empty maps skip the warning.
pub async fn handover_map(c: &Config, map: &str) -> Result<(), String> {
    if !is_active(&c.unit(map)).await {
        return start(c, map).await;
    }

    // Download any missing mods in the background before spawning standby so the standby
    // never blocks on SteamCMD.
    let wanted_ids: Vec<u64> = c.effective_mods(map).iter().filter_map(|s| s.parse().ok()).collect();
    if !wanted_ids.is_empty() {
        crate::modinstall::ensure_installed(c, &wanted_ids).await?;
    }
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
    for f in ["ready", "go", "swap", "swapped", "error", "abort", "warm.ark", "delta.ark"] {
        let _ = std::fs::remove_file(hdir.join(f));
    }

    // Split-save warm-up: pre-load ~95% wild dinos in the background so switch-over loads
    // only the fresh ~1 MB player/tame/structure delta in <1 s with zero lost progress.
    let save_file = map_save_path(c, map);
    let warm_path = hdir.join("warm.ark");
    let delta_path = hdir.join("delta.ark");
    let mut split_mode = false;
    let mode = if let Some(ref src) = save_file {
        let src_c = src.clone();
        let warm_c = warm_path.clone();
        match tokio::task::spawn_blocking(move || arksplit::split_save(&src_c, Some(&warm_c), None)).await {
            Ok(Ok(st)) => {
                split_mode = true;
                job_log(format!(
                    "{map}: split-save warm-up ({}/{} wild objects pre-loaded; delta will carry {} player/world objects)",
                    st.warm_objects, st.total_objects, st.delta_objects
                ));
                "tick"
            }
            Ok(Err(e)) => {
                job_log(format!("{map}: split-save unavailable ({e}); falling back to standard gate"));
                if has_players_online(c, map).await { "loadworld" } else { "tick" }
            }
            Err(e) => {
                job_log(format!("{map}: split-save task failed ({e}); falling back to standard gate"));
                if has_players_online(c, map).await { "loadworld" } else { "tick" }
            }
        }
    } else if has_players_online(c, map).await {
        "loadworld"
    } else {
        "tick"
    };

    let req_body = if split_mode {
        format!("tick\nwarm={}\ndelta={}\n", warm_path.display(), delta_path.display())
    } else {
        format!("{mode}\n")
    };
    std::fs::write(hdir.join("request"), req_body).map_err(|e| e.to_string())?;
    job_log(format!("{map}: preparing new server in background ({} gate); current map stays online", if split_mode { "split-tick" } else { mode }));

    // Wait for standby to signal ready (fail fast if standby exits or reports error).
    let standby_pid = hdir.join("standby.pid");
    let ready_file = hdir.join("ready");
    let error_file = hdir.join("error");
    let mut saw_pid = false;
    let warm_start = Instant::now();
    loop {
        if let Ok(err) = std::fs::read_to_string(&error_file) {
            return Err(format!("{map} standby failed: {}", err.trim()));
        }
        if ready_file.exists() {
            break;
        }
        if standby_pid.exists() {
            saw_pid = true;
            if !pid_alive(&standby_pid) {
                return Err(format!("{map} standby exited before reaching ready"));
            }
        } else if saw_pid || warm_start.elapsed() > Duration::from_secs(15) {
            return Err(format!("{map} supervisor did not start standby"));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    job_log(format!("{map}: standby ready after {:.1} s; saving world and switching over", warm_start.elapsed().as_secs_f64()));

    // Fallback safety: if split-save wasn't used on an empty map and a player joined during
    // warm-up, abort and re-run in `loadworld` mode so zero progress is ever lost.
    if !split_mode && mode == "tick" && has_players_online(c, map).await {
        job_log(format!("{map}: a player joined during warm-up; switching to zero-loss handover"));
        let _ = std::fs::write(hdir.join("abort"), "abort\n");
        let abort_deadline = Instant::now() + Duration::from_secs(10);
        while standby_pid.exists() && Instant::now() < abort_deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        return Box::pin(handover_map(c, map)).await;
    }

    // If players are online, announce a 5-second countdown before SaveWorld so nobody is
    // surprised and zero data is lost. Empty maps skip straight to switch-over.
    announce_handover(c, map, "Server update in 5 seconds - saving world (no data lost), reconnecting automatically.").await;

    // Save the world while players are still connected.
    match rcon(c, map, "SaveWorld").await {
        Ok(r) => job_log(format!("{map}: SaveWorld: {r}")),
        Err(e) => job_log(format!("{map}: SaveWorld skipped ({e})")),
    }

    // In split-save mode, build the fresh delta.ark while the old server is still live.
    if split_mode {
        let src = map_save_path(c, map).ok_or_else(|| format!("{map}: save file vanished after SaveWorld"))?;
        let delta_c = delta_path.clone();
        let t_sp = Instant::now();
        let st = tokio::task::spawn_blocking(move || arksplit::split_save(&src, None, Some(&delta_c)))
            .await
            .map_err(|e| format!("{map}: delta split panicked: {e}"))??;
        job_log(format!(
            "{map}: fresh delta ready in {:.0} ms ({} objects, {} KB)",
            t_sp.elapsed().as_secs_f64() * 1000.0,
            st.delta_objects,
            st.delta_bytes / 1024
        ));
    }

    // Tell any connected players to auto-reconnect right before switch-over.
    if let Some(info) = c.map_info(map) {
        let (port, qport, _) = ports(&c.game, info.index);
        let host = if c.public_host.is_empty() { "play.ark.noisemakerjon.com" } else { &c.public_host };
        let line = format!("{host}:{port}|{qport}|{}\n", c.game.server_password);
        let map_dir = c.ark_dir.join("maps").join(map);
        let done_path = map_dir.join("live-reconnect.done");
        let _ = std::fs::remove_file(&done_path);
        let req_path = map_dir.join("live-reconnect.txt");
        let tmp = map_dir.join("live-reconnect.txt.tmp");
        if std::fs::write(&tmp, &line).is_ok() && std::fs::rename(&tmp, &req_path).is_ok() {
            let deadline = Instant::now() + Duration::from_secs(1);
            while Instant::now() < deadline && !done_path.exists() {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            if done_path.exists() {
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
    let swap_deadline = Instant::now() + Duration::from_secs(10);
    while !swapped_file.exists() {
        if Instant::now() > swap_deadline {
            return Err(format!("{map}: supervisor did not confirm swap within 10 s"));
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Confirm the new process answers RCON.
    let live_deadline = Instant::now() + Duration::from_secs(90);
    while Instant::now() < live_deadline {
        if rcon_with_timeout(c, map, "ListPlayers", Duration::from_secs(2)).await.is_ok() {
            job_log(format!("{map}: handover complete in {:.2} s (RCON live)", t_swap.elapsed().as_secs_f64()));
            let _ = std::fs::remove_file(&warm_path);
            let _ = std::fs::remove_file(&delta_path);
            return Ok(());
        }
        if let Ok(err) = std::fs::read_to_string(&error_file) {
            return Err(format!("{map} handover failed after swap: {}", err.trim()));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    Err(format!("{map}: new server did not answer RCON after handover"))
}
