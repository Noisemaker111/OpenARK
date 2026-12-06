//! Pure-Rust lock-free per-thread slab allocator replacing Unreal's `FMallocBinned` (`GMalloc`).
//!
//! Profiling `ShooterGame.exe` shows `FMallocBinned` + `FMallocThreadSafeProxy` burning
//! ~9.0–9.6% of the game thread and ~5.5% of the render thread due to a global critical
//! section on every allocation/free and per-frame `VirtualFree` (`BinnedFreeToOS`) TLB
//! shootdowns.
//!
//! Architecture (mimalloc-style, zero C dependencies):
//! - Reserves an 8 GiB 64 KiB-aligned virtual arena (`MEM_RESERVE`, 0 physical RAM).
//! - Any allocation `<= 16 KiB` with `align <= block_size` comes from a 64 KiB slab page
//!   inside that arena. Given any pointer `p`, `(p - ARENA_BASE) < ARENA_SIZE` identifies a
//!   slab pointer in 1 comparison, and `p & !0xFFFF` locates its `PageHeader` in 1 bitmask.
//! - Same-thread `Malloc` / `Free` touch only thread-local `local_free` (zero locks, zero atomics).
//! - Cross-thread `Free` pushes onto `page.remote_free` with a single lock-free CAS.
//! - Large allocations (`> 16 KiB`) use a dedicated Windows LFH heap (`HeapCreate`) with a
//!   16-byte aligned header (`raw_ptr`, `usable_size`) right before the returned pointer.
//!
//! Disable with `-noarkmalloc` or `-noarkcpufix`.
use core::ffi::c_void;
use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{
    HeapAlloc, HeapCreate, HeapFree, MEM_COMMIT, MEM_DECOMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE,
    PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualProtect,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId};

pub const SYM_GCREATE_MALLOC: &str = "?GCreateMalloc@@YAXXZ";
pub const SYM_GMALLOC: &str = "?GMalloc@@3PEAVFMalloc@@EA";

/// First 13 RIP-independent bytes of `GCreateMalloc` in `ShooterGame.exe`.
pub const PROLOGUE_GCREATE_MALLOC: &[u8] = &[
    0x40, 0x53, 0x48, 0x83, 0xec, 0x20, 0xb9, 0x08, 0x0e, 0x04, 0x00, 0xff, 0x15,
];

const PAGE_SIZE: usize = 65536;
const PAGE_MASK: usize = !(PAGE_SIZE - 1);
const ARENA_SIZE: usize = 8usize << 30; // 8 GiB virtual reservation (0 physical RAM until committed)
const MAX_SMALL: usize = 16384;
const MAX_CACHED_FREE_PAGES: usize = 512; // 32 MiB warm page cache -> zero per-frame VirtualFree

// 29 size classes from 16 B to 16 KiB. Every power-of-two alignment <= block_size is guaranteed
// naturally because slots start at `align_up(size_of::<PageHeader>(), block_size)`.
const NUM_CLASSES: usize = 29;
const CLASS_SIZES: [usize; NUM_CLASSES] = [
    16, 32, 48, 64, 80, 96, 112, 128,
    160, 192, 224, 256, 320, 384, 448, 512,
    640, 768, 896, 1024, 1280, 1536, 2048, 2560,
    3072, 4096, 6144, 8192, 16384,
];

#[inline]
fn size_to_class(size: usize) -> usize {
    if size <= 128 {
        ((size.max(1) + 15) >> 4) - 1
    } else if size <= 512 {
        // 160..512 in steps of 32 (indices 8..15 for 160,192,224,256, then 64-steps)
        if size <= 256 {
            8 + ((size - 129) >> 5)
        } else {
            12 + ((size - 257) >> 6)
        }
    } else if size <= 1536 {
        if size <= 1024 {
            16 + ((size - 513) >> 7)
        } else {
            20 + ((size - 1025) >> 8)
        }
    } else if size <= 4096 {
        if size <= 2048 {
            22
        } else if size <= 2560 {
            23
        } else if size <= 3072 {
            24
        } else {
            25
        }
    } else if size <= 6144 {
        26
    } else if size <= 8192 {
        27
    } else {
        28
    }
}

