//! Log-line, ready, save-flush, and crash-canary waiters driven by journalctl, log siblings, inotify, and pidfd.
use super::inotify::{spawn_pid_watch, wait_until_in_dir};
use super::target::{
    Target, log_sibling_paths, recent_journal_tail, strip_ark_ts, unit_main_pid, unit_state,
};
use crate::testmap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, UNIX_EPOCH};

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

/// What a server journal/log line means to a canary: its autosave finished, or it crashed.
#[derive(Debug, PartialEq)]
pub enum CanaryEvent {
    Autosave,
    Crash(String),
}

pub fn canary_event(line: &str) -> Option<CanaryEvent> {
    let l = line.trim();
    // A forked save (arkfix) reports to the journal; stock saves report to the server log.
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

pub fn rcon_save_succeeded(reply: &str) -> bool {
    reply.to_ascii_lowercase().contains("world saved")
}

pub fn wait_save_file_advanced(before: &[(PathBuf, Option<(u64, u32)>)], timeout: Duration) -> bool {
    if before.is_empty() {
        return false;
    }
    if save_file_advanced(before) {
        return true;
    }
    let Some((watch_path, _)) = before.iter().find(|(p, _)| p.parent().is_some_and(Path::is_dir)) else {
        return false;
    };
    let Some(dir) = watch_path.parent() else { return false };
    wait_until_in_dir(dir, &[], timeout, || save_file_advanced(before).then_some(())).is_some()
}

/// Follows a server that just switched libraries until it has run `window` and written a save.
/// When `trigger_save` is true, actively issues RCON `SaveWorld` right after attaching streams.
pub fn watch_canary(t: &Target, window: Duration, autosave_limit: Duration, trigger_save: bool) -> Result<(), String> {
    let save_before = snapshot_save_files(&t.save_paths);
    let log_paths = log_sibling_paths(&t.log_path);
    let pid = unit_main_pid(t);
    let (tx, rx) = mpsc::channel();
    let journal = spawn_journal(t, tx.clone())?;
    let log = spawn_log_tail(&log_paths, pid, false, tx.clone())?;
    let _guard = ChildGuard(vec![journal, log]);
    if let Some(p) = pid {
        let tx_pid = tx.clone();
        spawn_pid_watch(p, move || {
            let _ = tx_pid.send(Ev::PidExited);
        });
    }
    if trigger_save {
        let port = t.rcon_port;
        let pw = t.admin_password.clone();
        let tx_save = tx.clone();
        std::thread::spawn(move || {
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
    let mut journal_alive = true;
    let mut log_alive = true;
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
            Ok(Ev::PidExited) => return Err(format!("{title}: server process exited during canary check")),
            Ok(Ev::JournalEof) => {
                // Inside `systemd-run --user` units without the `systemd-journal` group, journalctl
                // exits immediately with EOF while the server PID and log file tail remain healthy.
                // Keep watching via log tail + pidfd unless both streams are gone.
                journal_alive = false;
                if !log_alive {
                    return Err(format!("{title}: lost both server journal and log stream"));
                }
            }
            Ok(Ev::LogEof) => {
                log_alive = false;
                if !journal_alive {
                    return Err(format!("{title}: lost both server journal and log stream"));
                }
            }
            Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(format!("{title}: log/journal followers stopped")),
        }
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
    let log_paths = log_sibling_paths(&t.log_path);
    let (tx, rx) = mpsc::channel();
    let mut guards = ChildGuard(Vec::new());
    guards.0.push(spawn_journal(t, tx.clone())?);
    guards.0.push(spawn_log_tail(&log_paths, pid, true, tx.clone())?);
    if let Some(p) = pid {
        let tx_pid = tx.clone();
        spawn_pid_watch(p, move || {
            let _ = tx_pid.send(Ev::PidExited);
        });
    }
    println!("[wait 0.0s] following {} ({}, log {})", t.title, t.unit, t.log_path.display());

    let fmt_t = || format!("{:.1}s", started.elapsed().as_secs_f64());

    if arkrcon::command_at("127.0.0.1", t.rcon_port, &t.admin_password, "ListPlayers", Duration::from_secs(2)).is_ok() {
        println!("[wait {}] {} ready (RCON answering)", fmt_t(), t.title);
        return Ok(());
    }

    let mut startup_seen_at: Option<Instant> = None;
    loop {
        let ev = if startup_seen_at.is_some() {
            match rx.recv_timeout(Duration::from_secs(1)) {
                Ok(ev) => ev,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if arkrcon::command_at("127.0.0.1", t.rcon_port, &t.admin_password, "ListPlayers", Duration::from_secs(5)).is_ok() {
                        println!("[wait {}] {} ready (RCON port {} answering)", fmt_t(), t.title, t.rcon_port);
                        return Ok(());
                    }
                    if !testmap::is_unit_running_state(&unit_state(t)) {
                        let tail = recent_journal_tail(t, 10);
                        return Err(format!("{} stopped while waiting for RCON\n{tail}", t.title));
                    }
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(ev) => ev,
                Err(_) => break,
            }
        };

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
                    if arkrcon::command_at("127.0.0.1", t.rcon_port, &t.admin_password, "ListPlayers", Duration::from_secs(5)).is_ok() {
                        println!("[wait {}] {} ready (RCON port {} answering)", fmt_t(), t.title, t.rcon_port);
                        return Ok(());
                    }
                    // RCON opens a few seconds after Full Startup without logging a line.
                    startup_seen_at.get_or_insert_with(Instant::now);
                }
            }
            Ev::PidExited | Ev::LogEof => {
                let st_now = unit_state(t);
                if !testmap::is_unit_running_state(&st_now) {
                    let tail = recent_journal_tail(t, 10);
                    return Err(format!("{} process exited (unit state: {st_now})\n{tail}", t.title));
                }
            }
            // A session without the systemd-journal group cannot read the journal; log + pid still tell.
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
        let tx_pid = tx.clone();
        spawn_pid_watch(p, move || {
            let _ = tx_pid.send(Ev::PidExited);
        });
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

    let satisfied = |ps: &[(String, String)]| if want_empty { ps.is_empty() } else { ps.len() >= min_count };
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
        let tx_pid = tx.clone();
        spawn_pid_watch(p, move || {
            let _ = tx_pid.send(Ev::PidExited);
        });
    }
    #[cfg(target_os = "linux")]
    {
        let tx_dir = tx.clone();
        super::inotify::spawn_dir_watch_thread(&t.state_dir, ark_contracts::paths::LIVE_MODS_JSON, move || {
            tx_dir.send(Ev::FileChanged).is_ok()
        });
    }

    // Event-driven wakeup with a 2 s backstop: spawning into a body from character creation
    // emits no journal/log line when `-servergamelog` is off.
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
            Ev::JournalEof => println!("[wait] {}: journal not readable here; following the server log and process", t.unit),
        }
    }
    Err(format!("event stream ended while waiting for players on {}", t.title))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    fn set_mtime(path: &Path, t: SystemTime) {
        let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        f.set_modified(t).unwrap();
    }

    #[test]
    fn canary_reads_autosave_and_crash_lines() {
        assert_eq!(
            canary_event("arkfix: background save of ../../../ShooterGame/Saved/SavedArks/Ragnarok.ark done: game thread 354.4 ms (fork), written 2390 ms later, 37703614 bytes"),
            Some(CanaryEvent::Autosave)
        );
        assert_eq!(canary_event("[2026.12.07-16.42.13:508][847]World Save Complete. Took 0.694710"), Some(CanaryEvent::Autosave));
        assert!(matches!(canary_event("Signal 11 caught."), Some(CanaryEvent::Crash(_))));
        assert!(matches!(
            canary_event("ark supervise Extinction: unexpected exit ([2026.12.07-14.50.03:607][  0]Sever Is not set to official) (exit signal: 11 (SIGSEGV) (core dumped))); restarting once"),
            Some(CanaryEvent::Crash(_))
        ));
        assert_eq!(canary_event("arkfix: UWorld::SaveToFile serialises autosaves in a forked copy of the server"), None);
        assert_eq!(canary_event("livemods/spawns: ANPCZoneManager layout verification: true"), None);
    }

    #[test]
    fn watch_canary_events_passes_after_save_and_window_and_fails_immediately_on_crash() {
        let (tx, rx) = mpsc::channel();
        tx.send(Ev::Journal("arkfix: background save of TheIsland.ark done: game thread 120 ms".into())).unwrap();
        assert!(watch_canary_events(&rx, "TheIsland", Duration::from_millis(20), Duration::from_secs(5)).is_ok());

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

        // Inside `systemd-run --user` without systemd-journal group, JournalEof must NOT false-fail
        // when the log stream + RCON save + live PID succeed.
        let (tx4, rx4) = mpsc::channel();
        tx4.send(Ev::JournalEof).unwrap();
        tx4.send(Ev::Log("World Save Complete (RCON + disk)".into())).unwrap();
        assert!(watch_canary_events(&rx4, "Ragnarok", Duration::from_millis(20), Duration::from_secs(5)).is_ok());

        // Real server process exit fails immediately.
        let (tx5, rx5) = mpsc::channel();
        tx5.send(Ev::PidExited).unwrap();
        let err5 = watch_canary_events(&rx5, "Ragnarok", Duration::from_secs(60), Duration::from_secs(90)).unwrap_err();
        assert!(err5.contains("exited"));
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
        let t0 = SystemTime::now() - Duration::from_secs(30);
        std::fs::write(&save, b"initial-world-bytes").unwrap();
        set_mtime(&save, t0);

        let snap = snapshot_save_files(&[save.clone()]);
        assert!(!save_file_advanced(&snap));

        std::fs::write(&save, b"").unwrap();
        set_mtime(&save, t0 + Duration::from_secs(5));
        assert!(!save_file_advanced(&snap));

        std::fs::write(&save, b"fresh-world-bytes").unwrap();
        set_mtime(&save, t0 + Duration::from_secs(10));
        assert!(save_file_advanced(&snap));

        let fresh = dir.join("Ragnarok.ark");
        let snap_new = snapshot_save_files(&[fresh.clone()]);
        assert!(!save_file_advanced(&snap_new));
        std::fs::write(&fresh, b"new-map-save").unwrap();
        assert!(save_file_advanced(&snap_new));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
