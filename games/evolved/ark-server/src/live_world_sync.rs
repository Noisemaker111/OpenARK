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

mod death_cache;
mod inventory_links;
pub use inventory_links::saved_inventory_actor_key;
pub(crate) use death_cache::deposit_death_cache;
mod structure_state;
pub(crate) use structure_state::saved_pin;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

thread_local! {
    /// `TamedTimeStamp` of cryo-captured dinos, carried to their release
    /// respawn (a new World object in a later flush). Read-and-cleared on use.
    static PRESERVED_TAMED_STAMPS: RefCell<HashMap<u64, f32>> = RefCell::new(HashMap::new());
}

use ark_world::store::SavedObjRef;

use ark_gameplay::dinos_breeding_cluster::{DinoRecord, Sex};
use ark_gameplay::inventory::PrimalItem;
use ark_gameplay::inventory_ops::FullInventory;
use ark_gameplay::status::{CharacterStatus, STAT_COUNT, StatMultipliers, StatusSpeciesDefaults};
use ark_gameplay::structures::{Structure, StructureId, TribeGovernance, TribeRegistry};
use ark_gameplay::structures_full::{
    Bed, CropEvent, CropPlotTickParams, CropSeedParams, FireDecision, GeneratorKind, PowerNetwork,
    PowerNode, PowerNodeKind, Turret, TurretKind, TurretTarget, WaterNetwork, WaterNode,
    WaterNodeKind,
};
use ark_mods_runtime::profiles::{ArkProfile, ArkTribe, StrProperty, StrProps};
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

/// Stage 142: real PDB-schema struct values for `Array<Struct>` RPC params.
/// The Stage 88.58 empty-struct placeholder encoded `count` EMPTY
/// structs — i.e. 0 bits per element, which EOF-disconnects the stock client.
/// Every value below is built from `gen_layouts::resolve_struct_type`, and the
/// `replayout` hard guard rejects any empty-field struct at encode time.
fn stock_struct_default(name: &str) -> PropValue {
    ark_server_net::gen_layouts::resolve_struct_type(name)
        .unwrap_or_else(|| panic!("Stage 142: no wire schema for stock struct {name}"))
        .default_value()
}

fn set_struct_field(value: &mut PropValue, index: usize, field_value: PropValue) {
    if let PropValue::Struct(fields) = value {
        fields[index] = field_value;
    }
}

/// `count` real `FItemCraftQueueEntry` rows queued (quantity 1 each).
fn craft_queue_array(count: usize) -> PropValue {
    PropValue::Array(
        (0..count)
            .map(|_| {
                let mut entry = stock_struct_default("ItemCraftQueueEntry");
                set_struct_field(&mut entry, 1, PropValue::Int32(1));
                entry
            })
            .collect(),
    )
}

/// One real `FServerCustomFolder` for a renamed custom folder.
fn custom_folder_value(name: &str) -> PropValue {
    let mut folder = stock_struct_default("ServerCustomFolder");
    set_struct_field(&mut folder, 1, PropValue::Str(name.to_string()));
    folder
}

/// One real `FARKTributeDinoListing` row (name patched, stats empty strings).
fn tribute_dino_listing_value(name: &str) -> PropValue {
    let mut listing = stock_struct_default("ARKTributeDinoListing");
    set_struct_field(&mut listing, 0, PropValue::Str(name.to_string()));
    listing
}

/// One real `FArkTributePlayerDataListing` row (player id patched).
fn tribute_character_listing_value(player_id: u64) -> PropValue {
    let mut listing = stock_struct_default("ArkTributePlayerDataListing");
    set_struct_field(&mut listing, 0, PropValue::UInt64(player_id));
    listing
}

fn pv_vec(v: ark_gameplay::Vec3) -> PropValue {
    PropValue::Vector(ark_server_net::bitstream::Vec3 { x: v.x, y: v.y, z: v.z })
}

