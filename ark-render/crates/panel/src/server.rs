//! Running the cluster: one systemd service per map (`ark-map@<map>`), their numbers
//! from cgroups, RCON, and the long jobs (start, stop, update, backup, restore).
use crate::config::{Config, MAPS};
#[cfg(unix)]
use std::path::PathBuf;
use serde::Serialize;
use std::collections::BTreeSet;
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
    // A map started here is a live map: enable it so it returns after a reboot too. Best-effort
    // (the boot sync in `ark serve` re-checks every cluster map); the start already succeeded.
    match crate::bootsync::set_unit_enabled(&c.unit(map), true).await {
        Ok(_) => job_log(format!("{map}: enabled at boot")),
        Err(e) => job_log(format!("{map}: WARNING could not enable at boot ({e}); it will not return after a reboot until fixed (deploy/cpu-priority.sh installs the polkit + sudoers rules)")),
    }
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
    name.starts_with("saves-")
        && name.ends_with(".tar.gz")
        && !name.contains("..")
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'))
}

/// True for safety backups (`pre-mod`, `pre-restore`, `before-restore`, `manual`) that
/// automatic pruning preserves separately from routine stop/restart/update snapshots.
pub fn is_protected_backup_reason(name: &str) -> bool {
    name.contains("-pre-mod-")
        || name.ends_with("-pre-mod.tar.gz")
        || name.contains("-pre-restore-")
        || name.ends_with("-pre-restore.tar.gz")
        || name.contains("-before-restore-")
        || name.ends_with("-before-restore.tar.gz")
        || name.contains("-manual-")
        || name.ends_with("-manual.tar.gz")
}

/// Picks the newest valid backup filename dedicated to `map` (`saves-*-<map>.tar.gz`).
pub fn find_latest_map_backup(names: &[String], map: &str) -> Option<String> {
    let suffix = format!("-{map}.tar.gz");
    names
        .iter()
        .filter(|n| valid_backup_name(n) && n.ends_with(&suffix))
        .max()
        .cloned()
}

/// Selects only the entries belonging to `map` from a `tar -tzf` listing.
/// Returns `(extract_into_ark_dir, entries)`.
fn select_map_restore_entries(entries: &[String], map: &str) -> (bool, Vec<String>) {
    let maps_saved = format!("maps/{map}/SavedArks");
    let maps_saved_slash = format!("{maps_saved}/");
    let maps_live_mods = format!("maps/{map}/{}", ark_contracts::paths::LIVE_MODS_TXT);
    let srv_map_prefix = format!("server/ShooterGame/Saved/{map}/");
    let srv_shared_ark = format!("server/ShooterGame/Saved/SavedArks/{map}.ark");
    let srv_shared_prefix = "server/ShooterGame/Saved/SavedArks/";

    let mut ark_dir_entries = Vec::new();
    let mut has_map_specific = false;
    for raw in entries {
        let clean = raw.strip_prefix("./").unwrap_or(raw);
        let map_specific = clean == maps_saved
            || clean.starts_with(&maps_saved_slash)
            || clean == maps_live_mods
            || clean.starts_with(&srv_map_prefix)
            || clean == srv_shared_ark;
        let shared_player_or_tribe = clean.starts_with(srv_shared_prefix)
            && (clean.ends_with(".arkprofile")
                || clean.ends_with(".arktribe")
                || clean.ends_with(".tribebak"));
        if map_specific {
            has_map_specific = true;
            ark_dir_entries.push(raw.clone());
        } else if shared_player_or_tribe {
            ark_dir_entries.push(raw.clone());
        }
    }
    if has_map_specific {
        return (true, ark_dir_entries);
    }

    // Legacy full-cluster backup archives rooted at `Saved/`.
    let saved_map_prefix = format!("{map}/");
    let saved_dir_entries: Vec<String> = entries
        .iter()
        .filter(|raw| raw.strip_prefix("./").unwrap_or(raw).starts_with(&saved_map_prefix))
        .cloned()
        .collect();
    (false, saved_dir_entries)
}

