//! Cooperative single-threaded `ucontext_t` fiber for tick-sliced live mod loading.
//!
//! Stock `UShooterEngine::LoadGameMods` calls `LoadPackageAsync` and then spins inside a
//! synchronous `while (IsAsyncLoading()) { ProcessAsyncLoading(true, true, 7.5, 1, 0); }` loop,
//! freezing the game thread for 0.2–3.6+ seconds on large mods (and cyclic Blueprint SCCs force
//! `ULinkerLoad::CreateImport` to recurse across 1,000+ packages inside a single `Tick`).
//!
//! This module runs `ark_server_abi::world::mount_mods` on a 4 MB guarded stack (same OS thread,
//! zero data races) and yields cooperatively back to `UWorld::Tick` from `CreateImport` /
//! `CreateExport` whenever the per-tick millisecond budget expires. On every yield, UE4's
//! global loader state (~48 bytes) is swapped with clean empty state so normal ticks (including
//! any nested `StaticLoadObject`) run isolated, while GC is deferred until the mount finishes.
//!
//! Set `ARKFIX_ASYNC_MOD_LOAD=0` to disable cooperative slicing (falls back to synchronous mount).
use crate::{BIT_LOADFIX, active};
use ark_server_abi::offsets::{GENGINE, WORLD_GC_FULL_PURGE_OFF, WORLD_GC_TIMER_OFF};
use ark_server_abi::world::{game_world, mount_mods};
use game_toolkit::call::transmute_addr;
use game_toolkit::ptr::GamePtr;
use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};

// Verified Linux ShooterGameServer global addresses (`BeginLoad` 0x1d4f1f0, `EndLoad` 0x1d4f220,
// `FAsyncPackage::Tick` 0x1cbd540, `CreateImport` 0x1cc1d10, `CreateExport` 0x1cc20d0).
const GOBJ_BEGIN_LOAD_COUNT: usize = 0x595dfa0; // i32
const GIS_ASYNC_LOADING: usize = 0x5938bc0; // u8
const GACTIVE_EXPORT_ASYNC_PKG: usize = 0x59575e8; // usize
const GIMPORT_COUNT_ENDLOAD: usize = 0x595b844; // i32
const GFORCED_EXPORT_COUNT: usize = 0x595b848; // i32
const GOBJ_LOADED: usize = 0x595b850; // TArray<UObject*> (16 bytes)
const GIMPORT_DEPTH: usize = 0x5957b38; // i32
const GCURRENT_IMPORT_LINKER: usize = 0x59578a0; // usize
const GCURRENT_EXPORT_LINKER: usize = 0x5958668; // usize
const GLOADING_GAME_MODS: usize = 0x5938c3b; // u8 (verified at LoadGameMods 0xe01627)

const STACK_SIZE: usize = 4 * 1024 * 1024;
const GUARD_SIZE: usize = 4096;

pub(crate) static CREATE_IMPORT_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static CREATE_EXPORT_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static PROCESS_ASYNC_LOADING_ORIG: AtomicUsize = AtomicUsize::new(0);

static FIBER_ACTIVE: AtomicBool = AtomicBool::new(false);
static FIBER_RUNNING: AtomicBool = AtomicBool::new(false);
static FIBER_DONE: AtomicBool = AtomicBool::new(false);
/// 0 = running, 1 = ok, -1 = failed
static FIBER_STATUS: AtomicI32 = AtomicI32::new(0);
static FIBER_DEADLINE_NS: AtomicU64 = AtomicU64::new(0);
static FIBER_SLICE_START_NS: AtomicU64 = AtomicU64::new(0);
static FIBER_TOTAL_START_NS: AtomicU64 = AtomicU64::new(0);
static FIBER_MAX_SLICE_NS: AtomicU64 = AtomicU64::new(0);
static FIBER_YIELD_COUNT: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Default)]
struct LoaderGlobals {
    begin_load_count: i32,
    is_async_loading: u8,
    loading_game_mods: u8,
    active_export_pkg: usize,
    import_count_endload: i32,
    forced_export_count: i32,
    obj_loaded: [u8; 16],
    import_depth: i32,
    current_import_linker: usize,
    current_export_linker: usize,
    pgd_override: usize,
}

