//! The ridden dino's `GetMaxSpeedModifier`: the factor `UShooterCharacterMovement::GetMaxSpeed`
//! (`0x140bb84e0`) multiplies the mode's base speed by, through the owner's vtable slot
//! `+0x13e8` (`APrimalDinoCharacter::GetMaxSpeedModifier`). Stock evaluates it on every
//! `GetMaxSpeed` call; `IsRunning` inside it reads the component's live velocity, rotation
//! and mode, so [`RiddenDinoSpeed::hook`] hands it to the component as
//! [`MaxSpeedModifier`] instead of caching one number per move.

use std::arch::x86_64::{_mm_cvtss_f32, _mm_cvttss_si32, _mm_rsqrt_ss, _mm_set_ss};
use std::sync::Arc;

use ark_movement::component::{CharacterMovement, MaxSpeedModifier};
use ark_movement::math::{Rotator, Vec3};
use ark_movement::types::MovementMode;

use crate::pawn_movement::DinoRiderDefaults;

/// `FWindowsPlatformMath::InvSqrt` as stock inlines it: `rsqrtss`, then one Newton-Raphson
/// step `0.5 * (y0 * (3 - (x * y0) * y0))`. `rsqrtss` is the host CPU's instruction, as it is
/// for the stock server.
pub fn inv_sqrt(x: f32) -> f32 {
    // SAFETY: SSE is part of the x86_64 baseline.
    let y0 = unsafe { _mm_cvtss_f32(_mm_rsqrt_ss(_mm_set_ss(x))) };
    let refined = y0 * (3.0 - (x * y0) * y0);
    0.5 * refined
}

/// `cvttss2si`: the truncating float-to-int conversion stock's `(int)` cast compiles to.
fn truncate_to_int(x: f32) -> i32 {
    // SAFETY: SSE is part of the x86_64 baseline.
    unsafe { _mm_cvttss_si32(_mm_set_ss(x)) }
}

/// The `FMath::SinCos` range reduction `FRotator::Vector` (`0x141ef36f0`) inlines for one
/// angle in degrees: the angle in `[-PI/2, PI/2]` and the cosine's sign.
fn sin_cos_reduce(degrees: f32) -> (f32, f32) {
    let radians = degrees * 0.017453292;
    let quotient = if radians < 0.0 { radians * 0.15915494 - 0.5 } else { radians * 0.15915494 + 0.5 };
    let mut y = radians - truncate_to_int(quotient) as f32 * 6.2831855;
    let sign;
    if y <= 1.5707964 {
        if -1.5707964 <= y {
            sign = 1.0;
        } else {
            sign = -1.0;
            y = -std::f32::consts::PI - y;
        }
    } else {
        sign = -1.0;
        y = std::f32::consts::PI - y;
    }
    (y, sign)
}

/// The `FMath::SinCos` cosine polynomial `FRotator::Vector` (`0x141ef36f0`) inlines.
fn cos_poly(y2: f32) -> f32 {
    ((((2.4760495e-05 - y2 * 2.6051615e-07) * y2 - 0.0013888378) * y2 + 0.041666638) * y2 - 0.5) * y2 + 1.0
}

/// The `FMath::SinCos` sine polynomial `FRotator::Vector` (`0x141ef36f0`) inlines.
fn sin_poly(y2: f32) -> f32 {
    ((((2.7525562e-06 - y2 * 2.3889859e-08) * y2 - 0.00019840874) * y2 + 0.008333331) * y2 - 0.16666667) * y2 + 1.0
}

/// Exact `FRotator::Vector` (`0x141ef36f0`).
pub fn rotator_vector(rotator: Rotator) -> Vec3 {
    let (pitch, pitch_sign) = sin_cos_reduce(rotator.pitch);
    let pitch2 = pitch * pitch;
    let cos_pitch = cos_poly(pitch2) * pitch_sign;
    let (yaw, yaw_sign) = sin_cos_reduce(rotator.yaw);
    let yaw2 = yaw * yaw;
    Vec3::new(
        cos_poly(yaw2) * yaw_sign * cos_pitch,
        sin_poly(yaw2) * yaw * cos_pitch,
        sin_poly(pitch2) * pitch,
    )
}

