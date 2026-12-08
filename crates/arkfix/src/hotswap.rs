//! Hot-swap host and inotify watcher for `libarkfix.so` and `liblivemods.so`.
//!
//! When `libarkfix.so` is loaded via `LD_PRELOAD` at server boot, it initializes a single
//! process-wide `ArkfixHostV1` holding the `arkhook` registry, global toggles
//! (`arkfix_enabled`, `arkfix_mask`), `livemods` dispatch pointers, and an `EndFrame`
//! wrapper. Later builds of `libarkfix.so` written to disk are `dlopen()`ed with
//! `RTLD_LOCAL` between frames (after `FTickTaskManager::EndFrame` finishes), cleanly
//! deactivating the previous generation and atomically swapping every hook stub's 8-byte
//! target pointer — zero server restart, zero dropped clients.
use crate::gate;
use crate::hook;
use std::ffi::{CStr, CString, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub const HOST_ABI_V1: u32 = 1;
pub const END_FRAME_ADDR: usize = 0x296f410;
pub const END_FRAME_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x56];

#[repr(C)]
pub struct ArkfixHostV1 {
    pub abi_version: u32,
    pub _pad: u32,
    pub enabled: *const AtomicBool,
    pub mask: *const AtomicU64,
    pub real_syscall: usize,
    pub livemods_command: *const AtomicUsize,
    pub livemods_tap: *const AtomicUsize,
    pub live_world_settings: *const AtomicUsize,
    pub hook_fn: unsafe extern "C" fn(addr: usize, p: *const u8, plen: usize, replacement: usize, orig_slot: *const AtomicUsize) -> i32,
    pub hook_rel32_fn: unsafe extern "C" fn(addr: usize, p: *const u8, plen: usize, rel_off: usize, replacement: usize, orig_slot: *const AtomicUsize) -> i32,
    pub hook_replace_fn: unsafe extern "C" fn(addr: usize, p: *const u8, plen: usize, replacement: usize) -> i32,
    pub hook_tap_fn: unsafe extern "C" fn(addr: usize, p: *const u8, plen: usize, kind: u32, tap: extern "C" fn(*const hook::Regs, u32)) -> i32,
    pub tick_livemods_fn: unsafe extern "C" fn(gm: usize),
}

unsafe impl Sync for ArkfixHostV1 {}
unsafe impl Send for ArkfixHostV1 {}

/// Active host pointer for THIS `.so` instance (points to gen 1's `ArkfixHostV1` whether
/// this instance is gen 1 itself or a `dlopen`ed gen 2+).
static CURRENT_HOST: AtomicUsize = AtomicUsize::new(0);

#[inline]
pub fn host() -> &'static ArkfixHostV1 {
    let p = CURRENT_HOST.load(Ordering::Acquire);
    debug_assert!(p != 0, "arkfix host not initialized");
    unsafe { &*(p as *const ArkfixHostV1) }
}

pub fn set_current_host(p: *const ArkfixHostV1) {
    CURRENT_HOST.store(p as usize, Ordering::Release);
}

/// Helper wrappers so every call site in `arkfix` routes through the single host hook table,
/// publishing `original` into `orig_slot` strictly before switching the jump stub.
pub unsafe fn attach_hook(addr: usize, prologue: &hook::Prologue, replacement: usize, orig_slot: &AtomicUsize) -> Result<(), String> {
    let rc = unsafe { (host().hook_fn)(addr, prologue.0.as_ptr(), prologue.0.len(), replacement, orig_slot as *const AtomicUsize) };
    if rc == 0 { Ok(()) } else { Err(format!("host hook at {addr:#x} failed ({rc})")) }
}

pub unsafe fn attach_hook_rel32(addr: usize, prologue: &hook::Prologue, rel_off: usize, replacement: usize, orig_slot: &AtomicUsize) -> Result<(), String> {
    let rc = unsafe { (host().hook_rel32_fn)(addr, prologue.0.as_ptr(), prologue.0.len(), rel_off, replacement, orig_slot as *const AtomicUsize) };
    if rc == 0 { Ok(()) } else { Err(format!("host hook_rel32 at {addr:#x} failed ({rc})")) }
}

pub unsafe fn attach_hook_replace(addr: usize, expected: &[u8], replacement: usize) -> Result<(), String> {
    let rc = unsafe { (host().hook_replace_fn)(addr, expected.as_ptr(), expected.len(), replacement) };
    if rc == 0 { Ok(()) } else { Err(format!("host hook_replace at {addr:#x} failed ({rc})")) }
}

