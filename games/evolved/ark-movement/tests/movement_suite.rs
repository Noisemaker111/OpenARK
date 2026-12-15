//! Comprehensive unit & integration tests for UE 4.5 / ARK character movement (`ark-movement`).

use ark_movement::floor::{
    compute_ground_movement_delta, get_valid_perch_radius, is_walkable, is_within_edge_tolerance,
    should_compute_perch_result,
};
use ark_movement::slide::{handle_slope_boosting, two_wall_adjust};
use ark_movement::velocity::{
    CalcVelocityInput, apply_velocity_braking, boost_air_control, calc_velocity,
    get_simulation_time_step, new_fall_velocity,
};
use ark_movement::*;

#[test]
fn pdb_verified_defaults_and_wire_packing() {
    let cfg = MovementConfig::default();
    assert_eq!(cfg.max_step_height, 45.0);
    assert_eq!(cfg.jump_z_velocity, 420.0);
    assert_eq!(cfg.walkable_floor_z.to_bits(), 0x3f35_c28f);
    assert_eq!(cfg.ground_friction, 8.0);
    assert_eq!(cfg.max_walk_speed, 600.0);
    assert_eq!(cfg.max_walk_speed_crouched, 300.0);
    assert_eq!(cfg.max_walk_speed_prone, 100.0);
    assert_eq!(cfg.max_swim_speed, 300.0);
    assert_eq!(cfg.max_fly_speed, 600.0);
    assert_eq!(cfg.max_acceleration, 2048.0);
    assert_eq!(cfg.braking_deceleration_walking, 2048.0);
    assert_eq!(cfg.air_control, 0.05);
    assert_eq!(cfg.air_control_boost_multiplier, 2.0);
    assert_eq!(cfg.air_control_boost_velocity_threshold, 25.0);
    assert_eq!(cfg.buoyancy, 1.0);
    assert_eq!(cfg.max_simulation_time_step, 0.05);
    assert_eq!(cfg.max_simulation_iterations, 8);
    assert_eq!(cfg.backwards_max_speed_multiplier, 0.7);
    assert_eq!(cfg.backwards_movement_dot_threshold, -0.26);

    let net = NetworkConfig::default();
    assert_eq!(net.max_position_error_squared, 9.0);
    assert_eq!(net.max_near_zero_velocity_squared, 9.0);
    assert_eq!(net.max_client_update_interval, 0.25);
    assert_eq!(net.max_response_time, 0.125);
    assert_eq!(net.min_time_between_timestamp_resets, 240.0);
    assert_eq!(net.dynamic_base_error_squared, 25.0);
    assert_eq!(net.attached_parent_error_squared, 300.0);
    assert_eq!(net.dino_position_error_tolerance_stopped, 3600.0);
    assert_eq!(net.dino_position_error_tolerance_moving_flying, 122500.0);
    assert_eq!(net.dino_rotation_error_tolerance_degrees, 15.0);

    // PackNetworkMovementMode / ApplyNetworkMovementMode (`0x024b46d0` / `0x024b4720`).
    for (mode, custom, expected) in [
        (MovementMode::None, 0, 0),
        (MovementMode::Walking, 0, 1),
        (MovementMode::Falling, 0, 2),
        (MovementMode::Swimming, 0, 3),
        (MovementMode::Flying, 0, 4),
        (MovementMode::Custom, 0, 6),
        (MovementMode::Custom, 3, 9),
    ] {
        assert_eq!(mode.pack_network(custom), expected);
        assert_eq!(MovementMode::unpack_network(expected), (mode, custom));
    }

    // Compressed flags (ARK prone bit 0x20).
    let flags = CompressedFlags(
        CompressedFlags::JUMP_PRESSED | CompressedFlags::WANTS_TO_CROUCH | CompressedFlags::WANTS_TO_PRONE,
    );
    assert!(flags.jump_pressed());
    assert!(flags.wants_to_crouch());
    assert!(flags.wants_to_prone());
    assert!(!flags.reserved_1());

    // View rotation packing round-trip.
    let rot = Rotator::new(45.0, 180.0, 0.0);
    let packed = rot.to_packed_view();
    let unpacked = Rotator::from_packed_view(packed);
    assert!((unpacked.pitch - 45.0).abs() < 0.01);
    assert!((unpacked.yaw - 180.0).abs() < 0.01);
}

