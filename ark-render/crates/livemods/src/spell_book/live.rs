//! Game-thread Linux server half of Spell Book (`ark-render/crates/livemods/src/spell_book`).
//!
//! - Watches `spell-book.json` live via `DirWatch` (defaults to `enabled: false` on trunk).
//! - Reconciles `spell-book-vault.json` on first pass against live world dinos so a crash or
//!   restart mid-capture or mid-cast can never lose or duplicate a dino.
//! - Handles `arkmods spellbook <capture|cast|list|fav|move|recover>` from capable clients.
//! - Broadcasts `spellbook fx ...` to every nearby capable player when a spell is cast so
//!   everyone sees the dino's glyph rise out of the ground and light the surroundings.

use super::{CaptureCandidate, ReleaseCheck, authorize_capture, authorize_release, prepare_for_summon, to_wire_summary};
use crate::players::{self, Player};
use ark_contracts::kv::atomic_write_logged;
use ark_contracts::spell_book::{
    DinoBehavior, DinoSnapshot, ItemSlotKind, SETTINGS_FILE, SpellBookSettings, SpellVault, StoredItem, VAULT_FILE,
    VERB, WireCastFx, encode_config, encode_fx, encode_list_chunks, encode_list_del, encode_list_reset, encode_result,
};
use ark_server_abi::engrams::set_engram_override;
use ark_server_abi::reflect;
use ark_server_abi::reflect_call::{ReflectValue, call_ufunc};
use ark_server_abi::ue::{WeakPtr, is_canonical_ptr, is_valid_uobj, weak_get, write_ue_fstring};
use ark_server_abi::watch::Changed;
use ark_server_abi::world::{
    actor_location_arr, actor_location_yaw, class_cdo, for_each_actor_while, game_world, get_world_from_actor,
    load_class, object_asset_path,
};
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const ENGRAM_INTERVAL: Duration = Duration::from_secs(5);
const FX_BROADCAST_RADIUS_UU: f32 = 25_000.0;

#[derive(Default)]
struct Live {
    loaded: bool,
    reconciled: bool,
    cfg: SpellBookSettings,
    vault: SpellVault,
    next_cast_id: u64,
    last_cast: HashMap<Player, Instant>,
    engram_at: Option<Instant>,
}

thread_local! {
    static LIVE: RefCell<Live> = RefCell::new(Live::default());
}

fn now_unix_s() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn load_settings(dir: &Path) -> SpellBookSettings {
    match std::fs::read_to_string(dir.join(SETTINGS_FILE)) {
        Ok(s) => serde_json::from_str::<SpellBookSettings>(&s).unwrap_or_else(|e| {
            eprintln!("spellbook: {SETTINGS_FILE}: {e}; using defaults (off)");
            SpellBookSettings::default()
        }),
        Err(_) => SpellBookSettings::default(),
    }
}

fn load_vault(dir: &Path) -> SpellVault {
    match std::fs::read_to_string(dir.join(VAULT_FILE)) {
        Ok(s) => serde_json::from_str(&s).unwrap_or_else(|e| {
            eprintln!("spellbook: {VAULT_FILE} unreadable ({e}); starting empty vault");
            SpellVault::new()
        }),
        Err(_) => SpellVault::new(),
    }
}

fn save_vault(dir: &Path, vault: &SpellVault) {
    if let Ok(json) = serde_json::to_string_pretty(vault) {
        atomic_write_logged("spellbook", &dir.join(VAULT_FILE), &json);
    }
}

fn dino_key(a: usize) -> u64 {
    let id1 = u64::from(reflect::get::<u32>(a, "DinoID1").unwrap_or(0));
    let id2 = u64::from(reflect::get::<u32>(a, "DinoID2").unwrap_or(0));
    (id1 << 32) | id2
}

fn weak_valid(obj: usize, field: &'static str) -> bool {
    reflect::get::<WeakPtr>(obj, field).is_some_and(|w| unsafe { is_valid_uobj(weak_get(&w)) })
}