pub unsafe fn attach_hook_tap(addr: usize, prologue: &hook::Prologue, kind: u32, tap: extern "C" fn(*const hook::Regs, u32)) -> Result<(), String> {
    let rc = unsafe { (host().hook_tap_fn)(addr, prologue.0.as_ptr(), prologue.0.len(), kind, tap) };
    if rc == 0 { Ok(()) } else { Err(format!("host hook_tap at {addr:#x} failed ({rc})")) }
}

// ---------------------------------------------------------------------------
// Process-wide host state (lives only in gen 1, the LD_PRELOADed instance)
// ---------------------------------------------------------------------------

static HOST_SINGLETON: OnceLock<ArkfixHostV1> = OnceLock::new();
static HOST_END_FRAME_ORIG: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_END_FRAME: AtomicUsize = AtomicUsize::new(0);
static TICKS_TOTAL: AtomicU64 = AtomicU64::new(0);
static HOST_LIVEMODS_CMD: AtomicUsize = AtomicUsize::new(0);
static HOST_LIVEMODS_TAP: AtomicUsize = AtomicUsize::new(0);
static HOST_LIVE_WS: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy)]
struct LiveModsFns {
    tick: unsafe extern "C" fn(*const libc::c_char, usize),
    command: unsafe extern "C" fn(usize, usize) -> bool,
    tap: usize,
}

/// How often the host looks at its inotify queue: a hot-swap or ping waits at most this
/// long, and the game thread makes no system call on the frames in between.
const WATCH_EVERY: std::time::Duration = std::time::Duration::from_millis(50);

/// The host's inotify watch on the library and state folders. While every folder is
/// watched, nothing is stat-ed until an event arrives; if inotify is missing or a watch
/// failed, the host falls back to checking every 500 ms.
struct WatchFd {
    fd: i32,
    watched_dirs: Vec<PathBuf>,
    failed: bool,
    last_read: Option<Instant>,
}

impl WatchFd {
    fn new() -> Self {
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        Self { fd, watched_dirs: Vec::new(), failed: fd < 0, last_read: None }
    }

    fn watch_dir(&mut self, dir: &Path) {
        if self.fd < 0 || self.watched_dirs.iter().any(|d| d == dir) {
            return;
        }
        let armed = CString::new(dir.as_os_str().as_encoded_bytes()).is_ok_and(|c| {
            let mask = libc::IN_MOVED_TO | libc::IN_CLOSE_WRITE | libc::IN_CREATE | libc::IN_ATTRIB;
            (unsafe { libc::inotify_add_watch(self.fd, c.as_ptr(), mask) }) >= 0
        });
        if armed {
            self.watched_dirs.push(dir.to_path_buf());
        } else {
            self.failed = true;
        }
    }

    /// True when the folders can't be trusted to report changes: poll them instead.
    fn needs_polling(&self) -> bool {
        self.failed
    }

    /// Returns true if any filesystem event arrived since the last read, reading at most
    /// once per `WATCH_EVERY`.
    fn drain_events(&mut self, now: Instant) -> bool {
        if self.fd < 0 || self.last_read.is_some_and(|t| now.duration_since(t) < WATCH_EVERY) {
            return false;
        }
        self.last_read = Some(now);
        let mut buf = [0u8; 4096];
        let mut any = false;
        loop {
            let n = unsafe { libc::read(self.fd, buf.as_mut_ptr() as *mut c_void, buf.len()) };
            if n > 0 {
                any = true;
            } else {
                break;
            }
        }
        any
    }
}

struct HostRuntime {
    watcher: WatchFd,
    arkfix_path: Option<PathBuf>,
    arkfix_mtime: (u64, u32),
    arkfix_sha256: String,
    arkfix_gen: u32,
    /// Hooks and taps the active generation attached, repeated in a refreshed receipt.
    arkfix_hooks: u32,
    arkfix_taps: u32,
    active_deactivate: Option<unsafe extern "C" fn()>,
    last_arkfix_poll: Instant,

    livemods_mtime: (u64, u32),
    livemods_sha256: String,
    livemods_gen: u32,
    livemods_fns: Option<LiveModsFns>,
    livemods_dir_cstr: Option<CString>,
    last_livemods_poll: Instant,

    state_dir: Option<PathBuf>,
    state_dir_init: bool,
    boot_receipt_written: bool,
    pending_arkfix_fs: bool,
    pending_livemods_fs: bool,
}

static HOST_RT: OnceLock<Mutex<HostRuntime>> = OnceLock::new();

