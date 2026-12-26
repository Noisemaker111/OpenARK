//! In-process production staging gate and crash-blocklist verification shared by arkfix and livemods.
use crate::kv::{atomic_write_logged, kv_get};
use crate::paths::{
    DEFAULT_MODS_REL_DIR, GATE_REFUSAL_JSON, block_file, gate_dir, good_manifest_file, is_prod_map, map_name,
    pass_file, passes_dir,
};
use crate::receipts::GateRefusalReceipt;
use crate::sha256::{hash_mod_u64, hash_spawns_mode, sha256_file, short_hash};
use std::path::Path;

/// Server libraries (`livemods`, `arkfix`) are identical bytes across maps, so a pass on any
/// map's staging copy with a client covers all maps; mods and spawn modes stay per-map.
pub fn pass_is_per_build(kind: &str) -> bool {
    matches!(kind, "livemods" | "arkfix")
}

pub fn write_refusal(map_dir: Option<&Path>, kind: &str, hash: &str, reason: &str) {
    let Some(dir) = map_dir else { return };
    let body = GateRefusalReceipt { kind, hash, reason }.to_json();
    atomic_write_logged("gate", &dir.join(GATE_REFUSAL_JSON), &body);
}

fn pass_is_valid(raw: &str) -> bool {
    kv_get(raw, "client_connected") == Some("true") && kv_get(raw, "save_copied") == Some("true")
}

pub fn has_valid_build_pass(gdir: &Path, kind: &str, map: &str, hash: &str) -> bool {
    let valid_at = |p: &Path| std::fs::read_to_string(p).ok().is_some_and(|raw| pass_is_valid(&raw));
    if valid_at(&pass_file(gdir, kind, map, hash)) {
        return true;
    }
    if !pass_is_per_build(kind) {
        return false;
    }
    let prefix = format!("{kind}-");
    let suffix = format!("-{hash}.pass");
    std::fs::read_dir(passes_dir(gdir)).ok().is_some_and(|rd| {
        rd.flatten().any(|e| {
            let p = e.path();
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(&prefix) && n.ends_with(&suffix))
                && valid_at(&p)
        })
    })
}

fn check_blocked_reason(gdir: &Path, hash: &str, fallback: &str) -> Option<String> {
    let raw = std::fs::read_to_string(block_file(gdir, hash)).ok()?;
    Some(kv_get(&raw, "reason").unwrap_or(fallback).to_string())
}

fn is_known_good(gdir: &Path, map: &str, key: &str, hash: &str) -> bool {
    std::fs::read_to_string(good_manifest_file(gdir, map))
        .ok()
        .is_some_and(|raw| kv_get(&raw, key) == Some(hash))
}

// Public API shared by arkfix/livemods callers; keep the flat signature stable.
#[allow(clippy::too_many_arguments)]
pub fn verify_library_load_in(
    kind: &str,
    good_key: &str,
    lib_name: &str,
    lib_path: &Path,
    map_dir: Option<&Path>,
    gdir: &Path,
    map: &str,
    enforce: bool,
) -> Result<String, String> {
    let hash = sha256_file(lib_path)?;
    if !enforce {
        return Ok(hash);
    }
    let short = short_hash(&hash);
    if let Some(why) = check_blocked_reason(gdir, &hash, "crashed earlier") {
        let msg = format!("{lib_name} ({short}) is BLOCKED: {why}");
        write_refusal(map_dir, kind, &hash, &msg);
        return Err(msg);
    }
    let has_pass = has_valid_build_pass(gdir, kind, map, &hash);
    let good = is_known_good(gdir, map, good_key, &hash);
    if !has_pass && !good {
        let msg = format!(
            "{lib_name} ({short}) has no staging pass on {map} save with client connected; run: ark stage {kind} {} --map {map}",
            lib_path.display()
        );
        write_refusal(map_dir, kind, &hash, &msg);
        return Err(msg);
    }
    Ok(hash)
}

