//! Wait-Free Per-Frame Bump Arena & Typed Generational Slab Pool (`SlotMap`).
//!
//! Replaces fragmented UE `FMemory::Malloc` / `UObject*` raw pointers across hot-reloads
//! and UE GC cycles with:
//! - `FrameArena`: strictly wait-free (`fetch_add`, zero CAS loops, zero mutexes, zero OS calls)
//!   per-frame scratch bump allocator with `O(1)` reset and statically checked lifetimes.
//! - `SlabPool<T>` + `Handle<T>`: `O(1)` generational handle pool (`u32 index + u32 gen`)
//!   eliminating dangling pointers and ABA use-after-free bugs across DLL hot-reloads & GC.

use std::alloc::{alloc, dealloc, Layout};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::mem::{self, MaybeUninit};
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicUsize, Ordering};

const BASE_ALIGN: usize = 16;
const ARENA_ALIGN: usize = 64;

#[inline(always)]
const fn align_up(val: usize, align: usize) -> usize {
    (val + (align - 1)) & !(align - 1)
}

/// Wait-free per-frame bump arena backed by a single 64-byte aligned buffer allocated once.
///
/// Multiple threads may allocate concurrently via `&FrameArena` with zero mutexes, zero CAS
/// retries, and zero OS `VirtualAlloc`/`malloc` calls. Calling `reset(&mut self)` requires
/// exclusive ownership, statically proving no borrowed frame allocations survive reset.
pub struct FrameArena {
    base: NonNull<u8>,
    capacity: usize,
    cursor: AtomicUsize,
    peak: usize,
}

// SAFETY: Concurrent allocations claim disjoint byte ranges via wait-free `AtomicUsize::fetch_add`.
unsafe impl Sync for FrameArena {}
unsafe impl Send for FrameArena {}

impl FrameArena {
    /// Allocate a fixed-capacity 64-byte aligned frame arena once at startup.
    pub fn new(capacity_bytes: usize) -> Self {
        let cap = align_up(capacity_bytes.max(ARENA_ALIGN), ARENA_ALIGN);
        let layout = Layout::from_size_align(cap, ARENA_ALIGN).expect("valid FrameArena layout");
        // SAFETY: `cap >= 64` and `ARENA_ALIGN == 64` is a power of two.
        let raw = unsafe { alloc(layout) };
        let base = NonNull::new(raw).expect("FrameArena backing allocation failed");
        Self {
            base,
            capacity: cap,
            cursor: AtomicUsize::new(0),
            peak: 0,
        }
    }

    #[inline(always)]
    pub fn capacity_bytes(&self) -> usize {
        self.capacity
    }

    #[inline(always)]
    pub fn used_bytes(&self) -> usize {
        self.cursor.load(Ordering::Relaxed).min(self.capacity)
    }

    #[inline(always)]
    pub fn peak_bytes(&self) -> usize {
        self.peak.max(self.used_bytes())
    }

    /// Strictly wait-free O(1) raw aligned allocation (`fetch_add`, 0 retries, 0 OS calls).
    /// Returns `None` if the arena is exhausted for this frame.
    #[inline(always)]
    pub fn alloc_raw(&self, size: usize, align: usize) -> Option<NonNull<u8>> {
        let align = align.max(1).next_power_of_two();
        let req_size = size.max(1);

        if align <= BASE_ALIGN {
            let stride = align_up(req_size, BASE_ALIGN);
            let start = self.cursor.fetch_add(stride, Ordering::Relaxed);
            if start.saturating_add(stride) > self.capacity {
                return None;
            }
            // SAFETY: `base` is 64-byte aligned, `start` is 16-byte aligned, range is disjoint & in-bounds.
            unsafe { Some(NonNull::new_unchecked(self.base.as_ptr().add(start))) }
        } else {
            // Over-aligned (>16B, e.g. 32B/64B SIMD): reserve padding upfront so still strictly wait-free!
            let reserve = align_up(req_size.saturating_add(align), BASE_ALIGN);
            let start = self.cursor.fetch_add(reserve, Ordering::Relaxed);
            if start.saturating_add(reserve) > self.capacity {
                return None;
            }
            let base_addr = self.base.as_ptr() as usize;
            let raw_addr = base_addr + start;
            let aligned_addr = align_up(raw_addr, align);
            let delta = aligned_addr - raw_addr;
            debug_assert!(delta + req_size <= reserve);
            // SAFETY: `aligned_addr` is within `[base + start, base + start + reserve)` and aligned to `align`.
            unsafe { Some(NonNull::new_unchecked(self.base.as_ptr().add(start + delta))) }
        }
    }

