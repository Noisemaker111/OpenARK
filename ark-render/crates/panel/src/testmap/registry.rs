//! Isolated, named testmap registry, flock locking, name validation, systemd state queries, and port allocation.
use crate::config::{self, Config};
use ark_contracts::kv::atomic_write;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

pub(crate) const BASE_GAME_PORT: u16 = 7821;
pub(crate) const BASE_QUERY_PORT: u16 = 27042;
pub(crate) const BASE_RCON_PORT: u16 = 32353;

/// Legacy hard-coded test server ports used by older thread scripts; never allocate them.
const RESERVED_PORTS: &[u16] = &[
    7813, 7814, 27034, 32345, // ark-livemod
    7815, 7816, 27036, 32347, // ark-census / ark-spawns
    7817, 7818, 27038, 32349, // ark-settings
    7819, 7820, 27040, 32351, // spare legacy slot
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestMapEntry {
    pub name: String,
    pub owner: String,
    pub map: String,
    pub unit: String,
    pub game_port: u16,
    pub query_port: u16,
    pub rcon_port: u16,
    pub save_dir_name: String,
    pub log_file: String,
    pub dir: PathBuf,
    pub state_dir: PathBuf,
    pub livemods_so: PathBuf,
    pub arkfix_so: PathBuf,
    pub admin_password: String,
    pub server_password: String,
    #[serde(default)]
    pub mods: Vec<String>,
    #[serde(default)]
    pub no_dinos: bool,
    /// Lets in the off-PC test client (tools/bench/winclient.ts): preloads crates/offpc,
    /// which keeps it connected though its emulated Steam ticket fails, and waits 30 min
    /// for its first join (`set_offpc_timeouts`).
    #[serde(default)]
    pub offpc_client: bool,
    /// When created with `--from-save <Map>`, records which production map's save was copied.
    #[serde(default)]
    pub source_save_map: Option<String>,
    /// When true, the testmap runs under `ark supervise --testmap <name>`.
    #[serde(default)]
    pub supervised: bool,
    /// Runs with the production gate on (its own store in `<dir>/gate`), so it can stand in
    /// for a live map in `ark promote --testmap` proofs.
    #[serde(default)]
    pub prod_gate: bool,
    pub created_unix: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Registry {
    pub maps: BTreeMap<String, TestMapEntry>,
}

pub fn root_dir(ark_dir: &Path) -> PathBuf {
    ark_dir.join("testmaps")
}

pub fn registry_path(ark_dir: &Path) -> PathBuf {
    root_dir(ark_dir).join("registry.json")
}

pub fn load_registry(ark_dir: &Path) -> Registry {
    let p = registry_path(ark_dir);
    std::fs::read_to_string(&p)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub(crate) fn save_registry(ark_dir: &Path, reg: &Registry) -> Result<(), String> {
    let p = registry_path(ark_dir);
    let body = serde_json::to_string_pretty(reg).map_err(|e| e.to_string())?;
    atomic_write(&p, &format!("{body}\n"))
}

#[cfg(unix)]
pub(crate) struct RegistryLock(std::fs::File);

#[cfg(unix)]
impl Drop for RegistryLock {
    fn drop(&mut self) {
        use std::os::unix::io::AsRawFd;
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

#[cfg(unix)]
pub(crate) fn lock_registry(ark_dir: &Path) -> Result<RegistryLock, String> {
    use std::os::unix::io::AsRawFd;
    let dir = root_dir(ark_dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
    let f = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(dir.join("registry.lock"))
        .map_err(|e| format!("open registry.lock: {e}"))?;
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(format!("flock registry.lock: {}", std::io::Error::last_os_error()));
    }
    Ok(RegistryLock(f))
}

#[cfg(not(unix))]
pub(crate) fn lock_registry(_ark_dir: &Path) -> Result<(), String> {
    Ok(())
}

pub fn valid_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 32 {
        return Err("testmap name must be 1..32 characters".into());
    }
    if !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err("testmap name may contain only ASCII letters, digits, '-' and '_'".into());
    }
    if name.starts_with('-') {
        return Err(format!("'{name}' looks like a switch, not a name: ark testmap up <name> [--owner ...] [--map ...] [--livemods <so>] [--no-dinos] [--wait]"));
    }
    let low = name.to_ascii_lowercase();
    if matches!(low.as_str(), "all" | "running" | "list" | "up" | "down" | "status") {
        return Err(format!("'{name}' is a reserved word; pick a descriptive testmap name"));
    }
    for (m, t) in config::MAPS {
        let norm = |s: &str| s.to_ascii_lowercase().replace([' ', '_', '-'], "");
        if norm(name) == norm(m) || norm(name) == norm(t) {
            return Err(format!("'{name}' collides with cluster map '{t}'; pick another testmap name"));
        }
    }
    Ok(())
}

/// Resolves `(XDG_RUNTIME_DIR, DBUS_SESSION_BUS_ADDRESS)` overrides for `systemctl --user`
/// when invoked from a systemd system service (e.g. `ark-panel.service` running as `User=ark`
/// without a PAM login session). Only injects missing/empty vars when their paths exist.
#[cfg_attr(not(unix), allow(dead_code))]
pub fn user_systemd_env_overrides(
    cur_xdg: Option<&str>,
    cur_dbus: Option<&str>,
    runtime_dir: &Path,
) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    if cur_xdg.is_none_or(|s| s.trim().is_empty()) && runtime_dir.is_dir() {
        out.push(("XDG_RUNTIME_DIR", runtime_dir.display().to_string()));
    }
    if cur_dbus.is_none_or(|s| s.trim().is_empty()) {
        let bus = runtime_dir.join("bus");
        if bus.exists() {
            out.push(("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}", bus.display())));
        }
    }
    out
}

/// Builds a `systemctl --user` command with `XDG_RUNTIME_DIR` and `DBUS_SESSION_BUS_ADDRESS`
/// populated from `/run/user/<euid>` when running under a system service without user session env.
pub fn systemctl_user_cmd() -> Command {
    user_systemd_cmd("systemctl")
}

/// `<program> --user` (`systemctl`, `systemd-run`) with the user bus env [`systemctl_user_cmd`]
/// sets. Without it, `ark-panel.service` (a system service, no login session) gets "Failed to
/// connect to bus: No medium found" from `systemd-run --user`, and every Workshop mod add from
/// the website was refused because its staging copy could not start (Dec 21 2026).
pub fn user_systemd_cmd(program: &str) -> Command {
    let mut cmd = Command::new(program);
    cmd.arg("--user");
    #[cfg(unix)]
    {
        let uid = unsafe { libc::geteuid() };
        let runtime_dir = PathBuf::from(format!("/run/user/{uid}"));
        let cur_xdg = std::env::var("XDG_RUNTIME_DIR").ok();
        let cur_dbus = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok();
        for (k, v) in user_systemd_env_overrides(cur_xdg.as_deref(), cur_dbus.as_deref(), &runtime_dir) {
            cmd.env(k, v);
        }
    }
    cmd
}

pub fn user_unit_state(unit: &str) -> String {
    systemctl_user_cmd()
        .args(["is-active", unit])
        .stdin(Stdio::null())
        .output()
        .ok()
        .map(|o| {
            let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if s.is_empty() {
                String::from_utf8_lossy(&o.stderr).trim().to_string()
            } else {
                s
            }
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "inactive".into())
}

pub fn is_unit_running_state(state: &str) -> bool {
    matches!(state, "active" | "activating" | "reloading" | "deactivating")
}

fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        Path::new(&format!("/proc/{pid}")).exists()
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }
    #[cfg(not(unix))]
    {
        pid == std::process::id()
    }
}

