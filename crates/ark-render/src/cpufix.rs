//! Proven game-thread CPU fixes ported from `crates/arkfix` to the Windows client DLL.
//!
//! Every target address is looked up from `ShooterGame.pdb` at load time, and every
//! function prologue is verified byte-for-byte before installing an x64 detour trampoline:
//! 1. O(1) open-addressing `FName` lookup (ANSI + UTF-16 Wide), replacing Unreal's
//!    4096-bucket linked-list `_stricmp` scan + per-character `__imp_toupper` calls.
//! 2. Wait-free flattened `UClass::FindFunctionByName` dispatch table, replacing the
//!    per-call `FuncMap` + `Interfaces` + `SuperStruct` chain walk.
//!
//! Disable with `-noarkcpufix` for clean A/B comparisons.
use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualProtect,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

// ---------------------------------------------------------------------------
// PDB-verified symbols and Windows x64 prologues (ShooterGame.exe)
// ---------------------------------------------------------------------------
pub const SYM_FIND_FUNCTION: &str =
    "?FindFunctionByName@UClass@@QEBAPEAVUFunction@@VFName@@W4Type@EIncludeSuperFlag@@@Z";
pub const SYM_FNAME_ANSI: &str =
    "??$InitInternal_FindOrAddNameEntry@D@FName@@CA_NPEBDW4EFindName@@W4ENameCase@@AEAH@Z";
pub const SYM_FNAME_WIDE: &str =
    "??$InitInternal_FindOrAddNameEntry@_W@FName@@CA_NPEB_WW4EFindName@@W4ENameCase@@AEAH@Z";
pub const SYM_FNAME_GETNAMES: &str =
    "?GetNames@FName@@CAAEAV?$TStaticIndirectArrayThreadSafeRead@UFNameEntry@@$0EAAAAA@$0EAAA@@@XZ";
pub const SYM_GFRAME_COUNTER: &str = "?GFrameCounter@@3_KA";
pub const SYM_TICK_STASIS: &str =
    "?TickStasisForCharacter@AShooterPlayerController@@SAXPEAVUWorld@@PEAVAPrimalCharacter@@VFVector@@@Z";

// Exact RIP-independent prologues verified via `pdbscan disasm` on ShooterGame.exe:
// FindFunctionByName (15B): mov [rsp+8],rbx; mov [rsp+18h],r8d; mov [rsp+10h],rdx
pub const PROLOGUE_FIND_FUNCTION: &[u8] = &[
    0x48, 0x89, 0x5c, 0x24, 0x08, 0x44, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10,
];
// FName ANSI (17B): mov [rsp+18h],rbx; push rbp; push rsi; push r13..r15; sub rsp, 60h
pub const PROLOGUE_FNAME_ANSI: &[u8] = &[
    0x48, 0x89, 0x5c, 0x24, 0x18, 0x55, 0x56, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48, 0x83, 0xec, 0x60,
];
// FName Wide (15B): mov [rsp+8],rbx; mov [rsp+10h],rbp; mov [rsp+18h],rsi
pub const PROLOGUE_FNAME_WIDE: &[u8] = &[
    0x48, 0x89, 0x5c, 0x24, 0x08, 0x48, 0x89, 0x6c, 0x24, 0x10, 0x48, 0x89, 0x74, 0x24, 0x18,
];
// TickStasisForCharacter (17B, compiled /Od): mov [rsp+18h],r8; mov [rsp+10h],rdx; mov [rsp+8],rcx; push rsi; push rdi
pub const PROLOGUE_TICK_STASIS: &[u8] = &[
    0x4c, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x56, 0x57,
];

// ---------------------------------------------------------------------------
// Minimal x64 absolute detour trampoline (`ff 25 00 00 00 00 <u64>`, 14 bytes)
// ---------------------------------------------------------------------------
struct TrampolinePool {
    base: *mut u8,
    used: usize,
    cap: usize,
}
unsafe impl Send for TrampolinePool {}

