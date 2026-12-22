//! Software prefetch over engine structures the game thread is about to walk (Stage 88).
//!
//! Every function here only reads pointers the engine itself reads next and issues prefetch
//! hints. Nothing is written, so game state cannot change; only when memory arrives does. The
//! game thread touches thousands of scattered actors, components and timer objects per frame, and
//! the profile shows the first touch of each as stalls in tiny engine accessors
//! (`AActor::GetWorld` 28 bytes, `FWeakObjectPtr::Get` 106 bytes: 0.98 s of a 20 s game thread
//! over a 120 s TheIsland route, run-n6cmqg).

/// Bytes per cache line on every x86-64 this server runs on.
pub const LINE: usize = 64;
/// Cache lines of a tick target's header prefetched before its tick (flags, class, outer and the
/// first members `AActor::TickActor` / `UActorComponent` ticks read).
pub const TARGET_LINES: usize = 4;
/// `FTickFunction` is 0x40 bytes; every subclass (`FActorTickFunction`,
/// `FActorComponentTickFunction`, the physics and skeletal-mesh tick functions) keeps its `Target`
/// pointer right after it.
pub const TICK_FN_TARGET: usize = 0x40;

/// ARK's `FTimerManager` (server exe, `FTimerManager::Tick` at 0x2921310): active timers live in a
/// doubly-linked list sorted by `ExpireTime`, head at +0x08; `InternalTime` is a double at +0xb0.
pub const TM_HEAD: usize = 0x08;
pub const TM_INTERNAL_TIME: usize = 0xb0;
/// `FTimerData` list node: `ExpireTime` (double) +0x10, `FuncDelegate` instance +0x18, the dynamic
/// delegate's `FWeakObjectPtr` +0x20 (ObjectIndex i32, SerialNumber i32), next node +0x40.
pub const TD_EXPIRE: usize = 0x10;
pub const TD_FUNC_DELEGATE: usize = 0x18;
pub const TD_WEAK_INDEX: usize = 0x20;
pub const TD_NEXT: usize = 0x40;
/// Due timers looked at per tick (the walk stops early at the first timer not yet due).
pub const DUE_MAX: usize = 512;
/// `FUObjectArray`: items are 16 bytes (`UObject*`, serial), 65536 per chunk.
const ITEM_BYTES: usize = 16;
const ITEMS_PER_CHUNK_SHIFT: u32 = 16;

/// A prefetch hint for the line holding `addr`. Never faults, whatever `addr` is.
#[inline(always)]
pub fn hint(addr: usize) {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: PREFETCHT0 is a hint; it never faults and has no architectural effect.
    unsafe {
        core::arch::x86_64::_mm_prefetch(addr as *const i8, core::arch::x86_64::_MM_HINT_T0)
    };
    #[cfg(not(target_arch = "x86_64"))]
    let _ = addr;
}

#[inline(always)]
fn canonical(p: usize) -> bool {
    crate::ue::is_canonical_ptr(p)
}

/// Stage 1 of a tick loop's pipeline, far ahead: the tick function's base line and the line with
/// its `Target`.
#[inline(always)]
pub fn tick_fn(tf: usize) {
    hint(tf);
    hint(tf + TICK_FN_TARGET);
}

/// Stage 2, near ahead (stage 1 brought `tf` in): the first lines of the tick's target.
///
/// # Safety
/// `tf` points to a registered `FTickFunction` (a subclass with `Target` at +0x40).
#[inline(always)]
pub unsafe fn tick_target(tf: usize) {
    let target = unsafe { *((tf + TICK_FN_TARGET) as *const usize) };
    if canonical(target) {
        for k in 0..TARGET_LINES {
            hint(target + k * LINE);
        }
    }
}

/// The `FUObjectArray` item (`UObject*`, serial) an object index resolves to, or 0 when out of
/// range: the same lookup `FWeakObjectPtr::Get` (0x1d56c00) makes.
///
/// # Safety
/// `chunks` is the chunk table holding `num` items.
#[inline(always)]
pub unsafe fn object_item(chunks: usize, num: i32, index: i32) -> usize {
    if !(0..num).contains(&index) || !canonical(chunks) {
        return 0;
    }
    let i = index as usize;
    let chunk = unsafe { *((chunks + (i >> ITEMS_PER_CHUNK_SHIFT) * 8) as *const usize) };
    if !canonical(chunk) {
        return 0;
    }
    chunk + (i & ((1 << ITEMS_PER_CHUNK_SHIFT) - 1)) * ITEM_BYTES
}

