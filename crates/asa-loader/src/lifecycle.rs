// lifecycle.rs — Outside-loader-lock bootstrap, HostApi export table, shadow-copy payload loader,
// automatic 500 ms mtime/hash hot-swap watcher, and process-persistent server state store across reloads.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

use asa_abi::{FnRange, HostApi, PayloadInitFn, PayloadShutdownFn, ABI_VERSION};

use crate::win32::{
    FreeLibrary, GetCurrentThreadId, GetModuleHandleW, GetProcAddress, LoadLibraryW, HMODULE,
};
use crate::{diag_event, exe_dir, hook_registry, log, veh, version_proxy};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
    pub len: u64,
    pub mtime_nanos: u128,
    pub fnv1a_64: u64,
}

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

struct LoadedPayload {
    hmod: HMODULE,
    shutdown: Option<PayloadShutdownFn>,
    shadow_path: PathBuf,
    gen: u32,
}
unsafe impl Send for LoadedPayload {}

static HOST_API: OnceLock<HostApi> = OnceLock::new();
static ACTIVE_PAYLOAD: Mutex<Option<LoadedPayload>> = Mutex::new(None);
static NEXT_GEN: AtomicU32 = AtomicU32::new(1);
static CURRENT_GEN: AtomicU32 = AtomicU32::new(0);
static PERSISTENT_STATE: Mutex<Option<HashMap<String, Vec<u8>>>> = Mutex::new(None);

/// Store a named persistent state blob inside `asa-loader` so server handles (`LandscapeGrid` cell cache,
/// active player session controllers, etc.) survive `asa_payload.dll` hot-reloads seamlessly!
pub fn persist_put(key: &str, value: &[u8]) {
    if let Ok(mut g) = PERSISTENT_STATE.lock() {
        g.get_or_insert_with(HashMap::new)
            .insert(key.to_string(), value.to_vec());
    }
}

pub fn persist_get(key: &str) -> Option<Vec<u8>> {
    PERSISTENT_STATE
        .lock()
        .ok()
        .and_then(|g| g.as_ref().and_then(|m| m.get(key).cloned()))
}

pub fn current_generation() -> u32 {
    CURRENT_GEN.load(Ordering::Acquire)
}

extern "C" fn host_log(ptr: *const u8, len: usize) {
    if ptr.is_null() || len == 0 {
        return;
    }
    let s = unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(ptr, len)) };
    log(s);
}

extern "C" fn host_diag_event(
    kind_ptr: *const u8,
    kind_len: usize,
    msg_ptr: *const u8,
    msg_len: usize,
    extra_ptr: *const u8,
    extra_len: usize,
) {
    let kind = if kind_ptr.is_null() || kind_len == 0 {
        ""
    } else {
        unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(kind_ptr, kind_len)) }
    };
    let msg = if msg_ptr.is_null() || msg_len == 0 {
        ""
    } else {
        unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(msg_ptr, msg_len)) }
    };
    let extra = if extra_ptr.is_null() || extra_len == 0 {
        ""
    } else {
        unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(extra_ptr, extra_len)) }
    };
    diag_event(kind, msg, extra);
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
            log(&format!("hook_detour(0x{addr:X}) failed: {e}"));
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
        hook_registry::hook_detour_rip(addr, exp, rip_disp_off, rip_insn_end, replacement, orig_slot)
    } {
        Ok(_) => 0,
        Err(e) => {
            log(&format!("hook_detour_rip(0x{addr:X}) failed: {e}"));
            -2
        }
    }
}

unsafe extern "C" fn host_hook_replace(
    addr: usize,
    expected_ptr: *const u8,
    expected_len: usize,
    replacement: usize,
) -> i32 {
    if expected_ptr.is_null() {
        return -1;
    }
    let exp = unsafe { std::slice::from_raw_parts(expected_ptr, expected_len) };
    match unsafe { hook_registry::hook_replace(addr, exp, replacement) } {
        Ok(()) => 0,
        Err(e) => {
            log(&format!("hook_replace(0x{addr:X}) failed: {e}"));
            -2
        }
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
        Err(e) => {
            log(&format!("hook_vtable(0x{vt_addr:X}) failed: {e}"));
            -2
        }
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
        Err(e) => {
            log(&format!("hook_vtable_slot(0x{vt_addr:X}, {slot}) failed: {e}"));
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
            log(&format!("patch_bytes_once(0x{addr:X}) failed: {e}"));
            -2
        }
    }
}

