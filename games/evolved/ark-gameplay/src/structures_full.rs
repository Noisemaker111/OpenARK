//! Full stock structure systems (`APrimalStructure` family) extending [`crate::structures`]:
//! snap-point placement & foundation support, electrical/water graphs, turrets, beds/fast-travel,
//! PIN/tribe locks, pickup and decay.
//!
//! Audited against decompiled `ShooterGameServer.exe` C++:
//! - `APrimalStructureTurret` (`src/a/APrimalStructureTurret.c`): `Tick` (`0x140a39740`),
//!   `FindTarget` (`0x140a263e0`), `IsValidToFire` (`0x140a3bfe0`), `CanFire` (`0x140a41810`),
//!   `ConsumeAmmo` (`0x140a43020`), `ApplyPinCode` (`0x140a445c0`), `CopySettingsToTurrentsInRange`
//!   (`0x140a43100`, 100-turret/`10000 cm` copy radius), `ClientsFireProjectile` (`0x140a38940`).
//! - `APrimalStructureBed` (`src/a/APrimalStructureBed.c`): `AllowSpawnForPlayer` (`0x140985770`),
//!   `AllowSpawnForDownloadedPlayer` (`0x140987dd0`, fast-travel), `SpawnedPlayerFor_Implementation`
//!   (`0x140989bd0`), `CheckStructureActivateTribeGroupPermission` (`0x1409897c0`).
//! - `APrimalStructureWaterPipe` (`src/a/APrimalStructureWaterPipe.c`): `CheckForWater` (`0x140a69050`),
//!   `ParseGraphForWater` (`0x140a68c60`), `RefreshWaterState` (`0x140a68b80`), `SetHasWater` (`0x140a68250`).
//! - `APrimalStructureItemContainer` (`src/a/APrimalStructureItemContainer.c`): `IsPowered` (`0x14035a7f0`),
//!   `RefreshPowered` (`0x1409c2b30`) — generators/outlets/consumers are BP containers of this class.
//! - `APrimalStructure` (`src/a/APrimalStructure.c`): `Demolish` (`0x140950720`),
//!   `PickupStructure` (`0x14097a630`), `IsValidSnapPointTo`, `ClientUpdateLinkedStructures` (`0x140959580`).

use std::collections::{HashMap, HashSet, VecDeque};

use crate::structures::{
    PlayerId, Structure, StructureId, StructureWorld, TribeId, TribeRegistry,
};
use crate::Vec3;

// ---------------------------------------------------------------------------
// Snap types, foundation support, enemy radius
// ---------------------------------------------------------------------------

/// `EPrimalStructureSnapType` bit flags (stock `StructureSnapTypeFlags`).
pub mod snap {
    pub const FOUNDATION: u32 = 1 << 0;
    pub const PILLAR: u32 = 1 << 1;
    pub const WALL: u32 = 1 << 2;
    pub const CEILING: u32 = 1 << 3;
    pub const DOORFRAME: u32 = 1 << 4;
    pub const ROOF: u32 = 1 << 5;
    pub const FENCE: u32 = 1 << 6;
    pub const PIPE: u32 = 1 << 7;
    pub const CABLE: u32 = 1 << 8;
    pub const ANY_STRUCTURE: u32 = u32::MAX;
}

/// Enemy foundation exclusion radius (cm): `6000` in both PvP and PvE per brief/stock.
pub const ENEMY_FOUNDATION_RADIUS_CM: f32 = 6000.0;
/// One foundation/ceiling tile edge (cm); max ceiling overhang is 2 tiles = `600 cm`.
pub const TILE_CM: f32 = 300.0;
pub const MAX_CEILING_OVERHANG_TILES: f32 = 2.0;
pub const MAX_FOUNDATION_SUPPORT_DIST_CM: f32 = MAX_CEILING_OVERHANG_TILES * TILE_CM;

/// Snap-type match: child flags must intersect `to_point` flags and miss exclusion flags
/// (`APrimalStructure::IsValidSnapPointTo`).
pub fn snap_type_matches(to_point_flags: u32, exclude_flags: u32, child_flags: u32) -> bool {
    child_flags != 0 && (to_point_flags & child_flags) != 0 && (exclude_flags & child_flags) == 0
}

/// Whether `loc` is within `tiles` tiles (2D) of any friendly foundation/pillar core.
/// Ceilings may overhang at most [`MAX_CEILING_OVERHANG_TILES`] tiles from support.
pub fn within_ceiling_overhang(world: &StructureWorld, team: TribeId, loc: Vec3, tribes: &TribeRegistry) -> bool {
    let max_sq = (MAX_CEILING_OVERHANG_TILES * TILE_CM).powi(2);
    world.structures.values().any(|s| {
        (s.is_foundation || s.is_core_structure)
            && tribes.is_same_or_allied(team, s.targeting_team)
            && s.location.dist_sq_2d(loc) <= max_sq
    })
}

