//! O(1) open-addressing FName lookup table (ANSI + Wide) replacing UE4 linked-list scans.
use super::*;

//   +0x08: HashNext (*const FNameEntry)
//   +0x10: AnsiName ([u8; ...]) or WideName ([u16; ...])
#[repr(C)]
pub(super) struct FNameEntry {
    pub(super) index: i32,
    pub(super) _pad: i32,
    pub(super) hash_next: *const FNameEntry,
}

impl FNameEntry {
    #[inline]
    pub(super) unsafe fn ansi_ptr(&self) -> *const u8 {
        unsafe { (self as *const Self as *const u8).add(0x10) }
    }
    #[inline]
    pub(super) unsafe fn wide_ptr(&self) -> *const u16 {
        unsafe { (self as *const Self as *const u8).add(0x10) as *const u16 }
    }
}

// TStaticIndirectArrayThreadSafeRead<FNameEntry, 4194304, 16384> verified from FName::GetNames:
//   +0x000: Chunks ([*const *const FNameEntry; 256])
//   +0x800: NumElements (i32)
//   +0x804: NumChunks (i32)
#[repr(C)]
pub(super) struct NameEntryArray {
    pub(super) chunks: [*const *const FNameEntry; 256],
    pub(super) num_elements: AtomicI32,
    pub(super) num_chunks: AtomicI32,
}

pub(super) const ANSI_SLOTS: usize = 1 << 20; // 1M slots = 8 MB (handles up to 500k+ client FNames at <50% load)
pub(super) const WIDE_SLOTS: usize = 1 << 16; // 64K slots = 512 KB

pub(super) static FNAME_GETNAMES_ADDR: AtomicUsize = AtomicUsize::new(0);
/// Per detour: calls, and calls that fell back to the game's original code. A detour
/// that mostly falls back costs its own overhead on top of the original.
/// The third column counts fallbacks the replacement should have answered itself (for
/// FName: the name was already in the table before the call).
pub static COUNTS: [[AtomicU64; 3]; 16] = [const { [const { AtomicU64::new(0) }; 3] }; 16];
pub(super) const C_FNAME_ANSI: usize = 0;
pub(super) const C_FNAME_WIDE: usize = 1;
pub(super) const C_FIND_FUNC: usize = 2;
pub(super) const C_STASIS: usize = 3;
pub(super) const C_POI: usize = 4;
pub(super) const C_PAINTING: usize = 5;
pub(super) const C_UI_GEOM: usize = 6;
pub(super) const C_TAG_FRIENDLY: usize = 7;
pub(super) const C_VACUUM_BASE: usize = 8;
pub(super) const C_HUD_OVERLAP: usize = 9;
pub(super) const C_VOICE_STEAM: usize = 10;
pub(super) const C_HF_BORROW: usize = 11;
pub(super) const C_SLATE_TICK_PRUNE: usize = 12;
pub(super) const C_PHYS_CALC_AABB: usize = 13;
pub(super) const C_GET_INTERFACE: usize = 14;
pub(super) const C_FIND_FLOOR: usize = 15;
pub const COUNT_NAMES: [&str; 16] = [
    "FName ANSI",
    "FName Wide",
    "FindFunctionByName",
    "TickStasisForCharacter",
    "Tick_SearchForPOIs",
    "PaintingStreaming",
    "PopulateWidgetGeom",
    "TagFriendlyStructures",
    "IsPointInVacuumBase",
    "DrawUIHUD OverlappingActors",
    "VoiceEngineSteam::Tick",
    "HeightfieldDesc zero-copy",
    "Slate TickWidgets pruned",
    "PhysicsAsset::CalcAABB cached",
    "GetInterfaceAddress cached",
    "FindFloor stationary cache",
];

#[inline]

pub(super) fn hash_ansi_ascii(mut p: *const u8) -> Option<(u64, usize)> {
    let mut h: u64 = 0xcbf29ce484222325;
    let mut len = 0usize;
    loop {
        let b = unsafe { *p };
        if b == 0 {
            return Some((h, len));
        }
        if b >= 0x80 {
            return None;
        }
        let lb = if b.is_ascii_uppercase() { b + 32 } else { b };
        h ^= lb as u64;
        h = h.wrapping_mul(0x100000001b3);
        p = unsafe { p.add(1) };
        len += 1;
        if len > 1024 {
            return None;
        }
    }
}

