//! Ragnarok-style high-level wild dino distribution via in-place CDO FDinoBaseLevelWeightEntry patching.
use std::mem::{align_of, size_of};

/// Exact UE4 `FDinoBaseLevelWeightEntry` struct layout (12 bytes, verified via `pdbscan server class`).
///
/// Verified Linux `APrimalDinoCharacter::GetRandomBaseLevel` (`0xa9d470`, called from `BeginPlay`):
/// - `DinoBaseLevelWeightEntries`: `TArray<FDinoBaseLevelWeightEntry>` at `+0x1448` (Linux) / `+0x1458` (Win)
/// - `APrimalWorldSettings::DinosLerpToMaxRandomBaseLevel`: `f32` at `+0x0e30` (Linux) / `+0x0e50` (Win)
/// - `APrimalDinoCharacter::NPCLerpToMaxRandomBaseLevel`: `f32` at `+0x1abc` (Linux) / `+0x1acc` (Win)
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FDinoBaseLevelWeightEntry {
    pub entry_weight: f32,
    pub base_level_min_range: f32,
    pub base_level_max_range: f32,
}

const _: () = assert!(size_of::<FDinoBaseLevelWeightEntry>() == 12);
const _: () = assert!(align_of::<FDinoBaseLevelWeightEntry>() == 4);

pub const WILD_LEVEL_MODE_KEY: &str = "wild_level_mode";

/// Official Wildcard story maps whose cooked `APrimalWorldSettings::DinosLerpToMaxRandomBaseLevel` is `0.0`.
pub const STORY_MAPS: &[&str] = &[
    "TheIsland",
    "ScorchedEarth_P",
    "Aberration_P",
    "Extinction",
    "Genesis",
    "Gen2",
];

/// Vanilla `Dino_Character_BP` 4-bracket table (inherited by all standard and Tek wild dinos).
pub const VANILLA_STANDARD_WEIGHTS: [f32; 4] = [1.00, 0.50, 0.25, 0.10];

/// Vanilla `Wyvern_Character_BP_Base` / `RockDrake_Character_BP` weights (`21..38`, max level 190 at Diff 5).
pub const VANILLA_WYVERN_WEIGHTS: [f32; 4] = [0.60, 0.30, 0.30, 0.30];

/// Default high-level curve: ~avg 95.3 and ~36.1% in levels 120–150 at Difficulty 5.0 (all 30 tiers active).
pub const RAGNAROK_WEIGHTS: [f32; 4] = [0.15, 0.35, 0.70, 1.20];

/// Extra high-level skew: ~avg 106.7 and ~46.5% in levels 120–150 at Difficulty 5.0.
pub const HIGH_WEIGHTS: [f32; 4] = [0.05, 0.20, 0.55, 1.45];

/// Uniform per-tier weights proportional to bracket tier counts (5, 7, 8, 10): ~avg 77.5, ~24.1% in 120–150.
pub const EQUAL_WEIGHTS: [f32; 4] = [0.50, 0.70, 0.80, 1.00];

pub const VANILLA_STANDARD_ENTRIES: [FDinoBaseLevelWeightEntry; 4] = [
    FDinoBaseLevelWeightEntry { entry_weight: 1.00, base_level_min_range: 1.0, base_level_max_range: 5.0 },
    FDinoBaseLevelWeightEntry { entry_weight: 0.50, base_level_min_range: 6.0, base_level_max_range: 12.0 },
    FDinoBaseLevelWeightEntry { entry_weight: 0.25, base_level_min_range: 13.0, base_level_max_range: 20.0 },
    FDinoBaseLevelWeightEntry { entry_weight: 0.10, base_level_min_range: 21.0, base_level_max_range: 30.0 },
];

pub const VANILLA_WYVERN_ENTRIES: [FDinoBaseLevelWeightEntry; 4] = [
    FDinoBaseLevelWeightEntry { entry_weight: 0.60, base_level_min_range: 1.0, base_level_max_range: 5.0 },
    FDinoBaseLevelWeightEntry { entry_weight: 0.30, base_level_min_range: 6.0, base_level_max_range: 12.0 },
    FDinoBaseLevelWeightEntry { entry_weight: 0.30, base_level_min_range: 13.0, base_level_max_range: 20.0 },
    FDinoBaseLevelWeightEntry { entry_weight: 0.30, base_level_min_range: 21.0, base_level_max_range: 38.0 },
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WildLevelMode {
    #[default]
    Ragnarok,
    High,
    Equal,
    Vanilla,
}

impl WildLevelMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ragnarok => "ragnarok",
            Self::High => "high",
            Self::Equal => "equal",
            Self::Vanilla => "vanilla",
        }
    }

    pub fn weights(self) -> Option<[f32; 4]> {
        match self {
            Self::Ragnarok => Some(RAGNAROK_WEIGHTS),
            Self::High => Some(HIGH_WEIGHTS),
            Self::Equal => Some(EQUAL_WEIGHTS),
            Self::Vanilla => None,
        }
    }
}

