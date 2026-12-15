//! O(1) engram override lookup for `UPrimalEngramEntry` and `AShooterGameState`.
//!
//! Engine bug (ShooterGame.exe, ASE 4.5, verified in PDB):
//! When `AShooterGameState::OverrideEngramEntries` (or `AShooterGameMode::OverrideEngramEntries`)
//! is non-empty (e.g. hiding vanilla engrams replaced by S+ / Lethal's Reusables, ~300 entries),
//! three `UPrimalEngramEntry` accessors run a copy-paste nested loop:
//! ```cpp
//! for (int i = 0; i < PGD->EngramBlueprintEntries.Num(); ++i)   // unused `i`! (~1,200 iters)
//!     for (int j = 0; j < OverrideEngramEntries.Num(); ++j)     // (~300 iters)
//!         if (OverrideEngramEntries[j].EngramIndex == MyEngramIndex) return ...;
//! ```
//! Every visible engram misses `OverrideEngramEntries`, so ONE call to `GetRequiredLevel`,
//! `GetRequiredEngramPoints`, or `UseEngramRequirementSets` runs ~360,000 unoptimized
//! bounds-checked iterations (~3 ms). Opening the engrams tab calls `GetRequiredLevel` twice per
//! engram (2–4 s freeze), and every open frame calls them for every visible row (5–9 fps).
//!
//! `AShooterGameState::IsEngramClassHidden` likewise linearly scans `RemoveEngramBlueprintClasses`
//! and `EngramBlueprintEntries` (calling `UStruct::IsChildOf` per entry) plus `OverrideEngramEntries`.
//!
//! All four hooks preserve exact stock return values and branch order while indexing
//! `OverrideEngramEntries` once per frame into an O(1) table.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use game_toolkit::call::{GameFn, OrigSlot, fn_addr};
use game_toolkit::ptr::{DefaultUserAddr, GamePtr, Validity};
use game_toolkit::ue::{GameTArray, RawTArray};

use crate::game::field::{
    AShooterGameMode_OverrideEngramEntries, AShooterGameState_OverrideEngramEntries,
    FEngramEntryOverride_EngramHidden, FEngramEntryOverride_EngramIndex,
    FEngramEntryOverride_EngramLevelRequirement, FEngramEntryOverride_EngramPointsCost,
    FEngramEntryOverride_RemoveEngramPreReq, UEngine_GameSingleton,
    UPrimalEngramEntry_BluePrintEntry, UPrimalEngramEntry_MyEngramIndex,
    UPrimalEngramEntry_RequiredCharacterLevel, UPrimalEngramEntry_RequiredEngramPoints,
    UPrimalGameData_EngramBlueprintEntries, UPrimalGameData_RemoveEngramBlueprintClasses,
    UPrimalGlobals_PrimalGameData, UPrimalGlobals_PrimalGameDataOverride,
    UWorld_AuthorityGameMode, UWorld_GameState,
};
use crate::game::size::FEngramEntryOverride as OVERRIDE_ELEM_SIZE;

// ---------------------------------------------------------------------------
// PDB-verified symbols and Windows x64 prologues (ShooterGame.exe)
// ---------------------------------------------------------------------------
pub const SYM_ENGRAM_REQ_POINTS: &str =
    "?GetRequiredEngramPoints@UPrimalEngramEntry@@QEAAHXZ";
pub const SYM_ENGRAM_REQ_LEVEL: &str =
    "?GetRequiredLevel@UPrimalEngramEntry@@QEAAHXZ";
pub const SYM_ENGRAM_USE_REQS: &str =
    "?UseEngramRequirementSets@UPrimalEngramEntry@@QEAA_NXZ";
pub const SYM_GS_IS_ENGRAM_HIDDEN: &str =
    "?IsEngramClassHidden@AShooterGameState@@QEAA_NV?$TSubclassOf@VUPrimalItem@@@@@Z";

const SYM_GET_GAME_WORLD: &str =
    "?GetGameWorld@UShooterGameViewportClient@@SAPEAVUWorld@@XZ";
