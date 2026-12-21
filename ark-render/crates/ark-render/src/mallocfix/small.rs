//! Gameplay small allocations. Only the client GMalloc instance changes its
//! dispatch table. Native pointers keep their original owner, including during
//! a control interval or after a payload swap. No allocation metadata is read
//! before a possibly foreign pointer.
use super::{CLASS_SIZES, SYM_GMALLOC, size_to_class};
use game_toolkit::call::{fn_addr, transmute_addr};
use game_toolkit::ptr::GamePtr;
use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::*};
use windows_sys::Win32::System::{
    Kernel::SLIST_HEADER,
    Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc},
    Threading::{InitializeSListHead, InterlockedPopEntrySList, InterlockedPushEntrySList},
};

const BINS: usize = 23; // 16 .. 2048 bytes, all multiples of 16
const PER_BIN: usize = 512 * 1024;
const TOTAL: usize = BINS * PER_BIN;
const HOT: usize = 32;
type Ptr = *mut c_void;
type Allocate = unsafe extern "system" fn(Ptr, usize, u32) -> Ptr;
type Resize = unsafe extern "system" fn(Ptr, Ptr, usize, u32) -> Ptr;
type Release = unsafe extern "system" fn(Ptr, Ptr);
type Tracked = unsafe extern "system" fn(Ptr, usize, *mut u8, u32) -> Ptr;
type ResizeTracked = unsafe extern "system" fn(Ptr, Ptr, usize, *mut u8, u32) -> Ptr;
type FreeTracked = unsafe extern "system" fn(Ptr, Ptr, *mut u8);
type Size = unsafe extern "system" fn(Ptr, Ptr, *mut usize) -> u8;

#[repr(align(64))]
struct Bin {
    shared: UnsafeCell<SLIST_HEADER>,
    next: AtomicUsize,
}
// Windows guarantees concurrent push/pop with 16-byte alignment. The head is
// initialized before publication, and entries are never unmapped or repurposed
// for another size class during this process.
unsafe impl Sync for Bin {}
impl Bin {
    fn new() -> Self {
        let b = Self {
            shared: UnsafeCell::new(unsafe { std::mem::zeroed() }),
            next: AtomicUsize::new(0),
        };
        unsafe { InitializeSListHead(b.shared.get()) };
        b
    }
    fn take(&self, start: usize, stride: usize) -> Ptr {
        let p = unsafe { InterlockedPopEntrySList(self.shared.get()) };
        if !p.is_null() {
            return p.cast();
        }
        if self.next.load(Relaxed) > PER_BIN - stride {
            return std::ptr::null_mut();
        }
        let offset = self.next.fetch_add(stride, Relaxed);
        if offset <= PER_BIN - stride {
            (start + offset) as Ptr
        } else {
            std::ptr::null_mut()
        }
    }
    unsafe fn put(&self, p: Ptr) {
        unsafe { InterlockedPushEntrySList(self.shared.get(), p.cast()) };
    }
}

struct Local {
    count: [u8; BINS],
    stack: [[usize; HOT]; BINS],
}
impl Local {
    const fn new() -> Self {
        Self {
            count: [0; BINS],
            stack: [[0; HOT]; BINS],
        }
    }
    fn pop(&mut self, bin: usize) -> Option<Ptr> {
        let n = self.count[bin].checked_sub(1)?;
        self.count[bin] = n;
        Some(self.stack[bin][n as usize] as Ptr)
    }
    fn push(&mut self, bin: usize, p: Ptr) -> bool {
        let n = self.count[bin] as usize;
        if n == HOT {
            return false;
        }
        self.stack[bin][n] = p as usize;
        self.count[bin] += 1;
        true
    }
}
impl Drop for Local {
    fn drop(&mut self) {
        if let Some(pool) = POOL.get() {
            for bin in 0..BINS {
                while let Some(p) = self.pop(bin) {
                    unsafe { pool.bins[bin].put(p) };
                }
            }
        }
    }
}
thread_local! { static LOCAL: UnsafeCell<Local> = const { UnsafeCell::new(Local::new()) }; }

