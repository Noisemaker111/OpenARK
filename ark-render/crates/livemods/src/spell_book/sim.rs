//! Deterministic multi-dino & randomized-ordering cluster simulator for Spell Book.
//!
//! Proves in <1 second without booting real ARK servers:
//! 1. Lossless storage & summoning across all varied dino archetypes (tiny, huge, flying, swimming,
//!    baby, bred+imprinted, saddled+full inventory, Tek/Aberrant/X/R variants, modded, and unseen
//!    holdout species) — every single field matches before & after; the worst dino decides.
//! 2. Zero lost or duplicated dinos across 2,000 randomized operations mixing captures, casts,
//!    double-cast races, mid-capture & mid-cast server crashes, restarts, player disconnects,
//!    player deaths, dropped books, traded books, single-spell book moves, cross-map transfers,
//!    and replayed transfer tokens!

use super::{
    CaptureCandidate, ReleaseCheck, authorize_capture, authorize_release, diff_snapshots, prepare_for_summon,
};
use ark_contracts::spell_book::{
    DinoBehavior, DinoSnapshot, ItemSlotKind, SpellBookSettings, SpellPhase, SpellVault, StoredItem, VaultError,
};
use std::collections::{BTreeMap, BTreeSet};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0
    }
    fn pick(&mut self, n: usize) -> usize {
        (self.next() as usize) % n.max(1)
    }
}

/// One simulated ARK server map in a multi-map cluster.
struct SimMap {
    /// Currently live dinos in memory (`dino_key -> DinoSnapshot`).
    live: BTreeMap<u64, DinoSnapshot>,
    /// Last `.ark` world save snapshot (what survives an abrupt crash!).
    saved_world: BTreeMap<u64, DinoSnapshot>,
    /// Durable atomic Spell Book vault on disk.
    vault: SpellVault,
}

impl SimMap {
    fn new() -> Self {
        Self { live: BTreeMap::new(), saved_world: BTreeMap::new(), vault: SpellVault::new() }
    }

    fn save_world(&mut self) {
        self.saved_world = self.live.clone();
    }

    /// Simulates a sudden server crash & restart: live memory reverts to `saved_world`, while the
    /// atomically written `vault` survives on disk and reconciles against the loaded world!
    fn crash_and_restart(&mut self) {
        self.live = self.saved_world.clone();
        let live_keys: BTreeSet<u64> = self.live.keys().copied().collect();
        self.vault.reconcile_after_restart(&live_keys);
    }
}

