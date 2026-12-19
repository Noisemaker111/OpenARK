//! ARK Dino AI Controller state machine (`APrimalDinoAIController`), Stasis/Unstasis wake
//! manager (`FUnstasisRangeCheck::DoTask` `0x142761930`, `AWorldSettings::ShouldStasis`
//! `0x1427616c0`, `AShooterCharacter::IsValidUnStasisCaster` `0x140b2cc80`), and deterministic
//! multi-dino world simulator.

use std::collections::HashMap;

use crate::bt::{
    BehaviorTreeAsset, BehaviorTreeRunner, Blackboard, BlackboardNotifyObserver, BlackboardOp,
    BtContext, BtNode, BtNodeId, BtStatus, CompositeChild, CompositeKind, CompositeNode,
    DecoratorKind, DecoratorNode, FlowAbortMode, TaskKind, TaskNode,
};
use crate::math::{DetRng, Vec3};
use crate::navmesh::{NavMesh, NavQuery, QueryFilter};
use crate::perception::{
    ActorId, PerceivableActor, PerceptionConfig, PerceptionState, TargetingTeam,
};

/// Stock ASE unstasis box half-size and base for custom range checks.
pub const DEFAULT_UNSTASIS_RADIUS_CM: f32 = 24_000.0;
/// Stock ASE awake hysteresis multiplier on squared distance (`5.76e+08 * 1.1`).
pub const DEFAULT_RESTASIS_DIST_SQ_MULTIPLIER: f32 = 1.1;
/// Stock ASE re-stasis radius (`sqrt(5.76e+08 * 1.1)` = `25,171.412` cm).
pub const DEFAULT_RESTASIS_RADIUS_CM: f32 = 25_171.412;
/// `AShooterCharacter::IsValidUnStasisCaster` (`0x140b2cc80`) controller grace period on dedicated
/// servers (`IsActorTickAllowed() == 1` -> `15.0 s`, otherwise `1.0 s`).
pub const DEDICATED_CONTROLLER_GRACE_S: f64 = 15.0;
/// Default `FollowStoppingDistance` from `APrimalDinoAIController` constructor (`0x14058e310`).
pub const DEFAULT_FOLLOW_STOPPING_DISTANCE_CM: f32 = 250.0;
/// Default `NaturalTargetingRange` from `APrimalDinoAIController` constructor (`0x14058e310`).
pub const DEFAULT_NATURAL_TARGETING_RANGE_CM: f32 = 3000.0;
/// Default `TamedTargetingRange` from `APrimalDinoAIController` constructor (`0x14058e310`).
pub const DEFAULT_TAMED_TARGETING_RANGE_CM: f32 = 3000.0;
/// Default `TamedMaxFollowDistance` from `APrimalDinoAIController` constructor (`0x14058e310`).
pub const DEFAULT_TAMED_MAX_FOLLOW_DISTANCE_CM: f32 = 100_000.0;
/// Default `AttackDestinationOffset` from `APrimalDinoAIController` constructor (`0x14058e310`).
pub const DEFAULT_ATTACK_DESTINATION_OFFSET_CM: f32 = 140.0;
/// Default `WanderFixedDistanceAmount` from `APrimalDinoAIController` constructor (`0x14058e310`).
pub const DEFAULT_WANDER_FIXED_DISTANCE_CM: f32 = 250.0;
/// Default `WanderRandomDistanceAmount` from `APrimalDinoAIController` constructor (`0x14058e310`).
pub const DEFAULT_WANDER_RANDOM_DISTANCE_CM: f32 = 300.0;
/// `APrimalDinoAIController::UpdateAggro` (`0x1405b37a0`) decay tick cadence (seconds).
pub const AGGRO_UPDATE_INTERVAL_S: f64 = 0.25;
/// `APrimalDinoCharacter::ProcessOrderMoveTo` (`0x1406e6960`) `FindTarget` suppression window.
pub const MOVE_TO_FIND_TARGET_SUPPRESS_S: f64 = 8.0;
/// `APrimalDinoCharacter::ProcessOrderAttackTarget` (`0x1406e7380`) enemy-tribe focus window.
pub const FORCED_ATTACK_ENEMY_TEAM_DURATION_S: f64 = 5.0;
/// `UCharacterMovementComponent` wild dino stuck threshold (`BadFloorPenetrationCount > 10`).
pub const MAX_BAD_FLOOR_PENETRATION_COUNT: u32 = 10;
/// Default depth below the water surface for strict-water habitats (`surface_z - min_depth_cm`
/// is the maximum Z a water dino may occupy).
pub const DEFAULT_WATER_MIN_DEPTH_CM: f32 = 50.0;
/// Default minimum flight altitude (absolute Z) for flyer habitats.
pub const DEFAULT_FLYER_MIN_ALT_CM: f32 = 200.0;
/// Default maximum flight altitude (absolute Z) for flyer habitats.
pub const DEFAULT_FLYER_MAX_ALT_CM: f32 = 5000.0;

/// Stock `FollowDistanceMultipliers` table dumped from `ShooterGameServer.exe` (`0x1448D7248`,
/// indexed by `FollowDistancePreset`: `[Medium, High, Highest, Low, Lowest]`).
pub const FOLLOW_DISTANCE_MULTIPLIERS: [f32; 5] = [1.0, 2.0, 3.5, 0.6, 0.25];
/// Stock `NewFollowDistanceOffsets` table dumped from `ShooterGameServer.exe` (`0x1448D7260`,
/// indexed by `FollowDistancePreset`: `[Medium, High, Highest, Low, Lowest]`).
pub const FOLLOW_DISTANCE_OFFSETS_CM: [f32; 5] = [0.0, 350.0, 900.0, -25.0, -100.0];
/// Stock `TamedAITargetingRangeMultipliers` from `APrimalDinoAIController` constructor
/// (`0x14058e310`, indexed by `TamedTargetingRangePreset`: `[High, Medium, Low, Highest]`).
pub const TAMED_TARGETING_RANGE_MULTIPLIERS: [f32; 4] = [1.0, 0.67, 0.25, 1.67];

/// Tamed dino follow-distance preset (`APrimalDinoCharacter::GetAIFollowStoppingDistanceMultiplier`
/// `0x1406d1ae0` & `GetAIFollowStoppingDistanceOffset` `0x1406d1b00`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FollowDistancePreset {
    #[default]
    Medium = 0,
    High = 1,
    Highest = 2,
    Low = 3,
    Lowest = 4,
}

impl FollowDistancePreset {
    #[inline]
    pub const fn multiplier(self) -> f32 {
        FOLLOW_DISTANCE_MULTIPLIERS[self as usize]
    }

    #[inline]
    pub const fn offset_cm(self) -> f32 {
        FOLLOW_DISTANCE_OFFSETS_CM[self as usize]
    }

    /// Stock `CycleFollowDistance` progression: `0 -> 1 -> 2 -> 3 -> 4 -> 0`.
    #[inline]
    pub const fn cycle_next(self) -> Self {
        match self {
            Self::Medium => Self::High,
            Self::High => Self::Highest,
            Self::Highest => Self::Low,
            Self::Low => Self::Lowest,
            Self::Lowest => Self::Medium,
        }
    }

    /// Computes effective follow stopping distance for a species' `base_follow_stopping_distance_cm`.
    #[inline]
    pub fn effective_stopping_distance(self, base_cm: f32) -> f32 {
        (base_cm * self.multiplier() + self.offset_cm()).max(50.0)
    }
}

/// Tamed dino targeting-range preset (`APrimalDinoAIController::TamedAITargetingRangeMultipliers`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum TamedTargetingRangePreset {
    #[default]
    High = 0,
    Medium = 1,
    Low = 2,
    Highest = 3,
}

impl TamedTargetingRangePreset {
    #[inline]
    pub const fn multiplier(self) -> f32 {
        TAMED_TARGETING_RANGE_MULTIPLIERS[self as usize]
    }
}

/// Primary locomotion habitat for targeting water/land/flyer rules (`GetTargetingDesire` `0x1405aabd0`).
///
/// `Water` is a strict habitat boundary: every movement step (wander, chase, flee, follow)
/// clamps `pos.z <= surface_z - min_depth_cm`, and targets above `surface_z` can never be
/// acquired (a water carnivore must break off when prey climbs onto the beach).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum DinoHabitat {
    #[default]
    Land,
    Water {
        surface_z: f32,
        min_depth_cm: f32,
    },
    /// Legacy unbounded aquatic habitat (pre-habitat-clamp): behaviour is governed only by
    /// `die_if_left_water` / `natural_max_depth_z`, with no surface ceiling. Prefer `Water`.
    Aquatic,
    Amphibious,
    Flyer {
        min_alt_cm: f32,
        max_alt_cm: f32,
    },
}

impl DinoHabitat {
    #[inline]
    pub const fn is_land(self) -> bool {
        matches!(self, Self::Land)
    }

    #[inline]
    pub const fn is_water(self) -> bool {
        matches!(self, Self::Water { .. } | Self::Aquatic)
    }

    #[inline]
    pub const fn is_flyer(self) -> bool {
        matches!(self, Self::Flyer { .. })
    }

    /// Water surface Z for strict `Water` habitats (`None` for legacy `Aquatic` and dry habitats).
    #[inline]
    pub const fn water_surface_z(self) -> Option<f32> {
        match self {
            Self::Water { surface_z, .. } => Some(surface_z),
            _ => None,
        }
    }

    /// Maximum Z a strict-water dino may occupy (`surface_z - min_depth_cm`).
    #[inline]
    pub const fn water_max_z(self) -> Option<f32> {
        match self {
            Self::Water { surface_z, min_depth_cm } => Some(surface_z - min_depth_cm),
            _ => None,
        }
    }

    /// Projects `pos` into this habitat: water positions are pushed down to the ceiling
    /// `surface_z - min_depth_cm`; flyer positions are clamped into `[min_alt_cm, max_alt_cm]`
    /// (when `max_alt_cm < min_alt_cm` only the floor is enforced). Land/amphibious/legacy
    /// aquatic positions are unchanged. Applied to spawns, destinations, waypoints, and steps.
    pub fn clamp_position(self, pos: Vec3) -> Vec3 {
        match self {
            Self::Water { surface_z, min_depth_cm } => {
                Vec3::new(pos.x, pos.y, pos.z.min(surface_z - min_depth_cm))
            }
            Self::Flyer { min_alt_cm, max_alt_cm } => {
                let z = if max_alt_cm >= min_alt_cm {
                    pos.z.clamp(min_alt_cm, max_alt_cm)
                } else {
                    pos.z.max(min_alt_cm)
                };
                Vec3::new(pos.x, pos.y, z)
            }
            Self::Land | Self::Aquatic | Self::Amphibious => pos,
        }
    }
}

/// Optional circular home-zone leash (`APawn::IsMovementTethered` `0x14261c670`,
/// `APawn::IsWithinTether` `0x14261c6f0`, `APawn::IsTargetWithinTether` `0x14261c9c0`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MovementTether {
    pub center: Vec3,
    pub radius_cm: f32,
}

impl MovementTether {
    #[inline]
    pub fn is_active(&self) -> bool {
        self.radius_cm > 0.0
    }

    /// `APawn::IsWithinTether` (`0x14261c6f0`): 2D distance from tether center within radius.
    #[inline]
    pub fn is_within(&self, pos: Vec3) -> bool {
        if !self.is_active() {
            return true;
        }
        pos.dist_2d(self.center) <= self.radius_cm
    }

    /// `APawn::IsTargetWithinTether` (`0x14261c9c0`): 2D distance within `radius_cm + margin_cm`.
    #[inline]
    pub fn is_target_within(&self, pos: Vec3, margin_cm: f32) -> bool {
        if !self.is_active() {
            return true;
        }
        pos.dist_2d(self.center) <= (self.radius_cm + margin_cm).max(0.0)
    }

    /// Clamps `point` horizontally inside the tether circle.
    #[inline]
    pub fn clamp_point(&self, point: Vec3) -> Vec3 {
        if !self.is_active() {
            return point;
        }
        let delta = Vec3::new(point.x - self.center.x, point.y - self.center.y, 0.0);
        let d = delta.length_2d();
        if d <= self.radius_cm || d <= 1e-4 {
            point
        } else {
            let scale = self.radius_cm / d;
            Vec3::new(self.center.x + delta.x * scale, self.center.y + delta.y * scale, point.z)
        }
    }
}

/// One entry in `APrimalDinoAIController::AggroEntries` (`FAggroEntry`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AggroEntry {
    pub attacker: ActorId,
    pub aggro_factor: f32,
    pub last_aggro_hit_time: f64,
}

/// Extended target metadata used by `GetTargetingDesire` (`0x1405aabd0`) for water/land/flyer/Z,
/// consciousness, PvE war, and wild-ignore checks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TargetCandidateInfo {
    pub actor: PerceivableActor,
    pub is_conscious: bool,
    pub is_flying: bool,
    pub is_submerged: bool,
    pub water_depth_cm: f32,
    pub unsubmerged_duration_s: f32,
    pub ignored_by_wild_dinos: bool,
    pub is_pve_non_war_tribe: bool,
    pub species_desire_override: Option<f32>,
}

impl TargetCandidateInfo {
    pub const fn from_perceivable(actor: PerceivableActor) -> Self {
        Self {
            actor,
            is_conscious: true,
            is_flying: false,
            is_submerged: false,
            water_depth_cm: 0.0,
            unsubmerged_duration_s: 0.0,
            ignored_by_wild_dinos: false,
            is_pve_non_war_tribe: false,
            species_desire_override: None,
        }
    }
}

/// Bump / obstacle contact descriptor for `APrimalDinoAIController::NotifyBump` (`0x1405bff50`)
/// and `MoveAroundBlockade` (`0x1405bc510`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlockadeBumpInfo {
    pub blocker_id: ActorId,
    pub blocker_pos: Vec3,
    pub blocker_vel: Vec3,
    pub blocker_width_cm: f32,
    pub blocker_is_character: bool,
}

/// Potential unstasis caster (`AWorldSettings::ShouldStasis` + `AShooterCharacter::IsValidUnStasisCaster`).
///
/// Mirrors the live-measured `WILD_AI_WAKE` truth table (`games/evolved/ark-server-abi/src/sim.rs`)
/// and decompiled `AShooterCharacter::IsValidUnStasisCaster` (`0x140b2cc80`): only a
/// `PlayerController` possessing a valid pawn (or within the controller grace window: `15.0 s` on
/// dedicated servers, `1.0 s` otherwise) wakes wild dinos.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UnstasisCaster {
    pub controller_id: Option<ActorId>,
    pub pawn_id: Option<ActorId>,
    pub pos: Vec3,
    pub possessed: bool,
    pub time_since_last_controller_s: f64,
}

