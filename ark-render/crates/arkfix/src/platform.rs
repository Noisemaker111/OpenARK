//! Low-level OS/engine micro-fixes: cached NumberOfCores, inline DuringPhysxTick, TLS SYS_gettid, RTHeartBeat, FMallocAnsi, 10 Hz repopulation.
use crate::gt_cell::{GtConstCell, game_thread_tid_fast};
use crate::{BIT_CORES, BIT_FAST_GETTID, BIT_FAST_REPOP, BIT_GT_FAST_PATH, BIT_HEARTBEAT, BIT_INLINE_UNSTASIS, active, active_gt_fast, hotswap};
use ark_server_abi::offsets::{HEARTBEAT_RUN_FLAG, SYSCALL_GOT, SYSCALL_PLT};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::time::Instant;

// ---------------------------------------------------------------------------
// FUnixPlatformMisc::NumberOfCores (0x1b7c5a0) + FTickWorldSettingsDuringPhysics::ExecuteTick (0x299c080)
// ---------------------------------------------------------------------------
pub(crate) static CORES_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
pub(crate) static DURING_PHYSX_ORIG: AtomicUsize = AtomicUsize::new(0);
static CORES: AtomicI32 = AtomicI32::new(0);

static IN_DURING_PHYSX_TICK: AtomicBool = AtomicBool::new(false);

pub(crate) extern "C" fn number_of_cores() -> i32 {
    let original: extern "C" fn() -> i32 = unsafe { std::mem::transmute(CORES_ORIGINAL.load(Ordering::Relaxed)) };
    if IN_DURING_PHYSX_TICK.load(Ordering::Relaxed)
        && crate::gt_cell::is_game_thread()
        && active_gt_fast(BIT_INLINE_UNSTASIS)
    {
        // Takes AWorldSettings::DuringPhysxTick's built-in inline FUnstasisRangeCheck
        // path (< 3 cores) instead of spawning TaskGraphNP tasks & blocking on futexes.
        return 1;
    }
    if !active_gt_fast(BIT_CORES) {
        return original();
    }
    let n = CORES.load(Ordering::Relaxed);
    if n > 0 {
        return n;
    }
    // ARKFIX_CORES sizes the engine's thread pools for a box shared by several maps.
    let n = std::env::var("ARKFIX_CORES")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|&n| n > 0)
        .unwrap_or_else(|| original());
    CORES.store(n, Ordering::Relaxed);
    n
}

pub(crate) extern "C" fn during_physx_execute_tick(this: usize, delta: f32, tick_type: i32, thread: i32, completion: usize) {
    let original: extern "C" fn(usize, f32, i32, i32, usize) =
        unsafe { std::mem::transmute(DURING_PHYSX_ORIG.load(Ordering::Relaxed)) };
    if this != 0 {
        let ws = unsafe { *((this + 0x40) as *const usize) };
        if ws != 0 {
            unsafe { (*hotswap::host().live_world_settings).store(ws, Ordering::Relaxed) };
        }
    }
    IN_DURING_PHYSX_TICK.store(true, Ordering::Relaxed);
    original(this, delta, tick_type, thread, completion);
    IN_DURING_PHYSX_TICK.store(false, Ordering::Relaxed);
}

// ---------------------------------------------------------------------------
// FRenderingThreadTickHeartbeat::Run (0x22b63c0) — headless server spin replacement
// ---------------------------------------------------------------------------
pub(crate) extern "C" fn rt_heartbeat_run(_this: usize) -> u32 {
    while unsafe { std::ptr::read_volatile(HEARTBEAT_RUN_FLAG as *const u8) } != 0 {
        let ms = if active(BIT_HEARTBEAT) { 250 } else { 4 };
        let ts = libc::timespec { tv_sec: 0, tv_nsec: ms * 1_000_000 };
        unsafe { libc::nanosleep(&ts, std::ptr::null_mut()) };
    }
    0
}

// ---------------------------------------------------------------------------
// Zero-syscall SYS_gettid across all 53 syscall@plt sites (IsInGameThread, etc.)
// ---------------------------------------------------------------------------
#[unsafe(no_mangle)]
static REAL_SYSCALL_PTR: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static CACHED_TID: Cell<i64> = const { Cell::new(0) };
}