#[test]
fn simulation_time_step_halves_large_dt() {
    // 30 Hz and 120 Hz fit inside 0.05 s without halving.
    assert_eq!(get_simulation_time_step(1.0 / 30.0, 1, 0.05, 8), 1.0 / 30.0);
    assert_eq!(get_simulation_time_step(1.0 / 120.0, 1, 0.05, 8), 1.0 / 120.0);
    // 15 Hz (0.06667 s) halves evenly to 0.03333 s (< 0.05).
    let dt15 = 1.0_f32 / 15.0;
    assert_eq!(get_simulation_time_step(dt15, 1, 0.05, 8), dt15 * 0.5);
    // 5 Hz (0.2 s) caps at max_simulation_time_step (0.05) while iterations < max.
    assert_eq!(get_simulation_time_step(0.2, 1, 0.05, 8), 0.05);
    // On final iteration, consumes all remaining time.
    assert_eq!(get_simulation_time_step(0.2, 8, 0.05, 8), 0.2);
}

#[test]
fn braking_substeps_and_stops_at_threshold() {
    let mut vel = Vec3::new(600.0, 0.0, 0.0);
    apply_velocity_braking(&mut vel, 1.0 / 30.0, 8.0, 2048.0);
    assert!(vel.x > 0.0 && vel.x < 600.0);

    // Braking for 1 full second brings character cleanly to exact zero.
    apply_velocity_braking(&mut vel, 1.0, 8.0, 2048.0);
    assert_eq!(vel, Vec3::ZERO);

    // Speed below BRAKE_TO_STOP_VELOCITY (10.0) zeroes immediately when braking_decel > 0.
    let mut tiny = Vec3::new(9.0, 0.0, 0.0);
    apply_velocity_braking(&mut tiny, 0.001, 0.0, 1.0);
    assert_eq!(tiny, Vec3::ZERO);
}

#[test]
fn ark_backwards_speed_reduction() {
    let mut cfg = MovementConfig::default();
    cfg.reduce_backwards_movement = true;

    let mut vel = Vec3::ZERO;
    let mut accel = Vec3::new(-2048.0, 0.0, 0.0); // opposite forward (+X)
    let mut analog = 1.0;

    for _ in 0..60 {
        calc_velocity(
            &mut vel,
            &mut accel,
            &mut analog,
            &cfg,
            CalcVelocityInput {
                delta_time: 1.0 / 30.0,
                friction: cfg.ground_friction,
                fluid: false,
                braking_deceleration: cfg.braking_deceleration_walking,
                max_speed: cfg.max_walk_speed,
                max_accel: cfg.max_acceleration,
                forward_dir: Vec3::FORWARD,
                is_walking_or_falling: true,
                has_requested_velocity: false,
                requested_velocity: Vec3::ZERO,
                requested_move_with_max_speed: false,
            },
        );
    }
    let expected = cfg.max_walk_speed * cfg.backwards_max_speed_multiplier; // 420.0
    assert!((vel.size() - expected).abs() < 1e-3, "got {}", vel.size());
}

#[test]
fn walking_flat_and_ramps_and_steep_slope() {
    // 1. Flat floor walking reaches MaxWalkSpeed = 600.
    let world = AnalyticalWorld::flat_floor(0.0);
    let capsule = CapsuleShape::default();
    let mut cm = CharacterMovement::new(
        Vec3::new(0.0, 0.0, capsule.half_height + AVG_FLOOR_DIST),
        capsule,
        MovementConfig::default(),
    );

    for _ in 0..45 {
        cm.prepare_input_acceleration(Vec3::new(2048.0, 0.0, 0.0));
        cm.perform_movement(1.0 / 30.0, &world);
    }
    assert_eq!(cm.movement_mode, MovementMode::Walking);
    assert!((cm.velocity.x - 600.0).abs() < 1e-2, "vel={:?}", cm.velocity);
    assert!(cm.location.x > 600.0);

    // 2. Walkable 30-degree ramp (`normal.z = cos(30°) = 0.866 > 0.71`).
    let angle = 30.0_f32.to_radians();
    let ramp_normal = Vec3::new(-angle.sin(), 0.0, angle.cos());
    let mut ramp_world = AnalyticalWorld::default();
    ramp_world.add_plane(Vec3::ZERO, ramp_normal);
    // Height on plane at x=0 is z=0; capsule center above ramp along normal.
    let start_z = capsule.half_height / ramp_normal.z + AVG_FLOOR_DIST;
    let mut ramp_cm = CharacterMovement::new(
        Vec3::new(0.0, 0.0, start_z),
        capsule,
        MovementConfig::default(),
    );
    let initial_z = ramp_cm.location.z;
    for _ in 0..30 {
        ramp_cm.prepare_input_acceleration(Vec3::new(2048.0, 0.0, 0.0));
        ramp_cm.perform_movement(1.0 / 30.0, &ramp_world);
    }
    assert_eq!(ramp_cm.movement_mode, MovementMode::Walking);
    assert!(ramp_cm.location.x > 100.0);
    assert!(ramp_cm.location.z > initial_z + 50.0, "should climb ramp: {:?}", ramp_cm.location);

    // 3. Steep 60-degree slope (`normal.z = 0.5 < 0.71`) is not walkable and triggers falling.
    let steep_angle = 60.0_f32.to_radians();
    let steep_normal = Vec3::new(-steep_angle.sin(), 0.0, steep_angle.cos());
    let hit = HitResult {
        blocking_hit: true,
        normal: steep_normal,
        impact_normal: steep_normal,
        ..HitResult::default()
    };
    assert!(!is_walkable(&hit, &MovementConfig::default()));

    let mut steep_world = AnalyticalWorld::default();
    steep_world.add_plane(Vec3::ZERO, steep_normal);
    let mut steep_cm = CharacterMovement::new(
        Vec3::new(0.0, 0.0, capsule.half_height / steep_normal.z + AVG_FLOOR_DIST),
        capsule,
        MovementConfig::default(),
    );
    steep_cm.perform_movement(1.0 / 30.0, &steep_world);
    assert_eq!(steep_cm.movement_mode, MovementMode::Falling);
}

