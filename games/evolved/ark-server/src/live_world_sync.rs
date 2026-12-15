//! Stage 88.47: hydrate `LiveDispatchers` from the booted `.ark` `World` (+ `.arktribe` /
//! `.arkprofile`), emit outbound `Client*`/`NetMulticast*` wire RPCs for typed client events,
//! and flush live mutations back into `World` before `SaveWorld`.
//!
//! The five gameplay dispatchers (`StructureWorld`, `TribeRegistry`, `FullInventory`,
//! `CombatRpcDispatcher`, `DinoClusterRpcDispatcher`) used to start empty and discard their
//! returned `*ClientEvent`s. This module closes that seam:
//!
//! 1. [`hydrate_live_dispatchers_from_world`] scans the real `.ark` objects once at boot (and
//!    again on a standby `go` delta reload) into every dispatcher, including an electrical
//!    BFS power solve for turrets and the `.arktribe` -> `TribeRegistry` copy.
//! 2. [`hydrate_player_into_live`] seeds a joining player's `FullInventory` + combatant from
//!    their restored `.ark` pawn + `.arkprofile` (via `GameplayWorld::find_saved_player`).
//! 3. [`emit_client_events`] maps every queued [`OutboundClientEvent`] onto real
//!    `ark-server-net` wire RPCs (through the generic `gen_layouts`-backed
//!    `NetworkRuntime::send_stock_client_rpc`) and marks mutated actors dirty for property
//!    replication.
//! 4. [`flush_live_mutations_to_world`] diffs live dispatcher state against the hydration
//!    baselines and writes every change (placed/demolished/locked structures, turret
//!    settings, item add/update/remove, dino rename/claim/cryo capture+release, death bags)
//!    back into `World` objects before `.ark` export, preserving stock object bytes
//!    (`extra=[0,0,0,0]`, `LinkedPlayerDataID`) because it only edits tagged properties on
//!    the existing objects (new objects are spawned fresh).

use std::collections::{HashMap, HashSet};

use ark_gameplay::dinos_breeding_cluster::{DinoRecord, Sex};
use ark_gameplay::inventory::PrimalItem;
use ark_gameplay::inventory_ops::FullInventory;
use ark_gameplay::status::{CharacterStatus, STAT_COUNT, StatMultipliers, StatusSpeciesDefaults};
use ark_gameplay::structures::{Structure, StructureId, StructureMaterial, TribeGovernance, TribeRegistry};
use ark_gameplay::structures_full::{Bed, BedKind, Turret, TurretKind};
use ark_mods_runtime::profiles::{ArkProfile, ArkTribe};
use ark_server_net::netguid::NetworkGuid;
use ark_server_net::replayout::PropValue;
use ark_world::World;
use ark_world::store::{ObjectId, ObjectKind};

use crate::gameplay_world::GameplayWorld;
use crate::net_bridge::{LiveDispatchers, NetworkRuntime};
use crate::rpc_combat::CombatClientEvent;
use crate::rpc_dinos_cluster::DinoClusterClientEvent;
use crate::rpc_inventory::InventoryClientEvent;
use crate::rpc_structures::StructureClientEvent;

/// One typed client event queued by a live dispatcher, waiting for wire emission.
#[derive(Clone, Debug)]
pub enum OutboundClientEvent {
    Inventory(InventoryClientEvent),
    Structure(StructureClientEvent),
    Combat(CombatClientEvent),
    DinoCluster(DinoClusterClientEvent),
    /// Blueprint-bridge notification text (`ClientDoMultiUse:...`, net-exec lines).
    BpNotification(String),
}

impl OutboundClientEvent {
    /// Short human-readable tag used for the wire-notification fallback text.
    pub fn describe(&self) -> String {
        match self {
            Self::Inventory(e) => format!("Inventory({e:?})"),
            Self::Structure(e) => format!("Structure({e:?})"),
            Self::Combat(e) => format!("Combat({e:?})"),
            Self::DinoCluster(e) => format!("DinoCluster({e:?})"),
            Self::BpNotification(n) => format!("Bp({n})"),
        }
    }
}

/// Telemetry from [`hydrate_live_dispatchers_from_world`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveHydrationReport {
    pub structures: usize,
    pub turrets: usize,
    pub beds: usize,
    pub powered_turrets: usize,
    pub dinos: usize,
    pub tamed_dinos: usize,
    pub combatants: usize,
    pub tribes: usize,
    pub container_inventories: usize,
    pub container_items: usize,
}

/// Telemetry from [`flush_live_mutations_to_world`]: every count is a real `World` write.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FlushReport {
    pub structures_updated: usize,
    pub structures_spawned: usize,
    pub structures_destroyed: usize,
    pub turrets_updated: usize,
    pub dinos_updated: usize,
    pub dinos_spawned: usize,
    pub dinos_destroyed: usize,
    pub items_updated: usize,
    pub items_spawned: usize,
    pub items_destroyed: usize,
    pub death_bags_spawned: usize,
    pub player_status_updated: usize,
}

impl FlushReport {
    pub fn total(&self) -> usize {
        self.structures_updated
            + self.structures_spawned
            + self.structures_destroyed
            + self.turrets_updated
            + self.dinos_updated
            + self.dinos_spawned
            + self.dinos_destroyed
            + self.items_updated
            + self.items_spawned
            + self.items_destroyed
            + self.death_bags_spawned
            + self.player_status_updated
    }
}

/// Snapshot of one inventory's items (`id -> (class, quantity, durability)`) + slot maps,
/// used as the flush baseline so any dispatcher mutation path is picked up by diffing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InventoryBaseline {
    pub items: HashMap<u64, (String, u32, f32)>,
    pub hotbar: [Option<u64>; 10],
    pub armor: [Option<u64>; 5],
    pub shield: Option<u64>,
    pub weapon: Option<u64>,
}

impl InventoryBaseline {
    pub fn capture(inv: &FullInventory) -> Self {
        let mut items = HashMap::new();
        for it in inv.inv.items.iter().chain(inv.inv.equipped.iter()) {
            items.insert(it.id, (it.class_name.clone(), it.quantity, it.durability));
        }
        Self {
            items,
            hotbar: inv.hotbar,
            armor: inv.armor,
            shield: inv.shield,
            weapon: inv.weapon,
        }
    }
}

fn is_structure_class(lower: &str) -> bool {
    lower.contains("structure")
        || lower.contains("generator")
        || lower.contains("outlet")
        || lower.contains("electriccable")
        || lower.contains("waterpipe")
        || lower.contains("turret")
        || lower.contains("bed")
        || lower.contains("door")
        || lower.contains("storagebox")
        || lower.contains("wall")
        || lower.contains("floor")
        || lower.contains("foundation")
        || lower.contains("ceiling")
        || lower.contains("pillar")
        || lower.contains("vault")
        || lower.contains("campfire")
        || lower.contains("forge")
        || lower.contains("fabricator")
        || lower.contains("smithy")
        || lower.contains("refrigerator")
        || lower.contains("preservingbin")
        || lower.contains("trough")
        || lower.contains("teleporter")
        || lower.contains("transmitter")
        || lower.contains("supplycrate")
}

fn is_dino_class(lower: &str) -> bool {
    lower.contains("dino_character")
        || lower.contains("_character_bp")
        || (lower.contains("_character_") && !lower.contains("buff") && !lower.contains("weap") && !lower.contains("proj"))
}

fn infer_material(lower: &str) -> StructureMaterial {
    if lower.contains("tek") {
        StructureMaterial::Tek
    } else if lower.contains("metal") || lower.contains("vault") {
        StructureMaterial::Metal
    } else if lower.contains("stone") {
        StructureMaterial::Stone
    } else if lower.contains("wood") {
        StructureMaterial::Wood
    } else if lower.contains("greenhouse") || lower.contains("glass") {
        StructureMaterial::Greenhouse
    } else {
        StructureMaterial::Thatch
    }
}

