//! Linux `ShooterGameServer` cold-boot & handover load speedups (`BIT_LOADFIX`):
//! 1. `ANPCZoneManager::BeginPlay` O(1) tagged-actor cache inside `ULevel::RouteActorInitialize`
//!    (eliminates O(N_zones * N_actors) `GetObjectsOfClass` scans — ~58% of post-LoadWorld boot).
//! 2. `FAsyncPackage::FinishObjects` targeted `RF_AsyncLoading` clear (eliminates scanning all
//!    200k+ `GUObjectArray` objects per async package — ~5% of startup).
//! 3. `ULinkerLoad::CreateExport` O(1) `GObjLoaded.Add` patch (eliminates O(N^2) `AddUnique` scan).
//! 4. GOT-patched inline ASCII `toupper` / `tolower` / `towupper` (~4-6% of startup).
//! 5. GOT-patched zero-`readdir` negative-miss (`ENOENT`) cache for read-only `Content/` asset probes
//!    (`__xstat` / `open` / `fopen64` / `opendir`).
//! 6. `UPrimitiveComponent::BeginComponentOverlap` + `EndComponentOverlap` O(1) overlap index
//!    for giant world volumes (`OverlappingInfos.Num >= 64`) — eliminates O(N^2) linear scans
//!    (~29% of `LoadWorld` + ~26% of `post_load` on populated saves).
use crate::{BIT_LOADFIX, active};
use game_toolkit::call::{fn_addr, transmute_addr};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};

// ---------------------------------------------------------------------------
// Verified Linux ShooterGameServer addresses & expected bytes
// ---------------------------------------------------------------------------

pub(crate) const NPC_ZONE_BEGIN_PLAY_ADDR: usize = 0x96e5d0;
pub(crate) const NPC_ZONE_BEGIN_PLAY_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56];

pub(crate) const GET_OBJECTS_OF_CLASS_ADDR: usize = 0x1d54520;
pub(crate) const GET_OBJECTS_OF_CLASS_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57];

const FMEMORY_REALLOC_ADDR: usize = 0x1affe70;
const ACTOR_TAGS_NUM_OFF: usize = 0x298;

const CREATE_EXPORT_ADDUNIQUE_ADDR: usize = 0x1cc2cee;
const CREATE_EXPORT_ADDUNIQUE_ORIG: [u8; 7] = [0x48, 0x63, 0x05, 0x63, 0x8b, 0xc9, 0x03];
// `jmp 0x1cc30c6; nop; nop` (0x1cc30c6 - (0x1cc2cee + 5) = 0x3d3)
const CREATE_EXPORT_ADD_PATCH: [u8; 7] = [0xe9, 0xd3, 0x03, 0x00, 0x00, 0x90, 0x90];

const FINISH_OBJECTS_LOOP_ADDR: usize = 0x1cbe75c;
const FINISH_OBJECTS_AFTER_LOOP: usize = 0x1cbe7f9;
const FINISH_OBJECTS_ORIG_PREFIX: [u8; 20] = [
    0x8b, 0x05, 0xa2, 0xd0, 0xc9, 0x03, // mov eax, [0x595b804]
    0xb9, 0xff, 0xff, 0xff, 0xff, // mov ecx, -1
    0x48, 0x8b, 0x15, 0x82, 0xd0, 0xc9, 0x03, // mov rdx, [0x595b7f0]
    0x66, 0x90, // xchg ax, ax
];
const FINISH_OBJECTS_PATCH_LEN: usize = 20;

// UPrimitiveComponent::BeginComponentOverlap (0x2799160) & EndComponentOverlap (0x27997a0):
// both perform an O(N) linear scan over `other_comp->OverlappingInfos` (+0x4f8 data, +0x500 num,
// stride 0x98, matching `(Component @ +0x90, BodyIndex @ +0x5c)`).
const OVERLAP_DATA_OFF: usize = 0x4f8;
const OVERLAP_NUM_OFF: usize = 0x500;
const OVERLAP_STRIDE: usize = 0x98;
const OVERLAP_KEY_COMP_OFF: usize = 0x90;
const OVERLAP_KEY_BODY_OFF: usize = 0x5c;
const OVERLAP_INDEX_THRESHOLD: i32 = 64;

const BEGIN_OVERLAP_SCAN_ADDR: usize = 0x2799374;
const BEGIN_OVERLAP_FOUND_ADDR: usize = 0x27994a2;
const BEGIN_OVERLAP_APPEND_ADDR: usize = 0x27993d3;
const BEGIN_OVERLAP_PATCH_LEN: usize = 38;
const BEGIN_OVERLAP_ORIG_PREFIX: [u8; 16] = [
    0x48, 0x63, 0x83, 0x00, 0x05, 0x00, 0x00, // movslq 0x500(%rbx), %rax
    0x48, 0x69, 0xc8, 0x98, 0x00, 0x00, 0x00, // imul $0x98, %rax, %rcx
    0x48, 0x85, // test %rcx, %rcx
];

const END_OVERLAP_SCAN_ADDR: usize = 0x2799a0e;
const END_OVERLAP_NOT_FOUND_ADDR: usize = 0x2799bc3;
const END_OVERLAP_REMOVE_ADDR: usize = 0x2799b1f;
const END_OVERLAP_PATCH_LEN: usize = 62;
const END_OVERLAP_ORIG_PREFIX: [u8; 16] = [
    0x48, 0x8b, 0x85, 0x08, 0xff, 0xff, 0xff, // mov -0xf8(%rbp), %rax
    0x44, 0x8b, 0x80, 0x00, 0x05, 0x00, 0x00, // mov 0x500(%rax), %r8d
    0x49, 0x63, // movslq %r8d, %rcx
];

const GUOBJECTARRAY_OBJECTS_PTR: usize = 0x595b7f0;
const GUOBJECTARRAY_NUM_PTR: usize = 0x595b804;
const ASYNC_FLAGS_CLEAR_MASK: u32 = 0x077f_f7ff;
const ASYNC_FLAGS_TEST_MASK: u32 = !ASYNC_FLAGS_CLEAR_MASK;

// PLT/GOT pairs verified against `objdump -d -j .plt` & `objdump -R`.
struct GotSpec {
    name: &'static str,
    plt: usize,
    plt_bytes: [u8; 6],
    got: usize,
}

const GOT_TOUPPER: GotSpec = GotSpec {
    name: "toupper",
    plt: 0x6471d0,
    plt_bytes: [0xff, 0x25, 0x9a, 0xd5, 0x1d, 0x05],
    got: 0x5824770,
};
const GOT_TOLOWER: GotSpec = GotSpec {
    name: "tolower",
    plt: 0x648040,
    plt_bytes: [0xff, 0x25, 0x62, 0xce, 0x1d, 0x05],
    got: 0x5824ea8,
};
const GOT_TOWUPPER: GotSpec = GotSpec {
    name: "towupper",
    plt: 0x648350,
    plt_bytes: [0xff, 0x25, 0xda, 0xcc, 0x1d, 0x05],
    got: 0x5825030,
};
const GOT_TOWLOWER: GotSpec = GotSpec {
    name: "towlower",
    plt: 0x647f90,
    plt_bytes: [0xff, 0x25, 0xba, 0xce, 0x1d, 0x05],
    got: 0x5824e50,
};
const GOT_XSTAT: GotSpec = GotSpec {
    name: "__xstat",
    plt: 0x6478a0,
    plt_bytes: [0xff, 0x25, 0x32, 0xd2, 0x1d, 0x05],
    got: 0x5824ad8,
};
const GOT_OPEN: GotSpec = GotSpec {
    name: "open",
    plt: 0x647c30,
    plt_bytes: [0xff, 0x25, 0x6a, 0xd0, 0x1d, 0x05],
    got: 0x5824ca0,
};
const GOT_FOPEN64: GotSpec = GotSpec {
    name: "fopen64",
    plt: 0x648200,
    plt_bytes: [0xff, 0x25, 0x82, 0xcd, 0x1d, 0x05],
    got: 0x5824f88,
};
const GOT_OPENDIR: GotSpec = GotSpec {
    name: "opendir",
    plt: 0x646260,
    plt_bytes: [0xff, 0x25, 0x52, 0xdd, 0x1d, 0x05],
    got: 0x5823fb8,
};

// ---------------------------------------------------------------------------
// 1. ANPCZoneManager::BeginPlay tagged-actor cache (Phase 2 / RouteActorInit)
// ---------------------------------------------------------------------------

pub(crate) static NPC_ZONE_BEGIN_PLAY_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static GET_OBJECTS_OF_CLASS_ORIG: AtomicUsize = AtomicUsize::new(0);

#[repr(C)]
struct UeTArray {
    data: *mut usize,
    num: i32,
    max: i32,
}

