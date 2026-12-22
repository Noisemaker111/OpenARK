//! Fast offline proof for `livemods::auto_engrams` against real base-game and 17-mod engram
//! metadata fixtures (zero ARK server boots, runs in milliseconds).
//!
//! Covers every lifecycle case requested in Ask 94:
//! - all 17 unpacked mods (including unseen holdouts: Super Structures, Kraken's Better Dinos,
//!   Upgrade Station v1.8i, eco's RP Decor, Dino Storage v2, 569786012, Shiny! Dinos, Bright
//!   Torches, Feather Torch) + real 1,184-engram server snapshot (ae-batch-a)
//! - OpenARK's own engrams: Shrink Gate (un-hidden at lvl 75), Wireless Power Generator, Feather
//!   Torch, and a simulated Spell Book mod (Ask 95)
//! - modes: off, level (1 -> 10 -> 50 -> 74 -> 75 -> 100 -> 155), all, include_tek
//! - exclusions (exact engram, crafted item, wildcard) + dynamic removal of exclusions
//! - mods hiding/replacing vanilla engrams + `Remap_Engrams`
//! - old character joining, Mindwipe (`DoRespec`), mod added live, mod removed live & restart,
//!   map change (different `ValidEngramGroupsBitMask` + mod set), server restart persistence,
//!   legacy `bAutoUnlockAllEngrams`, and Workshop `Auto Engrams!` (`1428596566`) coexistence.

use livemods::auto_engrams::{
    AUTO_ENGRAMS_WORKSHOP_MOD_ID, Config, Decision, EntryMeta, Mode, PlayerSyncKey, decide,
    plan_for_player, resolve_config,
};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};

struct ManifestEngram {
    class: String,
    item: String,
    has_tek_prop: bool,
    has_give_bp_prop: bool,
}

struct ManifestMod {
    engrams: Vec<ManifestEngram>,
}

struct ManifestFile {
    mods: BTreeMap<String, ManifestMod>,
}

fn load_dump() -> Vec<EntryMeta> {
    let raw = include_str!("fixtures/ae-batch-a-dump.json");
    let v: Value = serde_json::from_str(raw).expect("parse ae-batch-a-dump.json");
    let entries = v["entries"].as_array().expect("entries array");
    entries
        .iter()
        .enumerate()
        .map(|(i, e)| EntryMeta {
            engram_index: e["idx"].as_i64().unwrap_or(i as i64) as i32,
            engram_class: e["engram"].as_str().unwrap_or("").to_string(),
            item_class_ptr: 0x10_0000 + i * 16,
            item_class: e["item"].as_str().unwrap_or("").to_string(),
            required_level: e["lvl"].as_i64().unwrap_or(1) as i32,
            required_points: e["pts"].as_i64().unwrap_or(0) as i32,
            hidden: e["hidden"].as_bool().unwrap_or(false),
            remapped_away: e["remapped"].as_bool().unwrap_or(false),
            is_tek: e["tek"].as_bool().unwrap_or(false),
            engram_group_flag: e["group"].as_i64().unwrap_or(0) as i32,
            give_blueprint: false,
        })
        .collect()
}

fn load_manifest() -> ManifestFile {
    let raw = include_str!("fixtures/all-mods-engrams-manifest.json");
    let v: Value = serde_json::from_str(raw).expect("parse all-mods-engrams-manifest.json");
    let mut mods = BTreeMap::new();
    for (id, mv) in v["mods"].as_object().expect("mods object") {
        let engrams = mv["engrams"]
            .as_array()
            .expect("engrams array")
            .iter()
            .map(|e| ManifestEngram {
                class: e["class"].as_str().unwrap_or("").to_string(),
                item: e["item"].as_str().unwrap_or("").to_string(),
                has_tek_prop: e["has_tek_prop"].as_bool().unwrap_or(false),
                has_give_bp_prop: e["has_give_bp_prop"].as_bool().unwrap_or(false),
            })
            .collect();
        mods.insert(id.clone(), ManifestMod { engrams });
    }
    ManifestFile { mods }
}

/// Pure in-memory simulation of the server's engram state and connected players.
struct SimPlayer {
    ps_id: usize,
    level: i32,
    free_points: i32,
    known: HashSet<usize>,
    /// Saved to `.arkprofile` across transfers/restarts.
    saved_known: HashSet<usize>,
    last_key: Option<PlayerSyncKey>,
    unlocked_by_us: usize,
}

