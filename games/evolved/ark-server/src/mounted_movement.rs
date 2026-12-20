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
use crate::physics_bridge::PhysicsWorld;

/// Live CMC state for one ridden dino (the dino's own
/// `UCharacterMovementComponent::CharMoveComp` prediction pair, kept
/// separate from the survivor pawn's so dino speeds/capsule/modes never
/// fight the survivor movement state).
#[derive(Clone, Debug)]
pub struct MountedMoveState {
    pub movement: CharacterMovement,
    pub prediction: ServerPredictionData,
    /// `APrimalCharacter::bIsRunning` on the dino (`ServerSetRunning`).
    pub running: bool,
    pub is_flyer: bool,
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
        // ResolvePenetrationImpl's rider gates read these on the ridden dino.
        let config = MovementConfig { is_dino: true, dino_has_rider: true, ..config };
        let mut movement = CharacterMovement::new(location, capsule, config);
        movement.rotation = rotation;
        // A new component starts in MOVE_Walking, so only a non-walking mode changes anything
        // here, and OnMovementModeChanged queries collision only when entering walking.
        movement.set_movement_mode(mode, 0, &ark_movement::AnalyticalWorld::default());
        Self {
            movement,
            prediction: ServerPredictionData::default(),
            running: false,
            is_flyer,
        }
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

impl GameplayWorld {
    /// Creates the ridden dino's movement state at mount time, seeded
    /// from the dino's live world transform (stock: the possessed
    /// pawn's CMC keeps running; prediction starts at the pawn pose).
    pub fn init_mounted_state(&mut self, connection_id: u32, world: &World, dino_id: ObjectId) {
        let class = world.objects().class_of(dino_id).map(|name| world.names().resolve(name));
        let mut config = MovementConfig::default();
        // ACharacter::ACharacter initializes CapsuleRadius and CapsuleHalfHeight.
        let mut capsule = CapsuleShape::new(34.0, 88.0);
        if let Some(class) = class.as_deref() {
            self.cdos.apply_pawn_movement(class, None, &mut config, &mut capsule);
        }
        let species = class.as_deref().and_then(|name| self.world_cdos.species(name));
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
        let mut state = MountedMoveState::new(loc, rot, capsule, config, mode, is_flyer);
        if let Some(ai) = self.active_dinos.get(&dino_id) {
            state.movement.velocity = MoveVec3::new(ai.velocity.x, ai.velocity.y, ai.velocity.z);
        }
        if let Some(p) = self.players.get_mut(&connection_id) {
            p.mounted_state = Some(state);
        }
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
        player.movement.set_movement_mode(
            state.movement.movement_mode,
            state.movement.custom_movement_mode,
            physics,
        );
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
            player.movement.set_movement_mode(mode, custom_mode, &scene);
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
        // Enter walking the stock way so OnMovementModeChanged finds the floor.
        movement.set_movement_mode(MovementMode::Falling, 0, &physics);
        movement.set_movement_mode(MovementMode::Walking, 0, &physics);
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
        // The ridden dino's component reports itself as a dino with a rider.
        assert_eq!(state.movement.config, MovementConfig { is_dino: true, dino_has_rider: true, ..config });
        assert!(!state.running);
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
}
