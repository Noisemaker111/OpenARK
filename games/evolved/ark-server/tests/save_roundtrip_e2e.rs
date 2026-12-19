//! Item #6 (pure-Rust `ark-server` cutover): bidirectional lossless
//! `.ark` save round-trip proof for `live_world_sync`.
//!
//! Test 1 (hermetic): synthetic world -> hydrate -> mutate every live
//! subsystem (container item add/remove/transfer with rating/stat/
//! durability/blueprint/name changes, structure place/destroy/damage,
//! dino tame-in-place + rename/XP, saddle equip) -> flush -> export `.ark`
//! v9 -> re-parse -> re-hydrate -> every mutation persisted, zero lost
//! objects, zero resurrected destroys, zero broken refs, wire audit clean.
//!
//! Test 2 (real `TheIsland.ark`): the same cycle over the real 40.5 MB
//! save (60,845 objects) with realistic mutations + 60 ticks. Read-only
//! on the source save; exports go to memory buffers only. Skips cleanly
//! when the save is absent.
//!
//! Test 3: double round-trip idempotence (no duplication/drift).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use ark_gameplay::Vec3;
use ark_gameplay::dinos_breeding_cluster::{DinoRecord, Sex};
use ark_gameplay::inventory::PrimalItem;
use ark_gameplay::structures::{Structure, StructureMaterial, TribeRegistry};
use ark_mods_runtime::profiles::ArkTribe;
use ark_server::live_world_sync::{flush_live_mutations_to_world, hydrate_live_dispatchers_from_world};
use ark_server::net_bridge::LiveDispatchers;
use ark_server::wire_audit::audit_world_wire_contracts;
use ark_world::World;
use ark_world::store::ObjectId;

const TRIBE_ID: i32 = 7001;
const PLAYER_DATA_ID: u64 = 700777;
const CROSSBOW_ID: u64 = 186_342_560u64 << 32 | 14_960_570;
const BERRY_ID: u64 = 555_001;
const SADDLE_ID: u64 = 555_002;
const BLUEPRINT_ID: u64 = 555_003;
const HANDCUFFS_ID: u64 = 555_004;
const STONE_B_ID: u64 = 555_005;
const FRESH_BOW_ID: u64 = 555_006;
const REAL_NEW_ITEM_ID: u64 = 0xCAFE_0001;

// --- tagged-property setters (mirror live_world_sync_e2e fixture style) -----
fn set_i32(w: &mut World, id: ObjectId, name: &str, v: i32) {
    let n = w.names_mut().intern(name);
    let ty = w.names_mut().intern("IntProperty");
    w.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size: 4, index: 0, tag: ue_archive::tagged::Tag::None, value: v.to_le_bytes().to_vec() });
}
fn set_u32(w: &mut World, id: ObjectId, name: &str, v: u32) {
    let n = w.names_mut().intern(name);
    let ty = w.names_mut().intern("UInt32Property");
    w.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size: 4, index: 0, tag: ue_archive::tagged::Tag::None, value: v.to_le_bytes().to_vec() });
}
fn set_u32_indexed(w: &mut World, id: ObjectId, name: &str, index: i32, v: u32) {
    let n = w.names_mut().intern(name);
    let ty = w.names_mut().intern("UInt32Property");
    w.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size: 4, index, tag: ue_archive::tagged::Tag::None, value: v.to_le_bytes().to_vec() });
}
fn set_u16_indexed(w: &mut World, id: ObjectId, name: &str, index: i32, v: u16) {
    let n = w.names_mut().intern(name);
    let ty = w.names_mut().intern("IntProperty");
    w.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size: 2, index, tag: ue_archive::tagged::Tag::None, value: v.to_le_bytes().to_vec() });
}
fn set_f32(w: &mut World, id: ObjectId, name: &str, v: f32) {
    let n = w.names_mut().intern(name);
    let ty = w.names_mut().intern("FloatProperty");
    w.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size: 4, index: 0, tag: ue_archive::tagged::Tag::None, value: v.to_le_bytes().to_vec() });
}
fn set_bool(w: &mut World, id: ObjectId, name: &str, v: bool) {
    let n = w.names_mut().intern(name);
    let ty = w.names_mut().intern("BoolProperty");
    w.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size: 0, index: 0, tag: ue_archive::tagged::Tag::Bool(u8::from(v)), value: Vec::new() });
}
fn set_str(w: &mut World, id: ObjectId, name: &str, v: &str) {
    let n = w.names_mut().intern(name);
    let ty = w.names_mut().intern("StrProperty");
    let mut wr = ue_archive::Writer::default();
    wr.string(&ue_archive::ArkStr::new(v));
    let bytes = wr.into_vec();
    let size = i32::try_from(bytes.len()).unwrap_or(0);
    w.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size, index: 0, tag: ue_archive::tagged::Tag::None, value: bytes });
}
fn set_obj_ref(w: &mut World, id: ObjectId, name: &str, target: ObjectId) {
    let n = w.names_mut().intern(name);
    let ty = w.names_mut().intern("ObjectProperty");
    w.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size: 4, index: 0, tag: ue_archive::tagged::Tag::None, value: (target.index as i32).to_le_bytes().to_vec() });
}
fn set_item_net_id(w: &mut World, id: ObjectId, item_id: u64) {
    let (id1, id2) = ark_server::net_bridge::split_item_id(item_id);
    let item_id_name = w.names_mut().intern("ItemId");
    let struct_ty = w.names_mut().intern("StructProperty");
    let net_id_ty = w.names_mut().intern("ItemNetID");
    let id1_name = w.names_mut().intern("ItemID1");
    let id2_name = w.names_mut().intern("ItemID2");
    let u32_ty = w.names_mut().intern("UInt32Property");
    let none_ref = w.names_mut().none_ref_mut();
    let mut sw = ue_archive::Writer::default();
    ue_archive::tagged::write(
        &mut sw,
        &[
            ue_archive::tagged::Property { name: id1_name, ty: u32_ty, size: 4, index: 0, tag: ue_archive::tagged::Tag::None, value: id1.to_le_bytes().to_vec() },
            ue_archive::tagged::Property { name: id2_name, ty: u32_ty, size: 4, index: 0, tag: ue_archive::tagged::Tag::None, value: id2.to_le_bytes().to_vec() },
        ],
        none_ref,
    );
    let bytes = sw.into_vec();
    let size = i32::try_from(bytes.len()).unwrap_or(0);
    w.objects_mut().set_property(id, ue_archive::tagged::Property { name: item_id_name, ty: struct_ty, size, index: 0, tag: ue_archive::tagged::Tag::Struct(net_id_ty), value: bytes });
}

