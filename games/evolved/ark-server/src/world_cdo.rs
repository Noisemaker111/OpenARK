//! Cooked-Blueprint CDO ground truth for engrams, dino species/status, and harvest
//! tables — the values the pure-Rust server used to fabricate (flat `cost = 3` engrams,
//! hardcoded species base stats, `rng % 4` harvest yields).
//!
//! Every resolver walks the same `Default__<Class>` inheritance chain as
//! [`crate::item_cdo`]: child package first, first-set-wins per scalar field, native C++
//! defaults at the chain head. Fixed-size status arrays (`MaxStatusValues[12]` and the
//! per-level gains) are the one exception: cooked CDOs serialize them as sparse indexed
//! slots, so they overlay parent-first per slot (the same merge the TS `resolveCdoChain`
//! in `tools/sim/uasset-props.ts` performs), with any per-Blueprint status-subobject
//! override applied last.
//!
//! Species note: a dino Blueprint's status values live either in a separate status
//! component package (`DinoCharacterStatusComponent_BP_<Species>`, referenced by the
//! component subobject export inside the dino package) or directly on that subobject.
//! [`resolve_species_with`] handles both: it resolves the status component's own CDO
//! chain for the base slots, then overlays the dino package's subobject slots.

use crate::item_cdo::{
    class_stem, find_prop, overlay_fixed_f32_slots, package_disk_candidates, parent_stem_and_vpath, pkg_obj_name,
    prop_bool, prop_f32, prop_i32, prop_name_is, prop_object_leaf, prop_object_ref, prop_text, resolve_object_ref_template,
    struct_array_props, struct_prop_props,
};
use ark_gameplay::status::{Stat, StatusSpeciesDefaults};
use ark_movement::config::MovementConfig;
use ark_movement::types::{CapsuleShape, MovementMode};
use ark_package::Package;
use ark_package::props::{Props, RF_CLASS_DEFAULT_OBJECT};
use std::collections::HashMap;
use std::path::PathBuf;

/// What one cooked package says about engram/species/status/harvest classes: the fields
/// its own CDO (and its CDO-owned status/harvest subobjects) set, plus its Blueprint
/// parent. `None`/`[None; 12]` means "not set on this package" — inheritance fills it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorldPackageFacts {
    pub parent_stem: Option<String>,
    pub parent_vpath: Option<String>,
    pub pawn_movement: PawnMovementOverrides,
    pub dino_rider: DinoRiderOverrides,
    // EngramEntry fields.
    pub blueprint_entry: Option<(String, String)>,
    pub required_character_level: Option<i32>,
    pub required_engram_points: Option<i32>,
    pub engram_pre_reqs: Option<Vec<String>>,
    // Species fields (on the dino character CDO).
    pub default_land_mode: Option<MovementMode>,
    pub default_water_mode: Option<MovementMode>,
    pub b_can_be_torpid: Option<bool>,
    pub supports_passenger_seats: Option<bool>,
    pub b_is_water_dino: Option<bool>,
    pub b_is_flyer_dino: Option<bool>,
    pub b_is_amphibious: Option<bool>,
    pub b_can_swim: Option<bool>,
    pub b_flee_when_damaged: Option<bool>,
    pub b_aggro_on_sight: Option<bool>,
    pub targeting_team: Option<i32>,
    pub ai_controller_class_leaf: Option<String>,
    pub dino_name_tag: Option<String>,
    // Mount/saddle species fields (APrimalDinoCharacter CDO + ctor defaults; consumed
    // by mount_rules::can_ride / allow_placing_on_saddle_parent).
    pub b_allow_riding: Option<bool>,
    pub b_rider_dont_require_saddle: Option<bool>,
    pub b_riding_requires_tamed: Option<bool>,
    pub b_cheat_force_tame_ride: Option<bool>,
    pub b_can_ride_latched: Option<bool>,
    pub b_target_everything: Option<bool>,
    pub b_allow_wild_dino_equipment: Option<bool>,
    pub b_supports_saddle_structures: Option<bool>,
    pub b_allow_riding_in_water: Option<bool>,
    pub b_ignore_flier_riding_restrictions: Option<bool>,
    pub b_flyer_allow_riding_in_caves: Option<bool>,
    pub custom_tag: Option<String>,
    pub saddle_item_class: Option<(String, String)>,
    pub allow_riding_max_distance: Option<f32>,
    pub min_stamina_for_rider: Option<f32>,
    pub rider_check_trace_offset: Option<[f32; 3]>,
    // Status component (class reference + sparse fixed-array slots + tamed multiplier),
    // from this package's CDO when it *is* a status component, or from the status
    // subobject export when it is a dino Blueprint (then these are the overrides).
    pub status_component_class: Option<(String, String)>,
    pub status_object_name: Option<String>,
    pub prevent_tamed_stat_replication: Option<bool>,
    pub taming_additions: [Option<f32>; 12],
    pub taming_multipliers: [Option<f32>; 12],
    pub can_level_up_value: [Option<bool>; 12],
    pub max_status_slots: [Option<f32>; 12],
    pub wild_per_level_slots: [Option<f32>; 12],
    pub tamed_per_level_slots: [Option<f32>; 12],
    pub tamed_base_health_mult: Option<f32>,
    // Harvest component entries (own CDO, or owned harvest subobject).
    pub harvest_component_class: Option<(String, String)>,
    pub harvest_entries: Option<Vec<HarvestResourceEntryCdo>>,
    /// Cooked item CDO durability fields (`bUseItemDurability`, `ItemDurability`).
    pub item_durability: Option<f32>,
    pub b_use_item_durability: Option<bool>,
    /// Internal parse priority: a CDO-owned subobject export supplied the status /
    /// harvest class above, so a later plain class property must not overwrite it.
    pub status_from_subobject: bool,
    pub harvest_from_subobject: bool,
}

/// A serialized property type the cooked movement overlay reads.
trait CookedMovementProp: Sized {
    fn read(pkg: &Package, props: &Props, name: &str) -> Option<Self>;
}

impl CookedMovementProp for f32 {
    fn read(pkg: &Package, props: &Props, name: &str) -> Option<Self> {
        find_prop(pkg, props, name).and_then(prop_f32)
    }
}

impl CookedMovementProp for i32 {
    fn read(pkg: &Package, props: &Props, name: &str) -> Option<Self> {
        find_prop(pkg, props, name).and_then(prop_i32)
    }
}

impl CookedMovementProp for bool {
    fn read(pkg: &Package, props: &Props, name: &str) -> Option<Self> {
        find_prop(pkg, props, name).and_then(prop_bool)
    }
}

impl CookedMovementProp for ark_movement::math::Rotator {
    /// `FRotator` is an immutable struct: `Pitch`, `Yaw`, `Roll` as three floats.
    fn read(pkg: &Package, props: &Props, name: &str) -> Option<Self> {
        let ark_package::props::Value::Binary(bytes) = &find_prop(pkg, props, name)?.value else {
            return None;
        };
        let float = |i: usize| Some(f32::from_le_bytes(bytes.get(i * 4..i * 4 + 4)?.try_into().ok()?));
        Some(Self::new(float(0)?, float(1)?, float(2)?))
    }
}

impl CookedMovementProp for MovementMode {
    /// `TEnumAsByte<EMovementMode>`: the enumerator name, or the raw byte.
    fn read(pkg: &Package, props: &Props, name: &str) -> Option<Self> {
        use ark_package::props::Value;
        let index = match find_prop(pkg, props, name)?.value {
            Value::Enum(n) | Value::Name(n) => {
                ["MOVE_None", "MOVE_Walking", "MOVE_Falling", "MOVE_Swimming", "MOVE_Flying", "MOVE_Custom"]
                    .iter()
                    .position(|e| *e == pkg.name(n))?
            }
            Value::Byte(b) => usize::from(b),
            _ => return None,
        };
        [
            MovementMode::None,
            MovementMode::Walking,
            MovementMode::Falling,
            MovementMode::Swimming,
            MovementMode::Flying,
            MovementMode::Custom,
        ]
        .get(index)
        .copied()
    }
}

macro_rules! cooked_movement_overrides {
    (
        component { $($field:ident: $ty:ty = $prop:literal),+ $(,)? }
        actor { $($afield:ident: $aty:ty = $aprop:literal),+ $(,)? }
    ) => {
        /// What one cooked pawn package serializes over its parent: the `CharMoveComp`
        /// subobject's `UCharacterMovementComponent`/`UShooterCharacterMovement` UPROPERTYs,
        /// the `CollisionCylinder` capsule size, and the actor CDO's movement UPROPERTYs.
        /// `None` means the package does not set the property.
        #[derive(Clone, Debug, Default, PartialEq)]
        pub struct PawnMovementOverrides {
            pub capsule_radius: Option<f32>,
            pub capsule_half_height: Option<f32>,
            /// `APrimalCharacter::RunningSpeedModifier` on the actor CDO.
            pub running_speed_modifier: Option<f32>,
            $(pub $field: Option<$ty>,)+
            $(pub $afield: Option<$aty>,)+
        }

        impl PawnMovementOverrides {
            fn read_movement_component(&mut self, pkg: &Package, props: &Props) {
                $(self.$field = <$ty as CookedMovementProp>::read(pkg, props, $prop);)+
            }

            fn read_actor(&mut self, pkg: &Package, props: &Props) {
                self.running_speed_modifier = f32::read(pkg, props, "RunningSpeedModifier");
                $(self.$afield = <$aty as CookedMovementProp>::read(pkg, props, $aprop);)+
            }

            /// Overlays the properties this package sets onto its parent's values.
            pub(crate) fn apply(&self, config: &mut MovementConfig, capsule: &mut CapsuleShape) {
                $(if let Some(value) = self.$field { config.$field = value; })+
                $(if let Some(value) = self.$afield { config.$afield = value; })+
                if let Some(radius) = self.capsule_radius {
                    capsule.radius = radius;
                }
                if let Some(half_height) = self.capsule_half_height {
                    capsule.half_height = half_height;
                }
            }
        }
    };
}

