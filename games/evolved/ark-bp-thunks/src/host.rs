//! `ArkNativeHost`: implements `ark_bpvm::VmHost` bridging `ark-bpvm` to `ark-world`,
//! `ark-physics`, `ark-movement`, `ark-ai`, `ark-gameplay`, and `ark-mods-runtime` with
//! structured missing-thunk telemetry compatible with `ark-native-diag`.

use crate::math_ext::{quat_to_rotator, rotator_to_quat};
use crate::telemetry::MissingThunkTracker;
use crate::{actor, gameplay_statics, inventory, math_ext, primal, world_ops};
use ark_ai::bt::Blackboard;
use ark_ai::dino_ai::TamedStance;
use ark_bpvm::{
    FunctionTarget, LoadedPackage, MemoryHost, ObjectId, Rotator, StructFieldDef, Transform,
    Value, Vec3, VmError, VmHost, load_package,
};
use ark_gameplay::buffs::BuffContainer;
use ark_gameplay::combat::{ArmorConfig, DamageInput, resolve_damage};
use ark_gameplay::inventory::{ContainerSpoilPreset, Inventory, ItemStat, PrimalItem};
use ark_gameplay::status::{CharacterStatus, Stat, StatMultipliers, StatusSpeciesDefaults};
use ark_gameplay::structures::TribeRegistry;
use ark_gameplay::{DeterministicRng, ServerRules};
use ark_mods_runtime::ModRuntime;
use ark_movement::CharacterMovement;
use ark_package::Package;
use ark_physics::StaticScene;
use ark_world::{TimerHandle, World};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

/// Per-AI-controller state bridged to `ark-ai`.
#[derive(Clone, Debug, Default)]
pub struct AiControllerState {
    pub target: Option<ObjectId>,
    pub stance: Option<TamedStance>,
}

/// Full native UE 4.5 / ASE host implementing `ark_bpvm::VmHost`.
pub struct ArkNativeHost {
    pub memory: MemoryHost,
    pub world: World,
    pub physics: Option<StaticScene>,
    pub movement: HashMap<ObjectId, CharacterMovement>,
    pub statuses: HashMap<ObjectId, CharacterStatus>,
    pub inventories: HashMap<ObjectId, Inventory>,
    pub buffs: HashMap<ObjectId, BuffContainer>,
    /// Active `APrimalBuff` actor instances per character, mirroring `APrimalCharacter::Buffs`.
    pub buff_actors: HashMap<ObjectId, Vec<ObjectId>>,
    pub tribes: TribeRegistry,
    pub rules: ServerRules,
    pub stat_multipliers: StatMultipliers,
    pub armor_config: ArmorConfig,
    pub blackboards: HashMap<ObjectId, Blackboard>,
    pub ai_controllers: HashMap<ObjectId, AiControllerState>,
    pub mods: ModRuntime,
    pub rng: DeterministicRng,

    // Object linkage & ownership
    pub vm_to_world: HashMap<ObjectId, ark_world::ObjectId>,
    pub world_to_vm: HashMap<ark_world::ObjectId, ObjectId>,
    pub owners: HashMap<ObjectId, ObjectId>,
    pub controllers: HashMap<ObjectId, ObjectId>,
    pub pawns: HashMap<ObjectId, ObjectId>,
    pub actor_tags: HashMap<ObjectId, Vec<String>>,
    pub actor_custom_tags: HashMap<ObjectId, String>,
    pub actor_paths: HashMap<ObjectId, String>,
    pub unlocked_engrams: HashMap<ObjectId, HashSet<String>>,
    pub structure_links: HashMap<ObjectId, Vec<ObjectId>>,
    pub dino_colors: HashMap<ObjectId, [u8; 6]>,
    pub runtime_ini_overrides: HashMap<(String, String), String>,
    pub custom_item_data: HashMap<ObjectId, HashMap<String, Value>>,
    pub item_object_links: HashMap<ObjectId, (ObjectId, u64)>,
    pub item_id_to_vm: HashMap<(ObjectId, u64), ObjectId>,
    pub float_curves: HashMap<ObjectId, Vec<(f32, f32)>>,
    pub pending_deferred_spawns: HashMap<ObjectId, Transform>,
    /// Objects marked `bPendingKill` during this tick (UE 4.5 defers reclamation until end-of-tick
    /// `flush_pending_kill`, so remaining bytecode statements in `Destroy`/`BPDeactivate` can still
    /// read properties on `self` while `IsValid` returns `false`).
    pub pending_kill: HashSet<ObjectId>,

    // Named timer bridge into `ark-world::TimerManager`
    pub active_timers: HashMap<(ObjectId, String), TimerHandle>,
    pub timer_callbacks: HashMap<u64, (ObjectId, String)>,
    next_timer_cb_id: u64,

    // Canonical server singletons
    pub singleton_world: ObjectId,
    pub singleton_game_mode: ObjectId,
    pub singleton_game_state: ObjectId,
    pub singleton_game_instance: ObjectId,
    pub singleton_world_settings: ObjectId,
    pub singleton_game_data: ObjectId,
    pub singleton_day_cycle: ObjectId,
    pub singleton_user_settings: ObjectId,

    // Server runtime configuration & telemetry
    pub is_dedicated_server: bool,
    pub is_server: bool,
    pub is_loading_save: bool,
    pub is_pve: bool,
    pub map_name: String,
    pub time_dilation: f32,
    pub paused: bool,
    pub last_delta_seconds: f32,
    pub network_time_offset: f64,
    pub water_level_z: f32,
    pub replication_events: Vec<String>,
    pub notifications: Vec<String>,
    pub debug_draws: u64,