fn active_count(w: &World) -> usize {
    w.objects().iter_ids().filter(|&id| w.objects().is_active(id)).count()
}
fn find_by_class(w: &World, needle_lower: &str) -> Vec<ObjectId> {
    w.objects()
        .iter_ids()
        .filter(|&id| {
            w.objects().is_active(id)
                && w.objects().class_of(id).is_some_and(|c| w.names().resolve(c).to_ascii_lowercase().contains(needle_lower))
        })
        .collect()
}
fn find_by_item_net_id(w: &World, item_id: u64) -> Option<ObjectId> {
    w.objects().iter_ids().find(|&id| {
        w.objects().is_active(id)
            && w.objects().get_item_net_id(id, w.names()).is_some_and(|(a, b)| ark_server::net_bridge::combine_item_id(a, b) == item_id)
    })
}
fn read_indexed_u16(w: &World, id: ObjectId, name: &str, index: i32) -> Option<u16> {
    let p = w.objects().find_property(id, w.names(), name, index)?;
    let b = w.objects().property_bytes(&p);
    match b.len() {
        2 => Some(u16::from_le_bytes([b[0], b[1]])),
        4 => Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]).min(u16::MAX as u32) as u16),
        1 => Some(u16::from(b[0])),
        _ => None,
    }
}
fn read_quality_index(w: &World, id: ObjectId) -> Option<u32> {
    let p = w.objects().find_property(id, w.names(), "ItemQualityIndex", 0)?;
    let b = w.objects().property_bytes(&p);
    match b.len() {
        1 => Some(u32::from(b[0])),
        2 => Some(u32::from(u16::from_le_bytes([b[0], b[1]]))),
        4 => Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]])),
        _ => None,
    }
}
fn owner_inv_of(w: &World, item: ObjectId) -> Option<ObjectId> {
    if let Some(r) = w.objects().get_obj_ref(item, w.names(), "OwnerInventory") {
        match r {
            ark_world::store::SavedObjRef::Index(idx) if idx >= 0 => {
                if let Some(m) = w.objects().resolve_save_index(idx) {
                    return Some(m);
                }
                let direct = ObjectId { index: idx as u32, generation: 0 };
                if w.objects().is_active(direct) {
                    return Some(direct);
                }
            }
            _ => {}
        }
    }
    w.objects().outer_of(item)
}

// --- synthetic fixture -------------------------------------------------------
struct Fx {
    storage_a_inv: ObjectId,
    storage_b_inv: ObjectId,
    door: ObjectId,
    campfire: ObjectId,
    para: ObjectId,
    para_inv: ObjectId,
    trike: ObjectId,
}

