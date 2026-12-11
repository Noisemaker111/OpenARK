//! `ark rollback`: restores known-good web panel or map artifacts, cancels handovers, and activates rollback cleanly.
use super::plan::{RollbackAction, hotswap_receipt_needs_reload, plan_arkfix_rollback};
use super::store::{
    KnownGoodManifest, atomic_copy, block_pending_change, clear_pending_change, default_actor,
    map_pid_sync, ping_arkfix, read_pending_change, record_live_change, restore_known_good,
    save_world_and_wait_sync, target_supports_hotswap, unit_active_sync, wait_hotswap_receipt,
    SaveOutcome,
};
use crate::config::Config;
use crate::util::{now_unix, read_json_file, stamp};
use ark_contracts::kv::atomic_write;
use ark_contracts::paths::ARKFIX_LOADED_JSON;
use ark_contracts::sha256::{bytes_have_hotswap_symbols, sha256_file as hash_file, short_hash};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub fn arkfix_so_supports_hotswap(path: &Path) -> bool {
    std::fs::read(path).is_ok_and(|b| bytes_have_hotswap_symbols(&b))
}

pub struct RolledBack {
    pub manifest: KnownGoodManifest,
    /// True when the running server runs a different `libarkfix.so` than the restored one.
    pub needs_restart: bool,
}

/// The file side of a rollback: cancels any handover in progress, blocks the pending change,
/// restores known-good, and writes `last-rollback.json` (which halts any running promote).
pub fn rollback_files(
    gate_dir: &Path,
    map_dir: &Path,
    map: &str,
    why: &str,
    running_maps: Option<&str>,
) -> Result<RolledBack, String> {
    let hdir = map_dir.join("handover");
    if hdir.join("standby.pid").exists() || hdir.join("request").exists() {
        let _ = std::fs::remove_file(hdir.join("request"));
        atomic_write(&hdir.join("abort"), "abort\n")?;
    }
    let arkfix = map_dir.join("libarkfix.so");
    let disk_before = hash_file(&arkfix).unwrap_or_default();
    let running_replaced = running_maps
        .is_some_and(|m| m.lines().any(|l| l.contains(&*arkfix.to_string_lossy()) && l.ends_with("(deleted)")));
    let pending = read_pending_change(map_dir);
    let blocked = pending
        .as_ref()
        .map(|pc| block_pending_change(gate_dir, pc, map, why, now_unix().saturating_sub(pc.ts)))
        .unwrap_or_default();
    let manifest = restore_known_good(gate_dir, map_dir, map)?;
    clear_pending_change(map_dir);
    let _ = std::fs::remove_file(map_dir.join("crash-breaker.json"));
    let note = json!({
        "ts": stamp(),
        "ts_unix": now_unix(),
        "map": map,
        "kind": pending.as_ref().map(|p| p.kind.as_str()).unwrap_or("rollback"),
        "what": pending.as_ref().map(|p| p.what.as_str()).unwrap_or(why),
        "reason": why,
        "blocked_hash": pending.as_ref().map(|p| p.hash.clone()).unwrap_or_default(),
        "blocked_hashes": blocked,
        "restored_livemods_hash": manifest.livemods_hash,
        "restored_arkfix_hash": manifest.arkfix_hash,
        "restored_mods": manifest.mods,
    });
    atomic_write(&map_dir.join("last-rollback.json"), &format!("{note:#}\n"))?;
    let needs_restart = running_replaced || (!manifest.arkfix_hash.is_empty() && disk_before != manifest.arkfix_hash);
    Ok(RolledBack { manifest, needs_restart })
}

/// A rollback on a map since the promote began, which stops the rollout.
pub(crate) fn rolled_back_since(map_dir: &Path, since: u64) -> Option<String> {
    let v = read_json_file(&map_dir.join("last-rollback.json"))?;
    (v["ts_unix"].as_u64()? >= since).then(|| v["reason"].as_str().unwrap_or("rolled back").to_string())
}