const SYM_GENGINE: &str = "?GEngine@@3PEAVUEngine@@EA";
const SYM_SHOOTER_GS_STATIC_CLASS: &str =
    "?StaticClass@AShooterGameState@@SAPEAVUClass@@XZ";
const SYM_PRIMAL_ITEM_STATIC_CLASS: &str =
    "?StaticClass@UPrimalItem@@SAPEAVUClass@@XZ";
const SYM_ENGRAM_ENTRY_STATIC_CLASS: &str =
    "?StaticClass@UPrimalEngramEntry@@SAPEAVUClass@@XZ";
const SYM_UOBJECT_ISA: &str = "?IsA@UObjectBaseUtility@@QEBA_NPEBVUClass@@@Z";
const SYM_USTR_IS_CHILD_OF: &str = "?IsChildOf@UStruct@@QEBA_NPEBV1@@Z";
const SYM_UCLASS_GET_DEFAULT_OBJ: &str = "?GetDefaultObject@UClass@@QEAAPEAVUObject@@_N@Z";

// GetRequiredEngramPoints (17B): mov [rsp+8],rcx; sub rsp,0A8h; call GetGameWorld (rel32 at 13..17)
pub const PROLOGUE_ENGRAM_REQ_POINTS: &[u8] = &[
    0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x81, 0xec, 0xa8, 0x00, 0x00, 0x00, 0xe8, 0x6f, 0x3a, 0x87,
    0x00,
];
// GetRequiredLevel (17B): mov [rsp+8],rcx; sub rsp,108h; call GetGameWorld (rel32 at 13..17)
pub const PROLOGUE_ENGRAM_REQ_LEVEL: &[u8] = &[
    0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x81, 0xec, 0x08, 0x01, 0x00, 0x00, 0xe8, 0x8f, 0x37, 0x87,
    0x00,
];
// UseEngramRequirementSets (17B): mov [rsp+8],rcx; sub rsp,0A8h; call GetGameWorld (rel32 at 13..17)
pub const PROLOGUE_ENGRAM_USE_REQS: &[u8] = &[
    0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x81, 0xec, 0xa8, 0x00, 0x00, 0x00, 0xe8, 0x8f, 0x31, 0x87,
    0x00,
];
// AShooterGameState::IsEngramClassHidden (17B, RIP-independent): mov [rsp+10h],rdx; mov [rsp+8],rcx; sub rsp,178h
pub const PROLOGUE_GS_IS_ENGRAM_HIDDEN: &[u8] = &[
    0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x81, 0xec, 0x78, 0x01, 0x00,
    0x00,
];

const MAX_OVERRIDES: usize = 100_000;
const MAX_ENGRAMS: usize = 100_000;
const DENSE_LIMIT: usize = 8192;

type ReqIntFn = unsafe extern "system" fn(*const c_void) -> i32;
type ReqBoolFn = unsafe extern "system" fn(*const c_void) -> u8;
type IsHiddenFn = unsafe extern "system" fn(*const c_void, *const c_void) -> u8;
type GetGameWorldFn = unsafe extern "system" fn() -> *const c_void;
type StaticClassFn = unsafe extern "system" fn() -> *const c_void;
type IsAFn = unsafe extern "system" fn(*const c_void, *const c_void) -> u8;
type IsChildOfFn = unsafe extern "system" fn(*const c_void, *const c_void) -> u8;
type GetDefaultObjFn = unsafe extern "system" fn(*const c_void, u8) -> *const c_void;

static REQ_POINTS_ORIG: OrigSlot<ReqIntFn> = OrigSlot::new();
static REQ_LEVEL_ORIG: OrigSlot<ReqIntFn> = OrigSlot::new();
static USE_REQS_ORIG: OrigSlot<ReqBoolFn> = OrigSlot::new();
static IS_HIDDEN_ORIG: OrigSlot<IsHiddenFn> = OrigSlot::new();

