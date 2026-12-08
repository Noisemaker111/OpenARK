//! Running the cluster: one systemd service per map (`ark-map@<map>`), their numbers
//! from cgroups, RCON, and the long jobs (start, stop, update, backup, restore).
use crate::config::{Config, MAPS};
#[cfg(unix)]
use std::path::PathBuf;
use serde::Serialize;
use std::path::Path;
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::process::Command;

pub async fn systemctl(args: &[&str]) -> Result<String, String> {
    let out = Command::new("systemctl").args(args).stdin(Stdio::null()).output().await.map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if out.status.success() { Ok(text) } else { Err(format!("{} {}", text, String::from_utf8_lossy(&out.stderr).trim())) }
}

pub async fn is_active(unit: &str) -> bool {
    systemctl(&["is-active", "--quiet", unit]).await.is_ok()
}

/// The maps whose servers are running now.
pub async fn running(c: &Config) -> Vec<String> {
    let mut v = vec![];
    for m in c.cluster_maps() {
        if is_active(&c.unit(&m.map)).await {
            v.push(m.map);
        }
    }
    v
}

pub async fn rcon(c: &Config, map: &str, cmd: &str) -> Result<String, String> {
    rcon_with_timeout(c, map, cmd, Duration::from_secs(30)).await
}

pub async fn rcon_with_timeout(c: &Config, map: &str, cmd: &str, timeout: Duration) -> Result<String, String> {
    let index = c.map_info(map).ok_or("that map isn't in the cluster")?.index;
    let port = crate::config::ports(&c.game, index).2;
    let (pw, cmd) = (c.game.admin_password.clone(), cmd.to_string());
    tokio::task::spawn_blocking(move || arkrcon::command_at("127.0.0.1", port, &pw, &cmd, timeout))
        .await
        .map_err(|e| e.to_string())?
}

/// CPU and memory of everything a map's unit runs, from the unit's cgroup.
#[derive(Serialize, Default, Clone)]
pub struct ProcStats {
    pub cpu_percent: f64,
    pub ram_mb: f64,
    pub uptime_s: u64,
}

/// The last CPU reading per map unit, so each status call reports use since the one before.
static LAST_CPU: Mutex<Option<std::collections::HashMap<String, (u64, Instant)>>> = Mutex::new(None);

pub async fn unit_stats(unit: &str) -> Option<ProcStats> {
    let show = systemctl(&["show", "-p", "ControlGroup", "-p", "ActiveEnterTimestampMonotonic", unit]).await.ok()?;
    let prop = |k: &str| show.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix('=')).map(str::to_string);
    let cg = format!("/sys/fs/cgroup{}", prop("ControlGroup")?);
    let started_us: f64 = prop("ActiveEnterTimestampMonotonic")?.parse().ok()?;
    let read = |f: &str, key: &str| -> Option<u64> {
        std::fs::read_to_string(format!("{cg}/{f}")).ok()?.lines().find_map(|l| l.strip_prefix(key)?.trim().parse().ok())
    };
    let usage_us = read("cpu.stat", "usage_usec ")?;
    // Anonymous memory: what the processes hold, without the page cache of the 23 GB of
    // game files they read.
    let anon = read("memory.stat", "anon ").unwrap_or(0);
    let uptime: f64 = std::fs::read_to_string("/proc/uptime").ok()?.split_whitespace().next()?.parse().ok()?;
    let now = Instant::now();
    let mut last = LAST_CPU.lock().unwrap();
    let last = last.get_or_insert_with(Default::default);
    let cpu = match last.get(&cg) {
        Some((u, at)) if usage_us >= *u => (usage_us - u) as f64 / 1e6 / now.duration_since(*at).as_secs_f64().max(0.001) * 100.0,
        _ => 0.0,
    };
    last.insert(cg, (usage_us, now));
    Some(ProcStats { cpu_percent: cpu, ram_mb: anon as f64 / 1048576.0, uptime_s: (uptime - started_us / 1e6).max(0.0) as u64 })
}

/// A long job's progress, shown on the page while it runs and after. A job for one map
/// runs beside jobs for other maps; a job for the whole cluster (update, backup,
/// restore, start or stop every map) runs alone.
#[derive(Serialize, Clone)]
pub struct Job {
    pub id: u64,
    pub name: String,
    pub by: String,
    pub map: Option<String>,
    pub running: bool,
    pub ok: Option<bool>,
    pub log: Vec<String>,
}

