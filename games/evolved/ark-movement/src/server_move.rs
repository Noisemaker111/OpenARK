//! `ServerMove` client-prediction timestamp verification, anti-speedhack margin,
//! autonomous replay, and client error reconciliation (`ClientAckGoodMove` / `ClientAdjustPosition`
//! / `ClientVeryShortAdjustPosition`).
//!
//! Every threshold and branch order is verified against `ShooterGameServer.pdb`:
//! - `UCharacterMovementComponent::VerifyClientTimeStamp` (`0x1424d8f80`)
//! - `UCharacterMovementComponent::ReadjustClientPositionToCurrent` (`0x1424d8fd0`)
//! - `UCharacterMovementComponent::ProcessClientTimeStamp` (`0x1424d9180`)
//! - `UCharacterMovementComponent::ServerMove_Implementation` (`0x1424d9670`)
//! - `UCharacterMovementComponent::ServerMoveDual_Implementation` (`0x1424d8e30`)
//! - `UCharacterMovementComponent::ServerMoveOld_Implementation` (`0x1424d7410`)
//! - `UCharacterMovementComponent::ServerMoveOnlyRotation_Implementation` (`0x1424da580`)
//! - `UCharacterMovementComponent::ServerMoveHandleClientError` (`0x1424d9e20`)
//! - `UCharacterMovementComponent::ServerMoveHandleClientErrorForDinos` (`0x1424d86f0`)
//!
//! `GAllowServerCombineMoves` (`FEngineLoop::PreInit` `0x1401b66e4`, true unless
//! `-nocombineclientmoves`) makes the RPC entry points store the move in `ClientMovedData` and
//! return; `ExecuteStoredMoves` (`0x1424b4b80`) later calls the same `_Implementation` with
//! `GInExecuteMove` set. The functions here are that executing pass. Queueing belongs to the
//! server glue, which owns the per-connection RPC batch.

use crate::collision::CollisionQuery;
use crate::component::CharacterMovement;
use crate::config::NetworkConfig;
use crate::math::{Rotator, Vec3};
use crate::types::{BaseId, BoneName, CompressedFlags, MovementInput, MovementMode};

/// UE 4.5 sentinel `ClientLoc == FVector(1.0, 2.0, 3.0)` that skips error checking
/// (`ServerMoveHandleClientError` `0x1424d9e20` first branch).
pub const SKIP_CLIENT_ERROR_CHECK_LOC: Vec3 = Vec3::new(1.0, 2.0, 3.0);

/// `FClientAdjustment` (`FNetworkPredictionData_Server_Character::PendingAdjustment`, `+0x10`,
/// 72 bytes). `SendClientAdjustment` (`0x1424dae00`) sends it while `TimeStamp > 0` and then
/// clears `TimeStamp` and `bAckGoodMove`; the other fields keep their last values.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ClientAdjustment {
    /// `TimeStamp` (`+0x10`).
    pub time_stamp: f32,
    /// `DeltaTime` (`+0x14`).
    pub delta_time: f32,
    /// `NewLoc` (`+0x18`): world location, or `BasedMovement.Location` when base-relative.
    pub new_loc: Vec3,
    /// `NewVel` (`+0x24`).
    pub new_vel: Vec3,
    /// `NewRot` (`+0x30`).
    pub new_rot: Rotator,
    /// `NewBase` (`+0x40`).
    pub new_base: Option<BaseId>,
    /// `NewBaseBoneName` (`+0x48`).
    pub new_base_bone_name: BoneName,
    /// `bAckGoodMove` (`+0x50`).
    pub ack_good_move: bool,
    /// `bBaseRelativePosition` (`+0x51`).
    pub base_relative_position: bool,
    /// `MovementMode` (`+0x52`, packed).
    pub movement_mode: u8,
}

