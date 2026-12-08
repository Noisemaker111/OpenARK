//! Tiny, stable `d3d11.dll` loader installed once next to `ShooterGame.exe`.
//!
//! Responsibilities (rarely or never changing):
//! 1. Full 51-export proxy to System32 `d3d11.dll`.
//! 2. Process-wide Windows x64 hook registry (`hook_registry.rs`) so payload updates swap
//!    hook targets atomically between frames without restarting ARK.
//! 3. Ed25519-verified HTTPS-only updater (`verify.rs`, `updater.rs`) that fetches signed
//!    payloads from `https://gameservers.noisemakerjon.com`, enforces monotonic versions,
//!    falls back to the last good local copy when offline, hot-swaps on server join, and
//!    automatically rolls back any payload that crashes or fails its self-check.

use std::ffi::c_void;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use ark_loader_abi::{
    LOADER_ABI_V1, LOADER_VERSION, LoaderHostV1, PayloadActivateFn, PayloadDeactivateFn,
    PayloadInfoV1, PayloadSelfCheckFn, SYM_PAYLOAD_ACTIVATE, SYM_PAYLOAD_DEACTIVATE,
    SYM_PAYLOAD_SELF_CHECK, UPDATE_CHECKING, UPDATE_FAILED, UPDATE_IDLE, UPDATE_READY,
    UPDATE_SWAPPING,
};
use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, EXCEPTION_POINTERS, FlushInstructionCache,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, PAGE_READWRITE, VirtualProtect};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId};

mod d3d11_proxy;
pub mod hook_registry;
pub mod updater;
pub mod verify;

use updater::{FetchOutcome, LoaderState, VerifiedPayload};

// ---------------------------------------------------------------------------
// Process identity & logging
// ---------------------------------------------------------------------------

static BOOT: OnceLock<Instant> = OnceLock::new();
static LOG_LOCK: Mutex<()> = Mutex::new(());
static DIAG_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Exe {
    Client,
    Server,
}

fn exe() -> Option<Exe> {
    static E: OnceLock<Option<Exe>> = OnceLock::new();
    *E.get_or_init(|| {
        let mut buf = [0u16; 1024];
        let n = unsafe { GetModuleFileNameW(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) };
        let path = String::from_utf16_lossy(&buf[..n as usize]).to_ascii_lowercase();
        if path.ends_with("\\shootergame.exe") {
            Some(Exe::Client)
        } else if path.ends_with("\\shootergameserver.exe") {
            Some(Exe::Server)
        } else {
            None
        }
    })
}

fn exe_dir() -> PathBuf {
    let mut buf = [0u16; 1024];
    let n = unsafe { GetModuleFileNameW(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) };
    PathBuf::from(String::from_utf16_lossy(&buf[..n as usize]))
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn command_line() -> String {
    let cmd = unsafe { windows_sys::Win32::System::Environment::GetCommandLineW() };
    if cmd.is_null() {
        return String::new();
    }
    let len = (0..).take_while(|&i| unsafe { *cmd.add(i) } != 0).count();
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(cmd, len) })
}

fn has_switch(name: &str) -> bool {
    command_line().to_ascii_lowercase().split_whitespace().any(|a| a == name)
}