/// The `UPrimalCharacterStatusComponent` values the speed functions read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DinoStatusSpeed {
    /// `GetMovementSpeedModifier()` (vtable `+0x428`) outside water.
    pub speed_modifier: f32,
    /// `GetMovementSpeedModifier()` while swimming.
    pub swimming_speed_modifier: f32,
    /// `IsInStatusState(Encumbered / Winded / Injured)`.
    pub encumbered: bool,
    pub winded: bool,
    pub injured: bool,
    /// `AdditionalStatusValues[9]`.
    pub additional_speed: f32,
}

/// Everything besides the class default object and the component that `IsRunning`,
/// `GetRunningSpeedModifier` and `GetMaxSpeedModifier` read on a dino.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DinoSpeedState {
    /// `IsSimulated()`; the server's dino is the authority.
    pub is_simulated: bool,
    /// `bRemoteRunning` (`+0x8a5` bit 0), what `IsRunning` returns when simulated.
    pub remote_running: bool,
    /// `bWantsToRun` (`+0x8a4` bit 1), set by `ServerSetRunning`.
    pub wants_to_run: bool,
    pub is_dragging_character: bool,
    /// `AActor::TargetingTeam` (`+0x218`); `>= 50000` is a tamed team.
    pub targeting_team: i32,
    pub has_rider: bool,
    /// `Rider` weak pointer valid.
    pub rider_valid: bool,
    pub is_baby: bool,
    pub baby_age: f32,
    pub is_female: bool,
    pub is_flying: bool,
    pub is_dead: bool,
    pub is_sleeping: bool,
    pub is_immobilized: bool,
    pub is_charging: bool,
    /// `AActor::Role == ROLE_SimulatedProxy` (`+0x130 == 1`).
    pub role_is_simulated_proxy: bool,
    /// `GetAttachedExplosive() != nullptr` (vtable `+0x1640`).
    pub has_attached_explosive: bool,
    pub wild_random_scale: f32,
    /// `MyCharacterStatusComponent`, `None` when the dino has none.
    pub status: Option<DinoStatusSpeed>,
    /// `Controller->GetDesiredRotation()` (vtable `+0xab8`); absent while the controller's
    /// desired rotation is not modeled.
    pub controller_desired_rotation: Option<Rotator>,
    /// Any `APrimalBuff::PreventRunning` among `Buffs`.
    pub buff_prevents_running: bool,
    /// `BP_GetCustomModifier_MaxSpeed()`, read when `bUseBP_CustomModifier_MaxSpeed` is set.
    pub bp_custom_max_speed_modifier: f32,
    /// `LastTempDampenMovementInputAccelerationFrame` (`+0x2130`).
    pub last_temp_dampen_frame: i32,
    /// `Controller != nullptr` (`+0x4b0`).
    pub has_controller: bool,
    /// `Controller`'s vtable `+0x8a0` result.
    pub controller_dampen_check: bool,
    /// `GetWorld()->FrameCounter` (`+0x2c0`).
    pub frame_counter: i32,
}

