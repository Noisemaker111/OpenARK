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

mod harvest;
pub use harvest::*;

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
        let max_hp = sfacts.max_health.unwrap_or(match mat {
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

}

mod world_props;
pub use world_props::*;

mod recipes;
#[cfg(test)]
mod tests;
pub use recipes::*;


mod players;
mod spawners;
mod hydrate;
mod bp_tick;
mod crafting_harvest;
mod tribes_taming;
