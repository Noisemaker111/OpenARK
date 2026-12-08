//! Wait-free flattened (UClass, FName) -> UFunction dispatch cache for UClass::FindFunctionByName.
use crate::{BIT_FIND_FUNC, active_gt_fast};
use ark_server_abi::ue::gframe_counter;
use std::cell::UnsafeCell;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

// UE4.5 walks FuncMap, Interfaces, and every SuperStruct on every call; flattening after
// startup (GFrameCounter >= 10) turns 8-15 hash lookups into one O(1) wait-free read.
pub(crate) static FIND_FUNC_ORIG: AtomicUsize = AtomicUsize::new(0);

const FF_ARENA_CAP: usize = 1 << 14;
const FF_TABLE_SLOTS: usize = 1 << 15;
const FF_TABLE_MASK: usize = FF_TABLE_SLOTS - 1;
const FF_MAX_PROBE: usize = 32;

#[derive(Clone, Copy)]
struct FuncEntry {
    class: usize,
    fname: u64,
    func: usize,
}

struct FuncDispatchTable {
    slots: Box<[AtomicU32]>,
    arena: Box<[UnsafeCell<FuncEntry>]>,
    count: AtomicU32,
    insert_lock: Mutex<()>,
}
unsafe impl Sync for FuncDispatchTable {}

static FUNC_TABLE: OnceLock<FuncDispatchTable> = OnceLock::new();

impl FuncDispatchTable {
    fn get() -> &'static Self {
        FUNC_TABLE.get_or_init(|| {
            let slots: Vec<AtomicU32> = (0..FF_TABLE_SLOTS).map(|_| AtomicU32::new(0)).collect();
            let arena: Vec<_> = (0..FF_ARENA_CAP)
                .map(|_| UnsafeCell::new(FuncEntry { class: 0, fname: 0, func: 0 }))
                .collect();
            FuncDispatchTable {
                slots: slots.into_boxed_slice(),
                arena: arena.into_boxed_slice(),
                count: AtomicU32::new(0),
                insert_lock: Mutex::new(()),
            }
        })
    }

    #[inline]
    fn hash(class: usize, fname: u64) -> usize {
        let mut h = (class as u64).wrapping_mul(0x9e3779b97f4a7c15) ^ fname.wrapping_mul(0xbf58476d1ce4e5b9);
        h ^= h >> 30;
        h = h.wrapping_mul(0xbf58476d1ce4e5b9);
        h ^= h >> 27;
        h as usize
    }

    #[inline]
    fn lookup(&self, class: usize, fname: u64) -> Option<usize> {
        let h = Self::hash(class, fname);
        for step in 0..FF_MAX_PROBE {
            let idx = self.slots[(h + step) & FF_TABLE_MASK].load(Ordering::Acquire);
            if idx == 0 {
                return None;
            }
            let e = unsafe { *self.arena[(idx - 1) as usize].get() };
            if e.class == class && e.fname == fname {
                return Some(e.func);
            }
        }
        None
    }

    #[cold]
    fn insert(&self, class: usize, fname: u64, func: usize) {
        let _g = self.insert_lock.lock().unwrap_or_else(|e| e.into_inner());
        let h = Self::hash(class, fname);
        for step in 0..FF_MAX_PROBE {
            let slot = &self.slots[(h + step) & FF_TABLE_MASK];
            let idx = slot.load(Ordering::Relaxed);
            if idx == 0 {
                let n = self.count.load(Ordering::Relaxed) as usize;
                if n >= FF_ARENA_CAP {
                    return;
                }
                unsafe { *self.arena[n].get() = FuncEntry { class, fname, func } };
                self.count.store((n + 1) as u32, Ordering::Relaxed);
                slot.store((n + 1) as u32, Ordering::Release);
                return;
            }
            let e = unsafe { *self.arena[(idx - 1) as usize].get() };
            if e.class == class && e.fname == fname {
                return;
            }
        }
    }
}

pub(crate) extern "C" fn find_function_by_name(class: usize, fname: u64, include_super: i32) -> usize {
    let original: extern "C" fn(usize, u64, i32) -> usize =
        unsafe { std::mem::transmute(FIND_FUNC_ORIG.load(Ordering::Relaxed)) };
    if !active_gt_fast(BIT_FIND_FUNC) || include_super == 0 || class == 0 || gframe_counter() < 10 {
        return original(class, fname, include_super);
    }
    let tbl = FuncDispatchTable::get();
    if let Some(f) = tbl.lookup(class, fname) {
        return f;
    }
    let f = original(class, fname, include_super);
    tbl.insert(class, fname, f);
    f
}