#[test]
fn compute_ground_movement_delta_character_ramp_clamp() {
    let cfg = MovementConfig::default();
    let angle = 44.0_f32.to_radians();
    let normal = Vec3::new(-angle.sin(), 0.0, angle.cos());
    let mut hit = HitResult {
        blocking_hit: true,
        normal,
        impact_normal: normal,
        actor_kind: HitActorKind::WorldStatic,
        ..HitResult::default()
    };
    let delta = Vec3::new(10.0, 0.0, 0.0);
    let world_ramp = compute_ground_movement_delta(delta, &hit, false, &cfg);
    assert!((world_ramp.z - (10.0 * angle.tan())).abs() < 1e-3);

    // On a Character base, ARK clamps |RampZ| <= Delta.Size().
    hit.actor_kind = HitActorKind::Character;
    let steep_ok_cfg = MovementConfig { walkable_floor_z: 0.3, ..cfg };
    let steep_angle = 65.0_f32.to_radians();
    hit.normal = Vec3::new(-steep_angle.sin(), 0.0, steep_angle.cos());
    hit.impact_normal = hit.normal;
    let char_ramp = compute_ground_movement_delta(delta, &hit, false, &steep_ok_cfg);
    assert!((char_ramp.z - delta.size()).abs() < 1e-4, "expected clamp to 10.0, got {}", char_ramp.z);
}

#[test]
fn step_up_succeeds_under_max_and_blocks_over_max() {
    let capsule = CapsuleShape::default();

    // 40 cm step (<= MaxStepHeight 45 cm): character climbs onto top of box (z = 40).
    let mut step_world = AnalyticalWorld::flat_floor(0.0);
    step_world.add_aabb(Vec3::new(100.0, -200.0, 0.0), Vec3::new(1000.0, 200.0, 40.0));
    let mut cm = CharacterMovement::new(
        Vec3::new(0.0, 0.0, capsule.half_height + AVG_FLOOR_DIST),
        capsule,
        MovementConfig::default(),
    );
    for _ in 0..30 {
        cm.prepare_input_acceleration(Vec3::new(2048.0, 0.0, 0.0));
        cm.perform_movement(1.0 / 30.0, &step_world);
    }
    assert_eq!(cm.movement_mode, MovementMode::Walking);
    assert!(cm.location.x > 120.0, "should advance past step edge: {:?}", cm.location);
    assert!(
        cm.location.z >= 40.0 + capsule.half_height,
        "should stand on 40 cm step: {:?}",
        cm.location
    );

    // 60 cm wall (> MaxStepHeight 45 cm): character cannot step up and stops before x = 100 - radius.
    let mut wall_world = AnalyticalWorld::flat_floor(0.0);
    wall_world.add_aabb(Vec3::new(100.0, -200.0, 0.0), Vec3::new(400.0, 200.0, 60.0));
    let mut cm_wall = CharacterMovement::new(
        Vec3::new(0.0, 0.0, capsule.half_height + AVG_FLOOR_DIST),
        capsule,
        MovementConfig::default(),
    );
    for _ in 0..30 {
        cm_wall.prepare_input_acceleration(Vec3::new(2048.0, 0.0, 0.0));
        cm_wall.perform_movement(1.0 / 30.0, &wall_world);
    }
    assert!(
        cm_wall.location.x <= 100.0 - capsule.radius + 0.5,
        "should be blocked by 60 cm wall: {:?}",
        cm_wall.location
    );
}