/// Full placement gate: enemy-foundation radius (`6000 cm`), foundation support (or ceiling
/// overhang for ceilings), and grounded requirement.
pub fn can_place(
    world: &StructureWorld,
    candidate: &Structure,
    tribes: &TribeRegistry,
    is_ceiling: bool,
) -> Result<(), &'static str> {
    let r_sq = ENEMY_FOUNDATION_RADIUS_CM * ENEMY_FOUNDATION_RADIUS_CM;
    let blocked = world.structures.values().any(|s| {
        s.is_foundation
            && !tribes.is_same_or_allied(candidate.targeting_team, s.targeting_team)
            && s.location.dist_sq_2d(candidate.location) < r_sq
    });
    if blocked {
        return Err("too close to enemy foundation");
    }
    if is_ceiling {
        if !within_ceiling_overhang(world, candidate.targeting_team, candidate.location, tribes) {
            return Err("ceiling exceeds 2-tile overhang");
        }
    } else if candidate.requires_foundation_support
        && !world.has_foundation_support(
            candidate.targeting_team,
            candidate.location,
            candidate.max_foundation_support_dist_2d.max(MAX_FOUNDATION_SUPPORT_DIST_CM),
            tribes,
        )
    {
        return Err("requires nearby foundation support");
    }
    Ok(())
}

/// Cascading destruction when a support is removed (delegates to `StructureWorld` BFS).
pub fn cascade_destroy(world: &mut StructureWorld, id: StructureId, tribes: &TribeRegistry) -> Vec<StructureId> {
    world.destroy_structure_with_cascade(id, tribes)
}

// ---------------------------------------------------------------------------
// PIN codes & tribe-rank activation
// ---------------------------------------------------------------------------

/// PIN must be exactly 4 digits (`0..=9999`).
pub fn valid_pin(pin: i32) -> bool {
    (0..=9999).contains(&pin)
}

/// Stock `APrimalStructure::AllowStructureAccess`-style activation check including PIN:
/// correct PIN, personal owner, or same-tribe member meeting the structure/tr tribe rank.
/// Admins bypass rank (`APrimalStructureBed::CheckStructureActivateTribeGroupPermission`).
pub fn can_activate(
    tribes: &TribeRegistry,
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
    let Some(team) = tribes.tribe_of(player_id) else { return false };
    if team != structure.targeting_team {
        return false;
    }
    let Some(tribe) = tribes.tribes.get(&team) else { return false };
    let Some(member) = tribe.members.get(&player_id) else { return false };
    if member.is_admin {
        return true;
    }
    if structure.force_personal_ownership && !tribe.governance.tribe_owned_structures {
        return false;
    }
    if structure.use_tribe_group_rank {
        member.rank >= structure.tribe_group_structure_rank
    } else {
        member.rank >= tribe.governance.default_structure_access_rank
    }
}

/// Sets/removes a PIN. Returns `false` for a non-4-digit code.
pub fn set_pin(structure: &mut Structure, pin: Option<i32>) -> bool {
    match pin {
        Some(p) if !valid_pin(p) => false,
        p => {
            structure.pin_code = p;
            true
        }
    }
}

/// Pickup window: stock default `30 s` after placement (already stamped on `Structure::new`
/// as `PickupAllowedBeforeNetworkTime`); `always_allow` mirrors `bAlwaysAllowStructurePickup`.
pub const PICKUP_WINDOW_SECS: f64 = 30.0;

pub fn can_pickup(structure: &Structure, world_time: f64, always_allow_pickup: bool) -> bool {
    structure.can_pickup(world_time, always_allow_pickup)
}

/// Demolish refund: `0.5 * (health / max_health)` of crafting cost (`APrimalStructure::Demolish`).
pub fn demolish_returns(structure: &Structure) -> Vec<crate::inventory::CraftingRequirement> {
    structure.demolish_returns()
}

/// APrimalCharacter::TagFriendlyStructures queries the internal primitive
/// octree. These are stasis component flags, not physics collision channels.
pub const FRIENDLY_HALF_EXTENT_CM: f32 = 24_000.0;
pub const STRUCTURE_STASIS_FLAG: u32 = 0x10; // APrimalStructure ctor, RVA 008e72cd
pub const TAMED_STASIS_FLAG: u32 = 0x8000; // APrimalDinoCharacter::BeginPlay + tame

#[derive(Clone, Copy, Debug)]
pub struct FriendlyComponent {
    pub octree_mask: u32,
    pub can_be_damaged: bool,
    pub extent: Vec3,
}

impl FriendlyComponent {
    pub fn in_range(self, team: TribeId, pos: Vec3, owner_team: TribeId, center: Vec3) -> bool {
        // TConstElementBoxMaskedIterator accepts *any* matching bit and
        // includes touching bounds. No stasis distance multiplier applies.
        team == owner_team
            && self.can_be_damaged
            && self.octree_mask & (STRUCTURE_STASIS_FLAG | TAMED_STASIS_FLAG) != 0
            && overlaps_box(pos, center, self.extent, FRIENDLY_HALF_EXTENT_CM)
    }
}

fn overlaps_box(pos: Vec3, center: Vec3, extent: Vec3, half: f32) -> bool {
    (pos.x - center.x).abs() <= half + extent.x
        && (pos.y - center.y).abs() <= half + extent.y
        && (pos.z - center.z).abs() <= half + extent.z
}

/// Point-only variant for callers with an already eligible structure.
pub fn refresh_decay_if_member_near(
    structure: &mut Structure,
    team_positions: impl IntoIterator<Item = (TribeId, Vec3)>,
    _tribes: &TribeRegistry,
    half_extent_cm: f32,
    world_time: f64,
) -> bool {
    let near = team_positions.into_iter().any(|(team, pos)| {
        structure.targeting_team == team
            && overlaps_box(pos, structure.location, Vec3::ZERO, half_extent_cm)
    });
    if near {
        structure.last_in_ally_range_time = world_time;
    }
    near
}

