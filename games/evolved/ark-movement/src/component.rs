//! Top-level `CharacterMovement` component (`UCharacterMovementComponent` + `UShooterCharacterMovement`).
//!
//! Verified against `ShooterGameServer.pdb`:
//! - `UCharacterMovementComponent::PerformMovement` (`0x024b9560`)
//! - `UCharacterMovementComponent::StartNewPhysics` (`0x024bbb10`)
//! - `UCharacterMovementComponent::GetMaxSpeed` (`0x024bbdc0`) + `UShooterCharacterMovement::GetMaxSpeed` (`0x00bb84e0`)
//! - `UCharacterMovementComponent::DoJump` (`0x024b35c0`)
//! - `UCharacterMovementComponent::Launch` (`0x024b3810`) / `HandlePendingLaunch` (`0x024b3840`)
//! - `UCharacterMovementComponent::AddImpulse` (`0x024cf640`) / `AddForce` (`0x024cfbc0`) / `ApplyAccumulatedForces` (`0x024dc5d0`)
//! - `UCharacterMovementComponent::UpdateFromCompressedFlags` (`0x024de9a0`)

use crate::collision::CollisionQuery;
use crate::config::MovementConfig;
use crate::floor::maintain_horizontal_ground_velocity;
use crate::math::{KINDA_SMALL_NUMBER, MIN_TICK_TIME, Rotator, SMALL_NUMBER, Vec3};
use crate::types::{
    BaseId, BoneName, CUSTOM_MOVE_LADDER, CapsuleShape, CompressedFlags, FindFloorResult,
    MovementEvent, MovementInput, MovementMode,
};

type OverrideSwimmingVelocity = fn(&mut Vec3, Vec3, f32, f32, f32);

/// Owner state read by the native survivor's swimming tick.
#[derive(Clone, Debug)]
pub struct SwimmingOwnerState {
    pub conscious: bool,
    pub is_riding: bool,
    pub is_on_seating_structure: bool,
    pub is_climbing: bool,
    /// Result of the active weapon virtual at +0xd38, when a weapon is equipped.
    pub current_weapon_is_climbing_pick: Option<bool>,
    pub allow_full_submerged_check: bool,
    pub can_ignore_water: bool,
    pub inside_vacuum_sealed_space: bool,
    pub use_zero_gravity_wander: bool,
    pub can_underwater_walk: bool,
    pub underwater_walking_enabled: bool,
    pub underwater_walking_toggled_on: bool,
    pub is_locally_controlled: bool,
    pub last_time_submerged: f64,
    pub last_submerged_check_location: Vec3,
    pub last_checked_submerged_full: bool,
    pub can_be_pushed: bool,
    pub allows_character_push: bool,
    pub force_big_pushing_time: f64,
    pub override_swimming_acceleration: Option<fn(&mut Vec3, f32)>,
    pub override_swimming_buoyancy: Option<fn(&mut f32, f32, f32)>,
    pub override_swimming_velocity: Option<OverrideSwimmingVelocity>,
    pub override_new_fall_velocity: Option<fn(&mut Vec3, Vec3, f32)>,
}

impl Default for SwimmingOwnerState {
    fn default() -> Self {
        Self {
            conscious: true,
            is_riding: false,
            is_on_seating_structure: false,
            is_climbing: false,
            current_weapon_is_climbing_pick: None,
            allow_full_submerged_check: true,
            can_ignore_water: false,
            inside_vacuum_sealed_space: false,
            use_zero_gravity_wander: false,
            can_underwater_walk: false,
            underwater_walking_enabled: false,
            underwater_walking_toggled_on: false,
            is_locally_controlled: false,
            last_time_submerged: 0.0,
            last_submerged_check_location: Vec3::ZERO,
            last_checked_submerged_full: false,
            can_be_pushed: false,
            allows_character_push: false,
            force_big_pushing_time: 0.0,
            override_swimming_acceleration: None,
            override_swimming_buoyancy: None,
            override_swimming_velocity: None,
            override_new_fall_velocity: None,
        }
    }
}

/// Standalone, engine-free UE 4.5 / ARK character movement component.
#[derive(Clone, Debug)]
pub struct CharacterMovement {
    pub config: MovementConfig,
    pub capsule: CapsuleShape,
    /// Standing capsule half-height (restored when uncrouching/unproning).
    pub standing_half_height: f32,