#[test]
fn wall_slide_and_two_wall_corner_adjust() {
    let capsule = CapsuleShape::default();
    let mut world = AnalyticalWorld::flat_floor(0.0);
    // Wall along X = 100 blocking +X motion; character moves diagonally (+X, +Y) and slides along +Y.
    world.add_aabb(Vec3::new(100.0, -500.0, 0.0), Vec3::new(200.0, 500.0, 300.0));

    let mut cm = CharacterMovement::new(
        Vec3::new(0.0, 0.0, capsule.half_height + AVG_FLOOR_DIST),
        capsule,
        MovementConfig::default(),
    );
    for _ in 0..30 {
        cm.prepare_input_acceleration(Vec3::new(1500.0, 1500.0, 0.0));
        cm.perform_movement(1.0 / 30.0, &world);
    }
    assert!(cm.location.x <= 100.0 - capsule.radius + 0.5);
    assert!(cm.location.y > 150.0, "should slide smoothly along wall +Y: {:?}", cm.location);

    // Direct TwoWallAdjust acute corner check (two perpendicular walls X and Y -> delta becomes vertical/zero).
    let mut delta = Vec3::new(10.0, 10.0, 0.0);
    let hit = HitResult {
        blocking_hit: true,
        normal: Vec3::new(0.0, -1.0, 0.0),
        impact_normal: Vec3::new(0.0, -1.0, 0.0),
        ..HitResult::default()
    };
    two_wall_adjust(
        &mut delta,
        &hit,
        Vec3::new(-1.0, 0.0, 0.0),
        MovementMode::Walking,
        &FindFloorResult::default(),
        &MovementConfig::default(),
    );
    assert!(delta.size_2d() < 1e-4, "corner should stop horizontal slide: {:?}", delta);

    // HandleSlopeBoosting blocks upward deflection when falling into vertical wall.
    let v_hit = HitResult {
        blocking_hit: true,
        normal: Vec3::new(-0.999, 0.0, 0.04),
        impact_normal: Vec3::new(-0.999, 0.0, 0.04),
        ..HitResult::default()
    };
    let boosted = handle_slope_boosting(
        Vec3::new(0.0, 0.0, 5.0),
        Vec3::new(10.0, 0.0, -20.0),
        1.0,
        v_hit.normal,
        &v_hit,
    );
    assert!(boosted.z <= 0.0, "must not boost upward into vertical wall: {:?}", boosted);
}

#[test]
fn ledge_walk_off_vs_prevent_walk_off() {
    let capsule = CapsuleShape::default();
    let mut world = AnalyticalWorld::default();
    // Platform from X = -200..100 at Z = 500; open air beyond X = 100.
    world.add_aabb(Vec3::new(-200.0, -200.0, 400.0), Vec3::new(100.0, 200.0, 500.0));

    // Default (`can_walk_off_ledges = true`): walks off and enters Falling.
    let mut cm_fall = CharacterMovement::new(
        Vec3::new(0.0, 0.0, 500.0 + capsule.half_height + AVG_FLOOR_DIST),
        capsule,
        MovementConfig::default(),
    );
    let mut saw_ledge_event = false;
    for _ in 0..30 {
        cm_fall.prepare_input_acceleration(Vec3::new(2048.0, 0.0, 0.0));
        cm_fall.perform_movement(1.0 / 30.0, &world);
        if cm_fall.events.iter().any(|e| matches!(e, MovementEvent::WalkedOffLedge { .. })) {
            saw_ledge_event = true;
        }
        if cm_fall.movement_mode == MovementMode::Falling {
            break;
        }
    }
    assert_eq!(cm_fall.movement_mode, MovementMode::Falling);
    assert!(saw_ledge_event);

    // `can_walk_off_ledges = false`: stops at the ledge and stays Walking.
    let mut cfg = MovementConfig::default();
    cfg.can_walk_off_ledges = false;
    let mut cm_stay = CharacterMovement::new(
        Vec3::new(0.0, 0.0, 500.0 + capsule.half_height + AVG_FLOOR_DIST),
        capsule,
        cfg,
    );
    for _ in 0..40 {
        cm_stay.prepare_input_acceleration(Vec3::new(2048.0, 0.0, 0.0));
        cm_stay.perform_movement(1.0 / 30.0, &world);
    }
    assert_eq!(cm_stay.movement_mode, MovementMode::Walking);
    assert!(cm_stay.location.z > 500.0);
}