pub static JOBS: Mutex<Vec<Job>> = Mutex::new(Vec::new());
static NEXT_JOB: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

tokio::task_local! {
    /// The job the current task works for, so job_log knows where a line goes.
    pub static JOB_ID: u64;
}

pub fn job_log(line: impl Into<String>) {
    job_log_to(JOB_ID.try_with(|i| *i).ok(), line);
}

fn job_log_to(id: Option<u64>, line: impl Into<String>) {
    let Some(id) = id else { return };
    if let Some(j) = JOBS.lock().unwrap().iter_mut().find(|j| j.id == id) {
        j.log.push(line.into());
        let n = j.log.len();
        if n > 400 {
            j.log.drain(..n - 400);
        }
    }
}

/// Claims a job for one map (or the whole cluster when `map` is None), or says what is
/// in the way.
pub fn begin_job(name: &str, by: &str, map: Option<&str>) -> Result<u64, String> {
    let mut jobs = JOBS.lock().unwrap();
    if let Some(cur) = jobs.iter().find(|j| j.running && (j.map.is_none() || map.is_none() || j.map.as_deref() == map)) {
        return Err(format!("{} is still running (started by {})", cur.name, cur.by));
    }
    let id = NEXT_JOB.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    jobs.push(Job { id, name: name.into(), by: by.into(), map: map.map(String::from), running: true, ok: None, log: vec![] });
    // Keep the running ones and the last few finished.
    while jobs.len() > 8 {
        match jobs.iter().position(|j| !j.running) {
            Some(i) => jobs.remove(i),
            None => break,
        };
    }
    Ok(id)
}

pub fn end_job(id: u64, r: &Result<(), String>) {
    if let Err(e) = r {
        job_log_to(Some(id), format!("failed: {e}"));
    }
    if let Some(j) = JOBS.lock().unwrap().iter_mut().find(|j| j.id == id) {
        j.running = false;
        j.ok = Some(r.is_ok());
    }
    JOB_DONE.notify_waiters();
}

/// Woken whenever a job ends.
pub static JOB_DONE: tokio::sync::Notify = tokio::sync::Notify::const_new();

pub fn running_jobs() -> Vec<String> {
    JOBS.lock().unwrap().iter().filter(|j| j.running).map(|j| j.name.clone()).collect()
}

