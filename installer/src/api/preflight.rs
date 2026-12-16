//! Stage 130: the one mandatory pre-launch freshness handshake.
//!
//! `ensure_launch_ready` deterministically resolves the canonical install (Full or Tiny)
//! through validated path resolution, surfaces any `ark-payload/last-error.json` the loader
//! left behind, works out the target payload (bundled + cached, or the remote feed within a
//! bounded 3 s timeout with the disk-persisted last-known-good state as the offline target),
//! and checks the installed loader/payload/receipt against it (and against a server-required
//! payload when one is given). Missing/corrupt/stale payloads are repaired in place —
//! installed atomically, or live-swapped via `swap-now.txt` while the game runs and only the
//! payload (not the `d3d11.dll` loader) needs to change. When repair is impossible and
//! `allow_stale` is false it returns `ok: false` with an exact `blocked_reason`; it never
//! silently launches stale/unpatched.

use super::paths;
use crate::game::{Game, PatchModule};
use crate::patcher::{inspect_status, install_modules, PatcherConfig};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::PathBuf;

#[derive(Debug, Clone, Default)]
pub struct PreflightOptions {
    pub game_dir: Option<PathBuf>,
    pub stream_dir: Option<PathBuf>,
    pub tiny: bool,
    pub check_remote: bool,
    pub allow_stale: bool,
    pub server_wanted_payload: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PreflightReport {
    pub ok: bool,
    pub win64_dir: Option<PathBuf>,
    pub installed_payload: u32,
    pub target_payload: u32,
    pub repaired: bool,
    pub live_swapped: bool,
    pub offline: bool,
    pub stale: bool,
    pub loader_last_error: Option<String>,
    pub blocked_reason: Option<String>,
    pub running_pid: Option<u32>,
}

impl PreflightReport {
    fn blocked(win64: Option<PathBuf>, installed: u32, target: u32, reason: String, allow_stale: bool) -> Self {
        PreflightReport {
            ok: allow_stale,
            win64_dir: win64,
            installed_payload: installed,
            target_payload: target,
            repaired: false,
            live_swapped: false,
            offline: false,
            stale: true,
            loader_last_error: None,
            blocked_reason: Some(reason),
            running_pid: None,
        }
    }
}

fn as_u32(v: u64) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

/// The payload version a launch needs: the newest available target, raised to a
/// server-required payload when the server named one.
fn effective_needed(available_target: u32, server_wanted: Option<u32>) -> u32 {
    available_target.max(server_wanted.unwrap_or(0))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Plan {
    Ready,
    Repair,
    LiveSwap,
    Blocked(String),
}

/// Pure freshness decision (unit-tested without a game): stale-but-valid installs repair,
/// a locked loader blocks by pid + path, a payload-only change live-swaps.
fn plan(
    installed_valid: bool,
    integrity_ok: bool,
    installed: u32,
    needed: u32,
    running_pid: Option<u32>,
    loader_needs_swap: bool,
    win64: &std::path::Path,
) -> Plan {
    if installed_valid && integrity_ok && installed >= needed {
        return Plan::Ready;
    }
    if let Some(pid) = running_pid {
        if loader_needs_swap {
            return Plan::Blocked(format!(
                "ShooterGame.exe (pid {pid}) is running from {} and d3d11.dll/the loader must change \
                 (installed payload {installed} < required {needed}), but the loader file is locked. \
                 Close ARK and run `OpenARK.exe repair`, or wait for a payload-only live swap.",
                win64.display()
            ));
        }
        return Plan::LiveSwap;
    }
    Plan::Repair
}

/// `ark-payload/last-error.json` (written by ark-loader) surfaced as one readable line.
fn loader_last_error(win64: &std::path::Path) -> Option<String> {
    for cand in [win64.join("ark-payload").join("last-error.json"), win64.join("last-error.json")] {
        let Ok(raw) = std::fs::read_to_string(&cand) else { continue };
        let text = serde_json::from_str::<serde_json::Value>(&raw).map_or_else(
            |_| raw.trim().to_string(),
            |v| {
                ["error", "message", "reason", "detail"]
                    .iter()
                    .find_map(|k| v[k].as_str().map(str::to_string))
                    .unwrap_or_else(|| raw.trim().to_string())
            },
        );
        if !text.is_empty() {
            return Some(text.chars().take(500).collect());
        }
    }
    None
}

/// True when the bundled/provided `d3d11.dll` differs from the installed one (the file that
/// cannot change while the game runs).
fn loader_needs_swap(win64: &std::path::Path) -> bool {
    let Ok(payloads) = crate::payloads::resolve_module_payloads(Game::Ase, PatchModule::Perf, None) else {
        return true;
    };
    let Some(loader) = payloads.iter().find(|p| p.dest_filename.eq_ignore_ascii_case("d3d11.dll")) else {
        return false;
    };
    let Ok(bytes) = std::fs::read(&loader.source_path) else { return true };
    let want = format!("{:x}", Sha256::digest(&bytes));
    crate::manifest::sha256_file(&win64.join("d3d11.dll")).map(|(h, _)| h != want).unwrap_or(true)
}

/// The one mandatory pre-launch handshake. See the module docs for the contract.
pub fn ensure_launch_ready(opts: &PreflightOptions) -> PreflightReport {
    let game = Game::Ase;
    // Validated resolution: a stale stream-dir/token hint is demoted, never honored.
    let mut cfg = PatcherConfig {
        game_dir_override: opts.game_dir.clone(),
        stream_dir_override: opts
            .stream_dir
            .clone()
            .filter(|d| crate::patcher::is_valid_tiny_dir(d))
            .or_else(paths::saved_tiny_folder),
        ..Default::default()
    };
    let st = inspect_status(&cfg, game);
    let tiny_preferred = opts.tiny || (paths::read_prefs().tiny_install && st.stream_dir.is_some());
    let (root, tiny_target) = if opts.tiny {
        (st.stream_dir.clone(), true)
    } else if opts.game_dir.is_some() {
        (st.game_dir.clone(), false)
    } else if tiny_preferred && st.stream_installed {
        (st.stream_dir.clone(), true)
    } else if st.perf_installed && st.game_dir_valid {
        (st.game_dir.clone(), false)
    } else if st.stream_installed {
        (st.stream_dir.clone(), true)
    } else {
        (st.game_dir.clone().or_else(|| st.stream_dir.clone()), tiny_preferred)
    };
    let Some(root) = root else {
        let target = as_u32(crate::payloads::bundled_payload_version(None).unwrap_or(0));
        return PreflightReport::blocked(
            None,
            0,
            effective_needed(target, opts.server_wanted_payload),
            "No ARK install found (no full Steam install and no Tiny folder). \
             Run `OpenARK.exe install --perf` or `OpenARK.exe tiny install` first."
                .into(),
            opts.allow_stale,
        );
    };
    let win64 = game.win64_dir(&root);
    let last_error = loader_last_error(&win64);
    let running_pid = super::process::pids_in(&win64, game.exe_name()).into_iter().next();

    // Freshness inputs: installed (only counts when the signed bundle verifies) vs target.
    let installed_validated = crate::payloads::validate_installed_loader_state(&win64.join("ark-payload")).ok();
    let installed = installed_validated.map_or(0, as_u32);
    let integrity_ok = !st.integrity_issues.iter().any(|i| {
        i.path.as_ref().is_some_and(|p| p.starts_with(&win64))
    });

    let bundled = crate::payloads::bundled_payload_version(None).unwrap_or(0);
    let persisted = crate::releases::last_known_payload().unwrap_or(0);
    let mut available = bundled.max(persisted);
    let mut offline = false;
    let mut remote_code: Option<u64> = None;

    #[cfg(windows)]
    if opts.check_remote {
        let floor = crate::payload_release::installed_floor(&st, None);
        match crate::releases::check_available_within(floor, 3) {
            Ok(Some(cand)) if crate::releases::blocked_update_tag().as_deref() != Some(cand.tag.as_str()) => {
                if let Some(p) = cand.payload.as_ref() {
                    remote_code = Some(p.code);
                    available = available.max(p.code);
                    // Download + Ed25519-verify + cache (and live-drop when the game runs).
                    if let Err(e) = crate::payload_release::install(&cand, &[win64.clone()]) {
                        crate::app_crash::note(format!("preflight remote payload install failed: {e}"));
                    }
                }
            }
            Ok(_) => {}
            Err(e) => {
                offline = true;
                crate::app_crash::note(format!("preflight remote check unavailable ({e}); using last-known-good payload"));
            }
        }
    }
    #[cfg(not(windows))]
    if opts.check_remote {
        offline = true;
    }
    let _ = remote_code;

    let needed = effective_needed(as_u32(available), opts.server_wanted_payload);
    let server_unavailable = opts.server_wanted_payload.is_some_and(|w| w > as_u32(available));

    if !win64.is_dir() {
        let mut r = PreflightReport::blocked(
            Some(win64.clone()),
            installed,
            needed,
            format!(
                "No install found at {} (installed payload {installed}, required {needed}). \
                 Run `OpenARK.exe install --perf` or `OpenARK.exe tiny install` first.",
                win64.display()
            ),
            opts.allow_stale,
        );
        r.loader_last_error = last_error;
        r.offline = offline;
        r.running_pid = running_pid;
        return r;
    }

    let needs_loader = running_pid.is_some() && loader_needs_swap(&win64);
    let the_plan = plan(
        installed_validated.is_some(),
        integrity_ok,
        installed,
        needed,
        running_pid,
        needs_loader,
        &win64,
    );

    let mut report = PreflightReport {
        ok: false,
        win64_dir: Some(win64.clone()),
        installed_payload: installed,
        target_payload: needed,
        repaired: false,
        live_swapped: false,
        offline,
        stale: installed < needed || installed_validated.is_none() || !integrity_ok,
        loader_last_error: last_error,
        blocked_reason: None,
        running_pid,
    };

    match the_plan {
        Plan::Ready => {
            report.ok = true;
            report.stale = false;
            report
        }
        Plan::Blocked(reason) => {
            report.blocked_reason = Some(reason);
            report.ok = opts.allow_stale;
            report
        }
        Plan::LiveSwap => match crate::payload_release::bundled_for_live(None) {
            Ok((src, code, _sha)) if as_u32(code) >= needed => {
                match crate::payload_release::stage_live(&src, &win64, code) {
                    Ok(()) => {
                        report.live_swapped = true;
                        report.repaired = true;
                        report.ok = true;
                        report.stale = true; // until the running loader performs the swap
                        report.target_payload = needed;
                        report
                    }
                    Err(e) => {
                        report.blocked_reason = Some(format!(
                            "ShooterGame.exe (pid {}) is running from {}; live payload swap failed: {e}",
                            running_pid.unwrap_or(0),
                            win64.display()
                        ));
                        report.ok = opts.allow_stale;
                        report
                    }
                }
            }
            Ok((_src, code, _)) => {
                report.blocked_reason = Some(format!(
                    "server requires payload {needed} but the newest available payload is {}; \
                     update OpenARK (`OpenARK.exe update install`) first",
                    as_u32(code)
                ));
                report.ok = opts.allow_stale;
                report
            }
            Err(e) => {
                report.blocked_reason = Some(format!(
                    "payload repair unavailable while ShooterGame.exe (pid {}) runs from {}: {e}",
                    running_pid.unwrap_or(0),
                    win64.display()
                ));
                report.ok = opts.allow_stale;
                report
            }
        },
        Plan::Repair => {
            if server_unavailable && bundled == 0 && persisted == 0 && remote_code.is_none() {
                // Nothing newer exists locally or remotely: refuse rather than fake a repair.
                report.blocked_reason = Some(format!(
                    "server requires payload {needed} but no payload that new is available \
                     (bundled/newest known: {available}); update OpenARK (`OpenARK.exe update install`) first"
                ));
                report.ok = opts.allow_stale;
                return report;
            }
            if tiny_target {
                cfg.stream_dir_override = Some(root.clone());
                cfg.stream_origin_url = paths::tiny_origin(&st);
            }
            let module = if tiny_target { PatchModule::Stream } else { PatchModule::Perf };
            match install_modules(&cfg, game, &[module]) {
                Ok(_) => {
                    let now_valid = crate::payloads::validate_installed_loader_state(&win64.join("ark-payload")).ok();
                    report.installed_payload = now_valid.map_or(0, as_u32);
                    report.repaired = true;
                    report.stale = report.installed_payload < needed || now_valid.is_none();
                    if report.stale {
                        report.blocked_reason = Some(format!(
                            "payload repair at {} left payload {} < required {needed} (valid: {}); \
                             run `OpenARK.exe verify` then `OpenARK.exe repair`",
                            win64.display(),
                            report.installed_payload,
                            now_valid.is_some()
                        ));
                        report.ok = opts.allow_stale;
                    } else {
                        report.ok = true;
                    }
                    report
                }
                Err(e) => {
                    report.blocked_reason = Some(format!(
                        "payload repair failed at {} (installed {installed} < required {needed}): {e}",
                        win64.display()
                    ));
                    report.ok = opts.allow_stale;
                    report
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn win64() -> PathBuf {
        PathBuf::from(r"C:\Games\ARK\ShooterGame\Binaries\Win64")
    }

    #[test]
    fn stale_but_receipt_valid_install_plans_an_auto_repair() {
        // Receipt-valid (integrity ok, bundle verifies) but older than target: repair, don't launch stale.
        assert_eq!(
            plan(true, true, 1012, 1017, None, false, &win64()),
            Plan::Repair
        );
        // Invalid bundle at the target version is also repaired, never trusted.
        assert_eq!(plan(false, true, 1017, 1017, None, false, &win64()), Plan::Repair);
        assert_eq!(plan(true, false, 1017, 1017, None, false, &win64()), Plan::Repair);
    }

    #[test]
    fn fresh_and_valid_install_is_ready() {
        assert_eq!(plan(true, true, 1017, 1017, None, false, &win64()), Plan::Ready);
        assert_eq!(plan(true, true, 1018, 1017, None, false, &win64()), Plan::Ready);
    }

    #[test]
    fn running_game_with_locked_loader_blocks_naming_pid_and_path() {
        match plan(true, true, 1012, 1017, Some(4242), true, &win64()) {
            Plan::Blocked(reason) => {
                assert!(reason.contains("4242"), "pid named: {reason}");
                assert!(reason.contains("Win64"), "path named: {reason}");
                assert!(reason.contains("locked"), "reason named: {reason}");
            }
            other => panic!("expected Blocked, got {other:?}"),
        }
    }

    #[test]
    fn running_game_with_payload_only_change_live_swaps() {
        assert_eq!(
            plan(true, true, 1012, 1017, Some(4242), false, &win64()),
            Plan::LiveSwap
        );
    }

    #[test]
    fn server_wanted_payload_raises_the_needed_floor() {
        assert_eq!(effective_needed(1017, Some(1020)), 1020);
        assert_eq!(effective_needed(1017, Some(1010)), 1017);
        assert_eq!(effective_needed(1017, None), 1017);
        // Server needs 1020, only 1012 installed and 1017 available: still a repair (then blocked if it cannot reach 1020).
        assert_eq!(plan(true, true, 1012, effective_needed(1017, Some(1020)), None, false, &win64()), Plan::Repair);
    }

    #[test]
    fn missing_install_blocks_unless_stale_is_explicitly_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("NoSuchGame");
        let opts = PreflightOptions {
            game_dir: Some(missing),
            check_remote: false,
            allow_stale: false,
            ..Default::default()
        };
        let r = ensure_launch_ready(&opts);
        assert!(!r.ok, "never silently launch with no install: {r:?}");
        assert!(r.stale);
        assert!(r.blocked_reason.as_deref().is_some_and(|b| b.contains("No install")), "{r:?}");

        let opts = PreflightOptions { allow_stale: true, ..opts };
        // Rebuild (opts was moved into the first call by value of the struct clone path above via ..Default on a fresh one).
        let r = ensure_launch_ready(&opts);
        assert!(r.ok && r.stale, "explicit allow_stale launches stale, loudly: {r:?}");
        assert!(r.blocked_reason.is_some());
    }

    #[test]
    fn stale_tiny_folder_hint_is_demoted_in_preflight_resolution() {
        // opts.stream_dir points at a deleted folder: resolution must not honor it as the
        // canonical Tiny dir; with no install anywhere the verdict is the no-install block
        // (never a launch into the stale path).
        let dir = tempfile::tempdir().unwrap();
        let stale = dir.path().join("DeletedTiny");
        let opts = PreflightOptions {
            stream_dir: Some(stale.clone()),
            tiny: true,
            check_remote: false,
            allow_stale: false,
            ..Default::default()
        };
        let r = ensure_launch_ready(&opts);
        // Either no real install exists (!r.ok), or rediscovery demoted `stale` and found a real install elsewhere.
        assert!(r.win64_dir.as_ref().is_none_or(|w| !w.starts_with(&stale)), "stale hint not canonical: {r:?}");
        if r.win64_dir.is_none() {
            assert!(!r.ok, "{r:?}");
        }
    }

    #[test]
    fn loader_last_error_is_surfaced_from_the_payload_folder() {
        let dir = tempfile::tempdir().unwrap();
        let win64 = dir.path().join("Win64");
        std::fs::create_dir_all(win64.join("ark-payload")).unwrap();
        std::fs::write(
            win64.join("ark-payload").join("last-error.json"),
            r#"{"error":"payload v1017 refused: bad signature","at":1}"#,
        )
        .unwrap();
        let shown = loader_last_error(&win64).unwrap();
        assert!(shown.contains("bad signature"), "{shown}");
        assert!(loader_last_error(&dir.path().join("elsewhere")).is_none());
    }
}