#[test]
fn perch_radius_and_edge_tolerance_rules() {
    let mut cfg = MovementConfig::default();
    cfg.perch_radius_threshold = 10.0;
    assert_eq!(get_valid_perch_radius(42.0, &cfg), 32.0);
    assert_eq!(get_valid_perch_radius(5.0, &cfg), MIN_PERCH_RADIUS);

    assert!(is_within_edge_tolerance(
        Vec3::new(0.0, 0.0, 100.0),
        Vec3::new(40.0, 0.0, 4.0),
        42.0
    ));
    assert!(!is_within_edge_tolerance(
        Vec3::new(0.0, 0.0, 100.0),
        Vec3::new(41.9, 0.0, 4.0),
        42.0
    ));

    let edge_hit = HitResult {
        blocking_hit: true,
        location: Vec3::new(0.0, 0.0, 100.0),
        impact_point: Vec3::new(35.0, 0.0, 4.0), // > valid perch radius 32.0
        normal: Vec3::UP,
        impact_normal: Vec3::UP,
        ..HitResult::default()
    };
    assert!(should_compute_perch_result(&edge_hit, 42.0, &cfg, true));
}

#[test]
fn bad_floor_penetration_count_wild_dino_destroy_rule() {
    // Custom world that always returns a start-penetrating WorldStatic floor hit.
    struct StuckWorld {
        kind: HitActorKind,
    }
    impl CollisionQuery for StuckWorld {
        fn sweep_capsule(&self, start: Vec3, _end: Vec3, _capsule: CapsuleShape) -> Option<HitResult> {
            Some(HitResult {
                blocking_hit: true,
                start_penetrating: true,
                time: 0.0,
                location: start,
                impact_point: start - Vec3::new(0.0, 0.0, 50.0),
                normal: Vec3::UP,
                impact_normal: Vec3::UP,
                penetration_depth: 5.0,
                actor_kind: self.kind,
                ..HitResult::default()
            })
        }
        fn line_trace(&self, _start: Vec3, _end: Vec3) -> Option<HitResult> {
            None
        }
        fn overlap_capsule(&self, _location: Vec3, _capsule: CapsuleShape) -> bool {
            true
        }
        fn water_volume_at(&self, _location: Vec3, _capsule: CapsuleShape) -> Option<WaterVolumeInfo> {
            None
        }
    }

    let mut cfg = MovementConfig::default();
    cfg.is_awake_wild_dino = true;
    let mut dino = CharacterMovement::new(Vec3::new(0.0, 0.0, 50.0), CapsuleShape::default(), cfg);
    let stuck_rock = StuckWorld { kind: HitActorKind::WorldStatic };

    // First 10 ticks: count rises 1..=10, NOT destroyed yet (`> 10` triggers destruction).
    for expected in 1..=BAD_FLOOR_PENETRATION_LIMIT {
        dino.perform_movement(1.0 / 30.0, &stuck_rock);
        assert_eq!(dino.bad_floor_penetration_count, expected);
        assert!(!dino.events.iter().any(|e| matches!(e, MovementEvent::BadFloorPenetrationDestroy { .. })));
    }
    // Tick 11: count hits 11 -> emits BadFloorPenetrationDestroy.
    dino.perform_movement(1.0 / 30.0, &stuck_rock);
    assert_eq!(dino.bad_floor_penetration_count, 11);
    assert!(dino.events.iter().any(|e| matches!(e, MovementEvent::BadFloorPenetrationDestroy { count: 11, .. })));

    // Stuck inside a Structure never triggers wild dino destruction (`0x00bbcd1d`).
    let mut dino_struct = CharacterMovement::new(Vec3::new(0.0, 0.0, 50.0), CapsuleShape::default(), cfg);
    let stuck_struct = StuckWorld { kind: HitActorKind::Structure };
    for _ in 0..15 {
        dino_struct.perform_movement(1.0 / 30.0, &stuck_struct);
        assert!(!dino_struct.events.iter().any(|e| matches!(e, MovementEvent::BadFloorPenetrationDestroy { .. })));
    }

    // Returning to a walkable floor resets BadFloorPenetrationCount to 0.
    let flat = AnalyticalWorld::flat_floor(0.0);
    dino.location = Vec3::new(0.0, 0.0, dino.capsule.half_height + AVG_FLOOR_DIST);
    dino.perform_movement(1.0 / 30.0, &flat);
    assert_eq!(dino.bad_floor_penetration_count, 0);
}

