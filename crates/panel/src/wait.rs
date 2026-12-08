//! Event-driven map/testmap waiters (`ark wait <map> ready|stopped|players`) and
//! real-output RCON execution (`run_with_output`), with zero blind sleep loops.
//!
//! - `wait`: streams the unit's systemd journal and server log into one channel, prints
//!   milestones live, and exits non-zero immediately with the reason on stop/crash/fatal.
//! - `run_with_output`: captures real command output when ARK's RCON replies
//!   "Server received, But no response!!" by reading the log delta flushed during the
//!   command, calling the in-process `rcon-exec` bridge (StaticExec / UEngine::Exec /
//!   UE4 reflection) when loaded, or querying the live dino census for dino/state commands.
use crate::config::{self, Config};
use crate::testmap::{self, TestMapEntry};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub struct Target {
    pub title: String,
    pub unit: String,
    pub user_unit: bool,
    pub log_path: PathBuf,
    pub save_paths: Vec<PathBuf>,
    pub state_dir: PathBuf,
    pub rcon_port: u16,
    pub admin_password: String,
}

pub fn target_from_testmap(c: &Config, e: &TestMapEntry) -> Target {
    Target {
        title: format!("testmap:{}", e.name),
        unit: e.unit.clone(),
        user_unit: true,
        log_path: c.server_dir().join("ShooterGame/Saved/Logs").join(&e.log_file),
        save_paths: vec![c.saved_dir().join(&e.save_dir_name).join(format!("{}.ark", e.map))],
        state_dir: e.state_dir.clone(),
        rcon_port: e.rcon_port,
        admin_password: e.admin_password.clone(),
    }
}

pub fn target_from_cluster_map(c: &Config, map: &str) -> Result<Target, String> {
    let info = c.map_info(map).ok_or_else(|| format!("no map called '{map}'"))?;
    let (_, _, rcon_port) = config::ports(&c.game, info.index);
    let fname = format!("{}.ark", info.map);
    Ok(Target {
        title: info.title,
        unit: c.unit(&info.map),
        user_unit: false,
        log_path: c.server_dir().join("ShooterGame/Saved/Logs").join(format!("{}.log", info.map)),
        save_paths: vec![
            c.saved_dir().join("SavedArks").join(&fname),
            c.saved_dir().join(&info.map).join(&fname),
        ],
        state_dir: c.ark_dir.join("maps").join(&info.map),
        rcon_port,
        admin_password: c.game.admin_password.clone(),
    })
}

/// Resolves `<name>` as either a managed testmap or a loose cluster map name.
pub fn resolve_target(c: &Config, name: &str) -> Result<Target, String> {
    if let Some(tm) = testmap::find(&c.ark_dir, name) {
        return Ok(target_from_testmap(c, &tm));
    }
    let norm = |x: &str| x.to_lowercase().replace([' ', '_', '-'], "");
    let want = norm(name);
    let cluster = c.cluster_maps();
    if let Some(m) = cluster.iter().find(|m| norm(&m.map) == want || norm(&m.title) == want) {
        return target_from_cluster_map(c, &m.map);
    }
    let hits: Vec<_> = cluster.iter().filter(|m| norm(&m.map).contains(&want) || norm(&m.title).contains(&want)).collect();
    match hits[..] {
        [one] => target_from_cluster_map(c, &one.map),
        [] => {
            let names: Vec<String> = cluster.iter().map(|m| m.title.clone()).collect();
            let reg = testmap::load_registry(&c.ark_dir);
            let tms: Vec<String> = reg.maps.keys().cloned().collect();
            let tm_note = if tms.is_empty() { String::new() } else { format!("; testmaps: {}", tms.join(", ")) };
            Err(format!("no map or testmap called '{name}'; cluster maps: {}{tm_note}", names.join(", ")))
        }
        _ => Err(format!("'{name}' could be {}", hits.iter().map(|m| m.title.as_str()).collect::<Vec<_>>().join(" or "))),
    }
}

fn systemctl_output(user_unit: bool, args: &[&str]) -> String {
    let mut cmd = Command::new("systemctl");
    if user_unit {
        cmd.arg("--user");
    }
    cmd.args(args).stdin(Stdio::null());
    cmd.output()
        .ok()
        .map(|o| {
            let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if s.is_empty() {
                String::from_utf8_lossy(&o.stderr).trim().to_string()
            } else {
                s
            }
        })
        .unwrap_or_default()
}

fn unit_state(t: &Target) -> String {
    let s = systemctl_output(t.user_unit, &["is-active", &t.unit]);
    if s.is_empty() { "inactive".into() } else { s }
}

fn unit_main_pid(t: &Target) -> Option<u32> {
    systemctl_output(t.user_unit, &["show", "-p", "MainPID", "--value", &t.unit])
        .parse::<u32>()
        .ok()
        .filter(|&p| p > 0)
}

/// Returns the running game server's PID (`child.pid` under `ark supervise`, else `MainPID`).
fn target_child_pid(t: &Target) -> Option<u32> {
    if let Ok(raw) = std::fs::read_to_string(t.state_dir.join("child.pid")) {
        if let Ok(p) = raw.trim().parse::<u32>() {
            if p > 0 && Path::new(&format!("/proc/{p}")).exists() {
                return Some(p);
            }
        }
    }
    unit_main_pid(t)
}

fn rotated_log_index(base_stem: &str, base_ext: &str, file_name: &str) -> Option<u64> {
    let rest = file_name.strip_prefix(base_stem)?.strip_prefix('_')?;
    let digits = rest.strip_suffix(base_ext)?.strip_suffix('.')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok()
}