struct Pool {
    start: usize,
    bins: [Bin; BINS],
    // MSVC complete-object locator, followed by the 19 FMalloc slots.
    table: [usize; 20],
    alloc: Allocate,
    resize: Resize,
    release: Release,
    tracked: Tracked,
    resize_tracked: ResizeTracked,
    free_tracked: FreeTracked,
    size: Size,
}
static POOL: OnceLock<Pool> = OnceLock::new();
static ENABLED: AtomicBool = AtomicBool::new(false);
static INSTALLED: AtomicBool = AtomicBool::new(false);
impl Pool {
    #[inline]
    fn owner(&self, p: Ptr) -> Option<usize> {
        let offset = (p as usize).wrapping_sub(self.start);
        (offset < TOTAL).then_some(offset / PER_BIN)
    }
    fn take(&self, bin: usize) -> Ptr {
        // The TLS borrow never crosses an external call. During thread
        // destruction try_with fails and the Windows list remains available.
        LOCAL
            .try_with(|c| unsafe { (*c.get()).pop(bin) })
            .ok()
            .flatten()
            .unwrap_or_else(|| self.bins[bin].take(self.start + bin * PER_BIN, CLASS_SIZES[bin]))
    }
    unsafe fn put(&self, bin: usize, p: Ptr) {
        if !LOCAL.try_with(|c| unsafe { (*c.get()).push(bin, p) }).unwrap_or(false) {
            unsafe { self.bins[bin].put(p) };
        }
    }
}
#[inline]
fn pool() -> &'static Pool {
    // All callers are published by a release CAS after POOL.set succeeds.
    POOL.get().expect("published allocation table")
}
unsafe extern "system" fn alloc(this: Ptr, size: usize, align: u32) -> Ptr {
    let h = pool();
    if size <= CLASS_SIZES[BINS - 1] && align <= 16 && ENABLED.load(Relaxed) {
        let p = h.take(size_to_class(size));
        if !p.is_null() {
            return p;
        }
    }
    unsafe { (h.alloc)(this, size, align) }
}
unsafe extern "system" fn release(this: Ptr, p: Ptr) {
    let h = pool();
    if let Some(bin) = h.owner(p) {
        unsafe { h.put(bin, p) }
    } else {
        unsafe { (h.release)(this, p) }
    }
}
unsafe extern "system" fn resize(this: Ptr, p: Ptr, size: usize, align: u32) -> Ptr {
    let h = pool();
    if p.is_null() && size != 0 {
        return unsafe { alloc(this, size, align) };
    }
    let Some(bin) = h.owner(p) else {
        return unsafe { (h.resize)(this, p, size, align) };
    };
    if size == 0 {
        unsafe { h.put(bin, p) };
        return std::ptr::null_mut();
    }
    if size <= CLASS_SIZES[bin] && align <= 16 && size_to_class(size) == bin {
        return p;
    }
    let new = unsafe { alloc(this, size, align) };
    if !new.is_null() {
        unsafe {
            std::ptr::copy_nonoverlapping(p.cast::<u8>(), new.cast(), size.min(CLASS_SIZES[bin]));
            h.put(bin, p);
        }
    }
    new
}
unsafe extern "system" fn size_of_block(this: Ptr, p: Ptr, out: *mut usize) -> u8 {
    let h = pool();
    if let Some(bin) = h.owner(p) {
        if out.is_null() {
            return 0;
        }
        unsafe { *out = CLASS_SIZES[bin] };
        1
    } else {
        unsafe { (h.size)(this, p, out) }
    }
}
// MallocTrack/FreeTrack signal the native 3264-byte bin only. Pool blocks
// are always smaller. A tracked resize moves to the native allocator and
// accumulates the original allocation bit without overwriting other flags.
unsafe extern "system" fn free_tracked(this: Ptr, p: Ptr, flag: *mut u8) {
    let h = pool();
    if let Some(bin) = h.owner(p) {
        unsafe { h.put(bin, p) }
    } else {
        unsafe { (h.free_tracked)(this, p, flag) }
    }
}
unsafe extern "system" fn resize_tracked(this: Ptr, p: Ptr, size: usize, flags: *mut u8, align: u32) -> Ptr {
    let h = pool();
    let Some(bin) = h.owner(p) else {
        return unsafe { (h.resize_tracked)(this, p, size, flags, align) };
    };
    if size == 0 {
        unsafe { h.put(bin, p) };
        return std::ptr::null_mut();
    }
    let mut tag = 0;
    let new = unsafe { (h.tracked)(this, size, &mut tag, align) };
    if !new.is_null() {
        unsafe {
            if tag != 0 && !flags.is_null() {
                *flags |= 2;
            }
            std::ptr::copy_nonoverlapping(p.cast::<u8>(), new.cast(), size.min(CLASS_SIZES[bin]));
            h.put(bin, p);
        }
    }
    new
}

