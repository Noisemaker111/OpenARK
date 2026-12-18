//! Stage 88.45 Track 5 parity tests: KO/passive taming, whistles/groups,
//! mating/eggs/maturation/imprinting, cryopods, boss tributes/arenas, and
//! obelisk cluster upload/download — all against `dinos_breeding_cluster`.

use ark_gameplay::DeterministicRng;
use ark_gameplay::combat::{TamingConfig, TamingFoodPreference};
use ark_gameplay::dinos_breeding_cluster::*;
use ark_gameplay::status::{CharacterStatus, StatMultipliers, StatusSpeciesDefaults, STAT_COUNT};

fn approx(a: f32, b: f32) -> bool { (a - b).abs() < 1e-3 }

fn bare_status() -> CharacterStatus {
    let mults = StatMultipliers::official_defaults();
    let mut s = CharacterStatus::new(StatusSpeciesDefaults::rex(), [0; STAT_COUNT], false, &mults);
    s.max_values.fill(1000.0);
    s.current_values[4] = 0.0; // Food empty so bites land
    s.flags.unconscious = true;
    s
}

#[test]
fn ko_taming_bonus_levels_scales_with_effectiveness() {
    let cfg = TamingConfig::rex();
    let pref = TamingFoodPreference::standard(50.0, 1.0, 0.0);
    let mut sess = TamingSession::new(cfg, 100, 1.0, 7, 3);
    let mut status = bare_status();
    // Feed until tamed (each bite: 50*1*1*4=200 affinity, required=1500+7500=9000)
    for _ in 0..200 {
        status.current_values[4] = 0.0;
        if sess.feed_ko(&mut status, &pref, 1.0, 4.0, 0.0) { break; }
    }
    assert!(sess.state.tamed);
    let eff = sess.effectiveness();
    assert!(eff > 0.0 && eff <= 1.0, "eff={eff}");
    // bonus = floor(100 * 0.5 * eff)
    assert_eq!(sess.bonus_levels(), (100.0_f32 * 0.5 * eff).floor() as u32);
    let mut dino = DinoRecord::new(1, "Rex", Sex::Female);
    let mut rng = DeterministicRng::new(42);
    sess.complete(&mut dino, &mut status, &StatMultipliers::official_defaults(), &mut rng);
    assert!(dino.tamed && dino.owner_player_id == 7 && dino.tribe_id == 3);
    let total_wild: u32 = dino.wild_points.iter().sum();
    assert_eq!(total_wild, sess.bonus_levels());
}

#[test]
fn damage_penalty_reduces_effectiveness_and_bonus() {
    let cfg = TamingConfig::rex();
    let mut sess = TamingSession::new(cfg, 100, 1.0, 7, 0);
    let before = sess.effectiveness();
    sess.on_damage_received(500.0, 1000.0); // 50% HP damage while KO
    let after = sess.effectiveness();
    assert!(after < before);
    // modifier += 0.5 * 8.0 = 4.0 ; eff = 1/(1+1*4)=0.2
    assert!(approx(after, 0.2));
    assert_eq!(sess.bonus_levels(), 10); // floor(100*0.5*0.2)
}

#[test]
fn passive_taming_respects_cooldown_proximity_and_damage_reset() {
    let mut cfg = TamingConfig::rex(); cfg.is_waking_tame = true;
    let pref = TamingFoodPreference::standard(50.0, 1.0, 0.0);
    let mut sess = TamingSession::new(cfg, 10, 1.0, 7, 0);
    sess.passive_feed_cooldown_secs = 10.0;
    let mut status = bare_status(); status.flags.unconscious = false;
    assert_eq!(sess.feed_passive(&mut status, &pref, 1.0, 4.0, 0.0, 99999.0, 100.0), Err(DinoClusterError::PassiveTooFar));
    assert!(sess.feed_passive(&mut status, &pref, 1.0, 4.0, 0.0, 10.0, 100.0).is_ok());
    let aff = sess.state.current_affinity;
    assert!(aff > 0.0);
    assert_eq!(sess.feed_passive(&mut status, &pref, 1.0, 4.0, 5.0, 10.0, 100.0), Err(DinoClusterError::PassiveFeedTooSoon));
    sess.on_damage_received(10.0, 1000.0);
    assert_eq!(sess.state.current_affinity, 0.0);
}

