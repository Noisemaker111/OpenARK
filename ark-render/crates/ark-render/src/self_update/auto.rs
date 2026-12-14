//! Live updates (Stage 94): a running game moves to a newly published client release by itself,
//! on any screen, with no click, close or relaunch. On by default; `Live updates` in the app's
//! and the in-game settings (`client_options::AUTO_UPDATE`) or `OpenARK.exe update auto --set off`
//! turns it off, and nothing is fetched then; turning it back on checks at once.
//!
//! One thread per payload (client only) checks GitHub's release list 45 s after activation and
//! every 10 min after, and at once when a server says this client is behind (`mod.rs`). A pick
//! (`release.rs`) is downloaded with every file checked against GitHub's sha256 digest, its signed
//! manifest is asked what loader it needs (a payload that needs a newer `d3d11.dll` or another
//! ABI is left for the next launch, logged once, nothing shown), and it is staged for the loader's
//! between-frames swap: symbol table first, then DLL, manifest and `swap-now.txt` last. The loader
//! verifies the owner's Ed25519 signature before anything loads, probes the new payload and rolls
//! back to the running one if it fails; a version it rolled back from (`failed_versions`) is never
//! picked again on this PC.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use super::release::{self, Pick, Pinned};

const API_HOST: &str = "api.github.com";
const DL_HOST: &str = "github.com";
const FIRST: Duration = Duration::from_secs(45);
const EVERY: Duration = Duration::from_secs(10 * 60);
const MAX_LIST: usize = 4 * 1024 * 1024;

static WAKE: Mutex<bool> = Mutex::new(false);
static WAKE_CV: Condvar = Condvar::new();
/// The newest code this process already tried (one try per version per process).
static TRIED: AtomicU64 = AtomicU64::new(0);
static OFF_LOGGED: AtomicBool = AtomicBool::new(false);

pub fn enabled() -> bool {
    use ark_contracts::client_options::{AUTO_UPDATE, Options};
    Options::load().0[AUTO_UPDATE]
}

/// Check now instead of at the next interval (a server said this client is behind).
pub fn check_now() {
    if let Ok(mut w) = WAKE.lock() {
        *w = true;
        WAKE_CV.notify_all();
    }
}

pub fn start() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::AcqRel) || !crate::in_shootergame() {
        return;
    }
    let pdir = crate::exe_dir().join("ark-payload");
    let spawned = std::thread::Builder::new().name("openark-live-update".into()).spawn(move || run(&pdir));
    if spawned.is_err() {
        crate::log("live update: thread failed to start; updates come with the app");
    }
}

/// Sleeps up to `d` in 2 s slices so a deactivated payload's thread ends promptly. Ends early when
/// woken (`check_now`) or, with `until_on`, when the player turns Live updates back on.
fn wait(d: Duration, until_on: bool) {
    let Ok(mut w) = WAKE.lock() else { return };
    let mut left = d;
    while !*w && !left.is_zero() && !crate::host::is_deactivated() && !(until_on && enabled()) {
        let slice = left.min(Duration::from_secs(2));
        w = match WAKE_CV.wait_timeout(w, slice) {
            Ok((g, _)) => g,
            Err(_) => return,
        };
        left = left.saturating_sub(slice);
    }
    *w = false;
}

fn run(pdir: &Path) {
    wait(FIRST, false);
    while !crate::host::is_deactivated() {
        if !enabled() {
            if !OFF_LOGGED.swap(true, Ordering::AcqRel) {
                crate::log("live update: off (Live updates setting); this game keeps its payload");
            }
            wait(EVERY, true);
            continue;
        }
        if OFF_LOGGED.swap(false, Ordering::AcqRel) {
            crate::log("live update: on again; checking now");
        }
        match check_once(pdir) {
            Ok(Some(line)) => crate::log(&format!("live update: {line}")),
            Ok(None) => {}
            Err(e) => {
                crate::log(&format!("live update: check failed: {e}"));
                crate::diag::event("self_update_failed", &e, "\"source\":\"github\"");
            }
        }
        wait(EVERY, false);
    }
}