/// One typed client event queued by a live dispatcher, waiting for wire emission.
#[derive(Clone, Debug)]
pub enum OutboundClientEvent {
    Inventory(InventoryClientEvent),
    Structure(StructureClientEvent),
    Combat(CombatClientEvent),
    DinoCluster(DinoClusterClientEvent),
    LevelVisibility { package: String, visible: bool },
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
            Self::LevelVisibility { package, visible } => format!("LevelVisibility({package}, {visible})"),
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

/// Telemetry from [`flush_live_mutations_to_world`]. Only real writes count toward total().
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FlushReport {
    pub structures_updated: usize,
    /// The original array was preserved because it could not be safely updated.
    pub structure_link_write_failures: usize,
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

/// Finite, non-negative durability for save writes: stock saves carry
/// `SavedDurability=NaN` on a few items (e.g. `PrimalItem_WeaponHandcuffs_C`
/// in the real `TheIsland.ark`), and a live mutation must never write NaN
/// durability back. Unmodified items are never rewritten (baseline equality
/// below), so their stock bytes survive verbatim.
pub fn sanitized_durability(v: f32) -> f32 {
    if v.is_finite() && v >= 0.0 {
        v
    } else {
        0.0
    }
}

/// Snapshot of one inventory's items + slot maps, used as the flush baseline
/// so any dispatcher mutation path is picked up by diffing. The per-item
/// tuple is `(class, quantity, sanitized durability, sanitized rating,
/// stat_values, quality_index, is_blueprint, custom_name, creation_time, custom_item_id, weapon_clip_ammo)` —
/// every field a stock `.ark` item carries, so quality/stat/name/creation-time
/// mutations flush too and idle items stay byte-identical.
pub type InventoryItemSnapshot = (String, u32, f32, f32, [u16; 8], Option<u8>, bool, String, Option<f64>, i32, u32);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct InventoryBaseline {
    pub items: HashMap<u64, InventoryItemSnapshot>,
    pub equipped: HashSet<u64>,
    pub hotbar: [Option<u64>; 10],
    pub armor: [Option<u64>; 5],
    pub shield: Option<u64>,
    pub weapon: Option<u64>,
}

impl InventoryBaseline {
    pub fn capture(inv: &FullInventory) -> Self {
        let mut items = HashMap::new();
        for it in inv.inv.items.iter().chain(inv.inv.equipped.iter()) {
            let rating = if it.rating.is_finite() && it.rating >= 0.0 { it.rating } else { 0.0 };
            items.insert(
                it.id,
                (
                    it.class_name.clone(),
                    it.quantity,
                    sanitized_durability(it.durability),
                    rating,
                    it.stat_values,
                    it.quality_index,
                    it.is_blueprint,
                    it.custom_name.clone(),
                    it.creation_time.filter(|v| v.is_finite()),
                    it.custom_item_id,
                    it.weapon_clip_ammo,
                ),
            );
        }
        Self {
            items,
            equipped: inv.inv.equipped.iter().map(|it| it.id).collect(),
            hotbar: inv.hotbar,
            armor: inv.armor,
            shield: inv.shield,
            weapon: inv.weapon,
        }
    }
}

/// Stock tamed-team convention: tamed dinos carry `TargetingTeam >= 50_000`
/// (raw `tribe_id` values below this are never a taming team).
pub const TAMED_TEAM_BASE: i32 = 50_000;

/// Dino combatant ids live in a disjoint range from player connection ids
/// (`1..=999_999_999`) so the shared `combat.players` map can never collide.
pub const DINO_COMBATANT_ID_OFFSET: u64 = 1_000_000_000;

fn is_structure_class(lower: &str) -> bool {
    crate::cdo_compiler::is_structure_class_name(lower)
}

/// Gameplay and RPC dispatch must use the same saved key, even if one
/// hydrator filters out more actors. Reserve all saved IDs before filling
/// holes so an earlier unsaved actor can't take a later actor's ID.
pub(crate) fn structure_ids(world: &World, ids: &[ObjectId]) -> (HashMap<ObjectId, u32>, HashMap<ObjectId, ObjectId>) {
    let mut used = HashSet::new();
    let mut paths = HashMap::new();
    let mut aliases = HashMap::new();
    let mut classes = HashMap::new();
    let mut result = HashMap::new();
    let mut missing = Vec::new();
    for &id in ids {
        if !world.objects().is_active(id) {
            continue;
        }
        if world.objects().kind_of(id) != Some(ObjectKind::Structure)
            && !world.objects().class_of(id).is_some_and(|c| {
                *classes.entry(c).or_insert_with(|| is_structure_class(&world.names().resolve(c)))
            })
        {
            continue;
        }
        // TheIsland contains repeated, separately indexed records of the same
        // actor. Co-located beds, reused paths and zero GUIDs alone are not proof.
        if let Some(guid) = world.objects().guid_of(id).filter(|g| *g != [0; 16])
            && let Some(path) = world.objects().full_name(id, world.names()).filter(|s| !s.is_empty())
        {
            let key = (guid, path.to_ascii_lowercase(), world.objects().class_of(id));
            let canonical = *paths.entry(key).or_insert(id);
            if canonical != id {
                aliases.insert(id, canonical);
                continue;
            }
        }
        match world.objects().get_u32(id, world.names(), "StructureID") {
            Some(saved) if saved != 0 && used.insert(saved) => { result.insert(id, saved); }
            _ => missing.push(id),
        }
    }
    let mut next = 1u32;
    for id in missing {
        while !used.insert(next) {
            next = next.checked_add(1).expect("structure ID space exhausted");
        }
        result.insert(id, next);
    }
    for (&alias, canonical) in &aliases {
        result.insert(alias, result[canonical]);
    }
    (result, aliases)
}

// Stock saves use an ordered array of object references. The wire carries
// the corresponding structure IDs, which need not equal save indices.
fn visit_structure_links(bytes: &[u8], mut visit: impl FnMut(Option<i32>, &[u8])) -> Option<()> {
    let count = usize::try_from(i32::from_le_bytes(bytes.get(..4)?.try_into().ok()?)).ok()?;
    let mut refs = &bytes[4..];
    if count > refs.len() / 4 { return None; }
    for _ in 0..count {
        let kind = i32::from_le_bytes(refs.get(..4)?.try_into().ok()?);
        let (len, index) = match kind {
            -1 => (4, None),
            0 => (8, Some(i32::from_le_bytes(refs.get(4..8)?.try_into().ok()?)).filter(|&i| i >= 0)),
            1 => (12, None), // External FName path.
            _ => return None,
        };
        visit(index, refs.get(..len)?);
        refs = &refs[len..];
    }
    refs.is_empty().then_some(())
}

fn decode_structure_links(bytes: &[u8], mut resolve: impl FnMut(i32) -> Option<StructureId>) -> Option<Vec<StructureId>> {
    let mut links = Vec::new();
    visit_structure_links(bytes, |index, _| links.extend(index.and_then(&mut resolve)))?;
    Some(links)
}

pub(crate) fn saved_structure_links(world: &World, id: ObjectId, ids: &HashMap<ObjectId, StructureId>) -> Vec<StructureId> {
    let store = world.objects();
    let Some(prop) = store.find_property(id, world.names(), "LinkedStructures", 0) else { return Vec::new() };
    decode_structure_links(store.property_bytes(&prop), |index| {
        let target = store.resolve_save_index(index)?;
        ids.get(&target).copied()
    }).unwrap_or_default()
}

#[test]
fn structure_links_resolve_in_save_order_without_inventing_missing_ids() {
    let bytes: Vec<_> = [5_i32, 0, 330, 1, 4, 5, 0, -1, 0, 16, 0, 341].into_iter().flat_map(i32::to_le_bytes).collect();
    let map = |i| match i { 330 => Some(81), 341 => Some(7), _ => None };
    assert_eq!(decode_structure_links(&bytes, map), Some(vec![81,7]));
    assert_eq!(decode_structure_links(&bytes[..bytes.len()-1], map), None);
    assert_eq!(decode_structure_links(&i32::MAX.to_le_bytes(), map), None);
}

fn obj_ref_matches(world: &World, r: &SavedObjRef, target: ObjectId) -> bool {
    match r {
        SavedObjRef::Index(idx) => {
            *idx >= 0
                && (world.objects().resolve_save_index(*idx) == Some(target)
                    || target.index == *idx as u32)
        }
        SavedObjRef::Path(path) => world
            .objects()
            .full_name(target, world.names())
            .is_some_and(|full| full == *path || path.ends_with(&full) || full.ends_with(path.as_str())),
    }
}

/// Resolves the inventory object an item belongs to: `OwnerInventory` object-ref
/// first (real Stock `.ark` items attach only via this ref — they have no
/// `Outer`), using `resolve_save_index` so remapped save indices resolve
/// cleanly, then the `Outer` chain.
fn owner_inventory_of(world: &World, id: ObjectId) -> Option<ObjectId> {
    if let Some(r) = world.objects().get_obj_ref(id, world.names(), "OwnerInventory") {
        if let SavedObjRef::Index(idx) = r
            && idx >= 0
        {
            if let Some(mapped) = world.objects().resolve_save_index(idx)
                && world.objects().is_active(mapped)
            {
                return Some(mapped);
            }
            let direct = ObjectId { index: idx as u32, generation: 0 };
            if world.objects().is_active(direct) {
                return Some(direct);
            }
        }
        if let SavedObjRef::Path(_) = r {
            return None; // resolved against the hydrated map by `resolve_owner_inventory`
        }
    }
    world.objects().outer_of(id)
}

/// Maps an item's `OwnerInventory` ref (Index or Path) / `Outer` onto a hydrated
/// container inventory key.
fn resolve_owner_inventory(world: &World, id: ObjectId, containers: &HashMap<ObjectId, FullInventory>) -> Option<ObjectId> {
    let direct = owner_inventory_of(world, id);
    if let Some(d) = direct
        && containers.contains_key(&d)
    {
        return Some(d);
    }
    // Outer may point at a pawn/structure whose inventory component is the
    // hydrated key; fall through to ref matching below.
    if let Some(r) = world.objects().get_obj_ref(id, world.names(), "OwnerInventory") {
        return containers.keys().copied().find(|&k| obj_ref_matches(world, &r, k));
    }
    direct.filter(|d| containers.contains_key(d))
}

fn weapon_def_for_class(lower: &str) -> Option<ark_gameplay::combat_full::WeaponDef> {
    crate::cdo_compiler::weapon_def_for_item_class(lower)
}

fn player_weapon_for_inventory(inv: &FullInventory) -> (ark_gameplay::combat_full::WeaponDef, f32, u32) {
    use ark_gameplay::combat_full::WeaponDef;
    // Equipped weapon first, then the first hotbar weapon/tool, else unarmed.
    let equipped = inv.weapon.and_then(|id| inv.find_item(id).map(|it| (it.class_name.clone(), it.durability)));
    let hotbar_weapon = inv.hotbar.iter().flatten().find_map(|id| inv.find_item(*id)).filter(|it| weapon_def_for_class(&it.class_name.to_ascii_lowercase()).is_some()).map(|it| (it.class_name.clone(), it.durability));
    match equipped.or(hotbar_weapon) {
        Some((cls, dur)) => {
            let def = weapon_def_for_class(&cls.to_ascii_lowercase()).unwrap_or_else(WeaponDef::simple_pistol);
            (def, if dur > 0.0 { dur } else { 100.0 }, 24)
        }
        None => (WeaponDef::stone_pick(), 100.0, 0),
    }
}

fn is_dino_class(lower: &str) -> bool {
    crate::cdo_compiler::is_dino_like_class_name(lower)
}

/// Reads one indexed float property (e.g. `CurrentStatusValues[i]`) from a save object.
fn indexed_f32(world: &World, id: ObjectId, prop: &str, index: i32) -> Option<f32> {
    let p = world.objects().find_property(id, world.names(), prop, index)?;
    let b = world.objects().property_bytes(&p);
    (b.len() == 4).then(|| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// Reads one indexed byte property (e.g. `ColorSetIndices[i]`,
/// `NumberOfLevelUpPointsApplied[i]`) from a save object.
fn indexed_u8(world: &World, id: ObjectId, prop: &str, index: i32) -> Option<u8> {
    let p = world.objects().find_property(id, world.names(), prop, index)?;
    let b = world.objects().property_bytes(&p);
    // Plain byte props are 1 byte; enum byte props may be padded wider —
    // the value is always the first byte.
    b.first().copied()
}

pub(crate) fn saved_creation_time(world: &World, id: ObjectId) -> f64 {
    get_f64(world, id, "CreationTime").filter(|v| v.is_finite()).unwrap_or(0.0)
}

// RefreshItemSpoilingTimes (Windows 0x7808db) computes the remaining
// fraction against UWorld::TimeSeconds in double precision. RecalcSpoilingTime
// applies the current inventory's multiplier. Negative fractions are overdue.
pub(crate) fn saved_spoil_remaining(world: &World, id: ObjectId, period: f32) -> Option<f32> {
    let next = get_f64(world, id, "NextSpoilingTime")?;
    let last = get_f64(world, id, "LastSpoilingTime")?;
    if !(last.is_finite() && last > 0.0 && next.is_finite() && next > 0.0) {
        return None;
    }
    let remaining = ((next - world.clock().world_time_seconds()) / last) as f32 * period;
    remaining.is_finite().then_some(remaining)
}

pub(crate) fn write_spoil_deadline(world: &mut World, id: ObjectId, period: f32, remaining: f32) {
    if period.is_finite() && period > 0.0 && remaining.is_finite() {
        let next = world.clock().world_time_seconds() + f64::from(remaining);
        set_f64(world, id, "NextSpoilingTime", next);
        set_f64(world, id, "LastSpoilingTime", f64::from(period));
    }
}

fn get_f64(world: &World, id: ObjectId, prop: &str) -> Option<f64> {
    let p = world.objects().find_property(id, world.names(), prop, 0)?;
    let b = world.objects().property_bytes(&p);
    (b.len() == 8).then(|| f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
}

fn get_u64(world: &World, id: ObjectId, prop: &str) -> Option<u64> {
    let p = world.objects().find_property(id, world.names(), prop, 0)?;
    let b = world.objects().property_bytes(&p);
    (b.len() == 8).then(|| u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
}

fn item_from_world(
    world: &World,
    id: ObjectId,
    class_name: &str,
    item_id: u64,
    cdos: &crate::cdo_compiler::CdoRegistry,
) -> PrimalItem {
    let compiled = cdos.compile_item(class_name);
    let default_qty = compiled
        .as_ref()
        .and_then(|c| c.default_item_quantity)
        .unwrap_or(1)
        .max(1);
    let qty = world
        .objects()
        .get_u32(id, world.names(), "ItemQuantity")
        .unwrap_or(default_qty)
        .max(1);
    let uses_durability = compiled
        .as_ref()
        .and_then(|c| c.use_item_durability)
        .unwrap_or_else(|| crate::cdo_compiler::name_has_any_token(class_name, &["weapon", "tool", "armor", "saddle"]));
    let cdo_max_stack = compiled
        .as_ref()
        .map(|c| c.max_item_quantity.max(1) as u32)
        .unwrap_or(if uses_durability { 1 } else { 100 });
    let max_stack = if uses_durability { 1 } else { qty.max(cdo_max_stack) };
    let mut item = PrimalItem::resource(
        item_id,
        class_name.to_string(),
        qty,
        max_stack,
        if uses_durability { 2.0 } else { 0.1 },
    );
    if let Some(facts) = &compiled {
        facts.apply_weights(&mut item);
    }
    item.uses_durability = uses_durability;
    item.weapon_clip_ammo = world.objects().get_u32(id, world.names(), "WeaponClipAmmo").unwrap_or(0);
    item.is_blueprint = world.objects().get_bool(id, world.names(), "bIsBlueprint") == Some(true);
    for (si, slot) in item.stat_values.iter_mut().enumerate() {
        if let Some(p) = world.objects().find_property(id, world.names(), "ItemStatValues", si as i32) {
            let b = world.objects().property_bytes(&p);
            *slot = match b.len() {
                2 => u16::from_le_bytes([b[0], b[1]]),
                4 => u32::from_le_bytes([b[0], b[1], b[2], b[3]]).min(u16::MAX as u32) as u16,
                1 => u16::from(b[0]),
                _ => 0,
            };
        }
    }
    if item.uses_durability
        && let Some(c) = &compiled
    {
        let dur_stat = item.stat_values[ark_gameplay::inventory::ItemStat::MaxDurability.index()];
        let effective_max = c.effective_max_durability(dur_stat);
        if effective_max > 0.0 {
            item.max_durability = effective_max;
        }
    }
    if let Some(dur) = world.objects().get_f32(id, world.names(), "ItemDurability").filter(|v| v.is_finite() && *v >= 0.0) {
        item.uses_durability = true;
        item.durability = dur;
        item.max_durability = item.max_durability.max(dur);
    } else if let Some(frac) = world
        .objects()
        .get_f32(id, world.names(), "SavedDurability")
        .filter(|v| v.is_finite() && *v >= 0.0)
        && item.uses_durability
        && item.max_durability > 0.0
    {
        item.durability = (frac.clamp(0.0, 1.0) * item.max_durability).clamp(0.0, item.max_durability);
    } else if item.uses_durability
        && world.objects().get_str(id, world.names(), "OpenArkItemId").is_none()
    {
        // Stock UE4 `.ark` delta-saves omit `SavedDurability` when it equals the CDO default `0.0` (broken).
        item.durability = 0.0;
    }
    if let Some(rating) = world.objects().get_f32(id, world.names(), "ItemRating").filter(|v| v.is_finite()) {
        item.rating = rating;
    }
    if let Some(p) = world.objects().find_property(id, world.names(), "ItemQualityIndex", 0) {
        let b = world.objects().property_bytes(&p);
        let q = match b.len() {
            1 => Some(b[0]),
            2 => Some(u16::from_le_bytes([b[0], b[1]]) as u8),
            4 => Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as u8),
            _ => None,
        };
        if let Some(qidx) = q {
            item.quality_index = Some(qidx);
        }
    }
    item.custom_item_id = world.objects().get_i32(id, world.names(), "CustomItemID").unwrap_or(0);
    if let Some(name) = world.objects().get_str(id, world.names(), "CustomItemName") {
        item.custom_name = name;
    }
    // Preserve saved CreationTime. A missing property is distinct from
    // a newly created item that still needs a timestamp.
    item.creation_time = Some(saved_creation_time(world, id));
    item
}

mod hydrate;
pub use hydrate::*;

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
    // The generator inventory may have changed without an activation RPC.
    structure_state::replicate_fuel(&mut net.udp.net, &net.live, &net.world_to_net_guid);
    // Record lock toggles first so the flush sees them even when no packet could be sent.
    for ev in events {
        if let OutboundClientEvent::Structure(StructureClientEvent::LockToggled { structure_id, locked }) = ev {
            net.live.structure_locked.insert(*structure_id, *locked);
        }
        if let OutboundClientEvent::Structure(event) = ev {
            structure_state::replicate_change(net, event);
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
            OutboundClientEvent::Structure(e) => emit_structure(net, connection_id, pc, e),
            OutboundClientEvent::Combat(e) => emit_combat(net, connection_id, guids, e),
            OutboundClientEvent::DinoCluster(e) => emit_dino_cluster(net, connection_id, guids, e),
            OutboundClientEvent::LevelVisibility { package, visible } => {
                net.update_streamed_level(connection_id, package, *visible, sim_now);
                false
            }
            OutboundClientEvent::BpNotification(text) => emit_bp_notification(net, connection_id, guids, text),
        };
        sent += usize::from(ok);
    }
    sent
}

/// Drains queued events for `connection_id`. Tag-0 (untargeted tick) events are
/// routed to the connection(s) they actually affect (see
/// [`tick_event_target_connections`]) instead of whichever connection dispatches
/// next; events with no resolvable target broadcast to nearby players (all
/// joined connections within relevance range of the event position, else every
/// joined connection). Other connections' events stay queued.
pub fn emit_queued_client_events(net: &mut NetworkRuntime, connection_id: u32, sim_now: f64) -> usize {
    let queued: Vec<(u32, OutboundClientEvent)> = net.live.outbound.drain(..).collect();
    let mut mine: Vec<OutboundClientEvent> = Vec::new();
    let mut rest: std::collections::VecDeque<(u32, OutboundClientEvent)> = std::collections::VecDeque::new();
    for item in queued {
        if item.0 == 0 {
            if tick_event_target_connections(net, &item.1).contains(&connection_id) {
                mine.push(item.1);
            } else {
                rest.push_back(item);
            }
        } else if item.0 == connection_id {
            mine.push(item.1);
        } else {
            rest.push_back(item);
        }
    }
    net.live.outbound = rest;
    emit_client_events(net, connection_id, &mine, sim_now)
}

/// Target connection ids for a tag-0 tick-generated event: the affected
/// combatant/team connections when the event names one, else nearby players.
pub fn tick_event_target_connections(net: &NetworkRuntime, ev: &OutboundClientEvent) -> Vec<u32> {
    let mut targets: Vec<u32> = Vec::new();
    let push_conn = |targets: &mut Vec<u32>, combatant_id: u64| {
        if let Some(c) = u32::try_from(combatant_id).ok().filter(|c| (1..1_000_000_000).contains(c) && net.player_guids.contains_key(c))
            && !targets.contains(&c)
        {
            targets.push(c);
        }
    };
    match ev {
        OutboundClientEvent::Combat(e) => match e {
            // Stage 88.58: weapon/projectile/explosion/grapple feedback is
            // multicast to every joined (nearby) client, not just the actor.
            CombatClientEvent::WeaponFiredMulticast { .. }
            | CombatClientEvent::TurretFired { .. }
            | CombatClientEvent::ProjectileSpawned { .. }
            | CombatClientEvent::Explosion { .. }
            | CombatClientEvent::C4Detonated { .. }
            | CombatClientEvent::GrappleAttached { .. }
            | CombatClientEvent::GrappleReeled { .. }
            | CombatClientEvent::GrappleDetached { .. } => {
                targets = net.player_guids.keys().copied().collect();
            }
            CombatClientEvent::HitNotify { attacker, target, .. } => {
                push_conn(&mut targets, *target);
                push_conn(&mut targets, *attacker);
            }
            CombatClientEvent::StatusUpdated { player, .. }
            | CombatClientEvent::KnockedOut { target: player, .. }
            | CombatClientEvent::WokeUp { target: player }
            | CombatClientEvent::BuffApplied { target: player, .. }
            | CombatClientEvent::Cleansed { target: player, .. }
            | CombatClientEvent::Died { player, .. }
            | CombatClientEvent::Respawned { player }
            | CombatClientEvent::LevelUpApplied { player, .. }
            | CombatClientEvent::ReloadStarted { player, .. }
            | CombatClientEvent::AmmoUpdated { player, .. }
            | CombatClientEvent::BuffExpired { target: player, .. }
            | CombatClientEvent::ReloadCompleted { player, .. }
            | CombatClientEvent::DeathBagSpawned { owner: player, .. }
            | CombatClientEvent::CorpseSpawned { owner: player }
            | CombatClientEvent::ConsumableUsed { player, .. }
            | CombatClientEvent::C4Placed { player, .. } => push_conn(&mut targets, *player),
            CombatClientEvent::ProjectileHit { target, .. } => push_conn(&mut targets, *target),
            _ => {}
        },
        OutboundClientEvent::DinoCluster(DinoClusterClientEvent::Claimed { player_id, .. }) => {
            push_conn(&mut targets, *player_id);
        }
        OutboundClientEvent::Structure(StructureClientEvent::BedSpawnAllowed { player_id, .. })
        | OutboundClientEvent::Structure(StructureClientEvent::FastTravelCompleted { player_id, .. }) => {
            push_conn(&mut targets, *player_id);
        }
        _ => {}
    }
    if targets.is_empty() {
        // Broadcast fallback: every joined connection (relevance filtering is
        // the transport's job; this still never dumps onto an arbitrary first
        // connection in iteration order — all relevant receivers get it).
        targets = net.player_guids.keys().copied().collect();
        targets.sort_unstable();
    }
    targets
}

fn notify_text(net: &mut NetworkRuntime, connection_id: u32, pc: NetworkGuid, text: &str) -> bool {
    // Stage 88.58: exact stock `PlayerController::ClientMessage` params
    // (`gen_layouts` `P_PLAYERCONTROLLER_CLIENTMESSAGE`: S Str, Type Name,
    // MsgLifeTime Float) — inherited by `ShooterPlayerController`.
    net.send_stock_client_rpc(
        connection_id,
        pc,
        "ShooterPlayerController",
        "ClientMessage",
        &[PropValue::Str(text.to_string()), PropValue::Name(ark_server_net::bitstream::NetName::Dynamic { name: "Event".to_string(), number: 0 }), PropValue::Float(6.0)],
    )
    .is_ok()
}

/// Real stock floating-text feedback (`ClientAddFloatingText`: AtLocation
/// Vector_NetQuantize, FloatingTextString Str, FloatingTextColor FColor,
/// ScaleX/ScaleY/TextLifeSpan Float, TextVelocity Vector, MinScale/
/// FadeInTime/FadeOutTime Float) used for weapon/projectile/explosion/
/// grapple multicast feedback instead of a chat-only drop.
fn floating_text(net: &mut NetworkRuntime, connection_id: u32, pc: NetworkGuid, loc: ark_gameplay::Vec3, text: &str) -> bool {
    let white = PropValue::Struct(vec![PropValue::Byte(255), PropValue::Byte(255), PropValue::Byte(255), PropValue::Byte(255)]);
    net.send_stock_client_rpc(
        connection_id,
        pc,
        "ShooterPlayerController",
        "ClientAddFloatingText",
        &[
            pv_vec(loc),
            PropValue::Str(text.to_string()),
            white,
            PropValue::Float(1.0),
            PropValue::Float(1.0),
            PropValue::Float(2.0),
            PropValue::Vector(ark_server_net::bitstream::Vec3::ZERO),
            PropValue::Float(1.0),
            PropValue::Float(0.0),
            PropValue::Float(0.0),
        ],
    )
    .is_ok()
}

/// Stage 88.58: structured `BpNotification` payloads (queued verbatim by the
/// dispatchers in `net_bridge.rs`) encode onto their real stock `Client*`
/// RPCs with exact `gen_layouts` params instead of degrading to chat text.
/// Unrecognized notifications fall back to the real 3-arg `ClientMessage`.
fn emit_bp_notification(net: &mut NetworkRuntime, connection_id: u32, guids: ark_server_net::server::PostJoinPlayerGuids, text: &str) -> bool {
    let pc = guids.player_controller;
    let kv = |body: &str, key: &str| -> Option<String> {
        body.split(',').find_map(|part| {
            let (k, v) = part.trim().split_once('=')?;
            (k.trim() == key).then(|| v.trim().to_string())
        })
    };
    let kv_bool = |body: &str, key: &str| kv(body, key).is_some_and(|v| v == "true");
    let kv_i32 = |body: &str, key: &str| kv(body, key).and_then(|v| v.parse::<i32>().ok()).unwrap_or(0);
    let count_of = |body: &str| -> usize { kv(body.split(';').next().unwrap_or(body), "count").and_then(|v| v.parse().ok()).unwrap_or(0) };
    if let Some(rest) = text.strip_prefix("ClientReceiveSpawnPoints:") {
        let _ = rest;
        // Stage 142: real FSpawnPointInfo per pending bed (was: count empty
        // structs = 0 bits/element, which EOF-disconnected the stock client).
        let beds: Vec<StructureId> = net.live.pending_spawn_point_lists.get(&connection_id).cloned().unwrap_or_default();
        let infos: Vec<PropValue> = beds.iter().filter_map(|&sid| structure_state::spawn_point_info_value(&net.live, sid)).collect();
        return net
            .send_stock_client_rpc(connection_id, guids.player_state, "ShooterPlayerState", "ClientReceiveSpawnPoints", &[PropValue::Array(infos)])
            .is_ok();
    }
    if let Some(rest) = text.strip_prefix("ClientReceiveTribeLog:tribe=") {
        let line = rest.split_once(':').map_or(rest, |(_, l)| l);
        return net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientReceiveTribeLog", &[PropValue::Str(line.to_string())]).is_ok();
    }
    if text.starts_with("ClientStartReceivingTribeLog:") {
        return net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientStartReceivingTribeLog", &[]).is_ok();
    }
    if text.starts_with("ClientEndReceivingTribeLog:") {
        return net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientEndReceivingTribeLog", &[]).is_ok();
    }
    if let Some(rest) = text.strip_prefix("ClientReceiveMyTribeOnlineList:") {
        let ids: Vec<PropValue> = rest
            .split(['[', ']'])
            .nth(1)
            .map(|l| l.split(',').filter_map(|s| s.trim().parse::<u64>().ok()).map(|id| PropValue::UInt32(id as u32)).collect())
            .unwrap_or_default();
        return net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientReceiveMyTribeOnlineList", &[PropValue::Array(ids)]).is_ok();
    }
    if let Some(rest) = text.strip_prefix("ClientGetMessageOfTheDay:") {
        return net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientGetMessageOfTheDay", &[PropValue::Str(rest.to_string())]).is_ok();
    }
    if text.starts_with("ClientNotifyMessageOfTheDay") {
        let msg = text.strip_prefix("ClientNotifyMessageOfTheDay:").unwrap_or(text);
        return net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientNotifyMessageOfTheDay", &[PropValue::Str(msg.to_string()), PropValue::Float(6.0)]).is_ok();
    }
    if let Some(rest) = text.strip_prefix("ClientInviteToAlliance:") {
        let field = |key: &str| rest.split(':').find_map(|p| p.strip_prefix(&format!("{key}="))).unwrap_or("").to_string();
        let from: i32 = field("from").parse().unwrap_or(0);
        let alliance: u32 = field("alliance").parse().unwrap_or(0);
        return net
            .send_stock_client_rpc(
                connection_id,
                guids.character,
                "ShooterCharacter",
                "ClientInviteToAlliance",
                &[PropValue::Int32(from), PropValue::UInt32(alliance), PropValue::Str(field("name")), PropValue::Str(field("to"))],
            )
            .is_ok()
            || notify_text(net, connection_id, pc, text);
    }
    if let Some(rest) = text.strip_prefix("SendTribeInviteData:") {
        let gov = PropValue::Struct(vec![
            PropValue::Int32(0),
            PropValue::Int32(0),
            PropValue::Int32(0),
            PropValue::Int32(0),
            PropValue::Int32(0),
        ]);
        let tribe_data = PropValue::Struct(vec![
            PropValue::Str(rest.to_string()), // TribeName
            PropValue::Double(0.0),           // LastNameChangeTime
            PropValue::UInt32(0),             // OwnerPlayerDataID
            PropValue::Int32(0),              // TribeID
            PropValue::Array(Vec::new()),     // MembersPlayerName
            PropValue::Array(Vec::new()),     // MembersPlayerDataID
            PropValue::Array(Vec::new()),     // MembersRankGroups
            PropValue::Array(Vec::new()),     // SlotFreedTime
            PropValue::Array(Vec::new()),     // TribeAdmins
            PropValue::Array(Vec::new()),     // TribeAlliances
            PropValue::Bool(false),           // bSetGovernment
            gov,                              // TribeGovernment
            PropValue::Array(Vec::new()),     // TribeWars
            PropValue::Array(Vec::new()),     // TribeRankGroups
            PropValue::Int32(0),              // NumTribeDinos
            PropValue::Double(0.0),           // LastMergedTime
        ]);
        return net
            .send_stock_client_rpc(connection_id, guids.player_state, "ShooterPlayerState", "SendTribeInviteData", &[tribe_data])
            .is_ok();
    }
    if let Some(rest) = text.strip_prefix("ClientSetArkTributeLimits:") {
        return net
            .send_stock_client_rpc(
                connection_id,
                pc,
                "ShooterPlayerController",
                "ClientSetArkTributeLimits",
                &[
                    PropValue::Bool(kv_bool(rest, "limitItems")),
                    PropValue::Bool(kv_bool(rest, "limitDinos")),
                    PropValue::Bool(kv_bool(rest, "limitCharacters")),
                    PropValue::Int32(kv_i32(rest, "maxItems")),
                    PropValue::Int32(kv_i32(rest, "maxDinos")),
                    PropValue::Int32(kv_i32(rest, "maxCharacters")),
                ],
            )
            .is_ok();
    }
    if let Some(rest) = text.strip_prefix("ClientUploadedDinosLoaded:") {
        let listings: Vec<PropValue> = (0..count_of(rest)).map(|_| tribute_dino_listing_value("")).collect();
        return net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientUploadedDinosLoaded", &[PropValue::Array(listings)]).is_ok();
    }
    if let Some(rest) = text.strip_prefix("ClientUploadedCharactersLoaded:") {
        let listings: Vec<PropValue> = (0..count_of(rest)).map(|_| tribute_character_listing_value(0)).collect();
        return net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientUploadedCharactersLoaded", &[PropValue::Bool(true), PropValue::Array(listings)]).is_ok();
    }
    if text.starts_with("ClientDownloadDinoRequestFinished:") {
        return net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientDownloadDinoRequestFinished", &[PropValue::Bool(crate::cdo_compiler::name_has_token(text, "success=true"))]).is_ok();
    }
    if text.starts_with("ClientOnArkTributeItemsAdded:") {
        return net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientFinishedLoadArkItems", &[PropValue::Object(guids.inventory_component)]).is_ok();
    }
    if text.starts_with("ClientNotifyPaintFinished") {
        return net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientNotifyPaintFinished", &[PropValue::Bool(crate::cdo_compiler::name_has_token(text, "finished: true"))]).is_ok();
    }
    if text.starts_with("ClientShowPaintingUI:") {
        return net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientShowPaintingUI", &[PropValue::Object(guids.character)]).is_ok();
    }
    if text.starts_with("PlayEmoteAnimation:") {
        let emote: u8 = text
            .split("emote_index:")
            .nth(1)
            .and_then(|s| s.trim_start().split(|c: char| !c.is_ascii_digit()).next())
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        return net.send_stock_client_rpc(connection_id, guids.character, "ShooterCharacter", "PlayEmoteAnimation", &[PropValue::Byte(emote)]).is_ok() || notify_text(net, connection_id, pc, text);
    }
    if let Some(rest) = text.strip_prefix("ClientMessage:") {
        return notify_text(net, connection_id, pc, rest);
    }
    if crate::cdo_compiler::name_has_token(text, "MultiUse") {
        // Stock `ClientDoMultiUse(ForObject Object, UseIndex Int)`.
        // Parse `ClientDoMultiUse:target=<world_idx>:use_index=<n>` so the client receives
        // the real target actor/component GUID and UseIndex instead of `(pc, 0)`.
        let target_idx: Option<u32> = text
            .split("target=")
            .nth(1)
            .and_then(|s| s.split(':').next())
            .and_then(|s| s.parse().ok());
        let use_index: i32 = text
            .split("use_index=")
            .nth(1)
            .and_then(|s| s.split(':').next())
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let target_guid = target_idx
            .and_then(|idx| {
                net.world_to_net_guid
                    .iter()
                    .find_map(|(wid, &g)| (wid.index == idx).then_some(g))
                    .or_else(|| {
                        net.inv_guid_to_world
                            .iter()
                            .find_map(|(&g, oid)| (oid.index == idx).then_some(g))
                    })
            })
            .unwrap_or(pc);
        return net
            .send_stock_client_rpc(
                connection_id,
                pc,
                "ShooterPlayerController",
                "ClientDoMultiUse",
                &[PropValue::Object(target_guid), PropValue::Int32(use_index)],
            )
            .is_ok()
            || notify_text(net, connection_id, pc, text);
    }
    if text.starts_with("LevelVisibilityUpdated ") {
        // Stock `ServerUpdateLevelVisibility` updates server-side sublevel tracking silently;
        // never spam the client HUD/chat feed with `ClientMessage`.
        return true;
    }
    notify_text(net, connection_id, pc, text)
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
            // Stage 88.58: real resolved slot (armor index, else hotbar
            // index; weapon-in-hand maps to hotbar slot 0 by stock layout).
            let (a, b) = split_item_id(*item_id);
            let slot = net
                .live
                .inventories
                .get(&connection_id)
                .and_then(|inv| {
                    inv.armor
                        .iter()
                        .position(|s| *s == Some(*item_id))
                        .or_else(|| inv.hotbar.iter().position(|s| *s == Some(*item_id)))
                })
                .unwrap_or(0) as i32;
            net.udp.net.send_net_add_item_to_slot(connection_id, char_guid, inv_guid, a, b, slot, true).is_ok()
        }
        InventoryClientEvent::HotbarChanged { slot, item_id } => match item_id {
            Some(id) => {
                let (a, b) = split_item_id(*id);
                net.udp.net.send_net_add_item_to_slot(connection_id, char_guid, inv_guid, a, b, *slot as i32, true).is_ok()
            }
            None => notify_text(net, connection_id, pc, "hotbar cleared"),
        },
        InventoryClientEvent::CraftQueueUpdated { entries } => {
            // Stock: ClientUpdateInventoryCraftQueue(forInventory Object, CraftQueueEntries Array).
            net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientUpdateInventoryCraftQueue", &[PropValue::Object(inv_guid), craft_queue_array(*entries)])
                .is_ok()
        }
        InventoryClientEvent::CraftCompleted { instant } => {
            let _ = instant;
            // Cleared queue: valid empty array (count 0, no elements to encode).
            net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientUpdateInventoryCraftQueue", &[PropValue::Object(inv_guid), PropValue::Array(Vec::new())])
                .is_ok()
        }
        InventoryClientEvent::FolderChanged { name } => {
            // Stock: ClientSendFolderData(forInventory Object, ServerCustomFolder Array).
            net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientSendFolderData", &[PropValue::Object(inv_guid), PropValue::Array(vec![custom_folder_value(name)])])
                .is_ok()
        }
        InventoryClientEvent::DroppedBagSpawned { item_count, .. } => notify_text(net, connection_id, pc, &format!("death bag: {item_count} items")),
        InventoryClientEvent::ItemGround { quantity, .. } => notify_text(net, connection_id, pc, &format!("item grounded x{quantity}")),
        InventoryClientEvent::ItemRepaired { id } => notify_text(net, connection_id, pc, &format!("item repaired {id}")),
        InventoryClientEvent::ItemUsed { id } => notify_text(net, connection_id, pc, &format!("item used {id}")),
        InventoryClientEvent::SkinChanged { id, skin } => notify_text(net, connection_id, pc, &format!("skin {id}: {}", skin.as_deref().unwrap_or("none"))),
        InventoryClientEvent::RemoteInventoryOpened => notify_text(net, connection_id, pc, "remote inventory opened"),
        InventoryClientEvent::RemoteInventoryClosed => notify_text(net, connection_id, pc, "remote inventory closed"),
        InventoryClientEvent::Transferred { item_id, quantity, to_remote } => {
            // Stage 88.58: refresh the destination inventory with real
            // add/qty emits (destination = remote container when
            // `to_remote`, else the player's own inventory actor).
            let _ = to_remote;
            let (a, b) = split_item_id(*item_id);
            let dest = net
                .live
                .inventories
                .get(&connection_id)
                .and_then(|inv| inv.find_item(*item_id).cloned())
                .and_then(|it| net.build_item_net_info(&it, None, sim_now))
                .map(|info| net.udp.net.send_client_add_actor_item(connection_id, pc, inv_guid, info, false, false).is_ok())
                .unwrap_or(false);
            dest || net.udp.net.send_client_update_item_quantity(connection_id, pc, inv_guid, a, b, *quantity as i32).is_ok()
        }
    }
}

fn emit_structure(net: &mut NetworkRuntime, connection_id: u32, pc: NetworkGuid, e: &StructureClientEvent) -> bool {
    match e {
        StructureClientEvent::Placed { structure_id } | StructureClientEvent::Demolished { structure_id, .. } => {
            // The updated links belong to surviving actors, never a one-element array of self.
            notify_text(net, connection_id, pc, &format!("structure {structure_id} placed/demolished"))
        }
        StructureClientEvent::PickedUp { structure_id } => notify_text(net, connection_id, pc, &format!("structure {structure_id} picked up")),
        StructureClientEvent::PinSet { structure_id } => notify_text(net, connection_id, pc, &format!("pin set on structure {structure_id}")),
        StructureClientEvent::LockToggled { structure_id, locked } => notify_text(net, connection_id, pc, &format!("structure {structure_id} locked={locked}")),
        StructureClientEvent::TurretConfigUpdated { structure_id } => notify_text(net, connection_id, pc, &format!("turret {structure_id} config updated")),
        StructureClientEvent::TurretWarning { structure_id, target_id, remaining_secs } => {
            notify_text(net, connection_id, pc, &format!("turret {structure_id} warning target={target_id:?} {remaining_secs:.1}s"))
        }
        StructureClientEvent::Renamed { structure_id, name } => notify_text(net, connection_id, pc, &format!("structure {structure_id} renamed to {name}")),
        StructureClientEvent::PinUnlocked { structure_id, player_id } => notify_text(net, connection_id, pc, &format!("structure {structure_id} unlocked by {player_id}")),
        StructureClientEvent::ActivationToggled { structure_id, active } => notify_text(net, connection_id, pc, &format!("structure {structure_id} activated={active}")),
        StructureClientEvent::BedSpawnAllowed { structure_id, player_id } => {
            let _ = (structure_id, player_id);
            // Stock: ClientShowSpawnUI(Delay Float).
            net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientShowSpawnUI", &[PropValue::Float(0.0)]).is_ok()
        }
        StructureClientEvent::FastTravelCompleted { player_id, from, to, .. } => {
            let _ = (player_id, from, to);
            net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientShowSpawnUI", &[PropValue::Float(0.0)]).is_ok()
        }
        StructureClientEvent::Rejected { structure_id, reason } => notify_text(net, connection_id, pc, &format!("structure {structure_id} rejected: {reason}")),
    }
}

fn emit_combat(net: &mut NetworkRuntime, connection_id: u32, guids: ark_server_net::server::PostJoinPlayerGuids, e: &CombatClientEvent) -> bool {
    // The owning connection receives the weapon RPCs and replicated ammo.
    // An inventory-backed reload spends ammo only at completion.
    if let Some(guid) = net.projectile_weapon(connection_id) {
        match e {
            CombatClientEvent::ReloadStarted { player, .. } if *player == u64::from(connection_id) =>
                return net.udp.net.send_client_rpc(connection_id, guid, "ClientStartReload", &[]).is_ok(),
            CombatClientEvent::ReloadCompleted { player, loaded_ammo } if *player == u64::from(connection_id) =>
                return net.udp.net.send_client_rpc(connection_id, guid, "ClientSetClipAmmo",
                    &[PropValue::Int32(*loaded_ammo as i32), PropValue::Bool(false)]).is_ok(),
            CombatClientEvent::AmmoUpdated { player, .. }
            | CombatClientEvent::WeaponFiredMulticast { player, .. }
            | CombatClientEvent::ProjectileSpawned { owner: player, .. } if *player == u64::from(connection_id) =>
                return true,
            _ => {}
        }
    }
    let pc = guids.player_controller;
    let char_guid = guids.character;
    let at = |net: &NetworkRuntime, id: u64| net.live.combat.players.get(&id).map(|s| s.combatant.position).unwrap_or(ark_gameplay::Vec3::ZERO);
    match e {
        // Stage 88.58: real multicast feedback (floating text at the event
        // position) instead of a chat-only drop on the originator.
        CombatClientEvent::WeaponFiredMulticast { player, weapon, pellets } => {
            let loc = at(net, *player);
            floating_text(net, connection_id, pc, loc, &format!("fired {weapon} x{pellets} by {player}"))
        }
        CombatClientEvent::ProjectileSpawned { id, owner, pos } => floating_text(net, connection_id, pc, *pos, &format!("projectile {id} by {owner}")),
        CombatClientEvent::ProjectileHit { id, target, damage } => {
            let loc = at(net, *target);
            floating_text(net, connection_id, pc, loc, &format!("projectile {id} hit {target} for {damage}"))
        }
        CombatClientEvent::Explosion { pos, damage, radius_cm } => floating_text(net, connection_id, pc, *pos, &format!("explosion {damage} r{radius_cm}")),
        CombatClientEvent::GrappleAttached { player, anchor, .. } => floating_text(net, connection_id, pc, *anchor, &format!("grapple attached by {player}")),
        CombatClientEvent::GrappleReeled { player, pos } => floating_text(net, connection_id, pc, *pos, &format!("grapple reeled by {player}")),
        CombatClientEvent::C4Detonated { charge_id, pos, .. } => floating_text(net, connection_id, pc, *pos, &format!("c4 {charge_id} detonated")),
        CombatClientEvent::HitNotify { damage, target, .. } => {
            // Stock: ClientAddFloatingDamageText(AtLocation Vector_NetQuantize, DamageAmount Int, FromTeamID Int).
            let loc = at(net, *target);
            net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientAddFloatingDamageText", &[pv_vec(loc), PropValue::Int32(*damage as i32), PropValue::Int32(0)])
                .is_ok()
        }
        CombatClientEvent::Died { player: _, tribe_log_entry } => {
            // Stock: ClientNotifyPlayerDeath(InstigatingPawn Object) +
            // ClientNotifyPlayerDeathReason(ReasonString Str).
            let death = net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientNotifyPlayerDeath", &[PropValue::Object(char_guid)]).is_ok();
            let reason = net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientNotifyPlayerDeathReason", &[PropValue::Str(tribe_log_entry.clone())]).is_ok();
            death && reason
        }
        CombatClientEvent::Respawned { player: _ } => {
            // Stock: ClientNotifyRespawned(NewPawn Object, IsFirstSpawn Bool).
            net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientNotifyRespawned", &[PropValue::Object(char_guid), PropValue::Bool(true)]).is_ok()
        }
        CombatClientEvent::LevelUpApplied { player: _, stat: _, new_level } => {
            // Stock: ClientNotifyLevelUp(forChar Object, NewLevel Int).
            net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientNotifyLevelUp", &[PropValue::Object(char_guid), PropValue::Int32(*new_level)]).is_ok()
        }
        CombatClientEvent::TurretFired { structure_id, target, damage, ammo_spent } => {
            let loc = at(net, *target);
            floating_text(net, connection_id, pc, loc, &format!("turret {structure_id} fired x{ammo_spent} at {target} for {damage:.0}"))
        }
        CombatClientEvent::AmmoUpdated { player, loaded_ammo, reserve_ammo } => {
            notify_text(net, connection_id, pc, &format!("ammo {player}: clip={loaded_ammo} reserve={reserve_ammo}"))
        }
        CombatClientEvent::BuffExpired { target, class } => notify_text(net, connection_id, pc, &format!("buff expired on {target}: {class}")),
        CombatClientEvent::KnockedOut { target, .. } => notify_text(net, connection_id, pc, &format!("knocked out {target}")),
        CombatClientEvent::WokeUp { target } => notify_text(net, connection_id, pc, &format!("woke up {target}")),
        CombatClientEvent::ReloadCompleted { player, loaded_ammo } => notify_text(net, connection_id, pc, &format!("reload complete {player} ammo={loaded_ammo}")),
        CombatClientEvent::ReloadStarted { player, .. } => notify_text(net, connection_id, pc, &format!("reload started {player}")),
        CombatClientEvent::C4Placed { player, charge_id, .. } => notify_text(net, connection_id, pc, &format!("c4 {charge_id} placed by {player}")),
        CombatClientEvent::StatusUpdated { player, health, max_health, .. } => notify_text(net, connection_id, pc, &format!("status {player} hp={health:.1}/{max_health:.1}")),
        CombatClientEvent::DeathBagSpawned { owner, bag } => notify_text(net, connection_id, pc, &format!("death bag for {owner}: {} items", bag.items.len())),
        CombatClientEvent::CorpseSpawned { owner } => notify_text(net, connection_id, pc, &format!("corpse of {owner}")),
        CombatClientEvent::ConsumableUsed { player, kind } => notify_text(net, connection_id, pc, &format!("consumable {kind:?} used by {player}")),
        CombatClientEvent::BuffApplied { target, kind } => notify_text(net, connection_id, pc, &format!("buff {kind:?} on {target}")),
        CombatClientEvent::Cleansed { target, removed } => notify_text(net, connection_id, pc, &format!("cleansed {target} ({removed} removed)")),
        CombatClientEvent::GrappleDetached { player } => notify_text(net, connection_id, pc, &format!("grapple detached {player}")),
        CombatClientEvent::ProjectileExpired { id } => notify_text(net, connection_id, pc, &format!("projectile {id} expired")),
        CombatClientEvent::FireRejected { player, reason } => notify_text(net, connection_id, pc, &format!("fire rejected {player}: {reason}")),
        CombatClientEvent::ReloadRejected { player, reason } => notify_text(net, connection_id, pc, &format!("reload rejected {player}: {reason}")),
        CombatClientEvent::BuffRejected { target, kind } => notify_text(net, connection_id, pc, &format!("buff rejected {kind:?} on {target}")),
        CombatClientEvent::LevelUpRejected { player, stat } => notify_text(net, connection_id, pc, &format!("level up rejected {player} stat={stat:?}")),
    }
}

fn emit_dino_cluster(net: &mut NetworkRuntime, connection_id: u32, guids: ark_server_net::server::PostJoinPlayerGuids, e: &DinoClusterClientEvent) -> bool {
    let pc = guids.player_controller;
    match e {
        DinoClusterClientEvent::Whistled { dino_id, kind } => notify_text(net, connection_id, pc, &format!("whistle {kind} dino {dino_id}")),
        DinoClusterClientEvent::OrderGroupSet { dino_id, group } => {
            // Stock on ShooterPlayerState: ClientRefreshDinoOrderGroup
            // (groupIndex Int32, groupData FDinoOrderGroup, UseCurrentlySelectedGroup Int32).
            let dino_entry = PropValue::Struct(vec![
                PropValue::Int32(*dino_id as i32),
                PropValue::Int32(0),
                PropValue::Str(format!("Dino {dino_id}")),
            ]);
            let group_data = PropValue::Struct(vec![
                PropValue::Str(format!("Group {group}")), // DinoOrderGroupName
                PropValue::Array(Vec::new()),             // DinoOrderClasses
                PropValue::Array(vec![dino_entry]),       // DinoOrderIDs
            ]);
            net.send_stock_client_rpc(
                connection_id,
                guids.player_state,
                "ShooterPlayerState",
                "ClientRefreshDinoOrderGroup",
                &[PropValue::Int32(i32::from(*group)), group_data, PropValue::Int32(0)],
            )
            .is_ok()
        }
        DinoClusterClientEvent::Renamed { dino_id, name } => notify_text(net, connection_id, pc, &format!("dino {dino_id} renamed to {name}")),
        DinoClusterClientEvent::Claimed { dino_id, player_id, .. } => notify_text(net, connection_id, pc, &format!("dino {dino_id} claimed by {player_id}")),
        DinoClusterClientEvent::Unclaimed { dino_id } => notify_text(net, connection_id, pc, &format!("dino {dino_id} unclaimed")),
        DinoClusterClientEvent::Neutered { dino_id, neutered } => notify_text(net, connection_id, pc, &format!("dino {dino_id} neutered={neutered}")),
        DinoClusterClientEvent::MatingToggled { dino_id, enabled } => notify_text(net, connection_id, pc, &format!("dino {dino_id} mating={enabled}")),
        DinoClusterClientEvent::Imprinted { dino_id, quality } => notify_text(net, connection_id, pc, &format!("dino {dino_id} imprint={quality:.2}")),
        DinoClusterClientEvent::CryopodCaptured { pod_id, dropped_saddle } => notify_text(net, connection_id, pc, &format!("cryopod {pod_id} captured saddle={dropped_saddle}")),
        DinoClusterClientEvent::CryopodReleased { pod_id, dino_id, .. } => notify_text(net, connection_id, pc, &format!("cryopod {pod_id} released dino {dino_id}")),
        DinoClusterClientEvent::UploadedDino { key } => {
            let _ = key;
            // Stock: ClientUploadDino(DownloadedDino Object).
            net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientUploadDino", &[PropValue::Object(guids.character)]).is_ok()
        }
        DinoClusterClientEvent::UploadedDinosListing { keys } => {
            // Stock: ClientUploadedDinosLoaded(UploadedDinosDataListings Array).
            let listings: Vec<PropValue> = keys.iter().map(|k| tribute_dino_listing_value(k)).collect();
            net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientUploadedDinosLoaded", &[PropValue::Array(listings)]).is_ok()
        }
        DinoClusterClientEvent::UploadedCharactersListing { player_ids } => {
            // Stock: ClientUploadedCharactersLoaded(Success Bool, Listings Array).
            let listings: Vec<PropValue> = player_ids.iter().map(|id| tribute_character_listing_value(*id)).collect();
            net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientUploadedCharactersLoaded", &[PropValue::Bool(true), PropValue::Array(listings)]).is_ok()
        }
        DinoClusterClientEvent::DownloadedDino { key, .. } => {
            let _ = key;
            // Stock: ClientDownloadDinoRequestFinished(Success Bool).
            net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientDownloadDinoRequestFinished", &[PropValue::Bool(true)]).is_ok()
        }
        DinoClusterClientEvent::ArkTributeLimits { no_tribute_downloads, allow_element_transfer } => {
            // Stock: ClientSetArkTributeLimits(LimitItems/LimitDinos/
            // LimitCharacters Bool, MaxItems/MaxDinos/MaxCharacters Int).
            let blocked = *no_tribute_downloads;
            let cap = |_allowed: bool| if blocked { 0 } else { 50 };
            let _ = allow_element_transfer;
            net.send_stock_client_rpc(
                connection_id,
                pc,
                "ShooterPlayerController",
                "ClientSetArkTributeLimits",
                &[
                    PropValue::Bool(blocked),
                    PropValue::Bool(blocked),
                    PropValue::Bool(blocked),
                    PropValue::Int32(cap(blocked)),
                    PropValue::Int32(cap(blocked)),
                    PropValue::Int32(cap(blocked)),
                ],
            )
            .is_ok()
        }
        DinoClusterClientEvent::BossTeleportStarted { .. } => notify_text(net, connection_id, pc, "boss teleport started"),
        DinoClusterClientEvent::UploadedSurvivor { player_id } => notify_text(net, connection_id, pc, &format!("survivor {player_id} uploaded")),
        DinoClusterClientEvent::UploadedItem { player_id, item_class } => notify_text(net, connection_id, pc, &format!("item {item_class} uploaded for {player_id}")),
        DinoClusterClientEvent::DownloadedSurvivor { player_id, bytes } => notify_text(net, connection_id, pc, &format!("survivor {player_id} downloaded ({bytes} bytes)")),
        DinoClusterClientEvent::DownloadedItems { player_id, count } => notify_text(net, connection_id, pc, &format!("{count} items downloaded for {player_id}")),
        DinoClusterClientEvent::TransferredPlayerDownloaded { player_id } => notify_text(net, connection_id, pc, &format!("transferred player {player_id} downloaded")),
        DinoClusterClientEvent::EggLaid { species } => notify_text(net, connection_id, pc, &format!("egg laid: {species}")),
        DinoClusterClientEvent::EggHatched { dino_id, species } => notify_text(net, connection_id, pc, &format!("egg hatched: {species} #{dino_id}")),
        DinoClusterClientEvent::GestationStarted { species, duration_secs } => {
            notify_text(net, connection_id, pc, &format!("gestation started: {species} ({duration_secs:.0}s)"))
        }
        DinoClusterClientEvent::BabyBorn { dino_id, species } => notify_text(net, connection_id, pc, &format!("baby born: {species} #{dino_id}")),
        DinoClusterClientEvent::BabyGrown { dino_id } => notify_text(net, connection_id, pc, &format!("dino #{dino_id} grown")),
        DinoClusterClientEvent::Rejected { .. } => false,
    }
}

/// Stage 150-B unified tick constants.
///
/// Damage resolved per unit of turret ammo through the audited
/// [`ark_gameplay::combat_full::Combatant::apply_hit`] pipeline (armor, bone,
/// torpor all apply); Heavy turrets spend 4 ammo/shot so they hit 4x harder.
pub const TURRET_DAMAGE_PER_AMMO: f32 = 15.0;
/// 1 Hz cadence for grid solves, spoilage, breeding, and decay.
pub const SLOW_TICK_SECS: f32 = 1.0;
/// Base crop growth period the water network advances against.
pub const CROP_GROWTH_SECS: f32 = 3_600.0;
const WATER_LINK_RADIUS_CM: f32 = 700.0;
const GREENHOUSE_RADIUS_CM: f32 = 1_500.0;

fn push_tick_event(out: &mut Vec<OutboundClientEvent>, live: &mut LiveDispatchers, tag: u32, ev: OutboundClientEvent) {
    live.outbound.push_back((tag, ev.clone()));
    out.push(ev);
}

fn inv_snapshot(inv: &FullInventory) -> HashMap<u64, (String, u32)> {
    inv.inv
        .items
        .iter()
        .chain(inv.inv.equipped.iter())
        .map(|i| (i.id, (i.class_name.clone(), i.quantity)))
        .collect()
}

/// Typed deltas between a pre-tick snapshot and the post-tick inventory:
/// appeared stacks -> `ItemAdded`, vanished stacks -> `ItemRemoved`,
/// quantity changes (spoilage decrements, merges) -> `ItemQuantityUpdated`.
fn inv_diff_events(before: &HashMap<u64, (String, u32)>, inv: &FullInventory) -> Vec<InventoryClientEvent> {
    let after = inv_snapshot(inv);
    let mut ids: Vec<u64> = before.keys().chain(after.keys()).copied().collect();
    ids.sort_unstable();
    ids.dedup();
    let mut evs = Vec::new();
    for id in ids {
        match (before.get(&id), after.get(&id)) {
            (None, Some((class, qty))) => evs.push(InventoryClientEvent::ItemAdded {
                id,
                class: class.clone(),
                quantity: *qty,
            }),
            (Some(_), None) => evs.push(InventoryClientEvent::ItemRemoved { id }),
            (Some((_, q0)), Some((_, q1))) if q0 != q1 => {
                evs.push(InventoryClientEvent::ItemQuantityUpdated { id, quantity: *q1 })
            }
            _ => {}
        }
    }
    evs
}

/// Stage 150-B one-line runtime entry: builds real live turret targets from
/// the combat registry + tracked dinos (dead and origin-unknown excluded,
/// same-team/range/targeting filtering stays inside `Turret::tick`) and runs
/// [`LiveDispatchers::tick_all_subsystems`] (wired into `runtime.rs`'s live
/// tick loop).
pub fn tick_live_subsystems(
    live: &mut LiveDispatchers,
    world: &mut World,
    dt_secs: f32,
    world_time_secs: f64,
) -> Vec<OutboundClientEvent> {
    let mut targets: Vec<TurretTarget> = Vec::new();
    for (id, state) in live.combat.players.iter() {
        if state.combatant.dead {
            continue;
        }
        let team = live.tribes.tribe_of(*id).unwrap_or(0);
        targets.push(TurretTarget::new(
            *id,
            ark_gameplay::structures_full::TargetCategory::PlayerOnFoot,
            team,
            state.combatant.position,
            true,
        ));
    }
    for dino in live.dinos.dinos.iter() {
        if dino.location == [0.0; 3] {
            continue;
        }
        let (category, team) = if dino.tamed {
            (
                ark_gameplay::structures_full::TargetCategory::TamedDino,
                i32::try_from(dino.tribe_id).unwrap_or(0),
            )
        } else {
            (ark_gameplay::structures_full::TargetCategory::WildDino, 0)
        };
        targets.push(TurretTarget::new(
            DINO_COMBATANT_ID_OFFSET + dino.id,
            category,
            team,
            ark_gameplay::Vec3::new(dino.location[0], dino.location[1], dino.location[2]),
            true,
        ));
    }
    live.tick_all_subsystems(world, dt_secs, world_time_secs, &targets)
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
fn set_f64(world: &mut World, id: ObjectId, name: &str, value: f64) -> bool {
    let n = world.names_mut().intern(name);
    let ty = world.names_mut().intern("DoubleProperty");
    world.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size: 8, index: 0, tag: ue_archive::tagged::Tag::None, value: value.to_le_bytes().to_vec() })
}
fn set_u64(world: &mut World, id: ObjectId, name: &str, value: u64) -> bool {
    let n = world.names_mut().intern(name);
    let ty = world.names_mut().intern("UInt64Property");
    world.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size: 8, index: 0, tag: ue_archive::tagged::Tag::None, value: value.to_le_bytes().to_vec() })
}
fn set_indexed_u8(world: &mut World, id: ObjectId, name: &str, index: i32, value: u8) -> bool {
    let n = world.names_mut().intern(name);
    let ty = world.names_mut().intern("ByteProperty");
    // ByteProperty carries an enum-name tag in the tagged format (the parser
    // always reads one); writing Tag::None corrupts the stream for every
    // following property. Preserve the existing property's tag/size when
    // present, else tag with the `None` name and a 1-byte payload.
    let existing = world
        .objects()
        .find_property(id, world.names(), name, index)
        .map(|p| (p.tag, (p.val_len as i32).max(1)));
    let (tag, size) = match existing {
        Some((t @ ue_archive::tagged::Tag::Byte(_), sz)) => (t, sz),
        Some((_, sz)) => (ue_archive::tagged::Tag::Byte(world.names_mut().none_ref_mut()), sz),
        None => (ue_archive::tagged::Tag::Byte(world.names_mut().none_ref_mut()), 1),
    };
    let mut bytes = vec![0u8; size as usize];
    bytes[0] = value;
    world.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size, index, tag, value: bytes })
}
fn set_u8(world: &mut World, id: ObjectId, name: &str, value: u8) -> bool {
    set_indexed_u8(world, id, name, 0, value)
}