static TRAMP_POOL: OnceLock<Mutex<TrampolinePool>> = OnceLock::new();

fn alloc_trampoline(size: usize) -> Option<*mut u8> {
    let aligned = (size + 15) & !15;
    let pool = TRAMP_POOL.get_or_init(|| {
        let p = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) };
        Mutex::new(TrampolinePool { base: p as *mut u8, used: 0, cap: if p.is_null() { 0 } else { 4096 } })
    });
    let mut g = pool.lock().unwrap();
    if g.base.is_null() || g.used + aligned > g.cap {
        return None;
    }
    let ptr = unsafe { g.base.add(g.used) };
    g.used += aligned;
    Some(ptr)
}

#[inline]
unsafe fn write_abs_jmp(dst: *mut u8, target: usize) {
    // jmp qword ptr [rip+0]; dq target (14 bytes, touches no registers)
    unsafe {
        *dst = 0xff;
        *dst.add(1) = 0x25;
        *(dst.add(2) as *mut u32) = 0;
        *(dst.add(6) as *mut u64) = target as u64;
    }
}

/// Verifies `expected_prologue` (must be >= 14 RIP-independent bytes) at `target`,
/// builds an executable trampoline executing the original bytes and jumping back, then
/// patches `target` to jump to `replacement`. Returns the trampoline address.
unsafe fn install_detour(target: usize, expected_prologue: &[u8], replacement: usize) -> Result<usize, &'static str> {
    let n = expected_prologue.len();
    if n < 14 {
        return Err("prologue shorter than 14 bytes");
    }
    let cur = unsafe { std::slice::from_raw_parts(target as *const u8, n) };
    if cur != expected_prologue {
        return Err("prologue bytes do not match this build");
    }
    let tramp = alloc_trampoline(n + 14).ok_or("VirtualAlloc for trampoline failed")?;
    unsafe {
        std::ptr::copy_nonoverlapping(cur.as_ptr(), tramp, n);
        write_abs_jmp(tramp.add(n), target + n);
        FlushInstructionCache(GetCurrentProcess(), tramp as *const c_void, n + 14);
    }

    let mut old = 0u32;
    if unsafe { VirtualProtect(target as *const c_void, n, PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
        return Err("VirtualProtect failed");
    }
    unsafe {
        write_abs_jmp(target as *mut u8, replacement);
        for i in 14..n {
            *((target + i) as *mut u8) = 0x90;
        }
        let mut _ignored = 0u32;
        VirtualProtect(target as *const c_void, n, old, &mut _ignored);
        FlushInstructionCache(GetCurrentProcess(), target as *const c_void, n);
    }
    Ok(tramp as usize)
}

// ---------------------------------------------------------------------------
// 1. O(1) open-addressing FName index (ANSI + UTF-16 Wide)
// ---------------------------------------------------------------------------
// FNameEntry layout verified from ShooterGame.pdb:
//   +0x00: Index (i32; bit 0 = bIsWide, index >> 1 = NAME_INDEX)
//   +0x08: HashNext (*const FNameEntry)
//   +0x10: AnsiName ([u8; ...]) or WideName ([u16; ...])
#[repr(C)]
struct FNameEntry {
    index: i32,
    _pad: i32,
    hash_next: *const FNameEntry,
}

impl FNameEntry {
    #[inline]
    unsafe fn ansi_ptr(&self) -> *const u8 {
        unsafe { (self as *const Self as *const u8).add(0x10) }
    }
    #[inline]
    unsafe fn wide_ptr(&self) -> *const u16 {
        unsafe { (self as *const Self as *const u8).add(0x10) as *const u16 }
    }
}

// TStaticIndirectArrayThreadSafeRead<FNameEntry, 4194304, 16384> verified from FName::GetNames:
//   +0x000: Chunks ([*const *const FNameEntry; 256])
//   +0x800: NumElements (i32)
//   +0x804: NumChunks (i32)
#[repr(C)]
struct NameEntryArray {
    chunks: [*const *const FNameEntry; 256],
    num_elements: AtomicI32,
    num_chunks: AtomicI32,
}