fn elapsed_ms() -> u64 {
    BOOT.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn log(line: &str) {
    let name = if exe() == Some(Exe::Server) { "ark-render-server.log" } else { "ark-render.log" };
    let ms = elapsed_ms();
    if let Ok(_g) = LOG_LOCK.try_lock() {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(exe_dir().join(name)) {
            let _ = writeln!(f, "[+{ms:>7}ms] {line}");
        }
    }
}

fn diag_event(kind: &str, msg: &str, extra_json: &str) {
    let ms = elapsed_ms();
    let tid = unsafe { GetCurrentThreadId() };
    let line = if extra_json.is_empty() {
        format!(
            "{{\"t_ms\":{ms},\"tid\":{tid},\"kind\":\"{}\",\"msg\":\"{}\"}}\n",
            verify::json_escape(kind),
            verify::json_escape(msg),
        )
    } else {
        format!(
            "{{\"t_ms\":{ms},\"tid\":{tid},\"kind\":\"{}\",\"msg\":\"{}\",{extra_json}}}\n",
            verify::json_escape(kind),
            verify::json_escape(msg),
        )
    };
    let name = if exe() == Some(Exe::Server) {
        "ark-render-server-diag.jsonl"
    } else {
        "ark-render-diag.jsonl"
    };
    if let Ok(_g) = DIAG_LOCK.try_lock() {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(exe_dir().join(name)) {
            let _ = f.write_all(line.as_bytes());
        }
    }
}

// ---------------------------------------------------------------------------
// Active payload state & between-frames hot-swap coordination
// ---------------------------------------------------------------------------

type EngineTickFn = unsafe extern "system" fn(*mut c_void, f32, bool);

static ORIG_ENGINE_TICK: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_ENGINE_TICK: AtomicUsize = AtomicUsize::new(0);
static ENGINE_TICK_HOOKED: AtomicBool = AtomicBool::new(false);
static ON_DEVICE_CB: AtomicUsize = AtomicUsize::new(0);

static ACTIVE_VERSION: AtomicU64 = AtomicU64::new(0);
static ACTIVE_GEN: AtomicU32 = AtomicU32::new(0);
static TICKS_SINCE_ACTIVATION: AtomicU64 = AtomicU64::new(0);
static PROBE_CONFIRMED: AtomicBool = AtomicBool::new(true);

/// Range `[base, base + size)` of the currently loaded payload DLL, for VEH crash attribution.
static ACTIVE_MODULE_BASE: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_MODULE_END: AtomicUsize = AtomicUsize::new(0);

static HAS_PENDING_SWAP: AtomicBool = AtomicBool::new(false);
static UPDATE_STATE: AtomicI32 = AtomicI32::new(UPDATE_IDLE);
static UPDATE_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
/// Highest payload version requested while an update check or swap was already in flight,
/// so a rapid v6 -> v7 -> v8 bump is never dropped.
static QUEUED_WANTED_VERSION: AtomicU64 = AtomicU64::new(0);

struct Runtime {
    state: LoaderState,
    active_payload: Option<VerifiedPayload>,
    active_deactivate: Option<PayloadDeactivateFn>,
    prev_payload: Option<VerifiedPayload>,
    staged_swap: Option<VerifiedPayload>,
    player_name: String,
    carryover_join: Option<String>,
}

static RUNTIME: OnceLock<Mutex<Runtime>> = OnceLock::new();

fn runtime() -> &'static Mutex<Runtime> {
    RUNTIME.get_or_init(|| {
        Mutex::new(Runtime {
            state: LoaderState::default(),
            active_payload: None,
            active_deactivate: None,
            prev_payload: None,
            staged_swap: None,
            player_name: String::new(),
            carryover_join: None,
        })
    })
}

fn read_image_size(hmod: usize) -> usize {
    if hmod == 0 {
        return 0;
    }
    unsafe {
        let pe = hmod + *((hmod + 0x3c) as *const u32) as usize;
        *((pe + 24 + 56) as *const u32) as usize
    }
}

/// First-chance VEH: if a fatal hardware exception fires inside the active payload DLL,
/// marks `pending_probe` on disk so the next launch automatically rolls back to the
/// previous good payload and reports the crash. Always returns CONTINUE_SEARCH.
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
    if base != 0 && pc >= base && pc < end {
        let ver = ACTIVE_VERSION.load(Ordering::Acquire);
        if ver > 0 {
            let pdir = updater::payload_dir(&exe_dir());
            if let Ok(mut rt) = runtime().try_lock() {
                rt.state.pending_probe = ver;
                rt.state.save(&pdir);
            }
        }
    }
    0 // EXCEPTION_CONTINUE_SEARCH
}

// ---------------------------------------------------------------------------
// Host C-ABI callbacks exported to every payload generation via LoaderHostV1
// ---------------------------------------------------------------------------

unsafe extern "C" fn host_hook_detour(
    addr: usize,
    expected: *const u8,
    expected_len: usize,
    replacement: usize,
    orig_slot: *const AtomicUsize,
) -> i32 {
    let slice = unsafe { std::slice::from_raw_parts(expected, expected_len) };
    match unsafe { hook_registry::hook_detour(addr, slice, replacement, orig_slot) } {
        Ok(_) => 0,
        Err(_) => -1,
    }
}

unsafe extern "C" fn host_hook_detour_rip(
    addr: usize,
    expected: *const u8,
    expected_len: usize,
    rip_disp_off: usize,
    rip_insn_end: usize,
    replacement: usize,
    orig_slot: *const AtomicUsize,
) -> i32 {
    let slice = unsafe { std::slice::from_raw_parts(expected, expected_len) };
    match unsafe { hook_registry::hook_detour_rip(addr, slice, rip_disp_off, rip_insn_end, replacement, orig_slot) } {
        Ok(_) => 0,
        Err(_) => -1,
    }
}

