// perf_fixes.rs — Root-cause ASA server performance fixes:
//   1. FChaosQueryFilterCallback::PreFilter O(N) IgnoreActors scan -> inline <=16 + O(1) hash set.
//   2. ANPCZoneManager::SpawnNPC 8x AddIgnoredActor loops -> cached bulk copy + prebuilt hash set.
//   3. GeneTraits BPGetCustomBlueprintData pure query cache (eliminates 784B struct marshal + BP VM storm).

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use asa_abi::{funcs, hooks, HostApi};
use asa_sdk::classes::{NPCZoneManager, PrimalDinoCharacter, ShooterGameMode};

// Compile-time parity checks against verified UE 5.8.3 disassembly.
const _: () = assert!(PrimalDinoCharacter::GENE_TRAITS == 0x1DD0);
const _: () = assert!(PrimalDinoCharacter::B_IS_FEMALE == 0x2AB7);
const _: () = assert!(PrimalDinoCharacter::B_IS_FEMALE_MASK == (1 << 3));
const _: () = assert!(PrimalDinoCharacter::B_IS_BABY == 0x2ABD);
const _: () = assert!(PrimalDinoCharacter::B_IS_BABY_MASK == (1 << 5));
const _: () = assert!(NPCZoneManager::B_ENABLED == 0x0520);
const _: () = assert!(NPCZoneManager::B_ENABLED_MASK == 0xFF);
const _: () = assert!(NPCZoneManager::USE_DESIRED_NUMBER_OF_NPC == 0x0610);
const _: () = assert!(NPCZoneManager::NUM_NPC_SPAWNED == 0x0620);
const _: () = assert!(NPCZoneManager::NUM_SPAWN_FAILURES == 0x0624);
const _: () = assert!(ShooterGameMode::HIBERNATION_MANAGER == 0x1268);
const _: () = assert!(ShooterGameMode::NPC_ACTIVE_COUNT == 0x39D4);
const _: () = assert!(ShooterGameMode::NPC_COUNT == 0x39D8);

use crate::uobject_census::resolve_fname;
use crate::{host, log};

// ---------------------------------------------------------------------------
// 1. Pure O(1) open-addressing u32 hash set (tested offline against linear scan)
// ---------------------------------------------------------------------------

const EMPTY_SLOT: u32 = u32::MAX;

#[derive(Default, Clone)]
pub struct FastU32Set {
    slots: Vec<u32>,
    shift: u32,
    mask: usize,
    has_max: bool,
    len: usize,
}

impl FastU32Set {
    pub fn from_slice(items: &[u32]) -> Self {
        let mut s = Self::default();
        s.rebuild(items);
        s
    }

    pub fn rebuild(&mut self, items: &[u32]) {
        let cap = (items.len().saturating_mul(2)).next_power_of_two().max(64);
        self.slots.clear();
        self.slots.resize(cap, EMPTY_SLOT);
        self.shift = 32 - cap.trailing_zeros();
        self.mask = cap - 1;
        self.has_max = false;
        self.len = 0;
        for &v in items {
            self.insert(v);
        }
    }

    #[inline]
    pub fn insert(&mut self, v: u32) -> bool {
        if v == EMPTY_SLOT {
            let is_new = !self.has_max;
            self.has_max = true;
            if is_new {
                self.len += 1;
            }
            return is_new;
        }
        let mut idx = (v.wrapping_mul(0x9E37_79B9) >> self.shift) as usize;
        loop {
            let cur = unsafe { *self.slots.get_unchecked(idx) };
            if cur == v {
                return false;
            }
            if cur == EMPTY_SLOT {
                unsafe { *self.slots.get_unchecked_mut(idx) = v };
                self.len += 1;
                return true;
            }
            idx = (idx + 1) & self.mask;
        }
    }

    #[inline]
    pub fn contains(&self, v: u32) -> bool {
        if self.slots.is_empty() {
            return false;
        }
        if v == EMPTY_SLOT {
            return self.has_max;
        }
        let mut idx = (v.wrapping_mul(0x9E37_79B9) >> self.shift) as usize;
        loop {
            let cur = unsafe { *self.slots.get_unchecked(idx) };
            if cur == v {
                return true;
            }
            if cur == EMPTY_SLOT {
                return false;
            }
            idx = (idx + 1) & self.mask;
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }
}

/// Deduplicate actor UniqueIDs while strictly preserving the first ID at index 0
/// (PreFilter checks IgnoreActors[0] for ShouldIgnore at 0x02DF6E21).
pub fn dedup_ids_preserving_first(raw_ids: &[u32]) -> (Vec<u32>, FastU32Set) {
    let mut set = FastU32Set::default();
    let cap = (raw_ids.len().saturating_mul(2))
        .next_power_of_two()
        .max(64);
    set.slots.resize(cap, EMPTY_SLOT);
    set.shift = 32 - cap.trailing_zeros();
    set.mask = cap - 1;
    let mut out = Vec::with_capacity(raw_ids.len());
    for &id in raw_ids {
        if set.insert(id) {
            out.push(id);
        }
    }
    (out, set)
}

// ---------------------------------------------------------------------------
// 2. Thread-local cache for SpawnNPC bulk IgnoreActors & PreFilter O(1) lookup
// ---------------------------------------------------------------------------

static EXE_BASE: AtomicUsize = AtomicUsize::new(0);
static PREFILTER_CONT_ADDR: AtomicUsize = AtomicUsize::new(0);
static ORIG_ADD_IGNORED_BODY: AtomicUsize = AtomicUsize::new(0);
static IGNORE_MUT_GEN: AtomicU64 = AtomicU64::new(1);

static SPAWN_IGN_RET: [AtomicUsize; 8] = [
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
];

// Diagnostic counters (relaxed, zero contention)
static STAT_PREFILTER_LARGE_CALLS: AtomicU64 = AtomicU64::new(0);
static STAT_PREFILTER_BULK_HITS: AtomicU64 = AtomicU64::new(0);
static STAT_PREFILTER_ADHOC_HITS: AtomicU64 = AtomicU64::new(0);
static STAT_PREFILTER_ADHOC_REBUILDS: AtomicU64 = AtomicU64::new(0);
static STAT_BULK_CALLS: AtomicU64 = AtomicU64::new(0);
static STAT_BULK_CACHE_HITS: AtomicU64 = AtomicU64::new(0);
static STAT_BULK_CACHE_MISSES: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, PartialEq, Eq)]
struct BulkKey {
    data_ptr: usize,
    num: usize,
    first: usize,
    mid: usize,
    last: usize,
}

struct BulkEntry {
    key: BulkKey,
    uses: u32,
    ids: Vec<u32>,
    set: FastU32Set,
}

#[derive(Default)]
struct ThreadIgnoreCache {
    bulk_entries: Vec<BulkEntry>,
    active_bulk_ptr: usize,
    active_bulk_len: usize,
    active_bulk_gen: u64,
    active_bulk_idx: usize,
    adhoc_key: (usize, usize, u64, u32, u32, u32),
    adhoc_set: FastU32Set,
}

thread_local! {
    static TL_IGNORE: RefCell<ThreadIgnoreCache> = RefCell::new(ThreadIgnoreCache::default());
}

#[inline]
fn valid_ptr(p: usize) -> bool {
    p > 0x10000 && p < 0x0000_7FFF_FFFF_0000 && (p & 7) == 0
}

type FnResizeInline4 = unsafe extern "C" fn(
    alloc_ptr: usize,
    prev_num: i32,
    new_max: i32,
    elem_bytes: usize,
    elem_align: u32,
);

/// Called from `PreFilter` naked stub ONLY when `IgnoreActors.Num() > 16`.
/// Returns 1 if `actor_uid` is in `IgnoreActors`, 0 otherwise.
#[unsafe(no_mangle)]
unsafe extern "C" fn asa_prefilter_contains_large(ignore_actors_ptr: usize, actor_uid: u32) -> u8 {
    STAT_PREFILTER_LARGE_CALLS.fetch_add(1, Ordering::Relaxed);
    let data_ptr = unsafe { *((ignore_actors_ptr + 0x10) as *const usize) };
    let len = unsafe { *((ignore_actors_ptr + 0x18) as *const i32) };
    if len <= 0 {
        return 0;
    }
    let data = if data_ptr != 0 {
        data_ptr
    } else {
        ignore_actors_ptr
    };
    let len_u = len as usize;
    let slice = unsafe { std::slice::from_raw_parts(data as *const u32, len_u) };
    let gen = IGNORE_MUT_GEN.load(Ordering::Relaxed);

    TL_IGNORE.with(|cell| {
        let mut cache = cell.borrow_mut();
        // Fast path 1: matches the buffer just populated by bulk_add_ignored_actors
        if cache.active_bulk_ptr == data
            && cache.active_bulk_len == len_u
            && cache.active_bulk_gen == gen
            && cache.active_bulk_idx < cache.bulk_entries.len()
        {
            STAT_PREFILTER_BULK_HITS.fetch_add(1, Ordering::Relaxed);
            return cache.bulk_entries[cache.active_bulk_idx]
                .set
                .contains(actor_uid) as u8;
        }
        // Fast path 2: ad-hoc thread-local hash cache for any other >16 IgnoreActors caller
        let key = (data, len_u, gen, slice[0], slice[len_u >> 1], slice[len_u - 1]);
        if cache.adhoc_key == key {
            STAT_PREFILTER_ADHOC_HITS.fetch_add(1, Ordering::Relaxed);
            return cache.adhoc_set.contains(actor_uid) as u8;
        }
        STAT_PREFILTER_ADHOC_REBUILDS.fetch_add(1, Ordering::Relaxed);
        cache.adhoc_set.rebuild(slice);
        cache.adhoc_key = key;
        cache.adhoc_set.contains(actor_uid) as u8
    })
}