thread_local! {
    static ROUTE_INIT_DEPTH: Cell<u32> = const { Cell::new(0) };
    static IN_NPC_ZONE_BEGIN_PLAY: Cell<bool> = const { Cell::new(false) };
    static TAGGED_ACTOR_CACHE: RefCell<Option<(usize, Vec<usize>)>> = const { RefCell::new(None) };
}

pub(crate) fn enter_route_actor_init() {
    ROUTE_INIT_DEPTH.with(|d| {
        let cur = d.get();
        if cur == 0 {
            TAGGED_ACTOR_CACHE.with(|c| *c.borrow_mut() = None);
        }
        d.set(cur.saturating_add(1));
    });
}

pub(crate) fn exit_route_actor_init() {
    ROUTE_INIT_DEPTH.with(|d| {
        let next = d.get().saturating_sub(1);
        d.set(next);
        if next == 0 {
            TAGGED_ACTOR_CACHE.with(|c| *c.borrow_mut() = None);
        }
    });
}

pub(crate) extern "C" fn npc_zone_begin_play(this: usize) {
    let orig: extern "C" fn(usize) = unsafe { std::mem::transmute(NPC_ZONE_BEGIN_PLAY_ORIG.load(Ordering::Relaxed)) };
    let prev = IN_NPC_ZONE_BEGIN_PLAY.with(|b| b.replace(true));
    orig(this);
    IN_NPC_ZONE_BEGIN_PLAY.with(|b| b.set(prev));
}

pub(crate) extern "C" fn get_objects_of_class(class: usize, out_ptr: usize, recursive: u8, excl_flags: u32) {
    let orig: extern "C" fn(usize, usize, u8, u32) =
        unsafe { std::mem::transmute(GET_OBJECTS_OF_CLASS_ORIG.load(Ordering::Relaxed)) };
    if !active(BIT_LOADFIX)
        || out_ptr < 0x10000
        || recursive == 0
        || excl_flags != 0x4010
        || ROUTE_INIT_DEPTH.with(Cell::get) == 0
        || !IN_NPC_ZONE_BEGIN_PLAY.with(Cell::get)
    {
        orig(class, out_ptr, recursive, excl_flags);
        return;
    }

    let cached_hit = TAGGED_ACTOR_CACHE.with(|cell| {
        let borrow = cell.borrow();
        let Some((cached_cls, ref actors)) = *borrow else {
            return false;
        };
        if cached_cls != class {
            return false;
        }
        unsafe { fill_tarray_from_slice(&mut *(out_ptr as *mut UeTArray), actors) };
        true
    });
    if cached_hit {
        return;
    }

    orig(class, out_ptr, recursive, excl_flags);
    let arr = unsafe { &mut *(out_ptr as *mut UeTArray) };
    if arr.data.is_null() || arr.num <= 0 {
        TAGGED_ACTOR_CACHE.with(|c| *c.borrow_mut() = Some((class, Vec::new())));
        return;
    }
    let slice = unsafe { std::slice::from_raw_parts_mut(arr.data, arr.num as usize) };
    let mut kept = Vec::with_capacity(512);
    for &obj in slice.iter() {
        if obj >= 0x10000 && unsafe { *((obj + ACTOR_TAGS_NUM_OFF) as *const i32) } > 0 {
            kept.push(obj);
        }
    }
    for (i, &obj) in kept.iter().enumerate() {
        slice[i] = obj;
    }
    arr.num = kept.len() as i32;
    TAGGED_ACTOR_CACHE.with(|c| *c.borrow_mut() = Some((class, kept)));
}

unsafe fn fill_tarray_from_slice(arr: &mut UeTArray, src: &[usize]) {
    let n = src.len();
    if n == 0 {
        arr.num = 0;
        return;
    }
    if (arr.max as usize) < n || arr.data.is_null() {
        let realloc_fn: extern "C" fn(*mut c_void, usize, u32) -> *mut c_void =
            unsafe { std::mem::transmute(FMEMORY_REALLOC_ADDR) };
        let new_ptr = realloc_fn(arr.data as *mut c_void, n * std::mem::size_of::<usize>(), 0) as *mut usize;
        if new_ptr.is_null() {
            arr.num = 0;
            return;
        }
        arr.data = new_ptr;
        arr.max = n as i32;
    }
    unsafe { std::ptr::copy_nonoverlapping(src.as_ptr(), arr.data, n) };
    arr.num = n as i32;
}

// ---------------------------------------------------------------------------
// 2. FAsyncPackage::FinishObjects targeted async-flag sweep
// ---------------------------------------------------------------------------

static FINISH_LAST_CLEAN_NUM: AtomicI32 = AtomicI32::new(0);
static FINISH_PATCHED: AtomicBool = AtomicBool::new(false);
static CREATE_EXPORT_PATCHED: AtomicBool = AtomicBool::new(false);

#[inline]
unsafe fn clear_async_flags_if_set(obj: usize) {
    if obj < 0x10000 {
        return;
    }
    let fp = (obj + 8) as *mut u32;
    let flags = unsafe { *fp };
    if (flags & ASYNC_FLAGS_TEST_MASK) != 0 {
        unsafe { *fp = flags & ASYNC_FLAGS_CLEAR_MASK };
    }
}

unsafe fn sweep_guobject_range(start: i32, end: i32) {
    if end <= start {
        return;
    }
    let chunks_ptr = unsafe { *(GUOBJECTARRAY_OBJECTS_PTR as *const *const *const usize) };
    if chunks_ptr.is_null() {
        return;
    }
    let mut i = start.max(0);
    while i < end {
        let chunk_idx = (i as usize) >> 16;
        let elem_idx = (i as usize) & 0xffff;
        let chunk = unsafe { *chunks_ptr.add(chunk_idx) };
        if !chunk.is_null() {
            // Each FUObjectItem is 16 bytes (2 usize); UObject* is at offset 0.
            let obj = unsafe { *chunk.add(elem_idx * 2) };
            unsafe { clear_async_flags_if_set(obj) };
        }
        i += 1;
    }
}

extern "C" fn fast_finish_clear_async_flags(pkg: usize) {
    let cur_num = unsafe { *(GUOBJECTARRAY_NUM_PTR as *const i32) };
    if !active(BIT_LOADFIX) {
        unsafe { sweep_guobject_range(0, cur_num) };
        FINISH_LAST_CLEAN_NUM.store(cur_num, Ordering::Relaxed);
        return;
    }

    // Always clear flags on this package's own linker, package root, exports, and deferred list.
    if pkg >= 0x10000 {
        let def_data = unsafe { *((pkg + 0x08) as *const *const usize) };
        let def_num = unsafe { *((pkg + 0x10) as *const i32) };
        if !def_data.is_null() && def_num > 0 {
            for i in 0..(def_num as usize) {
                let obj = unsafe { *def_data.add(i) };
                unsafe { clear_async_flags_if_set(obj) };
            }
        }
        let linker = unsafe { *((pkg + 0x50) as *const usize) };
        if linker >= 0x10000 {
            unsafe { clear_async_flags_if_set(linker) };
            let root = unsafe { *((linker + 0x68) as *const usize) };
            unsafe { clear_async_flags_if_set(root) };
            let exp_data = unsafe { *((linker + 0x38) as *const usize) };
            let exp_num = unsafe { *((linker + 0x40) as *const i32) };
            if exp_data >= 0x10000 && exp_num > 0 {
                for i in 0..(exp_num as usize) {
                    let obj = unsafe { *((exp_data + i * 0x60 + 0x38) as *const usize) };
                    unsafe { clear_async_flags_if_set(obj) };
                }
            }
        }
    }

    // Sweep every newly allocated UObject since the previous FinishObjects call.
    // All existing objects below `prev` were already cleared by earlier FinishObjects passes,
    // and this package's own Linker / LinkerRoot / ExportMap / DeferredObjects were cleared above.
    let prev = FINISH_LAST_CLEAN_NUM.swap(cur_num, Ordering::AcqRel);
    let start = if prev > 0 && prev <= cur_num { prev } else { 0 };
    unsafe { sweep_guobject_range(start, cur_num) };
}

pub(crate) fn build_finish_objects_patch(target_fn: usize) -> [u8; FINISH_OBJECTS_PATCH_LEN] {
    // mov rdi, r12 (3) | movabs rax, imm64 (10) | call rax (2) | jmp rel32 to 0x1cbe7f9 (5) = 20 bytes
    let mut out = [0u8; FINISH_OBJECTS_PATCH_LEN];
    out[0..3].copy_from_slice(&[0x4c, 0x89, 0xe7]);
    out[3..5].copy_from_slice(&[0x48, 0xb8]);
    out[5..13].copy_from_slice(&(target_fn as u64).to_le_bytes());
    out[13..15].copy_from_slice(&[0xff, 0xd0]);
    let jmp_at = FINISH_OBJECTS_LOOP_ADDR + 15;
    let rel = (FINISH_OBJECTS_AFTER_LOOP as isize - (jmp_at + 5) as isize) as i32;
    out[15] = 0xe9;
    out[16..20].copy_from_slice(&rel.to_le_bytes());
    out
}