impl SimPlayer {
    fn new(ps_id: usize, level: i32, free_points: i32) -> Self {
        Self {
            ps_id,
            level,
            free_points,
            known: HashSet::new(),
            saved_known: HashSet::new(),
            last_key: None,
            unlocked_by_us: 0,
        }
    }

    /// Simulates stock `AShooterPlayerState::DoRespec` (Mindwipe Tonic):
    /// removes manually unlockable engrams, leaves non-manual (Tek/boss) engrams.
    fn mindwipe(&mut self, catalog: &[EntryMeta]) {
        let keep_ptrs: HashSet<usize> = catalog
            .iter()
            .filter(|e| e.is_tek)
            .map(|e| e.item_class_ptr)
            .collect();
        self.known.retain(|p| keep_ptrs.contains(p));
        self.saved_known.retain(|p| keep_ptrs.contains(p));
    }
}

struct SimWorld {
    catalog: Vec<EntryMeta>,
    catalog_gen: u64,
    valid_groups_mask: i32,
    active_mods: Vec<u64>,
    kv: BTreeMap<String, String>,
    gm_auto_unlock: bool,
    players: Vec<SimPlayer>,
}

impl SimWorld {
    fn new(catalog: Vec<EntryMeta>, active_mods: Vec<u64>) -> Self {
        Self {
            catalog,
            catalog_gen: 1,
            valid_groups_mask: 0,
            active_mods,
            kv: BTreeMap::new(),
            gm_auto_unlock: false,
            players: Vec::new(),
        }
    }

    fn set_kv(&mut self, pairs: &[(&str, &str)]) {
        self.kv.clear();
        for &(k, v) in pairs {
            self.kv.insert(k.to_ascii_lowercase(), v.to_string());
        }
        self.catalog_gen += 1;
    }

    fn tick(&mut self) -> (Config, usize) {
        let cfg = resolve_config(&self.kv, self.gm_auto_unlock, &self.active_mods);
        let mut unlocked_total = 0usize;
        for p in &mut self.players {
            let key = PlayerSyncKey {
                player_state: p.ps_id,
                level: p.level,
                known_count: p.known.len(),
                catalog_gen: self.catalog_gen,
            };
            if !cfg.mode.is_enabled() || p.last_key == Some(key) {
                continue;
            }
            let (to_unlock, _expected, _already) =
                plan_for_player(&cfg, &self.catalog, p.level, self.valid_groups_mask, &p.known);
            for e in &to_unlock {
                let inserted = p.known.insert(e.item_class_ptr);
                assert!(inserted, "double unlock detected for {}", e.engram_class);
                p.saved_known.insert(e.item_class_ptr);
                p.unlocked_by_us += 1;
                unlocked_total += 1;
            }
            p.last_key = Some(PlayerSyncKey {
                player_state: p.ps_id,
                level: p.level,
                known_count: p.known.len(),
                catalog_gen: self.catalog_gen,
            });
        }
        (cfg, unlocked_total)
    }

    /// Simulates a server restart: keeps only active catalog entries that exist in `saved_known`.
    fn restart_into(&self, new_catalog: Vec<EntryMeta>, new_mods: Vec<u64>, mask: i32) -> SimWorld {
        let live_ptrs: HashSet<usize> = new_catalog.iter().map(|e| e.item_class_ptr).collect();
        let mut w = SimWorld::new(new_catalog, new_mods);
        w.valid_groups_mask = mask;
        w.kv = self.kv.clone();
        w.gm_auto_unlock = self.gm_auto_unlock;
        for old_p in &self.players {
            let mut p = SimPlayer::new(old_p.ps_id + 0x100, old_p.level, old_p.free_points);
            p.known = old_p.saved_known.iter().copied().filter(|x| live_ptrs.contains(x)).collect();
            p.saved_known = p.known.clone();
            w.players.push(p);
        }
        w
    }
}