static GET_GAME_WORLD_ADDR: AtomicUsize = AtomicUsize::new(0);
static GENGINE_ADDR: AtomicUsize = AtomicUsize::new(0);
static SHOOTER_GS_STATIC_CLASS_ADDR: AtomicUsize = AtomicUsize::new(0);
static PRIMAL_ITEM_STATIC_CLASS_ADDR: AtomicUsize = AtomicUsize::new(0);
static ENGRAM_ENTRY_STATIC_CLASS_ADDR: AtomicUsize = AtomicUsize::new(0);
static UOBJECT_ISA_ADDR: AtomicUsize = AtomicUsize::new(0);
static USTR_IS_CHILD_OF_ADDR: AtomicUsize = AtomicUsize::new(0);
static UCLASS_GET_DEFAULT_OBJ_ADDR: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OverrideValues {
    hidden: bool,
    points_cost: i32,
    level_req: i32,
    remove_prereq: bool,
}

#[derive(Default)]
struct OverrideIndex {
    frame: u32,
    data: usize,
    num: i32,
    dense: Vec<Option<OverrideValues>>,
    sparse: HashMap<i32, OverrideValues>,
}

impl OverrideIndex {
    fn rebuild_from_raw<V: Validity>(&mut self, frame: u32, raw: RawTArray) -> bool {
        let Some(arr) = GameTArray::<u8, V>::from_raw(raw, MAX_OVERRIDES) else {
            return false;
        };
        let n = arr.len();
        self.frame = frame;
        self.data = raw.data;
        self.num = raw.num;
        self.dense.clear();
        self.sparse.clear();
        if n == 0 {
            return true;
        }
        let mut max_dense = 0usize;
        for i in 0..n {
            let Some(elem) = GamePtr::<u8, V>::new(raw.data.wrapping_add(i * OVERRIDE_ELEM_SIZE)) else {
                return false;
            };
            let Some(engram_idx) = elem.read_at::<i32>(FEngramEntryOverride_EngramIndex) else {
                return false;
            };
            let Some(hidden) = elem.read_at::<u8>(FEngramEntryOverride_EngramHidden) else {
                return false;
            };
            let Some(points_cost) = elem.read_at::<i32>(FEngramEntryOverride_EngramPointsCost) else {
                return false;
            };
            let Some(level_req) = elem.read_at::<i32>(FEngramEntryOverride_EngramLevelRequirement) else {
                return false;
            };
            let Some(remove_prereq) = elem.read_at::<u8>(FEngramEntryOverride_RemoveEngramPreReq) else {
                return false;
            };
            let val = OverrideValues {
                hidden: hidden != 0,
                points_cost,
                level_req,
                remove_prereq: remove_prereq != 0,
            };
            if let Ok(u) = usize::try_from(engram_idx) {
                if u < DENSE_LIMIT {
                    if u >= max_dense {
                        max_dense = u + 1;
                    }
                    if self.dense.len() < max_dense {
                        self.dense.resize(max_dense, None);
                    }
                    // First match wins, identical to stock linear scan `for (j = 0; j < num; ++j)`.
                    if self.dense[u].is_none() {
                        self.dense[u] = Some(val);
                    }
                    continue;
                }
            }
            self.sparse.entry(engram_idx).or_insert(val);
        }
        true
    }

    #[inline]
    fn lookup(&self, engram_idx: i32) -> Option<OverrideValues> {
        if let Ok(u) = usize::try_from(engram_idx) {
            if let Some(&slot) = self.dense.get(u) {
                return slot;
            }
        }
        self.sparse.get(&engram_idx).copied()
    }
}

#[derive(Default)]
struct HiddenIndex {
    frame: u32,
    pgd: usize,
    remove_data: usize,
    remove_num: i32,
    entries_data: usize,
    entries_num: i32,
    removed_items: HashSet<usize>,
    /// First `EngramBlueprintEntries` index whose `BluePrintEntry` resolves to a given `UPrimalItem` class.
    first_index_by_item: HashMap<usize, i32>,
}

static OVERRIDE_STATE: Mutex<Option<OverrideIndex>> = Mutex::new(None);
static HIDDEN_STATE: Mutex<Option<HiddenIndex>> = Mutex::new(None);