    /// Wait-free O(1) allocation of a single `Copy` value tied to the arena's frame lifetime.
    #[inline(always)]
    #[allow(clippy::mut_from_ref)]
    pub fn alloc_val<T: Copy>(&self, val: T) -> Option<&mut T> {
        let ptr = self.alloc_raw(mem::size_of::<T>(), mem::align_of::<T>())?.as_ptr() as *mut T;
        // SAFETY: `ptr` is uniquely claimed, properly aligned, and valid for `T`.
        unsafe {
            ptr.write(val);
            Some(&mut *ptr)
        }
    }

    /// Wait-free O(1) allocation of a zero/value-filled `Copy` slice.
    #[inline]
    #[allow(clippy::mut_from_ref)]
    pub fn alloc_slice<T: Copy>(&self, len: usize, fill: T) -> Option<&mut [T]> {
        if len == 0 {
            return Some(&mut []);
        }
        let bytes = len.checked_mul(mem::size_of::<T>())?;
        let ptr = self.alloc_raw(bytes, mem::align_of::<T>())?.as_ptr() as *mut T;
        // SAFETY: `ptr` is uniquely claimed, aligned for `T`, and sized for `len` elements.
        unsafe {
            for i in 0..len {
                ptr.add(i).write(fill);
            }
            Some(std::slice::from_raw_parts_mut(ptr, len))
        }
    }

    /// Wait-free O(1) copy of a slice into per-frame scratch memory.
    #[inline]
    #[allow(clippy::mut_from_ref)]
    pub fn alloc_slice_copy<T: Copy>(&self, src: &[T]) -> Option<&mut [T]> {
        if src.is_empty() {
            return Some(&mut []);
        }
        let bytes = src.len().checked_mul(mem::size_of::<T>())?;
        let ptr = self.alloc_raw(bytes, mem::align_of::<T>())?.as_ptr() as *mut T;
        // SAFETY: `ptr` is uniquely claimed, non-overlapping with `src`, aligned & sized for `src.len()`.
        unsafe {
            ptr::copy_nonoverlapping(src.as_ptr(), ptr, src.len());
            Some(std::slice::from_raw_parts_mut(ptr, src.len()))
        }
    }

    /// O(1) frame reset (single atomic store, ~1 ns, 0 OS calls).
    #[inline(always)]
    pub fn reset(&mut self) {
        let used = *self.cursor.get_mut();
        if used > self.peak {
            self.peak = used.min(self.capacity);
        }
        *self.cursor.get_mut() = 0;
    }
}

impl Drop for FrameArena {
    fn drop(&mut self) {
        let layout = Layout::from_size_align(self.capacity, ARENA_ALIGN).expect("valid FrameArena layout");
        // SAFETY: Matches the exact `alloc(layout)` in `FrameArena::new`.
        unsafe { dealloc(self.base.as_ptr(), layout) };
    }
}

/// Multi-buffered ring of `N` per-frame arenas (e.g. double/triple buffered for GPU/render overlap).
pub struct FrameArenaRing<const N: usize> {
    arenas: [FrameArena; N],
    current: usize,
}