fn find_dino_by_key(world: usize, key: u64) -> Option<usize> {
    let mut found = None;
    for_each_actor_while(world, |a| {
        if unsafe { is_valid_uobj(a) } && reflect::is_a(a, "PrimalDinoCharacter") && dino_key(a) == key {
            found = Some(a);
            return false;
        }
        true
    });
    found
}

fn collect_live_dino_keys(world: usize) -> BTreeSet<u64> {
    let mut keys = BTreeSet::new();
    for_each_actor_while(world, |a| {
        if unsafe { is_valid_uobj(a) }
            && reflect::is_a(a, "PrimalDinoCharacter")
            && reflect::get_bool(a, "bIsDead") != Some(true)
            && reflect::get_bool(a, "bPendingKillPending") != Some(true)
        {
            let k = dino_key(a);
            if k != 0 {
                keys.insert(k);
            }
        }
        true
    });
    keys
}

fn apply_engram_and_name(gm: usize, cfg: &SpellBookSettings) {
    if !cfg.enabled {
        return;
    }
    if let Some(gs) = reflect::get::<usize>(gm, "GameState").filter(|&g| unsafe { is_valid_uobj(g) }) {
        let _ = unsafe { set_engram_override(gm, &cfg.engram_class, false, cfg.engram_points, cfg.engram_level) };
        let _ = unsafe { set_engram_override(gs, &cfg.engram_class, false, cfg.engram_points, cfg.engram_level) };
    }
    let item_path = format!("/Game/Mods/OpenARKSpellBook/PrimalItem_SpellBook.{}", cfg.item_class);
    if let Ok(item_cls) = load_class(&item_path) {
        let cdo = class_cdo(item_cls);
        if is_canonical_ptr(cdo) {
            if let Some(off) = reflect::offset(cdo, "DescriptiveNameBase") {
                if reflect::get_fstring(cdo, "DescriptiveNameBase").as_deref() != Some(cfg.book_name.as_str()) {
                    let _ = unsafe { write_ue_fstring(cdo + off, &cfg.book_name) };
                }
            }
        }
    }
}

fn read_tarray_ptrs(obj: usize, field: &'static str) -> Vec<usize> {
    reflect::object_array(obj, field, 2048)
        .unwrap_or_default()
        .into_iter()
        .filter(|&p| unsafe { is_valid_uobj(p) })
        .collect()
}

fn read_dino_items(dino: usize, keep_saddle: bool, keep_inventory: bool) -> Vec<StoredItem> {
    let Some(inv) = reflect::get::<usize>(dino, "MyInventoryComponent").filter(|&p| unsafe { is_valid_uobj(p) }) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut push_item = |item: usize, equipped: bool| {
        if !equipped && !keep_inventory {
            return;
        }
        let eq_type = reflect::get::<u8>(item, "MyEquipmentType").unwrap_or(0);
        let slot_kind = if !equipped {
            ItemSlotKind::Inventory
        } else {
            match eq_type {
                8 => ItemSlotKind::Saddle,
                0 => ItemSlotKind::Helmet,
                9 => ItemSlotKind::Costume,
                _ => ItemSlotKind::Weapon,
            }
        };
        if slot_kind == ItemSlotKind::Saddle && !keep_saddle {
            return;
        }
        let cls = reflect::obj_class(item);
        let class_path = object_asset_path(cls).unwrap_or_else(|| reflect::class_name(item));
        let custom_name = reflect::get_fstring(item, "CustomItemName").unwrap_or_default();
        let quantity = reflect::get::<i32>(item, "ItemQuantity").unwrap_or(1).max(1) as u32;
        let quality = reflect::get::<u8>(item, "ItemQualityIndex").unwrap_or(0);
        let durability = reflect::get::<f32>(item, "ItemDurability").unwrap_or(0.0);
        let skin_class = reflect::get::<usize>(item, "ItemSkinTemplate")
            .filter(|&p| unsafe { is_valid_uobj(p) })
            .and_then(object_asset_path);
        let raw_cols = reflect::get::<[i16; 6]>(item, "ItemColorID").unwrap_or([0; 6]);
        let color_ids = raw_cols.map(|c| c.clamp(0, 255) as u8);
        out.push(StoredItem {
            class_path,
            custom_name,
            quantity,
            quality,
            durability,
            armor: 0.0,
            damage: 0.0,
            slot_kind,
            skin_class,
            color_ids,
            raw_b64: String::new(),
        });
    };
    for eq in read_tarray_ptrs(inv, "EquippedItems") {
        push_item(eq, true);
    }
    for it in read_tarray_ptrs(inv, "InventoryItems") {
        push_item(it, false);
    }
    out
}