    pub location: Vec3,
    pub rotation: Rotator,
    pub velocity: Vec3,
    pub acceleration: Vec3,
    pub analog_input_modifier: f32,

    pub movement_mode: MovementMode,
    pub custom_movement_mode: u8,
    pub current_floor: FindFloorResult,
    /// `UCharacterMovementComponent::bForceNextFloorCheck`.
    pub force_next_floor_check: bool,
    /// UShooterCharacterMovement::FloorSweepTest (0x140bc20e0).
    pub last_water_walking_network_time: f64,
    /// `ACharacter::BasedMovement.MovementBase`.
    pub movement_base: Option<BaseId>,
    /// `ACharacter::BasedMovement.BoneName`.
    pub movement_base_bone_name: BoneName,
    /// `ACharacter::BasedMovement.Location`: capsule bottom relative to a dynamic base,
    /// written by `SaveBaseLocation` (`0x1424ba370`).
    pub based_movement_location: Vec3,
    pub crouch_maintains_base_location: bool,
    pub prevent_physics_mode_change: bool,
    /// Network role of the character owner. Standalone server pawns are authoritative.
    pub owner_net_role: u8,
    /// Actor creation time in the world clock, when available.
    pub owner_creation_time: Option<f64>,
    /// `PrimaryComponentTick.bTickEnabled` (`FTickFunction +0x0c` bit 8), gated by every
    /// `ServerMove*_Implementation`.
    pub primary_component_tick_enabled: bool,

    pub is_crouching: bool,
    pub is_prone: bool,
    pub wants_to_crouch: bool,
    pub wants_to_prone: bool,
    pub pressed_jump: bool,
    pub notify_apex: bool,
    pub has_animation_root_motion: bool,
    pub avoidance_lock_timer: f32,
    pub just_teleported: bool,
    pub has_root_motion: bool,
    /// Current owner eye position and rotation for the water jump object sweep.
    pub water_jump_view: Option<(Vec3, Rotator)>,
    pub last_water_check_is_raft: bool,
    pub swimming_owner: SwimmingOwnerState,

    /// Pending forces and impulses accumulated between ticks (`+0x2bc`, `+0x2c8`, `+0x440`).
    pub pending_force_to_apply: Vec3,
    pub pending_impulse_to_apply: Vec3,
    pub pending_launch_velocity: Vec3,

    /// AI / wild-dino path-following requested move (`+0x41c`, `+0x3cc`).
    pub has_requested_velocity: bool,
    pub requested_move_with_max_speed: bool,
    pub requested_velocity: Vec3,

    /// ARK `UCharacterMovementComponent::BadFloorPenetrationCount` (`+0x3e8`, Linux `+0x3e0`).
    pub bad_floor_penetration_count: i32,

    /// Monotonic simulation time in seconds used by ARK cooldown/debounce checks
    /// (`LastLandedTime`, `LastStepUpTime`, `LastSwimTime`, `PreventWaterHopping_LastTimeAtSurface`).
    pub world_time_secs: f64,
    /// `UCharacterMovementComponent::LastLandedTime` (`0x1424b2700`, default `-1000.0`).
    pub last_landed_time: f64,
    /// `UCharacterMovementComponent::LastStepUpTime` (set by `StepUp` `0x1424cac60`; the
    /// constructor `0x1424b2700` initializes it to `1000.0`).
    pub last_step_up_time: f64,
    /// `UCharacterMovementComponent::LastSwimTime` (`0x1424b2700`, default `-1000.0`).
    pub last_swim_time: f64,
    /// `UCharacterMovementComponent::PreventWaterHopping_LastTimeAtSurface` (`0x1424b2700`, default `-1000.0`).
    pub prevent_water_hopping_last_time_at_surface: f64,
    /// `UCharacterMovementComponent::CurrentLedgeSlipPushVelocity` (`0x1424b2700`, default `0.0`).
    pub current_ledge_slip_push_velocity: f32,
    /// `UCharacterMovementComponent::CurrentRotationSpeed` (`PhysicsRotation`, `0x1424cd950`, default `0.0`).
    pub current_rotation_speed: f32,
    /// `UShooterCharacterMovement::ClimbingTargetPosition` (`0x140bb8e00`).
    pub climbing_target_position: Vec3,
    /// `UShooterCharacterMovement::ClimbingTargetRotation` (`0x140bb8e00`).
    pub climbing_target_rotation: Rotator,
    /// Optional `OverrideFlyingVelocity` hook (`PhysFlying`, `0x1424c0d90`, dive/glide flyers).
    pub override_flying_velocity: Option<Vec3>,