impl UnstasisCaster {
    /// Constructs a valid player caster (`pc_pawn` mode in `WILD_AI_WAKE`).
    pub const fn player_with_pawn(controller_id: ActorId, pawn_id: ActorId, pos: Vec3) -> Self {
        Self {
            controller_id: Some(controller_id),
            pawn_id: Some(pawn_id),
            pos,
            possessed: true,
            time_since_last_controller_s: 0.0,
        }
    }

    /// Evaluates `AWorldSettings::ShouldStasis` (`0x1427616c0`) +
    /// `AShooterCharacter::IsValidUnStasisCaster` (`0x140b2cc80`).
    pub fn is_valid_unstasis_caster(&self, controller_grace_s: f64) -> bool {
        self.controller_id.is_some()
            && self.pawn_id.is_some()
            && (self.possessed || self.time_since_last_controller_s < controller_grace_s)
    }

    /// Evaluates `AShooterCharacter::IsValidUnStasisCaster` (`0x140b2cc80`) using the stock
    /// `IsActorTickAllowed()` grace threshold (`15.0 s` dedicated server, `1.0 s` otherwise).
    pub fn is_valid_unstasis_caster_for_server(&self, dedicated_tick_allowed: bool) -> bool {
        let grace = if dedicated_tick_allowed { DEDICATED_CONTROLLER_GRACE_S } else { 1.0 };
        self.is_valid_unstasis_caster(grace)
    }
}

/// Manages actor stasis / unstasis transitions around active player controllers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StasisManager {
    pub unstasis_radius_cm: f32,
    pub restasis_radius_cm: f32,
    pub controller_grace_s: f64,
}

impl Default for StasisManager {
    fn default() -> Self {
        Self {
            unstasis_radius_cm: DEFAULT_UNSTASIS_RADIUS_CM,
            restasis_radius_cm: DEFAULT_RESTASIS_RADIUS_CM,
            controller_grace_s: 1.0,
        }
    }
}

impl StasisManager {
    /// Dedicated-server `StasisManager` matching `AShooterCharacter::IsValidUnStasisCaster`
    /// (`0x140b2cc80`) with `15.0 s` controller grace period.
    pub const fn dedicated_server() -> Self {
        Self {
            unstasis_radius_cm: DEFAULT_UNSTASIS_RADIUS_CM,
            restasis_radius_cm: DEFAULT_RESTASIS_RADIUS_CM,
            controller_grace_s: DEDICATED_CONTROLLER_GRACE_S,
        }
    }

    /// Returns `true` if an actor at `actor_pos` should remain/enter stasis given `casters`.
    pub fn should_stasis(
        &self,
        actor_pos: Vec3,
        currently_stasised: bool,
        casters: &[UnstasisCaster],
    ) -> bool {
        self.should_stasis_with_multiplier(actor_pos, currently_stasised, 1.0, casters)
    }

    /// FUnstasisRangeCheck (142761930) queries an axis-aligned box. AActor
    /// (142476df0) maps 1 to 0, disabling the additional radial test. An
    /// in-box actor gets refreshed even when already awake. Outside that
    /// box, ShouldStasis (1427616c0) still has its radial hysteresis band.
    /// We have actor centres here. Component extents and custom spatial
    /// overrides are unavailable, so retain the scaled radius for custom ranges.
    pub fn should_stasis_with_multiplier(
        &self,
        actor_pos: Vec3,
        currently_stasised: bool,
        range_multiplier: f32,
        casters: &[UnstasisCaster],
    ) -> bool {
        let mult = if range_multiplier > 0.0 { range_multiplier } else { 1.0 };
        let radius = if currently_stasised {
            self.unstasis_radius_cm
        } else {
            self.restasis_radius_cm.max(self.unstasis_radius_cm)
        };
        let r2 = (mult * mult) * (radius * radius);
        for c in casters {
            if !c.is_valid_unstasis_caster(self.controller_grace_s) {
                continue;
            }
            let delta = actor_pos.sub(c.pos);
            if mult == 1.0 && delta.x.abs() <= self.unstasis_radius_cm
                && delta.y.abs() <= self.unstasis_radius_cm
                && delta.z.abs() <= self.unstasis_radius_cm
            {
                return false;
            }
            if delta.length_sq() < r2 {
                return false;
            }
        }
        true
    }
}

/// Wild dino temperament determining default reaction to players/threats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DinoTemperament {
    /// Legacy alias of [`DinoTemperament::Flee`] (kept behaviour-identical for existing callers).
    HerbivoreFlee,
    /// Flees on proximity/damage; never aggros on sight (e.g. Parasaur, Phiomia, Dodo).
    Flee,
    /// Legacy alias of [`DinoTemperament::Neutral`] (kept behaviour-identical for existing callers).
    HerbivoreDefensive,
    /// Never aggros on sight; only targets an attacker after taking damage (e.g. Trike, Stego,
    /// Bronto, and every unknown/modded species default).
    Neutral,
    /// Actively hunts hostile targets on sight within `natural_targeting_range_cm`
    /// (e.g. Raptor, Rex, Carno).
    Carnivore,
    /// Never acquires a hostile target on sight and never chases/attacks; wanders peacefully
    /// (e.g. Coelacanth, Sabertooth Salmon, Trilobite). Flees when damaged only if the config's
    /// `flee_on_damage` is set.
    Passive,
}

impl DinoTemperament {
    #[inline]
    pub const fn is_passive(self) -> bool {
        matches!(self, Self::Passive)
    }

    /// Whether this temperament proactively aggros on sight (wild, untamed).
    #[inline]
    pub const fn aggros_on_sight(self) -> bool {
        matches!(self, Self::Carnivore)
    }

    /// Defensive-neutral behaviour: no sight aggro, retaliates after damage/aggro.
    #[inline]
    pub const fn is_defensive_neutral(self) -> bool {
        matches!(self, Self::Neutral | Self::HerbivoreDefensive)
    }

    /// Flee-archetype temperaments (damage-triggered flee; `Passive` flee is config-gated).
    #[inline]
    pub const fn flees(self) -> bool {
        matches!(self, Self::Flee | Self::HerbivoreFlee)
    }
}

/// Tamed dino aggression stance (`TamedAggressionLevel` + `bPassiveFlee` in `TamedProcessOrder` `0x14062edc0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TamedStance {
    Passive,
    PassiveFlee,
    Neutral,
    AttackYourTarget,
    Aggressive,
}

impl TamedStance {
    /// Stock `APrimalDinoCharacter::TamedAggressionLevel` integer encoding:
    /// `0 = Passive/PassiveFlee`, `1 = Neutral`, `2 = Aggressive`, `3 = AttackYourTarget`.
    #[inline]
    pub const fn aggression_level(self) -> u8 {
        match self {
            Self::Passive | Self::PassiveFlee => 0,
            Self::Neutral => 1,
            Self::Aggressive => 2,
            Self::AttackYourTarget => 3,
        }
    }

    /// Stock `bPassiveFlee` flag (`TamedAggressionLevel == 0 && bPassiveFlee`).
    #[inline]
    pub const fn is_passive_flee(self) -> bool {
        matches!(self, Self::PassiveFlee)
    }

    #[inline]
    pub const fn from_aggression_level(level: u8, passive_flee: bool) -> Self {
        match level {
            0 if passive_flee => Self::PassiveFlee,
            0 => Self::Passive,
            1 => Self::Neutral,
            2 => Self::Aggressive,
            3 => Self::AttackYourTarget,
            _ => Self::Neutral,
        }
    }
}

/// Player whistle commands issued to a tamed dino (`TamedProcessOrder` `0x14062edc0`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WhistleCommand {
    Follow(ActorId),
    StopFollow,
    Stay,
    MoveTo(Vec3),
    AttackTarget(ActorId),
    SetStance(TamedStance),
    SetFollowDistance(f32),
    SetFollowDistancePreset(FollowDistancePreset),
    CycleFollowDistance,
    SetTargetingRangePreset(TamedTargetingRangePreset),
}

/// High-level observable state of a [`DinoAIController`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DinoAiState {
    Stasised,
    Unconscious,
    Taming,
    Idle,
    Wander,
    Flee,
    AggroPursue,
    Attack,
    Follow,
    MoveToOrder,
}

/// Configuration for one dino species/archetype (mirrors `APrimalDinoAIController` `0x14058e310` defaults).
#[derive(Clone, Debug, PartialEq)]
pub struct DinoAiConfig {
    pub temperament: DinoTemperament,
    /// `Passive` wild dinos flee when damaged only when this is set; they never retaliate.
    pub flee_on_damage: bool,
    /// Species identifier used for pack/neighbor call-for-help & `NumAlliesToAttack` matching.
    pub species_tag: u32,
    /// Additional species tags notified by `AddToAggro` (`AggroNotifyNeighborsClasses`).
    pub notify_neighbor_species: Vec<u32>,
    pub habitat: DinoHabitat,
    pub capsule_half_height_cm: f32,
    pub capsule_radius_cm: f32,
    pub max_health: f32,
    pub max_torpor: f32,
    pub torpor_drain_per_s: f32,
    pub can_be_torpid: bool,
    pub move_speed_cm_s: f32,
    pub sprint_multiplier: f32,
    pub attack_range_cm: f32,
    pub attack_destination_offset_cm: f32,
    pub attack_interval_s: f32,
    pub attack_damage: f32,
    pub wander_radius_cm: f32,
    pub wander_fixed_distance_cm: f32,
    pub wander_random_distance_cm: f32,
    pub wander_wait_s: f32,
    pub flee_distance_cm: f32,
    pub flee_time_limit_s: f32,
    /// Stock `ForcedFleeDuration` (`12.0 s` in `ShouldForceFlee` `0x1405c9d80`).
    pub forced_flee_duration_s: f32,
    /// Stock early-stop threshold during forced flee (`4.6 s` in `ShouldForceFlee` `0x1405c9d80`).
    pub min_forced_flee_before_early_stop_s: f32,
    pub disable_force_flee: bool,
    /// Health fraction (`0.0..1.0`) below which even carnivores flee (`ForceFleeUnderHealthPercentage`).
    pub force_flee_health_pct: f32,
    /// Torpor fraction (`0.0..1.0`) strictly above which wild dinos flee (`PercentageTorporForFleeing`).
    pub flee_torpor_pct: f32,
    /// Wild attack-interval timeout (`MinAttackIntervalForFleeing = 70.0 s`).
    pub min_attack_interval_for_fleeing_s: f32,
    /// Wild pack-courage ally minimum (`NumAlliesToAttack`; `0` disables).
    pub num_allies_to_attack: u32,
    /// Wild stuck-in-combat check interval (`MinLocChangeIntervalForFleeing = 5.0 s`).
    pub min_loc_change_interval_for_fleeing_s: f32,
    /// Wild stuck-in-combat minimum 2D displacement (`6.0 cm`).
    pub min_loc_change_dist_for_fleeing_cm: f32,
    pub follow_stopping_distance_cm: f32,
    pub tamed_max_follow_distance_cm: f32,
    pub natural_targeting_range_cm: f32,
    pub tamed_targeting_range_cm: f32,
    /// Wild walking dino upward Z targeting cap (`WildAboveDeltaZTargetingRange = 2000.0`).
    pub wild_above_delta_z_range_cm: f32,
    /// Wild walking dino downward Z targeting cap (`WildBelowDeltaZTargetingRange = 1250.0`).
    pub wild_below_delta_z_range_cm: f32,
    /// Land dino vs flying target delta-Z cap (`LandDinoMaxFlyerTargetDeltaZ = 200.0`).
    pub land_dino_max_flyer_target_delta_z_cm: f32,
    /// Strict aquatic dino flag (`bDieIfLeftWater` in `GetTargetingDesire`).
    pub die_if_left_water: bool,
    pub allow_unsubmerged_targets: bool,
    pub die_if_left_water_unsubmerged_timeout_s: f32,
    /// Wild deep-sea Z ceiling (`NaturalMaxDepthZ`).
    pub natural_max_depth_z: Option<f32>,
    pub only_target_conscious: bool,
    pub use_improved_aggro_falloff: bool,
    /// Stock `AggroEntries` parameters (`APrimalDinoAIController` `0x14058e310`).
    pub min_aggro_value: f32,
    pub aggro_to_add_upon_removing_target: f32,
    pub aggro_to_add_upon_acquiring_target: f32,
    pub aggro_factor_decrease_speed: f32,
    pub aggro_factor_decrease_grace_period_s: f64,
    pub aggro_factor_damage_pct_multiplier: f32,
    pub aggro_notify_neighbors_multiplier: f32,
    pub aggro_notify_neighbors_range_cm: f32,
    pub aggro_notify_neighbors_range_falloff: f32,
    pub mate_boost_aggro_notify_neighbors_multiplier: f32,
    pub damaged_force_aggro_interval_s: f64,
    /// Per-actor stasis range multiplier (`AActor::GetNetStasisAndRangeMultiplier` `0x142476df0`).
    pub net_stasis_range_multiplier: f32,
    pub perception: PerceptionConfig,
}

