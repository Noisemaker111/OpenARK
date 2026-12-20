//! PDB-verified UE 4.5 + ARK movement and network reconciliation defaults.
//!
//! Every default matches the constructor constants disassembled from `ShooterGameServer.pdb`:
//! - `UCharacterMovementComponent::UCharacterMovementComponent` (`0x024b2700`)
//! - `UShooterCharacterMovement::UShooterCharacterMovement` (`0x00bb81c0`)
//! - `AGameNetworkManager::AGameNetworkManager` (`0x025430d0`)
//! - `UCharacterMovementComponent::GetPredictionData_Server` (`0x024d5510`)

use crate::math::Rotator;
use crate::types::MovementMode;

/// `UShooterCharacterMovement::ResolvePenetrationImpl` wild dino destruction threshold
/// (`ark-server-abi/src/removal.rs::BAD_FLOOR_PENETRATION_LIMIT`, Linux `0xd8a8b0`).
pub const BAD_FLOOR_PENETRATION_LIMIT: i32 = 10;

/// Character movement configuration (`UCharacterMovementComponent` + `UShooterCharacterMovement`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MovementConfig {
    /// World gravity Z (UE4 `UPhysicsSettings::DefaultGravityZ`, `-980.0` cm/s^2).
    pub world_gravity_z: f32,
    /// `UCharacterMovementComponent::GravityScale` (`+0x1c0`, default `1.0`).
    pub gravity_scale: f32,
    /// `APrimalCharacter` gravity multiplier read in `UShooterCharacterMovement::GetGravityZ` (`0x00bc0190`, default `1.0`).
    pub character_gravity_scale: f32,
    /// `APhysicsVolume::TerminalVelocity` (default `4000.0`).
    pub terminal_velocity: f32,
    /// Optional character terminal velocity override (`> 0.0` overrides physics volume, `NewFallVelocity` `0x024bcc13`).
    pub character_terminal_velocity: f32,
    /// `APhysicsVolume::FluidFriction` in air (default `0.3`).
    pub air_fluid_friction: f32,
    /// `ACharacter` fluid friction multiplier (`+0x6b4`, default `1.0`).
    pub character_fluid_friction_scale: f32,

    /// `MaxStepHeight` (`+0x154`, default `45.0`).
    pub max_step_height: f32,
    /// `JumpZVelocity` (`+0x158`, default `420.0`).
    pub jump_z_velocity: f32,
    /// `JumpOffJumpZFactor` (`+0x15c`, default `0.5`).
    pub jump_off_jump_z_factor: f32,
    /// `WalkableFloorZ` (`+0x174`, default `0.71` = `0x3f35c28f`).
    pub walkable_floor_z: f32,
    /// `GroundFriction` (`+0x1c4`, default `8.0`).
    pub ground_friction: f32,

    /// `MaxWalkSpeed` (`+0x1c8`, default `600.0`).
    pub max_walk_speed: f32,
    /// `MaxWalkSpeedCrouched` (`+0x1cc`, default `300.0`).
    pub max_walk_speed_crouched: f32,
    /// `MaxWalkSpeedProne` (`+0x1d0`, default `100.0`).
    pub max_walk_speed_prone: f32,
    /// `MaxCustomMovementSpeed` (`+0x1d4`, default `600.0`).
    pub max_custom_movement_speed: f32,
    /// `MaxSwimSpeed` (`+0x1d8`, default `300.0`).
    pub max_swim_speed: f32,
    /// `MaxFlySpeed` (`+0x1dc`, default `600.0`).
    pub max_fly_speed: f32,
    /// `UShooterCharacterMovement::MaxSpeedMultiplier` (`+0x540`, default `1.0`).
    pub max_speed_multiplier: f32,
    /// Character speed multiplier returned by `APrimalCharacter::GetMaxSpeedModifier` (`0x1404faa10`, default `1.0`).
    pub character_speed_multiplier: f32,
    /// `APrimalCharacter::MaxDragMovementSpeed` used when `is_dragging_character` is true
    /// (`UShooterCharacterMovement::GetMaxSpeed`, `0x140bb84e0`).
    pub max_drag_movement_speed: f32,
    /// Whether the character is currently dragging a body (`UShooterCharacterMovement::GetMaxSpeed`, `0x140bb84e0`).
    pub is_dragging_character: bool,
    /// Character jump Z modifier multiplied in `UShooterCharacterMovement::GetJumpZVelocity` (`0x140bb85b0`, default `1.0`).
    pub character_jump_z_modifier: f32,

    /// `MaxAcceleration` (`+0x1f8`, default `2048.0`).
    pub max_acceleration: f32,
    /// `ExtraMaxAccelerationModifier` multiplied in `UCharacterMovementComponent::GetMaxAcceleration` (`0x1424bf850`, default `1.0`).
    pub extra_max_acceleration_modifier: f32,
    /// `BrakingDecelerationWalking` (`+0x204`, default `2048.0`).
    pub braking_deceleration_walking: f32,
    /// `BrakingDecelerationFalling` (`+0x208`, default `0.0`).
    pub braking_deceleration_falling: f32,
    /// `BrakingDecelerationSwimming` (`+0x20c`, default `0.0`).
    pub braking_deceleration_swimming: f32,
    /// `BrakingDecelerationFlying` (`+0x210`, default `0.0`).
    pub braking_deceleration_flying: f32,

    /// `AirControl` (`+0x214`, default `0.05`).
    pub air_control: f32,
    /// `AirControlBoostMultiplier` (`+0x218`, default `2.0`).
    pub air_control_boost_multiplier: f32,
    /// `AirControlBoostVelocityThreshold` (`+0x21c`, default `25.0`).
    pub air_control_boost_velocity_threshold: f32,
    /// `FallingLateralFriction` (`+0x220`, default `0.0`).
    pub falling_lateral_friction: f32,

    /// `CrouchedHalfHeight` (`+0x224`, default `40.0`).
    pub crouched_half_height: f32,
    /// `ProneHalfHeight` (`+0x228`, default `18.0`).
    pub prone_half_height: f32,
    /// `Buoyancy` (`+0x22c`, default `1.0`).
    pub buoyancy: f32,
    /// `PerchRadiusThreshold` (`+0x230`, default `0.0`).
    pub perch_radius_threshold: f32,
    /// `PerchAdditionalHeight` (`+0x234`, default `40.0`).
    pub perch_additional_height: f32,
    /// `MaxOutOfWaterStepHeight` (`+0x250`, default `40.0`).
    pub max_out_of_water_step_height: f32,
    /// `OutofWaterZ` (`+0x254`, default `420.0`).
    pub out_of_water_z: f32,
    /// `Mass` (`+0x258`, default `100.0`).
    pub mass: f32,

    /// `BackwardsMaxSpeedMultiplier` (`+0x2b4`, default `0.7`).
    pub backwards_max_speed_multiplier: f32,
    /// `BackwardsMovementDotThreshold` (`+0x2b8`, default `-0.26`).
    pub backwards_movement_dot_threshold: f32,
    /// `bReduceBackwardsMovement` (`+0x244 bit 6`, default `false`).
    pub reduce_backwards_movement: bool,
    /// Character override allowing full backwards speed (`CalcVelocity`, `0x1424be1e0`, default `false`).
    pub force_allow_backwards_movement: bool,

    /// `MaxSimulationTimeStep` (`+0x2e0`, default `0.05`).
    pub max_simulation_time_step: f32,
    /// `MaxSimulationIterations` (`+0x2e4`, default `8`).
    pub max_simulation_iterations: i32,
    /// `LedgeCheckThreshold` (`+0x2e8`, default `4.0`).
    pub ledge_check_threshold: f32,
    /// `JumpOutOfWaterPitch` (`+0x2ec`, default `11.25`).
    pub jump_out_of_water_pitch: f32,
    /// `MinimumImpulseToApply` (`+0x1e8`, default `30.0`).
    pub minimum_impulse_to_apply: f32,
    /// `MaxImpulseVelocityMagnitude` (`+0x1fc`, default `0.0` = uncapped).
    pub max_impulse_velocity_magnitude: f32,
    /// `MaxImpulseVelocityZ` (`+0x200`, default `500.0`).
    pub max_impulse_velocity_z: f32,

    /// `DefaultLandMovementMode` (`+0x390`, default `Walking`).
    pub default_land_movement_mode: MovementMode,
    /// `DefaultWaterMovementMode` (`+0x391`, default `Swimming`).
    pub default_water_movement_mode: MovementMode,
    /// `FNavAgentProperties::bCanSwim` read by SetPostLandedPhysics.
    pub can_swim: bool,
    /// `APrimalCharacter::UnSubmergedWaterMovementMode`.
    pub unsubmerged_water_movement_mode: MovementMode,
    /// `APrimalCharacter::SubmergedWaterMovementMode`.
    pub submerged_water_movement_mode: MovementMode,
    /// Result of the owner's active buff overrides to water jump velocity.
    pub override_water_jump_velocity: Option<f32>,

    /// `bMaintainHorizontalGroundVelocity` (`+0x394 bit 0`, default `true`).
    pub maintain_horizontal_ground_velocity: bool,
    /// `bCanWalkOffLedges` (`+0x244 bit 27`, default `true`).
    pub can_walk_off_ledges: bool,
    /// `bCanWalkOffLedgesWhenCrouching` (`+0x244 bit 28`, default `true`).
    pub can_walk_off_ledges_when_crouching: bool,
    /// `bAlwaysCheckFloor` (`+0x394 bit 16`, default `true`).
    pub always_check_floor: bool,
    /// UCharacterMovementComponent::PhysWalking (0x1424cc6d1), bAlwaysCheckForInvallidFloor.
    pub always_check_for_invalid_floor: bool,
    /// `bUseFlatBaseForFloorChecks` (`+0x394 bit 17`, default `false`).
    pub use_flat_base_for_floor_checks: bool,
    /// `bForceMaxAccel` (`+0x244 bit 23`, default `false`).
    pub force_max_accel: bool,
    /// `bCheatFlying` (`+0x394 bit 10`, default `false`).
    pub cheat_flying: bool,
    /// `bRequestedMoveUseAcceleration` (`+0x394 bit 19`, default `true`).
    pub requested_move_use_acceleration: bool,
    /// `bPreventExitingWater` (`+0x3cc bit 6`, default `false`).
    pub prevent_exiting_water: bool,
    /// `bForcePreventExitingWater` (`Swim` / `PhysFlying` / `SlideAlongSurface`, default `false`).
    pub force_prevent_exiting_water: bool,
    /// `bPreventEnteringWater` (`+0x3cc bit 8`, default `false`).
    pub prevent_entering_water: bool,
    /// `bPreventWaterSurfaceHopping` (`UCharacterMovementComponent` constructor `0x1424b2700`, default `true`).
    pub prevent_water_surface_hopping: bool,
    /// `PreventWaterHoppingPlaneOffset` (`0x1424b2700`, default `0.0`).
    pub prevent_water_hopping_plane_offset: f32,
    /// `ACharacter::bPreventWaterHopCorrectionVelChange` (`PhysSwimming`, `0x1424c28a0`, default `false`).
    pub prevent_water_hop_correction_vel_change: bool,
    /// Character submerged depth threshold used by water-hopping plane (`Swim`, `0x1424c4210`, default `0.5`).
    pub water_submerged_depth_threshold: f32,
    /// `APrimalCharacter::ProneWaterSubmergedDepthThreshold` (0x1404d8dc9..0x1404d8e5e).
    pub prone_water_submerged_depth_threshold: f32,
    /// `bEnableSwimmingOutsideOfWater` (`+0x244 bit 19`, default `false`).
    pub enable_swimming_outside_of_water: bool,
    /// `bCanSlide` (`0x1424b2700`, default `true`).
    pub can_slide: bool,
    /// `bPreventSlidingWhileFalling` (`0x1424b2700`, default `false`).
    pub prevent_sliding_while_falling: bool,
    /// UpperImpactNormalScale from UCharacterMovementComponent::UCharacterMovementComponent (0x1424b2700).
    pub upper_impact_normal_scale: f32,
    /// Impact-force defaults from `UCharacterMovementComponent::UCharacterMovementComponent`.
    pub enable_physics_interaction: bool,
    pub push_force_scaled_to_mass: bool,
    pub scale_push_force_to_velocity: bool,
    pub initial_push_force_factor: f32,
    pub push_force_factor: f32,
    pub push_force_point_z_offset_factor: f32,
    /// `bPreventAddingImpulse` (`0x1424b2700`, default `false`).
    pub prevent_adding_impulse: bool,
    /// `bAllowImpactDeflection` (`+0x244 bit 10`, read by `PhysFalling` `0x1424c5760`). The
    /// `UCharacterMovementComponent` constructor sets it (`bts ecx,0Ah` at `0x1424b2b4e`).
    pub allow_impact_deflection: bool,
    /// An attached UpdatedComponent is required by movement sweeps.
    pub has_updated_component: bool,
    /// `UShooterCharacterMovement::bUseAdditionalLinePenetrationChecks`.
    pub use_additional_line_penetration_checks: bool,
    /// `bWaterBaseOnly` (`UShooterCharacterMovement::IsWalkable`, `0x140bbe8a0`, default `false`).
    pub water_base_only: bool,
    /// `bAllowWaterWalking` (`UShooterCharacterMovement::FloorSweepTest`, `0x140bc20e0`, default `false`).
    pub allow_water_walking: bool,
    /// `bSlipOffLedges` (`0x1424b2700`, default `false`).
    pub slip_off_ledges: bool,
    /// `LedgeSlipPushVelocity` (`0x1424b2700`, default `4000.0`).
    pub ledge_slip_push_velocity: f32,
    /// `LedgeSlipVelocityBuildUpMultiplier` (`0x1424b2700`, default `2.0`).
    pub ledge_slip_velocity_buildup_multiplier: f32,
    /// `LedgeSlipCapsuleRadiusMultiplier` (`0x1424b2700`, default `0.05`).
    pub ledge_slip_capsule_radius_multiplier: f32,
    /// `bAccelerationFollowsRotation` (dino turning in `ApplyRequestedMove`, `0x1424bee90`, default `false`).
    pub acceleration_follows_rotation: bool,
    /// `AccelerationFollowsRotationMinDot` (`0x1424b2700`, default `0.0`).
    pub acceleration_follows_rotation_min_dot: f32,
    /// `SwimmingAccelZMultiplier` (`0x1424b2700`, default `2.0`).
    pub swimming_accel_z_multiplier: f32,
    /// `TamedSwimmingAccelZMultiplier` (`0x1424b2700`, default `2.0`).
    pub tamed_swimming_accel_z_multiplier: f32,
    /// Whether this character/dino is tamed (`ApplyRequestedMove` swimming accel Z, default `false`).
    pub is_tamed: bool,
    /// `LandedPreventRequestedMoveInterval` (`0x1424b2700`, default `-1.0` = disabled).
    pub landed_prevent_requested_move_interval: f32,
    /// `LandedPreventRequestedMoveMinVelocityMagnitude` (`0x1424b2700`, default `140.0`).
    pub landed_prevent_requested_move_min_vel: f32,
    /// `RotationRate` (`0x1424b2700`, default `(0.0, 360.0, 0.0)` deg/s).
    pub rotation_rate: Rotator,
    /// `bOrientRotationToMovement` (`PhysicsRotation`, `0x1424cd950`, default `false`).
    pub orient_rotation_to_movement: bool,
    /// `bUseControllerDesiredRotation` (`PhysicsRotation`, `0x1424cd950`, default `false`).
    pub use_controller_desired_rotation: bool,
    /// `bUseRotationAcceleration` (`0x1424b2700`, default `false`).
    pub use_rotation_acceleration: bool,
    /// `bIgnoreRotationAccelerationWhenSwimming` (`PhysicsRotation`, `0x1424cd950`, default `false`).
    pub ignore_rotation_acceleration_when_swimming: bool,
    /// `RotationAcceleration` (`0x1424b2700`, default `1000.0` deg/s^2).
    pub rotation_acceleration: f32,
    /// `RotationBraking` (`0x1424b2700`, default `2000.0` deg/s^2).
    pub rotation_braking: f32,
    /// `AngleToStartRotationBraking` (`0x1424b2700`, default `30.0` deg).
    pub angle_to_start_rotation_braking: f32,
    /// `bZeroPitchWhenNoAcceleration` (`PhysicsRotation`, `0x1424cd950`, default `false`).
    pub zero_pitch_when_no_acceleration: bool,
    /// `bPreventZeroPitchAndRollWhileFalling` (`0x1424b2700`, default `false`).
    pub prevent_zero_pitch_and_roll_while_falling: bool,
    /// Whether this character is a dino (`PhysFalling` zero-gravity early-out, default `false`).
    pub is_dino: bool,
    /// `APrimalDinoCharacter::bHasRider`.
    pub dino_has_rider: bool,
    /// True for awake wild dinos subject to `ResolvePenetrationImpl` stuck-in-floor destruction.
    pub is_awake_wild_dino: bool,
}