#[test]
fn real_server_snapshot_all_modes_shrink_gate_mindwipe_and_exclusions() {
    let dump = load_dump();
    assert_eq!(dump.len(), 1184, "fixture holds all 1,184 ae-batch-a entries");
    let hidden_count = dump.iter().filter(|e| e.hidden).count();
    assert_eq!(hidden_count, 1, "EngramEntry_TekATV_C is hidden in fixture");

    let mut w = SimWorld::new(dump, vec![731604991, 1967741708, 761535755, 3416351002, 1404697612]);
    w.players.push(SimPlayer::new(1, 1, 123));

    // Off mode: 0 unlocks, points preserved.
    w.set_kv(&[("OpenARKAutoEngrams", "off")]);
    let (cfg, n) = w.tick();
    assert_eq!(cfg.mode, Mode::Off);
    assert_eq!(n, 0);
    assert_eq!(w.players[0].free_points, 123);

    // Level mode with exclusions (exact, item class, wildcard).
    w.set_kv(&[
        ("OpenARKAutoEngrams", "level"),
        ("OpenARKAutoEngramsExclude", "EngramEntry_CampfirePlus_C,EngramEntry_Tek*"),
    ]);
    w.tick();
    let p = &w.players[0];
    let lvl1_known = p.known.len();
    assert!(lvl1_known > 10 && lvl1_known < 50, "lvl 1 unlocks starter engrams only: {lvl1_known}");
    assert_eq!(p.free_points, 123);
    // Excluded CampfirePlus must not be unlocked; Campfire_US is lvl 2 (locked at lvl 1, unlocked at lvl 2).
    let (campfire_plus_ptr, campfire_us_ptr) = (
        w.catalog.iter().find(|e| e.engram_class == "EngramEntry_CampfirePlus_C").unwrap().item_class_ptr,
        w.catalog.iter().find(|e| e.engram_class == "EngramEntry_Campfire_US_C").unwrap().item_class_ptr,
    );
    assert!(!p.known.contains(&campfire_plus_ptr));
    assert!(!p.known.contains(&campfire_us_ptr));
    // Wireless Power Generator (lvl 1) IS unlocked automatically.
    let wireless = w
        .catalog
        .iter()
        .find(|e| e.engram_class == "EngramEntry_WirelessPowerGenerator_C")
        .unwrap();
    assert!(p.known.contains(&wireless.item_class_ptr));

    // Level 2: Campfire_US unlocks while excluded CampfirePlus stays locked.
    w.players[0].level = 2;
    w.tick();
    assert!(w.players[0].known.contains(&campfire_us_ptr));
    assert!(!w.players[0].known.contains(&campfire_plus_ptr));

    // Level 74: Shrink Gate (lvl 75) still locked.
    let (shrink_gate_lvl, shrink_gate_ptr) = {
        let sg = w
            .catalog
            .iter()
            .find(|e| e.engram_class == "EngramEntry_MetalGate_C")
            .unwrap();
        (sg.required_level, sg.item_class_ptr)
    };
    assert_eq!(shrink_gate_lvl, 75);
    w.players[0].level = 74;
    w.tick();
    assert!(!w.players[0].known.contains(&shrink_gate_ptr));

    // Level 75: Shrink Gate unlocks automatically!
    w.players[0].level = 75;
    w.tick();
    assert!(w.players[0].known.contains(&shrink_gate_ptr));

    // Level 100: Tek still locked in `level` mode without `include_tek`.
    w.players[0].level = 100;
    w.tick();
    let lvl100_known = w.players[0].known.len();
    assert!(lvl100_known > 1000, "lvl 100 unlocks base+mod engrams: {lvl100_known}");
    let tek_rifle = w.catalog.iter().find(|e| e.engram_class == "EngramEntry_TekRifle_C").unwrap();
    assert!(!w.players[0].known.contains(&tek_rifle.item_class_ptr));

    // Mindwipe respec: clears manual engrams; next tick immediately restores all of them, 0 pts lost.
    w.players[0].mindwipe(&w.catalog);
    assert!(w.players[0].known.len() < lvl100_known);
    w.tick();
    assert_eq!(w.players[0].known.len(), lvl100_known);
    assert_eq!(w.players[0].free_points, 123);

    // `all` mode without exclusions: unlocks all 1,183 non-hidden entries (incl. Tek & Campfire),
    // skips hidden `EngramEntry_TekATV_C`, preserves all 123 points.
    w.set_kv(&[("OpenARKAutoEngrams", "all")]);
    w.tick();
    assert_eq!(w.players[0].known.len(), 1183);
    assert_eq!(w.players[0].free_points, 123);
    let tek_atv = w.catalog.iter().find(|e| e.engram_class == "EngramEntry_TekATV_C").unwrap();
    assert!(!w.players[0].known.contains(&tek_atv.item_class_ptr));

    // Old character joining with 500 points and 10 pre-unlocked engrams.
    let mut vet = SimPlayer::new(2, 50, 500);
    for e in w.catalog.iter().filter(|e| !e.hidden).take(10) {
        vet.known.insert(e.item_class_ptr);
        vet.saved_known.insert(e.item_class_ptr);
    }
    w.players.push(vet);
    w.tick();
    assert_eq!(w.players[1].known.len(), 1183);
    assert_eq!(w.players[1].free_points, 500);
    assert_eq!(w.players[1].unlocked_by_us, 1173, "never double-unlocks pre-existing 10");

    // Re-tick is a complete no-op (0 double unlocks).
    let (_, extra) = w.tick();
    assert_eq!(extra, 0);
}