/// True when `map` is one of Wildcard's official story maps (default `DinosLerpToMaxRandomBaseLevel = 0.0`).
pub fn is_story_map(map: &str) -> bool {
    let trimmed = map.trim();
    STORY_MAPS.iter().any(|m| m.eq_ignore_ascii_case(trimmed))
        || trimmed.eq_ignore_ascii_case("Aberration")
        || trimmed.eq_ignore_ascii_case("ScorchedEarth")
}

/// Parses a `wild_level_mode` value (defaults to `WildLevelMode::Ragnarok`).
pub fn parse_wild_level_mode(raw: Option<&str>) -> WildLevelMode {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return WildLevelMode::Ragnarok;
    };
    match s.to_ascii_lowercase().as_str() {
        "ragnarok" | "rag" | "default" => WildLevelMode::Ragnarok,
        "high" | "high_level" | "high-level" => WildLevelMode::High,
        "equal" | "uniform" | "even" => WildLevelMode::Equal,
        "vanilla" | "off" | "stock" | "disabled" => WildLevelMode::Vanilla,
        _ => WildLevelMode::Ragnarok,
    }
}

/// Extracts `wild_level_mode` from `live-settings.kv` text (defaults to `WildLevelMode::Ragnarok`).
pub fn parse_wild_level_mode_from_kv(kv_text: &str) -> WildLevelMode {
    let mut found: Option<&str> = None;
    for line in kv_text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case(WILD_LEVEL_MODE_KEY) {
            found = Some(v.trim());
        }
    }
    parse_wild_level_mode(found)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DinoBracketKind {
    /// Standard wild & Tek dinos (`[1..5, 6..12, 13..20, 21..30]`, max 150 normal / 180 Tek at Diff 5).
    Standard150,
    /// Wyverns & Rock Drakes (`[1..5, 6..12, 13..20, 21..38]`, max 190 at Diff 5).
    HighCap190,
}

#[inline]
fn approx_eq(a: f32, b: f32) -> bool {
    a.is_finite() && (a - b).abs() < 0.01
}

/// Classifies a dino CDO's `DinoBaseLevelWeightEntries` slice.
/// Returns `None` for bosses, Titanosaurs, Bees, Liopleurodons, Lava Golems, Titans, or any custom non-standard table.
pub fn classify_entries(entries: &[FDinoBaseLevelWeightEntry]) -> Option<DinoBracketKind> {
    if entries.len() != 4 {
        return None;
    }
    let [e0, e1, e2, e3] = [entries[0], entries[1], entries[2], entries[3]];
    if !entries
        .iter()
        .all(|e| e.entry_weight.is_finite() && e.base_level_min_range.is_finite() && e.base_level_max_range.is_finite())
    {
        return None;
    }
    // Bracket 0: 1..5 (standard) or 5..5 (Hyaenodon).
    let b0_ok = e0.base_level_min_range >= 0.99
        && e0.base_level_max_range <= 5.01
        && e0.base_level_min_range <= e0.base_level_max_range + 0.01;
    let b1_ok = approx_eq(e1.base_level_min_range, 6.0) && approx_eq(e1.base_level_max_range, 12.0);
    let b2_ok = approx_eq(e2.base_level_min_range, 13.0) && approx_eq(e2.base_level_max_range, 20.0);
    if !(b0_ok && b1_ok && b2_ok && approx_eq(e3.base_level_min_range, 21.0)) {
        return None;
    }
    if approx_eq(e3.base_level_max_range, 30.0) {
        Some(DinoBracketKind::Standard150)
    } else if approx_eq(e3.base_level_max_range, 38.0) {
        Some(DinoBracketKind::HighCap190)
    } else {
        None
    }
}

/// Full CDO eligibility check: excludes fixed-level bosses, mission dinos, and custom non-standard species.
pub fn is_eligible_cdo_props(
    use_fixed_spawn_level: bool,
    absolute_base_level: i32,
    entries: &[FDinoBaseLevelWeightEntry],
) -> Option<DinoBracketKind> {
    if use_fixed_spawn_level || absolute_base_level != 0 {
        return None;
    }
    classify_entries(entries)
}

fn weights_match(entries: &[FDinoBaseLevelWeightEntry; 4], target: [f32; 4]) -> bool {
    entries
        .iter()
        .zip(target.iter())
        .all(|(e, &w)| (e.entry_weight - w).abs() < 1e-4)
}

/// Recovers canonical vanilla weights if `current` was already patched by an earlier hot-swapped `.so` generation.
pub fn infer_vanilla_baseline(
    current: &[FDinoBaseLevelWeightEntry; 4],
    kind: DinoBracketKind,
) -> [FDinoBaseLevelWeightEntry; 4] {
    let already_managed = weights_match(current, RAGNAROK_WEIGHTS)
        || weights_match(current, HIGH_WEIGHTS)
        || weights_match(current, EQUAL_WEIGHTS);
    if !already_managed {
        return *current;
    }
    let vanilla_w = match kind {
        DinoBracketKind::Standard150 => VANILLA_STANDARD_WEIGHTS,
        DinoBracketKind::HighCap190 => VANILLA_WYVERN_WEIGHTS,
    };
    let mut out = *current;
    for (entry, w) in out.iter_mut().zip(vanilla_w) {
        entry.entry_weight = w;
    }
    out
}