impl DinoAiConfig {
    pub fn carnivore_default() -> Self {
        Self {
            temperament: DinoTemperament::Carnivore,
            flee_on_damage: false,
            species_tag: 1,
            notify_neighbor_species: Vec::new(),
            habitat: DinoHabitat::Land,
            capsule_half_height_cm: 88.0,
            capsule_radius_cm: 50.0,
            max_health: 400.0,
            max_torpor: 200.0,
            torpor_drain_per_s: 2.0,
            can_be_torpid: true,
            move_speed_cm_s: 380.0,
            sprint_multiplier: 1.5,
            attack_range_cm: 220.0,
            attack_destination_offset_cm: DEFAULT_ATTACK_DESTINATION_OFFSET_CM,
            attack_interval_s: 1.0,
            attack_damage: 35.0,
            wander_radius_cm: 1200.0,
            wander_fixed_distance_cm: DEFAULT_WANDER_FIXED_DISTANCE_CM,
            wander_random_distance_cm: DEFAULT_WANDER_RANDOM_DISTANCE_CM,
            wander_wait_s: 2.0,
            flee_distance_cm: 1800.0,
            flee_time_limit_s: 8.0,
            forced_flee_duration_s: 12.0,
            min_forced_flee_before_early_stop_s: 4.6,
            disable_force_flee: false,
            force_flee_health_pct: 0.0,
            flee_torpor_pct: 0.75,
            min_attack_interval_for_fleeing_s: 70.0,
            num_allies_to_attack: 0,
            min_loc_change_interval_for_fleeing_s: 5.0,
            min_loc_change_dist_for_fleeing_cm: 6.0,
            follow_stopping_distance_cm: DEFAULT_FOLLOW_STOPPING_DISTANCE_CM,
            tamed_max_follow_distance_cm: DEFAULT_TAMED_MAX_FOLLOW_DISTANCE_CM,
            natural_targeting_range_cm: DEFAULT_NATURAL_TARGETING_RANGE_CM,
            tamed_targeting_range_cm: DEFAULT_TAMED_TARGETING_RANGE_CM,
            wild_above_delta_z_range_cm: 2000.0,
            wild_below_delta_z_range_cm: 1250.0,
            land_dino_max_flyer_target_delta_z_cm: 200.0,
            die_if_left_water: false,
            allow_unsubmerged_targets: false,
            die_if_left_water_unsubmerged_timeout_s: 1.5,
            natural_max_depth_z: None,
            only_target_conscious: true,
            use_improved_aggro_falloff: true,
            min_aggro_value: -1.0,
            aggro_to_add_upon_removing_target: -0.15,
            aggro_to_add_upon_acquiring_target: 0.17,
            aggro_factor_decrease_speed: 0.1,
            aggro_factor_decrease_grace_period_s: 9.0,
            aggro_factor_damage_pct_multiplier: 3.0,
            aggro_notify_neighbors_multiplier: 0.5,
            aggro_notify_neighbors_range_cm: 3500.0,
            aggro_notify_neighbors_range_falloff: 1.0,
            mate_boost_aggro_notify_neighbors_multiplier: 1.45,
            damaged_force_aggro_interval_s: 0.0,
            net_stasis_range_multiplier: 1.0,
            perception: PerceptionConfig::default(),
        }
    }

    pub fn herbivore_flee_default() -> Self {
        Self {
            temperament: DinoTemperament::Flee,
            flee_on_damage: true,
            species_tag: 2,
            max_health: 220.0,
            max_torpor: 150.0,
            torpor_drain_per_s: 1.8,
            move_speed_cm_s: 320.0,
            sprint_multiplier: 1.6,
            attack_range_cm: 160.0,
            attack_interval_s: 1.2,
            attack_damage: 12.0,
            wander_radius_cm: 1000.0,
            wander_wait_s: 2.5,
            flee_distance_cm: 2200.0,
            flee_time_limit_s: 10.0,
            force_flee_health_pct: 1.0,
            flee_torpor_pct: 0.5,
            ..Self::carnivore_default()
        }
    }

    /// Peaceful land creature: never aggros on sight; flees only when damaged (`flee_on_damage`).
    pub fn passive_land_default() -> Self {
        Self {
            temperament: DinoTemperament::Passive,
            flee_on_damage: true,
            force_flee_health_pct: 1.0,
            ..Self::herbivore_flee_default()
        }
    }

    /// Peaceful aquatic creature (Coelacanth, Sabertooth Salmon, Trilobite, ...): never targets
    /// players and stays strictly below `surface_z - min_depth_cm` in every movement mode.
    pub fn passive_water_default(surface_z: f32) -> Self {
        Self {
            temperament: DinoTemperament::Passive,
            flee_on_damage: true,
            habitat: DinoHabitat::Water { surface_z, min_depth_cm: DEFAULT_WATER_MIN_DEPTH_CM },
            die_if_left_water: true,
            force_flee_health_pct: 1.0,
            ..Self::herbivore_flee_default()
        }
    }

    /// Aquatic carnivore (Piranha, Megalodon, ...): hunts underwater prey but must break off
    /// at the surface instead of chasing onto land.
    pub fn carnivore_water_default(surface_z: f32) -> Self {
        Self {
            habitat: DinoHabitat::Water { surface_z, min_depth_cm: DEFAULT_WATER_MIN_DEPTH_CM },
            die_if_left_water: true,
            ..Self::carnivore_default()
        }
    }

    /// Defensive land creature (Trike, Stego, Bronto, ... and the unknown-species default):
    /// ignores everything until damaged, then retaliates against the attacker.
    pub fn neutral_land_default() -> Self {
        Self { temperament: DinoTemperament::Neutral, ..Self::carnivore_default() }
    }

    /// Non-hostile flyer bounded to `[min_alt_cm, max_alt_cm]` (passive, flees on damage).
    pub fn flyer_passive_default() -> Self {
        Self {
            temperament: DinoTemperament::Passive,
            flee_on_damage: true,
            habitat: DinoHabitat::Flyer {
                min_alt_cm: DEFAULT_FLYER_MIN_ALT_CM,
                max_alt_cm: DEFAULT_FLYER_MAX_ALT_CM,
            },
            force_flee_health_pct: 1.0,
            ..Self::herbivore_flee_default()
        }
    }

    /// Hostile flyer bounded to `[min_alt_cm, max_alt_cm]` (aggros on sight like a carnivore).
    pub fn flyer_carnivore_default() -> Self {
        Self {
            habitat: DinoHabitat::Flyer {
                min_alt_cm: DEFAULT_FLYER_MIN_ALT_CM,
                max_alt_cm: DEFAULT_FLYER_MAX_ALT_CM,
            },
            ..Self::carnivore_default()
        }
    }

    /// Fallback species classifier for known stock ARK class-name families.
    ///
    /// Matching is case-insensitive substring on `class_name` (e.g.
    /// `Coel_Character_BP_Ocean_C`). Groups are checked in an order that resolves substring
    /// collisions (`Salmon` before `Saber`, `Paracer` before `Para`, `Pachyrhino` before
    /// `Rhino`, `Mammoth` before `Moth`, `Ichthyornis` before `Ichthy`, `Megalania` before
    /// `Mega`). **Unknown classes default to `Neutral` land** — never `Carnivore` — so no
    /// unknown or modded passive creature ever turns into an unprovoked predator.
    pub fn for_species_class(class_name: &str, surface_z: f32) -> Self {
        let c = class_name.to_ascii_lowercase();
        let has = |token: &str| c.contains(token);
        let any = |tokens: &[&str]| tokens.iter().any(|t| c.contains(t));

        // Specific exceptions whose substrings would otherwise hit a wrong family.
        if has("ichthyornis") {
            return Self::flyer_passive_default();
        }
        if has("megalania") || has("paracer") || has("mammoth") {
            return Self::neutral_land_default();
        }

        // Aquatic passive: strictly underwater, never targets players.
        if any(&[
            "coel",
            "salmon",
            "trilobite",
            "ammonite",
            "ichthy",
            "dolphin",
            "basilo",
            "manta",
            "dunkle",
        ]) {
            return Self::passive_water_default(surface_z);
        }
        // Aquatic carnivore: hunts only below the surface.
        if any(&[
            "piranha",
            "megalodon",
            "mega",
            "mosa",
            "plesio",
            "cnidaria",
            "eel",
            "angler",
            "tusoteuthis",
            "electrophorus",
            "euryp",
        ]) {
            return Self::carnivore_water_default(surface_z);
        }
        // Flyers.
        if any(&["dimorph", "griffin", "wyvern"]) {
            return Self::flyer_carnivore_default();
        }
        if any(&[
            "ptero",
            "ptera",
            "argent",
            "quetz",
            "tapejara",
            "pela",
            "dragonfly",
            "moth",
            "snowowl",
        ]) {
            return Self::flyer_passive_default();
        }
        // Passive/flee land herbivores (before neutral: `Pachyrhino` contains `rhino`).
        if any(&[
            "dodo",
            "lystro",
            "parasaur",
            "para",
            "phiomia",
            "moschops",
            "jerboa",
            "ovis",
            "achatina",
            "dungbeetle",
            "mesopithecus",
            "pachyrhino",
            "gallimimus",
            "procoptodon",
            "pegomastax",
        ]) {
            return Self::herbivore_flee_default();
        }
        // Neutral land defenders.
        if any(&[
            "trike",
            "stego",
            "bronto",
            "sauropod",
            "ankylo",
            "doed",
            "turtle",
            "carbonemys",
            "beaver",
            "castoroides",
            "rhino",
            "equus",
            "iguanodon",
            "diplodocus",
            "therizino",
            "titanosaur",
        ]) {
            return Self::neutral_land_default();
        }
        // Land carnivores.
        if any(&[
            "raptor",
            "carno",
            "rex",
            "spino",
            "dilo",
            "allo",
            "giga",
            "carcha",
            "bary",
            "kaprosuchus",
            "sarco",
            "saber",
            "direwolf",
            "terrorbird",
            "troodon",
            "compy",
            "microraptor",
            "thyla",
            "yuty",
            "pulmonoscorpius",
            "scorpion",
            "spider",
            "arthro",
            "titanoboa",
            "boa",
            "purlovia",
        ]) {
            return Self::carnivore_default();
        }

        // Critical default: unknown/modded species are Neutral, never Carnivore.
        Self::neutral_land_default()
    }

    /// Projects `pos` into this config's habitat (see [`DinoHabitat::clamp_position`]).
    #[inline]
    pub fn clamp_position(&self, pos: Vec3) -> Vec3 {
        self.habitat.clamp_position(pos)
    }
}

/// Builds the standard UE 4.5 Behavior Tree matching ARK's `Dino_BT` top-level selector structure:
/// 1. `ShouldFlee` (`FlowAbortMode::Both`) -> `FleeTask`
/// 2. `Target` set (`FlowAbortMode::Both`) -> Selector(`WithinAttackRange` -> `AttackTask`, else `MoveTo(Target)`)
/// 3. `MoveToOrder` set (`FlowAbortMode::Both`) -> `MoveTo(NavigationTargetPoint)`
/// 4. `FollowTarget` set (`FlowAbortMode::Both`) -> `FollowTask`
/// 5. Fallback -> `WanderOrIdle` sequence (`PickWanderPoint` -> `MoveTo(NavigationTargetPoint)` -> `Wait`).
pub fn build_default_dino_behavior_tree(wander_wait_s: f32) -> BehaviorTreeAsset {
    let mut nodes = Vec::new();
    let mut push = |n: BtNode| -> BtNodeId {
        let id = BtNodeId(nodes.len());
        nodes.push(n);
        id
    };

    let flee_task = push(BtNode::Task(TaskNode {
        name: "DinoFlee".into(),
        kind: TaskKind::Custom { class_name: "BTTask_DinoFlee".into(), params: HashMap::new() },
        services: Vec::new(),
    }));

    let attack_task = push(BtNode::Task(TaskNode {
        name: "DinoAttack".into(),
        kind: TaskKind::Custom { class_name: "BTTask_AttackTarget".into(), params: HashMap::new() },
        services: Vec::new(),
    }));

    let pursue_task = push(BtNode::Task(TaskNode {
        name: "MoveToTarget".into(),
        kind: TaskKind::MoveTo {
            target_key: "Target".into(),
            acceptable_radius: 180.0,
            acceptable_radius_key: Some("AttackDestinationOffsetKey".into()),
            direct_move: false,
        },
        services: Vec::new(),
    }));

    let combat_selector = push(BtNode::Composite(CompositeNode {
        name: "CombatSelector".into(),
        kind: CompositeKind::Selector,
        children: vec![
            CompositeChild {
                child: attack_task,
                decorators: vec![DecoratorNode {
                    name: "WithinAttackRange?".into(),
                    flow_abort_mode: FlowAbortMode::Both,
                    inverse_condition: false,
                    kind: DecoratorKind::Blackboard {
                        key: "WithinAttackRange".into(),
                        op: BlackboardOp::IsSet,
                        int_value: 0,
                        float_value: 0.0,
                        string_value: String::new(),
                        notify_observer: BlackboardNotifyObserver::ResultChange,
                    },
                }],
                decorator_ops: Vec::new(),
            },
            CompositeChild {
                child: pursue_task,
                decorators: Vec::new(),
                decorator_ops: Vec::new(),
            },
        ],
        services: Vec::new(),
    }));

    let move_order_task = push(BtNode::Task(TaskNode {
        name: "MoveToOrderPoint".into(),
        kind: TaskKind::MoveTo {
            target_key: "NavigationTargetPoint".into(),
            acceptable_radius: 120.0,
            acceptable_radius_key: None,
            direct_move: false,
        },
        services: Vec::new(),
    }));

    let follow_task = push(BtNode::Task(TaskNode {
        name: "FollowOwner".into(),
        kind: TaskKind::Custom { class_name: "BTTask_DinoFollow".into(), params: HashMap::new() },
        services: Vec::new(),
    }));

    let pick_wander_task = push(BtNode::Task(TaskNode {
        name: "GetRandomWanderDestination".into(),
        kind: TaskKind::Custom {
            class_name: "BTTask_GetRandomWanderDestination".into(),
            params: HashMap::new(),
        },
        services: Vec::new(),
    }));

    let wander_move_task = push(BtNode::Task(TaskNode {
        name: "WanderMoveTo".into(),
        kind: TaskKind::MoveTo {
            target_key: "NavigationTargetPoint".into(),
            acceptable_radius: 100.0,
            acceptable_radius_key: None,
            direct_move: false,
        },
        services: Vec::new(),
    }));

    let wander_wait_task = push(BtNode::Task(TaskNode {
        name: "WanderWait".into(),
        kind: TaskKind::Wait { wait_time_s: wander_wait_s, random_deviation_s: 0.5 },
        services: Vec::new(),
    }));

    let wander_seq = push(BtNode::Composite(CompositeNode {
        name: "WanderSequence".into(),
        kind: CompositeKind::Sequence,
        children: vec![
            CompositeChild { child: pick_wander_task, decorators: Vec::new(), decorator_ops: Vec::new() },
            CompositeChild { child: wander_move_task, decorators: Vec::new(), decorator_ops: Vec::new() },
            CompositeChild { child: wander_wait_task, decorators: Vec::new(), decorator_ops: Vec::new() },
        ],
        services: Vec::new(),
    }));

    let root = push(BtNode::Composite(CompositeNode {
        name: "DinoRootSelector".into(),
        kind: CompositeKind::Selector,
        children: vec![
            CompositeChild {
                child: flee_task,
                decorators: vec![DecoratorNode {
                    name: "ShouldFlee?".into(),
                    flow_abort_mode: FlowAbortMode::Both,
                    inverse_condition: false,
                    kind: DecoratorKind::Blackboard {
                        key: "ShouldFlee".into(),
                        op: BlackboardOp::IsSet,
                        int_value: 0,
                        float_value: 0.0,
                        string_value: String::new(),
                        notify_observer: BlackboardNotifyObserver::ResultChange,
                    },
                }],
                decorator_ops: Vec::new(),
            },
            CompositeChild {
                child: combat_selector,
                decorators: vec![DecoratorNode {
                    name: "HasTarget?".into(),
                    flow_abort_mode: FlowAbortMode::Both,
                    inverse_condition: false,
                    kind: DecoratorKind::Blackboard {
                        key: "Target".into(),
                        op: BlackboardOp::IsSet,
                        int_value: 0,
                        float_value: 0.0,
                        string_value: String::new(),
                        notify_observer: BlackboardNotifyObserver::ValueChange,
                    },
                }],
                decorator_ops: Vec::new(),
            },
            CompositeChild {
                child: move_order_task,
                decorators: vec![DecoratorNode {
                    name: "HasMoveOrder?".into(),
                    flow_abort_mode: FlowAbortMode::Both,
                    inverse_condition: false,
                    kind: DecoratorKind::Blackboard {
                        key: "HasMoveOrder".into(),
                        op: BlackboardOp::IsSet,
                        int_value: 0,
                        float_value: 0.0,
                        string_value: String::new(),
                        notify_observer: BlackboardNotifyObserver::ValueChange,
                    },
                }],
                decorator_ops: Vec::new(),
            },
            CompositeChild {
                child: follow_task,
                decorators: vec![DecoratorNode {
                    name: "HasFollowTarget?".into(),
                    flow_abort_mode: FlowAbortMode::Both,
                    inverse_condition: false,
                    kind: DecoratorKind::Blackboard {
                        key: "NavigationTargetActor".into(),
                        op: BlackboardOp::IsSet,
                        int_value: 0,
                        float_value: 0.0,
                        string_value: String::new(),
                        notify_observer: BlackboardNotifyObserver::ValueChange,
                    },
                }],
                decorator_ops: Vec::new(),
            },
            CompositeChild {
                child: wander_seq,
                decorators: vec![DecoratorNode {
                    name: "AllowWandering?".into(),
                    flow_abort_mode: FlowAbortMode::Self_,
                    inverse_condition: false,
                    kind: DecoratorKind::Blackboard {
                        key: "AllowWandering".into(),
                        op: BlackboardOp::IsSet,
                        int_value: 0,
                        float_value: 0.0,
                        string_value: String::new(),
                        notify_observer: BlackboardNotifyObserver::ResultChange,
                    },
                }],
                decorator_ops: Vec::new(),
            },
        ],
        services: Vec::new(),
    }));

    BehaviorTreeAsset {
        name: "Dino_BT".into(),
        blackboard_name: Some("Dino_BB".into()),
        root,
        root_decorators: Vec::new(),
        root_decorator_ops: Vec::new(),
        nodes,
    }
}