/// Exact `APrimalCharacter::IsRunning` (`0x1404de580`). Stock also stores the result in
/// `bRemoteRunning`; no Rust state replicates it.
pub fn is_running(cdo: &DinoRiderDefaults, s: &DinoSpeedState, mode: MovementMode, velocity: Vec3, rotation: Rotator) -> bool {
    if s.is_simulated {
        return s.remote_running;
    }
    let mut running = eligible_to_run(cdo, s, mode, velocity, rotation);
    if running {
        if 0.0 < cdo.running_max_desired_rot_delta {
            match s.controller_desired_rotation {
                Some(desired) => {
                    if (desired.yaw - rotation.yaw).abs() > cdo.running_max_desired_rot_delta {
                        running = false;
                    }
                }
                None => {
                    static REPORTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                    if !REPORTED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                        eprintln!(
                            "ERROR gameplay: IsRunning (0x1404de580) reached its RunningMaxDesiredRotDelta \
                             branch without Controller->GetDesiredRotation (vtable +0xab8), which is not \
                             modeled; that comparison is unported"
                        );
                    }
                }
            }
        }
        if running && s.buff_prevents_running {
            running = false;
        }
    }
    running
}

/// The `local_258` computation of `APrimalCharacter::IsRunning` (`0x1404de580`).
fn eligible_to_run(cdo: &DinoRiderDefaults, s: &DinoSpeedState, mode: MovementMode, velocity: Vec3, rotation: Rotator) -> bool {
    if !cdo.can_run || !s.wants_to_run || !cdo.allow_run || s.is_dragging_character {
        return false;
    }
    if cdo.only_allow_running_while_flying && mode != MovementMode::Flying {
        return false;
    }
    if (mode != MovementMode::Walking || cdo.prevent_running_while_walking)
        && mode != MovementMode::Flying
        && !(cdo.allow_running_while_swimming && mode == MovementMode::Swimming)
    {
        return false;
    }
    if let Some(status) = s.status
        && (status.encumbered || status.winded || status.injured)
    {
        return false;
    }
    // BPIsConscious (0x1404dd2e0) -> IsConscious (0x1404f8ca0).
    if s.is_dead || s.is_sleeping {
        return false;
    }
    if !cdo.is_running_check_ignore_velocity {
        if velocity.x == 0.0 && velocity.y == 0.0 && velocity.z == 0.0 {
            return false;
        }
        if (mode != MovementMode::Flying && !cdo.is_water_dino) || cdo.flying_or_water_dino_prevent_backwards_run {
            // FVector::GetSafeNormal2D, inlined.
            let size_sq = velocity.x * velocity.x + velocity.y * velocity.y;
            let normal = if size_sq == 1.0 {
                Vec3::new(velocity.x, velocity.y, 0.0)
            } else if 1e-08 <= size_sq {
                let scale = inv_sqrt(size_sq);
                Vec3::new(velocity.x * scale, velocity.y * scale, 0.0)
            } else {
                Vec3::ZERO
            };
            let facing = rotator_vector(rotation);
            let dot = normal.x * facing.x + normal.y * facing.y + normal.z * facing.z;
            if dot <= cdo.run_min_velocity_rot_dot {
                return false;
            }
        }
    }
    if let Some(status) = s.status
        && status.additional_speed < 0.0
    {
        return false;
    }
    true
}

/// Exact `APrimalCharacter::GetRunningSpeedModifier` (`0x1404f0f50`).
pub fn primal_running_speed_modifier(running_speed_modifier: f32) -> f32 {
    running_speed_modifier
}

/// Exact `APrimalDinoCharacter::GetRunningSpeedModifier` (`0x140679890`).
pub fn dino_running_speed_modifier(
    cdo: &DinoRiderDefaults,
    running_speed_modifier: f32,
    s: &DinoSpeedState,
    mode: MovementMode,
    ignore_tamed: bool,
) -> f32 {
    let untamed = if ignore_tamed || 49999 < s.targeting_team { 1.0 } else { cdo.untamed_running_speed_modifier };
    let tamed = if ignore_tamed || s.targeting_team < 50000 { 1.0 } else { cdo.tamed_running_speed_modifier };
    let flying = if s.is_flying { cdo.flying_run_speed_modifier } else { 1.0 };
    let swimming = if mode == MovementMode::Swimming {
        let riding = if s.has_rider { cdo.riding_swimming_run_speed_modifier } else { 1.0 };
        cdo.swimming_run_speed_modifier * riding
    } else {
        1.0
    };
    primal_running_speed_modifier(running_speed_modifier) * untamed * tamed * flying * swimming
}

