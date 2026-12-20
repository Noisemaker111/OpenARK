//! Mounted-dino movement: stock UE4.5 CMC `ServerMove*` handling for the
//! ridden pawn (`APrimalDinoCharacter` possessed by the rider's
//! `AShooterPlayerController` while mounted).
//!
//! Ported branch-for-branch from the ShooterGameServer.pdb decompile:
//! - `UCharacterMovementComponent::ReplicateMoveToServer` (client): while
//!   riding, the client sends full `ServerMove`/`ServerMoveDual` only when
//!   the new saved move cannot combine with `LastAckedMove`; otherwise it
//!   sends `ServerMoveOnlyRotation` / `ServerMoveDualOnlyRotation`
//!   (`EServerMoveType::MoveOnlyRotation == 1`, set when
//!   `FSavedMove_Character::CanCombineWith(LastAckedMove, NewMove)` is true
//!   but the rotation changed).
//! - `UCharacterMovementComponent::ServerMoveOnlyRotation_Implementation`
//!   (0x1424da580): unpack `View`/`ClientRoll` into the control rotation,
//!   run the move, and answer the client (`ClientAckGoodMove` path). The
//!   ack is load-bearing: it is what advances the client's
//!   `LastAckedMove`. Without it the client keeps combining against the
//!   same acked move forever, sends rotation-only moves forever, and no
//!   translation ever reaches the server (live proof Dec 18: Ptera/Rex
//!   frozen under S after mount while the client sent only
//!   rotation-only moves + `ServerSetRunning`).
//! - `UCharacterMovementComponent::ServerMoveDualOnlyRotation_Implementation`
//!   (0x1424da8d0): exactly `OnlyRotation(TimeStamp0, View0)` followed by
//!   `OnlyRotation(TimeStamp, View)` with the shared `ClientRoll`.
//! - `UCharacterMovementComponent::ServerMoveWithRotation_Implementation` /
//!   `ServerMoveHandleClientErrorForDinos` (0x1424d86f0): the ridden-dino
//!   move path, already ported as `CharacterMovement::server_move_dino`
//!   in `ark-movement`.
//! - `APrimalCharacter::ServerSetRunning_Implementation` (0x1404f3620):
//!   sprint toggle lands on the possessed pawn (the dino while mounted),
//!   executed through its CMC (`ExecuteStoredMoves`) — so the router must
//!   accept it on the `PrimalCharacter`/`PrimalDinoCharacter` chain, not
//!   only on `ShooterCharacter`.

use ark_ai::math::Vec3 as AiVec3;
use ark_movement::component::CharacterMovement;
use ark_movement::config::{MovementConfig, NetworkConfig};
use ark_movement::math::{Rotator, Vec3 as MoveVec3};
use ark_movement::server_move::{
    ReconcileOutcome, ServerMoveInput, ServerPredictionData, process_client_timestamp, verify_client_timestamp,
};
use ark_movement::types::{CapsuleShape, CompressedFlags, MovementInput, MovementMode};
use ark_movement::CollisionQuery;
use ark_world::World;
use ark_world::store::ObjectId;

use crate::gameplay_world::GameplayWorld;
use crate::mounted_speed::{DinoSpeedState, DinoStatusSpeed, RiddenDinoSpeed};
use crate::pawn_movement::{DinoRiderDefaults, NativePawnClass, PawnMovementDefaults};
use crate::physics_bridge::PhysicsWorld;

/// Live CMC state for one ridden dino (the dino's own
/// `UCharacterMovementComponent::CharMoveComp` prediction pair, kept
/// separate from the survivor pawn's so dino speeds/capsule/modes never
/// fight the survivor movement state).
#[derive(Clone, Debug)]
pub struct MountedMoveState {
    pub movement: CharacterMovement,
    pub prediction: ServerPredictionData,
    /// `APrimalCharacter::bWantsToRun` on the dino (`ServerSetRunning`).
    pub running: bool,
    pub is_flyer: bool,
    /// The dino's `GetMaxSpeedModifier` inputs, installed on `movement` as its
    /// `max_speed_modifier`. `init_mounted_state` sets it from the dino's class and actor.
    pub speed: Option<RiddenDinoSpeed>,
}

