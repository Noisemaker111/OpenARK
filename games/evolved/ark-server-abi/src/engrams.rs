//! Live engram hiding on a running server: the in-memory twin of Game.ini
//! `OverrideNamedEngramEntries=(EngramClassName="...",EngramHidden=true)`.
//!
//! Engine truth (ShooterGame.pdb, ASE 4.5):
//! - `AShooterGameState::IsEngramClassHidden` (`010501c0`) matches `FEngramEntryOverride::EngramIndex`
//!   (+0x10) against the engram's position in `UPrimalGameData::EngramBlueprintEntries` and returns
//!   `EngramHidden` (+0x14). The engram list, crafting lists and the server unlock path all ask it.
//! - Game.ini entries are zero-initialised apart from the name (`FEngramEntryOverride` ctor `00f63f90`
//!   only builds the FString), then `AShooterGameMode::InitGame` resolves the index. Live entries
//!   are written the same way, with an empty name: nothing reads the name after `InitGame`.
//! - `AShooterGameState::OverrideEngramEntries` replicates `COND_InitialOnly`
//!   (`GetLifetimeReplicatedProps`, condition 1). Players who join or reconnect after a change get
//!   it; players already connected keep their copy until they reconnect.
//! - `UPrimalEngramEntry::ClearHiddenEngramRequirements` runs once from
//!   `AShooterGameState::InitializedGameState` (server boot, client join) and drops hidden engrams
//!   from every engram's `EngramRequirementSets`. A live hide repeats that on the server, so S+
//!   engrams that list a now-hidden vanilla engram as a prerequisite stay unlockable.