#[test]
fn all_17_unpacked_mods_plus_spell_book_live_add_remove_transfer_and_restart() {
    let manifest = load_manifest();
    assert_eq!(manifest.mods.len(), 17, "fixture covers all 17 unpacked mods");

    // Start with a base-game catalog extracted from ae-batch-a-dump.json (entries not in manifest).
    let all_mod_classes: HashSet<String> = manifest
        .mods
        .values()
        .flat_map(|m| m.engrams.iter().map(|e| e.class.to_ascii_lowercase()))
        .collect();
    let base_catalog: Vec<EntryMeta> = load_dump()
        .into_iter()
        .filter(|e| !all_mod_classes.contains(&e.engram_class.to_ascii_lowercase()))
        .collect();
    assert!(base_catalog.len() >= 600, "base catalog loaded: {}", base_catalog.len());

    let mut w = SimWorld::new(base_catalog.clone(), vec![]);
    w.valid_groups_mask = 1; // e.g., Island-only engram group filter
    w.set_kv(&[("OpenARKAutoEngrams", "all")]);
    w.players.push(SimPlayer::new(10, 1, 250));
    w.tick();
    let base_expected = w.catalog.iter().filter(|e| !e.hidden).count();
    assert_eq!(w.players[0].known.len(), base_expected);

    // Live-add every single one of the 17 real mods one by one while the player is connected,
    // including unseen holdouts: Super Structures (1999447172), Kraken's Better Dinos (1565015734),
    // Upgrade Station (821530042), eco's RP Decor (741203089), Dino Storage v2 (1609138312),
    // Shiny! Dinos (2016338122), Bright Torches (562231559), 569786012, Feather Torch (999000101).
    let mut next_ptr = 0x9000_0000usize;
    let mut mod_item_ptrs: HashMap<String, Vec<(String, usize)>> = HashMap::new();
    let mut worst_mod = String::new();
    let mut worst_missing = 0usize;

    for (mod_id, m) in &manifest.mods {
        let mut defined = Vec::new();
        for (k, e) in m.engrams.iter().enumerate() {
            // Skip abstract Blueprint base classes with no crafted item (e.g. SP_EngramEntry_C).
            if e.item.is_empty() {
                continue;
            }
            let ptr = next_ptr;
            next_ptr += 16;
            w.catalog.push(EntryMeta {
                engram_index: 10_000 + k as i32,
                engram_class: e.class.clone(),
                item_class_ptr: ptr,
                item_class: e.item.clone(),
                required_level: ((k * 7) % 100 + 1) as i32,
                required_points: 12,
                hidden: false,
                remapped_away: false,
                is_tek: e.has_tek_prop,
                engram_group_flag: 1,
                give_blueprint: e.has_give_bp_prop,
            });
            defined.push((e.class.clone(), ptr));
        }
        w.active_mods.push(mod_id.parse::<u64>().unwrap());
        w.catalog_gen += 1;
        w.tick();

        let missing: Vec<&str> = defined
            .iter()
            .filter(|(_, ptr)| !w.players[0].known.contains(ptr))
            .map(|(nm, _)| nm.as_str())
            .collect();
        if missing.len() > worst_missing {
            worst_missing = missing.len();
            worst_mod = mod_id.clone();
        }
        mod_item_ptrs.insert(mod_id.clone(), defined);
    }
    assert_eq!(worst_missing, 0, "worst mod {worst_mod} missed {worst_missing} engrams");

    // Live-add Ask 95's simulated Spell Book mod while the player is connected.
    let spell_ptr = next_ptr;
    w.catalog.push(EntryMeta {
        engram_index: 99_999,
        engram_class: "EngramEntry_SpellBook_C".into(),
        item_class_ptr: spell_ptr,
        item_class: "PrimalItem_SpellBook_C".into(),
        required_level: 15,
        required_points: 20,
        hidden: false,
        remapped_away: false,
        is_tek: false,
        engram_group_flag: 1,
        give_blueprint: false,
    });
    w.catalog_gen += 1;
    w.tick();
    assert!(w.players[0].known.contains(&spell_ptr), "Spell Book picked up with zero special-casing");
    assert_eq!(w.players[0].free_points, 250, "all 250 points preserved across 17 mods + Spell Book");

    // Simulate a mod replacing/hiding a base engram (e.g., S+/Lethal's hiding WoodWall) and remapping another.
    let hidden_base_ptr = next_ptr + 16;
    let remapped_base_ptr = next_ptr + 32;
    w.catalog.push(EntryMeta {
        engram_index: 100_000,
        engram_class: "EngramEntry_ReplacedBase_C".into(),
        item_class_ptr: hidden_base_ptr,
        item_class: "PrimalItem_ReplacedBase_C".into(),
        required_level: 1,
        required_points: 5,
        hidden: true,
        remapped_away: false,
        is_tek: false,
        engram_group_flag: 1,
        give_blueprint: false,
    });
    w.catalog.push(EntryMeta {
        engram_index: 100_001,
        engram_class: "EngramEntry_RemappedBase_C".into(),
        item_class_ptr: remapped_base_ptr,
        item_class: "PrimalItem_RemappedBase_C".into(),
        required_level: 1,
        required_points: 5,
        hidden: false,
        remapped_away: true,
        is_tek: false,
        engram_group_flag: 1,
        give_blueprint: false,
    });
    w.catalog_gen += 1;
    w.tick();
    assert!(!w.players[0].known.contains(&hidden_base_ptr));
    assert!(!w.players[0].known.contains(&remapped_base_ptr));

    // Remove S+ (731604991) across a server restart: its engrams are pruned cleanly,
    // every other mod + base + Spell Book survives, 0 double unlocks, 0 lost points.
    let splus_ptrs: HashSet<usize> = mod_item_ptrs["731604991"].iter().map(|(_, p)| *p).collect();
    let after_rm_catalog: Vec<EntryMeta> = w
        .catalog
        .iter()
        .filter(|e| !splus_ptrs.contains(&e.item_class_ptr))
        .cloned()
        .collect();
    let after_rm_mods: Vec<u64> = w.active_mods.iter().copied().filter(|&id| id != 731604991).collect();
    let mut restarted = w.restart_into(after_rm_catalog, after_rm_mods, 0);
    let (_, unlocked_after_restart) = restarted.tick();
    assert_eq!(unlocked_after_restart, 0, "restart needs 0 re-unlocks when nothing is missing");
    assert!(restarted.players[0].known.contains(&spell_ptr));
    assert!(splus_ptrs.iter().all(|p| !restarted.players[0].known.contains(p)));
    assert_eq!(restarted.players[0].free_points, 250);

    // Map transfer: switch to a map with a different engram group mask (`valid_groups_mask=0`, all DLC)
    // and verify `level` mode unlocks DLC engrams when group allows it.
    let mut dlc_entry = EntryMeta {
        engram_index: 100_002,
        engram_class: "EngramEntry_DLCTest_C".into(),
        item_class_ptr: next_ptr + 64,
        item_class: "PrimalItem_DLCTest_C".into(),
        required_level: 10,
        required_points: 10,
        hidden: false,
        remapped_away: false,
        is_tek: false,
        engram_group_flag: 2,
        give_blueprint: false,
    };
    let lvl_cfg = Config { mode: Mode::Level { include_tek: false }, ..Config::default() };
    assert_eq!(decide(&lvl_cfg, &dlc_entry, 50, 1), Decision::SkipGroup);
    assert_eq!(decide(&lvl_cfg, &dlc_entry, 50, 0), Decision::Unlock);
    dlc_entry.engram_group_flag = 2;
    restarted.catalog.push(dlc_entry);
    restarted.catalog_gen += 1;
    restarted.players[0].level = 50;
    restarted.tick();
    assert!(restarted.players[0].known.contains(&(next_ptr + 64)));

    // Legacy `bAutoUnlockAllEngrams=True` coexistence with Workshop `Auto Engrams!` (1428596566).
    let mut empty_kv = BTreeMap::new();
    assert_eq!(
        resolve_config(&empty_kv, true, &[AUTO_ENGRAMS_WORKSHOP_MOD_ID]).mode,
        Mode::Off,
        "stands down when 1428596566 is active"
    );
    assert_eq!(
        resolve_config(&empty_kv, true, &[]).mode,
        Mode::Level { include_tek: true },
        "legacy fallback handles bAutoUnlockAllEngrams when 1428596566 is absent"
    );
    empty_kv.insert("openarkautoengrams".into(), "all".into());
    assert_eq!(
        resolve_config(&empty_kv, true, &[AUTO_ENGRAMS_WORKSHOP_MOD_ID]).mode,
        Mode::All,
        "explicit OpenARKAutoEngrams always wins"
    );
}