/// Event emitted when a dino executes an attack on a target.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DinoAttackEvent {
    pub attacker: ActorId,
    pub target: ActorId,
    pub damage: f32,
    pub time: f64,
}

/// Complete state of one ARK Dino + its `APrimalDinoAIController`.
#[derive(Clone, Debug)]
pub struct DinoAIController {
    pub id: ActorId,
    pub team: TargetingTeam,
    pub config: DinoAiConfig,
    pub pos: Vec3,
    pub forward: Vec3,
    /// Last heading the BT actually asked the pawn to move toward or face
    /// (`LastMovementDesiredRotation` intent): assigned only at the two
    /// places the BT sets a facing goal — the navmesh move direction in
    /// `move_along_navmesh` (wander/chase/flee/follow/move-to) and the
    /// attack facing in `BTTask_AttackTarget`. `None` until the BT first
    /// moves or faces something; never derived from the current yaw or
    /// position, so an idle/stasised dino carries no invented intent.
    pub desired_forward: Option<Vec3>,
    /// Controller overrides written by the pawn's Blueprint after possession.
    pub find_landing_position_z_offset: Option<f32>,
    pub seeking_percent_chance_to_land: Option<f32>,
    pub velocity: Vec3,
    pub health: f32,
    pub torpor: f32,
    /// Sex flag for mate-boosted neighbor aggro (`1.45x` opposite-sex multiplier in `AddToAggro`).
    pub is_female: bool,
    pub is_tamed: bool,
    pub owner_tribe: Option<u32>,
    pub taming_progress: f32,
    pub taming_tribe: Option<u32>,
    pub stance: TamedStance,
    pub allow_wandering: bool,
    pub can_be_ordered: bool,
    pub ignore_all_whistles: bool,
    pub has_rider: bool,
    pub follow_target: Option<ActorId>,
    pub follow_distance_preset: FollowDistancePreset,
    pub follow_stopping_distance: f32,
    pub tamed_targeting_range_preset: TamedTargetingRangePreset,
    pub current_target: Option<ActorId>,
    pub forced_target: Option<ActorId>,
    /// Enemy tribe focus set by `ProcessOrderAttackTarget` (`0x1406e7380`, expires after `5.0 s`).
    pub forced_attack_enemy_team: Option<TargetingTeam>,
    pub forced_attack_enemy_team_until: f64,
    /// `ProcessOrderMoveTo` (`0x1406e6960`) `FindTarget` suppression expiry (`now + 8.0 s`).
    pub forced_move_to_until_time: f64,
    /// Wild/pack forced-aggro expiry (`ForceAggroUntilTime`).
    pub forced_aggro_until_time: f64,
    pub move_to_order: Option<Vec3>,
    /// Optional movement tether / home-zone leash (`APawn::IsMovementTethered`).
    pub tether: Option<MovementTether>,
    /// `APrimalDinoAIController::AggroEntries` (`AddToAggro` / `UpdateAggro`).
    pub aggro_entries: Vec<AggroEntry>,
    pub last_aggro_update_time: f64,
    pub state: DinoAiState,
    pub stasised: bool,
    pub flee_until_time: f64,
    pub last_forced_flee_time: f64,
    pub last_damage_time: f64,
    pub last_executed_attack_time: f64,
    pub last_flee_loc_check_time: f64,
    pub last_flee_loc_check: Option<Vec3>,
    pub buff_forced_flee: bool,
    pub buff_flee_duration_override_s: Option<f32>,
    pub flee_threat_pos: Vec3,
    pub last_attack_time: f64,
    pub attacks_executed: u64,
    pub last_tick_time: f64,
    /// `NotifyBump` / `MoveAroundBlockade` (`0x1405bff50` / `0x1405bc510`) state.
    pub last_move_around_check_time: f64,
    pub last_move_around_actor: Option<ActorId>,
    pub last_move_around_actor_time: f64,
    pub active_blockade_sidestep: Option<Vec3>,
    /// `UCharacterMovementComponent::BadFloorPenetrationCount` wild stuck counter (`> 10` recovers).
    pub bad_floor_penetration_count: u32,
    pub stuck_recoveries: u64,
    pub active_path: Vec<Vec3>,
    pub path_waypoint_idx: usize,
    pub path_goal: Option<Vec3>,
    pub perception: PerceptionState,
    pub blackboard: Blackboard,
    pub bt_runner: BehaviorTreeRunner,
    pub bt_asset: BehaviorTreeAsset,
    pub rng: DetRng,
}

impl DinoAIController {
    pub fn new(id: ActorId, team: TargetingTeam, pos: Vec3, config: DinoAiConfig, seed: u64) -> Self {
        let bt_asset = build_default_dino_behavior_tree(config.wander_wait_s);
        let mut blackboard = Blackboard::new();
        blackboard.set_object("SelfActor", id.0);
        blackboard.set_float("AttackDestinationOffsetKey", config.attack_destination_offset_cm);
        blackboard.set_float("AttackIntervalKey", config.attack_interval_s);
        blackboard.set_float("FleeTimeLimit", config.flee_time_limit_s);
        blackboard.set_float("FollowStoppingDistance", config.follow_stopping_distance_cm);
        blackboard.set_bool("AllowWandering", true);

        let health = config.max_health;
        let follow_stopping_distance = config.follow_stopping_distance_cm;
        let perception = PerceptionState::new(config.perception);
        // Habitat invariant from birth: water dinos spawn underwater, flyers in their alt band.
        let pos = config.habitat.clamp_position(pos);

        Self {
            id,
            team,
            config,
            pos,
            forward: Vec3::new(1.0, 0.0, 0.0),
            desired_forward: None,
            find_landing_position_z_offset: None,
            seeking_percent_chance_to_land: None,
            velocity: Vec3::ZERO,
            health,
            torpor: 0.0,
            is_female: false,
            is_tamed: false,
            owner_tribe: None,
            taming_progress: 0.0,
            taming_tribe: None,
            stance: TamedStance::Neutral,
            allow_wandering: true,
            can_be_ordered: true,
            ignore_all_whistles: false,
            has_rider: false,
            follow_target: None,
            follow_distance_preset: FollowDistancePreset::Medium,
            follow_stopping_distance,
            tamed_targeting_range_preset: TamedTargetingRangePreset::High,
            current_target: None,
            forced_target: None,
            forced_attack_enemy_team: None,
            forced_attack_enemy_team_until: 0.0,
            forced_move_to_until_time: 0.0,
            forced_aggro_until_time: 0.0,
            move_to_order: None,
            tether: None,
            aggro_entries: Vec::new(),
            last_aggro_update_time: 0.0,
            state: DinoAiState::Idle,
            stasised: false,
            flee_until_time: 0.0,
            last_forced_flee_time: -1000.0,
            last_damage_time: -1000.0,
            last_executed_attack_time: 0.0,
            last_flee_loc_check_time: 0.0,
            last_flee_loc_check: Some(pos),
            buff_forced_flee: false,
            buff_flee_duration_override_s: None,
            flee_threat_pos: Vec3::ZERO,
            last_attack_time: -100.0,
            attacks_executed: 0,
            last_tick_time: 0.0,
            last_move_around_check_time: -100.0,
            last_move_around_actor: None,
            last_move_around_actor_time: -100.0,
            active_blockade_sidestep: None,
            bad_floor_penetration_count: 0,
            stuck_recoveries: 0,
            active_path: Vec::new(),
            path_waypoint_idx: 0,
            path_goal: None,
            perception,
            blackboard,
            bt_runner: BehaviorTreeRunner::new(),
            bt_asset,
            rng: DetRng::new(seed),
        }
    }

    pub fn is_alive(&self) -> bool {
        self.health > 0.0
    }

    pub fn is_unconscious(&self) -> bool {
        matches!(self.state, DinoAiState::Unconscious | DinoAiState::Taming)
    }

    /// Effective targeting range (`NaturalTargetingRange` when wild, or
    /// `TamedTargetingRange * TamedAITargetingRangeMultipliers[preset]` when tamed).
    pub fn effective_targeting_range_cm(&self) -> f32 {
        if self.is_tamed {
            self.config.tamed_targeting_range_cm * self.tamed_targeting_range_preset.multiplier()
        } else {
            self.config.natural_targeting_range_cm
        }
    }

    /// `APrimalDinoAIController::AddToAggro` (`0x1405b0bf0`).
    ///
    /// - If an existing entry has `aggro_factor < 0.0` and `amount > 0.0` (and `!is_set`),
    ///   resets `aggro_factor` directly to `amount` instead of summing from negative.
    /// - Clamps `aggro_factor >= config.min_aggro_value` (`-1.0`).
    pub fn add_to_aggro(&mut self, now: f64, attacker: ActorId, amount: f32, is_set: bool) -> f32 {
        if attacker == self.id {
            return 0.0;
        }
        let min_val = self.config.min_aggro_value;
        if let Some(entry) = self.aggro_entries.iter_mut().find(|e| e.attacker == attacker) {
            if is_set || (entry.aggro_factor < 0.0 && amount > 0.0) {
                entry.aggro_factor = amount.max(min_val);
            } else {
                entry.aggro_factor = (entry.aggro_factor + amount).max(min_val);
            }
            if amount > 0.0 || is_set {
                entry.last_aggro_hit_time = now;
            }
            entry.aggro_factor
        } else {
            let clamped = amount.max(min_val);
            self.aggro_entries.push(AggroEntry {
                attacker,
                aggro_factor: clamped,
                last_aggro_hit_time: now,
            });
            clamped
        }
    }

    /// `APrimalDinoAIController::UpdateAggro` (`0x1405b37a0`).
    ///
    /// Runs at `0.25 s` intervals (`AGGRO_UPDATE_INTERVAL_S`). Entries older than
    /// `aggro_factor_decrease_grace_period_s` (`9.0 s`) move toward `0.0` by
    /// `aggro_factor_decrease_speed * 0.25` per tick and are removed upon reaching/crossing `0.0`.
    pub fn update_aggro(&mut self, now: f64) {
        if now - self.last_aggro_update_time < AGGRO_UPDATE_INTERVAL_S {
            return;
        }
        let ticks = ((now - self.last_aggro_update_time) / AGGRO_UPDATE_INTERVAL_S).floor() as u32;
        if ticks == 0 {
            return;
        }
        self.last_aggro_update_time += ticks as f64 * AGGRO_UPDATE_INTERVAL_S;
        let grace = self.config.aggro_factor_decrease_grace_period_s;
        let step_per_tick = self.config.aggro_factor_decrease_speed * (AGGRO_UPDATE_INTERVAL_S as f32);
        let total_step = step_per_tick * ticks as f32;

        self.aggro_entries.retain_mut(|entry| {
            if now - entry.last_aggro_hit_time <= grace {
                return true;
            }
            if entry.aggro_factor > 0.0 {
                entry.aggro_factor -= total_step;
                entry.aggro_factor > 0.0
            } else if entry.aggro_factor < 0.0 {
                entry.aggro_factor += total_step;
                entry.aggro_factor < 0.0
            } else {
                false
            }
        });
    }

    /// `APrimalDinoAIController::GetAggroDesirability` (`0x1405baad0`).
    pub fn get_aggro_desirability(&self, target: ActorId) -> f32 {
        self.aggro_entries
            .iter()
            .find(|e| e.attacker == target)
            .map_or(0.0, |e| e.aggro_factor)
    }