/// Reads a live PID from `<state_dir>/arkfix-loaded.json` when present and alive.
pub fn receipt_live_pid(state_dir: &Path) -> Option<u32> {
    let v = crate::util::read_json_file(&state_dir.join(ark_contracts::paths::ARKFIX_LOADED_JSON))?;
    let pid = v["pid"].as_u64().and_then(|n| u32::try_from(n).ok())?;
    is_pid_alive(pid).then_some(pid)
}

/// Returns `true` when testmap `e` is running: checks `systemctl --user is-active` first,
/// falling back to a live PID in `arkfix-loaded.json` or local RCON TCP reachability when
/// the user systemd bus is unavailable.
pub fn is_entry_running(e: &TestMapEntry) -> bool {
    if is_unit_running_state(&user_unit_state(&e.unit)) {
        return true;
    }
    if receipt_live_pid(&e.state_dir).is_some() {
        return true;
    }
    if e.rcon_port > 0 {
        let addr = SocketAddr::from(([127, 0, 0, 1], e.rcon_port));
        if TcpStream::connect_timeout(&addr, Duration::from_millis(250)).is_ok() {
            return true;
        }
    }
    false
}

impl TestMapEntry {
    pub fn systemctl_user_cmd() -> Command {
        systemctl_user_cmd()
    }