/// Saved `PlantedCrop` class reference (4-byte save-index class prop) resolved
/// to its class name; `None` when absent/unresolvable (container seed
/// detection is the fallback).
fn planted_crop_class(world: &World, oid: ObjectId) -> Option<String> {
    let p = world.objects().find_property(oid, world.names(), "PlantedCrop", 0)?;
    let b = world.objects().property_bytes(&p);
    if b.len() != 4 {
        return None;
    }
    let idx = i32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    let cid = world.objects().resolve_save_index(idx)?;
    let cls = world.objects().class_of(cid)?;
    Some(world.names().resolve(cls))
}

/// Seed-item crop facts from the CDO registry; generic fallbacks when no
/// cooked content is mounted (exact per-seed BP values then unavailable).
fn crop_seed_params(
    cdos: &crate::cdo_compiler::CdoRegistry,
    _name_has_token: &dyn Fn(&str, &str) -> bool,
    seed_class: &str,
) -> Option<CropSeedParams> {
    if seed_class.is_empty() {
        return None;
    }
    let item = cdos.compile_item_or_fallback(seed_class);
    let thresholds = item.crop_phase_thresholds.clone().filter(|t| t.len() >= 4).unwrap_or_else(|| {
        vec![900.0, 1_800.0, 2_700.0, 900.0]
    });
    let fruit_items = item
        .crop_phase_items
        .as_ref()
        .and_then(|phases| phases.get(3).cloned())
        .unwrap_or_default();
    Some(CropSeedParams {
        phase_thresholds: thresholds,
        growing_fertilizer_consumption_rate: item.crop_growing_fertilizer_consumption_rate.unwrap_or(1.0),
        max_fruit_fertilizer_consumption_rate: item.crop_max_fruit_fertilizer_consumption_rate.unwrap_or(1.0),
        growing_water_consumption_rate: item.crop_growing_water_consumption_rate.unwrap_or(1.0),
        max_fruit_water_consumption_rate: item.crop_max_fruit_water_consumption_rate.unwrap_or(1.0),
        max_fruits: item.crop_max_fruits.unwrap_or(3),
        no_fertilizer_or_water_cache_reduction_rate: item
            .crop_no_fertilizer_or_water_cache_reduction_rate
            .unwrap_or(1.0),
        fruit_items,
    })
}
fn set_indexed_f32(world: &mut World, id: ObjectId, name: &str, index: i32, value: f32) -> bool {
    let n = world.names_mut().intern(name);
    let ty = world.names_mut().intern("FloatProperty");
    world.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size: 4, index, tag: ue_archive::tagged::Tag::None, value: value.to_le_bytes().to_vec() })
}
fn set_obj_ref(world: &mut World, id: ObjectId, name: &str, target: ObjectId) -> bool {
    let n = world.names_mut().intern(name);
    let ty = world.names_mut().intern("ObjectProperty");
    world.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size: 4, index: 0, tag: ue_archive::tagged::Tag::None, value: (target.index as i32).to_le_bytes().to_vec() })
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