/// Resolves once no job is running. Map jobs (handovers, restarts) run inside this process,
/// so a website restart (a deploy) waits for them instead of leaving a map half handed over.
pub async fn jobs_finished() {
    loop {
        let done = JOB_DONE.notified();
        tokio::pin!(done);
        done.as_mut().enable();
        let running = running_jobs();
        if running.is_empty() {
            return;
        }
        println!("waiting for running job(s) before exit: {}", running.join(", "));
        done.await;
    }
}
/// Runs a command and streams its output lines into the job log.
pub async fn run_logged(program: &Path, args: &[&str], cwd: Option<&Path>) -> Result<(), String> {
    use tokio::io::{AsyncBufReadExt, BufReader};
    let mut cmd = Command::new(program);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    let mut child = cmd.spawn().map_err(|e| format!("{}: {e}", program.display()))?;
    let (out, err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    let job = JOB_ID.try_with(|i| *i).ok();
    let pump = |r: Box<dyn tokio::io::AsyncRead + Unpin + Send>| {
        tokio::spawn(async move {
            let mut lines = BufReader::new(r).lines();
            while let Ok(Some(l)) = lines.next_line().await {
                let l = l.trim().to_string();
                if !l.is_empty() {
                    job_log_to(job, l);
                }
            }
        })
    };
    let (a, b) = (pump(Box::new(out)), pump(Box::new(err)));
    let status = child.wait().await.map_err(|e| e.to_string())?;
    let _ = (a.await, b.await);
    if status.success() { Ok(()) } else { Err(format!("{} exited with {status}", program.display())) }
}

/// Saves one map over RCON, asks it to exit, and waits for its unit to stop. Falls back
/// to systemd stopping it when RCON doesn't answer (still loading, or hung).
pub async fn stop(c: &Config, map: &str) -> Result<(), String> {
    let unit = c.unit(map);
    if !is_active(&unit).await {
        return Ok(());
    }
    match rcon(c, map, "SaveWorld").await {
        Ok(r) => job_log(format!("{map}: SaveWorld: {r}")),
        Err(e) => {
            // Not answering means it is still loading (nothing new to save) or hung, and
            // either way it won't act on an exit request: end it now.
            job_log(format!("{map}: not answering RCON ({e}); ending it"));
            // systemctl reports an error for helper processes that already exited; the
            // stop below is what confirms it.
            let _ = systemctl(&["kill", "--signal=SIGKILL", &unit]).await;
            systemctl(&["stop", &unit]).await?;
            job_log(format!("{map}: stopped"));
            return Ok(());
        }
    }
    // Resolve and arm a pidfd exit watcher BEFORE DoExit so we never race a fast exit or poll.
    let child_pid = crate::util::read_live_pid(&c.map_dir(map).join(ark_contracts::paths::CHILD_PID))
        .or_else(|| None);
    let watch_pid = match child_pid {
        Some(p) => Some(p),
        None => systemctl(&["show", "-p", "MainPID", "--value", &unit])
            .await
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .filter(|&p| p > 0),
    };
    let pid_rx = watch_pid.map(|pid| {
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        crate::wait::spawn_pid_watch(pid, move || {
            let _ = tx.send(());
        });
        rx
    });
    // The supervisor treats any other exit as a crash (rollback, restart, crash-loop breaker).
    let _ = std::fs::write(crate::gate::stop_marker(&c.map_dir(map)), "stop\n");
    let _ = rcon(c, map, "DoExit").await;
    if let Some(rx) = pid_rx {
        if tokio::time::timeout(Duration::from_secs(60), rx).await.is_ok() {
            // Cancel any pending systemd Restart=on-failure timer triggered by DoExit's non-zero exit code.
            let _ = systemctl(&["stop", &unit]).await;
            job_log(format!("{map}: stopped"));
            return Ok(());
        }
        job_log(format!("{map}: didn't exit in 60 s; stopping the unit"));
        return systemctl(&["stop", &unit]).await.map(|_| ());
    }
    if !is_active(&unit).await {
        let _ = systemctl(&["stop", &unit]).await;
        job_log(format!("{map}: stopped"));
        return Ok(());
    }
    job_log(format!("{map}: stopping the unit"));
    systemctl(&["stop", &unit]).await.map(|_| ())
}

pub async fn start(c: &Config, map: &str) -> Result<(), String> {
    if !c.server_exe().exists() {
        return Err("the server isn't installed yet; run Update first".into());
    }
    let _ = std::fs::remove_file(c.map_dir(map).join("crash-breaker.json"));
    crate::gate::seed_map_libraries(c, map)?;
    write_server_files(c, map)?;
    write_start_script(c, map)?;
    systemctl(&["start", &c.unit(map)]).await?;
    job_log(format!("{map}: starting; loading the map takes one to three minutes"));
    Ok(())
}

/// One map's ini files, the in-game admin list, and the SteamCMD link the server's own
/// mod installer looks for, all from the panel's settings.
pub fn write_server_files(c: &Config, map: &str) -> Result<(), String> {
    let e = |e: std::io::Error| e.to_string();
    let dir = c.ini_dir(map);
    std::fs::create_dir_all(&dir).map_err(e)?;
    for (name, text) in crate::config::ini_files(c, map) {
        std::fs::write(dir.join(name), text).map_err(e)?;
    }
    std::fs::write(c.saved_dir().join("AllowedCheaterSteamIDs.txt"), c.admins.iter().map(|a| format!("{a}\n")).collect::<String>()).map_err(e)?;
    write_ark_whitelist_files(c)?;
    // -automanagedmods runs SteamCMD from here; the panel's own SteamCMD serves.
    #[cfg(unix)]
    {
        let link: PathBuf = c.server_dir().join("Engine/Binaries/ThirdParty/SteamCMD/Linux");
        if !link.exists() {
            if let (Some(parent), Some(steamcmd_dir)) = (link.parent(), c.steamcmd.parent()) {
                std::fs::create_dir_all(parent).map_err(e)?;
                std::os::unix::fs::symlink(steamcmd_dir, &link).map_err(e)?;
            }
        }
        // The installer then copies each mod from SteamCMD/Linux/steamapps/workshop/..., but
        // SteamCMD downloads into ~/Steam/steamapps; point the one at the other.
        let downloads = PathBuf::from(std::env::var_os("HOME").ok_or("HOME isn't set")?).join("Steam/steamapps");
        let expected = link.join("steamapps");
        if std::fs::symlink_metadata(&expected).is_err() {
            std::fs::create_dir_all(&downloads).map_err(e)?;
            std::os::unix::fs::symlink(&downloads, &expected).map_err(e)?;
        }
    }
    Ok(())
}

/// Writes `PlayersExclusiveJoinList.txt` (and `PlayersJoinNoCheckList.txt`) next to
/// `ShooterGameServer` so `-exclusivejoin` honors the panel's Steam whitelist.
pub fn write_ark_whitelist_files(c: &Config) -> Result<(), String> {
    let exe = c.server_exe();
    let Some(bin_dir) = exe.parent() else {
        return Ok(());
    };
    if !bin_dir.exists() {
        return Ok(());
    }
    let body: String = c
        .ark_whitelist
        .iter()
        .map(|e| e.steam_id.trim())
        .filter(|s| !s.is_empty())
        .map(|s| format!("{s}\n"))
        .collect();
    let e = |err: std::io::Error| err.to_string();
    std::fs::write(bin_dir.join("PlayersExclusiveJoinList.txt"), &body).map_err(e)?;
    std::fs::write(bin_dir.join("PlayersJoinNoCheckList.txt"), &body).map_err(e)?;
    Ok(())
}

pub fn write_start_script(c: &Config, map: &str) -> Result<(), String> {
    let info = c.map_info(map).ok_or("that map isn't in the cluster")?;
    let path = c.start_script(map);
    let run_path = c.run_server_script(map);
    std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(c.cluster_dir()).map_err(|e| e.to_string())?;
    let _ = crate::gate::seed_map_libraries(c, map);
    std::fs::write(&run_path, crate::config::run_server_script(c, &info)).map_err(|e| e.to_string())?;
    std::fs::write(&path, crate::config::start_script(c, &info)).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&run_path, std::fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Installs or updates the server files with SteamCMD (app 376030). One install serves
/// every map.
pub async fn update(c: &Config) -> Result<(), String> {
    let dir = c.server_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let dir = dir.display().to_string();
    run_logged(&c.steamcmd, &["+force_install_dir", &dir, "+login", "anonymous", "+app_update", "376030", "validate", "+quit"], None).await
}

#[derive(Serialize)]
pub struct Backup {
    pub name: String,
    pub size_mb: f64,
}

pub fn list_backups(c: &Config) -> Vec<Backup> {
    let mut v: Vec<Backup> = std::fs::read_dir(c.backups_dir())
        .map(|d| {
            d.filter_map(|e| e.ok())
                .filter(|e| e.file_name().to_string_lossy().ends_with(".tar.gz"))
                .map(|e| Backup { name: e.file_name().to_string_lossy().into_owned(), size_mb: e.metadata().map(|m| m.len()).unwrap_or(0) as f64 / 1048576.0 })
                .collect()
        })
        .unwrap_or_default();
    v.sort_by(|a, b| b.name.cmp(&a.name));
    v
}

/// A backup name is one we made: `saves-<time>-<reason>.tar.gz` with no path parts.
pub fn valid_backup_name(name: &str) -> bool {
    name.starts_with("saves-") && name.ends_with(".tar.gz") && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'))
}

/// Every map's save folder, in or out of the cluster now (a map taken out keeps its world).
fn save_folders(c: &Config) -> Vec<String> {
    let mut v: Vec<String> = MAPS.iter().map(|(m, _)| m.to_string()).collect();
    v.extend(c.custom_maps.iter().map(|m| m.map.clone()));
    v
}

/// Packs every map's saved world, the cluster folder (what players carry between maps)
/// and the server's ini files into backups/.
pub async fn backup(c: &Config, reason: &str) -> Result<String, String> {
    let saved = c.saved_dir();
    let mut parts: Vec<String> = save_folders(c).into_iter().filter(|m| saved.join(m).exists()).collect();
    if saved.join("Config").exists() {
        parts.push("Config".into());
    }
    let has_cluster = c.cluster_dir().exists();
    if parts.is_empty() && !has_cluster {
        job_log("no saved world yet; nothing to back up");
        return Ok(String::new());
    }
    std::fs::create_dir_all(c.backups_dir()).map_err(|e| e.to_string())?;
    let name = format!("saves-{}-{reason}.tar.gz", crate::util::stamp());
    let out = c.backups_dir().join(&name).display().to_string();
    let mut args: Vec<String> = vec!["-czf".into(), out, "-C".into(), saved.display().to_string()];
    args.extend(parts);
    if has_cluster {
        args.extend(["-C".into(), c.ark_dir.display().to_string(), "cluster".into()]);
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    run_logged(Path::new("tar"), &args, None).await?;
    job_log(format!("backed up to {name}"));
    prune_backups(c);
    Ok(name)
}

/// Keeps disk usage bounded: retains the 10 newest automatic stop/restart/update backups
/// while leaving manual and pre-restore backups intact (up to 25 total).
fn prune_backups(c: &Config) {
    let all = list_backups(c);
    let mut auto_seen = 0usize;
    for (idx, b) in all.iter().enumerate() {
        let is_auto = b.name.contains("-stop-") || b.name.contains("-restart-") || b.name.ends_with("-restart.tar.gz") || b.name.ends_with("-stop-all.tar.gz") || b.name.ends_with("-update.tar.gz");
        if is_auto {
            auto_seen += 1;
            if auto_seen > 10 {
                let _ = std::fs::remove_file(c.backups_dir().join(&b.name));
                continue;
            }
        }
        if idx >= 25 {
            let _ = std::fs::remove_file(c.backups_dir().join(&b.name));
        }
    }
}

/// Puts a backup's worlds and cluster folder back, keeping the current ones as another
/// backup. Maps that were running start again.
pub async fn restore(c: &Config, name: &str) -> Result<(), String> {
    let file = c.backups_dir().join(name);
    if !valid_backup_name(name) || !file.exists() {
        return Err("no such backup".into());
    }
    let was = running(c).await;
    for m in &was {
        stop(c, m).await?;
    }
    backup(c, "before-restore").await?;
    let saved = c.saved_dir();
    for m in save_folders(c) {
        let _ = std::fs::remove_dir_all(saved.join(m));
    }
    let _ = std::fs::remove_dir_all(c.cluster_dir());
    let file = file.display().to_string();
    // Worlds unpack into Saved/, the cluster folder into the panel's folder.
    run_logged(Path::new("tar"), &["-xzf", &file, "-C", &saved.display().to_string(), "--exclude=cluster"], None).await?;
    let _ = run_logged(Path::new("tar"), &["-xzf", &file, "-C", &c.ark_dir.display().to_string(), "cluster"], None).await;
    job_log(format!("restored {name}"));
    for m in &was {
        start(c, m).await?;
    }
    Ok(())
}

pub fn tail(path: &Path, lines: usize) -> Vec<String> {
    let text = std::fs::read(path).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].iter().map(|s| s.to_string()).collect()
}

#[derive(Serialize, Clone)]
pub struct MapLiveResult {
    pub map: String,
    pub title: String,
    pub live_applied: usize,
    pub dynamic_config_ok: bool,
    pub hot_reload_active: bool,
}

#[derive(Serialize, Clone)]
pub struct LiveApplyReport {
    pub maps: Vec<MapLiveResult>,
    pub restart_reasons: Vec<String>,
    pub difficulty_changed: bool,
}

/// Immediately writes updated ini files + `live-settings.kv` for every running map
/// (empty maps first, saving populated maps before applying), triggers ARK's native
/// `ForceUpdateDynamicConfig` over RCON, waits briefly for `liblivemods.so` / `libarkfix.so`
/// to confirm its hot-reload receipt, and records every live-map change in the audit log.
pub async fn apply_live_settings(c: &Config, by: &str, restart_reasons: Vec<String>, difficulty_changed: bool) -> LiveApplyReport {
    let active_maps = running(c).await;
    // Order empty maps before populated maps (canary order).
    let mut with_counts: Vec<(String, usize)> = Vec::with_capacity(active_maps.len());
    for map in active_maps {
        let cnt = rcon_with_timeout(c, &map, "ListPlayers", Duration::from_secs(3))
            .await
            .map(|r| arkrcon::parse_players(&r).len())
            .unwrap_or(0);
        with_counts.push((map, cnt));
    }
    with_counts.sort_by_key(|(_, cnt)| *cnt > 0);

    let mut results = Vec::new();
    for (map, player_count) in with_counts {
        let kv = crate::config::live_settings_kv(c, &map);
        let kv_hash = crate::gate::hash_bytes(kv.as_bytes());
        let title = c.map_info(&map).map(|i| i.title).unwrap_or_else(|| map.clone());

        // Save before change when players are online; abort this map if SaveWorld fails.
        let save_note = if player_count > 0 {
            match crate::gate::save_world_and_wait(c, &map).await {
                Ok(crate::gate::SaveOutcome::Saved { players, ms, .. }) => format!("saved ({players} on, {ms}ms)"),
                Ok(crate::gate::SaveOutcome::Empty) => "empty".into(),
                Err(e) => {
                    crate::gate::record_live_change(c, by, &map, "live_settings", "apply live settings", &kv_hash, "refused", &e);
                    results.push(MapLiveResult {
                        map,
                        title,
                        live_applied: 0,
                        dynamic_config_ok: false,
                        hot_reload_active: false,
                    });
                    continue;
                }
            }
        } else {
            "empty".into()
        };

        let _ = crate::gate::snapshot_known_good(&c.gate_dir(), &c.map_dir(&map), &map, &c.mods.clone(), false);
        let _ = write_server_files(c, &map);
        let _ = write_start_script(c, &map);
        let kv_path = c.live_settings_file(&map);
        let retro_path = c.live_retro_file(&map);
        let applied_path = c.live_applied_file(&map);
        let prev_retro = std::fs::read_to_string(&retro_path).ok();
        let prev_applied = std::fs::read_to_string(&applied_path).ok();
        if let Some(p) = kv_path.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        let tmp = kv_path.with_extension("kv.tmp");
        if std::fs::write(&tmp, &kv).is_ok() {
            let _ = std::fs::rename(&tmp, &kv_path);
        }
        let dyn_ok = rcon(c, &map, "ForceUpdateDynamicConfig").await.is_ok();
        // Wait up to 2.0 s via inotify for liblivemods.so's live-retro.json (or libarkfix.so's live-applied.json).
        let map_dir = c.map_dir(&map);
        let rp = retro_path.clone();
        let ap = applied_path.clone();
        let pr = prev_retro.clone();
        let pa = prev_applied.clone();
        let (live_count, hot_active) = tokio::task::spawn_blocking(move || {
            let names = [ark_contracts::paths::LIVE_RETRO_JSON, ark_contracts::paths::LIVE_APPLIED_JSON];
            let parse_count = |p: &std::path::Path, prev: Option<&str>| -> Option<usize> {
                let cur = std::fs::read_to_string(p).ok()?;
                if prev == Some(cur.as_str()) {
                    return None;
                }
                let v: serde_json::Value = serde_json::from_str(&cur).ok()?;
                Some(v.get("count").and_then(|n| n.as_u64()).unwrap_or(0) as usize)
            };
            crate::wait::wait_until_in_dir(&map_dir, &names, Duration::from_secs(2), || {
                parse_count(&rp, pr.as_deref()).or_else(|| parse_count(&ap, pa.as_deref()))
            })
            .map(|n| (n, true))
            .unwrap_or((0, false))
        })
        .await
        .unwrap_or((0, false));
        let res_tag = if player_count > 0 { "saved_and_applied" } else { "applied" };
        crate::gate::record_live_change(
            c,
            by,
            &map,
            "live_settings",
            "apply live settings",
            &kv_hash,
            res_tag,
            &format!("{save_note}; live_applied={live_count}, hot_reload={hot_active}"),
        );
        results.push(MapLiveResult {
            map,
            title,
            live_applied: live_count,
            dynamic_config_ok: dyn_ok,
            hot_reload_active: hot_active,
        });
    }
    LiveApplyReport { maps: results, restart_reasons, difficulty_changed }
}
#[cfg(test)]
mod job_tests {
    use super::*;

    #[tokio::test]
    async fn a_website_restart_waits_for_a_running_map_job() {
        // 2026-12-07: a deploy restarted the website in the middle of Ragnarok's handover;
        // the job died with it and `ark restart` reported success.
        let id = begin_job("handover Test", "test", Some("JobTestMap")).unwrap();
        let wait = tokio::spawn(jobs_finished());
        tokio::task::yield_now().await;
        assert!(!wait.is_finished(), "shutdown must wait while a map job runs");
        end_job(id, &Ok(()));
        tokio::time::timeout(std::time::Duration::from_secs(5), wait).await.expect("shutdown proceeds once the job ends").unwrap();
    }
}