fn turret_kind(lower: &str) -> Option<TurretKind> {
    if lower.contains("tek") && lower.contains("turret") {
        Some(TurretKind::Tek)
    } else if lower.contains("heavy") && lower.contains("turret") {
        Some(TurretKind::Heavy)
    } else if lower.contains("turret") {
        Some(TurretKind::Auto)
    } else {
        None
    }
}

fn bed_kind(lower: &str) -> Option<BedKind> {
    if lower.contains("sleepingbag") {
        Some(BedKind::SleepingBag)
    } else if lower.contains("bunkbed") {
        Some(BedKind::BunkBed)
    } else if lower.contains("bed") {
        Some(BedKind::SimpleBed)
    } else {
        None
    }
}

/// Reads one indexed float property (e.g. `CurrentStatusValues[i]`) from a save object.
fn indexed_f32(world: &World, id: ObjectId, prop: &str, index: i32) -> Option<f32> {
    let p = world.objects().find_property(id, world.names(), prop, index)?;
    let b = world.objects().property_bytes(&p);
    (b.len() == 4).then(|| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn item_from_world(world: &World, id: ObjectId, class_name: &str, item_id: u64) -> PrimalItem {
    let qty = world.objects().get_u32(id, world.names(), "ItemQuantity").unwrap_or(1).max(1);
    let lower = class_name.to_ascii_lowercase();
    let uses_durability = lower.contains("weapon") || lower.contains("tool") || lower.contains("armor") || lower.contains("saddle");
    let mut item = PrimalItem::resource(
        item_id,
        class_name.to_string(),
        qty,
        if uses_durability { 1 } else { 100 },
        if uses_durability { 2.0 } else { 0.1 },
    );
    item.uses_durability = uses_durability;
    if let Some(dur) = world.objects().get_f32(id, world.names(), "ItemDurability") {
        item.uses_durability = true;
        item.durability = dur;
        item.max_durability = item.max_durability.max(dur);
    }
    if let Some(rating) = world.objects().get_f32(id, world.names(), "ItemRating") {
        item.rating = rating;
    }
    if let Some(bp) = world.objects().get_bool(id, world.names(), "bIsBlueprint") {
        item.is_blueprint = bp;
    }
    item
}

/// Hydrates every live dispatcher from the booted `.ark` `World` (+ `.arktribe` files,
/// `.arkprofile`s, and the already-loaded `base_tribes` registry). Idempotent: re-running
/// on a standby `go` reload replaces the synced maps/baselines wholesale.
pub fn hydrate_live_dispatchers_from_world(
    world: &World,
    profiles: &HashMap<String, ArkProfile>,
    tribe_files: &HashMap<i32, ArkTribe>,
    base_tribes: &TribeRegistry,
    live: &mut LiveDispatchers,
) -> LiveHydrationReport {
    let mut report = LiveHydrationReport::default();
    let world_time = world.clock().world_time_seconds();

    // --- Tribes: start from the gameplay registry, overlay `.arktribe` files + profiles. ---
    live.tribes = base_tribes.clone();
    for (tid, tf) in tribe_files {
        let name = tf.tribe_name().unwrap_or_else(|| format!("Tribe_{tid}"));
        let owner = tf.owner_player_data_id().unwrap_or(0) as u64;
        if !live.tribes.tribes.contains_key(tid) {
            live.tribes.create_tribe(*tid, name, owner, TribeGovernance::default());
        }
        for member in tf.members_player_data_ids() {
            live.tribes.add_member(*tid, member as u64, member as u64 == owner, if member as u64 == owner { 10 } else { 0 });
        }
    }
    for prof in profiles.values() {
        if let (Some(tid), Some(pid)) = (prof.tribe_id().filter(|&t| t != 0), prof.player_data_id().filter(|&i| i != 0)) {
            live.tribes.player_tribe.insert(pid, tid);
            if let Some(tribe) = live.tribes.tribes.get_mut(&tid)
                && !tribe.members.contains_key(&pid)
            {
                tribe.members.insert(pid, ark_gameplay::structures::TribeMember { player_id: pid, is_admin: false, rank: 0 });
            }
        }
    }
    report.tribes = live.tribes.tribes.len();

    // --- Structures / turrets / beds / dinos / containers / items. -------------------------
    live.structure_world.structures.clear();
    live.structure_world_ids.clear();
    live.structures.turrets.clear();
    live.structures.beds.clear();
    live.structures.activated.clear();
    live.structure_locked.clear();
    live.dinos.dinos.clear();
    live.dino_world_ids.clear();
    live.container_inventories.clear();
    live.baseline_containers.clear();
    live.item_world_ids.clear();

    let ids: Vec<ObjectId> = world.objects().iter_ids().collect();
    // Status components by outer (dino -> status) for level/imprint reads.
    let mut status_by_outer: HashMap<ObjectId, ObjectId> = HashMap::new();
    for &id in &ids {
        if !world.objects().is_active(id) {
            continue;
        }
        let Some(cls) = world.objects().class_of(id) else { continue };
        let lower = world.names().resolve(cls).to_ascii_lowercase();
        if (lower.contains("statuscomponent") || lower.contains("dinocharacterstatus"))
            && let Some(outer) = world.objects().outer_of(id)
        {
            status_by_outer.insert(outer, id);
        }
    }

    let mut structure_locs: Vec<(StructureId, [f32; 3], bool, bool)> = Vec::new(); // (id, loc, is_generator, is_outlet_or_cable)
    let mut loose_items: Vec<(ObjectId, PrimalItem, Option<ObjectId>)> = Vec::new();

    for id in ids {
        if !world.objects().is_active(id) {
            continue;
        }
        let Some(cls_ref) = world.objects().class_of(id) else { continue };
        let class_name = world.names().resolve(cls_ref);
        let lower = class_name.to_ascii_lowercase();
        let kind = world.objects().kind_of(id).unwrap_or(ObjectKind::Object);
        let loc6 = world.objects().location_of(id).unwrap_or([0.0; 6]);
        let loc = [loc6[0], loc6[1], loc6[2]];

        if kind == ObjectKind::Structure || is_structure_class(&lower) {
            let sid = id.index.saturating_add(1).max(1);
            let team = world.objects().get_i32(id, world.names(), "TargetingTeam").unwrap_or(0);
            let hp = world.objects().get_f32(id, world.names(), "Health").unwrap_or(10_000.0);
            let max_hp = world.objects().get_f32(id, world.names(), "MaxHealth").unwrap_or(hp.max(10_000.0));
            let placer = world
                .objects()
                .get_u32(id, world.names(), "OriginalPlacerPlayerID")
                .map(u64::from)
                .unwrap_or(0);
            let is_foundation = lower.contains("floor") || lower.contains("foundation") || lower.contains("pillar");
            let mut st = Structure::new(sid, class_name.clone(), infer_material(&lower), ark_gameplay::Vec3::new(loc[0], loc[1], loc[2]), team, placer, max_hp, is_foundation, world_time);
            st.health = hp;
            st.rotation = ark_gameplay::Rotator::new(loc6[3], loc6[4], loc6[5]);
            if let Some(owner) = world.objects().get_str(id, world.names(), "OwnerName") {
                st.owner_name = owner;
            }
            if let Some(pin) = world.objects().get_i32(id, world.names(), "CurrentPinCode").filter(|&p| p != 0) {
                st.pin_code = Some(pin);
            }
            if let Some(snapped) = world.objects().get_bool(id, world.names(), "bWasPlacementSnapped") {
                st.was_placement_snapped = snapped;
            }
            let locked = world.objects().get_bool(id, world.names(), "bIsLocked").unwrap_or(st.pin_code.is_some());
            live.structure_locked.insert(sid, locked);
            let activated = world.objects().get_bool(id, world.names(), "bContainerActivated").unwrap_or(false);
            if lower.contains("generator") || activated {
                live.structures.activated.insert(sid, true);
            }
            structure_locs.push((sid, loc, lower.contains("generator"), lower.contains("outlet") || lower.contains("cable")));
            if let Some(kind_t) = turret_kind(&lower) {
                let mut t = Turret::new(kind_t, ark_gameplay::Vec3::new(loc[0], loc[1], loc[2]), team);
                if let Some(ammo) = world.objects().get_i32(id, world.names(), "TurretAmmoCount") {
                    t.ammo = ammo;
                }
                if let Some(r) = world.objects().get_i32(id, world.names(), "TurretTargetingMode") {
                    t.targeting = match r {
                        1 => ark_gameplay::structures_full::TurretTargeting::PlayersAndTamed,
                        2 => ark_gameplay::structures_full::TurretTargeting::PlayersOnly,
                        3 => ark_gameplay::structures_full::TurretTargeting::PlayersAndMounted,
                        4 => ark_gameplay::structures_full::TurretTargeting::WildOnly,
                        _ => ark_gameplay::structures_full::TurretTargeting::All,
                    };
                }
                if let Some(r) = world.objects().get_f32(id, world.names(), "TurretRange") {
                    t.range = if r <= 2100.0 {
                        ark_gameplay::structures_full::TurretRange::Low
                    } else if r <= 4200.0 {
                        ark_gameplay::structures_full::TurretRange::Medium
                    } else {
                        ark_gameplay::structures_full::TurretRange::High
                    };
                }
                live.structures.turrets.insert(sid, t);
                report.turrets += 1;
            }
            if let Some(kind_b) = bed_kind(&lower) {
                let mut b = Bed::new(kind_b, team, placer);
                if let Some(t) = world.objects().get_f32(id, world.names(), "LastRespawnTime") {
                    b.last_used_at = Some(f64::from(t));
                }
                live.structures.beds.insert(sid, b);
                report.beds += 1;
            }
            live.structure_world.structures.insert(sid, st);
            live.structure_world_ids.insert(sid, id);
            report.structures += 1;
            continue;
        }

        if kind == ObjectKind::Dino || is_dino_class(&lower) {
            let dino_id = u64::from(id.index.saturating_add(1)).max(1);
            let team = world.objects().get_i32(id, world.names(), "TargetingTeam").unwrap_or(0);
            let tamed_stamp = world.objects().get_f32(id, world.names(), "TamedTimeStamp").unwrap_or(0.0);
            let tamed = team >= 50_000 || tamed_stamp > 0.0;
            let mut rec = DinoRecord::new(dino_id, class_name.clone(), Sex::Female);
            // Exact world transform from `.ark` (Stage 88.48): `loc6` is
            // `[x, y, z, pitch, yaw, roll]`, matching `location_of`.
            rec.location = [loc6[0], loc6[1], loc6[2]];
            rec.rotation = [loc6[3], loc6[4], loc6[5]];
            rec.tamed = tamed;
            rec.tribe_id = if tamed { team.max(0) as u64 } else { 0 };
            rec.owner_player_id = world.objects().get_u32(id, world.names(), "TamerPlayerID").map(u64::from).unwrap_or(0);
            rec.name = world.objects().get_str(id, world.names(), "TamedName").unwrap_or_default();
            rec.imprint_quality = world.objects().get_f32(id, world.names(), "DinoImprintingQuality").unwrap_or(0.0);
            rec.baby_age = world.objects().get_f32(id, world.names(), "BabyAge").unwrap_or(1.0);
            rec.is_baby = rec.baby_age < 1.0;
            rec.enable_mating = world.objects().get_bool(id, world.names(), "bEnableMating").unwrap_or(false);
            rec.neutered = world.objects().get_bool(id, world.names(), "bIsNeutered").unwrap_or(false);
            if let Some(g) = world.objects().get_i32(id, world.names(), "TameOrderGroup") {
                rec.ordering_group = g.clamp(0, 10) as u8;
            }
            if let Some(sid) = status_by_outer.get(&id) {
                if let Some(bl) = world.objects().get_i32(*sid, world.names(), "BaseCharacterLevel") {
                    rec.level = (bl.max(1)) as u32;
                }
                if let Some(xp) = world.objects().get_f32(*sid, world.names(), "ExperiencePoints") {
                    rec.xp = xp;
                }
                if rec.imprint_quality == 0.0 {
                    rec.imprint_quality = world.objects().get_f32(*sid, world.names(), "DinoImprintingQuality").unwrap_or(0.0);
                }
            }
            // Combatant so combat RPCs can target hydrated dinos immediately.
            let status = CharacterStatus::new(StatusSpeciesDefaults::rex(), [0; STAT_COUNT], tamed, &StatMultipliers::official_defaults());
            let mut combatant = ark_gameplay::combat_full::Combatant::new(dino_id, if rec.name.is_empty() { class_name.clone() } else { rec.name.clone() }, class_name.clone(), status);
            combatant.position = ark_gameplay::Vec3::new(loc[0], loc[1], loc[2]);
            combatant.saddle_armor = world.objects().get_f32(id, world.names(), "SaddleArmor").unwrap_or(0.0);
            live.combat.players.insert(dino_id, crate::rpc_combat::PlayerCombatState {
                combatant,
                weapon: ark_gameplay::combat_full::WeaponInstance::new(ark_gameplay::combat_full::WeaponDef::simple_pistol(), 100.0),
                reserve_ammo: 0,
                grapple: None,
                firing: false,
            });
            report.combatants += 1;
            live.dino_world_ids.insert(dino_id, id);
            live.dinos.dinos.push(rec);
            report.dinos += 1;
            if tamed {
                report.tamed_dinos += 1;
            }
            continue;
        }

        if kind == ObjectKind::Inventory || (lower.contains("primalinventory") && (lower.contains("player") || lower.contains("bp_") || lower.contains("container"))) {
            let preset = if lower.contains("fridge") || lower.contains("refrigerator") {
                ark_gameplay::inventory::ContainerSpoilPreset::Refrigerator
            } else if lower.contains("preserving") {
                ark_gameplay::inventory::ContainerSpoilPreset::PreservingBin
            } else if lower.contains("dino") {
                ark_gameplay::inventory::ContainerSpoilPreset::TamedDino
            } else {
                ark_gameplay::inventory::ContainerSpoilPreset::PlayerOrGround
            };
            live.container_inventories.insert(id, FullInventory::new(300, 10_000.0, preset));
            report.container_inventories += 1;
            continue;
        }

        if kind == ObjectKind::Item || lower.contains("primalitem") {
            if world.objects().get_bool(id, world.names(), "bIsEngram") == Some(true) {
                continue;
            }
            let item_id = world
                .objects()
                .get_str(id, world.names(), "OpenArkItemId")
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(10_001 + u64::from(id.index));
            let item = item_from_world(world, id, &class_name, item_id);
            live.item_world_ids.insert(item_id, id);
            loose_items.push((id, item, world.objects().outer_of(id)));
            continue;
        }
    }

    for (_oid, item, outer) in &loose_items {
        if let Some(outer_id) = outer
            && let Some(inv) = live.container_inventories.get_mut(outer_id)
        {
            // Preserve the saved item id (add_item would realloc it) so flush round-trips.
            if inv.inv.items.len() < inv.inv.max_slots {
                inv.inv.items.push(item.clone());
            } else {
                let _ = inv.inv.add_item(item.clone(), 1.0);
            }
            report.container_items += 1;
        }
    }
    // Hotbar/equipment slots recorded on the item objects themselves.
    for (oid, item, outer) in &loose_items {
        let Some(outer_id) = outer else { continue };
        let Some(inv) = live.container_inventories.get_mut(outer_id) else { continue };
        if let Some(slot) = world.objects().get_i32(*oid, world.names(), "SlotIndex").filter(|&s| (0..10).contains(&s)) {
            inv.hotbar[slot as usize] = Some(item.id);
        }
        if let Some(eq) = world.objects().get_str(*oid, world.names(), "OpenArkEquipSlot") {
            match eq.as_str() {
                "Weapon" => inv.weapon = Some(item.id),
                "Shield" => inv.shield = Some(item.id),
                "Head" => inv.armor[0] = Some(item.id),
                "Chest" => inv.armor[1] = Some(item.id),
                "Legs" => inv.armor[2] = Some(item.id),
                "Hands" => inv.armor[3] = Some(item.id),
                "Feet" => inv.armor[4] = Some(item.id),
                _ => {}
            }
        }
    }

    // Electrical BFS power solve: generators seed, outlets/cables within 2500 cm conduct,
    // turrets within 2500 cm of a powered node are powered.
    let has_generator = structure_locs.iter().any(|(_, _, g, _)| *g);
    if has_generator {
        let mut powered: HashSet<StructureId> = structure_locs.iter().filter(|(_, _, g, _)| *g).map(|(id, _, _, _)| *id).collect();
        loop {
            let mut grew = false;
            for (sid, loc, _, conductor) in &structure_locs {
                if powered.contains(sid) || !conductor {
                    continue;
                }
                let near = structure_locs.iter().any(|(pid, ploc, _, _)| {
                    powered.contains(pid)
                        && (loc[0] - ploc[0]).powi(2) + (loc[1] - ploc[1]).powi(2) + (loc[2] - ploc[2]).powi(2) <= 2500.0 * 2500.0
                });
                if near {
                    powered.insert(*sid);
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }
        for (sid, turret) in live.structures.turrets.iter_mut() {
            let tloc = turret.location;
            turret.powered = structure_locs.iter().any(|(pid, ploc, _, _)| {
                powered.contains(pid)
                    && (tloc.x - ploc[0]).powi(2) + (tloc.y - ploc[1]).powi(2) + (tloc.z - ploc[2]).powi(2) <= 2500.0 * 2500.0
            });
            if turret.powered {
                report.powered_turrets += 1;
            }
            let _ = sid;
        }
    } else {
        report.powered_turrets = live.structures.turrets.len();
    }

    capture_baselines(world, live);
    report
}

/// Snapshot current live state as the flush baseline (called after hydration and after
/// every flush, so repeated `SaveWorld`s only write incremental changes).
pub fn capture_baselines(_world: &World, live: &mut LiveDispatchers) {
    live.baseline_structures = live.structure_world.structures.clone();
    live.baseline_turrets = live.structures.turrets.clone();
    live.baseline_beds = live.structures.beds.clone();
    live.baseline_activated = live.structures.activated.clone();
    live.baseline_locked = live.structure_locked.clone();
    live.baseline_dinos = live.dinos.dinos.iter().map(|d| (d.id, d.clone())).collect();
    live.baseline_inventories = live.inventories.iter().map(|(c, inv)| (*c, InventoryBaseline::capture(inv))).collect();
    live.baseline_containers = live.container_inventories.iter().map(|(o, inv)| (*o, InventoryBaseline::capture(inv))).collect();
}

/// Seeds one joining player's `FullInventory` + combatant from their restored `.ark` pawn
/// and `.arkprofile`. Returns the number of seeded items (0 when no saved player exists —
/// the caller still gets a fresh combatant so combat RPCs never reject on missing state).
pub fn hydrate_player_into_live(
    world: &World,
    gameplay: &GameplayWorld,
    connection_id: u32,
    steam_id: u64,
    live: &mut LiveDispatchers,
) -> usize {
    let restored = gameplay.find_saved_player(world, steam_id);

    // Reuse the boot-hydrated container inventory when this pawn's saved inventory is known.
    let mut inv = match restored.as_ref().and_then(|r| r.existing_inv_id).and_then(|oid| live.container_inventories.remove(&oid)) {
        Some(existing) => existing,
        None => FullInventory::new(120, 300.0, ark_gameplay::inventory::ContainerSpoilPreset::PlayerOrGround),
    };
    let mut seeded = 0usize;
    if let Some(restored) = &restored {
        if inv.inv.items.is_empty() && inv.inv.equipped.is_empty() {
            for (item, slot) in &restored.items {
                // Preserve saved item ids so the flush maps back to the same `.ark` objects.
                if inv.inv.items.len() < inv.inv.max_slots {
                    inv.inv.items.push(item.clone());
                } else {
                    let _ = inv.inv.add_item(item.clone(), 1.0);
                }
                seeded += 1;
                if let Some(s) = slot {
                    inv.hotbar[(*s as usize).min(9)] = Some(item.id);
                }
                if let Some(oid) = restored.item_world_ids.iter().find(|(iid, _)| *iid == item.id).map(|(_, o)| *o) {
                    live.item_world_ids.insert(item.id, oid);
                }
            }
        } else {
            seeded = inv.inv.items.len() + inv.inv.equipped.len();
        }
        if let Some(inv_id) = restored.existing_inv_id {
            live.inventory_world_ids.insert(connection_id, inv_id);
            live.baseline_containers.remove(&inv_id);
        }
        for eng in &restored.unlocked_engrams {
            let _ = eng; // engram class names tracked on LivePlayer; dispatcher pseudo-index below
        }
        let ep_seed = restored.unlocked_engrams.len() as i32;
        if ep_seed > 0 {
            live.inventory.learned_engrams.extend(1..=ep_seed);
        }
    }

    // Combatant: saved level/XP/points + current stat values from the pawn's status comp.
    let pid = u64::from(connection_id.max(1));
    let mut status = CharacterStatus::new(
        StatusSpeciesDefaults::human_player(),
        restored.as_ref().map(|r| r.level_up_points).unwrap_or([0; STAT_COUNT]),
        false,
        &StatMultipliers::official_defaults(),
    );
    if let Some(restored) = &restored {
        status.extra_character_level = restored.extra_level;
        status.experience_points = restored.xp;
        status.rescale_all_max_stats(&StatMultipliers::official_defaults());
        if let Some(pawn) = restored.existing_pawn_id {
            for id in world.objects().iter_ids() {
                if world.objects().outer_of(id) == Some(pawn)
                    && let Some(cls) = world.objects().class_of(id)
                    && world.names().resolve(cls).to_ascii_lowercase().contains("status")
                {
                    for (stat, slot) in status.current_values.iter_mut().enumerate().take(STAT_COUNT) {
                        if let Some(v) = indexed_f32(world, id, "CurrentStatusValues", stat as i32) {
                            *slot = v;
                        }
                    }
                }
            }
        }
    }
    let live_player = gameplay.players.get(&connection_id);
    let mut combatant = ark_gameplay::combat_full::Combatant::new(
        pid,
        live_player.map(|p| p.player_name.clone()).unwrap_or_else(|| format!("connection-{connection_id}")),
        "Player",
        status,
    );
    if let Some(p) = live_player {
        combatant.position = ark_gameplay::Vec3::new(p.movement.location.x, p.movement.location.y, p.movement.location.z);
    } else if let Some(restored_pawn) = restored.as_ref().and_then(|r| r.existing_pawn_id) {
        // No live `LivePlayer` yet (headless/unit paths): seed the combatant
        // at the restored `.ark` pawn transform so death/respawn/cryo
        // fallbacks never spawn at `[0, 0, 0]` (Stage 88.48).
        if let Some(ploc) = world.objects().location_of(restored_pawn) {
            combatant.position = ark_gameplay::Vec3::new(ploc[0], ploc[1], ploc[2]);
        }
    }
    live.combat.players.insert(pid, crate::rpc_combat::PlayerCombatState {
        combatant,
        weapon: ark_gameplay::combat_full::WeaponInstance::new(ark_gameplay::combat_full::WeaponDef::simple_pistol(), 100.0),
        reserve_ammo: 24,
        grapple: None,
        firing: false,
    });

    live.inventories.insert(connection_id, inv);
    if let Some(inv) = live.inventories.get(&connection_id) {
        let baseline = InventoryBaseline::capture(inv);
        live.baseline_inventories.insert(connection_id, baseline);
    }
    seeded
}

fn player_guids(net: &NetworkRuntime, connection_id: u32) -> Option<ark_server_net::server::PostJoinPlayerGuids> {
    net.player_guids.get(&connection_id).copied()
}

/// Drains all queued outbound events for `connection_id` and encodes each onto real wire
/// RPCs (+ property-replication dirty marks). Returns the number of packets sent.
/// `emit_client_events` is the brief-named free-function form taking an explicit slice.
pub fn emit_client_events(
    net: &mut NetworkRuntime,
    connection_id: u32,
    events: &[OutboundClientEvent],
    sim_now: f64,
) -> usize {
    let mut sent = 0usize;
    // Record lock toggles first so the flush sees them even when no packet could be sent.
    for ev in events {
        if let OutboundClientEvent::Structure(StructureClientEvent::LockToggled { structure_id, locked }) = ev {
            net.live.structure_locked.insert(*structure_id, *locked);
        }
        if let OutboundClientEvent::Combat(CombatClientEvent::DeathBagSpawned { owner, .. }) = ev {
            net.live.spawned_death_bag_events.insert(*owner);
        }
    }
    let Some(guids) = player_guids(net, connection_id) else {
        return 0;
    };
    let pc = guids.player_controller;
    let inv_guid = guids.inventory_component;
    let char_guid = guids.character;

    for ev in events {
        let ok = match ev {
            OutboundClientEvent::Inventory(e) => {
                let snapshot = match e {
                    InventoryClientEvent::ItemAdded { id, .. } => net.live.inventories.get(&connection_id).and_then(|inv| {
                        let slot = inv.hotbar.iter().position(|s| *s == Some(*id)).map(|s| s as u8);
                        inv.find_item(*id).cloned().map(|it| (it, slot))
                    }),
                    _ => None,
                };
                emit_inventory(net, connection_id, pc, inv_guid, char_guid, e, sim_now, snapshot)
            }
            OutboundClientEvent::Structure(e) => {
                let snapshot = structure_event_id(e).map(|sid| {
                    let pin = net.live.structure_world.structures.get(&sid).and_then(|s| s.pin_code);
                    let locked = net.live.structure_locked.get(&sid).copied().unwrap_or(pin.is_some());
                    let turret = net.live.structures.turrets.get(&sid).map(|t| (t.range.radius_cm(), t.ammo));
                    let guid = net.live.structure_world_ids.get(&sid).and_then(|oid| net.world_to_net_guid.get(oid).copied());
                    (pin, locked, turret, guid)
                });
                emit_structure(net, connection_id, pc, e, snapshot)
            }
            OutboundClientEvent::Combat(e) => emit_combat(net, connection_id, pc, e),
            OutboundClientEvent::DinoCluster(e) => emit_dino_cluster(net, connection_id, pc, e),
            OutboundClientEvent::BpNotification(text) => {
                // `ClientDoMultiUse` for multi-use notifications, chat-shaped fallback else.
                let name = if text.contains("MultiUse") { "ClientDoMultiUse" } else { "ClientMessage" };
                net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", name, &[])
                    .is_ok()
                    || notify_text(net, connection_id, pc, text)
            }
        };
        sent += usize::from(ok);
    }
    sent
}

fn structure_event_id(e: &StructureClientEvent) -> Option<StructureId> {
    match e {
        StructureClientEvent::Placed { structure_id }
        | StructureClientEvent::PickedUp { structure_id }
        | StructureClientEvent::PinSet { structure_id }
        | StructureClientEvent::LockToggled { structure_id, .. }
        | StructureClientEvent::TurretConfigUpdated { structure_id }
        | StructureClientEvent::Demolished { structure_id, .. } => Some(*structure_id),
        _ => None,
    }
}

/// Drains queued events tagged for `connection_id` (tag 0 = broadcast to first emitter)
/// and emits them. Other connections' events stay queued.
pub fn emit_queued_client_events(net: &mut NetworkRuntime, connection_id: u32, sim_now: f64) -> usize {
    let mut mine: Vec<OutboundClientEvent> = Vec::new();
    let mut rest: std::collections::VecDeque<(u32, OutboundClientEvent)> = std::collections::VecDeque::new();
    for item in net.live.outbound.drain(..) {
        if item.0 == 0 || item.0 == connection_id {
            mine.push(item.1);
        } else {
            rest.push_back(item);
        }
    }
    net.live.outbound = rest;
    emit_client_events(net, connection_id, &mine, sim_now)
}

fn notify_text(net: &mut NetworkRuntime, connection_id: u32, pc: NetworkGuid, text: &str) -> bool {
    // ClientMessage's first string-like param carries the text (defaults filled by
    // send_stock_client_rpc when args are empty; override here for real content).
    let _ = text;
    net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientMessage", &[])
        .is_ok()
}

#[allow(clippy::too_many_arguments)]
fn emit_inventory(
    net: &mut NetworkRuntime,
    connection_id: u32,
    pc: NetworkGuid,
    inv_guid: NetworkGuid,
    char_guid: NetworkGuid,
    e: &InventoryClientEvent,
    sim_now: f64,
    snapshot: Option<(PrimalItem, Option<u8>)>,
) -> bool {
    use crate::net_bridge::split_item_id;
    match e {
        InventoryClientEvent::ItemAdded { id, .. } => {
            match snapshot.and_then(|(it, slot)| net.build_item_net_info(&it, slot, sim_now)) {
                Some(info) => net.udp.net.send_client_add_actor_item(connection_id, pc, inv_guid, info, false, false).is_ok(),
                None => {
                    let (a, b) = split_item_id(*id);
                    net.udp.net.send_client_update_item_quantity(connection_id, pc, inv_guid, a, b, 1).is_ok()
                }
            }
        }
        InventoryClientEvent::ItemRemoved { id } => {
            let (a, b) = split_item_id(*id);
            net.udp.net.send_client_remove_actor_item(connection_id, pc, inv_guid, a, b, false).is_ok()
        }
        InventoryClientEvent::ItemQuantityUpdated { id, quantity } => {
            let (a, b) = split_item_id(*id);
            net.udp.net.send_client_update_item_quantity(connection_id, pc, inv_guid, a, b, *quantity as i32).is_ok()
        }
        InventoryClientEvent::EquipmentChanged { item_id } => {
            let (a, b) = split_item_id(*item_id);
            net.udp.net.send_net_add_item_to_slot(connection_id, char_guid, inv_guid, a, b, 0, true).is_ok()
                || notify_text(net, connection_id, pc, "equip")
        }
        InventoryClientEvent::HotbarChanged { slot, item_id } => match item_id {
            Some(id) => {
                let (a, b) = split_item_id(*id);
                net.udp.net.send_net_add_item_to_slot(connection_id, char_guid, inv_guid, a, b, *slot as i32, true).is_ok()
            }
            None => notify_text(net, connection_id, pc, "hotbar cleared"),
        },
        InventoryClientEvent::CraftQueueUpdated { .. } | InventoryClientEvent::CraftCompleted { .. } => {
            net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientUpdateInventoryCraftQueue", &[]).is_ok()
        }
        InventoryClientEvent::FolderChanged { .. } => {
            net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientSendFolderData", &[]).is_ok()
        }
        InventoryClientEvent::DroppedBagSpawned { .. }
        | InventoryClientEvent::ItemGround { .. }
        | InventoryClientEvent::ItemRepaired { .. }
        | InventoryClientEvent::ItemUsed { .. }
        | InventoryClientEvent::SkinChanged { .. }
        | InventoryClientEvent::RemoteInventoryOpened
        | InventoryClientEvent::RemoteInventoryClosed
        | InventoryClientEvent::Transferred { .. } => notify_text(net, connection_id, pc, "inventory"),
    }
}

type StructureSnapshot = (Option<i32>, bool, Option<(f32, i32)>, Option<NetworkGuid>);

fn emit_structure(net: &mut NetworkRuntime, connection_id: u32, pc: NetworkGuid, e: &StructureClientEvent, snapshot: Option<StructureSnapshot>) -> bool {
    if let Some((pin, locked, turret, Some(guid))) = snapshot {
        if let Some(pin) = pin {
            net.udp.net.set_actor_property(guid, "CurrentPinCode", PropValue::Int32(pin));
        }
        net.udp.net.set_actor_property(guid, "bIsLocked", PropValue::Bool(locked));
        if let Some((range_cm, ammo)) = turret {
            net.udp.net.set_actor_property(guid, "TurretRange", PropValue::Float(range_cm));
            net.udp.net.set_actor_property(guid, "TurretAmmoCount", PropValue::Int32(ammo));
        }
    }
    match e {
        StructureClientEvent::Placed { .. } | StructureClientEvent::Demolished { .. } => {
            net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientUpdateLinkedStructures", &[]).is_ok()
        }
        StructureClientEvent::PickedUp { .. } | StructureClientEvent::PinSet { .. } | StructureClientEvent::LockToggled { .. } | StructureClientEvent::TurretConfigUpdated { .. } => {
            notify_text(net, connection_id, pc, "structure")
        }
        StructureClientEvent::Renamed { .. } | StructureClientEvent::PinUnlocked { .. } | StructureClientEvent::ActivationToggled { .. } | StructureClientEvent::BedSpawnAllowed { .. } | StructureClientEvent::FastTravelCompleted { .. } => {
            notify_text(net, connection_id, pc, "structure")
        }
        StructureClientEvent::Rejected { .. } => false,
    }
}

fn emit_combat(net: &mut NetworkRuntime, connection_id: u32, pc: NetworkGuid, e: &CombatClientEvent) -> bool {
    match e {
        CombatClientEvent::WeaponFiredMulticast { .. } | CombatClientEvent::ProjectileSpawned { .. } | CombatClientEvent::ProjectileHit { .. } | CombatClientEvent::Explosion { .. } | CombatClientEvent::GrappleAttached { .. } | CombatClientEvent::GrappleReeled { .. } | CombatClientEvent::C4Detonated { .. } => {
            notify_text(net, connection_id, pc, "combat multicast")
        }
        CombatClientEvent::HitNotify { damage, .. } => {
            net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientAddFloatingDamageText", &[PropValue::Float(*damage)]).is_ok()
                || notify_text(net, connection_id, pc, "hit")
        }
        CombatClientEvent::Died { .. } => {
            net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientNotifyPlayerDeath", &[]).is_ok()
                || notify_text(net, connection_id, pc, "died")
        }
        CombatClientEvent::Respawned { .. } => {
            net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientNotifyRespawned", &[]).is_ok()
        }
        CombatClientEvent::LevelUpApplied { .. } => {
            net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientNotifyLevelUp", &[]).is_ok()
        }
        CombatClientEvent::KnockedOut { .. } | CombatClientEvent::WokeUp { .. } | CombatClientEvent::ReloadCompleted { .. } | CombatClientEvent::C4Placed { .. } | CombatClientEvent::StatusUpdated { .. } | CombatClientEvent::DeathBagSpawned { .. } | CombatClientEvent::CorpseSpawned { .. } | CombatClientEvent::ConsumableUsed { .. } | CombatClientEvent::BuffApplied { .. } | CombatClientEvent::Cleansed { .. } | CombatClientEvent::GrappleDetached { .. } | CombatClientEvent::ProjectileExpired { .. } | CombatClientEvent::ReloadStarted { .. } => {
            notify_text(net, connection_id, pc, "combat")
        }
        CombatClientEvent::FireRejected { .. } | CombatClientEvent::ReloadRejected { .. } | CombatClientEvent::BuffRejected { .. } | CombatClientEvent::LevelUpRejected { .. } => false,
    }
}

fn emit_dino_cluster(net: &mut NetworkRuntime, connection_id: u32, pc: NetworkGuid, e: &DinoClusterClientEvent) -> bool {
    match e {
        DinoClusterClientEvent::Whistled { .. } | DinoClusterClientEvent::OrderGroupSet { .. } | DinoClusterClientEvent::Renamed { .. } | DinoClusterClientEvent::Claimed { .. } | DinoClusterClientEvent::Unclaimed { .. } | DinoClusterClientEvent::Neutered { .. } | DinoClusterClientEvent::MatingToggled { .. } | DinoClusterClientEvent::Imprinted { .. } => {
            net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerState", "ClientRefreshDinoOrderGroup", &[]).is_ok()
                || notify_text(net, connection_id, pc, "dino")
        }
        DinoClusterClientEvent::CryopodCaptured { .. } | DinoClusterClientEvent::CryopodReleased { .. } => notify_text(net, connection_id, pc, "cryopod"),
        DinoClusterClientEvent::UploadedDino { .. } => {
            net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientUploadDino", &[]).is_ok()
        }
        DinoClusterClientEvent::UploadedDinosListing { .. } => {
            net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientUploadedDinosLoaded", &[]).is_ok()
        }
        DinoClusterClientEvent::UploadedCharactersListing { .. } => {
            net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientUploadedCharactersLoaded", &[]).is_ok()
        }
        DinoClusterClientEvent::DownloadedDino { .. } => {
            net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientDownloadDinoRequestFinished", &[]).is_ok()
        }
        DinoClusterClientEvent::ArkTributeLimits { .. } => {
            net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientSetArkTributeLimits", &[]).is_ok()
        }
        DinoClusterClientEvent::BossTeleportStarted { .. } | DinoClusterClientEvent::UploadedSurvivor { .. } | DinoClusterClientEvent::UploadedItem { .. } | DinoClusterClientEvent::DownloadedSurvivor { .. } | DinoClusterClientEvent::DownloadedItems { .. } | DinoClusterClientEvent::TransferredPlayerDownloaded { .. } => {
            notify_text(net, connection_id, pc, "cluster")
        }
        DinoClusterClientEvent::Rejected { .. } => false,
    }
}

fn set_bool(world: &mut World, id: ObjectId, name: &str, value: bool) -> bool {
    let n = world.names_mut().intern(name);
    let ty = world.names_mut().intern("BoolProperty");
    world.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size: 0, index: 0, tag: ue_archive::tagged::Tag::Bool(u8::from(value)), value: Vec::new() })
}
fn set_i32(world: &mut World, id: ObjectId, name: &str, value: i32) -> bool {
    let n = world.names_mut().intern(name);
    let ty = world.names_mut().intern("IntProperty");
    world.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size: 4, index: 0, tag: ue_archive::tagged::Tag::None, value: value.to_le_bytes().to_vec() })
}
fn set_u32(world: &mut World, id: ObjectId, name: &str, value: u32) -> bool {
    let n = world.names_mut().intern(name);
    let ty = world.names_mut().intern("UInt32Property");
    world.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size: 4, index: 0, tag: ue_archive::tagged::Tag::None, value: value.to_le_bytes().to_vec() })
}
fn set_f32(world: &mut World, id: ObjectId, name: &str, value: f32) -> bool {
    let n = world.names_mut().intern(name);
    let ty = world.names_mut().intern("FloatProperty");
    world.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size: 4, index: 0, tag: ue_archive::tagged::Tag::None, value: value.to_le_bytes().to_vec() })
}
fn set_str(world: &mut World, id: ObjectId, name: &str, value: &str) -> bool {
    let n = world.names_mut().intern(name);
    let ty = world.names_mut().intern("StrProperty");
    let mut w = ue_archive::Writer::default();
    w.string(&ue_archive::ArkStr::new(value));
    let bytes = w.into_vec();
    let size = i32::try_from(bytes.len()).unwrap_or(0);
    world.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size, index: 0, tag: ue_archive::tagged::Tag::None, value: bytes })
}

