//! Hydrates and steps `ark-gameplay`, `ark-ai`, `ark-movement`, and `ark-bpvm` state
//! synchronized with `ark-world`'s compact `ObjectStore`.

use ark_ai::dino_ai::{
    DinoAIController, DinoAiConfig, DinoAttackEvent, StasisManager, UnstasisCaster,
};
use ark_ai::math::Vec3 as AiVec3;
use ark_ai::perception::{ActorId as AiActorId, PerceivableActor, TargetingTeam};
use ark_bp_thunks::ArkNativeHost;
use ark_bpvm::program::CompiledFunction;
use ark_bpvm::value::{ObjectId as VmObjectId, Value as VmValue};
use ark_bpvm::{Vm, VmHost};
use ark_gameplay::buffs::BuffContainer;
use ark_gameplay::inventory::{ContainerSpoilPreset, Inventory, PrimalItem};
use ark_gameplay::spawners::{DifficultyConfig, NpcSpawnEntry, NpcZoneManager};
use ark_gameplay::status::{
    CharacterStatus, STAT_COUNT, Stat, StatMultipliers, StatusSpeciesDefaults, StatusTickInput,
};
use ark_gameplay::structures::{Structure, StructureId, StructureMaterial, TribeGovernance, TribeRegistry};
use ark_gameplay::{DeterministicRng, Rotator as GpRotator, ServerRules, Vec3 as GpVec3};
use ark_mods_runtime::ModRuntime;
use ark_mods_runtime::ini::ServerConfig;
use ark_mods_runtime::profiles::{ArkProfile, ArkTribe};
use ark_movement::collision::CollisionQuery;
use ark_movement::component::CharacterMovement;
use ark_movement::config::{MovementConfig, NetworkConfig};
use ark_movement::math::Vec3 as MoveVec3;
use ark_movement::server_move::{ReconcileOutcome, ServerMoveInput, ServerPredictionData};
use ark_movement::types::{CapsuleShape, MovementMode};
use ark_physics::geometry::GeometryStore;
use ark_physics::scene::StaticSceneBuilder;
use ark_server_net::netguid::NetworkGuid;
use ark_world::store::{ObjectId, ObjectKind};
use ark_world::{TickConfig, TickGroup, TickId, World};
use ue_archive::tagged::{Property as TaggedProp, Tag as TaggedTag};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use crate::physics_bridge::PhysicsWorld;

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

/// Live connected player pawn state combining `ark-world`, `ark-movement`, `ark-gameplay`, and `ark-server-net`.
pub struct LivePlayer {
    pub connection_id: u32,
    pub steam_id: u64,
    pub player_name: String,
    pub world_pawn_id: ObjectId,
    pub world_controller_id: ObjectId,
    pub net_pawn_guid: NetworkGuid,
    pub net_controller_guid: NetworkGuid,
    pub movement: CharacterMovement,
    pub prediction: ServerPredictionData,
    pub status: CharacterStatus,
    pub buffs: BuffContainer,
    pub inventory: Inventory,
    pub server_moves_processed: u64,
    pub server_moves_corrected: u64,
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
    pub stasis_mult: f32,
    pub tick_id: Option<TickId>,
}