unsafe fn patch_code_bytes(addr: usize, expected: &[u8], replacement: &[u8]) -> Result<(), &'static str> {
    if expected.len() != replacement.len() {
        return Err("patch length mismatch");
    }
    let cur = unsafe { std::slice::from_raw_parts(addr as *const u8, expected.len()) };
    if cur == replacement {
        return Ok(());
    }
    if cur != expected {
        return Err("code bytes do not match this build");
    }
    let page = addr & !4095;
    let end = (addr + replacement.len() + 4095) & !4095;
    let len = end - page;
    unsafe {
        if libc::mprotect(page as *mut c_void, len, libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC) != 0 {
            return Err("mprotect RWX failed");
        }
        std::ptr::copy_nonoverlapping(replacement.as_ptr(), addr as *mut u8, replacement.len());
        libc::mprotect(page as *mut c_void, len, libc::PROT_READ | libc::PROT_EXEC);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 3. GOT-patched inline ASCII toupper / tolower / towupper
// ---------------------------------------------------------------------------

static ORIG_TOUPPER: AtomicUsize = AtomicUsize::new(0);
static ORIG_TOLOWER: AtomicUsize = AtomicUsize::new(0);
static ORIG_TOWUPPER: AtomicUsize = AtomicUsize::new(0);
static ORIG_TOWLOWER: AtomicUsize = AtomicUsize::new(0);

#[inline]
pub(crate) fn ascii_toupper(c: i32) -> Option<i32> {
    if (0..128).contains(&c) {
        Some(if (b'a' as i32..=b'z' as i32).contains(&c) { c - 32 } else { c })
    } else {
        None
    }
}

#[inline]
pub(crate) fn ascii_tolower(c: i32) -> Option<i32> {
    if (0..128).contains(&c) {
        Some(if (b'A' as i32..=b'Z' as i32).contains(&c) { c + 32 } else { c })
    } else {
        None
    }
}

extern "C" fn fast_toupper(c: c_int) -> c_int {
    if let Some(v) = ascii_toupper(c) {
        return v;
    }
    let orig: extern "C" fn(c_int) -> c_int = unsafe { std::mem::transmute(ORIG_TOUPPER.load(Ordering::Relaxed)) };
    orig(c)
}

extern "C" fn fast_tolower(c: c_int) -> c_int {
    if let Some(v) = ascii_tolower(c) {
        return v;
    }
    let orig: extern "C" fn(c_int) -> c_int = unsafe { std::mem::transmute(ORIG_TOLOWER.load(Ordering::Relaxed)) };
    orig(c)
}

extern "C" fn fast_towupper(c: u32) -> u32 {
    if c < 128 {
        return if (b'a' as u32..=b'z' as u32).contains(&c) { c - 32 } else { c };
    }
    let orig: extern "C" fn(u32) -> u32 = unsafe { std::mem::transmute(ORIG_TOWUPPER.load(Ordering::Relaxed)) };
    orig(c)
}

extern "C" fn fast_towlower(c: u32) -> u32 {
    if c < 128 {
        return if (b'A' as u32..=b'Z' as u32).contains(&c) { c + 32 } else { c };
    }
    let orig: extern "C" fn(u32) -> u32 = unsafe { transmute_addr(ORIG_TOWLOWER.load(Ordering::Relaxed)) };
    orig(c)
}

// ---------------------------------------------------------------------------
// 3b. Inline ASCII `FCString::Stristr` (0x1b35940, Linux UTF-32 `wchar_t*`)
// ---------------------------------------------------------------------------
pub(crate) static STRISTR_ORIG: AtomicUsize = AtomicUsize::new(0);

#[inline]
fn fold_upper_u32(c: u32) -> u32 {
    if c < 128 {
        if (b'a' as u32..=b'z' as u32).contains(&c) { c - 32 } else { c }
    } else {
        let orig = ORIG_TOWUPPER.load(Ordering::Relaxed);
        if orig != 0 {
            let f: extern "C" fn(u32) -> u32 = unsafe { transmute_addr(orig) };
            f(c)
        } else {
            c
        }
    }
}

/// Pure, unit-testable `FCString::Stristr` matching `0x1b35940` semantics exactly.
pub(crate) unsafe fn stristr_u32(s: *const u32, find: *const u32) -> *const u32 {
    if s.is_null() || find.is_null() {
        return std::ptr::null();
    }
    let first_s = unsafe { *s };
    if first_s == 0 {
        return std::ptr::null();
    }
    let first_f = unsafe { *find };
    if first_f == 0 {
        return s;
    }
    let f0 = fold_upper_u32(first_f);
    let mut hay = s;
    loop {
        let ch = unsafe { *hay };
        if ch == 0 {
            return std::ptr::null();
        }
        if fold_upper_u32(ch) == f0 {
            let mut i = 1usize;
            loop {
                let fc = unsafe { *find.add(i) };
                if fc == 0 {
                    return hay;
                }
                let hc = unsafe { *hay.add(i) };
                if hc == 0 {
                    return std::ptr::null();
                }
                if hc != fc && fold_upper_u32(hc) != fold_upper_u32(fc) {
                    break;
                }
                i += 1;
            }
        }
        hay = unsafe { hay.add(1) };
    }
}

pub(crate) extern "C" fn fast_stristr(s: *const u32, find: *const u32) -> *const u32 {
    if !active(BIT_LOADFIX) {
        let orig = STRISTR_ORIG.load(Ordering::Relaxed);
        if orig != 0 {
            let f: extern "C" fn(*const u32, *const u32) -> *const u32 = unsafe { transmute_addr(orig) };
            return f(s, find);
        }
    }
    unsafe { stristr_u32(s, find) }
}

// ---------------------------------------------------------------------------
// 3c. `UShooterEngine::LoadGameMods` O(pkg) Blueprint lookup (0xe023cb)
// ---------------------------------------------------------------------------
// Stock `LoadGameMods` runs `TObjectIterator<UBlueprint>` (`0xbe1670`) over all
// 1.6M+ UObjects for EVERY mod in the list, just to find the one Blueprint inside
// `FoundModPackage` (`%r15`). On an 8-mod server that wastes ~1.35 s per add.
// Replacing the 22-byte call site with `GetObjectsWithOuter(pkg, out, true, 0x10)`
// (`0x1d53ae0`) filtered by `IsA(UBlueprint::StaticClass())` (`0x1d4b2c0`) finds
// the exact same objects in O(objects inside that one package).
const LOAD_MODS_BP_SCAN_ADDR: usize = 0xe023cb;
const LOAD_MODS_BP_SCAN_ORIG: [u8; 22] = [
    0xbe, 0x10, 0x00, 0x00, 0x00, // mov $0x10, %esi
    0xba, 0x01, 0x00, 0x00, 0x00, // mov $0x1, %edx
    0x48, 0x8d, 0xbd, 0x00, 0xfe, 0xff, 0xff, // lea -0x200(%rbp), %rdi
    0xe8, 0x8f, 0xf2, 0xdd, 0xff, // call 0xbe1670
];
const GET_OBJECTS_WITH_OUTER_ADDR: usize = 0x1d53ae0;
const UOBJECT_ISA_ADDR: usize = 0x1d4b2c0;
const GET_BLUEPRINT_CLASS_ADDR: usize = 0x2d6fd30;
const BLUEPRINT_CLASS_ID: u32 = 0x3f6302c;
static LOAD_MODS_BP_SCAN_PATCHED: AtomicBool = AtomicBool::new(false);

#[repr(C)]
pub(crate) struct ModBpIter {
    data: *mut usize,
    num: i32,
    max: i32,
    index: i32,
}

pub(crate) fn build_mod_blueprints_patch(target: usize) -> [u8; 22] {
    let mut b = [0u8; 22];
    b[0..7].copy_from_slice(&[0x48, 0x8d, 0xbd, 0x00, 0xfe, 0xff, 0xff]); // lea -0x200(%rbp), %rdi
    b[7..10].copy_from_slice(&[0x4c, 0x89, 0xfe]); // mov %r15, %rsi
    b[10..12].copy_from_slice(&[0x48, 0xb8]); // movabs $target, %rax
    b[12..20].copy_from_slice(&target.to_le_bytes());
    b[20..22].copy_from_slice(&[0xff, 0xd0]); // call *%rax
    b
}

pub(crate) extern "C" fn fast_mod_blueprints(out_iter: *mut ModBpIter, pkg: usize) {
    if out_iter.is_null() {
        return;
    }
    unsafe {
        (*out_iter).data = std::ptr::null_mut();
        (*out_iter).num = 0;
        (*out_iter).max = 0;
        (*out_iter).index = -1;
    }
    if pkg == 0 {
        return;
    }
    let get_with_outer: extern "C" fn(usize, *mut ModBpIter, u8, u32) = unsafe { transmute_addr(GET_OBJECTS_WITH_OUTER_ADDR) };
    let get_bp_class: extern "C" fn(u32) -> usize = unsafe { transmute_addr(GET_BLUEPRINT_CLASS_ADDR) };
    let is_a: extern "C" fn(usize, usize) -> u8 = unsafe { transmute_addr(UOBJECT_ISA_ADDR) };
    get_with_outer(pkg, out_iter, 1, 0x10);
    let bp_class = get_bp_class(BLUEPRINT_CLASS_ID);
    unsafe {
        let data = (*out_iter).data;
        let num = (*out_iter).num;
        if !data.is_null() && num > 0 && bp_class != 0 {
            let mut write = 0i32;
            for read in 0..num {
                let obj = *data.add(read as usize);
                if obj != 0 && is_a(obj, bp_class) != 0 {
                    *data.add(write as usize) = obj;
                    write += 1;
                }
            }
            (*out_iter).num = write;
            (*out_iter).index = if write > 0 { 0 } else { -1 };
        }
    }
}

// ---------------------------------------------------------------------------
// 4. Zero-readdir negative-miss (ENOENT) cache for read-only Content/ probes
// ---------------------------------------------------------------------------
// On Linux ext4, the kernel dcache already beats userspace `readdir`/`getdents64` on large
// asset directories, and speculative `POSIX_FADV_WILLNEED` on client meshes/textures evicts
// the server's working set. Caching only proven `ENOENT` paths under read-only asset trees
// cuts repeat missing-file probes to ~30 ns with zero `getdents64` or page-cache overhead.

static ORIG_XSTAT: AtomicUsize = AtomicUsize::new(0);
static ORIG_OPEN: AtomicUsize = AtomicUsize::new(0);
static ORIG_FOPEN64: AtomicUsize = AtomicUsize::new(0);
static ORIG_OPENDIR: AtomicUsize = AtomicUsize::new(0);

static BASE_DIR: OnceLock<String> = OnceLock::new();
static BOOT_COMPLETE: AtomicBool = AtomicBool::new(false);
static FAST_MISS_STAT: AtomicU64 = AtomicU64::new(0);
static FAST_MISS_OPEN: AtomicU64 = AtomicU64::new(0);
static FAST_MISS_OPENDIR: AtomicU64 = AtomicU64::new(0);

const NEGATIVE_CACHE_CAP: usize = 65_536;

static MISSING_PATHS: OnceLock<RwLock<HashSet<String>>> = OnceLock::new();

fn missing_paths() -> &'static RwLock<HashSet<String>> {
    MISSING_PATHS.get_or_init(|| RwLock::new(HashSet::with_capacity(4096)))
}

