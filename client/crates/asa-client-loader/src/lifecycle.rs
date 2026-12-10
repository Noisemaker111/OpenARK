// lifecycle.rs — Shadow-copy client payload loader, 500 ms mtime/hash hot-reload watcher,
// and ClientHostApi wiring for live in-world zero-restart hot-reloads of `asa_client_payload.dll`.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

use crate::host_abi::{
    CLIENT_HOST_ABI_VERSION, ClientHostApi, ClientPayloadAttachFn, ClientPayloadDetachFn,
    VucasProbeSizeFn, VucasReadAtFn,
};
use crate::win32::{
    FreeLibrary, GetCurrentThreadId, GetModuleHandleW, GetProcAddress, HMODULE, LoadLibraryW,
};
use crate::{exe_dir, hook_registry, log, version_proxy, vucas_bridge};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
    pub len: u64,
    pub mtime_nanos: u128,
    pub fnv1a_64: u64,
}

/// Read `(size, mtime_nanos)` without reading file contents (fast idle poll).
pub fn file_meta_key(path: &Path) -> Option<(u64, u128)> {
    let meta = std::fs::metadata(path).ok()?;
    let len = meta.len();
    if len == 0 {
        return None;
    }
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some((len, mtime_nanos))
}

/// Compute `(len, mtime_nanos, fnv1a_64)` fingerprint for hot-reload change detection.
pub fn compute_file_stamp(path: &Path) -> Option<FileStamp> {
    let (len, mtime_nanos) = file_meta_key(path)?;
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() as u64 != len {
        return None;
    }
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in &bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    Some(FileStamp {
        len,
        mtime_nanos,
        fnv1a_64: h,
    })
}

struct LoadedClientPayload {
    hmod: HMODULE,
    detach: Option<ClientPayloadDetachFn>,
    shadow_path: PathBuf,
    generation: u32,
}
unsafe impl Send for LoadedClientPayload {}

static ACTIVE_PAYLOAD: Mutex<Option<LoadedClientPayload>> = Mutex::new(None);
static NEXT_GEN: AtomicU32 = AtomicU32::new(1);
static CURRENT_GEN: AtomicU32 = AtomicU32::new(0);
static HOST_API_STORE: Mutex<Option<Box<ClientHostApi>>> = Mutex::new(None);

extern "C" fn host_log(ptr: *const u8, len: usize) {
    if ptr.is_null() || len == 0 {
        return;
    }
    let s = unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(ptr, len)) };
    log(s);
}

unsafe extern "C" fn host_hook_detour(
    addr: usize,
    expected_ptr: *const u8,
    expected_len: usize,
    replacement: usize,
    orig_slot: *const AtomicUsize,
) -> i32 {
    if expected_ptr.is_null() {
        return -1;
    }
    let exp = unsafe { std::slice::from_raw_parts(expected_ptr, expected_len) };
    match unsafe { hook_registry::hook_detour(addr, exp, replacement, orig_slot) } {
        Ok(_) => 0,
        Err(e) => {
            log(&format!("client hook_detour(0x{addr:X}) failed: {e}"));
            -2
        }
    }
}

unsafe extern "C" fn host_hook_detour_rip(
    addr: usize,
    expected_ptr: *const u8,
    expected_len: usize,
    rip_disp_off: usize,
    rip_insn_end: usize,
    replacement: usize,
    orig_slot: *const AtomicUsize,
) -> i32 {
    if expected_ptr.is_null() {
        return -1;
    }
    let exp = unsafe { std::slice::from_raw_parts(expected_ptr, expected_len) };
    match unsafe {
        hook_registry::hook_detour_rip(
            addr,
            exp,
            rip_disp_off,
            rip_insn_end,
            replacement,
            orig_slot,
        )
    } {
        Ok(_) => 0,
        Err(e) => {
            log(&format!("client hook_detour_rip(0x{addr:X}) failed: {e}"));
            -2
        }
    }
}

