//! Resolves live/testmap targets to systemd unit, PID, RCON endpoint, and rotated UE log siblings.
use crate::config::{self, Config};
use crate::testmap::{self, TestMapEntry};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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
    match c.resolve_map(name) {
        Ok(m) => target_from_cluster_map(c, &m.map),
        Err(e) => {
            let names: Vec<String> = c.cluster_maps().iter().map(|m| m.title.clone()).collect();
            let reg = testmap::load_registry(&c.ark_dir);
            let tms: Vec<String> = reg.maps.keys().cloned().collect();
            let tm_note = if tms.is_empty() { String::new() } else { format!("; testmaps: {}", tms.join(", ")) };
            if e.contains("could be") {
                Err(e)
            } else {
                Err(format!("no map or testmap called '{name}'; cluster maps: {}{tm_note}", names.join(", ")))
            }
        }
    }
}

pub(crate) fn systemctl_output(user_unit: bool, args: &[&str]) -> String {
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

pub(crate) fn unit_state(t: &Target) -> String {
    let s = systemctl_output(t.user_unit, &["is-active", &t.unit]);
    if s.is_empty() { "inactive".into() } else { s }
}

pub(crate) fn unit_main_pid(t: &Target) -> Option<u32> {
    systemctl_output(t.user_unit, &["show", "-p", "MainPID", "--value", &t.unit])
        .parse::<u32>()
        .ok()
        .filter(|&p| p > 0)
}

/// Returns the running game server's PID (`child.pid` under `ark supervise`, else `MainPID`).
pub fn target_child_pid(t: &Target) -> Option<u32> {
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

pub(crate) fn recent_journal_tail(t: &Target, n: usize) -> String {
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

pub fn strip_ark_ts(line: &str) -> &str {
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

pub fn read_log_delta(path: &Path, start_offset: u64) -> Option<String> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    fn set_mtime(path: &Path, t: SystemTime) {
        let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        f.set_modified(t).unwrap();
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

        assert_eq!(log_sibling_paths(&base), vec![base.clone(), rot2.clone()]);

        let t0 = SystemTime::now() - Duration::from_secs(60);
        std::fs::write(&base, "old server log\n").unwrap();
        set_mtime(&base, t0);
        std::fs::write(&backup, "backup\n").unwrap();
        std::fs::write(&unrelated, "unrelated\n").unwrap();
        std::fs::write(&rot3, "older\n").unwrap();
        set_mtime(&rot3, t0 + Duration::from_secs(10));
        std::fs::write(&rot2, "[2026.12.07-16.42.14:000][848]World Save Complete. Took 1.466769\n").unwrap();
        set_mtime(&rot2, t0 + Duration::from_secs(20));

        assert_eq!(log_sibling_paths(&base), vec![base.clone(), rot2.clone(), rot3.clone()]);
        assert_eq!(resolve_active_log_path(&base, None), rot2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn strips_ark_log_timestamp_and_bom() {
        assert_eq!(strip_ark_ts("\u{feff}[2026.12.07-06.20.35:009][  0]Full Startup: 129.77 seconds"), "Full Startup: 129.77 seconds");
        assert_eq!(strip_ark_ts("plain line"), "plain line");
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
