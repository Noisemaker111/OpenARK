//! UE 4.5 / ARK `ServerMove` client-prediction reconciliation.
//!
//! Verified against `ShooterGameServer.exe`:
//! - `ProcessClientTimeStamp` (`0x24d9180`..`0x24d966c`): duplicate timestamp detection, spike margin,
//!   burst spike delay, and speed-hack time margin `[min_margin, 2.25]` with trigger at `>= 2.0`.
//! - `MoveAutonomous` (`0x24da920`)
//! - `ServerMoveHandleClientError` (`0x24d9e20`..`0x24da57d`): `(1, 2, 3)` sentinel, squared error
//!   thresholds `9.0` (standard), `25.0` (dynamic base), `300.0` (attached parent, Z-only), custom
//!   override, packed movement mode comparison, and `ClientAckGoodMove` vs `ClientAdjustPosition`.
//! - `ServerMoveHandleClientErrorForDinos` (`0x24d86f0`..`0x24d8e20`): stopped (`3600.0`) vs
//!   moving/flying (`122500.0`) tolerances, `15.0` deg yaw error check, and optional mode check.

use crate::collision::CollisionQuery;
use crate::math::{
    DINO_YAW_ERROR_TOLERANCE_DEG, MAX_CLIENT_UPDATE_INTERVAL, MAX_NEAR_ZERO_VELOCITY_SQUARED,
    MAX_POSITION_ERROR_SQUARED, MAX_POSITION_ERROR_SQUARED_ATTACHED_PARENT,
    MAX_POSITION_ERROR_SQUARED_DYNAMIC_BASE, MIN_TICK_TIME, Rotator,
    UNVERIFIED_CLIENT_LOC_SENTINEL, Vec3,
};
use crate::modes::perform_movement;
use crate::state::{MovementInput, MovementParams, MovementState};

/// Server-side network prediction tracking matching `FNetworkPredictionData_Server_Character` (`0x4a8`, 136 bytes).
#[derive(Clone, Debug, PartialEq)]
pub struct ServerPredictionData {
    pub current_client_timestamp: f32,
    pub last_timestamp: f32,
    pub last_move_at_time: f64,
    pub last_update_time: f64,
    pub server_time_stamp_last_server_move: f64,
    pub max_response_time: f32,
    pub time_margin: f64,
    pub spike_margin: f64,
    pub speed_hack_detected: bool,
    pub spike_detected: bool,
    pub has_processed_any: bool,
    pub burst_spike_detected: bool,
    pub burst_spike_delay: f32,
    pub pending_adjustment: ClientAdjustment,
}

impl Default for ServerPredictionData {
    fn default() -> Self {
        Self {
            current_client_timestamp: 0.0,
            last_timestamp: -1.0,
            last_move_at_time: -1.0,
            last_update_time: -1000.0,
            server_time_stamp_last_server_move: 0.0,
            max_response_time: 0.125,
            time_margin: 0.0,
            spike_margin: 0.0,
            speed_hack_detected: false,
            spike_detected: false,
            has_processed_any: false,
            burst_spike_detected: false,
            burst_spike_delay: 0.0,
            pending_adjustment: ClientAdjustment::default(),
        }
    }
}

/// Pending client correction matching UE4 `FClientAdjustment` (`+0x10`, 72 bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ClientAdjustment {
    pub timestamp: f32,
    pub delta_time: f32,
    pub new_loc: Vec3,
    pub new_vel: Vec3,
    pub new_rot: Rotator,
    pub new_base_id: u64,
    pub ack_good_move: bool,
    pub base_relative_position: bool,
    pub movement_mode: u8,
}

/// RPC payload received from a client `ServerMove` / `ServerMoveWithRotation`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ServerMovePacket {
    pub timestamp: f32,
    /// Client's quantized input acceleration (`FVector_NetQuantize100`).
    pub in_accel: Vec3,
    /// Client's predicted post-move location (`FVector_NetQuantize100`), or `(1, 2, 3)` sentinel.
    pub client_loc: Vec3,
    pub compressed_move_flags: u8,
    pub client_movement_mode: u8,
    pub client_base_id: u64,
    pub client_base_is_dynamic: bool,
    pub client_rotation: Option<Rotator>,
}