fn build_fixture() -> (World, Fx) {
    let mut w = World::new();
    let loc = |x: f32| [x, 0.0, 100.0, 0.0, 0.0, 0.0];
    let foundation = w.spawn_actor("Floor_Wood_C", loc(0.0));
    let storage_a = w.spawn_actor("StorageBox_Small_C", loc(500.0));
    let storage_b = w.spawn_actor("StorageBox_Large_C", loc(1500.0));
    let door = w.spawn_actor("Door_Wood_C", loc(300.0));
    let campfire = w.spawn_actor("Campfire_C", loc(400.0));
    for id in [foundation, storage_a, storage_b, door, campfire] {
        set_i32(&mut w, id, "TargetingTeam", TRIBE_ID);
        set_f32(&mut w, id, "Health", 9000.0);
        set_f32(&mut w, id, "MaxHealth", 10_000.0);
        set_u32(&mut w, id, "OriginalPlacerPlayerID", PLAYER_DATA_ID as u32);
        set_str(&mut w, id, "OwnerName", "RoundTripSurvivor");
        set_str(&mut w, id, "OriginalOwnerName", "RoundTripSurvivor");
    }
    let storage_a_inv = w.spawn_component(storage_a, "PrimalInventoryBP_Container_C", "ContainerInvA_C").expect("storage A inventory");
    let storage_b_inv = w.spawn_component(storage_b, "PrimalInventoryBP_Container_C", "ContainerInvB_C").expect("storage B inventory");

    // Tamed Parasaur + stock-named status component + dino inventory.
    let para = w.spawn_actor("Para_Character_BP_C", loc(600.0));
    set_i32(&mut w, para, "TargetingTeam", 50_000 + TRIBE_ID);
    set_str(&mut w, para, "TamedName", "Perry");
    set_str(&mut w, para, "TamerString", "SyncSurvivor");
    set_f32(&mut w, para, "TamedTimeStamp", 42.0);
    set_f32(&mut w, para, "BabyAge", 1.0);
    set_u32(&mut w, para, "TamerPlayerID", PLAYER_DATA_ID as u32);
    set_u32(&mut w, para, "DinoID1", 4242);
    set_u32(&mut w, para, "DinoID2", 777);
    let para_status = w.spawn_component(para, "PrimalCharacterStatusComponent", "DinoCharacterStatus_BP_Para_C1").expect("para status");
    set_i32(&mut w, para_status, "BaseCharacterLevel", 12);
    set_f32(&mut w, para_status, "ExperiencePoints", 345.0);
    set_f32(&mut w, para_status, "DinoImprintingQuality", 0.5);
    let para_inv = w.spawn_component(para, "PrimalInventoryBP_Container_C", "DinoInv_C").expect("para inventory");

    // Wild Trike (not yet tamed) with stock identity props + status comp.
    let trike = w.spawn_actor("Trike_Character_BP_C", loc(700.0));
    set_f32(&mut w, trike, "BabyAge", 1.0);
    set_u32(&mut w, trike, "DinoID1", 1111);
    set_u32(&mut w, trike, "DinoID2", 2222);
    let trike_status = w.spawn_component(trike, "PrimalCharacterStatusComponent", "DinoCharacterStatus_BP_Trike_C1").expect("trike status");
    set_i32(&mut w, trike_status, "BaseCharacterLevel", 9);
    set_f32(&mut w, trike_status, "ExperiencePoints", 111.0);

    // Items in storage A (Outer + OwnerInventory Index refs, like stock).
    let mk_item = |w: &mut World, class: &str, inv: ObjectId, item_id: u64| {
        let it = w.spawn_actor(class, loc(500.0));
        w.objects_mut().set_outer(it, inv);
        set_obj_ref(w, it, "OwnerInventory", inv);
        set_item_net_id(w, it, item_id);
        it
    };
    let crossbow = mk_item(&mut w, "PrimalItem_WeaponCrossbow_C", storage_a_inv, CROSSBOW_ID);
    set_u32(&mut w, crossbow, "ItemQuantity", 1);
    set_f32(&mut w, crossbow, "ItemRating", 1.8);
    set_u16_indexed(&mut w, crossbow, "ItemStatValues", 0, 567);
    set_u16_indexed(&mut w, crossbow, "ItemStatValues", 2, 1234);
    set_u32_indexed(&mut w, crossbow, "ItemQualityIndex", 0, 2);
    set_f32(&mut w, crossbow, "ItemDurability", 87.5);
    set_bool(&mut w, crossbow, "bIsBlueprint", false);
    set_str(&mut w, crossbow, "CustomItemName", "Apprentice Bow");

    let berry = mk_item(&mut w, "PrimalItemResource_Berry_C", storage_a_inv, BERRY_ID);
    set_u32(&mut w, berry, "ItemQuantity", 7);

    let saddle = mk_item(&mut w, "PrimalItemArmor_Saddle_C", storage_a_inv, SADDLE_ID);
    set_u32(&mut w, saddle, "ItemQuantity", 1);
    set_f32(&mut w, saddle, "ItemRating", 1.2);
    set_f32(&mut w, saddle, "ItemDurability", 44.0);

    let blueprint = mk_item(&mut w, "PrimalItem_WeaponStoneHatchet_C", storage_a_inv, BLUEPRINT_ID);
    set_u32(&mut w, blueprint, "ItemQuantity", 1);
    set_bool(&mut w, blueprint, "bIsBlueprint", true);
    set_f32(&mut w, blueprint, "ItemRating", 0.5);
    set_f32(&mut w, blueprint, "ItemDurability", 20.0);

    // Stock-shaped NaN hazard: SavedDurability=NaN must survive untouched
    // on the unmodified item and never leak into ItemDurability writes.
    let handcuffs = mk_item(&mut w, "PrimalItem_WeaponHandcuffs_C", storage_a_inv, HANDCUFFS_ID);
    set_u32(&mut w, handcuffs, "ItemQuantity", 1);
    set_f32(&mut w, handcuffs, "SavedDurability", f32::NAN);
    set_f32(&mut w, handcuffs, "ItemDurability", 10.0);

    let stone_b = mk_item(&mut w, "PrimalItemResource_Stone_C", storage_b_inv, STONE_B_ID);
    set_u32(&mut w, stone_b, "ItemQuantity", 33);

    let _ = (para_status, trike_status, crossbow, berry, saddle, blueprint, handcuffs, stone_b);
    let fx = Fx { storage_a_inv, storage_b_inv, door, campfire, para, para_inv, trike };
    (w, fx)
}

fn hydrate(w: &World, live: &mut LiveDispatchers) -> ark_server::live_world_sync::LiveHydrationReport {
    let tribe_files: HashMap<i32, ArkTribe> = [(TRIBE_ID, ArkTribe::new_minimal(TRIBE_ID, "RoundTripTribe", PLAYER_DATA_ID as u32, "RoundTripSurvivor", "TheIsland"))]
        .into_iter()
        .collect();
    hydrate_live_dispatchers_from_world(w, &HashMap::new(), &tribe_files, &TribeRegistry::new(), live)
}

fn take_item(live: &mut LiveDispatchers, inv_oid: ObjectId, item_id: u64) -> PrimalItem {
    let inv = live.container_inventories.get_mut(&inv_oid).expect("container inventory live");
    let pos = inv.inv.items.iter().position(|i| i.id == item_id).expect("item in source container");
    inv.inv.items.remove(pos)
}