unsafe extern "C" fn host_patch_bytes_once(
    addr: usize,
    expected_ptr: *const u8,
    expected_len: usize,
    repl_ptr: *const u8,
    repl_len: usize,
) -> i32 {
    if expected_ptr.is_null() || repl_ptr.is_null() {
        return -1;
    }
    let exp = unsafe { std::slice::from_raw_parts(expected_ptr, expected_len) };
    let rep = unsafe { std::slice::from_raw_parts(repl_ptr, repl_len) };
    match unsafe { hook_registry::patch_bytes_once(addr, exp, rep) } {
        Ok(()) => 0,
        Err(e) => {
            log(&format!("client patch_bytes_once(0x{addr:X}) failed: {e}"));
            -2
        }
    }
}

extern "C" fn host_detach_all() -> usize {
    hook_registry::detach_all()
}

unsafe extern "C" fn host_set_vucas_reader(
    ctx: *mut c_void,
    read_at: Option<VucasReadAtFn>,
    probe_size: Option<VucasProbeSizeFn>,
) {
    vucas_bridge::bridge().set_reader(ctx, read_at, probe_size);
}

extern "C" fn host_vucas_open_handle_count() -> usize {
    vucas_bridge::bridge().open_handle_count()
}

extern "C" fn host_vucas_hooked_slots() -> usize {
    vucas_bridge::hooked_slots()
}

fn build_host_api_ptr(generation: u32) -> *const ClientHostApi {
    let exe_base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
    let main_tid = unsafe { GetCurrentThreadId() };
    let mut guard = HOST_API_STORE.lock().unwrap();
    let boxed = guard.get_or_insert_with(|| {
        Box::new(ClientHostApi {
            abi_version: CLIENT_HOST_ABI_VERSION,
            generation,
            exe_base,
            main_tid,
            _pad: 0,
            log: host_log,
            hook_detour: host_hook_detour,
            hook_detour_rip: host_hook_detour_rip,
            patch_bytes_once: host_patch_bytes_once,
            detach_all: host_detach_all,
            set_vucas_reader: host_set_vucas_reader,
            vucas_open_handle_count: host_vucas_open_handle_count,
            vucas_hooked_slots: host_vucas_hooked_slots,
        })
    });
    boxed.generation = generation;
    boxed.exe_base = exe_base;
    (&**boxed) as *const ClientHostApi
}

/// Resolve the client payload DLL path: `ASA_CLIENT_PAYLOAD_PATH` -> `<exe_dir>\asa_client_payload.dll` -> `<exe_dir>\asa_client_prof.dll`.
pub fn resolve_default_payload_path() -> PathBuf {
    if let Ok(p) = std::env::var("ASA_CLIENT_PAYLOAD_PATH") {
        if !p.trim().is_empty() {
            return PathBuf::from(p.trim());
        }
    }
    let dir = exe_dir();
    let preferred = dir.join("asa_client_payload.dll");
    if preferred.exists() {
        return preferred;
    }
    let fallback = dir.join("asa_client_prof.dll");
    if fallback.exists() {
        return fallback;
    }
    preferred
}

pub fn cleanup_stale_shadow_dlls(dir: &Path) {
    if let Ok(rd) = std::fs::read_dir(dir) {
        for ent in rd.flatten() {
            let name = ent.file_name().to_string_lossy().into_owned();
            if name.starts_with("asa_client_payload.active.") && name.ends_with(".dll") {
                let _ = std::fs::remove_file(ent.path());
            }
        }
    }
}

