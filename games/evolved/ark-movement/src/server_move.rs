//! `ServerMove` client-prediction timestamp verification, anti-speedhack margin,
//! autonomous replay, and client error reconciliation (`ClientAckGoodMove` / `ClientAdjustPosition`
//! / `ClientVeryShortAdjustPosition`).
//!
//! Every threshold and branch order is verified against `ShooterGameServer.pdb`:
//! - `UCharacterMovementComponent::VerifyClientTimeStamp` (`0x024d8f80`)
//! - `UCharacterMovementComponent::ProcessClientTimeStamp` (`0x024d9180`)
//! - `UCharacterMovementComponent::ServerMove_Implementation` (`0x024d9670`)
//! - `UCharacterMovementComponent::ServerMoveHandleClientError` (`0x024d9e20`)
//! - `UCharacterMovementComponent::ServerMoveHandleClientErrorForDinos` (`0x024d86f0`)

use crate::collision::CollisionQuery;
use crate::component::CharacterMovement;
use crate::config::NetworkConfig;
use crate::math::{Rotator, Vec3};
use crate::types::{BaseId, CompressedFlags, MovementInput, MovementMode};

/// UE 4.5 sentinel `ClientLoc == FVector(1.0, 2.0, 3.0)` that skips error checking
/// (`ServerMoveHandleClientError` `0x024d9e50..0x024d9e76`).
pub const SKIP_CLIENT_ERROR_CHECK_LOC: Vec3 = Vec3::new(1.0, 2.0, 3.0);

/// Anti-speedhack constants decoded from `ProcessClientTimeStamp` (`0x024d9180..0x024d9631`).
pub const TIMESTAMP_MIN_DRIFT_DENOM: f64 = 0.01;
pub const TIMESTAMP_SPIKE_THRESHOLD: f64 = 1.25;
pub const TIMESTAMP_SPEEDHACK_CLEAR: f64 = 1.0;
pub const TIMESTAMP_MIN_MARGIN: f64 = -1.25;
pub const TIMESTAMP_MAX_MARGIN: f64 = 2.25;
pub const TIMESTAMP_SPEEDHACK_TRIGGER: f64 = 2.0;
pub const TIMESTAMP_REWIND_WINDOW_SECS: f64 = 10.0;
pub const TIMESTAMP_REWIND_MAX_DELTA: f32 = 200.0;
/// `ProcessClientTimeStamp` (`0x1424d9180`) burst-spike threshold & delay.
pub const TIMESTAMP_BURST_SPIKE_THRESHOLD: f64 = 2.0;
pub const TIMESTAMP_BURST_SPIKE_DELAY: f64 = 0.25;

/// Mirrors `FNetworkPredictionData_Server_Character` (`size = 136`, `+0x58..+0x84`).
#[derive(Clone, Debug, PartialEq)]
pub struct ServerPredictionData {
    /// `+0x08`: server wall-clock time (seconds) of the last accepted move.
    pub server_time_stamp: f64,
    /// `+0x58`: last accepted client timestamp (`f32`).
    pub current_client_timestamp: f32,
    /// `+0x60`: world time (seconds) when the last correction was sent.
    pub last_update_time: f64,
    /// `+0x68`: per-move delta time cap (`0.125` s).
    pub max_response_time: f32,
    /// `+0x70`: accumulated client-vs-server clock drift margin.
    pub time_margin: f64,
    /// `+0x78`: spike allowance margin.
    pub spike_margin: f64,
    /// `+0x80`: true while client is flagged for speedhack throttling.
    pub speed_hack_detected: bool,
    /// `+0x81`: true while recovering from a server/client stall spike.
    pub spike_detected: bool,
    /// `bBurstSpikeDetected` (`0x1424d9180`): skips `MoveAutonomous` & client error checks while >0.
    pub burst_spike_detected: bool,
    /// `BurstSpikeDelay` (`0x1424d9180`): set to `0.25` s when `server_delta > 2.0` s.
    pub burst_spike_delay: f64,
    /// `+0x82`: true once the first move has been processed.
    pub has_processed_any: bool,
    /// `UCharacterMovementComponent::LastTimeStamp` (`+0x534`).
    pub last_timestamp: f32,
    /// `UCharacterMovementComponent::LastMoveAtTime` (`+0x538`).
    pub last_move_at_time: f64,
    /// Pending adjustment waiting to be sent to the client (`+0x10`).
    pub pending_adjustment: Option<ClientAdjustment>,
}