/// Tries to hot-swap a restored `libarkfix.so` back in place when both host and restored `.so`
/// support hot-swap. Returns `true` if no restart is needed (already active or hot-swapped live).
pub(crate) fn try_hotswap_restored_arkfix(
    map_dir: &Path,
    arkfix_dst: &Path,
    restored_hash: &str,
    active_now: bool,
    needs_reload: bool,
    host_hotswap: bool,
    pid_now: Option<u32>,
    prev_receipt: Option<&Value>,
    label: &str,
) -> (bool, bool) {
    let restored_hotswap = !restored_hash.is_empty() && arkfix_so_supports_hotswap(arkfix_dst);
    match plan_arkfix_rollback(active_now, needs_reload, host_hotswap, restored_hotswap) {
        RollbackAction::NoRestartNeeded => (true, restored_hotswap),
        RollbackAction::TryHotSwapThenRestart => {
            if let Ok((new_gen, ms)) = wait_hotswap_receipt(
                map_dir,
                ARKFIX_LOADED_JSON,
                restored_hash,
                pid_now,
                prev_receipt,
                Duration::from_secs(5),
            ) {
                let confirmed = ping_arkfix(map_dir, Duration::from_secs(3))
                    .is_some_and(|p| p["arkfix_sha256"].as_str() == Some(restored_hash));
                if confirmed {
                    println!("{label}: hot-swapped back to known-good arkfix (gen {new_gen}) in {ms} ms (no restart)");
                    return (true, restored_hotswap);
                }
            }
            (false, restored_hotswap)
        }
        RollbackAction::Restart => {
            if active_now && needs_reload && host_hotswap && !restored_hotswap {
                println!(
                    "{label}: restored libarkfix.so ({}) is a pre-hotswap build; restarting cleanly so it loads",
                    short_hash(restored_hash)
                );
            }
            (false, restored_hotswap)
        }
    }
}

pub fn cmd_rollback(c: &Config, args: &[&str]) -> Result<(), String> {
    let by = default_actor();
    match args {
        ["web"] => rollback_web(c, &by),
        [map_arg] => rollback_map(c, map_arg, &by),
        _ => Err("usage:\n  ark rollback web      roll back the website binary to the previous release\n  ark rollback <map>    restore a map to its last known-good library/mod set".into()),
    }
}

fn http_get_ok(listen: &str, path: &str, timeout: Duration) -> bool {
    let Ok(mut addrs) = listen.to_socket_addrs() else { return false };
    let Some(addr) = addrs.next() else { return false };
    let Ok(mut s) = TcpStream::connect_timeout(&addr, timeout) else { return false };
    let _ = s.set_read_timeout(Some(timeout));
    let _ = s.set_write_timeout(Some(timeout));
    let req = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    if s.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut head = [0u8; 64];
    let Ok(n) = s.read(&mut head) else { return false };
    let line = std::str::from_utf8(&head[..n]).unwrap_or("").lines().next().unwrap_or("");
    line.split_whitespace().nth(1).is_some_and(|code| code.starts_with('2'))
}

fn wait_http_ready(listen: &str, path: &str, timeout: Duration) -> bool {
    let url = format!("http://{listen}{path}");
    let stall = timeout.as_secs().max(1).to_string();
    match Command::new("watch-run")
        .args(["wait", "--http", &url, "--stall", &stall, "--quiet"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        Ok(st) => return st.success(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return false,
    }
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if http_get_ok(listen, path, Duration::from_secs(2)) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

pub fn rollback_web(c: &Config, by: &str) -> Result<(), String> {
    let rel_dir = c.releases_dir();
    let prev = rel_dir.join("ark.prev");
    if !prev.exists() {
        return Err(format!("no previous website build found at {}", prev.display()));
    }
    let bin = c.ark_dir.join("bin/ark");
    let prev_hash = hash_file(&prev).unwrap_or_default();
    let failed_backup = rel_dir.join("ark.rolled-back");
    if bin.exists() {
        let _ = atomic_copy(&bin, &failed_backup);
    }
    atomic_copy(&prev, &bin)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755));
    }
    let st = Command::new("systemctl").args(["restart", "ark-panel"]).stdin(Stdio::null()).status().map_err(|e| e.to_string())?;
    if !st.success() {
        return Err("systemctl restart ark-panel failed after rollback".into());
    }
    if !wait_http_ready(&c.listen, "/api/auth/info", Duration::from_secs(8)) {
        return Err("ark-panel did not answer /api/auth/info after rollback".into());
    }
    if rel_dir.join("prev.json").exists() {
        let _ = atomic_copy(&rel_dir.join("prev.json"), &rel_dir.join("current.json"));
    }
    record_live_change(c, by, "web", "web_rollback", "rollback website to previous build", &prev_hash, "rolled_back", "ark-panel healthy");
    println!("website rolled back to {} ({}) and ark-panel is healthy", prev.display(), short_hash(&prev_hash));
    Ok(())
}