#[test]
fn hermetic_full_session_round_trip() {
    let (mut world, fx) = build_fixture();
    let objects_before = active_count(&world);
    let mut live = LiveDispatchers::new();
    let report = hydrate(&world, &mut live);
    assert!(report.structures >= 5, "fixture structures hydrated: {report:?}");
    assert_eq!(report.tamed_dinos, 1, "only Perry is tamed at hydrate: {report:?}");
    assert!(live.container_inventories.contains_key(&fx.storage_a_inv), "storage A inventory hydrated");
    assert!(live.container_inventories.contains_key(&fx.para_inv), "dino inventory hydrated");
    let a_items: HashSet<u64> = live.container_inventories[&fx.storage_a_inv].inv.items.iter().map(|i| i.id).collect();
    assert!(a_items.contains(&CROSSBOW_ID) && a_items.contains(&BERRY_ID) && a_items.contains(&SADDLE_ID), "storage A items hydrated: {a_items:?}");
    let crossbow_live = live.container_inventories[&fx.storage_a_inv].find_item(CROSSBOW_ID).expect("crossbow live").clone();
    assert_eq!(crossbow_live.rating, 1.8);
    assert_eq!(crossbow_live.stat_values[2], 1234);
    assert_eq!(crossbow_live.quality_index, Some(2));
    assert_eq!(crossbow_live.durability, 87.5);

    // --- Mutate every subsystem ---------------------------------------------
    // Transfer berry A -> B (whole stack, same world object must survive).
    let berry_item = take_item(&mut live, fx.storage_a_inv, BERRY_ID);
    live.container_inventories.get_mut(&fx.storage_b_inv).expect("B inv").inv.items.push(berry_item);
    // Equip saddle on Perry: A items -> dino inventory equipped.
    let saddle_item = take_item(&mut live, fx.storage_a_inv, SADDLE_ID);
    live.container_inventories.get_mut(&fx.para_inv).expect("dino inv").inv.equipped.push(saddle_item);
    // Mutate crossbow quality fields in place.
    {
        let inv = live.container_inventories.get_mut(&fx.storage_a_inv).expect("A inv");
        let bow = inv.inv.items.iter_mut().find(|i| i.id == CROSSBOW_ID).expect("crossbow");
        bow.durability = 60.0;
        bow.rating = 2.1;
        bow.stat_values[0] = 999;
        bow.custom_name = "Apprentice Bow MK2".to_string();
    }
    // Consume the blueprint (removed from live -> destroyed in world).
    let _bp = take_item(&mut live, fx.storage_a_inv, BLUEPRINT_ID);
    // Craft a fresh Apprentice bow into storage A (brand-new item id).
    let mut fresh = PrimalItem::resource(FRESH_BOW_ID, "PrimalItem_WeaponCrossbow_C", 1, 1, 2.0);
    fresh.uses_durability = true;
    fresh.durability = 90.0;
    fresh.rating = 2.5;
    fresh.stat_values[1] = 777;
    fresh.quality_index = Some(3);
    fresh.custom_name = "Fresh Bow".to_string();
    live.container_inventories.get_mut(&fx.storage_a_inv).expect("A inv").inv.items.push(fresh);

    // Place a new foundation + destroy the door + damage the campfire.
    let placed_sid = 9999u32;
    live.structure_world.structures.insert(
        placed_sid,
        Structure::new(
            placed_sid,
            "Floor_Wood_C",
            StructureMaterial::Wood,
            Vec3::new(5000.0, 0.0, 100.0),
            TRIBE_ID,
            PLAYER_DATA_ID,
            10_000.0,
            true,
            0.0,
        ),
    );
    let door_sid = fx.door.index + 1;
    assert!(live.structure_world.structures.remove(&door_sid).is_some(), "door live before destroy");
    let fire_sid = fx.campfire.index + 1;
    live.structure_world.structures.get_mut(&fire_sid).expect("campfire live").health = 123.5;

    // Tame the wild Trike in place (record + world mapping, as a
    // tame-completion path produces), rename + level Perry.
    let trike_loc = world.objects().location_of(fx.trike).expect("trike loc");
    let trike_did = u64::from(fx.trike.index + 1);
    let mut trike_rec = DinoRecord::new(trike_did, "Trike_Character_BP_C", Sex::Male);
    trike_rec.location = [trike_loc[0], trike_loc[1], trike_loc[2]];
    trike_rec.tamed = true;
    trike_rec.tribe_id = TRIBE_ID as u64;
    trike_rec.owner_player_id = PLAYER_DATA_ID;
    trike_rec.name = "TrikeTame".to_string();
    trike_rec.level = 21;
    trike_rec.xp = 999.0;
    live.dinos.dinos.push(trike_rec);
    live.dino_world_ids.insert(trike_did, fx.trike);
    let para_did = u64::from(fx.para.index + 1);
    for d in live.dinos.dinos.iter_mut() {
        if d.id == para_did {
            d.name = "PerryRT".to_string();
            d.level = 33;
            d.xp = 12_345.0;
            d.saddle_item = Some("PrimalItemArmor_Saddle_C".to_string());
        }
    }

    let flush = flush_live_mutations_to_world(&mut world, &mut live);
    eprintln!("test1 flush: {flush:?}");
    assert!(flush.structures_spawned >= 1, "placed foundation spawned: {flush:?}");
    assert!(flush.structures_destroyed >= 1, "door destroyed: {flush:?}");
    assert!(flush.items_spawned >= 1, "fresh bow spawned: {flush:?}");
    assert!(flush.items_destroyed >= 1, "blueprint destroyed: {flush:?}");
    assert!(flush.dinos_updated >= 1, "dino tame/rename flushed: {flush:?}");
    assert!(flush.items_updated >= 1, "moved/mutated items updated in place: {flush:?}");

    let bytes = world.export_save_bytes();
    let parsed = ark_save::read(&bytes).expect("ark_save::read exported .ark v9");
    assert!(!parsed.objects.is_empty(), "exported save has objects");
    let (reloaded, _stats) = World::load_save_bytes(&bytes).expect("re-parse exported .ark v9");

    // --- Wire contract + conservation ---------------------------------------
    let audit = audit_world_wire_contracts(&reloaded, None);
    eprintln!("test1 reloaded audit: {}", audit.format_summary());
    assert!(audit.hard_failures.is_empty(), "wire hard failures: {:?}", audit.hard_failures);
    assert_eq!(audit.orphan_items, 0, "zero orphan items after round-trip");
    assert_eq!(active_count(&reloaded), objects_before, "object census conserved (+placed foundation +fresh bow -door -blueprint = net 0)");

    // Destroyed door never resurrects; placed foundation persists exactly.
    assert!(find_by_class(&reloaded, "door_wood").is_empty(), "destroyed door must not resurrect");
    let foundations = find_by_class(&reloaded, "floor_wood");
    assert_eq!(foundations.len(), 2, "original + placed foundations: {foundations:?}");
    let placed = foundations
        .iter()
        .copied()
        .find(|&id| reloaded.objects().location_of(id).is_some_and(|l| l[0] == 5000.0))
        .expect("placed foundation at x=5000");
    assert_eq!(reloaded.objects().get_i32(placed, reloaded.names(), "TargetingTeam"), Some(TRIBE_ID));
    assert_eq!(reloaded.objects().get_str(placed, reloaded.names(), "OriginalOwnerName").as_deref(), Some(""));
    assert_eq!(reloaded.objects().get_u32(placed, reloaded.names(), "OriginalPlacerPlayerID"), Some(PLAYER_DATA_ID as u32));
    let fires = find_by_class(&reloaded, "campfire");
    assert_eq!(fires.len(), 1);
    assert_eq!(reloaded.objects().get_f32(fires[0], reloaded.names(), "Health"), Some(123.5), "campfire damage persisted");

    // Crossbow: exact ItemNetID + every mutated quality field.
    let bow2 = find_by_item_net_id(&reloaded, CROSSBOW_ID).expect("crossbow after reload");
    assert_eq!(reloaded.objects().get_f32(bow2, reloaded.names(), "ItemRating"), Some(2.1));
    assert_eq!(reloaded.objects().get_f32(bow2, reloaded.names(), "ItemDurability"), Some(60.0));
    assert_eq!(read_indexed_u16(&reloaded, bow2, "ItemStatValues", 0), Some(999));
    assert_eq!(read_indexed_u16(&reloaded, bow2, "ItemStatValues", 2), Some(1234), "unmutated stat roll preserved");
    assert_eq!(read_quality_index(&reloaded, bow2), Some(2));
    assert_eq!(reloaded.objects().get_str(bow2, reloaded.names(), "CustomItemName").as_deref(), Some("Apprentice Bow MK2"));
    // NB: in-memory Outer links do not survive .ark export (stock parentage
    // lives in name chains); the OwnerInventory object ref is the durable link.
    assert_eq!(
        owner_inv_of(&reloaded, bow2).and_then(|o| reloaded.objects().class_of(o)).map(|c| reloaded.names().resolve(c).to_string()),
        Some("PrimalInventoryBP_Container_C".to_string()),
        "crossbow OwnerInventory resolves to a container inventory"
    );
    assert_eq!(
        owner_inv_of(&reloaded, bow2).and_then(|o| reloaded.objects().outer_of(o)).and_then(|so| reloaded.objects().class_of(so)).map(|c| reloaded.names().resolve(c).to_string()),
        Some("StorageBox_Small_C".to_string()),
        "crossbow still in storage A"
    );

    // Berry transferred A -> B as the same item id/qty; saddle equipped on dino.
    let berry2 = find_by_item_net_id(&reloaded, BERRY_ID).expect("berry after reload");
    assert_eq!(reloaded.objects().get_u32(berry2, reloaded.names(), "ItemQuantity"), Some(7));
    assert_eq!(
        owner_inv_of(&reloaded, berry2).and_then(|o| reloaded.objects().outer_of(o)).and_then(|so| reloaded.objects().class_of(so)).map(|c| reloaded.names().resolve(c).to_string()),
        Some("StorageBox_Large_C".to_string()),
        "berry OwnerInventory -> storage B structure"
    );
    let saddle2 = find_by_item_net_id(&reloaded, SADDLE_ID).expect("saddle after reload");
    assert_eq!(reloaded.objects().get_bool(saddle2, reloaded.names(), "bEquippedItem"), Some(true), "saddle equipped flag persisted");
    assert_eq!(
        owner_inv_of(&reloaded, saddle2).and_then(|o| reloaded.objects().class_of(o)).map(|c| reloaded.names().resolve(c).to_string()),
        Some("PrimalInventoryBP_Container_C".to_string()),
        "saddle OwnerInventory resolves to the dino inventory component"
    );
    assert_eq!(
        owner_inv_of(&reloaded, saddle2).and_then(|o| reloaded.objects().outer_of(o)).and_then(|so| reloaded.objects().class_of(so)).map(|c| reloaded.names().resolve(c).to_string()),
        Some("Para_Character_BP_C".to_string()),
        "saddle OwnerInventory -> Perry"
    );

    // Blueprint consumed and gone; fresh bow exact; handcuffs stock NaN preserved.
    assert!(find_by_item_net_id(&reloaded, BLUEPRINT_ID).is_none(), "consumed blueprint must not survive");
    let fresh2 = find_by_item_net_id(&reloaded, FRESH_BOW_ID).expect("fresh bow after reload (ItemNetID round-trip)");
    assert_eq!(reloaded.objects().get_f32(fresh2, reloaded.names(), "ItemRating"), Some(2.5));
    assert_eq!(read_indexed_u16(&reloaded, fresh2, "ItemStatValues", 1), Some(777));
    assert_eq!(read_quality_index(&reloaded, fresh2), Some(3));
    let fresh_dur = reloaded.objects().get_f32(fresh2, reloaded.names(), "ItemDurability").expect("fresh durability finite");
    assert!(fresh_dur.is_finite() && fresh_dur == 90.0, "fresh bow durability finite: {fresh_dur}");
    let cuffs2 = find_by_item_net_id(&reloaded, HANDCUFFS_ID).expect("handcuffs after reload");
    let saved_dur = reloaded.objects().get_f32(cuffs2, reloaded.names(), "SavedDurability").expect("stock NaN SavedDurability preserved");
    assert!(saved_dur.is_nan(), "unmodified handcuffs keep stock NaN SavedDurability bytes");
    assert_eq!(reloaded.objects().get_f32(cuffs2, reloaded.names(), "ItemDurability"), Some(10.0), "unmodified handcuffs ItemDurability untouched");

    // Dinos: Perry renamed/leveled with TamerString preserved; Trike now tamed.
    let paras = find_by_class(&reloaded, "para_character");
    assert_eq!(paras.len(), 1);
    assert_eq!(reloaded.objects().get_str(paras[0], reloaded.names(), "TamedName").as_deref(), Some("PerryRT"));
    assert_eq!(reloaded.objects().get_str(paras[0], reloaded.names(), "TamerString").as_deref(), Some("SyncSurvivor"), "TamerString preserved across rename flush");
    assert_eq!(reloaded.objects().get_i32(paras[0], reloaded.names(), "TargetingTeam"), Some(50_000 + TRIBE_ID));
    assert_eq!(reloaded.objects().get_u32(paras[0], reloaded.names(), "DinoID1"), Some(4242));
    let trikes = find_by_class(&reloaded, "trike_character");
    assert_eq!(trikes.len(), 1, "tame-in-place must not duplicate the wild Trike");
    assert_eq!(reloaded.objects().get_str(trikes[0], reloaded.names(), "TamedName").as_deref(), Some("TrikeTame"));
    assert_eq!(reloaded.objects().get_i32(trikes[0], reloaded.names(), "TargetingTeam"), Some(50_000 + TRIBE_ID));
    assert_eq!(reloaded.objects().get_u32(trikes[0], reloaded.names(), "TamerPlayerID"), Some(PLAYER_DATA_ID as u32));
    assert_eq!(reloaded.objects().get_u32(trikes[0], reloaded.names(), "DinoID1"), Some(1111), "wild DinoID1 preserved through tame");
    assert_eq!(reloaded.objects().get_u32(trikes[0], reloaded.names(), "DinoID2"), Some(2222));

    // Re-hydrate: live view matches the persisted mutations exactly.
    let mut live2 = LiveDispatchers::new();
    let report2 = hydrate(&reloaded, &mut live2);
    assert_eq!(report2.tamed_dinos, 2, "Perry + newly tamed Trike rehydrate tamed: {report2:?}");
    assert!(live2.dinos.dinos.iter().any(|d| d.name == "PerryRT" && d.level == 33 && d.xp == 12_345.0), "Perry level/XP round-trip: {:?}", live2.dinos.dinos);
    assert!(live2.dinos.dinos.iter().any(|d| d.name == "TrikeTame" && d.level == 21 && d.xp == 999.0), "Trike level/XP round-trip");
    let saddle_equipped = live2.container_inventories.values().any(|inv| inv.inv.equipped.iter().any(|i| i.id == SADDLE_ID));
    assert!(saddle_equipped, "saddle rehydrates into an equipped slot");
    assert!(live2.item_world_ids.contains_key(&CROSSBOW_ID), "crossbow ItemNetID rehydrates to same live id");
}