/// Result of processing a `ServerMove` packet.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ReconcileOutcome {
    /// Timestamp was rejected (duplicate/out-of-order/speed-hack); correction queued.
    RejectedTimestamp(ClientAdjustment),
    /// Packet accepted and client prediction matched within tolerance (`ClientAckGoodMove`).
    AckGoodMove { timestamp: f32, error_sq: f32 },
    /// Client drifted outside tolerance (`ClientAdjustPosition`).
    AdjustPosition { adjustment: ClientAdjustment, error_sq: f32 },
    /// Client drifted with near-zero velocity (`ClientVeryShortAdjustPosition`).
    VeryShortAdjustPosition { adjustment: ClientAdjustment, error_sq: f32 },
    /// Sentinel `(1, 2, 3)` or throttled by `WithinUpdateDelayBounds`; move executed without ack/correction.
    NoCorrectionSent,
}

/// `UCharacterMovementComponent::ProcessClientTimeStamp` (`0x24d9180`..`0x24d966c`).
///
/// Validates monotonically increasing timestamps and tracks ARK's speed-hack time margin.
/// Returns `true` if the move should execute, `false` if rejected (with `pending_adjustment`
/// populated to readjust the client to the server's current state).
pub fn process_client_timestamp(
    state: &MovementState,
    params: &MovementParams,
    pred: &mut ServerPredictionData,
    timestamp: f32,
    server_now: f64,
    time_dilation: f32,
) -> bool {
    if !pred.has_processed_any {
        pred.has_processed_any = true;
        pred.last_timestamp = timestamp;
        pred.last_move_at_time = server_now;
        pred.server_time_stamp_last_server_move = server_now;
        return true;
    }

    // Duplicate / backwards timestamp check (`0x24d91f4`..`0x24d929e`):
    // if `LastMoveAtTime != 0 && LastMoveAtTime + 10.0 > Now && TimeStamp <= LastTimeStamp
    //     && |LastTimeStamp - TimeStamp| < 200.0` -> speed hack / replay rejection.
    if pred.last_move_at_time != 0.0
        && pred.last_move_at_time + 10.0 > server_now
        && timestamp <= pred.last_timestamp
        && (pred.last_timestamp - timestamp).abs() < 200.0_f32
    {
        pred.speed_hack_detected = true;
        pred.current_client_timestamp = timestamp;
        pred.server_time_stamp_last_server_move = server_now;
        readjust_client_to_current(state, pred, timestamp);
        return false;
    }

    pred.last_timestamp = timestamp;
    pred.last_move_at_time = server_now;

    let delta_server_time = if !params.disable_timestamp_verification
        && pred.server_time_stamp_last_server_move <= 0.0
    {
        pred.server_time_stamp_last_server_move = server_now;
        0.0
    } else {
        let dt = (server_now - pred.server_time_stamp_last_server_move).max(0.0);
        if dt > 2.0 {
            pred.burst_spike_detected = true;
            pred.burst_spike_delay = 0.25_f32;
        }
        dt
    };

    if pred.burst_spike_detected && delta_server_time <= 2.0 {
        pred.burst_spike_delay = (f64::from(pred.burst_spike_delay) - delta_server_time) as f32;
        if pred.burst_spike_delay < 0.0_f32 {
            pred.burst_spike_detected = false;
        }
    }

    if params.disable_timestamp_verification {
        pred.server_time_stamp_last_server_move = server_now;
        return true;
    }

    // ARK speed-hack margin integration (`0x24d952b`..`0x24d9631`).
    let delta_client_time = f64::from(timestamp - pred.current_client_timestamp);
    let delta_diff = delta_client_time - delta_server_time;
    let abs_diff = delta_diff.abs().max(0.01);
    let decay = (delta_server_time / abs_diff) * 0.01 * f64::from(time_dilation);

    if delta_server_time > 1.25 {
        pred.spike_detected = true;
        pred.spike_margin = delta_server_time;
    } else if pred.spike_detected {
        pred.spike_margin -= delta_server_time;
        if pred.spike_margin < 1.25 {
            pred.spike_detected = false;
        }
    }

    if pred.speed_hack_detected {
        pred.time_margin -= delta_server_time;
        if pred.time_margin >= 1.0 {
            pred.current_client_timestamp = timestamp;
            pred.server_time_stamp_last_server_move = server_now;
            readjust_client_to_current(state, pred, timestamp);
            return false;
        }
        pred.speed_hack_detected = false;
    }

    let min_margin = if pred.spike_detected {
        -pred.spike_margin
    } else {
        -1.25
    };
    pred.time_margin = (pred.time_margin + delta_diff - decay).clamp(min_margin, 2.25);

    if pred.time_margin >= 2.0 {
        pred.speed_hack_detected = true;
        pred.current_client_timestamp = timestamp;
        pred.server_time_stamp_last_server_move = server_now;
        readjust_client_to_current(state, pred, timestamp);
        return false;
    }

    pred.server_time_stamp_last_server_move = server_now;
    true
}