/// Returns `base_log` plus Unreal Engine's rotated sibling log paths (`<stem>_2.log`, and
/// any existing `<stem>_<N>.log` in the same folder). When a handover standby boots while
/// the old server still holds `<Map>.log` open, UE opens `<Map>_2.log` (or `_3.log`, ...).
pub fn log_sibling_paths(base_log: &Path) -> Vec<PathBuf> {
    let mut out = vec![base_log.to_path_buf()];
    let (Some(parent), Some(stem), Some(ext)) = (
        base_log.parent(),
        base_log.file_stem().and_then(|s| s.to_str()),
        base_log.extension().and_then(|s| s.to_str()),
    ) else {
        return out;
    };
    let mut indexed: Vec<(u64, PathBuf)> = vec![(2, parent.join(format!("{stem}_2.{ext}")))];
    if let Ok(rd) = std::fs::read_dir(parent) {
        for entry in rd.flatten() {
            if let Some(name) = entry.file_name().to_str() {
                if let Some(n) = rotated_log_index(stem, ext, name) {
                    if !indexed.iter().any(|(k, _)| *k == n) {
                        indexed.push((n, entry.path()));
                    }
                }
            }
        }
    }
    indexed.sort_by_key(|(n, _)| *n);
    for (_, p) in indexed {
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

#[cfg(target_os = "linux")]
fn open_log_from_proc(pid: u32, siblings: &[PathBuf]) -> Option<PathBuf> {
    let fd_dir = PathBuf::from(format!("/proc/{pid}/fd"));
    let rd = std::fs::read_dir(fd_dir).ok()?;
    let canon_parent = siblings.first().and_then(|p| p.parent()).and_then(|d| std::fs::canonicalize(d).ok());
    for entry in rd.flatten() {
        let Ok(target) = std::fs::read_link(entry.path()) else { continue };
        if let Some(hit) = siblings.iter().find(|s| **s == target) {
            return Some(hit.clone());
        }
        if let (Some(cp), Some(tp), Some(tname)) = (&canon_parent, target.parent(), target.file_name()) {
            if std::fs::canonicalize(tp).ok().as_ref() == Some(cp) {
                if let Some(hit) = siblings.iter().find(|s| s.file_name() == Some(tname)) {
                    return Some(hit.clone());
                }
            }
        }
    }
    None
}

/// Resolves the log file the running server is actively writing to: checks `/proc/<pid>/fd`
/// first on Linux, then falls back to the newest existing file among `log_sibling_paths`.
pub fn resolve_active_log_path(base_log: &Path, child_pid: Option<u32>) -> PathBuf {
    let siblings = log_sibling_paths(base_log);
    #[cfg(target_os = "linux")]
    if let Some(pid) = child_pid {
        if let Some(open) = open_log_from_proc(pid, &siblings) {
            return open;
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = child_pid;

    siblings
        .into_iter()
        .enumerate()
        .filter_map(|(idx, p)| {
            let mt = std::fs::metadata(&p).ok()?.modified().ok()?;
            Some((mt, idx, p))
        })
        .max_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)))
        .map(|(_, _, p)| p)
        .unwrap_or_else(|| base_log.to_path_buf())
}

fn recent_journal_tail(t: &Target, n: usize) -> String {
    let mut cmd = Command::new("journalctl");
    if t.user_unit {
        cmd.arg("--user");
    }
    cmd.args(["-u", &t.unit, "-n", &n.to_string(), "--no-pager", "-o", "cat"])
        .stdin(Stdio::null());
    cmd.output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

struct ChildGuard(Vec<Child>);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        for c in &mut self.0 {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

enum Ev {
    Journal(String),
    Log(String),
    JournalEof,
    LogEof,
    PidExited,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    FileChanged,
}

fn spawn_journal(t: &Target, tx: mpsc::Sender<Ev>) -> Result<Child, String> {
    let mut cmd = Command::new("journalctl");
    if t.user_unit {
        cmd.arg("--user");
    }
    cmd.args(["-u", &t.unit, "-f", "-n", "0", "-o", "cat"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().map_err(|e| format!("spawn journalctl: {e}"))?;
    let stdout = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx.send(Ev::Journal(line)).is_err() {
                return;
            }
        }
        let _ = tx.send(Ev::JournalEof);
    });
    Ok(child)
}

fn spawn_log_tail(log_paths: &[PathBuf], pid: Option<u32>, from_start: bool, tx: mpsc::Sender<Ev>) -> Result<Child, String> {
    let mut cmd = Command::new("tail");
    if let Some(p) = pid {
        cmd.arg(format!("--pid={p}"));
    }
    cmd.args(["-q", "-n", if from_start { "+1" } else { "0" }, "-F"])
        .args(log_paths)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().map_err(|e| format!("spawn tail: {e}"))?;
    let stdout = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx.send(Ev::Log(line)).is_err() {
                return;
            }
        }
        let _ = tx.send(Ev::LogEof);
    });
    Ok(child)
}