#[inline]
fn pgd_override_addr() -> Option<usize> {
    let engine = GamePtr::<u8>::new(GENGINE)?.read_at::<usize>(0)?;
    let singleton = GamePtr::<u8>::new(engine)?.read_at::<usize>(0x1d0)?;
    singleton.checked_add(0x30)
}

#[inline]
unsafe fn read_g<T: Copy>(addr: usize) -> T {
    GamePtr::<u8>::new(addr).and_then(|p| p.read_at::<T>(0)).unwrap_or_else(|| unsafe { std::mem::zeroed() })
}

#[inline]
unsafe fn write_g<T: Copy>(addr: usize, val: T) {
    if let Some(p) = GamePtr::<u8>::new(addr) {
        let _ = p.write_at::<T>(0, val);
    }
}

impl LoaderGlobals {
    #[inline]
    unsafe fn capture() -> Self {
        unsafe {
            Self {
                begin_load_count: read_g(GOBJ_BEGIN_LOAD_COUNT),
                is_async_loading: read_g(GIS_ASYNC_LOADING),
                loading_game_mods: read_g(GLOADING_GAME_MODS),
                active_export_pkg: read_g(GACTIVE_EXPORT_ASYNC_PKG),
                import_count_endload: read_g(GIMPORT_COUNT_ENDLOAD),
                forced_export_count: read_g(GFORCED_EXPORT_COUNT),
                obj_loaded: read_g(GOBJ_LOADED),
                import_depth: read_g(GIMPORT_DEPTH),
                current_import_linker: read_g(GCURRENT_IMPORT_LINKER),
                current_export_linker: read_g(GCURRENT_EXPORT_LINKER),
                pgd_override: pgd_override_addr().map_or(0, |a| read_g(a)),
            }
        }
    }

    #[inline]
    unsafe fn restore(&self) {
        unsafe {
            write_g(GOBJ_BEGIN_LOAD_COUNT, self.begin_load_count);
            write_g(GIS_ASYNC_LOADING, self.is_async_loading);
            write_g(GLOADING_GAME_MODS, self.loading_game_mods);
            write_g(GACTIVE_EXPORT_ASYNC_PKG, self.active_export_pkg);
            write_g(GIMPORT_COUNT_ENDLOAD, self.import_count_endload);
            write_g(GFORCED_EXPORT_COUNT, self.forced_export_count);
            write_g(GOBJ_LOADED, self.obj_loaded);
            write_g(GIMPORT_DEPTH, self.import_depth);
            write_g(GCURRENT_IMPORT_LINKER, self.current_import_linker);
            write_g(GCURRENT_EXPORT_LINKER, self.current_export_linker);
            if let Some(a) = pgd_override_addr() {
                write_g(a, self.pgd_override);
            }
        }
    }
}

struct FiberState {
    stack_base: *mut c_void,
    main_ctx: libc::ucontext_t,
    fiber_ctx: libc::ucontext_t,
    fiber_globals: LoaderGlobals,
    main_globals: LoaderGlobals,
    wanted: Vec<u64>,
    always_rescan: bool,
    gc_saved: Option<(usize, f32, u8)>,
    last_err: Option<String>,
    mount_ms: f64,
}

struct FiberCell(UnsafeCell<Option<FiberState>>);
// Strictly game-thread only (guarded by arkfix/livemods single-threaded tick contract).
unsafe impl Sync for FiberCell {}

static FIBER: FiberCell = FiberCell(UnsafeCell::new(None));

#[inline]
fn now_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    (ts.tv_sec as u64) * 1_000_000_000 + (ts.tv_nsec as u64)
}