#[test]
fn double_round_trip_is_idempotent() {
    let (mut world, fx) = build_fixture();
    let objects_before = active_count(&world);

    // Cycle 1: hydrate -> move berry A->B -> flush -> export -> reload.
    let mut live = LiveDispatchers::new();
    let _ = hydrate(&world, &mut live);
    let berry_item = take_item(&mut live, fx.storage_a_inv, BERRY_ID);
    live.container_inventories.get_mut(&fx.storage_b_inv).expect("B inv").inv.items.push(berry_item);
    let f1 = flush_live_mutations_to_world(&mut world, &mut live);
    assert!(f1.items_updated >= 1, "cycle1 berry transfer flushed: {f1:?}");
    let bytes1 = world.export_save_bytes();
    let (world1, _) = World::load_save_bytes(&bytes1).expect("cycle1 reload");
    assert_eq!(active_count(&world1), objects_before, "cycle1 census steady");
    let audit1 = audit_world_wire_contracts(&world1, None);
    assert!(audit1.hard_failures.is_empty(), "cycle1 hard failures: {:?}", audit1.hard_failures);
    assert_eq!(audit1.orphan_items, 0);

    // Cycle 2: hydrate -> idle flush -> export -> reload. Nothing may drift.
    let mut world1 = world1;
    let mut live2 = LiveDispatchers::new();
    let _ = hydrate(&world1, &mut live2);
    let f2 = flush_live_mutations_to_world(&mut world1, &mut live2);
    let bytes2 = world1.export_save_bytes();
    let (world2, _) = World::load_save_bytes(&bytes2).expect("cycle2 reload");
    eprintln!("test3 cycle2 idle flush: {f2:?}");
    assert_eq!(active_count(&world2), objects_before, "cycle2 census steady (no duplication)");
    let audit2 = audit_world_wire_contracts(&world2, None);
    assert!(audit2.hard_failures.is_empty(), "cycle2 hard failures: {:?}", audit2.hard_failures);
    assert_eq!(audit2.orphan_items, 0);
    assert_eq!(audit2.objects, audit1.objects);
    assert_eq!(audit2.items, audit1.items);
    assert_eq!(audit2.structures, audit1.structures);

    // Berry still in B after both cycles, same id/qty.
    let berry2 = find_by_item_net_id(&world2, BERRY_ID).expect("berry after cycle2");
    assert_eq!(world2.objects().get_u32(berry2, world2.names(), "ItemQuantity"), Some(7));
    assert!(find_by_item_net_id(&world2, BLUEPRINT_ID).is_some(), "untouched blueprint survives both cycles");
    assert!(find_by_item_net_id(&world2, CROSSBOW_ID).is_some(), "crossbow survives both cycles");
}