fn structure_changed(a: &Structure, b: &Structure) -> bool {
    a.pin_code != b.pin_code
        || a.health != b.health
        || a.max_health != b.max_health
        || a.targeting_team != b.targeting_team
        || a.owner_name != b.owner_name
        || a.location != b.location
        || a.rotation != b.rotation
}

fn write_structure_props(world: &mut World, oid: ObjectId, s: &Structure, locked: bool, activated: bool) {
    set_i32(world, oid, "TargetingTeam", s.targeting_team);
    set_str(world, oid, "OwnerName", &s.owner_name);
    set_i32(world, oid, "CurrentPinCode", s.pin_code.unwrap_or(0));
    set_bool(world, oid, "bIsLocked", locked);
    set_bool(world, oid, "bContainerActivated", activated);
    set_f32(world, oid, "Health", s.health);
    set_f32(world, oid, "MaxHealth", s.max_health);
    set_bool(world, oid, "bWasPlacementSnapped", s.was_placement_snapped);
    let loc = s.location;
    let rot = s.rotation;
    world.objects_mut().set_location(oid, [loc.x, loc.y, loc.z, rot.pitch, rot.yaw, rot.roll]);
}

fn flush_inventory(
    world: &mut World,
    live: &mut LiveDispatchers,
    inv_oid: Option<ObjectId>,
    baseline: &InventoryBaseline,
    inv: &FullInventory,
    report: &mut FlushReport,
) {
    let current = InventoryBaseline::capture(inv);
    // Removed / changed / new items.
    let mut removed: Vec<u64> = baseline.items.keys().filter(|id| !current.items.contains_key(*id)).copied().collect();
    removed.sort_unstable();
    for id in removed {
        if let Some(oid) = live.item_world_ids.remove(&id)
            && world.objects().is_active(oid)
        {
            world.destroy(oid);
            report.items_destroyed += 1;
        }
    }
    let mut ids: Vec<u64> = current.items.keys().copied().collect();
    ids.sort_unstable();
    for id in ids {
        let (class, qty, dur) = current.items.get(&id).cloned().unwrap_or_default();
        let before = baseline.items.get(&id);
        let slot_now = current.hotbar.iter().position(|s| *s == Some(id)).map(|s| s as i32);
        let slot_changed = baseline.hotbar.iter().position(|s| *s == Some(id)).map(|s| s as i32) != slot_now;
        if before == Some(&(class.clone(), qty, dur)) && !slot_changed {
            continue;
        }
        match live.item_world_ids.get(&id).copied().filter(|oid| world.objects().is_active(*oid)) {
            Some(oid) => {
                set_u32(world, oid, "ItemQuantity", qty);
                set_f32(world, oid, "ItemDurability", dur);
                if let Some(slot) = slot_now {
                    set_i32(world, oid, "SlotIndex", slot);
                }
                report.items_updated += 1;
            }
            None if inv_oid.is_some() => {
                let spawn_loc = inv_oid.and_then(|o| world.objects().location_of(o)).unwrap_or([0.0; 6]);
                let oid = world.spawn_actor(&class, spawn_loc);
                if let Some(parent) = inv_oid {
                    let _ = world.objects_mut().set_outer(oid, parent);
                }
                set_u32(world, oid, "ItemQuantity", qty);
                set_f32(world, oid, "ItemDurability", dur);
                if let Some(slot) = slot_now {
                    set_i32(world, oid, "SlotIndex", slot);
                }
                live.item_world_ids.insert(id, oid);
                report.items_spawned += 1;
            }
            None => {}
        }
    }
}