/// Applies `mode` to a CDO's original entries, preserving exact `(min, max)` tier bounds (never alters caps).
pub fn apply_mode_to_entries(
    original: &[FDinoBaseLevelWeightEntry; 4],
    mode: WildLevelMode,
) -> [FDinoBaseLevelWeightEntry; 4] {
    let Some(weights) = mode.weights() else {
        return *original;
    };
    let mut out = *original;
    for (entry, w) in out.iter_mut().zip(weights) {
        entry.entry_weight = w;
    }
    out
}

/// Deterministic fast PRNG for offline Monte-Carlo simulation tests.
pub struct SplitMix64(u64);

impl SplitMix64 {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform `f32` in `[0.0, 1.0)` matching Linux `rand() * 4.656613e-10f` (`1 / 2^31`).
    pub fn next_unit_f32(&mut self) -> f32 {
        let r = (self.next_u64() >> 33) as i32; // 0 .. 2^31 - 1
        (r as f32) * (1.0f32 / 2_147_483_648.0f32)
    }
}

/// Exact translation of Linux `APrimalDinoCharacter::GetRandomBaseLevel` (`0xa9d470`).
pub fn simulate_get_random_base_level(
    entries: &[FDinoBaseLevelWeightEntry],
    ws_lerp: f32,
    npc_lerp: f32,
    rng: &mut SplitMix64,
) -> i32 {
    if entries.is_empty() {
        return 0;
    }
    let clamped_max = ws_lerp.max(1.0);
    let lerp = (1.0 - npc_lerp) * ws_lerp + npc_lerp * clamped_max;

    let mut weights = Vec::with_capacity(entries.len());
    let mut sum = 0.0f32;
    for e in entries {
        let w = (1.0 - lerp) * e.entry_weight + lerp;
        weights.push(w);
        sum += w;
    }

    let roll = rng.next_unit_f32() * sum;
    let mut acc = 0.0f32;
    let mut picked = entries.len() - 1;
    for (i, &w) in weights.iter().enumerate() {
        acc += w;
        if roll < acc {
            picked = i;
            break;
        }
    }

    let entry = entries[picked];
    let min_lerped = (1.0 - lerp) * entry.base_level_min_range + lerp * entry.base_level_max_range;
    let level_f = min_lerped + rng.next_unit_f32() * (entry.base_level_max_range - min_lerped);
    // Exact UE4 FMath::RoundToInt: cvtss2si(level_f * 2 + 0.5f) >> 1
    (((level_f + level_f + 0.5).round() as i32) >> 1).max(1)
}

/// Parameters mirrored from `APrimalDinoCharacter::BeginPlay` (`0067b58d..0067b822`).
#[derive(Clone, Copy, Debug)]
pub struct BeginPlayLevelParams {
    pub use_fixed_spawn_level: bool,
    pub absolute_base_level: i32,
    pub npc_spawner_override_level: bool,
    pub npc_spawner_add_offset_before_mult: bool,
    pub npc_spawner_extra_level_offset: i32,
    pub npc_spawner_level_multiplier: f32,
    pub difficulty_value: f32,
    pub final_npc_level_multiplier: f32,
    pub max_dino_base_level: i32,
    pub npc_lerp: f32,
}

impl Default for BeginPlayLevelParams {
    fn default() -> Self {
        Self {
            use_fixed_spawn_level: false,
            absolute_base_level: 0,
            npc_spawner_override_level: false,
            npc_spawner_add_offset_before_mult: false,
            npc_spawner_extra_level_offset: 0,
            npc_spawner_level_multiplier: 1.0,
            difficulty_value: 5.0,
            final_npc_level_multiplier: 1.0,
            max_dino_base_level: 0,
            npc_lerp: 0.0,
        }
    }
}

/// Exact translation of `APrimalDinoCharacter::BeginPlay` wild dino level calculation.
pub fn simulate_begin_play_level(
    params: &BeginPlayLevelParams,
    entries: &[FDinoBaseLevelWeightEntry],
    ws_lerp: f32,
    rng: &mut SplitMix64,
) -> i32 {
    let mut level = params.absolute_base_level;
    if !params.use_fixed_spawn_level && level == 0 {
        if params.npc_spawner_add_offset_before_mult {
            let base = if params.npc_spawner_override_level {
                0
            } else {
                simulate_get_random_base_level(entries, ws_lerp, params.npc_lerp, rng)
            };
            level = (base + params.npc_spawner_extra_level_offset) * (params.npc_spawner_level_multiplier as i32);
        } else {
            let base = if params.npc_spawner_override_level {
                0
            } else {
                simulate_get_random_base_level(entries, ws_lerp, params.npc_lerp, rng)
            };
            level = ((base as f32) * params.npc_spawner_level_multiplier) as i32 + params.npc_spawner_extra_level_offset;
        }
        level = ((level as f32) * params.difficulty_value) as i32;
    }
    if !params.use_fixed_spawn_level {
        level = ((level as f32) * params.final_npc_level_multiplier) as i32;
        if params.max_dino_base_level > 0 && level > params.max_dino_base_level {
            level = params.max_dino_base_level;
        }
    }
    level
}