fn real_save_path() -> Option<PathBuf> {
    if let Some(v) = std::env::var_os("OPENARK_AUDIT_SAVE") {
        let p = PathBuf::from(v);
        return p.is_file().then_some(p);
    }
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let relative = manifest.join("../../../ark-render/target/parity-1to1/TheIsland.ark");
    if relative.is_file() {
        return Some(relative);
    }
    let main_repo = Path::new(r"C:\Users\Jk101\Projects\OpenARK\ark-render\target\parity-1to1\TheIsland.ark");
    main_repo.is_file().then(|| main_repo.to_path_buf())
}

#[test]
fn real_theisland_save_lossless_round_trip() {
    let Some(save_path) = real_save_path() else {
        eprintln!("real_theisland_save_lossless_round_trip: TheIsland.ark absent; skipping");
        return;
    };
    let bytes_in = std::fs::read(&save_path).expect("read real TheIsland.ark (read-only)");
    let parsed = ark_save::read(&bytes_in).expect("ark_save::read real save");
    assert!(!parsed.objects.is_empty(), "real save parses with objects");
    let (mut world, _stats) = World::load_save_bytes(&bytes_in).expect("load real save");
    let objects_before = active_count(&world);
    let audit_before = audit_world_wire_contracts(&world, None);
    eprintln!("real save before: {} objects_before={} bytes_in={}", audit_before.format_summary(), objects_before, bytes_in.len());
    assert!(audit_before.hard_failures.is_empty(), "real save baseline hard failures: {:?}", audit_before.hard_failures);
    assert_eq!(audit_before.orphan_items, 0);

    let mut live = LiveDispatchers::new();
    let report = hydrate_live_dispatchers_from_world(&world, &HashMap::new(), &HashMap::new(), &TribeRegistry::new(), &mut live);
    eprintln!("real save hydration: {report:?}");
    assert_eq!(report.tamed_dinos, 13, "13 tamed dinos in real TheIsland.ark: {report:?}");
    // Count saved records separately from distinct structures. Every repeated
    // record must match a live actor by GUID, class and object path.
    let store = world.objects();
    let identity = |oid| {
        let guid = store.guid_of(oid).filter(|g| *g != [0; 16])?;
        let path = store.full_name(oid, world.names()).filter(|s| !s.is_empty())?;
        Some((guid, store.class_of(oid)?, path.to_ascii_lowercase()))
    };
    let canonical: HashSet<_> = live.structure_world_ids.values().copied().collect();
    assert_eq!(canonical.len(), report.structures);
    let mut represented = HashMap::new();
    for &oid in &canonical {
        if let Some(key) = identity(oid) {
            assert!(represented.insert(key, oid).is_none(), "duplicate live structure");
        }
    }
    let mut copies = HashMap::new();
    for id in store.iter_ids().filter(|&id| store.is_active(id)) {
        if let Some(oid) = identity(id).and_then(|key| represented.get(&key)) {
            *copies.entry(*oid).or_insert(0usize) += 1;
        }
    }
    let records = canonical.iter().map(|oid| copies.get(oid).copied().unwrap_or(1)).sum::<usize>();
    assert!(records >= 900, "missing saved structures: {records} records for {report:?}");
    assert!(report.container_items >= 414, "414+ container items expected: {report:?}");

    // Pick containers deterministically (sorted by ObjectId index).
    let mut container_oids: Vec<ObjectId> = live.container_inventories.keys().copied().collect();
    container_oids.sort_by_key(|o| o.index);
    let a_oid = container_oids
        .iter()
        .copied()
        .find(|o| live.container_inventories[o].inv.items.len() >= 2)
        .expect("a real container with >=2 items");
    let b_oid = container_oids.iter().copied().find(|&o| o != a_oid).expect("a second real container");

    // Move one real item A -> B (same live id).
    let moved_id = live.container_inventories[&a_oid].inv.items[0].id;
    let moved_class = live.container_inventories[&a_oid].inv.items[0].class_name.clone();
    let moved_item = take_item(&mut live, a_oid, moved_id);
    live.container_inventories.get_mut(&b_oid).expect("B inv").inv.items.push(moved_item);

    // Mutate another real item in A: +3 quantity, finite durability 42 when durable.
    let mut_oid_item = live.container_inventories[&a_oid].inv.items[0].id;
    let expected_qty = {
        let inv = live.container_inventories.get_mut(&a_oid).expect("A inv");
        let it = inv.inv.items.iter_mut().find(|i| i.id == mut_oid_item).expect("mutate item");
        it.quantity += 3;
        if it.uses_durability {
            it.durability = 42.0;
        }
        it.quantity
    };

    // Add a brand-new item to B.
    let mut fresh = PrimalItem::resource(REAL_NEW_ITEM_ID, "PrimalItemResource_Stone_C", 4, 100, 0.5);
    fresh.rating = 1.5;
    live.container_inventories.get_mut(&b_oid).expect("B inv").inv.items.push(fresh);

    // Place a test campfire; destroy one container-less real structure.
    let placed_sid = 900_000_001u32;
    let destroy_sid = {
        let mut sids: Vec<u32> = live.structure_world_ids.keys().copied().collect();
        sids.sort_unstable();
        sids.iter()
            .copied()
            .find(|sid| {
                let oid = live.structure_world_ids[sid];
                let has_inv = live.container_inventories.keys().any(|inv| world.objects().outer_of(*inv) == Some(oid));
                let class = &live.structure_world.structures[sid].class_name;
                !has_inv && !class.to_ascii_lowercase().contains("campfire")
            })
            .expect("a container-less structure to destroy")
    };
    let destroy_class = live.structure_world.structures[&destroy_sid].class_name.clone();
    let destroyed_records = copies.get(&live.structure_world_ids[&destroy_sid]).copied().unwrap_or(1);
    let destroy_loc = live.structure_world.structures[&destroy_sid].location;
    live.structure_world
        .structures
        .insert(
            placed_sid,
            Structure::new(
                placed_sid,
                "Campfire_C",
                StructureMaterial::Wood,
                Vec3::new(destroy_loc.x + 250.0, destroy_loc.y, destroy_loc.z),
                0,
                0,
                500.0,
                false,
                0.0,
            ),
        );
    assert!(live.structure_world.structures.remove(&destroy_sid).is_some());

    // Tick 60 frames, then flush + export (memory only; source untouched).
    let start_now = world.clock().world_time_seconds();
    for i in 0..60 {
        let _ = live.tick_live_subsystems(1.0 / 30.0, start_now + f64::from(1.0f32 / 30.0) * f64::from(i as u32 + 1));
    }
    let flush = flush_live_mutations_to_world(&mut world, &mut live);
    eprintln!("real save flush: {flush:?}");
    assert_eq!(flush.structures_spawned, 1, "placed campfire spawned once: {flush:?}");
    assert_eq!(flush.structures_destroyed, destroyed_records, "all copies removed: {flush:?}");
    assert!(flush.items_spawned >= 1, "fresh item spawned: {flush:?}");

    let bytes_out = world.export_save_bytes();
    let parsed_out = ark_save::read(&bytes_out).expect("ark_save::read exported real .ark");
    assert!(!parsed_out.objects.is_empty());
    let (reloaded, _) = World::load_save_bytes(&bytes_out).expect("re-parse exported real .ark");

    let audit = audit_world_wire_contracts(&reloaded, None);
    eprintln!("real save reloaded audit: {}", audit.format_summary());
    assert!(audit.hard_failures.is_empty(), "reloaded real save hard failures: {:?} (destroyed={destroy_class})", audit.hard_failures);
    assert_eq!(audit.orphan_items, 0, "zero orphan items after real round-trip");
    assert_eq!(audit.objects + destroyed_records, objects_before + 2, "campfire and fresh item added");
    assert_eq!(audit.structures + destroyed_records, audit_before.structures + 1, "one structure placed");
    assert_eq!(audit.items, audit_before.items + 1, "items net +1 (fresh item; moved/mutated preserved)");

    // No NaN ItemDurability written anywhere; stock handcuffs NaN preserved x4.
    let mut nan_durability = 0usize;
    let mut handcuffs_nan = 0usize;
    for id in reloaded.objects().iter_ids() {
        if !reloaded.objects().is_active(id) {
            continue;
        }
        if let Some(d) = reloaded.objects().get_f32(id, reloaded.names(), "ItemDurability")
            && !d.is_finite()
        {
            nan_durability += 1;
        }
        let cls = reloaded.objects().class_of(id).map_or_else(String::new, |c| reloaded.names().resolve(c));
        if cls.contains("Handcuffs")
            && reloaded.objects().get_f32(id, reloaded.names(), "SavedDurability").is_some_and(|v| v.is_nan())
        {
            handcuffs_nan += 1;
        }
    }
    assert_eq!(nan_durability, 0, "no NaN ItemDurability after flush");
    assert_eq!(handcuffs_nan, 4, "4 stock handcuffs SavedDurability=NaN preserved unmodified");

    // Destroyed structure class count dropped by exactly one; campfire placed.
    let before_class_count = find_by_class(&world, &destroy_class.to_ascii_lowercase()).len();
    let _ = before_class_count; // world mutated in place; count via audit structures above
    assert!(!find_by_class(&reloaded, "campfire_c").is_empty(), "placed campfire persisted");

    // Rehydrate: tamed dinos + items survive with exact ids.
    let mut live2 = LiveDispatchers::new();
    let report2 = hydrate_live_dispatchers_from_world(&reloaded, &HashMap::new(), &HashMap::new(), &TribeRegistry::new(), &mut live2);
    eprintln!("real save rehydration: {report2:?}");
    assert_eq!(report2.tamed_dinos, report.tamed_dinos, "all tamed dinos survive");
    assert_eq!(report2.structures, report.structures, "hydrated structures net conserved");
    assert_eq!(report2.container_items, report.container_items + 1, "container items +1 fresh, moved preserved");
    assert!(live2.item_world_ids.contains_key(&moved_id), "moved real item {moved_class} id={moved_id} survives transfer");
    assert!(live2.item_world_ids.contains_key(&REAL_NEW_ITEM_ID), "fresh real item survives by ItemNetID");
    let stone = live2.container_inventories.values().find_map(|inv| inv.find_item(REAL_NEW_ITEM_ID)).unwrap();
    assert!(!stone.uses_durability, "a saved resource must not reload as broken gear");
    let mutated = live2
        .container_inventories
        .values()
        .flat_map(|inv| inv.inv.items.iter().chain(inv.inv.equipped.iter()))
        .find(|i| i.id == mut_oid_item)
        .expect("mutated real item after reload");
    assert_eq!(mutated.quantity, expected_qty, "mutated quantity persisted");
    eprintln!(
        "real round-trip metrics: objects {objects_before} -> {} audit_structures {} -> {} audit_items {} -> {} tamed {} container_items {} -> {} flush={flush:?}",
        audit.objects, audit_before.structures, audit.structures, audit_before.items, audit.items, report2.tamed_dinos, report.container_items, report2.container_items
    );
}

#[path = "support/continuity.rs"]
mod continuity;