#[unsafe(no_mangle)]
extern "C" fn arkfix_fast_gettid() -> i64 {
    if active_gt_fast(BIT_GT_FAST_PATH)
        && active_gt_fast(BIT_FAST_GETTID)
        && let Some(tid) = game_thread_tid_fast()
    {
        return tid;
    }
    if !active(BIT_FAST_GETTID) {
        let real: extern "C" fn(i64) -> i64 = unsafe { std::mem::transmute(REAL_SYSCALL_PTR.load(Ordering::Relaxed)) };
        return real(libc::SYS_gettid);
    }
    CACHED_TID.with(|c| {
        let tid = c.get();
        if tid != 0 {
            return tid;
        }
        let real: extern "C" fn(i64) -> i64 = unsafe { std::mem::transmute(REAL_SYSCALL_PTR.load(Ordering::Relaxed)) };
        let t = real(libc::SYS_gettid);
        c.set(t);
        t
    })
}

std::arch::global_asm!(
    ".globl arkfix_syscall_trampoline",
    ".type arkfix_syscall_trampoline, @function",
    "arkfix_syscall_trampoline:",
    "cmp rdi, 186",
    "je 2f",
    "mov r11, qword ptr [rip + {real}@GOTPCREL]",
    "jmp qword ptr [r11]",
    "2:",
    "jmp {fast}@PLT",
    real = sym REAL_SYSCALL_PTR,
    fast = sym arkfix_fast_gettid,
);

unsafe extern "C" {
    fn arkfix_syscall_trampoline();
}

pub(crate) unsafe fn install_fast_gettid(real: usize) -> Result<(), &'static str> {
    let plt = unsafe { std::slice::from_raw_parts(SYSCALL_PLT as *const u8, 6) };
    if plt != [0xff, 0x25, 0x8a, 0xd5, 0x1d, 0x05] {
        return Err("syscall@plt bytes don't match this build");
    }
    if real == 0 {
        return Err("real syscall address is null");
    }
    REAL_SYSCALL_PTR.store(real, Ordering::Release);
    unsafe {
        (*(SYSCALL_GOT as *const AtomicUsize)).store(arkfix_syscall_trampoline as *const () as usize, Ordering::Release);
    }
    Ok(())
}

/// Patches `FMallocAnsi::IsInternallyThreadSafe` (0x1b542f0) `xor eax,eax; ret` -> `mov al,1; ret`.
/// Safe when libjemalloc2 / libmimalloc2 is preloaded; skips `FMallocThreadSafeProxy` mutex.
pub(crate) unsafe fn install_ansi_threadsafe() -> Result<(), &'static str> {
    let addr = 0x1b542f0usize;
    let cur = unsafe { std::slice::from_raw_parts(addr as *const u8, 3) };
    if cur == [0xb0, 0x01, 0xc3] {
        return Ok(());
    }
    if cur != [0x31, 0xc0, 0xc3] {
        return Err("FMallocAnsi::IsInternallyThreadSafe bytes don't match");
    }
    let page = addr & !4095;
    unsafe {
        if libc::mprotect(page as *mut libc::c_void, 4096, libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC) != 0 {
            return Err("mprotect failed");
        }
        std::ptr::copy_nonoverlapping([0xb0u8, 0x01, 0xc3].as_ptr(), addr as *mut u8, 3);
        libc::mprotect(page as *mut libc::c_void, 4096, libc::PROT_READ | libc::PROT_EXEC);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// AShooterGameMode::CheckForRepopulation (0xe7adb0) — 10 Hz instead of 120 Hz
// ---------------------------------------------------------------------------
pub(crate) static CHECK_REPOP_ORIG: AtomicUsize = AtomicUsize::new(0);

static LAST_REPOP: GtConstCell<Option<Instant>> = GtConstCell::new(None);

pub(crate) extern "C" fn fast_check_repopulation(gm: usize) {
    let original: extern "C" fn(usize) = unsafe { std::mem::transmute(CHECK_REPOP_ORIG.load(Ordering::Relaxed)) };
    // Stock checks 50 harvested nodes a frame; with the stock cadence, a stock step (stock_cadence.rs).
    if !crate::stock_cadence::step_due() {
        return;
    }
    if !active_gt_fast(BIT_FAST_REPOP) {
        original(gm);
        return;
    }
    let now = Instant::now();
    let slot = unsafe { LAST_REPOP.get_mut() };
    let due = match *slot {
        Some(t) if now.duration_since(t).as_millis() < 100 => false,
        _ => {
            *slot = Some(now);
            true
        }
    };
    if due {
        original(gm);
    }
}