pub fn verify_livemods_load(lib_path: &Path, map_dir: Option<&Path>) -> Result<String, String> {
    let gdir = gate_dir(map_dir);
    let map = map_name(map_dir);
    verify_library_load_in(
        "livemods",
        "livemods_hash",
        "liblivemods.so",
        lib_path,
        map_dir,
        &gdir,
        &map,
        is_prod_map(map_dir),
    )
}

pub fn verify_arkfix_load(lib_path: &Path, map_dir: Option<&Path>) -> Result<String, String> {
    let gdir = gate_dir(map_dir);
    let map = map_name(map_dir);
    verify_library_load_in(
        "arkfix",
        "arkfix_hash",
        "libarkfix.so",
        lib_path,
        map_dir,
        &gdir,
        &map,
        is_prod_map(map_dir),
    )
}

pub fn verify_mod_mount_in(
    map_dir: &Path,
    mods_dir: &Path,
    mod_id: u64,
    gdir: &Path,
    map: &str,
    enforce: bool,
) -> Result<String, String> {
    let hash = hash_mod_u64(mods_dir, mod_id)?;
    if !enforce {
        return Ok(hash);
    }
    let short = short_hash(&hash);
    if let Some(why) = check_blocked_reason(gdir, &hash, "crashed earlier") {
        let msg = format!("mod {mod_id} ({short}) is BLOCKED: {why}");
        write_refusal(Some(map_dir), "mod", &hash, &msg);
        return Err(msg);
    }
    let id_s = mod_id.to_string();
    let ok = std::fs::read_to_string(pass_file(gdir, "mod", map, &hash))
        .ok()
        .is_some_and(|raw| pass_is_valid(&raw) && kv_get(&raw, "mod_id") == Some(id_s.as_str()));
    if !ok {
        let msg = format!(
            "mod {mod_id} ({short}) has no staging pass on {map} save with client connected; run: ark stage mod {mod_id} --map {map}"
        );
        write_refusal(Some(map_dir), "mod", &hash, &msg);
        return Err(msg);
    }
    Ok(hash)
}

pub fn verify_mod_mount(map_dir: &Path, mod_id: u64) -> Result<String, String> {
    let gdir = gate_dir(Some(map_dir));
    let map = map_name(Some(map_dir));
    verify_mod_mount_in(
        map_dir,
        Path::new(DEFAULT_MODS_REL_DIR),
        mod_id,
        &gdir,
        &map,
        is_prod_map(Some(map_dir)),
    )
}

/// Why this mod content may not go into a running map, when it is on the crash blocklist. A
/// loaded mod's new content needs no staging pass: a restart loads the same files unchecked.
pub fn mod_content_blocked(map_dir: &Path, hash: &str) -> Option<String> {
    check_blocked_reason(&gate_dir(Some(map_dir)), hash, "crashed earlier")
}

pub fn verify_spawns_mode_in(
    map_dir: &Path,
    spec: &str,
    gdir: &Path,
    map: &str,
    enforce: bool,
) -> Result<String, String> {
    let hash = hash_spawns_mode(spec);
    if !enforce {
        return Ok(hash);
    }
    let short = short_hash(&hash);
    if let Some(why) = check_blocked_reason(gdir, &hash, "blocked") {
        let msg = format!("spawns mode ({short}) is BLOCKED: {why}");
        write_refusal(Some(map_dir), "spawns", &hash, &msg);
        return Err(msg);
    }
    let has_pass = has_valid_build_pass(gdir, "spawns", map, &hash);
    let good = is_known_good(gdir, map, "spawns_hash", &hash);
    if !has_pass && !good {
        let msg = format!(
            "fast-spawns.mode ({short}) has no staging pass on {map} save with client connected; run: ark stage spawns ... --map {map}"
        );
        write_refusal(Some(map_dir), "spawns", &hash, &msg);
        return Err(msg);
    }
    Ok(hash)
}