impl MountedMoveState {
    pub fn new(
        location: MoveVec3,
        rotation: Rotator,
        capsule: CapsuleShape,
        config: MovementConfig,
        mode: MovementMode,
        is_flyer: bool,
    ) -> Self {
        let mut movement = CharacterMovement::new(location, capsule, config);
        movement.rotation = rotation;
        movement.set_movement_mode(mode, 0);
        Self {
            movement,
            prediction: ServerPredictionData::default(),
            running: false,
            is_flyer,
            speed: None,
        }
    }

    /// Installs `speed` as the component's `GetMaxSpeedModifier`, with this state's
    /// `bWantsToRun`.
    pub fn set_speed(&mut self, mut speed: RiddenDinoSpeed) {
        speed.state.wants_to_run = self.running;
        self.movement.max_speed_modifier = Some(speed.hook());
        self.speed = Some(speed);
    }
}

/// Unpacks a stock rotation-only move's `(View, ClientRoll)` into a
/// rotator, mirroring `ServerMoveOnlyRotation_Implementation`:
/// `pitch = (view & 0xffff) * 360/65536`, `yaw = (view >> 16) * 360/65536`,
/// `roll = ClientRoll * 360/256`.
pub fn unpack_rotation_view(view: u32, client_roll: u8) -> Rotator {
    let mut rot = Rotator::from_packed_view(view);
    rot.roll = client_roll as f32 * (360.0 / 256.0);
    rot
}

#[allow(clippy::too_many_arguments)]
fn simulate_rotation_only(
    movement: &mut CharacterMovement,
    prediction: &mut ServerPredictionData,
    timestamp: f32,
    rotation: Rotator,
    server_now: f64,
    world_time: f64,
    config: &NetworkConfig,
    scene: &impl CollisionQuery,
) -> bool {
    // ServerMoveOnlyRotation_Implementation verifies before updating either
    // clock. A failed timestamp check returns without queuing a correction.
    if !timestamp.is_finite()
        || !verify_client_timestamp(timestamp, prediction, config)
        || !process_client_timestamp(timestamp, server_now, prediction, config)
    {
        return false;
    }
    let delta_time = (timestamp - prediction.current_client_timestamp).min(prediction.max_response_time);
    prediction.current_client_timestamp = timestamp;
    prediction.server_time_stamp = server_now;
    if delta_time > 0.0 {
        movement.move_autonomous(
            timestamp,
            delta_time,
            MovementInput {
                acceleration: MoveVec3::ZERO,
                control_rotation: rotation,
                // The immediate value in the MoveAutonomous call preserves jump and stance flags.
                compressed_flags: CompressedFlags(CompressedFlags::RESERVED_1),
            },
            scene,
        );
    }
    // Stock sends the current component location, base and packed mode to
    // ServerMoveHandleClientError, which applies its usual reply timing.
    movement.server_move_handle_client_error(
        timestamp,
        delta_time,
        movement.location,
        movement.movement_base,
        movement.movement_mode.pack_network(movement.custom_movement_mode),
        None,
        false,
        world_time,
        prediction,
        config,
        scene,
    );
    true
}

/// Exact `UCharacterMovementComponent::ContextMoveReset` (`0x1424dfc40`):
/// `LastTimeStamp = -1.0`, `LastMoveAtTime = -1.0`.
pub fn context_move_reset(prediction: &mut ServerPredictionData) {
    prediction.last_timestamp = -1.0;
    prediction.last_move_at_time = -1.0;
}

/// Exact `UNavMovementComponent::StopMovementImmediately` (`0x140bc30c0`): zero `Velocity`,
/// `UpdateComponentVelocity` (no Rust state), then the virtual
/// `UCharacterMovementComponent::StopActiveMovement` (`0x4e8`): zero `Acceleration`, clear
/// `bHasRequestedVelocity` and zero `RequestedVelocity`.
pub fn stop_movement_immediately(movement: &mut CharacterMovement) {
    movement.velocity = MoveVec3::ZERO;
    movement.acceleration = MoveVec3::ZERO;
    movement.has_requested_velocity = false;
    movement.requested_velocity = MoveVec3::ZERO;
}