    // Structured missing-thunk telemetry (interior mutability so `&self` resolve_function can record)
    active_caller: RefCell<Option<(String, Option<String>)>>,
    missing_thunks: RefCell<MissingThunkTracker>,
}

impl Default for ArkNativeHost {
    fn default() -> Self {
        Self::new()
    }
}

impl ArkNativeHost {
    /// Creates a new dedicated-server `ArkNativeHost` with canonical UE4/ASE singletons spawned.
    pub fn new() -> Self {
        let mut memory = MemoryHost::new();
        memory.fail_on_assert = false;
        let mut world = World::new();

        let mut vm_to_world = HashMap::new();
        let mut world_to_vm = HashMap::new();
        let mut spawn_singleton = |name: &str, cls: &str| -> ObjectId {
            let vm_id = memory.spawn_object(name, cls);
            let w_id = world.spawn_actor(cls, [0.0; 6]);
            vm_to_world.insert(vm_id, w_id);
            world_to_vm.insert(w_id, vm_id);
            vm_id
        };

        let singleton_world = spawn_singleton("PersistentLevel_World", "World");
        let singleton_game_mode = spawn_singleton("ShooterGameMode_0", "ShooterGameMode");
        let singleton_game_state = spawn_singleton("ShooterGameState_0", "ShooterGameState");
        let singleton_game_instance = spawn_singleton("ShooterGameInstance_0", "ShooterGameInstance");
        let singleton_world_settings = spawn_singleton("WorldSettings_0", "WorldSettings");
        let singleton_game_data = spawn_singleton("PrimalGameData_BP_C_0", "PrimalGameData");
        let singleton_day_cycle = spawn_singleton("DayCycleManager_0", "DayCycleManager");
        let singleton_user_settings = spawn_singleton("ShooterGameUserSettings_0", "ShooterGameUserSettings");

        Self {
            memory,
            world,
            physics: None,
            movement: HashMap::new(),
            statuses: HashMap::new(),
            inventories: HashMap::new(),
            buffs: HashMap::new(),
            buff_actors: HashMap::new(),
            tribes: TribeRegistry::new(),
            rules: ServerRules::default(),
            stat_multipliers: StatMultipliers::official_defaults(),
            armor_config: ArmorConfig::default(),
            blackboards: HashMap::new(),
            ai_controllers: HashMap::new(),
            mods: ModRuntime::default(),
            rng: DeterministicRng::new(0xA4F1_5EED_2026_1215),
            vm_to_world,
            world_to_vm,
            owners: HashMap::new(),
            controllers: HashMap::new(),
            pawns: HashMap::new(),
            actor_tags: HashMap::new(),
            actor_custom_tags: HashMap::new(),
            actor_paths: HashMap::new(),
            unlocked_engrams: HashMap::new(),
            structure_links: HashMap::new(),
            dino_colors: HashMap::new(),
            runtime_ini_overrides: HashMap::new(),
            custom_item_data: HashMap::new(),
            item_object_links: HashMap::new(),
            item_id_to_vm: HashMap::new(),
            float_curves: HashMap::new(),
            pending_deferred_spawns: HashMap::new(),
            pending_kill: HashSet::new(),
            active_timers: HashMap::new(),
            timer_callbacks: HashMap::new(),
            next_timer_cb_id: 1,
            singleton_world,
            singleton_game_mode,
            singleton_game_state,
            singleton_game_instance,
            singleton_world_settings,
            singleton_game_data,
            singleton_day_cycle,
            singleton_user_settings,
            is_dedicated_server: true,
            is_server: true,
            is_loading_save: false,
            is_pve: false,
            map_name: "TheIsland".to_string(),
            time_dilation: 1.0,
            paused: false,
            last_delta_seconds: 1.0 / 30.0,
            network_time_offset: 0.0,
            water_level_z: -14_200.0,
            replication_events: Vec::new(),
            notifications: Vec::new(),
            debug_draws: 0,
            active_caller: RefCell::new(None),
            missing_thunks: RefCell::new(MissingThunkTracker::new()),
        }
    }

    /// Loads Blueprint classes, structs, CDO defaults, and compiled functions from a parsed package.
    pub fn load_package(&mut self, pkg: &Package, bytes: &[u8]) -> Result<LoadedPackage, String> {
        load_package(pkg, bytes, &mut self.memory)
    }

    /// Loads Blueprint classes, structs, CDO defaults, and compiled functions from raw `.uasset`/`.umap` bytes.
    pub fn load_package_bytes(&mut self, bytes: &[u8]) -> Result<LoadedPackage, String> {
        let pkg = Package::read(bytes)?;
        self.load_package(&pkg, bytes)
    }

    /// Attaches a built `ark-physics` static collision scene for raycasts/sweeps/overlaps.
    pub fn set_physics_scene(&mut self, scene: StaticScene) {
        self.physics = Some(scene);
    }

    /// Sets the active caller script & package label used to annotate any `missing_thunk` telemetry.
    pub fn set_active_caller(&self, caller_script: Option<&str>, package: Option<&str>) {
        *self.active_caller.borrow_mut() =
            caller_script.map(|s| (s.to_string(), package.map(str::to_string)));
    }