impl Default for MovementConfig {
    fn default() -> Self {
        Self {
            world_gravity_z: -980.0,
            gravity_scale: 1.0,
            character_gravity_scale: 1.0,
            terminal_velocity: 4000.0,
            character_terminal_velocity: 0.0,
            air_fluid_friction: 0.3,
            character_fluid_friction_scale: 1.0,
            max_step_height: 45.0,
            jump_z_velocity: 420.0,
            jump_off_jump_z_factor: 0.5,
            walkable_floor_z: f32::from_bits(0x3f35_c28f), // 0.71
            ground_friction: 8.0,
            max_walk_speed: 600.0,
            max_walk_speed_crouched: 300.0,
            max_walk_speed_prone: 100.0,
            max_custom_movement_speed: 600.0,
            max_swim_speed: 300.0,
            max_fly_speed: 600.0,
            max_speed_multiplier: 1.0,
            character_speed_multiplier: 1.0,
            max_drag_movement_speed: 200.0,
            is_dragging_character: false,
            character_jump_z_modifier: 1.0,
            max_acceleration: 2048.0,
            extra_max_acceleration_modifier: 1.0,
            braking_deceleration_walking: 2048.0,
            braking_deceleration_falling: 0.0,
            braking_deceleration_swimming: 0.0,
            braking_deceleration_flying: 0.0,
            air_control: 0.05,
            air_control_boost_multiplier: 2.0,
            air_control_boost_velocity_threshold: 25.0,
            falling_lateral_friction: 0.0,
            crouched_half_height: 40.0,
            prone_half_height: 18.0,
            buoyancy: 1.0,
            perch_radius_threshold: 0.0,
            perch_additional_height: 40.0,
            max_out_of_water_step_height: 40.0,
            out_of_water_z: 420.0,
            mass: 100.0,
            backwards_max_speed_multiplier: 0.7,
            backwards_movement_dot_threshold: -0.26,
            reduce_backwards_movement: false,
            force_allow_backwards_movement: false,
            max_simulation_time_step: 0.05,
            max_simulation_iterations: 8,
            ledge_check_threshold: 4.0,
            jump_out_of_water_pitch: 11.25,
            minimum_impulse_to_apply: 30.0,
            max_impulse_velocity_magnitude: 0.0,
            max_impulse_velocity_z: 500.0,
            default_land_movement_mode: MovementMode::Walking,
            default_water_movement_mode: MovementMode::Swimming,
            can_swim: true,
            unsubmerged_water_movement_mode: MovementMode::Falling,
            submerged_water_movement_mode: MovementMode::Swimming,
            override_water_jump_velocity: None,
            maintain_horizontal_ground_velocity: true,
            can_walk_off_ledges: true,
            can_walk_off_ledges_when_crouching: true,
            always_check_floor: true,
            always_check_for_invalid_floor: false,
            use_flat_base_for_floor_checks: false,
            force_max_accel: false,
            cheat_flying: false,
            requested_move_use_acceleration: true,
            prevent_exiting_water: false,
            force_prevent_exiting_water: false,
            prevent_entering_water: false,
            prevent_water_surface_hopping: true,
            prevent_water_hopping_plane_offset: 0.0,
            prevent_water_hop_correction_vel_change: false,
            water_submerged_depth_threshold: 0.5,
            prone_water_submerged_depth_threshold: 0.3,
            enable_swimming_outside_of_water: false,
            can_slide: true,
            prevent_sliding_while_falling: false,
            upper_impact_normal_scale: 0.5,
            enable_physics_interaction: true,
            push_force_scaled_to_mass: false,
            scale_push_force_to_velocity: true,
            initial_push_force_factor: 500.0,
            push_force_factor: 750000.0,
            push_force_point_z_offset_factor: -0.75,
            prevent_adding_impulse: false,
            allow_impact_deflection: true,
            has_updated_component: true,
            use_additional_line_penetration_checks: false,
            water_base_only: false,
            allow_water_walking: false,
            slip_off_ledges: false,
            ledge_slip_push_velocity: 4000.0,
            ledge_slip_velocity_buildup_multiplier: 2.0,
            ledge_slip_capsule_radius_multiplier: 0.05,
            acceleration_follows_rotation: false,
            acceleration_follows_rotation_min_dot: 0.0,
            swimming_accel_z_multiplier: 2.0,
            tamed_swimming_accel_z_multiplier: 2.0,
            is_tamed: false,
            landed_prevent_requested_move_interval: -1.0,
            landed_prevent_requested_move_min_vel: 140.0,
            rotation_rate: Rotator::new(0.0, 360.0, 0.0),
            orient_rotation_to_movement: false,
            use_controller_desired_rotation: false,
            use_rotation_acceleration: false,
            ignore_rotation_acceleration_when_swimming: false,
            rotation_acceleration: 1000.0,
            rotation_braking: 2000.0,
            angle_to_start_rotation_braking: 30.0,
            zero_pitch_when_no_acceleration: false,
            prevent_zero_pitch_and_roll_while_falling: false,
            is_dino: false,
            dino_has_rider: false,
            is_awake_wild_dino: false,
        }
    }
}