impl Default for ServerPredictionData {
    fn default() -> Self {
        Self {
            server_time_stamp: 0.0,
            current_client_timestamp: 0.0,
            last_update_time: 0.0,
            max_response_time: 0.125,
            time_margin: 0.0,
            spike_margin: 0.0,
            speed_hack_detected: false,
            spike_detected: false,
            burst_spike_detected: false,
            burst_spike_delay: 0.0,
            has_processed_any: false,
            last_timestamp: -1.0,
            last_move_at_time: -1.0,
            pending_adjustment: None,
        }
    }
}

/// Wire payload of `ServerMove_Implementation` (`0x024d9670`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ServerMoveInput {
    pub timestamp: f32,
    pub in_accel: Vec3,
    pub client_loc: Vec3,
    pub compressed_flags: CompressedFlags,
    pub client_roll: u8,
    pub view: u32,
    pub client_movement_base: Option<BaseId>,
    pub client_movement_mode: u8,
}

/// Wire payload of `ServerMoveDual_Implementation` (`0x024d8e30`): old move + current move.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ServerMoveDualInput {
    pub time_stamp0: f32,
    pub in_accel0: Vec3,
    pub pending_flags: CompressedFlags,
    pub view0: u32,
    pub current: ServerMoveInput,
}

/// Wire payload of `ServerMoveOld_Implementation` (`0x024d7410`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ServerMoveOldInput {
    pub old_timestamp: f32,
    pub old_accel: Vec3,
    pub old_move_flags: CompressedFlags,
}

impl ServerMoveDualInput {
    /// First call from ServerMoveDual_Implementation (0x1424d8e30).
    /// The pending sample contributes movement but carries no position check.
    pub fn pending_move(self) -> ServerMoveInput {
        ServerMoveInput {
            timestamp: self.time_stamp0,
            in_accel: self.in_accel0,
            client_loc: SKIP_CLIENT_ERROR_CHECK_LOC,
            compressed_flags: self.pending_flags,
            client_roll: self.current.client_roll,
            view: self.view0,
            client_movement_base: self.current.client_movement_base,
            client_movement_mode: self.current.client_movement_mode,
        }
    }
}

impl ServerMoveOldInput {
    /// ServerMoveOld_Implementation (0x1424d7410) uses the current rotation
    /// at execution time and does not report a new client location.
    pub fn into_move(self, current_view: u32) -> ServerMoveInput {
        ServerMoveInput {
            timestamp: self.old_timestamp,
            in_accel: self.old_accel,
            client_loc: SKIP_CLIENT_ERROR_CHECK_LOC,
            compressed_flags: self.old_move_flags,
            client_roll: 0,
            view: current_view,
            client_movement_base: None,
            client_movement_mode: 0,
        }
    }
}

/// Server-to-client response queued by `ServerMoveHandleClientError` (`FClientAdjustment`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ClientAdjustment {
    /// `ClientAckGoodMove(TimeStamp)` (`0x024db880`).
    AckGoodMove { timestamp: f32 },
    /// `ClientVeryShortAdjustPosition(...)` (`0x024dafa0`): used when velocity is near zero (`<= 9.0`).
    VeryShortAdjustPosition {
        timestamp: f32,
        new_loc: Vec3,
        new_base: Option<BaseId>,
        base_is_relative: bool,
        server_movement_mode: u8,
    },
    /// `ClientAdjustPosition(...)` (`0x024db070`): full position + velocity + mode correction.
    AdjustPosition {
        timestamp: f32,
        new_loc: Vec3,
        new_vel: Vec3,
        new_rotation: Option<Rotator>,
        new_base: Option<BaseId>,
        base_is_relative: bool,
        server_movement_mode: u8,
    },
}

/// Outcome of processing a `ServerMove` RPC.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ReconcileOutcome {
    /// Rejected due to NaN/Inf, stale timestamp, or speedhack throttle.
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