/// Walks the timers `FTimerManager::Tick(mgr, delta)` is about to run (`InternalTime + delta >
/// ExpireTime`, the comparison Tick makes) and prefetches each one's delegate instance and its
/// object's `FUObjectArray` item; once those are issued, it reads each item and prefetches the
/// object's header. Returns how many due timers it saw.
///
/// # Safety
/// `mgr` is the live `FTimerManager`, on the game thread, before its `Tick`; `chunks`/`num` are
/// `GUObjectArray`'s chunk table and item count.
pub unsafe fn due_timers_with(mgr: usize, delta: f32, chunks: usize, num: i32) -> usize {
    let now = unsafe { *((mgr + TM_INTERNAL_TIME) as *const f64) } + delta as f64;
    let mut items = [0usize; DUE_MAX];
    let mut n = 0;
    let mut node = unsafe { *((mgr + TM_HEAD) as *const usize) };
    while canonical(node) && n < DUE_MAX {
        let expire = unsafe { *((node + TD_EXPIRE) as *const f64) };
        if !matches!(now.partial_cmp(&expire), Some(std::cmp::Ordering::Greater)) {
            break;
        }
        let del = unsafe { *((node + TD_FUNC_DELEGATE) as *const usize) };
        if canonical(del) {
            hint(del);
        }
        let item = unsafe { object_item(chunks, num, *((node + TD_WEAK_INDEX) as *const i32)) };
        if item != 0 {
            hint(item);
        }
        items[n] = item;
        n += 1;
        node = unsafe { *((node + TD_NEXT) as *const usize) };
    }
    for &item in &items[..n] {
        if item != 0 {
            let obj = unsafe { *(item as *const usize) };
            if canonical(obj) {
                hint(obj);
            }
        }
    }
    n
}

/// [`due_timers_with`] on the server's own `GUObjectArray`.
///
/// # Safety
/// As [`due_timers_with`]; only in the server exe (the globals are its addresses).
pub unsafe fn due_timers(mgr: usize, delta: f32) -> usize {
    use crate::offsets::{GUOBJECT_CHUNKS, GUOBJECT_NUM};
    let chunks = unsafe { *(GUOBJECT_CHUNKS as *const usize) };
    let num = unsafe { *(GUOBJECT_NUM as *const i32) };
    unsafe { due_timers_with(mgr, delta, chunks, num) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A heap block standing in for an engine struct, 8-byte aligned.
    struct Mem(Vec<u64>);
    impl Mem {
        fn new(bytes: usize) -> Self {
            Mem(vec![0; bytes.div_ceil(8)])
        }
        fn addr(&self) -> usize {
            self.0.as_ptr() as usize
        }
        fn put<T: Copy>(&mut self, off: usize, v: T) {
            unsafe { std::ptr::write_unaligned((self.0.as_mut_ptr() as *mut u8).add(off) as *mut T, v) }
        }
    }

    #[test]
    fn object_item_matches_weak_get_lookup() {
        let mut chunk0 = Mem::new(16 * 4);
        let mut chunk1 = Mem::new(16 * 4);
        chunk0.put(16 * 2, 0x1111_0000usize);
        chunk1.put(16 * 3, 0x2222_0000usize);
        let mut table = Mem::new(16);
        table.put(0, chunk0.addr());
        table.put(8, chunk1.addr());
        let num = (1 << 16) + 4;
        unsafe {
            assert_eq!(object_item(table.addr(), num, 2), chunk0.addr() + 32);
            assert_eq!(object_item(table.addr(), num, (1 << 16) + 3), chunk1.addr() + 48);
            assert_eq!(object_item(table.addr(), num, -1), 0);
            assert_eq!(object_item(table.addr(), num, num), 0);
            assert_eq!(object_item(0, num, 2), 0);
        }
    }

    #[test]
    fn due_walk_stops_where_tick_stops() {
        // Three timers expiring at 1.0, 2.0, 2.5; InternalTime 1.5 + delta 1.0 = 2.5: Tick runs
        // the first two (2.5 > 2.5 is false), and so does the walk.
        let mut nodes: Vec<Mem> = (0..3).map(|_| Mem::new(0x58)).collect();
        for (i, t) in [1.0f64, 2.0, 2.5].iter().enumerate() {
            nodes[i].put(TD_EXPIRE, *t);
            nodes[i].put(TD_WEAK_INDEX, i as i32);
        }
        let next: Vec<usize> = nodes.iter().skip(1).map(Mem::addr).chain([0]).collect();
        for (n, nx) in nodes.iter_mut().zip(next) {
            n.put(TD_NEXT, nx);
        }
        let mut mgr = Mem::new(0x120);
        mgr.put(TM_HEAD, nodes[0].addr());
        mgr.put(TM_INTERNAL_TIME, 1.5f64);
        let mut chunk = Mem::new(16 * 3);
        for i in 0..3 {
            chunk.put(16 * i, 0x4000_0000usize + i * 0x1000);
        }
        let mut table = Mem::new(8);
        table.put(0, chunk.addr());
        assert_eq!(unsafe { due_timers_with(mgr.addr(), 1.0, table.addr(), 3) }, 2);
        // NaN never compares greater: Tick stops, so does the walk.
        mgr.put(TM_INTERNAL_TIME, f64::NAN);
        assert_eq!(unsafe { due_timers_with(mgr.addr(), 1.0, table.addr(), 3) }, 0);
        // An empty list.
        mgr.put(TM_HEAD, 0usize);
        assert_eq!(unsafe { due_timers_with(mgr.addr(), 1.0, table.addr(), 3) }, 0);
    }

    #[test]
    fn tick_target_reads_only_the_target_field() {
        let mut tf = Mem::new(0x48);
        tf.put(TICK_FN_TARGET, 0usize);
        unsafe { tick_target(tf.addr()) };
        tf.put(TICK_FN_TARGET, 0xdead_beef_0000usize);
        unsafe { tick_target(tf.addr()) };
        tick_fn(tf.addr());
        hint(0);
        hint(usize::MAX);
    }
}