    /// Borrows the structured missing-thunk telemetry tracker.
    pub fn missing_thunks(&self) -> std::cell::Ref<'_, MissingThunkTracker> {
        self.missing_thunks.borrow()
    }

    /// Clears recorded missing-thunk telemetry.
    pub fn clear_missing_thunks(&self) {
        self.missing_thunks.borrow_mut().clear();
    }

    /// Advances the underlying `ark-world` clock & `FTimerManager` by `delta_seconds` and flushes
    /// end-of-frame pending-kill objects.
    pub fn tick_world(&mut self, delta_seconds: f32) -> ark_world::TickReport {
        self.last_delta_seconds = delta_seconds;
        let report = self.world.tick(delta_seconds);
        self.flush_pending_kill();
        report
    }

    /// Reclaims all objects marked pending-kill during the frame (matching UE 4.5 end-of-tick GC).
    pub fn flush_pending_kill(&mut self) -> usize {
        let ids: Vec<ObjectId> = self.pending_kill.drain().collect();
        let count = ids.len();
        for id in ids {
            if let Some(wid) = self.vm_to_world.remove(&id) {
                self.world_to_vm.remove(&wid);
            }
            self.owners.remove(&id);
            self.controllers.remove(&id);
            self.pawns.remove(&id);
            self.actor_tags.remove(&id);
            self.actor_custom_tags.remove(&id);
            self.actor_paths.remove(&id);
            self.unlocked_engrams.remove(&id);
            self.structure_links.remove(&id);
            self.dino_colors.remove(&id);
            self.movement.remove(&id);
            self.statuses.remove(&id);
            self.inventories.remove(&id);
            self.buffs.remove(&id);
            self.buff_actors.remove(&id);
            for list in self.buff_actors.values_mut() {
                list.retain(|&bid| bid != id);
            }
            self.blackboards.remove(&id);
            self.ai_controllers.remove(&id);
            self.memory.objects.remove(&id);
        }
        count
    }

    /// True if `id` exists and is not marked pending kill (UE 4.5 `IsValid(UObject*)`).
    pub fn is_valid_object(&self, id: ObjectId) -> bool {
        self.memory.objects.contains_key(&id) && !self.pending_kill.contains(&id)
    }

    pub fn world_time_seconds(&self) -> f64 {
        self.world.clock().world_time_seconds()
    }

    pub fn network_time_seconds(&self) -> f64 {
        self.world.clock().world_time_seconds() + self.network_time_offset
    }

    /// True if server PvE mode is enabled on host or in `GameUserSettings.ini` (`UVictoryCore::IsPVEServer` `0x141292480`).
    pub fn is_pve_server(&self) -> bool {
        self.is_pve || self.mods.config.user_settings.server_pve
    }

    /// Returns a UE4-style object path name (`UVictoryCore::GetObjectPathName` `0x1412a0710`).
    pub fn get_object_path_name(&self, id: ObjectId) -> String {
        if let Some(p) = self.actor_paths.get(&id) {
            return p.clone();
        }
        if let Some(obj) = self.memory.objects.get(&id) {
            if !obj.name.is_empty() {
                return format!("/Game/PersistentLevel.{}", obj.name);
            }
            if !obj.class_name.is_empty() {
                return format!("/Script/ShooterGame.{}", obj.class_name);
            }
        }
        String::new()
    }

    /// Normalizes a UE4 `Blueprint'/Game/Path/Asset.Asset_C'` or `/Game/Path/Asset.Asset_C` string
    /// reference into a clean class name (`UVictoryCore::StringReferenceToClass` `0x1412a0ef0`,
    /// `UVictoryCore::BPLoadClass` `0x14129fc90`).
    pub fn normalize_class_reference(&self, raw: &str) -> Option<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("None") {
            return None;
        }
        let mut s = trimmed;
        for prefix in ["Blueprint'", "BlueprintGeneratedClass'", "Class'", "Object'"] {
            if let Some(rest) = s.strip_prefix(prefix) {
                s = rest;
                break;
            }
        }
        let s = s.trim_matches('\'').trim();
        if s.is_empty() {
            return None;
        }
        let short = s.rsplit(['.', '/', ':']).next().unwrap_or(s);
        if short.is_empty() {
            None
        } else {
            Some(short.to_string())
        }
    }

    /// Returns an actor/component `CustomTag` (`AActor::GetComponentByCustomTag` `0x14246edb0`,
    /// `APrimalCharacter::GetBuffWithCustomTag` `0x14052e620`).
    pub fn get_custom_tag(&self, id: ObjectId) -> Option<String> {
        if let Some(t) = self.actor_custom_tags.get(&id)
            && !t.is_empty()
        {
            return Some(t.clone());
        }
        if let Ok(v) = self.memory.get_property(id, "CustomTag") {
            let s = v.as_str_value();
            if !s.is_empty() && !s.eq_ignore_ascii_case("None") {
                return Some(s);
            }
        }
        None
    }

    pub fn set_custom_tag(&mut self, id: ObjectId, tag: impl Into<String>) {
        let s = tag.into();
        let _ = self.memory.set_property(id, "CustomTag", Value::Name(s.clone()));
        self.actor_custom_tags.insert(id, s);
    }

    /// Spawns an actor in both `MemoryHost` and `ark_world::World` at `location`.
    pub fn spawn_actor_at(&mut self, class_name: &str, location: Vec3, owner: Option<ObjectId>) -> ObjectId {
        let tf = Transform {
            rotation: ark_bpvm::Quat::IDENTITY,
            translation: location,
            scale3d: Vec3::ONE,
        };
        self.spawn_actor_with_transform(class_name, tf, owner)
    }

    /// Spawns an actor in both `MemoryHost` and `ark_world::World` with a full UE4 `Transform`.
    pub fn spawn_actor_with_transform(
        &mut self,
        class_name: &str,
        transform: Transform,
        owner: Option<ObjectId>,
    ) -> ObjectId {
        let inst_name = format!("{class_name}_{}", self.memory.objects.len() + 1);
        let vm_id = self.memory.spawn_object(inst_name, class_name);
        let rot = quat_to_rotator(transform.rotation);
        let ark_loc = [
            transform.translation.x,
            transform.translation.y,
            transform.translation.z,
            rot.pitch,
            rot.yaw,
            rot.roll,
        ];
        let world_id = self.world.spawn_actor(class_name, ark_loc);
        let _ = self.world.objects_mut().set_transform(
            world_id,
            ark_world::Transform {
                location: [transform.translation.x, transform.translation.y, transform.translation.z],
                rotation: [rot.pitch, rot.yaw, rot.roll],
                scale: [transform.scale3d.x, transform.scale3d.y, transform.scale3d.z],
            },
        );
        self.vm_to_world.insert(vm_id, world_id);
        self.world_to_vm.insert(world_id, vm_id);
        if let Some(o) = owner {
            self.set_owner(vm_id, o);
        }
        vm_id
    }

    /// Marks an actor pending-kill in `ark-world` and `ArkNativeHost` (deferred until end of tick,
    /// matching UE 4.5 `AActor::Destroy` so in-flight Blueprint frames on `self` keep reading fields).
    pub fn destroy_actor(&mut self, id: ObjectId) {
        self.pending_kill.insert(id);
        if let Some(&wid) = self.vm_to_world.get(&id) {
            self.world.destroy(wid);
        }
        self.clear_all_timers_for(id);
    }

    pub fn get_actor_location(&self, id: ObjectId) -> Vec3 {
        if let Some(&wid) = self.vm_to_world.get(&id)
            && let Some(loc) = self.world.objects().location_of(wid)
        {
            return Vec3::new(loc[0], loc[1], loc[2]);
        }
        if let Ok(v) = self.memory.get_property(id, "ActorLocation")
            && !matches!(v, Value::None)
        {
            return v.as_vector();
        }
        Vec3::ZERO
    }

    pub fn set_actor_location(&mut self, id: ObjectId, loc: Vec3) {
        if let Some(&wid) = self.vm_to_world.get(&id) {
            let cur = self.world.objects().location_of(wid).unwrap_or([0.0; 6]);
            self.world
                .objects_mut()
                .set_location(wid, [loc.x, loc.y, loc.z, cur[3], cur[4], cur[5]]);
        }
        if let Some(mv) = self.movement.get_mut(&id) {
            mv.location = ark_movement::Vec3::new(loc.x, loc.y, loc.z);
        }
        let _ = self.memory.set_property(id, "ActorLocation", Value::Vector(loc));
    }

    pub fn get_actor_rotation(&self, id: ObjectId) -> Rotator {
        if let Some(&wid) = self.vm_to_world.get(&id)
            && let Some(loc) = self.world.objects().location_of(wid)
        {
            return Rotator::new(loc[3], loc[4], loc[5]);
        }
        Rotator::ZERO
    }

    pub fn set_actor_rotation(&mut self, id: ObjectId, rot: Rotator) {
        if let Some(&wid) = self.vm_to_world.get(&id) {
            let cur = self.world.objects().location_of(wid).unwrap_or([0.0; 6]);
            self.world
                .objects_mut()
                .set_location(wid, [cur[0], cur[1], cur[2], rot.pitch, rot.yaw, rot.roll]);
        }
        if let Some(mv) = self.movement.get_mut(&id) {
            mv.rotation = ark_movement::Rotator::new(rot.pitch, rot.yaw, rot.roll);
        }
        let _ = self.memory.set_property(id, "ActorRotation", Value::Rotator(rot));
    }

    pub fn get_actor_transform(&self, id: ObjectId) -> Transform {
        if let Some(&wid) = self.vm_to_world.get(&id)
            && let Some(tf) = self.world.objects().transform_of(wid)
        {
            return Transform {
                rotation: rotator_to_quat(Rotator::new(tf.rotation[0], tf.rotation[1], tf.rotation[2])),
                translation: Vec3::new(tf.location[0], tf.location[1], tf.location[2]),
                scale3d: Vec3::new(tf.scale[0], tf.scale[1], tf.scale[2]),
            };
        }
        Transform::IDENTITY
    }

    pub fn set_actor_transform(&mut self, id: ObjectId, tf: Transform) {
        let rot = quat_to_rotator(tf.rotation);
        if let Some(&wid) = self.vm_to_world.get(&id) {
            self.world.objects_mut().set_transform(
                wid,
                ark_world::Transform {
                    location: [tf.translation.x, tf.translation.y, tf.translation.z],
                    rotation: [rot.pitch, rot.yaw, rot.roll],
                    scale: [tf.scale3d.x, tf.scale3d.y, tf.scale3d.z],
                },
            );
        }
        if let Some(mv) = self.movement.get_mut(&id) {
            mv.location = ark_movement::Vec3::new(tf.translation.x, tf.translation.y, tf.translation.z);
            mv.rotation = ark_movement::Rotator::new(rot.pitch, rot.yaw, rot.roll);
        }
    }

    pub fn get_actor_velocity(&self, id: ObjectId) -> Vec3 {
        if let Some(mv) = self.movement.get(&id) {
            return Vec3::new(mv.velocity.x, mv.velocity.y, mv.velocity.z);
        }
        Vec3::ZERO
    }

    pub fn ensure_movement(&mut self, id: ObjectId) -> &mut CharacterMovement {
        let loc = self.get_actor_location(id);
        self.movement.entry(id).or_insert_with(|| CharacterMovement {
            location: ark_movement::Vec3::new(loc.x, loc.y, loc.z),
            ..CharacterMovement::default()
        })
    }

    pub fn ensure_status(&mut self, id: ObjectId) -> &mut CharacterStatus {
        let is_dino = self.is_a(id, "PrimalDinoCharacter");
        let mults = self.stat_multipliers.clone();
        self.statuses.entry(id).or_insert_with(|| {
            let defs = if is_dino {
                StatusSpeciesDefaults::rex()
            } else {
                StatusSpeciesDefaults::human_player()
            };
            CharacterStatus::new(defs, [0; 12], false, &mults)
        })
    }

    pub fn ensure_inventory(&mut self, id: ObjectId) -> &mut Inventory {
        self.inventories
            .entry(id)
            .or_insert_with(|| Inventory::new(300, 1_000.0, ContainerSpoilPreset::PlayerOrGround))
    }

    pub fn ensure_item_object(&mut self, inv_id: ObjectId, item_id: u64, class_name: &str) -> ObjectId {
        if let Some(&existing) = self.item_id_to_vm.get(&(inv_id, item_id))
            && self.memory.objects.contains_key(&existing)
        {
            return existing;
        }
        let vm_id = self.spawn_actor_at(class_name, Vec3::ZERO, Some(inv_id));
        self.item_object_links.insert(vm_id, (inv_id, item_id));
        self.item_id_to_vm.insert((inv_id, item_id), vm_id);
        vm_id
    }

    pub fn lookup_item(&self, item_vm_id: ObjectId) -> Option<PrimalItem> {
        let &(inv_id, item_id) = self.item_object_links.get(&item_vm_id)?;
        let inv = self.inventories.get(&inv_id)?;
        inv.items
            .iter()
            .chain(inv.equipped.iter())
            .find(|it| it.id == item_id)
            .cloned()
    }

    /// Applies combat damage via `ark-gameplay::combat::resolve_damage` and updates `CharacterStatus` & armor durability.
    pub fn apply_gameplay_damage(&mut self, victim: ObjectId, base_damage: f32, _causer: Option<ObjectId>) -> f32 {
        if base_damage <= 0.0 || !self.memory.objects.contains_key(&victim) {
            return 0.0;
        }
        let is_dino = self.is_a(victim, "PrimalDinoCharacter");
        let victim_armor = self
            .inventories
            .get(&victim)
            .map_or(0.0, |inv| inv.total_equipped_stat(ItemStat::Armor));
        let victim_buff_recv = self.buffs.get(&victim).map_or(1.0, |bc| {
            bc.active.iter().fold(1.0f32, |acc, b| acc * b.def.receive_damage_mult)
        });
        let input = DamageInput {
            base_damage,
            victim_is_dino: is_dino,
            victim_armor,
            victim_buff_receive_mult: victim_buff_recv,
            ..DamageInput::default()
        };
        let fort = self
            .statuses
            .get(&victim)
            .map_or(0.0, |st| st.current_values[Stat::TemperatureFortitude.index()]);
        let fort_res = self
            .statuses
            .get(&victim)
            .map_or(0.0, |st| st.defaults.fortitude_torpor_increase_resistance);
        let res = resolve_damage(&input, fort, fort_res, &self.armor_config);
        let st = self.ensure_status(victim);
        st.current_values[Stat::Health.index()] =
            (st.current_values[Stat::Health.index()] - res.final_damage).max(0.0);
        if res.instant_torpor > 0.0 {
            st.current_values[Stat::Torpidity.index()] =
                (st.current_values[Stat::Torpidity.index()] + res.instant_torpor)
                    .min(st.max_values[Stat::Torpidity.index()]);
        }
        if res.armor_durability_loss > 0.0
            && let Some(inv) = self.inventories.get_mut(&victim)
        {
            inv.consume_armor_durability(res.armor_durability_loss);
        }
        res.final_damage
    }

    pub fn set_owner(&mut self, child: ObjectId, owner: ObjectId) {
        self.owners.insert(child, owner);
        if let (Some(&cw), Some(&ow)) = (self.vm_to_world.get(&child), self.vm_to_world.get(&owner)) {
            self.world.objects_mut().set_outer(cw, ow);
        }
    }

    pub fn get_owner(&self, child: ObjectId) -> Option<ObjectId> {
        self.owners.get(&child).copied()
    }

    /// Returns all active, non-pending-kill buff actor IDs on `character` (`APrimalCharacter::Buffs`).
    pub fn active_buff_actors(&self, character: ObjectId) -> Vec<ObjectId> {
        let mut out: Vec<ObjectId> = self
            .buff_actors
            .get(&character)
            .map(|v| v.iter().copied().filter(|&id| self.is_valid_object(id)).collect())
            .unwrap_or_default();
        for c in self.children_of(character) {
            if self.is_a(c, "PrimalBuff") && !out.contains(&c) {
                out.push(c);
            }
        }
        out
    }

    pub fn children_of(&self, parent: ObjectId) -> Vec<ObjectId> {
        let mut out: Vec<ObjectId> = self
            .owners
            .iter()
            .filter_map(|(&child, &owner)| (owner == parent && self.is_valid_object(child)).then_some(child))
            .collect();
        out.sort_by_key(|id| id.0);
        out
    }

    pub fn possess(&mut self, controller: ObjectId, pawn: ObjectId) {
        self.controllers.insert(pawn, controller);
        self.pawns.insert(controller, pawn);
    }

    pub fn get_controller_of(&self, pawn: ObjectId) -> Option<ObjectId> {
        self.controllers.get(&pawn).copied()
    }

    pub fn get_controlled_pawn(&self, controller: ObjectId) -> Option<ObjectId> {
        self.pawns.get(&controller).copied()
    }

    pub fn add_actor_tag(&mut self, actor: ObjectId, tag: impl Into<String>) {
        let t = tag.into();
        let entry = self.actor_tags.entry(actor).or_default();
        if !entry.iter().any(|x| x.eq_ignore_ascii_case(&t)) {
            entry.push(t);
        }
    }

    pub fn actor_has_tag(&self, actor: ObjectId, tag: &str) -> bool {
        self.actor_tags
            .get(&actor)
            .is_some_and(|tags| tags.iter().any(|t| t.eq_ignore_ascii_case(tag)))
    }

    pub fn find_actors_with_tag(&self, tag: &str) -> Vec<ObjectId> {
        let mut out: Vec<ObjectId> = self
            .actor_tags
            .iter()
            .filter_map(|(&id, tags)| {
                (self.is_valid_object(id) && tags.iter().any(|t| t.eq_ignore_ascii_case(tag)))
                    .then_some(id)
            })
            .collect();
        out.sort_by_key(|id| id.0);
        out
    }

    pub fn find_actors_by_class(&self, class_name: &str) -> Vec<ObjectId> {
        let mut out: Vec<ObjectId> = self
            .memory
            .objects
            .keys()
            .copied()
            .filter(|&id| self.is_valid_object(id) && self.is_a(id, class_name))
            .collect();
        out.sort_by_key(|id| id.0);
        out
    }

    pub fn query_actors_in_radius(&self, center: Vec3, radius: f32) -> Vec<ObjectId> {
        let mut out: Vec<ObjectId> = self
            .world
            .objects()
            .query_radius([center.x, center.y, center.z], radius)
            .into_iter()
            .filter_map(|wid| self.world_to_vm.get(&wid).copied())
            .filter(|&id| self.is_valid_object(id))
            .collect();
        out.sort_by_key(|id| id.0);
        out
    }

    pub fn eval_float_curve(&self, curve_id: ObjectId, time: f32) -> Option<f32> {
        let keys = self.float_curves.get(&curve_id)?;
        if keys.is_empty() {
            return None;
        }
        if time <= keys[0].0 {
            return Some(keys[0].1);
        }
        if time >= keys[keys.len() - 1].0 {
            return Some(keys[keys.len() - 1].1);
        }
        for win in keys.windows(2) {
            let ((t0, v0), (t1, v1)) = (win[0], win[1]);
            if time >= t0 && time <= t1 {
                let span = t1 - t0;
                let alpha = if span.abs() < 1e-6 { 0.0 } else { (time - t0) / span };
                return Some(v0 + (v1 - v0) * alpha);
            }
        }
        Some(keys[keys.len() - 1].1)
    }

    // --- Named Timer Bridge into `ark_world::TimerManager` ---

    pub fn set_named_timer(&mut self, owner: ObjectId, func_name: &str, rate: f32, looping: bool) -> TimerHandle {
        let key = (owner, func_name.to_ascii_lowercase());
        if let Some(old) = self.active_timers.remove(&key) {
            self.world.timers_mut().clear_timer(old);
        }
        let cb_id = self.next_timer_cb_id;
        self.next_timer_cb_id += 1;
        let world_owner = self.vm_to_world.get(&owner).copied();
        let handle = self.world.set_timer(world_owner, rate, looping, None, cb_id);
        if handle != TimerHandle::INVALID {
            self.active_timers.insert(key, handle);
            self.timer_callbacks.insert(cb_id, (owner, func_name.to_string()));
        }
        handle
    }

    pub fn set_named_timer_next_tick(&mut self, owner: ObjectId, func_name: &str) -> TimerHandle {
        let key = (owner, func_name.to_ascii_lowercase());
        if let Some(old) = self.active_timers.remove(&key) {
            self.world.timers_mut().clear_timer(old);
        }
        let cb_id = self.next_timer_cb_id;
        self.next_timer_cb_id += 1;
        let world_owner = self.vm_to_world.get(&owner).copied();
        let handle = self.world.set_timer_for_next_tick(world_owner, cb_id);
        if handle != TimerHandle::INVALID {
            self.active_timers.insert(key, handle);
            self.timer_callbacks.insert(cb_id, (owner, func_name.to_string()));
        }
        handle
    }

    pub fn clear_named_timer(&mut self, owner: ObjectId, func_name: &str) {
        let key = (owner, func_name.to_ascii_lowercase());
        if let Some(h) = self.active_timers.remove(&key) {
            self.world.timers_mut().clear_timer(h);
        }
    }

    pub fn clear_all_timers_for(&mut self, owner: ObjectId) {
        if let Some(&wid) = self.vm_to_world.get(&owner) {
            self.world.timers_mut().clear_all_timers_for_object(wid);
        }
        self.active_timers.retain(|(o, _), _| *o != owner);
    }

    pub fn is_named_timer_active(&self, owner: ObjectId, func_name: &str) -> bool {
        let key = (owner, func_name.to_ascii_lowercase());
        self.active_timers.get(&key).is_some_and(|&h| {
            self.world.timers().is_timer_active(h) || self.world.timers().is_timer_pending(h)
        })
    }

    pub fn is_named_timer_paused(&self, owner: ObjectId, func_name: &str) -> bool {
        let key = (owner, func_name.to_ascii_lowercase());
        self.active_timers
            .get(&key)
            .is_some_and(|&h| self.world.timers().is_timer_paused(h))
    }

    pub fn named_timer_exists(&self, owner: ObjectId, func_name: &str) -> bool {
        let key = (owner, func_name.to_ascii_lowercase());
        self.active_timers
            .get(&key)
            .is_some_and(|&h| self.world.timers().is_timer_exists(h))
    }

    pub fn pause_named_timer(&mut self, owner: ObjectId, func_name: &str) {
        let key = (owner, func_name.to_ascii_lowercase());
        if let Some(&h) = self.active_timers.get(&key) {
            self.world.timers_mut().pause_timer(h);
        }
    }

    pub fn unpause_named_timer(&mut self, owner: ObjectId, func_name: &str) {
        let key = (owner, func_name.to_ascii_lowercase());
        if let Some(&h) = self.active_timers.get(&key) {
            let fc = self.world.clock().frame_counter();
            self.world.timers_mut().unpause_timer(h, fc);
        }
    }

    pub fn named_timer_remaining(&self, owner: ObjectId, func_name: &str) -> f32 {
        let key = (owner, func_name.to_ascii_lowercase());
        self.active_timers
            .get(&key)
            .and_then(|&h| self.world.timers().get_timer_remaining(h))
            .map_or(-1.0, |t| t as f32)
    }

    pub fn named_timer_elapsed(&self, owner: ObjectId, func_name: &str) -> f32 {
        let key = (owner, func_name.to_ascii_lowercase());
        self.active_timers
            .get(&key)
            .and_then(|&h| self.world.timers().get_timer_elapsed(h))
            .map_or(-1.0, |t| t as f32)
    }

    fn record_missing(&self, class_hint: Option<&str>, func_name: &str) {
        let caller = self.active_caller.borrow();
        let (caller_script, pkg) = match caller.as_ref() {
            Some((s, p)) => (Some(s.as_str()), p.as_deref()),
            None => (None, None),
        };
        self.missing_thunks
            .borrow_mut()
            .record(class_hint, func_name, caller_script, pkg);
    }
}