#[test]
fn whistles_respect_groups_and_ignore_flags() {
    let mut dinos = vec![];
    for (id, grp, ignore_g) in [(1u64, 1u8, false), (2, 2, false), (3, 1, true)] {
        let mut d = DinoRecord::new(id, "Rex", Sex::Female);
        d.tamed = true; d.owner_player_id = 7; d.tribe_id = 3;
        d.ordering_group = grp; d.ignore_group_whistles = ignore_g;
        dinos.push(d);
    }
    let mut other = DinoRecord::new(4, "Rex", Sex::Male);
    other.tamed = true; other.owner_player_id = 99; other.ignore_all_whistles = true;
    dinos.push(other);

    let hit = apply_whistle_to_group(&mut dinos, 7, 3, Some(1), Whistle::FollowAll, None);
    assert_eq!(hit, vec![1]); // group-2 and ignore-group dino 3 excluded; 4 not owned+ignores
    assert!(dinos[0].following);

    let hit = apply_whistle_to_group(&mut dinos, 7, 3, None, Whistle::Aggressive, None);
    assert_eq!(hit, vec![1, 2, 3]);
    assert_eq!(dinos[1].aggression, AggressionLevel::Aggressive);

    // Enemy commander gets nothing.
    let hit = apply_whistle_to_group(&mut dinos, 55, 9, None, Whistle::StopAll, None);
    assert!(hit.is_empty());

    // Order group validation 1..=10.
    assert!(dinos[0].clone().set_ordering_group(10).is_ok());
    assert_eq!(dinos[0].clone().set_ordering_group(11), Err(DinoClusterError::InvalidGroup(11)));

    // Follow distance cycle: Medium->High->Highest->Low->Lowest->Medium
    let mut d = DinoRecord::new(9, "Rex", Sex::Female);
    for want in [FollowDistancePreset::High, FollowDistancePreset::Highest, FollowDistancePreset::Low, FollowDistancePreset::Lowest, FollowDistancePreset::Medium] {
        d.apply_whistle(Whistle::CycleFollowDistance, 7);
        assert_eq!(d.follow_preset, want);
    }
    assert!(approx(FollowDistancePreset::Highest.effective_stopping_distance(250.0), 250.0 * 3.5 + 900.0));
    assert!(approx(TamedTargetingRangePreset::Highest.effective_range_cm(3000.0), 5010.0));
}