fn spawn_pid_watch(pid: u32, tx: mpsc::Sender<Ev>) -> Option<Child> {
    let mut child = Command::new("tail")
        .args([&format!("--pid={pid}"), "-f", "/dev/null"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // Wait for `tail --pid` on a dedicated watcher thread by checking via a second process wrapper.
    // To keep ChildGuard clean, we instead spawn a pipe reader that gets EOF when tail exits.
    let _ = child.kill();
    let _ = child.wait();
    let mut child = Command::new("tail")
        .args([&format!("--pid={pid}"), "-f", "/dev/null"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut out = child.stdout.take()?;
    std::thread::spawn(move || {
        let mut buf = [0u8; 16];
        let _ = out.read(&mut buf);
        let _ = tx.send(Ev::PidExited);
    });
    Some(child)
}

/// What a server journal line means to a canary: its forked autosave finished, or it crashed.
#[derive(Debug, PartialEq)]
pub enum CanaryEvent {
    Autosave,
    Crash(String),
}

pub fn canary_event(line: &str) -> Option<CanaryEvent> {
    let l = line.trim();
    // A forked save (arkfix since 98da0e0) reports to the journal; the game's own save
    // (older arkfix) to the server log.
    if (l.starts_with("arkfix: background save of ") && l.contains(" done")) || strip_ark_ts(l).starts_with("World Save Complete") {
        return Some(CanaryEvent::Autosave);
    }
    if ["Signal 11 caught", "CRASH CONTAINMENT", "unexpected exit", "CRASH LOOP PREVENTED"].iter().any(|k| l.contains(k)) {
        return Some(CanaryEvent::Crash(l.to_string()));
    }
    None
}

fn file_mtime_and_len(path: &Path) -> Option<((u64, u32), u64)> {
    let meta = std::fs::metadata(path).ok()?;
    let dur = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some(((dur.as_secs(), dur.subsec_nanos()), meta.len()))
}

/// Captures each candidate `.ark` save path's pre-save mtime (newest existing file first).
pub fn snapshot_save_files(paths: &[PathBuf]) -> Vec<(PathBuf, Option<(u64, u32)>)> {
    let mut out: Vec<(PathBuf, Option<(u64, u32)>)> = paths
        .iter()
        .map(|p| (p.clone(), file_mtime_and_len(p).map(|(mt, _)| mt)))
        .collect();
    out.sort_by(|a, b| b.1.cmp(&a.1));
    out
}

/// True only when at least one candidate `.ark` save file has size > 0 and an mtime strictly
/// newer than its pre-save snapshot (or was newly created with size > 0).
pub fn save_file_advanced(before: &[(PathBuf, Option<(u64, u32)>)]) -> bool {
    before.iter().any(|(path, prev_mt)| {
        let Some((now_mt, len)) = file_mtime_and_len(path) else { return false };
        if len == 0 {
            return false;
        }
        match prev_mt {
            Some(prev) => now_mt > *prev,
            None => true,
        }
    })
}

/// True when ARK's RCON reply to `SaveWorld` confirmed the world was saved.
pub fn rcon_save_succeeded(reply: &str) -> bool {
    reply.to_ascii_lowercase().contains("world saved")
}

fn wait_save_file_advanced(before: &[(PathBuf, Option<(u64, u32)>)], timeout: Duration) -> bool {
    if before.is_empty() {
        return false;
    }
    if save_file_advanced(before) {
        return true;
    }
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        #[cfg(target_os = "linux")]
        {
            let rem = deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(250));
            let watch_target = before.iter().find(|(p, _)| p.parent().is_some_and(Path::is_dir));
            let t_wait = Instant::now();
            if let Some((p, _)) = watch_target {
                let _ = wait_file_modified(p, rem);
            }
            if save_file_advanced(before) {
                return true;
            }
            if t_wait.elapsed() < Duration::from_millis(10) {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            std::thread::sleep(Duration::from_millis(50));
        }
        if save_file_advanced(before) {
            return true;
        }
    }
    false
}

/// Follows a server that has just switched to new libraries until it has run `window` and
/// written a world save (forked, or the game's own under an older arkfix). When `trigger_save`
/// is true, actively issues RCON `SaveWorld` right after attaching the journal & log streams so
/// the canary proves saving in ~1 s instead of waiting 15 min for ARK's passive autosave timer.
/// Tails both `<Map>.log` and UE's rotated handover siblings (`<Map>_2.log`, ...) and also
/// verifies RCON `World Saved` + `.ark` disk mtime advancement so log rotation never false-fails
/// and a hung/failed save never false-passes.
/// Fails immediately on the first crash, or when no save completes within `autosave_limit`.
pub fn watch_canary(t: &Target, window: Duration, autosave_limit: Duration, trigger_save: bool) -> Result<(), String> {
    let save_before = snapshot_save_files(&t.save_paths);
    let log_paths = log_sibling_paths(&t.log_path);
    let (tx, rx) = mpsc::channel();
    let journal = spawn_journal(t, tx.clone())?;
    let log = spawn_log_tail(&log_paths, None, false, tx.clone())?;
    let _guard = ChildGuard(vec![journal, log]);
    if trigger_save {
        let port = t.rcon_port;
        let pw = t.admin_password.clone();
        let tx_save = tx.clone();
        std::thread::spawn(move || {
            // Brief settle so journal/tail children open their streams before SaveWorld writes.
            std::thread::sleep(Duration::from_millis(200));
            if let Ok(reply) = arkrcon::command_at("127.0.0.1", port, &pw, "SaveWorld", Duration::from_secs(45)) {
                if rcon_save_succeeded(&reply) && wait_save_file_advanced(&save_before, Duration::from_secs(5)) {
                    let _ = tx_save.send(Ev::Log("World Save Complete (RCON + disk)".into()));
                }
            }
        });
    }
    drop(tx);
    watch_canary_events(&rx, &t.title, window, autosave_limit)
}

fn watch_canary_events(rx: &mpsc::Receiver<Ev>, title: &str, window: Duration, autosave_limit: Duration) -> Result<(), String> {
    let t0 = Instant::now();
    let mut saved = false;
    loop {
        let el = t0.elapsed();
        if saved && el >= window {
            return Ok(());
        }
        let deadline = if saved { window } else { autosave_limit.max(window) };
        if el >= deadline {
            return Err(format!("no autosave within {} s of the switch, so saving on the new libraries is unproven", autosave_limit.as_secs()));
        }
        match rx.recv_timeout(deadline - el) {
            Ok(Ev::Journal(line) | Ev::Log(line)) => match canary_event(&line) {
                Some(CanaryEvent::Autosave) => saved = true,
                Some(CanaryEvent::Crash(why)) => return Err(why),
                None => {}
            },
            Ok(Ev::JournalEof) => return Err(format!("{title}: lost the server journal")),
            Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(format!("{title}: journal follower stopped")),
        }
    }
}

/// CLI entrypoint: `ark wait <map|testmap> ready|stopped|players [--count N | --empty]`.
pub fn cmd_wait(c: &Config, args: &[&str]) -> Result<(), String> {
    if args.len() < 2 {
        return Err("usage: ark wait <map|testmap> ready|stopped|players [--count N | --empty]".into());
    }
    let target = resolve_target(c, args[0])?;
    match args[1] {
        "ready" => wait_ready(&target),
        "stopped" => wait_stopped(&target),
        "players" => {
            let mut min_count = 1usize;
            let mut want_empty = false;
            let mut i = 2;
            while i < args.len() {
                match args[i] {
                    "--empty" => {
                        want_empty = true;
                        min_count = 0;
                        i += 1;
                    }
                    "--count" if i + 1 < args.len() => {
                        min_count = args[i + 1].parse().map_err(|_| "invalid --count")?;
                        want_empty = min_count == 0;
                        i += 2;
                    }
                    other => return Err(format!("unknown option '{other}' for 'ark wait ... players'")),
                }
            }
            wait_players(&target, min_count, want_empty)
        }
        other => Err(format!("unknown wait condition '{other}'; expected ready, stopped, or players")),
    }
}

pub fn wait_ready(t: &Target) -> Result<(), String> {
    let started = Instant::now();
    let st = unit_state(t);
    if !testmap::is_unit_running_state(&st) {
        let tail = recent_journal_tail(t, 12);
        return Err(format!("{} ({}) is {st}\n{tail}", t.title, t.unit));
    }
    if arkrcon::command_at("127.0.0.1", t.rcon_port, &t.admin_password, "ListPlayers", Duration::from_secs(2)).is_ok() {
        println!("[wait 0.0s] {} ready (already online, RCON port {})", t.title, t.rcon_port);
        return Ok(());
    }

    let pid = unit_main_pid(t);
    let active_log = resolve_active_log_path(&t.log_path, target_child_pid(t));
    let (tx, rx) = mpsc::channel();
    let mut guards = ChildGuard(Vec::new());
    guards.0.push(spawn_journal(t, tx.clone())?);
    guards.0.push(spawn_log_tail(&[active_log.clone()], pid, true, tx.clone())?);
    if let Some(p) = pid {
        if let Some(w) = spawn_pid_watch(p, tx.clone()) {
            guards.0.push(w);
        }
    }
    println!("[wait 0.0s] following {} ({}, log {})", t.title, t.unit, active_log.display());

    let fmt_t = || format!("{:.1}s", started.elapsed().as_secs_f64());

    // Re-probe once AFTER streams are attached so we never miss a transition right before subscribe.
    if arkrcon::command_at("127.0.0.1", t.rcon_port, &t.admin_password, "ListPlayers", Duration::from_secs(2)).is_ok() {
        println!("[wait {}] {} ready (RCON answering)", fmt_t(), t.title);
        return Ok(());
    }

    while let Ok(ev) = rx.recv() {
        match ev {
            Ev::Journal(line) => {
                if line.contains("arkfix:") || line.contains("livemods:") || line.contains("modharness:") {
                    println!("[wait {}] [journal] {line}", fmt_t());
                }
                if line.contains("Main process exited")
                    || line.contains("Failed with result")
                    || line.contains("Deactivated successfully")
                    || line.contains("Stopped ")
                {
                    let tail = recent_journal_tail(t, 10);
                    return Err(format!("{} stopped before becoming ready: {line}\n{tail}", t.title));
                }
            }
            Ev::Log(line) => {
                let clean = strip_ark_ts(&line);
                if clean.contains("Primal Game Data Took")
                    || clean.contains("has successfully started!")
                    || clean.contains("Full Startup:")
                    || clean.contains("Number of cores")
                    || clean.contains("ARK Version:")
                {
                    println!("[wait {}] [log] {clean}", fmt_t());
                }
                if clean.contains("Fatal error") || clean.contains("Assertion failed") || clean.contains("Signal 11 caught") {
                    return Err(format!("{} crashed during startup: {clean}", t.title));
                }
                if clean.contains("Full Startup:") || clean.contains("has successfully started!") {
                    // RCON opens a few seconds after these lines and logs nothing when it does,
                    // so ask it until it answers (each try waits up to 5 s on the socket).
                    for _ in 0..24 {
                        if arkrcon::command_at("127.0.0.1", t.rcon_port, &t.admin_password, "ListPlayers", Duration::from_secs(5)).is_ok() {
                            println!("[wait {}] {} ready (RCON port {} answering)", fmt_t(), t.title, t.rcon_port);
                            return Ok(());
                        }
                        if !testmap::is_unit_running_state(&unit_state(t)) {
                            break;
                        }
                        std::thread::sleep(Duration::from_secs(1));
                    }
                }
            }
            Ev::PidExited | Ev::LogEof => {
                let st_now = unit_state(t);
                if !testmap::is_unit_running_state(&st_now) {
                    let tail = recent_journal_tail(t, 10);
                    return Err(format!("{} process exited (unit state: {st_now})\n{tail}", t.title));
                }
            }
            // A session without the systemd-journal group (a user service started before
            // ark joined it) cannot read the journal; the server log and pid still tell.
            Ev::JournalEof => println!("[wait] {}: journal not readable here; following the server log and process", t.unit),
            Ev::FileChanged => {}
        }
    }
    Err(format!("event stream ended before {} became ready", t.title))
}

pub fn wait_stopped(t: &Target) -> Result<(), String> {
    let started = Instant::now();
    let st = unit_state(t);
    if !testmap::is_unit_running_state(&st) {
        println!("[wait 0.0s] {} stopped (already {st})", t.title);
        return Ok(());
    }

    let pid = unit_main_pid(t);
    let (tx, rx) = mpsc::channel();
    let mut guards = ChildGuard(Vec::new());
    guards.0.push(spawn_journal(t, tx.clone())?);
    if let Some(p) = pid {
        if let Some(w) = spawn_pid_watch(p, tx.clone()) {
            guards.0.push(w);
        }
    }

    let st2 = unit_state(t);
    if !testmap::is_unit_running_state(&st2) {
        println!("[wait {:.1}s] {} stopped ({st2})", started.elapsed().as_secs_f64(), t.title);
        return Ok(());
    }

    while let Ok(ev) = rx.recv() {
        match ev {
            Ev::Journal(line) => {
                if line.contains("Stopping") || line.contains("Deactivated") || line.contains("Stopped") || line.contains("exited") {
                    println!("[wait {:.1}s] [journal] {line}", started.elapsed().as_secs_f64());
                }
                let now = unit_state(t);
                if !testmap::is_unit_running_state(&now) {
                    println!("[wait {:.1}s] {} stopped ({now})", started.elapsed().as_secs_f64(), t.title);
                    return Ok(());
                }
            }
            Ev::PidExited => {
                let now = unit_state(t);
                println!("[wait {:.1}s] {} stopped ({now})", started.elapsed().as_secs_f64(), t.title);
                return Ok(());
            }
            // A session without the systemd-journal group (a user service started before
            // ark joined it) cannot read the journal; the server log and pid still tell.
            Ev::JournalEof => println!("[wait] {}: journal not readable here; following the server log and process", t.unit),
            _ => {}
        }
    }
    Err(format!("event stream ended before {} stopped", t.title))
}

fn check_players(t: &Target) -> Result<Vec<(String, String)>, String> {
    let reply = arkrcon::command_at("127.0.0.1", t.rcon_port, &t.admin_password, "ListPlayers", Duration::from_secs(3))?;
    Ok(arkrcon::parse_players(&reply))
}

pub fn wait_players(t: &Target, min_count: usize, want_empty: bool) -> Result<(), String> {
    let started = Instant::now();
    let st = unit_state(t);
    if !testmap::is_unit_running_state(&st) {
        return Err(format!("{} ({}) is not running (state: {st})", t.title, t.unit));
    }

    let satisfied = |ps: &[(String, String)]| {
        if want_empty { ps.is_empty() } else { ps.len() >= min_count }
    };
    let print_match = |ps: &[(String, String)], secs: f64| {
        if ps.is_empty() {
            println!("[wait {secs:.1}s] {} has 0 players", t.title);
        } else {
            let names: Vec<String> = ps.iter().map(|(n, id)| format!("{n} ({id})")).collect();
            println!("[wait {secs:.1}s] {} has {} player(s): {}", t.title, ps.len(), names.join(", "));
        }
    };

    if let Ok(ps) = check_players(t) {
        if satisfied(&ps) {
            print_match(&ps, 0.0);
            return Ok(());
        }
        println!(
            "[wait 0.0s] {} currently has {} player(s); waiting for {}...",
            t.title,
            ps.len(),
            if want_empty { "0 players".into() } else { format!(">= {min_count} player(s)") }
        );
    }

    let pid = unit_main_pid(t);
    let log_paths = log_sibling_paths(&t.log_path);
    let (tx, rx) = mpsc::channel();
    let mut guards = ChildGuard(Vec::new());
    guards.0.push(spawn_journal(t, tx.clone())?);
    guards.0.push(spawn_log_tail(&log_paths, pid, false, tx.clone())?);
    if let Some(p) = pid {
        if let Some(w) = spawn_pid_watch(p, tx.clone()) {
            guards.0.push(w);
        }
    }
    #[cfg(target_os = "linux")]
    spawn_dir_watch_thread(&t.state_dir, "live-mods.json", tx.clone());

    // Event-driven wakeup (0 ms on log/journal/file events) with a 2 s `recv_timeout`
    // backstop: a client that joins at character creation triggers `says hello` before
    // `ListPlayers` lists them, and spawning into a body 20 s later emits no journal/log
    // line when `-servergamelog` is off.
    loop {
        let ev = match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(ev) => ev,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let secs = started.elapsed().as_secs_f64();
                let st_now = unit_state(t);
                if !testmap::is_unit_running_state(&st_now) {
                    return Err(format!("{} stopped while waiting for players (state: {st_now})", t.title));
                }
                if let Ok(ps) = check_players(t) {
                    if satisfied(&ps) {
                        print_match(&ps, secs);
                        return Ok(());
                    }
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        let secs = started.elapsed().as_secs_f64();
        match ev {
            Ev::Journal(line) => {
                if line.contains("Main process exited") || line.contains("Failed with result") || line.contains("Deactivated successfully") {
                    return Err(format!("{} stopped while waiting for players: {line}", t.title));
                }
                if line.contains("says hello") || line.contains("joined") || line.contains("left") || line.contains("livemods:") {
                    println!("[wait {secs:.1}s] [journal] {line}");
                    if let Ok(ps) = check_players(t) {
                        if satisfied(&ps) {
                            print_match(&ps, secs);
                            return Ok(());
                        }
                    }
                }
            }
            Ev::Log(line) => {
                let clean = strip_ark_ts(&line);
                if clean.contains("joined this ARK") || clean.contains("left this ARK") || clean.contains("AddClientConnection") || clean.contains("UNetConnection::Close") {
                    println!("[wait {secs:.1}s] [log] {clean}");
                    if let Ok(ps) = check_players(t) {
                        if satisfied(&ps) {
                            print_match(&ps, secs);
                            return Ok(());
                        }
                    }
                }
            }
            Ev::FileChanged => {
                if let Ok(ps) = check_players(t) {
                    if satisfied(&ps) {
                        print_match(&ps, secs);
                        return Ok(());
                    }
                }
            }
            Ev::PidExited | Ev::LogEof => return Err(format!("{} exited while waiting for players", t.title)),
            // A session without the systemd-journal group (a user service started before
            // ark joined it) cannot read the journal; the server log and pid still tell.
            Ev::JournalEof => println!("[wait] {}: journal not readable here; following the server log and process", t.unit),
        }
    }
    Err(format!("event stream ended while waiting for players on {}", t.title))
}

fn strip_ark_ts(line: &str) -> &str {
    // ARK log lines look like `[2026.12.07-06.20.35:009][  0]Full Startup: ...`
    let s = line.trim_start_matches('\u{feff}');
    if let Some(rest) = s.strip_prefix('[') {
        if let Some((_, after1)) = rest.split_once("][") {
            if let Some((_, after2)) = after1.split_once(']') {
                return after2.trim();
            }
        }
    }
    s.trim()
}

fn is_no_response(reply: &str) -> bool {
    let t = reply.trim();
    t.is_empty() || t.eq_ignore_ascii_case("Server received, But no response!!")
}

/// Runs an admin command and returns its real output:
/// 1. Direct RCON reply when ARK sends one (e.g. `ListPlayers`, `SaveWorld`, `Broadcast`).
/// 2. New lines flushed to the server's `.log` file during the command (event-driven via inotify).
/// 3. In-process game-thread exec (`rcon-exec.req` -> `rcon-exec.res` via `libmodharness.so` /
///    `liblivemods.so`) for `GetAllState`, `GetAll`, `ListDinos`, `GetAllNumbers`, `Obj List`, etc.
/// 4. Live dino census fallback (`dino-census.req` -> `dino-census.json`) on cluster maps.
pub fn run_with_output(t: &Target, cmd: &str) -> Result<String, String> {
    let active_log = resolve_active_log_path(&t.log_path, target_child_pid(t));
    let log_pos = std::fs::metadata(&active_log).map(|m| m.len()).unwrap_or(0);
    let rcon_reply = arkrcon::command_at("127.0.0.1", t.rcon_port, &t.admin_password, cmd, Duration::from_secs(30))?;
    if !is_no_response(&rcon_reply) {
        return Ok(rcon_reply);
    }

    // Check log delta immediately, then wait up to 200 ms via inotify for a flush.
    if let Some(delta) = read_log_delta(&active_log, log_pos) {
        return Ok(delta);
    }
    #[cfg(target_os = "linux")]
    if wait_file_modified(&active_log, Duration::from_millis(200)) {
        if let Some(delta) = read_log_delta(&active_log, log_pos) {
            return Ok(delta);
        }
    }

    // If the server has an in-process exec responder loaded, dispatch to it (runs StaticExec,
    // UEngine::Exec, and direct UE4 reflection for GetAllState / GetAll / ListDinos / etc.).
    if t.state_dir.join("rcon-exec.ready").exists() {
        if let Ok(out) = run_inproc_exec(&t.state_dir, cmd) {
            if !out.trim().is_empty() {
                return Ok(out);
            }
        }
    }

    // Fallback for cluster maps running livemods dino-census without rcon-exec yet.
    if let Some(out) = fallback_from_census(&t.state_dir, cmd) {
        return Ok(out);
    }

    Ok(format!("(command '{cmd}' accepted by RCON with no reply and no server log output)"))
}

fn read_log_delta(path: &Path, start_offset: u64) -> Option<String> {
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    if len <= start_offset {
        return None;
    }
    f.seek(SeekFrom::Start(start_offset)).ok()?;
    let mut buf = String::new();
    f.read_to_string(&mut buf).ok()?;
    let lines: Vec<&str> = buf
        .lines()
        .map(strip_ark_ts)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() { None } else { Some(lines.join("\n")) }
}

fn run_inproc_exec(state_dir: &Path, cmd: &str) -> Result<String, String> {
    let id = format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
    );
    let req_path = state_dir.join("rcon-exec.req");
    let req_tmp = state_dir.join("rcon-exec.req.tmp");
    let res_path = state_dir.join("rcon-exec.res");
    let payload = serde_json::json!({ "id": id, "cmd": cmd }).to_string();
    std::fs::write(&req_tmp, payload).map_err(|e| e.to_string())?;
    std::fs::rename(&req_tmp, &req_path).map_err(|e| e.to_string())?;

    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok(raw) = std::fs::read_to_string(&res_path) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
                if v["id"].as_str() == Some(id.as_str()) {
                    if let Some(err) = v["error"].as_str() {
                        return Err(err.to_string());
                    }
                    return Ok(v["output"].as_str().unwrap_or("").trim().to_string());
                }
            }
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            break;
        }
        #[cfg(target_os = "linux")]
        {
            wait_dir_file_event(state_dir, "rcon-exec.res", rem.min(Duration::from_secs(2)));
        }
        #[cfg(not(target_os = "linux"))]
        {
            break;
        }
    }
    Err("in-process exec timed out".into())
}

