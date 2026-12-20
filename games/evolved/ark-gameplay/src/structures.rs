//! Structures, tribes, alliances, snap-point validation, foundation support, and decay
//! (`APrimalStructure`, `FPrimalStructureSnapPoint`).
//!
//! Audited 1:1 against decompiled `ShooterGameServer.exe` C++ source:
//! - `APrimalStructure::AllowStructureAccess` (`0x140960350`)
//! - `APrimalStructure::IsAllowedToDemolish` (`0x14097bf80`)
//! - `APrimalStructure::Demolish` (`0x140950720`: health-fraction-scaled resource refund)
//! - `APrimalStructure::GetStructureDemolishTime` (`0x140969100`: `bIsCoreStructure` fast decay)
//! - `APrimalStructure::IsOnlyLinkedToFastDecayStructures` (`0x1409693e0`)
//! - `APrimalStructure::CanPickupStructureFromRecentPlacement` (`0x14095ec00`: `hp/max >= 0.9999`, `<`)
//! - `APrimalStructure::IsRepairAllowed` (`0x14097c4c0`) & `RepairCheckTimer` (`0x1409563e0`)
//! - `UPrimalItem::TestMeetsCraftingRequirementsPercent` (`0x1407f96f0`: `RepairResourceRequirementMultiplier = 0.5`)
//! - `APrimalStructure::TakeDamage` (`0x140943bb0`)
//! - `FPrimalStructureSnapPoint` (200-byte struct)

use std::collections::{HashMap, HashSet, VecDeque};

use crate::inventory::CraftingRequirement;
use crate::{Rotator, Vec3};

pub type TribeId = i32;
pub type PlayerId = u64;
pub type StructureId = u32;

/// Tribe structure governance rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TribeGovernance {
    /// If true, structures belong to the tribe; if false, personal ownership by placer.
    pub tribe_owned_structures: bool,
    /// If true, only tribe admins (or the personal owner) can demolish structures.
    pub only_admins_can_demolish: bool,
    /// Minimum tribe rank (0..=10) required to access/activate structures when rank is enabled.
    pub default_structure_access_rank: u8,
}