/// Canonical UE 4.5 + ASE native C++ class inheritance parent map.
fn native_super_class(lower_cls: &str) -> Option<&'static str> {
    match lower_cls {
        "primaldinocharacter" => Some("primalcharacter"),
        "shootercharacter" => Some("primalcharacter"),
        "primalcharacter" => Some("character"),
        "character" => Some("pawn"),
        "pawn" => Some("actor"),
        "primalstructure" => Some("actor"),
        "primalstructureitemcontainer" => Some("primalstructure"),
        "primalstructureturret" => Some("primalstructure"),
        "primalstructuredoor" => Some("primalstructure"),
        "primalstructureunderwaterbase" => Some("primalstructure"),
        "primalbuff" => Some("actor"),
        "primalbuff_companion" => Some("primalbuff"),
        "shooterweapon" => Some("actor"),
        "shooterweapon_climb" => Some("shooterweapon"),
        "primalprojectilearrow" | "shooterprojectile" => Some("actor"),
        "shooterplayercontroller" => Some("playercontroller"),
        "playercontroller" => Some("controller"),
        "shooterplayerstate" => Some("playerstate"),
        "playerstate" => Some("info"),
        "shooterhud" => Some("hud"),
        "hud" => Some("actor"),
        "customactorlist" | "missiontype" => Some("actor"),
        "primaldinoaicontroller" => Some("aicontroller"),
        "aicontroller" => Some("controller"),
        "controller" => Some("actor"),
        "shootergamemode" => Some("gamemode"),
        "gamemode" => Some("info"),
        "shootergamestate" => Some("gamestate"),
        "gamestate" => Some("info"),
        "info" => Some("actor"),
        "emitter" => Some("actor"),
        "matineeactor" => Some("actor"),
        "daycyclemanager" => Some("actor"),
        "biomezonevolume" | "physicsvolume" => Some("volume"),
        "volume" => Some("actor"),
        "playercameramanager" | "shooterplayercameramanager" => Some("actor"),
        "actor" => Some("object"),
        "primalinventorycomponent" => Some("actorcomponent"),
        "primalcharacterstatuscomponent" => Some("actorcomponent"),
        "charactermovementcomponent" | "shootercharactermovement" => Some("actorcomponent"),
        "timelinecomponent" => Some("actorcomponent"),
        "skeletalmeshcomponent" => Some("skinnedmeshcomponent"),
        "skinnedmeshcomponent" => Some("meshcomponent"),
        "staticmeshcomponent" => Some("meshcomponent"),
        "meshcomponent" => Some("primitivecomponent"),
        "particlesystemcomponent" => Some("primitivecomponent"),
        "splinecomponent" | "textrendercomponent" => Some("primitivecomponent"),
        "capsulecomponent" | "boxcomponent" | "spherecomponent" => Some("shapecomponent"),
        "shapecomponent" => Some("primitivecomponent"),
        "primitivecomponent" => Some("scenecomponent"),
        "audiocomponent" => Some("scenecomponent"),
        "pointlightcomponent" => Some("lightcomponent"),
        "lightcomponent" => Some("scenecomponent"),
        "decalcomponent" => Some("scenecomponent"),
        "scenecomponent" => Some("actorcomponent"),
        "actorcomponent" => Some("object"),
        "primalitem" => Some("object"),
        "primalgamedata" => Some("object"),
        "materialinstancedynamic" => Some("materialinstance"),
        "materialinstance" => Some("materialinterface"),
        "materialinterface" => Some("object"),
        "animinstance" => Some("object"),
        "textblock" | "image" | "checkbox" | "slider" | "editabletextbox" | "border"
        | "panelwidget" | "userwidget" | "widgetswitcher" | "hudcustomstatuswidget" => {
            Some("widget")
        }
        "widget" => Some("object"),
        "canvaspanelslot" | "scaleboxslot" => Some("panelslot"),
        "panelslot" => Some("object"),
        "world" => Some("object"),
        _ => None,
    }
}

