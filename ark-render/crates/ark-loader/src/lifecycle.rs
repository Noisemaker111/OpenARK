//! Boot candidate selection, DLL load/self-check/cleanup, between-frame hot-swap, VEH crash probe, and rollback.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use ark_loader_abi::shared::{Exe, json_escape, pe_image_size, wide};
use ark_loader_abi::{
    LOADER_ABI_V1, LOADER_VERSION, PayloadActivateFn, PayloadDeactivateFn, PayloadInfoV1,
    PayloadSelfCheckFn, SYM_PAYLOAD_ACTIVATE, SYM_PAYLOAD_DEACTIVATE, SYM_PAYLOAD_SELF_CHECK,
    UPDATE_FAILED, UPDATE_READY, UPDATE_SWAPPING,
};
use windows_sys::Win32::Foundation::FreeLibrary;
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, EXCEPTION_POINTERS,
};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

use crate::host_abi::{
    ACTIVE_ENGINE_TICK, ACTIVE_VERSION, HAS_PENDING_SWAP, ON_DEVICE_CB, PROBE_CONFIRMED,
    UPDATE_COORD, UPDATE_STATE, host_request_update, prepare_host,
};
use crate::updater::{FetchOutcome, LoaderState, VerifiedPayload};
use crate::{BOOT, diag_event, exe, exe_dir, hook_registry, local_swap, log, updater, verify};

static ACTIVE_GEN: AtomicU32 = AtomicU32::new(0);

/// Range `[base, base + size)` of the currently loaded payload DLL, for VEH crash attribution.
static ACTIVE_MODULE_BASE: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_MODULE_END: AtomicUsize = AtomicUsize::new(0);

pub(crate) struct Runtime {
    pub(crate) state: LoaderState,
    pub(crate) active_payload: Option<VerifiedPayload>,
    pub(crate) active_deactivate: Option<PayloadDeactivateFn>,
    pub(crate) prev_payload: Option<VerifiedPayload>,
    pub(crate) staged_swap: Option<VerifiedPayload>,
    /// `run-v<N>-g<G>-<pid>.dll` copy the active payload was loaded from. A same-version
    /// local swap overwrites `payload-v<N>.dll`, so rollback reloads these exact bytes.
    pub(crate) active_run_copy: Option<PathBuf>,
    pub(crate) player_name: String,
    pub(crate) carryover_join: Option<String>,
}

static RUNTIME: OnceLock<Mutex<Runtime>> = OnceLock::new();

pub(crate) fn runtime() -> &'static Mutex<Runtime> {
    RUNTIME.get_or_init(|| {
        Mutex::new(Runtime {
            state: LoaderState::default(),
            active_payload: None,
            active_deactivate: None,
            prev_payload: None,
            staged_swap: None,
            active_run_copy: None,
            player_name: String::new(),
            carryover_join: None,
        })
    })
}

/// First-chance VEH: if a fatal hardware exception fires inside the active payload DLL, marks
/// `pending_probe` on disk so the next launch rolls back to the previous good payload and
/// reports the crash. A fatal exception anywhere while a new payload's probe is still open is
/// recorded as `probe_crash`, the witness that tells a crash inside the probe from a player
/// closing the game inside it. Always returns CONTINUE_SEARCH.
unsafe extern "system" fn on_payload_exception(info: *mut EXCEPTION_POINTERS) -> i32 {
    if info.is_null() {
        return 0;
    }
    let rec = unsafe { &*(*info).ExceptionRecord };
    let code = rec.ExceptionCode as u32;
    if code < 0xC000_0000 || code == 0xE06D_7363 {
        return 0;
    }
    let base = ACTIVE_MODULE_BASE.load(Ordering::Acquire);
    let end = ACTIVE_MODULE_END.load(Ordering::Acquire);
    let pc = rec.ExceptionAddress as usize;
    let in_payload = base != 0 && pc >= base && pc < end;
    let probing = !PROBE_CONFIRMED.load(Ordering::Acquire);
    let ver = ACTIVE_VERSION.load(Ordering::Acquire);
    if ver > 0 && (in_payload || probing) {
        let pdir = updater::payload_dir(&exe_dir());
        if let Ok(mut rt) = runtime().try_lock() {
            // Mid-activation the module range is already the new payload's while ACTIVE_VERSION
            // is still the old one: keep the pending probe the swap set.
            if in_payload && rt.state.pending_probe == 0 {
                rt.state.pending_probe = ver;
            }
            if rt.state.pending_probe != 0 {
                rt.state.probe_crash = rt.state.pending_probe;
            }
            rt.state.save(&pdir);
        }
    }
    0
}