    /// Events emitted during the latest `perform_movement` / `server_move` call.
    pub events: Vec<MovementEvent>,
    /// The owner's virtual `GetMaxSpeedModifier`, when it depends on live component state.
    pub max_speed_modifier: Option<MaxSpeedModifier>,
}

/// The owner's `APrimalCharacter::GetMaxSpeedModifier` (vtable `+0x13e8`), which
/// `UShooterCharacterMovement::GetMaxSpeed` (`0x140bb84e0`) calls on every evaluation. It
/// receives the component as it stands at that call. Without one, `get_max_speed` reads
/// `MovementConfig::character_speed_multiplier`.
#[derive(Clone)]
pub struct MaxSpeedModifier(pub std::sync::Arc<dyn Fn(&CharacterMovement) -> f32 + Send + Sync>);

impl std::fmt::Debug for MaxSpeedModifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MaxSpeedModifier")
    }
}

impl Default for CharacterMovement {
    fn default() -> Self {
        let capsule = CapsuleShape::default();
        Self {
            config: MovementConfig::default(),
            capsule,
            standing_half_height: capsule.half_height,
            location: Vec3::ZERO,
            rotation: Rotator::ZERO,
            velocity: Vec3::ZERO,
            acceleration: Vec3::ZERO,
            analog_input_modifier: 1.0,
            movement_mode: MovementMode::Walking,
            custom_movement_mode: 0,
            current_floor: FindFloorResult::default(),
            force_next_floor_check: false,
            last_water_walking_network_time: 0.0,
            movement_base: None,
            crouch_maintains_base_location: true,
            prevent_physics_mode_change: false,
            owner_net_role: 3,
            owner_creation_time: None,
            movement_base_bone_name: BoneName::NONE,
            based_movement_location: Vec3::ZERO,
            primary_component_tick_enabled: true,
            is_crouching: false,
            is_prone: false,
            wants_to_crouch: false,
            wants_to_prone: false,
            pressed_jump: false,
            notify_apex: false,
            has_animation_root_motion: false,
            avoidance_lock_timer: 0.0,
            just_teleported: false,
            has_root_motion: false,
            water_jump_view: None,
            last_water_check_is_raft: false,
            swimming_owner: SwimmingOwnerState::default(),
            pending_force_to_apply: Vec3::ZERO,
            pending_impulse_to_apply: Vec3::ZERO,
            pending_launch_velocity: Vec3::ZERO,
            has_requested_velocity: false,
            requested_move_with_max_speed: false,
            requested_velocity: Vec3::ZERO,
            bad_floor_penetration_count: 0,
            world_time_secs: 0.0,
            last_landed_time: -1000.0,
            last_step_up_time: 1000.0,
            last_swim_time: -1000.0,
            prevent_water_hopping_last_time_at_surface: -1000.0,
            current_ledge_slip_push_velocity: 0.0,
            current_rotation_speed: 0.0,
            climbing_target_position: Vec3::ZERO,
            climbing_target_rotation: Rotator::ZERO,
            override_flying_velocity: None,
            events: Vec::new(),
            max_speed_modifier: None,
        }
    }
}

impl CharacterMovement {
    pub fn new(location: Vec3, capsule: CapsuleShape, config: MovementConfig) -> Self {
        Self {
            config,
            capsule,
            standing_half_height: capsule.half_height,
            location,
            ..Self::default()
        }
    }

    /// Exact `UCharacterMovementComponent::GetMaxSpeed` (`0x1424bbdc0`) +
    /// `UShooterCharacterMovement::GetMaxSpeed` (`0x140bb84e0`).
    #[inline]
    pub fn get_max_speed(&self) -> f32 {
        let mut base = match self.movement_mode {
            MovementMode::Walking | MovementMode::NavWalking => {
                if self.is_prone {
                    self.config.max_walk_speed_prone
                } else if self.is_crouching {
                    self.config.max_walk_speed_crouched
                } else {
                    self.config.max_walk_speed
                }
            }
            MovementMode::Falling => self.config.max_walk_speed,
            MovementMode::Swimming => self.config.max_swim_speed,
            MovementMode::Flying => self.config.max_fly_speed,
            MovementMode::Custom => self.config.max_custom_movement_speed,
            MovementMode::None => 1.0,
        };
        if self.config.is_dragging_character {
            base = base.min(self.config.max_drag_movement_speed);
        }
        let modifier = match &self.max_speed_modifier {
            Some(owner) => (owner.0)(self),
            None => self.config.character_speed_multiplier,
        };
        (base * modifier) * self.config.max_speed_multiplier
    }