fn fallback_from_census(state_dir: &Path, cmd: &str) -> Option<String> {
    let mut parts = cmd.split_whitespace();
    let verb = parts.next()?.to_ascii_lowercase();
    let filter = parts.next().unwrap_or("").to_ascii_lowercase();
    if !matches!(verb.as_str(), "getallstate" | "listdinos" | "getallnumbers" | "getalltamesnumber") {
        return None;
    }
    let census_path = state_dir.join("dino-census.json");
    if !census_path.exists() {
        return None;
    }
    // Trigger a fresh scan and wait via inotify for the atomic rename.
    let _ = std::fs::write(state_dir.join("dino-census.req"), "1\n");
    #[cfg(target_os = "linux")]
    wait_dir_file_event(state_dir, "dino-census.json", Duration::from_secs(3));

    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&census_path).ok()?).ok()?;
    let wild = v["total_wild"].as_u64().unwrap_or(0);
    let tamed = v["total_tamed"].as_u64().unwrap_or(0);
    let actors = v["total_actors"].as_u64().unwrap_or(0);
    match verb.as_str() {
        "getalltamesnumber" => Some(format!("Found {tamed} tamed dinos.")),
        "getallnumbers" => Some(format!("Wild dinos: {wild}, Tamed dinos: {tamed}, Total actors: {actors}")),
        "listdinos" | "getallstate" => {
            let mut out = Vec::new();
            let species = v["species"].as_array()?;
            for s in species {
                let name = s["species"].as_str().unwrap_or("");
                let cls = s["class_name"].as_str().unwrap_or("");
                if !filter.is_empty() && !name.to_ascii_lowercase().contains(&filter) && !cls.to_ascii_lowercase().contains(&filter) {
                    continue;
                }
                let cnt = s["count"].as_u64().unwrap_or(0);
                let min_l = s["min_level"].as_i64().unwrap_or(0);
                let max_l = s["max_level"].as_i64().unwrap_or(0);
                let avg = s["avg_level"].as_f64().unwrap_or(0.0);
                out.push(format!("{cls} ({name}): {cnt} wild (lvl {min_l}-{max_l}, avg {avg:.1})"));
            }
            if out.is_empty() {
                if !filter.is_empty() {
                    // Check spawn zones too when filtering GetAllState (e.g. NPCZoneManager).
                    if let Some(zones) = v["zones"].as_array() {
                        for z in zones {
                            let zn = z["name"].as_str().unwrap_or("");
                            let ctr = z["container"].as_str().unwrap_or("");
                            if zn.to_ascii_lowercase().contains(&filter)
                                || ctr.to_ascii_lowercase().contains(&filter)
                                || filter.contains("zone")
                            {
                                out.push(format!(
                                    "{zn} ({ctr}): cur={}/{} live={} fails={}",
                                    z["current"].as_i64().unwrap_or(0),
                                    z["desired"].as_i64().unwrap_or(0),
                                    z["live_dinos"].as_u64().unwrap_or(0),
                                    z["num_spawn_failures"].as_i64().unwrap_or(0)
                                ));
                            }
                        }
                    }
                }
            }
            if out.is_empty() {
                Some(format!("0 matches for '{filter}' ({wild} wild, {tamed} tamed, {actors} actors)"))
            } else {
                Some(out.join("\n"))
            }
        }
        _ => None,
    }
}

