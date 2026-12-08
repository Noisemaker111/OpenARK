//! `ark stage`: verifies artifacts on a staging testmap copy with a client connected and records pass hashes.
use super::store::{
    PassRecord, atomic_copy, block_artifact, check_blocked, default_actor, find_fatal_log_lines,
    ping_arkfix, read_log_from, read_pass, read_tail_crash_reason, record_live_change, record_pass,
    target_supports_hotswap, testmap_pid_sync, wait_hotswap_receipt,
};
use crate::config::{self, Config};
use crate::testmap;
use crate::util::{now_unix, read_json_file, stage_testmap_name};
use crate::wait::{self, DirWatch, wait_until_in_dir};
use ark_contracts::kv::atomic_write;
use ark_contracts::paths::{
    ARKFIX_LOADED_JSON, FAST_SPAWNS_MODE, LIVE_MOD_RELOAD_REQ, LIVE_MOD_RELOAD_RES, LIVE_MODS_JSON,
    LIVE_MODS_TXT, LIVEMODS_LOADED_JSON, SPAWN_DIAG_JSON, SPAWN_DIAG_REQ, staging_dir,
};
use ark_contracts::sha256::{
    hash_mod, hash_spawns_mode, normalize_spawns_mode, sha256_file as hash_file, short_hash,
};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn send_warm_client_ping(win64_dir: &Path) -> Result<String, String> {
    let id = format!("stage-{}-{}", std::process::id(), now_unix());
    atomic_write(&win64_dir.join("ark-bench-req.txt"), &format!("#id={id}\n"))
        .map_err(|e| format!("write warm client ping: {e}"))?;
    Ok(id)
}

fn wait_warm_client_ping(win64_dir: &Path, id: &str, timeout: Duration) -> Result<Value, String> {
    let res = win64_dir.join("ark-bench-res.json");
    wait_until_in_dir(win64_dir, &["ark-bench-res.json"], timeout, || {
        let v = read_json_file(&res)?;
        (v["id"].as_str() == Some(id)).then_some(v)
    })
    .ok_or_else(|| format!("warm client in {} did not answer ping within {} s", win64_dir.display(), timeout.as_secs()))
}

fn warm_client_status_ok(win64_dir: &Path) -> bool {
    let Some(st) = read_json_file(&win64_dir.join("ark-bench-status.json")) else { return false };
    let unix_s = st["unix_s"].as_u64().unwrap_or(0);
    st["serving"].as_bool() == Some(true)
        && st["connected"].as_bool() == Some(true)
        && st["in_body"].as_bool() == Some(true)
        && now_unix().saturating_sub(unix_s) <= 20
}

fn discover_warm_client_dir(ark_dir: &Path, tm_name: &str) -> Option<PathBuf> {
    let meta = ark_dir.join("winclient/warm").join(format!("{tm_name}.json"));
    let v = read_json_file(&meta)?;
    let dir = PathBuf::from(v["win64"].as_str()?);
    let st = read_json_file(&dir.join("ark-bench-status.json"))?;
    let unix_s = st["unix_s"].as_u64().unwrap_or(0);
    if st["serving"].as_bool() == Some(true) && now_unix().saturating_sub(unix_s) <= 20 {
        Some(dir)
    } else {
        None
    }
}

fn build_passed(gate_dir: &Path, kind: &str, hash: &str) -> bool {
    read_pass(gate_dir, kind, "", hash).is_some_and(|p| p.client_connected && p.save_copied)
}

pub(crate) fn stage_all_todo(gate_dir: &Path, libs: &[(&str, String)]) -> Result<Vec<(String, String, String)>, String> {
    let mut todo = Vec::new();
    for (kind, path) in libs {
        let hash = hash_file(Path::new(path))?;
        if let Some(blk) = check_blocked(gate_dir, &hash) {
            return Err(format!("REFUSED: {kind} {} is BLOCKED ({}); build a fixed one first", short_hash(&hash), blk.reason));
        }
        if build_passed(gate_dir, kind, &hash) {
            println!("[stage] {kind} {} already passed staging; skipped", short_hash(&hash));
        } else {
            todo.push((kind.to_string(), path.clone(), hash));
        }
    }
    Ok(todo)
}