fn install() -> Result<(), &'static str> {
    if !crate::in_shootergame()
        || crate::host::is_hotswap()
        || crate::has_switch("-noarkmalloc")
        || crate::has_switch("-noarkcpufix")
        || !crate::opt_on(crate::ids::BOOT_MALLOCFIX)
    {
        return Err("disabled");
    }
    let symbols = crate::symbols().ok_or("no symbols")?;
    let address = |name: &str| {
        symbols
            .rva(name)
            .map(|r| crate::exe_base() + r as usize)
            .ok_or("missing allocator symbol")
    };
    let instance = GamePtr::<usize>::new(address(SYM_GMALLOC)?)
        .and_then(|p| p.read_at::<usize>(0))
        .ok_or("invalid allocator global")?;
    if instance == 0 || !instance.is_multiple_of(std::mem::align_of::<AtomicUsize>()) {
        return Err("allocator not initialized");
    }
    // Never alter the shared image table. Only accept the original, concrete
    // FMallocBinned layout from this executable, never another allocator/proxy.
    let instance = GamePtr::<AtomicUsize>::new(instance).ok_or("invalid allocator")?;
    // The live GMalloc object is process-global, aligned and never reclaimed.
    let vptr = unsafe { &*instance.as_ptr() };
    let vt = vptr.load(Acquire);
    if vt != address("??_7FMallocBinned@@6B@")? {
        return Err("not native binned");
    }
    let mut table = GamePtr::<usize>::new(vt - size_of::<usize>())
        .and_then(|p| p.read_at::<[usize; 20]>(0))
        .ok_or("invalid table")?;
    for (slot, name) in [
        (3, "?Malloc@FMallocBinned@@UEAAPEAX_KI@Z"),
        (4, "?Realloc@FMallocBinned@@UEAAPEAXPEAX_KI@Z"),
        (5, "?Free@FMallocBinned@@UEAAXPEAX@Z"),
        (6, "?MallocTrack@FMallocBinned@@UEAAPEAX_KAEA_NI@Z"),
        (7, "?ReallocTrack@FMallocBinned@@UEAAPEAXPEAX_KAEAEI@Z"),
        (8, "?FreeTrack@FMallocBinned@@UEAAXPEAXAEA_N@Z"),
        (14, "?GetAllocationSize@FMallocBinned@@UEAA_NPEAXAEA_K@Z"),
        (18, "?GetDescriptiveName@FMallocBinned@@UEAAPEB_WXZ"),
    ] {
        if table[slot + 1] != address(name)? {
            return Err("unexpected allocator dispatch");
        }
    }
    let native = table;
    table[4] = fn_addr(alloc as Allocate);
    table[5] = fn_addr(resize as Resize);
    table[6] = fn_addr(release as Release);
    table[8] = fn_addr(resize_tracked as ResizeTracked);
    table[9] = fn_addr(free_tracked as FreeTracked);
    table[15] = fn_addr(size_of_block as Size);
    // A game allocation can outlive signed payload changes. Keep this one
    // allocator generation mapped for all outstanding pointers until exit.
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN, GetModuleHandleExW,
    };
    let mut module = std::ptr::null_mut();
    if unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
            GamePtr::<u16>::new(fn_addr(alloc as Allocate))
                .ok_or("invalid code address")?
                .as_ptr(),
            &mut module,
        )
    } == 0
    {
        return Err("pin failed");
    }
    let start = unsafe { VirtualAlloc(std::ptr::null(), TOTAL, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
    if start == 0 {
        return Err("no pool");
    }
    let bridge = unsafe {
        Pool {
            start,
            table,
            bins: std::array::from_fn(|_| Bin::new()),
            alloc: transmute_addr::<Allocate>(native[4]),
            resize: transmute_addr::<Resize>(native[5]),
            release: transmute_addr::<Release>(native[6]),
            tracked: transmute_addr::<Tracked>(native[7]),
            resize_tracked: transmute_addr::<ResizeTracked>(native[8]),
            free_tracked: transmute_addr::<FreeTracked>(native[9]),
            size: transmute_addr::<Size>(native[15]),
        }
    };
    POOL.set(bridge).map_err(|_| "already attempted")?;
    let new = pool().table[1..].as_ptr() as usize;
    vptr.compare_exchange(vt, new, AcqRel, Acquire)
        .map_err(|_| "allocator changed")?;
    INSTALLED.store(true, Release);
    Ok(())
}

pub(crate) fn state() -> &'static str {
    if !INSTALLED.load(Acquire) {
        "native"
    } else if ENABLED.load(Relaxed) {
        "pool"
    } else {
        "drain"
    }
}