cooked_movement_overrides! {
    component {
        gravity_scale: f32 = "GravityScale",
        max_step_height: f32 = "MaxStepHeight",
        jump_z_velocity: f32 = "JumpZVelocity",
        jump_off_jump_z_factor: f32 = "JumpOffJumpZFactor",
        walkable_floor_z: f32 = "WalkableFloorZ",
        ground_friction: f32 = "GroundFriction",
        max_walk_speed: f32 = "MaxWalkSpeed",
        max_walk_speed_crouched: f32 = "MaxWalkSpeedCrouched",
        max_walk_speed_prone: f32 = "MaxWalkSpeedProne",
        max_custom_movement_speed: f32 = "MaxCustomMovementSpeed",
        max_swim_speed: f32 = "MaxSwimSpeed",
        max_fly_speed: f32 = "MaxFlySpeed",
        max_speed_multiplier: f32 = "MaxSpeedMultiplier",
        max_acceleration: f32 = "MaxAcceleration",
        braking_deceleration_walking: f32 = "BrakingDecelerationWalking",
        braking_deceleration_falling: f32 = "BrakingDecelerationFalling",
        braking_deceleration_swimming: f32 = "BrakingDecelerationSwimming",
        braking_deceleration_flying: f32 = "BrakingDecelerationFlying",
        air_control: f32 = "AirControl",
        air_control_boost_multiplier: f32 = "AirControlBoostMultiplier",
        air_control_boost_velocity_threshold: f32 = "AirControlBoostVelocityThreshold",
        falling_lateral_friction: f32 = "FallingLateralFriction",
        crouched_half_height: f32 = "CrouchedHalfHeight",
        prone_half_height: f32 = "ProneHalfHeight",
        buoyancy: f32 = "Buoyancy",
        perch_radius_threshold: f32 = "PerchRadiusThreshold",
        perch_additional_height: f32 = "PerchAdditionalHeight",
        max_out_of_water_step_height: f32 = "MaxOutOfWaterStepHeight",
        out_of_water_z: f32 = "OutofWaterZ",
        mass: f32 = "Mass",
        backwards_max_speed_multiplier: f32 = "BackwardsMaxSpeedMultiplier",
        backwards_movement_dot_threshold: f32 = "BackwardsMovementDotThreshold",
        reduce_backwards_movement: bool = "bReduceBackwardsMovement",
        max_simulation_time_step: f32 = "MaxSimulationTimeStep",
        max_simulation_iterations: i32 = "MaxSimulationIterations",
        ledge_check_threshold: f32 = "LedgeCheckThreshold",
        jump_out_of_water_pitch: f32 = "JumpOutOfWaterPitch",
        minimum_impulse_to_apply: f32 = "MinimumImpulseToApply",
        max_impulse_velocity_magnitude: f32 = "MaxImpulseVelocityMagnitude",
        max_impulse_velocity_z: f32 = "MaxImpulseVelocityZ",
        default_land_movement_mode: MovementMode = "DefaultLandMovementMode",
        default_water_movement_mode: MovementMode = "DefaultWaterMovementMode",
        maintain_horizontal_ground_velocity: bool = "bMaintainHorizontalGroundVelocity",
        can_walk_off_ledges: bool = "bCanWalkOffLedges",
        can_walk_off_ledges_when_crouching: bool = "bCanWalkOffLedgesWhenCrouching",
        always_check_floor: bool = "bAlwaysCheckFloor",
        use_flat_base_for_floor_checks: bool = "bUseFlatBaseForFloorChecks",
        force_max_accel: bool = "bForceMaxAccel",
        requested_move_use_acceleration: bool = "bRequestedMoveUseAcceleration",
        prevent_exiting_water: bool = "bPreventExitingWater",
        prevent_entering_water: bool = "bPreventEnteringWater",
        prevent_water_surface_hopping: bool = "bPreventWaterSurfaceHopping",
        prevent_water_hopping_plane_offset: f32 = "PreventWaterHoppingPlaneOffset",
        enable_swimming_outside_of_water: bool = "bEnableSwimmingOutsideOfWater",
        can_slide: bool = "bCanSlide",
        prevent_sliding_while_falling: bool = "bPreventSlidingWhileFalling",
        prevent_adding_impulse: bool = "bPreventAddingImpulse",
        allow_impact_deflection: bool = "bAllowImpactDeflection",
        water_base_only: bool = "bWaterBaseOnly",
        allow_water_walking: bool = "bAllowWaterWalking",
        slip_off_ledges: bool = "bSlipOffLedges",
        ledge_slip_push_velocity: f32 = "LedgeSlipPushVelocity",
        ledge_slip_velocity_buildup_multiplier: f32 = "LedgeSlipVelocityBuildUpMultiplier",
        ledge_slip_capsule_radius_multiplier: f32 = "LedgeSlipCapsuleRadiusMultiplier",
        acceleration_follows_rotation: bool = "bAccelerationFollowsRotation",
        acceleration_follows_rotation_min_dot: f32 = "AccelerationFollowsRotationMinDot",
        swimming_accel_z_multiplier: f32 = "SwimmingAccelZMultiplier",
        tamed_swimming_accel_z_multiplier: f32 = "TamedSwimmingAccelZMultiplier",
        landed_prevent_requested_move_interval: f32 = "LandedPreventRequestedMoveInterval",
        landed_prevent_requested_move_min_vel: f32 = "LandedPreventRequestedMoveMinVelocityMagnitude",
        rotation_rate: ark_movement::math::Rotator = "RotationRate",
        orient_rotation_to_movement: bool = "bOrientRotationToMovement",
        use_controller_desired_rotation: bool = "bUseControllerDesiredRotation",
        use_rotation_acceleration: bool = "bUseRotationAcceleration",
        ignore_rotation_acceleration_when_swimming: bool = "bIgnoreRotationAccelerationWhenSwimming",
        rotation_acceleration: f32 = "RotationAcceleration",
        rotation_braking: f32 = "RotationBraking",
        angle_to_start_rotation_braking: f32 = "AngleToStartRotationBraking",
        zero_pitch_when_no_acceleration: bool = "bZeroPitchWhenNoAcceleration",
        prevent_zero_pitch_and_roll_while_falling: bool = "bPreventZeroPitchAndRollWhileFalling",
    }
    actor {
        water_submerged_depth_threshold: f32 = "WaterSubmergedDepthThreshold",
        max_drag_movement_speed: f32 = "MaxDragMovementSpeed",
    }
}

macro_rules! cooked_dino_rider_overrides {
    ($($field:ident: $ty:ty = $prop:literal),+ $(,)?) => {
        /// What one cooked dino package sets on its actor CDO among the fields a ridden dino
        /// reads in `APrimalDinoCharacter::SetRider`, `APrimalCharacter::IsRunning` and the
        /// `GetRunningSpeedModifier` / `GetMaxSpeedModifier` overrides. `None` (or a `None`
        /// slot) means the package does not set it.
        #[derive(Clone, Debug, Default, PartialEq)]
        pub struct DinoRiderOverrides {
            $(pub $field: Option<$ty>,)+
            /// `GenderSpeedMultipliers[2]`: a static array serializes one tagged property
            /// per overridden slot, the tag index naming the slot.
            pub gender_speed_multipliers: [Option<f32>; 2],
        }

        impl DinoRiderOverrides {
            fn read(&mut self, pkg: &Package, props: &Props) {
                $(self.$field = <$ty as CookedMovementProp>::read(pkg, props, $prop);)+
                for p in &props.props {
                    if prop_name_is(pkg, p, "GenderSpeedMultipliers")
                        && let Some(slot) = usize::try_from(p.index).ok().filter(|&i| i < 2)
                    {
                        self.gender_speed_multipliers[slot] = prop_f32(p);
                    }
                }
            }

            /// Overlays the properties this package sets onto its parent's values.
            pub(crate) fn apply(&self, defaults: &mut crate::pawn_movement::DinoRiderDefaults) {
                $(if let Some(value) = self.$field { defaults.$field = value; })+
                for (slot, value) in self.gender_speed_multipliers.iter().enumerate() {
                    if let Some(value) = value {
                        defaults.gender_speed_multipliers[slot] = *value;
                    }
                }
            }
        }
    };
}

cooked_dino_rider_overrides! {
    rider_jump_toggles_flight: bool = "bRiderJumpTogglesFlight",
    flyer_prevent_rider_auto_fly: bool = "bFlyerPreventRiderAutoFly",
    can_run: bool = "bCanRun",
    allow_run: bool = "bAllowRun",
    only_allow_running_while_flying: bool = "bOnlyAllowRunningWhileFlying",
    prevent_running_while_walking: bool = "bPreventRunningWhileWalking",
    allow_running_while_swimming: bool = "bAllowRunningWhileSwimming",
    is_running_check_ignore_velocity: bool = "bIsRunningCheckIgnoreVelocity",
    is_water_dino: bool = "bIsWaterDino",
    is_flyer_dino: bool = "bIsFlyerDino",
    flying_or_water_dino_prevent_backwards_run: bool = "bFlyingOrWaterDinoPreventBackwardsRun",
    run_min_velocity_rot_dot: f32 = "RunMinVelocityRotDot",
    running_max_desired_rot_delta: f32 = "RunningMaxDesiredRotDelta",
    extra_max_speed_modifier: f32 = "ExtraMaxSpeedModifier",
    prevent_immobilization: bool = "bPreventImmobilization",
    rider_max_speed_modifier: f32 = "RiderMaxSpeedModifier",
    rider_extra_max_speed_modifier: f32 = "RiderExtraMaxSpeedModifier",
    rider_max_run_speed_modifier: f32 = "RiderMaxRunSpeedModifier",
    extra_tamed_speed_multiplier: f32 = "ExtraTamedSpeedMultiplier",
    extra_untamed_speed_multiplier: f32 = "ExtraUnTamedSpeedMultiplier",
    baby_speed_multiplier: f32 = "BabySpeedMultiplier",
    baby_age: f32 = "BabyAge",
    untamed_walking_speed_modifier: f32 = "UntamedWalkingSpeedModifier",
    tamed_walking_speed_modifier: f32 = "TamedWalkingSpeedModifier",
    untamed_running_speed_modifier: f32 = "UntamedRunningSpeedModifier",
    tamed_running_speed_modifier: f32 = "TamedRunningSpeedModifier",
    flying_run_speed_modifier: f32 = "FlyingRunSpeedModifier",
    swimming_run_speed_modifier: f32 = "SwimmingRunSpeedModifier",
    riding_swimming_run_speed_modifier: f32 = "RidingSwimmingRunSpeedModifier",
    flyer_allow_flying_with_explosive: bool = "bFlyerAllowFlyingWithExplosive",
    is_boss_dino: bool = "bIsBossDino",
    flyer_attached_explosive_speed_multiplier: f32 = "FlyerAttachedExplosiveSpeedMultiplier",
    charge_speed_multiplier: f32 = "ChargeSpeedMultiplier",
    scale_extra_running_speed_modifier: bool = "bScaleExtraRunningSpeedModifier",
    extra_running_speed_modifier: f32 = "ExtraRunningSpeedModifier",
    use_bp_custom_modifier_max_speed: bool = "bUseBP_CustomModifier_MaxSpeed",
    wild_random_scale: f32 = "WildRandomScale",
}

/// Resolved engram facts for one `EngramEntry_*` class.
#[derive(Clone, Debug, PartialEq)]
pub struct EngramCdoFacts {
    pub engram_class: String,
    /// `BluePrintEntry` item class `(package_path, class_name)`.
    pub item_class: Option<(String, String)>,
    pub required_character_level: i32,
    pub required_engram_points: i32,
    /// Prerequisite engram class/object leaf names (`EngramGroup` / pre-req arrays).
    pub required_engram_pre_reqs: Vec<String>,
}

impl EngramCdoFacts {
    /// Native defaults when no cooked package is reachable (level 1, 0 points).
    pub fn default_for(engram_class: &str) -> Self {
        Self {
            engram_class: engram_class.to_string(),
            item_class: None,
            required_character_level: 1,
            required_engram_points: 0,
            required_engram_pre_reqs: Vec::new(),
        }
    }
}

/// Resolved species facts for one dino Blueprint class, with its status component's
/// arrays fully overlaid.
#[derive(Clone, Debug, PartialEq)]
pub struct SpeciesCdoFacts {
    pub species_class: String,
    pub default_land_mode: Option<MovementMode>,
    pub default_water_mode: Option<MovementMode>,
    pub can_be_torpid: bool,
    pub supports_passenger_seats: bool,
    pub prevent_tamed_stat_replication: bool,
    pub taming_additions: [Option<f32>; 12],
    pub taming_multipliers: [Option<f32>; 12],
    pub can_level_up_value: [Option<bool>; 12],
    pub is_water_dino: bool,
    pub is_flyer_dino: bool,
    pub is_amphibious: bool,
    pub aggro_on_sight: bool,
    pub flee_when_damaged: bool,
    /// Exact `DinoCharacterStatus_BP_*_C` component class `(package_path, class_name)`
    /// (from this package's status subobject export or a class property), so replication
    /// can attach the exact Stock subobject.
    pub status_component_class: Option<(String, String)>,
    /// Exact status subobject name in the dino package (e.g. `MyCharacterStatusComponent`).
    pub status_object_name: Option<String>,
    pub max_status_values: [f32; 12],
    pub wild_per_level: [f32; 12],
    pub tamed_per_level: [f32; 12],
    pub tamed_base_health_mult: f32,
    // Mount/saddle fields resolved with native ctor defaults applied (stock
    // `APrimalDinoCharacter` ctor: `AllowRidingMaxDistance=100.0`,
    // `bRidingRequiresTamed=true`, `bAllowRidingInWater=true`, everything else false).
    pub b_allow_riding: bool,
    pub b_rider_dont_require_saddle: bool,
    pub b_riding_requires_tamed: bool,
    pub b_cheat_force_tame_ride: bool,
    pub b_can_ride_latched: bool,
    pub b_target_everything: bool,
    pub b_allow_wild_dino_equipment: bool,
    pub b_supports_saddle_structures: bool,
    pub b_allow_riding_in_water: bool,
    pub b_ignore_flier_riding_restrictions: bool,
    pub b_flyer_allow_riding_in_caves: bool,
    /// Owner `CustomTag` name (e.g. Para BP sets `Parasaur`; stock `CanRide` special-cases
    /// `Managarmr`, and saddle `EquipRequiresExplicitOwnerTags` matches against it).
    pub custom_tag: String,
    /// Species `SaddleItemClass` `(package_path, class_name)` when the BP sets it.
    pub saddle_item_class: Option<(String, String)>,
    pub allow_riding_max_distance: f32,
    pub min_stamina_for_rider: f32,
    pub rider_check_trace_offset: [f32; 3],
}