pub(crate) fn invalidate_file_index() {
    if let Some(lock) = MISSING_PATHS.get()
        && let Ok(mut g) = lock.write()
    {
        g.clear();
    }
}

/// Normalizes a Linux path (relative to `base_dir` if not `/`-rooted), collapsing `.` and `..`
/// while preserving exact case for Linux filesystem accuracy.
pub(crate) fn normalize_unix_path(raw: &str, base_dir: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    let mut parts: Vec<&str> = Vec::with_capacity(14);
    let source = if trimmed.starts_with('/') {
        trimmed
    } else {
        if !base_dir.starts_with('/') {
            return None;
        }
        for seg in base_dir.split('/') {
            if !seg.is_empty() && seg != "." {
                parts.push(seg);
            }
        }
        trimmed
    };
    for seg in source.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            parts.pop();
        } else {
            parts.push(seg);
        }
    }
    if parts.is_empty() {
        return Some("/".into());
    }
    let mut out = String::with_capacity(parts.iter().map(|s| s.len() + 1).sum());
    for p in parts {
        out.push('/');
        out.push_str(p);
    }
    Some(out)
}

/// Only caches misses inside read-only game asset trees; never touches `/Saved/`, `/Config/`,
/// `/Binaries/`, `/maps/`, `/gate/`, or `/tmp/`.
pub(crate) fn is_indexable_asset_path(norm: &str) -> bool {
    let low = norm.to_ascii_lowercase();
    if low.contains("/saved/") || low.contains("/config/") || low.contains("/binaries/") {
        return false;
    }
    low.contains("/shootergame/content/")
        || low.ends_with("/shootergame/content")
        || low.contains("/shootergame/seekfreecontent/")
        || low.ends_with("/shootergame/seekfreecontent")
        || low.contains("/engine/content/")
        || low.ends_with("/engine/content")
        || low.contains("/engine/seekfreecontent/")
        || low.ends_with("/engine/seekfreecontent")
        || low.contains("/shootergame/plugins/")
        || low.ends_with("/shootergame/plugins")
        || low.contains("/engine/plugins/")
        || low.ends_with("/engine/plugins")
}

pub(crate) fn on_boot_complete() {
    if BOOT_COMPLETE.swap(true, Ordering::AcqRel) {
        return;
    }
    let s = FAST_MISS_STAT.load(Ordering::Relaxed);
    let o = FAST_MISS_OPEN.load(Ordering::Relaxed);
    let d = FAST_MISS_OPENDIR.load(Ordering::Relaxed);
    if s + o + d > 0 {
        eprintln!("arkfix: loadfix boot stats: fast_miss(stat={s}, open={o}, opendir={d})");
    }
}

fn resolve_indexable_cpath(raw: *const c_char) -> Option<String> {
    if !active(BIT_LOADFIX) || raw.is_null() {
        return None;
    }
    let base = BASE_DIR.get()?;
    let s = unsafe { CStr::from_ptr(raw) }.to_str().ok()?;
    let norm = normalize_unix_path(s, base)?;
    is_indexable_asset_path(&norm).then_some(norm)
}

pub(crate) fn is_cached_missing(norm: &str) -> bool {
    missing_paths().read().ok().is_some_and(|set| set.contains(norm))
}

pub(crate) fn record_missing(norm: String) {
    if let Ok(mut set) = missing_paths().write()
        && set.len() < NEGATIVE_CACHE_CAP
    {
        set.insert(norm);
    }
}

fn maybe_invalidate_cpath(raw: *const c_char) {
    if resolve_indexable_cpath(raw).is_some() {
        invalidate_file_index();
    }
}

extern "C" fn fast_xstat(ver: c_int, path: *const c_char, stat_buf: *mut libc::stat) -> c_int {
    let norm = resolve_indexable_cpath(path);
    if let Some(ref p) = norm
        && is_cached_missing(p)
    {
        FAST_MISS_STAT.fetch_add(1, Ordering::Relaxed);
        unsafe { *libc::__errno_location() = libc::ENOENT };
        return -1;
    }
    let orig: extern "C" fn(c_int, *const c_char, *mut libc::stat) -> c_int =
        unsafe { std::mem::transmute(ORIG_XSTAT.load(Ordering::Relaxed)) };
    let rc = orig(ver, path, stat_buf);
    if rc != 0
        && let Some(p) = norm
        && unsafe { *libc::__errno_location() } == libc::ENOENT
    {
        record_missing(p);
    }
    rc
}

extern "C" fn fast_open(path: *const c_char, flags: c_int, mode: libc::mode_t) -> c_int {
    let is_write = (flags & (libc::O_WRONLY | libc::O_RDWR | libc::O_CREAT | libc::O_TRUNC)) != 0;
    let norm = if is_write {
        maybe_invalidate_cpath(path);
        None
    } else {
        resolve_indexable_cpath(path)
    };
    if let Some(ref p) = norm
        && is_cached_missing(p)
    {
        FAST_MISS_OPEN.fetch_add(1, Ordering::Relaxed);
        unsafe { *libc::__errno_location() = libc::ENOENT };
        return -1;
    }
    let orig: extern "C" fn(*const c_char, c_int, libc::mode_t) -> c_int =
        unsafe { std::mem::transmute(ORIG_OPEN.load(Ordering::Relaxed)) };
    let fd = orig(path, flags, mode);
    if fd < 0
        && let Some(p) = norm
        && unsafe { *libc::__errno_location() } == libc::ENOENT
    {
        record_missing(p);
    }
    fd
}