/// The movement-component writes of `APrimalDinoCharacter::SetRider` (`0x14061b850`) on the
/// server (`Role == ROLE_Authority`), applied to the dino's existing component and the
/// rider's, in stock order:
/// - `if (CharacterMovement->IsMovingOnGround()) CharacterMovement->StopMovementImmediately()`
///   (`0x14061bcb6`, `0x14061bcfd`); `IsMovingOnGround` is `MovementMode == MOVE_Walking`;
/// - `CharacterMovement->Acceleration = FVector::ZeroVector` (`+0x2d4`, `0x14061bd38`);
/// - `ContextMoveReset` on the dino's component (`0x14061bde2`) and the rider's (`0x14061c3be`);
/// - `bAlwaysCheckFloor = true` (`+0x394` bit 16, `0x14061c552`);
/// - `MaxWalkSpeed`, `AccelerationFollowsRotationMinDot`, `bAccelerationFollowsRotation` and
///   `RotationRate` copied from the class default object's component (`0x14061caa8` to
///   `0x14061cc62`).
///
/// Returns whether the `SetFlight(true, false, false)` branch passes its
/// `bRiderJumpTogglesFlight && !bFlyerPreventRiderAutoFly` test (`0x14061cd26` to
/// `0x14061cd58`); the stamina test after it and `SetFlight` are the caller's.
/// `CalcCapsuleHalfHeight` (`0x140656950`) only queues a next-tick timer whose target is an
/// empty function on the server (`0x14023db50`), so the capsule is unchanged. Writes with no
/// Rust state: `bAllowSimulatedTickDistanceSkip`, `bDedicatedForceTickingEveryFrame`,
/// collision responses and `ForceNetUpdate`.
pub fn set_rider_movement(
    dino: &mut CharacterMovement,
    dino_prediction: &mut ServerPredictionData,
    rider_prediction: &mut ServerPredictionData,
    cdo: &MovementConfig,
    rider: &DinoRiderDefaults,
) -> bool {
    if dino.movement_mode == MovementMode::Walking {
        stop_movement_immediately(dino);
    }
    dino.acceleration = MoveVec3::ZERO;
    context_move_reset(dino_prediction);
    context_move_reset(rider_prediction);
    dino.config.always_check_floor = true;
    dino.config.max_walk_speed = cdo.max_walk_speed;
    dino.config.acceleration_follows_rotation_min_dot = cdo.acceleration_follows_rotation_min_dot;
    dino.config.acceleration_follows_rotation = cdo.acceleration_follows_rotation;
    dino.config.rotation_rate = cdo.rotation_rate;
    rider.rider_jump_toggles_flight && !rider.flyer_prevent_rider_auto_fly
}

impl GameplayWorld {
    /// The ridden dino's actor state that its speed functions read, from the world actor
    /// (properties a save does not carry keep their class default) and its status component.
    /// `rotation` is the dino's current rotation.
    ///
    /// Actor state Rust does not model keeps its constructor value: no attached explosive,
    /// no `PreventRunning` buff, `AdditionalStatusValues[9] == 0`, not dragging, and
    /// `LastTempDampenMovementInputAccelerationFrame == -1000` (only
    /// `TempDampenInputAcceleration`, vtable `+0x1658`, writes it), which makes
    /// `GetMaxSpeedModifier` skip the controller and frame-counter reads. The controller's
    /// desired rotation is read only when `RunningMaxDesiredRotDelta > 0`;
    /// `init_mounted_state` reports that case.
    pub fn ridden_dino_speed_state(
        &self,
        world: &World,
        dino_id: ObjectId,
        cdo: &DinoRiderDefaults,
        rotation: Rotator,
    ) -> DinoSpeedState {
        let objects = world.objects();
        let names = world.names();
        let flag = |name| objects.get_bool(dino_id, names, name) == Some(true);
        let status = self.statuses.get(&dino_id).map(|status| DinoStatusSpeed {
            speed_modifier: status.movement_speed_modifier(false),
            swimming_speed_modifier: status.movement_speed_modifier(true),
            encumbered: status.flags.encumbered,
            winded: status.flags.winded,
            injured: status.flags.injured,
            additional_speed: 0.0,
        });
        DinoSpeedState {
            is_simulated: false,
            remote_running: false,
            wants_to_run: false,
            is_dragging_character: false,
            targeting_team: objects.get_i32(dino_id, names, "TargetingTeam").unwrap_or(0),
            has_rider: true,
            rider_valid: true,
            is_baby: flag("bIsBaby"),
            baby_age: objects.get_f32(dino_id, names, "BabyAge").unwrap_or(cdo.baby_age),
            is_female: flag("bIsFemale"),
            is_flying: flag("bIsFlying"),
            is_dead: flag("bIsDead"),
            is_sleeping: flag("bIsSleeping"),
            is_immobilized: flag("bIsImmobilized"),
            is_charging: flag("bIsCharging"),
            role_is_simulated_proxy: false,
            has_attached_explosive: false,
            wild_random_scale: objects.get_f32(dino_id, names, "WildRandomScale").unwrap_or(cdo.wild_random_scale),
            status,
            controller_desired_rotation: rotation,
            buff_prevents_running: false,
            bp_custom_max_speed_modifier: 1.0,
            last_temp_dampen_frame: -1000,
            has_controller: true,
            controller_dampen_check: false,
            frame_counter: 0,
        }
    }

