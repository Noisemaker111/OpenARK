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
use ark_handover::parity_probe::{DINO_FLAG_FLYER, META_FLAGS_PREFIX, META_SPEED_PREFIX};
use ark_movement::component::CharacterMovement;
use ark_movement::config::MovementConfig;
use ark_movement::math::{Rotator, Vec3 as MoveVec3};
use ark_movement::server_move::{ClientAdjustment, ReconcileOutcome, ServerMoveInput, ServerPredictionData};
use ark_movement::types::{CapsuleShape, MovementMode};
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
    /// Species base speeds from the cooked CMC CDO (`META_SPEED_PREFIX`,
    /// boot-collected `MaxWalkSpeed`/`MaxFlySpeed`).
    pub base_walk_speed: f32,
    pub base_fly_speed: f32,
    pub is_flyer: bool,
}

/// Server reconciliation headroom over the species base speed. Stock
/// limits the ridden dino through its BP-adjusted `MaxWalkSpeed`
/// (`RunningSpeedModifier` per species BP); the cooked modifier is not
/// in our compiled facts yet, so the bound is generous headroom over
/// the base speed (covers every stock sprint multiplier <= 1.6) rather
/// than a guessed exact value. The client is stock and self-limits.
const MOUNTED_SPEED_HEADROOM: f32 = 1.6;

impl MountedMoveState {
    pub fn new(location: MoveVec3, rotation: Rotator, base_walk_speed: f32, base_fly_speed: f32, is_flyer: bool) -> Self {
        let mut config = MovementConfig {
            max_walk_speed: (base_walk_speed * MOUNTED_SPEED_HEADROOM).max(1.0),
            max_fly_speed: (base_fly_speed * MOUNTED_SPEED_HEADROOM).max(1.0),
            max_swim_speed: (base_walk_speed * MOUNTED_SPEED_HEADROOM).max(1.0),
            ..MovementConfig::default()
        };
        config.max_walk_speed_crouched = config.max_walk_speed;
        config.max_walk_speed_prone = config.max_walk_speed;
        let mut movement = CharacterMovement::new(location, CapsuleShape::default(), config);
        movement.rotation = rotation;
        movement.set_movement_mode(if is_flyer { MovementMode::Flying } else { MovementMode::Walking }, 0);
        Self {
            movement,
            prediction: ServerPredictionData::default(),
            running: false,
            base_walk_speed,
            base_fly_speed,
            is_flyer,
        }
    }