// ---------------------------------------------------------------------------
// Electrical network: generator -> cable -> outlet -> consumer
// ---------------------------------------------------------------------------

/// Gasoline consumed per hour by a running generator (1 gasoline/hr).
pub const GASOLINE_PER_HOUR: f32 = 1.0;
/// A consumer is powered when within this many cm of a live outlet.
pub const OUTLET_RADIUS_CM: f32 = 2500.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GeneratorKind {
    Gasoline,
    Wind,
    Tek,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerNodeKind {
    Generator(GeneratorKind),
    Cable,
    Outlet,
    Consumer,
}

#[derive(Clone, Debug)]
pub struct PowerNode {
    pub kind: PowerNodeKind,
    pub location: Vec3,
    pub links: Vec<StructureId>,
    /// Generator switch (`bIsActivated` on the powered container).
    pub active: bool,
    /// Gasoline fuel units (fractional hours remain as `gasoline / GASOLINE_PER_HOUR`).
    pub gasoline: f32,
    /// Tek Element pairs; a live Tek generator powers consumers within `tek_radius_cm`.
    pub tek_elements: u32,
    pub tek_radius_cm: f32,
    pub powered: bool,
}

impl PowerNode {
    pub fn new(kind: PowerNodeKind, location: Vec3) -> Self {
        Self { kind, location, links: Vec::new(), active: false, gasoline: 0.0, tek_elements: 0, tek_radius_cm: 10_000.0, powered: false }
    }
    pub fn is_live_generator(&self) -> bool {
        match self.kind {
            PowerNodeKind::Generator(GeneratorKind::Gasoline) => self.active && self.gasoline > 0.0,
            PowerNodeKind::Generator(GeneratorKind::Wind) | PowerNodeKind::Generator(GeneratorKind::Tek) => {
                self.active && (self.kind != PowerNodeKind::Generator(GeneratorKind::Tek) || self.tek_elements > 0)
            }
            _ => false,
        }
    }
}

/// Electrical graph with BFS propagation (`RefreshPowered`/`ParseGraphForWater` analogue).
#[derive(Clone, Debug, Default)]
pub struct PowerNetwork {
    pub nodes: HashMap<StructureId, PowerNode>,
}

impl PowerNetwork {
    pub fn link(&mut self, a: StructureId, b: StructureId) {
        if let Some(n) = self.nodes.get_mut(&a) && !n.links.contains(&b) { n.links.push(b); }
        if let Some(n) = self.nodes.get_mut(&b) && !n.links.contains(&a) { n.links.push(a); }
    }

    /// Drains gasoline at 1/hr; a dry gasoline generator stops being live. Returns ids dried out.
    pub fn tick_fuel(&mut self, dt_secs: f32) -> Vec<StructureId> {
        let mut dried = Vec::new();
        for (id, n) in &mut self.nodes {
            if n.kind == PowerNodeKind::Generator(GeneratorKind::Gasoline) && n.active && n.gasoline > 0.0 {
                n.gasoline = (n.gasoline - GASOLINE_PER_HOUR * dt_secs / 3600.0).max(0.0);
                if n.gasoline <= 0.0 { dried.push(*id); }
            }
        }
        dried
    }

    /// Recomputes `powered` for every node. Returns the powered id set.
    /// Live generators energise linked cables/outlets (BFS); Tek generators also directly
    /// energise consumers within their radius; outlets energise consumers within
    /// [`OUTLET_RADIUS_CM`] (linked or not).
    pub fn refresh_power(&mut self) -> HashSet<StructureId> {
        for n in self.nodes.values_mut() { n.powered = false; }
        let mut queue: VecDeque<StructureId> = VecDeque::new();
        let mut seen: HashSet<StructureId> = HashSet::new();
        // Snapshot live-generator locations/radii first (avoid borrow across mutation).
        let gens: Vec<(StructureId, Vec3, PowerNodeKind, f32)> = self.nodes.iter()
            .filter(|(_, n)| n.is_live_generator())
            .map(|(id, n)| (*id, n.location, n.kind, n.tek_radius_cm))
            .collect();
        for (id, loc, kind, radius) in &gens {
            self.nodes.get_mut(id).unwrap().powered = true;
            queue.push_back(*id);
            seen.insert(*id);
            if *kind == PowerNodeKind::Generator(GeneratorKind::Tek) {
                let r_sq = radius * radius;
                let direct: Vec<StructureId> = self.nodes.iter()
                    .filter(|(_, n)| n.kind == PowerNodeKind::Consumer && n.location.dist_sq(*loc) <= r_sq)
                    .map(|(id, _)| *id).collect();
                for cid in direct {
                    if seen.insert(cid) { self.nodes.get_mut(&cid).unwrap().powered = true; }
                }
            }
        }
        while let Some(cur) = queue.pop_front() {
            let neighbours = self.nodes.get(&cur).map(|n| n.links.clone()).unwrap_or_default();
            for nb in neighbours {
                if seen.contains(&nb) { continue; }
                let energisable = self.nodes.get(&nb).is_some_and(|n| {
                    matches!(n.kind, PowerNodeKind::Cable | PowerNodeKind::Outlet | PowerNodeKind::Consumer)
                });
                if energisable {
                    seen.insert(nb);
                    self.nodes.get_mut(&nb).unwrap().powered = true;
                    queue.push_back(nb);
                }
            }
        }
        // Outlets power nearby consumers even without a direct link.
        let outlets: Vec<Vec3> = self.nodes.values()
            .filter(|n| n.powered && n.kind == PowerNodeKind::Outlet)
            .map(|n| n.location).collect();
        if !outlets.is_empty() {
            let r_sq = OUTLET_RADIUS_CM * OUTLET_RADIUS_CM;
            for n in self.nodes.values_mut() {
                if n.kind == PowerNodeKind::Consumer
                    && outlets.iter().any(|o| n.location.dist_sq(*o) <= r_sq)
                {
                    n.powered = true;
                }
            }
        }
        let powered: HashSet<StructureId> = self.nodes.iter().filter(|(_, n)| n.powered).map(|(id, _)| *id).collect();
        powered
    }
}

// ---------------------------------------------------------------------------
// Water network: intake/reservoir -> pipe -> tap -> crop plot
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaterNodeKind {
    /// Always-water source (river/lake intake).
    Intake,
    Reservoir,
    Pipe,
    Tap,
    CropPlot,
}

#[derive(Clone, Debug)]
pub struct WaterNode {
    pub kind: WaterNodeKind,
    pub location: Vec3,
    pub links: Vec<StructureId>,
    /// Reservoir water units.
    pub stored_water: f32,
    pub has_water: bool,
    pub irrigated: bool,
    pub inside_greenhouse: bool,
    /// Fertilizer seconds remaining; ticks down only while irrigated.
    pub fertilizer_secs: f32,
    /// Crop growth progress 0..=1 (advanced by `tick_crops`).
    pub growth: f32,
    // --- Stock crop-plot state (APrimalStructureItemContainer_CropPlot) ---
    /// `PlantedCrop` seed item class leaf; `None` = nothing planted.
    pub planted_seed: Option<String>,
    /// `CurrentCropPhase` (`ESeedCropPhase`): 0 Seed, 1 Sapling, 2 Growing, 3 Fruiting.
    pub crop_phase: u8,
    /// `CropPhaseFertilizerCache`: fertilizer accumulated toward the next phase.
    pub crop_phase_cache: f32,
    /// `CropFruitFertilizerCache`: accumulated toward the next fruit.
    pub crop_fruit_cache: f32,
    /// `WaterAmount` (0..=`CropPlotTickParams::max_water_amount`).
    pub water_amount: f32,
    /// Fertilizer durability units available in the plot (`FertilizerAmount`).
    pub fertilizer_amount: f32,
    /// `FertilizerEffectivenessMultiplier` of the fertilizer item in the plot.
    pub fertilizer_effectiveness: f32,
    /// `NumGreenHouseStructures` overlapping the plot (0..=max).
    pub num_greenhouse: u32,
    /// Fruit items currently in the plot container (stock phase-3 count).
    pub fruit_count: u32,
}

impl WaterNode {
    pub fn new(kind: WaterNodeKind, location: Vec3) -> Self {
        Self { kind, location, links: Vec::new(), stored_water: 0.0, has_water: false, irrigated: false, inside_greenhouse: false, fertilizer_secs: 0.0, growth: 0.0, planted_seed: None, crop_phase: 0, crop_phase_cache: 0.0, crop_fruit_cache: 0.0, water_amount: 0.0, fertilizer_amount: 0.0, fertilizer_effectiveness: 1.0, num_greenhouse: 0, fruit_count: 0 }
    }
    pub fn is_source(&self) -> bool {
        self.kind == WaterNodeKind::Intake || (self.kind == WaterNodeKind::Reservoir && self.stored_water > 0.0)
    }
    /// Greenhouse growth multiplier: `lerp(1, MaxGreenHouseCropGrowthMultiplier,
    /// NumGreenHouseStructures / MaxGreenHouseStructures)` (`RefreshCrop`).
    pub fn greenhouse_multiplier(&self, params: &CropPlotTickParams) -> f32 {
        if self.num_greenhouse == 0 || params.max_greenhouse_structures <= 0 {
            return 1.0;
        }
        let frac = self.num_greenhouse as f32 / params.max_greenhouse_structures as f32;
        (1.0 - frac) * 1.0 + frac * params.max_greenhouse_growth_multiplier
    }
}

/// Per-seed-item crop facts (UPrimalItem crop props + `CropPhasesData`).
#[derive(Clone, Debug, PartialEq)]
pub struct CropSeedParams {
    /// `CropPhasesData[i].NextStageFertilizerCacheThreshold` per phase.
    pub phase_thresholds: Vec<f32>,
    pub growing_fertilizer_consumption_rate: f32,
    pub max_fruit_fertilizer_consumption_rate: f32,
    pub growing_water_consumption_rate: f32,
    pub max_fruit_water_consumption_rate: f32,
    pub max_fruits: i32,
    pub no_fertilizer_or_water_cache_reduction_rate: f32,
    /// Phase-3 `StageReachedItemsToGive` (class leaf, weight).
    pub fruit_items: Vec<(String, f32)>,
}

/// Per-plot-class crop facts + server ini multipliers for one refresh tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CropPlotTickParams {
    pub max_water_amount: f32,
    pub fertilizer_consumption_rate_multiplier: f32,
    pub max_greenhouse_structures: i32,
    pub max_greenhouse_growth_multiplier: f32,
    pub crop_max_fruits_multiplier: f32,
    pub gain_water_rate: f32,
    /// `AShooterGameMode::CropGrowthSpeedMultiplier` (+0x0e78).
    pub crop_growth_speed_multiplier: f32,
    /// `AShooterGameMode::CropDecaySpeedMultiplier` (+0x0e84).
    pub crop_decay_speed_multiplier: f32,
}

