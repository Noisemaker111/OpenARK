//! Background-prepared server handover and per-map supervisor (`ark supervise <map>`).
//!
//! `ark-map@<map>.service` runs `start.sh` -> `ark supervise <map>`, which owns the
//! active `ShooterGameServer` child process inside the unit's cgroup (preserving
//! `MemoryKSM=yes`, cgroup stats, and `ark-reclaim-cold` without systemd unit flips).
//! When the panel requests a handover (for a mod removal/reorder, restart-only setting,
//! new `libarkfix.so`, or server binary update), the supervisor spawns a standby
//! `ShooterGameServer` in the background with `ARKFIX_HANDOVER_DIR`. Once the standby
//! finishes warm-up and signals `ready`, the panel saves the world, tells connected
//! players to auto-reconnect, and triggers `swap`: the supervisor stops the old child
//! and signals `go` so the standby swaps sockets via `dup2` in <1 ms.
use crate::config::{Config, ports};
use crate::server::{is_active, job_log, rcon, rcon_with_timeout, start, stop, write_server_files, write_start_script};
use std::path::Path;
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

    let spawn_server = |standby_mode: Option<&str>| -> Result<Child, String> {
        let mut cmd = Command::new("/bin/sh");
        cmd.arg(&run_script);
        if let Some(mode) = standby_mode {
            cmd.env("ARKFIX_HANDOVER_DIR", &hdir);
            cmd.env("ARKFIX_HANDOVER_AT", mode);
            unsafe {
                cmd.pre_exec(|| {
                    libc::setpriority(libc::PRIO_PROCESS, 0, 10);
                    Ok(())
                });
            }
        } else {
            cmd.env_remove("ARKFIX_HANDOVER_DIR");
            cmd.env_remove("ARKFIX_HANDOVER_AT");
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

    loop {
        if STOP.load(Ordering::SeqCst) {
            if let Some(mut sb) = standby.take() {
                let _ = sb.kill();
                let _ = sb.wait();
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
                let mode = if raw.trim().eq_ignore_ascii_case("tick") { "tick" } else { "loadworld" };
                match spawn_server(Some(mode)) {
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
                let _ = active.kill();
                let _ = active.wait();
                let _ = std::fs::write(hdir.join("go"), "go\n");
                active = standby.take().expect("standby checked above");
                let _ = std::fs::remove_file(hdir.join("standby.pid"));
                let _ = std::fs::write(&child_pid_file, format!("{}\n", active.id()));
                let _ = std::fs::write(hdir.join("swapped"), format!("{}\n", active.id()));
            }
        }

        std::thread::sleep(Duration::from_millis(25));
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

async fn announce_handover(c: &Config, map: &str, msg: &str) {
    let online = rcon_with_timeout(c, map, "ListPlayers", Duration::from_secs(5))
        .await
        .map(|s| !s.contains("No Players Connected") && s.lines().any(|l| l.contains(". ")))
        .unwrap_or(false);
    if !online {
        return;
    }
    let _ = rcon_with_timeout(c, map, &format!("Broadcast {msg}"), Duration::from_secs(5)).await;
    job_log(format!("{map}: announced update to online players (5 s countdown before SaveWorld)"));
    tokio::time::sleep(Duration::from_secs(5)).await;
}

/// Switches a running map to a freshly prepared server process in the background,
/// keeping players playing during warm-up and handing over cleanly after a 5 s in-game
/// warning and `SaveWorld` (zero data lost). Empty maps skip the warning and switch in <1 s.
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

    // Check online players: empty maps gate at first Tick (<1 s switch-over); maps with
    // players gate at LoadWorld so zero seconds of gameplay progress are ever lost.
    let players_online = rcon_with_timeout(c, map, "ListPlayers", Duration::from_secs(5))
        .await
        .map(|s| !s.contains("No Players Connected") && s.lines().any(|l| l.contains(". ")))
        .unwrap_or(false);
    let mode = if players_online { "loadworld" } else { "tick" };

    let hdir = c.handover_dir(map);
    std::fs::create_dir_all(&hdir).map_err(|e| e.to_string())?;
    for f in ["ready", "go", "swap", "swapped", "error", "abort"] {
        let _ = std::fs::remove_file(hdir.join(f));
    }
    std::fs::write(hdir.join("request"), format!("{mode}\n")).map_err(|e| e.to_string())?;
    job_log(format!("{map}: preparing new server in background ({mode} gate); current map stays online"));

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

    // If the map was empty when warm-up began (`tick` mode) but a player joined during
    // warm-up, abort and re-run in `loadworld` mode so zero progress is ever lost.
    if mode == "tick" {
        let joined_during_warmup = rcon_with_timeout(c, map, "ListPlayers", Duration::from_secs(5))
            .await
            .map(|s| !s.contains("No Players Connected") && s.lines().any(|l| l.contains(". ")))
            .unwrap_or(false);
        if joined_during_warmup {
            job_log(format!("{map}: a player joined during warm-up; switching to zero-loss loadworld handover"));
            let _ = std::fs::write(hdir.join("abort"), "abort\n");
            let abort_deadline = Instant::now() + Duration::from_secs(10);
            while standby_pid.exists() && Instant::now() < abort_deadline {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            return Box::pin(handover_map(c, map)).await;
        }
    }

    // If players are online, announce a 5-second countdown before SaveWorld so nobody is
    // surprised and zero data is lost. Empty maps skip straight to the <1 s switch-over.
    announce_handover(c, map, "Server update in 5 seconds - saving world (no data lost), reconnecting automatically.").await;

    // Save the world while players are still connected.
    match rcon(c, map, "SaveWorld").await {
        Ok(r) => job_log(format!("{map}: SaveWorld: {r}")),
        Err(e) => job_log(format!("{map}: SaveWorld skipped ({e})")),
    }

    // Re-check if players joined during warm-up and tell them to auto-reconnect.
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
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Confirm the new process answers RCON.
    let live_deadline = Instant::now() + Duration::from_secs(90);
    while Instant::now() < live_deadline {
        if rcon_with_timeout(c, map, "ListPlayers", Duration::from_secs(2)).await.is_ok() {
            job_log(format!("{map}: handover complete in {:.2} s (RCON live)", t_swap.elapsed().as_secs_f64()));
            return Ok(());
        }
        if let Ok(err) = std::fs::read_to_string(&error_file) {
            return Err(format!("{map} handover failed after swap: {}", err.trim()));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(format!("{map}: new server did not answer RCON after handover"))
}