/// Exact `APrimalCharacter::GetMaxSpeedModifier` (`0x1404faa10`), given the virtual
/// `IsRunning` (`+0x11e8`) and `GetRunningSpeedModifier(false)` (`+0x11e0`) results. Its
/// `LastRunningTime` write has no Rust state. `GetExtraMaxSpeedModifier` (`0x1404fab60`)
/// returns `ExtraMaxSpeedModifier` unless a buff sets `bUseBPOverrideExtraMaxSpeedModifier`;
/// Rust buffs run no Blueprint overrides.
pub fn primal_max_speed_modifier(
    is_running: bool,
    running_speed_modifier: f32,
    status_speed_modifier: Option<f32>,
    is_immobilized: bool,
    extra_max_speed_modifier: f32,
) -> f32 {
    let mut modifier = 1.0;
    if is_running {
        modifier = running_speed_modifier;
        modifier *= 1.0;
    }
    if let Some(status) = status_speed_modifier {
        modifier *= status;
    }
    let immobilized = if is_immobilized { 0.0 } else { 1.0 };
    modifier * extra_max_speed_modifier * immobilized
}

/// Exact `APrimalDinoCharacter::GetMaxSpeedModifier` (`0x14064ceb0`) for a dino with a rider
/// (`bHasRider` set), so its `bHasRider == 0` branch, which scales by the current attack's
/// `AttackInfos` speed fields, is unreachable. `running` is `IsRunning()` (vtable `+0x11e8`).
pub fn ridden_dino_max_speed_modifier(
    cdo: &DinoRiderDefaults,
    running_speed_modifier: f32,
    s: &DinoSpeedState,
    mode: MovementMode,
    running: bool,
) -> f32 {
    debug_assert!(s.has_rider);
    let tamed = 49999 < s.targeting_team;
    let rider = cdo.rider_max_speed_modifier * cdo.rider_extra_max_speed_modifier;
    let rider_run = if running { cdo.rider_max_run_speed_modifier } else { 1.0 };
    let extra = if s.targeting_team < 50000 { cdo.extra_untamed_speed_multiplier } else { cdo.extra_tamed_speed_multiplier };
    let baby = if s.is_baby { (1.0 - s.baby_age) * cdo.baby_speed_multiplier + s.baby_age * 1.0 } else { 1.0 };
    let gender = cdo.gender_speed_multipliers[usize::from(s.is_female)];
    let status_speed = s
        .status
        .map(|status| if mode == MovementMode::Swimming { status.swimming_speed_modifier } else { status.speed_modifier });
    let base = primal_max_speed_modifier(
        running,
        dino_running_speed_modifier(cdo, running_speed_modifier, s, mode, false),
        status_speed,
        s.is_immobilized,
        cdo.extra_max_speed_modifier,
    );
    let mut modifier = rider * rider_run * extra * gender * baby * base;
    if cdo.untamed_walking_speed_modifier != 1.0 || cdo.tamed_walking_speed_modifier != 1.0 {
        if cdo.untamed_walking_speed_modifier == 1.0 || tamed {
            if cdo.tamed_walking_speed_modifier != 1.0 && tamed && !running {
                modifier *= cdo.tamed_walking_speed_modifier;
            }
        } else if !running {
            modifier *= cdo.untamed_walking_speed_modifier;
        }
    }
    if cdo.is_flyer_dino
        && tamed
        && mode == MovementMode::Flying
        && !cdo.flyer_allow_flying_with_explosive
        && !cdo.is_boss_dino
        && !cdo.prevent_immobilization
        && s.has_attached_explosive
    {
        let mut capped = cdo.flyer_attached_explosive_speed_multiplier;
        if modifier < capped {
            capped = modifier;
        }
        modifier = capped;
    }
    if s.is_charging {
        let run = if running { 1.0 } else { dino_running_speed_modifier(cdo, running_speed_modifier, s, mode, false) };
        modifier = modifier * cdo.charge_speed_multiplier * run;
    }
    if cdo.scale_extra_running_speed_modifier && s.rider_valid && s.role_is_simulated_proxy && running {
        modifier *= cdo.extra_running_speed_modifier;
    }
    if cdo.use_bp_custom_modifier_max_speed {
        modifier *= s.bp_custom_max_speed_modifier;
    }
    let undampened = s.last_temp_dampen_frame == -1000
        || !s.has_controller
        || (!cdo.is_flyer_dino && !cdo.is_water_dino && mode != MovementMode::Swimming && !s.controller_dampen_check)
        || 1 < s.frame_counter - s.last_temp_dampen_frame;
    if undampened {
        let scale = if s.wild_random_scale == 0.0 { 1.0 } else { s.wild_random_scale };
        modifier * scale
    } else if modifier < 3.0 {
        3.0
    } else {
        modifier
    }
}