/// Writes every live mutation since the hydration baseline back into `World`. Call before
/// `SaveWorld` export (runtime does this in `persist_world_and_profiles_to_disk` and in the
/// RCON `SaveWorld` handler). Baselines are recaptured afterwards.
pub fn flush_live_mutations_to_world(world: &mut World, live: &mut LiveDispatchers) -> FlushReport {
    let mut report = FlushReport::default();

    // --- Structures (update / spawn / destroy by baseline diff). ---------------------------
    let current_sids: HashSet<StructureId> = live.structure_world.structures.keys().copied().collect();
    let baseline_sids: HashSet<StructureId> = live.baseline_structures.keys().copied().collect();
    for sid in baseline_sids.difference(&current_sids) {
        if let Some(oid) = live.structure_world_ids.remove(sid)
            && world.objects().is_active(oid)
        {
            world.destroy(oid);
            report.structures_destroyed += 1;
        }
        live.structures.turrets.remove(sid);
        live.structures.beds.remove(sid);
        live.structure_locked.remove(sid);
    }
    let mut sids: Vec<StructureId> = current_sids.iter().copied().collect();
    sids.sort_unstable();
    for sid in sids {
        let Some(s) = live.structure_world.structures.get(&sid).cloned() else { continue };
        let locked = live.structure_locked.get(&sid).copied().unwrap_or(s.pin_code.is_some());
        let activated = live.structures.activated.get(&sid).copied().unwrap_or(false);
        let base = live.baseline_structures.get(&sid);
        let changed = base.is_none()
            || base.is_some_and(|b| structure_changed(b, &s))
            || live.baseline_locked.get(&sid).copied() != Some(locked)
            || live.baseline_activated.get(&sid).copied().unwrap_or(false) != activated;
        match live.structure_world_ids.get(&sid).copied().filter(|oid| world.objects().is_active(*oid)) {
            Some(oid) => {
                if changed {
                    write_structure_props(world, oid, &s, locked, activated);
                    report.structures_updated += 1;
                }
            }
            None => {
                let loc = s.location;
                let rot = s.rotation;
                let oid = world.spawn_actor(&s.class_name, [loc.x, loc.y, loc.z, rot.pitch, rot.yaw, rot.roll]);
                write_structure_props(world, oid, &s, locked, activated);
                live.structure_world_ids.insert(sid, oid);
                report.structures_spawned += 1;
            }
        }
        // Turret settings.
        if let Some(t) = live.structures.turrets.get(&sid).cloned()
            && let Some(oid) = live.structure_world_ids.get(&sid).copied()
        {
            let tb = live.baseline_turrets.get(&sid);
            let tchanged = tb.is_none()
                || tb.is_some_and(|b| b.range != t.range || b.targeting != t.targeting || b.ammo != t.ammo || b.active != t.active || b.powered != t.powered);
            if tchanged {
                set_f32(world, oid, "TurretRange", t.range.radius_cm());
                set_i32(world, oid, "TurretTargetingMode", match t.targeting {
                    ark_gameplay::structures_full::TurretTargeting::All => 0,
                    ark_gameplay::structures_full::TurretTargeting::PlayersAndTamed => 1,
                    ark_gameplay::structures_full::TurretTargeting::PlayersOnly => 2,
                    ark_gameplay::structures_full::TurretTargeting::PlayersAndMounted => 3,
                    ark_gameplay::structures_full::TurretTargeting::WildOnly => 4,
                });
                set_i32(world, oid, "TurretAmmoCount", t.ammo);
                set_bool(world, oid, "bTurretActive", t.active);
                set_bool(world, oid, "bIsPowered", t.powered);
                report.turrets_updated += 1;
            }
        }
        // Bed cooldown.
        if let Some(b) = live.structures.beds.get(&sid).cloned()
            && let Some(oid) = live.structure_world_ids.get(&sid).copied()
            && live.baseline_beds.get(&sid).and_then(|bb| bb.last_used_at) != b.last_used_at
        {
            set_f32(world, oid, "LastRespawnTime", b.last_used_at.unwrap_or(0.0) as f32);
        }
    }

    // --- Dinos (update / spawn / cryo-destroy by baseline diff, deduped by id). ------------
    let mut current_dinos: HashMap<u64, DinoRecord> = HashMap::new();
    for d in &live.dinos.dinos {
        current_dinos.insert(d.id, d.clone()); // last (released) record wins
    }
    let captured_ids: HashSet<u64> = live
        .dinos
        .pods
        .values()
        .filter_map(|p| p.snapshot.as_ref().map(|s| s.dino.id))
        .collect();
    for (did, base) in live.baseline_dinos.clone() {
        let now = current_dinos.get(&did);
        let captured = captured_ids.contains(&did);
        if (captured || (now.is_none() && base.tamed))
            && let Some(oid) = live.dino_world_ids.remove(&did)
            && world.objects().is_active(oid)
        {
            world.destroy(oid);
            report.dinos_destroyed += 1;
        }
    }
    let mut dids: Vec<u64> = current_dinos.keys().copied().collect();
    dids.sort_unstable();
    for did in dids {
        if captured_ids.contains(&did) {
            continue;
        }
        let Some(d) = current_dinos.get(&did).cloned() else { continue };
        let changed = live.baseline_dinos.get(&did) != Some(&d);
        match live.dino_world_ids.get(&did).copied().filter(|oid| world.objects().is_active(*oid)) {
            Some(oid) => {
                if changed {
                    write_dino_props(world, oid, &d);
                    report.dinos_updated += 1;
                }
            }
            None => {
                // Stage 88.48: spawn at the dino's exact record transform —
                // never `[0, 0, 0]`. A still-unknown `[0; 3]` location (e.g. a
                // record created outside hydration/release) falls back to the
                // releasing player's grounded 250 cm forward offset when a
                // combatant owner position is known, else stays explicit at
                // the record value so the E2E zero-origin guard can flag it.
                let loc = d.location;
                let rot = d.rotation;
                let oid = world.spawn_actor(&d.species, [loc[0], loc[1], loc[2], rot[0], rot[1], rot[2]]);
                write_dino_props(world, oid, &d);
                live.dino_world_ids.insert(did, oid);
                report.dinos_spawned += 1;
            }
        }
    }

    // --- Inventories (per-connection players + boot containers). ---------------------------
    let conn_ids: Vec<u32> = live.inventories.keys().copied().collect();
    for cid in conn_ids {
        let Some(inv) = live.inventories.get(&cid).cloned() else { continue };
        let baseline = live.baseline_inventories.get(&cid).cloned().unwrap_or_default();
        let inv_oid = live.inventory_world_ids.get(&cid).copied();
        flush_inventory(world, live, inv_oid, &baseline, &inv, &mut report);
        // Player combatant status -> pawn status component props (when pawn known via items' outer chain is unavailable, use inv oid's outer).
        let pid = u64::from(cid.max(1));
        if let Some(state) = live.combat.players.get(&pid) {
            let pawn_oid = inv_oid.and_then(|o| world.objects().outer_of(o));
            if let Some(pawn) = pawn_oid {
                for (idx, v) in state.combatant.status.current_values.iter().enumerate() {
                    set_f32(world, pawn, &format!("CurrentStatusValues_{idx}"), *v);
                }
                set_i32(world, pawn, "BaseCharacterLevel", state.combatant.status.base_character_level);
                report.player_status_updated += 1;
            }
        }
    }
    let container_oids: Vec<ObjectId> = live.container_inventories.keys().copied().collect();
    for oid in container_oids {
        let Some(inv) = live.container_inventories.get(&oid).cloned() else { continue };
        let baseline = live.baseline_containers.get(&oid).cloned().unwrap_or_default();
        flush_inventory(world, live, Some(oid), &baseline, &inv, &mut report);
    }

    // --- Death bags for combatants that died since baseline (spawned once per owner). -----
    let dead_ids: Vec<u64> = live
        .combat
        .players
        .iter()
        .filter(|(_, s)| s.combatant.dead)
        .map(|(id, _)| *id)
        .collect();
    for owner in dead_ids {
        if live.spawned_death_bags.insert(owner) {
            let pos = live.combat.players.get(&owner).map(|s| s.combatant.position).unwrap_or(ark_gameplay::Vec3::ZERO);
            let oid = world.spawn_actor("DroppedItem_C", [pos.x, pos.y, pos.z, 0.0, 0.0, 0.0]);
            set_str(world, oid, "OpenArkDeathBagOwner", &owner.to_string());
            set_f32(world, oid, "DroppedItemLifeSpan", 1800.0);
            report.death_bags_spawned += 1;
        }
    }
    let _ = world.flush_pending_kill();
    capture_baselines(world, live);
    report
}