fn collect_map_backup_rel_paths(c: &Config, map: &str) -> Vec<String> {
    let mut rel_paths = Vec::new();
    if let Some(save_file) = c.map_save_file(map)
        && let Some(src_dir) = save_file.parent()
        && let Ok(rel_dir) = src_dir.strip_prefix(&c.ark_dir)
    {
        let rel_dir_s = rel_dir.to_string_lossy().replace('\\', "/");
        let main_ark = format!("{map}.ark");
        if let Ok(rd) = std::fs::read_dir(src_dir) {
            let mut names: Vec<String> = rd
                .filter_map(|e| e.ok())
                .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| {
                    *n == main_ark
                        || n.ends_with(".arkprofile")
                        || n.ends_with(".arktribe")
                        || n.ends_with(".tribebak")
                })
                .collect();
            names.sort();
            for n in names {
                rel_paths.push(format!("{rel_dir_s}/{n}"));
            }
        }
    }
    if c.map_dir(map).join("SavedArks").is_dir() {
        rel_paths.push(format!("maps/{map}/SavedArks"));
    }
    if c.live_mods_file(map).is_file() {
        rel_paths.push(format!("maps/{map}/{}", ark_contracts::paths::LIVE_MODS_TXT));
    }
    rel_paths
}

async fn tar_list_entries(archive: &Path) -> Result<Vec<String>, String> {
    let out = Command::new("tar")
        .args(["-tzf"])
        .arg(archive)
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|e| format!("tar -tzf {}: {e}", archive.display()))?;
    if !out.status.success() {
        return Err(format!(
            "tar -tzf {} failed: {}",
            archive.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect())
}

/// Fast (<1 s) single-map save backup: archives ONLY `map`'s live `.ark` + `.arkprofile` +
/// `.arktribe` + `.tribebak` (plus `maps/<map>/SavedArks` if present) and `maps/<map>/live-mods.txt`
/// into `backups/saves-<YYYYmmdd-HHMMSS>-<reason>-<map>.tar.gz`.
pub async fn backup_map_fast(c: &Config, map: &str, reason: &str) -> Result<String, String> {
    if c.map_info(map).is_none() {
        return Err(format!("unknown cluster map '{map}'"));
    }
    let rel_paths = collect_map_backup_rel_paths(c, map);
    if rel_paths.is_empty() {
        job_log(format!("{map}: no saved world yet; nothing to back up"));
        return Ok(String::new());
    }
    std::fs::create_dir_all(c.backups_dir()).map_err(|e| e.to_string())?;
    let name = format!("saves-{}-{reason}-{map}.tar.gz", crate::util::stamp());
    let out = c.backups_dir().join(&name).display().to_string();
    let mut args: Vec<String> = vec!["-czf".into(), out, "-C".into(), c.ark_dir.display().to_string()];
    args.extend(rel_paths);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run_logged(Path::new("tar"), &arg_refs, None).await?;
    job_log(format!("{map}: backed up to {name}"));
    prune_after(c, reason);
    Ok(name)
}

/// Fast single-map restore (~15 s, never touches any other map on the cluster):
/// resolves `name` (`"latest"` picks the newest backup for `map`), stops ONLY `map` if running,
/// takes a `pre-restore` safety backup of `map`, extracts ONLY `map`'s save files and
/// `live-mods.txt`, and starts ONLY `map`.
pub async fn restore_map_fast(c: &Config, map: &str, name: &str) -> Result<String, String> {
    let map = c.resolve_map(map)?.map;
    let backup_name = if name.is_empty() || name.eq_ignore_ascii_case("latest") {
        let all_names: Vec<String> = list_backups(c).into_iter().map(|b| b.name).collect();
        if let Some(found) = find_latest_map_backup(&all_names, &map) {
            found
        } else {
            let mut matched = None;
            for cand in &all_names {
                if !valid_backup_name(cand) {
                    continue;
                }
                if let Ok(entries) = tar_list_entries(&c.backups_dir().join(cand)).await
                    && !select_map_restore_entries(&entries, &map).1.is_empty()
                {
                    matched = Some(cand.clone());
                    break;
                }
            }
            matched.ok_or_else(|| format!("no backup found containing saves for {map}"))?
        }
    } else {
        let file = c.backups_dir().join(name);
        if !valid_backup_name(name) || !file.is_file() {
            return Err(format!("no such backup '{name}'"));
        }
        name.to_string()
    };

    let file = c.backups_dir().join(&backup_name);
    let entries = tar_list_entries(&file).await?;
    let (extract_into_ark_dir, selected) = select_map_restore_entries(&entries, &map);
    if selected.is_empty() {
        return Err(format!("backup {backup_name} does not contain save files for {map}"));
    }

    if is_active(&c.unit(&map)).await {
        stop(c, &map).await?;
    }
    backup_map_fast(c, &map, "pre-restore").await.map_err(|e| format!("{map}: nothing restored and the map is stopped, the safety copy failed: {e}"))?;

    let extract_root = if extract_into_ark_dir {
        c.ark_dir.clone()
    } else {
        c.saved_dir()
    };
    std::fs::create_dir_all(&extract_root).map_err(|e| e.to_string())?;
    let mut args: Vec<String> = vec![
        "-xzf".into(),
        file.display().to_string(),
        "-C".into(),
        extract_root.display().to_string(),
    ];
    args.extend(selected);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run_logged(Path::new("tar"), &arg_refs, None).await?;
    job_log(format!("{map}: restored from {backup_name}"));
    start(c, &map).await?;
    Ok(backup_name)
}

/// Every map's save folder, in or out of the cluster now (a map taken out keeps its world).
fn save_folders(c: &Config) -> Vec<String> {
    let mut v: Vec<String> = MAPS.iter().map(|(m, _)| m.to_string()).collect();
    v.extend(c.custom_maps.iter().map(|m| m.map.clone()));
    v
}

fn ark_rel(c: &Config, p: &Path) -> Option<String> {
    p.strip_prefix(&c.ark_dir).ok().map(|r| r.to_string_lossy().replace('\\', "/"))
}

/// Every path a full backup archives, relative to `ark_dir`: each map's live world through
/// `collect_map_backup_rel_paths` (the one owner of "where a map's world lives", so a map
/// whose world is in `Saved/SavedArks/` is backed up from there, not from a stale per-map
/// folder), each map's and the shared `Config`, the cluster transfer folder, and the cluster's own files.
fn full_backup_rel_paths(c: &Config) -> Vec<String> {
    let mut parts = BTreeSet::new();
    for m in save_folders(c) {
        parts.extend(collect_map_backup_rel_paths(c, &m));
        let cfg = c.saved_dir().join(&m).join("Config");
        if cfg.is_dir() && let Some(r) = ark_rel(c, &cfg) { parts.insert(r); }
    }
    let shared = c.saved_dir().join("Config");
    if shared.is_dir() && let Some(r) = ark_rel(c, &shared) { parts.insert(r); }
    if c.cluster_dir().is_dir() {
        parts.insert("cluster".into());
    }
    for name in ["server.json", "private.json", "server-base.json"] {
        if c.ark_dir.join(name).is_file() {
            parts.insert(name.into());
        }
    }
    parts.into_iter().collect()
}

/// Packs every map's live world, the cluster folder (what players carry between maps)
/// and the server's ini files into backups/, paths relative to `ark_dir`.
pub async fn backup(c: &Config, reason: &str) -> Result<String, String> {
    let parts = full_backup_rel_paths(c);
    if parts.is_empty() {
        job_log("no saved world yet; nothing to back up");
        return Ok(String::new());
    }
    std::fs::create_dir_all(c.backups_dir()).map_err(|e| e.to_string())?;
    let name = format!("saves-{}-{reason}.tar.gz", crate::util::stamp());
    let out = c.backups_dir().join(&name).display().to_string();
    let mut args: Vec<String> = vec!["-czf".into(), out, "-C".into(), c.ark_dir.display().to_string()];
    args.extend(parts);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    run_logged(Path::new("tar"), &args, None).await?;
    job_log(format!("backed up to {name}"));
    prune_after(c, reason);
    Ok(name)
}

fn backups_to_prune(sorted_newest_first: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut auto_seen = 0usize;
    let mut protected_seen = 0usize;
    let mut other_seen = 0usize;
    for name in sorted_newest_first {
        if is_protected_backup_reason(name) {
            protected_seen += 1;
            if protected_seen > 25 {
                out.push(name.clone());
            }
            continue;
        }
        let is_auto = name.contains("-stop-")
            || name.contains("-restart-")
            || name.ends_with("-restart.tar.gz")
            || name.ends_with("-stop-all.tar.gz")
            || name.ends_with("-update.tar.gz");
        if is_auto {
            auto_seen += 1;
            if auto_seen > 10 {
                out.push(name.clone());
                continue;
            }
        }
        other_seen += 1;
        if other_seen > 25 {
            out.push(name.clone());
        }
    }
    out
}

/// The safety copy a restore takes never prunes: it could delete the archive being restored.
fn prune_after(c: &Config, reason: &str) {
    if !reason.ends_with("restore") {
        prune_backups(c);
    }
}

/// Keeps disk usage bounded: retains the 10 newest automatic stop/restart/update backups
/// while preserving manual, pre-mod, and pre-restore backups separately (up to 25 each).
fn prune_backups(c: &Config) {
    let names: Vec<String> = list_backups(c).into_iter().map(|b| b.name).collect();
    for name in backups_to_prune(&names) {
        let _ = std::fs::remove_file(c.backups_dir().join(name));
    }
}

/// Puts back the worlds and cluster folder a backup holds, keeping the current ones as
/// another backup; whatever it does not hold stays. Maps that were running start again. New archives are rooted at `ark_dir`
/// (`server/...`, `maps/...`, `cluster/`); old ones are rooted at `Saved/` plus `cluster/`.
pub async fn restore(c: &Config, name: &str) -> Result<(), String> {
    let file = c.backups_dir().join(name);
    if !valid_backup_name(name) || !file.exists() {
        return Err("no such backup".into());
    }
    let entries = tar_list_entries(&file).await?;
    let new_layout = entries.iter().any(|e| {
        let cl = e.strip_prefix("./").unwrap_or(e);
        cl.starts_with("server/") || cl.starts_with("maps/")
    });
    let was = running(c).await;
    for m in &was {
        stop(c, m).await?;
    }
    backup(c, "before-restore").await.map_err(|e| format!("nothing restored and the maps are stopped, the safety copy failed: {e}"))?;
    let saved = c.saved_dir();
    // What the archive puts back, relative to ark_dir (old archives are rooted at `Saved/`).
    let held: BTreeSet<String> = entries
        .iter()
        .map(|e| {
            let e = e.strip_prefix("./").unwrap_or(e);
            if new_layout || e.starts_with("cluster/") { e.to_string() } else { format!("server/ShooterGame/Saved/{e}") }
        })
        .collect();
    let has_cluster = held.iter().any(|e| e.starts_with("cluster/"));
    if has_cluster {
        let _ = std::fs::remove_dir_all(c.cluster_dir());
    }
    let archive = file.display().to_string();
    if new_layout {
        // Everything unpacks back where it came from, relative to ark_dir; the cluster's own files
        // stay out so a restore can never clobber the running server's settings.
        run_logged(Path::new("tar"), &["-xzf", &archive, "-C", &c.ark_dir.display().to_string(), "--exclude=panel.json", "--exclude=server.json", "--exclude=private.json", "--exclude=server-base.json"], None).await?;
    } else {
        // Legacy full-cluster archives: worlds unpack into Saved/, cluster into ark_dir.
        run_logged(Path::new("tar"), &["-xzf", &archive, "-C", &saved.display().to_string(), "--exclude=cluster"], None).await?;
        if has_cluster {
            run_logged(Path::new("tar"), &["-xzf", &archive, "-C", &c.ark_dir.display().to_string(), "cluster"], None).await?;
        }
    }
    // A restored world's other copy goes, or a newer file there would pass for the live one.
    for m in save_folders(c) {
        let spots = [format!("server/ShooterGame/Saved/SavedArks/{m}.ark"), format!("server/ShooterGame/Saved/{m}/{m}.ark")];
        if spots.iter().any(|s| held.contains(s)) {
            for other in spots.iter().filter(|s| !held.contains(*s)) {
                match std::fs::remove_file(c.ark_dir.join(other)) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("remove {other}: {e}")),
                    _ => {}
                }
            }
        }
    }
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
    /// How many settings the running game was read back for.
    pub settings_read: u64,
    /// One sentence per setting the game does not hold as asked.
    pub not_taken: Vec<String>,
    pub ok: bool,
}