    /// Re-reads the ridden dino's actor and status state before a move runs on its
    /// component, so each `GetMaxSpeed` in the move sees it.
    fn refresh_mounted_speed(&mut self, world: &World, connection_id: u32) {
        let Some(player) = self.players.get(&connection_id) else { return };
        let (Some(dino_id), Some(state)) = (player.mounted_dino, player.mounted_state.as_ref()) else { return };
        let Some(speed) = state.speed else { return };
        let live = self.ridden_dino_speed_state(world, dino_id, &speed.cdo, state.movement.rotation);
        if let Some(state) = self.players.get_mut(&connection_id).and_then(|p| p.mounted_state.as_mut()) {
            state.set_speed(RiddenDinoSpeed { state: live, ..speed });
        }
    }

    /// Builds the ridden dino's movement component as it stands when the rider mounts (its
    /// class default object's component with the dino's live transform, velocity and
    /// movement mode), then applies `APrimalDinoCharacter::SetRider` to it and the rider's.
    pub fn init_mounted_state(&mut self, connection_id: u32, world: &World, dino_id: ObjectId) {
        let class = world.objects().class_of(dino_id).map(|name| world.names().resolve(name));
        let class = class.as_deref().unwrap_or("PrimalDinoCharacter");
        let PawnMovementDefaults { config: cdo, capsule, dino_rider, running_speed_modifier } =
            self.cdos.spawn_pawn_movement(class, None, NativePawnClass::PrimalDinoCharacter);
        let dino_rider = dino_rider.expect("PrimalDinoCharacter movement carries its SetRider fields");
        let species = self.world_cdos.species(class);
        let is_flyer = species.as_ref().is_some_and(|facts| facts.is_flyer_dino);
        let loc = world
            .objects()
            .location_of(dino_id)
            .map(|l| MoveVec3::new(l[0], l[1], l[2]))
            .unwrap_or(MoveVec3::ZERO);
        let rot = world
            .objects()
            .location_of(dino_id)
            .map(|l| Rotator::new(l[3], l[4], l[5]))
            .unwrap_or_default();
        let flying = world.objects().get_bool(dino_id, world.names(), "bIsFlying") == Some(true);
        let mode = if flying {
            MovementMode::Flying
        } else {
            species.as_ref().map_or(MovementMode::Walking, |facts| facts.default_movement_mode(false))
        };
        let mut config = cdo;
        config.is_tamed = self.dino_stubs.get(&dino_id).is_some_and(|stub| stub.is_tamed);
        let mut state = MountedMoveState::new(loc, rot, capsule, config, mode, is_flyer);
        if let Some(ai) = self.active_dinos.get(&dino_id) {
            state.movement.velocity = MoveVec3::new(ai.velocity.x, ai.velocity.y, ai.velocity.z);
        }
        if dino_rider.use_bp_custom_modifier_max_speed {
            eprintln!(
                "ERROR gameplay: {class} sets bUseBP_CustomModifier_MaxSpeed; BP_GetCustomModifier_MaxSpeed \
                 is not run, so GetMaxSpeedModifier (0x14064ceb0) leaves that factor out"
            );
        }
        if dino_rider.running_max_desired_rot_delta > 0.0 {
            eprintln!(
                "ERROR gameplay: {class} sets RunningMaxDesiredRotDelta; IsRunning (0x1404de580) compares the \
                 mount's rotation with its AI controller's desired rotation, which is not modeled (the mount's \
                 own rotation stands in)"
            );
        }
        if !self.statuses.contains_key(&dino_id) {
            eprintln!(
                "ERROR gameplay: {class} has no status component; GetMaxSpeedModifier runs without \
                 GetMovementSpeedModifier and the encumbered/winded/injured checks"
            );
        }
        let live = self.ridden_dino_speed_state(world, dino_id, &dino_rider, rot);
        state.set_speed(RiddenDinoSpeed { cdo: dino_rider, running_speed_modifier, state: live });
        let Some(p) = self.players.get_mut(&connection_id) else {
            return;
        };
        let auto_flight =
            set_rider_movement(&mut state.movement, &mut state.prediction, &mut p.prediction, &cdo, &dino_rider);
        if auto_flight {
            eprintln!(
                "ERROR gameplay: {class} SetRider requests SetFlight (0x14065bfc0), which is not ported; \
                 the mount keeps its current flight state"
            );
        }
        p.mounted_state = Some(state);
    }