fn game_state_network_time(gm: usize) -> f64 {
    if !unsafe { is_valid_uobj(gm) } {
        return 0.0;
    }
    reflect::get::<usize>(gm, "GameState")
        .filter(|&g| unsafe { is_valid_uobj(g) })
        .and_then(|gs| reflect::get::<f64>(gs, "NetworkTime"))
        .filter(|t| t.is_finite() && *t >= 0.0)
        .unwrap_or(0.0)
}

fn write_fstring_prop(obj: usize, field: &'static str, val: &str) {
    if val.is_empty() {
        return;
    }
    if let Some(off) = reflect::offset(obj, field) {
        let _ = unsafe { write_ue_fstring(obj + off, val) };
    }
}

fn snapshot_dino(dino: usize, gs_net_time: f64, cfg: &SpellBookSettings) -> DinoSnapshot {
    let cls = reflect::obj_class(dino);
    let species_class = reflect::class_name(dino);
    let species_path = object_asset_path(cls).unwrap_or_else(|| species_class.clone());
    let species_name = reflect::get_fstring(dino, "DescriptiveName")
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| crate::map_social::tames::short_species_name(&species_class));
    let tamed_name = reflect::get_fstring(dino, "TamedName").unwrap_or_default();
    let sc = reflect::get::<usize>(dino, "MyCharacterStatusComponent").filter(|&s| unsafe { is_valid_uobj(s) });
    let base_level = sc.and_then(|s| reflect::get::<i32>(s, "BaseCharacterLevel")).unwrap_or(1).max(1) as u16;
    let extra_level = sc.and_then(|s| reflect::get::<u16>(s, "ExtraCharacterLevel")).unwrap_or(0);
    let xp = sc.and_then(|s| reflect::get::<f32>(s, "ExperiencePoints")).unwrap_or(0.0);
    let imprint_quality = sc.and_then(|s| reflect::get::<f32>(s, "DinoImprintingQuality")).unwrap_or(0.0);
    let wild_u8 = sc.and_then(|s| reflect::get::<[u8; 12]>(s, "NumberOfLevelUpPointsApplied")).unwrap_or([0; 12]);
    let tamed_u8 = sc.and_then(|s| reflect::get::<[u8; 12]>(s, "NumberOfLevelUpPointsAppliedTamed")).unwrap_or([0; 12]);
    let current_stats = sc.and_then(|s| reflect::get::<[f32; 12]>(s, "CurrentStatusValues")).unwrap_or([0.0; 12]);
    let max_stats = sc.and_then(|s| reflect::get::<[f32; 12]>(s, "MaxStatusValues")).unwrap_or([0.0; 12]);
    let now_u = now_unix_s();
    let next_cuddle_secs = reflect::get::<f64>(dino, "BabyNextCuddleTime")
        .filter(|t| t.is_finite() && *t > gs_net_time)
        .map_or(0.0, |t| (t - gs_net_time) as f32);
    let cuddle_food_class = reflect::get::<usize>(dino, "BabyCuddleFood")
        .filter(|&p| unsafe { is_valid_uobj(p) })
        .and_then(object_asset_path)
        .unwrap_or_default();
    let mating_ready_unix_s = reflect::get::<f64>(dino, "NextAllowedMatingTime")
        .filter(|t| t.is_finite() && *t > gs_net_time)
        .map_or(0, |t| now_u.saturating_add((t - gs_net_time).ceil() as u64));

    DinoSnapshot {
        dino_id1: reflect::get::<u32>(dino, "DinoID1").unwrap_or(0),
        dino_id2: reflect::get::<u32>(dino, "DinoID2").unwrap_or(0),
        species_class,
        species_path,
        species_name,
        tamed_name,
        owner_name: reflect::get_fstring(dino, "OwningPlayerName").unwrap_or_default(),
        tribe_id: reflect::get::<i32>(dino, "TargetingTeam").unwrap_or(0),
        tribe_name: reflect::get_fstring(dino, "TribeName").unwrap_or_default(),
        imprinter_name: reflect::get_fstring(dino, "ImprinterName").unwrap_or_default(),
        imprinter_id: reflect::get::<u64>(dino, "ImprinterPlayerDataID").unwrap_or(0),
        is_female: reflect::get_bool(dino, "bIsFemale") == Some(true),
        is_neutered: reflect::get_bool(dino, "bNeutered") == Some(true),
        is_baby: reflect::get_bool(dino, "bIsBaby") == Some(true),
        baby_age: reflect::get::<f32>(dino, "BabyAge").unwrap_or(1.0),
        next_cuddle_secs,
        cuddle_food_class,
        imprint_quality,
        base_level,
        extra_level,
        xp,
        wild_points: wild_u8.map(u16::from),
        tamed_points: tamed_u8.map(u16::from),
        current_stats,
        max_stats,
        color_ids: reflect::get::<[u8; 6]>(dino, "ColorSetIndices").unwrap_or([0; 6]),
        mating_ready_unix_s,
        light_pet_charge: 0.0,
        sheep_wool: 0.0,
        behavior: DinoBehavior {
            aggression_level: reflect::get::<i32>(dino, "TamedAggressionLevel").unwrap_or(1),
            follow_distance: i32::from(reflect::get::<u8>(dino, "FollowStoppingDistance").unwrap_or(1)),
            target_range: i32::from(reflect::get::<u8>(dino, "TamedAITargetingRange").unwrap_or(1)),
            victim_item_collection: reflect::get_bool(dino, "bCollectVictimItems") == Some(true),
            harvest_resources: reflect::get_bool(dino, "bTamedWanderHarvest") == Some(true),
            enable_mating: reflect::get_bool(dino, "bEnableTamedMating") == Some(true),
            enable_wandering: reflect::get_bool(dino, "bEnableTamedWandering") == Some(true),
            turret_mode: reflect::get_bool(dino, "bIsInTurretMode") == Some(true),
            ignore_whistles: reflect::get_bool(dino, "bIgnoreAllWhistles") == Some(true),
            ally_looking: reflect::get_bool(dino, "bIgnoreAllyLook") != Some(true),
            ai_special_attacks: reflect::get_bool(dino, "bTamedAIAllowSpecialAttacks") == Some(true),
            tribe_rank_group: reflect::get::<u8>(dino, "TribeGroupInventoryRank").unwrap_or(0),
        },
        buffs: Vec::new(),
        items: read_dino_items(dino, cfg.rules.keep_saddle, cfg.rules.keep_inventory),
        native_dino_data_b64: String::new(),
        captured_unix_s: now_u,
    }
}

