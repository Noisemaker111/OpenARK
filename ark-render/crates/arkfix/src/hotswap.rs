//! Hot-swap host, inotify watcher, and gen-1 RPC original registry for `libarkfix.so` and `liblivemods.so`.
use crate::hook;
use ark_contracts::gate;
use ark_contracts::kv::{atomic_write_logged, file_mtime, now_unix_s};
use ark_contracts::paths::{
    ARKFIX_LOADED_JSON, ARKFIX_PING_REQ, ARKFIX_PING_RES, LIVEMODS_LOADED_JSON, resolve_state_dir as contracts_state_dir,
};
use ark_contracts::receipts::{ArkfixLoadedReceipt, ArkfixPingResponse, LivemodsLoadedReceipt};
use ark_contracts::sha256::{bytes_have_hotswap_symbols, sha256_file};
use ark_server_abi::abi::{ArkfixHostV1, HOST_ABI_V1, Regs};
use ark_server_abi::offsets::{END_FRAME_ADDR, END_FRAME_PROLOGUE, EXE_END, SYSCALL_GOT};
use ark_server_abi::watch::DirWatch;
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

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

pub unsafe fn attach_hook(addr: usize, prologue: &hook::Prologue, replacement: usize, orig_slot: &AtomicUsize) -> Result<(), String> {
    let rc = unsafe { (host().hook_fn)(addr, prologue.0.as_ptr(), prologue.0.len(), replacement, orig_slot as *const AtomicUsize) };
    if rc == 0 { Ok(()) } else { Err(format!("host hook at {addr:#x} failed ({rc})")) }
}

pub unsafe fn attach_hook_rel32(
    addr: usize,
    prologue: &hook::Prologue,
    rel_off: usize,
    replacement: usize,
    orig_slot: &AtomicUsize,
) -> Result<(), String> {
    let rc = unsafe {
        (host().hook_rel32_fn)(addr, prologue.0.as_ptr(), prologue.0.len(), rel_off, replacement, orig_slot as *const AtomicUsize)
    };
    if rc == 0 { Ok(()) } else { Err(format!("host hook_rel32 at {addr:#x} failed ({rc})")) }
}

pub unsafe fn attach_hook_replace(addr: usize, expected: &[u8], replacement: usize) -> Result<(), String> {
    let rc = unsafe { (host().hook_replace_fn)(addr, expected.as_ptr(), expected.len(), replacement) };
    if rc == 0 { Ok(()) } else { Err(format!("host hook_replace at {addr:#x} failed ({rc})")) }
}

pub unsafe fn attach_hook_tap(addr: usize, prologue: &hook::Prologue, kind: u32, tap: extern "C" fn(*const Regs, u32)) -> Result<(), String> {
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
static HOST_LIVEMODS_TICK: AtomicUsize = AtomicUsize::new(0);
static HOST_LIVEMODS_DIR_PTR: AtomicUsize = AtomicUsize::new(0);
static HOST_LIVE_WS: AtomicUsize = AtomicUsize::new(0);

/// Gen-1 thread-safe registry of original UFunction::Func pointers for `livemods` RPC hooks.
/// Replaces `std::env::set_var` (UB in multi-threaded processes) while staying backwards-compatible
/// with already-wrapped live maps via read-only lookup of legacy `LIVEMODS_<key>` env vars.
static RPC_ORIGS: OnceLock<Mutex<HashMap<String, usize>>> = OnceLock::new();

#[unsafe(no_mangle)]
pub unsafe extern "C" fn arkfix_rpc_orig_v1(key: *const c_char, current: usize) -> usize {
    if key.is_null() {
        return 0;
    }
    let Ok(k) = unsafe { CStr::from_ptr(key) }.to_str() else { return 0 };
    let map = RPC_ORIGS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut g = map.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&orig) = g.get(k) {
        return orig;
    }
    let env_name = format!("LIVEMODS_{k}");
    if let Ok(s) = std::env::var(&env_name)
        && let Ok(v) = usize::from_str_radix(s.trim_start_matches("0x"), 16)
        && v >= 0x10000
    {
        g.insert(k.to_string(), v);
        return v;
    }
    if current >= 0x10000 && current < EXE_END {
        g.insert(k.to_string(), current);
        return current;
    }
    0
}

#[derive(Clone, Copy)]
struct LiveModsFns {
    tick: unsafe extern "C" fn(*const c_char, usize),
    command: unsafe extern "C" fn(usize, usize) -> bool,
    deactivate: Option<unsafe extern "C" fn()>,
    tap: usize,
}

type ActivateFn = unsafe extern "C" fn(*const ArkfixHostV1, *mut u32, *mut u32) -> i32;

const WATCH_EVERY: Duration = Duration::from_millis(50);
const PERIODIC_STAT_FALLBACK: Duration = Duration::from_millis(1000);

struct HostRuntime {
    watcher: DirWatch,
    arkfix_path: Option<PathBuf>,
    arkfix_mtime: (u64, u32),
    arkfix_sha256: String,
    arkfix_gen: u32,
    arkfix_hooks: u32,
    arkfix_taps: u32,
    active_activate: Option<ActivateFn>,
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
    /// A new `libarkfix.so` being made ready off the game thread.
    arkfix_prep: Option<ArkfixPrepJob>,
}