fn cmd_stage_all(c: &Config, args: &[&str]) -> Result<(), String> {
    let t0 = Instant::now();
    let staging = staging_dir(&c.gate_dir());
    let mut livemods = staging.join("liblivemods.so").display().to_string();
    let mut arkfix = staging.join("libarkfix.so").display().to_string();
    let mut dry_run = false;
    let mut forward: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match (args[i], args.get(i + 1)) {
            ("--livemods", Some(v)) => {
                livemods = v.to_string();
                i += 2;
            }
            ("--arkfix", Some(v)) => {
                arkfix = v.to_string();
                i += 2;
            }
            ("--dry-run", _) => {
                dry_run = true;
                i += 1;
            }
            (a, _) => {
                forward.push(a);
                i += 1;
            }
        }
    }
    let todo = stage_all_todo(&c.gate_dir(), &[("livemods", livemods), ("arkfix", arkfix)])?;
    if dry_run || todo.is_empty() {
        for (kind, _, hash) in &todo {
            println!("[stage] would stage {kind} {}", short_hash(hash));
        }
        println!("[stage] {}", if todo.is_empty() { "nothing to stage: every staged library already passed" } else { "--dry-run: nothing changed" });
        return Ok(());
    }
    for (kind, path, _) in &todo {
        let mut a: Vec<&str> = vec![kind.as_str(), path.as_str()];
        a.extend(forward.iter().copied());
        cmd_stage(c, &a)?;
    }
    println!("[stage] all: {} librar{} passed in {} ms", todo.len(), if todo.len() == 1 { "y" } else { "ies" }, t0.elapsed().as_millis());
    Ok(())
}