#[cfg(target_os = "linux")]
fn wait_file_modified(path: &Path, timeout: Duration) -> bool {
    let Some(parent) = path.parent() else { return false };
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return false };
    wait_dir_file_event(parent, name, timeout)
}

#[cfg(target_os = "linux")]
fn wait_dir_file_event(dir: &Path, target_name: &str, timeout: Duration) -> bool {
    use std::ffi::CString;
    let Ok(cdir) = CString::new(dir.as_os_str().as_encoded_bytes()) else { return false };
    let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    if fd < 0 {
        return false;
    }
    let mask = libc::IN_MODIFY | libc::IN_MOVED_TO | libc::IN_CLOSE_WRITE | libc::IN_CREATE;
    let wd = unsafe { libc::inotify_add_watch(fd, cdir.as_ptr(), mask) };
    if wd < 0 {
        unsafe { libc::close(fd) };
        return false;
    }
    let deadline = Instant::now() + timeout;
    let mut matched = false;
    let mut buf = [0u8; 4096];
    while Instant::now() < deadline {
        let rem_ms = deadline.saturating_duration_since(Instant::now()).as_millis().min(i32::MAX as u128) as i32;
        let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        let rc = unsafe { libc::poll(&mut pfd, 1, rem_ms) };
        if rc <= 0 {
            break;
        }
        let n = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
        if n <= 0 {
            continue;
        }
        let mut off = 0usize;
        let hdr_sz = std::mem::size_of::<libc::inotify_event>();
        while off + hdr_sz <= n as usize {
            let ev = unsafe { &*(buf.as_ptr().add(off) as *const libc::inotify_event) };
            let name_len = ev.len as usize;
            if name_len > 0 && off + hdr_sz + name_len <= n as usize {
                let raw = &buf[off + hdr_sz..off + hdr_sz + name_len];
                let s = raw.split(|&b| b == 0).next().unwrap_or(&[]);
                if s == target_name.as_bytes() {
                    matched = true;
                    break;
                }
            }
            off += hdr_sz + name_len;
        }
        if matched {
            break;
        }
    }
    unsafe { libc::close(fd) };
    matched
}