/// A resolved species contributes a saddle/platform mount surface: stock
/// `bSupportsSaddleStructures` (platform saddles, rafts) — the raft BP sets it (with
/// `bRiderDontRequireSaddle`) because a raft is crewed, not saddled.
pub fn is_platform_base_class(class_name: &str) -> bool {
    crate::cdo_compiler::stem_has_any_token(
        class_name,
        &["raft", "platform_saddle", "platformsaddle"],
    )
}

impl SpeciesCdoFacts {
    /// UCharacterMovementComponent::SetDefaultMovementMode (0x24b3e90)
    /// selects the land default unless the pawn is swimming in a water volume.
    /// A flying movement mode alone does not imply the dino flight flag.
    pub(crate) fn default_movement_mode(&self, swimming: bool) -> MovementMode {
        if swimming {
            self.default_water_mode.unwrap_or(MovementMode::Swimming)
        } else {
            self.default_land_mode.unwrap_or(MovementMode::Walking)
        }
    }

    /// Defaults when no cooked package is reachable (all flags false, arrays zero,
    /// `tamed_base_health_mult = 1.0`).
    pub fn default_for(species_class: &str) -> Self {
        Self {
            species_class: species_class.to_string(),
            default_land_mode: None,
            default_water_mode: None,
            can_be_torpid: true,
            supports_passenger_seats: false,
            prevent_tamed_stat_replication: false,
            taming_additions: [None; 12],
            taming_multipliers: [None; 12],
            can_level_up_value: [None; 12],
            is_water_dino: false,
            is_flyer_dino: false,
            is_amphibious: false,
            aggro_on_sight: false,
            flee_when_damaged: false,
            status_component_class: None,
            status_object_name: None,
            max_status_values: [0.0; 12],
            wild_per_level: [0.0; 12],
            tamed_per_level: [0.0; 12],
            tamed_base_health_mult: 1.0,
            b_allow_riding: false,
            b_rider_dont_require_saddle: false,
            b_riding_requires_tamed: true,
            b_cheat_force_tame_ride: false,
            b_can_ride_latched: false,
            b_target_everything: false,
            b_allow_wild_dino_equipment: false,
            b_supports_saddle_structures: false,
            b_allow_riding_in_water: true,
            b_ignore_flier_riding_restrictions: false,
            b_flyer_allow_riding_in_caves: false,
            custom_tag: String::new(),
            saddle_item_class: None,
            allow_riding_max_distance: 100.0,
            min_stamina_for_rider: 0.0,
            rider_check_trace_offset: [0.0; 3],
        }
    }
}

/// One `HarvestResourceEntries` element (`FHarvestResourceEntry`-shaped struct).
#[derive(Clone, Debug, PartialEq)]
pub struct HarvestResourceEntryCdo {
    /// `ResourceItem` item class `(package_path, class_name)`.
    pub resource_item: Option<(String, String)>,
    pub resource_quantity_multiplier: f32,
    pub resource_weight: f32,
    pub b_give_to_inventory: bool,
}

/// Resolved harvest table for one harvest component class.
#[derive(Clone, Debug, PartialEq)]
pub struct HarvestCdoFacts {
    pub component_class: String,
    pub entries: Vec<HarvestResourceEntryCdo>,
}

/// Resolved cooked item durability facts for one `PrimalItem*` class.
#[derive(Clone, Debug, PartialEq)]
pub struct ItemDurabilityCdoFacts {
    pub class_name: String,
    pub use_item_durability: Option<bool>,
    pub item_durability: Option<f32>,
}

impl HarvestCdoFacts {
    /// Empty table when no cooked package is reachable.
    pub fn default_for(component_class: &str) -> Self {
        Self {
            component_class: component_class.to_string(),
            entries: Vec::new(),
        }
    }
}

/// Applies one CDO property stream's engram/species/status/harvest fields to `facts`.
fn apply_world_props(pkg: &Package, props: &Props, facts: &mut WorldPackageFacts) {
    for p in &props.props {
        if prop_name_is(pkg, p, "BluePrintEntry") || prop_name_is(pkg, p, "BlueprintEntry") {
            facts.blueprint_entry = prop_object_ref(pkg, p);
        } else if prop_name_is(pkg, p, "RequiredCharacterLevel") {
            facts.required_character_level = prop_i32(p);
        } else if prop_name_is(pkg, p, "RequiredEngramPoints") {
            facts.required_engram_points = prop_i32(p);
        } else if prop_name_is(pkg, p, "EngramGroup") {
            if facts.engram_pre_reqs.is_none()
                && let Some(leaf) = prop_object_leaf(pkg, p)
            {
                facts.engram_pre_reqs = Some(vec![leaf]);
            }
        } else if prop_name_is(pkg, p, "RequiredEngramPreReqs")
            || prop_name_is(pkg, p, "EngramPreReqs")
            || prop_name_is(pkg, p, "PrerequisiteEngrams")
            || prop_name_is(pkg, p, "RequiredPreReqEngrams")
        {
            if facts.engram_pre_reqs.is_none()
                && let ark_package::props::Value::Array(items) = &p.value
            {
                facts.engram_pre_reqs = Some(
                    items
                        .iter()
                        .filter_map(|item| match item {
                            ark_package::props::Value::Object(idx) if *idx != 0 => pkg_obj_name(pkg, *idx),
                            ark_package::props::Value::Name(n) => Some(pkg.name(*n)),
                            ark_package::props::Value::Str(s) => Some(s.to_string_lossy()),
                            _ => None,
                        })
                        .collect(),
                );
            }
        } else if prop_name_is(pkg, p, "bSupportsPassengerSeats") {
            facts.supports_passenger_seats = prop_bool(p);
        } else if prop_name_is(pkg, p, "bCanBeTorpid") {
            facts.b_can_be_torpid = prop_bool(p);
        } else if prop_name_is(pkg, p, "bIsWaterDino") || prop_name_is(pkg, p, "bIsWaterCreature") {
            facts.b_is_water_dino = prop_bool(p);
        } else if prop_name_is(pkg, p, "bIsFlyerDino") || prop_name_is(pkg, p, "bIsFlyer") {
            facts.b_is_flyer_dino = prop_bool(p);
        } else if prop_name_is(pkg, p, "bIsAmphibious") {
            facts.b_is_amphibious = prop_bool(p);
        } else if prop_name_is(pkg, p, "bCanSwim") {
            facts.b_can_swim = prop_bool(p);
        } else if prop_name_is(pkg, p, "bFleeWhenDamaged") {
            facts.b_flee_when_damaged = prop_bool(p);
        } else if prop_name_is(pkg, p, "bAggroOnSight") || prop_name_is(pkg, p, "bAggroOnSightWhenSeen") {
            facts.b_aggro_on_sight = prop_bool(p);
        } else if prop_name_is(pkg, p, "TargetingTeam") {
            facts.targeting_team = prop_i32(p);
        } else if prop_name_is(pkg, p, "AIControllerClass") || prop_name_is(pkg, p, "DinoAIControllerClass") {
            facts.ai_controller_class_leaf = prop_object_leaf(pkg, p);
        } else if prop_name_is(pkg, p, "DinoNameTag") {
            facts.dino_name_tag = prop_text(pkg, p);
        } else if prop_name_is(pkg, p, "bAllowRiding") {
            facts.b_allow_riding = prop_bool(p);
        } else if prop_name_is(pkg, p, "bRiderDontRequireSaddle") {
            facts.b_rider_dont_require_saddle = prop_bool(p);
        } else if prop_name_is(pkg, p, "bRidingRequiresTamed") {
            facts.b_riding_requires_tamed = prop_bool(p);
        } else if prop_name_is(pkg, p, "bCheatForceTameRide") {
            facts.b_cheat_force_tame_ride = prop_bool(p);
        } else if prop_name_is(pkg, p, "bCanRideLatched") {
            facts.b_can_ride_latched = prop_bool(p);
        } else if prop_name_is(pkg, p, "bTargetEverything") {
            facts.b_target_everything = prop_bool(p);
        } else if prop_name_is(pkg, p, "bAllowWildDinoEquipment") {
            facts.b_allow_wild_dino_equipment = prop_bool(p);
        } else if prop_name_is(pkg, p, "bSupportsSaddleStructures") {
            facts.b_supports_saddle_structures = prop_bool(p);
        } else if prop_name_is(pkg, p, "bAllowRidingInWater") {
            facts.b_allow_riding_in_water = prop_bool(p);
        } else if prop_name_is(pkg, p, "bIgnoreFlierRidingRestrictions") {
            facts.b_ignore_flier_riding_restrictions = prop_bool(p);
        } else if prop_name_is(pkg, p, "bFlyerAllowRidingInCaves") {
            facts.b_flyer_allow_riding_in_caves = prop_bool(p);
        } else if prop_name_is(pkg, p, "CustomTag") {
            facts.custom_tag = prop_text(pkg, p);
        } else if prop_name_is(pkg, p, "SaddleItemClass") {
            facts.saddle_item_class = prop_object_ref(pkg, p);
        } else if prop_name_is(pkg, p, "AllowRidingMaxDistance") {
            facts.allow_riding_max_distance = prop_f32(p);
        } else if prop_name_is(pkg, p, "MinStaminaForRider") {
            facts.min_stamina_for_rider = prop_f32(p);
        } else if prop_name_is(pkg, p, "RiderCheckTraceOffset") {
            if let Some(s) = struct_prop_props(pkg, p) {
                let axis = |name: &str| find_prop(pkg, &s, name).and_then(prop_f32).unwrap_or(0.0);
                facts.rider_check_trace_offset = Some([axis("X"), axis("Y"), axis("Z")]);
            }
        } else if prop_name_is(pkg, p, "CharacterStatusComponentClass") || prop_name_is(pkg, p, "StatusComponentClass") {
            if !facts.status_from_subobject {
                facts.status_component_class = prop_object_ref(pkg, p);
            }
        } else if prop_name_is(pkg, p, "TamedBaseHealthMultiplier") {
            facts.tamed_base_health_mult = prop_f32(p);
        } else if prop_name_is(pkg, p, "ItemDurability") {
            if let Some(v) = prop_f32(p)
                && v.is_finite()
                && v > 0.0
            {
                facts.item_durability = Some(v);
            }
        } else if prop_name_is(pkg, p, "bUseItemDurability") {
            facts.b_use_item_durability = prop_bool(p);
        }
    }
    apply_status_props(pkg, props, facts);
    apply_harvest_props(pkg, props, facts);
}