    /// Drops the ridden state at dismount.
    pub fn clear_mounted_state(&mut self, connection_id: u32) {
        if let Some(p) = self.players.get_mut(&connection_id) {
            p.mounted_state = None;
        }
    }

    /// Processes one full `ServerMove*` arriving on the ridden dino's
    /// CMC through the stock dino path
    /// (`server_move_dino` = `ServerMoveHandleClientErrorForDinos`),
    /// writes the result into the world dino transform, and mirrors it
    /// onto the survivor pawn state so relevancy/viewer math keeps
    /// following the mount. Returns the reconcile outcome so the
    /// caller can ack/correct on the dino CMC subobject channel.
    pub fn handle_mounted_server_move(
        &mut self,
        world: &mut World,
        physics: &PhysicsWorld,
        connection_id: u32,
        input: ServerMoveInput,
        server_now_secs: f64,
    ) -> Option<ReconcileOutcome> {
        // Resolve everything that borrows `self` immutably first.
        let world_time = world.clock().world_time_seconds();
        let net_config = self.net_move_config;
        self.refresh_mounted_speed(world, connection_id);

        let player = self.players.get_mut(&connection_id)?;
        let dino_id = player.mounted_dino?;
        let state = player.mounted_state.as_mut()?;

        let mut client_rotation = Rotator::from_packed_view(input.view);
        client_rotation.roll = input.client_roll as f32 * (360.0 / 256.0);

        let outcome = state.movement.server_move_dino(
            input,
            client_rotation,
            server_now_secs,
            world_time,
            &mut state.prediction,
            &net_config,
            physics,
        );

        let loc = state.movement.location;
        let rot = state.movement.rotation;
        // Mirror onto the survivor pawn state (viewer positions,
        // attachment, and the world pawn object all follow the mount,
        // matching the pre-existing mounted copy behavior).
        player.movement.location = loc;
        player.movement.rotation = rot;
        player.movement.velocity = state.movement.velocity;
        player.movement.set_movement_mode(state.movement.movement_mode, state.movement.custom_movement_mode);
        let _ = world.objects_mut().set_location(
            player.world_pawn_id,
            [loc.x, loc.y, loc.z, rot.pitch, rot.yaw, rot.roll],
        );
        let _ = world
            .objects_mut()
            .set_location(dino_id, [loc.x, loc.y, loc.z, rot.pitch, rot.yaw, rot.roll]);
        if let Some(stub) = self.dino_stubs.get_mut(&dino_id) {
            stub.pos = [loc.x, loc.y, loc.z];
        }
        if let Some(ai) = self.active_dinos.get_mut(&dino_id) {
            ai.pos = AiVec3::new(loc.x, loc.y, loc.z);
        }
        Some(outcome)
    }