    pub fn is_running(&self) -> bool {
        is_entry_running(self)
    }

    pub fn receipt_live_pid(&self) -> Option<u32> {
        receipt_live_pid(&self.state_dir)
    }
}

pub(crate) fn port_free_udp(p: u16) -> bool {
    UdpSocket::bind(("0.0.0.0", p)).is_ok()
}

pub(crate) fn port_free_tcp(p: u16) -> bool {
    TcpListener::bind(("0.0.0.0", p)).is_ok()
}

pub(crate) fn allocate_ports(c: &Config, reg: &Registry, check_os_bind: bool) -> Result<(u16, u16, u16), String> {
    let mut used = std::collections::HashSet::<u16>::new();
    for &p in RESERVED_PORTS {
        used.insert(p);
    }
    for m in c.cluster_maps() {
        let (g, q, r) = config::ports(&c.game, m.index);
        used.extend([g, g + 1, q, r]);
    }
    for e in reg.maps.values() {
        used.extend([e.game_port, e.game_port + 1, e.query_port, e.rcon_port]);
    }
    for slot in 0u16..100 {
        let g = BASE_GAME_PORT + slot * 2;
        let q = BASE_QUERY_PORT + slot;
        let r = BASE_RCON_PORT + slot;
        if [g, g + 1, q, r].iter().any(|p| used.contains(p)) {
            continue;
        }
        if !check_os_bind || (port_free_udp(g) && port_free_udp(g + 1) && port_free_udp(q) && port_free_tcp(r)) {
            return Ok((g, q, r));
        }
    }
    Err("no free port triple available for a new testmap (all 100 slots in use)".into())
}