impl<const N: usize> FrameArenaRing<N> {
    pub fn new(bytes_per_frame: usize) -> Self {
        assert!(N >= 1);
        let arenas = std::array::from_fn(|_| FrameArena::new(bytes_per_frame));
        Self { arenas, current: 0 }
    }

    #[inline(always)]
    pub fn current(&self) -> &FrameArena {
        &self.arenas[self.current]
    }

    /// Advance to the next frame's arena and reset it in O(1).
    #[inline(always)]
    pub fn next_frame(&mut self) -> &FrameArena {
        self.current = (self.current + 1) % N;
        self.arenas[self.current].reset();
        &self.arenas[self.current]
    }
}

// ---------------------------------------------------------------------------
// Generational Handle & O(1) Typed Slab Pool (SlotMap)
// ---------------------------------------------------------------------------

/// `#[repr(C)]` 64-bit typed generational handle (`index: u32, generation: u32`).
/// Safe to pass across C ABI boundaries and survive DLL hot-reloads without dangling pointers.
#[repr(C)]
pub struct Handle<T> {
    pub index: u32,
    pub generation: u32,
    _marker: PhantomData<fn() -> T>,
}

impl<T> Handle<T> {
    pub const NULL: Self = Self {
        index: u32::MAX,
        generation: 0,
        _marker: PhantomData,
    };

    #[inline(always)]
    pub const fn new(index: u32, generation: u32) -> Self {
        Self {
            index,
            generation,
            _marker: PhantomData,
        }
    }

    #[inline(always)]
    pub const fn is_null(self) -> bool {
        self.generation == 0
    }

    /// Pack into a single `u64` (`(generation << 32) | index`) for C ABI / hot-reload serialization.
    #[inline(always)]
    pub const fn to_raw_u64(self) -> u64 {
        ((self.generation as u64) << 32) | (self.index as u64)
    }

    /// Reconstruct typed handle from packed `u64`.
    #[inline(always)]
    pub const fn from_raw_u64(raw: u64) -> Self {
        Self {
            index: raw as u32,
            generation: (raw >> 32) as u32,
            _marker: PhantomData,
        }
    }
}

impl<T> Clone for Handle<T> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for Handle<T> {}

impl<T> PartialEq for Handle<T> {
    #[inline(always)]
    fn eq(&self, other: &Self) -> bool {
        self.index == other.index && self.generation == other.generation
    }
}
impl<T> Eq for Handle<T> {}

impl<T> Hash for Handle<T> {
    #[inline(always)]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.to_raw_u64().hash(state);
    }
}

impl<T> fmt::Debug for Handle<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Handle(idx={}, gen={})", self.index, self.generation)
    }
}

const FREE_END: u32 = u32::MAX;

struct Slot<T> {
    generation: u32,
    occupied: bool,
    next_free: u32,
    value: MaybeUninit<T>,
}

/// O(1) typed generational slab pool (`SlotMap`) with intrusive freelist and zero steady-state allocations.
pub struct SlabPool<T> {
    slots: Vec<Slot<T>>,
    free_head: u32,
    len: usize,
}

impl<T> SlabPool<T> {
    /// Pre-allocate `capacity` slots into the intrusive freelist so steady-state
    /// `insert` / `get` / `remove` perform **0 heap allocations** and **0 OS calls**.
    pub fn with_capacity(capacity: usize) -> Self {
        assert!(capacity < (u32::MAX as usize), "SlabPool capacity exceeds u32::MAX - 1");
        let mut slots = Vec::with_capacity(capacity);
        for i in 0..capacity {
            let next_free = if i + 1 < capacity { (i + 1) as u32 } else { FREE_END };
            slots.push(Slot {
                generation: 1,
                occupied: false,
                next_free,
                value: MaybeUninit::uninit(),
            });
        }
        Self {
            slots,
            free_head: if capacity > 0 { 0 } else { FREE_END },
            len: 0,
        }
    }

    #[inline(always)]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline(always)]
    pub fn capacity(&self) -> usize {
        self.slots.len()
    }

