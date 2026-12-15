//! PDB-verified UE 4.5 + ARK movement and network reconciliation defaults.
//!
//! Every default matches the constructor constants disassembled from `ShooterGameServer.pdb`:
//! - `UCharacterMovementComponent::UCharacterMovementComponent` (`0x024b2700`)
//! - `UShooterCharacterMovement::UShooterCharacterMovement` (`0x00bb81c0`)
//! - `AGameNetworkManager::AGameNetworkManager` (`0x025430d0`)
//! - `UCharacterMovementComponent::GetPredictionData_Server` (`0x024d5510`)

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
    /// Character speed multiplier returned by `APrimalCharacter` vtable `+0x13e8` (`0x00bb857b`, default `1.0`).
    pub character_speed_multiplier: f32,

    /// `MaxAcceleration` (`+0x1f8`, default `2048.0`).
    pub max_acceleration: f32,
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

    /// `bMaintainHorizontalGroundVelocity` (`+0x394 bit 0`, default `true`).
    pub maintain_horizontal_ground_velocity: bool,
    /// `bCanWalkOffLedges` (`+0x244 bit 27`, default `true`).
    pub can_walk_off_ledges: bool,
    /// `bCanWalkOffLedgesWhenCrouching` (`+0x244 bit 28`, default `true`).
    pub can_walk_off_ledges_when_crouching: bool,
    /// `bAlwaysCheckFloor` (`+0x394 bit 16`, default `true`).
    pub always_check_floor: bool,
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
    /// `bPreventEnteringWater` (`+0x3cc bit 8`, default `false`).
    pub prevent_entering_water: bool,
    /// `bEnableSwimmingOutsideOfWater` (`+0x244 bit 19`, default `false`).
    pub enable_swimming_outside_of_water: bool,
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
            max_acceleration: 2048.0,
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
            max_simulation_time_step: 0.05,
            max_simulation_iterations: 8,
            ledge_check_threshold: 4.0,
            jump_out_of_water_pitch: 11.25,
            minimum_impulse_to_apply: 30.0,
            max_impulse_velocity_magnitude: 0.0,
            max_impulse_velocity_z: 500.0,
            default_land_movement_mode: MovementMode::Walking,
            default_water_movement_mode: MovementMode::Swimming,
            maintain_horizontal_ground_velocity: true,
            can_walk_off_ledges: true,
            can_walk_off_ledges_when_crouching: true,
            always_check_floor: true,
            use_flat_base_for_floor_checks: false,
            force_max_accel: false,
            cheat_flying: false,
            requested_move_use_acceleration: true,
            prevent_exiting_water: false,
            prevent_entering_water: false,
            enable_swimming_outside_of_water: false,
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

    /// Exact `UShooterCharacterMovement::GetGravityZ` (`0x00bc0190`).
    #[inline]
    pub fn gravity_z(&self) -> f32 {
        (self.world_gravity_z * self.gravity_scale) * self.character_gravity_scale
    }
}

/// Network move verification & client error tolerance config (`AGameNetworkManager` +
/// `UCharacterMovementComponent`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NetworkConfig {
    /// `AGameNetworkManager::MAXPOSITIONERRORSQUARED` (`+0x4b0`, `0x41100000` = `9.0`, i.e., 3.0 cm).
    pub max_position_error_squared: f32,
    /// `AGameNetworkManager::MAXNEARZEROVELOCITYSQUARED` (`+0x4b4`, `0x41100000` = `9.0`).
    pub max_near_zero_velocity_squared: f32,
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
    /// Anti-speedhack drift resolution rate (`TimeMargin` decay factor in `ProcessClientTimeStamp`).
    pub time_discrepancy_resolution_rate: f64,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            max_position_error_squared: 9.0,
            max_near_zero_velocity_squared: 9.0,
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
            time_discrepancy_resolution_rate: 1.0,
        }
    }
}