/// What a launch does with a `pending_probe` the last run left behind.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ProbeVerdict {
    /// It crashed inside the probe (witnessed), or was left unconfirmed twice: roll back, mark failed.
    Rollback,
    /// The game closed inside the probe with no crash seen: keep it and probe it again this launch.
    ProbeAgain,
}

/// Machine-readable reason the loader fell back to stock ARK, for `OpenARK.exe` to surface
/// instead of a silent unpatched launch (Stage 131). Written to `<ark-payload>/last-error.json`.
pub(crate) fn last_error_json(reason: &str, state: &LoaderState) -> String {
    let failed = state.failed_versions.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
    format!(
        "{{\"reason\":\"{}\",\"highest\":{},\"active\":{},\"prev\":{},\"failed\":[{}]}}\n",
        json_escape(reason),
        state.highest_version,
        state.active_version,
        state.prev_version,
        failed
    )
}

pub(crate) fn write_last_error(dir: &Path, reason: &str, state: &LoaderState) {
    let _ = std::fs::create_dir_all(dir);
    if let Err(e) = std::fs::write(dir.join("last-error.json"), last_error_json(reason, state)) {
        log(&format!("[ERROR] loader: failed to write last-error.json in {}: {e}", dir.display()));
    }
}

pub(crate) fn clear_last_error(dir: &Path) {
    let _ = std::fs::remove_file(dir.join("last-error.json"));
}

pub(crate) fn probe_verdict(state: &LoaderState) -> ProbeVerdict {
    if state.probe_crash == state.pending_probe || state.probe_strikes >= 1 {
        ProbeVerdict::Rollback
    } else {
        ProbeVerdict::ProbeAgain
    }
}

fn tag_str(info: &PayloadInfoV1) -> String {
    let end = info.tag.iter().position(|&b| b == 0).unwrap_or(info.tag.len());
    String::from_utf8_lossy(&info.tag[..end]).into_owned()
}

struct Activated {
    deactivate: PayloadDeactivateFn,
    info: PayloadInfoV1,
    run_copy: PathBuf,
}