    /// Strictly zero-allocation O(1) insert from the pre-allocated freelist.
    /// Returns `Err(val)` if no pre-allocated slot is free.
    #[inline]
    pub fn try_insert_no_alloc(&mut self, val: T) -> Result<Handle<T>, T> {
        let idx = self.free_head;
        if idx == FREE_END {
            return Err(val);
        }
        let slot = &mut self.slots[idx as usize];
        self.free_head = slot.next_free;
        slot.next_free = FREE_END;
        slot.occupied = true;
        slot.value.write(val);
        self.len += 1;
        Ok(Handle::new(idx, slot.generation))
    }

    /// O(1) insert; pops from freelist when available, otherwise grows backing storage.
    #[inline]
    pub fn insert(&mut self, val: T) -> Handle<T> {
        match self.try_insert_no_alloc(val) {
            Ok(h) => h,
            Err(val) => {
                let idx = self.slots.len() as u32;
                assert!(idx < FREE_END, "SlabPool exhausted u32 index space");
                self.slots.push(Slot {
                    generation: 1,
                    occupied: true,
                    next_free: FREE_END,
                    value: MaybeUninit::new(val),
                });
                self.len += 1;
                Handle::new(idx, 1)
            }
        }
    }

    /// O(1) checked immutable lookup. Always returns `None` for null, stale, or recycled handles.
    #[inline(always)]
    pub fn get(&self, handle: Handle<T>) -> Option<&T> {
        let slot = self.slots.get(handle.index as usize)?;
        if slot.occupied && slot.generation == handle.generation {
            // SAFETY: `slot.occupied == true` guarantees `slot.value` is initialized.
            Some(unsafe { slot.value.assume_init_ref() })
        } else {
            None
        }
    }

    /// O(1) checked mutable lookup. Always returns `None` for null, stale, or recycled handles.
    #[inline(always)]
    pub fn get_mut(&mut self, handle: Handle<T>) -> Option<&mut T> {
        let slot = self.slots.get_mut(handle.index as usize)?;
        if slot.occupied && slot.generation == handle.generation {
            // SAFETY: `slot.occupied == true` guarantees `slot.value` is initialized.
            Some(unsafe { slot.value.assume_init_mut() })
        } else {
            None
        }
    }

    /// O(1) removal with generational invalidation.
    /// Increments the slot generation so any existing handle to this object immediately fails
    /// lookup — even after the exact same slot index is reused for a new allocation!
    #[inline]
    pub fn remove(&mut self, handle: Handle<T>) -> Option<T> {
        let idx = handle.index as usize;
        let slot = self.slots.get_mut(idx)?;
        if !slot.occupied || slot.generation != handle.generation {
            return None;
        }
        slot.occupied = false;
        // SAFETY: `slot.occupied` was `true`; ownership moves out of `slot.value`.
        let val = unsafe { slot.value.assume_init_read() };
        self.len -= 1;

        // Bump generation; if u32 saturates, permanently retire slot rather than risking ABA wrap.
        if let Some(next_gen) = slot.generation.checked_add(1) {
            slot.generation = next_gen;
            slot.next_free = self.free_head;
            self.free_head = handle.index;
        } else {
            slot.generation = 0; // Retired forever (matches no valid non-null handle)
        }
        Some(val)
    }

    /// Check whether `handle` currently points to a live object.
    #[inline(always)]
    pub fn contains(&self, handle: Handle<T>) -> bool {
        self.get(handle).is_some()
    }

    /// Iterate over all live `(Handle<T>, &T)` pairs.
    pub fn iter(&self) -> impl Iterator<Item = (Handle<T>, &T)> {
        self.slots.iter().enumerate().filter_map(|(i, s)| {
            if s.occupied {
                // SAFETY: `s.occupied` guarantees `s.value` is initialized.
                Some((Handle::new(i as u32, s.generation), unsafe {
                    s.value.assume_init_ref()
                }))
            } else {
                None
            }
        })
    }
}