#[test]
fn mating_produces_egg_then_baby_with_inheritance_and_imprint_bonus() {
    let mut rng = DeterministicRng::new(7);
    let mut female = DinoRecord::new(1, "Rex", Sex::Female);
    female.tamed = true; female.owner_player_id = 7; female.enable_mating = true;
    female.wild_points = [20; STAT_COUNT];
    let mut male = DinoRecord::new(2, "Rex", Sex::Male);
    male.tamed = true; male.enable_mating = true;
    male.wild_points = [0; STAT_COUNT];
    male.wild_points[0] = 40;

    assert_eq!(can_mate(&female, &male, 0.0), Ok(()));
    let cdo = SpeciesBreedingCdo { female_mating_time: 10.0, ..Default::default() };
    let mults = BreedingMultipliers::default();
    let out = tick_mating_stock(&mut female, &male, 10.0, 0.0, &cdo, &cdo, &mults, &mut rng).expect("mate");
    let mut egg = match out { MatingOutcome::EggReady(e) => e, other => panic!("{other:?}") };
    assert!(female.next_allowed_mating_time > 0.0);
    assert_eq!(can_mate(&female, &male, 1.0), Err(DinoClusterError::OnMatingCooldown));

    // Out-of-range temp decays health; in-range incubates.
    let hp = egg.health;
    egg.tick_incubation(10.0, 0.0, 100.0, 1.0, 0.01);
    assert!(egg.health < hp);
    let mut body = egg.clone(); body.health = 1.0; body.spoiled = false;
    assert!(body.tick_incubation(1000.0, 25.0, 100.0, 1.0, 0.01));
    assert!(approx(body.incubation_progress, 1.0));

    let mut baby = body.hatch(3, &mut rng);
    // 55% higher-parent: health stat should usually be 40 (father) — at minimum in [0,40]+mutation.
    assert!(baby.wild_points[0] <= 42);
    assert!(baby.is_baby && baby.baby_age == 0.0);
    assert_eq!(baby.growth_stage(), GrowthStage::Baby);
    assert!(!baby.can_eat_from_trough());

    // Maturation: >=0.10 juvenile (trough), >=0.5 adolescent, 1.0 adult.
    tick_baby_age(&mut baby, 100_000.0, 100_000.0, 1.0); // +1.0 -> adult flag clears
    assert!(!baby.is_baby && baby.baby_age >= 1.0);
    let mut juv = DinoRecord::new(4, "Rex", Sex::Female);
    juv.tamed = true; juv.is_baby = true; juv.baby_age = 0.10;
    assert_eq!(juv.growth_stage(), GrowthStage::Juvenile);
    assert!(juv.can_eat_from_trough());
    juv.baby_age = 0.5; assert_eq!(juv.growth_stage(), GrowthStage::Adolescent);

    // Imprinting: full quality -> +20% stats, rider 1.3x.
    let mut imp = DinoRecord::new(5, "Rex", Sex::Male);
    imp.tamed = true; imp.is_baby = true; imp.baby_age = 0.2; imp.imprint_player_id = 7;
    imp.imprint_quality = 1.0;
    assert!(approx(imp.imprint_stat_multiplier(1.0), 1.2));
    assert!(approx(imp.rider_damage_resistance_multiplier(), 1.3));
    let params = ImprintParams::default();
    let imp_cdo = SpeciesBreedingCdo { baby_imprinting_quality_total_maturation_time: 172_800.0, ..Default::default() };
    let q = apply_imprint_care(&mut imp, 7, ImprintCare::Cuddle, 0.0, &imp_cdo, &params, &mut rng).unwrap();
    assert!(approx(q, 1.0)); // clamped (was already 1.0)
    assert_eq!(apply_imprint_care(&mut imp, 8, ImprintCare::Walk, 100_000.0, &imp_cdo, &params, &mut rng), Err(DinoClusterError::NotImprintPlayer));
}

#[test]
fn gestation_completes_for_mammals() {
    let mut g = Gestation::new(100.0);
    assert!(!g.tick(50.0, 1.0));
    assert!(g.tick(50.0, 1.0));
    assert!(approx(g.progress, 1.0));
}

