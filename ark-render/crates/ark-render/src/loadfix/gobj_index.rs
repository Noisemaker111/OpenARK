//! Exact `GObjLoaded.AddUnique` in O(1): a shadow index of the global load list.
//!
//! `ULinkerLoad::CreateExport` adds an export it found already in memory with
//! `GObjLoaded.AddUnique(Export.Object)`: a linear `Find` over a list that grows to tens of
//! thousands of entries during a modded load (local TheIsland + 7 mods, Dec 14 2026: 172 s
//! with the stock search, 64 s without it). Stage 67 (#91) redirected that call to a plain
//! `Emplace`, which is not the same work: the object can already be in the list, and a
//! duplicate entry gets preloaded and post-loaded twice (rig loads crashed in the package
//! loader with heap corruption). This keeps AddUnique's exact answer and drops the scan.
//!
//! How the list changes (every `GObjLoaded` reference in ShooterGame.exe, scanned Dec 14 2026):
//! appends (`Emplace` / `Add` / `AddUnique` from CreateExport, Preload, ...), `Empty(0)` from
//! `EndLoad` and `FAsyncPackage::FinishObjects`, and in-place nulling of entries (PostLoadObjects
//! and PreLoadObjects null-check them). The index therefore:
//! - appends: indexes `[synced, Num)` lazily on each call (first index of each object wins,
//!   like `Find`);
//! - `Empty`: the shared `TArray<8-byte>::Empty` body is detoured and resets the index when
//!   called on `GObjLoaded` (every other array passes straight through); a shrink below
//!   `synced` also resets it;
//! - nulling: a hit is always confirmed by reading the slot; a mismatch rebuilds from the
//!   live array. A miss stays exact, because nulling never makes an object appear.
//!
//! Both detoured bodies are ICF-folded template code shared by many `TArray<T*>` types; the
//! hooks act only when `this == &GObjLoaded`.

use core::ffi::c_void;
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use game_toolkit::call::{GameFn, OrigSlot, fn_addr};
use game_toolkit::ptr::GamePtr;

use crate::ue::sym;

pub(super) const SYM_GOBJ_LOADED: &str = "?GObjLoaded@@3V?$TArray@PEAVUObject@@V?$TSizedDefaultAllocator@$0CA@@@@@A";
/// The AddUnique body CreateExport calls on GObjLoaded (ICF-folded; the PDB names it for UBeamWeaponComponent).
pub(super) const SYM_GOBJ_ADD_UNIQUE: &str = "??$AddUniqueImpl@AEBQEAVUBeamWeaponComponent@@@?$TArray@PEAVUBeamWeaponComponent@@V?$TSizedDefaultAllocator@$0CA@@@@@AEAAHAEBQEAVUBeamWeaponComponent@@@Z";
/// The plain append body the engine already uses on GObjLoaded (CreateExport, Preload).
pub(super) const SYM_GOBJ_EMPLACE: &str = "??$Emplace@PEAVAPrimalDinoAIController@@@?$TArray@PEAVAPrimalDinoAIController@@V?$TSizedDefaultAllocator@$0CA@@@@@QEAAH$$QEAPEAVAPrimalDinoAIController@@@Z";
/// The `Empty(int)` body EndLoad and FinishObjects call on GObjLoaded (ICF-folded, 8-byte elements).
const SYM_GOBJ_EMPTY: &str = "?Empty@?$TArray@U?$TWeakObjectPtr@VAPrimalDinoAIController@@UFWeakObjectPtr@@UFIndexToObject@@@@V?$TSizedDefaultAllocator@$0CA@@@@@QEAAXH@Z";

// 0016e6d0 (14B, no RIP-relative): mov [rsp+10h],rdx; mov [rsp+8],rcx; sub rsp,68h
const PROLOGUE_GOBJ_ADD_UNIQUE: &[u8] = &[0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x83, 0xec, 0x68];
// 00136670 (18B, no RIP-relative): mov [rsp+10h],edx; mov [rsp+8],rcx; sub rsp,38h; mov rax,[rsp+40h]
const PROLOGUE_GOBJ_EMPTY: &[u8] = &[
    0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x83, 0xec, 0x38, 0x48, 0x8b, 0x44, 0x24, 0x40,
];