#[inline]
fn async_enabled() -> bool {
    if !active(BIT_LOADFIX) {
        return false;
    }
    match std::env::var("ARKFIX_ASYNC_MOD_LOAD") {
        Ok(v) => {
            let t = v.trim();
            !(t == "0" || t.eq_ignore_ascii_case("false") || t.eq_ignore_ascii_case("off"))
        }
        Err(_) => true,
    }
}

fn suppress_gc(st: &mut FiberState) {
    let Some(world) = GamePtr::<u8>::new(game_world()) else { return };
    if st.gc_saved.is_none()
        && let (Some(timer), Some(full)) = (world.read_at::<f32>(WORLD_GC_TIMER_OFF), world.read_at::<u8>(WORLD_GC_FULL_PURGE_OFF))
    {
        st.gc_saved = Some((world.addr(), timer, full));
    }
    // Always re-clear because `UShooterEngine::LoadGameMods` calls `ForceGarbageCollection(GWorld, true)`
    // at entry, which sets `world+0xa94 = 1` and would otherwise trigger `CollectGarbage` on the next
    // yielded `UWorld::Tick` (freeing the fiber's in-progress `PrimalGameDataOverride`).
    let _ = world.write_at::<f32>(WORLD_GC_TIMER_OFF, 3600.0);
    let _ = world.write_at::<u8>(WORLD_GC_FULL_PURGE_OFF, 0);
}

fn restore_gc(st: &mut FiberState) {
    if let Some((world_addr, timer, full)) = st.gc_saved.take()
        && let Some(world) = GamePtr::<u8>::new(world_addr)
    {
        let _ = world.write_at::<f32>(WORLD_GC_TIMER_OFF, timer);
        let _ = world.write_at::<u8>(WORLD_GC_FULL_PURGE_OFF, full);
    }
}

unsafe fn free_stack(base: *mut c_void) {
    if !base.is_null() && base != libc::MAP_FAILED {
        unsafe { libc::munmap(base, GUARD_SIZE + STACK_SIZE) };
    }
}

extern "C" fn fiber_entry() {
    let (wanted, rescan) = unsafe {
        let Some(st) = (*FIBER.0.get()).as_ref() else { return };
        (st.wanted.clone(), st.always_rescan)
    };
    let res = mount_mods(&wanted, rescan);
    unsafe {
        if let Some(st) = (*FIBER.0.get()).as_mut() {
            match res {
                Ok(ms) => {
                    st.mount_ms = ms;
                    st.last_err = None;
                    FIBER_STATUS.store(1, Ordering::Release);
                }
                Err(e) => {
                    st.last_err = Some(e);
                    FIBER_STATUS.store(-1, Ordering::Release);
                }
            }
            FIBER_ACTIVE.store(false, Ordering::Release);
            FIBER_DONE.store(true, Ordering::Release);
            libc::swapcontext(&mut st.fiber_ctx, &st.main_ctx);
        }
    }
}

#[inline]
fn yield_if_due() {
    if !FIBER_ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    let deadline = FIBER_DEADLINE_NS.load(Ordering::Relaxed);
    if now_ns() < deadline {
        return;
    }
    unsafe {
        let Some(st) = (*FIBER.0.get()).as_mut() else { return };
        st.fiber_globals = LoaderGlobals::capture();
        st.main_globals.restore();
        suppress_gc(st);
        FIBER_ACTIVE.store(false, Ordering::Release);
        FIBER_YIELD_COUNT.fetch_add(1, Ordering::Relaxed);
        libc::swapcontext(&mut st.fiber_ctx, &mut st.main_ctx);
    }
}

pub(crate) extern "C" fn hook_create_import(this: usize, index: i32) -> usize {
    yield_if_due();
    let orig: extern "C" fn(usize, i32) -> usize = unsafe { transmute_addr(CREATE_IMPORT_ORIG.load(Ordering::Relaxed)) };
    orig(this, index)
}