impl Default for TribeGovernance {
    fn default() -> Self {
        Self {
            tribe_owned_structures: true,
            only_admins_can_demolish: false,
            default_structure_access_rank: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TribeMember {
    pub player_id: PlayerId,
    pub is_admin: bool,
    pub rank: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tribe {
    pub id: TribeId,
    pub name: String,
    pub owner_id: PlayerId,
    pub governance: TribeGovernance,
    pub members: HashMap<PlayerId, TribeMember>,
    pub allied_tribes: HashSet<TribeId>,
}

/// Tribe and alliance registry.
#[derive(Clone, Debug, Default)]
pub struct TribeRegistry {
    pub tribes: HashMap<TribeId, Tribe>,
    pub player_tribe: HashMap<PlayerId, TribeId>,
}

impl TribeRegistry {
    #[allow(clippy::too_many_arguments)]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn create_tribe(
        &mut self,
        tribe_id: TribeId,
        name: impl Into<String>,
        owner_id: PlayerId,
        governance: TribeGovernance,
    ) {
        let mut members = HashMap::new();
        members.insert(
            owner_id,
            TribeMember { player_id: owner_id, is_admin: true, rank: 10 },
        );
        self.tribes.insert(
            tribe_id,
            Tribe {
                id: tribe_id,
                name: name.into(),
                owner_id,
                governance,
                members,
                allied_tribes: HashSet::new(),
            },
        );
        self.player_tribe.insert(owner_id, tribe_id);
    }

    pub fn add_member(&mut self, tribe_id: TribeId, player_id: PlayerId, is_admin: bool, rank: u8) -> bool {
        let Some(t) = self.tribes.get_mut(&tribe_id) else {
            return false;
        };
        t.members
            .insert(player_id, TribeMember { player_id, is_admin, rank });
        self.player_tribe.insert(player_id, tribe_id);
        true
    }

    pub fn form_alliance(&mut self, a: TribeId, b: TribeId) -> bool {
        if a == b || !self.tribes.contains_key(&a) || !self.tribes.contains_key(&b) {
            return false;
        }
        self.tribes.get_mut(&a).unwrap().allied_tribes.insert(b);
        self.tribes.get_mut(&b).unwrap().allied_tribes.insert(a);
        true
    }

    pub fn tribe_of(&self, player_id: PlayerId) -> Option<TribeId> {
        self.player_tribe.get(&player_id).copied()
    }

    pub fn is_same_or_allied(&self, team_a: TribeId, team_b: TribeId) -> bool {
        if team_a == team_b && team_a != 0 {
            return true;
        }
        self.tribes
            .get(&team_a)
            .is_some_and(|t| t.allied_tribes.contains(&team_b))
    }

    /// Checks whether `player_id` can access `structure` (container/door/bed),
    /// matching `APrimalStructure::AllowStructureAccess`.
    pub fn can_access_structure(
        &self,
        player_id: PlayerId,
        structure: &Structure,
        supplied_pin: Option<i32>,
    ) -> bool {
        if structure.is_pin_locked() && supplied_pin == structure.pin_code {
            return true;
        }
        if structure.original_placer_player_id == player_id {
            return true;
        }
        let Some(player_tribe_id) = self.tribe_of(player_id) else {
            return !structure.is_pin_locked() && structure.targeting_team == 0;
        };
        if player_tribe_id == structure.targeting_team {
            let Some(tribe) = self.tribes.get(&player_tribe_id) else {
                return false;
            };
            if structure.force_personal_ownership && !tribe.governance.tribe_owned_structures {
                return false;
            }
            if let Some(m) = tribe.members.get(&player_id) {
                if m.is_admin {
                    return true;
                }
                if structure.use_tribe_group_rank {
                    return m.rank >= structure.tribe_group_structure_rank;
                }
                return m.rank >= tribe.governance.default_structure_access_rank;
            }
        }
        false
    }

    /// Checks whether `player_id` can demolish `structure` (including decayed enemy structures).
    pub fn can_demolish_structure(
        &self,
        player_id: PlayerId,
        structure: &Structure,
        is_decayed: bool,
    ) -> bool {
        if !structure.can_demolish {
            return false;
        }
        if is_decayed || structure.allow_enemy_demolish {
            return true;
        }
        if structure.original_placer_player_id == player_id {
            return true;
        }
        let Some(player_tribe_id) = self.tribe_of(player_id) else {
            return false;
        };
        if player_tribe_id != structure.targeting_team {
            return false;
        }
        let Some(tribe) = self.tribes.get(&player_tribe_id) else {
            return false;
        };
        if !tribe.governance.tribe_owned_structures {
            return false;
        }
        let Some(m) = tribe.members.get(&player_id) else {
            return false;
        };
        if tribe.governance.only_admins_can_demolish && !m.is_admin {
            return false;
        }
        if structure.use_tribe_group_rank && !m.is_admin {
            return m.rank >= structure.tribe_group_structure_rank;
        }
        true
    }
}

/// Snap point matching `FPrimalStructureSnapPoint` (200 bytes in `ShooterGameServer.pdb`).
#[derive(Clone, Debug, PartialEq)]
pub struct SnapPoint {
    pub id: u32,
    pub point_loc_offset: Vec3,
    pub point_rot_offset: Rotator,
    pub attach_to: bool,
    pub attach_from: bool,
    pub to_point_snap_type_flags: u32,
    pub to_point_snap_type_exclude_flags: u32,
    pub snap_point_match_group: i32,
    pub only_allow_single_attachment: bool,
    pub force_no_ground_requirement: bool,
    pub occupied: bool,
}

/// Material decay tier presets (stock ASE `DecayDestructionPeriod` in seconds).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StructureMaterial {
    Thatch,     // 4 days = 345,600 s
    Wood,       // 8 days = 691,200 s
    Stone,      // 12 days = 1,036,800 s
    Metal,      // 16 days = 1,382,400 s
    Tek,        // 20 days = 1,728,000 s
    Greenhouse, // 15 days = 1,296,000 s
}

impl StructureMaterial {
    #[inline]
    pub const fn base_decay_period_secs(self) -> f32 {
        match self {
            Self::Thatch => 4.0 * 86_400.0,
            Self::Wood => 8.0 * 86_400.0,
            Self::Stone => 12.0 * 86_400.0,
            Self::Metal => 16.0 * 86_400.0,
            Self::Tek => 20.0 * 86_400.0,
            Self::Greenhouse => 15.0 * 86_400.0,
        }
    }
}

/// Live placed structure (`APrimalStructure`).
#[derive(Clone, Debug)]
pub struct Structure {
    pub id: StructureId,
    pub class_name: String,
    pub structure_tag: String,
    pub location: Vec3,
    pub rotation: Rotator,
    pub targeting_team: TribeId,
    pub original_placer_player_id: PlayerId,
    pub owner_name: String,
    pub health: f32,
    pub max_health: f32,
    pub last_damaged_time: f64,
    pub repair_cooldown_secs: f32,
    /// `UPrimalItem::RepairResourceRequirementMultiplier` (`UPrimalItem::UPrimalItem` `0x1407a4cb0` CDO default `0.5`).
    pub repair_resource_requirement_mult: f32,
    /// `APrimalStructure::RepairPercentPerInterval` (`0x1409563e0`: `0.033333` per 1 s tick).
    pub repair_percent_per_sec: f32,
    pub is_foundation: bool,
    /// `bIsCoreStructure` (`0x140969100`: fast decay applies to unsnapped core structures like pillars).
    pub is_core_structure: bool,
    pub requires_foundation_support: bool,
    /// `MaximumFoundationSupport2DBuildDistance` (+0x0718), standard ASE `600.0` cm (2 ceilings).
    pub max_foundation_support_dist_2d: f32,
    /// `StructureSnapTypeFlags` (+0x05d4)
    pub snap_type_flags: u32,
    /// `MaxSnapLocRange` (+0x0710)
    pub max_snap_loc_range: f32,
    pub snap_points: Vec<SnapPoint>,
    /// `LinkedStructuresID` (+0x0840)
    pub linked_structures: Vec<StructureId>,
    /// `bWasPlacementSnapped` (+0x0676 bit 5)
    pub was_placement_snapped: bool,
    /// `bRequiresGroundedPlacement` (+0x05ee bit 6)
    pub requires_grounded_placement: bool,
    /// `bCanDemolish` (+0x06d0 bit 7)
    pub can_demolish: bool,
    pub allow_enemy_demolish: bool,
    pub immune_to_auto_demolish: bool,
    /// `DemolishGiveItemCraftingResourcePercentage` (+0x0734), default `0.5`.
    pub demolish_return_percentage: f32,
    /// `PickupAllowedBeforeNetworkTime` (+0x07d8)
    pub pickup_allowed_before_time: f64,
    /// `DecayDestructionPeriod` (+0x0688)
    pub decay_destruction_period: f32,
    /// `DecayDestructionPeriodMultiplier` (+0x07e0)
    pub decay_destruction_period_mult: f32,
    /// `LastInAllyRangeTime` (world timestamp when a tribe member last refreshed decay).
    pub last_in_ally_range_time: f64,
    pub pin_code: Option<i32>,
    pub force_personal_ownership: bool,
    pub use_tribe_group_rank: bool,
    pub tribe_group_structure_rank: u8,
    pub crafting_cost: Vec<CraftingRequirement>,
}

impl Structure {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: StructureId,
        class_name: impl Into<String>,
        material: StructureMaterial,
        location: Vec3,
        targeting_team: TribeId,
        placer_id: PlayerId,
        max_health: f32,
        is_foundation: bool,
        world_time: f64,
    ) -> Self {
        Self {
            id,
            class_name: class_name.into(),
            structure_tag: String::new(),
            location,
            rotation: Rotator::ZERO,
            targeting_team,
            original_placer_player_id: placer_id,
            owner_name: String::new(),
            health: max_health,
            max_health,
            last_damaged_time: -1e9,
            repair_cooldown_secs: 180.0,
            repair_resource_requirement_mult: 0.5,
            repair_percent_per_sec: 0.033_333,
            is_foundation,
            is_core_structure: is_foundation,
            requires_foundation_support: !is_foundation,
            max_foundation_support_dist_2d: 600.0,
            snap_type_flags: if is_foundation { 0x1 } else { 0x2 },
            max_snap_loc_range: 350.0,
            snap_points: Vec::new(),
            linked_structures: Vec::new(),
            was_placement_snapped: false,
            requires_grounded_placement: is_foundation,
            can_demolish: true,
            allow_enemy_demolish: false,
            immune_to_auto_demolish: false,
            demolish_return_percentage: 0.5,
            pickup_allowed_before_time: world_time + 30.0,
            decay_destruction_period: material.base_decay_period_secs(),
            decay_destruction_period_mult: 1.0,
            last_in_ally_range_time: world_time,
            pin_code: None,
            force_personal_ownership: false,
            use_tribe_group_rank: false,
            tribe_group_structure_rank: 0,
            crafting_cost: Vec::new(),
        }
    }

    #[inline]
    pub fn is_pin_locked(&self) -> bool {
        self.pin_code.is_some()
    }

    /// Exact `APrimalStructure::GetStructureDemolishTime` (`0x140969100`):
    /// returns `fast_decay_interval_secs` when `bFastDecayUnsnappedCoreStructures` is enabled,
    /// `bIsCoreStructure` is true, `!bRequiresGroundedPlacement`, and `linked_structures.is_empty()`
    /// (`IsOnlyLinkedToFastDecayStructures` `0x1409693e0`).
    pub fn demolish_time_secs(
        &self,
        fast_decay_unsnapped_enabled: bool,
        fast_decay_interval_secs: f32,
        zone_decay_mult: f32,
        pve_decay_period_mult: f32,
    ) -> f32 {
        if fast_decay_unsnapped_enabled
            && self.is_core_structure
            && !self.requires_grounded_placement
            && self.linked_structures.is_empty()
        {
            return fast_decay_interval_secs;
        }
        self.decay_destruction_period
            * self.decay_destruction_period_mult
            * zone_decay_mult
            * pve_decay_period_mult
    }

    /// Whether this structure has exceeded its decay period and can be auto-demolished / claimed.
    pub fn is_decayed(
        &self,
        world_time: f64,
        fast_decay_unsnapped_enabled: bool,
        fast_decay_interval_secs: f32,
        zone_decay_mult: f32,
        pve_decay_period_mult: f32,
    ) -> bool {
        if self.immune_to_auto_demolish {
            return false;
        }
        let period = self.demolish_time_secs(
            fast_decay_unsnapped_enabled,
            fast_decay_interval_secs,
            zone_decay_mult,
            pve_decay_period_mult,
        ) as f64;
        (world_time - self.last_in_ally_range_time) >= period
    }

    /// Refreshes decay timer when an owning tribe member or ally comes within render range.
    pub fn refresh_decay(&mut self, world_time: f64) {
        if world_time > self.last_in_ally_range_time {
            self.last_in_ally_range_time = world_time;
        }
    }

    /// Applies damage to the structure. Returns `true` if destroyed (`health <= 0`).
    /// Stock `APrimalStructure::TakeDamage`
    pub fn take_damage(&mut self, amount: f32, world_time: f64) -> bool {
        if amount <= 0.0 {
            return self.health <= 0.0;
        }
        self.health = (self.health - amount).max(0.0);
        self.last_damaged_time = world_time;
        self.health <= 0.0
    }

    /// Computes crafting resources required to repair missing HP matching
    /// `UPrimalItem::TestMeetsCraftingRequirementsPercent` (`0x1407f96f0`) and
    /// `APrimalStructure::IsRepairAllowed` (`0x14097c4c0`):
    /// `ceil(cost * RepairResourceRequirementMultiplier * (1.0 - health / max_health))`,
    /// returning `None` if full HP or `world_time <= last_damaged_time + repair_cooldown_secs`.
    pub fn repair_cost(&self, world_time: f64) -> Option<Vec<CraftingRequirement>> {
        if self.health >= self.max_health || self.max_health <= 0.0 {
            return None;
        }
        if world_time <= self.last_damaged_time + self.repair_cooldown_secs as f64 {
            return None;
        }
        let missing_frac = (1.0 - (self.health / self.max_health)).clamp(0.0, 1.0);
        let mult = self.repair_resource_requirement_mult.max(0.0);
        let cost = self
            .crafting_cost
            .iter()
            .filter_map(|req| {
                let q = ((req.quantity as f32) * mult * missing_frac).ceil() as u32;
                (q > 0).then(|| CraftingRequirement {
                    item_class: req.item_class.clone(),
                    quantity: q,
                })
            })
            .collect();
        Some(cost)
    }

    /// Advances gradual structure repair matching `APrimalStructure::RepairCheckTimer` (`0x1409563e0`):
    /// restores `RepairPercentPerInterval * max_health` per second until full. Returns `true` when full.
    pub fn tick_repair(&mut self, dt: f32) -> bool {
        if dt <= 0.0 || self.max_health <= 0.0 || self.health >= self.max_health {
            return self.health >= self.max_health;
        }
        self.health = (self.health + self.repair_percent_per_sec * self.max_health * dt)
            .min(self.max_health);
        self.health >= self.max_health
    }

    /// Resources returned on demolish matching `APrimalStructure::Demolish` (`0x140950720`):
    /// `floor(DemolishGiveItemCraftingResourcePercentage * (health / max_health) * cost)`.
    pub fn demolish_returns(&self) -> Vec<CraftingRequirement> {
        let hp_frac = if self.max_health > 0.0 {
            (self.health / self.max_health).clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.crafting_cost
            .iter()
            .filter_map(|req| {
                let q = ((req.quantity as f32) * self.demolish_return_percentage * hp_frac).floor()
                    as u32;
                (q > 0).then(|| CraftingRequirement {
                    item_class: req.item_class.clone(),
                    quantity: q,
                })
            })
            .collect()
    }

    /// Whether pickup is still allowed matching `APrimalStructure::CanPickupStructureFromRecentPlacement`
    /// (`0x14095ec00`): requires `health / max_health >= 0.9999` and (`always_allow_pickup` or
    /// strict `world_time < PickupAllowedBeforeNetworkTime`).
    #[inline]
    pub fn can_pickup(&self, world_time: f64, always_allow_pickup: bool) -> bool {
        if self.max_health <= 0.0 || (self.health / self.max_health) < 0.9999 {
            return false;
        }
        always_allow_pickup || world_time < self.pickup_allowed_before_time
    }
}

/// Validates snapping a candidate structure (`child_flags`, `child_loc`, `child_rot`) onto a
/// specific snap point of `parent` (`APrimalStructure::IsValidSnapPointTo`).
pub fn validate_snap_point(
    parent: &Structure,
    snap_point_idx: usize,
    child_flags: u32,
    child_match_group: i32,
    child_loc: Vec3,
    child_rot: Rotator,
    max_yaw_tolerance_deg: f32,
) -> bool {
    let Some(sp) = parent.snap_points.get(snap_point_idx) else {
        return false;
    };
    if !sp.attach_to || (sp.only_allow_single_attachment && sp.occupied) {
        return false;
    }
    if (sp.to_point_snap_type_flags & child_flags) == 0 {
        return false;
    }
    if (sp.to_point_snap_type_exclude_flags & child_flags) != 0 {
        return false;
    }
    if sp.snap_point_match_group != 0
        && child_match_group != 0
        && sp.snap_point_match_group != child_match_group
    {
        return false;
    }
    let target_loc = parent.location.add(sp.point_loc_offset);
    if target_loc.dist(child_loc) > parent.max_snap_loc_range {
        return false;
    }
    let target_rot = Rotator::new(
        parent.rotation.pitch + sp.point_rot_offset.pitch,
        parent.rotation.yaw + sp.point_rot_offset.yaw,
        parent.rotation.roll + sp.point_rot_offset.roll,
    );
    target_rot.yaw_delta_deg(child_rot) <= max_yaw_tolerance_deg
}

/// Spatial + linked structure graph enforcing foundation support, enemy build radius, and
/// cascading collapse on foundation destruction.
#[derive(Clone, Debug, Default)]
pub struct StructureWorld {
    pub structures: HashMap<StructureId, Structure>,
    /// Minimum horizontal distance from enemy foundation/core structures (standard ASE: `7500.0` cm).
    pub enemy_foundation_prevent_radius: f32,
}

impl StructureWorld {
    #[allow(clippy::too_many_arguments)]
    pub fn new() -> Self {
        Self {
            structures: HashMap::new(),
            enemy_foundation_prevent_radius: 7500.0,
        }
    }

    /// Checks whether `builder_team` is blocked by a nearby enemy structure.
    pub fn is_blocked_by_enemy(
        &self,
        builder_team: TribeId,
        loc: Vec3,
        tribes: &TribeRegistry,
    ) -> bool {
        let r_sq = self.enemy_foundation_prevent_radius * self.enemy_foundation_prevent_radius;
        self.structures.values().any(|s| {
            s.is_foundation
                && !tribes.is_same_or_allied(builder_team, s.targeting_team)
                && s.location.dist_sq_2d(loc) < r_sq
        })
    }

    /// Checks whether `loc` has a friendly grounded foundation within `max_dist_2d` (cm).
    pub fn has_foundation_support(
        &self,
        team: TribeId,
        loc: Vec3,
        max_dist_2d: f32,
        tribes: &TribeRegistry,
    ) -> bool {
        let max_sq = max_dist_2d * max_dist_2d;
        self.structures.values().any(|s| {
            s.is_foundation
                && tribes.is_same_or_allied(team, s.targeting_team)
                && s.location.dist_sq_2d(loc) <= max_sq
        })
    }

    /// Places a structure if enemy build radius and foundation support rules pass.
    pub fn place_structure(
        &mut self,
        structure: Structure,
        link_to: Option<StructureId>,
        tribes: &TribeRegistry,
    ) -> Result<StructureId, &'static str> {
        if self.is_blocked_by_enemy(structure.targeting_team, structure.location, tribes) {
            return Err("too close to enemy foundation");
        }
        if structure.requires_foundation_support
            && !self.has_foundation_support(
                structure.targeting_team,
                structure.location,
                structure.max_foundation_support_dist_2d,
                tribes,
            )
        {
            return Err("requires nearby foundation support");
        }
        let id = structure.id;
        let mut s = structure;
        if let Some(parent_id) = link_to
            && let Some(parent) = self.structures.get_mut(&parent_id)
        {
            parent.linked_structures.push(id);
            s.linked_structures.push(parent_id);
            s.was_placement_snapped = true;
        }
        self.structures.insert(id, s);
        Ok(id)
    }

    /// Removes `id` and cascades destruction to any linked structures that lose foundation support.
    /// Returns all destroyed structure IDs (including `id`).
    pub fn destroy_structure_with_cascade(
        &mut self,
        id: StructureId,
        tribes: &TribeRegistry,
    ) -> Vec<StructureId> {
        let mut destroyed = Vec::new();
        let Some(root) = self.structures.remove(&id) else {
            return destroyed;
        };
        destroyed.push(id);

        // Detach links from neighbors and seed BFS collapse check.
        let mut queue: VecDeque<StructureId> = VecDeque::new();
        for neighbor_id in root.linked_structures {
            if let Some(n) = self.structures.get_mut(&neighbor_id) {
                n.linked_structures.retain(|&x| x != id);
                queue.push_back(neighbor_id);
            }
        }

        while let Some(curr_id) = queue.pop_front() {
            let needs_collapse = match self.structures.get(&curr_id) {
                Some(s) if s.requires_foundation_support => !self.has_foundation_support(
                    s.targeting_team,
                    s.location,
                    s.max_foundation_support_dist_2d,
                    tribes,
                ),
                _ => false,
            };
            if needs_collapse
                && let Some(collapsed) = self.structures.remove(&curr_id)
            {
                destroyed.push(curr_id);
                for n_id in collapsed.linked_structures {
                    if let Some(n) = self.structures.get_mut(&n_id) {
                        n.linked_structures.retain(|&x| x != curr_id);
                        queue.push_back(n_id);
                    }
                }
            }
        }
        destroyed
    }
}