/// Sparse fixed-array status slots + tamed multiplier from a property stream.
fn apply_status_props(pkg: &Package, props: &Props, facts: &mut WorldPackageFacts) {
    if let Some(p) = find_prop(pkg, props, "bPreventTamedStatReplication") {
        facts.prevent_tamed_stat_replication = prop_bool(p);
    }
    overlay_fixed_f32_slots(pkg, props, "TamingMaxStatAdditions", &mut facts.taming_additions);
    overlay_fixed_f32_slots(pkg, props, "TamingMaxStatMultipliers", &mut facts.taming_multipliers);
    overlay_fixed_bool_slots(pkg, props, "CanLevelUpValue", &mut facts.can_level_up_value);
    overlay_fixed_f32_slots(pkg, props, "MaxStatusValues", &mut facts.max_status_slots);
    overlay_fixed_f32_slots(pkg, props, "AmountMaxGainedPerLevelUpValue", &mut facts.wild_per_level_slots);
    overlay_fixed_f32_slots(pkg, props, "AmountMaxGainedPerLevelUpValueTamed", &mut facts.tamed_per_level_slots);
    if find_prop(pkg, props, "TamedBaseHealthMultiplier").is_some() {
        facts.tamed_base_health_mult = find_prop(pkg, props, "TamedBaseHealthMultiplier").and_then(prop_f32);
    }
}

/// `HarvestResourceEntries` (preferred) or `BaseHarvestResourceEntries` from a stream.
fn apply_harvest_props(pkg: &Package, props: &Props, facts: &mut WorldPackageFacts) {
    if facts.harvest_entries.is_some() {
        return;
    }
    let Some(p) = find_prop(pkg, props, "HarvestResourceEntries").or_else(|| find_prop(pkg, props, "BaseHarvestResourceEntries")) else {
        return;
    };
    facts.harvest_entries = Some(
        struct_array_props(pkg, &p.value)
            .iter()
            .map(|s| parse_harvest_entry(pkg, s))
            .collect(),
    );
}

/// Parses one harvest struct element. Absent fields take the multiplicative/neutral
/// values (`ResourceQuantityMultiplier` absent = `1.0`, weight `0.0`); `bGiveToInventory`
/// absent defaults to `true` (the stock struct default: harvested resources go to the
/// inventory unless the entry says otherwise).
fn parse_harvest_entry(pkg: &Package, s: &Props) -> HarvestResourceEntryCdo {
    let resource_item = find_prop(pkg, s, "ResourceItem")
        .or_else(|| find_prop(pkg, s, "ResourceItemType"))
        .and_then(|p| prop_object_ref(pkg, p));
    HarvestResourceEntryCdo {
        resource_item,
        resource_quantity_multiplier: find_prop(pkg, s, "ResourceQuantityMultiplier").and_then(prop_f32).unwrap_or(1.0),
        resource_weight: find_prop(pkg, s, "ResourceWeight").and_then(prop_f32).unwrap_or(0.0),
        b_give_to_inventory: find_prop(pkg, s, "bGiveToInventory").and_then(prop_bool).unwrap_or(true),
    }
}

/// Extracts [`WorldPackageFacts`] from cooked `.uasset` bytes: the CDO export's own
/// properties, the CDO-owned status/harvest subobject exports' properties, and the
/// `BlueprintGeneratedClass` super chain head.
pub fn parse_world_package_facts(bytes: &[u8]) -> Option<WorldPackageFacts> {
    let pkg = Package::read(bytes).ok()?;
    Some(world_package_facts(&pkg, bytes))
}

/// Reuse the parsed header when extracting several sets of facts from the same bytes.
pub(crate) fn world_package_facts(pkg: &Package, bytes: &[u8]) -> WorldPackageFacts {
    let mut facts = WorldPackageFacts::default();
    let (parent_stem, parent_vpath) = parent_stem_and_vpath(pkg);
    // UPrimalCharacterStatusComponent ctor 0055f0de..0055f1f5 initializes
    // health through water to 100. Only seed a chain that reaches native
    // status, so an absent asset still uses the existing species fallback.
    if parent_stem.as_deref() == Some("primaldinostatuscomponent") {
        facts.max_status_slots[..6].fill(Some(100.0));
    }
    facts.parent_stem = parent_stem;
    facts.parent_vpath = parent_vpath;
    let cdo_idx = pkg
        .exports
        .iter()
        .position(|e| e.object_flags & RF_CLASS_DEFAULT_OBJECT != 0)
        .map(|i| i as i32 + 1);
    for exp in &pkg.exports {
        let is_cdo = exp.object_flags & RF_CLASS_DEFAULT_OBJECT != 0;
        let is_subobject = cdo_idx.is_some_and(|c| exp.outer == c);
        if !is_cdo && !is_subobject {
            continue;
        }
        let Ok(data) = pkg.export_data(bytes, exp) else {
            continue;
        };
        let Ok(body) = pkg.read_body(data, exp.class, exp.object_flags) else {
            continue;
        };
        let Some(props) = body.props else {
            continue;
        };
        if is_cdo {
            apply_world_props(pkg, &props, &mut facts);
            facts.pawn_movement.read_actor(pkg, &props);
            facts.dino_rider.read(pkg, &props);
        } else {
            let obj_name = pkg.name(exp.object_name);
            let class_leaf = pkg_obj_name(pkg, exp.class).unwrap_or_default();
            if obj_name == "CharMoveComp" {
                facts.pawn_movement.read_movement_component(pkg, &props);
                facts.default_land_mode = facts.pawn_movement.default_land_movement_mode;
                facts.default_water_mode = facts.pawn_movement.default_water_movement_mode;
            }
            if obj_name == "CollisionCylinder" && class_leaf == "CapsuleComponent" {
                facts.pawn_movement.capsule_radius = find_prop(pkg, &props, "CapsuleRadius").and_then(prop_f32);
                facts.pawn_movement.capsule_half_height = find_prop(pkg, &props, "CapsuleHalfHeight").and_then(prop_f32);
            }
            let hay = format!("{obj_name} {class_leaf}");
            if crate::cdo_compiler::name_has_any_token(&hay, &["statuscomponent", "characterstatus"]) {
                if !facts.status_from_subobject {
                    facts.status_component_class = resolve_object_ref_template(pkg, exp.class);
                }
                facts.status_from_subobject = true;
                facts.status_object_name = Some(obj_name.clone());
                apply_status_props(pkg, &props, &mut facts);
            }
            if crate::cdo_compiler::name_has_token(&hay, "harvest") {
                if !facts.harvest_from_subobject {
                    facts.harvest_component_class = resolve_object_ref_template(pkg, exp.class);
                }
                facts.harvest_from_subobject = true;
                apply_harvest_props(pkg, &props, &mut facts);
            }
        }
    }
    // A construction-script component belongs to the generated class, not
    // the CDO. Follow the SCS link so the variable name and overrides come
    // from the same template. Never combine unrelated status components.
    if !facts.status_from_subobject {
        let mut templates = pkg.exports.iter().filter_map(|node| {
            if pkg_obj_name(pkg, node.class)?.as_str() != "SCS_Node" {
                return None;
            }
            let data = pkg.export_data(bytes, node).ok()?;
            let props = pkg.read_body(data, node.class, node.object_flags).ok()?.props?;
            let ark_package::props::Value::Object(index) = find_prop(pkg, &props, "ComponentTemplate")?.value else {
                return None;
            };
            let template = pkg.exports.get(usize::try_from(index).ok()?.checked_sub(1)?)?;
            let class = resolve_object_ref_template(pkg, template.class)?;
            if !crate::cdo_compiler::is_status_component_class_name(&class.1) {
                return None;
            }
            let name = prop_text(pkg, find_prop(pkg, &props, "VariableName")?)?;
            Some((template, class, name))
        });
        if let Some((template, class, name)) = templates.next()
            && templates.next().is_none()
        {
            facts.status_from_subobject = true;
            facts.status_component_class = Some(class);
            facts.status_object_name = Some(name);
            if let Ok(data) = pkg.export_data(bytes, template)
                && let Ok(body) = pkg.read_body(data, template.class, template.object_flags)
                && let Some(props) = body.props
            {
                apply_status_props(pkg, &props, &mut facts);
            }
        }
    }
    facts
}

/// Walks a cooked chain child-first collecting `(stem, facts)` pairs (depth 16,
/// cycle-guarded), stopping before any native head stem in `native_heads`. Returns
/// `None` only when the starting class is neither resolvable nor a native head (an
/// empty vec means "native class, all defaults"); a mid-chain break keeps the fields
/// resolved so far.
fn collect_world_chain_with<F>(
    class_name: &str,
    initial_vpath: Option<&str>,
    native_heads: &[&str],
    read: &mut F,
) -> Option<Vec<(String, WorldPackageFacts)>>
where
    F: FnMut(&str, Option<&str>) -> Option<WorldPackageFacts>,
{
    let mut chain = Vec::new();
    let mut stem = class_stem(class_name);
    let mut vpath = initial_vpath.map(str::to_string);
    let mut seen: Vec<String> = Vec::new();
    for _ in 0..16 {
        if native_heads.contains(&stem.as_str()) {
            break;
        }
        if seen.contains(&stem) {
            break;
        }
        seen.push(stem.clone());
        let Some(facts) = read(&stem, vpath.as_deref()) else {
            break;
        };
        let parent = facts.parent_stem.clone();
        let parent_vpath = facts.parent_vpath.clone();
        let cur_stem = stem.clone();
        chain.push((cur_stem, facts));
        let Some(parent) = parent.filter(|p| p != &stem) else {
            break;
        };
        stem = parent;
        vpath = parent_vpath;
    }
    if chain.is_empty() && !native_heads.contains(&class_stem(class_name).as_str()) {
        return None;
    }
    Some(chain)
}

/// Resolves [`EngramCdoFacts`] for `class_name` via a facts reader. `None` when the
/// engram's own cooked package is not reachable.
pub fn resolve_engram_with<F>(class_name: &str, initial_vpath: Option<&str>, read: &mut F) -> Option<EngramCdoFacts>
where
    F: FnMut(&str, Option<&str>) -> Option<WorldPackageFacts>,
{
    let chain = collect_world_chain_with(class_name, initial_vpath, &["primalengramentry"], read)?;
    let pick = |f: &dyn Fn(&WorldPackageFacts) -> Option<&Vec<String>>| {
        chain.iter().find_map(|(_, facts)| f(facts).cloned())
    };
    Some(EngramCdoFacts {
        engram_class: class_name.to_string(),
        item_class: chain.iter().find_map(|(_, f)| f.blueprint_entry.clone()),
        required_character_level: chain.iter().find_map(|(_, f)| f.required_character_level).unwrap_or(1),
        required_engram_points: chain.iter().find_map(|(_, f)| f.required_engram_points).unwrap_or(0),
        required_engram_pre_reqs: pick(&|f| f.engram_pre_reqs.as_ref()).unwrap_or_default(),
    })
}

fn overlay_slots(dst: &mut [Option<f32>; 12], src: &[Option<f32>; 12]) {
    for (d, s) in dst.iter_mut().zip(src.iter()) {
        if s.is_some() {
            *d = *s;
        }
    }
}

fn overlay_bool_slots(dst: &mut [Option<bool>; 12], src: &[Option<bool>; 12]) {
    for (d, s) in dst.iter_mut().zip(src.iter()) {
        if s.is_some() {
            *d = *s;
        }
    }
}

/// Fixed-size bool[12] slots (`CanLevelUpValue` and friends): cooked CDOs serialize a
/// static bool array as one tagged property per overridden slot — a `ByteProperty`
/// (0/1) on `DinoCharacterStatusComponent_BP` and its FlyerRide child — a single
/// scalar at index 0 when only slot 0 is overridden, or a plain `ArrayProperty`.
/// Mirrors [`overlay_fixed_f32_slots`] for the f32 arrays.
fn overlay_fixed_bool_slots(
    pkg: &Package,
    props: &Props,
    name: &str,
    out: &mut [Option<bool>; 12],
) {
    use ark_package::props::Value as PkgValue;
    let decode = |v: &PkgValue| -> Option<bool> {
        match v {
            PkgValue::Bool => Some(true),
            PkgValue::BoolItem(b) => Some(*b != 0),
            PkgValue::Byte(b) => Some(*b != 0),
            _ => None,
        }
    };
    for p in &props.props {
        if !prop_name_is(pkg, p, name) {
            continue;
        }
        match &p.value {
            PkgValue::Array(items) => {
                for (i, item) in items.iter().take(out.len()).enumerate() {
                    if let Some(v) = decode(item) {
                        out[i] = Some(v);
                    }
                }
            }
            _ => {
                // `prop_bool` first: a `Value::Bool` slot carries its bit in the tag.
                if (0..out.len() as i32).contains(&p.index)
                    && let Some(v) = prop_bool(p).or_else(|| decode(&p.value))
                {
                    out[p.index as usize] = Some(v);
                }
            }
        }
    }
}