fn host_rt() -> &'static Mutex<HostRuntime> {
    HOST_RT.get_or_init(|| {
        let now = Instant::now();
        Mutex::new(HostRuntime {
            watcher: WatchFd::new(),
            arkfix_path: None,
            arkfix_mtime: (0, 0),
            arkfix_sha256: String::new(),
            arkfix_gen: 1,
            arkfix_hooks: 0,
            arkfix_taps: 0,
            active_deactivate: None,
            last_arkfix_poll: now,
            livemods_mtime: (0, 0),
            livemods_sha256: String::new(),
            livemods_gen: 0,
            livemods_fns: None,
            livemods_dir_cstr: None,
            last_livemods_poll: now,
            state_dir: None,
            state_dir_init: false,
            boot_receipt_written: false,
            pending_arkfix_fs: false,
            pending_livemods_fs: false,
        })
    })
}

fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn file_mtime(path: &Path) -> Option<(u64, u32)> {
    let m = std::fs::metadata(path).ok()?;
    let dur = m.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some((dur.as_secs(), dur.subsec_nanos()))
}

fn atomic_write_json(path: &Path, body: &str) {
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    if std::fs::write(&tmp, body).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

fn resolve_state_dir(rt: &mut HostRuntime) -> Option<PathBuf> {
    if !rt.state_dir_init {
        rt.state_dir_init = true;
        rt.state_dir = crate::live_settings_path().and_then(|p| p.parent().map(|d| d.to_path_buf()));
        if let Some(ref d) = rt.state_dir {
            rt.watcher.watch_dir(d);
        }
    }
    rt.state_dir.clone()
}

fn self_so_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("ARKFIX_SELF").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(p));
    }
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    if unsafe { libc::dladdr(arkfix_host_v1 as *const c_void, &mut info) } == 0 || info.dli_fname.is_null() {
        return None;
    }
    let s = unsafe { CStr::from_ptr(info.dli_fname) }.to_str().ok()?;
    Some(PathBuf::from(s))
}

fn hotswap_allowed(_map_dir: Option<&Path>) -> bool {
    // Hot-swap is enabled on both testmaps and production maps (production loads are still
    // strictly checked by `gate::verify_arkfix_load` against staging passes, blocklist, and
    // known-good). Set `ARKFIX_NO_HOTSWAP=1` to opt out.
    !std::env::var("ARKFIX_NO_HOTSWAP").ok().is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

// Host C-ABI hook callbacks (always execute inside gen 1 against gen 1's HookTable).
unsafe extern "C" fn host_hook_fn(addr: usize, p: *const u8, plen: usize, replacement: usize, orig_slot: *const AtomicUsize) -> i32 {
    if addr == END_FRAME_ADDR {
        let orig = HOST_END_FRAME_ORIG.load(Ordering::Acquire);
        if orig == 0 {
            return -2;
        }
        if !orig_slot.is_null() {
            unsafe { (*orig_slot).store(orig, Ordering::Release) };
        }
        ACTIVE_END_FRAME.store(replacement, Ordering::Release);
        return 0;
    }
    let slice = unsafe { std::slice::from_raw_parts(p, plen) };
    match unsafe { hook::hook_bytes_into(addr, slice, replacement, orig_slot) } {
        Ok(_) => 0,
        Err(e) => {
            eprintln!("arkfix: hook {addr:#x}: {e}");
            -1
        }
    }
}

unsafe extern "C" fn host_hook_rel32_fn(addr: usize, p: *const u8, plen: usize, rel_off: usize, replacement: usize, orig_slot: *const AtomicUsize) -> i32 {
    let slice = unsafe { std::slice::from_raw_parts(p, plen) };
    match unsafe { hook::hook_rel32_bytes_into(addr, slice, rel_off, replacement, orig_slot) } {
        Ok(_) => 0,
        Err(e) => {
            eprintln!("arkfix: hook_rel32 {addr:#x}: {e}");
            -1
        }
    }
}

unsafe extern "C" fn host_hook_replace_fn(addr: usize, p: *const u8, plen: usize, replacement: usize) -> i32 {
    let slice = unsafe { std::slice::from_raw_parts(p, plen) };
    match unsafe { hook::hook_replace(addr, slice, replacement) } {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("arkfix: hook_replace {addr:#x}: {e}");
            -1
        }
    }
}

unsafe extern "C" fn host_hook_tap_fn(addr: usize, p: *const u8, plen: usize, kind: u32, tap: extern "C" fn(*const hook::Regs, u32)) -> i32 {
    let slice = unsafe { std::slice::from_raw_parts(p, plen) };
    match unsafe { hook::hook_tap_bytes(addr, slice, kind, tap) } {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("arkfix: hook_tap {addr:#x}: {e}");
            -1
        }
    }
}

