//! Isolated, named testmaps on the VPS (`ark testmap up|down|list|status`).
//!
//! Each testmap gets its own systemd `--user` unit (`ark-test-<name>.service`),
//! collision-free ports (game, raw, query, RCON), isolated save folder (`TestMap_<name>`),
//! log file (`TestMap_<name>.log`), state folder (`/srv/ark/testmaps/<name>/state/`), and
//! its own hot-reloading `liblivemods.so` copy so parallel agent threads never collide.
use crate::config::{self, Config};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::net::{TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const BASE_GAME_PORT: u16 = 7821;
const BASE_QUERY_PORT: u16 = 27042;
const BASE_RCON_PORT: u16 = 32353;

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
    /// Lets in the off-PC test client (tools/bench/winclient.sh): preloads crates/offpc,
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

fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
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

fn save_registry(ark_dir: &Path, reg: &Registry) -> Result<(), String> {
    let dir = root_dir(ark_dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
    let p = registry_path(ark_dir);
    let tmp = p.with_extension("json.tmp");
    let body = serde_json::to_string_pretty(reg).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, format!("{body}\n")).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &p).map_err(|e| format!("rename {}: {e}", p.display()))
}

#[cfg(unix)]
struct RegistryLock(std::fs::File);

#[cfg(unix)]
impl Drop for RegistryLock {
    fn drop(&mut self) {
        use std::os::unix::io::AsRawFd;
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

#[cfg(unix)]
fn lock_registry(ark_dir: &Path) -> Result<RegistryLock, String> {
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
fn lock_registry(_ark_dir: &Path) -> Result<(), String> {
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

fn port_free_udp(p: u16) -> bool {
    UdpSocket::bind(("0.0.0.0", p)).is_ok()
}

fn port_free_tcp(p: u16) -> bool {
    TcpListener::bind(("0.0.0.0", p)).is_ok()
}

fn allocate_ports(c: &Config, reg: &Registry, check_os_bind: bool) -> Result<(u16, u16, u16), String> {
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

pub fn cmd(c: &Config, args: &[&str]) -> Result<(), String> {
    match args {
        ["list"] | [] => list(c),
        ["up", name, rest @ ..] => up(c, name, rest, None),
        ["hold", name, rest @ ..] => hold(c, name, rest),
        ["down", name, rest @ ..] => down(c, name, rest),
        ["status", name, rest @ ..] => status_one(c, name, rest),
        _ => Err(
            "usage:\n  ark testmap hold <name> [up options]   up for as long as this command's input stays open\n  ark testmap up <name> [--owner <who>] [--map <Map>] [--from-save <Map>] [--mods <id,id>] [--livemods <so>] [--arkfix <so>] [--no-dinos] [--offpc-client] [--supervised] [--prod-gate] [--wait] [--force]\n  ark testmap down <name> [--purge] [--force]\n  ark testmap list\n  ark testmap status <name> [--json]"
                .into(),
        ),
    }
}

fn default_owner() -> String {
    std::env::var("ARK_OWNER")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var("USER").ok().filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| "unknown".into())
}

/// `ark testmap hold <name> [up options]`: the testmap lives exactly as long as its user.
/// Brings it up unless it is already running, then waits for this command's input to close,
/// which happens when the ssh session, tool run or agent session that started it ends, and
/// stops the testmap it started. The hold runs in its own systemd scope and the testmap's
/// unit is bound to that scope, so a killed hold stops the testmap too. A testmap left up
/// by plain `up` holds 2-4 GB until someone runs `down`.
fn hold(c: &Config, name: &str, opts: &[&str]) -> Result<(), String> {
    use std::io::{Read, Write};
    valid_name(name)?;
    let scope = format!("ark-hold-{name}.scope");
    if !opts.contains(&"--in-scope") {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let status = Command::new("systemd-run")
            .args(["--user", "--scope", "--quiet", "--collect", &format!("--unit={scope}")])
            .arg(exe)
            .args(["testmap", "hold", name, "--in-scope"])
            .args(opts)
            .status()
            .map_err(|e| format!("systemd-run failed: {e}"))?;
        return if status.success() { Ok(()) } else { Err(format!("hold of testmap '{name}' failed (is it already held? systemctl --user status {scope})")) };
    }
    let mut up_opts: Vec<&str> = opts.iter().copied().filter(|o| *o != "--in-scope").collect();
    let running = find(&c.ark_dir, name).is_some_and(|e| is_unit_running_state(&user_unit_state(&e.unit)));
    if !running {
        if !up_opts.contains(&"--wait") {
            up_opts.push("--wait");
        }
        up(c, name, &up_opts, Some(&scope))?;
    }
    println!("holding testmap '{name}'{}: it stops when this command's input closes", if running { " (already running; left up after)" } else { "" });
    let _ = std::io::stdout().flush();
    #[cfg(unix)]
    unsafe {
        // A hangup or stop interrupts the read below instead of killing the hold before
        // it has taken its testmap down.
        extern "C" fn wake(_: libc::c_int) {}
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = wake as *const () as usize;
        for sig in [libc::SIGHUP, libc::SIGTERM, libc::SIGINT] {
            libc::sigaction(sig, &sa, std::ptr::null_mut());
        }
    }
    let mut buf = [0u8; 4096];
    let mut stdin = std::io::stdin().lock();
    while matches!(stdin.read(&mut buf), Ok(n) if n > 0) {}
    #[cfg(unix)]
    unsafe {
        // The session that held it is gone, and with it the terminal: printing must not fail.
        let null = libc::open(c"/dev/null".as_ptr(), libc::O_WRONLY);
        if null >= 0 {
            libc::dup2(null, 1);
            libc::dup2(null, 2);
        }
    }
    if running { Ok(()) } else { down(c, name, &[]) }
}

fn up(c: &Config, name: &str, opts: &[&str], bind_to: Option<&str>) -> Result<(), String> {
    valid_name(name)?;
    let mut owner = default_owner();
    let mut map = "TheIsland".to_string();
    let mut from_save: Option<String> = None;
    let mut mods: Vec<String> = Vec::new();
    let mut mods_explicit = false;
    let mut livemods_override: Option<PathBuf> = None;
    let mut arkfix_override: Option<PathBuf> = None;
    let mut no_dinos = false;
    let mut offpc_client = false;
    let mut supervised = false;
    let mut prod_gate = false;
    let mut do_wait = false;
    let mut force = false;

    let mut i = 0;
    while i < opts.len() {
        match opts[i] {
            "--owner" if i + 1 < opts.len() => {
                owner = opts[i + 1].to_string();
                i += 2;
            }
            "--map" if i + 1 < opts.len() => {
                map = opts[i + 1].to_string();
                i += 2;
            }
            "--from-save" if i + 1 < opts.len() => {
                from_save = Some(opts[i + 1].to_string());
                i += 2;
            }
            "--mods" if i + 1 < opts.len() => {
                mods = opts[i + 1]
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect();
                mods_explicit = true;
                i += 2;
            }
            "--livemods" if i + 1 < opts.len() => {
                livemods_override = Some(PathBuf::from(opts[i + 1]));
                i += 2;
            }
            "--arkfix" if i + 1 < opts.len() => {
                arkfix_override = Some(PathBuf::from(opts[i + 1]));
                i += 2;
            }
            "--no-dinos" => {
                no_dinos = true;
                i += 1;
            }
            "--offpc-client" => {
                offpc_client = true;
                i += 1;
            }
            "--supervised" => {
                supervised = true;
                i += 1;
            }
            "--prod-gate" => {
                prod_gate = true;
                i += 1;
            }
            "--wait" => {
                do_wait = true;
                i += 1;
            }
            "--force" => {
                force = true;
                i += 1;
            }
            other => return Err(format!("unknown option '{other}' for 'ark testmap up'")),
        }
    }

    // Resolve `--from-save <Map>` to a real cluster map name and inherit its mods if not overridden.
    let source_save_map = if let Some(ref raw_src) = from_save {
        let norm = |x: &str| x.to_lowercase().replace([' ', '_', '-'], "");
        let want = norm(raw_src);
        let found = c
            .cluster_maps()
            .into_iter()
            .find(|m| norm(&m.map) == want || norm(&m.title) == want)
            .ok_or_else(|| format!("--from-save '{raw_src}' did not match any cluster map"))?;
        map = found.map.clone();
        if !mods_explicit {
            mods = c.mods.clone();
        }
        Some(found.map)
    } else {
        None
    };

    let entry = {
        let _lock = lock_registry(&c.ark_dir)?;
        let mut reg = load_registry(&c.ark_dir);
        let unit = format!("ark-test-{name}.service");
        let unit_state = user_unit_state(&unit);

        if is_unit_running_state(&unit_state) {
            if let Some(existing) = reg.maps.get(name) {
                return Err(format!(
                    "testmap '{name}' is already {unit_state} (owner: {}, unit: {}, map: {}, ports: game={} query={} rcon={}). Pick a different name or stop it with 'ark testmap down {name}'.",
                    existing.owner, existing.unit, existing.map, existing.game_port, existing.query_port, existing.rcon_port
                ));
            }
            return Err(format!(
                "systemd user unit '{unit}' is already {unit_state}; stop it with 'systemctl --user stop {unit}' or pick another name."
            ));
        }

        if let Some(existing) = reg.maps.get(name) {
            if existing.owner != owner && !force {
                return Err(format!(
                    "testmap '{name}' is reserved by '{}' (currently {unit_state}). Pass --force to take over or pick another name.",
                    existing.owner
                ));
            }
        }

        let (game_port, query_port, rcon_port) = if let Some(prev) = reg.maps.get(name) {
            if port_free_udp(prev.game_port)
                && port_free_udp(prev.game_port + 1)
                && port_free_udp(prev.query_port)
                && port_free_tcp(prev.rcon_port)
            {
                (prev.game_port, prev.query_port, prev.rcon_port)
            } else {
                allocate_ports(c, &reg, true)?
            }
        } else {
            allocate_ports(c, &reg, true)?
        };

        let dir = root_dir(&c.ark_dir).join(name);
        let state_dir = dir.join("state");
        std::fs::create_dir_all(&state_dir).map_err(|e| format!("mkdir {}: {e}", state_dir.display()))?;

        // Each testmap loads its own copies, so `ark stage` swaps a library into this
        // testmap only (an arkfix stage once wrote bin/libarkfix.so, which every other
        // testmap loads and live maps fall back to).
        let own_copy = |so: Option<PathBuf>, file: &str| -> Result<PathBuf, String> {
            let dst = dir.join(file);
            let src = so.unwrap_or_else(|| c.ark_dir.join("bin").join(file));
            if src != dst && src.exists() {
                std::fs::copy(&src, &dst)
                    .map_err(|e| format!("copy {} -> {}: {e}", src.display(), dst.display()))?;
            }
            Ok(dst)
        };
        let livemods_so = own_copy(livemods_override, "liblivemods.so")?;
        let arkfix_so = own_copy(arkfix_override, "libarkfix.so")?;

        let save_dir_name = format!("TestMap_{name}");
        let log_file = format!("TestMap_{name}.log");
        let admin_password = c.game.admin_password.clone();
        let server_password = c.game.server_password.clone();

        // When `--from-save <Map>` is set, copy that production map's save and config files
        // into the isolated `TestMap_<name>` save folder (read-only copy; prod save untouched).
        if let Some(ref src_map) = source_save_map {
            let dst_save_dir = c.saved_dir().join(&save_dir_name);
            std::fs::create_dir_all(&dst_save_dir).map_err(|e| format!("mkdir {}: {e}", dst_save_dir.display()))?;
            let main_ark = c.map_save_file(src_map).ok_or_else(|| format!("no save of {src_map} found; cannot create staging copy"))?;
            let src_save_dir = main_ark.parent().ok_or("save has no folder")?;
            let copied = copy_save_folder(src_save_dir, &c.saved_dir().join(src_map), &dst_save_dir, src_map)?;
            println!("[testmap] copied {copied} save file(s) from {} -> {save_dir_name}", main_ark.display());
            // Mirror current live-settings.kv and fast-spawns.mode from the source map if present.
            let src_kv = c.live_settings_file(src_map);
            if src_kv.exists() {
                let _ = std::fs::copy(&src_kv, state_dir.join("live-settings.kv"));
            }
            let src_spawns = c.map_dir(src_map).join("fast-spawns.mode");
            if src_spawns.exists() {
                let _ = std::fs::copy(&src_spawns, state_dir.join("fast-spawns.mode"));
            }
        }

        if offpc_client {
            set_offpc_timeouts(&c.saved_dir().join(&save_dir_name).join("Config/LinuxServer/Engine.ini"))?;
        }

        let mut url = format!(
            "{map}?listen?SessionName=TestMap {name}?MaxPlayers=10?Port={game_port}?QueryPort={query_port}?RCONEnabled=True?RCONPort={rcon_port}?ServerAdminPassword={admin_password}?ServerPassword={server_password}?AltSaveDirectoryName={save_dir_name}"
        );
        if !mods.is_empty() {
            let mlist = mods.join(",");
            url.push_str(&format!("?ActiveMods={mlist}?GameModIds={mlist}"));
        }
        std::fs::write(dir.join("url.txt"), format!("{url}\n")).map_err(|e| e.to_string())?;

        // Seed empty state files so livemods/arkfix have a clean directory from tick 0.
        let kv_path = state_dir.join("live-settings.kv");
        if !kv_path.exists() {
            let _ = std::fs::write(&kv_path, "");
        }
        let _ = std::fs::write(state_dir.join("live-mods.txt"), if mods.is_empty() { String::new() } else { format!("{}\n", mods.join("\n")) });

        let extra_flags = format!(
            "{}{}",
            if no_dinos { " -NoDinos" } else { "" },
            if offpc_client { " -UseOldAuthenticaionTiming" } else { "" }
        );
        let automods = if mods.is_empty() { "" } else { " -automanagedmods" };
        let log_full = c.server_dir().join("ShooterGame/Saved/Logs").join(&log_file);
        let gate_env = if prod_gate {
            format!(
                "export ARKFIX_PROD=1\nexport ARKFIX_MAP={}\nexport ARKFIX_GATE_DIR={}\n",
                shell_escape(&map),
                shell_escape(&dir.join("gate").display().to_string())
            )
        } else {
            format!(
                "export ARKFIX_TESTMAP={}\nexport ARKFIX_MAP={}\nexport ARKFIX_GATE_DIR={}\n",
                shell_escape(name),
                shell_escape(&map),
                shell_escape(&dir.join("gate").display().to_string())
            )
        };

        let inner_sh = format!(
            "#!/bin/sh\n\
             set -e\n\
             cd {bin_dir}\n\
             rm -f {log_full}\n\
             export LD_PRELOAD=\"/usr/lib/x86_64-linux-gnu/libjemalloc.so.2:{arkfix}{offpc}\"\n\
             export MALLOC_CONF=\"dirty_decay_ms:0,muzzy_decay_ms:0\"\n\
             {gate_env}\
             export ARKFIX_LIVE_SETTINGS={kv}\n\
             export ARKFIX_LIVEMODS={livemods}\n\
             exec /usr/bin/stdbuf -oL -eL ./ShooterGameServer \"$(cat {url_file})\" -ansimalloc -server -log={log_file} -FORCELOGFLUSH -NoBattlEye -AltSaveDirectoryName={save_dir_name} -ConfigsUseAltDir{automods}{extra_flags} -nitradotest2\n",
            bin_dir = shell_escape(&c.server_dir().join("ShooterGame/Binaries/Linux").display().to_string()),
            log_full = shell_escape(&log_full.display().to_string()),
            arkfix = arkfix_so.display(),
            // crates/offpc: keeps the Wine test client, whose Steam ticket fails, connected.
            offpc = if offpc_client { format!(":{}", c.ark_dir.join("bin/liboffpc.so").display()) } else { String::new() },
            gate_env = gate_env,
            kv = shell_escape(&kv_path.display().to_string()),
            livemods = shell_escape(&livemods_so.display().to_string()),
            url_file = shell_escape(&dir.join("url.txt").display().to_string()),
            log_file = log_file,
            save_dir_name = save_dir_name,
            automods = automods,
            extra_flags = extra_flags,
        );
        let inner_sh_path = dir.join("run-inner.sh");
        let run_sh_path = dir.join("run.sh");
        std::fs::write(&inner_sh_path, &inner_sh).map_err(|e| e.to_string())?;
        if supervised {
            let ark_bin = c.ark_dir.join("bin/ark");
            let sup_sh = format!(
                "#!/bin/sh\n\
                 export ARK_CONFIG={cfg}\n\
                 export ARK_CRASH_WINDOW_SECS=\"${{ARK_CRASH_WINDOW_SECS:-180}}\"\n\
                 exec {ark} supervise --testmap {name}\n",
                cfg = shell_escape(&c.ark_dir.join("panel.json").display().to_string()),
                ark = shell_escape(&ark_bin.display().to_string()),
                name = shell_escape(name),
            );
            std::fs::write(&run_sh_path, sup_sh).map_err(|e| e.to_string())?;
        } else {
            std::fs::write(&run_sh_path, &inner_sh).map_err(|e| e.to_string())?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&inner_sh_path, std::fs::Permissions::from_mode(0o755));
            let _ = std::fs::set_permissions(&run_sh_path, std::fs::Permissions::from_mode(0o755));
        }

        // Clear any prior failed systemd unit before starting.
        let _ = Command::new("systemctl")
            .args(["--user", "reset-failed", &unit])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();

        let entry = TestMapEntry {
            name: name.to_string(),
            owner,
            map,
            unit,
            game_port,
            query_port,
            rcon_port,
            save_dir_name,
            log_file,
            dir,
            state_dir,
            livemods_so,
            arkfix_so,
            admin_password,
            server_password,
            mods,
            no_dinos,
            offpc_client,
            source_save_map,
            supervised,
            prod_gate,
            created_unix: now_unix(),
        };
        reg.maps.insert(name.to_string(), entry.clone());
        save_registry(&c.ark_dir, &reg)?;

        // Write registry BEFORE launching systemd-run when supervised so `ark supervise --testmap`
        // finds its own entry on tick 0.
        let bind: Vec<String> = bind_to.map(|u| vec![format!("--property=BindsTo={u}"), format!("--property=After={u}")]).unwrap_or_default();
        let out = Command::new("systemd-run")
            .args([
                "--user",
                &format!("--unit=ark-test-{name}"),
                &format!("--description=ARK testmap {name} (owner: {})", entry.owner),
                "--property=KillSignal=SIGINT",
                "--property=TimeoutStopSec=30",
            ])
            .args(&bind)
            .arg(&run_sh_path)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("systemd-run failed: {e}"))?;
        if !out.status.success() {
            reg.maps.remove(name);
            let _ = save_registry(&c.ark_dir, &reg);
            return Err(format!(
                "failed to start {}: {}",
                entry.unit,
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        entry
    };

    println!(
        "started testmap '{}' (owner: {}, map: {}, unit: {}, ports: game={} query={} rcon={}, livemods: {})",
        entry.name,
        entry.owner,
        entry.map,
        entry.unit,
        entry.game_port,
        entry.query_port,
        entry.rcon_port,
        entry.livemods_so.display()
    );
    if do_wait {
        let target = crate::wait::target_from_testmap(c, &entry);
        crate::wait::wait_ready(&target)?;
    }
    Ok(())
}

fn down(c: &Config, name: &str, opts: &[&str]) -> Result<(), String> {
    let purge = opts.contains(&"--purge");
    let force = opts.contains(&"--force");
    let mut caller_owner: Option<&str> = None;
    let mut i = 0;
    while i < opts.len() {
        if opts[i] == "--owner" && i + 1 < opts.len() {
            caller_owner = Some(opts[i + 1]);
            i += 2;
        } else {
            i += 1;
        }
    }

    let entry = {
        let _lock = lock_registry(&c.ark_dir)?;
        let reg = load_registry(&c.ark_dir);
        let Some(e) = reg.maps.get(name).cloned() else {
            return Err(format!("no testmap called '{name}'; run 'ark testmap list'"));
        };
        if let Some(who) = caller_owner {
            if who != e.owner && !force {
                return Err(format!("testmap '{name}' is owned by '{}'; pass --force to stop it", e.owner));
            }
        }
        e
    };

    let state = user_unit_state(&entry.unit);
    if is_unit_running_state(&state) {
        println!("stopping testmap '{}' ({})...", entry.name, entry.unit);
        let _ = Command::new("systemctl")
            .args(["--user", "stop", &entry.unit])
            .stdin(Stdio::null())
            .status();
        let target = crate::wait::target_from_testmap(c, &entry);
        crate::wait::wait_stopped(&target)?;
    }
    let _ = Command::new("systemctl")
        .args(["--user", "reset-failed", &entry.unit])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    {
        let _lock = lock_registry(&c.ark_dir)?;
        let mut reg = load_registry(&c.ark_dir);
        reg.maps.remove(name);
        save_registry(&c.ark_dir, &reg)?;
    }

    if purge {
        let _ = std::fs::remove_dir_all(&entry.dir);
        let save_path = c.server_dir().join("ShooterGame/Saved").join(&entry.save_dir_name);
        let _ = std::fs::remove_dir_all(&save_path);
        println!("removed testmap '{}' and purged its state + save", entry.name);
    } else {
        println!("stopped testmap '{}' (ports {}/{}/{} released)", entry.name, entry.game_port, entry.query_port, entry.rcon_port);
    }
    Ok(())
}

fn list(c: &Config) -> Result<(), String> {
    let reg = load_registry(&c.ark_dir);
    if reg.maps.is_empty() {
        println!("No managed testmaps registered. Create one with: ark testmap up <name> --owner <you>");
    } else {
        println!("{:<14} {:<10} {:<16} {:<12} {:<18} {}", "NAME", "STATE", "OWNER", "MAP", "PORTS(G/Q/R)", "UNIT");
        for e in reg.maps.values() {
            let st = user_unit_state(&e.unit);
            let live = if st == "active" {
                if arkrcon::command_at("127.0.0.1", e.rcon_port, &e.admin_password, "ListPlayers", std::time::Duration::from_millis(800)).is_ok() {
                    "online"
                } else {
                    "starting"
                }
            } else {
                st.as_str()
            };
            let ports = format!("{}/{}/{}", e.game_port, e.query_port, e.rcon_port);
            println!("{:<14} {:<10} {:<16} {:<12} {:<18} {}", e.name, live, e.owner, e.map, ports, e.unit);
        }
    }

    // Also surface any unmanaged legacy `ark-*` user units so no thread blindly collides with them.
    if let Ok(out) = Command::new("systemctl")
        .args(["--user", "list-units", "--all", "ark-*", "--no-legend", "--plain"])
        .stdin(Stdio::null())
        .output()
    {
        let text = String::from_utf8_lossy(&out.stdout);
        let legacy: Vec<&str> = text
            .lines()
            .filter(|l| !l.trim().is_empty() && !l.starts_with("ark-test-") && !l.starts_with("ark-hold-"))
            .collect();
        if !legacy.is_empty() {
            println!("\nLegacy user units (not managed by testmap):");
            for l in legacy {
                println!("  {l}");
            }
        }
    }
    Ok(())
}

fn status_one(c: &Config, name: &str, opts: &[&str]) -> Result<(), String> {
    let as_json = opts.contains(&"--json");
    let Some(e) = find(&c.ark_dir, name) else {
        return Err(format!("no testmap called '{name}'"));
    };
    let st = user_unit_state(&e.unit);
    let rcon_ok = st == "active"
        && arkrcon::command_at("127.0.0.1", e.rcon_port, &e.admin_password, "ListPlayers", std::time::Duration::from_secs(2)).is_ok();
    let state = if rcon_ok { "online" } else if st == "active" { "starting" } else { st.as_str() };
    if as_json {
        let mut v = serde_json::to_value(&e).unwrap();
        v["state"] = serde_json::json!(state);
        v["rcon_ready"] = serde_json::json!(rcon_ok);
        println!("{}", serde_json::to_string_pretty(&v).unwrap());
    } else {
        println!("testmap:  {} ({state})", e.name);
        println!("owner:    {}", e.owner);
        println!("unit:     {}", e.unit);
        println!("map:      {}{}", e.map, if e.no_dinos { " (-NoDinos)" } else { "" });
        println!("ports:    game={} raw={} query={} rcon={}", e.game_port, e.game_port + 1, e.query_port, e.rcon_port);
        println!("state:    {}", e.state_dir.display());
        println!("livemods: {}", e.livemods_so.display());
        println!("log:      {}/ShooterGame/Saved/Logs/{}", c.server_dir().display(), e.log_file);
    }
    Ok(())
}

/// Copies a map's live save with the profiles and tribes beside it from `src_dir`, and its
/// ini files from `cfg_dir` (the map's own folder under `Saved/`).
/// The off-PC client loads a map for about 6 minutes under Wine without sending a packet,
/// and the server drops a connection silent for `ConnectionTimeout` (300 s in the game's
/// DefaultEngine.ini): its first join always failed (PendingConnectionFailure, 2026-12-07).
/// An off-PC testmap waits 30 minutes instead.
fn set_offpc_timeouts(engine_ini: &Path) -> Result<(), String> {
    const SECTION: &str = "[/Script/OnlineSubsystemUtils.IpNetDriver]";
    const KEYS: [&str; 2] = ["InitialConnectTimeout=1800.0", "ConnectionTimeout=1800.0"];
    let old = std::fs::read_to_string(engine_ini).unwrap_or_default();
    let mut out: Vec<String> = Vec::new();
    let mut placed = false;
    for line in old.lines() {
        let key = line.split('=').next().unwrap_or("").trim();
        if key == "InitialConnectTimeout" || key == "ConnectionTimeout" {
            continue;
        }
        out.push(line.to_string());
        if line.trim() == SECTION {
            out.extend(KEYS.iter().map(|k| k.to_string()));
            placed = true;
        }
    }
    if !placed {
        if out.last().is_some_and(|l| !l.trim().is_empty()) {
            out.push(String::new());
        }
        out.push(SECTION.to_string());
        out.extend(KEYS.iter().map(|k| k.to_string()));
    }
    if let Some(d) = engine_ini.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("mkdir {}: {e}", d.display()))?;
    }
    std::fs::write(engine_ini, out.join("\n") + "\n").map_err(|e| format!("write {}: {e}", engine_ini.display()))
}

fn copy_save_folder(src_dir: &Path, cfg_dir: &Path, dst_dir: &Path, map_name: &str) -> Result<usize, String> {
    let mut copied = 0usize;
    let main_ark = format!("{map_name}.ark");
    for entry in std::fs::read_dir(src_dir).map_err(|e| format!("readdir {}: {e}", src_dir.display()))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let src = entry.path();
        if entry.file_type().map_err(|e| e.to_string())?.is_file() {
            // Copy current map save, player profiles, and tribe files; skip old timestamped rollback .ark backups.
            if name == main_ark
                || name.ends_with(".arkprofile")
                || name.ends_with(".arktribe")
                || name.ends_with(".tribebak")
            {
                std::fs::copy(&src, dst_dir.join(&name)).map_err(|e| format!("copy {}: {e}", src.display()))?;
                copied += 1;
            }
        }
    }
    let src_cfg = cfg_dir.join("Config/LinuxServer");
    if src_cfg.is_dir() {
        let dst_cfg = dst_dir.join("Config/LinuxServer");
        std::fs::create_dir_all(&dst_cfg).map_err(|e| format!("mkdir {}: {e}", dst_cfg.display()))?;
        for entry in std::fs::read_dir(&src_cfg).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            if entry.file_type().map_err(|e| e.to_string())?.is_file() {
                std::fs::copy(entry.path(), dst_cfg.join(entry.file_name())).map_err(|e| e.to_string())?;
                copied += 1;
            }
        }
    }
    Ok(copied)
}

fn shell_escape(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offpc_timeouts_replace_old_values_in_the_net_driver_section() {
        let dir = std::env::temp_dir().join(format!("offpc-ini-{}", std::process::id()));
        let ini = dir.join("Config/LinuxServer/Engine.ini");
        set_offpc_timeouts(&ini).unwrap();
        let fresh = std::fs::read_to_string(&ini).unwrap();
        assert!(fresh.contains("[/Script/OnlineSubsystemUtils.IpNetDriver]\nInitialConnectTimeout=1800.0\nConnectionTimeout=1800.0\n"), "{fresh}");
        std::fs::write(&ini, "[/Script/OnlineSubsystemUtils.IpNetDriver]\nNetServerMaxTickRate=120\nConnectionTimeout=300.0\n\n[Core.System]\nPaths=x\n").unwrap();
        set_offpc_timeouts(&ini).unwrap();
        let s = std::fs::read_to_string(&ini).unwrap();
        assert_eq!(s.matches("ConnectionTimeout=1800.0").count(), 1, "{s}");
        assert!(!s.contains("=300.0") && s.contains("NetServerMaxTickRate=120") && s.contains("[Core.System]\nPaths=x"), "{s}");
        let _ = std::fs::remove_dir_all(&dir);
    }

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
