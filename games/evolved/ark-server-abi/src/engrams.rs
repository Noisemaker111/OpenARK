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
            if let Some(&i) = by_name.get(&name.to_ascii_lowercase()).and_then(|idx| slot_of.get(idx))
                && is_hidden(i)
            {
                set_hidden(i, false);
                rep.unhidden += 1;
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

    /// Snapshot of one loaded `UPrimalEngramEntry` CDO for runtime auto-unlocking.
    #[derive(Debug, Clone)]
    pub struct EngramSnapshot {
        pub engram_index: i32,
        pub engram_class: String,
        pub item_class_ptr: usize,
        pub item_class: String,
        pub required_level: i32,
        pub required_points: i32,
        pub hidden: bool,
        pub remapped_away: bool,
        pub is_tek: bool,
        pub engram_group_flag: i32,
        pub give_blueprint: bool,
    }

    /// Result of unlocking a batch of engrams for one player.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct UnlockBatchResult {
        pub unlocked: usize,
        pub free_points_before: i32,
        pub free_points_after: i32,
        pub saved: bool,
    }

    // Verified Linux ShooterGameServer (v361.7) functions called inside AShooterPlayerState::ServerUnlockEngram (0xfc9740).
    // Prologues checked via objdump on 2026-12-21.
    const TARRAY_CLASS_ADD_UNIQUE: usize = 0xbe1a40;
    const TARRAY_CLASS_ADD_UNIQUE_PROLOGUE: &[u8] = &[
        0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x83, 0xec, 0x18,
    ];
    const TSET_CLASS_EMPLACE: usize = 0xa5f8b0;
    const TSET_CLASS_EMPLACE_PROLOGUE: &[u8] = &[
        0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x50,
    ];
    const PLAYER_DATA_SAVE: usize = 0xbdcc60;
    const PLAYER_DATA_SAVE_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x53, 0x48, 0x83, 0xec, 0x18];
    const PS_ADD_ENGRAM_BP_TO_INV: usize = 0xfc9c00;
    const PS_ADD_ENGRAM_BP_TO_INV_PROLOGUE: &[u8] = &[
        0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x53, 0x48, 0x81, 0xec, 0xf8, 0x01, 0x00, 0x00,
    ];
    const GM_IS_ENGRAM_HIDDEN: usize = 0xe3ff70;
    const GM_IS_ENGRAM_HIDDEN_PROLOGUE: &[u8] = &[
        0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x50,
    ];
    /// `UPrimalPlayerData` + `0x188` = `MyData.MyPersistentCharacterStats.PlayerState_EngramBlueprints`
    /// (verified in Linux `AShooterPlayerState::ServerUnlockEngram` at `0xfc99ac`: `add $0x188, %rdi`).
    const PLAYER_DATA_ENGRAM_BPS_OFF: usize = 0x188;
    /// `AShooterPlayerState::ServerEngramItemBlueprintsSet` immediately follows `EngramItemBlueprints` (+0x10)
    /// (verified in Linux `ServerUnlockEngram`: `0xc98` and `0xca8`).
    const ENGRAM_SET_AFTER_ARRAY: usize = 0x10;
    /// `AActor::ForceNetUpdate` vtable slot on Linux (`ServerUnlockEngram` at `0xfc9a88`: `call *0x7c8(%rax)`).
    const SLOT_FORCE_NET_UPDATE: usize = 0x7c8;
    /// `EEngramGroup::TEK` enum value (`MeetsEngramRequirements` at `0x1407230b0`).
    const ENGRAM_GROUP_TEK: u8 = 8;

    fn hash_mix(h: &mut u64, v: u64) {
        *h ^= v.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        *h = h.rotate_left(27).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    }

    /// Current length of `UPrimalGameData::EngramBlueprintEntries` (cheap change probe).
    ///
    /// # Safety
    /// Game thread only.
    pub unsafe fn engram_catalog_len() -> usize {
        let pgd = active_primal_game_data();
        if pgd < 0x10000 {
            return 0;
        }
        let Some(off) = reflect::offset(pgd, "EngramBlueprintEntries") else { return 0 };
        let (data, num) = unsafe { read_tarray(pgd + off) };
        if data.is_null() { 0 } else { num }
    }

    /// Computes a lightweight fingerprint over `GameMode.OverrideEngramEntries` and
    /// `GameState.OverrideEngramEntries` so live hide/un-hide changes (e.g. Shrink Gate) trigger a rescan.
    ///
    /// # Safety
    /// Game thread only.
    pub unsafe fn read_engram_override_hash(gm: usize, gs: usize) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for obj in [gm, gs] {
            if !unsafe { is_valid_uobj(obj) } {
                continue;
            }
            let Some((arr_off, elem, ustruct)) = reflect::struct_array_info(obj, "OverrideEngramEntries") else {
                continue;
            };
            let Some(idx_off) = reflect::struct_field_offset(ustruct, "EngramIndex") else { continue };
            let Some((hid_off, hid_mask)) = reflect::struct_bool_spec(ustruct, "EngramHidden") else { continue };
            let lvl_off = reflect::struct_field_offset(ustruct, "EngramLevelRequirement");
            let pts_off = reflect::struct_field_offset(ustruct, "EngramPointsCost");
            let (data, num) = unsafe { read_tarray(obj + arr_off) };
            hash_mix(&mut h, num as u64);
            if data.is_null() {
                continue;
            }
            for i in 0..num {
                let e = unsafe { data.add(i * elem) };
                let idx = unsafe { *(e.add(idx_off) as *const i32) } as u64;
                let hid = u64::from(unsafe { (*e.add(hid_off) & hid_mask) != 0 });
                let lvl = lvl_off.map_or(0, |o| unsafe { *(e.add(o) as *const i32) } as u64);
                let pts = pts_off.map_or(0, |o| unsafe { *(e.add(o) as *const i32) } as u64);
                hash_mix(&mut h, (idx << 1) | hid);
                hash_mix(&mut h, (lvl << 32) | (pts & 0xffff_ffff));
            }
        }
        h
    }

    /// Reads `APrimalWorldSettings::ValidEngramGroupsBitMask` (0 = all groups allowed).
    ///
    /// # Safety
    /// Game thread only.
    pub unsafe fn valid_engram_groups_mask(world: usize) -> i32 {
        let (_, ws) = unsafe { crate::world::persistent_world_settings(world) };
        if ws == 0 || !unsafe { is_valid_uobj(ws) } {
            return 0;
        }
        reflect::get::<i32>(ws, "ValidEngramGroupsBitMask").unwrap_or(0)
    }

    /// Calls stock `AShooterGameMode::IsEngramClassHidden` (`0xe3ff70`).
    ///
    /// # Safety
    /// Game thread only.
    pub unsafe fn is_engram_class_hidden_gm(gm: usize, item_class: usize) -> bool {
        if item_class == 0 || !unsafe { is_valid_uobj(gm) } {
            return false;
        }
        if !unsafe { prologue_ok(GM_IS_ENGRAM_HIDDEN, GM_IS_ENGRAM_HIDDEN_PROLOGUE) } {
            return false;
        }
        let f: extern "C" fn(usize, usize) -> bool = unsafe { std::mem::transmute(GM_IS_ENGRAM_HIDDEN) };
        f(gm, item_class)
    }

    fn override_map(obj: usize) -> HashMap<i32, (bool, i32, i32)> {
        let mut out = HashMap::new();
        if !unsafe { is_valid_uobj(obj) } {
            return out;
        }
        let Some((arr_off, elem, ustruct)) = reflect::struct_array_info(obj, "OverrideEngramEntries") else {
            return out;
        };
        let Some(idx_off) = reflect::struct_field_offset(ustruct, "EngramIndex") else { return out };
        let Some((hid_off, hid_mask)) = reflect::struct_bool_spec(ustruct, "EngramHidden") else { return out };
        let pts_off = reflect::struct_field_offset(ustruct, "EngramPointsCost");
        let lvl_off = reflect::struct_field_offset(ustruct, "EngramLevelRequirement");
        let (data, num) = unsafe { read_tarray(obj + arr_off) };
        if data.is_null() {
            return out;
        }
        for i in 0..num {
            let e = unsafe { data.add(i * elem) };
            let idx = unsafe { *(e.add(idx_off) as *const i32) };
            let hid = unsafe { (*e.add(hid_off) & hid_mask) != 0 };
            let pts = pts_off.map_or(0, |o| unsafe { *(e.add(o) as *const i32) });
            let lvl = lvl_off.map_or(0, |o| unsafe { *(e.add(o) as *const i32) });
            out.entry(idx).or_insert((hid, pts, lvl));
        }
        out
    }

    /// Reads the `Remap_Engrams` map (`FromClass -> ToClass` where `FromClass != ToClass`).
    fn remapped_engram_sources(pgd: usize) -> HashSet<usize> {
        let mut out = HashSet::new();
        let Some((arr_off, elem, ustruct)) = reflect::struct_array_info(pgd, "Remap_Engrams") else {
            return out;
        };
        let Some(from_off) = reflect::struct_field_offset(ustruct, "FromClass") else { return out };
        let Some(to_off) = reflect::struct_field_offset(ustruct, "ToClass") else { return out };
        let (data, num) = unsafe { read_tarray(pgd + arr_off) };
        if data.is_null() {
            return out;
        }
        for i in 0..num {
            let e = unsafe { data.add(i * elem) };
            let from_c = unsafe { *(e.add(from_off) as *const usize) };
            let to_c = unsafe { *(e.add(to_off) as *const usize) };
            if from_c != 0 && to_c != 0 && from_c != to_c {
                out.insert(from_c);
            }
        }
        out
    }

    /// Reads `RemoveEngramBlueprintClasses` item classes (`BluePrintEntry` on each entry CDO).
    fn removed_engram_items(pgd: usize) -> HashSet<usize> {
        let mut out = HashSet::new();
        let Some(off) = reflect::offset(pgd, "RemoveEngramBlueprintClasses") else { return out };
        let (data, num) = unsafe { read_tarray(pgd + off) };
        if data.is_null() {
            return out;
        }
        let ptrs = data.cast::<usize>();
        for i in 0..num {
            let cls = unsafe { *ptrs.add(i) };
            if cls < 0x10000 || !unsafe { is_valid_uobj(cls) } {
                continue;
            }
            let cdo = unsafe { *((cls + crate::offsets::CLASS_CDO) as *const usize) };
            if cdo >= 0x10000 && unsafe { is_valid_uobj(cdo) }
                && let Some(item_cls) = reflect::get::<usize>(cdo, "BluePrintEntry")
                && item_cls >= 0x10000
            {
                out.insert(item_cls);
            }
        }
        out
    }

    /// Reads the entire live `UPrimalGameData::EngramBlueprintEntries` catalog (base game + all
    /// loaded mods + runtime overrides such as Shrink Gate).
    ///
    /// # Safety
    /// Game thread only; `gm` and `gs` must be the live game mode and game state.
    pub unsafe fn read_engram_catalog(gm: usize, gs: usize) -> Vec<EngramSnapshot> {
        let pgd = active_primal_game_data();
        if pgd < 0x10000 || !unsafe { is_valid_uobj(pgd) } {
            return Vec::new();
        }
        let Some(cdos) = engram_entries(pgd) else { return Vec::new() };
        let gm_ov = override_map(gm);
        let gs_ov = override_map(gs);
        let remapped = remapped_engram_sources(pgd);
        let removed_items = removed_engram_items(pgd);

        let mut out = Vec::with_capacity(cdos.len());
        for (i, &cdo) in cdos.iter().enumerate() {
            if cdo < 0x10000 || !unsafe { is_valid_uobj(cdo) } {
                continue;
            }
            let Some(item_class_ptr) = reflect::get::<usize>(cdo, "BluePrintEntry").filter(|&p| p >= 0x10000) else {
                continue;
            };
            if !unsafe { is_valid_uobj(item_class_ptr) } {
                continue;
            }
            let my_idx = reflect::get::<i32>(cdo, "MyEngramIndex").unwrap_or(i as i32);
            let base_lvl = reflect::get::<i32>(cdo, "RequiredCharacterLevel").unwrap_or(1);
            let base_pts = reflect::get::<i32>(cdo, "RequiredEngramPoints").unwrap_or(0);
            let hidden = removed_items.contains(&item_class_ptr)
                || gs_ov.get(&(i as i32)).or_else(|| gs_ov.get(&my_idx)).is_some_and(|&(h, _, _)| h)
                || gm_ov.get(&(i as i32)).or_else(|| gm_ov.get(&my_idx)).is_some_and(|&(h, _, _)| h);
            let required_level = gm_ov
                .get(&my_idx)
                .or_else(|| gs_ov.get(&my_idx))
                .map_or(base_lvl, |&(_, _, l)| l);
            let required_points = gs_ov
                .get(&my_idx)
                .or_else(|| gm_ov.get(&my_idx))
                .map_or(base_pts, |&(_, p, _)| p);
            let group = reflect::get::<u8>(cdo, "EngramGroup").unwrap_or(0);
            let mut add_groups = Vec::new();
            if let Some(off) = reflect::offset(cdo, "AdditionalEngramGroups") {
                let (data, num) = unsafe { read_tarray(cdo + off) };
                if !data.is_null() && num <= 64 {
                    for g in 0..num {
                        add_groups.push(unsafe { *data.add(g) });
                    }
                }
            }
            let force_tek = reflect::get_bool(cdo, "bForceIsTekEngram").unwrap_or(false);
            let can_manual = reflect::get_bool(cdo, "bCanBeManuallyUnlocked").unwrap_or(true);
            let give_blueprint = reflect::get_bool(cdo, "bGiveBlueprintToPlayerInventory").unwrap_or(false);
            // Boss/Tek engrams (including Aberration's TekSniper and TekRockDrakeSaddle, which
            // omit RequiredCharacterLevel and EngramGroup=ARK_TEK) set bCanBeManuallyUnlocked=false
            // and/or base RequiredCharacterLevel=0.
            let is_tek = force_tek || group == super::runtime::ENGRAM_GROUP_TEK || !can_manual || base_lvl <= 0;
            let engram_class = reflect::class_name(cdo);
            let item_class = reflect::obj_name(item_class_ptr);
            out.push(EngramSnapshot {
                engram_index: my_idx,
                engram_class,
                item_class_ptr,
                item_class,
                required_level,
                required_points,
                hidden,
                remapped_away: remapped.contains(&item_class_ptr),
                is_tek,
                engram_group_flag: super::engram_group_bitflag(group, &add_groups),
                give_blueprint,
            });
        }
        out
    }

    /// Reads `UWorld::GameState` safely via `WORLD_GAME_STATE`.
    ///
    /// # Safety
    /// Game thread only; `world` must be the live `UWorld`.
    pub unsafe fn game_state_of_world(world: usize) -> usize {
        if world == 0 {
            return 0;
        }
        let gs = unsafe { *((world + crate::offsets::WORLD_GAME_STATE) as *const usize) };
        if unsafe { is_valid_uobj(gs) } { gs } else { 0 }
    }

    /// Reads live valid `AShooterPlayerState` pointers from `AShooterGameState::PlayerArray`.
    ///
    /// # Safety
    /// Game thread only; `gs` must be the live game state.
    pub unsafe fn live_player_states(gs: usize) -> Vec<usize> {
        if !unsafe { is_valid_uobj(gs) } {
            return Vec::new();
        }
        let Some(pa_off) = reflect::offset(gs, "PlayerArray") else { return Vec::new() };
        let (data, num) = unsafe { read_tarray(gs + pa_off) };
        if data.is_null() || num == 0 || num >= 512 {
            return Vec::new();
        }
        let ptrs = data.cast::<usize>();
        (0..num)
            .map(|i| unsafe { *ptrs.add(i) })
            .filter(|&ps| unsafe { is_valid_uobj(ps) })
            .collect()
    }

    /// Reads the `UClass*` pointers currently present in `AShooterPlayerState::EngramItemBlueprints`.
    ///
    /// # Safety
    /// Game thread only.
    pub unsafe fn read_player_engram_classes(ps: usize) -> HashSet<usize> {
        let mut out = HashSet::new();
        if !unsafe { is_valid_uobj(ps) } {
            return out;
        }
        let Some(off) = reflect::offset(ps, "EngramItemBlueprints") else { return out };
        let (data, num) = unsafe { read_tarray(ps + off) };
        if data.is_null() {
            return out;
        }
        let ptrs = data.cast::<usize>();
        for i in 0..num {
            let cls = unsafe { *ptrs.add(i) };
            if cls >= 0x10000 {
                out.insert(cls);
            }
        }
        out
    }

    /// Unlocks `entries` (`(item_class_ptr, give_blueprint)`) on `ps` using the exact native
    /// `TArray::AddUnique` / `TSet::Emplace` calls from `AShooterPlayerState::ServerUnlockEngram`:
    /// - zero `FreeEngramPoints` deducted (player keeps every unspent point);
    /// - zero double unlocks (AddUnique + TSet);
    /// - zero sound/toast spam;
    /// - a single `UPrimalPlayerData::SavePlayerData` and `ForceNetUpdate` for the whole batch.
    ///
    /// # Safety
    /// Game thread only; `ps` must be a live `AShooterPlayerState`.
    pub unsafe fn unlock_engrams_for_player(
        ps: usize,
        world: usize,
        inv: usize,
        entries: &[(usize, bool)],
    ) -> Result<UnlockBatchResult, String> {
        if entries.is_empty() {
            return Ok(UnlockBatchResult::default());
        }
        if !unsafe { is_valid_uobj(ps) } {
            return Err("invalid player state".into());
        }
        if !unsafe { prologue_ok(TARRAY_CLASS_ADD_UNIQUE, TARRAY_CLASS_ADD_UNIQUE_PROLOGUE) } {
            return Err("TArray::AddUnique prologue mismatch".into());
        }
        if !unsafe { prologue_ok(TSET_CLASS_EMPLACE, TSET_CLASS_EMPLACE_PROLOGUE) } {
            return Err("TSet::Emplace prologue mismatch".into());
        }
        let arr_off = reflect::offset(ps, "EngramItemBlueprints")
            .ok_or("PlayerState.EngramItemBlueprints not reflected")?;
        let set_off = reflect::offset(ps, "ServerEngramItemBlueprintsSet")
            .unwrap_or(arr_off + ENGRAM_SET_AFTER_ARRAY);
        let free_before = reflect::get::<i32>(ps, "FreeEngramPoints").unwrap_or(0);
        let player_data = reflect::get::<usize>(ps, "MyPlayerData").unwrap_or(0);

        let arr_add_unique: extern "C" fn(*mut TArray<usize>, *const usize) =
            unsafe { std::mem::transmute(TARRAY_CLASS_ADD_UNIQUE) };
        let set_emplace: extern "C" fn(*mut u8, *const usize, *mut bool) =
            unsafe { std::mem::transmute(TSET_CLASS_EMPLACE) };
        let add_bp_ok = inv >= 0x10000
            && unsafe { is_valid_uobj(inv) }
            && unsafe { prologue_ok(PS_ADD_ENGRAM_BP_TO_INV, PS_ADD_ENGRAM_BP_TO_INV_PROLOGUE) };
        let add_bp: extern "C" fn(usize, usize, usize) =
            unsafe { std::mem::transmute(PS_ADD_ENGRAM_BP_TO_INV) };

        let arr_ptr = (ps + arr_off) as *mut TArray<usize>;
        let set_ptr = (ps + set_off) as *mut u8;
        let pd_arr_ptr = if player_data >= 0x10000 && unsafe { is_valid_uobj(player_data) } {
            Some((player_data + PLAYER_DATA_ENGRAM_BPS_OFF) as *mut TArray<usize>)
        } else {
            None
        };

        let mut unlocked = 0usize;
        for &(item_cls, give_bp) in entries {
            if item_cls < 0x10000 || !unsafe { is_valid_uobj(item_cls) } {
                continue;
            }
            let item_ref = &item_cls as *const usize;
            let before_n = unsafe { (*arr_ptr).num };
            arr_add_unique(arr_ptr, item_ref);
            set_emplace(set_ptr, item_ref, std::ptr::null_mut());
            if let Some(pd_arr) = pd_arr_ptr {
                arr_add_unique(pd_arr, item_ref);
            }
            if give_bp && add_bp_ok {
                add_bp(ps, inv, item_cls);
            }
            if unsafe { (*arr_ptr).num } > before_n {
                unlocked += 1;
            }
        }

        let mut saved = false;
        if unlocked > 0 {
            if let Some(_) = pd_arr_ptr
                && world >= 0x10000
                && unsafe { prologue_ok(PLAYER_DATA_SAVE, PLAYER_DATA_SAVE_PROLOGUE) }
            {
                let save: extern "C" fn(usize, usize) = unsafe { std::mem::transmute(PLAYER_DATA_SAVE) };
                save(player_data, world);
                saved = true;
            }
            // Single ForceNetUpdate after the batch (vtable +0x7c8 on Linux).
            let vt = unsafe { *(ps as *const usize) };
            if vt >= 0x10000 {
                let fnu_addr = unsafe { *((vt + SLOT_FORCE_NET_UPDATE) as *const usize) };
                if fnu_addr >= 0x10000 {
                    let fnu: extern "C" fn(usize, bool, bool) = unsafe { std::mem::transmute(fnu_addr) };
                    fnu(ps, false, false);
                }
            }
        }

        let free_after = reflect::get::<i32>(ps, "FreeEngramPoints").unwrap_or(free_before);
        Ok(UnlockBatchResult {
            unlocked,
            free_points_before: free_before,
            free_points_after: free_after,
            saved,
        })
    }
}