/// `int32 TArray<T*>::AddUniqueImpl(T* const&)` / `int32 Emplace(T*&&)`: (this, &item) -> index.
type AddFn = unsafe extern "system" fn(*mut c_void, *const c_void) -> i32;
/// `void TArray<8-byte>::Empty(int32 Slack)`.
type EmptyFn = unsafe extern "system" fn(*mut c_void, i32);

static ORIG_ADD_UNIQUE: OrigSlot<AddFn> = OrigSlot::new();
static ORIG_EMPTY: OrigSlot<EmptyFn> = OrigSlot::new();
static EMPLACE: AtomicUsize = AtomicUsize::new(0);
static GOBJ: AtomicUsize = AtomicUsize::new(0);
static SHADOW: Mutex<Option<Shadow>> = Mutex::new(None);

/// Index of a growing pointer list: object -> first index it occupies.
#[derive(Default)]
pub(crate) struct Shadow {
    first: HashMap<usize, i32>,
    synced: usize,
}

impl Shadow {
    pub(crate) fn reset(&mut self) {
        self.first.clear();
        self.synced = 0;
    }

    /// `Find(item)` on the live list, read through `at(i)` for `i < len`. Same answer as a
    /// linear scan as long as the list only grows by appends between resets, and entries are
    /// only ever nulled in place.
    pub(crate) fn find(&mut self, len: usize, at: impl Fn(usize) -> usize, item: usize) -> Option<i32> {
        if len < self.synced {
            self.reset();
        }
        for _ in 0..2 {
            for i in self.synced..len {
                let v = at(i);
                if v != 0 {
                    self.first.entry(v).or_insert(i as i32);
                }
            }
            self.synced = len;
            let Some(&i) = self.first.get(&item) else { return None };
            if (i as usize) < len && at(i as usize) == item {
                return Some(i);
            }
            // That slot was nulled (or reused): rebuild from the live list once.
            self.reset();
        }
        None
    }
}

fn list_len(gobj: GamePtr<u8>) -> Option<(GamePtr<usize>, usize)> {
    let data = GamePtr::<usize>::new(gobj.read_at::<usize>(0)?)?;
    let num = gobj.read_at::<i32>(8)?;
    Some((data, usize::try_from(num).ok()?))
}

unsafe extern "system" fn add_unique_hook(this: *mut c_void, item: *const c_void) -> i32 {
    let gobj = GOBJ.load(Ordering::Acquire);
    let orig = ORIG_ADD_UNIQUE.load();
    if gobj == 0 || this as usize != gobj {
        return orig.map_or(-1, |f| unsafe { f(this, item) });
    }
    let emplace = GameFn::<AddFn>::from_addr(EMPLACE.load(Ordering::Acquire)).map(GameFn::as_fn);
    let value = GamePtr::<usize>::from_ptr(item.cast()).and_then(|p| p.read_at::<usize>(0));
    let found = match (GamePtr::<u8>::new(gobj).and_then(list_len), value, SHADOW.lock()) {
        (Some((data, len)), Some(v), Ok(mut g)) if emplace.is_some() && v != 0 => {
            let shadow = g.get_or_insert_with(Shadow::default);
            Some(shadow.find(len, |i| data.read_at::<usize>(i * 8).unwrap_or(0), v))
        }
        _ => None,
    };
    match (found, emplace) {
        (Some(Some(i)), _) => i,
        // Not in the list: append exactly as AddUnique would; the next call indexes it.
        (Some(None), Some(emplace)) => unsafe { emplace(this, item) },
        // Anything unreadable: the stock search.
        _ => orig.map_or(-1, |f| unsafe { f(this, item) }),
    }
}

unsafe extern "system" fn empty_hook(this: *mut c_void, slack: i32) {
    let gobj = GOBJ.load(Ordering::Acquire);
    if gobj != 0 && this as usize == gobj {
        if let Ok(mut g) = SHADOW.lock() {
            if let Some(s) = g.as_mut() {
                s.reset();
            }
        }
    }
    if let Some(f) = ORIG_EMPTY.load() {
        unsafe { f(this, slack) };
    }
}