impl VmHost for ArkNativeHost {
    fn get_property(&self, obj: ObjectId, prop: &str) -> Result<Value, VmError> {
        // Expose live bridged component/actor properties seamlessly when not overridden in `memory`.
        if prop.eq_ignore_ascii_case("MyInventoryComponent") && self.inventories.contains_key(&obj) {
            return Ok(Value::Object(Some(obj)));
        }
        if prop.eq_ignore_ascii_case("MyCharacterStatusComponent") && self.statuses.contains_key(&obj) {
            return Ok(Value::Object(Some(obj)));
        }
        self.memory.get_property(obj, prop)
    }

    fn set_property(&mut self, obj: ObjectId, prop: &str, value: Value) -> Result<(), VmError> {
        self.memory.set_property(obj, prop, value)
    }

    fn get_default_property(&self, obj: ObjectId, prop: &str) -> Result<Value, VmError> {
        self.memory.get_default_property(obj, prop)
    }

    fn get_class_name(&self, obj: ObjectId) -> Option<String> {
        self.memory.get_class_name(obj)
    }

    fn class_is_child_of(&self, class_name: &str, parent_class: &str) -> bool {
        if self.memory.class_is_child_of(class_name, parent_class) {
            return true;
        }
        let target_parent = parent_class.to_ascii_lowercase();
        // Walk Blueprint super chain in `memory` first, then continue into native C++ hierarchy.
        let mut cur = class_name.to_ascii_lowercase();
        for _ in 0..64 {
            if cur == target_parent {
                return true;
            }
            if let Some(def) = self.memory.classes.get(&cur)
                && let Some(sup) = &def.super_class
            {
                cur = sup.to_ascii_lowercase();
                continue;
            }
            if let Some(nat) = native_super_class(&cur) {
                cur = nat.to_string();
                continue;
            }
            // Also strip `_C` suffix for Blueprint generated classes inheriting native names.
            if let Some(stripped) = cur.strip_suffix("_c")
                && let Some(nat) = native_super_class(stripped)
            {
                cur = nat.to_string();
                continue;
            }
            break;
        }
        false
    }

