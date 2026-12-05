//! Running the ARK server: the systemd user unit, its process numbers from /proc, RCON,
//! and the long jobs (update, backup, restore) that must not overlap because they all
//! touch the same install.
use crate::config::Config;
use serde::Serialize;
use std::path::Path;
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::process::Command;

pub async fn systemctl(args: &[&str]) -> Result<String, String> {
    let out = Command::new("systemctl").arg("--user").args(args).stdin(Stdio::null()).output().await.map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if out.status.success() { Ok(text) } else { Err(format!("{} {}", text, String::from_utf8_lossy(&out.stderr).trim())) }
}

pub async fn is_active(unit: &str) -> bool {
    systemctl(&["is-active", "--quiet", unit]).await.is_ok()
}

pub async fn main_pid(unit: &str) -> Option<u32> {
    systemctl(&["show", "-p", "MainPID", "--value", unit]).await.ok()?.parse().ok().filter(|p| *p != 0)
}

pub async fn rcon(c: &Config, cmd: &str) -> Result<String, String> {
    let (port, pw, cmd) = (c.game.rcon_port, c.game.admin_password.clone(), cmd.to_string());
    tokio::task::spawn_blocking(move || arkrcon::command_at("127.0.0.1", port, &pw, &cmd, Duration::from_secs(30)))
        .await
        .map_err(|e| e.to_string())?
}

/// CPU and memory of the server process, from /proc.
#[derive(Serialize, Default, Clone)]
pub struct ProcStats {
    pub cpu_percent: f64,
    pub ram_mb: f64,
    pub uptime_s: u64,
}

/// The last CPU reading, so each status call reports use since the one before.
static LAST_CPU: Mutex<Option<(u32, u64, Instant)>> = Mutex::new(None);

pub fn proc_stats(pid: u32) -> Option<ProcStats> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // Fields after the command name, which is in parentheses and may contain spaces.
    let f: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    let ticks: u64 = f.get(11)?.parse::<u64>().ok()? + f.get(12)?.parse::<u64>().ok()?;
    let start_ticks: u64 = f.get(19)?.parse().ok()?;
    let hz = 100.0; // USER_HZ on Linux
    let uptime: f64 = std::fs::read_to_string("/proc/uptime").ok()?.split_whitespace().next()?.parse().ok()?;
    let rss_kb: f64 = std::fs::read_to_string(format!("/proc/{pid}/status"))
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(|v| v.split_whitespace().next()?.parse().ok())
        .unwrap_or(0.0);
    let now = Instant::now();
    let mut last = LAST_CPU.lock().unwrap();
    let cpu = match *last {
        Some((p, t, at)) if p == pid && ticks >= t => (ticks - t) as f64 / hz / now.duration_since(at).as_secs_f64().max(0.001) * 100.0,
        _ => 0.0,
    };
    *last = Some((pid, ticks, now));
    Some(ProcStats { cpu_percent: cpu, ram_mb: rss_kb / 1024.0, uptime_s: (uptime - start_ticks as f64 / hz).max(0.0) as u64 })
}

/// A long job's progress, shown on the page while it runs and after.
#[derive(Serialize, Clone)]
pub struct Job {
    pub name: String,
    pub by: String,
    pub running: bool,
    pub ok: Option<bool>,
    pub log: Vec<String>,
}

pub static JOB: Mutex<Option<Job>> = Mutex::new(None);

pub fn job_log(line: impl Into<String>) {
    if let Some(j) = JOB.lock().unwrap().as_mut() {
        j.log.push(line.into());
        let n = j.log.len();
        if n > 400 {
            j.log.drain(..n - 400);
        }
    }
}

/// Claims the job slot, or says what is already running.
pub fn begin_job(name: &str, by: &str) -> Result<(), String> {
    let mut j = JOB.lock().unwrap();
    if let Some(cur) = j.as_ref().filter(|j| j.running) {
        return Err(format!("{} is still running (started by {})", cur.name, cur.by));
    }
    *j = Some(Job { name: name.into(), by: by.into(), running: true, ok: None, log: vec![] });
    Ok(())
}