pub(crate) extern "C" fn hook_create_export(this: usize, index: i32) -> usize {
    yield_if_due();
    let orig: extern "C" fn(usize, i32) -> usize = unsafe { transmute_addr(CREATE_EXPORT_ORIG.load(Ordering::Relaxed)) };
    orig(this, index)
}

/// Prevents `UWorld::Tick`'s `ProcessAsyncLoading` from ticking (and finalizing/resetting)
/// the same `FAsyncPackage` / `ULinkerLoad` while our cooperative fiber is paused between ticks.
pub(crate) extern "C" fn hook_process_async_loading(
    use_time_limit: u8,
    use_full_time_limit: u8,
    time_limit: f32,
    max_packages: i32,
    package_name: u64,
) -> i32 {
    if FIBER_RUNNING.load(Ordering::Relaxed) && !FIBER_ACTIVE.load(Ordering::Relaxed) {
        return 2; // EAsyncPackageState::Complete (idle while fiber owns async loading)
    }
    let orig: extern "C" fn(u8, u8, f32, i32, u64) -> i32 =
        unsafe { transmute_addr(PROCESS_ASYNC_LOADING_ORIG.load(Ordering::Relaxed)) };
    orig(use_time_limit, use_full_time_limit, time_limit, max_packages, package_name)
}

/// Starts a cooperative tick-sliced `mount_mods` job on the game thread.
/// Returns `0` on success, `-2` if async mode is disabled or hooks aren't installed,
/// `-3` if another async mount is already running, `-4` on mmap/getcontext failure.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn arkfix_mount_mods_async_start(ids_ptr: *const u64, ids_len: usize, always_rescan: u8) -> i32 {
    if !async_enabled()
        || CREATE_IMPORT_ORIG.load(Ordering::Acquire) == 0
        || CREATE_EXPORT_ORIG.load(Ordering::Acquire) == 0
        || PROCESS_ASYNC_LOADING_ORIG.load(Ordering::Acquire) == 0
    {
        return -2;
    }
    if FIBER_RUNNING.load(Ordering::Acquire) {
        return -3;
    }
    let wanted = if ids_ptr.is_null() || ids_len == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(ids_ptr, ids_len) }.to_vec()
    };
    let stack_base = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            GUARD_SIZE + STACK_SIZE,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if stack_base == libc::MAP_FAILED || stack_base.is_null() {
        return -4;
    }
    if unsafe { libc::mprotect(stack_base, GUARD_SIZE, libc::PROT_NONE) } != 0 {
        unsafe { free_stack(stack_base) };
        return -4;
    }
    let mut fiber_ctx: libc::ucontext_t = unsafe { std::mem::zeroed() };
    if unsafe { libc::getcontext(&mut fiber_ctx) } != 0 {
        unsafe { free_stack(stack_base) };
        return -4;
    }
    fiber_ctx.uc_stack.ss_sp = unsafe { stack_base.byte_add(GUARD_SIZE) };
    fiber_ctx.uc_stack.ss_size = STACK_SIZE;
    fiber_ctx.uc_link = std::ptr::null_mut();
    unsafe { libc::makecontext(&mut fiber_ctx, fiber_entry, 0) };

    let mut st = FiberState {
        stack_base,
        main_ctx: unsafe { std::mem::zeroed() },
        fiber_ctx,
        fiber_globals: LoaderGlobals::default(),
        main_globals: unsafe { LoaderGlobals::capture() },
        wanted,
        always_rescan: always_rescan != 0,
        gc_saved: None,
        last_err: None,
        mount_ms: 0.0,
    };
    suppress_gc(&mut st);

    unsafe {
        if let Some(old) = (*FIBER.0.get()).take() {
            free_stack(old.stack_base);
        }
        *FIBER.0.get() = Some(st);
    }
    FIBER_STATUS.store(0, Ordering::Release);
    FIBER_DONE.store(false, Ordering::Release);
    FIBER_TOTAL_START_NS.store(now_ns(), Ordering::Release);
    FIBER_MAX_SLICE_NS.store(0, Ordering::Release);
    FIBER_YIELD_COUNT.store(0, Ordering::Release);
    FIBER_RUNNING.store(true, Ordering::Release);
    0
}

