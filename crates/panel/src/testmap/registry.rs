//! Isolated, named testmap registry, flock locking, name validation, systemd state queries, and port allocation.
use crate::config::{self, Config};
use ark_contracts::kv::atomic_write;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::net::{TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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

pub fn user_unit_state(unit: &str) -> String {
    Command::new("systemctl")
        .args(["--user", "is-active", unit])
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
}