    /// Runs ServerMoveOnlyRotation on the possessed pawn's movement component.
    pub(crate) fn apply_rotation_only_move(
        &mut self,
        world: &mut World,
        physics: &PhysicsWorld,
        connection_id: u32,
        timestamp: f32,
        server_now: f64,
        rotation: Rotator,
    ) {
        self.refresh_mounted_speed(world, connection_id);
        let Some(player) = self.players.get_mut(&connection_id) else {
            return;
        };
        let mounted = player.mounted_dino;
        let (movement, prediction) = if mounted.is_some() {
            let Some(state) = player.mounted_state.as_mut() else { return };
            (&mut state.movement, &mut state.prediction)
        } else {
            player.refresh_movement_speed();
            (&mut player.movement, &mut player.prediction)
        };
        self.foundations.prepare(world, &self.structures, &self.platform_basing);
        let scene = self.foundations.query(physics, world);
        if !simulate_rotation_only(
            movement, prediction, timestamp, rotation, server_now,
            world.clock().world_time_seconds(), &self.net_move_config, &scene,
        ) {
            return;
        }
        let loc = movement.location;
        let rot = movement.rotation;
        let vel = movement.velocity;
        let mode = movement.movement_mode;
        let custom_mode = movement.custom_movement_mode;
        let pose = [loc.x, loc.y, loc.z, rot.pitch, rot.yaw, rot.roll];
        if let Some(dino_id) = mounted {
            player.movement.location = loc;
            player.movement.rotation = rot;
            player.movement.velocity = vel;
            player.movement.set_movement_mode(mode, custom_mode);
            world.objects_mut().set_location(dino_id, pose);
            if let Some(stub) = self.dino_stubs.get_mut(&dino_id) {
                stub.pos = [loc.x, loc.y, loc.z];
            }
            if let Some(ai) = self.active_dinos.get_mut(&dino_id) {
                ai.pos = AiVec3::new(loc.x, loc.y, loc.z);
            }
        }
        world.objects_mut().set_location(player.world_pawn_id, pose);
    }