    fn implements_interface(&self, obj: ObjectId, interface_name: &str) -> bool {
        self.memory.implements_interface(obj, interface_name)
    }

    fn resolve_object(&mut self, path: &str) -> Option<ObjectId> {
        if let Some(id) = self.memory.resolve_object(path) {
            return Some(id);
        }
        // Automatically materialize CDOs or native library objects referenced via EX_ObjectConst.
        let short = path.rsplit(['.', '/', ':']).next().unwrap_or(path);
        if short.is_empty() {
            return None;
        }
        if short.eq_ignore_ascii_case("World") {
            return Some(self.singleton_world);
        }
        if short.eq_ignore_ascii_case("PrimalGameData") {
            return Some(self.singleton_game_data);
        }
        let cls = short
            .strip_prefix("Default__")
            .or_else(|| short.strip_prefix("default__"))
            .unwrap_or(short);
        let id = self.memory.spawn_object(short.to_string(), cls.to_string());
        self.memory.named_objects.insert(path.to_ascii_lowercase(), id);
        Some(id)
    }

    fn resolve_function(
        &self,
        obj: Option<ObjectId>,
        class_hint: Option<&str>,
        func_name: &str,
    ) -> Option<FunctionTarget> {
        // 1. Blueprint functions, custom natives, or `ark-bpvm` built-in Kismet libraries.
        if let Some(target) = self.memory.resolve_function(obj, class_hint, func_name) {
            return Some(target);
        }
        // 2. `ark-bp-thunks` native C++ thunks.
        let effective_hint = class_hint
            .map(str::to_string)
            .or_else(|| obj.and_then(|id| self.memory.get_class_name(id)));
        if crate::has_native_thunk(effective_hint.as_deref(), func_name) {
            return Some(FunctionTarget::Native {
                class_hint: effective_hint,
                func_name: func_name.to_string(),
            });
        }
        // 3. Record structured missing-thunk telemetry before failing resolution.
        self.record_missing(effective_hint.as_deref(), func_name);
        None
    }

