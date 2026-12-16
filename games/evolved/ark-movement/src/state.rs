//! Movement modes, PDB-verified parameters, mutable character state, inputs, and events.

use crate::collision::{Capsule, FindFloorResult};
use crate::math::{
    DEFAULT_GRAVITY_Z, DINO_CLIENT_ERROR_TOLERANCE_MOVING_FLYING,
    DINO_CLIENT_ERROR_TOLERANCE_STOPPED, Rotator, Vec3, walkable_floor_angle_from_z,
    walkable_floor_z_from_angle,
};

/// UE 4.5 `EMovementMode` enum.
///
/// Verified against `PackNetworkMovementMode` (`0x24b46d0`), `ApplyNetworkMovementMode`
/// (`0x24b4720`), `GetMaxSpeed` (`0x24bbdc0`), and `StartNewPhysics` (`0x24bbb10`):
/// UE 4.5 does NOT have `MOVE_NavWalking` in the enum (`MOVE_Custom = 5`, `MOVE_MAX = 6`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u8)]
pub enum MovementMode {
    #[default]
    None = 0,
    Walking = 1,
    Falling = 2,
    Swimming = 3,
    Flying = 4,
    Custom = 5,
}

impl MovementMode {
    pub const MOVE_MAX: u8 = 6;

    /// UE 4.5 `PackNetworkMovementMode` (`0x24b46d0`): `< 5` packs as discriminant,
    /// `Custom` packs as `6 + custom_mode`.
    #[inline]
    pub const fn pack(self, custom_mode: u8) -> u8 {
        match self {
            Self::Custom => Self::MOVE_MAX.saturating_add(custom_mode),
            other => other as u8,
        }
    }

    /// UE 4.5 `ApplyNetworkMovementMode` (`0x24b4720`).
    #[inline]
    pub const fn unpack(packed: u8) -> (Self, u8) {
        if packed < Self::MOVE_MAX {
            let mode = match packed {
                0 => Self::None,
                1 => Self::Walking,
                2 => Self::Falling,
                3 => Self::Swimming,
                4 => Self::Flying,
                _ => Self::Custom,
            };
            (mode, 0)
        } else {
            (Self::Custom, packed - Self::MOVE_MAX)
        }
    }
}

/// ARK custom movement sub-modes (`CustomMovementMode` byte when `MovementMode::Custom`).
pub mod custom_mode {
    pub const NONE: u8 = 0;
    /// Wild dino nav-walking / ground-snapping AI locomotion.
    pub const NAV_WALKING: u8 = 1;
    /// Climbing / grapple target interpolation (`MovementModeCustomClimbing_TargetPosition`).
    pub const CLIMBING: u8 = 2;
}

/// Compressed input flags bitmask matching UE4 `FSavedMove_Character::CompressedFlags`.
pub mod compressed_flags {
    pub const JUMP_PRESSED: u8 = 0x01;
    pub const WANTS_TO_CROUCH: u8 = 0x02;
    pub const WANTS_TO_PRONE: u8 = 0x04;
}