/// A ridden dino's class default object and live actor state, evaluated against the
/// component on every `GetMaxSpeed`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RiddenDinoSpeed {
    pub cdo: DinoRiderDefaults,
    /// `APrimalCharacter::RunningSpeedModifier`.
    pub running_speed_modifier: f32,
    pub state: DinoSpeedState,
}

impl RiddenDinoSpeed {
    /// `APrimalDinoCharacter::GetMaxSpeedModifier` (`0x14064ceb0`) with `IsRunning`
    /// (`0x1404de580`) read from the component as it stands.
    pub fn max_speed_modifier(&self, movement: &CharacterMovement) -> f32 {
        let mode = movement.movement_mode;
        let running = is_running(&self.cdo, &self.state, mode, movement.velocity, movement.rotation);
        ridden_dino_max_speed_modifier(&self.cdo, self.running_speed_modifier, &self.state, mode, running)
    }

    pub fn hook(self) -> MaxSpeedModifier {
        MaxSpeedModifier(Arc::new(move |movement: &CharacterMovement| self.max_speed_modifier(movement)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ridden() -> DinoSpeedState {
        DinoSpeedState {
            is_simulated: false,
            remote_running: false,
            wants_to_run: true,
            is_dragging_character: false,
            targeting_team: 50_001,
            has_rider: true,
            rider_valid: true,
            is_baby: false,
            baby_age: 1.0,
            is_female: false,
            is_flying: false,
            is_dead: false,
            is_sleeping: false,
            is_immobilized: false,
            is_charging: false,
            role_is_simulated_proxy: false,
            has_attached_explosive: false,
            wild_random_scale: 0.0,
            status: Some(DinoStatusSpeed {
                speed_modifier: 1.0,
                swimming_speed_modifier: 1.0,
                encumbered: false,
                winded: false,
                injured: false,
                additional_speed: 0.0,
            }),
            controller_desired_rotation: None,
            buff_prevents_running: false,
            bp_custom_max_speed_modifier: 1.0,
            last_temp_dampen_frame: -1000,
            has_controller: true,
            controller_dampen_check: false,
            frame_counter: 0,
        }
    }

    fn forward() -> Vec3 {
        Vec3::new(400.0, 0.0, 0.0)
    }

    #[test]
    fn sprinting_tamed_mount_applies_rider_run_and_running_modifiers() {
        let cdo = DinoRiderDefaults {
            can_run: true,
            rider_max_run_speed_modifier: 1.25,
            tamed_running_speed_modifier: 1.5,
            ..DinoRiderDefaults::native()
        };
        let s = ridden();
        let walking = MovementMode::Walking;
        assert!(is_running(&cdo, &s, walking, forward(), Rotator::default()));
        assert_eq!(ridden_dino_max_speed_modifier(&cdo, 1.5, &s, walking, false), 1.0);
        // RiderMaxRunSpeedModifier * (RunningSpeedModifier * TamedRunningSpeedModifier).
        assert_eq!(ridden_dino_max_speed_modifier(&cdo, 1.5, &s, walking, true), 1.25 * (1.5 * 1.5));
    }

    #[test]
    fn running_needs_can_run_forward_velocity_and_a_conscious_mount() {
        let cdo = DinoRiderDefaults { can_run: true, ..DinoRiderDefaults::native() };
        let s = ridden();
        let walking = MovementMode::Walking;
        let ahead = Rotator::default();
        // APrimalDinoCharacter leaves bCanRun clear; a Blueprint must set it.
        assert!(!is_running(&DinoRiderDefaults::native(), &s, walking, forward(), ahead));
        assert!(!is_running(&cdo, &s, walking, Vec3::new(-400.0, 0.0, 0.0), ahead));
        assert!(!is_running(&cdo, &s, walking, Vec3::ZERO, ahead));
        assert!(!is_running(&cdo, &DinoSpeedState { is_sleeping: true, ..s }, walking, forward(), ahead));
        assert!(!is_running(&cdo, &s, MovementMode::Swimming, forward(), ahead));
        assert!(is_running(&cdo, &s, MovementMode::Flying, forward(), ahead));
        // 30 degrees off the velocity: cos(30) = 0.866 is below RunMinVelocityRotDot 0.9.
        assert!(!is_running(&cdo, &s, walking, forward(), Rotator::new(0.0, 30.0, 0.0)));
    }

    #[test]
    fn baby_gender_and_wild_scale_multiply_the_modifier() {
        let cdo = DinoRiderDefaults { gender_speed_multipliers: [1.0, 0.8], ..DinoRiderDefaults::native() };
        let s = DinoSpeedState { is_baby: true, baby_age: 0.5, is_female: true, wild_random_scale: 1.1, ..ridden() };
        let baby = (1.0 - 0.5) * 0.2 + 0.5 * 1.0;
        let expected = 1.0 * 1.0 * 1.0 * 0.8 * baby * 1.0 * 1.1;
        assert_eq!(ridden_dino_max_speed_modifier(&cdo, 1.5, &s, MovementMode::Walking, false), expected);
    }

    #[test]
    fn hook_reads_the_component_state_at_each_call() {
        let speed = RiddenDinoSpeed {
            cdo: DinoRiderDefaults { can_run: true, ..DinoRiderDefaults::native() },
            running_speed_modifier: 1.5,
            state: ridden(),
        };
        let mut movement = CharacterMovement { max_speed_modifier: Some(speed.hook()), ..CharacterMovement::default() };
        movement.config.max_walk_speed = 400.0;
        movement.set_movement_mode(MovementMode::Walking, 0, &crate::physics_bridge::PhysicsWorld::empty_with_fallback_floor(0.0));
        assert_eq!(movement.get_max_speed(), 400.0);
        movement.velocity = forward();
        assert_eq!(movement.get_max_speed(), 600.0);
    }

    #[test]
    fn rotator_vector_matches_the_axes() {
        let forward = rotator_vector(Rotator::new(0.0, 0.0, 0.0));
        assert_eq!((forward.x, forward.y, forward.z), (1.0, 0.0, 0.0));
        let right = rotator_vector(Rotator::new(0.0, 90.0, 0.0));
        assert!(right.x.abs() < 1e-6 && (right.y - 1.0).abs() < 1e-6);
        let up = rotator_vector(Rotator::new(90.0, 0.0, 0.0));
        assert!((up.z - 1.0).abs() < 1e-6);
    }

    #[test]
    fn inv_sqrt_refines_the_estimate() {
        assert!((inv_sqrt(4.0) - 0.5).abs() < 1e-6);
        assert!((inv_sqrt(160_000.0) * 400.0 - 1.0).abs() < 1e-6);
    }
}