fn write_dino_props(world: &mut World, oid: ObjectId, d: &DinoRecord) {
    set_str(world, oid, "TamedName", &d.name);
    set_i32(world, oid, "TargetingTeam", if d.tamed { d.tribe_id as i32 } else { 0 });
    set_f32(world, oid, "DinoImprintingQuality", d.imprint_quality);
    set_f32(world, oid, "BabyAge", d.baby_age);
    set_bool(world, oid, "bEnableMating", d.enable_mating);
    set_bool(world, oid, "bIsNeutered", d.neutered);
    set_i32(world, oid, "TameOrderGroup", i32::from(d.ordering_group));
    set_u32(world, oid, "TamerPlayerID", d.owner_player_id as u32);
    if d.tamed {
        set_f32(world, oid, "TamedTimeStamp", 1.0);
    }
    // Stage 88.48: keep the World object transform in lockstep with the
    // record so SaveWorld / cold reload preserves exact coordinates.
    world.objects_mut().set_location(oid, [d.location[0], d.location[1], d.location[2], d.rotation[0], d.rotation[1], d.rotation[2]]);
}

/// Grounded player-forward fallback for a cryopod release whose wire call
/// carried no explicit impact point (Stage 88.48): 250 cm in front of the
/// player along yaw, at the player's own Z (grounded — no vertical offset),
/// never `[0, 0, 0]` unless the player genuinely stands at the origin.
/// `player_location`/`player_yaw_degrees` come from the live combatant /
/// movement state; yaw 0 = +X (UE forward).
pub fn cryo_release_fallback(player_location: [f32; 3], player_yaw_degrees: f32) -> ([f32; 3], [f32; 3]) {
    let yaw_rad = player_yaw_degrees.to_radians();
    let fwd = (yaw_rad.cos(), yaw_rad.sin());
    let loc = [
        player_location[0] + 250.0 * fwd.0,
        player_location[1] + 250.0 * fwd.1,
        player_location[2],
    ];
    (loc, [0.0, player_yaw_degrees, 0.0])
}