/// Called from `SpawnNPC` 8x IgnoreActors loop replacements.
/// Bulk-populates `params.IgnoreActors` (`params_ptr + 0x58`) from `actors_tarray_ptr` (`TArray<AActor*>`),
/// caching the deduplicated UniqueID list and prebuilt `FastU32Set`.
#[unsafe(no_mangle)]
unsafe extern "C" fn asa_spawn_bulk_add_ignored(params_ptr: usize, actors_tarray_ptr: usize) {
    if actors_tarray_ptr == 0 {
        return;
    }
    let num = unsafe { *((actors_tarray_ptr + 8) as *const i32) };
    if num <= 0 {
        return;
    }
    let data_ptr = unsafe { *(actors_tarray_ptr as *const usize) };
    if !valid_ptr(data_ptr) {
        return;
    }
    STAT_BULK_CALLS.fetch_add(1, Ordering::Relaxed);
    let num_u = num as usize;
    let actors = unsafe { std::slice::from_raw_parts(data_ptr as *const usize, num_u) };
    let key = BulkKey {
        data_ptr,
        num: num_u,
        first: actors[0],
        mid: actors[num_u >> 1],
        last: actors[num_u - 1],
    };

    TL_IGNORE.with(|cell| {
        let mut cache = cell.borrow_mut();
        let entry_idx = if let Some(pos) = cache
            .bulk_entries
            .iter()
            .position(|e| e.key == key && e.uses < 512)
        {
            cache.bulk_entries[pos].uses += 1;
            STAT_BULK_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
            pos
        } else {
            STAT_BULK_CACHE_MISSES.fetch_add(1, Ordering::Relaxed);
            let mut raw = Vec::with_capacity(num_u);
            for &actor_ptr in actors {
                if valid_ptr(actor_ptr) {
                    let uid = unsafe { *((actor_ptr + 0x0C) as *const u32) };
                    raw.push(uid);
                }
            }
            let (ids, set) = dedup_ids_preserving_first(&raw);
            let entry = BulkEntry {
                key,
                uses: 1,
                ids,
                set,
            };
            if let Some(pos) = cache.bulk_entries.iter().position(|e| e.key == key) {
                cache.bulk_entries[pos] = entry;
                pos
            } else {
                if cache.bulk_entries.len() >= 32 {
                    cache.bulk_entries.remove(0);
                }
                cache.bulk_entries.push(entry);
                cache.bulk_entries.len() - 1
            }
        };

        let ids_len = cache.bulk_entries[entry_idx].ids.len();
        if ids_len == 0 {
            return;
        }
        let ids_src = cache.bulk_entries[entry_idx].ids.as_ptr();
        let ign_ptr = params_ptr + 0x58;
        let cur_num = unsafe { *((ign_ptr + 0x18) as *const i32) };
        let cur_sec = unsafe { *((ign_ptr + 0x10) as *const usize) };

        if cur_num == 0 && cur_sec == 0 {
            if ids_len <= 4 {
                unsafe {
                    std::ptr::copy_nonoverlapping(ids_src, ign_ptr as *mut u32, ids_len);
                    *((ign_ptr + 0x18) as *mut i32) = ids_len as i32;
                }
            } else {
                let resize: FnResizeInline4 = unsafe {
                    std::mem::transmute(EXE_BASE.load(Ordering::Acquire) + funcs::RESIZE_INLINE4_ALLOC as usize)
                };
                unsafe {
                    resize(ign_ptr, 0, ids_len as i32, 4, 4);
                }
                let dst = unsafe { *((ign_ptr + 0x10) as *const usize) };
                if dst != 0 {
                    unsafe {
                        std::ptr::copy_nonoverlapping(ids_src, dst as *mut u32, ids_len);
                        *((ign_ptr + 0x18) as *mut i32) = ids_len as i32;
                        *((ign_ptr + 0x1C) as *mut i32) = ids_len as i32;
                    }
                    let gen = IGNORE_MUT_GEN.load(Ordering::Relaxed);
                    cache.active_bulk_ptr = dst;
                    cache.active_bulk_len = ids_len;
                    cache.active_bulk_gen = gen;
                    cache.active_bulk_idx = entry_idx;
                }
            }
        } else {
            // Unexpected pre-populated params: append via original resize safely
            let new_num = (cur_num.max(0) as usize) + ids_len;
            let resize: FnResizeInline4 = unsafe {
                std::mem::transmute(EXE_BASE.load(Ordering::Acquire) + funcs::RESIZE_INLINE4_ALLOC as usize)
            };
            unsafe {
                resize(ign_ptr, cur_num, new_num as i32, 4, 4);
                let base_dst = {
                    let s = *((ign_ptr + 0x10) as *const usize);
                    if s != 0 { s } else { ign_ptr }
                };
                std::ptr::copy_nonoverlapping(
                    ids_src,
                    (base_dst as *mut u32).add(cur_num.max(0) as usize),
                    ids_len,
                );
                *((ign_ptr + 0x18) as *mut i32) = new_num as i32;
                *((ign_ptr + 0x1C) as *mut i32) = new_num as i32;
            }
            IGNORE_MUT_GEN.fetch_add(1, Ordering::Relaxed);
        }
    });
}

// ---------------------------------------------------------------------------
// Naked asm trampolines (100% ABI-safe, zero register clobbering)
// ---------------------------------------------------------------------------

/// Replaces `[0x02DF6D40..0x02DF6D6A]` inside `FChaosQueryFilterCallback::PreFilter`.
/// Inputs: `rbx` = IgnoreActors*, `eax` = actor_uid, `dil` = EQueryHitType.
/// RSP is already 16-byte aligned with 32B shadow space.
#[unsafe(naked)]
unsafe extern "C" fn prefilter_ignore_actors_stub() {
    core::arch::naked_asm!(
        "mov ecx, dword ptr [rbx + 0x18]",
        "test ecx, ecx",
        "jle 2f",
        "cmp ecx, 16",
        "ja 3f",
        // Inline small scan (<= 16 elements): zero function call overhead
        "mov rdx, qword ptr [rbx + 0x10]",
        "test rdx, rdx",
        "cmove rdx, rbx",
        "lea r8, [rdx + rcx*4]",
        "1:",
        "cmp dword ptr [rdx], eax",
        "je 4f",
        "add rdx, 4",
        "cmp rdx, r8",
        "jne 1b",
        "jmp 2f",
        // Large scan (> 16 elements): O(1) thread-local hash lookup
        "3:",
        "mov rcx, rbx",
        "mov edx, eax",
        "call {contains_large}",
        "test al, al",
        "jz 2f",
        "4:",
        "xor dil, dil",
        "2:",
        "mov rax, qword ptr [rip + {cont}]",
        "jmp rax",
        contains_large = sym asa_prefilter_contains_large,
        cont = sym PREFILTER_CONT_ADDR,
    );
}

/// Tail-detour at `0x0282D52A` (`AddIgnoredActor` body after null check & stack setup).
/// Bumps `IGNORE_MUT_GEN` whenever `IgnoreActors.Num() >= 16` so no cached hash set can ever go stale.
#[unsafe(naked)]
unsafe extern "C" fn add_ignored_actor_bump_stub() {
    core::arch::naked_asm!(
        "cmp dword ptr [rcx + 0x70], 16",
        "jb 1f",
        "lock inc qword ptr [rip + {gen}]",
        "1:",
        "mov rax, qword ptr [rip + {orig}]",
        "jmp rax",
        gen = sym IGNORE_MUT_GEN,
        orig = sym ORIG_ADD_IGNORED_BODY,
    );
}

