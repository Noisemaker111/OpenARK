//! Lock-free open-addressing index replacing UE4's 4096-bucket FName hash chains.
use crate::{BIT_FNAME, active};
use ark_server_abi::offsets::NAMES_PTR;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};

// UE4.5's NameHash has only 4,096 buckets for ~285,000 FNames (avg chain length 70, max 101).
// We index the same append-only TNameEntryArray in a 1M-slot open-addressing table.
const ANSI_SLOTS: usize = 1 << 20;
const ANSI_MASK: usize = ANSI_SLOTS - 1;
const WIDE_SLOTS: usize = 1 << 16;
const WIDE_MASK: usize = WIDE_SLOTS - 1;
const MAX_PROBE: usize = 64;

#[repr(C)]
struct NameEntryArray {
    chunks: [*const *const NameEntry; 256],
    num_elements: AtomicI32,
    num_chunks: AtomicI32,
}

#[repr(C)]
struct NameEntry {
    index: i32,
    _pad: i32,
    hash_next: *const NameEntry,
}

impl NameEntry {
    #[inline]
    unsafe fn ansi_ptr(&self) -> *const u8 {
        unsafe { (self as *const Self as *const u8).add(0x10) }
    }
    #[inline]
    unsafe fn wide_ptr(&self) -> *const u32 {
        unsafe { (self as *const Self as *const u8).add(0x10) as *const u32 }
    }
}

struct FNameIndex {
    ansi: Box<[AtomicUsize]>,
    wide: Box<[AtomicUsize]>,
    indexed_count: AtomicI32,
    overflowed: AtomicBool,
    sync_lock: Mutex<()>,
}

static FNAME_INDEX: OnceLock<FNameIndex> = OnceLock::new();
pub(crate) static FNAME_ANSI_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static FNAME_WIDE_ORIG: AtomicUsize = AtomicUsize::new(0);

#[inline]
fn fold_ascii(b: u8) -> u8 {
    if b.is_ascii_uppercase() { b + 32 } else { b }
}

#[inline]
unsafe fn hash_ansi_ci(mut p: *const u8) -> Option<usize> {
    let mut h: u64 = 0xcbf29ce484222325;
    loop {
        let b = unsafe { *p };
        if b == 0 {
            h ^= h >> 33;
            h = h.wrapping_mul(0xff51afd7ed558ccd);
            h ^= h >> 33;
            return Some(h as usize);
        }
        if b >= 0x80 {
            return None;
        }
        h ^= fold_ascii(b) as u64;
        h = h.wrapping_mul(0x100000001b3);
        p = unsafe { p.add(1) };
    }
}

#[inline]
unsafe fn eq_ansi_cs(mut a: *const u8, mut b: *const u8) -> bool {
    loop {
        let ca = unsafe { *a };
        let cb = unsafe { *b };
        if ca != cb {
            return false;
        }
        if ca == 0 {
            return true;
        }
        a = unsafe { a.add(1) };
        b = unsafe { b.add(1) };
    }
}

#[inline]
unsafe fn eq_ansi_ci(mut a: *const u8, mut b: *const u8) -> bool {
    loop {
        let ca = unsafe { *a };
        let cb = unsafe { *b };
        if fold_ascii(ca) != fold_ascii(cb) {
            return false;
        }
        if ca == 0 {
            return true;
        }
        a = unsafe { a.add(1) };
        b = unsafe { b.add(1) };
    }
}

#[inline]
unsafe fn hash_wide_ci(mut p: *const u32) -> Option<usize> {
    let mut h: u64 = 0xcbf29ce484222325;
    loop {
        let c = unsafe { *p };
        if c == 0 {
            h ^= h >> 33;
            h = h.wrapping_mul(0xff51afd7ed558ccd);
            h ^= h >> 33;
            return Some(h as usize);
        }
        if c >= 0x80 {
            return None;
        }
        h ^= fold_ascii(c as u8) as u64;
        h = h.wrapping_mul(0x100000001b3);
        p = unsafe { p.add(1) };
    }
}