#[derive(Serialize, Clone)]
pub struct LiveApplyReport {
    pub maps: Vec<MapLiveResult>,
    pub restart_reasons: Vec<String>,
    pub difficulty_changed: bool,
}

/// How long a map gets to apply a new `live-settings.kv` and read it back (`livemods` waits three seconds in between).
const READ_BACK_WAIT: Duration = Duration::from_secs(12);

/// The map's report on the settings file written at `at` or later: how many values it read, and which are not as asked.
fn read_back(path: &Path, at: std::time::SystemTime) -> Option<(u64, Vec<String>)> {
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    let mtime = Duration::new(v["mtime_s"].as_u64()?, v["mtime_ns"].as_u64()? as u32);
    if mtime < at.duration_since(std::time::UNIX_EPOCH).ok()? {
        return None;
    }
    let text = |row: &serde_json::Value, key: &str| row[key].as_str().unwrap_or("?").to_string();
    let wrong = v["differ"].as_array()?.iter().map(|d| format!("{} is {} in the game, not {}", text(d, "property"), text(d, "got"), text(d, "want"))).collect();
    Some((v["read"].as_u64()?, wrong))
}

/// Immediately writes updated ini files + `live-settings.kv` for every running map
/// (empty maps first, saving populated maps before applying), waits for `liblivemods.so` to read every value
/// back from the game's memory (`live-readback.json`), and records every live-map change in the audit log.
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
                    let why = format!("the world could not be saved first, so nothing was changed ({e})");
                    results.push(MapLiveResult { map, title, settings_read: 0, not_taken: vec![why], ok: false });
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
        if let Some(p) = kv_path.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        let tmp = kv_path.with_extension("kv.tmp");
        let written = std::fs::write(&tmp, &kv).and_then(|()| std::fs::rename(&tmp, &kv_path)).and_then(|()| std::fs::metadata(&kv_path)?.modified());
        let (settings_read, not_taken) = match written {
            Ok(at) => {
                let map_dir = c.map_dir(&map);
                tokio::task::spawn_blocking(move || {
                    let name = ark_contracts::paths::LIVE_READBACK_JSON;
                    crate::wait::wait_until_in_dir(&map_dir, &[name], READ_BACK_WAIT, || read_back(&map_dir.join(name), at))
                })
                .await
                .ok()
                .flatten()
                .unwrap_or_else(|| (0, vec!["it did not report what the game holds, so nothing is known to have changed".into()]))
            }
            Err(e) => (0, vec![format!("its settings file could not be written ({e})")]),
        };
        let ok = not_taken.is_empty();
        let detail = if ok { format!("the game holds all {settings_read} settings") } else { not_taken.join("; ") };
        crate::gate::record_live_change(
            c,
            by,
            &map,
            "live_settings",
            "apply live settings",
            &kv_hash,
            if ok { "applied" } else { "not_taken" },
            &format!("{save_note}; {detail}"),
        );
        results.push(MapLiveResult { map, title, settings_read, not_taken, ok });
    }
    LiveApplyReport { maps: results, restart_reasons, difficulty_changed }
}
#[cfg(test)]
mod job_tests {
    use super::*;