/// `FNetworkPredictionData_Server_Character` (`size = 136`), allocated by
/// `UCharacterMovementComponent::GetPredictionData_Server` (`0x1424d5510`), plus the two
/// `UCharacterMovementComponent` fields `ProcessClientTimeStamp` reads beside it.
#[derive(Clone, Debug, PartialEq)]
pub struct ServerPredictionData {
    /// `FNetworkPredictionData_Server::ServerTimeStamp` (`+0x08`, `FPlatformTime::Seconds`).
    pub server_time_stamp: f64,
    /// `PendingAdjustment` (`+0x10`).
    pub pending_adjustment: ClientAdjustment,
    /// `CurrentClientTimeStamp` (`+0x58`).
    pub current_client_timestamp: f32,
    /// `LastUpdateTime` (`+0x60`, `UWorld::TimeSeconds` of the last correction).
    pub last_update_time: f64,
    /// `MaxResponseTime` (`+0x68`, `0x3e000000` = `0.125`).
    pub max_response_time: f32,
    /// `TimeMargin` (`+0x70`).
    pub time_margin: f64,
    /// `SpikeMargin` (`+0x78`).
    pub spike_margin: f64,
    /// `bSpeedHackDetected` (`+0x80`).
    pub speed_hack_detected: bool,
    /// `bSpikeDetected` (`+0x81`).
    pub spike_detected: bool,
    /// `bHasProcessedAny` (`+0x82`).
    pub has_processed_any: bool,
    /// `bBurstSpikeDetected` (`+0x83`): skips `MoveAutonomous` and error checks while set.
    pub burst_spike_detected: bool,
    /// `BurstSpikeDelay` (`+0x84`).
    pub burst_spike_delay: f32,
    /// `UCharacterMovementComponent::LastTimeStamp` (`+0x534`, constructor `-1.0f`, `0x1424b2cc1`).
    pub last_timestamp: f32,
    /// `UCharacterMovementComponent::LastMoveAtTime` (`+0x538`, constructor `-1.0`, `0x1424b2ccb`).
    pub last_move_at_time: f64,
}

impl Default for ServerPredictionData {
    fn default() -> Self {
        Self {
            server_time_stamp: 0.0,
            pending_adjustment: ClientAdjustment::default(),
            current_client_timestamp: 0.0,
            last_update_time: 0.0,
            max_response_time: 0.125,
            time_margin: 0.0,
            spike_margin: 0.0,
            speed_hack_detected: false,
            spike_detected: false,
            has_processed_any: false,
            burst_spike_detected: false,
            burst_spike_delay: 0.0,
            last_timestamp: -1.0,
            last_move_at_time: -1.0,
        }
    }
}

/// World and controller state the `ServerMove*_Implementation` functions read outside the
/// movement component.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ServerMoveContext {
    /// `FPlatformTime::Seconds()` at execution (`ServerTimeStamp`, `LastMoveAtTime`).
    pub server_now_secs: f64,
    /// `GetWorld()->TimeSeconds` (`LastUpdateTime`, `WithinUpdateDelayBounds`).
    pub world_time_secs: f64,
    /// `Cast<APlayerController>(CharacterOwner->Controller)`: `None` when the owner has no
    /// player controller, else the result of
    /// `APlayerController::NotifyServerReceivedClientData(CharacterOwner, TimeStamp)` (`0x10f8`).
    pub player_controller: Option<bool>,
    /// `AWorldSettings::Pauser != nullptr`.
    pub paused: bool,
    /// `AWorldSettings::GetEffectiveTimeDilation()` (`ServerMoveOld_Implementation`).
    pub time_dilation: f32,
}

impl ServerMoveContext {
    /// A possessed, acknowledged player pawn in an unpaused world without time dilation.
    pub fn player(server_now_secs: f64, world_time_secs: f64) -> Self {
        Self {
            server_now_secs,
            world_time_secs,
            player_controller: Some(true),
            paused: false,
            time_dilation: 1.0,
        }
    }
}

/// Wire payload of `ServerMove_Implementation` (`0x1424d9670`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ServerMoveInput {
    pub timestamp: f32,
    pub in_accel: Vec3,
    pub client_loc: Vec3,
    pub compressed_flags: CompressedFlags,
    pub client_roll: u8,
    pub view: u32,
    pub client_movement_base: Option<BaseId>,
    pub client_base_bone_name: BoneName,
    pub client_movement_mode: u8,
}

/// Wire payload of `ServerMoveDual_Implementation` (`0x1424d8e30`): old move + current move.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ServerMoveDualInput {
    pub time_stamp0: f32,
    pub in_accel0: Vec3,
    pub pending_flags: CompressedFlags,
    pub view0: u32,
    pub current: ServerMoveInput,
}

/// Wire payload of `ServerMoveOld_Implementation` (`0x1424d7410`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ServerMoveOldInput {
    pub old_timestamp: f32,
    pub old_accel: Vec3,
    pub old_move_flags: CompressedFlags,
}

impl ServerMoveDualInput {
    /// First `ServerMove_Implementation` call of `ServerMoveDual_Implementation` (`0x1424d8e30`):
    /// `ClientLoc = (1,2,3)` with the current move's roll, base, bone and mode.
    pub fn pending_move(self) -> ServerMoveInput {
        ServerMoveInput {
            timestamp: self.time_stamp0,
            in_accel: self.in_accel0,
            client_loc: SKIP_CLIENT_ERROR_CHECK_LOC,
            compressed_flags: self.pending_flags,
            client_roll: self.current.client_roll,
            view: self.view0,
            client_movement_base: self.current.client_movement_base,
            client_base_bone_name: self.current.client_base_bone_name,
            client_movement_mode: self.current.client_movement_mode,
        }
    }
}