unsafe extern "C" fn host_hook_replace(
    addr: usize,
    expected: *const u8,
    expected_len: usize,
    replacement: usize,
) -> i32 {
    let slice = unsafe { std::slice::from_raw_parts(expected, expected_len) };
    match unsafe { hook_registry::hook_replace(addr, slice, replacement) } {
        Ok(()) => 0,
        Err(_) => -1,
    }
}

unsafe extern "C" fn host_hook_vtable(
    vt_addr: usize,
    max_slots: usize,
    orig_fn: usize,
    replacement: usize,
    orig_slot: *const AtomicUsize,
) -> i32 {
    match unsafe { hook_registry::hook_vtable(vt_addr, max_slots, orig_fn, replacement, orig_slot) } {
        Ok(()) => 0,
        Err(_) => -1,
    }
}

unsafe extern "C" fn host_hook_vtable_slot(
    vt_addr: usize,
    slot: usize,
    replacement: usize,
    orig_slot: *const AtomicUsize,
) -> i32 {
    match unsafe { hook_registry::hook_vtable_slot(vt_addr, slot, replacement, orig_slot) } {
        Ok(()) => 0,
        Err(_) => -1,
    }
}

unsafe extern "C" fn host_patch_bytes_once(
    addr: usize,
    expected: *const u8,
    expected_len: usize,
    replacement: *const u8,
    replacement_len: usize,
) -> i32 {
    let exp = unsafe { std::slice::from_raw_parts(expected, expected_len) };
    let rep = unsafe { std::slice::from_raw_parts(replacement, replacement_len) };
    match unsafe { hook_registry::patch_bytes_once(addr, exp, rep) } {
        Ok(()) => 0,
        Err(_) => -1,
    }
}

/// Loader-owned `UGameEngine::Tick` wrapper: runs the active payload's tick, confirms
/// boot/swap health after 5 ticks, and performs pending hot-swaps strictly between frames.
unsafe extern "system" fn host_engine_tick(engine: *mut c_void, dt: f32, idle: bool) {
    let cb = ACTIVE_ENGINE_TICK.load(Ordering::Acquire);
    if cb != 0 {
        let f: EngineTickFn = unsafe { std::mem::transmute(cb) };
        unsafe { f(engine, dt, idle) };
    } else {
        let orig = ORIG_ENGINE_TICK.load(Ordering::Acquire);
        if orig != 0 {
            let f: EngineTickFn = unsafe { std::mem::transmute(orig) };
            unsafe { f(engine, dt, idle) };
        }
    }

    // Confirm payload survived 5 frames -> clear crash-probe marker on disk.
    let ticks = TICKS_SINCE_ACTIVATION.fetch_add(1, Ordering::Relaxed) + 1;
    if ticks == 5 && !PROBE_CONFIRMED.swap(true, Ordering::AcqRel) {
        if let Ok(mut rt) = runtime().try_lock() {
            if rt.state.pending_probe != 0 {
                let confirmed = rt.state.pending_probe;
                rt.state.pending_probe = 0;
                rt.state.save(&updater::payload_dir(&exe_dir()));
                log(&format!("loader: payload v{confirmed} confirmed healthy after 5 frames"));
            }
        }
    }

    // Between frames: apply a verified staged payload hot-swap if one is waiting.
    if HAS_PENDING_SWAP.load(Ordering::Acquire) {
        perform_hotswap_between_frames();
    }
}

unsafe extern "C" fn host_register_engine_tick(
    vts: *const usize,
    vts_len: usize,
    orig_tick: usize,
    payload_tick: EngineTickFn,
    orig_slot: *const AtomicUsize,
) -> i32 {
    if !orig_slot.is_null() {
        unsafe { (*orig_slot).store(orig_tick, Ordering::Release) };
    }
    ORIG_ENGINE_TICK.store(orig_tick, Ordering::Release);
    ACTIVE_ENGINE_TICK.store(payload_tick as usize, Ordering::Release);

    if ENGINE_TICK_HOOKED.load(Ordering::Acquire) {
        return 0;
    }

    let vtables = unsafe { std::slice::from_raw_parts(vts, vts_len) };
    let mut patched = 0usize;
    for &vt in vtables {
        if vt == 0 {
            continue;
        }
        let Some(slot) = (0..512).find(|&i| unsafe { *((vt + i * 8) as *const usize) } == orig_tick) else {
            continue;
        };
        let entry = (vt + slot * 8) as *mut usize;
        let mut old = 0u32;
        if unsafe { VirtualProtect(entry as *const c_void, 8, PAGE_READWRITE, &mut old) } != 0 {
            unsafe {
                (*(entry as *const AtomicUsize)).store(host_engine_tick as EngineTickFn as usize, Ordering::Release);
                let mut _ign = 0u32;
                VirtualProtect(entry as *const c_void, 8, old, &mut _ign);
            }
            patched += 1;
        }
    }
    if patched > 0 {
        ENGINE_TICK_HOOKED.store(true, Ordering::Release);
        0
    } else {
        -1
    }
}