fn slots_to_array(slots: [Option<f32>; 12]) -> [f32; 12] {
    slots.map(|v| v.unwrap_or(0.0))
}

/// Resolves [`SpeciesCdoFacts`] for `class_name` via a facts reader.
///
/// Flag derivation (first-set-wins down the dino chain, documented fallbacks only where
/// the cooked CDO carries no explicit bool):
/// - water: `bIsWaterDino`/`bIsWaterCreature`, or any ancestor stem containing `water`
///   (e.g. `Dino_Character_BP_Water`);
/// - flyer: `bIsFlyerDino`/`bIsFlyer`;
/// - amphibious: `bIsAmphibious`, else `bCanSwim && !is_water_dino`;
/// - flee: `bFleeWhenDamaged`;
/// - aggro-on-sight: `bAggroOnSight`, else an AI-controller class leaf naming aggression,
///   else a non-zero cooked `TargetingTeam` while not fleeing.
///
/// Status arrays resolve from the referenced status component package's own CDO chain
/// (parent-first per-slot overlay), then this dino chain's status-subobject overrides
/// (parent-first). `None` when the species' own cooked package is not reachable.
pub fn resolve_species_with<F>(class_name: &str, initial_vpath: Option<&str>, read: &mut F) -> Option<SpeciesCdoFacts>
where
    F: FnMut(&str, Option<&str>) -> Option<WorldPackageFacts>,
{
    let chain = collect_world_chain_with(class_name, initial_vpath, &["primaldinocharacter"], read)?;
    let first_bool = |pick: &dyn Fn(&WorldPackageFacts) -> Option<bool>| {
        chain.iter().find_map(|(_, f)| pick(f))
    };
    let is_water_dino = first_bool(&|f| f.b_is_water_dino).unwrap_or(false)
        || chain.iter().any(|(stem, _)| crate::cdo_compiler::name_has_token(stem, "water"));
    let b_can_swim = first_bool(&|f| f.b_can_swim).unwrap_or(false);
    let flee_when_damaged = first_bool(&|f| f.b_flee_when_damaged).unwrap_or(false);
    let aggro_on_sight = match first_bool(&|f| f.b_aggro_on_sight) {
        Some(v) => v,
        None => {
            let ai_leaf = chain
                .iter()
                .find_map(|(_, f)| f.ai_controller_class_leaf.clone())
                .unwrap_or_default();
            let targeting_team = chain.iter().find_map(|(_, f)| f.targeting_team);
            !flee_when_damaged
                && (crate::cdo_compiler::name_has_any_token(&ai_leaf, &["aggro", "aggressive"])
                    || targeting_team.is_some_and(|t| t != 0))
        }
    };
    let status_component_class = chain.iter().find_map(|(_, f)| f.status_component_class.clone());
    let status_object_name = chain.iter().find_map(|(_, f)| f.status_object_name.clone());

    let mut max_slots = [None; 12];
    let mut wild_slots = [None; 12];
    let mut tamed_slots = [None; 12];
    let mut tamed_base_health_mult: Option<f32> = None;
    let mut taming_additions = [None; 12];
    let mut taming_multipliers = [None; 12];
    let mut can_level_up_value = [None; 12];
    let mut prevent_tamed_stat_replication = false;
    // Base values from the referenced status component package's own chain.
    if let Some((pkg_path, status_class)) = &status_component_class
        && !pkg_path.is_empty()
        && !chain.iter().any(|(stem, _)| stem == &class_stem(status_class))
    {
        let status_vpath = format!("{pkg_path}.uasset");
        if let Some(status_chain) = collect_world_chain_with(
            status_class,
            Some(&status_vpath),
            &["dinocharacterstatuscomponent", "primalcharacterstatuscomponent"],
            read,
        ) {
            for (_, f) in status_chain.iter().rev() {
                overlay_slots(&mut taming_additions, &f.taming_additions);
                overlay_slots(&mut taming_multipliers, &f.taming_multipliers);
                overlay_bool_slots(&mut can_level_up_value, &f.can_level_up_value);
                if let Some(prevent) = f.prevent_tamed_stat_replication {
                    prevent_tamed_stat_replication = prevent;
                }
                overlay_slots(&mut max_slots, &f.max_status_slots);
                overlay_slots(&mut wild_slots, &f.wild_per_level_slots);
                overlay_slots(&mut tamed_slots, &f.tamed_per_level_slots);
            }
            tamed_base_health_mult = status_chain.iter().find_map(|(_, f)| f.tamed_base_health_mult);
        }
    }
    // Per-Blueprint status-subobject overrides from the dino chain win over the base.
    for (_, f) in chain.iter().rev() {
        overlay_slots(&mut taming_additions, &f.taming_additions);
        overlay_slots(&mut taming_multipliers, &f.taming_multipliers);
        overlay_bool_slots(&mut can_level_up_value, &f.can_level_up_value);
        if let Some(prevent) = f.prevent_tamed_stat_replication {
            prevent_tamed_stat_replication = prevent;
        }
        overlay_slots(&mut max_slots, &f.max_status_slots);
        overlay_slots(&mut wild_slots, &f.wild_per_level_slots);
        overlay_slots(&mut tamed_slots, &f.tamed_per_level_slots);
    }
    if let Some(v) = chain.iter().find_map(|(_, f)| f.tamed_base_health_mult) {
        tamed_base_health_mult = Some(v);
    }

    Some(SpeciesCdoFacts {
        species_class: class_name.to_string(),
        default_land_mode: chain.iter().find_map(|(_, f)| f.default_land_mode),
        default_water_mode: chain.iter().find_map(|(_, f)| f.default_water_mode),
        supports_passenger_seats: first_bool(&|f| f.supports_passenger_seats).unwrap_or(false),
        can_be_torpid: first_bool(&|f| f.b_can_be_torpid).unwrap_or(true),
        prevent_tamed_stat_replication,
        taming_additions,
        taming_multipliers,
        can_level_up_value,
        is_water_dino,
        is_flyer_dino: first_bool(&|f| f.b_is_flyer_dino).unwrap_or(false),
        is_amphibious: first_bool(&|f| f.b_is_amphibious).unwrap_or(b_can_swim && !is_water_dino),
        aggro_on_sight,
        flee_when_damaged,
        status_component_class,
        status_object_name,
        max_status_values: slots_to_array(max_slots),
        wild_per_level: slots_to_array(wild_slots),
        tamed_per_level: slots_to_array(tamed_slots),
        tamed_base_health_mult: tamed_base_health_mult.unwrap_or(1.0),
        b_allow_riding: first_bool(&|f| f.b_allow_riding).unwrap_or(false),
        b_rider_dont_require_saddle: first_bool(&|f| f.b_rider_dont_require_saddle).unwrap_or(false),
        b_riding_requires_tamed: first_bool(&|f| f.b_riding_requires_tamed).unwrap_or(true),
        b_cheat_force_tame_ride: first_bool(&|f| f.b_cheat_force_tame_ride).unwrap_or(false),
        b_can_ride_latched: first_bool(&|f| f.b_can_ride_latched).unwrap_or(false),
        b_target_everything: first_bool(&|f| f.b_target_everything).unwrap_or(false),
        b_allow_wild_dino_equipment: first_bool(&|f| f.b_allow_wild_dino_equipment).unwrap_or(false),
        b_supports_saddle_structures: first_bool(&|f| f.b_supports_saddle_structures).unwrap_or(false),
        b_allow_riding_in_water: first_bool(&|f| f.b_allow_riding_in_water).unwrap_or(true),
        b_ignore_flier_riding_restrictions: first_bool(&|f| f.b_ignore_flier_riding_restrictions).unwrap_or(false),
        b_flyer_allow_riding_in_caves: first_bool(&|f| f.b_flyer_allow_riding_in_caves).unwrap_or(false),
        custom_tag: chain.iter().find_map(|(_, f)| f.custom_tag.clone()).unwrap_or_default(),
        saddle_item_class: chain.iter().find_map(|(_, f)| f.saddle_item_class.clone()),
        allow_riding_max_distance: chain
            .iter()
            .find_map(|(_, f)| f.allow_riding_max_distance)
            .unwrap_or(100.0),
        min_stamina_for_rider: chain.iter().find_map(|(_, f)| f.min_stamina_for_rider).unwrap_or(0.0),
        rider_check_trace_offset: chain
            .iter()
            .find_map(|(_, f)| f.rider_check_trace_offset)
            .unwrap_or([0.0; 3]),
    })
}

/// Resolves a status component Blueprint class chain (`DinoCharacterStatusComponent_BP_*`)
/// directly into a [`SpeciesCdoFacts`] carrying its overlaid status arrays. Used as the lazy
/// fallback when a dino package's status-component reference is unavailable but the status
/// component asset itself can be located.
pub fn resolve_status_component_with<F>(
    class_name: &str,
    initial_vpath: Option<&str>,
    read: &mut F,
) -> Option<SpeciesCdoFacts>
where
    F: FnMut(&str, Option<&str>) -> Option<WorldPackageFacts>,
{
    let chain = collect_world_chain_with(
        class_name,
        initial_vpath,
        &["dinocharacterstatuscomponent", "primalcharacterstatuscomponent"],
        read,
    )?;
    let mut max_slots = [None; 12];
    let mut wild_slots = [None; 12];
    let mut tamed_slots = [None; 12];
    for (_, f) in chain.iter().rev() {
        overlay_slots(&mut max_slots, &f.max_status_slots);
        overlay_slots(&mut wild_slots, &f.wild_per_level_slots);
        overlay_slots(&mut tamed_slots, &f.tamed_per_level_slots);
    }
    let tamed_base_health_mult = chain
        .iter()
        .find_map(|(_, f)| f.tamed_base_health_mult)
        .unwrap_or(1.0);
    let mut facts = SpeciesCdoFacts::default_for(class_name);
    for (_, f) in chain.iter().rev() {
        overlay_slots(&mut facts.taming_additions, &f.taming_additions);
        overlay_slots(&mut facts.taming_multipliers, &f.taming_multipliers);
        overlay_bool_slots(&mut facts.can_level_up_value, &f.can_level_up_value);
    }
    facts.prevent_tamed_stat_replication = chain.iter()
        .find_map(|(_, f)| f.prevent_tamed_stat_replication).unwrap_or(false);
    facts.max_status_values = slots_to_array(max_slots);
    facts.wild_per_level = slots_to_array(wild_slots);
    facts.tamed_per_level = slots_to_array(tamed_slots);
    facts.tamed_base_health_mult = tamed_base_health_mult;
    Some(facts)
}

/// Resolves cooked item durability fields (`bUseItemDurability`, `ItemDurability`) down the
/// `PrimalItem` inheritance chain (`class_name` / vpath), first-set-wins. `None` when the
/// class's own cooked package is not reachable.
pub fn resolve_item_durability_with<F>(
    class_name: &str,
    initial_vpath: Option<&str>,
    read: &mut F,
) -> Option<ItemDurabilityCdoFacts>
where
    F: FnMut(&str, Option<&str>) -> Option<WorldPackageFacts>,
{
    let chain = collect_world_chain_with(class_name, initial_vpath, &["primalitem"], read)?;
    Some(ItemDurabilityCdoFacts {
        class_name: class_name.to_string(),
        use_item_durability: chain.iter().find_map(|(_, f)| f.b_use_item_durability),
        item_durability: chain
            .iter()
            .find_map(|(_, f)| f.item_durability.filter(|v| v.is_finite() && *v > 0.0)),
    })
}

struct DinoArchetype {
    keys: &'static [&'static str],
    health: f32,
    stamina: f32,
    torpidity: f32,
    oxygen: f32,
    food: f32,
    weight: f32,
}

