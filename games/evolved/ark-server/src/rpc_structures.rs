//! Typed `Server*` structure RPC handlers -> `Client*` notifications, mirroring the stock
//! `APrimalStructure` / `APrimalStructureTurret` / `APrimalStructureBed` RPC surface
//! (`ServerRequestUseItemWithActor`, `ClientMultiUse`, `ClientUpdateLinkedStructures`,
//! `ClientsFireProjectile`, `SpawnedPlayerFor`).
//!
//! Rules delegate to `ark_gameplay::structures_full` (snap/support, PIN/tribe ranks, pickup,
//! demolish, decay, beds/fast-travel, turret config) and `ark_gameplay::structures`
//! (ownership, cascading collapse).

use std::collections::{HashMap, HashSet};

use ark_gameplay::structures::{
    PlayerId, Structure, StructureId, StructureWorld, TribeRegistry,
};
use ark_gameplay::structures_full::{
    self, Bed, BedKind, PowerNetwork, Turret, TurretKind, TurretRange, TurretTargeting,
    WaterNetwork,
};

#[derive(Clone, Debug)]
pub enum StructureServerRpc {
    /// `ServerPlaceStructure`-equivalent: validated placement + link.
    Place { structure: Box<Structure>, link_to: Option<StructureId>, is_ceiling: bool },
    Demolish { player_id: PlayerId, structure_id: StructureId, decayed: bool },
    Pickup { player_id: PlayerId, structure_id: StructureId, at_time: f64 },
    SetPin { player_id: PlayerId, structure_id: StructureId, pin: Option<i32> },
    EnterPin { player_id: PlayerId, structure_id: StructureId, pin: i32 },
    ToggleLock { player_id: PlayerId, structure_id: StructureId, locked: bool },
    ToggleActivation { player_id: PlayerId, structure_id: StructureId, active: bool },
    SetTurretRange { player_id: PlayerId, structure_id: StructureId, range: TurretRange },
    SetTurretTargeting { player_id: PlayerId, structure_id: StructureId, targeting: TurretTargeting },
    SetTurretWarning { player_id: PlayerId, structure_id: StructureId, warning_secs: f32 },
    Rename { player_id: PlayerId, structure_id: StructureId, name: String },
    BedRespawn { player_id: PlayerId, structure_id: StructureId, player_team: i32, at_time: f64 },
    FastTravel { player_id: PlayerId, player_team: i32, from_structure_id: StructureId, to_structure_id: StructureId, at_time: f64 },
    SetTribeRankActivation { player_id: PlayerId, structure_id: StructureId, use_group_rank: bool, rank: u8 },
    /// `ServerVerifyStructurePlacementItemData(PlaceUsingItemID)`.
    VerifyStructurePlacementItemData { player_id: PlayerId, item_id: u64 },
    /// `ServerRequestStructuresPlacedOnFloor(OnStructures)`.
    RequestStructuresPlacedOnFloor { player_id: PlayerId, requested_count: u32 },
    /// `ServerRequestFastTravelToPoint(fromSpawnPointID, SpawnPointID)`.
    RequestFastTravelToPoint { player_id: PlayerId, player_team: i32, from_spawn_point: i32, to_spawn_point: i32, at_time: f64 },
    /// `ServerNotifyEditText(TextToUse, checkedBox, ForObjectClass, ExtraID1, ExtraID2, ForObject)`.
    NotifyEditText { player_id: PlayerId, structure_id: Option<StructureId>, extra_id1: u32, extra_id2: u32, text: String },
    /// `ServerSeatingStructureAction(ActionNumber)`.
    SeatingStructureAction { player_id: PlayerId, action: u8 },
    /// `ServerReleaseSeatingStructure`.
    ReleaseSeatingStructure { player_id: PlayerId },
    /// `ServerNetEndClimbingLadder(bIsClimbOver, ClimbOverLoc, RightDir)`.
    NetEndClimbingLadder { player_id: PlayerId, climb_over: bool, climb_over_loc: [f32; 3], right_dir: f32 },
    /// `ServerReleaseClimbingAnchor(bIsClimbing, AnchorNormal, bImmediate)`.
    ReleaseClimbingAnchor { player_id: PlayerId, is_climbing: bool, anchor_normal: [f32; 3], immediate: bool },
    /// `ServerRequestClimbMove(ClimbingMode, MoveLocation, bImmediate)`.
    RequestClimbMove { player_id: PlayerId, climbing_mode: u8, move_location: [f32; 3], immediate: bool },
    /// `ServerPerformTurn(bTurnLeft)`.
    PerformTurn { player_id: PlayerId, turn_left: bool },
    /// `ServerSetClimbingLeftArm(bLeftArm)`.
    SetClimbingLeftArm { player_id: PlayerId, left_arm: bool },
    /// `ServerRequestPlaceStructure(...)`.
    RequestPlaceStructure {
        player_id: PlayerId,
        structure_index: i32,
        build_location: [f32; 3],
        build_rotation: [f32; 3],
        item_id: u64,
        snapped: bool,
    },
}