/// FNV-1a 64-bit ASCII case-insensitive hash for UTF-16 (`wchar_t`) strings.
#[inline]
pub(super) fn hash_wide_ascii(mut p: *const u16) -> Option<(u64, usize)> {
    let mut h: u64 = 0xcbf29ce484222325;
    let mut len = 0usize;
    loop {
        let ch = unsafe { *p };
        if ch == 0 {
            return Some((h, len));
        }
        if ch >= 0x80 {
            return None;
        }
        let b = ch as u8;
        let lb = if b.is_ascii_uppercase() { b + 32 } else { b };
        h ^= lb as u64;
        h = h.wrapping_mul(0x100000001b3);
        p = unsafe { p.add(1) };
        len += 1;
        if len > 1024 {
            return None;
        }
    }
}

#[inline]
pub(super) unsafe fn eq_ansi_ci(mut a: *const u8, mut b: *const u8) -> bool {
    loop {
        let ca = unsafe { *a };
        let cb = unsafe { *b };
        if ca != cb {
            let la = if ca.is_ascii_uppercase() { ca + 32 } else { ca };
            let lb = if cb.is_ascii_uppercase() { cb + 32 } else { cb };
            if la != lb {
                return false;
            }
        }
        if ca == 0 {
            return true;
        }
        a = unsafe { a.add(1) };
        b = unsafe { b.add(1) };
    }
}

#[inline]
pub(super) unsafe fn eq_wide_ci(mut a: *const u16, mut b: *const u16) -> bool {
    loop {
        let ca = unsafe { *a };
        let cb = unsafe { *b };
        if ca != cb {
            if ca >= 0x80 || cb >= 0x80 {
                return false;
            }
            let la = (ca as u8).to_ascii_lowercase();
            let lb = (cb as u8).to_ascii_lowercase();
            if la != lb {
                return false;
            }
        }
        if ca == 0 {
            return true;
        }
        a = unsafe { a.add(1) };
        b = unsafe { b.add(1) };
    }
}

/// `EName::NAME_MaxHardcodedNameIndex` in `ShooterGame.pdb` is `501`.
/// Permanent NULL holes only exist strictly below `502`; at or above `502` a NULL slot
/// can only be an in-flight concurrent allocation.
pub(super) const MAX_HARDCODED_NAME_INDEX: i32 = 502;

/// Pack `(tag24 << 40) | (entry_ptr_low40)`? No: pointers on Windows x64 can be >40 bits,
/// so store `entry_ptr: AtomicUsize` directly (`0` = empty) in slots!
pub(super) struct OpenPtrIndex {
    pub(super) slots: Box<[AtomicUsize]>,
    pub(super) mask: usize,
    pub(super) wide: bool,
    pub(super) synced: AtomicI32,
    pub(super) overflowed: AtomicBool,
    pub(super) sync_lock: Mutex<()>,
}

pub(super) static ANSI_INDEX: OnceLock<OpenPtrIndex> = OnceLock::new();
pub(super) static WIDE_INDEX: OnceLock<OpenPtrIndex> = OnceLock::new();

impl OpenPtrIndex {
    pub(super) fn new(cap: usize, wide: bool) -> Self {
        let slots: Vec<AtomicUsize> = (0..cap).map(|_| AtomicUsize::new(0)).collect();
        Self {
            slots: slots.into_boxed_slice(),
            mask: cap - 1,
            wide,
            synced: AtomicI32::new(0),
            overflowed: AtomicBool::new(false),
            sync_lock: Mutex::new(()),
        }
    }