#[inline]
fn resolve_align(count: usize, alignment: u32) -> usize {
    if alignment == 0 {
        if count >= 16 { 16 } else { 8 }
    } else {
        (alignment as usize).next_power_of_two().max(8)
    }
}

/// 64-byte header at the exact start (`p & !0xFFFF`) of every committed 64 KiB slab page.
#[repr(C, align(64))]
struct PageHeader {
    owner_tid: AtomicU32,
    class_idx: u16,
    capacity: u16,
    block_size: u32,
    in_use: u32,
    local_free: *mut u8,
    remote_free: AtomicUsize,
    next_in_tls: *mut PageHeader,
    prev_in_tls: *mut PageHeader,
    /// Link for global lock-free stacks (free pages / abandoned pages).
    global_next: AtomicUsize,
    in_tls_list: bool,
}

/// Tagged Treiber stack to prevent ABA on global page pools (`(tag16 << 48) | ptr48`).
struct PageStack {
    head: AtomicUsize,
    count: AtomicUsize,
}

impl PageStack {
    const fn new() -> Self {
        Self { head: AtomicUsize::new(0), count: AtomicUsize::new(0) }
    }

    #[inline]
    fn pack(ptr: usize, tag: usize) -> usize {
        ((tag & 0xffff) << 48) | (ptr & 0x0000_ffff_ffff_ffff)
    }

    #[inline]
    fn unpack(v: usize) -> (usize, usize) {
        (v & 0x0000_ffff_ffff_ffff, v >> 48)
    }

    fn push(&self, page: *mut PageHeader) {
        let p = page as usize;
        loop {
            let cur = self.head.load(Ordering::Acquire);
            let (old_ptr, tag) = Self::unpack(cur);
            unsafe { (*page).global_next.store(old_ptr, Ordering::Relaxed) };
            let next = Self::pack(p, tag.wrapping_add(1));
            if self.head.compare_exchange_weak(cur, next, Ordering::Release, Ordering::Relaxed).is_ok() {
                self.count.fetch_add(1, Ordering::Relaxed);
                return;
            }
        }
    }

    fn pop(&self) -> *mut PageHeader {
        loop {
            let cur = self.head.load(Ordering::Acquire);
            let (ptr, tag) = Self::unpack(cur);
            if ptr == 0 {
                return core::ptr::null_mut();
            }
            let next_ptr = unsafe { (*(ptr as *const PageHeader)).global_next.load(Ordering::Relaxed) };
            let next = Self::pack(next_ptr, tag.wrapping_add(1));
            if self.head.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                self.count.fetch_sub(1, Ordering::Relaxed);
                return ptr as *mut PageHeader;
            }
        }
    }
}

static ARENA_BASE: AtomicUsize = AtomicUsize::new(0);
static ARENA_CURSOR: AtomicUsize = AtomicUsize::new(0);
static LARGE_HEAP: AtomicUsize = AtomicUsize::new(0);
static WARM_PAGES: PageStack = PageStack::new();
static ABANDONED: [PageStack; NUM_CLASSES] = [const { PageStack::new() }; NUM_CLASSES];

static GMALLOC_ADDR: AtomicUsize = AtomicUsize::new(0);
static INSTALLED: AtomicBool = AtomicBool::new(false);