fn shadow_copy_dir_for(src: &Path) -> PathBuf {
    src.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

/// Load or hot-swap a client payload DLL from `src` via a versioned shadow copy (`asa_client_payload.active.<pid>.<N>.dll`).
/// Preserves all open `virtual_ucas` handles and file cursors seamlessly across the swap!
pub fn load_or_swap_payload_from(src: &Path) -> Result<u32, String> {
    if !src.exists() {
        return Err(format!("client payload not found at {}", src.display()));
    }
    let generation = NEXT_GEN.fetch_add(1, Ordering::AcqRel);
    let pid = std::process::id();
    let primary_dir = shadow_copy_dir_for(src);
    let primary_shadow = primary_dir.join(format!("asa_client_payload.active.{pid}.{generation}.dll"));
    let shadow = match std::fs::copy(src, &primary_shadow) {
        Ok(_) => primary_shadow,
        Err(_) => {
            let fallback = std::env::temp_dir()
                .join(format!("asa_client_payload.active.{pid}.{generation}.dll"));
            std::fs::copy(src, &fallback)
                .map_err(|e| format!("copy {} -> {}: {e}", src.display(), fallback.display()))?;
            fallback
        }
    };

    let wide: Vec<u16> = shadow
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let hmod = unsafe { LoadLibraryW(wide.as_ptr()) };
    if hmod.is_null() {
        let _ = std::fs::remove_file(&shadow);
        return Err(format!("LoadLibraryW({}) failed", shadow.display()));
    }

    let attach_ptr = unsafe {
        let p = GetProcAddress(hmod, b"asa_payload_attach\0".as_ptr());
        if !p.is_null() {
            p
        } else {
            GetProcAddress(hmod, b"asa_client_payload_attach\0".as_ptr())
        }
    };
    if attach_ptr.is_null() {
        unsafe { FreeLibrary(hmod) };
        let _ = std::fs::remove_file(&shadow);
        return Err("asa_payload_attach export missing".into());
    }
    let detach_ptr = unsafe {
        let p = GetProcAddress(hmod, b"asa_payload_detach\0".as_ptr());
        if !p.is_null() {
            p
        } else {
            GetProcAddress(hmod, b"asa_client_payload_detach\0".as_ptr())
        }
    };
    let attach_fn: ClientPayloadAttachFn = unsafe { std::mem::transmute(attach_ptr) };
    let detach_fn: Option<ClientPayloadDetachFn> = if detach_ptr.is_null() {
        None
    } else {
        Some(unsafe { std::mem::transmute(detach_ptr) })
    };

    // Pause incoming virtual_ucas I/O and drain all in-flight reads while keeping EVERY open handle alive!
    vucas_bridge::bridge().begin_swap();

    let mut guard = ACTIVE_PAYLOAD.lock().unwrap();
    if let Some(prev) = guard.take() {
        if let Some(df) = prev.detach {
            let _ = unsafe { df() };
        }
        let detached = hook_registry::detach_all();
        log(&format!(
            "client hot-swap detached gen {} ({detached} loader hooks, {} open vucas handles preserved)",
            prev.generation,
            vucas_bridge::bridge().open_handle_count()
        ));
        unsafe { FreeLibrary(prev.hmod) };
        let _ = std::fs::remove_file(&prev.shadow_path);
    }

    let host_ptr = build_host_api_ptr(generation);
    let rc = unsafe { attach_fn(host_ptr) };
    if rc != 0 {
        let detached = hook_registry::detach_all();
        vucas_bridge::bridge().set_reader(std::ptr::null_mut(), None, None);
        vucas_bridge::bridge().end_swap();
        log(&format!(
            "asa_payload_attach gen {generation} failed rc={rc} (detached {detached} hooks)"
        ));
        unsafe { FreeLibrary(hmod) };
        let _ = std::fs::remove_file(&shadow);
        return Err(format!("asa_payload_attach returned {rc}"));
    }

    *guard = Some(LoadedClientPayload {
        hmod,
        detach: detach_fn,
        shadow_path: shadow.clone(),
        generation,
    });
    CURRENT_GEN.store(generation, Ordering::Release);
    drop(guard);

    vucas_bridge::bridge().end_swap();
    log(&format!(
        "asa_client_payload gen {generation} active from {}",
        shadow.display()
    ));
    Ok(generation)
}

pub fn load_or_swap_payload() -> Result<u32, String> {
    let src = resolve_default_payload_path();
    load_or_swap_payload_from(&src)
}

pub fn unload_payload() -> bool {
    vucas_bridge::bridge().begin_swap();
    let mut guard = ACTIVE_PAYLOAD.lock().unwrap();
    let prev = guard.take();
    if let Some(p) = prev {
        if let Some(df) = p.detach {
            let _ = unsafe { df() };
        }
        let _ = hook_registry::detach_all();
        unsafe { FreeLibrary(p.hmod) };
        let _ = std::fs::remove_file(&p.shadow_path);
        CURRENT_GEN.store(0, Ordering::Release);
        drop(guard);
        vucas_bridge::bridge().end_swap();
        true
    } else {
        drop(guard);
        vucas_bridge::bridge().end_swap();
        false
    }
}

pub fn current_generation() -> u32 {
    CURRENT_GEN.load(Ordering::Acquire)
}

/// Handle to a running background file-watcher thread (stops cleanly on drop for deterministic tests).
pub struct PayloadWatcherHandle {
    stop: std::sync::Arc<AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl PayloadWatcherHandle {
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for PayloadWatcherHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

/// Spawn a lightweight watcher thread polling `payload_path` mtime/hash + sidecar `.reload` trigger.
pub fn spawn_payload_watcher(payload_path: PathBuf, poll_ms: u64) -> PayloadWatcherHandle {
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let stop_bg = stop.clone();
    let trigger_path = payload_path.with_extension("reload");
    let poll = Duration::from_millis(poll_ms.clamp(10, 5000));

    let join = std::thread::Builder::new()
        .name("asa-client-hotswap-watch".into())
        .spawn(move || {
            let mut last_stamp = compute_file_stamp(&payload_path);
            let mut last_meta = file_meta_key(&payload_path);
            while !stop_bg.load(Ordering::Acquire) {
                std::thread::sleep(poll);
                if stop_bg.load(Ordering::Acquire) {
                    break;
                }
                let triggered = trigger_path.exists();
                let cur_meta = file_meta_key(&payload_path);
                if !triggered && cur_meta == last_meta {
                    continue;
                }
                if triggered {
                    let _ = std::fs::remove_file(&trigger_path);
                }
                // Brief stability wait so an in-progress non-atomic copy finishes before reading.
                std::thread::sleep(Duration::from_millis(20));
                let cur_stamp = compute_file_stamp(&payload_path);
                let changed = triggered || (cur_stamp.is_some() && cur_stamp != last_stamp);
                if changed {
                    match load_or_swap_payload_from(&payload_path) {
                        Ok(generation) => {
                            last_stamp = cur_stamp;
                            last_meta = file_meta_key(&payload_path);
                            log(&format!("client hot-swap watcher loaded gen {generation}"));
                        }
                        Err(e) => {
                            log(&format!("client hot-swap watcher error: {e}"));
                        }
                    }
                } else {
                    last_meta = cur_meta;
                }
            }
        })
        .ok();

    PayloadWatcherHandle { stop, join }
}

pub fn init_loader_once() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        version_proxy::warm_version_exports();
        let mem_patches = crate::mem_fixes::mem_patches_applied();
        // Publish pre-boot patch count outside DllMain loader lock so payload & telemetry see the true count (e.g. 15).
        unsafe {
            std::env::set_var("ASA_LOADER_MEM_PATCHES", mem_patches.to_string());
        }
        // Initialize read-only in-process `MapViewOfFile` local CAS fast-path outside DllMain loader lock.
        let local_cas_ok = vucas_bridge::bridge().init_local_cas_from_env();
        let dir = exe_dir();
        cleanup_stale_shadow_dlls(&dir);
        let payload_path = resolve_default_payload_path();
        log(&format!(
            "asa-client-loader bootstrap: payload={} vucas_slots={} mem_patches={} local_cas={}",
            payload_path.display(),
            vucas_bridge::hooked_slots(),
            mem_patches,
            local_cas_ok
        ));
        if let Err(e) = load_or_swap_payload_from(&payload_path) {
            log(&format!("initial client payload load skipped/error: {e}"));
        }
        // Hot-reload watcher runs by default (500 ms poll); disable only if `ASA_HOTSWAP_WATCH=0`.
        let watch_enabled = !matches!(
            std::env::var("ASA_HOTSWAP_WATCH").ok().as_deref(),
            Some("0" | "false" | "FALSE" | "off" | "OFF")
        );
        if watch_enabled {
            let poll_ms = std::env::var("ASA_HOTSWAP_POLL_MS")
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .unwrap_or(500);
            let watcher = spawn_payload_watcher(payload_path, poll_ms);
            // Keep watcher alive for the lifetime of the game process.
            std::mem::forget(watcher);
        }
    });
}