/// Exact UE 4.5 `UCharacterMovementComponent::VerifyClientTimeStamp` (`0x024d8f80`).
///
/// Handles monotonic timestamp progression and clean wraparound reset when the timestamp
/// jumps backward by more than `MinTimeBetweenTimeStampResets * 0.5` (120 s).
pub fn verify_client_timestamp(
    timestamp: f32,
    server_data: &mut ServerPredictionData,
    net_config: &NetworkConfig,
) -> bool {
    let delta = timestamp - server_data.current_client_timestamp;
    let reset_half = net_config.min_time_between_timestamp_resets * 0.5;
    if delta.abs() > reset_half {
        if delta < 0.0 {
            // Client timestamp reset to 0 after >120 s.
            server_data.current_client_timestamp = 0.0;
            return true;
        }
        return false;
    }
    timestamp > server_data.current_client_timestamp
}

/// Exact ARK `UCharacterMovementComponent::ProcessClientTimeStamp` (`0x024d9180`).
///
/// Tracks `TimeMargin` / `SpikeMargin` against server wall-clock `server_now_secs` to detect
/// speedhacks and timestamp rewinds while tolerating temporary stalls (`> 1.25` s).
pub fn process_client_timestamp(
    timestamp: f32,
    server_now_secs: f64,
    server_data: &mut ServerPredictionData,
    net_config: &NetworkConfig,
) -> bool {
    if !server_data.has_processed_any {
        server_data.has_processed_any = true;
        server_data.server_time_stamp = server_now_secs;
        server_data.last_timestamp = timestamp;
        server_data.last_move_at_time = server_now_secs;
        return true;
    }

    // Rewind guard (`0x024d91f4..0x024d92a3`):
    // Reject if within 10 s of last move and timestamp went backward by < 200 s.
    if server_data.last_move_at_time > 0.0
        && server_data.last_move_at_time + TIMESTAMP_REWIND_WINDOW_SECS > server_now_secs
        && timestamp <= server_data.last_timestamp
        && (server_data.last_timestamp - timestamp).abs() < TIMESTAMP_REWIND_MAX_DELTA
    {
        server_data.speed_hack_detected = true;
        server_data.current_client_timestamp = timestamp;
        server_data.server_time_stamp = server_now_secs;
        return false;
    }

    server_data.last_timestamp = timestamp;
    server_data.last_move_at_time = server_now_secs;

    if net_config.disable_timestamp_verification {
        return true;
    }

    if server_data.server_time_stamp <= 0.0 {
        server_data.server_time_stamp = server_now_secs;
        return true;
    }

    let server_delta = (server_now_secs - server_data.server_time_stamp).max(0.0);
    let client_delta = (timestamp - server_data.current_client_timestamp) as f64;
    let time_diff = client_delta - server_delta;

    // Exact drift decay (`0x024d953e..0x024d9573`):
    // decay = (server_delta / max(|time_diff|, 0.01)) * 0.01 * resolution_rate
    let denom = time_diff.abs().max(TIMESTAMP_MIN_DRIFT_DENOM);
    let drift_decay = (server_delta / denom)
        * TIMESTAMP_MIN_DRIFT_DENOM
        * net_config.time_discrepancy_resolution_rate;

    // Burst-spike detection (`0x1424d9180` lines 19859-19879):
    // server stall > 2.0 s sets `bBurstSpikeDetected` for 0.25 s.
    if server_delta > TIMESTAMP_BURST_SPIKE_THRESHOLD {
        server_data.burst_spike_detected = true;
        server_data.burst_spike_delay = TIMESTAMP_BURST_SPIKE_DELAY;
    } else if server_data.burst_spike_detected {
        server_data.burst_spike_delay -= server_delta;
        if server_data.burst_spike_delay < 0.0 {
            server_data.burst_spike_detected = false;
        }
    }

    // Spike detection (`0x1424d9573..0x1424d95b3`).
    if server_delta > TIMESTAMP_SPIKE_THRESHOLD {
        server_data.spike_detected = true;
        server_data.spike_margin = server_delta;
    } else if server_data.spike_detected {
        server_data.spike_margin -= server_delta;
        if server_data.spike_margin < TIMESTAMP_SPIKE_THRESHOLD {
            server_data.spike_detected = false;
        }
    }

    // Speedhack recovery (`0x024d95b3..0x024d95df`).
    if server_data.speed_hack_detected {
        server_data.time_margin -= server_delta;
        if server_data.time_margin >= TIMESTAMP_SPEEDHACK_CLEAR {
            server_data.current_client_timestamp = timestamp;
            server_data.server_time_stamp = server_now_secs;
            return false;
        }
        server_data.speed_hack_detected = false;
    }

    // Clamp updated TimeMargin (`0x024d95df..0x024d9631`).
    let min_margin = if server_data.spike_detected {
        -server_data.spike_margin
    } else {
        TIMESTAMP_MIN_MARGIN
    };
    let next_margin = (server_data.time_margin + time_diff - drift_decay)
        .clamp(min_margin, TIMESTAMP_MAX_MARGIN);
    server_data.time_margin = next_margin;

    if next_margin >= TIMESTAMP_SPEEDHACK_TRIGGER {
        server_data.speed_hack_detected = true;
        server_data.current_client_timestamp = timestamp;
        server_data.server_time_stamp = server_now_secs;
        return false;
    }

    true
}