/// Keeps the entries `keep` accepts, in order, at the front of `items`; returns how many stayed.
pub fn compact_retain(items: &mut [usize], keep: impl Fn(usize) -> bool) -> usize {
    let mut w = 0;
    for r in 0..items.len() {
        if keep(items[r]) {
            items[w] = items[r];
            w += 1;
        }
    }
    w
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct HideReport {
    /// Names found in `EngramBlueprintEntries`.
    pub resolved: usize,
    /// Names not loaded on this map (mod not active, typo).
    pub missing: usize,
    /// Entries newly hidden (appended or flipped to hidden).
    pub hidden: usize,
    /// Entries that were already hidden (Game.ini at boot or an earlier live apply).
    pub already: usize,
    /// Entries flipped back to visible.
    pub unhidden: usize,
    /// Prerequisite links to hidden engrams removed from other engrams.
    pub prereqs_cleared: usize,
}

#[cfg(target_os = "linux")]
pub use runtime::apply_hidden_engrams;

#[cfg(target_os = "linux")]
mod runtime {
    use super::{HideReport, compact_retain};
    use crate::offsets::{FMEMORY_REALLOC, FMEMORY_REALLOC_PROLOGUE, prologue_ok};
    use crate::reflect;
    use crate::ue::{TArray, is_valid_uobj, read_tarray};
    use crate::world::active_primal_game_data;
    use std::collections::{HashMap, HashSet};

    /// Engram CDOs in engine index order (`UPrimalGameData::EngramBlueprintEntries`).
    fn engram_entries(pgd: usize) -> Option<Vec<usize>> {
        let off = reflect::offset(pgd, "EngramBlueprintEntries")?;
        let (data, num) = unsafe { read_tarray(pgd + off) };
        if data.is_null() {
            return None;
        }
        let ptrs = data.cast::<usize>();
        Some((0..num).map(|i| unsafe { *ptrs.add(i) }).collect())
    }

    /// Grows a `TArray` of `elem`-byte structs by `count` zeroed elements; returns the first new index.
    unsafe fn append_zeroed(arr: *mut TArray<u8>, elem: usize, count: usize) -> Option<usize> {
        let (data, num, max) = unsafe { ((*arr).data, (*arr).num, (*arr).max) };
        if num < 0 || max < num || num > 100_000 {
            return None;
        }
        let first = num as usize;
        let need = first + count;
        let data = if data.is_null() || need > max as usize {
            let new_max = need.next_power_of_two().max(16);
            let realloc: extern "C" fn(*mut u8, usize, u32) -> *mut u8 = unsafe { std::mem::transmute(FMEMORY_REALLOC) };
            let p = realloc(data, new_max * elem, 0);
            if p.is_null() {
                return None;
            }
            unsafe {
                (*arr).data = p;
                (*arr).max = new_max as i32;
            }
            p
        } else {
            data
        };
        unsafe {
            std::ptr::write_bytes(data.add(first * elem), 0, count * elem);
            (*arr).num = need as i32;
        }
        Some(first)
    }

    /// Hides `hide` and un-hides `unhide` (engram class names, `EngramEntry_*_C`, any case) in
    /// `AShooterGameState::OverrideEngramEntries`, then drops hidden engrams from every engram's
    /// prerequisites like `ClearHiddenEngramRequirements` does at boot.
    ///
    /// # Safety
    /// Game thread only; `gs` must be the live `AShooterGameState`.
    pub unsafe fn apply_hidden_engrams(gs: usize, hide: &[String], unhide: &[String]) -> Result<HideReport, String> {
        if !unsafe { is_valid_uobj(gs) } {
            return Err("no game state".into());
        }
        if !unsafe { prologue_ok(FMEMORY_REALLOC, FMEMORY_REALLOC_PROLOGUE) } {
            return Err("FMemory::Realloc prologue mismatch".into());
        }
        let pgd = active_primal_game_data();
        let cdos = engram_entries(pgd).ok_or("PrimalGameData.EngramBlueprintEntries unreadable")?;
        let mut by_name: HashMap<String, i32> = HashMap::with_capacity(cdos.len());
        for (i, &cdo) in cdos.iter().enumerate() {
            if unsafe { is_valid_uobj(cdo) } {
                by_name.insert(reflect::class_name(cdo).to_ascii_lowercase(), i as i32);
            }
        }

        let (arr_off, elem, ustruct) =
            reflect::struct_array_info(gs, "OverrideEngramEntries").ok_or("GameState.OverrideEngramEntries not reflected")?;
        let idx_off = reflect::struct_field_offset(ustruct, "EngramIndex").ok_or("EngramIndex not reflected")?;
        let (hid_off, hid_mask) = reflect::struct_bool_spec(ustruct, "EngramHidden").ok_or("EngramHidden not reflected")?;
        if elem < 0x18 || idx_off + 4 > elem || hid_off >= elem {
            return Err(format!("FEngramEntryOverride layout unexpected (size {elem:#x})"));
        }
        let arr = (gs + arr_off) as *mut TArray<u8>;
        let entry = |i: usize| unsafe { (*arr).data.add(i * elem) };
        let len = || unsafe { (*arr).num.max(0) as usize };

        let mut rep = HideReport::default();
        let mut slot_of: HashMap<i32, usize> = HashMap::new();
        for i in 0..len() {
            slot_of.entry(unsafe { *(entry(i).add(idx_off) as *const i32) }).or_insert(i);
        }
        let set_hidden = |i: usize, on: bool| unsafe {
            let b = entry(i).add(hid_off);
            *b = if on { *b | hid_mask } else { *b & !hid_mask };
        };
        let is_hidden = |i: usize| unsafe { (*entry(i).add(hid_off) & hid_mask) != 0 };

        let mut to_append: Vec<i32> = Vec::new();
        for name in hide {
            let Some(&idx) = by_name.get(&name.to_ascii_lowercase()) else {
                rep.missing += 1;
                continue;
            };
            rep.resolved += 1;
            match slot_of.get(&idx) {
                Some(&i) if is_hidden(i) => rep.already += 1,
                Some(&i) => {
                    set_hidden(i, true);
                    rep.hidden += 1;
                }
                None if !to_append.contains(&idx) => to_append.push(idx),
                None => {}
            }
        }
        if !to_append.is_empty() {
            let first = unsafe { append_zeroed(arr, elem, to_append.len()) }.ok_or("could not grow OverrideEngramEntries")?;
            for (k, &idx) in to_append.iter().enumerate() {
                unsafe { *(entry(first + k).add(idx_off) as *mut i32) = idx };
                set_hidden(first + k, true);
                rep.hidden += 1;
            }
        }
        for name in unhide {
            if let Some(&i) = by_name.get(&name.to_ascii_lowercase()).and_then(|idx| slot_of.get(idx)) {
                if is_hidden(i) {
                    set_hidden(i, false);
                    rep.unhidden += 1;
                }
            }
        }

        // Same pass ClearHiddenEngramRequirements makes at boot, over every hidden engram.
        let hidden_classes: HashSet<usize> = (0..len())
            .filter(|&i| is_hidden(i))
            .filter_map(|i| cdos.get(unsafe { *(entry(i).add(idx_off) as *const i32) } as usize))
            .map(|&cdo| reflect::obj_class(cdo))
            .filter(|&c| c != 0)
            .collect();
        if hidden_classes.is_empty() {
            return Ok(rep);
        }
        for &cdo in &cdos {
            if !unsafe { is_valid_uobj(cdo) } {
                continue;
            }
            let Some((sets_off, set_elem, set_struct)) = reflect::struct_array_info(cdo, "EngramRequirementSets") else {
                continue;
            };
            let Some(inner_off) = reflect::struct_field_offset(set_struct, "EngramEntries") else { continue };
            let (sets, nsets) = unsafe { read_tarray(cdo + sets_off) };
            for s in 0..nsets {
                let inner = unsafe { sets.add(s * set_elem + inner_off) } as *mut TArray<usize>;
                let (data, num) = unsafe { ((*inner).data, (*inner).num) };
                if data.is_null() || num <= 0 || num > 4096 {
                    continue;
                }
                let items = unsafe { std::slice::from_raw_parts_mut(data, num as usize) };
                let kept = compact_retain(items, |c| !hidden_classes.contains(&c));
                if kept < items.len() {
                    rep.prereqs_cleared += items.len() - kept;
                    unsafe { (*inner).num = kept as i32 };
                }
            }
        }
        Ok(rep)
    }

    /// Makes `obj.OverrideEngramEntries` (the `AShooterGameMode`'s, which the server's
    /// `UPrimalEngramEntry::GetRequiredLevel`/`GetRequiredEngramPoints` read, or the
    /// `AShooterGameState`'s, which `IsEngramClassHidden` and clients read) hold one entry for
    /// `engram` (`EngramEntry_*_C`) with exactly `hidden`, `points` and `level`, appending it when
    /// missing. Both getters return an entry's cost and level unconditionally once one matches the
    /// engram's index, so an entry that only hid the engram (cost 0, level 0) must get both set
    /// before it is un-hidden. Returns whether anything changed.
    ///
    /// # Safety
    /// Game thread only; `obj` must be the live game mode or game state.
    pub unsafe fn set_engram_override(obj: usize, engram: &str, hidden: bool, points: i32, level: i32) -> Result<bool, String> {
        if !unsafe { is_valid_uobj(obj) } {
            return Err("no game mode/state".into());
        }
        if !unsafe { prologue_ok(FMEMORY_REALLOC, FMEMORY_REALLOC_PROLOGUE) } {
            return Err("FMemory::Realloc prologue mismatch".into());
        }
        let pgd = active_primal_game_data();
        let cdos = engram_entries(pgd).ok_or("PrimalGameData.EngramBlueprintEntries unreadable")?;
        let want = engram.to_ascii_lowercase();
        let idx = cdos
            .iter()
            .position(|&c| unsafe { is_valid_uobj(c) } && reflect::class_name(c).to_ascii_lowercase() == want)
            .ok_or_else(|| format!("{engram} is not loaded on this map"))? as i32;
        let (arr_off, elem, ustruct) =
            reflect::struct_array_info(obj, "OverrideEngramEntries").ok_or("OverrideEngramEntries not reflected")?;
        let idx_off = reflect::struct_field_offset(ustruct, "EngramIndex").ok_or("EngramIndex not reflected")?;
        let (hid_off, hid_mask) = reflect::struct_bool_spec(ustruct, "EngramHidden").ok_or("EngramHidden not reflected")?;
        let pts_off = reflect::struct_field_offset(ustruct, "EngramPointsCost").ok_or("EngramPointsCost not reflected")?;
        let lvl_off = reflect::struct_field_offset(ustruct, "EngramLevelRequirement").ok_or("EngramLevelRequirement not reflected")?;
        if [idx_off, pts_off, lvl_off].iter().any(|&o| o + 4 > elem) || hid_off >= elem {
            return Err(format!("FEngramEntryOverride layout unexpected (size {elem:#x})"));
        }
        let arr = (obj + arr_off) as *mut TArray<u8>;
        let num = unsafe { (*arr).num.max(0) as usize };
        let found = (0..num).find(|&i| unsafe { *((*arr).data.add(i * elem + idx_off) as *const i32) } == idx);
        let (slot, appended) = match found {
            Some(i) => (i, false),
            None => (unsafe { append_zeroed(arr, elem, 1) }.ok_or("could not grow OverrideEngramEntries")?, true),
        };
        let e = unsafe { (*arr).data.add(slot * elem) };
        let mut changed = appended;
        unsafe {
            let i = e.add(idx_off) as *mut i32;
            let p = e.add(pts_off) as *mut i32;
            let l = e.add(lvl_off) as *mut i32;
            let h = e.add(hid_off);
            let h_new = if hidden { *h | hid_mask } else { *h & !hid_mask };
            changed |= *i != idx || *p != points || *l != level || *h != h_new;
            *i = idx;
            *p = points;
            *l = level;
            *h = h_new;
        }
        Ok(changed)
    }
}

#[cfg(target_os = "linux")]
pub use runtime::set_engram_override;

#[cfg(test)]
mod tests {
    use super::compact_retain;

    #[test]
    fn compact_retain_keeps_order_and_drops_hidden() {
        let mut v = [1usize, 2, 3, 2, 4];
        let n = compact_retain(&mut v, |x| x != 2);
        assert_eq!(&v[..n], &[1, 3, 4]);
        let mut none: [usize; 0] = [];
        assert_eq!(compact_retain(&mut none, |_| true), 0);
        let mut all = [7usize, 8];
        assert_eq!(compact_retain(&mut all, |_| false), 0);
    }
}