#[cfg(target_os = "linux")]
pub use runtime::{deactivate, tick};

#[cfg(target_os = "linux")]
mod runtime {
    use super::*;
    use ark_contracts::kv::file_mtime;
    use ark_contracts::paths::LIVE_SETTINGS_KV;
    use ark_server_abi::offsets::{DEAD_FLAGS, GUOBJECT_CHUNKS, GUOBJECT_NUM, OBJ_FLAGS, OBJ_INDEX};
    use ark_server_abi::reflect;
    use ark_server_abi::ue::read_tarray;
    use ark_server_abi::watch::Changed;
    use ark_server_abi::world::{game_world, persistent_world_settings};
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::path::Path;

    /// `RF_ClassDefaultObject` (`0x10`).
    const RF_CLASS_DEFAULT_OBJECT: u32 = 0x10;
    /// `RF_Unreachable | RF_PendingKill | RF_BeginDestroyed | RF_FinishDestroyed`.
    const DESTROYED_FLAGS: u32 = DEAD_FLAGS | 0x8000 | 0x10000;

    #[derive(Clone, Copy)]
    struct SavedCdo {
        cdo: usize,
        obj_index: i32,
        entries_off: usize,
        orig: [FDinoBaseLevelWeightEntry; 4],
    }

    #[derive(Clone, Copy)]
    struct SavedWsLerp {
        ws: usize,
        obj_index: i32,
        off: usize,
        orig: f32,
    }

    #[derive(Default)]
    struct State {
        initialized: bool,
        kv_mtime: (u64, u32),
        mode: WildLevelMode,
        last_uobject_num: i32,
        saved_cdos: HashMap<usize, SavedCdo>,
        saved_ws: Option<SavedWsLerp>,
    }

    thread_local! {
        static STATE: RefCell<State> = RefCell::new(State::default());
    }

    #[inline]
    fn uobject_at(chunks: usize, idx: i32, num: i32) -> usize {
        if idx < 0 || idx >= num || chunks < 0x10000 {
            return 0;
        }
        let chunk = unsafe { *((chunks + ((idx as usize) >> 16) * 8) as *const usize) };
        if chunk < 0x10000 {
            return 0;
        }
        unsafe { *((chunk + ((idx as usize) & 0xffff) * 16) as *const usize) }
    }

    fn is_registered_live(obj: usize, expected_idx: i32, require_cdo: bool) -> bool {
        if obj < 0x10000 || expected_idx < 0 {
            return false;
        }
        let num = unsafe { *(GUOBJECT_NUM as *const i32) };
        let chunks = unsafe { *(GUOBJECT_CHUNKS as *const usize) };
        if uobject_at(chunks, expected_idx, num) != obj {
            return false;
        }
        let flags = unsafe { *((obj + OBJ_FLAGS) as *const u32) };
        if (flags & DESTROYED_FLAGS) != 0 {
            return false;
        }
        if require_cdo && (flags & RF_CLASS_DEFAULT_OBJECT) == 0 {
            return false;
        }
        true
    }

    fn write_entries_in_place(cdo: usize, entries_off: usize, entries: &[FDinoBaseLevelWeightEntry; 4]) -> bool {
        let (data, num) = unsafe { read_tarray(cdo + entries_off) };
        if data.is_null() || num != 4 {
            return false;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(entries.as_ptr(), data as *mut FDinoBaseLevelWeightEntry, 4);
        }
        true
    }

    fn scan_range(st: &mut State, start_idx: i32, end_idx: i32) -> (usize, usize) {
        let chunks = unsafe { *(GUOBJECT_CHUNKS as *const usize) };
        if chunks < 0x10000 || end_idx <= start_idx {
            return (0, 0);
        }
        let mut discovered = 0usize;
        let mut patched = 0usize;
        for idx in start_idx..end_idx {
            let obj = uobject_at(chunks, idx, end_idx);
            if obj < 0x10000 {
                continue;
            }
            let flags = unsafe { *((obj + OBJ_FLAGS) as *const u32) };
            if (flags & RF_CLASS_DEFAULT_OBJECT) == 0 || (flags & DESTROYED_FLAGS) != 0 {
                continue;
            }
            if st.saved_cdos.contains_key(&obj) {
                continue;
            }
            if !reflect::is_a(obj, "PrimalDinoCharacter") {
                continue;
            }
            let Some((arr_off, elem_size, _)) = reflect::struct_array_info(obj, "DinoBaseLevelWeightEntries") else {
                continue;
            };
            if elem_size != size_of::<FDinoBaseLevelWeightEntry>() {
                continue;
            }
            let (data, num) = unsafe { read_tarray(obj + arr_off) };
            if data.is_null() || num != 4 {
                continue;
            }
            let mut cur = [FDinoBaseLevelWeightEntry {
                entry_weight: 0.0,
                base_level_min_range: 0.0,
                base_level_max_range: 0.0,
            }; 4];
            unsafe {
                std::ptr::copy_nonoverlapping(data as *const FDinoBaseLevelWeightEntry, cur.as_mut_ptr(), 4);
            }
            let use_fixed = reflect::get_bool(obj, "bUseFixedSpawnLevel").unwrap_or(false);
            let abs_level = reflect::get::<i32>(obj, "AbsoluteBaseLevel").unwrap_or(0);
            let Some(kind) = is_eligible_cdo_props(use_fixed, abs_level, &cur) else {
                continue;
            };
            let orig = infer_vanilla_baseline(&cur, kind);
            let obj_index = unsafe { *((obj + OBJ_INDEX) as *const i32) };
            let saved = SavedCdo { cdo: obj, obj_index, entries_off: arr_off, orig };
            st.saved_cdos.insert(obj, saved);
            discovered += 1;

            if st.mode != WildLevelMode::Vanilla {
                let target = apply_mode_to_entries(&saved.orig, st.mode);
                if write_entries_in_place(obj, arr_off, &target) {
                    patched += 1;
                }
            }
        }
        (discovered, patched)
    }

