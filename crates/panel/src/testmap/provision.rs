//! Testmap provisioning (`up`/`down`), save-folder cloning, launch script generation, and off-PC timeout patching.
use super::registry::{
    TestMapEntry, allocate_ports, is_unit_running_state, load_registry, lock_registry,
    port_free_tcp, port_free_udp, root_dir, save_registry, user_unit_state, valid_name,
};
use crate::config::Config;
use ark_contracts::paths::{FAST_SPAWNS_MODE, LIVE_MODS_TXT, LIVE_SETTINGS_KV};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn default_owner() -> String {
    std::env::var("ARK_OWNER")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var("USER").ok().filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| "unknown".into())
}

pub(crate) fn up(c: &Config, name: &str, opts: &[&str], bind_to: Option<&str>) -> Result<(), String> {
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
        let found = c
            .resolve_map(raw_src)
            .map_err(|_| format!("--from-save '{raw_src}' did not match any cluster map"))?;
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
                let _ = std::fs::copy(&src_kv, state_dir.join(LIVE_SETTINGS_KV));
            }
            let src_spawns = c.map_dir(src_map).join(FAST_SPAWNS_MODE);
            if src_spawns.exists() {
                let _ = std::fs::copy(&src_spawns, state_dir.join(FAST_SPAWNS_MODE));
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
        let kv_path = state_dir.join(LIVE_SETTINGS_KV);
        if !kv_path.exists() {
            let _ = std::fs::write(&kv_path, "");
        }
        let _ = std::fs::write(
            state_dir.join(LIVE_MODS_TXT),
            if mods.is_empty() { String::new() } else { format!("{}\n", mods.join("\n")) },
        );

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
            created_unix: crate::util::now_unix(),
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

pub(crate) fn down(c: &Config, name: &str, opts: &[&str]) -> Result<(), String> {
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

/// Copies a map's live save with the profiles and tribes beside it from `src_dir`, and its
/// ini files from `cfg_dir` (the map's own folder under `Saved/`).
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
}