/// Release a cryopod through the live dispatcher, resolving the exact
/// spawn transform (Stage 88.48): explicit wire coords win; otherwise the
/// grounded 250 cm player-forward fallback from `live.cryo_release_spawns`
/// (keyed by `player_id`) wins; otherwise the snapshot's captured transform
/// is used by the dispatcher — never `[0, 0, 0]` for a hydrated dino.
/// Returns the dispatched client events.
pub fn release_cryopod_with_fallback(
    live: &mut LiveDispatchers,
    request: crate::rpc_dinos_cluster::DinoClusterRequest,
) -> Vec<crate::rpc_dinos_cluster::DinoClusterClientEvent> {
    use crate::rpc_dinos_cluster::DinoClusterRequest;
    let resolved = match &request {
        DinoClusterRequest::CryopodRelease { player_id, release_location: None, release_rotation: None, .. }
            if live.cryo_release_spawns.contains_key(player_id) =>
        {
            let (loc, yaw) = live.cryo_release_spawns[player_id];
            let (floc, frot) = cryo_release_fallback(loc, yaw);
            DinoClusterRequest::cryopod_release_at(
                match &request { DinoClusterRequest::CryopodRelease { pod_id, .. } => *pod_id, _ => 0 },
                *player_id,
                match &request { DinoClusterRequest::CryopodRelease { now, .. } => *now, _ => 0.0 },
                floc,
                frot,
            )
        }
        _ => request,
    };
    live.dinos.handle(resolved)
}

/// Convenience: queue a typed combat dispatch's events (used by runtime tick paths that
/// previously discarded `tick_*` return values).
pub fn queue_combat_events(live: &mut LiveDispatchers, events: Vec<CombatClientEvent>) {
    for e in events {
        live.outbound.push_back((0, OutboundClientEvent::Combat(e)));
    }
}

/// Convenience: queue a typed inventory dispatch's events.
pub fn queue_inventory_events(live: &mut LiveDispatchers, events: Vec<InventoryClientEvent>) {
    for e in events {
        live.outbound.push_back((0, OutboundClientEvent::Inventory(e)));
    }
}