    fn sync_world_settings_lerp(st: &mut State, world: usize) {
        let (ws, _) = unsafe { persistent_world_settings(world) };
        if ws < 0x10000 {
            return;
        }
        let Some(off) = reflect::offset(ws, "DinosLerpToMaxRandomBaseLevel") else {
            return;
        };
        if st.mode == WildLevelMode::Vanilla {
            if let Some(saved) = st.saved_ws.take()
                && saved.ws == ws
                && is_registered_live(saved.ws, saved.obj_index, false)
            {
                unsafe { *((saved.ws + saved.off) as *mut f32) = saved.orig };
            }
            return;
        }
        let need_save = st.saved_ws.is_none_or(|s| s.ws != ws);
        if need_save {
            let orig = unsafe { *((ws + off) as *const f32) };
            let obj_index = unsafe { *((ws + OBJ_INDEX) as *const i32) };
            st.saved_ws = Some(SavedWsLerp { ws, obj_index, off, orig });
        }
        // Normalize world lerp to 0.0 while our 4-bracket weight curve is active so every map
        // gets the exact same gap-free distribution across all 30 tiers (levels 5..150).
        unsafe { *((ws + off) as *mut f32) = 0.0 };
    }

    fn reapply_all(st: &mut State, world: usize) -> usize {
        sync_world_settings_lerp(st, world);
        let mode = st.mode;
        let mut applied = 0usize;
        st.saved_cdos.retain(|_, saved| {
            if !is_registered_live(saved.cdo, saved.obj_index, true) {
                return false;
            }
            let target = apply_mode_to_entries(&saved.orig, mode);
            if write_entries_in_place(saved.cdo, saved.entries_off, &target) {
                applied += 1;
                true
            } else {
                false
            }
        });
        applied
    }

    /// Called on the 100 ms `livemods` pass; applies `wild_level_mode` from `live-settings.kv` and watches for new CDOs.
    pub fn tick(dir: &Path, ch: &Changed) {
        let world = game_world();
        if world < 0x10000 {
            return;
        }
        let cur_num = unsafe { *(GUOBJECT_NUM as *const i32) };
        if cur_num <= 0 {
            return;
        }

        STATE.with(|cell| {
            let mut st = cell.borrow_mut();

            let kv_path = dir.join(LIVE_SETTINGS_KV);
            let mut mode_changed = false;
            if !st.initialized || ch.has(LIVE_SETTINGS_KV) {
                let mt = file_mtime(&kv_path).unwrap_or((0, 0));
                if !st.initialized || mt != st.kv_mtime {
                    st.kv_mtime = mt;
                    let new_mode = std::fs::read_to_string(&kv_path)
                        .map(|t| parse_wild_level_mode_from_kv(&t))
                        .unwrap_or(WildLevelMode::Ragnarok);
                    if !st.initialized || new_mode != st.mode {
                        st.mode = new_mode;
                        mode_changed = true;
                    }
                }
            }

            if !st.initialized {
                st.initialized = true;
                let (discovered, _) = scan_range(&mut st, 0, cur_num);
                st.last_uobject_num = cur_num;
                let applied = reapply_all(&mut st, world);
                eprintln!(
                    "livemods/wild_levels: mode={} initialized ({discovered} eligible dino CDOs, {applied} active)",
                    st.mode.as_str()
                );
                return;
            }

            if cur_num > st.last_uobject_num {
                let prev = st.last_uobject_num;
                let (discovered, patched) = scan_range(&mut st, prev, cur_num);
                st.last_uobject_num = cur_num;
                if discovered > 0 {
                    eprintln!(
                        "livemods/wild_levels: mode={} patched {patched}/{discovered} newly loaded dino CDO(s)",
                        st.mode.as_str()
                    );
                }
            } else if cur_num < st.last_uobject_num {
                st.last_uobject_num = cur_num;
            }

            if mode_changed {
                let applied = reapply_all(&mut st, world);
                eprintln!(
                    "livemods/wild_levels: mode switched -> {} ({applied} dino CDOs updated)",
                    st.mode.as_str()
                );
            }
        });
    }