impl MovementConfig {
    /// Exact `UCharacterMovementComponent::SetWalkableFloorAngle` (`cos(deg)`).
    pub fn set_walkable_floor_angle(&mut self, degrees: f32) {
        self.walkable_floor_z = degrees.clamp(0.0, 90.0).to_radians().cos();
    }

    /// Exact `UCharacterMovementComponent::K2_GetWalkableFloorAngle`.
    pub fn walkable_floor_angle(&self) -> f32 {
        self.walkable_floor_z.clamp(-1.0, 1.0).acos().to_degrees()
    }

    /// Exact `UShooterCharacterMovement::GetGravityZ` (`0x140bc0190`).
    #[inline]
    pub fn gravity_z(&self) -> f32 {
        self.character_movement_gravity_z() * self.character_gravity_scale
    }

    /// `UCharacterMovementComponent::GetGravityZ` (`0x1424bbd90`).
    #[inline]
    fn character_movement_gravity_z(&self) -> f32 {
        self.world_gravity_z * self.gravity_scale
    }

    /// Exact `UCharacterMovementComponent::GetMaxAcceleration` (`0x1424bf850`).
    #[inline]
    pub fn effective_max_acceleration(&self) -> f32 {
        self.extra_max_acceleration_modifier * self.max_acceleration
    }