/// Computes `DeltaTime` for a `ServerMove` packet (`GetServerMoveDeltaTime`, clamped by `MaxResponseTime`).
#[inline]
pub fn compute_server_move_delta_time(
    timestamp: f32,
    pred: &ServerPredictionData,
    params: &MovementParams,
) -> f32 {
    if pred.current_client_timestamp <= 0.0_f32 {
        return 0.0_f32;
    }
    let raw = timestamp - pred.current_client_timestamp;
    if raw < 0.0_f32 {
        // Timestamp wrapped after `MinTimeBetweenTimeStampResets` (240 s).
        if (pred.current_client_timestamp - timestamp) >= params.min_time_between_timestamp_resets {
            return timestamp.min(pred.max_response_time);
        }
        return 0.0_f32;
    }
    raw.min(pred.max_response_time)
}

fn readjust_client_to_current(
    state: &MovementState,
    pred: &mut ServerPredictionData,
    timestamp: f32,
) {
    pred.pending_adjustment = ClientAdjustment {
        timestamp,
        delta_time: 0.0,
        new_loc: state.location,
        new_vel: state.velocity,
        new_rot: state.rotation,
        new_base_id: state.movement_base_id,
        ack_good_move: false,
        base_relative_position: state.based_on_dynamic_base,
        movement_mode: state.packed_movement_mode(),
    };
}

/// Executes a player `ServerMove` (`ServerMove_Implementation` `0x24d9670` + `MoveAutonomous`
/// `0x24da920` + `ServerMoveHandleClientError` `0x24d9e20`).
pub fn server_move(
    state: &mut MovementState,
    params: &MovementParams,
    pred: &mut ServerPredictionData,
    packet: &ServerMovePacket,
    server_now: f64,
    world: &dyn CollisionQuery,
) -> ReconcileOutcome {
    if !process_client_timestamp(state, params, pred, packet.timestamp, server_now, 1.0_f32) {
        return ReconcileOutcome::RejectedTimestamp(pred.pending_adjustment);
    }

    let delta_time = compute_server_move_delta_time(packet.timestamp, pred, params);
    pred.current_client_timestamp = packet.timestamp;

    if delta_time >= MIN_TICK_TIME {
        let input = MovementInput {
            acceleration: packet.in_accel,
            compressed_flags: packet.compressed_move_flags,
            requested_velocity: None,
            requested_move_with_max_speed: false,
            rotation: packet.client_rotation,
        };
        perform_movement(state, params, &input, delta_time, world);
    }

    server_move_handle_client_error(state, params, pred, packet, delta_time, server_now)
}

/// Executes a dino-mounted `ServerMoveWithRotation` using `ServerMoveHandleClientErrorForDinos` (`0x24d86f0`).
pub fn server_move_for_dino(
    state: &mut MovementState,
    params: &MovementParams,
    pred: &mut ServerPredictionData,
    packet: &ServerMovePacket,
    server_now: f64,
    world: &dyn CollisionQuery,
) -> ReconcileOutcome {
    if !process_client_timestamp(state, params, pred, packet.timestamp, server_now, 1.0_f32) {
        return ReconcileOutcome::RejectedTimestamp(pred.pending_adjustment);
    }

    let delta_time = compute_server_move_delta_time(packet.timestamp, pred, params);
    pred.current_client_timestamp = packet.timestamp;

    if delta_time >= MIN_TICK_TIME {
        let input = MovementInput {
            acceleration: packet.in_accel,
            compressed_flags: packet.compressed_move_flags,
            requested_velocity: None,
            requested_move_with_max_speed: false,
            rotation: packet.client_rotation,
        };
        perform_movement(state, params, &input, delta_time, world);
    }

    server_move_handle_client_error_for_dinos(state, params, pred, packet, delta_time, server_now)
}