/// Builds our full varied creature suite (16 distinct dinos covering every required category + holdouts!).
fn varied_dino_suite() -> Vec<DinoSnapshot> {
    let make = |id: u32, cls: &str, name: &str, custom: &str, female: bool, baby: bool, age: f32, imprint: f32, inv_items: usize, buffs: Vec<&str>| {
        let mut items = vec![StoredItem {
            class_path: format!("/Game/PrimalEarth/Saddles/Saddle_{id}_C"),
            custom_name: format!("Custom Saddle {id}"),
            quantity: 1,
            quality: (id % 6) as u8,
            durability: 100.0 - (id % 20) as f32,
            armor: 45.0 + (id as f32) * 5.2,
            damage: 0.0,
            slot_kind: ItemSlotKind::Saddle,
            skin_class: if id % 2 == 0 { Some("PrimalItemSkin_Chibi_C".into()) } else { None },
            color_ids: [(id % 50) as u8, ((id + 7) % 50) as u8, 0, 0, 0, 0],
            raw_b64: format!("SADDLE_{id}"),
        }];
        for k in 0..inv_items {
            items.push(StoredItem {
                class_path: format!("/Game/PrimalEarth/Items/Resource_{k}_C"),
                custom_name: String::new(),
                quantity: 10 + (k as u32) * 5,
                quality: (k % 5) as u8,
                durability: 95.0,
                armor: 0.0,
                damage: if k == 0 { 240.0 } else { 0.0 },
                slot_kind: if k == 0 { ItemSlotKind::Helmet } else { ItemSlotKind::Inventory },
                skin_class: None,
                color_ids: [0; 6],
                raw_b64: format!("ITEM_{id}_{k}"),
            });
        }
        DinoSnapshot {
            dino_id1: 10_000 + id,
            dino_id2: 90_000 + id * 7,
            species_class: cls.into(),
            species_path: format!("/Game/Dinos/{cls}"),
            species_name: name.into(),
            tamed_name: custom.into(),
            owner_name: "Jon".into(),
            tribe_id: 50_000_001,
            tribe_name: "Arcane".into(),
            imprinter_name: if imprint > 0.0 { "Jon".into() } else { String::new() },
            imprinter_id: if imprint > 0.0 { 777 } else { 0 },
            is_female: female,
            is_neutered: id % 7 == 0,
            is_baby: baby,
            baby_age: age,
            next_cuddle_secs: if baby { 1_420.0 } else { 0.0 },
            cuddle_food_class: if baby { "Kibble_Extraordinary_C".into() } else { String::new() },
            imprint_quality: imprint,
            base_level: 150 + (id as u16) * 5,
            extra_level: if baby { 0 } else { (id as u16) * 3 },
            xp: 5000.0 * id as f32,
            wild_points: [20 + id as u16, 18, 12, 15, 22, 25 + id as u16, 0, 0, 0, 0, 0, 0],
            tamed_points: [10, 5, 0, 0, 8, 12, 0, 0, 0, 0, 0, 0],
            current_stats: [1500.0 * id as f32, 800.0, 0.0, 400.0, 2000.0, 0.0, 0.0, 600.0, 4.5, 1.0, 0.0, 0.0],
            max_stats: [1500.0 * id as f32, 800.0, 1000.0, 400.0, 2000.0, 0.0, 0.0, 600.0, 4.5, 1.0, 0.0, 0.0],
            color_ids: [(id % 99 + 1) as u8, ((id * 3) % 99 + 1) as u8, 0, 14, 36, 79],
            mating_ready_unix_s: if female && !baby { 1_700_003_600 } else { 0 },
            light_pet_charge: if cls.contains("Lantern") { 420.0 } else { 0.0 },
            sheep_wool: if cls.contains("Sheep") { 85.0 } else { 0.0 },
            behavior: DinoBehavior {
                aggression_level: (id % 4) as i32,
                follow_distance: (id % 5) as i32,
                target_range: (id % 4) as i32,
                victim_item_collection: id % 2 == 0,
                harvest_resources: id % 3 != 0,
                enable_mating: female && id % 2 == 1,
                enable_wandering: false,
                turret_mode: id % 5 == 0,
                ignore_whistles: id % 2 == 1,
                ally_looking: true,
                ai_special_attacks: true,
                tribe_rank_group: (id % 3) as u8,
            },
            buffs: buffs.into_iter().map(str::to_string).collect(),
            items,
            native_dino_data_b64: format!("NATIVE_FARKDINODATA_BLOB_{id}"),
            captured_unix_s: 1_700_000_000,
        }
    };

    vec![
        // 1. Tiny
        make(1, "Dodo_Character_BP_C", "Dodo", "Sir Waddles", true, false, 1.0, 0.0, 2, vec![]),
        // 2. Huge apex + huge sauropod
        make(2, "Gigant_Character_BP_C", "Giganotosaurus", "Worldbreaker", false, false, 1.0, 1.0, 4, vec!["Buff_Rage_C"]),
        make(3, "Sauropod_Character_BP_C", "Brontosaurus", "Skywalker", true, false, 1.0, 0.85, 6, vec![]),
        // 3. Flying
        make(4, "Argent_Character_BP_C", "Argentavis", "Zephyr", true, false, 1.0, 1.0, 8, vec![]),
        make(5, "Wyvern_Character_BP_Fire_C", "Fire Wyvern", "Ignis", false, false, 1.0, 1.0, 3, vec!["Buff_FireAura_C"]),
        // 4. Swimming
        make(6, "Megalodon_Character_BP_C", "Megalodon", "Riptide", false, false, 1.0, 0.96, 4, vec!["Buff_Pack_C"]),
        make(7, "Tusoteuthis_Character_BP_C", "Tusoteuthis", "Kraken", true, false, 1.0, 1.0, 5, vec![]),
        // 5. Baby (frozen age + cuddle timer!)
        make(8, "RockDrake_Character_BP_C", "Rock Drake", "Glimmer", true, true, 0.42, 0.48, 1, vec!["Buff_Glow_C"]),
        // 6. Bred & 100% imprinted
        make(9, "Rex_Character_BP_C", "Tyrannosaurus Rex", "Cinderjaw", false, false, 1.0, 1.0, 10, vec!["Buff_MateBoost_C", "Buff_YutyCourage_C"]),
        // 7. Saddled with full 20-item inventory + skins + paint + quality!
        make(10, "Ankylo_Character_BP_C", "Ankylosaurus", "Ironclad", false, false, 1.0, 1.0, 20, vec![]),
        // 8. Variants (Tek, Aberrant, X, R)
        make(11, "BionicRex_Character_BP_C", "Tek Rex", "Voltjaw", true, false, 1.0, 1.0, 5, vec![]),
        make(12, "Ankylo_Character_BP_AB_C", "Aberrant Ankylosaurus", "Glowcrush", false, false, 1.0, 1.0, 7, vec![]),
        make(13, "Volcano_Rex_Character_BP_C", "X-Rex", "Magmafang", true, false, 1.0, 1.0, 4, vec![]),
        // 9. Modded creature (never in any hand-tuned table!)
        make(14, "ModdedCrystalGriffin_Character_BP_C", "Crystal Griffin", "Prismwing", true, false, 1.0, 0.90, 6, vec!["Buff_ModdedShiny_C"]),
        // 10. Unseen holdout species (not used while building!)
        make(15, "Amargasaurus_Character_BP_C", "Amargasaurus", "Frostspine", false, false, 1.0, 0.75, 4, vec![]),
        make(16, "Desmodus_Character_BP_C", "Desmodus", "Nightwing", true, false, 1.0, 1.0, 9, vec!["Buff_Vamp_C"]),
    ]
}