#[test]
fn cryopod_round_trip_and_sickness() {
    let mut dino = DinoRecord::new(1, "Rex", Sex::Female);
    dino.tamed = true; dino.owner_player_id = 7; dino.wild_points = [5; STAT_COUNT];
    dino.saddle_item = Some("Saddle_Rex".into()); dino.name = "Betsy".into();
    let before = dino.clone();
    let mut pod = Cryopod::new(1, 7);
    let saddle = capture_dino(&mut dino, &mut pod, 0.0).unwrap();
    assert_eq!(saddle, "Saddle_Rex");
    assert!(pod.snapshot.is_some());

    let rel = release_cryopod(&mut pod, 0.0, 10.0).unwrap();
    assert!(!rel.spawned_unconscious);
    assert!(approx(rel.player_cryo_sickness_until as f32, 310.0));
    assert_eq!(rel.dino.wild_points, before.wild_points);
    assert_eq!(rel.dino.name, "Betsy");
    assert!(rel.dino.saddle_item.is_none());

    // Charge decay + expiry.
    let mut pod2 = Cryopod::new(2, 7);
    let mut d2 = DinoRecord::new(2, "Rex", Sex::Male); d2.tamed = true;
    capture_dino(&mut d2, &mut pod2, 0.0).unwrap();
    pod2.tick_charge(CRYOPOD_MAX_CHARGE_SECS + 1.0, false);
    assert!(pod2.is_expired());
    assert_eq!(release_cryopod_at(&mut pod2, 0.0, 0.0, [10.0, 20.0, 30.0], [0.0, 0.0, 0.0]), Err(DinoClusterError::PodExpired));
    // Cryofridge recharges.
    pod2.tick_charge(1.0, true);
    assert!(approx(pod2.charge_remaining_secs as f32, CRYOPOD_MAX_CHARGE_SECS as f32));

    // Release while sickness active -> unconscious + 10x vulnerability.
    let mut pod3 = Cryopod::new(3, 7);
    let mut d3 = DinoRecord::new(3, "Rex", Sex::Female); d3.tamed = true;
    capture_dino(&mut d3, &mut pod3, 0.0).unwrap();
    let rel3 = release_cryopod_at(&mut pod3, 1000.0, 500.0, [100.0, 200.0, 300.0], [0.0, 45.0, 0.0]).unwrap();
    assert!(rel3.spawned_unconscious && rel3.dino.unconscious && rel3.dino.cryo_unconscious_vulnerable);
    assert!(approx(rel3.dino.incoming_damage_multiplier(), 10.0));
    assert!((rel3.player_cryo_sickness_until - 1000.0).abs() < 1e-9);
    // Exact transform overwrite (Stage 88.48).
    assert_eq!(rel3.dino.location, [100.0, 200.0, 300.0]);
    assert_eq!(rel3.dino.rotation, [0.0, 45.0, 0.0]);
    // Non-finite coords are rejected before the pod is consumed.
    let mut pod4 = Cryopod::new(4, 7);
    let mut d4 = DinoRecord::new(4, "Rex", Sex::Female); d4.tamed = true;
    d4.location = [1.0, 2.0, 3.0];
    capture_dino(&mut d4, &mut pod4, 0.0).unwrap();
    assert_eq!(release_cryopod_at(&mut pod4, 0.0, 10.0, [f32::INFINITY, 0.0, 0.0], [0.0; 3]), Err(DinoClusterError::NonFiniteTransform));
    assert!(pod4.snapshot.is_some(), "pod survives non-finite reject");
    // Legacy wrapper preserves the snapshot transform (capture-time location).
    let rel4 = release_cryopod(&mut pod4, 0.0, 20.0).unwrap();
    assert_eq!(rel4.dino.location, [1.0, 2.0, 3.0]);
}

#[test]
fn boss_tribute_and_arena_caps() {
    let req = TributeRequirement { artifacts: vec!["Artifact_Hunter".into()], apex_drops: vec![("Alpha_Raptor_Tooth".into(), 2)] };
    let mut inv = TributeInventory { artifacts: vec!["Artifact_Hunter".into()], apex_drops: [("Alpha_Raptor_Tooth".to_string(), 3)].into_iter().collect() };
    assert!(validate_tribute(&req, &inv).is_ok());
    consume_tribute(&req, &mut inv).unwrap();
    assert!(inv.artifacts.is_empty());
    assert_eq!(inv.apex_drops["Alpha_Raptor_Tooth"], 1);
    assert!(validate_tribute(&req, &inv).is_err());

    let ok = BossEntryCandidate { player_ids: (0..10).collect(), dinos: (0..20).map(|i| (i, 560.0)).collect() };
    assert!(validate_boss_entry(&ok).is_ok());
    let too_many_players = BossEntryCandidate { player_ids: (0..11).collect(), dinos: vec![] };
    assert_eq!(validate_boss_entry(&too_many_players), Err(DinoClusterError::BossPlayerLimit));
    let heavy = BossEntryCandidate { player_ids: vec![1], dinos: vec![(9, 561.0)] };
    assert_eq!(validate_boss_entry(&heavy), Err(DinoClusterError::DragWeightExceeded(9)));

    let mut arena = BossArena::default();
    arena.start_teleport_countdown(0.0);
    assert!(!arena.tick(29.0));
    assert!(arena.tick(30.0));
    assert!(approx(arena.time_remaining(30.0) as f32, BOSS_ARENA_TIMER_SECS as f32));
    assert!(!arena.is_timed_out(30.0 + BOSS_ARENA_TIMER_SECS - 1.0));
    assert!(arena.is_timed_out(30.0 + BOSS_ARENA_TIMER_SECS + 1.0));
    let (el, _tek) = boss_victory_rewards(2);
    assert_eq!(el, 40);
}