    fn call_native(
        &mut self,
        target: Option<ObjectId>,
        class_hint: Option<&str>,
        func_name: &str,
        args: &mut [Value],
    ) -> Result<Option<Value>, VmError> {
        let lower = func_name.to_ascii_lowercase();
        // Intercept `IsValid` so pending-kill actors report invalid while remaining readable in-frame.
        if lower == "isvalid" {
            let ok = args
                .first()
                .and_then(Value::as_object)
                .is_some_and(|id| self.is_valid_object(id));
            return Ok(Some(Value::Bool(ok)));
        }
        // 1. Custom registered thunks & `ark-bpvm` core Kismet builtins.
        if self.memory.custom_natives.contains_key(&lower)
            || ark_bpvm::natives::has_builtin(class_hint, func_name)
        {
            return self.memory.call_native(target, class_hint, func_name, args);
        }

        // 2. Domain-specific native C++ thunk dispatch.
        if let Some(res) = math_ext::call(self, target, &lower, args)? {
            return Ok(res);
        }
        if let Some(res) = gameplay_statics::call(self, target, &lower, args)? {
            return Ok(res);
        }
        if let Some(res) = world_ops::call(self, target, &lower, args)? {
            return Ok(res);
        }
        if let Some(res) = actor::call(self, target, &lower, args)? {
            return Ok(res);
        }
        if let Some(res) = primal::call(self, target, &lower, args)? {
            return Ok(res);
        }
        if let Some(res) = inventory::call(self, target, &lower, args)? {
            return Ok(res);
        }

        self.record_missing(class_hint, func_name);
        Err(VmError::FunctionNotFound { target, name: func_name.to_string() })
    }

    fn get_struct_fields(&self, struct_name: &str) -> Option<Vec<StructFieldDef>> {
        self.memory.get_struct_fields(struct_name)
    }

    fn lookup_localized_string(&self, namespace: &str, key: &str, source: &str) -> String {
        self.memory.lookup_localized_string(namespace, key, source)
    }

    fn on_assert_failed(&mut self, line: u16, debug_mode: u8, func: &str) -> Result<(), VmError> {
        self.memory.on_assert_failed(line, debug_mode, func)
    }

    fn on_tracepoint(&mut self, func: &str, offset: u32, opcode: u8) {
        self.memory.on_tracepoint(func, offset, opcode);
    }
}