fn set_indexed_u32(world: &mut World, id: ObjectId, name: &str, index: i32, value: u32) -> bool {
    let n = world.names_mut().intern(name);
    let ty = world.names_mut().intern("UInt32Property");
    world.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size: 4, index, tag: ue_archive::tagged::Tag::None, value: value.to_le_bytes().to_vec() })
}

fn set_indexed_int16(world: &mut World, id: ObjectId, name: &str, index: i32, value: u16) -> bool {
    let n = world.names_mut().intern(name);
    let ty = world.names_mut().intern("IntProperty");
    world.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size: 2, index, tag: ue_archive::tagged::Tag::None, value: value.to_le_bytes().to_vec() })
}

/// Writes the stock `ItemId` (`FItemNetID{ItemID1,ItemID2}`) struct property
/// onto a freshly spawned item object so re-hydration recovers the exact
/// live item id (existing objects keep their saved `ItemId` untouched).
fn set_item_net_id(world: &mut World, oid: ObjectId, item_id: u64) {
    let (id1, id2) = crate::net_bridge::split_item_id(item_id);
    let item_id_name = world.names_mut().intern("ItemId");
    let struct_ty = world.names_mut().intern("StructProperty");
    let net_id_ty = world.names_mut().intern("ItemNetID");
    let id1_name = world.names_mut().intern("ItemID1");
    let id2_name = world.names_mut().intern("ItemID2");
    let u32_ty = world.names_mut().intern("UInt32Property");
    let none_ref = world.names_mut().none_ref_mut();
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
    world.objects_mut().set_property(
        oid,
        ue_archive::tagged::Property { name: item_id_name, ty: struct_ty, size, index: 0, tag: ue_archive::tagged::Tag::Struct(net_id_ty), value: bytes },
    );
}