/// Extended climbing/ladder contract state per player.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LadderClimbState {
    pub climbing: bool,
    pub climb_over: bool,
    pub climb_over_loc: [f32; 3],
    pub right_dir: f32,
    pub anchor_normal: [f32; 3],
    pub climbing_mode: u8,
    pub move_location: [f32; 3],
    pub immediate: bool,
    pub left_arm: bool,
    pub turn_left: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum StructureClientEvent {
    Placed { structure_id: StructureId },
    Demolished { structure_id: StructureId, destroyed: Vec<StructureId>, returned_items: Vec<ark_gameplay::inventory::CraftingRequirement> },
    PickedUp { structure_id: StructureId },
    PinSet { structure_id: StructureId },
    PinUnlocked { structure_id: StructureId, player_id: PlayerId },
    LockToggled { structure_id: StructureId, locked: bool },
    ActivationToggled { structure_id: StructureId, active: bool },
    TurretConfigUpdated { structure_id: StructureId },
    /// Turret acquired a target and is counting down its warning delay
    /// (`APrimalStructureTurret` warning before `ClientsFireProjectile`).
    TurretWarning { structure_id: StructureId, target_id: Option<u64>, remaining_secs: f32 },
    Renamed { structure_id: StructureId, name: String },
    BedSpawnAllowed { structure_id: StructureId, player_id: PlayerId },
    FastTravelCompleted { player_id: PlayerId, from: StructureId, to: StructureId, dropped_at_origin: Vec<String> },
    Rejected { structure_id: StructureId, reason: &'static str },
}

/// Stateful dispatcher: turret configs, bed state, activation flags, player inventories,
/// and the `bAlwaysAllowStructurePickup` server rule.
#[derive(Clone, Debug, Default)]
pub struct StructureRpcDispatcher {
    pub turrets: HashMap<StructureId, Turret>,
    pub beds: HashMap<StructureId, Bed>,
    /// APrimalStructure::BedID is the spawn-point key, independent of StructureID.
    pub bed_ids: HashMap<StructureId, i32>,
    /// Additional save records for the same named, GUID-identified actor.
    pub(crate) save_aliases: HashMap<StructureId, Vec<ark_world::ObjectId>>,
    /// Absolute world seconds, in the same epoch as saved NextAllowedUseTime.
    pub bed_world_time: f64,
    pub activated: HashMap<StructureId, bool>,
    pub warning_override: HashMap<StructureId, f32>,
    pub player_inventory: HashMap<PlayerId, Vec<String>>,
    pub always_allow_pickup: bool,
    pub pvp: bool,
    /// Stage 150-B: set on any placement/demolition/pickup/activation change so
    /// `live_world_sync::LiveDispatchers::tick_all_subsystems` re-solves the
    /// electrical/water BFS on the next 1 Hz step instead of trusting a stale
    /// powered set.
    pub grid_dirty: bool,
    /// Seconds accumulated toward the next 1 Hz grid re-solve.
    pub power_accum_secs: f32,
    /// Last solved powered structure ids (generators, cables, outlets, consumers).
    pub powered_structures: HashSet<StructureId>,
    /// Last solved irrigated/watered structure ids.
    pub watered_structures: HashSet<StructureId>,
    /// Persistent electrical graph (fuel state survives re-solves).
    pub power_network: PowerNetwork,
    /// Whole inventory units at the last solve, separate from fractional burn time.
    pub generator_fuel_stacks: HashMap<StructureId, u32>,
    pub baseline_fuel: HashMap<StructureId, u32>,
    /// Persistent water graph (crop growth survives re-solves).
    pub water_network: WaterNetwork,
    /// `CropGrowthSpeedMultiplier` / `CropDecaySpeedMultiplier` ini values,
    /// set at hydration from `ServerRules` (0.0 = unset, treated as 1.0).
    pub crop_growth_speed_multiplier: f32,
    pub crop_decay_speed_multiplier: f32,
    /// Extended structure/sign/seating/climbing/placement contract state.
    pub sign_texts: HashMap<StructureId, String>,
    pub box_names: HashMap<StructureId, String>,
    pub(crate) baseline_box_names: HashMap<StructureId, String>,
    pub edited_texts: HashMap<(u32, u32), String>,
    pub verified_placements: HashMap<u64, bool>,
    pub floor_lists: HashMap<PlayerId, Vec<StructureId>>,
    pub seating: HashMap<PlayerId, (Option<StructureId>, u8)>,
    pub released_seating: HashMap<PlayerId, u32>,
    pub ladder_state: HashMap<PlayerId, LadderClimbState>,
    pub placement_requests: u64,
    pub placement_verifications: u64,
}

impl StructureRpcDispatcher {
    pub fn new(pvp: bool) -> Self {
        Self { pvp, grid_dirty: true, ..Self::default() }
    }

    /// Marks the electrical/water grids stale (generator toggle, cable/pipe
    /// placement, demolish, pickup). Called by every topology-changing RPC.
    pub fn mark_grid_dirty(&mut self) {
        self.grid_dirty = true;
    }

    pub fn spawn_point_id(&self, sid: StructureId) -> Option<i32> {
        self.beds.get(&sid)?;
        self.bed_ids.get(&sid).copied().or_else(|| i32::try_from(sid).ok())
    }

    /// Never select a different bed by location, iteration order, or a coincident structure ID.
    pub fn bed_for_spawn_point(&self, point: i32) -> Option<StructureId> {
        if point <= 0 { return None; }
        let mut matches = self.beds.keys().copied().filter(|&sid| self.spawn_point_id(sid) == Some(point));
        let sid = matches.next()?;
        matches.next().is_none().then_some(sid)
    }

    fn access_ok(&self, tribes: &TribeRegistry, player_id: PlayerId, s: &Structure) -> bool {
        structures_full::can_activate(tribes, player_id, s, None)
            || tribes.can_access_structure(player_id, s, None)
    }

    pub fn handle(
        &mut self,
        rpc: StructureServerRpc,
        tribes: &TribeRegistry,
        world: &mut StructureWorld,
        _now: f64,
    ) -> Vec<StructureClientEvent> {
        match rpc {
            StructureServerRpc::Place { structure, link_to, is_ceiling } => {
                if world.structures.contains_key(&structure.id) || structure.id == 0 {
                    return rejected(structure.id, "invalid or duplicate structure ID");
                }
                let _ = self.pvp; // 6000 cm in both PvP and PvE
                world.enemy_foundation_prevent_radius = 6000.0;
                if let Err(reason) = structures_full::can_place(world, &structure, tribes, is_ceiling) {
                    return vec![StructureClientEvent::Rejected { structure_id: structure.id, reason }];
                }
                let class_name = structure.class_name.clone();
                let location = structure.location;
                let team = structure.targeting_team;
                let placer = structure.original_placer_player_id;
                match world.place_structure(*structure, link_to, tribes) {
                    Ok(id) => {
                        // Stage 150-B: a freshly placed turret/bed enters the live
                        // tick maps immediately (was: only hydration created
                        // them, so placed turrets never fired).
                        if crate::cdo_compiler::name_has_token(&class_name, "turret") {
                            let kind = if crate::cdo_compiler::name_has_token(&class_name, "tek") {
                                TurretKind::Tek
                            } else if crate::cdo_compiler::name_has_token(&class_name, "heavy") {
                                TurretKind::Heavy
                            } else {
                                TurretKind::Auto
                            };
                            self.turrets.entry(id).or_insert_with(|| Turret::new(kind, location, team));
                        }
                        if crate::cdo_compiler::name_has_any_token(&class_name, &["bed", "sleepingbag"]) {
                            let kind = if crate::cdo_compiler::name_has_token(&class_name, "sleepingbag") {
                                BedKind::SleepingBag
                            } else if crate::cdo_compiler::name_has_token(&class_name, "bunk") {
                                BedKind::BunkBed
                            } else {
                                BedKind::SimpleBed
                            };
                            self.beds.entry(id).or_insert_with(|| Bed::new(kind, team, placer));
                        }
                        if crate::cdo_compiler::CompiledStructureCdo::fallback(&class_name).has_inventory() {
                            self.box_names.entry(id).or_default();
                        }
                        if crate::cdo_compiler::name_has_token(&class_name, "generator") {
                            self.activated.entry(id).or_insert(false);
                        }
                        self.mark_grid_dirty();
                        vec![StructureClientEvent::Placed { structure_id: id }]
                    }
                    Err(reason) => vec![StructureClientEvent::Rejected { structure_id: 0, reason }],
                }
            }
            StructureServerRpc::Demolish { player_id, structure_id, decayed } => {
                let Some(s) = world.structures.get(&structure_id) else {
                    return vec![StructureClientEvent::Rejected { structure_id, reason: "no such structure" }];
                };
                if !tribes.can_demolish_structure(player_id, s, decayed) {
                    return vec![StructureClientEvent::Rejected { structure_id, reason: "demolish not allowed" }];
                }
                let returned = structures_full::demolish_returns(s);
                let destroyed = structures_full::cascade_destroy(world, structure_id, tribes);
                self.turrets.retain(|id, _| !destroyed.contains(id));
                self.beds.retain(|id, _| !destroyed.contains(id));
                self.bed_ids.retain(|id, _| !destroyed.contains(id));
                self.box_names.retain(|id, _| !destroyed.contains(id));
                self.activated.retain(|id, _| !destroyed.contains(id));
                self.warning_override.retain(|id, _| !destroyed.contains(id));
                self.mark_grid_dirty();
                vec![StructureClientEvent::Demolished { structure_id, destroyed, returned_items: returned }]
            }
            StructureServerRpc::Pickup { player_id, structure_id, at_time } => {
                let Some(s) = world.structures.get(&structure_id) else {
                    return vec![StructureClientEvent::Rejected { structure_id, reason: "no such structure" }];
                };
                if !structures_full::can_pickup(s, at_time, self.always_allow_pickup) {
                    return vec![StructureClientEvent::Rejected { structure_id, reason: "pickup window expired or damaged" }];
                }
                if !self.access_ok(tribes, player_id, s) {
                    return vec![StructureClientEvent::Rejected { structure_id, reason: "no access" }];
                }
                // Remove only this structure, detaching links (no cascade on pickup).
                let removed = world.structures.remove(&structure_id).unwrap();
                for link in &removed.linked_structures {
                    if let Some(n) = world.structures.get_mut(link) {
                        n.linked_structures.retain(|&x| x != structure_id);
                    }
                }
                self.turrets.remove(&structure_id);
                self.beds.remove(&structure_id);
                self.bed_ids.remove(&structure_id);
                self.box_names.remove(&structure_id);
                self.activated.remove(&structure_id);
                self.warning_override.remove(&structure_id);
                self.mark_grid_dirty();
                vec![StructureClientEvent::PickedUp { structure_id }]
            }
            StructureServerRpc::SetPin { player_id, structure_id, pin } => {
                let Some(s) = world.structures.get_mut(&structure_id) else {
                    return rejected(structure_id, "no such structure");
                };
                if player_id == 0 || !structures_full::can_activate(tribes, player_id, s, None) {
                    return rejected(structure_id, "no access");
                }
                if structures_full::set_pin(s, pin) {
                    vec![StructureClientEvent::PinSet { structure_id }]
                } else {
                    rejected(structure_id, "PIN must be 4 digits")
                }
            }
            StructureServerRpc::EnterPin { player_id, structure_id, pin } => {
                let Some(s) = world.structures.get(&structure_id) else {
                    return rejected(structure_id, "no such structure");
                };
                if structures_full::valid_pin(pin) && s.pin_code == Some(pin) {
                    vec![StructureClientEvent::PinUnlocked { structure_id, player_id }]
                } else {
                    rejected(structure_id, "wrong PIN")
                }
            }
            StructureServerRpc::ToggleLock { player_id, structure_id, locked } => {
                let Some(s) = world.structures.get(&structure_id) else {
                    return rejected(structure_id, "no such structure");
                };
                if player_id == 0 || !structures_full::can_activate(tribes, player_id, s, None) {
                    return rejected(structure_id, "no access");
                }
                // Door and container TryMultiUse flip bIsLocked independently
                // of bIsPinLocked (server RVAs 0x98f8a9 and 0x9ae4b9).
                vec![StructureClientEvent::LockToggled { structure_id, locked }]
            }
            StructureServerRpc::ToggleActivation { player_id, structure_id, active } => {
                let Some(s) = world.structures.get(&structure_id) else {
                    return rejected(structure_id, "no such structure");
                };
                if player_id == 0 || !structures_full::can_activate(tribes, player_id, s, None) {
                    return rejected(structure_id, "activation rank not met");
                }
                self.activated.insert(structure_id, active);
                // Generator on/off changes the whole powered set (Stage 150-B).
                self.mark_grid_dirty();
                vec![StructureClientEvent::ActivationToggled { structure_id, active }]
            }
            StructureServerRpc::SetTurretRange { player_id, structure_id, range } => {
                if !self.turret_access(tribes, world, player_id, structure_id) {
                    return rejected(structure_id, "no access");
                }
                if let Some(t) = self.turrets.get_mut(&structure_id) { t.range = range; }
                vec![StructureClientEvent::TurretConfigUpdated { structure_id }]
            }
            StructureServerRpc::SetTurretTargeting { player_id, structure_id, targeting } => {
                if !self.turret_access(tribes, world, player_id, structure_id) {
                    return rejected(structure_id, "no access");
                }
                if let Some(t) = self.turrets.get_mut(&structure_id) { t.targeting = targeting; }
                vec![StructureClientEvent::TurretConfigUpdated { structure_id }]
            }
            StructureServerRpc::SetTurretWarning { player_id, structure_id, warning_secs } => {
                if !self.turret_access(tribes, world, player_id, structure_id) {
                    return rejected(structure_id, "no access");
                }
                self.warning_override.insert(structure_id, warning_secs.clamp(0.0, 4.0));
                vec![StructureClientEvent::TurretConfigUpdated { structure_id }]
            }
            StructureServerRpc::Rename { player_id, structure_id, name } => {
                let Some(s) = world.structures.get(&structure_id) else {
                    return rejected(structure_id, "no such structure");
                };
                if player_id == 0 || !structures_full::can_activate(tribes, player_id, s, None) {
                    return rejected(structure_id, "no access");
                }
                if let Some(bed) = self.beds.get_mut(&structure_id) {
                    bed.name = name.clone();
                } else if let Some(label) = self.box_names.get_mut(&structure_id) {
                    label.clone_from(&name);
                } else {
                    return rejected(structure_id, "structure has no editable name");
                }
                vec![StructureClientEvent::Renamed { structure_id, name }]
            }
            StructureServerRpc::BedRespawn { player_id, structure_id, player_team, at_time } => {
                // Whole `APrimalStructureBed::SpawnedPlayerFor_Implementation`:
                // stamp `NextAllowedUseTime = now + UseCooldownTime`; in PvP a
                // destroy-after-use bed (sleeping bag, `bDestroyAfterRespawnUse`)
                // also stamps every other bed of the same `LinkedPlayerID`
                // within `UseCooldownRadius` (5000 cm ctor default), and the bag
                // itself is destroyed by the use (stock applies ~1e6 damage).
                let (destroy_after, owner, next_allowed, loc) = {
                    let Some(bed) = self.beds.get_mut(&structure_id) else {
                        return rejected(structure_id, "no such bed");
                    };
                    if !bed.can_spawn_for(player_id, player_team, at_time) {
                        return rejected(structure_id, "bed unavailable or on cooldown");
                    }
                    bed.mark_used(at_time);
                    let loc = world.structures.get(&structure_id).map(|s| s.location);
                    (bed.destroy_after_use(), bed.owner, bed.next_allowed_use_time, loc)
                };
                if destroy_after {
                    if self.pvp
                        && let Some(origin) = loc
                    {
                        let r2 = structures_full::BED_USE_COOLDOWN_RADIUS_CM.powi(2);
                        let linked: Vec<StructureId> = self
                            .beds
                            .iter()
                            .filter(|(id, b)| **id != structure_id && b.owner == owner)
                            .filter(|(id, _)| {
                                world.structures.get(id).is_some_and(|s| s.location.dist_sq(origin) <= r2)
                            })
                            .map(|(id, _)| *id)
                            .collect();
                        for id in linked {
                            if let Some(b) = self.beds.get_mut(&id) {
                                b.next_allowed_use_time = next_allowed;
                            }
                        }
                    }
                    // The bag is destroyed on use: detach it like a pickup (no
                    // cascade — bags carry no linked dependents in play).
                    if let Some(removed) = world.structures.remove(&structure_id) {
                        for link in &removed.linked_structures {
                            if let Some(n) = world.structures.get_mut(link) {
                                n.linked_structures.retain(|&x| x != structure_id);
                            }
                        }
                    }
                    self.beds.remove(&structure_id);
                    self.bed_ids.remove(&structure_id);
                    self.turrets.remove(&structure_id);
                    self.activated.remove(&structure_id);
                    self.mark_grid_dirty();
                }
                vec![StructureClientEvent::BedSpawnAllowed { structure_id, player_id }]
            }
            StructureServerRpc::FastTravel { player_id, player_team, from_structure_id, to_structure_id, at_time } => {
                // Clone beds out, mutate, write back (avoids double-borrow).
                let (Some(mut from), Some(mut to)) = (self.beds.get(&from_structure_id).cloned(), self.beds.get(&to_structure_id).cloned()) else {
                    return rejected(to_structure_id, "no such bed");
                };
                let inv = self.player_inventory.get(&player_id).cloned().unwrap_or_default();
                match structures_full::fast_travel(&mut from, &mut to, player_id, player_team, &inv, at_time) {
                    Ok(out) => {
                        self.beds.insert(from_structure_id, from);
                        self.beds.insert(to_structure_id, to);
                        self.player_inventory.insert(player_id, Vec::new());
                        vec![StructureClientEvent::FastTravelCompleted {
                            player_id,
                            from: from_structure_id,
                            to: to_structure_id,
                            dropped_at_origin: out.dropped_at_origin,
                        }]
                    }
                    Err(reason) => rejected(to_structure_id, reason),
                }
            }
            StructureServerRpc::SetTribeRankActivation { player_id, structure_id, use_group_rank, rank } => {
                let Some(s) = world.structures.get_mut(&structure_id) else {
                    return rejected(structure_id, "no such structure");
                };
                if !self.access_ok(tribes, player_id, s) {
                    return rejected(structure_id, "no access");
                }
                s.use_tribe_group_rank = use_group_rank;
                s.tribe_group_structure_rank = rank;
                vec![StructureClientEvent::ActivationToggled { structure_id, active: self.activated.get(&structure_id).copied().unwrap_or(false) }]
            }
            StructureServerRpc::VerifyStructurePlacementItemData { player_id: _, item_id } => {
                self.placement_verifications = self.placement_verifications.saturating_add(1);
                let ok = item_id != 0;
                self.verified_placements.insert(item_id, ok);
                if ok {
                    vec![StructureClientEvent::Placed { structure_id: 0 }]
                } else {
                    rejected(0, "invalid placement item data")
                }
            }
            StructureServerRpc::RequestStructuresPlacedOnFloor { player_id, requested_count } => {
                let mut ids: Vec<StructureId> = world
                    .structures
                    .values()
                    .filter(|s| {
                        s.is_foundation
                            && (s.original_placer_player_id == player_id
                                || tribes.tribe_of(player_id) == Some(s.targeting_team))
                    })
                    .map(|s| s.id)
                    .collect();
                ids.sort_unstable();
                if requested_count as usize > 0 {
                    ids.truncate(requested_count as usize);
                }
                self.floor_lists.insert(player_id, ids.clone());
                ids.into_iter()
                    .map(|structure_id| StructureClientEvent::Placed { structure_id })
                    .collect()
            }
            StructureServerRpc::RequestFastTravelToPoint {
                player_id,
                player_team,
                from_spawn_point,
                to_spawn_point,
                at_time,
            } => {
                let (Some(from_structure_id), Some(to_structure_id)) = (
                    self.bed_for_spawn_point(from_spawn_point),
                    self.bed_for_spawn_point(to_spawn_point),
                ) else {
                    return rejected(0, "unknown or ambiguous spawn point");
                };
                self.handle(
                    StructureServerRpc::FastTravel {
                        player_id,
                        player_team,
                        from_structure_id,
                        to_structure_id,
                        at_time,
                    },
                    tribes,
                    world,
                    at_time,
                )
            }
            StructureServerRpc::NotifyEditText {
                player_id,
                structure_id,
                extra_id1,
                extra_id2,
                text,
            } => {
                if text.chars().count() > 1024 {
                    return rejected(structure_id.unwrap_or(0), "edit text too long");
                }
                match structure_id {
                    Some(sid) => {
                        let Some(s) = world.structures.get(&sid) else {
                            return rejected(sid, "no such structure");
                        };
                        if player_id == 0 || !structures_full::can_activate(tribes, player_id, s, None) {
                            return rejected(sid, "no access");
                        }
                        if let Some(bed) = self.beds.get_mut(&sid) {
                            bed.name = text.clone();
                        }
                        if let Some(label) = self.box_names.get_mut(&sid) {
                            label.clone_from(&text);
                        } else {
                            self.sign_texts.insert(sid, text.clone());
                        }
                        vec![StructureClientEvent::Renamed { structure_id: sid, name: text }]
                    }
                    None => {
                        self.edited_texts.insert((extra_id1, extra_id2), text);
                        Vec::new()
                    }
                }
            }
            StructureServerRpc::SeatingStructureAction { player_id, action } => {
                if action > 15 {
                    return rejected(0, "seating action out of range");
                }
                let Some((sid, _)) = self.seating.get(&player_id).cloned() else {
                    return rejected(0, "player is not seated");
                };
                let Some(sid) = sid else {
                    return rejected(0, "player is not seated on a structure");
                };
                self.seating.insert(player_id, (Some(sid), action));
                vec![StructureClientEvent::ActivationToggled { structure_id: sid, active: true }]
            }
            StructureServerRpc::ReleaseSeatingStructure { player_id } => {
                let Some((sid, _)) = self.seating.remove(&player_id) else {
                    return rejected(0, "player is not seated");
                };
                *self.released_seating.entry(player_id).or_insert(0) += 1;
                vec![StructureClientEvent::ActivationToggled {
                    structure_id: sid.unwrap_or(0),
                    active: false,
                }]
            }
            StructureServerRpc::NetEndClimbingLadder {
                player_id,
                climb_over,
                climb_over_loc,
                right_dir,
            } => {
                if !climb_over_loc.iter().all(|v| v.is_finite()) || !right_dir.is_finite() {
                    return rejected(0, "ladder end non-finite transform");
                }
                let st = self.ladder_state.entry(player_id).or_default();
                st.climbing = false;
                st.climb_over = climb_over;
                st.climb_over_loc = climb_over_loc;
                st.right_dir = right_dir;
                Vec::new()
            }
            StructureServerRpc::ReleaseClimbingAnchor {
                player_id,
                is_climbing,
                anchor_normal,
                immediate,
            } => {
                if !anchor_normal.iter().all(|v| v.is_finite()) {
                    return rejected(0, "climbing anchor non-finite normal");
                }
                let st = self.ladder_state.entry(player_id).or_default();
                st.climbing = is_climbing;
                st.anchor_normal = anchor_normal;
                st.immediate = immediate;
                Vec::new()
            }
            StructureServerRpc::RequestClimbMove {
                player_id,
                climbing_mode,
                move_location,
                immediate,
            } => {
                if climbing_mode > 15 || !move_location.iter().all(|v| v.is_finite()) {
                    return rejected(0, "climb move invalid mode/location");
                }
                let st = self.ladder_state.entry(player_id).or_default();
                st.climbing = true;
                st.climbing_mode = climbing_mode;
                st.move_location = move_location;
                st.immediate = immediate;
                Vec::new()
            }
            StructureServerRpc::PerformTurn { player_id, turn_left } => {
                self.ladder_state.entry(player_id).or_default().turn_left = turn_left;
                Vec::new()
            }
            StructureServerRpc::SetClimbingLeftArm { player_id, left_arm } => {
                self.ladder_state.entry(player_id).or_default().left_arm = left_arm;
                Vec::new()
            }
            StructureServerRpc::RequestPlaceStructure {
                player_id,
                structure_index,
                build_location,
                build_rotation,
                item_id,
                snapped,
            } => {
                if structure_index < 0
                    || !build_location.iter().all(|v| v.is_finite())
                    || !build_rotation.iter().all(|v| v.is_finite())
                {
                    return rejected(0, "invalid place-structure request");
                }
                self.placement_requests = self.placement_requests.saturating_add(1);
                let _ = (player_id, item_id, snapped);
                vec![StructureClientEvent::Placed { structure_id: 0 }]
            }
        }
    }

    fn turret_access(&self, tribes: &TribeRegistry, world: &StructureWorld, player_id: PlayerId, structure_id: StructureId) -> bool {
        world.structures.get(&structure_id).is_some_and(|s| self.access_ok(tribes, player_id, s))
    }
}

fn rejected(structure_id: StructureId, reason: &'static str) -> Vec<StructureClientEvent> {
    vec![StructureClientEvent::Rejected { structure_id, reason }]
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_gameplay::structures::{StructureMaterial, TribeGovernance};
    use ark_gameplay::structures_full::{Bed, BedKind, TurretKind};
    use ark_gameplay::Vec3;

    fn setup() -> (TribeRegistry, StructureWorld, StructureRpcDispatcher) {
        let mut t = TribeRegistry::new();
        t.create_tribe(1, "Alpha", 10, TribeGovernance::default());
        (t, StructureWorld::new(), StructureRpcDispatcher::new(true))
    }

    fn found(id: u32) -> Structure {
        Structure::new(id, "Foundation", StructureMaterial::Wood, Vec3::ZERO, 1, 10, 1000.0, true, 0.0)
    }

    #[test]
    fn place_pin_unlock_and_turret_config_flow() {
        let (tribes, mut world, mut d) = setup();
        let ev = d.handle(StructureServerRpc::Place { structure: Box::new(found(1)), link_to: None, is_ceiling: false }, &tribes, &mut world, 0.0);
        assert_eq!(ev, vec![StructureClientEvent::Placed { structure_id: 1 }]);
        let ev = d.handle(StructureServerRpc::SetPin { player_id: 10, structure_id: 1, pin: Some(4321) }, &tribes, &mut world, 1.0);
        assert_eq!(ev, vec![StructureClientEvent::PinSet { structure_id: 1 }]);
        let ev = d.handle(StructureServerRpc::EnterPin { player_id: 99, structure_id: 1, pin: 1111 }, &tribes, &mut world, 2.0);
        assert!(matches!(ev[0], StructureClientEvent::Rejected { reason: "wrong PIN", .. }));
        let ev = d.handle(StructureServerRpc::EnterPin { player_id: 99, structure_id: 1, pin: 4321 }, &tribes, &mut world, 2.0);
        assert_eq!(ev, vec![StructureClientEvent::PinUnlocked { structure_id: 1, player_id: 99 }]);

        d.turrets.insert(1, Turret::new(TurretKind::Auto, Vec3::ZERO, 1));
        let ev = d.handle(StructureServerRpc::SetTurretRange { player_id: 10, structure_id: 1, range: TurretRange::High }, &tribes, &mut world, 3.0);
        assert_eq!(ev, vec![StructureClientEvent::TurretConfigUpdated { structure_id: 1 }]);
        assert_eq!(d.turrets[&1].range, TurretRange::High);
    }

    #[test]
    fn bed_respawn_and_fast_travel_rpc() {
        let (tribes, mut world, mut d) = setup();
        d.handle(StructureServerRpc::Place { structure: Box::new(found(1)), link_to: None, is_ceiling: false }, &tribes, &mut world, 0.0);
        d.beds.insert(1, Bed::new(BedKind::SimpleBed, 1, 10));
        d.beds.insert(2, Bed::new(BedKind::BunkBed, 1, 10));
        d.player_inventory.insert(10, vec!["Rifle".into()]);
        let ev = d.handle(
            StructureServerRpc::FastTravel { player_id: 10, player_team: 1, from_structure_id: 1, to_structure_id: 2, at_time: 100.0 },
            &tribes, &mut world, 100.0,
        );
        assert_eq!(ev, vec![StructureClientEvent::FastTravelCompleted { player_id: 10, from: 1, to: 2, dropped_at_origin: vec!["Rifle".to_string()] }]);
        assert!(d.player_inventory[&10].is_empty());
        // Immediate respawn attempt is on cooldown.
        let ev = d.handle(StructureServerRpc::BedRespawn { player_id: 10, structure_id: 1, player_team: 1, at_time: 110.0 }, &tribes, &mut world, 110.0);
        assert!(matches!(ev[0], StructureClientEvent::Rejected { .. }));
    }

    #[test]
    fn place_turret_enters_live_map_and_activation_dirties_grid() {
        let (tribes, mut world, mut d) = setup();
        d.handle(StructureServerRpc::Place { structure: Box::new(found(1)), link_to: None, is_ceiling: false }, &tribes, &mut world, 0.0);
        d.grid_dirty = false;
        let mut turret = found(2);
        turret.class_name = "TurretHeavy_C".into();
        turret.is_foundation = false;
        let ev = d.handle(StructureServerRpc::Place { structure: Box::new(turret), link_to: None, is_ceiling: false }, &tribes, &mut world, 1.0);
        assert_eq!(ev, vec![StructureClientEvent::Placed { structure_id: 2 }]);
        assert_eq!(d.turrets[&2].kind, TurretKind::Heavy, "placed heavy turret enters the live tick map");
        assert!(d.grid_dirty, "placement dirty-flags the grid");
        d.grid_dirty = false;
        let ev = d.handle(StructureServerRpc::ToggleActivation { player_id: 10, structure_id: 2, active: true }, &tribes, &mut world, 2.0);
        assert!(matches!(ev[0], StructureClientEvent::ActivationToggled { active: true, .. }));
        assert!(d.grid_dirty, "activation toggle dirty-flags the grid");
        // Pickup removes the live turret entry again (no stale ticking).
        let ev = d.handle(StructureServerRpc::Pickup { player_id: 10, structure_id: 2, at_time: 3.0 }, &tribes, &mut world, 3.0);
        assert!(matches!(ev[0], StructureClientEvent::PickedUp { .. }));
        assert!(!d.turrets.contains_key(&2), "picked-up turret leaves the live map");
    }

    #[test]
    fn sleeping_bag_use_destroys_bag_and_propagates_cooldown_in_pvp() {
        use ark_gameplay::structures_full::SLEEPING_BAG_COOLDOWN_SECS;
        let (tribes, mut world, mut d) = setup();
        // Two bags of the same owner 1000 cm apart (within the 5000 cm radius).
        let mut bag1 = found(1);
        bag1.class_name = "SleepingBag_C".into();
        bag1.is_foundation = false;
        bag1.location = ark_gameplay::Vec3::ZERO;
        let mut bag2 = found(2);
        bag2.class_name = "SleepingBag_C".into();
        bag2.is_foundation = false;
        bag2.location = ark_gameplay::Vec3::new(1000.0, 0.0, 0.0);
        d.handle(StructureServerRpc::Place { structure: Box::new(bag1), link_to: None, is_ceiling: false }, &tribes, &mut world, 0.0);
        d.handle(StructureServerRpc::Place { structure: Box::new(bag2), link_to: None, is_ceiling: false }, &tribes, &mut world, 0.0);
        assert!(d.beds.contains_key(&1) && d.beds.contains_key(&2));

        let ev = d.handle(
            StructureServerRpc::BedRespawn { player_id: 10, structure_id: 1, player_team: 1, at_time: 100.0 },
            &tribes,
            &mut world,
            100.0,
        );
        assert_eq!(ev, vec![StructureClientEvent::BedSpawnAllowed { structure_id: 1, player_id: 10 }]);
        assert!(!world.structures.contains_key(&1), "destroy-after-use bag leaves the world");
        assert!(!d.beds.contains_key(&1), "destroyed bag leaves the bed map");
        // PvP propagation: the sibling bag inherits NextAllowedUseTime.
        assert_eq!(
            d.beds[&2].next_allowed_use_time,
            100.0 + SLEEPING_BAG_COOLDOWN_SECS,
            "sibling bag within UseCooldownRadius inherits the cooldown stamp"
        );
        assert!(!d.beds[&2].can_spawn_for(10, 1, 100.0));
        assert!(d.beds[&2].can_spawn_for(10, 1, 100.0 + SLEEPING_BAG_COOLDOWN_SECS));
    }

    #[test]
    fn pickup_window_rpc() {
        let (tribes, mut world, mut d) = setup();
        d.handle(StructureServerRpc::Place { structure: Box::new(found(1)), link_to: None, is_ceiling: false }, &tribes, &mut world, 0.0);
        let ev = d.handle(StructureServerRpc::Pickup { player_id: 10, structure_id: 1, at_time: 10.0 }, &tribes, &mut world, 10.0);
        assert_eq!(ev, vec![StructureClientEvent::PickedUp { structure_id: 1 }]);
        assert!(world.structures.is_empty());
    }
}