const ANSI_SLOTS: usize = 1 << 20; // 1M slots = 8 MB (handles up to 500k+ client FNames at <50% load)
const WIDE_SLOTS: usize = 1 << 16; // 64K slots = 512 KB

static FNAME_GETNAMES_ADDR: AtomicUsize = AtomicUsize::new(0);
static FNAME_ANSI_ORIG: AtomicUsize = AtomicUsize::new(0);
static FNAME_WIDE_ORIG: AtomicUsize = AtomicUsize::new(0);
static GFRAME_COUNTER_ADDR: AtomicUsize = AtomicUsize::new(0);

#[inline]
fn gframe_counter() -> u64 {
    let addr = GFRAME_COUNTER_ADDR.load(Ordering::Relaxed);
    if addr == 0 { 0 } else { unsafe { *(addr as *const u64) } }
}

/// FNV-1a 64-bit ASCII case-insensitive hash (returns `None` on non-ASCII byte > 0x7F).
#[inline]
fn hash_ansi_ascii(mut p: *const u8) -> Option<(u64, usize)> {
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
fn hash_wide_ascii(mut p: *const u16) -> Option<(u64, usize)> {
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
unsafe fn eq_ansi_ci(mut a: *const u8, mut b: *const u8) -> bool {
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
unsafe fn eq_wide_ci(mut a: *const u16, mut b: *const u16) -> bool {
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

/// Pack `(tag24 << 40) | (entry_ptr_low40)`? No: pointers on Windows x64 can be >40 bits,
/// so store `entry_ptr: AtomicUsize` directly (`0` = empty) in slots!
struct OpenPtrIndex {
    slots: Box<[AtomicUsize]>,
    mask: usize,
    wide: bool,
    synced: AtomicI32,
    sync_lock: Mutex<()>,
}

static ANSI_INDEX: OnceLock<OpenPtrIndex> = OnceLock::new();
static WIDE_INDEX: OnceLock<OpenPtrIndex> = OnceLock::new();

impl OpenPtrIndex {
    fn new(cap: usize, wide: bool) -> Self {
        let slots: Vec<AtomicUsize> = (0..cap).map(|_| AtomicUsize::new(0)).collect();
        Self {
            slots: slots.into_boxed_slice(),
            mask: cap - 1,
            wide,
            synced: AtomicI32::new(0),
            sync_lock: Mutex::new(()),
        }
    }

    #[inline]
    fn names_array() -> Option<&'static NameEntryArray> {
        let f_addr = FNAME_GETNAMES_ADDR.load(Ordering::Relaxed);
        if f_addr == 0 {
            return None;
        }
        let f: unsafe extern "system" fn() -> *const NameEntryArray = unsafe { core::mem::transmute(f_addr) };
        let p = unsafe { f() };
        if p.is_null() { None } else { Some(unsafe { &*p }) }
    }

    fn insert_entry(&self, entry: *const FNameEntry) {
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
            if cur == 0 {
                let _ = self.slots[idx].compare_exchange(0, entry as usize, Ordering::Release, Ordering::Relaxed);
                return;
            }
            if cur == entry as usize {
                return;
            }
            idx = (idx + 1) & self.mask;
        }
    }

    #[cold]
    fn catch_up(&self, names: &NameEntryArray) {
        let Ok(_g) = self.sync_lock.try_lock() else { return };
        let target = names.num_elements.load(Ordering::Acquire);
        let mut i = self.synced.load(Ordering::Relaxed);
        while i < target {
            let ci = (i as usize) >> 14;
            let ei = (i as usize) & 0x3fff;
            if ci >= 256 {
                break;
            }
            let chunk = names.chunks[ci];
            if chunk.is_null() {
                break;
            }
            let entry = unsafe { *chunk.add(ei) };
            if entry.is_null() {
                // Concurrent FName addition in flight: stop before this hole and retry next time.
                break;
            }
            self.insert_entry(entry);
            i += 1;
        }
        self.synced.store(i, Ordering::Release);
    }

    #[inline]
    fn find_ansi(&self, s: *const u8) -> Option<i32> {
        let (h, _) = hash_ansi_ascii(s)?;
        if let Some(names) = Self::names_array() {
            if names.num_elements.load(Ordering::Acquire) > self.synced.load(Ordering::Acquire) {
                self.catch_up(names);
            }
        }
        let mut idx = (h as usize) & self.mask;
        for _ in 0..64 {
            let cur = self.slots[idx].load(Ordering::Acquire);
            if cur == 0 {
                return None;
            }
            let e = unsafe { &*(cur as *const FNameEntry) };
            if unsafe { eq_ansi_ci(e.ansi_ptr(), s) } {
                return Some(e.index >> 1);
            }
            idx = (idx + 1) & self.mask;
        }
        None
    }

    #[inline]
    fn find_wide(&self, s: *const u16) -> Option<i32> {
        let (h, _) = hash_wide_ascii(s)?;
        if let Some(names) = Self::names_array() {
            if names.num_elements.load(Ordering::Acquire) > self.synced.load(Ordering::Acquire) {
                self.catch_up(names);
            }
        }
        let mut idx = (h as usize) & self.mask;
        for _ in 0..64 {
            let cur = self.slots[idx].load(Ordering::Acquire);
            if cur == 0 {
                return None;
            }
            let e = unsafe { &*(cur as *const FNameEntry) };
            if unsafe { eq_wide_ci(e.wide_ptr(), s) } {
                return Some(e.index >> 1);
            }
            idx = (idx + 1) & self.mask;
        }
        None
    }
}

unsafe extern "system" fn fname_find_or_add_ansi(
    name: *const u8,
    find_type: i32,
    name_case: i32,
    out_idx: *mut i32,
) -> bool {
    // Fast path for normal Find (0) or Add (1) when caller didn't pre-supply an index.
    if !name.is_null() && !out_idx.is_null() && unsafe { *out_idx } < 0 && find_type != 2 {
        let idx = ANSI_INDEX.get_or_init(|| OpenPtrIndex::new(ANSI_SLOTS, false));
        if let Some(found) = idx.find_ansi(name) {
            unsafe { *out_idx = found };
            return true;
        }
    }
    let orig: unsafe extern "system" fn(*const u8, i32, i32, *mut i32) -> bool =
        unsafe { core::mem::transmute(FNAME_ANSI_ORIG.load(Ordering::Relaxed)) };
    unsafe { orig(name, find_type, name_case, out_idx) }
}

unsafe extern "system" fn fname_find_or_add_wide(
    name: *const u16,
    find_type: i32,
    name_case: i32,
    out_idx: *mut i32,
) -> bool {
    if !name.is_null() && !out_idx.is_null() && unsafe { *out_idx } < 0 && find_type != 2 {
        let idx = WIDE_INDEX.get_or_init(|| OpenPtrIndex::new(WIDE_SLOTS, true));
        if let Some(found) = idx.find_wide(name) {
            unsafe { *out_idx = found };
            return true;
        }
    }
    let orig: unsafe extern "system" fn(*const u16, i32, i32, *mut i32) -> bool =
        unsafe { core::mem::transmute(FNAME_WIDE_ORIG.load(Ordering::Relaxed)) };
    unsafe { orig(name, find_type, name_case, out_idx) }
}

// ---------------------------------------------------------------------------
// 2. Wait-free flattened UClass::FindFunctionByName dispatch table
// ---------------------------------------------------------------------------
// Validated against `(class_ptr, UObjectBase::Name @ +0x18, UClass::FuncMap.ArrayNum @ +0x110)`
// so GC/map-reload pointer reuse can never return a stale UFunction*.
static FIND_FUNC_ORIG: AtomicUsize = AtomicUsize::new(0);

const FF_ARENA_CAP: usize = 1 << 14; // 16,384 entries
const FF_TABLE_SLOTS: usize = 1 << 15; // 32,768 slots
const FF_TABLE_MASK: usize = FF_TABLE_SLOTS - 1;
const FF_MAX_PROBE: usize = 32;

#[derive(Clone, Copy)]
struct FuncEntry {
    class: usize,
    class_name: u64,
    func_map_num: i32,
    fname: u64,
    func: usize,
}

struct FuncDispatchTable {
    slots: Box<[AtomicU32]>, // 0 = empty, i+1 = index into arena
    arena: Box<[UnsafeCell<FuncEntry>]>,
    count: AtomicU32,
    insert_lock: Mutex<()>,
}
unsafe impl Sync for FuncDispatchTable {}

static FUNC_TABLE: OnceLock<FuncDispatchTable> = OnceLock::new();

impl FuncDispatchTable {
    fn new() -> Self {
        let slots: Vec<AtomicU32> = (0..FF_TABLE_SLOTS).map(|_| AtomicU32::new(0)).collect();
        let arena: Vec<_> = (0..FF_ARENA_CAP)
            .map(|_| {
                UnsafeCell::new(FuncEntry { class: 0, class_name: 0, func_map_num: 0, fname: 0, func: 0 })
            })
            .collect();
        Self {
            slots: slots.into_boxed_slice(),
            arena: arena.into_boxed_slice(),
            count: AtomicU32::new(0),
            insert_lock: Mutex::new(()),
        }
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
    fn lookup(&self, class: usize, class_name: u64, func_map_num: i32, fname: u64) -> Option<usize> {
        let h = Self::hash(class, fname);
        for step in 0..FF_MAX_PROBE {
            let idx = self.slots[(h + step) & FF_TABLE_MASK].load(Ordering::Acquire);
            if idx == 0 {
                return None;
            }
            let e = unsafe { *self.arena[(idx - 1) as usize].get() };
            if e.class == class && e.fname == fname && e.class_name == class_name && e.func_map_num == func_map_num {
                return Some(e.func);
            }
        }
        None
    }

    #[cold]
    fn insert(&self, class: usize, class_name: u64, func_map_num: i32, fname: u64, func: usize) {
        let Ok(_g) = self.insert_lock.try_lock() else { return };
        let h = Self::hash(class, fname);
        for step in 0..FF_MAX_PROBE {
            let slot = &self.slots[(h + step) & FF_TABLE_MASK];
            let idx = slot.load(Ordering::Relaxed);
            if idx == 0 {
                let n = self.count.load(Ordering::Relaxed) as usize;
                if n >= FF_ARENA_CAP {
                    return;
                }
                unsafe {
                    *self.arena[n].get() = FuncEntry { class, class_name, func_map_num, fname, func };
                }
                self.count.store((n + 1) as u32, Ordering::Relaxed);
                slot.store((n + 1) as u32, Ordering::Release);
                return;
            }
            let e = unsafe { *self.arena[(idx - 1) as usize].get() };
            if e.class == class && e.fname == fname {
                if e.class_name == class_name && e.func_map_num == func_map_num {
                    return;
                }
                // Stale slot from recycled UClass* after map reload: allocate fresh arena entry
                // and atomically swing slot index (old entry remains valid for concurrent readers).
                let n = self.count.load(Ordering::Relaxed) as usize;
                if n >= FF_ARENA_CAP {
                    return;
                }
                unsafe {
                    *self.arena[n].get() = FuncEntry { class, class_name, func_map_num, fname, func };
                }
                self.count.store((n + 1) as u32, Ordering::Relaxed);
                slot.store((n + 1) as u32, Ordering::Release);
                return;
            }
        }
    }
}

unsafe extern "system" fn find_function_by_name(class: usize, fname: u64, include_super: i32) -> usize {
    let orig: unsafe extern "system" fn(usize, u64, i32) -> usize =
        unsafe { core::mem::transmute(FIND_FUNC_ORIG.load(Ordering::Relaxed)) };
    if class == 0 || include_super == 0 || gframe_counter() < 10 {
        return unsafe { orig(class, fname, include_super) };
    }
    let class_name = unsafe { *((class + 0x18) as *const u64) };
    let func_map_num = unsafe { *((class + 0x110) as *const i32) };
    let tbl = FUNC_TABLE.get_or_init(FuncDispatchTable::new);
    if let Some(f) = tbl.lookup(class, class_name, func_map_num, fname) {
        return f;
    }
    let res = unsafe { orig(class, fname, include_super) };
    if res != 0 {
        tbl.insert(class, class_name, func_map_num, fname, res);
    }
    res
}

// ---------------------------------------------------------------------------
// 3. Movement-gated AShooterPlayerController::TickStasisForCharacter (/Od)
// Compiled unoptimized (/Od, 12.8 KB) in ShooterGame.exe and runs a full-world
// octree sphere overlap every frame in single-player/listen-server. Skips redundant
// queries when the player moved <250 cm within 0.25 s (stasis timeout is seconds).
// ---------------------------------------------------------------------------
static TICK_STASIS_ORIG: AtomicUsize = AtomicUsize::new(0);

#[repr(C)]
#[derive(Clone, Copy)]
struct FVector {
    x: f32,
    y: f32,
    z: f32,
}

#[derive(Clone, Copy)]
struct StasisEntry {
    character: usize,
    x: f32,
    y: f32,
    z: f32,
    last_time: f64,
    valid: bool,
}

struct StasisCache {
    world: usize,
    entries: [StasisEntry; 64],
    next_evict: usize,
}

impl StasisCache {
    const fn new() -> Self {
        Self {
            world: 0,
            entries: [StasisEntry { character: 0, x: 0.0, y: 0.0, z: 0.0, last_time: 0.0, valid: false }; 64],
            next_evict: 0,
        }
    }

    fn should_skip(&mut self, world: usize, character: usize, loc: FVector, world_time: f64) -> bool {
        const MAX_DIST_SQ: f32 = 250.0 * 250.0;
        const REFRESH_SECS: f64 = 0.25;
        if self.world != world {
            self.world = world;
            for e in &mut self.entries {
                e.valid = false;
            }
            self.next_evict = 0;
        }
        let mut match_idx: Option<usize> = None;
        let mut free_idx: Option<usize> = None;
        for (i, e) in self.entries.iter().enumerate() {
            if !e.valid {
                if free_idx.is_none() {
                    free_idx = Some(i);
                }
                continue;
            }
            if character != 0 {
                if e.character == character {
                    match_idx = Some(i);
                    break;
                }
            } else if e.character == 0 {
                let (dx, dy, dz) = (loc.x - e.x, loc.y - e.y, loc.z - e.z);
                if dx * dx + dy * dy + dz * dz < MAX_DIST_SQ {
                    match_idx = Some(i);
                    break;
                }
            }
        }
        if let Some(i) = match_idx {
            let e = &mut self.entries[i];
            let (dx, dy, dz) = (loc.x - e.x, loc.y - e.y, loc.z - e.z);
            let dt = world_time - e.last_time;
            if dt >= 0.0 && dt < REFRESH_SECS && (dx * dx + dy * dy + dz * dz) < MAX_DIST_SQ {
                return true;
            }
            e.x = loc.x;
            e.y = loc.y;
            e.z = loc.z;
            e.last_time = world_time;
            return false;
        }
        let slot = free_idx.unwrap_or_else(|| {
            let s = self.next_evict;
            self.next_evict = (s + 1) & 63;
            s
        });
        self.entries[slot] = StasisEntry { character, x: loc.x, y: loc.y, z: loc.z, last_time: world_time, valid: true };
        false
    }
}

thread_local! {
    static STASIS_CACHE: std::cell::RefCell<StasisCache> = const { std::cell::RefCell::new(StasisCache::new()) };
}

// Win64 ABI passes 12-byte `FVector` by hidden pointer in R8 (`at_ptr`).
unsafe extern "system" fn tick_stasis_for_character(world: usize, character: usize, at_ptr: *const FVector) {
    let orig: unsafe extern "system" fn(usize, usize, *const FVector) =
        unsafe { core::mem::transmute(TICK_STASIS_ORIG.load(Ordering::Relaxed)) };
    if world == 0 || at_ptr.is_null() {
        unsafe { orig(world, character, at_ptr) };
        return;
    }
    // Offsets verified from ShooterGame.pdb + disassembly of 0112afa0:
    // UWorld::TimeSeconds = +0xaf0, AActor::RootComponent = +0x250,
    // USceneComponent custom-location flag bit 0 = +0x110, ComponentToWorld.Translation = +0x0f0.
    let world_time = unsafe { *((world + 0xaf0) as *const f64) };
    let loc = if character == 0 {
        unsafe { *at_ptr }
    } else {
        let root = unsafe { *((character + 0x250) as *const usize) };
        if root == 0 || (unsafe { *((root + 0x110) as *const u32) } & 1) != 0 {
            unsafe { orig(world, character, at_ptr) };
            return;
        }
        unsafe { *((root + 0x0f0) as *const FVector) }
    };
    let skip = STASIS_CACHE.with(|c| c.borrow_mut().should_skip(world, character, loc, world_time));
    if !skip {
        unsafe { orig(world, character, at_ptr) };
    }
}

// ---------------------------------------------------------------------------
// Installation
// ---------------------------------------------------------------------------
static INSTALLED: AtomicBool = AtomicBool::new(false);

pub fn install() {
    if !crate::in_shootergame() || crate::has_switch("-noarkcpufix") {
        return;
    }
    if INSTALLED.swap(true, Ordering::AcqRel) {
        return;
    }
    let Some(s) = crate::symbols() else { return };
    let base = crate::exe_base();
    let at = |name: &str| s.rva(name).map(|r| base + r as usize);

    let Some(get_names) = at(SYM_FNAME_GETNAMES) else {
        crate::log("cpufix: FName::GetNames missing from PDB, skipping");
        return;
    };
    let Some(gframe) = at(SYM_GFRAME_COUNTER) else {
        crate::log("cpufix: GFrameCounter missing from PDB, skipping");
        return;
    };
    FNAME_GETNAMES_ADDR.store(get_names, Ordering::Relaxed);
    GFRAME_COUNTER_ADDR.store(gframe, Ordering::Relaxed);

    let specs: [(&str, &str, &[u8], usize, &AtomicUsize); 4] = [
        ("FName ANSI index", SYM_FNAME_ANSI, PROLOGUE_FNAME_ANSI, fname_find_or_add_ansi as *const () as usize, &FNAME_ANSI_ORIG),
        ("FName Wide index", SYM_FNAME_WIDE, PROLOGUE_FNAME_WIDE, fname_find_or_add_wide as *const () as usize, &FNAME_WIDE_ORIG),
        ("UClass::FindFunctionByName cache", SYM_FIND_FUNCTION, PROLOGUE_FIND_FUNCTION, find_function_by_name as *const () as usize, &FIND_FUNC_ORIG),
        ("TickStasisForCharacter movement gate", SYM_TICK_STASIS, PROLOGUE_TICK_STASIS, tick_stasis_for_character as *const () as usize, &TICK_STASIS_ORIG),
    ];

    let mut ok = 0usize;
    for (label, sym, prologue, hook, orig_slot) in specs {
        let Some(addr) = at(sym) else {
            crate::log(&format!("cpufix: {label}: symbol not found"));
            continue;
        };
        match unsafe { install_detour(addr, prologue, hook) } {
            Ok(tramp) => {
                orig_slot.store(tramp, Ordering::Release);
                ok += 1;
                crate::log(&format!("cpufix: {label} installed"));
            }
            Err(e) => {
                crate::log(&format!("cpufix: {label} skipped ({e})"));
            }
        }
    }
    crate::log(&format!("cpufix: {ok}/4 game-thread patches active"));
}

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
    fn func_dispatch_table_invalidates_on_reused_class() {
        let tbl = FuncDispatchTable::new();
        tbl.insert(0x1000, 42, 10, 0xaaaa, 0x9999);
        assert_eq!(tbl.lookup(0x1000, 42, 10, 0xaaaa), Some(0x9999));
        // If GC recycles 0x1000 with a different class NamePrivate or FuncMap count, lookup misses.
        assert_eq!(tbl.lookup(0x1000, 99, 10, 0xaaaa), None);
        assert_eq!(tbl.lookup(0x1000, 42, 11, 0xaaaa), None);
        // Re-inserting updated metadata swings the slot cleanly.
        tbl.insert(0x1000, 99, 10, 0xaaaa, 0x7777);
        assert_eq!(tbl.lookup(0x1000, 99, 10, 0xaaaa), Some(0x7777));
    }

    #[test]
    fn x64_detour_trampoline_executes_and_chains_to_original() {
        // Synthesize a tiny executable function with a 15-byte RIP-independent prologue:
        //   mov rax, rcx        (48 89 c8)         [3B]
        //   add rax, rdx        (48 01 d0)         [3B]
        //   nop; nop; nop; nop; nop; nop; nop; nop; nop (9x 90) [9B] -> total 15B
        //   add rax, 10         (48 83 c0 0a)      [4B]
        //   ret                 (c3)               [1B]
        static ORIG: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "system" fn hook(a: u64, b: u64) -> u64 {
            let f: unsafe extern "system" fn(u64, u64) -> u64 =
                unsafe { core::mem::transmute(ORIG.load(Ordering::Acquire)) };
            unsafe { f(a, b) + 100 }
        }
        let code: [u8; 20] = [
            0x48, 0x89, 0xc8, 0x48, 0x01, 0xd0, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90,
            0x48, 0x83, 0xc0, 0x0a, 0xc3,
        ];
        let mem = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) } as *mut u8;
        assert!(!mem.is_null());
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), mem, code.len());
            FlushInstructionCache(GetCurrentProcess(), mem as *const c_void, code.len());
        }
        let f: unsafe extern "system" fn(u64, u64) -> u64 = unsafe { core::mem::transmute(mem) };
        assert_eq!(unsafe { f(3, 4) }, 17); // 3 + 4 + 10

        let tramp = unsafe { install_detour(mem as usize, &code[..15], hook as *const () as usize) }.expect("detour");
        ORIG.store(tramp, Ordering::Release);
        assert_eq!(unsafe { f(3, 4) }, 117); // (3 + 4 + 10) + 100
    }

    #[test]
    fn stasis_cache_skips_stationary_and_fires_on_move_or_timeout() {
        let mut sc = StasisCache::new();
        let p0 = FVector { x: 1000.0, y: 2000.0, z: 0.0 };
        assert!(!sc.should_skip(0x1, 0xA, p0, 10.0)); // first call runs
        assert!(sc.should_skip(0x1, 0xA, FVector { x: 1050.0, y: 2000.0, z: 0.0 }, 10.05)); // <250cm & <0.25s -> skip
        assert!(!sc.should_skip(0x1, 0xA, FVector { x: 1400.0, y: 2000.0, z: 0.0 }, 10.06)); // moved >250cm -> runs immediately
        assert!(sc.should_skip(0x1, 0xA, FVector { x: 1400.0, y: 2000.0, z: 0.0 }, 10.20)); // stationary <0.25s -> skip
        assert!(!sc.should_skip(0x1, 0xA, FVector { x: 1400.0, y: 2000.0, z: 0.0 }, 10.35)); // >0.25s elapsed -> refreshes
    }
}