pub(crate) fn write_weapon_clip(world: &mut World, oid: ObjectId, item: &PrimalItem) {
    if world.objects().get_u32(oid, world.names(), "WeaponClipAmmo").unwrap_or(0) != item.weapon_clip_ammo {
        set_u32(world, oid, "WeaponClipAmmo", item.weapon_clip_ammo);
    }
}

/// Writes every stock item property a live mutation can touch onto `oid`:
/// quantity, sanitized durability, rating, stat rolls, quality index,
/// blueprint flag, custom name, non-default creation time, equipped flag,
/// hotbar slot, and the `OwnerInventory` object ref (+ `Outer`) link to
/// `owner_inv` when given.
#[allow(clippy::too_many_arguments)]
fn write_item_props(world: &mut World, oid: ObjectId, item: &PrimalItem, slot: Option<i32>, equipped: bool, owner_inv: Option<ObjectId>, write_net_id: bool) {
    set_u32(world, oid, "ItemQuantity", item.quantity.max(1));
    write_weapon_clip(world, oid, item);
    // Presence of ItemDurability marks the stack as durable on reload.
    // Zero is meaningful for broken equipment and absent for resources.
    if item.uses_durability {
        set_f32(world, oid, "ItemDurability", sanitized_durability(item.durability));
    }
    if item.rating.is_finite() && item.rating != 0.0 {
        set_f32(world, oid, "ItemRating", item.rating.max(0.0));
    }
    for (si, v) in item.stat_values.iter().enumerate() {
        if *v != 0 {
            set_indexed_int16(world, oid, "ItemStatValues", si as i32, *v);
        }
    }
    if let Some(q) = item.quality_index {
        set_indexed_u32(world, oid, "ItemQualityIndex", 0, u32::from(q));
    }
    set_bool(world, oid, "bIsBlueprint", item.is_blueprint);
    if world.objects().get_i32(oid, world.names(), "CustomItemID").unwrap_or(0) != item.custom_item_id {
        set_i32(world, oid, "CustomItemID", item.custom_item_id);
    }
    if !item.custom_name.is_empty() {
        set_str(world, oid, "CustomItemName", &item.custom_name.clone());
    }
    // Preserve a non-default saved CreationTime; 0.0 is the stock delta-save
    // default, so omitted on zero/absent exactly as stock writes it.
    if let Some(ct) = item.creation_time.filter(|v| v.is_finite() && *v != 0.0) {
        set_f64(world, oid, "CreationTime", ct);
    }
    set_bool(world, oid, "bEquippedItem", equipped);
    if let Some(slot) = slot {
        set_i32(world, oid, "SlotIndex", slot);
    }
    if let Some(parent) = owner_inv {
        let _ = world.objects_mut().set_outer(oid, parent);
        set_obj_ref(world, oid, "OwnerInventory", parent);
    }
    if write_net_id {
        set_item_net_id(world, oid, item.id);
    }
}