pub fn end_job(r: &Result<(), String>) {
    if let Err(e) = r {
        job_log(format!("failed: {e}"));
    }
    if let Some(j) = JOB.lock().unwrap().as_mut() {
        j.running = false;
        j.ok = Some(r.is_ok());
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
    let pump = |r: Box<dyn tokio::io::AsyncRead + Unpin + Send>| {
        tokio::spawn(async move {
            let mut lines = BufReader::new(r).lines();
            while let Ok(Some(l)) = lines.next_line().await {
                let l = l.trim().to_string();
                if !l.is_empty() {
                    job_log(l);
                }
            }
        })
    };
    let (a, b) = (pump(Box::new(out)), pump(Box::new(err)));
    let status = child.wait().await.map_err(|e| e.to_string())?;
    let _ = (a.await, b.await);
    if status.success() { Ok(()) } else { Err(format!("{} exited with {status}", program.display())) }
}

/// Saves the world over RCON, asks the server to exit, and waits for the unit to stop.
/// Falls back to systemd stopping it when RCON doesn't answer (still loading, or hung).
pub async fn stop(c: &Config) -> Result<(), String> {
    if !is_active(&c.unit).await {
        return Ok(());
    }
    match rcon(c, "SaveWorld").await {
        Ok(r) => job_log(format!("SaveWorld: {r}")),
        Err(e) => job_log(format!("SaveWorld over RCON failed ({e}); stopping without a fresh save")),
    }
    let _ = rcon(c, "DoExit").await;
    for _ in 0..60 {
        if !is_active(&c.unit).await {
            job_log("server stopped");
            return Ok(());
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    job_log("server didn't exit in 60 s; stopping the unit");
    systemctl(&["stop", &c.unit]).await.map(|_| ())
}

pub async fn start(c: &Config) -> Result<(), String> {
    let exe = c.server_dir().join("ShooterGame/Binaries/Linux/ShooterGameServer");
    if !exe.exists() {
        return Err("the server isn't installed yet; run Update first".into());
    }
    write_start_script(c)?;
    systemctl(&["start", &c.unit]).await?;
    job_log("server starting; loading the map takes a minute or two");
    Ok(())
}

pub fn write_start_script(c: &Config) -> Result<(), String> {
    let path = c.start_script();
    std::fs::write(&path, crate::config::start_script(c)).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Installs or updates the server files with SteamCMD (app 376030).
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

/// Packs the saved worlds (and the server's ini files) into backups/.
pub async fn backup(c: &Config, reason: &str) -> Result<String, String> {
    let saved = c.server_dir().join("ShooterGame/Saved");
    if !c.saves_dir().exists() {
        job_log("no saved world yet; nothing to back up");
        return Ok(String::new());
    }
    std::fs::create_dir_all(c.backups_dir()).map_err(|e| e.to_string())?;
    let name = format!("saves-{}-{reason}.tar.gz", crate::stamp());
    let out = c.backups_dir().join(&name);
    let out = out.display().to_string();
    let mut parts = vec!["-czf", &out, "SavedArks"];
    if saved.join("Config").exists() {
        parts.push("Config");
    }
    run_logged(Path::new("tar"), &parts, Some(&saved)).await?;
    job_log(format!("backed up to {name}"));
    Ok(name)
}

/// Puts a backup's saved worlds back, keeping the current ones as another backup.
pub async fn restore(c: &Config, name: &str) -> Result<(), String> {
    let file = c.backups_dir().join(name);
    if !valid_backup_name(name) || !file.exists() {
        return Err("no such backup".into());
    }
    stop(c).await?;
    backup(c, "before-restore").await?;
    let saved = c.server_dir().join("ShooterGame/Saved");
    let _ = std::fs::remove_dir_all(c.saves_dir());
    let file = file.display().to_string();
    run_logged(Path::new("tar"), &["-xzf", &file, "SavedArks"], Some(&saved)).await?;
    job_log(format!("restored {name}"));
    start(c).await
}

pub fn tail(path: &Path, lines: usize) -> Vec<String> {
    let text = std::fs::read(path).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].iter().map(|s| s.to_string()).collect()
}