/// Exported host marker. Gen 1 resolves `dlsym(RTLD_DEFAULT, "arkfix_host_v1")` to itself;
/// gen 2+ (`dlopen(RTLD_LOCAL)`) resolves it to gen 1 and skips `.init_array`.
#[unsafe(no_mangle)]
pub extern "C" fn arkfix_host_v1() -> *const ArkfixHostV1 {
    HOST_SINGLETON.get().map_or(std::ptr::null(), |h| h as *const ArkfixHostV1)
}

/// Called once by gen 1 at boot inside `.init_array`.
pub fn init_host_and_activate() {
    let real_syscall = unsafe { libc::dlsym(libc::RTLD_NEXT, c"syscall".as_ptr()) } as usize;
    // Hook EndFrame once in the host so every generation runs inside our between-frame swap point.
    match unsafe { hook::hook_bytes(END_FRAME_ADDR, END_FRAME_PROLOGUE, host_end_frame as *const () as usize) } {
        Ok(orig) => HOST_END_FRAME_ORIG.store(orig, Ordering::Release),
        Err(e) => eprintln!("arkfix: skipped host EndFrame wrapper: {e}"),
    }

    let h = HOST_SINGLETON.get_or_init(|| ArkfixHostV1 {
        abi_version: HOST_ABI_V1,
        _pad: 0,
        enabled: &crate::arkfix_enabled as *const AtomicBool,
        mask: &crate::arkfix_mask as *const AtomicU64,
        real_syscall,
        livemods_command: &HOST_LIVEMODS_CMD as *const AtomicUsize,
        livemods_tap: &HOST_LIVEMODS_TAP as *const AtomicUsize,
        live_world_settings: &HOST_LIVE_WS as *const AtomicUsize,
        hook_fn: host_hook_fn,
        hook_rel32_fn: host_hook_rel32_fn,
        hook_replace_fn: host_hook_replace_fn,
        hook_tap_fn: host_hook_tap_fn,
        tick_livemods_fn: host_tick_livemods,
    });

    let self_path = self_so_path();
    let self_mtime = self_path.as_deref().and_then(file_mtime).unwrap_or((0, 0));
    let self_hash = self_path.as_deref().and_then(|p| gate::sha256_file(p).ok()).unwrap_or_default();

    let (hooks_ok, taps_ok) = crate::activate_with_host(h as *const ArkfixHostV1);

    let mut rt = host_rt().lock().unwrap();
    if let Some(ref p) = self_path {
        if let Some(dir) = p.parent() {
            rt.watcher.watch_dir(dir);
        }
    }
    if let Some(lm) = crate::livemods_path() {
        if let Some(dir) = lm.parent() {
            rt.watcher.watch_dir(dir);
        }
    }
    rt.arkfix_path = self_path;
    rt.arkfix_mtime = self_mtime;
    rt.arkfix_sha256 = self_hash.clone();
    rt.arkfix_gen = 1;
    rt.arkfix_hooks = hooks_ok;
    rt.arkfix_taps = taps_ok;
    rt.active_deactivate = Some(crate::arkfix_deactivate_v1);

    if let Some(dir) = resolve_state_dir(&mut rt) {
        let can_swap = hotswap_allowed(Some(&dir));
        write_arkfix_receipt(&dir, &self_hash, 1, hooks_ok, taps_ok, can_swap, false, 0.0, 0, None);
        rt.boot_receipt_written = true;
    }
}

fn write_arkfix_receipt(
    dir: &Path,
    sha256: &str,
    generation: u32,
    hooks: u32,
    taps: u32,
    hot_swap: bool,
    hot_swapped: bool,
    swap_ms: f64,
    ticks: u64,
    error: Option<&str>,
) {
    let ok = error.is_none();
    let err_field = match error {
        Some(e) => format!(",\"error\":\"{}\"", e.replace('\\', "\\\\").replace('"', "'").replace(['\r', '\n'], " ")),
        None => String::new(),
    };
    let body = format!(
        "{{\"sha256\":\"{sha256}\",\"gen\":{generation},\"pid\":{},\"ok\":{ok},\"hooks\":{hooks},\"taps\":{taps},\"hot_swap\":{hot_swap},\"hot_swapped\":{hot_swapped},\"swap_ms\":{swap_ms:.2},\"ticks\":{ticks},\"at\":{}{err_field}}}\n",
        std::process::id(),
        now_unix(),
    );
    atomic_write_json(&dir.join("arkfix-loaded.json"), &body);
}