#[test]
fn jump_apex_landing_and_terminal_velocity() {
    let world = AnalyticalWorld::flat_floor(0.0);
    let capsule = CapsuleShape::default();
    let mut cm = CharacterMovement::new(
        Vec3::new(0.0, 0.0, capsule.half_height + AVG_FLOOR_DIST),
        capsule,
        MovementConfig::default(),
    );
    cm.notify_apex = true;
    cm.pressed_jump = true;
    cm.perform_movement(1.0 / 30.0, &world);
    cm.pressed_jump = false;
    assert_eq!(cm.movement_mode, MovementMode::Falling);

    let mut saw_apex = false;
    let mut saw_landed = false;
    let mut max_z = cm.location.z;
    for _ in 0..60 {
        cm.perform_movement(1.0 / 30.0, &world);
        max_z = max_z.max(cm.location.z);
        if cm.events.iter().any(|e| matches!(e, MovementEvent::JumpApexReached { .. })) {
            saw_apex = true;
        }
        if cm.events.iter().any(|e| matches!(e, MovementEvent::Landed { .. })) {
            saw_landed = true;
            break;
        }
    }
    assert!(saw_apex, "should notify jump apex");
    assert!(saw_landed, "should land cleanly");
    assert_eq!(cm.movement_mode, MovementMode::Walking);
    // Theoretical jump apex h = v^2 / (2g) = 420^2 / 1960 = 90.0 cm.
    let apex_gain = max_z - (capsule.half_height + AVG_FLOOR_DIST);
    assert!((apex_gain - 90.0).abs() < 3.0, "apex gain was {apex_gain}");

    // Terminal velocity clamp at 4000 cm/s.
    let cfg = MovementConfig::default();
    let mut v = Vec3::ZERO;
    for _ in 0..200 {
        v = new_fall_velocity(v, Vec3::new(0.0, 0.0, cfg.gravity_z()), 0.05, MovementMode::Falling, &cfg, 0.0, 0.0);
    }
    assert!((v.z + 4000.0).abs() < 1e-3, "terminal vel={:?}", v);

    // Air control boost below threshold (25 cm/s -> 2x air control).
    assert_eq!(boost_air_control(0.05, Vec3::new(10.0, 0.0, 0.0), &cfg), 0.10);
    assert_eq!(boost_air_control(0.05, Vec3::new(100.0, 0.0, 0.0), &cfg), 0.05);
}

#[test]
fn water_entry_swimming_buoyancy_and_exit() {
    let capsule = CapsuleShape::default();
    let mut world = AnalyticalWorld::flat_floor(-1000.0);
    world.add_water(Vec3::new(-500.0, -500.0, -1000.0), Vec3::new(500.0, 500.0, 0.0), 0.3);

    // Fall into water from above.
    let mut cm = CharacterMovement::new(Vec3::new(0.0, 0.0, 120.0), capsule, MovementConfig::default());
    cm.set_movement_mode(MovementMode::Falling, 0);

    let mut entered = false;
    for _ in 0..60 {
        cm.perform_movement(1.0 / 30.0, &world);
        if cm.events.iter().any(|e| matches!(e, MovementEvent::EnteredWater { .. })) {
            entered = true;
            break;
        }
    }
    assert!(entered);
    assert_eq!(cm.movement_mode, MovementMode::Swimming);

    // Swim upward past surface -> exits water into Falling with OutofWaterZ.
    let mut exited = false;
    for _ in 0..90 {
        cm.prepare_input_acceleration(Vec3::new(0.0, 0.0, 2048.0));
        cm.perform_movement(1.0 / 30.0, &world);
        if cm.events.iter().any(|e| matches!(e, MovementEvent::ExitedWater { .. })) {
            exited = true;
            break;
        }
    }
    assert!(exited);
    assert_eq!(cm.movement_mode, MovementMode::Falling);
    assert!(cm.velocity.z >= cm.config.out_of_water_z - 50.0);

    // Prevent exiting water clamps aquatic dino below water surface.
    let mut aquatic_cfg = MovementConfig::default();
    aquatic_cfg.prevent_exiting_water = true;
    let mut mega = CharacterMovement::new(Vec3::new(0.0, 0.0, -20.0), capsule, aquatic_cfg);
    mega.set_movement_mode(MovementMode::Swimming, 0);
    for _ in 0..40 {
        mega.prepare_input_acceleration(Vec3::new(0.0, 0.0, 2048.0));
        mega.perform_movement(1.0 / 30.0, &world);
    }
    assert_eq!(mega.movement_mode, MovementMode::Swimming);
    assert!(mega.location.z <= 1.0, "aquatic dino must stay in water: {:?}", mega.location);
}