#[cfg(target_os = "linux")]
pub use runtime::{
    EngramSnapshot, UnlockBatchResult, engram_catalog_len, game_state_of_world,
    is_engram_class_hidden_gm, live_player_states, read_engram_catalog,
    read_engram_override_hash, read_player_engram_classes, set_engram_override,
    unlock_engrams_for_player, valid_engram_groups_mask,
};

/// Pure helper mirroring `UPrimalEngramEntry::GetEngramBitFlag` (`0x140726770`):
/// converts `EEngramGroup` byte (`0x82` -> `0x100`) and sums `AdditionalEngramGroups`.
pub fn engram_group_bitflag(group: u8, additional: &[u8]) -> i32 {
    let bit = |g: u8| if g == 0x82 { 0x100i32 } else { i32::from(g) };
    let mut sum = bit(group);
    for &g in additional {
        sum = sum.wrapping_add(bit(g));
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::{compact_retain, engram_group_bitflag};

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

    #[test]
    fn engram_group_bitflag_matches_stock_formula() {
        assert_eq!(engram_group_bitflag(1, &[]), 1);
        assert_eq!(engram_group_bitflag(0x82, &[]), 0x100);
        assert_eq!(engram_group_bitflag(1, &[2, 0x82]), 1 + 2 + 0x100);
    }
}