#[inline]
unsafe fn eq_wide_ci(mut a: *const u32, mut b: *const u32) -> bool {
    loop {
        let ca = unsafe { *a };
        let cb = unsafe { *b };
        if ca == 0 || cb == 0 {
            return ca == cb;
        }
        if ca >= 0x80 || cb >= 0x80 {
            return false;
        }
        if fold_ascii(ca as u8) != fold_ascii(cb as u8) {
            return false;
        }
        a = unsafe { a.add(1) };
        b = unsafe { b.add(1) };
    }
}

impl FNameIndex {
    fn get() -> &'static Self {
        FNAME_INDEX.get_or_init(|| {
            let ansi: Vec<AtomicUsize> = (0..ANSI_SLOTS).map(|_| AtomicUsize::new(0)).collect();
            let wide: Vec<AtomicUsize> = (0..WIDE_SLOTS).map(|_| AtomicUsize::new(0)).collect();
            FNameIndex {
                ansi: ansi.into_boxed_slice(),
                wide: wide.into_boxed_slice(),
                indexed_count: AtomicI32::new(0),
                overflowed: AtomicBool::new(false),
                sync_lock: Mutex::new(()),
            }
        })
    }

    #[inline]
    fn names_array() -> Option<&'static NameEntryArray> {
        let ptr = unsafe { *(NAMES_PTR as *const *const NameEntryArray) };
        if ptr.is_null() { None } else { Some(unsafe { &*ptr }) }
    }

    #[inline]
    fn ensure_synced(&self) -> bool {
        let Some(names) = Self::names_array() else { return false };
        let total = names.num_elements.load(Ordering::Acquire);
        if self.indexed_count.load(Ordering::Acquire) >= total {
            return true;
        }
        self.sync_slow(names)
    }

    #[cold]
    fn sync_slow(&self, names: &NameEntryArray) -> bool {
        let _g = self.sync_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut i = self.indexed_count.load(Ordering::Relaxed);
        let total = names.num_elements.load(Ordering::Acquire);
        while i < total {
            let chunk_idx = (i as usize) >> 14;
            let elem_idx = (i as usize) & 0x3fff;
            if chunk_idx >= 256 {
                break;
            }
            let chunk = names.chunks[chunk_idx];
            if chunk.is_null() {
                break;
            }
            let entry = unsafe { (*chunk.add(elem_idx)) as *const NameEntry };
            if entry.is_null() {
                // Hardcoded EName enum slots (< 2048) contain permanent unused gaps; beyond 2048,
                // NULL means an in-flight concurrent insert at the tail.
                if i < 2048 {
                    i += 1;
                    continue;
                }
                break;
            }
            self.insert_entry(entry);
            i += 1;
        }
        self.indexed_count.store(i, Ordering::Release);
        i >= names.num_elements.load(Ordering::Acquire)
    }

    #[inline]
    fn index_one(&self, name_index: i32) {
        if name_index < 0 {
            return;
        }
        let Some(names) = Self::names_array() else { return };
        let chunk_idx = (name_index as usize) >> 14;
        let elem_idx = (name_index as usize) & 0x3fff;
        if chunk_idx >= 256 {
            return;
        }
        let chunk = names.chunks[chunk_idx];
        if chunk.is_null() {
            return;
        }
        let entry = unsafe { *chunk.add(elem_idx) };
        if !entry.is_null() {
            self.insert_entry(entry);
        }
    }

    fn insert_entry(&self, entry: *const NameEntry) {
        let is_wide = unsafe { ((*entry).index & 1) != 0 };
        let (table, mask, h_opt) = if !is_wide {
            (&*self.ansi, ANSI_MASK, unsafe { hash_ansi_ci((*entry).ansi_ptr()) })
        } else {
            (&*self.wide, WIDE_MASK, unsafe { hash_wide_ci((*entry).wide_ptr()) })
        };
        let Some(h) = h_opt else { return };
        for step in 0..MAX_PROBE {
            let slot = &table[(h + step) & mask];
            let cur = slot.load(Ordering::Relaxed);
            if cur == 0 {
                slot.store(entry as usize, Ordering::Release);
                return;
            }
            if cur == entry as usize {
                return;
            }
        }
        self.overflowed.store(true, Ordering::Release);
    }
}