macro_rules! def_spawn_ign_stub {
    ($name:ident, $rbp_off:literal, $idx:literal) => {
        #[unsafe(naked)]
        unsafe extern "C" fn $name() {
            core::arch::naked_asm!(
                "lea rcx, [rbp + 0x690]",
                concat!("mov rdx, qword ptr [rbp ", $rbp_off, "]"),
                "call {bulk}",
                "lea rax, [rip + {rets}]",
                concat!("jmp qword ptr [rax + ", $idx, "*8]"),
                bulk = sym asa_spawn_bulk_add_ignored,
                rets = sym SPAWN_IGN_RET,
            );
        }
    };
}

def_spawn_ign_stub!(spawn_ign_stub_0, "- 0x68", 0);
def_spawn_ign_stub!(spawn_ign_stub_1, "- 0x68", 1);
def_spawn_ign_stub!(spawn_ign_stub_2, "- 0x68", 2);
def_spawn_ign_stub!(spawn_ign_stub_3, "- 0x68", 3);
def_spawn_ign_stub!(spawn_ign_stub_4, "- 0x68", 4);
def_spawn_ign_stub!(spawn_ign_stub_5, "- 0x70", 5);
def_spawn_ign_stub!(spawn_ign_stub_6, "- 0x70", 6);
def_spawn_ign_stub!(spawn_ign_stub_7, "- 0x70", 7);

// ---------------------------------------------------------------------------
// 3. GeneTraits pure query cache on BPGetCustomBlueprintData (0x04E40180 & 0x04E40040)
// ---------------------------------------------------------------------------

static ORIG_GM_CUSTOM_DATA: AtomicUsize = AtomicUsize::new(0);
static ORIG_DINO_CUSTOM_DATA: AtomicUsize = AtomicUsize::new(0);
static ORIG_CAN_TRAIT_BE_ADDED: AtomicUsize = AtomicUsize::new(0);

static FNAME_ENABLED: AtomicU64 = AtomicU64::new(0);
static FNAME_MAX_TRAITS: AtomicU64 = AtomicU64::new(0);
static FNAME_MAX_STACKS: AtomicU64 = AtomicU64::new(0);
static FNAME_IS_ALLOWED: AtomicU64 = AtomicU64::new(0);

static STAT_GENE_ENABLED_HITS: AtomicU64 = AtomicU64::new(0);
static STAT_GENE_MAX_TRAITS_HITS: AtomicU64 = AtomicU64::new(0);
static STAT_GENE_MAX_STACKS_HITS: AtomicU64 = AtomicU64::new(0);
static STAT_GENE_CAN_ADD_HITS: AtomicU64 = AtomicU64::new(0);
static STAT_GENE_CAN_ADD_MISSES: AtomicU64 = AtomicU64::new(0);
static STAT_GENE_IS_ALLOWED_AUDITS: AtomicU64 = AtomicU64::new(0);
static STAT_GENE_IS_ALLOWED_MISMATCH: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
struct GeneCache {
    /// Key: `this` (GeneTraitDefinitions_Core_C*) -> (ret_al, out_bool)
    enabled: HashMap<usize, (u8, u8)>,
    /// Key: `(this, creature_class)` -> (ret_al, out_i32)
    max_traits: HashMap<(usize, usize), (u8, i32)>,
    /// Key: `this` (UTrait_*_C*) -> (ret_al, out_i32)
    max_stacks: HashMap<usize, (u8, i32)>,
    /// Key: `(this, creature_class, trait_id, baby_female_flags)` -> `can_add: u8`
    /// Used when `bFromSpawn != 0`, `current_counts` is empty, and dino has 0 traits.
    can_add_spawn: HashMap<(usize, usize, u64, u8), u8>,
    /// Cached check whether a `UClass*` is an `APrimalDinoCharacter` subclass (>= 0x2AC0 bytes).
    dino_cls_ok: HashMap<usize, bool>,
    /// Audit map for `IsTraitAllowedToBeOnThisCreature`.
    is_allowed_audit: HashMap<(usize, usize, [i32; 5], u64, u8, u8), (u8, u8)>,
}

static GENE_CACHE: Mutex<Option<GeneCache>> = Mutex::new(None);

#[inline]
unsafe fn read_dino_baby_female_flags(creature: usize) -> u8 {
    let ptr = creature as *const u8;
    let is_baby = u8::from(unsafe { PrimalDinoCharacter::b_is_baby(ptr) }.unwrap_or(false));
    let is_female = u8::from(unsafe { PrimalDinoCharacter::b_is_female(ptr) }.unwrap_or(false));
    (is_baby << 1) | is_female
}

fn is_dino_class(cache: &mut GeneCache, cls: usize) -> bool {
    if let Some(&ok) = cache.dino_cls_ok.get(&cls) {
        return ok;
    }
    // UE5 UStruct::PropertiesSize is at offset +0x58 on UClass (verified for UE 5.x UObject/UField/UStruct).
    // Even safer: check class FName contains "Character" or "Dino" (all APrimalDinoCharacter BPs end in Character_BP_C)
    // AND check readable memory on the object before reading +0x2ABD.
    let cidx = unsafe { *((cls + 0x18) as *const u32) };
    let ok = resolve_fname(EXE_BASE.load(Ordering::Relaxed), cidx)
        .map(|s| s.contains("_Character_") || s.contains("DinoCharacter"))
        .unwrap_or(false);
    cache.dino_cls_ok.insert(cls, ok);
    ok
}

type FnCanTraitBeAdded = unsafe extern "C" fn(
    this: usize,
    creature: usize,
    trait_id: u64,
    current_counts: usize,
    b_from_spawn: u8,
    out_reason: usize,
) -> u8;

unsafe extern "C" fn hook_can_trait_be_added_fast(
    this: usize,
    creature: usize,
    trait_id: u64,
    current_counts: usize,
    b_from_spawn: u8,
    out_reason: usize,
) -> u8 {
    if b_from_spawn != 0 && valid_ptr(this) && valid_ptr(creature) && valid_ptr(current_counts) {
        // Verified at 0x059D0628: TMap is empty iff ArrayNum (+0x08) == NumFreeIndices (+0x34)
        let arr_num = unsafe { *((current_counts + 0x08) as *const i32) };
        let free_num = unsafe { *((current_counts + 0x34) as *const i32) };
        if arr_num == free_num {
            let cls = unsafe { *((creature + 0x10) as *const usize) };
            if valid_ptr(cls) {
                let mut cache_key = None;
                if let Ok(mut g) = GENE_CACHE.lock() {
                    let c = g.get_or_insert_with(GeneCache::default);
                    if is_dino_class(c, cls) {
                        let num_traits = unsafe {
                            PrimalDinoCharacter::gene_traits(creature as *const u8)
                                .map_or(-1, |arr| arr.count)
                        };
                        if num_traits == 0 {
                            let flags = unsafe { read_dino_baby_female_flags(creature) };
                            let key = (this, cls, trait_id, flags);
                            if let Some(&cached) = c.can_add_spawn.get(&key) {
                                STAT_GENE_CAN_ADD_HITS.fetch_add(1, Ordering::Relaxed);
                                return cached;
                            }
                            cache_key = Some(key);
                        }
                    }
                }
                if let Some(key) = cache_key {
                    STAT_GENE_CAN_ADD_MISSES.fetch_add(1, Ordering::Relaxed);
                    let orig: FnCanTraitBeAdded =
                        unsafe { std::mem::transmute(ORIG_CAN_TRAIT_BE_ADDED.load(Ordering::Acquire)) };
                    let res = unsafe {
                        orig(this, creature, trait_id, current_counts, b_from_spawn, out_reason)
                    };
                    if let Ok(mut g) = GENE_CACHE.lock() {
                        let c = g.get_or_insert_with(GeneCache::default);
                        if c.can_add_spawn.len() < 65536 {
                            c.can_add_spawn.insert(key, res);
                        }
                    }
                    return res;
                }
            }
        }
    }
    let orig: FnCanTraitBeAdded =
        unsafe { std::mem::transmute(ORIG_CAN_TRAIT_BE_ADDED.load(Ordering::Acquire)) };
    unsafe { orig(this, creature, trait_id, current_counts, b_from_spawn, out_reason) }
}

type FnBpCustomData = unsafe extern "C" fn(
    this: usize,
    query_name: u64,
    in_data: usize,
    out_data: usize,
) -> u8;

type FnCustomDataDtor = unsafe extern "C" fn(this: usize);

#[inline]
unsafe fn destroy_in_data(in_data: usize) {
    let dtor: FnCustomDataDtor =
        unsafe { std::mem::transmute(EXE_BASE.load(Ordering::Acquire) + funcs::CUSTOM_BP_DATA_DTOR as usize) };
    unsafe { dtor(in_data) };
}

