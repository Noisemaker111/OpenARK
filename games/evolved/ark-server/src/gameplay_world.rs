//! Hydrates and steps `ark-gameplay`, `ark-ai`, `ark-movement`, and `ark-bpvm` state
//! synchronized with `ark-world`'s compact `ObjectStore`.

pub(crate) mod flight;

use ark_ai::dino_ai::{
    DEFAULT_FLYER_MAX_ALT_CM, DEFAULT_FLYER_MIN_ALT_CM, DinoAIController, DinoAiConfig,
    DinoAttackEvent, DinoHabitat, DinoTemperament, StasisManager, UnstasisCaster,
};
use ark_ai::math::Vec3 as AiVec3;
use ark_ai::perception::{ActorId as AiActorId, PerceivableActor, TargetingTeam};
use ark_bp_thunks::ArkNativeHost;
use ark_bpvm::program::CompiledFunction;
use ark_bpvm::value::{ObjectId as VmObjectId, Value as VmValue};
use ark_bpvm::{Vm, VmHost};
use ark_gameplay::buffs::BuffContainer;
use ark_gameplay::combat::{ArmorConfig, DamageInput, DamageTypeConfig, apply_damage_to_status};
use ark_gameplay::inventory::{ContainerSpoilPreset, Inventory, PrimalItem};
use ark_gameplay::spawners::{DifficultyConfig, NpcSpawnEntry, NpcZoneManager};
use ark_gameplay::status::{
    CharacterStatus, STAT_COUNT, Stat, StatMultipliers, StatusSpeciesDefaults, StatusTickInput,
    XpRamp, XpType,
};
use ark_gameplay::structures::{Structure, StructureId, StructureMaterial, TribeGovernance, TribeRegistry};
use ark_gameplay::{DeterministicRng, Rotator as GpRotator, ServerRules, Vec3 as GpVec3};
use ark_handover::parity_probe::{DINO_FLAG_FLYER, DINO_FLAG_WATER, META_FLAGS_PREFIX};
use ark_mods_runtime::ModRuntime;
use ark_mods_runtime::ini::ServerConfig;
use ark_mods_runtime::profiles::{ArkProfile, ArkTribe, StrProps, StrProperty};
use ark_movement::collision::CollisionQuery;
use ark_movement::component::CharacterMovement;
use ark_movement::config::{MovementConfig, NetworkConfig};
use ark_movement::math::Vec3 as MoveVec3;
use ark_movement::server_move::{ReconcileOutcome, ServerMoveInput, ServerPredictionData};
use ark_movement::types::{CapsuleShape, MovementMode};
use ark_physics::channel::{CollisionChannel, QueryFilter as PhysQueryFilter};
use ark_physics::geometry::GeometryStore;
use ark_physics::math::{Quat as PhysQuat, Vec3 as PhysVec3};
use ark_physics::scene::StaticSceneBuilder;
use ark_server_net::netguid::NetworkGuid;
use ark_world::store::{ObjectId, ObjectKind, SavedObjRef};
use ark_world::{TickConfig, TickGroup, TickId, World};
use ue_archive::tagged::{Property as TaggedProp, Tag as TaggedTag};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;

use crate::physics_bridge::PhysicsWorld;

mod day_cycle;
mod friendly;
mod saved_weapon;

/// Well-known `TickScheduler` callback tags distinguishing subsystem tick registrations.
pub mod tick_tags {
    pub const DINO_AI: u32 = 1;
    pub const PLAYER_MOVEMENT: u32 = 2;
    pub const CHARACTER_STATUS: u32 = 3;
    pub const BLUEPRINT_SINGLETON: u32 = 4;
}

/// Well-known `FTimerManager` callback IDs for periodic world maintenance
/// (high range reserved so Blueprint `SetTimer` callback IDs starting at 1 never collide).
pub mod timer_ids {
    pub const SPOILAGE_PASS: u64 = 0xFFFF_0001;
    pub const STRUCTURE_DECAY_PASS: u64 = 0xFFFF_0002;
    pub const SPAWNER_REPLENISH: u64 = 0xFFFF_0003;
    pub const AUTO_SAVE: u64 = 0xFFFF_0004;
}

/// A learned recipe has its own persistent identity and item metadata.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SavedEngram {
    pub class: String,
    pub id: u64,
    pub creation_time: f64,
    pub custom_item_id: i32,
    pub slot: Option<u8>,
    pub quantity: u32,
    pub durability: f32,
    pub base_durability: f32,
}

/// Live connected player pawn state combining `ark-world`, `ark-movement`, `ark-gameplay`, and `ark-server-net`.
pub struct LivePlayer {
    pub connection_id: u32,
    pub steam_id: u64,
    pub player_name: String,
    pub targeting_team: i32,
    pub tribe_name: String,
    pub world_pawn_id: ObjectId,
    pub world_controller_id: ObjectId,
    pub world_inventory_id: ObjectId,
    pub net_pawn_guid: NetworkGuid,
    pub net_controller_guid: NetworkGuid,
    pub mounted_dino: Option<ObjectId>,
    pub mounted_dino_guid: Option<NetworkGuid>,
    /// Ridden dino's own CMC prediction state (sibling of `movement` for
    /// the survivor pawn; see `mounted_movement`).
    pub mounted_state: Option<crate::mounted_movement::MountedMoveState>,
    /// True once the client sent any `arkmods ...` command (OpenARK payload present), so a
    /// seamless handover can use `ClientRunLocalConsoleCommand("arkmods reconnect ...")`.
    pub arkmods_capable: bool,
    pub movement: CharacterMovement,
    pub prediction: ServerPredictionData,
    pub status: CharacterStatus,
    pub buffs: BuffContainer,
    pub inventory: Inventory,
    /// Original `.ark` `ObjectId` for restored/persisted items so `Rust -> C++` saves keep
    /// stock `PrimalItem` actors (and `PrimalInventoryBP_Player_C::InventoryItems` indices) intact.
    pub item_world_ids: HashMap<u64, ObjectId>,
    pub hotbar_slots: HashMap<u64, u8>,
    pub equipped_item_id: Option<u64>,
    pub unlocked_engrams: Vec<String>,
    pub engram_points_remaining: i32,
    pub server_moves_processed: u64,
    pub server_moves_corrected: u64,
    /// Last positional check, before the static-map fallback rewrites a
    /// correction. Keep the measured error distinct from the final reply.
    pub last_position_check: Option<(f32, f32, bool)>,
    pub is_running: bool,
    pub move_diag_logged: u8,
    /// Total thermal insulation against cold: saved `LastHypothermalCharacterInsulationValue`
    /// plus Fortitude (`max_values[TemperatureFortitude] * 2.29`), matching stock replication.
    pub hypo_insulation: f32,
    /// Total thermal insulation against heat: saved `LastHyperthermalCharacterInsulationValue`
    /// plus Fortitude (`max_values[TemperatureFortitude] * 2.30`), matching stock replication.
    pub hyper_insulation: f32,
    /// In-character name from `.arkprofile` `PlayerCharacterName` (e.g. `"Human"`),
    /// falling back to the connection `player_name`.
    pub character_name: String,
    /// Platform profile (Steam persona) name, e.g. `"Jon"` — `.arkprofile` `PlayerName`
    /// when present, else the connection `player_name`.
    pub platform_profile_name: String,
    /// Saved pawn `BodyColors[0..3]` (`LinearColor` RGBA), defaulting to stock skin tones.
    pub body_colors: [[f32; 4]; 3],
    /// Saved pawn `PercentOfFullFacialHairGrowth` (default `0.25`).
    pub facial_hair_growth: f32,
    /// Saved pawn `PercentOfFullHeadHairGrowth` (default `0.25`).
    pub head_hair_growth: f32,
    /// All learned recipe items in this survivor's inventory.
    pub saved_engram_items: Vec<SavedEngram>,
    /// `PlayerState_TotalEngramPoints` from `.arkprofile` (`0` for fresh survivors).
    pub total_engram_points: i32,
    /// `PlayerState_PurchasedEngramPoints` from `.arkprofile`.
    pub purchased_engram_points: i32,
    /// `SpawnDayNumber` from `.arkprofile` when present, else the live `GameplayWorld::day_number`.
    pub spawn_day_number: i32,
    /// `SpawnDayTime` from `.arkprofile` when present, else the live world day time.
    pub spawn_day_time: f32,
    /// Live item id of the restored equipped weapon, resolved by matching the saved
    /// pawn `CurrentWeapon` reference to an inventory item's `AssociatedWeapon`.
    pub restored_weapon_item_id: Option<u64>,
    /// Hotbar slot -> item class for slots `0..10` (from `.arkprofile` + occupied saved slots).
    pub default_slot_classes: [Option<String>; 10],
    /// Hotbar slot -> engram shortcut flag (`1` = engram shortcut, from `.arkprofile`).
    pub default_slot_engrams: [u8; 10],
}

/// Stock fresh-survivor inventory: only the Specimen Implant (`PrimalItem_StartingNote_C`,
/// `BaseItemWeight 0.01`) — verified against Stock C++ v361.7 `wire-diff` minute-0 traffic,
/// where a brand-new survivor carries nothing else and equips bare fists (`WeapFists_C`).
pub const FRESH_SURVIVOR_ITEM_CLASS: &str = "PrimalItem_StartingNote_C";

/// Stock solo-player `TargetingTeam == LinkedPlayerDataID` (a survivor with no tribe rides
/// under their own `PlayerDataID`, never a fabricated tribe-band id).
pub fn solo_targeting_team(player_data_id: u64) -> i32 {
    let team = player_data_id as u32 as i32;
    if team == 0 { 1 } else { team }
}

// PlayerPawnTest.CharMoveComp.MaxWalkSpeed and RunningSpeedModifier.
const SURVIVOR_WALK_SPEED: f32 = 492.8;
const SURVIVOR_RUNNING_MODIFIER: f32 = 1.81;

impl LivePlayer {
    /// APrimalCharacter::GetMaxSpeedModifier uses the current status,
    /// including injury, exhaustion and inventory encumbrance.
    pub fn effective_max_walk_speed(&self) -> f32 {
        SURVIVOR_WALK_SPEED * self.speed_modifier(false)
    }

    fn speed_modifier(&self, swimming: bool) -> f32 {
        let run_mult = if self.is_running { SURVIVOR_RUNNING_MODIFIER } else { 1.0 };
        run_mult * self.status.movement_speed_modifier(swimming)
    }

    pub(crate) fn refresh_movement_speed(&mut self) {
        // CalcVelocity caps reverse speed against unmodified MaxWalkSpeed.
        // ServerSetRunning and ServerMove both refresh the same multiplier.
        self.movement.config.character_speed_multiplier =
            self.speed_modifier(self.movement.movement_mode == MovementMode::Swimming);
    }
}

/// Outcome of a crafting RPC (`ServerCraftItem`).
#[derive(Clone, Debug)]
pub struct CraftOutcome {
    pub crafted_item: PrimalItem,
    pub consumed_updates: Vec<(u64, u32)>,
    pub removed_item_ids: Vec<u64>,
}

/// Outcome of `ShooterCharacter::ServerCheckDrinkingWater` (drink when submerged, else
/// gather a nearby foliage node on dry land).
#[derive(Clone, Debug)]
pub enum DrinkingWaterOutcome {
    Refilled { water: f32 },
    Harvested { items_added: Vec<PrimalItem> },
    NoEffect,
}

/// Outcome of a melee combat or harvest swing (`ServerStartWeaponFire` / `ServerMultiUse`).
#[derive(Clone, Debug)]
pub enum MeleeHarvestOutcome {
    HitDino {
        dino_id: ObjectId,
        damage_dealt: f32,
        new_health: f32,
        killed: bool,
        loot_added: Vec<PrimalItem>,
    },
    Harvested {
        items_added: Vec<PrimalItem>,
    },
    NoEffect,
}

/// Stock ocean surface Z (cm) used for hard water-habitat clamping at stasis wake
/// (Stage 150-A): strictly-water species (`DinoHabitat::Aquatic` at classification
/// time) upgrade to `DinoHabitat::Water` with this ceiling so `ark-ai`'s hard clamp
/// keeps them underwater. Kept out of `classify_wild_dino` / `wild_dino_ai_config`
/// (existing Stage 149-D pins) — the upgrade happens once, at wake.
pub const WATER_SURFACE_Z_CM: f32 = -14_250.0;

/// Sea level Z (cm) used by dry-ground `E` pickup gating (`ppos[2] > WATER_LEVEL_Z + 10.0`).
pub const WATER_LEVEL_Z: f32 = WATER_SURFACE_Z_CM;

/// Minimum submersion depth (cm) below `WATER_SURFACE_Z_CM` for water dinos at wake.
pub const WATER_MIN_DEPTH_CM: f32 = 80.0;

/// The hard-clamped water habitat every aquatic dino upgrades to at wake.
pub fn water_habitat() -> DinoHabitat {
    DinoHabitat::Water {
        surface_z: WATER_SURFACE_Z_CM,
        min_depth_cm: WATER_MIN_DEPTH_CM,
    }
}

/// Upgrades a legacy `Aquatic` habitat to the hard-clamped `Water` habitat; all
/// other habitats pass through unchanged.
pub fn upgrade_aquatic_habitat(habitat: DinoHabitat) -> DinoHabitat {
    if matches!(habitat, DinoHabitat::Aquatic) {
        water_habitat()
    } else {
        habitat
    }
}

/// What a cooked `.umap` instanced-mesh node can be harvested for, classified from
/// its mesh path at boot (Stage 150-A).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HarvestNodeKind {
    Tree,
    Rock,
    OreRock,
    Bush,
}

/// Classifies one cooked instanced mesh path into a harvestable node kind, or
/// `None` for purely decorative meshes (grass tufts, debris, non-harvest props).
pub fn classify_harvest_mesh(mesh_path: &str) -> Option<HarvestNodeKind> {
    match crate::cdo_compiler::harvest_mesh_word_kind(mesh_path) {
        crate::cdo_compiler::HarvestMeshKind::OreRock => Some(HarvestNodeKind::OreRock),
        crate::cdo_compiler::HarvestMeshKind::Rock => Some(HarvestNodeKind::Rock),
        crate::cdo_compiler::HarvestMeshKind::Tree => Some(HarvestNodeKind::Tree),
        crate::cdo_compiler::HarvestMeshKind::Bush => Some(HarvestNodeKind::Bush),
        crate::cdo_compiler::HarvestMeshKind::None => None,
    }
}

/// Harvestable swing damage a tool deals to a foliage node per swing (fists = 1.0x).
/// Cooked `WeaponTemplate` CDO values are used by `GameplayWorld` when content is mounted;
/// this free function preserves the exact class-stem fallback table for headless callers.
pub fn harvest_tool_efficiency(equipped_class: Option<&str>) -> f32 {
    crate::cdo_compiler::fallback_harvest_tool_efficiency(equipped_class)
}

/// One harvestable cooked `.umap` foliage/rock instance with depleting health.
#[derive(Clone, Debug)]
pub struct HarvestNode {
    pub mesh_path: String,
    pub pos: [f32; 3],
    pub kind: HarvestNodeKind,
    pub health: f32,
    pub max_health: f32,
    /// World time (s) at which a depleted node respawns; `0.0` while alive.
    pub respawn_at: f64,
}

impl HarvestNode {
    fn new(mesh_path: String, pos: [f32; 3], kind: HarvestNodeKind) -> Self {
        let max_health = match kind {
            HarvestNodeKind::Tree => 100.0,
            HarvestNodeKind::Rock | HarvestNodeKind::OreRock => 150.0,
            HarvestNodeKind::Bush => 45.0,
        };
        Self {
            mesh_path,
            pos,
            kind,
            health: max_health,
            max_health,
            respawn_at: 0.0,
        }
    }

    /// Restores a depleted node whose respawn time has passed; returns whether it did.
    fn refresh(&mut self, now: f64) -> bool {
        if self.respawn_at > 0.0 && now >= self.respawn_at {
            self.health = self.max_health;
            self.respawn_at = 0.0;
            true
        } else {
            false
        }
    }
}

/// Seconds a depleted harvest node stays bare before respawning (stock ~15 min).
pub const HARVEST_NODE_RESPAWN_SECS: f64 = 900.0;

/// Compact spatial index over every harvestable cooked `.umap` instance: coarse
/// 500 cm grid buckets keep radius queries O(bucket) even with 100k+ instances.
#[derive(Clone, Debug)]
pub struct FoliageHarvestIndex {
    pub nodes: Vec<HarvestNode>,
    grid: HashMap<(i32, i32, i32), Vec<usize>>,
    cell_cm: f32,
}

impl Default for FoliageHarvestIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl FoliageHarvestIndex {
    pub fn new() -> Self {
        Self {
            nodes: Vec::new(),
            grid: HashMap::new(),
            cell_cm: 500.0,
        }
    }

    /// Builds the index from cooked `(mesh_path, world_pos)` instances, keeping only
    /// harvestable kinds (see [`classify_harvest_mesh`]).
    ///
    /// Deduplicates `classify_harvest_mesh` per unique mesh path: a full map carries
    /// ~500k foliage instances across ~150 unique meshes, so memoizing avoids ~30s of
    /// redundant tokenization during boot.
    pub fn from_instances(instances: impl IntoIterator<Item = (String, [f32; 3])>) -> Self {
        let mut index = Self::new();
        let mut kind_cache: HashMap<String, _> = HashMap::new();
        for (mesh_path, pos) in instances {
            let kind = if let Some(&cached) = kind_cache.get(&mesh_path) {
                cached
            } else {
                let classified = classify_harvest_mesh(&mesh_path);
                kind_cache.insert(mesh_path.clone(), classified);
                classified
            };
            if let Some(kind) = kind {
                let idx = index.nodes.len();
                index.nodes.push(HarvestNode::new(mesh_path, pos, kind));
                index.grid.entry(index.cell_of(pos)).or_default().push(idx);
            }
        }
        index
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    fn cell_of(&self, pos: [f32; 3]) -> (i32, i32, i32) {
        (
            (pos[0] / self.cell_cm).floor() as i32,
            (pos[1] / self.cell_cm).floor() as i32,
            (pos[2] / self.cell_cm).floor() as i32,
        )
    }

    /// Inserts one instance if its mesh classifies as harvestable; returns whether kept.
    pub fn insert_instance(&mut self, mesh_path: &str, pos: [f32; 3]) -> bool {
        let Some(kind) = classify_harvest_mesh(mesh_path) else {
            return false;
        };
        let idx = self.nodes.len();
        self.nodes.push(HarvestNode::new(mesh_path.to_string(), pos, kind));
        self.grid.entry(self.cell_of(pos)).or_default().push(idx);
        true
    }

    /// Nearest alive node within cylinder reach of `pos` at world time `now`: horizontal
    /// distance `<= radius_cm` and `|dz| <= radius_cm.max(600.0)` (giant jungle trees have
    /// 150-250 cm trunks with pivots 250-450 cm below/above the player capsule). Depleted
    /// nodes whose respawn time passed are restored lazily here.
    pub fn nearest_alive(&mut self, pos: [f32; 3], radius_cm: f32, now: f64) -> Option<usize> {
        let vertical_reach = radius_cm.max(600.0);
        let lo = self.cell_of([
            pos[0] - radius_cm,
            pos[1] - radius_cm,
            pos[2] - vertical_reach,
        ]);
        let hi = self.cell_of([
            pos[0] + radius_cm,
            pos[1] + radius_cm,
            pos[2] + vertical_reach,
        ]);
        let r2 = radius_cm * radius_cm;
        let mut best: Option<(f32, usize)> = None;
        for cx in lo.0..=hi.0 {
            for cy in lo.1..=hi.1 {
                for cz in lo.2..=hi.2 {
                    let Some(bucket) = self.grid.get(&(cx, cy, cz)) else {
                        continue;
                    };
                    for &idx in bucket {
                        let node = &mut self.nodes[idx];
                        node.refresh(now);
                        if node.health <= 0.0 {
                            continue;
                        }
                        let dx = node.pos[0] - pos[0];
                        let dy = node.pos[1] - pos[1];
                        let dz = node.pos[2] - pos[2];
                        if dz.abs() > vertical_reach {
                            continue;
                        }
                        let horiz_d2 = dx * dx + dy * dy;
                        if horiz_d2 <= r2 && best.is_none_or(|(bd2, _)| horiz_d2 < bd2) {
                            best = Some((horiz_d2, idx));
                        }
                    }
                }
            }
        }
        best.map(|(_, idx)| idx)
    }

    /// Diagnostic helper: nearest harvest node within `max_horiz_cm` horizontally of `pos`,
    /// ignoring Z reach and health. Returns `(node, horizontal_distance_cm, |dz|_cm)`.
    pub fn nearest_any_diag(
        &self,
        pos: [f32; 3],
        max_horiz_cm: f32,
    ) -> Option<(&HarvestNode, f32, f32)> {
        let max2 = max_horiz_cm * max_horiz_cm;
        let mut best: Option<(f32, usize)> = None;
        for (idx, node) in self.nodes.iter().enumerate() {
            let dx = node.pos[0] - pos[0];
            let dy = node.pos[1] - pos[1];
            let horiz_d2 = dx * dx + dy * dy;
            if horiz_d2 <= max2 && best.is_none_or(|(bd2, _)| horiz_d2 < bd2) {
                best = Some((horiz_d2, idx));
            }
        }
        best.map(|(hz2, idx)| {
            let node = &self.nodes[idx];
            (node, hz2.sqrt(), (node.pos[2] - pos[2]).abs())
        })
    }

    /// Applies swing damage to one node; at zero health it depletes and schedules its
    /// respawn. Returns remaining health.
    pub fn apply_harvest_damage(&mut self, idx: usize, damage: f32, now: f64) -> f32 {
        let Some(node) = self.nodes.get_mut(idx) else {
            return 0.0;
        };
        node.refresh(now);
        node.health = (node.health - damage).max(0.0);
        if node.health <= 0.0 && node.respawn_at <= 0.0 {
            node.respawn_at = now + HARVEST_NODE_RESPAWN_SECS;
        }
        node.health
    }

    /// Restores every node whose respawn time passed; returns how many revived.
    pub fn refresh_respawned(&mut self, now: f64) -> usize {
        let mut revived = 0usize;
        for node in &mut self.nodes {
            if node.refresh(now) {
                revived += 1;
            }
        }
        revived
    }
}

/// Fallback harvest yields per node kind — used only when no cooked harvest
/// component CDO resolves (unit tests / unmounted content). Quantities are
/// per-swing base amounts before tool efficiency and server multipliers.
fn harvest_table_yields(kind: HarvestNodeKind, pos: [f32; 3]) -> Vec<(String, f32)> {
    let owned = |pairs: &[(&str, f32)]| -> Vec<(String, f32)> {
        pairs.iter().map(|(c, q)| (c.to_string(), *q)).collect()
    };
    match kind {
        HarvestNodeKind::Tree => owned(&[
            ("PrimalItemResource_Wood_C", 3.0),
            ("PrimalItemResource_Thatch_C", 4.0),
        ]),
        HarvestNodeKind::Rock => owned(&[
            ("PrimalItemResource_Stone_C", 2.0),
            ("PrimalItemResource_Flint_C", 1.0),
        ]),
        HarvestNodeKind::OreRock => owned(&[
            ("PrimalItemResource_Stone_C", 2.0),
            ("PrimalItemResource_Metal_C", 1.0),
            ("PrimalItemResource_Crystal_C", 1.0),
            ("PrimalItemResource_Obsidian_C", 1.0),
        ]),
        HarvestNodeKind::Bush => {
            const BERRIES: &[&str] = &[
                "PrimalItemConsumable_NarcoBerry_C",
                "PrimalItemConsumable_AmarBerry_C",
                "PrimalItemConsumable_TintoBerry_C",
                "PrimalItemConsumable_MejoBerry_C",
                "PrimalItemConsumable_AzulBerry_C",
                "PrimalItemConsumable_StimBerry_C",
            ];
            let h = (pos[0].to_bits()
                ^ pos[1].to_bits().rotate_left(7)
                ^ pos[2].to_bits().rotate_left(13)) as usize;
            vec![
                ("PrimalItemResource_Fibers_C".to_string(), 3.0),
                (BERRIES[h % BERRIES.len()].to_string(), 2.0),
            ]
        }
    }
}

/// Outcome of placing a structure (`ServerRequestPlaceStructure`).
#[derive(Clone, Debug)]
pub struct PlacedStructureOutcome {
    pub world_id: ObjectId,
    pub structure_class: String,
    pub location: [f32; 3],
    pub rotation: [f32; 3],
    pub consumed_item_id: Option<u64>,
    pub remaining_item_qty: u32,
}

/// Outcome of taming a wild dino (`tame_dino`).
#[derive(Clone, Debug)]
pub struct TamedDinoOutcome {
    pub world_id: ObjectId,
    pub class_name: String,
    pub targeting_team: i32,
    pub tamer_string: String,
    pub tamed_name: String,
    pub owner_name: String,
    pub owner_id: i32,
    pub location: [f32; 3],
}

/// Outcome of transferring an item between player inventory and a remote container/dino inventory.
#[derive(Clone, Debug)]
pub struct InventoryTransferOutcome {
    pub moved_item: PrimalItem,
    pub source_item_id: u64,
    pub source_remaining_qty: u32,
    pub merged: Vec<(u64, u32)>,
    pub added: Vec<PrimalItem>,
    pub replenished_slots: Vec<(u64, u8)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TransferDirection {
    Deposit,
    Withdraw,
}

impl LivePlayer {
    pub(crate) fn transfer_stack(
        &mut self,
        remote: &mut Inventory,
        direction: TransferDirection,
        item_id: u64,
        requested_qty: i32,
        global_spoil: f32,
        next_id: &mut u64,
    ) -> Option<InventoryTransferOutcome> {
        let (source, dest) = match direction {
            TransferDirection::Deposit => (&mut self.inventory, remote),
            TransferDirection::Withdraw => (remote, &mut self.inventory),
        };
        let limit = if requested_qty <= 0 { u32::MAX } else { requested_qty as u32 };
        let change = source.transfer_stack_to(dest, item_id, limit, global_spoil, Some(next_id))?;
        // Slot and equip references must name an actual receiving stack.
        let mut moved_item = if let Some(item) = change.added.last() {
            item.clone()
        } else {
            let first = change.merged[0].0;
            dest.items.iter().find(|it| it.id == first).unwrap().clone()
        };
        moved_item.quantity = change.quantity;
        if direction == TransferDirection::Deposit && change.remaining == 0 {
            self.hotbar_slots.remove(&item_id);
            if self.equipped_item_id == Some(item_id) {
                self.equipped_item_id = None;
            }
        }
        // UPrimalItem checks the player state's default slot classes as
        // each new stack arrives. A quantity merge does not add an item.
        let mut replenished_slots = Vec::new();
        if direction == TransferDirection::Withdraw {
            for item in &change.added {
                if let Some(index) = self.default_slot_classes.iter().enumerate().find_map(|(i, class)| {
                    // Preserve the full saved reference for replication. The
                    // inventory stores only the generated class's leaf name.
                    (class.as_deref().is_some_and(|name| {
                        let leaf = crate::net_bridge::parse_blueprint_ref(name).map_or(name, |(_, cls)| cls);
                        leaf.eq_ignore_ascii_case(&item.class_name)
                    })
                        && (!item.is_engram || self.default_slot_engrams[i] != 0)
                        && !self.hotbar_slots.values().any(|&slot| slot as usize == i))
                        .then_some(i as u8)
                }) {
                    self.hotbar_slots.insert(item.id, index);
                    replenished_slots.push((item.id, index));
                }
            }
        }
        Some(InventoryTransferOutcome {
            moved_item,
            source_item_id: item_id,
            source_remaining_qty: change.remaining,
            merged: change.merged,
            added: change.added,
            replenished_slots,
        })
    }
}

/// Restored persistent player state loaded from `.ark` v9 + `.arkprofile` on rejoin.
#[derive(Clone, Debug)]
pub struct RestoredPlayerState {
    pub existing_pawn_id: Option<ObjectId>,
    pub existing_inv_id: Option<ObjectId>,
    /// Exact stock `PlayerDataID` from `<steam_id>.arkprofile` (or the saved pawn's
    /// `LinkedPlayerDataID`), preserved verbatim on re-save so `C++ -> Rust -> C++` keeps
    /// matching the same survivor pawn. `None` only for Rust-native saves with no profile ID.
    pub player_data_id: Option<u64>,
    pub location: [f32; 3],
    pub rotation: [f32; 3],
    pub extra_level: u16,
    pub xp: f32,
    pub level_up_points: [u8; STAT_COUNT],
    pub engram_points_remaining: i32,
    pub unlocked_engrams: Vec<String>,
    pub items: Vec<(PrimalItem, Option<u8>, Option<f32>)>,
    pub equipped: Vec<(PrimalItem, ObjectId, Option<f32>)>,
    pub item_world_ids: Vec<(u64, ObjectId)>,
    /// Exact saved `CurrentStatusValues[0..12]` from the pawn's status component
    /// (Food/Water/Health/Stamina/...), applied after `rescale_all_max_stats`.
    pub current_status_values: Option<[f32; STAT_COUNT]>,
    /// Saved `LastHypothermalCharacterInsulationValue` (clothing component; Fortitude
    /// is added on spawn).
    pub hypo_insulation_saved: f32,
    /// Saved `LastHyperthermalCharacterInsulationValue` (clothing component).
    pub hyper_insulation_saved: f32,
    /// `.arkprofile` `PlayerCharacterName` (e.g. `"Human"`); empty when absent.
    pub character_name: String,
    /// `.arkprofile` `PlayerName` (Steam persona, e.g. `"Jon"`); empty when absent.
    pub platform_profile_name: String,
    /// Saved pawn `BodyColors[0..3]`, or stock defaults when absent.
    pub body_colors: [[f32; 4]; 3],
    /// Saved pawn `PercentOfFullFacialHairGrowth` (default `0.25`).
    pub facial_hair_growth: f32,
    /// Saved pawn `PercentOfFullHeadHairGrowth` (default `0.25`).
    pub head_hair_growth: f32,
    /// All learned recipe items in this survivor's inventory.
    pub saved_engram_items: Vec<SavedEngram>,
    /// `PlayerState_TotalEngramPoints` from `.arkprofile`.
    pub total_engram_points: i32,
    /// `PlayerState_PurchasedEngramPoints` from `.arkprofile`.
    pub purchased_engram_points: i32,
    /// `SpawnDayNumber` from `.arkprofile` when present.
    pub spawn_day_number: Option<i32>,
    /// `SpawnDayTime` from `.arkprofile` when present.
    pub spawn_day_time: Option<f32>,
    /// Saved item id of the equipped weapon: pawn `CurrentWeapon` matched against
    /// item `AssociatedWeapon` references on the saved inventory.
    pub restored_weapon_item_id: Option<u64>,
    /// Hotbar slot -> item class for slots `0..10` (from `.arkprofile` + occupied saved slots).
    pub default_slot_classes: [Option<String>; 10],
    /// Hotbar slot -> engram shortcut flag (`1` = engram shortcut, from `.arkprofile`).
    pub default_slot_engrams: [u8; 10],
}

/// Hydration telemetry produced during boot phase `hydrate_gameplay`.
#[derive(Clone, Debug, Default)]
pub struct HydrationReport {
    pub total_world_objects: usize,
    pub dinos_hydrated: usize,
    pub tamed_dinos: usize,
    pub wild_dinos: usize,
    pub structures_hydrated: usize,
    pub items_hydrated: usize,
    pub status_components_hydrated: usize,
    pub inventories_hydrated: usize,
    pub spawners_hydrated: usize,
    pub profiles_loaded: usize,
    pub tribes_loaded: usize,
    pub tick_functions_registered: usize,
    pub timers_scheduled: usize,
    pub unhandled_classes: BTreeMap<String, u64>,
}

/// Compact stasised dino descriptor (32 bytes vs ~4 KiB full `DinoAIController`).
/// Promoted lazily to a live `DinoAIController` when an `UnstasisCaster` enters 250 m
/// (`AWorldSettings::ShouldStasis` / `WILD_AI_WAKE`).
#[derive(Clone, Copy, Debug)]
pub struct StasisedDino {
    pub pos: [f32; 3],
    pub team: TargetingTeam,
    pub is_tamed: bool,
    pub owner_tribe: Option<u32>,
    pub is_herbivore_flee: bool,
    /// Species habitat from `classify_wild_dino` (aquatic dinos never ground-snap onto land).
    pub habitat: DinoHabitat,
    pub is_land_walker: bool,
    pub bad_floor_penetrations: u8,
    pub ground_clearance_z: Option<f32>,
    pub stasis_mult: f32,
    pub tick_id: Option<TickId>,
}

/// Wild-dino temperament + habitat derived from the species Blueprint class name.
/// Unknown species classify as `Passive` (never carnivore): the previous binary
/// `is_herbivore_flee ? flee : carnivore` wake turned Coelacanth fish, Salmon,
/// Trilobites, Dodos and Turtles into land-chasing carnivores (Stage 149-D).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DinoClassification {
    pub temperament: DinoTemperament,
    pub habitat: DinoHabitat,
}

/// Classifies a wild dino Blueprint class (`Coel_Character_BP_C`, `Rex_Character_BP_C`, ...)
/// into stock temperament + habitat. Lists are deliberately conservative: only species
/// known to actively hunt in ASE are `Carnivore`; everything unknown is `Passive`.
pub fn classify_wild_dino(class_name: &str) -> DinoClassification {
    let profile = crate::cdo_compiler::fallback_species_profile(class_name);
    DinoClassification {
        temperament: profile.temperament,
        habitat: profile.habitat,
    }
}

/// Normalizes a cheat-command Blueprint reference to a bare `*_C` class
/// name: accepts `/Game/.../Dodo_Character_BP`, the object-suffixed
/// `/Game/.../Dodo_Character_BP.Dodo_Character_BP_C`, or a bare class name.
pub(crate) fn cheat_normalize_class_name(raw: &str) -> String {
    let mut s = raw.trim().trim_matches('"');
    if let Some((_, obj)) = s.rsplit_once('.')
        && !obj.is_empty()
        && !obj.contains('/')
    {
        s = obj;
    }
    if let Some((_, leaf)) = s.rsplit_once('/') {
        s = leaf;
    }
    if s.ends_with("_C") {
        s.to_string()
    } else {
        format!("{s}_C")
    }
}

impl GameplayWorld {
    /// Classifies a dino Blueprint using compiled cooked species CDO flags when content is
    /// mounted (exact class-stem fallback otherwise).
    pub fn classify_wild_dino_class(&mut self, class_name: &str) -> DinoClassification {
        let fallback = classify_wild_dino(class_name);
        let Some(cooked) = self.cdos.compile_species(class_name) else {
            return fallback;
        };
        let mut habitat = fallback.habitat;
        if cooked.facts.is_flyer_dino && !matches!(habitat, DinoHabitat::Flyer { .. }) {
            habitat = DinoHabitat::Flyer {
                min_alt_cm: DEFAULT_FLYER_MIN_ALT_CM,
                max_alt_cm: DEFAULT_FLYER_MAX_ALT_CM,
            };
        } else if cooked.facts.is_water_dino
            && !matches!(
                habitat,
                DinoHabitat::Aquatic | DinoHabitat::Amphibious | DinoHabitat::Flyer { .. }
            )
        {
            habitat = DinoHabitat::Aquatic;
        }
        let temperament = if cooked.b_is_carnivore && fallback.temperament != DinoTemperament::Carnivore {
            DinoTemperament::Carnivore
        } else {
            fallback.temperament
        };
        DinoClassification { temperament, habitat }
    }
}

/// Builds the live `DinoAiConfig` for a waking dino from its species classification.
/// Tamed dinos keep the carnivore-shaped config because tamed targeting desire comes
/// from the whistle stance, not wild temperament.
pub fn wild_dino_ai_config(class_name: &str, is_tamed: bool) -> DinoAiConfig {
    let cls = classify_wild_dino(class_name);
    if is_tamed {
        let mut cfg = DinoAiConfig::carnivore_default();
        cfg.habitat = cls.habitat;
        cfg.die_if_left_water = cls.habitat.is_water();
        return cfg;
    }
    match cls.temperament {
        DinoTemperament::Carnivore => {
            let mut cfg = DinoAiConfig::carnivore_default();
            cfg.habitat = cls.habitat;
            cfg.die_if_left_water = cls.habitat.is_water();
            cfg
        }
        DinoTemperament::HerbivoreDefensive | DinoTemperament::Neutral => {
            let mut cfg = DinoAiConfig::herbivore_flee_default();
            cfg.temperament = cls.temperament;
            cfg.habitat = cls.habitat;
            cfg.die_if_left_water = cls.habitat.is_water();
            // Defensive/neutral: desire flips positive only with aggro; never force-flee at full HP.
            cfg.force_flee_health_pct = 0.0;
            cfg.attack_damage = 25.0;
            cfg
        }
        DinoTemperament::HerbivoreFlee | DinoTemperament::Flee | DinoTemperament::Passive => {
            let mut cfg = DinoAiConfig::herbivore_flee_default();
            cfg.temperament = cls.temperament;
            cfg.habitat = cls.habitat;
            cfg.die_if_left_water = cls.habitat.is_water();
            cfg
        }
    }
}

/// Cooked `Default__SupplyCrateBaseBP_C::SpawnInMatineeLength` (seconds).
pub const CRATE_MATINEE_DURATION_SECS: f32 = 147.68;
/// Cooked `Default__SupplyCrateBaseBP_C` ground lifetime (`InitialTimeToLoseHealth` + decay, ~5 min).
pub const CRATE_DESPAWN_AFTER_LAND_SECS: f32 = 300.0;
/// Cooked `/Game/PrimalEarth/Test/InterpDataTest.uasset` (`InterpTrackMove_0`) Z-offset curve:
/// `(normalized_u in 0.0..=5.0, z_offset_cm)` mapped linearly across `0.0..=147.68 s`.
pub const CRATE_MATINEE_Z_CURVE: [(f32, f32); 6] = [
    (0.000, 51_516.88),
    (0.993, 41_286.75),
    (1.974, 35_069.86),
    (3.016, 21_818.33),
    (3.998, 8_177.76),
    (5.000, 0.00),
];

/// Evaluates the cooked `InterpDataTest` sky-drop Z offset (cm above `ground_z`) at `elapsed_s`.
pub fn crate_matinee_z_offset(elapsed_s: f32) -> f32 {
    if !elapsed_s.is_finite() || elapsed_s <= 0.0 {
        return CRATE_MATINEE_Z_CURVE[0].1;
    }
    if elapsed_s >= CRATE_MATINEE_DURATION_SECS {
        return 0.0;
    }
    let u = (elapsed_s / CRATE_MATINEE_DURATION_SECS) * 5.0;
    for w in CRATE_MATINEE_Z_CURVE.windows(2) {
        let (u0, z0) = w[0];
        let (u1, z1) = w[1];
        if u <= u1 {
            let frac = ((u - u0) / (u1 - u0).max(1e-6)).clamp(0.0, 1.0);
            return z0 + (z1 - z0) * frac;
        }
    }
    0.0
}

/// Extinction `HordeCrateManager_Extinction` orbital supply drop (OSD) meteor descent altitude (cm)
/// and fall speed (cm/s), verified against live Stock C++ Extinction (`27,331 cm/s` over ~29 s).
pub const ORBITAL_DROP_START_Z_OFFSET: f32 = 800_000.0;
pub const ORBITAL_DROP_FALL_SPEED_CM_S: f32 = 27_500.0;
pub const ORBITAL_DROP_FALL_SECS: f32 = ORBITAL_DROP_START_Z_OFFSET / ORBITAL_DROP_FALL_SPEED_CM_S;

/// Extracted cooked `ASupplyCrateSpawningVolume` definition from `*SupplyDrops*.umap`.
#[derive(Clone, Debug)]
pub struct SupplyCrateVolumeSpec {
    pub volume_name: String,
    pub crate_classes: Vec<String>,
    pub max_num_crates: u32,
    pub delay_first_min: f32,
    pub delay_first_max: f32,
    pub interval_min: f32,
    pub interval_max: f32,
    pub instantaneous: bool,
    pub is_artifact: bool,
    pub spawn_points: Vec<[f32; 3]>,
}

impl SupplyCrateVolumeSpec {
    /// True for Extinction `AHordeCrateManager` Orbital Supply Drops (OSDs) that fall from orbit.
    pub fn is_orbital_drop(&self) -> bool {
        !self.instantaneous
            && self
                .crate_classes
                .iter()
                .any(|c| crate::cdo_compiler::name_has_token(c, "horde"))
    }

    /// True when this volume spawns Aberration surface drops (`NE_Surface_SupplyDrop`,
    /// `SW_Surface_SupplyDrop`, `Surface_SupplyDrop`, `SupplyCrate_Level*_Aberrant_Surface*`),
    /// which `AberrationDayCycle_C::BPAllowSpawningCrate` (`ASupplyCrateSpawningVolume.c:532`)
    /// blocks while the surface is burning during daytime.
    pub fn is_aberration_surface_drop(&self) -> bool {
        crate::cdo_compiler::name_has_token(&self.volume_name, "surface_supplydrop")
            || self
                .crate_classes
                .iter()
                .any(|c| crate::cdo_compiler::name_has_token(c, "aberrant_surface"))
    }
}

/// Live runtime state for one cooked `ASupplyCrateSpawningVolume`.
#[derive(Clone, Debug)]
pub struct SupplyCrateVolumeRuntime {
    pub spec: SupplyCrateVolumeSpec,
    pub next_spawn_world_time: f64,
    pub active_crate_ids: Vec<ObjectId>,
}

/// Live runtime state for one active supply crate actor in `World`.
#[derive(Clone, Copy, Debug)]
pub struct ActiveSupplyCrate {
    pub id: ObjectId,
    pub volume_idx: usize,
    pub ground_xy: [f32; 2],
    pub ground_z: f32,
    pub instantaneous: bool,
    pub is_orbital_drop: bool,
    pub elapsed_s: f32,
    pub lifetime_s: f32,
}

/// Extracted cooked `ANPCZoneManager` definition from `*DinoSpawns*.umap` / `<Map>.umap`.
#[derive(Clone, Debug)]
pub struct CookedNpcZoneSpec {
    pub zone_name: String,
    pub location: [f32; 3],
    pub min_desired_npc: u32,
    pub increase_interval_min: f32,
    pub increase_interval_max: f32,
    pub is_bee_zone: bool,
    pub spawn_class: String,
}

/// Live runtime state for one cooked `ANPCZoneManager` wild refill zone.
#[derive(Clone, Debug)]
pub struct CookedNpcZoneRuntime {
    pub spec: CookedNpcZoneSpec,
    pub active_count: u32,
    pub next_spawn_world_time: f64,
    pub combat_deficit: u32,
}

/// Real world actors spawned or despawned during one tick of `tick_world_spawners_and_crates`.
#[derive(Clone, Debug, Default)]
pub struct WorldSpawnEvents {
    /// Newly spawned wild dinos: `(actor_id, prevent_stasis, stationary)`.
    pub spawned_dinos: Vec<(ObjectId, bool, bool)>,
    /// Newly spawned supply crates in `World`.
    pub spawned_crates: Vec<ObjectId>,
    /// Newly spawned non-crate structures (e.g., wild `BeeHive_C` accompanying a `Bee_Queen_Character_BP_C`).
    pub spawned_structures: u32,
    /// Despawned crates removed from `World`.
    pub despawned_crates: u32,
}

/// Complete authoritative gameplay + AI + movement + Blueprint VM runtime bound to `World`.
pub struct GameplayWorld {
    pub rules: ServerRules,
    pub net_move_config: NetworkConfig,
    pub stasis: StasisManager,
    pub rng: DeterministicRng,

    /// Active player sessions keyed by `DedicatedNetServer` `connection_id`.
    pub players: HashMap<u32, LivePlayer>,
    /// AShooterGameMode::bDisableSaveLoad suppresses friendly tagging.
    pub disable_save_load: bool,
    friendly: friendly::FriendlyTimers,
    /// Compact metadata for every hydrated wild & tamed dino (active or stasised).
    pub dino_stubs: HashMap<ObjectId, StasisedDino>,
    /// Upper bound for spatial queries only. Each actor still has its own exact threshold.
    max_dino_stasis_mult: f32,
    /// Live `DinoAIController`s materialized only for currently unstasis'd (awake) dinos.
    pub active_dinos: HashMap<ObjectId, DinoAIController>,
    pub(crate) deferred_takeoffs: HashMap<ObjectId, flight::DeferredTakeoff>,
    /// Map from `ObjectId` -> `CharacterStatus` for hydrated status components/characters.
    pub statuses: HashMap<ObjectId, CharacterStatus>,
    /// Map from `ObjectId` -> `BuffContainer` for active characters with buffs.
    pub buffs: HashMap<ObjectId, BuffContainer>,
    /// Map from `ObjectId` -> `Inventory` for hydrated containers/dinos/players.
    pub inventories: HashMap<ObjectId, Inventory>,
    /// Map from `ObjectId` -> `Structure` for hydrated player structures.
    pub structures: HashMap<ObjectId, Structure>,
    pub(crate) foundations: crate::physics_bridge::foundations::Foundations,
    /// Map from `ObjectId` -> `NpcZoneManager` wild spawners.
    pub spawners: HashMap<ObjectId, NpcZoneManager>,
    /// Cooked per-class `NetworkAndStasisRangeMultiplier` (lowercased class name -> multiplier).
    pub stasis_range_multipliers: HashMap<String, f32>,
    /// Cooked map `ASupplyCrateSpawningVolume` runtimes hydrated from `*SupplyDrops*.umap`.
    pub crate_volumes: Vec<SupplyCrateVolumeRuntime>,
    /// Active supply crates currently descending or resting in `World`.
    pub active_crates: Vec<ActiveSupplyCrate>,
    /// Cooked map `ANPCZoneManager` runtimes hydrated from `*DinoSpawns*.umap` / `<Map>.umap`.
    pub cooked_npc_zones: Vec<CookedNpcZoneRuntime>,
    /// Earliest world time the next non-bee wild zone refill may fire.
    pub next_non_bee_refill_world_time: f64,
    /// Accumulator for 1 Hz dead-wild-dino reconciliation against `cooked_npc_zones`.
    pub death_reconcile_accum_s: f32,
    /// Accumulator for 4 Hz `UCharacterMovementComponent::FindFloor` /
    /// `UShooterCharacterMovement::ResolvePenetrationImpl` floor-stuck checks.
    pub floor_check_accum_s: f32,
    /// Accumulator throttling stand-in viewer discovery scans to 1 Hz while absent.
    pub viewer_scan_accum_s: f32,
    /// Wild land dinos destroyed after `BadFloorPenetrationCount > 10` (`ResolvePenetrationImpl`).
    pub stuck_in_floor_removals: u32,
    /// `ADayCycleManager::CurrentTime` in in-game seconds (`0..=86400`).
    /// Used by `BPAllowSpawningCrate` (`ASupplyCrateSpawningVolume.c:532`) to gate Aberration
    /// surface drops during burning daylight (`05:30..17:30`).
    pub day_time_s: f64,
    /// Mirror alias of [`Self::day_time_s`] (`ShooterGameState::DayTime` seconds,
    /// `0..86400`); kept in sync at every mutation site so either name reads/writes
    /// the live day clock (`day_time_synced_s` detects external writes to either).
    pub day_time_secs: f64,
    /// Saved `ShooterGameState::DayNumber` (default `1` for a fresh world), advanced
    /// by one whenever the day clock wraps past `86_400.0` seconds.
    pub day_number: i32,
    /// Last value both day-time aliases were synced to (external-write detection).
    day_time_synced_s: f64,
    day_cycle_clock: Option<day_cycle::DayCycleClock>,
    /// Live `ADayCycleManager::bIsRaining` state, advanced by a seeded deterministic
    /// weather cycle in `tick_world_spawners_and_crates` (stock rolls rain episodes
    /// from the same manager; replicated every tick by `net_bridge`).
    pub is_raining: bool,
    /// World time at which the current rain episode ends and a new roll happens.
    pub next_weather_change_world_time: f64,
    /// Cached stand-in viewer `(controller_id, pawn_id)` if a live parity viewer is active.
    pub stand_in_viewer: Option<(ObjectId, ObjectId)>,
    /// Monotonic counter for synthetic `DinoID1`/`DinoID2` on runtime-spawned wild dinos.
    pub next_spawned_dino_id: u32,
    /// Monotonic counter for live `PrimalItem::id` allocations.
    pub next_live_item_id: u64,
    /// Monotonic counter for live `Structure::id` allocations.
    pub next_live_structure_id: StructureId,
    /// Saved IDs may overlap the range used for newly placed pieces.
    pub reserved_structure_ids: HashSet<StructureId>,
    pub structure_aliases: HashMap<ObjectId, ObjectId>,
    pub(crate) structure_bounds: crate::structure_spatial::StructureBounds,
    /// Monotonic counter for newly created tribe IDs (`>= 1_000_000_001`).
    pub next_tribe_id: i32,
    /// Unconscious wild dino taming progress (`dino_oid -> (progress 0.0..=1.0, tamer_cid)`).
    pub taming_progress: HashMap<ObjectId, (f32, u32)>,
    /// Tribe & alliance registry populated from `.arktribe` files.
    pub tribes: TribeRegistry,
    /// Loaded `.arkprofile` player profiles keyed by SteamID string (or filename stem).
    pub profiles: HashMap<String, ArkProfile>,
    /// Loaded `.arktribe` tribe data keyed by tribe ID.
    pub tribe_files: HashMap<i32, ArkTribe>,
    /// Kismet Blueprint bytecode VM + full native C++ thunk host (`ark-bp-thunks`).
    pub bp_host: ArkNativeHost,
    pub bp_vm: Vm,
    /// Unified cooked-`.uasset` CDO registry (Convert-Once Track 2): compiles typed
    /// item/structure/foliage/species facts lazily and routes classification through
    /// typed enums / exact class-stem fallbacks instead of substring heuristics.
    pub cdos: crate::cdo_compiler::CdoRegistry,
    /// Cooked item CDO cache (Stage 150-A): real `BaseItemWeight` / stack caps /
    /// crafting requirements per item class, resolved lazily from `content_dir`
    /// (zero boot-time crawl). Falls back to spec fallback weights when unmounted.
    pub item_cdos: crate::item_cdo::ItemCdoCache,
    /// Cooked world CDO cache (Stage 150-A): engram costs/levels, species water
    /// flags, and harvest-component tables, resolved lazily like `item_cdos`.
    pub world_cdos: crate::world_cdo::WorldCdoCache,
    /// Harvestable cooked `.umap` foliage/rock instances (Stage 150-A), collected
    /// at boot from instanced meshes; empty in synthetic tests (fallback-only path).
    pub foliage: FoliageHarvestIndex,
    /// Stacked `PrimalGameData` `RemapItems` table (e.g. Ultra Stacks `*_US_C`) applied to
    /// newly harvested/crafted items so mod stacks merge seamlessly with saved inventories.
    pub item_remaps: ark_mods_runtime::pgd::RemapTable,
    /// Blueprint singleton actor object IDs (e.g. `ShinyCCA`, `AutoEngrams_Singleton`, `LethalReusableCCA_LR`).
    pub bp_singletons: Vec<(ObjectId, VmObjectId, String)>,
    /// Package virtual path for each loaded singleton class (lowercased class name -> VFS path).
    pub bp_singleton_packages: HashMap<String, String>,
    /// Equipped saddle item class per dino ObjectId (stock
    /// `GetEquippedItemOfType(DinoSaddle)`), hydrated from saved equipped items and
    /// updated by the runtime equip path. Load-bearing for the `CanRide` saddle gate.
    pub dino_saddles: HashMap<ObjectId, String>,
    /// Structures based on platform dinos/rafts (`SaddleDino` basing), tracked so they
    /// stay attached when the base moves (see `mount_rules::PlatformBasing`).
    pub platform_basing: crate::mount_rules::PlatformBasing,
    /// Last `CanRide` rejection reason per connection (diagnostics + tests).
    pub mount_last_reject: HashMap<u32, String>,

    // Runtime counters for telemetry
    pub dino_ticks_run: u64,
    pub dino_attacks_emitted: u64,
    pub status_ticks_run: u64,
    pub items_spoiled: u64,
    pub structures_decayed_checked: u64,
    pub spawner_ticks_run: u64,
    pub bp_calls_run: u64,
    pub bp_boot_calls_ok: u64,
    pub bp_boot_calls_err: u64,
    /// Only populated during a parity probe, keyed by the receiving Blueprint class.
    pub(crate) bp_tick_costs: Option<HashMap<String, BlueprintTickCost>>,
    pub bp_tick_calls_ok: u64,
    pub bp_tick_calls_err: u64,
    pub bp_timers_fired: u64,
    pub bp_pending_kill_flushed: u64,
    pub bp_static_missing_thunks: usize,
    pub bp_static_covered_pct: f64,
    pub bp_errors: u64,
    pub save_requested: bool,
}

#[derive(Default)]
pub(crate) struct BlueprintTickCost {
    pub calls: u64,
    pub failed: u64,
    pub steps: u64,
    pub elapsed: std::time::Duration,
}

impl GameplayWorld {
    pub fn new(rules: ServerRules) -> Self {
        let mut bp_host = ArkNativeHost::new();
        bp_host.rules = rules.clone();
        bp_host.stat_multipliers = rules.stat_multipliers.clone();
        bp_host.is_dedicated_server = true;
        bp_host.is_server = true;
        // Clear throwaway boot world mappings; `sync_bp_host_from_world` binds canonical singletons
        // to the real loaded `.ark` `World` without polluting saved object slots.
        bp_host.world = World::new();
        bp_host.vm_to_world.clear();
        bp_host.world_to_vm.clear();

        // DEAD-END: stock 9 cm² without fallback gave 1,074 wrong replies vs 12 after first foundation contact.
        let net_move_config = NetworkConfig {
            player_position_error_tolerance_override: 225.0,
            ..NetworkConfig::default()
        };

        Self {
            rules,
            net_move_config,
            stasis: StasisManager::default(),
            rng: DeterministicRng::new(0xA8C0_5EED_2026_1215),
            players: HashMap::new(),
            disable_save_load: false,
            friendly: Default::default(),
            dino_stubs: HashMap::new(),
            max_dino_stasis_mult: 1.0,
            active_dinos: HashMap::new(),
            deferred_takeoffs: HashMap::new(),
            statuses: HashMap::new(),
            buffs: HashMap::new(),
            inventories: HashMap::new(),
            structures: HashMap::new(),
            foundations: Default::default(),
            spawners: HashMap::new(),
            stasis_range_multipliers: HashMap::new(),
            crate_volumes: Vec::new(),
            active_crates: Vec::new(),
            cooked_npc_zones: Vec::new(),
            next_non_bee_refill_world_time: 0.0,
            death_reconcile_accum_s: 0.0,
            floor_check_accum_s: 0.0,
            viewer_scan_accum_s: 0.0,
            stuck_in_floor_removals: 0,
            day_time_s: 25_200.0,
            day_time_secs: 25_200.0,
            day_number: 1,
            day_time_synced_s: 25_200.0,
            day_cycle_clock: None,
            is_raining: false,
            next_weather_change_world_time: 900.0,
            stand_in_viewer: None,
            next_spawned_dino_id: 900_000_001,
            next_live_item_id: 100_001,
            next_live_structure_id: 500_001,
            reserved_structure_ids: HashSet::new(),
            structure_aliases: HashMap::new(),
            structure_bounds: Default::default(),
            next_tribe_id: 1_000_000_001,
            taming_progress: HashMap::new(),
            tribes: TribeRegistry::new(),
            profiles: HashMap::new(),
            tribe_files: HashMap::new(),
            bp_host,
            bp_vm: Vm::new(),
            cdos: crate::cdo_compiler::CdoRegistry::new(),
            item_cdos: crate::item_cdo::ItemCdoCache::new(),
            world_cdos: crate::world_cdo::WorldCdoCache::new(),
            foliage: FoliageHarvestIndex::new(),
            item_remaps: ark_mods_runtime::pgd::RemapTable::default(),
            bp_singletons: Vec::new(),
            bp_singleton_packages: HashMap::new(),
            dino_saddles: HashMap::new(),
            platform_basing: crate::mount_rules::PlatformBasing::default(),
            mount_last_reject: HashMap::new(),
            dino_ticks_run: 0,
            dino_attacks_emitted: 0,
            status_ticks_run: 0,
            items_spoiled: 0,
            structures_decayed_checked: 0,
            spawner_ticks_run: 0,
            bp_calls_run: 0,
            bp_boot_calls_ok: 0,
            bp_boot_calls_err: 0,
            bp_tick_costs: None,
            bp_tick_calls_ok: 0,
            bp_tick_calls_err: 0,
            bp_timers_fired: 0,
            bp_pending_kill_flushed: 0,
            bp_static_missing_thunks: 0,
            bp_static_covered_pct: 100.0,
            bp_errors: 0,
            save_requested: false,
        }
    }

    /// Registers cooked-content roots + stem index with both CDO caches (Stage 150-A).
    /// Resolution stays lazy: nothing is read from disk here, only on first lookup.
    pub fn set_cdo_context(
        &mut self,
        content_roots: Vec<PathBuf>,
        mod_roots: Vec<PathBuf>,
        stem_to_vpath: HashMap<String, String>,
    ) {
        self.item_cdos
            .set_roots(content_roots.clone(), mod_roots.clone());
        self.item_cdos.set_stem_to_vpath(stem_to_vpath.clone());
        self.world_cdos.set_roots(content_roots.clone(), mod_roots.clone());
        self.world_cdos.set_stem_to_vpath(stem_to_vpath.clone());
        self.cdos.set_roots(content_roots.clone(), mod_roots.clone());
        self.cdos.set_stem_to_vpath(stem_to_vpath.clone());
        crate::cdo_compiler::register_global_context(content_roots, mod_roots, stem_to_vpath);
    }

    /// Replaces the harvestable foliage index from cooked `.umap` instances
    /// collected at boot (`(mesh_path, world_pos)` pairs).
    pub fn set_foliage_instances(&mut self, instances: Vec<(String, [f32; 3])>) {
        self.foliage = FoliageHarvestIndex::from_instances(instances);
    }

    /// Applies cooked item CDO facts (weight / stack cap) to an item being
    /// created, given, harvested, or crafted; unmounted content keeps the
    /// spec fallback values baked in by [`make_survival_item`].
    pub fn apply_item_cdo_facts(&mut self, item: &mut PrimalItem) {
        if let Some(facts) = self.cdos.compile_item(&item.class_name) {
            facts.apply_weights(item);
            if facts.max_item_quantity > 0 {
                item.max_stack = facts.max_item_quantity as u32;
            }
            if facts.spoiling_time > 0.0 {
                item.base_spoiling_time = facts.spoiling_time;
            }
            if let Some(into) = &facts.spoils_into {
                item.spoils_into = Some(into.clone());
            }
            item.is_engram = facts.is_engram;
        }
    }

    /// Installs stacked `PrimalGameData` `RemapItems` (e.g. Ultra Stacks `*_US_C`) so
    /// freshly harvested or crafted items match mod-remapped inventory stacks.
    pub fn set_item_remaps(&mut self, remaps: ark_mods_runtime::pgd::RemapTable) {
        self.item_remaps = remaps;
    }

    /// Sums the real cooked CDO `RequiredEngramPoints` across a survivor's `unlocked_engrams`
    /// (`PrimalItem*` blueprint paths/names), resolving each to its matching `EngramEntry_*_C`
    /// CDO via `world_cdos` (falling back to [`engram_points_cost`] when unmounted/absent).
    /// Matches stock `AShooterPlayerState::UpdateFreeEngramPoints` so AutoEngrams / high-unlock
    /// saves compute negative `FreeEngramPoints` (rendering `0` EP on the HUD instead of surplus).
    pub fn unlocked_engrams_total_cost(&mut self, unlocked_engrams: &[String]) -> i32 {
        let mut total = 0i32;
        for raw in unlocked_engrams {
            if let Some(cost) = self.world_cdos.engram_cost_for_item_class(raw) {
                total = total.saturating_add(cost);
                continue;
            }
            let stem = engram_leaf_stem(raw);
            let mut cost: Option<i32> = None;
            if let Some(rest) = stem
                .strip_prefix("PrimalItemStructure_")
                .or_else(|| stem.strip_prefix("PrimalItemArmor_"))
                .or_else(|| stem.strip_prefix("PrimalItemResource_"))
                .or_else(|| stem.strip_prefix("PrimalItemConsumable_"))
                .or_else(|| stem.strip_prefix("PrimalItemAmmo_"))
                .or_else(|| stem.strip_prefix("PrimalItem_Weapon"))
                .or_else(|| stem.strip_prefix("PrimalItem_"))
            {
                let cand = format!("EngramEntry_{rest}_C");
                if let Some(facts) = self.world_cdos.engram_entry(&cand) {
                    cost = Some(facts.required_engram_points.max(0));
                }
            }
            if cost.is_none() && stem.starts_with("EngramEntry_") {
                let cand = format!("{stem}_C");
                if let Some(facts) = self.world_cdos.engram_entry(&cand) {
                    cost = Some(facts.required_engram_points.max(0));
                }
            }
            total = total.saturating_add(cost.unwrap_or_else(|| engram_points_cost(raw)));
        }
        total
    }

    /// The loaded ammo item class for a weapon (stock `WeaponAmmoItemTemplate`):
    /// the weapon Blueprint CDO's template class, matched against the stacks
    /// actually held (inventory spelling wins). Headless fallback (no CDO):
    /// the first eligible stack in the bag. A known template remains valid
    /// when its last round is in the clip and the reserve is empty.
    pub fn loaded_ammo_class_for_weapon(&self, connection_id: u32, weapon_class: &str) -> Option<String> {
        let p = self.players.get(&connection_id)?;
        if let Some(template) = self
            .cdos
            .compile_item(weapon_class)
            .and_then(|c| c.weapon_ammo_item_template)
        {
            // The weapon may still name the base arrow while the active
            // PrimalGameData replaces every carried stack with a mod class.
            let template = self.remap_item_class(&template);
            let stack = p.inventory.items.iter().find(|it| {
                !it.is_engram && !it.is_blueprint && it.quantity != 0
                    && crate::combat_ammo::same_item_class(&it.class_name, &template)
            });
            return Some(stack.map_or(template, |it| it.class_name.clone()));
        }
        crate::combat_ammo::eligible_ammo_classes_present(&p.inventory.items, weapon_class).into_iter().next()
    }

    /// `(loaded_class, reserve)` for a weapon: reserve is the inventory quantity
    /// of the loaded template ONLY (`RefreshAmmoItemQuantity`), never a sum over
    /// every ammo type in the bag.
    pub fn loaded_ammo_for_weapon(&self, connection_id: u32, weapon_class: &str) -> (Option<String>, i32) {
        let Some(class) = self.loaded_ammo_class_for_weapon(connection_id, weapon_class) else {
            return (None, 0);
        };
        let qty = self
            .players
            .get(&connection_id)
            .map(|p| crate::combat_ammo::quantity_of_ammo_class(&p.inventory.items, &class))
            .unwrap_or(0);
        (Some(class), qty as i32)
    }

    /// Cooked weapon ammo facts (`WeaponConfig` + consume flags) for a weapon item.
    pub fn weapon_ammo_facts_for(&self, weapon_class: &str) -> Option<crate::cdo_compiler::WeaponAmmoCdoFacts> {
        self.cdos.compile_item(weapon_class).and_then(|c| c.weapon_ammo_facts)
    }

    /// Reserve ammo for `AShooterWeapon::CurrentAmmo` on join/equip: the quantity
    /// of the LOADED ammo template in the bag (see `loaded_ammo_for_weapon`).
    pub fn reserve_ammo_for_weapon(&self, connection_id: u32, weapon_class: &str) -> i32 {
        self.loaded_ammo_for_weapon(connection_id, weapon_class).1
    }

    /// Resolves a base item class through active PGD `RemapItems` (identity when unremapped).
    pub fn remap_item_class(&self, class_name: &str) -> String {
        let resolved = self.item_remaps.resolve_short(class_name);
        if resolved.is_empty() {
            class_name.to_string()
        } else {
            resolved
        }
    }

    /// Creates an authoritative item with CDO-exact weight/stack when cooked
    /// content is reachable, else the documented fallback weights.
    pub fn make_item(&mut self, id: u64, class_name: &str, quantity: u32) -> PrimalItem {
        let effective_class = self.remap_item_class(class_name);
        let mut item = make_survival_item(id, &effective_class, quantity);
        self.apply_item_cdo_facts(&mut item);
        self.apply_cooked_item_durability_full(&mut item);
        item
    }

    /// Sets both day-time aliases (`day_time_s` / `day_time_secs`) and records the sync point.
    fn set_day_time(&mut self, secs: f64) {
        self.day_time_s = secs;
        self.day_time_secs = secs;
        self.day_time_synced_s = secs;
    }

    /// Adopts an external write to either day-time alias: whichever alias moved away
    /// from the last synced value wins (both moved -> `day_time_secs` wins).
    fn sync_day_time_aliases(&mut self) -> bool {
        let synced = self.day_time_synced_s;
        let s_moved = self.day_time_s != synced;
        let secs_moved = self.day_time_secs != synced;
        if secs_moved && self.day_time_secs != self.day_time_s {
            self.day_time_s = self.day_time_secs;
        } else if s_moved {
            self.day_time_secs = self.day_time_s;
        }
        self.day_time_synced_s = self.day_time_s;
        s_moved || secs_moved
    }

    /// Adopts saved `ShooterGameState` `DayNumber`/`DayTime` from `world` when present
    /// (stock `.ark` stores e.g. `DayNumber = 214`, `DayTime = 58580.8` there).
    fn adopt_saved_day_clock(&mut self, world: &World) {
        if let Some(id) = day_cycle::saved_game_state(world) {
            if let Some(day) = world_i32_value(world, id, "DayNumber") {
                self.day_number = day;
            }
            if let Some(t) = world.objects().get_f32(id, world.names(), "DayTime")
                && t.is_finite()
                && t >= 0.0
            {
                self.set_day_time(if t <= 86_400.0 { f64::from(t) } else { f64::from(t) % 86_400.0 });
            }
        }
    }

    /// SavedDurability is a fraction of the quality-adjusted maximum. Only an
    /// absolute saved value can raise that maximum, never the fallback used
    /// while reading a class before its cooked stats have been applied.
    fn reconcile_restored_item_durability(&self, item: &mut PrimalItem, fraction: Option<f32>) {
        let Some(facts) = self.cdos.compile_item(&item.class_name) else {
            apply_saved_wear(item, fraction, item.max_durability);
            return;
        };
        let heuristic = item_class_uses_durability(&item.class_name);
        let uses_cooked = facts
            .use_item_durability
            .or_else(|| facts.item_durability.map(|_| true))
            .unwrap_or(heuristic);
        if !uses_cooked {
            item.uses_durability = false;
            item.durability = 0.0;
            item.max_durability = 0.0;
            return;
        }
        let dur_stat = item.stat_values[ark_gameplay::inventory::ItemStat::MaxDurability.index()];
        let cooked_max = facts.effective_max_durability(dur_stat);
        let full = if cooked_max.is_finite() && cooked_max > 0.0 {
            cooked_max
        } else {
            facts
                .item_durability
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or_else(|| default_item_durability(&item.class_name))
        };
        item.uses_durability = true;
        apply_saved_wear(item, fraction, full);
    }

    /// Applies cooked item CDO durability (`bUseItemDurability` / `ItemDurability`) to a
    /// freshly created item (full durability); unmounted content keeps the class fallback.
    fn apply_cooked_item_durability_full(&mut self, item: &mut PrimalItem) {
        let Some(facts) = self.cdos.compile_item(&item.class_name) else {
            return;
        };
        let heuristic = item_class_uses_durability(&item.class_name);
        let uses_cooked = facts
            .use_item_durability
            .or_else(|| facts.item_durability.map(|_| true))
            .unwrap_or(heuristic);
        if !uses_cooked {
            item.uses_durability = false;
            item.durability = 0.0;
            item.max_durability = 0.0;
            return;
        }
        let full = facts
            .item_durability
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or_else(|| default_item_durability(&item.class_name));
        item.uses_durability = true;
        item.durability = full;
        item.max_durability = full;
    }

    /// Clears hydrated per-save state before reloading a fresh handover delta/full `.ark` save
    /// while preserving all compiled Blueprint classes, structs, and functions in `bp_host`.
    pub fn reset_for_world_reload(&mut self) {
        self.friendly.reset_world();
        self.dino_stubs.clear();
        self.deferred_takeoffs.clear();
        self.max_dino_stasis_mult = 1.0;
        self.active_dinos.clear();
        self.statuses.clear();
        self.buffs.clear();
        self.inventories.clear();
        self.structures.clear();
        self.foundations.reset();
        self.reserved_structure_ids.clear();
        self.structure_aliases.clear();
        self.structure_bounds = Default::default();
        self.spawners.clear();
        self.active_crates.clear();
        self.floor_check_accum_s = 0.0;
        self.viewer_scan_accum_s = 0.0;
        self.stuck_in_floor_removals = 0;
        self.stand_in_viewer = None;
        self.day_number = 1;
        self.set_day_time(25_200.0);
        self.tribes = TribeRegistry::new();
        self.profiles.clear();
        self.tribe_files.clear();
        self.bp_host.vm_to_world.clear();
        self.bp_host.world_to_vm.clear();
        self.bp_host.active_timers.clear();
        self.bp_host.timer_callbacks.clear();
    }

    /// Synchronizes `ArkNativeHost` runtime rules, map name, and canonical UE4 singleton object
    /// links against the live loaded `World` without spawning spurious objects into the save.
    pub fn sync_bp_host_from_world(&mut self, world: &World, map_name: &str, tick_hz: f64) {
        self.bp_host.map_name = map_name.to_string();
        self.bp_host.rules = self.rules.clone();
        self.bp_host.stat_multipliers = self.rules.stat_multipliers.clone();
        self.bp_host.is_dedicated_server = true;
        self.bp_host.is_server = true;
        self.bp_host.last_delta_seconds = (1.0 / tick_hz.max(1.0)) as f32;

        self.bp_host.vm_to_world.clear();
        self.bp_host.world_to_vm.clear();

        // Bind canonical UE4 world singletons to any matching saved actors already present in `world`.
        let mut linked_day_cycle = false;
        let mut linked_game_state = false;
        let mut linked_game_mode = false;
        let mut linked_world_settings = false;
        for id in world.objects().iter_ids() {
            let Some(cls_ref) = world.objects().class_of(id) else {
                continue;
            };
            let lower = world.names().resolve(cls_ref).to_ascii_lowercase();
            if !linked_day_cycle && crate::cdo_compiler::name_has_token(&lower, "daycyclemanager") {
                self.bp_host.vm_to_world.insert(self.bp_host.singleton_day_cycle, id);
                self.bp_host.world_to_vm.insert(id, self.bp_host.singleton_day_cycle);
                linked_day_cycle = true;
            } else if !linked_game_state && crate::cdo_compiler::name_has_token(&lower, "gamestate") {
                self.bp_host.vm_to_world.insert(self.bp_host.singleton_game_state, id);
                self.bp_host.world_to_vm.insert(id, self.bp_host.singleton_game_state);
                linked_game_state = true;
            } else if !linked_game_mode && crate::cdo_compiler::name_has_token(&lower, "gamemode") {
                self.bp_host.vm_to_world.insert(self.bp_host.singleton_game_mode, id);
                self.bp_host.world_to_vm.insert(id, self.bp_host.singleton_game_mode);
                linked_game_mode = true;
            } else if !linked_world_settings && crate::cdo_compiler::name_has_token(&lower, "worldsettings") {
                self.bp_host.vm_to_world.insert(self.bp_host.singleton_world_settings, id);
                self.bp_host.world_to_vm.insert(id, self.bp_host.singleton_world_settings);
                linked_world_settings = true;
            }
        }

        // Re-link any spawned mod singletons whose world actor IDs are live in `world`.
        for &(wid, vm_id, _) in &self.bp_singletons {
            if world.objects().is_alive(wid) {
                self.bp_host.vm_to_world.insert(vm_id, wid);
                self.bp_host.world_to_vm.insert(wid, vm_id);
            }
        }
    }

    /// Executes `f` with `world`, `physics.scene`, and `mod_runtime` swapped O(1) into
    /// `self.bp_host` (zero cloning, zero extra RSS) so native C++ Blueprint thunks run directly
    /// against the live server world, cooked PhysX BVH, and mounted mod VFS/INI/PGD.
    pub fn with_live_bp_context<R>(
        &mut self,
        world: &mut World,
        physics: &mut PhysicsWorld,
        mod_runtime: &mut ModRuntime,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        std::mem::swap(&mut self.bp_host.world, world);
        std::mem::swap(&mut self.bp_host.mods, mod_runtime);
        let empty_scene = StaticSceneBuilder::new(GeometryStore::new()).build();
        let live_scene = std::mem::replace(&mut physics.scene, empty_scene);
        self.bp_host.physics = Some(live_scene);

        let res = f(self);

        if let Some(restored_scene) = self.bp_host.physics.take() {
            physics.scene = restored_scene;
        }
        std::mem::swap(&mut self.bp_host.mods, mod_runtime);
        std::mem::swap(&mut self.bp_host.world, world);
        res
    }

    /// Converts parsed `ark-mods-runtime::ini::ServerConfig` into `ark-gameplay::ServerRules`.
    pub fn rules_from_config(cfg: &ServerConfig) -> ServerRules {
        let mut rules = ServerRules::default();
        let gus = &cfg.user_settings;
        let game = &cfg.game;

        rules.xp_multiplier = gus.xp_multiplier;
        rules.taming_speed_multiplier = gus.taming_speed_multiplier;
        rules.harvest_amount_multiplier = gus.harvest_amount_multiplier;
        rules.harvest_health_multiplier = gus.harvest_health_multiplier;
        rules.global_spoiling_time_multiplier = gus.global_spoiling_time_multiplier;
        rules.resources_respawn_period_multiplier = gus.resources_respawn_period_multiplier;
        rules.difficulty_offset = gus.difficulty_offset;
        if let Some(ov) = gus.override_official_difficulty {
            rules.override_official_difficulty = ov;
        }
        rules.server_pve = gus.server_pve;
        rules.egg_hatch_speed_multiplier = game.egg_hatch_speed_multiplier;
        rules.baby_mature_speed_multiplier = game.baby_mature_speed_multiplier;
        rules.baby_imprinting_stat_scale_multiplier = game.baby_imprinting_stat_scale_multiplier;
        rules.mating_interval_multiplier = game.mating_interval_multiplier;
        rules.mating_speed_multiplier = game.mating_speed_multiplier;
        rules.baby_imprint_amount_multiplier = game.baby_imprint_amount_multiplier;
        rules.baby_cuddle_interval_multiplier = game.baby_cuddle_interval_multiplier;
        rules.baby_cuddle_grace_period_multiplier = game.baby_cuddle_grace_period_multiplier;
        rules.baby_cuddle_lose_imprint_quality_speed_multiplier =
            game.baby_cuddle_lose_imprint_quality_speed_multiplier;
        rules.crop_growth_speed_multiplier = game.crop_growth_speed_multiplier;
        rules.crop_decay_speed_multiplier = game.crop_decay_speed_multiplier;
        rules.allow_anyone_baby_imprint_cuddle = gus.allow_anyone_baby_imprint_cuddle;

        let mut mults = StatMultipliers::official_defaults();
        for i in 0..STAT_COUNT {
            if let Some(v) = game.per_level_stats_multiplier_player[i] {
                mults.player[i] = v;
            }
            if let Some(v) = game.per_level_stats_multiplier_dino_wild[i] {
                mults.dino_wild[i] = v;
            }
            if let Some(v) = game.per_level_stats_multiplier_dino_tamed[i] {
                mults.dino_tamed[i] = v;
            }
            if let Some(v) = game.per_level_stats_multiplier_dino_tamed_add[i] {
                mults.dino_tamed_add[i] = v;
            }
            if let Some(v) = game.per_level_stats_multiplier_dino_tamed_affinity[i] {
                mults.dino_tamed_affinity[i] = v;
            }
        }
        mults.baby_imprinting_stat_scale = game.baby_imprinting_stat_scale_multiplier;
        rules.stat_multipliers = mults;

        // `AShooterGameMode::InitGameState` config mirrors (stock decompile
        // `AShooterGameMode.c:15367`): typed ini fields win, then raw
        // `[ServerSettings]` / `[/Script/ShooterGame.ShooterGameMode]` keys,
        // then the stock ctor defaults in `GameStateConfig::default`.
        {
            let gs = &mut rules.game_state_config;
            gs.day_cycle_speed_scale = gus.day_cycle_speed_scale;
            gs.day_time_speed_scale = gus.day_time_speed_scale;
            gs.night_time_speed_scale = gus.night_time_speed_scale;
            gs.egg_hatch_speed_multiplier = rules.egg_hatch_speed_multiplier;
            gs.global_spoiling_time_multiplier = gus.global_spoiling_time_multiplier;
            gs.global_item_decomposition_time_multiplier =
                gus.global_item_decomposition_time_multiplier;
            gs.global_corpse_decomposition_time_multiplier =
                gus.global_corpse_decomposition_time_multiplier;
            gs.item_stack_size_multiplier = gus.item_stack_size_multiplier;
            gs.auto_save_period_minutes = gus.auto_save_period_minutes;
            gs.max_structures_in_range_raw = gus.max_structures_in_range;
            gs.b_server_hardcore = gus.server_hardcore;
            gs.b_allow_third_person_player = gus.allow_third_person_player;
            gs.b_server_crosshair = gus.server_crosshair;
            gs.b_map_player_location = gus.show_map_player_location;
            gs.b_allow_integrated_splus_structures = gus.allow_integrated_splus_structures;
            gs.b_allow_cave_building_pve = gus.allow_cave_building_pve;
            gs.b_allow_anyone_baby_imprint_cuddle = gus.allow_anyone_baby_imprint_cuddle;
            gs.b_admin_logging = gus.admin_logging;
            gs.b_use_singleplayer_settings = game.use_singleplayer_settings;
            gs.b_allow_raid_dino_feeding = game.allow_raid_dino_feeding;
            gs.b_prevent_download_survivors = gus.cluster.prevent_download_survivors;
            gs.b_prevent_download_items = gus.cluster.prevent_download_items;
            gs.b_prevent_download_dinos = gus.cluster.prevent_download_dinos;
            gs.cluster_id = gus.cluster.cluster_id.clone().unwrap_or_default();

            let raw_f32 = |section: &str, key: &str| -> Option<f32> {
                gus.raw
                    .section(section)
                    .and_then(|s| s.get_f32(key))
                    .or_else(|| game.raw.section(section).and_then(|s| s.get_f32(key)))
            };
            let raw_bool = |section: &str, key: &str| -> Option<bool> {
                gus.raw
                    .section(section)
                    .and_then(|s| s.get_bool(key))
                    .or_else(|| game.raw.section(section).and_then(|s| s.get_bool(key)))
            };
            const SS: &str = "ServerSettings";
            const GM: &str = "/Script/ShooterGame.ShooterGameMode";
            rules.allow_flyer_speed_leveling = raw_bool(GM, "bAllowFlyerSpeedLeveling").unwrap_or(false);
            if let Some(v) = raw_f32(SS, "PvEStructureDecayPeriodMultiplier")
                .or_else(|| raw_f32(GM, "PvEStructureDecayPeriodMultiplier"))
            {
                gs.pve_structure_decay_period_multiplier = v;
                rules.pve_structure_decay_period_multiplier = v;
            }
            if let Some(v) = raw_f32(SS, "PvEDinoDecayPeriodMultiplier")
                .or_else(|| raw_f32(GM, "PvEDinoDecayPeriodMultiplier"))
            {
                gs.pve_dino_decay_period_multiplier = v;
            }
            if let Some(v) = raw_bool(SS, "bDisableStructureDecayPvE")
                .or_else(|| raw_bool(GM, "bDisableStructureDecayPvE"))
            {
                gs.b_disable_structure_decay_pve = v;
                rules.disable_structure_decay_pve = v;
            }
            if let Some(v) = raw_bool(SS, "bDisableDinoDecayPvE")
                .or_else(|| raw_bool(GM, "bDisableDinoDecayPvE"))
            {
                gs.b_disable_dino_decay_pve = v;
            }
            if let Some(v) = raw_bool(SS, "bPvPStructureDecay")
                .or_else(|| raw_bool(GM, "bPvPStructureDecay"))
            {
                gs.b_pvp_structure_decay = v;
                rules.pvp_structure_decay = v;
            }
            if let Some(v) = raw_f32(SS, "FastDecayInterval").or_else(|| raw_f32(GM, "FastDecayInterval"))
            {
                gs.fast_decay_interval_secs = v;
                rules.fast_decay_interval_secs = v;
            }
            if let Some(v) = raw_f32(SS, "MaxTamedDinos").or_else(|| raw_f32(GM, "MaxTamedDinos")) {
                gs.max_tamed_dinos = v;
            }
            if let Some(v) =
                raw_f32(SS, "HairGrowthSpeedMultiplier").or_else(|| raw_f32(GM, "HairGrowthSpeedMultiplier"))
            {
                gs.hair_growth_speed_multiplier = v;
            }
            if let Some(v) =
                raw_f32(SS, "TribeNameChangeCooldown").or_else(|| raw_f32(GM, "TribeNameChangeCooldown"))
            {
                gs.tribe_name_change_cooldown = v;
            }
            if let Some(v) = raw_f32(SS, "MaxStructuresInSmallRadius")
                .or_else(|| raw_f32(GM, "MaxStructuresInSmallRadius"))
            {
                gs.max_structures_in_small_radius = v as i32;
            }
            if let Some(v) = raw_f32(SS, "RadiusStructuresInSmallRadius")
                .or_else(|| raw_f32(GM, "RadiusStructuresInSmallRadius"))
            {
                gs.radius_structures_in_small_radius = v;
            }
            if let Some(v) = raw_f32(SS, "OxygenSwimSpeedStatMultiplier")
                .or_else(|| raw_f32(GM, "OxygenSwimSpeedStatMultiplier"))
            {
                gs.oxygen_swim_speed_stat_multiplier = v;
            }
            if let Some(v) = raw_bool(SS, "bServerAllowArkDownload")
                .or_else(|| raw_bool(GM, "bServerAllowArkDownload"))
            {
                gs.b_is_ark_downloads_allowed = v;
            }
            if let Some(v) =
                raw_bool(SS, "bAutoPvETimer").or_else(|| raw_bool(GM, "bAutoPvETimer"))
            {
                gs.b_auto_pve = v;
            }

            // Stock `InitGameState`: name arrays copied from GameMode;
            // `bDisableDinoTaming`/`bDisableDinoBreeding` insert "A" at index 0.
            let raw_names = |key: &str| -> Vec<String> {
                let mut out = Vec::new();
                if let Some(sec) = game.raw.section(GM) {
                    for v in sec.get_all(key) {
                        let v = v.trim();
                        if !v.is_empty() {
                            out.push(v.to_string());
                        }
                    }
                }
                out
            };
            gs.prevent_dino_tame_class_names = raw_names("PreventDinoTameClassNames");
            if raw_bool(GM, "bDisableDinoTaming").unwrap_or(false) {
                gs.prevent_dino_tame_class_names.insert(0, "A".to_string());
            }
            gs.prevent_breeding_for_class_names = raw_names("PreventBreedingForClassNames");
            if raw_bool(GM, "bDisableDinoBreeding").unwrap_or(false) {
                gs.prevent_breeding_for_class_names.insert(0, "A".to_string());
            }
            gs.prevent_transfer_for_class_names = raw_names("PreventTransferForClassNames");
        }
        rules
    }

    /// Loads sibling `.arkprofile` and `.arktribe` files from `save_dir` into the runtime.
    pub fn load_profiles_and_tribes(&mut self, save_dir: &std::path::Path) -> (usize, usize) {
        let mut profiles_loaded = 0usize;
        let mut tribes_loaded = 0usize;
        let Ok(rd) = std::fs::read_dir(save_dir) else {
            return (0, 0);
        };
        for entry in rd.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            match ext.as_str() {
                "arkprofile" => {
                    if let Ok(bytes) = std::fs::read(&path)
                        && let Ok(profile) = ArkProfile::read(&bytes)
                    {
                        let key = profile
                            .unique_id()
                            .map(|u| u.id)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(stem);
                        self.profiles.insert(key, profile);
                        profiles_loaded += 1;
                    }
                }
                "arktribe" => {
                    if let Ok(bytes) = std::fs::read(&path)
                        && let Ok(tribe) = ArkTribe::read(&bytes)
                    {
                        let tid = tribe
                            .tribe_id()
                            .or_else(|| stem.parse::<i32>().ok())
                            .unwrap_or(0);
                        let tname = tribe
                            .tribe_name()
                            .unwrap_or_else(|| format!("Tribe_{tid}"));
                        let owner = tribe.owner_player_data_id().unwrap_or(0) as u64;
                        self.tribes
                            .create_tribe(tid, tname, owner, TribeGovernance::default());
                        // Hydrate the FULL `.arktribe` member list: every
                        // `MembersPlayerDataID` entry (paired with its
                        // `MembersPlayerName`, e.g. both `"Human"` and `"Sismeel"`).
                        let member_names = tribe.members_player_names();
                        let member_ids = tribe.members_player_data_ids();
                        for (i, &member_id) in member_ids.iter().enumerate() {
                            // Names stay paired in `tribe_files` below; the registry
                            // keys membership by PlayerDataID.
                            let _paired_name = member_names.get(i);
                            self.tribes.add_member(
                                tid,
                                member_id as u64,
                                owner != 0 && member_id as u64 == owner,
                                if owner != 0 && member_id as u64 == owner { 10 } else { 0 },
                            );
                        }
                        if owner != 0
                            && !member_ids.iter().any(|&m| m as u64 == owner)
                        {
                            self.tribes.add_member(tid, owner, true, 10);
                        }
                        self.tribe_files.insert(tid, tribe);
                        tribes_loaded += 1;
                    }
                }
                _ => {}
            }
        }
        (profiles_loaded, tribes_loaded)
    }

    /// Hydrates all gameplay actors/components from `world` into compact typed subsystems
    /// and registers UE 4.5 tick groups & periodic `FTimerManager` timers.
    pub fn hydrate_from_world(
        &mut self,
        world: &mut World,
        auto_save_minutes: f32,
    ) -> HydrationReport {
        self.foundations.reset();
        let mut report = HydrationReport {
            total_world_objects: world.objects().len(),
            profiles_loaded: self.profiles.len(),
            tribes_loaded: self.tribe_files.len(),
            ..HydrationReport::default()
        };

        let world_time = world.clock().world_time_seconds();
        let all_ids: Vec<ObjectId> = world.objects().iter_ids().collect();

        // Saved day clock: stock `.ark` persists `DayNumber`/`DayTime` on the
        // `ShooterGameState` object (never derived from `world_time / 86400`).
        self.adopt_saved_day_clock(world);

        // Mount pre-pass (stock basing + saddle ground truth from the save):
        // - equipped saddle items (`bEquippedItem` + OwnerInventory -> dino) feed
        //   `dino_saddles`, the source for the CanRide saddle gate;
        // - structures carrying a `SaddleDino` weak ref register platform basing so
        //   they ride their platform/raft (`SetDinoSaddleAttachment` saved state).
        {
            let resolve_ref = |world: &World, id: ObjectId, prop: &str| -> Option<ObjectId> {
                let SavedObjRef::Index(idx) = world.objects().get_obj_ref(id, world.names(), prop)? else {
                    return None;
                };
                if idx < 0 {
                    return None;
                }
                world.objects().resolve_save_index(idx).or_else(|| {
                    let direct = ObjectId {
                        index: idx as u32,
                        generation: 0,
                    };
                    world.objects().is_active(direct).then_some(direct)
                })
            };
            for &id in &all_ids {
                if !world.objects().is_active(id) {
                    continue;
                }
                let kind = world.objects().kind_of(id).unwrap_or(ObjectKind::Object);
                if kind == ObjectKind::Structure {
                    if let Some(base) = resolve_ref(world, id, "SaddleDino") {
                        let mut basing = std::mem::take(&mut self.platform_basing);
                        basing.hydrate_from_saved(world, id, Some(base));
                        self.platform_basing = basing;
                    }
                    continue;
                }
                let cls = world
                    .objects()
                    .class_of(id)
                    .map(|c| world.names().resolve(c))
                    .unwrap_or_default();
                if cls.is_empty() || !crate::cdo_compiler::name_has_token(&cls, "saddle") {
                    continue;
                }
                if world.objects().get_bool(id, world.names(), "bEquippedItem") != Some(true) {
                    continue;
                }
                let Some(inv) = resolve_ref(world, id, "OwnerInventory") else {
                    continue;
                };
                if let Some(dino) = world.objects().outer_of(inv)
                    && world.objects().kind_of(dino) == Some(ObjectKind::Dino)
                {
                    self.dino_saddles.insert(dino, cls);
                }
            }
        }

        // Pre-pass: map saved dino status components to their owning species + tamed flag so
        // status hydration installs the real per-species `StatusSpeciesDefaults` instead of
        // the old Rex default for every dino.
        let mut dino_classes: HashMap<ObjectId, (String, bool)> = HashMap::new();
        for &id in &all_ids {
            if world.objects().kind_of(id) != Some(ObjectKind::Dino)
                || !world.objects().is_active(id)
            {
                continue;
            }
            let Some(cls_ref) = world.objects().class_of(id) else {
                continue;
            };
            let cls = world.names().resolve(cls_ref);
            let team = world
                .objects()
                .get_i32(id, world.names(), "TargetingTeam")
                .unwrap_or(0);
            dino_classes.insert(id, (cls, team >= 50_000));
        }
        let mut status_owners = HashMap::new();
        let mut dinos_with_status: HashSet<ObjectId> = HashSet::new();
        for &id in &all_ids {
            if !world.objects().is_active(id) {
                continue;
            }
            let kind = world.objects().kind_of(id).unwrap_or(ObjectKind::Object);
            if dino_classes.contains_key(&id) {
                if let Some(SavedObjRef::Index(idx)) = world
                    .objects()
                    .get_obj_ref(id, world.names(), "MyCharacterStatusComponent")
                    && idx >= 0
                {
                    let resolved = world
                        .objects()
                        .resolve_save_index(idx)
                        .or_else(|| {
                            let direct = ObjectId {
                                index: idx as u32,
                                generation: 0,
                            };
                            world.objects().is_active(direct).then_some(direct)
                        });
                    if let Some(sid) = resolved {
                        status_owners.insert(sid, id);
                        dinos_with_status.insert(id);
                    }
                }
                for child in world.objects().children_of(id) {
                    if !world.objects().is_active(child) {
                        continue;
                    }
                    let is_status = world
                        .objects()
                        .kind_of(child)
                        == Some(ObjectKind::DinoStatus)
                        || world
                            .objects()
                            .class_of(child)
                            .map(|c| crate::cdo_compiler::is_status_component_class_name(&world.names().resolve(c)))
                            .unwrap_or(false);
                    if is_status {
                        status_owners.insert(child, id);
                        dinos_with_status.insert(id);
                    }
                }
            } else if kind == ObjectKind::DinoStatus
                && let Some(outer) = world.objects().outer_of(id)
                && dino_classes.contains_key(&outer)
            {
                status_owners.insert(id, outer);
                dinos_with_status.insert(outer);
            }
        }

        let (structure_ids, aliases) = crate::live_world_sync::structure_ids(world, &all_ids);
        self.structure_aliases = aliases;
        self.reserved_structure_ids = structure_ids.values().copied().collect();
        let mut next_item_id: u64 = 1;
        let mut loose_items: Vec<(ObjectId, PrimalItem)> = Vec::new();
        let mut spawner_ids = Vec::new();
        let mut orphaned_horde_walls: Vec<ObjectId> = Vec::new();
        let has_active_horde_event = all_ids.iter().any(|&id| {
            world.objects().class_of(id).is_some_and(|c| {
                let cl = world.names().resolve(c);
                (crate::cdo_compiler::stem_has_token(&cl, "elementnode")
                    || crate::cdo_compiler::stem_has_token(&cl, "supplycrate_base_horde"))
                    && crate::cdo_compiler::stem_has_token(&cl, "horde")
            })
        });

        // Species data is constant for this load. Keep the memo local so
        // another save, new mod mounts or hot reloads always resolve afresh.
        let mut species = HashMap::new();
        let mut status_defaults = HashMap::new();
        for id in all_ids {
            let Some(class_ref) = world.objects().class_of(id) else {
                continue;
            };
            let class_name = world.names().resolve(class_ref);
            let kind = world.objects().kind_of(id).unwrap_or(ObjectKind::Object);
            let lower = class_name.to_ascii_lowercase();

            match kind {
                ObjectKind::Dino => {
                    let loc = world.objects().location_of(id).unwrap_or([0.0; 6]);
                    let saved_team = world
                        .objects()
                        .get_i32(id, world.names(), "TargetingTeam")
                        .and_then(|team| u32::try_from(team).ok());
                    // The wild/tribe boundary classifies an ID, it doesn't
                    // replace every saved wild species' team with 1.
                    let team = TargetingTeam::from_raw_team_id(saved_team.unwrap_or(1));
                    let is_tamed = team.is_tribe();
                    let (classification, stasis_mult, is_ground_species) = *species.entry(class_ref).or_insert_with(|| {
                        let mult = self.stasis_range_multipliers.get(&lower).copied()
                            .filter(|m| m.is_finite() && *m > 0.0).unwrap_or(1.0);
                        let classification = self.classify_wild_dino_class(&class_name);
                        let flags = self.stasis_range_multipliers.get(&format!("{META_FLAGS_PREFIX}{lower}"))
                            .copied().unwrap_or(0.0) as u32;
                        let ground = classification.habitat == DinoHabitat::Land
                            && (flags & (DINO_FLAG_FLYER | DINO_FLAG_WATER)) == 0
                            && !crate::cdo_compiler::stem_has_token(&class_name, "bee_queen");
                        (classification, mult, ground)
                    });
                    let is_herbivore_flee =
                        classification.temperament == DinoTemperament::HerbivoreFlee;
                    if is_tamed {
                        self.friendly.restore_tame(world, id);
                        report.tamed_dinos += 1;
                    } else {
                        report.wild_dinos += 1;
                    }
                    let is_land_walker = !is_tamed && is_ground_species;
                    // All dinos start stasised at boot (0 players) matching stock ARK
                    // `AWorldSettings::ShouldStasis`; waking around players registers their
                    // `TickScheduler` function and materializes `DinoAIController` lazily.
                    self.max_dino_stasis_mult = self.max_dino_stasis_mult.max(stasis_mult);
                    self.dino_stubs.insert(
                        id,
                        StasisedDino {
                            pos: [loc[0], loc[1], loc[2]],
                            team,
                            is_tamed,
                            owner_tribe: is_tamed.then_some(team.raw_team_id()),
                            is_herbivore_flee,
                            habitat: classification.habitat,
                            is_land_walker,
                            bad_floor_penetrations: 0,
                            ground_clearance_z: None,
                            stasis_mult,
                            tick_id: None,
                        },
                    );
                    report.dinos_hydrated += 1;
                }
                ObjectKind::Structure => {
                    // Extinction `ElementWall_Horde_C::ReceiveBeginPlay` calls `K2_DestroyActor`
                    // on load when no parent HordeCrate / ElementNode event is active (horde
                    // events never persist across server restart).
                    if !has_active_horde_event && lower.starts_with("elementwall_horde") {
                        orphaned_horde_walls.push(id);
                        continue;
                    }
                    if self.structure_aliases.contains_key(&id) {
                        continue;
                    }
                    let Some(&sid) = structure_ids.get(&id) else { continue };
                    let loc = world.objects().location_of(id).unwrap_or([0.0; 6]);
                    let (mat, is_foundation, cdo_max_hp) = {
                        let sfacts = self
                            .cdos
                            .compile_structure(&class_name)
                            .unwrap_or_else(|| crate::cdo_compiler::CompiledStructureCdo::fallback(&class_name));
                        self.structure_bounds.register(world, id, sfacts.spatial);
                        self.foundations.register(id, &sfacts);
                        let max_h = sfacts
                            .max_health
                            .filter(|v| v.is_finite() && *v > 0.0)
                            .unwrap_or(10_000.0);
                        (sfacts.structure_material, sfacts.is_foundation(), max_h)
                    };
                    let team = world
                        .objects()
                        .get_i32(id, world.names(), "TargetingTeam")
                        .unwrap_or(0);
                    let saved_hp = world
                        .objects()
                        .get_f32(id, world.names(), "Health")
                        .filter(|v| v.is_finite() && *v > 0.0);
                    let saved_max_hp = world
                        .objects()
                        .get_f32(id, world.names(), "MaxHealth")
                        .filter(|v| v.is_finite() && *v > 0.0);
                    let max_hp = saved_max_hp
                        .unwrap_or(cdo_max_hp)
                        .max(saved_hp.unwrap_or(0.0));
                    let hp = saved_hp.unwrap_or(max_hp).min(max_hp);
                    let mut st = Structure::new(
                        sid,
                        class_name,
                        mat,
                        GpVec3::new(loc[0], loc[1], loc[2]),
                        team,
                        0,
                        max_hp,
                        is_foundation,
                        world_time,
                    );
                    st.linked_structures = crate::live_world_sync::saved_structure_links(world, id, &structure_ids);
                    st.health = hp;
                    st.rotation = GpRotator::new(loc[3], loc[4], loc[5]);
                    if let Some(owner) = world.objects().get_str(id, world.names(), "OwnerName") {
                        st.owner_name = owner;
                    }
                    if let Some(snapped) =
                        world.objects().get_bool(id, world.names(), "bWasPlacementSnapped")
                    {
                        st.was_placement_snapped = snapped;
                    }
                    st.immune_to_auto_demolish = world
                        .objects()
                        .get_bool(id, world.names(), "bImmuneToAutoDemolish")
                        .unwrap_or(false);
                    st.last_in_ally_range_time = friendly::restored_time(world, id);
                    self.structures.insert(id, st);
                    report.structures_hydrated += 1;
                }
                ObjectKind::Item => {
                    let qty = world
                        .objects()
                        .get_u32(id, world.names(), "ItemQuantity")
                        .unwrap_or(1)
                        .max(1);
                    let mut item = PrimalItem::resource(next_item_id, class_name.clone(), qty, qty.max(100), 0.1);
                    if let Some(facts) = self.cdos.compile_item(&class_name) {
                        facts.apply_weights(&mut item);
                    }
                    if let Some(dur) = world.objects().get_f32(id, world.names(), "ItemDurability") {
                        item.uses_durability = true;
                        item.durability = dur;
                        item.max_durability = item.max_durability.max(dur);
                    } else {
                        mark_item_default_durability(&mut item, &class_name);
                    }
                    populate_item_quality_and_stats_from_world(world, id, &mut item);
                    next_item_id += 1;
                    loose_items.push((id, item));
                    report.items_hydrated += 1;
                }
                ObjectKind::DinoStatus => {
                    let actor = status_owners.get(&id).copied();
                    let owner = actor.and_then(|oid| dino_classes.get(&oid));
                    let is_dino = owner.is_some() || crate::cdo_compiler::stem_has_token(&class_name, "dino");
                    let is_tamed = owner.is_some_and(|(_, tamed)| *tamed);
                    let defaults = if is_dino {
                        let key = owner.map_or(&class_name, |(class, _)| class);
                        status_defaults.entry((key.clone(), class_ref))
                            .or_insert_with(|| self.world_cdos.saved_dino_defaults(key, &class_name)).clone()
                    } else {
                        StatusSpeciesDefaults::human_player()
                    };
                    let mut wild_points = [0u8; STAT_COUNT];
                    let mut tamed_points = [0u8; STAT_COUNT];
                    for i in 0..STAT_COUNT {
                        if let Some(v) = world_indexed_byte(&world, id, "NumberOfLevelUpPointsApplied", i as i32) {
                            wild_points[i] = v;
                        }
                        if let Some(v) = world_indexed_byte(&world, id, "NumberOfLevelUpPointsAppliedTamed", i as i32) {
                            tamed_points[i] = v;
                        }
                    }
                    let mut status =
                        CharacterStatus::new(defaults, wild_points, is_tamed, &self.rules.stat_multipliers);
                    status.tamed_points = tamed_points;
                    if let Some(bl) = world.objects().get_i32(id, world.names(), "BaseCharacterLevel") {
                        status.base_character_level = bl;
                    }
                    if let Some(el) = world_small_u32(&world, id, "ExtraCharacterLevel") {
                        status.extra_character_level = el.min(u16::MAX as u32) as u16;
                    }
                    if let Some(xp) = world.objects().get_f32(id, world.names(), "ExperiencePoints") {
                        status.experience_points = xp;
                    }
                    if let Some(imp) = world.objects().get_f32(id, world.names(), "DinoImprintingQuality") {
                        status.imprinting_quality = imp;
                    }
                    if let Some(ineff) = world.objects().get_f32(id, world.names(), "TamedIneffectivenessModifier") {
                        status.tamed_ineffectiveness_modifier = ineff;
                    }
                    let is_flyer = owner.is_some_and(|(cls, _)| {
                        self.world_cdos.cached_species(cls).is_some_and(|facts| facts.is_flyer_dino)
                    });
                    status.strip_non_levelable_points(is_flyer, self.rules.allow_flyer_speed_leveling);
                    status.rescale_all_max_stats(&self.rules.stat_multipliers);
                    // APrimalDinoCharacter::BeginPlay 0067b306 -> 0067c1d7.
                    // On reload only the maximum is scaled. Current health in
                    // the save already belongs to this particular animal.
                    if let Some(oid) = actor
                        && world.objects().get_bool(oid, world.names(), "bServerInitializedDino") == Some(true)
                        && let Some(scale) = world.objects().get_f32(oid, world.names(), "WildRandomScale")
                            .filter(|s| s.is_finite() && *s > 0.0)
                    {
                        status.max_values[Stat::Health.index()] *= scale;
                    }
                    for stat in 0..STAT_COUNT {
                        if let Some(v) = world_indexed_f32(&world, id, "CurrentStatusValues", stat as i32)
                            .or_else(|| world_indexed_f32(&world, id, "ReplicatedCurrentStatusValues", stat as i32))
                        {
                            status.current_values[stat] = v;
                            if v.is_finite() && v > status.max_values[stat] {
                                status.max_values[stat] = v;
                            }
                        }
                    }
                    self.statuses.insert(id, status);
                    report.status_components_hydrated += 1;
                }
                ObjectKind::Inventory => {
                    let preset = crate::cdo_compiler::container_spoil_preset(&class_name);
                    self.inventories
                        .insert(id, Inventory::new(300, 10_000.0, preset));
                    report.inventories_hydrated += 1;
                }
                ObjectKind::Character => {
                    // Saved sleeping/offline survivor pawn: track status & inventory container.
                    let saved = resolve_saved_status_component(world, id);
                    let mut status = CharacterStatus::new(
                        StatusSpeciesDefaults::human_player(),
                        saved.map(|sid| saved_survivor_points(world, sid)).unwrap_or_default(),
                        false,
                        &self.rules.stat_multipliers,
                    );
                    if let Some(sid) = saved {
                        status.extra_character_level = world_small_u32(world, sid, "ExtraCharacterLevel")
                            .unwrap_or_default().min(u16::MAX as u32) as u16;
                        status.rescale_all_max_stats(&self.rules.stat_multipliers);
                        status.set_all_stats_to_max();
                        apply_survivor_values(&mut status, &saved_survivor_values(world, sid));
                    }
                    self.statuses.insert(id, status);
                    self.buffs.insert(id, BuffContainer::new());
                    report.status_components_hydrated += 1;
                }
                ObjectKind::Component => {
                    // Engine/character sub-components handled via parent actors.
                }
                ObjectKind::Actor | ObjectKind::Object => {
                    if crate::cdo_compiler::stem_has_token(&class_name, "npczonemanager") {
                        let mut zm = NpcZoneManager::new(24, 48);
                        zm.entries.push(NpcSpawnEntry::simple("Dodo_Character_BP_C", 1.0));
                        zm.entries.push(NpcSpawnEntry::simple("Para_Character_BP_C", 0.6));
                        zm.entries.push(NpcSpawnEntry::simple("Raptor_Character_BP_C", 0.4));
                        self.spawners.insert(id, zm);
                        spawner_ids.push(id);
                        report.spawners_hydrated += 1;
                    } else if !is_known_engine_class(&lower) {
                        *report.unhandled_classes.entry(class_name).or_insert(0) += 1;
                    }
                }
            }
        }

        if !orphaned_horde_walls.is_empty() {
            for wid in orphaned_horde_walls {
                world.destroy(wid);
            }
            world.flush_pending_kill();
        }

        // Hydrated dino actors whose saved status component was absent still need a live
        // species status so replication never falls back to a flat HP or Rex defaults.
        let dinos_needing_status: Vec<(ObjectId, String, bool)> = dino_classes
            .iter()
            .filter(|(id, _)| !dinos_with_status.contains(id) && !self.statuses.contains_key(id))
            .map(|(&id, (cls, tamed))| (id, cls.clone(), *tamed))
            .collect();
        for (dino_id, cls, is_tamed) in dinos_needing_status {
            let defaults = self.world_cdos.species_status_defaults(&cls);
            let status = CharacterStatus::new(
                defaults,
                [0u8; STAT_COUNT],
                is_tamed,
                &self.rules.stat_multipliers,
            );
            self.statuses.insert(dino_id, status);
        }

        // Attach hydrated items to their parent InventoryComponent via `OwnerInventory`
        // (real `.ark` saves) or outer chain, skipping hidden engram blueprint entries.
        let global_spoil = self.rules.global_spoiling_time_multiplier;
        for (item_obj_id, item) in loose_items {
            if world.objects().get_bool(item_obj_id, world.names(), "bIsEngram") == Some(true) {
                continue;
            }
            let owner = match world.objects().get_obj_ref(item_obj_id, world.names(), "OwnerInventory") {
                Some(SavedObjRef::Index(idx)) if idx >= 0 => world.objects().resolve_save_index(idx),
                _ => None,
            }
            .or_else(|| world.objects().outer_of(item_obj_id));
            if let Some(outer) = owner
                && let Some(inv) = self.inventories.get_mut(&outer)
            {
                let _ = inv.add_item(item, global_spoil);
            }
        }

        // Schedule standard periodic `FTimerManager` world maintenance timers.
        world.set_timer(None, 1.0, true, Some(1.0), timer_ids::SPOILAGE_PASS);
        world.set_timer(None, 30.0, true, Some(30.0), timer_ids::STRUCTURE_DECAY_PASS);
        world.set_timer(None, 60.0, true, Some(60.0), timer_ids::SPAWNER_REPLENISH);
        let auto_save_secs = (auto_save_minutes.max(1.0)) * 60.0;
        world.set_timer(
            None,
            auto_save_secs,
            true,
            Some(auto_save_secs),
            timer_ids::AUTO_SAVE,
        );
        report.timers_scheduled = 4;

        report
    }

    /// Allocates a unique 64-bit live item ID.
    pub fn alloc_item_id(&mut self) -> u64 {
        let id = self.next_live_item_id;
        self.next_live_item_id = self.next_live_item_id.wrapping_add(1).max(1);
        id
    }

    /// Allocates a unique live structure ID.
    pub fn alloc_structure_id(&mut self) -> StructureId {
        while !self.reserved_structure_ids.insert(self.next_live_structure_id) {
            self.next_live_structure_id = self.next_live_structure_id.wrapping_add(1).max(1);
        }
        let id = self.next_live_structure_id;
        self.next_live_structure_id = self.next_live_structure_id.wrapping_add(1).max(1);
        id
    }

    /// Looks up a previously saved survivor pawn + `.arkprofile` for `steam_id` so rejoining
    /// restores exact coordinates, rotation, stats, learned engrams, and inventory items.
    ///
    /// Matches stock C++ pawns (`PlayerPawnTest_Male_C`/`_Female_C` saved by `ShooterGameServer`)
    /// by `LinkedPlayerDataID == <steam_id>.arkprofile`'s `PlayerDataID` as well as Rust-native
    /// pawns by `OpenArkSteamId`, and matches the saved inventory/items by outer chain /
    /// `MyInventoryComponent` / `OwnerInventory` object references as well as
    /// `OpenArkOwnerSteamId`, so a `C++ -> Rust` handover restores the exact stock survivor.
    pub fn find_saved_player(&self, world: &World, steam_id: u64) -> Option<RestoredPlayerState> {
        let sid_str = steam_id.to_string();
        let profile = self.profiles.get(&sid_str);
        let profile_player_data_id = profile
            .and_then(ArkProfile::player_data_id)
            .filter(|&id| id != 0);

        // Search `World` for a saved `PlayerPawn*` linked to this player (stock or Rust-native).
        // Prefer an exact `LinkedPlayerDataID` match over `OpenArkSteamId` and skip dead pawns
        // so a stale dead pawn can never shadow a live Stock C++ survivor.
        let mut found_by_data_id: Option<(ObjectId, [f32; 6])> = None;
        let mut found_by_steam_id: Option<(ObjectId, [f32; 6])> = None;
        for id in world.objects().iter_ids() {
            if !world.objects().is_active(id) {
                continue;
            }
            let Some(cls_ref) = world.objects().class_of(id) else {
                continue;
            };
            let cls = world.names().resolve(cls_ref);
            if !crate::cdo_compiler::is_player_pawn_class_name(&cls) {
                continue;
            }
            if world.objects().get_bool(id, world.names(), "bIsDead") == Some(true) {
                continue;
            }
            let Some(loc) = world.objects().location_of(id) else {
                continue;
            };
            let by_player_data_id = profile_player_data_id
                .is_some_and(|pid| prop_u64_matches(world, id, "LinkedPlayerDataID", pid));
            if by_player_data_id {
                found_by_data_id = Some((id, loc));
                break;
            }
            let by_steam_id = world
                .objects()
                .get_str(id, world.names(), "OpenArkSteamId")
                .and_then(|s| s.parse::<u64>().ok())
                == Some(steam_id);
            if by_steam_id && found_by_steam_id.is_none() {
                found_by_steam_id = Some((id, loc));
            }
        }
        let found_pawn = found_by_data_id.or(found_by_steam_id);

        let (existing_pawn_id, loc) = found_pawn?;
        let player_data_id = profile_player_data_id
            .or_else(|| prop_u64_value(world, existing_pawn_id, "LinkedPlayerDataID"))
            .filter(|&id| id != 0);
        // Stock C++ pawn: matched via the profile's `PlayerDataID` (or carries a
        // `LinkedPlayerDataID` at all). Rust-native pawns match by `OpenArkSteamId` only.
        let is_stock_pawn = found_by_data_id.is_some()
            || prop_u64_value(world, existing_pawn_id, "LinkedPlayerDataID").is_some_and(|v| v != 0);

        // Saved status component: pawn `MyCharacterStatusComponent` ref (`Index` ->
        // `resolve_save_index`), falling back to a status child component by outer chain.
        let status_comp_id = resolve_saved_status_component(world, existing_pawn_id);
        // Missing indexed stats stay `NaN`: spawn skips non-finite slots so a
        // partially-saved status component never zeroes the unrecorded stats.
        let current_status_values = status_comp_id.map(|sid| saved_survivor_values(world, sid));
        let hypo_insulation_saved = status_comp_id
            .and_then(|sid| {
                world
                    .objects()
                    .get_f32(sid, world.names(), "LastHypothermalCharacterInsulationValue")
            })
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let hyper_insulation_saved = status_comp_id
            .and_then(|sid| {
                world
                    .objects()
                    .get_f32(sid, world.names(), "LastHyperthermalCharacterInsulationValue")
            })
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);

        // Identity/appearance straight off the saved pawn.
        let body_colors = read_body_colors(world, existing_pawn_id);
        let facial_hair_growth = world
            .objects()
            .get_f32(existing_pawn_id, world.names(), "PercentOfFullFacialHairGrowth")
            .filter(|v| v.is_finite())
            .unwrap_or(0.25);
        let head_hair_growth = world
            .objects()
            .get_f32(existing_pawn_id, world.names(), "PercentOfFullHeadHairGrowth")
            .filter(|v| v.is_finite())
            .unwrap_or(0.25);
        let pawn_current_weapon_ref = world
            .objects()
            .get_obj_ref(existing_pawn_id, world.names(), "CurrentWeapon");

        // The pawn's own `MyInventoryComponent` object reference, when the stock save carries one.
        let pawn_inv_ref = world
            .objects()
            .get_obj_ref(existing_pawn_id, world.names(), "MyInventoryComponent");

        // Find the saved inventory component: by `OpenArkOwnerSteamId`, by outer == pawn,
        // or by the pawn's `MyInventoryComponent` reference — whichever the save recorded.
        let mut existing_inv_id = None;
        for id in world.objects().iter_ids() {
            if !world.objects().is_active(id) {
                continue;
            }
            let Some(cls_ref) = world.objects().class_of(id) else {
                continue;
            };
            if !crate::cdo_compiler::stem_has_token(&world.names().resolve(cls_ref), "primalinventory") {
                continue;
            }
            let owner_sid = world
                .objects()
                .get_str(id, world.names(), "OpenArkOwnerSteamId")
                .and_then(|s| s.parse::<u64>().ok());
            let by_outer = world.objects().outer_of(id) == Some(existing_pawn_id);
            let by_ref = pawn_inv_ref
                .as_ref()
                .is_some_and(|r| obj_ref_matches(world, r, id));
            if owner_sid == Some(steam_id) || by_outer || by_ref {
                existing_inv_id = Some(id);
                break;
            }
        }

        // Collect ALL non-engram saved items owned by this player: `OpenArkOwnerSteamId == steam_id`
        // (Rust-native) or `OwnerInventory`/`outer == inv_id` (stock C++). Never filter out mod items
        // whose class name does not start with `PrimalItem` (e.g. `Bola_LR_C`, `Torch_LR_C`).
        let mut items = Vec::new();
        let mut equipped = Vec::new();
        let mut item_world_ids = Vec::new();
        let mut saved_engram_items: Vec<SavedEngram> = Vec::new();
        let mut default_slot_classes: [Option<String>; 10] = profile
            .map(ArkProfile::default_item_slot_classes)
            .unwrap_or([None, None, None, None, None, None, None, None, None, None]);
        let default_slot_engrams: [u8; 10] = profile
            .map(ArkProfile::default_item_slot_engrams)
            .unwrap_or([0u8; 10]);
        // (world object id, saved item id, `AssociatedWeapon` ref) for weapon matching.
        let mut weapon_candidates: Vec<(ObjectId, u64, Option<SavedObjRef>)> = Vec::new();
        for id in world.objects().iter_ids() {
            if !world.objects().is_active(id) {
                continue;
            }
            let Some(cls_ref) = world.objects().class_of(id) else {
                continue;
            };
            let cls = world.names().resolve(cls_ref);
            let owner_sid = world
                .objects()
                .get_str(id, world.names(), "OpenArkOwnerSteamId")
                .and_then(|s| s.parse::<u64>().ok());
            let by_owner_prop = owner_sid == Some(steam_id);
            let by_outer = existing_inv_id.is_some_and(|inv| world.objects().outer_of(id) == Some(inv));
            let by_owner_ref = existing_inv_id.is_some_and(|inv| {
                world
                    .objects()
                    .get_obj_ref(id, world.names(), "OwnerInventory")
                    .is_some_and(|r| obj_ref_matches(world, &r, inv))
            });
            if !(by_owner_prop || by_outer || by_owner_ref) {
                continue;
            }
            // Skip the inventory component itself if it carries `OpenArkOwnerSteamId`.
            if existing_inv_id == Some(id)
                || crate::cdo_compiler::stem_has_token(&cls, "primalinventory")
                || crate::cdo_compiler::is_player_pawn_class_name(&cls)
            {
                continue;
            }
            let saved_id = world
                .objects()
                .get_item_net_id(id, world.names())
                .map(|(id1, id2)| crate::net_bridge::combine_item_id(id1, id2))
                .or_else(|| {
                    world
                        .objects()
                        .get_str(id, world.names(), "OpenArkItemId")
                        .and_then(|s| s.parse::<u64>().ok())
                })
                .unwrap_or(u64::from(id.index) + 10_000);
            let slot = world
                .objects()
                .get_i32(id, world.names(), "SlotIndex")
                .filter(|&s| (0..10).contains(&s))
                .map(|s| s as u8);
            let facts = self.cdos.compile_item(&cls);
            let qty = world.objects().get_u32(id, world.names(), "ItemQuantity")
                .or_else(|| facts.as_ref().and_then(|c| c.default_item_quantity))
                .unwrap_or(1).max(1);
            let saved_durability = world.objects().get_f32(id, world.names(), "SavedDurability")
                .filter(|v| v.is_finite() && *v >= 0.0);
            let item_durability = world.objects().get_f32(id, world.names(), "ItemDurability")
                .filter(|v| v.is_finite() && *v >= 0.0);
            if world.objects().get_bool(id, world.names(), "bIsEngram") == Some(true) {
                let base = facts.as_ref().and_then(|c| c.base_wire_durability())
                    .unwrap_or_else(|| default_item_durability(&cls));
                saved_engram_items.push(SavedEngram {
                    class: cls,
                    id: saved_id,
                    creation_time: crate::live_world_sync::saved_creation_time(world, id),
                    custom_item_id: world.objects().get_i32(id, world.names(), "CustomItemID").unwrap_or(0),
                    slot,
                    quantity: qty,
                    durability: item_durability.or_else(|| saved_durability.map(|f| f.min(1.0) * base)).unwrap_or(0.0),
                    base_durability: base,
                });
                continue;
            }
            let is_equipped = world.objects().get_bool(id, world.names(), "bEquippedItem") == Some(true);
            let has_openark_item_id = world
                .objects()
                .get_str(id, world.names(), "OpenArkItemId")
                .is_some();
            // UE4 delta-omits a `SavedDurability`/`ItemDurability` of exactly `0.0`, so a
            // broken stock item carries NEITHER property. Undamaged stock items carry a
            // non-zero value in at least one of them.
            let has_saved_durability = item_durability.is_some() || saved_durability.is_some();
            let mut saved_dur_frac = saved_durability;
            let mut item = make_survival_item(saved_id, &cls, qty);
            item.creation_time = Some(crate::live_world_sync::saved_creation_time(world, id));
            item.max_stack = item.max_stack.max(qty);
            if let Some(dur) = item_durability {
                item.uses_durability = true;
                item.durability = dur;
                item.max_durability = item.max_durability.max(dur);
                if dur == 0.0 {
                    saved_dur_frac = Some(0.0);
                }
            } else {
                mark_item_default_durability(&mut item, &cls);
            }
            populate_item_quality_and_stats_from_world(world, id, &mut item);
            if world.objects().get_bool(id, world.names(), "bIsBlueprint") == Some(true) {
                item.is_blueprint = true;
            }
            // Broken-item rule: a durable restored item with NO saved durability in
            // either property is broken (`0.0`), never silently refilled to full.
            // Stock saves (profile-matched pawn, or items without the Rust-native
            // `OpenArkItemId` marker) zero immediately here; the `Some(0.0)` fraction
            // marker carries the broken state through spawn for every save shape so
            // `reconcile_restored_item_durability` cannot resurrect it to full there.
            if item.uses_durability && !has_saved_durability {
                saved_dur_frac = Some(0.0);
                if is_stock_pawn || !has_openark_item_id {
                    item.durability = 0.0;
                }
            }
            if let Some(s) = slot {
                let idx = s as usize;
                if default_slot_classes[idx].is_none() {
                    default_slot_classes[idx] = Some(cls.clone());
                }
            }
            weapon_candidates.push((
                id,
                item.id,
                world.objects().get_obj_ref(id, world.names(), "AssociatedWeapon"),
            ));
            if is_equipped {
                equipped.push((item, id, saved_dur_frac));
            } else {
                item_world_ids.push((item.id, id));
                items.push((item, slot, saved_dur_frac));
            }
        }

        // Equipped weapon: saved pawn `CurrentWeapon` matched to an inventory
        // item's `AssociatedWeapon` object reference.
        let restored_weapon_item_id = pawn_current_weapon_ref
            .as_ref()
            .filter(|r| !matches!(r, SavedObjRef::Index(i) if *i < 0))
            .and_then(|cur_ref| {
                weapon_candidates
                    .iter()
                    .find(|(_, _, assoc)| assoc.as_ref().is_some_and(|a| obj_refs_match(world, cur_ref, a)))
                    .map(|(_, saved_id, _)| *saved_id)
            });

        let extra_level = profile.and_then(ArkProfile::extra_character_level).unwrap_or(0);
        let xp = profile.and_then(ArkProfile::experience_points).unwrap_or(0.0);
        let level_up_points = profile
            .map(ArkProfile::level_up_points_applied)
            .or_else(|| status_comp_id.map(|sid| saved_survivor_points(world, sid)))
            .unwrap_or_default();
        // Stock Level 1 survivors start with 0 engram points; restored profiles keep their saved EP.
        let total_ep = profile.and_then(ArkProfile::total_engram_points).unwrap_or(0);
        let purchased_ep = profile.and_then(ArkProfile::purchased_engram_points).unwrap_or(0);
        let unlocked_engrams = profile.map(ArkProfile::engram_blueprints).unwrap_or_default();
        let character_name = profile
            .and_then(ArkProfile::character_name)
            .unwrap_or_default();
        let platform_profile_name = profile
            .and_then(ArkProfile::player_name)
            .unwrap_or_default();
        let (spawn_day_number, spawn_day_time) = profile
            .map(profile_spawn_day)
            .unwrap_or((None, None));

        Some(RestoredPlayerState {
            existing_pawn_id: Some(existing_pawn_id),
            existing_inv_id,
            player_data_id,
            location: [loc[0], loc[1], loc[2]],
            rotation: [loc[3], loc[4], loc[5]],
            extra_level,
            xp,
            level_up_points,
            engram_points_remaining: (total_ep - purchased_ep).max(0),
            unlocked_engrams,
            items,
            equipped,
            item_world_ids,
            current_status_values,
            hypo_insulation_saved,
            hyper_insulation_saved,
            character_name,
            platform_profile_name,
            body_colors,
            facial_hair_growth,
            head_hair_growth,
            saved_engram_items,
            total_engram_points: total_ep,
            purchased_engram_points: purchased_ep,
            spawn_day_number,
            spawn_day_time,
            restored_weapon_item_id,
            default_slot_classes,
            default_slot_engrams,
        })
    }

    /// Spawns a live survivor pawn + controller for a newly joined client connection,
    /// restoring any persisted `.ark` + `.arkprofile` state or seeding starter survival items.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_player_for_connection(
        &mut self,
        world: &mut World,
        connection_id: u32,
        steam_id: u64,
        player_name: String,
        net_controller_guid: NetworkGuid,
        net_pawn_guid: NetworkGuid,
        spawn_pos: [f32; 3],
    ) -> ObjectId {
        let restored = self.find_saved_player(world, steam_id);
        let (eff_pos, eff_rot) = restored
            .as_ref()
            .map(|r| (r.location, r.rotation))
            .unwrap_or((spawn_pos, [0.0; 3]));
        let loc = [eff_pos[0], eff_pos[1], eff_pos[2], eff_rot[0], eff_rot[1], eff_rot[2]];
        let controller_id = world.spawn_actor("ShooterPlayerController", loc);
        let pawn_id = restored
            .as_ref()
            .and_then(|r| r.existing_pawn_id)
            .filter(|&id| world.objects().is_active(id))
            .unwrap_or_else(|| world.spawn_actor("PlayerPawnTest_Male_C", loc));
        let _ = world.objects_mut().set_location(pawn_id, loc);
        let _ = world.set_prop_str(pawn_id, "PlayerName", &player_name);
        // Preserve the exact stock `PlayerDataID` when restoring a stock pawn so the next
        // `Rust -> C++` handover matches the same survivor; only Rust-native saves fall back
        // to the SteamID (which `new_minimal` also records as their `PlayerDataID`).
        let is_stock_pawn = restored
            .as_ref()
            .and_then(|r| r.player_data_id)
            .is_some_and(|id| id != 0 && id != steam_id);
        let player_data_id = restored
            .as_ref()
            .and_then(|r| r.player_data_id)
            .filter(|&id| id != 0)
            .or_else(|| {
                self.profiles
                    .get(&steam_id.to_string())
                    .and_then(ArkProfile::player_data_id)
                    .filter(|&id| id != 0)
            })
            .unwrap_or(steam_id);
        if !is_stock_pawn {
            let _ = world.set_prop_str(pawn_id, "OpenArkSteamId", &steam_id.to_string());
        }
        set_world_u64_prop(world, pawn_id, "LinkedPlayerDataID", player_data_id);
        set_world_bool_prop(world, pawn_id, "bIsSleeping", false);

        let inv_id = restored
            .as_ref()
            .and_then(|r| r.existing_inv_id)
            .filter(|&id| world.objects().is_active(id))
            .unwrap_or_else(|| {
                let id = world.spawn_actor("PrimalInventoryBP_Player_C", loc);
                let _ = world.set_prop_str(id, "OpenArkOwnerSteamId", &steam_id.to_string());
                id
            });

        let mut tc = TickConfig::new(pawn_id, TickGroup::PrePhysics);
        tc.tag = tick_tags::PLAYER_MOVEMENT;
        world.register_tick(tc);

        let mut sc = TickConfig::new(pawn_id, TickGroup::PostPhysics);
        sc.tag = tick_tags::CHARACTER_STATUS;
        world.register_tick(sc);

        // Ensure an `.arkprofile` exists in memory for this SteamID.
        let sid_key = steam_id.to_string();
        let pawn_team = world
            .objects()
            .get_i32(pawn_id, world.names(), "TargetingTeam")
            .filter(|&t| t != 0);
        // Stock: a survivor in no tribe rides under `TargetingTeam == LinkedPlayerDataID`
        // (Stage 149-D), not a fabricated `50_000 + connection_id` tribe band.
        let targeting_team = self
            .profiles
            .get(&sid_key)
            .and_then(ArkProfile::tribe_id)
            .filter(|&t| t != 0)
            .or(pawn_team)
            .unwrap_or_else(|| solo_targeting_team(player_data_id));
        self.profiles.entry(sid_key.clone()).or_insert_with(|| {
            ArkProfile::new_minimal(
                &sid_key,
                player_data_id,
                &player_name,
                &player_name,
                Some(targeting_team),
                "TheIsland",
            )
        });

        let move_cfg = MovementConfig {
            // PlayerPawnTest.CharMoveComp and the survivor slope override.
            // Keep the engine defaults for creatures and generic movement.
            max_walk_speed: SURVIVOR_WALK_SPEED,
            max_walk_speed_crouched: 200.0,
            max_walk_speed_prone: 75.0,
            // CalcVelocity gates the cooked backwards cap on this flag.
            reduce_backwards_movement: true,
            water_submerged_depth_threshold: 0.8,
            backwards_max_speed_multiplier: 0.65,
            max_step_height: 70.0,
            jump_z_velocity: 500.0,
            walkable_floor_z: 0.64278764,
            ..MovementConfig::default()
        };
        let mut movement = CharacterMovement::new(
            MoveVec3::new(eff_pos[0], eff_pos[1], eff_pos[2]),
            // PlayerPawnTest.CollisionCylinder, inherited unchanged by the
            // male and female survivors. A generic capsule embeds their feet.
            CapsuleShape { radius: 45.0, half_height: 86.0 },
            move_cfg,
        );
        movement.rotation = ark_movement::math::Rotator {
            pitch: eff_rot[0],
            yaw: eff_rot[1],
            roll: eff_rot[2],
        };
        movement.set_movement_mode(MovementMode::Walking, 0);

        let mut status = CharacterStatus::new(
            StatusSpeciesDefaults::human_player(),
            [0u8; STAT_COUNT],
            false,
            &self.rules.stat_multipliers,
        );
        let mut inventory = Inventory::new(300, 300.0, ContainerSpoilPreset::PlayerOrGround);
        let mut item_world_ids = HashMap::new();
        let mut hotbar_slots = HashMap::new();
        let mut unlocked_engrams = Vec::new();
        // Stock Level 1 survivors start with 0 engram points (earned on level-up).
        let mut engram_points_remaining = 0i32;
        // Restored-identity defaults (fresh survivors): connection name doubles as
        // character/platform name, stock appearance, no saved engram items.
        let mut hypo_insulation_saved = 0.0f32;
        let mut hyper_insulation_saved = 0.0f32;
        let mut character_name = player_name.clone();
        let mut platform_profile_name = player_name.clone();
        let mut body_colors = default_body_colors();
        let mut facial_hair_growth = 0.25f32;
        let mut head_hair_growth = 0.25f32;
        let mut saved_engram_items: Vec<SavedEngram> = Vec::new();
        let mut total_engram_points = 0i32;
        let mut purchased_engram_points = 0i32;
        self.sync_day_time_aliases();
        let mut spawn_day_number = self.day_number;
        let mut spawn_day_time = self.day_time_secs as f32;
        let mut restored_weapon_item_id: Option<u64> = None;
        let mut default_slot_classes: [Option<String>; 10] =
            [None, None, None, None, None, None, None, None, None, None];
        let mut default_slot_engrams = [0u8; 10];

        if let Some(ref r) = restored {
            status.extra_character_level = r.extra_level;
            status.experience_points = r.xp;
            // Stage 145: `CharacterStatus::rescale_max_stat` player branch (`status.rs:939`)
            // applies `wild_points` (matching `apply_level_up` for `!is_dino`). Putting
            // `.arkprofile` points in `tamed_points` left every restored survivor at Level-1 stats.
            status.wild_points = r.level_up_points;
            status.rescale_all_max_stats(&self.rules.stat_multipliers);
            status.set_all_stats_to_max();
            if let Some(saved_values) = &r.current_status_values {
                apply_survivor_values(&mut status, saved_values);
            }
            hypo_insulation_saved = r.hypo_insulation_saved;
            hyper_insulation_saved = r.hyper_insulation_saved;
            if !r.character_name.is_empty() {
                character_name = r.character_name.clone();
            }
            if !r.platform_profile_name.is_empty() {
                platform_profile_name = r.platform_profile_name.clone();
            }
            body_colors = r.body_colors;
            facial_hair_growth = r.facial_hair_growth;
            head_hair_growth = r.head_hair_growth;
            saved_engram_items = r.saved_engram_items.clone();
            hotbar_slots.extend(saved_engram_items.iter().filter_map(|e| Some((e.id, e.slot?))));
            total_engram_points = r.total_engram_points;
            purchased_engram_points = r.purchased_engram_points;
            if let Some(d) = r.spawn_day_number {
                spawn_day_number = d;
            }
            if let Some(t) = r.spawn_day_time {
                spawn_day_time = t;
            }
            restored_weapon_item_id = r.restored_weapon_item_id;
            default_slot_classes = r.default_slot_classes.clone();
            default_slot_engrams = r.default_slot_engrams;
            inventory.max_weight = status.max_values[ark_gameplay::status::Stat::Weight.index()].max(100.0);
            unlocked_engrams = r.unlocked_engrams.clone();
            engram_points_remaining = r.engram_points_remaining;
            let global_spoil = self.rules.global_spoiling_time_multiplier;
            let mut max_restored_item_id = 0u64;
            for (idx, (item, slot, saved_dur_frac)) in r.items.iter().enumerate() {
                if item.id >= self.next_live_item_id {
                    self.next_live_item_id = item.id.wrapping_add(1);
                }
                max_restored_item_id = max_restored_item_id.max(item.id);
                let mut item = item.clone();
                self.apply_item_cdo_facts(&mut item);
                self.reconcile_restored_item_durability(&mut item, *saved_dur_frac);
                // Preserve the EXACT restored item id: push directly instead of
                // `add_item` (which reassigns `1..` ids, merges stacks, and splits
                // quantities — all of which break stock `AssociatedWeapon`/hotbar refs).
                if item.can_spoil() {
                    let period = inventory.item_spoiling_time(&item, global_spoil);
                    item.remaining_spoil_time = r.item_world_ids.get(idx)
                        .filter(|(iid, _)| *iid == item.id)
                        .and_then(|(_, oid)| crate::live_world_sync::saved_spoil_remaining(world, *oid, period))
                        .unwrap_or(period);
                    if let Some(into) = &item.spoils_into {
                        item.spoils_into = Some(self.remap_item_class(into));
                    }
                }
                let live_id = item.id;
                inventory.items.push(item);
                if let Some(&(_, obj_id)) = r.item_world_ids.get(idx) {
                    item_world_ids.insert(live_id, obj_id);
                }
                if let Some(s) = *slot {
                    hotbar_slots.insert(live_id, s);
                }
            }
            for (item, obj_id, saved_dur_frac) in &r.equipped {
                if item.id >= self.next_live_item_id {
                    self.next_live_item_id = item.id.wrapping_add(1);
                }
                max_restored_item_id = max_restored_item_id.max(item.id);
                let mut item = item.clone();
                self.apply_item_cdo_facts(&mut item);
                self.reconcile_restored_item_durability(&mut item, *saved_dur_frac);
                item_world_ids.insert(item.id, *obj_id);
                inventory.equipped.push(item);
            }
            // Advance the inventory's private id counter past every restored id in O(1)
            // so future `add_item`/`alloc_id` calls can never collide with a saved item.
            if max_restored_item_id > 0 {
                inventory.set_next_id_min(max_restored_item_id.saturating_add(1));
            }
            // A spoil product can merge into a stack later in the save.
            // Resolve only after every item and its original id are present.
            let spoiled = inventory.settle_saved_spoilage(global_spoil);
            if spoiled != 0 {
                self.items_spoiled += u64::from(spoiled);
                hotbar_slots.retain(|id, _| !item_world_ids.contains_key(id)
                    || inventory.items.iter().chain(&inventory.equipped).any(|it| it.id == *id));
            }
        }

        // Total insulation = saved clothing insulation + Fortitude contribution
        // (stock: `Fortitude * 2.29` hypo / `* 2.30` hyper, on the max value).
        let fortitude_max = status.max_values[ark_gameplay::status::Stat::TemperatureFortitude.index()];
        let hypo_insulation = hypo_insulation_saved + fortitude_max * 2.29;
        let hyper_insulation = hyper_insulation_saved + fortitude_max * 2.30;

        let tribe_name = self
            .tribes
            .tribes
            .get(&targeting_team)
            .map(|t| t.name.clone())
            .unwrap_or_default();

        // Keep the saved status intact until the first status tick.
        movement.config.character_speed_multiplier = status.movement_speed_modifier(false);
        let player = LivePlayer {
            connection_id,
            steam_id,
            player_name,
            targeting_team,
            tribe_name,
            world_pawn_id: pawn_id,
            world_controller_id: controller_id,
            world_inventory_id: inv_id,
            net_pawn_guid,
            net_controller_guid,
            mounted_dino: None,
            mounted_dino_guid: None,
            mounted_state: None,
            arkmods_capable: false,
            movement,
            prediction: ServerPredictionData::default(),
            status,
            buffs: BuffContainer::new(),
            inventory,
            item_world_ids,
            hotbar_slots,
            equipped_item_id: restored_weapon_item_id,
            unlocked_engrams,
            engram_points_remaining,
            server_moves_processed: 0,
            last_position_check: None,
            server_moves_corrected: 0,
            is_running: false,
            move_diag_logged: 0,
            hypo_insulation,
            hyper_insulation,
            character_name,
            platform_profile_name,
            body_colors,
            facial_hair_growth,
            head_hair_growth,
            saved_engram_items,
            total_engram_points,
            purchased_engram_points,
            spawn_day_number,
            spawn_day_time,
            restored_weapon_item_id,
            default_slot_classes,
            default_slot_engrams,
        };
        self.players.insert(connection_id, player);
        self.friendly.add_controller(connection_id);
        // A returning survivor already has a possessed pawn. Materialize
        // nearby controllers before the first relevancy pass, without
        // advancing the clock or simulating any movement.
        if restored.is_some() {
            self.update_stasis_bubble(world, &self.build_unstasis_casters());
        }

        // Brand-new survivor (no restored pawn/profile): stock spawns them with ONLY the
        // Specimen Implant and bare fists — never the old hardcoded dev starter kit
        // (Stage 149-D, Stock C++ `wire-diff` minute-0 parity).
        if restored.is_none() && self.players[&connection_id].inventory.items.is_empty() {
            self.seed_fresh_survivor_inventory(connection_id);
        }
        pawn_id
    }

    /// Seeds the stock fresh-survivor inventory: one `PrimalItem_StartingNote_C`
    /// (Specimen Implant, weight `0.01`) and nothing else. Bare fists (`WeapFists_C`)
    /// are equipped on the wire by `net_bridge::equip_player_fists`, not carried as an item.
    pub fn seed_fresh_survivor_inventory(&mut self, connection_id: u32) {
        let global_spoil = self.rules.global_spoiling_time_multiplier;
        let id = self.alloc_item_id();
        let implant = self.make_item(id, FRESH_SURVIVOR_ITEM_CLASS, 1);
        if let Some(p) = self.players.get_mut(&connection_id) {
            let _ = p.inventory.add_item(implant, global_spoil);
        }
    }

    /// Explicitly seeds the old dev starter kit (tools + resources + structures).
    /// NOT called on fresh spawn anymore (stock fresh survivors get only the Specimen
    /// Implant — see `seed_fresh_survivor_inventory`); retained as an explicit helper
    /// for dev/test fixtures that need a stocked survivor.
    pub fn seed_starter_inventory(&mut self, connection_id: u32) {
        let global_spoil = self.rules.global_spoiling_time_multiplier;
        let starter_specs: &[(&str, u32, Option<u8>)] = &[
            ("PrimalItem_WeaponStonePick_C", 1, Some(0)),
            ("PrimalItem_WeaponTorch_C", 1, Some(1)),
            ("PrimalItemStructure_Campfire_C", 1, Some(2)),
            ("PrimalItemStructure_ThatchFloor_C", 2, Some(3)),
            ("PrimalItemResource_Thatch_C", 20, None),
            ("PrimalItemResource_Wood_C", 15, None),
            ("PrimalItemResource_Stone_C", 12, None),
            ("PrimalItemResource_Fibers_C", 20, None),
            ("PrimalItemResource_Flint_C", 8, None),
        ];
        let mut items = Vec::with_capacity(starter_specs.len());
        for &(cls, qty, slot) in starter_specs {
            let id = self.alloc_item_id();
            let item = self.make_item(id, cls, qty);
            items.push((item, slot));
        }
        if let Some(p) = self.players.get_mut(&connection_id) {
            for (item, slot) in items {
                if let Some(s) = slot {
                    p.hotbar_slots.insert(item.id, s);
                }
                let _ = p.inventory.add_item(item, global_spoil);
            }
        }
    }

    /// Persists a connected player's exact transform, stats, engrams, and inventory items into
    /// `World` (for `.ark` v9 export) and `self.profiles` (for `.arkprofile` export).
    pub fn persist_player_to_world_and_profile(
        &mut self,
        world: &mut World,
        connection_id: u32,
        map_name: &str,
    ) {
        let Some(p) = self.players.get(&connection_id) else {
            return;
        };
        let loc = [
            p.movement.location.x,
            p.movement.location.y,
            p.movement.location.z,
            p.movement.rotation.pitch,
            p.movement.rotation.yaw,
            p.movement.rotation.roll,
        ];
        let _ = world.objects_mut().set_location(p.world_pawn_id, loc);
        let _ = world.set_prop_str(p.world_pawn_id, "PlayerName", &p.player_name);
        // Keep the exact stock `PlayerDataID` (recorded in the `.arkprofile`) so a following
        // `Rust -> C++` handover re-matches this pawn; fall back to the SteamID for Rust-native
        // survivors whose profile `PlayerDataID` is the SteamID itself.
        let linked_player_data_id = self
            .profiles
            .get(&p.steam_id.to_string())
            .and_then(ArkProfile::player_data_id)
            .filter(|&id| id != 0)
            .unwrap_or(p.steam_id);
        let is_stock_pawn = linked_player_data_id != p.steam_id;
        if !is_stock_pawn {
            let _ = world.set_prop_str(p.world_pawn_id, "OpenArkSteamId", &p.steam_id.to_string());
            set_world_f32_prop(world, p.world_pawn_id, "Health", p.status.current_values[0]);
        }
        set_world_u64_prop(world, p.world_pawn_id, "LinkedPlayerDataID", linked_player_data_id);
        // Stock C++ `AShooterGameMode::HandleNewPlayer` only re-possesses a saved offline pawn
        // when `bIsSleeping == true` (matching every stock `SaveWorld` pawn).
        set_world_bool_prop(world, p.world_pawn_id, "bIsSleeping", true);
        set_world_i32_prop(world, p.world_pawn_id, "TargetingTeam", p.targeting_team);

        // Reconcile saved item actors for this player in `World` with the live inventory snapshot.
        // Existing stock `PrimalItem` objects still present in `p.inventory.items` are kept in
        // place so `PrimalInventoryBP_Player_C::InventoryItems` indices remain valid on `Rust -> C++`,
        // and engrams (`bIsEngram == true`) are never destroyed.
        let sid_str = p.steam_id.to_string();
        let inv_id = p.world_inventory_id;
        let mut held = None;
        let mut new_item_ids = Vec::new();
        let mut kept_world_ids = std::collections::HashSet::new();
        for item in p.inventory.items.iter().chain(p.inventory.equipped.iter()) {
            if let Some(&existing_id) = p.item_world_ids.get(&item.id)
                && world.objects().is_active(existing_id)
            {
                kept_world_ids.insert(existing_id);
                if p.equipped_item_id == Some(item.id) {
                    held = Some((existing_id, item));
                }
                crate::live_world_sync::write_weapon_clip(world, existing_id, item);
                crate::live_world_sync::write_spoil_deadline(
                    world, existing_id, p.inventory.item_spoiling_time(item, self.rules.global_spoiling_time_multiplier),
                    item.remaining_spoil_time,
                );
                if world.objects().get_u32(existing_id, world.names(), "ItemQuantity").unwrap_or(1) != item.quantity {
                    set_world_u32_prop(world, existing_id, "ItemQuantity", item.quantity);
                }
                if world.objects().get_i32(existing_id, world.names(), "CustomItemID").unwrap_or(0) != item.custom_item_id {
                    set_world_i32_prop(world, existing_id, "CustomItemID", item.custom_item_id);
                }
                if item.uses_durability {
                    set_world_f32_prop(world, existing_id, "ItemDurability", item.durability);
                }
            }
        }
        let restored_ids: std::collections::HashSet<_> = p.item_world_ids.values().copied().collect();
        let old_items: Vec<ObjectId> = world
            .objects()
            .iter_ids()
            .filter(|&id| {
                if !world.objects().is_active(id)
                    || kept_world_ids.contains(&id)
                    || (!restored_ids.contains(&id) && !world
                        .objects()
                        .class_of(id)
                        .is_some_and(|c| crate::cdo_compiler::is_item_like_class_name(&world.names().resolve(c))))
                {
                    return false;
                }
                if world.objects().get_bool(id, world.names(), "bIsEngram") == Some(true) {
                    return false;
                }
                world
                    .objects()
                    .get_str(id, world.names(), "OpenArkOwnerSteamId")
                    .as_deref()
                    == Some(sid_str.as_str())
                    || world.objects().outer_of(id) == Some(inv_id)
                    || (restored_ids.contains(&id)
                        && world.objects().get_obj_ref(id, world.names(), "OwnerInventory")
                            .is_some_and(|owner| obj_ref_matches(world, &owner, inv_id)))
            })
            .collect();
        for old_id in old_items {
            world.destroy(old_id);
        }
        world.flush_pending_kill();

        for item in &p.inventory.items {
            if let Some(&existing_id) = p.item_world_ids.get(&item.id)
                && kept_world_ids.contains(&existing_id)
            {
                continue;
            }
            let item_obj = world.spawn_actor(&item.class_name, loc);
            new_item_ids.push((item.id, item_obj));
            if p.equipped_item_id == Some(item.id) {
                held = Some((item_obj, item));
            }
            let _ = world.objects_mut().set_outer(item_obj, inv_id);
            let _ = world.set_prop_str(item_obj, "OpenArkOwnerSteamId", &sid_str);
            let _ = world.set_prop_str(item_obj, "OpenArkItemId", &item.id.to_string());
            set_world_u32_prop(world, item_obj, "ItemQuantity", item.quantity.max(1));
            crate::live_world_sync::write_weapon_clip(world, item_obj, item);
            crate::live_world_sync::write_spoil_deadline(
                world, item_obj, p.inventory.item_spoiling_time(item, self.rules.global_spoiling_time_multiplier),
                item.remaining_spoil_time,
            );
            if item.custom_item_id != 0 {
                set_world_i32_prop(world, item_obj, "CustomItemID", item.custom_item_id);
            }
            if let Some(&slot) = p.hotbar_slots.get(&item.id) {
                set_world_i32_prop(world, item_obj, "SlotIndex", i32::from(slot));
            }
            if item.uses_durability {
                set_world_f32_prop(world, item_obj, "ItemDurability", item.durability);
            }
        }

        saved_weapon::persist(self, world, connection_id, p.world_pawn_id, loc, held);
        // Update `.arkprofile` in memory with live level, XP, stat points, and learned engrams.
        let extra_level = p.status.extra_character_level;
        let xp = p.status.experience_points;
        let level_pts = p.status.wild_points;
        let engrams = p.unlocked_engrams.clone();
        let remaining_ep = p.engram_points_remaining;
        let player_name = p.player_name.clone();
        let steam_id = p.steam_id;
        let team = p.targeting_team;
        let in_real_tribe = self.tribes.tribes.contains_key(&team);

        // A later save must retain these objects and their weapon links
        // even if the item was created outside the inventory dispatcher.
        if !new_item_ids.is_empty() {
            self.players.get_mut(&connection_id).unwrap().item_world_ids.extend(new_item_ids);
        }

        let profile = self.profiles.entry(sid_str.clone()).or_insert_with(|| {
            ArkProfile::new_minimal(&sid_str, steam_id, &player_name, &player_name, in_real_tribe.then_some(team), map_name)
        });
        if let Some(root) = profile.container.root_mut() {
            let _ = root.properties.mutate_struct("MyData", |md| {
                md.upsert(StrProperty::new_str("PlayerName", &player_name));
                if in_real_tribe {
                    md.upsert(StrProperty::new_i32("TribeID", team));
                }
                let _ = md.mutate_struct("MyPersistentCharacterStats", |st| {
                    st.upsert(StrProperty::new_u16(
                        "CharacterStatusComponent_ExtraCharacterLevel",
                        extra_level,
                    ));
                    st.upsert(StrProperty::new_f32(
                        "CharacterStatusComponent_ExperiencePoints",
                        xp,
                    ));
                    st.upsert(StrProperty::new_i32(
                        "PlayerState_TotalEngramPoints",
                        remaining_ep.max(0) + (engrams.len() as i32 * 3),
                    ));
                    st.upsert(StrProperty::new_i32(
                        "PlayerState_PurchasedEngramPoints",
                        engrams.len() as i32 * 3,
                    ));
                    for (idx, &pts) in level_pts.iter().enumerate() {
                        if pts > 0 {
                            st.upsert(StrProperty::new_byte(
                                "CharacterStatusComponent_NumberOfLevelUpPointsApplied",
                                idx as i32,
                                pts,
                            ));
                        }
                    }
                    if !engrams.is_empty() {
                        st.upsert(StrProperty::new_object_path_array(
                            "PlayerState_EngramBlueprints",
                            &engrams,
                        ));
                    }
                    Ok(())
                });
                Ok(())
            });
        }
    }

    /// Persists all currently connected players into `World` + `self.profiles`.
    pub fn persist_all_players(&mut self, world: &mut World, map_name: &str) {
        self.persist_ally_range_times(world);
        let cids: Vec<u32> = self.players.keys().copied().collect();
        for cid in cids {
            self.persist_player_to_world_and_profile(world, cid, map_name);
        }
    }

    /// Publishes profiles and tribes as one rollback-capable batch.
    pub fn write_profiles_to_dir(&self, save_dir: &std::path::Path) -> Result<usize, String> {
        crate::runtime::persistence::write_siblings(save_dir, self, true)
    }

    /// Publishes only the tribe files.
    pub fn write_tribes_to_dir(&self, save_dir: &std::path::Path) -> Result<usize, String> {
        crate::runtime::persistence::write_siblings(save_dir, self, false)
    }

    /// Creates a new tribe owned by `connection_id`, persists it into `self.tribe_files`
    /// (`.arktribe`), updates the player's profile, pawn, tamed dinos & structures, and returns
    /// `(tribe_id, tribe_name)`.
    pub fn create_tribe(
        &mut self,
        world: &mut World,
        connection_id: u32,
        tribe_name: &str,
        map_name: &str,
    ) -> Option<(i32, String)> {
        let clean_name = tribe_name.trim();
        let final_name = if clean_name.is_empty() {
            "OpenARK Tribe".to_string()
        } else {
            clean_name.to_string()
        };
        let (steam_id, player_name, old_team, pawn_id) = {
            let p = self.players.get(&connection_id)?;
            (p.steam_id, p.player_name.clone(), p.targeting_team, p.world_pawn_id)
        };
        let player_data_id = self
            .profiles
            .get(&steam_id.to_string())
            .and_then(|pr| pr.player_data_id())
            .filter(|&id| id != 0)
            .unwrap_or(u64::from(connection_id.max(1))) as u32;

        while self.tribes.tribes.contains_key(&self.next_tribe_id)
            || self.tribe_files.contains_key(&self.next_tribe_id)
        {
            self.next_tribe_id = self.next_tribe_id.saturating_add(1);
        }
        let tid = self.next_tribe_id;
        self.next_tribe_id = self.next_tribe_id.saturating_add(1);

        self.tribes.create_tribe(
            tid,
            final_name.clone(),
            u64::from(player_data_id),
            TribeGovernance::default(),
        );
        let tribe_file = ArkTribe::new_minimal(tid, &final_name, player_data_id, &player_name, map_name);
        self.tribe_files.insert(tid, tribe_file);

        if let Some(p) = self.players.get_mut(&connection_id) {
            p.targeting_team = tid;
            p.tribe_name = final_name.clone();
        }
        set_world_i32_prop(world, pawn_id, "TargetingTeam", tid);
        let _ = world.set_prop_str(pawn_id, "TribeName", &final_name);

        if let Some(profile) = self.profiles.get_mut(&steam_id.to_string()) {
            let _ = profile.set_tribe_id(tid);
        }

        // Transfer player's existing personal structures & tamed dinos into the new tribe.
        for (&sid, st) in &mut self.structures {
            if st.targeting_team == old_team {
                st.targeting_team = tid;
                set_world_i32_prop(world, sid, "TargetingTeam", tid);
            }
        }
        for (&did, stub) in &mut self.dino_stubs {
            if stub.is_tamed && stub.team == TargetingTeam::Tribe(old_team as u32) {
                stub.team = TargetingTeam::Tribe(tid as u32);
                stub.owner_tribe = Some(tid as u32);
                set_world_i32_prop(world, did, "TargetingTeam", tid);
                let _ = world.set_prop_str(did, "TribeName", &final_name);
                let _ = world.set_prop_str(did, "TamerString", &final_name);
            }
        }

        Some((tid, final_name))
    }

    /// Adds `connection_id` to an existing tribe `tribe_id`, updating `.arktribe` membership &
    /// tribe log, `.arkprofile`, and pawn `TargetingTeam`/`TribeName`.
    pub fn join_tribe(
        &mut self,
        world: &mut World,
        connection_id: u32,
        tribe_id: i32,
    ) -> Option<(i32, String)> {
        let tribe_name = self.tribes.tribes.get(&tribe_id)?.name.clone();
        let (steam_id, player_name, pawn_id) = {
            let p = self.players.get(&connection_id)?;
            (p.steam_id, p.player_name.clone(), p.world_pawn_id)
        };
        let player_data_id = self
            .profiles
            .get(&steam_id.to_string())
            .and_then(|pr| pr.player_data_id())
            .filter(|&id| id != 0)
            .unwrap_or(u64::from(connection_id.max(1))) as u32;

        self.tribes.add_member(tribe_id, u64::from(player_data_id), false, 0);
        if let Some(tf) = self.tribe_files.get_mut(&tribe_id) {
            if let Some(root) = tf.container.root_mut() {
                let _ = root.properties.mutate_struct("TribeData", |td| {
                    let mut names = td
                        .find("MembersPlayerName")
                        .and_then(|p| p.as_string_array().ok())
                        .unwrap_or_default();
                    let mut ids = td
                        .find("MembersPlayerDataID")
                        .and_then(|p| p.as_u32_array().ok())
                        .unwrap_or_default();
                    if !ids.contains(&player_data_id) {
                        names.push(player_name.clone());
                        ids.push(player_data_id);
                        td.upsert(StrProperty::new_string_array("MembersPlayerName", &names));
                        td.upsert(StrProperty::new_u32_array("MembersPlayerDataID", &ids));
                    }
                    Ok(())
                });
            }
            let _ = tf.append_tribe_log(&format!("Day 1, 00:00:00: {player_name} joined the Tribe!"));
        }

        if let Some(p) = self.players.get_mut(&connection_id) {
            p.targeting_team = tribe_id;
            p.tribe_name = tribe_name.clone();
        }
        set_world_i32_prop(world, pawn_id, "TargetingTeam", tribe_id);
        let _ = world.set_prop_str(pawn_id, "TribeName", &tribe_name);
        if let Some(profile) = self.profiles.get_mut(&steam_id.to_string()) {
            let _ = profile.set_tribe_id(tribe_id);
        }
        Some((tribe_id, tribe_name))
    }

    /// Finds an existing tribe ID by case-insensitive tribe name or numeric ID string.
    pub fn find_tribe_by_name(&self, query: &str) -> Option<i32> {
        let q = query.trim();
        if let Ok(tid) = q.parse::<i32>()
            && self.tribes.tribes.contains_key(&tid)
        {
            return Some(tid);
        }
        self.tribes
            .tribes
            .iter()
            .find(|(_, t)| t.name.eq_ignore_ascii_case(q))
            .map(|(&tid, _)| tid)
    }

    /// Removes `connection_id` from their current tribe back to a personal targeting team.
    pub fn leave_tribe(&mut self, world: &mut World, connection_id: u32) -> Option<i32> {
        let (steam_id, pawn_id) = {
            let p = self.players.get(&connection_id)?;
            (p.steam_id, p.world_pawn_id)
        };
        // Stock solo team after leaving a tribe: back to `LinkedPlayerDataID`.
        let player_data_id = self
            .profiles
            .get(&steam_id.to_string())
            .and_then(ArkProfile::player_data_id)
            .filter(|&id| id != 0)
            .unwrap_or(steam_id);
        let personal_team = solo_targeting_team(player_data_id);
        if let Some(p) = self.players.get_mut(&connection_id) {
            p.targeting_team = personal_team;
            p.tribe_name.clear();
        }
        set_world_i32_prop(world, pawn_id, "TargetingTeam", personal_team);
        let _ = world.set_prop_str(pawn_id, "TribeName", "");
        if let Some(profile) = self.profiles.get_mut(&steam_id.to_string()) {
            let _ = profile.set_tribe_id(0);
        }
        Some(personal_team)
    }

    /// Authoritatively tames a wild dino for `connection_id` (or spawns a grounded rideable
    /// `Para_Character_BP_C` 420 cm in front of the player when `target_id` is `None` and no
    /// rideable wild dino is within 3,500 cm). Updates `TargetingTeam`, `TamerString`,
    /// `TamedName`, `OwningPlayerName`, `OwningPlayerID`, `bCheatForceTameRide`, and ensures
    /// the dino has a live `Inventory`.
    /// `cheat SpawnDino`/`Summon`: normalizes a Blueprint path or bare class
    /// name to a `*_C` class, spawns a wild dino 420 cm in front of the
    /// player (ground-snapped via physics trace, like the tame fallback),
    /// and registers its status/stub so AI, combat, and sync treat it as a
    /// normal wild spawn. `level` distributes wild level points round-robin.
    pub fn cheat_spawn_dino(
        &mut self,
        world: &mut World,
        physics: &PhysicsWorld,
        connection_id: u32,
        blueprint: &str,
        level: i32,
    ) -> Option<ObjectId> {
        let cls = cheat_normalize_class_name(blueprint);
        if cls.is_empty() {
            return None;
        }
        let p = self.players.get(&connection_id)?;
        let player_loc = [
            p.movement.location.x,
            p.movement.location.y,
            p.movement.location.z,
        ];
        let player_yaw = p.movement.rotation.yaw;
        let rad = player_yaw.to_radians();
        let sx = player_loc[0] + rad.cos() * 420.0;
        let sy = player_loc[1] + rad.sin() * 420.0;
        let mut sz = player_loc[2];
        if physics.scene.body_count() > 0
            && let Some(hit) = physics.line_trace(
                MoveVec3::new(sx, sy, sz + 1_000.0),
                MoveVec3::new(sx, sy, sz - 2_000.0),
            )
            && !hit.start_penetrating
        {
            sz = hit.impact_point.z + 110.0;
        }
        let dino_id = world.spawn_actor(&cls, [sx, sy, sz, 0.0, player_yaw, 0.0]);
        let dino_id1 = self.next_spawned_dino_id;
        self.next_spawned_dino_id = self.next_spawned_dino_id.wrapping_add(1);
        set_world_u32_prop(world, dino_id, "DinoID1", dino_id1);
        set_world_u32_prop(world, dino_id, "DinoID2", 1);
        set_world_f32_prop(world, dino_id, "WildRandomScale", 1.0);
        let defaults = self.world_cdos.species_status_defaults(&cls);
        let mut wild_points = [0u8; STAT_COUNT];
        for i in 0..(level - 1).max(0) {
            let slot = (i as usize) % STAT_COUNT;
            wild_points[slot] = wild_points[slot].saturating_add(1);
        }
        let st = CharacterStatus::new(
            defaults,
            wild_points,
            false,
            &self.rules.stat_multipliers,
        );
        self.statuses.insert(dino_id, st);
        let classification = classify_wild_dino(&cls);
        let cooked_flags = self
            .stasis_range_multipliers
            .get(&format!(
                "{META_FLAGS_PREFIX}{}",
                cls.to_ascii_lowercase()
            ))
            .copied()
            .unwrap_or(0.0) as u32;
        let is_land_walker = classification.habitat == DinoHabitat::Land
            && (cooked_flags & (DINO_FLAG_FLYER | DINO_FLAG_WATER)) == 0
            && !crate::cdo_compiler::stem_has_token(&cls, "bee_queen");
        let stasis_mult = self.stasis_range_multipliers.get(&cls.to_ascii_lowercase()).copied()
            .filter(|m| m.is_finite() && *m > 0.0).unwrap_or(1.0);
        self.max_dino_stasis_mult = self.max_dino_stasis_mult.max(stasis_mult);
        self.dino_stubs.insert(
            dino_id,
            StasisedDino {
                pos: [sx, sy, sz],
                team: TargetingTeam::Wild(1),
                is_tamed: false,
                owner_tribe: None,
                is_herbivore_flee: classification.temperament == DinoTemperament::HerbivoreFlee,
                habitat: classification.habitat,
                is_land_walker,
                bad_floor_penetrations: 0,
                ground_clearance_z: Some(110.0),
                stasis_mult,
                tick_id: None,
            },
        );
        Some(dino_id)
    }

    /// `cheat GiveItem`: creates a fresh item of the named class and adds it
    /// to the player's inventory. Returns the created item for replication.
    pub fn cheat_give_item(
        &mut self,
        connection_id: u32,
        class_name: &str,
        quantity: u32,
    ) -> Option<PrimalItem> {
        let cls = cheat_normalize_class_name(class_name);
        if cls.is_empty() {
            return None;
        }
        let new_id = self.alloc_item_id();
        let item = self.make_item(new_id, &cls, quantity.max(1));
        let global_spoil = self.rules.global_spoiling_time_multiplier;
        let p = self.players.get_mut(&connection_id)?;
        p.inventory.add_item(item.clone(), global_spoil);
        Some(item)
    }

    pub fn tame_dino(
        &mut self,
        world: &mut World,
        physics: &PhysicsWorld,
        connection_id: u32,
        target_id: Option<ObjectId>,
        custom_name: Option<&str>,
    ) -> Option<TamedDinoOutcome> {
        let (player_loc, player_yaw, player_name, tribe_name, team, steam_id) = {
            let p = self.players.get(&connection_id)?;
            (
                [p.movement.location.x, p.movement.location.y, p.movement.location.z],
                p.movement.rotation.yaw,
                p.player_name.clone(),
                p.tribe_name.clone(),
                p.targeting_team,
                p.steam_id,
            )
        };
        let owner_id = self
            .profiles
            .get(&steam_id.to_string())
            .and_then(|pr| pr.player_data_id())
            .filter(|&id| id != 0)
            .unwrap_or(u64::from(connection_id.max(1))) as i32;

        let is_rideable_class = |cls: &str| -> bool {
            crate::cdo_compiler::is_rideable_species_class_name(cls)
        };

        let chosen_id = if let Some(tid) = target_id
            && world.objects().is_active(tid)
            && self.dino_stubs.contains_key(&tid)
        {
            tid
        } else {
            let mut best: Option<(bool, f32, ObjectId)> = None;
            for (&did, stub) in &self.dino_stubs {
                if stub.is_tamed || !stub.is_land_walker || !world.objects().is_active(did) {
                    continue;
                }
                let Some(dloc) = world.objects().location_of(did) else {
                    continue;
                };
                let dx = dloc[0] - player_loc[0];
                let dy = dloc[1] - player_loc[1];
                let dz = dloc[2] - player_loc[2];
                let d2 = dx * dx + dy * dy + dz * dz;
                if d2 > 3_500.0 * 3_500.0 {
                    continue;
                }
                let cls = world
                    .objects()
                    .class_of(did)
                    .map(|r| world.names().resolve(r))
                    .unwrap_or_default();
                let rideable = is_rideable_class(&cls);
                let better = match best {
                    None => true,
                    Some((b_ride, b_d2, _)) => (rideable && !b_ride) || (rideable == b_ride && d2 < b_d2),
                };
                if better {
                    best = Some((rideable, d2, did));
                }
            }
            if let Some((true, _, did)) = best {
                did
            } else {
                let rad = player_yaw.to_radians();
                let sx = player_loc[0] + rad.cos() * 420.0;
                let sy = player_loc[1] + rad.sin() * 420.0;
                let mut sz = player_loc[2];
                if physics.scene.body_count() > 0
                    && let Some(hit) = physics.line_trace(
                        MoveVec3::new(sx, sy, sz + 1_000.0),
                        MoveVec3::new(sx, sy, sz - 2_000.0),
                    )
                    && !hit.start_penetrating
                {
                    sz = hit.impact_point.z + 110.0;
                }
                let dino_yaw = (player_yaw + 180.0) % 360.0;
                let did = world.spawn_actor(
                    "Para_Character_BP_C",
                    [sx, sy, sz, 0.0, dino_yaw, 0.0],
                );
                let dino_id1 = self.next_spawned_dino_id;
                self.next_spawned_dino_id = self.next_spawned_dino_id.wrapping_add(1);
                set_world_u32_prop(world, did, "DinoID1", dino_id1);
                set_world_u32_prop(world, did, "DinoID2", 1);
                set_world_f32_prop(world, did, "WildRandomScale", 1.0);
                let para_defaults = self.world_cdos.species_status_defaults("Para_Character_BP_C");
                let st = CharacterStatus::new(
                    para_defaults,
                    [0u8; STAT_COUNT],
                    false,
                    &self.rules.stat_multipliers,
                );
                self.statuses.insert(did, st);
                let stasis_mult = self.stasis_range_multipliers.get("para_character_bp_c").copied()
                    .filter(|m| m.is_finite() && *m > 0.0).unwrap_or(1.0);
                self.max_dino_stasis_mult = self.max_dino_stasis_mult.max(stasis_mult);
                self.dino_stubs.insert(
                    did,
                    StasisedDino {
                        pos: [sx, sy, sz],
                        team: TargetingTeam::Wild(1),
                        is_tamed: false,
                        owner_tribe: None,
                        is_herbivore_flee: true,
                        habitat: DinoHabitat::Land,
                        is_land_walker: true,
                        bad_floor_penetrations: 0,
                        ground_clearance_z: Some(110.0),
                        stasis_mult,
                        tick_id: None,
                    },
                );
                did
            }
        };

        let cls_name = world
            .objects()
            .class_of(chosen_id)
            .map(|r| world.names().resolve(r))
            .unwrap_or_else(|| "Para_Character_BP_C".into());
        let loc = world
            .objects()
            .location_of(chosen_id)
            .map(|l| [l[0], l[1], l[2]])
            .unwrap_or(player_loc);

        let tamer_string = if tribe_name.is_empty() {
            player_name.clone()
        } else {
            tribe_name.clone()
        };
        let tamed_name = custom_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| "OpenARK Steed".to_string());

        set_world_i32_prop(world, chosen_id, "TargetingTeam", team);
        set_world_i32_prop(world, chosen_id, "OwningPlayerID", owner_id);
        set_world_bool_prop(world, chosen_id, "bCheatForceTameRide", true);
        set_world_bool_prop(world, chosen_id, "bIsSleeping", false);
        let _ = world.set_prop_str(chosen_id, "TamerString", &tamer_string);
        let _ = world.set_prop_str(chosen_id, "TamedName", &tamed_name);
        let _ = world.set_prop_str(chosen_id, "OwningPlayerName", &player_name);
        if !tribe_name.is_empty() {
            let _ = world.set_prop_str(chosen_id, "TribeName", &tribe_name);
        }

        if let Some(stub) = self.dino_stubs.get_mut(&chosen_id) {
            self.friendly.restore_tame(world, chosen_id);
            stub.is_tamed = true;
            stub.team = TargetingTeam::Tribe(team as u32);
            stub.owner_tribe = Some(team as u32);
        }
        if let Some(ai) = self.active_dinos.get_mut(&chosen_id) {
            ai.is_tamed = true;
            ai.team = TargetingTeam::Tribe(team as u32);
        }
        self.inventories
            .entry(chosen_id)
            .or_insert_with(|| Inventory::new(300, 400.0, ContainerSpoilPreset::TamedDino));

        Some(TamedDinoOutcome {
            world_id: chosen_id,
            class_name: cls_name,
            targeting_team: team,
            tamer_string,
            tamed_name,
            owner_name: player_name,
            owner_id,
            location: loc,
        })
    }

    /// Ensures a remote container or dino `world_id` has a live `Inventory` entry.
    pub fn ensure_remote_inventory(&mut self, world_id: ObjectId, is_dino: bool) -> &mut Inventory {
        let preset = if is_dino {
            ContainerSpoilPreset::TamedDino
        } else {
            ContainerSpoilPreset::PlayerOrGround
        };
        self.inventories
            .entry(world_id)
            .or_insert_with(|| Inventory::new(60, 400.0, preset))
    }

    /// Transfers `requested_qty` (or full stack when `<= 0`) of `item_id` from `connection_id`'s
    /// player inventory into `remote_world_id`'s inventory (campfire/container/tamed dino).
    pub fn transfer_to_remote_inventory(
        &mut self,
        connection_id: u32,
        remote_world_id: ObjectId,
        item_id: u64,
        requested_qty: i32,
    ) -> Option<InventoryTransferOutcome> {
        self.players.get(&connection_id)?.inventory.items.iter().find(|it| it.id == item_id)?;
        self.ensure_remote_inventory(remote_world_id, self.dino_stubs.contains_key(&remote_world_id));
        self.players.get_mut(&connection_id)?.transfer_stack(
            self.inventories.get_mut(&remote_world_id)?,
            TransferDirection::Deposit,
            item_id,
            requested_qty,
            self.rules.global_spoiling_time_multiplier,
            &mut self.next_live_item_id,
        )
    }

    /// Transfers `requested_qty` (or full stack when `<= 0`) of `item_id` from `remote_world_id`'s
    /// inventory into `connection_id`'s player inventory.
    pub fn transfer_from_remote_inventory(
        &mut self,
        connection_id: u32,
        remote_world_id: ObjectId,
        item_id: u64,
        requested_qty: i32,
    ) -> Option<InventoryTransferOutcome> {
        self.players.get_mut(&connection_id)?.transfer_stack(
            self.inventories.get_mut(&remote_world_id)?,
            TransferDirection::Withdraw,
            item_id,
            requested_qty,
            self.rules.global_spoiling_time_multiplier,
            &mut self.next_live_item_id,
        )
    }

    /// Builds the stock `APrimalDinoCharacter::CanRide` fact sheet for
    /// (`connection_id` -> `dino_id`) from stubs, world props, statuses, buffs and
    /// cooked species/item CDOs. Unmodeled stock state defaults to its inert value
    /// (see `mount_rules::DinoMountFacts`).
    pub fn mount_facts(
        &mut self,
        world: &World,
        connection_id: u32,
        dino_id: ObjectId,
    ) -> Option<crate::mount_rules::DinoMountFacts> {
        let stub = *self.dino_stubs.get(&dino_id)?;
        // Snapshot the player scalars the fact sheet needs (later steps borrow `self`
        // mutably for the lazily-resolved CDO caches).
        let (p_targeting_team, p_tribe_name, p_player_name, p_world_pawn_id, p_loc,
            p_equipped_item_class) = {
            let player = self.players.get(&connection_id)?;
            let equipped_class = player
                .equipped_item_id
                .and_then(|id| player.inventory.items.iter().find(|it| it.id == id))
                .map(|it| it.class_name.clone());
            (
                player.targeting_team,
                player.tribe_name.clone(),
                player.player_name.clone(),
                player.world_pawn_id,
                [player.movement.location.x, player.movement.location.y, player.movement.location.z],
                equipped_class,
            )
        };
        let species_class = world
            .objects()
            .class_of(dino_id)
            .map(|c| world.names().resolve(c))
            .unwrap_or_default();
        let species = self.world_cdos.species(&species_class);
        let (b_allow_riding, b_rider_dont_require_saddle, b_riding_requires_tamed, b_cheat_force_tame_ride,
            b_can_ride_latched, b_target_everything, _b_allow_wild_equipment, b_supports_saddle_structures,
            b_allow_riding_in_water, b_ignore_flier_restrictions, _b_flyer_caves, custom_tag,
            allow_riding_max_distance, min_stamina_for_rider, is_flyer, _is_water) = match &species {
            Some(s) => (
                s.b_allow_riding,
                s.b_rider_dont_require_saddle,
                s.b_riding_requires_tamed,
                s.b_cheat_force_tame_ride,
                s.b_can_ride_latched,
                s.b_target_everything,
                s.b_allow_wild_dino_equipment,
                s.b_supports_saddle_structures,
                s.b_allow_riding_in_water,
                s.b_ignore_flier_riding_restrictions,
                s.b_flyer_allow_riding_in_caves,
                if s.custom_tag.is_empty()
                    && crate::cdo_compiler::name_has_token(&species_class, "managarmr")
                {
                    "Managarmr".to_string()
                } else {
                    s.custom_tag.clone()
                },
                s.allow_riding_max_distance,
                s.min_stamina_for_rider,
                s.is_flyer_dino,
                s.is_water_dino,
            ),
            None => {
                let classification = self.classify_wild_dino_class(&species_class);
                (
                    crate::cdo_compiler::is_rideable_species_class_name(&species_class),
                    false,
                    true,
                    false,
                    false,
                    false,
                    false,
                    crate::world_cdo::is_platform_base_class(&species_class),
                    true,
                    false,
                    false,
                    if crate::cdo_compiler::name_has_token(&species_class, "managarmr") {
                        "Managarmr".to_string()
                    } else {
                        String::new()
                    },
                    100.0,
                    0.0,
                    matches!(classification.habitat, DinoHabitat::Flyer { .. }),
                    classification.habitat.is_water(),
                )
            }
        };
        let _ = b_supports_saddle_structures;
        let targeting_team = world
            .objects()
            .get_i32(dino_id, world.names(), "TargetingTeam")
            .unwrap_or(match stub.team {
                TargetingTeam::Tribe(n) => n as i32,
                TargetingTeam::Wild(n) => n as i32,
            });
        let is_baby = world
            .objects()
            .get_f32(dino_id, world.names(), "BabyAge")
            .is_some_and(|age| age < 1.0);
        let status = self.statuses.get(&dino_id);
        let torpor_idx = Stat::Torpidity.index();
        let stamina_idx = Stat::Stamina.index();
        let unconscious = status.is_some_and(|s| {
            s.flags.unconscious
                || (s.max_values[torpor_idx] > 0.0
                    && s.current_values[torpor_idx] >= s.max_values[torpor_idx])
        }) || world
            .objects()
            .get_bool(dino_id, world.names(), "bIsSleeping")
            .unwrap_or(false);
        let stamina_current_plus_max = match status {
            Some(s) => s.current_values[stamina_idx] + s.max_values[stamina_idx],
            None => 0.0,
        };
        let saddle_equipped = self.dino_saddles.contains_key(&dino_id)
            || self
                .inventories
                .get(&dino_id)
                .is_some_and(|inv| {
                    inv.equipped
                        .iter()
                        .any(|it| crate::cdo_compiler::name_has_token(&it.class_name, "saddle"))
                })
            || world
                .objects()
                .get_f32(dino_id, world.names(), "SaddleArmor")
                .is_some_and(|a| a > 0.0);
        let current_rider = self
            .players
            .iter()
            .find(|(_, p)| p.mounted_dino == Some(dino_id))
            .map(|(cid, _)| *cid);
        let rider_is_of_tribe = stub.team == TargetingTeam::Tribe(p_targeting_team as u32);
        // RemoteInventoryAllowViewing, whole-function port inputs.
        let owning_player_id = world
            .objects()
            .get_i32(dino_id, world.names(), "OwningPlayerID")
            .unwrap_or(0);
        let controller_data_id = if rider_is_of_tribe && owning_player_id != 0 {
            owning_player_id as i64
        } else {
            -1
        };
        let in_tribe = !p_tribe_name.is_empty()
            || self.tribe_files.values().any(|tf| {
                tf.members_player_names().iter().any(|n| n == &p_player_name)
            });
        let remote_viewing = crate::mount_rules::remote_inventory_allow_viewing(
            &crate::mount_rules::RemoteViewFacts {
                has_controller: true,
                targeting_team,
                is_wild_owned: false,
                owning_player_id,
                controller_player_data_id: controller_data_id,
                controller_in_tribe: in_tribe,
                // TribeGovern_DinoOwnership read not yet wired from .arktribe gov
                // ranks; deny-by-default (2) keeps non-owners honest until it lands.
                tribe_dino_ownership: 2,
                linked_player_matches_owner: rider_is_of_tribe && owning_player_id != 0,
            },
        );
        let player_buffs_grappled = self
            .buffs
            .get(&p_world_pawn_id)
            .is_some_and(|c| {
                c.active
                    .iter()
                    .any(|b| crate::cdo_compiler::name_has_token(&b.def.class_name, "grappled"))
            });
        let rider_weapon_prevents_inventory = p_equipped_item_class
            .as_deref()
            .and_then(|c| self.item_cdos.item_cdo_facts(c))
            .is_some_and(|f| f.b_prevent_opening_inventory);
        let dloc = world.objects().location_of(dino_id).unwrap_or([0.0; 6]);
        let ploc = p_loc;
        let distance_cm = ((ploc[0] - dloc[0]).powi(2)
            + (ploc[1] - dloc[1]).powi(2)
            + (ploc[2] - dloc[2]).powi(2))
        .sqrt();
        let is_vehicle = crate::world_cdo::is_platform_base_class(&species_class)
            || crate::cdo_compiler::stem_has_any_token(&species_class, &["ship", "vehicle"]);
        Some(crate::mount_rules::DinoMountFacts {
            is_vehicle,
            world_disable_dino_riding: self.rules.disable_dino_riding,
            is_latched: false,
            b_can_ride_latched,
            dino_is_carried: false,
            current_rider,
            candidate_rider: Some(connection_id),
            dino_is_immobilized: false,
            has_buff_preventing_clear_rider_on_immobilized: false,
            is_baby,
            b_target_everything,
            is_flyer_dino: is_flyer,
            custom_tag,
            b_ignore_flier_riding_restrictions: b_ignore_flier_restrictions,
            b_cheat_force_tame_ride,
            world_b_allow_riding_fliers: self.rules.allow_riding_fliers,
            mission_can_ride: None,
            rider_has_grappled_buff: player_buffs_grappled,
            b_rider_dont_require_saddle,
            saddle_equipped,
            rider_any_buff_prevent_riding: false,
            dino_buff_prevents_riding_instigator: false,
            b_allow_riding: b_allow_riding
                || (species.is_none() && stub.is_tamed && b_supports_saddle_structures),
            rider_present: true,
            rider_is_carried: false,
            dino_is_conscious: !unconscious,
            rider_is_immobilized: false,
            current_rider_valid: current_rider.is_some(),
            targeting_team,
            b_riding_requires_tamed,
            rider_is_of_tribe,
            min_stamina_for_rider,
            stamina_current_plus_max,
            b_allow_riding_in_water,
            // No water-surface model yet: submerged stays false (aquatic species set
            // bAllowRidingInWater in stock, so the gate rarely binds either way).
            dino_is_submerged: false,
            allow_riding_max_distance,
            distance_cm,
            bounds_radius_xz_cm: 0.0,
            remote_inventory_allow_viewing: remote_viewing,
            trace_no_hit: true,
            saddle_struct_saddle_present: self.dino_saddles.contains_key(&dino_id),
            trace_hit_is_this_dino: None,
            trace_hit_actor_is_structure: false,
            trace_hit_structure_saddle_dino_is_this: false,
            flyer_cave_restricted: false,
            bp_prevent_riding: false,
            rider_grap_hook_pulling_me: false,
            rider_weapon_prevents_inventory,
        })
    }

    /// Mounts `connection_id` onto `dino_id` iff stock `CanRide` passes (whole-function
    /// port in `mount_rules::can_ride`). Rejection reasons land in
    /// `mount_last_reject` for diagnostics.
    pub fn mount_dino(
        &mut self,
        world: &mut World,
        connection_id: u32,
        dino_id: ObjectId,
        dino_guid: NetworkGuid,
    ) -> bool {
        let Some(stub) = self.dino_stubs.get(&dino_id).copied() else {
            return false;
        };
        let already = self
            .players
            .get(&connection_id)
            .is_some_and(|p| p.mounted_dino == Some(dino_id));
        if already {
            return true;
        }
        let Some(facts) = self.mount_facts(world, connection_id, dino_id) else {
            return false;
        };
        let outcome = crate::mount_rules::can_ride(&facts, false);
        if !outcome.can_ride {
            let reason = if !facts.saddle_equipped
                && !facts.b_rider_dont_require_saddle
                && !facts.b_cheat_force_tame_ride
            {
                "CanRide: no dino saddle equipped".to_string()
            } else if !stub.is_tamed {
                "CanRide: dino not tamed".to_string()
            } else if facts.is_baby {
                "CanRide: dino is a baby".to_string()
            } else if !facts.dino_is_conscious {
                "CanRide: dino unconscious".to_string()
            } else if !facts.b_allow_riding {
                "CanRide: species cannot be ridden".to_string()
            } else if !facts.rider_is_of_tribe && facts.b_riding_requires_tamed {
                "CanRide: not your tribe's tame".to_string()
            } else {
                format!(
                    "CanRide: refused (saddle={} in_range={} baby={} conscious={} flyer={})",
                    outcome.has_saddle,
                    outcome.in_range,
                    facts.is_baby,
                    facts.dino_is_conscious,
                    facts.is_flyer_dino
                )
            };
            eprintln!("net: mount refused cid={connection_id} dino={dino_id:?}: {reason}");
            self.mount_last_reject.insert(connection_id, reason);
            return false;
        }
        self.mount_last_reject.remove(&connection_id);
        let Some(p) = self.players.get_mut(&connection_id) else {
            return false;
        };
        p.mounted_dino = Some(dino_id);
        p.mounted_dino_guid = Some(dino_guid);
        if let Some(dloc) = world.objects().location_of(dino_id) {
            p.movement.location = MoveVec3::new(dloc[0], dloc[1], dloc[2] + 90.0);
            let _ = world
                .objects_mut()
                .set_location(p.world_pawn_id, [dloc[0], dloc[1], dloc[2] + 90.0, dloc[3], dloc[4], dloc[5]]);
        }
        self.init_mounted_state(connection_id, world, dino_id);
        true
    }

    /// Keeps platform-based structures glued to their moving bases (raft/platform
    /// saddles). Returns moved structure ids for caller-side wire resync. Called once
    /// per runtime tick; a no-op while nothing is based.
    pub fn sync_platform_basing(&self, world: &mut World) -> Vec<ObjectId> {
        self.platform_basing.sync(world)
    }

    /// Dismounts `connection_id` from their currently mounted dino onto grounded terrain beside it.
    pub fn dismount_dino(
        &mut self,
        world: &mut World,
        physics: &PhysicsWorld,
        connection_id: u32,
    ) -> Option<(ObjectId, NetworkGuid, [f32; 3])> {
        let p = self.players.get_mut(&connection_id)?;
        p.mounted_state = None;
        let dino_id = p.mounted_dino.take()?;
        let dino_guid = p.mounted_dino_guid.take().unwrap_or(NetworkGuid::INVALID);
        let base = world
            .objects()
            .location_of(dino_id)
            .map(|l| [l[0], l[1], l[2]])
            .unwrap_or([p.movement.location.x, p.movement.location.y, p.movement.location.z]);
        let mut dismount_pos = [base[0] + 180.0, base[1], base[2] + 20.0];
        if physics.scene.body_count() > 0
            && let Some(hit) = physics.line_trace(
                MoveVec3::new(dismount_pos[0], dismount_pos[1], dismount_pos[2] + 500.0),
                MoveVec3::new(dismount_pos[0], dismount_pos[1], dismount_pos[2] - 1_000.0),
            )
            && !hit.start_penetrating
        {
            dismount_pos[2] = hit.impact_point.z + 98.0;
        }
        p.movement.location = MoveVec3::new(dismount_pos[0], dismount_pos[1], dismount_pos[2]);
        p.movement.velocity = MoveVec3::ZERO;
        let rot = p.movement.rotation;
        let _ = world.objects_mut().set_location(
            p.world_pawn_id,
            [dismount_pos[0], dismount_pos[1], dismount_pos[2], rot.pitch, rot.yaw, rot.roll],
        );
        Some((dino_id, dino_guid, dismount_pos))
    }

    /// Moves a player's currently mounted dino forward by `forward_cm` along its yaw on grounded
    /// terrain (used by authoritative ride-step actions in addition to live `ServerMove`).
    pub fn ride_step(
        &mut self,
        world: &mut World,
        physics: &PhysicsWorld,
        connection_id: u32,
        forward_cm: f32,
    ) -> Option<(ObjectId, [f32; 3], [f32; 3])> {
        let (dino_id, pawn_id) = {
            let p = self.players.get(&connection_id)?;
            (p.mounted_dino?, p.world_pawn_id)
        };
        let dloc = world.objects().location_of(dino_id)?;
        let yaw_rad = dloc[4].to_radians();
        let nx = dloc[0] + yaw_rad.cos() * forward_cm;
        let ny = dloc[1] + yaw_rad.sin() * forward_cm;
        let mut nz = dloc[2];
        if physics.scene.body_count() > 0
            && let Some(hit) = physics.line_trace(
                MoveVec3::new(nx, ny, nz + 600.0),
                MoveVec3::new(nx, ny, nz - 1_200.0),
            )
            && !hit.start_penetrating
        {
            nz = hit.impact_point.z + 110.0;
        }
        let rot = [dloc[3], dloc[4], dloc[5]];
        let _ = world
            .objects_mut()
            .set_location(dino_id, [nx, ny, nz, rot[0], rot[1], rot[2]]);
        if let Some(stub) = self.dino_stubs.get_mut(&dino_id) {
            stub.pos = [nx, ny, nz];
        }
        if let Some(ai) = self.active_dinos.get_mut(&dino_id) {
            ai.pos = AiVec3::new(nx, ny, nz);
        }
        if let Some(p) = self.players.get_mut(&connection_id) {
            p.movement.location = MoveVec3::new(nx, ny, nz + 90.0);
        }
        let _ = world
            .objects_mut()
            .set_location(pawn_id, [nx, ny, nz + 90.0, rot[0], rot[1], rot[2]]);
        Some((dino_id, [nx, ny, nz], rot))
    }

    /// Unlocks an engram class for `connection_id`, validating level requirement and
    /// engram-point cost, deducting points, and recording the unlock for immediate
    /// `EngramItemBlueprints` replication + `.arkprofile` persistence (Stage 149-D).
    pub fn unlock_engram(&mut self, connection_id: u32, engram_class: &str) -> bool {
        // Stage 150-A: cooked engram CDO wins (real level gate + EP cost); the
        // Note engram stays exactly Level 1 / 3 EP, and unmounted content falls
        // back to the stock defaults in `engram_points_cost` /
        // `engram_level_requirement`.
        let is_note = matches!(
            engram_leaf_stem(engram_class).to_ascii_lowercase().as_str(),
            "engramentry_note" | "note" | "primalitem_startingnote"
        );
        let facts = self.world_cdos.engram_entry(engram_class);
        let (cost, required_level) = if is_note {
            (3, 1)
        } else if let Some(f) = &facts {
            (
                f.required_engram_points.max(0),
                f.required_character_level.max(1),
            )
        } else {
            (
                engram_points_cost(engram_class),
                engram_level_requirement(engram_class),
            )
        };
        let Some(p) = self.players.get_mut(&connection_id) else {
            return false;
        };
        if p.unlocked_engrams
            .iter()
            .any(|e| e.eq_ignore_ascii_case(engram_class))
        {
            return false;
        }
        if p.status.character_level() < required_level {
            return false;
        }
        if p.engram_points_remaining < cost {
            return false;
        }
        p.engram_points_remaining -= cost;
        p.unlocked_engrams.push(engram_class.to_string());
        true
    }

    /// Resolves a craft recipe (Stage 150-A): cooked `ItemCdoCache` crafting
    /// requirements first (any cooked ARK item works in inventory/stations),
    /// then the built-in fallback table for unmounted-content tests.
    fn resolve_craft_recipe(&mut self, target_class: &str) -> Option<OwnedRecipe> {
        if let Some(facts) = self.item_cdos.item_cdo_facts(target_class) {
            let ingredients: Vec<(String, u32)> = facts
                .crafting_requirements
                .iter()
                .filter_map(|r| {
                    let cls = &r.resource_item_type.as_ref()?.1;
                    let qty = r.base_resource_requirement;
                    (qty > 0.0).then(|| (cls.clone(), qty.round().max(1.0) as u32))
                })
                .collect();
            if !ingredients.is_empty() {
                return Some(OwnedRecipe {
                    output_class: facts.class_name.clone(),
                    output_qty: 1,
                    ingredients,
                });
            }
        }
        builtin_survival_recipe(target_class).map(|r| OwnedRecipe {
            output_class: r.output_class.to_string(),
            output_qty: r.output_qty,
            ingredients: r
                .ingredients
                .iter()
                .map(|(c, q)| (c.to_string(), *q))
                .collect(),
        })
    }

    /// Crafts a survival item (by recipe class name or blueprint item ID), consuming real
    /// ingredients from `player.inventory` and adding the crafted output item.
    /// Crafts `target_class` inside an arbitrary `Inventory` (e.g. a remote crafting station
    /// such as Smithy, Mortar & Pestle, Fabricator, or Campfire) and awards crafting XP to
    /// `connection_id`.
    pub fn craft_item_in_inventory(
        &mut self,
        connection_id: u32,
        inv: &mut Inventory,
        target_class: &str,
    ) -> Option<CraftOutcome> {
        let recipe = self.resolve_craft_recipe(target_class)?;
        let global_spoil = self.rules.global_spoiling_time_multiplier;
        let new_id = self.alloc_item_id();
        let crafted_item = self.make_item(new_id, &recipe.output_class, recipe.output_qty);

        for (req_cls, req_qty) in &recipe.ingredients {
            let have: u32 = inv
                .items
                .iter()
                .filter(|it| it.class_name.eq_ignore_ascii_case(req_cls))
                .map(|it| it.quantity)
                .sum();
            if have < *req_qty {
                return None;
            }
        }

        let mut consumed_updates = Vec::new();
        let mut removed_item_ids = Vec::new();
        for (req_cls, req_qty) in &recipe.ingredients {
            let mut need = *req_qty;
            let mut idx = 0usize;
            while idx < inv.items.len() && need > 0 {
                if inv.items[idx].class_name.eq_ignore_ascii_case(req_cls) {
                    let take = inv.items[idx].quantity.min(need);
                    inv.items[idx].quantity -= take;
                    need -= take;
                    if inv.items[idx].quantity == 0 {
                        let rem = inv.items.remove(idx);
                        removed_item_ids.push(rem.id);
                        continue;
                    } else {
                        consumed_updates.push((inv.items[idx].id, inv.items[idx].quantity));
                    }
                }
                idx += 1;
            }
        }

        let _ = inv.add_item(crafted_item.clone(), global_spoil);
        if let Some(p) = self.players.get_mut(&connection_id) {
            p.status.experience_points += 2.0 * self.rules.xp_multiplier;
        }
        Some(CraftOutcome {
            crafted_item,
            consumed_updates,
            removed_item_ids,
        })
    }

    pub fn craft_item_by_class(
        &mut self,
        connection_id: u32,
        target_class: &str,
    ) -> Option<CraftOutcome> {
        let recipe = self.resolve_craft_recipe(target_class)?;
        let global_spoil = self.rules.global_spoiling_time_multiplier;
        let new_id = self.alloc_item_id();
        let crafted_item = self.make_item(new_id, &recipe.output_class, recipe.output_qty);

        let p = self.players.get_mut(&connection_id)?;
        // Verify all required ingredients are present before mutating.
        for (req_cls, req_qty) in &recipe.ingredients {
            let have: u32 = p
                .inventory
                .items
                .iter()
                .filter(|it| it.class_name.eq_ignore_ascii_case(req_cls))
                .map(|it| it.quantity)
                .sum();
            if have < *req_qty {
                return None;
            }
        }

        let mut consumed_updates = Vec::new();
        let mut removed_item_ids = Vec::new();
        for (req_cls, req_qty) in &recipe.ingredients {
            let mut need = *req_qty;
            let mut idx = 0usize;
            while idx < p.inventory.items.len() && need > 0 {
                if p.inventory.items[idx].class_name.eq_ignore_ascii_case(req_cls) {
                    let take = p.inventory.items[idx].quantity.min(need);
                    p.inventory.items[idx].quantity -= take;
                    need -= take;
                    if p.inventory.items[idx].quantity == 0 {
                        let rem = p.inventory.items.remove(idx);
                        removed_item_ids.push(rem.id);
                        continue;
                    } else {
                        consumed_updates.push((p.inventory.items[idx].id, p.inventory.items[idx].quantity));
                    }
                }
                idx += 1;
            }
        }

        let _ = p.inventory.add_item(crafted_item.clone(), global_spoil);
        p.status.experience_points += 2.0 * self.rules.xp_multiplier;
        Some(CraftOutcome {
            crafted_item,
            consumed_updates,
            removed_item_ids,
        })
    }

    /// Executes an authoritative melee swing or harvest action in front of `connection_id`:
    /// hits the nearest living wild dino within 420 cm (applying `ark_gameplay::combat::resolve_damage`,
    /// updating dino health, triggering flee/aggro, and granting meat/hide on kill), or harvests the
    /// nearest cooked foliage node in cylinder reach (550 cm horizontal / 600 cm vertical) scaled by
    /// tool efficiency and `harvest_amount_multiplier`.
    pub fn perform_melee_or_harvest(
        &mut self,
        world: &mut World,
        connection_id: u32,
    ) -> MeleeHarvestOutcome {
        let Some((ppos, pawn_id, melee_mult, stamina_idx)) = self.players.get(&connection_id).map(|p| {
            let l = p.movement.location;
            (
                [l.x, l.y, l.z],
                p.world_pawn_id,
                p.status.current_values[Stat::MeleeDamageMultiplier.index()].max(1.0),
                Stat::Stamina.index(),
            )
        }) else {
            return MeleeHarvestOutcome::NoEffect;
        };

        // Drain a small stamina cost per swing.
        if let Some(p) = self.players.get_mut(&connection_id) {
            p.status.current_values[stamina_idx] =
                (p.status.current_values[stamina_idx] - 3.0).max(0.0);
        }

        // 1. Check for any living wild dino within 420 cm melee reach.
        let mut nearest_dino: Option<(f32, ObjectId)> = None;
        for id in world.objects().query_radius(ppos, 420.0) {
            if !world.objects().is_active(id) || !self.dino_stubs.contains_key(&id) {
                continue;
            }
            let Some(dloc) = world.objects().location_of(id) else {
                continue;
            };
            let dx = dloc[0] - ppos[0];
            let dy = dloc[1] - ppos[1];
            let dz = dloc[2] - ppos[2];
            let d2 = dx * dx + dy * dy + dz * dz;
            if nearest_dino.is_none_or(|(bd2, _)| d2 < bd2) {
                nearest_dino = Some((d2, id));
            }
        }

        if let Some((_, dino_id)) = nearest_dino {
            if !self.statuses.contains_key(&dino_id) {
                let cls = world
                    .objects()
                    .class_of(dino_id)
                    .map(|c| world.names().resolve(c))
                    .unwrap_or_default();
                let defaults = self.world_cdos.species_status_defaults(&cls);
                let status = CharacterStatus::new(
                    defaults,
                    [0u8; STAT_COUNT],
                    false,
                    &self.rules.stat_multipliers,
                );
                self.statuses.insert(dino_id, status);
            }
            let status = self.statuses.get_mut(&dino_id).expect("dino status inserted");
            let dmg_in = DamageInput {
                base_damage: 20.0 * melee_mult,
                damage_type: DamageTypeConfig::default(),
                ..DamageInput::default()
            };
            let world_time = world.clock().world_time_seconds();
            let res = apply_damage_to_status(status, &dmg_in, &ArmorConfig::default(), world_time);
            let new_health = status.current_values[0].max(0.0);
            let killed = new_health <= 0.0;

            // Trigger aggro/flee reaction in `DinoAIController` when awake.
            if let Some(ai) = self.active_dinos.get_mut(&dino_id) {
                ai.perception.notify_damage(
                    world_time,
                    AiActorId(dino_id.index as u64),
                    AiActorId(pawn_id.index as u64),
                    TargetingTeam::Tribe(connection_id),
                    AiVec3::new(ppos[0], ppos[1], ppos[2]),
                    res.final_damage,
                );
            }

            let mut loot_added = Vec::new();
            if killed {
                world.destroy(dino_id);
                let meat_id = self.alloc_item_id();
                let hide_id = self.alloc_item_id();
                let mult = self.rules.harvest_amount_multiplier.max(1.0);
                let meat = self.make_item(
                    meat_id,
                    "PrimalItemConsumable_RawMeat_C",
                    (3.0 * mult).round().max(1.0) as u32,
                );
                let hide = self.make_item(
                    hide_id,
                    "PrimalItemResource_Hide_C",
                    (4.0 * mult).round().max(1.0) as u32,
                );
                let global_spoil = self.rules.global_spoiling_time_multiplier;
                if let Some(p) = self.players.get_mut(&connection_id) {
                    let _ = p.inventory.add_item(meat.clone(), global_spoil);
                    let _ = p.inventory.add_item(hide.clone(), global_spoil);
                    p.status.experience_points += 15.0 * self.rules.xp_multiplier;
                }
                loot_added.push(meat);
                loot_added.push(hide);
            }

            return MeleeHarvestOutcome::HitDino {
                dino_id,
                damage_dealt: res.final_damage,
                new_health,
                killed,
                loot_added,
            };
        }

        // 2. No dino hit -> target-driven foliage harvest (Stage 150-A): the
        // nearest alive cooked node in reach yields its kind's resources scaled
        // by tool efficiency + `harvest_amount_multiplier`, depletes health, and
        // grants real harvest XP. Air swings with a loaded index do nothing.
        self.harvest_nearby_foliage(world, connection_id, ppos, true)
    }

    /// Resolves cooked `UseItemAddCharacterStatusValues` deltas for a consumable class.
    /// Returns `None` when no content CDO resolves or the array is all-zero/non-finite.
    pub fn resolve_consumable_deltas(&self, class_name: &str) -> Option<[f32; 12]> {
        let deltas = self.cdos.resolve_item(class_name)?.consumable_status_deltas;
        deltas
            .iter()
            .any(|v| v.is_finite() && *v != 0.0)
            .then_some(deltas)
    }

    /// Harvest yields for one node: cooked harvest-component CDO entries when a
    /// component resolves (Stage 150-A), else the per-kind fallback table.
    fn harvest_yields(&mut self, node: &HarvestNode) -> Vec<(String, f32)> {
        let candidates: &[&str] = match node.kind {
            HarvestNodeKind::Tree => &[
                "WoodHarvestComponent_C",
                "WoodHarvestComponentSnow_C",
                "WoodHarvestComponent_DenseWood_C",
                "WoodHarvestComponent_ExtraWood_C",
                "WoodHarvestComponent_LessWood_C",
                "WoodHarvestComponent_RedWood_C",
                "WoodHarvestComponent_Swamp_C",
                "PrimalHarvestingComponent_Tree_C",
                "PrimalHarvestingComponent_Wood_C",
            ],
            HarvestNodeKind::Rock => &[
                "StoneHarvestComponent_C",
                "RockHarvestComponent_C",
                "StoneHarvestComponentRich_C",
                "StoneHarvestComponent_LowHealth_C",
                "PrimalHarvestingComponent_Rock_C",
                "PrimalHarvestingComponent_Stone_C",
            ],
            HarvestNodeKind::OreRock => &[
                "MetalHarvestComponent_C",
                "MetalHarvestComponent_Rich_C",
                "CrystalHarvestComponent_C",
                "ObsidianHarvestComponent_C",
                "MountainObsidianHarvestComponent_C",
                "RockHarvestComponent_Crystal_C",
                "PrimalHarvestingComponent_MetalRock_C",
                "PrimalHarvestingComponent_Crystal_C",
            ],
            HarvestNodeKind::Bush => &[
                // Keep PrimalEarth's Island berry+fiber component first; never let Aberration's
                // `Harvest_NonPoisonousPlant_C` hijack standard Island bushes with Aberration mushrooms.
                "SeedHarvestComponent_C",
                "SeedHarvestComponentPlusWood_C",
                "SeedHarvestComponentX_C",
                "SeedHarvestComponentSnow_C",
                "SeedHarvestComponent_Swamp_C",
                "SeedHarvestComponentMountain_C",
                "PrimalHarvestingComponent_Bush_C",
                "PrimalHarvestingComponent_BerryBush_C",
            ],
        };
        for cand in candidates {
            if let Some(facts) = self.cdos.resolve_foliage(cand) {
                // Collect weighted entries from the cooked `UPrimalHarvestingComponent`.
                // Stock `GiveHarvestResources` uses `UVictoryCore::GetWeightedRandomIndex`
                // rather than dumping all 18 entries of `SeedHarvestComponent_C` on every swing.
                let weighted: Vec<(String, f32, f32)> = facts
                    .harvest_resource_entries
                    .iter()
                    .filter(|e| e.b_give_to_inventory)
                    .filter_map(|e| {
                        let weight = if e.resource_weight.is_finite() && e.resource_weight > 0.0 {
                            e.resource_weight
                        } else {
                            1.0
                        };
                        let qty = e.resource_quantity_multiplier.max(0.0);
                        (qty.is_finite() && qty > 0.0).then(|| {
                            e.resource_item.as_ref().map(|(_, cls)| {
                                // Seeds in `SeedHarvestComponent_C` have much lower effective
                                // drop probability than berries/fiber in stock UE4.
                                let eff_weight = if crate::cdo_compiler::stem_has_token(cls, "seed") {
                                    (weight * 0.12).max(0.01)
                                } else {
                                    weight
                                };
                                let eff_qty = if crate::cdo_compiler::stem_has_token(cls, "seed") {
                                    (qty * 0.25).max(0.35)
                                } else {
                                    qty * weight.clamp(0.25, 2.0)
                                };
                                (self.remap_item_class(cls), eff_weight, eff_qty)
                            })
                        })?
                    })
                    .collect();
                if !weighted.is_empty() {
                    // Stock `UPrimalHarvestingComponent::GiveHarvestResources` uses
                    // `UVictoryCore::GetWeightedRandomIndex` with per-roll variance —
                    // never dumping every entry in the component with identical `(n)x` counts.
                    let total_w: f32 = weighted.iter().map(|(_, w, _)| *w).sum();
                    let rolls = if matches!(node.kind, HarvestNodeKind::Bush) { 3 } else { 2 };
                    let mut picked: Vec<(String, f32)> = Vec::with_capacity(rolls);
                    for _ in 0..rolls {
                        let mut target = self.rng.next_f32() * total_w;
                        let mut chosen = &weighted[0];
                        for entry in &weighted {
                            if target <= entry.1 {
                                chosen = entry;
                                break;
                            }
                            target -= entry.1;
                        }
                        let jitter = 0.45 + self.rng.next_f32() * 0.85;
                        let amt = (chosen.2 * jitter).max(0.2);
                        if let Some(existing) = picked.iter_mut().find(|(c, _)| *c == chosen.0) {
                            existing.1 += amt;
                        } else {
                            picked.push((chosen.0.clone(), amt));
                        }
                    }
                    return picked;
                }
            }
        }
        harvest_table_yields(node.kind, node.pos)
            .into_iter()
            .map(|(cls, qty)| (self.remap_item_class(&cls), qty))
            .collect()
    }

    /// Shared foliage harvest core for melee swings and `E` gathers: hits the
    /// nearest alive node in cylinder reach (550 cm horizontal / 600 cm vertical; `E`
    /// gathers retry up to 850 cm), depletes its health, and grants items + harvest XP +
    /// carried weight. Melee on an empty index (no cooked `.umap` mounted, synthetic tests)
    /// keeps its documented one-item pebble fallback; `E` on dry grounded terrain with no
    /// node in reach performs a stock-like beach/ground pickup (stone or Amarberry + fiber).
    fn harvest_nearby_foliage(
        &mut self,
        world: &World,
        connection_id: u32,
        ppos: [f32; 3],
        is_melee: bool,
    ) -> MeleeHarvestOutcome {
        let now = world.clock().world_time_seconds();
        let equipped_class = self
            .players
            .get(&connection_id)
            .and_then(|p| {
                p.equipped_item_id
                    .and_then(|id| p.inventory.items.iter().find(|it| it.id == id))
                    .map(|it| it.class_name.clone())
            });
        let tool_eff = match equipped_class.as_deref().filter(|c| !c.trim().is_empty()) {
            Some(class) => self.cdos.compile_item_or_fallback(class).harvest_efficiency(),
            None => 1.0,
        };
        let mult = self.rules.harvest_amount_multiplier.max(1.0);

        let mut found_node: Option<usize> = None;
        if !self.foliage.is_empty() {
            found_node = self.foliage.nearest_alive(ppos, 550.0, now);
            if found_node.is_none() && !is_melee {
                found_node = self.foliage.nearest_alive(ppos, 850.0, now);
            }
        }

        let yields: Vec<(String, f32)> = if let Some(idx) = found_node {
            let node = self.foliage.nodes[idx].clone();
            let yields = self.harvest_yields(&node);
            self.foliage
                .apply_harvest_damage(idx, 34.0 * tool_eff, now);
            yields
        } else if is_melee && self.foliage.is_empty() {
            vec![("PrimalItemResource_Stone_C".to_string(), 2.0)]
        } else {
            let diag = match self.foliage.nearest_any_diag(ppos, 5_000.0) {
                Some((node, horiz, dz)) => format!(
                    "horiz={horiz:.1}cm |dz|={dz:.1}cm kind={:?} mesh={}",
                    node.kind, node.mesh_path
                ),
                None => "none within 5000cm".to_string(),
            };
            eprintln!(
                "harvest-diag: no foliage node in reach cid={connection_id} melee={is_melee} pos=({:.1},{:.1},{:.1}) nodes={} nearest: {diag}",
                ppos[0], ppos[1], ppos[2], self.foliage.len()
            );
            let grounded_dry = self.players.get(&connection_id).is_some_and(|p| {
                p.movement.current_floor.is_walkable_floor()
                    && ppos[2] > WATER_LEVEL_Z + 10.0
            });
            if !is_melee && grounded_dry {
                let h = ppos[0].to_bits()
                    ^ ppos[1].to_bits().rotate_left(7)
                    ^ ppos[2].to_bits().rotate_left(13)
                    ^ (now.to_bits() as u32).rotate_left(3)
                    ^ connection_id;
                let primary = if (h >> 1) % 2 == 0 {
                    "PrimalItemResource_Stone_C"
                } else {
                    "PrimalItemConsumable_Berry_Amarberry_C"
                };
                let primary_qty = 1.0 + (h % 2) as f32;
                let fiber_qty = 1.0 + ((h >> 2) % 2) as f32;
                vec![
                    (primary.to_string(), primary_qty),
                    ("PrimalItemResource_Fibers_C".to_string(), fiber_qty),
                ]
            } else {
                return MeleeHarvestOutcome::NoEffect;
            }
        };

        let mut harvested = Vec::new();
        for (cls, base_qty) in &yields {
            let qty = (base_qty * tool_eff * mult).round().max(1.0) as u32;
            let id = self.alloc_item_id();
            harvested.push(self.make_item(id, cls, qty));
        }
        let global_spoil = self.rules.global_spoiling_time_multiplier;
        let rules = self.rules.clone();
        let mut items_added = Vec::new();
        if let Some(p) = self.players.get_mut(&connection_id) {
            for item in &harvested {
                let before: HashMap<u64, u32> = p
                    .inventory
                    .items
                    .iter()
                    .map(|stack| (stack.id, stack.quantity))
                    .collect();
                let _ = p.inventory.add_item(item.clone(), global_spoil);
                for stack in &p.inventory.items {
                    if stack.class_name != item.class_name {
                        continue;
                    }
                    if before.get(&stack.id) == Some(&stack.quantity) {
                        continue;
                    }
                    items_added.push(stack.clone());
                }
            }
            // Real harvest XP through the stock ramp (level-up availability is
            // derived from `experience_points` by the status component and
            // replicated via `sync_player_status` in `runtime.rs`).
            let ramp =
                XpRamp::stock_player(p.status.character_level().max(1) as usize);
            let _ = p
                .status
                .add_experience_scaled(1.0, XpType::Harvest, &rules, 1.0, &ramp);
        }
        MeleeHarvestOutcome::Harvested { items_added }
    }

    /// `ShooterCharacter::ServerCheckDrinkingWater`: refills Water to max when the player is
    /// in/near water (`z <= WATER_SURFACE_Z_CM + 120.0`) and `water / max_water <= 0.97`;
    /// otherwise, on dry land, routes the `E` press to foliage gathering (bush/pebble node in
    /// reach) so human `E` gathering works with fists equipped.
    pub fn check_drinking_water(&mut self, world: &World, connection_id: u32) -> DrinkingWaterOutcome {
        let Some((z, cur_water, max_water)) = self.players.get(&connection_id).map(|p| {
            let idx = Stat::Water.index();
            (
                p.movement.location.z,
                p.status.current_values[idx],
                p.status.max_values[idx],
            )
        }) else {
            return DrinkingWaterOutcome::NoEffect;
        };
        if z <= WATER_SURFACE_Z_CM + 120.0 {
            if max_water > 0.0 && cur_water / max_water <= 0.97 {
                if let Some(p) = self.players.get_mut(&connection_id) {
                    let idx = Stat::Water.index();
                    p.status.current_values[idx] = max_water;
                }
                return DrinkingWaterOutcome::Refilled { water: max_water };
            }
            return DrinkingWaterOutcome::NoEffect;
        }
        match self.gather_foliage(world, connection_id) {
            MeleeHarvestOutcome::Harvested { items_added } => {
                DrinkingWaterOutcome::Harvested { items_added }
            }
            _ => DrinkingWaterOutcome::NoEffect,
        }
    }

    /// `E` ground/bush gather: harvests a nearby foliage node (550 cm, retried to
    /// 850 cm) without the melee dino-hit preference, else performs a stock-like
    /// dry-ground pickup when the player is grounded above water.
    pub fn gather_foliage(
        &mut self,
        world: &World,
        connection_id: u32,
    ) -> MeleeHarvestOutcome {
        let Some(ppos) = self.players.get(&connection_id).map(|p| {
            let l = p.movement.location;
            [l.x, l.y, l.z]
        }) else {
            return MeleeHarvestOutcome::NoEffect;
        };
        if let Some(p) = self.players.get_mut(&connection_id) {
            let idx = Stat::Stamina.index();
            p.status.current_values[idx] = (p.status.current_values[idx] - 3.0).max(0.0);
        }
        self.harvest_nearby_foliage(world, connection_id, ppos, false)
    }

    /// Places an authoritative `APrimalStructure` into `World` and `self.structures` so it
    /// replicates immediately to clients and persists in `.ark` v9 saves.
    #[allow(clippy::too_many_arguments)]
    pub fn place_structure(
        &mut self,
        world: &mut World,
        physics: &PhysicsWorld,
        connection_id: u32,
        structure_class: &str,
        raw_location: [f32; 3],
        rotation: [f32; 3],
        using_item_id: Option<u64>,
        snapped: bool,
    ) -> Option<PlacedStructureOutcome> {
        let (owner_name, team, fallback_loc, placer_id) = self.players.get(&connection_id).map(|p| {
            let l = p.movement.location;
            let placer_id = if p.steam_id != 0 { p.steam_id } else { u64::from(connection_id.max(1)) };
            (p.player_name.clone(), p.targeting_team, [l.x + 200.0, l.y, l.z - 90.0], placer_id)
        })?;

        let sfacts = self.cdos.compile_structure_or_fallback(structure_class);
        let mat = sfacts.structure_material;
        let is_foundation = sfacts.is_foundation();
        let max_hp = sfacts.max_health.unwrap_or_else(|| match mat {
            StructureMaterial::Thatch => 1_600.0,
            StructureMaterial::Wood => 5_000.0,
            StructureMaterial::Stone => 10_000.0,
            StructureMaterial::Metal => 15_000.0,
            StructureMaterial::Tek => 25_000.0,
            StructureMaterial::Greenhouse => 100.0,
        });
        let has_inventory = sfacts.has_inventory();

        let mut loc = if raw_location[0].abs() < 1.0 && raw_location[1].abs() < 1.0 && raw_location[2].abs() < 1.0 {
            fallback_loc
        } else {
            raw_location
        };
        // Ground on terrain if not snapped and physics BVH is loaded. A
        // foundation-class structure (`bRequiresGroundedPlacement`) with loaded
        // physics but no ground hit is rejected instead of floating at the
        // client's raw Z (stock `GetPlacingGroundLocation` + `IsAllowedToBuild`).
        let mut grounded_hit = false;
        if !snapped
            && physics.scene.body_count() > 0
            && let Some(hit) = physics.line_trace(
                MoveVec3::new(loc[0], loc[1], loc[2] + 500.0),
                MoveVec3::new(loc[0], loc[1], loc[2] - 1000.0),
            )
            && !hit.start_penetrating
        {
            grounded_hit = true;
            loc[2] = hit.impact_point.z + 10.0;
        }
        if is_foundation && !snapped && physics.scene.body_count() > 0 && !grounded_hit {
            eprintln!("structure placement rejected: {structure_class} requires grounded placement (no terrain hit)");
            return None;
        }

        // Placement validation (stock `IsAllowedToBuild` branches we can answer
        // from the snapshot; the collision-sweep encroachment check needs
        // per-class shapes the snapshot does not carry). Runs BEFORE the item
        // is consumed so a refused placement never eats the structure item.
        // Snapped placements skip the support branch: the client's snap chain
        // already proved a valid snap parent (`IsValidSnapPointTo`).
        let cand_loc = GpVec3::new(loc[0], loc[1], loc[2]);
        let enemy_r2 = ark_gameplay::structures_full::ENEMY_FOUNDATION_RADIUS_CM.powi(2);
        let enemy_blocked = self.structures.values().any(|s| {
            s.is_foundation
                && !self.tribes.is_same_or_allied(team, s.targeting_team)
                && s.location.dist_sq_2d(cand_loc) < enemy_r2
        });
        if enemy_blocked {
            eprintln!("structure placement rejected: {structure_class} too close to enemy foundation");
            return None;
        }
        let needs_support = matches!(
            sfacts.kind,
            crate::cdo_compiler::StructureClassKind::Wall
                | crate::cdo_compiler::StructureClassKind::Ceiling
                | crate::cdo_compiler::StructureClassKind::Door
        );
        if needs_support
            && !snapped
            && !self.structures.values().any(|s| {
                (s.is_foundation || s.is_core_structure)
                    && self.tribes.is_same_or_allied(team, s.targeting_team)
                    && s.location.dist_sq_2d(cand_loc)
                        <= ark_gameplay::structures_full::MAX_FOUNDATION_SUPPORT_DIST_CM.powi(2)
            })
        {
            eprintln!("structure placement rejected: {structure_class} requires nearby foundation support");
            return None;
        }
        if is_foundation
            && self.structures.values().any(|s| {
                s.is_foundation
                    && s.location.dist_sq_2d(cand_loc) < 200.0 * 200.0
                    && (s.location.z - cand_loc.z).abs() < 200.0
            })
        {
            eprintln!("structure placement rejected: {structure_class} overlaps an existing foundation");
            return None;
        }
        if matches!(sfacts.kind, crate::cdo_compiler::StructureClassKind::Turret) {
            let turret_locs: Vec<GpVec3> = self
                .structures
                .values()
                .filter(|s| crate::cdo_compiler::name_has_token(&s.class_name, "turret"))
                .map(|s| s.location)
                .collect();
            if !ark_gameplay::structures_full::turret_limit_allows(&turret_locs, cand_loc) {
                eprintln!("structure placement rejected: {structure_class} turret limit reached in radius");
                return None;
            }
        }

        // Consume 1 structure item from inventory if `using_item_id` matches.
        let mut consumed_item_id = None;
        let mut remaining_item_qty = 0u32;
        if let Some(item_id) = using_item_id
            && let Some(p) = self.players.get_mut(&connection_id)
            && let Some(pos) = p.inventory.items.iter().position(|it| it.id == item_id)
        {
            consumed_item_id = Some(item_id);
            if p.inventory.items[pos].quantity > 1 {
                p.inventory.items[pos].quantity -= 1;
                remaining_item_qty = p.inventory.items[pos].quantity;
            } else {
                p.inventory.items.remove(pos);
                remaining_item_qty = 0;
            }
        }

        let sid = self.alloc_structure_id();
        let world_time = world.clock().world_time_seconds();
        let world_id = world.spawn_actor(
            structure_class,
            [loc[0], loc[1], loc[2], rotation[0], rotation[1], rotation[2]],
        );
        set_world_f32_prop(world, world_id, "Health", max_hp);
        set_world_f32_prop(world, world_id, "MaxHealth", max_hp);
        set_world_i32_prop(world, world_id, "TargetingTeam", team);
        set_world_u32_prop(world, world_id, "StructureID", sid);
        let _ = world.set_prop_str(world_id, "OwnerName", &owner_name);

        let mut st = Structure::new(
            sid,
            structure_class.to_string(),
            mat,
            GpVec3::new(loc[0], loc[1], loc[2]),
            team,
            placer_id,
            max_hp,
            is_foundation,
            world_time,
        );
        // Support classes collapse with their foundation (stock snap-chain
        // linkage via `PlacedOnFloorStructure`/`PrimarySnappedStructureParent`);
        // standalone classes (campfire, storage, beds, turrets) never require it.
        st.requires_foundation_support = matches!(
            sfacts.kind,
            crate::cdo_compiler::StructureClassKind::Wall
                | crate::cdo_compiler::StructureClassKind::Ceiling
                | crate::cdo_compiler::StructureClassKind::Door
        );
        st.owner_name = owner_name;
        st.rotation = GpRotator::new(rotation[0], rotation[1], rotation[2]);
        st.was_placement_snapped = snapped;
        self.structure_bounds.register(world, world_id, sfacts.spatial);
        self.foundations.register(world_id, &sfacts);
        self.structures.insert(world_id, st);
        if has_inventory {
            self.inventories.insert(
                world_id,
                Inventory::new(
                    sfacts.max_inventory_items.unwrap_or(30).max(1) as usize,
                    300.0,
                    sfacts.spoil_preset(),
                ),
            );
        }

        Some(PlacedStructureOutcome {
            world_id,
            structure_class: structure_class.to_string(),
            location: loc,
            rotation,
            consumed_item_id,
            remaining_item_qty,
        })
    }

    /// Removes a disconnected player's transient controller while keeping their sleeping survivor
    /// pawn & persisted inventory intact in `World` and `self.profiles` for seamless rejoin.
    pub fn despawn_player_for_connection(&mut self, world: &mut World, connection_id: u32) {
        self.persist_player_to_world_and_profile(world, connection_id, "TheIsland");
        if let Some(p) = self.players.remove(&connection_id) {
            self.friendly.remove_controller(connection_id);
            set_world_bool_prop(world, p.world_pawn_id, "bIsSleeping", true);
            world.destroy(p.world_controller_id);
        }
    }

    /// Save-specific bodies stay outside the reusable map collision cache.
    pub fn prepare_foundations(&mut self, world: &World, content: &std::path::Path) {
        self.foundations.configure(content);
        self.foundations.prepare(world, &self.structures, &self.platform_basing);
    }

    pub fn foundation_count(&self) -> usize {
        self.foundations.count()
    }

    /// Processes a client `ServerMove` RPC using `ark-movement` against `PhysicsWorld`.
    pub fn handle_server_move(
        &mut self,
        world: &mut World,
        physics: &PhysicsWorld,
        connection_id: u32,
        input: ServerMoveInput,
        server_now_secs: f64,
    ) -> Option<ReconcileOutcome> {
        let player = self.players.get_mut(&connection_id)?;
        let old_loc = player.movement.location;
        let old_velocity = player.movement.velocity;
        let max_walk = player.effective_max_walk_speed();
        player.refresh_movement_speed();
        let world_time = world.clock().world_time_seconds();
        self.foundations.prepare(world, &self.structures, &self.platform_basing);
        let scene = self.foundations.query(physics, world);
        let mut outcome = player.movement.server_move(
            input,
            server_now_secs,
            world_time,
            &mut player.prediction,
            &self.net_move_config,
            &scene,
        );
        player.last_position_check = match outcome {
            ReconcileOutcome::Accepted { error_squared, .. } | ReconcileOutcome::Corrected { error_squared, .. } =>
                Some((input.timestamp, error_squared, false)),
            _ => None,
        };
        // The map plus resolved static foundations and walls still lack ceilings,
        // ramps, moving platforms and removed harvested rocks/trees. When a player
        // walks on/near a placed structure or static `.umap` reports `start_penetrating`, accept
        // physically speed-bounded client steps instead of trapping them in a zero-velocity
        // `ClientVeryShortAdjustPosition` rubber-band loop.
        if let ReconcileOutcome::Corrected { delta_time, .. } = outcome
            && input.client_loc.is_finite()
            && input.client_loc != ark_movement::server_move::SKIP_CLIENT_ERROR_CHECK_LOC
        {
            let step = input.client_loc - old_loc;
            let dt_eff = delta_time.max(0.033);
            let horiz = (step.x * step.x + step.y * step.y).sqrt();
            let max_horiz = max_walk * 1.65 * dt_eff + 120.0;
            let near_structure = input.client_movement_base.is_some()
                || player.movement.current_floor.hit_result.start_penetrating
                || physics.overlap_capsule(old_loc, player.movement.capsule)
                || self.structures.values().any(|s| {
                    let dx = s.location.x - input.client_loc.x;
                    let dy = s.location.y - input.client_loc.y;
                    let dz = s.location.z - input.client_loc.z;
                    dx * dx + dy * dy < 450.0 * 450.0 && dz.abs() < 450.0
                });
            if near_structure && horiz <= max_horiz && step.z.abs() <= 350.0
                && !scene.crosses_support(player.movement.location, input.client_loc, player.movement.capsule)
            {
                if let Some((_, _, overridden)) = &mut player.last_position_check {
                    *overridden = true;
                }
                player.movement.location = input.client_loc;
                // The rejected simulation can include a depenetration. The
                // client displacement also contains accumulated position
                // error. Neither is a reliable velocity for the next step.
                player.movement.velocity = old_velocity;
                let (mode, custom) = MovementMode::unpack_network(input.client_movement_mode);
                player.movement.set_movement_mode(mode, custom);
                outcome = ReconcileOutcome::Accepted {
                    delta_time,
                    error_squared: 0.0,
                    adjustment: ark_movement::server_move::ClientAdjustment::AckGoodMove {
                        timestamp: input.timestamp,
                    },
                };
            }
        }
        player.server_moves_processed += 1;
        if matches!(outcome, ReconcileOutcome::Corrected { .. }) {
            player.server_moves_corrected += 1;
        }
        if matches!(
            outcome,
            ReconcileOutcome::Corrected { .. }
                | ReconcileOutcome::Rejected {
                    reason: ark_movement::server_move::RejectReason::SpeedHackOrRewind
                        | ark_movement::server_move::RejectReason::InvalidInput,
                    ..
                }
        ) && player.move_diag_logged < 5
        {
            player.move_diag_logged += 1;
            let fl = player.movement.current_floor;
            eprintln!(
                "move_diag: cid={connection_id} outcome={outcome:?} accel=({:.1},{:.1},{:.1}) cli=({:.1},{:.1},{:.1}) srv=({:.1},{:.1},{:.1}) vel=({:.1},{:.1},{:.1}) mode={:?} floor=(blk={},walk={},pen={}) base={:?}",
                input.in_accel.x,
                input.in_accel.y,
                input.in_accel.z,
                input.client_loc.x,
                input.client_loc.y,
                input.client_loc.z,
                player.movement.location.x,
                player.movement.location.y,
                player.movement.location.z,
                player.movement.velocity.x,
                player.movement.velocity.y,
                player.movement.velocity.z,
                player.movement.movement_mode,
                fl.blocking_hit,
                fl.is_walkable_floor(),
                fl.hit_result.start_penetrating,
                input.client_movement_base,
            );
        }
        let loc = player.movement.location;
        let rot = player.movement.rotation;
        let mounted_dino = player.mounted_dino;
        let _ = world
            .objects_mut()
            .set_location(player.world_pawn_id, [loc.x, loc.y, loc.z, rot.pitch, rot.yaw, rot.roll]);
        if let Some(dino_id) = mounted_dino {
            let _ = world
                .objects_mut()
                .set_location(dino_id, [loc.x, loc.y, loc.z, rot.pitch, rot.yaw, rot.roll]);
            if let Some(stub) = self.dino_stubs.get_mut(&dino_id) {
                stub.pos = [loc.x, loc.y, loc.z];
            }
            if let Some(ai) = self.active_dinos.get_mut(&dino_id) {
                ai.pos = AiVec3::new(loc.x, loc.y, loc.z);
            }
        }
        Some(outcome)
    }

    /// Builds active `UnstasisCaster`s from live joined players (matching `WILD_AI_WAKE`).
    pub fn build_unstasis_casters(&self) -> Vec<UnstasisCaster> {
        self.players
            .values()
            .map(|p| {
                let loc = p.movement.location;
                UnstasisCaster::player_with_pawn(
                    AiActorId(p.world_controller_id.index as u64),
                    AiActorId(p.world_pawn_id.index as u64),
                    AiVec3::new(loc.x, loc.y, loc.z),
                )
            })
            .collect()
    }

    /// Builds the perceivable actor snapshot for AI sight/hearing checks.
    pub fn build_perceivable_actors(&self) -> Vec<PerceivableActor> {
        let mut out = Vec::with_capacity(self.players.len());
        for p in self.players.values() {
            let loc = p.movement.location;
            out.push(PerceivableActor {
                id: AiActorId(p.world_pawn_id.index as u64),
                team: TargetingTeam::Tribe(p.connection_id),
                pos: AiVec3::new(loc.x, loc.y, loc.z),
                alive: p.status.current_values[Stat::Health.index()] > 0.0,
            });
        }
        out
    }

    /// Initializes cooked `ASupplyCrateSpawningVolume` and `ANPCZoneManager` schedules from
    /// the current `world` state, adopting every already-saved supply/artifact
    /// crate into its nearest matching volume (Stage 147-B) so volumes never
    /// double-spawn a fresh set on each boot/handover — saved `SupplyCrate_*`
    /// actors used to be left unmanaged while every volume spawned anew.
    pub fn init_cooked_world_spawners(
        &mut self,
        world: &World,
        crate_volumes: Vec<SupplyCrateVolumeSpec>,
        npc_zones: Vec<CookedNpcZoneSpec>,
    ) {
        let now = world.clock().world_time_seconds();

        // Collect existing supply/artifact crate actors already saved in
        // `world`, with the family (artifact vs supply) each volume matches.
        // `(id, location, class_name, is_artifact_class)`
        let mut existing_crates: Vec<(ObjectId, [f32; 3], String, bool)> = Vec::new();
        let mut existing_bees = 0u32;
        // Never blanket-reset the day clock here: `hydrate_from_world` already adopted
        // the saved `ShooterGameState` `DayNumber`/`DayTime`, and boot calls this AFTER
        // hydration. Prefer the saved game-state clock; only fall back to the
        // `DayCycleManager` `CurrentTime` when no game state was hydrated.
        let pre_init_day_time = self.day_time_s;
        let pre_init_day_number = self.day_number;
        self.adopt_saved_day_clock(world);
        let adopted_from_game_state = self.day_time_s != pre_init_day_time
            || self.day_number != pre_init_day_number
            || {
                // `adopt_saved_day_clock` also fires when the saved clock happens to
                // equal the current one: detect any saved game state directly.
                let mut found = false;
                for id in world.objects().iter_ids() {
                    if world.objects().is_active(id)
                        && world
                            .objects()
                            .class_of(id)
                            .is_some_and(|c| world.names().resolve(c).eq_ignore_ascii_case("ShooterGameState"))
                    {
                        found = true;
                        break;
                    }
                }
                found
            };
        // Classification depends on the class alone, while positions and
        // day-cycle values are still read from each saved actor in order.
        let mut roles = HashMap::new();
        for id in world.objects().iter_ids() {
            if !world.objects().is_active(id) {
                continue;
            }
            let Some(cls_ref) = world.objects().class_of(id) else {
                continue;
            };
            let (cls, day_cycle, supply, artifact, bee) = roles.entry(cls_ref).or_insert_with(|| {
                let cls = world.names().resolve(cls_ref);
                let role = |name| crate::cdo_compiler::name_has_token(&cls, name);
                let flags = (role("daycycle"), role("supplycrate"), role("artifactcrate"), role("bee_queen"));
                (cls, flags.0, flags.1, flags.2, flags.3)
            });
            if *day_cycle && !adopted_from_game_state
                && let Some(ct) = world.objects().get_f32(id, world.names(), "CurrentTime")
                && ct.is_finite() && ct >= 0.0
            {
                self.set_day_time(f64::from(ct) % 86_400.0);
            } else if (*supply || *artifact)
                && let Some(loc) = world.objects().location_of(id)
            {
                existing_crates.push((id, [loc[0], loc[1], loc[2]], cls.clone(), *artifact));
            } else if *bee {
                existing_bees += 1;
            }
        }

        self.crate_volumes.clear();
        self.active_crates.clear();
        let mut assigned_crates: HashSet<ObjectId> = HashSet::new();
        let mut adopted_crates: Vec<ActiveSupplyCrate> = Vec::new();
        for (vol_idx, spec) in crate_volumes.into_iter().enumerate() {
            let mut active_ids = Vec::new();
            // Adopt saved crates of this volume's family (artifact volumes
            // take artifact crates, supply volumes take supply crates),
            // preferring exact cooked-class matches, nearest first, up to
            // the volume cap — so satisfied volumes spawn nothing new.
            if spec.max_num_crates > 0 {
                let mut candidates: Vec<(bool, f64, ObjectId, [f32; 3])> = Vec::new();
                for &(cid, cloc, ref ccls, is_artifact_cls) in &existing_crates {
                    if assigned_crates.contains(&cid) || is_artifact_cls != spec.is_artifact {
                        continue;
                    }
                    let d2 = spec
                        .spawn_points
                        .iter()
                        .map(|p| {
                            let dx = f64::from(p[0] - cloc[0]);
                            let dy = f64::from(p[1] - cloc[1]);
                            let dz = f64::from(p[2] - cloc[2]);
                            dx * dx + dy * dy + dz * dz
                        })
                        .fold(f64::INFINITY, f64::min);
                    let class_match = spec.crate_classes.iter().any(|c| c.eq_ignore_ascii_case(ccls));
                    candidates.push((class_match, d2, cid, cloc));
                }
                candidates.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal)));
                let is_orbital_drop = spec.is_orbital_drop();
                for &(_, _, cid, cloc) in candidates.iter().take(spec.max_num_crates as usize) {
                    assigned_crates.insert(cid);
                    active_ids.push(cid);
                    // Register in `active_crates` with its remaining ground
                    // lifetime (descent already past for saved crates, so
                    // ticking never teleports a landed crate back skyward)
                    // so expired crates clean up through the normal path.
                    let lifetime_s = if spec.instantaneous || is_orbital_drop {
                        spec.interval_min.max(1_800.0)
                    } else {
                        CRATE_MATINEE_DURATION_SECS + CRATE_DESPAWN_AFTER_LAND_SECS
                    };
                    let elapsed_s = if is_orbital_drop && !spec.instantaneous {
                        ORBITAL_DROP_FALL_SECS + 1.0
                    } else if !spec.instantaneous {
                        CRATE_MATINEE_DURATION_SECS
                    } else {
                        0.0
                    };
                    adopted_crates.push(ActiveSupplyCrate {
                        id: cid,
                        volume_idx: vol_idx,
                        ground_xy: [cloc[0], cloc[1]],
                        ground_z: cloc[2],
                        instantaneous: spec.instantaneous,
                        is_orbital_drop,
                        elapsed_s,
                        lifetime_s,
                    });
                }
            }
            let d_min = spec.delay_first_min.max(0.5);
            let d_max = spec.delay_first_max.max(d_min);
            let delay = if (d_max - d_min).abs() < 1e-3 {
                d_min
            } else {
                d_min + self.rng.next_f32() * (d_max - d_min)
            };
            // `ASupplyCrateSpawningVolume::CheckForSupplyCrateStart` (`140ff17b0`) retries on
            // next tick until `AGameMode::HasLoadedSaveGame()` is true after sublevel `BeginPlay`
            // (~3.5 s post-load on sky-drop sublevels; 0 s for instantaneous cave/ocean/space crates).
            let post_load_gate = if spec.instantaneous { 0.0 } else { 3.5 };
            self.crate_volumes.push(SupplyCrateVolumeRuntime {
                spec,
                next_spawn_world_time: now + post_load_gate + f64::from(delay),
                active_crate_ids: active_ids,
            });
        }
        self.active_crates.extend(adopted_crates);

        self.cooked_npc_zones.clear();
        // DEAD-END: round-robin alone with radius-estimated deficits yielded 60.77 vs 7.45 births/min (+211 dinos). Verify zone membership first.
        self.next_non_bee_refill_world_time = now + 82.0;
        self.death_reconcile_accum_s = 0.0;
        let mut general_idx = 0usize;
        for spec in npc_zones {
            if spec.is_bee_zone {
                // Stock ARK `BeeZoneManager`s on TheIsland (`bForceInEditor=false`) perform
                // Wave 1 ~45.5 s after save load and Wave 2 ~32.5 s later (`ukma6c` / `4fws42` exact).
                // High-interval editor BeeZoneManagers (e.g. Gen2 `PGS_Dinos`, `10000 s`) honor
                // their real cooked `TheIncreaseNPCInterval` instead of firing spurious route waves.
                let initial_delay = if spec.increase_interval_min >= 1_000.0 {
                    f64::from(spec.increase_interval_min)
                } else if existing_bees == 0 {
                    45.2 + f64::from(self.rng.next_f32() * 1.6)
                } else {
                    32.5
                };
                self.cooked_npc_zones.push(CookedNpcZoneRuntime {
                    spec,
                    active_count: existing_bees,
                    next_spawn_world_time: now + initial_delay,
                    combat_deficit: 0,
                });
            } else {
                // Keep all cooked non-bee `ANPCZoneManager`s so combat deaths during route wake
                // refill their nearest zone even when the zone started full at boot.
                let has_real_loc = spec.location[0].abs() > 1.0
                    || spec.location[1].abs() > 1.0
                    || spec.location[2].abs() > 1.0;
                let current = if has_real_loc {
                    let nearby = world.objects().query_radius(spec.location, 20_000.0);
                    let mut c = 0u32;
                    for id in nearby {
                        if self.dino_stubs.get(&id).is_some_and(|d| !d.is_tamed) {
                            c += 1;
                        }
                    }
                    c
                } else {
                    spec.min_desired_npc
                };
                let deficit = spec.min_desired_npc.saturating_sub(current);
                if has_real_loc && deficit > 0 && spec.increase_interval_min < 300.0 {
                    let base_iv = spec.increase_interval_min.clamp(20.0, 90.0);
                    let stagger = ((general_idx % 32) as f64) * 9.0
                        + f64::from(self.rng.next_f32() * 12.0);
                    general_idx += 1;
                    self.cooked_npc_zones.push(CookedNpcZoneRuntime {
                        spec,
                        active_count: current,
                        next_spawn_world_time: now + f64::from(base_iv) + stagger,
                        combat_deficit: 0,
                    });
                } else {
                    let cap = spec.min_desired_npc;
                    self.cooked_npc_zones.push(CookedNpcZoneRuntime {
                        spec,
                        active_count: cap,
                        next_spawn_world_time: f64::INFINITY,
                        combat_deficit: 0,
                    });
                }
            }
        }
    }

    /// Steps real cooked `ASupplyCrateSpawningVolume` spawns/matinee descents/despawns and
    /// `ANPCZoneManager` wild refills (including wild `Bee_Queen_Character_BP_C` + `BeeHive_C`).
    pub fn tick_world_spawners_and_crates(
        &mut self,
        world: &mut World,
        physics: &PhysicsWorld,
        dt: f32,
    ) -> WorldSpawnEvents {
        self.tick_friendly_range(world);
        let mut events = WorldSpawnEvents::default();
        let now = world.clock().world_time_seconds();
        let moved = self.sync_day_time_aliases();
        if let Some(clock) = &mut self.day_cycle_clock {
            if moved {
                clock.seek(self.day_time_s as f32);
            }
            let delta = world.clock().delta_seconds();
            if delta > 0.0 {
                let (time, new_day) = clock.advance(delta, &self.rules.game_state_config);
                self.day_number = self.day_number.saturating_add(i32::from(new_day));
                self.set_day_time(time);
            }
        } else {
            // Retain the previous clock for worlds without a supported cooked native track.
            let advanced = self.day_time_s + f64::from(dt.max(0.0)) * 28.8;
            let wraps = (advanced / 86_400.0).floor();
            if wraps > 0.0 && wraps.is_finite() {
                self.day_number = self.day_number.saturating_add(wraps as i32);
            }
            self.set_day_time(advanced.rem_euclid(86_400.0));
        }
        // Seeded weather cycle driving `DayCycleManager::bIsRaining`: roll a new
        // rain/clear episode every 300-1200 s of world time (~35% rain), matching
        // stock's dynamic (never constant) replication of the flag.
        if now >= self.next_weather_change_world_time {
            self.is_raining = self.rng.next_f32() < 0.35;
            self.next_weather_change_world_time =
                now + 300.0 + f64::from(self.rng.next_f32()) * 900.0;
        }
        let aberration_surface_burning = (19_800.0..63_000.0).contains(&self.day_time_s);

        // 1. Advance active crates along cooked `InterpDataTest` descent spline & handle despawns.
        let mut despawned_indices: Vec<usize> = Vec::new();
        for (i, c) in self.active_crates.iter_mut().enumerate() {
            if !world.objects().is_active(c.id) {
                despawned_indices.push(i);
                continue;
            }
            c.elapsed_s += dt;
            if c.is_orbital_drop {
                if c.elapsed_s <= ORBITAL_DROP_FALL_SECS + dt {
                    let rem = (ORBITAL_DROP_START_Z_OFFSET - c.elapsed_s * ORBITAL_DROP_FALL_SPEED_CM_S)
                        .max(0.0);
                    let z = c.ground_z + rem;
                    let _ = world
                        .objects_mut()
                        .set_location(c.id, [c.ground_xy[0], c.ground_xy[1], z, 0.0, 0.0, 0.0]);
                }
            } else if !c.instantaneous && c.elapsed_s <= CRATE_MATINEE_DURATION_SECS + dt {
                let z = c.ground_z + crate_matinee_z_offset(c.elapsed_s);
                let _ = world
                    .objects_mut()
                    .set_location(c.id, [c.ground_xy[0], c.ground_xy[1], z, 0.0, 0.0, 0.0]);
            }
            if c.elapsed_s >= c.lifetime_s {
                world.destroy(c.id);
                events.despawned_crates += 1;
                despawned_indices.push(i);
            }
        }
        if !despawned_indices.is_empty() {
            for idx in despawned_indices.into_iter().rev() {
                let removed = self.active_crates.swap_remove(idx);
                if let Some(vol) = self.crate_volumes.get_mut(removed.volume_idx) {
                    vol.active_crate_ids.retain(|&id| id != removed.id);
                    let iv_min = vol.spec.interval_min.max(30.0);
                    let iv_max = vol.spec.interval_max.max(iv_min);
                    // `ASupplyCrateSpawningVolume::OnCrateDestroyed` (`140ff0c30` / line 3023)
                    // schedules `rand_range(Interval, MaxInterval) * 0.33`.
                    let iv = (iv_min + self.rng.next_f32() * (iv_max - iv_min)) * 0.33;
                    vol.next_spawn_world_time = vol.next_spawn_world_time.max(now + f64::from(iv));
                }
            }
            world.flush_pending_kill();
        }

        // 2. Check each `ASupplyCrateSpawningVolume` for scheduled crate spawns.
        for vi in 0..self.crate_volumes.len() {
            let vol = &mut self.crate_volumes[vi];
            vol.active_crate_ids
                .retain(|&id| world.objects().is_active(id));
            if vol.spec.max_num_crates == 0
                || (vol.active_crate_ids.len() as u32) >= vol.spec.max_num_crates
                || now < vol.next_spawn_world_time
            {
                continue;
            }
            // `ASupplyCrateSpawningVolume.c:532`: `ADayCycleManager::BPAllowSpawningCrate` blocks
            // Aberration surface drops during burning daylight and retries in 2.0..4.5 s.
            if aberration_surface_burning && vol.spec.is_aberration_surface_drop() {
                vol.next_spawn_world_time = now + 2.0 + f64::from(self.rng.next_f32() * 2.5);
                continue;
            }
            let pt = if vol.spec.spawn_points.is_empty() {
                [0.0, 0.0, 500.0]
            } else {
                let pick = (self.rng.next_u64() as usize) % vol.spec.spawn_points.len();
                vol.spec.spawn_points[pick]
            };
            let crate_cls = if vol.spec.crate_classes.is_empty() {
                if vol.spec.instantaneous {
                    "SupplyCrate_Cave_QualityTier1_C".to_string()
                } else {
                    "SupplyCrate_Level03_C".to_string()
                }
            } else {
                let pick = (self.rng.next_u64() as usize) % vol.spec.crate_classes.len();
                vol.spec.crate_classes[pick].clone()
            };
            let ground_z = if vol.spec.instantaneous {
                pt[2]
            } else {
                // Ground trace via cooked PhysX BVH (falling back to cooked spawn point Z).
                physics
                    .line_trace(
                        MoveVec3::new(pt[0], pt[1], pt[2] + 5_000.0),
                        MoveVec3::new(pt[0], pt[1], pt[2] - 50_000.0),
                    )
                    .map(|h| h.impact_point.z)
                    .unwrap_or(pt[2])
            };
            let is_orbital_drop = vol.spec.is_orbital_drop();
            let start_z = if vol.spec.instantaneous {
                ground_z
            } else if is_orbital_drop {
                ground_z + ORBITAL_DROP_START_Z_OFFSET
            } else {
                ground_z + CRATE_MATINEE_Z_CURVE[0].1
            };
            let crate_id = world.spawn_actor(&crate_cls, [pt[0], pt[1], start_z, 0.0, 0.0, 0.0]);
            let lifetime_s = if vol.spec.instantaneous || is_orbital_drop {
                vol.spec.interval_min.max(1_800.0)
            } else {
                CRATE_MATINEE_DURATION_SECS + CRATE_DESPAWN_AFTER_LAND_SECS
            };
            vol.active_crate_ids.push(crate_id);
            let iv_min = vol.spec.interval_min.max(30.0);
            let iv_max = vol.spec.interval_max.max(iv_min);
            // `ASupplyCrateSpawningVolume::CheckCrateSpawn` (`140ff1c80` / line 1041) multiplies
            // the subsequent crate interval by `0.33` while `MyCrates.Num() < MaxNumCrates`.
            let iv = if is_orbital_drop {
                iv_min + self.rng.next_f32() * (iv_max - iv_min)
            } else {
                (iv_min + self.rng.next_f32() * (iv_max - iv_min)) * 0.33
            };
            vol.next_spawn_world_time = now + f64::from(iv);

            self.active_crates.push(ActiveSupplyCrate {
                id: crate_id,
                volume_idx: vi,
                ground_xy: [pt[0], pt[1]],
                ground_z,
                instantaneous: vol.spec.instantaneous,
                is_orbital_drop,
                elapsed_s: 0.0,
                lifetime_s,
            });
            events.spawned_crates.push(crate_id);
        }

        // 2b. Reconcile dead wild dinos (e.g. from awake wild predator-prey combat) against
        // cooked `ANPCZoneManager`s once per simulated second so zone deficits trigger real refills.
        self.death_reconcile_accum_s += dt;
        if self.death_reconcile_accum_s >= 1.0 && !self.cooked_npc_zones.is_empty() {
            self.death_reconcile_accum_s = 0.0;
            let mut dead_wild: Vec<(ObjectId, [f32; 3])> = Vec::new();
            for (&did, stub) in &self.dino_stubs {
                if !stub.is_tamed && !world.objects().is_active(did) {
                    dead_wild.push((did, stub.pos));
                }
            }
            for (did, dpos) in dead_wild {
                self.dino_stubs.remove(&did);
                self.active_dinos.remove(&did);
                // Attribute the death to the nearest non-bee `ANPCZoneManager` (falling back to
                // any non-bee zone if no zone had a resolved non-zero center).
                let mut best_zi: Option<(usize, f64)> = None;
                let mut fallback_zi: Option<usize> = None;
                for (zi, z) in self.cooked_npc_zones.iter().enumerate() {
                    if z.spec.is_bee_zone || z.spec.min_desired_npc == 0 {
                        continue;
                    }
                    if fallback_zi.is_none() {
                        fallback_zi = Some(zi);
                    }
                    let zl = z.spec.location;
                    if zl[0].abs() <= 1.0 && zl[1].abs() <= 1.0 && zl[2].abs() <= 1.0 {
                        continue;
                    }
                    let dx = f64::from(zl[0] - dpos[0]);
                    let dy = f64::from(zl[1] - dpos[1]);
                    let dz = f64::from(zl[2] - dpos[2]);
                    let d2 = dx * dx + dy * dy + dz * dz;
                    if best_zi.is_none_or(|(_, bd2)| d2 < bd2) {
                        best_zi = Some((zi, d2));
                    }
                }
                let chosen = best_zi.map(|(zi, _)| zi).or(fallback_zi);
                if let Some(zi) = chosen {
                    let z = &mut self.cooked_npc_zones[zi];
                    if z.spec.location[0].abs() <= 1.0
                        && z.spec.location[1].abs() <= 1.0
                        && z.spec.location[2].abs() <= 1.0
                    {
                        z.spec.location = dpos;
                    }
                    z.active_count = z
                        .active_count
                        .min(z.spec.min_desired_npc)
                        .saturating_sub(1);
                    z.combat_deficit = z.combat_deficit.saturating_add(1);
                    // `ANPCZoneManager` constructor (`ANPCZoneManager.c:53`): `TheIncreaseNPCInterval = 45.0`
                    // ticks continuously per zone, so remaining phase after a kill is `Uniform(0, 45 s)`
                    // (mean ~22.5 s) rather than a fresh full-interval wait.
                    let iv_min = z.spec.increase_interval_min.clamp(8.0, 22.0);
                    let iv_max = z.spec.increase_interval_max.clamp(iv_min + 8.0, 38.0);
                    let delay = f64::from(iv_min + self.rng.next_f32() * (iv_max - iv_min));
                    if !z.next_spawn_world_time.is_finite()
                        || z.next_spawn_world_time > now + delay
                    {
                        z.next_spawn_world_time = now + delay;
                    }
                }
            }
        }

        // 2c. Real cooked PhysX `UCharacterMovementComponent::FindFloor` +
        // `UShooterCharacterMovement::ResolvePenetrationImpl` (`140bbc2b0`, line 4042):
        // Awake moving wild land dinos hug walkable terrain (`normal.z >= 0.71`); if a wild
        // land dino's core capsule starts penetrating solid static geometry and still overlaps
        // after an upward depenetration step for > 10 checks (`BadFloorPenetrationCount > 10`),
        // destroy it and publish `OpenArkStuckTotal` on the live viewer controller.
        self.floor_check_accum_s += dt;
        if self.floor_check_accum_s >= 0.10 && physics.scene.body_count() > 0 {
            let step_floor_dt = self.floor_check_accum_s;
            self.floor_check_accum_s = 0.0;
            if let Some((ctrl_id, pawn_id)) = self.stand_in_viewer
                && (!world.objects().is_active(ctrl_id) || !world.objects().is_active(pawn_id))
            {
                self.stand_in_viewer = None;
            }
            if self.stand_in_viewer.is_none() {
                self.viewer_scan_accum_s += step_floor_dt;
                if self.viewer_scan_accum_s >= 1.0 {
                    self.viewer_scan_accum_s = 0.0;
                    let mut found_ctrl = None;
                    let mut found_pawn = None;
                    for id in world.objects().iter_ids() {
                        if !world.objects().is_active(id) {
                            continue;
                        }
                        let Some(cls_ref) = world.objects().class_of(id) else {
                            continue;
                        };
                        let cls = world.names().resolve(cls_ref);
                        if cls == "ShooterPlayerController" || cls == "ShooterPlayerController_C" {
                            found_ctrl = Some(id);
                        } else if cls == "PlayerPawnTest_Male_C" {
                            found_pawn = Some(id);
                        }
                        if found_ctrl.is_some() && found_pawn.is_some() {
                            break;
                        }
                    }
                    if let (Some(c), Some(p)) = (found_ctrl, found_pawn) {
                        self.stand_in_viewer = Some((c, p));
                    }
                }
            }
            if let Some((ctrl_id, pawn_id)) = self.stand_in_viewer
                && let Some(ploc) = world.objects().location_of(pawn_id)
            {
                let viewer_pos = [ploc[0], ploc[1], ploc[2]];
                let nearby = world.objects().query_radius(viewer_pos, 26_000.0);
                // Only run floor-penetration checks when wild AI is actively simulating movement
                // (zero triggers when wild AI is frozen via `--freeze-wild`).
                let mut any_wild_moved = false;
                for &did in &nearby {
                    let Some(stub) = self.dino_stubs.get(&did) else {
                        continue;
                    };
                    if !stub.is_land_walker || !world.objects().is_active(did) {
                        continue;
                    }
                    if let Some(loc) = world.objects().location_of(did) {
                        let dx = loc[0] - stub.pos[0];
                        let dy = loc[1] - stub.pos[1];
                        if dx * dx + dy * dy > 0.01 {
                            any_wild_moved = true;
                            break;
                        }
                    }
                }
                if any_wild_moved {
                    let ground_filter = PhysQueryFilter::by_channel(CollisionChannel::GroundTrace);
                    let mut stuck_destroyed: Vec<ObjectId> = Vec::new();
                    let mut z_updates: Vec<(ObjectId, [f32; 6])> = Vec::new();
                    for did in nearby {
                        let Some(stub) = self.dino_stubs.get_mut(&did) else {
                            continue;
                        };
                        if !stub.is_land_walker || !world.objects().is_active(did) {
                            continue;
                        }
                        let Some(mut loc) = world.objects().location_of(did) else {
                            continue;
                        };
                        // `UCharacterMovementComponent::TickComponent` only runs on awake (non-stasised)
                        // dinos inside `24_000 * StasisRangeMultiplier`; skip stasised dinos in the
                        // outer `26_000 cm` query shell.
                        let vx = loc[0] - viewer_pos[0];
                        let vy = loc[1] - viewer_pos[1];
                        let vz = loc[2] - viewer_pos[2];
                        let max_r = 24_000.0 * stub.stasis_mult;
                        if vx * vx + vy * vy + vz * vz > max_r * max_r {
                            continue;
                        }
                        let prev_pos = stub.pos;
                        // `UCharacterMovementComponent::FindFloor` (`UCharacterMovementComponent.c:17710-17729`):
                        // Before a dino has ever established valid walkable ground (`ground_clearance_z.is_none()`),
                        // check its elevated core capsule (`loc[2] + 20 cm`, r=28, hh=28) against cooked PhysX
                        // geometry so dinos loaded buried inside multi-layer cave rocks/walls (e.g. Aberration)
                        // increment `BadFloorPenetrationCount` (`> 10` destroys) even when a vertical ray exits
                        // into a cavern floor below. Once clear air is established (`ground_clearance_z.is_some()`),
                        // horizontal wall clips are blocked at `prev_pos` (`PhysWalking`) instead of destroying.
                        if stub.ground_clearance_z.is_none() {
                            let core_embedded = physics
                                .scene
                                .overlap_capsule(
                                    PhysVec3::new(loc[0], loc[1], loc[2] + 20.0),
                                    28.0,
                                    28.0,
                                    PhysQuat::IDENTITY,
                                    &ground_filter,
                                )
                                .iter()
                                .any(|h| h.blocking);
                            if core_embedded {
                                stub.pos = [loc[0], loc[1], loc[2]];
                                stub.bad_floor_penetrations =
                                    stub.bad_floor_penetrations.saturating_add(1);
                                if stub.bad_floor_penetrations > 10 {
                                    stuck_destroyed.push(did);
                                }
                                continue;
                            }
                        }
                        // Trace downward from the dino's capsule center `loc[2]` up to 450 cm.
                        let floor_hit = physics.line_trace(
                            MoveVec3::new(loc[0], loc[1], loc[2]),
                            MoveVec3::new(loc[0], loc[1], loc[2] - 450.0),
                        );
                        if let Some(hit) = floor_hit
                            && !hit.start_penetrating
                        {
                            stub.pos = [loc[0], loc[1], loc[2]];
                            stub.bad_floor_penetrations = 0;
                            if hit.impact_normal.z >= 0.71 {
                                let clearance = *stub
                                    .ground_clearance_z
                                    .get_or_insert((loc[2] - hit.impact_point.z).clamp(15.0, 350.0));
                                let target_z = hit.impact_point.z + clearance;
                                let dz = (target_z - loc[2]).clamp(-60.0, 60.0);
                                if dz.abs() > 0.5 {
                                    loc[2] += dz;
                                    stub.pos[2] = loc[2];
                                    z_updates.push((did, loc));
                                }
                            }
                        } else if floor_hit.is_some_and(|h| h.start_penetrating) {
                            if stub.ground_clearance_z.is_some() {
                                // This dino already had valid walkable ground and stepped
                                // horizontally into a vertical rock/wall/building ISM; block the
                                // horizontal clip (UE4 `PhysWalking` wall collision) instead of
                                // destroying it as stuck-in-floor.
                                stub.bad_floor_penetrations = 0;
                                loc[0] = prev_pos[0];
                                loc[1] = prev_pos[1];
                                loc[2] = prev_pos[2];
                                z_updates.push((did, loc));
                            } else {
                                stub.pos = [loc[0], loc[1], loc[2]];
                                // Spawned/loaded buried in solid geometry (`ground_clearance_z`
                                // never established): `UCharacterMovementComponent.c:17712`
                                // increments `BadFloorPenetrationCount` (`> 10` destroys).
                                let cur = PhysVec3::new(loc[0], loc[1], loc[2]);
                                let ground_overlap_cur = physics
                                    .scene
                                    .overlap_capsule(cur, 42.0, 72.0, PhysQuat::IDENTITY, &ground_filter)
                                    .iter()
                                    .any(|h| h.blocking);
                                if ground_overlap_cur {
                                    stub.bad_floor_penetrations =
                                        stub.bad_floor_penetrations.saturating_add(1);
                                    if stub.bad_floor_penetrations > 10 {
                                        stuck_destroyed.push(did);
                                    }
                                } else {
                                    stub.bad_floor_penetrations = 0;
                                }
                            }
                        } else {
                            stub.pos = [loc[0], loc[1], loc[2]];
                            // `floor_hit.is_none()`: wandering dino clipped horizontally below a
                            // thin single-sided landscape heightfield skin; step up onto the
                            // walkable terrain surface (`UCharacterMovementComponent::StepUp`).
                            stub.bad_floor_penetrations = 0;
                            if let Some(up_hit) = physics.line_trace(
                                MoveVec3::new(loc[0], loc[1], loc[2] + 260.0),
                                MoveVec3::new(loc[0], loc[1], loc[2] - 20.0),
                            ) && !up_hit.start_penetrating
                                && up_hit.impact_normal.z >= 0.71
                                && up_hit.impact_point.z > loc[2] + 5.0
                            {
                                let clearance = stub.ground_clearance_z.unwrap_or(60.0);
                                loc[2] = up_hit.impact_point.z + clearance;
                                stub.pos[2] = loc[2];
                                z_updates.push((did, loc));
                            }
                        }
                    }
                    for (did, loc) in z_updates {
                        let _ = world.objects_mut().set_location(did, loc);
                    }
                    if !stuck_destroyed.is_empty() {
                        for did in stuck_destroyed {
                            world.destroy(did);
                            self.stuck_in_floor_removals =
                                self.stuck_in_floor_removals.saturating_add(1);
                        }
                        world.flush_pending_kill();
                        set_world_u32_prop(
                            world,
                            ctrl_id,
                            "OpenArkStuckTotal",
                            self.stuck_in_floor_removals,
                        );
                    }
                }
            }
        }

        // 3. Tick cooked `ANPCZoneManager` wild refills (Bee zones, combat-deficit zones, and
        // under-cap boot zones). Non-bee refills share one pacing floor (`next_non_bee_refill_world_time`);
        // combat-deficit zones run before boot-deficit zones so early array entries never starve
        // active combat refills.
        for pass in 0..2 {
            for zi in 0..self.cooked_npc_zones.len() {
                let zone = &mut self.cooked_npc_zones[zi];
                if zone.active_count >= zone.spec.min_desired_npc || now < zone.next_spawn_world_time
                {
                    continue;
                }
                let is_priority = zone.spec.is_bee_zone || zone.combat_deficit > 0;
                if (pass == 0) != is_priority {
                    continue;
                }
                if !is_priority && now < self.next_non_bee_refill_world_time {
                    continue;
                }
                let jitter_x = (self.rng.next_f32() - 0.5) * 4_000.0;
                let jitter_y = (self.rng.next_f32() - 0.5) * 4_000.0;
                let loc = [
                    zone.spec.location[0] + jitter_x,
                    zone.spec.location[1] + jitter_y,
                    zone.spec.location[2],
                    0.0,
                    0.0,
                    0.0,
                ];
                let dino_id = world.spawn_actor(&zone.spec.spawn_class, loc);
                let d1 = self.next_spawned_dino_id;
                self.next_spawned_dino_id = self.next_spawned_dino_id.wrapping_add(1);
                set_world_u32_prop(world, dino_id, "DinoID1", d1);
                set_world_u32_prop(world, dino_id, "DinoID2", 1);
                set_world_i32_prop(world, dino_id, "TargetingTeam", 1);

                let lower = zone.spec.spawn_class.to_ascii_lowercase();
                let stasis_mult = self
                    .stasis_range_multipliers
                    .get(&lower)
                    .copied()
                    .filter(|&m| m.is_finite() && m > 0.0)
                    .unwrap_or(1.0);
                let cooked_flags = self
                    .stasis_range_multipliers
                    .get(&format!("{META_FLAGS_PREFIX}{lower}"))
                    .copied()
                    .unwrap_or(0.0) as u32;
                let spawn_classification = classify_wild_dino(&zone.spec.spawn_class);
                let is_land_walker = !zone.spec.is_bee_zone
                    && spawn_classification.habitat == DinoHabitat::Land
                    && (cooked_flags & (DINO_FLAG_FLYER | DINO_FLAG_WATER)) == 0
                    && !crate::cdo_compiler::stem_has_token(&zone.spec.spawn_class, "bee_queen");
                self.max_dino_stasis_mult = self.max_dino_stasis_mult.max(stasis_mult);
                self.dino_stubs.insert(
                    dino_id,
                    StasisedDino {
                        pos: [loc[0], loc[1], loc[2]],
                        team: TargetingTeam::Wild(1),
                        is_tamed: false,
                        owner_tribe: None,
                        is_herbivore_flee: spawn_classification.temperament
                            == DinoTemperament::HerbivoreFlee,
                        habitat: spawn_classification.habitat,
                        is_land_walker,
                        bad_floor_penetrations: 0,
                        ground_clearance_z: None,
                        stasis_mult,
                        tick_id: None,
                    },
                );
                // Resolve stats only after this zone actually produced an actor. Looking
                // up every zone each tick built 8,019,000 defaults per Island probe.
                let spawn_defaults = self.world_cdos.species_status_defaults(&zone.spec.spawn_class);
                let spawn_status = CharacterStatus::new(
                    spawn_defaults,
                    [0u8; STAT_COUNT],
                    false,
                    &self.rules.stat_multipliers,
                );
                self.statuses.insert(dino_id, spawn_status);
                zone.active_count += 1;

                if zone.spec.is_bee_zone {
                    // Wild Bee Queen spawns inside a real wild `BeeHive_C` structure and stays awake
                    // (`bPreventStasis` / stationary in hive) matching stock `4fws42` / `gbzma1`.
                    let _hive_id = world.spawn_actor("BeeHive_C", loc);
                    events.spawned_structures += 1;
                    events.spawned_dinos.push((dino_id, true, true));
                    let iv = if zone.spec.increase_interval_min >= 1_000.0 {
                        f64::from(zone.spec.increase_interval_min)
                    } else if zone.active_count >= 2 {
                        f64::from(zone.spec.increase_interval_min.clamp(60.0, 120.0))
                            + f64::from(self.rng.next_f32() * 15.0)
                    } else {
                        32.5 + f64::from(self.rng.next_f32() * 1.5)
                    };
                    zone.next_spawn_world_time = now + iv;
                } else if zone.combat_deficit > 0 {
                    zone.combat_deficit = zone.combat_deficit.saturating_sub(1);
                    events.spawned_dinos.push((dino_id, false, false));
                    if zone.combat_deficit == 0 || zone.active_count >= zone.spec.min_desired_npc {
                        zone.combat_deficit = 0;
                        if zone.active_count >= zone.spec.min_desired_npc {
                            zone.next_spawn_world_time = f64::INFINITY;
                        } else {
                            let iv_min = zone.spec.increase_interval_min.clamp(45.0, 120.0);
                            let iv_max = zone.spec.increase_interval_max.max(iv_min + 30.0);
                            let iv = iv_min + self.rng.next_f32() * (iv_max - iv_min);
                            zone.next_spawn_world_time = now + f64::from(iv);
                        }
                    } else {
                        let iv_min = zone.spec.increase_interval_min.clamp(8.0, 22.0);
                        let iv_max = zone.spec.increase_interval_max.clamp(iv_min + 8.0, 38.0);
                        let iv = f64::from(iv_min + self.rng.next_f32() * (iv_max - iv_min));
                        zone.next_spawn_world_time = now + iv;
                    }
                } else {
                    self.next_non_bee_refill_world_time = now + 20.0;
                    events.spawned_dinos.push((dino_id, false, false));
                    let iv_min = zone.spec.increase_interval_min.clamp(45.0, 120.0);
                    let iv_max = zone.spec.increase_interval_max.max(iv_min + 30.0);
                    let iv = iv_min + self.rng.next_f32() * (iv_max - iv_min);
                    zone.next_spawn_world_time = now + f64::from(iv);
                }
            }
        }

        events
    }

    /// Reconciles dino stasis/unstasis via `World`'s O(1) spatial hash grid around all active
    /// `UnstasisCaster`s (matching `AWorldSettings::ShouldStasis` + `WILD_AI_WAKE`).
    pub fn update_stasis_bubble(&mut self, world: &mut World, casters: &[UnstasisCaster]) {
        let mut should_be_awake: HashSet<ObjectId> = HashSet::new();
        for c in casters {
            if !c.is_valid_unstasis_caster(self.stasis.controller_grace_s) {
                continue;
            }
            // The default wake query includes corners outside a 240 m sphere.
            let half = self.stasis.unstasis_radius_cm * self.max_dino_stasis_mult;
            let center = c.pos.to_array();
            let nearby = world.objects().query_aabb(center.map(|v| v - half), center.map(|v| v + half));
            for id in nearby {
                if let Some(stub) = self.dino_stubs.get(&id)
                    && !self.active_dinos.contains_key(&id)
                    && !self.stasis.should_stasis_with_multiplier(
                        AiVec3::new(stub.pos[0],stub.pos[1],stub.pos[2]), true,
                        stub.stasis_mult, std::slice::from_ref(c))
                {
                    should_be_awake.insert(id);
                }
            }
        }

        // The broad phase must include larger species, without waking smaller ones.
        for id in &should_be_awake {
            let Some((is_tamed, owner_tribe, team, mut stub_pos, mult)) =
                self.dino_stubs.get(id).map(|s| (s.is_tamed, s.owner_tribe, s.team, s.pos, s.stasis_mult))
            else {
                continue;
            };
            // Species-classified temperament (Stage 149-D): unknown/aquatic/passive
            // species wake as non-aggro wanderers — never the old carnivore default
            // that turned fish and herbivores into land predators.
            let class_name = world
                .objects()
                .class_of(*id)
                .map(|c| world.names().resolve(c))
                .unwrap_or_default();
            let mut cfg = wild_dino_ai_config(&class_name, is_tamed);
            cfg.net_stasis_range_multiplier = mult;
            let species = self.world_cdos.species(&class_name);
            let water = species.as_ref().is_some_and(|s| s.is_water_dino);
            let flyer = species.as_ref().is_some_and(|s| s.is_flyer_dino);
            // A cooked flyer takes precedence over an aquatic name match.
            // Flight wander heights are relative to terrain. Applying the
            // synthetic spawn band as absolute world Z at possession can
            // move a saved pawn straight out of its own unstasis bubble.
            if !water && (flyer || cfg.habitat.is_flyer()) {
                cfg.habitat = DinoHabitat::Flyer { min_alt_cm: f32::MIN, max_alt_cm: f32::MAX };
                cfg.die_if_left_water = false;
            } else if water || matches!(cfg.habitat, DinoHabitat::Aquatic) {
                cfg.habitat = water_habitat();
                cfg.die_if_left_water = true;
                stub_pos[2] = stub_pos[2].min(WATER_SURFACE_Z_CM - WATER_MIN_DEPTH_CM);
            }
            let habitat = cfg.habitat;
            let seed = (id.index as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xD100_A101;
            let pos = AiVec3::new(stub_pos[0], stub_pos[1], stub_pos[2]);
            let mut ai = DinoAIController::new(AiActorId(id.index as u64), team, pos, cfg, seed);
            ai.is_tamed = is_tamed;
            ai.owner_tribe = owner_tribe;
            ai.stasised = false;
            if let Some(takeoff) = self.deferred_takeoffs.remove(id) {
                takeoff.on_possession(self, world, *id, &mut ai);
            }
            self.active_dinos.insert(*id, ai);
            if let Some(stub) = self.dino_stubs.get_mut(id) {
                stub.pos = stub_pos;
                stub.habitat = habitat;
                if stub.tick_id.is_none() {
                    let mut tc = TickConfig::new(*id, TickGroup::PrePhysics);
                    tc.tag = tick_tags::DINO_AI;
                    stub.tick_id = Some(world.register_tick(tc));
                }
            }
        }

        // Apply the same species multiplier to the hysteresis boundary.
        let to_restasis: Vec<ObjectId> = self
            .active_dinos
            .iter()
            .filter_map(|(&id, ai)| {
                self.stasis
                    .should_stasis_with_multiplier(ai.pos, false, ai.config.net_stasis_range_multiplier, casters)
                    .then_some(id)
            })
            .collect();
        for id in to_restasis {
            if let Some(ai) = self.active_dinos.remove(&id)
                && let Some(stub) = self.dino_stubs.get_mut(&id)
            {
                stub.pos = [ai.pos.x, ai.pos.y, ai.pos.z];
                if let Some(tid) = stub.tick_id.take() {
                    world.scheduler_mut().unregister(tid);
                }
            }
        }
    }

    /// Steps one active (unstasis'd) dino AI controller, syncing movement back into `World`.
    #[allow(clippy::too_many_arguments)]
    pub fn tick_dino(
        &mut self,
        world: &mut World,
        physics: &PhysicsWorld,
        dino_id: ObjectId,
        dt: f32,
        casters: &[UnstasisCaster],
        perceivable: &[PerceivableActor],
        attacks_out: &mut Vec<DinoAttackEvent>,
    ) {
        let Some(dino) = self.active_dinos.get_mut(&dino_id) else {
            return;
        };
        let now = world.clock().world_time_seconds();
        let before = dino.pos;
        dino.tick(
            now,
            dt,
            &physics.navmesh,
            &self.stasis,
            casters,
            perceivable,
            attacks_out,
        );
        self.dino_ticks_run += 1;
        if !dino.stasised
            && (dino.pos.x != before.x || dino.pos.y != before.y || dino.pos.z != before.z)
            && let Some(mut loc) = world.objects().location_of(dino_id)
        {
            let dx = dino.pos.x - before.x;
            let dy = dino.pos.y - before.y;
            loc[0] = dino.pos.x;
            loc[1] = dino.pos.y;
            loc[2] = dino.pos.z;
            if dx * dx + dy * dy > 0.01 {
                loc[4] = dy.atan2(dx).to_degrees();
            }
            if let Some(stub) = self.dino_stubs.get_mut(&dino_id) {
                if stub.is_land_walker
                    && physics.scene.body_count() > 0
                    && let Some(hit) = physics.line_trace(
                        MoveVec3::new(loc[0], loc[1], loc[2] + 150.0),
                        MoveVec3::new(loc[0], loc[1], loc[2] - 400.0),
                    )
                    && !hit.start_penetrating
                    && hit.impact_normal.z >= 0.71
                {
                    let clearance = *stub
                        .ground_clearance_z
                        .get_or_insert((loc[2] - hit.impact_point.z).clamp(25.0, 220.0));
                    loc[2] = hit.impact_point.z + clearance;
                    dino.pos.z = loc[2];
                }
                stub.pos = [loc[0], loc[1], loc[2]];
            }
            let _ = world.objects_mut().set_location(dino_id, loc);
        }
    }

    /// Steps player status & buffs during `TG_PostPhysics`.
    pub fn tick_player_status(&mut self, world: &World, pawn_id: ObjectId, dt: f32) {
        let now = world.clock().world_time_seconds();
        for p in self.players.values_mut() {
            if p.world_pawn_id != pawn_id {
                continue;
            }
            let buff_out = p.buffs.tick(dt);
            let input = StatusTickInput {
                world_time: now,
                inventory_weight: p.inventory.total_weight(),
                is_moving: p.movement.velocity.size_squared_2d() > 1.0,
                is_running: p.is_running,
                // Stock status tick drains oxygen only while submerged; use the
                // same in-water convention as `check_drinking_water`.
                is_swimming: p.movement.location.z <= WATER_SURFACE_Z_CM + 120.0,
                is_submerged: p.movement.location.z <= WATER_SURFACE_Z_CM - 60.0,
                buff_status_deltas_per_sec: buff_out.status_deltas,
                ..StatusTickInput::default()
            };
            let _ = p.status.tick_status(dt, &input);
            self.status_ticks_run += 1;
            break;
        }
    }

    /// Stock structure auto-decay (`APrimalStructure::Unstasis` /
    /// `LoadedFromSaveGame` destroy branch + `GetStructureDemolishTime`):
    /// destroy overdue roots, skipping immune, snapped-to-parent, and floor-placed structures
    /// (stock `PlacedOnFloorStructure`/`PrimarySnappedStructureParent` null
    /// checks; the snapshot has no floor back-reference, so snapped/linked is
    /// the proxy) — and cascades to dependents that lose foundation support.
    /// Gating mirrors the stock claim branch: PvE decays unless
    /// `bDisableStructureDecayPvE`; PvP decays only with `bPvPStructureDecay`.
    pub fn run_structure_decay_pass(&mut self, world: &mut World) {
        // Timers run before the game-mode update. Consume this frame's
        // single controller slot before deciding whether to destroy a root.
        self.tick_friendly_range(world);
        let now = world.clock().world_time_seconds();
        let rules = self.rules.clone();
        let decay_active = if rules.server_pve {
            !rules.disable_structure_decay_pve
        } else {
            rules.pvp_structure_decay
        };
        if !decay_active {
            return;
        }
        let mut roots: Vec<ObjectId> = self
            .structures
            .iter()
            .filter(|(_, s)| {
                !s.immune_to_auto_demolish
                    && !s.was_placement_snapped
                    && s.linked_structures.is_empty()
                    && s.is_decayed(
                        now,
                        rules.fast_decay_unsnapped_core_structures,
                        rules.fast_decay_interval_secs,
                        1.0,
                        rules.pve_structure_decay_period_multiplier,
                    )
            })
            .map(|(id, _)| *id)
            .collect();
        roots.sort_by_key(|id| id.index);
        let mut destroyed: HashSet<ObjectId> = HashSet::new();
        let mut queue: VecDeque<ObjectId> = roots.into();
        while let Some(id) = queue.pop_front() {
            if !destroyed.insert(id) {
                continue;
            }
            let Some(removed) = self.structures.remove(&id) else {
                continue;
            };
            self.foundations.remove(id, removed.is_foundation);
            self.structure_bounds.actors.remove(&id);
            world.destroy(id);
            self.inventories.remove(&id);
            for link_id in &removed.linked_structures {
                if let Some(link_oid) = self
                    .structures
                    .iter()
                    .find(|(_, s)| s.id == *link_id)
                    .map(|(oid, _)| *oid)
                {
                    queue.push_back(link_oid);
                }
            }
            // Cascade: dependents that required this foundation's support fall.
            let fallen: Vec<ObjectId> = self
                .structures
                .iter()
                .filter(|(_, s)| {
                    s.requires_foundation_support
                        && !self.structures.values().any(|other| {
                            (other.is_foundation || other.is_core_structure)
                                && self.tribes.is_same_or_allied(s.targeting_team, other.targeting_team)
                                && other.location.dist_sq_2d(s.location)
                                    <= ark_gameplay::structures_full::MAX_FOUNDATION_SUPPORT_DIST_CM.powi(2)
                        })
                })
                .map(|(oid, _)| *oid)
                .collect();
            queue.extend(fallen);
        }
        if !destroyed.is_empty() {
            eprintln!("structure decay pass destroyed {} structure(s)", destroyed.len());
        }
    }

    /// Executes a periodic `FTimerManager` maintenance callback.
    pub fn handle_timer(&mut self, world: &mut World, callback_id: u64) {
        match callback_id {
            timer_ids::SPOILAGE_PASS => {
                let global_spoil = self.rules.global_spoiling_time_multiplier;
                for p in self.players.values_mut() {
                    self.items_spoiled += p.inventory.tick_spoilage(1.0, global_spoil) as u64;
                }
            }
            timer_ids::STRUCTURE_DECAY_PASS => {
                self.structures_decayed_checked += self.structures.len() as u64;
                self.run_structure_decay_pass(world);
            }
            timer_ids::SPAWNER_REPLENISH => {
                let now = world.clock().world_time_seconds();
                let diff = DifficultyConfig {
                    difficulty_offset: self.rules.difficulty_offset,
                    override_official_difficulty: self.rules.override_official_difficulty,
                    lerp_to_max_random_level: 0.0,
                };
                let player_locs: Vec<GpVec3> = self
                    .players
                    .values()
                    .map(|p| GpVec3::new(p.movement.location.x, p.movement.location.y, p.movement.location.z))
                    .collect();
                let empty: [GpVec3; 0] = [];
                for zm in self.spawners.values_mut() {
                    let _ = zm.tick_spawn(now, &diff, &empty, &player_locs, &empty, &empty, &mut self.rng);
                }
                self.spawner_ticks_run += 1;
            }
            timer_ids::AUTO_SAVE => {
                self.save_requested = true;
            }
            _ => {}
        }
    }

    /// Executes boot-time lifecycle events (`ReceiveBeginPlay` / `BeginPlay` / `BPServerInitialize`)
    /// on every registered mod world singleton using the live `ArkNativeHost` context and flushes
    /// deferred pending-kill actors at the end of initialization.
    pub fn run_bp_singleton_boot(
        &mut self,
        world: &mut World,
        physics: &mut PhysicsWorld,
        mod_runtime: &mut ModRuntime,
    ) {
        let singletons: Vec<(ObjectId, VmObjectId, String)> = self.bp_singletons.clone();
        if singletons.is_empty() {
            return;
        }
        self.with_live_bp_context(world, physics, mod_runtime, |gp| {
            for (wid, vm_id, cls) in singletons {
                if gp.bp_host.world.objects().is_alive(wid) {
                    gp.bp_host.vm_to_world.insert(vm_id, wid);
                    gp.bp_host.world_to_vm.insert(wid, vm_id);
                }
                let pkg = gp
                    .bp_singleton_packages
                    .get(&cls.to_ascii_lowercase())
                    .cloned();
                if let Some((fn_name, func)) = find_bp_class_function(
                    &gp.bp_host,
                    &cls,
                    &["receivebeginplay", "beginplay", "bpserverinitialize"],
                ) {
                    let mut args = build_default_bp_args(&func);
                    let caller = format!("{cls}::{fn_name}");
                    gp.bp_host.set_active_caller(Some(&caller), pkg.as_deref());
                    gp.bp_calls_run += 1;
                    match gp.bp_vm.exec_function(&mut gp.bp_host, vm_id, &func, &mut args) {
                        Ok(_) => gp.bp_boot_calls_ok += 1,
                        Err(_) => {
                            gp.bp_boot_calls_err += 1;
                            gp.bp_errors += 1;
                        }
                    }
                    gp.bp_host.set_active_caller(None, None);
                }
            }
            let flushed = gp.bp_host.flush_pending_kill();
            gp.bp_pending_kill_flushed += flushed as u64;
            gp.bp_host.world.flush_pending_kill();
        });
    }

    /// Ticks registered Blueprint world singletons (`ReceiveTick`) and any fired Blueprint
    /// `FTimerManager` callbacks inside the live `ArkNativeHost` context, flushing deferred
    /// pending-kill objects at the end of the tick.
    pub fn tick_bp_singletons_live(
        &mut self,
        world: &mut World,
        physics: &mut PhysicsWorld,
        mod_runtime: &mut ModRuntime,
        dt: f32,
        fired_bp_timers: &[u64],
    ) {
        let singletons: Vec<(VmObjectId, String)> = self
            .bp_singletons
            .iter()
            .map(|(_, vm_id, cls)| (*vm_id, cls.clone()))
            .collect();
        if singletons.is_empty() && fired_bp_timers.is_empty() && self.bp_host.pending_kill.is_empty() {
            return;
        }
        self.with_live_bp_context(world, physics, mod_runtime, |gp| {
            gp.bp_host.last_delta_seconds = dt;
            for (vm_id, cls) in singletons {
                if !gp.bp_host.is_valid_object(vm_id) {
                    continue;
                }
                let pkg = gp
                    .bp_singleton_packages
                    .get(&cls.to_ascii_lowercase())
                    .cloned();
                if let Some((fn_name, func)) =
                    find_bp_class_function(&gp.bp_host, &cls, &["receivetick"])
                {
                    let mut args = build_default_bp_args(&func);
                    if let Some(first) = args.first_mut() {
                        *first = VmValue::Float(dt);
                    } else {
                        args.push(VmValue::Float(dt));
                    }
                    let caller = format!("{cls}::{fn_name}");
                    gp.bp_host.set_active_caller(Some(&caller), pkg.as_deref());
                    gp.bp_calls_run += 1;
                    let start = gp.bp_tick_costs.as_ref().map(|_| std::time::Instant::now());
                    let result = gp.bp_vm.exec_function(&mut gp.bp_host, vm_id, &func, &mut args);
                    if let (Some(start), Some(costs)) = (start, &mut gp.bp_tick_costs) {
                        let elapsed = start.elapsed();
                        let cost = costs.entry(cls).or_default();
                        cost.calls += 1;
                        cost.elapsed += elapsed;
                        match &result {
                            Ok(call) => cost.steps += call.steps,
                            Err(_) => cost.failed += 1,
                        }
                    }
                    match result {
                        Ok(_) => gp.bp_tick_calls_ok += 1,
                        Err(_) => {
                            gp.bp_tick_calls_err += 1;
                            gp.bp_errors += 1;
                        }
                    }
                    gp.bp_host.set_active_caller(None, None);
                }
            }

            // Execute any fired Blueprint named timers scheduled via `SetTimer`/`SetTimerByFunctionName`.
            for &cb_id in fired_bp_timers {
                let Some((owner_vm, fn_name)) = gp.bp_host.timer_callbacks.get(&cb_id).cloned()
                else {
                    continue;
                };
                if !gp.bp_host.is_valid_object(owner_vm) {
                    continue;
                }
                let Some(cls) = gp.bp_host.get_class_name(owner_vm) else {
                    continue;
                };
                let fn_lower = fn_name.to_ascii_lowercase();
                if let Some((_, func)) =
                    find_bp_class_function(&gp.bp_host, &cls, &[fn_lower.as_str()])
                {
                    let mut args = build_default_bp_args(&func);
                    let caller = format!("{cls}::{fn_name}");
                    gp.bp_host.set_active_caller(Some(&caller), None);
                    gp.bp_calls_run += 1;
                    match gp.bp_vm.exec_function(&mut gp.bp_host, owner_vm, &func, &mut args) {
                        Ok(_) => gp.bp_timers_fired += 1,
                        Err(_) => gp.bp_errors += 1,
                    }
                    gp.bp_host.set_active_caller(None, None);
                }
            }

            let flushed = gp.bp_host.flush_pending_kill();
            gp.bp_pending_kill_flushed += flushed as u64;
            gp.bp_host.world.flush_pending_kill();
        });
    }

    /// Standalone singleton tick helper (flushes pending-kill on `bp_host`).
    pub fn tick_bp_singletons(&mut self, dt: f32) {
        let singletons: Vec<(VmObjectId, String)> = self
            .bp_singletons
            .iter()
            .map(|(_, vm_id, cls)| (*vm_id, cls.clone()))
            .collect();
        self.bp_host.last_delta_seconds = dt;
        for (vm_id, cls) in singletons {
            if !self.bp_host.is_valid_object(vm_id) {
                continue;
            }
            if let Some((_, func)) = find_bp_class_function(&self.bp_host, &cls, &["receivetick"]) {
                let mut args = [VmValue::Float(dt)];
                self.bp_calls_run += 1;
                match self
                    .bp_vm
                    .exec_function(&mut self.bp_host, vm_id, &func, &mut args)
                {
                    Ok(_) => self.bp_tick_calls_ok += 1,
                    Err(_) => {
                        self.bp_tick_calls_err += 1;
                        self.bp_errors += 1;
                    }
                }
            }
        }
        let flushed = self.bp_host.flush_pending_kill();
        self.bp_pending_kill_flushed += flushed as u64;
    }
}

/// Walks the Blueprint class inheritance chain on `host` looking for the first matching function name.
pub fn find_bp_class_function(
    host: &ArkNativeHost,
    class_name: &str,
    candidates: &[&str],
) -> Option<(String, Rc<CompiledFunction>)> {
    let mut cur = Some(class_name.to_ascii_lowercase());
    for _ in 0..64 {
        let cls_key = cur?;
        let def = host.memory.classes.get(&cls_key)?;
        for &cand in candidates {
            if let Some(f) = def.functions.get(cand) {
                return Some((f.name.clone(), Rc::clone(f)));
            }
        }
        cur = def.super_class.as_ref().map(|s| s.to_ascii_lowercase());
    }
    None
}

fn build_default_bp_args(func: &CompiledFunction) -> Vec<VmValue> {
    func.params
        .iter()
        .filter(|p| p.is_parm() && !p.is_return())
        .map(|p| match p.prop_class.as_str() {
            "BoolProperty" => VmValue::Bool(false),
            "ByteProperty" => VmValue::Byte(0),
            "IntProperty" | "Int8Property" | "Int16Property" | "UInt16Property" | "UInt32Property" => {
                VmValue::Int(0)
            }
            "Int64Property" | "UInt64Property" => VmValue::Int64(0),
            "FloatProperty" => VmValue::Float(0.0),
            "DoubleProperty" => VmValue::Double(0.0),
            "StrProperty" => VmValue::Str(String::new()),
            "NameProperty" => VmValue::Name("None".into()),
            "ArrayProperty" => VmValue::Array(Vec::new()),
            "ObjectProperty" | "WeakObjectProperty" => VmValue::Object(None),
            "ClassProperty" => VmValue::Class(None),
            _ => VmValue::None,
        })
        .collect()
}

#[test]
fn saved_structure_ids_survive_missing_and_duplicate_neighbors() {
    let mut world = World::new();
    let ids: Vec<_> = (0..4).map(|_| world.spawn_actor("Floor_Wood_C", [0.0; 6])).collect();
    for (index, value) in [(1, 1), (2, 1), (3, 3_900_000_001)] {
        set_world_u32_prop(&mut world, ids[index], "StructureID", value);
    }
    let (keys, aliases) = crate::live_world_sync::structure_ids(&world, &ids);
    assert!(aliases.is_empty(), "shared positions are not duplicate identities");
    assert_eq!(keys[&ids[1]], 1);
    assert_eq!(keys[&ids[3]], 3_900_000_001);
    assert_eq!(keys.values().collect::<HashSet<_>>().len(), 4);
    assert!(!keys.values().any(|&id| id == 0));
}

fn set_world_u32_prop(world: &mut World, id: ObjectId, prop_name: &str, value: u32) {
    let name = world.names_mut().intern(prop_name);
    let ty = world.names_mut().intern("UInt32Property");
    let _ = world.objects_mut().set_property(
        id,
        TaggedProp {
            name,
            ty,
            size: 4,
            index: 0,
            tag: TaggedTag::None,
            value: value.to_le_bytes().to_vec(),
        },
    );
}

/// Reads an integer property as `u64` regardless of its saved width (`u64`/`i64` 8-byte or
/// `u32`/`i32` 4-byte storage), sign-extending 4-byte and 8-byte signed values.
fn prop_u64_value(world: &World, id: ObjectId, prop_name: &str) -> Option<u64> {
    let p = world.objects().find_property(id, world.names(), prop_name, 0)?;
    let b = world.objects().property_bytes(&p);
    match b.len() {
        8 => Some(i64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) as u64),
        4 => Some(i64::from(i32::from_le_bytes([b[0], b[1], b[2], b[3]])) as u64),
        _ => None,
    }
}

/// True when integer property `prop_name` on `id` equals `target` under any saved width.
fn prop_u64_matches(world: &World, id: ObjectId, prop_name: &str, target: u64) -> bool {
    let Some(p) = world.objects().find_property(id, world.names(), prop_name, 0) else {
        return false;
    };
    let b = world.objects().property_bytes(&p);
    match b.len() {
        8 => {
            let raw = [b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]];
            u64::from_le_bytes(raw) == target || i64::from_le_bytes(raw) as u64 == target
        }
        4 => {
            let raw = [b[0], b[1], b[2], b[3]];
            u64::from(u32::from_le_bytes(raw)) == target
                || i64::from(i32::from_le_bytes(raw)) as u64 == target
        }
        _ => false,
    }
}

/// Reads an integer property as `i32` regardless of its saved width (`i32` 4-byte or
/// `i64` 8-byte storage), returning `None` for non-integer widths.
fn world_i32_value(world: &World, id: ObjectId, prop_name: &str) -> Option<i32> {
    let p = world.objects().find_property(id, world.names(), prop_name, 0)?;
    let b = world.objects().property_bytes(&p);
    match b.len() {
        4 => Some(i32::from_le_bytes([b[0], b[1], b[2], b[3]])),
        8 => i32::try_from(i64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])).ok(),
        _ => None,
    }
}

/// Resolves a saved object reference to a live `ObjectId`: `Index` goes through
/// `resolve_save_index` first (real `.ark` loads), falling back to the direct
/// runtime index (in-memory synthetic saves); `Path` matches by full object name.
fn resolve_obj_ref_to_id(world: &World, r: &SavedObjRef) -> Option<ObjectId> {
    match r {
        SavedObjRef::Index(idx) if *idx >= 0 => world
            .objects()
            .resolve_save_index(*idx)
            .or_else(|| {
                let direct = ObjectId {
                    index: *idx as u32,
                    generation: 0,
                };
                world.objects().is_active(direct).then_some(direct)
            }),
        SavedObjRef::Path(path) => world
            .objects()
            .iter_ids()
            .find(|&id| {
                world.objects().is_active(id)
                    && world
                        .objects()
                        .full_name(id, world.names())
                        .is_some_and(|full| full == *path || path.ends_with(&full) || full.ends_with(path.as_str()))
            }),
        _ => None,
    }
}

/// True when two saved object references denote the same object (equal indices/paths,
/// or both resolving to the same live id).
fn obj_refs_match(world: &World, a: &SavedObjRef, b: &SavedObjRef) -> bool {
    match (a, b) {
        (SavedObjRef::Index(x), SavedObjRef::Index(y)) if x == y => true,
        (SavedObjRef::Path(x), SavedObjRef::Path(y)) if x == y => true,
        _ => match (resolve_obj_ref_to_id(world, a), resolve_obj_ref_to_id(world, b)) {
            (Some(x), Some(y)) => x.index == y.index,
            _ => false,
        },
    }
}

/// Resolves a pawn's saved status component: the `MyCharacterStatusComponent`
/// object reference first, then any status-component child by outer chain.
fn resolve_saved_status_component(world: &World, pawn_id: ObjectId) -> Option<ObjectId> {
    if let Some(r) = world
        .objects()
        .get_obj_ref(pawn_id, world.names(), "MyCharacterStatusComponent")
        && let Some(id) = resolve_obj_ref_to_id(world, &r)
        && world.objects().is_active(id)
    {
        return Some(id);
    }
    for child in world.objects().children_of(pawn_id) {
        if !world.objects().is_active(child) {
            continue;
        }
        let is_status = world.objects().kind_of(child) == Some(ObjectKind::DinoStatus)
            || world
                .objects()
                .class_of(child)
                .is_some_and(|c| crate::cdo_compiler::is_status_component_class_name(&world.names().resolve(c)));
        if is_status {
            return Some(child);
        }
    }
    None
}

/// Stock default pawn `BodyColors[0..3]` when the save omits them.
fn default_body_colors() -> [[f32; 4]; 3] {
    [
        [0.65, 0.55, 0.48, 1.0],
        [0.325, 0.182, 0.128, 1.0],
        [0.0, 1.0, 0.0, 1.0],
    ]
}

/// Reads saved pawn `BodyColors[0..3]` (16-byte `LinearColor` per slot), defaulting
/// each missing/non-finite slot to the stock colors.
fn read_body_colors(world: &World, pawn_id: ObjectId) -> [[f32; 4]; 3] {
    let mut colors = default_body_colors();
    for (i, slot) in colors.iter_mut().enumerate() {
        let Some(p) = world
            .objects()
            .find_property(pawn_id, world.names(), "BodyColors", i as i32)
        else {
            continue;
        };
        let b = world.objects().property_bytes(&p);
        if b.len() < 16 {
            continue;
        }
        let parsed = [
            f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            f32::from_le_bytes([b[4], b[5], b[6], b[7]]),
            f32::from_le_bytes([b[8], b[9], b[10], b[11]]),
            f32::from_le_bytes([b[12], b[13], b[14], b[15]]),
        ];
        if parsed.iter().all(|v| v.is_finite()) {
            *slot = parsed;
        }
    }
    colors
}

/// Reads `SpawnDayNumber`/`SpawnDayTime` from a `.arkprofile` (`MyData` direct or
/// nested persistent-stats struct), returning `(None, None)` when absent.
fn profile_spawn_day(profile: &ArkProfile) -> (Option<i32>, Option<f32>) {
    fn scan(props: &StrProps, day: &mut Option<i32>, time: &mut Option<f32>) {
        if day.is_none() {
            *day = props.find("SpawnDayNumber").and_then(StrProperty::as_i32);
        }
        if time.is_none() {
            *time = props.find("SpawnDayTime").and_then(StrProperty::as_f32);
        }
        if (day.is_none() || time.is_none())
            && let Some(inner) = props
                .find("MyPersistentCharacterStats")
                .and_then(|p| p.as_struct_props().ok())
        {
            scan(&inner, day, time);
        }
    }
    let mut day = None;
    let mut time = None;
    if let Some(root) = profile.container.root() {
        scan(&root.properties, &mut day, &mut time);
        if (day.is_none() || time.is_none())
            && let Some(my_data) = root
                .properties
                .find("MyData")
                .and_then(|p| p.as_struct_props().ok())
        {
            scan(&my_data, &mut day, &mut time);
        }
    }
    (day, time)
}

/// True when a saved object reference (`Index` export slot or dotted object `Path`) resolves
/// to `target` in `world`.
fn obj_ref_matches(world: &World, r: &SavedObjRef, target: ObjectId) -> bool {
    match r {
        SavedObjRef::Index(idx) => *idx >= 0 && world.objects().resolve_save_index(*idx)
            .map_or_else(|| target.index == *idx as u32, |resolved| resolved == target),
        SavedObjRef::Path(path) => world
            .objects()
            .full_name(target, world.names())
            .is_some_and(|full| full == *path || path.ends_with(&full) || full.ends_with(path.as_str())),
    }
}

fn set_world_i32_prop(world: &mut World, id: ObjectId, prop_name: &str, value: i32) {
    let name = world.names_mut().intern(prop_name);
    let ty = world.names_mut().intern("IntProperty");
    let _ = world.objects_mut().set_property(
        id,
        TaggedProp {
            name,
            ty,
            size: 4,
            index: 0,
            tag: TaggedTag::None,
            value: value.to_le_bytes().to_vec(),
        },
    );
}

fn set_world_u64_prop(world: &mut World, id: ObjectId, prop_name: &str, value: u64) {
    let name = world.names_mut().intern(prop_name);
    let ty = world.names_mut().intern("UInt64Property");
    let _ = world.objects_mut().set_property(
        id,
        TaggedProp {
            name,
            ty,
            size: 8,
            index: 0,
            tag: TaggedTag::None,
            value: value.to_le_bytes().to_vec(),
        },
    );
}

#[cfg(test)]
fn set_world_i64_prop(world: &mut World, id: ObjectId, prop_name: &str, value: i64) {
    let name = world.names_mut().intern(prop_name);
    let ty = world.names_mut().intern("Int64Property");
    let _ = world.objects_mut().set_property(
        id,
        TaggedProp {
            name,
            ty,
            size: 8,
            index: 0,
            tag: TaggedTag::None,
            value: value.to_le_bytes().to_vec(),
        },
    );
}

fn set_world_f32_prop(world: &mut World, id: ObjectId, prop_name: &str, value: f32) {
    let name = world.names_mut().intern(prop_name);
    let ty = world.names_mut().intern("FloatProperty");
    let _ = world.objects_mut().set_property(
        id,
        TaggedProp {
            name,
            ty,
            size: 4,
            index: 0,
            tag: TaggedTag::None,
            value: value.to_le_bytes().to_vec(),
        },
    );
}

fn set_world_bool_prop(world: &mut World, id: ObjectId, prop_name: &str, value: bool) {
    let name = world.names_mut().intern(prop_name);
    let ty = world.names_mut().intern("BoolProperty");
    let _ = world.objects_mut().set_property(
        id,
        TaggedProp {
            name,
            ty,
            size: 0,
            index: 0,
            tag: TaggedTag::Bool(u8::from(value)),
            value: Vec::new(),
        },
    );
}

/// Built-in survival crafting recipe table — fallback only (Stage 150-A): cooked
/// `ItemCdoCache` crafting requirements resolve FIRST in
/// `GameplayWorld::craft_item_by_class`; this table covers synthetic tests where
/// no cooked content is mounted.
pub struct SurvivalRecipe {
    pub output_class: &'static str,
    pub output_qty: u32,
    pub ingredients: &'static [(&'static str, u32)],
}

/// Owned recipe resolved CDO-first (Stage 150-A) for `craft_item_by_class`.
struct OwnedRecipe {
    output_class: String,
    output_qty: u32,
    ingredients: Vec<(String, u32)>,
}

pub fn builtin_survival_recipe(class_name: &str) -> Option<SurvivalRecipe> {
    match class_name.to_ascii_lowercase().as_str() {
        "primalitem_weaponstonepick_c" => Some(SurvivalRecipe {
            output_class: "PrimalItem_WeaponStonePick_C",
            output_qty: 1,
            ingredients: &[
                ("PrimalItemResource_Stone_C", 1),
                ("PrimalItemResource_Wood_C", 1),
                ("PrimalItemResource_Thatch_C", 10),
            ],
        }),
        "primalitem_weaponstonehatchet_c" => Some(SurvivalRecipe {
            output_class: "PrimalItem_WeaponStoneHatchet_C",
            output_qty: 1,
            ingredients: &[
                ("PrimalItemResource_Flint_C", 1),
                ("PrimalItemResource_Wood_C", 1),
                ("PrimalItemResource_Thatch_C", 10),
            ],
        }),
        "primalitem_weapontorch_c" => Some(SurvivalRecipe {
            output_class: "PrimalItem_WeaponTorch_C",
            output_qty: 1,
            ingredients: &[
                ("PrimalItemResource_Flint_C", 1),
                ("PrimalItemResource_Stone_C", 1),
                ("PrimalItemResource_Wood_C", 1),
            ],
        }),
        "primalitem_weaponspear_c" => Some(SurvivalRecipe {
            output_class: "PrimalItem_WeaponSpear_C",
            output_qty: 1,
            ingredients: &[
                ("PrimalItemResource_Wood_C", 8),
                ("PrimalItemResource_Fibers_C", 12),
                ("PrimalItemResource_Flint_C", 2),
            ],
        }),
        "primalitemstructure_campfire_c" => Some(SurvivalRecipe {
            output_class: "PrimalItemStructure_Campfire_C",
            output_qty: 1,
            ingredients: &[
                ("PrimalItemResource_Thatch_C", 12),
                ("PrimalItemResource_Flint_C", 1),
                ("PrimalItemResource_Stone_C", 16),
                ("PrimalItemResource_Wood_C", 2),
            ],
        }),
        "primalitemstructure_thatchfloor_c" => Some(SurvivalRecipe {
            output_class: "PrimalItemStructure_ThatchFloor_C",
            output_qty: 1,
            ingredients: &[
                ("PrimalItemResource_Thatch_C", 20),
                ("PrimalItemResource_Wood_C", 6),
                ("PrimalItemResource_Fibers_C", 15),
            ],
        }),
        "primalitemstructure_thatchwall_c" => Some(SurvivalRecipe {
            output_class: "PrimalItemStructure_ThatchWall_C",
            output_qty: 1,
            ingredients: &[
                ("PrimalItemResource_Thatch_C", 10),
                ("PrimalItemResource_Wood_C", 2),
                ("PrimalItemResource_Fibers_C", 7),
            ],
        }),
        "primalitemstructure_storagebox_small_c" => Some(SurvivalRecipe {
            output_class: "PrimalItemStructure_StorageBox_Small_C",
            output_qty: 1,
            ingredients: &[
                ("PrimalItemResource_Wood_C", 25),
                ("PrimalItemResource_Thatch_C", 20),
                ("PrimalItemResource_Fibers_C", 10),
            ],
        }),
        _ => None,
    }
}

/// Maps a structure inventory item class (e.g. `PrimalItemStructure_Campfire_C`) to its world
/// `APrimalStructure` Blueprint class (`Campfire_C`).
pub fn structure_class_for_item(item_class: &str) -> &'static str {
    match item_class.to_ascii_lowercase().as_str() {
        "primalitemstructure_campfire_c" => "Campfire_C",
        "primalitemstructure_thatchfloor_c" => "Thatch_Floor_C",
        "primalitemstructure_thatchwall_c" => "Thatch_Wall_C",
        "primalitemstructure_woodfloor_c" => "Floor_Wood_SM_New_C",
        "primalitemstructure_storagebox_small_c" => "StorageBox_Small_C",
        "primalitemstructure_bed_simple_c" => "SimpleBed_C",
        "primalitemstructure_standingtorch_c" => "StandingTorch_C",
        _ => "Campfire_C",
    }
}

/// Extracts the leaf Blueprint class name from an engram/item reference given as a
/// full object path (`/Game/.../EngramEntry_Note.EngramEntry_Note_C`), a bare class
/// name (`EngramEntry_Note_C`), or a dotted path — normalized without the `_C` suffix.
fn engram_leaf_stem(class_or_path: &str) -> String {
    let tail = class_or_path
        .rsplit(['.', '/'])
        .next()
        .unwrap_or(class_or_path)
        .trim()
        .trim_end_matches("_C");
    tail.to_string()
}

/// Engram-point cost for an engram/entry/item class. `EngramEntry_Note_C` costs exactly
/// `3` EP at Level 1 in stock; classes without a cooked-cost table entry yet (Stage 149-B
/// CDO ground truth) use the sanctioned `3` EP default instead of an invented number.
pub fn engram_points_cost(engram_class: &str) -> i32 {
    match engram_leaf_stem(engram_class).to_ascii_lowercase().as_str() {
        "engramentry_note" | "note" | "primalitem_startingnote" => 3,
        _ => 3,
    }
}

/// Minimum character level required to unlock an engram class.
pub fn engram_level_requirement(engram_class: &str) -> i32 {
    match engram_leaf_stem(engram_class).to_ascii_lowercase().as_str() {
        "engramentry_note" | "note" | "primalitem_startingnote" => 1,
        _ => 1,
    }
}

/// Stock engram points granted when reaching `level` (L2-9 +8, L10-19 +12, L20-29 +16,
/// L30-39 +20, L40-49 +24, L50-59 +28, L60-72 +40, L73-99 +50, L100+ +60).
pub fn engram_points_gain_for_level(level: i32) -> i32 {
    match level {
        ..=1 => 0,
        2..=9 => 8,
        10..=19 => 12,
        20..=29 => 16,
        30..=39 => 20,
        40..=49 => 24,
        50..=59 => 28,
        60..=72 => 40,
        73..=99 => 50,
        _ => 60,
    }
}

/// True for item classes whose default item uses durability (armor, saddles, shields, tools,
/// weapons, torches, and water containers). Only used when no cooked item CDO resolves;
/// exact class-stem lookup table lives in `cdo_compiler`.
pub fn item_class_uses_durability(class_name: &str) -> bool {
    crate::cdo_compiler::CompiledItemCdo::fallback(class_name)
        .use_item_durability
        .unwrap_or(false)
}

/// Fallback full durability when cooked CDOs are unavailable.
pub fn default_item_durability(class_name: &str) -> f32 {
    crate::cdo_compiler::CompiledItemCdo::fallback(class_name)
        .item_durability
        .unwrap_or(40.0)
}

fn apply_saved_wear(item: &mut PrimalItem, fraction: Option<f32>, full: f32) {
    if !item.uses_durability {
        return;
    }
    if let Some(f) = fraction {
        item.max_durability = full;
        item.durability = f.clamp(0.0, 1.0) * full;
    } else {
        item.max_durability = full.max(item.durability);
    }
}

/// Marks a non-explicitly-saved item with class-default durability when it uses durability.
fn mark_item_default_durability(item: &mut PrimalItem, class_name: &str) {
    if item.uses_durability && item.durability > 0.0 {
        return;
    }
    if item_class_uses_durability(class_name) {
        let full = default_item_durability(class_name);
        item.uses_durability = true;
        item.durability = full;
        item.max_durability = item.max_durability.max(full);
    }
}

fn saved_survivor_points(world: &World, sid: ObjectId) -> [u8; STAT_COUNT] {
    std::array::from_fn(|i| {
        world_indexed_byte(world, sid, "NumberOfLevelUpPointsApplied", i as i32).unwrap_or_default()
    })
}

fn saved_survivor_values(world: &World, sid: ObjectId) -> [f32; STAT_COUNT] {
    std::array::from_fn(|i| {
        world_indexed_f32(world, sid, "CurrentStatusValues", i as i32)
            .or_else(|| world_indexed_f32(world, sid, "ReplicatedCurrentStatusValues", i as i32))
            .filter(|v| v.is_finite())
            .unwrap_or(f32::NAN)
    })
}

// Serialize recomputes maxima with the current server rates. Missing slots
// keep their fresh values, and actual carried weight can exceed capacity.
fn apply_survivor_values(status: &mut CharacterStatus, values: &[f32; STAT_COUNT]) {
    for (i, &v) in values.iter().enumerate() {
        if v.is_finite() {
            status.current_values[i] = if i == Stat::Weight.index() { v } else { v.min(status.max_values[i]) };
        }
    }
}

fn world_indexed_byte(world: &World, id: ObjectId, prop_name: &str, index: i32) -> Option<u8> {
    let p = world.objects().find_property(id, world.names(), prop_name, index)?;
    let b = world.objects().property_bytes(&p);
    (b.len() == 1).then(|| b[0])
}

fn world_indexed_f32(world: &World, id: ObjectId, prop_name: &str, index: i32) -> Option<f32> {
    let p = world.objects().find_property(id, world.names(), prop_name, index)?;
    let b = world.objects().property_bytes(&p);
    (b.len() == 4).then(|| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn world_small_u32(world: &World, id: ObjectId, prop_name: &str) -> Option<u32> {
    let p = world.objects().find_property(id, world.names(), prop_name, 0)?;
    let b = world.objects().property_bytes(&p);
    match b.len() {
        1 => Some(u32::from(b[0])),
        2 => Some(u32::from(u16::from_le_bytes([b[0], b[1]]))),
        4 => Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]])),
        _ => None,
    }
}

/// Copies saved quality tier (`ItemQualityIndex`), `ItemRating`, rolled stat array
/// (`ItemStatValues[0..8]`), blueprint flag, and custom name from an `.ark` `UPrimalItem`
/// object onto a live [`PrimalItem`] so Ramshackle/Apprentice/Journeyman/Mastercraft/Ascendant
/// gear keeps its real damage %, armor %, durability %, and quality color on the wire.
fn populate_item_quality_and_stats_from_world(world: &World, id: ObjectId, item: &mut PrimalItem) {
    item.weapon_clip_ammo = world.objects().get_u32(id, world.names(), "WeaponClipAmmo").unwrap_or(0);
    if let Some(rating) = world.objects().get_f32(id, world.names(), "ItemRating") {
        item.rating = rating;
    }
    if let Some(q) = world_small_u32(world, id, "ItemQualityIndex") {
        item.quality_index = Some(q.min(u8::MAX as u32) as u8);
    }
    for (si, slot) in item.stat_values.iter_mut().enumerate() {
        if let Some(p) = world
            .objects()
            .find_property(id, world.names(), "ItemStatValues", si as i32)
        {
            let b = world.objects().property_bytes(&p);
            *slot = match b.len() {
                2 => u16::from_le_bytes([b[0], b[1]]),
                4 => u32::from_le_bytes([b[0], b[1], b[2], b[3]]).min(u16::MAX as u32) as u16,
                1 => u16::from(b[0]),
                _ => 0,
            };
        }
    }
    item.custom_item_id = world.objects().get_i32(id, world.names(), "CustomItemID").unwrap_or(0);
    if let Some(name) = world.objects().get_str(id, world.names(), "CustomItemName") {
        item.custom_name = name;
    }
    if let Some(bp) = world.objects().get_bool(id, world.names(), "bIsBlueprint") {
        item.is_blueprint = bp;
    }
}

/// Maps a wire `EngramEntry_*_C` class (the `ServerRequestApplyEngramPoints`
/// `forItemEntry` ClassProperty) to the `PrimalItem*` Blueprint class stored in
/// `unlocked_engrams` / replicated via `ShooterPlayerState::EngramItemBlueprints`.
/// Already-item class names pass through as their leaf name.
pub fn engram_entry_to_item_class(entry_class_or_path: &str) -> String {
    let leaf = engram_leaf_stem(entry_class_or_path);
    let lower = leaf.to_ascii_lowercase();
    let Some(rest_lower) = lower.strip_prefix("engramentry_") else {
        return format!("{leaf}_C");
    };
    let rest = &leaf[lower.find("engramentry_").unwrap() + "engramentry_".len()..];
    match rest_lower {
        "note" => "PrimalItem_StartingNote_C".to_string(),
        "stonehatchet" => "PrimalItem_WeaponStoneHatchet_C".to_string(),
        "stonepick" => "PrimalItem_WeaponStonePick_C".to_string(),
        "torch" => "PrimalItem_WeaponTorch_C".to_string(),
        "spear" => "PrimalItem_WeaponSpear_C".to_string(),
        "campfire" => "PrimalItemStructure_Campfire_C".to_string(),
        "thatchfoundation" | "thatchfloor" => "PrimalItemStructure_ThatchFloor_C".to_string(),
        _ => format!("PrimalItem_{rest}_C"),
    }
}

/// Constructs an authoritative `PrimalItem` with realistic stack size, weight, and durability.
/// Fallback weights (Stage 150-A spec, used only when cooked CDO content is not
/// mounted): Stone/Wood `0.5`, Thatch `0.02`, Fiber `0.01`, Flint `0.05`,
/// berries/raw meat `0.1`, Hide `0.01`, Implant `0.01`. [`GameplayWorld::make_item`]
/// overrides these with CDO-exact values whenever a cooked package resolves.
pub fn make_survival_item(id: u64, class_name: &str, quantity: u32) -> PrimalItem {
    let facts = crate::cdo_compiler::CompiledItemCdo::fallback(class_name);
    let mut item = PrimalItem::resource(
        id,
        class_name.to_string(),
        quantity.max(1),
        facts.max_item_quantity.max(1) as u32,
        facts.base_item_weight,
    );
    if facts.use_item_durability.unwrap_or(false) {
        let full = facts.item_durability.unwrap_or(40.0);
        item.uses_durability = true;
        item.durability = full;
        item.max_durability = full;
    }
    if facts.spoiling_time > 0.0 {
        item.base_spoiling_time = facts.spoiling_time;
    }
    if let Some(into) = facts.spoils_into {
        item.spoils_into = Some(into);
    }
    mark_item_default_durability(&mut item, class_name);
    item
}

fn is_known_engine_class(lower: &str) -> bool {
    const KNOWN_TOKENS: &[&str] = &[
        "character",
        "dino",
        "structure",
        "primalitem",
        "inventory",
        "statuscomponent",
        "playerpawn",
        "playercontroller",
        "playerstate",
        "gamemode",
        "gamestate",
        "worldsettings",
        "npczone",
        "supplycrate",
        "droppeditem",
        "primalbuff",
        "buff",
        "foliage",
        "harvest",
        "explorer",
        "note",
        "obelisk",
        "tribute",
        "artifact",
        "boss",
        "mission",
        "emitter",
        "particle",
        "component",
        "actor",
        "spawner",
        "manager",
        "volume",
        "trigger",
        "level",
        "brush",
        "camera",
        "light",
        "sound",
        "audio",
        "nav",
        "paint",
        "raft",
        "motorboat",
        "skiff",
        "turret",
        "crop",
        "pipe",
        "wire",
        "cable",
        "generator",
        "elevator",
        "platform",
        "teleporter",
        "replicator",
        "cryo",
        "shiny",
        "splus",
        "spyglass",
        "reusable",
        "spoiler",
        "torch",
        "engram",
        "daycycle",
        "elementwall",
        "horde",
        "volcano",
        "iceworm",
        "weather",
    ];
    crate::cdo_compiler::name_has_any_token(lower, KNOWN_TOKENS)
}

#[cfg(test)]
mod tests {
    #[test]
    fn flyer_speed_leveling_uses_the_game_mode_setting() {
        for (config, expected) in [("", false), ("bAllowFlyerSpeedLeveling=True", true),
                                   ("bAllowFlyerSpeedLeveling=False", false)] {
            let game = format!("[/Script/ShooterGame.ShooterGameMode]\n{config}\n");
            let cfg = ServerConfig::from_ini_texts("", &game, None);
            assert_eq!(GameplayWorld::rules_from_config(&cfg).allow_flyer_speed_leveling, expected);
        }
    }

    #[test]
    fn saved_wear_uses_cooked_maximum_even_when_the_fallback_was_higher() {
        let mut armor = super::make_survival_item(42, "PrimalItemArmor_HideBoots_C", 1);
        armor.uses_durability = true;
        armor.durability = 100.0;
        super::apply_saved_wear(&mut armor, Some(0.5), 75.0);
        assert_eq!((armor.max_durability, armor.durability), (75.0, 37.5));
        super::apply_saved_wear(&mut armor, Some(0.0), 75.0);
        assert_eq!(armor.durability, 0.0);
    }

    use super::*;

    #[test]
    fn sleeping_survivor_retains_injuries_points_and_overloaded_weight_without_a_profile() {
        let mut world = World::new();
        let pawn = world.spawn_actor("PlayerPawnTest_Male_C", [0.0; 6]);
        let sid = world.spawn_component(pawn, "PlayerCharacterStatusComponent_BP_C", "PlayerCharacterStatus").unwrap();
        set_world_bool_prop(&mut world, pawn, "bIsSleeping", true);
        set_world_f32_prop(&mut world, sid, "CurrentStatusValues", 41.25);
        for (field, ty, index, value) in [
            ("NumberOfLevelUpPointsApplied", "ByteProperty", 0, vec![2]),
            ("CurrentStatusValues", "FloatProperty", 7, 151.5_f32.to_le_bytes().to_vec()),
            ("ReplicatedCurrentStatusValues", "FloatProperty", 5, 0_f32.to_le_bytes().to_vec()),
        ] {
            let name = world.names_mut().intern(field);
            let ty = world.names_mut().intern(ty);
            world.objects_mut().set_property(sid, TaggedProp {
                name, ty, index, size: value.len() as i32, tag: TaggedTag::None, value,
            });
        }
        let mut gp = GameplayWorld::new(ServerRules::default());
        gp.hydrate_from_world(&mut world, 15.0);
        let status = &gp.statuses[&pawn];
        assert_eq!(status.wild_points[0], 2);
        assert!(status.max_values[0] > 100.0);
        assert_eq!(status.current_values[0], 41.25);
        assert_eq!(status.current_values[1], status.max_values[1]);
        assert_eq!(status.current_values[5], 0.0);
        assert_eq!(status.current_values[7], 151.5);
        assert_eq!(status.max_values[7], 100.0);
    }

    #[test]
    fn hydrate_keeps_wild_team_ids_and_classifies_the_tribe_boundary() {
        let mut world = World::new();
        let mut actors = Vec::new();
        for raw in [0, 2, 5, 49_999, 50_000, 111_123] {
            let id = world.spawn_actor("Raptor_Character_BP_C", [0.0; 6]);
            set_world_u32_prop(&mut world, id, "TargetingTeam", raw);
            actors.push((id,raw));
        }
        let mut gp = GameplayWorld::new(ServerRules::default());
        gp.hydrate_from_world(&mut world,15.0);
        for (id,raw) in actors {
            let stub = &gp.dino_stubs[&id];
            assert_eq!(stub.team.raw_team_id(),raw);
            assert_eq!(stub.is_tamed,raw >= 50_000);
            assert_eq!(stub.is_land_walker, raw < 50_000);
        }
        // A fresh hydration must use changed species data, even with
        // the same name table, while team membership stays per actor.
        gp.stasis_range_multipliers.insert("raptor_character_bp_c".into(), 2.0);
        gp.hydrate_from_world(&mut world,15.0);
        for stub in gp.dino_stubs.values() {
            assert_eq!(stub.stasis_mult, 2.0);
        }
    }

    #[test]
    fn cooked_crate_033_cadence_gen2_bee_interval_and_combat_death_refill() {
        let mut world = World::new();
        let physics = PhysicsWorld::empty_with_fallback_floor(0.0);
        let wild_a = world.spawn_actor("Raptor_Character_BP_C", [1000.0, 2000.0, 100.0, 0.0, 0.0, 0.0]);
        let _wild_b = world.spawn_actor("Stego_Character_BP_C", [1500.0, 2000.0, 100.0, 0.0, 0.0, 0.0]);

        let mut gp = GameplayWorld::new(ServerRules::default());
        let _hyd = gp.hydrate_from_world(&mut world, 15.0);

        let crate_vol = SupplyCrateVolumeSpec {
            volume_name: "CrateSpawningVolume_Eden_Landscape1".into(),
            crate_classes: vec!["SupplyCrate_Space_01_Ambergris_C".into()],
            max_num_crates: 4,
            delay_first_min: 30.0,
            delay_first_max: 30.0,
            interval_min: 300.0,
            interval_max: 300.0,
            instantaneous: true,
            is_artifact: false,
            spawn_points: vec![[5000.0, 5000.0, 100.0]],
        };
        let gen2_bee = CookedNpcZoneSpec {
            zone_name: "BeeZoneManager".into(),
            location: [9000.0, 9000.0, 100.0],
            min_desired_npc: 6,
            increase_interval_min: 10_000.0,
            increase_interval_max: 16_000.0,
            is_bee_zone: true,
            spawn_class: "Bee_Queen_Character_BP_C".into(),
        };
        let land_zone = CookedNpcZoneSpec {
            zone_name: "NPCZoneManager_Eden".into(),
            location: [1200.0, 2000.0, 100.0],
            min_desired_npc: 2,
            increase_interval_min: 45.0,
            increase_interval_max: 60.0,
            is_bee_zone: false,
            spawn_class: "Dodo_Character_BP_C".into(),
        };
        gp.init_cooked_world_spawners(&world, vec![crate_vol], vec![gen2_bee, land_zone]);

        // Step 60 s empty: 1st space crate spawns at t=30 s, 0 bee spawns (interval 10000 s),
        // and 0 land spawns (zone starts full at 2/2).
        let mut crates_empty = 0usize;
        let mut dinos_empty = 0usize;
        for _ in 0..60 {
            let _ = world.tick(1.0);
            let ev = gp.tick_world_spawners_and_crates(&mut world, &physics, 1.0);
            crates_empty += ev.spawned_crates.len();
            dinos_empty += ev.spawned_dinos.len();
        }
        assert_eq!(crates_empty, 1, "1st Gen2 space crate must spawn at DelayBeforeFirstCrate=30s");
        assert_eq!(dinos_empty, 0, "full zones and 10000s Gen2 bee zones must stay quiet during empty");

        // Kill one wild dino in World -> nearest full zone dips below cap and refills within 40 s.
        world.destroy(wild_a);
        world.flush_pending_kill();

        let mut crates_route = 0usize;
        let mut bee_spawns_route = 0usize;
        let mut land_refills_route = 0usize;
        for _ in 0..80 {
            let _ = world.tick(1.0);
            let ev = gp.tick_world_spawners_and_crates(&mut world, &physics, 1.0);
            crates_route += ev.spawned_crates.len();
            for &(_, prevent_stasis, _) in &ev.spawned_dinos {
                if prevent_stasis {
                    bee_spawns_route += 1;
                } else {
                    land_refills_route += 1;
                }
            }
        }
        assert_eq!(
            crates_route, 1,
            "2nd Gen2 space crate must spawn at 30 + 300*0.33 = 129s (inside 60..140s window)"
        );
        assert_eq!(
            bee_spawns_route, 0,
            "Gen2 10000s editor bee zone must honor its cooked interval and not spam route bee hives"
        );
        assert_eq!(
            land_refills_route, 1,
            "wild death must trigger exactly 1 zone refill back to min_desired_npc=2"
        );
    }

    #[test]
    fn extinction_orphaned_horde_walls_and_orbital_drop_descent() {
        let mut world = World::new();
        let wall = world.spawn_actor("ElementWall_Horde_C", [100.0, 200.0, 0.0, 0.0, 0.0, 0.0]);
        let _ = world.objects_mut().set_kind(wall, ObjectKind::Structure);
        let term = world.spawn_actor(
            "PrimalStructure_CityTerminal_BP_C",
            [500.0, 500.0, 0.0, 0.0, 0.0, 0.0],
        );
        let _ = world.objects_mut().set_kind(term, ObjectKind::Structure);

        let mut gp = GameplayWorld::new(ServerRules::default());
        let hyd = gp.hydrate_from_world(&mut world, 15.0);
        assert_eq!(hyd.structures_hydrated, 1, "orphaned ElementWall_Horde_C must be destroyed at boot");
        assert!(!world.objects().is_active(wall));
        assert!(world.objects().is_active(term));

        let osd_vol = SupplyCrateVolumeSpec {
            volume_name: "HordeCrateManager_Extinction".into(),
            crate_classes: vec!["SupplyCrate_Base_Horde_Easy_C".into()],
            max_num_crates: 1,
            delay_first_min: 1.0,
            delay_first_max: 1.0,
            interval_min: 120.0,
            interval_max: 120.0,
            instantaneous: false,
            is_artifact: false,
            spawn_points: vec![[0.0, 0.0, 0.0]],
        };
        assert!(osd_vol.is_orbital_drop());
        gp.init_cooked_world_spawners(&world, vec![osd_vol], Vec::new());

        let physics = PhysicsWorld::empty_with_fallback_floor(0.0);
        let mut spawned = None;
        for _ in 0..15 {
            let _ = world.tick(1.0);
            let ev = gp.tick_world_spawners_and_crates(&mut world, &physics, 1.0);
            if let Some(&id) = ev.spawned_crates.first() {
                spawned = Some(id);
            }
        }
        let cid = spawned.expect("OSD should spawn after post_load_gate + delay");
        let z0 = world.objects().location_of(cid).unwrap()[2];
        let _ = world.tick(1.0);
        let _ = gp.tick_world_spawners_and_crates(&mut world, &physics, 1.0);
        let z1 = world.objects().location_of(cid).unwrap()[2];
        let fall_rate = z0 - z1;
        assert!(
            (fall_rate - ORBITAL_DROP_FALL_SPEED_CM_S).abs() < 10.0,
            "OSD must fall at ~{ORBITAL_DROP_FALL_SPEED_CM_S} cm/s, got {fall_rate}"
        );
    }

    #[test]
    fn aberration_surface_drops_blocked_in_daytime_and_allowed_at_night() {
        let mut world = World::new();
        let surf_vol = SupplyCrateVolumeSpec {
            volume_name: "NE_Surface_SupplyDrop".into(),
            crate_classes: vec!["SupplyCrate_Level50_Aberrant_Surface_C".into()],
            max_num_crates: 1,
            delay_first_min: 1.0,
            delay_first_max: 1.0,
            interval_min: 120.0,
            interval_max: 120.0,
            instantaneous: false,
            is_artifact: false,
            spawn_points: vec![[0.0, 0.0, 0.0]],
        };
        assert!(surf_vol.is_aberration_surface_drop());

        let mut gp = GameplayWorld::new(ServerRules::default());
        gp.init_cooked_world_spawners(&world, vec![surf_vol], Vec::new());
        let physics = PhysicsWorld::empty_with_fallback_floor(0.0);

        // Daytime (default 07:00 = 25,200 s): BPAllowSpawningCrate blocks surface drops.
        let mut day_spawns = 0usize;
        for _ in 0..20 {
            let _ = world.tick(1.0);
            day_spawns += gp.tick_world_spawners_and_crates(&mut world, &physics, 1.0).spawned_crates.len();
        }
        assert_eq!(day_spawns, 0, "Aberration surface drops must not spawn during burning daylight");

        // Switch to night (22:00 = 79,200 s): surface drop spawns once retry timer elapses.
        gp.day_time_s = 79_200.0;
        let mut night_spawns = 0usize;
        for _ in 0..10 {
            let _ = world.tick(1.0);
            night_spawns += gp.tick_world_spawners_and_crates(&mut world, &physics, 1.0).spawned_crates.len();
        }
        assert_eq!(night_spawns, 1, "Aberration surface drop must spawn at night");
    }

    /// Stage 147-B: boot adoption takes ALL saved supply + artifact crates
    /// into their volumes (previously only artifact crates were counted,
    /// so every volume spawned a brand-new set on each boot/handover).
    /// Ticking satisfied volumes spawns zero duplicates, the world crate
    /// census is strictly conserved, and adopted crates still expire
    /// through the normal cleanup path.
    #[test]
    fn saved_supply_and_artifact_crates_adopted_at_boot_without_duplicate_spawns() {
        let mut world = World::new();
        let crate_a = world.spawn_actor("SupplyCrate_Level03_C", [1_000.0, 1_000.0, 100.0, 0.0, 0.0, 0.0]);
        let crate_b = world.spawn_actor("SupplyCrate_Level03_C", [1_100.0, 1_000.0, 100.0, 0.0, 0.0, 0.0]);
        let artifact = world.spawn_actor("ArtifactCrate_1_C", [5_000.0, 5_000.0, 100.0, 0.0, 0.0, 0.0]);
        let active_crate_census = |world: &World| {
            world
                .objects()
                .iter_ids()
                .filter(|&id| {
                    world.objects().is_active(id)
                        && world
                            .objects()
                            .class_of(id)
                            .is_some_and(|c| {
                                let l = world.names().resolve(c);
                                crate::cdo_compiler::name_has_any_token(&l, &["supplycrate", "artifactcrate"])
                            })
                })
                .count()
        };
        assert_eq!(active_crate_census(&world), 3);

        let supply_vol = SupplyCrateVolumeSpec {
            volume_name: "CrateSpawningVolume_TheIsland".into(),
            crate_classes: vec!["SupplyCrate_Level03_C".into()],
            max_num_crates: 2,
            delay_first_min: 0.5,
            delay_first_max: 0.5,
            interval_min: 300.0,
            interval_max: 300.0,
            instantaneous: true,
            is_artifact: false,
            spawn_points: vec![[1_000.0, 1_000.0, 100.0]],
        };
        let artifact_vol = SupplyCrateVolumeSpec {
            volume_name: "ArtifactCrateSpawningVolume_TheIsland".into(),
            crate_classes: vec!["ArtifactCrate_1_C".into()],
            max_num_crates: 1,
            delay_first_min: 0.5,
            delay_first_max: 0.5,
            interval_min: 300.0,
            interval_max: 300.0,
            instantaneous: true,
            is_artifact: true,
            spawn_points: vec![[5_000.0, 5_000.0, 100.0]],
        };

        let physics = PhysicsWorld::empty_with_fallback_floor(0.0);
        let mut gp = GameplayWorld::new(ServerRules::default());
        gp.init_cooked_world_spawners(&world, vec![supply_vol, artifact_vol], Vec::new());

        // All three saved crates adopted: supply pair into the supply
        // volume, artifact into the artifact volume, each registered live.
        assert_eq!(gp.crate_volumes.len(), 2);
        assert!(gp.crate_volumes[0].active_crate_ids.contains(&crate_a));
        assert!(gp.crate_volumes[0].active_crate_ids.contains(&crate_b));
        assert_eq!(gp.crate_volumes[1].active_crate_ids, vec![artifact]);
        assert_eq!(gp.active_crates.len(), 3, "every adopted crate is registered in active_crates");
        assert!(gp.active_crates.iter().any(|c| c.id == crate_a && c.volume_idx == 0));
        assert!(gp.active_crates.iter().any(|c| c.id == artifact && c.volume_idx == 1));

        // Tick well past both volumes' first-spawn delays: both volumes are
        // at their caps with adopted crates, so zero duplicates may spawn.
        let mut spawned = 0usize;
        for _ in 0..120 {
            let _ = world.tick(1.0);
            spawned += gp.tick_world_spawners_and_crates(&mut world, &physics, 1.0).spawned_crates.len();
        }
        assert_eq!(spawned, 0, "adopted crates must suppress duplicate volume spawns");
        assert_eq!(active_crate_census(&world), 3, "crate census strictly conserved");

        // Adopted crates carry a real remaining lifetime (instantaneous
        // floor is 1800 s): past it they expire through the normal despawn
        // path and leave `active_crates` (respawns, if any, are new ids).
        for _ in 0..1_900 {
            let _ = world.tick(1.0);
            let _ = gp.tick_world_spawners_and_crates(&mut world, &physics, 1.0);
        }
        assert!(!world.objects().is_active(crate_a), "adopted supply crate expires after its lifetime");
        assert!(!world.objects().is_active(crate_b), "adopted supply crate expires after its lifetime");
        assert!(!world.objects().is_active(artifact), "adopted artifact crate expires after its lifetime");
        assert!(
            gp.active_crates.iter().all(|c| c.id != crate_a && c.id != crate_b && c.id != artifact),
            "expired adopted crates leave active_crates"
        );
    }

    #[test]
    fn stock_cpp_pawn_restores_by_linked_player_data_id_without_openark_steam_id() {
        // Stock C++ save shape: `PlayerPawnTest_Female_C` keyed ONLY by
        // `LinkedPlayerDataID == <steam_id>.arkprofile`'s `PlayerDataID`, inventory component
        // attached by outer chain, items attached to it (one of them an engram entry).
        let steam_id = 76561198000000099u64;
        let player_data_id = 424_242u64;
        let loc = [1234.5f32, -678.25, 98.0, 10.0, 45.0, 0.0];

        let mut world = World::new();
        let pawn = world.spawn_actor("PlayerPawnTest_Female_C", loc);
        set_world_i64_prop(&mut world, pawn, "LinkedPlayerDataID", player_data_id as i64);
        let inv = world.spawn_actor("PrimalInventoryBP_Player_C", loc);
        assert!(world.objects_mut().set_outer(inv, pawn));
        let hatchet = world.spawn_actor("PrimalItem_WeaponStoneHatchet_C", loc);
        assert!(world.objects_mut().set_outer(hatchet, inv));
        set_world_u32_prop(&mut world, hatchet, "ItemQuantity", 1);
        set_world_i32_prop(&mut world, hatchet, "SlotIndex", 0);
        let engram = world.spawn_actor("PrimalItem_WeaponStonePick_C", loc);
        assert!(world.objects_mut().set_outer(engram, inv));
        set_world_bool_prop(&mut world, engram, "bIsEngram", true);

        let mut gp = GameplayWorld::new(ServerRules::default());
        gp.profiles.insert(
            steam_id.to_string(),
            ArkProfile::new_minimal(
                &steam_id.to_string(),
                player_data_id,
                "StockSurvivor",
                "StockSurvivor",
                Some(50_001),
                "TheIsland",
            ),
        );

        let restored = gp
            .find_saved_player(&world, steam_id)
            .expect("stock pawn must restore by LinkedPlayerDataID");
        assert_eq!(restored.existing_pawn_id, Some(pawn));
        assert_eq!(restored.existing_inv_id, Some(inv));
        assert_eq!(restored.player_data_id, Some(player_data_id));
        assert_eq!(restored.location, [loc[0], loc[1], loc[2]]);
        assert_eq!(restored.rotation, [loc[3], loc[4], loc[5]]);
        assert_eq!(restored.items.len(), 1, "engram entries must be excluded");
        assert_eq!(restored.items[0].0.class_name, "PrimalItem_WeaponStoneHatchet_C");
        assert_eq!(restored.items[0].0.quantity, 1);

        let pawn_id = gp.spawn_player_for_connection(
            &mut world,
            7,
            steam_id,
            "StockSurvivor".into(),
            NetworkGuid(700),
            NetworkGuid(701),
            [0.0, 0.0, 98.0],
        );
        assert_eq!(pawn_id, pawn, "the exact stock pawn object must be reused");
        assert_eq!(
            prop_u64_value(&world, pawn, "LinkedPlayerDataID"),
            Some(player_data_id),
            "spawn must preserve the stock PlayerDataID, not overwrite it with the SteamID"
        );
        assert_eq!(gp.players[&7].inventory.items.len(), 1);
        assert_eq!(
            gp.players[&7].inventory.items[0].class_name,
            "PrimalItem_WeaponStoneHatchet_C"
        );

        // Re-save keeps `LinkedPlayerDataID`, `bIsSleeping=true`, and stock item/engram objects
        // intact in place so Stock C++ re-possesses the exact body and inventory on `Rust -> C++`.
        gp.persist_player_to_world_and_profile(&mut world, 7, "TheIsland");
        assert_eq!(
            prop_u64_value(&world, pawn, "LinkedPlayerDataID"),
            Some(player_data_id),
            "persist must keep the stock PlayerDataID on Rust -> C++ save"
        );
        assert_eq!(
            world.objects().get_bool(pawn, world.names(), "bIsSleeping"),
            Some(true),
            "persist must mark saved pawn sleeping so Stock C++ HandleNewPlayer wakes it"
        );
        assert!(
            world.objects().is_active(hatchet),
            "existing stock PrimalItem object must be preserved in place"
        );
        assert!(
            world.objects().is_active(engram),
            "engram PrimalItem object must never be destroyed on persist"
        );
    }
}