/// Immutable / configurable character movement parameters.
///
/// Every default value in `MovementParams::default()` is verified against
/// `UCharacterMovementComponent::UCharacterMovementComponent` (`0x24b2700`),
/// `UShooterCharacterMovement::UShooterCharacterMovement` (`0xbb81c0`), and
/// `UPhysicsSettings` (`0x2d4a670`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MovementParams {
    pub max_step_height: f32,
    pub jump_z_velocity: f32,
    pub jump_off_jump_z_factor: f32,
    pub walkable_floor_z: f32,
    pub walkable_floor_angle: f32,
    pub gravity_scale: f32,
    pub world_gravity_z: f32,
    /// `APrimalCharacter` gravity multiplier (`UShooterCharacterMovement::GetGravityZ`, `0xbc0190`).
    pub character_gravity_multiplier: f32,
    pub ground_friction: f32,
    pub max_walk_speed: f32,
    pub max_walk_speed_crouched: f32,
    pub max_walk_speed_prone: f32,
    pub max_custom_movement_speed: f32,
    pub max_swim_speed: f32,
    pub max_fly_speed: f32,
    /// `UShooterCharacterMovement::MaxSpeedMultiplier` (`+0x540`, default `1.0f`).
    pub max_speed_multiplier: f32,
    /// `APrimalCharacter` movement speed modifier (`UShooterCharacterMovement::GetMaxSpeed`, `0xbb857b`).
    pub character_speed_modifier: f32,
    /// `APrimalCharacter` jump Z velocity modifier (`UShooterCharacterMovement::GetJumpZVelocity`, `0xbb85f4`).
    pub character_jump_z_modifier: f32,
    /// `APrimalCharacter` fluid friction multiplier (`+0x6b4` in `PhysSwimming`/`PhysFlying`/`PhysFalling`).
    pub character_fluid_friction_multiplier: f32,
    pub max_acceleration: f32,
    pub braking_deceleration_walking: f32,
    pub braking_deceleration_falling: f32,
    pub braking_deceleration_swimming: f32,
    pub braking_deceleration_flying: f32,
    pub air_control: f32,
    pub air_control_boost_multiplier: f32,
    pub air_control_boost_velocity_threshold: f32,
    pub falling_lateral_friction: f32,
    pub standing_capsule: Capsule,
    pub crouched_half_height: f32,
    pub prone_half_height: f32,
    pub buoyancy: f32,
    pub perch_radius_threshold: f32,
    pub perch_additional_height: f32,
    pub max_out_of_water_step_height: f32,
    pub out_of_water_z: f32,
    pub jump_out_of_water_pitch: f32,
    pub mass: f32,
    pub max_simulation_time_step: f32,
    pub max_simulation_iterations: i32,
    pub ledge_check_threshold: f32,
    pub upper_impact_normal_scale: f32,
    pub maintain_horizontal_ground_velocity: bool,
    pub can_walk_off_ledges: bool,
    pub can_walk_off_ledges_when_crouching: bool,
    pub can_slide: bool,
    pub force_max_accel: bool,
    pub requested_move_use_acceleration: bool,
    pub reduce_backwards_movement: bool,
    pub backwards_max_speed_multiplier: f32,
    pub backwards_movement_dot_threshold: f32,
    pub prevent_exiting_water: bool,
    pub prevent_entering_water: bool,
    pub swimming_accel_z_multiplier: f32,
    /// Optional character terminal velocity override (`> 0` overrides physics volume, `NewFallVelocity` `0x24bcc0d`).
    pub custom_terminal_velocity: f32,
    /// ARK `ServerMove` tolerances.
    pub player_client_error_tolerance_override: f32,
    pub dino_client_error_tolerance_stopped: f32,
    pub dino_client_error_tolerance_moving_flying: f32,
    pub replicate_relative_to_attached_parent: bool,
    pub server_correct_for_movement_mode_changes: bool,
    pub disable_timestamp_verification: bool,
    pub min_time_between_timestamp_resets: f32,
    pub default_land_mode: MovementMode,
    pub default_water_mode: MovementMode,
}

impl Default for MovementParams {
    fn default() -> Self {
        let walkable_floor_z = f32::from_bits(0x3f35_c28f); // 0.71f
        Self {
            max_step_height: 45.0,
            jump_z_velocity: 420.0,
            jump_off_jump_z_factor: 0.5,
            walkable_floor_z,
            walkable_floor_angle: walkable_floor_angle_from_z(walkable_floor_z),
            gravity_scale: 1.0,
            world_gravity_z: DEFAULT_GRAVITY_Z,
            character_gravity_multiplier: 1.0,
            ground_friction: 8.0,
            max_walk_speed: 600.0,
            max_walk_speed_crouched: 300.0,
            max_walk_speed_prone: 100.0,
            max_custom_movement_speed: 600.0,
            max_swim_speed: 300.0,
            max_fly_speed: 600.0,
            max_speed_multiplier: 1.0,
            character_speed_modifier: 1.0,
            character_jump_z_modifier: 1.0,
            character_fluid_friction_multiplier: 1.0,
            max_acceleration: 2048.0,
            braking_deceleration_walking: 2048.0,
            braking_deceleration_falling: 0.0,
            braking_deceleration_swimming: 0.0,
            braking_deceleration_flying: 0.0,
            air_control: f32::from_bits(0x3d4c_cccd), // 0.05f
            air_control_boost_multiplier: 2.0,
            air_control_boost_velocity_threshold: 25.0,
            falling_lateral_friction: 0.0,
            standing_capsule: Capsule::STANDARD_PLAYER,
            crouched_half_height: 40.0,
            prone_half_height: 18.0,
            buoyancy: 1.0,
            perch_radius_threshold: 0.0,
            perch_additional_height: 40.0,
            max_out_of_water_step_height: 40.0,
            out_of_water_z: 420.0,
            jump_out_of_water_pitch: 11.25,
            mass: 100.0,
            max_simulation_time_step: f32::from_bits(0x3d4c_cccd), // 0.05f
            max_simulation_iterations: 8,
            ledge_check_threshold: 4.0,
            upper_impact_normal_scale: 0.5,
            maintain_horizontal_ground_velocity: true,
            can_walk_off_ledges: true,
            can_walk_off_ledges_when_crouching: true,
            can_slide: true,
            force_max_accel: false,
            requested_move_use_acceleration: true,
            reduce_backwards_movement: false,
            backwards_max_speed_multiplier: f32::from_bits(0x3f33_3333), // 0.7f
            backwards_movement_dot_threshold: f32::from_bits(0xbe85_1eb8), // -0.26f
            prevent_exiting_water: false,
            prevent_entering_water: false,
            swimming_accel_z_multiplier: 2.0,
            custom_terminal_velocity: 0.0,
            player_client_error_tolerance_override: 0.0,
            dino_client_error_tolerance_stopped: DINO_CLIENT_ERROR_TOLERANCE_STOPPED,
            dino_client_error_tolerance_moving_flying: DINO_CLIENT_ERROR_TOLERANCE_MOVING_FLYING,
            replicate_relative_to_attached_parent: false,
            server_correct_for_movement_mode_changes: true,
            disable_timestamp_verification: false,
            min_time_between_timestamp_resets: 240.0,
            default_land_mode: MovementMode::Walking,
            default_water_mode: MovementMode::Swimming,
        }
    }
}