    /// `APrimalDinoAIController::SetTarget` (`0x1405afe70`).
    ///
    /// Adds `aggro_to_add_upon_removing_target` (`-0.15`) to the previous target and
    /// `aggro_to_add_upon_acquiring_target` (`+0.17`) to the newly acquired target, while
    /// resetting `last_executed_attack_time` and `last_flee_loc_check_time`.
    pub fn set_target(&mut self, now: f64, new_target: Option<ActorId>) {
        if self.current_target == new_target {
            return;
        }
        if let Some(old) = self.current_target {
            let delta = self.config.aggro_to_add_upon_removing_target;
            self.add_to_aggro(now, old, delta, false);
        }
        self.current_target = new_target;
        if let Some(nt) = new_target {
            let delta = self.config.aggro_to_add_upon_acquiring_target;
            self.add_to_aggro(now, nt, delta, false);
            self.last_executed_attack_time = now;
            self.last_flee_loc_check_time = now;
            self.last_flee_loc_check = Some(self.pos);
        }
    }

    /// Triggers an immediate forced-flee window (`ShouldForceFlee` `0x1405c9d80`).
    pub fn trigger_forced_flee(&mut self, now: f64, duration_override_s: Option<f32>) {
        let dur = duration_override_s.unwrap_or(self.config.forced_flee_duration_s) as f64;
        self.last_forced_flee_time = now;
        self.buff_flee_duration_override_s = duration_override_s;
        self.flee_until_time = self.flee_until_time.max(now + dur);
        self.blackboard.set_bool("ShouldFlee", true);
    }

    /// Evaluates `APrimalDinoAIController::GetTargetingDesire` (`0x1405aabd0`).
    ///
    /// Implements exact stock distance/aggro math:
    /// - `desire = base_desire / (0.005 * dist^0.6)`
    /// - `desire += desire * (aggro_factor + beyond_range_penalty) * 2.8`
    /// - Negative base desire (defensive herbivores / neutral tames) flips positive when
    ///   `aggro_factor > 0.0` and `target.team != self.team`.
    /// - Enforces wild Z bounds (`+2000 / -1250 cm`), land-vs-flyer Z cap (`200 cm` above
    ///   `2.35 * capsule_half_height`), land-vs-water depth (`3.0x` capsule or `0.25 * 3.0x` for
    ///   tamed non-forced wild targets), aquatic `die_if_left_water` (`1.5 s` unsubmerged timeout),
    ///   wild deep-sea `natural_max_depth_z`, `only_target_conscious`, tribe alliances, PvE
    ///   non-war protection, `ignored_by_wild_dinos`, and `0.5x` out-of-tether penalty.
    pub fn get_targeting_desire(
        &self,
        now: f64,
        cand: &TargetCandidateInfo,
        allied_tribes: &[(u32, u32)],
    ) -> f32 {
        let actor = cand.actor;
        if actor.id == self.id || !actor.alive {
            return 0.0;
        }
        if !self.team.can_team_damage(actor.team, allied_tribes) {
            return 0.0;
        }
        if self.config.only_target_conscious && !cand.is_conscious {
            return 0.0;
        }
        if !self.is_tamed && cand.ignored_by_wild_dinos {
            return 0.0;
        }
        if self.is_tamed && cand.is_pve_non_war_tribe && actor.team.is_tribe() {
            return 0.0;
        }

        // Habitat, water, flyer, and Z-range gates (`GetTargetingDesire` `0x1405aabd0`).
        let dz = actor.pos.z - self.pos.z;
        if !self.is_tamed
            && self.config.habitat == DinoHabitat::Land
            && (dz > self.config.wild_above_delta_z_range_cm
                || -dz > self.config.wild_below_delta_z_range_cm)
        {
            return 0.0;
        }
        if self.config.habitat == DinoHabitat::Land && cand.is_flying {
            let excess_z = dz.abs() - self.config.capsule_half_height_cm * 2.35;
            if excess_z > self.config.land_dino_max_flyer_target_delta_z_cm {
                return 0.0;
            }
        }
        if self.config.habitat == DinoHabitat::Land {
            let is_tamed_non_forced_wild =
                self.is_tamed && actor.team.is_wild() && self.forced_target != Some(actor.id);
            let scale = if is_tamed_non_forced_wild { 0.25 } else { 1.0 };
            let max_water_depth = scale * 3.0 * self.config.capsule_half_height_cm;
            if cand.water_depth_cm > max_water_depth {
                return 0.0;
            }
        }
        if self.config.die_if_left_water
            && !self.config.allow_unsubmerged_targets
            && !cand.is_submerged
            && cand.unsubmerged_duration_s > self.config.die_if_left_water_unsubmerged_timeout_s
        {
            return 0.0;
        }
        if !self.is_tamed
            && let Some(max_z) = self.config.natural_max_depth_z
            && actor.pos.z > max_z
        {
            return 0.0;
        }
        // Strict water habitat: prey above the surface is unreachable — break off instead of
        // swimming onto the beach (movement additionally clamps to `surface_z - min_depth_cm`).
        if let DinoHabitat::Water { surface_z, .. } = self.config.habitat
            && actor.pos.z > surface_z
        {
            return 0.0;
        }
        // Wild `Passive` temperament NEVER acquires a hostile target (even with a species
        // desire override or accumulated aggro); `Neutral` below only flips after damage.
        // Tamed dinos are governed by their whistle stance instead, so this is wild-only.
        if !self.is_tamed
            && self.config.temperament == DinoTemperament::Passive
            && self.forced_target != Some(actor.id)
        {
            return 0.0;
        }

        // Determine base desirability from tamed stance or wild temperament.
        let is_forced = self.forced_target == Some(actor.id);
        let matches_forced_team = self
            .forced_attack_enemy_team
            .is_some_and(|t| t == actor.team && now < self.forced_attack_enemy_team_until);
        let base_desire = if let Some(ov) = cand.species_desire_override {
            ov
        } else if self.is_tamed {
            match self.stance {
                TamedStance::Passive | TamedStance::PassiveFlee => 0.0,
                TamedStance::Neutral | TamedStance::AttackYourTarget => {
                    if is_forced || matches_forced_team {
                        1.0
                    } else {
                        -1.0
                    }
                }
                TamedStance::Aggressive => 1.0,
            }
        } else {
            match self.config.temperament {
                DinoTemperament::Passive
                | DinoTemperament::Flee
                | DinoTemperament::HerbivoreFlee => 0.0,
                DinoTemperament::Neutral | DinoTemperament::HerbivoreDefensive => -1.0,
                DinoTemperament::Carnivore => 1.0,
            }
        };

        let aggro = self.get_aggro_desirability(actor.id);
        let effective_base = if base_desire < 0.0 {
            if aggro > 0.0 && actor.team != self.team {
                base_desire.abs()
            } else {
                return 0.0;
            }
        } else if base_desire == 0.0 {
            return 0.0;
        } else {
            base_desire
        };

        let dist = self.pos.dist(actor.pos).max(1.0);
        let mut desire = effective_base * (1.0 / (0.005 * dist.powf(0.6)));
        let eff_range = self.effective_targeting_range_cm();
        let beyond_penalty =
            if self.config.use_improved_aggro_falloff && dist >= eff_range { -0.2 } else { 0.0 };
        desire += desire * (aggro + beyond_penalty) * 2.8;
        if effective_base > 0.0 {
            desire = desire.max(0.0);
        }
        if let Some(tether) = self.tether
            && !tether.is_target_within(actor.pos, 100.0)
        {
            desire *= 0.5;
        }
        desire
    }

    /// `APrimalDinoAIController::FindTarget` (`0x1405a7010`).
    ///
    /// - Suppressed while `now < forced_move_to_until_time` (`8.0 s` after `MoveTo` whistle).
    /// - Triggers forced flee for aquatic/deep-sea wild dinos when an aggroed target escapes water
    ///   or rises above `natural_max_depth_z`.
    /// - Retains the current target while actively attacking and within tether.
    /// - Deterministic tie-break by lowest `ActorId`.
    pub fn find_target(
        &mut self,
        now: f64,
        candidates: &[TargetCandidateInfo],
        allied_tribes: &[(u32, u32)],
    ) -> Option<ActorId> {
        if now < self.forced_move_to_until_time {
            return None;
        }

        // Wild `Passive` temperament never acquires a hostile target on sight (damage-flee is
        // handled in `apply_damage`); tamed dinos follow whistle stance instead.
        if !self.is_tamed && self.config.temperament == DinoTemperament::Passive {
            return None;
        }

        // Check aquatic / deep-sea flee trigger when an aggroed target escapes water or max depth.
        for cand in candidates {
            if !cand.actor.alive || self.get_aggro_desirability(cand.actor.id) <= 0.0 {
                continue;
            }
            let escaped_water = self.config.die_if_left_water
                && !self.config.allow_unsubmerged_targets
                && !cand.is_submerged
                && cand.unsubmerged_duration_s > self.config.die_if_left_water_unsubmerged_timeout_s;
            let above_depth = !self.is_tamed
                && self.config.natural_max_depth_z.is_some_and(|mz| cand.actor.pos.z > mz);
            let above_surface = matches!(
                self.config.habitat,
                DinoHabitat::Water { surface_z, .. } if cand.actor.pos.z > surface_z
            );
            if escaped_water || above_depth || above_surface {
                self.flee_threat_pos = cand.actor.pos;
                self.trigger_forced_flee(now, None);
            }
        }

        // Keep current target while actively attacking if still valid and within tether.
        if let Some(cur) = self.current_target
            && self.blackboard.get_bool("IsAttacking")
            && let Some(c) = candidates.iter().find(|c| c.actor.id == cur && c.actor.alive)
            && self.tether.is_none_or(|t| t.is_target_within(c.actor.pos, 100.0))
            && self.get_targeting_desire(now, c, allied_tribes) > 0.0
        {
            return Some(cur);
        }

        let mut best: Option<(ActorId, f32)> = None;
        for cand in candidates {
            let d = self.get_targeting_desire(now, cand, allied_tribes);
            if d <= 0.0 {
                continue;
            }
            match best {
                None => best = Some((cand.actor.id, d)),
                Some((bid, bd)) => {
                    if d > bd + 1e-4 || ((d - bd).abs() <= 1e-4 && cand.actor.id < bid) {
                        best = Some((cand.actor.id, d));
                    }
                }
            }
        }
        best.map(|(id, _)| id)
    }

    /// Evaluates `APrimalDinoAIController::ShouldForceFlee` (`0x1405c9d80`).
    ///
    /// Mirrors every branch of stock ASE flee logic:
    /// 1. Tamed `PassiveFlee` with hostile target/threat -> `true`.
    /// 2. `disable_force_flee` -> `false`.
    /// 3. Active forced-flee window (`forced_flee_duration_s = 12.0 s`): stays fleeing if
    ///    `< 4.6 s` OR `!target_in_attack_range` (resetting attack/loc-check timers); stops early
    ///    once `>= 4.6 s && target_in_attack_range`.
    /// 4. Low health (`hp_pct < force_flee_health_pct`): tamed dinos with an active `forced_target`
    ///    are immune; otherwise triggers while `now - last_damage_time < flee_dur`.
    /// 5. Buff-driven forced flee.
    /// 6. Tamed dinos stop here (`false`); remaining checks are wild-only:
    ///    - Torpor strictly `> flee_torpor_pct` (`0.75`, only when `can_be_torpid`).
    ///    - Attack-interval timeout `> 70.0 s` (`min_attack_interval_for_fleeing_s`).
    ///    - Pack courage (`num_allies_to_attack > 0 && nearby_allies < num_allies_to_attack`).
    ///    - Stuck-in-combat (`>= 5.0 s` without moving `>= 6.0 cm` while out of attack range).
    pub fn should_force_flee(
        &mut self,
        now: f64,
        has_hostile_target: bool,
        target_in_attack_range: bool,
        nearby_same_species_wild_allies: u32,
    ) -> bool {
        if self.is_tamed && self.stance.is_passive_flee() {
            return has_hostile_target || (self.flee_until_time > now);
        }
        if self.config.disable_force_flee {
            return false;
        }

        let flee_dur = self
            .buff_flee_duration_override_s
            .unwrap_or(self.config.forced_flee_duration_s) as f64;
        if self.last_forced_flee_time > -500.0 && (now - self.last_forced_flee_time) < flee_dur {
            let elapsed = now - self.last_forced_flee_time;
            if elapsed < self.config.min_forced_flee_before_early_stop_s as f64
                || !target_in_attack_range
            {
                self.last_executed_attack_time = now;
                self.last_flee_loc_check_time = now;
                self.last_flee_loc_check = None;
                return true;
            }
            // Early-stop once >= 4.6 s elapsed and target is within attack range.
            self.last_forced_flee_time = -1000.0;
            self.flee_until_time = 0.0;
            self.buff_flee_duration_override_s = None;
        }

        let hp_pct = self.health / self.config.max_health.max(1.0);
        if hp_pct < self.config.force_flee_health_pct {
            let tamed_forced_immune = self.is_tamed && self.forced_target.is_some();
            if !tamed_forced_immune && (now - self.last_damage_time) < flee_dur {
                return true;
            }
        }

        if self.buff_forced_flee {
            return true;
        }

        if self.is_tamed {
            return false;
        }

        // Wild-only checks (`ShouldForceFlee` `0x1405c9d80`).
        let torpor_pct = self.torpor / self.config.max_torpor.max(1.0);
        if self.config.can_be_torpid && torpor_pct > self.config.flee_torpor_pct {
            return true;
        }

        if has_hostile_target
            && (now - self.last_executed_attack_time)
                > self.config.min_attack_interval_for_fleeing_s as f64
        {
            return true;
        }

        if self.config.num_allies_to_attack > 0
            && has_hostile_target
            && nearby_same_species_wild_allies < self.config.num_allies_to_attack
        {
            return true;
        }

        if has_hostile_target
            && !target_in_attack_range
            && (now - self.last_flee_loc_check_time)
                >= self.config.min_loc_change_interval_for_fleeing_s as f64
        {
            let stuck = self.last_flee_loc_check.is_some_and(|prev| {
                self.pos.dist_2d(prev) < self.config.min_loc_change_dist_for_fleeing_cm
            });
            self.last_flee_loc_check_time = now;
            self.last_flee_loc_check = Some(self.pos);
            if stuck {
                self.trigger_forced_flee(now, None);
                return true;
            }
        }

        false
    }

