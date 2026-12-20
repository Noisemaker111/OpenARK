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
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InventoryBaseline {
    pub items: HashMap<u64, (String, u32, f32, f32, [u16; 8], Option<u8>, bool, String, Option<f64>, i32, u32)>,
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
    hydrate_live_dispatchers_from_world_with_rules(
        world,
        profiles,
        tribe_files,
        base_tribes,
        live,
        &ark_gameplay::ServerRules::default(),
    )
}

/// [`hydrate_live_dispatchers_from_world`] with the save's ini-derived
/// [`ark_gameplay::ServerRules`] (breeding/crop multipliers). The live runtime
/// uses this so rates come from the actual `Game.ini`, never hardcoded.
pub fn hydrate_live_dispatchers_from_world_with_rules(
    world: &World,
    profiles: &HashMap<String, ArkProfile>,
    tribe_files: &HashMap<i32, ArkTribe>,
    base_tribes: &TribeRegistry,
    live: &mut LiveDispatchers,
    rules: &ark_gameplay::ServerRules,
) -> LiveHydrationReport {
    let mut report = LiveHydrationReport::default();
    let world_time = world.clock().world_time_seconds();
    // Breeding/farming ini multipliers from the save's own ini config.
    live.structures.crop_growth_speed_multiplier = rules.crop_growth_speed_multiplier;
    live.structures.crop_decay_speed_multiplier = rules.crop_decay_speed_multiplier;
    live.dinos.apply_breeding_multipliers(ark_gameplay::dinos_breeding_cluster::BreedingMultipliers {
        mating_speed_multiplier: rules.mating_speed_multiplier,
        mating_interval_multiplier: rules.mating_interval_multiplier,
        egg_hatch_speed_multiplier: rules.egg_hatch_speed_multiplier,
        baby_mature_speed_multiplier: rules.baby_mature_speed_multiplier,
        baby_cuddle_interval_multiplier: rules.baby_cuddle_interval_multiplier,
        baby_imprint_amount_multiplier: rules.baby_imprint_amount_multiplier,
        baby_cuddle_grace_period_multiplier: rules.baby_cuddle_grace_period_multiplier,
        baby_cuddle_lose_imprint_quality_speed_multiplier: rules.baby_cuddle_lose_imprint_quality_speed_multiplier,
        baby_imprinting_stat_scale_multiplier: rules.baby_imprinting_stat_scale_multiplier,
        allow_anyone_baby_imprint_cuddle: rules.allow_anyone_baby_imprint_cuddle,
        ..Default::default()
    });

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
    live.structures.bed_ids.clear();
    live.structures.box_names.clear();
    live.structures.bed_world_time = world_time;
    live.structures.power_network = PowerNetwork::default();
    live.structures.generator_fuel_stacks.clear();
    live.structures.baseline_fuel.clear();
    live.structures.powered_structures.clear();
    live.structures.mark_grid_dirty();
    live.structures.activated.clear();
    live.structure_locked.clear();
    live.dinos.dinos.clear();
    live.dino_world_ids.clear();
    live.container_inventories.clear();
    live.baseline_containers.clear();
    live.item_world_ids.clear();

    let ids: Vec<ObjectId> = world.objects().iter_ids().collect();
    let (structure_ids, aliases) = structure_ids(world, &ids);
    live.structures.save_aliases.clear();
    for &alias in aliases.keys() {
        live.structures.save_aliases.entry(structure_ids[&alias]).or_default().push(alias);
    }
    // Status components by outer (dino -> status) for level/imprint reads.
    let mut status_by_outer: HashMap<ObjectId, ObjectId> = HashMap::new();
    for &id in &ids {
        if !world.objects().is_active(id) {
            continue;
        }
        let Some(cls) = world.objects().class_of(id) else { continue };
        let class_name = world.names().resolve(cls);
        if crate::cdo_compiler::is_status_component_class_name(&class_name)
            && let Some(outer) = world.objects().outer_of(id)
        {
            status_by_outer.insert(outer, id);
        }
    }
    // Stage 149-D: stock saves may reference the status component only via the
    // dino's `MyCharacterStatusComponent` object-ref (no Outer); resolve those
    // too so level/XP/stat hydration never falls back to species defaults.
    for &id in &ids {
        if !world.objects().is_active(id) || status_by_outer.contains_key(&id) {
            continue;
        }
        if let Some((status_id, _, _)) = crate::net_bridge::find_actor_status_subobject(world, id) {
            status_by_outer.insert(id, status_id);
        }
    }

    let mut loose_items: Vec<(ObjectId, PrimalItem, Option<ObjectId>)> = Vec::new();
    let cdos = crate::cdo_compiler::CdoRegistry::from_registered();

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

        // Transient supply/artifact/orbital crates and wild bee hives classify as
        // `ObjectKind::Structure` yet must never hydrate as permanent structures
        // (stock C++ never saves wild `BeeHive_C`/`Bee_Queen_Character_BP_C`/crates).
        if crate::cdo_compiler::is_transient_crate_or_bee_class(&class_name) {
            continue;
        }

        if kind == ObjectKind::Inventory || crate::cdo_compiler::is_inventory_class_name(&class_name) {
            let preset = crate::cdo_compiler::container_spoil_preset(&class_name);
            live.container_inventories.insert(id, FullInventory::new(300, 10_000.0, preset));
            report.container_inventories += 1;
            continue;
        }

        if kind == ObjectKind::Structure || is_structure_class(&lower) {
            if aliases.contains_key(&id) { continue; }
            let Some(&sid) = structure_ids.get(&id) else { continue };
            let team = world.objects().get_i32(id, world.names(), "TargetingTeam").unwrap_or(0);
            let hp = world.objects().get_f32(id, world.names(), "Health").unwrap_or(10_000.0);
            let max_hp = world.objects().get_f32(id, world.names(), "MaxHealth").unwrap_or(hp.max(10_000.0));
            let placer = world
                .objects()
                .get_u32(id, world.names(), "OriginalPlacerPlayerID")
                .map(u64::from)
                .unwrap_or(0);
            let sfacts = cdos.compile_structure_or_fallback(&class_name);
            let is_foundation = sfacts.is_foundation();
            let mut st = Structure::new(sid, class_name.clone(), sfacts.structure_material, ark_gameplay::Vec3::new(loc[0], loc[1], loc[2]), team, placer, max_hp, is_foundation, world_time);
            st.linked_structures = saved_structure_links(world, id, &structure_ids);
            st.health = hp;
            st.rotation = ark_gameplay::Rotator::new(loc6[3], loc6[4], loc6[5]);
            if let Some(owner) = world.objects().get_str(id, world.names(), "OwnerName") {
                st.owner_name = owner;
            }
            st.pin_code = structure_state::saved_pin(world, id);
            st.force_personal_ownership = world.objects().get_bool(id, world.names(), "bForcePersonalStructureOwnership").unwrap_or(false);
            st.use_tribe_group_rank = world.objects().get_bool(id, world.names(), "bUseTribeGroupStructureRank").unwrap_or(false);
            st.tribe_group_structure_rank = indexed_u8(world, id, "TribeGroupStructureRank", 0).unwrap_or(0);
            if let Some(snapped) = world.objects().get_bool(id, world.names(), "bWasPlacementSnapped") {
                st.was_placement_snapped = snapped;
            }
            let locked = world.objects().get_bool(id, world.names(), "bIsLocked").unwrap_or(sfacts.locked_by_default);
            live.structure_locked.insert(sid, locked);
            let is_generator = sfacts.is_electrical_generator
                || sfacts.kind == crate::cdo_compiler::StructureClassKind::ElectricalGenerator;
            let activated = world.objects().get_bool(id, world.names(), "bContainerActivated")
                .unwrap_or_else(|| is_generator && crate::net_bridge::find_actor_inventory_subobject(world, id).is_none());
            live.structures.activated.insert(sid, activated);
            if let Some(kind_t) = sfacts.turret_kind() {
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
            let box_name = world.objects().get_str(id, world.names(), "BoxName");
            if (sfacts.has_inventory() || box_name.is_some()) && sfacts.bed_kind().is_none() {
                live.structures.box_names.insert(sid, box_name.unwrap_or_default());
            }
            if let Some(kind_b) = sfacts.bed_kind() {
                let owner = world.objects().get_u32(id, world.names(), "LinkedPlayerID").map(u64::from).unwrap_or(placer);
                let mut b = Bed::new(kind_b, team, owner);
                b.name = world.objects().get_str(id, world.names(), "BedName").unwrap_or_default();
                b.next_allowed_use_time = get_f64(world, id, "NextAllowedUseTime").unwrap_or_default();
                if let Some(point) = world.objects().get_i32(id, world.names(), "BedID") {
                    live.structures.bed_ids.insert(sid, point);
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
            let team = world.objects().get_i32(id, world.names(), "TargetingTeam").unwrap_or(0);
            let tamed_stamp = world.objects().get_f32(id, world.names(), "TamedTimeStamp").unwrap_or(0.0);
            let tamed = team >= TAMED_TEAM_BASE || tamed_stamp > 0.0;
            // Wild dinos (incl. wild babies such as Kairukus with BabyAge < 1.0)
            // are never hydrated/tracked/flushed as tamed records — flush must
            // leave their saved properties byte-identical. They still count in
            // the hydration telemetry's seen-dino total.
            if !tamed {
                report.dinos += 1;
                continue;
            }
            let dino_id = u64::from(id.index.saturating_add(1)).max(1);
            let mut rec = DinoRecord::new(dino_id, class_name.clone(), Sex::Female);
            // Exact world transform from `.ark` (Stage 88.48): `loc6` is
            // `[x, y, z, pitch, yaw, roll]`, matching `location_of`.
            rec.location = [loc6[0], loc6[1], loc6[2]];
            rec.rotation = [loc6[3], loc6[4], loc6[5]];
            rec.tamed = tamed;
            rec.tribe_id = if tamed { (team - TAMED_TEAM_BASE).max(0) as u64 } else { 0 };
            rec.owner_player_id = world.objects().get_u32(id, world.names(), "TamerPlayerID").map(u64::from).unwrap_or(0);
            rec.name = world.objects().get_str(id, world.names(), "TamedName").unwrap_or_default();
            rec.imprint_quality = world.objects().get_f32(id, world.names(), "DinoImprintingQuality").unwrap_or(0.0);
            rec.baby_age = world.objects().get_f32(id, world.names(), "BabyAge").unwrap_or(1.0);
            rec.is_baby = world.objects().get_bool(id, world.names(), "bIsBaby").unwrap_or(rec.baby_age < 1.0);
            // Stock property names are bEnableTamedMating/bEnableTamedWandering
            // (APrimalDinoCharacter fields); legacy saves may carry the short
            // spellings, so accept both, stock first.
            rec.enable_mating = world.objects().get_bool(id, world.names(), "bEnableTamedMating")
                .or_else(|| world.objects().get_bool(id, world.names(), "bEnableMating"))
                .unwrap_or(false);
            rec.enable_wandering = world.objects().get_bool(id, world.names(), "bEnableTamedWandering")
                .or_else(|| world.objects().get_bool(id, world.names(), "bEnableWandering"))
                .unwrap_or(false);
            rec.neutered = world.objects().get_bool(id, world.names(), "bIsNeutered").unwrap_or(false);
            rec.prevent_mating = world.objects().get_bool(id, world.names(), "bPreventMating").unwrap_or(false);
            rec.egg_boosted = world.objects().get_bool(id, world.names(), "bEggBoosted").unwrap_or(false);
            rec.has_rider = world.objects().get_bool(id, world.names(), "bHasRider").unwrap_or(false);
            rec.mating_progress = world.objects().get_f32(id, world.names(), "MatingProgress").unwrap_or(0.0);
            rec.next_allowed_mating_time = get_f64(world, id, "NextAllowedMatingTime").unwrap_or(0.0);
            rec.imprint_player_id = get_u64(world, id, "ImprinterPlayerDataID").unwrap_or(0);
            rec.next_cuddle_time = get_f64(world, id, "BabyNextCuddleTime").unwrap_or(0.0);
            rec.cuddle_type = world.objects().get_i8(id, world.names(), "BabyCuddleType").map(|v| v as u8).unwrap_or(0);
            rec.cuddle_food = world.objects().get_str(id, world.names(), "BabyCuddleFood").filter(|s| !s.is_empty());
            for i in 0..6 {
                if let Some(c) = indexed_u8(world, id, "ColorSetIndices", i as i32) {
                    rec.colors[i] = c;
                }
            }
            rec.mutations_female = world.objects().get_i32(id, world.names(), "RandomMutationsFemale").unwrap_or(0);
            rec.mutations_male = world.objects().get_i32(id, world.names(), "RandomMutationsMale").unwrap_or(0);
            // Gestation state on the female (`ServerUpdateGestation` props).
            rec.gestation_progress = world.objects().get_f32(id, world.names(), "BabyGestationProgress").unwrap_or(0.0);
            for i in 0..STAT_COUNT {
                if let Some(v) = indexed_u8(world, id, "GestationEggNumberOfLevelUpPointsApplied", i as i32) {
                    rec.gestation_wild_points[i] = u32::from(v);
                }
            }
            for i in 0..6 {
                if let Some(c) = indexed_u8(world, id, "GestationEggColorSetIndices", i as i32) {
                    rec.gestation_colors[i] = c;
                }
            }
            rec.gestation_sex = match world.objects().get_i8(id, world.names(), "GestationGenderOverride") {
                Some(1) => Some(Sex::Female),
                Some(2) => Some(Sex::Male),
                _ => None,
            };
            rec.gestation_mutations_female = world.objects().get_i32(id, world.names(), "GestationEggRandomMutationsFemale").unwrap_or(0);
            rec.gestation_mutations_male = world.objects().get_i32(id, world.names(), "GestationEggRandomMutationsMale").unwrap_or(0);
            rec.gestation_tamed_ineffectiveness = world.objects().get_f32(id, world.names(), "GestationEggTamedIneffectivenessModifier").unwrap_or(0.0);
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
            // Combatant so combat RPCs can target hydrated tamed dinos immediately.
            // Disjoint id range (DINO_COMBATANT_ID_OFFSET) + species defaults read
            // back from the dino's own MyCharacterStatusComponent when present.
            let combatant_id = DINO_COMBATANT_ID_OFFSET + dino_id;
            let compiled_species = cdos.compile_species(&class_name);
            let species_defaults = compiled_species
                .as_ref()
                .map(|c| c.status_defaults())
                .unwrap_or_else(|| crate::cdo_compiler::fallback_species_status_defaults(&lower));
            // Sex: saved `bIsFemale` wins; delta saves omit it when it equals
            // the species CDO default (`bIsFemale` on the dino BP).
            match world.objects().get_bool(id, world.names(), "bIsFemale") {
                Some(true) => rec.sex = Sex::Female,
                Some(false) => rec.sex = Sex::Male,
                None => {
                    if let Some(c) = &compiled_species {
                        rec.sex = if !c.breeding.b_uses_gender {
                            Sex::None
                        } else if c.breeding.b_is_female_default {
                            Sex::Female
                        } else {
                            Sex::Male
                        };
                    }
                }
            }
            // Seed the dispatcher's species breeding cache from the same CDO.
            if let Some(c) = &compiled_species {
                live.dinos
                    .species_breeding_cache
                    .entry(crate::rpc_dinos_cluster::species_token_pub(&class_name))
                    .or_insert(c.breeding);
            }
            let mut status = CharacterStatus::new(species_defaults, [0; STAT_COUNT], tamed, &StatMultipliers::official_defaults());
            if let Some(sid) = status_by_outer.get(&id) {
                for (stat, slot) in status.current_values.iter_mut().enumerate().take(STAT_COUNT) {
                    if let Some(v) = indexed_f32(world, *sid, "CurrentStatusValues", stat as i32) {
                        *slot = v;
                    }
                }
                for i in 0..STAT_COUNT {
                    if let Some(v) = indexed_u8(world, *sid, "NumberOfLevelUpPointsApplied", i as i32) {
                        rec.wild_points[i] = u32::from(v);
                    }
                }
            }
            let mut combatant = ark_gameplay::combat_full::Combatant::new(combatant_id, if rec.name.is_empty() { class_name.clone() } else { rec.name.clone() }, class_name.clone(), status);
            combatant.position = ark_gameplay::Vec3::new(loc[0], loc[1], loc[2]);
            combatant.saddle_armor = world.objects().get_f32(id, world.names(), "SaddleArmor").unwrap_or(0.0);
            live.combat.players.insert(combatant_id, crate::rpc_combat::PlayerCombatState {
                combatant,
                weapon: ark_gameplay::combat_full::WeaponInstance::new(ark_gameplay::combat_full::WeaponDef::stone_pick(), 100.0),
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

        let has_owner_inv = world
            .objects()
            .get_obj_ref(id, world.names(), "OwnerInventory")
            .is_some();
        if kind == ObjectKind::Item
            || crate::cdo_compiler::is_item_like_class_name(&class_name)
            || has_owner_inv
        {
            if world.objects().get_bool(id, world.names(), "bIsEngram") == Some(true) {
                continue;
            }
            let item_id = world
                .objects()
                .get_item_net_id(id, world.names())
                .map(|(id1, id2)| crate::net_bridge::combine_item_id(id1, id2))
                .or_else(|| {
                    world
                        .objects()
                        .get_str(id, world.names(), "OpenArkItemId")
                        .and_then(|s| s.parse::<u64>().ok())
                })
                .unwrap_or(10_001 + u64::from(id.index));
            let item = item_from_world(world, id, &class_name, item_id, &cdos);
            live.item_world_ids.insert(item_id, id);
            // Real Stock items attach via `OwnerInventory` (no Outer); resolve
            // the hydrated container now so the placement pass below is exact.
            let owner = resolve_owner_inventory(world, id, &live.container_inventories);
            loose_items.push((id, item, owner.or_else(|| world.objects().outer_of(id))));
            continue;
        }
    }

    for (oid, item, outer) in &loose_items {
        // Re-resolve against the final container map (covers Path refs and
        // containers hydrated after the item in iteration order).
        let owner = (*outer).filter(|o| live.container_inventories.contains_key(o)).or_else(|| resolve_owner_inventory(world, *oid, &live.container_inventories));
        if let Some(outer_id) = owner
            && let Some(inv) = live.container_inventories.get_mut(&outer_id)
        {
            // Preserve equipped items (e.g., dino saddles with `bEquippedItem = true`)
            // in `inv.equipped` so `equipped_only` snapshots populate the SADDLE slot.
            let is_equipped = world.objects().get_bool(*oid, world.names(), "bEquippedItem") == Some(true);
            if is_equipped {
                inv.inv.equipped.push(item.clone());
            } else if inv.inv.items.len() < inv.inv.max_slots {
                inv.inv.items.push(item.clone());
            } else {
                let _ = inv.inv.add_item(item.clone(), 1.0);
            }
            report.container_items += 1;
        }
    }
    // Hotbar/equipment slots recorded on the item objects themselves.
    for (oid, item, outer) in &loose_items {
        let owner = (*outer).filter(|o| live.container_inventories.contains_key(o)).or_else(|| resolve_owner_inventory(world, *oid, &live.container_inventories));
        let Some(outer_id) = owner else { continue };
        let Some(inv) = live.container_inventories.get_mut(&outer_id) else { continue };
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

    // Use the same power graph as the first tick, after inventory hydration.
    // Loading a save advances neither the fuel clock nor any other subsystem.
    live.solve_electricity(world, 0.0, &live.grid_facts());
    report.powered_turrets = live.structures.turrets.values().filter(|t| t.powered).count();

    capture_baselines(world, live);
    report
}

/// Snapshot current live state as the flush baseline (called after hydration and after
/// every flush, so repeated `SaveWorld`s only write incremental changes).
pub fn capture_baselines(_world: &World, live: &mut LiveDispatchers) {
    live.baseline_structures = live.structure_world.structures.clone();
    live.baseline_turrets = live.structures.turrets.clone();
    live.baseline_beds = live.structures.beds.clone();
    live.structures.baseline_box_names.clone_from(&live.structures.box_names);
    live.baseline_activated = live.structures.activated.clone();
    live.structures.baseline_fuel.clone_from(&live.structures.generator_fuel_stacks);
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
            for (item, slot, _) in &restored.items {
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
            for (item, oid, _) in &restored.equipped {
                inv.inv.equipped.push(item.clone());
                live.item_world_ids.insert(item.id, *oid);
                seeded += 1;
            }
        } else {
            seeded = inv.inv.items.len() + inv.inv.equipped.len();
        }
        if let Some(inv_id) = restored.existing_inv_id {
            live.inventory_world_ids.insert(connection_id, inv_id);
            live.baseline_containers.remove(&inv_id);
        }
        // Map real unlocked engram class names from `.arkprofile` onto the
        // dispatcher's recipe registry (recipe `engram_index` fields) plus its
        // class-name map — never invented pseudo-indices `1..=count`.
        for eng in &restored.unlocked_engrams {
            for (i, recipe) in live.inventory.recipes.iter().enumerate() {
                let is_match = recipe.blueprint_class.as_deref().is_some_and(|b| b.eq_ignore_ascii_case(eng))
                    || crate::cdo_compiler::name_has_token(eng, &recipe.recipe.output_class);
                if is_match {
                    live.inventory.learned_engrams.insert(i as i32);
                    if let Some(idx) = recipe.engram_index {
                        live.inventory.learned_engrams.insert(idx);
                    }
                    break;
                }
            }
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
                    && crate::cdo_compiler::is_status_component_class_name(&world.names().resolve(cls))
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
    // Real equipped/hotbar weapon (stone-pick fallback when unarmed) — never a
    // hardcoded simple pistol for every player.
    let (weapon_def, weapon_durability, reserve_ammo) = player_weapon_for_inventory(&inv);
    live.combat.players.insert(pid, crate::rpc_combat::PlayerCombatState {
        combatant,
        weapon: ark_gameplay::combat_full::WeaponInstance::new(weapon_def, weapon_durability),
        reserve_ammo,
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
        return net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientDownloadDinoRequestFinished", &[PropValue::Bool(crate::cdo_compiler::name_has_token(&text, "success=true"))]).is_ok();
    }
    if text.starts_with("ClientOnArkTributeItemsAdded:") {
        return net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientFinishedLoadArkItems", &[PropValue::Object(guids.inventory_component)]).is_ok();
    }
    if text.starts_with("ClientNotifyPaintFinished") {
        return net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientNotifyPaintFinished", &[PropValue::Bool(crate::cdo_compiler::name_has_token(&text, "finished: true"))]).is_ok();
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
    if crate::cdo_compiler::name_has_token(&text, "MultiUse") {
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

impl LiveDispatchers {
    /// Stage 150-B: the single unified live-subsystem tick. Steps, every call:
    /// turret acquisition/fire against `live_targets` (real targeting/range/
    /// warning/ammo rules in [`Turret::tick`]), combat reloads/projectiles/
    /// combatant status-torper-buff ticks, breeding/incubation/baby/cryo
    /// (self-cadenced inside `tick_breeding`), and crafting queues. At a 1 Hz
    /// cadence (or immediately when `structures.grid_dirty`): electrical +
    /// water BFS re-solve (generator fuel drain, powered consumers incl.
    /// turrets/fridges, irrigation + greenhouse bonus) and container spoilage
    /// (fridge 100x time when powered, bin 10x, dino 4x, player 1x — via the
    /// inventory presets, gated on `container_active` for fridges).
    ///
    /// Every generated event is both queued on `self.outbound` (tag 0, or the
    /// owning connection for player-inventory deltas) for
    /// [`emit_queued_client_events`] and returned for callers/tests — callers
    /// must emit through exactly one of those two paths, never both.
    pub fn tick_all_subsystems(
        &mut self,
        world: &mut World,
        dt_secs: f32,
        world_time_secs: f64,
        live_targets: &[TurretTarget],
    ) -> Vec<OutboundClientEvent> {
        let dt = if dt_secs.is_finite() && dt_secs > 0.0 { dt_secs } else { 0.0 };
        let now = world_time_secs;
        // Other tick systems use elapsed server time, bed deadlines are in saved world time.
        self.structures.bed_world_time = world.clock().world_time_seconds();
        let mut out: Vec<OutboundClientEvent> = Vec::new();

        // --- 1 Hz slow cadence (power/water solve + spoilage + decay). ---
        self.structures.power_accum_secs += dt;
        self.inventory.spoilage_accum_secs += dt;
        let slow = self.structures.grid_dirty || self.structures.power_accum_secs >= SLOW_TICK_SECS;
        let slow_dt = if slow {
            let s = self.structures.power_accum_secs.max(dt).max(SLOW_TICK_SECS);
            self.structures.power_accum_secs = 0.0;
            self.inventory.spoilage_accum_secs = 0.0;
            s
        } else {
            0.0
        };
        if slow {
            for e in self.solve_power_water_grids(world, slow_dt) {
                push_tick_event(&mut out, self, 0, OutboundClientEvent::Inventory(e));
            }
            let _ = self.combat.tick_decay(now);
        }

        // --- Crafting queues (every call) + spoilage (1 Hz), per inventory. ---
        let crafting_speed = self.inventory.crafting_speed_display;
        let player_conns: Vec<u32> = self.inventories.keys().copied().collect();
        for conn in player_conns {
            let evs = {
                let Some(inv) = self.inventories.get_mut(&conn) else { continue };
                let before = inv_snapshot(inv);
                if slow {
                    inv.tick_spoilage(slow_dt, 1.0);
                }
                let (completed, _xp) = inv.tick_crafting(dt, crafting_speed);
                let mut evs = inv_diff_events(&before, inv);
                if completed > 0 {
                    evs.push(InventoryClientEvent::CraftQueueUpdated {
                        entries: inv.inv.craft_queue.len(),
                    });
                    evs.push(InventoryClientEvent::CraftCompleted { instant: false });
                }
                evs
            };
            for e in evs {
                push_tick_event(&mut out, self, conn, OutboundClientEvent::Inventory(e));
            }
        }
        let container_keys: Vec<ObjectId> = self.container_inventories.keys().copied().collect();
        for key in container_keys {
            let evs = {
                let Some(inv) = self.container_inventories.get_mut(&key) else { continue };
                let before = inv_snapshot(inv);
                if slow {
                    inv.tick_spoilage(slow_dt, 1.0);
                }
                let (completed, _xp) = inv.tick_crafting(dt, crafting_speed);
                let mut evs = inv_diff_events(&before, inv);
                if completed > 0 {
                    evs.push(InventoryClientEvent::CraftQueueUpdated {
                        entries: inv.inv.craft_queue.len(),
                    });
                    evs.push(InventoryClientEvent::CraftCompleted { instant: false });
                }
                evs
            };
            for e in evs {
                push_tick_event(&mut out, self, 0, OutboundClientEvent::Inventory(e));
            }
        }

        // --- Turrets (every call): fire decisions first, side effects after. ---
        struct Shot {
            structure_id: StructureId,
            target: Option<u64>,
            ammo_spent: i32,
        }
        let mut shots: Vec<Shot> = Vec::new();
        let mut warnings: Vec<(StructureId, Option<u64>, f32)> = Vec::new();
        for (sid, turret) in self.structures.turrets.iter_mut() {
            let was_warning = turret.warning_remaining > 0.0;
            match turret.tick(dt, live_targets) {
                FireDecision::Fired { ammo_spent } => shots.push(Shot {
                    structure_id: *sid,
                    target: turret.current_target,
                    ammo_spent,
                }),
                FireDecision::Warning { remaining_secs } if !was_warning => {
                    warnings.push((*sid, turret.current_target, remaining_secs));
                }
                _ => {}
            }
        }
        for (sid, target_id, remaining) in warnings {
            let ev = crate::rpc_structures::StructureClientEvent::TurretWarning {
                structure_id: sid,
                target_id,
                remaining_secs: remaining,
            };
            push_tick_event(&mut out, self, 0, OutboundClientEvent::Structure(ev));
        }
        for shot in shots {
            let sid_u64 = u64::from(shot.structure_id);
            let damage = TURRET_DAMAGE_PER_AMMO * shot.ammo_spent.max(1) as f32;
            let target = shot.target.unwrap_or(0);
            // Mirror the spent ammo out of a linked turret container inventory
            // when one was hydrated (bullets for auto/heavy, element for tek).
            let ammo_evs = self.drain_turret_container_ammo(world, shot.structure_id, shot.ammo_spent);
            for e in ammo_evs {
                push_tick_event(&mut out, self, 0, OutboundClientEvent::Inventory(e));
            }
            let evs = self.combat.apply_turret_hit(sid_u64, target, damage, shot.ammo_spent, now);
            for e in evs {
                push_tick_event(&mut out, self, 0, OutboundClientEvent::Combat(e));
            }
        }

        // --- Breeding / incubation / babies / cryopods (self-cadenced 1 Hz). ---
        for e in self.dinos.tick_breeding(dt, now) {
            push_tick_event(&mut out, self, 0, OutboundClientEvent::DinoCluster(e));
        }

        // --- Combat: reloads, projectiles, torpor/buff/status ticks. ---
        for e in self.combat.tick_reloads(now) {
            push_tick_event(&mut out, self, 0, OutboundClientEvent::Combat(e));
        }
        for e in self.combat.tick_projectiles(dt, now) {
            push_tick_event(&mut out, self, 0, OutboundClientEvent::Combat(e));
        }
        let combatant_events = self.combat.tick_combatants(dt, now);
        // Stock death (`DeathHarvestingFadeOut` -> `DropInventoryDeposit`):
        // the whole inventory (incl. equipped) leaves the survivor for the
        // death cache at the moment of death — it must neither stay usable
        // after respawn nor duplicate into the bag at flush time. Move every
        // stack into the combatant's typed drop list (the flush spawns the
        // bag actors from it) and clear the live inventory now.
        let mut death_transfers: Vec<OutboundClientEvent> = Vec::new();
        for e in &combatant_events {
            if let crate::rpc_combat::CombatClientEvent::Died { player, .. } = e
                && *player < DINO_COMBATANT_ID_OFFSET
                && let Ok(conn) = u32::try_from(*player)
            {
                let mut drops: Vec<ark_gameplay::combat_full::DroppedItem> = Vec::new();
                if let Some(inv) = self.inventories.get_mut(&conn) {
                    let before = inv_snapshot(inv);
                    for it in inv.inv.items.iter().chain(inv.inv.equipped.iter()) {
                        drops.push(ark_gameplay::combat_full::DroppedItem {
                            class_name: it.class_name.clone(),
                            quantity: it.quantity,
                            durability: it.durability,
                        });
                    }
                    let gone_ids: Vec<u64> = inv
                        .inv
                        .items
                        .iter()
                        .chain(inv.inv.equipped.iter())
                        .map(|it| it.id)
                        .collect();
                    inv.inv.items.clear();
                    inv.inv.equipped.clear();
                    for slot in inv.hotbar.iter_mut() {
                        *slot = None;
                    }
                    for slot in inv.armor.iter_mut() {
                        *slot = None;
                    }
                    inv.weapon = None;
                    inv.shield = None;
                    for id in &gone_ids {
                        self.item_world_ids.remove(id);
                    }
                    for ev in inv_diff_events(&before, inv) {
                        death_transfers.push(OutboundClientEvent::Inventory(ev));
                    }
                }
                if let Some(state) = self.combat.players.get_mut(player) {
                    state.combatant.dropped_items = drops;
                }
            }
        }
        for e in combatant_events {
            push_tick_event(&mut out, self, 0, OutboundClientEvent::Combat(e));
        }
        for e in death_transfers {
            push_tick_event(&mut out, self, 0, e);
        }

        self.events_emitted += out.len() as u64;
        out
    }

    /// Drains `ammo_spent` rounds from the container inventory linked to a
    /// turret structure (outer == turret object, or the container keyed by the
    /// turret object itself); a no-op when no linked container was hydrated
    /// (the turret's own `ammo` count, already decremented by `Turret::tick`,
    /// is then the authoritative round count).
    fn drain_turret_container_ammo(&mut self, world: &World, turret_sid: StructureId, ammo_spent: i32) -> Vec<InventoryClientEvent> {
        if ammo_spent <= 0 {
            return Vec::new();
        }
        let Some(turret_oid) = self.structure_world_ids.get(&turret_sid).copied() else {
            return Vec::new();
        };
        let is_tek = self
            .structures
            .turrets
            .get(&turret_sid)
            .is_some_and(|t| t.kind == TurretKind::Tek);
        let key = self
            .container_inventories
            .keys()
            .copied()
            .find(|k| *k == turret_oid || world.objects().outer_of(*k) == Some(turret_oid));
        let Some(key) = key else { return Vec::new() };
        let Some(inv) = self.container_inventories.get_mut(&key) else {
            return Vec::new();
        };
        let needle = if is_tek { "element" } else { "bullet" };
        let before = inv_snapshot(inv);
        let classes: Vec<String> = inv
            .inv
            .items
            .iter()
            .filter(|i| crate::cdo_compiler::name_has_token(&i.class_name, needle))
            .map(|i| i.class_name.clone())
            .collect();
        for cls in classes {
            inv.inv.remove_item_quantity(&cls, ammo_spent as u32);
        }
        inv_diff_events(&before, inv)
    }

    fn grid_facts(&self) -> Vec<(StructureId, crate::cdo_compiler::CompiledStructureCdo, ark_gameplay::Vec3, Vec<StructureId>)> {
        // Snapshot structure facts first (borrows end before mutation writes).
        let cdos = crate::cdo_compiler::CdoRegistry::from_registered();
        self
            .structure_world
            .structures
            .iter()
            .map(|(id, s)| {
                (
                    *id,
                    cdos.compile_structure_or_fallback(&s.class_name),
                    s.location,
                    s.linked_structures.clone(),
                )
            })
            .collect()
    }

    fn solve_electricity(&mut self, world: &World, slow_dt: f32, facts: &[(StructureId, crate::cdo_compiler::CompiledStructureCdo, ark_gameplay::Vec3, Vec<StructureId>)]) {
        // ---- Electrical ----
        let turret_ids: HashSet<StructureId> = self.structures.turrets.keys().copied().collect();
        let mut net = PowerNetwork::default();
        let mut gen_ids: HashSet<StructureId> = HashSet::new();
        for (sid, sfacts, loc, _) in facts {
            let name = &sfacts.class_name;
            let kind = match sfacts.kind {
                crate::cdo_compiler::StructureClassKind::ElectricalGenerator => {
                    let gk = if crate::cdo_compiler::name_has_token(name, "wind") {
                        GeneratorKind::Wind
                    } else if crate::cdo_compiler::name_has_token(name, "tek") {
                        GeneratorKind::Tek
                    } else {
                        GeneratorKind::Gasoline
                    };
                    gen_ids.insert(*sid);
                    PowerNodeKind::Generator(gk)
                }
                crate::cdo_compiler::StructureClassKind::ElectricalCable => PowerNodeKind::Cable,
                crate::cdo_compiler::StructureClassKind::ElectricalOutlet => PowerNodeKind::Outlet,
                _ if turret_ids.contains(sid)
                    || sfacts.requires_power
                    || crate::cdo_compiler::name_has_any_token(
                        name,
                        &["refrigerator", "fridge", "fabricator", "transmitter", "tekshield"],
                    ) =>
                {
                    PowerNodeKind::Consumer
                }
                _ => continue,
            };
            let mut node = PowerNode::new(kind, *loc);
            node.active = self.structures.activated.get(sid).copied().unwrap_or(false);
            if let PowerNodeKind::Generator(gk) = kind {
                let old = self.structures.power_network.nodes.get(sid);
                match gk {
                    GeneratorKind::Gasoline => {
                        let (fuel, linked) = self.linked_container_qty(world, *sid, "PrimalItemResource_Gasoline_C");
                        let previous = self.structures.generator_fuel_stacks.remove(sid);
                        if linked {
                            // RefreshFuelState checks item quantity even when the switch
                            // is off. Apply inventory deltas without resetting burn progress.
                            self.structures.generator_fuel_stacks.insert(*sid, fuel);
                            node.gasoline = match (old, previous) {
                                (Some(old), Some(prev)) => (old.gasoline + (i64::from(fuel) - i64::from(prev)) as f32).clamp(0.0, fuel as f32),
                                _ => fuel as f32,
                            };
                        } else {
                            let has_fuel = self.structure_world_ids.get(sid)
                                .and_then(|&oid| world.objects().get_bool(oid, world.names(), "bHasFuel"));
                            // Preserve the legacy standalone model only if the save
                            // provides neither an inventory nor an explicit dry state.
                            node.gasoline = if has_fuel == Some(false) || previous.is_some() {
                                0.0
                            } else {
                                old.map_or(1.0, |n| n.gasoline)
                            };
                        }
                    }
                    GeneratorKind::Tek => {
                        let (qty, linked) = self.linked_container_qty(world, *sid, "PrimalItemResource_Element_C");
                        node.tek_elements = qty;
                        if linked { self.structures.generator_fuel_stacks.insert(*sid, qty); }
                    }
                    GeneratorKind::Wind => {}
                }
            }
            net.nodes.insert(*sid, node);
        }
        let link_r2 = ark_gameplay::structures_full::OUTLET_RADIUS_CM.powi(2);
        let conductor_ids: Vec<StructureId> = net
            .nodes
            .iter()
            .filter(|(_, n)| matches!(n.kind, PowerNodeKind::Generator(_) | PowerNodeKind::Cable | PowerNodeKind::Outlet))
            .map(|(id, _)| *id)
            .collect();
        for a in &conductor_ids {
            for b in &conductor_ids {
                if a < b {
                    let (la, lb) = (net.nodes[a].location, net.nodes[b].location);
                    if la.dist_sq(lb) <= link_r2 {
                        net.link(*a, *b);
                    }
                }
            }
        }
        net.tick_fuel(slow_dt);
        let powered = net.refresh_power();
        self.structures.powered_structures = powered.clone();
        self.structures.power_network = net;
        self.inventory.power_active = powered.iter().any(|id| gen_ids.contains(id));
        for (sid, turret) in self.structures.turrets.iter_mut() {
            if matches!(turret.kind, TurretKind::Auto | TurretKind::Heavy) {
                turret.powered = powered.contains(sid);
            }
        }

        // Fridge containers preserve only while their structure is powered.
        let sid_by_oid: HashMap<ObjectId, StructureId> = self.structure_world_ids.iter().map(|(s, o)| (*o, *s)).collect();
        let fridge_keys: Vec<ObjectId> = self
            .container_inventories
            .keys()
            .copied()
            .filter(|k| {
                let soid = world.objects().outer_of(*k).unwrap_or(*k);
                sid_by_oid
                    .get(&soid)
                    .and_then(|sid| self.structure_world.structures.get(sid))
                    .is_some_and(|s| {
                        crate::cdo_compiler::name_has_any_token(&s.class_name, &["refrigerator", "fridge"])
                    })
            })
            .collect();
        for key in fridge_keys {
            let soid = world.objects().outer_of(key).unwrap_or(key);
            if let (Some(sid), Some(inv)) = (sid_by_oid.get(&soid).copied(), self.container_inventories.get_mut(&key)) {
                inv.inv.container_active = powered.contains(&sid);
            }
        }

        self.structures.generator_fuel_stacks.retain(|sid, _| gen_ids.contains(sid));
    }

    /// Rebuilds the electrical + water graphs from the live `StructureWorld`,
    /// drains generator fuel for `slow_dt`, re-solves both BFS propagates, and
    /// writes the results back (turret `powered`, fridge `container_active`,
    /// station `power_active`, crop growth). Linkage is distance-based
    /// (2500 cm electrical snap radius, 700 cm water snap) plus explicit
    /// `linked_structures` for water.
    fn solve_power_water_grids(&mut self, world: &mut World, slow_dt: f32) -> Vec<InventoryClientEvent> {
        let facts = self.grid_facts();
        self.solve_electricity(world, slow_dt, &facts);
        // ---- Water ----
        let greenhouse_locs: Vec<ark_gameplay::Vec3> = facts
            .iter()
            .filter(|(_, sfacts, _, _)| crate::cdo_compiler::name_has_token(&sfacts.class_name, "greenhouse"))
            .map(|(_, _, loc, _)| *loc)
            .collect();
        let mut wnet = WaterNetwork::default();
        for (sid, sfacts, loc, links) in &facts {
            let name = &sfacts.class_name;
            let kind = if crate::cdo_compiler::name_has_any_token(name, &["reservoir", "watertank"]) {
                WaterNodeKind::Reservoir
            } else if crate::cdo_compiler::name_has_token(name, "intake") {
                WaterNodeKind::Intake
            } else if crate::cdo_compiler::name_has_any_token(name, &["crop", "cropt"]) {
                WaterNodeKind::CropPlot
            } else if crate::cdo_compiler::name_has_any_token(name, &["tap", "sprinkler"]) {
                WaterNodeKind::Tap
            } else if crate::cdo_compiler::name_has_any_token(name, &["waterpipe", "pipe"]) {
                WaterNodeKind::Pipe
            } else {
                continue;
            };
            let mut node = WaterNode::new(kind, *loc);
            if let Some(old) = self.structures.water_network.nodes.get(sid) {
                node.stored_water = old.stored_water;
                node.growth = old.growth;
                node.fertilizer_secs = old.fertilizer_secs;
                node.planted_seed = old.planted_seed.clone();
                node.crop_phase = old.crop_phase;
                node.crop_phase_cache = old.crop_phase_cache;
                node.crop_fruit_cache = old.crop_fruit_cache;
                node.water_amount = old.water_amount;
                node.fertilizer_amount = old.fertilizer_amount;
                node.fertilizer_effectiveness = old.fertilizer_effectiveness;
                node.num_greenhouse = old.num_greenhouse;
                node.fruit_count = old.fruit_count;
            } else if kind == WaterNodeKind::Reservoir {
                node.stored_water = 100.0;
            }
            node.inside_greenhouse = crate::cdo_compiler::name_has_token(name, "greenhouse")
                || greenhouse_locs.iter().any(|g| g.dist_sq(*loc) <= GREENHOUSE_RADIUS_CM.powi(2));
            let _ = links;
            wnet.nodes.insert(*sid, node);
        }
        let wids: Vec<StructureId> = wnet.nodes.keys().copied().collect();
        let wr2 = WATER_LINK_RADIUS_CM.powi(2);
        let explicit: Vec<(StructureId, StructureId)> = facts
            .iter()
            .flat_map(|(id, _, _, links)| links.iter().filter(|l| wnet.nodes.contains_key(*l)).map(move |l| (*id, *l)))
            .collect();
        for a in &wids {
            for b in &wids {
                if a < b && wnet.nodes[a].location.dist_sq(wnet.nodes[b].location) <= wr2 {
                    wnet.link(*a, *b);
                }
            }
        }
        for (a, b) in explicit {
            wnet.link(a, b);
        }
        wnet.refresh_water();
        let crop_inv_events = self.tick_crops_live(world, slow_dt, &facts, &greenhouse_locs, &mut wnet);
        self.structures.watered_structures = wnet
            .nodes
            .iter()
            .filter(|(_, n)| n.irrigated)
            .map(|(id, _)| *id)
            .collect();
        self.structures.water_network = wnet;
        self.structures.grid_dirty = false;
        crop_inv_events
    }

    /// Stock crop-plot solve (`RefreshCrop` + `AreCropRequirementsMet`):
    /// syncs each plot's node from its container inventory + saved props
    /// (first solve only), refills water when irrigated, plants a seed when
    /// requirements are met (consuming one seed item), ticks
    /// [`WaterNetwork::tick_crops_stock`], applies fruit spawns + fertilizer
    /// drain to the container, and writes plot state back to world props.
    /// Returns inventory deltas for containers mutated by fruit/seed/
    /// fertilizer changes. Rain/water-volume gains and per-plot-class tick
    /// params beyond the shared C++ defaults are not modelled.
    fn tick_crops_live(
        &mut self,
        world: &mut World,
        slow_dt: f32,
        facts: &[(StructureId, crate::cdo_compiler::CompiledStructureCdo, ark_gameplay::Vec3, Vec<StructureId>)],
        greenhouse_locs: &[ark_gameplay::Vec3],
        wnet: &mut WaterNetwork,
    ) -> Vec<InventoryClientEvent> {
        let cdos = crate::cdo_compiler::CdoRegistry::from_registered();
        let crop_sids: Vec<StructureId> = wnet
            .nodes
            .iter()
            .filter(|(_, n)| n.kind == WaterNodeKind::CropPlot)
            .map(|(id, _)| *id)
            .collect();
        if crop_sids.is_empty() {
            return Vec::new();
        }
        let sfacts_by_sid: HashMap<StructureId, crate::cdo_compiler::CompiledStructureCdo> = facts
            .iter()
            .map(|(id, f, _, _)| (*id, f.clone()))
            .collect();

        let mut snapshots: HashMap<ObjectId, HashMap<u64, (String, u32)>> = HashMap::new();
        let snapshot_container = |snapshots: &mut HashMap<ObjectId, HashMap<u64, (String, u32)>>,
                                      containers: &HashMap<ObjectId, FullInventory>,
                                      key: ObjectId| {
            if !snapshots.contains_key(&key) {
                if let Some(inv) = containers.get(&key) {
                    snapshots.insert(key, inv_snapshot(inv));
                }
            }
        };

        // Container key per plot sid (outer == plot object, or the plot itself).
        let container_key_for = |live: &Self, world: &World, sid: StructureId| -> Option<ObjectId> {
            let oid = live.structure_world_ids.get(&sid).copied()?;
            live.container_inventories
                .keys()
                .copied()
                .find(|k| *k == oid || world.objects().outer_of(*k) == Some(oid))
        };

        let is_fertilizer = |class: &str| -> bool {
            crate::cdo_compiler::name_has_any_token(
                class,
                &["fertilizer", "fertiliser", "compost", "dung", "feces"],
            )
        };
        let is_seed_name = |class: &str| crate::cdo_compiler::name_has_token(class, "seed");

        // --- Sync nodes from containers / saved props; plant when met. ---
        let mut fert_before: HashMap<StructureId, f32> = HashMap::new();
        for sid in &crop_sids {
            let sfacts = sfacts_by_sid.get(sid);
            let max_water = sfacts
                .and_then(|f| f.crop_max_water_amount)
                .filter(|v| *v > 0.0)
                .unwrap_or(500.0);
            let gain_rate = sfacts
                .and_then(|f| f.crop_gain_water_rate)
                .filter(|v| *v > 0.0)
                .unwrap_or(0.1);
            let max_greenhouse = sfacts
                .and_then(|f| f.crop_max_greenhouse_structures)
                .filter(|v| *v > 0)
                .unwrap_or(20);
            let Some(node) = wnet.nodes.get_mut(sid) else { continue };
            let loc = node.location;
            node.num_greenhouse =
                (greenhouse_locs.iter().filter(|g| g.dist_sq(loc) <= GREENHOUSE_RADIUS_CM.powi(2)).count() as u32)
                    .min(max_greenhouse.max(0) as u32);
            node.inside_greenhouse = node.num_greenhouse > 0;
            // Water refill while irrigated (stock: GainWaterRate * dt17, capped).
            if node.irrigated {
                node.water_amount = (node.water_amount + gain_rate * slow_dt * 1.67).min(max_water);
            }
            // First-solve hydration from saved props (old node had no crop state).
            let first_solve = node.planted_seed.is_none()
                && node.crop_phase == 0
                && node.crop_phase_cache == 0.0
                && node.water_amount == 0.0
                && node.fertilizer_amount == 0.0;
            let oid_opt = self.structure_world_ids.get(sid).copied();
            if first_solve {
                if let Some(oid) = oid_opt {
                    if let Some(w) = world.objects().get_f32(oid, world.names(), "WaterAmount") {
                        node.water_amount = w.clamp(0.0, max_water);
                    }
                    if let Some(p) = indexed_u8(world, oid, "CurrentCropPhase", 0) {
                        node.crop_phase = p;
                    }
                    if let Some(c) = world.objects().get_f32(oid, world.names(), "CropPhaseFertilizerCache") {
                        node.crop_phase_cache = c;
                    }
                    if let Some(c) = world.objects().get_f32(oid, world.names(), "CropFruitFertilizerCache") {
                        node.crop_fruit_cache = c;
                    }
                    if let Some(fa) = world.objects().get_i32(oid, world.names(), "FertilizerAmount") {
                        node.fertilizer_amount = fa.max(0) as f32;
                    }
                    if let Some(cls) = planted_crop_class(world, oid) {
                        node.planted_seed = Some(cls);
                    }
                    if let Some(ng) = indexed_u8(world, oid, "NumGreenHouseStructures", 0) {
                        node.num_greenhouse = u32::from(ng).min(max_greenhouse.max(0) as u32);
                    }
                    node.growth = node.crop_phase as f32 / 3.0;
                }
            }
            // Container-driven sync: fertilizer pool + effectiveness, fruit
            // count, and seed planting. Snapshot before any mutation.
            let key = container_key_for(self, world, *sid);
            if let Some(key) = key {
                snapshot_container(&mut snapshots, &self.container_inventories, key);
                let inv = self.container_inventories.get_mut(&key).expect("container present");
                // Fertilizer: seed the pool from item durability when empty.
                let mut fert_total = 0.0f32;
                let mut effectiveness = 1.0f32;
                for item in &inv.inv.items {
                    if is_fertilizer(&item.class_name) {
                        fert_total += if item.durability > 0.0 { item.durability } else { item.quantity as f32 };
                        if effectiveness == 1.0 {
                            if let Some(m) = cdos
                                .compile_item_or_fallback(&item.class_name)
                                .fertilizer_effectiveness_multiplier
                                .filter(|v| *v > 0.0)
                            {
                                effectiveness = m;
                            }
                        }
                    }
                }
                if node.fertilizer_amount <= 0.0 && fert_total > 0.0 {
                    node.fertilizer_amount = fert_total;
                }
                node.fertilizer_effectiveness = effectiveness;
                // Fruit count reflects items actually in the plot.
                if node.planted_seed.is_some() {
                    if let Some(seed_params) = crop_seed_params(&cdos, &crate::cdo_compiler::name_has_token, node.planted_seed.as_deref().unwrap_or("")) {
                        if !seed_params.fruit_items.is_empty() {
                            let fruits: HashSet<String> = seed_params.fruit_items.iter().map(|(c, _)| c.clone()).collect();
                            node.fruit_count = inv
                                .inv
                                .items
                                .iter()
                                .filter(|i| fruits.contains(&i.class_name))
                                .map(|i| i.quantity)
                                .sum();
                        }
                    }
                }
                // Planting: AreCropRequirementsMet (water > 0, fertilized,
                // seeded) — consume one seed item.
                if node.planted_seed.is_none()
                    && node.water_amount > 0.0
                    && node.fertilizer_amount > 0.0
                {
                    let seed_class = inv
                        .inv
                        .items
                        .iter()
                        .find(|i| {
                            is_seed_name(&i.class_name)
                                || cdos
                                    .compile_item_or_fallback(&i.class_name)
                                    .crop_phase_thresholds
                                    .is_some()
                        })
                        .map(|i| i.class_name.clone());
                    if let Some(seed_class) = seed_class {
                        inv.inv.remove_item_quantity(&seed_class, 1);
                        node.planted_seed = Some(seed_class);
                        node.crop_phase = 0;
                        node.crop_phase_cache = 0.0;
                        node.crop_fruit_cache = 0.0;
                        node.fruit_count = 0;
                    }
                }
            }
            fert_before.insert(*sid, node.fertilizer_amount);
        }

        // --- Stock tick. ---
        let mut params = CropPlotTickParams::default();
        if let Some(f) = crop_sids.iter().find_map(|sid| sfacts_by_sid.get(sid)) {
            if let Some(v) = f.crop_max_water_amount.filter(|v| *v > 0.0) { params.max_water_amount = v; }
            if let Some(v) = f.crop_fertilizer_consumption_rate_multiplier.filter(|v| *v >= 0.0) {
                params.fertilizer_consumption_rate_multiplier = v;
            }
            if let Some(v) = f.crop_max_greenhouse_structures.filter(|v| *v > 0) { params.max_greenhouse_structures = v; }
            if let Some(v) = f.crop_max_greenhouse_growth_multiplier.filter(|v| *v > 0.0) {
                params.max_greenhouse_growth_multiplier = v;
            }
            if let Some(v) = f.crop_max_fruits_multiplier.filter(|v| *v > 0.0) { params.crop_max_fruits_multiplier = v; }
            if let Some(v) = f.crop_gain_water_rate.filter(|v| *v > 0.0) { params.gain_water_rate = v; }
        }
        params.crop_growth_speed_multiplier = if self.structures.crop_growth_speed_multiplier > 0.0 {
            self.structures.crop_growth_speed_multiplier
        } else {
            1.0
        };
        params.crop_decay_speed_multiplier = if self.structures.crop_decay_speed_multiplier > 0.0 {
            self.structures.crop_decay_speed_multiplier
        } else {
            1.0
        };
        let mut fruit_rng = ark_gameplay::DeterministicRng::new(0xC20F_5EED ^ (slow_dt.to_bits() as u64));
        let events = wnet.tick_crops_stock(
            slow_dt,
            &params,
            &|seed: &str| crop_seed_params(&cdos, &crate::cdo_compiler::name_has_token, seed),
            &mut |items: &[(String, f32)]| {
                if items.is_empty() {
                    return None;
                }
                let total: f32 = items.iter().map(|(_, w)| w.max(0.0)).sum();
                if total <= 0.0 {
                    return items.first().map(|(c, _)| c.clone());
                }
                let mut roll = fruit_rng.next_f32() * total;
                for (cls, w) in items {
                    roll -= w.max(0.0);
                    if roll <= 0.0 {
                        return Some(cls.clone());
                    }
                }
                items.last().map(|(c, _)| c.clone())
            },
        );

        // --- Apply events: fruit into containers, fertilizer drain sync. ---
        for ev in &events {
            if let CropEvent::FruitSpawned { structure_id, item } = ev {
                if let Some(key) = container_key_for(self, world, *structure_id) {
                    snapshot_container(&mut snapshots, &self.container_inventories, key);
                    if let Some(inv) = self.container_inventories.get_mut(&key) {
                        let mut fruit = PrimalItem::resource(0, item.clone(), 1, 100, 0.5);
                        fruit.max_stack = 100;
                        inv.inv.add_item(fruit, 1.0);
                    }
                }
            }
        }
        for sid in &crop_sids {
            let Some(node) = wnet.nodes.get(sid) else { continue };
            let drained = (fert_before.get(sid).copied().unwrap_or(0.0) - node.fertilizer_amount).max(0.0);
            if drained <= 0.0 {
                continue;
            }
            if let Some(key) = container_key_for(self, world, *sid) {
                snapshot_container(&mut snapshots, &self.container_inventories, key);
                if let Some(inv) = self.container_inventories.get_mut(&key) {
                    let mut left = drained;
                    let mut idx = 0;
                    while idx < inv.inv.items.len() && left > 0.0 {
                        if is_fertilizer(&inv.inv.items[idx].class_name) {
                            let avail = if inv.inv.items[idx].durability > 0.0 {
                                inv.inv.items[idx].durability
                            } else {
                                inv.inv.items[idx].quantity as f32
                            };
                            let take = avail.min(left);
                            left -= take;
                            if inv.inv.items[idx].durability > 0.0 {
                                inv.inv.items[idx].durability -= take;
                                if inv.inv.items[idx].durability <= 0.0 {
                                    inv.inv.items.remove(idx);
                                    continue;
                                }
                            } else {
                                inv.inv.items[idx].quantity = inv.inv.items[idx].quantity.saturating_sub(take.ceil() as u32);
                                if inv.inv.items[idx].quantity == 0 {
                                    inv.inv.items.remove(idx);
                                    continue;
                                }
                            }
                        }
                        idx += 1;
                    }
                }
            }
        }

        // --- Write back plot state to world props. ---
        for sid in &crop_sids {
            let Some(oid) = self.structure_world_ids.get(sid).copied() else { continue };
            let Some(node) = wnet.nodes.get(sid) else { continue };
            set_f32(world, oid, "WaterAmount", node.water_amount);
            set_u8(world, oid, "CurrentCropPhase", node.crop_phase);
            set_bool(world, oid, "bIsWatered", node.water_amount > 0.0);
            set_bool(world, oid, "bIsSeeded", node.planted_seed.is_some());
            set_bool(world, oid, "bIsFertilized", node.fertilizer_amount > 0.0);
            set_i32(world, oid, "FertilizerAmount", node.fertilizer_amount.round() as i32);
            set_f32(world, oid, "CropPhaseFertilizerCache", node.crop_phase_cache);
            set_f32(world, oid, "CropFruitFertilizerCache", node.crop_fruit_cache);
            set_u8(world, oid, "NumGreenHouseStructures", node.num_greenhouse.min(u8::MAX as u32) as u8);
        }

        // --- Inventory deltas for mutated containers. ---
        let mut out_events = Vec::new();
        for (key, before) in &snapshots {
            if let Some(inv) = self.container_inventories.get(key) {
                out_events.extend(inv_diff_events(before, inv));
            }
        }
        out_events
    }

    fn linked_container_qty(&self, world: &World, sid: StructureId, template: &str) -> (u32, bool) {
        let Some(&owner) = self.structure_world_ids.get(&sid) else { return (0, false) };
        let explicit = world.objects().get_obj_ref(owner, world.names(), "MyInventoryComponent");
        let inv = if explicit.is_some() {
            // An unresolved saved inventory must not supply a synthetic tank.
            crate::net_bridge::find_actor_inventory_subobject(world, owner)
                .and_then(|(id, _, _)| self.container_inventories.get(&id))
        } else {
            let mut candidates = self.container_inventories.iter()
                .filter(|(id, _)| **id == owner || world.objects().outer_of(**id) == Some(owner));
            let Some((_, inv)) = candidates.next() else { return (0, false) };
            if candidates.next().is_some() { return (0, true); }
            Some(inv)
        };
        // BaseFuelBurner_GasOnly names the exact gasoline template. A
        // blueprint, engram or similarly named resource cannot supply fuel.
        let Some(inv) = inv else { return (0, true) };
        let qty = inv.inv.items.iter()
            .filter(|i| !i.is_blueprint && !i.is_engram && i.class_name.eq_ignore_ascii_case(template))
            .fold(0u32, |total, item| total.saturating_add(item.quantity));
        (qty, true)
    }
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
        .map(|p| (p.tag.clone(), (p.val_len as i32).max(1)));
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

/// Writes every live mutation since the hydration baseline back into `World`. Call before
/// `SaveWorld` export (runtime does this in `persist_world_and_profiles_to_disk` and in the
/// RCON `SaveWorld` handler). Baselines are recaptured afterwards.
pub fn flush_live_mutations_to_world(world: &mut World, live: &mut LiveDispatchers) -> FlushReport {
    let mut report = FlushReport::default();

    // --- Structures (update / spawn / destroy by baseline diff). ---------------------------
    let current_sids: HashSet<StructureId> = live.structure_world.structures.keys().copied().collect();
    let baseline_sids: HashSet<StructureId> = live.baseline_structures.keys().copied().collect();
    // Resolve the old links before removing any mapping. Newly placed
    // endpoints must both exist before either side can write a reference.
    let mut sids: Vec<StructureId> = current_sids.iter().copied().collect();
    sids.sort_unstable();
    for &sid in &sids {
        if let std::collections::hash_map::Entry::Vacant(entry) = live.structure_world_ids.entry(sid) {
            let s = &live.structure_world.structures[&sid];
            let loc = s.location;
            let rot = s.rotation;
            entry.insert(world.spawn_actor(&s.class_name, [loc.x, loc.y, loc.z, rot.pitch, rot.yaw, rot.roll]));
            report.structures_spawned += 1;
        }
    }
    for &sid in &sids {
        let oid = live.structure_world_ids[&sid];
        if !world.objects().is_active(oid) { continue; }
        let s = &live.structure_world.structures[&sid];
        let mut changed = false;
        let before = live.baseline_structures.get(&sid).map_or(&[][..], |b| b.linked_structures.as_slice());
        let aliases = live.structures.save_aliases.get(&sid).into_iter().flatten().copied();
        for record in std::iter::once(oid).chain(aliases) {
            if !world.objects().is_active(record) { continue; }
            changed |= structure_state::write_changes(world, live, record, s);
            if before != s.linked_structures {
                if structure_state::write_links(world, record, before, &s.linked_structures, live) {
                    changed = true;
                } else {
                    report.structure_link_write_failures += 1;
                    eprintln!("structure {sid}: could not reconcile saved LinkedStructures, preserved original array");
                }
            }
        }
        if changed && baseline_sids.contains(&sid) {
            report.structures_updated += 1;
        }
    }
    for sid in baseline_sids.difference(&current_sids) {
        let aliases = live.structures.save_aliases.remove(sid).unwrap_or_default();
        for oid in live.structure_world_ids.remove(sid).into_iter().chain(aliases) {
            if world.objects().is_active(oid) {
                world.destroy(oid);
                report.structures_destroyed += 1;
            }
            // The destroyed structure's inventory component (and, via cascade,
            // its items) is gone from the world: drop the live container +
            // item mappings too so no later flush resurrects or rewrites them.
            let dead_invs: Vec<ObjectId> = live
                .container_inventories
                .keys()
                .copied()
                .filter(|&inv_oid| world.objects().outer_of(inv_oid) == Some(oid))
                .collect();
            for inv_oid in dead_invs {
                if let Some(dead_inv) = live.container_inventories.remove(&inv_oid) {
                    for it in dead_inv.inv.items.iter().chain(dead_inv.inv.equipped.iter()) {
                        live.item_world_ids.remove(&it.id);
                    }
                }
                live.baseline_containers.remove(&inv_oid);
            }
        }
        live.structures.turrets.remove(sid);
        live.structures.beds.remove(sid);
        live.structures.bed_ids.remove(sid);
        live.structures.box_names.remove(sid);
        live.structures.activated.remove(sid);
        live.structure_locked.remove(sid);
    }
    for sid in sids {
        // Inactive mapped actors were destroyed outside the dispatcher.
        if !world.objects().is_active(live.structure_world_ids[&sid]) {
            for alias in live.structures.save_aliases.remove(&sid).unwrap_or_default() {
                world.destroy(alias);
            }
            live.structure_world_ids.remove(&sid);
            live.structure_world.structures.remove(&sid);
            live.structures.turrets.remove(&sid);
            live.structures.beds.remove(&sid);
            live.structures.bed_ids.remove(&sid);
            live.structures.box_names.remove(&sid);
            live.structures.activated.remove(&sid);
            live.structure_locked.remove(&sid);
            continue;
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
    // Preserve each destroyed dino's real TamedTimeStamp so a later
    // cryo-release respawn (a brand-new World object, often several flushes
    // later) carries the original stamp instead of a fresh clock value.
    for (did, base) in live.baseline_dinos.clone() {
        let now = current_dinos.get(&did);
        let captured = captured_ids.contains(&did);
        if (captured || (now.is_none() && base.tamed))
            && let Some(oid) = live.dino_world_ids.remove(&did)
            && world.objects().is_active(oid)
        {
            if let Some(stamp) = world.objects().get_f32(oid, world.names(), "TamedTimeStamp").filter(|&v| v > 0.0) {
                PRESERVED_TAMED_STAMPS.with(|m| {
                    m.borrow_mut().insert(did, stamp);
                });
            }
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
                // Existing saved dinos keep their exact saved object set on an idle
                // flush (byte-identical audits); only flush-spawned dinos below get a
                // fresh status subobject.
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
                // Freshly tamed/spawned dinos get stock identity props: split
                // DinoID1/DinoID2 from the record id and the tamer's name when
                // the owner combatant is live. Existing saved dinos keep theirs.
                set_u32(world, oid, "DinoID1", (did & 0xFFFF_FFFF) as u32);
                set_u32(world, oid, "DinoID2", ((did >> 32) as u32).max(1));
                if let Some(owner_name) = live.combat.players.get(&d.owner_player_id).map(|s| s.combatant.name.clone()).filter(|n| !n.is_empty()) {
                    set_str(world, oid, "TamerString", &owner_name);
                }
                let preserved = PRESERVED_TAMED_STAMPS.with(|m| m.borrow_mut().remove(&did));
                if let Some(stamp) = preserved {
                    set_f32(world, oid, "TamedTimeStamp", stamp);
                }
                // Stage 149-D: runtime-spawned (cryo-released) dinos get the same
                // `MyCharacterStatusComponent` subobject stock saves carry, so the
                // wire attach + next hydration both find it.
                if crate::net_bridge::find_actor_status_subobject(world, oid).is_none() {
                    let _ = world.spawn_component(oid, "PrimalCharacterStatusComponent", "MyCharacterStatusComponent");
                }
                live.dino_world_ids.insert(did, oid);
                report.dinos_spawned += 1;
            }
        }
    }

    // --- Inventories (per-connection players + boot containers). ---------------------------
    // Every item id live anywhere right now: an id absent from one inventory
    // but present here was transferred (see `flush_inventory`), not removed.
    let mut live_elsewhere: HashSet<u64> = HashSet::new();
    for inv in live.inventories.values().chain(live.container_inventories.values()) {
        for it in inv.inv.items.iter().chain(inv.inv.equipped.iter()) {
            live_elsewhere.insert(it.id);
        }
    }
    let conn_ids: Vec<u32> = live.inventories.keys().copied().collect();
    for cid in conn_ids {
        let Some(inv) = live.inventories.get(&cid).cloned() else { continue };
        let baseline = live.baseline_inventories.get(&cid).cloned().unwrap_or_default();
        let inv_oid = live.inventory_world_ids.get(&cid).copied();
        flush_inventory(world, live, inv_oid, &baseline, &inv, &live_elsewhere, &mut report);
        // Player combatant status -> indexed CurrentStatusValues[i] on the
        // pawn's MyCharacterStatusComponent (matching hydration), never
        // invented CurrentStatusValues_<idx> props on the pawn itself.
        let pid = u64::from(cid.max(1));
        if let Some(state) = live.combat.players.get(&pid) {
            let pawn_oid = inv_oid.and_then(|o| world.objects().outer_of(o));
            let status_comp = pawn_oid.and_then(|pawn| {
                world
                    .objects()
                    .iter_ids()
                    .find(|&id| world.objects().outer_of(id) == Some(pawn) && world.objects().class_of(id).is_some_and(|cls| {
                        crate::cdo_compiler::is_status_component_class_name(&world.names().resolve(cls))
                    }))
            });
            if let Some(comp) = status_comp {
                for (idx, v) in state.combatant.status.current_values.iter().enumerate() {
                    set_indexed_f32(world, comp, "CurrentStatusValues", idx as i32, *v);
                }
                set_i32(world, comp, "BaseCharacterLevel", state.combatant.status.base_character_level);
                set_i32(world, comp, "ExtraCharacterLevel", i32::from(state.combatant.status.extra_character_level));
                set_f32(world, comp, "ExperiencePoints", state.combatant.status.experience_points);
                report.player_status_updated += 1;
            }
        }
    }
    let container_oids: Vec<ObjectId> = live.container_inventories.keys().copied().collect();
    for oid in container_oids {
        // Container whose owner structure was destroyed outside the
        // dispatcher (cascade-killed in World): drop the live entry and its
        // item mappings instead of resurrecting fresh item actors under it.
        if !world.objects().is_active(oid) {
            if let Some(dead_inv) = live.container_inventories.remove(&oid) {
                for it in dead_inv.inv.items.iter().chain(dead_inv.inv.equipped.iter()) {
                    live.item_world_ids.remove(&it.id);
                }
            }
            live.baseline_containers.remove(&oid);
            continue;
        }
        let Some(inv) = live.container_inventories.get(&oid).cloned() else { continue };
        let baseline = live.baseline_containers.get(&oid).cloned().unwrap_or_default();
        flush_inventory(world, live, Some(oid), &baseline, &inv, &live_elsewhere, &mut report);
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
        if owner >= DINO_COMBATANT_ID_OFFSET {
            continue; // dino combatants leave corpses, not player death bags
        }
        if live.spawned_death_bags.insert(owner) {
            let pos = live.combat.players.get(&owner).map(|s| s.combatant.position).unwrap_or(ark_gameplay::Vec3::ZERO);
            let oid = world.spawn_actor("DroppedItem_C", [pos.x, pos.y, pos.z, 0.0, 0.0, 0.0]);
            set_str(world, oid, "OpenArkDeathBagOwner", &owner.to_string());
            set_f32(world, oid, "DroppedItemLifeSpan", 1800.0);
            // Transfer (move, never copy) the dead player's real loot into the
            // bag's inventory component: existing item objects are re-parented
            // to the bag inventory so saves conserve every stack exactly.
            let bag_inv = world.spawn_component(oid, "PrimalInventoryBP_Container_C", "DeathBagInventory_C");
            let conn = owner as u32;
            let mut transferred_ids: Vec<u64> = Vec::new();
            if let Some(inv) = live.inventories.get(&conn) {
                for it in inv.inv.items.iter().chain(inv.inv.equipped.iter()) {
                    transferred_ids.push(it.id);
                }
            }
            for item_id in &transferred_ids {
                match live.item_world_ids.get(item_id).copied().filter(|o| world.objects().is_active(*o)) {
                    Some(item_oid) => {
                        if let Some(bi) = bag_inv {
                            let _ = world.objects_mut().set_outer(item_oid, bi);
                            set_obj_ref(world, item_oid, "OwnerInventory", bi);
                        }
                    }
                    None => {
                        let (class, qty, dur) = live
                            .inventories
                            .get(&conn)
                            .and_then(|inv| inv.find_item(*item_id).map(|it| (it.class_name.clone(), it.quantity, it.durability)))
                            .unwrap_or_default();
                        if !class.is_empty() {
                            let item_oid = world.spawn_actor(&class, [pos.x, pos.y, pos.z, 0.0, 0.0, 0.0]);
                            if let Some(bi) = bag_inv {
                                let _ = world.objects_mut().set_outer(item_oid, bi);
                                set_obj_ref(world, item_oid, "OwnerInventory", bi);
                            }
                            set_u32(world, item_oid, "ItemQuantity", qty.max(1));
                            set_f32(world, item_oid, "ItemDurability", sanitized_durability(dur));
                        }
                    }
                }
            }
            // Combatant-carried dropped items (typed DeathBag payload) spawn fresh.
            if let Some(state) = live.combat.players.get(&owner) {
                for d in &state.combatant.dropped_items {
                    let item_oid = world.spawn_actor(&d.class_name, [pos.x, pos.y, pos.z, 0.0, 0.0, 0.0]);
                    if let Some(bi) = bag_inv {
                        let _ = world.objects_mut().set_outer(item_oid, bi);
                        set_obj_ref(world, item_oid, "OwnerInventory", bi);
                    }
                    set_u32(world, item_oid, "ItemQuantity", d.quantity.max(1));
                    set_f32(world, item_oid, "ItemDurability", sanitized_durability(d.durability));
                }
            }
            // The loot left the player's inventory: drop it from live state so
            // later flushes neither resurrect nor destroy the bag's items.
            if transferred_ids.is_empty() {
                // nothing to remove
            } else if let Some(inv) = live.inventories.get_mut(&conn) {
                inv.inv.items.retain(|it| !transferred_ids.contains(&it.id));
                inv.inv.equipped.retain(|it| !transferred_ids.contains(&it.id));
                for slot in inv.hotbar.iter_mut() {
                    if slot.is_some_and(|id| transferred_ids.contains(&id)) {
                        *slot = None;
                    }
                }
                for slot in inv.armor.iter_mut() {
                    if slot.is_some_and(|id| transferred_ids.contains(&id)) {
                        *slot = None;
                    }
                }
                if inv.weapon.is_some_and(|id| transferred_ids.contains(&id)) {
                    inv.weapon = None;
                }
                if inv.shield.is_some_and(|id| transferred_ids.contains(&id)) {
                    inv.shield = None;
                }
            }
            for item_id in &transferred_ids {
                live.item_world_ids.remove(item_id);
            }
            report.death_bags_spawned += 1;
        }
    }
    let _ = world.flush_pending_kill();
    // Stage 88.58: persist `live.tribes` + TribeSocial state to `.arktribe`
    // alongside the `.ark` flush whenever a save dir is bound.
    if let Some(dir) = live.tribe_save_dir.clone() {
        let _ = flush_tribes_to_dir(live, &dir);
    }
    capture_baselines(world, live);
    report
}

/// Stage 88.58: writes every live tribe (registry membership/governance plus
/// TribeSocial logs/governments/rank assignments) to `<tribe_id>.arktribe`
/// in `save_dir`, atomically (tmp + rename), so tribe renames, promotions/
/// kicks, governance changes and the capped 400-entry tribe log survive a
/// restart instead of evaporating with the in-memory dispatchers.
pub fn flush_tribes_to_dir(live: &LiveDispatchers, save_dir: &std::path::Path) -> Result<usize, String> {
    std::fs::create_dir_all(save_dir).map_err(|e| format!("create tribe save dir {}: {e}", save_dir.display()))?;
    let mut tids: Vec<i32> = live.tribes.tribes.keys().copied().filter(|&t| t > 0).collect();
    tids.sort_unstable();
    let mut written = 0usize;
    for tid in tids {
        let Some(tribe) = live.tribes.tribes.get(&tid) else { continue };
        let owner_name = live
            .combat
            .players
            .get(&tribe.owner_id)
            .map(|s| s.combatant.name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| format!("Player{}", tribe.owner_id));
        let mut tf = ArkTribe::new_minimal(tid, &tribe.name, tribe.owner_id as u32, &owner_name, "TheIsland");
        let mut member_ids: Vec<u64> = tribe.members.keys().copied().collect();
        member_ids.sort_unstable();
        if !member_ids.contains(&tribe.owner_id) {
            member_ids.insert(0, tribe.owner_id);
        }
        let member_names: Vec<String> = member_ids
            .iter()
            .map(|id| {
                live.combat
                    .players
                    .get(id)
                    .map(|s| s.combatant.name.clone())
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| format!("Player{id}"))
            })
            .collect();
        let admins: Vec<u32> = tribe
            .members
            .values()
            .filter(|m| m.is_admin)
            .map(|m| m.player_id as u32)
            .collect();
        let log: Vec<String> = live.tribe_social.logs.get(&tid).map(|q| q.iter().cloned().collect()).unwrap_or_default();
        let gov_state = live.tribe_social.governments.get(&tid).copied();
        let (pin_mode, dino_mode, struct_mode, taming_mode, unclaim_mode) = match gov_state {
            Some(g) => (g.pin_code_mode, g.dino_ownership_mode, g.structure_ownership_mode, g.dino_taming_mode, g.dino_unclaim_admin_only),
            None => (
                0,
                0,
                i32::from(!tribe.governance.tribe_owned_structures),
                0,
                i32::from(tribe.governance.only_admins_can_demolish),
            ),
        };
        let gov = StrProps {
            props: vec![
                StrProperty::new_i32("TribeGovern_PinCodeMode", pin_mode),
                StrProperty::new_i32("TribeGovern_DinoOwnership", dino_mode),
                StrProperty::new_i32("TribeGovern_StructureOwnership", struct_mode),
                StrProperty::new_i32("TribeGovern_DinoTamingMode", taming_mode),
                StrProperty::new_i32("TribeGovern_DinoUnclaimAdminOnly", unclaim_mode),
            ],
            end: ue_archive::ArkStr::new("None"),
        };
        let log_len = i32::try_from(log.len()).unwrap_or(i32::MAX);
        if let Some(root) = tf.container.root_mut() {
            let _ = root.properties.mutate_struct("TribeData", |td| {
                td.upsert(StrProperty::new_str("TribeName", &tribe.name));
                td.upsert(StrProperty::new_u32("OwnerPlayerDataID", tribe.owner_id as u32));
                td.upsert(StrProperty::new_i32("TribeId", tid));
                td.upsert(StrProperty::new_string_array("MembersPlayerName", &member_names));
                td.upsert(StrProperty::new_u32_array(
                    "MembersPlayerDataID",
                    &member_ids.iter().map(|id| *id as u32).collect::<Vec<_>>(),
                ));
                td.upsert(StrProperty::new_u32_array("TribeAdmins", &admins));
                td.upsert(StrProperty::new_bool("bSetGovernment", true));
                td.upsert(StrProperty::new_struct("TribeGovernment", "TribeGovernment", &gov));
                td.upsert(StrProperty::new_string_array("TribeLog", &log));
                td.upsert(StrProperty::new_i32("LogIndex", log_len));
                Ok(())
            });
        }
        let dest = save_dir.join(format!("{tid}.arktribe"));
        let tmp = save_dir.join(format!("{tid}.arktribe.{}.tmp", std::process::id()));
        std::fs::write(&tmp, tf.write()).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &dest).map_err(|e| format!("rename {} -> {}: {e}", tmp.display(), dest.display()))?;
        written += 1;
    }
    Ok(written)
}

fn write_dino_props(world: &mut World, oid: ObjectId, d: &DinoRecord) {
    // Wild dinos are never tracked, so this only runs for tamed records:
    // TargetingTeam is the stock >=50_000 team, and the saved
    // TamedTimeStamp is preserved (never clobbered with a constant).
    if !d.tamed {
        return;
    }
    set_str(world, oid, "TamedName", &d.name);
    set_i32(world, oid, "TargetingTeam", TAMED_TEAM_BASE + d.tribe_id as i32);
    set_f32(world, oid, "DinoImprintingQuality", d.imprint_quality);
    set_f32(world, oid, "BabyAge", d.baby_age);
    set_bool(world, oid, "bIsBaby", d.is_baby);
    set_bool(world, oid, "bEnableTamedMating", d.enable_mating);
    set_bool(world, oid, "bEnableTamedWandering", d.enable_wandering);
    set_bool(world, oid, "bIsNeutered", d.neutered);
    set_bool(world, oid, "bPreventMating", d.prevent_mating);
    set_bool(world, oid, "bEggBoosted", d.egg_boosted);
    set_bool(world, oid, "bHasRider", d.has_rider);
    set_bool(world, oid, "bIsFemale", d.sex == Sex::Female);
    set_f32(world, oid, "MatingProgress", d.mating_progress);
    set_f64(world, oid, "NextAllowedMatingTime", d.next_allowed_mating_time);
    set_u64(world, oid, "ImprinterPlayerDataID", d.imprint_player_id);
    set_f64(world, oid, "BabyNextCuddleTime", d.next_cuddle_time);
    set_u8(world, oid, "BabyCuddleType", d.cuddle_type);
    for i in 0..6 {
        set_indexed_u8(world, oid, "ColorSetIndices", i as i32, d.colors[i]);
    }
    set_i32(world, oid, "RandomMutationsFemale", d.mutations_female);
    set_i32(world, oid, "RandomMutationsMale", d.mutations_male);
    set_f32(world, oid, "BabyGestationProgress", d.gestation_progress);
    for i in 0..STAT_COUNT {
        set_indexed_u8(world, oid, "GestationEggNumberOfLevelUpPointsApplied", i as i32, d.gestation_wild_points[i] as u8);
    }
    for i in 0..6 {
        set_indexed_u8(world, oid, "GestationEggColorSetIndices", i as i32, d.gestation_colors[i]);
    }
    set_u8(world, oid, "GestationGenderOverride", match d.gestation_sex {
        Some(Sex::Female) => 1,
        Some(Sex::Male) => 2,
        _ => 0,
    });
    set_i32(world, oid, "GestationEggRandomMutationsFemale", d.gestation_mutations_female);
    set_i32(world, oid, "GestationEggRandomMutationsMale", d.gestation_mutations_male);
    set_f32(world, oid, "GestationEggTamedIneffectivenessModifier", d.gestation_tamed_ineffectiveness);
    set_i32(world, oid, "TameOrderGroup", i32::from(d.ordering_group));
    set_u32(world, oid, "TamerPlayerID", d.owner_player_id as u32);
    if world.objects().get_f32(oid, world.names(), "TamedTimeStamp").is_none_or(|v| v <= 0.0) {
        set_f32(world, oid, "TamedTimeStamp", world.clock().world_time_seconds() as f32);
    }
    // Stage 149-D: persist level/XP onto the dino's `MyCharacterStatusComponent`
    // subobject when the saved dino carries one (runtime-spawned dinos get a
    // fresh one in the flush loop) so cold reload reads the real values, not
    // species defaults. Existing saved dinos keep their exact saved object set.
    if let Some((status_id, _, _)) = crate::net_bridge::find_actor_status_subobject(world, oid) {
        set_i32(world, status_id, "BaseCharacterLevel", d.level.max(1) as i32);
        set_f32(world, status_id, "ExperiencePoints", d.xp);
        set_f32(world, status_id, "DinoImprintingQuality", d.imprint_quality);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn active_actor_count(world: &World) -> usize {
        world.objects().iter_ids().filter(|&id| world.objects().is_active(id)).count()
    }

    /// Stage 147-B: transient crates never hydrate as permanent structures,
    /// and a destroyed mapped structure is dropped by flush — never
    /// resurrected — across repeated hydrate/flush cycles (the
    /// `970 -> 1091 -> ... -> 1299` handover creep). A truly newly placed
    /// (unmapped) structure still spawns exactly once.
    #[test]
    fn crates_never_hydrate_and_destroyed_structures_never_resurrect_on_flush() {
        // Classifier-level guard.
        assert!(!is_structure_class("supplycrate_level03_c"));
        assert!(!is_structure_class("artifactcrate_1_c"));
        assert!(!is_structure_class("orbitalcrate_c"));
        assert!(is_structure_class("floor_wood_c"), "real structures still classify");

        let mut world = World::new();
        let foundation = world.spawn_actor("Floor_Wood_C", [0.0, 0.0, 100.0, 0.0, 0.0, 0.0]);
        let supply = world.spawn_actor("SupplyCrate_Level03_C", [1_000.0, 0.0, 100.0, 0.0, 0.0, 0.0]);
        let artifact = world.spawn_actor("ArtifactCrate_1_C", [2_000.0, 0.0, 100.0, 0.0, 0.0, 0.0]);
        // Crates classify as Structure kind in the store; hydration must
        // still skip them (managed by GameplayWorld's crate volumes).
        assert_eq!(world.objects().kind_of(supply), Some(ObjectKind::Structure));
        assert_eq!(world.objects().kind_of(artifact), Some(ObjectKind::Structure));

        let empty_profiles: HashMap<String, ArkProfile> = HashMap::new();
        let empty_tribes: HashMap<i32, ArkTribe> = HashMap::new();
        let mut live = LiveDispatchers::new();
        let report = hydrate_live_dispatchers_from_world(
            &world,
            &empty_profiles,
            &empty_tribes,
            &TribeRegistry::new(),
            &mut live,
        );
        assert_eq!(report.structures, 1, "only the foundation hydrates as a permanent structure");
        assert_eq!(live.structure_world.structures.len(), 1);
        let foundation_sid = *live
            .structure_world_ids
            .iter()
            .find(|(_, oid)| **oid == foundation)
            .expect("foundation mapped")
            .0;
        assert!(
            !live
                .structure_world
                .structures
                .values()
                .any(|s| crate::cdo_compiler::name_has_any_token(&s.class_name, &["supplycrate", "artifactcrate"])),
            "no crate may enter the permanent structure set"
        );

        // Destroy the mapped foundation outside the dispatcher (demolished /
        // decayed in-world), then flush twice: zero resurrection, the sid is
        // dropped from every live map, and the active world-object census is
        // strictly conserved (the two crates remain unmanaged world actors).
        assert!(world.destroy(foundation));
        world.flush_pending_kill();
        assert!(!world.objects().is_active(foundation));
        let census_after_destroy = active_actor_count(&world);

        let first = flush_live_mutations_to_world(&mut world, &mut live);
        assert_eq!(first.structures_spawned, 0, "inactive mapped oid must never respawn");
        assert!(!live.structure_world_ids.contains_key(&foundation_sid), "dropped mapping");
        assert!(!live.structure_world.structures.contains_key(&foundation_sid), "dropped live structure");
        assert_eq!(active_actor_count(&world), census_after_destroy, "flush 1 conserves the census");

        let second = flush_live_mutations_to_world(&mut world, &mut live);
        assert_eq!(second.structures_spawned, 0, "second flush must not resurrect the dropped sid either");
        assert_eq!(active_actor_count(&world), census_after_destroy, "flush 2 conserves the census");
        assert!(world.objects().is_active(supply) && world.objects().is_active(artifact));

        // A truly newly placed structure (no world mapping) still spawns
        // exactly once and is then mapped/tracked.
        let new_sid = 999_001u32;
        live.structure_world.structures.insert(
            new_sid,
            Structure::new(
                new_sid,
                "Campfire_C".to_string(),
                ark_gameplay::structures::StructureMaterial::Thatch,
                ark_gameplay::Vec3::new(500.0, 500.0, 100.0),
                7,
                0,
                100.0,
                false,
                0.0,
            ),
        );
        let third = flush_live_mutations_to_world(&mut world, &mut live);
        assert_eq!(third.structures_spawned, 1, "unmapped newly placed structure spawns once");
        let campfire_oid = live.structure_world_ids[&new_sid];
        assert!(world.objects().is_active(campfire_oid));
        let fourth = flush_live_mutations_to_world(&mut world, &mut live);
        assert_eq!(fourth.structures_spawned, 0, "mapped active structure never double-spawns");
        assert_eq!(live.structure_world_ids[&new_sid], campfire_oid);
    }

    #[test]
    fn overdue_survivor_stacks_settle_once_and_keep_their_fraction_on_rejoin() {
        let mut world = World::new();
        *world.clock_mut() = ark_world::WorldClock::from_save_game_time(10_000.0);
        let pawn = world.spawn_actor("PlayerPawnTest_Male_C", [0.0; 6]);
        assert!(world.set_prop_str(pawn, "OpenArkSteamId", "42"));
        let inv = world.spawn_actor("PrimalInventoryComponent", [0.0; 6]);
        assert!(world.objects_mut().set_outer(inv, pawn));
        let mut add = |class, qty, id| {
            let oid = world.spawn_actor(class, [0.0; 6]);
            assert!(set_obj_ref(&mut world, oid, "OwnerInventory", inv));
            set_item_net_id(&mut world, oid, id);
            set_u32(&mut world, oid, "ItemQuantity", qty);
            oid
        };
        let single = add("PrimalItemConsumable_CookedMeat_C", 1, 11);
        let stack = add("PrimalItemConsumable_RawMeat_C", 4, 12);
        let spoiled = add("PrimalItemConsumable_SpoiledMeat_C", 1, 13);
        set_i32(&mut world, single, "SlotIndex", 4);
        // Both deadlines are in the past. The second has missed one
        // full period plus half of another under the old multiplier.
        write_spoil_deadline(&mut world, single, 100.0, -10.0);
        write_spoil_deadline(&mut world, stack, 100.0, -150.0);
        let join = |world: &mut World| {
            let mut gp = GameplayWorld::new(ark_gameplay::ServerRules::default());
            gp.spawn_player_for_connection(world, 7, 42, "survivor".into(),
                NetworkGuid(71), NetworkGuid(72), [0.0; 3]);
            let p = &gp.players[&7];
            assert!(!p.hotbar_slots.contains_key(&11));
            assert_eq!(p.inventory.items.len(), 2);
            let raw = p.inventory.items.iter().find(|i| i.id == 12).unwrap();
            assert_eq!(raw.quantity, 2);
            assert_eq!(raw.remaining_spoil_time, 0.5 * p.inventory.item_spoiling_time(raw, gp.rules.global_spoiling_time_multiplier));
            assert_eq!(p.inventory.items.iter().find(|i| i.id == 13).unwrap().quantity, 4);
            gp
        };
        let mut gp = join(&mut world);
        assert_eq!(gp.items_spoiled, 3);
        gp.persist_player_to_world_and_profile(&mut world, 7, "TheIsland");
        assert!(!world.objects().is_active(single));
        assert_eq!(world.objects().get_u32(spoiled, world.names(), "ItemQuantity"), Some(4));
        assert_eq!(join(&mut world).items_spoiled, 0);
    }

    #[test]
    fn weapon_clip_delta_is_not_a_capacity_stat_or_an_inventory_quantity() {
        let mut world = World::new();
        let class = "PrimalItem_WeaponShotgun_C";
        let oid = world.spawn_actor(class, [0.0; 6]);
        assert!(set_u32(&mut world, oid, "WeaponClipAmmo", 5));
        let cdos = crate::cdo_compiler::CdoRegistry::new();
        let mut inv = FullInventory::new(10, 1000.0, ark_gameplay::inventory::ContainerSpoilPreset::PlayerOrGround);
        inv.inv.items.push(item_from_world(&world, oid, class, 42, &cdos));
        assert_eq!(inv.inv.items[0].weapon_clip_ammo, 5);
        assert_eq!(inv.inv.items[0].quantity, 1);
        let baseline = InventoryBaseline::capture(&inv);
        inv.inv.items[0].weapon_clip_ammo = 0;
        assert_ne!(baseline.items[&42], InventoryBaseline::capture(&inv).items[&42]);
        write_item_props(&mut world, oid, &inv.inv.items[0], None, false, None, false);
        assert_eq!(world.objects().get_u32(oid, world.names(), "WeaponClipAmmo"), Some(0));
    }

    #[test]
    fn saved_creation_time_is_preserved_hydration_to_writeback() {
        // Synthetic .ark item carrying CreationTime (stock compare
        // run-GyPPd6: the 2 shared consumables with a saved CreationTime
        // sent 743051.875 on the wire, i.e. this value PackTime-truncated).
        let mut world = World::new();
        let oid = world.spawn_actor("PrimalItemConsumable_RawMeat_C", [0.0; 6]);
        assert!(set_i32(&mut world, oid, "CustomItemID", 29));
        assert!(set_f64(&mut world, oid, "CreationTime", 743051.897020014));
        let cdos = crate::cdo_compiler::CdoRegistry::new();
        let item = item_from_world(&world, oid, "PrimalItemConsumable_RawMeat_C", 42, &cdos);
        assert_eq!(item.creation_time, Some(743051.897020014));

        // Delta-omitted in the save (stock default) hydrates as Some(0.0),
        // which the wire sender must send verbatim as 0.0.
        let oid2 = world.spawn_actor("PrimalItemArmor_ClothShirt_C", [0.0; 6]);
        let item2 = item_from_world(&world, oid2, "PrimalItemArmor_ClothShirt_C", 43, &cdos);
        assert_eq!(item2.creation_time, Some(0.0));

        // Write-back: non-zero creation times round-trip, zero stays omitted
        // exactly like a stock delta-save.
        let out = world.spawn_actor("PrimalItemConsumable_RawMeat_C", [0.0; 6]);
        write_item_props(&mut world, out, &item, None, false, None, false);
        assert_eq!(world.objects().get_i32(out, world.names(), "CustomItemID"), Some(29));
        assert_eq!(get_f64(&world, out, "CreationTime"), Some(743051.897020014));
        let out2 = world.spawn_actor("PrimalItemArmor_ClothShirt_C", [0.0; 6]);
        write_item_props(&mut world, out2, &item2, None, false, None, false);
        assert_eq!(get_f64(&world, out2, "CreationTime"), None);
    }

    #[test]
    fn creation_time_mutation_is_in_inventory_baseline() {
        let mut inv = FullInventory::new(10, 1000.0, ark_gameplay::inventory::ContainerSpoilPreset::PlayerOrGround);
        let mut item = PrimalItem::resource(7, "PrimalItemConsumable_RawMeat_C", 1, 100, 0.1);
        item.creation_time = Some(743051.897020014);
        inv.inv.items.push(item.clone());
        let before = InventoryBaseline::capture(&inv);
        inv.inv.items[0].creation_time = Some(743052.5);
        let after = InventoryBaseline::capture(&inv);
        assert_ne!(before.items[&7], after.items[&7], "creation-time change must flush");
        inv.inv.items[0].creation_time = item.creation_time;
        assert_eq!(before.items[&7], InventoryBaseline::capture(&inv).items[&7]);
    }
}