    /// Exact `UCharacterMovementComponent::GetMaxAcceleration` (`0x1424bf850`).
    #[inline]
    pub fn get_max_acceleration(&self) -> f32 {
        self.config.effective_max_acceleration()
    }

    /// Exact `UShooterCharacterMovement::GetJumpZVelocity` (`0x140bb85b0`).
    #[inline]
    pub fn get_jump_z_velocity(&self) -> f32 {
        self.config.effective_jump_z_velocity()
    }

    /// Exact `UShooterCharacterMovement::IsUsingLadderPhysics` (`0x140bb8f00`).
    #[inline]
    pub fn is_using_ladder_physics(&self) -> bool {
        self.movement_mode == MovementMode::Custom && self.custom_movement_mode == CUSTOM_MOVE_LADDER
    }

    /// Exact `UShooterCharacterMovement::SetClimbingTarget` (`0x140bb8e00`).
    #[inline]
    pub fn set_climbing_target(&mut self, position: Vec3, rotation: Rotator) {
        self.climbing_target_position = position;
        self.climbing_target_rotation = rotation;
    }

    /// UCharacterMovementComponent::SetMovementMode (0x1424b3f10).
    /// Stock `UCharacterMovementComponent::SetMovementMode`
    pub fn set_movement_mode<Q: CollisionQuery>(
        &mut self,
        new_mode: MovementMode,
        new_custom_mode: u8,
        world: &Q,
    ) {
        let new_custom_mode = if new_mode == MovementMode::Custom {
            new_custom_mode
        } else {
            0
        };
        if (self.config.cheat_flying && new_mode == MovementMode::Swimming)
            || (self.movement_mode == new_mode
                && (new_mode != MovementMode::Custom || self.custom_movement_mode == new_custom_mode))
            || (self.prevent_physics_mode_change && new_mode == MovementMode::Falling)
        {
            return;
        }

        self.movement_mode = new_mode;
        self.custom_movement_mode = new_custom_mode;
        if self.has_valid_movement_data() {
            self.on_movement_mode_changed(world);
        }
    }

    /// Standalone representation of the data checked by HasValidData (0x1424b3090).
    pub(crate) fn has_valid_movement_data(&mut self) -> bool {
        if !self.velocity.is_finite() {
            self.velocity = Vec3::ZERO;
            return false;
        }
        self.location.is_finite()
            && self.rotation.pitch.is_finite()
            && self.rotation.yaw.is_finite()
            && self.rotation.roll.is_finite()
    }

    /// UCharacterMovementComponent::SetBase (0x1424b7e40), which calls
    /// `ACharacter::SetBase` (`0x1424ad960`): records the new base and bone. The early return
    /// for an unchanged base and bone is stock; the based-pawn bookkeeping and tick
    /// prerequisites have no Rust counterpart.
    pub(crate) fn set_base(&mut self, base: Option<BaseId>, bone_name: BoneName) {
        if base == self.movement_base && bone_name == self.movement_base_bone_name {
            return;
        }
        self.movement_base = base;
        self.movement_base_bone_name = bone_name;
    }

    /// Exact `UCharacterMovementComponent::DoJump` (`0x1424b35c0`) +
    /// `UShooterCharacterMovement::GetJumpZVelocity` (`0x140bb85b0`).
    pub fn do_jump<Q: CollisionQuery>(&mut self, world: &Q) -> bool {
        if self.movement_mode.is_moving_on_ground(self.config.has_updated_component) {
            self.velocity.z = self.get_jump_z_velocity();
            self.set_movement_mode(MovementMode::Falling, 0, world);
            true
        } else {
            false
        }
    }