    /// Exact `UShooterCharacterMovement::GetJumpZVelocity` (`0x140bb85b0`).
    #[inline]
    pub fn effective_jump_z_velocity(&self) -> f32 {
        self.jump_z_velocity * self.character_jump_z_modifier
    }

    /// Exact `UShooterCharacterMovement::GetDefaultMaxSpeed` baby-age scaling (`0x140bb8620`).
    #[inline]
    pub fn scale_baby_speed(base_speed: f32, baby_speed_multiplier: f32, baby_age: f32) -> f32 {
        let age = baby_age.clamp(0.0, 1.0);
        base_speed * (baby_speed_multiplier + (1.0 - baby_speed_multiplier) * age)
    }
}

/// Inputs to `UPrimalCharacterStatusComponent::GetMovementSpeedModifier` (`0x14057ac90`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StatusSpeedParams {
    pub force_default_speed: bool,
    pub dont_use_speed_multiple_as_speed: bool,
    pub use_status_speed_modifiers: bool,
    pub freeze_status_values: bool,
    pub speed_stat_bonus: f32,
    pub current_weight: f32,
    pub max_weight: f32,
    pub weight_speed_decrease_power: f32,
    pub is_winded: bool,
    pub winded_speed_modifier: f32,
    pub winded_speed_modifier_swimming_or_flying: f32,
    pub is_injured: bool,
    pub injured_speed_modifier: f32,
    pub is_encumbered: bool,
    pub status_speed_modifier_only_full_or_none: bool,
    pub ignore_status_speed_modifier_if_swimming: bool,
    pub is_running: bool,
    pub running_use_default_speed: bool,
    pub is_tamed_land_dino_swimming: bool,
    pub tamed_land_dino_swim_speed_effectiveness: f32,
    pub can_suffocate: bool,
    pub max_oxygen: f32,
    pub default_max_oxygen: f32,
    pub extra_oxygen_speed_stat_multiplier: f32,
    pub world_oxygen_swim_speed_multiplier: f32,
}