fn load_and_activate_dll(payload: &VerifiedPayload, is_hotswap: bool) -> Result<Activated, String> {
    let pdir = updater::payload_dir(&exe_dir());
    let generation = ACTIVE_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    let run_copy = pdir.join(format!("run-v{}-g{}-{}.dll", payload.manifest.version, generation, std::process::id()));
    std::fs::copy(&payload.dll_path, &run_copy).map_err(|e| format!("copy runtime dll: {e}"))?;

    let wide_path = wide(&run_copy.to_string_lossy());
    let hmod = unsafe { LoadLibraryW(wide_path.as_ptr()) };
    if hmod.is_null() {
        let _ = std::fs::remove_file(&run_copy);
        return Err(format!("LoadLibraryW failed for {}", run_copy.display()));
    }

    let cleanup = |hmod| {
        ACTIVE_MODULE_BASE.store(0, Ordering::Release);
        ACTIVE_MODULE_END.store(0, Ordering::Release);
        unsafe { FreeLibrary(hmod) };
        let _ = std::fs::remove_file(&run_copy);
    };

    let mod_base = hmod as usize;
    let mod_size = unsafe { pe_image_size(mod_base) };
    ACTIVE_MODULE_BASE.store(mod_base, Ordering::Release);
    ACTIVE_MODULE_END.store(mod_base + mod_size, Ordering::Release);

    let sym = |name: &[u8], label: &str| {
        unsafe { GetProcAddress(hmod, name.as_ptr()) }.ok_or_else(|| format!("missing {label}"))
    };
    let (act_p, chk_p, deact_p) = match (
        sym(SYM_PAYLOAD_ACTIVATE, "ark_payload_activate_v1"),
        sym(SYM_PAYLOAD_SELF_CHECK, "ark_payload_self_check_v1"),
        sym(SYM_PAYLOAD_DEACTIVATE, "ark_payload_deactivate_v1"),
    ) {
        (Ok(a), Ok(c), Ok(d)) => (a, c, d),
        (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => {
            cleanup(hmod);
            return Err(e);
        }
    };

    let activate: PayloadActivateFn = unsafe { std::mem::transmute(act_p) };
    let self_check: PayloadSelfCheckFn = unsafe { std::mem::transmute(chk_p) };
    let deactivate: PayloadDeactivateFn = unsafe { std::mem::transmute(deact_p) };

    let host = prepare_host(payload.manifest.version, &payload.manifest.sha256);
    let mut info = PayloadInfoV1::default();

    let rc = unsafe { activate(host, if is_hotswap { 1 } else { 0 }, &mut info) };
    if rc != 0 {
        unsafe { deactivate() };
        hook_registry::detach_all();
        cleanup(hmod);
        return Err(format!("ark_payload_activate_v1 returned {rc}"));
    }

    let chk = unsafe { self_check(host) };
    if chk != 0 {
        unsafe { deactivate() };
        hook_registry::detach_all();
        cleanup(hmod);
        return Err(format!("ark_payload_self_check_v1 failed ({chk})"));
    }

    Ok(Activated { deactivate, info, run_copy })
}

pub(crate) fn check_remote_for_hotswap(wanted_version: u64) -> i32 {
    let Ok(pubkey) = verify::baked_pubkey() else {
        log("loader: baked public key is invalid; refusing remote updates");
        return UPDATE_FAILED;
    };
    let pdir = updater::payload_dir(&exe_dir());
    let (state, active_ver, player) = {
        let rt = runtime().lock().unwrap();
        (rt.state.clone(), ACTIVE_VERSION.load(Ordering::Acquire), rt.player_name.clone())
    };
    match updater::fetch_remote_payload(
        &pdir,
        &state,
        wanted_version,
        active_ver,
        &pubkey,
        LOADER_VERSION,
        LOADER_ABI_V1,
        2_500,
        5_000,
    ) {
        FetchOutcome::UpToDate(v) => {
            log(&format!("loader: join check — already on latest payload v{v}"));
            UPDATE_READY
        }
        FetchOutcome::Ready(verified) => {
            let new_ver = verified.manifest.version;
            log(&format!(
                "loader: verified signed payload v{new_ver} (sha256 {}); staging between-frames hot-swap",
                &verified.manifest.sha256[..12]
            ));
            let mut rt = runtime().lock().unwrap();
            if new_ver > rt.state.highest_version {
                rt.state.highest_version = new_ver;
                rt.state.save(&pdir);
            }
            rt.staged_swap = Some(verified);
            UPDATE_STATE.store(UPDATE_SWAPPING, Ordering::Release);
            HAS_PENDING_SWAP.store(true, Ordering::Release);
            UPDATE_SWAPPING
        }
        FetchOutcome::Offline(why) => {
            log(&format!("loader: join update check skipped (offline/unreachable): {why}"));
            diag_event("payload_offline", &why, &format!("\"active_version\":{active_ver}"));
            UPDATE_FAILED
        }
        FetchOutcome::Refused(why) => {
            log(&format!("loader: REFUSED remote payload during join check: {why}"));
            diag_event("payload_refused", &why, &format!("\"active_version\":{active_ver}"));
            updater::report_status_async(exe_dir(), player, LOADER_VERSION, active_ver, String::new(), "refused", why);
            UPDATE_FAILED
        }
    }
}

pub(crate) fn perform_hotswap_between_frames() {
    if !HAS_PENDING_SWAP.swap(false, Ordering::AcqRel) {
        return;
    }
    let t0 = Instant::now();
    let pdir = updater::payload_dir(&exe_dir());
    let (candidate, old_payload, old_deactivate, old_run_copy, player) = {
        let mut rt = runtime().lock().unwrap();
        let Some(cand) = rt.staged_swap.take() else {
            return;
        };
        (cand, rt.active_payload.clone(), rt.active_deactivate.take(), rt.active_run_copy.clone(), rt.player_name.clone())
    };
    let old_ver = old_payload.as_ref().map_or(0, |p| p.manifest.version);
    let new_ver = candidate.manifest.version;

    if let Some(deact) = old_deactivate {
        unsafe { deact() };
    }
    ACTIVE_ENGINE_TICK.store(0, Ordering::Release);
    ON_DEVICE_CB.store(0, Ordering::Release);
    // Gapless: hooks stay on the outgoing generation until the new one re-hooks them (UE4's
    // async IO thread reads packages through the stream VFS hooks during the whole activation).
    hook_registry::begin_handover();

    {
        let mut rt = runtime().lock().unwrap();
        rt.state.pending_probe = new_ver;
        rt.state.probe_crash = 0;
        rt.state.probe_strikes = 0;
        rt.state.save(&pdir);
    }
    PROBE_CONFIRMED.store(false, Ordering::Release);

    match load_and_activate_dll(&candidate, true) {
        Ok(act) => {
            hook_registry::finish_handover();
            let swap_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let tag = tag_str(&act.info);
            ACTIVE_VERSION.store(new_ver, Ordering::Release);
            crate::host_abi::start_probe_clock();
            PROBE_CONFIRMED.store(false, Ordering::Release);
            {
                let mut rt = runtime().lock().unwrap();
                if old_ver > 0 && old_ver != new_ver {
                    rt.state.prev_version = old_ver;
                    rt.prev_payload = old_payload;
                }
                rt.state.active_version = new_ver;
                if new_ver > rt.state.highest_version {
                    rt.state.highest_version = new_ver;
                }
                rt.state.save(&pdir);
                rt.active_payload = Some(candidate.clone());
                rt.active_deactivate = Some(act.deactivate);
                rt.active_run_copy = Some(act.run_copy);
            }
            // `tools/dev.ts` reads this note to say "restart needed".
            let startup_note = if act.info.startup_only_skipped > 0 {
                format!("; {} startup-only renderer/allocator changes apply on next launch", act.info.startup_only_skipped)
            } else {
                String::new()
            };
            log(&format!(
                "loader: hot-swapped payload v{old_ver} -> v{new_ver} (sha256 {}, {} hooks, tag={tag}) in {swap_ms:.2} ms{startup_note}",
                &candidate.manifest.sha256[..12],
                act.info.hooks_installed
            ));
            diag_event(
                "payload_hotswapped",
                &format!("v{old_ver} -> v{new_ver} ({tag})"),
                &format!(
                    "\"from\":{old_ver},\"version\":{new_ver},\"sha256\":\"{}\",\"tag\":\"{}\",\"swap_ms\":{swap_ms:.2},\"hooks\":{}",
                    &candidate.manifest.sha256[..12],
                    json_escape(&tag),
                    act.info.hooks_installed
                ),
            );
            updater::report_status_async(
                exe_dir(),
                player,
                LOADER_VERSION,
                new_ver,
                candidate.manifest.sha256.clone(),
                "hotswap",
                format!("v{old_ver} -> v{new_ver} ({tag}) in {swap_ms:.1} ms"),
            );
            clear_last_error(&pdir);
            UPDATE_STATE.store(UPDATE_READY, Ordering::Release);
            let next = UPDATE_COORD.lock().unwrap().take_queued_after_swap(new_ver);
            if let Some(queued) = next {
                unsafe { host_request_update(queued) };
            }
        }
        Err(why) => {
            log(&format!("loader: hot-swap to v{new_ver} FAILED ({why}); rolling back to v{old_ver}"));
            diag_event("payload_rollback", &why, &format!("\"failed_version\":{new_ver},\"rollback_to\":{old_ver}"));
            {
                let mut rt = runtime().lock().unwrap();
                // Same code (a dev rebuild): the bytes failed, not the version the game keeps running;
                // marking it would leave active_version in failed_versions (the app then refuses Join).
                if new_ver != old_ver {
                    rt.state.mark_failed(new_ver);
                }
                rt.state.pending_probe = 0;
                rt.state.active_version = old_ver;
                rt.state.save(&pdir);
            }
            updater::report_status_async(
                exe_dir(),
                player,
                LOADER_VERSION,
                old_ver,
                old_payload.as_ref().map(|p| p.manifest.sha256.clone()).unwrap_or_default(),
                "rollback",
                format!("v{new_ver} failed hot-swap ({why}); rolled back to v{old_ver}"),
            );
            let mut rolled_back = false;
            if let Some(mut prev) = old_payload {
                // Reload the bytes that were running, not `payload-v<N>.dll` (a same-version
                // local swap has already overwritten it with the build that just failed).
                if let Some(rc) = old_run_copy.filter(|p| p.is_file()) {
                    prev.dll_path = rc;
                }
                if let Ok(act) = load_and_activate_dll(&prev, true) {
                    rolled_back = true;
                    hook_registry::finish_handover();
                    ACTIVE_VERSION.store(prev.manifest.version, Ordering::Release);
                    PROBE_CONFIRMED.store(true, Ordering::Release);
                    let mut rt = runtime().lock().unwrap();
                    rt.active_payload = Some(prev);
                    rt.active_deactivate = Some(act.deactivate);
                    rt.active_run_copy = Some(act.run_copy);
                    log(&format!("loader: rollback to payload v{old_ver} succeeded"));
                }
            }
            if !rolled_back {
                // No generation took the hooks over: back to the game's original code.
                hook_registry::detach_all();
            }
            PROBE_CONFIRMED.store(true, Ordering::Release);
            UPDATE_STATE.store(UPDATE_FAILED, Ordering::Release);
        }
    }
}

/// Runs once per process outside the Windows loader lock, BEFORE `ShooterGame.exe`'s
/// `WinMainCRTStartup` executes a single instruction.
pub(crate) fn init_loader_once() {
    static INIT: OnceLock<()> = OnceLock::new();
    if INIT.set(()).is_err() {
        return;
    }
    BOOT.get_or_init(Instant::now);
    unsafe { AddVectoredExceptionHandler(1, Some(on_payload_exception)) };

    let dir = exe_dir();
    let pdir = updater::payload_dir(&dir);
    let _ = std::fs::create_dir_all(&pdir);
    updater::cleanup_stale_runtime_copies(&pdir);

    let mut state = LoaderState::load(&pdir);
    let mut failure_reasons: Vec<String> = Vec::new();

    let pubkey = match verify::baked_pubkey() {
        Ok(k) => k,
        Err(e) => {
            let reason = format!("invalid baked public key: {e}");
            write_last_error(&pdir, &reason, &state);
            log(&format!("[ERROR] loader: {reason}; starting stock game (see ark-payload/last-error.json)"));
            diag_event("payload_none", &reason, "");
            return;
        }
    };
    log(&format!(
        "loader: v{LOADER_VERSION} attached ({:?}, highest=v{}, active=v{}, prev=v{}, pending_probe=v{})",
        exe(),
        state.highest_version,
        state.active_version,
        state.prev_version,
        state.pending_probe
    ));

    // A version kept after a close inside its probe is probed again on this launch.
    let mut reprobe = 0;
    if state.pending_probe > 0 && probe_verdict(&state) == ProbeVerdict::ProbeAgain {
        reprobe = state.pending_probe;
        log(&format!("loader: last launch closed inside payload v{reprobe}'s probe with no crash seen; keeping it and probing it again"));
        diag_event("payload_probe_retry", &format!("v{reprobe} closed inside its probe"), &format!("\"version\":{reprobe}"));
        state.probe_strikes += 1;
        state.pending_probe = 0;
        state.save(&pdir);
    } else if state.pending_probe > 0 {
        let bad = state.pending_probe;
        let fallback = if state.prev_version > 0 && state.prev_version != bad {
            state.prev_version
        } else {
            0
        };
        log(&format!("loader: previous launch crashed on payload v{bad}; rolling back to v{fallback}"));
        diag_event("payload_rollback", &format!("boot crash on v{bad}; rolling back to v{fallback}"), &format!("\"failed_version\":{bad},\"rollback_to\":{fallback}"));
        state.mark_failed(bad);
        state.pending_probe = 0;
        state.probe_crash = 0;
        state.probe_strikes = 0;
        state.active_version = fallback;
        if fallback == 0 {
            failure_reasons.push(format!("probe rollback of v{bad} to stock: no previous payload"));
        }
        state.save(&pdir);
        updater::report_status_async(
            dir.clone(),
            String::new(),
            LOADER_VERSION,
            fallback,
            String::new(),
            "rollback",
            format!("boot crash on v{bad}; rolled back to v{fallback}"),
        );
    }

    let mut remote_candidate: Option<VerifiedPayload> = None;
    if !updater::updates_enabled() {
        log("loader: using local verified release, automatic updates off");
        diag_event("payload_offline", "automatic updates off", &format!("\"active_version\":{}", state.active_version));
    } else {
        match updater::fetch_remote_payload(
            &pdir,
            &state,
            0,
            state.active_version,
            &pubkey,
            LOADER_VERSION,
            LOADER_ABI_V1,
            2_500,
            4_000,
        ) {
            FetchOutcome::Ready(v) => {
                if v.manifest.version > state.highest_version {
                    state.highest_version = v.manifest.version;
                    state.save(&pdir);
                }
                log(&format!(
                    "loader: verified remote payload v{} (sha256 {}, note={})",
                    v.manifest.version,
                    &v.manifest.sha256[..12],
                    v.manifest.note
                ));
                remote_candidate = Some(v);
            }
            FetchOutcome::UpToDate(v) => {
                log(&format!("loader: local payload v{v} is up to date"));
            }
            FetchOutcome::Offline(why) => {
                log(&format!("loader: offline/unreachable ({why}); falling back to last good local payload"));
                diag_event("payload_offline", &why, &format!("\"active_version\":{}", state.active_version));
            }
            FetchOutcome::Refused(why) => {
                failure_reasons.push(format!("remote payload refused: {why}"));
                log(&format!("loader: REFUSED remote payload: {why}; falling back to last good local payload"));
                diag_event("payload_refused", &why, &format!("\"active_version\":{}", state.active_version));
                updater::report_status_async(
                    dir.clone(),
                    String::new(),
                    LOADER_VERSION,
                    state.active_version,
                    String::new(),
                    "refused",
                    why,
                );
            }
        }
    }

    let mut candidates: Vec<VerifiedPayload> = Vec::new();
    if let Some(c) = remote_candidate {
        candidates.push(c);
    }
    for v in [state.active_version, state.prev_version, state.highest_version] {
        if v == 0 || state.is_failed(v) || candidates.iter().any(|c| c.manifest.version == v) {
            continue;
        }
        match updater::load_local_verified(&pdir, v, &pubkey, LOADER_VERSION, LOADER_ABI_V1) {
            Ok(local) => candidates.push(local),
            Err(why) => {
                failure_reasons.push(format!("local v{v} refused: {why}"));
                log(&format!("loader: REFUSED local cached payload v{v}: {why}"));
                diag_event("payload_refused", &format!("local v{v}: {why}"), &format!("\"version\":{v}"));
            }
        }
    }

    runtime().lock().unwrap().state = state.clone();

    let mut activated_any = false;
    for cand in candidates {
        let ver = cand.manifest.version;
        let prev = state.active_version;
        let needs_probe = ver != prev || ver == reprobe;
        if needs_probe {
            state.pending_probe = ver;
            state.save(&pdir);
            runtime().lock().unwrap().state = state.clone();
        }

        match load_and_activate_dll(&cand, false) {
            Ok(act) => {
                let tag = tag_str(&act.info);
                ACTIVE_VERSION.store(ver, Ordering::Release);
                crate::host_abi::start_probe_clock();
                PROBE_CONFIRMED.store(!needs_probe, Ordering::Release);
                if prev > 0 && prev != ver {
                    state.prev_version = prev;
                }
                state.active_version = ver;
                if ver > state.highest_version {
                    state.highest_version = ver;
                }
                state.save(&pdir);
                {
                    let mut rt = runtime().lock().unwrap();
                    rt.state = state.clone();
                    rt.active_payload = Some(cand.clone());
                    rt.active_deactivate = Some(act.deactivate);
                    rt.active_run_copy = Some(act.run_copy);
                    if state.prev_version > 0 && state.prev_version != ver {
                        rt.prev_payload = updater::load_local_verified(
                            &pdir,
                            state.prev_version,
                            &pubkey,
                            LOADER_VERSION,
                            LOADER_ABI_V1,
                        )
                        .ok();
                    }
                }
                log(&format!(
                    "loader: payload v{ver} active (sha256 {}, {} hooks, tag={tag})",
                    &cand.manifest.sha256[..12],
                    act.info.hooks_installed
                ));
                diag_event(
                    "payload_loaded",
                    &format!("payload v{ver} active ({tag})"),
                    &format!(
                        "\"version\":{ver},\"loader_version\":{LOADER_VERSION},\"sha256\":\"{}\",\"tag\":\"{}\",\"hooks\":{}",
                        &cand.manifest.sha256[..12],
                        json_escape(&tag),
                        act.info.hooks_installed
                    ),
                );
                updater::report_status_async(
                    dir.clone(),
                    String::new(),
                    LOADER_VERSION,
                    ver,
                    cand.manifest.sha256.clone(),
                    "boot",
                    tag,
                );
                clear_last_error(&pdir);
                activated_any = true;
                break;
            }
            Err(why) => {
                failure_reasons.push(format!("v{ver} failed activation/self-check: {why}"));
                log(&format!("loader: payload v{ver} failed activation/self-check ({why}); trying fallback"));
                diag_event("payload_rollback", &why, &format!("\"failed_version\":{ver}"));
                state.mark_failed(ver);
                state.pending_probe = 0;
                state.save(&pdir);
                updater::report_status_async(
                    dir.clone(),
                    String::new(),
                    LOADER_VERSION,
                    state.prev_version,
                    String::new(),
                    "rollback",
                    format!("v{ver} failed boot activation ({why})"),
                );
            }
        }
    }

    if !activated_any {
        state.pending_probe = 0;
        state.save(&pdir);
        let mut reason = if failure_reasons.is_empty() {
            "no verified payload available".to_string()
        } else {
            failure_reasons.join("; ")
        };
        reason.truncate(512);
        write_last_error(&pdir, &reason, &state);
        log(&format!("[ERROR] loader: {reason}; starting stock ARK cleanly (see ark-payload/last-error.json)"));
        diag_event("payload_none", &reason, "");
    }

    // `openark dev` live swaps: the client only (servers update through their own deploy).
    if exe() == Some(Exe::Client) {
        local_swap::start(&pdir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One version across OpenARK: `v0.1.1` encodes to payload code 1001
    /// (`ark-contracts` `version_code`: X*1_000_000 + Y*1_000 + Z). A PC whose loader
    /// state sits at legacy payload v17 must accept 1001 as an upgrade: it clears the
    /// monotonic floor (`highest_version.max(active).max(MIN_PAYLOAD_VERSION)`, enforced
    /// in `updater::fetch_remote_payload` via `verify_manifest`), is not failed, and is
    /// not the already-active version.
    #[test]
    fn legacy_v17_state_accepts_v0_1_1_code_1001_upgrade() {
        let state = LoaderState {
            highest_version: 17,
            active_version: 17,
            prev_version: 0,
            pending_probe: 0,
            failed_versions: vec![],
            probe_crash: 0,
            probe_strikes: 0,
        };
        let floor = state
            .highest_version
            .max(state.active_version)
            .max(updater::MIN_PAYLOAD_VERSION);
        let candidate: u64 = 1001; // v0.1.1
        assert!(candidate >= floor, "code 1001 must clear the legacy v17 floor");
        assert!(candidate > state.active_version, "1001 must read as an upgrade over active v17");
        assert!(!state.is_failed(candidate));
    }

    #[test]
    fn last_error_json_records_reason_and_versions_and_clears_on_activation() {
        let state = LoaderState {
            highest_version: 1018,
            active_version: 1015,
            prev_version: 1014,
            failed_versions: vec![1016, 1018],
            ..Default::default()
        };
        let json = last_error_json("local v1018 refused: bad sig \"x\"", &state);
        assert!(json.contains("\"reason\":\"local v1018 refused: bad sig \\\"x\\\"\""), "reason is JSON-escaped: {json}");
        assert!(json.contains("\"highest\":1018"), "{json}");
        assert!(json.contains("\"active\":1015"), "{json}");
        assert!(json.contains("\"prev\":1014"), "{json}");
        assert!(json.contains("\"failed\":[1016,1018]"), "{json}");

        let dir = std::env::temp_dir().join(format!("ark-loader-lasterr-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&dir).unwrap();
        write_last_error(&dir, "no verified payload available", &state);
        assert!(dir.join("last-error.json").is_file());
        clear_last_error(&dir);
        assert!(!dir.join("last-error.json").exists(), "successful activation removes the stale error file");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A player closing ARK inside a fresh payload's probe is not a crash (the accept rig and
    /// players closing right after a live update rolled back and blocked that version for good).
    #[test]
    fn a_close_inside_the_probe_is_probed_again_a_crash_rolls_back() {
        let closed = LoaderState { active_version: 1016, prev_version: 1015, pending_probe: 1016, ..Default::default() };
        assert_eq!(probe_verdict(&closed), ProbeVerdict::ProbeAgain);
        let crashed = LoaderState { probe_crash: 1016, ..closed.clone() };
        assert_eq!(probe_verdict(&crashed), ProbeVerdict::Rollback);
        // Unconfirmed again on the next launch, still with no witness: roll back anyway.
        let twice = LoaderState { probe_strikes: 1, ..closed.clone() };
        assert_eq!(probe_verdict(&twice), ProbeVerdict::Rollback);
        // A witness for another version does not count against this one.
        let other = LoaderState { probe_crash: 1015, ..closed };
        assert_eq!(probe_verdict(&other), ProbeVerdict::ProbeAgain);
    }
}