    /// `APrimalDinoAIController::NotifyBump` (`0x1405bff50`) + `MoveAroundBlockade` (`0x1405bc510`)
    /// + `CheckMoveAroundBlockadePoint` (`0x1405baeb0`).
    ///
    /// Computes a navmesh-verified lateral sidestep around a stationary blocker, flipping to the
    /// opposite side if the preferred side is blocked. Sets Blackboard `MoveAroundBlockade = true`
    /// and `NavigationTargetPoint`.
    pub fn notify_bump(
        &mut self,
        now: f64,
        bump: BlockadeBumpInfo,
        nav: &NavMesh,
    ) -> Option<Vec3> {
        const MOVE_AROUND_MAX_VEL: f32 = 50.0;
        const CHECK_COOLDOWN_S: f64 = 0.5;
        const SAME_ACTOR_ACTIVE_S: f64 = 2.6;
        const ACTOR_RESET_S: f64 = 10.0;

        if Some(bump.blocker_id) == self.current_target {
            return None;
        }
        if bump.blocker_vel.length() >= MOVE_AROUND_MAX_VEL {
            return None;
        }
        if now - self.last_move_around_check_time < CHECK_COOLDOWN_S {
            return None;
        }
        self.last_move_around_check_time = now;

        if self.last_move_around_actor == Some(bump.blocker_id) {
            let since = now - self.last_move_around_actor_time;
            if since < SAME_ACTOR_ACTIVE_S {
                return self.active_blockade_sidestep;
            }
            if since > ACTOR_RESET_S {
                self.last_move_around_actor = None;
            }
        }

        let width = bump.blocker_width_cm.clamp(50.0, 200.0)
            + if bump.blocker_is_character { 0.0 } else { self.config.attack_destination_offset_cm }
            + self.config.capsule_radius_cm
            + 33.0 * if bump.blocker_is_character { 0.25 } else { 1.0 };

        let fwd = {
            let f = self.forward.normalize_2d_or_zero();
            if f.length_sq() > 1e-4 { f } else { Vec3::new(1.0, 0.0, 0.0) }
        };
        let to_blocker = bump.blocker_pos.sub(self.pos).normalize_2d_or_zero();
        // 2D cross product (Z component) picks the side opposite the blocker's offset.
        let cross_z = fwd.x * to_blocker.y - fwd.y * to_blocker.x;
        let preferred_sign = if cross_z >= 0.0 { -1.0 } else { 1.0 };
        let right = Vec3::new(-fwd.y, fwd.x, 0.0);

        let query = NavQuery::new(nav);
        let filter = QueryFilter::default();
        let ext = Vec3::new(300.0, 300.0, 400.0);
        let start_poly = query.find_nearest_poly(self.pos, ext, &filter);

        let check_side = |sign: f32| -> Option<Vec3> {
            let candidate = self
                .pos
                .add(right.scale(sign * width))
                .add(fwd.scale(self.config.capsule_radius_cm));
            let np = query.find_nearest_poly(candidate, Vec3::new(150.0, 150.0, 300.0), &filter)?;
            if let Some(sp) = start_poly
                && let Some(hit) = query.navmesh_raycast(sp.poly_ref, sp.pos, np.pos, &filter)
                && hit.t < 0.85
            {
                return None;
            }
            Some(np.pos)
        };

        let sidestep = check_side(preferred_sign).or_else(|| check_side(-preferred_sign))?;
        let sidestep = self.config.habitat.clamp_position(sidestep);
        self.last_move_around_actor = Some(bump.blocker_id);
        self.last_move_around_actor_time = now;
        self.active_blockade_sidestep = Some(sidestep);
        self.blackboard.set_bool("MoveAroundBlockade", true);
        self.blackboard.set_vector("NavigationTargetPoint", sidestep);
        Some(sidestep)
    }

    /// `UCharacterMovementComponent` wild dino floor-penetration recovery
    /// (`BadFloorPenetrationCount > 10`). Resets counter on valid floor; when exceeded on a wild
    /// dino, aborts active move, snaps to the nearest navmesh polygon, and resets the counter.
    pub fn report_floor_penetration(&mut self, bad_floor: bool, nav: &NavMesh) -> bool {
        if !bad_floor {
            self.bad_floor_penetration_count = 0;
            return false;
        }
        self.bad_floor_penetration_count = self.bad_floor_penetration_count.saturating_add(1);
        if !self.is_tamed && self.bad_floor_penetration_count > MAX_BAD_FLOOR_PENETRATION_COUNT {
            self.bad_floor_penetration_count = 0;
            self.stuck_recoveries += 1;
            self.active_path.clear();
            self.path_waypoint_idx = 0;
            self.path_goal = None;
            let query = NavQuery::new(nav);
            let filter = QueryFilter::default();
            if let Some(np) = query.find_nearest_poly(self.pos, Vec3::new(500.0, 500.0, 500.0), &filter)
            {
                self.pos = self.config.habitat.clamp_position(np.pos);
            }
            return true;
        }
        false
    }

    /// Applies health and torpor damage (`APrimalDinoAIController::NotifyTakeDamage` `0x1405bab30`),
    /// updating `AggroEntries`, perception, unconscious lockout, and flee triggers.
    /// Returns the aggro delta added to `attacker_id` (used for pack neighbor notification).
    pub fn apply_damage(
        &mut self,
        now: f64,
        attacker_id: ActorId,
        attacker_team: TargetingTeam,
        attacker_pos: Vec3,
        damage: f32,
        torpor_damage: f32,
    ) -> f32 {
        if !self.is_alive() {
            return 0.0;
        }
        let dmg = damage.max(0.0);
        self.health = (self.health - dmg).max(0.0);
        self.torpor = (self.torpor + torpor_damage.max(0.0)).min(self.config.max_torpor);
        self.last_damage_time = now;

        if self.torpor >= self.config.max_torpor && !self.is_unconscious() {
            self.enter_unconscious();
            return 0.0;
        }
        if self.is_unconscious() {
            return 0.0;
        }

        // `NotifyTakeDamage`: (damage / max_health) * AggroFactorDamagePercentageMultiplier (3.0).
        let aggro_delta = (dmg / self.config.max_health.max(1.0))
            * self.config.aggro_factor_damage_pct_multiplier;
        if aggro_delta > 0.0 {
            self.add_to_aggro(now, attacker_id, aggro_delta, false);
        }
        if self.config.damaged_force_aggro_interval_s > 0.0 {
            self.forced_aggro_until_time =
                self.forced_aggro_until_time.max(now + self.config.damaged_force_aggro_interval_s);
        }

        self.perception
            .notify_damage(now, self.id, attacker_id, attacker_team, attacker_pos, dmg.max(1.0));

        let should_flee = if self.is_tamed {
            self.stance.is_passive_flee()
        } else {
            let hp_pct = self.health / self.config.max_health.max(1.0);
            let torpor_pct = self.torpor / self.config.max_torpor.max(1.0);
            !self.config.disable_force_flee
                && (self.config.temperament.flees()
                    || (self.config.temperament == DinoTemperament::Passive
                        && self.config.flee_on_damage)
                    || hp_pct < self.config.force_flee_health_pct
                    || (self.config.can_be_torpid && torpor_pct > self.config.flee_torpor_pct))
        };

        if should_flee {
            let dur = self.config.flee_time_limit_s.max(self.config.forced_flee_duration_s) as f64;
            self.last_forced_flee_time = now;
            self.flee_until_time = now + dur;
            self.flee_threat_pos = attacker_pos;
            self.blackboard.set_bool("ShouldFlee", true);
        }

        aggro_delta
    }

    /// Feeds taming food while unconscious, progressing toward taming completion (`0.0..=1.0`).
    pub fn feed_taming_food(&mut self, tribe_id: u32, affinity_delta: f32) -> bool {
        if self.is_tamed || !self.is_unconscious() {
            return false;
        }
        self.state = DinoAiState::Taming;
        self.taming_tribe = Some(tribe_id);
        self.taming_progress = (self.taming_progress + affinity_delta.max(0.0)).min(1.0);
        if self.taming_progress >= 1.0 {
            self.complete_taming(tribe_id);
        }
        true
    }

    fn complete_taming(&mut self, tribe_id: u32) {
        self.is_tamed = true;
        self.owner_tribe = Some(tribe_id);
        self.team = TargetingTeam::Tribe(tribe_id);
        self.torpor = 0.0;
        self.taming_progress = 1.0;
        self.stance = TamedStance::Neutral;
        self.allow_wandering = false;
        self.flee_until_time = 0.0;
        self.last_forced_flee_time = -1000.0;
        self.current_target = None;
        self.forced_target = None;
        self.forced_attack_enemy_team = None;
        self.forced_attack_enemy_team_until = 0.0;
        self.forced_move_to_until_time = 0.0;
        self.move_to_order = None;
        self.aggro_entries.clear();
        self.perception.clear();
        self.blackboard.clear("Target");
        self.blackboard.set_bool("ShouldFlee", false);
        self.blackboard.set_bool("IsFleeing", false);
        self.blackboard.set_bool("WithinAttackRange", false);
        self.blackboard.set_bool("AllowWandering", false);
        self.state = DinoAiState::Idle;
    }

    fn enter_unconscious(&mut self) {
        self.state = DinoAiState::Unconscious;
        self.velocity = Vec3::ZERO;
        self.active_path.clear();
        self.path_waypoint_idx = 0;
        self.path_goal = None;
        self.current_target = None;
        self.forced_target = None;
        self.forced_attack_enemy_team = None;
        self.move_to_order = None;
        self.flee_until_time = 0.0;
        self.last_forced_flee_time = -1000.0;
        self.aggro_entries.clear();
        self.blackboard.clear("Target");
        self.blackboard.set_bool("ShouldFlee", false);
        self.blackboard.set_bool("IsFleeing", false);
        self.blackboard.set_bool("IsAttacking", false);
        self.blackboard.set_bool("WithinAttackRange", false);
        self.blackboard.set_bool("HasMoveOrder", false);
    }

    /// `APrimalDinoCharacter::CanOrder` (`0x14062ea70`).
    pub fn can_order(&self, caller_tribe: Option<u32>, force_order: bool) -> bool {
        if !self.is_tamed || self.is_unconscious() || !self.is_alive() {
            return false;
        }
        if !force_order && (!self.can_be_ordered || self.ignore_all_whistles || self.has_rider) {
            return false;
        }
        if let (Some(ct), Some(ot)) = (caller_tribe, self.owner_tribe)
            && ct != ot
        {
            return false;
        }
        true
    }

    /// Sets follow distance from a stock [`FollowDistancePreset`].
    pub fn set_follow_distance_preset(&mut self, preset: FollowDistancePreset) {
        self.follow_distance_preset = preset;
        self.follow_stopping_distance =
            preset.effective_stopping_distance(self.config.follow_stopping_distance_cm);
        self.blackboard
            .set_float("FollowStoppingDistance", self.follow_stopping_distance);
    }

    /// Cycles follow distance through stock `0 -> 1 -> 2 -> 3 -> 4 -> 0` presets.
    pub fn cycle_follow_distance(&mut self) -> FollowDistancePreset {
        let next = self.follow_distance_preset.cycle_next();
        self.set_follow_distance_preset(next);
        next
    }

    /// `APrimalDinoCharacter::ProcessOrderAttackTarget` (`0x1406e7380`) with target team metadata
    /// so enemy tribe focus (`forced_attack_enemy_team`, `5.0 s`) is populated.
    pub fn order_attack_target(
        &mut self,
        now: f64,
        target: ActorId,
        target_team: Option<TargetingTeam>,
    ) -> bool {
        if !self.can_order(None, false) {
            return false;
        }
        self.stance = TamedStance::AttackYourTarget;
        self.forced_target = Some(target);
        self.current_target = Some(target);
        self.forced_move_to_until_time = 0.0;
        self.move_to_order = None;
        self.blackboard.set_bool("HasMoveOrder", false);
        self.blackboard.set_object("Target", target.0);
        if let Some(tt) = target_team
            && tt.is_tribe()
        {
            self.forced_attack_enemy_team = Some(tt);
            self.forced_attack_enemy_team_until = now + FORCED_ATTACK_ENEMY_TEAM_DURATION_S;
        }
        // Stock `ProcessOrderAttackTarget` reboots BT (`MoveToInterrupt`).
        self.active_path.clear();
        self.path_waypoint_idx = 0;
        self.path_goal = None;
        self.bt_runner.reset();
        true
    }

    /// Processes a player whistle command using the controller's last tick timestamp.
    pub fn issue_whistle(&mut self, cmd: WhistleCommand) -> bool {
        self.issue_whistle_at(self.last_tick_time, cmd)
    }

    /// Processes a player whistle command at explicit timestamp `now` (`TamedProcessOrder` `0x14062edc0`).
    pub fn issue_whistle_at(&mut self, now: f64, cmd: WhistleCommand) -> bool {
        self.issue_whistle_from(now, None, false, cmd)
    }

    /// Full `CanOrder` + `TamedProcessOrder` (`0x14062edc0`) whistle execution.
    pub fn issue_whistle_from(
        &mut self,
        now: f64,
        caller_tribe: Option<u32>,
        force_order: bool,
        cmd: WhistleCommand,
    ) -> bool {
        if !self.can_order(caller_tribe, force_order) {
            return false;
        }
        match cmd {
            WhistleCommand::Follow(target) => {
                self.follow_target = Some(target);
                self.move_to_order = None;
                self.blackboard.set_object("NavigationTargetActor", target.0);
                self.blackboard.set_bool("HasMoveOrder", false);
            }
            WhistleCommand::StopFollow | WhistleCommand::Stay => {
                self.follow_target = None;
                self.forced_target = None;
                self.forced_attack_enemy_team = None;
                self.forced_attack_enemy_team_until = 0.0;
                self.move_to_order = None;
                self.allow_wandering = false;
                self.active_path.clear();
                self.path_waypoint_idx = 0;
                self.path_goal = None;
                self.blackboard.clear("NavigationTargetActor");
                self.blackboard.set_bool("HasMoveOrder", false);
                self.blackboard.set_bool("AllowWandering", false);
                if matches!(cmd, WhistleCommand::Stay) {
                    self.current_target = None;
                    self.blackboard.clear("Target");
                    self.state = DinoAiState::Idle;
                }
            }
            WhistleCommand::MoveTo(dest) => {
                // `ProcessOrderMoveTo` (`0x1406e6960`): clears follow/target/aggro and suppresses
                // `FindTarget` for 8.0 s.
                self.follow_target = None;
                self.current_target = None;
                self.forced_target = None;
                self.forced_attack_enemy_team = None;
                self.forced_attack_enemy_team_until = 0.0;
                self.aggro_entries.clear();
                self.forced_move_to_until_time = now + MOVE_TO_FIND_TARGET_SUPPRESS_S;
                self.move_to_order = Some(dest);
                self.blackboard.clear("NavigationTargetActor");
                self.blackboard.clear("Target");
                self.blackboard.set_vector("NavigationTargetPoint", dest);
                self.blackboard.set_bool("HasMoveOrder", true);
            }
            WhistleCommand::AttackTarget(target) => {
                self.order_attack_target(now, target, None);
            }
            WhistleCommand::SetStance(stance) => {
                self.stance = stance;
                // `TamedProcessOrder` (`0x14062edc0`): Aggressive keeps existing aggro & target;
                // all other stances clear AggroEntries & Target.
                if stance != TamedStance::Aggressive {
                    self.aggro_entries.clear();
                    self.current_target = None;
                    self.forced_target = None;
                    self.forced_attack_enemy_team = None;
                    self.blackboard.clear("Target");
                }
            }
            WhistleCommand::SetFollowDistance(dist) => {
                self.follow_stopping_distance = dist.max(50.0);
                self.blackboard
                    .set_float("FollowStoppingDistance", self.follow_stopping_distance);
            }
            WhistleCommand::SetFollowDistancePreset(preset) => {
                self.set_follow_distance_preset(preset);
            }
            WhistleCommand::CycleFollowDistance => {
                self.cycle_follow_distance();
            }
            WhistleCommand::SetTargetingRangePreset(preset) => {
                self.tamed_targeting_range_preset = preset;
            }
        }
        true
    }