/// `failed_versions` from the loader's `state.json`: versions this PC rolled back from.
fn failed_versions(pdir: &Path) -> Vec<u64> {
    std::fs::read(pdir.join("state.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| v["failed_versions"].as_array().map(|a| a.iter().filter_map(|x| x.as_u64()).collect()))
        .unwrap_or_default()
}

fn get_pinned(p: &Pinned) -> Result<Vec<u8>, String> {
    let bytes = crate::map::tiles::https_get_from(DL_HOST, &p.path, p.size as usize)?;
    if bytes.len() as u64 != p.size || super::sha256_hex(&bytes) != p.sha256 {
        return Err(format!("{} does not match its published sha256", p.path.rsplit('/').next().unwrap_or("asset")));
    }
    Ok(bytes)
}

/// One check: `Ok(Some(line))` when something worth a log line happened.
fn check_once(pdir: &Path) -> Result<Option<String>, String> {
    let have = crate::host::payload_version();
    if have == 0 {
        return Ok(None);
    }
    let list = crate::map::tiles::https_get_from(API_HOST, release::LIST_PATH, MAX_LIST)?;
    let Some(pick) = release::pick(&release::parse(&list)?, have, &failed_versions(pdir)) else { return Ok(None) };
    // Done once per version per process: staged, or left for a launch with a newer loader. A
    // failed download tries again at the next check.
    if TRIED.load(Ordering::Acquire) >= pick.code {
        return Ok(None);
    }
    let label = ark_contracts::release::version_label(pick.code);
    let manifest = String::from_utf8(get_pinned(&pick.manifest)?).map_err(|_| "manifest is not UTF-8".to_string())?;
    let (abi, min_loader) = release::loader_needs(&manifest).ok_or("manifest has no abi")?;
    if abi != crate::host::loader_abi() || min_loader > crate::host::loader_version() {
        TRIED.fetch_max(pick.code, Ordering::AcqRel);
        return Ok(Some(format!(
            "{label} needs loader v{min_loader} (ABI {abi}); this game runs v{} (ABI {}), so it waits for the next launch",
            crate::host::loader_version(),
            crate::host::loader_abi()
        )));
    }
    crate::hud::activity::push_local(
        crate::hud::activity::ActivityKind::Payload,
        crate::hud::activity::ActivityState::Active,
        30_000,
        &format!("Updating OpenARK to {label}..."),
    );
    let dll = get_pinned(&pick.dll)?;
    let symbols = get_pinned(&pick.symbols)?;
    if crate::host::is_deactivated() {
        return Ok(None);
    }
    stage_release(pdir, &pick, &manifest, &dll, &symbols)?;
    TRIED.fetch_max(pick.code, Ordering::AcqRel);
    crate::diag::event("self_update_staged", &label, &format!("\"version\":{},\"from\":{have},\"source\":\"github\"", pick.code));
    Ok(Some(format!("staged {label} ({}) from {}; the loader swaps it between frames", &pick.dll.sha256[..12], pick.tag)))
}

/// `ark-payload/ark_symbols-<sha12>.bin`: the symbol table that belongs to the payload whose
/// signed sha256 starts with `sha12` (`lib.rs` `compact_symbols_path` prefers it).
pub fn symbols_for(pdir: &Path, sha12: &str) -> PathBuf {
    pdir.join(format!("ark_symbols-{sha12}.bin"))
}

/// Symbols first (its own per-payload file, plus `Win64/ark_symbols.bin` for payloads from before
/// per-payload tables, recorded in the install receipt), then the DLL, manifest and trigger.
fn stage_release(pdir: &Path, pick: &Pick, manifest: &str, dll: &[u8], symbols: &[u8]) -> Result<(), String> {
    std::fs::create_dir_all(pdir).map_err(|e| format!("mkdir {}: {e}", pdir.display()))?;
    super::write_atomic(&symbols_for(pdir, &pick.dll.sha256[..12]), symbols)?;
    if let Some(win64) = pdir.parent() {
        let shared = win64.join("ark_symbols.bin");
        if std::fs::read(&shared).ok().as_deref() != Some(symbols) {
            super::write_atomic(&shared, symbols)?;
            super::receipt::record(win64, "ark_symbols.bin", symbols)?;
        }
    }
    prune_symbols(pdir, 6);
    super::stage(pdir, pick.code, manifest, dll)
}

/// Keeps the newest `keep` per-payload symbol tables.
fn prune_symbols(pdir: &Path, keep: usize) {
    let Ok(rd) = std::fs::read_dir(pdir) else { return };
    let mut tables: Vec<(std::time::SystemTime, PathBuf)> = rd
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("ark_symbols-"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    tables.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, p) in tables.into_iter().skip(keep) {
        let _ = std::fs::remove_file(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pinned(name: &str, bytes: &[u8]) -> Pinned {
        Pinned { path: format!("/x/{name}"), size: bytes.len() as u64, sha256: super::super::sha256_hex(bytes) }
    }

    #[test]
    fn stages_symbols_before_the_trigger_and_keeps_a_table_per_payload() {
        let root = std::env::temp_dir().join(format!("live-update-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let pdir = root.join("Win64").join("ark-payload");
        let dll = b"MZ new payload";
        let sym = b"new symbol table";
        let sha = super::super::sha256_hex(dll);
        let manifest = format!("{{\"version\":1016,\"sha256\":\"{sha}\",\"size\":14,\"abi\":1,\"min_loader\":1,\"sig\":\"00\"}}");
        let pick = Pick { code: 1016, tag: "payload-v0.1.16".into(), dll: pinned("d", dll), manifest: pinned("m", manifest.as_bytes()), symbols: pinned("s", sym) };
        for i in 0..8 {
            std::fs::create_dir_all(&pdir).unwrap();
            std::fs::write(symbols_for(&pdir, &format!("old{i:09}")), b"x").unwrap();
            std::thread::sleep(Duration::from_millis(5));
        }
        stage_release(&pdir, &pick, &manifest, dll, sym).unwrap();
        assert_eq!(std::fs::read(symbols_for(&pdir, &sha[..12])).unwrap(), sym);
        assert_eq!(std::fs::read(root.join("Win64").join("ark_symbols.bin")).unwrap(), sym);
        assert_eq!(std::fs::read_to_string(pdir.join("swap-now.txt")).unwrap(), "1016");
        let tables = std::fs::read_dir(&pdir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("ark_symbols-")).count();
        assert_eq!(tables, 6, "older tables pruned, the new one kept");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn reads_failed_versions_from_the_loader_state() {
        let dir = std::env::temp_dir().join(format!("live-update-state-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("state.json"), r#"{"highest_version":1015,"failed_versions":[1016,1017]}"#).unwrap();
        assert_eq!(failed_versions(&dir), vec![1016, 1017]);
        assert!(failed_versions(&dir.join("none")).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