pub(crate) fn set(enabled: bool) -> Result<(), &'static str> {
    if enabled && !INSTALLED.load(Acquire) {
        static RESULT: OnceLock<Result<(), &'static str>> = OnceLock::new();
        (*RESULT.get_or_init(install))?;
    }
    ENABLED.store(enabled, Release);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};

    unsafe extern "system" fn native(_: Ptr, n: usize, _: u32) -> Ptr {
        if n == usize::MAX {
            return std::ptr::null_mut();
        }
        unsafe { VirtualAlloc(std::ptr::null(), n, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) }
    }
    unsafe extern "system" fn native_release(_: Ptr, p: Ptr) {
        if !p.is_null() {
            unsafe { VirtualFree(p, 0, MEM_RELEASE) };
        }
    }
    unsafe extern "system" fn native_resize(_: Ptr, p: Ptr, _: usize, _: u32) -> Ptr {
        p
    }
    unsafe extern "system" fn native_tracked(t: Ptr, n: usize, f: *mut u8, a: u32) -> Ptr {
        unsafe {
            *f = 1;
            native(t, n, a)
        }
    }
    unsafe extern "system" fn native_rt(_: Ptr, p: Ptr, _: usize, _: *mut u8, _: u32) -> Ptr {
        p
    }
    unsafe extern "system" fn native_ft(t: Ptr, p: Ptr, _: *mut u8) {
        unsafe { native_release(t, p) }
    }
    unsafe extern "system" fn native_size(_: Ptr, _: Ptr, _: *mut usize) -> u8 {
        0
    }

    #[test]
    fn ownership_transitions_and_pool_exhaustion() {
        let t = std::ptr::null_mut();
        let start = unsafe { native(t, TOTAL, 16) } as usize;
        assert_ne!(start, 0);
        assert!(
            POOL.set(Pool {
                start,
                bins: std::array::from_fn(|_| Bin::new()),
                table: [0; 20],
                alloc: native,
                resize: native_resize,
                release: native_release,
                tracked: native_tracked,
                resize_tracked: native_rt,
                free_tracked: native_ft,
                size: native_size
            })
            .is_ok()
        );
        ENABLED.store(true, Release);
        unsafe {
            for n in 0..=2048 {
                let p = alloc(t, n, 0);
                assert_eq!(pool().owner(p), Some(size_to_class(n)));
                assert_eq!((p as usize) % 16, 0);
                let mut cap = 0;
                assert_eq!(size_of_block(t, p, &mut cap), 1);
                assert!(cap >= n);
                std::ptr::write_bytes(p, 0x67, n);
                let q = resize(t, p, n + 25, 16);
                assert!(!q.is_null());
                assert!(std::slice::from_raw_parts(q.cast::<u8>(), n).iter().all(|b| *b == 0x67));
                release(t, q);
            }
            let p = alloc(t, 16, 0);
            assert!(resize(t, p, usize::MAX, 16).is_null());
            let q = resize(t, p, 23, 4096);
            assert_eq!(pool().owner(q), None);
            assert_eq!(q as usize % 4096, 0);
            release(t, q);
            let mut flags = 1;
            let p = alloc(t, 16, 0);
            let q = resize_tracked(t, p, 3264, &mut flags, 16);
            assert_eq!(flags, 3);
            assert_eq!(pool().owner(q), None);
            free_tracked(t, q, &mut flags);
            let p = alloc(t, 41, 16);
            assert!(resize(t, p, 0, 16).is_null());
            let mut held = std::collections::HashSet::new();
            for _ in 0..=PER_BIN / 2048 {
                let p = alloc(t, 2048, 16);
                assert!(!p.is_null() && held.insert(p as usize));
            }
            assert_eq!(held.iter().filter(|&&p| pool().owner(p as Ptr).is_none()).count(), 1);
            ENABLED.store(false, Release);
            std::thread::spawn(move || {
                for p in held {
                    release(std::ptr::null_mut(), p as Ptr);
                }
            })
            .join()
            .unwrap();
            let p = alloc(t, 2048, 16);
            assert!(pool().owner(p).is_none());
            release(t, p);
            ENABLED.store(true, Release);
            let p = alloc(t, 2048, 16);
            assert!(pool().owner(p).is_some());
            release(t, p);
        }
        std::thread::scope(|s| {
            for k in 0..8 {
                s.spawn(move || {
                    let t = std::ptr::null_mut();
                    for i in 0..1024 {
                        let held: Vec<_> = (0..64)
                            .map(|j| unsafe {
                                let p = alloc(t, 16 + (j % 4) * 16, 16);
                                *p.cast::<u64>() = k * 1024 + i;
                                p
                            })
                            .collect();
                        for p in held {
                            unsafe {
                                assert_eq!(*p.cast::<u64>(), k * 1024 + i);
                                release(t, p);
                            }
                        }
                    }
                });
            }
        });
    }
}