/// Fallback species base stats (base-level `MaxStatusValues`) when no cooked
/// `DinoCharacterStatusComponent_BP_*` package resolves. Every dino gets its own species
/// profile instead of inheriting the Rex CDO.
const DINO_ARCHETYPES: &[DinoArchetype] = &[
    DinoArchetype { keys: &["coel"], health: 30.0, stamina: 100.0, torpidity: 25.0, oxygen: 150.0, food: 100.0, weight: 50.0 },
    DinoArchetype { keys: &["dodo"], health: 40.0, stamina: 100.0, torpidity: 50.0, oxygen: 150.0, food: 200.0, weight: 50.0 },
    DinoArchetype { keys: &["compy", "compsognathus"], health: 50.0, stamina: 100.0, torpidity: 25.0, oxygen: 150.0, food: 100.0, weight: 25.0 },
    DinoArchetype { keys: &["trilobite"], health: 70.0, stamina: 100.0, torpidity: 50.0, oxygen: 150.0, food: 100.0, weight: 50.0 },
    DinoArchetype { keys: &["dilo", "dilophosaur"], health: 130.0, stamina: 100.0, torpidity: 75.0, oxygen: 150.0, food: 200.0, weight: 60.0 },
    DinoArchetype { keys: &["paracer"], health: 1140.0, stamina: 300.0, torpidity: 500.0, oxygen: 150.0, food: 2500.0, weight: 800.0 },
    DinoArchetype { keys: &["parasaur", "para_character"], health: 200.0, stamina: 200.0, torpidity: 150.0, oxygen: 150.0, food: 600.0, weight: 200.0 },
    DinoArchetype { keys: &["phiomia"], health: 300.0, stamina: 300.0, torpidity: 250.0, oxygen: 150.0, food: 1000.0, weight: 300.0 },
    DinoArchetype { keys: &["raptor"], health: 200.0, stamina: 150.0, torpidity: 150.0, oxygen: 150.0, food: 500.0, weight: 140.0 },
    DinoArchetype { keys: &["ptero", "pteranodon"], health: 210.0, stamina: 150.0, torpidity: 120.0, oxygen: 150.0, food: 1200.0, weight: 120.0 },
    DinoArchetype { keys: &["trike", "triceratops"], health: 375.0, stamina: 150.0, torpidity: 250.0, oxygen: 150.0, food: 1500.0, weight: 365.0 },
    DinoArchetype { keys: &["sarco"], health: 400.0, stamina: 200.0, torpidity: 200.0, oxygen: 150.0, food: 800.0, weight: 300.0 },
    DinoArchetype { keys: &["stego"], health: 650.0, stamina: 300.0, torpidity: 300.0, oxygen: 150.0, food: 2000.0, weight: 500.0 },
    DinoArchetype { keys: &["carno"], health: 420.0, stamina: 200.0, torpidity: 200.0, oxygen: 150.0, food: 800.0, weight: 200.0 },
    DinoArchetype { keys: &["bronto"], health: 2070.0, stamina: 300.0, torpidity: 1000.0, oxygen: 150.0, food: 3000.0, weight: 1000.0 },
    DinoArchetype { keys: &["rex"], health: 1100.0, stamina: 420.0, torpidity: 1550.0, oxygen: 150.0, food: 3000.0, weight: 500.0 },
    DinoArchetype { keys: &["carbonemys", "turtle"], health: 450.0, stamina: 150.0, torpidity: 250.0, oxygen: 150.0, food: 1000.0, weight: 250.0 },
    DinoArchetype { keys: &["ankylo"], health: 700.0, stamina: 200.0, torpidity: 300.0, oxygen: 150.0, food: 1200.0, weight: 300.0 },
    DinoArchetype { keys: &["argentavis"], health: 400.0, stamina: 200.0, torpidity: 200.0, oxygen: 150.0, food: 1000.0, weight: 400.0 },
    DinoArchetype { keys: &["quetz"], health: 1200.0, stamina: 300.0, torpidity: 400.0, oxygen: 150.0, food: 2000.0, weight: 600.0 },
    DinoArchetype { keys: &["mammoth"], health: 1000.0, stamina: 300.0, torpidity: 400.0, oxygen: 150.0, food: 2000.0, weight: 800.0 },
    DinoArchetype { keys: &["direwolf"], health: 330.0, stamina: 200.0, torpidity: 200.0, oxygen: 150.0, food: 800.0, weight: 250.0 },
    DinoArchetype { keys: &["sabertooth"], health: 250.0, stamina: 200.0, torpidity: 200.0, oxygen: 150.0, food: 800.0, weight: 200.0 },
    DinoArchetype { keys: &["spino"], health: 700.0, stamina: 250.0, torpidity: 300.0, oxygen: 200.0, food: 1200.0, weight: 350.0 },
    DinoArchetype { keys: &["baryonyx"], health: 500.0, stamina: 250.0, torpidity: 250.0, oxygen: 200.0, food: 1000.0, weight: 300.0 },
    DinoArchetype { keys: &["therizino"], health: 1100.0, stamina: 300.0, torpidity: 400.0, oxygen: 150.0, food: 2000.0, weight: 500.0 },
    DinoArchetype { keys: &["megalodon", "shark"], health: 600.0, stamina: 250.0, torpidity: 300.0, oxygen: 200.0, food: 1000.0, weight: 400.0 },
    DinoArchetype { keys: &["mosasaur"], health: 3600.0, stamina: 400.0, torpidity: 800.0, oxygen: 300.0, food: 2000.0, weight: 1000.0 },
    DinoArchetype { keys: &["plesiosaur"], health: 1600.0, stamina: 300.0, torpidity: 500.0, oxygen: 300.0, food: 1500.0, weight: 600.0 },
    DinoArchetype { keys: &["gallimimus"], health: 150.0, stamina: 200.0, torpidity: 100.0, oxygen: 150.0, food: 600.0, weight: 150.0 },
    DinoArchetype { keys: &["iguanodon"], health: 250.0, stamina: 200.0, torpidity: 150.0, oxygen: 150.0, food: 800.0, weight: 250.0 },
    DinoArchetype { keys: &["moschops"], health: 300.0, stamina: 200.0, torpidity: 200.0, oxygen: 150.0, food: 1000.0, weight: 300.0 },
    DinoArchetype { keys: &["pachyrhino"], health: 300.0, stamina: 200.0, torpidity: 200.0, oxygen: 150.0, food: 1000.0, weight: 300.0 },
    DinoArchetype { keys: &["beelzebufo"], health: 150.0, stamina: 150.0, torpidity: 150.0, oxygen: 150.0, food: 400.0, weight: 100.0 },
    DinoArchetype { keys: &["scorpion", "pulmono"], health: 200.0, stamina: 150.0, torpidity: 150.0, oxygen: 150.0, food: 500.0, weight: 200.0 },
    DinoArchetype { keys: &["dungbeetle"], health: 150.0, stamina: 100.0, torpidity: 50.0, oxygen: 150.0, food: 200.0, weight: 100.0 },
];

const GENERIC_DINO_ARCHETYPE: DinoArchetype = DinoArchetype {
    keys: &[],
    health: 200.0,
    stamina: 150.0,
    torpidity: 150.0,
    oxygen: 150.0,
    food: 500.0,
    weight: 200.0,
};

fn archetype_for_class(class_name: &str) -> &'static DinoArchetype {
    let lower = class_name.to_ascii_lowercase();
    for arch in DINO_ARCHETYPES {
        if arch.keys.iter().any(|k| lower.contains(k)) {
            return arch;
        }
    }
    &GENERIC_DINO_ARCHETYPE
}

/// Clean species-archetype [`StatusSpeciesDefaults`] fallback for a dino class (or its
/// status component class name) when no cooked status CDO is reachable. Starts from the
/// dino behavioral template and installs this species' `MaxStatusValues` so a Coelacanth
/// never inherits Rex HP.
pub fn species_archetype_defaults(class_name: &str) -> StatusSpeciesDefaults {
    let arch = archetype_for_class(class_name);
    let mut defaults = StatusSpeciesDefaults::rex();
    // DinoCharacterStatusComponent_BP CDO, TamingMaxStatAdditions[2].
    // Species that override it (including an explicit zero) win below.
    defaults.taming_max_stat_additions[Stat::Torpidity.index()] = 0.5;
    defaults.base_max_values[Stat::Health.index()] = arch.health;
    defaults.base_max_values[Stat::Stamina.index()] = arch.stamina;
    defaults.base_max_values[Stat::Torpidity.index()] = arch.torpidity;
    defaults.base_max_values[Stat::Oxygen.index()] = arch.oxygen;
    defaults.base_max_values[Stat::Food.index()] = arch.food;
    defaults.base_max_values[Stat::Water.index()] = 100.0;
    defaults.base_max_values[Stat::Weight.index()] = arch.weight;
    defaults
}

/// Converts cooked species status facts into [`StatusSpeciesDefaults`], using the species
/// archetype for any slot the cooked CDO left unset.
pub fn species_defaults_from_cdo(facts: &SpeciesCdoFacts) -> StatusSpeciesDefaults {
    let mut defaults = species_archetype_defaults(&facts.species_class);
    for i in 0..12 {
        if let Some(add) = facts.taming_additions[i].filter(|v| v.is_finite()) {
            defaults.taming_max_stat_additions[i] = add;
        }
        if let Some(mul) = facts.taming_multipliers[i].filter(|v| v.is_finite()) {
            defaults.taming_max_stat_multipliers[i] = mul;
        }
        if let Some(can) = facts.can_level_up_value[i] {
            defaults.can_level_up[i] = can;
        }
        if facts.max_status_values[i].is_finite() && facts.max_status_values[i] != 0.0 {
            defaults.base_max_values[i] = facts.max_status_values[i];
        }
        if facts.wild_per_level[i].is_finite() && facts.wild_per_level[i] != 0.0 {
            defaults.amount_gained_per_level[i] = facts.wild_per_level[i];
        }
        if facts.tamed_per_level[i].is_finite() && facts.tamed_per_level[i] != 0.0 {
            defaults.amount_gained_per_level_tamed[i] = facts.tamed_per_level[i];
        }
    }
    if facts.tamed_base_health_mult.is_finite() && facts.tamed_base_health_mult > 0.0 {
        defaults.tamed_base_health_multiplier = facts.tamed_base_health_mult;
    }
    defaults
}

/// Resolves [`HarvestCdoFacts`] for a harvest component `class_name` via a facts reader.
/// `None` when the component's own cooked package is not reachable.
pub fn resolve_harvest_with<F>(class_name: &str, initial_vpath: Option<&str>, read: &mut F) -> Option<HarvestCdoFacts>
where
    F: FnMut(&str, Option<&str>) -> Option<WorldPackageFacts>,
{
    let chain = collect_world_chain_with(
        class_name,
        initial_vpath,
        &["primalharvestingcomponent", "seedharvestcomponent", "harvestingcomponent"],
        read,
    )?;
    Some(HarvestCdoFacts {
        component_class: class_name.to_string(),
        entries: chain.iter().find_map(|(_, f)| f.harvest_entries.clone()).unwrap_or_default(),
    })
}

/// Disk-backed lazy CDO cache for engram/species/harvest classes: resolves on demand by
/// class name or `/Game/...` vpath under the configured content roots (never walks the
/// content tree at construction; missing content simply yields `None` so callers can
/// substitute the `default_for` facts).
#[derive(Clone, Debug, Default)]
pub struct WorldCdoCache {
    pub content_roots: Vec<PathBuf>,
    pub mod_roots: Vec<PathBuf>,
    pub stem_to_vpath: HashMap<String, String>,
    engrams: HashMap<String, Option<EngramCdoFacts>>,
    /// Lazy reverse index from lowercased item stem (`class_stem(BluePrintEntry)`) to
    /// `RequiredEngramPoints` compiled from all `engramentry_*` cooked packages in `stem_to_vpath`.
    item_to_engram_cost: HashMap<String, i32>,
    item_engram_index_built: bool,
    species: HashMap<String, Option<SpeciesCdoFacts>>,
    status_components: HashMap<String, Option<SpeciesCdoFacts>>,
    harvests: HashMap<String, Option<HarvestCdoFacts>>,
    item_durabilities: HashMap<String, Option<ItemDurabilityCdoFacts>>,
}