/// Exact UE 4.5 `AGameNetworkManager::WithinUpdateDelayBounds` (`0x1425432a0`).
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

impl CharacterMovement {
    /// Builds a `ClientAdjustPosition` or `ClientVeryShortAdjustPosition` from current server state.
    fn build_correction(
        &self,
        timestamp: f32,
        net_config: &NetworkConfig,
        include_rotation: bool,
        world: &impl CollisionQuery,
    ) -> ClientAdjustment {
        let server_mode = self.movement_mode.pack_network(self.custom_movement_mode);
        let (loc_to_send, vel_to_send, base_is_relative) =
            self.encode_client_loc_and_vel(include_rotation, world);

        if !include_rotation
            && self.velocity.size_squared() <= net_config.max_near_zero_velocity_squared
        {
            ClientAdjustment::VeryShortAdjustPosition {
                timestamp,
                new_loc: loc_to_send,
                new_base: self.movement_base,
                base_is_relative,
                server_movement_mode: server_mode,
            }
        } else {
            ClientAdjustment::AdjustPosition {
                timestamp,
                new_loc: loc_to_send,
                new_vel: vel_to_send,
                new_rotation: include_rotation.then_some(self.rotation),
                new_base: self.movement_base,
                base_is_relative,
                server_movement_mode: server_mode,
            }
        }
    }

    /// Encodes world location (and velocity for players) into dynamic-base relative coordinates
    /// matching `ServerMoveHandleClientError` (`0x1424d9e20` lines 22277-22284):
    /// base-relative location is stored from the capsule bottom (`location.z - half_height`).
    fn encode_client_loc_and_vel(
        &self,
        is_dino: bool,
        world: &impl CollisionQuery,
    ) -> (Vec3, Vec3, bool) {
        if let Some(base_id) = self.movement_base
            && let Some(base_tf) = world.base_transform(base_id)
            && base_tf.is_dynamic
        {
            let foot_loc = Vec3::new(
                self.location.x,
                self.location.y,
                self.location.z - self.capsule.half_height,
            );
            let rel_loc = base_tf.rotation.unrotate_vector(foot_loc - base_tf.location);
            let rel_vel = if is_dino {
                self.velocity
            } else {
                base_tf.rotation.unrotate_vector(self.velocity)
            };
            return (rel_loc, rel_vel, true);
        }
        (self.location, self.velocity, false)
    }