    #[inline]
    pub(super) fn names_array() -> Option<&'static NameEntryArray> {
        let f_addr = FNAME_GETNAMES_ADDR.load(Ordering::Relaxed);
        if f_addr == 0 {
            return None;
        }
        let f: unsafe extern "system" fn() -> *const NameEntryArray = unsafe { core::mem::transmute(f_addr) };
        let p = unsafe { f() };
        if p.is_null() { None } else { Some(unsafe { &*p }) }
    }

    pub(super) fn insert_entry(&self, entry: *const FNameEntry) {
        if entry.is_null() {
            return;
        }
        let is_wide = unsafe { ((*entry).index & 1) != 0 };
        if is_wide != self.wide {
            return;
        }
        let hash = if self.wide {
            hash_wide_ascii(unsafe { (*entry).wide_ptr() })
        } else {
            hash_ansi_ascii(unsafe { (*entry).ansi_ptr() })
        };
        let Some((h, _)) = hash else { return };
        let mut idx = (h as usize) & self.mask;
        for _ in 0..64 {
            let cur = self.slots[idx].load(Ordering::Relaxed);
            if cur == entry as usize {
                return;
            }
            if cur == 0
                && self.slots[idx]
                    .compare_exchange(0, entry as usize, Ordering::Release, Ordering::Relaxed)
                    .is_ok()
            {
                return;
            }
            idx = (idx + 1) & self.mask;
        }
        self.overflowed.store(true, Ordering::Release);
    }

    #[cold]
    pub(super) fn catch_up(&self, names: &NameEntryArray) -> bool {
        let Ok(_g) = self.sync_lock.try_lock() else { return false };
        let target = names.num_elements.load(Ordering::Acquire);
        let mut i = self.synced.load(Ordering::Relaxed);
        let mut complete = true;
        while i < target {
            let ci = (i as usize) >> 14;
            let ei = (i as usize) & 0x3fff;
            if ci >= 256 {
                complete = false;
                break;
            }
            let chunk = names.chunks[ci];
            if chunk.is_null() {
                complete = false;
                break;
            }
            let entry = unsafe { *chunk.add(ei) };
            if entry.is_null() {
                if i >= MAX_HARDCODED_NAME_INDEX || i + 32 >= target {
                    complete = false;
                    break;
                }
                i += 1;
                continue;
            }
            self.insert_entry(entry);
            i += 1;
        }
        self.synced.store(i, Ordering::Release);
        complete
    }

    #[inline]
    pub(super) fn find_ansi(&self, s: *const u8) -> (Option<i32>, bool, i32) {
        self.find_ansi_in(s, Self::names_array())
    }

    #[inline]
    pub(super) fn find_ansi_in(&self, s: *const u8, names: Option<&NameEntryArray>) -> (Option<i32>, bool, i32) {
        let Some((h, _)) = hash_ansi_ascii(s) else { return (None, false, 0) };
        let mut complete = true;
        let synced_before = if let Some(names) = names {
            let cur_synced = self.synced.load(Ordering::Acquire);
            if names.num_elements.load(Ordering::Acquire) > cur_synced {
                complete = self.catch_up(names);
                self.synced.load(Ordering::Acquire)
            } else {
                cur_synced
            }
        } else {
            complete = false;
            0
        };
        if self.overflowed.load(Ordering::Acquire) {
            complete = false;
        }
        let mut idx = (h as usize) & self.mask;
        for _ in 0..64 {
            let cur = self.slots[idx].load(Ordering::Acquire);
            if cur == 0 {
                return (None, complete, synced_before);
            }
            let e = unsafe { &*(cur as *const FNameEntry) };
            if unsafe { eq_ansi_ci(e.ansi_ptr(), s) } {
                return (Some(e.index >> 1), true, synced_before);
            }
            idx = (idx + 1) & self.mask;
        }
        (None, false, synced_before)
    }

    #[inline]
    pub(super) fn find_wide(&self, s: *const u16) -> (Option<i32>, bool) {
        let Some((h, _)) = hash_wide_ascii(s) else { return (None, false) };
        let mut complete = true;
        if let Some(names) = Self::names_array() {
            if names.num_elements.load(Ordering::Acquire) > self.synced.load(Ordering::Acquire) {
                complete = self.catch_up(names);
            }
        } else {
            complete = false;
        }
        if self.overflowed.load(Ordering::Acquire) {
            complete = false;
        }
        let mut idx = (h as usize) & self.mask;
        for _ in 0..64 {
            let cur = self.slots[idx].load(Ordering::Acquire);
            if cur == 0 {
                return (None, complete);
            }
            let e = unsafe { &*(cur as *const FNameEntry) };
            if unsafe { eq_wide_ci(e.wide_ptr(), s) } {
                return (Some(e.index >> 1), true);
            }
            idx = (idx + 1) & self.mask;
        }
        (None, false)
    }
}

