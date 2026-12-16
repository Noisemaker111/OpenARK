//! Bit-identical UE 4.5 / ARK: Survival Evolved character movement (`UCharacterMovementComponent` +
//! `UShooterCharacterMovement`) for the native Rust ASE server.
//!
//! Standalone crate with zero engine dependency. `ark-physics` plugs directly into
//! [`collision::CollisionQuery`]. Every constant, default value, and `f32` operation order is
//! verified against `ShooterGameServer.pdb` / `ShooterGameServer.exe`.

pub mod collision;
pub mod floor;
pub mod math;
pub mod modes;
pub mod reconcile;
pub mod slide;
pub mod state;
pub mod trace;
pub mod velocity;

pub use collision::{
    Aabb, AnalyticalWorld, Capsule, CollisionQuery, FindFloorResult, HalfSpace, HitResult,
    StepDownResult, WalkableSlopeBehavior, WaterInfo,
};
pub use math::{Rotator, Vec3};
pub use modes::{perform_movement, start_new_physics};
pub use reconcile::{
    ClientAdjustment, ReconcileOutcome, ServerMovePacket, ServerPredictionData,
    process_client_timestamp, server_move, server_move_for_dino,
};
pub use state::{
    MovementEvent, MovementInput, MovementMode, MovementParams, MovementState, compressed_flags,
    custom_mode,
};
pub use trace::{MovementTrace, TraceDiff, TraceFrame, compare_traces, record_trace};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::floor::{compute_floor_dist, compute_ground_movement_delta, find_floor, is_walkable};
    use crate::math::*;
    use crate::slide::{handle_slope_boosting, two_wall_adjust};
    use crate::velocity::{
        apply_velocity_braking, boost_air_control, calc_velocity, get_gravity_z, get_max_speed,
        get_simulation_time_step, new_fall_velocity,
    };

    /// Deterministic xorshift64 PRNG for repeatable property/fuzz tests.
    struct Rng(u64);
    impl Rng {
        fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
        fn next_f32(&mut self, lo: f32, hi: f32) -> f32 {
            let u = (self.next_u64() >> 40) as f32 / ((1_u32 << 24) as f32);
            lo + (hi - lo) * u
        }
    }

    /// Floor-standing helper: places capsule center at `floor_z + half_height + AVG_FLOOR_DIST`.
    fn standing_at(x: f32, y: f32, floor_z: f32) -> MovementState {
        let mut s = MovementState::at(
            Vec3::new(x, y, floor_z + Capsule::STANDARD_PLAYER.half_height + AVG_FLOOR_DIST),
            MovementMode::Walking,
        );
        s.force_next_floor_check = true;
        s
    }

    #[test]
    fn pdb_verified_constants_and_defaults_bit_exact() {
        let p = MovementParams::default();
        // UCharacterMovementComponent ctor (0x24b2700)
        assert_eq!(p.max_step_height.to_bits(), 0x4234_0000); // 45.0
        assert_eq!(p.jump_z_velocity.to_bits(), 0x43d2_0000); // 420.0
        assert_eq!(p.jump_off_jump_z_factor.to_bits(), 0x3f00_0000); // 0.5
        assert_eq!(p.walkable_floor_z.to_bits(), 0x3f35_c28f); // 0.71
        assert!((p.walkable_floor_angle - 44.765_083).abs() < 1e-4);
        assert_eq!(p.gravity_scale.to_bits(), 0x3f80_0000); // 1.0
        assert_eq!(p.ground_friction.to_bits(), 0x4100_0000); // 8.0
        assert_eq!(p.max_walk_speed.to_bits(), 0x4416_0000); // 600.0
        assert_eq!(p.max_walk_speed_crouched.to_bits(), 0x4396_0000); // 300.0
        assert_eq!(p.max_walk_speed_prone.to_bits(), 0x42c8_0000); // 100.0
        assert_eq!(p.max_swim_speed.to_bits(), 0x4396_0000); // 300.0
        assert_eq!(p.max_fly_speed.to_bits(), 0x4416_0000); // 600.0
        assert_eq!(p.max_acceleration.to_bits(), 0x4500_0000); // 2048.0
        assert_eq!(p.braking_deceleration_walking.to_bits(), 0x4500_0000); // 2048.0
        assert_eq!(p.braking_deceleration_falling, 0.0);
        assert_eq!(p.braking_deceleration_swimming, 0.0);
        assert_eq!(p.braking_deceleration_flying, 0.0);
        assert_eq!(p.air_control.to_bits(), 0x3d4c_cccd); // 0.05
        assert_eq!(p.air_control_boost_multiplier.to_bits(), 0x4000_0000); // 2.0
        assert_eq!(p.air_control_boost_velocity_threshold.to_bits(), 0x41c8_0000); // 25.0
        assert_eq!(p.max_simulation_time_step.to_bits(), 0x3d4c_cccd); // 0.05
        assert_eq!(p.max_simulation_iterations, 8);
        assert_eq!(p.ledge_check_threshold.to_bits(), 0x4080_0000); // 4.0
        assert_eq!(p.min_time_between_timestamp_resets.to_bits(), 0x4370_0000); // 240.0
        assert_eq!(p.dino_client_error_tolerance_stopped.to_bits(), 0x4561_0000); // 3600.0
        assert_eq!(p.dino_client_error_tolerance_moving_flying.to_bits(), 0x47ef_4200); // 122500.0

        // UShooterCharacterMovement ctor (0xbb81c0)
        assert_eq!(p.max_speed_multiplier.to_bits(), 0x3f80_0000); // 1.0

        // UPhysicsSettings (0x2d4a670)
        assert_eq!(DEFAULT_GRAVITY_Z.to_bits(), 0xc475_0000); // -980.0
        assert_eq!(DEFAULT_TERMINAL_VELOCITY.to_bits(), 0x457a_0000); // 4000.0
        assert_eq!(DEFAULT_FLUID_FRICTION.to_bits(), 0x3e99_999a); // 0.3

        // AGameNetworkManager (0x2543118)
        assert_eq!(MAX_POSITION_ERROR_SQUARED.to_bits(), 0x4110_0000); // 9.0
        assert_eq!(MAX_NEAR_ZERO_VELOCITY_SQUARED.to_bits(), 0x4110_0000); // 9.0
        assert_eq!(MAX_CLIENT_UPDATE_INTERVAL.to_bits(), 0x3e80_0000); // 0.25

        // UE 4.5 packed movement mode roundtrip (MOVE_Custom = 5, MOVE_MAX = 6)
        assert_eq!(MovementMode::Walking.pack(0), 1);
        assert_eq!(MovementMode::Falling.pack(0), 2);
        assert_eq!(MovementMode::Swimming.pack(0), 3);
        assert_eq!(MovementMode::Flying.pack(0), 4);
        assert_eq!(MovementMode::Custom.pack(0), 6);
        assert_eq!(MovementMode::Custom.pack(2), 8);
        assert_eq!(MovementMode::unpack(1), (MovementMode::Walking, 0));
        assert_eq!(MovementMode::unpack(6), (MovementMode::Custom, 0));
        assert_eq!(MovementMode::unpack(8), (MovementMode::Custom, 2));
    }

    #[test]
    fn braking_matches_exact_ue45_substep_formula() {
        // 30 Hz step (`dt = 1/30 = 0.033333335 > 1/33 = 0.030303031`): MUST split into two
        // half-steps of `0.5 * dt` when friction > 0!
        let dt = 1.0_f32 / 30.0_f32;
        let friction = 8.0_f32;
        let braking = 2048.0_f32;
        let mut vel = Vec3::new(600.0, 0.0, 0.0);

        // Reference UE 4.5 formula directly from disassembly 0x24bf880:
        let mut ref_vx = 600.0_f32;
        let rev_ax = -braking; // unit direction is (1, 0, 0)
        let neg2f = friction * -2.0_f32;
        let mut rem = dt;
        while rem >= MIN_TICK_TIME {
            let sub = if rem > BRAKING_MAX_TIME_STEP {
                (rem * 0.5_f32).min(BRAKING_MAX_TIME_STEP)
            } else {
                rem
            };
            rem -= sub;
            ref_vx += (rev_ax + neg2f * ref_vx) * sub;
            if 600.0_f32 * ref_vx <= 0.0 {
                ref_vx = 0.0;
                break;
            }
        }

        apply_velocity_braking(&mut vel, dt, friction, braking);
        assert_eq!(vel.x.to_bits(), ref_vx.to_bits());
        assert_eq!(vel.y, 0.0);
        assert_eq!(vel.z, 0.0);

        // Stops cleanly once below BRAKE_TO_STOP_VELOCITY (10 cm/s).
        let mut slow = Vec3::new(9.5, 0.0, 0.0);
        apply_velocity_braking(&mut slow, 0.001, 0.0, 10.0);
        assert_eq!(slow, Vec3::ZERO);
    }

    #[test]
    fn calc_velocity_matches_stock_acceleration_turning_and_backwards_cap() {
        let mut params = MovementParams::default();
        let mut state = MovementState::at(Vec3::ZERO, MovementMode::Walking);
        let dt = 1.0_f32 / 30.0_f32;

        // Pure forward acceleration from rest.
        state.acceleration = Vec3::new(params.max_acceleration, 0.0, 0.0);
        state.analog_input_modifier = 1.0;
        calc_velocity(&mut state, &params, dt, params.ground_friction, false, params.braking_deceleration_walking);
        let expected_vx = (params.max_acceleration * dt).min(params.max_walk_speed);
        assert_eq!(state.velocity.x.to_bits(), expected_vx.to_bits());

        // Direction change at full speed preserves speed while turning by `min(dt * friction, 1)`.
        state.velocity = Vec3::new(600.0, 0.0, 0.0);
        state.acceleration = Vec3::new(0.0, params.max_acceleration, 0.0);
        calc_velocity(&mut state, &params, dt, params.ground_friction, false, params.braking_deceleration_walking);
        assert!(state.velocity.y > 150.0);
        assert!((state.velocity.size() - 600.0).abs() < 1e-3);

        // Over-max-speed braking while accelerating forward does not brake below MaxWalkSpeed.
        state.velocity = Vec3::new(750.0, 0.0, 0.0);
        state.acceleration = Vec3::new(params.max_acceleration, 0.0, 0.0);
        calc_velocity(&mut state, &params, 0.05, params.ground_friction, false, params.braking_deceleration_walking);
        assert!(state.velocity.x >= 599.99, "over-max forward accel should not brake below 600, got {}", state.velocity.x);

        // ARK `bReduceBackwardsMovement` caps backwards speed at `0.7 * MaxWalkSpeed = 420.0`.
        params.reduce_backwards_movement = true;
        state.rotation = Rotator::new(0.0, 0.0, 0.0); // forward = +X
        state.velocity = Vec3::new(-400.0, 0.0, 0.0);
        state.acceleration = Vec3::new(-params.max_acceleration, 0.0, 0.0);
        calc_velocity(&mut state, &params, 0.1, params.ground_friction, false, params.braking_deceleration_walking);
        assert!((state.velocity.x - (-420.0)).abs() < 1e-3, "got {}", state.velocity.x);
    }

    #[test]
    fn new_fall_velocity_gravity_terminal_velocity_and_swimming_buoyancy() {
        let params = MovementParams::default();
        let mut state = MovementState::at(Vec3::ZERO, MovementMode::Falling);
        let water = WaterInfo::default();
        let grav = Vec3::new(0.0, 0.0, get_gravity_z(&params));

        // 1 s of free-fall from rest reaches -980 cm/s.
        let v1 = new_fall_velocity(&mut state, &params, Vec3::ZERO, grav, 1.0, water, 0.0);
        assert_eq!(v1.z.to_bits(), (-980.0_f32).to_bits());

        // Long fall clamps strictly at DefaultTerminalVelocity (4000 cm/s).
        let v_term = new_fall_velocity(&mut state, &params, Vec3::new(100.0, 0.0, -3900.0), grav, 1.0, water, 0.0);
        assert!((v_term.z - (-4000.0)).abs() < 1e-3);
        assert!((v_term.x - 100.0).abs() < 1e-3);

        // Swimming mode with Buoyancy=1.0 and Immersion=1.0 has zero net gravity!
        state.movement_mode = MovementMode::Swimming;
        let v_swim = new_fall_velocity(&mut state, &params, Vec3::new(0.0, 0.0, 0.0), grav, 0.05, water, 1.0);
        assert_eq!(v_swim.z, 0.0);
    }

    #[test]
    fn walking_flat_and_sloped_floors_and_steep_slope_rejection() {
        let params = MovementParams::default();
        let flat = AnalyticalWorld::flat_floor(0.0);
        let mut state = standing_at(0.0, 0.0, 0.0);
        let input = MovementInput {
            acceleration: Vec3::new(1.0, 0.0, 0.0),
            ..MovementInput::default()
        };

        // Walk forward 1 second at 30 Hz.
        for _ in 0..30 {
            perform_movement(&mut state, &params, &input, 1.0 / 30.0, &flat);
        }
        assert_eq!(state.movement_mode, MovementMode::Walking);
        assert!((state.velocity.x - 600.0).abs() < 1e-2);
        assert!(state.location.x > 450.0);
        assert!((state.location.z - (96.0 + AVG_FLOOR_DIST)).abs() < 0.5);

        // Walk up a 30-degree ramp (cos(30) = 0.866 >= 0.71 walkable).
        let ramp30 = AnalyticalWorld::sloped_floor(30.0, 0.0);
        let rad = 30.0_f32.to_radians();
        let start_z = (96.0 + AVG_FLOOR_DIST) / rad.cos();
        let mut ramp_state = MovementState::at(Vec3::new(0.0, 0.0, start_z), MovementMode::Walking);
        for _ in 0..30 {
            perform_movement(&mut ramp_state, &params, &input, 1.0 / 30.0, &ramp30);
        }
        assert_eq!(ramp_state.movement_mode, MovementMode::Walking);
        assert!(ramp_state.location.x > 300.0);
        assert!(ramp_state.location.z > start_z + 150.0, "expected climb up 30 deg ramp, z={}", ramp_state.location.z);

        // Steep 60-degree slope (cos(60) = 0.5 < 0.71) is NOT walkable.
        let steep_hit = HitResult {
            blocking_hit: true,
            normal: Vec3::new(-0.8660254, 0.0, 0.5),
            impact_normal: Vec3::new(-0.8660254, 0.0, 0.5),
            ..HitResult::default()
        };
        assert!(!is_walkable(&params, &steep_hit));

        // Verify ComputeGroundMovementDelta preserves horizontal XY when `bMaintainHorizontalGroundVelocity=true`
        // and preserves 3D speed when false.
        let walkable_hit = HitResult {
            blocking_hit: true,
            normal: Vec3::new(-0.5, 0.0, 0.8660254),
            impact_normal: Vec3::new(-0.5, 0.0, 0.8660254),
            ..HitResult::default()
        };
        let d_horiz = compute_ground_movement_delta(&params, Vec3::new(10.0, 0.0, 0.0), &walkable_hit, false);
        assert_eq!(d_horiz.x, 10.0);
        assert!((d_horiz.z - (10.0 * 0.5 / 0.8660254)).abs() < 1e-4);

        let mut p_3d = params;
        p_3d.maintain_horizontal_ground_velocity = false;
        let d_3d = compute_ground_movement_delta(&p_3d, Vec3::new(10.0, 0.0, 0.0), &walkable_hit, false);
        assert!((d_3d.size() - 10.0).abs() < 1e-3);
    }

    #[test]
    fn step_up_succeeds_within_max_step_height_and_blocks_above() {
        let params = MovementParams::default(); // MaxStepHeight = 45.0

        // 30 cm step at X in [100, 400]: character MUST step up cleanly.
        let step_world = AnalyticalWorld::flat_floor(0.0).with_box(Aabb::new(
            Vec3::new(100.0, -500.0, 0.0),
            Vec3::new(400.0, 500.0, 30.0),
        ));
        let mut s = standing_at(20.0, 0.0, 0.0);
        let input = MovementInput {
            acceleration: Vec3::new(1.0, 0.0, 0.0),
            ..MovementInput::default()
        };
        for _ in 0..30 {
            perform_movement(&mut s, &params, &input, 1.0 / 30.0, &step_world);
        }
        assert_eq!(s.movement_mode, MovementMode::Walking);
        assert!(s.location.x > 120.0, "should have stepped onto platform, x={}", s.location.x);
        assert!(
            (s.location.z - (30.0 + 96.0 + AVG_FLOOR_DIST)).abs() < 1.0,
            "expected z on 30cm step, got {}",
            s.location.z
        );
        assert!(s.events.iter().any(|e| matches!(e, MovementEvent::SteppedUp { .. })));

        // 60 cm block (> 45.0 MaxStepHeight) at X in [100, 400]: MUST NOT step up.
        let wall_world = AnalyticalWorld::flat_floor(0.0).with_box(Aabb::new(
            Vec3::new(100.0, -500.0, 0.0),
            Vec3::new(400.0, 500.0, 60.0),
        ));
        let mut s2 = standing_at(20.0, 0.0, 0.0);
        for _ in 0..30 {
            perform_movement(&mut s2, &params, &input, 1.0 / 30.0, &wall_world);
        }
        assert!(
            s2.location.x <= 100.0 - 42.0 + 0.5,
            "should be blocked by 60cm wall, x={}",
            s2.location.x
        );
        assert!((s2.location.z - (96.0 + AVG_FLOOR_DIST)).abs() < 1.0);
    }

    #[test]
    fn wall_slide_two_wall_corner_and_ledge_protection() {
        let mut params = MovementParams::default();

        // Angled motion into an X=100 wall slides along +Y, then hits a Y=100 corner wall.
        let corner_world = AnalyticalWorld::flat_floor(0.0)
            .with_box(Aabb::new(Vec3::new(100.0, -500.0, 0.0), Vec3::new(200.0, 500.0, 300.0)))
            .with_box(Aabb::new(Vec3::new(-500.0, 100.0, 0.0), Vec3::new(500.0, 200.0, 300.0)));
        let mut s = standing_at(0.0, 0.0, 0.0);
        let diag = MovementInput {
            acceleration: Vec3::new(0.7, 0.7, 0.0),
            ..MovementInput::default()
        };
        for _ in 0..30 {
            perform_movement(&mut s, &params, &diag, 1.0 / 30.0, &corner_world);
        }
        assert!(s.location.x <= 58.5 && s.location.y <= 58.5, "stayed inside corner: {:?}", s.location);
        assert!(s.location.x > 50.0 && s.location.y > 50.0, "slid into corner: {:?}", s.location);

        // Direct TwoWallAdjust test: crease between two orthogonal walls.
        let mut delta = Vec3::new(10.0, 10.0, 0.0);
        let hit = HitResult {
            blocking_hit: true,
            time: 0.25,
            normal: Vec3::new(0.0, -1.0, 0.0),
            impact_normal: Vec3::new(0.0, -1.0, 0.0),
            ..HitResult::default()
        };
        two_wall_adjust(&s, &params, &mut delta, &hit, Vec3::new(-1.0, 0.0, 0.0));
        assert!(delta.is_nearly_zero(1e-4), "orthogonal corner crease stops horizontal motion: {:?}", delta);

        // Ledge check: platform X in [-100, 100]; `can_walk_off_ledges = false` keeps character on platform.
        let ledge_world = AnalyticalWorld {
            planes: Vec::new(),
            boxes: vec![Aabb::new(Vec3::new(-100.0, -100.0, -50.0), Vec3::new(100.0, 100.0, 0.0))],
            ..AnalyticalWorld::default()
        };
        params.can_walk_off_ledges = false;
        let mut s_ledge = standing_at(50.0, 0.0, 0.0);
        let fwd = MovementInput {
            acceleration: Vec3::new(1.0, 0.0, 0.0),
            ..MovementInput::default()
        };
        for _ in 0..20 {
            perform_movement(&mut s_ledge, &params, &fwd, 1.0 / 30.0, &ledge_world);
        }
        assert_eq!(s_ledge.movement_mode, MovementMode::Walking);
        assert!(s_ledge.location.x <= 145.0);

        // With `can_walk_off_ledges = true`, character walks off and falls!
        params.can_walk_off_ledges = true;
        for _ in 0..20 {
            perform_movement(&mut s_ledge, &params, &fwd, 1.0 / 30.0, &ledge_world);
        }
        assert_eq!(s_ledge.movement_mode, MovementMode::Falling);
    }

    #[test]
    fn bad_floor_penetration_count_resets_on_walkable_and_destroys_wild_dino_past_10() {
        let params = MovementParams::default();
        // Solid rock enclosing the wild dino so it cannot depenetrate.
        let rock = AnalyticalWorld {
            planes: Vec::new(),
            boxes: vec![Aabb::new(
                Vec3::new(-500.0, -500.0, -500.0),
                Vec3::new(500.0, 500.0, 500.0),
            )],
            ..AnalyticalWorld::default()
        };

        let mut wild_dino = MovementState::at(Vec3::new(0.0, 0.0, 0.0), MovementMode::Walking);
        wild_dino.is_awake_wild_dino = true;
        let idle = MovementInput::default();

        // First 11 frames increment BadFloorPenetrationCount from 0 -> 11; on frame 12 (count > 10),
        // `resolve_penetration` destroys the awake wild dino (matching stock Win 0xbbcd1d / Linux 0xd8a8b0).
        for _ in 0..12 {
            if wild_dino.destroyed_by_bad_floor {
                break;
            }
            perform_movement(&mut wild_dino, &params, &idle, 1.0 / 30.0, &rock);
        }
        assert!(wild_dino.destroyed_by_bad_floor);
        assert!(wild_dino.bad_floor_penetration_count > BAD_FLOOR_PENETRATION_LIMIT);
        assert!(wild_dino.events.iter().any(|e| matches!(e, MovementEvent::WildDinoDestroyedInFloor { .. })));

        // If the obstacle is a structure, wild dino is NOT destroyed (`!hit.is_structure` rule).
        let mut struct_box = Aabb::new(Vec3::new(-500.0, -500.0, -500.0), Vec3::new(500.0, 500.0, 500.0));
        struct_box.is_structure = true;
        let struct_world = AnalyticalWorld {
            planes: Vec::new(),
            boxes: vec![struct_box],
            ..AnalyticalWorld::default()
        };
        let mut dino_in_struct = MovementState::at(Vec3::ZERO, MovementMode::Walking);
        dino_in_struct.is_awake_wild_dino = true;
        for _ in 0..15 {
            perform_movement(&mut dino_in_struct, &params, &idle, 1.0 / 30.0, &struct_world);
        }
        assert!(!dino_in_struct.destroyed_by_bad_floor);

        // Moving onto a walkable floor resets BadFloorPenetrationCount to 0.
        let flat = AnalyticalWorld::flat_floor(0.0);
        let mut recovered = standing_at(0.0, 0.0, 0.0);
        recovered.bad_floor_penetration_count = 7;
        perform_movement(&mut recovered, &params, &idle, 1.0 / 30.0, &flat);
        assert_eq!(recovered.bad_floor_penetration_count, 0);
    }

    #[test]
    fn falling_jump_apex_landing_air_control_and_slope_boost_guard() {
        let params = MovementParams::default();
        let flat = AnalyticalWorld::flat_floor(0.0);
        let mut s = standing_at(0.0, 0.0, 0.0);

        // Jump on frame 0 with forward air control.
        let jump_in = MovementInput {
            acceleration: Vec3::new(1.0, 0.0, 0.0),
            compressed_flags: compressed_flags::JUMP_PRESSED,
            ..MovementInput::default()
        };
        let air_in = MovementInput {
            acceleration: Vec3::new(1.0, 0.0, 0.0),
            ..MovementInput::default()
        };
        perform_movement(&mut s, &params, &jump_in, 1.0 / 30.0, &flat);
        assert_eq!(s.movement_mode, MovementMode::Falling);

        let mut max_z = s.location.z;
        for _ in 0..45 {
            perform_movement(&mut s, &params, &air_in, 1.0 / 30.0, &flat);
            if s.location.z > max_z {
                max_z = s.location.z;
            }
        }
        // Expected jump apex rise: v0^2 / (2*g) = 420^2 / 1960 = 90.0 cm above start.
        let expected_rise = (420.0_f32 * 420.0_f32) / (2.0_f32 * 980.0_f32);
        let start_z = 96.0 + AVG_FLOOR_DIST;
        assert!((max_z - (start_z + expected_rise)).abs() < 3.0, "max_z={max_z}");
        assert_eq!(s.movement_mode, MovementMode::Walking);
        assert!(s.events.iter().any(|e| matches!(e, MovementEvent::JumpApex { .. })));
        assert!(s.events.iter().any(|e| matches!(e, MovementEvent::Landed { .. })));
        assert!(s.location.x > 10.0, "air control should carry player forward, x={}", s.location.x);

        // BoostAirControl doubles air control below 25 cm/s lateral speed.
        assert_eq!(boost_air_control(Vec3::new(10.0, 0.0, -200.0), 0.05, &params), 0.10_f32);
        assert_eq!(boost_air_control(Vec3::new(50.0, 0.0, -200.0), 0.05, &params), 0.05_f32);

        // HandleSlopeBoosting blocks upward bounce when falling into steep wall (`ImpactNormal.Z < 0.08`).
        let steep_wall = HitResult {
            blocking_hit: true,
            normal: Vec3::new(-1.0, 0.0, 0.02),
            impact_normal: Vec3::new(-1.0, 0.0, 0.02),
            ..HitResult::default()
        };
        let clamped = handle_slope_boosting(
            Vec3::new(5.0, 0.0, 12.0),
            Vec3::new(10.0, 0.0, -20.0),
            1.0,
            steep_wall.normal,
            &steep_wall,
        );
        assert_eq!(clamped, Vec3::new(0.0, 0.0, -20.0));
    }

    #[test]
    fn swimming_water_entry_buoyancy_exit_flying_and_wild_nav_walking() {
        let params = MovementParams::default();
        // Water surface at Z=0, seabed at Z=-500.
        let water_world = AnalyticalWorld::flat_floor(-500.0).with_water(0.0);

        // Drop from Z=200 into water -> transitions Falling -> Swimming.
        let mut swimmer = MovementState::at(Vec3::new(0.0, 0.0, 200.0), MovementMode::Falling);
        let idle = MovementInput::default();
        for _ in 0..40 {
            perform_movement(&mut swimmer, &params, &idle, 1.0 / 30.0, &water_world);
        }
        assert_eq!(swimmer.movement_mode, MovementMode::Swimming);
        assert!(swimmer.events.iter().any(|e| matches!(e, MovementEvent::EnteredWater { .. })));

        // Swim upward with +Z input to breach water surface -> ExitedWater -> Falling.
        let swim_up = MovementInput {
            acceleration: Vec3::new(0.0, 0.0, 1.0),
            ..MovementInput::default()
        };
        for _ in 0..90 {
            perform_movement(&mut swimmer, &params, &swim_up, 1.0 / 30.0, &water_world);
            if swimmer.events.iter().any(|e| matches!(e, MovementEvent::ExitedWater { .. })) {
                break;
            }
        }
        assert!(swimmer.events.iter().any(|e| matches!(e, MovementEvent::ExitedWater { .. })));

        // Flying mode: 3D acceleration and smooth drag when input stops.
        let empty = AnalyticalWorld::flat_floor(-1000.0);
        let mut flyer = MovementState::at(Vec3::new(0.0, 0.0, 300.0), MovementMode::Flying);
        let fly_in = MovementInput {
            acceleration: Vec3::new(1.0, 0.0, 0.5),
            ..MovementInput::default()
        };
        for _ in 0..30 {
            perform_movement(&mut flyer, &params, &fly_in, 1.0 / 30.0, &empty);
        }
        assert_eq!(flyer.movement_mode, MovementMode::Flying);
        assert!(flyer.location.x > 300.0 && flyer.location.z > 400.0);
        let speed_before_coast = flyer.velocity.size();
        for _ in 0..30 {
            perform_movement(&mut flyer, &params, &idle, 1.0 / 30.0, &empty);
        }
        assert!(flyer.velocity.size() < speed_before_coast, "fluid drag slows flyer");

        // Wild dino NavWalking mode (`MovementMode::Custom`, `custom_mode::NAV_WALKING`).
        let flat = AnalyticalWorld::flat_floor(0.0);
        let mut dino = standing_at(0.0, 0.0, 0.0);
        dino.set_movement_mode(MovementMode::Custom, custom_mode::NAV_WALKING);
        let ai_move = MovementInput {
            requested_velocity: Some(Vec3::new(400.0, 0.0, 0.0)),
            ..MovementInput::default()
        };
        for _ in 0..30 {
            perform_movement(&mut dino, &params, &ai_move, 1.0 / 30.0, &flat);
        }
        assert_eq!(dino.movement_mode, MovementMode::Custom);
        assert_eq!(dino.custom_movement_mode, custom_mode::NAV_WALKING);
        assert!(dino.location.x > 250.0);
        assert!((dino.velocity.x - 400.0).abs() < 5.0);
    }

    #[test]
    fn server_move_reconciliation_ack_correction_dino_and_speedhack() {
        let params = MovementParams::default();
        let flat = AnalyticalWorld::flat_floor(0.0);
        let dt = 1.0_f32 / 30.0_f32;

        // 1. Lockstep client prediction vs server over 60 ticks with FVector_NetQuantize100 -> 100% AckGoodMove.
        let mut client = standing_at(0.0, 0.0, 0.0);
        let mut server = standing_at(0.0, 0.0, 0.0);
        let mut pred = ServerPredictionData::default();
        let mut ts = 1.0_f32;
        let mut now = 1.0_f64;

        // First packet initializes timestamp baseline.
        let init_pkt = ServerMovePacket {
            timestamp: ts,
            in_accel: Vec3::ZERO,
            client_loc: client.location.net_quantize_100(),
            compressed_move_flags: 0,
            client_movement_mode: client.packed_movement_mode(),
            client_base_id: 0,
            client_base_is_dynamic: false,
            client_rotation: None,
        };
        assert!(matches!(
            server_move(&mut server, &params, &mut pred, &init_pkt, now, &flat),
            ReconcileOutcome::AckGoodMove { .. }
        ));

        for step in 0..60 {
            ts += dt;
            now += f64::from(dt);
            let raw_accel = if step < 40 {
                Vec3::new(1.0, 0.25, 0.0)
            } else {
                Vec3::ZERO
            };
            let flags = if step == 15 { compressed_flags::JUMP_PRESSED } else { 0 };
            let q_accel = raw_accel.net_quantize_100();
            let input = MovementInput {
                acceleration: q_accel,
                compressed_flags: flags,
                ..MovementInput::default()
            };
            perform_movement(&mut client, &params, &input, dt, &flat);

            let pkt = ServerMovePacket {
                timestamp: ts,
                in_accel: q_accel,
                client_loc: client.location.net_quantize_100(),
                compressed_move_flags: flags,
                client_movement_mode: client.packed_movement_mode(),
                client_base_id: 0,
                client_base_is_dynamic: false,
                client_rotation: None,
            };
            let out = server_move(&mut server, &params, &mut pred, &pkt, now, &flat);
            match out {
                ReconcileOutcome::AckGoodMove { error_sq, .. } => {
                    assert!(error_sq <= 0.01, "step {step} quantization error_sq={error_sq}");
                }
                other => panic!("unexpected correction at step {step}: {other:?}"),
            }
        }

        // 2. Client drift > 3.0 cm (`error_sq > 9.0`) triggers `AdjustPosition` / `VeryShortAdjustPosition`.
        ts += dt;
        now += f64::from(dt);
        let drifted = ServerMovePacket {
            timestamp: ts,
            in_accel: Vec3::ZERO,
            client_loc: server.location + Vec3::new(4.0, 0.0, 0.0), // 16.0 > 9.0
            compressed_move_flags: 0,
            client_movement_mode: server.packed_movement_mode(),
            client_base_id: 0,
            client_base_is_dynamic: false,
            client_rotation: None,
        };
        assert!(matches!(
            server_move(&mut server, &params, &mut pred, &drifted, now, &flat),
            ReconcileOutcome::AdjustPosition { .. } | ReconcileOutcome::VeryShortAdjustPosition { .. }
        ));

        // 3. Sentinel `(1, 2, 3)` returns `NoCorrectionSent`.
        ts += dt;
        now += f64::from(dt);
        let sentinel = ServerMovePacket {
            timestamp: ts,
            in_accel: Vec3::ZERO,
            client_loc: UNVERIFIED_CLIENT_LOC_SENTINEL,
            compressed_move_flags: 0,
            client_movement_mode: server.packed_movement_mode(),
            client_base_id: 0,
            client_base_is_dynamic: false,
            client_rotation: None,
        };
        assert_eq!(
            server_move(&mut server, &params, &mut pred, &sentinel, now, &flat),
            ReconcileOutcome::NoCorrectionSent
        );

        // 4. Duplicate / backwards timestamp rejected as speed-hack.
        let replay = ServerMovePacket {
            timestamp: ts - 0.01,
            in_accel: Vec3::ZERO,
            client_loc: server.location,
            compressed_move_flags: 0,
            client_movement_mode: server.packed_movement_mode(),
            client_base_id: 0,
            client_base_is_dynamic: false,
            client_rotation: None,
        };
        assert!(matches!(
            server_move(&mut server, &params, &mut pred, &replay, now + 0.03, &flat),
            ReconcileOutcome::RejectedTimestamp(_)
        ));
        assert!(pred.speed_hack_detected);

        // 5. Dino reconciliation: tolerates 50 cm stopped (2500 <= 3600), rejects 70 cm stopped (4900 > 3600),
        //    and rejects yaw error > 15 degrees.
        let mut dino = standing_at(0.0, 0.0, 0.0);
        let mut dpred = ServerPredictionData::default();
        let d_ok = ServerMovePacket {
            timestamp: 1.0,
            in_accel: Vec3::ZERO,
            client_loc: dino.location + Vec3::new(50.0, 0.0, 0.0),
            compressed_move_flags: 0,
            client_movement_mode: dino.packed_movement_mode(),
            client_base_id: 0,
            client_base_is_dynamic: false,
            client_rotation: Some(Rotator::new(0.0, 10.0, 0.0)),
        };
        assert!(matches!(
            server_move_for_dino(&mut dino, &params, &mut dpred, &d_ok, 1.0, &flat),
            ReconcileOutcome::AckGoodMove { .. }
        ));
        let d_bad_yaw = ServerMovePacket {
            timestamp: 1.0 + dt,
            in_accel: Vec3::ZERO,
            client_loc: dino.location,
            compressed_move_flags: 0,
            client_movement_mode: dino.packed_movement_mode(),
            client_base_id: 0,
            client_base_is_dynamic: false,
            client_rotation: Some(Rotator::new(0.0, 20.0, 0.0)),
        };
        // Keep server rotation at 0 to test yaw diff directly.
        let out_yaw = crate::reconcile::server_move_handle_client_error_for_dinos(
            &dino,
            &params,
            &mut dpred,
            &d_bad_yaw,
            dt,
            1.5,
        );
        assert!(matches!(out_yaw, ReconcileOutcome::AdjustPosition { .. }));
    }

    #[test]
    fn trace_comparison_bit_exact_replay_and_30hz_vs_120hz_convergence() {
        let params = MovementParams::default();
        let world = AnalyticalWorld::flat_floor(0.0).with_box(Aabb::new(
            Vec3::new(150.0, -500.0, 0.0),
            Vec3::new(400.0, 500.0, 25.0),
        ));

        // 2 seconds at 30 Hz (60 frames) vs 120 Hz (240 frames): run forward, step up, jump, coast.
        let mut inputs_30 = Vec::with_capacity(60);
        let mut inputs_120 = Vec::with_capacity(240);
        for i in 0..60 {
            let accel = if i < 40 { Vec3::new(1.0, 0.0, 0.0) } else { Vec3::ZERO };
            let flags = if i == 30 { compressed_flags::JUMP_PRESSED } else { 0 };
            inputs_30.push(MovementInput {
                acceleration: accel,
                compressed_flags: flags,
                ..MovementInput::default()
            });
            for sub in 0..4 {
                inputs_120.push(MovementInput {
                    acceleration: accel,
                    compressed_flags: if sub == 0 { flags } else { 0 },
                    ..MovementInput::default()
                });
            }
        }

        let (_, trace_30_a) = record_trace(standing_at(0.0, 0.0, 0.0), &params, &world, 1.0 / 30.0, &inputs_30);
        let (_, trace_30_b) = record_trace(standing_at(0.0, 0.0, 0.0), &params, &world, 1.0 / 30.0, &inputs_30);

        // Same-rate replay must be 0 ULP bit-identical on every single frame!
        let replay_diff = compare_traces(&trace_30_a, &trace_30_b, 1);
        assert!(replay_diff.is_bit_identical(), "replay diff: {replay_diff:?}");

        // 30 Hz vs 120 Hz must converge closely on landing height and horizontal distance.
        let (final_30, _) = record_trace(standing_at(0.0, 0.0, 0.0), &params, &world, 1.0 / 30.0, &inputs_30);
        let (final_120, trace_120) = record_trace(standing_at(0.0, 0.0, 0.0), &params, &world, 1.0 / 120.0, &inputs_120);
        let rate_diff = compare_traces(&trace_30_a, &trace_120, 4);
        assert_eq!(rate_diff.compared_frames, 60);
        assert_eq!(final_30.movement_mode, final_120.movement_mode);
        assert!(
            (final_30.location.z - final_120.location.z).abs() < 2.0,
            "30Hz z={} vs 120Hz z={}",
            final_30.location.z,
            final_120.location.z
        );
        // Discrete Euler/trapezoid integration over 2s with jump & braking has bounded <25 cm drift.
        assert!(
            (final_30.location.x - final_120.location.x).abs() < 25.0,
            "30Hz x={} vs 120Hz x={}",
            final_30.location.x,
            final_120.location.x
        );

        // Verify `get_simulation_time_step` sub-stepping at large dt (> 0.05s).
        let big_dt = 0.2_f32;
        assert_eq!(get_simulation_time_step(big_dt, 1, &params), 0.05_f32);
        assert_eq!(get_simulation_time_step(big_dt, 8, &params), 0.2_f32);
    }

    #[test]
    fn fuzz_500_random_trajectories_finite_deterministic_and_bounded() {
        let mut rng = Rng(0x5EED_A2B3_C4D5_E6F7);
        let world = AnalyticalWorld::flat_floor(0.0)
            .with_box(Aabb::new(Vec3::new(120.0, -300.0, 0.0), Vec3::new(350.0, 300.0, 32.0)))
            .with_box(Aabb::new(Vec3::new(400.0, -300.0, 0.0), Vec3::new(460.0, 300.0, 200.0)))
            .with_water(-40.0);

        for trial in 0..500 {
            let mut params = MovementParams::default();
            params.max_walk_speed = rng.next_f32(200.0, 1200.0);
            params.ground_friction = rng.next_f32(0.0, 16.0);
            params.braking_deceleration_walking = rng.next_f32(0.0, 4096.0);
            params.max_step_height = rng.next_f32(0.0, 60.0);
            params.air_control = rng.next_f32(0.0, 0.5);
            params.reduce_backwards_movement = (rng.next_u64() & 1) != 0;

            let start_mode = match trial % 4 {
                0 => MovementMode::Walking,
                1 => MovementMode::Falling,
                2 => MovementMode::Flying,
                _ => MovementMode::Swimming,
            };
            let start_z = match start_mode {
                MovementMode::Walking => 96.0 + AVG_FLOOR_DIST,
                MovementMode::Falling => rng.next_f32(150.0, 500.0),
                MovementMode::Flying => rng.next_f32(150.0, 400.0),
                MovementMode::Swimming => -120.0,
                _ => 100.0,
            };
            let init = MovementState::at(
                Vec3::new(rng.next_f32(-50.0, 80.0), rng.next_f32(-50.0, 50.0), start_z),
                start_mode,
            );
            let dt = if (trial & 1) == 0 { 1.0 / 30.0 } else { 1.0 / 120.0 };

            let mut inputs = Vec::with_capacity(20);
            for _ in 0..20 {
                let flags = (rng.next_u64() & 0x7) as u8;
                inputs.push(MovementInput {
                    acceleration: Vec3::new(
                        rng.next_f32(-1.0, 1.0),
                        rng.next_f32(-1.0, 1.0),
                        rng.next_f32(-1.0, 1.0),
                    ),
                    compressed_flags: flags,
                    ..MovementInput::default()
                });
            }

            let (end_a, tr_a) = record_trace(init.clone(), &params, &world, dt, &inputs);
            let (_, tr_b) = record_trace(init, &params, &world, dt, &inputs);

            assert!(compare_traces(&tr_a, &tr_b, 1).is_bit_identical(), "trial {trial} non-deterministic");
            assert!(
                end_a.location.x.is_finite()
                    && end_a.location.y.is_finite()
                    && end_a.location.z.is_finite()
                    && end_a.velocity.x.is_finite()
                    && end_a.velocity.y.is_finite()
                    && end_a.velocity.z.is_finite(),
                "trial {trial} produced NaN/Inf: {end_a:?}"
            );
            assert!(
                end_a.velocity.size() <= 10_000.0,
                "trial {trial} velocity exploded: {:?}",
                end_a.velocity
            );

            // Verify floor query itself stays finite on random locations.
            let fl = find_floor(&end_a, &params, end_a.location, false, None, &world);
            assert!(fl.floor_dist.is_finite());
            let _ = compute_floor_dist(
                end_a.capsule,
                &params,
                end_a.location,
                50.0,
                50.0,
                end_a.capsule.radius,
                None,
                &world,
            );
        }
    }

    #[test]
    fn shooter_character_movement_speed_and_gravity_multipliers() {
        let mut params = MovementParams::default();
        params.max_speed_multiplier = 1.5;
        params.character_speed_modifier = 1.25;
        params.character_gravity_multiplier = 0.8;

        let mut s = MovementState::at(Vec3::ZERO, MovementMode::Walking);
        assert_eq!(get_max_speed(&s, &params), 600.0 * 1.25 * 1.5);

        s.is_crouching = true;
        assert_eq!(get_max_speed(&s, &params), 300.0 * 1.25 * 1.5);

        s.is_prone = true;
        assert_eq!(get_max_speed(&s, &params), 100.0 * 1.25 * 1.5);

        s.is_prone = false;
        s.is_crouching = false;
        s.is_dragging_character = true;
        s.dragging_max_speed = 120.0;
        assert_eq!(get_max_speed(&s, &params), 120.0 * 1.25 * 1.5);

        assert_eq!(get_gravity_z(&params), -980.0 * 1.0 * 0.8);
    }
}
