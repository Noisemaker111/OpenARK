//! Pure policy, config parsing, coexistence rules, and eligibility filtering for OpenARK's
//! runtime auto-engram system.
//!
//! Zero hardcoded engram lists: the live engine reads `UPrimalGameData::EngramBlueprintEntries`
//! directly (base game + every loaded mod + OpenARK's own Shrink Gate / Wireless Power / Spell Book).
//!
//! Research note (2026-12-21):
//! - Stock `AShooterGameMode::bAutoUnlockAllEngrams` has zero native C++ reads in decompiled Win64
//!   `ShooterGameServer`; `EngramEntryAutoUnlocks` uses case-insensitive substring matching and
//!   ignores hidden/Tek/group rules and `PlayerState_EngramBlueprints` saves.
//! - Popular Workshop mods (`Auto Engrams!` `1428596566`, `Ez's Engram Unlocker`) are closed-source.
//! - `ArkServerApi/ASE-Plugins/AllEngrams` is MIT-licensed but Windows-only ArkApi C++, caches
//!   engrams once at `InitGame`, leaves `cost` uninitialized in `auto_detect` mode, skips hidden/Tek
//!   checks, and only hooks `ServerApplyLevelUp`.
//! - OpenARK therefore maintains its own pure-Rust implementation inside `livemods`.

use std::collections::{BTreeMap, HashSet};

#[cfg(target_os = "linux")]
mod live;
#[cfg(target_os = "linux")]
pub use live::{force_resync, tick};

/// Steam Workshop ID for `Auto Engrams!` by Chris (coexistence detection).
pub const AUTO_ENGRAMS_WORKSHOP_MOD_ID: u64 = 1428596566;

/// Returns enforced Workshop mods replaced by OpenARK that are still active ("always ours").
pub fn always_ours_violations(active_mods: &[u64]) -> Vec<&'static ark_contracts::paths::ReplacedWorkshopMod> {
    ark_contracts::paths::check_always_ours(active_mods)
}

/// Configured auto-engram mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// Disabled: OpenARK does not unlock engrams automatically.
    #[default]
    Off,
    /// Unlock eligible engrams whose effective required level `<=` player level.
    /// Tek/boss engrams stay gated unless `include_tek` is true.
    Level { include_tek: bool },
    /// Unlock every eligible visible non-excluded engram regardless of level, prerequisites,
    /// Tek/boss flag, or map engram group mask.
    All,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Level { .. } => "level",
            Mode::All => "all",
        }
    }

    pub fn is_enabled(self) -> bool {
        !matches!(self, Mode::Off)
    }

    pub fn include_tek(self) -> bool {
        match self {
            Mode::Off => false,
            Mode::Level { include_tek } => include_tek,
            Mode::All => true,
        }
    }
}

/// Complete resolved config for one server map.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Config {
    pub mode: Mode,
    /// Explicit exclusions (lowercase, supports `*` wildcards). Matches either the engram class
    /// name (`EngramEntry_*_C`) or the crafted item class name (`PrimalItem*_C`).
    pub exclude: Vec<String>,
    /// True when `mode` came from `bAutoUnlockAllEngrams` rather than `OpenARKAutoEngrams`.
    pub from_legacy_setting: bool,
    /// True when an existing Workshop auto-engram mod (`1428596566`) is active.
    pub workshop_mod_active: bool,
}