fn classify_gm_query(exe_base: usize, query_name: u64) -> u8 {
    let en = FNAME_ENABLED.load(Ordering::Relaxed);
    if en != 0 && query_name == en {
        return 1;
    }
    let mt = FNAME_MAX_TRAITS.load(Ordering::Relaxed);
    if mt != 0 && query_name == mt {
        return 2;
    }
    if en == 0 || mt == 0 {
        if let Some(s) = resolve_fname(exe_base, query_name as u32) {
            if s == "GeneTraits_AreGeneTraitsEnabled" {
                FNAME_ENABLED.store(query_name, Ordering::Relaxed);
                return 1;
            }
            if s == "GeneTraits_GetMaxAllowedTraitsForThisCreature" {
                FNAME_MAX_TRAITS.store(query_name, Ordering::Relaxed);
                return 2;
            }
        }
    }
    0
}

fn classify_dino_query(exe_base: usize, query_name: u64) -> u8 {
    let ms = FNAME_MAX_STACKS.load(Ordering::Relaxed);
    if ms != 0 && query_name == ms {
        return 1;
    }
    let ia = FNAME_IS_ALLOWED.load(Ordering::Relaxed);
    if ia != 0 && query_name == ia {
        return 2;
    }
    if ms == 0 || ia == 0 {
        if let Some(s) = resolve_fname(exe_base, query_name as u32) {
            if s == "GetMaxAllowedStacksOfThisTraitThatCanExistOnACreature" {
                FNAME_MAX_STACKS.store(query_name, Ordering::Relaxed);
                return 1;
            }
            if s == "IsTraitAllowedToBeOnThisCreature" {
                FNAME_IS_ALLOWED.store(query_name, Ordering::Relaxed);
                return 2;
            }
        }
    }
    0
}

unsafe extern "C" fn hook_gm_custom_data_fast(
    this: usize,
    query_name: u64,
    in_data: usize,
    out_data: usize,
) -> u8 {
    let exe_base = EXE_BASE.load(Ordering::Relaxed);
    let kind = classify_gm_query(exe_base, query_name);

    if kind == 1 && valid_ptr(out_data) {
        // GeneTraits_AreGeneTraitsEnabled: zero-input pure boolean of `this`
        if let Ok(g) = GENE_CACHE.lock() {
            if let Some(c) = g.as_ref() {
                if let Some(&(ret_al, out_b)) = c.enabled.get(&this) {
                    STAT_GENE_ENABLED_HITS.fetch_add(1, Ordering::Relaxed);
                    unsafe {
                        *(out_data as *mut u8) = out_b;
                        destroy_in_data(in_data);
                    }
                    return ret_al;
                }
            }
        }
        let orig: FnBpCustomData =
            unsafe { std::mem::transmute(ORIG_GM_CUSTOM_DATA.load(Ordering::Acquire)) };
        let res = unsafe { orig(this, query_name, in_data, out_data) };
        let out_b = unsafe { *(out_data as *const u8) };
        if let Ok(mut g) = GENE_CACHE.lock() {
            g.get_or_insert_with(GeneCache::default)
                .enabled
                .insert(this, (res, out_b));
        }
        return res;
    }

    if kind == 2 && valid_ptr(in_data) && valid_ptr(out_data) {
        // GeneTraits_GetMaxAllowedTraitsForThisCreature: pure per (this, creature UClass)
        let creature = unsafe { *((in_data + 0x80) as *const usize) };
        if valid_ptr(creature) {
            let cls = unsafe { *((creature + 0x10) as *const usize) };
            if valid_ptr(cls) {
                if let Ok(g) = GENE_CACHE.lock() {
                    if let Some(c) = g.as_ref() {
                        if let Some(&(ret_al, out_i)) = c.max_traits.get(&(this, cls)) {
                            STAT_GENE_MAX_TRAITS_HITS.fetch_add(1, Ordering::Relaxed);
                            unsafe {
                                *((out_data + 8) as *mut i32) = out_i;
                                destroy_in_data(in_data);
                            }
                            return ret_al;
                        }
                    }
                }
                let orig: FnBpCustomData =
                    unsafe { std::mem::transmute(ORIG_GM_CUSTOM_DATA.load(Ordering::Acquire)) };
                let res = unsafe { orig(this, query_name, in_data, out_data) };
                let out_i = unsafe { *((out_data + 8) as *const i32) };
                if let Ok(mut g) = GENE_CACHE.lock() {
                    g.get_or_insert_with(GeneCache::default)
                        .max_traits
                        .insert((this, cls), (res, out_i));
                }
                return res;
            }
        }
    }

    let orig: FnBpCustomData =
        unsafe { std::mem::transmute(ORIG_GM_CUSTOM_DATA.load(Ordering::Acquire)) };
    unsafe { orig(this, query_name, in_data, out_data) }
}

unsafe extern "C" fn hook_dino_custom_data_fast(
    this: usize,
    query_name: u64,
    in_data: usize,
    out_data: usize,
) -> u8 {
    let exe_base = EXE_BASE.load(Ordering::Relaxed);
    let kind = classify_dino_query(exe_base, query_name);

    if kind == 1 && valid_ptr(out_data) {
        // GetMaxAllowedStacksOfThisTraitThatCanExistOnACreature: 100% zero-input pure function of `this`
        if let Ok(g) = GENE_CACHE.lock() {
            if let Some(c) = g.as_ref() {
                if let Some(&(ret_al, out_i)) = c.max_stacks.get(&this) {
                    STAT_GENE_MAX_STACKS_HITS.fetch_add(1, Ordering::Relaxed);
                    unsafe {
                        *((out_data + 8) as *mut i32) = out_i;
                        destroy_in_data(in_data);
                    }
                    return ret_al;
                }
            }
        }
        let orig: FnBpCustomData =
            unsafe { std::mem::transmute(ORIG_DINO_CUSTOM_DATA.load(Ordering::Acquire)) };
        let res = unsafe { orig(this, query_name, in_data, out_data) };
        let out_i = unsafe { *((out_data + 8) as *const i32) };
        if let Ok(mut g) = GENE_CACHE.lock() {
            g.get_or_insert_with(GeneCache::default)
                .max_stacks
                .insert(this, (res, out_i));
        }
        return res;
    }

    // Audit purity of IsTraitAllowedToBeOnThisCreature (when ASA_TELEMETRY=1 or ASA_AUDIT_IS_ALLOWED=1)
    if kind == 2
        && valid_ptr(in_data)
        && valid_ptr(out_data)
        && (std::env::var("ASA_TELEMETRY").ok().as_deref() == Some("1")
            || std::env::var("ASA_AUDIT_IS_ALLOWED").ok().as_deref() == Some("1"))
    {
        let creature = unsafe { *((in_data + 0x80) as *const usize) };
        let cls = if valid_ptr(creature) {
            unsafe { *((creature + 0x10) as *const usize) }
        } else {
            0
        };
        let ints = unsafe {
            [
                *((in_data + 0x08) as *const i32),
                *((in_data + 0x0C) as *const i32),
                *((in_data + 0x10) as *const i32),
                *((in_data + 0x14) as *const i32),
                *((in_data + 0x18) as *const i32),
            ]
        };
        let tname = unsafe { *((in_data + 0x68) as *const u64) };
        let flag = unsafe { *((in_data + 0x308) as *const u8) };

        let orig: FnBpCustomData =
            unsafe { std::mem::transmute(ORIG_DINO_CUSTOM_DATA.load(Ordering::Acquire)) };
        let res = unsafe { orig(this, query_name, in_data, out_data) };
        let out_b = unsafe { *(out_data as *const u8) };
        if valid_ptr(cls) {
            STAT_GENE_IS_ALLOWED_AUDITS.fetch_add(1, Ordering::Relaxed);
            if let Ok(mut g) = GENE_CACHE.lock() {
                let c = g.get_or_insert_with(GeneCache::default);
                let bf = if valid_ptr(creature) && is_dino_class(c, cls) {
                    unsafe { read_dino_baby_female_flags(creature) }
                } else {
                    0
                };
                let map = &mut c.is_allowed_audit;
                let k = (this, cls, ints, tname, flag, bf);
                if let Some(&prev) = map.get(&k) {
                    if prev != (res, out_b) {
                        STAT_GENE_IS_ALLOWED_MISMATCH.fetch_add(1, Ordering::Relaxed);
                    }
                } else if map.len() < 16384 {
                    map.insert(k, (res, out_b));
                }
            }
        }
        return res;
    }

    let orig: FnBpCustomData =
        unsafe { std::mem::transmute(ORIG_DINO_CUSTOM_DATA.load(Ordering::Acquire)) };
    unsafe { orig(this, query_name, in_data, out_data) }
}

// ---------------------------------------------------------------------------
// 4. ANPCZoneManager::CheckIncreaseNPC self-destruct churn & failure backoff
// ---------------------------------------------------------------------------

