//! Hydrates and steps `ark-gameplay`, `ark-ai`, `ark-movement`, and `ark-bpvm` state
//! synchronized with `ark-world`'s compact `ObjectStore`.

use ark_ai::dino_ai::{
    DinoAIController, DinoAiConfig, DinoAttackEvent, StasisManager, UnstasisCaster,
};
use ark_ai::math::Vec3 as AiVec3;
use ark_ai::perception::{ActorId as AiActorId, PerceivableActor, TargetingTeam};
use ark_bpvm::host::MemoryHost;
use ark_bpvm::value::{ObjectId as VmObjectId, Value as VmValue};
use ark_bpvm::Vm;
use ark_gameplay::buffs::BuffContainer;
use ark_gameplay::inventory::{ContainerSpoilPreset, Inventory, PrimalItem};
use ark_gameplay::spawners::{DifficultyConfig, NpcSpawnEntry, NpcZoneManager};
use ark_gameplay::status::{
    CharacterStatus, STAT_COUNT, Stat, StatMultipliers, StatusSpeciesDefaults, StatusTickInput,
};
use ark_gameplay::structures::{Structure, StructureId, StructureMaterial, TribeGovernance, TribeRegistry};
use ark_gameplay::{DeterministicRng, Rotator as GpRotator, ServerRules, Vec3 as GpVec3};
use ark_mods_runtime::ini::ServerConfig;
use ark_mods_runtime::profiles::{ArkProfile, ArkTribe};
use ark_movement::component::CharacterMovement;
use ark_movement::config::{MovementConfig, NetworkConfig};
use ark_movement::math::Vec3 as MoveVec3;
use ark_movement::server_move::{ReconcileOutcome, ServerMoveInput, ServerPredictionData};
use ark_movement::types::{CapsuleShape, MovementMode};
use ark_server_net::netguid::NetworkGuid;
use ark_world::store::{ObjectId, ObjectKind};
use ark_world::{TickConfig, TickGroup, TickId, World};
use std::collections::{BTreeMap, HashMap, HashSet};

use crate::physics_bridge::PhysicsWorld;

/// Well-known `TickScheduler` callback tags distinguishing subsystem tick registrations.
pub mod tick_tags {
    pub const DINO_AI: u32 = 1;
    pub const PLAYER_MOVEMENT: u32 = 2;
    pub const CHARACTER_STATUS: u32 = 3;
    pub const BLUEPRINT_SINGLETON: u32 = 4;
}

/// Well-known `FTimerManager` callback IDs for periodic world maintenance.
pub mod timer_ids {
    pub const SPOILAGE_PASS: u64 = 1001;
    pub const STRUCTURE_DECAY_PASS: u64 = 1002;
    pub const SPAWNER_REPLENISH: u64 = 1003;
    pub const AUTO_SAVE: u64 = 1004;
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
    pub tick_id: Option<TickId>,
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
    /// Tribe & alliance registry populated from `.arktribe` files.
    pub tribes: TribeRegistry,
    /// Loaded `.arkprofile` player profiles keyed by SteamID string (or filename stem).
    pub profiles: HashMap<String, ArkProfile>,
    /// Loaded `.arktribe` tribe data keyed by tribe ID.
    pub tribe_files: HashMap<i32, ArkTribe>,
    /// Kismet Blueprint bytecode VM + loaded mod/core class host.
    pub bp_host: MemoryHost,
    pub bp_vm: Vm,
    /// Blueprint singleton actor object IDs (e.g. `ShinyCCA`, `SPlusGlobalActor`).
    pub bp_singletons: Vec<(ObjectId, VmObjectId, String)>,

    // Runtime counters for telemetry
    pub dino_ticks_run: u64,
    pub dino_attacks_emitted: u64,
    pub status_ticks_run: u64,
    pub items_spoiled: u64,
    pub structures_decayed_checked: u64,
    pub spawner_ticks_run: u64,
    pub bp_calls_run: u64,
    pub bp_errors: u64,
    pub save_requested: bool,
}

impl GameplayWorld {
    pub fn new(rules: ServerRules) -> Self {
        let mut bp_host = MemoryHost::new();
        bp_host.fail_on_assert = false;
        register_native_server_thunks(&mut bp_host);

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
            tribes: TribeRegistry::new(),
            profiles: HashMap::new(),
            tribe_files: HashMap::new(),
            bp_host,
            bp_vm: Vm::new(),
            bp_singletons: Vec::new(),
            dino_ticks_run: 0,
            dino_attacks_emitted: 0,
            status_ticks_run: 0,
            items_spoiled: 0,
            structures_decayed_checked: 0,
            spawner_ticks_run: 0,
            bp_calls_run: 0,
            bp_errors: 0,
            save_requested: false,
        }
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
                    let is_tamed = taming_team >= 50_000
                        || world
                            .objects()
                            .get_str(id, world.names(), "TamerString")
                            .is_some();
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
                            tick_id: None,
                        },
                    );
                    report.dinos_hydrated += 1;
                }
                ObjectKind::Structure => {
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

    /// Ticks any registered Blueprint world singleton actor's `ReceiveTick` function if compiled.
    pub fn tick_bp_singletons(&mut self, dt: f32) {
        let singletons: Vec<(VmObjectId, String)> = self
            .bp_singletons
            .iter()
            .map(|(_, vm_id, cls)| (*vm_id, cls.clone()))
            .collect();
        for (vm_id, cls) in singletons {
            let func = self
                .bp_host
                .classes
                .get(&cls.to_ascii_lowercase())
                .and_then(|c| c.functions.get("receivetick").cloned());
            if let Some(f) = func {
                self.bp_calls_run += 1;
                let mut args = [VmValue::Float(dt)];
                if self
                    .bp_vm
                    .exec_function(&mut self.bp_host, vm_id, &f, &mut args)
                    .is_err()
                {
                    self.bp_errors += 1;
                }
            }
        }
    }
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

/// Registers baseline native ARK server thunks on `ark_bpvm::MemoryHost`.
fn register_native_server_thunks(host: &mut MemoryHost) {
    host.register_native("IsDedicatedServer", |_h, _t, _args| Ok(Some(VmValue::Bool(true))));
    host.register_native("IsServer", |_h, _t, _args| Ok(Some(VmValue::Bool(true))));
    host.register_native("HasAuthority", |_h, _t, _args| Ok(Some(VmValue::Bool(true))));
    host.register_native("GetWorldDeltaSeconds", |_h, _t, _args| {
        Ok(Some(VmValue::Float(1.0 / 30.0)))
    });
    host.register_native("PrintString", |h, _t, args| {
        if let Some(v) = args.first() {
            h.print_log.push(v.to_string());
        }
        Ok(None)
    });
}