unsafe extern "C" fn host_register_on_device(cb: Option<unsafe extern "C" fn()>) {
    ON_DEVICE_CB.store(cb.map_or(0, |f| f as usize), Ordering::Release);
}

unsafe extern "C" fn host_request_update(wanted_version: u64) -> i32 {
    if has_switch("-arkoffline") {
        UPDATE_STATE.store(UPDATE_READY, Ordering::Release);
        return UPDATE_READY;
    }
    let cur = ACTIVE_VERSION.load(Ordering::Acquire);
    if wanted_version > 0 && cur >= wanted_version {
        UPDATE_STATE.store(UPDATE_READY, Ordering::Release);
        return UPDATE_READY;
    }
    if HAS_PENDING_SWAP.load(Ordering::Acquire) {
        if wanted_version > 0 {
            QUEUED_WANTED_VERSION.fetch_max(wanted_version, Ordering::AcqRel);
        }
        return UPDATE_SWAPPING;
    }
    if UPDATE_IN_FLIGHT.swap(true, Ordering::AcqRel) {
        if wanted_version > 0 {
            QUEUED_WANTED_VERSION.fetch_max(wanted_version, Ordering::AcqRel);
        }
        return UPDATE_STATE.load(Ordering::Acquire);
    }
    UPDATE_STATE.store(UPDATE_CHECKING, Ordering::Release);
    if std::thread::Builder::new()
        .name("ark-loader-update".into())
        .spawn(move || {
            let outcome = check_remote_for_hotswap(wanted_version);
            if outcome != UPDATE_SWAPPING {
                UPDATE_STATE.store(outcome, Ordering::Release);
            }
            UPDATE_IN_FLIGHT.store(false, Ordering::Release);
            if outcome != UPDATE_SWAPPING {
                let queued = QUEUED_WANTED_VERSION.swap(0, Ordering::AcqRel);
                let active = ACTIVE_VERSION.load(Ordering::Acquire);
                if queued > active {
                    unsafe { host_request_update(queued) };
                }
            }
        })
        .is_err()
    {
        UPDATE_STATE.store(UPDATE_FAILED, Ordering::Release);
        UPDATE_IN_FLIGHT.store(false, Ordering::Release);
        return UPDATE_FAILED;
    }
    UPDATE_CHECKING
}

unsafe extern "C" fn host_poll_update() -> i32 {
    if HAS_PENDING_SWAP.load(Ordering::Acquire) {
        return UPDATE_SWAPPING;
    }
    UPDATE_STATE.load(Ordering::Acquire)
}

unsafe extern "C" fn host_report_player_name(name_utf8: *const u8, name_len: usize) {
    if name_utf8.is_null() || name_len == 0 {
        return;
    }
    let s = String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(name_utf8, name_len.min(64)) }).into_owned();
    if let Ok(mut rt) = runtime().try_lock() {
        if rt.player_name != s {
            rt.player_name = s.clone();
            let ver = ACTIVE_VERSION.load(Ordering::Acquire);
            let sha = rt.active_payload.as_ref().map(|p| p.manifest.sha256.clone()).unwrap_or_default();
            updater::report_status_async(exe_dir(), s, LOADER_VERSION, ver, sha, "playing", String::new());
        }
    }
}

unsafe extern "C" fn host_set_carryover_join(data: *const u8, len: usize) {
    if data.is_null() || len == 0 {
        return;
    }
    let s = String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(data, len.min(512)) }).into_owned();
    if let Ok(mut rt) = runtime().lock() {
        rt.carryover_join = Some(s);
    }
}

unsafe extern "C" fn host_take_carryover_join(buf: *mut u8, cap: usize) -> usize {
    if buf.is_null() || cap == 0 {
        return 0;
    }
    let Ok(mut rt) = runtime().lock() else { return 0 };
    let Some(s) = rt.carryover_join.take() else { return 0 };
    let bytes = s.as_bytes();
    let n = bytes.len().min(cap);
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf, n) };
    n
}