#[cfg(target_os = "linux")]
fn spawn_dir_watch_thread(dir: &Path, target_name: &'static str, tx: mpsc::Sender<Ev>) {
    let dir = dir.to_path_buf();
    std::thread::spawn(move || {
        use std::ffi::CString;
        let Ok(cdir) = CString::new(dir.as_os_str().as_encoded_bytes()) else { return };
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
        if fd < 0 {
            return;
        }
        let wd = unsafe { libc::inotify_add_watch(fd, cdir.as_ptr(), libc::IN_MOVED_TO | libc::IN_CLOSE_WRITE) };
        if wd < 0 {
            unsafe { libc::close(fd) };
            return;
        }
        let mut buf = [0u8; 4096];
        let hdr_sz = std::mem::size_of::<libc::inotify_event>();
        loop {
            let n = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
            if n <= 0 {
                break;
            }
            let mut off = 0usize;
            while off + hdr_sz <= n as usize {
                let ev = unsafe { &*(buf.as_ptr().add(off) as *const libc::inotify_event) };
                let name_len = ev.len as usize;
                if name_len > 0 && off + hdr_sz + name_len <= n as usize {
                    let raw = &buf[off + hdr_sz..off + hdr_sz + name_len];
                    let s = raw.split(|&b| b == 0).next().unwrap_or(&[]);
                    if s == target_name.as_bytes() && tx.send(Ev::FileChanged).is_err() {
                        unsafe { libc::close(fd) };
                        return;
                    }
                }
                off += hdr_sz + name_len;
            }
        }
        unsafe { libc::close(fd) };
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn canary_reads_autosave_and_crash_lines() {
        use super::{CanaryEvent, canary_event};
        // Real lines from the 2026-12-07 wave 1 servers.
        assert_eq!(
            canary_event("arkfix: background save of ../../../ShooterGame/Saved/SavedArks/Ragnarok.ark done: game thread 354.4 ms (fork), written 2390 ms later, 37703614 bytes"),
            Some(CanaryEvent::Autosave)
        );
        // The game's own save, as the server log writes it under arkfix d993 (wave 1b halt).
        assert_eq!(canary_event("[2026.12.07-16.42.13:508][847]World Save Complete. Took 0.694710"), Some(CanaryEvent::Autosave));
        assert!(matches!(canary_event("Signal 11 caught."), Some(CanaryEvent::Crash(_))));
        assert!(matches!(
            canary_event("ark supervise Extinction: unexpected exit ([2026.12.07-14.50.03:607][  0]Sever Is not set to official) (exit signal: 11 (SIGSEGV) (core dumped))); restarting once"),
            Some(CanaryEvent::Crash(_))
        ));
        assert_eq!(canary_event("arkfix: UWorld::SaveToFile serialises autosaves in a forked copy of the server"), None);
        assert_eq!(canary_event("livemods/spawns: ANPCZoneManager layout verification: true"), None);
    }

    use super::*;

    #[test]
    fn watch_canary_events_passes_after_save_and_window_and_fails_immediately_on_crash() {
        let (tx, rx) = mpsc::channel();
        tx.send(Ev::Journal("arkfix: background save of TheIsland.ark done: game thread 120 ms".into())).unwrap();
        assert!(watch_canary_events(&rx, "TheIsland", Duration::from_millis(20), Duration::from_secs(5)).is_ok());

        // Verified RCON + disk mtime save event passes after `window` too.
        let (tx_rcon, rx_rcon) = mpsc::channel();
        tx_rcon.send(Ev::Log("World Save Complete (RCON + disk)".into())).unwrap();
        assert!(watch_canary_events(&rx_rcon, "TheIsland", Duration::from_millis(20), Duration::from_secs(5)).is_ok());

        let (tx2, rx2) = mpsc::channel();
        tx2.send(Ev::Journal("Signal 11 caught.".into())).unwrap();
        let err = watch_canary_events(&rx2, "Ragnarok", Duration::from_secs(60), Duration::from_secs(90)).unwrap_err();
        assert!(err.contains("Signal 11"));

        let (_tx3, rx3) = mpsc::channel::<Ev>();
        let err3 = watch_canary_events(&rx3, "Extinction", Duration::from_millis(10), Duration::from_millis(30)).unwrap_err();
        assert!(err3.contains("no autosave"));
    }

    #[test]
    fn discovers_ue_rotated_log_siblings_and_picks_newest_active_log() {
        let dir = std::env::temp_dir().join(format!("ark-wait-siblings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let base = dir.join("TheIsland.log");
        let rot2 = dir.join("TheIsland_2.log");
        let rot3 = dir.join("TheIsland_3.log");
        let backup = dir.join("TheIsland-backup-2026.12.07.log");
        let unrelated = dir.join("TheIsland_extra.log");

        // Even before `_2.log` exists on disk, sibling discovery includes it for `tail -F`.
        assert_eq!(log_sibling_paths(&base), vec![base.clone(), rot2.clone()]);

        std::fs::write(&base, "old server log\n").unwrap();
        std::fs::write(&backup, "backup\n").unwrap();
        std::fs::write(&unrelated, "unrelated\n").unwrap();
        // Ensure a distinct mtime so `_2.log` is strictly newer than `.log`.
        std::thread::sleep(Duration::from_millis(25));
        std::fs::write(&rot2, "[2026.12.07-16.42.13:508][847]World Save Complete. Took 1.466769\n").unwrap();
        std::fs::write(&rot3, "older or later\n").unwrap();
        // Make rot2 strictly newest by rewriting it after rot3.
        std::thread::sleep(Duration::from_millis(25));
        std::fs::write(&rot2, "[2026.12.07-16.42.14:000][848]World Save Complete. Took 1.466769\n").unwrap();

        assert_eq!(log_sibling_paths(&base), vec![base.clone(), rot2.clone(), rot3.clone()]);
        assert_eq!(resolve_active_log_path(&base, None), rot2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_file_verification_requires_rcon_reply_and_disk_mtime_advance() {
        assert!(rcon_save_succeeded("World Saved\n"));
        assert!(rcon_save_succeeded("world saved"));
        assert!(!rcon_save_succeeded("Server received, But no response!!"));
        assert!(!rcon_save_succeeded(""));

        let dir = std::env::temp_dir().join(format!("ark-wait-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let save = dir.join("TheIsland.ark");
        std::fs::write(&save, b"initial-world-bytes").unwrap();

        let snap = snapshot_save_files(&[save.clone()]);
        // Unchanged mtime must NOT pass (a hung/broken save never false-passes).
        assert!(!save_file_advanced(&snap));

        // Truncated 0-byte file must NOT pass even with a newer mtime.
        std::thread::sleep(Duration::from_millis(25));
        std::fs::write(&save, b"").unwrap();
        assert!(!save_file_advanced(&snap));

        // Real non-empty write with newer mtime passes.
        std::thread::sleep(Duration::from_millis(25));
        std::fs::write(&save, b"fresh-world-bytes").unwrap();
        assert!(save_file_advanced(&snap));

        // Newly created non-empty save file also passes.
        let fresh = dir.join("Ragnarok.ark");
        let snap_new = snapshot_save_files(&[fresh.clone()]);
        assert!(!save_file_advanced(&snap_new));
        std::fs::write(&fresh, b"new-map-save").unwrap();
        assert!(save_file_advanced(&snap_new));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn strips_ark_log_timestamp_and_bom() {
        assert_eq!(strip_ark_ts("\u{feff}[2026.12.07-06.20.35:009][  0]Full Startup: 129.77 seconds"), "Full Startup: 129.77 seconds");
        assert_eq!(strip_ark_ts("plain line"), "plain line");
    }

    #[test]
    fn recognizes_empty_rcon_responses() {
        assert!(is_no_response(""));
        assert!(is_no_response("Server received, But no response!!"));
        assert!(is_no_response("  Server received, But no response!! \n "));
        assert!(!is_no_response("No Players Connected"));
        assert!(!is_no_response("0. Jon, 76561198090749127"));
    }

    #[test]
    fn reads_only_new_log_bytes_after_snapshot() {
        let dir = std::env::temp_dir().join(format!("ark-wait-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let log = dir.join("Test.log");
        std::fs::write(&log, "[2026.12.07-01.00.00:000][  0]Old line\n").unwrap();
        let pos = std::fs::metadata(&log).unwrap().len();
        assert_eq!(read_log_delta(&log, pos), None);
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
        writeln!(f, "[2026.12.07-01.00.01:000][  1]Found 3 tamed dinos.").unwrap();
        assert_eq!(read_log_delta(&log, pos).as_deref(), Some("Found 3 tamed dinos."));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