fn parse_bool(s: &str) -> bool {
    matches!(s.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes" | "on")
}

/// Parses an exclusion list (`a, b, c`); `none` means empty.
pub fn parse_exclude(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for item in raw.split(',') {
        let p = item.trim().to_ascii_lowercase();
        if !p.is_empty() && p != "none" && !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// Resolves config from lower-cased `live-settings.kv`, the server's `bAutoUnlockAllEngrams`
/// flag on `AShooterGameMode`, and `active_mods`.
pub fn resolve_config(
    raw_kv: &BTreeMap<String, String>,
    gm_auto_unlock: bool,
    active_mods: &[u64],
) -> Config {
    let workshop_mod_active = active_mods.contains(&AUTO_ENGRAMS_WORKSHOP_MOD_ID);
    let key_mode = ark_contracts::paths::LIVE_AUTO_ENGRAMS_KEY.to_ascii_lowercase();
    let key_excl = ark_contracts::paths::LIVE_AUTO_ENGRAMS_EXCLUDE_KEY.to_ascii_lowercase();
    let key_tek = ark_contracts::paths::LIVE_AUTO_ENGRAMS_TEK_KEY.to_ascii_lowercase();

    let exclude = raw_kv.get(&key_excl).map(|s| parse_exclude(s)).unwrap_or_default();
    let include_tek_opt = raw_kv.get(&key_tek).map(|s| parse_bool(s));

    if let Some(mode_raw) = raw_kv.get(&key_mode) {
        let m = match mode_raw.trim().to_ascii_lowercase().as_str() {
            "all" | "everything" | "force" => Mode::All,
            "level" | "levelup" | "level-up" | "level_up" | "on" | "true" | "1" => Mode::Level {
                include_tek: include_tek_opt.unwrap_or(false),
            },
            _ => Mode::Off,
        };
        return Config { mode: m, exclude, from_legacy_setting: false, workshop_mod_active };
    }

    // Legacy fallback: honor `bAutoUnlockAllEngrams=true` (in live-settings.kv or Game.ini),
    // unless Workshop `Auto Engrams!` (1428596566) is already active and handling unlocks.
    let kv_legacy = raw_kv.get("bautounlockallengrams").map(|s| parse_bool(s));
    let legacy_on = kv_legacy.unwrap_or(gm_auto_unlock);
    let mode = if legacy_on && !workshop_mod_active {
        Mode::Level { include_tek: include_tek_opt.unwrap_or(true) }
    } else {
        Mode::Off
    };
    Config { mode, exclude, from_legacy_setting: legacy_on, workshop_mod_active }
}

/// Simple case-insensitive glob matcher supporting `*` (any sequence of chars).
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<u8> = pattern.bytes().map(|b| b.to_ascii_lowercase()).collect();
    let t: Vec<u8> = text.bytes().map(|b| b.to_ascii_lowercase()).collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut match_ti = 0usize;
    while ti < t.len() {
        if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star = Some(pi);
            match_ti = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            match_ti += 1;
            ti = match_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

/// Pure metadata for one entry from `UPrimalGameData::EngramBlueprintEntries`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryMeta {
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

/// Why an entry is or isn't unlocked for a given player.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Unlock,
    SkipDisabled,
    SkipHidden,
    SkipRemapped,
    SkipExcluded,
    SkipTek,
    SkipLevel,
    SkipGroup,
}

/// Pure eligibility rule for one engram entry and one survivor.
pub fn decide(
    cfg: &Config,
    entry: &EntryMeta,
    player_level: i32,
    valid_groups_mask: i32,
) -> Decision {
    if !cfg.mode.is_enabled() {
        return Decision::SkipDisabled;
    }
    if entry.hidden {
        return Decision::SkipHidden;
    }
    if entry.remapped_away {
        return Decision::SkipRemapped;
    }
    if cfg.exclude.iter().any(|pat| {
        glob_match(pat, &entry.engram_class) || glob_match(pat, &entry.item_class)
    }) {
        return Decision::SkipExcluded;
    }
    match cfg.mode {
        Mode::Off => Decision::SkipDisabled,
        Mode::All => Decision::Unlock,
        Mode::Level { include_tek } => {
            if entry.is_tek && !include_tek {
                return Decision::SkipTek;
            }
            if entry.required_level > player_level {
                return Decision::SkipLevel;
            }
            // Match stock APrimalWorldSettings::IsEngramGroupValid (0 = all groups allowed).
            if valid_groups_mask != 0 && entry.engram_group_flag != 0 && (entry.engram_group_flag & valid_groups_mask) == 0 {
                return Decision::SkipGroup;
            }
            Decision::Unlock
        }
    }
}

/// Computes which entries must be unlocked for a player who currently knows `known_item_ptrs`.
/// Returns `(to_unlock, expected_count, already_had_count)`.
pub fn plan_for_player<'a>(
    cfg: &Config,
    catalog: &'a [EntryMeta],
    player_level: i32,
    valid_groups_mask: i32,
    known_item_ptrs: &HashSet<usize>,
) -> (Vec<&'a EntryMeta>, usize, usize) {
    let mut to_unlock = Vec::new();
    let mut seen = HashSet::new();
    let mut expected = 0usize;
    let mut already = 0usize;
    for entry in catalog {
        if entry.item_class_ptr == 0 || !seen.insert(entry.item_class_ptr) {
            continue;
        }
        if decide(cfg, entry, player_level, valid_groups_mask) != Decision::Unlock {
            continue;
        }
        expected += 1;
        if known_item_ptrs.contains(&entry.item_class_ptr) {
            already += 1;
        } else {
            to_unlock.push(entry);
        }
    }
    (to_unlock, expected, already)
}

/// Summary counters for the live catalog.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CatalogStats {
    pub total: usize,
    pub hidden: usize,
    pub remapped: usize,
    pub tek: usize,
}

pub fn catalog_stats(catalog: &[EntryMeta]) -> CatalogStats {
    let mut s = CatalogStats { total: catalog.len(), ..CatalogStats::default() };
    for e in catalog {
        if e.hidden {
            s.hidden += 1;
        }
        if e.remapped_away {
            s.remapped += 1;
        }
        if e.is_tek {
            s.tek += 1;
        }
    }
    s
}

/// Detects whether a player needs re-sync (new join, level change, Mindwipe/drop, or catalog/config change).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerSyncKey {
    pub player_state: usize,
    pub level: i32,
    pub known_count: usize,
    pub catalog_gen: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(idx: i32, name: &str, item: &str, lvl: i32) -> EntryMeta {
        EntryMeta {
            engram_index: idx,
            engram_class: name.into(),
            item_class_ptr: 0x10000 + (idx as usize) * 8,
            item_class: item.into(),
            required_level: lvl,
            required_points: 10,
            hidden: false,
            remapped_away: false,
            is_tek: false,
            engram_group_flag: 1,
            give_blueprint: false,
        }
    }

    #[test]
    fn resolves_explicit_and_legacy_modes_with_workshop_coexistence() {
        let empty = BTreeMap::new();
        assert_eq!(resolve_config(&empty, false, &[]).mode, Mode::Off);
        // Legacy bAutoUnlockAllEngrams turns on Level { include_tek: true }.
        assert_eq!(
            resolve_config(&empty, true, &[]).mode,
            Mode::Level { include_tek: true }
        );
        // When Workshop Auto Engrams! (1428596566) is active, legacy fallback stands down.
        let c = resolve_config(&empty, true, &[AUTO_ENGRAMS_WORKSHOP_MOD_ID]);
        assert_eq!(c.mode, Mode::Off);
        assert!(c.workshop_mod_active);
        // Explicit OpenARKAutoEngrams overrides legacy and workshop coexistence.
        let mut kv = BTreeMap::new();
        kv.insert("openarkautoengrams".into(), "level".into());
        kv.insert("openarkautoengramsexclude".into(), "EngramEntry_Tek*, EngramEntry_MetalGate_C".into());
        let c = resolve_config(&kv, false, &[AUTO_ENGRAMS_WORKSHOP_MOD_ID]);
        assert_eq!(c.mode, Mode::Level { include_tek: false });
        assert_eq!(c.exclude, vec!["engramentry_tek*", "engramentry_metalgate_c"]);
        kv.insert("openarkautoengramsincludetek".into(), "true".into());
        assert_eq!(resolve_config(&kv, false, &[]).mode, Mode::Level { include_tek: true });
        kv.insert("openarkautoengrams".into(), "all".into());
        assert_eq!(resolve_config(&kv, false, &[]).mode, Mode::All);
    }

    #[test]
    fn glob_matches_case_insensitively_with_wildcards() {
        assert!(glob_match("engramentry_tek*", "EngramEntry_TekRifle_C"));
        assert!(glob_match("*splus*", "EngramEntry_Wall_SPlus_C"));
        assert!(glob_match("EngramEntry_MetalGate_C", "engramentry_metalgate_c"));
        assert!(!glob_match("engramentry_tek*", "EngramEntry_WoodWall_C"));
        assert!(glob_match("*", "anything"));
    }

    #[test]
    fn decide_respects_hidden_remapped_excluded_tek_level_and_groups() {
        let level_no_tek = Config {
            mode: Mode::Level { include_tek: false },
            exclude: vec!["engramentry_banned*".into(), "primalitem_secret_c".into()],
            ..Config::default()
        };
        let all_cfg = Config { mode: Mode::All, exclude: level_no_tek.exclude.clone(), ..Config::default() };

        let mut hidden = entry(1, "EngramEntry_WoodWall_C", "PrimalItemStructure_WoodWall_C", 1);
        hidden.hidden = true;
        assert_eq!(decide(&level_no_tek, &hidden, 100, 0), Decision::SkipHidden);
        assert_eq!(decide(&all_cfg, &hidden, 1, 0), Decision::SkipHidden);

        let mut remapped = entry(2, "EngramEntry_StoneWall_C", "PrimalItemStructure_StoneWall_C", 1);
        remapped.remapped_away = true;
        assert_eq!(decide(&level_no_tek, &remapped, 100, 0), Decision::SkipRemapped);
        assert_eq!(decide(&all_cfg, &remapped, 1, 0), Decision::SkipRemapped);

        let excl_e = entry(3, "EngramEntry_BannedGun_C", "PrimalItem_Gun_C", 1);
        assert_eq!(decide(&all_cfg, &excl_e, 100, 0), Decision::SkipExcluded);
        let excl_i = entry(4, "EngramEntry_Other_C", "PrimalItem_Secret_C", 1);
        assert_eq!(decide(&level_no_tek, &excl_i, 100, 0), Decision::SkipExcluded);

        let mut tek = entry(5, "EngramEntry_TekRifle_C", "PrimalItem_TekRifle_C", 1);
        tek.is_tek = true;
        assert_eq!(decide(&level_no_tek, &tek, 100, 0), Decision::SkipTek);
        assert_eq!(decide(&all_cfg, &tek, 1, 0), Decision::Unlock);

        let high = entry(6, "EngramEntry_ShrinkGate_C", "PrimalItemStructure_MetalGate_C", 75);
        assert_eq!(decide(&level_no_tek, &high, 50, 0), Decision::SkipLevel);
        assert_eq!(decide(&level_no_tek, &high, 75, 0), Decision::Unlock);
        assert_eq!(decide(&all_cfg, &high, 1, 0), Decision::Unlock);

        let mut other_map = entry(7, "EngramEntry_SEItem_C", "PrimalItem_SE_C", 5);
        other_map.engram_group_flag = 2;
        assert_eq!(decide(&level_no_tek, &other_map, 100, 1), Decision::SkipGroup);
        assert_eq!(decide(&level_no_tek, &other_map, 100, 3), Decision::Unlock);
        assert_eq!(decide(&all_cfg, &other_map, 1, 1), Decision::Unlock);
    }

    #[test]
    fn plan_deduplicates_and_skips_already_known_engrams() {
        let cfg = Config { mode: Mode::Level { include_tek: false }, ..Config::default() };
        let e1 = entry(1, "EngramEntry_A_C", "PrimalItem_A_C", 1);
        let e1_dup = entry(1, "EngramEntry_A_C", "PrimalItem_A_C", 1);
        let e2 = entry(2, "EngramEntry_B_C", "PrimalItem_B_C", 10);
        let e3 = entry(3, "EngramEntry_C_C", "PrimalItem_C_C", 20);
        let known = HashSet::from([e1.item_class_ptr]);
        let catalog = [e1, e1_dup, e2.clone(), e3];
        let (to_unlock, expected, already) = plan_for_player(&cfg, &catalog, 15, 0, &known);
        assert_eq!(expected, 2);
        assert_eq!(already, 1);
        assert_eq!(to_unlock.len(), 1);
        assert_eq!(to_unlock[0].engram_class, e2.engram_class);
    }

    #[test]
    fn shrink_gate_unhide_becomes_eligible_without_hardcoding() {
        let cfg = Config { mode: Mode::Level { include_tek: false }, ..Config::default() };
        let mut gate = entry(42, "EngramEntry_MetalGate_C", "PrimalItemStructure_MetalGate_C", 75);
        gate.hidden = true;
        assert_eq!(decide(&cfg, &gate, 80, 0), Decision::SkipHidden);
        // Once Shrink Gate un-hides it via OverrideEngramEntries:
        gate.hidden = false;
        assert_eq!(decide(&cfg, &gate, 74, 0), Decision::SkipLevel);
        assert_eq!(decide(&cfg, &gate, 75, 0), Decision::Unlock);
    }
}