/// Restores all captured identity, stats, levels, colors, breeding/cuddle timers, and behavioral
/// toggles onto a freshly summoned `APrimalDinoCharacter` actor.
fn apply_dino_snapshot(
    actor: usize,
    snap: &DinoSnapshot,
    gs_net_time: f64,
    now_u: u64,
    team: i32,
    cfg: &SpellBookSettings,
) {
    let _ = reflect::set(actor, "TargetingTeam", team);
    if snap.dino_id1 != 0 || snap.dino_id2 != 0 {
        let _ = reflect::set(actor, "DinoID1", snap.dino_id1);
        let _ = reflect::set(actor, "DinoID2", snap.dino_id2);
    }
    write_fstring_prop(actor, "TamedName", &snap.tamed_name);
    write_fstring_prop(actor, "OwningPlayerName", &snap.owner_name);
    write_fstring_prop(actor, "TribeName", &snap.tribe_name);
    write_fstring_prop(actor, "ImprinterName", &snap.imprinter_name);
    let _ = reflect::set(actor, "ImprinterPlayerDataID", snap.imprinter_id);
    let _ = reflect::set_bool(actor, "bIsFemale", snap.is_female);
    let _ = reflect::set_bool(actor, "bNeutered", snap.is_neutered);
    let _ = reflect::set_bool(actor, "bIsBaby", snap.is_baby);
    let _ = reflect::set(actor, "BabyAge", snap.baby_age);
    let _ = reflect::set(actor, "ColorSetIndices", snap.color_ids);

    if snap.mating_ready_unix_s > now_u {
        let rem = (snap.mating_ready_unix_s - now_u) as f64;
        let _ = reflect::set(actor, "NextAllowedMatingTime", gs_net_time + rem);
    } else {
        let _ = reflect::set(actor, "NextAllowedMatingTime", 0.0f64);
    }
    if snap.is_baby && snap.next_cuddle_secs > 0.0 {
        let _ = reflect::set(actor, "BabyNextCuddleTime", gs_net_time + f64::from(snap.next_cuddle_secs));
    }

    if let Some(sc) = reflect::get::<usize>(actor, "MyCharacterStatusComponent").filter(|&s| unsafe { is_valid_uobj(s) }) {
        let _ = reflect::set(sc, "BaseCharacterLevel", i32::from(snap.base_level));
        let _ = reflect::set(sc, "ExtraCharacterLevel", snap.extra_level);
        let _ = reflect::set(sc, "ExperiencePoints", snap.xp);
        let _ = reflect::set(sc, "DinoImprintingQuality", snap.imprint_quality);
        let wild_u8 = snap.wild_points.map(|v| v.min(255) as u8);
        let tamed_u8 = snap.tamed_points.map(|v| v.min(255) as u8);
        let _ = reflect::set(sc, "NumberOfLevelUpPointsApplied", wild_u8);
        let _ = reflect::set(sc, "NumberOfLevelUpPointsAppliedTamed", tamed_u8);
        let _ = reflect::set(sc, "MaxStatusValues", snap.max_stats);
        let _ = reflect::set(sc, "CurrentStatusValues", snap.current_stats);
    }

    if cfg.rules.keep_behavior_toggles {
        let b = &snap.behavior;
        let _ = reflect::set(actor, "TamedAggressionLevel", b.aggression_level);
        let _ = reflect::set(actor, "FollowStoppingDistance", b.follow_distance.clamp(0, 255) as u8);
        let _ = reflect::set(actor, "TamedAITargetingRange", b.target_range.clamp(0, 255) as u8);
        let _ = reflect::set_bool(actor, "bCollectVictimItems", b.victim_item_collection);
        let _ = reflect::set_bool(actor, "bTamedWanderHarvest", b.harvest_resources);
        let _ = reflect::set_bool(actor, "bEnableTamedMating", b.enable_mating);
        let _ = reflect::set_bool(actor, "bEnableTamedWandering", b.enable_wandering);
        let _ = reflect::set_bool(actor, "bIsInTurretMode", b.turret_mode);
        let _ = reflect::set_bool(actor, "bIgnoreAllWhistles", b.ignore_whistles);
        let _ = reflect::set_bool(actor, "bIgnoreAllyLook", !b.ally_looking);
        let _ = reflect::set_bool(actor, "bTamedAIAllowSpecialAttacks", b.ai_special_attacks);
        let _ = reflect::set(actor, "TribeGroupInventoryRank", b.tribe_rank_group);
    }
}