#[inline]
fn game_world() -> Option<GamePtr<c_void>> {
    let f = GameFn::<GetGameWorldFn>::from_addr(GET_GAME_WORLD_ADDR.load(Ordering::Relaxed))?;
    GamePtr::from_ptr(unsafe { f.as_fn()() })
}

#[inline]
fn active_primal_game_data() -> Option<GamePtr<c_void>> {
    let gengine_slot = GamePtr::<usize>::new(GENGINE_ADDR.load(Ordering::Relaxed))?;
    let engine = GamePtr::<c_void>::new(gengine_slot.read_at::<usize>(0)?)?;
    let globals = GamePtr::<c_void>::new(engine.read_at::<usize>(UEngine_GameSingleton)?)?;
    let over = globals.read_at::<usize>(UPrimalGlobals_PrimalGameDataOverride)?;
    if let Some(p) = GamePtr::<c_void>::new(over) {
        return Some(p);
    }
    GamePtr::<c_void>::new(globals.read_at::<usize>(UPrimalGlobals_PrimalGameData)?)
}

#[inline]
fn pgd_has_engrams() -> Option<bool> {
    let pgd = active_primal_game_data()?;
    let raw = pgd.read_at::<RawTArray>(UPrimalGameData_EngramBlueprintEntries)?;
    Some(raw.num > 0)
}

#[inline]
fn lookup_override_cached(raw: RawTArray, engram_idx: i32) -> Option<Option<OverrideValues>> {
    if raw.num == 0 {
        return Some(None);
    }
    if raw.num < 0 || raw.num > raw.max || raw.num as usize > MAX_OVERRIDES {
        return None;
    }
    let frame = crate::ue::gframe_counter();
    let Ok(mut guard) = OVERRIDE_STATE.lock() else {
        return None;
    };
    let idx = guard.get_or_insert_with(OverrideIndex::default);
    if frame == 0 || idx.frame != frame || idx.data != raw.data || idx.num != raw.num {
        if !idx.rebuild_from_raw::<DefaultUserAddr>(frame, raw) {
            idx.num = -1;
            return None;
        }
    }
    Some(idx.lookup(engram_idx))
}

#[inline]
fn read_override_array(owner: GamePtr<c_void>, off: usize) -> Option<RawTArray> {
    owner.read_at::<RawTArray>(off)
}

unsafe extern "system" fn fast_get_required_engram_points(entry: *const c_void) -> i32 {
    let Some(entry_ptr) = GamePtr::<c_void>::from_ptr(entry) else {
        return REQ_POINTS_ORIG.load().map_or(0, |f| unsafe { f(entry) });
    };
    let Some(default_pts) = entry_ptr.read_at::<i32>(UPrimalEngramEntry_RequiredEngramPoints) else {
        return REQ_POINTS_ORIG.load().map_or(0, |f| unsafe { f(entry) });
    };
    let Some(world) = game_world() else {
        return default_pts;
    };
    let Some(gs_addr) = world.read_at::<usize>(UWorld_GameState) else {
        return default_pts;
    };
    let Some(gs) = GamePtr::<c_void>::new(gs_addr) else {
        return default_pts;
    };
    let Some(raw) = read_override_array(gs, AShooterGameState_OverrideEngramEntries) else {
        return default_pts;
    };
    if raw.num == 0 {
        return default_pts;
    }
    if pgd_has_engrams() != Some(true) {
        return default_pts;
    }
    let Some(my_idx) = entry_ptr.read_at::<i32>(UPrimalEngramEntry_MyEngramIndex) else {
        return REQ_POINTS_ORIG.load().map_or(default_pts, |f| unsafe { f(entry) });
    };
    match lookup_override_cached(raw, my_idx) {
        Some(Some(ov)) => ov.points_cost,
        Some(None) => default_pts,
        None => REQ_POINTS_ORIG.load().map_or(default_pts, |f| unsafe { f(entry) }),
    }
}