extern "C" fn host_detach_all() -> usize {
    hook_registry::detach_all()
}

extern "C" fn host_resolve_rva_fn(rva: u32) -> FnRange {
    veh::resolve_rva_fn(rva)
}

fn read_pe_meta(exe_base: usize) -> (u32, u32) {
    if exe_base == 0 {
        return (0, 0);
    }
    unsafe {
        let pe_off = *((exe_base + 0x3c) as *const u32) as usize;
        let coff = exe_base + pe_off + 4;
        let ts = *((coff + 4) as *const u32);
        let opt = coff + 20;
        let size_of_image = *((opt + 56) as *const u32);
        (size_of_image, ts)
    }
}

fn build_host_api() -> &'static HostApi {
    HOST_API.get_or_init(|| {
        let exe_base = unsafe { GetModuleHandleW(std::ptr::null()) as usize };
        let (exe_size, exe_timestamp) = read_pe_meta(exe_base);
        let main_tid = unsafe { GetCurrentThreadId() };
        HostApi {
            abi_version: ABI_VERSION,
            exe_size,
            exe_timestamp,
            _pad: 0,
            exe_base,
            main_tid,
            _pad2: 0,
            log: host_log,
            diag_event: host_diag_event,
            hook_detour: host_hook_detour,
            hook_detour_rip: host_hook_detour_rip,
            hook_replace: host_hook_replace,
            hook_vtable: host_hook_vtable,
            hook_vtable_slot: host_hook_vtable_slot,
            patch_bytes_once: host_patch_bytes_once,
            detach_all: host_detach_all,
            resolve_rva_fn: host_resolve_rva_fn,
        }
    })
}

pub fn resolve_default_payload_path() -> PathBuf {
    let dir = exe_dir();
    std::env::var("ASA_PAYLOAD_PATH")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| dir.join("asa_payload.dll"))
}

fn cleanup_stale_shadow_dlls(dir: &Path) {
    if let Ok(rd) = std::fs::read_dir(dir) {
        for ent in rd.flatten() {
            let name = ent.file_name().to_string_lossy().into_owned();
            if name.starts_with("asa_payload.live.") && name.ends_with(".dll") {
                let _ = std::fs::remove_file(ent.path());
            }
        }
    }
}