/// Detours AddUnique and Empty. Both or neither: AddUnique alone would miss a reset.
pub(super) fn install() -> bool {
    let (Some(gobj), Some(add_unique), Some(emplace), Some(empty)) =
        (sym(SYM_GOBJ_LOADED), sym(SYM_GOBJ_ADD_UNIQUE), sym(SYM_GOBJ_EMPLACE), sym(SYM_GOBJ_EMPTY))
    else {
        crate::log("loadfix: GObjLoaded index symbols missing; AddUnique keeps its linear search");
        return false;
    };
    EMPLACE.store(emplace, Ordering::Release);
    GOBJ.store(gobj, Ordering::Release);
    if let Ok(mut g) = SHADOW.lock() {
        *g = Some(Shadow::default());
    }
    if unsafe { crate::host::hook_detour(empty, PROLOGUE_GOBJ_EMPTY, fn_addr(empty_hook as EmptyFn), ORIG_EMPTY.slot()) }.is_err() {
        GOBJ.store(0, Ordering::Release);
        crate::log("loadfix: TArray::Empty detour failed; AddUnique keeps its linear search");
        return false;
    }
    if unsafe { crate::host::hook_detour(add_unique, PROLOGUE_GOBJ_ADD_UNIQUE, fn_addr(add_unique_hook as AddFn), ORIG_ADD_UNIQUE.slot()) }.is_err() {
        GOBJ.store(0, Ordering::Release);
        crate::log("loadfix: AddUnique detour failed; it keeps its linear search");
        return false;
    }
    crate::log("loadfix: GObjLoaded AddUnique answers from an exact index (no linear search, no duplicates)");
    true
}

pub(super) fn on_deactivate() {
    GOBJ.store(0, Ordering::Release);
    if let Ok(mut g) = SHADOW.lock() {
        *g = None;
    }
}

#[cfg(test)]
mod tests {
    use super::Shadow;

    /// The stock answer: first index holding `item`.
    fn linear(list: &[usize], item: usize) -> Option<i32> {
        list.iter().position(|&v| v == item).map(|i| i as i32)
    }

    /// Replays a recorded-shape load: AddUnique of mostly-new and some re-found objects,
    /// plain appends from other sites, duplicates, nulling by GC, Empty at EndLoad, and
    /// addresses reused after a free. Every AddUnique must match the linear search and
    /// leave the same list.
    #[test]
    fn shadow_find_matches_linear_add_unique_on_load_shaped_sequences() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut rnd = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        for _round in 0..20 {
            let mut list: Vec<usize> = Vec::new();
            let mut shadow = Shadow::default();
            for _step in 0..20_000 {
                // A small address pool makes re-finds, duplicates and reuse common.
                let obj = 0x1000 + 0x10 * (1 + rnd(3000) as usize);
                match rnd(100) {
                    0..=59 => {
                        let want = linear(&list, obj);
                        let got = shadow.find(list.len(), |i| list[i], obj);
                        assert_eq!(got, want, "AddUnique({obj:#x}) on {} entries", list.len());
                        if got.is_none() {
                            list.push(obj);
                        }
                    }
                    60..=89 => list.push(obj), // Emplace / Add from other sites (may duplicate)
                    90..=97 => {
                        if !list.is_empty() {
                            let i = rnd(list.len() as u64) as usize;
                            list[i] = 0; // GC clears a reference in place
                        }
                    }
                    _ => {
                        list.clear(); // EndLoad / FinishObjects: GObjLoaded.Empty() (hook resets)
                        shadow.reset();
                    }
                }
            }
        }
    }

    #[test]
    fn shrink_without_the_empty_hook_still_resets() {
        let mut shadow = Shadow::default();
        let list = vec![0x10, 0x20, 0x30];
        assert_eq!(shadow.find(list.len(), |i| list[i], 0x20), Some(1));
        let list = vec![0x30];
        assert_eq!(shadow.find(list.len(), |i| list[i], 0x20), None);
        assert_eq!(shadow.find(list.len(), |i| list[i], 0x30), Some(0));
    }
}