unsafe extern "system" fn fast_get_required_level(entry: *const c_void) -> i32 {
    let Some(entry_ptr) = GamePtr::<c_void>::from_ptr(entry) else {
        return REQ_LEVEL_ORIG.load().map_or(0, |f| unsafe { f(entry) });
    };
    let Some(default_lvl) = entry_ptr.read_at::<i32>(UPrimalEngramEntry_RequiredCharacterLevel) else {
        return REQ_LEVEL_ORIG.load().map_or(0, |f| unsafe { f(entry) });
    };
    let Some(world) = game_world() else {
        return default_lvl;
    };
    // Exact stock branch order: if AuthorityGameMode is non-null, inspect only GameMode's
    // OverrideEngramEntries (never fall through to GameState).
    let raw = if let Some(gm_addr) = world.read_at::<usize>(UWorld_AuthorityGameMode) {
        if let Some(gm) = GamePtr::<c_void>::new(gm_addr) {
            let Some(r) = read_override_array(gm, AShooterGameMode_OverrideEngramEntries) else {
                return default_lvl;
            };
            r
        } else if let Some(gs) = world.read_at::<usize>(UWorld_GameState).and_then(GamePtr::<c_void>::new) {
            let Some(r) = read_override_array(gs, AShooterGameState_OverrideEngramEntries) else {
                return default_lvl;
            };
            r
        } else {
            return default_lvl;
        }
    } else {
        return default_lvl;
    };
    if raw.num == 0 {
        return default_lvl;
    }
    if pgd_has_engrams() != Some(true) {
        return default_lvl;
    }
    let Some(my_idx) = entry_ptr.read_at::<i32>(UPrimalEngramEntry_MyEngramIndex) else {
        return REQ_LEVEL_ORIG.load().map_or(default_lvl, |f| unsafe { f(entry) });
    };
    match lookup_override_cached(raw, my_idx) {
        Some(Some(ov)) => ov.level_req,
        Some(None) => default_lvl,
        None => REQ_LEVEL_ORIG.load().map_or(default_lvl, |f| unsafe { f(entry) }),
    }
}

unsafe extern "system" fn fast_use_engram_requirement_sets(entry: *const c_void) -> u8 {
    let Some(entry_ptr) = GamePtr::<c_void>::from_ptr(entry) else {
        return USE_REQS_ORIG.load().map_or(1, |f| unsafe { f(entry) });
    };
    let Some(world) = game_world() else {
        return 1;
    };
    let Some(gs) = world.read_at::<usize>(UWorld_GameState).and_then(GamePtr::<c_void>::new) else {
        return 1;
    };
    let (Some(gs_cls_fn), Some(isa_fn)) = (
        GameFn::<StaticClassFn>::from_addr(SHOOTER_GS_STATIC_CLASS_ADDR.load(Ordering::Relaxed)),
        GameFn::<IsAFn>::from_addr(UOBJECT_ISA_ADDR.load(Ordering::Relaxed)),
    ) else {
        return USE_REQS_ORIG.load().map_or(1, |f| unsafe { f(entry) });
    };
    let gs_cls = unsafe { gs_cls_fn.as_fn()() };
    if unsafe { isa_fn.as_fn()(gs.as_ptr(), gs_cls) } == 0 {
        return 1;
    }
    let Some(raw) = read_override_array(gs, AShooterGameState_OverrideEngramEntries) else {
        return 1;
    };
    if raw.num == 0 {
        return 1;
    }
    if pgd_has_engrams() != Some(true) {
        return 1;
    }
    let Some(my_idx) = entry_ptr.read_at::<i32>(UPrimalEngramEntry_MyEngramIndex) else {
        return USE_REQS_ORIG.load().map_or(1, |f| unsafe { f(entry) });
    };
    match lookup_override_cached(raw, my_idx) {
        Some(Some(ov)) => u8::from(!ov.remove_prereq),
        Some(None) => 1,
        None => USE_REQS_ORIG.load().map_or(1, |f| unsafe { f(entry) }),
    }
}

#[inline]
fn validate_subclass(
    cls: usize,
    base_cls: *const c_void,
    is_child_of: GameFn<IsChildOfFn>,
) -> usize {
    let Some(p) = GamePtr::<c_void>::new(cls) else {
        return 0;
    };
    if unsafe { is_child_of.as_fn()(p.as_ptr(), base_cls) } != 0 {
        cls
    } else {
        0
    }
}