/// `UCharacterMovementComponent::ServerMoveHandleClientError` (`0x24d9e20`..`0x24da57d`).
pub fn server_move_handle_client_error(
    state: &MovementState,
    params: &MovementParams,
    pred: &mut ServerPredictionData,
    packet: &ServerMovePacket,
    delta_time: f32,
    server_now: f64,
) -> ReconcileOutcome {
    // `(1.0, 2.0, 3.0)` sentinel (`0x24d9e35`..`0x24d9e76`): ignore error check.
    if packet.client_loc == UNVERIFIED_CLIENT_LOC_SENTINEL {
        return ReconcileOutcome::NoCorrectionSent;
    }

    let mut loc_diff = state.location - packet.client_loc;
    if params.replicate_relative_to_attached_parent {
        loc_diff.x = 0.0_f32;
        loc_diff.y = 0.0_f32;
    }

    let error_sq = loc_diff.size_squared();
    let max_error_sq = if params.player_client_error_tolerance_override > 0.0_f32 {
        params.player_client_error_tolerance_override
    } else if params.replicate_relative_to_attached_parent {
        MAX_POSITION_ERROR_SQUARED_ATTACHED_PARENT
    } else if packet.client_base_id != 0 && packet.client_base_is_dynamic {
        MAX_POSITION_ERROR_SQUARED_DYNAMIC_BASE
    } else {
        MAX_POSITION_ERROR_SQUARED
    };

    let server_mode = state.packed_movement_mode();
    let needs_correction = error_sq > max_error_sq || server_mode != packet.client_movement_mode;

    if !needs_correction {
        pred.pending_adjustment.timestamp = packet.timestamp;
        pred.pending_adjustment.ack_good_move = true;
        return ReconcileOutcome::AckGoodMove {
            timestamp: packet.timestamp,
            error_sq,
        };
    }

    // Throttle adjustments within `MAXCLIENTUPDATEINTERVAL` (0.25 s) unless mode changed.
    if server_mode == packet.client_movement_mode
        && (server_now - pred.last_update_time) < f64::from(MAX_CLIENT_UPDATE_INTERVAL)
        && error_sq <= max_error_sq * 4.0_f32
    {
        return ReconcileOutcome::NoCorrectionSent;
    }

    let adj = ClientAdjustment {
        timestamp: packet.timestamp,
        delta_time,
        new_loc: state.location,
        new_vel: state.velocity,
        new_rot: state.rotation,
        new_base_id: state.movement_base_id,
        ack_good_move: false,
        base_relative_position: state.based_on_dynamic_base,
        movement_mode: server_mode,
    };
    pred.pending_adjustment = adj;
    pred.last_update_time = server_now;

    if state.velocity.size_squared() <= MAX_NEAR_ZERO_VELOCITY_SQUARED {
        ReconcileOutcome::VeryShortAdjustPosition { adjustment: adj, error_sq }
    } else {
        ReconcileOutcome::AdjustPosition { adjustment: adj, error_sq }
    }
}

/// `UCharacterMovementComponent::ServerMoveHandleClientErrorForDinos` (`0x24d86f0`..`0x24d8e20`).
pub fn server_move_handle_client_error_for_dinos(
    state: &MovementState,
    params: &MovementParams,
    pred: &mut ServerPredictionData,
    packet: &ServerMovePacket,
    delta_time: f32,
    server_now: f64,
) -> ReconcileOutcome {
    if packet.client_loc == UNVERIFIED_CLIENT_LOC_SENTINEL {
        return ReconcileOutcome::NoCorrectionSent;
    }

    let loc_diff = state.location - packet.client_loc;
    let error_sq = loc_diff.size_squared();

    // `0x24d8b6a`..`0x24d8ba0`: stopped ground dino -> `3600.0`, moving or flying -> `122500.0`.
    let max_error_sq = if !state.is_flying_or_controlled_falling() && packet.in_accel.is_zero() {
        params.dino_client_error_tolerance_stopped
    } else {
        params.dino_client_error_tolerance_moving_flying
    };

    let yaw_diff = match packet.client_rotation {
        Some(rot) => Rotator::dino_yaw_diff_deg(rot.yaw, state.rotation.yaw),
        None => 0.0_f32,
    };

    let server_mode = state.packed_movement_mode();
    let mode_mismatch =
        params.server_correct_for_movement_mode_changes && server_mode != packet.client_movement_mode;

    if error_sq <= max_error_sq && yaw_diff <= DINO_YAW_ERROR_TOLERANCE_DEG && !mode_mismatch {
        pred.pending_adjustment.timestamp = packet.timestamp;
        pred.pending_adjustment.ack_good_move = true;
        return ReconcileOutcome::AckGoodMove {
            timestamp: packet.timestamp,
            error_sq,
        };
    }

    let adj = ClientAdjustment {
        timestamp: packet.timestamp,
        delta_time,
        new_loc: state.location,
        new_vel: state.velocity,
        new_rot: state.rotation,
        new_base_id: state.movement_base_id,
        ack_good_move: false,
        base_relative_position: state.based_on_dynamic_base,
        movement_mode: server_mode,
    };
    pred.pending_adjustment = adj;
    pred.last_update_time = server_now;
    ReconcileOutcome::AdjustPosition { adjustment: adj, error_sq }
}