impl<T> Drop for SlabPool<T> {
    fn drop(&mut self) {
        for slot in &mut self.slots {
            if slot.occupied {
                // SAFETY: `slot.occupied` guarantees `slot.value` is initialized.
                unsafe { slot.value.assume_init_drop() };
                slot.occupied = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::FastRng;
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::thread;
    use std::time::Instant;

    #[test]
    fn arena_wait_free_multithreaded_disjoint_and_aligned() {
        let arena = Arc::new(FrameArena::new(8 * 1024 * 1024));
        const THREADS: usize = 8;
        const ALLOCS_PER_THREAD: usize = 4_000;

        let mut handles = Vec::with_capacity(THREADS);
        for tid in 0..THREADS {
            let a = Arc::clone(&arena);
            handles.push(thread::spawn(move || {
                let mut ranges = Vec::with_capacity(ALLOCS_PER_THREAD);
                for k in 0..ALLOCS_PER_THREAD {
                    let align = if k % 4 == 0 {
                        64
                    } else if k % 2 == 0 {
                        32
                    } else {
                        16
                    };
                    let size = 16 + (k % 64);
                    let ptr = a.alloc_raw(size, align).expect("arena has ample space");
                    let addr = ptr.as_ptr() as usize;
                    assert_eq!(addr % align, 0, "misaligned pointer for align={align}");
                    // Write unique thread/iter tag into allocated memory
                    unsafe {
                        ptr::write_bytes(ptr.as_ptr(), ((tid * 31 + k) & 0xFF) as u8, size);
                    }
                    ranges.push((addr, addr + size, ((tid * 31 + k) & 0xFF) as u8));
                }
                ranges
            }));
        }

        let mut all_ranges = Vec::with_capacity(THREADS * ALLOCS_PER_THREAD);
        for h in handles {
            all_ranges.extend(h.join().unwrap());
        }

        // Verify zero overlapping ranges and zero corrupted bytes!
        all_ranges.sort_unstable_by_key(|&(start, _, _)| start);
        for w in all_ranges.windows(2) {
            assert!(
                w[0].1 <= w[1].0,
                "overlapping wait-free arena allocations: {:?} vs {:?}",
                w[0],
                w[1]
            );
        }
        for &(start, end, tag) in &all_ranges {
            let slice = unsafe { std::slice::from_raw_parts(start as *const u8, end - start) };
            assert!(slice.iter().all(|&b| b == tag), "memory corruption in wait-free arena!");
        }
    }

    #[test]
    fn slab_generational_use_after_free_and_aba_oracle_parity() {
        let mut pool = SlabPool::<u64>::with_capacity(128);

        // Explicit UAF + ABA proof on exact same slot index
        let h1 = pool.try_insert_no_alloc(42).unwrap();
        assert_eq!(pool.get(h1), Some(&42));
        assert_eq!(pool.remove(h1), Some(42));
        // Stale handle immediately rejected
        assert_eq!(pool.get(h1), None);
        assert_eq!(pool.remove(h1), None);

        // Re-insert reuses exact same slot index `h1.index`, with bumped generation
        let h2 = pool.try_insert_no_alloc(999).unwrap();
        assert_eq!(h2.index, h1.index);
        assert_eq!(h2.generation, h1.generation + 1);
        assert_eq!(pool.get(h1), None, "ABA failure: stale handle dereferenced new object!");
        assert_eq!(pool.get(h2), Some(&999));

        // C ABI u64 round-trip across hot-reload boundary
        let raw = h2.to_raw_u64();
        let h2_reloaded = Handle::<u64>::from_raw_u64(raw);
        assert_eq!(pool.get(h2_reloaded), Some(&999));
        assert_eq!(pool.get(Handle::NULL), None);

        // 50,000 random insert/remove/lookup ops verified 100% against HashMap oracle
        let mut pool2 = SlabPool::<String>::with_capacity(512);
        let mut oracle: HashMap<u64, String> = HashMap::new();
        let mut live: Vec<Handle<String>> = Vec::new();
        let mut stale: Vec<Handle<String>> = Vec::new();
        let mut rng = FastRng::new(0x51AB_ABA0);

        for step in 0..50_000u64 {
            let r = rng.next_u64() % 10;
            if r < 4 && live.len() < 512 {
                let val = format!("dino_{step}");
                let h = pool2.try_insert_no_alloc(val.clone()).unwrap();
                oracle.insert(h.to_raw_u64(), val);
                live.push(h);
            } else if r < 8 && !live.is_empty() {
                let pick = (rng.next_u64() as usize) % live.len();
                let h = live.swap_remove(pick);
                let removed = pool2.remove(h);
                let expected = oracle.remove(&h.to_raw_u64());
                assert_eq!(removed, expected);
                stale.push(h);
                if stale.len() > 256 {
                    stale.swap_remove(0);
                }
            } else if !live.is_empty() {
                let pick = (rng.next_u64() as usize) % live.len();
                let h = live[pick];
                assert_eq!(pool2.get(h), oracle.get(&h.to_raw_u64()));
            }

            if !stale.is_empty() {
                let s = stale[(rng.next_u64() as usize) % stale.len()];
                assert_eq!(pool2.get(s), None, "stale handle resurrected!");
            }
        }
        assert_eq!(pool2.len(), oracle.len());
    }

    #[test]
    fn arena_and_slab_bench_o1_steady_state() {
        // 1) FrameArena: 1,000 frames x 1,000 allocations + O(1) reset
        let mut arena = FrameArena::new(4 * 1024 * 1024);
        const FRAMES: usize = 1_000;
        const ALLOCS: usize = 1_000;
        let t0 = Instant::now();
        let mut acc = 0u64;
        for f in 0..FRAMES {
            arena.reset();
            for i in 0..ALLOCS {
                let v = arena.alloc_val([f as u64, i as u64, 0, 1]).unwrap();
                acc = acc.wrapping_add(v[0] ^ v[1]);
            }
        }
        let arena_elapsed = t0.elapsed();
        let arena_ns_per_alloc = arena_elapsed.as_secs_f64() * 1e9 / (FRAMES * ALLOCS) as f64;
        let arena_us_per_frame = arena_elapsed.as_secs_f64() * 1e6 / FRAMES as f64;
        assert!(acc > 0);
        assert!(arena.peak_bytes() > 0);

        // 2) SlabPool: 1,000,000 O(1) insert -> get -> remove cycles with 0 OS allocs
        let mut pool = SlabPool::<[f32; 8]>::with_capacity(4_096);
        let mut live = Vec::with_capacity(4_096);
        // Pre-fill half capacity
        for i in 0..2_048 {
            live.push(pool.try_insert_no_alloc([i as f32; 8]).unwrap());
        }
        const OPS: usize = 1_000_000;
        let t1 = Instant::now();
        let mut sum = 0.0f32;
        for i in 0..OPS {
            let slot = i & 2047;
            let old = live[slot];
            let v = pool.get(old).unwrap()[0];
            sum += v;
            let _ = pool.remove(old).unwrap();
            live[slot] = pool.try_insert_no_alloc([v + 1.0; 8]).unwrap();
        }
        let slab_elapsed = t1.elapsed();
        let slab_ns_per_cycle = slab_elapsed.as_secs_f64() * 1e9 / OPS as f64;
        assert!(sum.is_finite());

        eprintln!(
            "[BENCH arena] FrameArena (1000 allocs + reset): {:.2} us/frame ({:.2} ns/alloc) | SlabPool (get+remove+insert cycle): {:.2} ns/cycle ({:.2} ns/op)",
            arena_us_per_frame,
            arena_ns_per_alloc,
            slab_ns_per_cycle,
            slab_ns_per_cycle / 3.0,
        );
    }
}