    /// `UShooterCharacterMovement::DoWaterJump` (`0x140bb8310`).
    pub fn do_water_jump<Q: CollisionQuery>(&mut self, _jump_direction: Vec3, flags: u8, world: &Q) {
        self.events.push(MovementEvent::WaterJumped);
        if flags & 1 != 0 {
            // This component simulates authority. The Rust server processes
            // incoming moves directly and has no native ClientMovedData queue.
            self.set_movement_mode(self.config.unsubmerged_water_movement_mode, 0, world);
            let jump_z = self.config.override_water_jump_velocity.unwrap_or(self.config.out_of_water_z);
            self.velocity = Vec3::new(0.0, 0.0, if flags & 2 != 0 { jump_z * 1.5 } else { jump_z });
        }
    }

    /// Exact `UCharacterMovementComponent::Launch` (`0x024b3810`).
    pub fn launch(&mut self, launch_vel: Vec3) {
        self.pending_launch_velocity = launch_vel;
    }

    /// Exact `UCharacterMovementComponent::HandlePendingLaunch` (`0x024b3840`).
    pub fn handle_pending_launch<Q: CollisionQuery>(&mut self, world: &Q) -> bool {
        if !self.pending_launch_velocity.is_zero() {
            self.velocity = self.pending_launch_velocity;
            self.pending_launch_velocity = Vec3::ZERO;
            self.set_movement_mode(MovementMode::Falling, 0, world);
            return true;
        }
        false
    }

    /// Exact `UCharacterMovementComponent::AddForce` (`0x024cfbc0`).
    pub fn add_force(&mut self, force: Vec3) {
        if !force.is_zero() {
            let mass = self.config.mass.max(KINDA_SMALL_NUMBER);
            self.pending_force_to_apply += force / mass;
        }
    }

    /// Exact `UShooterCharacterMovement::AddImpulse` (`0x140bb8b60`) +
    /// `UCharacterMovementComponent::AddImpulse` (`0x1424cf640`).
    pub fn add_impulse(&mut self, impulse: Vec3, velocity_change: bool) {
        self.add_impulse_with_mass_power(impulse, velocity_change, 1.0);
    }

    /// Full ARK `AddImpulse` with mass exponent scaling (`0x1424cf640`).
    pub fn add_impulse_with_mass_power(
        &mut self,
        impulse: Vec3,
        velocity_change: bool,
        mass_power: f32,
    ) {
        if self.config.prevent_adding_impulse {
            self.pending_impulse_to_apply = Vec3::ZERO;
            return;
        }
        if self.config.max_impulse_velocity_magnitude != 0.0
            && self.config.max_impulse_velocity_magnitude <= 1.0
        {
            return;
        }
        // `UShooterCharacterMovement::AddImpulse` (`0x140bb8b60`): nearly-zero impulse clears pending.
        if impulse.is_nearly_zero(KINDA_SMALL_NUMBER) {
            self.pending_impulse_to_apply = Vec3::ZERO;
            return;
        }
        let mut delta = if velocity_change {
            impulse
        } else {
            let effective_mass = if (mass_power - 1.0).abs() < KINDA_SMALL_NUMBER {
                self.config.mass
            } else {
                (self.config.mass * 0.01).max(0.0).powf(mass_power) * 100.0
            }
            .max(KINDA_SMALL_NUMBER);
            impulse / effective_mass
        };

        // Flying + bVelocityChange bypasses Z/magnitude/min clamping (`0x1424cf640`).
        if self.movement_mode == MovementMode::Flying && velocity_change {
            self.pending_impulse_to_apply += delta;
            return;
        }

        let vel_plus_pending = self.velocity + self.pending_impulse_to_apply;
        if self.config.max_impulse_velocity_z > 0.0
            && vel_plus_pending.z + delta.z > self.config.max_impulse_velocity_z
        {
            delta.z = (self.config.max_impulse_velocity_z - vel_plus_pending.z).max(0.0);
        }
        if self.config.max_impulse_velocity_magnitude > 0.0 {
            let max_mag = self.config.max_impulse_velocity_magnitude;
            let combined = vel_plus_pending + delta;
            if combined.size_squared() > max_mag * max_mag {
                delta = combined.safe_normal(SMALL_NUMBER) * max_mag - vel_plus_pending;
            }
        }
        if delta.size() > self.config.minimum_impulse_to_apply {
            self.pending_impulse_to_apply += delta;
        }
    }