fn flush_inventory(
    world: &mut World,
    live: &mut LiveDispatchers,
    inv_oid: Option<ObjectId>,
    baseline: &InventoryBaseline,
    inv: &FullInventory,
    live_elsewhere: &HashSet<u64>,
    report: &mut FlushReport,
) {
    let current = InventoryBaseline::capture(inv);
    let links = inventory_links::Changes::departures(live, baseline, &current);
    // Removed / changed / new items. An item that vanished from THIS
    // inventory but is still live in another (player/container/dino) was
    // transferred, not consumed: never destroy it here — the target
    // inventory's pass below re-parents the same world object (preserving
    // its exact saved ItemNetID/rating/stats) instead of destroying and
    // respawning a lossy copy.
    let mut removed: Vec<u64> = baseline.items.keys().filter(|id| !current.items.contains_key(*id)).copied().collect();
    removed.sort_unstable();
    for id in removed {
        if live_elsewhere.contains(&id) {
            continue;
        }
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
        let Some(cur) = current.items.get(&id).cloned() else { continue };
        let before = baseline.items.get(&id);
        let slot_now = current.hotbar.iter().position(|s| *s == Some(id)).map(|s| s as i32);
        let slot_changed = baseline.hotbar.iter().position(|s| *s == Some(id)).map(|s| s as i32) != slot_now;
        let equipped_now = current.equipped.contains(&id);
        let equipped_changed = baseline.equipped.contains(&id) != equipped_now;
        let known_oid = live.item_world_ids.get(&id).copied().filter(|oid| world.objects().is_active(*oid));
        // Transferred-in item: its world object still points at the source
        // inventory (Outer and/or OwnerInventory ref) — re-parent it here.
        let owner_moved = known_oid.is_some_and(|oid| inv_oid.is_some_and(|target| owner_inventory_of(world, oid).is_some_and(|cur_owner| cur_owner != target)));
        if before == Some(&cur) && !slot_changed && !equipped_changed && !owner_moved {
            continue;
        }
        let Some(item) = inv.find_item(id).cloned() else { continue };
        match known_oid {
            Some(oid) => {
                write_item_props(world, oid, &item, slot_now, equipped_now, inv_oid, false);
                report.items_updated += 1;
            }
            None if inv_oid.is_some_and(|o| world.objects().is_active(o)) => {
                let spawn_loc = inv_oid.and_then(|o| world.objects().location_of(o)).unwrap_or([0.0; 6]);
                let oid = world.spawn_actor(&item.class_name, spawn_loc);
                write_item_props(world, oid, &item, slot_now, equipped_now, inv_oid, true);
                live.item_world_ids.insert(id, oid);
                report.items_spawned += 1;
            }
            None => {}
        }
    }
    if let Some(owner) = inv_oid {
        links.apply(world, live, owner, inv, baseline);
    }
}

mod flush;
pub use flush::*;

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


mod tick;
#[cfg(test)]
mod tests;
