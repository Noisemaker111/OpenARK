//! Zero-TLS, zero-RefCell static cells and 1-cycle x86_64 `fs:0` game-thread identity check.
//! Eliminates `-fPIC` cdylib `__tls_get_addr@PLT` calls and `RefCell` borrow-flag overhead on
//! every tick, tick-group boundary, and `SYS_gettid` call on the single UE4 game thread.
use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

static GT_FS_BASE: AtomicUsize = AtomicUsize::new(0);
static GT_TID: AtomicI64 = AtomicI64::new(0);

/// Reads the current thread's glibc TCB self-pointer (`fs:0` on x86_64 Linux) in 1 instruction
/// with zero syscalls and zero `__tls_get_addr@PLT` (safe in both `LD_PRELOAD` and `dlopen`).
#[inline(always)]
pub(crate) fn current_fs_base() -> usize {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        let v: usize;
        core::arch::asm!("mov {}, fs:0", out(reg) v, options(nomem, nostack, preserves_flags));
        v
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        0
    }
}

/// Records the calling thread as the UE4 game thread (called at `start_frame`).
#[inline(always)]
pub(crate) fn register_game_thread() {
    if GT_FS_BASE.load(Ordering::Relaxed) == 0 {
        register_game_thread_slow();
    }
}

#[cold]
fn register_game_thread_slow() {
    let fs = current_fs_base();
    if fs != 0 {
        let tid = unsafe { libc::syscall(libc::SYS_gettid) } as i64;
        GT_TID.store(tid, Ordering::Relaxed);
        GT_FS_BASE.store(fs, Ordering::Release);
    }
}

/// Returns `true` iff the calling thread is the registered UE4 game thread (2 instructions).
#[inline(always)]
pub(crate) fn is_game_thread() -> bool {
    let gt = GT_FS_BASE.load(Ordering::Relaxed);
    gt != 0 && current_fs_base() == gt
}

/// Returns the cached Linux TID in 3 instructions when called on the UE4 game thread.
#[inline(always)]
pub(crate) fn game_thread_tid_fast() -> Option<i64> {
    let gt = GT_FS_BASE.load(Ordering::Relaxed);
    if gt != 0 && current_fs_base() == gt {
        let tid = GT_TID.load(Ordering::Relaxed);
        if tid != 0 {
            return Some(tid);
        }
    }
    None
}

/// Const-initialized static cell strictly owned by the single UE4 game thread.
pub(crate) struct GtConstCell<T> {
    val: UnsafeCell<T>,
}

unsafe impl<T> Sync for GtConstCell<T> {}

impl<T> GtConstCell<T> {
    pub(crate) const fn new(val: T) -> Self {
        Self { val: UnsafeCell::new(val) }
    }

    #[inline(always)]
    pub(crate) unsafe fn get(&self) -> &T {
        unsafe { &*self.val.get() }
    }

    #[inline(always)]
    pub(crate) unsafe fn get_mut(&self) -> &mut T {
        unsafe { &mut *self.val.get() }
    }
}

/// Lazily heap-initialized static cell strictly owned by the single UE4 game thread.
pub(crate) struct GtLazyCell<T> {
    val: UnsafeCell<Option<T>>,
}

unsafe impl<T> Sync for GtLazyCell<T> {}

impl<T> GtLazyCell<T> {
    pub(crate) const fn new() -> Self {
        Self { val: UnsafeCell::new(None) }
    }

    #[inline(always)]
    pub(crate) unsafe fn get_or_init(&self, init: impl FnOnce() -> T) -> &mut T {
        let opt = unsafe { &mut *self.val.get() };
        if opt.is_none() {
            *opt = Some(init());
        }
        unsafe { opt.as_mut().unwrap_unchecked() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fs_base_and_gt_tid_match_current_thread_and_reject_other_threads() {
        let fs = current_fs_base();
        assert_ne!(fs, 0);
        register_game_thread();
        assert!(is_game_thread());
        let expected_tid = unsafe { libc::syscall(libc::SYS_gettid) } as i64;
        assert_eq!(game_thread_tid_fast(), Some(expected_tid));

        let other_is_gt = std::thread::spawn(|| (is_game_thread(), game_thread_tid_fast()))
            .join()
            .unwrap();
        assert_eq!(other_is_gt, (false, None));
    }
}