    /// Exact `UCharacterMovementComponent::ApplyAccumulatedForces` (`0x1424dc5d0`).
    ///
    /// Transitions unconditionally to `Falling` when grounded and any non-zero vertical force or
    /// impulse is queued.
    pub fn apply_accumulated_forces<Q: CollisionQuery>(&mut self, delta_seconds: f32, world: &Q) {
        if (self.pending_impulse_to_apply.z != 0.0 || self.pending_force_to_apply.z != 0.0)
            && self.movement_mode.is_moving_on_ground(self.config.has_updated_component)
        {
            self.set_movement_mode(MovementMode::Falling, 0, world);
        }
        self.velocity = (self.pending_force_to_apply * delta_seconds
            + self.pending_impulse_to_apply)
            + self.velocity;
        self.pending_impulse_to_apply = Vec3::ZERO;
        self.pending_force_to_apply = Vec3::ZERO;
    }

    /// Mirrors `UCharacterMovementComponent::RequestDirectMove` (`0x024bf630`) for AI / wild dinos.
    pub fn request_direct_move(&mut self, move_velocity: Vec3, force_max_speed: bool) {
        if move_velocity.size_squared() < SMALL_NUMBER {
            return;
        }
        self.requested_velocity = move_velocity;
        self.has_requested_velocity = true;
        self.requested_move_with_max_speed = force_max_speed;
    }

    pub fn stop_requested_move(&mut self) {
        self.has_requested_velocity = false;
        self.requested_velocity = Vec3::ZERO;
    }

    /// Exact `UCharacterMovementComponent::UpdateFromCompressedFlags` (`0x024de9a0`).
    pub fn update_from_compressed_flags(&mut self, flags: CompressedFlags) {
        if flags.reserved_1() {
            return;
        }
        self.pressed_jump = flags.jump_pressed();
        self.wants_to_crouch = flags.wants_to_crouch();
        self.wants_to_prone = flags.wants_to_prone();
    }

    /// `UCharacterMovementComponent::ApplyNetworkMovementMode` (`0x1424b4720`).
    pub fn apply_network_movement_mode<Q: CollisionQuery>(&mut self, received_mode: u8, world: &Q) {
        let (mode, custom) = if received_mode < 6 {
            (MovementMode::unpack_network(received_mode).0, 0)
        } else {
            (MovementMode::Custom, received_mode.wrapping_add(0xfa))
        };
        self.set_movement_mode(mode, custom, world);
    }

    /// `UCharacterMovementComponent::SaveBaseLocation` (`0x1424ba370`): stores the capsule
    /// bottom relative to a dynamic base (`IsDynamicBase`, `GetMovementBaseTransform`).
    /// The relative rotation stored beside it has no reader in the Rust port.
    pub fn save_base_location<Q: CollisionQuery>(&mut self, world: &Q) {
        if !self.has_valid_data() {
            return;
        }
        if let Some(base) = self.movement_base.and_then(|id| world.base_transform(id))
            && base.is_dynamic
        {
            let foot = Vec3::new(
                self.location.x,
                self.location.y,
                self.location.z - self.capsule.half_height,
            );
            self.based_movement_location = base.rotation.unrotate_vector(foot - base.location);
        }
    }

    /// Updates crouch / prone capsule half-height if requested and unobstructed.
    pub fn update_character_state_before_movement<Q: CollisionQuery>(&mut self, world: &Q) {
        // Prone takes priority over crouch when both set.
        if self.wants_to_prone && !self.is_prone && self.movement_mode.is_moving_on_ground(self.config.has_updated_component) {
            let old_hh = self.capsule.half_height;
            let new_hh = self.config.prone_half_height.max(self.capsule.radius.min(self.config.prone_half_height));
            self.capsule.half_height = new_hh;
            self.location.z -= old_hh - new_hh;
            self.is_prone = true;
            self.is_crouching = false;
        } else if !self.wants_to_prone && self.is_prone {
            let target_hh = if self.wants_to_crouch {
                self.config.crouched_half_height
            } else {
                self.standing_half_height
            };
            let diff = target_hh - self.capsule.half_height;
            let test_capsule = CapsuleShape::new(self.capsule.radius, target_hh);
            let test_loc = self.location + Vec3::new(0.0, 0.0, diff);
            if !world.overlap_capsule(test_loc, test_capsule) {
                self.capsule.half_height = target_hh;
                self.location = test_loc;
                self.is_prone = false;
                self.is_crouching = self.wants_to_crouch;
            }
        } else if self.wants_to_crouch && !self.is_crouching && self.movement_mode.is_moving_on_ground(self.config.has_updated_component) {
            let old_hh = self.capsule.half_height;
            let new_hh = self.config.crouched_half_height;
            self.capsule.half_height = new_hh;
            self.location.z -= old_hh - new_hh;
            self.is_crouching = true;
        } else if !self.wants_to_crouch && self.is_crouching {
            let diff = self.standing_half_height - self.capsule.half_height;
            let test_capsule = CapsuleShape::new(self.capsule.radius, self.standing_half_height);
            let test_loc = self.location + Vec3::new(0.0, 0.0, diff);
            if !world.overlap_capsule(test_loc, test_capsule) {
                self.capsule.half_height = self.standing_half_height;
                self.location = test_loc;
                self.is_crouching = false;
            }
        }
    }