pub fn find(ark_dir: &Path, name: &str) -> Option<TestMapEntry> {
    let reg = load_registry(ark_dir);
    reg.maps.get(name).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_names_and_rejects_cluster_collisions() {
        assert!(valid_name("modtest").is_ok());
        assert!(valid_name("spawns-2").is_ok());
        assert!(valid_name("bad name").is_err());
        assert!(valid_name("all").is_err());
        assert!(valid_name("--help").is_err(), "a mistyped switch once started a testmap called --help");
        assert!(valid_name("TheIsland").is_err());
        assert!(valid_name("ragnarok").is_err());
    }

    #[test]
    fn allocates_unique_non_colliding_ports() {
        let cfg = crate::config::tests::sample_config();
        let mut reg = Registry::default();
        let (g1, q1, r1) = allocate_ports(&cfg, &reg, false).unwrap();
        assert_eq!((g1, q1, r1), (BASE_GAME_PORT, BASE_QUERY_PORT, BASE_RCON_PORT));
        reg.maps.insert(
            "a".into(),
            TestMapEntry {
                name: "a".into(),
                owner: "t1".into(),
                map: "TheIsland".into(),
                unit: "ark-test-a.service".into(),
                game_port: g1,
                query_port: q1,
                rcon_port: r1,
                save_dir_name: "TestMap_a".into(),
                log_file: "TestMap_a.log".into(),
                dir: PathBuf::from("/tmp/a"),
                state_dir: PathBuf::from("/tmp/a/state"),
                livemods_so: PathBuf::from("/tmp/a/liblivemods.so"),
                arkfix_so: PathBuf::from("/tmp/libarkfix.so"),
                admin_password: "pw".into(),
                server_password: "pw".into(),
                mods: vec![],
                no_dinos: false,
                offpc_client: false,
                source_save_map: None,
                supervised: false,
                prod_gate: false,
                created_unix: 0,
            },
        );
        let (g2, q2, r2) = allocate_ports(&cfg, &reg, false).unwrap();
        assert_eq!((g2, q2, r2), (BASE_GAME_PORT + 2, BASE_QUERY_PORT + 1, BASE_RCON_PORT + 1));
    }

    #[test]
    fn user_systemd_env_overrides_injects_missing_runtime_dir_and_bus() {
        let dir = std::env::temp_dir().join(format!("ark-xdg-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bus = dir.join("bus");
        std::fs::write(&bus, b"").unwrap();

        let overrides = user_systemd_env_overrides(None, None, &dir);
        assert_eq!(overrides.len(), 2);
        assert_eq!(overrides[0], ("XDG_RUNTIME_DIR", dir.display().to_string()));
        assert_eq!(overrides[1], ("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}", bus.display())));

        // Preserves caller env when already set.
        let already = user_systemd_env_overrides(Some("/run/user/1000"), Some("unix:path=/run/user/1000/bus"), &dir);
        assert!(already.is_empty());

        // Injects empty-string env overrides too.
        let empty_env = user_systemd_env_overrides(Some(""), Some("  "), &dir);
        assert_eq!(empty_env.len(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn is_entry_running_falls_back_to_live_receipt_pid_and_rcon_tcp() {
        let dir = std::env::temp_dir().join(format!("ark-tm-running-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let state_dir = dir.join("state");
        std::fs::create_dir_all(&state_dir).unwrap();

        let mut entry = TestMapEntry {
            name: "stage-test".into(),
            owner: "test".into(),
            map: "TheIsland".into(),
            unit: "ark-test-nonexistent-unit-999999.service".into(),
            game_port: 0,
            query_port: 0,
            rcon_port: 0,
            save_dir_name: "TestMap_stage".into(),
            log_file: "TestMap_stage.log".into(),
            dir: dir.clone(),
            state_dir: state_dir.clone(),
            livemods_so: dir.join("liblivemods.so"),
            arkfix_so: dir.join("libarkfix.so"),
            admin_password: "pw".into(),
            server_password: "pw".into(),
            mods: vec![],
            no_dinos: false,
            offpc_client: false,
            source_save_map: Some("TheIsland".into()),
            supervised: false,
            prod_gate: false,
            created_unix: 0,
        };

        // Missing unit, no receipt, port 0 -> not running.
        assert!(!entry.is_running());

        // Live PID in arkfix-loaded.json -> running even without systemd --user bus.
        std::fs::write(
            state_dir.join(ark_contracts::paths::ARKFIX_LOADED_JSON),
            format!("{{\"pid\": {}}}", std::process::id()),
        )
        .unwrap();
        assert_eq!(entry.receipt_live_pid(), Some(std::process::id()));
        assert!(entry.is_running());

        // Remove receipt and bind a local RCON TCP listener -> running via TCP fallback.
        let _ = std::fs::remove_file(state_dir.join(ark_contracts::paths::ARKFIX_LOADED_JSON));
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        entry.rcon_port = listener.local_addr().unwrap().port();
        assert!(entry.is_running());
        drop(listener);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The panel runs as a system service with no user session env: a bare
    /// `Command::new("systemd-run"|"systemctl")` with `--user` fails there ("No medium found"),
    /// which refused every website mod add. Every user-unit call goes through `user_systemd_cmd`.
    #[test]
    fn every_user_systemd_call_carries_the_user_bus_env() {
        fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    out.push(p);
                }
            }
        }
        let mut files = Vec::new();
        walk(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut files);
        let mut bad = Vec::new();
        for f in files {
            let text = std::fs::read_to_string(&f).unwrap();
            for (i, _) in text.match_indices("Command::new(\"system") {
                let window: String = text[i..].chars().take(160).collect();
                if window.contains("\"--user\"") {
                    bad.push(format!("{}: {}", f.display(), window.lines().next().unwrap_or("")));
                }
            }
        }
        assert!(bad.is_empty(), "use user_systemd_cmd for --user units:\n{}", bad.join("\n"));
    }
}