unsafe extern "C" fn host_log(msg_utf8: *const u8, msg_len: usize) {
    if msg_utf8.is_null() || msg_len == 0 {
        return;
    }
    let s = String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(msg_utf8, msg_len.min(4096)) });
    log(&s);
}

unsafe extern "C" fn host_elapsed_ms() -> u64 {
    elapsed_ms()
}

fn make_host(version: u64, sha256: &str) -> &'static LoaderHostV1 {
    let mut sha_buf = [0u8; 65];
    let sb = sha256.as_bytes();
    let n = sb.len().min(64);
    sha_buf[..n].copy_from_slice(&sb[..n]);
    Box::leak(Box::new(LoaderHostV1 {
        abi_version: LOADER_ABI_V1,
        loader_version: LOADER_VERSION,
        payload_version: version,
        payload_sha256: sha_buf,
        _pad: [0; 7],
        hook_detour_fn: host_hook_detour,
        hook_detour_rip_fn: host_hook_detour_rip,
        hook_replace_fn: host_hook_replace,
        hook_vtable_fn: host_hook_vtable,
        hook_vtable_slot_fn: host_hook_vtable_slot,
        patch_bytes_once_fn: host_patch_bytes_once,
        register_engine_tick_fn: host_register_engine_tick,
        register_on_device_fn: host_register_on_device,
        request_update_fn: host_request_update,
        poll_update_fn: host_poll_update,
        report_player_name_fn: host_report_player_name,
        set_carryover_join_fn: host_set_carryover_join,
        take_carryover_join_fn: host_take_carryover_join,
        log_fn: host_log,
        elapsed_ms_fn: host_elapsed_ms,
    }))
}

fn tag_str(info: &PayloadInfoV1) -> String {
    let end = info.tag.iter().position(|&b| b == 0).unwrap_or(info.tag.len());
    String::from_utf8_lossy(&info.tag[..end]).into_owned()
}

// ---------------------------------------------------------------------------
// Payload loading, activation, self-check, hot-swap & automatic rollback
// ---------------------------------------------------------------------------

struct Activated {
    deactivate: PayloadDeactivateFn,
    info: PayloadInfoV1,
}

fn load_and_activate_dll(payload: &VerifiedPayload, is_hotswap: bool) -> Result<Activated, String> {
    let pdir = updater::payload_dir(&exe_dir());
    let generation = ACTIVE_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    let run_copy = pdir.join(format!("run-v{}-g{}-{}.dll", payload.manifest.version, generation, std::process::id()));
    std::fs::copy(&payload.dll_path, &run_copy).map_err(|e| format!("copy runtime dll: {e}"))?;

    let wide_path: Vec<u16> = run_copy
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let hmod = unsafe { LoadLibraryW(wide_path.as_ptr()) };
    if hmod.is_null() {
        let _ = std::fs::remove_file(&run_copy);
        return Err(format!("LoadLibraryW failed for {}", run_copy.display()));
    }
    let mod_base = hmod as usize;
    let mod_size = read_image_size(mod_base);
    ACTIVE_MODULE_BASE.store(mod_base, Ordering::Release);
    ACTIVE_MODULE_END.store(mod_base + mod_size, Ordering::Release);

    let act_p = unsafe { GetProcAddress(hmod, SYM_PAYLOAD_ACTIVATE.as_ptr()) }
        .ok_or_else(|| "missing ark_payload_activate_v1".to_string())?;
    let chk_p = unsafe { GetProcAddress(hmod, SYM_PAYLOAD_SELF_CHECK.as_ptr()) }
        .ok_or_else(|| "missing ark_payload_self_check_v1".to_string())?;
    let deact_p = unsafe { GetProcAddress(hmod, SYM_PAYLOAD_DEACTIVATE.as_ptr()) }
        .ok_or_else(|| "missing ark_payload_deactivate_v1".to_string())?;

    let activate: PayloadActivateFn = unsafe { std::mem::transmute(act_p) };
    let self_check: PayloadSelfCheckFn = unsafe { std::mem::transmute(chk_p) };
    let deactivate: PayloadDeactivateFn = unsafe { std::mem::transmute(deact_p) };

    let host = make_host(payload.manifest.version, &payload.manifest.sha256);
    let mut info = PayloadInfoV1::default();

    let rc = unsafe { activate(host, if is_hotswap { 1 } else { 0 }, &mut info) };
    if rc != 0 {
        unsafe { deactivate() };
        hook_registry::detach_all();
        return Err(format!("ark_payload_activate_v1 returned {rc}"));
    }

    let chk = unsafe { self_check(host) };
    if chk != 0 {
        unsafe { deactivate() };
        hook_registry::detach_all();
        return Err(format!("ark_payload_self_check_v1 failed ({chk})"));
    }

    Ok(Activated { deactivate, info })
}