extern "C" fn fast_fopen64(path: *const c_char, mode: *const c_char) -> *mut libc::FILE {
    let readonly = !mode.is_null()
        && unsafe { CStr::from_ptr(mode) }
            .to_str()
            .is_ok_and(|m| m.starts_with('r') && !m.contains('+'));
    let norm = if !readonly {
        maybe_invalidate_cpath(path);
        None
    } else {
        resolve_indexable_cpath(path)
    };
    if let Some(ref p) = norm
        && is_cached_missing(p)
    {
        FAST_MISS_OPEN.fetch_add(1, Ordering::Relaxed);
        unsafe { *libc::__errno_location() = libc::ENOENT };
        return std::ptr::null_mut();
    }
    let orig: extern "C" fn(*const c_char, *const c_char) -> *mut libc::FILE =
        unsafe { std::mem::transmute(ORIG_FOPEN64.load(Ordering::Relaxed)) };
    let fp = orig(path, mode);
    if fp.is_null()
        && let Some(p) = norm
        && unsafe { *libc::__errno_location() } == libc::ENOENT
    {
        record_missing(p);
    }
    fp
}

extern "C" fn fast_opendir(path: *const c_char) -> *mut libc::DIR {
    let norm = resolve_indexable_cpath(path);
    if let Some(ref p) = norm
        && is_cached_missing(p)
    {
        FAST_MISS_OPENDIR.fetch_add(1, Ordering::Relaxed);
        unsafe { *libc::__errno_location() = libc::ENOENT };
        return std::ptr::null_mut();
    }
    let orig: extern "C" fn(*const c_char) -> *mut libc::DIR =
        unsafe { std::mem::transmute(ORIG_OPENDIR.load(Ordering::Relaxed)) };
    let dp = orig(path);
    if dp.is_null()
        && let Some(p) = norm
        && unsafe { *libc::__errno_location() } == libc::ENOENT
    {
        record_missing(p);
    }
    dp
}

// ---------------------------------------------------------------------------
// 6. UPrimitiveComponent::BeginComponentOverlap & EndComponentOverlap O(1) index
// ---------------------------------------------------------------------------

type OverlapKey = (usize, i32);

struct BigOverlapIndex {
    synced_num: i32,
    first_key: OverlapKey,
    mid_key: OverlapKey,
    last_key: OverlapKey,
    map: HashMap<OverlapKey, i32>,
}

impl BigOverlapIndex {
    #[inline]
    unsafe fn read_key(data: *const u8, idx: i32) -> OverlapKey {
        let elem = unsafe { data.add(idx as usize * OVERLAP_STRIDE) };
        let comp = unsafe { *(elem.add(OVERLAP_KEY_COMP_OFF) as *const usize) };
        let body = unsafe { *(elem.add(OVERLAP_KEY_BODY_OFF) as *const i32) };
        (comp, body)
    }

    unsafe fn rebuild(&mut self, data: *const u8, num: i32) {
        self.map.clear();
        let n = num.max(0);
        if self.map.capacity() < n as usize {
            self.map.reserve(n as usize - self.map.len());
        }
        for i in 0..n {
            let k = unsafe { Self::read_key(data, i) };
            self.map.entry(k).or_insert(i);
        }
        self.synced_num = n;
        if n > 0 {
            self.first_key = unsafe { Self::read_key(data, 0) };
            self.mid_key = unsafe { Self::read_key(data, n / 2) };
            self.last_key = unsafe { Self::read_key(data, n - 1) };
        } else {
            self.first_key = (0, 0);
            self.mid_key = (0, 0);
            self.last_key = (0, 0);
        }
    }

    unsafe fn sync(&mut self, data: *const u8, num: i32) {
        if num <= 0 {
            self.map.clear();
            self.synced_num = 0;
            self.first_key = (0, 0);
            self.mid_key = (0, 0);
            self.last_key = (0, 0);
            return;
        }
        let stale = num < self.synced_num
            || (self.synced_num > 0
                && (unsafe { Self::read_key(data, 0) } != self.first_key
                    || unsafe { Self::read_key(data, self.synced_num / 2) } != self.mid_key
                    || unsafe { Self::read_key(data, self.synced_num - 1) } != self.last_key));
        if stale {
            unsafe { self.rebuild(data, num) };
            return;
        }
        if num > self.synced_num {
            for i in self.synced_num..num {
                let k = unsafe { Self::read_key(data, i) };
                self.map.entry(k).or_insert(i);
            }
            self.synced_num = num;
            self.first_key = unsafe { Self::read_key(data, 0) };
            self.mid_key = unsafe { Self::read_key(data, num / 2) };
            self.last_key = unsafe { Self::read_key(data, num - 1) };
        }
    }

    unsafe fn contains(&mut self, data: *const u8, num: i32, needle: OverlapKey) -> bool {
        unsafe { self.sync(data, num) };
        if let Some(&idx) = self.map.get(&needle) {
            if idx >= 0 && idx < num && unsafe { Self::read_key(data, idx) } == needle {
                return true;
            }
            // Self-heal if an unexpected in-place mutation occurred.
            unsafe { self.rebuild(data, num) };
            return self.map.contains_key(&needle);
        }
        false
    }

    /// Finds `needle`'s index and pre-updates the shadow index for UE4's `RemoveAtSwap(idx, 1)`
    /// that executes immediately after this helper returns `idx >= 0`.
    unsafe fn find_for_remove_swap(&mut self, data: *const u8, num: i32, needle: OverlapKey) -> i32 {
        unsafe { self.sync(data, num) };
        let idx = match self.map.get(&needle).copied() {
            Some(i) if i >= 0 && i < num && unsafe { Self::read_key(data, i) } == needle => i,
            Some(_) => {
                unsafe { self.rebuild(data, num) };
                match self.map.get(&needle).copied() {
                    Some(i) if i >= 0 && i < num => i,
                    _ => return -1,
                }
            }
            None => return -1,
        };

        self.map.remove(&needle);
        let new_num = num - 1;
        let tail_key = if idx < new_num {
            let tk = unsafe { Self::read_key(data, new_num) };
            self.map.insert(tk, idx);
            tk
        } else {
            (0, 0)
        };
        self.synced_num = new_num;
        if new_num == 0 {
            self.first_key = (0, 0);
            self.mid_key = (0, 0);
            self.last_key = (0, 0);
        } else {
            let key_after = |pos: i32| -> OverlapKey {
                if pos == idx && idx < new_num { tail_key } else { unsafe { Self::read_key(data, pos) } }
            };
            self.first_key = key_after(0);
            self.mid_key = key_after(new_num / 2);
            self.last_key = key_after(new_num - 1);
        }
        idx
    }
}

static OVERLAP_INDEXES: OnceLock<Mutex<HashMap<usize, BigOverlapIndex>>> = OnceLock::new();
static BEGIN_OVERLAP_SAVED: Mutex<Option<[u8; BEGIN_OVERLAP_PATCH_LEN]>> = Mutex::new(None);
static END_OVERLAP_SAVED: Mutex<Option<[u8; END_OVERLAP_PATCH_LEN]>> = Mutex::new(None);

fn overlap_indexes() -> &'static Mutex<HashMap<usize, BigOverlapIndex>> {
    OVERLAP_INDEXES.get_or_init(|| Mutex::new(HashMap::with_capacity(64)))
}

#[inline]
unsafe fn linear_find_overlap(data: *const u8, num: i32, needle: OverlapKey) -> i32 {
    for i in 0..num {
        if unsafe { BigOverlapIndex::read_key(data, i) } == needle {
            return i;
        }
    }
    -1
}

extern "C" fn fast_overlap_contains(other_comp: usize, needle_comp: usize, needle_body: i32) -> i32 {
    if other_comp < 0x10000 {
        return 0;
    }
    let num = unsafe { *((other_comp + OVERLAP_NUM_OFF) as *const i32) };
    if num <= 0 {
        return 0;
    }
    let data = unsafe { *((other_comp + OVERLAP_DATA_OFF) as *const *const u8) };
    if data.is_null() {
        return 0;
    }
    let needle = (needle_comp, needle_body);
    if num < OVERLAP_INDEX_THRESHOLD || !active(BIT_LOADFIX) {
        return i32::from(unsafe { linear_find_overlap(data, num, needle) } >= 0);
    }
    let mut guard = overlap_indexes().lock().unwrap_or_else(|e| e.into_inner());
    let entry = guard.entry(other_comp).or_insert_with(|| BigOverlapIndex {
        synced_num: 0,
        first_key: (0, 0),
        mid_key: (0, 0),
        last_key: (0, 0),
        map: HashMap::new(),
    });
    i32::from(unsafe { entry.contains(data, num, needle) })
}