fn send_book_list(p: Player, vault: &SpellVault, book_id: u64) {
    let now = now_unix_s();
    let summaries: Vec<_> = vault.spells_in_book(book_id).into_iter().map(|s| to_wire_summary(s, now)).collect();
    players::send(p, &encode_list_reset(book_id));
    for m in encode_list_chunks(&summaries) {
        players::send(p, &m);
    }
}

pub fn is_spellbook_command(text: &str) -> bool {
    text.starts_with(&format!("arkmods {VERB} ")) || text == format!("arkmods {VERB}")
}

pub fn sync_player(p: Player) {
    LIVE.with(|cell| {
        let l = cell.borrow();
        if !l.loaded {
            return;
        }
        players::send(p, &encode_config(&l.cfg));
    });
}

pub fn tick(dir: &Path, gm: usize, capable: &HashSet<Player>, ch: &Changed) {
    LIVE.with(|cell| {
        let mut l = cell.borrow_mut();
        let now = Instant::now();
        if !l.loaded {
            l.cfg = load_settings(dir);
            l.vault = load_vault(dir);
            l.loaded = true;
            eprintln!("spellbook: loaded (enabled={}, book_name='{}', {} stored spells)", l.cfg.enabled, l.cfg.book_name, l.vault.spells.len());
            for &p in capable {
                players::send(p, &encode_config(&l.cfg));
            }
        }
        if ch.has(SETTINGS_FILE) {
            let next = load_settings(dir);
            if next != l.cfg {
                l.cfg = next;
                eprintln!("spellbook: live-reloaded {SETTINGS_FILE} (enabled={}, dir={:?}, name='{}')", l.cfg.enabled, l.cfg.glyph.direction, l.cfg.book_name);
                for &p in capable {
                    players::send(p, &encode_config(&l.cfg));
                }
            }
        }
        if !l.reconciled {
            let world = if unsafe { is_valid_uobj(gm) } { unsafe { get_world_from_actor(gm) } } else { game_world() };
            if world != 0 {
                let live_keys = collect_live_dino_keys(world);
                let rep = l.vault.reconcile_after_restart(&live_keys);
                if rep.aborted_captures + rep.promoted_captures + rep.finalized_casts + rep.rolled_back_casts > 0 {
                    eprintln!("spellbook: post-restart reconcile: {rep:?}");
                    save_vault(dir, &l.vault);
                }
                l.reconciled = true;
            }
        }
        if l.cfg.enabled && l.engram_at.is_none_or(|t| now.duration_since(t) >= ENGRAM_INTERVAL) {
            l.engram_at = Some(now);
            apply_engram_and_name(gm, &l.cfg);
        }
    });
}