pub(super) unsafe extern "system" fn fname_find_or_add_ansi(
    name: *const u8,
    find_type: i32,
    name_case: i32,
    out_idx: *mut i32,
) -> bool {
    let mut checked_synced: Option<i32> = None;
    // Fast path for normal Find (0) or Add (1) when caller didn't pre-supply an index.
    if !name.is_null() && !out_idx.is_null() && unsafe { *out_idx } < 0 && find_type != 2 {
        let idx = ANSI_INDEX.get_or_init(|| OpenPtrIndex::new(ANSI_SLOTS, false));
        match idx.find_ansi(name) {
            (Some(found), _, _) => {
                unsafe { *out_idx = found };
                count(C_FNAME_ANSI, false);
                return true;
            }
            // FNAME_Find (0) on a fully-synced ASCII name that isn't in the table: return false directly.
            (None, true, _) if find_type == 0 => {
                count(C_FNAME_ANSI, false);
                return false;
            }
            (None, true, synced) => {
                checked_synced = Some(synced);
            }
            _ => {}
        }
    }
    count(C_FNAME_ANSI, true);
    let orig: unsafe extern "system" fn(*const u8, i32, i32, *mut i32) -> bool =
        unsafe { core::mem::transmute(FNAME_ANSI_ORIG.load(Ordering::Acquire)) };
    let r = unsafe { orig(name, find_type, name_case, out_idx) };
    if let Some(before) = checked_synced {
        if r && !out_idx.is_null() && unsafe { *out_idx } < before {
            let n = COUNTS[C_FNAME_ANSI][2].fetch_add(1, Ordering::Relaxed);
            if n < 8 {
                let text = unsafe { std::ffi::CStr::from_ptr(name as *const _) }.to_string_lossy();
                crate::log(&format!(
                    "cpufix: FName ANSI index missed existing {text:?} (index {}, synced {before}, find {find_type})",
                    unsafe { *out_idx }
                ));
            }
        }
    }
    r
}

pub(super) unsafe extern "system" fn fname_find_or_add_wide(
    name: *const u16,
    find_type: i32,
    name_case: i32,
    out_idx: *mut i32,
) -> bool {
    if !name.is_null() && !out_idx.is_null() && unsafe { *out_idx } < 0 && find_type != 2 {
        let idx = WIDE_INDEX.get_or_init(|| OpenPtrIndex::new(WIDE_SLOTS, true));
        match idx.find_wide(name) {
            (Some(found), _) => {
                unsafe { *out_idx = found };
                count(C_FNAME_WIDE, false);
                return true;
            }
            (None, true) if find_type == 0 => {
                count(C_FNAME_WIDE, false);
                return false;
            }
            _ => {}
        }
    }
    count(C_FNAME_WIDE, true);
    let orig: unsafe extern "system" fn(*const u16, i32, i32, *mut i32) -> bool =
        unsafe { core::mem::transmute(FNAME_WIDE_ORIG.load(Ordering::Acquire)) };
    unsafe { orig(name, find_type, name_case, out_idx) }
}

// ---------------------------------------------------------------------------
// 2. Wait-free flattened UClass::FindFunctionByName dispatch table
// ---------------------------------------------------------------------------
// Validated against `(class_ptr, UObjectBase::Name @ +0x18, UClass::FuncMap.ArrayNum @ +0x110)`
// so GC/map-reload pointer reuse can never return a stale UFunction*.
pub(super) static FIND_FUNC_ORIG: AtomicUsize = AtomicUsize::new(0);