    /// Advances this dino's AI controller by `dt` seconds inside the world.
    #[allow(clippy::too_many_arguments)]
    pub fn tick(
        &mut self,
        now: f64,
        dt: f32,
        nav: &NavMesh,
        stasis: &StasisManager,
        casters: &[UnstasisCaster],
        world_actors: &[PerceivableActor],
        attacks_out: &mut Vec<DinoAttackEvent>,
    ) {
        self.last_tick_time = now;
        if !self.is_alive() {
            self.velocity = Vec3::ZERO;
            return;
        }
        // Habitat invariant every tick (even while stasised): strict-water dinos stay below
        // `surface_z - min_depth_cm`, flyers stay inside their altitude band.
        self.pos = self.config.habitat.clamp_position(self.pos);

        // 1. Stasis evaluation (`FUnstasisRangeCheck::DoTask` `0x142761930`).
        let should_stasis = stasis.should_stasis_with_multiplier(
            self.pos,
            self.stasised,
            self.config.net_stasis_range_multiplier,
            casters,
        );
        if should_stasis {
            self.stasised = true;
            self.state = DinoAiState::Stasised;
            self.velocity = Vec3::ZERO;
            return;
        } else if self.stasised {
            // `APrimalDinoAIController::Unstasis` (`0x1405a5df0`): abort active move, cleanup
            // BT ("Tree Restart after Unstasis"), and restart from root.
            self.stasised = false;
            self.active_path.clear();
            self.path_waypoint_idx = 0;
            self.path_goal = None;
            let mut runner = std::mem::take(&mut self.bt_runner);
            let bt_asset = self.bt_asset.clone();
            let mut bb = std::mem::take(&mut self.blackboard);
            {
                let mut ctx = DinoBtContext {
                    ctrl: self,
                    nav,
                    world_actors,
                    now,
                    attacks_out,
                };
                runner.cleanup(&bt_asset, &mut bb, &mut ctx);
            }
            self.bt_runner = runner;
            self.blackboard = bb;
            if self.state == DinoAiState::Stasised {
                self.state = DinoAiState::Idle;
            }
        }

        // 2. Unconscious / Taming lockout: AI & BT are completely suspended while torpor > 0.
        if self.is_unconscious() {
            self.velocity = Vec3::ZERO;
            self.torpor = (self.torpor - self.config.torpor_drain_per_s * dt).max(0.0);
            if self.torpor <= 0.0 {
                self.taming_progress = 0.0;
                self.taming_tribe = None;
                self.state = DinoAiState::Idle;
            }
            return;
        } else if self.torpor > 0.0 {
            self.torpor = (self.torpor - self.config.torpor_drain_per_s * dt).max(0.0);
        }

        // 3. `UpdateAggro` (`0x1405b37a0`, 0.25 s cadence) + AI Perception update.
        self.update_aggro(now);
        let query = NavQuery::new(nav);
        let filter = QueryFilter::default();
        let half_extents = Vec3::new(300.0, 300.0, 400.0);
        let my_poly = query.find_nearest_poly(self.pos, half_extents, &filter);
        self.perception.update_sight(
            now,
            self.id,
            self.team,
            self.pos,
            self.forward,
            world_actors,
            |from, to| {
                if let Some(sp) = my_poly
                    && let Some(hit) = query.navmesh_raycast(sp.poly_ref, from, to, &filter)
                {
                    hit.t >= 0.99
                } else {
                    true
                }
            },
        );
        self.perception.decay_memory(now, dt);

        // 4. Sync controller decisions -> Blackboard keys (flee, target selection, attack range, orders).
        self.sync_blackboard(now, world_actors);

        // 5. Execute UE 4.5 Behavior Tree VM with a borrowed DinoBtContext.
        let mut runner = std::mem::take(&mut self.bt_runner);
        let bt_asset = self.bt_asset.clone();
        let mut bb = std::mem::take(&mut self.blackboard);
        let mut rng = self.rng.clone();

        {
            let mut ctx = DinoBtContext {
                ctrl: self,
                nav,
                world_actors,
                now,
                attacks_out,
            };
            let _ = runner.tick(&bt_asset, &mut bb, &mut ctx, &mut rng, dt);
        }

        self.bt_runner = runner;
        self.blackboard = bb;
        self.rng = rng;
    }

    fn sync_blackboard(&mut self, now: f64, world_actors: &[PerceivableActor]) {
        // Expire enemy-tribe attack focus after 5.0 s.
        if self.forced_attack_enemy_team.is_some() && now >= self.forced_attack_enemy_team_until {
            self.forced_attack_enemy_team = None;
        }

        // Gather candidates visible/sensed via perception, aggroed, or explicitly forced.
        let candidates: Vec<TargetCandidateInfo> = world_actors
            .iter()
            .filter(|a| {
                a.alive
                    && (self.perception.get(a.id).is_some()
                        || self.get_aggro_desirability(a.id) > 0.0
                        || self.forced_target == Some(a.id)
                        || self
                            .forced_attack_enemy_team
                            .is_some_and(|t| t == a.team && now < self.forced_attack_enemy_team_until))
            })
            .copied()
            .map(TargetCandidateInfo::from_perceivable)
            .collect();

        let chosen_target = self.find_target(now, &candidates, &[]);
        self.set_target(now, chosen_target);

        let target_actor =
            chosen_target.and_then(|tid| world_actors.iter().find(|a| a.id == tid && a.alive));
        let in_range = if let Some(ta) = target_actor {
            self.blackboard.set_object("Target", ta.id.0);
            let r = self.pos.dist(ta.pos) <= self.config.attack_range_cm;
            self.blackboard.set_bool("WithinAttackRange", r);
            r
        } else {
            self.forced_target = None;
            self.blackboard.clear("Target");
            self.blackboard.set_bool("WithinAttackRange", false);
            false
        };

        // `ShouldForceFlee` (`0x1405c9d80`) evaluation + flee expiry.
        let has_hostile = target_actor.is_some() || !self.perception.targets().is_empty();
        let should_flee = self.should_force_flee(now, has_hostile, in_range, u32::MAX);
        if should_flee {
            if self.flee_until_time <= now {
                let dur = self
                    .buff_flee_duration_override_s
                    .unwrap_or(self.config.forced_flee_duration_s) as f64;
                self.flee_until_time = now + dur;
            }
            if let Some(ta) = target_actor {
                self.flee_threat_pos = ta.pos;
            }
            self.blackboard.set_bool("ShouldFlee", true);
        } else {
            if self.flee_until_time > 0.0 && now >= self.flee_until_time {
                self.flee_until_time = 0.0;
            }
            self.blackboard.set_bool("ShouldFlee", false);
            self.blackboard.set_bool("IsFleeing", false);
        }

        // Sync follow & wander flags.
        if let Some(ft) = self.follow_target {
            self.blackboard.set_object("NavigationTargetActor", ft.0);
        } else {
            self.blackboard.clear("NavigationTargetActor");
        }
        self.blackboard.set_bool("HasMoveOrder", self.move_to_order.is_some());
        self.blackboard.set_bool("AllowWandering", self.allow_wandering);
    }

    fn move_along_navmesh(
        &mut self,
        nav: &NavMesh,
        goal: Vec3,
        acceptable_radius: f32,
        speed: f32,
        dt: f32,
    ) -> BtStatus {
        // Single choke point for wander/chase/flee/follow/move-to: project the goal into the
        // habitat first, then clamp every waypoint and every step below so a strict-water dino
        // can never surface (or a flyer leave its band) on any path.
        let habitat = self.config.habitat;
        let goal = habitat.clamp_position(goal);
        if self.pos.dist_2d(goal) <= acceptable_radius {
            self.velocity = Vec3::ZERO;
            self.active_path.clear();
            self.path_goal = None;
            return BtStatus::Succeeded;
        }

        let need_repath = self.active_path.is_empty()
            || self.path_waypoint_idx >= self.active_path.len()
            || self.path_goal.is_none_or(|g| g.dist_2d(goal) > 100.0);

        if need_repath {
            let query = NavQuery::new(nav);
            let filter = QueryFilter::default();
            let ext = Vec3::new(400.0, 400.0, 500.0);
            if let Some(res) = query.find_path(self.pos, goal, ext, &filter) {
                self.active_path =
                    res.waypoints.iter().map(|w| habitat.clamp_position(w.pos)).collect();
                self.path_waypoint_idx = if self.active_path.len() > 1 { 1 } else { 0 };
                self.path_goal = Some(goal);
            } else {
                // Direct fallback if outside navmesh bounds.
                self.active_path = vec![goal];
                self.path_waypoint_idx = 0;
                self.path_goal = Some(goal);
            }
        }

        let mut remaining_move = speed * dt;
        while remaining_move > 1e-3 && self.path_waypoint_idx < self.active_path.len() {
            let wp = self.active_path[self.path_waypoint_idx];
            let delta = wp.sub(self.pos);
            let dist = delta.length_2d();
            if dist <= 15.0 {
                self.path_waypoint_idx += 1;
                continue;
            }
            let dir = delta.normalize_2d_or_zero();
            self.forward = dir;
            // Ground steering uses the planar heading. Swimmers and flyers
            // also pursue the waypoint altitude interpolated below.
            self.desired_forward = Some(if habitat.is_water() || habitat.is_flyer() {
                delta.normalize_or_zero()
            } else {
                dir
            });
            if dist <= remaining_move {
                self.pos = Vec3::new(wp.x, wp.y, wp.z);
                remaining_move -= dist;
                self.path_waypoint_idx += 1;
            } else {
                self.pos = Vec3::new(
                    self.pos.x + dir.x * remaining_move,
                    self.pos.y + dir.y * remaining_move,
                    self.pos.z + (wp.z - self.pos.z) * (remaining_move / dist),
                );
                self.velocity = dir.scale(speed);
                remaining_move = 0.0;
            }
            self.pos = habitat.clamp_position(self.pos);
        }

        if self.pos.dist_2d(goal) <= acceptable_radius || self.path_waypoint_idx >= self.active_path.len() {
            self.velocity = Vec3::ZERO;
            self.active_path.clear();
            self.path_goal = None;
            BtStatus::Succeeded
        } else {
            BtStatus::InProgress
        }
    }
}

struct DinoBtContext<'a> {
    ctrl: &'a mut DinoAIController,
    nav: &'a NavMesh,
    world_actors: &'a [PerceivableActor],
    now: f64,
    attacks_out: &'a mut Vec<DinoAttackEvent>,
}

impl<'a> DinoBtContext<'a> {
    fn actor_pos(&self, id: ActorId) -> Option<Vec3> {
        self.world_actors.iter().find(|a| a.id == id && a.alive).map(|a| a.pos)
    }
}

impl<'a> BtContext for DinoBtContext<'a> {
    fn tick_move_to(
        &mut self,
        bb: &mut Blackboard,
        target_key: &str,
        acceptable_radius: f32,
        _direct_move: bool,
        dt: f32,
    ) -> BtStatus {
        let (goal, sprint, new_state) = if target_key == "Target" {
            let Some(tid) = bb.get_object("Target").map(ActorId) else {
                return BtStatus::Failed;
            };
            let Some(pos) = self.actor_pos(tid) else {
                return BtStatus::Failed;
            };
            (pos, true, DinoAiState::AggroPursue)
        } else {
            let Some(pos) = bb.get_vector(target_key) else {
                return BtStatus::Failed;
            };
            let st = if self.ctrl.move_to_order.is_some() {
                DinoAiState::MoveToOrder
            } else {
                DinoAiState::Wander
            };
            (pos, false, st)
        };

        self.ctrl.state = new_state;
        let speed = if sprint {
            self.ctrl.config.move_speed_cm_s * self.ctrl.config.sprint_multiplier
        } else {
            self.ctrl.config.move_speed_cm_s
        };
        let status = self.ctrl.move_along_navmesh(self.nav, goal, acceptable_radius, speed, dt);
        if status == BtStatus::Succeeded && new_state == DinoAiState::MoveToOrder {
            self.ctrl.move_to_order = None;
            bb.set_bool("HasMoveOrder", false);
            self.ctrl.state = DinoAiState::Idle;
        }
        status
    }