extern "C" fn fast_overlap_find_remove(other_comp: usize, needle_comp: usize, needle_body: i32) -> i32 {
    if other_comp < 0x10000 {
        return -1;
    }
    let num = unsafe { *((other_comp + OVERLAP_NUM_OFF) as *const i32) };
    if num <= 0 {
        return -1;
    }
    let data = unsafe { *((other_comp + OVERLAP_DATA_OFF) as *const *const u8) };
    if data.is_null() {
        return -1;
    }
    let needle = (needle_comp, needle_body);
    if num < OVERLAP_INDEX_THRESHOLD || !active(BIT_LOADFIX) {
        if let Ok(mut guard) = overlap_indexes().lock() {
            guard.remove(&other_comp);
        }
        return unsafe { linear_find_overlap(data, num, needle) };
    }
    let mut guard = overlap_indexes().lock().unwrap_or_else(|e| e.into_inner());
    let entry = guard.entry(other_comp).or_insert_with(|| BigOverlapIndex {
        synced_num: 0,
        first_key: (0, 0),
        mid_key: (0, 0),
        last_key: (0, 0),
        map: HashMap::new(),
    });
    unsafe { entry.find_for_remove_swap(data, num, needle) }
}

fn build_begin_overlap_patch(helper_addr: usize) -> [u8; BEGIN_OVERLAP_PATCH_LEN] {
    let mut p = [0u8; BEGIN_OVERLAP_PATCH_LEN];
    // mov %rbx, %rdi
    p[0..3].copy_from_slice(&[0x48, 0x89, 0xdf]);
    // mov -0xd0(%rbp), %rsi
    p[3..10].copy_from_slice(&[0x48, 0x8b, 0xb5, 0x30, 0xff, 0xff, 0xff]);
    // mov -0x104(%rbp), %edx
    p[10..16].copy_from_slice(&[0x8b, 0x95, 0xfc, 0xfe, 0xff, 0xff]);
    // movabs $helper_addr, %rax; call *%rax; test %eax, %eax
    p[16..18].copy_from_slice(&[0x48, 0xb8]);
    p[18..26].copy_from_slice(&(helper_addr as u64).to_le_bytes());
    p[26..30].copy_from_slice(&[0xff, 0xd0, 0x85, 0xc0]);
    // jnz BEGIN_OVERLAP_FOUND_ADDR
    p[30..32].copy_from_slice(&[0x0f, 0x85]);
    let found_rel = (BEGIN_OVERLAP_FOUND_ADDR as isize - (BEGIN_OVERLAP_SCAN_ADDR + 36) as isize) as i32;
    p[32..36].copy_from_slice(&found_rel.to_le_bytes());
    // jmp BEGIN_OVERLAP_APPEND_ADDR
    let append_rel = (BEGIN_OVERLAP_APPEND_ADDR as isize - (BEGIN_OVERLAP_SCAN_ADDR + 38) as isize) as i8;
    p[36] = 0xeb;
    p[37] = append_rel as u8;
    p
}

fn build_end_overlap_patch(helper_addr: usize) -> [u8; END_OVERLAP_PATCH_LEN] {
    let mut p = [0u8; END_OVERLAP_PATCH_LEN];
    // mov -0xf8(%rbp), %rdi
    p[0..7].copy_from_slice(&[0x48, 0x8b, 0xbd, 0x08, 0xff, 0xff, 0xff]);
    // mov -0x48(%rbp), %rsi
    p[7..11].copy_from_slice(&[0x48, 0x8b, 0x75, 0xb8]);
    // mov -0x7c(%rbp), %edx
    p[11..14].copy_from_slice(&[0x8b, 0x55, 0x84]);
    // movabs $helper_addr, %rax; call *%rax; test %eax, %eax
    p[14..16].copy_from_slice(&[0x48, 0xb8]);
    p[16..24].copy_from_slice(&(helper_addr as u64).to_le_bytes());
    p[24..28].copy_from_slice(&[0xff, 0xd0, 0x85, 0xc0]);
    // js END_OVERLAP_NOT_FOUND_ADDR
    p[28..30].copy_from_slice(&[0x0f, 0x88]);
    let not_found_rel = (END_OVERLAP_NOT_FOUND_ADDR as isize - (END_OVERLAP_SCAN_ADDR + 34) as isize) as i32;
    p[30..34].copy_from_slice(&not_found_rel.to_le_bytes());
    // mov %eax, %esi
    p[34..36].copy_from_slice(&[0x89, 0xc6]);
    // mov -0xf8(%rbp), %rax
    p[36..43].copy_from_slice(&[0x48, 0x8b, 0x85, 0x08, 0xff, 0xff, 0xff]);
    // mov 0x4f8(%rax), %rcx
    p[43..50].copy_from_slice(&[0x48, 0x8b, 0x88, 0xf8, 0x04, 0x00, 0x00]);
    // mov 0x500(%rax), %r8d
    p[50..57].copy_from_slice(&[0x44, 0x8b, 0x80, 0x00, 0x05, 0x00, 0x00]);
    // jmp END_OVERLAP_REMOVE_ADDR
    p[57] = 0xe9;
    let remove_rel = (END_OVERLAP_REMOVE_ADDR as isize - (END_OVERLAP_SCAN_ADDR + 62) as isize) as i32;
    p[58..62].copy_from_slice(&remove_rel.to_le_bytes());
    p
}

unsafe fn patch_with_prefix_and_save<const N: usize>(
    addr: usize,
    expected_prefix: &[u8],
    replacement: &[u8; N],
    saved_slot: &Mutex<Option<[u8; N]>>,
) -> Result<(), &'static str> {
    let cur = unsafe { std::slice::from_raw_parts(addr as *const u8, N) };
    if cur == replacement {
        return Ok(());
    }
    if !cur.starts_with(expected_prefix) {
        return Err("code bytes do not match this build");
    }
    let mut orig = [0u8; N];
    orig.copy_from_slice(cur);
    let page = addr & !4095;
    let end = (addr + N + 4095) & !4095;
    let len = end - page;
    unsafe {
        if libc::mprotect(page as *mut c_void, len, libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC) != 0 {
            return Err("mprotect RWX failed");
        }
        std::ptr::copy_nonoverlapping(replacement.as_ptr(), addr as *mut u8, N);
        libc::mprotect(page as *mut c_void, len, libc::PROT_READ | libc::PROT_EXEC);
    }
    *saved_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(orig);
    Ok(())
}

unsafe fn restore_saved_patch<const N: usize>(addr: usize, saved_slot: &Mutex<Option<[u8; N]>>) {
    let Some(orig) = saved_slot.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return;
    };
    let page = addr & !4095;
    let end = (addr + N + 4095) & !4095;
    let len = end - page;
    unsafe {
        if libc::mprotect(page as *mut c_void, len, libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC) == 0 {
            std::ptr::copy_nonoverlapping(orig.as_ptr(), addr as *mut u8, N);
            libc::mprotect(page as *mut c_void, len, libc::PROT_READ | libc::PROT_EXEC);
        }
    }
}

// ---------------------------------------------------------------------------
// GOT patch / restore helpers (hot-swap safe)
// ---------------------------------------------------------------------------

unsafe fn install_got_hook(spec: &GotSpec, replacement: usize, orig_slot: &AtomicUsize, dlsym_name: &CStr) -> Result<(), String> {
    let plt = unsafe { std::slice::from_raw_parts(spec.plt as *const u8, 6) };
    if plt != spec.plt_bytes {
        return Err(format!("{}@plt bytes mismatch", spec.name));
    }
    let real = unsafe { libc::dlsym(libc::RTLD_NEXT, dlsym_name.as_ptr()) } as usize;
    if real == 0 {
        return Err(format!("dlsym(RTLD_NEXT, {}) returned null", spec.name));
    }
    orig_slot.store(real, Ordering::Release);
    unsafe { (*(spec.got as *const AtomicUsize)).store(replacement, Ordering::Release) };
    Ok(())
}

unsafe fn restore_got_hook(spec: &GotSpec, orig_slot: &AtomicUsize) {
    let orig = orig_slot.swap(0, Ordering::AcqRel);
    if orig != 0 {
        unsafe { (*(spec.got as *const AtomicUsize)).store(orig, Ordering::Release) };
    }
}

// ---------------------------------------------------------------------------
// Public install / deactivate lifecycle (called from activate_with_host / arkfix_deactivate_v1)
// ---------------------------------------------------------------------------