    /// Current reconciliation speed bound for the active mode.
    pub fn speed_bound(&self) -> f32 {
        match self.movement.movement_mode {
            MovementMode::Flying => self.movement.config.max_fly_speed,
            MovementMode::Swimming => self.movement.config.max_swim_speed,
            _ => self.movement.config.max_walk_speed,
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

impl GameplayWorld {
    /// Species `(walk, fly, is_flyer)` speeds for a dino from the
    /// boot-collected cooked CMC facts (`META_SPEED_PREFIX`, already
    /// clamped per habitat in boot). Falls back to stock-ish defaults
    /// (flyer 580 cm/s from boot's own flyer clamp) when uncollected.
    fn mounted_species_speeds(&self, world: &World, dino_id: ObjectId) -> (f32, f32, bool) {
        let cls_name = world
            .objects()
            .class_of(dino_id)
            .map(|r| world.names().resolve(r))
            .unwrap_or_default();
        let lower = cls_name.to_ascii_lowercase();
        let stem = lower.strip_suffix("_c").unwrap_or(&lower).to_string();
        let flags = self
            .stasis_range_multipliers
            .get(&format!("{META_FLAGS_PREFIX}{lower}"))
            .or_else(|| self.stasis_range_multipliers.get(&format!("{META_FLAGS_PREFIX}{stem}")))
            .copied()
            .unwrap_or(0.0) as u32;
        let is_flyer = flags & DINO_FLAG_FLYER != 0;
        let meta_speed = self
            .stasis_range_multipliers
            .get(&format!("{META_SPEED_PREFIX}{lower}"))
            .or_else(|| self.stasis_range_multipliers.get(&format!("{META_SPEED_PREFIX}{stem}")))
            .copied()
            .filter(|s| s.is_finite() && *s > 0.0);
        let (walk, fly) = match meta_speed {
            Some(s) if is_flyer => (s * 0.8, s),
            Some(s) => (s, s),
            None if is_flyer => (460.0, 580.0),
            None => (500.0, 500.0),
        };
        (walk, fly, is_flyer)
    }

    /// Creates the ridden dino's movement state at mount time, seeded
    /// from the dino's live world transform (stock: the possessed
    /// pawn's CMC keeps running; prediction starts at the pawn pose).
    pub fn init_mounted_state(&mut self, connection_id: u32, world: &World, dino_id: ObjectId) {
        let (walk, fly, is_flyer) = self.mounted_species_speeds(world, dino_id);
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
        // Flyers usually sit landed at mount; stock sets the mode from
        // the class default land mode (Walking) and switches to Flying
        // on jump/fly input via the move's packed movement mode.
        let state = MountedMoveState::new(loc, rot, walk, fly, is_flyer);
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
        let net_config = self.net_move_config.clone();

        let player = self.players.get_mut(&connection_id)?;
        let dino_id = player.mounted_dino?;
        let state = player.mounted_state.as_mut()?;

        let mut client_rotation = Rotator::from_packed_view(input.view);
        client_rotation.roll = input.client_roll as f32 * (360.0 / 256.0);

        let old_loc = state.movement.location;
        let bound = state.speed_bound();
        let mut outcome = state.movement.server_move_dino(
            input,
            client_rotation,
            server_now_secs,
            world_time,
            &mut state.prediction,
            &net_config,
            physics,
        );

        // Same accept-on-bounds fallback as the survivor path: when the
        // static-physics sim over-corrects a physically plausible
        // client step (structure basing, large capsule, flyer air
        // control), accept the client location instead of rubber-banding.
        if let ReconcileOutcome::Corrected { delta_time, .. } = outcome
            && input.client_loc.is_finite()
            && input.client_loc != ark_movement::server_move::SKIP_CLIENT_ERROR_CHECK_LOC
        {
            let step = input.client_loc - old_loc;
            let dt_eff = delta_time.max(0.033);
            let horiz = (step.x * step.x + step.y * step.y).sqrt();
            let max_horiz = bound * dt_eff + 300.0;
            if horiz <= max_horiz && step.z.abs() <= bound * dt_eff + 600.0 {
                state.movement.location = input.client_loc;
                state.movement.velocity = step * (1.0 / dt_eff);
                let (mode, custom) = MovementMode::unpack_network(input.client_movement_mode);
                state.movement.set_movement_mode(mode, custom);
                outcome = ReconcileOutcome::Accepted {
                    delta_time,
                    error_squared: 0.0,
                    adjustment: ClientAdjustment::AckGoodMove { timestamp: input.timestamp },
                };
            }
        }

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

    /// Applies one stock rotation-only move (`ServerMoveOnlyRotation`
    /// semantics) to the currently possessed pawn: the mounted dino
    /// when `on_mounted_dino`, else the survivor pawn. The caller acks
    /// the timestamp on the owning CMC channel (stock
    /// `SendClientMoveResponse`), which is what stops the client from
    /// getting stuck sending rotation-only moves forever.
    pub fn apply_rotation_only_move(
        &mut self,
        world: &mut World,
        connection_id: u32,
        on_mounted_dino: bool,
        view: u32,
        client_roll: u8,
    ) -> bool {
        let rot = unpack_rotation_view(view, client_roll);
        let Some(player) = self.players.get_mut(&connection_id) else {
            return false;
        };
        if on_mounted_dino {
            let Some(dino_id) = player.mounted_dino else {
                return false;
            };
            if let Some(state) = player.mounted_state.as_mut() {
                state.movement.rotation = rot;
            }
            player.movement.rotation = rot;
            if let Some(loc) = world.objects().location_of(dino_id) {
                let _ = world
                    .objects_mut()
                    .set_location(dino_id, [loc[0], loc[1], loc[2], rot.pitch, rot.yaw, rot.roll]);
            }
        } else {
            player.movement.rotation = rot;
            let pawn_id = player.world_pawn_id;
            if let Some(loc) = world.objects().location_of(pawn_id) {
                let _ = world
                    .objects_mut()
                    .set_location(pawn_id, [loc[0], loc[1], loc[2], rot.pitch, rot.yaw, rot.roll]);
            }
        }
        true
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
            p.movement.config.max_walk_speed = p.effective_max_walk_speed();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn mounted_state_starts_at_dino_pose_with_species_bound() {
        let state = MountedMoveState::new(
            MoveVec3::new(100.0, 200.0, 300.0),
            Rotator::new(0.0, 45.0, 0.0),
            500.0,
            580.0,
            false,
        );
        assert_eq!(state.movement.location, MoveVec3::new(100.0, 200.0, 300.0));
        assert!((state.movement.rotation.yaw - 45.0).abs() < 0.001);
        assert_eq!(state.movement.movement_mode, MovementMode::Walking);
        assert!((state.speed_bound() - 500.0 * MOUNTED_SPEED_HEADROOM).abs() < 0.01);
        assert!(!state.running);
    }
}