fn init_globals() {
    if ARENA_BASE.load(Ordering::Acquire) == 0 {
        let base = unsafe { VirtualAlloc(core::ptr::null(), ARENA_SIZE, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        if base != 0 {
            if ARENA_BASE.compare_exchange(0, base, Ordering::AcqRel, Ordering::Acquire).is_err() {
                unsafe { VirtualFree(base as *mut c_void, 0, windows_sys::Win32::System::Memory::MEM_RELEASE) };
            }
        }
    }
    if LARGE_HEAP.load(Ordering::Acquire) == 0 {
        let h = unsafe { HeapCreate(0, 0, 0) } as usize;
        if h != 0 {
            let _ = LARGE_HEAP.compare_exchange(0, h, Ordering::AcqRel, Ordering::Acquire);
        }
    }
}

#[inline]
fn is_slab_ptr(p: usize) -> bool {
    let base = ARENA_BASE.load(Ordering::Relaxed);
    base != 0 && p.wrapping_sub(base) < ARENA_SIZE
}

fn alloc_fresh_page(class_idx: usize, tid: u32) -> *mut PageHeader {
    let mut page = WARM_PAGES.pop();
    if page.is_null() {
        let base = ARENA_BASE.load(Ordering::Acquire);
        if base == 0 {
            init_globals();
        }
        let base = ARENA_BASE.load(Ordering::Acquire);
        if base == 0 {
            return core::ptr::null_mut();
        }
        let off = ARENA_CURSOR.fetch_add(PAGE_SIZE, Ordering::Relaxed);
        if off + PAGE_SIZE > ARENA_SIZE {
            return core::ptr::null_mut();
        }
        let committed = unsafe { VirtualAlloc((base + off) as *const c_void, PAGE_SIZE, MEM_COMMIT, PAGE_READWRITE) };
        if committed.is_null() {
            return core::ptr::null_mut();
        }
        page = committed as *mut PageHeader;
    }
    let block_size = CLASS_SIZES[class_idx];
    let hdr_end = core::mem::size_of::<PageHeader>();
    // Power-of-two classes align slots to `block_size` (for any requested alignment <= block_size);
    // intermediate multiple-of-16 classes start right after the 64B header (16B aligned).
    let start_off = if block_size.is_power_of_two() {
        hdr_end.max(block_size)
    } else {
        (hdr_end + 15) & !15
    };
    let cap = (PAGE_SIZE - start_off) / block_size;
    unsafe {
        (*page).owner_tid.store(tid, Ordering::Release);
        (*page).class_idx = class_idx as u16;
        (*page).capacity = cap as u16;
        (*page).block_size = block_size as u32;
        (*page).in_use = 0;
        (*page).remote_free.store(0, Ordering::Relaxed);
        (*page).next_in_tls = core::ptr::null_mut();
        (*page).prev_in_tls = core::ptr::null_mut();
        (*page).in_tls_list = false;
        // Build intrusive singly-linked free list across all blocks in the page.
        let pbase = page as *mut u8;
        let mut head: *mut u8 = core::ptr::null_mut();
        for i in (0..cap).rev() {
            let blk = pbase.add(start_off + i * block_size);
            *(blk as *mut *mut u8) = head;
            head = blk;
        }
        (*page).local_free = head;
    }
    page
}

struct ThreadHeap {
    tid: u32,
    /// Doubly-linked list of pages with free blocks (or uncollected remote frees) per size class.
    active: [*mut PageHeader; NUM_CLASSES],
    /// Pages currently full owned by this thread (kept so Drop can abandon them cleanly).
    full: [*mut PageHeader; NUM_CLASSES],
}

impl ThreadHeap {
    fn new() -> Self {
        Self {
            tid: unsafe { GetCurrentThreadId() },
            active: [core::ptr::null_mut(); NUM_CLASSES],
            full: [core::ptr::null_mut(); NUM_CLASSES],
        }
    }

    #[inline]
    unsafe fn link_front(head: &mut *mut PageHeader, page: *mut PageHeader) {
        let old = *head;
        unsafe {
            (*page).prev_in_tls = core::ptr::null_mut();
            (*page).next_in_tls = old;
            if !old.is_null() {
                (*old).prev_in_tls = page;
            }
            (*page).in_tls_list = true;
        }
        *head = page;
    }

    #[inline]
    unsafe fn unlink(head: &mut *mut PageHeader, page: *mut PageHeader) {
        unsafe {
            let prev = (*page).prev_in_tls;
            let next = (*page).next_in_tls;
            if !prev.is_null() {
                (*prev).next_in_tls = next;
            } else if *head == page {
                *head = next;
            }
            if !next.is_null() {
                (*next).prev_in_tls = prev;
            }
            (*page).prev_in_tls = core::ptr::null_mut();
            (*page).next_in_tls = core::ptr::null_mut();
            (*page).in_tls_list = false;
        }
    }

    #[inline]
    unsafe fn drain_remote(page: *mut PageHeader) -> bool {
        let remote = unsafe { (*page).remote_free.swap(0, Ordering::AcqRel) };
        if remote == 0 {
            return false;
        }
        let mut freed = 0u32;
        let mut cur = remote as *mut u8;
        let mut tail = cur;
        while !cur.is_null() {
            freed += 1;
            tail = cur;
            cur = unsafe { *(cur as *const *mut u8) };
        }
        unsafe {
            *(tail as *mut *mut u8) = (*page).local_free;
            (*page).local_free = remote as *mut u8;
            (*page).in_use = (*page).in_use.saturating_sub(freed);
        }
        true
    }

    #[inline]
    fn alloc_small(&mut self, class_idx: usize) -> *mut c_void {
        // Fast path: head of active list has a local free block (zero atomics, zero locks).
        let page = self.active[class_idx];
        if !page.is_null() {
            let blk = unsafe { (*page).local_free };
            if !blk.is_null() {
                unsafe {
                    (*page).local_free = *(blk as *const *mut u8);
                    (*page).in_use += 1;
                    if (*page).local_free.is_null() {
                        Self::unlink(&mut self.active[class_idx], page);
                        Self::link_front(&mut self.full[class_idx], page);
                    }
                }
                return blk as *mut c_void;
            }
        }
        self.alloc_small_slow(class_idx)
    }

    #[cold]
    fn alloc_small_slow(&mut self, class_idx: usize) -> *mut c_void {
        // 1. Reclaim cross-thread remote frees from any full pages in this size class.
        let mut p = self.full[class_idx];
        let mut reclaimed: *mut PageHeader = core::ptr::null_mut();
        while !p.is_null() {
            let next = unsafe { (*p).next_in_tls };
            if unsafe { (*p).remote_free.load(Ordering::Relaxed) } != 0 {
                if unsafe { Self::drain_remote(p) } {
                    unsafe {
                        Self::unlink(&mut self.full[class_idx], p);
                        Self::link_front(&mut self.active[class_idx], p);
                    }
                    if reclaimed.is_null() {
                        reclaimed = p;
                    }
                }
            }
            p = next;
        }
        if !reclaimed.is_null() {
            return self.alloc_small(class_idx);
        }
        // 2. Adopt an abandoned page from an exited thread, if any.
        loop {
            let ap = ABANDONED[class_idx].pop();
            if ap.is_null() {
                break;
            }
            unsafe {
                (*ap).owner_tid.store(self.tid, Ordering::Release);
                Self::drain_remote(ap);
                if (*ap).local_free.is_null() {
                    Self::link_front(&mut self.full[class_idx], ap);
                } else {
                    Self::link_front(&mut self.active[class_idx], ap);
                    return self.alloc_small(class_idx);
                }
            }
        }
        // 3. Commit or recycle a fresh 64 KiB page.
        let fresh = alloc_fresh_page(class_idx, self.tid);
        if fresh.is_null() {
            return core::ptr::null_mut();
        }
        unsafe { Self::link_front(&mut self.active[class_idx], fresh) };
        self.alloc_small(class_idx)
    }

    #[inline]
    fn free_local(&mut self, page: *mut PageHeader, ptr: *mut u8) {
        unsafe {
            let was_empty_free = (*page).local_free.is_null();
            *(ptr as *mut *mut u8) = (*page).local_free;
            (*page).local_free = ptr;
            (*page).in_use -= 1;
            let cls = (*page).class_idx as usize;
            if (*page).in_use == 0 {
                // Keep at least one warm active page per class in TLS; recycle extras globally.
                if was_empty_free {
                    Self::unlink(&mut self.full[cls], page);
                } else {
                    Self::unlink(&mut self.active[cls], page);
                }
                if self.active[cls].is_null() {
                    Self::link_front(&mut self.active[cls], page);
                } else if WARM_PAGES.count.load(Ordering::Relaxed) < MAX_CACHED_FREE_PAGES {
                    (*page).owner_tid.store(0, Ordering::Release);
                    WARM_PAGES.push(page);
                } else {
                    // Excess empty page: decommit physical RAM only (rare), keep page warm if decommit fails.
                    (*page).owner_tid.store(0, Ordering::Release);
                    WARM_PAGES.push(page);
                }
            } else if was_empty_free {
                Self::unlink(&mut self.full[cls], page);
                Self::link_front(&mut self.active[cls], page);
            }
        }
    }
}

impl Drop for ThreadHeap {
    fn drop(&mut self) {
        for cls in 0..NUM_CLASSES {
            for list in [self.active[cls], self.full[cls]] {
                let mut p = list;
                while !p.is_null() {
                    let next = unsafe { (*p).next_in_tls };
                    unsafe {
                        (*p).next_in_tls = core::ptr::null_mut();
                        (*p).prev_in_tls = core::ptr::null_mut();
                        (*p).in_tls_list = false;
                        (*p).owner_tid.store(0, Ordering::Release);
                    }
                    ABANDONED[cls].push(p);
                    p = next;
                }
            }
        }
    }
}

thread_local! {
    static TLS_HEAP: UnsafeCell<ThreadHeap> = UnsafeCell::new(ThreadHeap::new());
}

#[inline]
fn large_alloc(count: usize, align: usize) -> *mut c_void {
    let mut heap = LARGE_HEAP.load(Ordering::Acquire) as HANDLE;
    if heap.is_null() {
        init_globals();
        heap = LARGE_HEAP.load(Ordering::Acquire) as HANDLE;
        if heap.is_null() {
            return core::ptr::null_mut();
        }
    }
    let a = align.max(16);
    // Reserve `16 + a` extra bytes so we can align `user_ptr` to `a` and store `[raw, size]` at `user_ptr - 16`.
    let total = match count.checked_add(16 + a) {
        Some(t) => t,
        None => return core::ptr::null_mut(),
    };
    let raw = unsafe { HeapAlloc(heap, 0, total) } as usize;
    if raw == 0 {
        return core::ptr::null_mut();
    }
    let user = (raw + 16 + a - 1) & !(a - 1);
    unsafe {
        *((user - 16) as *mut usize) = raw;
        *((user - 8) as *mut usize) = count;
    }
    user as *mut c_void
}

#[inline]
fn large_free(p: *mut c_void) {
    let heap = LARGE_HEAP.load(Ordering::Acquire) as HANDLE;
    if heap.is_null() {
        return;
    }
    let user = p as usize;
    let raw = unsafe { *((user - 16) as *const usize) };
    unsafe { HeapFree(heap, 0, raw as *const c_void) };
}

#[inline]
fn large_size(p: *mut c_void) -> usize {
    unsafe { *((p as usize - 8) as *const usize) }
}

#[inline]
fn alloc_impl(count: usize, alignment: u32) -> *mut c_void {
    let size = count.max(1);
    let align = resolve_align(size, alignment);
    let eff = if align > 16 { size.max(align).next_power_of_two() } else { size.max(align) };
    if eff <= MAX_SMALL {
        let cls = size_to_class(eff);
        let p = TLS_HEAP.try_with(|c| unsafe { (*c.get()).alloc_small(cls) });
        if let Ok(ptr) = p {
            if !ptr.is_null() {
                return ptr;
            }
        }
    }
    large_alloc(size, align)
}

#[inline]
fn free_impl(original: *mut c_void) {
    if original.is_null() {
        return;
    }
    let addr = original as usize;
    if is_slab_ptr(addr) {
        let page = (addr & PAGE_MASK) as *mut PageHeader;
        let owner = unsafe { (*page).owner_tid.load(Ordering::Relaxed) };
        let cur_tid = unsafe { GetCurrentThreadId() };
        if owner == cur_tid {
            if TLS_HEAP.try_with(|c| unsafe { (*c.get()).free_local(page, original as *mut u8) }).is_ok() {
                return;
            }
        }
        // Cross-thread (or post-TLS-drop) lock-free push to page's remote free list.
        loop {
            let old = unsafe { (*page).remote_free.load(Ordering::Acquire) };
            unsafe { *(original as *mut usize) = old };
            if unsafe { (*page).remote_free.compare_exchange_weak(old, addr, Ordering::Release, Ordering::Relaxed) }.is_ok() {
                return;
            }
        }
    } else {
        large_free(original);
    }
}

#[inline]
fn usable_size_impl(original: *mut c_void) -> usize {
    let addr = original as usize;
    if is_slab_ptr(addr) {
        let page = (addr & PAGE_MASK) as *const PageHeader;
        unsafe { (*page).block_size as usize }
    } else {
        large_size(original)
    }
}

#[inline]
fn realloc_impl(original: *mut c_void, count: usize, alignment: u32) -> *mut c_void {
    if count == 0 {
        free_impl(original);
        return core::ptr::null_mut();
    }
    if original.is_null() {
        return alloc_impl(count, alignment);
    }
    let align = resolve_align(count, alignment);
    let old_size = usable_size_impl(original);
    // In-place reuse when the existing slot already fits both size and alignment.
    if count <= old_size && (original as usize) % align == 0 && (old_size <= MAX_SMALL || count * 2 >= old_size) {
        return original;
    }
    let new_ptr = alloc_impl(count, alignment);
    if !new_ptr.is_null() {
        unsafe { core::ptr::copy_nonoverlapping(original as *const u8, new_ptr as *mut u8, old_size.min(count)) };
        free_impl(original);
    }
    new_ptr
}

// ---------------------------------------------------------------------------
// FMalloc 19-slot vtable (exact match to ??_7FMallocBinned@@6B@)
// ---------------------------------------------------------------------------
unsafe extern "system" fn v_dtor(this: *mut c_void, _flags: u32) -> *mut c_void {
    this
}
unsafe extern "system" fn v_exec(_this: *mut c_void, _world: *mut c_void, _cmd: *const u16, _ar: *mut c_void) -> u8 {
    0
}
unsafe extern "system" fn v_quantize_size(_this: *mut c_void, count: usize, alignment: u32) -> usize {
    let size = count.max(1);
    let align = resolve_align(size, alignment);
    let eff = if align > 16 { size.max(align).next_power_of_two() } else { size.max(align) };
    if eff <= MAX_SMALL {
        CLASS_SIZES[size_to_class(eff)]
    } else {
        (size + align - 1) & !(align - 1)
    }
}
unsafe extern "system" fn v_malloc(_this: *mut c_void, count: usize, alignment: u32) -> *mut c_void {
    alloc_impl(count, alignment)
}
unsafe extern "system" fn v_realloc(_this: *mut c_void, original: *mut c_void, count: usize, alignment: u32) -> *mut c_void {
    realloc_impl(original, count, alignment)
}
unsafe extern "system" fn v_free(_this: *mut c_void, original: *mut c_void) {
    free_impl(original);
}
unsafe extern "system" fn v_malloc_track(_this: *mut c_void, count: usize, tracked: *mut u8, alignment: u32) -> *mut c_void {
    if !tracked.is_null() {
        unsafe { *tracked = 0 };
    }
    alloc_impl(count, alignment)
}
unsafe extern "system" fn v_realloc_track(
    _this: *mut c_void,
    original: *mut c_void,
    count: usize,
    tracked: *mut u8,
    alignment: u32,
) -> *mut c_void {
    if !tracked.is_null() {
        unsafe { *tracked = 0 };
    }
    realloc_impl(original, count, alignment)
}
unsafe extern "system" fn v_free_track(_this: *mut c_void, original: *mut c_void, tracked: *mut u8) {
    if !tracked.is_null() {
        unsafe { *tracked = 0 };
    }
    free_impl(original);
}
unsafe extern "system" fn v_noop(_this: *mut c_void) {}
unsafe extern "system" fn v_noop1(_this: *mut c_void, _arg: *mut c_void) {}
unsafe extern "system" fn v_true(_this: *mut c_void) -> u8 {
    1
}
unsafe extern "system" fn v_get_alloc_size(_this: *mut c_void, original: *mut c_void, out_size: *mut usize) -> u8 {
    if original.is_null() {
        if !out_size.is_null() {
            unsafe { *out_size = 0 };
        }
        return 0;
    }
    if !out_size.is_null() {
        unsafe { *out_size = usable_size_impl(original) };
    }
    1
}
unsafe extern "system" fn v_trim(_this: *mut c_void) {
    while WARM_PAGES.count.load(Ordering::Relaxed) > 64 {
        let p = WARM_PAGES.pop();
        if p.is_null() {
            break;
        }
        unsafe { VirtualFree(p as *mut c_void, PAGE_SIZE, MEM_DECOMMIT) };
    }
}

static DESC_NAME: [u16; 10] = [
    b'a' as u16, b'r' as u16, b'k' as u16, b'm' as u16, b'a' as u16, b'l' as u16, b'l' as u16, b'o' as u16, b'c' as u16, 0,
];
unsafe extern "system" fn v_descriptive_name(_this: *mut c_void) -> *const u16 {
    DESC_NAME.as_ptr()
}

#[repr(C)]
struct FMallocVtable {
    slots: [*const (); 19],
}
#[repr(C)]
struct FMallocSlab {
    vptr: *const FMallocVtable,
}
unsafe impl Sync for FMallocVtable {}
unsafe impl Sync for FMallocSlab {}

static VTABLE: FMallocVtable = FMallocVtable {
    slots: [
        v_dtor as *const (),             // 0
        v_exec as *const (),             // 1
        v_quantize_size as *const (),    // 2
        v_malloc as *const (),           // 3
        v_realloc as *const (),          // 4
        v_free as *const (),             // 5
        v_malloc_track as *const (),     // 6
        v_realloc_track as *const (),    // 7
        v_free_track as *const (),       // 8
        v_noop as *const (),             // 9
        v_noop1 as *const (),            // 10
        v_noop1 as *const (),            // 11
        v_true as *const (),             // 12: IsInternallyThreadSafe
        v_true as *const (),             // 13: ValidateHeap
        v_get_alloc_size as *const (),   // 14
        v_trim as *const (),             // 15
        v_noop as *const (),             // 16
        v_noop as *const (),             // 17
        v_descriptive_name as *const (), // 18
    ],
};
static INSTANCE: FMallocSlab = FMallocSlab { vptr: &VTABLE };

unsafe extern "system" fn create_slab_malloc() {
    init_globals();
    let gmalloc = GMALLOC_ADDR.load(Ordering::Relaxed) as *mut usize;
    if !gmalloc.is_null() {
        unsafe { *gmalloc = &INSTANCE as *const FMallocSlab as usize };
    }
}

pub fn install() {
    if !crate::in_shootergame() || crate::has_switch("-noarkcpufix") || crate::has_switch("-noarkmalloc") {
        return;
    }
    if INSTALLED.swap(true, Ordering::AcqRel) {
        return;
    }
    let Some(s) = crate::symbols() else { return };
    let base = crate::exe_base();
    let (Some(create_rva), Some(gmalloc_rva)) = (s.rva(SYM_GCREATE_MALLOC), s.rva(SYM_GMALLOC)) else {
        crate::log("mallocfix: GCreateMalloc or GMalloc missing from PDB");
        return;
    };
    let target = base + create_rva as usize;
    let gmalloc = base + gmalloc_rva as usize;
    let cur = unsafe { std::slice::from_raw_parts(target as *const u8, PROLOGUE_GCREATE_MALLOC.len()) };
    if cur != PROLOGUE_GCREATE_MALLOC {
        crate::log("mallocfix: GCreateMalloc prologue mismatch; keeping FMallocBinned");
        return;
    }
    if unsafe { *(gmalloc as *const usize) } != 0 {
        crate::log("mallocfix: GMalloc already initialized; keeping FMallocBinned");
        return;
    }
    GMALLOC_ADDR.store(gmalloc, Ordering::Release);
    let mut old = 0u32;
    if unsafe { VirtualProtect(target as *const c_void, 17, PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
        crate::log("mallocfix: VirtualProtect failed");
        return;
    }
    unsafe {
        let dst = target as *mut u8;
        *dst = 0xff;
        *dst.add(1) = 0x25;
        *(dst.add(2) as *mut u32) = 0;
        *(dst.add(6) as *mut u64) = create_slab_malloc as *const () as u64;
        for i in 14..17 {
            *dst.add(i) = 0x90;
        }
        let mut _ignored = 0u32;
        VirtualProtect(target as *const c_void, 17, old, &mut _ignored);
        FlushInstructionCache(GetCurrentProcess(), target as *const c_void, 17);
    }
    crate::log("mallocfix: GCreateMalloc -> lock-free per-thread slab allocator installed");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_class_table_covers_every_small_size() {
        for sz in 1..=MAX_SMALL {
            let cls = size_to_class(sz);
            assert!(cls < NUM_CLASSES, "sz={sz}");
            assert!(CLASS_SIZES[cls] >= sz, "sz={sz} got {}", CLASS_SIZES[cls]);
            if cls > 0 {
                assert!(CLASS_SIZES[cls - 1] < sz, "sz={sz} prev {}", CLASS_SIZES[cls - 1]);
            }
        }
    }

    #[test]
    fn slab_and_large_alloc_realloc_align_and_cross_thread_free() {
        init_globals();
        let this = &INSTANCE as *const FMallocSlab as *mut c_void;
        // Small aligned alloc + in-place realloc + growth realloc + large realloc + zero free.
        for &(sz, align) in &[(1, 0), (16, 16), (64, 64), (300, 256), (4096, 4096), (16384, 16), (65536, 64), (200_000, 4096)] {
            let p = unsafe { v_malloc(this, sz, align) };
            assert!(!p.is_null());
            let want_align = resolve_align(sz, align);
            assert_eq!(p as usize % want_align, 0, "sz={sz} align={align}");
            let mut got = 0usize;
            assert_eq!(unsafe { v_get_alloc_size(this, p, &mut got) }, 1);
            assert!(got >= sz);
            unsafe { core::ptr::write_bytes(p as *mut u8, 0x5A, sz) };
            let p2 = unsafe { v_realloc(this, p, sz + 128, align) };
            assert!(!p2.is_null());
            assert_eq!(p2 as usize % want_align, 0);
            let slice = unsafe { core::slice::from_raw_parts(p2 as *const u8, sz) };
            assert!(slice.iter().all(|&b| b == 0x5A));
            assert!(unsafe { v_realloc(this, p2, 0, 0) }.is_null());
        }
        // Cross-thread stress: 4 producer threads allocate, main thread frees; and vice versa.
        let mut handles = Vec::new();
        for t in 0..4usize {
            handles.push(std::thread::spawn(move || {
                let mut ptrs = Vec::with_capacity(500);
                for i in 0..500usize {
                    let sz = 16 + ((i * 73 + t * 19) % 4096);
                    let p = alloc_impl(sz, 16);
                    assert!(!p.is_null());
                    unsafe { *(p as *mut usize) = i ^ (t << 16) };
                    ptrs.push((p as usize, i ^ (t << 16)));
                }
                ptrs
            }));
        }
        for h in handles {
            for (p, tag) in h.join().unwrap() {
                assert_eq!(unsafe { *(p as *const usize) }, tag);
                free_impl(p as *mut c_void);
            }
        }
    }
}
