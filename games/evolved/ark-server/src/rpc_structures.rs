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
    /// Persistent water graph (crop growth survives re-solves).
    pub water_network: WaterNetwork,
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
                        let lower = class_name.to_ascii_lowercase();
                        if lower.contains("turret") {
                            let kind = if lower.contains("tek") {
                                TurretKind::Tek
                            } else if lower.contains("heavy") {
                                TurretKind::Heavy
                            } else {
                                TurretKind::Auto
                            };
                            self.turrets.entry(id).or_insert_with(|| Turret::new(kind, location, team));
                        }
                        if lower.contains("bed") || lower.contains("sleepingbag") {
                            let kind = if lower.contains("sleepingbag") {
                                BedKind::SleepingBag
                            } else if lower.contains("bunk") {
                                BedKind::BunkBed
                            } else {
                                BedKind::SimpleBed
                            };
                            self.beds.entry(id).or_insert_with(|| Bed::new(kind, team, placer));
                        }
                        if lower.contains("generator") {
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
                self.activated.remove(&structure_id);
                self.warning_override.remove(&structure_id);
                self.mark_grid_dirty();
                vec![StructureClientEvent::PickedUp { structure_id }]
            }
            StructureServerRpc::SetPin { player_id, structure_id, pin } => {
                let Some(s) = world.structures.get_mut(&structure_id) else {
                    return rejected(structure_id, "no such structure");
                };
                if !self.access_ok(tribes, player_id, s) {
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
                if s.pin_code == Some(pin) {
                    vec![StructureClientEvent::PinUnlocked { structure_id, player_id }]
                } else {
                    rejected(structure_id, "wrong PIN")
                }
            }
            StructureServerRpc::ToggleLock { player_id, structure_id, locked } => {
                let Some(s) = world.structures.get(&structure_id) else {
                    return rejected(structure_id, "no such structure");
                };
                if !self.access_ok(tribes, player_id, s) {
                    return rejected(structure_id, "no access");
                }
                if locked && s.pin_code.is_none() {
                    // Locking with no PIN set clears?? Stock requires a PIN first.
                    return rejected(structure_id, "set a PIN before locking");
                }
                vec![StructureClientEvent::LockToggled { structure_id, locked }]
            }
            StructureServerRpc::ToggleActivation { player_id, structure_id, active } => {
                let Some(s) = world.structures.get(&structure_id) else {
                    return rejected(structure_id, "no such structure");
                };
                if !structures_full::can_activate(tribes, player_id, s, None) {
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
                let Some(s) = world.structures.get_mut(&structure_id) else {
                    return rejected(structure_id, "no such structure");
                };
                if !self.access_ok(tribes, player_id, s) {
                    return rejected(structure_id, "no access");
                }
                s.owner_name = name.clone();
                vec![StructureClientEvent::Renamed { structure_id, name }]
            }
            StructureServerRpc::BedRespawn { player_id, structure_id, player_team, at_time } => {
                let Some(bed) = self.beds.get_mut(&structure_id) else {
                    return rejected(structure_id, "no such bed");
                };
                if !bed.can_spawn_for(player_id, player_team, at_time) {
                    return rejected(structure_id, "bed unavailable or on cooldown");
                }
                bed.mark_used(at_time);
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
    fn pickup_window_rpc() {
        let (tribes, mut world, mut d) = setup();
        d.handle(StructureServerRpc::Place { structure: Box::new(found(1)), link_to: None, is_ceiling: false }, &tribes, &mut world, 0.0);
        let ev = d.handle(StructureServerRpc::Pickup { player_id: 10, structure_id: 1, at_time: 10.0 }, &tribes, &mut world, 10.0);
        assert_eq!(ev, vec![StructureClientEvent::PickedUp { structure_id: 1 }]);
        assert!(world.structures.is_empty());
    }
}