impl MovementParams {
    pub fn set_walkable_floor_angle(&mut self, angle_deg: f32) {
        self.walkable_floor_angle = angle_deg.clamp(0.0, 90.0);
        self.walkable_floor_z = walkable_floor_z_from_angle(self.walkable_floor_angle);
    }

    pub fn set_walkable_floor_z(&mut self, z: f32) {
        self.walkable_floor_z = z.clamp(0.0, 1.0);
        self.walkable_floor_angle = walkable_floor_angle_from_z(self.walkable_floor_z);
    }
}

/// Notable discrete movement events emitted during a tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MovementEvent {
    ModeChanged { from: MovementMode, to: MovementMode, custom: u8 },
    Landed { impact_z: f32 },
    JumpApex { location_z: f32 },
    SteppedUp { delta_z: f32 },
    EnteredWater { surface_z: f32 },
    ExitedWater { surface_z: f32 },
    /// ARK wild-dino stuck-in-floor destruction (`ResolvePenetrationImpl`, `BadFloorPenetrationCount > 10`).
    WildDinoDestroyedInFloor { count: i32 },
}

/// Per-tick control input applied before `perform_movement`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MovementInput {
    /// Desired input acceleration vector (before `ConstrainInputAcceleration` / `ScaleInputAcceleration`).
    pub acceleration: Vec3,
    /// Compressed flags (`JUMP_PRESSED`, `WANTS_TO_CROUCH`, `WANTS_TO_PRONE`).
    pub compressed_flags: u8,
    /// Optional AI path-following requested velocity (used by wild dino nav-walking / `RequestDirectMove`).
    pub requested_velocity: Option<Vec3>,
    /// True when `RequestDirectMove` requested max speed (`bRequestedMoveWithMaxSpeed`).
    pub requested_move_with_max_speed: bool,
    /// Optional facing rotation update.
    pub rotation: Option<Rotator>,
}

/// Full mutable state of a moving character / dino.
#[derive(Clone, Debug, PartialEq)]
pub struct MovementState {
    pub location: Vec3,
    pub rotation: Rotator,
    pub velocity: Vec3,
    pub acceleration: Vec3,
    pub pending_force: Vec3,
    pub pending_impulse: Vec3,
    pub pending_launch: Vec3,
    pub has_pending_launch: bool,
    pub movement_mode: MovementMode,
    pub custom_movement_mode: u8,
    pub current_floor: FindFloorResult,
    pub capsule: Capsule,
    pub analog_input_modifier: f32,
    pub is_crouching: bool,
    pub is_prone: bool,
    pub wants_to_crouch: bool,
    pub wants_to_prone: bool,
    pub is_dragging_character: bool,
    pub dragging_max_speed: f32,
    pub just_teleported: bool,
    pub force_next_floor_check: bool,
    pub notify_apex: bool,
    pub has_requested_velocity: bool,
    pub requested_velocity: Vec3,
    pub requested_move_with_max_speed: bool,
    /// `UCharacterMovementComponent::BadFloorPenetrationCount` (`Win +0x3e8`, `Linux +0x3e0`).
    pub bad_floor_penetration_count: i32,
    /// True for an awake wild dino (enables stock `BadFloorPenetrationCount > 10` kill rule).
    pub is_awake_wild_dino: bool,
    pub destroyed_by_bad_floor: bool,
    /// Current dynamic movement base id (`0` = static world or none).
    pub movement_base_id: u64,
    pub based_on_dynamic_base: bool,
    pub climbing_target_position: Vec3,
    pub climbing_target_rotation: Rotator,
    pub world_time: f64,
    pub last_landed_time: f64,
    pub last_step_up_time: f64,
    pub events: Vec<MovementEvent>,
}