/// Runs one cooperative slice (up to `budget_ms`) of the active async mount.
/// Returns `0` while still running, `1` when done ok, `-1` when failed, `-2` if none running.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn arkfix_mount_mods_async_poll(
    budget_ms: f64,
    out_total_ms: *mut f64,
    out_max_slice_ms: *mut f64,
) -> i32 {
    if !FIBER_RUNNING.load(Ordering::Acquire) {
        return -2;
    }
    let budget_ns = (budget_ms.clamp(1.0, 50.0) * 1_000_000.0) as u64;
    let slice_start = now_ns();
    FIBER_SLICE_START_NS.store(slice_start, Ordering::Release);
    FIBER_DEADLINE_NS.store(slice_start + budget_ns, Ordering::Release);

    unsafe {
        let Some(st) = (*FIBER.0.get()).as_mut() else {
            FIBER_RUNNING.store(false, Ordering::Release);
            return -2;
        };
        st.main_globals = LoaderGlobals::capture();
        st.fiber_globals.restore();
        FIBER_ACTIVE.store(true, Ordering::Release);
        libc::swapcontext(&mut st.main_ctx, &mut st.fiber_ctx);
        FIBER_ACTIVE.store(false, Ordering::Release);
    }

    let slice_ns = now_ns().saturating_sub(FIBER_SLICE_START_NS.load(Ordering::Relaxed));
    let slice_ms = slice_ns as f64 / 1_000_000.0;
    if slice_ms > 35.0 {
        eprintln!(
            "arkfix: async mod mount slow slice={slice_ms:.1} ms at yield={}",
            FIBER_YIELD_COUNT.load(Ordering::Relaxed)
        );
    }
    let prev_max = FIBER_MAX_SLICE_NS.load(Ordering::Relaxed);
    if slice_ns > prev_max {
        FIBER_MAX_SLICE_NS.store(slice_ns, Ordering::Relaxed);
    }
    let max_slice_ms = FIBER_MAX_SLICE_NS.load(Ordering::Relaxed) as f64 / 1_000_000.0;
    let total_ms = now_ns().saturating_sub(FIBER_TOTAL_START_NS.load(Ordering::Relaxed)) as f64 / 1_000_000.0;
    if !out_total_ms.is_null() {
        unsafe { *out_total_ms = total_ms };
    }
    if !out_max_slice_ms.is_null() {
        unsafe { *out_max_slice_ms = max_slice_ms };
    }

    if FIBER_DONE.load(Ordering::Acquire) {
        let status = FIBER_STATUS.load(Ordering::Acquire);
        let yields = FIBER_YIELD_COUNT.load(Ordering::Relaxed);
        unsafe {
            if let Some(mut st) = (*FIBER.0.get()).take() {
                let new_pgd = match pgd_override_addr() {
                    Some(a) => Some(read_g::<usize>(a)),
                    None => None,
                };
                st.main_globals.restore();
                if let (Some(a), Some(pgd)) = (pgd_override_addr(), new_pgd) {
                    write_g(a, pgd);
                }
                restore_gc(&mut st);
                if let Some(e) = &st.last_err {
                    eprintln!("arkfix: async mod mount failed after {total_ms:.1} ms ({yields} yields): {e}");
                } else {
                    eprintln!(
                        "arkfix: async mod mount finished in {total_ms:.1} ms (max_slice={max_slice_ms:.1} ms, yields={yields}, work={:.1} ms)",
                        st.mount_ms
                    );
                }
                free_stack(st.stack_base);
            }
        }
        FIBER_RUNNING.store(false, Ordering::Release);
        return if status == 1 { 1 } else { -1 };
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yield_is_noop_when_fiber_inactive() {
        FIBER_ACTIVE.store(false, Ordering::Release);
        yield_if_due();
        assert!(!FIBER_RUNNING.load(Ordering::Relaxed));
    }
}