impl Default for StatusSpeedParams {
    fn default() -> Self {
        Self {
            force_default_speed: false,
            dont_use_speed_multiple_as_speed: false,
            use_status_speed_modifiers: true,
            freeze_status_values: false,
            speed_stat_bonus: 0.0,
            current_weight: 0.0,
            max_weight: 100.0,
            weight_speed_decrease_power: 16.0,
            is_winded: false,
            winded_speed_modifier: 0.5,
            winded_speed_modifier_swimming_or_flying: 0.5,
            is_injured: false,
            injured_speed_modifier: 0.5,
            is_encumbered: false,
            status_speed_modifier_only_full_or_none: false,
            ignore_status_speed_modifier_if_swimming: false,
            is_running: false,
            running_use_default_speed: false,
            is_tamed_land_dino_swimming: false,
            tamed_land_dino_swim_speed_effectiveness: 1.0,
            can_suffocate: false,
            max_oxygen: 100.0,
            default_max_oxygen: 100.0,
            extra_oxygen_speed_stat_multiplier: 0.0,
            world_oxygen_swim_speed_multiplier: 1.0,
        }
    }
}

impl StatusSpeedParams {
    /// Computes the exact status-component movement speed multiplier matching
    /// `UPrimalCharacterStatusComponent::GetMovementSpeedModifier` (`0x14057ac90`).
    pub fn compute_multiplier(&self, mode: MovementMode) -> f32 {
        if self.force_default_speed {
            return 1.0;
        }
        let speed_bonus = if !self.is_tamed_land_dino_swimming {
            self.speed_stat_bonus
        } else {
            1.0 + (self.speed_stat_bonus - 1.0) * self.tamed_land_dino_swim_speed_effectiveness
        };
        let base_mult = if self.dont_use_speed_multiple_as_speed {
            1.0
        } else {
            speed_bonus + 1.0
        };
        let mut mult = base_mult;

        if self.use_status_speed_modifiers || self.current_weight > 0.0 {
            if self.freeze_status_values {
                return 0.0;
            }
            if self.is_winded {
                if mode == MovementMode::Walking {
                    mult *= self.winded_speed_modifier;
                } else {
                    mult *= self.winded_speed_modifier_swimming_or_flying;
                }
            }
            if self.is_injured {
                mult *= self.injured_speed_modifier;
            }
            if self.max_weight > 0.0 && self.current_weight > 0.0 {
                let ratio = (self.current_weight / self.max_weight).min(1.0);
                mult *= 1.0 - ratio.powf(self.weight_speed_decrease_power);
            }
            if mult < 0.1 {
                mult = 0.0;
            }
            if mode == MovementMode::Swimming && self.can_suffocate && self.default_max_oxygen > 0.0 {
                let oxy_bonus = (self.max_oxygen / self.default_max_oxygen - 1.0).max(0.0);
                let mut oxy_mult =
                    self.extra_oxygen_speed_stat_multiplier * self.world_oxygen_swim_speed_multiplier * oxy_bonus
                        + 1.0;
                if self.is_tamed_land_dino_swimming {
                    oxy_mult = 1.0 + (oxy_mult - 1.0) * self.tamed_land_dino_swim_speed_effectiveness;
                }
                mult *= oxy_mult;
            }
            if self.status_speed_modifier_only_full_or_none {
                if self.is_encumbered {
                    mult = 0.0;
                } else if mult > 0.0 {
                    mult = base_mult;
                }
            }
            if self.ignore_status_speed_modifier_if_swimming && mode == MovementMode::Swimming {
                return if self.is_encumbered { 0.0 } else { 1.6 };
            }
        }
        if self.running_use_default_speed && self.is_running {
            return 1.0;
        }
        mult
    }
}