impl Default for CropPlotTickParams {
    /// `APrimalStructureItemContainer_CropPlot` C++ ctor defaults.
    fn default() -> Self {
        Self {
            max_water_amount: 500.0,
            fertilizer_consumption_rate_multiplier: 0.25,
            max_greenhouse_structures: 20,
            max_greenhouse_growth_multiplier: 4.0,
            crop_max_fruits_multiplier: 1.0,
            gain_water_rate: 0.1,
            crop_growth_speed_multiplier: 1.0,
            crop_decay_speed_multiplier: 1.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum CropEvent {
    Planted { structure_id: StructureId, seed: String },
    PhaseChanged { structure_id: StructureId, phase: u8 },
    Removed { structure_id: StructureId },
    FruitSpawned { structure_id: StructureId, item: String },
}
#[derive(Clone, Debug, Default)]
pub struct WaterNetwork {
    pub nodes: HashMap<StructureId, WaterNode>,
}

/// Crop growth-speed multiplier: greenhouse (irrigated, under glass) = `300%`;
/// irrigated = `100%`; dry = `25%` (stunted).
pub fn growth_speed_multiplier(irrigated: bool, inside_greenhouse: bool) -> f32 {
    match (irrigated, inside_greenhouse) {
        (true, true) => 3.0,
        (true, false) => 1.0,
        (false, _) => 0.25,
    }
}

impl WaterNetwork {
    pub fn link(&mut self, a: StructureId, b: StructureId) {
        if let Some(n) = self.nodes.get_mut(&a) && !n.links.contains(&b) { n.links.push(b); }
        if let Some(n) = self.nodes.get_mut(&b) && !n.links.contains(&a) { n.links.push(a); }
    }

    /// BFS from sources through pipes/taps (`ParseGraphForWater`/`CheckForWater`).
    /// Returns ids with water.
    pub fn refresh_water(&mut self) -> HashSet<StructureId> {
        for n in self.nodes.values_mut() { n.has_water = false; n.irrigated = false; }
        let mut queue: VecDeque<StructureId> = VecDeque::new();
        let mut seen = HashSet::new();
        for (id, n) in &self.nodes {
            if n.is_source() { seen.insert(*id); queue.push_back(*id); }
        }
        while let Some(cur) = queue.pop_front() {
            if let Some(n) = self.nodes.get_mut(&cur) { n.has_water = true; }
            let neighbours = self.nodes.get(&cur).map(|n| n.links.clone()).unwrap_or_default();
            for nb in neighbours {
                if seen.insert(nb) { queue.push_back(nb); }
            }
        }
        for n in self.nodes.values_mut() {
            if n.kind == WaterNodeKind::CropPlot && n.has_water { n.irrigated = true; }
        }
        seen
    }

    /// Stock `RefreshCrop` crop branch (@1409d12f0) for every planted plot:
    /// - unwatered/unfertilized: fruit cache clears, phase cache decays at
    ///   `NoFertilizerOrWaterCacheReductionRate * dt17 * CropDecay / greenhouse`;
    ///   phase regresses when the cache falls to the previous threshold and
    ///   the crop is removed at cache <= 0;
    /// - growing (phase < 3): consume fertilizer/water, cache gains
    ///   `consumed * effectiveness * CropGrowth * greenhouse`;
    /// - fruiting (phase 3): at max fruits keep draining fruit cache;
    ///   otherwise accumulate into the fruit cache and spawn one fruit per
    ///   `threshold[3]` banked. The caller syncs `planted_seed`,
    ///   `fertilizer_amount`, `fruit_count` and `num_greenhouse` from the
    ///   plot's container inventory before/after the tick.
    ///
    /// `seed_for` resolves the planted seed class to its CDO crop facts;
    /// `pick_fruit` chooses the weighted fruit item for a spawn.
    pub fn tick_crops_stock<F, G>(
        &mut self,
        dt_secs: f32,
        params: &CropPlotTickParams,
        seed_for: &F,
        pick_fruit: &mut G,
    ) -> Vec<CropEvent>
    where
        F: Fn(&str) -> Option<CropSeedParams>,
        G: FnMut(&[(String, f32)]) -> Option<String>,
    {
        let mut events = Vec::new();
        // Stock scales the refresh delta by 1.67 (`fVar20 = param_1 * 1.67`).
        let dt17 = dt_secs * 1.67;
        for (id, n) in self.nodes.iter_mut() {
            if n.kind != WaterNodeKind::CropPlot { continue; }
            let sid = *id;
            // Legacy fields stay in step for older readouts.
            if n.irrigated && n.fertilizer_secs > 0.0 {
                n.fertilizer_secs = (n.fertilizer_secs - dt_secs).max(0.0);
            }
            let Some(seed_class) = n.planted_seed.clone() else { continue };
            let Some(seed) = seed_for(&seed_class) else { continue };
            let greenhouse = n.greenhouse_multiplier(params);
            let fertilized = n.fertilizer_amount > 0.0;
            if n.water_amount <= 0.0 || !fertilized {
                n.crop_fruit_cache = 0.0;
                n.crop_phase_cache -= seed.no_fertilizer_or_water_cache_reduction_rate
                    * dt17
                    * params.crop_decay_speed_multiplier
                    / greenhouse;
                if n.crop_phase_cache > 0.0 {
                    if n.crop_phase > 0 {
                        let prev = seed.phase_thresholds.get((n.crop_phase - 1) as usize).copied().unwrap_or(0.0);
                        if n.crop_phase_cache <= prev {
                            n.crop_phase -= 1;
                            events.push(CropEvent::PhaseChanged { structure_id: sid, phase: n.crop_phase });
                        }
                    }
                } else {
                    n.planted_seed = None;
                    n.crop_phase = 0;
                    n.crop_phase_cache = 0.0;
                    events.push(CropEvent::Removed { structure_id: sid });
                }
                continue;
            }
            if n.crop_phase < 3 {
                let consumed = (seed.growing_fertilizer_consumption_rate * dt17).min(n.fertilizer_amount);
                n.crop_phase_cache += consumed
                    * n.fertilizer_effectiveness
                    * params.crop_growth_speed_multiplier
                    * greenhouse;
                // Remainder consumption pays the plot consumption multiplier.
                let drained = if consumed < n.fertilizer_amount {
                    consumed
                } else {
                    consumed * params.fertilizer_consumption_rate_multiplier
                };
                n.fertilizer_amount = (n.fertilizer_amount - drained).max(0.0);
                n.water_amount = (n.water_amount - seed.growing_water_consumption_rate * dt17).max(0.0);
                let threshold = seed.phase_thresholds.get(n.crop_phase as usize).copied().unwrap_or(f32::INFINITY);
                if threshold < n.crop_phase_cache {
                    n.crop_phase += 1;
                    if n.crop_phase == 3 {
                        let prev = seed.phase_thresholds.get(2).copied().unwrap_or(0.0);
                        n.crop_fruit_cache = n.crop_phase_cache - prev;
                    }
                    events.push(CropEvent::PhaseChanged { structure_id: sid, phase: n.crop_phase });
                }
            } else {
                let max_fruits = (seed.max_fruits as f32 * params.crop_max_fruits_multiplier) as i32;
                if n.fruit_count as i32 >= max_fruits {
                    // Full: keep draining the fruit cache and water.
                    let need = seed.max_fruit_fertilizer_consumption_rate * dt17
                        / n.fertilizer_effectiveness.max(0.0001);
                    let from_cache = need.min(n.crop_fruit_cache);
                    n.crop_fruit_cache -= from_cache;
                    let rest = need - from_cache;
                    let drained = if rest < n.fertilizer_amount {
                        rest
                    } else {
                        rest * params.fertilizer_consumption_rate_multiplier
                    };
                    n.fertilizer_amount = (n.fertilizer_amount - drained).max(0.0);
                    n.water_amount = (n.water_amount - seed.max_fruit_water_consumption_rate * dt17).max(0.0);
                } else {
                    let consumed = (seed.growing_fertilizer_consumption_rate * dt17).min(n.fertilizer_amount);
                    n.crop_fruit_cache += consumed * n.fertilizer_effectiveness * greenhouse;
                    let drained = if consumed < n.fertilizer_amount {
                        consumed
                    } else {
                        consumed * params.fertilizer_consumption_rate_multiplier
                    };
                    n.fertilizer_amount = (n.fertilizer_amount - drained).max(0.0);
                    n.water_amount = (n.water_amount - seed.growing_water_consumption_rate * dt17).max(0.0);
                    let fruit_threshold = seed.phase_thresholds.get(3).copied().unwrap_or(f32::INFINITY);
                    while n.crop_fruit_cache > fruit_threshold && (n.fruit_count as i32) < max_fruits {
                        if let Some(item) = pick_fruit(&seed.fruit_items) {
                            n.fruit_count += 1;
                            events.push(CropEvent::FruitSpawned { structure_id: sid, item });
                        }
                        n.crop_fruit_cache -= fruit_threshold;
                    }
                }
            }
            n.growth = (n.crop_phase as f32) / 3.0;
        }
        events
    }

    /// Legacy linear growth tick kept for older callers/tests; stock plots use
    /// [`Self::tick_crops_stock`].
    pub fn tick_crops(&mut self, dt_secs: f32, base_growth_secs: f32) {
        if base_growth_secs <= 0.0 { return; }
        for n in self.nodes.values_mut() {
            if n.kind != WaterNodeKind::CropPlot { continue; }
            if n.irrigated && n.fertilizer_secs > 0.0 {
                n.fertilizer_secs = (n.fertilizer_secs - dt_secs).max(0.0);
            }
            let mult = growth_speed_multiplier(n.irrigated, n.inside_greenhouse);
            n.growth = (n.growth + mult * dt_secs / base_growth_secs).min(1.0);
        }
    }

}

// ---------------------------------------------------------------------------
// Turrets: auto / heavy / tek
// ---------------------------------------------------------------------------

/// Max turrets (per tribe area) within the copy/placement radius.
pub const MAX_TURRETS_IN_RADIUS: usize = 100;
pub const TURRET_LIMIT_RADIUS_CM: f32 = 10_000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurretKind {
    Auto,
    Heavy,
    Tek,
}

impl TurretKind {
    /// Ammo consumed per shot: Auto `1`, Heavy `4`, Tek `1` element shard.
    pub const fn ammo_per_shot(self) -> i32 {
        match self { Self::Auto | Self::Tek => 1, Self::Heavy => 4 }
    }
    pub const fn fire_cooldown_secs(self) -> f32 {
        match self { Self::Auto => 0.15, Self::Heavy => 0.6, Self::Tek => 0.25 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurretRange {
    Low,
    Medium,
    High,
}

impl TurretRange {
    pub const fn radius_cm(self) -> f32 {
        match self { Self::Low => 2100.0, Self::Medium => 4200.0, Self::High => 6300.0 }
    }
    /// Warning delay before firing at a newly-acquired target: `0/2/4 s`.
    pub const fn warning_secs(self) -> f32 {
        match self { Self::Low => 0.0, Self::Medium => 2.0, Self::High => 4.0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurretTargeting {
    All,
    PlayersAndTamed,
    PlayersOnly,
    PlayersAndMounted,
    WildOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetCategory {
    PlayerOnFoot,
    PlayerMounted,
    WildDino,
    TamedDino,
}

#[derive(Clone, Copy, Debug)]
pub struct TurretTarget {
    pub id: u64,
    pub category: TargetCategory,
    pub team: TribeId,
    pub location: Vec3,
    has_line_of_sight: bool,
}

impl TurretTarget {
    pub fn new(id: u64, category: TargetCategory, team: TribeId, location: Vec3, has_line_of_sight: bool) -> Self {
        Self { id, category, team, location, has_line_of_sight }
    }
}

/// Whether the targeting mode may engage `target` (same-team entities are never engaged).
pub fn targeting_matches(mode: TurretTargeting, target: &TurretTarget, turret_team: TribeId) -> bool {
    if turret_team != 0 && target.team == turret_team {
        return false;
    }
    match mode {
        TurretTargeting::All => true,
        TurretTargeting::PlayersAndTamed => matches!(target.category, TargetCategory::PlayerOnFoot | TargetCategory::PlayerMounted | TargetCategory::TamedDino),
        TurretTargeting::PlayersOnly => matches!(target.category, TargetCategory::PlayerOnFoot | TargetCategory::PlayerMounted),
        TurretTargeting::PlayersAndMounted => target.category == TargetCategory::PlayerMounted,
        TurretTargeting::WildOnly => target.category == TargetCategory::WildDino,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FireDecision {
    Fired { ammo_spent: i32 },
    Warning { remaining_secs: f32 },
    NoAmmo,
    Cooldown { remaining_secs: f32 },
    Inactive,
    Unpowered,
    NoTargetInRange,
    TargetFilteredOut,
    NoLineOfSight,
}

#[derive(Clone, Debug)]
pub struct Turret {
    pub kind: TurretKind,
    pub range: TurretRange,
    pub targeting: TurretTargeting,
    pub location: Vec3,
    pub team: TribeId,
    pub active: bool,
    pub powered: bool,
    pub ammo: i32,
    pub cooldown_remaining: f32,
    pub warning_remaining: f32,
    pub current_target: Option<u64>,
}

impl Turret {
    pub fn new(kind: TurretKind, location: Vec3, team: TribeId) -> Self {
        Self {
            kind,
            range: TurretRange::Medium,
            targeting: TurretTargeting::All,
            location,
            team,
            active: true,
            powered: true,
            ammo: 0,
            cooldown_remaining: 0.0,
            warning_remaining: 0.0,
            current_target: None,
        }
    }

    /// One stock `Tick`: acquire nearest matching target in range with LOS
    /// (`FindTarget`/`IsValidToFire`), honour warning delay, consume ammo, fire.
    pub fn tick(&mut self, dt_secs: f32, targets: &[TurretTarget]) -> FireDecision {
        if !self.active { return FireDecision::Inactive; }
        if (self.kind == TurretKind::Auto || self.kind == TurretKind::Heavy) && !self.powered {
            return FireDecision::Unpowered;
        }
        if self.cooldown_remaining > 0.0 {
            self.cooldown_remaining = (self.cooldown_remaining - dt_secs).max(0.0);
            if self.cooldown_remaining > 0.0 {
                return FireDecision::Cooldown { remaining_secs: self.cooldown_remaining };
            }
        }
        let radius_sq = self.range.radius_cm().powi(2);
        let mut any_in_range = false;
        let mut best: Option<&TurretTarget> = None;
        let mut best_d2 = f32::MAX;
        for t in targets {
            let d2 = t.location.dist_sq(self.location);
            if d2 > radius_sq { continue; }
            any_in_range = true;
            if !targeting_matches(self.targeting, t, self.team) { continue; }
            if d2 < best_d2 { best_d2 = d2; best = Some(t); }
        }
        if !any_in_range { self.current_target = None; self.warning_remaining = 0.0; return FireDecision::NoTargetInRange; }
        let Some(target) = best else { return FireDecision::TargetFilteredOut };
        if !target.has_line_of_sight { return FireDecision::NoLineOfSight; }
        if self.current_target != Some(target.id) {
            self.current_target = Some(target.id);
            self.warning_remaining = self.range.warning_secs();
        }
        if self.warning_remaining > 0.0 {
            self.warning_remaining = (self.warning_remaining - dt_secs).max(0.0);
            if self.warning_remaining > 0.0 {
                return FireDecision::Warning { remaining_secs: self.warning_remaining };
            }
        }
        let cost = self.kind.ammo_per_shot();
        if self.ammo < cost { return FireDecision::NoAmmo; }
        self.ammo -= cost;
        self.cooldown_remaining = self.kind.fire_cooldown_secs();
        FireDecision::Fired { ammo_spent: cost }
    }
}

/// `100`-turret limit within `10,000 cm`: placement allowed only while fewer than
/// 100 existing turrets are within radius of `loc`.
pub fn turret_limit_allows(existing_locations: &[Vec3], loc: Vec3) -> bool {
    let r_sq = TURRET_LIMIT_RADIUS_CM * TURRET_LIMIT_RADIUS_CM;
    existing_locations.iter().filter(|p| p.dist_sq(loc) <= r_sq).count() < MAX_TURRETS_IN_RADIUS
}

// ---------------------------------------------------------------------------
// Beds, sleeping bags, fast travel
// ---------------------------------------------------------------------------

/// Simple-bed respawn cooldown (seconds): cooked CDO `UseCooldownTime` on
/// `SimpleBed.uasset` (`APrimalStructureBed` ctor defaults in
/// `ShooterGameServer.exe` leave it to the BP; radius default `5000.0`).
pub const BED_COOLDOWN_SECS: f64 = 300.0;
/// Sleeping-bag `UseCooldownTime` (cooked `SleepingBag.uasset` CDO) and the
/// `UseCooldownRadius` carried over from the `APrimalStructureBed` ctor
/// (`5000.0`): on use in PvP, every other bed linked to the same player within
/// the radius inherits the same `NextAllowedUseTime` (`SpawnedPlayerFor`).
pub const SLEEPING_BAG_COOLDOWN_SECS: f64 = 180.0;
pub const BED_USE_COOLDOWN_RADIUS_CM: f32 = 5000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BedKind {
    SleepingBag,
    SimpleBed,
    BunkBed,
}

#[derive(Clone, Debug)]
pub struct Bed {
    pub kind: BedKind,
    pub team: TribeId,
    pub owner: PlayerId,
    pub name: String,
    pub last_used_at: Option<f64>,
    /// Stock `NextAllowedUseTime` (per-bed, `APrimalStructureBed+0xfe8`):
    /// cooldown is stamped on the bed at `SpawnedPlayerFor`, not per player.
    pub next_allowed_use_time: f64,
    pub obstructed: bool,
    pub consumed: bool,
}

impl Bed {
    pub fn new(kind: BedKind, team: TribeId, owner: PlayerId) -> Self {
        Self {
            kind,
            team,
            owner,
            name: String::new(),
            last_used_at: None,
            next_allowed_use_time: 0.0,
            obstructed: false,
            consumed: false,
        }
    }
    /// Cooked CDO `UseCooldownTime` per bed family (SimpleBed 300, SleepingBag 180).
    pub const fn cooldown_secs(&self) -> f64 {
        match self.kind {
            BedKind::SleepingBag => SLEEPING_BAG_COOLDOWN_SECS,
            _ => BED_COOLDOWN_SECS,
        }
    }
    /// Stock `bDestroyAfterRespawnUse`: true only on the sleeping-bag CDO;
    /// `PlacedStructure` stamps `LinkedPlayerID` = placer for those beds.
    pub const fn destroy_after_use(&self) -> bool {
        matches!(self.kind, BedKind::SleepingBag)
    }
    pub fn off_cooldown(&self, now: f64) -> bool {
        now >= self.next_allowed_use_time
    }
    /// Whole `APrimalStructureBed::AllowSpawnForPlayer` initial+permission gates
    /// (minus the platform-saddle/enemy-radius and world-geometry obstruction
    /// traces, which need live collision the snapshot does not carry):
    /// `IsOfTribe(playerTeam)` must hold, `!bDestroyAfterRespawnUse || player ==
    /// LinkedPlayerID`, `now > NextAllowedUseTime`, then owner / solo-team /
    /// same-tribe permission. Destroy-after-use beds are owner-only.
    pub fn can_spawn_for(&self, player_id: PlayerId, player_team: TribeId, now: f64) -> bool {
        if self.consumed || self.obstructed || !self.off_cooldown(now) {
            return false;
        }
        if self.destroy_after_use() {
            return self.owner == player_id;
        }
        self.owner == player_id || (player_team != 0 && player_team == self.team)
    }
    /// `SpawnedPlayerFor_Implementation` use stamp: sets the per-bed
    /// `NextAllowedUseTime = now + UseCooldownTime`; a destroy-after-use bed
    /// (sleeping bag) is consumed by the use.
    pub fn mark_used(&mut self, now: f64) {
        self.last_used_at = Some(now);
        self.next_allowed_use_time = now + self.cooldown_secs();
        if self.destroy_after_use() { self.consumed = true; }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FastTravelOutcome {
    /// Player inventory dropped at the origin bed (stock behaviour).
    pub dropped_at_origin: Vec<String>,
    pub arrived_bed_name: String,
}

/// Fast-travel from `from` to `to` (`AllowSpawnForDownloadedPlayer`): both beds must allow
/// the player; the player's whole inventory is left at the origin bed.
pub fn fast_travel(
    from: &mut Bed,
    to: &mut Bed,
    player_id: PlayerId,
    player_team: TribeId,
    inventory: &[String],
    now: f64,
) -> Result<FastTravelOutcome, &'static str> {
    if !from.can_spawn_for(player_id, player_team, now) {
        return Err("origin bed unavailable");
    }
    if !to.can_spawn_for(player_id, player_team, now) {
        return Err("destination bed unavailable");
    }
    let outcome = FastTravelOutcome { dropped_at_origin: inventory.to_vec(), arrived_bed_name: to.name.clone() };
    from.mark_used(now);
    to.mark_used(now);
    Ok(outcome)
}