/// Outcome of processing a `ServerMove` RPC.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ReconcileOutcome {
    /// Rejected by the entry gates, `VerifyClientTimeStamp` or `ProcessClientTimeStamp`.
    Rejected {
        reason: RejectReason,
        adjustment: Option<ClientAdjustment>,
    },
    /// Move simulated on server; error check skipped (e.g., `(1,2,3)` sentinel or update delay bounds).
    SimulatedNoCheck { delta_time: f32 },
    /// Client position/mode matched within tolerance (`ClientAckGoodMove`).
    Accepted {
        delta_time: f32,
        error_squared: f32,
        adjustment: ClientAdjustment,
    },
    /// Client drifted beyond tolerance or movement mode differed (`ClientAdjustPosition` / `VeryShortAdjust`).
    Corrected {
        delta_time: f32,
        error_squared: f32,
        tolerance_squared: f32,
        mode_mismatch: bool,
        adjustment: ClientAdjustment,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RejectReason {
    InvalidInput,
    StaleTimestamp,
    SpeedHackOrRewind,
}

/// UE 4.5 `UCharacterMovementComponent::VerifyClientTimeStamp` (`0x1424d8f80`).
pub fn verify_client_timestamp(
    timestamp: f32,
    server_data: &mut ServerPredictionData,
    net_config: &NetworkConfig,
) -> bool {
    let delta = timestamp - server_data.current_client_timestamp;
    if delta.abs() <= net_config.min_time_between_timestamp_resets * 0.5 {
        return server_data.current_client_timestamp < timestamp;
    }
    if delta < 0.0 {
        server_data.current_client_timestamp = 0.0;
        return true;
    }
    false
}

/// UE 4.5 `AGameNetworkManager::WithinUpdateDelayBounds` (`0x1425432a0`).
#[inline]
pub fn within_update_delay_bounds(
    world_time_secs: f64,
    last_update_time: f64,
    net_config: &NetworkConfig,
) -> bool {
    if net_config.current_net_speed <= 0.0 || last_update_time <= 0.0 {
        return false;
    }
    let min_interval = (net_config.move_rep_size / net_config.current_net_speed) as f64;
    (world_time_secs - last_update_time) < min_interval
}

/// `ServerMove_Implementation` (`0x1424d9670`) view unpacking:
/// `(View & 0xffff) * 360 * 1.5258789e-05`, `(View >> 16) * 360 * 1.5258789e-05`,
/// `ClientRoll * 360 * 0.00390625`.
fn view_rotation(view: u32, client_roll: u8) -> Rotator {
    Rotator::new(
        (view & 0xffff) as f32 * 360.0 * 1.525_878_9e-5,
        (view >> 16) as f32 * 360.0 * 1.525_878_9e-5,
        client_roll as f32 * 360.0 * 0.003_906_25,
    )
}

impl CharacterMovement {
    /// `UCharacterMovementComponent::HasValidData` (`0x640`): the Rust component always owns its
    /// updated capsule and character.
    #[inline]
    pub fn has_valid_data(&self) -> bool {
        true
    }

    /// `MovementBaseUtility::IsDynamicBase` (`0x1424ad210`) +
    /// `MovementBaseUtility::GetMovementBaseTransform` (`0x1424ad800`): the base transform when
    /// the base is a movable component that allows based characters.
    fn dynamic_base_transform(
        world: &impl CollisionQuery,
        base: Option<BaseId>,
    ) -> Option<crate::types::BaseTransform> {
        base.and_then(|id| world.base_transform(id)).filter(|t| t.is_dynamic)
    }

    /// `UCharacterMovementComponent::ReadjustClientPositionToCurrent` (`0x1424d8fd0`).
    pub fn readjust_client_position_to_current(
        &self,
        timestamp: f32,
        world_time_secs: f64,
        server_data: &mut ServerPredictionData,
        world: &impl CollisionQuery,
    ) {
        let adjustment = &mut server_data.pending_adjustment;
        adjustment.new_vel = self.velocity;
        adjustment.new_base = self.movement_base;
        adjustment.new_base_bone_name = self.movement_base_bone_name;
        adjustment.new_loc = self.location;
        adjustment.new_rot = self.rotation;
        adjustment.base_relative_position =
            Self::dynamic_base_transform(world, self.movement_base).is_some();
        if adjustment.base_relative_position {
            adjustment.new_loc = self.based_movement_location;
        }
        adjustment.time_stamp = timestamp;
        adjustment.delta_time = 0.0;
        server_data.last_update_time = world_time_secs;
        adjustment.ack_good_move = false;
        adjustment.movement_mode = self.movement_mode.pack_network(self.custom_movement_mode);
    }

    /// ARK `UCharacterMovementComponent::ProcessClientTimeStamp` (`0x1424d9180`).
    pub fn process_client_timestamp(
        &self,
        timestamp: f32,
        ctx: &ServerMoveContext,
        server_data: &mut ServerPredictionData,
        net_config: &NetworkConfig,
        world: &impl CollisionQuery,
    ) -> bool {
        if !server_data.has_processed_any {
            server_data.has_processed_any = true;
            return true;
        }
        let now = ctx.server_now_secs;
        let mut server_delta = 0.0f64;
        if server_data.last_move_at_time == 0.0
            || server_data.last_move_at_time + 10.0 <= now
            || server_data.last_timestamp < timestamp
            || 200.0 <= (server_data.last_timestamp - timestamp).abs()
        {
            server_data.last_timestamp = timestamp;
            server_data.last_move_at_time = now;
            let mut burst_check = true;
            if net_config.disable_timestamp_verification || 0.0 < server_data.server_time_stamp {
                server_delta = now - server_data.server_time_stamp;
                if server_delta > 2.0 {
                    server_data.burst_spike_detected = true;
                    server_data.burst_spike_delay = 0.25;
                    burst_check = false;
                }
            } else {
                server_data.server_time_stamp = now;
            }
            if burst_check && server_data.burst_spike_detected {
                server_data.burst_spike_delay =
                    (server_data.burst_spike_delay as f64 - server_delta) as f32;
                if server_data.burst_spike_delay < 0.0 {
                    server_data.burst_spike_detected = false;
                }
            }
            if !net_config.using_speed_hack_detection {
                return true;
            }
            if let Some(base) = self.movement_base
                && world.base_owner_is_wild_kaiju_dino(base)
            {
                return true;
            }
            let time_diff = (timestamp - server_data.current_client_timestamp) as f64 - server_delta;
            let mut denom = time_diff.abs();
            if denom < 0.01 {
                denom = 0.01;
            }
            let multiplier = net_config.speed_hack_multiplier as f64;
            if server_delta <= 1.25 {
                if server_data.spike_detected {
                    server_data.spike_margin -= server_delta;
                    if server_data.spike_margin < 1.25 {
                        server_data.spike_detected = false;
                    }
                }
            } else {
                server_data.spike_detected = true;
                server_data.spike_margin = server_delta;
            }
            let mut readjust_only = false;
            if server_data.speed_hack_detected {
                server_data.time_margin -= server_delta;
                if 1.0 <= server_data.time_margin {
                    readjust_only = true;
                } else {
                    server_data.speed_hack_detected = false;
                }
            }
            if !readjust_only {
                let min_margin = if server_data.spike_detected {
                    -server_data.spike_margin
                } else {
                    -1.25
                };
                let margin =
                    (time_diff + server_data.time_margin) - (server_delta / denom) * 0.01 * multiplier;
                server_data.time_margin = if min_margin <= margin {
                    if margin < 2.25 { margin } else { 2.25 }
                } else {
                    min_margin
                };
                if server_data.time_margin < 2.0 {
                    return true;
                }
                server_data.speed_hack_detected = true;
            }
        } else {
            server_data.speed_hack_detected = true;
        }
        server_data.current_client_timestamp = timestamp;
        server_data.server_time_stamp = now;
        self.readjust_client_position_to_current(timestamp, ctx.world_time_secs, server_data, world);
        false
    }

    /// UE 4.5 + ARK `UCharacterMovementComponent::ServerMove_Implementation` (`0x1424d9670`),
    /// executing branch (`!GAllowServerCombineMoves || GInExecuteMove`).
    /// Stock `UCharacterMovementComponent::ServerMove_Implementation`
    pub fn server_move<Q: CollisionQuery>(
        &mut self,
        input: ServerMoveInput,
        ctx: &ServerMoveContext,
        server_data: &mut ServerPredictionData,
        net_config: &NetworkConfig,
        world: &Q,
    ) -> ReconcileOutcome {
        if !self.has_valid_data()
            || !self.primary_component_tick_enabled
            || input.timestamp.is_nan()
            || !input.in_accel.is_finite()
            || !input.client_loc.is_finite()
        {
            return ReconcileOutcome::Rejected {
                reason: RejectReason::InvalidInput,
                adjustment: None,
            };
        }
        if !verify_client_timestamp(input.timestamp, server_data, net_config) {
            return ReconcileOutcome::Rejected {
                reason: RejectReason::StaleTimestamp,
                adjustment: None,
            };
        }
        if !self.process_client_timestamp(input.timestamp, ctx, server_data, net_config, world) {
            return ReconcileOutcome::Rejected {
                reason: RejectReason::SpeedHackOrRewind,
                adjustment: Some(server_data.pending_adjustment),
            };
        }
        let mut accel = input.in_accel;
        let mut received_client_data = true;
        if let Some(received) = ctx.player_controller {
            received_client_data = received;
            if !received {
                accel = Vec3::ZERO;
            }
        }
        // bReplicateRelativeToAttachedParent == 0: ConvertToAbsAccel (0x1424d4b00 inlined
        // template). The attached-parent branch converts only when the pawn has an attach
        // parent actor; Rust pawns have none.
        if !net_config.replicate_relative_to_attached_parent
            && let Some(base) = Self::dynamic_base_transform(world, input.client_movement_base)
        {
            accel = base.rotation.rotate_vector(accel);
        }
        let delta_time = (input.timestamp - server_data.current_client_timestamp)
            .min(server_data.max_response_time);
        server_data.current_client_timestamp = input.timestamp;
        server_data.server_time_stamp = ctx.server_now_secs;
        let mut view_rot = view_rotation(input.view, input.client_roll);
        if let Some(base) = Self::dynamic_base_transform(world, input.client_movement_base) {
            let base_rot = base.rotation.to_rotator();
            view_rot.pitch += base_rot.pitch;
            view_rot.yaw += base_rot.yaw;
        }
        if received_client_data && !server_data.burst_spike_detected {
            if !ctx.paused && 0.0 < delta_time {
                // PC->SetControlRotation + PC->UpdateRotation feed the pawn rotation that
                // MoveAutonomous runs with.
                self.move_autonomous(
                    input.timestamp,
                    delta_time,
                    MovementInput {
                        acceleration: accel,
                        control_rotation: view_rot,
                        compressed_flags: input.compressed_flags,
                    },
                    world,
                );
            }
            return self.server_move_handle_client_error(
                input.timestamp,
                delta_time,
                accel,
                input.client_loc,
                input.client_movement_base,
                input.client_base_bone_name,
                input.client_movement_mode,
                ctx,
                server_data,
                net_config,
                world,
            );
        }
        ReconcileOutcome::SimulatedNoCheck { delta_time }
    }

    /// `ServerMoveDual_Implementation` (`0x1424d8e30`): `ServerMove_Implementation` for the
    /// pending move with `ClientLoc = (1,2,3)`, then for the current move.
    /// Stock `UCharacterMovementComponent::ServerMoveDual_Implementation`
    pub fn server_move_dual<Q: CollisionQuery>(
        &mut self,
        dual: ServerMoveDualInput,
        ctx: &ServerMoveContext,
        server_data: &mut ServerPredictionData,
        net_config: &NetworkConfig,
        world: &Q,
    ) -> ReconcileOutcome {
        let _ = self.server_move(dual.pending_move(), ctx, server_data, net_config, world);
        self.server_move(dual.current, ctx, server_data, net_config, world)
    }

    /// `ServerMoveOld_Implementation` (`0x1424d7410`), executing branch: replays a dropped
    /// move through `MoveAutonomous` without a client error check.
    /// Stock `UCharacterMovementComponent::ServerMoveOld_Implementation`
    pub fn server_move_old<Q: CollisionQuery>(
        &mut self,
        old: ServerMoveOldInput,
        ctx: &ServerMoveContext,
        server_data: &mut ServerPredictionData,
        net_config: &NetworkConfig,
        world: &Q,
    ) -> ReconcileOutcome {
        if !self.has_valid_data()
            || !self.primary_component_tick_enabled
            || old.old_timestamp.is_nan()
            || !old.old_accel.is_finite()
        {
            return ReconcileOutcome::Rejected {
                reason: RejectReason::InvalidInput,
                adjustment: None,
            };
        }
        if !verify_client_timestamp(old.old_timestamp, server_data, net_config) {
            return ReconcileOutcome::Rejected {
                reason: RejectReason::StaleTimestamp,
                adjustment: None,
            };
        }
        if !self.process_client_timestamp(old.old_timestamp, ctx, server_data, net_config, world) {
            return ReconcileOutcome::Rejected {
                reason: RejectReason::SpeedHackOrRewind,
                adjustment: Some(server_data.pending_adjustment),
            };
        }
        let max_delta = ctx.time_dilation * server_data.max_response_time;
        let mut delta_time = old.old_timestamp - server_data.current_client_timestamp;
        if max_delta < delta_time {
            delta_time = max_delta;
        }
        // MoveAutonomous runs with the pawn's current rotation; ServerMoveOld carries no view.
        let rotation = self.rotation;
        self.move_autonomous(
            old.old_timestamp,
            delta_time,
            MovementInput {
                acceleration: old.old_accel,
                control_rotation: rotation,
                compressed_flags: old.old_move_flags,
            },
            world,
        );
        server_data.current_client_timestamp = old.old_timestamp;
        server_data.server_time_stamp = ctx.server_now_secs;
        ReconcileOutcome::SimulatedNoCheck { delta_time }
    }

    /// `ServerMoveOnlyRotation_Implementation` (`0x1424da580`), executing branch.
    /// Stock `UCharacterMovementComponent::ServerMoveOnlyRotation_Implementation`
    pub fn server_move_only_rotation<Q: CollisionQuery>(
        &mut self,
        timestamp: f32,
        client_roll: u8,
        view: u32,
        ctx: &ServerMoveContext,
        server_data: &mut ServerPredictionData,
        net_config: &NetworkConfig,
        world: &Q,
    ) -> ReconcileOutcome {
        if !self.has_valid_data() || !self.primary_component_tick_enabled || timestamp.is_nan() {
            return ReconcileOutcome::Rejected {
                reason: RejectReason::InvalidInput,
                adjustment: None,
            };
        }
        if !verify_client_timestamp(timestamp, server_data, net_config) {
            return ReconcileOutcome::Rejected {
                reason: RejectReason::StaleTimestamp,
                adjustment: None,
            };
        }
        if !self.process_client_timestamp(timestamp, ctx, server_data, net_config, world) {
            return ReconcileOutcome::Rejected {
                reason: RejectReason::SpeedHackOrRewind,
                adjustment: Some(server_data.pending_adjustment),
            };
        }
        let delta_time =
            (timestamp - server_data.current_client_timestamp).min(server_data.max_response_time);
        server_data.current_client_timestamp = timestamp;
        server_data.server_time_stamp = ctx.server_now_secs;
        let view_rot = view_rotation(view, client_roll);
        // PC->SetControlRotation precedes NotifyServerReceivedClientData here.
        if ctx.player_controller == Some(false) {
            return ReconcileOutcome::SimulatedNoCheck { delta_time };
        }
        if !ctx.paused && 0.0 < delta_time {
            // MoveAutonomous(TimeStamp, DeltaTime, 0x10, FVector::ZeroVector) (0x1424da7df).
            self.move_autonomous(
                timestamp,
                delta_time,
                MovementInput {
                    acceleration: Vec3::ZERO,
                    control_rotation: view_rot,
                    compressed_flags: CompressedFlags(CompressedFlags::RESERVED_1),
                },
                world,
            );
        }
        // ServerMoveHandleClientError(TimeStamp, DeltaTime, ZeroVector, component location,
        // BasedMovement.MovementBase, BasedMovement.BoneName, PackNetworkMovementMode()).
        let location = self.location;
        let base = self.movement_base;
        let bone = self.movement_base_bone_name;
        let mode = self.movement_mode.pack_network(self.custom_movement_mode);
        self.server_move_handle_client_error(
            timestamp,
            delta_time,
            Vec3::ZERO,
            location,
            base,
            bone,
            mode,
            ctx,
            server_data,
            net_config,
            world,
        )
    }

    /// ARK `ServerMoveWithRotation` / `ServerMoveHandleClientErrorForDinos` (`0x1424d86f0`)
    /// used when a player rides a dino.
    #[allow(clippy::too_many_arguments)]
    pub fn server_move_dino<Q: CollisionQuery>(
        &mut self,
        input: ServerMoveInput,
        client_rotation: Rotator,
        ctx: &ServerMoveContext,
        server_data: &mut ServerPredictionData,
        net_config: &NetworkConfig,
        world: &Q,
    ) -> ReconcileOutcome {
        if !input.timestamp.is_finite()
            || !input.in_accel.is_finite()
            || !input.client_loc.is_finite()
        {
            return ReconcileOutcome::Rejected {
                reason: RejectReason::InvalidInput,
                adjustment: None,
            };
        }
        if !verify_client_timestamp(input.timestamp, server_data, net_config) {
            return ReconcileOutcome::Rejected {
                reason: RejectReason::StaleTimestamp,
                adjustment: None,
            };
        }
        if !self.process_client_timestamp(input.timestamp, ctx, server_data, net_config, world) {
            return ReconcileOutcome::Rejected {
                reason: RejectReason::SpeedHackOrRewind,
                adjustment: Some(server_data.pending_adjustment),
            };
        }

        let max_dt = server_data.max_response_time.min(net_config.max_response_time);
        let delta_time = (input.timestamp - server_data.current_client_timestamp).clamp(0.0, max_dt);
        server_data.current_client_timestamp = input.timestamp;
        server_data.server_time_stamp = ctx.server_now_secs;

        let mut world_accel = input.in_accel;
        if let Some(base_tf) = Self::dynamic_base_transform(world, input.client_movement_base) {
            world_accel = base_tf.rotation.rotate_vector(world_accel);
        }

        if server_data.burst_spike_detected {
            return ReconcileOutcome::SimulatedNoCheck { delta_time };
        }

        let quantized_accel = world_accel.net_quantize_100();
        if delta_time > 0.0 {
            self.move_autonomous(
                input.timestamp,
                delta_time,
                MovementInput {
                    acceleration: quantized_accel,
                    control_rotation: client_rotation,
                    compressed_flags: input.compressed_flags,
                },
                world,
            );
        }

        self.server_move_handle_client_error_for_dinos(
            input.timestamp,
            delta_time,
            quantized_accel,
            input.client_loc.net_quantize_100(),
            input.client_movement_base,
            input.client_movement_mode,
            client_rotation,
            ctx,
            server_data,
            net_config,
            world,
        )
    }

    /// Fills `PendingAdjustment` for a correction the way `ServerMoveHandleClientError`
    /// (`0x1424d9e20`) and `ServerMoveHandleClientErrorForDinos` (`0x1424d86f0`) do.
    fn fill_pending_correction(
        &self,
        delta_time: f32,
        ctx: &ServerMoveContext,
        server_data: &mut ServerPredictionData,
        world: &impl CollisionQuery,
    ) {
        let base = self.movement_base;
        let adjustment = &mut server_data.pending_adjustment;
        adjustment.new_vel = self.velocity;
        adjustment.new_base = base;
        adjustment.new_base_bone_name = self.movement_base_bone_name;
        adjustment.new_loc = self.location;
        adjustment.new_rot = self.rotation;
        let relative = Self::dynamic_base_transform(world, base);
        adjustment.base_relative_position = relative.is_some();
        if let Some(base_tf) = relative {
            adjustment.new_loc = self.based_movement_location;
            // ConvertToRelativeAccel (0x1424d4820): rotate NewVel by the inverse base quat.
            adjustment.new_vel = base_tf.rotation.unrotate_vector(adjustment.new_vel);
        }
        adjustment.delta_time = delta_time;
        adjustment.ack_good_move = false;
        server_data.last_update_time = ctx.world_time_secs;
        adjustment.movement_mode = self.movement_mode.pack_network(self.custom_movement_mode);
    }

    /// UE 4.5 + ARK `UCharacterMovementComponent::ServerMoveHandleClientError` (`0x1424d9e20`).
    #[allow(clippy::too_many_arguments)]
    pub fn server_move_handle_client_error<Q: CollisionQuery>(
        &mut self,
        client_timestamp: f32,
        delta_time: f32,
        _accel: Vec3,
        relative_client_loc: Vec3,
        client_movement_base: Option<BaseId>,
        client_base_bone_name: BoneName,
        client_movement_mode: u8,
        ctx: &ServerMoveContext,
        server_data: &mut ServerPredictionData,
        net_config: &NetworkConfig,
        world: &Q,
    ) -> ReconcileOutcome {
        if relative_client_loc == SKIP_CLIENT_ERROR_CHECK_LOC {
            return ReconcileOutcome::SimulatedNoCheck { delta_time };
        }
        if ctx.world_time_secs != server_data.last_update_time
            && within_update_delay_bounds(ctx.world_time_secs, server_data.last_update_time, net_config)
        {
            return ReconcileOutcome::SimulatedNoCheck { delta_time };
        }
        // Base-relative ClientLoc is the capsule bottom: rotate into world space, add the base
        // location and the scaled capsule half height.
        let client_base = Self::dynamic_base_transform(world, client_movement_base);
        let mut client_loc = relative_client_loc;
        if let Some(base_tf) = client_base {
            let world_foot = base_tf.rotation.rotate_vector(relative_client_loc) + base_tf.location;
            client_loc = Vec3::new(
                world_foot.x,
                world_foot.y,
                world_foot.z + self.capsule.half_height,
            );
        }
        let mut loc_diff = self.location - client_loc;
        let server_mode = self.movement_mode.pack_network(self.custom_movement_mode);
        if net_config.replicate_relative_to_attached_parent {
            loc_diff.x = 0.0;
            loc_diff.y = 0.0;
        }
        let error_sq = loc_diff.size_squared();
        let tolerance_sq = if 0.0 < net_config.player_position_error_tolerance_override {
            net_config.player_position_error_tolerance_override
        } else if net_config.replicate_relative_to_attached_parent {
            net_config.attached_parent_error_squared
        } else if client_base.is_some() {
            net_config.dynamic_base_error_squared
        } else {
            net_config.max_position_error_squared
        };
        let within = error_sq < tolerance_sq || error_sq == tolerance_sq;
        let outcome = if !within || server_mode != client_movement_mode {
            self.fill_pending_correction(delta_time, ctx, server_data, world);
            ReconcileOutcome::Corrected {
                delta_time,
                error_squared: error_sq,
                tolerance_squared: tolerance_sq,
                mode_mismatch: server_mode != client_movement_mode,
                adjustment: server_data.pending_adjustment,
            }
        } else {
            if net_config.client_authoritative_position && !loc_diff.is_zero() {
                self.location = client_loc;
                self.apply_network_movement_mode(client_movement_mode, world);
                self.set_base(client_movement_base, client_base_bone_name);
                self.update_floor_from_adjustment(world);
                self.save_base_location(world);
            }
            server_data.pending_adjustment.ack_good_move = true;
            ReconcileOutcome::Accepted {
                delta_time,
                error_squared: error_sq,
                adjustment: server_data.pending_adjustment,
            }
        };
        server_data.pending_adjustment.time_stamp = client_timestamp;
        match outcome {
            ReconcileOutcome::Corrected { delta_time, error_squared, tolerance_squared, mode_mismatch, .. } => {
                ReconcileOutcome::Corrected {
                    delta_time,
                    error_squared,
                    tolerance_squared,
                    mode_mismatch,
                    adjustment: server_data.pending_adjustment,
                }
            }
            ReconcileOutcome::Accepted { delta_time, error_squared, .. } => ReconcileOutcome::Accepted {
                delta_time,
                error_squared,
                adjustment: server_data.pending_adjustment,
            },
            other => other,
        }
    }

    /// ARK `UCharacterMovementComponent::ServerMoveHandleClientErrorForDinos` (`0x1424d86f0`).
    #[allow(clippy::too_many_arguments)]
    fn server_move_handle_client_error_for_dinos<Q: CollisionQuery>(
        &mut self,
        client_timestamp: f32,
        delta_time: f32,
        in_accel: Vec3,
        client_loc_in: Vec3,
        client_movement_base: Option<BaseId>,
        client_movement_mode: u8,
        client_rotation: Rotator,
        ctx: &ServerMoveContext,
        server_data: &mut ServerPredictionData,
        net_config: &NetworkConfig,
        world: &Q,
    ) -> ReconcileOutcome {
        if client_loc_in == SKIP_CLIENT_ERROR_CHECK_LOC {
            return ReconcileOutcome::SimulatedNoCheck { delta_time };
        }
        if ctx.world_time_secs != server_data.last_update_time
            && within_update_delay_bounds(ctx.world_time_secs, server_data.last_update_time, net_config)
        {
            return ReconcileOutcome::SimulatedNoCheck { delta_time };
        }
        let mut client_loc = client_loc_in;
        if let Some(base_tf) = Self::dynamic_base_transform(world, client_movement_base) {
            let world_foot = base_tf.location + base_tf.rotation.rotate_vector(client_loc_in);
            client_loc = Vec3::new(
                world_foot.x,
                world_foot.y,
                world_foot.z + self.capsule.half_height,
            );
        }
        let loc_diff = self.location - client_loc;
        let server_mode = self.movement_mode.pack_network(self.custom_movement_mode);
        let error_sq = loc_diff.size_squared();
        // Uses the incoming acceleration for the moving vs stopped tolerance and checks yaw only.
        let is_moving_or_flying = self.movement_mode == MovementMode::Flying || !in_accel.is_zero();
        let tolerance_sq = if is_moving_or_flying {
            net_config.dino_position_error_tolerance_moving_flying
        } else {
            net_config.dino_position_error_tolerance_stopped
        };
        let rot_exceeded = self.rotation.yaw_angular_diff_degrees(client_rotation)
            > net_config.dino_rotation_error_tolerance_degrees;
        let mode_mismatch =
            net_config.server_correct_for_movement_mode_changes && server_mode != client_movement_mode;
        let outcome = if error_sq > tolerance_sq || rot_exceeded || mode_mismatch {
            self.fill_pending_correction(delta_time, ctx, server_data, world);
            server_data.pending_adjustment.new_vel = self.velocity;
            server_data.pending_adjustment.time_stamp = client_timestamp;
            ReconcileOutcome::Corrected {
                delta_time,
                error_squared: error_sq,
                tolerance_squared: tolerance_sq,
                mode_mismatch,
                adjustment: server_data.pending_adjustment,
            }
        } else {
            if net_config.client_authoritative_position
                && (!loc_diff.is_zero() || server_mode != client_movement_mode)
            {
                self.location = client_loc;
                let (cmode, ccustom) = MovementMode::unpack_network(client_movement_mode);
                self.set_movement_mode(cmode, ccustom, world);
            }
            server_data.pending_adjustment.ack_good_move = true;
            server_data.pending_adjustment.time_stamp = client_timestamp;
            ReconcileOutcome::Accepted {
                delta_time,
                error_squared: error_sq,
                adjustment: server_data.pending_adjustment,
            }
        };
        outcome
    }
}