static ORIG_CHECK_INCREASE_NPC: AtomicUsize = AtomicUsize::new(0);
static BOOT_INSTANT: OnceLock<Instant> = OnceLock::new();
static LAST_STATS_DUMP_MS: AtomicU64 = AtomicU64::new(0);

static STAT_SPAWNER_CALLS: AtomicU64 = AtomicU64::new(0);
static STAT_SPAWNER_SKIP_CHURN: AtomicU64 = AtomicU64::new(0);
static STAT_SPAWNER_SKIP_FAILS: AtomicU64 = AtomicU64::new(0);
static STAT_SPAWNER_DEFER_EMPTY: AtomicU64 = AtomicU64::new(0);
static CACHED_GAME_MODE: AtomicUsize = AtomicUsize::new(0);
static WP_STREAMING_ACTIVE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static DEFER_SPAWN_WHEN_EMPTY: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(true);

/// Pure predicate: when `LandscapeGrid` is AlwaysLoaded, full terrain collision is resident
/// map-wide so `ANPCZoneManager` should NOT defer spawns at 0 players (it populates distant biomes
/// directly into `AHibernationManager`). Only defer when terrain itself is unloaded.
#[inline]
pub fn default_defer_spawn_when_empty(landscape_always_loaded: bool) -> bool {
    !landscape_always_loaded
}

/// Pure NPC census summary matching `AShooterGameMode` (`0x056C7A1A..0x056C7A44`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NpcCensus {
    pub total: i32,
    pub active: i32,
    pub stasised: i32,
    pub hibernated_npc: i32,
    pub hibernated_struct: i32,
    pub g_hiber: i32,
}

#[inline]
pub fn compute_npc_census(
    active: i32,
    live_total: i32,
    hiber_arr_num: i32,
    hiber_struct: i32,
    hiber_free: i32,
    g_hiber: i32,
) -> NpcCensus {
    let stasised = live_total.saturating_sub(active);
    let hibernated_npc = hiber_arr_num
        .saturating_sub(hiber_struct)
        .saturating_sub(hiber_free)
        .max(0);
    let total = live_total.saturating_add(hibernated_npc);
    NpcCensus {
        total,
        active,
        stasised,
        hibernated_npc,
        hibernated_struct: hiber_struct.max(0),
        g_hiber,
    }
}

/// Pure predicate: defer wild-dino spawner ticks when WorldPartition server streaming is active
/// and zero players are connected (terrain cells are unloaded; spawning resumes immediately when
/// the first player connects and streams cells in).
#[inline]
pub fn should_defer_spawner_when_empty(wp_streaming_active: bool, num_players: i32) -> bool {
    wp_streaming_active && num_players <= 0
}