    /// Exact UE 4.5 + ARK `UCharacterMovementComponent::ServerMove_Implementation` (`0x1424d9670`).
    pub fn server_move<Q: CollisionQuery>(
        &mut self,
        input: ServerMoveInput,
        server_now_secs: f64,
        world_time_secs: f64,
        server_data: &mut ServerPredictionData,
        net_config: &NetworkConfig,
        world: &Q,
    ) -> ReconcileOutcome {
        // 1. Validate all floats are finite (`0x1424d96b4..0x1424d986a`).
        if !input.timestamp.is_finite()
            || !input.in_accel.is_finite()
            || !input.client_loc.is_finite()
        {
            return ReconcileOutcome::Rejected {
                reason: RejectReason::InvalidInput,
                adjustment: None,
            };
        }

        // 2. Verify monotonic timestamp & reset (`VerifyClientTimeStamp`).
        if !verify_client_timestamp(input.timestamp, server_data, net_config) {
            return ReconcileOutcome::Rejected {
                reason: RejectReason::StaleTimestamp,
                adjustment: None,
            };
        }

        // 3. Anti-speedhack, spike margin & burst-spike detection (`ProcessClientTimeStamp`).
        if !process_client_timestamp(input.timestamp, server_now_secs, server_data, net_config) {
            let adj = self.build_correction(input.timestamp, net_config, false, world);
            server_data.pending_adjustment = Some(adj);
            return ReconcileOutcome::Rejected {
                reason: RejectReason::SpeedHackOrRewind,
                adjustment: Some(adj),
            };
        }

        // 4. Compute bounded server delta time (`0x1424d9a67..0x1424d9a83`).
        let max_dt = server_data.max_response_time.min(net_config.max_response_time);
        let delta_time = (input.timestamp - server_data.current_client_timestamp)
            .clamp(0.0, max_dt);
        server_data.current_client_timestamp = input.timestamp;
        server_data.server_time_stamp = server_now_secs;

        // 5. Convert dynamic-base relative InAccel & ControlRotation to world space (`0x1424d9670` lines 23370, 23407-23419).
        let mut world_accel = input.in_accel;
        let mut control_rot = Rotator::from_packed_view(input.view);
        control_rot.roll = (input.client_roll as f32) * (360.0 / 256.0);
        if let Some(base_id) = input.client_movement_base
            && let Some(base_tf) = world.base_transform(base_id)
            && base_tf.is_dynamic
        {
            world_accel = base_tf.rotation.rotate_vector(world_accel);
            let base_rot = base_tf.rotation.to_rotator();
            control_rot.pitch += base_rot.pitch;
            control_rot.yaw += base_rot.yaw;
        }

        // Burst-spike guard (`0x1424d9670` line 23423): skip MoveAutonomous & error handling.
        if server_data.burst_spike_detected {
            return ReconcileOutcome::SimulatedNoCheck { delta_time };
        }

        // Skip MoveAutonomous when delta_time <= 0.0 (`0x1424d9670` line 23425), still checking client error.
        let quantized_accel = world_accel.net_quantize_100();
        if delta_time > 0.0 {
            self.move_autonomous(
                input.timestamp,
                delta_time,
                MovementInput {
                    acceleration: quantized_accel,
                    control_rotation: control_rot,
                    compressed_flags: input.compressed_flags,
                },
                world,
            );
        }

        // 6. Compare resulting server position/mode against client prediction.
        self.server_move_handle_client_error_internal(
            input.timestamp,
            delta_time,
            quantized_accel,
            input.client_loc.net_quantize_100(),
            input.client_movement_base,
            input.client_movement_mode,
            None,
            false,
            world_time_secs,
            server_data,
            net_config,
            world,
        )
    }

    /// Exact UE 4.5 + ARK `ServerMoveDual_Implementation` (`0x1424d8e30`): replays missed old move
    /// with `(1,2,3)` sentinel (forwarding `client_roll`, `client_movement_base`, `client_movement_mode`)
    /// followed by current move.
    pub fn server_move_dual<Q: CollisionQuery>(
        &mut self,
        dual: ServerMoveDualInput,
        server_now_secs: f64,
        world_time_secs: f64,
        server_data: &mut ServerPredictionData,
        net_config: &NetworkConfig,
        world: &Q,
    ) -> ReconcileOutcome {
        let old_move = dual.pending_move();
        let _ = self.server_move(
            old_move,
            server_now_secs,
            world_time_secs,
            server_data,
            net_config,
            world,
        );
        self.server_move(
            dual.current,
            server_now_secs,
            world_time_secs,
            server_data,
            net_config,
            world,
        )
    }