unsafe extern "system" fn fast_gs_is_engram_class_hidden(
    gs_raw: *const c_void,
    item_class: *const c_void,
) -> u8 {
    let fallback = || IS_HIDDEN_ORIG.load().map_or(0, |f| unsafe { f(gs_raw, item_class) });
    let Some(gs) = GamePtr::<c_void>::from_ptr(gs_raw) else {
        return fallback();
    };
    let Some(pgd) = active_primal_game_data() else {
        return fallback();
    };
    let Some(remove_raw) = pgd.read_at::<RawTArray>(UPrimalGameData_RemoveEngramBlueprintClasses) else {
        return fallback();
    };
    let Some(ov_raw) = read_override_array(gs, AShooterGameState_OverrideEngramEntries) else {
        return fallback();
    };
    // Common fast path: neither RemoveEngramBlueprintClasses nor OverrideEngramEntries has items.
    if remove_raw.num == 0 && ov_raw.num == 0 {
        return 0;
    }
    let Some(entries_raw) = pgd.read_at::<RawTArray>(UPrimalGameData_EngramBlueprintEntries) else {
        return fallback();
    };
    let (Some(item_cls_fn), Some(entry_cls_fn), Some(is_child_fn), Some(cdo_fn)) = (
        GameFn::<StaticClassFn>::from_addr(PRIMAL_ITEM_STATIC_CLASS_ADDR.load(Ordering::Relaxed)),
        GameFn::<StaticClassFn>::from_addr(ENGRAM_ENTRY_STATIC_CLASS_ADDR.load(Ordering::Relaxed)),
        GameFn::<IsChildOfFn>::from_addr(USTR_IS_CHILD_OF_ADDR.load(Ordering::Relaxed)),
        GameFn::<GetDefaultObjFn>::from_addr(UCLASS_GET_DEFAULT_OBJ_ADDR.load(Ordering::Relaxed)),
    ) else {
        return fallback();
    };
    let item_static = unsafe { item_cls_fn.as_fn()() };
    let entry_static = unsafe { entry_cls_fn.as_fn()() };
    let key = validate_subclass(item_class as usize, item_static, is_child_fn);

    let frame = crate::ue::gframe_counter();
    let (is_removed, first_idx) = {
        let Ok(mut guard) = HIDDEN_STATE.lock() else {
            return fallback();
        };
        let cache = guard.get_or_insert_with(HiddenIndex::default);
        let stale = frame == 0
            || cache.frame != frame
            || cache.pgd != pgd.addr()
            || cache.remove_data != remove_raw.data
            || cache.remove_num != remove_raw.num
            || cache.entries_data != entries_raw.data
            || cache.entries_num != entries_raw.num;
        if stale {
            let Some(remove_arr) = GameTArray::<usize>::from_raw(remove_raw, MAX_ENGRAMS) else {
                return fallback();
            };
            let Some(entries_arr) = GameTArray::<usize>::from_raw(entries_raw, MAX_ENGRAMS) else {
                return fallback();
            };
            cache.frame = frame;
            cache.pgd = pgd.addr();
            cache.remove_data = remove_raw.data;
            cache.remove_num = remove_raw.num;
            cache.entries_data = entries_raw.data;
            cache.entries_num = entries_raw.num;
            cache.removed_items.clear();
            cache.first_index_by_item.clear();

            for i in 0..remove_arr.len() {
                let Some(cls_addr) = remove_arr.get(i) else { continue };
                let valid_entry_cls = validate_subclass(cls_addr, entry_static, is_child_fn);
                let Some(valid_p) = GamePtr::<c_void>::new(valid_entry_cls) else { continue };
                let cdo = unsafe { cdo_fn.as_fn()(valid_p.as_ptr(), 1) };
                let Some(cdo_ptr) = GamePtr::<c_void>::from_ptr(cdo) else { continue };
                let bp = cdo_ptr.read_at::<usize>(UPrimalEngramEntry_BluePrintEntry).unwrap_or(0);
                let valid_bp = validate_subclass(bp, item_static, is_child_fn);
                cache.removed_items.insert(valid_bp);
            }

            if ov_raw.num > 0 {
                cache.first_index_by_item.reserve(entries_arr.len());
                for i in 0..entries_arr.len() {
                    let Some(cdo_addr) = entries_arr.get(i) else { continue };
                    let Some(cdo_ptr) = GamePtr::<c_void>::new(cdo_addr) else { continue };
                    let bp = cdo_ptr.read_at::<usize>(UPrimalEngramEntry_BluePrintEntry).unwrap_or(0);
                    let valid_bp = validate_subclass(bp, item_static, is_child_fn);
                    cache.first_index_by_item.entry(valid_bp).or_insert(i as i32);
                }
            }
        }
        (cache.removed_items.contains(&key), cache.first_index_by_item.get(&key).copied())
    };

    if is_removed {
        return 1;
    }
    if ov_raw.num == 0 {
        return 0;
    }
    let Some(idx) = first_idx else {
        return 0;
    };
    match lookup_override_cached(ov_raw, idx) {
        Some(Some(ov)) => u8::from(ov.hidden),
        Some(None) => 0,
        None => fallback(),
    }
}