pub fn cmd_stage(c: &Config, args: &[&str]) -> Result<(), String> {
    if let ["all", rest @ ..] = args {
        return cmd_stage_all(c, rest);
    }
    if args.len() < 2 {
        return Err(
            "usage:\n  ark stage all [--livemods <so>] [--arkfix <so>] --map <Map> [--testmap <name>] [--wait-client] [--dry-run]\n  ark stage livemods <path.so> --map <Map> [--testmap <name>] [--wait-client] [--soak <secs>] [--client-dir <win64>] [--by <who>]\n  ark stage arkfix <path.so> --map <Map> [--testmap <name>] [--wait-client] [--soak <secs>] [--client-dir <win64>] [--by <who>]\n  ark stage mod <workshop-id> --map <Map> [--testmap <name>] [--wait-client] [--soak <secs>] [--client-dir <win64>] [--by <who>]\n  ark stage spawns <mode-spec> --map <Map> [--testmap <name>] [--wait-client] [--soak <secs>] [--client-dir <win64>] [--by <who>]"
                .into(),
        );
    }
    let t_stage_start = Instant::now();
    let kind = args[0];
    let artifact = args[1];
    if !matches!(kind, "livemods" | "arkfix" | "mod" | "spawns") {
        return Err(format!("unknown stage kind '{kind}'; expected livemods, arkfix, mod, or spawns"));
    }
    let mut map_arg: Option<String> = None;
    let mut testmap_name: Option<String> = None;
    let mut wait_client = false;
    let mut soak_secs: u64 = 1;
    let mut soak_explicit = false;
    let mut client_dir: Option<PathBuf> = None;
    let mut by = default_actor();

    let mut i = 2;
    while i < args.len() {
        match args[i] {
            "--map" if i + 1 < args.len() => {
                map_arg = Some(args[i + 1].to_string());
                i += 2;
            }
            "--testmap" if i + 1 < args.len() => {
                testmap_name = Some(args[i + 1].to_string());
                i += 2;
            }
            "--wait-client" => {
                wait_client = true;
                i += 1;
            }
            "--soak" if i + 1 < args.len() => {
                soak_secs = args[i + 1].parse().map_err(|_| "invalid --soak seconds")?;
                soak_explicit = true;
                i += 2;
            }
            "--client-dir" if i + 1 < args.len() => {
                client_dir = Some(PathBuf::from(args[i + 1]));
                i += 2;
            }
            "--by" if i + 1 < args.len() => {
                by = args[i + 1].to_string();
                i += 2;
            }
            other => return Err(format!("unknown option '{other}' for 'ark stage'")),
        }
    }

    let map = c.resolve_map(map_arg.as_deref().ok_or("missing --map <Map>")?)?.map;
    let tm_name = testmap_name.unwrap_or_else(|| {
        let canonical = stage_testmap_name(&map);
        let legacy = format!("stage-{}", map.to_ascii_lowercase());
        if testmap::find(&c.ark_dir, &canonical).is_some() || testmap::find(&c.ark_dir, &legacy).is_none() {
            canonical
        } else {
            legacy
        }
    });

    let tm = testmap::find(&c.ark_dir, &tm_name).ok_or_else(|| {
        format!(
            "staging testmap '{tm_name}' is not running. Start a staging copy of {map}'s save first:\n  ark testmap up {tm_name} --from-save {map} --wait"
        )
    })?;
    let unit_st = testmap::user_unit_state(&tm.unit);
    if !testmap::is_unit_running_state(&unit_st) {
        return Err(format!(
            "staging testmap '{tm_name}' is {unit_st}. Start it first: ark testmap up {tm_name} --from-save {map} --wait"
        ));
    }
    if tm.source_save_map.as_deref() != Some(map.as_str()) {
        return Err(format!(
            "REFUSED: staging testmap '{tm_name}' was NOT initialized from {map}'s save (source_save_map={:?}). Recreate with:\n  ark testmap down {tm_name} --purge && ark testmap up {tm_name} --from-save {map} --wait",
            tm.source_save_map
        ));
    }

    let target = wait::target_from_testmap(c, &tm);
    let resolved_client_dir = client_dir.clone().or_else(|| discover_warm_client_dir(&c.ark_dir, &tm.name));
    let check_tm_players = || -> Result<Vec<(String, String)>, String> {
        let r = arkrcon::command_at("127.0.0.1", tm.rcon_port, &tm.admin_password, "ListPlayers", Duration::from_secs(5))?;
        let rcon_players = arkrcon::parse_players(&r);
        if !rcon_players.is_empty() {
            return Ok(rcon_players);
        }
        // Emulated-Steam `--offpc-client` stays in PlayerArray even when ListPlayers omits it
        // after a failed Steam ticket; accept only when both server `live-mods.json` and client status agree.
        let cdir = client_dir.clone().or_else(|| discover_warm_client_dir(&c.ark_dir, &tm.name));
        if let Some(ref dir) = cdir {
            if warm_client_status_ok(dir) {
                if let Some(lm) = read_json_file(&tm.state_dir.join(LIVE_MODS_JSON)) {
                    let server_players: Vec<(String, String)> = lm["players"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|p| {
                            let name = p["name"].as_str()?.trim();
                            (!name.is_empty()).then(|| (name.to_string(), "warm-client".to_string()))
                        })
                        .collect();
                    if !server_players.is_empty() {
                        return Ok(server_players);
                    }
                }
            }
        }
        Ok(Vec::new())
    };

    let mut players = check_tm_players().map_err(|e| format!("staging testmap '{tm_name}' RCON unavailable: {e}"))?;
    if players.is_empty() && wait_client {
        println!("[stage] waiting for a real client to connect to staging testmap '{tm_name}' (game port {}, query {})...", tm.game_port, tm.query_port);
        wait::wait_players(&target, 1, false)?;
        players = check_tm_players()?;
    }
    if players.is_empty() {
        return Err(format!(
            "REFUSED: staging gate requires a client connected to testmap '{tm_name}' (0 players connected on port {}). Connect a client (or pass --wait-client / run `bun tools/vps.ts stage ...`).",
            tm.game_port
        ));
    }
    println!(
        "[stage] staging testmap '{}' verified: copy of {} save, {} client(s) connected ({})",
        tm.name,
        map,
        players.len(),
        players.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", ")
    );

    let mods_dir = c.server_dir().join("ShooterGame/Content/Mods");
    let (hash, mod_id_opt, what_desc) = match kind {
        "livemods" => {
            let p = Path::new(artifact);
            (hash_file(p)?, None, format!("stage livemods {}", p.display()))
        }
        "arkfix" => {
            let p = Path::new(artifact);
            (hash_file(p)?, None, format!("stage arkfix {}", p.display()))
        }
        "mod" => {
            if !config::valid_mod_id(artifact) {
                return Err(format!("invalid mod id '{artifact}'"));
            }
            (hash_mod(&mods_dir, artifact)?, Some(artifact.to_string()), format!("stage mod {artifact}"))
        }
        "spawns" => {
            let norm = normalize_spawns_mode(artifact);
            (hash_spawns_mode(&norm), None, format!("stage spawns '{norm}'"))
        }
        _ => unreachable!(),
    };

    let gdir = c.gate_dir();
    if let Some(blk) = check_blocked(&gdir, &hash) {
        return Err(format!(
            "REFUSED: {kind} artifact {} is already BLOCKED ({}). Fix the artifact so its content hash changes before re-staging.",
            short_hash(&hash),
            blk.reason
        ));
    }

    let log_offset = std::fs::metadata(&target.log_path).map(|m| m.len()).unwrap_or(0);
    let pid_before = testmap_pid_sync(&tm.unit);
    let arkfix_receipt_before = read_json_file(&tm.state_dir.join(ARKFIX_LOADED_JSON));
    let supports_hotswap = target_supports_hotswap(&tm.state_dir, pid_before);
    let mut arkfix_restarted = false;
    let mut load_ms: u64 = 0;
    let soak_ms: u64;

    let pending_ping_id = std::cell::RefCell::new(None::<String>);
    let soak_and_watch = |secs: u64, what: &str| -> Result<u64, String> {
        if pending_ping_id.borrow().is_none() {
            if let Some(ref cdir) = resolved_client_dir {
                if let Ok(id) = send_warm_client_ping(cdir) {
                    *pending_ping_id.borrow_mut() = Some(id);
                }
            }
        }
        let t0 = Instant::now();
        let deadline = t0 + Duration::from_secs(secs);
        let log_watch = target.log_path.parent().and_then(DirWatch::open);
        while Instant::now() < deadline {
            if !testmap::is_unit_running_state(&testmap::user_unit_state(&tm.unit)) {
                let why = read_tail_crash_reason(&target.log_path);
                let _ = block_artifact(&gdir, kind, &hash, &map, &format!("crashed staging {what}: {why}"), 0);
                return Err(format!("STAGING CRASH: testmap '{tm_name}' died after {what} (hash {} BLOCKED): {why}", short_hash(&hash)));
            }
            let delta = read_log_from(&target.log_path, log_offset);
            let fatals = find_fatal_log_lines(&delta);
            if !fatals.is_empty() {
                let why = fatals.into_iter().take(3).collect::<Vec<_>>().join(" | ");
                let _ = block_artifact(&gdir, kind, &hash, &map, &format!("staging fatal error {what}: {why}"), 0);
                return Err(format!("STAGING FAILED: fatal log error after {what} (hash {} BLOCKED): {why}", short_hash(&hash)));
            }
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                break;
            }
            if let Some(ref w) = log_watch {
                let _ = w.poll_names(rem.min(Duration::from_millis(250)));
            } else {
                std::thread::sleep(rem.min(Duration::from_millis(50)));
            }
        }
        Ok(t0.elapsed().as_millis() as u64)
    };

    let apply_res: Result<String, String> = match kind {
        "livemods" => {
            let t_load0 = Instant::now();
            let lm_receipt_path = tm.state_dir.join(LIVEMODS_LOADED_JSON);
            let prev_receipt = read_json_file(&lm_receipt_path);
            atomic_copy(Path::new(artifact), &tm.livemods_so)?;
            let mut loaded_ticks: Option<u64> = None;
            if supports_hotswap {
                match wait_hotswap_receipt(&tm.state_dir, LIVEMODS_LOADED_JSON, &hash, pid_before, prev_receipt.as_ref(), Duration::from_secs(10)) {
                    Ok(_) => {
                        loaded_ticks = read_json_file(&lm_receipt_path).and_then(|v| v["ticks"].as_u64());
                    }
                    Err(e) => {
                        if !testmap::is_unit_running_state(&testmap::user_unit_state(&tm.unit)) {
                            let why = read_tail_crash_reason(&target.log_path);
                            let _ = block_artifact(&gdir, kind, &hash, &map, &format!("crashed staging livemods: {why}"), 0);
                            return Err(format!("STAGING CRASH: testmap '{tm_name}' died loading livemods {} (blocked): {why}", short_hash(&hash)));
                        }
                        return Err(format!("STAGING FAILED: {e}"));
                    }
                }
            }
            load_ms = t_load0.elapsed().as_millis() as u64;
            let wait_s = if supports_hotswap { soak_secs.max(1) } else if soak_explicit { soak_secs } else { 6 };
            println!("[stage] livemods {} active in {} ms; verifying {}s of live ticks...", short_hash(&hash), load_ms, wait_s);
            soak_ms = soak_and_watch(wait_s, "livemods load")?;
            let tick_note = if let Some(t0) = loaded_ticks {
                let ping = ping_arkfix(&tm.state_dir, Duration::from_secs(3))
                    .ok_or_else(|| "STAGING FAILED: server game thread stopped answering ping after livemods load".to_string())?;
                if ping["livemods_sha256"].as_str() != Some(hash.as_str()) {
                    return Err("STAGING FAILED: active livemods hash mismatch after soak".into());
                }
                let t1 = ping["ticks"].as_u64().unwrap_or(0);
                if t1 <= t0 {
                    return Err(format!("STAGING FAILED: server tick counter did not advance after livemods load ({t0} -> {t1})"));
                }
                format!(", {} ticks verified", t1 - t0)
            } else {
                String::new()
            };
            Ok(format!("livemods {} loaded ({load_ms}ms) & soaked {wait_s}s{tick_note} on {} with client connected", short_hash(&hash), tm.name))
        }
        "mod" => {
            let t_load0 = Instant::now();
            let live_mods_path = tm.state_dir.join(LIVE_MODS_TXT);
            let mut list: Vec<String> = std::fs::read_to_string(&live_mods_path)
                .unwrap_or_default()
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect();
            let already_listed = list.iter().any(|x| x == artifact);
            if !already_listed {
                list.push(artifact.to_string());
            }
            atomic_write(&live_mods_path, &format!("{}\n", list.join("\n")))?;
            let reload_id = if already_listed {
                let rid = format!("r-{}-{}", std::process::id(), now_unix());
                let _ = atomic_write(&tm.state_dir.join(LIVE_MOD_RELOAD_REQ), &format!("{rid}\n"));
                Some(rid)
            } else {
                None
            };
            println!("[stage] live-{} mod {artifact} (hash {}) on staging testmap '{}'...", if already_listed { "reloading" } else { "mounting" }, short_hash(&hash), tm.name);
            let watch_files = if reload_id.is_some() { [LIVE_MOD_RELOAD_RES] } else { [LIVE_MODS_JSON] };
            let mount_res = wait_until_in_dir(&tm.state_dir, &watch_files, Duration::from_secs(60), || {
                if !testmap::is_unit_running_state(&testmap::user_unit_state(&tm.unit)) {
                    let why = read_tail_crash_reason(&target.log_path);
                    let _ = block_artifact(&gdir, kind, &hash, &map, &format!("crashed staging mounting mod {artifact}: {why}"), 0);
                    return Some(Err(format!("STAGING CRASH: testmap '{tm_name}' crashed while live-mounting mod {artifact} (hash {} BLOCKED): {why}", short_hash(&hash))));
                }
                let delta = read_log_from(&target.log_path, log_offset);
                let fatals = find_fatal_log_lines(&delta);
                if !fatals.is_empty() {
                    let why = fatals.into_iter().take(3).collect::<Vec<_>>().join(" | ");
                    let _ = block_artifact(&gdir, kind, &hash, &map, &format!("staging fatal error mounting mod {artifact}: {why}"), 0);
                    return Some(Err(format!("STAGING FAILED: fatal log error mounting mod {artifact} (hash {} BLOCKED): {why}", short_hash(&hash))));
                }
                if let Some(ref rid) = reload_id {
                    if let Some(rv) = read_json_file(&tm.state_dir.join(LIVE_MOD_RELOAD_RES)) {
                        if rv["id"].as_str() == Some(rid.as_str()) {
                            return if rv["ok"].as_bool() == Some(true) {
                                Some(Ok(()))
                            } else {
                                let why = rv["error"].as_str().unwrap_or("live mod reload failed");
                                Some(Err(format!("STAGING FAILED: mod {artifact} reload failed ({why})")))
                            };
                        }
                    }
                } else if let Some(v) = read_json_file(&tm.state_dir.join(LIVE_MODS_JSON)) {
                    let phase = v["phase"].as_str().unwrap_or("");
                    let has_mod = v["mods"].as_array().is_some_and(|a| a.iter().any(|x| x.as_str() == Some(artifact)));
                    if has_mod && phase == "done" {
                        return Some(Ok(()));
                    }
                    if matches!(phase, "failed" | "blocked" | "gate_refused") {
                        let why = v["why"].as_str().unwrap_or("live mount failed");
                        return Some(Err(format!("STAGING FAILED: mod {artifact} live-mount phase={phase} ({why})")));
                    }
                }
                None
            });
            match mount_res {
                Some(Ok(())) => {}
                Some(Err(e)) => return Err(e),
                None => return Err(format!("STAGING FAILED: timed out waiting for mod {artifact} to mount on '{tm_name}'")),
            }
            load_ms = t_load0.elapsed().as_millis() as u64;
            let pre_ticks = if supports_hotswap {
                ping_arkfix(&tm.state_dir, Duration::from_secs(2)).and_then(|v| v["ticks"].as_u64())
            } else {
                None
            };
            soak_ms = soak_and_watch(soak_secs.clamp(1, 10), &format!("mod {artifact}"))?;
            let tick_note = if let Some(t0) = pre_ticks {
                let ping = ping_arkfix(&tm.state_dir, Duration::from_secs(3))
                    .ok_or_else(|| "STAGING FAILED: server stopped answering ping after mod mount".to_string())?;
                let t1 = ping["ticks"].as_u64().unwrap_or(0);
                if t1 <= t0 {
                    return Err(format!("STAGING FAILED: server tick counter did not advance after mod mount ({t0} -> {t1})"));
                }
                format!(", {} ticks verified", t1 - t0)
            } else {
                String::new()
            };
            Ok(format!("mod {artifact} ({}) live-mounted ({load_ms}ms{tick_note}) cleanly on {} with client connected", short_hash(&hash), tm.name))
        }
        "spawns" => {
            let norm = normalize_spawns_mode(artifact);
            atomic_write(&tm.state_dir.join(FAST_SPAWNS_MODE), &format!("{norm}\n"))?;
            let diag_path = tm.state_dir.join(SPAWN_DIAG_JSON);
            let prev_diag = std::fs::read_to_string(&diag_path).ok();
            let _ = std::fs::write(tm.state_dir.join(SPAWN_DIAG_REQ), "1\n");
            let diag_res = wait_until_in_dir(&tm.state_dir, &[SPAWN_DIAG_JSON], Duration::from_secs(soak_secs.max(3)), || {
                if !testmap::is_unit_running_state(&testmap::user_unit_state(&tm.unit)) {
                    let why = read_tail_crash_reason(&target.log_path);
                    let _ = block_artifact(&gdir, kind, &hash, &map, &format!("crashed staging spawns '{norm}': {why}"), 0);
                    return Some(Err(format!("STAGING CRASH: testmap '{tm_name}' died after spawns change (hash {} BLOCKED): {why}", short_hash(&hash))));
                }
                let cur = std::fs::read_to_string(&diag_path).ok()?;
                (prev_diag.as_deref() != Some(cur.as_str())).then_some(Ok(()))
            });
            match diag_res {
                Some(Ok(())) => {}
                Some(Err(e)) => return Err(e),
                None => return Err(format!("STAGING FAILED: testmap '{tm_name}' did not acknowledge spawns change (spawn-diag.json did not update)")),
            }
            soak_ms = soak_and_watch(soak_secs.max(1), "spawns change")?;
            Ok(format!("spawns '{norm}' ({}) verified on {} with client connected", short_hash(&hash), tm.name))
        }
        "arkfix" => {
            if !tm.arkfix_so.starts_with(&tm.dir) {
                return Err(format!(
                    "REFUSED: testmap '{tm_name}' loads the shared {} (made before testmaps had their own copy); staging would change it for every testmap. Recreate it: ark testmap down {tm_name} --purge && ark testmap up {tm_name} --from-save {map} --offpc-client --wait",
                    tm.arkfix_so.display()
                ));
            }
            if supports_hotswap {
                let t_load0 = Instant::now();
                let receipt_path = tm.state_dir.join(ARKFIX_LOADED_JSON);
                atomic_copy(Path::new(artifact), &tm.arkfix_so)?;
                let (new_gen, _) = match wait_hotswap_receipt(&tm.state_dir, ARKFIX_LOADED_JSON, &hash, pid_before, arkfix_receipt_before.as_ref(), Duration::from_secs(10)) {
                    Ok(v) => v,
                    Err(e) => {
                        if !testmap::is_unit_running_state(&testmap::user_unit_state(&tm.unit)) {
                            let why = read_tail_crash_reason(&target.log_path);
                            let _ = block_artifact(&gdir, kind, &hash, &map, &format!("crashed staging arkfix hot-swap: {why}"), 0);
                            return Err(format!("STAGING CRASH: testmap '{tm_name}' crashed hot-swapping arkfix {} (blocked): {why}", short_hash(&hash)));
                        }
                        return Err(format!("STAGING FAILED: {e}"));
                    }
                };
                let rec = read_json_file(&receipt_path).unwrap_or_default();
                let loaded_ticks = rec["ticks"].as_u64().unwrap_or(0);
                let swap_ms = rec["swap_ms"].as_f64().unwrap_or(0.0);
                load_ms = t_load0.elapsed().as_millis() as u64;
                let wait_s = soak_secs.max(1);
                println!(
                    "[stage] hot-swapped arkfix {} -> gen {new_gen} ({swap_ms:.1} ms in-proc, {load_ms} ms wall, zero restart); verifying {wait_s}s of live ticks...",
                    short_hash(&hash)
                );
                soak_ms = soak_and_watch(wait_s, "arkfix hot-swap")?;
                let ping = ping_arkfix(&tm.state_dir, Duration::from_secs(3))
                    .ok_or_else(|| "STAGING FAILED: server game thread stopped answering ping after arkfix hot-swap".to_string())?;
                if ping["arkfix_sha256"].as_str() != Some(hash.as_str()) {
                    return Err("STAGING FAILED: active arkfix hash mismatch after soak".into());
                }
                let t1 = ping["ticks"].as_u64().unwrap_or(0);
                if t1 <= loaded_ticks {
                    return Err(format!("STAGING FAILED: server tick counter did not advance after arkfix hot-swap ({loaded_ticks} -> {t1})"));
                }
                Ok(format!(
                    "arkfix {} hot-swapped to gen {new_gen} ({swap_ms:.1}ms, 0 restart, {} ticks verified) on {} with client connected",
                    short_hash(&hash),
                    t1 - loaded_ticks,
                    tm.name
                ))
            } else {
                arkfix_restarted = true;
                atomic_copy(Path::new(artifact), &tm.arkfix_so)?;
                let _ = Command::new("systemctl").args(["--user", "restart", &tm.unit]).stdin(Stdio::null()).status();
                wait::wait_ready(&target)?;
                if wait_client {
                    wait::wait_players(&target, 1, false)?;
                }
                soak_ms = soak_and_watch(soak_secs.max(3), "arkfix restart")?;
                Ok(format!("arkfix {} booted & soaked {}s on {} with client connected", short_hash(&hash), soak_secs, tm.name))
            }
        }
        _ => unreachable!(),
    };

    let detail = match apply_res {
        Ok(d) => d,
        Err(e) => {
            record_live_change(c, &by, &map, "stage_fail", &what_desc, &hash, "failed", &e);
            return Err(e);
        }
    };

    let delta = read_log_from(&target.log_path, log_offset);
    let fatals = find_fatal_log_lines(&delta);
    if !fatals.is_empty() {
        let why = fatals.into_iter().take(3).collect::<Vec<_>>().join(" | ");
        let _ = block_artifact(&gdir, kind, &hash, &map, &format!("staging log errors: {why}"), 0);
        record_live_change(c, &by, &map, "stage_fail", &what_desc, &hash, "blocked", &why);
        return Err(format!("STAGING FAILED (hash {} BLOCKED): fatal/linker errors in staging log: {why}", short_hash(&hash)));
    }
    if !arkfix_restarted {
        let pid_after = testmap_pid_sync(&tm.unit);
        if pid_before.is_some() && pid_after != pid_before {
            let why = format!("staging PID changed ({pid_before:?} -> {pid_after:?})");
            let _ = block_artifact(&gdir, kind, &hash, &map, &why, 0);
            record_live_change(c, &by, &map, "stage_fail", &what_desc, &hash, "blocked", &why);
            return Err(format!("STAGING FAILED (hash {} BLOCKED): {why}", short_hash(&hash)));
        }
    }
    let players_after = check_tm_players().map_err(|e| format!("staging RCON died after applying change: {e}"))?;
    if players_after.is_empty() {
        let why = "connected client dropped during staging test";
        record_live_change(c, &by, &map, "stage_fail", &what_desc, &hash, "failed", why);
        return Err(format!("STAGING FAILED: {why}"));
    }

    let mut client_ping_ms: u64 = 0;
    let resolved_client_dir = resolved_client_dir.or_else(|| discover_warm_client_dir(&c.ark_dir, &tm.name));
    if let Some(ref cdir) = resolved_client_dir {
        let tp = Instant::now();
        let pid_opt = pending_ping_id.borrow_mut().take();
        let ping_id = match pid_opt {
            Some(id) => id,
            None => send_warm_client_ping(cdir)?,
        };
        let res = wait_warm_client_ping(cdir, &ping_id, Duration::from_secs(5))?;
        client_ping_ms = tp.elapsed().as_millis() as u64;
        if res["ok"].as_bool() != Some(true) || res["connected"].as_bool() != Some(true) || res["in_body"].as_bool() != Some(true) {
            let why = format!(
                "warm client unhealthy after change (connected={}, in_body={}, map={})",
                res["connected"], res["in_body"], res["map"]
            );
            record_live_change(c, &by, &map, "stage_fail", &what_desc, &hash, "failed", &why);
            return Err(format!("STAGING FAILED: {why}"));
        }
        println!(
            "[stage] warm client confirmed in_body=true on {} (tick {}, ping {client_ping_ms} ms)",
            res["map"].as_str().unwrap_or(&map),
            res["ticks"].as_u64().unwrap_or(0)
        );
    }

    let pass = PassRecord {
        kind: kind.to_string(),
        map: map.clone(),
        hash: hash.clone(),
        mod_id: mod_id_opt,
        client_connected: true,
        save_copied: true,
        testmap: tm.name.clone(),
        passed_at: now_unix(),
        by: by.clone(),
        detail: detail.clone(),
    };
    let path = record_pass(&gdir, &pass)?;
    record_live_change(c, &by, &map, "stage_pass", &what_desc, &hash, "passed", &detail);
    let total_ms = t_stage_start.elapsed().as_millis() as u64;
    println!("[stage] timing: load={load_ms}ms soak={soak_ms}ms client_ping={client_ping_ms}ms total={total_ms}ms");
    println!("[stage] PASS recorded: {} ({})", path.display(), short_hash(&hash));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_all_skips_builds_that_already_passed() {
        let g = std::env::temp_dir().join(format!("ark-stage-all-{}-{}", std::process::id(), now_unix()));
        let _ = std::fs::remove_dir_all(&g);
        std::fs::create_dir_all(&g).unwrap();
        let lm = g.join("liblivemods.so");
        let af = g.join("libarkfix.so");
        std::fs::write(&lm, b"livemods-build").unwrap();
        std::fs::write(&af, b"arkfix-build").unwrap();
        let lm_hash = hash_file(&lm).unwrap();
        let libs = [("livemods", lm.display().to_string()), ("arkfix", af.display().to_string())];
        assert_eq!(stage_all_todo(&g, &libs).unwrap().len(), 2);
        record_pass(
            &g,
            &PassRecord {
                kind: "livemods".into(),
                map: "Gen2".into(),
                hash: lm_hash,
                mod_id: None,
                client_connected: true,
                save_copied: true,
                testmap: "stage-gen2".into(),
                passed_at: 1,
                by: "test".into(),
                detail: "ok".into(),
            },
        )
        .unwrap();
        let todo = stage_all_todo(&g, &libs).unwrap();
        assert_eq!(todo.iter().map(|t| t.0.as_str()).collect::<Vec<_>>(), vec!["arkfix"]);
        block_artifact(&g, "arkfix", &todo[0].2, "Gen2", "crashed", 3).unwrap();
        assert!(stage_all_todo(&g, &libs).unwrap_err().contains("BLOCKED"));
        let _ = std::fs::remove_dir_all(&g);
    }
}