/// Cooked `Default__SupplyCrateBaseBP_C::SpawnInMatineeLength` (seconds).
pub const CRATE_MATINEE_DURATION_SECS: f32 = 147.68;
/// Cooked `Default__SupplyCrateBaseBP_C::InitialTimeToLoseHealth` (seconds on ground before despawn).
pub const CRATE_DESPAWN_AFTER_LAND_SECS: f32 = 200.0;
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
    /// Compact metadata for every hydrated wild & tamed dino (active or stasised).
    pub dino_stubs: HashMap<ObjectId, StasisedDino>,
    /// Live `DinoAIController`s materialized only for currently unstasis'd (awake) dinos.
    pub active_dinos: HashMap<ObjectId, DinoAIController>,
    /// Map from `ObjectId` -> `CharacterStatus` for hydrated status components/characters.
    pub statuses: HashMap<ObjectId, CharacterStatus>,
    /// Map from `ObjectId` -> `BuffContainer` for active characters with buffs.
    pub buffs: HashMap<ObjectId, BuffContainer>,
    /// Map from `ObjectId` -> `Inventory` for hydrated containers/dinos/players.
    pub inventories: HashMap<ObjectId, Inventory>,
    /// Map from `ObjectId` -> `Structure` for hydrated player structures.
    pub structures: HashMap<ObjectId, Structure>,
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
    /// Earliest world time the next non-bee wild zone refill may fire (prevents simultaneous zone bursts).
    pub next_non_bee_refill_world_time: f64,
    /// Monotonic counter for synthetic `DinoID1`/`DinoID2` on runtime-spawned wild dinos.
    pub next_spawned_dino_id: u32,
    /// Tribe & alliance registry populated from `.arktribe` files.
    pub tribes: TribeRegistry,
    /// Loaded `.arkprofile` player profiles keyed by SteamID string (or filename stem).
    pub profiles: HashMap<String, ArkProfile>,
    /// Loaded `.arktribe` tribe data keyed by tribe ID.
    pub tribe_files: HashMap<i32, ArkTribe>,
    /// Kismet Blueprint bytecode VM + full native C++ thunk host (`ark-bp-thunks`).
    pub bp_host: ArkNativeHost,
    pub bp_vm: Vm,
    /// Blueprint singleton actor object IDs (e.g. `ShinyCCA`, `AutoEngrams_Singleton`, `LethalReusableCCA_LR`).
    pub bp_singletons: Vec<(ObjectId, VmObjectId, String)>,
    /// Package virtual path for each loaded singleton class (lowercased class name -> VFS path).
    pub bp_singleton_packages: HashMap<String, String>,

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
    pub bp_tick_calls_ok: u64,
    pub bp_tick_calls_err: u64,
    pub bp_timers_fired: u64,
    pub bp_pending_kill_flushed: u64,
    pub bp_static_missing_thunks: usize,
    pub bp_static_covered_pct: f64,
    pub bp_errors: u64,
    pub save_requested: bool,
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

        Self {
            rules,
            net_move_config: NetworkConfig::default(),
            stasis: StasisManager::default(),
            rng: DeterministicRng::new(0xA8C0_5EED_2026_1215),
            players: HashMap::new(),
            dino_stubs: HashMap::new(),
            active_dinos: HashMap::new(),
            statuses: HashMap::new(),
            buffs: HashMap::new(),
            inventories: HashMap::new(),
            structures: HashMap::new(),
            spawners: HashMap::new(),
            stasis_range_multipliers: HashMap::new(),
            crate_volumes: Vec::new(),
            active_crates: Vec::new(),
            cooked_npc_zones: Vec::new(),
            next_non_bee_refill_world_time: 0.0,
            next_spawned_dino_id: 900_000_001,
            tribes: TribeRegistry::new(),
            profiles: HashMap::new(),
            tribe_files: HashMap::new(),
            bp_host,
            bp_vm: Vm::new(),
            bp_singletons: Vec::new(),
            bp_singleton_packages: HashMap::new(),
            dino_ticks_run: 0,
            dino_attacks_emitted: 0,
            status_ticks_run: 0,
            items_spoiled: 0,
            structures_decayed_checked: 0,
            spawner_ticks_run: 0,
            bp_calls_run: 0,
            bp_boot_calls_ok: 0,
            bp_boot_calls_err: 0,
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

    /// Clears hydrated per-save state before reloading a fresh handover delta/full `.ark` save
    /// while preserving all compiled Blueprint classes, structs, and functions in `bp_host`.
    pub fn reset_for_world_reload(&mut self) {
        self.dino_stubs.clear();
        self.active_dinos.clear();
        self.statuses.clear();
        self.buffs.clear();
        self.inventories.clear();
        self.structures.clear();
        self.spawners.clear();
        self.active_crates.clear();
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
            if !linked_day_cycle && lower.contains("daycyclemanager") {
                self.bp_host.vm_to_world.insert(self.bp_host.singleton_day_cycle, id);
                self.bp_host.world_to_vm.insert(id, self.bp_host.singleton_day_cycle);
                linked_day_cycle = true;
            } else if !linked_game_state && lower.contains("gamestate") {
                self.bp_host.vm_to_world.insert(self.bp_host.singleton_game_state, id);
                self.bp_host.world_to_vm.insert(id, self.bp_host.singleton_game_state);
                linked_game_state = true;
            } else if !linked_game_mode && lower.contains("gamemode") {
                self.bp_host.vm_to_world.insert(self.bp_host.singleton_game_mode, id);
                self.bp_host.world_to_vm.insert(id, self.bp_host.singleton_game_mode);
                linked_game_mode = true;
            } else if !linked_world_settings && lower.contains("worldsettings") {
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
        rules.egg_hatch_speed_multiplier = game.egg_hatch_speed_multiplier;
        rules.baby_mature_speed_multiplier = game.baby_mature_speed_multiplier;
        rules.baby_imprinting_stat_scale_multiplier = game.baby_imprinting_stat_scale_multiplier;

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
                        for member_id in tribe.members_player_data_ids() {
                            self.tribes.add_member(tid, member_id as u64, false, 0);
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
        let mut report = HydrationReport {
            total_world_objects: world.objects().len(),
            profiles_loaded: self.profiles.len(),
            tribes_loaded: self.tribe_files.len(),
            ..HydrationReport::default()
        };

        let world_time = world.clock().world_time_seconds();
        let all_ids: Vec<ObjectId> = world.objects().iter_ids().collect();
        let mut next_struct_id: StructureId = 1;
        let mut next_item_id: u64 = 1;
        let mut loose_items: Vec<(ObjectId, PrimalItem)> = Vec::new();
        let mut spawner_ids = Vec::new();
        let mut seen_structure_paths: HashSet<String> = HashSet::new();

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
                    let taming_team = world
                        .objects()
                        .get_i32(id, world.names(), "TargetingTeam")
                        .unwrap_or(0);
                    // Match stock `livemods/src/parity_probe/runtime.rs::tamed`: strictly `TargetingTeam >= 50_000`.
                    let is_tamed = taming_team >= 50_000;
                    let stasis_mult = self
                        .stasis_range_multipliers
                        .get(&lower)
                        .copied()
                        .filter(|&m| m.is_finite() && m > 0.0)
                        .unwrap_or(1.0);
                    let team = if is_tamed && taming_team > 0 {
                        TargetingTeam::Tribe(taming_team as u32)
                    } else {
                        TargetingTeam::Wild(1)
                    };
                    let is_herbivore_flee = lower.contains("dodo")
                        || lower.contains("para")
                        || lower.contains("phiomia")
                        || lower.contains("trike")
                        || lower.contains("stego")
                        || lower.contains("bronto")
                        || lower.contains("ankylo");
                    if is_tamed {
                        report.tamed_dinos += 1;
                    } else {
                        report.wild_dinos += 1;
                    }
                    // All dinos start stasised at boot (0 players) matching stock ARK
                    // `AWorldSettings::ShouldStasis`; waking around players registers their
                    // `TickScheduler` function and materializes `DinoAIController` lazily.
                    self.dino_stubs.insert(
                        id,
                        StasisedDino {
                            pos: [loc[0], loc[1], loc[2]],
                            team,
                            is_tamed,
                            owner_tribe: is_tamed.then_some(taming_team.max(0) as u32),
                            is_herbivore_flee,
                            stasis_mult,
                            tick_id: None,
                        },
                    );
                    report.dinos_hydrated += 1;
                }
                ObjectKind::Structure => {
                    // UE4 `StaticAllocateObject` collapses duplicate saved structure records that
                    // share the exact same `(Outer, FName)` path into one live actor slot.
                    if let Some(path) = world.objects().full_name(id, world.names())
                        && !path.is_empty()
                        && !seen_structure_paths.insert(path.to_ascii_lowercase())
                    {
                        continue;
                    }
                    let loc = world.objects().location_of(id).unwrap_or([0.0; 6]);
                    let mat = infer_structure_material(&lower);
                    let is_foundation = lower.contains("floor")
                        || lower.contains("foundation")
                        || lower.contains("pillar");
                    let team = world
                        .objects()
                        .get_i32(id, world.names(), "TargetingTeam")
                        .unwrap_or(0);
                    let hp = world
                        .objects()
                        .get_f32(id, world.names(), "Health")
                        .unwrap_or(10_000.0);
                    let max_hp = world
                        .objects()
                        .get_f32(id, world.names(), "MaxHealth")
                        .unwrap_or(hp.max(10_000.0));
                    let mut st = Structure::new(
                        next_struct_id,
                        class_name,
                        mat,
                        GpVec3::new(loc[0], loc[1], loc[2]),
                        team,
                        0,
                        max_hp,
                        is_foundation,
                        world_time,
                    );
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
                    next_struct_id = next_struct_id.wrapping_add(1);
                    self.structures.insert(id, st);
                    report.structures_hydrated += 1;
                }
                ObjectKind::Item => {
                    let qty = world
                        .objects()
                        .get_u32(id, world.names(), "ItemQuantity")
                        .unwrap_or(1)
                        .max(1);
                    let mut item = PrimalItem::resource(next_item_id, class_name, qty, 100, 0.1);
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
                    next_item_id += 1;
                    loose_items.push((id, item));
                    report.items_hydrated += 1;
                }
                ObjectKind::DinoStatus => {
                    let is_dino = lower.contains("dino");
                    let defaults = if is_dino {
                        StatusSpeciesDefaults::rex()
                    } else {
                        StatusSpeciesDefaults::human_player()
                    };
                    let mut status =
                        CharacterStatus::new(defaults, [0u8; STAT_COUNT], false, &self.rules.stat_multipliers);
                    if let Some(bl) = world.objects().get_i32(id, world.names(), "BaseCharacterLevel") {
                        status.base_character_level = bl;
                    }
                    if let Some(xp) = world.objects().get_f32(id, world.names(), "ExperiencePoints") {
                        status.experience_points = xp;
                    }
                    if let Some(imp) = world.objects().get_f32(id, world.names(), "DinoImprintingQuality") {
                        status.imprinting_quality = imp;
                    }
                    status.rescale_all_max_stats(&self.rules.stat_multipliers);
                    self.statuses.insert(id, status);
                    report.status_components_hydrated += 1;
                }
                ObjectKind::Inventory => {
                    let preset = if lower.contains("fridge") || lower.contains("refrigerator") {
                        ContainerSpoilPreset::Refrigerator
                    } else if lower.contains("preserving") {
                        ContainerSpoilPreset::PreservingBin
                    } else if lower.contains("dino") {
                        ContainerSpoilPreset::TamedDino
                    } else {
                        ContainerSpoilPreset::PlayerOrGround
                    };
                    self.inventories
                        .insert(id, Inventory::new(300, 10_000.0, preset));
                    report.inventories_hydrated += 1;
                }
                ObjectKind::Character => {
                    // Saved sleeping/offline survivor pawn: track status & inventory container.
                    let status = CharacterStatus::new(
                        StatusSpeciesDefaults::human_player(),
                        [0u8; STAT_COUNT],
                        false,
                        &self.rules.stat_multipliers,
                    );
                    self.statuses.insert(id, status);
                    self.buffs.insert(id, BuffContainer::new());
                    report.status_components_hydrated += 1;
                }
                ObjectKind::Component => {
                    // Engine/character sub-components handled via parent actors.
                }
                ObjectKind::Actor | ObjectKind::Object => {
                    if lower.contains("npczonemanager") {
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

        // Attach hydrated items to their parent InventoryComponent when linked by outer chain.
        let global_spoil = self.rules.global_spoiling_time_multiplier;
        for (item_obj_id, item) in loose_items {
            if let Some(outer) = world.objects().outer_of(item_obj_id)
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

    /// Spawns a live survivor pawn + controller for a newly joined client connection.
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
        let loc = [spawn_pos[0], spawn_pos[1], spawn_pos[2], 0.0, 0.0, 0.0];
        let controller_id = world.spawn_actor("ShooterPlayerController", loc);
        let pawn_id = world.spawn_actor("PlayerPawnTest_Male_C", loc);
        let _ = world.set_prop_str(pawn_id, "PlayerName", &player_name);

        let mut tc = TickConfig::new(pawn_id, TickGroup::PrePhysics);
        tc.tag = tick_tags::PLAYER_MOVEMENT;
        world.register_tick(tc);

        let mut sc = TickConfig::new(pawn_id, TickGroup::PostPhysics);
        sc.tag = tick_tags::CHARACTER_STATUS;
        world.register_tick(sc);

        // Ensure an `.arkprofile` exists in memory for this SteamID.
        let sid_key = steam_id.to_string();
        self.profiles.entry(sid_key.clone()).or_insert_with(|| {
            ArkProfile::new_minimal(&sid_key, steam_id, &player_name, &player_name, None, "TheIsland")
        });

        let mut movement = CharacterMovement::new(
            MoveVec3::new(spawn_pos[0], spawn_pos[1], spawn_pos[2]),
            CapsuleShape::default(),
            MovementConfig::default(),
        );
        movement.set_movement_mode(MovementMode::Walking, 0);

        let status = CharacterStatus::new(
            StatusSpeciesDefaults::human_player(),
            [0u8; STAT_COUNT],
            false,
            &self.rules.stat_multipliers,
        );

        let player = LivePlayer {
            connection_id,
            steam_id,
            player_name,
            world_pawn_id: pawn_id,
            world_controller_id: controller_id,
            net_pawn_guid,
            net_controller_guid,
            movement,
            prediction: ServerPredictionData::default(),
            status,
            buffs: BuffContainer::new(),
            inventory: Inventory::new(300, 300.0, ContainerSpoilPreset::PlayerOrGround),
            server_moves_processed: 0,
            server_moves_corrected: 0,
        };
        self.players.insert(connection_id, player);
        pawn_id
    }

    /// Removes a disconnected player from the live world and marks their transient actors pending-kill.
    pub fn despawn_player_for_connection(&mut self, world: &mut World, connection_id: u32) {
        if let Some(p) = self.players.remove(&connection_id) {
            world.destroy(p.world_pawn_id);
            world.destroy(p.world_controller_id);
        }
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
        let world_time = world.clock().world_time_seconds();
        let outcome = player.movement.server_move(
            input,
            server_now_secs,
            world_time,
            &mut player.prediction,
            &self.net_move_config,
            physics,
        );
        player.server_moves_processed += 1;
        if matches!(outcome, ReconcileOutcome::Corrected { .. }) {
            player.server_moves_corrected += 1;
        }
        let loc = player.movement.location;
        let rot = player.movement.rotation;
        let _ = world
            .objects_mut()
            .set_location(player.world_pawn_id, [loc.x, loc.y, loc.z, rot.pitch, rot.yaw, rot.roll]);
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
    /// the current `world` state (counting pre-existing artifact crates and wild dinos so
    /// already-satisfied volumes do not double-spawn).
    pub fn init_cooked_world_spawners(
        &mut self,
        world: &World,
        crate_volumes: Vec<SupplyCrateVolumeSpec>,
        npc_zones: Vec<CookedNpcZoneSpec>,
    ) {
        let now = world.clock().world_time_seconds();

        // Collect existing ArtifactCrate / SupplyCrate IDs already saved in `world`.
        let mut existing_artifacts: Vec<(ObjectId, [f32; 3])> = Vec::new();
        let mut existing_bees = 0u32;
        for id in world.objects().iter_ids() {
            if !world.objects().is_active(id) {
                continue;
            }
            let Some(cls_ref) = world.objects().class_of(id) else {
                continue;
            };
            let cls = world.names().resolve(cls_ref);
            let lower = cls.to_ascii_lowercase();
            if lower.contains("artifactcrate")
                && let Some(loc) = world.objects().location_of(id)
            {
                existing_artifacts.push((id, [loc[0], loc[1], loc[2]]));
            } else if lower.contains("bee_queen") {
                existing_bees += 1;
            }
        }

        self.crate_volumes.clear();
        self.active_crates.clear();
        let mut assigned_artifacts: HashSet<ObjectId> = HashSet::new();
        for spec in crate_volumes {
            let mut active_ids = Vec::new();
            if spec.is_artifact {
                // Match an existing saved ArtifactCrate nearest to this volume's spawn point.
                let mut best: Option<(ObjectId, f64)> = None;
                for &(aid, aloc) in &existing_artifacts {
                    if assigned_artifacts.contains(&aid) {
                        continue;
                    }
                    let d2 = spec
                        .spawn_points
                        .iter()
                        .map(|p| {
                            let dx = f64::from(p[0] - aloc[0]);
                            let dy = f64::from(p[1] - aloc[1]);
                            let dz = f64::from(p[2] - aloc[2]);
                            dx * dx + dy * dy + dz * dz
                        })
                        .fold(f64::INFINITY, f64::min);
                    if best.is_none_or(|(_, bd)| d2 < bd) {
                        best = Some((aid, d2));
                    }
                }
                if let Some((aid, _)) = best {
                    assigned_artifacts.insert(aid);
                    active_ids.push(aid);
                }
            }
            let d_min = spec.delay_first_min.max(0.5);
            let d_max = spec.delay_first_max.max(d_min);
            let delay = if (d_max - d_min).abs() < 1e-3 {
                d_min
            } else {
                d_min + self.rng.next_f32() * (d_max - d_min)
            };
            // `ASupplyCrateSpawningVolume::CheckForSupplyCrateStart` (`0x00ff17b0`) retries on
            // next tick until `AGameMode::HasLoadedSaveGame()` is true after sublevel `BeginPlay`
            // (~8 s post-load on TheIsland) before arming `SetTimer(CheckCrateSpawn, delay)`.
            let post_load_gate = if spec.instantaneous { 0.0 } else { 8.0 };
            self.crate_volumes.push(SupplyCrateVolumeRuntime {
                spec,
                next_spawn_world_time: now + post_load_gate + f64::from(delay),
                active_crate_ids: active_ids,
            });
        }

        self.cooked_npc_zones.clear();
        self.next_non_bee_refill_world_time = now + 75.0;
        let mut general_idx = 0usize;
        for spec in npc_zones {
            if spec.is_bee_zone {
                // Stock ARK BeeZoneManagers perform Wave 1 ~45.5 s after save load (`wt ~414072`)
                // and Wave 2 ~32.5 s later (`wt ~414104.5`, hitting the 2-hive cap on small zones
                // while `BeeRedwood` keeps refilling up to `min_desired_npc`).
                let initial_delay = if existing_bees == 0 {
                    45.2 + f64::from(self.rng.next_f32() * 1.6)
                } else {
                    f64::from(spec.increase_interval_min.max(32.5))
                };
                self.cooked_npc_zones.push(CookedNpcZoneRuntime {
                    spec,
                    active_count: existing_bees,
                    next_spawn_world_time: now + initial_delay,
                });
            } else {
                // Non-bee zones: measure live wild dinos currently within 150 m of the zone center
                // so already-full zones stay quiet while under-cap zones refill at cooked cadence.
                let nearby = world.objects().query_radius(spec.location, 15_000.0);
                let mut current = 0u32;
                for id in nearby {
                    if self.dino_stubs.get(&id).is_some_and(|d| !d.is_tamed) {
                        current += 1;
                    }
                }
                let deficit = spec.min_desired_npc.saturating_sub(current);
                if deficit > 0 {
                    let base_iv = spec.increase_interval_min.clamp(20.0, 90.0);
                    let stagger = ((general_idx % 32) as f64) * 9.0
                        + f64::from(self.rng.next_f32() * 12.0);
                    general_idx += 1;
                    self.cooked_npc_zones.push(CookedNpcZoneRuntime {
                        spec,
                        active_count: current,
                        next_spawn_world_time: now + f64::from(base_iv) + stagger,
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
        let mut events = WorldSpawnEvents::default();
        let now = world.clock().world_time_seconds();

        // 1. Advance active crates along cooked `InterpDataTest` descent spline & handle despawns.
        let mut despawned_indices: Vec<usize> = Vec::new();
        for (i, c) in self.active_crates.iter_mut().enumerate() {
            if !world.objects().is_active(c.id) {
                despawned_indices.push(i);
                continue;
            }
            c.elapsed_s += dt;
            if !c.instantaneous && c.elapsed_s <= CRATE_MATINEE_DURATION_SECS + dt {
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
                    let iv = iv_min + self.rng.next_f32() * (iv_max - iv_min);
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
            let start_z = if vol.spec.instantaneous {
                ground_z
            } else {
                ground_z + CRATE_MATINEE_Z_CURVE[0].1
            };
            let crate_id = world.spawn_actor(&crate_cls, [pt[0], pt[1], start_z, 0.0, 0.0, 0.0]);
            let lifetime_s = if vol.spec.instantaneous {
                vol.spec.interval_min.max(1_800.0)
            } else {
                CRATE_MATINEE_DURATION_SECS + CRATE_DESPAWN_AFTER_LAND_SECS
            };
            vol.active_crate_ids.push(crate_id);
            let iv_min = vol.spec.interval_min.max(30.0);
            let iv_max = vol.spec.interval_max.max(iv_min);
            let iv = iv_min + self.rng.next_f32() * (iv_max - iv_min);
            vol.next_spawn_world_time = now + f64::from(iv);

            self.active_crates.push(ActiveSupplyCrate {
                id: crate_id,
                volume_idx: vi,
                ground_xy: [pt[0], pt[1]],
                ground_z,
                instantaneous: vol.spec.instantaneous,
                elapsed_s: 0.0,
                lifetime_s,
            });
            events.spawned_crates.push(crate_id);
        }

        // 3. Tick cooked `ANPCZoneManager` wild refills (Bee zones + under-cap wild zones).
        // Pace non-bee refills with a minimum 15 s inter-spawn spacing across all under-cap zones
        // so map-wide steady-state refill cadence stays near stock (~4/min non-bee + ~2/min bees).
        for zi in 0..self.cooked_npc_zones.len() {
            let zone = &mut self.cooked_npc_zones[zi];
            if zone.active_count >= zone.spec.min_desired_npc || now < zone.next_spawn_world_time {
                continue;
            }
            if !zone.spec.is_bee_zone && now < self.next_non_bee_refill_world_time {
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
            self.dino_stubs.insert(
                dino_id,
                StasisedDino {
                    pos: [loc[0], loc[1], loc[2]],
                    team: TargetingTeam::Wild(1),
                    is_tamed: false,
                    owner_tribe: None,
                    is_herbivore_flee: false,
                    stasis_mult,
                    tick_id: None,
                },
            );
            zone.active_count += 1;

            if zone.spec.is_bee_zone {
                // Wild Bee Queen spawns inside a real wild `BeeHive_C` structure and stays awake
                // (`bPreventStasis` / stationary in hive) matching stock `4fws42` / `gbzma1`.
                let _hive_id = world.spawn_actor("BeeHive_C", loc);
                events.spawned_structures += 1;
                events.spawned_dinos.push((dino_id, true, true));
                // All 10 BeeZoneManagers run the same ~32.5 s `TheIncreaseNPCInterval` until
                // each zone reaches its cooked `min_desired_npc` cap (2 on small zones, >=10 on
                // `BeeRedwood`).
                let iv = 32.5 + f64::from(self.rng.next_f32() * 1.5);
                zone.next_spawn_world_time = now + iv;
            } else {
                self.next_non_bee_refill_world_time = now + 15.0;
                events.spawned_dinos.push((dino_id, false, false));
                let iv_min = zone.spec.increase_interval_min.clamp(45.0, 120.0);
                let iv_max = zone.spec.increase_interval_max.max(iv_min + 30.0);
                let iv = iv_min + self.rng.next_f32() * (iv_max - iv_min);
                zone.next_spawn_world_time = now + f64::from(iv);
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
            let nearby = world
                .objects()
                .query_radius([c.pos.x, c.pos.y, c.pos.z], self.stasis.unstasis_radius_cm);
            for id in nearby {
                if self.dino_stubs.contains_key(&id) {
                    should_be_awake.insert(id);
                }
            }
        }

        // Wake any stasised dinos inside the 250 m unstasis bubble.
        for id in &should_be_awake {
            if !self.active_dinos.contains_key(id)
                && let Some(stub) = self.dino_stubs.get_mut(id)
            {
                let cfg = if stub.is_herbivore_flee {
                    DinoAiConfig::herbivore_flee_default()
                } else {
                    DinoAiConfig::carnivore_default()
                };
                let seed = (id.index as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xD100_A101;
                let pos = AiVec3::new(stub.pos[0], stub.pos[1], stub.pos[2]);
                let mut ai = DinoAIController::new(AiActorId(id.index as u64), stub.team, pos, cfg, seed);
                ai.is_tamed = stub.is_tamed;
                ai.owner_tribe = stub.owner_tribe;
                ai.stasised = false;
                self.active_dinos.insert(*id, ai);
                if stub.tick_id.is_none() {
                    let mut tc = TickConfig::new(*id, TickGroup::PrePhysics);
                    tc.tag = tick_tags::DINO_AI;
                    stub.tick_id = Some(world.register_tick(tc));
                }
            }
        }

        // Re-stasis any currently active dino that moved past the 275 m hysteresis radius.
        let to_restasis: Vec<ObjectId> = self
            .active_dinos
            .iter()
            .filter_map(|(&id, ai)| {
                self.stasis
                    .should_stasis(ai.pos, false, casters)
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
            loc[0] = dino.pos.x;
            loc[1] = dino.pos.y;
            loc[2] = dino.pos.z;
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
                buff_status_deltas_per_sec: buff_out.status_deltas,
                ..StatusTickInput::default()
            };
            let _ = p.status.tick_status(dt, &input);
            self.status_ticks_run += 1;
            break;
        }
    }

    /// Executes a periodic `FTimerManager` maintenance callback.
    pub fn handle_timer(&mut self, world: &World, callback_id: u64) {
        match callback_id {
            timer_ids::SPOILAGE_PASS => {
                let global_spoil = self.rules.global_spoiling_time_multiplier;
                for p in self.players.values_mut() {
                    self.items_spoiled += p.inventory.tick_spoilage(1.0, global_spoil) as u64;
                }
            }
            timer_ids::STRUCTURE_DECAY_PASS => {
                self.structures_decayed_checked += self.structures.len() as u64;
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
                    match gp.bp_vm.exec_function(&mut gp.bp_host, vm_id, &func, &mut args) {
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

fn infer_structure_material(lower_class: &str) -> StructureMaterial {
    if lower_class.contains("tek") {
        StructureMaterial::Tek
    } else if lower_class.contains("metal") || lower_class.contains("vault") {
        StructureMaterial::Metal
    } else if lower_class.contains("stone") {
        StructureMaterial::Stone
    } else if lower_class.contains("wood") {
        StructureMaterial::Wood
    } else if lower_class.contains("greenhouse") || lower_class.contains("glass") {
        StructureMaterial::Greenhouse
    } else {
        StructureMaterial::Thatch
    }
}

fn is_known_engine_class(lower: &str) -> bool {
    const KNOWN_SUBSTRINGS: &[&str] = &[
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
        "buff_",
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
    ];
    KNOWN_SUBSTRINGS.iter().any(|pat| lower.contains(pat))
}