pub fn rollback_map(c: &Config, map_arg: &str, by: &str) -> Result<(), String> {
    let map = c.resolve_map(map_arg)?.map;
    let map_dir = c.map_dir(&map);
    let gdir = c.gate_dir();

    // A map that needs a rollback is often crashing or mid-boot; a failed save must not block rollback.
    if unit_active_sync(&c.unit(&map)) {
        match save_world_and_wait_sync(c, &map) {
            Ok(SaveOutcome::Saved { players, ms, .. }) => println!("saved {map} ({players} player(s) online) in {ms} ms before rollback"),
            Ok(SaveOutcome::Empty) => {}
            Err(e) => println!("no save before rollback ({e}); rolling back anyway"),
        }
    }
    let pid_before = map_pid_sync(c, &map);
    let active_before = unit_active_sync(&c.unit(&map));
    let host_hotswap = active_before && target_supports_hotswap(&map_dir, pid_before);
    let arkfix_before = read_json_file(&map_dir.join(ARKFIX_LOADED_JSON));
    let running_maps = pid_before.and_then(|p| std::fs::read_to_string(format!("/proc/{p}/maps")).ok());
    let rb = rollback_files(&gdir, &map_dir, &map, "manual rollback", running_maps.as_deref())?;
    let manifest = rb.manifest;

    let arkfix_needs_reload = rb.needs_restart
        || hotswap_receipt_needs_reload(arkfix_before.as_ref(), &manifest.arkfix_hash, pid_before);
    let (hotswapped_back, restored_hotswap) = try_hotswap_restored_arkfix(
        &map_dir,
        &map_dir.join("libarkfix.so"),
        &manifest.arkfix_hash,
        active_before,
        arkfix_needs_reload,
        host_hotswap,
        pid_before,
        arkfix_before.as_ref(),
        &map,
    );

    if !hotswapped_back || !unit_active_sync(&c.unit(&map)) {
        println!("restarting {map} on the restored libraries");
        let st = Command::new("systemctl").args(["restart", &c.unit(&map)]).stdin(Stdio::null()).status().map_err(|e| e.to_string())?;
        if !st.success() {
            return Err(format!("restored {map}'s files, but systemctl restart {} failed", c.unit(&map)));
        }
        if !restored_hotswap {
            let _ = std::fs::remove_file(map_dir.join(ARKFIX_LOADED_JSON));
        }
    }
    record_live_change(
        c,
        by,
        &map,
        "rollback",
        &format!("restore known-good (livemods={}, mods=[{}])", short_hash(&manifest.livemods_hash), manifest.mods.join(",")),
        &manifest.livemods_hash,
        "rolled_back",
        "manual rollback",
    );
    println!(
        "restored {map} to known-good (livemods {}, mods [{}])",
        short_hash(&manifest.livemods_hash),
        manifest.mods.join(",")
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::store::{
        ChangePart, PendingChange, check_blocked, snapshot_known_good, unblock_artifact,
        write_pending_change,
    };
    use ark_contracts::sha256::sha256_bytes as hash_bytes;
    use std::path::PathBuf;

    fn tmp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ark-gate-rb-{tag}-{}-{}", std::process::id(), now_unix()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_crash_after_a_combined_promote_blocks_every_library_it_put_down() {
        let root = tmp_dir("combined");
        let g = root.join("gate");
        let mdir = root.join("maps/Ragnarok");
        std::fs::create_dir_all(&mdir).unwrap();
        std::fs::write(mdir.join("libarkfix.so"), b"arkfix-good").unwrap();
        std::fs::write(mdir.join("liblivemods.so"), b"livemods-good").unwrap();
        snapshot_known_good(&g, &mdir, "Ragnarok", &[], true).unwrap();
        let (af, lm) = (hash_bytes(b"arkfix-new"), hash_bytes(b"livemods-new"));
        let pc = PendingChange {
            ts: now_unix(),
            kind: "arkfix".into(),
            what: "promote livemods + promote arkfix".into(),
            hash: af.clone(),
            mod_id: None,
            by: "test".into(),
            prev_good_dir: String::new(),
            hot_swapped: false,
            also: vec![ChangePart { kind: "livemods".into(), hash: lm.clone(), mod_id: None }],
        };
        write_pending_change(&mdir, &pc).unwrap();
        let back = read_pending_change(&mdir).unwrap();
        assert_eq!(back.parts().iter().map(|p| p.hash.as_str()).collect::<Vec<_>>(), [af.as_str(), lm.as_str()]);

        let blocked = block_pending_change(&g, &back, "Ragnarok", "SIGSEGV", 5);
        assert_eq!(blocked, [af.clone(), lm.clone()]);
        assert_eq!(check_blocked(&g, &lm).unwrap().kind, "livemods");
        assert!(check_blocked(&g, &af).is_some());

        unblock_artifact(&g, &af).unwrap();
        unblock_artifact(&g, &lm).unwrap();
        rollback_files(&g, &mdir, "Ragnarok", "manual rollback", None).unwrap();
        assert!(check_blocked(&g, &af).is_some() && check_blocked(&g, &lm).is_some());
        let note: Value = serde_json::from_str(&std::fs::read_to_string(mdir.join("last-rollback.json")).unwrap()).unwrap();
        assert_eq!(note["blocked_hashes"].as_array().unwrap().len(), 2);
        assert!(note["restored_arkfix_hash"].is_string());
        assert!(note["restored_mods"].is_array());

        let old = r#"{"ts":1,"kind":"mod","what":"m","hash":"h","mod_id":"42","by":"x","prev_good_dir":"","hot_swapped":false}"#;
        let pc_old: PendingChange = serde_json::from_str(old).unwrap();
        assert_eq!(pc_old.parts(), [ChangePart { kind: "mod".into(), hash: "h".into(), mod_id: Some("42".into()) }]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rollback_during_a_handover_succeeds_and_stops_the_rollout() {
        let root = tmp_dir("rbhandover");
        let g = root.join("gate");
        let mdir = root.join("maps/Extinction");
        std::fs::create_dir_all(mdir.join("handover")).unwrap();
        std::fs::write(mdir.join("libarkfix.so"), b"arkfix-good").unwrap();
        std::fs::write(mdir.join("liblivemods.so"), b"livemods-good").unwrap();
        snapshot_known_good(&g, &mdir, "Extinction", &[], true).unwrap();
        let started = now_unix();
        assert_eq!(rolled_back_since(&mdir, started), None);

        write_pending_change(
            &mdir,
            &PendingChange {
                ts: started,
                kind: "arkfix".into(),
                what: "promote arkfix".into(),
                hash: hash_bytes(b"arkfix-bad"),
                mod_id: None,
                by: "test".into(),
                prev_good_dir: String::new(),
                hot_swapped: false,
                also: vec![],
            },
        )
        .unwrap();
        std::fs::write(mdir.join("libarkfix.so"), b"arkfix-bad").unwrap();
        std::fs::write(mdir.join("liblivemods.so"), b"livemods-bad").unwrap();
        std::fs::write(mdir.join("handover/standby.pid"), "4242\n").unwrap();
        std::fs::write(mdir.join("handover/ready"), "").unwrap();
        let maps = format!("7f00-7f01 r-xp 0 08:01 1 {} (deleted)\n", mdir.join("libarkfix.so").display());

        let rb = rollback_files(&g, &mdir, "Extinction", "manual rollback", Some(&maps)).unwrap();
        assert!(mdir.join("handover/abort").exists());
        assert_eq!(std::fs::read(mdir.join("libarkfix.so")).unwrap(), b"arkfix-good");
        assert_eq!(std::fs::read(mdir.join("liblivemods.so")).unwrap(), b"livemods-good");
        assert!(read_pending_change(&mdir).is_none());
        assert!(check_blocked(&g, &hash_bytes(b"arkfix-bad")).is_some());
        assert!(rb.needs_restart);
        assert!(rolled_back_since(&mdir, started).is_some());

        let clean = format!("7f00-7f01 r-xp 0 08:01 1 {}\n", mdir.join("libarkfix.so").display());
        let rb2 = rollback_files(&g, &mdir, "Extinction", "manual rollback", Some(&clean)).unwrap();
        assert!(!rb2.needs_restart);
        let _ = std::fs::remove_dir_all(&root);
    }
}