    fn tick_custom_task(
        &mut self,
        bb: &mut Blackboard,
        class_name: &str,
        _node_name: &str,
        _params: &HashMap<String, String>,
        dt: f32,
    ) -> BtStatus {
        match class_name {
            "BTTask_DinoFlee" => {
                self.ctrl.state = DinoAiState::Flee;
                bb.set_bool("IsFleeing", true);
                let away = self.ctrl.pos.sub(self.ctrl.flee_threat_pos).normalize_2d_or_zero();
                let dir = if away.length_sq() > 1e-4 { away } else { Vec3::new(1.0, 0.0, 0.0) };
                let desired = self.ctrl.pos.add(dir.scale(self.ctrl.config.flee_distance_cm));
                let query = NavQuery::new(self.nav);
                let filter = QueryFilter::default();
                let ext = Vec3::new(600.0, 600.0, 600.0);
                let flee_goal = query
                    .find_nearest_poly(desired, ext, &filter)
                    .map_or(desired, |np| np.pos);
                let flee_goal = self.ctrl.config.habitat.clamp_position(flee_goal);
                let speed = self.ctrl.config.move_speed_cm_s * self.ctrl.config.sprint_multiplier;
                let _ = self.ctrl.move_along_navmesh(self.nav, flee_goal, 120.0, speed, dt);
                if self.now >= self.ctrl.flee_until_time {
                    // `OnMoveCompleted` (`0x1405cb9c0`): restore any buff flee duration override.
                    self.ctrl.buff_flee_duration_override_s = None;
                    self.ctrl.last_forced_flee_time = -1000.0;
                    bb.set_bool("ShouldFlee", false);
                    bb.set_bool("IsFleeing", false);
                    BtStatus::Succeeded
                } else {
                    BtStatus::InProgress
                }
            }
            "BTTask_AttackTarget" => {
                let Some(tid) = bb.get_object("Target").map(ActorId) else {
                    return BtStatus::Failed;
                };
                let Some(tpos) = self.actor_pos(tid) else {
                    return BtStatus::Failed;
                };
                self.ctrl.state = DinoAiState::Attack;
                self.ctrl.velocity = Vec3::ZERO;
                let to_target = tpos.sub(self.ctrl.pos).normalize_2d_or_zero();
                if to_target.length_sq() > 1e-4 {
                    self.ctrl.forward = to_target;
                    self.ctrl.desired_forward = Some(to_target);
                }
                if self.ctrl.pos.dist(tpos) > self.ctrl.config.attack_range_cm {
                    bb.set_bool("WithinAttackRange", false);
                    return BtStatus::Failed;
                }
                if self.now - self.ctrl.last_attack_time >= self.ctrl.config.attack_interval_s as f64 {
                    self.ctrl.last_attack_time = self.now;
                    self.ctrl.last_executed_attack_time = self.now;
                    self.ctrl.attacks_executed += 1;
                    bb.set_bool("IsAttacking", true);
                    self.attacks_out.push(DinoAttackEvent {
                        attacker: self.ctrl.id,
                        target: tid,
                        damage: self.ctrl.config.attack_damage,
                        time: self.now,
                    });
                }
                BtStatus::InProgress
            }
            "BTTask_DinoFollow" => {
                let Some(fid) = bb.get_object("NavigationTargetActor").map(ActorId) else {
                    return BtStatus::Failed;
                };
                let Some(fpos) = self.actor_pos(fid) else {
                    self.ctrl.state = DinoAiState::Idle;
                    self.ctrl.velocity = Vec3::ZERO;
                    return BtStatus::InProgress;
                };
                let dist_3d = self.ctrl.pos.dist(fpos);
                if dist_3d > self.ctrl.config.tamed_max_follow_distance_cm {
                    self.ctrl.state = DinoAiState::Idle;
                    self.ctrl.velocity = Vec3::ZERO;
                    self.ctrl.active_path.clear();
                    return BtStatus::InProgress;
                }
                let stop_dist = self.ctrl.follow_stopping_distance;
                if self.ctrl.pos.dist_2d(fpos) <= stop_dist {
                    self.ctrl.state = DinoAiState::Idle;
                    self.ctrl.velocity = Vec3::ZERO;
                    self.ctrl.active_path.clear();
                    return BtStatus::InProgress;
                }
                self.ctrl.state = DinoAiState::Follow;
                let speed = if self.ctrl.pos.dist_2d(fpos) > stop_dist * 2.5 {
                    self.ctrl.config.move_speed_cm_s * self.ctrl.config.sprint_multiplier
                } else {
                    self.ctrl.config.move_speed_cm_s
                };
                let _ = self.ctrl.move_along_navmesh(self.nav, fpos, stop_dist, speed, dt);
                BtStatus::InProgress
            }
            "BTTask_GetRandomWanderDestination" => {
                // `APawn::IsWithinTether` (`0x14261c6f0`) + `GetWanderAroundActorDestination`
                // (`0x1405b6cd0`): if outside tether, return to center; else clamp inside tether.
                if let Some(tether) = self.ctrl.tether
                    && tether.is_active()
                    && !tether.is_within(self.ctrl.pos)
                {
                    let center =
                        self.ctrl.config.habitat.clamp_position(tether.center);
                    bb.set_vector("NavigationTargetPoint", center);
                    return BtStatus::Succeeded;
                }
                let query = NavQuery::new(self.nav);
                let filter = QueryFilter::default();
                let ext = Vec3::new(400.0, 400.0, 500.0);
                let raw_dest = if let Some(sp) = query.find_nearest_poly(self.ctrl.pos, ext, &filter)
                {
                    query
                        .find_random_point_around_circle(
                            sp.poly_ref,
                            sp.pos,
                            self.ctrl.config.wander_radius_cm,
                            &filter,
                            &mut self.ctrl.rng,
                        )
                        .map_or(sp.pos, |np| np.pos)
                } else {
                    let ang = self.ctrl.rng.range_f32(0.0, std::f32::consts::TAU);
                    let r = self.ctrl.rng.range_f32(
                        self.ctrl.config.wander_fixed_distance_cm,
                        self.ctrl.config.wander_radius_cm.max(self.ctrl.config.wander_fixed_distance_cm),
                    );
                    Vec3::new(
                        self.ctrl.pos.x + ang.cos() * r,
                        self.ctrl.pos.y + ang.sin() * r,
                        self.ctrl.pos.z,
                    )
                };
                let dest = self.ctrl.tether.map_or(raw_dest, |t| t.clamp_point(raw_dest));
                let dest = self.ctrl.config.habitat.clamp_position(dest);
                bb.set_vector("NavigationTargetPoint", dest);
                BtStatus::Succeeded
            }
            _ => BtStatus::Succeeded,
        }
    }

    fn abort_task(&mut self, bb: &mut Blackboard, _node_name: &str) {
        self.ctrl.active_path.clear();
        self.ctrl.path_waypoint_idx = 0;
        self.ctrl.path_goal = None;
        bb.set_bool("IsAttacking", false);
    }
}

/// Deterministic multi-dino world simulation harness for parity & determinism verification.
#[derive(Clone, Debug)]
pub struct DinoAiWorld {
    pub nav: NavMesh,
    pub stasis: StasisManager,
    pub dinos: Vec<DinoAIController>,
    pub casters: Vec<UnstasisCaster>,
    pub extra_actors: Vec<PerceivableActor>,
    pub time: f64,
    pub attacks: Vec<DinoAttackEvent>,
}

impl DinoAiWorld {
    pub fn new(nav: NavMesh) -> Self {
        Self {
            nav,
            stasis: StasisManager::default(),
            dinos: Vec::new(),
            casters: Vec::new(),
            extra_actors: Vec::new(),
            time: 0.0,
            attacks: Vec::new(),
        }
    }

    /// `APrimalDinoAIController::AddToAggro` (`0x1405b0bf0`) pack/neighbor call-for-help.
    ///
    /// - Wild victim notifies wild neighbors within `aggro_notify_neighbors_range_cm` (`3500 cm`)
    ///   sharing `species_tag` + `team` (or listed in `notify_neighbor_species`).
    /// - Tamed victim notifies tamed neighbors sharing `owner_tribe`.
    /// - Applies linear/power distance falloff `(1.0 - clamp(dist / range, 0, 1))^falloff` and
    ///   `mate_boost_aggro_notify_neighbors_multiplier` (`1.45x`) for opposite-sex same-species
    ///   neighbors.
    /// - Does NOT recurse (`bNotifyNeighbors = false`).
    #[allow(clippy::too_many_arguments)]
    pub fn notify_neighbors_aggro(
        &mut self,
        now: f64,
        caller_idx: usize,
        attacker_id: ActorId,
        attacker_team: TargetingTeam,
        attacker_pos: Vec3,
        base_aggro: f32,
    ) -> usize {
        if base_aggro <= 0.0 || caller_idx >= self.dinos.len() {
            return 0;
        }
        let caller_id = self.dinos[caller_idx].id;
        let caller_pos = self.dinos[caller_idx].pos;
        let caller_team = self.dinos[caller_idx].team;
        let caller_tamed = self.dinos[caller_idx].is_tamed;
        let caller_tribe = self.dinos[caller_idx].owner_tribe;
        let caller_species = self.dinos[caller_idx].config.species_tag;
        let caller_female = self.dinos[caller_idx].is_female;
        let range = self.dinos[caller_idx].config.aggro_notify_neighbors_range_cm;
        let mult = self.dinos[caller_idx].config.aggro_notify_neighbors_multiplier;
        let falloff = self.dinos[caller_idx].config.aggro_notify_neighbors_range_falloff;
        let mate_mult = self.dinos[caller_idx].config.mate_boost_aggro_notify_neighbors_multiplier;
        let extra_species = self.dinos[caller_idx].config.notify_neighbor_species.clone();
        let force_aggro_until = if !caller_tamed
            && self.dinos[caller_idx].config.damaged_force_aggro_interval_s > 0.0
        {
            Some(self.dinos[caller_idx].forced_aggro_until_time)
        } else {
            None
        };

        if range <= 0.0 || mult <= 0.0 {
            return 0;
        }

        let mut notified = 0usize;
        for (idx, neighbor) in self.dinos.iter_mut().enumerate() {
            if idx == caller_idx
                || neighbor.id == caller_id
                || neighbor.id == attacker_id
                || !neighbor.is_alive()
                || neighbor.is_unconscious()
                || neighbor.stasised
                || !neighbor.team.is_hostile_to(attacker_team)
            {
                continue;
            }
            let eligible = if caller_tamed {
                neighbor.is_tamed && caller_tribe.is_some() && neighbor.owner_tribe == caller_tribe
            } else {
                !neighbor.is_tamed
                    && neighbor.team == caller_team
                    && (neighbor.config.species_tag == caller_species
                        || extra_species.contains(&neighbor.config.species_tag))
            };
            if !eligible {
                continue;
            }
            let dist = caller_pos.dist(neighbor.pos);
            if dist >= range {
                continue;
            }
            let dist_scale = (1.0 - (dist / range).clamp(0.0, 1.0)).powf(falloff);
            let same_species_opposite_sex = neighbor.config.species_tag == caller_species
                && neighbor.is_female != caller_female;
            let mate_scale = if same_species_opposite_sex { mate_mult } else { 1.0 };
            let add_amount = base_aggro * mult * dist_scale * mate_scale;
            if add_amount > 0.0 {
                neighbor.add_to_aggro(now, attacker_id, add_amount, false);
                neighbor.perception.notify_damage(
                    now,
                    neighbor.id,
                    attacker_id,
                    attacker_team,
                    attacker_pos,
                    (add_amount * 10.0).max(1.0),
                );
                if let Some(until) = force_aggro_until {
                    neighbor.forced_aggro_until_time = neighbor.forced_aggro_until_time.max(until);
                }
                notified += 1;
            }
        }
        notified
    }

    /// Applies damage to `victim_id` and broadcasts `AddToAggro` neighbor call-for-help.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_damage_with_pack_notify(
        &mut self,
        now: f64,
        victim_id: ActorId,
        attacker_id: ActorId,
        attacker_team: TargetingTeam,
        attacker_pos: Vec3,
        damage: f32,
        torpor_damage: f32,
    ) -> usize {
        let Some(victim_idx) = self.dinos.iter().position(|d| d.id == victim_id) else {
            return 0;
        };
        let aggro_delta = self.dinos[victim_idx].apply_damage(
            now,
            attacker_id,
            attacker_team,
            attacker_pos,
            damage,
            torpor_damage,
        );
        self.notify_neighbors_aggro(
            now,
            victim_idx,
            attacker_id,
            attacker_team,
            attacker_pos,
            aggro_delta,
        )
    }

    /// Advances every dino in deterministic index order by `dt` seconds.
    pub fn step(&mut self, dt: f32) {
        self.time += dt as f64;
        // Snapshot perceivable actors at start of tick so order of dino updates is unbiased.
        let mut actors = Vec::with_capacity(self.extra_actors.len() + self.dinos.len());
        actors.extend_from_slice(&self.extra_actors);
        for d in &self.dinos {
            actors.push(PerceivableActor {
                id: d.id,
                team: d.team,
                pos: d.pos,
                alive: d.is_alive(),
            });
        }

        let mut new_attacks = Vec::new();
        for dino in &mut self.dinos {
            dino.tick(
                self.time,
                dt,
                &self.nav,
                &self.stasis,
                &self.casters,
                &actors,
                &mut new_attacks,
            );
        }

        // Apply attack damage to target dinos and notify pack/tribe neighbors.
        for ev in &new_attacks {
            let attacker_info = self
                .dinos
                .iter()
                .find(|d| d.id == ev.attacker)
                .map(|d| (d.team, d.pos));
            if let Some((ateam, apos)) = attacker_info {
                let _ = self.apply_damage_with_pack_notify(
                    ev.time,
                    ev.target,
                    ev.attacker,
                    ateam,
                    apos,
                    ev.damage,
                    0.0,
                );
            }
        }
        self.attacks.extend(new_attacks);
    }

    /// Deterministic 64-bit FNV-1a digest of every dino's position, state, health, torpor,
    /// active target, and attack count (used to prove identical seeds -> bit-identical simulation).
    pub fn state_hash(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mix = |h: &mut u64, bytes: &[u8]| {
            for &b in bytes {
                *h ^= b as u64;
                *h = h.wrapping_mul(0x0100_0000_01b3);
            }
        };
        for d in &self.dinos {
            mix(&mut h, &d.id.0.to_le_bytes());
            mix(&mut h, &[d.state as u8, d.stasised as u8, d.is_tamed as u8]);
            mix(&mut h, &d.pos.x.to_bits().to_le_bytes());
            mix(&mut h, &d.pos.y.to_bits().to_le_bytes());
            mix(&mut h, &d.pos.z.to_bits().to_le_bytes());
            mix(&mut h, &d.health.to_bits().to_le_bytes());
            mix(&mut h, &d.torpor.to_bits().to_le_bytes());
            mix(&mut h, &d.attacks_executed.to_le_bytes());
            let target = d.blackboard.get_object("Target").unwrap_or(0);
            mix(&mut h, &target.to_le_bytes());
        }
        h
    }
}