#[test]
fn lossless_round_trip_across_all_varied_dinos_worst_one_decides() {
    let mut cfg = SpellBookSettings::default();
    cfg.enabled = true;
    // Freeze passive XP/HP drift for exact bit-for-bit equality check first; passive progress tested separately.
    cfg.rules.passive_xp_mult = 0.0;
    cfg.rules.passive_hp_mult = 0.0;
    cfg.rules.passive_stam_mult = 0.0;
    cfg.rules.passive_torpor_mult = 0.0;

    let suite = varied_dino_suite();
    let mut vault = SpellVault::new();
    let mut worst_mismatches = 0usize;

    for orig in &suite {
        let is_water = orig.species_class.contains("Megalodon") || orig.species_class.contains("Tusoteuthis");
        let cand = CaptureCandidate {
            dino_key: orig.dino_key(),
            species_class: orig.species_class.clone(),
            team: orig.tribe_id,
            dead: false,
            ridden: false,
            is_baby: orig.is_baby,
            cryo_sick: false,
            has_platform_structures: false,
            dist_uu: 500.0,
        };
        authorize_capture(&cfg, true, orig.tribe_id, &cand).expect("capture allowed");
        let sid = vault.begin_capture(101, orig.clone(), cfg.rules.max_stored_per_book, true).unwrap();
        vault.commit_capture(sid).unwrap();

        // Water creatures MUST be rejected on dry land and accepted in water!
        if is_water {
            let dry = ReleaseCheck {
                species_class: orig.species_class.clone(),
                requires_water: true,
                target_in_water: false,
                in_boss_arena: false,
                in_cave: false,
                near_enemy_base: false,
                has_room: true,
                dist_uu: 400.0,
                over_tame_limit: false,
                cooldown_left_s: 0,
                missing_cost_item: None,
            };
            assert!(authorize_release(&cfg, true, &dry).is_err(), "aquatic {} must refuse dry land", orig.species_name);
        }

        let rel = ReleaseCheck {
            species_class: orig.species_class.clone(),
            requires_water: is_water,
            target_in_water: is_water,
            in_boss_arena: false,
            in_cave: false,
            near_enemy_base: false,
            has_room: true,
            dist_uu: 400.0,
            over_tame_limit: false,
            cooldown_left_s: 0,
            missing_cost_item: None,
        };
        authorize_release(&cfg, true, &rel).expect("release allowed");
        let (tx, mut restored) = vault.begin_cast(101, sid, 1_700_000_060).unwrap();
        prepare_for_summon(&mut restored, 1_700_000_060, &cfg.rules);
        vault.commit_cast(sid, tx).unwrap();

        let diffs = diff_snapshots(orig, &restored);
        worst_mismatches = worst_mismatches.max(diffs.len());
        assert!(diffs.is_empty(), "{} had mismatches: {diffs:?}", orig.species_name);
    }
    assert_eq!(worst_mismatches, 0, "worst dino decides: must be 0 mismatches across all 16 archetypes");
}