pub(crate) fn install() -> u32 {
    let mut installed = 0u32;

    if let Ok(cwd) = std::env::current_dir() {
        let _ = BASE_DIR.set(cwd.to_string_lossy().into_owned());
    } else if let Ok(exe) = std::fs::read_link("/proc/self/exe")
        && let Some(dir) = exe.parent()
    {
        let _ = BASE_DIR.set(dir.to_string_lossy().into_owned());
    }
    let _ = missing_paths();

    match unsafe { patch_code_bytes(CREATE_EXPORT_ADDUNIQUE_ADDR, &CREATE_EXPORT_ADDUNIQUE_ORIG, &CREATE_EXPORT_ADD_PATCH) } {
        Ok(()) => {
            CREATE_EXPORT_PATCHED.store(true, Ordering::Release);
            installed += 1;
            eprintln!("arkfix: ULinkerLoad::CreateExport appends to GObjLoaded in O(1)");
        }
        Err(e) => eprintln!("arkfix: skipped CreateExport GObjLoaded patch: {e}"),
    }

    let finish_patch = build_finish_objects_patch(fast_finish_clear_async_flags as *const () as usize);
    match unsafe { patch_code_bytes(FINISH_OBJECTS_LOOP_ADDR, &FINISH_OBJECTS_ORIG_PREFIX, &finish_patch) } {
        Ok(()) => {
            FINISH_PATCHED.store(true, Ordering::Release);
            installed += 1;
            eprintln!("arkfix: FAsyncPackage::FinishObjects clears async flags incrementally instead of rescanning GUObjectArray");
        }
        Err(e) => eprintln!("arkfix: skipped FinishObjects patch: {e}"),
    }

    let bp_patch = build_mod_blueprints_patch(fn_addr(fast_mod_blueprints as extern "C" fn(*mut ModBpIter, usize)));
    match unsafe { patch_code_bytes(LOAD_MODS_BP_SCAN_ADDR, &LOAD_MODS_BP_SCAN_ORIG, &bp_patch) } {
        Ok(()) => {
            LOAD_MODS_BP_SCAN_PATCHED.store(true, Ordering::Release);
            installed += 1;
            eprintln!("arkfix: UShooterEngine::LoadGameMods resolves package Blueprints via GetObjectsWithOuter");
        }
        Err(e) => eprintln!("arkfix: skipped LoadGameMods Blueprint scan patch: {e}"),
    }

    let begin_ov_patch = build_begin_overlap_patch(fast_overlap_contains as *const () as usize);
    let end_ov_patch = build_end_overlap_patch(fast_overlap_find_remove as *const () as usize);
    let begin_ok = unsafe {
        patch_with_prefix_and_save(BEGIN_OVERLAP_SCAN_ADDR, &BEGIN_OVERLAP_ORIG_PREFIX, &begin_ov_patch, &BEGIN_OVERLAP_SAVED)
    };
    let end_ok = unsafe {
        patch_with_prefix_and_save(END_OVERLAP_SCAN_ADDR, &END_OVERLAP_ORIG_PREFIX, &end_ov_patch, &END_OVERLAP_SAVED)
    };
    match (begin_ok, end_ok) {
        (Ok(()), Ok(())) => {
            installed += 2;
            eprintln!("arkfix: UPrimitiveComponent Begin/EndComponentOverlap use O(1) index for giant overlap volumes");
        }
        (b, e) => {
            unsafe {
                restore_saved_patch(BEGIN_OVERLAP_SCAN_ADDR, &BEGIN_OVERLAP_SAVED);
                restore_saved_patch(END_OVERLAP_SCAN_ADDR, &END_OVERLAP_SAVED);
            }
            eprintln!("arkfix: skipped ComponentOverlap O(1) index (begin={b:?}, end={e:?})");
        }
    }

    let got_hooks: &[(&GotSpec, usize, &AtomicUsize, &CStr)] = &[
        (&GOT_TOUPPER, fast_toupper as *const () as usize, &ORIG_TOUPPER, c"toupper"),
        (&GOT_TOLOWER, fast_tolower as *const () as usize, &ORIG_TOLOWER, c"tolower"),
        (&GOT_TOWUPPER, fast_towupper as *const () as usize, &ORIG_TOWUPPER, c"towupper"),
        (&GOT_TOWLOWER, fn_addr(fast_towlower as extern "C" fn(u32) -> u32), &ORIG_TOWLOWER, c"towlower"),
        (&GOT_XSTAT, fast_xstat as *const () as usize, &ORIG_XSTAT, c"__xstat"),
        (&GOT_OPEN, fast_open as *const () as usize, &ORIG_OPEN, c"open"),
        (&GOT_FOPEN64, fast_fopen64 as *const () as usize, &ORIG_FOPEN64, c"fopen64"),
        (&GOT_OPENDIR, fast_opendir as *const () as usize, &ORIG_OPENDIR, c"opendir"),
    ];
    let mut got_ok = 0u32;
    for &(spec, repl, orig, sym) in got_hooks {
        match unsafe { install_got_hook(spec, repl, orig, sym) } {
            Ok(()) => {
                installed += 1;
                got_ok += 1;
            }
            Err(e) => eprintln!("arkfix: skipped GOT hook {}: {e}", spec.name),
        }
    }
    if got_ok > 0 {
        eprintln!("arkfix: loadfix active ({got_ok}/{} GOT hooks: inline ASCII case + read-only ENOENT cache)", got_hooks.len());
    }
    installed
}