fn check_remote_for_hotswap(wanted_version: u64) -> i32 {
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

fn perform_hotswap_between_frames() {
    if !HAS_PENDING_SWAP.swap(false, Ordering::AcqRel) {
        return;
    }
    let t0 = Instant::now();
    let pdir = updater::payload_dir(&exe_dir());
    let (candidate, old_payload, old_deactivate, player) = {
        let mut rt = runtime().lock().unwrap();
        let Some(cand) = rt.staged_swap.take() else {
            return;
        };
        (cand, rt.active_payload.clone(), rt.active_deactivate.take(), rt.player_name.clone())
    };
    let old_ver = old_payload.as_ref().map_or(0, |p| p.manifest.version);
    let new_ver = candidate.manifest.version;

    // 1. Cleanly deactivate the previous generation (preserves in-flight join in loader RAM).
    if let Some(deact) = old_deactivate {
        unsafe { deact() };
    }
    ACTIVE_ENGINE_TICK.store(0, Ordering::Release);
    ON_DEVICE_CB.store(0, Ordering::Release);
    hook_registry::detach_all();

    // 2. Write crash-probe marker before activating the new payload.
    {
        let mut rt = runtime().lock().unwrap();
        rt.state.pending_probe = new_ver;
        rt.state.save(&pdir);
    }

    match load_and_activate_dll(&candidate, true) {
        Ok(act) => {
            let swap_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let tag = tag_str(&act.info);
            ACTIVE_VERSION.store(new_ver, Ordering::Release);
            TICKS_SINCE_ACTIVATION.store(0, Ordering::Release);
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
            }
            let startup_note = if act.info.startup_only_skipped > 0 {
                "; startup-only renderer/allocator changes apply on next launch"
            } else {
                ""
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
                    verify::json_escape(&tag),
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
            UPDATE_STATE.store(UPDATE_READY, Ordering::Release);
            let queued = QUEUED_WANTED_VERSION.swap(0, Ordering::AcqRel);
            if queued > new_ver {
                unsafe { host_request_update(queued) };
            }
        }
        Err(why) => {
            log(&format!("loader: hot-swap to v{new_ver} FAILED ({why}); rolling back to v{old_ver}"));
            diag_event("payload_rollback", &why, &format!("\"failed_version\":{new_ver},\"rollback_to\":{old_ver}"));
            {
                let mut rt = runtime().lock().unwrap();
                rt.state.mark_failed(new_ver);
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
            if let Some(prev) = old_payload {
                if let Ok(act) = load_and_activate_dll(&prev, true) {
                    ACTIVE_VERSION.store(prev.manifest.version, Ordering::Release);
                    let mut rt = runtime().lock().unwrap();
                    rt.active_payload = Some(prev);
                    rt.active_deactivate = Some(act.deactivate);
                    log(&format!("loader: rollback to payload v{old_ver} succeeded"));
                }
            }
            UPDATE_STATE.store(UPDATE_FAILED, Ordering::Release);
        }
    }
}

/// Runs once per process outside the Windows loader lock, BEFORE `ShooterGame.exe`'s
/// `WinMainCRTStartup` executes a single instruction.
fn init_loader_once() {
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

    let pubkey = match verify::baked_pubkey() {
        Ok(k) => k,
        Err(e) => {
            log(&format!("loader: invalid baked public key ({e}); starting stock game"));
            return;
        }
    };

    let mut state = LoaderState::load(&pdir);
    log(&format!(
        "loader: v{LOADER_VERSION} attached ({:?}, highest=v{}, active=v{}, prev=v{}, pending_probe=v{})",
        exe(),
        state.highest_version,
        state.active_version,
        state.prev_version,
        state.pending_probe
    ));

    // Crash-across-boot rollback: previous launch died before surviving 5 frames.
    if state.pending_probe > 0 {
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
        state.active_version = fallback;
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

    // Check panel over HTTPS for a newer signed payload at launch (before map load).
    let mut remote_candidate: Option<VerifiedPayload> = None;
    if has_switch("-arkoffline") {
        log("loader: -arkoffline set; skipping remote check and using local verified payload");
        diag_event("payload_offline", "forced offline by -arkoffline", &format!("\"active_version\":{}", state.active_version));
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

    // Build ordered candidate list: [remote new, local active, local prev, highest verified local file].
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
                log(&format!("loader: REFUSED local cached payload v{v}: {why}"));
                diag_event("payload_refused", &format!("local v{v}: {why}"), &format!("\"version\":{v}"));
            }
        }
    }

    // Save initial state into runtime before attempting activation.
    {
        let mut rt = runtime().lock().unwrap();
        rt.state = state.clone();
    }

    let mut activated_any = false;
    for cand in candidates {
        let ver = cand.manifest.version;
        let prev = state.active_version;
        let needs_probe = ver != prev;
        if needs_probe {
            state.pending_probe = ver;
            state.save(&pdir);
            runtime().lock().unwrap().state = state.clone();
        }

        match load_and_activate_dll(&cand, false) {
            Ok(act) => {
                let tag = tag_str(&act.info);
                ACTIVE_VERSION.store(ver, Ordering::Release);
                TICKS_SINCE_ACTIVATION.store(0, Ordering::Release);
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
                        verify::json_escape(&tag),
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
                activated_any = true;
                break;
            }
            Err(why) => {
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
        log("loader: no verified payload available; starting stock ARK cleanly");
        diag_event("payload_none", "starting stock ARK without payload", "");
    }
}

// ---------------------------------------------------------------------------
// 1-shot PE AddressOfEntryPoint trampoline (runs outside Windows loader lock)
// ---------------------------------------------------------------------------

static ORIG_EP_ADDR: AtomicUsize = AtomicUsize::new(0);
static mut ORIG_EP_BYTES: [u8; 14] = [0u8; 14];

extern "system" fn loader_bootstrap() -> usize {
    let ep = ORIG_EP_ADDR.load(Ordering::Acquire);
    if ep != 0 {
        let mut old = 0u32;
        if unsafe { VirtualProtect(ep as *const c_void, 14, PAGE_EXECUTE_READWRITE, &mut old) } != 0 {
            unsafe {
                std::ptr::copy_nonoverlapping(std::ptr::addr_of!(ORIG_EP_BYTES) as *const u8, ep as *mut u8, 14);
                let mut _ign = 0u32;
                VirtualProtect(ep as *const c_void, 14, old, &mut _ign);
                FlushInstructionCache(GetCurrentProcess(), ep as *const c_void, 14);
            }
        }
    }
    init_loader_once();
    ep
}

#[unsafe(naked)]
unsafe extern "C" fn entry_trampoline() {
    core::arch::naked_asm!(
        "sub rsp, 0x48",
        "mov qword ptr [rsp + 0x20], rcx",
        "mov qword ptr [rsp + 0x28], rdx",
        "mov qword ptr [rsp + 0x30], r8",
        "mov qword ptr [rsp + 0x38], r9",
        "call {boot}",
        "mov rcx, qword ptr [rsp + 0x20]",
        "mov rdx, qword ptr [rsp + 0x28]",
        "mov r8,  qword ptr [rsp + 0x30]",
        "mov r9,  qword ptr [rsp + 0x38]",
        "add rsp, 0x48",
        "jmp rax",
        boot = sym loader_bootstrap,
    );
}

fn install_entry_trampoline() {
    let base = unsafe { GetModuleHandleW(std::ptr::null()) as usize };
    if base == 0 {
        return;
    }
    let pe_off = unsafe { *((base + 0x3c) as *const u32) as usize };
    let ep_rva = unsafe { *((base + pe_off + 24 + 16) as *const u32) as usize };
    if ep_rva == 0 {
        return;
    }
    let ep = base + ep_rva;
    let mut old = 0u32;
    if unsafe { VirtualProtect(ep as *const c_void, 14, PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
        return;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(ep as *const u8, std::ptr::addr_of_mut!(ORIG_EP_BYTES) as *mut u8, 14);
        ORIG_EP_ADDR.store(ep, Ordering::Release);
        let dst = ep as *mut u8;
        *dst = 0xff;
        *dst.add(1) = 0x25;
        std::ptr::write_unaligned(dst.add(2) as *mut u32, 0);
        std::ptr::write_unaligned(dst.add(6) as *mut u64, entry_trampoline as *const () as u64);
        let mut _ign = 0u32;
        VirtualProtect(ep as *const c_void, 14, old, &mut _ign);
        FlushInstructionCache(GetCurrentProcess(), ep as *const c_void, 14);
    }
}

// ---------------------------------------------------------------------------
// D3D11 entry points & DllMain
// ---------------------------------------------------------------------------

fn notify_on_device() {
    let cb = ON_DEVICE_CB.load(Ordering::Acquire);
    if cb != 0 {
        let f: unsafe extern "C" fn() = unsafe { std::mem::transmute(cb) };
        unsafe { f() };
    }
}

type CreateDevice = unsafe extern "system" fn(
    *mut c_void, i32, HMODULE, u32, *const i32, u32, u32, *mut *mut c_void, *mut i32, *mut *mut c_void,
) -> i32;
type CreateDeviceAndSwapChain = unsafe extern "system" fn(
    *mut c_void, i32, HMODULE, u32, *const i32, u32, u32, *const c_void, *mut *mut c_void,
    *mut *mut c_void, *mut i32, *mut *mut c_void,
) -> i32;

#[unsafe(no_mangle)]
pub unsafe extern "system" fn D3D11CreateDevice(
    adapter: *mut c_void, driver: i32, sw: HMODULE, flags: u32, levels: *const i32, n: u32, sdk: u32,
    dev: *mut *mut c_void, got: *mut i32, ctx: *mut *mut c_void,
) -> i32 {
    notify_on_device();
    unsafe { d3d11_proxy::real::<CreateDevice>("D3D11CreateDevice")(adapter, driver, sw, flags, levels, n, sdk, dev, got, ctx) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn D3D11CreateDeviceAndSwapChain(
    adapter: *mut c_void, driver: i32, sw: HMODULE, flags: u32, levels: *const i32, n: u32, sdk: u32,
    desc: *const c_void, chain: *mut *mut c_void, dev: *mut *mut c_void, got: *mut i32, ctx: *mut *mut c_void,
) -> i32 {
    notify_on_device();
    unsafe {
        d3d11_proxy::real::<CreateDeviceAndSwapChain>("D3D11CreateDeviceAndSwapChain")(
            adapter, driver, sw, flags, levels, n, sdk, desc, chain, dev, got, ctx,
        )
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn DllMain(_module: HMODULE, reason: u32, _reserved: *mut c_void) -> i32 {
    if reason == windows_sys::Win32::System::SystemServices::DLL_PROCESS_ATTACH {
        BOOT.get_or_init(Instant::now);
        if exe().is_some() {
            // Memory-only 14-byte entry trampoline under loader lock; payload download,
            // Ed25519 verification, and LoadLibraryW run right after DllMain finishes,
            // strictly before WinMainCRTStartup.
            install_entry_trampoline();
        }
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_update_handles_current_or_newer_and_queues_higher_versions_during_swap() {
        // Save/reset globals so this test stays deterministic.
        ACTIVE_VERSION.store(7, Ordering::Release);
        HAS_PENDING_SWAP.store(false, Ordering::Release);
        UPDATE_IN_FLIGHT.store(false, Ordering::Release);
        UPDATE_STATE.store(UPDATE_IDLE, Ordering::Release);
        QUEUED_WANTED_VERSION.store(0, Ordering::Release);

        // Already on wanted version or newer -> immediate UPDATE_READY, no background fetch.
        assert_eq!(unsafe { host_request_update(7) }, UPDATE_READY);
        assert_eq!(unsafe { host_request_update(6) }, UPDATE_READY);
        assert!(!UPDATE_IN_FLIGHT.load(Ordering::Acquire));

        // While a swap (v7 -> v8) is pending between frames, requesting v9 queues v9 instead of dropping it.
        HAS_PENDING_SWAP.store(true, Ordering::Release);
        UPDATE_STATE.store(UPDATE_SWAPPING, Ordering::Release);
        assert_eq!(unsafe { host_request_update(8) }, UPDATE_SWAPPING);
        assert_eq!(unsafe { host_request_update(9) }, UPDATE_SWAPPING);
        assert_eq!(QUEUED_WANTED_VERSION.load(Ordering::Acquire), 9);

        // While a download is in flight, requesting an even higher version keeps the max.
        HAS_PENDING_SWAP.store(false, Ordering::Release);
        UPDATE_IN_FLIGHT.store(true, Ordering::Release);
        UPDATE_STATE.store(UPDATE_CHECKING, Ordering::Release);
        assert_eq!(unsafe { host_request_update(11) }, UPDATE_CHECKING);
        assert_eq!(unsafe { host_request_update(10) }, UPDATE_CHECKING);
        assert_eq!(QUEUED_WANTED_VERSION.load(Ordering::Acquire), 11);

        // Clean up static state.
        UPDATE_IN_FLIGHT.store(false, Ordering::Release);
        UPDATE_STATE.store(UPDATE_IDLE, Ordering::Release);
        QUEUED_WANTED_VERSION.store(0, Ordering::Release);
        ACTIVE_VERSION.store(0, Ordering::Release);
    }
}