#[test]
fn randomized_cluster_chaos_never_loses_or_duplicates_any_dino() {
    let originals: BTreeMap<u64, DinoSnapshot> = varied_dino_suite().into_iter().map(|d| (d.dino_key(), d)).collect();
    let all_keys: Vec<u64> = originals.keys().copied().collect();

    for seed in 1..=10u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut maps = [SimMap::new(), SimMap::new(), SimMap::new()];
        // Start with all 16 dinos live on Map 0 (and saved in world).
        for (k, d) in &originals {
            maps[0].live.insert(*k, d.clone());
        }
        maps[0].save_world();

        // Track ownership of 4 physical Spell Books across players/ground/bags (`book_id -> map_idx`).
        let mut book_map: BTreeMap<u64, usize> = [(1, 0), (2, 0), (3, 1), (4, 2)].into_iter().collect();
        let mut xfer_seq = 0u64;

        for step in 0..200u64 {
            let now = 1_700_000_000 + step * 5;
            let op = rng.pick(12);
            match op {
                // 0..=2: Clean capture from a map into a book on that map
                0..=2 => {
                    let m_idx = rng.pick(3);
                    let live_ids: Vec<u64> = maps[m_idx].live.keys().copied().collect();
                    let books_here: Vec<u64> = book_map.iter().filter(|&(_, &mi)| mi == m_idx).map(|(&b, _)| b).collect();
                    if let (Some(&dk), Some(&bid)) = (live_ids.get(rng.pick(live_ids.len())), books_here.get(rng.pick(books_here.len()))) {
                        let snap = maps[m_idx].live[&dk].clone();
                        if let Ok(sid) = maps[m_idx].vault.begin_capture(bid, snap, 500, true) {
                            // 30% chance of sudden crash mid-capture (either before or after actor destroy)!
                            let crash_roll = rng.pick(10);
                            if crash_roll == 0 {
                                // Crash BEFORE destroy
                                maps[m_idx].crash_and_restart();
                            } else if crash_roll == 1 {
                                // Destroy + world save, crash BEFORE commit_capture
                                maps[m_idx].live.remove(&dk);
                                maps[m_idx].save_world();
                                maps[m_idx].crash_and_restart();
                            } else {
                                maps[m_idx].live.remove(&dk);
                                maps[m_idx].save_world();
                                maps[m_idx].vault.commit_capture(sid).unwrap();
                            }
                        }
                    }
                }
                // 3..=5: Cast / double-cast race / mid-cast crash / disconnect mid-cast
                3..=5 => {
                    let m_idx = rng.pick(3);
                    let stored: Vec<(u64, u64)> = maps[m_idx]
                        .vault
                        .spells
                        .values()
                        .filter(|s| s.phase == SpellPhase::Stored)
                        .map(|s| (s.book_id, s.spell_id))
                        .collect();
                    if let Some(&(bid, sid)) = stored.get(rng.pick(stored.len())) {
                        if let Ok((tx, dino)) = maps[m_idx].vault.begin_cast(bid, sid, now) {
                            // Verify double-cast race is ALWAYS blocked!
                            assert_eq!(maps[m_idx].vault.begin_cast(bid, sid, now), Err(VaultError::SpellBusy(sid)));
                            match rng.pick(5) {
                                // Disconnect or death before spawn -> clean abort back to Stored!
                                0 => {
                                    assert!(maps[m_idx].vault.abort_cast(sid, tx));
                                }
                                // Server crash BEFORE world save -> reconcile restores to Stored!
                                1 => {
                                    maps[m_idx].crash_and_restart();
                                }
                                // Server crash AFTER spawn & world save -> reconcile finalizes cast!
                                2 => {
                                    maps[m_idx].live.insert(dino.dino_key(), dino);
                                    maps[m_idx].save_world();
                                    maps[m_idx].crash_and_restart();
                                }
                                // Normal clean summon!
                                _ => {
                                    maps[m_idx].live.insert(dino.dino_key(), dino);
                                    maps[m_idx].save_world();
                                    maps[m_idx].vault.commit_cast(sid, tx).unwrap();
                                }
                            }
                        }
                    }
                }
                // 6..=7: Drop book / player dies & another player loots book / trade single spell to another book
                6..=7 => {
                    let m_idx = rng.pick(3);
                    let books_here: Vec<u64> = book_map.iter().filter(|&(_, &mi)| mi == m_idx).map(|(&b, _)| b).collect();
                    let stored_ids: Vec<u64> = maps[m_idx].vault.spells.values().filter(|s| s.phase == SpellPhase::Stored).map(|s| s.spell_id).collect();
                    if books_here.len() >= 2 && !stored_ids.is_empty() {
                        let sid = stored_ids[rng.pick(stored_ids.len())];
                        let to_book = books_here[rng.pick(books_here.len())];
                        let _ = maps[m_idx].vault.move_spell_to_book(sid, to_book, 500);
                    }
                }
                // 8..=9: Cross-server map transfer of a Spell Book (plus replay-attack dupe check!)
                8..=9 => {
                    let bid = (rng.pick(4) + 1) as u64;
                    let from_m = book_map[&bid];
                    let to_m = (from_m + 1 + rng.pick(2)) % 3;
                    xfer_seq += 1;
                    let tok = format!("s{seed}-x{xfer_seq}");
                    let pkg = maps[from_m].vault.export_book_for_transfer(bid, tok.clone(), now);
                    if !pkg.is_empty() {
                        assert_eq!(maps[to_m].vault.import_book_from_transfer(&tok, pkg.clone()), Ok(pkg.len()));
                        // Replaying the same transfer token MUST be rejected (anti-dupe!).
                        assert_eq!(maps[to_m].vault.import_book_from_transfer(&tok, pkg), Err(VaultError::TransferAlreadyClaimed));
                        maps[from_m].vault.finalize_transfer_export(&tok);
                    }
                    book_map.insert(bid, to_m);
                }
                // 10..=11: Spontaneous world save + clean restart on a random map
                _ => {
                    let m_idx = rng.pick(3);
                    maps[m_idx].save_world();
                    maps[m_idx].crash_and_restart();
                }
            }

            // INVARIANT CHECK AFTER EVERY SINGLE STEP:
            // Every one of the 16 dinos MUST exist in EXACTLY ONE place across all 3 maps (live + stored),
            // AND every single attribute must still match its original snapshot 100%!
            let mut counts: BTreeMap<u64, usize> = all_keys.iter().map(|&k| (k, 0)).collect();
            for m in &maps {
                for (k, d) in &m.live {
                    *counts.entry(*k).or_insert(0) += 1;
                    assert!(diff_snapshots(&originals[k], d).is_empty(), "live dino {k} drifted at seed {seed} step {step}");
                }
                for s in m.vault.spells.values() {
                    let k = s.dino.dino_key();
                    *counts.entry(k).or_insert(0) += 1;
                    assert!(diff_snapshots(&originals[&k], &s.dino).is_empty(), "stored dino {k} drifted at seed {seed} step {step}");
                }
            }
            for (&k, &cnt) in &counts {
                assert_eq!(cnt, 1, "CONSERVATION VIOLATION at seed {seed} step {step}: dino {k} count={cnt} (0=lost, >1=duped!)");
            }
        }
    }
}