pub(crate) fn deactivate() {
    BOOT_COMPLETE.store(true, Ordering::Release);

    if CREATE_EXPORT_PATCHED.swap(false, Ordering::AcqRel) {
        let _ = unsafe { patch_code_bytes(CREATE_EXPORT_ADDUNIQUE_ADDR, &CREATE_EXPORT_ADD_PATCH, &CREATE_EXPORT_ADDUNIQUE_ORIG) };
    }
    if FINISH_PATCHED.swap(false, Ordering::AcqRel) {
        let cur_patch = build_finish_objects_patch(fast_finish_clear_async_flags as *const () as usize);
        let _ = unsafe { patch_code_bytes(FINISH_OBJECTS_LOOP_ADDR, &cur_patch, &FINISH_OBJECTS_ORIG_PREFIX) };
    }
    if LOAD_MODS_BP_SCAN_PATCHED.swap(false, Ordering::AcqRel) {
        let cur_patch = build_mod_blueprints_patch(fn_addr(fast_mod_blueprints as extern "C" fn(*mut ModBpIter, usize)));
        let _ = unsafe { patch_code_bytes(LOAD_MODS_BP_SCAN_ADDR, &cur_patch, &LOAD_MODS_BP_SCAN_ORIG) };
    }
    unsafe {
        restore_saved_patch(BEGIN_OVERLAP_SCAN_ADDR, &BEGIN_OVERLAP_SAVED);
        restore_saved_patch(END_OVERLAP_SCAN_ADDR, &END_OVERLAP_SAVED);
    }
    if let Some(m) = OVERLAP_INDEXES.get()
        && let Ok(mut g) = m.lock()
    {
        g.clear();
    }
    unsafe {
        restore_got_hook(&GOT_TOUPPER, &ORIG_TOUPPER);
        restore_got_hook(&GOT_TOLOWER, &ORIG_TOLOWER);
        restore_got_hook(&GOT_TOWUPPER, &ORIG_TOWUPPER);
        restore_got_hook(&GOT_TOWLOWER, &ORIG_TOWLOWER);
        restore_got_hook(&GOT_XSTAT, &ORIG_XSTAT);
        restore_got_hook(&GOT_OPEN, &ORIG_OPEN);
        restore_got_hook(&GOT_FOPEN64, &ORIG_FOPEN64);
        restore_got_hook(&GOT_OPENDIR, &ORIG_OPENDIR);
    }
    TAGGED_ACTOR_CACHE.with(|c| *c.borrow_mut() = None);
    invalidate_file_index();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_unix_path_and_asset_filter_protect_writable_dirs() {
        let base = "/srv/ark/server/ShooterGame/Binaries/Linux";
        assert_eq!(
            normalize_unix_path("../../../ShooterGame/Content/PrimalEarth/CoreBlueprints/Dino.uasset", base).as_deref(),
            Some("/srv/ark/server/ShooterGame/Content/PrimalEarth/CoreBlueprints/Dino.uasset")
        );
        assert_eq!(
            normalize_unix_path("../../../Engine/Content/./BasicShapes/../BasicShapes/Cube.uasset", base).as_deref(),
            Some("/srv/ark/server/Engine/Content/BasicShapes/Cube.uasset")
        );
        assert_eq!(normalize_unix_path("", base), None);

        assert!(is_indexable_asset_path("/srv/ark/server/ShooterGame/Content/PrimalEarth/Test.uasset"));
        assert!(is_indexable_asset_path("/srv/ark/server/ShooterGame/SeekFreeContent/Mods/123/A.uasset"));
        assert!(is_indexable_asset_path("/srv/ark/server/Engine/Plugins/Foo/Bar.uasset"));
        assert!(!is_indexable_asset_path("/srv/ark/server/ShooterGame/Saved/SavedArks/TheIsland.ark"));
        assert!(!is_indexable_asset_path("/srv/ark/server/ShooterGame/Config/LinuxServer/Game.ini"));
        assert!(!is_indexable_asset_path("/srv/ark/maps/TheIsland/live-settings.kv"));
        assert!(!is_indexable_asset_path("/tmp/foo"));
    }

    #[test]
    fn mod_blueprints_patch_is_exact_22_bytes() {
        let p = build_mod_blueprints_patch(0x1122_3344_5566_7788);
        assert_eq!(&p[0..7], &[0x48, 0x8d, 0xbd, 0x00, 0xfe, 0xff, 0xff]);
        assert_eq!(&p[7..10], &[0x4c, 0x89, 0xfe]);
        assert_eq!(&p[10..12], &[0x48, 0xb8]);
        assert_eq!(&p[12..20], &0x1122_3344_5566_7788u64.to_le_bytes());
        assert_eq!(&p[20..22], &[0xff, 0xd0]);
    }

    #[test]
    fn stristr_u32_matches_stock_semantics() {
        let w = |s: &str| -> Vec<u32> { s.chars().map(|c| c as u32).chain(std::iter::once(0)).collect() };
        let hay = w("/Game/Mods/StructuresPlusMod/PrimalGameData");
        let needle_hit = w("structuresplusmod");
        let needle_miss = w("notfound");
        let empty = w("");
        unsafe {
            assert!(stristr_u32(std::ptr::null(), needle_hit.as_ptr()).is_null());
            assert!(stristr_u32(hay.as_ptr(), std::ptr::null()).is_null());
            assert!(stristr_u32(empty.as_ptr(), needle_hit.as_ptr()).is_null());
            assert_eq!(stristr_u32(hay.as_ptr(), empty.as_ptr()), hay.as_ptr());
            let hit = stristr_u32(hay.as_ptr(), needle_hit.as_ptr());
            assert_eq!(hit, hay.as_ptr().add(11));
            assert!(stristr_u32(hay.as_ptr(), needle_miss.as_ptr()).is_null());
            let tail = w("primalgamedata");
            assert_eq!(stristr_u32(hay.as_ptr(), tail.as_ptr()), hay.as_ptr().add(29));
            let too_long = w("PrimalGameData_Extra");
            assert!(stristr_u32(hay.as_ptr(), too_long.as_ptr()).is_null());
        }
    }

    #[test]
    fn ascii_case_helpers_and_finish_objects_patch_bytes_are_exact() {
        assert_eq!(ascii_toupper(b'a' as i32), Some(b'A' as i32));
        assert_eq!(ascii_toupper(b'z' as i32), Some(b'Z' as i32));
        assert_eq!(ascii_toupper(b'A' as i32), Some(b'A' as i32));
        assert_eq!(ascii_toupper(0x80), None);
        assert_eq!(ascii_toupper(-1), None);
        assert_eq!(ascii_tolower(b'A' as i32), Some(b'a' as i32));
        assert_eq!(ascii_tolower(b'Z' as i32), Some(b'z' as i32));
        assert_eq!(ascii_tolower(b'9' as i32), Some(b'9' as i32));
        assert_eq!(ascii_tolower(0xff), None);

        let patch = build_finish_objects_patch(0x1122_3344_5566_7788);
        assert_eq!(&patch[0..5], &[0x4c, 0x89, 0xe7, 0x48, 0xb8]);
        assert_eq!(u64::from_le_bytes(patch[5..13].try_into().unwrap()), 0x1122_3344_5566_7788);
        assert_eq!(&patch[13..16], &[0xff, 0xd0, 0xe9]);
        let rel = i32::from_le_bytes(patch[16..20].try_into().unwrap());
        assert_eq!((FINISH_OBJECTS_LOOP_ADDR + 15 + 5) as isize + rel as isize, FINISH_OBJECTS_AFTER_LOOP as isize);

        // Verify CreateExport jump offset lands exactly on 0x1cc30c6.
        let ce_rel = i32::from_le_bytes(CREATE_EXPORT_ADD_PATCH[1..5].try_into().unwrap());
        assert_eq!((CREATE_EXPORT_ADDUNIQUE_ADDR + 5) as isize + ce_rel as isize, 0x1cc30c6);
    }

    #[test]
    fn negative_miss_cache_records_and_invalidates_cleanly() {
        invalidate_file_index();
        let p = "/srv/ark/server/ShooterGame/Content/Test/Missing.uasset";
        assert!(!is_cached_missing(p));
        record_missing(p.to_string());
        assert!(is_cached_missing(p));
        invalidate_file_index();
        assert!(!is_cached_missing(p));
    }

    #[test]
    fn overlap_patches_and_big_index_match_linear_scan_across_appends_swaps_and_mutations() {
        // Verify patch jump offsets hit the exact verified ShooterGameServer targets.
        let bp = build_begin_overlap_patch(0x1122_3344_5566_7788);
        assert_eq!(u64::from_le_bytes(bp[18..26].try_into().unwrap()), 0x1122_3344_5566_7788);
        let found_rel = i32::from_le_bytes(bp[32..36].try_into().unwrap());
        assert_eq!((BEGIN_OVERLAP_SCAN_ADDR + 36) as isize + found_rel as isize, BEGIN_OVERLAP_FOUND_ADDR as isize);
        let append_rel = bp[37] as i8;
        assert_eq!((BEGIN_OVERLAP_SCAN_ADDR + 38) as isize + append_rel as isize, BEGIN_OVERLAP_APPEND_ADDR as isize);

        let ep = build_end_overlap_patch(0x8877_6655_4433_2211);
        assert_eq!(u64::from_le_bytes(ep[16..24].try_into().unwrap()), 0x8877_6655_4433_2211);
        let nf_rel = i32::from_le_bytes(ep[30..34].try_into().unwrap());
        assert_eq!((END_OVERLAP_SCAN_ADDR + 34) as isize + nf_rel as isize, END_OVERLAP_NOT_FOUND_ADDR as isize);
        let rm_rel = i32::from_le_bytes(ep[58..62].try_into().unwrap());
        assert_eq!((END_OVERLAP_SCAN_ADDR + 62) as isize + rm_rel as isize, END_OVERLAP_REMOVE_ADDR as isize);
        assert!(END_OVERLAP_SCAN_ADDR + END_OVERLAP_PATCH_LEN <= 0x2799a64);

        // Simulate a 300-entry FOverlapInfo TArray (stride 0x98, comp @ +0x90, body @ +0x5c).
        let mut buf: Vec<[u8; OVERLAP_STRIDE]> = Vec::new();
        let write_entry = |slot: &mut [u8; OVERLAP_STRIDE], comp: usize, body: i32| {
            slot[OVERLAP_KEY_COMP_OFF..OVERLAP_KEY_COMP_OFF + 8].copy_from_slice(&comp.to_le_bytes());
            slot[OVERLAP_KEY_BODY_OFF..OVERLAP_KEY_BODY_OFF + 4].copy_from_slice(&body.to_le_bytes());
        };
        let mut idx = BigOverlapIndex {
            synced_num: 0,
            first_key: (0, 0),
            mid_key: (0, 0),
            last_key: (0, 0),
            map: HashMap::new(),
        };

        for i in 0..300usize {
            let key = (0x1000_0000 + i * 0x100, -1i32);
            let exists = unsafe { idx.contains(buf.as_ptr() as *const u8, buf.len() as i32, key) };
            assert!(!exists);
            let mut slot = [0u8; OVERLAP_STRIDE];
            write_entry(&mut slot, key.0, key.1);
            buf.push(slot);
            assert!(unsafe { idx.contains(buf.as_ptr() as *const u8, buf.len() as i32, key) });
        }

        // Remove from start (0), middle (150), second-to-last (n-2), and last (n-1) via RemoveAtSwap.
        for target_comp in [0x1000_0000usize, 0x1000_0000 + 150 * 0x100, 0x1000_0000 + 298 * 0x100, 0x1000_0000 + 299 * 0x100] {
            let key = (target_comp, -1i32);
            let expected = unsafe { linear_find_overlap(buf.as_ptr() as *const u8, buf.len() as i32, key) };
            let got = unsafe { idx.find_for_remove_swap(buf.as_ptr() as *const u8, buf.len() as i32, key) };
            assert_eq!(got, expected);
            assert!(got >= 0);
            buf.swap_remove(got as usize);
            assert!(!unsafe { idx.contains(buf.as_ptr() as *const u8, buf.len() as i32, key) });
        }

        // Verify remaining entries all still resolve to their exact post-swap indices.
        for i in 0..buf.len() {
            let key = unsafe { BigOverlapIndex::read_key(buf.as_ptr() as *const u8, i as i32) };
            assert!(unsafe { idx.contains(buf.as_ptr() as *const u8, buf.len() as i32, key) });
        }

        // Simulate an external clear (e.g. ClearComponentOverlaps) and verify self-healing.
        buf.clear();
        let mut slot = [0u8; OVERLAP_STRIDE];
        write_entry(&mut slot, 0xDEAD_BEEF, 7);
        buf.push(slot);
        assert!(unsafe { idx.contains(buf.as_ptr() as *const u8, buf.len() as i32, (0xDEAD_BEEF, 7)) });
        assert!(!unsafe { idx.contains(buf.as_ptr() as *const u8, buf.len() as i32, (0x1000_0100, -1)) });
    }
}