pub fn load_or_swap_payload_from(src: &Path) -> Result<u32, String> {
    if !src.exists() {
        return Err(format!("payload not found at {}", src.display()));
    }
    let gen = NEXT_GEN.fetch_add(1, Ordering::AcqRel);
    let pid = std::process::id();
    let shadow_dir = src
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(exe_dir);
    let primary_shadow = shadow_dir.join(format!("asa_payload.live.{pid}.{gen}.dll"));
    let shadow = match std::fs::copy(src, &primary_shadow) {
        Ok(_) => primary_shadow,
        Err(_) => {
            let fallback = std::env::temp_dir().join(format!("asa_payload.live.{pid}.{gen}.dll"));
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

    let init_ptr = unsafe {
        let p = GetProcAddress(hmod, b"asa_payload_init\0".as_ptr());
        if !p.is_null() {
            p
        } else {
            GetProcAddress(hmod, b"asa_payload_attach\0".as_ptr())
        }
    };
    if init_ptr.is_null() {
        unsafe { FreeLibrary(hmod) };
        let _ = std::fs::remove_file(&shadow);
        return Err("asa_payload_init / asa_payload_attach export missing".into());
    }
    let shutdown_ptr = unsafe {
        let p = GetProcAddress(hmod, b"asa_payload_shutdown\0".as_ptr());
        if !p.is_null() {
            p
        } else {
            GetProcAddress(hmod, b"asa_payload_detach\0".as_ptr())
        }
    };
    let init_fn: PayloadInitFn = unsafe { std::mem::transmute(init_ptr) };
    let shutdown_fn: Option<PayloadShutdownFn> = if shutdown_ptr.is_null() {
        None
    } else {
        Some(unsafe { std::mem::transmute(shutdown_ptr) })
    };

    // Detach previous payload atomically before initializing new generation (preserving loader persistent state).
    let mut guard = ACTIVE_PAYLOAD.lock().unwrap();
    if let Some(prev) = guard.take() {
        let detached = hook_registry::detach_all();
        log(&format!("hot-swap detached {detached} hooks from gen {}", prev.gen));
        if let Some(sd) = prev.shutdown {
            let _ = unsafe { sd() };
        }
        unsafe { FreeLibrary(prev.hmod) };
        let _ = std::fs::remove_file(&prev.shadow_path);
    }

    let host = build_host_api();
    let rc = unsafe { init_fn(host as *const HostApi) };
    if rc != 0 {
        let detached = hook_registry::detach_all();
        log(&format!(
            "asa_payload_init gen {gen} failed rc={rc} (detached {detached} hooks)"
        ));
        unsafe { FreeLibrary(hmod) };
        let _ = std::fs::remove_file(&shadow);
        return Err(format!("asa_payload_init returned {rc}"));
    }

    *guard = Some(LoadedPayload {
        hmod,
        shutdown: shutdown_fn,
        shadow_path: shadow.clone(),
        gen,
    });
    CURRENT_GEN.store(gen, Ordering::Release);
    log(&format!("asa_payload gen {gen} active from {}", shadow.display()));
    diag_event("payload_loaded", "ok", &format!("\"gen\":{gen}"));
    Ok(gen)
}

pub fn load_or_swap_payload() -> Result<u32, String> {
    let src = resolve_default_payload_path();
    load_or_swap_payload_from(&src)
}

pub fn shutdown_payload() -> bool {
    let mut guard = ACTIVE_PAYLOAD.lock().unwrap();
    if let Some(prev) = guard.take() {
        let _ = hook_registry::detach_all();
        if let Some(sd) = prev.shutdown {
            let _ = unsafe { sd() };
        }
        unsafe { FreeLibrary(prev.hmod) };
        let _ = std::fs::remove_file(&prev.shadow_path);
        CURRENT_GEN.store(0, Ordering::Release);
        true
    } else {
        false
    }
}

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

/// Spawn a lightweight background thread watching `payload_path` mtime/hash AND `asa_payload.reload` trigger
/// so shipping a new `asa_payload.dll` hot-swaps the running server in <1 s with zero player kicks.
pub fn spawn_payload_watcher(payload_path: PathBuf, poll_ms: u64) -> PayloadWatcherHandle {
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let stop_bg = stop.clone();
    let reload_flag = payload_path.with_extension("reload");
    let poll = Duration::from_millis(poll_ms.clamp(10, 5000));

    let join = std::thread::Builder::new()
        .name("asa-hotswap-watch".into())
        .spawn(move || {
            let mut last_stamp = compute_file_stamp(&payload_path);
            let mut last_meta = file_meta_key(&payload_path);
            while !stop_bg.load(Ordering::Acquire) {
                std::thread::sleep(poll);
                if stop_bg.load(Ordering::Acquire) {
                    break;
                }
                let triggered = reload_flag.exists();
                let cur_meta = file_meta_key(&payload_path);
                if !triggered && cur_meta == last_meta {
                    continue;
                }
                if triggered {
                    let _ = std::fs::remove_file(&reload_flag);
                }
                std::thread::sleep(Duration::from_millis(20));
                let cur_stamp = compute_file_stamp(&payload_path);
                let changed = triggered || (cur_stamp.is_some() && cur_stamp != last_stamp);
                if changed {
                    match load_or_swap_payload_from(&payload_path) {
                        Ok(gen) => {
                            last_stamp = cur_stamp;
                            last_meta = file_meta_key(&payload_path);
                            log(&format!("hot-swap watch succeeded: gen {gen}"));
                        }
                        Err(e) => {
                            log(&format!("hot-swap watch failed: {e}"));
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
        let host = build_host_api();
        let dir = exe_dir();
        veh::init_pdata_and_veh(host.exe_base, host.exe_size, &dir.join("asa-crash.log"));
        cleanup_stale_shadow_dlls(&dir);
        log(&format!(
            "asa-loader bootstrap: base=0x{:X} size=0x{:X} ts=0x{:08X} main_tid={}",
            host.exe_base, host.exe_size, host.exe_timestamp, host.main_tid
        ));
        diag_event(
            "loader_init",
            "bootstrap",
            &format!(
                "\"exe_size\":{},\"exe_ts\":{},\"main_tid\":{}",
                host.exe_size, host.exe_timestamp, host.main_tid
            ),
        );
        let payload_path = resolve_default_payload_path();
        if let Err(e) = load_or_swap_payload_from(&payload_path) {
            log(&format!("payload load skipped/error: {e}"));
        }
        // Automatic mtime/hash + trigger hot-reload watcher runs by default (disable only via `ASA_HOTSWAP_WATCH=0`).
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
            std::mem::forget(watcher);
        }
    });
}