#[test]
fn flying_and_wild_dino_nav_walking() {
    let capsule = CapsuleShape::default();
    let mut world = AnalyticalWorld::flat_floor(0.0);
    world.navmesh_z = Some(0.0);

    // Flying mode: accelerates in 3D, stops immediately under CheatFlying with zero accel.
    let mut fly = CharacterMovement::new(Vec3::new(0.0, 0.0, 500.0), capsule, MovementConfig::default());
    fly.set_movement_mode(MovementMode::Flying, 0);
    for _ in 0..20 {
        fly.prepare_input_acceleration(Vec3::new(1200.0, 0.0, 1200.0));
        fly.perform_movement(1.0 / 30.0, &world);
    }
    assert!(fly.location.x > 50.0 && fly.location.z > 550.0);

    fly.config.cheat_flying = true;
    fly.prepare_input_acceleration(Vec3::ZERO);
    fly.perform_movement(1.0 / 30.0, &world);
    assert_eq!(fly.velocity, Vec3::ZERO);

    // Wild dino NavWalking with RequestDirectMove follows navmesh Z cleanly.
    let mut dino = CharacterMovement::new(
        Vec3::new(0.0, 0.0, capsule.half_height + AVG_FLOOR_DIST),
        capsule,
        MovementConfig::default(),
    );
    dino.set_movement_mode(MovementMode::NavWalking, 0);
    for _ in 0..30 {
        dino.request_direct_move(Vec3::new(400.0, 0.0, 0.0), false);
        dino.perform_movement(1.0 / 30.0, &world);
    }
    assert_eq!(dino.movement_mode, MovementMode::NavWalking);
    assert!(dino.location.x > 250.0);
    assert!((dino.location.z - (capsule.half_height + AVG_FLOOR_DIST)).abs() < 1e-2);

    // Removing navmesh falls back gracefully to Walking on the floor.
    world.navmesh_z = None;
    dino.request_direct_move(Vec3::new(400.0, 0.0, 0.0), false);
    dino.perform_movement(1.0 / 30.0, &world);
    assert_eq!(dino.movement_mode, MovementMode::Walking);
}