impl Default for MovementState {
    fn default() -> Self {
        Self {
            location: Vec3::ZERO,
            rotation: Rotator::ZERO,
            velocity: Vec3::ZERO,
            acceleration: Vec3::ZERO,
            pending_force: Vec3::ZERO,
            pending_impulse: Vec3::ZERO,
            pending_launch: Vec3::ZERO,
            has_pending_launch: false,
            movement_mode: MovementMode::Walking,
            custom_movement_mode: 0,
            current_floor: FindFloorResult::default(),
            capsule: Capsule::STANDARD_PLAYER,
            analog_input_modifier: 1.0,
            is_crouching: false,
            is_prone: false,
            wants_to_crouch: false,
            wants_to_prone: false,
            is_dragging_character: false,
            dragging_max_speed: 150.0,
            just_teleported: false,
            force_next_floor_check: true,
            notify_apex: false,
            has_requested_velocity: false,
            requested_velocity: Vec3::ZERO,
            requested_move_with_max_speed: false,
            bad_floor_penetration_count: 0,
            is_awake_wild_dino: false,
            destroyed_by_bad_floor: false,
            movement_base_id: 0,
            based_on_dynamic_base: false,
            climbing_target_position: Vec3::ZERO,
            climbing_target_rotation: Rotator::ZERO,
            world_time: 0.0,
            last_landed_time: -1000.0,
            last_step_up_time: 1000.0,
            events: Vec::new(),
        }
    }
}

impl MovementState {
    pub fn at(location: Vec3, mode: MovementMode) -> Self {
        Self {
            location,
            movement_mode: mode,
            ..Self::default()
        }
    }

    #[inline]
    pub fn is_moving_on_ground(&self) -> bool {
        self.movement_mode == MovementMode::Walking
            || (self.movement_mode == MovementMode::Custom
                && self.custom_movement_mode == custom_mode::NAV_WALKING)
    }

    #[inline]
    pub fn is_falling(&self) -> bool {
        self.movement_mode == MovementMode::Falling
    }

    #[inline]
    pub fn is_swimming(&self) -> bool {
        self.movement_mode == MovementMode::Swimming
    }

    #[inline]
    pub fn is_flying(&self) -> bool {
        self.movement_mode == MovementMode::Flying
    }

    #[inline]
    pub fn is_flying_or_controlled_falling(&self) -> bool {
        self.movement_mode == MovementMode::Flying || self.movement_mode == MovementMode::Falling
    }

    #[inline]
    pub fn packed_movement_mode(&self) -> u8 {
        self.movement_mode.pack(self.custom_movement_mode)
    }

    pub fn set_movement_mode(&mut self, new_mode: MovementMode, new_custom: u8) {
        let custom = if new_mode == MovementMode::Custom { new_custom } else { 0 };
        if self.movement_mode == new_mode && self.custom_movement_mode == custom {
            return;
        }
        let prev = self.movement_mode;
        self.movement_mode = new_mode;
        self.custom_movement_mode = custom;
        if new_mode == MovementMode::Walking || new_mode == MovementMode::None {
            self.velocity.z = 0.0;
        }
        if new_mode != MovementMode::Walking {
            self.current_floor.clear();
            self.movement_base_id = 0;
            self.based_on_dynamic_base = false;
        }
        self.events.push(MovementEvent::ModeChanged {
            from: prev,
            to: new_mode,
            custom,
        });
    }

    pub fn add_force(&mut self, force: Vec3) {
        self.pending_force += force;
    }

    pub fn add_impulse(&mut self, impulse: Vec3, velocity_change: bool, mass: f32) {
        if velocity_change {
            self.pending_impulse += impulse;
        } else if mass > 0.0 {
            self.pending_impulse += impulse / mass;
        }
    }

    pub fn launch(&mut self, velocity: Vec3) {
        self.pending_launch = velocity;
        self.has_pending_launch = true;
    }

    pub fn stop_movement_immediately(&mut self) {
        self.velocity = Vec3::ZERO;
        self.acceleration = Vec3::ZERO;
        self.pending_force = Vec3::ZERO;
        self.pending_impulse = Vec3::ZERO;
    }

    pub fn update_from_compressed_flags(&mut self, flags: u8) {
        self.wants_to_crouch = (flags & compressed_flags::WANTS_TO_CROUCH) != 0;
        self.wants_to_prone = (flags & compressed_flags::WANTS_TO_PRONE) != 0;
    }
}