    /// Cleanly restores all patched dino CDOs and `APrimalWorldSettings::DinosLerpToMaxRandomBaseLevel` on hot-swap unload.
    pub fn deactivate() {
        STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            if let Some(saved) = st.saved_ws.take()
                && is_registered_live(saved.ws, saved.obj_index, false)
            {
                unsafe { *((saved.ws + saved.off) as *mut f32) = saved.orig };
            }
            let mut restored = 0usize;
            for saved in st.saved_cdos.values() {
                if is_registered_live(saved.cdo, saved.obj_index, true)
                    && write_entries_in_place(saved.cdo, saved.entries_off, &saved.orig)
                {
                    restored += 1;
                }
            }
            st.saved_cdos.clear();
            st.initialized = false;
            st.last_uobject_num = 0;
            if restored > 0 {
                eprintln!("livemods/wild_levels: deactivated and restored {restored} dino CDO(s)");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::mem::offset_of;

    #[test]
    fn fdino_base_level_weight_entry_matches_ue4_binary_layout() {
        assert_eq!(size_of::<FDinoBaseLevelWeightEntry>(), 12);
        assert_eq!(align_of::<FDinoBaseLevelWeightEntry>(), 4);
        assert_eq!(offset_of!(FDinoBaseLevelWeightEntry, entry_weight), 0);
        assert_eq!(offset_of!(FDinoBaseLevelWeightEntry, base_level_min_range), 4);
        assert_eq!(offset_of!(FDinoBaseLevelWeightEntry, base_level_max_range), 8);
    }

    #[test]
    fn live_settings_kv_parsing_and_story_map_detection() {
        assert_eq!(parse_wild_level_mode(None), WildLevelMode::Ragnarok);
        assert_eq!(parse_wild_level_mode(Some("")), WildLevelMode::Ragnarok);
        assert_eq!(parse_wild_level_mode(Some("ragnarok")), WildLevelMode::Ragnarok);
        assert_eq!(parse_wild_level_mode(Some("HIGH")), WildLevelMode::High);
        assert_eq!(parse_wild_level_mode(Some("equal")), WildLevelMode::Equal);
        assert_eq!(parse_wild_level_mode(Some("uniform")), WildLevelMode::Equal);
        assert_eq!(parse_wild_level_mode(Some("vanilla")), WildLevelMode::Vanilla);
        assert_eq!(parse_wild_level_mode(Some("off")), WildLevelMode::Vanilla);
        assert_eq!(parse_wild_level_mode(Some("unknown_mode")), WildLevelMode::Ragnarok);

        let kv = "\
# Live settings
DifficultyOffset=1.0
OverrideOfficialDifficulty=5.0
wild_level_mode = high
";
        assert_eq!(parse_wild_level_mode_from_kv(kv), WildLevelMode::High);
        assert_eq!(
            parse_wild_level_mode_from_kv("DifficultyOffset=1.0\nOverrideOfficialDifficulty=5.0\n"),
            WildLevelMode::Ragnarok
        );
        assert_eq!(
            parse_wild_level_mode_from_kv("Wild_Level_Mode=vanilla\n"),
            WildLevelMode::Vanilla
        );

        assert!(is_story_map("TheIsland"));
        assert!(is_story_map("Aberration_P"));
        assert!(is_story_map("Extinction"));
        assert!(is_story_map("Genesis"));
        assert!(is_story_map("Gen2"));
        assert!(!is_story_map("Ragnarok"));
    }

    #[test]
    fn eligibility_filter_preserves_special_species_and_bosses() {
        // Standard dino (Rex, Raptor, Tek Rex, etc.) -> Standard150
        assert_eq!(
            is_eligible_cdo_props(false, 0, &VANILLA_STANDARD_ENTRIES),
            Some(DinoBracketKind::Standard150)
        );
        // Hyaenodon (bracket 0 is 5..5, rest standard) -> Standard150
        let mut hyaenodon = VANILLA_STANDARD_ENTRIES;
        hyaenodon[0].base_level_min_range = 5.0;
        assert_eq!(is_eligible_cdo_props(false, 0, &hyaenodon), Some(DinoBracketKind::Standard150));

        // Wyvern / Rock Drake (21..38) -> HighCap190 (range preserved!)
        assert_eq!(
            is_eligible_cdo_props(false, 0, &VANILLA_WYVERN_ENTRIES),
            Some(DinoBracketKind::HighCap190)
        );

        // Titanosaur / Queen Bee (all 1..1) -> excluded
        let titanosaur = [FDinoBaseLevelWeightEntry {
            entry_weight: 1.0,
            base_level_min_range: 1.0,
            base_level_max_range: 1.0,
        }; 4];
        assert_eq!(is_eligible_cdo_props(false, 0, &titanosaur), None);

        // Liopleurodon / Lava Golem / Titans (len == 1) -> excluded
        let king_titan = [FDinoBaseLevelWeightEntry {
            entry_weight: 1.0,
            base_level_min_range: 5000.0,
            base_level_max_range: 5000.0,
        }];
        assert_eq!(is_eligible_cdo_props(false, 0, &king_titan), None);

        // Bosses / mission spawns (`bUseFixedSpawnLevel` or `AbsoluteBaseLevel != 0`) -> excluded
        assert_eq!(is_eligible_cdo_props(true, 0, &VANILLA_STANDARD_ENTRIES), None);
        assert_eq!(is_eligible_cdo_props(false, 1, &VANILLA_STANDARD_ENTRIES), None);
    }

    #[test]
    fn hot_swap_roundtrip_and_reload_baseline_recovery() {
        let rag = apply_mode_to_entries(&VANILLA_STANDARD_ENTRIES, WildLevelMode::Ragnarok);
        // Ranges are untouched; only EntryWeight changes.
        for (a, b) in rag.iter().zip(VANILLA_STANDARD_ENTRIES.iter()) {
            assert_eq!(a.base_level_min_range, b.base_level_min_range);
            assert_eq!(a.base_level_max_range, b.base_level_max_range);
        }
        assert_eq!(rag.map(|e| e.entry_weight), RAGNAROK_WEIGHTS);

        // Even if a new liblivemods.so loads while Ragnarok weights are already active in memory,
        // `infer_vanilla_baseline` recovers the exact vanilla entries for clean `vanilla` restoration.
        let recovered = infer_vanilla_baseline(&rag, DinoBracketKind::Standard150);
        assert_eq!(recovered, VANILLA_STANDARD_ENTRIES);

        let restored = apply_mode_to_entries(&recovered, WildLevelMode::Vanilla);
        assert_eq!(restored, VANILLA_STANDARD_ENTRIES);

        // Wyvern 190 cap is preserved across all modes and baseline recovery.
        let rag_wyv = apply_mode_to_entries(&VANILLA_WYVERN_ENTRIES, WildLevelMode::Ragnarok);
        assert_eq!(rag_wyv[3].base_level_max_range, 38.0);
        assert_eq!(
            infer_vanilla_baseline(&rag_wyv, DinoBracketKind::HighCap190),
            VANILLA_WYVERN_ENTRIES
        );
    }

    fn run_monte_carlo(
        entries: &[FDinoBaseLevelWeightEntry],
        ws_lerp: f32,
        params: &BeginPlayLevelParams,
        rolls: usize,
        seed: u64,
    ) -> (f64, f64, i32, i32, BTreeSet<i32>) {
        let mut rng = SplitMix64::new(seed);
        let mut sum: u64 = 0;
        let mut ge_120: usize = 0;
        let mut min_lvl = i32::MAX;
        let mut max_lvl = i32::MIN;
        let mut seen = BTreeSet::new();
        for _ in 0..rolls {
            let lvl = simulate_begin_play_level(params, entries, ws_lerp, &mut rng);
            sum += lvl as u64;
            if lvl >= 120 {
                ge_120 += 1;
            }
            min_lvl = min_lvl.min(lvl);
            max_lvl = max_lvl.max(lvl);
            seen.insert(lvl);
        }
        (
            sum as f64 / rolls as f64,
            (ge_120 as f64 / rolls as f64) * 100.0,
            min_lvl,
            max_lvl,
            seen,
        )
    }

    #[test]
    fn monte_carlo_10k_ragnarok_vs_vanilla_and_special_rules() {
        const ROLLS: usize = 10_000;
        let std_params = BeginPlayLevelParams::default(); // Difficulty 5.0

        // 1. Vanilla TheIsland baseline (ws_lerp = 0.0): reproduces live ~39.8 avg & ~4-5% >= 120!
        let (van_avg, van_120, van_min, van_max, _) =
            run_monte_carlo(&VANILLA_STANDARD_ENTRIES, 0.0, &std_params, ROLLS, 0xA11CE_0001);
        assert!(
            (35.0..=42.0).contains(&van_avg),
            "vanilla Island avg expected ~38.3, got {van_avg:.2}"
        );
        assert!(
            (2.5..=6.0).contains(&van_120),
            "vanilla Island >=120% expected ~3.9%, got {van_120:.2}%"
        );
        assert_eq!((van_min, van_max), (5, 150));

        // 2. Official Ragnarok map lerp (ws_lerp = 0.5): reproduces live ~65.4 avg & ~19.1% >= 120!
        let (off_rag_avg, off_rag_120, _, _, _) =
            run_monte_carlo(&VANILLA_STANDARD_ENTRIES, 0.5, &std_params, ROLLS, 0xA11CE_0002);
        assert!(
            (62.0..=70.0).contains(&off_rag_avg),
            "official Ragnarok lerp avg expected ~65.9, got {off_rag_avg:.2}"
        );
        assert!(
            (16.0..=22.0).contains(&off_rag_120),
            "official Ragnarok lerp >=120% expected ~18.8%, got {off_rag_120:.2}%"
        );

        // 3. Our WildLevelMode::Ragnarok (ws_lerp normalized to 0.0): target avg 85..105, 120-150 30..45%!
        let rag_entries = apply_mode_to_entries(&VANILLA_STANDARD_ENTRIES, WildLevelMode::Ragnarok);
        let (rag_avg, rag_120, rag_min, rag_max, rag_seen) =
            run_monte_carlo(&rag_entries, 0.0, &std_params, ROLLS, 0xA11CE_0003);
        assert!(
            (85.0..=105.0).contains(&rag_avg),
            "Ragnarok mode avg expected 85..=105, got {rag_avg:.2}"
        );
        assert!(
            (30.0..=45.0).contains(&rag_120),
            "Ragnarok mode 120-150% expected 30..=45%, got {rag_120:.2}%"
        );
        assert_eq!((rag_min, rag_max), (5, 150));
        assert!(rag_seen.iter().all(|&l| l % 5 == 0 && (5..=150).contains(&l)));
        // Every single multiple of 5 from 5 to 150 is reachable (all 30 tiers, zero gaps).
        assert_eq!(rag_seen.len(), 30, "expected all 30 tiers (5..=150), got {:?}", rag_seen);

        // 4. Equal & High modes maintain strict monotonic ordering: Vanilla < Equal < Ragnarok < High.
        let eq_entries = apply_mode_to_entries(&VANILLA_STANDARD_ENTRIES, WildLevelMode::Equal);
        let (eq_avg, eq_120, _, _, _) = run_monte_carlo(&eq_entries, 0.0, &std_params, ROLLS, 0xA11CE_0004);
        let hi_entries = apply_mode_to_entries(&VANILLA_STANDARD_ENTRIES, WildLevelMode::High);
        let (hi_avg, hi_120, _, _, _) = run_monte_carlo(&hi_entries, 0.0, &std_params, ROLLS, 0xA11CE_0005);
        assert!(
            van_avg < eq_avg && eq_avg < rag_avg && rag_avg < hi_avg,
            "expected van({van_avg:.1}) < eq({eq_avg:.1}) < rag({rag_avg:.1}) < high({hi_avg:.1})"
        );
        assert!(
            van_120 < eq_120 && eq_120 < rag_120 && rag_120 < hi_120,
            "expected 120+% monotonic: van({van_120:.1}) < eq({eq_120:.1}) < rag({rag_120:.1}) < high({hi_120:.1})"
        );

        // 5. Tek dinos (`FinalNPCLevelMultiplier = 1.2`) scale cleanly to 180 (multiples of 6).
        let tek_params = BeginPlayLevelParams { final_npc_level_multiplier: 1.2, ..std_params };
        let (tek_avg, _, tek_min, tek_max, tek_seen) =
            run_monte_carlo(&rag_entries, 0.0, &tek_params, ROLLS, 0xA11CE_0006);
        assert_eq!((tek_min, tek_max), (6, 180));
        assert!(tek_seen.iter().all(|&l| l % 6 == 0 && (6..=180).contains(&l)));
        assert!((tek_avg - rag_avg * 1.2).abs() < 3.0);

        // 6. Wyverns & Rock Drakes preserve max level 190 (`38 * 5`).
        let wyv_entries = apply_mode_to_entries(&VANILLA_WYVERN_ENTRIES, WildLevelMode::Ragnarok);
        let (_, _, wyv_min, wyv_max, wyv_seen) =
            run_monte_carlo(&wyv_entries, 0.0, &std_params, ROLLS, 0xA11CE_0007);
        assert_eq!((wyv_min, wyv_max), (5, 190));
        assert!(wyv_seen.iter().all(|&l| l % 5 == 0 && (5..=190).contains(&l)));

        // 7. Cave over-cap spawns (`bNPCSpawnerOverrideLevel` or `NPCSpawnerLevelMultiplier = 2.0`)
        // and fixed-level bosses (`bUseFixedSpawnLevel = true`) are preserved.
        let cave_override = BeginPlayLevelParams {
            npc_spawner_override_level: true,
            npc_spawner_extra_level_offset: 48,
            ..std_params
        };
        let mut rng = SplitMix64::new(0xCAFE_0001);
        assert_eq!(simulate_begin_play_level(&cave_override, &rag_entries, 0.0, &mut rng), 240);

        let cave_mult = BeginPlayLevelParams { npc_spawner_level_multiplier: 2.0, ..std_params };
        let (_, _, cave_min, cave_max, _) = run_monte_carlo(&rag_entries, 0.0, &cave_mult, 2_000, 0xCAFE_0002);
        assert_eq!((cave_min, cave_max), (10, 300));

        let boss = BeginPlayLevelParams {
            use_fixed_spawn_level: true,
            absolute_base_level: 1,
            ..std_params
        };
        assert_eq!(simulate_begin_play_level(&boss, &rag_entries, 0.0, &mut rng), 1);

        eprintln!(
            "Monte-Carlo (N={ROLLS}, Diff=5.0): vanilla={van_avg:.1} ({van_120:.1}% >=120), \
             equal={eq_avg:.1} ({eq_120:.1}%), ragnarok={rag_avg:.1} ({rag_120:.1}%), \
             high={hi_avg:.1} ({hi_120:.1}%), tek_max={tek_max}, wyv_max={wyv_max}"
        );
    }
}