pub(crate) extern "C" fn fname_init_ansi(in_name: *const u8, find_type: i32, case_insensitive: i32, out_index: *mut i32) -> u8 {
    let original: extern "C" fn(*const u8, i32, i32, *mut i32) -> u8 =
        unsafe { std::mem::transmute(FNAME_ANSI_ORIG.load(Ordering::Relaxed)) };
    if !active(BIT_FNAME) || find_type == 2 || (case_insensitive != 0 && case_insensitive != 1) || in_name.is_null() || unsafe { *out_index >= 0 } {
        return original(in_name, find_type, case_insensitive, out_index);
    }
    let Some(h) = (unsafe { hash_ansi_ci(in_name) }) else {
        return original(in_name, find_type, case_insensitive, out_index);
    };
    let idx = FNameIndex::get();
    let synced = idx.ensure_synced();
    let ci = case_insensitive != 0;
    for step in 0..MAX_PROBE {
        let p = idx.ansi[(h + step) & ANSI_MASK].load(Ordering::Acquire);
        if p == 0 {
            if find_type == 0 && synced && !idx.overflowed.load(Ordering::Acquire) {
                return 0;
            }
            let r = original(in_name, find_type, case_insensitive, out_index);
            if r != 0 {
                idx.index_one(unsafe { *out_index });
                idx.ensure_synced();
            }
            return r;
        }
        let entry = p as *const NameEntry;
        let matched = if ci {
            unsafe { eq_ansi_ci((*entry).ansi_ptr(), in_name) }
        } else {
            unsafe { eq_ansi_cs((*entry).ansi_ptr(), in_name) }
        };
        if matched {
            unsafe { *out_index = (*entry).index >> 1 };
            return 1;
        }
    }
    let r = original(in_name, find_type, case_insensitive, out_index);
    if r != 0 {
        idx.index_one(unsafe { *out_index });
        idx.ensure_synced();
    }
    r
}

pub(crate) extern "C" fn fname_init_wide(in_name: *const u32, find_type: i32, case_insensitive: i32, out_index: *mut i32) -> u8 {
    let original: extern "C" fn(*const u32, i32, i32, *mut i32) -> u8 =
        unsafe { std::mem::transmute(FNAME_WIDE_ORIG.load(Ordering::Relaxed)) };
    if !active(BIT_FNAME) || find_type == 2 || case_insensitive != 1 || in_name.is_null() || unsafe { *out_index >= 0 } {
        return original(in_name, find_type, case_insensitive, out_index);
    }
    let Some(h) = (unsafe { hash_wide_ci(in_name) }) else {
        return original(in_name, find_type, case_insensitive, out_index);
    };
    let idx = FNameIndex::get();
    let synced = idx.ensure_synced();
    for step in 0..MAX_PROBE {
        let p = idx.wide[(h + step) & WIDE_MASK].load(Ordering::Acquire);
        if p == 0 {
            if find_type == 0 && synced && !idx.overflowed.load(Ordering::Acquire) {
                return 0;
            }
            let r = original(in_name, find_type, case_insensitive, out_index);
            if r != 0 {
                idx.index_one(unsafe { *out_index });
                idx.ensure_synced();
            }
            return r;
        }
        let entry = p as *const NameEntry;
        if unsafe { eq_wide_ci((*entry).wide_ptr(), in_name) } {
            unsafe { *out_index = (*entry).index >> 1 };
            return 1;
        }
    }
    let r = original(in_name, find_type, case_insensitive, out_index);
    if r != 0 {
        idx.index_one(unsafe { *out_index });
        idx.ensure_synced();
    }
    r
}