    #[test]
    fn a_read_back_counts_only_for_the_file_it_read_and_names_what_did_not_take() {
        let dir = std::env::temp_dir().join(format!("ark-readback-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(ark_contracts::paths::LIVE_READBACK_JSON);
        let at = |s| std::time::UNIX_EPOCH + Duration::from_secs(s);
        assert_eq!(read_back(&path, at(5)), None);
        std::fs::write(&path, r#"{"mtime_s":5,"mtime_ns":0,"read":380,"differ":[{"setting":"egghatchspeedmultiplier","property":"EggHatchSpeedMultiplier","want":"120","got":"2"}],"overridden":[],"nowhere":[]}"#).unwrap();
        assert_eq!(read_back(&path, at(6)), None);
        assert_eq!(read_back(&path, at(5)), Some((380, vec!["EggHatchSpeedMultiplier is 2 in the game, not 120".to_string()])));
        std::fs::remove_dir_all(&dir).unwrap();
    }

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

    #[test]
    fn finds_latest_map_backup_and_preserves_pre_mod_backups_during_prune() {
        let names = vec![
            "saves-20261208-031500-pre-mod-Ragnarok.tar.gz".to_string(),
            "saves-20261208-031400-pre-mod-TheIsland.tar.gz".to_string(),
            "saves-20261208-020000-pre-restore-TheIsland.tar.gz".to_string(),
            "saves-20261207-230000-restart-TheIsland.tar.gz".to_string(),
            "saves-20261208-032000-manual.tar.gz".to_string(),
        ];
        assert_eq!(
            find_latest_map_backup(&names, "TheIsland"),
            Some("saves-20261208-031400-pre-mod-TheIsland.tar.gz".to_string())
        );
        assert_eq!(
            find_latest_map_backup(&names, "Ragnarok"),
            Some("saves-20261208-031500-pre-mod-Ragnarok.tar.gz".to_string())
        );
        assert_eq!(find_latest_map_backup(&names, "Gen2"), None);

        assert!(is_protected_backup_reason("saves-20261208-031400-pre-mod-TheIsland.tar.gz"));
        assert!(is_protected_backup_reason("saves-20261208-031400-pre-restore-TheIsland.tar.gz"));
        assert!(is_protected_backup_reason("saves-20261208-031400-before-restore.tar.gz"));
        assert!(is_protected_backup_reason("saves-20261208-031400-manual.tar.gz"));
        assert!(!is_protected_backup_reason("saves-20261208-031400-restart-TheIsland.tar.gz"));
        assert!(!is_protected_backup_reason("saves-20261208-031400-stop-TheIsland.tar.gz"));

        // 30 routine restart backups must NEVER evict a pre-mod backup.
        let mut all = Vec::new();
        for i in (1..=30).rev() {
            all.push(format!("saves-20261208-{i:06}-restart-TheIsland.tar.gz"));
        }
        all.push("saves-20261201-010000-pre-mod-TheIsland.tar.gz".to_string());
        let pruned = backups_to_prune(&all);
        assert_eq!(pruned.len(), 20, "only the 20 oldest auto restarts should be pruned");
        assert!(
            !pruned.iter().any(|n| n.contains("-pre-mod-")),
            "pre-mod backup must survive auto-backup pruning"
        );
    }

    #[test]
    fn select_map_restore_entries_isolates_target_map_files_only() {
        let entries = vec![
            "server/ShooterGame/Saved/SavedArks/TheIsland.ark".to_string(),
            "server/ShooterGame/Saved/SavedArks/Ragnarok.ark".to_string(),
            "server/ShooterGame/Saved/SavedArks/76561198000000001.arkprofile".to_string(),
            "server/ShooterGame/Saved/SavedArks/123456.arktribe".to_string(),
            "maps/TheIsland/live-mods.txt".to_string(),
            "maps/Ragnarok/live-mods.txt".to_string(),
        ];
        let (is_ark_dir, picked) = select_map_restore_entries(&entries, "TheIsland");
        assert!(is_ark_dir);
        assert_eq!(
            picked,
            vec![
                "server/ShooterGame/Saved/SavedArks/TheIsland.ark",
                "server/ShooterGame/Saved/SavedArks/76561198000000001.arkprofile",
                "server/ShooterGame/Saved/SavedArks/123456.arktribe",
                "maps/TheIsland/live-mods.txt",
            ]
        );

        // A Ragnarok-only backup with shared profiles must NOT falsely match TheIsland.
        let rag_only = vec![
            "server/ShooterGame/Saved/SavedArks/Ragnarok.ark".to_string(),
            "server/ShooterGame/Saved/SavedArks/76561198000000001.arkprofile".to_string(),
            "maps/Ragnarok/live-mods.txt".to_string(),
        ];
        assert!(select_map_restore_entries(&rag_only, "TheIsland").1.is_empty());
    }

    /// A made-up ARK folder. `cluster_maps` is emptied so no restore can see, stop or start a
    /// real `ark-map@*` unit on the machine running the test.
    fn made_up_ark(tag: &str) -> (Config, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!("openark-{tag}-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut c = crate::config::tests::sample_config();
        c.ark_dir = root.clone();
        c.maps = vec![];
        (c, root)
    }

    fn put(root: &Path, rel: &str, body: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    fn read(root: &Path, rel: &str) -> String {
        std::fs::read_to_string(root.join(rel)).unwrap_or_else(|_| "<gone>".into())
    }

    fn pack(root: &Path, name: &str, base: &str, parts: &[&str]) {
        std::fs::create_dir_all(root.join("backups")).unwrap();
        let ok = std::process::Command::new("tar")
            .arg("-czf")
            .arg(root.join("backups").join(name))
            .arg("-C")
            .arg(root.join(base))
            .args(parts)
            .status()
            .unwrap();
        assert!(ok.success());
    }

    #[tokio::test]
    async fn restore_only_removes_what_the_archive_puts_back() {
        let (c, root) = made_up_ark("restore-scope");
        let saved = "server/ShooterGame/Saved";
        let island = format!("{saved}/SavedArks/TheIsland.ark");
        let rag = format!("{saved}/SavedArks/Ragnarok.ark");
        put(&root, &rag, "old rag");
        pack(&root, "saves-20261225-010000-pre-mod-Ragnarok.tar.gz", "", &[&rag]);
        // An older archive rooted at `Saved/`, again with one map and no cluster folder.
        put(&root, "legacy/Ragnarok/Ragnarok.ark", "legacy rag");
        pack(&root, "saves-20261225-000000-manual.tar.gz", "legacy", &["Ragnarok"]);

        for (name, restored_to, want) in [
            ("saves-20261225-010000-pre-mod-Ragnarok.tar.gz", rag.clone(), "old rag"),
            ("saves-20261225-000000-manual.tar.gz", format!("{saved}/Ragnarok/Ragnarok.ark"), "legacy rag"),
        ] {
            put(&root, &island, "island");
            put(&root, &format!("{saved}/TheIsland/TheIsland.ark"), "island second copy");
            put(&root, &rag, "new rag");
            put(&root, "cluster/transfer.bin", "carried dino");
            restore(&c, name).await.unwrap();
            assert_eq!(read(&root, &restored_to), want, "{name}");
            assert_eq!(read(&root, &island), "island", "{name} took TheIsland's world");
            assert_eq!(read(&root, &format!("{saved}/TheIsland/TheIsland.ark")), "island second copy", "{name}");
            assert_eq!(read(&root, "cluster/transfer.bin"), "carried dino", "{name} took the cluster folder");
            if restored_to != rag {
                assert_eq!(read(&root, &rag), "<gone>", "{name}: a newer world elsewhere would shadow the restored one");
            }
        }

        // An archive with the cluster folder does replace it, so later uploads don't linger.
        put(&root, "cluster/transfer.bin", "then");
        pack(&root, "saves-20261225-020000-manual.tar.gz", "", &["cluster"]);
        put(&root, "cluster/later.bin", "later");
        restore(&c, "saves-20261225-020000-manual.tar.gz").await.unwrap();
        assert_eq!(read(&root, "cluster/transfer.bin"), "then");
        assert_eq!(read(&root, "cluster/later.bin"), "<gone>");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn the_safety_copy_never_prunes_the_backup_being_restored() {
        let (mut c, root) = made_up_ark("restore-prune");
        c.custom_maps = vec![serde_json::from_value(serde_json::json!({"map": "RestoreTestMap", "title": "Restore Test", "mod_id": "1"})).unwrap()];
        let world = "server/ShooterGame/Saved/SavedArks/RestoreTestMap.ark";
        // The oldest of the 25 protected backups that are kept: one more pushes it out.
        let chosen = "saves-20261201-000000-pre-mod-RestoreTestMap.tar.gz";
        put(&root, world, "old world");
        pack(&root, chosen, "", &[world]);
        for i in 0..24 {
            put(&root, &format!("backups/saves-20261202-{i:06}-manual.tar.gz"), "x");
        }
        let kept = std::fs::read(root.join("backups").join(chosen)).unwrap();
        for one_map in [true, false] {
            put(&root, world, "current world");
            std::fs::write(root.join("backups").join(chosen), &kept).unwrap();
            let got = if one_map {
                restore_map_fast(&c, "RestoreTestMap", chosen).await.map(drop)
            } else {
                restore(&c, chosen).await
            };
            assert!(root.join("backups").join(chosen).exists(), "one_map={one_map}: the chosen backup was pruned: {got:?}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn one_map_restore_stops_when_the_safety_copy_fails() {
        use std::os::unix::fs::PermissionsExt;
        let (mut c, root) = made_up_ark("restore-nocopy");
        c.custom_maps = vec![serde_json::from_value(serde_json::json!({"map": "RestoreTestMap", "title": "Restore Test", "mod_id": "1"})).unwrap()];
        let world = "server/ShooterGame/Saved/SavedArks/RestoreTestMap.ark";
        put(&root, world, "old world");
        pack(&root, "saves-20261225-010000-manual-RestoreTestMap.tar.gz", "", &[world]);
        put(&root, world, "current world");
        // No new file fits in backups/, as on a full backups disk (not true for root).
        let mode = |m| std::fs::set_permissions(root.join("backups"), std::fs::Permissions::from_mode(m)).unwrap();
        mode(0o555);
        let got = restore_map_fast(&c, "RestoreTestMap", "latest").await;
        mode(0o755);
        assert_eq!(read(&root, world), "current world", "overwritten with no safety copy: {got:?}");
        let e = got.unwrap_err();
        assert!(e.contains("safety copy"), "{e}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn full_backup_contains_each_maps_live_world() {
        let root = std::env::temp_dir().join(format!("openark-full-backup-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut c = crate::config::tests::sample_config();
        c.ark_dir = root.clone();
        let write = |rel: &str, body: &str| {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        };
        // Dec 13 layout: the live Island world is in SavedArks; the per-map copy is stale.
        write("server/ShooterGame/Saved/TheIsland/TheIsland.ark", "stale");
        std::thread::sleep(Duration::from_millis(20));
        write("server/ShooterGame/Saved/SavedArks/TheIsland.ark", "live island");
        write("server/ShooterGame/Saved/SavedArks/765.arkprofile", "profile");
        write("server/ShooterGame/Saved/Ragnarok/Ragnarok.ark", "live rag");
        write("server/ShooterGame/Saved/TheIsland/Config/LinuxServer/Game.ini", "ini");
        write("server/ShooterGame/Saved/Config/GameUserSettings.ini", "ini");
        write("cluster/data.bin", "cluster");
        write("private.json", "{}");
        write("maps/TheIsland/live-mods.txt", "123");

        let name = backup(&c, "manual").await.unwrap();
        assert!(valid_backup_name(&name), "{name}");
        let entries = tar_list_entries(&c.backups_dir().join(&name)).await.unwrap();
        let has = |want: &str| entries.iter().any(|e| e.strip_prefix("./").unwrap_or(e) == want);
        for m in ["TheIsland", "Ragnarok"] {
            let live = c.map_save_file(m).unwrap();
            let rel = live.strip_prefix(&c.ark_dir).unwrap().to_string_lossy().replace('\\', "/");
            assert!(has(&rel), "full backup lacks {m}'s live world {rel}: {entries:?}");
        }
        assert!(has("server/ShooterGame/Saved/SavedArks/765.arkprofile"), "{entries:?}");
        assert!(!has("server/ShooterGame/Saved/TheIsland/TheIsland.ark"), "stale per-map world backed up instead of the live one: {entries:?}");
        assert!(has("server/ShooterGame/Saved/TheIsland/Config/LinuxServer/Game.ini"), "{entries:?}");
        assert!(has("cluster/data.bin"), "{entries:?}");
        assert!(has("private.json"), "{entries:?}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