fn write_livemods_receipt(dir: &Path, sha256: &str, generation: u32, ok: bool, load_ms: f64, ticks: u64, error: Option<&str>) {
    let err_field = match error {
        Some(e) => format!(",\"error\":\"{}\"", e.replace('\\', "\\\\").replace('"', "'").replace(['\r', '\n'], " ")),
        None => String::new(),
    };
    let body = format!(
        "{{\"sha256\":\"{sha256}\",\"gen\":{generation},\"pid\":{},\"ok\":{ok},\"load_ms\":{load_ms:.2},\"ticks\":{ticks},\"at\":{}{err_field}}}\n",
        std::process::id(),
        now_unix(),
    );
    atomic_write_json(&dir.join("livemods-loaded.json"), &body);
}

extern "C" fn host_end_frame(mgr: usize) {
    let cur = ACTIVE_END_FRAME.load(Ordering::Acquire);
    if cur != 0 {
        let f: extern "C" fn(usize) = unsafe { std::mem::transmute(cur) };
        f(mgr);
    } else {
        let orig = HOST_END_FRAME_ORIG.load(Ordering::Acquire);
        if orig != 0 {
            let f: extern "C" fn(usize) = unsafe { std::mem::transmute(orig) };
            f(mgr);
        }
    }
    let ticks = TICKS_TOTAL.fetch_add(1, Ordering::Relaxed) + 1;
    poll_host_events(ticks);
}