/// Composite character/dino speed modifiers matching
/// `APrimalCharacter::GetMaxSpeedModifier` (`0x1404faa10`) and
/// `APrimalDinoCharacter::GetMaxSpeedModifier` (`0x14064ceb0`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PrimalSpeedModifiers {
    pub status: StatusSpeedParams,
    /// `APrimalCharacter::RunningSpeedModifier` when sprinting (default `1.0`).
    pub running_speed_modifier: f32,
    /// `APrimalCharacter::GetExtraMaxSpeedModifier` (buffs/debuffs/water-drag, default `1.0`).
    pub extra_max_speed_modifier: f32,
    /// True if character is immobilized (returns `0.0`).
    pub is_immobilized: bool,
    /// Dino-only: multiplier for tamed vs untamed (`UntamedRunningSpeedModifier` etc., default `1.0`).
    pub dino_tamed_or_wild_modifier: f32,
    /// Dino-only: rider / charging / gender / wild-scale composite multiplier (default `1.0`).
    pub dino_extra_modifier: f32,
}

impl Default for PrimalSpeedModifiers {
    fn default() -> Self {
        Self {
            status: StatusSpeedParams::default(),
            running_speed_modifier: 1.0,
            extra_max_speed_modifier: 1.0,
            is_immobilized: false,
            dino_tamed_or_wild_modifier: 1.0,
            dino_extra_modifier: 1.0,
        }
    }
}