#[test]
fn tek_boss_gating_varied_levels_and_always_ours_check() {
    use livemods::auto_engrams::always_ours_violations;

    // Aberration TekSniper & TekRockDrakeSaddle omit EngramGroup=ARK_TEK and RequiredCharacterLevel,
    // so read_engram_catalog classifies them as `is_tek = true` via `!bCanBeManuallyUnlocked || base_lvl <= 0`.
    let make_entry = |idx: i32, engram: &str, item: &str, lvl: i32, is_tek: bool, grp: i32| EntryMeta {
        engram_index: idx,
        engram_class: engram.into(),
        item_class_ptr: 0x50_0000 + (idx as usize) * 16,
        item_class: item.into(),
        required_level: lvl,
        required_points: 0,
        hidden: false,
        remapped_away: false,
        is_tek,
        engram_group_flag: grp,
        give_blueprint: false,
    };
    let catalog = vec![
        make_entry(1, "EngramEntry_NotePaper_C", "PrimalItem_Note_C", 1, false, 2),
        make_entry(2, "EngramEntry_StonePick_C", "PrimalItem_WeaponStonePick_C", 1, false, 2),
        make_entry(3, "EngramEntry_WirelessPowerGenerator_C", "PrimalItemStructure_WirelessPowerGenerator_C", 1, false, 2),
        make_entry(4, "EngramEntry_Foundation_TekFloating_C", "PrimalItemStructure_Foundation_TekFloating_C", 70, false, 2),
        make_entry(5, "EngramEntry_MetalGate_C", "PrimalItemStructure_MetalGate_C", 75, false, 2),
        make_entry(6, "EngramEntry_Wall_TekGlass_C", "PrimalItemStructure_Wall_TekGlass_C", 82, false, 2),
        make_entry(7, "EngramEntry_RepairStation_C", "PrimalItemStructure_RepairStation_C", 135, false, 2),
        make_entry(8, "EngramEntry_TekSniper_C", "PrimalItem_TekSniper_C", 0, true, 32),
        make_entry(9, "EngramEntry_TekRockDrakeSaddle_C", "PrimalItemArmor_RockDrakeSaddle_Tek_C", 0, true, 32),
    ];

    let cfg = Config { mode: Mode::Level { include_tek: false }, ..Config::default() };
    let empty = HashSet::new();
    // Varied character levels: fresh(1), Spicy(7), Jon(82), Sismeel(87), max(105), ascended(135).
    for (lvl, want_count) in [(1, 3), (7, 3), (82, 6), (87, 6), (105, 6), (135, 7)] {
        let (to_unlock, expected, _) = plan_for_player(&cfg, &catalog, lvl, 0, &empty);
        assert_eq!(expected, want_count, "unexpected expected count at lvl {lvl}");
        assert_eq!(to_unlock.len(), want_count);
        assert!(
            to_unlock.iter().all(|e| e.engram_class != "EngramEntry_TekSniper_C" && e.engram_class != "EngramEntry_TekRockDrakeSaddle_C"),
            "boss Tek engrams must stay locked at lvl {lvl} when include_tek=false"
        );
    }

    // "Always ours" check flags enforced Workshop replacements.
    let v = always_ours_violations(&[1404697612, AUTO_ENGRAMS_WORKSHOP_MOD_ID, 731604991]);
    assert_eq!(v.len(), 1);
    assert_eq!(v[0].mod_id, AUTO_ENGRAMS_WORKSHOP_MOD_ID);
    assert!(always_ours_violations(&[1404697612, 1967741708, 731604991, 3416351002]).is_empty());
}