/// Runs strictly between frames (right after `EndFrame` completes, `in_frame == false`).
/// Uses non-blocking `inotify` (1 fast read, zero allocations when quiet) + 500 ms fallback
/// to answer ping requests and hot-swap `libarkfix.so` in ~5 ms without restarting.
fn poll_host_events(ticks: u64) {
    let Ok(mut rt) = host_rt().try_lock() else { return };
    let dir = resolve_state_dir(&mut rt);

    if !rt.boot_receipt_written {
        if let Some(ref d) = dir {
            let can_swap = hotswap_allowed(Some(d));
            write_arkfix_receipt(d, &rt.arkfix_sha256, rt.arkfix_gen, 0, 0, can_swap, false, 0.0, ticks, None);
            rt.boot_receipt_written = true;
        }
    }

    let now = Instant::now();
    if rt.watcher.drain_events(now) {
        rt.pending_arkfix_fs = true;
        rt.pending_livemods_fs = true;
    }
    let got_fs_event = std::mem::take(&mut rt.pending_arkfix_fs);
    let periodic = rt.watcher.needs_polling() && now.duration_since(rt.last_arkfix_poll).as_millis() >= 500;
    if !got_fs_event && !periodic {
        return;
    }
    rt.last_arkfix_poll = now;

    // 1. Check for `libarkfix.so` hot-swap first so a ping immediately after sees the new hash.
    if hotswap_allowed(dir.as_deref()) {
        if let Some(lib_path) = rt.arkfix_path.clone() {
            if let Some(mtime) = file_mtime(&lib_path) {
                if mtime != rt.arkfix_mtime {
                    let t0 = Instant::now();
                    match gate::verify_arkfix_load(&lib_path, dir.as_deref()) {
                        Err(why) => {
                            eprintln!("arkfix: GATE REFUSED hot-swap {}: {why}", lib_path.display());
                            rt.arkfix_mtime = mtime;
                            if let Some(ref d) = dir {
                                write_arkfix_receipt(d, &rt.arkfix_sha256, rt.arkfix_gen, 0, 0, true, false, 0.0, ticks, Some(&why));
                            }
                        }
                        Ok(hash) => {
                            let plan = plan_arkfix_reload(&hash, &rt.arkfix_sha256, || {
                                std::fs::read(&lib_path).is_ok_and(|b| gate::bytes_have_hotswap_symbols(&b))
                            });
                            if plan == ArkfixReload::RefreshReceipt {
                                // The running generation already is this build (promote copied the
                                // same bytes again, often after a failed rollback left `ok: false`):
                                // confirm it at once so `ark promote` doesn't wait out its timeout.
                                rt.arkfix_mtime = mtime;
                                if let Some(ref d) = dir {
                                    let (g, h, t) = (rt.arkfix_gen, rt.arkfix_hooks, rt.arkfix_taps);
                                    write_arkfix_receipt(d, &hash, g, h, t, true, false, 0.0, ticks, None);
                                }
                            } else if plan == ArkfixReload::RefuseLegacy {
                                // A pre-hotswap build would run its `.init_array` on `dlopen` and
                                // re-hook the live process; it can only load at a restart.
                                rt.arkfix_mtime = mtime;
                                let why = "libarkfix.so is a pre-hotswap build (no arkfix_activate_v1/arkfix_deactivate_v1); it loads only at a server restart";
                                eprintln!("arkfix: refused hot-swap of {} ({}): {why}", lib_path.display(), &hash[..12]);
                                if let Some(ref d) = dir {
                                    write_arkfix_receipt(d, &hash, rt.arkfix_gen, 0, 0, true, false, 0.0, ticks, Some(why));
                                }
                            } else {
                                let next_gen = rt.arkfix_gen + 1;
                                let copy = std::env::temp_dir().join(format!(
                                    "arkfix-hot-{}-{}-{}.so",
                                    std::process::id(),
                                    next_gen,
                                    mtime.0
                                ));
                                let load_res: Result<(u32, u32, unsafe extern "C" fn()), String> = (|| {
                                    std::fs::copy(&lib_path, &copy).map_err(|e| format!("copy: {e}"))?;
                                    let cpath = CString::new(copy.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
                                    let h = unsafe { libc::dlopen(cpath.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
                                    let _ = std::fs::remove_file(&copy);
                                    if h.is_null() {
                                        let err = unsafe {
                                            let p = libc::dlerror();
                                            if p.is_null() { "dlopen failed".into() } else { CStr::from_ptr(p).to_string_lossy().into_owned() }
                                        };
                                        return Err(err);
                                    }
                                    let act_sym = unsafe { libc::dlsym(h, c"arkfix_activate_v1".as_ptr()) };
                                    let deact_sym = unsafe { libc::dlsym(h, c"arkfix_deactivate_v1".as_ptr()) };
                                    if act_sym.is_null() || deact_sym.is_null() {
                                        return Err("missing arkfix_activate_v1 / arkfix_deactivate_v1".into());
                                    }
                                    let activate: unsafe extern "C" fn(*const ArkfixHostV1, *mut u32, *mut u32) -> i32 =
                                        unsafe { std::mem::transmute(act_sym) };
                                    let deactivate: unsafe extern "C" fn() = unsafe { std::mem::transmute(deact_sym) };

                                    // Cleanly deactivate previous generation before activating the new one.
                                    if let Some(old_deact) = rt.active_deactivate {
                                        unsafe { old_deact() };
                                    }
                                    ACTIVE_END_FRAME.store(0, Ordering::Release);
                                    // Restore all hook stubs atomically to original (except EndFrame, which is host-owned).
                                    let _ = hook::detach_all();
                                    // Re-point EndFrame stub back to host_end_frame (detach_all reset it to original!).
                                    let _ = unsafe { hook::hook_bytes(END_FRAME_ADDR, END_FRAME_PROLOGUE, host_end_frame as *const () as usize) };
                                    // Reset syscall GOT to real_syscall until new gen re-installs fast_gettid.
                                    let host_ptr = HOST_SINGLETON.get().unwrap() as *const ArkfixHostV1;
                                    let real_sys = unsafe { (*host_ptr).real_syscall };
                                    if real_sys != 0 {
                                        unsafe { (*(crate::SYSCALL_GOT_ADDR as *const AtomicUsize)).store(real_sys, Ordering::Release) };
                                    }

                                    let mut hooks_ok = 0u32;
                                    let mut taps_ok = 0u32;
                                    let rc = unsafe { activate(host_ptr, &mut hooks_ok, &mut taps_ok) };
                                    if rc != 0 {
                                        return Err(format!("arkfix_activate_v1 returned {rc}"));
                                    }
                                    Ok((hooks_ok, taps_ok, deactivate))
                                })();

                                let swap_ms = t0.elapsed().as_secs_f64() * 1000.0;
                                rt.arkfix_mtime = mtime;
                                match load_res {
                                    Ok((hooks_ok, taps_ok, deactivate)) => {
                                        rt.arkfix_gen = next_gen;
                                        rt.arkfix_sha256 = hash.clone();
                                        rt.arkfix_hooks = hooks_ok;
                                        rt.arkfix_taps = taps_ok;
                                        rt.active_deactivate = Some(deactivate);
                                        eprintln!(
                                            "arkfix: hot-swapped {} -> gen {} (sha256 {}, {} hooks, {} taps) in {:.2} ms",
                                            lib_path.display(),
                                            next_gen,
                                            &hash[..12],
                                            hooks_ok,
                                            taps_ok,
                                            swap_ms
                                        );
                                        if let Some(ref d) = dir {
                                            write_arkfix_receipt(d, &hash, next_gen, hooks_ok, taps_ok, true, true, swap_ms, ticks, None);
                                        }
                                    }
                                    Err(err) => {
                                        eprintln!("arkfix: hot-swap FAILED for {} (sha256 {}): {err}", lib_path.display(), &hash[..12]);
                                        if let Some(ref d) = dir {
                                            write_arkfix_receipt(d, &hash, rt.arkfix_gen, 0, 0, true, false, swap_ms, ticks, Some(&err));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 2. Answer `<state_dir>/arkfix-ping.req` immediately on the game thread so `ark stage`
    //    can verify real live ticks + active hashes without any background disk writes.
    if let Some(ref d) = dir {
        let req = d.join("arkfix-ping.req");
        if req.exists() {
            let _ = std::fs::remove_file(&req);
            let res = format!(
                "{{\"ticks\":{ticks},\"pid\":{},\"arkfix_gen\":{},\"arkfix_sha256\":\"{}\",\"livemods_gen\":{},\"livemods_sha256\":\"{}\",\"at\":{}}}\n",
                std::process::id(),
                rt.arkfix_gen,
                rt.arkfix_sha256,
                rt.livemods_gen,
                rt.livemods_sha256,
                now_unix(),
            );
            atomic_write_json(&d.join("arkfix-ping.res"), &res);
        }
    }
}

/// What the host does when `libarkfix.so` changed on disk and passed the gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArkfixReload {
    /// Same bytes as the running generation: rewrite `arkfix-loaded.json` as `ok`.
    RefreshReceipt,
    /// A pre-hotswap build: never `dlopen` it into a running server.
    RefuseLegacy,
    /// A different hot-swappable build: load it as the next generation.
    Swap,
}

/// Decides how to treat a changed `libarkfix.so`. `has_hotswap_symbols` reads the file only
/// when the hash differs, so an unchanged rewrite costs no extra read.
pub fn plan_arkfix_reload(candidate_sha: &str, active_sha: &str, has_hotswap_symbols: impl FnOnce() -> bool) -> ArkfixReload {
    if !active_sha.is_empty() && candidate_sha == active_sha {
        ArkfixReload::RefreshReceipt
    } else if !has_hotswap_symbols() {
        ArkfixReload::RefuseLegacy
    } else {
        ArkfixReload::Swap
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_build_refreshes_receipt_without_reading_the_file() {
        let plan = plan_arkfix_reload("94240a161a18", "94240a161a18", || panic!("must not read the file"));
        assert_eq!(plan, ArkfixReload::RefreshReceipt);
    }

    #[test]
    fn legacy_build_is_refused_before_dlopen() {
        let legacy: &[u8] = b"\x7fELF....\0arkfix_enabled\0arkfix_mask\0";
        let plan = plan_arkfix_reload("new", "old", || gate::bytes_have_hotswap_symbols(legacy));
        assert_eq!(plan, ArkfixReload::RefuseLegacy);
    }

    #[test]
    fn hotswap_build_with_new_hash_swaps() {
        let image: &[u8] = b"\x7fELF\0arkfix_host_v1\0arkfix_activate_v1\0arkfix_deactivate_v1\0";
        assert!(gate::bytes_have_hotswap_symbols(image));
        assert_eq!(plan_arkfix_reload("new", "old", || gate::bytes_have_hotswap_symbols(image)), ArkfixReload::Swap);
        // Only one of the two entry points is not enough.
        assert!(!gate::bytes_have_hotswap_symbols(b"\0arkfix_activate_v1\0"));
        // No active hash yet (self path unreadable at boot): never treat as unchanged.
        assert_eq!(plan_arkfix_reload("", "", || true), ArkfixReload::Swap);
    }
}

/// Host-owned `livemods` hot-reloader & ticker, called from `game_mode_tick` via `ArkfixHostV1`.
/// Keeping `livemods` in the host means hot-swapping `arkfix` preserves all `livemods` state
/// (mounted mods, weapon-sync, analytics, spawns) without reloading `liblivemods.so`.
unsafe extern "C" fn host_tick_livemods(gm: usize) {
    let mut fns_opt: Option<LiveModsFns> = None;
    let mut dir_ptr: *const libc::c_char = std::ptr::null();

    if let Ok(mut rt) = host_rt().lock() {
        let now = Instant::now();
        if rt.watcher.drain_events(now) {
            rt.pending_arkfix_fs = true;
            rt.pending_livemods_fs = true;
        }
        let got_event = std::mem::take(&mut rt.pending_livemods_fs);
        let periodic = (rt.watcher.needs_polling() && now.duration_since(rt.last_livemods_poll).as_millis() >= 500) || rt.livemods_gen == 0;
        if got_event || periodic {
            rt.last_livemods_poll = now;
            if let Some(lib) = crate::livemods_path() {
                if let Some(parent) = lib.parent() {
                    rt.watcher.watch_dir(parent);
                }
                if let Some(mtime) = file_mtime(&lib) {
                    if mtime != rt.livemods_mtime {
                        let t0 = Instant::now();
                        let state_dir = resolve_state_dir(&mut rt);
                        let ticks = TICKS_TOTAL.load(Ordering::Relaxed);
                        match gate::verify_livemods_load(&lib, state_dir.as_deref()) {
                            Err(why) => {
                                eprintln!("arkfix: GATE REFUSED {}: {why}", lib.display());
                                rt.livemods_mtime = mtime;
                                if let Some(ref d) = state_dir {
                                    write_livemods_receipt(d, &rt.livemods_sha256, rt.livemods_gen, false, 0.0, ticks, Some(&why));
                                }
                            }
                            Ok(hash) => {
                                let copy = std::env::temp_dir().join(format!(
                                    "arkfix-livemods-{}-{}-{}.so",
                                    std::process::id(),
                                    mtime.0,
                                    mtime.1
                                ));
                                let loaded: Result<LiveModsFns, String> = (|| {
                                    std::fs::copy(&lib, &copy).map_err(|e| format!("copy: {e}"))?;
                                    let path = CString::new(copy.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
                                    let h = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
                                    let _ = std::fs::remove_file(&copy);
                                    if h.is_null() {
                                        let err = unsafe {
                                            let p = libc::dlerror();
                                            if p.is_null() { "dlopen failed".into() } else { CStr::from_ptr(p).to_string_lossy().into_owned() }
                                        };
                                        return Err(err);
                                    }
                                    let t = unsafe { libc::dlsym(h, c"livemods_tick_v2".as_ptr()) };
                                    let c = unsafe { libc::dlsym(h, c"livemods_command_v2".as_ptr()) };
                                    let tap = unsafe { libc::dlsym(h, c"livemods_tap_v1".as_ptr()) } as usize;
                                    if t.is_null() || c.is_null() {
                                        return Err("missing livemods_tick_v2 or livemods_command_v2".into());
                                    }
                                    Ok(LiveModsFns {
                                        tick: unsafe { std::mem::transmute(t) },
                                        command: unsafe { std::mem::transmute(c) },
                                        tap,
                                    })
                                })();
                                let load_ms = t0.elapsed().as_secs_f64() * 1000.0;
                                rt.livemods_mtime = mtime;
                                match loaded {
                                    Ok(fns) => {
                                        rt.livemods_gen += 1;
                                        rt.livemods_sha256 = hash.clone();
                                        rt.livemods_fns = Some(fns);
                                        HOST_LIVEMODS_CMD.store(fns.command as usize, Ordering::Release);
                                        HOST_LIVEMODS_TAP.store(fns.tap, Ordering::Release);
                                        eprintln!(
                                            "arkfix: live mods library {} (sha256 {}, gen {}) loaded in {:.2} ms",
                                            lib.display(),
                                            &hash[..12],
                                            rt.livemods_gen,
                                            load_ms
                                        );
                                        if let Some(ref d) = state_dir {
                                            write_livemods_receipt(d, &hash, rt.livemods_gen, true, load_ms, ticks, None);
                                        }
                                    }
                                    Err(err) => {
                                        eprintln!("arkfix: live mods library {} (sha256 {}) failed to load: {err}", lib.display(), &hash[..12]);
                                        if let Some(ref d) = state_dir {
                                            write_livemods_receipt(d, &hash, rt.livemods_gen, false, load_ms, ticks, Some(&err));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if rt.livemods_dir_cstr.is_none() {
            if let Some(d) = resolve_state_dir(&mut rt) {
                rt.livemods_dir_cstr = CString::new(d.as_os_str().as_encoded_bytes()).ok();
            }
        }
        fns_opt = rt.livemods_fns;
        dir_ptr = rt.livemods_dir_cstr.as_ref().map_or(std::ptr::null(), |c| c.as_ptr());
    }

    if let Some(fns) = fns_opt {
        if !dir_ptr.is_null() {
            unsafe { (fns.tick)(dir_ptr, gm) };
        }
    }
}