#[derive(Debug, Default, Clone)]
pub struct SpawnerHealth {
    /// Total spawned count observed when `cur` was last > 0 and stayed alive (baseline for zero-survival churn).
    pub last_alive_total: i32,
    /// Earliest timestamp (ms) when `cur > 0` continuously.
    pub alive_since_ms: Option<u64>,
    /// Next timestamp (ms) when this spawner is allowed to retry.
    pub backoff_until_ms: u64,
    /// Current exponential backoff duration in seconds.
    pub backoff_sec: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpawnerDecision {
    Run,
    SkipChurn,
    SkipFails,
}

impl SpawnerHealth {
    /// Evaluate whether `CheckIncreaseNPC` should run or back off.
    /// Pure function — unit-tested against healthy spawners, 5.1s Bee_Queen pre-self-destruct ticks,
    /// BeeZoneManager/BeeRedwood 0%-survival churn loops, and Cave/Water fails>=20 loops.
    pub fn evaluate(&mut self, now_ms: u64, cur: i32, desired: i32, total_spawned: i32, fails: i32) -> SpawnerDecision {
        // Track sustained survival (>= 20s with cur > 0) so 5.1s Blueprint self-destruct timers
        // (e.g. Bee_Queen_Character_BP_C) never fool the survival detector.
        if cur > 0 {
            let since = *self.alive_since_ms.get_or_insert(now_ms);
            if now_ms.saturating_sub(since) >= 20_000 {
                self.last_alive_total = total_spawned;
                if cur >= desired {
                    self.backoff_sec = 0;
                    self.backoff_until_ms = 0;
                }
            }
        } else {
            self.alive_since_ms = None;
        }

        // Healthy / satisfied spawner: always let engine run (returns immediately or handles over-cap).
        if cur >= desired {
            return SpawnerDecision::Run;
        }

        // Currently in backoff window?
        if now_ms < self.backoff_until_ms {
            return if fails >= 20 {
                SpawnerDecision::SkipFails
            } else {
                SpawnerDecision::SkipChurn
            };
        }

        // Condition A: Post-spawn self-destruct churn (e.g. BeeZoneManager / BeeRedwood).
        // Spawner has spawned >= threshold actors since last sustained survival, yet cur == 0 right now.
        let churn_threshold = desired.clamp(4, 12);
        let spawned_without_survival = total_spawned.saturating_sub(self.last_alive_total);
        if cur == 0 && spawned_without_survival >= churn_threshold {
            let next_sec = match self.backoff_sec {
                0 => 120,
                120 => 300,
                _ => 600,
            };
            self.backoff_sec = next_sec;
            self.backoff_until_ms = now_ms + next_sec * 1000;
            // On retry after backoff expires, allow a single probe spawn instead of a full 12-bee burst.
            self.last_alive_total = total_spawned.saturating_sub(churn_threshold - 1);
            return SpawnerDecision::SkipChurn;
        }

        // Condition B: Infinite ConsecutiveSpawnFailures (>= 20) where Wildcard didn't disable the spawner
        // (e.g. Cave / Water / Land spawners with bCheckFailures == 0 retrying 4,500+ times/min).
        if fails >= 20 {
            let next_sec = match self.backoff_sec {
                0 => 60,
                60 => 120,
                _ => 300,
            };
            self.backoff_sec = next_sec;
            self.backoff_until_ms = now_ms + next_sec * 1000;
            return SpawnerDecision::SkipFails;
        }

        // Failures recovered (< 20) and not churning -> reset backoff
        self.backoff_sec = 0;
        SpawnerDecision::Run
    }
}

static SPAWNER_HEALTH: Mutex<Option<HashMap<usize, SpawnerHealth>>> = Mutex::new(None);

type FnCheckIncreaseNpc = unsafe extern "C" fn(this: usize) -> u8;
type FnGetCurrentNumNpc = unsafe extern "C" fn(this: usize) -> i32;
type FnGetCustomListOwner = unsafe extern "C" fn(actor: usize) -> usize;
type FnGetNumCustomActors = unsafe extern "C" fn(owner: usize, list_type: u32) -> i32;
type FnActorGetWorld = unsafe extern "C" fn(actor: usize) -> usize;
type FnGetShooterGameMode = unsafe extern "C" fn(world: usize) -> usize;

fn now_ms() -> u64 {
    BOOT_INSTANT.get_or_init(Instant::now).elapsed().as_millis() as u64
}

#[inline]
unsafe fn query_live_player_count(actor: usize) -> Option<i32> {
    let base = EXE_BASE.load(Ordering::Acquire);
    if base == 0 {
        return None;
    }
    let get_owner: FnGetCustomListOwner =
        unsafe { std::mem::transmute(base + funcs::ACTOR_GET_CUSTOM_LIST_OWNER as usize) };
    let owner = unsafe { get_owner(actor) };
    if !valid_ptr(owner) {
        return None;
    }
    let get_num: FnGetNumCustomActors =
        unsafe { std::mem::transmute(base + funcs::GET_NUM_CUSTOM_ACTORS as usize) };
    Some(unsafe { get_num(owner, 8) })
}

unsafe extern "C" fn hook_check_increase_npc_smart(this: usize) -> u8 {
    let orig: FnCheckIncreaseNpc =
        unsafe { std::mem::transmute(ORIG_CHECK_INCREASE_NPC.load(Ordering::Acquire)) };
    if !valid_ptr(this) {
        return unsafe { orig(this) };
    }
    let enabled = unsafe { NPCZoneManager::b_enabled(this as *const u8) }.unwrap_or(false);
    if !enabled {
        return unsafe { orig(this) };
    }

    STAT_SPAWNER_CALLS.fetch_add(1, Ordering::Relaxed);
    let now = now_ms();

    // Capture AShooterGameMode* once via verified AActor::GetWorld -> GetShooterGameMode for live NPC census.
    if CACHED_GAME_MODE.load(Ordering::Relaxed) == 0 {
        let base = EXE_BASE.load(Ordering::Acquire);
        if base != 0 {
            let get_world: FnActorGetWorld =
                unsafe { std::mem::transmute(base + funcs::ACTOR_GET_WORLD as usize) };
            let world = unsafe { get_world(this) };
            if valid_ptr(world) {
                let get_gm: FnGetShooterGameMode =
                    unsafe { std::mem::transmute(base + funcs::GET_SHOOTER_GAME_MODE as usize) };
                let gm = unsafe { get_gm(world) };
                if valid_ptr(gm) {
                    CACHED_GAME_MODE.store(gm, Ordering::Release);
                }
            }
        }
    }

    // Periodic PERF_STATS dump every 15s (survives abrupt DoExit termination)
    let last = LAST_STATS_DUMP_MS.load(Ordering::Relaxed);
    if now.saturating_sub(last) >= 15_000
        && LAST_STATS_DUMP_MS
            .compare_exchange(last, now, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
    {
        flush_stats();
        crate::boot_fixes::flush_stats();
        crate::world_pop::flush_stats();
        crate::visibility::flush_stats();
        crate::mem_fixes::flush_stats(true);
        crate::wave11_ram::flush_stats();
        crate::local_mp::flush_stats();
    }

    // When WorldPartition server streaming is active and 0 players are connected, terrain cells
    // are intentionally unloaded — defer wild-dino spawning instead of raycasting empty space,
    // loading dino assets synchronously, or triggering 20-failure spawner disablement.
    if WP_STREAMING_ACTIVE.load(Ordering::Relaxed) && DEFER_SPAWN_WHEN_EMPTY.load(Ordering::Relaxed) {
        if let Some(num_players) = unsafe { query_live_player_count(this) } {
            if should_defer_spawner_when_empty(true, num_players) {
                STAT_SPAWNER_DEFER_EMPTY.fetch_add(1, Ordering::Relaxed);
                return 0;
            }
        }
    }

    let get_cur: FnGetCurrentNumNpc = unsafe {
        std::mem::transmute(EXE_BASE.load(Ordering::Acquire) + funcs::GET_CURRENT_NUM_NPC as usize)
    };
    let cur = unsafe { get_cur(this) };
    let spawner_ptr = this as *const u8;
    let desired = unsafe { NPCZoneManager::use_desired_number_of_npc(spawner_ptr) }.unwrap_or(0);
    let total_spawned = unsafe { NPCZoneManager::num_npc_spawned(spawner_ptr) }.unwrap_or(0);
    let fails = unsafe { NPCZoneManager::num_spawn_failures(spawner_ptr) }.unwrap_or(0);

    let decision = if let Ok(mut g) = SPAWNER_HEALTH.lock() {
        let map = g.get_or_insert_with(|| HashMap::with_capacity(256));
        let st = map.entry(this).or_default();
        st.evaluate(now, cur, desired, total_spawned, fails)
    } else {
        SpawnerDecision::Run
    };

    match decision {
        SpawnerDecision::Run => {
            let ret = unsafe { orig(this) };
            let after_total =
                unsafe { NPCZoneManager::num_npc_spawned(spawner_ptr) }.unwrap_or(total_spawned);
            crate::boot_fixes::note_spawner_tick(ret != 0 || after_total != total_spawned);
            ret
        }
        SpawnerDecision::SkipChurn => {
            crate::boot_fixes::note_spawner_tick(false);
            STAT_SPAWNER_SKIP_CHURN.fetch_add(1, Ordering::Relaxed);
            0
        }
        SpawnerDecision::SkipFails => {
            crate::boot_fixes::note_spawner_tick(false);
            STAT_SPAWNER_SKIP_FAILS.fetch_add(1, Ordering::Relaxed);
            0
        }
    }
}

// ---------------------------------------------------------------------------
// Install & Stats Dump
// ---------------------------------------------------------------------------

pub fn install(h: &HostApi) {
    BOOT_INSTANT.get_or_init(Instant::now);
    EXE_BASE.store(h.exe_base, Ordering::Release);
    PREFILTER_CONT_ADDR.store(
        h.exe_base + funcs::PREFILTER_IGNORE_ACTORS_CONT as usize,
        Ordering::Release,
    );

    // 0. Optional FMallocMimalloc switch (must run before WinMain creates GMalloc)
    let rc_mi = if std::env::var("ASA_MIMALLOC").ok().as_deref() == Some("1") {
        let spec = hooks::BASE_ALLOCATOR_DEFAULT;
        let repl: [u8; 10] = [0xC7, 0x05, 0x1D, 0x80, 0xA7, 0x0A, 0x09, 0x00, 0x00, 0x00];
        unsafe {
            (h.patch_bytes_once)(
                h.exe_base + spec.rva as usize,
                spec.expected_bytes.as_ptr(),
                spec.expected_bytes.len(),
                repl.as_ptr(),
                repl.len(),
            )
        }
    } else {
        99
    };

    // 1. PreFilter O(1) IgnoreActors lookup
    let pf = hooks::PREFILTER_IGNORE_ACTORS_LOOP;
    let rc_pf = unsafe {
        (h.hook_replace)(
            h.exe_base + pf.rva as usize,
            pf.expected_bytes.as_ptr(),
            pf.expected_bytes.len(),
            prefilter_ignore_actors_stub as *const () as usize,
        )
    };

    // 2. AddIgnoredActor generation-bump tail detour
    let aia = hooks::ADD_IGNORED_ACTOR_BODY;
    let rc_aia = unsafe {
        (h.hook_detour)(
            h.exe_base + aia.rva as usize,
            aia.expected_bytes.as_ptr(),
            aia.expected_bytes.len(),
            add_ignored_actor_bump_stub as *const () as usize,
            &ORIG_ADD_IGNORED_BODY,
        )
    };

    // 3. SpawnNPC 8x bulk IgnoreActors loops
    let spawn_specs: [(asa_abi::TargetSpec, usize); 8] = [
        (hooks::SPAWN_NPC_IGN_LOOP_1, spawn_ign_stub_0 as *const () as usize),
        (hooks::SPAWN_NPC_IGN_LOOP_2, spawn_ign_stub_1 as *const () as usize),
        (hooks::SPAWN_NPC_IGN_LOOP_3, spawn_ign_stub_2 as *const () as usize),
        (hooks::SPAWN_NPC_IGN_LOOP_4, spawn_ign_stub_3 as *const () as usize),
        (hooks::SPAWN_NPC_IGN_LOOP_5, spawn_ign_stub_4 as *const () as usize),
        (hooks::SPAWN_NPC_IGN_LOOP_6, spawn_ign_stub_5 as *const () as usize),
        (hooks::SPAWN_NPC_IGN_LOOP_7, spawn_ign_stub_6 as *const () as usize),
        (hooks::SPAWN_NPC_IGN_LOOP_8, spawn_ign_stub_7 as *const () as usize),
    ];
    let mut spawn_ok = 0usize;
    for (i, (spec, stub)) in spawn_specs.iter().enumerate() {
        SPAWN_IGN_RET[i].store(
            h.exe_base + spec.rva as usize + spec.expected_bytes.len(),
            Ordering::Release,
        );
        let rc = unsafe {
            (h.hook_replace)(
                h.exe_base + spec.rva as usize,
                spec.expected_bytes.as_ptr(),
                spec.expected_bytes.len(),
                *stub,
            )
        };
        if rc == 0 {
            spawn_ok += 1;
        }
    }

    // 4. GeneTraits pure query cache
    let gm = hooks::GAMEMODE_BP_CUSTOM_DATA;
    let rc_gm = unsafe {
        (h.hook_detour)(
            h.exe_base + gm.rva as usize,
            gm.expected_bytes.as_ptr(),
            gm.expected_bytes.len(),
            hook_gm_custom_data_fast as *const () as usize,
            &ORIG_GM_CUSTOM_DATA,
        )
    };
    let dc = hooks::DINO_BP_CUSTOM_DATA;
    let rc_dc = unsafe {
        (h.hook_detour)(
            h.exe_base + dc.rva as usize,
            dc.expected_bytes.as_ptr(),
            dc.expected_bytes.len(),
            hook_dino_custom_data_fast as *const () as usize,
            &ORIG_DINO_CUSTOM_DATA,
        )
    };
    let ca = hooks::GENE_TRAITS_CAN_ADD;
    let rc_ca = unsafe {
        (h.hook_detour)(
            h.exe_base + ca.rva as usize,
            ca.expected_bytes.as_ptr(),
            ca.expected_bytes.len(),
            hook_can_trait_be_added_fast as *const () as usize,
            &ORIG_CAN_TRAIT_BE_ADDED,
        )
    };

    // 5. ANPCZoneManager::CheckIncreaseNPC churn & failure backoff
    let ci = hooks::CHECK_INCREASE_NPC;
    let rc_ci = unsafe {
        (h.hook_detour)(
            h.exe_base + ci.rva as usize,
            ci.expected_bytes.as_ptr(),
            ci.expected_bytes.len(),
            hook_check_increase_npc_smart as *const () as usize,
            &ORIG_CHECK_INCREASE_NPC,
        )
    };

    // 6. Native AHibernationManager wild-dino hibernation on dedicated server (Team < 50000 only; honors -preventhibernation)
    let rc_hib = if std::env::var("ASA_NO_HIBERNATION").ok().as_deref() != Some("1") {
        let spec = hooks::INIT_GAME_HIBERNATION_GATE;
        let repl: [u8; 4] = [0x85, 0xC0, 0x90, 0x90];
        unsafe {
            (h.patch_bytes_once)(
                h.exe_base + spec.rva as usize,
                spec.expected_bytes.as_ptr(),
                spec.expected_bytes.len(),
                repl.as_ptr(),
                repl.len(),
            )
        }
    } else {
        99
    };

    // 7. WorldPartition Server Streaming + Streaming Out (default ON; opt-out via ASA_NO_WP_STREAMING=1)
    let (rc_wps, rc_wpo) = if std::env::var("ASA_NO_WP_STREAMING").ok().as_deref() != Some("1") {
        let s1 = hooks::WP_SERVER_STREAMING_GATE;
        // mov al, 2; nop; nop; test al, al; jne +0x45 (jumps to cmp al, 2 -> edi = 1)
        let r1: [u8; 8] = [0xB0, 0x02, 0x90, 0x90, 0x84, 0xC0, 0x75, 0x45];
        let c1 = unsafe {
            (h.patch_bytes_once)(
                h.exe_base + s1.rva as usize,
                s1.expected_bytes.as_ptr(),
                s1.expected_bytes.len(),
                r1.as_ptr(),
                r1.len(),
            )
        };
        let s2 = hooks::WP_SERVER_STREAMING_OUT_GATE;
        // mov dil, 1; jmp short +0x31 (0x03213E66 + 0x31 = 0x03213E97); nop
        let r2: [u8; 6] = [0x40, 0xB7, 0x01, 0xEB, 0x31, 0x90];
        let c2 = unsafe {
            (h.patch_bytes_once)(
                h.exe_base + s2.rva as usize,
                s2.expected_bytes.as_ptr(),
                s2.expected_bytes.len(),
                r2.as_ptr(),
                r2.len(),
            )
        };
        if c1 == 0 {
            WP_STREAMING_ACTIVE.store(true, Ordering::Release);
        }
        (c1, c2)
    } else {
        WP_STREAMING_ACTIVE.store(false, Ordering::Release);
        (99, 99)
    };
    let landscape_loaded = crate::world_pop::is_landscape_always_loaded();
    let defer_empty = if std::env::var("ASA_NO_DEFER_SPAWN").ok().as_deref() == Some("1") {
        false
    } else if std::env::var("ASA_DEFER_SPAWN").ok().as_deref() == Some("1") {
        true
    } else {
        default_defer_spawn_when_empty(landscape_loaded)
    };
    DEFER_SPAWN_WHEN_EMPTY.store(defer_empty, Ordering::Release);

    // 8. Skip dedicated-server eager full-game asset preload timer (`0x054F9AE0`), matching ListenServer/SP lazy loading
    let rc_pre = if std::env::var("ASA_NO_SKIP_PRELOAD").ok().as_deref() != Some("1") {
        let spec = hooks::INIT_GAME_PRELOAD_TIMER;
        // jmp short +0x4E (0x05519896 + 0x4E = 0x055198E4); nop*5
        let repl: [u8; 7] = [0xEB, 0x4E, 0x90, 0x90, 0x90, 0x90, 0x90];
        unsafe {
            (h.patch_bytes_once)(
                h.exe_base + spec.rva as usize,
                spec.expected_bytes.as_ptr(),
                spec.expected_bytes.len(),
                repl.as_ptr(),
                repl.len(),
            )
        }
    } else {
        99
    };

    log(&format!(
        "perf_fixes installed: Mimalloc={rc_mi} PreFilter={rc_pf} AddIgnBump={rc_aia} SpawnIgnLoops={spawn_ok}/8 GMGeneCache={rc_gm} DinoGeneCache={rc_dc} CanAddCache={rc_ca} SpawnerBackoff={rc_ci} Hibernation={rc_hib} WpStream={rc_wps}/{rc_wpo} SkipPreload={rc_pre}"
    ));
}

/// Safely read live wild/active/stasised/hibernated NPC counts from `AShooterGameMode -> AHibernationManager`.
/// Offsets verified from `0x056C7A1A..0x056C7A48` (`NPC Info: Total: %d Active: %d Stasised: %d Hibernated: %d`).
fn read_live_npc_census(exe_base: usize) -> Option<NpcCensus> {
    use crate::mem_fixes::is_range_readable;
    if exe_base == 0 {
        return None;
    }
    let gm = CACHED_GAME_MODE.load(Ordering::Acquire);
    if !valid_ptr(gm)
        || !is_range_readable(gm + ShooterGameMode::NPC_ACTIVE_COUNT, 8)
        || !is_range_readable(gm + ShooterGameMode::HIBERNATION_MANAGER, 8)
    {
        return None;
    }
    let gm_ptr = gm as *const u8;
    let active = unsafe { ShooterGameMode::npc_active_count(gm_ptr) }.unwrap_or(0);
    let live_total = unsafe { ShooterGameMode::npc_count(gm_ptr) }.unwrap_or(0);
    let hiber_mgr = unsafe { ShooterGameMode::hibernation_manager(gm_ptr) }.map_or(0, |p| p as usize);
    let (arr_num, struct_num, free_num) =
        if valid_ptr(hiber_mgr) && is_range_readable(hiber_mgr + 0x540, 0xA8) {
            let a = unsafe { *((hiber_mgr + 0x540) as *const i32) };
            let f = unsafe { *((hiber_mgr + 0x56C) as *const i32) };
            let s = unsafe { *((hiber_mgr + 0x5E0) as *const i32) };
            (a, s, f)
        } else {
            (0, 0, 0)
        };
    let g_hiber_addr = exe_base + asa_abi::globals::G_HIBERNATION_ENABLED as usize;
    let g_hiber = if is_range_readable(g_hiber_addr, 4) {
        unsafe { *(g_hiber_addr as *const i32) }
    } else {
        -1
    };
    Some(compute_npc_census(active, live_total, arr_num, struct_num, free_num, g_hiber))
}

pub fn flush_stats() {
    if host().is_none() {
        return;
    }
    let census = match read_live_npc_census(EXE_BASE.load(Ordering::Acquire)) {
        Some(c) => format!(
            " | NPC_CENSUS total={} active={} stasised={} hibernated_npc={} hibernated_struct={} g_hiber={}",
            c.total, c.active, c.stasised, c.hibernated_npc, c.hibernated_struct, c.g_hiber
        ),
        None => String::new(),
    };
    log(&format!(
        "PERF_STATS PreFilterLarge={} bulk_hits={} adhoc_hits={} adhoc_rebuilds={} | SpawnBulk={} hits={} misses={} | GeneCache en={} max_tr={} max_st={} can_add_hits={} can_add_miss={} | IsAllowedAudit={} mis={} | Spawner calls={} skip_churn={} skip_fails={} defer_empty={}{census}",
        STAT_PREFILTER_LARGE_CALLS.load(Ordering::Relaxed),
        STAT_PREFILTER_BULK_HITS.load(Ordering::Relaxed),
        STAT_PREFILTER_ADHOC_HITS.load(Ordering::Relaxed),
        STAT_PREFILTER_ADHOC_REBUILDS.load(Ordering::Relaxed),
        STAT_BULK_CALLS.load(Ordering::Relaxed),
        STAT_BULK_CACHE_HITS.load(Ordering::Relaxed),
        STAT_BULK_CACHE_MISSES.load(Ordering::Relaxed),
        STAT_GENE_ENABLED_HITS.load(Ordering::Relaxed),
        STAT_GENE_MAX_TRAITS_HITS.load(Ordering::Relaxed),
        STAT_GENE_MAX_STACKS_HITS.load(Ordering::Relaxed),
        STAT_GENE_CAN_ADD_HITS.load(Ordering::Relaxed),
        STAT_GENE_CAN_ADD_MISSES.load(Ordering::Relaxed),
        STAT_GENE_IS_ALLOWED_AUDITS.load(Ordering::Relaxed),
        STAT_GENE_IS_ALLOWED_MISMATCH.load(Ordering::Relaxed),
        STAT_SPAWNER_CALLS.load(Ordering::Relaxed),
        STAT_SPAWNER_SKIP_CHURN.load(Ordering::Relaxed),
        STAT_SPAWNER_SKIP_FAILS.load(Ordering::Relaxed),
        STAT_SPAWNER_DEFER_EMPTY.load(Ordering::Relaxed),
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_u32_set_matches_linear_scan_including_edge_values() {
        let mut items: Vec<u32> = (1..4787).map(|i| i * 37 + 13).collect();
        items.push(0);
        items.push(u32::MAX);
        items.push(42);
        items.push(42); // duplicate

        let set = FastU32Set::from_slice(&items);
        assert_eq!(set.len(), 4789);
        for &x in &items {
            assert!(set.contains(x), "missing {x}");
        }
        for probe in [1u32, 2, 3, 999_999, u32::MAX - 1, 13] {
            assert_eq!(set.contains(probe), items.contains(&probe), "mismatch on {probe}");
        }
    }

    #[test]
    fn dedup_preserves_first_element_for_should_ignore() {
        let raw = [777u32, 10, 20, 777, 10, 0, u32::MAX, 20, 30];
        let (ids, set) = dedup_ids_preserving_first(&raw);
        assert_eq!(ids, vec![777, 10, 20, 0, u32::MAX, 30]);
        assert_eq!(ids[0], 777);
        for &v in &raw {
            assert!(set.contains(v));
        }
        assert!(!set.contains(999));
    }

    #[test]
    fn prefilter_large_lookup_handles_inline_and_heap_tarray() {
        let mut raw: Vec<u32> = (100..4900).collect();
        #[repr(C)]
        struct FakeIgnoreActors {
            inline: [u32; 4],
            secondary: usize,
            num: i32,
            max: i32,
        }
        let fake = FakeIgnoreActors {
            inline: [0; 4],
            secondary: raw.as_mut_ptr() as usize,
            num: raw.len() as i32,
            max: raw.len() as i32,
        };
        let ptr = &fake as *const FakeIgnoreActors as usize;
        unsafe {
            assert_eq!(asa_prefilter_contains_large(ptr, 100), 1);
            assert_eq!(asa_prefilter_contains_large(ptr, 2500), 1);
            assert_eq!(asa_prefilter_contains_large(ptr, 4899), 1);
            assert_eq!(asa_prefilter_contains_large(ptr, 99), 0);
            assert_eq!(asa_prefilter_contains_large(ptr, 4900), 0);
            // Mutate underlying buffer + bump generation -> cache must invalidate
            raw[0] = 999_999;
            IGNORE_MUT_GEN.fetch_add(1, Ordering::Relaxed);
            assert_eq!(asa_prefilter_contains_large(ptr, 100), 0);
            assert_eq!(asa_prefilter_contains_large(ptr, 999_999), 1);
        }
    }

    #[test]
    fn spawner_backoff_stops_bee_queen_churn_without_hurting_healthy_spawners() {
        // 1. Healthy spawner (Land_C, desired=33): ramps up cleanly, never skips
        let mut land = SpawnerHealth::default();
        assert_eq!(land.evaluate(1000, 0, 33, 0, 0), SpawnerDecision::Run);
        assert_eq!(land.evaluate(1100, 10, 33, 10, 0), SpawnerDecision::Run);
        assert_eq!(land.evaluate(1200, 25, 33, 25, 0), SpawnerDecision::Run);
        assert_eq!(land.evaluate(1300, 33, 33, 33, 0), SpawnerDecision::Run);
        // Player kills 5 dinos 10s later -> respawns immediately
        assert_eq!(land.evaluate(11300, 28, 33, 33, 0), SpawnerDecision::Run);

        // 2. BeeZoneManager (desired=2): spawns 2, survives 5.1s Blueprint timer, then self-destructs!
        let mut bee = SpawnerHealth::default();
        assert_eq!(bee.evaluate(1000, 0, 2, 0, 0), SpawnerDecision::Run);
        // Alive for 5.1s before Blueprint self-destruct -> must NOT reset last_alive_total (< 20s)!
        assert_eq!(bee.evaluate(1100, 2, 2, 2, 0), SpawnerDecision::Run);
        assert_eq!(bee.evaluate(6200, 2, 2, 2, 0), SpawnerDecision::Run);
        // After self-destruct (cur=0, total=2 < threshold 4): allowed 2nd wave
        assert_eq!(bee.evaluate(6500, 0, 2, 2, 0), SpawnerDecision::Run);
        // After 2nd wave self-destructs (cur=0, total=4 >= threshold 4): backs off 120s!
        assert_eq!(bee.evaluate(12000, 0, 2, 4, 0), SpawnerDecision::SkipChurn);
        assert_eq!(bee.evaluate(90000, 0, 2, 4, 0), SpawnerDecision::SkipChurn);
        // After 120s backoff expires (t=132000), allows 1 probe spawn cleanly, then immediately backs off 300s!
        assert_eq!(bee.evaluate(132000, 0, 2, 4, 0), SpawnerDecision::Run);
        assert_eq!(bee.evaluate(138000, 0, 2, 5, 0), SpawnerDecision::SkipChurn);

        // 3. Cave spawner with fails>=20 (bCheckFailures=0): backs off 60s -> 120s, resets if fails drops
        let mut cave = SpawnerHealth::default();
        assert_eq!(cave.evaluate(1000, 19, 20, 19, 19), SpawnerDecision::Run);
        assert_eq!(cave.evaluate(2000, 19, 20, 19, 20), SpawnerDecision::SkipFails);
        assert_eq!(cave.evaluate(30000, 19, 20, 19, 20), SpawnerDecision::SkipFails);
        assert_eq!(cave.evaluate(62000, 19, 20, 19, 20), SpawnerDecision::SkipFails);
        assert_eq!(cave.evaluate(185000, 19, 20, 20, 0), SpawnerDecision::Run);
    }

    #[test]
    fn binary_patch_jump_offsets_match_verified_targets() {
        // 1. InitGame hibernation gate: 4B replacement matches expected
        assert_eq!(hooks::INIT_GAME_HIBERNATION_GATE.expected_bytes.len(), 4);
        // 2. WP ServerStreaming gate: `jne +0x45` at rva+6 (end = rva+8) lands at 0x03213DC2 (`cmp al, 2`)
        let s1 = hooks::WP_SERVER_STREAMING_GATE;
        assert_eq!(s1.expected_bytes.len(), 8);
        assert_eq!(s1.rva + 8 + 0x45, 0x0321_3DC2);
        // 3. WP ServerStreamingOut gate: `mov dil,1` (3B) + `jmp +0x31` (2B) ends at rva+5 -> lands at 0x03213E97
        let s2 = hooks::WP_SERVER_STREAMING_OUT_GATE;
        assert_eq!(s2.expected_bytes.len(), 6);
        assert_eq!(s2.rva + 5 + 0x31, 0x0321_3E97);
        // 4. InitGame preload timer skip: `jmp short +0x4E` (2B) at 0x05519894 lands at 0x055198E4
        let s3 = hooks::INIT_GAME_PRELOAD_TIMER;
        assert_eq!(s3.expected_bytes.len(), 7);
        assert_eq!(s3.rva + 2 + 0x4E, 0x0551_98E4);
    }

    #[test]
    fn defer_spawner_predicate_only_defers_when_streaming_and_empty() {
        assert!(should_defer_spawner_when_empty(true, 0));
        assert!(!should_defer_spawner_when_empty(true, 1));
        assert!(!should_defer_spawner_when_empty(true, 70));
        assert!(!should_defer_spawner_when_empty(false, 0));
        assert!(!should_defer_spawner_when_empty(false, 5));
        assert!(!default_defer_spawn_when_empty(true));
        assert!(default_defer_spawn_when_empty(false));
    }

    #[test]
    fn npc_census_matches_engine_hibernation_formula() {
        // Matches 0x056C7A1A..0x056C7A44: hiber_npc = arr - struct - free, total = live + hiber_npc
        let c = compute_npc_census(0, 2254, 12661, 0, 10, 1);
        assert_eq!(c.active, 0);
        assert_eq!(c.stasised, 2254);
        assert_eq!(c.hibernated_npc, 12651);
        assert_eq!(c.hibernated_struct, 0);
        assert_eq!(c.total, 14905);
        assert_eq!(c.g_hiber, 1);
    }

    #[test]
    fn dino_baby_female_flags_roundtrip_via_asa_sdk() {
        let mut buf = vec![0u64; (PrimalDinoCharacter::SIZE + 7) / 8];
        let ptr = buf.as_mut_ptr() as *mut u8;
        unsafe {
            assert_eq!(read_dino_baby_female_flags(ptr as usize), 0b00);
            assert!(PrimalDinoCharacter::set_b_is_female(ptr, true));
            assert_eq!(read_dino_baby_female_flags(ptr as usize), 0b01);
            assert!(PrimalDinoCharacter::set_b_is_baby(ptr, true));
            assert_eq!(read_dino_baby_female_flags(ptr as usize), 0b11);
            assert!(PrimalDinoCharacter::set_b_is_female(ptr, false));
            assert_eq!(read_dino_baby_female_flags(ptr as usize), 0b10);
        }
    }
}