    /// Exact UE 4.5 `ServerMoveOld_Implementation` (`0x1424d7410`): replays a dropped older move
    /// without client position error checking.
    pub fn server_move_old<Q: CollisionQuery>(
        &mut self,
        old: ServerMoveOldInput,
        server_now_secs: f64,
        world_time_secs: f64,
        server_data: &mut ServerPredictionData,
        net_config: &NetworkConfig,
        world: &Q,
    ) -> ReconcileOutcome {
        let move_in = old.into_move(self.rotation.to_packed_view());
        self.server_move(
            move_in,
            server_now_secs,
            world_time_secs,
            server_data,
            net_config,
            world,
        )
    }

    /// Exact ARK `ServerMoveWithRotation` / `ServerMoveHandleClientErrorForDinos` (`0x1424d86f0`)
    /// used when a player rides a dino.
    #[allow(clippy::too_many_arguments)]
    pub fn server_move_dino<Q: CollisionQuery>(
        &mut self,
        input: ServerMoveInput,
        client_rotation: Rotator,
        server_now_secs: f64,
        world_time_secs: f64,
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
        if !process_client_timestamp(input.timestamp, server_now_secs, server_data, net_config) {
            let adj = self.build_correction(input.timestamp, net_config, true, world);
            server_data.pending_adjustment = Some(adj);
            return ReconcileOutcome::Rejected {
                reason: RejectReason::SpeedHackOrRewind,
                adjustment: Some(adj),
            };
        }

        let max_dt = server_data.max_response_time.min(net_config.max_response_time);
        let delta_time = (input.timestamp - server_data.current_client_timestamp).clamp(0.0, max_dt);
        server_data.current_client_timestamp = input.timestamp;
        server_data.server_time_stamp = server_now_secs;

        let mut world_accel = input.in_accel;
        if let Some(base_id) = input.client_movement_base
            && let Some(base_tf) = world.base_transform(base_id)
            && base_tf.is_dynamic
        {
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

        self.server_move_handle_client_error_internal(
            input.timestamp,
            delta_time,
            quantized_accel,
            input.client_loc.net_quantize_100(),
            input.client_movement_base,
            input.client_movement_mode,
            Some(client_rotation),
            true,
            world_time_secs,
            server_data,
            net_config,
            world,
        )
    }

    /// Exact UE 4.5 + ARK `ServerMoveHandleClientError` (`0x1424d9e20`) and
    /// `ServerMoveHandleClientErrorForDinos` (`0x1424d86f0`).
    #[allow(clippy::too_many_arguments)]
    pub fn server_move_handle_client_error<Q: CollisionQuery>(
        &mut self,
        client_timestamp: f32,
        delta_time: f32,
        client_loc_in: Vec3,
        client_movement_base: Option<BaseId>,
        client_movement_mode: u8,
        client_rotation: Option<Rotator>,
        is_dino: bool,
        world_time_secs: f64,
        server_data: &mut ServerPredictionData,
        net_config: &NetworkConfig,
        world: &Q,
    ) -> ReconcileOutcome {
        self.server_move_handle_client_error_internal(
            client_timestamp,
            delta_time,
            self.acceleration,
            client_loc_in,
            client_movement_base,
            client_movement_mode,
            client_rotation,
            is_dino,
            world_time_secs,
            server_data,
            net_config,
            world,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn server_move_handle_client_error_internal<Q: CollisionQuery>(
        &mut self,
        client_timestamp: f32,
        delta_time: f32,
        in_accel: Vec3,
        client_loc_in: Vec3,
        client_movement_base: Option<BaseId>,
        client_movement_mode: u8,
        client_rotation: Option<Rotator>,
        is_dino: bool,
        world_time_secs: f64,
        server_data: &mut ServerPredictionData,
        net_config: &NetworkConfig,
        world: &Q,
    ) -> ReconcileOutcome {
        // Sentinel `(1.0, 2.0, 3.0)` skips client error checking (`0x1424d9e50..0x1424d9e76`).
        if client_loc_in == SKIP_CLIENT_ERROR_CHECK_LOC {
            return ReconcileOutcome::SimulatedNoCheck { delta_time };
        }

        // ASE ServerMoveHandleClientError (0x1424d9e20) bypasses the delay
        // in the correction's own world tick. Another checked move can
        // still replace the pending response before SendClientAdjustment.
        if world_time_secs != server_data.last_update_time
            && within_update_delay_bounds(world_time_secs, server_data.last_update_time, net_config)
        {
            return ReconcileOutcome::SimulatedNoCheck { delta_time };
        }

        // Convert client location from dynamic base space to world space (`0x1424d9e20` lines 22115-22181):
        // base-relative ClientLoc is stored from the capsule bottom, so add `capsule.half_height` to Z.
        let mut client_loc = client_loc_in;
        let mut client_on_dynamic_base = false;
        if let Some(base_id) = client_movement_base
            && let Some(base_tf) = world.base_transform(base_id)
            && base_tf.is_dynamic
        {
            client_on_dynamic_base = true;
            let world_foot =
                base_tf.location + base_tf.rotation.rotate_vector(client_loc_in);
            client_loc = Vec3::new(
                world_foot.x,
                world_foot.y,
                world_foot.z + self.capsule.half_height,
            );
        }

        let mut loc_diff = self.location - client_loc;
        let server_mode = self.movement_mode.pack_network(self.custom_movement_mode);

        if net_config.replicate_relative_to_attached_parent && !is_dino {
            loc_diff.x = 0.0;
            loc_diff.y = 0.0;
        }

        let error_sq = loc_diff.size_squared();

        let (tolerance_sq, rot_exceeded, mode_mismatch) = if is_dino {
            // `ServerMoveHandleClientErrorForDinos` (`0x1424d86f0` lines 22490-22502, 22548):
            // - uses incoming `in_accel` (not post-movement acceleration) for moving vs stopped tolerance
            // - checks YAW ONLY against 15 deg tolerance (not pitch/roll)
            let is_moving_or_flying =
                self.movement_mode == MovementMode::Flying || !in_accel.is_zero();
            let tol = if is_moving_or_flying {
                net_config.dino_position_error_tolerance_moving_flying
            } else {
                net_config.dino_position_error_tolerance_stopped
            };
            let rot_bad = client_rotation.is_some_and(|cr| {
                self.rotation.yaw_angular_diff_degrees(cr)
                    > net_config.dino_rotation_error_tolerance_degrees
            });
            let mode_bad = net_config.server_correct_for_movement_mode_changes
                && server_mode != client_movement_mode;
            (tol, rot_bad, mode_bad)
        } else {
            // `ServerMoveHandleClientError` (`0x1424da231..0x1424da34f`).
            let tol = if net_config.player_position_error_tolerance_override > 0.0 {
                net_config.player_position_error_tolerance_override
            } else if net_config.replicate_relative_to_attached_parent {
                net_config.attached_parent_error_squared
            } else if client_on_dynamic_base {
                net_config.dynamic_base_error_squared
            } else {
                net_config.max_position_error_squared
            };
            let mode_bad = server_mode != client_movement_mode;
            (tol, false, mode_bad)
        };

        if error_sq > tolerance_sq || rot_exceeded || mode_mismatch {
            let adj = self.build_correction(client_timestamp, net_config, is_dino, world);
            server_data.pending_adjustment = Some(adj);
            server_data.last_update_time = world_time_secs;
            ReconcileOutcome::Corrected {
                delta_time,
                error_squared: error_sq,
                tolerance_squared: tolerance_sq,
                mode_mismatch,
                adjustment: adj,
            }
        } else {
            // Within tolerance: optionally accept client authoritative position (`0x1424da34f..0x1424da3ca`).
            if net_config.client_authoritative_position
                && (!loc_diff.is_zero() || (is_dino && server_mode != client_movement_mode))
            {
                self.location = client_loc;
                let (cmode, ccustom) = MovementMode::unpack_network(client_movement_mode);
                self.set_movement_mode(cmode, ccustom, world);
            }
            let adj = ClientAdjustment::AckGoodMove { timestamp: client_timestamp };
            server_data.pending_adjustment = Some(adj);
            ReconcileOutcome::Accepted {
                delta_time,
                error_squared: error_sq,
                adjustment: adj,
            }
        }
    }
}