    /// Exact UE 4.5 `UCharacterMovementComponent::ScaleInputAcceleration` (`0x024d4690`)
    /// + `ComputeAnalogInputModifier` (`0x024d4770`).
    pub fn prepare_input_acceleration(&mut self, raw_accel: Vec3) {
        let mut constrained = raw_accel;
        if self.movement_mode.is_moving_on_ground(self.config.has_updated_component) || self.movement_mode == MovementMode::Falling {
            constrained.z = 0.0;
        }
        let max_accel = self.get_max_acceleration();
        self.acceleration = constrained.clamped_to_max_size(max_accel);
        self.analog_input_modifier = if max_accel > 0.0 && !self.acceleration.is_zero() {
            (self.acceleration.size() / max_accel).clamp(0.0, 1.0)
        } else {
            0.0
        };
    }

    /// Exact UE 4.5 `UCharacterMovementComponent::StartNewPhysics` (`0x024bbb10`).
    pub fn start_new_physics<Q: CollisionQuery>(
        &mut self,
        delta_time: f32,
        iterations: i32,
        world: &Q,
    ) {
        if delta_time < MIN_TICK_TIME || iterations >= self.config.max_simulation_iterations {
            return;
        }

        match self.movement_mode {
            MovementMode::None => {
                self.pending_impulse_to_apply = Vec3::ZERO;
            }
            MovementMode::Walking => self.phys_walking(delta_time, iterations, world),
            MovementMode::Falling => self.phys_falling(delta_time, iterations, world),
            MovementMode::Swimming => self.phys_swimming(delta_time, iterations, world),
            MovementMode::Flying => self.phys_flying(delta_time, iterations, -1.0, -1.0, world),
            MovementMode::NavWalking => self.phys_nav_walking(delta_time, iterations, world),
            MovementMode::Custom => self.phys_custom(delta_time, iterations, world),
        }
    }

    /// Exact UE 4.5 `UCharacterMovementComponent::MoveAutonomous` (`0x024da920`).
    pub fn move_autonomous<Q: CollisionQuery>(
        &mut self,
        _client_timestamp: f32,
        delta_time: f32,
        input: MovementInput,
        world: &Q,
    ) {
        self.update_from_compressed_flags(input.compressed_flags);
        self.rotation = input.control_rotation;
        self.prepare_input_acceleration(input.acceleration);
        self.perform_movement(delta_time, world);
    }

    /// Exact UE 4.5 `UCharacterMovementComponent::PerformMovement` (`0x024b9560`).
    pub fn perform_movement<Q: CollisionQuery>(&mut self, delta_seconds: f32, world: &Q) {
        self.events.clear();
        if self.movement_mode == MovementMode::None || delta_seconds < MIN_TICK_TIME {
            return;
        }

        // Update crouch / prone before physics.
        self.update_character_state_before_movement(world);

        // Process jump input before physics.
        if self.pressed_jump {
            self.do_jump(world);
        }

        // Apply forces & pending launch.
        self.apply_accumulated_forces(delta_seconds, world);
        let _ = self.handle_pending_launch(world);

        // Dispatch physics mode.
        self.start_new_physics(delta_seconds, 0, world);

        if self.movement_mode.is_moving_on_ground(self.config.has_updated_component) {
            maintain_horizontal_ground_velocity(&mut self.velocity, &self.config);
        }

        // Clear one-shot AI requested velocity after consumption and advance simulation clock.
        self.has_requested_velocity = false;
        // PerformMovement (0x1424b9560) ends with SaveBaseLocation (vtable 0x690).
        self.save_base_location(world);
        self.world_time_secs += delta_seconds as f64;
    }
}