#[test]
fn cluster_upload_download_round_trip_across_servers() {
    let mut cfg = ClusterConfig::default();
    cfg.allowed_download_species.insert("Rex".to_string());
    let mut store = ClusterTransferService::new(cfg);

    // Survivor + items.
    store.upload_survivor(7, vec![1, 2, 3], 0.0);
    let surv = store.download_survivor(7, 10.0).unwrap();
    assert_eq!(surv.profile_bytes, vec![1, 2, 3]);
    assert!(store.download_survivor(7, 10.0).is_err()); // consumed

    // Dino upload via obelisk (prevent-upload buff blocks).
    let mut blocked = DinoRecord::new(1, "Rex", Sex::Female); blocked.prevent_upload = true;
    assert_eq!(store.upload_dino("k1", blocked, 0.0), Err(DinoClusterError::PreventsUpload));
    let mut d = DinoRecord::new(2, "Rex", Sex::Female); d.tamed = true; d.name = "X".into();
    store.upload_dino("k2", d.clone(), 0.0).unwrap();
    assert_eq!(store.download_dino("k2", 10.0).unwrap(), d);
    // Expiry at 24h.
    store.upload_dino("k3", d.clone(), 0.0).unwrap();
    assert_eq!(store.download_dino("k3", CLUSTER_UPLOAD_EXPIRY_SECS + 1.0), Err(DinoClusterError::UploadExpired));
    // Species allowlist.
    let mut compy = DinoRecord::new(3, "Compy", Sex::Male);
    store.upload_dino("k4", compy.clone(), 0.0).unwrap();
    assert!(matches!(store.download_dino("k4", 1.0), Err(DinoClusterError::SpeciesNotAllowed(_))));
    compy.name = "y".into();

    // Item slots: 50 cap, element blocked when disallowed.
    for i in 0..50 {
        store.upload_item(7, ItemUpload { item_class: format!("Item{i}"), quantity: 1, is_element_or_tek: false, uploaded_at: 0.0 }).unwrap();
    }
    assert_eq!(store.upload_item(7, ItemUpload { item_class: "X".into(), quantity: 1, is_element_or_tek: false, uploaded_at: 0.0 }), Err(DinoClusterError::ItemSlotsFull));
    let items = store.download_items(7, 10.0).unwrap();
    assert_eq!(items.len(), 50);

    // NoTributeDownloads blocks all downloads but not uploads.
    let mut locked = ClusterTransferService::new(ClusterConfig { no_tribute_downloads: true, ..Default::default() });
    locked.upload_survivor(7, vec![9], 0.0);
    assert_eq!(locked.download_survivor(7, 1.0), Err(DinoClusterError::NoTributeDownloads));

    // Element transfer gate.
    let mut no_el = ClusterTransferService::new(ClusterConfig { allow_element_transfer: false, ..Default::default() });
    assert_eq!(no_el.upload_item(7, ItemUpload { item_class: "Element".into(), quantity: 1, is_element_or_tek: true, uploaded_at: 0.0 }), Err(DinoClusterError::ElementTransferBlocked));

    // Cryopod -> obelisk upload helper.
    let mut svc = ClusterTransferService::default();
    let mut wild = DinoRecord::new(9, "Rex", Sex::Female); wild.tamed = true; wild.name = "Z".into();
    let saddle = upload_dino_via_cryopod(&mut svc, "key9", &mut wild, 0.0).unwrap();
    assert_eq!(saddle, "");
    let got = svc.download_dino("key9", 1.0).unwrap();
    assert_eq!(got.name, "Z");
}
