//! Standalone bit-identical UE 4.5 / ARK: Survival Evolved character movement (`ark-movement`).
//!
//! Module 6 of the native Rust ASE server: implements `UCharacterMovementComponent` and
//! `UShooterCharacterMovement` physics, floor queries, wall sliding, step-up, swimming/flying,
//! wild dino nav-walking, `BadFloorPenetrationCount` tracking, and `ServerMove` client-prediction
//! reconciliation with zero engine dependencies.
//!
//! All constants, thresholds, and `f32` operation orders are verified directly against
//! `ShooterGameServer.pdb`.

pub mod collision;
pub mod component;
pub mod config;
pub mod floor;
pub mod math;
pub mod modes;
pub mod server_move;
pub mod slide;
pub mod types;
pub mod velocity;

pub use collision::{AnalyticalWorld, CollisionQuery, Primitive, WaterRegion};
pub use component::CharacterMovement;
pub use config::{
    BAD_FLOOR_PENETRATION_LIMIT, MovementConfig, NetworkConfig, PrimalSpeedModifiers,
    StatusSpeedParams,
};
pub use math::{
    AVG_FLOOR_DIST, BRAKE_TO_STOP_VELOCITY, BRAKE_TO_STOP_VELOCITY_SQ, BRAKING_FRICTION_FACTOR,
    BRAKING_SUBSTEP_TIME, KINDA_SMALL_NUMBER, MAX_FLOOR_DIST, MIN_FLOOR_DIST, MIN_PERCH_RADIUS,
    MIN_TICK_TIME, ONE_MINUS_KINDA_SMALL, Quat, Rotator, SMALL_NUMBER, SWEEP_EDGE_REJECT_DISTANCE,
    VERTICAL_SLOPE_NORMAL_Z, Vec3,
};
pub use server_move::{
    ClientAdjustment, ReconcileOutcome, RejectReason, SKIP_CLIENT_ERROR_CHECK_LOC,
    ServerMoveContext, ServerMoveDualInput, ServerMoveInput, ServerMoveOldInput,
    ServerPredictionData, verify_client_timestamp, within_update_delay_bounds,
};
pub use types::{
    BaseId, BaseTransform, BoneName, CUSTOM_MOVE_CLIMBING, CUSTOM_MOVE_LADDER, CapsuleShape,
    CompressedFlags, FindFloorResult, HitActorKind, HitResult, MovementEvent, MovementInput,
    MovementMode, StepDownResult, WalkableSlopeBehavior, WaterVolumeInfo,
};