pub(super) fn install(at: &impl Fn(&str) -> Option<usize>) {
    let (
        Some(get_world),
        Some(gengine),
        Some(gs_cls),
        Some(item_cls),
        Some(entry_cls),
        Some(isa),
        Some(is_child),
        Some(get_cdo),
    ) = (
        at(SYM_GET_GAME_WORLD),
        at(SYM_GENGINE),
        at(SYM_SHOOTER_GS_STATIC_CLASS),
        at(SYM_PRIMAL_ITEM_STATIC_CLASS),
        at(SYM_ENGRAM_ENTRY_STATIC_CLASS),
        at(SYM_UOBJECT_ISA),
        at(SYM_USTR_IS_CHILD_OF),
        at(SYM_UCLASS_GET_DEFAULT_OBJ),
    ) else {
        crate::log("cpufix/engrams: required UE4 helper symbol missing, skipping");
        return;
    };

    GET_GAME_WORLD_ADDR.store(get_world, Ordering::Relaxed);
    GENGINE_ADDR.store(gengine, Ordering::Relaxed);
    SHOOTER_GS_STATIC_CLASS_ADDR.store(gs_cls, Ordering::Relaxed);
    PRIMAL_ITEM_STATIC_CLASS_ADDR.store(item_cls, Ordering::Relaxed);
    ENGRAM_ENTRY_STATIC_CLASS_ADDR.store(entry_cls, Ordering::Relaxed);
    UOBJECT_ISA_ADDR.store(isa, Ordering::Relaxed);
    USTR_IS_CHILD_OF_ADDR.store(is_child, Ordering::Relaxed);
    UCLASS_GET_DEFAULT_OBJ_ADDR.store(get_cdo, Ordering::Relaxed);

    let mut installed = 0usize;
    if let Some(addr) = at(SYM_ENGRAM_REQ_POINTS) {
        if unsafe {
            crate::host::hook_detour_rip(
                addr,
                PROLOGUE_ENGRAM_REQ_POINTS,
                13,
                17,
                fn_addr(fast_get_required_engram_points as ReqIntFn),
                REQ_POINTS_ORIG.slot(),
            )
        }
        .is_ok()
        {
            installed += 1;
        }
    }
    if let Some(addr) = at(SYM_ENGRAM_REQ_LEVEL) {
        if unsafe {
            crate::host::hook_detour_rip(
                addr,
                PROLOGUE_ENGRAM_REQ_LEVEL,
                13,
                17,
                fn_addr(fast_get_required_level as ReqIntFn),
                REQ_LEVEL_ORIG.slot(),
            )
        }
        .is_ok()
        {
            installed += 1;
        }
    }
    if let Some(addr) = at(SYM_ENGRAM_USE_REQS) {
        if unsafe {
            crate::host::hook_detour_rip(
                addr,
                PROLOGUE_ENGRAM_USE_REQS,
                13,
                17,
                fn_addr(fast_use_engram_requirement_sets as ReqBoolFn),
                USE_REQS_ORIG.slot(),
            )
        }
        .is_ok()
        {
            installed += 1;
        }
    }
    if let Some(addr) = at(SYM_GS_IS_ENGRAM_HIDDEN) {
        if unsafe {
            crate::host::hook_detour(
                addr,
                PROLOGUE_GS_IS_ENGRAM_HIDDEN,
                fn_addr(fast_gs_is_engram_class_hidden as IsHiddenFn),
                IS_HIDDEN_ORIG.slot(),
            )
        }
        .is_ok()
        {
            installed += 1;
        }
    }
    crate::log(&format!(
        "cpufix/engrams: O(1) OverrideEngramEntries lookup active ({installed}/4 hooks)"
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use game_toolkit::ptr::AnyAddr;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct FakeOverride {
        raw: [u8; OVERRIDE_ELEM_SIZE],
    }

    impl FakeOverride {
        fn new(idx: i32, hidden: bool, pts: i32, lvl: i32, rem: bool) -> Self {
            let mut raw = [0u8; OVERRIDE_ELEM_SIZE];
            raw[FEngramEntryOverride_EngramIndex..FEngramEntryOverride_EngramIndex + 4]
                .copy_from_slice(&idx.to_le_bytes());
            raw[FEngramEntryOverride_EngramHidden] = u8::from(hidden);
            raw[FEngramEntryOverride_EngramPointsCost..FEngramEntryOverride_EngramPointsCost + 4]
                .copy_from_slice(&pts.to_le_bytes());
            raw[FEngramEntryOverride_EngramLevelRequirement
                ..FEngramEntryOverride_EngramLevelRequirement + 4]
                .copy_from_slice(&lvl.to_le_bytes());
            raw[FEngramEntryOverride_RemoveEngramPreReq] = u8::from(rem);
            Self { raw }
        }
    }

    #[test]
    fn override_index_matches_stock_first_match_and_sparse_indices() {
        let items = [
            FakeOverride::new(42, true, 10, 5, true),
            // Duplicate EngramIndex: stock linear scan returns the FIRST entry.
            FakeOverride::new(42, false, 99, 80, false),
            // Negative and > DENSE_LIMIT indices go into sparse fallback.
            FakeOverride::new(-3, true, 7, 12, false),
            FakeOverride::new(10_000, false, 25, 60, true),
        ];
        let raw = RawTArray {
            data: items.as_ptr() as usize,
            num: items.len() as i32,
            max: items.len() as i32,
        };
        let mut idx = OverrideIndex::default();
        assert!(idx.rebuild_from_raw::<AnyAddr>(1, raw));

        assert_eq!(
            idx.lookup(42),
            Some(OverrideValues { hidden: true, points_cost: 10, level_req: 5, remove_prereq: true })
        );
        assert_eq!(
            idx.lookup(-3),
            Some(OverrideValues { hidden: true, points_cost: 7, level_req: 12, remove_prereq: false })
        );
        assert_eq!(
            idx.lookup(10_000),
            Some(OverrideValues { hidden: false, points_cost: 25, level_req: 60, remove_prereq: true })
        );
        assert_eq!(idx.lookup(0), None);
        assert_eq!(idx.lookup(41), None);
        assert_eq!(idx.lookup(9999), None);
    }

    #[test]
    fn override_index_rejects_corrupt_tarray_headers() {
        let mut idx = OverrideIndex::default();
        assert!(!idx.rebuild_from_raw::<AnyAddr>(1, RawTArray { data: 0, num: -1, max: 10 }));
        assert!(!idx.rebuild_from_raw::<AnyAddr>(1, RawTArray { data: 0x1000, num: 20, max: 10 }));
        assert!(!idx.rebuild_from_raw::<AnyAddr>(1, RawTArray { data: 0, num: 1, max: 1 }));
        assert!(idx.rebuild_from_raw::<AnyAddr>(1, RawTArray { data: 0, num: 0, max: 0 }));
        assert_eq!(idx.lookup(0), None);
    }
}