pub fn verify_spawns_mode(map_dir: &Path, spec: &str) -> Result<String, String> {
    let gdir = gate_dir(Some(map_dir));
    let map = map_name(Some(map_dir));
    verify_spawns_mode_in(map_dir, spec, &gdir, &map, is_prod_map(Some(map_dir)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kv::json_get_str;
    use std::path::PathBuf;

    fn temp_root(tag: &str) -> PathBuf {
        let ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("ark-contracts-{tag}-{}-{ns}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn blocklist_overrides_pass_and_writes_refusal_receipt() {
        let root = temp_root("block");
        let gdir = root.join("gate");
        let mdir = root.join("maps/TheIsland");
        std::fs::create_dir_all(passes_dir(&gdir)).unwrap();
        std::fs::create_dir_all(blocked_dir_for(&gdir)).unwrap();
        std::fs::create_dir_all(&mdir).unwrap();

        let lib = root.join("libarkfix.so");
        std::fs::write(&lib, b"test-arkfix-image").unwrap();
        let hash = sha256_file(&lib).unwrap();

        std::fs::write(
            pass_file(&gdir, "arkfix", "TheIsland", &hash),
            "client_connected=true\nsave_copied=true\n",
        )
        .unwrap();
        assert_eq!(
            verify_library_load_in(
                "arkfix",
                "arkfix_hash",
                "libarkfix.so",
                &lib,
                Some(&mdir),
                &gdir,
                "TheIsland",
                true
            ),
            Ok(hash.clone())
        );

        // Cross-map pass for a library build covers another map too.
        assert_eq!(
            verify_library_load_in(
                "arkfix",
                "arkfix_hash",
                "libarkfix.so",
                &lib,
                Some(&mdir),
                &gdir,
                "Ragnarok",
                true
            ),
            Ok(hash.clone())
        );

        // Blocklist takes precedence over an existing staging pass and writes gate-refusal.json.
        std::fs::write(block_file(&gdir, &hash), "reason=segfault on save\n").unwrap();
        let err = verify_library_load_in(
            "arkfix",
            "arkfix_hash",
            "libarkfix.so",
            &lib,
            Some(&mdir),
            &gdir,
            "TheIsland",
            true,
        )
        .unwrap_err();
        assert!(err.contains("BLOCKED") && err.contains("segfault on save"), "{err}");
        let refusal = std::fs::read_to_string(mdir.join(GATE_REFUSAL_JSON)).unwrap();
        assert_eq!(json_get_str(&refusal, "kind").as_deref(), Some("arkfix"));
        assert_eq!(json_get_str(&refusal, "hash").as_deref(), Some(hash.as_str()));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn spawns_pass_is_per_map_and_known_good_allows_rollback() {
        let root = temp_root("spawns");
        let gdir = root.join("gate");
        let mdir = root.join("maps/Ragnarok");
        std::fs::create_dir_all(passes_dir(&gdir)).unwrap();
        std::fs::create_dir_all(&mdir).unwrap();

        let spec = "on player_dist=8000";
        let hash = hash_spawns_mode(spec);
        std::fs::write(
            pass_file(&gdir, "spawns", "TheIsland", &hash),
            "client_connected=true\nsave_copied=true\n",
        )
        .unwrap();
        // A spawns pass on TheIsland must NOT authorize Ragnarok.
        assert!(verify_spawns_mode_in(&mdir, spec, &gdir, "Ragnarok", true).is_err());

        // Known-good manifest authorizes Ragnarok without a fresh pass.
        std::fs::create_dir_all(crate::paths::good_dir(&gdir, "Ragnarok")).unwrap();
        std::fs::write(good_manifest_file(&gdir, "Ragnarok"), format!("spawns_hash={hash}\n")).unwrap();
        assert_eq!(verify_spawns_mode_in(&mdir, spec, &gdir, "Ragnarok", true), Ok(hash));

        let _ = std::fs::remove_dir_all(&root);
    }

    fn blocked_dir_for(gdir: &Path) -> PathBuf {
        crate::paths::blocked_dir(gdir)
    }
}
