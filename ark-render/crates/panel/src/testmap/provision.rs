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

/// `ark testmap up --help`: every flag (agents grepped this file to learn them, Dec 14).
pub(crate) const UP_USAGE: &str = "usage: ark testmap up <name> [options]
  --owner <who>          lease owner (default $ARK_OWNER/$USER)
  --map <Map>            map to boot (default TheIsland)
  --from-save <Map>      copy that live map's save, configs, live settings and live mod list (live-mods.txt)
  --mods <id,id>         mod list (default: the panel's base mods, or the --from-save map's live-mods.txt)
  --livemods <so>        liblivemods.so to copy (default: the live map's copy, else bin/); must be under the ark dir
  --no-livemods          boot with no livemods at all (stock-truth runs); a later install still hot-loads
  --arkfix <so>          libarkfix.so to copy (default: the live map's copy, else bin/)
  --arkfix-mask <hex>    ARKFIX_MASK for this testmap
  --no-dinos             -NoDinos
  --no-offpc-client      real Steam auth (default keeps Goldberg clients via liboffpc)
  --lan                  bIsLanMatch
  --supervised           run under ark supervise
  --prod-gate            arkfix runs as a production map (ARKFIX_PROD=1)
  --wait                 block until the server answers RCON
  --force                take over a testmap reserved by another owner";

/// `ark testmap up` options.
#[derive(Debug)]
struct UpOpts {
    owner: String,
    map: String,
    from_save: Option<String>,
    mods: Vec<String>,
    mods_explicit: bool,
    livemods_override: Option<PathBuf>,
    no_livemods: bool,
    arkfix_override: Option<PathBuf>,
    arkfix_mask: Option<String>,
    no_dinos: bool,
    offpc_client: bool,
    lan_match: bool,
    supervised: bool,
    prod_gate: bool,
    do_wait: bool,
    force: bool,
}

fn parse_up_opts(opts: &[&str]) -> Result<UpOpts, String> {
    let mut owner = default_owner();
    let mut map = "TheIsland".to_string();
    let mut from_save: Option<String> = None;
    let mut mods: Vec<String> = Vec::new();
    let mut mods_explicit = false;
    let mut livemods_override: Option<PathBuf> = None;
    let mut no_livemods = false;
    let mut arkfix_override: Option<PathBuf> = None;
    let mut arkfix_mask: Option<String> = None;
    let mut no_dinos = false;
    // On by default: the rig slots and the off-PC client run Goldberg Steam identities whose ticket never
    // validates, and only liboffpc keeps them (tools/accept/identity.ts). `--no-offpc-client` tests real Steam auth.
    let mut offpc_client = true;
    let mut lan_match = false;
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
            "--arkfix-mask" if i + 1 < opts.len() => {
                arkfix_mask = Some(opts[i + 1].to_string());
                i += 2;
            }
            "--no-livemods" => {
                no_livemods = true;
                i += 1;
            }
            "--help" | "-h" => return Err(UP_USAGE.into()),
            "--no-dinos" => {
                no_dinos = true;
                i += 1;
            }
            "--offpc-client" => {
                offpc_client = true;
                i += 1;
            }
            "--no-offpc-client" => {
                offpc_client = false;
                i += 1;
            }
            "--lan" => {
                lan_match = true;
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
            other => return Err(format!("unknown option '{other}' for 'ark testmap up'\n{UP_USAGE}")),
        }
    }
    if no_livemods && livemods_override.is_some() {
        return Err("--no-livemods and --livemods exclude each other".into());
    }
    Ok(UpOpts { owner, map, from_save, mods, mods_explicit, livemods_override, no_livemods, arkfix_override, arkfix_mask, no_dinos, offpc_client, lan_match, supervised, prod_gate, do_wait, force })
}

pub(crate) fn up(c: &Config, name: &str, opts: &[&str], bind_to: Option<&str>) -> Result<(), String> {
    valid_name(name)?;
    let UpOpts { owner, mut map, from_save, mut mods, mods_explicit, livemods_override, no_livemods, arkfix_override, arkfix_mask, no_dinos, offpc_client, lan_match, supervised, prod_gate, do_wait, force } = parse_up_opts(opts)?;

    // Resolve `--from-save <Map>` to a real cluster map name and inherit its mods if not overridden.
    let source_save_map = if let Some(ref raw_src) = from_save {
        let found = c
            .resolve_map(raw_src)
            .map_err(|_| format!("--from-save '{raw_src}' did not match any cluster map"))?;
        map = found.map.clone();
        if !mods_explicit {
            // The live map runs its live-mods.txt (load order), not only the panel's base mods:
            // a --from-save testmap that loaded 4 of TheIsland's 8 mods was a different world (Dec 14).
            mods = live_mod_ids(&std::fs::read_to_string(c.live_mods_file(&found.map)).unwrap_or_default()).unwrap_or_else(|| c.mods.clone());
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
            let src = so.unwrap_or_else(|| default_lib_source(&c.ark_dir, &map, file));
            copy_own_lib(&src, &dst)?;
            println!("[testmap] {file} sha256 {} from {}", own_lib_matches(&src, &dst)?, src.display());
            Ok(dst)
        };
        let livemods_so = if no_livemods {
            // arkfix loads livemods only when this file exists; a stock-truth run has none.
            let p = dir.join("liblivemods.so");
            let _ = std::fs::remove_file(&p);
            println!("[testmap] liblivemods.so: none (--no-livemods)");
            p
        } else {
            own_copy(livemods_override, "liblivemods.so")?
        };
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
        if lan_match {
            url.push_str("?bIsLanMatch");
        }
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
             export MALLOC_CONF=\"dirty_decay_ms:0,muzzy_decay_ms:0,narenas:2,tcache_max:4096\"\n\
             {gate_env}\
             export ARKFIX_LIVE_SETTINGS={kv}\n\
             export ARKFIX_LIVEMODS={livemods}\n\
             {arkfix_mask_env}\
             exec /usr/bin/stdbuf -oL -eL ./ShooterGameServer \"$(cat {url_file})\" -ansimalloc -server -log={log_file} -FORCELOGFLUSH -NoBattlEye -AltSaveDirectoryName={save_dir_name} -ConfigsUseAltDir{automods}{extra_flags}{low_tick}\n",
            bin_dir = shell_escape(&c.server_dir().join("ShooterGame/Binaries/Linux").display().to_string()),
            log_full = shell_escape(&log_full.display().to_string()),
            // Same as the live maps (config.rs `low_tick_when_empty`): a hardcoded -nitradotest2 ran every testmap at 3 Hz,
            // so sim scenarios (no real player) stepped the world at a third of live speed (Dec 14 2026).
            low_tick = if c.game.low_tick_when_empty { " -nitradotest2" } else { "" },
            arkfix = arkfix_so.display(),
            // crates/offpc: keeps the Wine test client, whose Steam ticket fails, connected.
            offpc = if offpc_client { format!(":{}", c.ark_dir.join("bin/liboffpc.so").display()) } else { String::new() },
            gate_env = gate_env,
            // arkfix reads ARKFIX_MASK at preload init, so boot-only fixes (loadfix, fork save, ram) are in effect from the first line.
            arkfix_mask_env = match &arkfix_mask {
                Some(m) => format!("export ARKFIX_MASK={}\n", shell_escape(m)),
                None => String::new(),
            },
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
    let mut reason: Option<&str> = None;
    let mut i = 0;
    while i < opts.len() {
        if opts[i] == "--owner" && i + 1 < opts.len() {
            caller_owner = Some(opts[i + 1]);
            i += 2;
        } else if opts[i] == "--reason" && i + 1 < opts.len() {
            reason = Some(opts[i + 1]);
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
                return Err(format!("refused: testmap '{name}' is held by '{}'; pass --owner {} (or --force)", e.owner, e.owner));
            }
        }
        e
    };

    // Who stopped it and why, in the journal and beside the testmap (Dec 14: a testmap found
    // "already failed" with nobody knowing whether the reaper, its TTL or a crash ended it).
    let by = reason.map(String::from).unwrap_or_else(|| format!("manual by {}", caller_owner.map(String::from).unwrap_or_else(default_owner)));
    let state = user_unit_state(&entry.unit);
    if !is_unit_running_state(&state) {
        println!("testmap '{}' was not running ({state}): {}", entry.name, describe_exit(&entry.unit));
    }
    let _ = Command::new("logger").args(["-t", "ark-testmap", &format!("testmap {} stopped: {by}", entry.name)]).status();
    let _ = std::fs::write(entry.dir.join("stopped.txt"), format!("{} {by}\n", crate::util::now_unix()));
    if is_unit_running_state(&state) {
        println!("stopping testmap '{}' ({}, {by})...", entry.name, entry.unit);
        let _ = Command::new("systemctl")
            .args(["--user", "stop", &entry.unit])
            .stdin(Stdio::null())
            .status();
        let target = crate::wait::target_from_testmap(c, &entry);
        crate::wait::wait_stopped(&target)?;
        println!("testmap '{}' exited: {}", entry.name, describe_exit(&entry.unit));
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

/// How a stopped unit ended, from systemd's `Result`, `ExecMainCode` and `ExecMainStatus`.
fn describe_exit(unit: &str) -> String {
    let out = Command::new("systemctl")
        .args(["--user", "show", "-p", "Result", "-p", "ExecMainCode", "-p", "ExecMainStatus", "-p", "InactiveEnterTimestamp", unit])
        .stdin(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    exit_summary(&out)
}

/// `systemctl show` lines -> one sentence. SIGABRT (code 2 = killed, or 3 = dumped, status 6) after
/// a stop is UE4's own shutdown abort that every testmap hits, not a crash from the change under test.
pub(crate) fn exit_summary(show: &str) -> String {
    let get = |k: &str| show.lines().find_map(|l| l.strip_prefix(&format!("{k}="))).unwrap_or("").trim().to_string();
    let (result, code, status, at) = (get("Result"), get("ExecMainCode"), get("ExecMainStatus"), get("InactiveEnterTimestamp"));
    let at = if at.is_empty() { String::new() } else { format!(" at {at}") };
    match (code.as_str(), status.as_str()) {
        ("2" | "3", "6") => format!("SIGABRT{at} (the known UE4 abort on stop; not a crash from your change)"),
        ("2" | "3", s) => format!("killed by signal {s}{at} (result {result})"),
        ("1", "0") => format!("clean exit{at}"),
        ("1", s) => format!("exit status {s}{at} (result {result})"),
        _ => format!("result {}{at}", if result.is_empty() { "unknown" } else { &result }),
    }
}

/// Workshop IDs of a `live-mods.txt` body in load order; `None` when it lists none.
pub(crate) fn live_mod_ids(body: &str) -> Option<Vec<String>> {
    let ids: Vec<String> = body.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(String::from).collect();
    if ids.is_empty() { None } else { Some(ids) }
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

/// Pure check deciding whether a resident staging server needs to be provisioned or refreshed.
pub fn staging_needs_refresh(
    entry: Option<&TestMapEntry>,
    running: bool,
    cluster_mods: &[String],
    now_s: u64,
    max_age_secs: u64,
) -> Option<String> {
    let Some(e) = entry else {
        return Some("staging testmap not registered".into());
    };
    if !running {
        return Some(format!("staging testmap '{}' is not running", e.name));
    }
    if e.mods != cluster_mods {
        return Some(format!(
            "cluster mods changed (staging=[{}], cluster=[{}])",
            e.mods.join(","),
            cluster_mods.join(",")
        ));
    }
    let age_s = now_s.saturating_sub(e.created_unix);
    if max_age_secs > 0 && age_s > max_age_secs {
        return Some(format!(
            "staging save is {:.1} days old (limit {:.1} days)",
            age_s as f64 / 86400.0,
            max_age_secs as f64 / 86400.0
        ));
    }
    None
}

fn read_proc_rss_swap_mb(pid: u32) -> (Option<f64>, Option<f64>) {
    let Ok(raw) = std::fs::read_to_string(format!("/proc/{pid}/status")) else {
        return (None, None);
    };
    let parse_kb = |key: &str| -> Option<f64> {
        raw.lines()
            .find(|l| l.starts_with(key))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|v| v.parse::<f64>().ok())
            .map(|kb| kb / 1024.0)
    };
    (parse_kb("VmRSS:"), parse_kb("VmSwap:"))
}

fn try_reclaim_cold_pid(pid: Option<u32>) -> bool {
    let Some(p) = pid else { return false };
    let candidates = ["/usr/local/bin/ark-reclaim-cold", "ark-reclaim-cold"];
    for bin in candidates {
        match Command::new(bin)
            .arg(p.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
        {
            Ok(st) if st.success() => return true,
            Ok(_) => return false,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return false,
        }
    }
    false
}

fn staging_unit_pid(unit: &str) -> Option<u32> {
    let out = Command::new("systemctl")
        .args(["--user", "show", "-p", "MainPID", "--value", unit])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|&p| p > 0)
}

/// Manages the persistent resident staging server (`ark staging up|status|refresh`).
/// Keeps `stage-theisland` resident at 3 Hz idle + zswap (~2.5 GB phys, ~0.3% CPU) so
/// every `ark stage` / `ark release` hot-swaps in <100 ms instead of cold-booting for 174 s.
pub fn cmd_staging(c: &Config, args: &[&str]) -> Result<(), String> {
    let (sub, rest) = match args {
        [] => ("status", &[][..]),
        [s, r @ ..] => (*s, r),
    };
    let mut map_arg = "TheIsland".to_string();
    let mut name_override: Option<String> = None;
    let mut max_age_days: u64 = 7;
    let mut force = false;
    let mut as_json = false;

    let mut i = 0;
    while i < rest.len() {
        match rest[i] {
            "--map" if i + 1 < rest.len() => {
                map_arg = rest[i + 1].to_string();
                i += 2;
            }
            "--name" if i + 1 < rest.len() => {
                name_override = Some(rest[i + 1].to_string());
                i += 2;
            }
            "--max-age-days" if i + 1 < rest.len() => {
                max_age_days = rest[i + 1].parse().map_err(|_| "invalid --max-age-days")?;
                i += 2;
            }
            "--force" => {
                force = true;
                i += 1;
            }
            "--json" => {
                as_json = true;
                i += 1;
            }
            other => return Err(format!("unknown option '{other}' for 'ark staging {sub}'")),
        }
    }

    let map = c.resolve_map(&map_arg)?.map;
    let name = name_override.unwrap_or_else(|| crate::util::stage_testmap_name(&map));
    let reg = load_registry(&c.ark_dir);
    let existing = reg.maps.get(&name).cloned();
    let unit_st = existing
        .as_ref()
        .map(|e| user_unit_state(&e.unit))
        .unwrap_or_else(|| "inactive".into());
    let running = existing.is_some() && is_unit_running_state(&unit_st);

    match sub {
        "status" => {
            let now_s = crate::util::now_unix();
            let reason = staging_needs_refresh(
                existing.as_ref(),
                running,
                &c.mods,
                now_s,
                max_age_days.saturating_mul(86_400),
            );
            let pid = existing.as_ref().and_then(|e| staging_unit_pid(&e.unit));
            let (rss_mb, swap_mb) = pid.map(read_proc_rss_swap_mb).unwrap_or((None, None));
            let rcon_ok = existing.as_ref().is_some_and(|e| {
                running
                    && arkrcon::command_at(
                        "127.0.0.1",
                        e.rcon_port,
                        &e.admin_password,
                        "ListPlayers",
                        std::time::Duration::from_secs(2),
                    )
                    .is_ok()
            });
            let hot_swap = existing.as_ref().is_some_and(|e| {
                crate::util::read_json_file(&e.state_dir.join(ark_contracts::paths::ARKFIX_LOADED_JSON))
                    .is_some_and(|v| v["hot_swap"].as_bool() == Some(true))
            });
            let age_s = existing.as_ref().map(|e| now_s.saturating_sub(e.created_unix));
            if as_json {
                let v = serde_json::json!({
                    "name": name,
                    "map": map,
                    "registered": existing.is_some(),
                    "unit_state": unit_st,
                    "running": running,
                    "rcon_ready": rcon_ok,
                    "hot_swap": hot_swap,
                    "pid": pid,
                    "rss_mb": rss_mb,
                    "swap_mb": swap_mb,
                    "save_age_s": age_s,
                    "needs_refresh": reason.is_some(),
                    "refresh_reason": reason,
                    "game_port": existing.as_ref().map(|e| e.game_port),
                    "rcon_port": existing.as_ref().map(|e| e.rcon_port),
                });
                println!("{}", serde_json::to_string_pretty(&v).unwrap());
            } else {
                println!(
                    "staging '{name}' ({map}): state={unit_st} rcon_ready={rcon_ok} hot_swap={hot_swap}"
                );
                if let Some(p) = pid {
                    println!(
                        "  pid={p} rss={}MB swap={}MB age={}h",
                        rss_mb.map(|v| format!("{v:.0}")).unwrap_or_else(|| "?".into()),
                        swap_mb.map(|v| format!("{v:.0}")).unwrap_or_else(|| "?".into()),
                        age_s.unwrap_or(0) / 3600
                    );
                }
                if let Some(r) = reason {
                    println!("  refresh recommended: {r}");
                } else {
                    println!("  resident and fresh (0 s cold boot on next `ark stage` / `ark release`)");
                }
            }
            Ok(())
        }
        "up" => {
            if running && !force {
                let e = existing.as_ref().unwrap();
                let pid = staging_unit_pid(&e.unit);
                let reclaimed = try_reclaim_cold_pid(pid);
                println!(
                    "[staging] '{name}' ({map}) is already resident (ports {}/{}/{}{})",
                    e.game_port,
                    e.query_port,
                    e.rcon_port,
                    if reclaimed { ", cold pages reclaimed to zswap" } else { "" }
                );
                return Ok(());
            }
            if running && force {
                down(c, &name, &["--force"])?;
            }
            let up_args = [
                "--owner",
                "staging",
                "--from-save",
                map.as_str(),
                "--offpc-client",
                "--lan",
                "--wait",
                "--force",
            ];
            up(c, &name, &up_args, None)?;
            let pid = load_registry(&c.ark_dir)
                .maps
                .get(&name)
                .and_then(|e| staging_unit_pid(&e.unit));
            let reclaimed = try_reclaim_cold_pid(pid);
            println!(
                "[staging] resident '{name}' ready for arkswarm + warm staging{}",
                if reclaimed { " (cold pages reclaimed into zswap)" } else { "" }
            );
            Ok(())
        }
        "refresh" => {
            let now_s = crate::util::now_unix();
            let reason = staging_needs_refresh(
                existing.as_ref(),
                running,
                &c.mods,
                now_s,
                max_age_days.saturating_mul(86_400),
            );
            if !force && reason.is_none() {
                println!("[staging] '{name}' ({map}) is already fresh; pass --force to re-clone save");
                return Ok(());
            }
            if let Some(r) = &reason {
                println!("[staging] refreshing '{name}' ({map}): {r}");
            }
            if existing.is_some() {
                down(c, &name, &["--purge", "--force"])?;
            }
            let up_args = [
                "--owner",
                "staging",
                "--from-save",
                map.as_str(),
                "--offpc-client",
                "--lan",
                "--wait",
                "--force",
            ];
            up(c, &name, &up_args, None)?;
            let pid = load_registry(&c.ark_dir)
                .maps
                .get(&name)
                .and_then(|e| staging_unit_pid(&e.unit));
            let _ = try_reclaim_cold_pid(pid);
            println!("[staging] refreshed resident '{name}' from live {map} save");
            Ok(())
        }
        other => Err(format!(
            "unknown staging subcommand '{other}'; usage: ark staging up|status|refresh [--map <Map>] [--max-age-days <N>] [--force] [--json]"
        )),
    }
}

/// Where a testmap copies a server library from when `--arkfix`/`--livemods` is not given: the
/// copy the live map of the same name runs (what `ark promote` keeps current), else `bin/`.
/// `bin/` only changes on a panel release; on Dec 14 2026 it still held a Dec 9 arkfix with
/// Wave 9 dino parking, so testmaps removed awake wild dinos that live never would.
pub fn default_lib_source(ark_dir: &Path, map: &str, file: &str) -> PathBuf {
    let live = ark_dir.join("maps").join(map).join(file);
    if live.is_file() { live } else { ark_dir.join("bin").join(file) }
}

/// Copies a testmap's own library; a missing source is an error, never a testmap that silently
/// boots without arkfix or livemods (Dec 14 2026: `--arkfix /tmp/...` is invisible to the
/// panel's private /tmp, and the testmap came up with neither library loaded).
pub fn copy_own_lib(src: &Path, dst: &Path) -> Result<(), String> {
    if src == dst && dst.is_file() {
        return Ok(());
    }
    if !src.is_file() {
        return Err(format!("{} not found (the panel has a private /tmp; put overrides under the ark dir)", src.display()));
    }
    std::fs::copy(src, dst).map(|_| ()).map_err(|e| format!("copy {} -> {}: {e}", src.display(), dst.display()))
}

/// The short sha of the testmap's own copy, after proving it is byte-for-byte the requested
/// library: the line every `testmap up` prints names the build the testmap boots.
pub fn own_lib_matches(src: &Path, dst: &Path) -> Result<String, String> {
    let want = ark_contracts::sha256::sha256_file(src)?;
    let got = ark_contracts::sha256::sha256_file(dst)?;
    if want != got {
        let short = ark_contracts::sha256::short_hash;
        return Err(format!("{}: copy is {} but {} is {}; refusing to boot a different build", dst.display(), short(&got), src.display(), short(&want)));
    }
    Ok(ark_contracts::sha256::short_hash(&got).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_testmap_keeps_goldberg_clients_unless_told_not_to() {
        assert!(parse_up_opts(&[]).unwrap().offpc_client);
        assert!(parse_up_opts(&["--owner", "w", "--offpc-client"]).unwrap().offpc_client);
        assert!(!parse_up_opts(&["--no-offpc-client", "--wait"]).unwrap().offpc_client);
        assert!(parse_up_opts(&["--bogus"]).unwrap_err().contains("unknown option '--bogus'"));
    }

    #[test]
    fn up_help_lists_every_flag_the_parser_takes() {
        let help = parse_up_opts(&["--help"]).unwrap_err();
        for flag in ["--owner", "--map", "--from-save", "--mods", "--livemods", "--no-livemods", "--arkfix", "--arkfix-mask", "--no-dinos", "--no-offpc-client", "--lan", "--supervised", "--prod-gate", "--wait", "--force"] {
            assert!(help.contains(flag), "{flag} missing from UP_USAGE");
        }
        assert!(parse_up_opts(&["--no-livemods"]).unwrap().no_livemods);
        assert!(parse_up_opts(&["--no-livemods", "--livemods", "/srv/ark/x.so"]).is_err());
    }

    #[test]
    fn a_stopped_testmap_says_how_it_ended() {
        assert!(exit_summary("Result=signal\nExecMainCode=2\nExecMainStatus=6\n").contains("known UE4 abort on stop"));
        assert!(exit_summary("Result=core-dump\nExecMainCode=3\nExecMainStatus=11\n").contains("signal 11"));
        assert!(exit_summary("Result=success\nExecMainCode=1\nExecMainStatus=0\n").starts_with("clean exit"));
        assert!(exit_summary("").contains("unknown"));
    }

    #[test]
    fn from_save_takes_the_live_maps_mod_list_in_load_order() {
        assert_eq!(live_mod_ids("731604991\n\n 1404697612 \n# note\n").unwrap(), vec!["731604991", "1404697612"]);
        assert_eq!(live_mod_ids("\n"), None);
    }

    #[test]
    fn testmaps_never_hardcode_the_3_hz_idle_switch() {
        // Dec 14: a literal -nitradotest2 in the launch line ran every sim testmap at 3 Hz.
        let src = include_str!("provision.rs");
        let hardcoded = src.lines().filter(|l| l.contains("-nitradotest2") && !l.contains("low_tick") && !l.trim_start().starts_with("//") && !l.contains("contains(")).count();
        assert_eq!(hardcoded, 0);
    }

    #[test]
    fn a_testmap_library_copy_must_match_its_source_byte_for_byte() {
        let dir = std::env::temp_dir().join(format!("tm-lib-sha-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (src, dst) = (dir.join("src.so"), dir.join("dst.so"));
        std::fs::write(&src, b"what TheIsland runs").unwrap();
        std::fs::write(&dst, b"stale Dec 9 copy").unwrap();
        assert!(own_lib_matches(&src, &dst).unwrap_err().contains("refusing to boot a different build"));
        copy_own_lib(&src, &dst).unwrap();
        let want = ark_contracts::sha256::sha256_file(&src).unwrap();
        assert_eq!(own_lib_matches(&src, &dst).unwrap(), want[..12]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn testmap_libraries_default_to_the_live_map_copy_not_the_release_bin() {
        let ark = std::env::temp_dir().join(format!("tm-lib-src-{}", std::process::id()));
        let (bin, live) = (ark.join("bin"), ark.join("maps/TheIsland"));
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&live).unwrap();
        std::fs::write(bin.join("libarkfix.so"), b"dec09").unwrap();
        std::fs::write(live.join("libarkfix.so"), b"live").unwrap();
        assert_eq!(default_lib_source(&ark, "TheIsland", "libarkfix.so"), live.join("libarkfix.so"));
        assert_eq!(default_lib_source(&ark, "Ragnarok", "libarkfix.so"), bin.join("libarkfix.so"));
        let dst = ark.join("tm.so");
        assert!(copy_own_lib(&ark.join("missing.so"), &dst).unwrap_err().contains("not found"));
        copy_own_lib(&live.join("libarkfix.so"), &dst).unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), b"live");
        let _ = std::fs::remove_dir_all(&ark);
    }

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
    fn staging_needs_refresh_detects_missing_stopped_mod_drift_and_stale_save() {
        let now = 1_796_700_000;
        let mods = vec!["1404697612".to_string()];
        assert!(staging_needs_refresh(None, false, &mods, now, 7 * 24 * 3600).is_some());

        let entry = TestMapEntry {
            name: "stage-theisland".into(),
            owner: "staging".into(),
            map: "TheIsland".into(),
            unit: "ark-test-stage-theisland.service".into(),
            game_port: 7821,
            query_port: 27042,
            rcon_port: 32353,
            save_dir_name: "TestMap_stage-theisland".into(),
            log_file: "TestMap_stage-theisland.log".into(),
            dir: PathBuf::from("/tmp/s"),
            state_dir: PathBuf::from("/tmp/s/state"),
            livemods_so: PathBuf::from("/tmp/s/liblivemods.so"),
            arkfix_so: PathBuf::from("/tmp/s/libarkfix.so"),
            admin_password: "pw".into(),
            server_password: "pw".into(),
            mods: mods.clone(),
            no_dinos: false,
            offpc_client: true,
            source_save_map: Some("TheIsland".into()),
            supervised: false,
            prod_gate: false,
            created_unix: now - 3600,
        };
        assert_eq!(staging_needs_refresh(Some(&entry), true, &mods, now, 7 * 24 * 3600), None);
        assert!(staging_needs_refresh(Some(&entry), false, &mods, now, 7 * 24 * 3600).is_some());
        assert!(
            staging_needs_refresh(
                Some(&entry),
                true,
                &["1404697612".into(), "2863707757".into()],
                now,
                7 * 24 * 3600
            )
            .unwrap()
            .contains("mods changed")
        );
        let old = TestMapEntry { created_unix: now - 8 * 86_400, ..entry };
        assert!(
            staging_needs_refresh(Some(&old), true, &mods, now, 7 * 24 * 3600)
                .unwrap()
                .contains("days old")
        );
    }
}