#[test]
fn server_move_reconciliation_thresholds_and_anti_speedhack() {
    let world = AnalyticalWorld::flat_floor(0.0);
    let capsule = CapsuleShape::default();
    let start_pos = Vec3::new(0.0, 0.0, capsule.half_height + AVG_FLOOR_DIST);
    let mut client = CharacterMovement::new(start_pos, capsule, MovementConfig::default());
    let mut server = CharacterMovement::new(start_pos, capsule, MovementConfig::default());
    let mut server_data = ServerPredictionData::default();
    let net_cfg = NetworkConfig::default();

    // 1. Lockstep 30 Hz client-server simulation: zero corrections over 2 seconds (60 moves).
    let dt = 1.0_f32 / 30.0;
    for i in 1..=60 {
        let ts = i as f32 * dt;
        let now = ts as f64;
        let accel = Vec3::new(2048.0, 0.0, 0.0);
        let flags = if i == 20 {
            CompressedFlags(CompressedFlags::JUMP_PRESSED)
        } else {
            CompressedFlags::NONE
        };
        let rot = Rotator::new(0.0, 15.0, 0.0);

        client.move_autonomous(
            ts,
            dt,
            MovementInput {
                acceleration: accel.net_quantize_100(),
                control_rotation: rot,
                compressed_flags: flags,
            },
            &world,
        );

        let outcome = server.server_move(
            ServerMoveInput {
                timestamp: ts,
                in_accel: accel,
                client_loc: client.location,
                compressed_flags: flags,
                client_roll: 0,
                view: rot.to_packed_view(),
                client_movement_base: None,
                client_movement_mode: client.movement_mode.pack_network(0),
            },
            now,
            now,
            &mut server_data,
            &net_cfg,
            &world,
        );
        match outcome {
            ReconcileOutcome::Accepted { error_squared, .. } => {
                assert!(error_squared < 0.01, "move {i} drifted: err_sq={error_squared}");
            }
            other => panic!("expected Accepted on lockstep move {i}, got {other:?}"),
        }
    }

    // 2. Client location drifted 2.5 cm (6.25 <= 9.0) -> Accepted; 3.5 cm (12.25 > 9.0) -> Corrected.
    let ts_ok = 61.0 * dt;
    client.move_autonomous(
        ts_ok,
        dt,
        MovementInput {
            acceleration: Vec3::new(2048.0, 0.0, 0.0),
            control_rotation: Rotator::ZERO,
            compressed_flags: CompressedFlags::NONE,
        },
        &world,
    );
    let res_within = server.server_move(
        ServerMoveInput {
            timestamp: ts_ok,
            in_accel: Vec3::new(2048.0, 0.0, 0.0),
            client_loc: client.location + Vec3::new(2.5, 0.0, 0.0),
            compressed_flags: CompressedFlags::NONE,
            client_roll: 0,
            view: 0,
            client_movement_base: None,
            client_movement_mode: client.movement_mode.pack_network(0),
        },
        ts_ok as f64,
        ts_ok as f64,
        &mut server_data,
        &net_cfg,
        &world,
    );
    assert!(matches!(res_within, ReconcileOutcome::Accepted { .. }));

    let ts_bad = 62.0 * dt;
    let res_over = server.server_move(
        ServerMoveInput {
            timestamp: ts_bad,
            in_accel: Vec3::new(2048.0, 0.0, 0.0),
            client_loc: client.location + Vec3::new(50.0, 0.0, 0.0),
            compressed_flags: CompressedFlags::NONE,
            client_roll: 0,
            view: 0,
            client_movement_base: None,
            client_movement_mode: client.movement_mode.pack_network(0),
        },
        ts_bad as f64,
        ts_bad as f64,
        &mut server_data,
        &net_cfg,
        &world,
    );
    assert!(matches!(
        res_over,
        ReconcileOutcome::Corrected {
            adjustment: ClientAdjustment::AdjustPosition { .. },
            ..
        }
    ));

    // 3. Sentinel `(1,2,3)` skips error check (`ServerMoveOld`).
    let ts_old = 63.0 * dt;
    let res_old = server.server_move_old(
        ServerMoveOldInput {
            old_timestamp: ts_old,
            old_accel: Vec3::ZERO,
            old_move_flags: CompressedFlags::NONE,
        },
        ts_old as f64,
        ts_old as f64,
        &mut server_data,
        &net_cfg,
        &world,
    );
    assert!(matches!(res_old, ReconcileOutcome::SimulatedNoCheck { .. }));

    // 4. Dino tolerances: stopped allows up to 60 cm (3600), rejects 65 cm (4225) or >15 deg rotation.
    let mut dino_srv = CharacterMovement::new(start_pos, capsule, MovementConfig::default());
    let mut dino_data = ServerPredictionData::default();
    let r_dino_ok = dino_srv.server_move_dino(
        ServerMoveInput {
            timestamp: dt,
            in_accel: Vec3::ZERO,
            client_loc: start_pos + Vec3::new(55.0, 0.0, 0.0),
            compressed_flags: CompressedFlags::NONE,
            client_roll: 0,
            view: 0,
            client_movement_base: None,
            client_movement_mode: MovementMode::Walking.pack_network(0),
        },
        Rotator::new(0.0, 10.0, 0.0),
        dt as f64,
        dt as f64,
        &mut dino_data,
        &net_cfg,
        &world,
    );
    assert!(matches!(r_dino_ok, ReconcileOutcome::Accepted { .. }));

    let r_dino_bad = dino_srv.server_move_dino(
        ServerMoveInput {
            timestamp: 2.0 * dt,
            in_accel: Vec3::ZERO,
            client_loc: start_pos + Vec3::new(65.0, 0.0, 0.0),
            compressed_flags: CompressedFlags::NONE,
            client_roll: 0,
            view: 0,
            client_movement_base: None,
            client_movement_mode: MovementMode::Walking.pack_network(0),
        },
        Rotator::new(0.0, 10.0, 0.0),
        (2.0 * dt) as f64,
        (2.0 * dt) as f64,
        &mut dino_data,
        &net_cfg,
        &world,
    );
    assert!(matches!(r_dino_bad, ReconcileOutcome::Corrected { .. }));

    // 5. Anti-speedhack triggers once client advances clock >= 2.0 s ahead of server wall time.
    // At 2x clock (client_dt=0.1, server_dt=0.05), net margin gain is (0.05 - 0.01) = 0.04/step,
    // crossing TIMESTAMP_SPEEDHACK_TRIGGER (2.0) at step 50.
    let mut sh_data = ServerPredictionData::default();
    assert!(process_client_timestamp(1.0, 1.0, &mut sh_data, &net_cfg));
    sh_data.current_client_timestamp = 1.0;
    let mut tripped = false;
    for step in 1..=60 {
        let client_ts = 1.0 + step as f32 * 0.1; // 2x real time!
        let server_now = 1.0 + step as f64 * 0.05;
        if !process_client_timestamp(client_ts, server_now, &mut sh_data, &net_cfg) {
            tripped = true;
            assert!(sh_data.speed_hack_detected);
            assert!(step >= 49 && step <= 52, "expected trip near step 50, tripped at {step}");
            break;
        }
        sh_data.current_client_timestamp = client_ts;
        sh_data.server_time_stamp = server_now;
    }
    assert!(tripped, "2x speedhack clock must trip ProcessClientTimeStamp");

    // 6. Timestamp wraparound reset after > 120 s passes VerifyClientTimeStamp.
    let mut wrap_data = ServerPredictionData {
        current_client_timestamp: 250.0,
        ..ServerPredictionData::default()
    };
    assert!(verify_client_timestamp(0.033, &mut wrap_data, &net_cfg));
    assert_eq!(wrap_data.current_client_timestamp, 0.0);
}