static HOST_RT: OnceLock<Mutex<HostRuntime>> = OnceLock::new();

fn host_rt() -> &'static Mutex<HostRuntime> {
    HOST_RT.get_or_init(|| {
        let now = Instant::now();
        Mutex::new(HostRuntime {
            watcher: DirWatch::empty(),
            arkfix_path: None,
            arkfix_mtime: (0, 0),
            arkfix_sha256: String::new(),
            arkfix_gen: 1,
            arkfix_hooks: 0,
            arkfix_taps: 0,
            active_activate: None,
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
            arkfix_prep: None,
        })
    })
}

fn resolve_state_dir(rt: &mut HostRuntime) -> Option<PathBuf> {
    if !rt.state_dir_init {
        rt.state_dir_init = true;
        rt.state_dir = contracts_state_dir();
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

fn hotswap_allowed() -> bool {
    !std::env::var("ARKFIX_NO_HOTSWAP")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

unsafe extern "C" fn host_hook_fn(
    addr: usize,
    p: *const u8,
    plen: usize,
    replacement: usize,
    orig_slot: *const AtomicUsize,
) -> i32 {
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

unsafe extern "C" fn host_hook_rel32_fn(
    addr: usize,
    p: *const u8,
    plen: usize,
    rel_off: usize,
    replacement: usize,
    orig_slot: *const AtomicUsize,
) -> i32 {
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

unsafe extern "C" fn host_hook_tap_fn(
    addr: usize,
    p: *const u8,
    plen: usize,
    kind: u32,
    tap: extern "C" fn(*const Regs, u32),
) -> i32 {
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
    // Publish HOST_END_FRAME_ORIG before arming the jump so the first EndFrame call never sees 0.
    if let Err(e) = unsafe {
        hook::hook_bytes_into(END_FRAME_ADDR, END_FRAME_PROLOGUE, host_end_frame as *const () as usize, &HOST_END_FRAME_ORIG)
    } {
        eprintln!("arkfix: skipped host EndFrame wrapper: {e}");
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
    let self_hash = self_path.as_deref().and_then(|p| sha256_file(p).ok()).unwrap_or_default();

    let (hooks_ok, taps_ok) = crate::activate_with_host(h as *const ArkfixHostV1);

    let mut rt = host_rt().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(ref p) = self_path
        && let Some(dir) = p.parent()
    {
        rt.watcher.watch_dir(dir);
    }
    if let Some(lm) = crate::livemods_path()
        && let Some(dir) = lm.parent()
    {
        rt.watcher.watch_dir(dir);
    }
    rt.arkfix_path = self_path;
    rt.arkfix_mtime = self_mtime;
    rt.arkfix_sha256 = self_hash.clone();
    rt.arkfix_gen = 1;
    rt.arkfix_hooks = hooks_ok;
    rt.arkfix_taps = taps_ok;
    rt.active_activate = Some(crate::arkfix_activate_v1);
    rt.active_deactivate = Some(crate::arkfix_deactivate_v1);

    // Standbys must never overwrite the active server's `arkfix-loaded.json` while warming up;
    // they write their receipt in `write_boot_receipt_now()` the instant handover takes over.
    if !crate::handover::is_standby()
        && let Some(dir) = resolve_state_dir(&mut rt)
    {
        write_arkfix_receipt(&dir, &self_hash, 1, hooks_ok, taps_ok, hotswap_allowed(), false, 0.0, 0, None);
        rt.boot_receipt_written = true;
    }
}

/// Immediately writes `arkfix-loaded.json` for this process (called when a standby takes over).
pub fn write_boot_receipt_now() {
    let Ok(mut rt) = host_rt().lock() else { return };
    if let Some(dir) = resolve_state_dir(&mut rt) {
        let (hash, generation, hooks, taps) = (rt.arkfix_sha256.clone(), rt.arkfix_gen, rt.arkfix_hooks, rt.arkfix_taps);
        let ticks = TICKS_TOTAL.load(Ordering::Relaxed);
        write_arkfix_receipt(&dir, &hash, generation, hooks, taps, hotswap_allowed(), false, 0.0, ticks, None);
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
    let body = ArkfixLoadedReceipt {
        sha256,
        generation,
        pid: std::process::id(),
        hooks,
        taps,
        hot_swap,
        hot_swapped,
        swap_ms,
        ticks,
        at: now_unix_s(),
        error,
    }
    .to_json();
    atomic_write_logged("arkfix", &dir.join(ARKFIX_LOADED_JSON), &body);
}

fn write_livemods_receipt(dir: &Path, sha256: &str, generation: u32, ok: bool, load_ms: f64, ticks: u64, error: Option<&str>) {
    let body = LivemodsLoadedReceipt {
        sha256,
        generation,
        pid: std::process::id(),
        ok,
        load_ms,
        ticks,
        at: now_unix_s(),
        error,
    }
    .to_json();
    atomic_write_logged("arkfix", &dir.join(LIVEMODS_LOADED_JSON), &body);
}

/// What happened on the game thread since the last `EndFrame`, for the frame-gap line.
const GAP_ARKFIX_SWAP: u8 = 1;
const GAP_LIVEMODS_SWAP: u8 = 2;
static GAP_CAUSE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Game-thread frame gaps (`EndFrame` to `EndFrame`), measured here in the host because each
/// arkfix generation's tick_diag starts fresh after a swap and so never sees the swap's frame.
/// Logs every gap that holds a hot swap, and any other gap far above the recent median.
struct FrameGaps {
    last: Option<Instant>,
    ring_us: [u32; FrameGaps::RING],
    n: usize,
    last_stall_line: Option<Instant>,
}

impl FrameGaps {
    const RING: usize = 64;
    /// Below this a gap is never a stall (idle maps tick at ~3 Hz).
    const STALL_MIN_US: u32 = 100_000;

    const fn new() -> Self {
        Self { last: None, ring_us: [0; Self::RING], n: 0, last_stall_line: None }
    }

    /// Median of the frame gaps before this one, once the ring is full.
    fn median_us(&self) -> Option<u32> {
        (self.n >= Self::RING).then(|| {
            let mut v = self.ring_us;
            *v.select_nth_unstable(Self::RING / 2).1
        })
    }

    /// Records one frame end; returns the line to log, if any.
    fn on_end_frame(&mut self, now: Instant, cause: u8) -> Option<String> {
        let prev = self.last.replace(now)?;
        let gap_us = now.duration_since(prev).as_micros().min(u32::MAX as u128) as u32;
        let median = self.median_us();
        let line = match (cause, median) {
            (0, Some(m)) if gap_us >= Self::STALL_MIN_US && gap_us >= m.saturating_mul(3) => {
                let quiet = self.last_stall_line.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(1));
                quiet.then(|| {
                    self.last_stall_line = Some(now);
                    frame_gap_line(gap_us, m, "")
                })
            }
            (0, _) => None,
            (c, m) => Some(frame_gap_line(gap_us, m.unwrap_or(0), gap_cause_label(c))),
        };
        self.ring_us[self.n % Self::RING] = gap_us;
        self.n += 1;
        line
    }
}

fn gap_cause_label(cause: u8) -> &'static str {
    match cause & (GAP_ARKFIX_SWAP | GAP_LIVEMODS_SWAP) {
        GAP_ARKFIX_SWAP => " [arkfix hot swap]",
        GAP_LIVEMODS_SWAP => " [livemods hot swap]",
        _ => " [arkfix + livemods hot swap]",
    }
}

fn frame_gap_line(gap_us: u32, median_us: u32, cause: &str) -> String {
    format!("arkfix: frame gap {:.1} ms (median {:.1} ms){cause}", gap_us as f64 / 1000.0, median_us as f64 / 1000.0)
}

thread_local! {
    static FRAME_GAPS: std::cell::RefCell<FrameGaps> = const { std::cell::RefCell::new(FrameGaps::new()) };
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
    let cause = GAP_CAUSE.swap(0, Ordering::Relaxed);
    if let Some(line) = FRAME_GAPS.with(|g| g.borrow_mut().on_end_frame(Instant::now(), cause)) {
        eprintln!("{line}");
    }
    let ticks = TICKS_TOTAL.fetch_add(1, Ordering::Relaxed) + 1;
    // Check host hot-swap / ping events every 4th tick (~30 Hz = <=33 ms response, 0 mutex on 3/4 ticks).
    if (ticks & 3) == 0 {
        poll_host_events(ticks);
    }
}

/// Runs strictly between frames (after `EndFrame` returns) to answer pings and hot-swap `libarkfix.so`.
fn poll_host_events(ticks: u64) {
    let Ok(mut rt) = host_rt().try_lock() else { return };
    if !rt.state_dir_init {
        let _ = resolve_state_dir(&mut rt);
    }

    if !rt.boot_receipt_written
        && let Some(ref d) = rt.state_dir
    {
        write_arkfix_receipt(
            d,
            &rt.arkfix_sha256,
            rt.arkfix_gen,
            rt.arkfix_hooks,
            rt.arkfix_taps,
            hotswap_allowed(),
            false,
            0.0,
            ticks,
            None,
        );
        rt.boot_receipt_written = true;
    }

    let now = Instant::now();
    if rt.watcher.drain_any_throttled(now, WATCH_EVERY) {
        rt.pending_arkfix_fs = true;
        rt.pending_livemods_fs = true;
    }
    let got_fs_event = std::mem::take(&mut rt.pending_arkfix_fs);
    let fallback_interval = if rt.watcher.needs_polling() { Duration::from_millis(500) } else { PERIODIC_STAT_FALLBACK };
    let periodic = now.duration_since(rt.last_arkfix_poll) >= fallback_interval;
    if !got_fs_event && !periodic && rt.arkfix_prep.is_none() {
        return;
    }
    rt.last_arkfix_poll = now;
    let dir = rt.state_dir.clone();

    // 1. Check for `libarkfix.so` hot-swap first so a ping immediately after sees the new hash.
    if hotswap_allowed()
        && let Some(lib_path) = rt.arkfix_path.clone()
        && let Some(mtime) = file_mtime(&lib_path)
        && mtime != rt.arkfix_mtime
    {
        if let Some(prepared) = take_or_start_arkfix_prepare(&mut rt, &lib_path, mtime, dir.clone()) {
            apply_arkfix_prepared(&mut rt, &lib_path, mtime, prepared, ticks, dir.as_deref());
        }
    } else {
        // The library went back to the active one (or hot swap was turned off) mid-preparation.
        rt.arkfix_prep = None;
    }

    // 2. Answer `<state_dir>/arkfix-ping.req` immediately on the game thread.
    if let Some(ref d) = dir {
        let req = d.join(ARKFIX_PING_REQ);
        if req.exists() {
            let _ = std::fs::remove_file(&req);
            let res = ArkfixPingResponse {
                ticks,
                pid: std::process::id(),
                arkfix_gen: rt.arkfix_gen,
                arkfix_sha256: &rt.arkfix_sha256,
                livemods_gen: rt.livemods_gen,
                livemods_sha256: &rt.livemods_sha256,
                at: now_unix_s(),
            }
            .to_json();
            atomic_write_logged("arkfix", &d.join(ARKFIX_PING_RES), &res);
        }
    }
}

/// A new `libarkfix.so`, made ready off the game thread so the frame that swaps it in does only
/// the swap. The worker copies the library, runs the gate on that copy and opens that same copy,
/// so the bytes that swap in are the bytes the gate passed; a library that changes on disk after
/// the copy is prepared again (and gated again) before anything swaps.
struct ArkfixPrepared {
    /// The gate on the copy: `Ok(sha256)`, or why it was refused.
    verdict: Result<String, String>,
    /// What to do with it, judged against the build active when the work started.
    plan: ArkfixReload,
    /// The opened copy (only for `Swap`), or why it could not be opened.
    opened: Result<Option<ArkfixOpened>, String>,
    prep_ms: f64,
}

#[derive(Clone, Copy)]
struct ArkfixOpened {
    activate: ActivateFn,
    deactivate: unsafe extern "C" fn(),
}

struct ArkfixPrepJob {
    mtime: (u64, u32),
    active_sha: String,
    worker: std::thread::JoinHandle<ArkfixPrepared>,
}

/// What the gate, the plan and `dlopen` used to do on the game thread (TheIsland stage copy,
/// Dec 21 2026: `arkfix gen 2 (161ms)` from file to receipt), on a worker thread.
fn prepare_arkfix(lib: &Path, mtime: (u64, u32), next_gen: u32, active_sha: &str, state_dir: Option<&Path>) -> ArkfixPrepared {
    let t0 = Instant::now();
    // Each preparation owns its copy: a stale job and its replacement can share generation and
    // mtime, and one's cleanup must not delete the copy the other is gating or opening.
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let copy = std::env::temp_dir().join(format!("arkfix-hot-{}-{}-{}-{}-{seq}.so", std::process::id(), next_gen, mtime.0, mtime.1));
    let mut out = ArkfixPrepared { verdict: Err(String::new()), plan: ArkfixReload::Swap, opened: Ok(None), prep_ms: 0.0 };
    match std::fs::copy(lib, &copy) {
        Err(e) => {
            out.verdict = gate::verify_arkfix_load(lib, state_dir);
            out.opened = Err(format!("copy: {e}"));
        }
        Ok(_) => {
            out.verdict = gate::verify_arkfix_load(&copy, state_dir);
            if let Ok(hash) = &out.verdict {
                out.plan = plan_arkfix_reload(hash, active_sha, || std::fs::read(&copy).is_ok_and(|b| bytes_have_hotswap_symbols(&b)));
                if out.plan == ArkfixReload::Swap {
                    out.opened = open_arkfix(&copy).map(Some);
                }
            }
        }
    }
    let _ = std::fs::remove_file(&copy);
    out.prep_ms = t0.elapsed().as_secs_f64() * 1000.0;
    out
}

/// Opens a copy of a new generation. Gen 2+ `.init_array` sees the host and stays inert, so this
/// is safe off the game thread; nothing of it runs until `arkfix_activate_v1`. An opened copy
/// that never swaps in (a newer library replaced it first) stays loaded and inert, like every
/// past generation.
fn open_arkfix(copy: &Path) -> Result<ArkfixOpened, String> {
    let cpath = CString::new(copy.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
    let h = unsafe { libc::dlopen(cpath.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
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
    Ok(ArkfixOpened { activate: unsafe { std::mem::transmute(act_sym) }, deactivate: unsafe { std::mem::transmute(deact_sym) } })
}

/// Whether a prepare job made for (`mtime`, `active_sha`) still serves the library on disk now.
fn prep_job_current(job_mtime: (u64, u32), job_active: &str, mtime: (u64, u32), active: &str) -> bool {
    job_mtime == mtime && job_active == active
}

/// The finished preparation of the library at `lib` (mtime `mtime`), or `None` while it runs off
/// the game thread. Starts it on first ask, and starts it over when the library changed again.
fn take_or_start_arkfix_prepare(rt: &mut HostRuntime, lib: &Path, mtime: (u64, u32), dir: Option<PathBuf>) -> Option<ArkfixPrepared> {
    if let Some(job) = rt.arkfix_prep.take()
        && prep_job_current(job.mtime, &job.active_sha, mtime, &rt.arkfix_sha256)
    {
        if !job.worker.is_finished() {
            rt.arkfix_prep = Some(job);
            return None;
        }
        return Some(job.worker.join().unwrap_or_else(|_| ArkfixPrepared {
            verdict: Err("hot-swap preparation thread panicked".into()),
            plan: ArkfixReload::Swap,
            opened: Ok(None),
            prep_ms: 0.0,
        }));
    }
    let (next_gen, active_sha, lib_owned) = (rt.arkfix_gen + 1, rt.arkfix_sha256.clone(), lib.to_path_buf());
    let active_for_worker = active_sha.clone();
    let dir_for_worker = dir.clone();
    match std::thread::Builder::new()
        .name("arkfix-hotswap-prep".into())
        .spawn(move || prepare_arkfix(&lib_owned, mtime, next_gen, &active_for_worker, dir_for_worker.as_deref()))
    {
        Ok(worker) => {
            rt.arkfix_prep = Some(ArkfixPrepJob { mtime, active_sha, worker });
            None
        }
        // No thread to spare: prepare here, as before.
        Err(_) => Some(prepare_arkfix(lib, mtime, next_gen, &active_sha, dir.as_deref())),
    }
}

/// Between frames: the swap itself (old generation off, hooks detached, new one on), or the
/// refusal the gate or the plan made.
fn apply_arkfix_prepared(rt: &mut HostRuntime, lib_path: &Path, mtime: (u64, u32), p: ArkfixPrepared, ticks: u64, dir: Option<&Path>) {
    rt.arkfix_mtime = mtime;
    let hash = match p.verdict {
        Err(why) => {
            eprintln!("arkfix: GATE REFUSED hot-swap {}: {why}", lib_path.display());
            if let Some(d) = dir {
                let (g, h, t) = (rt.arkfix_gen, rt.arkfix_hooks, rt.arkfix_taps);
                write_arkfix_receipt(d, &rt.arkfix_sha256, g, h, t, true, false, 0.0, ticks, Some(&why));
            }
            return;
        }
        Ok(hash) => hash,
    };
    match p.plan {
        ArkfixReload::RefreshReceipt => {
            if let Some(d) = dir {
                let (g, h, t) = (rt.arkfix_gen, rt.arkfix_hooks, rt.arkfix_taps);
                write_arkfix_receipt(d, &hash, g, h, t, true, false, 0.0, ticks, None);
            }
            return;
        }
        ArkfixReload::RefuseLegacy => {
            // A pre-hotswap build would run `.init_array` on dlopen and re-hook the live server.
            let why = "libarkfix.so is a pre-hotswap build (no arkfix_activate_v1/arkfix_deactivate_v1); it loads only at a server restart";
            eprintln!("arkfix: refused hot-swap of {} ({}): {why}", lib_path.display(), &hash[..12]);
            if let Some(d) = dir {
                write_arkfix_receipt(d, &hash, rt.arkfix_gen, 0, 0, true, false, 0.0, ticks, Some(why));
            }
            return;
        }
        ArkfixReload::Swap => {}
    }
    let t0 = Instant::now();
    let next_gen = rt.arkfix_gen + 1;
    let load_res = match p.opened {
        Ok(Some(lib)) => swap_in_arkfix(rt.active_activate, rt.active_deactivate, lib),
        Ok(None) => Err("library was not opened".to_string()),
        Err(e) => Err(e),
    };
    let swap_ms = t0.elapsed().as_secs_f64() * 1000.0;
    GAP_CAUSE.fetch_or(GAP_ARKFIX_SWAP, Ordering::Relaxed);
    match load_res {
        Ok((hooks_ok, taps_ok, lib)) => {
            rt.arkfix_gen = next_gen;
            rt.arkfix_sha256 = hash.clone();
            rt.arkfix_hooks = hooks_ok;
            rt.arkfix_taps = taps_ok;
            rt.active_activate = Some(lib.activate);
            rt.active_deactivate = Some(lib.deactivate);
            eprintln!(
                "arkfix: hot-swapped {} -> gen {} (sha256 {}, {} hooks, {} taps) in {:.2} ms on the game thread (gated and opened in {:.2} ms off it)",
                lib_path.display(),
                next_gen,
                &hash[..12],
                hooks_ok,
                taps_ok,
                swap_ms,
                p.prep_ms
            );
            if let Some(d) = dir {
                write_arkfix_receipt(d, &hash, next_gen, hooks_ok, taps_ok, true, true, swap_ms, ticks, None);
            }
        }
        Err(err) => {
            eprintln!("arkfix: hot-swap FAILED for {} (sha256 {}): {err}", lib_path.display(), &hash[..12]);
            if let Some(d) = dir {
                write_arkfix_receipt(d, &hash, rt.arkfix_gen, 0, 0, true, false, swap_ms, ticks, Some(&err));
            }
        }
    }
}

/// The game-thread part of a swap: the old generation deactivates, every hook detaches, the new
/// generation activates (the old one comes back if it refuses).
fn swap_in_arkfix(
    old_activate: Option<ActivateFn>,
    old_deactivate: Option<unsafe extern "C" fn()>,
    lib: ArkfixOpened,
) -> Result<(u32, u32, ArkfixOpened), String> {
    if let Some(old_deact) = old_deactivate {
        unsafe { old_deact() };
    }
    ACTIVE_END_FRAME.store(0, Ordering::Release);
    let _ = hook::detach_all();
    let _ = unsafe { hook::hook_bytes_into(END_FRAME_ADDR, END_FRAME_PROLOGUE, host_end_frame as *const () as usize, &HOST_END_FRAME_ORIG) };
    let host_ptr = HOST_SINGLETON.get().unwrap() as *const ArkfixHostV1;
    let real_sys = unsafe { (*host_ptr).real_syscall };
    if real_sys != 0 {
        unsafe { (*(SYSCALL_GOT as *const AtomicUsize)).store(real_sys, Ordering::Release) };
    }
    let mut hooks_ok = 0u32;
    let mut taps_ok = 0u32;
    let rc = unsafe { (lib.activate)(host_ptr, &mut hooks_ok, &mut taps_ok) };
    if rc != 0 {
        // Restore previous generation instead of leaving all hooks detached.
        if let Some(prev_act) = old_activate {
            let mut rh = 0u32;
            let mut rtaps = 0u32;
            let _ = unsafe { prev_act(host_ptr, &mut rh, &mut rtaps) };
        }
        return Err(format!("arkfix_activate_v1 returned {rc}"));
    }
    Ok((hooks_ok, taps_ok, lib))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArkfixReload {
    RefreshReceipt,
    RefuseLegacy,
    Swap,
}

pub fn plan_arkfix_reload(candidate_sha: &str, active_sha: &str, has_hotswap_symbols: impl FnOnce() -> bool) -> ArkfixReload {
    if !active_sha.is_empty() && candidate_sha == active_sha {
        ArkfixReload::RefreshReceipt
    } else if !has_hotswap_symbols() {
        ArkfixReload::RefuseLegacy
    } else {
        ArkfixReload::Swap
    }
}

/// Host-owned `livemods` hot-reloader & ticker, called from `game_mode_tick` via `ArkfixHostV1`.
unsafe extern "C" fn host_tick_livemods(gm: usize) {
    // Steady-state zero-mutex fast path: 7 out of 8 ticks (~15 Hz hot-reload poll) dispatch directly
    // to the loaded `livemods_tick_v2` without locking `HOST_RT` or calling `Instant::now()`.
    let fast_tick = HOST_LIVEMODS_TICK.load(Ordering::Acquire);
    let fast_dir = HOST_LIVEMODS_DIR_PTR.load(Ordering::Acquire);
    if fast_tick != 0 && fast_dir != 0 && (TICKS_TOTAL.load(Ordering::Relaxed) & 7) != 0 {
        let f: unsafe extern "C" fn(*const c_char, usize) = unsafe { std::mem::transmute(fast_tick) };
        unsafe { f(fast_dir as *const c_char, gm) };
        return;
    }

    let fns_opt: Option<LiveModsFns>;
    let dir_ptr: *const c_char;
    // Defer writing the success receipt until after the first `(fns.tick)` completes so callers
    // waiting on `livemods-loaded.json` never start their next timeout while first-tick init
    // (e.g. zswap-cold wild_levels CDO scan) is still blocking the game thread.
    let mut deferred_receipt: Option<(PathBuf, String, u32, f64, u64)> = None;

    {
        let mut rt = host_rt().lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if rt.watcher.drain_any_throttled(now, WATCH_EVERY) {
            rt.pending_arkfix_fs = true;
            rt.pending_livemods_fs = true;
        }
        let got_event = std::mem::take(&mut rt.pending_livemods_fs);
        let fallback_interval = if rt.watcher.needs_polling() { Duration::from_millis(500) } else { PERIODIC_STAT_FALLBACK };
        let periodic = now.duration_since(rt.last_livemods_poll) >= fallback_interval
            || rt.livemods_gen == 0
            || crate::ram::reload_prefault::finished();
        if got_event || periodic {
            rt.last_livemods_poll = now;
            if let Some(lib) = crate::livemods_path() {
                if let Some(parent) = lib.parent() {
                    rt.watcher.watch_dir(parent);
                }
                // A reload into a running server first faults the object headers its first pass
                // scans back in (ram/reload_prefault.rs) while the old library keeps ticking.
                let state_dir = resolve_state_dir(&mut rt);
                if let Some(mtime) = file_mtime(&lib)
                    && mtime != rt.livemods_mtime
                    && let Some(ready) = if rt.livemods_gen == 0 {
                        Some(None)
                    } else {
                        crate::ram::reload_prefault::gate(mtime, &lib, state_dir.clone())
                    }
                {
                    let t0 = Instant::now();
                    let ticks = TICKS_TOTAL.load(Ordering::Relaxed);
                    let (verdict, preloaded) = match ready {
                        Some(r) => (r.verdict, r.lib),
                        None => (gate::verify_livemods_load(&lib, state_dir.as_deref()), None),
                    };
                    match verdict {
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
                                let h = match preloaded {
                                    Some(pre) => pre.into_handle(),
                                    None => {
                                        std::fs::copy(&lib, &copy).map_err(|e| format!("copy: {e}"))?;
                                        let path = CString::new(copy.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
                                        let h = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
                                        let _ = std::fs::remove_file(&copy);
                                        h
                                    }
                                };
                                if h.is_null() {
                                    let err = unsafe {
                                        let p = libc::dlerror();
                                        if p.is_null() { "dlopen failed".into() } else { CStr::from_ptr(p).to_string_lossy().into_owned() }
                                    };
                                    return Err(err);
                                }
                                let t = unsafe { libc::dlsym(h, c"livemods_tick_v2".as_ptr()) };
                                let c = unsafe { libc::dlsym(h, c"livemods_command_v2".as_ptr()) };
                                let d = unsafe { libc::dlsym(h, c"livemods_deactivate_v1".as_ptr()) };
                                let tap = unsafe { libc::dlsym(h, c"livemods_tap_v1".as_ptr()) } as usize;
                                if t.is_null() || c.is_null() {
                                    return Err("missing livemods_tick_v2 or livemods_command_v2".into());
                                }
                                Ok(LiveModsFns {
                                    tick: unsafe { std::mem::transmute(t) },
                                    command: unsafe { std::mem::transmute(c) },
                                    deactivate: (!d.is_null()).then(|| unsafe { std::mem::transmute(d) }),
                                    tap,
                                })
                            })();
                            let load_ms = t0.elapsed().as_secs_f64() * 1000.0;
                            GAP_CAUSE.fetch_or(GAP_LIVEMODS_SWAP, Ordering::Relaxed);
                            rt.livemods_mtime = mtime;
                            match loaded {
                                Ok(fns) => {
                                    if let Some(prev) = rt.livemods_fns.and_then(|f| f.deactivate) {
                                        unsafe { prev() };
                                    }
                                    rt.livemods_gen += 1;
                                    rt.livemods_sha256 = hash.clone();
                                    rt.livemods_fns = Some(fns);
                                    HOST_LIVEMODS_TICK.store(fns.tick as usize, Ordering::Release);
                                    HOST_LIVEMODS_CMD.store(fns.command as usize, Ordering::Release);
                                    HOST_LIVEMODS_TAP.store(fns.tap, Ordering::Release);
                                    eprintln!(
                                        "arkfix: live mods library {} (sha256 {}, gen {}) loaded in {:.2} ms",
                                        lib.display(),
                                        &hash[..12],
                                        rt.livemods_gen,
                                        load_ms
                                    );
                                    if let Some(d) = state_dir {
                                        deferred_receipt = Some((d, hash, rt.livemods_gen, load_ms, ticks));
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
        if rt.livemods_dir_cstr.is_none()
            && let Some(d) = resolve_state_dir(&mut rt)
        {
            rt.livemods_dir_cstr = CString::new(d.as_os_str().as_encoded_bytes()).ok();
            if let Some(ref c) = rt.livemods_dir_cstr {
                HOST_LIVEMODS_DIR_PTR.store(c.as_ptr() as usize, Ordering::Release);
            }
        }
        fns_opt = rt.livemods_fns;
        dir_ptr = rt.livemods_dir_cstr.as_ref().map_or(std::ptr::null(), |c| c.as_ptr());
    }

    if let Some(fns) = fns_opt
        && !dir_ptr.is_null()
    {
        unsafe { (fns.tick)(dir_ptr, gm) };
    }
    if let Some((d, hash, generation, load_ms, ticks)) = deferred_receipt {
        write_livemods_receipt(&d, &hash, generation, true, load_ms, ticks, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_gaps_log_every_swap_frame_and_only_real_stalls_otherwise() {
        let mut g = FrameGaps::new();
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        // First frame only starts the clock; a swap before the ring fills still logs (median 0).
        assert_eq!(g.on_end_frame(at(0), 0), None);
        assert_eq!(g.on_end_frame(at(33), GAP_LIVEMODS_SWAP).as_deref(), Some("arkfix: frame gap 33.0 ms (median 0.0 ms) [livemods hot swap]"));
        let mut t = 33;
        for _ in 0..FrameGaps::RING {
            t += 33;
            assert_eq!(g.on_end_frame(at(t), 0), None);
        }
        // 90 ms is under the 100 ms floor; 120 ms is a stall (>= 3x the 33 ms median).
        t += 90;
        assert_eq!(g.on_end_frame(at(t), 0), None);
        t += 120;
        assert_eq!(g.on_end_frame(at(t), 0).as_deref(), Some("arkfix: frame gap 120.0 ms (median 33.0 ms)"));
        // A second stall inside a second is not logged; a swap frame always is.
        t += 500;
        assert_eq!(g.on_end_frame(at(t), 0), None);
        t += 40;
        assert_eq!(
            g.on_end_frame(at(t), GAP_ARKFIX_SWAP | GAP_LIVEMODS_SWAP).as_deref(),
            Some("arkfix: frame gap 40.0 ms (median 33.0 ms) [arkfix + livemods hot swap]")
        );
    }

    #[test]
    fn idle_maps_do_not_log_their_slow_ticks() {
        let mut g = FrameGaps::new();
        let t0 = Instant::now();
        let mut t = 0;
        for _ in 0..=FrameGaps::RING {
            t += 333;
            assert_eq!(g.on_end_frame(t0 + Duration::from_millis(t), 0), None);
        }
        t += 900;
        assert_eq!(g.on_end_frame(t0 + Duration::from_millis(t), 0), None);
        t += 1100;
        assert!(g.on_end_frame(t0 + Duration::from_millis(t), 0).is_some());
    }

    fn tmp_lib(tag: &str, bytes: &[u8]) -> PathBuf {
        let d = std::env::temp_dir().join(format!("arkfix-prep-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("libarkfix.so");
        std::fs::write(&p, bytes).unwrap();
        p
    }

    #[test]
    fn prepare_gates_the_copy_it_opens_and_plans_against_the_active_build() {
        // Unenforced gate (no map dir) still hashes: the verdict is the copy's sha256.
        let image: &[u8] = b"\x7fELF\0arkfix_host_v1\0arkfix_activate_v1\0arkfix_deactivate_v1\0";
        let lib = tmp_lib("swap", image);
        let sha = sha256_file(&lib).unwrap();
        let p = prepare_arkfix(&lib, (1, 2), 2, "old", None);
        assert_eq!(p.verdict.as_deref(), Ok(sha.as_str()));
        assert_eq!(p.plan, ArkfixReload::Swap);
        // Not a real ELF: the open fails off the game thread and the swap reports it.
        assert!(matches!(&p.opened, Err(e) if !e.is_empty()), "{}", p.opened.as_ref().err().map_or("opened", |e| e));

        let same = prepare_arkfix(&lib, (1, 2), 2, &sha, None);
        assert_eq!(same.plan, ArkfixReload::RefreshReceipt);
        assert!(matches!(same.opened, Ok(None)));

        let legacy = tmp_lib("legacy", b"\x7fELF....\0arkfix_enabled\0arkfix_mask\0");
        let old = prepare_arkfix(&legacy, (1, 2), 2, "old", None);
        assert_eq!(old.plan, ArkfixReload::RefuseLegacy);
        assert!(matches!(old.opened, Ok(None)));

        // The worker's copy never outlives the preparation.
        let leftover = std::fs::read_dir(std::env::temp_dir())
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with(&format!("arkfix-hot-{}-2-1-2", std::process::id())));
        assert!(!leftover);
    }

    #[test]
    fn missing_library_is_refused_by_the_gate_not_swapped() {
        let gone = std::env::temp_dir().join(format!("arkfix-prep-gone-{}/libarkfix.so", std::process::id()));
        let p = prepare_arkfix(&gone, (1, 2), 2, "old", None);
        assert!(p.verdict.is_err());
        assert!(p.opened.is_err());
    }

    #[test]
    fn a_preparation_serves_only_the_library_and_build_it_was_made_for() {
        assert!(prep_job_current((10, 5), "aaa", (10, 5), "aaa"));
        // The file changed again after the worker copied it: prepare (and gate) again.
        assert!(!prep_job_current((10, 5), "aaa", (11, 0), "aaa"));
        // Another build went active meanwhile (e.g. a rollback swap): the plan is stale.
        assert!(!prep_job_current((10, 5), "aaa", (10, 5), "bbb"));
    }

    #[test]
    fn same_build_refreshes_receipt_without_reading_the_file() {
        let plan = plan_arkfix_reload("94240a161a18", "94240a161a18", || panic!("must not read the file"));
        assert_eq!(plan, ArkfixReload::RefreshReceipt);
    }

    #[test]
    fn legacy_build_is_refused_before_dlopen() {
        let legacy: &[u8] = b"\x7fELF....\0arkfix_enabled\0arkfix_mask\0";
        let plan = plan_arkfix_reload("new", "old", || bytes_have_hotswap_symbols(legacy));
        assert_eq!(plan, ArkfixReload::RefuseLegacy);
    }

    #[test]
    fn hotswap_build_with_new_hash_swaps() {
        let image: &[u8] = b"\x7fELF\0arkfix_host_v1\0arkfix_activate_v1\0arkfix_deactivate_v1\0";
        assert!(bytes_have_hotswap_symbols(image));
        assert_eq!(plan_arkfix_reload("new", "old", || bytes_have_hotswap_symbols(image)), ArkfixReload::Swap);
        assert!(!bytes_have_hotswap_symbols(b"\0arkfix_activate_v1\0"));
        assert_eq!(plan_arkfix_reload("", "", || true), ArkfixReload::Swap);
    }
}