pub(super) const FF_ARENA_CAP: usize = 1 << 16; // 65,536 entries

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fname_ascii_hash_is_case_insensitive_and_matches_wide() {
        let a1 = b"PrimaryActorTick\0";
        let a2 = b"primaryactortick\0";
        let w1: Vec<u16> = "PRIMARYACTORTICK\0".encode_utf16().collect();
        let h1 = hash_ansi_ascii(a1.as_ptr()).unwrap();
        let h2 = hash_ansi_ascii(a2.as_ptr()).unwrap();
        let hw = hash_wide_ascii(w1.as_ptr()).unwrap();
        assert_eq!(h1, h2);
        assert_eq!(h1, hw);
        assert!(unsafe { eq_ansi_ci(a1.as_ptr(), a2.as_ptr()) });
        let w2: Vec<u16> = "PrimaryActorTick\0".encode_utf16().collect();
        assert!(unsafe { eq_wide_ci(w1.as_ptr(), w2.as_ptr()) });
        // Non-ASCII cleanly falls back to None.
        let non_ascii = [0xc3u8, 0xa9, 0];
        assert!(hash_ansi_ascii(non_ascii.as_ptr()).is_none());
    }


    #[test]
    fn fname_index_handles_overflow_and_dynamic_null_holes() {
        #[repr(C)]
        struct FakeAnsiEntry {
            header: FNameEntry,
            text: [u8; 32],
        }
        fn make_entry(name_idx: i32, s: &str) -> Box<FakeAnsiEntry> {
            let mut text = [0u8; 32];
            text[..s.len()].copy_from_slice(s.as_bytes());
            Box::new(FakeAnsiEntry {
                header: FNameEntry { index: name_idx << 1, _pad: 0, hash_next: core::ptr::null() },
                text,
            })
        }

        // 1. Overflow disables negative caching (`complete` must become false).
        let tiny = OpenPtrIndex::new(4, false);
        let entries: Vec<Box<FakeAnsiEntry>> = (0..10).map(|i| make_entry(i, &format!("Name_{i}"))).collect();
        for e in &entries {
            tiny.insert_entry(&e.header);
        }
        assert!(tiny.overflowed.load(Ordering::Acquire));
        let mut chunk0 = vec![core::ptr::null::<FNameEntry>(); 16384];
        for (i, e) in entries.iter().enumerate() {
            chunk0[i] = &e.header;
        }
        let mut chunks = [core::ptr::null::<*const FNameEntry>(); 256];
        chunks[0] = chunk0.as_ptr();
        let names = NameEntryArray { chunks, num_elements: AtomicI32::new(10), num_chunks: AtomicI32::new(1) };
        tiny.synced.store(10, Ordering::Release);
        let (hit, complete, _) = tiny.find_ansi_in(b"DefinitelyAbsent\0".as_ptr(), Some(&names));
        assert_eq!(hit, None);
        assert!(!complete, "overflowed index must never claim complete negative hit");

        // 2. Hardcoded NULL hole (< 502) is skipped, but dynamic NULL hole (>= 502) stops sync.
        let idx = OpenPtrIndex::new(1024, false);
        let mut chunk = vec![core::ptr::null::<FNameEntry>(); 16384];
        let e_low = make_entry(10, "LowName");
        let e_mid = make_entry(501, "LastHardcoded");
        let e_after = make_entry(505, "AfterHole");
        chunk[10] = &e_low.header;
        chunk[501] = &e_mid.header;
        // chunk[502] left NULL even though num_elements is 600 (> 32 past 502).
        chunk[505] = &e_after.header;
        let mut chunks2 = [core::ptr::null::<*const FNameEntry>(); 256];
        chunks2[0] = chunk.as_ptr();
        let names2 = NameEntryArray { chunks: chunks2, num_elements: AtomicI32::new(600), num_chunks: AtomicI32::new(1) };
        let (found_low, complete_low, synced) = idx.find_ansi_in(b"lowname\0".as_ptr(), Some(&names2));
        assert_eq!(found_low, Some(10));
        assert!(complete_low);
        assert_eq!(synced, 502, "sync must stop at first NULL hole >= 502");
        let (found_miss, complete_miss, _) = idx.find_ansi_in(b"AfterHole\0".as_ptr(), Some(&names2));
        assert_eq!(found_miss, None);
        assert!(!complete_miss, "unsynced dynamic NULL hole must report incomplete");
    }
}