    /// `ServerSetRunning` on the possessed pawn: while mounted it lands
    /// on the dino (stock `APrimalCharacter::ServerSetRunning` via the
    /// PrimalCharacter chain); otherwise on the survivor.
    pub fn set_mounted_running(&mut self, connection_id: u32, on_mounted_dino: bool, running: bool) {
        let Some(p) = self.players.get_mut(&connection_id) else {
            return;
        };
        if on_mounted_dino {
            if let Some(state) = p.mounted_state.as_mut() {
                state.running = running;
                if let Some(speed) = state.speed {
                    state.set_speed(speed);
                }
            }
        } else {
            p.is_running = running;
            p.refresh_movement_speed();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_only_simulates_and_rejects_duplicate_timestamps() {
        let physics = PhysicsWorld::empty_with_fallback_floor(0.0);
        let capsule = CapsuleShape::default();
        let mut movement = CharacterMovement::new(
            MoveVec3::new(0.0, 0.0, capsule.half_height + 2.0),
            capsule,
            MovementConfig::default(),
        );
        movement.set_movement_mode(MovementMode::Walking, 0);
        movement.on_enter_walking(&physics);
        movement.velocity.x = 300.0;
        let mut prediction = ServerPredictionData::default();
        let config = NetworkConfig::default();
        let rotation = Rotator::new(0.0, 90.0, 0.0);
        assert!(simulate_rotation_only(
            &mut movement, &mut prediction, 0.05, rotation, 1.0, 0.0, &config, &physics,
        ));
        assert_eq!(prediction.current_client_timestamp, 0.05);
        assert_eq!(movement.rotation, rotation);
        assert!(movement.location.x > 0.0);
        assert!(movement.velocity.x < 300.0);
        assert!(matches!(
            prediction.pending_adjustment.take(),
            Some(ark_movement::ClientAdjustment::AckGoodMove { timestamp }) if timestamp == 0.05
        ));
        let location = movement.location;
        assert!(!simulate_rotation_only(
            &mut movement, &mut prediction, 0.05, Rotator::default(), 1.05, 0.05, &config, &physics,
        ));
        assert_eq!(movement.location, location);
        assert_eq!(movement.rotation, rotation);
        assert!(prediction.pending_adjustment.is_none());
    }

    #[test]
    fn unpack_rotation_view_matches_stock_scaling() {
        // view: low16 pitch, high16 yaw; roll byte * 360/256.
        let view = (0x4000u32 << 16) | 0x8000u32; // yaw 90deg, pitch 180deg
        let rot = unpack_rotation_view(view, 64);
        assert!((rot.pitch - 180.0).abs() < 0.01, "pitch {}", rot.pitch);
        assert!((rot.yaw - 90.0).abs() < 0.01, "yaw {}", rot.yaw);
        assert!((rot.roll - 90.0).abs() < 0.01, "roll {}", rot.roll);
        let zero = unpack_rotation_view(0, 0);
        assert_eq!(zero, Rotator::new(0.0, 0.0, 0.0));
    }

    #[test]
    fn mounted_state_keeps_the_supplied_capsule_and_speed_limits() {
        let capsule = CapsuleShape::new(80.0, 100.0);
        let config = MovementConfig {
            max_walk_speed: 260.0,
            max_fly_speed: 600.0,
            max_swim_speed: 300.0,
            ..MovementConfig::default()
        };
        let state = MountedMoveState::new(
            MoveVec3::new(100.0, 200.0, 300.0),
            Rotator::new(0.0, 45.0, 0.0),
            capsule,
            config,
            MovementMode::Walking,
            true,
        );
        assert_eq!(state.movement.location, MoveVec3::new(100.0, 200.0, 300.0));
        assert!((state.movement.rotation.yaw - 45.0).abs() < 0.001);
        assert_eq!(state.movement.movement_mode, MovementMode::Walking);
        assert_eq!(state.movement.capsule, capsule);
        assert_eq!(state.movement.config, config);
        assert!(!state.running);
    }

    #[test]
    fn set_rider_stops_a_walking_mount_and_resets_both_move_contexts() {
        let cdo = crate::pawn_movement::PawnMovementDefaults::native(NativePawnClass::PrimalDinoCharacter).config;
        let mut dino = CharacterMovement::new(MoveVec3::ZERO, CapsuleShape::default(), cdo);
        dino.set_movement_mode(MovementMode::Walking, 0);
        dino.velocity = MoveVec3::new(300.0, 0.0, 0.0);
        dino.acceleration = MoveVec3::new(10.0, 0.0, 0.0);
        dino.has_requested_velocity = true;
        let mut dino_prediction = ServerPredictionData { last_timestamp: 4.0, last_move_at_time: 9.0, ..Default::default() };
        let mut rider_prediction = ServerPredictionData { last_timestamp: 2.0, last_move_at_time: 8.0, ..Default::default() };
        let native = DinoRiderDefaults::native();
        assert!(!set_rider_movement(&mut dino, &mut dino_prediction, &mut rider_prediction, &cdo, &native));
        assert_eq!(dino.velocity, MoveVec3::ZERO);
        assert_eq!(dino.acceleration, MoveVec3::ZERO);
        assert!(!dino.has_requested_velocity);
        assert!(dino.config.always_check_floor);
        for p in [&dino_prediction, &rider_prediction] {
            assert_eq!((p.last_timestamp, p.last_move_at_time), (-1.0, -1.0));
        }

        // A flying mount keeps its velocity; only a Blueprint that clears
        // bFlyerPreventRiderAutoFly and sets bRiderJumpTogglesFlight reaches SetFlight.
        let mut flyer = CharacterMovement::new(MoveVec3::ZERO, CapsuleShape::default(), cdo);
        flyer.set_movement_mode(MovementMode::Flying, 0);
        flyer.velocity = MoveVec3::new(0.0, 500.0, 0.0);
        let auto = DinoRiderDefaults {
            rider_jump_toggles_flight: true,
            flyer_prevent_rider_auto_fly: false,
            ..DinoRiderDefaults::native()
        };
        assert!(set_rider_movement(&mut flyer, &mut dino_prediction, &mut rider_prediction, &cdo, &auto));
        assert_eq!(flyer.velocity, MoveVec3::new(0.0, 500.0, 0.0));
    }

    #[test]
    #[ignore = "requires the cooked Pteranodon package in OPENARK_CONTENT_DIR"]
    fn mount_uses_cooked_pteranodon_movement_and_capsule() {
        let root = std::env::var_os("OPENARK_CONTENT_DIR").unwrap();
        let mut gameplay = GameplayWorld::new(ark_gameplay::ServerRules::default());
        gameplay.set_cdo_context(
            vec![root.into()],
            vec![],
            [("ptero_character_bp".into(), "/Game/PrimalEarth/Dinos/Ptero/Ptero_Character_BP".into())].into(),
        );
        let mut world = World::new();
        gameplay.spawn_player_for_connection(
            &mut world, 1, 1, "Rider".into(),
            ark_server_net::netguid::NetworkGuid::INVALID,
            ark_server_net::netguid::NetworkGuid::INVALID,
            [0.0; 3],
        );
        let dino = world.spawn_actor("Ptero_Character_BP_C", [0.0; 6]);
        gameplay.init_mounted_state(1, &world, dino);
        let state = gameplay.players[&1].mounted_state.as_ref().unwrap();
        assert!(state.is_flyer);
        assert_eq!(state.movement.movement_mode, MovementMode::Walking);
        assert_eq!(state.movement.capsule, CapsuleShape::new(80.0, 100.0));
        assert_eq!(state.movement.config.max_walk_speed, 260.0);
        assert_eq!(state.movement.config.max_fly_speed, MovementConfig::default().max_fly_speed);
    }

    #[test]
    #[ignore = "requires the cooked Parasaur package in OPENARK_CONTENT_DIR"]
    fn mount_applies_set_rider_to_the_cooked_parasaur_component() {
        let root = std::env::var_os("OPENARK_CONTENT_DIR").unwrap();
        let mut gameplay = GameplayWorld::new(ark_gameplay::ServerRules::default());
        gameplay.set_cdo_context(
            vec![root.into()],
            vec![],
            [("para_character_bp".into(), "/Game/PrimalEarth/Dinos/Para/Para_Character_BP".into())].into(),
        );
        let mut world = World::new();
        gameplay.spawn_player_for_connection(
            &mut world, 1, 1, "Rider".into(),
            ark_server_net::netguid::NetworkGuid::INVALID,
            ark_server_net::netguid::NetworkGuid::INVALID,
            [0.0; 3],
        );
        let dino = world.spawn_actor("Para_Character_BP_C", [0.0; 6]);
        gameplay.init_mounted_state(1, &world, dino);
        let state = gameplay.players[&1].mounted_state.as_ref().unwrap();
        let config = &state.movement.config;
        // Para_Character_BP CollisionCylinder and CharMoveComp.
        assert_eq!(state.movement.capsule, CapsuleShape::new(125.0, 160.0));
        assert_eq!((config.max_walk_speed, config.max_swim_speed, config.mass), (200.0, 450.0, 200.0));
        assert!(config.use_rotation_acceleration);
        // Dino_Character_BP CharMoveComp under it.
        assert_eq!((config.ground_friction, config.backwards_movement_dot_threshold), (2.0, -0.7));
        assert!(config.acceleration_follows_rotation && config.use_controller_desired_rotation);
        // APrimalDinoCharacter::APrimalDinoCharacter, then SetRider's bAlwaysCheckFloor.
        assert_eq!((config.max_simulation_iterations, config.max_acceleration), (1, 10000.0));
        assert!(config.is_dino && config.always_check_floor);
        // The cooked running and speed fields GetMaxSpeedModifier reads.
        let speed = state.speed.expect("init_mounted_state installs the speed functions");
        assert!(speed.cdo.can_run && speed.cdo.allow_run);
        assert_eq!(speed.running_speed_modifier, 3.055);
        assert_eq!(speed.cdo.extra_tamed_speed_multiplier, 0.75);
        assert_eq!(speed.cdo.untamed_running_speed_modifier, 1.5);
        assert!(state.movement.max_speed_modifier.is_some());
    }
}