impl WorldCdoCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers the content/mod roots used to locate cooked packages on disk.
    pub fn set_roots(&mut self, content_roots: Vec<PathBuf>, mod_roots: Vec<PathBuf>) {
        self.content_roots = content_roots;
        self.mod_roots = mod_roots;
    }

    /// Replaces the stem -> package-path index (and drops memoized resolutions).
    pub fn set_stem_to_vpath(&mut self, stem_to_vpath: HashMap<String, String>) {
        self.stem_to_vpath = stem_to_vpath;
        self.resolved_clear();
    }

    /// Drops memoized resolutions (roots/index changed).
    pub fn resolved_clear(&mut self) {
        self.engrams.clear();
        self.item_to_engram_cost.clear();
        self.item_engram_index_built = false;
        self.species.clear();
        self.status_components.clear();
        self.harvests.clear();
        self.item_durabilities.clear();
    }

    fn facts_for(&self, stem: &str, vpath: Option<&str>) -> Option<WorldPackageFacts> {
        let hint = vpath
            .map(str::to_string)
            .or_else(|| self.stem_to_vpath.get(stem).cloned());
        let candidates = hint
            .as_deref()
            .map(|v| package_disk_candidates(&self.content_roots, &self.mod_roots, v))
            .unwrap_or_default();
        for cand in candidates {
            if let Ok(bytes) = std::fs::read(&cand)
                && let Some(facts) = parse_world_package_facts(&bytes)
            {
                return Some(facts);
            }
        }
        None
    }

    /// Splits a class name or `/Game/...` vpath (object part allowed) into
    /// `(class_name, initial_vpath)`.
    fn class_and_vpath(&self, class_or_vpath: &str) -> (String, Option<String>) {
        if class_or_vpath.starts_with("/Game/") {
            let without_obj = class_or_vpath.split('.').next().unwrap_or(class_or_vpath);
            let leaf = without_obj.rsplit('/').next().unwrap_or(without_obj);
            let stem_leaf = leaf.strip_suffix(".uasset").unwrap_or(leaf);
            let class_name = if stem_leaf.ends_with("_C") {
                stem_leaf.to_string()
            } else {
                format!("{stem_leaf}_C")
            };
            return (class_name, Some(without_obj.to_string()));
        }
        let stem = class_stem(class_or_vpath);
        (class_or_vpath.to_string(), self.stem_to_vpath.get(&stem).cloned())
    }

    /// Engram facts for an `EngramEntry_*` class name or vpath; `None` when no cooked
    /// package is reachable (use [`EngramCdoFacts::default_for`] as the fallback).
    pub fn engram_entry(&mut self, class_or_vpath: &str) -> Option<EngramCdoFacts> {
        if let Some(cached) = self.engrams.get(class_or_vpath) {
            return cached.clone();
        }
        let (class_name, vpath) = self.class_and_vpath(class_or_vpath);
        let mut reader = |s: &str, v: Option<&str>| self.facts_for(s, v);
        let resolved = resolve_engram_with(&class_name, vpath.as_deref(), &mut reader);
        self.engrams.insert(class_or_vpath.to_string(), resolved.clone());
        resolved
    }

    /// Resolves cooked `RequiredEngramPoints` for an unlocked item blueprint class (e.g.
    /// `PrimalItemStructure_Wall_Stone_C` -> `EngramEntry_StoneWall_C` -> cost) via the exact
    /// cooked `BluePrintEntry` link on every `EngramEntry_*` `.uasset` (vanilla + mods).
    pub fn engram_cost_for_item_class(&mut self, item_class_or_vpath: &str) -> Option<i32> {
        if !self.item_engram_index_built {
            self.item_engram_index_built = true;
            let entries: Vec<String> = self
                .stem_to_vpath
                .iter()
                .filter(|(stem, _)| stem.starts_with("engramentry_"))
                .map(|(_, vpath)| vpath.clone())
                .collect();
            for vpath in entries {
                if let Some(facts) = self.engram_entry(&vpath) {
                    let cost = facts.required_engram_points.max(0);
                    if let Some((_, bp)) = facts.item_class.as_ref() {
                        let bp_stem = class_stem(bp);
                        if !bp_stem.is_empty() {
                            self.item_to_engram_cost.entry(bp_stem).or_insert(cost);
                        }
                    }
                }
            }
        }
        let leaf = item_class_or_vpath
            .trim()
            .rsplit(['.', '/'])
            .next()
            .unwrap_or(item_class_or_vpath);
        let stem = class_stem(leaf);
        if let Some(&cost) = self.item_to_engram_cost.get(&stem) {
            return Some(cost);
        }
        if stem.starts_with("engramentry_")
            && let Some(facts) = self.engram_entry(item_class_or_vpath)
        {
            return Some(facts.required_engram_points.max(0));
        }
        None
    }

    /// Species/status facts for a `*_Character_BP_C` class name or vpath; `None` when no
    /// cooked package is reachable (use [`SpeciesCdoFacts::default_for`] as fallback).
    pub fn species(&mut self, class_or_vpath: &str) -> Option<SpeciesCdoFacts> {
        if let Some(cached) = self.species.get(class_or_vpath) {
            return cached.clone();
        }
        let (class_name, vpath) = self.class_and_vpath(class_or_vpath);
        let mut reader = |s: &str, v: Option<&str>| self.facts_for(s, v);
        let resolved = resolve_species_with(&class_name, vpath.as_deref(), &mut reader);
        self.species.insert(class_or_vpath.to_string(), resolved.clone());
        resolved
    }

    /// Read the flags already resolved at hydration without doing disk I/O during replication.
    pub(crate) fn cached_species(&self, class: &str) -> Option<&SpeciesCdoFacts> {
        self.species.get(class)?.as_ref()
    }

    pub(crate) fn cached_status(&self, class: &str) -> Option<&SpeciesCdoFacts> {
        self.status_components.get(class)?.as_ref()
    }

    /// Candidate `DinoCharacterStatusComponent_BP_<Species>` class names for a dino class
    /// (or a status component class itself).
    fn status_component_candidates(&mut self, class_or_vpath: &str) -> Vec<String> {
        let (class_name, _) = self.class_and_vpath(class_or_vpath);
        let stem = class_stem(&class_name);
        let mut out = Vec::new();
        if crate::cdo_compiler::name_has_token(&class_name, "characterstatus") {
            out.push(class_name.clone());
        }
        let species = if let Some(pos) = stem.find("_character_bp") {
            &stem[..pos]
        } else if let Some(pos) = stem.find("_character") {
            &stem[..pos]
        } else {
            stem.strip_prefix("dinocharacterstatuscomponent_bp_")
                .or_else(|| stem.strip_prefix("dinocharacterstatus_bp_"))
                .unwrap_or_default()
        };
        if !species.is_empty() {
            out.push(format!("DinoCharacterStatusComponent_BP_{species}_C"));
            out.push(format!("DinoCharacterStatus_BP_{species}_C"));
        }
        out
    }

    /// Cooked status facts for a dino class (preferred: dino package's referenced status
    /// component chain) or a status component class directly (lazy
    /// `DinoCharacterStatusComponent_BP_<Species>` lookup). `None` when no cooked status
    /// package resolves.
    pub fn species_status(&mut self, class_or_vpath: &str) -> Option<SpeciesCdoFacts> {
        if let Some(cached) = self.status_components.get(class_or_vpath) {
            return cached.clone();
        }
        let mut resolved = None;
        if let Some(facts) = self.species(class_or_vpath)
            && facts.max_status_values.iter().any(|v| v.is_finite() && *v != 0.0)
        {
            resolved = Some(facts);
        }
        if resolved.is_none() {
            for cand in self.status_component_candidates(class_or_vpath) {
                let (class_name, vpath) = self.class_and_vpath(&cand);
                let mut reader = |s: &str, v: Option<&str>| self.facts_for(s, v);
                if let Some(facts) = resolve_status_component_with(&class_name, vpath.as_deref(), &mut reader)
                    && facts.max_status_values.iter().any(|v| v.is_finite() && *v != 0.0)
                {
                    resolved = Some(facts);
                    break;
                }
            }
        }
        self.status_components
            .insert(class_or_vpath.to_string(), resolved.clone());
        resolved
    }

    /// A saved status component can have a different stem from its actor
    /// (e.g. Spider vs SpiderS). Prefer the cooked actor's subobject overrides,
    /// then the exact saved component before trying inferred species names.
    pub(crate) fn saved_dino_defaults(&mut self, actor: &str, component: &str) -> StatusSpeciesDefaults {
        if let Some(facts) = self.species(actor)
            && facts.status_component_class.as_ref().is_some_and(|(_, c)| c.eq_ignore_ascii_case(component))
            && facts.max_status_values.iter().any(|v| *v > 0.0)
        {
            return species_defaults_from_cdo(&facts);
        }
        let (class, path) = self.class_and_vpath(component);
        if let Some(mut facts) = resolve_status_component_with(
            &class, path.as_deref(), &mut |s, v| self.facts_for(s, v),
        )
            && facts.max_status_values.iter().any(|v| *v > 0.0)
        {
            self.status_components.insert(component.to_string(), Some(facts.clone()));
            facts.species_class = actor.to_string();
            return species_defaults_from_cdo(&facts);
        }
        self.species_status_defaults(actor)
    }

    /// Resolved species [`StatusSpeciesDefaults`]: cooked status CDO when available, else
    /// the built-in species archetype table (never Rex stats for every species).
    pub fn species_status_defaults(&mut self, class_or_vpath: &str) -> StatusSpeciesDefaults {
        match self.species_status(class_or_vpath) {
            Some(facts) => species_defaults_from_cdo(&facts),
            None => species_archetype_defaults(class_or_vpath),
        }
    }

    /// Cooked item durability fields for a `PrimalItem*` class name or vpath; `None` when
    /// no cooked package is reachable.
    pub fn item_durability(&mut self, class_or_vpath: &str) -> Option<ItemDurabilityCdoFacts> {
        if let Some(cached) = self.item_durabilities.get(class_or_vpath) {
            return cached.clone();
        }
        let (class_name, vpath) = self.class_and_vpath(class_or_vpath);
        let mut reader = |s: &str, v: Option<&str>| self.facts_for(s, v);
        let resolved = resolve_item_durability_with(&class_name, vpath.as_deref(), &mut reader);
        self.item_durabilities
            .insert(class_or_vpath.to_string(), resolved.clone());
        resolved
    }

    /// Harvest table for a harvest component class name or vpath; `None` when no cooked
    /// package is reachable (use [`HarvestCdoFacts::default_for`] as fallback).
    pub fn harvest_entries(&mut self, class_or_vpath: &str) -> Option<HarvestCdoFacts> {
        if let Some(cached) = self.harvests.get(class_or_vpath) {
            return cached.clone();
        }
        let (class_name, vpath) = self.class_and_vpath(class_or_vpath);
        let mut reader = |s: &str, v: Option<&str>| self.facts_for(s, v);
        let resolved = resolve_harvest_with(&class_name, vpath.as_deref(), &mut reader);
        self.harvests.insert(class_or_vpath.to_string(), resolved.clone());
        resolved
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slots(pairs: &[(usize, f32)]) -> [Option<f32>; 12] {
        let mut out = [None; 12];
        for &(i, v) in pairs {
            out[i] = Some(v);
        }
        out
    }

    #[test]
    fn engram_child_overrides_level_and_points_parent_gives_prereqs_and_blueprint() {
        let table: HashMap<&str, WorldPackageFacts> = [
            (
                "engramentry_stonepick",
                WorldPackageFacts {
                    required_character_level: Some(55),
                    required_engram_points: Some(12),
                    parent_stem: Some("engramentry_base".to_string()),
                    ..WorldPackageFacts::default()
                },
            ),
            (
                "engramentry_base",
                WorldPackageFacts {
                    required_character_level: Some(1),
                    blueprint_entry: Some((
                        "/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponStonePick".to_string(),
                        "PrimalItem_WeaponStonePick_C".to_string(),
                    )),
                    engram_pre_reqs: Some(vec!["EngramEntry_Pick_C".to_string()]),
                    parent_stem: Some("primalengramentry".to_string()),
                    ..WorldPackageFacts::default()
                },
            ),
        ]
        .into_iter()
        .collect();
        let mut read = |stem: &str, _v: Option<&str>| table.get(stem).cloned();
        let facts = resolve_engram_with("EngramEntry_StonePick_C", None, &mut read).expect("resolvable");
        assert_eq!(facts.required_character_level, 55);
        assert_eq!(facts.required_engram_points, 12);
        assert_eq!(facts.item_class.as_ref().map(|(_, c)| c.as_str()), Some("PrimalItem_WeaponStonePick_C"));
        assert_eq!(facts.required_engram_pre_reqs, vec!["EngramEntry_Pick_C".to_string()]);
    }

    #[test]
    fn species_status_arrays_overlay_status_chain_then_dino_subobject() {
        let table: HashMap<&str, WorldPackageFacts> = [
            (
                "rex_character_bp",
                WorldPackageFacts {
                    b_flee_when_damaged: Some(false),
                    b_can_be_torpid: Some(false),
                    taming_additions: slots(&[(9, 0.0)]),
                    status_component_class: Some((
                        "/Game/PrimalEarth/CoreBlueprints/DinoCharacterStatusComponent_BP_Rex".to_string(),
                        "DinoCharacterStatusComponent_BP_Rex_C".to_string(),
                    )),
                    status_object_name: Some("MyCharacterStatusComponent".to_string()),
                    // Per-BP subobject override: only Health slot set on the dino package.
                    max_status_slots: slots(&[(0, 1575.0)]),
                    parent_stem: Some("dino_character_bp_water".to_string()),
                    ..WorldPackageFacts::default()
                },
            ),
            (
                "dino_character_bp_water",
                WorldPackageFacts {
                    b_can_swim: Some(true),
                    parent_stem: Some("primaldinocharacter".to_string()),
                    ..WorldPackageFacts::default()
                },
            ),
            (
                "dinocharacterstatuscomponent_bp_rex",
                WorldPackageFacts {
                    // Sparse child slots over the generic status parent below.
                    max_status_slots: slots(&[(2, 725.0)]),
                    wild_per_level_slots: slots(&[(0, 0.06)]),
                    tamed_base_health_mult: Some(0.9),
                    parent_stem: Some("dinocharacterstatuscomponent_bp".to_string()),
                    ..WorldPackageFacts::default()
                },
            ),
            (
                "dinocharacterstatuscomponent_bp",
                WorldPackageFacts {
                    max_status_slots: slots(&[(0, 1000.0), (2, 150.0), (4, 3000.0)]),
                    wild_per_level_slots: slots(&[(0, 0.1), (2, 0.05)]),
                    taming_additions: slots(&[(2, 0.5), (9, 0.2)]),
                    prevent_tamed_stat_replication: Some(true),
                    tamed_per_level_slots: slots(&[(0, 0.2)]),
                    parent_stem: Some("dinocharacterstatuscomponent".to_string()),
                    ..WorldPackageFacts::default()
                },
            ),
        ]
        .into_iter()
        .collect();
        let mut read = |stem: &str, _v: Option<&str>| table.get(stem).cloned();
        let facts = resolve_species_with("Rex_Character_BP_C", None, &mut read).expect("resolvable");
        assert!(facts.is_water_dino, "water ancestor stem");
        assert!(!facts.is_amphibious, "strictly water, not amphibious");
        assert!(!facts.flee_when_damaged);
        assert!(!facts.can_be_torpid);
        assert!(facts.prevent_tamed_stat_replication);
        assert_eq!(facts.taming_additions[9], Some(0.0));
        assert_eq!(species_defaults_from_cdo(&facts).taming_max_stat_additions[2], 0.5);
        assert_eq!(facts.max_status_values[0], 1575.0, "dino subobject override wins");
        assert_eq!(facts.max_status_values[2], 725.0, "status child wins over its parent");
        assert_eq!(facts.max_status_values[4], 3000.0, "status parent slot survives");
        assert_eq!(facts.wild_per_level[0], 0.06);
        assert_eq!(facts.wild_per_level[2], 0.05);
        assert_eq!(facts.tamed_per_level[0], 0.2);
        assert_eq!(facts.tamed_base_health_mult, 0.9);
        assert_eq!(facts.status_object_name.as_deref(), Some("MyCharacterStatusComponent"));
    }

    #[test]
    fn taming_multipliers_and_can_level_up_overlay_the_status_chain() {
        // Mirrors the cooked DinoCharacterStatusComponent_BP chain measured on the
        // Steam assets: the generic BP sets TamingMaxStatMultipliers[8]=0.4 and
        // CanLevelUpValue[9]=true; its FlyerRide child clears speed [9]; the Ptero
        // species BP adds TamingMaxStatMultipliers[4]=0.15 (food).
        let bool_slots = |pairs: &[(usize, bool)]| {
            let mut out = [None; 12];
            for &(i, v) in pairs {
                out[i] = Some(v);
            }
            out
        };
        let table: HashMap<&str, WorldPackageFacts> = [
            (
                "ptero_character_bp",
                WorldPackageFacts {
                    b_is_flyer_dino: Some(true),
                    status_component_class: Some((
                        "/Game/PrimalEarth/CoreBlueprints/DinoCharacterStatusComponent_BP_Ptero".to_string(),
                        "DinoCharacterStatusComponent_BP_Ptero_C".to_string(),
                    )),
                    parent_stem: Some("primaldinocharacter".to_string()),
                    ..WorldPackageFacts::default()
                },
            ),
            (
                "dinocharacterstatuscomponent_bp_ptero",
                WorldPackageFacts {
                    taming_multipliers: slots(&[(4, 0.15)]),
                    max_status_slots: slots(&[(0, 210.0), (4, 1200.0)]),
                    parent_stem: Some("dinocharacterstatuscomponent_bp_flyerride".to_string()),
                    ..WorldPackageFacts::default()
                },
            ),
            (
                "dinocharacterstatuscomponent_bp_flyerride",
                WorldPackageFacts {
                    can_level_up_value: bool_slots(&[(9, false)]),
                    parent_stem: Some("dinocharacterstatuscomponent_bp".to_string()),
                    ..WorldPackageFacts::default()
                },
            ),
            (
                "dinocharacterstatuscomponent_bp",
                WorldPackageFacts {
                    taming_multipliers: slots(&[(8, 0.4)]),
                    can_level_up_value: bool_slots(&[(0, true), (9, true)]),
                    parent_stem: Some("dinocharacterstatuscomponent".to_string()),
                    ..WorldPackageFacts::default()
                },
            ),
        ]
        .into_iter()
        .collect();
        let mut read = |stem: &str, _v: Option<&str>| table.get(stem).cloned();
        let facts = resolve_species_with("Ptero_Character_BP_C", None, &mut read).expect("resolvable");
        assert_eq!(facts.taming_multipliers[4], Some(0.15), "species food multiplier survives");
        assert_eq!(facts.taming_multipliers[8], Some(0.4), "generic melee multiplier survives");
        assert_eq!(facts.can_level_up_value[9], Some(false), "flyer child clears speed");
        assert_eq!(facts.can_level_up_value[0], Some(true), "generic health slot survives");
        let defaults = species_defaults_from_cdo(&facts);
        assert_eq!(defaults.taming_max_stat_multipliers[4], 0.15);
        assert_eq!(defaults.taming_max_stat_multipliers[8], 0.4);
        assert!(!defaults.can_level_up[Stat::SpeedMultiplier.index()]);
        assert!(defaults.can_level_up[Stat::Health.index()]);
    }

    #[test]
    fn movement_defaults_use_the_active_medium_even_when_they_differ() {
        let mut facts = SpeciesCdoFacts::default_for("Dino");
        assert_eq!(facts.default_movement_mode(false), MovementMode::Walking);
        assert_eq!(facts.default_movement_mode(true), MovementMode::Swimming);
        facts.default_land_mode = Some(MovementMode::Falling);
        facts.default_water_mode = Some(MovementMode::Flying);
        assert_eq!(facts.default_movement_mode(false), MovementMode::Falling);
        assert_eq!(facts.default_movement_mode(true), MovementMode::Flying);
    }

    #[test]
    fn species_flyer_and_amphibious_flags() {
        let table: HashMap<&str, WorldPackageFacts> = [(
            "argentavis_character_bp",
            WorldPackageFacts {
                b_is_flyer_dino: Some(true),
                b_can_swim: Some(true),
                parent_stem: Some("primaldinocharacter".to_string()),
                ..WorldPackageFacts::default()
            },
        )]
        .into_iter()
        .collect();
        let mut read = |stem: &str, _v: Option<&str>| table.get(stem).cloned();
        let facts = resolve_species_with("Argentavis_Character_BP_C", None, &mut read).expect("resolvable");
        assert!(facts.is_flyer_dino);
        assert!(facts.is_amphibious, "can swim but not strictly water");
        assert!(!facts.is_water_dino);
        assert_eq!(facts.tamed_base_health_mult, 1.0);
        assert_eq!(facts.max_status_values, [0.0; 12]);
    }

    #[test]
    fn harvest_entries_inherit_from_parent_component() {
        let table: HashMap<&str, WorldPackageFacts> = [
            (
                "myharvestcomponent",
                WorldPackageFacts {
                    parent_stem: Some("primalharvestingcomponent_generic".to_string()),
                    ..WorldPackageFacts::default()
                },
            ),
            (
                "primalharvestingcomponent_generic",
                WorldPackageFacts {
                    harvest_entries: Some(vec![
                        HarvestResourceEntryCdo {
                            resource_item: Some(("/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_Metal".to_string(), "PrimalItemResource_Metal_C".to_string())),
                            resource_quantity_multiplier: 2.0,
                            resource_weight: 0.5,
                            b_give_to_inventory: true,
                        },
                        HarvestResourceEntryCdo {
                            resource_item: None,
                            resource_quantity_multiplier: 1.0,
                            resource_weight: 0.0,
                            b_give_to_inventory: false,
                        },
                    ]),
                    parent_stem: Some("primalharvestingcomponent".to_string()),
                    ..WorldPackageFacts::default()
                },
            ),
        ]
        .into_iter()
        .collect();
        let mut read = |stem: &str, _v: Option<&str>| table.get(stem).cloned();
        let facts = resolve_harvest_with("MyHarvestComponent_C", None, &mut read).expect("resolvable");
        assert_eq!(facts.entries.len(), 2);
        assert_eq!(facts.entries[0].resource_quantity_multiplier, 2.0);
        assert!(!facts.entries[1].b_give_to_inventory);
    }

    #[test]
    fn cache_without_roots_returns_none_and_defaults_are_native() {
        let mut cache = WorldCdoCache::new();
        assert_eq!(cache.engram_entry("EngramEntry_StonePick_C"), None);
        assert_eq!(cache.species("Rex_Character_BP_C"), None);
        assert_eq!(cache.harvest_entries("PrimalHarvestingComponent_MetalRock_C"), None);
        // The native component class itself resolves to the empty default table.
        let native = cache.harvest_entries("PrimalHarvestingComponent_C").expect("native head defaults");
        assert!(native.entries.is_empty());
        let engram = EngramCdoFacts::default_for("EngramEntry_StonePick_C");
        assert_eq!((engram.required_character_level, engram.required_engram_points), (1, 0));
        assert_eq!(SpeciesCdoFacts::default_for("Rex_Character_BP_C").tamed_base_health_mult, 1.0);
    }
}