impl PrimalSpeedModifiers {
    /// Computes the combined `character_speed_multiplier` for the current movement mode.
    pub fn compute(&self, mode: MovementMode) -> f32 {
        if self.is_immobilized {
            return 0.0;
        }
        let status_mult = self.status.compute_multiplier(mode);
        let run_mult = if self.status.is_running { self.running_speed_modifier } else { 1.0 };
        status_mult
            * run_mult
            * self.extra_max_speed_modifier
            * self.dino_tamed_or_wild_modifier
            * self.dino_extra_modifier
    }
}

/// Network move verification & client error tolerance config (`AGameNetworkManager` +
/// `UCharacterMovementComponent`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NetworkConfig {
    /// `AGameNetworkManager::MAXPOSITIONERRORSQUARED` (`+0x4b0`, `0x41100000` = `9.0`, i.e., 3.0 cm).
    pub max_position_error_squared: f32,
    /// `AGameNetworkManager::MAXCLIENTUPDATEINTERVAL` (`+0x4bc`, `0x3e800000` = `0.25` s).
    pub max_client_update_interval: f32,
    /// `AGameNetworkManager::ClientAuthorativePosition` (`+0x4c0`, default `false`).
    pub client_authoritative_position: bool,
    /// `FNetworkPredictionData_Server_Character::MaxResponseTime` (`+0x68`, `0x3e000000` = `0.125` s).
    pub max_response_time: f32,
    /// `UCharacterMovementComponent::MinTimeBetweenTimeStampResets` (`+0x4c0`, `0x43700000` = `240.0` s).
    pub min_time_between_timestamp_resets: f32,
    /// Dynamic-base squared position tolerance (`0x41c80000` = `25.0`, `ServerMoveHandleClientError` `0x024da2d7`).
    pub dynamic_base_error_squared: f32,
    /// Attached-parent Z-only squared tolerance (`0x43960000` = `300.0`, `ServerMoveHandleClientError` `0x024da289`).
    pub attached_parent_error_squared: f32,
    /// `PlayerClientPositionErrorToleranceOverride` (`+0x264`, `0.0` = disabled).
    pub player_position_error_tolerance_override: f32,
    /// `DinoClientPositionErrorToleranceStopped` (`+0x25c`, `0x45610000` = `3600.0`, 60 cm).
    pub dino_position_error_tolerance_stopped: f32,
    /// `DinoClientPositionErrorToleranceMovingFlying` (`+0x260`, `0x47ef4200` = `122500.0`, 350 cm).
    pub dino_position_error_tolerance_moving_flying: f32,
    /// Dino rotation error tolerance in degrees (`0x41700000` = `15.0`, `0x024d8bc8`).
    pub dino_rotation_error_tolerance_degrees: f32,
    /// `bServerCorrectForMovementModeChanges` (`+0x244 bit 20`, default `true` per `0x024b2ca3`).
    pub server_correct_for_movement_mode_changes: bool,
    /// `bReplicateRelativeToAttachedParent` (`+0x150 bit 0`, default `false`).
    pub replicate_relative_to_attached_parent: bool,
    /// `bDisableTimestampVerification` (`+0x394 bit 25`, default `false`).
    pub disable_timestamp_verification: bool,
    /// `GSpeedHackMultiplier` (`0x1448b2ab4`, `1.0f`, `-speedhackbias=` in `FEngineLoop::PreInit`
    /// `0x1401b6689`): `TimeMargin` decay factor in `ProcessClientTimeStamp` (`0x1424d9564`).
    pub speed_hack_multiplier: f32,
    /// `GIsUsingSpeedHackDetection` (`FEngineLoop::PreInit` `0x1401b665d`, false only with
    /// `-noantispeedhack`).
    pub using_speed_hack_detection: bool,
    /// `AGameNetworkManager::MoveRepSize` used by `WithinUpdateDelayBounds` (`0x1425432a0`, default `64.0`).
    pub move_rep_size: f32,
    /// Player connection `CurrentNetSpeed` bytes/s for `WithinUpdateDelayBounds` (`0.0` = disabled).
    pub current_net_speed: f32,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            max_position_error_squared: 9.0,
            max_client_update_interval: 0.25,
            client_authoritative_position: false,
            max_response_time: 0.125,
            min_time_between_timestamp_resets: 240.0,
            dynamic_base_error_squared: 25.0,
            attached_parent_error_squared: 300.0,
            player_position_error_tolerance_override: 0.0,
            dino_position_error_tolerance_stopped: 3600.0,
            dino_position_error_tolerance_moving_flying: 122500.0,
            dino_rotation_error_tolerance_degrees: 15.0,
            server_correct_for_movement_mode_changes: true,
            replicate_relative_to_attached_parent: false,
            disable_timestamp_verification: false,
            speed_hack_multiplier: 1.0,
            using_speed_hack_detection: true,
            move_rep_size: 64.0,
            current_net_speed: 0.0,
        }
    }
}