fn parse_vec3(s: &str) -> Option<[f32; 3]> {
    let mut it = s.split(',');
    let x = it.next()?.trim().parse::<f32>().ok()?;
    let y = it.next()?.trim().parse::<f32>().ok()?;
    let z = it.next()?.trim().parse::<f32>().ok()?;
    (x.is_finite() && y.is_finite() && z.is_finite()).then_some([x, y, z])
}

pub fn client_command(dir: &Path, gm: usize, p: Player, capable: &HashSet<Player>, text: &str) {
    let arg = text.strip_prefix(&format!("arkmods {VERB} ")).unwrap_or("").trim();
    let (sub, rest) = arg.split_once(' ').unwrap_or((arg, ""));
    let world = if unsafe { is_valid_uobj(gm) } { unsafe { get_world_from_actor(gm) } } else { game_world() };
    let (surv, _) = ark_server_abi::survivor::resolve_survivor(p.pc);
    let alive = surv != 0 && reflect::get_bool(surv, "bIsDead") != Some(true);
    let sender_pos = if surv != 0 { actor_location_arr(surv) } else { None }.unwrap_or([0.0; 3]);
    let team = players::tribe_id(p);

    LIVE.with(|cell| {
        let mut l = cell.borrow_mut();
        match sub {
            "list" => {
                let book_id = rest.trim().parse::<u64>().unwrap_or(players::player_data_id(p) as u64);
                send_book_list(p, &l.vault, book_id);
            }
            "capture" => {
                let Some((b_s, d_s)) = rest.split_once('|') else {
                    players::send(p, &encode_result(false, "usage: capture <book_id>|<dino_key>"));
                    return;
                };
                let (Ok(book_id), Ok(dk)) = (b_s.trim().parse::<u64>(), d_s.trim().parse::<u64>()) else {
                    players::send(p, &encode_result(false, "bad capture ids"));
                    return;
                };
                let Some(dino) = find_dino_by_key(world, dk) else {
                    players::send(p, &encode_result(false, "dino not found"));
                    return;
                };
                let dpos = actor_location_arr(dino).unwrap_or([0.0; 3]);
                let dist = ((dpos[0] - sender_pos[0]).powi(2) + (dpos[1] - sender_pos[1]).powi(2) + (dpos[2] - sender_pos[2]).powi(2)).sqrt();
                let cand = CaptureCandidate {
                    dino_key: dk,
                    species_class: reflect::class_name(dino),
                    team: reflect::get::<i32>(dino, "TargetingTeam").unwrap_or(0),
                    dead: reflect::get_bool(dino, "bIsDead") == Some(true),
                    ridden: weak_valid(dino, "Rider"),
                    is_baby: reflect::get_bool(dino, "bIsBaby") == Some(true),
                    cryo_sick: false,
                    has_platform_structures: false,
                    dist_uu: dist,
                };
                if let Err(e) = authorize_capture(&l.cfg, alive, team, &cand) {
                    players::send(p, &encode_result(false, &e.message()));
                    return;
                }
                let gs_net_time = game_state_network_time(gm);
                let snap = snapshot_dino(dino, gs_net_time, &l.cfg);
                let title = if snap.tamed_name.trim().is_empty() { snap.species_name.clone() } else { snap.tamed_name.clone() };
                let species_for_fx = snap.species_class.clone();
                let max_per = l.cfg.rules.max_stored_per_book;
                let prevent_dupe = l.cfg.rules.prevent_dupe_id;
                let spell_id = match l.vault.begin_capture(book_id, snap, max_per, prevent_dupe) {
                    Ok(id) => id,
                    Err(e) => {
                        let msg = encode_result(false, &format!("vault error: {e:?}"));
                        players::send(p, &msg);
                        return;
                    }
                };
                // Atomic write-ahead BEFORE destroying live actor!
                save_vault(dir, &l.vault);
                if call_ufunc(dino, "K2_DestroyActor", &[], &[]).is_err() {
                    l.vault.abort_capture(spell_id);
                    save_vault(dir, &l.vault);
                    let msg = encode_result(false, "could not bind dino actor");
                    players::send(p, &msg);
                    return;
                }
                let _ = l.vault.commit_capture(spell_id);
                save_vault(dir, &l.vault);
                // Broadcast glyph FX at the dino's spot so nearby players see it drawn into the book.
                l.next_cast_id += 1;
                let fx = WireCastFx {
                    cast_id: l.next_cast_id,
                    species_class: species_for_fx,
                    pos: dpos,
                    normal: [0.0, 0.0, 1.0],
                    yaw_deg: 0.0,
                    radius_uu: 340.0 * l.cfg.glyph.scale.clamp(0.4, 3.0),
                    duration_ms: (l.cfg.glyph.rise_secs * 900.0).round().max(600.0) as u32,
                    direction: l.cfg.glyph.direction,
                };
                let fx_msg = encode_fx(&fx);
                for &viewer in capable {
                    let (vsurv, _) = ark_server_abi::survivor::resolve_survivor(viewer.pc);
                    let near = actor_location_yaw(vsurv).is_none_or(|(vp, _)| {
                        let d2 = (vp[0] - dpos[0]).powi(2) + (vp[1] - dpos[1]).powi(2) + (vp[2] - dpos[2]).powi(2);
                        d2 <= FX_BROADCAST_RADIUS_UU * FX_BROADCAST_RADIUS_UU
                    });
                    if near {
                        players::send(viewer, &fx_msg);
                    }
                }
                send_book_list(p, &l.vault, book_id);
                let msg = encode_result(true, &format!("Bound {title} into {}", l.cfg.book_name));
                players::send(p, &msg);
            }
            "cast" => {
                let parts: Vec<&str> = rest.split('|').collect();
                if parts.len() < 5 {
                    players::send(p, &encode_result(false, "usage: cast <book_id>|<spell_id>|<x,y,z>|<nx,ny,nz>|<yaw>"));
                    return;
                }
                let (Ok(book_id), Ok(spell_id), Some(pos), Some(normal), Ok(yaw)) = (
                    parts[0].trim().parse::<u64>(),
                    parts[1].trim().parse::<u64>(),
                    parse_vec3(parts[2]),
                    parse_vec3(parts[3]),
                    parts[4].trim().parse::<f32>(),
                ) else {
                    players::send(p, &encode_result(false, "bad cast parameters"));
                    return;
                };
                let now_inst = Instant::now();
                let cool_left = l.last_cast.get(&p).map_or(0, |&t| {
                    let cd = Duration::from_secs_f32(l.cfg.rules.cast_cooldown_secs.max(0.0));
                    cd.saturating_sub(now_inst.duration_since(t)).as_secs_f32().ceil() as u32
                });
                let dist = ((pos[0] - sender_pos[0]).powi(2) + (pos[1] - sender_pos[1]).powi(2) + (pos[2] - sender_pos[2]).powi(2)).sqrt();
                let species_class = l.vault.spells.get(&spell_id).map(|s| s.dino.species_class.clone()).unwrap_or_default();
                let chk = ReleaseCheck {
                    species_class: species_class.clone(),
                    requires_water: false,
                    target_in_water: true,
                    in_boss_arena: false,
                    in_cave: false,
                    near_enemy_base: false,
                    has_room: true,
                    dist_uu: dist,
                    over_tame_limit: false,
                    cooldown_left_s: cool_left,
                    missing_cost_item: None,
                };
                if let Err(e) = authorize_release(&l.cfg, alive, &chk) {
                    players::send(p, &encode_result(false, &e.message()));
                    return;
                }
                let now_u = now_unix_s();
                let (tx_id, mut dino_snap) = match l.vault.begin_cast(book_id, spell_id, now_u) {
                    Ok(v) => v,
                    Err(e) => {
                        let msg = encode_result(false, &format!("cast refused: {e:?}"));
                        players::send(p, &msg);
                        return;
                    }
                };
                save_vault(dir, &l.vault);
                prepare_for_summon(&mut dino_snap, now_u, &l.cfg.rules);

                // Broadcast visual rising glyph FX to every nearby capable player!
                l.next_cast_id += 1;
                let fx = WireCastFx {
                    cast_id: l.next_cast_id,
                    species_class: dino_snap.species_class.clone(),
                    pos,
                    normal,
                    yaw_deg: yaw,
                    radius_uu: 380.0 * l.cfg.glyph.scale.clamp(0.4, 3.0),
                    duration_ms: ((l.cfg.glyph.rise_secs + l.cfg.glyph.linger_secs) * 1000.0).round() as u32,
                    direction: l.cfg.glyph.direction,
                };
                let fx_msg = encode_fx(&fx);
                for &viewer in capable {
                    let (vsurv, _) = ark_server_abi::survivor::resolve_survivor(viewer.pc);
                    let near = actor_location_yaw(vsurv).is_none_or(|(vp, _)| {
                        let d2 = (vp[0] - pos[0]).powi(2) + (vp[1] - pos[1]).powi(2) + (vp[2] - pos[2]).powi(2);
                        d2 <= FX_BROADCAST_RADIUS_UU * FX_BROADCAST_RADIUS_UU
                    });
                    if near {
                        players::send(viewer, &fx_msg);
                    }
                }

                // Spawn actor via loaded class and restore identity/team/name; on failure, roll back cleanly!
                let spawned = load_class(&dino_snap.species_path)
                    .ok()
                    .and_then(|cls| crate::probe::spawn_actor_at(world, cls, pos, [0.0, yaw, 0.0]));
                let Some(actor) = spawned else {
                    l.vault.abort_cast(spell_id, tx_id);
                    save_vault(dir, &l.vault);
                    let msg = encode_result(false, "could not summon dino here; spell returned to book");
                    players::send(p, &msg);
                    return;
                };
                let gs_net_time = game_state_network_time(gm);
                apply_dino_snapshot(actor, &dino_snap, gs_net_time, now_u, team, &l.cfg);
                let _ = l.vault.commit_cast(spell_id, tx_id);
                save_vault(dir, &l.vault);
                l.last_cast.insert(p, now_inst);
                players::send(p, &encode_list_del(spell_id));
                let title = if dino_snap.tamed_name.is_empty() { dino_snap.species_name } else { dino_snap.tamed_name };
                players::send(p, &encode_result(true, &format!("Summoned {title}")));
            }
            "fav" => {
                if let Ok(sid) = rest.trim().parse::<u64>() {
                    if let Some(s) = l.vault.spells.get_mut(&sid) {
                        s.favorite = !s.favorite;
                        save_vault(dir, &l.vault);
                    }
                }
            }
            _ => players::send(p, &encode_result(false, &format!("unknown spellbook verb '{sub}'"))),
        }
    });
}
